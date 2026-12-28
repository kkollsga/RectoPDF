//! **The session the socket and the app share:** the host every command runs on, and what the page views tell the app.

use super::*;
use recto_agent::Code;
use recto_agent::commands::Move;
use recto_agent::commands::view::{Palette, View};
use recto_agent::{Actor, Runs};

#[cfg(test)]
mod route_tests;

/// What a command asked past a hand-off's or a quit's freeze is refused with.
pub(super) const HELD_BACK: &str = "The app is being updated, so this wasn't done.";

/// The session the socket and the app share.
pub struct AppHost {
    pub engine: Engine,
    pub session: SessionHost<DrawableLoader>,
    pub core: Arc<CoreQueue>,
    pub qa: Option<Arc<QaBridge>>,
    pub saver: Arc<Saver>,
    /// Commands running now, which an update waits for. Not the ones that only ask about the state.
    pub running: AtomicU32,
    /// Those of them anything of which can be in what a quit writes, which a quit waits for ([`super::command_kinds::changes`]).
    pub changing: AtomicU32,
    /// Those of them an agent's, which a hand-off names as an agent's: counted as they run, not worked out from the person's, which are counted from
    /// when they're asked, so neither hides the other (the phase's closing read, 2026-11-15).
    pub agents: AtomicU32,
    /// An update is under way, past the last look: what's written is what comes back, so nothing more is done.
    pub handing_off: AtomicBool,
    /// What a read of the record told the reader, while they've not moved on.
    pub notice: Mutex<Option<String>>,
    /// Who's watching over the socket, once it runs: the session's news goes on to them. See [`AppHost::listen`].
    pub watchers: Mutex<Option<Notifier>>,
}

/// **A command counted running until this is dropped** ([`AppHost::counted`]), as it returns or as its thread unwinds.
struct Counted<'a> {
    host: &'a AppHost,
    changes: bool,
    agents: bool,
}

impl<'a> Counted<'a> {
    fn start(host: &'a AppHost, changes: bool, agents: bool) -> Self {
        host.running.fetch_add(1, Ordering::SeqCst);
        if changes {
            host.changing.fetch_add(1, Ordering::SeqCst);
        }
        if agents {
            host.agents.fetch_add(1, Ordering::SeqCst);
        }
        Self { host, changes, agents }
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        if self.agents {
            self.host.agents.fetch_sub(1, Ordering::SeqCst);
        }
        self.host.command_ended(self.changes);
    }
}

impl AppHost {
    /// The host, with nothing running, nothing said and no watchers yet.
    pub(super) fn new(engine: Engine, session: SessionHost<DrawableLoader>, core: Arc<CoreQueue>, qa: Option<Arc<QaBridge>>, saver: Arc<Saver>) -> Self {
        Self {
            engine,
            session,
            core,
            qa,
            saver,
            running: AtomicU32::new(0),
            changing: AtomicU32::new(0),
            agents: AtomicU32::new(0),
            handing_off: AtomicBool::new(false),
            notice: Mutex::new(None),
            watchers: Mutex::new(None),
        }
    }

    /// **A command run as `origin` says it was asked:** one asked before a freeze whose turn in the person's lane has come goes through it
    /// ([`crate::queue::Origin::held_back_by_a_freeze`]), as on the session thread's queue; anything else asked now is refused past it.
    pub fn run_as(&self, actor: Actor, command: &Command, events: &mut Vec<Event>, origin: crate::queue::Origin) -> Result<Value, AgentError> {
        self.counted(actor, command, origin, |cmd| self.run_counted(actor, cmd, events))
    }

