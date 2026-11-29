//! The quiesce carrier on real folders, locks and queues in a temp state root, in process: each test names the failure it catches, and none waits out a default deadline.

use super::*;
use crate::blocking;
use crate::caches_lease::state;
use crate::record_store::Flavor;
use crate::removal_store::barrier::fixture::{Rig, rig};
use crate::removal_store::gate;
use crate::removal_store::leftovers::leases::Outside;
use crate::state::StatePaths;
use recto_agent::blocks::BlocksAsk;
use recto_core::removal::{Ack, Binding, CONFIRM_LIMITS, Confirmations, Effect, Outcome, PlanId, Progress, TargetKey, Version};
use recto_core::save::Target;
use recto_index::corpus::CorpusKey;
use recto_session::record::{AppRecord, FindRecord, SessionRecord, ViewRecord, WithheldPlaces};
use serde_json::{Value, json};
use std::any::Any;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};

pub(crate) const READY: Outside = Outside {
    keeps_record: true,
    beside_newer: false,
    sleep_pass_done: true,
};

pub(crate) fn key(number: u8) -> CorpusKey {
    CorpusKey::from_hex(&format!("{number:02x}").repeat(32)).unwrap()
}

/// Waits, up to 10 s, for `what`, and fails with `saw`.
pub(crate) fn wait_for(what: impl Fn() -> bool, saw: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !what() {
        assert!(Instant::now() < deadline, "{saw}");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

/// Opens once, for whichever thread is parked on it.
#[derive(Default)]
pub(crate) struct Gate {
    open: Mutex<bool>,
    moved: Condvar,
    pub(crate) entered: AtomicBool,
}

impl Gate {
    pub(crate) fn wait(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.moved.wait(open).unwrap();
        }
    }

    pub(crate) fn let_through(&self) {
        *self.open.lock().unwrap() = true;
        self.moved.notify_all();
    }
}

/// A build that ignores its stop and parks until the gate opens.
pub(crate) struct ParkedIndex(pub(crate) Arc<Gate>);

impl crate::indexing::Runner for ParkedIndex {
    fn run(
        &self,
        _job: &crate::indexing::IndexJob,
        _root: &Path,
        _find_key: &recto_platform::find_key::FindKey,
        _started: &mut dyn FnMut(Box<dyn Any + Send>),
    ) -> Value {
        self.0.wait();
        json!({ "state": "ready" })
    }
}

/// A walled helper that ignores its stop: the blocks job parks until the gate opens.
struct ParkedBlocks(Arc<Gate>);

impl blocking::Runner for ParkedBlocks {
    fn run(&self, _job: &BlocksAsk, _stop: &AtomicBool, begun: &dyn Fn()) -> (blocking::Outcome, Value) {
        begun();
        self.0.wait();
        (blocking::Outcome::AlreadyMade(Default::default()), json!({}))
    }
}

struct NoContents;

impl crate::generating::Runner for NoContents {
    fn run(&self, _job: &crate::generating::GenJob, _stop: &AtomicBool) -> (crate::generating::Outcome, Value) {
        unreachable!("a test that asks for no contents")
    }
}

/// The app's two bumps, counted.
#[derive(Default)]
pub(crate) struct Bumps {
    pub(crate) renders: AtomicU32,
    pub(crate) offers: AtomicU32,
    pub(crate) published: std::sync::Mutex<Vec<Option<recto_platform::FileStamp>>>,
}

impl InApp for Bumps {
    fn renders(&self) -> u32 {
        self.renders.fetch_add(1, Ordering::SeqCst);
        0
    }

    fn offers(&self) -> bool {
        self.offers.fetch_add(1, Ordering::SeqCst);
        false
    }

    fn published(&self, old: Option<recto_platform::FileStamp>) -> u32 {
        self.published.lock().unwrap().push(old);
        3
    }
}

pub(crate) fn record(next_id: u32) -> SessionRecord {
    SessionRecord {
        app: AppRecord::default(),
        view: ViewRecord::default(),
        find: FindRecord::default(),
        edit_mode: false,
        active: None,
        next_id,
        tabs: Vec::new(),
        comparison: None,
        recent: Vec::new(),
        withheld_places: WithheldPlaces::default(),
    }
}

/// A state folder with its record store, and the two queues on one lease, as a host builds them.
pub(crate) struct World {
    _dir: recto_testpdf::TempDir,
    pub(crate) paths: StatePaths,
    pub(crate) store: Arc<RecordStore>,
    pub(crate) lease: Arc<CachesLease>,
    pub(crate) indexer: Indexer,
    pub(crate) generator: Generator,
    pub(crate) bumps: Bumps,
}

impl World {
    pub(crate) fn new() -> Self {
        let (dir, paths) = state();
        let store = Arc::new(RecordStore::open(&paths, Flavor::App));
        let lease = Arc::new(CachesLease::take(&paths));
        let indexer = Indexer::new(&paths.corpus, crate::find_keys::plan(&paths, crate::find_keys::Host::Cli), Arc::clone(&lease));
        let generator = Generator::new(&paths.generated, Arc::clone(&lease));
        Self {
            _dir: dir,
            paths,
            store,
            lease,
            indexer,
            generator,
            bumps: Bumps::default(),
        }
    }

    /// A new process over the same state folder: the store, the lease, the indexer and the generator are dropped (in that order) and opened again over the same
    /// paths, as a launch opens them. The store is then loaded, which reads `Withheld(Pending)` with a record there, as a launch does. The temp folder stays.
    #[cfg(target_os = "macos")]
    pub(crate) fn restarted(self) -> World {
        let Self {
            _dir,
            paths,
            store,
            lease,
            indexer,
            generator,
            bumps: _,
        } = self;
        drop(store);
        drop(lease);
        drop(indexer);
        drop(generator);
        let store = Arc::new(RecordStore::open(&paths, Flavor::App));
        let _ = store.load();
        let lease = Arc::new(CachesLease::take(&paths));
        let indexer = Indexer::new(&paths.corpus, crate::find_keys::plan(&paths, crate::find_keys::Host::Cli), Arc::clone(&lease));
        let generator = Generator::new(&paths.generated, Arc::clone(&lease));
        Self {
            _dir,
            paths,
            store,
            lease,
            indexer,
            generator,
            bumps: Bumps::default(),
        }
    }

    pub(crate) fn writers(&self) -> Writers<'_> {
        Writers {
            store: &self.store,
            indexer: Some(&self.indexer),
            generator: Some(&self.generator),
            lease: Some(&self.lease),
            app: &self.bumps,
        }
    }

    pub(crate) fn quieting(&self, limit: Duration) -> Quieting {
        Quieting::new(Leases::take(&self.paths.root, READY).expect("leases"), limit)
    }

    /// Every hold can be taken again, the store writes, and the lease reads shared.
    pub(crate) fn assert_everything_is_let_go(&self, what: &str) {
        assert_eq!(self.lease.report(), "shared", "{what}: the lease");
        let soon = Instant::now() + Duration::from_secs(10);
        drop(
            self.indexer
                .hold_for_removal(soon)
                .unwrap_or_else(|e| panic!("{what}: the indexer stayed held: {e:?}")),
        );
        drop(
            self.generator
                .hold_for_removal(soon)
                .unwrap_or_else(|e| panic!("{what}: the generator stayed held: {e:?}")),
        );
        drop(self.store.hold_for_removal().unwrap_or_else(|e| panic!("{what}: the store stayed held: {e:?}")));
        self.store
            .write_record(&record(7), &Default::default(), false)
            .unwrap_or_else(|e| panic!("{what}: the store won't write: {}", e.code));
    }
}

