//! Thin UniFFI bridge for the sidebar Page Editor (Edit Mode M2). All state and decisions live in `recto_app::page_editor`.

use crate::AppCore;
use crate::menus::MenuEntry;
pub use recto_app::page_editor::{PageClipboardOffer, PageEditorCaps, PageEditorLabels, PageEditorView, PageThumbRow};
use std::sync::Arc;

#[uniffi::remote(Record)]
pub struct PageEditorCaps {
    pub can_edit: bool,
    pub can_copy: bool,
    pub can_paste: bool,
    pub can_delete: bool,
    pub can_move_up: bool,
    pub can_move_down: bool,
    pub thumbs_visible: bool,
}

#[uniffi::remote(Record)]
pub struct PageEditorLabels {
    pub undo_title: String,
    pub redo_title: String,
    pub edit_mode_title: String,
    pub contents_tab_title: String,
    pub pages_tab_title: String,
}

#[uniffi::remote(Record)]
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

#[uniffi::remote(Record)]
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

#[uniffi::remote(Record)]
pub struct PageClipboardOffer {
    pub token: String,
    pub pdf_bytes: Vec<u8>,
}

#[uniffi::export]
pub fn page_editor_view(core: &Arc<AppCore>) -> PageEditorView {
    core.inner.tools.page_editor().view()
}

#[uniffi::export]
pub fn page_editor_thumbs(core: &Arc<AppCore>, first: u32, count: u32, max_edge: u16) -> Vec<PageThumbRow> {
    let eng = core.inner.panes.reading_engine(&core.inner.engine);
    core.inner.tools.page_editor().thumbs_for_engine(&eng, first, count, max_edge)
}

#[uniffi::export]
pub fn page_editor_context_menu(core: &Arc<AppCore>, page: u32) -> Vec<MenuEntry> {
    core.inner.tools.page_editor().context_menu(page)
}

#[uniffi::export]
pub fn page_editor_take_clipboard_offer(core: &Arc<AppCore>) -> Option<PageClipboardOffer> {
    core.inner.tools.page_editor().take_clipboard_offer()
}

#[uniffi::export]
pub fn text_editor_overlay_json(core: &Arc<AppCore>) -> String {
    recto_app::text_editor::overlay_json_for_engine(core.inner.tools.text_editor(), &core.inner.panes.reading_engine(&core.inner.engine))
}

#[uniffi::export]
pub fn text_editor_take_clipboard(core: &Arc<AppCore>) -> Option<String> {
    core.inner.tools.text_editor().take_clipboard_text()
}

#[uniffi::export]
pub fn text_editor_font_bytes(core: &Arc<AppCore>, font_key: String) -> Option<Vec<u8>> {
    core.inner.tools.text_editor().font_bytes(&font_key)
}
