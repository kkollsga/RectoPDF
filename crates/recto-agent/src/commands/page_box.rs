//! **Edit Mode M5 lossless page-box commands:** `page box-info` (`ReadOnly`) and `page box` (`Control`).
//!
//! One command, one executor (AGENTS.md Rule 4): powers CLI, socket, and Edit Mode's Crop tool for
//! uncropping clipped off-page content (Fit to Content), swapping portrait ↔ landscape `/MediaBox`,
//! resetting `/CropBox`, explicit crop/expand boxes, edge insets, and lossless content shift.

use super::{Cmd, Cx, row_access};
use crate::Code;
use crate::actor::Stake;
use crate::human::edit_state;
use crate::page_clipboard::PinnedTarget;
use crate::table::{Access, Arg, BASE, GROUP_EDIT, Kind, PAGE, Spec, TAB};
use crate::{AgentError, Level, Runs, SessionAccess, TabRef, edit_state_json, edits_changed, exit, one_based, parse_page_runs, select};
use recto_core::page_box::{
    IsoPaperSize, PageBoxAction, PageBoxEdit, PageBoxInfo as CoreBoxInfo, StandardPreset, compute_box_edit, inspect_page_box, modal_standard_page_size,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

fn parse_csv_f32<const N: usize>(raw: &str, flag: &str) -> Result<[f32; N], AgentError> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != N {
        return Err(AgentError::new(
            Code::USAGE,
            format!("`{flag}` needs {N} comma-separated numbers in PDF points."),
            exit::USAGE,
        ));
    }
    let mut out = [0.0f32; N];
    for (i, p) in parts.iter().enumerate() {
        let v: f32 = p
            .parse()
            .map_err(|_| AgentError::new(Code::USAGE, format!("`{flag}` contains an invalid number."), exit::USAGE))?;
        if !v.is_finite() {
            return Err(AgentError::new(Code::USAGE, format!("`{flag}` values must be finite."), exit::USAGE));
        }
        out[i] = v;
    }
    Ok(out)
}

enum BoxSource {
    File {
        path: PathBuf,
        stamp: Option<recto_platform::FileStamp>,
        file_page: u32,
    },
    Blank([f32; 2]),
}

fn open_verified_reader(
    path: &std::path::Path,
    expected_stamp: Option<recto_platform::FileStamp>,
    password: Option<&[u8]>,
) -> Result<recto_core::page_id::IndexedReader, AgentError> {
    let file = recto_platform::document_file::open(path).map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "This PDF couldn't be opened.", exit::FAILED))?;
    if let Some(expected) = expected_stamp {
        let opened =
            recto_platform::open_file_stamp(&file).map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "This PDF couldn't be checked.", exit::FAILED))?;
        if !opened.same_contents(expected) || opened.inode != expected.inode || opened.device != expected.device {
            return Err(AgentError::new(
                Code::CHANGED,
                "The PDF file changed on disk, so page boxes weren't read.",
                exit::FAILED,
            ));
        }
    }
    recto_core::save::open_file_for_save_with_password(file, password).map_err(|e| AgentError::new(Code::lower(e.code()), e.message(), exit::FAILED))
}

type ResolvedBoxTarget = (recto_session::TabId, BoxSource, Option<PageBoxEdit>, Vec<[f32; 4]>);

