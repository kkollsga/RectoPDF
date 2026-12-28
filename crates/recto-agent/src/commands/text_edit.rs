//! **Edit Mode M3 in-place text-editing commands:** `text-edit blocks`, `text-edit preview`, `text-edit replace`,
//! and `text-edit delete`.
//!
//! One command, one executor (AGENTS.md Rule 4): CLI, socket, and the upcoming M4 window UI all execute through
//! these commands, enforcing authority, protected-document gates, owner-edit refusals, reflow overflow checks,
//! and strict privacy (activity logs record only `{ tab, page, block }` — NEVER document or edited text!).

use super::{Cmd, Cx, row_access};
use crate::Code;
use crate::actor::Stake;
use crate::human::edit_state;
use crate::page_clipboard::PinnedTarget;
use crate::table::{Access, Arg, BASE, GROUP_EDIT, Kind, PAGE, Spec, TAB};
use crate::{AgentError, Level, Runs, SessionAccess, TabRef, edit_state_json, edits_changed, exit, one_based, select};
use recto_core::text_edit::{
    BlockKind, EditableBlock, InspectedPageBlocksWithFonts, MAX_EDIT_TEXT_BYTES, MAX_RESOURCE_NAME_BYTES, ReflowLayout, TextColor, TextEditError,
    TextStyleOverride, inspect_open_file_page_blocks_with_fonts, preview_open_file_block_edit_styled,
};
use recto_platform::FileStamp;
use recto_session::edit::text::staged_for_position_styled;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

/// Returns whether `block` matches the strict opaque block anchor format `blk-<16 lowercase hex>`.
fn is_block_id(block: &str) -> bool {
    block
        .strip_prefix("blk-")
        .is_some_and(|hex| hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Safe identifier for activity logging (B7 + S5): never echoes arbitrary caller strings into the log.
fn log_block_id(block: &str) -> &str {
    if is_block_id(block) || recto_core::text_edit::is_added_block_id(block) {
        block
    } else {
        "invalid"
    }
}

/// Parsed character range `START-END` (0-based, end exclusive) for `--chars`.
fn parse_chars_range(raw: &str) -> Result<(usize, usize), AgentError> {
    let bad = || {
        AgentError::new(
            Code::USAGE,
            "That isn't a valid character range. Write `START-END`, counted from 0.",
            exit::USAGE,
        )
    };
    let (a, b) = raw.split_once('-').ok_or_else(bad)?;
    let start: usize = a.parse().map_err(|_| bad())?;
    let end: usize = b.parse().map_err(|_| bad())?;
    if start > end {
        return Err(bad());
    }
    Ok((start, end))
}

fn validate_block_id(block: &str) -> Result<(), AgentError> {
    if !is_block_id(block) {
        return Err(AgentError::new(Code::NO_SUCH_BLOCK, "That isn't a valid text block ID.", exit::NOT_FOUND));
    }
    Ok(())
}

fn validate_replacement_text(text: &str) -> Result<(), AgentError> {
    if text.len() > MAX_EDIT_TEXT_BYTES {
        return Err(AgentError::new(
            Code::TOO_LARGE,
            "That replacement text exceeds the 64 KiB per-block limit.",
            exit::FAILED,
        ));
    }
    Ok(())
}

/// Parses optional CLI/socket `--font`, `--size`, and `--color` style arguments into a validated [`TextStyleOverride`].
pub fn parse_style_override(font: Option<&str>, size: Option<&str>, color: Option<&str>) -> Result<TextStyleOverride, AgentError> {
    let parsed_font = match font {
        None => None,
        Some(f) => {
            let trimmed = f.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_RESOURCE_NAME_BYTES || trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
                return Err(AgentError::new(
                    Code::USAGE,
                    "That isn't a valid font identifier. Use a font ID from `recto text-edit blocks` or `std14:<Name>` / `bundled:Tuffy`.",
                    exit::USAGE,
                ));
            }
            Some(trimmed.to_owned())
        }
    };
    let parsed_size = match size {
        None => None,
        Some(s) => {
            let v: f32 = s.trim().parse().map_err(|_| {
                AgentError::new(
                    Code::USAGE,
                    "That isn't a valid font size. Write a number in points between 4 and 144 (for example `--size 14`).",
                    exit::USAGE,
                )
            })?;
            let tenths = TextStyleOverride::quantize_font_size(v)
                .ok_or_else(|| AgentError::new(Code::USAGE, "Font size must be between 4 and 144 points.", exit::USAGE))?;
            Some(tenths)
        }
    };
    let parsed_color = match color {
        None => None,
        Some(c) => {
            let hex = c.trim().strip_prefix('#').unwrap_or(c.trim());
            if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(AgentError::new(
                    Code::USAGE,
                    "That isn't a valid colour. Write a 6-digit hex RGB value such as `#DC2626`.",
                    exit::USAGE,
                ));
            }
            let rgb = u32::from_str_radix(hex, 16).map_err(|_| AgentError::new(Code::USAGE, "That isn't a valid hex RGB colour.", exit::USAGE))?;
            Some(rgb)
        }
    };
    Ok(TextStyleOverride {
        font: parsed_font,
        font_size_tenths: parsed_size,
        color_rgb: parsed_color,
    })
}

fn color_hex(color: TextColor) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b) = match color {
        TextColor::Gray(v) => {
            let u = byte(v);
            (u, u, u)
        }
        TextColor::Rgb([r, g, b]) => (byte(r), byte(g), byte(b)),
        TextColor::Cmyk([c, m, y, k]) => (byte((1.0 - c) * (1.0 - k)), byte((1.0 - m) * (1.0 - k)), byte((1.0 - y) * (1.0 - k))),
    };
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Snapshot of the single page source needed to inspect blocks outside the session lock.
struct PageSourceSnapshot {
    pinned: PinnedTarget,
    position: u32,
    source_path: Option<PathBuf>,
    source_stamp: Option<FileStamp>,
    source_page: u32,
    use_own_pw: bool,
    persons_keys: Option<crate::keys::PersonsKeys>,
    staged: HashMap<String, (String, TextStyleOverride)>,
}