    /// **A command of the person's at the window, as `origin` says it was asked:** as [`Self::run_as`] with [`Actor::Person`], counted the same, by the
    /// person's own door, which alone carries their passwords to their own Find and Print ([`SessionHost::run_for_person`]). The server holds this host as
    /// a [`Host`], whose `run` is [`Self::run_as`]: it can't reach this.
    pub fn run_for_person(&self, command: &Command, events: &mut Vec<Event>, origin: crate::queue::Origin) -> Result<Value, AgentError> {
        self.counted(Actor::Person, command, origin, |command| {
            // A close queued after Save must not discard a newer dirty text draft opened while writing (Astra M4 R5 #3).
            if origin == crate::queue::Origin::Finishing
                && matches!(command, Command::Move(Move::Close(_)))
                && let Some(draft_tab) = self.saver.inner().and_then(|inner| inner.tools.text_editor().dirty_draft_tab())
                && self.session.acted_tab(command) == Some(draft_tab)
            {
                return Err(AgentError::new(
                    Code::UNSAVED_CHANGES,
                    "A new text edit is active in this tab since it was saved, so it wasn't closed.",
                    recto_agent::exit::FAILED,
                ));
            }
            match command.route() {
                Runs::App => self.run_app(Actor::Person, command, events),
                Runs::Record => self.session.run(Actor::Person, command, events),
                Runs::Session | Runs::Server => {
                    let result = self.session.run_for_person(command, events);
                    self.core.push(CoreCall::Reconcile);
                    result
                }
            }
        })
    }

    /// `run`, counted for a hand-off and a quit, and refused past a freeze or while keeping the record settles, as [`Self::run_as`] says.
    fn counted(
        &self,
        actor: Actor,
        command: &Command,
        origin: crate::queue::Origin,
        run: impl FnOnce(&Command) -> Result<Value, AgentError>,
    ) -> Result<Value, AgentError> {
        let asks_only = command.only_asks();
        // While keeping the record is settling, an agent's command that isn't a look is refused before it's counted, so none is ever under way then
        // (`keeping::answers_agents`).
        if actor.is_agent() && !super::keeping::answers_agents(command) && self.saver.inner().is_some_and(|inner| inner.life.keeping().refuses_agents_changes())
        {
            return Err(
                AgentError::new(Code::BUSY, "RectoPDF is still starting, so this wasn't done.", recto_agent::exit::BUSY).then("Try again in a moment."),
            );
        }
        // Preserve the first bound target through execution so a tab switch cannot re-resolve `Active` (Astra M4 R9 #1).
        let bound = self.guard_and_bind_dirty_draft(actor, command)?;
        let command = bound.as_ref().unwrap_or(command);
        // Counted first, and then looked: a hand-off that's set this flag and sees no count can't have this one slip past both looks. Past the last look, a change would be lost: what's been written is what comes back.
        let changes = !asks_only && super::command_kinds::changes(command);
        // Let go as this returns, however: a command that panicked was counted running for good.
        let _counted = (!asks_only).then(|| Counted::start(self, changes, actor.is_agent()));
        if !asks_only && self.handing_off.load(Ordering::SeqCst) && origin.held_back_by_a_freeze() {
            return Err(AgentError::new(Code::BUSY, HELD_BACK, recto_agent::exit::BUSY).then("Try again in a moment, when it's back."));
        }
        #[cfg(test)]
        self.core.holds.at(command.tag());
        run(command)
    }

    /// **News from outside a command** (the page-identity thread's): to the watchers, by the one outlet that judges what of it may go to an agent
    /// ([`recto_agent::withheld`]). The window hears of it by the reconcile its sender asks for.
    pub(crate) fn tell(&self, events: Vec<Event>) {
        if let Some(notify) = lock(&self.watchers).clone() {
            notify(events);
        }
    }

    /// **The session's news reaches the app from the start, and watchers once the socket runs** (slow mode, 2026-11-11: with the socket's first answer late, Find came back with its hits and not the hit gone to). The app heard of Find's hits and of generated contents only once the socket's server ran and attached, so what finished before that, or all of it with the socket another session's, was heard by nobody. Given once, as the session takes it once.
    pub fn listen(self: &Arc<Self>) {
        let core = Arc::clone(&self.core);
        let host = Arc::downgrade(self);
        self.session.attach(Arc::new(move |events: Vec<Event>| {
            if events.iter().any(|event| event.name() == "contents_generated") {
                core.push(CoreCall::GeneratedFinished);
            }
            // The Finder's news, for the sidebar's list and a step waiting for hits.
            if events.iter().any(|event| matches!(event.name(), "find_changed" | "find_finished")) {
                core.push(CoreCall::Find(find::FindCall::News));
            }
            if let Some(notify) = host.upgrade().and_then(|host| lock(&host.watchers).clone()) {
                notify(events);
            }
        }));
    }
}

