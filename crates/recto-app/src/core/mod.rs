//! **The app's machinery, as the window and the socket share it:** the app's state and its parts, the session thread and what it publishes, the host every command
//! runs on, and the window's features with state of their own, a file per concern. The bridge forwards to it.

pub mod actions;
pub mod copy_link;
pub mod find;
pub mod generated_contents;
pub mod highlight;
pub mod host;
pub mod image_select;
pub mod palette;
pub mod printing;
pub mod proof_draw;
pub mod qa;
pub mod reconcile;
pub mod removal;
pub mod saver;
pub mod saving;
pub mod session;
pub mod sheets;
pub mod sleeper;
pub mod snapshot_tool;
pub mod start;
pub mod tools;
pub mod updates;

mod answer_parts;
pub(crate) mod closing;
pub(crate) mod command_kinds;
mod comparison;
mod contents;
pub mod controls;
pub mod editing;
#[cfg(test)]
mod headless;
pub(crate) mod keeper;
pub(crate) mod keeping;
mod launching;
mod life;
mod link_open;
pub mod menu_rows;
mod navigation;
mod opening;
pub(crate) mod page_ids;
mod palette_link;
pub mod person;
mod person_lane;
pub mod places;
mod quitting;
mod record_commands;
pub mod row_parts;
pub(crate) mod running;
pub mod showing;
mod unlocking;
mod viewing;
pub mod window;
mod window_rows;
pub mod zoom;

pub use contents::rail_rows;
pub use host::*;
pub use life::Lifecycle;
use opening::*;
pub use reconcile::*;
use recto_agent::Code;
pub use session::*;
pub use start::*;
pub use tools::Tools;
use unlocking::*;
pub use window::{AppState, Window, WindowPlacement};

use crate::RecentFile;
use crate::SelectionNotice;
use crate::SidebarRow;
use crate::hand_off::{BusyItem, HandOffCheck, HandOffError, HandOffReport};
use crate::menus::{self, HostAction};
use crate::queue::{CoreCall, CoreQueue, FileRead, Flushed, Reading};
use crate::reader_view::ReaderView;
use crate::records::{HighlightRect, ReaderOp, ScreenInfo};
use crate::watchdog::Watchdog;
use crate::{ContentsEntry, PaneSnapshot, panes};
use crate::{linking, lock, passwords};
use qa::QaBridge;
use recto_agent::{AgentError, Command, Condition, ConditionState, DrawableLoader, Event};
use recto_control::StatePaths;
use recto_control::host::{Host, SessionHost, kept_json, store_error};
use recto_control::indexing::Notifier;
use recto_control::record_store::{Loaded, notice_for};
use recto_control::server::{Announcer, Limits, Server, Stopper};
use recto_core::{DocFacts, OpenError};
use recto_platform::FileStamp;
use recto_reader::engine::EngineEvents;
use recto_reader::tiles::PageMap;
use recto_reader::{Engine, PaperKind};
use recto_session::HistorySource;
use recto_session::record::{self, FileStatus, look_at_file};
use recto_session::{DocLoader, DrawNote, Paper, TabId, ViewSettings};
use saver::Saver;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where the chosen paper is remembered, in the state folder.
pub const PAPER_FILE: &str = "paper";

/// Whether the agent icon is hidden, there too. It's here only if it is.
pub const AGENT_ICON_FILE: &str = "agent-icon-hidden";

/// How long the window waits for the state to be read. Longer means the state's disk isn't answering, and the app starts without it for now.
pub const RESTORE_PATIENCE: Duration = Duration::from_secs(1);

/// How long the window waits for the page to be drawn before it shows anyway. About what a heavy page takes.
pub const SHOW_PATIENCE: Duration = Duration::from_millis(1200);

/// The thread a first frame's news goes on: room to start a worker and draw, and only address space until it's used.
pub const UPDATE_FRAME_STACK: usize = 1024 * 1024;

/// How long a socket that's taken is tried again, in case what has it is on its way out.
pub const SOCKET_PATIENCE: Duration = Duration::from_secs(1);

/// How long a quit waits for the state to go out, before asking.
pub const QUIT_PATIENCE: Duration = Duration::from_millis(crate::listener::QUIT_PATIENCE_MS);

/// The most contents rows one call hands over. More than any screen shows.
pub const MAX_CONTENTS_FETCH: u32 = 256;

