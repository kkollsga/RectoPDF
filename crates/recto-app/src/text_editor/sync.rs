//! **Reconcile integration, bounded preview override planning, and UI action dispatch for `text_editor` (M4).**
//! Split out of `text_editor.rs` to keep each file focused and well below the ratchet budget (guide §2.8).

use super::buffer::{line_for_offset, map_layout_line_spans};
use super::format::style_to_command_args;
use super::preview::{MAX_PREVIEW_PAGES, PreviewJob, PreviewKey, hash_replacements, stamp_key};
use super::{
    ActiveDraft, AfterCommit, CommittedOverlay, DraftStatus, EditorState, FLAG_SHIFT, InspectTarget, MAX_DEMAND_PER_PANE, OverlayDraft, OverlayGlyphRun,
    OverlayLine, PendingCommit, TextActionOutcome, TextEditor,
};
use recto_agent::commands::text_edit::{ExpectedPageTarget, TextEditDelete, TextEditReplace};
use recto_agent::{Command, TabRef};
use recto_core::nav::Frame;
use recto_core::text_edit::{EditableBlock, LivePageContext, PdfRect, ReflowLayout, TextEditError, TextReplacement, TextStyleOverride};
use recto_reader::Engine;
use recto_reader::tiles::PageOverride;
use recto_session::{EditTool, TabId};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Computes bounded per-pane [`PageOverride`] maps for UNPROTECTED tabs (at most [`MAX_PREVIEW_PAGES`] total
/// across all panes, prioritized by proximity to each pane's visible page — eliminating eviction loops for
/// more than 8 edited pages — Blocking #3) and requests missing single-page committed previews & artwork-only live
/// backdrops asynchronously. Protected/encrypted tabs are STRICTLY skipped (zero disk writes).
pub fn collect_page_overrides(
    editor: &Arc<TextEditor>,
    session: &recto_control::host::SessionHost,
    panes: &[crate::PaneSnapshot],
    notify: impl Fn() + Send + Sync + Clone + 'static,
) -> Vec<BTreeMap<u32, PageOverride>> {
    let active_artwork = editor.active_unprotected_draft_artwork();
    let mut wanted: HashMap<PreviewKey, u8> = HashMap::new();
    let mut jobs: Vec<PreviewJob> = Vec::new();
    let mut overrides_by_pane: Vec<BTreeMap<u32, PageOverride>> = vec![BTreeMap::new(); panes.len()];
    let mut artwork_ready_now: Option<(TabId, u32, String)> = None;

    session.with_session(|s| {
        for (pane_idx, snap) in panes.iter().enumerate() {
            let edits_opt = s.lists().get(snap.id);
            let has_staged = edits_opt.is_some_and(recto_session::edit::text::has_any_on_active_slots);
            let has_active_artwork = active_artwork.as_ref().is_some_and(|(t, _, _, _)| *t == snap.id);
            // Fast path: zero tab lookups when this pane has neither staged text edits nor an active draft (Rule 1).
            if !has_staged && !has_active_artwork {
                continue;
            }
            // Strict privacy boundary: NEVER write decrypted/protected document text to disk!
            if s.tabs().withheld_from_agents(snap.id) || s.tabs().needs_password(snap.id) {
                continue;
            }
            let own_path = s.tabs().path_of(snap.id);
            let own_stamp = s.tabs().own_stamp(snap.id);
            let own_pages = s.pages().count(snap.id);

            // Build candidate positions (at most `MAX_DEMAND_PER_PANE`, centered on `snap.page`).
            let mut candidates: Vec<(u32, Vec<TextReplacement>, bool)> = Vec::new();

            // 1. Active draft's artwork-only page takes top priority (strips active block's text operators).
            if let Some((draft_tab, draft_pos, ref draft_block_id, draft_hash)) = active_artwork
                && draft_tab == snap.id
            {
                let mut repls = edits_opt
                    .map(|edits| {
                        recto_session::edit::text::for_save(edits)
                            .into_iter()
                            .find(|(p, _)| *p == draft_pos)
                            .map_or_else(Vec::new, |(_, r)| r)
                    })
                    .unwrap_or_default();
                repls.retain(|r| r.block_id != *draft_block_id);
                repls.push(TextReplacement {
                    block_id: draft_block_id.clone(),
                    original_hash: draft_hash,
                    new_text: String::new(),
                    style: TextStyleOverride::default(),
                });
                candidates.push((draft_pos, repls, true));
            }

            // 2. Visible working set of committed staged pages (prioritized by distance from `snap.page`).
            if let Some(edits) = edits_opt {
                let mut staged_pages: Vec<(u32, Vec<TextReplacement>)> = recto_session::edit::text::for_save(edits)
                    .into_iter()
                    .filter(|(pos, _)| !candidates.iter().any(|(cp, _, _)| cp == pos))
                    .collect();
                staged_pages.sort_by_key(|(pos, _)| pos.abs_diff(snap.page));
                for (pos, repls) in staged_pages.into_iter().take(MAX_DEMAND_PER_PANE) {
                    if candidates.len() >= MAX_DEMAND_PER_PANE {
                        break;
                    }
                    candidates.push((pos, repls, false));
                }
            }

            for (cand_idx, (pos, repls, is_artwork)) in candidates.into_iter().enumerate() {
                if wanted.len() >= MAX_PREVIEW_PAGES {
                    break;
                }
                let source_info = match edits_opt {
                    None => own_path.clone().zip(own_stamp).map(|(p, st)| (p, st, pos, own_pages)),
                    Some(edits) => edits.slots().get(pos as usize).copied().and_then(|slot| {
                        if slot.source == 0 {
                            own_path.clone().zip(own_stamp).map(|(p, st)| (p, st, slot.page, edits.file_pages()))
                        } else {
                            let added = edits.added_sources().get(usize::from(slot.source) - 1)?;
                            if added.blank.is_some() {
                                return None;
                            }
                            let st = added.stamp?;
                            Some((added.path.to_path_buf(), st, slot.page, added.page_count))
                        }
                    }),
                };
                let Some((src_path, src_stamp, src_page, file_pages)) = source_info else {
                    continue;
                };
                let key = PreviewKey {
                    tab: snap.id,
                    position: pos,
                    source_path: src_path,
                    source_stamp_key: stamp_key(src_stamp),
                    source_page: src_page,
                    edits_hash: hash_replacements(&repls),
                };
                let priority = if is_artwork { 0 } else { (cand_idx as u8).saturating_add(1) };
                wanted.entry(key.clone()).and_modify(|p| *p = (*p).min(priority)).or_insert(priority);
                if let Some((preview_path, preview_stamp)) = editor.previews().get(&key) {
                    overrides_by_pane[pane_idx].insert(
                        pos,
                        PageOverride {
                            path: preview_path,
                            source_page: 0,
                            expected: Some(preview_stamp),
                        },
                    );
                    if is_artwork && let Some((dt, dp, ref did, _)) = active_artwork {
                        artwork_ready_now = Some((dt, dp, did.clone()));
                    }
                } else {
                    jobs.push(PreviewJob {
                        key,
                        source_stamp: src_stamp,
                        file_pages,
                        replacements: repls,
                        priority,
                    });
                }
            }
        }
    });

    let _ = editor.set_artwork_ready(artwork_ready_now);
    editor.previews().retain(&wanted);
    for job in jobs {
        editor.previews().ensure(job, notify.clone());
    }
    overrides_by_pane
}

/// Syncs [`TextEditor`] from `reconcile` and runs at most ONE bounded off-thread inspection worker.
pub fn sync_from_reconcile(
    editor: &Arc<TextEditor>,
    session: &recto_control::host::SessionHost,
    keys: &Arc<recto_reader::engine::Keyring>,
    core_queue: &Arc<crate::queue::CoreQueue>,
    facts: &crate::model::Facts,
    paper_rgb: u32,
    snapshot_on: bool,
) -> bool {
    let draft_identity = editor.draft_identity();
    let (edit_mode, edit_tool, target, draft_sync) = session.with_session(|s| {
        let edit_mode = s.viewing().edit_mode();
        let edit_tool = s.viewing().edit_tool();
        let draft_sync = draft_identity.map(|(draft_gen, dt, pin)| (draft_gen, pin.locate(s, dt)));
        let active_text = edit_mode && edit_tool == EditTool::Text;
        let active = facts.active;
        let target = active.and_then(|id| {
            // Fast path: zero tab lookups when Edit Text is off and this tab has no staged text edits (Rule 1).
            let edits_opt = s.lists().get(id);
            if !active_text && !edits_opt.is_some_and(recto_session::edit::text::has_any_on_active_slots) {
                return None;
            }
            let rec = s.tabs().tab(id)?;
            if rec.renderer_only || rec.is_doclang() {
                return None;
            }
            let pos = rec.page;
            let page_count = s.pages().count(id);
            if pos >= page_count {
                return None;
            }
            let own_path = s.tabs().path_of(id)?;
            let own_stamp = s.tabs().own_stamp(id);
            let protected_tab = s.tabs().withheld_from_agents(id) || s.tabs().needs_password(id);
            let page_pin = ExpectedPageTarget::capture(s, id, pos)?;
            let (source_path, source_stamp, source_page, staged, use_own_pw) = match edits_opt {
                None => (Some(own_path), own_stamp, pos, Vec::new(), true),
                Some(edits) => {
                    let slot = edits.slots().get(pos as usize).copied()?;
                    let mut staged = recto_session::edit::text::staged_for_position_styled(edits, pos);
                    staged.sort_by(|a, b| a.0.cmp(&b.0));
                    if slot.source == 0 {
                        (Some(own_path), own_stamp, slot.page, staged, true)
                    } else {
                        let added = edits.added_sources().get(usize::from(slot.source) - 1)?;
                        if added.blank.is_some() {
                            (None, None, 0, staged, false)
                        } else {
                            (Some(added.path.to_path_buf()), added.stamp, slot.page, staged, false)
                        }
                    }
                }
            };
            Some(InspectTarget {
                tab: id,
                position: pos,
                page_pin,
                source_path,
                source_stamp,
                source_page,
                use_own_pw,
                protected_tab,
                staged,
            })
        });
        (edit_mode, edit_tool, target, draft_sync)
    });

    let (spawn_worker, notify_host) = editor.sync(edit_mode, edit_tool, snapshot_on, paper_rgb, target, draft_sync);
    if spawn_worker {
        let worker_editor = Arc::clone(editor);
        let keys = Arc::clone(keys);
        let queue = Arc::clone(core_queue);
        let cancel_gen = editor.latest_inspect_gen();
        let spawned = std::thread::Builder::new()
            .name("recto-text-inspect".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                while let Some((generation, target)) = worker_editor.take_pending_inspect() {
                    if cancel_gen.load(Ordering::Acquire) != generation {
                        continue;
                    }
                    let res = inspect_target_off_thread(&target, &keys);
                    if worker_editor.finish_inspect(generation, res) {
                        queue.push(crate::queue::CoreCall::Reconcile);
                    }
                }
            });
        if spawned.is_err() {
            editor.fail_inspect_spawn();
            core_queue.push(crate::queue::CoreCall::Reconcile);
        }
    }
    notify_host
}