fn confirmed_walk(rig: &Rig) -> Progress {
    let mut confirmations = Confirmations::new(CONFIRM_LIMITS);
    let binding = Binding {
        actor: 0u8,
        version: Version {
            epoch: 1,
            source: recto_platform::FileStamp {
                size: 1,
                mtime_ns: 2,
                device: 3,
                inode: 4,
            },
        },
        target: TargetKey::new(Path::new("/doc.pdf"), Target::Same),
    };
    let now = Instant::now();
    let id = confirmations.offer(binding, &rig.plan, now, PlanId::from_raw(9).unwrap()).unwrap();
    let confirmed = confirmations.take(id, &binding, &rig.plan, now).unwrap();
    Progress::start(&rig.plan, confirmed).unwrap()
}

/// Walks the plan as the command slice will: `TakeLeases` is done, each `Quiesce` goes through `Quieting::ack`, and the walk stops at the first refusal or at `WriteCandidate`.
fn walk(rig: &Rig, quieting: &mut Quieting, writers: &Writers<'_>) -> (Progress, Option<Refused>) {
    let mut progress = confirmed_walk(rig);
    while let Some(step) = progress.next(&rig.plan) {
        let index = progress.acked();
        let ack = match step.effect() {
            Effect::TakeLeases => Ack::Done,
            Effect::Quiesce(writer) => match quieting.ack(writer, writers) {
                Ok(()) => Ack::Done,
                Err(refused) => {
                    progress.acknowledge(&rig.plan, index, Ack::Failed).unwrap();
                    return (progress, Some(refused));
                }
            },
            _ => return (progress, None),
        };
        progress.acknowledge(&rig.plan, index, ack).unwrap();
    }
    (progress, None)
}

