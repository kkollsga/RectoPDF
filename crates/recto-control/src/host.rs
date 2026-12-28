//! What the server asks of whoever holds the session. `recto serve` uses [`SessionHost`], and the Mac app wraps one, sharing its session.

use crate::caches_lease::CachesLease;
use crate::finding::Finder;
use crate::generating::Generator;
use crate::indexing::{Indexer, Notifier};
use crate::record_store::{Flavor, RecordStore, StoreError};
use crate::state::StatePaths;
use recto_agent::Code;
use recto_agent::commands::record::Records;
use recto_agent::index::Indexing;
use recto_agent::saving::SaveSupport;
use recto_agent::{
    Actor, AgentError, Command, Condition, ConditionState, DrawableLoader, Event, SessionAccess, acted_tab, check_condition, exit, with_tab_candidates,
};

#[cfg(test)]
mod caches_tests;
#[cfg(test)]
mod clipboard_tests;
#[cfg(test)]
mod keys_tests;
mod own_record;
#[cfg(test)]
mod route_tests;
use recto_session::held::Held;
use recto_session::{DocLoader, Session, TabId};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// The session, as the server sees it. Called from job threads, never the thread watching the socket.
pub trait Host: Send + Sync + 'static {
    /// Runs a command for whoever asked: an agent at its level over the socket, or the person at the window.
    fn run(&self, actor: Actor, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError>;
    /// Looks at a condition once.
    fn check(&self, condition: Condition, tab: &recto_agent::TabRef, page: Option<u32>) -> ConditionState;
    /// How many tabs are open. Must never block: `status` answers from the socket's own thread.
    fn tab_count(&self) -> u32;
    /// The tabs with unsaved edits, which `stop` won't throw away.
    fn unsaved_tabs(&self) -> Vec<(TabId, String)>;
    /// Why this host won't be stopped over the socket, whatever's in its tabs.
    fn stop_refusal(&self) -> Option<AgentError> {
        None
    }
    /// The tab a command is about to act on, for the log.
    fn acted_tab(&self, _command: &Command) -> Option<TabId> {
        None
    }
    /// How to tell the session something happened outside any command. Given once, before anything runs.
    fn attach(&self, _notify: Notifier) {}
    /// **What of `events` agents may be told,** in place: everything that leaves for watchers is asked here first (`server::outlet`), on the thread that
    /// made it. No default: a host says what it holds back, by [`recto_agent::withheld::for_agents`] on its session.
    fn for_watchers(&self, events: &mut Vec<Event>);
    /// The session is ending. Anything running in the background for it stops.
    fn shut_down(&self) {}
    /// Agent access is Off now. Whatever agents started that's still working on documents stops. Must never block: this is the socket's own thread.
    fn access_is_off(&self) {}
}

/// A session in this process.
pub struct SessionHost<L = DrawableLoader> {
    /// The session, its lock and the confinement cell this host reads with no lock: every way to the session out of the lock puts the cell back after
    /// ([`recto_session::held`]).
    session: Held<L>,
    tabs: AtomicU32,
    indexer: Option<Indexer>,
    generator: Option<Generator>,
    /// The shared lock on the caches, taken by whichever of `with_indexing` and `with_generating` runs first and shared by both: one descriptor for this process, however the host is built ([`crate::caches_lease`]). A host built with neither takes none.
    caches: Option<Arc<CachesLease>>,
    /// Find, in the background: the app's sidebar and `recto find`.
    finder: Finder,
    /// A session with no window keeps a record of its own, written only when it's told to.
    record: Option<RecordStore>,
    /// What a save needs beyond the session: where backups go, and the app's journals. Set once.
    saving: std::sync::OnceLock<Arc<dyn SaveSupport + Send>>,
    /// The person's passwords, for their own Find and Print: set by the app, and none for a session with no window. Only [`Self::persons_access`] puts
    /// them in an access, and only the person's own route reaches that.
    persons_keys: std::sync::OnceLock<recto_agent::keys::PersonsKeys>,
    /// The app's state record, which it keeps as it goes, for the record's commands. Set once, by the app.
    records: std::sync::OnceLock<Arc<dyn Records + Send + Sync>>,
    /// Where what a command asks of the window goes, set once by the app: none for a session with no window.
    effects: std::sync::OnceLock<Effects>,
    /// What takes in where the window's page views are, before a jump: set once by the app, none for a session with no window.
    places: std::sync::OnceLock<Places>,
    /// The window's watch over the person's print, set once by the app: none for a session with no window.
    print_watch: std::sync::OnceLock<Arc<dyn recto_agent::print::PrintWatch>>,
    /// The window's clipboard, for the person's own snapshot, set once by the app: none for a session with no window.
    clipboard: std::sync::OnceLock<Arc<dyn recto_agent::clipboard::ClipboardSink>>,
    /// Session-scoped bounded page clipboard for `page copy` / `page paste` / `page duplicate` (Person vs Agent isolated).
    page_clipboard: recto_agent::page_clipboard::PageClipboard,
}

