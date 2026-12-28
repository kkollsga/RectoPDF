//! **In-memory live page editing context (`LivePageContext`) for M4:** opens and inspects one active page
//! once off the UI thread, drops the file descriptor and content streams immediately, and supports sub-millisecond
//! live reflow, overlap verification, exact Rust-shaped glyph run positioning, and font byte delivery.

use super::fonts::{PageFonts, bundled_fallback_ttf, extract_embedded_font_bytes, fallback_char_width_1000, standard_14_postscript_name};
use super::inspect::{decode_page, inspect_decoded_page_with_obstacles, page_resources_and_fonts_checked};
use super::model::{EditableBlock, PdfRect, ReflowLayout, ReflowLine, TextEditError, TextStyleOverride};
use super::reflow::{char_advance_pdf_pts, measure_prefix_width, reflow_block_with_style};
use super::rewrite::rects_overlap;
use super::style_fonts::{
    AvailableFont, ResolvedFont, can_allocate_new_fonts, clean_font_display_name, page_addable_fonts, page_available_fonts, resolve_override_font,
};
use crate::nav::{Frame, frame_of};
use lopdf::IndexedReader;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic per-context ID so embedded font keys never collide across documents or reloads (Astra M4 R2 S2).
static NEXT_LIVE_CONTEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Max total embedded font bytes retained per inspected active page (dropped immediately when Edit Text closes).
const MAX_LIVE_EMBEDDED_FONT_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const MAX_LIVE_EMBEDDED_FONTS: usize = 16;

/// One Rust-shaped run of characters positioned along a line's baseline for exact host rendering.
#[derive(Clone, Debug)]
pub struct ShapedGlyphRun {
    /// Font identifier: `"tuffy"`, `"base14:<PostScriptName>"`, or `"emb:<idx>"` (bytes served via [`LivePageContext::font_bytes`]).
    pub font_key: String,
    /// Characters in this run (1-to-1 with `x_offsets` in scalar char order).
    pub text: String,
    /// Exact X offset in PDF points from the line's baseline origin for each character in `text`.
    pub x_offsets: Vec<f32>,
    pub fallback: bool,
}

/// Precomputed peer-block state for one active draft so every keystroke reflows ONLY the active block (Significant #8).
#[derive(Clone, Debug)]
pub struct PreparedLiveEdit {
    block_id: String,
    other_planned: Vec<(usize, ReflowLayout)>,
    other_edited_ids: HashSet<String>,
    other_fallback_chars: HashSet<char>,
    other_std14_fonts: BTreeSet<String>,
}

/// Bounded, read-only snapshot of a single inspected PDF page for live in-place editing (zero open handles).
pub struct LivePageContext {
    frame: Frame,
    blocks: Vec<EditableBlock>,
    obstacles: Vec<PdfRect>,
    fonts: PageFonts,
    /// Embedded PDF font bytes keyed by PDF font resource name -> `(font_key, bytes)`.
    embedded_by_name: HashMap<Vec<u8>, (String, Arc<[u8]>)>,
    /// Lookup from `font_key` (`"emb:<ctx>:<obj>:<idx>"`) -> raw TrueType/OpenType bytes.
    embedded_by_key: HashMap<String, Arc<[u8]>>,
    resources_checked: bool,
    copy_restricted: bool,
}

impl LivePageContext {
    /// Opens an already-verified file descriptor once, decodes `page_index` (0-based), extracts blocks,
    /// obstacles, font metrics, bounded embedded TrueType/OpenType font bytes, and coordinate frame,
    /// and drops the reader immediately (zero held handles).
    pub fn open_file(file: std::fs::File, password: Option<&[u8]>, page_index: usize) -> Result<Self, TextEditError> {
        let reader = crate::save::open_file_for_save_with_password(file, password).map_err(|_| TextEditError::UnreadablePage)?;
        Self::from_reader(&reader, page_index)
    }

