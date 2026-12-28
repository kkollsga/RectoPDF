//! **Sidebar Page Editor state, selection model, drag/drop math, context menu & thumbnail coordination**
//! (Edit Mode M2, owner 2026-12-27; AGENTS.md Rules 1, 2, 4, 7).
//!
//! All decision logic lives here in Rust and is unit-tested without launching the app:
//! - **Contents | Pages** sidebar tab switching (auto-switching to Pages & revealing a hidden sidebar when
//!   entering Edit Mode, restoring the prior sidebar tab & visibility on exit; outline-less PDFs default to Pages).
//! - **Compact run-based multi-selection** (`Vec<(u32, u32)>` of 0-based `(start, len)` runs so even `Select All`
//!   on a 200,000-page PDF takes O(1) memory).
//! - **PowerPoint-style always-on copy** (`⌘C` with thumbnail focus copies selected edited page(s) in BOTH reading
//!   mode and Edit Mode without hijacking text, image, or text-field copy).
//! - **Atomic drag-and-drop gap math** (`dest = gap - count(s in S where s < gap)`, no-op emits nothing).
//! - **PDF drop onto gap** (`page insert`) vs outside gap (existing `open`).
//! - **Virtualized thumbnail fetch** (`MAX_THUMB_FETCH = 64` per call) backed by `recto_reader::thumbnails::Thumbnails`
//!   (≤ 8 MiB app-wide byte-accounted LRU, 0 idle threads/handles, 0 disk files, ≤ 4 KiB cold tab unchanged).

use crate::menus::MenuEntry;
pub(crate) use crate::page_editor_ops::{
    PendingDialogRequest, ack_dialog, clamp_runs, clear_dialog, count_before_gap, crop_apply_all, extract_command, insert_image_command, is_page_grid,
    peek_dialog, range_run, request_dialog, request_place_box, runs_contains, runs_count, runs_first, runs_format, runs_insert, runs_last_end, runs_remove,
    set_page_overrides, take_place_box_request, toggle_crop_apply_all, transfer_command,
};
use recto_agent::commands::edit_pages::{PageBlank, PageCopy, PageDuplicate, PagePaste};
use recto_agent::commands::editing::{PageDelete, PageInsert, PageMove, PageRotate};
use recto_agent::commands::image_page::PageInsertImage;
use recto_agent::commands::linking::Goto;
use recto_agent::{Command, TabRef};
use recto_platform::FileStamp;
use recto_reader::PaperKind;
use recto_reader::thumbnails::{MAX_THUMBNAIL_EDGE, MIN_THUMBNAIL_EDGE, ThumbKey, ThumbStats, ThumbWant, Thumbnails};
use recto_reader::tiles::PageMap;
use recto_session::TabId;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// Maximum visible thumbnail rows fetched in one UI call (covers every adaptive Grid viewport up to
/// `(8 MiB / (16*16*8)) - 1 = 4095` entries at `MIN_THUMBNAIL_EDGE = 16`, while per-batch render queue
/// remains strictly capped at `MAX_DESIRED_THUMBS = 32` and ≤ 8 MiB double-charged cache — Astra M5 R6 #1).
pub const MAX_THUMB_FETCH: u32 = 4095;
/// Number of prefetch thumbnails queued ahead/behind the visible window.
const PREFETCH_EXTRA: u32 = 6;
/// Maximum raw PDF bytes offered to the system pasteboard for cross-app paste (matches M1's 32 MiB cap).
pub const MAX_PASTEBOARD_PDF_BYTES: u64 = recto_agent::page_clipboard::MAX_CLIPBOARD_PACKAGE_BYTES;

/// Which list the active tab shows in the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarTab {
    #[default]
    Contents,
    Pages,
}

/// Which sidebar page operations are currently enabled (grouped to keep view models compact).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageEditorCaps {
    pub can_edit: bool,
    pub can_copy: bool,
    pub can_paste: bool,
    pub can_delete: bool,
    pub can_move_up: bool,
    pub can_move_down: bool,
    pub thumbs_visible: bool,
}

/// Rust-decided sidebar layout metrics for the active tab's Contents vs Pages sub-view (SF12: zero policy in FFI/Swift).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SidebarLayout {
    pub tab_row: f64,
    pub contents_row: f64,
    pub contents_height: f64,
    pub tabs_scroll: bool,
    pub note_height: f64,
    pub mode_bar_height: f64,
    pub showing_pages: bool,
    pub toc_shown: bool,
    pub find_block: f64,
    pub find_list: f64,
    pub find_row: f64,
    pub find_field: f64,
    pub find_status: f64,
}

/// Height of the compact Contents | Pages pill switch inside the active tab row.
pub const MODE_BAR_HEIGHT: f64 = 26.0;
/// Height of one virtualized sidebar thumbnail row in points.
/// Maximum height of one full-width sidebar page thumbnail row (`390 pt` max card + `28 pt` label/padding = `418 pt` at 480 pt sidebar width).
pub const THUMB_ROW_HEIGHT: f64 = 418.0;

/// **Single source of truth for sidebar Contents vs Pages layout policy** (AGENTS.md Rule 2; Astra M2 SF12).
#[must_use]
pub fn sidebar_layout(room: f64, found: crate::find::Heights, sidebar: &crate::SidebarView, editor: &PageEditorView) -> SidebarLayout {
    let toc_open = sidebar.toc_open;
    let tabs = sidebar.tab_count;
    let showing_pages = editor.pages_tab && editor.page_count > 0 && (toc_open || editor.edit_mode);
    let toc_shown = toc_open && !showing_pages;
    let rows = if showing_pages {
        editor.page_count.saturating_mul(5)
    } else if toc_shown {
        sidebar.contents_count
    } else {
        0
    };
    let note = toc_shown && sidebar.contents_note.is_some();
    let list_room = (room - found.block).max(0.0);
    let show_mode_bar = (toc_open || showing_pages) && editor.page_count > 0;
    let mode_bar_height = if show_mode_bar && list_room >= recto_session::TAB_ROW_HEIGHT + MODE_BAR_HEIGHT {
        MODE_BAR_HEIGHT
    } else {
        0.0
    };
    let available = (list_room - mode_bar_height).max(0.0);
    let mut heights = recto_session::sidebar_heights_with_note(available, tabs, rows, note);
    if showing_pages && tabs > 0 {
        // Respect the exact same 60% maximum as Contents when multiple tabs are open (Astra M2 Round 2 SF12).
        let cap = if tabs > 1 {
            (available * 0.60).min((available - recto_session::TAB_ROW_HEIGHT).max(0.0))
        } else {
            (available - recto_session::TAB_ROW_HEIGHT).max(0.0)
        };
        let natural = f64::from(editor.page_count) * THUMB_ROW_HEIGHT;
        heights.contents = natural.min(cap).max(0.0);
        heights.tabs_scroll = f64::from(tabs) * recto_session::TAB_ROW_HEIGHT + heights.contents > available;
    }
    SidebarLayout {
        tab_row: recto_session::TAB_ROW_HEIGHT,
        contents_row: recto_session::CONTENTS_ROW_HEIGHT,
        contents_height: heights.contents,
        tabs_scroll: heights.tabs_scroll,
        note_height: heights.note,
        mode_bar_height,
        showing_pages,
        toc_shown,
        find_block: found.block,
        find_list: found.list,
        find_row: crate::find::ROW_HEIGHT,
        find_field: crate::find::FIELD_HEIGHT,
        find_status: found.status,
    }
}

/// Rust-decided UI wording for the sidebar page editor & dynamic menu items (AGENTS.md Rule 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageEditorLabels {
    pub undo_title: String,
    pub redo_title: String,
    pub edit_mode_title: String,
    pub contents_tab_title: String,
    pub pages_tab_title: String,
}

impl Default for PageEditorLabels {
    fn default() -> Self {
        Self {
            undo_title: "Undo".into(),
            redo_title: "Redo".into(),
            edit_mode_title: "Edit PDF".into(),
            contents_tab_title: "Contents".into(),
            pages_tab_title: "Pages".into(),
        }
    }
}