fn resolve_page_source<A: SessionAccess>(access: &A, actor: crate::Actor, tab_ref: &TabRef, pos: u32) -> Result<ResolvedBoxTarget, AgentError> {
    access.with(|s| {
        let id = select(s, tab_ref)?;
        let rec = s
            .tabs()
            .tab(id)
            .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
        if rec.renderer_only {
            return Err(AgentError::new(
                Code::RENDERER_ONLY,
                "This PDF can't be inspected for page boxes.",
                exit::FAILED,
            ));
        }
        if rec.is_doclang() {
            return Err(AgentError::new(Code::DOCLANG_READ_ONLY, "This document isn't a PDF yet.", exit::FAILED));
        }
        if !actor.sees_protected() && s.tabs().withheld_from_agents(id) {
            return Err(crate::protected_refusal());
        }
        let page_count = s.pages().count(id);
        if pos >= page_count {
            return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED));
        }
        let own_path = s
            .tabs()
            .path_of(id)
            .ok_or_else(|| AgentError::new(Code::OUTSIDE_QUIET_RUN, recto_session::confined::OUTSIDE_WORDS, exit::FAILED))?;
        let own_stamp = s.tabs().own_stamp(id);
        let extra_rects: Vec<[f32; 4]> = s
            .lists()
            .get(id)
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
        match s.lists().get(id) {
            None => Ok((
                id,
                BoxSource::File {
                    path: own_path,
                    stamp: own_stamp,
                    file_page: pos,
                },
                None,
                extra_rects,
            )),
            Some(edits) => {
                let slot = *edits
                    .slots()
                    .get(pos as usize)
                    .ok_or_else(|| AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED))?;
                let staged = recto_session::edit::page_box::for_position(edits, pos);
                if slot.source == 0 {
                    Ok((
                        id,
                        BoxSource::File {
                            path: own_path,
                            stamp: own_stamp,
                            file_page: slot.page,
                        },
                        staged,
                        extra_rects,
                    ))
                } else {
                    let added = edits
                        .added_sources()
                        .get(usize::from(slot.source) - 1)
                        .ok_or_else(|| AgentError::new(Code::INTERNAL, "Page source is missing.", exit::FAILED))?;
                    let src = if let Some(b) = added.blank {
                        BoxSource::Blank(b.to_pt())
                    } else {
                        BoxSource::File {
                            path: added.path.to_path_buf(),
                            stamp: added.stamp,
                            file_page: slot.page,
                        }
                    };
                    Ok((id, src, staged, extra_rects))
                }
            }
        }
    })
}

fn inspect_box_source(src: &BoxSource, persons_keys: Option<&crate::keys::PersonsKeys>, extra_rects: &[[f32; 4]]) -> Result<CoreBoxInfo, AgentError> {
    let mut info = match src {
        BoxSource::Blank([w, h]) => CoreBoxInfo {
            media_box: [0.0, 0.0, *w, *h],
            crop_box: None,
            visible_box: [0.0, 0.0, *w, *h],
            content_bounds: None,
            has_clipped_content: false,
            has_crop: false,
            rotate_deg: 0,
            user_unit: 1.0,
            complete: true,
        },
        BoxSource::File { path, stamp, file_page } => {
            let pw = persons_keys.zip(*stamp).and_then(|(k, st)| k.for_identity((st.device, st.inode)));
            let reader = open_verified_reader(path, *stamp, pw.as_deref().map(recto_core::Password::bytes))?;
            inspect_page_box(&reader, *file_page as usize).map_err(|e| AgentError::new(Code::FILE_UNREADABLE, e.to_string(), exit::FAILED))?
        }
    };
    if !extra_rects.is_empty() {
        recto_core::page_box::expand_bounds_with_boxes(&mut info, extra_rects);
    }
    Ok(info)
}

/// Compact unique source descriptor snapshotted once under the session lock (zero per-page PathBuf cloning — Astra S7).
enum UniqueBoxSource {
    File { path: PathBuf, stamp: Option<recto_platform::FileStamp> },
    Blank([f32; 2]),
}

/// Compact per-page entry for modal standard-size computation (16 bytes/slot, zero PathBuf cloning — Astra S6 + S7).
struct ModalSlotEntry {
    source_idx: u16,
    file_page: u32,
    staged_vis_pt: Option<[f32; 2]>,
}

struct ModalSnapshot {
    sources: Vec<UniqueBoxSource>,
    slots: Vec<ModalSlotEntry>,
}

type BoxSourceItem = (u32, BoxSource, Option<PageBoxEdit>, Vec<[f32; 4]>, u8);
type BoxComputation = (Vec<(u32, Option<PageBoxEdit>)>, Option<[f32; 4]>);

enum ResolvedBoxAction {
    Direct(PageBoxAction),
    Preset(StandardPreset),
}