    /// Builds a [`LivePageContext`] from an already-open [`IndexedReader`].
    pub fn from_reader(reader: &IndexedReader, page_index: usize) -> Result<Self, TextEditError> {
        let page_map = reader.page_map().map_err(|_| TextEditError::UnreadablePage)?;
        let entry = page_map.get(page_index).ok_or(TextEditError::PageOutOfRange)?;
        let frame = frame_of(reader, entry);
        let page = decode_page(reader, page_index)?;
        let (blocks, obstacles) = inspect_decoded_page_with_obstacles(&page)?;
        let resources_checked = page_resources_and_fonts_checked(reader, &page.page_dict).is_ok();
        let copy_restricted = crate::restricted_by(reader);

        // Extract bounded embedded TrueType/OpenType font streams for verified editable fonts on this page
        // (prioritizing fonts used by editable blocks so switching between embedded PDF fonts renders faithfully).
        let mut embedded_by_name: HashMap<Vec<u8>, (String, Arc<[u8]>)> = HashMap::new();
        let mut embedded_by_key: HashMap<String, Arc<[u8]>> = HashMap::new();
        let mut total_font_bytes = 0usize;
        let mut candidate_fonts: Vec<Vec<u8>> = Vec::new();
        for blk in &blocks {
            if blk.editable && !candidate_fonts.contains(&blk.style.font_name) {
                candidate_fonts.push(blk.style.font_name.clone());
            }
        }
        for (name, info) in &page.fonts.fonts {
            if info.has_reliable_encoding && !info.is_vertical && !info.metrics_broken && !candidate_fonts.contains(name) {
                candidate_fonts.push(name.clone());
            }
        }
        let ctx_id = NEXT_LIVE_CONTEXT_ID.fetch_add(1, Ordering::Relaxed);
        for font_name in candidate_fonts {
            if embedded_by_name.len() >= MAX_LIVE_EMBEDDED_FONTS {
                break;
            }
            if let Some(info) = page.fonts.fonts.get(&font_name)
                && info.is_recto_fallback
            {
                continue;
            }
            if let Some(bytes) = extract_embedded_font_bytes(reader, &page.page_dict, &font_name)
                && total_font_bytes.saturating_add(bytes.len()) <= MAX_LIVE_EMBEDDED_FONT_TOTAL_BYTES
            {
                total_font_bytes += bytes.len();
                let key = format!("emb:{ctx_id}:{}:{}", page.page_id.0, embedded_by_name.len());
                let arc: Arc<[u8]> = Arc::from(bytes);
                embedded_by_key.insert(key.clone(), Arc::clone(&arc));
                embedded_by_name.insert(font_name, (key, arc));
            }
        }

        Ok(Self {
            frame,
            blocks,
            obstacles,
            fonts: page.fonts,
            embedded_by_name,
            embedded_by_key,
            resources_checked,
            copy_restricted,
        })
    }

    /// Creates a minimal [`LivePageContext`] for an inserted blank page so `+ Text Box` can place and
    /// reflow text live on blank pages without opening any file (Edit Mode M5).
    #[must_use]
    pub fn from_blank_size(size: [f32; 2]) -> Self {
        let w = if size[0].is_finite() && size[0] > 0.0 { size[0] } else { 612.0 };
        let h = if size[1].is_finite() && size[1] > 0.0 { size[1] } else { 792.0 };
        Self {
            frame: Frame {
                left: 0.0,
                bottom: 0.0,
                right: w,
                top: h,
                turns: 0,
            },
            blocks: Vec::new(),
            obstacles: Vec::new(),
            fonts: PageFonts::default(),
            embedded_by_name: HashMap::new(),
            embedded_by_key: HashMap::new(),
            resources_checked: true,
            copy_restricted: false,
        }
    }

    /// Updates this context's coordinate frame to reflect a staged [`crate::page_box::PageBoxEdit`].
    pub fn apply_box_edit(&mut self, edit: crate::page_box::PageBoxEdit) {
        let vis = edit.visible_box_pt();
        self.frame.left = vis[0];
        self.frame.bottom = vis[1];
        self.frame.right = vis[2];
        self.frame.top = vis[3];
    }

    /// Builds a synthetic [`EditableBlock`] for an added text box (tolerating later page crops so existing
    /// added text remains editable/renderable as clippable content — Astra M5 S11).
    pub fn added_box_block(
        &self,
        block_id: &str,
        rect_tenths: [i32; 4],
        style_override: &TextStyleOverride,
    ) -> Result<(EditableBlock, TextStyleOverride), TextEditError> {
        let page_box = PdfRect::new(self.frame.left, self.frame.bottom, self.frame.right, self.frame.top);
        super::add_box::synthetic_added_block_clippable(block_id.to_owned(), rect_tenths, page_box, style_override)
    }