impl Host for AppHost {
    /// A command asked now, an agent's or the person's: a hand-off's or a quit's freeze holds it back.
    fn run(&self, actor: Actor, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        self.run_as(actor, command, events, crate::queue::Origin::Input)
    }

    fn check(&self, condition: Condition, tab: &recto_agent::TabRef, page: Option<u32>) -> ConditionState {
        self.session.check(condition, tab, page)
    }

    fn tab_count(&self) -> u32 {
        self.session.tab_count()
    }

    /// Quitting is the person's. A quiet run is someone's test, and stops when it's told to.
    fn stop_refusal(&self) -> Option<AgentError> {
        self.qa.is_none().then(recto_agent::only_the_user_quits)
    }

    /// Nothing's lost by this session ending: its edits are in the state record, if it's the one keeping it and writing it (`Keeper::may_write`: not while a
    /// late try is back with the lock and not yet decided on, when the person may have started working in a window that won't be remembered).
    fn unsaved_tabs(&self) -> Vec<(TabId, String)> {
        let writes = self
            .saver
            .inner()
            .map_or_else(|| self.saver.store.holds_the_record(), |inner| inner.on_disk.keeper().may_write());
        if writes { Vec::new() } else { self.session.unsaved_tabs() }
    }

    fn acted_tab(&self, command: &Command) -> Option<TabId> {
        self.session.acted_tab(command)
    }

    fn for_watchers(&self, events: &mut Vec<Event>) {
        self.session.for_watchers(events);
    }

    fn attach(&self, notify: Notifier) {
        // The session's been told since the start, by `listen`: from now its news goes on to watchers too.
        *lock(&self.watchers) = Some(notify);
    }

    fn shut_down(&self) {
        self.session.shut_down();
    }

    fn access_is_off(&self) {
        self.session.access_is_off();
    }
}

impl AppHost {
    /// **A command counted in [`Self::running`] has ended,** and in [`Self::changing`] if it `changes`: said to what waits for what's running
    /// ([`super::running::ended`]).
    pub fn command_ended(&self, changes: bool) {
        self.running.fetch_sub(1, Ordering::SeqCst);
        if changes {
            self.changing.fetch_sub(1, Ordering::SeqCst);
        }
        super::running::ended(&self.core);
    }