/// Every name and byte under the state folder, to see nothing changed.
fn folder(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn go(dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                go(&path, out);
            } else {
                // The lock files are only ever opened, never changed; their bytes are empty.
                out.push((path.to_string_lossy().into_owned(), std::fs::read(&path).unwrap_or_default()));
            }
        }
    }
    let mut out = Vec::new();
    go(root, &mut out);
    out
}

/// Failure: a writer let go before `InstallTarget` reads the old file back into a store already purged (or writes a record the plan didn't pin). From each writer's own step to the
/// walk's end every writer is held, and after the drop they all run again.
#[test]
fn every_writer_is_held_from_its_step_until_the_walk_lets_go() {
    let world = World::new();
    let rig = rig();
    let writers = world.writers();
    let mut quieting = world.quieting(Duration::from_secs(10));
    let mut progress = confirmed_walk(&rig);
    let mut seen = 0;
    while let Some(step) = progress.next(&rig.plan) {
        let index = progress.acked();
        match step.effect() {
            Effect::TakeLeases => {}
            Effect::Quiesce(writer) => {
                quieting.ack(writer, &writers).unwrap_or_else(|r| panic!("{r:?}"));
                seen += 1;
                assert_eq!(quieting.acked().count_ones(), seen, "a bit for each writer acknowledged");
            }
            _ => break,
        }
        progress.acknowledge(&rig.plan, index, Ack::Done).unwrap();
    }
    assert_eq!(quieting.acked().count_ones(), 7);
    assert_eq!(
        world.store.write_record(&record(3), &Default::default(), false).unwrap_err().code,
        "removal_pending"
    );
    assert_eq!(
        world.indexer.hold_for_removal(Instant::now()).unwrap_err(),
        NotQuiet::AlreadyHeld,
        "the indexer is held"
    );
    assert_eq!(
        world.generator.hold_for_removal(Instant::now()).unwrap_err(),
        NotQuiet::AlreadyHeld,
        "the generator is held"
    );
    assert_eq!(world.lease.report(), "exclusive");
    assert_eq!((world.bumps.renders.load(Ordering::SeqCst), world.bumps.offers.load(Ordering::SeqCst)), (1, 1));
    assert!(quieting.history().is_some() && quieting.caches().is_some());
    drop(quieting);
    world.assert_everything_is_let_go("after the walk lets go");
}