/// What carries a command's [`recto_agent::Effect`] to the window.
pub type Effects = Arc<dyn Fn(recto_agent::Effect) + Send + Sync>;

/// What takes in where the window's page views have each tab: [`recto_agent::SessionAccess::take_places`].
pub type Places = Arc<dyn Fn() + Send + Sync>;

/// A session with no window keeps backups and no journals as it goes, so its saves need only the folder.
pub struct BackupsOnly {
    pub folder: PathBuf,
    /// The state folder, where an unfinished removal's record would be: no backup is made while it is there.
    pub root: PathBuf,
}

impl SaveSupport for BackupsOnly {
    fn backups(&self) -> Option<PathBuf> {
        crate::removal_store::gate::backups_may_change(&self.root).then(|| self.folder.clone())
    }
}

/// Where the one backup of each original goes: `.noindex`, so Spotlight leaves the copies alone, and out of Time Machine.
pub fn backups_folder(paths: &StatePaths) -> PathBuf {
    paths.root.join("backups.noindex")
}

/// The session and its indexer, the way a command reaches them.
struct Hosted<'a, L> {
    session: &'a Held<L>,
    indexer: Option<&'a Indexer>,
    saving: Option<&'a (dyn SaveSupport + Send)>,
    generator: Option<&'a Generator>,
    finder: &'a Finder,
    /// The app's record, or this session's own, or none.
    records: Option<&'a (dyn Records + Send + Sync)>,
    effects: Option<&'a Effects>,
    places: Option<&'a Places>,
    /// The window's watch over the person's print: only in an access made by [`SessionHost::persons_access`], as the keys are.
    print_watch: Option<&'a dyn recto_agent::print::PrintWatch>,
    /// The window's clipboard: only in an access made by [`SessionHost::persons_access`], as the keys are.
    clipboard: Option<&'a dyn recto_agent::clipboard::ClipboardSink>,
    /// How what a command needs is read, on a host that mustn't wait on a disk: the window's session thread. None everywhere else.
    reads_later: Option<&'a dyn recto_agent::later::ReadLater>,
    /// Whether the answer is read: not on the window's session thread, which draws what the session publishes.
    answer_read: bool,
    /// The person's passwords, for their own Find and Print: only in an access made by [`SessionHost::persons_access`].
    persons_keys: Option<&'a recto_agent::keys::PersonsKeys>,
    own_record: Option<own_record::OwnRecord<'a, L>>,
    page_clipboard: &'a recto_agent::page_clipboard::PageClipboard,
}