fn slot_source_and_staged<L: recto_session::DocLoader>(
    s: &recto_session::Session<L>,
    id: recto_session::TabId,
    pos: u32,
    own_path: &std::path::Path,
    own_stamp: Option<recto_platform::FileStamp>,
) -> (BoxSource, Option<PageBoxEdit>, u8) {
    let view_turns = s.tabs().tab(id).map_or(0, |r| r.view_rotation % 4);
    match s.lists().get(id) {
        None => (
            BoxSource::File {
                path: own_path.to_path_buf(),
                stamp: own_stamp,
                file_page: pos,
            },
            None,
            view_turns & 3,
        ),
        Some(edits) => {
            let slot = edits.slots()[pos as usize];
            let staged = recto_session::edit::page_box::for_position(edits, pos);
            let src = if slot.source == 0 {
                BoxSource::File {
                    path: own_path.to_path_buf(),
                    stamp: own_stamp,
                    file_page: slot.page,
                }
            } else {
                let added = &edits.added_sources()[usize::from(slot.source) - 1];
                if let Some(b) = added.blank {
                    BoxSource::Blank(b.to_pt())
                } else {
                    BoxSource::File {
                        path: added.path.to_path_buf(),
                        stamp: added.stamp,
                        file_page: slot.page,
                    }
                }
            };
            (src, staged, slot.quarter_turns.wrapping_add(view_turns) & 3)
        }
    }
}

/// Captures unique source paths ONCE and compact slot indices (including staged visible box sizes) under lock (Astra S6 + S7).
fn collect_modal_snapshot<L: recto_session::DocLoader>(
    s: &recto_session::Session<L>,
    id: recto_session::TabId,
    count: u32,
    own_path: &std::path::Path,
    own_stamp: Option<recto_platform::FileStamp>,
) -> ModalSnapshot {
    let cap = (count as usize).min(recto_core::blank::MAX_MEDIAN_PAGES);
    let mut sources = vec![UniqueBoxSource::File {
        path: own_path.to_path_buf(),
        stamp: own_stamp,
    }];
    let slots = match s.lists().get(id) {
        None => (0..cap as u32)
            .map(|p| ModalSlotEntry {
                source_idx: 0,
                file_page: p,
                staged_vis_pt: None,
            })
            .collect(),
        Some(edits) => {
            for added in edits.added_sources() {
                if let Some(b) = added.blank {
                    sources.push(UniqueBoxSource::Blank(b.to_pt()));
                } else {
                    sources.push(UniqueBoxSource::File {
                        path: added.path.to_path_buf(),
                        stamp: added.stamp,
                    });
                }
            }
            (0..cap as u32)
                .map(|p| {
                    let slot = edits.slots()[p as usize];
                    let staged_vis_pt = recto_session::edit::page_box::for_position(edits, p).map(|e| {
                        let v = e.visible_box_pt();
                        [(v[2] - v[0]).abs(), (v[3] - v[1]).abs()]
                    });
                    ModalSlotEntry {
                        source_idx: slot.source,
                        file_page: slot.page,
                        staged_vis_pt,
                    }
                })
                .collect()
        }
    };
    ModalSnapshot { sources, slots }
}

/// Computes the document's modal standard page size `[short_pt, long_pt]` across all surviving pages' displayed
/// physical dimensions (`MediaBox ∩ CropBox`, staged boxes, blanks, and `/UserUnit`) outside the session lock (Astra S6 + S7).
fn compute_modal_standard_size(snap: ModalSnapshot, persons_keys: Option<&crate::keys::PersonsKeys>) -> Result<[f32; 2], AgentError> {
    use recto_core::page_box::inspect_page_entry_geometry;
    let mut sizes: Vec<[f32; 2]> = Vec::with_capacity(snap.slots.len());
    type SourceSlots = Vec<(u32, Option<[f32; 2]>)>;
    let mut by_source: HashMap<u16, SourceSlots> = HashMap::new();
    for entry in snap.slots {
        match snap.sources.get(usize::from(entry.source_idx)) {
            Some(UniqueBoxSource::Blank(sz)) => sizes.push(entry.staged_vis_pt.unwrap_or(*sz)),
            Some(UniqueBoxSource::File { .. }) => {
                by_source.entry(entry.source_idx).or_default().push((entry.file_page, entry.staged_vis_pt));
            }
            None => {}
        }
    }
    let mut source_ids: Vec<u16> = by_source.keys().copied().collect();
    source_ids.sort_unstable();
    for src_idx in source_ids {
        let Some(UniqueBoxSource::File { path, stamp }) = snap.sources.get(usize::from(src_idx)) else {
            continue;
        };
        let Some(items) = by_source.remove(&src_idx) else {
            continue;
        };
        let pw = persons_keys.zip(*stamp).and_then(|(k, st)| k.for_identity((st.device, st.inode)));
        let reader = open_verified_reader(path, *stamp, pw.as_deref().map(recto_core::Password::bytes))?;
        let map = reader
            .page_map()
            .map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "This PDF couldn't be read.", exit::FAILED))?;
        for (file_page, staged_vis) in items {
            if let Some(entry) = map.get(file_page as usize)
                && let Ok(info) = inspect_page_entry_geometry(&reader, entry)
            {
                let unit = if info.user_unit.is_finite() && info.user_unit > 0.0 {
                    info.user_unit
                } else {
                    1.0
                };
                let (raw_w, raw_h) = match staged_vis {
                    Some([sw, sh]) => (sw, sh),
                    None => (
                        (info.visible_box[2] - info.visible_box[0]).abs(),
                        (info.visible_box[3] - info.visible_box[1]).abs(),
                    ),
                };
                let (w, h) = (raw_w * unit, raw_h * unit);
                if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
                    sizes.push([w, h]);
                }
            }
        }
    }
    Ok(modal_standard_page_size(&sizes))
}

