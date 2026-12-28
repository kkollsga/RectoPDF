//! **M3 Text Editing Engine (`recto-core::text_edit`):** bounded PDF content-stream inspection (including
//! running headers and footers), pure-Rust natural reflow with overflow blocking, bundled Public Domain
//! TrueType fallback subsetting (`Tuffy.ttf` + `subsetter`), and true operator replacement via `lopdf`
//! copy-on-write rewrite (never white-box masking).

mod add_box;
mod fonts;
mod inspect;
mod model;
mod reflow;
mod rewrite;
mod session;
mod stream;
mod style_fonts;
#[cfg(test)]
mod tests;

pub use add_box::{
    ADDED_BLOCK_PREFIX, DEFAULT_ADDED_FONT_SIZE_PT, MIN_ADDED_BOX_HEIGHT_PT, MIN_ADDED_BOX_WIDTH_PT, is_added_block_id, make_added_block_id,
    preview_added_text_box, preview_added_text_box_with_clip, rect_to_tenths, synthetic_added_block, tenths_to_rect, validate_added_rect,
};
pub use fonts::bundled_fallback_ttf;
pub use model::{
    BlockGeometry, BlockKind, EditRefusal, EditableBlock, MAX_BLOCK_LINES, MAX_BLOCKS_PER_PAGE, MAX_CMAP_BYTES, MAX_EDIT_TEXT_BYTES, MAX_FONT_SIZE_TENTHS,
    MAX_FONTS_PER_PAGE, MAX_OPERATIONS, MAX_RESOURCE_NAME_BYTES, MAX_STREAM_BYTES, MIN_FONT_SIZE_TENTHS, OpSpan, PageTextEdit, PdfRect, ReflowLayout,
    ReflowLine, ReflowRun, TextAlign, TextColor, TextEditError, TextReplacement, TextStyle, TextStyleOverride, format_hash_hex, parse_hash_hex,
};
pub use reflow::replace_char_range;
pub use rewrite::{ContentStreamRef, TextOverlay, merge_overlay_into_page_dict};
pub use session::{LivePageContext, PreparedLiveEdit, ShapedGlyphRun};
pub use style_fonts::{ADDABLE_FONTS, AvailableFont, BUNDLED_TUFFY_ID, STD14_FONT_PREFIX, addable_font_label, clean_font_display_name};

use lopdf::{Dictionary, IndexedReader, Object, ObjectId};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

/// Inspects `page_index` (0-based) in an already-open [`IndexedReader`], returning every detected text block
/// (paragraphs, headings, running headers/footers, list items, captions) with its deterministic anchor and
/// exact verification status.
pub fn inspect_page_blocks(reader: &IndexedReader, page_index: usize) -> Result<Vec<EditableBlock>, TextEditError> {
    let page = inspect::decode_page(reader, page_index)?;
    inspect::inspect_decoded_page(&page)
}

/// Inspects `page_index` (0-based) of an already-opened file descriptor (zero pathname TOCTOU).
pub fn inspect_open_file_page_blocks(file: std::fs::File, password: Option<&[u8]>, page_index: usize) -> Result<Vec<EditableBlock>, TextEditError> {
    let reader = crate::save::open_file_for_save_with_password(file, password).map_err(|_| TextEditError::UnreadablePage)?;
    inspect_page_blocks(&reader, page_index)
}

/// Return tuple for [`inspect_open_file_page_blocks_with_fonts`]: `(blocks, available_fonts, addable_fonts)`.
pub type InspectedPageBlocksWithFonts = (Vec<EditableBlock>, Vec<AvailableFont>, Vec<AvailableFont>);

/// Inspects `page_index` (0-based) of an already-opened file descriptor, returning blocks alongside the page's
/// verified embedded/present fonts (`available`) and explicit "Add Font to PDF…" options (`addable`).
pub fn inspect_open_file_page_blocks_with_fonts(
    file: std::fs::File,
    password: Option<&[u8]>,
    page_index: usize,
) -> Result<InspectedPageBlocksWithFonts, TextEditError> {
    let reader = crate::save::open_file_for_save_with_password(file, password).map_err(|_| TextEditError::UnreadablePage)?;
    let page = inspect::decode_page(&reader, page_index)?;
    let blocks = inspect::inspect_decoded_page(&page)?;
    let available = style_fonts::page_available_fonts(&page.fonts);
    let addable = style_fonts::page_addable_fonts(&page.fonts);
    Ok((blocks, available, addable))
}

