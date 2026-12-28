//! **M5 page-editor actions & compact run-set helpers (`recto-app::page_editor_ops`).**
//! Split out of `page_editor.rs` to keep each file focused and below the 1,500-line ratchet budget (guide §2.8).

use crate::page_editor::PageEditor;
use recto_agent::commands::extract::PageExtract;
use recto_agent::commands::image_page::PageInsertImage;
use recto_agent::commands::transfer::PageTransfer;
use recto_agent::{Command, TabRef};
use recto_session::TabId;
use std::path::PathBuf;

pub(crate) fn is_page_grid(editor: &PageEditor) -> bool {
    editor.lock().mode.page_grid
}

pub(crate) fn set_page_overrides(editor: &PageEditor, tab: TabId, overrides: std::collections::BTreeMap<u32, recto_reader::tiles::PageOverride>) -> bool {
    let mut s = editor.lock();
    if s.sel.tab != Some(tab) {
        return false;
    }
    if s.page_overrides == overrides {
        return false;
    }
    s.page_overrides = overrides;
    s.version = s.version.saturating_add(1);
    true
}

pub(crate) fn crop_apply_all(editor: &PageEditor) -> bool {
    editor.lock().mode.crop_apply_all
}

pub(crate) fn toggle_crop_apply_all(editor: &PageEditor) -> bool {
    let mut s = editor.lock();
    s.mode.crop_apply_all = !s.mode.crop_apply_all;
    s.version = s.version.saturating_add(1);
    s.mode.crop_apply_all
}

pub(crate) fn request_place_box(editor: &PageEditor, origin_tab: TabId) {
    let mut s = editor.lock();
    s.mode.pending_place_box = Some(origin_tab);
}

pub(crate) fn take_place_box_request(editor: &PageEditor) -> Option<TabId> {
    let mut s = editor.lock();
    s.mode.pending_place_box.take()
}

/// Rust-owned pending file-panel request (Insert Image / Extract Pages) pinned to the originating tab,
/// selection/context page, and map revision until the async file panel completes or cancels (Astra M5 B9).
#[derive(Clone, Debug)]
pub(crate) struct PendingDialogRequest {
    pub kind: String,
    pub tab: TabId,
    pub map_version: u64,
    pub explicit_page: Option<u32>,
    pub selected_runs: Vec<(u32, u32)>,
    pub insert_at: u32,
    pub acknowledged: bool,
}

pub(crate) fn request_dialog(editor: &PageEditor, kind: &str, explicit_page: Option<u32>) {
    let mut s = editor.lock();
    let Some(tab) = s.sel.tab else { return };
    let insert_at = s.sel.active_page.min(s.sel.page_count.saturating_sub(1)).saturating_add(2);
    s.mode.pending_dialog = Some(PendingDialogRequest {
        kind: kind.to_owned(),
        tab,
        map_version: s.map_version,
        explicit_page,
        selected_runs: s.sel.selected.clone(),
        insert_at,
        acknowledged: false,
    });
    s.version = s.version.saturating_add(1);
}

pub(crate) fn peek_dialog(editor: &PageEditor) -> Option<String> {
    editor
        .lock()
        .mode
        .pending_dialog
        .as_ref()
        .filter(|req| !req.acknowledged)
        .map(|req| req.kind.clone())
}

pub(crate) fn ack_dialog(editor: &PageEditor) -> bool {
    let mut s = editor.lock();
    if let Some(ref mut req) = s.mode.pending_dialog
        && !req.acknowledged
    {
        req.acknowledged = true;
        s.version = s.version.saturating_add(1);
        return true;
    }
    false
}

pub(crate) fn clear_dialog(editor: &PageEditor) -> bool {
    let mut s = editor.lock();
    let had = s.mode.pending_dialog.take().is_some();
    if had {
        s.version = s.version.saturating_add(1);
    }
    had
}

pub(crate) fn insert_image_command(editor: &PageEditor, path: PathBuf) -> Option<Command> {
    let s = editor.lock();
    let tab = s.sel.tab?;
    if !s.mode.can_edit || !s.mode.edit_mode {
        return None;
    }
    // B9: Validate the originating tab & revision captured when the Insert Image panel opened!
    let at = if let Some(ref req) = s.mode.pending_dialog {
        if req.kind != "insert_image" || req.tab != tab || req.map_version != s.map_version {
            return None;
        }
        req.insert_at.min(s.sel.page_count.saturating_add(1))
    } else {
        s.sel.active_page.min(s.sel.page_count.saturating_sub(1)).saturating_add(2)
    };
    Some(
        PageInsertImage {
            tab: TabRef::Id(tab),
            path,
            at: Some(at),
            fit: Some("median".into()),
        }
        .into(),
    )
}

