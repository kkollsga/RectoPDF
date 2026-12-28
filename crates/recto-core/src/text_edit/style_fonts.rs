//! **Embedded-only font inventory, explicit "Add Font to PDF…" catalog, and style-override font resolution**
//! (owner, 2026-12-28).
//!
//! By default, only fonts already embedded/present in the PDF page are offered for text editing so saved PDFs
//! are never bloated with unused fonts. Adding a Standard 14 Type1 font or the bundled subsetted `Tuffy` font
//! is an explicit user action, and PDF font objects are allocated during Save ONLY if a committed edit uses them.

use super::fonts::{PageFonts, PdfFontInfo, WIN_ANSI_HIGH, default_width_for_base, is_standard_14_latin_name, standard_14_width};
use super::model::{EditableBlock, MAX_FONTS_PER_PAGE, TextEditError, TextStyleOverride};
use lopdf::{Dictionary, Object, ObjectId};
use std::collections::{HashMap, HashSet};

/// Prefix for explicitly added zero-byte Standard 14 PDF fonts (e.g. `"std14:Helvetica-Bold"`).
pub const STD14_FONT_PREFIX: &str = "std14:";
/// Explicit ID for the bundled subsetted Public Domain Unicode font (`Tuffy.ttf`).
pub const BUNDLED_TUFFY_ID: &str = "bundled:Tuffy";

/// Explicit "Add Font to PDF…" catalog (ordered cleanly for the UI submenu and CLI `--font`).
/// Never written to a PDF unless explicitly chosen AND used by a committed text edit.
pub const ADDABLE_FONTS: &[(&str, &str)] = &[
    ("std14:Helvetica", "Helvetica"),
    ("std14:Helvetica-Bold", "Helvetica Bold"),
    ("std14:Helvetica-Oblique", "Helvetica Italic"),
    ("std14:Times-Roman", "Times Roman"),
    ("std14:Times-Bold", "Times Bold"),
    ("std14:Times-Italic", "Times Italic"),
    ("std14:Courier", "Courier"),
    ("std14:Courier-Bold", "Courier Bold"),
    (BUNDLED_TUFFY_ID, "Tuffy (Unicode)"),
];

/// A font available for editing on a PDF page (either already present in the PDF or explicitly addable).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableFont {
    /// Stable font identifier passed in `TextStyleOverride::font` / `--font`.
    pub id: String,
    /// Human-friendly display label (subset tag stripped, disambiguated when needed).
    pub label: String,
    /// True when already present in this PDF page's `/Resources /Font` (0 new font objects added).
    pub in_pdf: bool,
}

/// Resolution result for a block's target font after applying [`TextStyleOverride`].
pub(crate) enum ResolvedFont<'a> {
    /// Reuse an existing font resource already on the page (0 new font objects added).
    ExistingPage { res_name: Vec<u8>, info: Option<&'a PdfFontInfo> },
    /// Explicitly added Standard 14 Type1 font (allocated once per page as `/RectoS<n>`).
    AddedStandard14 { base_font: String, info: PdfFontInfo },
    /// Explicitly chosen bundled Unicode font (`bundled:Tuffy`, routed through `FallbackFontSubset`).
    BundledFallback,
}

impl ResolvedFont<'_> {
    #[must_use]
    pub(crate) fn font_info(&self) -> Option<&PdfFontInfo> {
        match self {
            Self::ExistingPage { info, .. } => *info,
            Self::AddedStandard14 { info, .. } => Some(info),
            Self::BundledFallback => None,
        }
    }

    #[must_use]
    pub(crate) fn force_fallback(&self) -> bool {
        matches!(self, Self::BundledFallback)
    }

    #[must_use]
    pub(crate) fn added_std14_base(&self) -> Option<&str> {
        match self {
            Self::AddedStandard14 { base_font, .. } => Some(base_font.as_str()),
            _ => None,
        }
    }
}