    /// Reflows an added text box (`rect_tenths` in tenths of a PDF point) using the exact same metrics & font rules
    /// as [`crate::text_edit::preview_added_text_box`], returning `(synthetic_block, layout)`.
    pub fn reflow_added_box(
        &self,
        block_id: &str,
        rect_tenths: [i32; 4],
        style_override: &TextStyleOverride,
        new_text: &str,
    ) -> Result<(EditableBlock, ReflowLayout), TextEditError> {
        let (block, eff_style) = self.added_box_block(block_id, rect_tenths, style_override)?;
        let resolved = resolve_override_font(&self.fonts, &block, &eff_style)?;
        let layout = reflow_block_with_style(&block, resolved.font_info(), resolved.force_fallback(), &eff_style, new_text)?;
        Ok((block, layout))
    }

    /// Verified editable fonts already present/embedded in this PDF page (zero system-font guessing).
    #[must_use]
    pub fn available_fonts(&self) -> Vec<AvailableFont> {
        page_available_fonts(&self.fonts)
    }

    /// Explicit "Add Font to PDF…" fonts not already present on this PDF page.
    #[must_use]
    pub fn addable_fonts(&self) -> Vec<AvailableFont> {
        page_addable_fonts(&self.fonts)
    }

    /// Human-readable font label for `block`'s original PDF font.
    #[must_use]
    pub fn block_font_label(&self, block: &EditableBlock) -> String {
        if let Some(info) = self.fonts.fonts.get(&block.style.font_name) {
            clean_font_display_name(&info.base_font, &block.style.font_name)
        } else {
            String::from_utf8_lossy(&block.style.font_name).into_owned()
        }
    }

    /// Whether the inspected source PDF's encryption permissions ask that its text not be copied.
    #[must_use]
    pub fn copy_restricted(&self) -> bool {
        self.copy_restricted
    }

    /// Coordinate frame (`/MediaBox` ∩ `/CropBox` + native `/Rotate`) matching PDFium's displayed page layer.
    #[must_use]
    pub fn frame(&self) -> Frame {
        self.frame
    }

    /// Detected text blocks on this page (paragraphs, headings, running headers/footers, list items, captions).
    #[must_use]
    pub fn blocks(&self) -> &[EditableBlock] {
        &self.blocks
    }

    /// Looks up a block by deterministic anchor ID.
    #[must_use]
    pub fn block(&self, block_id: &str) -> Option<&EditableBlock> {
        self.blocks.iter().find(|b| b.id == block_id)
    }

    /// Returns raw TrueType/OpenType bytes for `font_key` (`"tuffy"` or an embedded `"emb:..."` key).
    #[must_use]
    pub fn font_bytes(&self, font_key: &str) -> Option<Vec<u8>> {
        if font_key == "tuffy" {
            return Some(bundled_fallback_ttf().to_vec());
        }
        self.embedded_by_key.get(font_key).map(|b| b.to_vec())
    }

    /// Resolves the exact font key for non-fallback characters of `block`:
    /// embedded PDF font bytes > verified RectoTuffy > Standard 14 PostScript font > bundled `"tuffy"`.
    #[must_use]
    pub fn primary_font_key(&self, block: &EditableBlock) -> String {
        self.primary_font_key_with_style(block, &TextStyleOverride::default())
    }

    /// Resolves the exact font key for `block` after applying `style`.
    #[must_use]
    pub fn primary_font_key_with_style(&self, block: &EditableBlock, style: &TextStyleOverride) -> String {
        match resolve_override_font(&self.fonts, block, style) {
            Ok(ResolvedFont::ExistingPage { res_name, info }) => {
                if let Some((key, _)) = self.embedded_by_name.get(&res_name) {
                    return key.clone();
                }
                if let Some(info) = info {
                    if info.is_recto_fallback {
                        return "tuffy".to_owned();
                    }
                    if info.is_standard_14
                        && let Some(ps) = standard_14_postscript_name(&info.base_font)
                    {
                        return format!("base14:{ps}");
                    }
                }
                "tuffy".to_owned()
            }
            Ok(ResolvedFont::AddedStandard14 { base_font, .. }) => standard_14_postscript_name(&base_font)
                .map(|ps| format!("base14:{ps}"))
                .unwrap_or_else(|| "tuffy".to_owned()),
            Ok(ResolvedFont::BundledFallback) | Err(_) => "tuffy".to_owned(),
        }
    }