pub(crate) fn extract_command(editor: &PageEditor, out: PathBuf, replace: bool) -> Option<Command> {
    let s = editor.lock();
    let tab = s.sel.tab?;
    if !s.mode.can_edit || !s.mode.edit_mode {
        return None;
    }
    // B9: Honor the exact originating tab, revision, and context-menu page/selection pinned when Extract opened!
    let pages = if let Some(ref req) = s.mode.pending_dialog {
        if req.kind != "extract" || req.tab != tab || req.map_version != s.map_version {
            return None;
        }
        if let Some(p) = req.explicit_page {
            if runs_contains(&req.selected_runs, p) && !req.selected_runs.is_empty() {
                runs_format(&req.selected_runs)
            } else {
                p.saturating_add(1).to_string()
            }
        } else if !req.selected_runs.is_empty() {
            runs_format(&req.selected_runs)
        } else {
            crate::page_editor::target_spec_for(&s, None)?
        }
    } else {
        crate::page_editor::target_spec_for(&s, None)?
    };
    Some(
        PageExtract {
            tab: TabRef::Id(tab),
            pages,
            out,
            replace,
        }
        .into(),
    )
}

pub(crate) fn transfer_command(editor: &PageEditor, from_tab: u32, to_tab: u32, expected_map_version: u64) -> Option<Command> {
    let s = editor.lock();
    let tab = s.sel.tab?;
    if tab.0 != from_tab || to_tab == 0 || to_tab == from_tab || s.map_version != expected_map_version {
        return None;
    }
    if !s.mode.can_edit || !s.mode.edit_mode {
        return None;
    }
    let pages = crate::page_editor::target_spec_for(&s, None)?;
    Some(
        PageTransfer {
            from: TabRef::Id(tab),
            pages,
            to: TabRef::Id(TabId(to_tab)),
            at: None,
        }
        .into(),
    )
}

// ---------------------------------------------------------------------------
// Compact run-set helpers (0-based `(start, len)` runs — O(runs) time & space)
// ---------------------------------------------------------------------------

pub(crate) fn range_run(a: u32, b: u32) -> (u32, u32) {
    let lo = a.min(b);
    let hi = a.max(b);
    (lo, hi.saturating_sub(lo).saturating_add(1))
}

pub(crate) fn runs_contains(runs: &[(u32, u32)], page: u32) -> bool {
    runs.iter().any(|&(s, len)| page >= s && page < s.saturating_add(len))
}

pub(crate) fn runs_count(runs: &[(u32, u32)]) -> u32 {
    runs.iter().map(|&(_, len)| len).fold(0u32, u32::saturating_add)
}

pub(crate) fn runs_first(runs: &[(u32, u32)]) -> Option<u32> {
    runs.first().map(|&(s, _)| s)
}

pub(crate) fn runs_last_end(runs: &[(u32, u32)]) -> Option<u32> {
    runs.last().map(|&(s, len)| s.saturating_add(len))
}

pub(crate) fn count_before_gap(runs: &[(u32, u32)], gap: u32) -> u32 {
    runs.iter()
        .map(|&(s, len)| if gap <= s { 0 } else { gap.saturating_sub(s).min(len) })
        .fold(0u32, u32::saturating_add)
}

pub(crate) fn normalize_runs(mut runs: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    runs.retain(|&(_, len)| len > 0);
    runs.sort_unstable_by_key(|&(s, _)| s);
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(runs.len());
    for (s, len) in runs {
        if let Some(last) = out.last_mut() {
            let last_end = last.0.saturating_add(last.1);
            if s <= last_end {
                let end = last_end.max(s.saturating_add(len));
                last.1 = end.saturating_sub(last.0);
                continue;
            }
        }
        out.push((s, len));
    }
    out
}

pub(crate) fn runs_insert(runs: &[(u32, u32)], page: u32) -> Vec<(u32, u32)> {
    let mut next = runs.to_vec();
    next.push((page, 1));
    normalize_runs(next)
}

pub(crate) fn runs_remove(runs: &[(u32, u32)], page: u32) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(runs.len() + 1);
    for &(s, len) in runs {
        let end = s.saturating_add(len);
        if page < s || page >= end {
            out.push((s, len));
        } else {
            if page > s {
                out.push((s, page - s));
            }
            if page + 1 < end {
                out.push((page + 1, end - (page + 1)));
            }
        }
    }
    out
}

pub(crate) fn clamp_runs(runs: &[(u32, u32)], page_count: u32) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(runs.len());
    for &(s, len) in runs {
        if s >= page_count {
            continue;
        }
        let clipped = len.min(page_count.saturating_sub(s));
        if clipped > 0 {
            out.push((s, clipped));
        }
    }
    normalize_runs(out)
}

/// Formats normalized 0-based runs into a 1-based CLI page-range string (`"2"`, `"2-4"`, `"2,4-6,9"`).
#[must_use]
pub fn runs_format(runs: &[(u32, u32)]) -> String {
    runs.iter()
        .filter(|&&(_, len)| len > 0)
        .map(|&(s, len)| {
            let first = s.saturating_add(1);
            if len == 1 {
                first.to_string()
            } else {
                format!("{first}-{}", s.saturating_add(len))
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}
