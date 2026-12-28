//! True PDF content-stream operator replacement (never white-box masking), copy-on-write stream & resource
//! allocation, fallback font subset embedding, and artwork-only block stripping for M4 live preview.

use super::add_box::{plan_added_box, wrap_added_box_ops};
use super::fonts::FallbackFontSubset;
use super::inspect::{
    DecodedPage, SavedTextState, compute_saved_states_at, inspect_decoded_page, inspect_decoded_page_with_obstacles, page_resources_and_fonts_checked,
};
use super::model::{EditableBlock, OpSpan, PdfRect, ReflowLayout, TextColor, TextEditError, TextReplacement, TextStyle};
use super::reflow::reflow_block_with_style;
use super::style_fonts::{ResolvedFont, alloc_fresh_font_name, can_allocate_new_fonts, resolve_override_font, write_standard_14_font_dict};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, IndexedReader, Object, ObjectId, Stream, StringFormat};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write as _;

/// Result of applying verified text replacements to one page: updated copy-on-write page dictionary.
pub(crate) struct RewrittenPage {
    pub(crate) page_dict: Dictionary,
}

/// One entry in a rewritten page's `/Contents`, tracking provenance explicitly so newly allocated destination
/// stream IDs can NEVER collide with untouched original source stream IDs during imported-page remapping (B2).
#[derive(Clone, Debug)]
pub enum ContentStreamRef {
    /// Newly written stream allocated via `add_obj` in the destination writer (never remap).
    New(ObjectId),
    /// Untouched original `/Contents` entry from the source page (remap when importing into another file).
    Original(Object),
}

/// Overlay produced by applying verified text replacements to a page: provenance-tagged `/Contents` entries
/// and any newly allocated font resources `(resource_name, font_object_id)` (fallback subset and/or explicitly
/// added Standard 14 Type1 fonts). Empty when reusing existing PDF fonts.
pub struct TextOverlay {
    pub streams: Vec<ContentStreamRef>,
    pub added_fonts: Vec<(Vec<u8>, ObjectId)>,
}

impl TextOverlay {
    /// Converts `streams` into an own-file `/Contents` `Object` (without remapping).
    #[must_use]
    pub fn into_own_contents(mut self) -> (Object, Vec<(Vec<u8>, ObjectId)>) {
        let mut refs: Vec<Object> = self
            .streams
            .drain(..)
            .map(|entry| match entry {
                ContentStreamRef::New(id) => Object::Reference(id),
                ContentStreamRef::Original(obj) => obj,
            })
            .collect();
        let contents = if refs.len() == 1 { refs.pop().expect("one") } else { Object::Array(refs) };
        (contents, self.added_fonts)
    }
}

