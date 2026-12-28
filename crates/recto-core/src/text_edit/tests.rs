//! Comprehensive unit & round-trip tests for M3 text editing (`recto-core::text_edit`).

use super::*;
use crate::save::open_for_save;
use lopdf::{AppendDestination, Object, RewriteOptions};
use recto_testpdf::{Page, TempPdf, pages};

fn sample_header_and_paragraph_stream() -> Vec<u8> {
    // Running header near top (y=755, 9pt) + 2-line body paragraph (y=680..666, 12pt) + lower paragraph (y=610, 12pt)
    b"BT /F1 9 Tf 1 0 0 1 72 755 Tm (Annual Report 2026) Tj ET\n\
      BT /F1 12 Tf 1 0 0 1 72 680 Tm (First line of the body paragraph here.) Tj 0 -14 Td (Second line of the body paragraph.) Tj ET\n\
      BT /F1 12 Tf 1 0 0 1 72 610 Tm (Following paragraph below.) Tj ET\n"
        .to_vec()
}

/// Failure: running headers near the top margin are dropped or merged into body text, or replacing them leaves
/// the old text bytes behind (white-box masking) instead of genuinely removing old operators.
#[test]
fn detects_running_header_and_body_and_replaces_true_operators() {
    let pdf = TempPdf::new("text_edit_hdr_body.pdf", &pages(&[Page::new(sample_header_and_paragraph_stream())]));
    let reader = open_for_save(&pdf.0).expect("open");
    let blocks = inspect_page_blocks(&reader, 0).expect("inspect");
    assert_eq!(blocks.len(), 3, "expected header + 2 paragraphs: {blocks:#?}");
    assert_eq!(blocks[0].kind, BlockKind::Header);
    assert!(blocks[0].editable);
    assert_eq!(blocks[0].text, "Annual Report 2026");
    assert_eq!(blocks[1].kind, BlockKind::Paragraph);
    assert!(blocks[1].editable);
    assert!(blocks[1].text.contains("First line") && blocks[1].text.contains("Second line"));
    assert_eq!(blocks[2].text, "Following paragraph below.");

    // Rewrite BOTH the running header and the first body paragraph via `lopdf::rewrite_atomically`.
    let out = pdf.0.with_file_name("text_edit_hdr_body_out.pdf");
    let replacements = vec![
        TextReplacement {
            block_id: blocks[0].id.clone(),
            original_hash: blocks[0].original_hash,
            new_text: "Quarterly Summary 2027".into(),
            style: TextStyleOverride::default(),
            added_rect: None,
        },
        TextReplacement {
            block_id: blocks[1].id.clone(),
            original_hash: blocks[1].original_hash,
            new_text: "Updated shorter body text that reflows cleanly.".into(),
            style: TextStyleOverride::default(),
            added_rect: None,
        },
    ];
    let map = reader.page_map().expect("map");
    let page_id = map.get(0).expect("p0").id();
    lopdf::rewrite_atomically(&reader, AppendDestination::NewFile(&out), RewriteOptions::new(), |changes| {
        let updated_dict = apply_page_text_edits(
            &reader,
            0,
            &replacements,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("apply text edits");
        changes.write_object(page_id, Object::Dictionary(updated_dict))?;
        Ok(())
    })
    .expect("rewrite");

    // Re-inspect the rewritten PDF and verify old bytes are genuinely gone and new text reads back cleanly.
    let reread = open_for_save(&out).expect("reopen");
    let after = inspect_page_blocks(&reread, 0).expect("re-inspect");
    assert_eq!(after.len(), 3);
    assert_eq!(after[0].text, "Quarterly Summary 2027");
    assert_eq!(after[1].text, "Updated shorter body text that reflows cleanly.");
    assert_eq!(after[2].text, "Following paragraph below.");
    let raw_bytes = std::fs::read(&out).expect("read out");
    assert!(!raw_bytes.windows(13).any(|w| w == b"Annual Report"), "old header bytes must be absent");
    assert!(!raw_bytes.windows(10).any(|w| w == b"First line"), "old body bytes must be absent");
    let _ = std::fs::remove_file(&out);
}

/// Failure: overflowing replacement text is silently shrunk, clipped, or allowed to overlap the paragraph below.
#[test]
fn overflow_is_detected_and_blocks_rewrite_without_shrinking_or_overlapping() {
    let pdf = TempPdf::new("text_edit_overflow.pdf", &pages(&[Page::new(sample_header_and_paragraph_stream())]));
    let reader = open_for_save(&pdf.0).expect("open");
    let blocks = inspect_page_blocks(&reader, 0).expect("inspect");
    let body = &blocks[1];
    // 20 sentences will easily exceed the verified vertical gap above `Following paragraph below.` (y=610).
    let long_text =
        "This is a much longer replacement paragraph that must wrap across many lines and eventually collide with the sibling paragraph below. ".repeat(6);
    let (_, layout) = preview_block_edit(&reader, 0, &body.id, &long_text).expect("preview");
    assert!(layout.overflow, "must flag overflow rather than overlapping sibling paragraph: {layout:#?}");
    assert!(layout.overflow_lines > 0 && layout.overflow_chars > 0);

    // Attempting to apply overflowing text MUST return `TextEditError::Overflow`.
    let repl = [TextReplacement {
        block_id: body.id.clone(),
        original_hash: body.original_hash,
        new_text: long_text,
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    let err = apply_page_text_edits(&reader, 0, &repl, |_| Ok::<_, ()>((999, 0)), |()| TextEditError::UnreadablePage).unwrap_err();
    assert!(matches!(err, TextEditError::Overflow { .. }), "expected Overflow, got {err:?}");
}

/// Failure: deleting a block leaves ghost text behind, or partial word deletion fails to pull lines upward.
#[test]
fn deleting_block_and_char_range_reflow_work_cleanly() {
    assert_eq!(replace_char_range("Hello world!", 6, 11, "Recto").unwrap(), "Hello Recto!");
    assert!(matches!(replace_char_range("Hi", 3, 2, "x"), Err(TextEditError::InvalidCharRange)));
    assert!(matches!(replace_char_range("Hi", 0, 5, "x"), Err(TextEditError::InvalidCharRange)));

    let pdf = TempPdf::new("text_edit_delete.pdf", &pages(&[Page::new(sample_header_and_paragraph_stream())]));
    let reader = open_for_save(&pdf.0).expect("open");
    let blocks = inspect_page_blocks(&reader, 0).expect("inspect");
    let out = pdf.0.with_file_name("text_edit_delete_out.pdf");
    let map = reader.page_map().expect("map");
    let page_id = map.get(0).expect("p0").id();
    let repl = [TextReplacement {
        block_id: blocks[0].id.clone(),
        original_hash: blocks[0].original_hash,
        new_text: String::new(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&reader, AppendDestination::NewFile(&out), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &reader,
            0,
            &repl,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("delete header");
        changes.write_object(page_id, Object::Dictionary(updated))?;
        Ok(())
    })
    .expect("rewrite");

    let reread = open_for_save(&out).expect("reopen");
    let after = inspect_page_blocks(&reread, 0).expect("inspect");
    assert_eq!(after.len(), 2, "deleted header must be completely gone");
    assert_eq!(after[1].text, "Following paragraph below.");
    let _ = std::fs::remove_file(&out);
}

/// Failure: replacement text with Unicode characters absent from the original PDF font (e.g. Greek/Cyrillic)
/// either drops glyphs or fails to embed a subsetted TrueType fallback font with `/ToUnicode` for read-back.
#[test]
fn missing_glyphs_embed_subsetted_fallback_font_with_tounicode_roundtrip() {
    let pdf = TempPdf::new("text_edit_fallback.pdf", &pages(&[Page::new(sample_header_and_paragraph_stream())]));
    let reader = open_for_save(&pdf.0).expect("open");
    let blocks = inspect_page_blocks(&reader, 0).expect("inspect");
    let target = &blocks[0];
    // Mix ASCII + Greek (`Ω`, `α`, `β`) + Cyrillic (`П`) which Standard 14 Helvetica lacks -> triggers `Tuffy.ttf` subsetting!
    let unicode_text = "Report Ωαβ П 2027";
    let (_, layout) = preview_block_edit(&reader, 0, &target.id, unicode_text).expect("preview");
    assert!(layout.uses_fallback_font, "Greek/Cyrillic chars must activate bundled fallback subset");
    assert!(!layout.overflow);

    let out = pdf.0.with_file_name("text_edit_fallback_out.pdf");
    let map = reader.page_map().expect("map");
    let page_id = map.get(0).expect("p0").id();
    let repl = [TextReplacement {
        block_id: target.id.clone(),
        original_hash: target.original_hash,
        new_text: unicode_text.into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&reader, AppendDestination::NewFile(&out), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &reader,
            0,
            &repl,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("apply fallback edit");
        changes.write_object(page_id, Object::Dictionary(updated))?;
        Ok(())
    })
    .expect("rewrite");

    // Re-open and verify `/ToUnicode` CMap and `/FontFile2` survive rewrite, decode losslessly, AND remain
    // editable on a second pass (Round 6 SF3)!
    let reread = open_for_save(&out).expect("reopen");
    let after = inspect_page_blocks(&reread, 0).expect("re-inspect");
    assert_eq!(after[0].text, unicode_text, "subsetted fallback font must decode losslessly via /ToUnicode");
    assert!(after[0].editable, "reopened original+Tuffy fallback block must remain editable");
    let second_text = "Second ΣΔ 2028";
    let (_, layout2) = preview_block_edit(&reread, 0, &after[0].id, second_text).expect("second preview");
    assert!(!layout2.overflow);
    let out2 = pdf.0.with_file_name("text_edit_fallback_out2.pdf");
    let page_id2 = reread.page_map().expect("map2").get(0).expect("p0").id();
    let repl2 = [TextReplacement {
        block_id: after[0].id.clone(),
        original_hash: after[0].original_hash,
        new_text: second_text.into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&reread, AppendDestination::NewFile(&out2), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &reread,
            0,
            &repl2,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("apply second fallback edit");
        changes.write_object(page_id2, Object::Dictionary(updated))?;
        Ok(())
    })
    .expect("second rewrite");
    let reread2 = open_for_save(&out2).expect("reopen2");
    assert_eq!(inspect_page_blocks(&reread2, 0).expect("re-inspect2")[0].text, second_text);
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(&out2);
}

/// Failure: invisible OCR text (`Tr 3`), clipping-path text (`Tr 4..7`), or rotated/skewed text (`Tm` with b/c != 0)
/// is mistakenly marked editable instead of refused with an explicit reason.
#[test]
fn refuses_ocr_clipping_and_rotated_text_explicitly() {
    let stream = b"BT /F1 12 Tf 3 Tr 1 0 0 1 72 700 Tm (Invisible OCR layer) Tj ET\n\
                   q BT /F1 12 Tf 7 Tr 1 0 0 1 72 650 Tm (Clipped display title) Tj ET Q\n\
                   BT /F1 12 Tf 0 Tr 0.7 0.7 -0.7 0.7 72 600 Tm (Rotated diagonal label) Tj ET\n\
                   BT /F1 12 Tf 0 Tr 1 0 0 1 72 500 Tm (Normal editable line) Tj ET\n"
        .to_vec();
    let pdf = TempPdf::new("text_edit_refusals.pdf", &pages(&[Page::new(stream)]));
    let reader = open_for_save(&pdf.0).expect("open");
    let blocks = inspect_page_blocks(&reader, 0).expect("inspect");
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[0].refusal, Some(EditRefusal::InvisibleOcrText));
    assert!(!blocks[0].editable);
    assert_eq!(blocks[1].refusal, Some(EditRefusal::ClippingText));
    assert!(!blocks[1].editable);
    assert_eq!(blocks[2].refusal, Some(EditRefusal::NonAxisAlignedTransform));
    assert!(!blocks[2].editable);
    assert!(blocks[3].editable && blocks[3].refusal.is_none());
}

/// Failure: a PDF that puts multiple paragraphs inside a SINGLE `BT..ET` block corrupts sibling paragraphs
/// when one paragraph is replaced or stripped for live preview.
#[test]
fn single_bt_multi_block_page_splices_cleanly_without_corrupting_siblings() {
    let stream = b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Top paragraph.) Tj 0 -80 Td (Bottom paragraph.) Tj ET\n".to_vec();
    let pdf = TempPdf::new("text_edit_single_bt.pdf", &pages(&[Page::new(stream)]));
    let reader = open_for_save(&pdf.0).expect("open");
    let blocks = inspect_page_blocks(&reader, 0).expect("inspect");
    assert_eq!(blocks.len(), 2, "two distinct blocks separated by 80pt inside one BT..ET");
    assert!(blocks[0].editable && blocks[1].editable);

    let out = pdf.0.with_file_name("text_edit_single_bt_out.pdf");
    let map = reader.page_map().expect("map");
    let page_id = map.get(0).expect("p0").id();
    let repl = [TextReplacement {
        block_id: blocks[0].id.clone(),
        original_hash: blocks[0].original_hash,
        new_text: "Edited top.".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&reader, AppendDestination::NewFile(&out), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &reader,
            0,
            &repl,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("apply single-BT edit");
        changes.write_object(page_id, Object::Dictionary(updated))?;
        Ok(())
    })
    .expect("rewrite");

    let reread = open_for_save(&out).expect("reopen");
    let after = inspect_page_blocks(&reread, 0).expect("inspect");
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].text, "Edited top.");
    assert_eq!(after[1].text, "Bottom paragraph.");
    // B3: Untouched sibling after `0 -80 Td` must keep its EXACT x0 and baseline_y (never drift right by text width!).
    assert!(
        (after[1].bbox.x0 - blocks[1].bbox.x0).abs() < 0.1 && (after[1].geometry.first_baseline_y - blocks[1].geometry.first_baseline_y).abs() < 0.1,
        "sibling shifted: before=({}, {}), after=({}, {})",
        blocks[1].bbox.x0,
        blocks[1].geometry.first_baseline_y,
        after[1].bbox.x0,
        after[1].geometry.first_baseline_y
    );

    // Also verify `strip_block_for_preview` strips ONLY the target block for M4 artwork-only preview.
    let stripped = strip_block_for_preview(&reread, 0, &after[0].id).expect("strip");
    let stripped_str = String::from_utf8_lossy(&stripped[0]);
    assert!(!stripped_str.contains("Edited top."));
    assert!(stripped_str.contains("Bottom paragraph."));
    let _ = std::fs::remove_file(&out);
}