/// Human-friendly display name for a PDF `/BaseFont` (strips `ABCDEF+` subset tag and formats known names).
#[must_use]
pub fn clean_font_display_name(base_font: &str, resource_name: &[u8]) -> String {
    let stripped = match base_font.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) && !rest.is_empty() => rest,
        _ => base_font,
    };
    let clean = match stripped {
        "RectoTuffy" => "Tuffy (Unicode)",
        "Helvetica" => "Helvetica",
        "Helvetica-Bold" => "Helvetica Bold",
        "Helvetica-Oblique" => "Helvetica Italic",
        "Helvetica-BoldOblique" => "Helvetica Bold Italic",
        "Times-Roman" => "Times Roman",
        "Times-Bold" => "Times Bold",
        "Times-Italic" => "Times Italic",
        "Times-BoldItalic" => "Times Bold Italic",
        "Courier" => "Courier",
        "Courier-Bold" => "Courier Bold",
        "Courier-Oblique" => "Courier Italic",
        "Courier-BoldOblique" => "Courier Bold Italic",
        other if !other.is_empty() => other,
        _ => return String::from_utf8_lossy(resource_name).into_owned(),
    };
    clean.to_owned()
}

/// Whether `font_id` is in the explicit `ADDABLE_FONTS` catalog, returning its display label.
#[must_use]
pub fn addable_font_label(font_id: &str) -> Option<&'static str> {
    ADDABLE_FONTS.iter().find(|&&(id, _)| id == font_id).map(|&(_, label)| label)
}

/// Returns ONLY the verified editable fonts already present in `page_fonts` (zero invented system fonts).
#[must_use]
pub(crate) fn page_available_fonts(page_fonts: &PageFonts) -> Vec<AvailableFont> {
    let mut entries: Vec<(Vec<u8>, String)> = page_fonts
        .fonts
        .iter()
        .filter(|(_, info)| info.has_reliable_encoding && !info.is_vertical && !info.metrics_broken)
        .filter_map(|(name, info)| {
            let id = std::str::from_utf8(name).ok()?.to_owned();
            if id.is_empty() || id.starts_with(STD14_FONT_PREFIX) || id == BUNDLED_TUFFY_ID {
                return None;
            }
            let label = clean_font_display_name(&info.base_font, name);
            Some((name.clone(), label))
        })
        .collect();
    entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut label_counts: HashMap<String, usize> = HashMap::new();
    for (_, label) in &entries {
        *label_counts.entry(label.clone()).or_insert(0) += 1;
    }

    entries
        .into_iter()
        .map(|(name, label)| {
            let id = String::from_utf8_lossy(&name).into_owned();
            let shown_label = if label_counts.get(&label).copied().unwrap_or(0) > 1 {
                format!("{label} ({id})")
            } else {
                label
            };
            AvailableFont {
                id,
                label: shown_label,
                in_pdf: true,
            }
        })
        .collect()
}

/// Returns the explicit "Add Font to PDF…" list, omitting Standard 14 fonts already present on this page
/// and omitting `bundled:Tuffy` if a verified `RectoTuffy` font is already present on this page.
#[must_use]
pub(crate) fn page_addable_fonts(page_fonts: &PageFonts) -> Vec<AvailableFont> {
    let existing_std14: HashSet<&str> = page_fonts
        .fonts
        .values()
        .filter(|info| info.has_reliable_encoding && !info.is_vertical && !info.metrics_broken && info.is_standard_14)
        .map(|info| info.base_font.as_str())
        .collect();
    let has_tuffy = page_fonts.fonts.values().any(|info| info.has_reliable_encoding && info.is_recto_fallback);

    ADDABLE_FONTS
        .iter()
        .filter(|&&(id, _)| {
            if let Some(base) = id.strip_prefix(STD14_FONT_PREFIX) {
                !existing_std14.contains(base)
            } else if id == BUNDLED_TUFFY_ID {
                !has_tuffy
            } else {
                true
            }
        })
        .map(|&(id, label)| AvailableFont {
            id: id.to_owned(),
            label: label.to_owned(),
            in_pdf: false,
        })
        .collect()
}