fn compute_box_edits_off_lock(
    sources: Vec<BoxSourceItem>,
    action: ResolvedBoxAction,
    modal_snap: Option<ModalSnapshot>,
    persons_keys: Option<&crate::keys::PersonsKeys>,
) -> Result<BoxComputation, AgentError> {
    use recto_core::page_box::{inspect_page_entry_box, inspect_page_entry_geometry};
    let standard_size = match (&action, modal_snap) {
        (ResolvedBoxAction::Preset(preset), Some(snap)) if preset.paper.is_none() => Some(compute_modal_standard_size(snap, persons_keys)?),
        _ => None,
    };
    let total = sources.len();
    // Always inspect content bounds consistently for both FitContent and Preset regardless of selection size (Astra S5).
    let needs_content = matches!(
        action,
        ResolvedBoxAction::Direct(PageBoxAction::FitContent { .. }) | ResolvedBoxAction::Preset(_)
    );
    let action_for = |extra_turns: u8| match action {
        ResolvedBoxAction::Direct(a) => a,
        ResolvedBoxAction::Preset(preset) => PageBoxAction::StandardOrientation {
            orientation: preset.orientation,
            standard_size_pt: preset
                .paper
                .map(IsoPaperSize::size_pt)
                .or(standard_size)
                .unwrap_or(recto_core::blank::DEFAULT_PAGE_SIZE),
            extra_turns,
        },
    };
    // Group file-backed work by source identity so each source opens ONE verified reader and builds ONE
    // `page_map()` regardless of how many pages (up to 4,096) are selected (Astra M5 S19).
    type BlankGroupItem = (usize, u32, [f32; 2], Option<PageBoxEdit>, Vec<[f32; 4]>, u8);
    type FileGroupItem = (usize, u32, u32, Option<PageBoxEdit>, Vec<[f32; 4]>, u8);
    type FileGroupKey = (PathBuf, Option<(u64, u64, u64, i64)>);
    type OrderedBoxResult = Option<(u32, Option<PageBoxEdit>, [f32; 4])>;
    let mut blank_items: Vec<BlankGroupItem> = Vec::new();
    let mut file_groups: HashMap<FileGroupKey, (Option<recto_platform::FileStamp>, Vec<FileGroupItem>)> = HashMap::new();
    let mut group_order: Vec<FileGroupKey> = Vec::new();
    for (order, (pos, src, staged, extra_rects, turns)) in sources.into_iter().enumerate() {
        match src {
            BoxSource::Blank(sz) => blank_items.push((order, pos, sz, staged, extra_rects, turns)),
            BoxSource::File { path, stamp, file_page } => {
                let key = (path, stamp.map(|s| (s.device, s.inode, s.size, s.mtime_ns)));
                if !file_groups.contains_key(&key) {
                    group_order.push(key.clone());
                }
                file_groups
                    .entry(key)
                    .or_insert_with(|| (stamp, Vec::new()))
                    .1
                    .push((order, pos, file_page, staged, extra_rects, turns));
            }
        }
    }

    let mut ordered: Vec<OrderedBoxResult> = vec![None; total];
    for (order, pos, [w, h], staged, extra_rects, turns) in blank_items {
        let mut info = CoreBoxInfo {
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
        if needs_content && !extra_rects.is_empty() {
            recto_core::page_box::expand_bounds_with_boxes(&mut info, &extra_rects);
        }
        let edit = compute_box_edit(&info, staged, action_for(turns)).map_err(|e| AgentError::new(Code::BAD_RECT, e.to_string(), exit::FAILED))?;
        let orig_matches = edit.media_box_pt() == info.media_box && edit.crop_box_pt() == info.crop_box;
        ordered[order] = Some((pos, (!orig_matches).then_some(edit), edit.visible_box_pt()));
    }

    // Open at most ONE reader + page_map at a time across all grouped sources.
    for key in group_order {
        let Some((stamp, items)) = file_groups.remove(&key) else {
            continue;
        };
        let pw = persons_keys.zip(stamp).and_then(|(k, st)| k.for_identity((st.device, st.inode)));
        let reader = open_verified_reader(&key.0, stamp, pw.as_deref().map(recto_core::Password::bytes))?;
        let map = reader
            .page_map()
            .map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "This PDF couldn't be read.", exit::FAILED))?;
        for (order, pos, file_page, staged, extra_rects, turns) in items {
            let entry = map
                .get(file_page as usize)
                .ok_or_else(|| AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED))?;
            let mut info = if needs_content {
                inspect_page_entry_box(&reader, entry)
            } else {
                inspect_page_entry_geometry(&reader, entry)
            }
            .map_err(|e| AgentError::new(Code::FILE_UNREADABLE, e.to_string(), exit::FAILED))?;
            if needs_content && !extra_rects.is_empty() {
                recto_core::page_box::expand_bounds_with_boxes(&mut info, &extra_rects);
            }
            let edit = compute_box_edit(&info, staged, action_for(turns)).map_err(|e| AgentError::new(Code::BAD_RECT, e.to_string(), exit::FAILED))?;
            let orig_matches = edit.media_box_pt() == info.media_box && edit.crop_box_pt() == info.crop_box;
            ordered[order] = Some((pos, (!orig_matches).then_some(edit), edit.visible_box_pt()));
        }
    }

    let mut computed: Vec<(u32, Option<PageBoxEdit>)> = Vec::with_capacity(total);
    let mut first_box: Option<[f32; 4]> = None;
    for item in ordered.into_iter().flatten() {
        if first_box.is_none() {
            first_box = Some(item.2);
        }
        computed.push((item.0, item.1));
    }
    Ok((computed, first_box))
}