    /// Produces exact per-run, per-character X offsets along the baseline for `line` in `block`'s style.
    #[must_use]
    pub fn shape_line_runs(&self, block: &EditableBlock, line: &ReflowLine) -> Vec<ShapedGlyphRun> {
        self.shape_line_runs_with_style(block, &TextStyleOverride::default(), line)
    }

    /// Produces exact per-run, per-character X offsets along the baseline for `line` using `style`.
    #[must_use]
    pub fn shape_line_runs_with_style(&self, block: &EditableBlock, style: &TextStyleOverride, line: &ReflowLine) -> Vec<ShapedGlyphRun> {
        let resolved = resolve_override_font(&self.fonts, block, style).ok();
        let font = resolved.as_ref().and_then(ResolvedFont::font_info);
        let eff_style = style.effective_style(&block.style);
        let primary_key = self.primary_font_key_with_style(block, style);
        let mut cursor = 0.0f32;
        let mut out = Vec::with_capacity(line.runs.len());
        for run in &line.runs {
            let mut x_offsets = Vec::with_capacity(run.text.chars().count());
            for ch in run.text.chars() {
                x_offsets.push(cursor);
                cursor += char_advance_pdf_pts(ch, font, &eff_style, run.use_fallback);
            }
            out.push(ShapedGlyphRun {
                font_key: if run.use_fallback { "tuffy".to_owned() } else { primary_key.clone() },
                text: run.text.clone(),
                x_offsets,
                fallback: run.use_fallback,
            });
        }
        out
    }

    /// Precomputes all other staged blocks on this page ONCE when opening a draft so keystrokes only reflow `block_id`.
    pub fn prepare_live_edit(&self, block_id: &str, staged_on_page: &[(String, String)]) -> Result<PreparedLiveEdit, TextEditError> {
        let styled: Vec<(String, String, TextStyleOverride)> = staged_on_page
            .iter()
            .map(|(id, t)| (id.clone(), t.clone(), TextStyleOverride::default()))
            .collect();
        self.prepare_live_edit_styled(block_id, &styled)
    }

    /// Style-aware variant of [`Self::prepare_live_edit`].
    pub fn prepare_live_edit_styled(&self, block_id: &str, staged_on_page: &[(String, String, TextStyleOverride)]) -> Result<PreparedLiveEdit, TextEditError> {
        let block = self.block(block_id).ok_or(TextEditError::BlockNotFound)?;
        if let Some(refusal) = block.refusal {
            return Err(TextEditError::NotEditable(refusal));
        }
        let mut other_planned = Vec::new();
        let mut other_edited_ids = HashSet::new();
        let mut other_fallback_chars = HashSet::new();
        let mut other_std14_fonts = BTreeSet::new();
        for (other_id, other_text, other_style) in staged_on_page {
            if other_id == block_id {
                continue;
            }
            let (idx, other_block) = self
                .blocks
                .iter()
                .enumerate()
                .find(|(_, b)| b.id == *other_id)
                .ok_or(TextEditError::BlockNotFound)?;
            if !other_block.editable {
                return Err(TextEditError::NotEditable(
                    other_block.refusal.unwrap_or(super::model::EditRefusal::ComplexContentStructure),
                ));
            }
            let resolved = resolve_override_font(&self.fonts, other_block, other_style)?;
            let other_layout = reflow_block_with_style(other_block, resolved.font_info(), resolved.force_fallback(), other_style, other_text)?;
            if other_layout.overflow {
                return Err(TextEditError::Overflow {
                    overflow_lines: other_layout.overflow_lines,
                    overflow_chars: other_layout.overflow_chars,
                });
            }
            if let Some(base) = resolved.added_std14_base()
                && other_layout.lines.iter().any(|l| l.runs.iter().any(|r| !r.use_fallback))
            {
                other_std14_fonts.insert(base.to_owned());
            }
            if other_layout.uses_fallback_font {
                for line in &other_layout.lines {
                    for run in &line.runs {
                        if run.use_fallback {
                            other_fallback_chars.extend(run.text.chars());
                        }
                    }
                }
            }
            other_edited_ids.insert(other_block.id.clone());
            other_planned.push((idx, other_layout));
        }
        Ok(PreparedLiveEdit {
            block_id: block_id.to_owned(),
            other_planned,
            other_edited_ids,
            other_fallback_chars,
            other_std14_fonts,
        })
    }

