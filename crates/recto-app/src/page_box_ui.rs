//! **Page Crop / Uncrop / Fit-to-Content UI compartment (`recto-app::page_box_ui`, Edit Mode M5).**
//!
//! Owns off-thread bounded inspection of the active page's `/MediaBox`, `/CropBox`, and actual rendered
//! content bounds (`recto_core::page_box::inspect_page_box`), exposes a compact JSON overlay (`CropOverlay`)
//! embedded inside `text_editor_overlay_json` (zero new FFI functions), and translates interactive canvas
//! crop/expand/shift drags and sidebar Crop actions (`Fit Content`, `Swap Box`, `Reset`, `Apply to All`)
//! into the ONE `recto_agent::commands::page_box::PageBox` command.
//!
//! - Zero idle threads, zero held file descriptors, zero memory when `EditTool::Crop` is inactive.
//! - Protected tabs: never leak content bounds or page coordinates in QA reports.

use crate::text_editor::shown_to_pdf;
use recto_agent::commands::page_box::PageBox;
use recto_agent::{Command, TabRef};
use recto_core::nav::Frame;
use recto_core::page_box::{PageBoxEdit, PageBoxInfo, inspect_page_box};
use recto_core::text_edit::PdfRect;
use recto_platform::FileStamp;
use recto_session::{EditTool, TabId};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Default comfortable margin (pt) added around content when clicking "Fit Content" / "Uncrop".
pub const DEFAULT_FIT_MARGIN_PT: f32 = 12.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CropKey {
    tab: TabId,
    position: u32,
    source_path: Option<PathBuf>,
    source_stamp: Option<(u64, u64, u64, i64)>,
    source_page: u32,
    blank_tenths: Option<[i32; 2]>,
    box_edit: Option<PageBoxEdit>,
}

/// Snapshot of the active page to inspect for Crop / Uncrop off the UI thread.
#[derive(Clone, Debug)]
pub struct CropTarget {
    pub tab: TabId,
    pub position: u32,
    pub source_path: Option<PathBuf>,
    pub source_stamp: Option<FileStamp>,
    pub source_page: u32,
    pub blank_size: Option<[f32; 2]>,
    pub use_own_pw: bool,
    pub protected_tab: bool,
    pub box_edit: Option<PageBoxEdit>,
    pub extra_turns: u8,
}

impl CropTarget {
    fn key(&self) -> CropKey {
        CropKey {
            tab: self.tab,
            position: self.position,
            source_path: self.source_path.clone(),
            source_stamp: self.source_stamp.map(|s| (s.device, s.inode, s.size, s.mtime_ns)),
            source_page: self.source_page,
            blank_tenths: self.blank_size.map(|[w, h]| [(w * 10.0).round() as i32, (h * 10.0).round() as i32]),
            box_edit: self.box_edit,
        }
    }
}

/// Rust-decided crop overlay geometry in shown page-layer coordinates (`[x, y, width, height]`),
/// embedded inside `TextEditorOverlay` JSON so Swift only draws and reports drags.
#[derive(Clone, Debug, Serialize)]
pub struct CropOverlay {
    pub active: bool,
    pub tab_id: u32,
    pub page: u32,
    pub loading: bool,
    pub apply_all: bool,
    pub has_box_edit: bool,
    pub has_clipped_content: bool,
    /// Current displayed page frame `[x, y, w, h]` in shown coordinates (`[0, 0, page_w, page_h]`).
    pub visible_rect: [f32; 4],
    /// Actual content bounding box in shown coordinates (may extend outside `visible_rect` when clipped!).
    pub content_rect: Option<[f32; 4]>,
    /// Current effective PDF visible box `[x0, y0, x1, y1]` in PDF points.
    pub pdf_visible_box: [f32; 4],
    /// Compact human-readable dimension & clipping status line for the sidebar card.
    pub summary: String,
    /// Dynamic label for the Fit Content button (`"Uncrop to Content"` when clipped, `"Fit Content"` otherwise).
    pub fit_label: String,
}

#[derive(Clone, Debug)]
struct LoadedCrop {
    info: PageBoxInfo,
    frame: Frame,
    has_box_edit: bool,
}

#[derive(Default)]
struct State {
    active: bool,
    tab: Option<TabId>,
    page: u32,
    protected_tab: bool,
    apply_all: bool,
    loaded_key: Option<CropKey>,
    loaded: Option<LoadedCrop>,
    loading_gen: Option<u64>,
    pending: Option<(u64, CropTarget)>,
    worker_running: bool,
    next_gen: u64,
    version: u64,
    published_version: u64,
}