    /// Refuses agent commands that would leave Edit Text / Edit Mode or close/mutate a tab owning an active
    /// dirty or committing in-place text draft, AND binds any allowed tab-mutating agent command to the exact
    /// checked `TabRef::Id` so a concurrent tab switch cannot redirect execution onto the protected draft tab
    /// (Astra M4 R2 B1 + R3 B1 + R4 B2/B3 + R5 #4).
    fn guard_and_bind_dirty_draft(&self, actor: Actor, command: &Command) -> Result<Option<Command>, AgentError> {
        if !actor.is_agent() || !actor.may(command.access()) {
            return Ok(None);
        }
        let Some(draft_tab) = self.saver.inner().and_then(|inner| inner.tools.text_editor().dirty_draft_tab()) else {
            return Ok(None);
        };
        let leaves_text_edit = matches!(
            command,
            Command::Edit(recto_agent::commands::Edit::EditMode(m)) if m.set == recto_agent::commands::words::OnOff::Off
        ) || matches!(
            command,
            Command::Edit(recto_agent::commands::Edit::EditTool(t)) if t.tool != recto_session::EditTool::Text
        ) || matches!(
            command,
            Command::Move(Move::View(View {
                grid: Some(recto_agent::commands::view::Shown::On | recto_agent::commands::view::Shown::Toggle),
                ..
            }))
        );
        if leaves_text_edit {
            return Err(AgentError::new(
                Code::BUSY,
                "A text edit is currently active in the window, so the mode wasn't changed.",
                recto_agent::exit::BUSY,
            )
            .then("Wait until the user finishes or cancels their text edit."));
        }
        // B8: For PageTransfer, check AND bind BOTH `from` AND `to` tabs against `draft_tab`!
        if let Command::Edit(recto_agent::commands::Edit::PageTransfer(t)) = command {
            let resolve_ref = |r: &recto_agent::TabRef| {
                self.session
                    .acted_tab(&Command::from(recto_agent::commands::editing::Discard { tab: r.clone() }))
            };
            let from_id = resolve_ref(&t.from);
            let to_id = resolve_ref(&t.to);
            if from_id == Some(draft_tab) || to_id == Some(draft_tab) {
                return Err(AgentError::new(
                    Code::BUSY,
                    "A text edit is currently active in one of those tabs, so pages weren't transferred.",
                    recto_agent::exit::BUSY,
                )
                .then("Wait until the user finishes or cancels their text edit."));
            }
            if (from_id.is_none() && !matches!(t.from, recto_agent::TabRef::Id(_))) || (to_id.is_none() && !matches!(t.to, recto_agent::TabRef::Id(_))) {
                return Err(AgentError::new(
                    Code::BUSY,
                    "A text edit is currently active, so an unresolved tab selector couldn't be verified safely.",
                    recto_agent::exit::BUSY,
                )
                .then("Name both tabs by #id or wait until the user finishes their text edit."));
            }
            if let (Some(fid), Some(tid)) = (from_id, to_id) {
                let mut bound = t.clone();
                bound.from = recto_agent::TabRef::Id(fid);
                bound.to = recto_agent::TabRef::Id(tid);
                return Ok(Some(Command::Edit(recto_agent::commands::Edit::PageTransfer(bound))));
            }
            return Ok(None);
        }
        let affects_draft_tab = matches!(
            command,
            Command::Move(Move::Close(_))
                | Command::Edit(
                    recto_agent::commands::Edit::Discard(_)
                        | recto_agent::commands::Edit::Save(_)
                        | recto_agent::commands::Edit::Undo(_)
                        | recto_agent::commands::Edit::Redo(_)
                        | recto_agent::commands::Edit::PageMove(_)
                        | recto_agent::commands::Edit::PageDelete(_)
                        | recto_agent::commands::Edit::PageBlank(_)
                        | recto_agent::commands::Edit::PageDuplicate(_)
                        | recto_agent::commands::Edit::PagePaste(_)
                        | recto_agent::commands::Edit::PageBox(_)
                        | recto_agent::commands::Edit::PageInsertImage(_)
                        | recto_agent::commands::Edit::PageExtract(_)
                        | recto_agent::commands::Edit::TextEditAdd(_)
                )
        );
        if !affects_draft_tab {
            return Ok(None);
        }
        let resolved = self.session.acted_tab(command);
        if resolved == Some(draft_tab) {
            return Err(AgentError::new(
                Code::BUSY,
                "A text edit is currently active in that tab, so it wasn't closed or altered.",
                recto_agent::exit::BUSY,
            )
            .then("Wait until the user finishes or cancels their text edit."));
        }
        if let Some(id) = resolved {
            let mut bound = command.clone();
            if let Some(slot) = draft_guarded_tab_mut(&mut bound) {
                *slot = recto_agent::TabRef::Id(id);
                return Ok(Some(bound));
            }
        } else if draft_guarded_tab_mut(&mut command.clone()).is_some_and(|t| !matches!(t, recto_agent::TabRef::Id(_))) {
            return Err(AgentError::new(
                Code::BUSY,
                "A text edit is currently active, so an unresolved tab selector couldn't be verified safely.",
                recto_agent::exit::BUSY,
            )
            .then("Name the target tab by #id or wait until the user finishes their text edit."));
        }
        Ok(None)
    }

    /// Where a command goes, by its declared route: the app's own to [`Self::run_app`], the rest to the session.
    pub fn run_counted(&self, actor: Actor, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        let bound = self.guard_and_bind_dirty_draft(actor, command)?;
        let command = bound.as_ref().unwrap_or(command);
        match command.route() {
            Runs::App => self.run_app(actor, command, events),
            // The record's commands are the session's, with the app's record: they change nothing the window needs to look at again.
            Runs::Record => self.session.run(actor, command, events),
            Runs::Session | Runs::Server => self.run_session(actor, command, events),
        }
    }

