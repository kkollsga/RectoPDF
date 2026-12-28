//! **Reconcile integration, bounded preview override planning, and UI action dispatch for `text_editor` (M4).**
//! Split out of `text_editor.rs` to keep each file focused and well below the ratchet budget (guide §2.8).

use super::buffer::{line_for_offset, map_layout_line_spans};
use super::format::style_to_command_args;
use super::preview::{MAX_PREVIEW_PAGES, PreviewJob, PreviewKey, hash_page_edits, stamp_key};
use super::{
    ActiveDraft, AfterCommit, CommittedOverlay, DraftStatus, DraftTarget, EditorState, FLAG_SHIFT, InspectTarget, MAX_DEMAND_PER_PANE, OverlayDraft,
    OverlayGlyphRun, OverlayLine, PendingCommit, TextActionOutcome, TextEditor,
};
use recto_agent::commands::text_edit::{ExpectedPageTarget, TextEditDelete, TextEditReplace};
use recto_agent::commands::text_edit_add::TextEditAdd;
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

type PaneCandidate = (u32, Vec<TextReplacement>, Option<recto_core::page_box::PageBoxEdit>, bool);

fn collect_pane_candidates(
    snap: &crate::PaneSnapshot,
    edits_opt: Option<&recto_session::edit::PageEdits>,
    active_artwork: Option<&(TabId, u32, String, [u8; 8])>,
    box_map: &HashMap<u32, recto_core::page_box::PageBoxEdit>,
) -> Vec<PaneCandidate> {
    let mut candidates = Vec::new();
    if let Some((draft_tab, draft_pos, draft_block_id, draft_hash)) = active_artwork
        && *draft_tab == snap.id
    {
        let mut repls = edits_opt
            .map(|edits| {
                recto_session::edit::text::for_save(edits)
                    .into_iter()
                    .find(|(p, _)| *p == *draft_pos)
                    .map_or_else(Vec::new, |(_, r)| r)
            })
            .unwrap_or_default();
        repls.retain(|r| r.block_id != *draft_block_id);
        if !recto_core::text_edit::is_added_block_id(draft_block_id) {
            repls.push(TextReplacement {
                block_id: draft_block_id.clone(),
                original_hash: *draft_hash,
                new_text: String::new(),
                style: TextStyleOverride::default(),
                added_rect: None,
            });
        }
        candidates.push((*draft_pos, repls, box_map.get(draft_pos).copied(), true));
    }
    if let Some(edits) = edits_opt {
        let mut by_pos: BTreeMap<u32, Vec<TextReplacement>> = recto_session::edit::text::for_save(edits).into_iter().collect();
        for &pos in box_map.keys() {
            by_pos.entry(pos).or_default();
        }
        let mut staged_pages: Vec<(u32, Vec<TextReplacement>)> = by_pos
            .into_iter()
            .filter(|(pos, _)| !candidates.iter().any(|(cp, _, _, _)| cp == pos))
            .collect();
        staged_pages.sort_by_key(|(pos, _)| pos.abs_diff(snap.page));
        for (pos, repls) in staged_pages.into_iter().take(MAX_DEMAND_PER_PANE) {
            if candidates.len() >= MAX_DEMAND_PER_PANE {
                break;
            }
            candidates.push((pos, repls, box_map.get(&pos).copied(), false));
        }
    }
    candidates
}

type PageSourceInfo = (std::path::PathBuf, recto_platform::FileStamp, u32, u32, Option<[f32; 2]>);