/// Compact view model of the sidebar page editor pulled by the host (O(1) size even on 200,000-page PDFs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageEditorView {
    pub pages_tab: bool,
    pub has_outline: bool,
    pub edit_mode: bool,
    pub tab_id: u32,
    pub page_count: u32,
    pub current_page: u32,
    pub active_page: u32,
    pub selected_count: u32,
    pub focused: bool,
    pub caps: PageEditorCaps,
    pub labels: PageEditorLabels,
    pub map_version: u64,
    pub thumb_generation: u64,
    pub version: u64,
}

/// One visible thumbnail row returned by [`PageEditor::thumbs`].
#[derive(Clone, Debug, PartialEq)]
pub struct PageThumbRow {
    pub index: u32,
    pub image_id: u64,
    pub label: String,
    pub aspect_ratio: f32,
    pub selected: bool,
    pub current: bool,
    pub active: bool,
    pub is_blank: bool,
    pub width_px: u32,
    pub height_px: u32,
    pub bgra: Vec<u8>,
}

/// One system pasteboard payload queued after a person's `PageCopy` succeeds (token + PDF bytes; never paths/secrets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageClipboardOffer {
    pub token: String,
    pub pdf_bytes: Vec<u8>,
}

/// Saved sidebar state captured on Edit Mode entry and restored cleanly on Edit Mode exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BeforeEdit {
    sidebar_tab: SidebarTab,
    sidebar_hidden: bool,
}

/// Result of syncing [`PageEditor`] against the latest session snapshot: tells reconcile whether entering or
/// leaving Edit Mode requires revealing or restoring a previously hidden sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncEffect {
    pub set_sidebar_hidden: Option<bool>,
    pub changed: bool,
}

/// Inputs passed from session reconcile into [`PageEditor::sync`].
pub struct SyncInput {
    pub tab: Option<TabId>,
    pub page_count: u32,
    pub current_page: u32,
    pub edit_mode: bool,
    pub can_edit: bool,
    pub has_outline: bool,
    pub sidebar_hidden: bool,
    pub page_grid: bool,
    pub toc_open: bool,
    pub withheld: bool,
    pub hidden_version: u64,
    pub paper: PaperKind,
    pub map: PageMap,
    pub undo_redo_titles: (&'static str, &'static str),
    pub page_labels: Option<Arc<recto_core::Toc>>,
}

#[derive(Default)]
pub(crate) struct SelectionState {
    pub(crate) tab: Option<TabId>,
    pub(crate) page_count: u32,
    pub(crate) current_page: u32,
    pub(crate) active_page: u32,
    anchor_page: u32,
    /// Normalized sorted disjoint 0-based `(start, len)` runs (O(1) even for `Select All` on 200,000 pages).
    pub(crate) selected: Vec<(u32, u32)>,
    focused: bool,
    /// Authoritative post-edit selection waiting to be applied once reconcile publishes the new page count (Astra M2 B9).
    pending_select: Option<(TabId, u32, u32)>,
}

#[derive(Default)]
pub(crate) struct ModeState {
    pub(crate) edit_mode: bool,
    pub(crate) can_edit: bool,
    has_outline: bool,
    sidebar_hidden: bool,
    pub(crate) page_grid: bool,
    toc_open: bool,
    withheld: bool,
    sidebar_tab: SidebarTab,
    user_chose_tab: bool,
    before_edit: Option<BeforeEdit>,
    pub(crate) crop_apply_all: bool,
    /// Pending `Insert -> Text Box` arm request pinned to its originating tab (Astra S9).
    pub(crate) pending_place_box: Option<TabId>,
    pub(crate) pending_dialog: Option<PendingDialogRequest>,
}

#[derive(Default)]
struct ClipboardState {
    person_token: Option<String>,
    pending_offer: Option<PageClipboardOffer>,
}

pub(crate) struct EditorState {
    pub(crate) sel: SelectionState,
    pub(crate) mode: ModeState,
    clip: ClipboardState,
    paper: PaperKind,
    map: PageMap,
    pub(crate) page_overrides: std::collections::BTreeMap<u32, recto_reader::tiles::PageOverride>,
    pub(crate) map_version: u64,
    hidden_version: u64,
    page_labels: Option<Arc<recto_core::Toc>>,
    undo_title: String,
    redo_title: String,
    pub(crate) version: u64,
}

impl Default for EditorState {
    fn default() -> Self {
        Self {
            sel: SelectionState::default(),
            mode: ModeState::default(),
            clip: ClipboardState::default(),
            paper: PaperKind::White,
            map: PageMap::default(),
            page_overrides: std::collections::BTreeMap::new(),
            map_version: 0,
            hidden_version: 0,
            page_labels: None,
            undo_title: "Undo".into(),
            redo_title: "Redo".into(),
            version: 0,
        }
    }
}

/// Thread-safe sidebar page editor controller owned by `Tools`.
pub struct PageEditor {
    thumbs: Arc<Thumbnails>,
    state: Mutex<EditorState>,
}

impl Default for PageEditor {
    fn default() -> Self {
        Self::new(Thumbnails::new())
    }
}

impl PageEditor {
    /// Creates a page editor wired to the shared app-wide [`Thumbnails`] LRU cache.
    #[must_use]
    pub fn new(thumbs: Arc<Thumbnails>) -> Self {
        Self {
            thumbs,
            state: Mutex::new(EditorState::default()),
        }
    }

    /// The shared thumbnail LRU cache & queue (passed into `EngineConfig::thumbnails`).
    #[must_use]
    pub fn thumbnails(&self) -> &Arc<Thumbnails> {
        &self.thumbs
    }

