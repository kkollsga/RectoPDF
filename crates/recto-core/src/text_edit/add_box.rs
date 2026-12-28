//! **Add Text Box (`recto-core::text_edit::add_box`)** (Edit Mode M5).
//!
//! Creates new editable text boxes on blank pages, scanned image pages, or regular PDF pages
//! using the exact same M3/M4 font, style, pure-Rust reflow, bundled `Tuffy.ttf` fallback subsetting,
//! and `lopdf` copy-on-write content-stream engine.

use super::inspect::decode_page;
use super::model::{
    BlockGeometry, BlockKind, EditableBlock, MAX_EDIT_TEXT_BYTES, PdfRect, ReflowLayout, TextAlign, TextColor, TextEditError, TextStyle, TextStyleOverride,
};
use super::reflow::reflow_block_with_style;
use super::style_fonts::{STD14_FONT_PREFIX, resolve_override_font};
use lopdf::IndexedReader;
use lopdf::content::Operation;
use sha2::{Digest, Sha256};

/// Deterministic ID prefix for user/agent-added text boxes (never collides with inspected `blk-*` IDs).
pub const ADDED_BLOCK_PREFIX: &str = "add-";
/// Minimum added text box width in PDF points.
pub const MIN_ADDED_BOX_WIDTH_PT: f32 = 16.0;
/// Minimum added text box height in PDF points.
pub const MIN_ADDED_BOX_HEIGHT_PT: f32 = 10.0;
/// Default font size in PDF points for a newly placed text box when no size override is provided.
pub const DEFAULT_ADDED_FONT_SIZE_PT: f32 = 12.0;