fn inspect_target_off_thread(target: &InspectTarget, keys: &recto_reader::engine::Keyring) -> Result<LivePageContext, TextEditError> {
    let Some(path) = target.source_path.as_deref() else {
        return Err(TextEditError::UnreadablePage);
    };
    let expected = target.source_stamp.ok_or(TextEditError::UnreadablePage)?;
    let file = recto_platform::document_file::open(path).map_err(|_| TextEditError::UnreadablePage)?;
    let opened = recto_platform::open_file_stamp(&file).map_err(|_| TextEditError::UnreadablePage)?;
    if opened != expected {
        return Err(TextEditError::UnreadablePage);
    }
    let password = if target.use_own_pw { keys.get((opened.device, opened.inode)) } else { None };
    LivePageContext::open_file(file, password.as_deref().map(recto_core::Password::bytes), target.source_page as usize)
}

/// Converts a document-space point `(x, y)` on `engine` to shown page-layer `(page, sx, sy)` for hover/click.
pub fn document_to_page_point(engine: &Engine, x: f64, y: f64) -> Option<(u32, f32, f32)> {
    let (pt, _) = engine.points().on_page(x, y)?;
    Some((pt.page, pt.x, pt.y))
}

#[derive(Deserialize)]
struct ImePayload {
    t: String,
    rl: i64,
    rn: i64,
    #[serde(default)]
    sl: u32,
    #[serde(default)]
    sn: u32,
}