    /// Synchronizes selection, Edit Mode sidebar reveal/restore, labels, and thumbnail cache lifecycle
    /// with the latest session state. Never takes the session lock.
    pub fn sync(&self, input: SyncInput) -> SyncEffect {
        let mut s = self.lock();
        let mut effect = SyncEffect::default();
        let prev_view = build_view(&s, self.thumbs.stats().generation);
        let was_visible = thumbs_visible(&s);

        let tab_changed = s.sel.tab != input.tab;
        let edit_entered = !s.mode.edit_mode && input.edit_mode;
        let edit_left = s.mode.edit_mode && !input.edit_mode;
        let paper_changed = s.paper != input.paper;
        let map_changed = s.map != input.map;
        let newly_withheld = !s.mode.withheld && input.withheld;
        let hidden_changed = s.hidden_version != input.hidden_version;

        if edit_entered {
            s.mode.before_edit = Some(BeforeEdit {
                sidebar_tab: s.mode.sidebar_tab,
                sidebar_hidden: input.sidebar_hidden,
            });
            s.mode.sidebar_tab = SidebarTab::Pages;
            if input.sidebar_hidden {
                effect.set_sidebar_hidden = Some(false);
            }
        } else if edit_left && let Some(prev) = s.mode.before_edit.take() {
            s.mode.sidebar_tab = prev.sidebar_tab;
            if prev.sidebar_hidden != input.sidebar_hidden {
                effect.set_sidebar_hidden = Some(prev.sidebar_hidden);
            }
        }

        let effective_hidden = effect.set_sidebar_hidden.unwrap_or(input.sidebar_hidden);
        let next_current = input.current_page.min(input.page_count.saturating_sub(1));
        let current_changed = s.sel.current_page != next_current;
        s.sel.tab = input.tab;
        s.sel.page_count = input.page_count;
        s.sel.current_page = next_current;
        s.mode.edit_mode = input.edit_mode;
        s.mode.can_edit = input.can_edit;
        s.mode.has_outline = input.has_outline;
        s.mode.sidebar_hidden = effective_hidden;
        s.mode.page_grid = input.page_grid;
        s.mode.toc_open = input.toc_open;
        s.mode.withheld = input.withheld;
        s.hidden_version = input.hidden_version;
        s.paper = input.paper;
        if map_changed {
            s.map = input.map;
            s.map_version = s.map_version.saturating_add(1);
        }
        s.page_labels = input.page_labels;
        s.undo_title.clear();
        s.undo_title.push_str(input.undo_redo_titles.0);
        s.redo_title.clear();
        s.redo_title.push_str(input.undo_redo_titles.1);

        if tab_changed {
            s.page_overrides.clear();
            s.mode.user_chose_tab = false;
            s.sel.focused = false;
            s.sel.pending_select = None;
            if input.page_count > 0 {
                s.sel.active_page = s.sel.current_page;
                s.sel.anchor_page = s.sel.current_page;
                s.sel.selected = vec![(s.sel.current_page, 1)];
            } else {
                s.sel.active_page = 0;
                s.sel.anchor_page = 0;
                s.sel.selected.clear();
            }
            if !s.mode.edit_mode {
                s.mode.sidebar_tab = SidebarTab::Contents;
            }
        }

        // Apply any authoritative post-edit selection (Move/Delete/Duplicate/Blank/Paste/Insert) once the new page count arrives.
        if let Some((ptab, start, count)) = s.sel.pending_select.take()
            && Some(ptab) == s.sel.tab
            && input.page_count > 0
            && count > 0
        {
            let clamped_start = start.min(input.page_count - 1);
            let clamped_len = count.min(input.page_count.saturating_sub(clamped_start)).max(1);
            s.sel.selected = vec![(clamped_start, clamped_len)];
            s.sel.active_page = clamped_start;
            s.sel.anchor_page = clamped_start;
        } else if input.page_count == 0 {
            s.sel.selected.clear();
            s.sel.active_page = 0;
            s.sel.anchor_page = 0;
            s.sel.focused = false;
        } else {
            s.sel.selected = clamp_runs(&s.sel.selected, input.page_count);
            s.sel.active_page = s.sel.active_page.min(input.page_count - 1);
            s.sel.anchor_page = s.sel.anchor_page.min(input.page_count - 1);
            if s.sel.selected.is_empty() || (current_changed && !s.sel.focused && runs_count(&s.sel.selected) <= 1) {
                s.sel.active_page = s.sel.current_page;
                s.sel.anchor_page = s.sel.current_page;
                s.sel.selected = vec![(s.sel.current_page, 1)];
            }
        }

        // Release thumbnail cache immediately (and bump generation even when the sole request is in-flight —
        // Astra M2 Round 2 #5) on tab switch, visibility loss, paper change, withholding, or hidden-highlight change.
        let now_visible = thumbs_visible(&s);
        if tab_changed || newly_withheld || hidden_changed {
            self.thumbs.clear();
        } else if paper_changed {
            // Preserve any new-paper reveal request queued earlier in the same reconcile pass (Astra Round 2 S4).
            self.thumbs.clear_for_paper(input.paper);
        } else if (was_visible && !now_visible) || (!now_visible && self.thumbs.has_activity()) {
            self.thumbs.clear_sidebar();
        }

        let next_view = build_view(&s, self.thumbs.stats().generation);
        if next_view != prev_view {
            s.version = s.version.saturating_add(1);
            effect.changed = true;
        }
        effect
    }

    /// Current compact view model for Swift and QA.
    #[must_use]
    pub fn view(&self) -> PageEditorView {
        let s = self.lock();
        build_view(&s, self.thumbs.stats().generation)
    }

    /// Retires cached and pending thumbnails for tabs not in the app-wide live set `keep` (Astra M2 Round 3 #5).
    pub fn retain_live_tabs(&self, keep: &[u32]) {
        self.thumbs.retain_tabs(keep);
    }

    /// Releases all cached thumbnails immediately (called on memory pressure, tab sleep, or window close).
    pub fn release_thumbnails(&self) {
        self.thumbs.clear();
        let mut s = self.lock();
        s.version = s.version.saturating_add(1);
    }

    /// Current thumbnail cache statistics for QA (`qa state`).
    #[must_use]
    pub fn thumb_stats(&self) -> ThumbStats {
        self.thumbs.stats()
    }

    /// Switches between Contents and Pages in the sidebar.
    pub fn set_sidebar_tab(&self, pages: bool) -> bool {
        let mut s = self.lock();
        let next = if pages { SidebarTab::Pages } else { SidebarTab::Contents };
        s.mode.user_chose_tab = true;
        if s.mode.sidebar_tab == next {
            return false;
        }
        s.mode.sidebar_tab = next;
        if next == SidebarTab::Contents {
            s.sel.focused = false;
            // Clear sidebar thumbnails (bumping sidebar_generation to reject late renders) while preserving
            // any active Crop live-reveal backdrop (Astra Round 1 S3).
            self.thumbs.clear_sidebar();
        }
        s.version = s.version.saturating_add(1);
        true
    }

    /// Reports whether the thumbnail table currently holds keyboard first-responder focus.
    pub fn set_focused(&self, focused: bool) -> bool {
        let mut s = self.lock();
        let effective = focused && s.sel.tab.is_some() && s.mode.sidebar_tab == SidebarTab::Pages && !s.mode.sidebar_hidden;
        if s.sel.focused == effective {
            return false;
        }
        s.sel.focused = effective;
        s.version = s.version.saturating_add(1);
        true
    }