    /// Fast per-keystroke reflow reusing [`PreparedLiveEdit`] (reflows ONLY the active block).
    pub fn reflow_prepared(&self, prepared: &PreparedLiveEdit, new_text: &str) -> Result<ReflowLayout, TextEditError> {
        self.reflow_prepared_with_style(prepared, &TextStyleOverride::default(), new_text)
    }

    /// Style-aware fast per-keystroke reflow reusing [`PreparedLiveEdit`] (zero peer layout cloning and zero
    /// synchronous TrueType subsetting on the UI thread — Astra M4 R2 S6).
    pub fn reflow_prepared_with_style(
        &self,
        prepared: &PreparedLiveEdit,
        style_override: &TextStyleOverride,
        new_text: &str,
    ) -> Result<ReflowLayout, TextEditError> {
        let block = self.block(&prepared.block_id).ok_or(TextEditError::BlockNotFound)?;
        let mut has_fallback = !prepared.other_fallback_chars.is_empty();
        let mut extra_std14 = 0usize;

        if new_text == block.text && style_override.is_empty() {
            let mut layout = match reflow_block_with_style(block, self.fonts.fonts.get(&block.style.font_name), false, style_override, new_text) {
                Ok(mut l) => {
                    l.overflow = false;
                    l.overflow_lines = 0;
                    l.overflow_chars = 0;
                    l
                }
                Err(_) => ReflowLayout {
                    lines: Vec::new(),
                    used_bbox: block.bbox,
                    overflow: false,
                    overflow_lines: 0,
                    overflow_chars: 0,
                    uses_fallback_font: false,
                },
            };
            // Check whether any other staged edit overlaps the restored untouched block.
            if self.other_overlaps_restored(prepared, block) {
                layout.overflow = true;
                layout.overflow_lines = 1;
                layout.overflow_chars = 1;
            }
            if !layout.overflow {
                self.check_new_fonts_fast(prepared.other_std14_fonts.len(), has_fallback)?;
            }
            return Ok(layout);
        }

        let resolved = resolve_override_font(&self.fonts, block, style_override)?;
        let mut layout = reflow_block_with_style(block, resolved.font_info(), resolved.force_fallback(), style_override, new_text)?;
        if !layout.overflow {
            if let Some(base) = resolved.added_std14_base()
                && layout.lines.iter().any(|l| l.runs.iter().any(|r| !r.use_fallback))
                && !prepared.other_std14_fonts.contains(base)
            {
                extra_std14 = 1;
            }
            if layout.uses_fallback_font {
                has_fallback = true;
                // Cheap O(chars) glyph presence check in bundled Tuffy (full subsetting runs off-thread at commit/save).
                for line in &layout.lines {
                    for run in &line.runs {
                        if run.use_fallback && run.text.chars().any(|ch| fallback_char_width_1000(ch).is_none()) {
                            return Err(TextEditError::FontSubsetFailed);
                        }
                    }
                }
            }
            if !layout.lines.is_empty() && self.active_overlaps(prepared, block, layout.used_bbox) {
                layout.overflow = true;
                layout.overflow_lines = layout.overflow_lines.max(1);
                layout.overflow_chars = layout.overflow_chars.max(layout.lines.last().map_or(1, |l| l.text.chars().count().max(1)));
            } else {
                self.check_new_fonts_fast(prepared.other_std14_fonts.len() + extra_std14, has_fallback)?;
            }
        }
        Ok(layout)
    }