fn box_info_json(tab: recto_session::TabId, page: u32, info: &CoreBoxInfo, staged: Option<PageBoxEdit>) -> Value {
    let eff_media = staged.map_or(info.media_box, |e| e.media_box_pt());
    let eff_crop = staged.map_or(info.crop_box, |e| e.crop_box_pt());
    let eff_vis = staged.map_or(info.visible_box, |e| e.visible_box_pt());
    let eff_clipped = info.content_bounds.is_some_and(|cb| {
        cb[0] < eff_vis[0] - recto_core::page_box::CLIPPED_TOLERANCE_PT
            || cb[1] < eff_vis[1] - recto_core::page_box::CLIPPED_TOLERANCE_PT
            || cb[2] > eff_vis[2] + recto_core::page_box::CLIPPED_TOLERANCE_PT
            || cb[3] > eff_vis[3] + recto_core::page_box::CLIPPED_TOLERANCE_PT
    });
    json!({
        "tab": tab.0,
        "page": page + 1,
        "media_box": eff_media,
        "crop_box": eff_crop,
        "visible_box": eff_vis,
        "content_bounds": info.content_bounds,
        "has_clipped_content": eff_clipped,
        "has_crop": eff_crop.is_some(),
        "rotate_deg": info.rotate_deg,
        "staged": staged.is_some(),
    })
}

// ---------------------------------------------------------------------------
// `page box-info <page>`
// ---------------------------------------------------------------------------

/// Inspects a page's `/MediaBox`, `/CropBox`, and drawn content bounds (detecting clipped off-page content).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageBoxInfo {
    #[serde(default)]
    pub tab: TabRef,
    pub page: u32,
}