/// **`qa save-from`'s signature check,** on what was found of the file's signatures: a person's signature refuses it, and so does a file that couldn't be looked
/// at, as the save itself refuses what it can't look through (review round 2).
pub fn save_from_signature_check(facts: Result<recto_core::save::SignatureFacts, recto_core::OpenError>) -> Result<(), AgentError> {
    match facts {
        Ok(facts) if !facts.has_persons_signature() => Ok(()),
        Ok(_) => Err(AgentError::new(
            Code::SIGNED_NEEDS_COPY,
            recto_core::save::SaveError::SignedNeedsCopy.message(),
            recto_agent::exit::FAILED,
        )),
        Err(error) => Err(AgentError::new(
            Code::lower(error.code()),
            format!("{} Its signatures couldn't be looked at, so nothing was put in place.", error.message()),
            recto_agent::exit::FAILED,
        )),
    }
}

/// What the session thread remembers between looks.
#[derive(Default)]
pub struct Synced {
    /// Each pane, left to right: one, or a comparison's.
    pub panes: Vec<PaneSynced>,
    pub paper: Option<PaperKind>,
    /// The tab being read, whose contents the sidebar has.
    pub active: Option<TabId>,
    /// How many page views there are.
    pub count: usize,
}

/// The state the UI thread pulls, swapped whole. A short lock, never held across anything slow.
pub struct Published {
    /// Files opened lately, newest first, for Open Recent and ⌘K, so neither asks the session.
    pub recent: Arc<Vec<RecentFile>>,
    /// What `recent` was built from: the session's list's version and the tabs' version.
    pub recent_key: Option<(u64, u64)>,
    /// Each pane's contents and page labels, for a link's hint: the UI thread reads them here and never asks the session.
    pub pane_tocs: Vec<Option<Arc<recto_core::Toc>>>,
    pub sidebar: Arc<crate::SidebarView>,
    pub tabs: Arc<Vec<crate::SidebarRow>>,
    pub contents: Arc<Vec<ContentsEntry>>,
    pub rail_filled: u32,
    pub reader: ReaderView,
}

impl Published {
    /// What's published before the session thread's first pass: no tabs, the home screen, white paper.
    pub fn empty() -> Self {
        Self {
            recent: Arc::new(Vec::new()),
            recent_key: None,
            pane_tocs: Vec::new(),
            contents: Arc::new(Vec::new()),
            rail_filled: 0,
            tabs: Arc::new(Vec::new()),
            sidebar: Arc::new(crate::empty_sidebar()),
            reader: ReaderView::home(),
        }
    }
}

pub struct Inner {
    /// Small state, and no thread or timer of its own at rest.
    pub updates: Arc<recto_update::updater::Updater>,
    pub host: Arc<AppHost>,
    pub engine: Engine,
    /// A comparison's panes past the first, and what the UI thread needs to keep them in step.
    pub panes: panes::Panes,
    pub core: Arc<CoreQueue>,
    pub(crate) listener: Arc<dyn crate::Listener>,
    pub published: Mutex<Published>,
    pub saver: Arc<Saver>,
    /// **What's kept on disk** ([`sleeper::OnDisk`]): the record's keeper and the sleeper, held by the threads that write them in the app's place.
    pub(crate) on_disk: sleeper::OnDisk,
    pub qa: Option<Arc<QaBridge>>,
    /// Passwords typed for protected files that are open, shared with every page view's workers. Memory only.
    pub(crate) keys: Arc<recto_reader::engine::Keyring>,
    /// Shared with the control socket's thread, which holds nothing else of the core while it serves, so the session's end goes by the machine too.
    pub life: Arc<Lifecycle>,
    pub serving: Serving,
    pub window: Window,
    pub tools: Tools,
}

/// **The control socket:** where the state lives, the server waiting for the session to be as it was, and what stops it and announces to its watchers.
pub struct Serving {
    /// The control socket, ready to run once the session's as it was, so nothing asks about an empty one or opens over it.
    pub(crate) waiting_server: Mutex<Option<Server>>,
    pub(crate) stopper: Mutex<Option<Stopper>>,
    pub(crate) announcer: Mutex<Option<Announcer>>,
    pub paths: Option<StatePaths>,
    /// Whether the socket is served at all. The app's always is; a test's core has none unless it asks, so nothing binds it later either.
    pub(crate) socket: bool,
    /// What the session thread announced, and the person's commands sent, for a test that's asked to hear them
    /// ([`crate::testkit::headless::HeadlessApp::hear_events`]): a test's core has no socket, and its watchers are who hear a person's events. Nothing's kept
    /// until a test asks.
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) heard: Mutex<crate::testkit::heard::Overheard>,
    /// Where a test comes between the reads of the views' places and their take-in, and the looks counted: [`crate::testkit::place_seams::PlaceSeams`].
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) place_seams: crate::testkit::place_seams::PlaceSeams,
}