    /// A command the session answers, and what the window does after it.
    fn run_session(&self, actor: Actor, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        // Check actor level before resolving/binding tab selectors so unauthorized agents always get a
        // permission refusal rather than leaking tab-resolution or active-draft state.
        if !actor.may(command.access()) {
            return self.session.run(actor, command, events);
        }
        // Track agent/direct saves in `SaveUi::queued` (Dekker-ordered with UI draft opens) so no new
        // in-place text draft can open mid-save and get invalidated by Save's origin renumbering (Astra M4 R7).
        struct AgentSaveGuard(Option<Arc<Inner>>);
        impl Drop for AgentSaveGuard {
            fn drop(&mut self) {
                if let Some(inner) = self.0.take() {
                    inner.tools.save_ui().queued.fetch_sub(1, Ordering::SeqCst);
                }
            }
        }
        let is_save = matches!(command, Command::Edit(recto_agent::commands::Edit::Save(_)));
        // Pin every Save command to its resolved `TabId` BEFORE draft checks, execution, and cache invalidation
        // so a concurrent tab switch can never redirect `Save(Active)` onto a different tab (Astra M4 Round 8 #1).
        let mut bound_save: Option<Command> = None;
        let save_tab = if is_save {
            let resolved = self.session.acted_tab(command);
            if let Some(id) = resolved {
                let mut pinned = command.clone();
                if let Some(slot) = draft_guarded_tab_mut(&mut pinned) {
                    *slot = recto_agent::TabRef::Id(id);
                }
                bound_save = Some(pinned);
            } else if actor.is_agent() && draft_guarded_tab_mut(&mut command.clone()).is_some_and(|t| !matches!(t, recto_agent::TabRef::Id(_))) {
                return Err(AgentError::new(
                    Code::NO_SUCH_TAB,
                    "That tab couldn't be resolved unambiguously for Save.",
                    recto_agent::exit::NOT_FOUND,
                ));
            }
            resolved
        } else {
            None
        };
        let command = bound_save.as_ref().unwrap_or(command);
        let _save_guard = if is_save {
            if let Some(inner) = self.saver.inner() {
                inner.tools.save_ui().queued.fetch_add(1, Ordering::SeqCst);
                let guard = AgentSaveGuard(Some(Arc::clone(&inner)));
                if actor.is_agent()
                    && let Some(target_tab) = save_tab
                    && inner.tools.text_editor().draft_identity().is_some_and(|(_, t, _)| t == target_tab)
                {
                    return Err(AgentError::new(
                        Code::BUSY,
                        "A text edit is currently active in that tab, so it wasn't saved.",
                        recto_agent::exit::BUSY,
                    )
                    .then("Wait until the user finishes or cancels their text edit."));
                }
                guard
            } else {
                AgentSaveGuard(None)
            }
        } else {
            AgentSaveGuard(None)
        };
        let result = self.session.run(actor, command, events);
        // Invalidate cached pre-save page pin BEFORE dropping `_save_guard` so a click between Save and Reconcile
        // cannot open a draft with a stale pre-save `(source, page)` origin (Astra M4 R7).
        if is_save
            && let Ok(ref data) = result
            && data["written"].as_bool() == Some(true)
            && let Some(target_tab) = save_tab
            && let Some(inner) = self.saver.inner()
        {
            inner.tools.text_editor().cancel_for_tab(target_tab);
        }
        self.core.push(CoreCall::Reconcile);
        result
    }