#[cfg(test)]
thread_local! {
    /// How many times a command on this thread took the session's lock, for the test that a free session's command takes no more than it did.
    static SESSION_LOCKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

impl<L: DocLoader + Clone> SessionAccess for Hosted<'_, L> {
    type Loader = L;
    fn with<R>(&self, step: impl FnOnce(&mut Session<L>) -> R) -> R {
        #[cfg(test)]
        SESSION_LOCKS.with(|locks| locks.set(locks.get() + 1));
        step(&mut self.session.lock())
    }
    fn indexing(&self) -> Option<&dyn Indexing> {
        self.indexer.map(|indexer| indexer as &dyn Indexing)
    }
    fn saving(&self) -> Option<&dyn SaveSupport> {
        self.saving.map(|saving| saving as &dyn SaveSupport)
    }
    fn generating(&self) -> Option<&dyn recto_agent::generated::Generating> {
        self.generator.map(|generator| generator as &dyn recto_agent::generated::Generating)
    }
    fn blocking(&self) -> Option<&dyn recto_agent::blocks::Blocking> {
        self.generator.map(|generator| generator as &dyn recto_agent::blocks::Blocking)
    }
    fn finding(&self) -> Option<&dyn recto_agent::find::Finding> {
        Some(self.finder as &dyn recto_agent::find::Finding)
    }
    fn records(&self) -> Result<&dyn Records, AgentError> {
        match (self.records, &self.own_record) {
            (Some(records), _) => Ok(records as &dyn Records),
            (None, Some(own)) => Ok(own as &dyn Records),
            (None, None) => Err(recto_agent::commands::record::no_record()),
        }
    }
    fn take_places(&self) {
        if let Some(places) = self.places {
            places();
        }
    }
    fn effect(&self, effect: recto_agent::Effect) {
        if let Some(effects) = self.effects {
            effects(effect);
        }
    }
    fn reads_later(&self) -> Option<&dyn recto_agent::later::ReadLater> {
        self.reads_later
    }
    fn answer_read(&self) -> bool {
        self.answer_read
    }
    /// The second lock: held only by the person's own access, and given even there only to an actor who may see a protected document.
    fn persons_keys(&self, actor: Actor) -> Option<recto_agent::keys::PersonsKeys> {
        self.persons_keys.filter(|_| actor.sees_protected()).cloned()
    }
    fn confinement(&self) -> Option<Arc<recto_platform::run_folders::RunFolders>> {
        self.session.confinement().folders().cloned()
    }
    fn print_watch(&self, actor: Actor) -> Option<&dyn recto_agent::print::PrintWatch> {
        self.print_watch.filter(|_| actor.at_the_window())
    }
    fn clipboard(&self, actor: Actor) -> Option<&dyn recto_agent::clipboard::ClipboardSink> {
        self.clipboard.filter(|_| actor.at_the_window())
    }
    fn page_clipboard(&self) -> Option<&recto_agent::page_clipboard::PageClipboard> {
        Some(self.page_clipboard)
    }
}

impl Default for SessionHost<DrawableLoader> {
    fn default() -> Self {
        Self::new(DrawableLoader)
    }
}

impl SessionHost<DrawableLoader> {
    /// **`recto serve`'s host:** confined if its state folder is a test one, indexing, generating, keeping its own record and backups, all under it.
    #[must_use]
    pub fn serving(paths: &StatePaths) -> Self {
        Self::on_state(paths, DrawableLoader)
            .with_indexing(paths, crate::find_keys::Host::Cli)
            .with_generating(paths)
            .with_own_record(paths)
            .with_backups(paths)
    }
}

impl<L: DocLoader + Clone> SessionHost<L> {
    pub fn new(loader: L) -> Self {
        Self {
            session: Held::new(Session::new(loader)),
            tabs: AtomicU32::new(0),
            indexer: None,
            generator: None,
            caches: None,
            finder: Finder::new(None),
            record: None,
            saving: std::sync::OnceLock::new(),
            persons_keys: std::sync::OnceLock::new(),
            records: std::sync::OnceLock::new(),
            effects: std::sync::OnceLock::new(),
            places: std::sync::OnceLock::new(),
            print_watch: std::sync::OnceLock::new(),
            clipboard: std::sync::OnceLock::new(),
            page_clipboard: recto_agent::page_clipboard::PageClipboard::new(),
        }
    }

