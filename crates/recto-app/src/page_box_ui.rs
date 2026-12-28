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
use recto_core::blank::{MAX_PAGE_PT, MIN_PAGE_PT};
use recto_core::nav::Frame;
use recto_core::page_box::{
    IsoPaperSize, PageBoxEdit, PageBoxInfo, StandardOrientation, compute_reveal_box, displayed_orientation, displayed_size_pt, inspect_page_box,
};
use recto_core::text_edit::PdfRect;
use recto_platform::FileStamp;
use recto_reader::thumbnails::{MAX_REVEAL_EDGE, ThumbKey, ThumbWant, Thumbnails};
use recto_session::{EditTool, TabId};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Default comfortable margin (pt) added around content when clicking "Fit Content" / "Uncrop".
pub const DEFAULT_FIT_MARGIN_PT: f32 = 12.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct BaseCropKey {
    source_path: Option<PathBuf>,
    source_stamp: Option<(u64, u64, u64, i64)>,
    source_page: u32,
    extra_rects_tenths: Vec<[i32; 4]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CropKey {
    tab: TabId,
    position: u32,
    protected_tab: bool,
    base: BaseCropKey,
    blank_tenths: Option<[i32; 2]>,
    box_edit: Option<PageBoxEdit>,
    extra_turns: u8,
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
    pub extra_rects: Vec<[f32; 4]>,
}

impl CropTarget {
    fn base_key(&self) -> BaseCropKey {
        BaseCropKey {
            source_path: self.source_path.clone(),
            source_stamp: self.source_stamp.map(|s| (s.device, s.inode, s.size, s.mtime_ns)),
            source_page: self.source_page,
            extra_rects_tenths: self.extra_rects.iter().map(|r| r.map(|v| (v * 10.0).round() as i32)).collect(),
        }
    }

    fn key(&self) -> CropKey {
        CropKey {
            tab: self.tab,
            position: self.position,
            protected_tab: self.protected_tab,
            base: self.base_key(),
            blank_tenths: self.blank_size.map(|[w, h]| [(w * 10.0).round() as i32, (h * 10.0).round() as i32]),
            box_edit: self.box_edit,
            extra_turns: self.extra_turns & 3,
        }
    }
}

/// One predefined ISO standard paper size converted into shown page-layer local coordinates for magnetic edge snapping.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CropSnapSize {
    pub label: &'static str,
    pub short_shown: f32,
    pub long_shown: f32,
}

/// Preview-build, live-reveal backdrop, orientation, and magnetic snap targets flattened into [`CropOverlay`] JSON.
#[derive(Clone, Debug, Serialize)]
pub struct CropPreviewStatus {
    /// True once the active page's current override matches its exact staged edits (or no preview override is needed).
    pub preview_ready: bool,
    /// Monotonic token identifying the exact `PageOverride` currently installed for this page (`0` = original document).
    pub override_gen: u64,
    /// True once `recto-reader` confirms complete visible tile coverage delivered to the host.
    pub tiles_covered: bool,
    /// Expanded uncropped backdrop rectangle `[x, y, w, h]` in shown page-layer local coordinates (`None` when nothing hidden).
    pub reveal_rect: Option<[f32; 4]>,
    /// Live thumbnail cache `image_id` for the sandboxed `reveal_rect` bitmap (`0` until ready or on protected tabs).
    pub reveal_image_id: u64,
    /// Predefined ISO paper snap sizes (`A5`, `A4`, `A3`) in shown page-layer local units for magnetic handle snapping.
    pub snap_sizes: Vec<CropSnapSize>,
    /// Whether the active page currently displays in Landscape (`false` = Portrait default).
    pub is_landscape: bool,
    /// Active ISO paper match (`"a5"`, `"a4"`, `"a3"`) when the displayed size matches within 1.5 pt.
    pub active_paper: Option<&'static str>,
}

/// Rust-decided crop overlay geometry in shown page-layer coordinates (`[x, y, width, height]`),
/// embedded inside `TextEditorOverlay` JSON so Swift only draws and reports drags.
#[derive(Clone, Debug, Serialize)]
pub struct CropOverlay {
    pub active: bool,
    pub tab_id: u32,
    pub page: u32,
    pub protected_tab: bool,
    pub loading: bool,
    #[serde(flatten)]
    pub preview: CropPreviewStatus,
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
    extra_turns: u8,
    has_box_edit: bool,
    reveal_box: Option<[f32; 4]>,
}

#[derive(Default)]
struct InspectWork {
    loading_gen: Option<u64>,
    pending: Option<(u64, CropTarget)>,
    worker_running: bool,
    next_gen: u64,
}