#[must_use]
pub fn is_added_block_id(id: &str) -> bool {
    id.starts_with(ADDED_BLOCK_PREFIX) && id.len() == 20 && id[4..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Converts a PDF-point rectangle `[x0, y0, x1, y1]` to canonical tenths of a point.
#[must_use]
pub fn rect_to_tenths(r: PdfRect) -> [i32; 4] {
    [
        (r.x0 * 10.0).round() as i32,
        (r.y0 * 10.0).round() as i32,
        (r.x1 * 10.0).round() as i32,
        (r.y1 * 10.0).round() as i32,
    ]
}

/// Converts canonical tenths of a point back to [`PdfRect`].
#[must_use]
pub fn tenths_to_rect(t: [i32; 4]) -> PdfRect {
    PdfRect::new(t[0] as f32 / 10.0, t[1] as f32 / 10.0, t[2] as f32 / 10.0, t[3] as f32 / 10.0)
}

/// Generates a deterministic `"add-<16hex>"` block ID from the box coordinates and a caller nonce.
#[must_use]
pub fn make_added_block_id(rect_tenths: [i32; 4], nonce: u64) -> String {
    let mut h = Sha256::new();
    for v in rect_tenths {
        h.update(v.to_le_bytes());
    }
    h.update(nonce.to_le_bytes());
    let d = h.finalize();
    let mut out = String::with_capacity(20);
    out.push_str(ADDED_BLOCK_PREFIX);
    for b in &d[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Validates finite, non-degenerate added text box geometry (without requiring containment in a later cropped box).
pub fn validate_added_rect_geometry(rect_tenths: [i32; 4]) -> Result<PdfRect, TextEditError> {
    let raw = tenths_to_rect(rect_tenths);
    if ![raw.x0, raw.y0, raw.x1, raw.y1].iter().all(|v| v.is_finite() && v.abs() <= 1_000_000.0) {
        return Err(TextEditError::RewriteFailed("text box coordinates aren't finite".into()));
    }
    let rect = PdfRect::new(raw.x0.min(raw.x1), raw.y0.min(raw.y1), raw.x0.max(raw.x1), raw.y0.max(raw.y1));
    if rect.width() < MIN_ADDED_BOX_WIDTH_PT || rect.height() < MIN_ADDED_BOX_HEIGHT_PT {
        return Err(TextEditError::RewriteFailed("text box is too small".into()));
    }
    Ok(rect)
}

/// Validates that a newly placed added text box rectangle is finite, non-degenerate, and fits within `page_box`.
pub fn validate_added_rect(rect_tenths: [i32; 4], page_box: PdfRect) -> Result<PdfRect, TextEditError> {
    let rect = validate_added_rect_geometry(rect_tenths)?;
    if rect.x0 < page_box.x0 - 2.0 || rect.y0 < page_box.y0 - 2.0 || rect.x1 > page_box.x1 + 2.0 || rect.y1 > page_box.y1 + 2.0 {
        return Err(TextEditError::RewriteFailed("text box extends outside the page".into()));
    }
    Ok(rect)
}

/// Builds a synthetic [`EditableBlock`] representing an added text box so it flows through the exact
/// same M3/M4 font resolution, pure-Rust reflow, glyph shaping, and live UI editor as inspected blocks.
pub fn synthetic_added_block(
    id: String,
    rect_tenths: [i32; 4],
    page_box: PdfRect,
    style_override: &TextStyleOverride,
) -> Result<(EditableBlock, TextStyleOverride), TextEditError> {
    synthetic_added_block_inner(id, rect_tenths, page_box, style_override, true)
}

/// Like [`synthetic_added_block`], but permits boxes already committed before a subsequent CropBox narrowed
/// the visible page frame so previously validated added text remains ordinary clippable PDF content (Astra M5 S11).
pub fn synthetic_added_block_clippable(
    id: String,
    rect_tenths: [i32; 4],
    page_box: PdfRect,
    style_override: &TextStyleOverride,
) -> Result<(EditableBlock, TextStyleOverride), TextEditError> {
    synthetic_added_block_inner(id, rect_tenths, page_box, style_override, false)
}

fn synthetic_added_block_inner(
    id: String,
    rect_tenths: [i32; 4],
    page_box: PdfRect,
    style_override: &TextStyleOverride,
    check_page_bounds: bool,
) -> Result<(EditableBlock, TextStyleOverride), TextEditError> {
    if !is_added_block_id(&id) {
        return Err(TextEditError::RewriteFailed("invalid added text box ID".into()));
    }
    let rect = if check_page_bounds {
        validate_added_rect(rect_tenths, page_box)?
    } else {
        validate_added_rect_geometry(rect_tenths)?
    };
    let effective_page_box = if check_page_bounds { page_box } else { page_box.union(rect) };
    let font_size = style_override.font_size().unwrap_or(DEFAULT_ADDED_FONT_SIZE_PT);
    let line_height = (font_size * 1.25).max(font_size + 1.0);
    let first_baseline_y = (rect.y1 - font_size * 0.9).max(rect.y0);

    // Ensure a concrete default font (Standard 14 Helvetica) when the caller did not specify an embedded font.
    let mut effective_override = style_override.clone();
    if effective_override.font.is_none() {
        effective_override.font = Some(format!("{STD14_FONT_PREFIX}Helvetica"));
    }

    let color = style_override.color_rgb.map_or(TextColor::Gray(0.0), |rgb| {
        TextColor::Rgb([
            ((rgb >> 16) & 0xFF) as f32 / 255.0,
            ((rgb >> 8) & 0xFF) as f32 / 255.0,
            (rgb & 0xFF) as f32 / 255.0,
        ])
    });

    let style = TextStyle {
        font_name: b"Helvetica".to_vec(),
        font_size,
        char_spacing: 0.0,
        word_spacing: 0.0,
        horiz_scale: 100.0,
        rise: 0.0,
        color,
        line_height,
        align: TextAlign::Left,
        first_line_indent: 0.0,
    };

    let block = EditableBlock {
        id,
        original_hash: [0u8; 8],
        kind: BlockKind::Paragraph,
        bbox: rect,
        max_bbox: rect,
        geometry: BlockGeometry {
            page_box: effective_page_box,
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            left_x: rect.x0,
            right_x: rect.x1,
            first_baseline_y,
        },
        text: String::new(),
        original_lines: 1,
        style,
        editable: true,
        refusal: None,
        op_spans: Vec::new(),
    };
    Ok((block, effective_override))
}

/// Previews and validates adding a new text box on `page_index` (0-based), honoring any staged `box_override`
/// so placement, preview, and Save validate against the exact same effective page box (Astra M5 S5 + S15).
pub fn preview_added_text_box(
    reader: &IndexedReader,
    page_index: usize,
    id: String,
    rect_tenths: [i32; 4],
    text: &str,
    style: &TextStyleOverride,
    box_override: Option<crate::page_box::PageBoxEdit>,
) -> Result<(EditableBlock, ReflowLayout, TextStyleOverride), TextEditError> {
    preview_added_text_box_with_clip(reader, page_index, id, rect_tenths, text, style, box_override, false)
}

/// Like [`preview_added_text_box`], allowing an already-committed box that extends past a later CropBox
/// to be re-edited when `allow_clipped` is true (Astra M5 S11 + S15).
#[allow(clippy::too_many_arguments)]
pub fn preview_added_text_box_with_clip(
    reader: &IndexedReader,
    page_index: usize,
    id: String,
    rect_tenths: [i32; 4],
    text: &str,
    style: &TextStyleOverride,
    box_override: Option<crate::page_box::PageBoxEdit>,
    allow_clipped: bool,
) -> Result<(EditableBlock, ReflowLayout, TextStyleOverride), TextEditError> {
    if text.len() > MAX_EDIT_TEXT_BYTES {
        return Err(TextEditError::TextTooLong);
    }
    let page = decode_page(reader, page_index)?;
    if !page.streams.is_empty() {
        let _ = super::rewrite::checked_isolation_qs(&page.streams)?;
    }
    let eff_box = box_override.map_or(page.page_box, |b| {
        let v = b.visible_box_pt();
        PdfRect::new(v[0], v[1], v[2], v[3])
    });
    let (block, eff_override) = synthetic_added_block_inner(id, rect_tenths, eff_box, style, !allow_clipped)?;
    let resolved = resolve_override_font(&page.fonts, &block, &eff_override)?;
    let layout = reflow_block_with_style(&block, resolved.font_info(), resolved.force_fallback(), &eff_override, text)?;
    if layout.overflow {
        return Err(TextEditError::Overflow {
            overflow_lines: layout.overflow_lines,
            overflow_chars: layout.overflow_chars,
        });
    }
    Ok((block, layout, eff_override))
}

/// Plans one added text box replacement, collecting any needed Standard 14 or fallback chars.
pub(crate) fn plan_added_box(
    page: &super::inspect::DecodedPage,
    repl: &super::model::TextReplacement,
    rect_tenths: [i32; 4],
    box_override: Option<crate::page_box::PageBoxEdit>,
    needed_std14: &mut std::collections::BTreeSet<String>,
    fallback_chars: &mut std::collections::HashSet<char>,
) -> Result<(EditableBlock, ReflowLayout, TextStyle, Option<String>), TextEditError> {
    let eff_box = box_override.map_or(page.page_box, |b| {
        let v = b.visible_box_pt();
        PdfRect::new(v[0], v[1], v[2], v[3])
    });
    let (syn_block, eff_override) = synthetic_added_block_clippable(repl.block_id.clone(), rect_tenths, eff_box, &repl.style)?;
    let resolved = resolve_override_font(&page.fonts, &syn_block, &eff_override)?;
    let layout = reflow_block_with_style(&syn_block, resolved.font_info(), resolved.force_fallback(), &eff_override, &repl.new_text)?;
    if layout.overflow {
        return Err(TextEditError::Overflow {
            overflow_lines: layout.overflow_lines,
            overflow_chars: layout.overflow_chars,
        });
    }
    let mut eff_style = eff_override.effective_style(&syn_block.style);
    let std14_base = match &resolved {
        super::style_fonts::ResolvedFont::ExistingPage { res_name, .. } => {
            eff_style.font_name = res_name.clone();
            None
        }
        super::style_fonts::ResolvedFont::AddedStandard14 { base_font, .. } => {
            if layout.lines.iter().any(|l| l.runs.iter().any(|r| !r.use_fallback)) {
                needed_std14.insert(base_font.clone());
                Some(base_font.clone())
            } else {
                None
            }
        }
        super::style_fonts::ResolvedFont::BundledFallback => None,
    };
    if layout.uses_fallback_font {
        for line in &layout.lines {
            for run in &line.runs {
                if run.use_fallback {
                    fallback_chars.extend(run.text.chars());
                }
            }
        }
    }
    Ok((syn_block, layout, eff_style, std14_base))
}

/// Wraps emitted `BT ... ET` operations in a self-contained graphics-state scope (`q ... Q`) so appended
/// added-text-box streams never leak font, color, or matrix state into or out of preceding page streams.
pub(crate) fn wrap_added_box_ops(inner_bt_ops: Vec<Operation>) -> Vec<Operation> {
    let mut ops = Vec::with_capacity(inner_bt_ops.len() + 2);
    ops.push(Operation::new("q", vec![]));
    ops.extend(inner_bt_ops);
    ops.push(Operation::new("Q", vec![]));
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blank::create_blank_pdf;
    use crate::save::{NoHooks, PageRef, SaveRequest, Target, save};
    use crate::text_edit::{PageTextEdit, TextReplacement, inspect_file_page_blocks};
    use recto_testpdf::TempPdf;

    /// Failure: Add Text Box on a blank PDF fails to save, fails to embed text, or isn't re-editable on reopen.
    #[test]
    fn add_text_box_on_blank_page_saves_and_reopens_as_editable_block() {
        let blank_bytes = create_blank_pdf(612.0, 792.0).unwrap();
        let pdf = TempPdf::new("m5_add_box_blank.pdf", &blank_bytes);
        let stamp = recto_platform::file_stamp(&pdf.0).unwrap();
        let rect_tenths = [720, 6200, 4200, 7200]; // [72, 620, 420, 720]
        let id = make_added_block_id(rect_tenths, 1);
        let repls = [TextReplacement {
            block_id: id,
            original_hash: [0; 8],
            new_text: "Hello from a brand new text box!\nSecond line.".into(),
            style: TextStyleOverride {
                font: None,
                font_size_tenths: Some(140),
                color_rgb: Some(0x1E_40_AF),
            },
            added_rect: Some(rect_tenths),
        }];
        let req = SaveRequest {
            path: &pdf.0,
            stamp: Some(stamp),
            file_pages: 1,
            pages: &[PageRef {
                source: 0,
                page: 0,
                quarter_turns: 0,
            }],
            added: &[],
            highlights: &[],
            highlights_gone: &[],
            text_edits: &[PageTextEdit {
                position: 0,
                replacements: &repls,
            }],
            box_edits: &[],
        };
        save(&req, Target::Same, None, &mut NoHooks).expect("save added text box onto blank page");
        let blocks = inspect_file_page_blocks(&pdf.0, None, 0).expect("inspect reopened page");
        assert!(!blocks.is_empty(), "added text box must reopen as an inspected text block");
        let joined: String = blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>().join(" ");
        assert!(joined.contains("Hello from a brand new text box!"), "got: {joined:?}");
        assert!(blocks.iter().all(|b| b.editable), "saved added text box must be editable on reopen");
    }

    /// Failure (Astra M5 S11 + S15):
    /// - S11: Cropping a page after adding a text box makes Save fail instead of preserving clippable content.
    /// - S15: A hostile stream with 64 unmatched `Q` operators silently saturates isolation instead of refusing.
    #[test]
    fn crop_after_added_box_saves_cleanly_and_deep_unbalanced_q_is_refused() {
        use crate::page_box::PageBoxEdit;
        use crate::save::PageBoxChange;
        use lopdf::{BytesSource, Dictionary, Document, Object, Stream};

        // S11: Add a text box at [72, 620, 420, 720] then crop page to [0, 0, 300, 300] — Save MUST succeed!
        let blank_bytes = create_blank_pdf(612.0, 792.0).unwrap();
        let pdf = TempPdf::new("m5_s11_crop_after_add.pdf", &blank_bytes);
        let stamp = recto_platform::file_stamp(&pdf.0).unwrap();
        let rect_tenths = [720, 6200, 4200, 7200];
        let id = make_added_block_id(rect_tenths, 2);
        let repls = [TextReplacement {
            block_id: id,
            original_hash: [0; 8],
            new_text: "Clipped by later crop".into(),
            style: TextStyleOverride::default(),
            added_rect: Some(rect_tenths),
        }];
        let crop_edit = PageBoxEdit::from_points([0.0, 0.0, 612.0, 792.0], Some([0.0, 0.0, 300.0, 300.0])).unwrap();
        let req = SaveRequest {
            path: &pdf.0,
            stamp: Some(stamp),
            file_pages: 1,
            pages: &[PageRef {
                source: 0,
                page: 0,
                quarter_turns: 0,
            }],
            added: &[],
            highlights: &[],
            highlights_gone: &[],
            text_edits: &[PageTextEdit {
                position: 0,
                replacements: &repls,
            }],
            box_edits: &[PageBoxChange { position: 0, edit: crop_edit }],
        };
        save(&req, Target::Same, None, &mut NoHooks).expect("S11: cropping after adding text must still save cleanly");

        // S15: 64 unmatched `Q` ops + scale transform must refuse both preview and Save (never silently clamp!).
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut hostile = "Q\n".repeat(64);
        hostile.push_str("0.1 0 0 0.1 0 0 cm\n");
        let sid = doc.add_object(Stream::new(Dictionary::new(), hostile.into_bytes()));
        let pid = doc.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Page".to_vec())),
            ("Parent", Object::Reference(pages_id)),
            ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
            ("Contents", Object::Reference(sid)),
        ]));
        doc.objects.insert(
            pages_id,
            Object::Dictionary(Dictionary::from_iter([
                ("Type", Object::Name(b"Pages".to_vec())),
                ("Kids", Object::Array(vec![Object::Reference(pid)])),
                ("Count", Object::Integer(1)),
            ])),
        );
        let cat = doc.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Catalog".to_vec())),
            ("Pages", Object::Reference(pages_id)),
        ]));
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        #[allow(clippy::disallowed_methods)]
        doc.save_to(&mut bytes).unwrap();
        let reader = IndexedReader::open(BytesSource::new(bytes.into())).unwrap();
        let err = preview_added_text_box(
            &reader,
            0,
            make_added_block_id(rect_tenths, 3),
            rect_tenths,
            "Unsafe",
            &TextStyleOverride::default(),
            None,
        )
        .expect_err("S15: 64 unmatched Q ops must be refused rather than silently clamped");
        assert!(matches!(err, TextEditError::TooComplex(_)), "got {err:?}");
    }
}
