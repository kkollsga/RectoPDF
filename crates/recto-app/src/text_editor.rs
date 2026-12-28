//! **In-place Text Editor compartment (`recto-app::text_editor`, Edit Mode M4).**
//!
//! Owns all live editing policy, state, coordinate transforms, Rust-shaped glyph run geometry,
//! bounded single-slot off-thread block inspection, bounded `PreviewCache` (unprotected tabs only,
//! applied via `Engine::set_page_overrides` so logical `PageMap` identity/scroll/links stay untouched),
//! artwork-only live backdrop coordination, exact commit acknowledgement & deferred transitions,
//! and protected-document privacy/redaction (AGENTS.md Rules 1–7).

pub mod buffer;
pub mod format;
pub mod preview;
mod sync;
#[cfg(test)]
mod tests;

use format::build_format_view;
pub use format::{ColorSwatch, FontOption, TextFormatView};
use sync::{
    build_draft_overlay, commit_or_close_draft, finalize_sync_version, hit_test_block, open_block_draft, rebuild_committed_overlays, recompute_draft_layout,
    rect_contains_padded, reset_inactive_state,
};
pub use sync::{
    collect_page_overrides, commit_before_menu, dispatch_ui_action, document_to_page_point, pdf_rect_to_shown, pdf_to_shown_point, shown_to_pdf,
    sync_from_reconcile,
};

use buffer::TextDraftBuffer;
use preview::{PreviewCache, stamp_key};
use recto_agent::Command;
use recto_agent::commands::edit_mode::EditMode;
use recto_agent::commands::edit_pages::EditTool as AgentEditTool;
use recto_agent::commands::text_edit::ExpectedPageTarget;
use recto_agent::commands::words::OnOff;
use recto_core::text_edit::{LivePageContext, PreparedLiveEdit, ReflowLayout, TextEditError, TextStyleOverride};
use recto_platform::FileStamp;
use recto_session::{EditTool, TabId};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Modifier flag bits passed from Swift over `UiAction::TextEdit.flags`.
pub const FLAG_SHIFT: u32 = 1 << 0;
pub const FLAG_CMD: u32 = 1 << 1;
pub const FLAG_ALT: u32 = 1 << 2;

/// Hard maximum overlay backing bitmap budget communicated to Swift (8 MiB — Astra M4 Blocking #5).
pub const MAX_OVERLAY_BITMAP_BYTES: u64 = 8 * 1024 * 1024;

/// Maximum edited pages requested per pane in `apply_staged_previews` (centered on `pane.page`).
const MAX_DEMAND_PER_PANE: usize = 4;

/// Key identifying the exact inspected page state cached in `TextEditor`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PageKey {
    tab: TabId,
    position: u32,
    source_path: Option<PathBuf>,
    source_stamp: Option<(u64, u64, u64, i64)>,
    source_page: u32,
    blank_tenths: Option<[i32; 2]>,
    box_edit: Option<recto_core::page_box::PageBoxEdit>,
}

/// Snapshot of the active page to inspect off the UI thread.
#[derive(Clone, Debug)]
pub struct InspectTarget {
    pub tab: TabId,
    pub position: u32,
    pub page_pin: ExpectedPageTarget,
    pub source_path: Option<PathBuf>,
    pub source_stamp: Option<FileStamp>,
    pub source_page: u32,
    pub blank_size: Option<[f32; 2]>,
    pub box_edit: Option<recto_core::page_box::PageBoxEdit>,
    pub use_own_pw: bool,
    pub protected_tab: bool,
    pub staged: Vec<(String, String, TextStyleOverride)>,
    pub staged_added: Vec<(String, [i32; 4], String, TextStyleOverride)>,
}

impl InspectTarget {
    fn key(&self) -> PageKey {
        PageKey {
            tab: self.tab,
            position: self.position,
            source_path: self.source_path.clone(),
            source_stamp: self.source_stamp.map(stamp_key),
            source_page: self.source_page,
            blank_tenths: self.blank_size.map(|[w, h]| [(w * 10.0).round() as i32, (h * 10.0).round() as i32]),
            box_edit: self.box_edit,
        }
    }
}

/// Action deferred until an in-flight draft commit succeeds (Blocking #2 + Significant #4 + R3/R4/R5).
#[derive(Clone, Debug, PartialEq)]
pub enum AfterCommit {
    EditModeOff,
    EditModeToggle,
    EditToolPages,
    EditToolCrop,
    EditToolInsert,
    PageGridToggle,
    Save {
        tab: TabId,
        out: Option<PathBuf>,
        close_after: bool,
        answered: std::time::SystemTime,
    },
    OpenBlock {
        block_id: String,
        click: Option<(f32, f32, u32)>,
    },
}

/// Action returned from [`TextEditor::on_commit_answered`] to `AnswerParts::text_edit_answered`.
#[derive(Debug)]
pub enum DeferredAfterCommit {
    Command(Command),
    Save {
        tab: TabId,
        out: Option<PathBuf>,
        close_after: bool,
        answered: std::time::SystemTime,
    },
}

/// Exact page-instance target, monotonic draft generation, and immutable permissions captured when a draft opens
/// (Astra M4 R3 B2 & B3 + R4 #4).
#[derive(Clone, Copy, Debug)]
pub(super) struct DraftTarget {
    pub(super) draft_gen: u64,
    pub(super) tab: TabId,
    pub(super) position: u32,
    pub(super) page_pin: ExpectedPageTarget,
    pub(super) protected_tab: bool,
    pub(super) copy_restricted: bool,
}

/// Exact in-flight commit identity so acknowledgements match only their own submitted command (Significant #4).
#[derive(Clone, Debug)]
pub(super) struct PendingCommit {
    pub(super) tab: TabId,
    pub(super) position: u32,
    pub(super) block_id: String,
    pub(super) expected_text: String,
    pub(super) expected_style: TextStyleOverride,
    pub(super) is_delete: bool,
    pub(super) is_added: bool,
    pub(super) added_rect: Option<[i32; 4]>,
    pub(super) after: Option<AfterCommit>,
}

/// Active in-place editing draft for one verified block (or M5 added text box).
/// Owns its inspected `ctx` and exact [`DraftTarget`] (`PageInstanceId`, permissions) so dirty or
/// in-flight-committing drafts survive navigation without silent loss or permission drift (Astra M4 R2/R3 B2 & B3).
pub(super) struct ActiveDraft {
    pub(super) target: DraftTarget,
    pub(super) block_id: String,
    pub(super) original_hash: [u8; 8],
    pub(super) added_rect: Option<[i32; 4]>,
    /// True when editing an already-committed staged added text box (retained across navigation — Astra M5 B7).
    pub(super) is_existing_added: bool,
    pub(super) ctx: Arc<LivePageContext>,
    pub(super) buffer: TextDraftBuffer,
    pub(super) initial_style: TextStyleOverride,
    pub(super) style_override: TextStyleOverride,
    pub(super) prepared: Option<PreparedLiveEdit>,
    pub(super) layout: ReflowLayout,
    pub(super) reflow_error: Option<String>,
    /// Exact pending commit; while `Some`, draft edits are locked until answered.
    pub(super) committing: Option<PendingCommit>,
}

impl ActiveDraft {
    pub(super) fn is_dirty(&self) -> bool {
        self.buffer.is_dirty() || self.style_override != self.initial_style
    }
}

/// JSON-serializable overlay block drawn by Swift on the page layer (shown coordinates, origin top-left).
#[derive(Clone, Debug, Serialize)]
pub struct OverlayBlock {
    pub id: String,
    pub kind: &'static str,
    pub editable: bool,
    pub hovered: bool,
    pub active: bool,
    pub rect: [f32; 4],
}