/// Inspects `page_index` (0-based) of the PDF at `path` (with optional password for encrypted documents),
/// opening through the standard bounded save reader (`SAVE_OBJECT_BYTES`).
pub fn inspect_file_page_blocks(path: &Path, password: Option<&[u8]>, page_index: usize) -> Result<Vec<EditableBlock>, TextEditError> {
    let reader = crate::save::open_for_save_with_password(path, password).map_err(|_| TextEditError::UnreadablePage)?;
    inspect_page_blocks(&reader, page_index)
}

/// Previews reflowing `new_text` into `block_id` on `page_index` (0-based) without mutating the PDF,
/// running the full page-level obstacle, sibling overlap, and fallback-font precondition checks (B9).
pub fn preview_block_edit(reader: &IndexedReader, page_index: usize, block_id: &str, new_text: &str) -> Result<(EditableBlock, ReflowLayout), TextEditError> {
    let page = inspect::decode_page(reader, page_index)?;
    let (block, layout, _) = preview_decoded_block_edit(reader, &page, block_id, &[], new_text, None, &TextStyleOverride::default())?;
    Ok((block, layout))
}

/// Shared page-level preview validator used by `text-edit preview`, `text-edit replace`, and `text-edit delete`
/// (B9 + SF7): computes `final_text`, bypasses reflow ONLY when reverting cleanly to original PDF text with an
/// empty style override (while still checking other staged edits don't collide with the restored block), and
/// enforces EVERY page-level Save precondition (pairwise/sibling/obstacle overlap, font-resource capacity,
/// resolvable `/Resources` and `/Font`, and fallback TrueType subsetting).
fn preview_decoded_block_edit(
    reader: &IndexedReader,
    page: &inspect::DecodedPage,
    block_id: &str,
    staged_on_page: &[(String, String, TextStyleOverride)],
    text: &str,
    char_range: Option<(usize, usize)>,
    style_override: &TextStyleOverride,
) -> Result<(EditableBlock, ReflowLayout, String), TextEditError> {
    let (blocks, obstacles) = inspect::inspect_decoded_page_with_obstacles(page)?;
    let block = blocks.iter().find(|b| b.id == block_id).ok_or(TextEditError::BlockNotFound)?;
    if let Some(refusal) = block.refusal {
        return Err(TextEditError::NotEditable(refusal));
    }
    let staged_this = staged_on_page.iter().find(|(id, _, _)| id == block_id).map(|(_, t, _)| t.as_str());
    let final_text = match char_range {
        None => text.to_string(),
        Some((start, end)) => {
            let base = staged_this.unwrap_or(block.text.as_str());
            reflow::replace_char_range(base, start, end, text)?
        }
    };

    // Build planned layouts for OTHER staged edits on this same page so pairwise, obstacle, and font checks match Save.
    let mut other_planned: Vec<(&EditableBlock, ReflowLayout)> = Vec::new();
    let mut edited_ids: HashSet<&str> = HashSet::new();
    let mut fallback_chars: HashSet<char> = HashSet::new();
    let mut needed_std14: BTreeSet<String> = BTreeSet::new();
    for (other_id, other_text, other_style) in staged_on_page {
        if other_id == block_id {
            continue;
        }
        let other_block = blocks.iter().find(|b| b.id == *other_id).ok_or(TextEditError::BlockNotFound)?;
        if !other_block.editable {
            return Err(TextEditError::NotEditable(
                other_block.refusal.unwrap_or(model::EditRefusal::ComplexContentStructure),
            ));
        }
        let resolved = style_fonts::resolve_override_font(&page.fonts, other_block, other_style)?;
        let other_layout = reflow::reflow_block_with_style(other_block, resolved.font_info(), resolved.force_fallback(), other_style, other_text)?;
        if other_layout.overflow {
            return Err(TextEditError::Overflow {
                overflow_lines: other_layout.overflow_lines,
                overflow_chars: other_layout.overflow_chars,
            });
        }
        if let Some(base) = resolved.added_std14_base()
            && other_layout.lines.iter().any(|l| l.runs.iter().any(|r| !r.use_fallback))
        {
            needed_std14.insert(base.to_owned());
        }
        if other_layout.uses_fallback_font {
            for line in &other_layout.lines {
                for run in &line.runs {
                    if run.use_fallback {
                        fallback_chars.extend(run.text.chars());
                    }
                }
            }
        }
        edited_ids.insert(other_block.id.as_str());
        other_planned.push((other_block, other_layout));
    }

    // SF7: Returning a block to its exact original PDF text WITH no style override clears the staged override
    // without requiring reflow to reproduce the original block; still run full `verify_no_overlap` on remaining
    // staged edits against the restored untouched `block.bbox`, other untouched siblings, and obstacles.
    if final_text == block.text && style_override.is_empty() {
        let mut layout = ReflowLayout {
            lines: Vec::new(),
            used_bbox: block.bbox,
            overflow: false,
            overflow_lines: 0,
            overflow_chars: 0,
            uses_fallback_font: false,
        };
        if let Err(TextEditError::Overflow {
            overflow_lines,
            overflow_chars,
        }) = rewrite::verify_no_overlap(&other_planned, &blocks, &edited_ids, &obstacles)
        {
            layout.overflow = true;
            layout.overflow_lines = overflow_lines;
            layout.overflow_chars = overflow_chars;
        }
        if !layout.overflow {
            verify_font_save_preconditions(reader, page, &needed_std14, &fallback_chars)?;
        }
        return Ok((block.clone(), layout, final_text));
    }

    let resolved = style_fonts::resolve_override_font(&page.fonts, block, style_override)?;
    let mut layout = reflow::reflow_block_with_style(block, resolved.font_info(), resolved.force_fallback(), style_override, &final_text)?;
    if !layout.overflow {
        if let Some(base) = resolved.added_std14_base()
            && layout.lines.iter().any(|l| l.runs.iter().any(|r| !r.use_fallback))
        {
            needed_std14.insert(base.to_owned());
        }
        if layout.uses_fallback_font {
            for line in &layout.lines {
                for run in &line.runs {
                    if run.use_fallback {
                        fallback_chars.extend(run.text.chars());
                    }
                }
            }
        }
        edited_ids.insert(block.id.as_str());
        let mut all_planned = other_planned;
        all_planned.push((block, layout.clone()));
        if let Err(TextEditError::Overflow {
            overflow_lines,
            overflow_chars,
        }) = rewrite::verify_no_overlap(&all_planned, &blocks, &edited_ids, &obstacles)
        {
            layout.overflow = true;
            layout.overflow_lines = layout.overflow_lines.max(overflow_lines);
            layout.overflow_chars = layout.overflow_chars.max(overflow_chars);
        } else {
            verify_font_save_preconditions(reader, page, &needed_std14, &fallback_chars)?;
        }
    }
    Ok((block.clone(), layout, final_text))
}