/// Exact in-process page identity pin for live UI drafts (never serialized on wire/CLI).
/// Combines the materialized [`recto_session::edit::instances::PageInstanceId`] (when active) with the exact
/// `(source, source_page)` slot origin so both non-materialized page moves/deletes AND materialized duplicate
/// copies are distinguished without ambiguity (Astra M4 Round 3 B3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpectedPageTarget {
    pub instance: Option<recto_session::edit::instances::PageInstanceId>,
    pub origin: (u16, u32),
}

impl ExpectedPageTarget {
    /// Captures the live page identity at `position` (0-based) on `tab`.
    pub fn capture<L: recto_session::DocLoader>(s: &recto_session::Session<L>, id: recto_session::TabId, position: u32) -> Option<Self> {
        if position >= s.pages().count(id) {
            return None;
        }
        match s.lists().get(id) {
            None => Some(Self {
                instance: None,
                origin: (0, position),
            }),
            Some(edits) => {
                let slot = edits.slots().get(position as usize)?;
                let instance = recto_session::edit::instances::slot_ids(edits).and_then(|ids| ids.get(position as usize).copied());
                Some(Self {
                    instance,
                    origin: (slot.source, slot.page),
                })
            }
        }
    }

    /// Finds the current slot position of this pinned page on `tab` (and upgrades `instance` if unambiguously materialized).
    pub fn locate<L: recto_session::DocLoader>(self, s: &recto_session::Session<L>, id: recto_session::TabId) -> Option<(u32, Self)> {
        let _ = s.tabs().tab(id)?;
        match s.lists().get(id) {
            None => {
                if self.instance.is_some() || self.origin.0 != 0 {
                    return None;
                }
                let pos = self.origin.1;
                (pos < s.pages().count(id)).then_some((pos, self))
            }
            Some(edits) => {
                if let Some(inst) = self.instance {
                    let pos = recto_session::edit::instances::position_of(edits, inst)?;
                    let slot = edits.slots().get(pos as usize)?;
                    // Materialized `PageInstanceId` is globally unique and preserved across Save's slot origin
                    // renumbering (`edit.rs:857`), so update `origin` to the live slot rather than rejecting it (R6 #2).
                    Some((
                        pos,
                        Self {
                            instance: Some(inst),
                            origin: (slot.source, slot.page),
                        },
                    ))
                } else {
                    let mut matches = edits
                        .slots()
                        .iter()
                        .enumerate()
                        .filter(|(_, sl)| (sl.source, sl.page) == self.origin)
                        .map(|(i, _)| i as u32);
                    let pos = matches.next()?;
                    if matches.next().is_some() {
                        // Ambiguous: multiple slots now share this origin while draft had no materialized instance.
                        return None;
                    }
                    let upgraded_inst = recto_session::edit::instances::slot_ids(edits).and_then(|ids| ids.get(pos as usize).copied());
                    Some((
                        pos,
                        Self {
                            instance: upgraded_inst,
                            origin: self.origin,
                        },
                    ))
                }
            }
        }
    }

    /// Verifies that `position` (0-based) on `tab` still refers to this exact page.
    pub fn matches_at<L: recto_session::DocLoader>(self, s: &recto_session::Session<L>, id: recto_session::TabId, position: u32) -> bool {
        let Some(live) = Self::capture(s, id, position) else {
            return false;
        };
        match (self.instance, live.instance) {
            // Materialized `PageInstanceId` uniquely identifies the exact page even across Save origin renumbering.
            (Some(want), Some(got)) => want == got,
            (Some(_), None) => false,
            (None, None) => live.origin == self.origin,
            (None, Some(_)) => {
                // Only safe when this origin is still unique across the entire document.
                live.origin == self.origin
                    && s.lists()
                        .get(id)
                        .is_some_and(|edits| edits.slots().iter().filter(|sl| (sl.source, sl.page) == self.origin).count() == 1)
            }
        }
    }
}

fn snapshot_page_source<A: SessionAccess>(
    cx: &Cx<'_, A>,
    tab: &TabRef,
    one_based_page: u32,
    check_owner_edits: bool,
    expected_target: Option<ExpectedPageTarget>,
) -> Result<PageSourceSnapshot, AgentError> {
    let position = one_based(one_based_page)?;
    let persons_keys = cx.access.persons_keys(cx.actor);
    cx.access.with(|s| {
        let id = select(s, tab)?;
        // B8: Enforce protected-document gate inside Lock #1 on the exact resolved tab ID (eliminates active-tab switch race).
        if cx.actor.is_agent() && s.tabs().withheld_from_agents(id) {
            return Err(AgentError::new(
                Code::PROTECTED,
                "This document is protected, so an agent can't inspect or edit its text.",
                exit::PROTECTED,
            ));
        }
        if check_owner_edits {
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            if let Some(refused) = crate::unfit::refusal(s.notices().fit(id), crate::unfit::Asked::Save) {
                return Err(refused);
            }
        }
        let rec = s
            .tabs()
            .tab(id)
            .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
        if rec.renderer_only {
            return Err(AgentError::new(
                Code::RENDERER_ONLY,
                "This PDF could only be read by the renderer, so its text can't be edited.",
                exit::FAILED,
            ));
        }
        if rec.is_doclang() {
            return Err(AgentError::new(
                Code::DOCLANG_READ_ONLY,
                "This document isn't a PDF yet, so its text can't be edited directly.",
                exit::FAILED,
            ));
        }
        let page_count = s.pages().count(id);
        if position >= page_count {
            return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED));
        }
        if let Some(want) = expected_target
            && !want.matches_at(s, id, position)
        {
            return Err(AgentError::new(
                Code::CHANGED,
                "That page moved or was deleted while you were editing it.",
                exit::FAILED,
            ));
        }
        let own_path = s
            .tabs()
            .path_of(id)
            .ok_or_else(|| AgentError::new(Code::OUTSIDE_QUIET_RUN, recto_session::confined::OUTSIDE_WORDS, exit::FAILED))?;
        let own_stamp = s.tabs().own_stamp(id);
        let pinned = PinnedTarget::capture(s, id);
        let (source_path, source_stamp, source_page, staged, use_own_pw) = match s.lists().get(id) {
            None => (Some(own_path), own_stamp, position, HashMap::new(), true),
            Some(edits) => {
                let slot = edits
                    .slots()
                    .get(position as usize)
                    .copied()
                    .ok_or_else(|| AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED))?;
                let staged: HashMap<String, (String, TextStyleOverride)> = staged_for_position_styled(edits, position)
                    .into_iter()
                    .map(|(id, text, style)| (id, (text, style)))
                    .collect();
                if slot.source == 0 {
                    (Some(own_path), own_stamp, slot.page, staged, true)
                } else {
                    let added = edits
                        .added_sources()
                        .get(usize::from(slot.source) - 1)
                        .ok_or_else(|| AgentError::new(Code::INTERNAL, "That page's source PDF wasn't found.", exit::FAILED))?;
                    if added.blank.is_some() {
                        (None, None, 0, staged, false)
                    } else {
                        (Some(added.path.to_path_buf()), added.stamp, slot.page, staged, false)
                    }
                }
            }
        };
        Ok(PageSourceSnapshot {
            pinned,
            position,
            source_path,
            source_stamp,
            source_page,
            use_own_pw,
            persons_keys,
            staged,
        })
    })
}

