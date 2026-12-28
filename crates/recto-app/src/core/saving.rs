//! What a save needs of the app beyond the session: where the backup of an original goes, and its journals. A save's note goes to the journal and is
//! read back from the disk before the file's moved into place, so a crash just after the move finds it and carries the history over.

use super::saver::Saver;
pub use crate::saving::SaveProblem;
use crate::saving::{self as app, replace_answered};
pub use crate::saving::{CloseButton, CloseChoice, ClosePrompt, SavePanelModel};
pub use crate::saving::{SAVED_NOT_CLOSED, SaveUi, close_prompt, panel_for, save_from_gate};
use recto_agent::saving::SaveSupport;
use recto_core::save::SaveStep;
use recto_platform::FileStamp;
use recto_session::TabId;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

pub struct AppSaving {
    pub saver: Arc<Saver>,
    pub backups: PathBuf,
    /// The state folder, where an unfinished removal's record would be: no backup is made while it is there.
    pub root: PathBuf,
    /// How the save under way is going, for the window's progress: 0 for none.
    pub step: Arc<AtomicU8>,
    pub core: Arc<super::CoreQueue>,
}

impl SaveSupport for AppSaving {
    fn backups(&self) -> Option<PathBuf> {
        recto_control::removal_store::gate::backups_may_change(&self.root).then(|| self.backups.clone())
    }

    fn before_writing(&self, _tab: TabId) {
        // The person's Save has begun, its tab held for it: their next edit goes on now (an agent's save holds no turn here).
        crate::queue::lane::pass_here();
        if let Some(inner) = self.saver.inner() {
            self.saver.write_journals_now(inner.on_disk.keeper(), inner.on_disk.sleeper());
        }
    }

    fn note_on_disk(&self, tab: TabId, target: FileStamp) -> Result<(), String> {
        let inner = self.saver.inner().ok_or("the app is going away")?;
        self.saver.write_journals_now(inner.on_disk.keeper(), inner.on_disk.sleeper());
        let name = inner.host.session.with_session(|session| session.journals().name_of(tab).map(String::from));
        match name {
            // A session that keeps no journal has no crash to carry a save across: none named, or none the store can write (it names one in memory all the same
            // while a removal is unfinished or the record couldn't be read, and a save is no less a save for that).
            None => Ok(()),
            Some(_) if !self.saver.store.keeps_journals() => Ok(()),
            Some(name) if self.saver.store.journal_says_saving(&name, target) => Ok(()),
            Some(_) => Err("the save's note didn't reach the journal".into()),
        }
    }

    fn keep_pages(&self, _tab: TabId, original: &std::path::Path, target: FileStamp, pages: &[u32]) -> Option<recto_session::edit::AddedSource> {
        self.saver.store.keep_pages_of(original, target, pages)
    }

    fn after_save(&self, _tab: TabId) {
        self.step.store(0, Ordering::SeqCst);
        // A Save As moved the tab to another file, and a save renamed its journal: the record follows straight away, not in a minute.
        self.saver.write_soon();
    }

    fn remember_password(&self, identity: (u64, u64), password: Arc<recto_core::Password>) {
        if let Some(inner) = self.saver.inner() {
            inner.keys.set(identity, password);
        }
    }

    fn step(&self, _tab: TabId, step: SaveStep) {
        #[cfg(test)]
        if matches!(step, SaveStep::Writing) {
            self.core.holds.at("save_writing");
        }
        let value = match step {
            SaveStep::Checking => 1,
            SaveStep::Writing => 2,
            SaveStep::Prepared => 3,
            SaveStep::Committing => 4,
        };
        self.step.store(value, Ordering::SeqCst);
        // So the window shows it's saving, and which step a long save is at.
        self.core.push(super::CoreCall::Reconcile);
    }
}

/// Dynamic menu/action prefix for clicking a sidebar tab's unsaved marker (`tab.save:<tab_id>`).
pub const TAB_SAVE_PREFIX: &str = "tab.save:";

/// **Whether Save can be chosen now for a specific tab** (e.g. clicking its sidebar unsaved marker):
/// never waits, refuses under an open sheet or active save, and requires the tab to be unsaved (or have a
/// dirty in-place text draft or landing edit).
pub fn can_save_tab(
    published: &std::sync::Mutex<super::Published>,
    life: &super::Lifecycle,
    lane: &crate::queue::lane::Lane,
    save_ui: &SaveUi,
    dirty_draft_tab: Option<TabId>,
    tab: TabId,
) -> bool {
    if tab.0 == 0 || life.sheets_open() > 0 || save_ui.is_busy() {
        return false;
    }
    let pub_guard = super::lock(published);
    if pub_guard.reader.home {
        return false;
    }
    let Some(row) = pub_guard.tabs.iter().find(|r| r.tab == tab.0) else {
        return false;
    };
    row.edited || dirty_draft_tab == Some(tab) || lane.landing(tab.0)
}