fn decode_ime_payload(text: &str) -> Option<ImePayload> {
    let json = text.strip_prefix('\x1E')?;
    serde_json::from_str(json).ok()
}

/// Dispatches `UiAction::TextEdit` cleanly inside the `text_editor` compartment so `controls.rs::Inner::act` stays compact.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_ui_action(
    editor: &TextEditor,
    reading: &Engine,
    save_ui: &crate::saving::SaveUi,
    op: &str,
    text: &str,
    x: f64,
    y: f64,
    flags: u32,
) -> TextActionOutcome {
    let saving = || save_ui.running.load(Ordering::SeqCst) > 0 || save_ui.queued.load(Ordering::SeqCst) > 0;
    // Compare ONLY the stable monotonic `draft_gen` (NOT the mutable `page_pin`) so a concurrent pin upgrade
    // during reconcile can never cause the post-check to cancel an existing dirty draft (Astra M4 R9 #2).
    let prev_gen = editor.draft_identity().map(|(g, _, _)| g);
    if saving() && prev_gen.is_none() && matches!(op, "click" | "click_block") {
        return TextActionOutcome::Notice("Wait until Save finishes before editing text.".into());
    }
    let out = match op {
        "hover" => {
            if let Some((page, sx, sy)) = document_to_page_point(reading, x, y)
                && editor.hover_page_point(page, sx, sy).1
            {
                return TextActionOutcome::Changed;
            }
            TextActionOutcome::None
        }
        "click" => {
            if let Some((page, sx, sy)) = document_to_page_point(reading, x, y) {
                let clicks = (flags & 0xFF).max(1);
                let shift = (flags & (FLAG_SHIFT << 8)) != 0;
                editor.click_page_point(page, sx, sy, clicks, shift)
            } else {
                editor.commit()
            }
        }
        "click_block" => editor.click_block_id(text),
        "ime_insert" => {
            if let Some(p) = decode_ime_payload(text) {
                let rep = (p.rl >= 0 && p.rn >= 0).then_some((p.rl as u32, p.rn as u32));
                editor.insert_text(&p.t, rep)
            } else {
                TextActionOutcome::None
            }
        }
        "insert" => {
            // Literal plain-text insert / clipboard paste: NEVER interpret `\x1E` structured IME payloads (Astra M4 R4 #5).
            let range = (x >= 0.0 && y >= 0.0).then_some((x as u32, y as u32));
            editor.insert_text(text, range)
        }
        "marked" => {
            if let Some(p) = decode_ime_payload(text) {
                let rep = (p.rl >= 0 && p.rn >= 0).then_some((p.rl as u32, p.rn as u32));
                editor.set_marked_text(&p.t, p.sl, p.sn, rep)
            } else {
                editor.set_marked_text(text, x.max(0.0) as u32, y.max(0.0) as u32, None)
            }
        }
        "unmark" => editor.unmark_text(),
        "key" => editor.key(text, flags),
        "commit" => editor.commit(),
        "cancel" => editor.cancel(),
        "set_font" | "add_font" | "set_size" | "set_color" => editor.apply_format(op, text, flags),
        _ => TextActionOutcome::None,
    };
    // Dekker post-check: if a save incremented `queued` concurrently while `click`/`click_block` opened a brand-new
    // draft generation (including replacing a clean draft on another tab — Astra M4 R7, R8 #2, R9 #2), cancel ONLY that new generation!
    if matches!(op, "click" | "click_block")
        && let Some(new_gen) = editor.draft_identity().map(|(g, _, _)| g)
        && Some(new_gen) != prev_gen
        && saving()
        && super::cancel_draft_if_gen(editor, new_gen)
    {
        return TextActionOutcome::Notice("Wait until Save finishes before editing text.".into());
    }
    out
}