type VerifiedOpenFile = (std::fs::File, Option<std::sync::Arc<recto_core::Password>>);

/// Opens the source PDF ONCE via the document file wall, verifies its open-descriptor identity matches
/// `source_stamp` (failing closed if missing or changed — SF1), and resolves any password for that exact descriptor.
fn open_verified_source(snap: &PageSourceSnapshot) -> Result<Option<VerifiedOpenFile>, AgentError> {
    let Some(path) = snap.source_path.as_deref() else {
        return Ok(None);
    };
    let expected = snap.source_stamp.ok_or_else(|| {
        AgentError::new(
            Code::FILE_CHANGED,
            "That PDF's version isn't known, so its text can't be inspected safely.",
            exit::FAILED,
        )
    })?;
    let file = recto_platform::document_file::open(path)
        .map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "RectoPDF couldn't read that PDF on disk.", exit::FAILED))?;
    let opened = recto_platform::open_file_stamp(&file)
        .map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "RectoPDF couldn't verify that PDF on disk.", exit::FAILED))?;
    if opened != expected {
        return Err(AgentError::new(
            Code::FILE_CHANGED,
            "That PDF changed on disk since it was opened.",
            exit::FAILED,
        ));
    }
    let password = if snap.use_own_pw {
        snap.persons_keys.as_ref().and_then(|keys| keys.for_identity((opened.device, opened.inode)))
    } else {
        None
    };
    Ok(Some((file, password)))
}

/// Inspects page blocks and verified page fonts outside any session lock through a single verified file descriptor (SF1).
fn inspect_snapshot(snap: &PageSourceSnapshot) -> Result<InspectedPageBlocksWithFonts, AgentError> {
    let Some((file, password)) = open_verified_source(snap)? else {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    };
    let pw = password.as_deref().map(recto_core::Password::bytes);
    inspect_open_file_page_blocks_with_fonts(file, pw, snap.source_page as usize).map_err(from_text_edit_error)
}

/// Previews reflowing `text` (or `char_range`) with `style` on `block_id` outside any session lock through a single verified
/// file descriptor (SF1), validating full page-level pairwise and obstacle overlap against all staged edits (B9 + SF7).
fn preview_snapshot(
    snap: &PageSourceSnapshot,
    block_id: &str,
    text: &str,
    char_range: Option<(usize, usize)>,
    style: &TextStyleOverride,
) -> Result<(EditableBlock, ReflowLayout, String), AgentError> {
    let Some((file, password)) = open_verified_source(snap)? else {
        return Err(AgentError::new(
            Code::NO_SUCH_BLOCK,
            "No text block on that page matches that ID.",
            exit::NOT_FOUND,
        ));
    };
    let pw = password.as_deref().map(recto_core::Password::bytes);
    let staged_all: Vec<(String, String, TextStyleOverride)> = snap.staged.iter().map(|(k, (v, st))| (k.clone(), v.clone(), st.clone())).collect();
    preview_open_file_block_edit_styled(file, pw, snap.source_page as usize, block_id, &staged_all, text, char_range, style).map_err(from_text_edit_error)
}

/// Materializes a private single-page preview PDF containing staged in-place text edits and/or page-box edits
/// for `position` so `recto text`, `recto select`, and `recto search` agree with staged edits through PDFium
/// before Save (SF6 + Astra M5 S13, including inserted blank pages and expanded/cropped page boxes).
/// Returns `Ok(None)` immediately (zero overhead) when no edits affect `position` or the tab is protected.
pub(crate) fn materialize_staged_text_preview<A: SessionAccess>(
    access: &A,
    id: recto_session::TabId,
    position: u32,
    source: &recto_session::PageSource,
) -> Result<Option<(recto_platform::fresh::FreshDir, std::path::PathBuf)>, AgentError> {
    let staged = access.with(|s| {
        if s.tabs().withheld_from_agents(id) {
            return None;
        }
        let edits = s.lists().get(id)?;
        let mut pairs = recto_session::edit::text::for_selected_positions(edits, &[position]);
        let repls = if pairs.is_empty() { Vec::new() } else { pairs.remove(0).1 };
        let box_edit = recto_session::edit::page_box::for_position(edits, position);
        if repls.is_empty() && box_edit.is_none() {
            return None;
        }
        let slot = edits.slots().get(position as usize).copied()?;
        let (file_pages, stamp, blank_size) = if slot.source == 0 {
            (edits.file_pages(), s.tabs().own_stamp(id), None)
        } else {
            let added = edits.added_sources().get(usize::from(slot.source) - 1)?;
            (added.page_count, added.stamp, added.blank.map(|b| b.to_pt()))
        };
        Some((repls, box_edit, file_pages, stamp, blank_size))
    });
    let Some((repls, box_edit, file_pages, stamp, blank_size)) = staged else {
        return Ok(None);
    };
    materialize_staged_text_preview_direct(&source.path, stamp, blank_size, file_pages, source.page, source.quarter_turns, &repls, box_edit).map(Some)
}