/// One Rust-shaped run of characters positioned at exact PDF-point offsets along a line's baseline.
#[derive(Clone, Debug, Serialize)]
pub struct OverlayGlyphRun {
    pub font_key: String,
    pub text: String,
    pub x_offsets: Vec<f32>,
    pub fallback: bool,
}

/// One Rust-shaped line of the active live draft (or protected pre-save overlay).
#[derive(Clone, Debug, Serialize)]
pub struct OverlayLine {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub baseline_y: f32,
    pub baseline_origin: [f32; 2],
    pub advance_dir: [f32; 2],
    pub up_dir: [f32; 2],
    pub width: f32,
    pub height: f32,
    pub fallback: bool,
    pub runs: Vec<OverlayGlyphRun>,
}

/// Text buffer, IME, artwork-backdrop, and overflow status grouped inside [`OverlayDraft`].
#[derive(Clone, Debug, Serialize)]
pub struct DraftStatus {
    pub text: String,
    pub sel_utf16: [u32; 2],
    pub marked_utf16: Option<[u32; 2]>,
    pub dirty: bool,
    pub overflow: bool,
    pub overflow_banner: Option<String>,
    pub overflow_banner_rect: Option<[f32; 4]>,
    pub mask_needed: bool,
    pub can_commit: bool,
    pub copy_restricted: bool,
}

/// Complete live draft state drawn by Swift (`NSTextInputClient` overlay) — zero policy in Swift!
#[derive(Clone, Debug, Serialize)]
pub struct OverlayDraft {
    pub block_id: String,
    pub rect: [f32; 4],
    pub mask_rect: [f32; 4],
    pub paper_rgb: u32,
    pub native_turns: u8,
    pub font_size: f32,
    pub horiz_scale: f32,
    pub color_rgb: u32,
    pub lines: Vec<OverlayLine>,
    pub selection_rects: Vec<[f32; 4]>,
    pub marked_rects: Vec<[f32; 4]>,
    pub caret_rect: Option<[f32; 4]>,
    #[serde(flatten)]
    pub status: DraftStatus,
}

/// In-memory committed staged overlay for PROTECTED tabs only (zero plaintext ever written to disk).
#[derive(Clone, Debug, Serialize)]
pub struct CommittedOverlay {
    pub page: u32,
    pub block_id: String,
    pub rect: [f32; 4],
    pub mask_rect: [f32; 4],
    pub paper_rgb: u32,
    pub native_turns: u8,
    pub font_size: f32,
    pub horiz_scale: f32,
    pub color_rgb: u32,
    pub lines: Vec<OverlayLine>,
}

/// M5 overlay fields flattened into [`TextEditorOverlay`] JSON (zero new FFI functions).
#[derive(Clone, Debug, Serialize)]
pub struct M5OverlayState {
    pub crop: Option<crate::page_box_ui::CropOverlay>,
    pub page_grid: bool,
    pub place_box_mode: bool,
    pub dialog: Option<String>,
}

/// Complete view model pulled by Swift over the thin FFI bridge.
#[derive(Clone, Debug, Serialize)]
pub struct TextEditorOverlay {
    pub version: u64,
    pub edit_mode: bool,
    pub edit_tool: &'static str,
    pub active: bool,
    pub accepts_pointer: bool,
    pub max_bitmap_bytes: u64,
    pub tab_id: u32,
    pub page: u32,
    pub loading: bool,
    pub blocks: Vec<OverlayBlock>,
    pub draft: Option<OverlayDraft>,
    pub committed_overlays: Vec<CommittedOverlay>,
    pub format: Option<TextFormatView>,
    #[serde(flatten)]
    pub m5: M5OverlayState,
}

/// Outcome returned from a `TextEditor` UI action to `Inner::act` / `Inner::perform`.
#[derive(Debug)]
pub enum TextActionOutcome {
    None,
    Changed,
    Command(Command),
    Notice(String),
    CopyText(String),
}

#[derive(Default)]
pub(super) struct M5State {
    pub(super) page_grid: bool,
    pub(super) place_box_mode: bool,
    pub(super) pending_dialog: Option<String>,
    pub(super) staged_added: Vec<(String, [i32; 4], String, TextStyleOverride)>,
}

#[derive(Default)]
pub(super) struct PageCache {
    loaded_key: Option<PageKey>,
    pub(super) loaded: Option<Arc<LivePageContext>>,
    loading_gen: Option<u64>,
    next_gen: u64,
    /// Single-slot queued inspection target for the bounded worker (at most 1 inspection thread — Significant #1).
    pending_inspect: Option<(u64, InspectTarget)>,
    worker_running: bool,
    /// Last `version` reported as changed to `reconcile` so off-thread completions are never missed (Significant #1).
    published_version: u64,
    /// True when the single-page artwork-only PDFium override is active for `(tab, page, block_id)`.
    artwork_ready: Option<(TabId, u32, String)>,
    /// Fonts explicitly added by the user via "Add Font to PDF…" for this inspected page (never written unless used).
    pub(super) added_fonts: Vec<String>,
    /// Whether draft open/close requires an immediate `Reconcile` pass to update artwork-only preview overrides.
    pub(super) needs_reconcile: bool,
    /// Exact [`ExpectedPageTarget`] of the currently inspected page (`st.tab`, `st.page`) for pinning new drafts.
    pub(super) page_pin: Option<ExpectedPageTarget>,
    /// Monotonic generation assigned to each newly opened draft so concurrent `sync_from_reconcile` passes
    /// never apply a stale snapshot to a freshly opened draft (Astra M4 Round 4 #4).
    pub(super) next_draft_gen: u64,
    /// M5 state (Page Grid flag, `+ Text Box` placement toggle, staged added boxes, pending open/save dialog).
    pub(super) m5: M5State,
}

impl PageCache {
    fn clear(&mut self) {
        self.loaded_key = None;
        self.loaded = None;
        self.loading_gen = None;
        self.pending_inspect = None;
        self.artwork_ready = None;
        self.added_fonts.clear();
        self.needs_reconcile = false;
        self.page_pin = None;
        self.m5.place_box_mode = false;
        self.m5.staged_added.clear();
    }

    fn is_busy_or_loaded(&self) -> bool {
        self.loaded.is_some() || self.loading_gen.is_some() || self.pending_inspect.is_some()
    }
}

pub(super) struct EditorState {
    pub(super) version: u64,
    pub(super) edit_mode: bool,
    pub(super) edit_tool: EditTool,
    pub(super) snapshot_on: bool,
    pub(super) tab: Option<TabId>,
    pub(super) page: u32,
    pub(super) paper_rgb: u32,
    pub(super) protected_tab: bool,
    pub(super) copy_restricted: bool,
    /// Staged edits `(block_id, text, style)` on the current page.
    pub(super) staged: Vec<(String, String, TextStyleOverride)>,
    /// Inspected page context + bounded single-slot worker queue.
    pub(super) cache: PageCache,
    pub(super) hovered_block: Option<String>,
    pub(super) draft: Option<ActiveDraft>,
    /// Queued plain text copy from draft `⌘C`/`⌘X` for the host pasteboard.
    pub(super) clipboard_text: Option<String>,
    /// In-memory committed overlays for protected tabs (keyed by active inspected page).
    pub(super) committed_overlays: Vec<CommittedOverlay>,
}

impl Default for EditorState {
    fn default() -> Self {
        Self {
            version: 1,
            edit_mode: false,
            edit_tool: EditTool::Pages,
            snapshot_on: false,
            tab: None,
            page: 0,
            paper_rgb: 0xFF_FF_FF,
            protected_tab: false,
            copy_restricted: false,
            staged: Vec::new(),
            cache: PageCache {
                published_version: 1,
                ..PageCache::default()
            },
            hovered_block: None,
            draft: None,
            clipboard_text: None,
            committed_overlays: Vec::new(),
        }
    }
}