impl Cmd for PageBoxInfo {
    const TAG: &'static str = "page_box_info";
    const ROWS: &'static [Spec] = ROWS_PAGE_BOX_INFO;
    const DRAWS: bool = true;
    const READS_PAGES: bool = true;
    const PROTECTED_OK: bool = false;
    const ABOUT: super::About = super::About::Its;
    const WAITS: bool = true;
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::No
    }
    fn tab(&self) -> Option<&TabRef> {
        Some(&self.tab)
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        json!({ "tab": super::log_tab(&self.tab), "page": self.page })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let pos = one_based(self.page)?;
        let (id, src, staged, extra_rects) = resolve_page_source(cx.access, cx.actor, &self.tab, pos)?;
        let keys = cx.access.persons_keys(cx.actor);
        let info = inspect_box_source(&src, keys.as_ref(), &extra_rects)?;
        Ok(box_info_json(id, pos, &info, staged))
    }
    fn human(data: &Value) -> String {
        let page = data["page"].as_u64().unwrap_or(1);
        let clipped = if data["has_clipped_content"] == true {
            " (content clipped off-page)"
        } else {
            ""
        };
        format!("Page {page} box: {:?}{clipped}.", data["visible_box"])
    }
}

pub(crate) const ROWS_PAGE_BOX_INFO: &[Spec] = &[Spec {
    name: "page box-info",
    tag: "page_box_info",
    group: GROUP_EDIT,
    access: Access::At(Level::ReadOnly),
    summary: "Inspects a page's MediaBox, CropBox, and actual drawn content bounds (detecting content clipped outside the page box).",
    args: &[PAGE, TAB],
    data: "`{ tab, page, media_box, crop_box, visible_box, content_bounds, has_clipped_content, has_crop, rotate_deg, staged }`.",
    examples: &["recto page box-info --page 1"],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `page box <pages> ...`
// ---------------------------------------------------------------------------

/// Losslessly crops, uncrops, fits to content, swaps orientation, resets crop, or shifts page boxes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageBox {
    #[serde(default)]
    pub tab: TabRef,
    pub pages: String,
    #[serde(default)]
    pub fit_content: bool,
    #[serde(default)]
    pub margin: Option<String>,
    #[serde(default)]
    pub swap_orientation: bool,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub reset: bool,
    #[serde(default)]
    pub r#box: Option<String>,
    #[serde(default)]
    pub inset: Option<String>,
    #[serde(default)]
    pub shift: Option<String>,
}

impl PageBox {
    fn resolve_action(&self) -> Result<ResolvedBoxAction, AgentError> {
        let count = usize::from(self.fit_content)
            + usize::from(self.swap_orientation)
            + usize::from(self.preset.is_some())
            + usize::from(self.reset)
            + usize::from(self.r#box.is_some())
            + usize::from(self.inset.is_some())
            + usize::from(self.shift.is_some());
        if count != 1 {
            return Err(AgentError::new(
                Code::USAGE,
                "Choose exactly one action: `--fit-content`, `--preset`, `--swap-orientation`, `--reset`, `--box`, `--inset`, or `--shift`.",
                exit::USAGE,
            ));
        }
        if self.fit_content {
            let margin_pt = match &self.margin {
                None => 0.0,
                Some(raw) => raw
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| AgentError::new(Code::USAGE, "`--margin` must be a number in PDF points between -1000 and 1000.", exit::USAGE))?,
            };
            if !margin_pt.is_finite() || !(-1_000.0..=1_000.0).contains(&margin_pt) {
                return Err(AgentError::new(
                    Code::USAGE,
                    "`--margin` must be a finite number between -1000 and 1000 pt.",
                    exit::USAGE,
                ));
            }
            Ok(ResolvedBoxAction::Direct(PageBoxAction::FitContent { margin_pt }))
        } else if let Some(ref raw) = self.preset {
            let preset = StandardPreset::from_name(raw).ok_or_else(|| {
                AgentError::new(
                    Code::USAGE,
                    "`--preset` must be `portrait`, `landscape`, `a5`, `a4`, `a3`, or `<a5|a4|a3>-<portrait|landscape>`.",
                    exit::USAGE,
                )
            })?;
            Ok(ResolvedBoxAction::Preset(preset))
        } else if self.swap_orientation {
            Ok(ResolvedBoxAction::Direct(PageBoxAction::SwapOrientation))
        } else if self.reset {
            Ok(ResolvedBoxAction::Direct(PageBoxAction::ResetCrop))
        } else if let Some(ref raw) = self.r#box {
            Ok(ResolvedBoxAction::Direct(PageBoxAction::SetBox(parse_csv_f32::<4>(raw, "--box")?)))
        } else if let Some(ref raw) = self.inset {
            let [top, right, bottom, left] = parse_csv_f32::<4>(raw, "--inset")?;
            Ok(ResolvedBoxAction::Direct(PageBoxAction::Inset { top, right, bottom, left }))
        } else {
            let [dx, dy] = parse_csv_f32::<2>(self.shift.as_deref().unwrap_or(""), "--shift")?;
            Ok(ResolvedBoxAction::Direct(PageBoxAction::Shift { dx, dy }))
        }
    }
}