/// What's in flight, for an update to wait for. A save from the window counts here, and an agent's save or an export is a command. `commands` counts every
/// command running through the host, `agents` those of them an agent's, and `persons` the person's commands on threads of their own, from when they're
/// asked for (parked in their lane among them) to when what came of them is said: those are the person's, not an agent's (review of S2, S1). Each is
/// counted as what it is, so neither hides the other (the phase's closing read, 2026-11-15: an agent's was every command less the person's, which a
/// parked edit of the person's, counted but not yet a command, took it below); a command through the host that's neither an agent's nor counted the
/// person's yet is the person's.
pub fn hand_off_check_parts(inner_reads: u32, sheets: u32, commands: u32, agents: u32, persons: u32, saves: u32, printing: bool) -> Vec<BusyItem> {
    let item = |code: &str, message: &str| BusyItem {
        code: code.to_string(),
        message: message.to_string(),
    };
    let mut busy = Vec::new();
    if sheets > 0 {
        busy.push(item("sheet_open", "A sheet or panel is open over the window."));
    }
    if agents > 0 {
        busy.push(item("agent_command", "An agent's command is running."));
    }
    if persons > 0 || commands > agents {
        busy.push(item("person_command", "Something you asked for is still being done."));
    }
    if inner_reads > 0 {
        busy.push(item("file_opening", "A file is being opened."));
    }
    // An update waits for a save to finish, then goes on with what it wrote (SPEC decision 24).
    if saves > 0 {
        busy.push(item("saving", "A document is being saved."));
    }
    // A print's pages are drawn by a command-like thread, but once they're ready the system's printing has them, which no thread here counts.
    if printing {
        busy.push(item("printing", "A print is being prepared or printed."));
    }
    busy
}

pub fn hand_off_check(host: &AppHost) -> HandOffCheck {
    let Some(inner) = host.saver.inner() else {
        return HandOffCheck {
            safe: false,
            busy: Vec::new(),
            seconds_since_input: 0.0,
        };
    };
    inner.hand_off_check()
}

impl Inner {
    pub fn hand_off_check(&self) -> HandOffCheck {
        let busy = running::Running::now(&self.life, &self.host, &self.tools).busy();
        let last = self.life.last_input_ms();
        let now = self.life.now_ms();
        HandOffCheck {
            safe: busy.is_empty(),
            busy,
            seconds_since_input: now.saturating_sub(last) as f64 / 1000.0,
        }
    }

    /// **The hand-off.** If nothing's in flight, stops taking commands and what a person does, writes everything, forces it all to the drive, and reads it back. On success the state is exactly what comes back, and the caller quits with no prompt, by [`AppCore::hand_off_quit_now`], which goes only after this has said yes. Otherwise it says why, everything's taken again, and nothing's changed. Waits on the disk, so never on the UI thread.
    pub fn hand_off(&self, limit: Duration) -> Result<HandOffReport, HandOffError> {
        let check = self.hand_off_check();
        if !check.safe {
            return Err(HandOffError::Busy { items: check.busy });
        }
        self.carry_out(self.life.step(crate::lifecycle::Event::HandOffWriting));
        let undo = || self.carry_out(self.life.step(crate::lifecycle::Event::HandOffUndone));
        // What slipped in as that was set is counted by now, and what's coming will see the flag.
        let check = self.hand_off_check();
        if !check.safe {
            undo();
            return Err(HandOffError::Busy { items: check.busy });
        }
        match self.saver.flush(true, limit) {
            Ok(report) => {
                // A file still being read when that gave up would have shown as an error: this is what says nothing's left over.
                let check = self.hand_off_check();
                if !check.safe {
                    undo();
                    return Err(HandOffError::Busy { items: check.busy });
                }
                self.carry_out(self.life.step(crate::lifecycle::Event::HandOffWritten));
                Ok(report.into())
            }
            Err(error) => {
                undo();
                Err(HandOffError::NotSaved {
                    code: error.code.to_string(),
                    message: error.message,
                })
            }
        }
    }

    /// Whether commands and what a person does are being taken.
    pub fn set_frozen(&self, frozen: bool) {
        self.host.handing_off.store(frozen, Ordering::SeqCst);
        self.core.frozen.store(frozen, Ordering::SeqCst);
        // A freeze that lifts (the hand-off didn't go ahead) lets Find try the step it kept: its news may have come while frozen.
        if !frozen {
            self.core.push(CoreCall::Find(crate::find::FindCall::News));
        }
    }