/// Compartment holding all M4/M5 in-place text editor state, Crop/Uncrop UI, bounded inspection worker, and bounded preview cache.
pub struct TextEditor {
    state: Mutex<EditorState>,
    latest_inspect_gen: Arc<AtomicU64>,
    previews: Arc<PreviewCache>,
    pub(crate) page_box: Arc<crate::page_box_ui::PageBoxUi>,
}

impl Default for TextEditor {
    fn default() -> Self {
        Self::new()
    }
}

/// Constructs a [`TextEditor`] sharing the app-wide ≤ 8 MiB `Thumbnails` LRU for sandboxed Crop live-reveal rendering.
#[must_use]
pub fn new_with_thumbnails(thumbs: Arc<recto_reader::thumbnails::Thumbnails>) -> TextEditor {
    TextEditor {
        state: Mutex::new(EditorState::default()),
        latest_inspect_gen: Arc::new(AtomicU64::new(0)),
        previews: Arc::new(PreviewCache::default()),
        page_box: Arc::new(crate::page_box_ui::PageBoxUi::with_thumbnails(thumbs)),
    }
}

impl TextEditor {
    #[must_use]
    pub fn new() -> Self {
        new_with_thumbnails(recto_reader::thumbnails::Thumbnails::new())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EditorState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn latest_inspect_gen(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.latest_inspect_gen)
    }

    /// Bounded preview cache for unprotected tabs' committed staged text edits & artwork-only backdrops.
    #[must_use]
    pub fn previews(&self) -> &Arc<PreviewCache> {
        &self.previews
    }

    /// Explicit shutdown hook deleting all preview temp files and clearing memory (Significant #2).
    pub fn shutdown(&self) {
        self.latest_inspect_gen.fetch_add(1, Ordering::Release);
        self.previews.clear_all();
        self.page_box.clear_reveal();
        let mut st = self.lock();
        st.cache.clear();
        st.draft = None;
        st.hovered_block = None;
        st.clipboard_text = None;
        st.committed_overlays.clear();
        st.staged.clear();
    }

    /// Whether ANY mutating pointer mode is active (Text tool, Crop tool, or an active draft — Astra M5 B1).
    #[must_use]
    pub fn is_mutating_pointer_active(&self) -> bool {
        let st = self.lock();
        (st.edit_mode && matches!(st.edit_tool, EditTool::Text | EditTool::Crop)) || st.draft.is_some()
    }

    /// Current active Edit Tool (`Pages`, `Text`, `Crop`, or `Insert`).
    #[must_use]
    pub fn edit_tool(&self) -> EditTool {
        self.lock().edit_tool
    }

    /// Whether off-thread page inspection, crop inspection, or preview materialization is currently running or queued (wired into `settled.rs` — S8).
    #[must_use]
    pub fn is_busy(&self) -> bool {
        let inspect_busy = {
            let st = self.lock();
            st.cache.loading_gen.is_some() || st.cache.pending_inspect.is_some() || st.cache.worker_running
        };
        inspect_busy || self.previews.is_busy() || self.page_box.is_busy()
    }

    /// Returns `(draft_gen, tab, page_pin)` of any open draft so `sync_from_reconcile` and `AppHost`
    /// can track moves/deletions/tab close and enforce save-vs-draft exclusion (Astra M4 R4 #4 + R7).
    #[must_use]
    pub(crate) fn draft_identity(&self) -> Option<(u64, TabId, ExpectedPageTarget)> {
        self.lock().draft.as_ref().map(|d| (d.target.draft_gen, d.target.tab, d.target.page_pin))
    }

    /// Returns the tab owning an active dirty or committing draft (for close/quit/agent guards — Astra M4 R3 B1).
    #[must_use]
    pub fn dirty_draft_tab(&self) -> Option<TabId> {
        let st = self.lock();
        st.draft.as_ref().filter(|d| d.is_dirty() || d.committing.is_some()).map(|d| d.target.tab)
    }

    /// Cancels any active draft on `tab` and invalidates cached pre-save page identity for `tab`
    /// (used on Don't Save close and immediately after Save before re-enabling draft opens — Astra M4 R7).
    pub fn cancel_for_tab(&self, tab: TabId) {
        let mut st = self.lock();
        let mut changed = false;
        if st.draft.as_ref().is_some_and(|d| d.target.tab == tab) {
            st.draft = None;
            st.cache.artwork_ready = None;
            st.cache.needs_reconcile = true;
            changed = true;
        }
        if st.tab == Some(tab) && (st.cache.is_busy_or_loaded() || st.cache.page_pin.is_some()) {
            st.cache.clear();
            self.latest_inspect_gen.fetch_add(1, Ordering::Release);
            changed = true;
        }
        if changed {
            st.version = st.version.wrapping_add(1);
        }
    }

    /// Commits a dirty draft (or closes a clean draft) belonging to `tab` before Save / Save As / Close-Save,
    /// deferring `start_save` with the original `answered` approval timestamp until commit succeeds (R4 B2 + R5 #2).
    pub fn commit_for_save(&self, tab: TabId, out: Option<PathBuf>, close_after: bool, answered: std::time::SystemTime) -> TextActionOutcome {
        let mut st = self.lock();
        if st.draft.as_ref().is_none_or(|d| d.target.tab != tab) {
            return TextActionOutcome::None;
        }
        commit_or_close_draft(
            &mut st,
            Some(AfterCommit::Save {
                tab,
                out,
                close_after,
                answered,
            }),
        )
    }

    /// Whether a live draft is currently open (including a preserved dirty/committing draft on another page/tab).
    #[must_use]
    pub fn has_active_draft(&self) -> bool {
        self.lock().draft.is_some()
    }

    /// Whether a live draft has unsaved keystrokes, style edits, or an in-flight commit (guards agent mode switches).
    #[must_use]
    pub fn has_dirty_draft(&self) -> bool {
        let st = self.lock();
        st.draft.as_ref().is_some_and(|d| d.is_dirty() || d.committing.is_some())
    }

    /// Applies a Text Tool formatting operation (`"set_font"`, `"add_font"`, `"set_size"`, `"set_color"`).
    pub fn apply_format(&self, op: &str, text: &str, flags: u32) -> TextActionOutcome {
        let mut st = self.lock();
        format::apply_format_op(&mut st, op, text, flags)
    }

    /// Takes any queued plain-text copy/cut string produced by the active draft.
    pub fn take_clipboard_text(&self) -> Option<String> {
        self.lock().clipboard_text.take()
    }

    /// Returns TrueType/OpenType font bytes for `font_key` (`"tuffy"` or an embedded `"emb:..."` PDF font),
    /// or tightly packed `[w_u32_le, h_u32_le, ...bgra]` pixels for the active unprotected Crop reveal (`"crop_reveal:<id>"`).
    #[must_use]
    pub fn font_bytes(&self, font_key: &str) -> Option<Vec<u8>> {
        if font_key == "tuffy" {
            return Some(recto_core::text_edit::bundled_fallback_ttf().to_vec());
        }
        if let Some(rest) = font_key.strip_prefix("crop_reveal:") {
            let id: u64 = rest.parse().ok()?;
            return self.page_box.reveal_image_bytes(id);
        }
        if let Some(rest) = font_key.strip_prefix("crop_snap:") {
            return self.page_box.snap_query(rest);
        }
        let st = self.lock();
        if let Some(bytes) = st.cache.loaded.as_ref().and_then(|c| c.font_bytes(font_key)) {
            return Some(bytes);
        }
        st.draft.as_ref().and_then(|d| d.ctx.font_bytes(font_key))
    }