/// Verifies every newly allocated font precondition that Save enforces (collision-free resource names within
/// `MAX_FONTS_PER_PAGE`, resolvable `/Resources` & `/Font` dictionaries, and TrueType subsetting).
fn verify_font_save_preconditions(
    reader: &IndexedReader,
    page: &inspect::DecodedPage,
    needed_std14: &BTreeSet<String>,
    fallback_chars: &HashSet<char>,
) -> Result<(), TextEditError> {
    let total_new = needed_std14.len() + usize::from(!fallback_chars.is_empty());
    if total_new == 0 {
        return Ok(());
    }
    if !style_fonts::can_allocate_new_fonts(&page.fonts, total_new) {
        return Err(TextEditError::TooComplex("too many font resources to allocate a collision-free font name"));
    }
    let _ = inspect::page_resources_and_fonts_checked(reader, &page.page_dict)?;
    if !fallback_chars.is_empty() {
        let _ = fonts::FallbackFontSubset::build(fallback_chars, page.page_id.0)?;
    }
    Ok(())
}

/// Previews reflowing `new_text` (or replacing `char_range` within any staged text on `page_index`) on
/// `page_index` (0-based) of an already-opened file descriptor using the page's real PDF font widths and
/// complete page-level overlap validation against `staged_on_page`, untouched siblings, and obstacles (B9 + SF7).
pub fn preview_open_file_block_edit(
    file: std::fs::File,
    password: Option<&[u8]>,
    page_index: usize,
    block_id: &str,
    staged_on_page: &[(String, String)],
    text: &str,
    char_range: Option<(usize, usize)>,
) -> Result<(EditableBlock, ReflowLayout, String), TextEditError> {
    let styled: Vec<(String, String, TextStyleOverride)> = staged_on_page
        .iter()
        .map(|(id, t)| (id.clone(), t.clone(), TextStyleOverride::default()))
        .collect();
    preview_open_file_block_edit_styled(file, password, page_index, block_id, &styled, text, char_range, &TextStyleOverride::default())
}

/// Styled variant of [`preview_open_file_block_edit`] supporting font, size, and colour overrides.
#[allow(clippy::too_many_arguments)]
pub fn preview_open_file_block_edit_styled(
    file: std::fs::File,
    password: Option<&[u8]>,
    page_index: usize,
    block_id: &str,
    staged_on_page: &[(String, String, TextStyleOverride)],
    text: &str,
    char_range: Option<(usize, usize)>,
    style_override: &TextStyleOverride,
) -> Result<(EditableBlock, ReflowLayout, String), TextEditError> {
    let reader = crate::save::open_file_for_save_with_password(file, password).map_err(|_| TextEditError::UnreadablePage)?;
    let page = inspect::decode_page(&reader, page_index)?;
    preview_decoded_block_edit(&reader, &page, block_id, staged_on_page, text, char_range, style_override)
}