/// Checks whether a person menu/panel/palette transition leaving Edit Text / Edit Mode needs to commit or block
/// on an active draft first (deferring the transition until the commit succeeds — Blocking #2).
pub fn commit_before_menu(editor: &TextEditor, menu_id: &str) -> TextActionOutcome {
    editor.commit_for_transition(menu_id)
}

/// Rust-decided placement for the inline overflow banner pill (placed below `box_rect`, flipping above near page foot).
pub(super) fn compute_overflow_banner_rect(frame: recto_core::nav::Frame, box_rect: [f32; 4], banner: &str) -> [f32; 4] {
    let (page_w, page_h) = shown_page_size(frame);
    let est_w = (banner.chars().count() as f32 * 5.8 + 18.0).clamp(120.0, (page_w - 16.0).max(120.0));
    let h = 20.0f32;
    let x = box_rect[0].clamp(4.0, (page_w - est_w - 4.0).max(4.0));
    let below_y = box_rect[1] + box_rect[3] + 6.0;
    let y = if below_y + h + 4.0 <= page_h {
        below_y
    } else {
        (box_rect[1] - h - 6.0).max(4.0)
    };
    [x, y, est_w, h]
}

fn shown_page_size(frame: recto_core::nav::Frame) -> (f32, f32) {
    let (w, h) = ((frame.right - frame.left).max(1.0), (frame.top - frame.bottom).max(1.0));
    if (frame.turns & 1) == 1 { (h, w) } else { (w, h) }
}