/// **Whether Save can be chosen now,** from what's published and the person's lane: never waits. With an edit of the tab showing still landing (a
/// highlight reading its pages) it can, as the Save is ordered behind it (review of the lane, D3). Not under a sheet: the close prompt's own Save is how to
/// save then.
pub fn can_save(
    published: &std::sync::Mutex<super::Published>,
    life: &super::Lifecycle,
    lane: &crate::queue::lane::Lane,
    dirty_draft_tab: Option<TabId>,
) -> bool {
    let reader = super::lock(published).reader.clone();
    let has_dirty_draft = reader.shown_tab != 0 && dirty_draft_tab == Some(TabId(reader.shown_tab));
    !reader.home && (super::person_lane::once_landed(&reader, lane).edited || has_dirty_draft) && reader.save_enabled && life.sheets_open() == 0
}

/// **A save from the window, off the UI thread,** through the same command an agent's `recto save` runs, as the person's. `out` makes it a Save As. `close_after` closes the tab once it's saved, for the close prompt's Save. A hand-off waits for it, as it's a running command.
/// If an active in-place text draft exists on `tab`, commits dirty drafts first (deferring `start_save` until
/// commit succeeds, or surfacing the overflow/IME notice without saving) and closes clean drafts so Save's
/// page-origin renumbering never invalidates or redirects a live draft (Astra M4 Round 4 B2).
pub fn start_save(inner: &Arc<super::Inner>, tab: TabId, out: Option<std::path::PathBuf>, close_after: bool, answered: Option<std::time::SystemTime>) {
    // Capture the Save As approval timestamp BEFORE draft commitment so a file appearing while the draft
    // commits is NEVER treated as approved for replacement (Astra M4 Round 5 #2).
    let answered = answered.unwrap_or_else(std::time::SystemTime::now);
    // Acquire `QueuedSaveGuard` BEFORE checking/committing the draft so no concurrent click can open a new
    // draft in the gap between `commit_for_save` and `submit_save` (Astra M4 Round 10 #1).
    struct QueuedSaveGuard(std::sync::Weak<super::Inner>);
    impl Drop for QueuedSaveGuard {
        fn drop(&mut self) {
            if let Some(inner) = self.0.upgrade() {
                inner.tools.save_ui().queued.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
    inner.tools.save_ui().queued.fetch_add(1, Ordering::SeqCst);
    let queued_guard = QueuedSaveGuard(Arc::downgrade(inner));
    match inner.tools.text_editor().commit_for_save(tab, out.clone(), close_after, answered) {
        crate::text_editor::TextActionOutcome::Command(cmd) => {
            drop(queued_guard);
            let _ = super::person::submit(inner, cmd);
            return;
        }
        crate::text_editor::TextActionOutcome::Notice(msg) => {
            drop(queued_guard);
            super::person::say(inner.window.notices(), &inner.core, msg);
            return;
        }
        _ => {}
    }
    // In its place among the person's edits, so what they asked for before it is in what it writes; on a thread of its own once its turn comes, holding
    // its turn till it has begun.
    let app = Arc::downgrade(inner);
    let save = move |turn: crate::queue::lane::Turn| {
        let Some(inner) = app.upgrade() else { return };
        inner.tools.save_ui().running.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new().name("recto-save-file".into()).stack_size(1024 * 1024).spawn({
            let inner = Arc::clone(&inner);
            move || {
                let _queued = queued_guard;
                let here = crate::queue::lane::hold_here(Some(turn));
                #[cfg(test)]
                inner.core.holds.at("save_starting");
                if run_save(&inner, tab, out, close_after, answered) {
                    inner.tools.text_editor().cancel_for_tab(tab);
                }
                drop(here);
                inner.tools.save_ui().step.store(0, Ordering::SeqCst);
                inner.core.push(super::CoreCall::Reconcile);
                // Counted running until what it came to is queued, as the app's settled goes by the count ([`crate::settled`]).
                inner.tools.save_ui().running.fetch_sub(1, Ordering::SeqCst);
                super::running::ended(&inner.core);
                drop(_queued);
            }
        });
        if spawned.is_err() {
            inner.tools.save_ui().running.fetch_sub(1, Ordering::SeqCst);
            super::running::ended(&inner.core);
            inner.tools.save_ui().set_problem(Some(app::not_started()));
            inner.core.push(super::CoreCall::Reconcile);
        }
    };
    super::person::Person::of(inner).lane().submit_save(tab, Box::new(save));
}

/// Builds a tab-pinned `SavePanelModel` for `id` from the session (returns `None` if `id` has closed so callers fail closed — Astra B2).
fn save_as_panel_for_tab(session: &recto_control::host::SessionHost<recto_agent::DrawableLoader>, id: TabId, note: Option<String>) -> Option<SavePanelModel> {
    let path = session.with_session(|s| s.tabs().path_of(id))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
    Some(panel_for(id.0, &name, &folder, note))
}

/// The save of the tab the action was for, whichever is showing by now. A Save As's sheet has already asked whether to replace a file that's there, so one
/// that's there was agreed to; it's looked at here, off the UI thread (review).
fn run_save(inner: &super::Inner, id: TabId, out: Option<std::path::PathBuf>, close_after: bool, answered: std::time::SystemTime) -> bool {
    let is_doclang = inner.host.session.with_session(|s| s.tabs().tab(id).is_some_and(|tab| tab.is_doclang()));
    let command = if is_doclang && let Some(out_path) = out {
        recto_agent::Command::from(recto_agent::commands::doclang::ExportPdf {
            tab: recto_agent::TabRef::Id(id),
            out: out_path,
        })
    } else {
        let replace = match out.as_deref().map(|out| replace_answered(out, answered)) {
            Some(Err(())) => {
                inner
                    .tools
                    .save_ui()
                    .set_problem_with_panel(Some(app::appeared_after_answer()), save_as_panel_for_tab(&inner.host.session, id, None));
                return false;
            }
            Some(Ok(replace)) => replace,
            None => false,
        };
        recto_agent::Command::from(recto_agent::commands::saving::Save {
            tab: recto_agent::TabRef::Id(id),
            out,
            replace,
        })
    };
    let mut events = Vec::new();
    super::person::sent(&inner.serving, &command);
    // It holds its turn in the person's lane, so it was asked before any freeze there is now, and goes through it.
    let wrote = match inner.host.run_for_person(&command, &mut events, crate::queue::Origin::TurnCame) {
        Ok(data) => {
            let notes: Vec<&str> = data["notes"]
                .as_array()
                .map(|notes| notes.iter().filter_map(|note| note.as_str()).collect())
                .unwrap_or_default();
            // A save that wrote nothing (a Save chosen while a highlight landed, refused after all) leaves the line by the page as it is: it may say why
            // (second review of the lane, 5).
            let written = data["written"].as_bool() != Some(false);
            if notes.is_empty() {
                if written {
                    inner.window.notices().take_notice();
                }
            } else {
                inner.window.notices().say(notes.join(" "));
            }
            inner.tools.save_ui().set_problem(None);
            // Watchers hear it was saved before they hear it closed.
            inner.core.push(super::CoreCall::Events(std::mem::take(&mut events)));
            if close_after {
                super::closing::after_save(inner, id);
            }
            written
        }
        Err(error) => {
            let problem = app::problem_for(&error);
            let panel = problem.save_as_title.as_ref().and_then(|_| {
                let signed_note = matches!(
                    error.code,
                    recto_agent::Code::BREAKS_CERTIFICATION
                        | recto_agent::Code::LOCKED_BY_SIGNATURE
                        | recto_agent::Code::SIGNED_NEEDS_COPY
                        | recto_agent::Code::SIGNED_ORIGINAL
                )
                .then(|| crate::saving::UNSIGNED_COPY.to_string());
                save_as_panel_for_tab(&inner.host.session, id, signed_note)
            });
            inner.tools.save_ui().set_problem_with_panel(Some(problem), panel);
            false
        }
    };
    inner.core.push(super::CoreCall::Events(events));
    wrote
}

/// **Saving's menu ids** ([`super::menu_rows`]): File > Save, ⌘S and the Save icon are `save`, the person's on a thread of its own with the window's progress
/// and problems, and only when Save can be chosen; Save As opens its sheet, whose answer is `UiAction::SaveAs`.
pub fn row<'a>(parts: &super::row_parts::RowParts<'a>, asked: &super::menu_rows::Asked<'_>) -> Option<super::menu_rows::Row<'a>> {
    use super::menu_rows::Row;
    let parts = *parts;
    if let Some(raw_tab) = asked.id.strip_prefix(TAB_SAVE_PREFIX)
        && let Ok(tab_id) = raw_tab.parse::<u32>()
        && tab_id != 0
    {
        let target = TabId(tab_id);
        return Some(Row::own_way(
            recto_agent::commands::saving::Save {
                tab: recto_agent::TabRef::Id(target),
                out: None,
                replace: false,
            },
            "the person's tab-marker Save runs on a thread of its own for that tab, with the window's progress and problems answered in the window",
            move || {
                if parts.can_save_tab(target) {
                    parts.person().save(target);
                }
                super::HostAction::None
            },
        ));
    }
    match (asked.action.as_ref()?, asked.id) {
        (crate::menus::Action::Save, _) => Some(Row::own_way(
            recto_agent::commands::saving::Save {
                tab: "active".into(),
                out: None,
                replace: false,
            },
            "the person's Save runs on a thread of its own, with the window's progress and its problems answered in the window",
            move || {
                let shown = parts.published(|published| published.reader.shown_tab);
                if parts.can_save() && shown != 0 {
                    parts.person().save(TabId(shown));
                }
                super::HostAction::None
            },
        )),
        (crate::menus::Action::Host(host), "file.save_as") => Some(Row::host(
            "opens the Save As sheet for the person; its answer is `SaveAs` (or `export pdf` for a DocLang tab)",
            super::menu_rows::Agents::ItsOwn("`recto save --out <path>` (or `recto export pdf --out <path>` for DocLang)"),
            *host,
        )),
        _ => None,
    }
}

/// **Saving and closing, as the window asks:** Save As's sheet and its answer, what closing a document asks, and a save's problem answered. What they say
/// is `crate::saving`'s; the save itself, [`start_save`]'s; the prompt's answer, `core/closing.rs`'s.
impl super::Inner {
    /// What Save As's sheet says, for a tab-pinned save-problem offer if one is pending, else the tab showing. Never waits: from what's published.
    pub fn save_panel(&self) -> SavePanelModel {
        if let Some(panel) = self.tools.save_ui().take_pending_save_as() {
            return panel;
        }
        let reader = super::lock(&self.published).reader.clone();
        panel_for(reader.shown_tab, &reader.document_name, &reader.document_folder, reader.save_as_note)
    }

    /// Save As's sheet was answered with this path.
    pub fn save_as(self: &Arc<Self>, tab: u32, path: String) {
        if self.core.frozen.load(Ordering::SeqCst) || tab == 0 {
            return;
        }
        start_save(self, TabId(tab), Some(PathBuf::from(path)), false, Some(std::time::SystemTime::now()));
    }

    /// What closing the document showing asks. With an edit of it still landing (a highlight reading its pages)
    /// or an active dirty in-place text draft on this tab (Astra M4 Round 4 B1), it's asked as for an edited tab,
    /// as the edit is one by the time a choice runs: Save and Don't Save are ordered behind it.
    pub fn close_prompt(&self) -> ClosePrompt {
        let published = super::lock(&self.published);
        let has_dirty_draft = published.reader.shown_tab != 0 && self.tools.text_editor().dirty_draft_tab() == Some(TabId(published.reader.shown_tab));
        let edited = super::person_lane::once_landed(&published.reader, self.core.lane()).edited || has_dirty_draft;
        // Save offered only where Save works: with it off for a signed document, the way on is Save As's unsigned copy.
        let save_off = edited && !published.reader.save_enabled && !published.reader.saving;
        close_prompt(
            published.reader.shown_tab,
            &published.reader.document_name,
            edited,
            published.sidebar.undone_owner_steps,
            save_off,
            self.tools.save_ui().disagreement_now().as_deref(),
        )
    }
}

/// The kind of the save problem's sheet.
pub const SHEET_KIND: &str = "save_problem";

/// A save's problem as a sheet: OK, and Save As where a copy is the way on. Id 0: one problem shows at a time and the answer clears it.
pub fn sheet(save_ui: &SaveUi) -> Option<super::sheets::SheetModel> {
    let problem = save_ui.problem()?;
    Some(super::sheets::SheetModel {
        kind: SHEET_KIND.into(),
        id: 0,
        title: problem.title,
        message: problem.message,
        buttons: std::iter::once(problem.ok_title).chain(problem.save_as_title).collect(),
        destructive: None,
    })
}

/// A save's problem was answered: with Save As (button 1, when it was offered), its sheet opens for that tab.
pub fn sheet_answered(save_ui: &SaveUi, button: u32) -> super::HostAction {
    if save_ui.answer_problem(button == 1) {
        super::HostAction::ShowSavePanel
    } else {
        super::HostAction::None
    }
}