    fn other_overlaps_restored(&self, prepared: &PreparedLiveEdit, restored: &EditableBlock) -> bool {
        for (_, lay) in &prepared.other_planned {
            if !lay.lines.is_empty() && rects_overlap(lay.used_bbox, restored.bbox) {
                return true;
            }
        }
        false
    }

    fn active_overlaps(&self, prepared: &PreparedLiveEdit, active: &EditableBlock, r_active: PdfRect) -> bool {
        for (_, lay) in &prepared.other_planned {
            if !lay.lines.is_empty() && rects_overlap(r_active, lay.used_bbox) {
                return true;
            }
        }
        for other in &self.blocks {
            if other.id != active.id && !prepared.other_edited_ids.contains(&other.id) && rects_overlap(r_active, other.bbox) {
                return true;
            }
        }
        for obs in &self.obstacles {
            if rects_overlap(r_active, *obs) {
                return true;
            }
        }
        false
    }

    /// Convenience one-shot live reflow (used for committed overlays and standalone calls).
    pub fn reflow_live(&self, block_id: &str, staged_on_page: &[(String, String)], new_text: &str) -> Result<ReflowLayout, TextEditError> {
        let prepared = self.prepare_live_edit(block_id, staged_on_page)?;
        self.reflow_prepared(&prepared, new_text)
    }

    /// Style-aware one-shot live reflow.
    pub fn reflow_live_with_style(
        &self,
        block_id: &str,
        staged_on_page: &[(String, String, TextStyleOverride)],
        style_override: &TextStyleOverride,
        new_text: &str,
    ) -> Result<ReflowLayout, TextEditError> {
        let prepared = self.prepare_live_edit_styled(block_id, staged_on_page)?;
        self.reflow_prepared_with_style(&prepared, style_override, new_text)
    }

    fn check_new_fonts_fast(&self, std14_count: usize, has_fallback: bool) -> Result<(), TextEditError> {
        let total = std14_count + usize::from(has_fallback);
        if total == 0 {
            return Ok(());
        }
        if !can_allocate_new_fonts(&self.fonts, total) {
            return Err(TextEditError::TooComplex("too many font resources to allocate a collision-free font name"));
        }
        if !self.resources_checked {
            return Err(TextEditError::RewriteFailed("couldn't resolve page resources".into()));
        }
        Ok(())
    }

    /// Exact horizontal width in PDF points of `prefix` rendered in `block`'s font/style (used for caret & selection boxes).
    #[must_use]
    pub fn measure_prefix(&self, block: &EditableBlock, prefix: &str) -> f32 {
        self.measure_prefix_with_style(block, &TextStyleOverride::default(), prefix)
    }

    /// Style-aware horizontal width in PDF points of `prefix`.
    #[must_use]
    pub fn measure_prefix_with_style(&self, block: &EditableBlock, style: &TextStyleOverride, prefix: &str) -> f32 {
        let resolved = resolve_override_font(&self.fonts, block, style).ok();
        let font = resolved.as_ref().filter(|r| !r.force_fallback()).and_then(ResolvedFont::font_info);
        let eff = style.effective_style(&block.style);
        measure_prefix_width(prefix, font, &eff)
    }

    /// Ascent and descent in PDF points for `block`'s primary font (used for caret height & selection rects).
    #[must_use]
    pub fn font_vertical_extents(&self, block: &EditableBlock) -> (f32, f32) {
        self.font_vertical_extents_with_style(block, &TextStyleOverride::default())
    }

    /// Style-aware ascent and descent in PDF points for caret height and selection rects.
    #[must_use]
    pub fn font_vertical_extents_with_style(&self, block: &EditableBlock, style: &TextStyleOverride) -> (f32, f32) {
        let resolved = resolve_override_font(&self.fonts, block, style).ok();
        let font = resolved.as_ref().filter(|r| !r.force_fallback()).and_then(ResolvedFont::font_info);
        let eff = style.effective_style(&block.style);
        let asc = font.map_or(850.0, |f| f.ascent_1000) / 1000.0 * eff.font_size;
        let desc = font.map_or(250.0, |f| f.descent_1000) / 1000.0 * eff.font_size;
        (asc.max(eff.font_size * 0.75), desc.max(eff.font_size * 0.2))
    }
}