/// Failure: the walk's `PublishInvalidation` never reaches the page views, or passes another version than the one written over. After the seven acknowledgments,
/// `publish` calls the app once with that stamp and returns its answer, and acknowledges nothing new. Seen failing with `publish` returning 0 without calling.
#[test]
fn publish_reaches_the_app_with_the_version_written_over() {
    let world = World::new();
    let writers = world.writers();
    let mut quieting = world.quieting(Duration::from_secs(10));
    for writer in [
        Writer::Journals,
        Writer::SleepFiles,
        Writer::IndexJobs,
        Writer::HeadingJobs,
        Writer::AgentExports,
        Writer::Renders,
        Writer::ClipboardOffers,
    ] {
        quieting.ack(writer, &writers).unwrap_or_else(|r| panic!("{r:?}"));
    }
    let stamp = recto_platform::FileStamp {
        size: 9,
        mtime_ns: 5,
        device: 1,
        inode: 3,
    };
    assert_eq!(quieting.publish(&writers, Some(stamp)), 3, "the app's answer");
    assert_eq!(quieting.publish(&writers, None), 3);
    assert_eq!(*world.bumps.published.lock().unwrap(), vec![Some(stamp), None]);
    assert_eq!(quieting.acked().count_ones(), 7, "nothing new is acknowledged, nothing let go");
}

/// One refusal for each writer that can refuse. Failure: a removal that can't prove quiet changes something, or leaves the app unable to index or save: the walk stops before the
/// barrier with nothing written, every hold is let go, and the words are the owner's for work still going and Q1's for another program.
#[test]
fn a_refused_writer_stops_the_walk_before_the_barrier_with_nothing_changed() {
    type Case = (&'static str, Writer, &'static str, fn(&World) -> Box<dyn Any>);
    let cases: [Case; 4] = [
        ("the store was held already", Writer::Journals, COULDNT_STOP, |w| {
            Box::new(w.store.hold_for_removal().unwrap())
        }),
        ("a build ignores its stop", Writer::IndexJobs, COULDNT_STOP, |_| Box::new(())),
        ("a blocks job ignores its stop", Writer::HeadingJobs, COULDNT_STOP, |_| Box::new(())),
        ("another process uses the caches", Writer::AgentExports, OTHER_PROGRAM, |w| {
            Box::new(another_process_shares(&w.paths))
        }),
    ];
    for (name, writer, said, setup) in cases {
        let gate = Arc::new(Gate::default());
        let mut world = World::new();
        if writer == Writer::IndexJobs {
            world.indexer = Indexer::with_runner(&world.paths.corpus, Box::new(ParkedIndex(Arc::clone(&gate))));
            world.indexer.ask(crate::indexing::IndexJob {
                path: "/nowhere/1.pdf".into(),
                key: key(1),
            });
            wait_for(|| gate.entered.load(Ordering::SeqCst), "the build never started");
        }
        if writer == Writer::HeadingJobs {
            world.generator = Generator::with_runners(&world.paths.generated, Box::new(NoContents), Box::new(ParkedBlocks(Arc::clone(&gate))));
            let ask = BlocksAsk {
                path: "/nowhere/3.pdf".into(),
                key: key(3),
                corpus_root: "/nowhere".into(),
                grant: recto_index::seal::grant_for(&recto_platform::find_key::FindKey::for_tests(1), key(3)).unwrap(),
            };
            world.generator.want_job(crate::generating::By::Agent, crate::generating::Job::Blocks(ask));
            wait_for(|| gate.entered.load(Ordering::SeqCst), "the blocks job never started");
        }
        let rig = rig();
        let aside = setup(&world);
        let writers = world.writers();
        // A limit of zero: a writer seen still going is refused at once. The leases (the plan's `TakeLeases`) make their lock file first; nothing else may change.
        let mut quieting = world.quieting(Duration::ZERO);
        let before = folder(&world.paths.root);
        let (progress, refused) = walk(&rig, &mut quieting, &writers);
        let refused = refused.unwrap_or_else(|| panic!("{name}: the walk went on"));
        assert_eq!(refused.writer, writer, "{name}");
        assert_eq!(words(&refused), said, "{name}: {refused:?}");
        assert!(progress.acked() < rig.base(), "{name}: stopped before the barrier");
        assert_eq!(progress.outcome(&rig.plan).unwrap(), Outcome::Unchanged, "{name}");
        assert_eq!(quieting.acked(), 0, "{name}: nothing is left acknowledged");
        assert!(!gate::anything_there(&world.paths.root), "{name}: a record was written");
        assert_eq!(world.lease.report(), "shared", "{name}");
        drop(quieting);
        drop(aside);
        gate.let_through();
        assert_eq!(folder(&world.paths.root), before, "{name}: the state folder changed");
        if writer == Writer::IndexJobs || writer == Writer::HeadingJobs {
            // The job that ignored its stop ends; the queue is quiet then and every hold can be taken again.
            wait_for(
                || world.indexer.hold_for_removal(Instant::now()).is_ok() && world.generator.hold_for_removal(Instant::now()).is_ok(),
                "the queues never went quiet",
            );
        }
        world.assert_everything_is_let_go(name);
    }
}