#[derive(Default)]
struct RevealState {
    thumb_key: Option<ThumbKey>,
    /// Set on `CoreCall::MemoryPressure` to stop reconcile from immediately rebuilding the reveal backdrop
    /// until the user re-enters Crop mode, switches page/tab, or makes a new crop edit (Astra Round 1 S4).
    suppressed_by_pressure: bool,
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
    /// Single-page base inspection cache (cleared immediately when Crop is inactive — Rule 1).
    /// Eliminates disk I/O and content-stream re-parsing on repeated crop drags/presets on the same page.
    base_cache: Option<(BaseCropKey, PageBoxInfo)>,
    reveal: RevealState,
    work: InspectWork,
    /// Per-pane `(tab, page, preview_ready, override_gen)` populated by `collect_page_overrides` (at most 2 entries; Astra S1).
    pane_previews: Vec<(TabId, u32, bool, u64)>,
    version: u64,
    published_version: u64,
}

impl State {
    fn active_preview_status(&self) -> (bool, u64) {
        let Some(tab) = self.tab else { return (true, 0) };
        self.pane_previews
            .iter()
            .find(|(t, p, _, _)| *t == tab && *p == self.page)
            .map_or((true, 0), |&(_, _, ready, ov_gen)| (ready, ov_gen))
    }
}

/// Thread-safe Crop / Uncrop UI controller owned by `TextEditor` (0 extra bytes in `Tools`/`Inner`).
pub struct PageBoxUi {
    state: Mutex<State>,
    latest_gen: Arc<AtomicU64>,
    thumbs: Arc<Thumbnails>,
    /// Single packed atomic `(protected_panel_seq << 1) | u64::from(last_panel_protected)` updated under `self.lock()`
    /// inside `panel_crop_snapshot()` and read in one `Acquire` load (zero torn reads — Astra Round 4 B1).
    panel_stamp: AtomicU64,
    #[cfg(test)]
    inspect_runs: Arc<AtomicU64>,
}

impl Default for PageBoxUi {
    fn default() -> Self {
        Self::with_thumbnails(Thumbnails::new())
    }
}

