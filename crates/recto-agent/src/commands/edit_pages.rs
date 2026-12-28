//! **Edit Mode M1 page commands:** `edit tool`, `page blank`, `page copy`, `page paste`, and `page duplicate`.
//!
//! One command, one executor (AGENTS.md Rule 4): the same commands serve both the CLI/socket and the window UI,
//! with authority, protected-document, and owner-edits-at-stake rules enforced once.

use super::{Cmd, Cx, row_access};
use crate::Code;
use crate::actor::Stake;
use crate::human::edit_state;
use crate::page_clipboard::{self, MAX_COPY_PAGES};
use crate::table::{Access, Arg, BASE, GROUP_EDIT, Kind, Spec, TAB};
use crate::{AgentError, Level, Runs, SessionAccess, TabRef, edit_state_json, edits_changed, exit, one_based, parse_page_runs, select, with_place_note};
use recto_session::EditTool as SessionEditTool;
use recto_session::edit::multi::BlankSize;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// `edit tool pages|text`
// ---------------------------------------------------------------------------

/// Selects the active tool inside Edit Mode (`pages` or `text`).
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(into = "line::EditTool")]
pub struct EditTool {
    pub tool: SessionEditTool,
}

pub mod line {
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    pub struct EditTool {
        /// `pages` or `text`.
        pub tool: String,
    }
}

impl TryFrom<line::EditTool> for EditTool {
    type Error = AgentError;
    fn try_from(line: line::EditTool) -> Result<Self, Self::Error> {
        let tool = SessionEditTool::from_name(&line.tool).ok_or_else(|| {
            AgentError::new(
                Code::USAGE,
                format!("`{}` isn't an edit tool. Choose `pages` or `text`.", recto_core::clean_line(&line.tool)),
                exit::USAGE,
            )
        })?;
        Ok(Self { tool })
    }
}

impl From<&EditTool> for line::EditTool {
    fn from(asked: &EditTool) -> Self {
        Self {
            tool: asked.tool.name().to_string(),
        }
    }
}

impl From<EditTool> for line::EditTool {
    fn from(asked: EditTool) -> Self {
        Self::from(&asked)
    }
}

impl std::fmt::Debug for EditTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        line::EditTool::from(self).fmt(f)
    }
}

impl Cmd for EditTool {
    const TAG: &'static str = "edit_tool";
    const ROWS: &'static [Spec] = ROWS_EDIT_TOOL;
    const DRAWS: bool = false;
    const READS_PAGES: bool = false;
    const PROTECTED_OK: bool = true;
    const ABOUT: super::About = super::About::Nothing;
    const WAITS: bool = false;
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::No
    }
    fn tab(&self) -> Option<&TabRef> {
        None
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        json!({ "tool": self.tool.name() })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let tool = self.tool;
        Ok(cx.access.with(|s| {
            let was_tool = s.viewing().edit_tool();
            let was_mode = s.viewing().edit_mode();
            if tool == SessionEditTool::Text && !was_mode {
                s.viewing_mut().set_edit_mode(true);
            }
            s.viewing_mut().set_edit_tool(tool);
            json!({
                "tool": tool.name(),
                "edit_mode": s.viewing().edit_mode(),
                "changed": was_tool != tool || was_mode != s.viewing().edit_mode(),
            })
        }))
    }
    fn human(data: &Value) -> String {
        let tool = data["tool"].as_str().unwrap_or("pages");
        if data["changed"] == true {
            format!("Edit tool is now {tool}.")
        } else {
            format!("Edit tool was {tool} already.")
        }
    }
}