/// Failure: `recto_core::save::save` with staged text edits either appends instead of rewriting (leaving old text
/// bytes behind), lets a non-rewrite caller save text edits, or corrupts imported pages with fallback fonts.
#[test]
fn save_pipeline_forces_rewrite_and_preserves_text_edits_on_own_and_imported_pages() {
    use crate::save::{AddedFile, NoHooks, PageRef, SaveError, SaveHooks, SaveRequest, Target, Writer, save};
    struct NoRewrite;
    impl SaveHooks for NoRewrite {
        fn may_rewrite(&self) -> bool {
            false
        }
    }

    let main_pdf = TempPdf::new("text_save_main.pdf", &pages(&[Page::new(sample_header_and_paragraph_stream())]));
    let added_pdf = TempPdf::new("text_save_added.pdf", &pages(&[Page::new(sample_header_and_paragraph_stream())]));
    let main_stamp = recto_platform::file_stamp(&main_pdf.0).ok();
    let added_stamp = recto_platform::file_stamp(&added_pdf.0).ok();

    let main_blocks = inspect_file_page_blocks(&main_pdf.0, None, 0).expect("main blocks");
    let added_blocks = inspect_file_page_blocks(&added_pdf.0, None, 0).expect("added blocks");

    let repl_own = [TextReplacement {
        block_id: main_blocks[0].id.clone(),
        original_hash: main_blocks[0].original_hash,
        new_text: "Saved Header 2027".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    let repl_added = [TextReplacement {
        block_id: added_blocks[0].id.clone(),
        original_hash: added_blocks[0].original_hash,
        new_text: "Imported Ω Header".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    let page_refs = [
        PageRef {
            source: 0,
            page: 0,
            quarter_turns: 0,
        },
        PageRef {
            source: 1,
            page: 0,
            quarter_turns: 0,
        },
    ];
    let added_files = [AddedFile {
        path: &added_pdf.0,
        page_count: 1,
        stamp: added_stamp,
    }];
    let text_edits = [
        PageTextEdit {
            position: 0,
            replacements: &repl_own,
        },
        PageTextEdit {
            position: 1,
            replacements: &repl_added,
        },
    ];
    let req = SaveRequest {
        path: &main_pdf.0,
        stamp: main_stamp,
        file_pages: 1,
        pages: &page_refs,
        added: &added_files,
        highlights: &[],
        highlights_gone: &[],
        text_edits: &text_edits,
        box_edits: &[],
    };

    // Control-level caller (`may_rewrite() == false`) MUST be refused!
    let out = main_pdf.0.with_file_name("text_save_out.pdf");
    let err = save(&req, Target::NewFile(&out), None, &mut NoRewrite).unwrap_err();
    assert_eq!(err, SaveError::RewriteNotAllowed);
    assert!(!out.exists());

    // Full-level caller rewrites cleanly and both own-file and imported-page text edits read back verbatim.
    let outcome = save(&req, Target::NewFile(&out), None, &mut NoHooks).expect("save with text edits");
    assert_eq!(outcome.writer, Writer::Rewrite);
    assert_eq!(outcome.pages, 2);
    let out_p0 = inspect_file_page_blocks(&out, None, 0).expect("out p0");
    let out_p1 = inspect_file_page_blocks(&out, None, 1).expect("out p1");
    assert_eq!(out_p0[0].text, "Saved Header 2027");
    assert_eq!(out_p1[0].text, "Imported Ω Header");
    let raw = std::fs::read(&out).expect("raw bytes");
    assert!(!raw.windows(13).any(|w| w == b"Annual Report"), "old text must be absent after rewrite");
    let _ = std::fs::remove_file(&out);
}

/// Failure (Astra M3 B1): editing a visible block inside a shared `BT..ET` deletes a refused sibling (`3 Tr` OCR line).
#[test]
fn editing_visible_block_preserves_refused_ocr_sibling_in_same_bt() {
    let stream = b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Visible Heading) Tj 3 Tr 1 0 0 1 72 620 Tm (Hidden OCR Line) Tj ET\n".to_vec();
    let pdf = TempPdf::new("m3_b1_ocr_sibling.pdf", &pages(&[Page::new(stream)]));
    let reader = open_for_save(&pdf.0).unwrap();
    let blocks = inspect_page_blocks(&reader, 0).unwrap();
    let visible = blocks.iter().find(|b| b.text.contains("Visible Heading")).unwrap();
    let ocr = blocks.iter().find(|b| b.text.contains("Hidden OCR Line")).unwrap();
    assert!(visible.editable);
    assert!(!ocr.editable);
    assert_eq!(ocr.refusal, Some(EditRefusal::InvisibleOcrText));

    let out = pdf.0.with_file_name("m3_b1_ocr_sibling_out.pdf");
    let repls = vec![TextReplacement {
        block_id: visible.id.clone(),
        original_hash: visible.original_hash,
        new_text: "Updated Heading".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    let text_edits = vec![PageTextEdit {
        position: 0,
        replacements: &repls,
    }];
    let stamp = recto_platform::file_stamp(&pdf.0).ok();
    let req = crate::save::SaveRequest {
        path: &pdf.0,
        stamp,
        file_pages: 1,
        pages: &[crate::save::PageRef {
            source: 0,
            page: 0,
            quarter_turns: 0,
        }],
        added: &[],
        highlights: &[],
        highlights_gone: &[],
        text_edits: &text_edits,
        box_edits: &[],
    };
    struct Allow;
    impl crate::save::SaveHooks for Allow {
        fn may_rewrite(&self) -> bool {
            true
        }
    }
    crate::save::save(&req, crate::save::Target::NewFile(&out), None, &mut Allow).unwrap();
    let after = inspect_file_page_blocks(&out, None, 0).unwrap();
    assert!(after.iter().any(|b| b.text.contains("Updated Heading")), "after: {after:?}");
    assert!(after.iter().any(|b| b.text.contains("Hidden OCR Line")), "OCR sibling must survive: {after:?}");
    let _ = std::fs::remove_file(&out);
}

/// Failure (Astra M3 B3): translated CTM double-transforms emitted text coordinates, or whole-`BT..ET` replacement
/// inside `q..Q` drops persistent `Tf` state needed by a following `BT..ET`.
#[test]
fn translated_ctm_and_persistent_state_across_bt_survive_rewrite() {
    let stream = b"q 1 0 0 1 50 40 cm\n\
      BT /F1 12 Tf 1 0 0 1 22 660 Tm (First Line) Tj ET\n\
      BT 1 0 0 1 22 580 Tm (Second Inherited) Tj ET\n\
      Q\n"
    .to_vec();
    let pdf = TempPdf::new("m3_b3_ctm_state.pdf", &pages(&[Page::new(stream)]));
    let reader = open_for_save(&pdf.0).unwrap();
    let blocks = inspect_page_blocks(&reader, 0).unwrap();
    let first = blocks.iter().find(|b| b.text == "First Line").unwrap();
    assert!((first.geometry.left_x - 72.0).abs() < 0.5, "page-space x0 = 50 + 22 = 72");
    assert!((first.geometry.first_baseline_y - 700.0).abs() < 0.5, "page-space y = 40 + 660 = 700");

    let out = pdf.0.with_file_name("m3_b3_ctm_state_out.pdf");
    let repls = vec![TextReplacement {
        block_id: first.id.clone(),
        original_hash: first.original_hash,
        new_text: "Replaced Line".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    let text_edits = vec![PageTextEdit {
        position: 0,
        replacements: &repls,
    }];
    let stamp = recto_platform::file_stamp(&pdf.0).ok();
    let req = crate::save::SaveRequest {
        path: &pdf.0,
        stamp,
        file_pages: 1,
        pages: &[crate::save::PageRef {
            source: 0,
            page: 0,
            quarter_turns: 0,
        }],
        added: &[],
        highlights: &[],
        highlights_gone: &[],
        text_edits: &text_edits,
        box_edits: &[],
    };
    struct Allow;
    impl crate::save::SaveHooks for Allow {
        fn may_rewrite(&self) -> bool {
            true
        }
    }
    crate::save::save(&req, crate::save::Target::NewFile(&out), None, &mut Allow).unwrap();

    let after = inspect_file_page_blocks(&out, None, 0).unwrap();
    let replaced = after.iter().find(|b| b.text == "Replaced Line").expect("replaced present");
    let second = after.iter().find(|b| b.text == "Second Inherited").expect("second present");
    assert!(
        (replaced.geometry.left_x - 72.0).abs() < 0.5,
        "must NOT double-translate to 122: got {}",
        replaced.geometry.left_x
    );
    assert!(
        (replaced.geometry.first_baseline_y - 700.0).abs() < 0.5,
        "must NOT double-translate y: got {}",
        replaced.geometry.first_baseline_y
    );
    assert!(second.editable, "second BT must keep inherited /F1 12 Tf: {second:?}");
    let _ = std::fs::remove_file(&out);
}

/// Failure (Astra M3 B4, B5, B9, B10, SF5, SF7): narrow page panics on `clamp`, Symbol font treated as WinAnsi,
/// inherited imported `/Resources` wiped when embedding fallback font, whitespace-only replacement deletes text,
/// or horizontal overflow / named `/ActualText` property passes.
#[test]
#[allow(clippy::disallowed_methods)]
fn hostile_bounds_symbol_font_actual_text_narrow_page_and_inherited_imported_resources() {
    use lopdf::{Document, Stream, content::Content, content::Operation};

    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let f1 = doc.add_object(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"Type1".to_vec())),
        ("BaseFont", Object::Name(b"Helvetica".to_vec())),
    ]));
    let sym = doc.add_object(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"Type1".to_vec())),
        ("BaseFont", Object::Name(b"Symbol".to_vec())),
    ]));
    let prop_actual = doc.add_object(Dictionary::from_iter(vec![("ActualText", Object::string_literal("Alt"))]));
    let resources = Dictionary::from_iter(vec![
        (
            "Font",
            Object::Dictionary(Dictionary::from_iter(vec![("F1", Object::Reference(f1)), ("F2", Object::Reference(sym))])),
        ),
        (
            "Properties",
            Object::Dictionary(Dictionary::from_iter(vec![("P1", Object::Reference(prop_actual))])),
        ),
    ]);
    let ops = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(10.0)]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 4.into(), 60.into()]),
            Operation::new("Tj", vec![Object::string_literal("Hi")]),
            Operation::new("ET", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F2".to_vec()), Object::Real(10.0)]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 4.into(), 40.into()]),
            Operation::new("Tj", vec![Object::string_literal("abc")]),
            Operation::new("ET", vec![]),
            Operation::new("BDC", vec![Object::Name(b"Span".to_vec()), Object::Name(b"P1".to_vec())]),
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(10.0)]),
            Operation::new("Tm", vec![1.into(), 0.into(), 0.into(), 1.into(), 4.into(), 20.into()]),
            Operation::new("Tj", vec![Object::string_literal("Tagged")]),
            Operation::new("ET", vec![]),
            Operation::new("EMC", vec![]),
        ],
    };
    let cid = doc.add_object(Stream::new(Dictionary::new(), ops.encode().unwrap()));
    let pid = doc.add_object(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Page".to_vec())),
        ("Parent", Object::Reference(pages_id)),
        ("MediaBox", Object::Array(vec![0.into(), 0.into(), 40.into(), 80.into()])),
        ("Contents", Object::Reference(cid)),
    ]));
    doc.objects.insert(
        pages_id,
        Object::Dictionary(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Pages".to_vec())),
            ("Kids", Object::Array(vec![Object::Reference(pid)])),
            ("Count", Object::Integer(1)),
            ("Resources", Object::Dictionary(resources)),
        ])),
    );
    let catalog = doc.add_object(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Catalog".to_vec())),
        ("Pages", Object::Reference(pages_id)),
    ]));
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let imp_pdf = TempPdf::new("m3_b5_imp.pdf", &bytes);

    let reader = open_for_save(&imp_pdf.0).unwrap();
    let blocks = inspect_page_blocks(&reader, 0).unwrap();
    let hi = blocks.iter().find(|b| b.text == "Hi").unwrap();
    assert!(hi.editable);
    let sym_blk = blocks
        .iter()
        .find(|b| b.geometry.first_baseline_y > 35.0 && b.geometry.first_baseline_y < 45.0)
        .unwrap();
    assert!(!sym_blk.editable, "Symbol font must not be editable: {sym_blk:?}");
    let tagged_blk = blocks.iter().find(|b| b.text == "Tagged").unwrap();
    assert_eq!(tagged_blk.refusal, Some(EditRefusal::TaggedPdfStructure));
    assert!(matches!(preview_block_edit(&reader, 0, &hi.id, "   "), Err(TextEditError::UnsupportedText(_))));
    let (_, layout) = preview_block_edit(&reader, 0, &hi.id, "WWWWWWWWWWWW").unwrap();
    assert!(layout.overflow, "wide text on narrow 40pt page must report overflow");

    let base_pdf = TempPdf::new(
        "m3_b5_base.pdf",
        &pages(&[Page::new(b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Base) Tj ET\n".to_vec())]),
    );
    let out_path = base_pdf.0.with_file_name("m3_b5_out.pdf");
    let _ = std::fs::remove_file(&out_path);
    let base_stamp = recto_platform::file_stamp(&base_pdf.0).ok();
    let imp_stamp = recto_platform::file_stamp(&imp_pdf.0).ok();
    let repls = vec![TextReplacement {
        block_id: hi.id.clone(),
        original_hash: hi.original_hash,
        new_text: "Ω".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    let text_edits = vec![PageTextEdit {
        position: 1,
        replacements: &repls,
    }];
    let req = crate::save::SaveRequest {
        path: &base_pdf.0,
        stamp: base_stamp,
        file_pages: 1,
        pages: &[
            crate::save::PageRef {
                source: 0,
                page: 0,
                quarter_turns: 0,
            },
            crate::save::PageRef {
                source: 1,
                page: 0,
                quarter_turns: 0,
            },
        ],
        added: &[crate::save::AddedFile {
            path: &imp_pdf.0,
            page_count: 1,
            stamp: imp_stamp,
        }],
        highlights: &[],
        highlights_gone: &[],
        text_edits: &text_edits,
        box_edits: &[],
    };
    struct Allow;
    impl crate::save::SaveHooks for Allow {
        fn may_rewrite(&self) -> bool {
            true
        }
    }
    crate::save::save(&req, crate::save::Target::NewFile(&out_path), None, &mut Allow).unwrap();
    let saved_doc = Document::load(&out_path).unwrap();
    let p2_id = *saved_doc.get_pages().get(&2).unwrap();
    let p2_dict = saved_doc.get_dictionary(p2_id).unwrap();
    let res_dict = p2_dict.get(b"Resources").unwrap().as_dict().unwrap();
    assert!(res_dict.has(b"Properties"), "inherited /Properties must be preserved on imported page");
    let font_dict = res_dict.get(b"Font").unwrap().as_dict().unwrap();
    assert!(
        font_dict.has(b"F1") && font_dict.has(b"F2"),
        "existing /F1 and /F2 must survive fallback embedding"
    );
    assert!(font_dict.has(b"RectoF0"), "fallback font must be added");
    let out_blocks = inspect_file_page_blocks(&out_path, None, 1).unwrap();
    assert!(out_blocks.iter().any(|b| b.text == "Ω"), "out_blocks: {out_blocks:?}");
    let _ = std::fs::remove_file(&out_path);
}

/// Failure: (B3) `q`/`Q` fails to scope text state or emitted replacements inherit `3 Tr` (invisible OCR);
/// (B5) own-file inherited direct `/Resources` vanish during page-tree rebuild with fallback font;
/// (B9) preview allows obstacle overlap that Save later refuses;
/// (B10) unknown `/Differences` falls back to ASCII or Standard-14 bold reuses regular widths;
/// (SF5) untagged document with unknown named `/Properties` in `BDC` fails open.
#[test]
fn round2_gstate_own_inherited_resources_b9_preview_b10_fonts_and_sf5_properties() {
    use lopdf::Document;
    use recto_testpdf::Object as Raw;

    // 1) B3: `q` saves text state (`3 Tr` + `5 Tc`) and `Q` restores it; bare `3 Tr` before a visible block
    // never makes our rewritten replacement invisible because `emit_layout_ops` explicitly emits `0 Tr` & `0 Tc`.
    let gstate_stream = b"q BT /F1 12 Tf 3 Tr 5 Tc 1 0 0 1 72 720 Tm (Scoped OCR) Tj ET Q\n\
                          BT /F1 12 Tf 1 0 0 1 72 680 Tm (Visible after Q) Tj ET\n\
                          BT /F1 12 Tf 3 Tr 1 0 0 1 72 640 Tm (Bare OCR) Tj ET\n\
                          BT /F1 12 Tf 0 Tr 1 0 0 1 72 600 Tm (Visible after bare OCR) Tj ET\n"
        .to_vec();
    let gstate_pdf = TempPdf::new("text_edit_r2_gstate.pdf", &pages(&[Page::new(gstate_stream)]));
    let r = open_for_save(&gstate_pdf.0).unwrap();
    let blocks = inspect_page_blocks(&r, 0).unwrap();
    assert_eq!(blocks.len(), 4);
    assert!(!blocks[0].editable && blocks[0].refusal == Some(EditRefusal::InvisibleOcrText));
    assert!(blocks[1].editable, "Q must restore render_mode=0 so block 1 is visible & editable");
    assert_eq!(blocks[1].style.char_spacing, 0.0, "Q must restore Tc=0");
    assert!(!blocks[2].editable && blocks[2].refusal == Some(EditRefusal::InvisibleOcrText));
    assert!(blocks[3].editable);

    let out_gstate = gstate_pdf.0.with_file_name("text_edit_r2_gstate_out.pdf");
    let pid = r.page_map().unwrap().get(0).unwrap().id();
    let repl = [TextReplacement {
        block_id: blocks[3].id.clone(),
        original_hash: blocks[3].original_hash,
        new_text: "Still visible!".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&r, AppendDestination::NewFile(&out_gstate), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(&r, 0, &repl, |obj| changes.add_object(obj), |e| TextEditError::RewriteFailed(format!("{e:?}")))
            .expect("rewrite after bare OCR");
        changes.write_object(pid, Object::Dictionary(updated))?;
        Ok(())
    })
    .unwrap();
    let after_g = inspect_file_page_blocks(&out_gstate, None, 0).unwrap();
    assert!(
        after_g.iter().any(|b| b.text == "Still visible!" && b.editable),
        "rewritten block after bare 3 Tr must stay visible (render_mode 0): {after_g:?}"
    );
    let _ = std::fs::remove_file(&out_gstate);

    // 2) B5: Own-file page inheriting direct `/Resources` from parent `/Pages` node during rewrite (page delete +
    // Unicode fallback font) must retain inherited fonts & `/Properties`.
    let own_inh_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict(
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /Resources << /Font << /F1 5 0 R /F2 6 0 R >> /Properties << /Keep << /Tag (ok) >> >> >> >>".into(),
        ),
        Raw::Dict("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 7 0 R >>".into()),
        Raw::Dict("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 8 0 R >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Own inherited page) Tj ET".to_vec(),
        },
        Raw::Stream {
            dict: String::new(),
            data: b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Page two to delete) Tj ET".to_vec(),
        },
    ]);
    let own_inh = TempPdf::new("text_edit_r2_own_inh.pdf", &own_inh_bytes);
    let inh_blocks = inspect_file_page_blocks(&own_inh.0, None, 0).unwrap();
    let out_inh = own_inh.0.with_file_name("text_edit_r2_own_inh_out.pdf");
    let repls = [TextReplacement {
        block_id: inh_blocks[0].id.clone(),
        original_hash: inh_blocks[0].original_hash,
        new_text: "Ω".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    let text_edits = [PageTextEdit {
        // Reordering page 2 before page 1 places edited original page 0 at output position 1 and forces `new_tree = Some(...)`!
        position: 1,
        replacements: &repls,
    }];
    let req = crate::save::SaveRequest {
        path: &own_inh.0,
        stamp: recto_platform::file_stamp(&own_inh.0).ok(),
        file_pages: 2,
        pages: &[
            crate::save::PageRef {
                source: 0,
                page: 1,
                quarter_turns: 0,
            },
            crate::save::PageRef {
                source: 0,
                page: 0,
                quarter_turns: 0,
            },
        ],
        added: &[],
        highlights: &[],
        highlights_gone: &[],
        text_edits: &text_edits,
        box_edits: &[],
    };
    struct Allow;
    impl crate::save::SaveHooks for Allow {
        fn may_rewrite(&self) -> bool {
            true
        }
    }
    crate::save::save(&req, crate::save::Target::NewFile(&out_inh), None, &mut Allow).unwrap();
    let saved_doc = Document::load(&out_inh).unwrap();
    let p2_id = *saved_doc.get_pages().get(&2).unwrap();
    let p2_dict = saved_doc.get_dictionary(p2_id).unwrap();
    let res = p2_dict.get(b"Resources").unwrap().as_dict().unwrap();
    assert!(res.has(b"Properties"), "own-file inherited /Properties must survive page-tree rebuild");
    let fonts = res.get(b"Font").unwrap().as_dict().unwrap();
    assert!(
        fonts.has(b"F1") && fonts.has(b"F2") && fonts.has(b"RectoF0"),
        "own-file inherited /F1, /F2 and new /RectoF0 must all be present"
    );
    let _ = std::fs::remove_file(&out_inh);

    // 3) B10 (unknown /Differences glyph name + Helvetica-Bold wider than Helvetica) & SF5 (unknown named property fails closed).
    let b10_sf5_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FBold 5 0 R /FDiff 6 0 R >> >> /Contents 7 0 R >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [65 /unknownCustomGlyph] >> >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"BT /FReg 12 Tf 1 0 0 1 72 700 Tm (MMMMMMMM) Tj ET\n\
                    BT /FBold 12 Tf 1 0 0 1 72 660 Tm (MMMMMMMM) Tj ET\n\
                    BT /FDiff 12 Tf 1 0 0 1 72 620 Tm (AAA) Tj ET\n\
                    /Span /MissingProp BDC BT /FReg 12 Tf 1 0 0 1 72 580 Tm (Hidden prop text) Tj ET EMC\n"
                .to_vec(),
        },
    ]);
    let b10_pdf = TempPdf::new("text_edit_r2_b10_sf5.pdf", &b10_sf5_bytes);
    let r2 = open_for_save(&b10_pdf.0).unwrap();
    let b2 = inspect_page_blocks(&r2, 0).unwrap();
    assert_eq!(b2.len(), 4);
    // Helvetica-Bold `M` (833) is identical to Helvetica `M` (833); check `A` or `m` — wait: let's check `b2[2]` & `b2[3]`!
    assert!(
        !b2[2].editable && b2[2].refusal == Some(EditRefusal::UnmappedEncoding),
        "unknown /Differences glyph must NOT fall back to ASCII"
    );
    assert!(
        !b2[3].editable && b2[3].refusal == Some(EditRefusal::TaggedPdfStructure),
        "unknown named /Properties in untagged doc must fail closed"
    );

    // 4) B10 width check: Helvetica-Bold `bbbbbbbb` (611*8) must be strictly wider than Helvetica `bbbbbbbb` (556*8).
    let width_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FBold 5 0 R >> >> /Contents 6 0 R >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"BT /FReg 12 Tf 1 0 0 1 72 700 Tm (bbbbbbbb) Tj ET\n\
                    BT /FBold 12 Tf 1 0 0 1 72 660 Tm (bbbbbbbb) Tj ET\n"
                .to_vec(),
        },
    ]);
    let w_pdf = TempPdf::new("text_edit_r2_bold_widths.pdf", &width_bytes);
    let rw = open_for_save(&w_pdf.0).unwrap();
    let bw = inspect_page_blocks(&rw, 0).unwrap();
    assert!(
        bw[1].bbox.width() > bw[0].bbox.width() + 4.0,
        "Helvetica-Bold must use bold AFM widths (regular={}, bold={})",
        bw[0].bbox.width(),
        bw[1].bbox.width()
    );

    // 5) B9: Preview must reject an obstacle overlap BEFORE Save (`layout.overflow == true`).
    let obs_stream = b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Short) Tj ET\n\
                       120 695 20 20 re f\n"
        .to_vec();
    let obs_pdf = TempPdf::new("text_edit_r2_preview_obs.pdf", &pages(&[Page::new(obs_stream)]));
    let ro = open_for_save(&obs_pdf.0).unwrap();
    let bo = inspect_page_blocks(&ro, 0).unwrap();
    let (_, obs_layout) = preview_block_edit(&ro, 0, &bo[0].id, "Short text crossing obstacle").unwrap();
    assert!(obs_layout.overflow, "preview must catch obstacle overlap before Save");

    // 6) Round 3 Blocking #2 (mixed styles refused), #3 (polygonal W/W* clip refused & rect clip clamps),
    // #4 (scaled CTM Tc/Tw + nonuniform Tm refused), and SF3 (/Differences glyph width remap).
    let r3_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FBold 5 0 R /FSwap 6 0 R >> >> /Contents 7 0 R >>".into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".into()),
        // SF3: Swap byte 105 ('i') -> /W (944 width, NOT 'i''s 222!).
        Raw::Dict(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [105 /W] >> >>"
                .into(),
        ),
        Raw::Stream {
            dict: String::new(),
            data: b"BT /FReg 12 Tf 1 0 0 1 72 740 Tm (Plain ) Tj /FBold 12 Tf (Bold) Tj ET\n\
                    q 72 680 m 200 680 l 140 710 l W n BT /FReg 12 Tf 1 0 0 1 72 690 Tm (Poly clipped) Tj ET Q\n\
                    q 70 630 80 30 re W n BT /FReg 12 Tf 1 0 0 1 72 640 Tm (Cell) Tj ET Q\n\
                    BT /FReg 12 Tf 2 0 0 1 72 580 Tm (Stretched Tm) Tj ET\n\
                    q 2 0 0 2 0 0 cm BT /FReg 6 Tf 2 Tc 1 0 0 1 36 260 Tm (ABCD) Tj ET Q\n\
                    BT /FSwap 12 Tf 1 0 0 1 72 460 Tm (iiii) Tj ET\n"
                .to_vec(),
        },
    ]);
    let r3_pdf = TempPdf::new("text_edit_r3.pdf", &r3_bytes);
    let r3 = open_for_save(&r3_pdf.0).unwrap();
    let b3 = inspect_page_blocks(&r3, 0).unwrap();
    assert_eq!(b3.len(), 6, "blocks: {b3:?}");
    // #2: Mixed regular + bold on same line must be refused!
    assert!(!b3[0].editable && b3[0].refusal == Some(EditRefusal::ComplexContentStructure));
    // #3a: Polygonal W n clip must be refused as ClippingText!
    assert!(!b3[1].editable && b3[1].refusal == Some(EditRefusal::ClippingText));
    // #3b: Rectangular `70 630 80 30 re W n` clip clamps right_x <= 150 so long replacement overflows preview!
    assert!(b3[2].editable);
    let (_, clip_layout) = preview_block_edit(&r3, 0, &b3[2].id, "This text exceeds the 80pt rectangular clip").unwrap();
    assert!(clip_layout.overflow, "rectangular clip must bound preview");
    // #4a: Nonuniform `2 0 0 1 Tm` must be refused!
    assert!(!b3[3].editable && b3[3].refusal == Some(EditRefusal::NonAxisAlignedTransform));
    // #4b: At 2x CTM with `2 Tc`, page-space `char_spacing` must be 4.0 (2 * 2); preview DIFFERENT equal-width
    // text ("DCBA") so it actually exercises reflow (not the return-to-original shortcut), rewrite it, and verify
    // the reopened PDF preserves `char_spacing == 4.0` and matching width!
    assert!(b3[4].editable);
    assert!((b3[4].style.char_spacing - 4.0).abs() < 0.01, "scaled Tc={}", b3[4].style.char_spacing);
    let (_, scaled_layout) = preview_block_edit(&r3, 0, &b3[4].id, "DCBA").unwrap();
    assert!(!scaled_layout.overflow);
    assert!(
        (scaled_layout.used_bbox.width() - b3[4].bbox.width()).abs() < 0.5,
        "reflow width ({}) must match inspected page-space width ({}) at 2x CTM + Tc",
        scaled_layout.used_bbox.width(),
        b3[4].bbox.width()
    );
    let out_scaled = r3_pdf.0.with_file_name("text_edit_r3_scaled_out.pdf");
    let r3_pid = r3.page_map().unwrap().get(0).unwrap().id();
    let repl_scaled = [TextReplacement {
        block_id: b3[4].id.clone(),
        original_hash: b3[4].original_hash,
        new_text: "DCBA".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&r3, AppendDestination::NewFile(&out_scaled), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &r3,
            0,
            &repl_scaled,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("rewrite scaled Tc block");
        changes.write_object(r3_pid, Object::Dictionary(updated))?;
        Ok(())
    })
    .unwrap();
    let after_scaled = inspect_file_page_blocks(&out_scaled, None, 0).unwrap();
    let dcba = after_scaled.iter().find(|b| b.text == "DCBA").expect("rewritten DCBA");
    assert!((dcba.style.char_spacing - 4.0).abs() < 0.05, "reopened Tc={}", dcba.style.char_spacing);
    assert!((dcba.bbox.width() - b3[4].bbox.width()).abs() < 0.5);
    let _ = std::fs::remove_file(&out_scaled);

    // SF3: `iiii` mapped to `/W` via `/Differences` must measure `W` width (4 * 944 * 12 / 1000 = 45.3pt), not `i` (10.6pt)!
    assert_eq!(b3[5].text, "WWWW");
    assert!(b3[5].bbox.width() > 40.0, "swapped /W width must use W's AFM width, got {}", b3[5].bbox.width());

    // 7) Round 4 regressions: cross-stream `re W` + `n`, text clip mode 7 persisting past `ET`, `/DeviceRGB cs 1 0 0 scn`
    // vs unsupported `/CS1 cs` color space, negative `Tz`, Bézier curve obstacle, and indirect `/Differences` array.
    let r4_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FIndDiff 5 0 R >> >> /Contents [7 0 R 8 0 R] >>".into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Dict(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences 6 0 R >> >>".into(),
        ),
        Raw::Dict("[65 /unknownIndirectGlyph]".into()),
        // Stream 1 opens a sub-page clip `70 680 60 30 re W` closed by `n` in Stream 2!
        Raw::Stream {
            dict: String::new(),
            data: b"q 70 680 60 30 re W".to_vec(),
        },
        // Stream 2 closes the clip, draws clipped text, then tests ET text-clip mode 7, cs/scn RGB vs unsupported CS, negative Tz, curve obstacle, and indirect /Differences.
        Raw::Stream {
            dict: String::new(),
            data: b" n BT /FReg 12 Tf 1 0 0 1 72 690 Tm (Clip1) Tj ET Q\n\
                    q BT /FReg 12 Tf 7 Tr 1 0 0 1 72 640 Tm (Mask) Tj ET BT /FReg 12 Tf 0 Tr 1 0 0 1 72 595 Tm (AfterMask) Tj ET Q\n\
                    q /DeviceRGB cs 1 0 0 scn BT /FReg 12 Tf 1 0 0 1 72 550 Tm (RedBlock) Tj ET Q\n\
                    q /CS1 cs 0.5 scn BT /FReg 12 Tf 1 0 0 1 72 505 Tm (SpotBlock) Tj ET Q\n\
                    BT /FReg 12 Tf -100 Tz 1 0 0 1 72 460 Tm (MirrorTz) Tj ET\n\
                    BT /FReg 12 Tf 100 Tz 1 0 0 1 72 410 Tm (Short) Tj ET\n\
                    115 405 m 120 425 130 425 140 405 c S\n\
                    BT /FIndDiff 12 Tf 1 0 0 1 72 350 Tm (AAA) Tj ET\n"
                .to_vec(),
        },
    ]);
    let r4_pdf = TempPdf::new("text_edit_r4.pdf", &r4_bytes);
    let r4 = open_for_save(&r4_pdf.0).unwrap();
    let b4 = inspect_page_blocks(&r4, 0).unwrap();
    // Cross-stream rectangular clip (60pt wide) must clamp `Clip1` preview!
    let clip1 = b4.iter().find(|b| b.text == "Clip1").expect("Clip1");
    assert!(clip1.editable);
    assert!(preview_block_edit(&r4, 0, &clip1.id, "Too wide for cross-stream clip").unwrap().1.overflow);
    // `AfterMask` follows `7 Tr ... ET` in same `q..Q`, so it MUST be refused as ClippingText!
    let after_mask = b4.iter().find(|b| b.text == "AfterMask").expect("AfterMask");
    assert!(!after_mask.editable && after_mask.refusal == Some(EditRefusal::ClippingText));
    // `/DeviceRGB cs 1 0 0 scn` captures red RGB color accurately; `/CS1 cs` is refused!
    let red = b4.iter().find(|b| b.text == "RedBlock").expect("RedBlock");
    assert!(red.editable && red.style.color == TextColor::Rgb([1.0, 0.0, 0.0]));
    let spot = b4.iter().find(|b| b.text == "SpotBlock").expect("SpotBlock");
    assert!(!spot.editable && spot.refusal == Some(EditRefusal::ComplexContentStructure));
    // Negative `Tz` is refused!
    let mirror = b4.iter().find(|b| b.text == "MirrorTz").expect("MirrorTz");
    assert!(!mirror.editable && mirror.refusal == Some(EditRefusal::NonAxisAlignedTransform));
    // Bézier curve obstacle blocks `Short` expansion in preview!
    let short_curve = b4.iter().find(|b| b.text == "Short").expect("Short");
    assert!(preview_block_edit(&r4, 0, &short_curve.id, "Short text crossing curve").unwrap().1.overflow);
    // Indirect `/Differences` array with unknown glyph name refuses editing!
    let ind_diff = b4.last().expect("indirect diff block");
    assert!(!ind_diff.editable && ind_diff.refusal == Some(EditRefusal::UnmappedEncoding));

    // 8) Round 5 regressions: cross-stream split `BT 7 Tr (Mask) Tj` + `ET` in stream 2, trailing `/CS1 cs 0.5 scn`
    // preserved inside `BT..ET`, negative `Tc` non-positive advance refused (both at inspection and on narrower
    // replacement in reflow), unresolved `/Differences` with partial `/ToUnicode` refused, and `Tz < 1.0` refused.
    let r5_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FBrokenDiff 7 0 R >> >> /Contents [5 0 R 6 0 R] >>"
                .into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"q BT /FReg 12 Tf 7 Tr 1 0 0 1 72 720 Tm (SplitMask) Tj".to_vec(),
        },
        Raw::Stream {
            dict: String::new(),
            data: b" ET BT /FReg 12 Tf 0 Tr 1 0 0 1 72 670 Tm (AfterSplitMask) Tj ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 600 Tm (KeepTrailColor) Tj /CS1 cs 0.5 scn ET Q\n\
                    BT /FReg 12 Tf -20 Tc 1 0 0 1 72 540 Tm (NegTc) Tj ET\n\
                    BT /FReg 12 Tf -2 Tc 1 0 0 1 72 490 Tm (WW) Tj ET\n\
                    BT /FReg 12 Tf 0 Tc 0.5 Tz 1 0 0 1 72 440 Tm (TinyTz) Tj ET\n\
                    BT /FBrokenDiff 12 Tf 100 Tz 1 0 0 1 72 390 Tm (AB) Tj ET\n"
                .to_vec(),
        },
        // Unresolved indirect `/Differences 99 0 R` paired with a partial `/ToUnicode` mapping only `A` (0x41).
        Raw::Dict(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences 99 0 R >> /ToUnicode 8 0 R >>"
                .into(),
        ),
        Raw::Stream {
            dict: String::new(),
            data: b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <00> <FF> endcodespacerange 1 beginbfchar <41> <0041> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end".to_vec(),
        },
    ]);
    let r5_pdf = TempPdf::new("text_edit_r5.pdf", &r5_bytes);
    let r5 = open_for_save(&r5_pdf.0).unwrap();
    let b5 = inspect_page_blocks(&r5, 0).unwrap();
    let after_split = b5.iter().find(|b| b.text == "AfterSplitMask").expect("AfterSplitMask");
    assert!(!after_split.editable && after_split.refusal == Some(EditRefusal::ClippingText));
    let neg_tc = b5.iter().find(|b| b.text == "NegTc").expect("NegTc");
    assert!(!neg_tc.editable && neg_tc.refusal == Some(EditRefusal::ComplexContentStructure));
    // `WW` has wide glyphs (~11.3pt) that survive mild `-2 Tc` (~9.3pt > 75%), but replacing with narrow `ii`
    // (~2.66pt) yields advance `0.66pt < 75%` and MUST be rejected by reflow!
    let ww_neg = b5.iter().find(|b| b.text == "WW").expect("WW");
    assert!(ww_neg.editable);
    assert!(matches!(preview_block_edit(&r5, 0, &ww_neg.id, "ii"), Err(TextEditError::UnsupportedText(_))));
    let tiny_tz = b5.iter().find(|b| b.text == "TinyTz").expect("TinyTz");
    assert!(!tiny_tz.editable && tiny_tz.refusal == Some(EditRefusal::NonAxisAlignedTransform));
    // Unresolved `/Differences` with partial `/ToUnicode` must stay unreliable (refused as UnmappedEncoding).
    let broken_diff = b5.last().expect("broken diff block");
    assert!(!broken_diff.editable && broken_diff.refusal == Some(EditRefusal::UnmappedEncoding));
    let trail_blk = b5.iter().find(|b| b.text == "KeepTrailColor").expect("KeepTrailColor");
    assert!(trail_blk.editable);
    let out_r5 = r5_pdf.0.with_file_name("text_edit_r5_out.pdf");
    let r5_pid = r5.page_map().unwrap().get(0).unwrap().id();
    let repl_r5 = [TextReplacement {
        block_id: trail_blk.id.clone(),
        original_hash: trail_blk.original_hash,
        new_text: "EditedColor".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&r5, AppendDestination::NewFile(&out_r5), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &r5,
            0,
            &repl_r5,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("rewrite keeping trailing color");
        changes.write_object(r5_pid, Object::Dictionary(updated))?;
        Ok(())
    })
    .unwrap();
    let doc_r5 = Document::load(&out_r5).unwrap();
    let content_r5 = String::from_utf8_lossy(&doc_r5.get_page_content(*doc_r5.get_pages().get(&1).unwrap())).to_string();
    assert!(
        content_r5.contains("/CS1 cs") && content_r5.contains("0.5 scn"),
        "trailing /CS1 cs 0.5 scn inside BT..ET must survive replacement: {content_r5}"
    );
    let _ = std::fs::remove_file(&out_r5);

    // 9) Round 6 regressions:
    // - Blocking #5: `/CS1 cs 0.5 scn` before `BT` followed by `0 g (Text) Tj ET` must re-emit `0 g` after whole-BT rewrite.
    // - Blocking #6: `-10 Tc` with `"WWWWWWWWWW"` refused; mild `-0.5 Tc` catches painted-extent clip overflow; backwards `TJ` refused.
    // - SF1: Symbolic font (`Flags=4`) with unresolved `/Differences` + partial `/ToUnicode` refused.
    // - SF2: Indirect Form XObject `/BBox` blocks expansion; unknown `Do /MissingXO` refuses uncertain expansion.
    // - SF4: Incremental op-limit cap rejects >200k ops without full AST allocation, and trailing garbage still fails strict decode.
    let r6_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FSymBroken 5 0 R >> /XObject << /FInd 9 0 R >> >> /Contents 8 0 R >>"
                .into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Dict(
            "<< /Type /Font /Subtype /Type1 /BaseFont /CustomSym /FirstChar 65 /LastChar 65 /Widths [600] /FontDescriptor 6 0 R /Encoding << /Type /Encoding /Differences 99 0 R >> /ToUnicode 7 0 R >>"
                .into(),
        ),
        Raw::Dict("<< /Type /FontDescriptor /FontName /CustomSym /Flags 4 >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <00> <FF> endcodespacerange 1 beginbfchar <41> <0041> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end".to_vec(),
        },
        Raw::Stream {
            dict: String::new(),
            data: b"q /CS1 cs 0.5 scn BT /FReg 12 Tf 0 g 1 0 0 1 72 720 Tm (SpotToGray) Tj ET 72 700 40 10 re f Q\n\
                    q BT /FReg 12 Tf -10 Tc 1 0 0 1 72 650 Tm (WWWWWWWWWW) Tj ET Q\n\
                    q 72 585 108.5 30 re W n BT /FReg 12 Tf -0.5 Tc 1 0 0 1 72 600 Tm (WW) Tj ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 540 Tm [(Back) 900 (Ward)] TJ ET Q\n\
                    q BT /FSymBroken 12 Tf 1 0 0 1 72 480 Tm (A) Tj ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 420 Tm (NearForm) Tj ET /FInd Do Q\n"
                .to_vec(),
        },
        Raw::Stream {
            dict: "/Type /XObject /Subtype /Form /BBox 10 0 R".into(),
            data: Vec::new(),
        },
        Raw::Dict("[135 415 200 435]".into()),
    ]);
    let r6_pdf = TempPdf::new("text_edit_r6.pdf", &r6_bytes);
    let r6 = open_for_save(&r6_pdf.0).unwrap();
    let b6 = inspect_page_blocks(&r6, 0).unwrap();
    // B5: replacing `SpotToGray` must emit `0 g` after `Q` so the subsequent filled rect stays gray, not `/CS1`!
    let spot_to_gray = b6.iter().find(|b| b.text == "SpotToGray").expect("SpotToGray");
    assert!(spot_to_gray.editable);
    let out_r6 = r6_pdf.0.with_file_name("text_edit_r6_out.pdf");
    let r6_pid = r6.page_map().unwrap().get(0).unwrap().id();
    let repl_r6 = [TextReplacement {
        block_id: spot_to_gray.id.clone(),
        original_hash: spot_to_gray.original_hash,
        new_text: "EditedGray".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&r6, AppendDestination::NewFile(&out_r6), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &r6,
            0,
            &repl_r6,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("rewrite SpotToGray");
        changes.write_object(r6_pid, Object::Dictionary(updated))?;
        Ok(())
    })
    .unwrap();
    let doc_r6 = Document::load(&out_r6).unwrap();
    let content_r6 = String::from_utf8_lossy(&doc_r6.get_page_content(*doc_r6.get_pages().get(&1).unwrap())).to_string();
    let q_pos = content_r6.find("EditedGray").expect("EditedGray emitted");
    let after_edit = &content_r6[q_pos..];
    let rect_pos = after_edit.find("72 700 40 10 re").expect("subsequent rect");
    assert!(
        after_edit[..rect_pos].contains("0 g"),
        "0 g must be restored after Q when pre-BT color space was /CS1: {after_edit}"
    );
    let _ = std::fs::remove_file(&out_r6);

    // B6: `-10 Tc` overlapping `W`s refused at inspection; `-0.5 Tc` catches painted-extent overflow in 108.5pt clip
    // (`cursor = 108.3pt` fits, `painted_right = 108.8pt > 108.5pt` overflows!); backwards `TJ` refused.
    let overlap_w = b6.iter().find(|b| b.text == "WWWWWWWWWW").expect("WWWWWWWWWW");
    assert!(!overlap_w.editable && overlap_w.refusal == Some(EditRefusal::ComplexContentStructure));
    let mild_w = b6.iter().find(|b| b.text == "WW").expect("mild WW");
    assert!(mild_w.editable);
    assert!(preview_block_edit(&r6, 0, &mild_w.id, "WWWWWWWWWW").unwrap().1.overflow);
    let back_tj = b6.iter().find(|b| b.text.contains("Back")).expect("BackWard");
    assert!(!back_tj.editable && back_tj.refusal == Some(EditRefusal::ComplexContentStructure));
    // SF1: Symbolic font with unresolved `/Differences` + partial `/ToUnicode` is refused!
    let sym_broken = b6.iter().find(|b| b.text == "A").expect("symbolic broken");
    assert!(!sym_broken.editable && sym_broken.refusal == Some(EditRefusal::UnmappedEncoding));
    // SF2: Indirect Form XObject `/BBox 10 0 R` at x=135..200 clamps `NearForm`'s right bound (instead of 540pt)
    // and forces wrapping rather than overlapping the indirect XObject!
    let near_form = b6.iter().find(|b| b.text == "NearForm").expect("NearForm");
    assert!(
        near_form.geometry.right_x <= 135.0,
        "indirect Form XObject BBox must clamp right_x <= 135, got {}",
        near_form.geometry.right_x
    );
    assert!(
        preview_block_edit(&r6, 0, &near_form.id, "NearForm crossing indirect XObject")
            .unwrap()
            .1
            .lines
            .len()
            >= 3
    );

    // SF2 (unknown XObject refuses uncertain expansion) & SF4 (incremental 200k-op cap & strict trailing rejection).
    let unk_xo = TempPdf::new(
        "text_edit_unk_xo.pdf",
        &pages(&[Page::new(b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Boxed) Tj ET /MissingXO Do".to_vec())]),
    );
    let r_unk = open_for_save(&unk_xo.0).unwrap();
    let b_unk = inspect_page_blocks(&r_unk, 0).unwrap();
    assert!(preview_block_edit(&r_unk, 0, &b_unk[0].id, "Boxed expanded wider").unwrap().1.overflow);

    let mut huge_ops = Vec::with_capacity(420_000);
    for _ in 0..200_005 {
        huge_ops.extend_from_slice(b"Q\n");
    }
    let huge_pdf = TempPdf::new("text_edit_huge_ops.pdf", &pages(&[Page::new(huge_ops)]));
    let r_huge = open_for_save(&huge_pdf.0).unwrap();
    assert!(matches!(inspect_page_blocks(&r_huge, 0), Err(TextEditError::TooComplex(_))));
    let trail_pdf = TempPdf::new(
        "text_edit_trail_bad.pdf",
        &pages(&[Page::new(b"BT /F1 12 Tf (Ok) Tj ET (unterminated".to_vec())]),
    );
    let r_trail = open_for_save(&trail_pdf.0).unwrap();
    assert!(matches!(inspect_page_blocks(&r_trail, 0), Err(TextEditError::UnreadablePage)));

    // 10) Round 7 regressions:
    // - Blocking #2: Backwards TJ overprinting `[(Hi) 222 (i there)] TJ` and consecutive `[(Hi) 40 40 40 (i)] TJ`
    //   refused, while normal kerning `[(AV) 70 (A)] TJ` stays editable.
    // - Blocking #3: Tight leading `/F1 12 Tf 7 TL` permits single-line edit but refuses multi-line `H\nH`.
    // - Significant #4: Reversed Form `/BBox [200 435 135 415]` still normalizes and clamps `NearRevForm`.
    // - Significant #5: External `ABCDEF+Tuffy` mixed with Helvetica is refused; 256-font page refuses fallback.
    let r7_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FExtTuffy 5 0 R >> /XObject << /FRev 9 0 R >> >> /Contents 8 0 R >>"
                .into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        // Externally authored Type0 font named `ABCDEF+Tuffy` (NOT RectoPDF's `/RectoF*` `+RectoTuffy`!).
        Raw::Dict(
            "<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+Tuffy /Encoding /Identity-H /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>".into(),
        ),
        Raw::Dict(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+Tuffy /DW 500 /W [1 [600]] >>".into(),
        ),
        Raw::Stream {
            dict: String::new(),
            data: b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfchar <0001> <0058> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end".to_vec(),
        },
        Raw::Stream {
            dict: String::new(),
            data: b"q BT /FReg 12 Tf 1 0 0 1 72 740 Tm [(Hi) 222 (i there)] TJ ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 700 Tm [(Hi) 40 40 40 (i cum)] TJ ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 660 Tm [(AV) 70 (A)] TJ ET Q\n\
                    q BT /FReg 12 Tf 7 TL 1 0 0 1 72 600 Tm (TightLead) Tj ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 520 Tm (Mix) Tj /FExtTuffy 12 Tf <0001> Tj ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 420 Tm (RevForm) Tj ET /FRev Do Q\n"
                .to_vec(),
        },
        Raw::Stream {
            dict: "/Type /XObject /Subtype /Form /BBox [200 435 135 415]".into(),
            data: Vec::new(),
        },
    ]);
    let r7_pdf = TempPdf::new("text_edit_r7.pdf", &r7_bytes);
    let r7 = open_for_save(&r7_pdf.0).unwrap();
    let b7 = inspect_page_blocks(&r7, 0).unwrap();
    let tj_overprint = b7.iter().find(|b| b.text.contains("there")).expect("TJ 222");
    assert!(!tj_overprint.editable && tj_overprint.refusal == Some(EditRefusal::ComplexContentStructure));
    let tj_cum = b7.iter().find(|b| b.text.contains("cum")).expect("TJ cumulative");
    assert!(!tj_cum.editable && tj_cum.refusal == Some(EditRefusal::ComplexContentStructure));
    let tj_kern_ok = b7.iter().find(|b| b.text == "AVA").expect("normal AVA kerning");
    assert!(tj_kern_ok.editable, "normal 70-unit AV kerning must remain editable");
    let tight = b7.iter().find(|b| b.text == "TightLead").expect("TightLead");
    assert!(tight.editable);
    assert!(!preview_block_edit(&r7, 0, &tight.id, "OneLine").unwrap().1.overflow);
    assert!(
        matches!(preview_block_edit(&r7, 0, &tight.id, "H\nH"), Err(TextEditError::UnsupportedText(_))),
        "tight 7pt leading on 12pt font must reject multi-line reflow"
    );
    let ext_tuffy_mix = b7.iter().find(|b| b.text.contains("Mix")).expect("Mix+ExtTuffy");
    assert!(
        !ext_tuffy_mix.editable && ext_tuffy_mix.refusal == Some(EditRefusal::ComplexContentStructure),
        "external +Tuffy font mixed with Helvetica must NOT receive fallback exemption"
    );
    let near_rev = b7.iter().find(|b| b.text == "RevForm").expect("RevForm");
    assert!(
        near_rev.geometry.right_x <= 135.0,
        "reversed Form BBox [200 435 135 415] must normalize and clamp right_x <= 135, got {}",
        near_rev.geometry.right_x
    );

    // SF5 part 2: Page with 256 existing `/Font` resources refuses adding a 257th fallback font at preview!
    let mut font_entries = String::new();
    for i in 0..256 {
        use std::fmt::Write as _;
        let _ = write!(font_entries, "/F{i:03} 4 0 R ");
    }
    let full_fonts_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << {font_entries}>> >> /Contents 5 0 R >>"
        )),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"BT /F000 12 Tf 1 0 0 1 72 700 Tm (FullFonts) Tj ET".to_vec(),
        },
    ]);
    let ff_pdf = TempPdf::new("text_edit_256_fonts.pdf", &full_fonts_bytes);
    let r_ff = open_for_save(&ff_pdf.0).unwrap();
    let b_ff = inspect_page_blocks(&r_ff, 0).unwrap();
    assert!(b_ff[0].editable);
    // Plain ASCII edit uses `/F000` (no fallback needed) -> succeeds!
    assert!(!preview_block_edit(&r_ff, 0, &b_ff[0].id, "Still ASCII").unwrap().1.overflow);
    // Fallback Unicode edit would require a 257th font resource -> refused at preview!
    assert!(matches!(
        preview_block_edit(&r_ff, 0, &b_ff[0].id, "Needs Ω"),
        Err(TextEditError::TooComplex(_))
    ));

    // 11) Round 8–9 regressions:
    // - R8 B1 / R9 SF3: Numeric-only `[222] TJ` between `Tj` ops refuses the text object in O(runs) time.
    // - R8 B2 / R9 SF4: Actual Tuffy glyph vertical extents (`ɣ\nŮ` = 14.41pt at 12pt) are rejected at `14 TL`
    //   (above default 13.2pt!) and accepted at `15 TL`, AND remain re-editable after save + reopen!
    // - R9 B1 & B2: Untouched tall-ascent font uses resolved indirect `/Ascent`/`/FontBBox` for its run bbox so
    //   a replacement above it cannot silently overlap, and unresolvable indirect vertical metrics fail closed.
    // - R8 SF4: 255 ordinary font names + 1 oversized (>128 byte) font name still hits the 256-font cap.
    let r8_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FTall 6 0 R >> >> /Contents 5 0 R >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"q BT /FReg 12 Tf 1 0 0 1 72 720 Tm (Hi) Tj [222] TJ (i there) Tj ET Q\n\
                    q BT /FReg 12 Tf 14 TL 1 0 0 1 72 640 Tm (Lead14) Tj ET Q\n\
                    q BT /FReg 12 Tf 15 TL 1 0 0 1 72 560 Tm (Lead15) Tj ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 470 Tm (AboveTall) Tj ET Q\n\
                    q BT /FTall 100 Tf 1 0 0 1 72 350 Tm (T) Tj ET Q\n"
                .to_vec(),
        },
        // `/FTall` has indirect `/Ascent 8 0 R` (= 1100) and indirect `/FontBBox [0 0 1000 9 0 R]` (= 1100):
        // at 100pt baseline 350, its true top reaches 350 + 110 = 460pt (only 10pt below `AboveTall` at y=470)!
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /FontDescriptor 7 0 R >>".into()),
        Raw::Dict("<< /Type /FontDescriptor /FontName /Helvetica /Ascent 8 0 R /FontBBox [0 0 1000 9 0 R] >>".into()),
        Raw::Dict("1100".into()),
        Raw::Dict("1100".into()),
    ]);
    let r8_pdf = TempPdf::new("text_edit_r8.pdf", &r8_bytes);
    let r8 = open_for_save(&r8_pdf.0).unwrap();
    let b8 = inspect_page_blocks(&r8, 0).unwrap();
    let num_tj = b8.iter().find(|b| b.text.contains("there")).expect("numeric-only TJ");
    assert!(
        !num_tj.editable && num_tj.refusal == Some(EditRefusal::ComplexContentStructure),
        "numeric-only [222] TJ must taint surrounding runs in the same BT"
    );
    let lead14 = b8.iter().find(|b| b.text == "Lead14").expect("Lead14");
    assert!(
        matches!(preview_block_edit(&r8, 0, &lead14.id, "ɣ\nŮ"), Err(TextEditError::UnsupportedText(_))),
        "ɣ\\nŮ (14.41pt combined glyph extent at 12pt) must be rejected even at 14pt leading (above default 13.2pt)"
    );
    let lead15 = b8.iter().find(|b| b.text == "Lead15").expect("Lead15");
    assert!(
        !preview_block_edit(&r8, 0, &lead15.id, "ɣ\nŮ").unwrap().1.overflow,
        "ɣ\\nŮ must succeed at 15pt leading"
    );
    // R9 SF4: Save fallback-only multiline `ɣ\nŮ` at `15 TL`, reopen, and verify a second multiline edit succeeds!
    let out_r9 = r8_pdf.0.with_file_name("text_edit_r9_fallback_multiline.pdf");
    let r8_pid = r8.page_map().unwrap().get(0).unwrap().id();
    let repl_r9 = [TextReplacement {
        block_id: lead15.id.clone(),
        original_hash: lead15.original_hash,
        new_text: "ɣ\nŮ".into(),
        style: TextStyleOverride::default(),
        added_rect: None,
    }];
    lopdf::rewrite_atomically(&r8, AppendDestination::NewFile(&out_r9), RewriteOptions::new(), |changes| {
        let updated = apply_page_text_edits(
            &r8,
            0,
            &repl_r9,
            |obj| changes.add_object(obj),
            |e| TextEditError::RewriteFailed(format!("{e:?}")),
        )
        .expect("rewrite fallback multiline");
        changes.write_object(r8_pid, Object::Dictionary(updated))?;
        Ok(())
    })
    .unwrap();
    let r9_re = open_for_save(&out_r9).unwrap();
    let b9_re = inspect_page_blocks(&r9_re, 0).unwrap();
    let reopened_fb = b9_re.iter().find(|b| b.text.contains('ɣ') && b.text.contains('Ů')).expect("reopened ɣ Ů");
    assert!(reopened_fb.editable, "reopened fallback-only multiline block must remain editable");
    assert!(
        !preview_block_edit(&r9_re, 0, &reopened_fb.id, "ɣa\nŮb").unwrap().1.overflow,
        "reopened fallback-only multiline ɣa\\nŮb at 15pt leading must remain re-editable"
    );
    let _ = std::fs::remove_file(&out_r9);

    // R9 B1 & B2: `FTall` at baseline 350 with indirect Ascent=1100 reaches y=460, so `AboveTall` at y=470 cannot
    // expand downward onto line 2 (baseline 455, bottom 452 < 460)!
    let tall_blk = b8.iter().find(|b| b.text == "T").expect("FTall T");
    assert!(
        tall_blk.bbox.y1 >= 459.5,
        "indirect Ascent 1100 at 100pt must extend bbox.y1 to 460, got {}",
        tall_blk.bbox.y1
    );
    let above_tall = b8.iter().find(|b| b.text == "AboveTall").expect("AboveTall");
    assert!(
        preview_block_edit(&r8, 0, &above_tall.id, "Line1\nLine2").unwrap().1.overflow,
        "replacement line overlapping untouched tall-ascent sibling must overflow"
    );

    let mut oversized_fonts = String::new();
    for i in 0..255 {
        use std::fmt::Write as _;
        let _ = write!(oversized_fonts, "/F{i:03} 4 0 R ");
    }
    let long_name = "Z".repeat(140);
    oversized_fonts.push_str(&format!("/{long_name} 4 0 R "));
    let of_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << {oversized_fonts}>> >> /Contents 5 0 R >>"
        )),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"BT /F000 12 Tf 1 0 0 1 72 700 Tm (OverFont) Tj ET".to_vec(),
        },
    ]);
    let of_pdf = TempPdf::new("text_edit_255_plus_oversized.pdf", &of_bytes);
    let r_of = open_for_save(&of_pdf.0).unwrap();
    let b_of = inspect_page_blocks(&r_of, 0).unwrap();
    assert!(b_of[0].editable);
    assert!(
        matches!(preview_block_edit(&r_of, 0, &b_of[0].id, "Needs Ω"), Err(TextEditError::TooComplex(_))),
        "255 ordinary + 1 oversized font name must still enforce the 256-font cap"
    );

    // 12) Round 10 regressions:
    // - Blocking #1: Explicit ascent 3200 (> 3000) at 100pt baseline 140 reaches y=460 (not truncated to 440!),
    //   blocking `AboveHuge` at y=470 from expanding onto line 2; and unresolved `/FontDescriptor 99 0 R` fails closed.
    // - Blocking #2: Forged `/RectoF0` with `/BaseFont /ABCDEF+RectoTuffy` (lacking verified Tuffy `/FontFile2`)
    //   is NOT granted fallback mixed-style exemption.
    let r10_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FHuge 6 0 R /RectoF0 8 0 R >> >> /Contents 5 0 R >>"
                .into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"q BT /FReg 12 Tf 1 0 0 1 72 470 Tm (AboveHuge) Tj ET Q\n\
                    q BT /FHuge 100 Tf 1 0 0 1 72 140 Tm (H) Tj ET Q\n\
                    q BT /FReg 12 Tf 1 0 0 1 72 600 Tm (Forge) Tj /RectoF0 12 Tf <0001> Tj ET Q\n"
                .to_vec(),
        },
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /FontDescriptor 7 0 R >>".into()),
        Raw::Dict("<< /Type /FontDescriptor /FontName /Helvetica /Ascent 3200 /FontBBox [0 0 1000 3200] >>".into()),
        // Forged `/RectoF0` WITH `/CIDToGIDMap /Identity`, exact matching `/W [1 [636]]`, and a real embedded
        // Tuffy subset for `'A'` (advance 1302, identical advance & bbox to `'∀'` U+2200!), but whose `/ToUnicode`
        // claims `<0001>` maps to `'∀'` (`<2200>`): MUST reach canonical subset byte comparison and fail!
        Raw::Dict(
            "<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+RectoTuffy /Encoding /Identity-H /DescendantFonts [9 0 R] /ToUnicode 10 0 R >>".into(),
        ),
        Raw::Dict(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+RectoTuffy /CIDToGIDMap /Identity /FontDescriptor 11 0 R /DW 500 /W [1 [636]] >>"
                .into(),
        ),
        Raw::Stream {
            dict: String::new(),
            data: b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfchar <0001> <2200> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end".to_vec(),
        },
        Raw::Dict("<< /Type /FontDescriptor /FontName /ABCDEF+RectoTuffy /FontFile2 12 0 R >>".into()),
        Raw::Stream {
            dict: "/Filter /FlateDecode".into(),
            data: super::fonts::FallbackFontSubset::build(&['A'].into_iter().collect(), 1)
                .expect("subset A")
                .font_file2_flate,
        },
    ]);
    let r10_pdf = TempPdf::new("text_edit_r10.pdf", &r10_bytes);
    let r10 = open_for_save(&r10_pdf.0).unwrap();
    let b10 = inspect_page_blocks(&r10, 0).unwrap();
    let huge_blk = b10.iter().find(|b| b.text == "H").expect("FHuge H");
    assert!(
        huge_blk.bbox.y1 >= 459.5,
        "Ascent 3200 at 100pt baseline 140 must reach y=460, got {}",
        huge_blk.bbox.y1
    );
    let above_huge = b10.iter().find(|b| b.text == "AboveHuge").expect("AboveHuge");
    assert!(
        preview_block_edit(&r10, 0, &above_huge.id, "Line1\nLine2").unwrap().1.overflow,
        "Ascent 3200 (> 3000) sibling must not be truncated and must block overlapping line 2"
    );
    let forged_fb = b10.iter().find(|b| b.text.contains("Forge")).expect("Forged RectoTuffy");
    assert!(
        !forged_fb.editable && forged_fb.refusal == Some(EditRefusal::ComplexContentStructure),
        "forged /RectoF0 +RectoTuffy with mismatched embedded glyph outline must NOT receive fallback exemption"
    );

    // R13: Canonical subset for `'A'` (expected width 636) with altered `/W [1 [637]]` MUST NOT receive fallback exemption!
    let bad_w_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /RectoF0 6 0 R >> >> /Contents 5 0 R >>".into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"q BT /FReg 12 Tf 1 0 0 1 72 600 Tm (BadW) Tj /RectoF0 12 Tf <0001> Tj ET Q\n".to_vec(),
        },
        Raw::Dict(
            "<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+RectoTuffy /Encoding /Identity-H /DescendantFonts [7 0 R] /ToUnicode 8 0 R >>".into(),
        ),
        Raw::Dict(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+RectoTuffy /CIDToGIDMap /Identity /FontDescriptor 9 0 R /DW 636 /W [1 [637]] >>"
                .into(),
        ),
        Raw::Stream {
            dict: String::new(),
            data: b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfchar <0001> <0041> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end".to_vec(),
        },
        Raw::Dict("<< /Type /FontDescriptor /FontName /ABCDEF+RectoTuffy /FontFile2 10 0 R >>".into()),
        Raw::Stream {
            dict: "/Filter /FlateDecode".into(),
            data: super::fonts::FallbackFontSubset::build(&['A'].into_iter().collect(), 1)
                .expect("subset A")
                .font_file2_flate,
        },
    ]);
    let bad_w_pdf = TempPdf::new("text_edit_r13_bad_w.pdf", &bad_w_bytes);
    let r_bad_w = open_for_save(&bad_w_pdf.0).unwrap();
    let b_bad_w = inspect_page_blocks(&r_bad_w, 0).unwrap();
    let bad_w_blk = b_bad_w.iter().find(|b| b.text.contains("BadW")).expect("BadW");
    assert!(
        !bad_w_blk.editable && bad_w_blk.refusal == Some(EditRefusal::ComplexContentStructure),
        "canonical subset with off-by-1 /W [1 [637]] instead of exact 636 must NOT receive fallback exemption"
    );

    // R11 B1 & B2:
    // - Unresolved `/FontDescriptor 99 0 R` & dangling indirect `/Ascent 99 0 R` fail closed AND freeze `max_bbox`
    //   upward too (so replacing `Normal` with tall `Ů` overflows upward instead of expanding into unverified space!).
    // - Type0 parent `/FontDescriptor` cannot shadow a dangling or taller descendant CIDFont `/FontDescriptor`!
    let unres_fd_bytes = recto_testpdf::build(&[
        Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
        Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        Raw::Dict(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /FReg 4 0 R /FUnres 6 0 R /FBadMet 7 0 R /FShadow0 9 0 R >> >> /Contents 5 0 R >>"
                .into(),
        ),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        Raw::Stream {
            dict: String::new(),
            data: b"q BT /FReg 12 Tf 1 0 0 1 72 600 Tm (Normal) Tj ET Q\n\
                    q BT /FUnres 12 Tf 1 0 0 1 72 400 Tm (BrokenDesc) Tj ET Q\n\
                    q BT /FBadMet 12 Tf 1 0 0 1 72 260 Tm (BadMetric) Tj ET Q\n\
                    q BT /FShadow0 12 Tf 1 0 0 1 72 150 Tm <0001> Tj ET Q\n"
                .to_vec(),
        },
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /FontDescriptor 99 0 R >>".into()),
        Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /FontDescriptor 8 0 R >>".into()),
        Raw::Dict("<< /Type /FontDescriptor /FontName /Helvetica /Ascent 99 0 R >>".into()),
        // Type0 font with a valid parent `/FontDescriptor 10 0 R` shadowing a dangling descendant `/FontDescriptor 99 0 R`!
        Raw::Dict(
            "<< /Type /Font /Subtype /Type0 /BaseFont /Shadow /Encoding /Identity-H /FontDescriptor 10 0 R /DescendantFonts [11 0 R] /ToUnicode 12 0 R >>"
                .into(),
        ),
        Raw::Dict("<< /Type /FontDescriptor /FontName /Shadow /Ascent 850 >>".into()),
        Raw::Dict(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Shadow /FontDescriptor 99 0 R /DW 500 /W [1 [500]] >>".into(),
        ),
        Raw::Stream {
            dict: String::new(),
            data: b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfchar <0001> <0041> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end".to_vec(),
        },
    ]);
    let unres_pdf = TempPdf::new("text_edit_unres_fd.pdf", &unres_fd_bytes);
    let r_unres = open_for_save(&unres_pdf.0).unwrap();
    let b_unres = inspect_page_blocks(&r_unres, 0).unwrap();
    let broken_fd = b_unres.iter().find(|b| b.text == "BrokenDesc").expect("BrokenDesc");
    assert!(!broken_fd.editable && broken_fd.refusal == Some(EditRefusal::UnmappedEncoding));
    let bad_metric = b_unres.iter().find(|b| b.text == "BadMetric").expect("BadMetric");
    assert!(
        !bad_metric.editable && bad_metric.refusal == Some(EditRefusal::UnmappedEncoding),
        "dangling indirect FontDescriptor Ascent must fail closed"
    );
    let shadow_t0 = b_unres.iter().find(|b| b.text == "A").expect("Shadow Type0");
    assert!(
        !shadow_t0.editable && shadow_t0.refusal == Some(EditRefusal::UnmappedEncoding),
        "Type0 parent FontDescriptor must not shadow dangling descendant CIDFont FontDescriptor"
    );
    let normal_on_unres = b_unres.iter().find(|b| b.text == "Normal").expect("Normal");
    assert!(
        preview_block_edit(&r_unres, 0, &normal_on_unres.id, "Normal expanded much wider")
            .unwrap()
            .1
            .overflow
    );
    // R11 B2: Tall `Ů` (11.41pt ascent > 10.2pt default) must ALSO overflow upward when geometry is frozen!
    assert!(
        preview_block_edit(&r_unres, 0, &normal_on_unres.id, "Ů").unwrap().1.overflow,
        "tall Ů must not expand upward past frozen max_bbox.y1 on unverified-geometry pages"
    );
}