    /// **A host on a state folder, confined to its own folders if the folder is a test one** ([`crate::quiet`]): the one way shipping code makes a host
    /// from a state folder, so there's no host to forget to confine (review of the branch, F7). A guard test fails any other.
    #[must_use]
    pub fn on_state(paths: &StatePaths, loader: L) -> Self {
        recto_render_service::doclang::set_cache_dir(paths.doclang());
        let mut host = Self::new(loader);
        host.page_clipboard = recto_agent::page_clipboard::PageClipboard::in_durable_dir(paths.root.join("managed-pages.noindex"));
        crate::quiet::confine(&mut host.session.lock(), paths);
        host
    }

    /// With documents indexed on demand, under the state folder's corpus folder.
    #[must_use]
    pub fn with_indexing(mut self, paths: &StatePaths, host: crate::find_keys::Host) -> Self {
        recto_render_service::doclang::set_cache_dir(paths.doclang());
        let caches = Arc::clone(self.caches.get_or_insert_with(|| Arc::new(CachesLease::take(paths))));
        let indexer = Indexer::new(&paths.corpus, crate::find_keys::plan(paths, host), caches);
        self.finder = Finder::new(Some(indexer.clone()));
        self.indexer = Some(indexer);
        self
    }

    /// What `qa state` says of the Find key: its plan, and where it came from once an index has used it. Never takes it.
    pub fn find_key_report(&self) -> Value {
        self.indexer.as_ref().map_or(Value::Null, Indexer::find_key_report)
    }

    /// The caches lease of this host, if it has an indexer or a generator: for a removal's quiescence, which takes it exclusively ([`CachesQuiet::quiesce`](crate::removal_store::CachesQuiet::quiesce)).
    pub fn caches_lease(&self) -> Option<&Arc<CachesLease>> {
        self.caches.as_ref()
    }

    /// What `qa state` says of the caches lease ([`CachesLease::report`]), or `null` for a host without one.
    pub fn caches_report(&self) -> Value {
        self.caches.as_ref().map_or(Value::Null, |lease| Value::from(lease.report()))
    }

    /// Find, for the app's own sidebar.
    pub fn finder(&self) -> &Finder {
        &self.finder
    }

    /// A query, by the same step as `recto find`'s, which runs in the background, with the person's passwords: for a test that drives the Finder itself. The
    /// window's Find is the person's `find`.
    pub fn find_begin(&self, query: &str) -> Result<u64, AgentError> {
        recto_agent::find::begin_keyed(&self.persons_access(), query, self.persons_find_keys())
    }

    /// The person's passwords, for their own Find and Print in a document they opened with one, set once by the app ([`recto_agent::keys`]). Only the
    /// person's own route ([`Self::run_for_person`]) carries them to a command; what the server calls never does.
    pub fn set_persons_keys(&self, keys: recto_agent::keys::PersonsKeys) {
        let _ = self.persons_keys.set(keys);
    }

    /// Those passwords as Find looks them up, for a plan the app makes itself for the person's Find.
    pub fn persons_find_keys(&self) -> Option<recto_agent::find::KeyLookup> {
        self.persons_keys.get().map(recto_agent::keys::PersonsKeys::for_find)
    }

    /// The person's step kept for its hit, taken when the Finder's news says it's known: the same step as `recto find --next`'s.
    pub fn find_step(&self, forward: bool, going: recto_agent::find::Going) -> Option<(u32, recto_agent::find::Hit)> {
        recto_agent::find::step(&self.access(), &self.finder, forward, going)
    }

    /// With the one backup of each original kept on its first save, in the state folder. Old backups go now, as a session starts, never on a timer.
    #[must_use]
    pub fn with_backups(self, paths: &StatePaths) -> Self {
        let folder = backups_folder(paths);
        if crate::removal_store::gate::backups_may_change(&paths.root) {
            recto_core::save::prune_backups(&folder, std::time::SystemTime::now());
        }
        self.set_saving(Arc::new(BackupsOnly {
            folder,
            root: paths.root.clone(),
        }));
        self
    }

    /// What saves need of whoever holds this session. The first one set stays.
    pub fn set_saving(&self, support: Arc<dyn SaveSupport + Send>) {
        let _ = self.saving.set(support);
    }