pub(crate) const ROWS_EDIT_TOOL: &[Spec] = &[Spec {
    name: "edit tool",
    tag: "edit_tool",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Selects the active tool inside Edit Mode: `pages` (sidebar page organization) or `text` (in-place text editing). Switching to `text` enables Edit Mode if it was off.",
    args: &[Arg {
        key: "tool",
        flag: None,
        kind: Kind::Choice(SessionEditTool::WORDS),
        required: true,
        help: "`pages` or `text`.",
    }],
    data: "`{ tool, edit_mode, changed }`: the active edit tool, whether edit mode is on, and whether that changed.",
    examples: &["recto edit tool pages", "recto edit tool text"],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `page blank --at N`
// ---------------------------------------------------------------------------

/// Inserts a blank page of the document's median displayed page size at `at`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageBlank {
    #[serde(default)]
    pub tab: TabRef,
    pub at: u32,
}

impl Cmd for PageBlank {
    const TAG: &'static str = "page_blank";
    const ROWS: &'static [Spec] = ROWS_PAGE_BLANK;
    const DRAWS: bool = false;
    const READS_PAGES: bool = false;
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
        json!({ "tab": super::log_tab(&self.tab), "at": self.at })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let position = one_based(self.at)?;
        let persons_keys = cx.access.persons_keys(cx.actor);
        // Pin concrete TabId and revision under lock #1, then compute the median size & materialize the blank PDF
        // outside the lock (Rule 3 + Blocking #5 + Should-Fix #5).
        let (pinned, slots, owned_sources, own_password) = cx.access.with(|s| {
            let id = select(s, &self.tab)?;
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            let tab = s
                .tabs()
                .tab(id)
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
            if tab.renderer_only {
                return Err(AgentError::new(
                    Code::RENDERER_ONLY,
                    "This PDF could only be read by the renderer, so pages can't be edited.",
                    exit::FAILED,
                ));
            }
            if tab.is_doclang() {
                return Err(AgentError::new(
                    Code::DOCLANG_READ_ONLY,
                    "This document isn't a PDF yet, so pages can't be edited directly.",
                    exit::FAILED,
                ));
            }
            if s.pages().count(id) as usize >= recto_session::edit::MAX_PAGES {
                return Err(AgentError::new(
                    Code::TOO_MANY_PAGES,
                    "This document already has the maximum number of pages RectoPDF can edit.",
                    exit::FAILED,
                ));
            }
            let own_path = s
                .tabs()
                .path_of(id)
                .ok_or_else(|| AgentError::new(Code::OUTSIDE_QUIET_RUN, recto_session::confined::OUTSIDE_WORDS, exit::FAILED))?;
            let own_stamp = s.tabs().own_stamp(id);
            let own_password = persons_keys
                .as_ref()
                .zip(own_stamp)
                .and_then(|(keys, stamp)| keys.for_identity((stamp.device, stamp.inode)));
            let mut owned_sources: HashMap<u16, (PathBuf, Option<recto_platform::FileStamp>)> = HashMap::new();
            owned_sources.insert(0, (own_path, own_stamp));
            let pinned = page_clipboard::PinnedTarget::capture(s, id);
            let slots: Vec<(u16, u32, u8, Option<[f32; 2]>)> = match s.lists().get(id) {
                None => (0..tab.page_count).map(|page| (0, page, 0, None)).collect(),
                Some(edits) => {
                    for (idx, added) in edits.added_sources().iter().enumerate() {
                        if added.blank.is_none() {
                            owned_sources.insert(u16::try_from(idx + 1).unwrap_or(u16::MAX), (added.path.to_path_buf(), added.stamp));
                        }
                    }
                    edits
                        .slots()
                        .iter()
                        .map(|slot| {
                            let blank = (slot.source != 0)
                                .then(|| {
                                    edits
                                        .added_sources()
                                        .get(usize::from(slot.source) - 1)
                                        .and_then(|a| a.blank.map(BlankSize::to_pt))
                                })
                                .flatten();
                            (slot.source, slot.page, slot.quarter_turns, blank)
                        })
                        .collect()
                }
            };
            Ok::<_, AgentError>((pinned, slots, owned_sources, own_password))
        })?;

        let source_refs: HashMap<u16, recto_core::blank::SourceSpec<'_>> = owned_sources
            .iter()
            .map(|(&src, (path, expected_stamp))| {
                let password = (src == 0).then(|| own_password.as_deref().map(recto_core::Password::bytes)).flatten();
                (
                    src,
                    recto_core::blank::SourceSpec {
                        path: path.as_path(),
                        password,
                        expected_stamp: *expected_stamp,
                    },
                )
            })
            .collect();
        let median_pt = recto_core::blank::median_for_slots(&slots, &source_refs);
        let size = BlankSize::from_pt(median_pt[0], median_pt[1])
            .unwrap_or_else(|| BlankSize::from_pt(recto_core::blank::DEFAULT_PAGE_SIZE[0], recto_core::blank::DEFAULT_PAGE_SIZE[1]).unwrap());
        let [w, h] = size.to_pt();
        // Pre-materialize outside the session lock so UI model builders resolve the cached blank path with zero I/O,
        // and fail explicitly if the blank file cannot be created.
        recto_core::blank::materialize_blank(w, h)
            .map_err(|_| AgentError::new(Code::WRITE_FAILED, "RectoPDF couldn't prepare the blank page file.", exit::FAILED))?;

        let (actor, events) = (cx.actor, &mut *cx.events);
        cx.access.with(|s| {
            let id = pinned.tab;
            if s.tabs().tab(id).is_none() {
                return Err(AgentError::new(
                    Code::NO_SUCH_TAB,
                    "That tab closed before the blank page was inserted.",
                    exit::NOT_FOUND,
                ));
            }
            if !actor.sees_protected() && s.tabs().withheld_from_agents(id) {
                return Err(AgentError::new(
                    Code::PROTECTED,
                    "This document is protected, so an agent can't edit it.",
                    exit::PROTECTED,
                ));
            }
            if !pinned.matches(s) {
                return Err(AgentError::new(
                    Code::CHANGED,
                    "This tab changed while preparing the blank page, so nothing was inserted. Try again.",
                    exit::FAILED,
                ));
            }
            actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            actor.note_who_edits(s);
            s.edit_pages_as(id, actor.author(), |e| e.insert_blank(position, size))?;
            events.push(edits_changed(s, id));
            let mut data = edit_state_json(s, actor, id);
            data["blank"] = json!({ "width_pt": w, "height_pt": h });
            data["did"] = json!(format!("Inserted a blank page at page {}.", self.at));
            Ok(with_place_note(s, actor, id, data))
        })
    }
    fn human(data: &Value) -> String {
        edit_state(data)
    }
}