/// Staged in-place text and/or page-box edits for one output page position inside a search plan (SF6 + M5 S13).
pub(crate) struct StagedPageText {
    pub(crate) file_pages: u32,
    pub(crate) stamp: Option<recto_platform::FileStamp>,
    pub(crate) blank_size: Option<[f32; 2]>,
    pub(crate) quarter_turns: u8,
    pub(crate) replacements: Vec<recto_core::text_edit::TextReplacement>,
    pub(crate) box_edit: Option<recto_core::page_box::PageBoxEdit>,
}

/// Snapshots any active staged text or page-box edits on `id` within `[start, start + len)` for unencrypted tabs
/// so `search` and `find` agree with `recto text` before Save (zero allocation when unedited or protected — SF6 + S13).
pub(crate) fn collect_staged_page_text<L: recto_session::DocLoader>(
    s: &recto_session::Session<L>,
    id: recto_session::TabId,
    start: u32,
    len: u32,
) -> std::collections::HashMap<u32, StagedPageText> {
    let mut out = std::collections::HashMap::new();
    if s.tabs().withheld_from_agents(id) {
        return out;
    }
    let Some(edits) = s.lists().get(id) else {
        return out;
    };
    let has_text = recto_session::edit::text::has_any_on_active_slots(edits);
    let box_for_save = recto_session::edit::page_box::for_save(edits);
    if !has_text && box_for_save.is_empty() {
        return out;
    }
    let mut by_pos: std::collections::BTreeMap<u32, (Vec<recto_core::text_edit::TextReplacement>, Option<recto_core::page_box::PageBoxEdit>)> =
        std::collections::BTreeMap::new();
    if has_text {
        for (pos, repls) in recto_session::edit::text::for_save(edits) {
            if pos >= start && pos < start.saturating_add(len) {
                by_pos.entry(pos).or_insert_with(|| (Vec::new(), None)).0 = repls;
            }
        }
    }
    for change in box_for_save {
        if change.position >= start && change.position < start.saturating_add(len) {
            by_pos.entry(change.position).or_insert_with(|| (Vec::new(), None)).1 = Some(change.edit);
        }
    }
    let own_stamp = s.tabs().own_stamp(id);
    for (pos, (repls, box_edit)) in by_pos {
        if let Some(slot) = edits.slots().get(pos as usize).copied() {
            let (file_pages, stamp, blank_size) = if slot.source == 0 {
                (edits.file_pages(), own_stamp, None)
            } else if let Some(added) = edits.added_sources().get(usize::from(slot.source) - 1) {
                (added.page_count, added.stamp, added.blank.map(|b| b.to_pt()))
            } else {
                continue;
            };
            out.insert(
                pos,
                StagedPageText {
                    file_pages,
                    stamp,
                    blank_size,
                    quarter_turns: slot.quarter_turns,
                    replacements: repls,
                    box_edit,
                },
            );
        }
    }
    out
}

/// Materializes a private single-page preview PDF and opens a PDFium `DocRenderer` on it for `search`/`find` (SF6 + S13).
pub(crate) fn open_staged_search_preview(
    path: &std::path::Path,
    page: u32,
    staged: &StagedPageText,
) -> Option<(recto_platform::fresh::FreshDir, recto_render_service::DocRenderer, recto_index::Normalized)> {
    let (dir, preview_path) = materialize_staged_text_preview_direct(
        path,
        staged.stamp,
        staged.blank_size,
        staged.file_pages,
        page,
        staged.quarter_turns,
        &staged.replacements,
        staged.box_edit,
    )
    .ok()?;
    let config = recto_render_service::ServiceConfig::discover().ok()?;
    let mut renderer = recto_render_service::DocRenderer::new(&preview_path, None, config, recto_render_service::Policy::default()).ok()?;
    let characters = renderer.page_characters(0, true, false).ok()?;
    let normalized = recto_index::read_page(&characters.chars, &characters.boxes, false).normalized;
    Some((dir, renderer, normalized))
}

/// Materializes a private single-page preview PDF from already-snapshotted page metadata and staged replacements
/// (used by `search.rs` outside any session lock — SF6 + M5 S13).
#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_staged_text_preview_direct(
    path: &std::path::Path,
    stamp: Option<recto_platform::FileStamp>,
    blank_size: Option<[f32; 2]>,
    file_pages: u32,
    source_page: u32,
    quarter_turns: u8,
    repls: &[recto_core::text_edit::TextReplacement],
    box_edit: Option<recto_core::page_box::PageBoxEdit>,
) -> Result<(recto_platform::fresh::FreshDir, std::path::PathBuf), AgentError> {
    let base = recto_platform::local::system_temp_dir()
        .ok_or_else(|| AgentError::new(Code::WRITE_FAILED, "Couldn't locate system temporary folder.", exit::FAILED))?;
    let dir = recto_platform::fresh::FreshDir::new_in(&base, "recto-text-preview-", ".noindex")
        .map_err(|_| AgentError::new(Code::WRITE_FAILED, "Couldn't create private preview folder.", exit::FAILED))?;
    let out = dir.path().join("preview.pdf");
    let _ = quarter_turns;
    // S13: Materialize and stamp inserted blank pages off-lock so Save never sees a missing stamp (`FileChanged`).
    let blank_path;
    let (eff_path, eff_stamp, eff_file_pages, eff_source_page) = if let Some([w, h]) = blank_size {
        blank_path = recto_core::blank::materialize_blank(w, h)
            .map_err(|_| AgentError::new(Code::WRITE_FAILED, "Couldn't materialize blank page for preview.", exit::FAILED))?;
        let b_stamp =
            recto_platform::file_stamp(&blank_path).map_err(|_| AgentError::new(Code::WRITE_FAILED, "Couldn't check blank page for preview.", exit::FAILED))?;
        (blank_path.as_path(), Some(b_stamp), 1u32, 0u32)
    } else {
        (path, stamp, file_pages, source_page)
    };
    let pages = [recto_core::save::PageRef {
        source: 0,
        page: eff_source_page,
        quarter_turns: 0,
    }];
    let text_edits: Vec<recto_core::text_edit::PageTextEdit<'_>> = if repls.is_empty() {
        Vec::new()
    } else {
        vec![recto_core::text_edit::PageTextEdit {
            position: 0,
            replacements: repls,
        }]
    };
    let box_edits: Vec<recto_core::save::PageBoxChange> = box_edit.map(|edit| recto_core::save::PageBoxChange { position: 0, edit }).into_iter().collect();
    let req = recto_core::save::SaveRequest {
        path: eff_path,
        stamp: eff_stamp,
        file_pages: eff_file_pages,
        pages: &pages,
        added: &[],
        highlights: &[],
        highlights_gone: &[],
        text_edits: &text_edits,
        box_edits: &box_edits,
    };
    struct AllowPreview;
    impl recto_core::save::SaveHooks for AllowPreview {
        fn may_rewrite(&self) -> bool {
            true
        }
    }
    recto_core::save::save(&req, recto_core::save::Target::NewFile(&out), None, &mut AllowPreview)
        .map_err(|err| AgentError::new(Code::lower(err.code()), err.message(), exit::FAILED))?;
    Ok((dir, out))
}