    /// The state record whoever holds this session keeps, for the record's commands. The first one set stays, and it's used in place of one of this session's own.
    pub fn set_records(&self, records: Arc<dyn Records + Send + Sync>) {
        let _ = self.records.set(records);
    }

    /// Where what a command asks of the window goes. The first one set stays.
    pub fn set_effects(&self, effects: Effects) {
        let _ = self.effects.set(effects);
    }

    /// The window's watch over the person's print, once, by the app. The first one set stays.
    pub fn set_print_watch(&self, watch: Arc<dyn recto_agent::print::PrintWatch>) {
        let _ = self.print_watch.set(watch);
    }

    /// The window's clipboard, for the person's own snapshot, once, by the app. The first one set stays.
    pub fn set_clipboard(&self, clipboard: Arc<dyn recto_agent::clipboard::ClipboardSink>) {
        let _ = self.clipboard.set(clipboard);
    }

    /// Where the window's page views are is taken in from here before a jump, once, by the app.
    pub fn set_places(&self, places: Places) {
        let _ = self.places.set(places);
    }

    /// With generated contents made on demand, kept in the state folder's contents folder.
    #[must_use]
    pub fn with_generating(mut self, paths: &StatePaths) -> Self {
        recto_render_service::doclang::set_cache_dir(paths.doclang());
        let caches = Arc::clone(self.caches.get_or_insert_with(|| Arc::new(CachesLease::take(paths))));
        let generator = Generator::new(&paths.generated, caches);
        if let Some(indexer) = &self.indexer {
            generator.set_keys(indexer.clone());
        }
        self.generator = Some(generator);
        self
    }

    /// The indexer, for a removal's quiescence ([`Indexer::hold_for_removal`]).
    pub fn indexer(&self) -> Option<&Indexer> {
        self.indexer.as_ref()
    }

    /// What makes generated contents, for the app's own sidebar.
    pub fn generator(&self) -> Option<&Generator> {
        self.generator.as_ref()
    }

    /// Returns all managed-package filenames currently live in this host: promoted clipboard slots, in-flight
    /// writes/promotions, AND resident tabs' (possibly unjournaled) managed sources, so `session restore`
    /// never prunes a package this process still references.
    pub fn live_managed_packages(&self) -> Vec<String> {
        let mut live = self.page_clipboard.live_file_names();
        let session = self.session.lock();
        for tab in session.tabs().iter() {
            if let Some(edits) = session.lists().get(tab.id) {
                for (_, added) in recto_session::edit::multi::managed_sources(edits) {
                    if let Some(name) = added.path.file_name().and_then(|n| n.to_str()) {
                        live.push(name.to_string());
                    }
                }
            }
        }
        live
    }

    /// Reads the person's standalone copied-page package bytes (capped at 32 MiB) for system pasteboard export.
    pub fn person_page_clipboard_bytes(&self, token: &str) -> Option<Vec<u8>> {
        let pkg = self.page_clipboard.get(recto_agent::Actor::Person, token)?;
        recto_platform::local::read_private_file(&pkg.path, recto_agent::page_clipboard::MAX_CLIPBOARD_PACKAGE_BYTES)
            .ok()
            .flatten()
    }

    /// With `session save` and `session restore`, to a record of its own.
    #[must_use]
    pub fn with_own_record(mut self, paths: &StatePaths) -> Self {
        self.page_clipboard = recto_agent::page_clipboard::PageClipboard::in_durable_dir(paths.root.join("managed-pages-windowless.noindex"));
        self.record = Some(RecordStore::open(paths, Flavor::Windowless));
        self
    }