impl Cmd for PageBox {
    const TAG: &'static str = "page_box";
    const ROWS: &'static [Spec] = ROWS_PAGE_BOX;
    const DRAWS: bool = true;
    const READS_PAGES: bool = true;
    const PROTECTED_OK: bool = false;
    const ABOUT: super::About = super::About::Its;
    const WAITS: bool = true;
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::No
    }
    fn tab(&self) -> Option<&TabRef> {
        Some(&self.tab)
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        // Log only canonical preset values or a fixed marker so untrusted socket strings never enter activity logs (Astra M3).
        let preset_log = self
            .preset
            .as_deref()
            .map(|raw| StandardPreset::from_name(raw).map_or("<invalid>", StandardPreset::canonical_name));
        json!({
            "tab": super::log_tab(&self.tab),
            "pages": crate::clean_range(&self.pages),
            "fit_content": self.fit_content,
            "preset": preset_log,
            "swap_orientation": self.swap_orientation,
            "reset": self.reset,
        })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let action = self.resolve_action()?;
        let wants_modal = matches!(action, ResolvedBoxAction::Preset(p) if p.paper.is_none());
        let (pinned, view_turns_before, positions, sources, modal_pages) = cx.access.with(|s| {
            let id = select(s, &self.tab)?;
            if !cx.actor.sees_protected() && s.tabs().withheld_from_agents(id) {
                return Err(crate::protected_refusal());
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            if let Some(refused) = crate::unfit::refusal(s.notices().fit(id), crate::unfit::Asked::Save) {
                return Err(refused);
            }
            let rec = s
                .tabs()
                .tab(id)
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
            if rec.renderer_only {
                return Err(AgentError::new(Code::RENDERER_ONLY, "This PDF can't be edited.", exit::FAILED));
            }
            if rec.is_doclang() {
                return Err(AgentError::new(Code::DOCLANG_READ_ONLY, "This document isn't a PDF yet.", exit::FAILED));
            }
            let count = s.pages().count(id);
            let runs = if self.pages == "all" {
                vec![(0, count)]
            } else {
                parse_page_runs(&self.pages)?
            };
            // Reject oversized run sets BEFORE expanding positions (Astra M5 S10).
            let mut total_selected = 0u64;
            for &(start, len) in &runs {
                if u64::from(start) + u64::from(len) > u64::from(count) {
                    return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED));
                }
                total_selected = total_selected.saturating_add(u64::from(len));
                if total_selected > recto_session::edit::page_box::MAX_BOX_STEP_ITEMS as u64 {
                    return Err(AgentError::new(
                        Code::TOO_MANY_PAGES,
                        "Too many pages selected for one page-box step.",
                        exit::FAILED,
                    ));
                }
            }
            let mut positions = Vec::with_capacity(total_selected as usize);
            for (start, len) in runs {
                for pos in start..start + len {
                    positions.push(pos);
                }
            }
            let own_path = s
                .tabs()
                .path_of(id)
                .ok_or_else(|| AgentError::new(Code::OUTSIDE_QUIET_RUN, recto_session::confined::OUTSIDE_WORDS, exit::FAILED))?;
            let own_stamp = s.tabs().own_stamp(id);
            let pinned = PinnedTarget::capture(s, id);
            let view_turns_before = rec.view_rotation % 4;
            // Capture compact descriptors under lock (ZERO filesystem I/O inside session lock — Astra M5 S10).
            let mut targets = Vec::with_capacity(positions.len());
            for &pos in &positions {
                let extra_rects: Vec<[f32; 4]> = s
                    .lists()
                    .get(id)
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
                let (src, staged, turns) = slot_source_and_staged(s, id, pos, &own_path, own_stamp);
                targets.push((pos, src, staged, extra_rects, turns));
            }
            let modal_snap = wants_modal.then(|| collect_modal_snapshot(s, id, count, &own_path, own_stamp));
            Ok::<_, AgentError>((pinned, view_turns_before, positions, targets, modal_snap))
        })?;

        // Inspect pages outside the session lock, bounding retained IndexedReaders to at most 4 (S6 + S10).
        let persons_keys = cx.access.persons_keys(cx.actor);
        let (computed, first_box) = compute_box_edits_off_lock(sources, action, modal_pages, persons_keys.as_ref())?;

        let (changed, state) = cx.access.with(|s| {
            let view_turns_now = s.tabs().tab(pinned.tab).map_or(0, |r| r.view_rotation % 4);
            if !pinned.matches(s) || view_turns_now != view_turns_before {
                return Err(AgentError::new(
                    Code::BUSY,
                    "The document changed while measuring page boxes, so no pages were altered.",
                    exit::BUSY,
                ));
            }
            if !cx.actor.sees_protected() && s.tabs().withheld_from_agents(pinned.tab) {
                return Err(crate::protected_refusal());
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(pinned.tab))?;
            cx.actor.note_who_edits(s);
            let mut changed = false;
            s.edit_pages_as(pinned.tab, cx.actor.author(), |edits| {
                changed = edits.set_page_boxes(&computed)?;
                Ok(())
            })
            .map_err(AgentError::from)?;
            if changed {
                cx.events.push(edits_changed(s, pinned.tab));
            }
            Ok::<_, AgentError>((changed, edit_state_json(s, cx.actor, pinned.tab)))
        })?;
        Ok(json!({
            "tab": pinned.tab.0,
            "pages": positions.len(),
            "changed": changed,
            "visible_box": first_box,
            "edits": state,
        }))
    }
    fn human(data: &Value) -> String {
        let n = data["pages"].as_u64().unwrap_or(1);
        let word = if n == 1 { "page" } else { "pages" };
        if data["changed"] == true {
            format!("Updated page box on {n} {word}. {}", edit_state(&data["edits"]))
        } else {
            format!("Page box on {n} {word} was already as requested.")
        }
    }
}