    /// The app's own commands: QA, the zoom, the palette and updates. Their level's checked here, as `execute` checks the session's: the server checked it too, but this host is also reached from inside the app.
    fn run_app(&self, actor: Actor, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        if !actor.may(command.access()) {
            return Err(recto_agent::refusal(
                recto_agent::table::display_name(command.tag()),
                actor.level(),
                command.access(),
            ));
        }
        // What the app's own commands name (a build's zip, a QA verb's file) is held to a quiet run's folders as the session's are.
        if let Some(folders) = self.session.confinement() {
            recto_agent::quiet_files::check_paths(&folders, &recto_agent::quiet_files::named_paths(command))?;
        }
        match command {
            Command::Qa(asked) => match &self.qa {
                Some(qa) => qa.run(actor, asked),
                None => Err(recto_agent::qa_needs_app()),
            },
            Command::Move(Move::View(asked @ View { zoom: Some(_), .. })) => self.zoom(actor, asked, events),
            Command::Move(Move::Palette(Palette { query, run, limit })) => self.run_palette(actor, query, run, limit, events),
            Command::Updates(_) => {
                let inner = self.saver.inner().ok_or_else(recto_agent::update_needs_app)?;
                super::updates::command(&inner.updates, &inner.life.update_facts, command)
            }
            // Declared the app's with nothing here to answer it: the session says it needs the app, and the guard on this routing says that's wrong.
            _ => self.run_session(actor, command, events),
        }
    }

    /// Zoom is about what's on the screen, so it's the page views': [`super::zoom::run`], as the person's is. The rest of the command is the session's.
    fn zoom(&self, actor: Actor, asked: &View, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        // A word that isn't a zoom is refused before anything else is done.
        if asked.zoom.as_deref().and_then(menus::zoom_from_word).is_none() {
            return super::zoom::run(self, asked);
        }
        let rest = Command::from(View { zoom: None, ..asked.clone() });
        let mut answer = self.session.run(actor, &rest, events)?;
        let zoomed = super::zoom::run(self, asked)?;
        answer["zoom"] = zoomed["zoom"].clone();
        if !zoomed["zoom_level"].is_null() {
            answer["zoom_level"] = zoomed["zoom_level"].clone();
        }
        self.core.push(CoreCall::Reconcile);
        Ok(answer)
    }

    /// **`recto palette`:** what the query finds, as the window's palette ranks it, and with `--run` the first row run at the agent's level, as its own command where it has one.
    fn run_palette(&self, actor: Actor, query: &Option<String>, run: &bool, limit: &Option<u32>, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        let inner = self
            .saver
            .inner()
            .ok_or_else(|| AgentError::new(Code::BUSY, "The app is going away.", recto_agent::exit::BUSY))?;
        // Nothing of a tab opened with a password, whose name may have been read with it, and files opened lately only at `recto recent`'s level.
        // In one hold of the session: the tabs left out, and Back and Forward as the gate has them for this actor, so whether they're offered says
        // nothing of a withheld place (D-2).
        let (hidden_tabs, hidden_commands) = self.session.with_session(|session| {
            let hidden_tabs = session
                .tabs()
                .iter()
                .filter(|tab| session.tabs().withheld_from_agents(tab.id))
                .map(|tab| tab.id.0)
                .collect();
            (hidden_tabs, recto_agent::place::trail_rows_hidden(session, actor))
        });
        let whom = crate::palette::ForWhom {
            hidden_tabs,
            recent: recto_agent::table::by_tag("recent").is_some_and(|spec| actor.may(spec.access)),
            hidden_commands,
        };
        let rows = palette::found_for(&inner, query.as_deref().unwrap_or(""), &whom);
        // A tab's name is the file's, so it's marked as the document's words.
        let row_json = |row: &crate::palette::PaletteRow| {
            if row.from_file {
                json!({ "id": row.id, "detail": row.detail, "shortcut": row.shortcut, "untrusted": { "title": row.title } })
            } else {
                json!({ "id": row.id, "title": row.title, "detail": row.detail, "shortcut": row.shortcut })
            }
        };
        let mut answer = json!({ "query": query, "items": rows.iter().take(limit.unwrap_or(20).clamp(1, 50) as usize).map(row_json).collect::<Vec<_>>() });
        if *run {
            let first = rows.first().ok_or_else(|| {
                AgentError::new(Code::NOTHING_FOUND, "Nothing matches that, so nothing was run.", recto_agent::exit::NOT_FOUND)
                    .then("`recto palette` lists what there is.")
            })?;
            // A tab's or a recent file's row is the agent's own command; a menu id's is the one table's (`menu_rows`).
            let id = first.id.as_str();
            if let Some(refused) = palette::refusal(id) {
                return Err(refused);
            }
            let host = match palette::as_command(id, &inner.recent_files()) {
                Some(direct) => {
                    self.run_counted(actor, &direct, events)?;
                    inner.tools.palette().close();
                    HostAction::None
                }
                None => self.run_menu_id(actor, &inner, id, Some(&first.title), events)?,
            };
            let ran = if first.from_file {
                json!({ "id": first.id, "untrusted": { "title": first.title }, "host": palette::host_word(host) })
            } else {
                json!({ "id": first.id, "title": first.title, "host": palette::host_word(host) })
            };
            answer["ran"] = ran;
            self.core.push(CoreCall::Reconcile);
        }
        Ok(answer)
    }
}