pub(crate) const ROWS_PAGE_BLANK: &[Spec] = &[Spec {
    name: "page blank",
    tag: "page_blank",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Inserts a blank page at `--at` using the median displayed width and height of the document's pages.",
    args: &[
        Arg {
            key: "at",
            flag: Some("--at"),
            kind: Kind::Page,
            required: true,
            help: "Where the blank page lands, counted from 1. One past the last page adds to the end.",
        },
        TAB,
    ],
    data: "`{ ...edit state, blank: { width_pt, height_pt } }`.",
    emits: &["edits_changed"],
    examples: &["recto page blank --at 1", "recto page blank --at 5 --tab report"],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `page copy <pages>`
// ---------------------------------------------------------------------------

/// Copies one or more pages into an actor-isolated bounded standalone PDF package and returns an opaque token.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageCopy {
    #[serde(default)]
    pub tab: TabRef,
    pub pages: String,
}

impl Cmd for PageCopy {
    const TAG: &'static str = "page_copy";
    const ROWS: &'static [Spec] = ROWS_PAGE_COPY;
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
        json!({ "tab": super::log_tab(&self.tab), "pages": crate::clean_range(&self.pages) })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let runs = parse_page_runs(&self.pages)?;
        let clipboard = cx.access.page_clipboard().ok_or_else(super::needs_server)?;
        let out_path = clipboard.next_copy_path(cx.access)?;
        let (pinned, page_count, stamp, bytes) = page_clipboard::build_package(cx.access, cx.actor, &self.tab, &runs, &out_path, false)?;
        let pkg = clipboard.put(cx.actor, out_path, page_count, stamp, bytes);
        let to_remove = cx.access.with(|s| clipboard.collect_gc(s));
        page_clipboard::remove_files(to_remove);
        Ok(json!({
            "tab": pinned.tab.0,
            "token": pkg.token,
            "pages": pkg.page_count,
            "bytes": pkg.bytes,
            "did": format!(
                "Copied {}.",
                if pkg.page_count == 1 {
                    "1 page".to_string()
                } else {
                    format!("{} pages", pkg.page_count)
                }
            ),
        }))
    }
    fn human(data: &Value) -> String {
        let did = data["did"].as_str().unwrap_or("Copied pages.");
        match data["token"].as_str() {
            Some(token) => format!("{did}\nToken: {token}"),
            None => did.to_string(),
        }
    }
}