    /// Whether the thumbnail strip currently owns keyboard focus (used to route `⌘C`, `⌘A`, `⌘V` cleanly).
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.lock().sel.focused
    }

    /// Zero-allocation check for whether more than one page is selected in the thumbnail strip (used on the UI thread).
    #[must_use]
    pub fn has_multi_selection(&self) -> bool {
        runs_count(&self.lock().sel.selected) > 1
    }

    /// Handles a thumbnail click (plain, Shift-range, or ⌘-toggle), returning the `goto` command to reveal the page.
    pub fn click(&self, page: u32, shift: bool, cmd: bool) -> Option<Command> {
        let mut s = self.lock();
        let tab = s.sel.tab?;
        if s.sel.page_count == 0 {
            return None;
        }
        let p = page.min(s.sel.page_count - 1);
        if shift {
            let anchor = s.sel.anchor_page.min(s.sel.page_count - 1);
            s.sel.selected = vec![range_run(anchor, p)];
            s.sel.active_page = p;
        } else if cmd {
            if runs_contains(&s.sel.selected, p) {
                if runs_count(&s.sel.selected) > 1 {
                    s.sel.selected = runs_remove(&s.sel.selected, p);
                    if s.sel.active_page == p {
                        s.sel.active_page = runs_first(&s.sel.selected).unwrap_or(0);
                    }
                }
            } else {
                s.sel.selected = runs_insert(&s.sel.selected, p);
                s.sel.active_page = p;
            }
            s.sel.anchor_page = s.sel.active_page;
        } else {
            s.sel.selected = vec![(p, 1)];
            s.sel.active_page = p;
            s.sel.anchor_page = p;
        }
        s.sel.focused = true;
        s.version = s.version.saturating_add(1);
        Some(goto_cmd(tab, s.sel.active_page))
    }

    /// Handles ↑ / ↓ navigation in the focused thumbnail strip (with optional Shift range extension).
    pub fn arrow(&self, delta: i32, shift: bool) -> Option<Command> {
        let mut s = self.lock();
        let tab = s.sel.tab?;
        if s.sel.page_count == 0 {
            return None;
        }
        let next = if delta < 0 {
            s.sel.active_page.saturating_sub(delta.unsigned_abs())
        } else {
            s.sel.active_page.saturating_add(delta as u32).min(s.sel.page_count - 1)
        };
        if shift {
            let anchor = s.sel.anchor_page.min(s.sel.page_count - 1);
            s.sel.selected = vec![range_run(anchor, next)];
            s.sel.active_page = next;
        } else {
            s.sel.selected = vec![(next, 1)];
            s.sel.active_page = next;
            s.sel.anchor_page = next;
        }
        s.version = s.version.saturating_add(1);
        Some(goto_cmd(tab, next))
    }

    /// Selects all pages in the thumbnail strip (`⌘A` when focused) in O(1) memory.
    pub fn select_all(&self) -> bool {
        let mut s = self.lock();
        if s.sel.page_count == 0 || !s.sel.focused {
            return false;
        }
        s.sel.selected = vec![(0, s.sel.page_count)];
        s.version = s.version.saturating_add(1);
        true
    }

    /// Collapses multi-selection down to the single active page (`Escape` when focused).
    pub fn escape(&self) -> bool {
        let mut s = self.lock();
        if s.sel.page_count == 0 || runs_count(&s.sel.selected) <= 1 {
            return false;
        }
        let active = s.sel.active_page.min(s.sel.page_count - 1);
        s.sel.selected = vec![(active, 1)];
        s.sel.anchor_page = active;
        s.version = s.version.saturating_add(1);
        true
    }

    /// Explicitly sets the sidebar selection after an edit lands (stored in `pending_select` too so
    /// the subsequent `reconcile` pass applies it cleanly against the updated `page_count`).
    pub fn select_range_after_insert(&self, tab: TabId, start: u32, count: u32) {
        let mut s = self.lock();
        if count == 0 {
            return;
        }
        s.sel.pending_select = Some((tab, start, count));
        if s.sel.tab != Some(tab) {
            return;
        }
        s.sel.selected = vec![(start, count)];
        s.sel.active_page = start;
        s.sel.anchor_page = start;
        s.version = s.version.saturating_add(1);
    }

    /// Clears the person's page clipboard token and any pending pasteboard offer (called when a non-page copy
    /// or external clipboard change replaces `NSPasteboard` — Astra M2 SF8).
    pub fn clear_person_clipboard(&self) -> bool {
        let mut s = self.lock();
        let had = s.clip.person_token.take().is_some() | s.clip.pending_offer.take().is_some();
        if had {
            s.version = s.version.saturating_add(1);
        }
        had
    }

    /// Whether the person currently has a copied page token stored (independent of Edit Mode).
    #[must_use]
    pub fn has_person_clipboard(&self) -> bool {
        self.lock().clip.person_token.is_some()
    }

    /// Records the person's latest `PageCopy` token (and optional standalone PDF bytes for `NSPasteboard`).
    pub fn note_person_copy(&self, token: String, pdf_bytes: Option<Vec<u8>>) {
        let mut s = self.lock();
        s.clip.person_token = Some(token.clone());
        if let Some(bytes) = pdf_bytes {
            s.clip.pending_offer = Some(PageClipboardOffer { token, pdf_bytes: bytes });
        }
        s.version = s.version.saturating_add(1);
    }

    /// Takes the latest queued system-pasteboard PDF offer for Swift to publish on `NSPasteboard`.
    #[must_use]
    pub fn take_clipboard_offer(&self) -> Option<PageClipboardOffer> {
        self.lock().clip.pending_offer.take()
    }

    /// Formats the active selection for Rotate in Edit Mode (returns `None` if nothing selected).
    #[must_use]
    pub fn selected_pages_spec(&self, tab: TabId) -> Option<String> {
        let s = self.lock();
        if s.sel.tab != Some(tab) || s.sel.selected.is_empty() {
            return None;
        }
        Some(runs_format(&s.sel.selected))
    }

    /// Builds the `PageCopy` command for the selected pages (allowed in BOTH reading mode and Edit Mode!).
    #[must_use]
    pub fn copy_command(&self, explicit_page: Option<u32>) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        let pages = target_spec(&s, explicit_page)?;
        Some(PageCopy { tab: TabRef::Id(tab), pages }.into())
    }

    /// Builds the `PagePaste` command using the person's clipboard token (Edit Mode only — `SPEC.md:87`).
    #[must_use]
    pub fn paste_command(&self, after_page: Option<u32>) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if !s.mode.edit_mode || !s.mode.can_edit {
            return None;
        }
        let token = s.clip.person_token.clone()?;
        let at = after_page
            .unwrap_or(s.sel.active_page)
            .min(s.sel.page_count.saturating_sub(1))
            .saturating_add(2);
        Some(
            PagePaste {
                tab: TabRef::Id(tab),
                from: token,
                at,
            }
            .into(),
        )
    }

    /// Builds the `PageDuplicate` command for the selected pages (Edit Mode only — `SPEC.md:87`).
    #[must_use]
    pub fn duplicate_command(&self, explicit_page: Option<u32>) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if !s.mode.edit_mode || !s.mode.can_edit {
            return None;
        }
        let pages = target_spec(&s, explicit_page)?;
        Some(
            PageDuplicate {
                tab: TabRef::Id(tab),
                pages,
                at: None,
            }
            .into(),
        )
    }

    /// Builds the `PageDelete` command for the selected pages (Edit Mode only — `SPEC.md:87`).
    #[must_use]
    pub fn delete_command(&self, explicit_page: Option<u32>) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if !s.mode.edit_mode || !s.mode.can_edit || !can_delete(&s, explicit_page) {
            return None;
        }
        let pages = target_spec(&s, explicit_page)?;
        Some(PageDelete { tab: TabRef::Id(tab), pages }.into())
    }

    /// Builds the `PageBlank` command inserting a median-size blank page after `after_page` (Edit Mode only).
    #[must_use]
    pub fn blank_command(&self, after_page: Option<u32>) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if !s.mode.edit_mode || !s.mode.can_edit {
            return None;
        }
        let at = after_page
            .unwrap_or(s.sel.active_page)
            .min(s.sel.page_count.saturating_sub(1))
            .saturating_add(2);
        Some(PageBlank { tab: TabRef::Id(tab), at }.into())
    }

    /// Builds the `PageRotate` command for the selected pages (or `explicit_page`), gated on Edit Mode (Astra M2 Round 2 B7).
    #[must_use]
    pub fn rotate_command(&self, explicit_page: Option<u32>, turns: i32) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if !s.mode.edit_mode || !s.mode.can_edit {
            return None;
        }
        let pages = target_spec(&s, explicit_page)?;
        Some(
            PageRotate {
                tab: TabRef::Id(tab),
                pages,
                degrees: turns.saturating_mul(90),
            }
            .into(),
        )
    }

    /// Computes the atomic drag-and-drop `PageMove` command for dropping the current selection onto gap `drop_gap`
    /// (`0..=page_count`), using `dest = drop_gap - count(s in S where s < drop_gap)`.
    /// Returns `None` on a no-op drop or if the originating tab / `map_version` no longer matches (Astra M2 B8).
    #[must_use]
    pub fn drag_move_command_checked(&self, expected_tab: Option<u32>, expected_map_version: Option<u64>, drop_gap: u32) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if expected_tab.is_some_and(|t| t != tab.0) || expected_map_version.is_some_and(|v| v != s.map_version) {
            return None;
        }
        if !s.mode.can_edit || !s.mode.edit_mode || s.sel.selected.is_empty() || s.sel.page_count < 2 {
            return None;
        }
        let gap = drop_gap.min(s.sel.page_count);
        let before = count_before_gap(&s.sel.selected, gap);
        let dest = gap.saturating_sub(before);
        // No-op check: single contiguous run already sitting at `dest`.
        if s.sel.selected.len() == 1 && s.sel.selected[0].0 == dest {
            return None;
        }
        Some(
            PageMove {
                tab: TabRef::Id(tab),
                pages: runs_format(&s.sel.selected),
                to: dest.saturating_add(1),
            }
            .into(),
        )
    }

    /// Convenience wrapper for unit tests calling drag move on the current tab/version.
    #[must_use]
    pub fn drag_move_command(&self, drop_gap: u32) -> Option<Command> {
        self.drag_move_command_checked(None, None, drop_gap)
    }

    /// Builds the Move Up (`delta < 0`) or Move Down (`delta > 0`) `PageMove` command (Edit Mode only),
    /// targeting `explicit_page` when right-clicked outside the current selection (Astra M2 SF6).
    #[must_use]
    pub fn move_step_command(&self, explicit_page: Option<u32>, delta: i32) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if !s.mode.edit_mode || !s.mode.can_edit || s.sel.page_count < 2 {
            return None;
        }
        let target = target_runs(&s, explicit_page)?;
        let dest = if delta < 0 {
            let first = runs_first(&target)?;
            if first == 0 && target.len() == 1 {
                return None;
            }
            first.saturating_sub(1)
        } else {
            let last_end = runs_last_end(&target)?;
            let selected_total = runs_count(&target);
            if last_end >= s.sel.page_count && target.len() == 1 {
                return None;
            }
            let max_dest = s.sel.page_count.saturating_sub(selected_total);
            let gap = last_end.saturating_add(1).min(s.sel.page_count);
            gap.saturating_sub(count_before_gap(&target, gap)).min(max_dest)
        };
        if target.len() == 1 && target[0].0 == dest {
            return None;
        }
        Some(
            PageMove {
                tab: TabRef::Id(tab),
                pages: runs_format(&target),
                to: dest.saturating_add(1),
            }
            .into(),
        )
    }

    /// Builds the `PageInsert` or `PageInsertImage` command for dropping an external PDF/PNG/JPEG file onto gap `drop_gap`.
    #[must_use]
    pub fn drop_pdf_command(&self, path: PathBuf, drop_gap: u32) -> Option<Command> {
        let s = self.lock();
        let tab = s.sel.tab?;
        if !s.mode.can_edit || !s.mode.edit_mode {
            return None;
        }
        let gap = drop_gap.min(s.sel.page_count);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
            return Some(
                PageInsertImage {
                    tab: TabRef::Id(tab),
                    path,
                    at: Some(gap.saturating_add(1)),
                    fit: Some("median".into()),
                }
                .into(),
            );
        }
        Some(
            PageInsert {
                tab: TabRef::Id(tab),
                path,
                at: gap.saturating_add(1),
            }
            .into(),
        )
    }

    /// Rust-decided right-click context menu for thumbnail `page` (0-based).
    #[must_use]
    pub fn context_menu(&self, page: u32) -> Vec<MenuEntry> {
        let s = self.lock();
        if s.sel.tab.is_none() || s.sel.page_count == 0 || page >= s.sel.page_count {
            return Vec::new();
        }
        let multi = runs_contains(&s.sel.selected, page) && runs_count(&s.sel.selected) > 1;
        let copy_title = if multi { "Copy Pages" } else { "Copy Page" };
        let dup_title = if multi { "Duplicate Pages" } else { "Duplicate Page" };
        let del_title = if multi { "Delete Pages" } else { "Delete Page" };
        let mut items = vec![ctx_entry("thumb.copy", copy_title)];
        if s.mode.edit_mode && s.mode.can_edit {
            if s.clip.person_token.is_some() {
                items.push(ctx_entry("thumb.paste", "Paste After"));
            }
            items.push(ctx_entry("thumb.duplicate", dup_title));
            let extract_title = if multi { "Extract Pages…" } else { "Extract Page…" };
            items.push(ctx_entry("thumb.extract", extract_title));
            items.push(ctx_line());
            items.push(ctx_entry("thumb.blank", "Insert Blank Page After"));
            items.push(ctx_line());
            items.push(ctx_entry("thumb.rotate_left", "Rotate Left"));
            items.push(ctx_entry("thumb.rotate_right", "Rotate Right"));
            if can_move_up(&s, Some(page)) {
                items.push(ctx_entry("thumb.move_up", "Move Up"));
            }
            if can_move_down(&s, Some(page)) {
                items.push(ctx_entry("thumb.move_down", "Move Down"));
            }
            if can_delete(&s, Some(page)) {
                items.push(ctx_line());
                items.push(ctx_entry("thumb.delete", del_title));
            }
        } else if s.mode.can_edit {
            items.push(ctx_line());
            items.push(ctx_entry("edit_mode.enter", "Edit PDF"));
        }
        items
    }

    /// Fetches a bounded visible slice of thumbnail rows (`count <= MAX_THUMB_FETCH`) and queues any uncached
    /// visible + prefetch thumbnails in the shared ≤ 8 MiB LRU cache. Returns empty with `wake = false` when
    /// thumbnails are hidden (SF2). Uses `known_size` for validated placeholder aspect ratios (SF10).
    pub fn thumbs(&self, first: u32, count: u32, max_edge: u16, known_size: impl Fn(u32) -> Option<(f32, f32)>) -> (Vec<PageThumbRow>, bool) {
        let s = self.lock();
        if !thumbs_visible(&s) {
            return (Vec::new(), false);
        }
        let Some(tab) = s.sel.tab else {
            return (Vec::new(), false);
        };
        if s.sel.page_count == 0 || first >= s.sel.page_count {
            return (Vec::new(), false);
        }
        let take = count.min(MAX_THUMB_FETCH).min(s.sel.page_count.saturating_sub(first));
        // S21 + Round 2 S1: Reserve the active Crop reveal's accounted bytes, and when a reveal is active adapt
        // thumbnail edge down so ALL visible thumbnails fit cleanly alongside a 768px reveal without starving.
        let reveal_reserved = self.thumbs.reveal_reserved_bytes();
        let available_bytes = self.thumbs.stats().max_bytes.saturating_sub(reveal_reserved);
        let edge = if reveal_reserved > 0 {
            let visible_slots = (take as usize).saturating_add(1).max(1);
            let max_fit_edge = (((available_bytes / visible_slots) / 8) as f64).sqrt().floor() as u16;
            max_edge.min(max_fit_edge.max(MIN_THUMBNAIL_EDGE)).clamp(MIN_THUMBNAIL_EDGE, MAX_THUMBNAIL_EDGE)
        } else {
            max_edge.clamp(MIN_THUMBNAIL_EDGE, MAX_THUMBNAIL_EDGE)
        };
        let worst_entry_bytes = (usize::from(edge) * usize::from(edge) * 4 * 2).max(1);
        let cache_capacity = (available_bytes / worst_entry_bytes).saturating_sub(1).max(1);
        let mut rows = Vec::with_capacity(take as usize);
        let mut cached_visible = 0usize;
        let mut uncached_visible = Vec::new();

        for idx in first..first.saturating_add(take) {
            let (row, want) = build_thumb_row(&s, &self.thumbs, tab.0, idx, edge, known_size(idx));
            let is_blank = row.is_blank;
            let is_cached = !is_blank && row.image_id != 0;
            rows.push(row);
            if is_cached {
                cached_visible += 1;
            } else if !is_blank && let Some(w) = want {
                uncached_visible.push(w);
            }
        }
        let batch_cap = recto_reader::thumbnails::MAX_DESIRED_THUMBS;
        let visible_room = cache_capacity.saturating_sub(cached_visible).min(batch_cap);
        let mut wants: Vec<_> = uncached_visible.into_iter().take(visible_room).collect();
        // Queue bounded overscan prefetch ONLY if the visible working set leaves spare cache & batch capacity.
        let prefetch_cap = cache_capacity.saturating_sub(1);
        let after_start = first.saturating_add(take);
        let after_end = after_start.saturating_add(PREFETCH_EXTRA).min(s.sel.page_count);
        for idx in after_start..after_end {
            if cached_visible + wants.len() >= prefetch_cap || wants.len() >= batch_cap {
                break;
            }
            if let Some(w) = thumb_want_for(&s, tab.0, idx, edge) {
                wants.push(w);
            }
        }
        let before_start = first.saturating_sub(PREFETCH_EXTRA);
        for idx in before_start..first {
            if cached_visible + wants.len() >= prefetch_cap || wants.len() >= batch_cap {
                break;
            }
            if let Some(w) = thumb_want_for(&s, tab.0, idx, edge) {
                wants.push(w);
            }
        }
        let wake = self.thumbs.set_wanted(wants);
        (rows, wake)
    }

    /// Convenience helper for the FFI bridge: fetches visible thumbnail rows using `engine`'s known page sizes
    /// and wakes `engine`'s render thread if any thumbnails were queued.
    #[must_use]
    pub fn thumbs_for_engine(&self, engine: &recto_reader::Engine, first: u32, count: u32, max_edge: u16) -> Vec<PageThumbRow> {
        let (rows, wake) = self.thumbs(first, count, max_edge, |idx| engine.points().page_size_shown(idx));
        if wake {
            recto_reader::thumbnails::wake_engine(engine);
        }
        rows
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, EditorState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Handles keyboard input on the focused thumbnail strip (`"up"`, `"down"`, `"delete"`, `"escape"`).
/// Returns `(optional_command, model_changed)`.
pub(crate) fn handle_thumb_key(editor: &PageEditor, key: &str, shift: bool) -> (Option<Command>, bool) {
    match key {
        "up" => (editor.arrow(-1, shift), true),
        "down" => (editor.arrow(1, shift), true),
        "escape" => (None, editor.escape()),
        "delete" => {
            let v = editor.view();
            if v.edit_mode && v.caps.can_delete {
                (editor.delete_command(None), false)
            } else {
                (None, false)
            }
        }
        _ => (None, false),
    }
}

/// Maps a thumbnail context-menu item id into its `recto-agent` command.
pub(crate) fn handle_thumb_context(editor: &PageEditor, page: u32, id: &str) -> Option<Command> {
    use recto_agent::commands::edit_mode::EditMode;
    use recto_agent::commands::words::OnOff;
    match id {
        "thumb.copy" => editor.copy_command(Some(page)),
        "thumb.paste" => editor.paste_command(Some(page)),
        "thumb.duplicate" => editor.duplicate_command(Some(page)),
        "thumb.blank" => editor.blank_command(Some(page)),
        "thumb.rotate_left" => editor.rotate_command(Some(page), -1),
        "thumb.rotate_right" => editor.rotate_command(Some(page), 1),
        "thumb.move_up" => editor.move_step_command(Some(page), -1),
        "thumb.move_down" => editor.move_step_command(Some(page), 1),
        "thumb.delete" => editor.delete_command(Some(page)),
        "thumb.extract" => {
            request_dialog(editor, "extract", Some(page));
            None
        }
        "edit_mode.enter" => Some(EditMode { set: OnOff::On }.into()),
        _ => None,
    }
}

/// Syncs [`PageEditor`] with the session thread's latest `Facts`, applying Edit Mode sidebar auto-reveal/restore
/// BEFORE `reader_view` is published (Astra M2 SF1) and reading dynamic Undo/Redo labels under one brief session look.
pub(crate) fn sync_from_reconcile(
    editor: &PageEditor,
    facts: &mut crate::Facts,
    paper: PaperKind,
    hidden_version: u64,
    session: &recto_control::host::SessionHost<recto_agent::DrawableLoader>,
    events: &mut Vec<recto_agent::Event>,
) -> bool {
    let reading = facts.reading_pane();
    let tab = reading.map(|p| p.id);
    let page_count = reading.map_or(0, |p| p.pages);
    let current_page = reading.map_or(0, |p| p.page);
    let withheld = reading.is_some_and(|p| p.withheld);
    let map = reading.map_or_else(PageMap::default, |p| p.map.clone());
    let page_labels = reading.and_then(|p| p.toc.clone());
    let has_outline = facts.sidebar.view.contents_count > 0;
    let toc_open = facts.sidebar.view.toc_open;
    let (undo_title, redo_title) = match tab {
        Some(id) => session.with_session(|s| s.lists().get(id).map_or(("Undo", "Redo"), recto_session::edit::multi::undo_redo_labels)),
        None => ("Undo", "Redo"),
    };
    let effect = editor.sync(SyncInput {
        tab,
        page_count,
        current_page,
        edit_mode: facts.reading.edit_mode,
        can_edit: facts.reading.can_rotate,
        has_outline,
        sidebar_hidden: facts.sidebar_hidden,
        page_grid: facts.page_grid,
        toc_open,
        withheld,
        hidden_version,
        paper,
        map,
        undo_redo_titles: (undo_title, redo_title),
        page_labels,
    });
    if let Some(hidden) = effect.set_sidebar_hidden {
        facts.sidebar_hidden = hidden;
        let (was, view) = session.with_session(|s| {
            let was = s.viewing().view();
            let mut view = was;
            view.sidebar_hidden = hidden;
            s.viewing_mut().set_view(view);
            (was, view)
        });
        if view != was {
            events.push(recto_agent::view_changed(view));
        }
    }
    effect.changed
}

fn build_thumb_row(
    s: &EditorState,
    thumbs: &Thumbnails,
    tab: u32,
    index: u32,
    max_edge: u16,
    known_size: Option<(f32, f32)>,
) -> (PageThumbRow, Option<ThumbWant>) {
    let (path, stamp, source_page, extra_turns, own_file) = slot_info_with_overrides(&s.map, &s.page_overrides, index);
    let blank_size = path.as_deref().and_then(recto_core::blank::parse_blank_virtual_path);
    let is_blank = blank_size.is_some();
    let label = page_label(s.page_labels.as_deref(), index);
    let mut aspect_ratio = if let Some([w, h]) = blank_size {
        let (sw, sh) = if extra_turns & 1 == 1 { (h, w) } else { (w, h) };
        (sw / sh).clamp(0.35, 2.8)
    } else if let Some((w, h)) = known_size
        && w.is_finite()
        && h.is_finite()
        && w > 0.0
        && h > 0.0
    {
        (w / h).clamp(0.35, 2.8)
    } else if extra_turns & 1 == 1 {
        792.0 / 612.0
    } else {
        612.0 / 792.0
    };
    let mut image_id = 0;
    let mut width_px = 0;
    let mut height_px = 0;
    let mut bgra = Vec::new();
    let mut want = None;

    // Withheld own pages must never be looked up in the cache or queued for thumbnail rendering (Astra M2 B2).
    let blocked_by_withhold = s.mode.withheld && own_file;
    if !is_blank
        && !blocked_by_withhold
        && let Some(path) = path
    {
        let key = ThumbKey {
            tab,
            own_file,
            path,
            stamp_key: ThumbKey::stamp_key(stamp),
            source_page,
            extra_turns,
            max_edge,
            paper: s.paper,
            hidden_version: s.hidden_version,
        };
        if let Some(pixels) = thumbs.get(&key) {
            image_id = pixels.image_id;
            width_px = pixels.width;
            height_px = pixels.height;
            if height_px > 0 {
                aspect_ratio = (width_px as f32 / height_px as f32).clamp(0.35, 2.8);
            }
            bgra = (*pixels.bgra).clone();
        } else {
            want = Some(ThumbWant {
                tab,
                key,
                expected_stamp: stamp,
                own_file,
                expected_generation: 0,
            });
        }
    }

    let row = PageThumbRow {
        index,
        image_id,
        label,
        aspect_ratio,
        selected: runs_contains(&s.sel.selected, index),
        current: s.sel.current_page == index,
        active: s.sel.active_page == index,
        is_blank,
        width_px,
        height_px,
        bgra,
    };
    (row, want)
}

fn thumb_want_for(s: &EditorState, tab: u32, index: u32, max_edge: u16) -> Option<ThumbWant> {
    let (path, stamp, source_page, extra_turns, own_file) = slot_info_with_overrides(&s.map, &s.page_overrides, index);
    if s.mode.withheld && own_file {
        return None;
    }
    let path = path?;
    if recto_core::blank::parse_blank_virtual_path(&path).is_some() {
        return None;
    }
    Some(ThumbWant {
        tab,
        key: ThumbKey {
            tab,
            own_file,
            path,
            stamp_key: ThumbKey::stamp_key(stamp),
            source_page,
            extra_turns,
            max_edge,
            paper: s.paper,
            hidden_version: s.hidden_version,
        },
        expected_stamp: stamp,
        own_file,
        expected_generation: 0,
    })
}

fn slot_info_with_overrides(
    map: &PageMap,
    overrides: &std::collections::BTreeMap<u32, recto_reader::tiles::PageOverride>,
    position: u32,
) -> (Option<PathBuf>, Option<FileStamp>, u32, u8, bool) {
    if let Some(ov) = overrides.get(&position) {
        let turns = map.turns.as_deref().and_then(|t| t.get(position as usize).copied()).unwrap_or(0) & 3;
        return (Some(ov.path.clone()), ov.expected, ov.source_page, turns, false);
    }
    slot_info(map, position)
}

fn slot_info(map: &PageMap, position: u32) -> (Option<PathBuf>, Option<FileStamp>, u32, u8, bool) {
    let (source_idx, source_page) = match &map.slots {
        None => (0u16, position),
        Some(slots) => match slots.get(position as usize) {
            Some(&pair) => pair,
            None => return (None, None, position, 0, true),
        },
    };
    let path = map.files.get(usize::from(source_idx)).cloned();
    let stamp = if source_idx == 0 {
        map.own
    } else {
        map.expected.get(usize::from(source_idx)).copied().flatten()
    };
    let turns = map.turns.as_deref().and_then(|t| t.get(position as usize).copied()).unwrap_or(0) & 3;
    (path, stamp, source_page, turns, source_idx == 0)
}

fn page_label(toc: Option<&recto_core::Toc>, index: u32) -> String {
    if let Some(toc) = toc
        && let Some(label) = toc.labels.label(index)
        && !label.is_empty()
    {
        return label;
    }
    (index.saturating_add(1)).to_string()
}

fn thumbs_visible(s: &EditorState) -> bool {
    s.sel.tab.is_some()
        && s.sel.page_count > 0
        && (s.mode.page_grid || (!s.mode.sidebar_hidden && s.mode.sidebar_tab == SidebarTab::Pages && (s.mode.toc_open || s.mode.edit_mode)))
}

fn build_view(s: &EditorState, thumb_generation: u64) -> PageEditorView {
    let has_pages = s.sel.tab.is_some() && s.sel.page_count > 0;
    let edit_active = s.mode.edit_mode && s.mode.can_edit;
    PageEditorView {
        pages_tab: s.mode.sidebar_tab == SidebarTab::Pages,
        has_outline: s.mode.has_outline,
        edit_mode: s.mode.edit_mode,
        tab_id: s.sel.tab.map_or(0, |t| t.0),
        page_count: s.sel.page_count,
        current_page: s.sel.current_page,
        active_page: s.sel.active_page,
        selected_count: runs_count(&s.sel.selected),
        focused: s.sel.focused,
        caps: PageEditorCaps {
            can_edit: edit_active,
            can_copy: has_pages && !s.sel.selected.is_empty(),
            can_paste: has_pages && edit_active && s.clip.person_token.is_some(),
            can_delete: edit_active && can_delete(s, None),
            can_move_up: edit_active && can_move_up(s, None),
            can_move_down: edit_active && can_move_down(s, None),
            thumbs_visible: thumbs_visible(s),
        },
        labels: PageEditorLabels {
            undo_title: s.undo_title.clone(),
            redo_title: s.redo_title.clone(),
            edit_mode_title: if s.mode.edit_mode { "Done Editing" } else { "Edit PDF" }.into(),
            contents_tab_title: "Contents".into(),
            pages_tab_title: "Pages".into(),
        },
        map_version: s.map_version,
        thumb_generation,
        version: s.version,
    }
}

fn target_runs(s: &EditorState, explicit_page: Option<u32>) -> Option<Vec<(u32, u32)>> {
    if s.sel.page_count == 0 {
        return None;
    }
    if let Some(p) = explicit_page {
        if p >= s.sel.page_count {
            return None;
        }
        if runs_contains(&s.sel.selected, p) {
            return Some(s.sel.selected.clone());
        }
        return Some(vec![(p, 1)]);
    }
    if s.sel.selected.is_empty() {
        return Some(vec![(s.sel.active_page.min(s.sel.page_count - 1), 1)]);
    }
    Some(s.sel.selected.clone())
}

pub(crate) fn target_spec_for(s: &EditorState, explicit_page: Option<u32>) -> Option<String> {
    target_spec(s, explicit_page)
}

fn target_spec(s: &EditorState, explicit_page: Option<u32>) -> Option<String> {
    target_runs(s, explicit_page).map(|runs| runs_format(&runs))
}

fn can_delete(s: &EditorState, explicit_page: Option<u32>) -> bool {
    if !s.mode.edit_mode || !s.mode.can_edit || s.sel.page_count <= 1 {
        return false;
    }
    let deleting = match explicit_page {
        Some(p) if !runs_contains(&s.sel.selected, p) => 1,
        _ => runs_count(&s.sel.selected).max(1),
    };
    deleting < s.sel.page_count
}

fn can_move_up(s: &EditorState, explicit_page: Option<u32>) -> bool {
    if !s.mode.edit_mode || !s.mode.can_edit || s.sel.page_count <= 1 {
        return false;
    }
    let Some(runs) = target_runs(s, explicit_page) else {
        return false;
    };
    !runs.is_empty() && (runs.len() > 1 || runs_first(&runs).is_some_and(|f| f > 0))
}

fn can_move_down(s: &EditorState, explicit_page: Option<u32>) -> bool {
    if !s.mode.edit_mode || !s.mode.can_edit || s.sel.page_count <= 1 {
        return false;
    }
    let Some(runs) = target_runs(s, explicit_page) else {
        return false;
    };
    !runs.is_empty() && (runs.len() > 1 || runs_last_end(&runs).is_some_and(|e| e < s.sel.page_count))
}

fn goto_cmd(tab: TabId, page: u32) -> Command {
    Goto {
        tab: TabRef::Id(tab),
        page: Some(page.saturating_add(1)),
        label: None,
        within: None,
        entry: None,
        link: false,
        reference: None,
    }
    .into()
}

fn ctx_entry(id: &str, title: &str) -> MenuEntry {
    MenuEntry {
        id: id.into(),
        title: title.into(),
        key: String::new(),
        with_control: false,
        checked: false,
        hidden: false,
        system_action: String::new(),
        parent: String::new(),
    }
}

fn ctx_line() -> MenuEntry {
    ctx_entry("", "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use recto_agent::commands::Edit;

    fn sync_input(tab: u32, pages: u32, current: u32, edit_mode: bool, has_outline: bool, hidden: bool) -> SyncInput {
        SyncInput {
            tab: Some(TabId(tab)),
            page_count: pages,
            current_page: current,
            edit_mode,
            can_edit: true,
            has_outline,
            toc_open: true,
            sidebar_hidden: hidden,
            page_grid: false,
            withheld: false,
            hidden_version: 0,
            paper: PaperKind::White,
            map: PageMap::default(),
            undo_redo_titles: ("Undo", "Redo"),
            page_labels: None,
        }
    }

    /// Failure: entering Edit Mode does not switch Contents -> Pages or reveal a hidden sidebar,
    /// or exiting Edit Mode fails to restore the prior sidebar tab and hidden state.
    #[test]
    fn edit_mode_auto_switches_to_pages_reveals_hidden_sidebar_and_restores_on_exit() {
        let editor = PageEditor::default();
        let e1 = editor.sync(sync_input(1, 10, 0, false, true, true));
        assert_eq!(e1.set_sidebar_hidden, None);
        assert!(!editor.view().pages_tab, "document with outline starts on Contents");

        // Enter Edit Mode while sidebar was hidden on Contents -> reveals sidebar and switches to Pages.
        let e2 = editor.sync(sync_input(1, 10, 0, true, true, true));
        assert_eq!(e2.set_sidebar_hidden, Some(false), "hidden sidebar must reveal on Edit Mode entry");
        assert!(editor.view().pages_tab, "Edit Mode must auto-switch to Pages");

        // Exit Edit Mode -> restores Contents and hides sidebar again.
        let e3 = editor.sync(sync_input(1, 10, 0, false, true, false));
        assert_eq!(e3.set_sidebar_hidden, Some(true), "sidebar hidden state must restore on exit");
        assert!(!editor.view().pages_tab, "Contents tab must restore on exit");
    }

    /// Failure: disjoint drag-and-drop move miscomputes `g - count(s < g)` or emits a move on a no-op drop,
    /// or accepts a stale drag from another tab or `map_version`.
    #[test]
    fn disjoint_drag_move_uses_exact_gap_formula_and_ignores_no_op_drops() {
        let editor = PageEditor::default();
        editor.sync(sync_input(7, 10, 0, true, false, false));
        // Select pages 1 (idx 1) and 4..=5 (idx 3, 4) -> 1-based "2,4-5".
        editor.click(1, false, false);
        editor.click(3, false, true);
        editor.click(4, false, true);
        let view = editor.view();
        // Mismatched tab or stale map_version must be refused (Astra M2 B8).
        assert!(editor.drag_move_command_checked(Some(8), Some(view.map_version), 7).is_none());
        assert!(editor.drag_move_command_checked(Some(7), Some(view.map_version + 1), 7).is_none());
        // Drop onto gap 7 (after 1-based page 7): 3 selected pages are < 7, so dest = 7 - 3 = 4 (1-based 5).
        let cmd = editor.drag_move_command_checked(Some(7), Some(view.map_version), 7).expect("move command");
        assert!(
            matches!(
                cmd,
                Command::Edit(Edit::PageMove(PageMove {
                    tab: TabRef::Id(TabId(7)),
                    ref pages,
                    to: 5,
                })) if pages == "2,4-5"
            ),
            "unexpected move command: {cmd:?}"
        );
        // Contiguous single selection [2, 3] dropped onto gap 2 or 3 or 4 is a no-op -> returns None!
        editor.click(2, false, false);
        editor.click(3, true, false);
        assert!(editor.drag_move_command(2).is_none(), "drop at start of contiguous run is a no-op");
        assert!(editor.drag_move_command(3).is_none(), "drop inside contiguous run is a no-op");
        assert!(editor.drag_move_command(4).is_none(), "drop right after contiguous run is a no-op");
    }

    /// Failure: scrolling main canvas clears sidebar multi-selection or steals thumbnail focus; or Select All
    /// allocates O(page_count) entries on a 200,000-page PDF; or mutating page commands fire outside Edit Mode.
    #[test]
    fn reading_scroll_preserves_multi_selection_select_all_is_o1_and_reading_mode_blocks_mutations() {
        let editor = PageEditor::default();
        editor.sync(sync_input(3, 200_000, 0, false, false, false));
        editor.note_person_copy("clip-tok".into(), None);
        editor.click(5, false, false);
        editor.click(10, false, true);
        assert!(editor.is_focused());
        // Main canvas scrolls to page 50: must update current_page WITHOUT clearing multi-selection or focus!
        editor.sync(sync_input(3, 200_000, 50, false, false, false));
        let v = editor.view();
        assert_eq!(v.current_page, 50);
        assert_eq!(v.selected_count, 2);
        assert!(v.focused);
        // PowerPoint-style copy works even in reading mode (edit_mode == false), while mutating commands are refused (Astra M2 B7).
        assert!(!v.caps.can_paste && !v.caps.can_delete && !v.caps.can_move_up && !v.caps.can_move_down);
        assert!(editor.paste_command(None).is_none());
        assert!(editor.blank_command(None).is_none());
        assert!(editor.duplicate_command(None).is_none());
        assert!(editor.delete_command(None).is_none());
        assert!(editor.move_step_command(None, -1).is_none());
        assert!(editor.move_step_command(None, 1).is_none());
        assert!(editor.rotate_command(Some(0), 1).is_none(), "context rotation must be refused in reading mode");
        let copy = editor.copy_command(None).expect("copy command");
        assert!(
            matches!(
                copy,
                Command::Edit(Edit::PageCopy(PageCopy {
                    tab: TabRef::Id(TabId(3)),
                    ref pages,
                })) if pages == "6,11"
            ),
            "unexpected copy command: {copy:?}"
        );
        // Select All on 200,000 pages stores a single `(0, 200_000)` run.
        assert!(editor.select_all());
        assert_eq!(editor.view().selected_count, 200_000);
        assert_eq!(editor.selected_pages_spec(TabId(3)).as_deref(), Some("1-200000"));
        assert!(editor.escape());
        assert_eq!(editor.view().selected_count, 1);
    }

    /// Failure: right-clicking Move Up/Down on an unselected thumbnail moves the old selection instead of the clicked page.
    #[test]
    fn context_menu_move_targets_unselected_clicked_page() {
        let editor = PageEditor::default();
        editor.sync(sync_input(2, 5, 0, true, false, false));
        editor.click(0, false, false);
        let up = editor.move_step_command(Some(3), -1).expect("move up page 4");
        assert!(
            matches!(
                up,
                Command::Edit(Edit::PageMove(PageMove {
                    tab: TabRef::Id(TabId(2)),
                    ref pages,
                    to: 3,
                })) if pages == "4"
            ),
            "expected clicked page 4 moved to 3, got {up:?}"
        );
        assert!(editor.move_step_command(Some(0), -1).is_none());
        assert!(editor.move_step_command(Some(4), 1).is_none());
    }

    /// Failure: hiding sidebar or switching back to Contents fails to release cached thumbnail memory to 0 bytes,
    /// a withheld own-file tab can read or queue thumbnails from cache, or Pages exceeds the 60% sidebar cap.
    #[test]
    fn switching_to_contents_hiding_sidebar_or_withholding_protects_thumbnail_cache() {
        let thumbs = Thumbnails::new();
        let editor = PageEditor::new(Arc::clone(&thumbs));
        let stamp = FileStamp {
            device: 7,
            inode: 42,
            size: 1234,
            mtime_ns: 99,
        };
        let real_map = PageMap {
            files: vec![PathBuf::from("/a.pdf")],
            own: Some(stamp),
            ..PageMap::default()
        };
        let make_input = |hidden: bool, withheld: bool| SyncInput {
            map: real_map.clone(),
            withheld,
            ..sync_input(1, 5, 0, false, false, hidden)
        };
        editor.sync(make_input(false, false));
        editor.set_sidebar_tab(true);
        assert!(editor.view().pages_tab);
        assert!(editor.view().caps.thumbs_visible);

        let key = ThumbKey {
            tab: 1,
            path: PathBuf::from("/a.pdf"),
            stamp_key: ThumbKey::stamp_key(Some(stamp)),
            source_page: 0,
            extra_turns: 0,
            max_edge: 160,
            paper: PaperKind::White,
            own_file: true,
            hidden_version: 0,
        };
        let insert_dummy = || {
            let generation = thumbs.stats().generation;
            assert!(thumbs.insert(
                key.clone(),
                recto_reader::thumbnails::ThumbPixels {
                    image_id: 0,
                    width: 10,
                    height: 10,
                    bgra: Arc::new(vec![255; 400]),
                },
                generation,
            ));
            assert!(thumbs.stats().used_bytes > 0);
        };

        // Positive lookup first: when NOT withheld, `thumbs()` returns the cached BGRA pixels!
        insert_dummy();
        let (hit_rows, _) = editor.thumbs(0, 1, 160, |_| None);
        assert_eq!(hit_rows[0].bgra.len(), 400, "non-withheld own-file page must hit cache");

        // Switching to Contents clears the cache.
        editor.set_sidebar_tab(false);
        assert_eq!(thumbs.stats().used_bytes, 0, "switching to Contents must release thumbnail cache");

        // Hiding the sidebar while on Pages also clears the cache.
        editor.set_sidebar_tab(true);
        insert_dummy();
        editor.sync(make_input(true, false));
        assert!(!editor.view().caps.thumbs_visible);
        assert_eq!(thumbs.stats().used_bytes, 0, "hiding sidebar must release thumbnail cache");

        // Withheld own-file page must neither read cached bytes nor enqueue renders even with matching map/key (Astra M2 B2).
        editor.sync(make_input(false, true));
        insert_dummy();
        let (rows, wake) = editor.thumbs(0, 1, 160, |_| None);
        assert!(!wake, "withheld own-file page must not enqueue thumbnail renders");
        assert!(rows[0].bgra.is_empty(), "withheld own-file page must not return cached pixels");

        // SF12: with multiple tabs open, Pages strip obeys the 60% maximum height cap.
        editor.sync(make_input(false, false));
        let sb = crate::SidebarView {
            tabs_version: 0,
            tab_count: 3,
            active_index: Some(0),
            contents_count: 0,
            contents_version: 0,
            contents_changed_from: 0,
            contents_removed: 0,
            contents_inserted: 0,
            contents_place_shift: 0,
            contents_current: None,
            toc_open: true,
            edited: false,
            undone_owner_steps: false,
            contents_note: None,
        };
        let no_find = crate::find::Heights {
            block: 0.0,
            status: 0.0,
            list: 0.0,
        };
        let layout = sidebar_layout(600.0, no_find, &sb, &editor.view());
        assert!(layout.showing_pages);
        assert!(
            layout.contents_height <= (600.0 - MODE_BAR_HEIGHT) * 0.60 + 0.01,
            "Pages height {} exceeded 60% cap",
            layout.contents_height
        );
    }
}