/// Exact Adobe Core 14 AFM widths (1000-unit glyph space) for every [`WIN_ANSI_HIGH`] character so
/// Standard 14 extended-character reflow and overflow validation match Save/PDFium identically (Astra M4 R2 S3).
pub(crate) fn standard_14_high_width(base_font: &[u8], code: u8) -> f32 {
    if base_font.starts_with(b"Courier") {
        return 600.0;
    }
    let idx = match base_font {
        b"Helvetica" | b"Helvetica-Oblique" => 0,
        b"Helvetica-Bold" | b"Helvetica-BoldOblique" => 1,
        b"Times-Roman" => 2,
        b"Times-Bold" => 3,
        b"Times-Italic" => 4,
        b"Times-BoldItalic" => 5,
        _ => 0,
    };
    // Columns: [Helv, Helv-B, Times, Times-B, Times-I, Times-BI] from official Adobe Core 14 AFM files.
    const TABLE: &[(u8, [u16; 6])] = &[
        (0x80, [556, 556, 500, 500, 500, 500]),       // Euro
        (0x85, [1000, 1000, 1000, 1000, 889, 1000]),  // ellipsis
        (0x91, [222, 278, 333, 333, 333, 333]),       // quoteleft
        (0x92, [222, 278, 333, 333, 333, 333]),       // quoteright
        (0x93, [333, 500, 444, 500, 556, 556]),       // quotedblleft
        (0x94, [333, 500, 444, 500, 556, 556]),       // quotedblright
        (0x95, [350, 350, 350, 350, 350, 350]),       // bullet
        (0x96, [556, 556, 500, 500, 500, 500]),       // endash
        (0x97, [1000, 1000, 1000, 1000, 1000, 1000]), // emdash
        (0xA0, [278, 278, 250, 250, 250, 250]),       // nbspace
        (0xA3, [556, 556, 500, 500, 500, 500]),       // sterling
        (0xA7, [556, 556, 500, 500, 500, 500]),       // section
        (0xA9, [737, 737, 760, 747, 760, 747]),       // copyright
        (0xAB, [556, 556, 500, 500, 500, 500]),       // guillemotleft
        (0xAE, [737, 737, 760, 747, 760, 747]),       // registered
        (0xB0, [400, 400, 400, 400, 400, 400]),       // degree
        (0xB1, [584, 584, 564, 570, 675, 570]),       // plusminus
        (0xBB, [556, 556, 500, 500, 500, 500]),       // guillemotright
        (0xC0, [667, 722, 722, 722, 611, 667]),       // Agrave
        (0xC4, [667, 722, 722, 722, 611, 667]),       // Adieresis
        (0xC5, [667, 722, 722, 722, 611, 667]),       // Aring
        (0xC6, [1000, 1000, 889, 1000, 889, 944]),    // AE
        (0xC7, [722, 722, 667, 722, 667, 667]),       // Ccedilla
        (0xC9, [667, 667, 611, 667, 611, 667]),       // Eacute
        (0xD1, [722, 722, 722, 722, 667, 722]),       // Ntilde
        (0xD6, [778, 778, 722, 778, 722, 722]),       // Odieresis
        (0xD8, [778, 778, 722, 778, 722, 722]),       // Oslash
        (0xDC, [722, 722, 722, 722, 722, 722]),       // Udieresis
        (0xDF, [611, 611, 500, 556, 500, 500]),       // germandbls
        (0xE0, [556, 556, 444, 500, 500, 500]),       // agrave
        (0xE1, [556, 556, 444, 500, 500, 500]),       // aacute
        (0xE4, [556, 556, 444, 500, 500, 500]),       // adieresis
        (0xE5, [556, 556, 444, 500, 500, 500]),       // aring
        (0xE6, [889, 889, 667, 722, 667, 722]),       // ae
        (0xE7, [500, 556, 444, 444, 444, 444]),       // ccedilla
        (0xE8, [556, 556, 444, 444, 444, 444]),       // egrave
        (0xE9, [556, 556, 444, 444, 444, 444]),       // eacute
        (0xEA, [556, 556, 444, 444, 444, 444]),       // ecircumflex
        (0xEB, [556, 556, 444, 444, 444, 444]),       // edieresis
        (0xED, [278, 278, 278, 278, 278, 278]),       // iacute
        (0xF1, [556, 611, 500, 556, 500, 556]),       // ntilde
        (0xF3, [556, 611, 500, 500, 500, 500]),       // oacute
        (0xF6, [556, 611, 500, 500, 500, 500]),       // odieresis
        (0xF8, [611, 611, 500, 500, 500, 500]),       // oslash
        (0xFA, [556, 611, 500, 556, 500, 556]),       // uacute
        (0xFC, [556, 611, 500, 556, 500, 556]),       // udieresis
    ];
    for &(c, row) in TABLE {
        if c == code {
            return f32::from(row[idx]);
        }
    }
    default_width_for_base(base_font)
}