pub(crate) const ROWS_PAGE_COPY: &[Spec] = &[Spec {
    name: "page copy",
    tag: "page_copy",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Copies edited pages into an isolated standalone package and returns an opaque token for `recto page paste`. Never touches the person's clipboard.",
    args: &[
        Arg {
            key: "pages",
            flag: None,
            kind: Kind::Pages,
            required: true,
            help: "Which: `4`, `4-6`, or `2,4-6,9` (at most 256 pages).",
        },
        TAB,
    ],
    data: "`{ tab, token, pages, bytes, did }`.",
    examples: &["recto page copy 2", "recto page copy 2,4-6 --tab report"],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `page paste --from TOKEN --at N`
// ---------------------------------------------------------------------------

/// Pastes copied pages from `from` (opaque token belonging to this actor) at `at`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PagePaste {
    #[serde(default)]
    pub tab: TabRef,
    pub from: String,
    pub at: u32,
}

impl Cmd for PagePaste {
    const TAG: &'static str = "page_paste";
    const ROWS: &'static [Spec] = ROWS_PAGE_PASTE;
    const DRAWS: bool = false;
    const READS_PAGES: bool = false;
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
        json!({ "tab": super::log_tab(&self.tab), "at": self.at })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let position = one_based(self.at)?;
        let (actor, events) = (cx.actor, &mut *cx.events);
        // Lock #1: pin concrete tab + revision, validate `--at` bounds, and verify authority before any durable I/O.
        let pinned = cx.access.with(|s| {
            let id = select(s, &self.tab)?;
            if !actor.sees_protected() && s.tabs().withheld_from_agents(id) {
                return Err(AgentError::new(
                    Code::PROTECTED,
                    "This document is protected, so an agent can't edit it.",
                    exit::PROTECTED,
                ));
            }
            actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            if position > s.pages().count(id) {
                return Err(recto_session::SessionError::Edit(recto_session::edit::EditError::OutOfRange).into());
            }
            Ok::<_, AgentError>(page_clipboard::PinnedTarget::capture(s, id))
        })?;
        // Promote durable package outside the session lock so zero disk I/O runs under the lock;
        // `ensure_paste_path` pins atomically with lookup (and BEFORE publishing any fresh file).
        let clipboard = cx.access.page_clipboard().ok_or_else(super::needs_server)?;
        let (pkg_path, page_count, pkg_stamp, paste_guard) = clipboard.ensure_paste_path(cx.access, actor, &self.from)?;
        // Lock #2: revalidate pinned target, authority, and revision before mutating (zero syscalls under lock).
        let pasted = cx.access.with(|s| {
            let id = pinned.tab;
            if s.tabs().tab(id).is_none() {
                return Err(AgentError::new(
                    Code::NO_SUCH_TAB,
                    "That tab closed before the pages were pasted.",
                    exit::NOT_FOUND,
                ));
            }
            if !actor.sees_protected() && s.tabs().withheld_from_agents(id) {
                return Err(AgentError::new(
                    Code::PROTECTED,
                    "This document is protected, so an agent can't edit it.",
                    exit::PROTECTED,
                ));
            }
            if !pinned.matches(s) {
                return Err(AgentError::new(
                    Code::CHANGED,
                    "This tab changed while preparing the pasted pages, so nothing was inserted. Try again.",
                    exit::FAILED,
                ));
            }
            actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            actor.note_who_edits(s);
            recto_session::insert_managed_pdf_with_facts(s, id, actor.author(), position, &pkg_path, page_count, Some(pkg_stamp))?;
            events.push(edits_changed(s, id));
            let mut data = edit_state_json(s, actor, id);
            data["pasted_pages"] = json!(page_count);
            data["did"] = json!(format!(
                "Pasted {} at page {}.",
                if page_count == 1 {
                    "1 page".to_string()
                } else {
                    format!("{page_count} pages")
                },
                self.at
            ));
            Ok(with_place_note(s, actor, id, data))
        });
        if pasted.is_ok() {
            paste_guard.commit();
        }
        pasted
    }
    fn human(data: &Value) -> String {
        edit_state(data)
    }
}

pub(crate) const ROWS_PAGE_PASTE: &[Spec] = &[Spec {
    name: "page paste",
    tag: "page_paste",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Pastes pages copied by `recto page copy` into this tab at `--at`, giving each pasted page an independent identity.",
    args: &[
        Arg {
            key: "from",
            flag: Some("--from"),
            kind: Kind::Text,
            required: true,
            help: "The token returned by `recto page copy`.",
        },
        Arg {
            key: "at",
            flag: Some("--at"),
            kind: Kind::Page,
            required: true,
            help: "Where the first pasted page lands, counted from 1. One past the last page adds to the end.",
        },
        TAB,
    ],
    data: "`{ ...edit state, pasted_pages }`.",
    emits: &["edits_changed"],
    examples: &["recto page paste --from pg-01234567-00000001 --at 3"],
    ..BASE
}];