/// Previews reflowing `new_text` (or replacing `char_range` within any staged text) on `page_index` (0-based)
/// of `path` using the page's real PDF font widths, opening the file once.
pub fn preview_file_block_edit(
    path: &Path,
    password: Option<&[u8]>,
    page_index: usize,
    block_id: &str,
    staged_on_page: &[(String, String)],
    text: &str,
    char_range: Option<(usize, usize)>,
) -> Result<(EditableBlock, ReflowLayout, String), TextEditError> {
    let file = recto_platform::document_file::open(path).map_err(|_| TextEditError::UnreadablePage)?;
    preview_open_file_block_edit(file, password, page_index, block_id, staged_on_page, text, char_range)
}

/// Fuzz entry point: exercises bounded page inspection, reflow preview, and in-memory rewrite
/// (including fallback subsetting and content-stream encoding) on untrusted PDF bytes without touching disk.
pub fn fuzz_inspect_and_rewrite_bytes(bytes: &[u8]) {
    let options = lopdf::IndexedReaderOptions {
        object_bytes: crate::save::SAVE_OBJECT_BYTES,
        ..lopdf::IndexedReaderOptions::default()
    };
    let Ok(reader) = IndexedReader::open_with_options(lopdf::BytesSource::new(std::sync::Arc::from(bytes)), options) else {
        return;
    };
    let Ok(page) = inspect::decode_page(&reader, 0) else {
        return;
    };
    let Ok(blocks) = inspect::inspect_decoded_page(&page) else {
        return;
    };
    if let Some(block) = blocks.iter().find(|b| b.editable) {
        let _ = preview_decoded_block_edit(&reader, &page, &block.id, &[], "Fuzz ok", None, &TextStyleOverride::default());
        let repl = TextReplacement {
            block_id: block.id.clone(),
            original_hash: block.original_hash,
            new_text: "Fuzz Ω".into(),
            style: TextStyleOverride::default(),
            added_rect: None,
        };
        let mut next_id = 10_000u32;
        let _ = rewrite::apply_replacements_to_page(
            &reader,
            &page,
            &[repl],
            |_| {
                let id = (next_id, 0);
                next_id += 1;
                Ok::<_, ()>(id)
            },
            |()| TextEditError::UnreadablePage,
        );
        let _ = rewrite::strip_block_ops(&page, &block.id);
    }
}

/// Applies one or more verified [`TextReplacement`]s to `page_index` (0-based) of `reader`, allocating new
/// copy-on-write `/Contents` stream(s) and any needed subsetted fallback font objects via `add_obj`, and
/// returning the updated page dictionary ready for `RewriteChanges::write_object` / `RewriteSink`.
pub fn apply_page_text_edits<E>(
    reader: &IndexedReader,
    page_index: usize,
    replacements: &[TextReplacement],
    add_obj: impl FnMut(Object) -> Result<ObjectId, E>,
    map_err: impl FnMut(E) -> TextEditError,
) -> Result<Dictionary, TextEditError> {
    let page = inspect::decode_page(reader, page_index)?;
    let rewritten = rewrite::apply_replacements_to_page(reader, &page, replacements, add_obj, map_err)?;
    Ok(rewritten.page_dict)
}

/// Applies verified [`TextReplacement`]s to `page_index` (0-based) of `reader`, allocating new `/Contents`
/// and any fallback font objects via `add_obj` and returning a [`TextOverlay`] ready to merge into either an
/// own-file page dictionary or an already-remapped imported-page dictionary.
pub fn apply_page_text_edits_overlay<E>(
    reader: &IndexedReader,
    page_index: usize,
    replacements: &[TextReplacement],
    box_override: Option<crate::page_box::PageBoxEdit>,
    add_obj: impl FnMut(Object) -> Result<ObjectId, E>,
    map_err: impl FnMut(E) -> TextEditError,
) -> Result<TextOverlay, TextEditError> {
    let page = inspect::decode_page(reader, page_index)?;
    rewrite::apply_replacements_overlay(&page, replacements, box_override, add_obj, map_err)
}

/// Strips ONLY `block_id`'s text-drawing operators from `page_index` (0-based), returning freshly encoded
/// artwork-only content stream bytes (used by M4 for live PDFium preview while typing).
pub fn strip_block_for_preview(reader: &IndexedReader, page_index: usize, block_id: &str) -> Result<Vec<Vec<u8>>, TextEditError> {
    let page = inspect::decode_page(reader, page_index)?;
    rewrite::strip_block_ops(&page, block_id)
}