    fn access(&self) -> Hosted<'_, L> {
        Hosted {
            session: &self.session,
            indexer: self.indexer.as_ref(),
            generator: self.generator.as_ref(),
            finder: &self.finder,
            saving: self.saving.get().map(|saving| &**saving),
            records: self.records.get().map(|records| &**records),
            effects: self.effects.get(),
            places: self.places.get(),
            print_watch: None,
            clipboard: None,
            reads_later: None,
            answer_read: true,
            persons_keys: None,
            own_record: self.record.as_ref().map(|store| own_record::OwnRecord {
                session: &self.session,
                store,
                page_clipboard: &self.page_clipboard,
            }),
            page_clipboard: &self.page_clipboard,
        }
    }

    /// **The person's own access: the only one holding their passwords** ([`recto_agent::keys`]). Every way to a command the server has
    /// ([`Host::run`], [`Host::check`]) is by [`Self::access`], which holds none whatever actor it's given; this is reached only by the person's routes,
    /// [`Self::run_for_person`] and [`Self::run_for_person_reading_later`], which take no actor.
    /// The window's watch over the person's print goes only here too: a print the server runs, whatever actor it names, never starts the window's
    /// "Preparing pages for printing" nor hands it a file.
    fn persons_access(&self) -> Hosted<'_, L> {
        Hosted {
            persons_keys: self.persons_keys.get(),
            print_watch: self.print_watch.get().map(|watch| &**watch),
            clipboard: self.clipboard.get().map(|clipboard| &**clipboard),
            ..self.access()
        }
    }

    /// **A command of the person's, at the window,** with their passwords for their own Find and Print: the person's door, which the server can't reach
    /// (it holds a [`Host`], and this isn't one of its methods). Otherwise as [`Host::run`] with [`Actor::Person`].
    pub fn run_for_person(&self, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        self.run_on(&self.persons_access(), Actor::Person, command, events)
    }

    /// **A command of the person's on a thread that mustn't wait on a disk,** the window's session thread: what it needs from a file is read by `reads`,
    /// off this thread, and it runs again once that's in ([`recto_agent::later`]). What it asks of the window is carried out by `effects`, there and then.
    /// Its answer isn't read, as the window draws what the session publishes, so a command that would build a costly one doesn't
    /// (`SessionAccess::answer_read`). Otherwise as [`Self::run_for_person`].
    pub fn run_for_person_reading_later(
        &self,
        command: &Command,
        events: &mut Vec<Event>,
        reads: &dyn recto_agent::later::ReadLater,
        effects: &Effects,
    ) -> Result<Value, AgentError> {
        self.run_on(
            &Hosted {
                reads_later: Some(reads),
                answer_read: false,
                effects: Some(effects),
                ..self.persons_access()
            },
            Actor::Person,
            command,
            events,
        )
    }

    /// A command on the session, by whichever way it's reached, and what a close takes with it.
    fn run_on(&self, access: &Hosted<'_, L>, actor: Actor, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        // A tab that closes takes its generated contents' job with it, if one's running or waiting.
        let closing = matches!(command, Command::Move(recto_agent::commands::Move::Close(_)))
            .then(|| {
                let session = self.session.lock();
                acted_tab(&session, command).and_then(|id| session.tabs().path_of(id))
            })
            .flatten();
        let result = recto_agent::execute(access, actor, command, events);
        if let (Some(path), Ok(_), Some(generator)) = (&closing, &result, &self.generator) {
            generator.cancel_path(path);
        }
        let tabs = self.session.lock().tabs().len();
        self.tabs.store(u32::try_from(tabs).unwrap_or(u32::MAX), Ordering::Relaxed);
        result
    }

    /// **The folders this session is confined to, if it is,** asked with no lock: set when the session was made and never changed.
    pub fn confinement(&self) -> Option<Arc<recto_platform::run_folders::RunFolders>> {
        self.session.confinement().folders().cloned()
    }

    /// The session itself, unless something's got it now. For a thread that mustn't wait for a read under the session's lock, as the UI thread mustn't.
    pub fn try_with_session<R>(&self, step: impl FnOnce(&mut Session<L>) -> R) -> Option<R> {
        let mut session = self.session.try_lock()?;
        Some(step(&mut session))
    }

    /// The session itself, for whoever holds it: the app's own edits go through here, as the owner's. Nothing over the socket reaches this.
    pub fn with_session<R>(&self, step: impl FnOnce(&mut Session<L>) -> R) -> R {
        let (result, tabs) = {
            let mut session = self.session.lock();
            let result = step(&mut session);
            (result, session.tabs().len())
        };
        self.tabs.store(u32::try_from(tabs).unwrap_or(u32::MAX), Ordering::Relaxed);
        result
    }
}