/// Applies all `replacements` to `page` and returns the copy-on-write [`TextOverlay`] ready to merge into
/// either an own-file page dictionary or an already-remapped imported-page dictionary.
pub(crate) fn apply_replacements_overlay<E>(
    page: &DecodedPage,
    replacements: &[TextReplacement],
    box_override: Option<crate::page_box::PageBoxEdit>,
    mut add_obj: impl FnMut(Object) -> Result<ObjectId, E>,
    mut map_err: impl FnMut(E) -> TextEditError,
) -> Result<TextOverlay, TextEditError> {
    let (blocks, obstacles) = inspect_decoded_page_with_obstacles(page)?;
    let mut by_id: HashMap<&str, &EditableBlock> = HashMap::with_capacity(blocks.len());
    for b in &blocks {
        by_id.insert(b.id.as_str(), b);
    }

    // Validate EVERY replacement (existing block OR M5 added text box), style override, and reflow BEFORE mutating any stream or allocating any PDF object.
    let mut seen_ids: HashSet<&str> = HashSet::with_capacity(replacements.len());
    let mut planned: Vec<(&EditableBlock, ReflowLayout, TextStyle, Option<String>)> = Vec::with_capacity(replacements.len());
    let mut planned_added: Vec<(EditableBlock, ReflowLayout, TextStyle, Option<String>)> = Vec::new();
    let mut fallback_chars: HashSet<char> = HashSet::new();
    let mut needed_std14: BTreeSet<String> = BTreeSet::new();

    for repl in replacements {
        if !seen_ids.insert(repl.block_id.as_str()) {
            return Err(TextEditError::RewriteFailed("duplicate block replacement in one page".into()));
        }
        if let Some(rect_tenths) = repl.added_rect {
            if !repl.new_text.is_empty() {
                planned_added.push(plan_added_box(page, repl, rect_tenths, box_override, &mut needed_std14, &mut fallback_chars)?);
            }
            continue;
        }
        let block = by_id.get(repl.block_id.as_str()).copied().ok_or(TextEditError::BlockNotFound)?;
        if block.original_hash != repl.original_hash {
            return Err(TextEditError::BlockChanged);
        }
        if !block.editable {
            return Err(TextEditError::NotEditable(
                block.refusal.unwrap_or(super::model::EditRefusal::ComplexContentStructure),
            ));
        }
        let resolved = resolve_override_font(&page.fonts, block, &repl.style)?;
        let layout = reflow_block_with_style(block, resolved.font_info(), resolved.force_fallback(), &repl.style, &repl.new_text)?;
        if layout.overflow {
            return Err(TextEditError::Overflow {
                overflow_lines: layout.overflow_lines,
                overflow_chars: layout.overflow_chars,
            });
        }
        let mut eff_style = repl.style.effective_style(&block.style);
        let std14_base = match &resolved {
            ResolvedFont::ExistingPage { res_name, .. } => {
                eff_style.font_name = res_name.clone();
                None
            }
            ResolvedFont::AddedStandard14 { base_font, .. } => {
                // Only allocate the Standard 14 font if at least one non-fallback run uses it.
                let uses_primary = layout.lines.iter().any(|l| l.runs.iter().any(|r| !r.use_fallback));
                if uses_primary {
                    needed_std14.insert(base_font.clone());
                    Some(base_font.clone())
                } else {
                    None
                }
            }
            ResolvedFont::BundledFallback => None,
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
        planned.push((block, layout, eff_style, std14_base));
    }

    // B9: Verify no planned replacement overlaps another planned replacement, any untouched block, or any obstacle.
    let overlap_view: Vec<(&EditableBlock, ReflowLayout)> = planned.iter().map(|(b, l, _, _)| (*b, l.clone())).collect();
    verify_no_overlap(&overlap_view, &blocks, &seen_ids, &obstacles)?;

    let (added_fonts, std14_names, fallback_font) = allocate_overlay_fonts(page, needed_std14, &fallback_chars, &mut add_obj, &mut map_err)?;

    let mut stream_edits: HashMap<usize, Vec<(OpSpan, Vec<Operation>)>> = HashMap::new();
    for (block, layout, mut eff_style, std14_base) in planned {
        if let Some(base) = std14_base
            && let Some(res_name) = std14_names.get(&base)
        {
            eff_style.font_name = res_name.clone();
        }
        let emitted = emit_layout_ops(block, &eff_style, &layout, fallback_font.as_ref().map(|(n, s)| (n.as_slice(), s)));
        for (span_idx, span) in block.op_spans.iter().enumerate() {
            let ops = if span_idx == 0 { emitted.clone() } else { Vec::new() };
            stream_edits.entry(span.stream_index).or_default().push((span.clone(), ops));
        }
    }

    // Collect every needed state checkpoint across ALL edited spans and compute them in ONE O(total_ops) pass (B4).
    let mut state_targets: HashSet<(usize, usize)> = HashSet::new();
    for (&stream_idx, edits) in &stream_edits {
        for (span, _) in edits {
            if span.start_op == span.bt_index && span.end_op == span.et_index {
                state_targets.insert((stream_idx, span.start_op));
                state_targets.insert((stream_idx, span.end_op + 1));
            } else {
                state_targets.insert((stream_idx, span.end_op + 1));
            }
        }
    }
    let saved_states = compute_saved_states_at(&page.streams, &state_targets, &page.fonts);

    // B2: Only re-encode streams that actually have edits; preserve untouched streams verbatim with explicit provenance!
    let mut streams: Vec<ContentStreamRef> = Vec::with_capacity(page.streams.len() + usize::from(!planned_added.is_empty()));
    for stream_idx in 0..page.streams.len() {
        if let Some(mut edits) = stream_edits.remove(&stream_idx) {
            let mut ops = page.streams[stream_idx].clone();
            edits.sort_by_key(|a| std::cmp::Reverse(a.0.start_op));
            for (span, replacement_ops) in edits {
                splice_span(&page.streams[stream_idx], stream_idx, &mut ops, &span, replacement_ops, &saved_states)?;
            }
            let raw = Content { operations: ops }.encode().map_err(|e| TextEditError::RewriteFailed(e.to_string()))?;
            let stream = compress_stream(raw);
            let id = add_obj(Object::Stream(stream)).map_err(&mut map_err)?;
            streams.push(ContentStreamRef::New(id));
        } else if let Some(orig) = page.stream_objects.get(stream_idx) {
            streams.push(ContentStreamRef::Original(orig.clone()));
        } else {
            return Err(TextEditError::UnreadablePage);
        }
    }
    if !planned_added.is_empty() {
        append_isolated_added_boxes(
            &page.streams,
            &mut streams,
            planned_added,
            &std14_names,
            fallback_font.as_ref().map(|(n, s)| (n.as_slice(), s)),
            &mut add_obj,
            &mut map_err,
        )?;
    }
    Ok(TextOverlay { streams, added_fonts })
}

type AllocatedOverlayFonts = (Vec<(Vec<u8>, ObjectId)>, HashMap<String, Vec<u8>>, Option<(Vec<u8>, FallbackFontSubset)>);

fn allocate_overlay_fonts<E>(
    page: &DecodedPage,
    needed_std14: BTreeSet<String>,
    fallback_chars: &HashSet<char>,
    add_obj: &mut impl FnMut(Object) -> Result<ObjectId, E>,
    map_err: &mut impl FnMut(E) -> TextEditError,
) -> Result<AllocatedOverlayFonts, TextEditError> {
    let total_new_fonts = needed_std14.len() + usize::from(!fallback_chars.is_empty());
    if !can_allocate_new_fonts(&page.fonts, total_new_fonts) {
        return Err(TextEditError::TooComplex("too many font resources to allocate a collision-free font name"));
    }
    let mut claimed_names: HashSet<Vec<u8>> = HashSet::new();
    let mut added_fonts: Vec<(Vec<u8>, ObjectId)> = Vec::with_capacity(total_new_fonts);
    let mut std14_names: HashMap<String, Vec<u8>> = HashMap::with_capacity(needed_std14.len());
    for base_font in needed_std14 {
        let res_name = alloc_fresh_font_name(&page.fonts, "RectoS", &mut claimed_names)
            .ok_or(TextEditError::TooComplex("too many font resources to allocate a collision-free font name"))?;
        let font_id = write_standard_14_font_dict(&base_font, &mut *add_obj).map_err(&mut *map_err)?;
        added_fonts.push((res_name.clone(), font_id));
        std14_names.insert(base_font, res_name);
    }
    let fallback_font = if !fallback_chars.is_empty() {
        let subset = FallbackFontSubset::build(fallback_chars, page.page_id.0)?;
        let res_name = alloc_fresh_font_name(&page.fonts, "RectoF", &mut claimed_names)
            .ok_or(TextEditError::TooComplex("too many font resources to allocate a collision-free fallback name"))?;
        let font_id = subset.write_objects(&mut *add_obj).map_err(&mut *map_err)?;
        added_fonts.push((res_name.clone(), font_id));
        Some((res_name, subset))
    } else {
        None
    };
    Ok((added_fonts, std14_names, fallback_font))
}

#[allow(clippy::too_many_arguments)]
fn append_isolated_added_boxes<E>(
    existing_streams: &[Vec<Operation>],
    streams: &mut Vec<ContentStreamRef>,
    planned_added: Vec<(EditableBlock, ReflowLayout, TextStyle, Option<String>)>,
    std14_names: &HashMap<String, Vec<u8>>,
    fallback_font: Option<(&[u8], &FallbackFontSubset)>,
    add_obj: &mut impl FnMut(Object) -> Result<ObjectId, E>,
    map_err: &mut impl FnMut(E) -> TextEditError,
) -> Result<(), TextEditError> {
    let suffix_qs = if !streams.is_empty() {
        let (prefix_qs, close_qs) = checked_isolation_qs(existing_streams)?;
        let mut q_bytes = Vec::with_capacity(prefix_qs * 2);
        for _ in 0..prefix_qs {
            q_bytes.extend_from_slice(b"q\n");
        }
        let q_id = add_obj(Object::Stream(compress_stream(q_bytes))).map_err(&mut *map_err)?;
        streams.insert(0, ContentStreamRef::New(q_id));
        close_qs
    } else {
        0
    };
    let id = write_added_boxes_stream(planned_added, std14_names, fallback_font, suffix_qs, add_obj, map_err)?;
    streams.push(ContentStreamRef::New(id));
    Ok(())
}

/// Computes exact `(prefix_q_count, suffix_Q_count)` needed to isolate preceding streams from appended added boxes,
/// refusing streams whose nesting or underflow exceeds the supported graphics-state depth (64) rather than clamping
/// silently (Astra M5 S15).
pub(crate) fn checked_isolation_qs(streams: &[Vec<Operation>]) -> Result<(usize, usize), TextEditError> {
    const MAX_ISOLATION_DEPTH: i32 = 64;
    let (min_depth, max_depth, final_depth) = q_stack_balance(streams);
    let prefix_qs = 1i32.saturating_add((-min_depth).max(0));
    let peak_depth = prefix_qs.saturating_add(max_depth);
    let close_qs = prefix_qs.saturating_add(final_depth);
    if !(1..=MAX_ISOLATION_DEPTH).contains(&prefix_qs) || peak_depth > MAX_ISOLATION_DEPTH || !(1..=MAX_ISOLATION_DEPTH).contains(&close_qs) {
        return Err(TextEditError::TooComplex("page graphics state is too unbalanced to add text safely"));
    }
    Ok((prefix_qs as usize, close_qs as usize))
}

fn q_stack_balance(streams: &[Vec<Operation>]) -> (i32, i32, i32) {
    let mut depth = 0i32;
    let mut min_depth = 0i32;
    let mut max_depth = 0i32;
    for ops in streams {
        for op in ops {
            match op.operator.as_str() {
                "q" => {
                    depth = depth.saturating_add(1);
                    max_depth = max_depth.max(depth);
                }
                "Q" => {
                    depth = depth.saturating_sub(1);
                    min_depth = min_depth.min(depth);
                }
                _ => {}
            }
        }
    }
    (min_depth, max_depth, depth)
}

fn write_added_boxes_stream<E>(
    planned_added: Vec<(EditableBlock, ReflowLayout, TextStyle, Option<String>)>,
    std14_names: &HashMap<String, Vec<u8>>,
    fallback_font: Option<(&[u8], &FallbackFontSubset)>,
    close_preceding_qs: usize,
    add_obj: &mut impl FnMut(Object) -> Result<ObjectId, E>,
    map_err: &mut impl FnMut(E) -> TextEditError,
) -> Result<ObjectId, TextEditError> {
    let mut added_ops = Vec::with_capacity(close_preceding_qs);
    for _ in 0..close_preceding_qs {
        added_ops.push(Operation::new("Q", vec![]));
    }
    for (block, layout, mut eff_style, std14_base) in planned_added {
        if let Some(base) = std14_base
            && let Some(res_name) = std14_names.get(&base)
        {
            eff_style.font_name = res_name.clone();
        }
        let bt_ops = emit_layout_ops(&block, &eff_style, &layout, fallback_font);
        added_ops.extend(wrap_added_box_ops(bt_ops));
    }
    let raw = Content { operations: added_ops }
        .encode()
        .map_err(|e| TextEditError::RewriteFailed(e.to_string()))?;
    add_obj(Object::Stream(compress_stream(raw))).map_err(map_err)
}

pub(crate) fn rects_overlap(a: PdfRect, b: PdfRect) -> bool {
    a.x0 < b.x1 - 0.5 && b.x0 < a.x1 - 0.5 && a.y0 < b.y1 - 0.5 && b.y0 < a.y1 - 0.5
}

pub(crate) fn verify_no_overlap(
    planned: &[(&EditableBlock, ReflowLayout)],
    all_blocks: &[EditableBlock],
    edited_ids: &HashSet<&str>,
    obstacles: &[PdfRect],
) -> Result<(), TextEditError> {
    for (i, (_, layout_i)) in planned.iter().enumerate() {
        if layout_i.lines.is_empty() {
            continue;
        }
        let r_i = layout_i.used_bbox;
        // Check pairwise against other edited blocks.
        for (_, layout_j) in &planned[i + 1..] {
            if !layout_j.lines.is_empty() && rects_overlap(r_i, layout_j.used_bbox) {
                return Err(TextEditError::Overflow {
                    overflow_lines: 1,
                    overflow_chars: layout_i.lines.last().map_or(1, |l| l.text.chars().count().max(1)),
                });
            }
        }
        // Check against untouched blocks.
        for other in all_blocks {
            if !edited_ids.contains(other.id.as_str()) && rects_overlap(r_i, other.bbox) {
                return Err(TextEditError::Overflow {
                    overflow_lines: 1,
                    overflow_chars: layout_i.lines.last().map_or(1, |l| l.text.chars().count().max(1)),
                });
            }
        }
        // Check against non-text obstacles.
        for obs in obstacles {
            if rects_overlap(r_i, *obs) {
                return Err(TextEditError::Overflow {
                    overflow_lines: 1,
                    overflow_chars: layout_i.lines.last().map_or(1, |l| l.text.chars().count().max(1)),
                });
            }
        }
    }
    Ok(())
}

/// Applies all `replacements` to `page` via true content-stream operator replacement, allocating fresh
/// copy-on-write `/Contents` stream(s) and `/Resources` font entries via `add_obj`.
pub(crate) fn apply_replacements_to_page<E>(
    reader: &IndexedReader,
    page: &DecodedPage,
    replacements: &[TextReplacement],
    add_obj: impl FnMut(Object) -> Result<ObjectId, E>,
    map_err: impl FnMut(E) -> TextEditError,
) -> Result<RewrittenPage, TextEditError> {
    if replacements.is_empty() {
        return Ok(RewrittenPage {
            page_dict: page.page_dict.clone(),
        });
    }
    let overlay = apply_replacements_overlay(page, replacements, None, add_obj, map_err)?;
    let mut page_dict = page.page_dict.clone();
    merge_overlay_into_page_dict(Some((reader, &page.page_dict)), &mut page_dict, overlay)?;
    Ok(RewrittenPage { page_dict })
}

/// Merges a [`TextOverlay`] into `page_dict` copy-on-write, resolving inherited `/Resources` and `/Font`
/// dictionaries directly from the original `source_page_dict` on `reader` (before any page-tree `share()`
/// allocates new destination IDs — B5) and failing closed on unresolved references.
pub fn merge_overlay_into_page_dict(
    reader_and_orig: Option<(&IndexedReader, &Dictionary)>,
    page_dict: &mut Dictionary,
    overlay: TextOverlay,
) -> Result<(), TextEditError> {
    let (contents, added_fonts) = overlay.into_own_contents();
    page_dict.set("Contents", contents);
    if !added_fonts.is_empty() {
        let (mut resources, mut fonts) = if let Some((r, orig)) = reader_and_orig {
            page_resources_and_fonts_checked(r, orig)?
        } else {
            let res = page_dict.get(b"Resources").ok().and_then(|o| o.as_dict().ok()).cloned().unwrap_or_default();
            let f = res.get(b"Font").ok().and_then(|o| o.as_dict().ok()).cloned().unwrap_or_default();
            (res, f)
        };
        for (res_name, font_id) in added_fonts {
            fonts.set(res_name, Object::Reference(font_id));
        }
        resources.set("Font", Object::Dictionary(fonts));
        page_dict.set("Resources", Object::Dictionary(resources));
    }
    Ok(())
}

/// Strips ONLY the target block's text-drawing operators from `page`, returning freshly encoded PDF content
/// stream bytes for an artwork-only live preview (used by M4 during in-place typing).
pub(crate) fn strip_block_ops(page: &DecodedPage, block_id: &str) -> Result<Vec<Vec<u8>>, TextEditError> {
    let blocks = inspect_decoded_page(page)?;
    let block = blocks.iter().find(|b| b.id == block_id).ok_or(TextEditError::BlockNotFound)?;
    if !block.editable {
        return Err(TextEditError::NotEditable(
            block.refusal.unwrap_or(super::model::EditRefusal::ComplexContentStructure),
        ));
    }
    let mut stream_edits: HashMap<usize, Vec<OpSpan>> = HashMap::new();
    let mut state_targets: HashSet<(usize, usize)> = HashSet::new();
    for span in &block.op_spans {
        if span.start_op == span.bt_index && span.end_op == span.et_index {
            state_targets.insert((span.stream_index, span.start_op));
            state_targets.insert((span.stream_index, span.end_op + 1));
        } else {
            state_targets.insert((span.stream_index, span.end_op + 1));
        }
        stream_edits.entry(span.stream_index).or_default().push(span.clone());
    }
    let saved_states = compute_saved_states_at(&page.streams, &state_targets, &page.fonts);
    let mut updated_streams = page.streams.clone();
    for (stream_idx, mut spans) in stream_edits {
        let Some(ops) = updated_streams.get_mut(stream_idx) else {
            return Err(TextEditError::UnreadablePage);
        };
        spans.sort_by_key(|a| std::cmp::Reverse(a.start_op));
        for span in spans {
            splice_span(&page.streams[stream_idx], stream_idx, ops, &span, Vec::new(), &saved_states)?;
        }
    }
    updated_streams
        .into_iter()
        .map(|ops| Content { operations: ops }.encode().map_err(|e| TextEditError::RewriteFailed(e.to_string())))
        .collect()
}

/// Splices `replacement_ops` over `span` inside `ops`, cleanly preserving persistent graphics/text state across
/// both whole-`BT..ET` replacements and partial-`BT` splits (B3) using precomputed O(N) state snapshots (B4).
fn splice_span(
    orig_stream: &[Operation],
    stream_idx: usize,
    ops: &mut Vec<Operation>,
    span: &OpSpan,
    replacement_ops: Vec<Operation>,
    saved_states: &HashMap<(usize, usize), SavedTextState>,
) -> Result<(), TextEditError> {
    if span.end_op >= ops.len() || span.start_op > span.end_op {
        return Err(TextEditError::RewriteFailed("invalid operator span bounds".into()));
    }
    if span.start_op == span.bt_index && span.end_op == span.et_index {
        let pre_state = saved_states
            .get(&(stream_idx, span.start_op))
            .ok_or_else(|| TextEditError::RewriteFailed("missing pre-span state snapshot".into()))?;
        let post_state = saved_states
            .get(&(stream_idx, span.end_op + 1))
            .ok_or_else(|| TextEditError::RewriteFailed("missing post-span state snapshot".into()))?;
        let mut patched = replacement_ops;
        patched.extend(persistent_state_delta_ops(pre_state, post_state));
        ops.splice(span.start_op..=span.end_op, patched);
        return Ok(());
    }
    // Partial `BT..ET` splice: compute whether trailing ops inside this `BT..ET` start with a bare `Tj`/`TJ`
    // (needing `state.tm`) or a positioning op like `Td`/`TD`/`T*`/`'`/`"`/`Tm` (needing `state.tlm` so `Td`
    // does NOT drift right by the replaced text's width — B3!).
    let resume_state = saved_states
        .get(&(stream_idx, span.end_op + 1))
        .ok_or_else(|| TextEditError::RewriteFailed("missing resume state snapshot".into()))?;
    let trailing = &orig_stream[(span.end_op + 1)..span.et_index.min(orig_stream.len())];
    let use_tm = trailing_starts_with_bare_show(trailing);
    let mut patched: Vec<Operation> = Vec::with_capacity(replacement_ops.len() + 14);
    patched.push(Operation::new("ET", vec![]));
    if !replacement_ops.is_empty() {
        patched.extend(replacement_ops);
    }
    patched.push(color_op(resume_state.fill_color));
    patched.push(Operation::new("BT", vec![]));
    patched.extend(restore_text_state_ops(resume_state, use_tm));
    ops.splice(span.start_op..=span.end_op, patched);
    Ok(())
}

/// Whether `trailing` executes a bare `Tj`/`TJ` before any positioning operator (`Tm`/`Td`/`TD`/`T*`/`'`/`"`).
fn trailing_starts_with_bare_show(trailing: &[Operation]) -> bool {
    for op in trailing {
        match op.operator.as_str() {
            "Tj" | "TJ" => return true,
            "Tm" | "Td" | "TD" | "T*" | "'" | "\"" => return false,
            _ => {}
        }
    }
    false
}

/// Emits persistent graphics/text-state operators that changed across a replaced `BT..=ET` block so subsequent
/// `BT..ET` objects continue with the exact state they inherited before replacement (B3).
fn persistent_state_delta_ops(pre: &SavedTextState, post: &SavedTextState) -> Vec<Operation> {
    let mut ops = Vec::new();
    // Round 6 Blocking #5: if the pre-BT state held an unsupported color space (e.g. `/CS1 cs`), re-emit
    // the Device fill color set inside `BT` even if its numeric value matches the older cached Device color.
    if post.fill_color_is_device && (!pre.fill_color_is_device || post.fill_color != pre.fill_color) {
        ops.push(color_op(post.fill_color));
    }
    if (!post.font_name.is_empty() && post.font_size > 0.0) && (post.font_name != pre.font_name || (post.font_size - pre.font_size).abs() > 1e-4) {
        ops.push(Operation::new(
            "Tf",
            vec![Object::Name(post.font_name.clone()), Object::Real(f64::from(post.font_size))],
        ));
    }
    if (post.leading - pre.leading).abs() > 1e-4 {
        ops.push(Operation::new("TL", vec![Object::Real(f64::from(post.leading))]));
    }
    if (post.char_spacing - pre.char_spacing).abs() > 1e-4 {
        ops.push(Operation::new("Tc", vec![Object::Real(f64::from(post.char_spacing))]));
    }
    if (post.word_spacing - pre.word_spacing).abs() > 1e-4 {
        ops.push(Operation::new("Tw", vec![Object::Real(f64::from(post.word_spacing))]));
    }
    if (post.horiz_scale - pre.horiz_scale).abs() > 1e-2 {
        ops.push(Operation::new("Tz", vec![Object::Real(f64::from(post.horiz_scale))]));
    }
    if (post.rise - pre.rise).abs() > 1e-4 {
        ops.push(Operation::new("Ts", vec![Object::Real(f64::from(post.rise))]));
    }
    if post.render_mode != pre.render_mode {
        ops.push(Operation::new("Tr", vec![Object::Integer(post.render_mode)]));
    }
    ops
}

fn emit_layout_ops(block: &EditableBlock, style: &TextStyle, layout: &ReflowLayout, fallback: Option<(&[u8], &FallbackFontSubset)>) -> Vec<Operation> {
    if layout.lines.is_empty() {
        return Vec::new();
    }
    // B3: Map page-space coordinates & font size back to the active CTM's local coordinate system so
    // translated/scaled CTMs never double-transform the emitted replacement.
    let s = block.geometry.ctm[0].max(1e-4);
    let tx = block.geometry.ctm[4];
    let ty = block.geometry.ctm[5];
    let local_font_size = style.font_size / s;
    let local_char_spacing = style.char_spacing / s;
    let local_word_spacing = style.word_spacing / s;
    let mut ops = Vec::with_capacity(layout.lines.len() * 6 + 10);
    ops.push(Operation::new("q", vec![]));
    ops.push(color_op(style.color));
    ops.push(Operation::new("BT", vec![]));
    // Unconditionally reset all text state parameters (B3) and convert page-space `Tc`/`Tw` back into CTM-local
    // space (Blocking #4) so reflow and emission match at any uniform CTM/Tm scale.
    ops.push(Operation::new("Tr", vec![Object::Integer(0)]));
    ops.push(Operation::new("Tc", vec![Object::Real(f64::from(local_char_spacing))]));
    ops.push(Operation::new("Tw", vec![Object::Real(f64::from(local_word_spacing))]));
    ops.push(Operation::new("Tz", vec![Object::Real(f64::from(style.horiz_scale))]));
    ops.push(Operation::new("Ts", vec![Object::Integer(0)]));

    let mut active_fallback: Option<bool> = None;
    for line in &layout.lines {
        if line.runs.is_empty() {
            continue;
        }
        let local_x = (line.baseline_x - tx) / s;
        let local_y = (line.baseline_y - ty) / s;
        ops.push(Operation::new(
            "Tm",
            vec![
                Object::Integer(1),
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(1),
                Object::Real(f64::from(local_x)),
                Object::Real(f64::from(local_y)),
            ],
        ));
        for run in &line.runs {
            if active_fallback != Some(run.use_fallback) {
                let font_name = if run.use_fallback {
                    fallback.map(|(n, _)| n.to_vec()).unwrap_or_else(|| style.font_name.clone())
                } else {
                    style.font_name.clone()
                };
                ops.push(Operation::new("Tf", vec![Object::Name(font_name), Object::Real(f64::from(local_font_size))]));
                active_fallback = Some(run.use_fallback);
            }
            if run.use_fallback {
                if let Some((_, subset)) = fallback {
                    let bytes = subset.encode_bytes(&run.text);
                    ops.push(Operation::new("Tj", vec![Object::String(bytes, StringFormat::Hexadecimal)]));
                }
            } else {
                let fmt = if run.encoded_original.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
                    StringFormat::Literal
                } else {
                    StringFormat::Hexadecimal
                };
                ops.push(Operation::new("Tj", vec![Object::String(run.encoded_original.clone(), fmt)]));
            }
        }
    }

    ops.push(Operation::new("ET", vec![]));
    ops.push(Operation::new("Q", vec![]));
    ops
}