/// Unit `(advance_dir, up_dir)` vectors in shown top-down page coordinates for all 4 native rotations.
pub(super) fn shown_text_basis(turns: u8) -> ([f32; 2], [f32; 2]) {
    match turns & 3 {
        0 => ([1.0, 0.0], [0.0, -1.0]),
        1 => ([0.0, 1.0], [1.0, 0.0]),
        2 => ([-1.0, 0.0], [0.0, 1.0]),
        _ => ([0.0, -1.0], [-1.0, 0.0]),
    }
}

/// Converts a PDF user-space rectangle `[x0, y0, x1, y1]` to shown page-layer `[x, y, width, height]` (top-left origin).
#[must_use]
pub fn pdf_rect_to_shown(frame: recto_core::nav::Frame, rect: recto_core::text_edit::PdfRect) -> Option<[f32; 4]> {
    let s = frame.to_shown([rect.x0, rect.y0, rect.x1, rect.y1])?;
    Some([s[0], s[1], (s[2] - s[0]).max(0.0), (s[3] - s[1]).max(0.0)])
}

/// Converts a PDF user-space point `(px, py)` to shown page-layer `(sx, sy)` (top-left origin).
#[must_use]
pub fn pdf_to_shown_point(frame: recto_core::nav::Frame, px: f32, py: f32) -> (f32, f32) {
    let (width, height) = (frame.right - frame.left, frame.top - frame.bottom);
    let x = px - frame.left;
    let y = py - frame.bottom;
    match frame.turns & 3 {
        0 => (x, height - y),
        1 => (y, x),
        2 => (width - x, y),
        _ => (height - y, width - x),
    }
}

/// Exact inverse of [`pdf_to_shown_point`]: converts shown page-layer `(sx, sy)` to PDF user-space `(px, py)`.
#[must_use]
pub fn shown_to_pdf(frame: recto_core::nav::Frame, sx: f32, sy: f32) -> (f32, f32) {
    let (width, height) = (frame.right - frame.left, frame.top - frame.bottom);
    match frame.turns & 3 {
        0 => (frame.left + sx, frame.bottom + (height - sy)),
        1 => (frame.left + sy, frame.bottom + sx),
        2 => (frame.left + (width - sx), frame.bottom + sy),
        _ => (frame.left + (width - sy), frame.bottom + (height - sx)),
    }
}

pub(super) fn text_color_rgb(color: recto_core::text_edit::TextColor) -> u32 {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    match color {
        recto_core::text_edit::TextColor::Gray(g) => {
            let v = byte(g);
            (v << 16) | (v << 8) | v
        }
        recto_core::text_edit::TextColor::Rgb([r, g, b]) => (byte(r) << 16) | (byte(g) << 8) | byte(b),
        recto_core::text_edit::TextColor::Cmyk([c, m, y, k]) => {
            let r = (1.0 - c) * (1.0 - k);
            let g = (1.0 - m) * (1.0 - k);
            let b = (1.0 - y) * (1.0 - k);
            (byte(r) << 16) | (byte(g) << 8) | byte(b)
        }
    }
}

/// Adjusts text RGB for Dark Paper so dark ink stays legible (matching PDFium's dark-paper inversion for
/// grayscale ink while keeping chromatic user-chosen colours vivid and legible on dark paper).
pub(super) fn paper_adjusted_text_rgb(ink_rgb: u32, paper_rgb: u32) -> u32 {
    let pr = ((paper_rgb >> 16) & 0xFF) as f32;
    let pg = ((paper_rgb >> 8) & 0xFF) as f32;
    let pb = (paper_rgb & 0xFF) as f32;
    let paper_luma = 0.299 * pr + 0.587 * pg + 0.114 * pb;
    if paper_luma >= 128.0 {
        return ink_rgb;
    }
    let r = (ink_rgb >> 16) & 0xFF;
    let g = (ink_rgb >> 8) & 0xFF;
    let b = ink_rgb & 0xFF;
    let chroma = r.max(g).max(b) - r.min(g).min(b);
    if chroma <= 28 {
        // Grayscale / black ink: invert to clean light ink on dark paper.
        let scale = |c: u32| ((c * 228) / 255).min(240);
        return (scale(255 - r) << 16) | (scale(255 - g) << 8) | scale(255 - b);
    }
    // Chromatic ink (e.g. Red, Blue, Green, Amber): preserve hue, lifting very dark shades for contrast.
    let luma = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if luma < 105.0 {
        let lift = |c: u32| (c + ((255 - c) * 35) / 100).min(255);
        return (lift(r) << 16) | (lift(g) << 8) | lift(b);
    }
    ink_rgb
}