impl PageBoxUi {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_thumbnails(thumbs: Arc<Thumbnails>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            latest_gen: Arc::new(AtomicU64::new(0)),
            thumbs,
            panel_stamp: AtomicU64::new(0),
            #[cfg(test)]
            inspect_runs: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Atomically updates the packed `(protected, seq)` panel stamp while `self.lock()` is held (Astra Round 4 B1).
    fn record_panel_snapshot_locked(&self, protected: bool) {
        let cur = self.panel_stamp.load(Ordering::Relaxed);
        let seq = cur >> 1;
        let next = if protected { (seq.wrapping_add(1) << 1) | 1 } else { seq << 1 };
        self.panel_stamp.store(next, Ordering::Release);
    }

    #[must_use]
    pub fn panel_protection_stamp(&self) -> (bool, u64) {
        let packed = self.panel_stamp.load(Ordering::Acquire);
        ((packed & 1) != 0, packed >> 1)
    }

    /// Releases any active live-reveal backdrop immediately (called on shutdown or tool exit).
    pub fn clear_reveal(&self) {
        let mut st = self.lock();
        if st.reveal.thumb_key.take().is_some() {
            st.version = st.version.wrapping_add(1);
        }
        drop(st);
        self.thumbs.set_reveal(None);
    }

    /// Suppresses live-reveal prefetch under OS memory pressure until the user re-enters Crop, switches page/tab,
    /// or makes a new crop edit (Astra Round 1 S4).
    pub fn on_memory_pressure(&self) {
        let mut st = self.lock();
        st.reveal.suppressed_by_pressure = true;
        if st.reveal.thumb_key.take().is_some() {
            st.version = st.version.wrapping_add(1);
        }
        drop(st);
        self.thumbs.set_reveal(None);
    }

    /// Atomically reads all document-derived Crop panel fields AND their protection flag under ONE lock,
    /// recording the protection stamp before releasing the lock so reconciliation cannot interleave between
    /// checking protection and reading orientation/paper/clipping (Astra Round 3 B1).
    #[must_use]
    pub fn panel_crop_snapshot(&self) -> (bool, StandardOrientation, Option<IsoPaperSize>) {
        let st = self.lock();
        let protected = st.active && st.protected_tab;
        self.record_panel_snapshot_locked(protected);
        let clipped = st.loaded.as_ref().is_some_and(|l| l.info.has_clipped_content);
        let orientation = st
            .loaded
            .as_ref()
            .map_or(StandardOrientation::Portrait, |l| displayed_orientation(&l.info, l.extra_turns));
        let paper = st.loaded.as_ref().and_then(|l| {
            let [w, h] = displayed_size_pt(&l.info, l.extra_turns);
            IsoPaperSize::match_size_pt(w, h)
        });
        (clipped, orientation, paper)
    }

    /// Whether the active Crop page belongs to a protected document (used to redact agent-facing QA reports — Astra B1).
    #[must_use]
    pub fn is_protected_tab(&self) -> bool {
        let st = self.lock();
        st.active && st.protected_tab
    }

    /// Displayed orientation of the active page (`Portrait` default when unloaded or square).
    #[must_use]
    pub fn active_orientation(&self) -> StandardOrientation {
        let st = self.lock();
        st.loaded
            .as_ref()
            .map_or(StandardOrientation::Portrait, |l| displayed_orientation(&l.info, l.extra_turns))
    }

    /// Active predefined ISO paper size (`A5`/`A4`/`A3`) when the displayed page matches within 1.5 pt.
    #[must_use]
    pub fn active_paper(&self) -> Option<IsoPaperSize> {
        let st = self.lock();
        let l = st.loaded.as_ref()?;
        let [w, h] = displayed_size_pt(&l.info, l.extra_turns);
        IsoPaperSize::match_size_pt(w, h)
    }

    /// Resolves the canonical `--preset` argument for a sidebar Crop button (`Portrait`, `Landscape`, `A5`, `A4`, `A3`),
    /// verifying that `expected_tab` (when provided) matches the loaded Crop tab so a concurrent tab switch cannot
    /// apply Tab A's resolved paper size/orientation onto Tab B (Astra Round 1 S8).
    #[must_use]
    pub fn preset_for_action(&self, expected_tab: Option<TabId>, action: crate::menus::CropAction) -> Option<&'static str> {
        let st = self.lock();
        if let Some(exp) = expected_tab
            && st.tab.is_some()
            && st.tab != Some(exp)
        {
            return None;
        }
        let orientation = st
            .loaded
            .as_ref()
            .map_or(StandardOrientation::Portrait, |l| displayed_orientation(&l.info, l.extra_turns));
        let paper = st.loaded.as_ref().and_then(|l| {
            let [w, h] = displayed_size_pt(&l.info, l.extra_turns);
            IsoPaperSize::match_size_pt(w, h)
        });
        let landscape = orientation == StandardOrientation::Landscape;
        Some(match action {
            crate::menus::CropAction::Portrait => match paper {
                Some(IsoPaperSize::A5) => "a5-portrait",
                Some(IsoPaperSize::A4) => "a4-portrait",
                Some(IsoPaperSize::A3) => "a3-portrait",
                None => "portrait",
            },
            crate::menus::CropAction::Landscape => match paper {
                Some(IsoPaperSize::A5) => "a5-landscape",
                Some(IsoPaperSize::A4) => "a4-landscape",
                Some(IsoPaperSize::A3) => "a3-landscape",
                None => "landscape",
            },
            crate::menus::CropAction::SizeA5 => {
                if landscape {
                    "a5-landscape"
                } else {
                    "a5-portrait"
                }
            }
            crate::menus::CropAction::SizeA4 => {
                if landscape {
                    "a4-landscape"
                } else {
                    "a4-portrait"
                }
            }
            crate::menus::CropAction::SizeA3 => {
                if landscape {
                    "a3-landscape"
                } else {
                    "a3-portrait"
                }
            }
            _ => return None,
        })
    }

    /// Returns `(tab, position, reveal_box, extra_turns)` when an unprotected active Crop page has hidden content to reveal live.
    #[must_use]
    pub(crate) fn reveal_request(&self) -> Option<(TabId, u32, [f32; 4], u8)> {
        let st = self.lock();
        if !st.active || st.protected_tab || st.reveal.suppressed_by_pressure {
            return None;
        }
        let tab = st.tab?;
        let loaded = st.loaded.as_ref()?;
        let reveal_box = loaded.reveal_box?;
        Some((tab, st.page, reveal_box, loaded.extra_turns))
    }

    /// Registers or clears the sandboxed `Thumbnails` render request for the active Crop live-reveal backdrop.
    /// Returns `true` if a new render was queued and the reading engine should be woken.
    pub(crate) fn sync_reveal_thumb(&self, want: Option<ThumbWant>) -> bool {
        let next_key = want.as_ref().map(|w| w.key.clone());
        {
            let mut st = self.lock();
            if st.reveal.thumb_key != next_key {
                st.reveal.thumb_key = next_key;
                st.version = st.version.wrapping_add(1);
            }
        }
        self.thumbs.set_reveal(want)
    }