/// What's known about a record, for `session show`. Numbers, and Rust's own words.
pub fn kept_json(store: &RecordStore, notice: Option<&str>) -> Value {
    let (record_bytes, journal_bytes) = store.sizes();
    let (writes, appends) = store.writes();
    json!({ "kept": record_bytes > 0, "holds_the_record": store.holds_the_record(), "beside_newer": store.beside_newer(), "record_bytes": record_bytes, "journal_bytes": journal_bytes, "writes": writes, "appends": appends, "wrote_bytes": store.wrote_bytes(), "notice": notice })
}

/// A store's failure, for whoever asked.
pub fn store_error(error: StoreError) -> AgentError {
    AgentError::new(Code::lower(error.code), error.message, exit::FAILED)
}

impl<L: DocLoader + Clone + Send + 'static> Host for SessionHost<L> {
    fn run(&self, actor: Actor, command: &Command, events: &mut Vec<Event>) -> Result<Value, AgentError> {
        self.run_on(&self.access(), actor, command, events)
    }

    fn check(&self, condition: Condition, tab: &recto_agent::TabRef, page: Option<u32>) -> ConditionState {
        check_condition(&self.access(), condition, tab, page)
    }

    fn tab_count(&self) -> u32 {
        self.tabs.load(Ordering::Relaxed)
    }

    fn acted_tab(&self, command: &Command) -> Option<TabId> {
        acted_tab(&self.session.lock(), command)
    }

    fn for_watchers(&self, events: &mut Vec<Event>) {
        if !recto_agent::withheld::needs_the_session(events) {
            return;
        }
        // Find's own document, asked of the Finder before the session's lock is taken, never under it.
        let mut finding = None;
        recto_agent::find::Finding::with_results(&self.finder, &mut |results| finding = results.tab.map(TabId));
        recto_agent::withheld::for_agents(&self.session.lock(), finding, events);
    }

    fn attach(&self, notify: Notifier) {
        self.finder.attach(Arc::clone(&notify));
        if let Some(generator) = &self.generator {
            generator.attach(Arc::clone(&notify));
        }
        if let Some(indexer) = &self.indexer {
            indexer.attach(notify);
        }
    }

    fn shut_down(&self) {
        self.finder.shut_down();
        if let Some(indexer) = &self.indexer {
            indexer.shut_down();
        }
        if let Some(generator) = &self.generator {
            generator.shut_down();
        }
    }

    fn access_is_off(&self) {
        if let Some(indexer) = &self.indexer {
            indexer.cancel(None);
        }
        // What agents asked for stops. What the reader asked for in the sidebar does too, and they can ask again: the helper can't tell whose ask it was.
        if let Some(generator) = &self.generator {
            recto_agent::generated::Generating::cancel(generator, None);
            recto_agent::blocks::Blocking::cancel_files(generator, None);
        }
    }

    fn unsaved_tabs(&self) -> Vec<(TabId, String)> {
        let session = self.session.lock();
        // Undone steps count: they can still be got back, and stopping would lose them. Asked wherever the list is: one asleep says so in its summary.
        session
            .tabs()
            .iter()
            .filter(|tab| session.lists().is_edited(tab.id) || session.lists().undo_and_redo(tab.id).1)
            .map(|tab| (tab.id, tab.name.to_string()))
            .collect()
    }
}

/// The refusal for stopping with unsaved edits.
pub(crate) fn unsaved_refusal(tabs: &[(TabId, String)]) -> AgentError {
    let mut error = AgentError::new(
        Code::UNSAVED_CHANGES,
        "The session wasn't stopped: these tabs have unsaved edits, which would be lost.",
        exit::FAILED,
    );
    with_tab_candidates(&mut error, tabs.iter().map(|(id, name)| (*id, name.as_str())));
    error
}