/// B8: Revalidates that the pinned tab is still unchanged and not protected before returning read results.
fn revalidate_read<A: SessionAccess>(cx: &Cx<'_, A>, pinned: &PinnedTarget) -> Result<(), AgentError> {
    cx.access.with(|s| {
        if !pinned.matches(s) {
            return Err(AgentError::new(
                Code::CHANGED,
                "The document changed while inspecting its text. Retry on the current page.",
                exit::FAILED,
            ));
        }
        if cx.actor.is_agent() && s.tabs().withheld_from_agents(pinned.tab) {
            return Err(AgentError::new(
                Code::PROTECTED,
                "This document is protected, so an agent can't read its text.",
                exit::PROTECTED,
            ));
        }
        Ok(())
    })
}

fn from_text_edit_error(err: TextEditError) -> AgentError {
    match err {
        TextEditError::PageOutOfRange => AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED),
        TextEditError::BlockNotFound => AgentError::new(Code::NO_SUCH_BLOCK, "No text block on that page matches that ID.", exit::NOT_FOUND),
        TextEditError::NotEditable(refusal) => AgentError::new(Code::TEXT_BLOCK_NOT_EDITABLE, refusal.message(), exit::FAILED),
        TextEditError::Overflow {
            overflow_chars,
            overflow_lines,
        } => AgentError::new(
            Code::TEXT_EDIT_OVERFLOW,
            format!("That text overflows the block by {overflow_chars} character(s) ({overflow_lines} line(s))."),
            exit::FAILED,
        ),
        TextEditError::TextTooLong => AgentError::new(Code::TOO_LARGE, "Replacement text exceeds the 64 KiB per-block limit.", exit::FAILED),
        TextEditError::InvalidCharRange => AgentError::new(Code::USAGE, "Character range is outside this block's text.", exit::USAGE),
        TextEditError::TooComplex(reason) => AgentError::new(
            Code::TOO_COMPLEX,
            format!("This page is too complex for safe in-place text editing ({reason})."),
            exit::FAILED,
        ),
        TextEditError::BlockChanged => AgentError::new(Code::CHANGED, "That page's text changed before the edit could be applied.", exit::FAILED),
        TextEditError::UnsupportedText(msg) => AgentError::new(Code::TEXT_BLOCK_NOT_EDITABLE, msg, exit::FAILED),
        TextEditError::UnreadablePage | TextEditError::FontSubsetFailed | TextEditError::RewriteFailed(_) => {
            AgentError::new(Code::TEXT_EDIT_FAILED, err.to_string(), exit::FAILED)
        }
    }
}

fn kind_name(kind: BlockKind) -> &'static str {
    match kind {
        BlockKind::Paragraph => "paragraph",
        BlockKind::Heading => "heading",
        BlockKind::Header => "header",
        BlockKind::Footer => "footer",
        BlockKind::ListItem => "list_item",
        BlockKind::Caption => "caption",
    }
}

