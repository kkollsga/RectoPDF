//! **Edit Mode M5 `page transfer` command (Cross-Document Tab Drag):** copies selected edited pages
//! from one open tab into another open tab as independent logical page instances.

use super::{Cmd, Cx, row_access};
use crate::Code;
use crate::actor::Stake;
use crate::human::edit_state;
use crate::page_clipboard::{self, PinnedTarget};
use crate::table::{Access, Arg, BASE, GROUP_EDIT, Kind, Spec};
use crate::{AgentError, Level, Runs, SessionAccess, TabRef, edit_state_json, edits_changed, exit, parse_page_runs, select, with_place_note};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Atomically copies selected edited pages from `from` tab into `to` tab at `at` (defaults to end of `to`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageTransfer {
    pub from: TabRef,
    pub pages: String,
    #[serde(default)]
    pub to: TabRef,
    #[serde(default)]
    pub at: Option<u32>,
}

impl Cmd for PageTransfer {
    const TAG: &'static str = "page_transfer";
    const ROWS: &'static [Spec] = ROWS_PAGE_TRANSFER;
    const DRAWS: bool = true;
    const READS_PAGES: bool = true;
    const PROTECTED_OK: bool = false;
    // Checks BOTH `from` and `to` protected gates explicitly inside `run`!
    const ABOUT: super::About = super::About::Nothing;
    const WAITS: bool = true;
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::No
    }
    fn tab(&self) -> Option<&TabRef> {
        Some(&self.to)
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        json!({
            "from": super::log_tab(&self.from),
            "to": super::log_tab(&self.to),
            "pages": crate::clean_range(&self.pages),
            "at": self.at,
        })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let (from_pinned_initial, to_pinned, runs, insert_at) = cx.access.with(|s| {
            let from_id = select(s, &self.from)?;
            let to_id = select(s, &self.to)?;
            if from_id == to_id {
                return Err(AgentError::new(
                    Code::USAGE,
                    "Source and destination tabs are the same. Use `page duplicate` or `page move` within one tab.",
                    exit::USAGE,
                ));
            }
            if !cx.actor.sees_protected() && (s.tabs().withheld_from_agents(from_id) || s.tabs().withheld_from_agents(to_id)) {
                return Err(crate::protected_refusal());
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(to_id))?;
            if let Some(refused) = crate::unfit::refusal(s.notices().fit(to_id), crate::unfit::Asked::Save) {
                return Err(refused);
            }
            let to_rec = s
                .tabs()
                .tab(to_id)
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
            if to_rec.renderer_only {
                return Err(AgentError::new(Code::RENDERER_ONLY, "The destination PDF can't be edited.", exit::FAILED));
            }
            if to_rec.is_doclang() {
                return Err(AgentError::new(
                    Code::DOCLANG_READ_ONLY,
                    "The destination document isn't a PDF yet.",
                    exit::FAILED,
                ));
            }
            let from_count = s.pages().count(from_id);
            let runs = if self.pages == "all" {
                vec![(0, from_count)]
            } else {
                parse_page_runs(&self.pages)?
            };
            for &(start, len) in &runs {
                if u64::from(start) + u64::from(len) > u64::from(from_count) {
                    return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED));
                }
            }
            let to_count = s.pages().count(to_id);
            let at = match self.at {
                None => to_count,
                Some(0) => return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "Pages are numbered from 1.", exit::FAILED)),
                Some(p) if p > to_count + 1 => {
                    return Err(AgentError::new(
                        Code::PAGE_OUT_OF_RANGE,
                        "That page position is past the end of the destination document.",
                        exit::FAILED,
                    ));
                }
                Some(p) => p - 1,
            };
            Ok::<_, AgentError>((PinnedTarget::capture(s, from_id), PinnedTarget::capture(s, to_id), runs, at))
        })?;

        let clipboard = cx.access.page_clipboard().ok_or_else(super::needs_server)?;
        let (pkg_path, _pin) = clipboard.next_managed_path(cx.access, "managed-xfer")?;
        // Pin the exact source revision validated above so an intervening source edit cannot redirect ranges (Astra M5 R3).
        let (from_pinned, page_count, stamp, bytes) = page_clipboard::build_package_pinned(cx.access, cx.actor, &from_pinned_initial, &runs, &pkg_path, false)?;
        let from_id = from_pinned.tab;

        let commit_res = cx.access.with(|s| {
            // Revalidate BOTH source & destination identities, revisions, and protection state (Astra M5 B4).
            if !from_pinned.matches(s) || !to_pinned.matches(s) {
                return Err(AgentError::new(
                    Code::BUSY,
                    "One of the documents changed while copying pages, so nothing was inserted.",
                    exit::BUSY,
                ));
            }
            if !cx.actor.sees_protected() && (s.tabs().withheld_from_agents(from_pinned.tab) || s.tabs().withheld_from_agents(to_pinned.tab)) {
                return Err(crate::protected_refusal());
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(to_pinned.tab))?;
            cx.actor.note_who_edits(s);
            recto_session::insert_managed_pdf_with_facts(s, to_pinned.tab, cx.actor.author(), insert_at, &pkg_path, page_count, Some(stamp))?;
            cx.events.push(edits_changed(s, to_pinned.tab));
            let state = edit_state_json(s, cx.actor, to_pinned.tab);
            Ok::<_, AgentError>(with_place_note(
                s,
                cx.actor,
                to_pinned.tab,
                json!({
                    "from": from_id.0,
                    "tab": to_pinned.tab.0,
                    "pages": page_count,
                    "at": insert_at + 1,
                    "bytes": bytes,
                    "edits": state,
                }),
            ))
        });
        match commit_res {
            Ok(data) => {
                // S22: Register package for ephemeral GC & reclaim any unreferenced retired packages off-lock.
                drop(_pin);
                clipboard.track_duplicated(pkg_path);
                let to_remove = cx.access.with(|s| clipboard.collect_gc(s));
                page_clipboard::remove_files(to_remove);
                Ok(data)
            }
            Err(err) => {
                drop(_pin);
                let _ = std::fs::remove_file(&pkg_path);
                Err(err)
            }
        }
    }
    fn human(data: &Value) -> String {
        let n = data["pages"].as_u64().unwrap_or(1);
        let word = if n == 1 { "page" } else { "pages" };
        let at = data["at"].as_u64().unwrap_or(1);
        format!(
            "Copied {n} {word} to tab #{} at page {at}. {}",
            data["tab"].as_u64().unwrap_or(0),
            edit_state(&data["edits"])
        )
    }
}

pub(crate) const ROWS_PAGE_TRANSFER: &[Spec] = &[Spec {
    name: "page transfer",
    tag: "page_transfer",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Copies selected edited pages from one open tab into another open tab as independent pages.",
    args: &[
        Arg {
            key: "pages",
            flag: None,
            kind: Kind::Text,
            required: true,
            help: "Page number, range, disjoint list (`2,4-6`), or `all` in `--from`.",
        },
        Arg {
            key: "from",
            flag: Some("--from"),
            kind: Kind::Tab,
            required: true,
            help: "Source tab selector (e.g. `#1`).",
        },
        Arg {
            key: "to",
            flag: Some("--to"),
            kind: Kind::Tab,
            required: false,
            help: "Destination tab selector (defaults to active tab).",
        },
        Arg {
            key: "at",
            flag: Some("--at"),
            kind: Kind::Page,
            required: false,
            help: "1-based insertion position in destination tab (defaults to end).",
        },
    ],
    data: "`{ from, tab, pages, at, bytes, edits }`.",
    examples: &["recto page transfer 1-2 --from #1 --to #2"],
    ..BASE
}];