// ---------------------------------------------------------------------------
// `page duplicate <pages> [--at N]`
// ---------------------------------------------------------------------------

/// Duplicates selected edited pages into the same tab with independent identities.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageDuplicate {
    #[serde(default)]
    pub tab: TabRef,
    pub pages: String,
    #[serde(default)]
    pub at: Option<u32>,
}

impl Cmd for PageDuplicate {
    const TAG: &'static str = "page_duplicate";
    const ROWS: &'static [Spec] = ROWS_PAGE_DUPLICATE;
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
        json!({ "tab": super::log_tab(&self.tab), "pages": crate::clean_range(&self.pages), "at": self.at })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let runs = parse_page_runs(&self.pages)?;
        let default_pos = runs.last().map_or(0, |&(start, len)| start.saturating_add(len));
        let position = match self.at {
            Some(at) => one_based(at)?,
            None => default_pos,
        };
        let at_one_based = position.saturating_add(1);
        let clipboard = cx.access.page_clipboard().ok_or_else(super::needs_server)?;
        let (out_path, _in_flight) = clipboard.next_duplicate_path(cx.access)?;
        let (pinned, page_count, stamp, _) = page_clipboard::build_package(cx.access, cx.actor, &self.tab, &runs, &out_path, true)?;
        let (actor, events) = (cx.actor, &mut *cx.events);
        let inserted = cx.access.with(|s| {
            let id = pinned.tab;
            if s.tabs().tab(id).is_none() {
                return Err(AgentError::new(
                    Code::NO_SUCH_TAB,
                    "That tab closed before the pages were duplicated.",
                    exit::NOT_FOUND,
                ));
            }
            if !actor.sees_protected() && s.tabs().withheld_from_agents(id) {
                return Err(AgentError::new(
                    Code::PROTECTED,
                    "This document is protected, so an agent can't edit it.",
                    exit::PROTECTED,
                ));
            }
            if !pinned.matches(s) {
                return Err(AgentError::new(
                    Code::CHANGED,
                    "This tab changed while duplicating pages, so nothing was inserted. Try again.",
                    exit::FAILED,
                ));
            }
            actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            actor.note_who_edits(s);
            recto_session::insert_managed_pdf_with_facts(s, id, actor.author(), position, &out_path, page_count, Some(stamp))?;
            events.push(edits_changed(s, id));
            let mut data = edit_state_json(s, actor, id);
            data["duplicated_pages"] = json!(page_count);
            data["inserted_at"] = json!(at_one_based);
            data["did"] = json!(format!(
                "Duplicated {} at page {at_one_based}.",
                if page_count == 1 {
                    "1 page".to_string()
                } else {
                    format!("{page_count} pages")
                }
            ));
            Ok::<_, AgentError>(with_place_note(s, actor, id, data))
        });
        if inserted.is_err() {
            let _ = std::fs::remove_file(&out_path);
            return inserted;
        }
        clipboard.track_duplicated(out_path);
        let to_remove = cx.access.with(|s| clipboard.collect_gc(s));
        page_clipboard::remove_files(to_remove);
        inserted
    }
    fn human(data: &Value) -> String {
        edit_state(data)
    }
}

pub(crate) const ROWS_PAGE_DUPLICATE: &[Spec] = &[Spec {
    name: "page duplicate",
    tag: "page_duplicate",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Duplicates edited pages into this tab as independent copies. Defaults to inserting immediately after the last selected page.",
    args: &[
        Arg {
            key: "pages",
            flag: None,
            kind: Kind::Pages,
            required: true,
            help: "Which: `4`, `4-6`, or `2,4-6,9` (at most 256 pages).",
        },
        Arg {
            key: "at",
            flag: Some("--at"),
            kind: Kind::Page,
            required: false,
            help: "Where the first duplicated page lands, counted from 1. Defaults to after the last selected page.",
        },
        TAB,
    ],
    data: "`{ ...edit state, duplicated_pages }`.",
    emits: &["edits_changed"],
    examples: &["recto page duplicate 2", "recto page duplicate 2,4-5 --at 1 --tab report"],
    ..BASE
}];

// Keep MAX_COPY_PAGES referenced for docs/tests consistency.
const _: usize = MAX_COPY_PAGES;

#[cfg(test)]
mod tests;