pub(super) fn rebuild_committed_overlays(st: &mut EditorState) {
    st.committed_overlays.clear();
    if !st.protected_tab || st.staged.is_empty() {
        return;
    }
    let Some(ctx) = st.cache.loaded.as_ref() else { return };
    let frame = ctx.frame();
    for (block_id, text, style) in &st.staged {
        let Some(block) = ctx.block(block_id) else { continue };
        let Some(mask_rect) = pdf_rect_to_shown(frame, block.bbox) else { continue };
        let Ok(layout) = ctx.reflow_live_with_style(block_id, &st.staged, style, text) else {
            continue;
        };
        let rect = pdf_rect_to_shown(frame, block.bbox.union(layout.used_bbox)).unwrap_or(mask_rect);
        let eff = style.effective_style(&block.style);
        let (asc, desc) = ctx.font_vertical_extents_with_style(block, style);
        let lines = build_overlay_lines(ctx, block, style, frame, &layout, asc, desc);
        st.committed_overlays.push(CommittedOverlay {
            page: st.page,
            block_id: block_id.clone(),
            rect,
            mask_rect,
            paper_rgb: st.paper_rgb,
            native_turns: frame.turns & 3,
            font_size: eff.font_size,
            horiz_scale: eff.horiz_scale,
            color_rgb: paper_adjusted_text_rgb(text_color_rgb(eff.color), st.paper_rgb),
            lines,
        });
    }
}

pub(super) fn build_draft_overlay(
    ctx: &LivePageContext,
    block: &EditableBlock,
    draft: &ActiveDraft,
    paper_rgb: u32,
    copy_restricted: bool,
    mask_needed: bool,
) -> Option<OverlayDraft> {
    let frame = ctx.frame();
    let style = &draft.style_override;
    let eff = style.effective_style(&block.style);
    let box_pdf = block.bbox.union(draft.layout.used_bbox);
    let rect = pdf_rect_to_shown(frame, box_pdf)?;
    let mask_rect = pdf_rect_to_shown(frame, block.bbox)?;
    let (asc, desc) = ctx.font_vertical_extents_with_style(block, style);
    let lines = build_overlay_lines(ctx, block, style, frame, &draft.layout, asc, desc);
    let spans = map_layout_line_spans(&draft.buffer.text, &draft.layout);

    // Selection highlight rectangles.
    let (sel_a, sel_b) = draft.buffer.selection_bytes();
    let mut selection_rects = Vec::new();
    if sel_a < sel_b {
        for (idx, &(la, lb)) in spans.iter().enumerate() {
            let Some(line) = draft.layout.lines.get(idx) else { continue };
            let a = sel_a.max(la).min(lb);
            let b = sel_b.max(la).min(lb);
            if a < b {
                let x0 = line.baseline_x + ctx.measure_prefix_with_style(block, style, &draft.buffer.text[la..a]);
                let x1 = line.baseline_x + ctx.measure_prefix_with_style(block, style, &draft.buffer.text[la..b]);
                if let Some(r) = pdf_rect_to_shown(frame, PdfRect::new(x0, line.baseline_y - desc, x1.max(x0 + 1.0), line.baseline_y + asc)) {
                    selection_rects.push(r);
                }
            }
        }
    }

    // IME marked underline rectangles.
    let mut marked_rects = Vec::new();
    if let Some(m) = draft.buffer.marked {
        let ma = m.start;
        let mb = m.start.saturating_add(m.len).min(draft.buffer.text.len());
        for (idx, &(la, lb)) in spans.iter().enumerate() {
            let Some(line) = draft.layout.lines.get(idx) else { continue };
            let a = ma.max(la).min(lb);
            let b = mb.max(la).min(lb);
            if a < b {
                let x0 = line.baseline_x + ctx.measure_prefix_with_style(block, style, &draft.buffer.text[la..a]);
                let x1 = line.baseline_x + ctx.measure_prefix_with_style(block, style, &draft.buffer.text[la..b]);
                if let Some(r) = pdf_rect_to_shown(frame, PdfRect::new(x0, line.baseline_y - 1.5, x1.max(x0 + 1.0), line.baseline_y - 0.5)) {
                    marked_rects.push(r);
                }
            }
        }
    }

    // Caret bar rectangle.
    let caret_rect = if spans.is_empty() || draft.layout.lines.is_empty() {
        let cx = block.geometry.left_x;
        let cy = block.geometry.first_baseline_y;
        pdf_rect_to_shown(frame, PdfRect::new(cx, cy - desc, cx + 1.5, cy + asc))
    } else {
        let idx = line_for_offset(&spans, draft.buffer.caret);
        let (la, lb) = spans[idx];
        let line = &draft.layout.lines[idx];
        let clamped = draft.buffer.caret.clamp(la, lb);
        let cx = line.baseline_x + ctx.measure_prefix_with_style(block, style, &draft.buffer.text[la..clamped]);
        pdf_rect_to_shown(frame, PdfRect::new(cx, line.baseline_y - desc, cx + 1.5, line.baseline_y + asc))
    };

    let banner = overflow_or_error_banner(draft);
    let overflow = draft.layout.overflow || draft.reflow_error.is_some();
    let overflow_banner_rect = banner.as_deref().map(|msg| compute_overflow_banner_rect(frame, rect, msg));
    let (su_loc, su_len) = draft.buffer.selection_utf16();
    let marked_utf16 = draft.buffer.marked_utf16().map(|(l, n)| [l, n]);

    Some(OverlayDraft {
        block_id: draft.block_id.clone(),
        rect,
        mask_rect,
        paper_rgb,
        native_turns: frame.turns & 3,
        font_size: eff.font_size,
        horiz_scale: eff.horiz_scale,
        color_rgb: paper_adjusted_text_rgb(text_color_rgb(eff.color), paper_rgb),
        lines,
        selection_rects,
        marked_rects,
        caret_rect,
        status: DraftStatus {
            text: draft.buffer.text.clone(),
            sel_utf16: [su_loc, su_len],
            marked_utf16,
            dirty: draft.is_dirty(),
            overflow,
            overflow_banner: banner,
            overflow_banner_rect,
            mask_needed,
            can_commit: !overflow && draft.buffer.marked.is_none() && draft.committing.is_none(),
            copy_restricted,
        },
    })
}