    /// Returns `[width_u32_le, height_u32_le, ...bgra]` strictly for the currently active unprotected Crop reveal image.
    /// Rejects protected tabs, inactive Crop mode, and any `image_id` not matching the active reveal key.
    #[must_use]
    pub(crate) fn reveal_image_bytes(&self, image_id: u64) -> Option<Vec<u8>> {
        if image_id == 0 {
            return None;
        }
        let key = {
            let st = self.lock();
            if !st.active || st.protected_tab {
                return None;
            }
            st.reveal.thumb_key.clone()?
        };
        let pixels = self.thumbs.get(&key)?;
        if pixels.image_id != image_id || pixels.width == 0 || pixels.height == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(8 + pixels.bgra.len());
        out.extend_from_slice(&pixels.width.to_le_bytes());
        out.extend_from_slice(&pixels.height.to_le_bytes());
        out.extend_from_slice(&pixels.bgra);
        Some(out)
    }

    /// Evaluates a Rust-decided magnetic snap query for interactive Crop handle resize or interior shift
    /// (`"resize:<handle>:<sx>,<sy>,<sw>,<sh>:<dx>,<dy>:<tol>"` or `"shift:<bx>,<by>,<bw>,<bh>:<dx>,<dy>:<tol>"`),
    /// returning compact JSON bytes for Swift to draw without duplicating any policy or wording (Astra B3 + S5 + S6).
    #[must_use]
    pub(crate) fn snap_query(&self, query: &str) -> Option<Vec<u8>> {
        let (info, frame, extra_turns) = {
            let st = self.lock();
            if !st.active {
                return None;
            }
            let loaded = st.loaded.as_ref()?;
            (loaded.info, loaded.frame, loaded.extra_turns)
        };
        let content_shown = info
            .content_bounds
            .and_then(|c| pdf_rect_to_shown_unclamped(frame, PdfRect::new(c[0], c[1], c[2], c[3])));
        let parts: Vec<&str> = query.split(':').collect();
        let result = match parts.as_slice() {
            ["resize", h_str, rect_csv, delta_csv, tol_str] => {
                let handle_idx: u8 = h_str.parse().ok()?;
                let nums: Vec<f32> = rect_csv.split(',').filter_map(|s| s.parse::<f32>().ok()).collect();
                let d: Vec<f32> = delta_csv.split(',').filter_map(|s| s.parse::<f32>().ok()).collect();
                let tol: f32 = tol_str.parse().ok()?;
                if nums.len() != 4 || d.len() != 2 || nums.iter().chain(d.iter()).any(|v| !v.is_finite()) || !tol.is_finite() {
                    return None;
                }
                recto_core::page_box::snap_crop_resize(
                    &info,
                    extra_turns,
                    [nums[0], nums[1], nums[2], nums[3]],
                    [d[0], d[1]],
                    content_shown,
                    handle_idx,
                    tol,
                )
            }
            ["shift", base_csv, delta_csv, tol_str] => {
                let b: Vec<f32> = base_csv.split(',').filter_map(|s| s.parse::<f32>().ok()).collect();
                let d: Vec<f32> = delta_csv.split(',').filter_map(|s| s.parse::<f32>().ok()).collect();
                let tol: f32 = tol_str.parse().ok()?;
                if b.len() != 4 || d.len() != 2 || b.iter().chain(d.iter()).any(|v| !v.is_finite()) || !tol.is_finite() {
                    return None;
                }
                recto_core::page_box::snap_crop_shift(&info, extra_turns, [b[0], b[1], b[2], b[3]], content_shown, [d[0], d[1]], tol)
            }
            _ => return None,
        };
        serde_json::to_vec(&serde_json::json!({
            "rect": result.rect,
            "delta": result.delta,
            "guide_x": result.guide_x,
            "guide_y": result.guide_y,
            "badge": result.badge,
        }))
        .ok()
    }