pub(crate) const ROWS_PAGE_BOX: &[Spec] = &[Spec {
    name: "page box",
    tag: "page_box",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Losslessly crops, uncrops (fits to drawn content), swaps portrait/landscape box orientation, resets crop, or shifts the visible page frame.",
    args: &[
        Arg {
            key: "pages",
            flag: None,
            kind: Kind::Text,
            required: true,
            help: "Page number, range, disjoint list (`2,4-6`), or `all`.",
        },
        Arg {
            key: "fit_content",
            flag: Some("--fit-content"),
            kind: Kind::Switch,
            required: false,
            help: "Expand or trim the page box to match actual drawn content bounds (uncrops clipped off-page content).",
        },
        Arg {
            key: "margin",
            flag: Some("--margin"),
            kind: Kind::Text,
            required: false,
            help: "Optional uniform margin in PDF points around content bounds when using `--fit-content`.",
        },
        Arg {
            key: "preset",
            flag: Some("--preset"),
            kind: Kind::Choice(StandardPreset::WORDS),
            required: false,
            help: "Crop or expand directly to `portrait` / `landscape` of the document's standard (modal) page size, or predefined ISO `a5`, `a4`, `a3` (portrait default, or `<size>-landscape`).",
        },
        Arg {
            key: "swap_orientation",
            flag: Some("--swap-orientation"),
            kind: Kind::Switch,
            required: false,
            help: "Swap MediaBox width and height without rotating content (fixes portrait content clipped in landscape box).",
        },
        Arg {
            key: "reset",
            flag: Some("--reset"),
            kind: Kind::Switch,
            required: false,
            help: "Remove CropBox so the full MediaBox is visible.",
        },
        Arg {
            key: "box",
            flag: Some("--box"),
            kind: Kind::Text,
            required: false,
            help: "Explicit visible box `x0,y0,x1,y1` in PDF user-space points.",
        },
        Arg {
            key: "inset",
            flag: Some("--inset"),
            kind: Kind::Text,
            required: false,
            help: "Insets `top,right,bottom,left` in PDF points (positive crops inward; negative expands outward).",
        },
        Arg {
            key: "shift",
            flag: Some("--shift"),
            kind: Kind::Text,
            required: false,
            help: "Losslessly shift visible content by `dx,dy` PDF points.",
        },
        TAB,
    ],
    data: "`{ tab, pages, changed, visible_box, edits }`.",
    examples: &[
        "recto page box 1 --fit-content",
        "recto page box 1 --swap-orientation",
        "recto page box all --inset 36,36,36,36",
    ],
    ..BASE
}];