fn build_overlay_lines(
    ctx: &LivePageContext,
    block: &EditableBlock,
    style: &TextStyleOverride,
    frame: Frame,
    layout: &ReflowLayout,
    asc: f32,
    desc: f32,
) -> Vec<OverlayLine> {
    let (advance_dir, up_dir) = shown_text_basis(frame.turns);
    let mut out = Vec::with_capacity(layout.lines.len());
    for line in &layout.lines {
        let pdf_r = PdfRect::new(
            line.baseline_x,
            line.baseline_y - desc,
            line.baseline_x + line.width.max(1.0),
            line.baseline_y + asc,
        );
        let Some(shown) = pdf_rect_to_shown(frame, pdf_r) else { continue };
        let (base_sx, base_sy) = pdf_to_shown_point(frame, line.baseline_x, line.baseline_y);
        let fallback = line.runs.iter().any(|r| r.use_fallback);
        let runs = ctx
            .shape_line_runs_with_style(block, style, line)
            .into_iter()
            .map(|r| OverlayGlyphRun {
                font_key: r.font_key,
                text: r.text,
                x_offsets: r.x_offsets,
                fallback: r.fallback,
            })
            .collect();
        out.push(OverlayLine {
            text: line.text.clone(),
            x: shown[0],
            y: shown[1],
            baseline_y: base_sy,
            baseline_origin: [base_sx, base_sy],
            advance_dir,
            up_dir,
            width: shown[2],
            height: shown[3],
            fallback,
            runs,
        });
    }
    out
}

pub(super) fn reset_inactive_state(st: &mut EditorState, latest_inspect_gen: &std::sync::atomic::AtomicU64, drop_draft_allowed: bool) -> bool {
    let drop_draft = st.draft.is_some() && drop_draft_allowed;
    if !(st.cache.is_busy_or_loaded() || drop_draft || st.hovered_block.is_some() || st.clipboard_text.is_some() || !st.committed_overlays.is_empty()) {
        return false;
    }
    st.cache.clear();
    st.hovered_block = None;
    if drop_draft {
        st.draft = None;
    }
    st.clipboard_text = None;
    st.staged.clear();
    st.committed_overlays.clear();
    st.tab = None;
    st.page = 0;
    latest_inspect_gen.fetch_add(1, Ordering::Release);
    true
}