/// Synthesizes an exact `PdfFontInfo` for an explicitly added Standard 14 Type1 font with `/WinAnsiEncoding`.
#[must_use]
pub(crate) fn synthetic_standard_14_info(base_name: &str) -> Option<PdfFontInfo> {
    let base_bytes = base_name.as_bytes();
    if !is_standard_14_latin_name(base_bytes) {
        return None;
    }
    let mut widths = HashMap::with_capacity(144);
    let mut code_to_unicode = HashMap::with_capacity(144);
    let mut char_to_code = HashMap::with_capacity(144);
    let def_w = default_width_for_base(base_bytes);
    for b in 0x20u8..=0x7Eu8 {
        let code = u16::from(b);
        let ch = char::from(b);
        widths.insert(code, standard_14_width(base_bytes, b));
        code_to_unicode.insert(code, ch.to_string());
        char_to_code.insert(ch, code);
    }
    for &(code_u8, ch) in WIN_ANSI_HIGH {
        let code = u16::from(code_u8);
        widths.insert(code, standard_14_high_width(base_bytes, code_u8));
        code_to_unicode.insert(code, ch.to_string());
        char_to_code.entry(ch).or_insert(code);
    }
    Some(PdfFontInfo {
        is_cid_2byte: false,
        is_vertical: false,
        has_reliable_encoding: true,
        default_width: def_w,
        widths,
        code_to_unicode,
        char_to_code,
        is_standard_14: true,
        base_font: base_name.to_owned(),
        is_recto_fallback: false,
        ascent_1000: 900.0,
        descent_1000: 250.0,
        metrics_broken: false,
    })
}