/// Thread-safe Crop / Uncrop UI controller owned by `TextEditor` (0 extra bytes in `Tools`/`Inner`).
#[derive(Default)]
pub struct PageBoxUi {
    state: Mutex<State>,
    latest_gen: Arc<AtomicU64>,
}

impl PageBoxUi {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonic version counter bumped whenever crop inspection or toggle state changes.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.lock().version
    }

    /// Whether an off-thread page-box inspection is currently running (wired into `settled.rs`).
    #[must_use]
    pub fn is_busy(&self) -> bool {
        let st = self.lock();
        st.worker_running || st.loading_gen.is_some()
    }

    /// Current `Apply to All Pages` toggle state.
    #[must_use]
    pub fn apply_all(&self) -> bool {
        self.lock().apply_all
    }

    /// Toggles `Apply to All Pages` for subsequent Crop tool actions.
    pub fn toggle_apply_all(&self) -> bool {
        let mut st = self.lock();
        st.apply_all = !st.apply_all;
        st.version = st.version.wrapping_add(1);
        st.apply_all
    }

    /// Whether the active page currently has clipped off-page content (highlights `Fit Content` in sidebar).
    #[must_use]
    pub fn has_clipped_content(&self) -> bool {
        let st = self.lock();
        st.active && st.loaded.as_ref().is_some_and(|l| l.info.has_clipped_content)
    }

    /// Builds the Rust-decided [`CropOverlay`] for `TextEditorOverlay` JSON (`None` when Crop tool is off).
    #[must_use]
    pub fn overlay(&self) -> Option<CropOverlay> {
        let st = self.lock();
        if !st.active {
            return None;
        }
        let tab_id = st.tab.map_or(0, |t| t.0);
        let Some(ref loaded) = st.loaded else {
            return Some(CropOverlay {
                active: true,
                tab_id,
                page: st.page,
                loading: st.loading_gen.is_some(),
                apply_all: st.apply_all,
                has_box_edit: false,
                has_clipped_content: false,
                visible_rect: [0.0, 0.0, 0.0, 0.0],
                content_rect: None,
                pdf_visible_box: [0.0, 0.0, 0.0, 0.0],
                summary: if st.loading_gen.is_some() {
                    "Inspecting page…".into()
                } else {
                    String::new()
                },
                fit_label: "Fit Content".into(),
            });
        };
        let frame = loaded.frame;
        let vis = loaded.info.visible_box;
        let visible_rect = pdf_rect_to_shown_unclamped(frame, PdfRect::new(vis[0], vis[1], vis[2], vis[3])).unwrap_or([0.0, 0.0, 0.0, 0.0]);
        let content_rect = loaded
            .info
            .content_bounds
            .and_then(|c| pdf_rect_to_shown_unclamped(frame, PdfRect::new(c[0], c[1], c[2], c[3])));
        let w = (vis[2] - vis[0]).abs().round() as i32;
        let h = (vis[3] - vis[1]).abs().round() as i32;
        let summary = if loaded.info.has_clipped_content {
            format!("{w} × {h} pt · content clipped")
        } else {
            format!("{w} × {h} pt")
        };
        let fit_label = if loaded.info.has_clipped_content {
            "Uncrop to Fit".into()
        } else {
            "Fit Content".into()
        };
        Some(CropOverlay {
            active: true,
            tab_id,
            page: st.page,
            loading: st.loading_gen.is_some(),
            apply_all: st.apply_all,
            has_box_edit: loaded.has_box_edit,
            has_clipped_content: loaded.info.has_clipped_content,
            visible_rect,
            content_rect,
            pdf_visible_box: vis,
            summary,
            fit_label,
        })
    }

    /// Builds a [`PageBox`] command for a sidebar button (`"crop.fit_content"`, `"crop.swap_orientation"`, `"crop.reset"`).
    #[must_use]
    pub fn panel_command(&self, id: &str, selected_pages: Option<String>) -> Option<Command> {
        let st = self.lock();
        let tab = st.tab?;
        let pages = if st.apply_all {
            "all".to_string()
        } else {
            selected_pages.unwrap_or_else(|| st.page.saturating_add(1).to_string())
        };
        let mut cmd = PageBox {
            tab: TabRef::Id(tab),
            pages,
            fit_content: false,
            margin: None,
            swap_orientation: false,
            reset: false,
            r#box: None,
            inset: None,
            shift: None,
        };
        match id {
            "crop.fit_content" => {
                cmd.fit_content = true;
                cmd.margin = Some(DEFAULT_FIT_MARGIN_PT.to_string());
            }
            "crop.swap_orientation" => cmd.swap_orientation = true,
            "crop.reset" => cmd.reset = true,
            _ => return None,
        }
        Some(cmd.into())
    }

    /// Translates an interactive canvas crop/expand drag (`"x0,y0,x1,y1"` in shown-page coordinates) into `PageBox`.
    /// When `origin` is provided (`(tab_id, page)` captured at pointer-down), refuses if the tab or page changed mid-drag.
    #[must_use]
    pub fn command_from_shown_rect(&self, coords: &str, selected_pages: Option<String>, origin: Option<(TabId, u32)>) -> Option<Command> {
        let st = self.lock();
        if !st.active {
            return None;
        }
        let tab = st.tab?;
        if let Some((orig_tab, orig_page)) = origin
            && (orig_tab != tab || orig_page != st.page)
        {
            return None;
        }
        let loaded = st.loaded.as_ref()?;
        let nums: Vec<f32> = coords.split(',').filter_map(|s| s.trim().parse::<f32>().ok()).collect();
        if nums.len() != 4 || nums.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let (px0, py0) = shown_to_pdf(loaded.frame, nums[0], nums[1]);
        let (px1, py1) = shown_to_pdf(loaded.frame, nums[2], nums[3]);
        let x0 = px0.min(px1);
        let y0 = py0.min(py1);
        let x1 = px0.max(px1);
        let y1 = py0.max(py1);
        if (x1 - x0) < 18.0 || (y1 - y0) < 18.0 {
            return None;
        }
        let pages = if st.apply_all {
            "all".to_string()
        } else {
            selected_pages.unwrap_or_else(|| st.page.saturating_add(1).to_string())
        };
        Some(
            PageBox {
                tab: TabRef::Id(tab),
                pages,
                fit_content: false,
                margin: None,
                swap_orientation: false,
                reset: false,
                r#box: Some(format!("{x0:.2},{y0:.2},{x1:.2},{y1:.2}")),
                inset: None,
                shift: None,
            }
            .into(),
        )
    }

    /// Translates an interactive canvas interior shift drag (`"dx,dy"` in shown-page points) into `PageBox --shift`.
    /// When `origin` is provided (`(tab_id, page)` captured at pointer-down), refuses if the tab or page changed mid-drag.
    #[must_use]
    pub fn command_from_shown_shift(&self, delta: &str, selected_pages: Option<String>, origin: Option<(TabId, u32)>) -> Option<Command> {
        let st = self.lock();
        if !st.active {
            return None;
        }
        let tab = st.tab?;
        if let Some((orig_tab, orig_page)) = origin
            && (orig_tab != tab || orig_page != st.page)
        {
            return None;
        }
        let loaded = st.loaded.as_ref()?;
        let nums: Vec<f32> = delta.split(',').filter_map(|s| s.trim().parse::<f32>().ok()).collect();
        if nums.len() != 2 || nums.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let (ox, oy) = shown_to_pdf(loaded.frame, 0.0, 0.0);
        let (tx, ty) = shown_to_pdf(loaded.frame, nums[0], nums[1]);
        let dx = tx - ox;
        let dy = ty - oy;
        if dx.abs() < 0.5 && dy.abs() < 0.5 {
            return None;
        }
        let pages = if st.apply_all {
            "all".to_string()
        } else {
            selected_pages.unwrap_or_else(|| st.page.saturating_add(1).to_string())
        };
        Some(
            PageBox {
                tab: TabRef::Id(tab),
                pages,
                fit_content: false,
                margin: None,
                swap_orientation: false,
                reset: false,
                r#box: None,
                inset: None,
                shift: Some(format!("{dx:.2},{dy:.2}")),
            }
            .into(),
        )
    }

    /// Synchronizes from `reconcile`, spawning at most ONE bounded off-thread inspector when Crop tool is active.
    pub fn sync_from_reconcile(
        self: &Arc<Self>,
        session: &recto_control::host::SessionHost,
        keys: &Arc<recto_reader::engine::Keyring>,
        core_queue: &Arc<crate::queue::CoreQueue>,
        facts: &crate::model::Facts,
    ) -> bool {
        let (active, target) = session.with_session(|s| {
            let active = s.viewing().edit_mode() && s.viewing().edit_tool() == EditTool::Crop;
            if !active {
                return (false, None);
            }
            let target = facts.active.and_then(|id| {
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
                let edits_opt = s.lists().get(id);
                let box_edit = edits_opt.and_then(|e| recto_session::edit::page_box::for_position(e, pos));
                let (source_path, source_stamp, source_page, blank_size, use_own_pw, extra_turns) = match edits_opt {
                    None => (Some(own_path), own_stamp, pos, None, true, 0),
                    Some(edits) => {
                        let slot = edits.slots().get(pos as usize).copied()?;
                        let turns = slot.quarter_turns & 3;
                        if slot.source == 0 {
                            (Some(own_path), own_stamp, slot.page, None, true, turns)
                        } else {
                            let added = edits.added_sources().get(usize::from(slot.source) - 1)?;
                            if let Some(sz) = added.blank {
                                (None, None, 0, Some(sz.to_pt()), false, turns)
                            } else {
                                (Some(added.path.to_path_buf()), added.stamp, slot.page, None, false, turns)
                            }
                        }
                    }
                };
                Some(CropTarget {
                    tab: id,
                    position: pos,
                    source_path,
                    source_stamp,
                    source_page,
                    blank_size,
                    use_own_pw,
                    protected_tab,
                    box_edit,
                    extra_turns,
                })
            });
            (true, target)
        });

        let (spawn_worker, notify) = self.apply_sync(active, target);
        if spawn_worker {
            let ui = Arc::clone(self);
            let keys = Arc::clone(keys);
            let queue = Arc::clone(core_queue);
            let cancel_gen = Arc::clone(&self.latest_gen);
            let spawned = std::thread::Builder::new()
                .name("recto-box-inspect".into())
                .stack_size(2 * 1024 * 1024)
                .spawn(move || {
                    while let Some((generation, target)) = ui.take_pending() {
                        if cancel_gen.load(Ordering::Acquire) != generation {
                            continue;
                        }
                        let loaded = inspect_target_off_thread(&target, &keys);
                        if ui.finish_inspect(generation, loaded) {
                            queue.push(crate::queue::CoreCall::Reconcile);
                        }
                    }
                });
            if spawned.is_err() {
                self.fail_spawn();
                core_queue.push(crate::queue::CoreCall::Reconcile);
            }
        }
        notify
    }

    fn apply_sync(&self, active: bool, target: Option<CropTarget>) -> (bool, bool) {
        let mut st = self.lock();
        let mut changed = st.active != active;
        st.active = active;
        if !active {
            if st.loaded.is_some() || st.loaded_key.is_some() || st.loading_gen.is_some() || st.pending.is_some() {
                st.loaded = None;
                st.loaded_key = None;
                st.loading_gen = None;
                st.pending = None;
                st.tab = None;
                st.page = 0;
                self.latest_gen.fetch_add(1, Ordering::Release);
                changed = true;
            }
            return (false, finalize(&mut st, changed));
        }
        let Some(target) = target else {
            if st.loaded.take().is_some() || st.loaded_key.take().is_some() || st.loading_gen.take().is_some() {
                st.pending = None;
                changed = true;
            }
            return (false, finalize(&mut st, changed));
        };
        if st.tab != Some(target.tab) || st.page != target.position || st.protected_tab != target.protected_tab {
            st.tab = Some(target.tab);
            st.page = target.position;
            st.protected_tab = target.protected_tab;
            changed = true;
        }
        let key = target.key();
        if st.loaded_key.as_ref() == Some(&key) {
            return (false, finalize(&mut st, changed));
        }
        st.loaded_key = Some(key);
        st.loaded = None;
        if let Some([w, h]) = target.blank_size {
            let vis = target.box_edit.map_or([0.0, 0.0, w, h], |b| b.visible_box_pt());
            let media = target.box_edit.map_or([0.0, 0.0, w, h], |b| b.media_box_pt());
            let crop = target.box_edit.and_then(|b| b.crop_box_pt());
            let info = PageBoxInfo {
                media_box: media,
                crop_box: crop,
                visible_box: vis,
                content_bounds: None,
                has_clipped_content: false,
                has_crop: crop.is_some(),
                rotate_deg: 0,
                user_unit: 1.0,
                complete: true,
            };
            let orig_vis = [0.0, 0.0, w, h];
            let frame_vis = if target.protected_tab { orig_vis } else { vis };
            st.loaded = Some(LoadedCrop {
                info,
                // PageArea.swift already rotates the page CALayer by staged `extra_turns`, so page-layer local
                // coordinates use native rotation ONLY (0 for blanks). On protected tabs, disk preview overrides
                // are skipped, so frame stays on `orig_vis` matching the displayed canvas (Astra M5 R4).
                frame: Frame {
                    left: frame_vis[0],
                    bottom: frame_vis[1],
                    right: frame_vis[2],
                    top: frame_vis[3],
                    turns: 0,
                },
                has_box_edit: target.box_edit.is_some(),
            });
            st.loading_gen = None;
            st.pending = None;
            return (false, finalize(&mut st, true));
        }
        st.next_gen = st.next_gen.wrapping_add(1);
        let generation = st.next_gen;
        self.latest_gen.store(generation, Ordering::Release);
        st.loading_gen = Some(generation);
        st.pending = Some((generation, target));
        let spawn = if st.worker_running {
            false
        } else {
            st.worker_running = true;
            true
        };
        (spawn, finalize(&mut st, true))
    }

    fn take_pending(&self) -> Option<(u64, CropTarget)> {
        let mut st = self.lock();
        match st.pending.take() {
            Some(item) => Some(item),
            None => {
                st.worker_running = false;
                None
            }
        }
    }

    fn fail_spawn(&self) {
        let mut st = self.lock();
        st.worker_running = false;
        st.pending = None;
        if st.loading_gen.take().is_some() {
            st.version = st.version.wrapping_add(1);
        }
    }

    fn finish_inspect(&self, generation: u64, loaded: Option<LoadedCrop>) -> bool {
        let mut st = self.lock();
        if st.loading_gen != Some(generation) {
            return false;
        }
        st.loading_gen = None;
        st.loaded = loaded;
        st.version = st.version.wrapping_add(1);
        true
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn finalize(st: &mut State, changed: bool) -> bool {
    if changed {
        st.version = st.version.wrapping_add(1);
    }
    let notify = st.version != st.published_version;
    st.published_version = st.version;
    notify
}

/// Converts a PDF rect (which may extend OUTSIDE the visible page frame when content is clipped!)
/// into shown page-layer `[x, y, width, height]` without rejecting out-of-frame coordinates.
fn pdf_rect_to_shown_unclamped(frame: Frame, rect: PdfRect) -> Option<[f32; 4]> {
    let corners = [
        crate::text_editor::pdf_to_shown_point(frame, rect.x0, rect.y0),
        crate::text_editor::pdf_to_shown_point(frame, rect.x1, rect.y0),
        crate::text_editor::pdf_to_shown_point(frame, rect.x0, rect.y1),
        crate::text_editor::pdf_to_shown_point(frame, rect.x1, rect.y1),
    ];
    let min_x = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
    let min_y = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
    let max_x = corners.iter().map(|c| c.0).fold(f32::NEG_INFINITY, f32::max);
    let max_y = corners.iter().map(|c| c.1).fold(f32::NEG_INFINITY, f32::max);
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }
    Some([min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0)])
}