impl AppHost {
    /// **An agent's palette run of a menu id:** what it comes to as an agent's own command runs as that, at the agent's level, with that command's checks,
    /// and as the agent's step, resolved by the session as it is now where the row goes by it. What's the window's alone is done only where the row lets an
    /// agent have it, at the level it says (Full, or `copy`'s), by its way, which sends nothing as anyone; the person's own is refused at every level.
    ///
    /// `matched` is the title the agent's query matched, as the palette listed it: the run names what it matched, and is refused if the palette's title for
    /// the id is no longer that, as what it would run has changed under it (*Check for Updates…* become *Update to X…* as an offer lands). `None` for a run
    /// of an id whatever the palette lists, as a test makes it.
    pub(crate) fn run_menu_id(
        &self,
        actor: Actor,
        inner: &Arc<Inner>,
        id: &str,
        matched: Option<&str>,
        events: &mut Vec<Event>,
    ) -> Result<HostAction, AgentError> {
        let ran = super::menu_rows::for_agent(inner, id, |when_run, command| {
            self.session.with_session(|session| when_run(session, actor, command))
        })?;
        if matches!(ran, super::menu_rows::ForAgent::Command(_) | super::menu_rows::ForAgent::Window { .. })
            && let Some(matched) = matched
            && palette::title_now(inner, id).as_deref() != Some(matched)
        {
            return Err(AgentError::new(
                Code::CHANGED,
                format!("“{matched}” changed between being found and being run, so nothing was run."),
                recto_agent::exit::FAILED,
            )
            .then("`recto palette` lists what there is now."));
        }
        match ran {
            super::menu_rows::ForAgent::Command(direct) => {
                self.run_counted(actor, &direct, events)?;
                inner.tools.palette().close();
                Ok(HostAction::None)
            }
            // The window's alone, which the row lets an agent have: its way, at the level that needs, sending nothing as anyone. Past a hand-off's last
            // look, what's done here wouldn't come back, so nothing is, as the menu's way has it.
            super::menu_rows::ForAgent::Window { needs, does } => {
                if !actor.may(needs) {
                    return Err(recto_agent::refusal(&format!("palette --run for {id}"), actor.level(), needs)
                        .then("Run that command itself, if it has one, at the level it needs."));
                }
                inner.tools.palette().close();
                if inner.core.frozen.load(Ordering::SeqCst) || !super::updates::takes_input_now(inner.life.window_interactive(), id) {
                    return Ok(HostAction::None);
                }
                Ok(does())
            }
            super::menu_rows::ForAgent::PersonsOwn { why, instead } => Err(AgentError::new(
                Code::PERSONS_OWN,
                format!("`{id}` is the person's own in the window ({why}), so it isn't run for an agent."),
                recto_agent::exit::FAILED,
            )
            .then(match instead {
                Some(command) => format!("{command} is an agent's own way to it, at the level it needs."),
                None => "There's no agent's command for it: `recto help` lists what there is.".to_string(),
            })),
            super::menu_rows::ForAgent::NothingNow => Err(AgentError::new(
                Code::NOTHING_TO_DO,
                format!("`{id}` has nothing to do just now, so nothing was run."),
                recto_agent::exit::FAILED,
            )
            .then("`recto palette` lists what there is now.")),
            super::menu_rows::ForAgent::Unknown => Err(AgentError::new(
                Code::NOTHING_FOUND,
                format!("`{id}` isn't anything the window has, so nothing was run."),
                recto_agent::exit::NOT_FOUND,
            )
            .then("`recto palette` lists what there is.")),
        }
    }
}