    #[cfg(test)]
    #[must_use]
    pub fn inspect_count(&self) -> u64 {
        self.inspect_runs.load(Ordering::Acquire)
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
        st.work.worker_running || st.work.loading_gen.is_some()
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

    /// Records per-pane `(tab, page, preview_ready, override_gen)` from `collect_page_overrides` so Swift releases
    /// post-drag crop holds strictly on the matching replacement generation regardless of reconcile order (Astra S1).
    pub fn set_pane_preview_statuses(&self, statuses: Vec<(TabId, u32, bool, u64)>) -> bool {
        let mut st = self.lock();
        if st.pane_previews != statuses {
            let old = st.active_preview_status();
            st.pane_previews = statuses;
            let new = st.active_preview_status();
            if st.active && old != new {
                st.version = st.version.wrapping_add(1);
                return true;
            }
        }
        false
    }

    /// Builds the Rust-decided [`CropOverlay`] for `TextEditorOverlay` JSON (`None` when Crop tool is off).
    #[must_use]
    pub fn overlay(&self) -> Option<CropOverlay> {
        let st = self.lock();
        if !st.active {
            return None;
        }
        let tab_id = st.tab.map_or(0, |t| t.0);
        let (preview_ready, override_gen) = st.active_preview_status();
        let reveal_key = (!st.protected_tab && !st.reveal.suppressed_by_pressure)
            .then(|| st.reveal.thumb_key.clone())
            .flatten();
        let Some(ref loaded) = st.loaded else {
            return Some(CropOverlay {
                active: true,
                tab_id,
                page: st.page,
                protected_tab: st.protected_tab,
                loading: st.work.loading_gen.is_some(),
                preview: CropPreviewStatus {
                    preview_ready,
                    override_gen,
                    tiles_covered: true,
                    reveal_rect: None,
                    reveal_image_id: 0,
                    snap_sizes: Vec::new(),
                    is_landscape: false,
                    active_paper: None,
                },
                apply_all: st.apply_all,
                has_box_edit: false,
                has_clipped_content: false,
                visible_rect: [0.0, 0.0, 0.0, 0.0],
                content_rect: None,
                pdf_visible_box: [0.0, 0.0, 0.0, 0.0],
                summary: if st.work.loading_gen.is_some() {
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
        let reveal_rect = (!st.protected_tab)
            .then_some(loaded.reveal_box)
            .flatten()
            .and_then(|r| pdf_rect_to_shown_unclamped(frame, PdfRect::new(r[0], r[1], r[2], r[3])));
        let snap_sizes = iso_snap_sizes(&loaded.info);
        let is_landscape = displayed_orientation(&loaded.info, loaded.extra_turns) == StandardOrientation::Landscape;
        let [disp_w, disp_h] = displayed_size_pt(&loaded.info, loaded.extra_turns);
        let active_paper = IsoPaperSize::match_size_pt(disp_w, disp_h).map(IsoPaperSize::name);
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
        let protected_tab = st.protected_tab;
        let page = st.page;
        let loading = st.work.loading_gen.is_some();
        let apply_all = st.apply_all;
        let has_box_edit = loaded.has_box_edit;
        let has_clipped_content = loaded.info.has_clipped_content;
        drop(st);
        let reveal_image_id = if reveal_rect.is_some() {
            reveal_key.and_then(|k| self.thumbs.get(&k)).map_or(0, |p| p.image_id)
        } else {
            0
        };
        Some(CropOverlay {
            active: true,
            tab_id,
            page,
            protected_tab,
            loading,
            preview: CropPreviewStatus {
                preview_ready,
                override_gen,
                tiles_covered: true,
                reveal_rect,
                reveal_image_id,
                snap_sizes,
                is_landscape,
                active_paper,
            },
            apply_all,
            has_box_edit,
            has_clipped_content,
            visible_rect,
            content_rect,
            pdf_visible_box: vis,
            summary,
            fit_label,
        })
    }

    /// Builds a [`PageBox`] command for a sidebar button (`"crop.fit_content"`, `"crop.portrait"`, `"crop.landscape"`, `"crop.size_a5"`, `"crop.size_a4"`, `"crop.size_a3"`, `"crop.swap_orientation"`, `"crop.reset"`).
    #[must_use]
    pub fn panel_command(&self, id: &str, selected_pages: Option<String>) -> Option<Command> {
        let preset_override = match id {
            "crop.portrait" => self.preset_for_action(None, crate::menus::CropAction::Portrait),
            "crop.landscape" => self.preset_for_action(None, crate::menus::CropAction::Landscape),
            "crop.size_a5" => self.preset_for_action(None, crate::menus::CropAction::SizeA5),
            "crop.size_a4" => self.preset_for_action(None, crate::menus::CropAction::SizeA4),
            "crop.size_a3" => self.preset_for_action(None, crate::menus::CropAction::SizeA3),
            _ => None,
        };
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
            preset: None,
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
            "crop.portrait" | "crop.landscape" | "crop.size_a5" | "crop.size_a4" | "crop.size_a3" => {
                cmd.preset = Some(preset_override?.to_string());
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
        if (x1 - x0) < recto_core::blank::MIN_PAGE_PT || (y1 - y0) < recto_core::blank::MIN_PAGE_PT {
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
                preset: None,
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
                preset: None,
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
                let extra_rects: Vec<[f32; 4]> = edits_opt
                    .map(|edits| {
                        recto_session::edit::text::staged_replacements_for_position(edits, pos)
                            .into_iter()
                            .filter_map(|r| {
                                r.added_rect.map(|rt| {
                                    let pr = recto_core::text_edit::tenths_to_rect(rt);
                                    [pr.x0, pr.y0, pr.x1, pr.y1]
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // Combine staged slot quarter-turns with the tab's view_rotation so displayed orientation,
                // snap edge names, and reveal bitmap orientation match `model.rs` (Astra Round 2 S2).
                let view_turns = rec.view_rotation % 4;
                let (source_path, source_stamp, source_page, blank_size, use_own_pw, extra_turns) = match edits_opt {
                    None => (Some(own_path), own_stamp, pos, None, true, view_turns),
                    Some(edits) => {
                        let slot = edits.slots().get(pos as usize).copied()?;
                        let turns = slot.quarter_turns.wrapping_add(view_turns) & 3;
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
                    extra_rects,
                })
            });
            (true, target)
        });

        let (spawn_worker, notify, need_reconcile) = self.apply_sync(active, target);
        if need_reconcile {
            core_queue.push(crate::queue::CoreCall::Reconcile);
        }
        if spawn_worker {
            let ui = Arc::clone(self);
            let keys = Arc::clone(keys);
            let queue = Arc::clone(core_queue);
            let cancel_gen = Arc::clone(&self.latest_gen);
            #[cfg(test)]
            let inspect_runs = Arc::clone(&self.inspect_runs);
            let spawned = std::thread::Builder::new()
                .name("recto-box-inspect".into())
                .stack_size(2 * 1024 * 1024)
                .spawn(move || {
                    while let Some((generation, target)) = ui.take_pending() {
                        if cancel_gen.load(Ordering::Acquire) != generation {
                            continue;
                        }
                        #[cfg(test)]
                        inspect_runs.fetch_add(1, Ordering::Release);
                        let base_key = target.base_key();
                        let loaded = inspect_target_off_thread(&target, &keys);
                        if ui.finish_inspect(generation, base_key, loaded) {
                            queue.push(crate::queue::CoreCall::Reconcile);
                        }
                    }
                });
            if spawned.is_err() {
                self.fail_spawn();
            }
        }
        notify
    }

    fn apply_sync(&self, active: bool, target: Option<CropTarget>) -> (bool, bool, bool) {
        let mut st = self.lock();
        let was_active = st.active;
        let mut changed = was_active != active;
        st.active = active;
        if active && !was_active {
            st.reveal.suppressed_by_pressure = false;
        }
        if !active {
            let mut drop_reveal = false;
            let had_reveal_box = st.loaded.as_ref().and_then(|l| l.reveal_box).is_some();
            st.reveal.suppressed_by_pressure = false;
            if st.loaded.is_some()
                || st.loaded_key.is_some()
                || st.base_cache.is_some()
                || st.reveal.thumb_key.is_some()
                || st.work.loading_gen.is_some()
                || st.work.pending.is_some()
            {
                st.loaded = None;
                st.loaded_key = None;
                st.base_cache = None;
                drop_reveal = st.reveal.thumb_key.take().is_some();
                st.work.loading_gen = None;
                st.work.pending = None;
                st.tab = None;
                st.page = 0;
                self.latest_gen.fetch_add(1, Ordering::Release);
                changed = true;
            }
            let notify = finalize(&mut st, changed);
            drop(st);
            if drop_reveal {
                self.thumbs.set_reveal(None);
            }
            return (false, notify, drop_reveal || had_reveal_box);
        }
        let Some(target) = target else {
            // Clear every field unconditionally (never short-circuit `take()` chains — Astra S8).
            let had_reveal_box = st.loaded.as_ref().and_then(|l| l.reveal_box).is_some();
            let had_loaded = st.loaded.take().is_some();
            let had_key = st.loaded_key.take().is_some();
            let had_base = st.base_cache.take().is_some();
            let had_reveal = st.reveal.thumb_key.take().is_some();
            let had_loading = st.work.loading_gen.take().is_some();
            let had_pending = st.work.pending.take().is_some();
            if had_loaded || had_key || had_base || had_reveal || had_loading || had_pending {
                self.latest_gen.fetch_add(1, Ordering::Release);
                changed = true;
            }
            let notify = finalize(&mut st, changed);
            drop(st);
            if had_reveal {
                self.thumbs.set_reveal(None);
            }
            return (false, notify, had_reveal || had_reveal_box);
        };
        if st.tab != Some(target.tab) || st.page != target.position || st.protected_tab != target.protected_tab {
            st.tab = Some(target.tab);
            st.page = target.position;
            st.protected_tab = target.protected_tab;
            st.reveal.suppressed_by_pressure = false;
            changed = true;
        }
        let key = target.key();
        if st.loaded_key.as_ref() == Some(&key) {
            return (false, finalize(&mut st, changed), false);
        }
        // Any target change (page/tab/box edit/rotation) lifts memory-pressure reveal suppression.
        st.reveal.suppressed_by_pressure = false;
        st.loaded_key = Some(key.clone());
        let prev_reveal_id = st.loaded.as_ref().and_then(|l| l.reveal_box.map(|b| (b, l.extra_turns)));
        // Fast path: when only `box_edit` or `extra_turns` changed on the same source page, apply the edit in-memory
        // in <1 µs without re-opening the PDF or re-walking its content streams (Rule 1).
        if target.blank_size.is_none()
            && let Some((cached_key, cached_base)) = st.base_cache.as_ref()
            && *cached_key == key.base
        {
            let next_loaded = loaded_crop_from_base(*cached_base, target.box_edit, target.extra_turns, target.protected_tab);
            let next_reveal_id = next_loaded.reveal_box.map(|b| (b, next_loaded.extra_turns));
            let reveal_changed = prev_reveal_id != next_reveal_id;
            // Invalidate any stale/differently-rotated reveal image BEFORE publishing the new geometry (Astra S2).
            let drop_reveal = reveal_changed && st.reveal.thumb_key.take().is_some();
            st.loaded = Some(next_loaded);
            st.work.loading_gen = None;
            st.work.pending = None;
            self.latest_gen.fetch_add(1, Ordering::Release);
            let notify = finalize(&mut st, true);
            drop(st);
            if drop_reveal {
                self.thumbs.set_reveal(None);
            }
            return (false, notify, reveal_changed);
        }
        st.loaded = None;
        if let Some([w, h]) = target.blank_size {
            let mut base_info = PageBoxInfo {
                media_box: [0.0, 0.0, w, h],
                crop_box: None,
                visible_box: [0.0, 0.0, w, h],
                content_bounds: None,
                has_clipped_content: false,
                has_crop: false,
                rotate_deg: 0,
                user_unit: 1.0,
                complete: true,
            };
            // Include staged added text boxes on blank pages so clipped content is detected identically (Astra S8).
            if !target.extra_rects.is_empty() {
                recto_core::page_box::expand_bounds_with_boxes(&mut base_info, &target.extra_rects);
            }
            let next_loaded = loaded_crop_from_base(base_info, target.box_edit, target.extra_turns, target.protected_tab);
            let next_reveal_id = next_loaded.reveal_box.map(|b| (b, next_loaded.extra_turns));
            let reveal_changed = prev_reveal_id != next_reveal_id;
            let drop_reveal = reveal_changed && st.reveal.thumb_key.take().is_some();
            st.loaded = Some(next_loaded);
            st.work.loading_gen = None;
            st.work.pending = None;
            let notify = finalize(&mut st, true);
            drop(st);
            if drop_reveal {
                self.thumbs.set_reveal(None);
            }
            return (false, notify, reveal_changed);
        }
        let drop_reveal = st.reveal.thumb_key.take().is_some();
        st.work.next_gen = st.work.next_gen.wrapping_add(1);
        let generation = st.work.next_gen;
        self.latest_gen.store(generation, Ordering::Release);
        st.work.loading_gen = Some(generation);
        st.work.pending = Some((generation, target));
        let spawn = if st.work.worker_running {
            false
        } else {
            st.work.worker_running = true;
            true
        };
        let notify = finalize(&mut st, true);
        drop(st);
        if drop_reveal {
            self.thumbs.set_reveal(None);
        }
        (spawn, notify, false)
    }

    fn take_pending(&self) -> Option<(u64, CropTarget)> {
        let mut st = self.lock();
        match st.work.pending.take() {
            Some(item) => Some(item),
            None => {
                st.work.worker_running = false;
                None
            }
        }
    }

    fn fail_spawn(&self) {
        let mut st = self.lock();
        st.work.worker_running = false;
        st.work.pending = None;
        st.loaded_key = None;
        if st.work.loading_gen.take().is_some() {
            st.version = st.version.wrapping_add(1);
        }
    }

    fn finish_inspect(&self, generation: u64, base_key: BaseCropKey, result: Option<(PageBoxInfo, LoadedCrop)>) -> bool {
        let mut st = self.lock();
        if st.work.loading_gen != Some(generation) {
            return false;
        }
        st.work.loading_gen = None;
        match result {
            Some((base_info, loaded)) => {
                st.base_cache = Some((base_key, base_info));
                st.loaded = Some(loaded);
            }
            None => {
                // Keep `loaded_key` set on failure so unchanged unreadable/complex pages do not trigger an
                // automatic infinite retry loop on every reconcile; any target change or tool re-entry retries (Astra S8).
                st.base_cache = None;
                st.loaded = None;
            }
        }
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

/// Computes Rust-decided ISO snap sizes (`A5`, `A4`, `A3`) in shown page-layer local coordinates,
/// accounting for `/UserUnit` and skipping any size outside valid PDF page bounds.
fn iso_snap_sizes(info: &PageBoxInfo) -> Vec<CropSnapSize> {
    let unit = if info.user_unit.is_finite() && info.user_unit > 0.0 {
        info.user_unit
    } else {
        1.0
    };
    IsoPaperSize::ALL
        .iter()
        .filter_map(|size| {
            let [s, l] = size.size_pt();
            let short_shown = s / unit;
            let long_shown = l / unit;
            if (MIN_PAGE_PT..=MAX_PAGE_PT).contains(&short_shown) && (MIN_PAGE_PT..=MAX_PAGE_PT).contains(&long_shown) {
                Some(CropSnapSize {
                    label: size.label(),
                    short_shown,
                    long_shown,
                })
            } else {
                None
            }
        })
        .collect()
}

fn loaded_crop_from_base(base_info: PageBoxInfo, box_edit: Option<PageBoxEdit>, extra_turns: u8, protected_tab: bool) -> LoadedCrop {
    let orig_vis = base_info.visible_box;
    let mut info = base_info;
    if let Some(edit) = box_edit {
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
    let frame_vis = if protected_tab { orig_vis } else { info.visible_box };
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
    let reveal_box = (!protected_tab).then(|| compute_reveal_box(&info)).flatten();
    LoadedCrop {
        info,
        frame,
        extra_turns: extra_turns & 3,
        has_box_edit: box_edit.is_some(),
        reveal_box,
    }
}

fn inspect_target_off_thread(target: &CropTarget, keys: &recto_reader::engine::Keyring) -> Option<(PageBoxInfo, LoadedCrop)> {
    let path = target.source_path.as_deref()?;
    let expected = target.source_stamp?;
    let file = recto_platform::document_file::open(path).ok()?;
    let opened = recto_platform::open_file_stamp(&file).ok()?;
    if opened != expected {
        return None;
    }
    let password = if target.use_own_pw { keys.get((opened.device, opened.inode)) } else { None };
    let reader = recto_core::save::open_file_for_save_with_password(file, password.as_deref().map(recto_core::Password::bytes)).ok()?;
    let mut base_info = inspect_page_box(&reader, target.source_page as usize).ok()?;
    if !target.extra_rects.is_empty() {
        recto_core::page_box::expand_bounds_with_boxes(&mut base_info, &target.extra_rects);
    }
    let loaded = loaded_crop_from_base(base_info, target.box_edit, target.extra_turns, target.protected_tab);
    Some((base_info, loaded))
}

/// Builds a [`ThumbWant`] for the active Crop live-reveal backdrop (up to [`MAX_REVEAL_EDGE`] inside the 8 MiB LRU).
#[must_use]
pub(crate) fn reveal_thumb_want(
    tab: TabId,
    path: PathBuf,
    stamp: FileStamp,
    extra_turns: u8,
    paper: recto_reader::paper::PaperKind,
    hidden_version: u64,
) -> ThumbWant {
    ThumbWant {
        tab: tab.0,
        key: ThumbKey {
            tab: tab.0,
            own_file: false,
            path,
            stamp_key: ThumbKey::stamp_key(Some(stamp)),
            source_page: 0,
            extra_turns: extra_turns & 3,
            max_edge: MAX_REVEAL_EDGE,
            paper,
            hidden_version,
        },
        expected_stamp: Some(stamp),
        own_file: false,
        expected_generation: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Failure (Astra Round 4 S5 + B1): `command_from_shown_box` rejects a valid 16-unit-wide page that
    /// `snap_crop_resize` previewed, OR `panel_protection_stamp` observes torn `(protected, seq)` pairs.
    #[test]
    fn narrow_page_box_drag_commits_and_panel_stamp_is_single_atomic() {
        let ui = PageBoxUi::new();
        {
            let mut st = ui.lock();
            st.active = true;
            st.tab = Some(TabId(3));
            st.page = 0;
            st.protected_tab = true;
            let info = PageBoxInfo {
                media_box: [0.0, 0.0, 16.0, 200.0],
                crop_box: None,
                visible_box: [0.0, 0.0, 16.0, 200.0],
                content_bounds: Some([2.0, 20.0, 14.0, 180.0]),
                has_clipped_content: false,
                has_crop: false,
                rotate_deg: 0,
                user_unit: 2.0,
                complete: true,
            };
            st.loaded = Some(loaded_crop_from_base(info, None, 0, true));
        }
        let cmd = ui
            .command_from_shown_rect("0,0,16,180", None, Some((TabId(3), 0)))
            .expect("Round 4 S5: valid 16-unit-wide bottom-edge drag must commit");
        match cmd {
            Command::Edit(recto_agent::commands::Edit::PageBox(pb)) => {
                assert_eq!(pb.r#box.as_deref(), Some("0.00,20.00,16.00,200.00"));
            }
            other => panic!("expected PageBox command, got {other:?}"),
        }

        let _ = ui.panel_crop_snapshot();
        assert_eq!(ui.panel_protection_stamp(), (true, 1));
        ui.lock().protected_tab = false;
        let _ = ui.panel_crop_snapshot();
        assert_eq!(ui.panel_protection_stamp(), (false, 1));
    }
}