    /// Active draft's `(tab, position, block_id, original_hash)` on an unprotected tab for artwork-only preview generation.
    pub(crate) fn active_unprotected_draft_artwork(&self) -> Option<(TabId, u32, String, [u8; 8])> {
        let st = self.lock();
        let d = st.draft.as_ref()?;
        if d.target.protected_tab {
            return None;
        }
        Some((d.target.tab, d.target.position, d.block_id.clone(), d.original_hash))
    }

    /// Records whether the artwork-only PDFium override is currently ready for the active draft.
    pub(crate) fn set_artwork_ready(&self, ready: Option<(TabId, u32, String)>) -> bool {
        let mut st = self.lock();
        if st.cache.artwork_ready != ready {
            st.cache.artwork_ready = ready;
            st.version = st.version.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Synchronizes editor state from `reconcile`, returning whether to spawn the single bounded inspection worker
    /// and whether any version change (including off-thread completions) must notify the host.
    /// `draft_live_pos` is the current slot position of the active draft's exact `(tab, PageInstanceId)`:
    /// - `None` if the draft's tab closed or its page instance was deleted -> drops the draft immediately (even in background — R3 #4!).
    /// - `Some(pos)` updates `draft.target.position = pos` so drafts follow moved pages and never commit to the wrong page (R3 B3!).
    pub fn sync(
        &self,
        edit_mode: bool,
        edit_tool: EditTool,
        snapshot_on: bool,
        paper_rgb: u32,
        target: Option<InspectTarget>,
        draft_sync: Option<(u64, Option<(u32, ExpectedPageTarget)>)>,
    ) -> (bool, bool) {
        let mut guard = self.lock();
        let st = &mut *guard;
        let active = edit_mode && edit_tool == EditTool::Text;
        let was_active = st.edit_mode && st.edit_tool == EditTool::Text;
        let need_protected_overlay = target
            .as_ref()
            .is_some_and(|t| t.protected_tab && (!t.staged.is_empty() || !t.staged_added.is_empty()));

        let mut changed = st.edit_mode != edit_mode
            || st.edit_tool != edit_tool
            || ((active || was_active) && st.snapshot_on != snapshot_on)
            || ((active || was_active || need_protected_overlay) && st.paper_rgb != paper_rgb);
        st.edit_mode = edit_mode;
        st.edit_tool = edit_tool;
        st.snapshot_on = snapshot_on;
        st.paper_rgb = paper_rgb;

        // Unconditionally reconcile any open draft against its live `(tab, ExpectedPageTarget)` BEFORE early exits,
        // ONLY when `draft_sync`'s generation matches the live draft's generation so a draft opened between snapshot
        // and sync is never discarded by a stale snapshot (Astra M4 R3 B3/#4 + R4 #4).
        if let Some(draft) = st.draft.as_mut()
            && let Some((snap_gen, draft_live_loc)) = draft_sync
            && draft.target.draft_gen == snap_gen
        {
            match draft_live_loc {
                None => {
                    st.draft = None;
                    st.cache.artwork_ready = None;
                    changed = true;
                }
                Some((live_pos, upgraded_pin)) => {
                    if draft.target.position != live_pos || draft.target.page_pin != upgraded_pin {
                        draft.target.position = live_pos;
                        draft.target.page_pin = upgraded_pin;
                        changed = true;
                    }
                }
            }
        }

        let keep_draft = st.draft.as_ref().is_some_and(|d| edit_mode && (d.is_dirty() || d.committing.is_some()));

        if !active && !need_protected_overlay {
            if reset_inactive_state(st, &self.latest_inspect_gen, !keep_draft) {
                changed = true;
            }
            return (false, finalize_sync_version(st, changed));
        }

        let Some(target) = target else {
            if reset_inactive_state(st, &self.latest_inspect_gen, !keep_draft) {
                changed = true;
            }
            return (false, finalize_sync_version(st, changed));
        };

        st.cache.page_pin = Some(target.page_pin);

        if !active || st.tab != Some(target.tab) || st.page != target.position {
            changed |= sync::clear_on_navigation(st, keep_draft);
        }

        let staged_changed = st.staged != target.staged || st.cache.m5.staged_added != target.staged_added;
        if st.tab != Some(target.tab) || st.page != target.position || st.protected_tab != target.protected_tab || staged_changed {
            st.tab = Some(target.tab);
            st.page = target.position;
            st.protected_tab = target.protected_tab;
            st.staged = target.staged.clone();
            st.cache.m5.staged_added = target.staged_added.clone();
            changed = true;
            let same_page_draft = st
                .draft
                .as_ref()
                .is_some_and(|d| d.target.tab == target.tab && d.target.position == target.position && d.committing.is_none());
            if same_page_draft && let Some(draft) = st.draft.as_mut() {
                let ctx = Arc::clone(&draft.ctx);
                if draft.added_rect.is_none() {
                    draft.prepared = ctx.prepare_live_edit_styled(&draft.block_id, &st.staged).ok();
                }
                recompute_draft_layout(draft, &ctx, &st.staged);
            }
        }

        let key = target.key();
        let need_load = st.cache.loaded_key.as_ref() != Some(&key);
        let mut spawn_worker = false;
        if need_load {
            st.cache.loaded_key = Some(key);
            st.cache.loaded = None;
            if !keep_draft {
                st.draft = None;
            }
            st.hovered_block = None;
            st.clipboard_text = None;
            st.committed_overlays.clear();
            st.cache.artwork_ready = None;
            if let Some(blank_size) = target.blank_size {
                let mut ctx = LivePageContext::from_blank_size(blank_size);
                if let Some(be) = target.box_edit {
                    ctx.apply_box_edit(be);
                }
                st.copy_restricted = false;
                st.cache.loaded = Some(Arc::new(ctx));
                st.cache.loading_gen = None;
                st.cache.pending_inspect = None;
                rebuild_committed_overlays(st);
                changed = true;
            } else if target.source_path.is_some() {
                st.cache.next_gen = st.cache.next_gen.wrapping_add(1);
                let generation = st.cache.next_gen;
                self.latest_inspect_gen.store(generation, Ordering::Release);
                st.cache.loading_gen = Some(generation);
                st.cache.pending_inspect = Some((generation, target));
                if !st.cache.worker_running {
                    st.cache.worker_running = true;
                    spawn_worker = true;
                }
                changed = true;
            } else {
                st.cache.loading_gen = None;
                st.cache.pending_inspect = None;
                changed = true;
            }
        } else if staged_changed || changed {
            rebuild_committed_overlays(st);
        }

        (spawn_worker, finalize_sync_version(st, changed))
    }

    fn take_pending_inspect(&self) -> Option<(u64, InspectTarget)> {
        let mut st = self.lock();
        match st.cache.pending_inspect.take() {
            Some(item) => Some(item),
            None => {
                st.cache.worker_running = false;
                None
            }
        }
    }

    fn fail_inspect_spawn(&self) {
        let mut st = self.lock();
        st.cache.worker_running = false;
        st.cache.pending_inspect = None;
        if st.cache.loading_gen.take().is_some() {
            st.version = st.version.wrapping_add(1);
        }
    }

    /// Delivers the result of an off-thread page inspection if its generation is still current.
    /// Keeps `worker_running == true` until the caller queues `Reconcile` and calls `take_pending_inspect()`
    /// so `settled.rs` never sees an idle window before `Reconcile` is queued (Astra M4 Round 3 #9).
    pub fn finish_inspect(&self, generation: u64, result: Result<LivePageContext, TextEditError>) -> bool {
        let mut st = self.lock();
        if st.cache.loading_gen != Some(generation) {
            return false;
        }
        st.cache.loading_gen = None;
        match result {
            Ok(ctx) => {
                st.copy_restricted = ctx.copy_restricted();
                st.cache.loaded = Some(Arc::new(ctx));
                rebuild_committed_overlays(&mut st);
            }
            Err(_) => {
                st.cache.loaded = None;
                st.committed_overlays.clear();
            }
        }
        st.version = st.version.wrapping_add(1);
        true
    }

    /// Directly injects a [`LivePageContext`] for deterministic Tier-1 unit tests (no threads or disk I/O).
    #[cfg(test)]
    pub fn install_test_context(&self, tab: TabId, page: u32, ctx: LivePageContext, protected_tab: bool, copy_restricted: bool) {
        let mut st = self.lock();
        st.edit_mode = true;
        st.edit_tool = EditTool::Text;
        st.snapshot_on = false;
        st.tab = Some(tab);
        st.page = page;
        st.protected_tab = protected_tab;
        st.copy_restricted = copy_restricted;
        st.cache.page_pin = Some(ExpectedPageTarget {
            instance: None,
            origin: (0, page),
        });
        st.cache.loaded = Some(Arc::new(ctx));
        st.cache.loading_gen = None;
        st.version = st.version.wrapping_add(1);
    }

    /// Clears `committing` if submission failed synchronously (e.g., app frozen at hand-off).
    pub fn cancel_pending_commit(&self) {
        let mut st = self.lock();
        if let Some(draft) = st.draft.as_mut()
            && draft.committing.take().is_some()
        {
            st.version = st.version.wrapping_add(1);
        }
    }

    /// Acknowledges completion of a person-submitted `TextEditReplace` or `TextEditDelete` command
    /// (called from `core/editing.rs::answered`). Returns any deferred follow-up action on success,
    /// or preserves the draft intact on refusal/failure (Blocking #2 + Significant #4).
    #[allow(clippy::too_many_arguments)]
    pub fn on_commit_answered(
        &self,
        tab: TabId,
        page_1based: u32,
        block_id: &str,
        submitted_text: Option<&str>,
        submitted_style: Option<&TextStyleOverride>,
        error: Option<&str>,
        save_ui: Option<&crate::saving::SaveUi>,
    ) -> (Option<DeferredAfterCommit>, Option<String>) {
        let mut st = self.lock();
        let Some(draft) = st.draft.as_mut() else {
            return (None, None);
        };
        let Some(pending) = draft.committing.as_ref() else {
            return (None, None);
        };
        let pos = page_1based.saturating_sub(1);
        let payload_matches = match (pending.is_delete, submitted_text, submitted_style) {
            (true, None, _) => true,
            (false, Some(t), Some(s)) => t == pending.expected_text && s == &pending.expected_style,
            (false, Some(t), None) => t == pending.expected_text && pending.expected_style.is_empty(),
            _ => false,
        };
        let block_matches = pending.block_id == block_id || (pending.is_added && (block_id.is_empty() || recto_core::text_edit::is_added_block_id(block_id)));
        if pending.tab != tab || pending.position != pos || !block_matches || !payload_matches {
            return (None, None);
        }

        if let Some(err_msg) = error {
            // Preserve the user's draft intact so nothing is ever silently lost!
            draft.committing = None;
            st.version = st.version.wrapping_add(1);
            return (None, Some(err_msg.to_owned()));
        }

        // Exact commit succeeded: update local staged view (only if still on that page), close draft, and execute any deferred transition.
        let committed_block = if pending.is_added && !block_id.is_empty() {
            block_id.to_owned()
        } else {
            pending.block_id.clone()
        };
        let committed_text = pending.expected_text.clone();
        let committed_style = pending.expected_style.clone();
        let is_delete = pending.is_delete;
        let added_rect = pending.added_rect;
        let after = pending.after.clone();
        if st.tab == Some(tab) && st.page == pos {
            if let Some(rect) = added_rect {
                if is_delete {
                    st.cache.m5.staged_added.retain(|(id, _, _, _)| id != &committed_block);
                } else if let Some(entry) = st.cache.m5.staged_added.iter_mut().find(|(id, _, _, _)| id == &committed_block) {
                    entry.2 = committed_text;
                    entry.3 = committed_style;
                } else {
                    st.cache.m5.staged_added.push((committed_block, rect, committed_text, committed_style));
                }
            } else if is_delete {
                st.staged.retain(|(id, _, _)| id != &committed_block);
            } else if let Some(entry) = st.staged.iter_mut().find(|(id, _, _)| id == &committed_block) {
                entry.1 = committed_text;
                entry.2 = committed_style;
            } else {
                st.staged.push((committed_block, committed_text, committed_style));
                st.staged.sort_by(|a, b| a.0.cmp(&b.0));
            }
        }
        st.draft = None;
        st.cache.artwork_ready = None;
        st.cache.needs_reconcile = true;
        rebuild_committed_overlays(&mut st);
        st.version = st.version.wrapping_add(1);

        let mut notice = None;
        let saving_now = || save_ui.is_some_and(|ui| ui.running.load(Ordering::SeqCst) > 0 || ui.queued.load(Ordering::SeqCst) > 0);
        let deferred = match after {
            None => None,
            Some(AfterCommit::EditModeOff | AfterCommit::EditModeToggle) => Some(DeferredAfterCommit::Command(Command::from(EditMode { set: OnOff::Off }))),
            Some(AfterCommit::EditToolPages) => Some(DeferredAfterCommit::Command(Command::from(AgentEditTool { tool: EditTool::Pages }))),
            Some(AfterCommit::EditToolCrop) => Some(DeferredAfterCommit::Command(Command::from(AgentEditTool { tool: EditTool::Crop }))),
            Some(AfterCommit::EditToolInsert) => Some(DeferredAfterCommit::Command(Command::from(AgentEditTool { tool: EditTool::Insert }))),
            Some(AfterCommit::PageGridToggle) => Some(DeferredAfterCommit::Command(Command::from(recto_agent::commands::view::View {
                grid: Some(recto_agent::commands::view::Shown::Toggle),
                ..recto_agent::commands::view::View::default()
            }))),
            Some(AfterCommit::Save {
                tab: save_tab,
                out,
                close_after,
                answered,
            }) => Some(DeferredAfterCommit::Save {
                tab: save_tab,
                out,
                close_after,
                answered,
            }),
            Some(AfterCommit::OpenBlock { block_id, click }) => {
                // Never open a deferred draft on a tab while a Save is in flight (Dekker pre + post check — Astra M4 R8 #2).
                if saving_now() {
                    notice = Some("Wait until Save finishes before editing text.".to_owned());
                } else if let Some(ctx) = st.cache.loaded.clone()
                    && let Some(blk) = ctx.block(&block_id)
                {
                    let _ = open_block_draft(&mut st, &ctx, blk, click);
                    if st.draft.is_some() && saving_now() {
                        st.draft = None;
                        st.cache.artwork_ready = None;
                        st.cache.needs_reconcile = true;
                        st.version = st.version.wrapping_add(1);
                        notice = Some("Wait until Save finishes before editing text.".to_owned());
                    }
                }
                None
            }
        };
        (deferred, notice)
    }

    /// Updates hovered block from a shown-page coordinate `(page, sx, sy)` (zero I/O, short lock).
    pub fn hover_page_point(&self, page: u32, sx: f32, sy: f32) -> (bool, bool) {
        let mut st = self.lock();
        if !(st.edit_mode && st.edit_tool == EditTool::Text) || st.snapshot_on || st.page != page {
            return (false, false);
        }
        let Some(ctx) = st.cache.loaded.as_ref() else {
            return (false, false);
        };
        let (pdf_x, pdf_y) = shown_to_pdf(ctx.frame(), sx, sy);
        let hit = hit_test_block(ctx, pdf_x, pdf_y);
        let next_hover = hit.map(|b| b.id.clone());
        let is_editable = hit.is_some_and(|b| b.editable);
        let changed = st.hovered_block != next_hover;
        if changed {
            st.hovered_block = next_hover;
            st.version = st.version.wrapping_add(1);
        }
        (is_editable, changed)
    }

    /// Whether a pointer down at shown-page `(page, sx, sy)` should be handled by the text editor
    /// (true if an active draft is open OR the pointer hits a detected text block; false lets ordinary
    /// drag selection or Snapshot run unobstructed — Significant #7).
    #[must_use]
    pub fn wants_pointer_at(&self, page: u32, sx: f32, sy: f32) -> bool {
        let st = self.lock();
        if !(st.edit_mode && st.edit_tool == EditTool::Text) || st.snapshot_on {
            return false;
        }
        if st.draft.as_ref().is_some_and(|d| st.tab == Some(d.target.tab) && d.target.position == page) {
            return true;
        }
        if st.page != page {
            return false;
        }
        let Some(ctx) = st.cache.loaded.as_ref() else {
            return false;
        };
        let (pdf_x, pdf_y) = shown_to_pdf(ctx.frame(), sx, sy);
        hit_test_block(ctx, pdf_x, pdf_y).is_some()
    }

    /// Handles a mouse click at shown-page `(page, sx, sy)` with `clicks` (1=caret, 2=word, 3=line) and `shift`.
    pub fn click_page_point(&self, page: u32, sx: f32, sy: f32, clicks: u32, shift: bool) -> TextActionOutcome {
        let mut st = self.lock();
        if !(st.edit_mode && st.edit_tool == EditTool::Text) || st.snapshot_on {
            return TextActionOutcome::None;
        }
        if st.draft.as_ref().is_some_and(|d| d.committing.is_some()) {
            return TextActionOutcome::None;
        }
        if st.page != page {
            return commit_or_close_draft(&mut st, None);
        }

        // Click inside an active draft on the current page moves caret or selects word/line (using draft's own `ctx`).
        let draft_on_this_page = st.draft.as_ref().is_some_and(|d| st.tab == Some(d.target.tab) && d.target.position == page);
        if draft_on_this_page && let Some(draft) = st.draft.as_mut() {
            let dctx = Arc::clone(&draft.ctx);
            let (pdf_x, pdf_y) = shown_to_pdf(dctx.frame(), sx, sy);
            let synthetic = draft
                .added_rect
                .and_then(|r| dctx.added_box_block(&draft.block_id, r, &draft.style_override).ok())
                .map(|(b, _)| b);
            if let Some(block) = synthetic.as_ref().or_else(|| dctx.block(&draft.block_id)) {
                let hit_rect = block.bbox.union(draft.layout.used_bbox);
                if rect_contains_padded(hit_rect, pdf_x, pdf_y, 6.0) {
                    draft
                        .buffer
                        .click_pdf_point(pdf_x, pdf_y, clicks, shift, &dctx, block, &draft.style_override, &draft.layout);
                    st.version = st.version.wrapping_add(1);
                    return TextActionOutcome::Changed;
                }
            }
        }

        let Some(ctx) = st.cache.loaded.clone() else {
            return TextActionOutcome::None;
        };
        let (pdf_x, pdf_y) = shown_to_pdf(ctx.frame(), sx, sy);
        let added_hit = st
            .cache
            .m5
            .staged_added
            .iter()
            .find(|(_, r, _, _)| rect_contains_padded(recto_core::text_edit::tenths_to_rect(*r), pdf_x, pdf_y, 3.0))
            .cloned();
        let next_hit = added_hit
            .as_ref()
            .map(|(id, _, _, _)| (id.clone(), Some((pdf_x, pdf_y, clicks))))
            .or_else(|| hit_test_block(&ctx, pdf_x, pdf_y).map(|b| (b.id.clone(), Some((pdf_x, pdf_y, clicks)))));

        // Clicking outside an active draft commits first (deferring opening `next_hit` until commit succeeds!).
        if st.draft.is_some() {
            let after = next_hit.as_ref().map(|(id, click)| AfterCommit::OpenBlock {
                block_id: id.clone(),
                click: *click,
            });
            let outcome = commit_or_close_draft(&mut st, after);
            if !matches!(outcome, TextActionOutcome::Changed | TextActionOutcome::None) {
                return outcome;
            }
        }

        if let Some((id, rect_tenths, text, style)) = added_hit {
            return sync::open_added_box_draft(&mut st, &ctx, id, rect_tenths, text, style, true, Some((pdf_x, pdf_y, clicks)));
        }
        let Some((next_id, click)) = next_hit else {
            return TextActionOutcome::Changed;
        };
        let Some(block) = ctx.block(&next_id) else {
            return TextActionOutcome::Changed;
        };
        open_block_draft(&mut st, &ctx, block, click)
    }

    /// Opens a draft directly on `block_id` (used by QA verbs & accessibility), committing any dirty prior draft safely.
    pub fn click_block_id(&self, block_id: &str) -> TextActionOutcome {
        let mut st = self.lock();
        if !(st.edit_mode && st.edit_tool == EditTool::Text) {
            return TextActionOutcome::Notice("Switch to Edit Text mode first.".into());
        }
        if st.draft.as_ref().is_some_and(|d| d.committing.is_some()) {
            return TextActionOutcome::None;
        }
        let Some(ctx) = st.cache.loaded.clone() else {
            return TextActionOutcome::Notice("Text blocks are still loading for this page.".into());
        };
        let Some(block) = ctx.block(block_id) else {
            return TextActionOutcome::Notice("No text block on this page matches that ID.".into());
        };
        if let Some(cur) = st.draft.as_ref() {
            if st.tab == Some(cur.target.tab) && st.page == cur.target.position && cur.block_id == block_id {
                return TextActionOutcome::Changed;
            }
            let after = Some(AfterCommit::OpenBlock {
                block_id: block_id.to_owned(),
                click: None,
            });
            let outcome = commit_or_close_draft(&mut st, after);
            if !matches!(outcome, TextActionOutcome::Changed | TextActionOutcome::None) {
                // Returns Commit command (deferring opening `block_id` until commit succeeds) or blocking Notice!
                return outcome;
            }
        }
        open_block_draft(&mut st, &ctx, block, None)
    }

    /// Inserts committed text into the active draft and runs sub-millisecond live reflow (zero `st.staged` clone).
    pub fn insert_text(&self, text: &str, replace_utf16: Option<(u32, u32)>) -> TextActionOutcome {
        let mut guard = self.lock();
        let st = &mut *guard;
        let tab = st.tab;
        let page = st.page;
        let Some(draft) = st.draft.as_mut() else { return TextActionOutcome::None };
        if tab != Some(draft.target.tab) || page != draft.target.position || draft.committing.is_some() {
            return TextActionOutcome::None;
        }
        if !draft.buffer.insert_text(text, replace_utf16) {
            draft.reflow_error = Some("That block reached the 64 KiB text limit.".into());
            st.version = st.version.wrapping_add(1);
            return TextActionOutcome::Notice("That block reached the 64 KiB text limit.".into());
        }
        let ctx = Arc::clone(&draft.ctx);
        recompute_draft_layout(draft, &ctx, &st.staged);
        st.version = st.version.wrapping_add(1);
        TextActionOutcome::Changed
    }

    /// Updates uncommitted IME composition text (respecting explicit `replace_utf16` reconversion range).
    pub fn set_marked_text(&self, text: &str, sel_loc: u32, sel_len: u32, replace_utf16: Option<(u32, u32)>) -> TextActionOutcome {
        let mut guard = self.lock();
        let st = &mut *guard;
        let tab = st.tab;
        let page = st.page;
        let Some(draft) = st.draft.as_mut() else { return TextActionOutcome::None };
        if tab != Some(draft.target.tab) || page != draft.target.position || draft.committing.is_some() {
            return TextActionOutcome::None;
        }
        if !draft.buffer.set_marked_text(text, sel_loc, sel_len, replace_utf16) {
            return TextActionOutcome::Notice("That block reached the 64 KiB text limit.".into());
        }
        let ctx = Arc::clone(&draft.ctx);
        recompute_draft_layout(draft, &ctx, &st.staged);
        st.version = st.version.wrapping_add(1);
        TextActionOutcome::Changed
    }

    /// Finalizes active IME composition text.
    pub fn unmark_text(&self) -> TextActionOutcome {
        let mut st = self.lock();
        let tab = st.tab;
        let page = st.page;
        let Some(draft) = st.draft.as_mut() else { return TextActionOutcome::None };
        if tab != Some(draft.target.tab) || page != draft.target.position || draft.committing.is_some() {
            return TextActionOutcome::None;
        }
        draft.buffer.unmark_text();
        st.version = st.version.wrapping_add(1);
        TextActionOutcome::Changed
    }

    /// Handles a key action inside the active draft.
    pub fn key(&self, key: &str, flags: u32) -> TextActionOutcome {
        let shift = (flags & FLAG_SHIFT) != 0;
        let cmd = (flags & FLAG_CMD) != 0;
        let alt = (flags & FLAG_ALT) != 0;
        let mut guard = self.lock();
        let st = &mut *guard;
        let tab = st.tab;
        let page = st.page;
        if !st
            .draft
            .as_ref()
            .is_some_and(|d| tab == Some(d.target.tab) && page == d.target.position && d.committing.is_none())
        {
            return TextActionOutcome::None;
        }
        match key {
            "escape" => {
                // If IME composition is active, Escape cancels only the composition first; otherwise cancels the draft.
                if let Some(draft) = st.draft.as_mut()
                    && draft.buffer.cancel_marked()
                {
                    let ctx = Arc::clone(&draft.ctx);
                    recompute_draft_layout(draft, &ctx, &st.staged);
                    st.version = st.version.wrapping_add(1);
                    return TextActionOutcome::Changed;
                }
                st.draft = None;
                st.cache.artwork_ready = None;
                st.cache.needs_reconcile = true;
                st.version = st.version.wrapping_add(1);
                return TextActionOutcome::Changed;
            }
            "return" if cmd => return commit_or_close_draft(st, None),
            _ => {}
        }

        let Some(draft) = st.draft.as_mut() else { return TextActionOutcome::None };
        // Always enforce the draft's OWN copy-restriction permission so returning from another tab cannot bypass it (Astra M4 R3 B2).
        let copy_restricted = draft.target.copy_restricted;
        let ctx = Arc::clone(&draft.ctx);
        let synthetic = draft
            .added_rect
            .and_then(|r| ctx.added_box_block(&draft.block_id, r, &draft.style_override).ok())
            .map(|(b, _)| b);
        let Some(block) = synthetic.as_ref().or_else(|| ctx.block(&draft.block_id)) else {
            return TextActionOutcome::None;
        };

        let mut text_changed = false;
        match key {
            "return" => {
                text_changed = draft.buffer.insert_text("\n", None);
            }
            "backspace" => {
                text_changed = if alt {
                    draft.buffer.delete_word_backward()
                } else {
                    draft.buffer.delete_backward()
                };
            }
            "delete" => {
                text_changed = draft.buffer.delete_forward();
            }
            "left" => {
                if cmd {
                    draft.buffer.move_line_edge(true, shift, &draft.layout);
                } else {
                    draft.buffer.move_left(shift, alt);
                }
            }
            "right" => {
                if cmd {
                    draft.buffer.move_line_edge(false, shift, &draft.layout);
                } else {
                    draft.buffer.move_right(shift, alt);
                }
            }
            "up" => {
                if cmd {
                    draft.buffer.move_doc_start(shift);
                } else {
                    draft.buffer.move_vertical(false, shift, &ctx, block, &draft.style_override, &draft.layout);
                }
            }
            "down" => {
                if cmd {
                    draft.buffer.move_doc_end(shift);
                } else {
                    draft.buffer.move_vertical(true, shift, &ctx, block, &draft.style_override, &draft.layout);
                }
            }
            "home" => draft.buffer.move_line_edge(true, shift, &draft.layout),
            "end" => draft.buffer.move_line_edge(false, shift, &draft.layout),
            "select_all" => draft.buffer.select_all(),
            "undo" => text_changed = draft.buffer.undo(),
            "redo" => text_changed = draft.buffer.redo(),
            "copy" => {
                if copy_restricted {
                    return TextActionOutcome::Notice("This PDF asks not to be copied.".into());
                }
                let sel = draft.buffer.selected_text().to_string();
                if sel.is_empty() {
                    return TextActionOutcome::None;
                }
                st.clipboard_text = Some(sel.clone());
                st.version = st.version.wrapping_add(1);
                return TextActionOutcome::CopyText(sel);
            }
            "cut" => {
                if copy_restricted {
                    return TextActionOutcome::Notice("This PDF asks not to be copied.".into());
                }
                let Some(cut) = draft.buffer.cut_selection() else {
                    return TextActionOutcome::None;
                };
                recompute_draft_layout(draft, &ctx, &st.staged);
                st.clipboard_text = Some(cut.clone());
                st.version = st.version.wrapping_add(1);
                return TextActionOutcome::CopyText(cut);
            }
            _ => return TextActionOutcome::None,
        }

        if text_changed {
            recompute_draft_layout(draft, &ctx, &st.staged);
        }
        st.version = st.version.wrapping_add(1);
        TextActionOutcome::Changed
    }

    /// Commits the active draft via the ONE M3 executor (`TextEditReplace` / `TextEditDelete`), or blocks if overflowing / marked.
    pub fn commit(&self) -> TextActionOutcome {
        let mut st = self.lock();
        commit_or_close_draft(&mut st, None)
    }

    /// Commits any active dirty draft before a menu/panel/palette transition leaving Edit Text / Edit Mode,
    /// deferring the transition until the commit succeeds and preserving the draft on failure (Blocking #2).
    pub fn commit_for_transition(&self, menu_id: &str) -> TextActionOutcome {
        let after = match menu_id {
            "edit_mode.done" => Some(AfterCommit::EditModeOff),
            "edit_mode.toggle" => Some(AfterCommit::EditModeToggle),
            "edit_tool.pages" => Some(AfterCommit::EditToolPages),
            "edit_tool.crop" => Some(AfterCommit::EditToolCrop),
            "edit_tool.insert" => Some(AfterCommit::EditToolInsert),
            "view.page_grid" => Some(AfterCommit::PageGridToggle),
            id if id.starts_with("pages.") || id.starts_with("crop.") => None,
            _ => return TextActionOutcome::None,
        };
        let mut st = self.lock();
        if st.draft.is_none() {
            return TextActionOutcome::None;
        }
        commit_or_close_draft(&mut st, after)
    }

    /// Takes and clears the flag indicating a draft opened or closed (so `handle_text_outcome` triggers `Reconcile`
    /// immediately without adding reconcile churn on every keystroke or pointer hover).
    pub fn take_needs_reconcile(&self) -> bool {
        std::mem::take(&mut self.lock().cache.needs_reconcile)
    }

    /// Cancels the active draft without emitting any history step.
    pub fn cancel(&self) -> TextActionOutcome {
        let mut st = self.lock();
        if st.draft.take().is_some() {
            st.cache.artwork_ready = None;
            st.cache.needs_reconcile = true;
            st.version = st.version.wrapping_add(1);
            TextActionOutcome::Changed
        } else {
            TextActionOutcome::None
        }
    }

    /// Builds the complete Rust-decided overlay view model for Swift to draw.
    #[must_use]
    pub fn overlay(&self) -> TextEditorOverlay {
        let st = self.lock();
        let active = st.edit_mode && st.edit_tool == EditTool::Text;
        let mut blocks = Vec::new();
        let mut draft_view = None;

        let draft_on_page = st.draft.as_ref().filter(|d| st.tab == Some(d.target.tab) && st.page == d.target.position);
        if active {
            if let Some(ctx) = st.cache.loaded.as_ref() {
                let frame = ctx.frame();
                let active_id = draft_on_page.map(|d| d.block_id.as_str());
                for b in ctx.blocks() {
                    if let Some(rect) = pdf_rect_to_shown(frame, b.bbox) {
                        blocks.push(OverlayBlock {
                            id: b.id.clone(),
                            kind: b.kind.as_str(),
                            editable: b.editable,
                            hovered: st.hovered_block.as_deref() == Some(b.id.as_str()),
                            active: active_id == Some(b.id.as_str()),
                            rect,
                        });
                    }
                }
                for (id, rect_tenths, _, _) in &st.cache.m5.staged_added {
                    let bbox = recto_core::text_edit::tenths_to_rect(*rect_tenths);
                    if let Some(rect) = pdf_rect_to_shown(frame, bbox) {
                        blocks.push(OverlayBlock {
                            id: id.clone(),
                            kind: "paragraph",
                            editable: true,
                            hovered: st.hovered_block.as_deref() == Some(id.as_str()),
                            active: active_id == Some(id.as_str()),
                            rect,
                        });
                    }
                }
            }
            if let Some(draft) = draft_on_page {
                let synthetic = draft
                    .added_rect
                    .and_then(|r| draft.ctx.added_box_block(&draft.block_id, r, &draft.style_override).ok())
                    .map(|(b, _)| b);
                if let Some(block) = synthetic.as_ref().or_else(|| draft.ctx.block(&draft.block_id)) {
                    let artwork_ready = !draft.target.protected_tab
                        && (draft.added_rect.is_some()
                            || st
                                .cache
                                .artwork_ready
                                .as_ref()
                                .is_some_and(|(t, p, id)| *t == draft.target.tab && *p == draft.target.position && id == &draft.block_id));
                    draft_view = build_draft_overlay(&draft.ctx, block, draft, st.paper_rgb, draft.target.copy_restricted, !artwork_ready);
                }
            }
        }

        let format_ctx = st.cache.loaded.as_deref().or_else(|| draft_on_page.map(|d| d.ctx.as_ref()));
        let format = active.then(|| build_format_view(format_ctx, draft_on_page, &st.cache.added_fonts, st.cache.m5.place_box_mode));

        // Omit any committed overlay for the block currently being edited live so shortening an expanded
        // protected edit never exposes stale suffix glyphs underneath the draft (Astra M4 Round 3 #8).
        let active_draft_block = draft_on_page.map(|d| d.block_id.as_str());
        let committed_overlays: Vec<CommittedOverlay> = st
            .committed_overlays
            .iter()
            .filter(|ov| active_draft_block != Some(ov.block_id.as_str()) || ov.page != st.page)
            .cloned()
            .collect();

        let crop = self.page_box.overlay();
        let crop_active = st.edit_mode && st.edit_tool == EditTool::Crop;
        TextEditorOverlay {
            version: st.version.wrapping_add(self.page_box.version()),
            edit_mode: st.edit_mode,
            edit_tool: st.edit_tool.name(),
            active,
            accepts_pointer: (active || crop_active) && !st.snapshot_on,
            max_bitmap_bytes: MAX_OVERLAY_BITMAP_BYTES,
            tab_id: st.tab.map_or(0, |t| t.0),
            page: st.page,
            loading: st.cache.loading_gen.is_some(),
            blocks,
            draft: draft_view,
            committed_overlays,
            format,
            m5: M5OverlayState {
                crop,
                page_grid: st.cache.m5.page_grid,
                place_box_mode: active && st.cache.m5.place_box_mode,
                dialog: st.cache.m5.pending_dialog.clone(),
            },
        }
    }

    /// Serializes [`Self::overlay`] as JSON for the compact FFI bridge.
    #[must_use]
    pub fn overlay_json(&self) -> String {
        serde_json::to_string(&self.overlay()).unwrap_or_else(|_| "{}".into())
    }
}

/// Serializes [`TextEditor::overlay`] as JSON enriched with live visible-cell coverage from `recto-reader`
/// (zero nested locks; zero new FFI functions — Astra Round 5 S1).
#[must_use]
pub fn overlay_json_for_engine(editor: &TextEditor, engine: &recto_reader::Engine) -> String {
    let mut ov = editor.overlay();
    if let Some(ref mut crop) = ov.m5.crop {
        crop.preview.tiles_covered = recto_reader::engine::is_page_covered(engine, crop.tab_id, crop.page);
    }
    serde_json::to_string(&ov).unwrap_or_else(|_| "{}".into())
}

impl TextEditor {
    /// Structured QA state summary — returns a minimal protected-state object on protected tabs
    /// (zero page position, block IDs, block counts, line counts, or hover details — SPEC.md:102 / Significant #6)
    /// and never exposes raw document or draft text (AGENTS.md Rule 6 / Round 2 S7).
    #[must_use]
    pub fn qa_report(&self) -> serde_json::Value {
        let st = self.lock();
        let active = st.edit_mode && st.edit_tool == EditTool::Text;
        if st.protected_tab || st.draft.as_ref().is_some_and(|d| d.target.protected_tab) {
            return serde_json::json!({
                "edit_mode": st.edit_mode,
                "edit_tool": st.edit_tool.name(),
                "active": active,
                "protected": true,
                "loading": st.cache.loading_gen.is_some(),
                "has_draft": st.draft.is_some(),
            });
        }
        let blocks_total = st.cache.loaded.as_ref().map_or(0, |c| c.blocks().len());
        let blocks_editable = st.cache.loaded.as_ref().map_or(0, |c| c.blocks().iter().filter(|b| b.editable).count());
        let draft = st.draft.as_ref().map(|d| {
            let overflow = d.layout.overflow || d.reflow_error.is_some();
            serde_json::json!({
                "block_id": d.block_id,
                "dirty": d.is_dirty(),
                "committing": d.committing.is_some(),
                "overflow": overflow,
                "overflow_lines": d.layout.overflow_lines,
                "lines": d.layout.lines.len(),
                "has_marked": d.buffer.marked.is_some(),
                "can_commit": !overflow && d.buffer.marked.is_none() && d.committing.is_none(),
                "text_len": d.buffer.text.len(),
            })
        });
        serde_json::json!({
            "edit_mode": st.edit_mode,
            "edit_tool": st.edit_tool.name(),
            "active": active,
            "protected": false,
            "tab": st.tab.map_or(0, |t| t.0),
            "page": st.page,
            "loading": st.cache.loading_gen.is_some(),
            "blocks_total": blocks_total,
            "blocks_editable": blocks_editable,
            "hovered_block": st.hovered_block,
            "draft": draft,
            "committed_overlays": st.committed_overlays.len(),
        })
    }
}