/// Resolves the target font for `block` given `style` — strictly enforcing embedded-only defaults and explicit additions.
pub(crate) fn resolve_override_font<'a>(
    page_fonts: &'a PageFonts,
    block: &EditableBlock,
    style: &TextStyleOverride,
) -> Result<ResolvedFont<'a>, TextEditError> {
    if !style.is_valid() {
        return Err(TextEditError::UnsupportedText("invalid font, size, or colour style override"));
    }
    let Some(req_font) = style.font.as_deref() else {
        let info = page_fonts.fonts.get(&block.style.font_name);
        return Ok(ResolvedFont::ExistingPage {
            res_name: block.style.font_name.clone(),
            info,
        });
    };
    if req_font == BUNDLED_TUFFY_ID {
        return Ok(ResolvedFont::BundledFallback);
    }
    if let Some(base) = req_font.strip_prefix(STD14_FONT_PREFIX) {
        if addable_font_label(req_font).is_none() {
            return Err(TextEditError::UnsupportedText("that Standard 14 font isn't in the supported catalog"));
        }
        // Reuse an existing verified page font if the PDF already contains this exact Standard 14 font.
        if let Some((res_name, info)) = page_fonts
            .fonts
            .iter()
            .find(|(_, info)| info.is_standard_14 && info.base_font == base && info.has_reliable_encoding && !info.is_vertical && !info.metrics_broken)
        {
            return Ok(ResolvedFont::ExistingPage {
                res_name: res_name.clone(),
                info: Some(info),
            });
        }
        let info = synthetic_standard_14_info(base).ok_or(TextEditError::UnsupportedText("unsupported Standard 14 font"))?;
        return Ok(ResolvedFont::AddedStandard14 {
            base_font: base.to_owned(),
            info,
        });
    }
    // Otherwise, `req_font` MUST be an existing verified font resource already in this PDF page!
    let res_bytes = req_font.as_bytes();
    let Some(info) = page_fonts.fonts.get(res_bytes) else {
        return Err(TextEditError::UnsupportedText("that font isn't embedded in this PDF; add it first"));
    };
    if !info.has_reliable_encoding || info.is_vertical || info.metrics_broken {
        return Err(TextEditError::UnsupportedText("that PDF font doesn't have a reliable editable encoding"));
    }
    Ok(ResolvedFont::ExistingPage {
        res_name: res_bytes.to_vec(),
        info: Some(info),
    })
}

/// Checks whether `count` additional font resource names can be allocated without exceeding `MAX_FONTS_PER_PAGE`.
#[must_use]
pub(crate) fn can_allocate_new_fonts(page_fonts: &PageFonts, count: usize) -> bool {
    if count == 0 {
        return true;
    }
    !page_fonts.font_dict_truncated && page_fonts.font_dict_len.saturating_add(count) <= MAX_FONTS_PER_PAGE
}

/// Allocates a collision-free resource name with `prefix` (e.g. `"RectoS"` or `"RectoF"`) avoiding both existing
/// page font keys and `claimed` names allocated during this rewrite.
#[must_use]
pub(crate) fn alloc_fresh_font_name(page_fonts: &PageFonts, prefix: &str, claimed: &mut HashSet<Vec<u8>>) -> Option<Vec<u8>> {
    if page_fonts.font_dict_truncated || page_fonts.font_dict_len.saturating_add(claimed.len()) >= MAX_FONTS_PER_PAGE {
        return None;
    }
    for i in 0u32..10_000 {
        let candidate = format!("{prefix}{i}").into_bytes();
        if !page_fonts.all_font_names.contains(&candidate) && !page_fonts.fonts.contains_key(&candidate) && !claimed.contains(&candidate) {
            claimed.insert(candidate.clone());
            return Some(candidate);
        }
    }
    None
}