pub(super) fn finalize_sync_version(st: &mut EditorState, changed: bool) -> bool {
    if changed {
        st.version = st.version.wrapping_add(1);
    }
    let notify_host = st.version != st.cache.published_version;
    st.cache.published_version = st.version;
    notify_host
}

pub(super) fn rect_contains_padded(r: PdfRect, x: f32, y: f32, pad: f32) -> bool {
    x >= r.x0 - pad && x <= r.x1 + pad && y >= r.y0 - pad && y <= r.y1 + pad
}

pub(super) fn hit_test_block(ctx: &LivePageContext, pdf_x: f32, pdf_y: f32) -> Option<&EditableBlock> {
    let mut best: Option<&EditableBlock> = None;
    let mut best_area = f32::INFINITY;
    for b in ctx.blocks() {
        if rect_contains_padded(b.bbox, pdf_x, pdf_y, 3.0) {
            let area = b.bbox.width() * b.bbox.height();
            let better = match best {
                None => true,
                Some(prev) => (b.editable && !prev.editable) || (b.editable == prev.editable && area < best_area),
            };
            if better {
                best = Some(b);
                best_area = area;
            }
        }
    }
    best
}

pub(super) fn recompute_draft_layout(draft: &mut ActiveDraft, ctx: &LivePageContext, staged: &[(String, String, TextStyleOverride)]) {
    let res = match draft.prepared.as_ref() {
        Some(p) => ctx.reflow_prepared_with_style(p, &draft.style_override, &draft.buffer.text),
        None => ctx.reflow_live_with_style(&draft.block_id, staged, &draft.style_override, &draft.buffer.text),
    };
    match res {
        Ok(layout) => {
            draft.layout = layout;
            draft.reflow_error = None;
        }
        Err(err) => {
            draft.reflow_error = Some(err.to_string());
        }
    }
}

pub(super) fn commit_or_close_draft(st: &mut EditorState, after: Option<AfterCommit>) -> TextActionOutcome {
    let Some(draft) = st.draft.as_mut() else {
        return TextActionOutcome::None;
    };
    if draft.committing.is_some() {
        return TextActionOutcome::Notice("Saving your text edit — try again in a moment.".into());
    }
    if draft.buffer.has_marked_text() {
        st.version = st.version.wrapping_add(1);
        return TextActionOutcome::Notice("Finish or cancel the active text composition before committing.".into());
    }
    if !draft.is_dirty() {
        st.draft = None;
        st.cache.artwork_ready = None;
        st.cache.needs_reconcile = true;
        st.version = st.version.wrapping_add(1);
        return TextActionOutcome::Changed;
    }
    if let Some(banner) = overflow_or_error_banner(draft) {
        st.version = st.version.wrapping_add(1);
        return TextActionOutcome::Notice(banner);
    }
    let tab = TabRef::Id(draft.target.tab);
    let page = draft.target.position.saturating_add(1);
    let expected_instance = Some(draft.target.page_pin);
    let block = draft.block_id.clone();
    let new_text = draft.buffer.text.clone();
    let is_delete = new_text.trim().is_empty();
    let expected_style = if is_delete {
        TextStyleOverride::default()
    } else {
        draft.style_override.clone()
    };
    let (font, size, color) = style_to_command_args(&expected_style);
    let cmd = if is_delete {
        Command::from(TextEditDelete {
            tab,
            page,
            block: block.clone(),
            expected_instance,
        })
    } else {
        Command::from(TextEditReplace {
            tab,
            page,
            block: block.clone(),
            text: new_text.clone(),
            chars: None,
            font,
            size,
            color,
            expected_instance,
        })
    };
    draft.committing = Some(PendingCommit {
        tab: draft.target.tab,
        position: draft.target.position,
        block_id: block,
        expected_text: new_text,
        expected_style,
        is_delete,
        after,
    });
    st.version = st.version.wrapping_add(1);
    TextActionOutcome::Command(cmd)
}

pub(super) fn overflow_or_error_banner(draft: &ActiveDraft) -> Option<String> {
    if let Some(err) = draft.reflow_error.as_ref() {
        return Some(err.clone());
    }
    if draft.layout.overflow {
        let lines = draft.layout.overflow_lines;
        let msg = if lines == 1 {
            "Text overflows this block by 1 line — shorten to commit.".to_string()
        } else if lines > 1 {
            format!("Text overflows this block by {lines} lines — shorten to commit.")
        } else {
            "Text overflows this block — shorten to commit.".to_string()
        };
        return Some(msg);
    }
    None
}