    /// Quits now, if a hand-off has really got this far. Says whether the host's been told to: the first ask tells it, and one after says yes and tells it nothing
    /// more ([`crate::lifecycle::Event::HandOffQuit`]).
    pub fn hand_off_quit_now(&self) -> bool {
        self.carry_out(self.life.step(crate::lifecycle::Event::HandOffQuit));
        self.life.told_to_quit()
    }

    /// The hand-off isn't going ahead.
    pub fn hand_off_cancelled(&self) {
        self.carry_out(self.life.step(crate::lifecycle::Event::HandOffUndone));
    }

    /// The reader's moved on from what they were told about the session as a whole.
    pub fn notice_read(&self) {
        if lock(&self.host.notice).take().is_some() {
            self.saver.view_changed();
            self.core.push(CoreCall::Reconcile);
        }
    }

    /// Everything the record holds and QA compares: the record as it would be written, and each tab's edits in full.
    pub fn state_json(&self) -> Value {
        let (record, _) = self.gather_record();
        let mut value = serde_json::to_value(&record).unwrap_or(Value::Null);
        let lists = self.host.session.with_session(|session| {
            session
                .tabs()
                .iter()
                .filter_map(|tab| {
                    let mut rec = session.list_record_anywhere(tab.id)?;
                    // B7 / edit-mode.md §3.3: never emit raw document or edited text in diagnostics / `qa state`.
                    recto_session::edit::text::redact_record(&mut rec);
                    Some((tab.id.0.to_string(), serde_json::to_value(rec).ok()?))
                })
                .collect::<serde_json::Map<_, _>>()
        });
        value["edits_full"] = Value::Object(lists);
        value
    }

    /// What QA reads of how a restore and the record went, none of it what the user sees.
    pub fn record_report(&self) -> Value {
        let (writes, appends) = self.saver.store.writes();
        let wrote_bytes = || {
            // Where a test holds a report, as a writer flushing to a slow disk holds the store.
            #[cfg(test)]
            headless::life_locks::a_report_reads_the_store();
            self.saver.store.wrote_bytes()
        };
        // The first showing is copied under its short lock and the answer built after it's let go, so nothing the answer reads (the life, the sleeper, the
        // store, whose writer holds its own lock across a flush to the disk) is waited on holding the lock the window takes as it's shown.
        let first_shown = self.life.first_shown();
        let pages = page_ids::report(&self.host, self.tools.page_ids());
        json!({ "first_shown": first_shown, "session_thread": { "parks": self.core.parks(), "timeouts": self.core.timeouts() }, "remade": self.life.remade(), "sleep": self.on_disk.sleeper().report(), "writes": writes, "appends": appends, "wrote_bytes": wrote_bytes(), "failed": self.saver.has_failed(), "pages": pages })
    }

    /// The person touched the app: the life notes it ([`Lifecycle::note_input`]), and a notice they've moved on from goes.
    pub fn note_input(&self) {
        self.life.note_input();
        // One lock per input, and an uncontended one. It's what lets a notice go when the reader has moved on.
        self.notice_read();
    }
}

#[cfg(test)]
mod tests {
    use recto_control::record_store::{Flavor, RecordStore};
    use recto_reader::EngineConfig;
    /// Failure (review round 2 of stage 2): `qa save-from` lets a file whose signatures couldn't be looked at through the signature check, so a crash test can put a file in place over a signed one the save itself would refuse. A signed file and one that won't open are both refused; an unsigned one goes.
    #[test]
    fn save_from_refuses_a_file_it_cant_look_at() {
        use recto_core::save::SignatureFacts;
        assert!(super::save_from_signature_check(Ok(SignatureFacts::default())).is_ok());
        assert_eq!(
            super::save_from_signature_check(Ok(SignatureFacts {
                signed: true,
                ..SignatureFacts::default()
            }))
            .unwrap_err()
            .code,
            "signed_needs_copy"
        );
        let unreadable = recto_core::save::signature_facts_of(std::path::Path::new("/nowhere/at/all.pdf"));
        assert!(unreadable.is_err());
        assert_eq!(super::save_from_signature_check(unreadable).unwrap_err().code, "not_found");
    }

    use super::*;