fn restore_text_state_ops(state: &SavedTextState, use_tm: bool) -> Vec<Operation> {
    let mut ops = Vec::with_capacity(9);
    if !state.font_name.is_empty() && state.font_size > 0.0 {
        ops.push(Operation::new(
            "Tf",
            vec![Object::Name(state.font_name.clone()), Object::Real(f64::from(state.font_size))],
        ));
    }
    ops.push(Operation::new("TL", vec![Object::Real(f64::from(state.leading))]));
    ops.push(Operation::new("Tc", vec![Object::Real(f64::from(state.char_spacing))]));
    ops.push(Operation::new("Tw", vec![Object::Real(f64::from(state.word_spacing))]));
    ops.push(Operation::new("Tz", vec![Object::Real(f64::from(state.horiz_scale))]));
    ops.push(Operation::new("Ts", vec![Object::Real(f64::from(state.rise))]));
    ops.push(Operation::new("Tr", vec![Object::Integer(state.render_mode)]));
    // Restore `tlm` when trailing ops begin with a positioning op (`Td`/`TD`/`T*`/`'`/`"`/`Tm`) so relative
    // moves do not drift right by the replaced text's advance; restore `tm` only when trailing ops begin with a
    // bare `Tj`/`TJ` (which `partial_bt_split_is_safe` allows only when no subsequent relative op uses `tlm`).
    let matrix = if use_tm { state.tm } else { state.tlm };
    ops.push(Operation::new("Tm", matrix.iter().map(|&v| Object::Real(f64::from(v))).collect()));
    ops
}

fn color_op(color: TextColor) -> Operation {
    match color {
        TextColor::Gray(g) => Operation::new("g", vec![Object::Real(f64::from(g))]),
        TextColor::Rgb([r, g, b]) => Operation::new("rg", vec![Object::Real(f64::from(r)), Object::Real(f64::from(g)), Object::Real(f64::from(b))]),
        TextColor::Cmyk([c, m, y, k]) => Operation::new(
            "k",
            vec![
                Object::Real(f64::from(c)),
                Object::Real(f64::from(m)),
                Object::Real(f64::from(y)),
                Object::Real(f64::from(k)),
            ],
        ),
    }
}

fn compress_stream(raw: Vec<u8>) -> Stream {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    if enc.write_all(&raw).is_ok()
        && let Ok(flated) = enc.finish()
        && flated.len() < raw.len()
    {
        let mut dict = Dictionary::new();
        dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        return Stream::new(dict, flated);
    }
    Stream::new(Dictionary::new(), raw)
}