/// Shared execution path for both `text-edit replace` and `text-edit delete` (Rule 4: one implementation).
#[allow(clippy::too_many_arguments)]
fn commit_text_edit<A: SessionAccess>(
    cx: &mut Cx<'_, A>,
    tab: &TabRef,
    one_based_page: u32,
    block_id: &str,
    text: &str,
    chars: Option<&str>,
    font: Option<&str>,
    size: Option<&str>,
    color: Option<&str>,
    expected_target: Option<ExpectedPageTarget>,
) -> Result<Value, AgentError> {
    // S5: Deleting an M5 added text box (`add-...`) clears its staged added entry cleanly without looking up a PDF block.
    if recto_core::text_edit::is_added_block_id(block_id) && text.is_empty() && chars.is_none() {
        let pos = one_based(one_based_page)?;
        let (data, event) = cx.access.with(|s| {
            let id = select(s, tab)?;
            if cx.actor.is_agent() && s.tabs().withheld_from_agents(id) {
                return Err(AgentError::new(
                    Code::PROTECTED,
                    "This document is protected, so an agent can't edit its text.",
                    exit::PROTECTED,
                ));
            }
            if let Some(expected) = expected_target
                && !expected.matches_at(s, id, pos)
            {
                return Err(AgentError::new(
                    Code::CHANGED,
                    "The document changed while preparing the text edit. Inspect the page again and retry.",
                    exit::FAILED,
                ));
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            let existing_rect = s
                .lists()
                .get(id)
                .and_then(|e| {
                    recto_session::edit::text::staged_replacements_for_position(e, pos)
                        .into_iter()
                        .find(|r| r.block_id == block_id)
                        .and_then(|r| r.added_rect)
                })
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_BLOCK, "That added text box wasn't found.", exit::NOT_FOUND))?;
            cx.actor.note_who_edits(s);
            let mut did_change = false;
            s.edit_pages_as(id, cx.actor.author(), |edits| {
                did_change = edits.add_text_box(pos, block_id.to_string(), existing_rect, None, TextStyleOverride::default())?;
                Ok(())
            })?;
            let mut state = edit_state_json(s, cx.actor, id);
            if let Some(obj) = state.as_object_mut() {
                obj.insert("page".into(), json!(one_based_page));
                obj.insert("block_id".into(), json!(block_id));
                obj.insert("changed".into(), json!(did_change));
                obj.insert("line_count".into(), json!(0));
                obj.insert("uses_fallback_font".into(), json!(false));
            }
            let event = did_change.then(|| edits_changed(s, id));
            Ok::<_, AgentError>((state, event))
        })?;
        if let Some(ev) = event {
            cx.events.push(ev);
        }
        return Ok(data);
    }
    validate_block_id(block_id)?;
    validate_replacement_text(text)?;
    let char_range = chars.map(parse_chars_range).transpose()?;
    let style = parse_style_override(font, size, color)?;

    // Lock #1: resolve & pin target tab + page source + staged text (verifying exact ExpectedPageTarget when supplied).
    let snap = snapshot_page_source(cx, tab, one_based_page, true, expected_target)?;
    // Outside lock: inspect verified block with real PDF font widths, apply char range + style, and check reflow fits.
    let (block, layout, final_text) = preview_snapshot(&snap, block_id, text, char_range, &style)?;
    validate_replacement_text(&final_text)?;
    if layout.overflow {
        return Err(AgentError::new(
            Code::TEXT_EDIT_OVERFLOW,
            format!(
                "That text overflows the block by {} character(s) ({} line(s)). Shorten it until it fits.",
                layout.overflow_chars, layout.overflow_lines
            ),
            exit::FAILED,
        ));
    }
    let original_hash = block.original_hash;
    // SF7: Replacing a block with its original PDF text AND no style override clears any staged override.
    let staged_value = (final_text != block.text || !style.is_empty()).then_some(final_text);
    let staged_style = if staged_value.is_some() { style } else { TextStyleOverride::default() };
    let line_count = layout.lines.len();
    let uses_fallback_font = layout.uses_fallback_font;

    // Lock #2: revalidate pinned target, authority, and owner-edit rules, then commit atomically.
    let (data, event) = cx.access.with(|s| {
        if !snap.pinned.matches(s) {
            return Err(AgentError::new(
                Code::CHANGED,
                "The document changed while preparing the text edit. Inspect the page again and retry.",
                exit::FAILED,
            ));
        }
        if cx.actor.is_agent() && s.tabs().withheld_from_agents(snap.pinned.tab) {
            return Err(AgentError::new(
                Code::PROTECTED,
                "This document is protected, so an agent can't edit its text.",
                exit::PROTECTED,
            ));
        }
        cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(snap.pinned.tab))?;
        cx.actor.note_who_edits(s);
        let mut did_change = false;
        s.edit_pages_as(snap.pinned.tab, cx.actor.author(), |edits| {
            did_change = edits.replace_text_block(snap.position, block_id.to_string(), original_hash, staged_value, staged_style)?;
            Ok(())
        })?;
        let mut state = edit_state_json(s, cx.actor, snap.pinned.tab);
        if let Some(obj) = state.as_object_mut() {
            obj.insert("page".into(), json!(one_based_page));
            obj.insert("block_id".into(), json!(block_id));
            obj.insert("changed".into(), json!(did_change));
            obj.insert("line_count".into(), json!(line_count));
            obj.insert("uses_fallback_font".into(), json!(uses_fallback_font));
        }
        let event = did_change.then(|| edits_changed(s, snap.pinned.tab));
        Ok::<_, AgentError>((state, event))
    })?;
    if let Some(ev) = event {
        cx.events.push(ev);
    }
    Ok(data)
}

// ---------------------------------------------------------------------------
// `text-edit blocks <PAGE>`
// ---------------------------------------------------------------------------

/// Lists verified editable (and non-editable with refusal reason) text blocks on one page, including headers & footers.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextEditBlocks {
    #[serde(default)]
    pub tab: TabRef,
    pub page: u32,
}

impl Cmd for TextEditBlocks {
    const TAG: &'static str = "text_edit_blocks";
    const ROWS: &'static [Spec] = ROWS_TEXT_EDIT_BLOCKS;
    const DRAWS: bool = false;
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
        let snap = snapshot_page_source(cx, &self.tab, self.page, false, None)?;
        let (blocks, available_fonts, addable_fonts) = inspect_snapshot(&snap)?;
        revalidate_read(cx, &snap.pinned)?;
        let rows: Vec<Value> = blocks
            .iter()
            .map(|b| {
                let staged = snap.staged.get(&b.id);
                let current_text = staged.map(|(t, _)| t.as_str()).unwrap_or(b.text.as_str());
                let font_id = String::from_utf8_lossy(&b.style.font_name).into_owned();
                json!({
                    "id": b.id,
                    "kind": kind_name(b.kind),
                    "editable": b.editable,
                    "refusal": b.refusal.map(|r| r.code()),
                    "refusal_message": b.refusal.map(|r| r.message()),
                    "bbox": [b.bbox.x0, b.bbox.y0, b.bbox.x1, b.bbox.y1],
                    "max_bbox": [b.max_bbox.x0, b.max_bbox.y0, b.max_bbox.x1, b.max_bbox.y1],
                    "font_size": b.style.font_size,
                    "color": color_hex(b.style.color),
                    "line_count": b.original_lines,
                    "staged": staged.is_some(),
                    "untrusted": {
                        "original_text": b.text,
                        "current_text": current_text,
                        "font": font_id,
                    },
                })
            })
            .collect();
        let avail_json: Vec<Value> = available_fonts
            .iter()
            .map(|f| json!({ "id": f.id, "label": f.label, "in_pdf": f.in_pdf }))
            .collect();
        let add_json: Vec<Value> = addable_fonts
            .iter()
            .map(|f| json!({ "id": f.id, "label": f.label, "in_pdf": f.in_pdf }))
            .collect();
        Ok(json!({
            "tab": format!("#{}", snap.pinned.tab.0),
            "page": self.page,
            "count": rows.len(),
            "addable_fonts": add_json,
            "untrusted": {
                "available_fonts": avail_json,
            },
            "blocks": rows,
        }))
    }
    fn human(data: &Value) -> String {
        let page = data["page"].as_u64().unwrap_or(0);
        let count = data["count"].as_u64().unwrap_or(0);
        let editable = data["blocks"].as_array().map_or(0, |arr| arr.iter().filter(|b| b["editable"] == true).count());
        format!("Page {page}: {count} text block(s) ({editable} editable).")
    }
}