fn draft_guarded_tab_mut(command: &mut Command) -> Option<&mut recto_agent::TabRef> {
    use recto_agent::commands::Edit;
    match command {
        Command::Move(Move::Close(c)) => Some(&mut c.tab),
        Command::Edit(Edit::Discard(c)) => Some(&mut c.tab),
        Command::Edit(Edit::Save(c)) => Some(&mut c.tab),
        Command::Edit(Edit::Undo(c)) => Some(&mut c.tab),
        Command::Edit(Edit::Redo(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageMove(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageDelete(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageBlank(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageDuplicate(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PagePaste(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageBox(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageInsertImage(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageExtract(c)) => Some(&mut c.tab),
        Command::Edit(Edit::PageTransfer(c)) => Some(&mut c.to),
        Command::Edit(Edit::TextEditAdd(c)) => Some(&mut c.tab),
        _ => None,
    }
}

/// Files being read at once off the session thread. Each is a thread that a dead volume can hold for as long as it likes, so there's a limit, and past it a tab or file doesn't open and says so.
pub const MAX_FILE_READS: usize = 4;

pub struct EngineHooks {
    pub core: Arc<CoreQueue>,
    pub listener: Arc<dyn crate::Listener>,
}

impl EngineEvents for EngineHooks {
    fn ops_ready(&self) {
        if recto_platform::slow::is_on() {
            let listener = Arc::clone(&self.listener);
            recto_platform::slow::later(recto_platform::slow::Seam::Draw, move || listener.ops_ready());
        } else {
            self.listener.ops_ready();
        }
    }

    fn note_changed(&self) {
        self.core.push(CoreCall::Reconcile);
    }

    fn page_moved(&self) {
        self.core.push(CoreCall::Reconcile);
    }

    /// Pane 0's page view's draws, numbered 0; the other panes' come by [`Self::page_drawn_by`] with theirs (`panes::PaneEvents`).
    fn page_drawn(&self, tab: u32, page: u32, failure: Option<&'static str>, asked: u64) {
        self.page_drawn_by(0, tab, page, failure, asked);
    }

    fn page_drawn_by(&self, view: u8, tab: u32, page: u32, failure: Option<&'static str>, asked: u64) {
        self.core.push(CoreCall::Page(page, failure, TabId(tab), asked, view));
    }

    fn file_length(&self, tab: u32, pages: u32, version: u64) {
        self.core.push(CoreCall::FileLength(TabId(tab), pages, version));
    }

    fn file_replaced(&self, tab: u32) {
        self.core.push(CoreCall::LookAgain(TabId(tab)));
    }

    fn copy_ready(&self) {
        self.listener.copy_ready();
    }

    fn thumbnails_ready(&self) {
        self.listener.model_changed();
    }

    fn image_wanted(&self) {
        self.core.push(CoreCall::ImageLooks);
    }
}

#[cfg(test)]
mod tests {
    /// **Failure (found with the branch's review, F3): a command that panics is counted running for good,** as its count was let go only after it
    /// returned, so every settle, `qa wait-settled` and a quit's wait for what's running waited out its limit after it. A command made to panic as it's
    /// run, on a thread of its own: its count goes as it ends.
    #[test]
    fn a_command_that_panics_isnt_counted_running() {
        let app = crate::testkit::headless::HeadlessApp::start();
        let inner = std::sync::Arc::clone(app.core());
        app.panic_next("text");
        let ran = std::thread::spawn(move || {
            let command = recto_agent::parse(r#"{"cmd":"text","page":1}"#).expect("a command");
            let _ = inner.host.run_as(
                recto_agent::Actor::Agent(recto_agent::Level::Full),
                &command,
                &mut Vec::new(),
                crate::queue::Origin::Input,
            );
        });
        assert!(ran.join().is_err(), "it panicked");
        assert_eq!(app.core().host.running.load(std::sync::atomic::Ordering::SeqCst), 0, "counted running");
        assert_eq!(app.core().host.changing.load(std::sync::atomic::Ordering::SeqCst), 0, "counted changing");
    }
}