/// Writes a minimal, zero-stream Standard 14 Type1 font dictionary (`~90 bytes`) via `add_obj`.
pub(crate) fn write_standard_14_font_dict<E>(base_font: &str, mut add_obj: impl FnMut(Object) -> Result<ObjectId, E>) -> Result<ObjectId, E> {
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"Font".to_vec()));
    dict.set("Subtype", Object::Name(b"Type1".to_vec()));
    dict.set("BaseFont", Object::Name(base_font.as_bytes().to_vec()));
    dict.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    add_obj(Object::Dictionary(dict))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save::{PageRef, SaveHooks, SaveRequest, Target, open_for_save, save};
    use crate::text_edit::{LivePageContext, PageTextEdit, TextColor, TextReplacement, inspect_page_blocks};
    use recto_testpdf::Object as Raw;

    struct AllowRewrite;
    impl SaveHooks for AllowRewrite {
        fn may_rewrite(&self) -> bool {
            true
        }
    }

    fn temp_dir_path() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("recto-style-font-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn temp_pdf(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = temp_dir_path().join(name);
        std::fs::write(&path, bytes).expect("write temp pdf");
        path
    }

    fn fresh_out_pdf(name: &str) -> std::path::PathBuf {
        let path = temp_dir_path().join(name);
        let _ = std::fs::remove_file(&path);
        path
    }

    /// Failure: embedded-only font list leaks un-embedded fonts, switching to an existing PDF font allocates
    /// extra font objects, explicit `std14:`/`bundled:Tuffy` additions fail round-trip, or colour/size overrides
    /// are lost on Save + reopen.
    #[test]
    fn embedded_only_font_list_explicit_add_size_and_color_round_trip() {
        let bytes = recto_testpdf::build(&[
            Raw::Dict("<< /Type /Catalog /Pages 2 0 R >>".into()),
            Raw::Dict("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
            Raw::Dict("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R /F2 5 0 R >> >> /Contents 6 0 R >>".into()),
            Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
            Raw::Dict("<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /Encoding /WinAnsiEncoding >>".into()),
            Raw::Stream {
                dict: String::new(),
                data: b"q BT /F1 12 Tf 0 0 0 rg 1 0 0 1 72 700 Tm (Hello world) Tj ET Q\n\
                        q BT /F2 12 Tf 0 0 0 rg 1 0 0 1 72 600 Tm (Second block) Tj ET Q\n"
                    .to_vec(),
            },
        ]);
        let src = temp_pdf("src.pdf", &bytes);
        let reader = open_for_save(&src).expect("open src");
        let ctx = LivePageContext::from_reader(&reader, 0).expect("live ctx");

        // 1. Default available_fonts lists ONLY fonts already in the PDF (`F1` Helvetica, `F2` Times Roman).
        let avail = ctx.available_fonts();
        assert_eq!(avail.len(), 2, "only PDF's 2 embedded/present fonts should appear by default: {avail:?}");
        assert!(avail.iter().all(|f| f.in_pdf));
        assert!(avail.iter().any(|f| f.id == "F1" && f.label == "Helvetica"));
        assert!(avail.iter().any(|f| f.id == "F2" && f.label == "Times Roman"));

        // 2. Addable list omits Helvetica and Times-Roman (already in PDF) but includes Courier, Bold, Tuffy.
        let addable = ctx.addable_fonts();
        assert!(!addable.iter().any(|f| f.id == "std14:Helvetica" || f.id == "std14:Times-Roman"));
        assert!(addable.iter().any(|f| f.id == "std14:Courier"));
        assert!(addable.iter().any(|f| f.id == BUNDLED_TUFFY_ID));

        let blk = ctx.blocks().iter().find(|b| b.text == "Hello world").expect("Hello world");

        // 3. Reject an un-embedded arbitrary font name.
        let bad_style = TextStyleOverride {
            font: Some("F99".into()),
            ..TextStyleOverride::default()
        };
        assert!(ctx.reflow_live_with_style(&blk.id, &[], &bad_style, "Hello world").is_err());

        // 4. Switch to existing PDF font `F2` + red colour + 18 pt: adds ZERO new fonts to `/Resources /Font`!
        let style_existing = TextStyleOverride {
            font: Some("F2".into()),
            font_size_tenths: Some(180),
            color_rgb: Some(0xDC_26_26),
        };
        let out_existing = fresh_out_pdf("out_existing.pdf");
        let repl_existing = [TextReplacement {
            block_id: blk.id.clone(),
            original_hash: blk.original_hash,
            new_text: "Styled text".into(),
            style: style_existing,
            added_rect: None,
        }];
        let req = SaveRequest {
            path: &src,
            stamp: recto_platform::file_stamp(&src).ok(),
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
                replacements: &repl_existing,
            }],
            box_edits: &[],
        };
        save(&req, Target::NewFile(&out_existing), None, &mut AllowRewrite).expect("save existing font style");
        let r2 = open_for_save(&out_existing).expect("reopen existing");
        let ctx2 = LivePageContext::from_reader(&r2, 0).expect("ctx2");
        assert_eq!(ctx2.available_fonts().len(), 2, "reusing F2 must add 0 new font resources");
        let b2 = inspect_page_blocks(&r2, 0).expect("inspect2");
        let styled = b2.iter().find(|b| b.text == "Styled text").expect("Styled text");
        assert_eq!(styled.style.font_name, b"F2");
        assert!((styled.style.font_size - 18.0).abs() < 0.05);
        match styled.style.color {
            TextColor::Rgb([r, g, b]) => {
                assert!((r - 220.0 / 255.0).abs() < 0.01 && (g - 38.0 / 255.0).abs() < 0.01 && (b - 38.0 / 255.0).abs() < 0.01);
            }
            other => panic!("expected RGB red, got {other:?}"),
        }

        // 5. Explicit `std14:Courier` addition adds `/RectoS0` and persists cleanly on reopen.
        let style_courier = TextStyleOverride {
            font: Some("std14:Courier".into()),
            font_size_tenths: Some(140),
            color_rgb: Some(0x25_63_EB),
        };
        let out_courier = fresh_out_pdf("out_courier.pdf");
        let repl_courier = [TextReplacement {
            block_id: blk.id.clone(),
            original_hash: blk.original_hash,
            new_text: "Mono blue".into(),
            style: style_courier,
            added_rect: None,
        }];
        let req2 = SaveRequest {
            text_edits: &[PageTextEdit {
                position: 0,
                replacements: &repl_courier,
            }],
            ..req
        };
        save(&req2, Target::NewFile(&out_courier), None, &mut AllowRewrite).expect("save added std14 font");
        let r3 = open_for_save(&out_courier).expect("reopen courier");
        let ctx3 = LivePageContext::from_reader(&r3, 0).expect("ctx3");
        assert_eq!(ctx3.available_fonts().len(), 3, "explicit Courier addition adds exactly 1 font");
        assert!(ctx3.available_fonts().iter().any(|f| f.label == "Courier"));
        let b3 = inspect_page_blocks(&r3, 0).expect("inspect3");
        let mono = b3.iter().find(|b| b.text == "Mono blue").expect("Mono blue");
        assert!((mono.style.font_size - 14.0).abs() < 0.05);

        // 6. Oversized font triggers overflow guard (never silently shrinks or overlaps).
        let huge = TextStyleOverride {
            font_size_tenths: Some(960),
            ..TextStyleOverride::default()
        };
        let lay_huge = ctx
            .reflow_live_with_style(&blk.id, &[], &huge, "Hello world\nSecond line")
            .expect("reflow huge");
        assert!(lay_huge.overflow, "96pt multiline text must trigger overflow guard");

        // 7. Standard 14 extended WinAnsi AFM widths are exact (ellipsis/emdash = 1000 in Helvetica, 600 in Courier).
        let helv = synthetic_standard_14_info("Helvetica").expect("Helvetica");
        assert_eq!(helv.encode_char('\u{2026}').map(|(_, _, w)| w), Some(1000.0));
        assert_eq!(helv.encode_char('\u{2014}').map(|(_, _, w)| w), Some(1000.0));
        assert_eq!(helv.encode_char('\u{00C6}').map(|(_, _, w)| w), Some(1000.0));
        let cour = synthetic_standard_14_info("Courier").expect("Courier");
        assert_eq!(cour.encode_char('\u{2014}').map(|(_, _, w)| w), Some(600.0));

        // 8. Round 3 #7: reopened Standard-14 WinAnsi font retains exact high-byte widths & reverse encoding
        // (so re-editing extended WinAnsi chars after Save uses the native font instead of falling back to Tuffy!).
        let lay_reedit = ctx3
            .reflow_live_with_style(&mono.id, &[], &TextStyleOverride::default(), "Mono \u{2014} \u{2026} \u{20AC}")
            .expect("reopen re-edit extended WinAnsi");
        assert!(
            !lay_reedit.uses_fallback_font,
            "reopened Standard-14 WinAnsi font must keep verified high-byte widths and reverse encoding"
        );
    }
}