pub(crate) const ROWS_TEXT_EDIT_BLOCKS: &[Spec] = &[Spec {
    name: "text-edit blocks",
    tag: "text_edit_blocks",
    group: GROUP_EDIT,
    access: Access::At(Level::ReadOnly),
    summary: "Lists verified text blocks on a page (including running headers and footers), with deterministic IDs, geometry, editability, and staged edits.",
    args: &[
        Arg {
            key: "page",
            flag: Some("--page"),
            kind: Kind::Page,
            required: true,
            help: "Page number, counted from 1.",
        },
        TAB,
    ],
    bare_page: true,
    data: "`{ tab, page, count, addable_fonts, untrusted: { available_fonts }, blocks: [{ id, kind, editable, refusal, bbox, max_bbox, font_size, color, line_count, staged, untrusted: { original_text, current_text, font } }] }`.",
    examples: &["recto text-edit blocks 1", "recto text-edit blocks --page 2 --tab #1"],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `text-edit preview <BLOCK_ID> --page <PAGE> --text <TEXT> [--chars S-E]`
// ---------------------------------------------------------------------------

/// Pure reflow preview of replacing a text block (or character span) without mutating the document.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextEditPreview {
    #[serde(default)]
    pub tab: TabRef,
    pub block: String,
    pub page: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chars: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl Cmd for TextEditPreview {
    const TAG: &'static str = "text_edit_preview";
    const ROWS: &'static [Spec] = ROWS_TEXT_EDIT_PREVIEW;
    const DRAWS: bool = false;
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
        // Privacy (Rule 6 / B7): NEVER log `text` or arbitrary caller strings!
        json!({ "tab": super::log_tab(&self.tab), "page": self.page, "block": log_block_id(&self.block) })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        validate_block_id(&self.block)?;
        validate_replacement_text(&self.text)?;
        let char_range = self.chars.as_deref().map(parse_chars_range).transpose()?;
        let style = parse_style_override(self.font.as_deref(), self.size.as_deref(), self.color.as_deref())?;
        let snap = snapshot_page_source(cx, &self.tab, self.page, false, None)?;
        let (_block, layout, final_text) = preview_snapshot(&snap, &self.block, &self.text, char_range, &style)?;
        validate_replacement_text(&final_text)?;
        revalidate_read(cx, &snap.pinned)?;
        let lines: Vec<&str> = layout.lines.iter().map(|l| l.text.as_str()).collect();
        Ok(json!({
            "tab": format!("#{}", snap.pinned.tab.0),
            "page": self.page,
            "block_id": self.block,
            "fits": !layout.overflow,
            "overflow_chars": layout.overflow_chars,
            "overflow_lines": layout.overflow_lines,
            "line_count": layout.lines.len(),
            "uses_fallback_font": layout.uses_fallback_font,
            "untrusted": {
                "lines": lines,
            },
        }))
    }
    fn human(data: &Value) -> String {
        let block = data["block_id"].as_str().unwrap_or("?");
        let lines = data["line_count"].as_u64().unwrap_or(0);
        if data["fits"] == true {
            format!("Block {block}: fits in {lines} line(s).")
        } else {
            let chars = data["overflow_chars"].as_u64().unwrap_or(0);
            format!("Block {block}: overflows by {chars} character(s).")
        }
    }
}

pub(crate) const ROWS_TEXT_EDIT_PREVIEW: &[Spec] = &[Spec {
    name: "text-edit preview",
    tag: "text_edit_preview",
    group: GROUP_EDIT,
    access: Access::At(Level::ReadOnly),
    summary: "Previews natural reflow for replacing a text block (or `--chars START-END` span) and reports whether it fits without overflow.",
    args: &[
        Arg {
            key: "block",
            flag: None,
            kind: Kind::Text,
            required: true,
            help: "Block ID from `recto text-edit blocks <page>`.",
        },
        PAGE,
        Arg {
            key: "text",
            flag: Some("--text"),
            kind: Kind::Text,
            required: true,
            help: "Replacement UTF-8 text (use `\"\"` to preview deletion).",
        },
        Arg {
            key: "chars",
            flag: Some("--chars"),
            kind: Kind::Text,
            required: false,
            help: "Optional `START-END` character range within the block's current text.",
        },
        Arg {
            key: "font",
            flag: Some("--font"),
            kind: Kind::Text,
            required: false,
            help: "Optional font ID already in this PDF (or explicit `std14:<Name>` / `bundled:Tuffy`).",
        },
        Arg {
            key: "size",
            flag: Some("--size"),
            kind: Kind::Text,
            required: false,
            help: "Optional font size in PDF points (`4`–`144`).",
        },
        Arg {
            key: "color",
            flag: Some("--color"),
            kind: Kind::Text,
            required: false,
            help: "Optional 6-digit hex RGB colour (e.g. `#DC2626`).",
        },
        TAB,
    ],
    data: "`{ tab, page, block_id, fits, overflow_chars, overflow_lines, line_count, uses_fallback_font, untrusted: { lines } }`.",
    examples: &["recto text-edit preview blk-0123456789abcdef --page 1 --text \"Updated title\""],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `text-edit replace <BLOCK_ID> --page <PAGE> --text <TEXT> [--chars S-E] [--font F] [--size PT] [--color #RRGGBB]`
// ---------------------------------------------------------------------------

/// Stages an undoable in-place text replacement on a verified block.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextEditReplace {
    #[serde(default)]
    pub tab: TabRef,
    pub block: String,
    pub page: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chars: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Internal in-process page identity guard for live UI drafts (never on wire/CLI; prevents committing to a moved/deleted page — Astra M4 R3 B3).
    #[serde(skip)]
    pub expected_instance: Option<ExpectedPageTarget>,
}

impl std::fmt::Debug for TextEditReplace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("TextEditReplace");
        s.field("tab", &self.tab)
            .field("block", &self.block)
            .field("page", &self.page)
            .field("text", &self.text)
            .field("chars", &self.chars)
            .field("font", &self.font)
            .field("size", &self.size)
            .field("color", &self.color);
        if self.expected_instance.is_some() {
            s.field("expected_instance", &self.expected_instance);
        }
        s.finish()
    }
}