    /// Failure: an update goes ahead while a document is being saved from the window, so the app quits under the save (SPEC decision 24: a running save finishes first). Each thing in flight is named, and a save is one of them.
    #[test]
    fn a_hand_off_waits_for_a_save() {
        assert!(hand_off_check_parts(0, 0, 0, 0, 0, 0, false).is_empty());
        let busy = hand_off_check_parts(0, 0, 0, 0, 0, 1, false);
        assert_eq!(busy.iter().map(|item| item.code.as_str()).collect::<Vec<_>>(), ["saving"]);
        assert_eq!(hand_off_check_parts(1, 1, 2, 1, 1, 1, true).len(), 6);
    }

    /// Failure (review of S2, S1): during the person's own print, or another command of theirs on its own thread, the update's check says "An agent's
    /// command is running.", which is an agent's word for the person's action; or an agent's command beside the person's isn't named.
    #[test]
    fn a_persons_command_is_named_as_theirs() {
        let codes = |commands, agents, persons| {
            hand_off_check_parts(0, 0, commands, agents, persons, 0, false)
                .into_iter()
                .map(|item| item.code)
                .collect::<Vec<_>>()
        };
        assert_eq!(codes(1, 0, 1), ["person_command"], "the person's command, running through the host");
        assert_eq!(
            codes(0, 0, 1),
            ["person_command"],
            "the person's command, before it runs or as what came of it is said"
        );
        assert_eq!(codes(2, 1, 1), ["agent_command", "person_command"], "and an agent's beside it");
        assert_eq!(
            codes(1, 1, 2),
            ["agent_command", "person_command"],
            "and an agent's beside the person's parked edit"
        );
    }

    /// Failure: an update quits the app mid-print, because the check only counted running commands, and a print's thread is done before the system's printing has its file (review, 2026-11-08).
    #[test]
    fn a_hand_off_waits_for_a_print() {
        let busy = hand_off_check_parts(0, 0, 0, 0, 0, 0, true);
        assert_eq!(busy.iter().map(|item| item.code.as_str()).collect::<Vec<_>>(), ["printing"]);
    }

    struct TestEngineEvents;

    impl EngineEvents for TestEngineEvents {
        fn ops_ready(&self) {}
        fn note_changed(&self) {}
        fn page_moved(&self) {}
        fn page_drawn(&self, _tab: u32, _page: u32, _failure: Option<&'static str>, _asked: u64) {}
    }

    /// Failure (review 1 of the slow mode): an arm of the session thread's loop left it early, with `continue`, and skipped what every call ends with. The state's coming in announced nothing it did and left Find's field behind for the window made from it (CI, run 43062872948), and a flush's own changes were never announced. Only these leave early, each for its reason: a person's open before the state's in, put off whole; a drawn page, which announces itself and makes no view; and the state's coming in, after its tail, before the host's told.
    #[test]
    fn every_call_on_the_session_thread_ends_with_what_every_call_ends_with() {
        let source = include_str!("session.rs");
        let body = &source[source.find("fn session_thread(").unwrap()..source.find("fn after_call(").unwrap()];
        let body = &body[body.find("match call {").unwrap()..];
        let mut arm = "";
        let mut early = Vec::new();
        let mut tail_before = std::collections::HashSet::new();
        for line in body.lines() {
            let trimmed = line.trim_start();
            if line.len() - trimmed.len() == 12 && trimmed.starts_with("CoreCall::") {
                arm = trimmed.split(['(', ' ']).next().unwrap();
            }
            if trimmed.starts_with("after_call(") {
                tail_before.insert(arm);
            }
            if trimmed == "continue;" {
                early.push(arm);
            }
        }
        assert_eq!(
            early,
            ["CoreCall::Restored", "CoreCall::LateRead", "CoreCall::LateRead", "CoreCall::Page"],
            "the arms that leave early"
        );
        assert!(
            tail_before.contains("CoreCall::Restored") && tail_before.contains("CoreCall::LateRead"),
            "the state's coming in ends with the tail before it goes"
        );
    }

    /// Failure: an agent at Control quits the app out from under the person using it, with no prompt, by `recto stop`. In a normal app it's refused, and the words are for whoever's asking.
    #[test]
    fn stop_is_refused_by_a_normal_app() {
        let state = recto_testpdf::TempDir::new("rf-");
        let host = AppHost::new(
            Engine::new(EngineConfig::default(), Arc::new(TestEngineEvents)),
            SessionHost::new(DrawableLoader),
            Arc::new(CoreQueue::default()),
            None,
            Arc::new(Saver::new(
                RecordStore::open(&StatePaths::overridden(&state).unwrap(), Flavor::App),
                Arc::new(CoreQueue::default()),
                Arc::new(crate::clock::SystemClock::new()),
            )),
        );
        assert_eq!(host.stop_refusal().expect("refused").code, "only_the_user_quits");
    }
}