fn resolve_preview_source(
    edits_opt: Option<&recto_session::edit::PageEdits>,
    own_path: &Option<std::path::PathBuf>,
    own_stamp: Option<recto_platform::FileStamp>,
    own_pages: u32,
    pos: u32,
) -> Option<PageSourceInfo> {
    match edits_opt {
        None => own_path.clone().zip(own_stamp).map(|(p, st)| (p, st, pos, own_pages, None)),
        Some(edits) => edits.slots().get(pos as usize).copied().and_then(|slot| {
            if slot.source == 0 {
                own_path.clone().zip(own_stamp).map(|(p, st)| (p, st, slot.page, edits.file_pages(), None))
            } else {
                let added = edits.added_sources().get(usize::from(slot.source) - 1)?;
                if let Some(sz) = added.blank {
                    let pts = sz.to_pt();
                    let blank_stamp = recto_platform::FileStamp {
                        device: 0,
                        inode: ((pts[0].to_bits() as u64) << 32) | (pts[1].to_bits() as u64),
                        size: 0,
                        mtime_ns: 0,
                    };
                    return Some((added.path.to_path_buf(), blank_stamp, 0, 1, Some(pts)));
                }
                let st = added.stamp?;
                Some((added.path.to_path_buf(), st, slot.page, added.page_count, None))
            }
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_crop_reveal_preview(
    editor: &Arc<TextEditor>,
    edits_opt: Option<&recto_session::edit::PageEdits>,
    source: PageSourceInfo,
    reveal: (TabId, u32, [f32; 4], u8),
    paper: recto_reader::paper::PaperKind,
    hidden_version: u64,
    wanted: &mut HashMap<PreviewKey, u8>,
    jobs: &mut Vec<PreviewJob>,
) -> Option<recto_reader::thumbnails::ThumbWant> {
    let (rtab, rpos, reveal_box, extra_turns) = reveal;
    let reveal_edit = recto_core::page_box::PageBoxEdit::from_points(reveal_box, None).ok()?;
    let (src_path, src_stamp, src_page, file_pages, blank_size) = source;
    let repls = edits_opt
        .map(|edits| {
            recto_session::edit::text::for_save(edits)
                .into_iter()
                .find(|(p, _)| *p == rpos)
                .map_or_else(Vec::new, |(_, r)| r)
        })
        .unwrap_or_default();
    let rkey = PreviewKey {
        tab: rtab,
        position: rpos,
        source_path: src_path,
        source_stamp_key: stamp_key(src_stamp),
        source_page: src_page,
        edits_hash: hash_page_edits(&repls, Some(reveal_edit)),
        is_reveal: true,
    };
    wanted.entry(rkey.clone()).and_modify(|p| *p = (*p).min(1)).or_insert(1);
    if let Some((rpath, rstamp)) = editor.previews().get(&rkey) {
        Some(crate::page_box_ui::reveal_thumb_want(rtab, rpath, rstamp, extra_turns, paper, hidden_version))
    } else {
        jobs.push(PreviewJob {
            key: rkey,
            source_stamp: src_stamp,
            file_pages,
            blank_size,
            replacements: repls,
            box_edit: Some(reveal_edit),
            priority: 1,
        });
        None
    }
}

/// Computes bounded per-pane [`PageOverride`] maps for UNPROTECTED tabs (at most [`MAX_PREVIEW_PAGES`] total
/// across all panes, prioritized by proximity to each pane's visible page — eliminating eviction loops for
/// more than 8 edited pages — Blocking #3) and requests missing single-page committed previews, artwork-only live
/// backdrops, and the active Crop live-reveal backdrop asynchronously. Protected/encrypted tabs are STRICTLY skipped.
/// Returns `(overrides_by_pane, wake_reveal_tab)` where `wake_reveal_tab` is `Some(tab)` when a newly queued
/// sandboxed reveal thumbnail needs its owning engine woken.
pub fn collect_page_overrides(
    editor: &Arc<TextEditor>,
    session: &recto_control::host::SessionHost,
    panes: &[crate::PaneSnapshot],
    paper: recto_reader::paper::PaperKind,
    hidden_version: u64,
    notify: impl Fn() + Send + Sync + Clone + 'static,
) -> (Vec<BTreeMap<u32, PageOverride>>, Option<TabId>) {
    let active_artwork = editor.active_unprotected_draft_artwork();
    let reveal_req = editor.page_box.reveal_request();
    let mut wanted: HashMap<PreviewKey, u8> = HashMap::new();
    let mut jobs: Vec<PreviewJob> = Vec::new();
    let mut overrides_by_pane: Vec<BTreeMap<u32, PageOverride>> = vec![BTreeMap::new(); panes.len()];
    let mut building_pages: std::collections::HashSet<(TabId, u32)> = std::collections::HashSet::new();
    let mut artwork_ready_now: Option<(TabId, u32, String)> = None;
    let mut reveal_thumb_want: Option<recto_reader::thumbnails::ThumbWant> = None;

    session.with_session(|s| {
        let in_crop_mode = s.viewing().edit_mode() && s.viewing().edit_tool() == EditTool::Crop;
        for (pane_idx, snap) in panes.iter().enumerate() {
            let edits_opt = s.lists().get(snap.id);
            let has_staged_text = edits_opt.is_some_and(recto_session::edit::text::has_any_on_active_slots);
            let has_staged_box = edits_opt.is_some_and(|e| !recto_session::edit::page_box::for_save(e).is_empty());
            let has_active_artwork = active_artwork.as_ref().is_some_and(|(t, _, _, _)| *t == snap.id);
            // Check live session Crop mode BEFORE admitting any reveal preview so leaving Crop retires the
            // expanded preview PDF on the very same reconcile pass (Astra Round 1 S1).
            let has_reveal = in_crop_mode && reveal_req.is_some_and(|(t, p, _, _)| t == snap.id && p == snap.page);
            if !has_staged_text && !has_staged_box && !has_active_artwork && !has_reveal {
                continue;
            }
            if s.tabs().withheld_from_agents(snap.id) || s.tabs().needs_password(snap.id) {
                continue;
            }
            let own_path = s.tabs().path_of(snap.id);
            let own_stamp = s.tabs().own_stamp(snap.id);
            let own_pages = s.pages().count(snap.id);
            let box_map: HashMap<u32, recto_core::page_box::PageBoxEdit> = edits_opt
                .map(|e| recto_session::edit::page_box::for_save(e).into_iter().map(|c| (c.position, c.edit)).collect())
                .unwrap_or_default();
            let candidates = collect_pane_candidates(snap, edits_opt, active_artwork.as_ref(), &box_map);

            for (cand_idx, (pos, repls, box_edit, is_artwork)) in candidates.into_iter().enumerate() {
                if wanted.len() >= MAX_PREVIEW_PAGES {
                    break;
                }
                let Some((src_path, src_stamp, src_page, file_pages, blank_size)) = resolve_preview_source(edits_opt, &own_path, own_stamp, own_pages, pos)
                else {
                    continue;
                };
                let key = PreviewKey {
                    tab: snap.id,
                    position: pos,
                    source_path: src_path,
                    source_stamp_key: stamp_key(src_stamp),
                    source_page: src_page,
                    edits_hash: hash_page_edits(&repls, box_edit),
                    is_reveal: false,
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
                            size_changed: box_edit.is_some(),
                        },
                    );
                    if is_artwork && let Some((dt, dp, ref did, _)) = active_artwork {
                        artwork_ready_now = Some((dt, dp, did.clone()));
                    }
                } else {
                    if !editor.previews().is_terminal(&key) {
                        building_pages.insert((snap.id, pos));
                    }
                    // Retain the most recent ready preview for this page while the replacement builds so repeated crops
                    // never snap back to the uncropped original document or flash blank frames (Astra S1).
                    if let Some((fb_key, fb_path, fb_stamp, fb_size_changed)) = editor.previews().latest_fallback_for(&key) {
                        wanted.entry(fb_key).or_insert(u8::MAX);
                        overrides_by_pane[pane_idx].insert(
                            pos,
                            PageOverride {
                                path: fb_path,
                                source_page: 0,
                                expected: Some(fb_stamp),
                                size_changed: fb_size_changed,
                            },
                        );
                    }
                    jobs.push(PreviewJob {
                        key,
                        source_stamp: src_stamp,
                        file_pages,
                        blank_size,
                        replacements: repls,
                        box_edit,
                        priority,
                    });
                }
            }

            if has_reveal
                && wanted.len() < MAX_PREVIEW_PAGES
                && let Some(reveal) = reveal_req
                && let Some(src) = resolve_preview_source(edits_opt, &own_path, own_stamp, own_pages, reveal.1)
            {
                reveal_thumb_want = collect_crop_reveal_preview(editor, edits_opt, src, reveal, paper, hidden_version, &mut wanted, &mut jobs);
            }
        }
    });

    let pane_statuses: Vec<(TabId, u32, bool, u64)> = panes
        .iter()
        .enumerate()
        .map(|(pane_idx, snap)| {
            let ready = !building_pages.contains(&(snap.id, snap.page));
            let ov_gen = overrides_by_pane
                .get(pane_idx)
                .and_then(|map| map.get(&snap.page))
                .map_or(0, override_generation_token);
            (snap.id, snap.page, ready, ov_gen)
        })
        .collect();
    let _ = editor.page_box.set_pane_preview_statuses(pane_statuses);
    let wake_reveal_tab = reveal_thumb_want.as_ref().map(|w| TabId(w.tab));
    let wake_reveal = editor.page_box.sync_reveal_thumb(reveal_thumb_want).then_some(wake_reveal_tab).flatten();
    let _ = editor.set_artwork_ready(artwork_ready_now);
    editor.previews().retain(&wanted);
    for job in jobs {
        editor.previews().ensure(job, notify.clone());
    }
    (overrides_by_pane, wake_reveal)
}

/// Stable non-zero token identifying one rendered `PageOverride` (`0` = original unedited document; Astra S1).
fn override_generation_token(ov: &PageOverride) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ov.path.hash(&mut h);
    if let Some(s) = ov.expected {
        (s.device, s.inode, s.size, s.mtime_ns).hash(&mut h);
    }
    h.finish() | 1
}

/// Syncs [`TextEditor`] from `reconcile` and runs at most ONE bounded off-thread inspection worker.
#[allow(clippy::too_many_arguments)]
pub fn sync_from_reconcile(
    editor: &Arc<TextEditor>,
    page_editor: &crate::page_editor::PageEditor,
    session: &recto_control::host::SessionHost,
    keys: &Arc<recto_reader::engine::Keyring>,
    core_queue: &Arc<crate::queue::CoreQueue>,
    facts: &crate::model::Facts,
    paper_rgb: u32,
    snapshot_on: bool,
) -> bool {
    // Sync lightweight M5 flags (`page_grid`, `pending_dialog`, `crop_apply_all`) before main sync.
    let m5_changed = {
        let mut st = editor.lock();
        let dlg = crate::page_editor::peek_dialog(page_editor);
        let grid = facts.page_grid;
        let changed = st.cache.m5.page_grid != grid || st.cache.m5.pending_dialog != dlg;
        st.cache.m5.page_grid = grid;
        st.cache.m5.pending_dialog = dlg;
        if changed {
            st.version = st.version.wrapping_add(1);
        }
        changed
    };
    if editor.page_box.apply_all() != crate::page_editor::crop_apply_all(page_editor) {
        editor.page_box.toggle_apply_all();
    }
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
            let box_edit = edits_opt.and_then(|e| recto_session::edit::page_box::for_position(e, pos));
            let (source_path, source_stamp, source_page, blank_size, staged, staged_added, use_own_pw) = match edits_opt {
                None => (Some(own_path), own_stamp, pos, None, Vec::new(), Vec::new(), true),
                Some(edits) => {
                    let slot = edits.slots().get(pos as usize).copied()?;
                    let all_repls = recto_session::edit::text::staged_replacements_for_position(edits, pos);
                    let mut staged = Vec::new();
                    let mut staged_added = Vec::new();
                    for r in all_repls {
                        if let Some(rect) = r.added_rect {
                            staged_added.push((r.block_id, rect, r.new_text, r.style));
                        } else {
                            staged.push((r.block_id, r.new_text, r.style));
                        }
                    }
                    staged.sort_by(|a, b| a.0.cmp(&b.0));
                    staged_added.sort_by(|a, b| a.0.cmp(&b.0));
                    if slot.source == 0 {
                        (Some(own_path), own_stamp, slot.page, None, staged, staged_added, true)
                    } else {
                        let added = edits.added_sources().get(usize::from(slot.source) - 1)?;
                        if let Some(sz) = added.blank {
                            (None, None, 0, Some(sz.to_pt()), staged, staged_added, false)
                        } else {
                            (Some(added.path.to_path_buf()), added.stamp, slot.page, None, staged, staged_added, false)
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
                blank_size,
                box_edit,
                use_own_pw,
                protected_tab,
                staged,
                staged_added,
            })
        });
        (edit_mode, edit_tool, target, draft_sync)
    });

    let (spawn_worker, mut notify_host) = editor.sync(edit_mode, edit_tool, snapshot_on, paper_rgb, target, draft_sync);
    if edit_mode && edit_tool == EditTool::Text {
        if let Some(origin_tab) = crate::page_editor::take_place_box_request(page_editor)
            && facts.active == Some(origin_tab)
        {
            let mut st = editor.lock();
            if st.tab == Some(origin_tab) {
                st.cache.m5.place_box_mode = true;
                st.version = st.version.wrapping_add(1);
                notify_host = true;
            }
        }
    } else if !edit_mode {
        let _ = crate::page_editor::take_place_box_request(page_editor);
    }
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
    notify_host || m5_changed
}