impl Cmd for TextEditReplace {
    const TAG: &'static str = "text_edit_replace";
    const ROWS: &'static [Spec] = ROWS_TEXT_EDIT_REPLACE;
    const DRAWS: bool = false;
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
        json!({ "tab": super::log_tab(&self.tab), "page": self.page, "block": log_block_id(&self.block) })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        commit_text_edit(
            cx,
            &self.tab,
            self.page,
            &self.block,
            &self.text,
            self.chars.as_deref(),
            self.font.as_deref(),
            self.size.as_deref(),
            self.color.as_deref(),
            self.expected_instance,
        )
    }
    fn human(data: &Value) -> String {
        let page = data["page"].as_u64().unwrap_or(0);
        let block = data["block_id"].as_str().unwrap_or("?");
        let prefix = if data["changed"] == true {
            format!("Updated text block {block} on page {page}.")
        } else {
            format!("Text block {block} on page {page} already had that text.")
        };
        format!("{prefix} {}", edit_state(data))
    }
}

pub(crate) const ROWS_TEXT_EDIT_REPLACE: &[Spec] = &[Spec {
    name: "text-edit replace",
    tag: "text_edit_replace",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Stages an undoable in-place text replacement for a verified block (or `--chars START-END` span) with natural reflow; refuses if the replacement overflows.",
    args: &[
        Arg {
            key: "block",
            flag: None,
            kind: Kind::Text,
            required: true,
            help: "Block ID from `recto text-edit blocks <page>`.",
        },
        PAGE,
        Arg {
            key: "text",
            flag: Some("--text"),
            kind: Kind::Text,
            required: true,
            help: "Replacement UTF-8 text (max 64 KiB).",
        },
        Arg {
            key: "chars",
            flag: Some("--chars"),
            kind: Kind::Text,
            required: false,
            help: "Optional `START-END` character range within the block's current text.",
        },
        Arg {
            key: "font",
            flag: Some("--font"),
            kind: Kind::Text,
            required: false,
            help: "Optional font ID already in this PDF (or explicit `std14:<Name>` / `bundled:Tuffy`).",
        },
        Arg {
            key: "size",
            flag: Some("--size"),
            kind: Kind::Text,
            required: false,
            help: "Optional font size in PDF points (`4`–`144`).",
        },
        Arg {
            key: "color",
            flag: Some("--color"),
            kind: Kind::Text,
            required: false,
            help: "Optional 6-digit hex RGB colour (e.g. `#DC2626`).",
        },
        TAB,
    ],
    data: "`{ ...edit_state, page, block_id, changed, line_count, uses_fallback_font }`.",
    emits: &["edits_changed"],
    examples: &["recto text-edit replace blk-0123456789abcdef --page 1 --text \"Quarterly Summary\""],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `text-edit delete <BLOCK_ID> --page <PAGE>`
// ---------------------------------------------------------------------------

/// Stages an undoable deletion of a verified text block (`new_text = ""`).
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextEditDelete {
    #[serde(default)]
    pub tab: TabRef,
    pub block: String,
    pub page: u32,
    /// Internal in-process page identity guard for live UI drafts (never on wire/CLI — Astra M4 R3 B3).
    #[serde(skip)]
    pub expected_instance: Option<ExpectedPageTarget>,
}

impl std::fmt::Debug for TextEditDelete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("TextEditDelete");
        s.field("tab", &self.tab).field("block", &self.block).field("page", &self.page);
        if self.expected_instance.is_some() {
            s.field("expected_instance", &self.expected_instance);
        }
        s.finish()
    }
}

impl Cmd for TextEditDelete {
    const TAG: &'static str = "text_edit_delete";
    const ROWS: &'static [Spec] = ROWS_TEXT_EDIT_DELETE;
    const DRAWS: bool = false;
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
        json!({ "tab": super::log_tab(&self.tab), "page": self.page, "block": log_block_id(&self.block) })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        commit_text_edit(cx, &self.tab, self.page, &self.block, "", None, None, None, None, self.expected_instance)
    }
    fn human(data: &Value) -> String {
        let page = data["page"].as_u64().unwrap_or(0);
        let block = data["block_id"].as_str().unwrap_or("?");
        let prefix = if data["changed"] == true {
            format!("Deleted text block {block} on page {page}.")
        } else {
            format!("Text block {block} on page {page} was already deleted.")
        };
        format!("{prefix} {}", edit_state(data))
    }
}

pub(crate) const ROWS_TEXT_EDIT_DELETE: &[Spec] = &[Spec {
    name: "text-edit delete",
    tag: "text_edit_delete",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Stages an undoable deletion of a verified text block (removes its text operators cleanly on save without white-box masking).",
    args: &[
        Arg {
            key: "block",
            flag: None,
            kind: Kind::Text,
            required: true,
            help: "Block ID from `recto text-edit blocks <page>`.",
        },
        PAGE,
        TAB,
    ],
    data: "`{ ...edit_state, page, block_id, changed, line_count, uses_fallback_font }`.",
    emits: &["edits_changed"],
    examples: &["recto text-edit delete blk-0123456789abcdef --page 1"],
    ..BASE
}];

#[cfg(test)]
mod tests;