/// Another process: a second descriptor holding `run/caches.lock` shared.
fn another_process_shares(paths: &StatePaths) -> std::fs::File {
    let file = recto_platform::local::open_private_for_writing(&crate::caches_lease::lock_path(paths), true).unwrap();
    // This process's lease holds the lock shared too; a second shared lock is another process's as far as the exclusive try can tell.
    file.try_lock_shared().unwrap();
    file
}

/// Failure: each ack sets the deadline again (`now + limit`), so a walk's later queues get a fresh 3 s each and a refusal that the owner's one deadline should make comes
/// seconds late, or never. The deadline is set once, at the first ack, and every later hold waits only until it. The test has the deadline pass (it sets `until` to now, the
/// way three seconds going by would) and then asks for a generator whose job ignores its stop: it must be refused at once, not after the limit, which is 60 s here; and `until`
/// is the same value after the later acks as it was set to. No clock is read against a speed: the bound (30 s) is half the limit the seed would wait out.
#[test]
fn the_deadline_is_one_and_set_at_the_first_step() {
    let world = World::new();
    let gate = Arc::new(Gate::default());
    let busy = Generator::with_runners(&world.paths.generated, Box::new(NoContents), Box::new(ParkedBlocks(Arc::clone(&gate))));
    let ask = BlocksAsk {
        path: "/nowhere/3.pdf".into(),
        key: key(3),
        corpus_root: "/nowhere".into(),
        grant: recto_index::seal::grant_for(&recto_platform::find_key::FindKey::for_tests(1), key(3)).unwrap(),
    };
    busy.want_job(crate::generating::By::Agent, crate::generating::Job::Blocks(ask));
    wait_for(|| gate.entered.load(Ordering::SeqCst), "the blocks job never started");
    let writers = Writers {
        generator: Some(&busy),
        ..world.writers()
    };
    let mut quieting = world.quieting(Duration::from_secs(60));
    assert!(quieting.until.is_none(), "set before the first ack");
    quieting.ack(Writer::Journals, &writers).unwrap();
    assert!(quieting.until.is_some(), "the first ack sets the deadline");
    // The deadline passes.
    let passed = Instant::now();
    quieting.until = Some(passed);
    quieting.ack(Writer::SleepFiles, &writers).unwrap();
    quieting.ack(Writer::IndexJobs, &writers).unwrap();
    let began = Instant::now();
    let refused = quieting.ack(Writer::HeadingJobs, &writers).unwrap_err();
    assert!(matches!(refused.why, Why::StillRunning { building: true, .. }), "{refused:?}");
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "a hold waited for a deadline of its own, not the walk's one"
    );
    assert_eq!(quieting.until, Some(passed), "a later ack set the deadline again");
    gate.let_through();
}