fn inspect_target_off_thread(target: &CropTarget, keys: &recto_reader::engine::Keyring) -> Option<LoadedCrop> {
    let path = target.source_path.as_deref()?;
    let expected = target.source_stamp?;
    let file = recto_platform::document_file::open(path).ok()?;
    let opened = recto_platform::open_file_stamp(&file).ok()?;
    if opened != expected {
        return None;
    }
    let password = if target.use_own_pw { keys.get((opened.device, opened.inode)) } else { None };
    let reader = recto_core::save::open_file_for_save_with_password(file, password.as_deref().map(recto_core::Password::bytes)).ok()?;
    let mut info = inspect_page_box(&reader, target.source_page as usize).ok()?;
    let orig_vis = info.visible_box;
    if let Some(edit) = target.box_edit {
        info.media_box = edit.media_box_pt();
        info.crop_box = edit.crop_box_pt();
        info.visible_box = edit.visible_box_pt();
        info.has_crop = info.crop_box.is_some();
        info.has_clipped_content = info.content_bounds.is_some_and(|c| {
            let v = info.visible_box;
            c[0] < v[0] - 2.0 || c[1] < v[1] - 2.0 || c[2] > v[2] + 2.0 || c[3] > v[3] + 2.0
        });
    }
    // Protected tabs intentionally skip disk-based preview overrides (Rule 5), so the displayed canvas remains
    // on `orig_vis` until Save — keep `frame` aligned with the displayed canvas so gestures never skew (R4).
    let frame_vis = if target.protected_tab { orig_vis } else { info.visible_box };
    let native_turns = ((info.rotate_deg % 360) / 90) as u8;
    // PageArea.swift already rotates the page CALayer by staged `extra_turns`, so page-layer local
    // coordinates use native rotation alone (matching `LivePageContext::frame()` — Astra M5 R3).
    let frame = Frame {
        left: frame_vis[0],
        bottom: frame_vis[1],
        right: frame_vis[2],
        top: frame_vis[3],
        turns: native_turns & 3,
    };
    Some(LoadedCrop {
        info,
        frame,
        has_box_edit: target.box_edit.is_some(),
    })
}