fn inspect_target_off_thread(target: &InspectTarget, keys: &recto_reader::engine::Keyring) -> Result<LivePageContext, TextEditError> {
    if let Some(sz) = target.blank_size {
        let mut ctx = LivePageContext::from_blank_size(sz);
        if let Some(be) = target.box_edit {
            ctx.apply_box_edit(be);
        }
        return Ok(ctx);
    }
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
    let mut ctx = LivePageContext::open_file(file, password.as_deref().map(recto_core::Password::bytes), target.source_page as usize)?;
    if let Some(be) = target.box_edit {
        ctx.apply_box_edit(be);
    }
    Ok(ctx)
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
    page_editor: &crate::page_editor::PageEditor,
    reading: &Engine,
    save_ui: &crate::saving::SaveUi,
    op: &str,
    text: &str,
    x: f64,
    y: f64,
    flags: u32,
) -> TextActionOutcome {
    // M5 crop, dialog, image insert, extract, and cross-tab transfer actions routed through the existing FFI verb.
    // NOTE: `"place_box"` opens a new text draft, so it stays in the generation-aware Save interlock below (Astra M5 B14)!
    if op != "place_box"
        && let Some(m5_out) = dispatch_m5_op(editor, page_editor, reading, op, text, x, y, flags)
    {
        return m5_out;
    }
    let saving = || save_ui.running.load(Ordering::SeqCst) > 0 || save_ui.queued.load(Ordering::SeqCst) > 0;
    // Compare ONLY the stable monotonic `draft_gen` (NOT the mutable `page_pin`) so a concurrent pin upgrade
    // during reconcile can never cause the post-check to cancel an existing dirty draft (Astra M4 R9 #2).
    let prev_gen = editor.draft_identity().map(|(g, _, _)| g);
    if saving() && ((prev_gen.is_none() && matches!(op, "click" | "click_block")) || op == "place_box") {
        let msg = if op == "place_box" {
            "Wait until Save finishes before adding a text box."
        } else {
            "Wait until Save finishes before editing text."
        };
        return TextActionOutcome::Notice(msg.into());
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
        "place_box" => place_new_text_box(editor, reading, text, x, y, flags),
        _ => TextActionOutcome::None,
    };
    // Dekker post-check: if a save incremented `queued` concurrently while `click`/`click_block`/`place_box` opened a
    // brand-new draft generation (including replacing a clean draft — Astra M4 R7/R8/R9 + M5 B14), cancel ONLY that new generation!
    if matches!(op, "click" | "click_block" | "place_box")
        && let Some(new_gen) = editor.draft_identity().map(|(g, _, _)| g)
        && Some(new_gen) != prev_gen
        && saving()
        && cancel_draft_if_gen(editor, new_gen)
    {
        let msg = if op == "place_box" {
            "Wait until Save finishes before adding a text box."
        } else {
            "Wait until Save finishes before editing text."
        };
        return TextActionOutcome::Notice(msg.into());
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
    if !st.protected_tab || (st.staged.is_empty() && st.cache.m5.staged_added.is_empty()) {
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
    // S5: Render committed M5 added text boxes purely in memory on protected tabs (zero disk previews!).
    for (block_id, rect_tenths, text, style) in &st.cache.m5.staged_added {
        if text.is_empty() {
            continue;
        }
        let Ok((block, layout)) = ctx.reflow_added_box(block_id, *rect_tenths, style, text) else {
            continue;
        };
        let Some(shown_rect) = pdf_rect_to_shown(frame, block.bbox) else { continue };
        let eff = style.effective_style(&block.style);
        let (asc, desc) = ctx.font_vertical_extents_with_style(&block, style);
        let lines = build_overlay_lines(ctx, &block, style, frame, &layout, asc, desc);
        st.committed_overlays.push(CommittedOverlay {
            page: st.page,
            block_id: block_id.clone(),
            rect: shown_rect,
            mask_rect: [0.0, 0.0, 0.0, 0.0],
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

/// Drops clean drafts, hover/clipboard state, and armed `place_box_mode` whenever Edit Text turns off or
/// tab/page changes (preserving dirty/committing drafts across navigation — Astra M4 B2 + M5 S9).
pub(super) fn clear_on_navigation(st: &mut EditorState, keep_draft: bool) -> bool {
    let mut changed = false;
    if !keep_draft && st.draft.take().is_some() {
        changed = true;
    }
    if st.hovered_block.take().is_some() {
        changed = true;
    }
    if st.clipboard_text.take().is_some() {
        changed = true;
    }
    if std::mem::take(&mut st.cache.m5.place_box_mode) {
        changed = true;
    }
    st.cache.artwork_ready = None;
    st.cache.added_fonts.clear();
    changed
}

pub(super) fn reset_inactive_state(st: &mut EditorState, latest_inspect_gen: &std::sync::atomic::AtomicU64, drop_draft_allowed: bool) -> bool {
    let drop_draft = st.draft.is_some() && drop_draft_allowed;
    if !(st.cache.is_busy_or_loaded()
        || drop_draft
        || st.hovered_block.is_some()
        || st.clipboard_text.is_some()
        || !st.committed_overlays.is_empty()
        || st.cache.m5.place_box_mode)
    {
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
    let res = if let Some(rect_tenths) = draft.added_rect {
        ctx.reflow_added_box(&draft.block_id, rect_tenths, &draft.style_override, &draft.buffer.text)
            .map(|(_, l)| l)
    } else {
        match draft.prepared.as_ref() {
            Some(p) => ctx.reflow_prepared_with_style(p, &draft.style_override, &draft.buffer.text),
            None => ctx.reflow_live_with_style(&draft.block_id, staged, &draft.style_override, &draft.buffer.text),
        }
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
    let added_rect = draft.added_rect;
    // B7: Read creation/update state from the draft itself (survives page/tab navigation!).
    let is_existing_added = added_rect.is_some() && draft.is_existing_added;
    let is_brand_new_added = added_rect.is_some() && !is_existing_added;
    // Empty brand-new added box: simply discard without emitting any history step!
    if is_brand_new_added && is_delete {
        st.draft = None;
        st.cache.artwork_ready = None;
        st.cache.needs_reconcile = true;
        st.version = st.version.wrapping_add(1);
        return TextActionOutcome::Changed;
    }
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
    } else if let Some(rect_tenths) = added_rect {
        let r = recto_core::text_edit::tenths_to_rect(rect_tenths);
        Command::from(TextEditAdd {
            tab,
            page,
            rect: format!("{:.2},{:.2},{:.2},{:.2}", r.x0, r.y0, r.x1, r.y1),
            text: new_text.clone(),
            font,
            size,
            color,
            expected_instance,
            block_id_override: is_existing_added.then(|| block.clone()),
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
        is_added: added_rect.is_some(),
        added_rect,
        after,
    });
    st.version = st.version.wrapping_add(1);
    TextActionOutcome::Command(cmd)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_m5_op(
    editor: &TextEditor,
    page_editor: &crate::page_editor::PageEditor,
    _reading: &Engine,
    op: &str,
    text: &str,
    x: f64,
    y: f64,
    flags: u32,
) -> Option<TextActionOutcome> {
    match op {
        "ack_dialog" => {
            // B9: Mark dialog acknowledged so host won't re-open it, WITHOUT dropping the pending request's target!
            crate::page_editor::ack_dialog(page_editor);
            let mut st = editor.lock();
            if st.cache.m5.pending_dialog.take().is_some() {
                st.version = st.version.wrapping_add(1);
            }
            Some(TextActionOutcome::Changed)
        }
        "cancel_dialog" => {
            crate::page_editor::clear_dialog(page_editor);
            let mut st = editor.lock();
            if st.cache.m5.pending_dialog.take().is_some() {
                st.version = st.version.wrapping_add(1);
            }
            Some(TextActionOutcome::Changed)
        }
        "insert_image" => {
            // B8: Protect dirty draft before mutating the document.
            if editor.dirty_draft_tab().is_some() {
                crate::page_editor::clear_dialog(page_editor);
                return Some(editor.commit());
            }
            let cmd = crate::page_editor::insert_image_command(page_editor, std::path::PathBuf::from(text));
            crate::page_editor::clear_dialog(page_editor);
            {
                let mut st = editor.lock();
                st.cache.m5.pending_dialog = None;
                st.version = st.version.wrapping_add(1);
            }
            Some(cmd.map_or_else(
                || TextActionOutcome::Notice("The document changed while picking the image, so nothing was inserted.".into()),
                TextActionOutcome::Command,
            ))
        }
        "extract_pages" => {
            // B8: Commit any dirty text draft before extracting so uncommitted text isn't silently omitted!
            if editor.dirty_draft_tab().is_some() {
                crate::page_editor::clear_dialog(page_editor);
                return Some(editor.commit());
            }
            let cmd = crate::page_editor::extract_command(page_editor, std::path::PathBuf::from(text), (flags & 1) != 0);
            crate::page_editor::clear_dialog(page_editor);
            {
                let mut st = editor.lock();
                st.cache.m5.pending_dialog = None;
                st.version = st.version.wrapping_add(1);
            }
            Some(cmd.map_or_else(
                || TextActionOutcome::Notice("The document changed while choosing the extract destination, so nothing was extracted.".into()),
                TextActionOutcome::Command,
            ))
        }
        "page_transfer" => {
            if editor.dirty_draft_tab().is_some() {
                return Some(editor.commit());
            }
            let parts: Vec<&str> = text.split(':').collect();
            if parts.len() == 3
                && let (Ok(from), Ok(to), Ok(ver)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>(), parts[2].parse::<u64>())
            {
                return Some(crate::page_editor::transfer_command(page_editor, from, to, ver).map_or(TextActionOutcome::None, TextActionOutcome::Command));
            }
            Some(TextActionOutcome::None)
        }
        "crop_set_box" => {
            let origin = (flags != 0).then_some((TabId(x as u32), y as u32));
            let tab = page_editor.view().tab_id;
            let sel = (tab != 0).then(|| page_editor.selected_pages_spec(TabId(tab))).flatten();
            Some(
                editor
                    .page_box
                    .command_from_shown_rect(text, sel, origin)
                    .map_or(TextActionOutcome::None, TextActionOutcome::Command),
            )
        }
        "crop_shift" => {
            let origin = (flags != 0).then_some((TabId(x as u32), y as u32));
            let tab = page_editor.view().tab_id;
            let sel = (tab != 0).then(|| page_editor.selected_pages_spec(TabId(tab))).flatten();
            Some(
                editor
                    .page_box
                    .command_from_shown_shift(text, sel, origin)
                    .map_or(TextActionOutcome::None, TextActionOutcome::Command),
            )
        }
        "toggle_place_box" => {
            let mut st = editor.lock();
            if !(st.edit_mode && st.edit_tool == EditTool::Text) {
                return Some(TextActionOutcome::None);
            }
            if st.draft.is_some() {
                let outcome = commit_or_close_draft(&mut st, None);
                if !matches!(outcome, TextActionOutcome::Changed | TextActionOutcome::None) {
                    return Some(outcome);
                }
            }
            st.cache.m5.place_box_mode = !st.cache.m5.place_box_mode;
            st.version = st.version.wrapping_add(1);
            Some(TextActionOutcome::Changed)
        }
        _ => None,
    }
}

fn place_new_text_box(editor: &TextEditor, reading: &Engine, rect_csv: &str, x: f64, y: f64, origin_tab_id: u32) -> TextActionOutcome {
    let mut st = editor.lock();
    if !(st.edit_mode && st.edit_tool == EditTool::Text) || st.snapshot_on {
        return TextActionOutcome::None;
    }
    // B1 gesture identity: if Swift captured the originating tab on pointer-down, refuse if the active tab changed.
    if origin_tab_id != 0 && st.tab != Some(TabId(origin_tab_id)) {
        st.cache.m5.place_box_mode = false;
        st.version = st.version.wrapping_add(1);
        return TextActionOutcome::Changed;
    }
    if st.draft.is_some() {
        let outcome = commit_or_close_draft(&mut st, None);
        if !matches!(outcome, TextActionOutcome::Changed | TextActionOutcome::None) {
            return outcome;
        }
    }
    st.cache.m5.place_box_mode = false;
    let Some(ctx) = st.cache.loaded.clone() else {
        return TextActionOutcome::Notice("Page is still loading — try again in a moment.".into());
    };
    let frame = ctx.frame();
    // B10: Validate usable page dimensions BEFORE constructing any clamp interval (never panic on small legal pages!).
    let page_w = frame.right - frame.left;
    let page_h = frame.top - frame.bottom;
    if !page_w.is_finite() || !page_h.is_finite() || page_w < 40.0 || page_h < 22.0 {
        return TextActionOutcome::Notice("This page is too small to place a text box.".into());
    }
    let safe_clamp = |v: f32, lo: f32, hi: f32| if lo >= hi { lo } else { v.clamp(lo, hi) };
    let pdf_rect = if !rect_csv.trim().is_empty() {
        // When `origin_tab_id != 0` and drag-placing a rect, `x` encodes originating page index and `y == 1.0`.
        if origin_tab_id != 0 && y == 1.0 && (x as u32) != st.page {
            st.version = st.version.wrapping_add(1);
            return TextActionOutcome::Changed;
        }
        let nums: Vec<f32> = rect_csv.split(',').filter_map(|s| s.trim().parse::<f32>().ok()).collect();
        if nums.len() != 4 || nums.iter().any(|v| !v.is_finite()) {
            return TextActionOutcome::None;
        }
        let (ax, ay) = shown_to_pdf(frame, nums[0], nums[1]);
        let (bx, by) = shown_to_pdf(frame, nums[2], nums[3]);
        PdfRect::new(ax.min(bx), ay.min(by), ax.max(bx), ay.max(by))
    } else if let Some((page, sx, sy)) = document_to_page_point(reading, x, y) {
        if page != st.page {
            return TextActionOutcome::None;
        }
        let (px, py) = shown_to_pdf(frame, sx, sy);
        let default_w = 240.0f32.min((page_w - 16.0).max(36.0));
        let default_h = 60.0f32.min((page_h - 16.0).max(18.0));
        let x0 = safe_clamp(px, frame.left + 8.0, frame.right - default_w - 8.0);
        let y1 = safe_clamp(py, frame.bottom + default_h + 8.0, frame.top - 8.0);
        PdfRect::new(x0, y1 - default_h, x0 + default_w, y1)
    } else {
        return TextActionOutcome::None;
    };
    let clamped = PdfRect::new(
        safe_clamp(pdf_rect.x0, frame.left + 2.0, frame.right - 2.0),
        safe_clamp(pdf_rect.y0, frame.bottom + 2.0, frame.top - 2.0),
        safe_clamp(pdf_rect.x1, frame.left + 2.0, frame.right - 2.0),
        safe_clamp(pdf_rect.y1, frame.bottom + 2.0, frame.top - 2.0),
    );
    let page_box = PdfRect::new(frame.left, frame.bottom, frame.right, frame.top);
    let rect_tenths = recto_core::text_edit::rect_to_tenths(clamped);
    if recto_core::text_edit::validate_added_rect(rect_tenths, page_box).is_err() {
        return TextActionOutcome::Notice("Drag a slightly larger text box (at least 36 × 18 pt).".into());
    }
    let seq = (st.cache.m5.staged_added.len() as u64).saturating_add(1);
    let id = recto_core::text_edit::make_added_block_id(rect_tenths, seq);
    open_added_box_draft(&mut st, &ctx, id, rect_tenths, String::new(), TextStyleOverride::default(), false, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn open_added_box_draft(
    st: &mut EditorState,
    ctx: &Arc<LivePageContext>,
    block_id: String,
    rect_tenths: [i32; 4],
    initial_text: String,
    initial_style: TextStyleOverride,
    is_existing_added: bool,
    click: Option<(f32, f32, u32)>,
) -> TextActionOutcome {
    let Some(tab) = st.tab else { return TextActionOutcome::None };
    let rect = recto_core::text_edit::tenths_to_rect(rect_tenths);
    let (block, layout, reflow_error) = match ctx.reflow_added_box(&block_id, rect_tenths, &initial_style, &initial_text) {
        Ok((b, l)) => (b, l, None),
        Err(err) => {
            let Ok((b, _)) = ctx.added_box_block(&block_id, rect_tenths, &initial_style) else {
                return TextActionOutcome::Notice(err.to_string());
            };
            (
                b,
                ReflowLayout {
                    lines: Vec::new(),
                    used_bbox: rect,
                    overflow: false,
                    overflow_lines: 0,
                    overflow_chars: 0,
                    uses_fallback_font: false,
                },
                Some(err.to_string()),
            )
        }
    };
    let mut buffer = super::buffer::TextDraftBuffer::new(initial_text);
    if let Some((pdf_x, pdf_y, clicks)) = click {
        buffer.click_pdf_point(pdf_x, pdf_y, clicks, false, ctx, &block, &initial_style, &layout);
    }
    let page_pin = st.cache.page_pin.unwrap_or(ExpectedPageTarget {
        instance: None,
        origin: (0, st.page),
    });
    st.cache.next_draft_gen = st.cache.next_draft_gen.wrapping_add(1).max(1);
    let draft_gen = st.cache.next_draft_gen;
    st.draft = Some(ActiveDraft {
        target: DraftTarget {
            draft_gen,
            tab,
            position: st.page,
            page_pin,
            protected_tab: st.protected_tab,
            copy_restricted: ctx.copy_restricted() || st.copy_restricted,
        },
        block_id: block_id.clone(),
        original_hash: [0; 8],
        added_rect: Some(rect_tenths),
        is_existing_added,
        ctx: Arc::clone(ctx),
        buffer,
        initial_style: initial_style.clone(),
        style_override: initial_style,
        prepared: None,
        layout,
        reflow_error,
        committing: None,
    });
    st.cache.artwork_ready = None;
    st.cache.needs_reconcile = true;
    st.hovered_block = Some(block_id);
    st.version = st.version.wrapping_add(1);
    TextActionOutcome::Changed
}

pub(super) fn open_block_draft(st: &mut EditorState, ctx: &Arc<LivePageContext>, block: &EditableBlock, click: Option<(f32, f32, u32)>) -> TextActionOutcome {
    if let Some(refusal) = block.refusal {
        return TextActionOutcome::Notice(refusal.message().to_string());
    }
    if !block.editable {
        return TextActionOutcome::Notice("This text block can't be edited safely.".into());
    }
    let Some(tab) = st.tab else { return TextActionOutcome::None };
    let (initial, initial_style) = st
        .staged
        .iter()
        .find(|(id, _, _)| id == &block.id)
        .map_or_else(|| (block.text.clone(), TextStyleOverride::default()), |(_, t, s)| (t.clone(), s.clone()));
    if let Some(ref f) = initial_style.font
        && recto_core::text_edit::addable_font_label(f).is_some()
        && !st.cache.added_fonts.iter().any(|a| a == f)
    {
        st.cache.added_fonts.push(f.clone());
    }
    let mut buffer = super::buffer::TextDraftBuffer::new(initial.clone());
    let prepared = ctx.prepare_live_edit_styled(&block.id, &st.staged).ok();
    let reflow_res = match prepared.as_ref() {
        Some(p) => ctx.reflow_prepared_with_style(p, &initial_style, &initial),
        None => ctx.reflow_live_with_style(&block.id, &st.staged, &initial_style, &initial),
    };
    let (layout, reflow_error) = match reflow_res {
        Ok(l) => (l, None),
        Err(err) => (
            ReflowLayout {
                lines: Vec::new(),
                used_bbox: block.bbox,
                overflow: false,
                overflow_lines: 0,
                overflow_chars: 0,
                uses_fallback_font: false,
            },
            Some(err.to_string()),
        ),
    };
    if let Some((pdf_x, pdf_y, clicks)) = click {
        buffer.click_pdf_point(pdf_x, pdf_y, clicks, false, ctx, block, &initial_style, &layout);
    }
    let page_pin = st.cache.page_pin.unwrap_or(ExpectedPageTarget {
        instance: None,
        origin: (0, st.page),
    });
    st.cache.next_draft_gen = st.cache.next_draft_gen.wrapping_add(1).max(1);
    let draft_gen = st.cache.next_draft_gen;
    st.draft = Some(ActiveDraft {
        target: DraftTarget {
            draft_gen,
            tab,
            position: st.page,
            page_pin,
            protected_tab: st.protected_tab,
            copy_restricted: ctx.copy_restricted() || st.copy_restricted,
        },
        block_id: block.id.clone(),
        original_hash: block.original_hash,
        added_rect: None,
        is_existing_added: false,
        ctx: Arc::clone(ctx),
        buffer,
        initial_style: initial_style.clone(),
        style_override: initial_style,
        prepared,
        layout,
        reflow_error,
        committing: None,
    });
    st.cache.artwork_ready = None;
    st.cache.needs_reconcile = true;
    st.hovered_block = Some(block.id.clone());
    st.version = st.version.wrapping_add(1);
    TextActionOutcome::Changed
}

pub(super) fn cancel_draft_if_gen(editor: &TextEditor, target_gen: u64) -> bool {
    let mut st = editor.lock();
    if st.draft.as_ref().is_some_and(|d| d.target.draft_gen == target_gen) {
        st.draft = None;
        st.cache.artwork_ready = None;
        st.cache.needs_reconcile = true;
        st.version = st.version.wrapping_add(1);
        true
    } else {
        false
    }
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
