//! The indexer's hold, in process: the runner is injected, and every ordering is forced by a gate, never slept for.

use super::super::*;
use crate::caches_lease::CachesLease;
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

fn key(number: u8) -> CorpusKey {
    CorpusKey::from_hex(&format!("{number:02x}").repeat(32)).unwrap()
}

fn job(number: u8) -> IndexJob {
    IndexJob {
        path: std::env::current_exe().expect("the test program is a file that exists"),
        key: key(number),
    }
}

/// Waits, up to 10 s, for `what` to be true, and fails with `saw` when it isn't.
fn wait_for(what: impl Fn() -> bool, saw: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !what() {
        assert!(Instant::now() < deadline, "{}", saw());
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

/// Counts how many times it was run.
struct Counts(Arc<AtomicU32>);

impl Runner for Counts {
    fn run(&self, _job: &IndexJob, _root: &Path, _find_key: &FindKey, _started: &mut dyn FnMut(Box<dyn Any + Send>)) -> Value {
        self.0.fetch_add(1, Ordering::SeqCst);
        json!({ "state": "ready" })
    }
}

/// Failure: a panic outside the job's own `catch_unwind` (here the notifier's) ends the queue's thread with `working` still true, so no ask starts a thread again for the rest of the session, and a hold would wait out its whole time. After the thread dies, the next ask runs.
#[test]
fn a_queue_thread_that_panics_outside_its_job_lets_the_next_ask_run() {
    let runs = Arc::new(AtomicU32::new(0));
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Counts(Arc::clone(&runs))));
    let first = Arc::new(AtomicBool::new(true));
    indexer.attach(Arc::new(move |_events| {
        if first.swap(false, Ordering::SeqCst) {
            panic!("a notifier that fails once");
        }
    }));
    indexer.ask(job(1));
    wait_for(|| !indexer.0.lock().working, || "the thread that panicked is still counted as working".into());
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "the job whose start was announced ran after the notifier panicked"
    );
    // The same file: the job whose start was announced is no longer "running", or this ask is turned away as one already on its way.
    indexer.ask(job(1));
    wait_for(
        || runs.load(Ordering::SeqCst) == 1,
        || format!("the next ask didn't run: {} runs", runs.load(Ordering::SeqCst)),
    );
}

fn must_succeed() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

/// A stop box that says when it's dropped, which is what stops a real helper (its stdin closes).
struct Flag(Arc<AtomicBool>);

impl Drop for Flag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Stands in for a helper that **ignores its stop**: it parks until the test opens the gate, as a helper that's slow to see its stdin close does.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    moved: Condvar,
    entered: AtomicBool,
    returned: AtomicU32,
    stop_dropped: Arc<AtomicBool>,
}

impl Gate {
    fn let_through(&self) {
        *self.open.lock().unwrap() = true;
        self.moved.notify_all();
    }
}

struct Parks(Arc<Gate>);

impl Runner for Parks {
    fn run(&self, _job: &IndexJob, _root: &Path, _find_key: &FindKey, started: &mut dyn FnMut(Box<dyn Any + Send>)) -> Value {
        let gate = &self.0;
        started(Box::new(Flag(Arc::clone(&gate.stop_dropped))));
        gate.entered.store(true, Ordering::SeqCst);
        let mut open = gate.open.lock().unwrap();
        while !*open {
            open = gate.moved.wait(open).unwrap();
        }
        gate.returned.fetch_add(1, Ordering::SeqCst);
        json!({ "state": "ready" })
    }
}

/// An indexer with a build parked in it, which ignores its stop.
fn parked() -> (Indexer, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Parks(Arc::clone(&gate))));
    indexer.ask(job(1));
    wait_for(|| gate.entered.load(Ordering::SeqCst), || "the build never started".into());
    (indexer, gate)
}

/// Failure: the hold returns as soon as the stop is sent, so a helper that is slow to see its stdin close, or ignores it, is still writing the corpus when the walk goes on to delete it. It returns only once the build has ended, and a bound that passes first is refused with what was still going.
#[test]
fn a_hold_returns_only_after_the_running_build_has_ended() {
    let (indexer, gate) = parked();
    let refused = indexer.hold_for_removal(Instant::now());
    assert_eq!(refused.unwrap_err(), NotQuiet::StillRunning { building: true, uses: 0 });
    assert!(gate.stop_dropped.load(Ordering::SeqCst), "the build wasn't told to stop");
    gate.let_through();
    let hold = indexer.hold_for_removal(must_succeed()).expect("quiet once the build has ended");
    assert_eq!(gate.returned.load(Ordering::SeqCst), 1, "the hold returned before the build did");
    drop(hold);
}

/// Failure: a hold that was refused stays on, so the indexer builds nothing for the rest of the session though no removal is under way. A refusal lets go, and the next ask runs.
#[test]
fn a_refused_hold_lets_go_and_the_next_ask_runs() {
    let (indexer, gate) = parked();
    assert!(indexer.hold_for_removal(Instant::now()).is_err());
    assert!(!indexer.0.lock().on_hold, "a refused hold stayed on");
    gate.let_through();
    wait_for(|| !indexer.0.lock().working, || "the build never ended".into());
    indexer.ask(job(2));
    wait_for(
        || gate.returned.load(Ordering::SeqCst) == 2,
        || format!("the next ask didn't run: {} builds", gate.returned.load(Ordering::SeqCst)),
    );
}

/// An indexer's folders for the starters' test: the corpus root and one corpus's paths, with the private folders made.
fn folders(prefix: &str) -> (recto_testpdf::TempDir, PathBuf, corpus::CorpusPaths) {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), prefix);
    let root = temp.join("corpus.noindex");
    let paths = corpus::CorpusPaths::new(&root, key(1));
    for dir in [root.as_path(), paths.dir.parent().unwrap(), &paths.dir, &paths.app] {
        recto_platform::local::ensure_private_dir(dir).unwrap();
    }
    (temp, root, paths)
}

/// Every starter of the indexer, asked of one that's turned away (held, or without the caches lease): nothing runs, nothing's queued, no thread starts, no key is handed out, no use is counted, and no mark or claim is written.
fn assert_every_starter_refuses(indexer: &Indexer, root: &Path, paths: &corpus::CorpusPaths, runs: &AtomicU32) {
    indexer.ask(job(1));
    Indexing::want(indexer, &std::env::current_exe().unwrap(), key(2));
    // A sweep is due on a fresh indexer: asking for one starts the thread.
    assert!(indexer.0.lock().sweep_due);
    indexer.note_asked();
    assert_eq!(indexer.0.lock().thread_starts, 0, "a sweep's thread was started");
    assert!(indexer.find_key().is_none(), "a turned-away indexer handed out the key");
    assert!(indexer.find_key_in_hand().is_none(), "a turned-away indexer handed out the key it had in hand");
    assert!(Indexing::cache_use(indexer).is_none(), "a turned-away indexer counted a deleter's use");
    assert!(
        !Indexing::made_agent_folder(indexer, key(1)),
        "a turned-away indexer let an agent's folder be written"
    );

    assert_eq!(indexer.load(), (0, 0), "something was queued or running");
    {
        let inner = indexer.0.lock();
        assert!(!inner.working, "a thread started");
        assert!(inner.sweep_due, "the sweep ran");
        assert_eq!(inner.uses, 0, "a use of the key was counted");
        assert!(inner.agent_folders.is_empty(), "an agent's folder was claimed");
    }
    assert!(!paths.agent.join(".session").exists(), "a claim file was made");
    assert!(!corpus::agent_folders_may_be_there(root), "the agents' mark was written");
    assert_eq!(runs.load(Ordering::SeqCst), 0, "the runner was called");
}

/// The same calls with nothing turning them away do all of it, so what the refusal held back is the refusal's doing.
fn assert_starters_work(indexer: &Indexer, root: &Path, paths: &corpus::CorpusPaths) {
    assert!(Indexing::made_agent_folder(indexer, key(1)));
    assert!(paths.agent.join(".session").exists() && corpus::agent_folders_may_be_there(root));
    assert!(indexer.find_key().is_some());
    assert!(Indexing::cache_use(indexer).is_some());
}

/// Failure: a held indexer starts something on its own, a build, a sweep, a key use or an agent's folder, so a removal's purge finds the corpus written again behind it. After the hold, none of the starters does anything: nothing runs, nothing's queued, no thread starts, no key is handed out, and no mark or claim is written.
#[test]
fn a_held_indexer_starts_nothing() {
    let (_temp, root, paths) = folders("recto-held-");
    let runs = Arc::new(AtomicU32::new(0));
    let indexer = Indexer::with_runner(&root, Box::new(Counts(Arc::clone(&runs))));
    let hold = indexer.hold_for_removal(must_succeed()).expect("an indexer with nothing going is quiet");
    assert_every_starter_refuses(&indexer, &root, &paths, &runs);
    drop(hold);
    assert_starters_work(&indexer, &root, &paths);
}

/// Failure: an indexer in a process that doesn't have the caches lock (a removal holds it, in another process) starts a build, a sweep, a key use or an agent's folder, so the removal's purge finds the corpus written behind it by a second app or a `recto serve`. With the lock held by another descriptor, none of the starters does anything; once it's let go, the same calls do all of it.
#[test]
fn an_indexer_without_the_lease_starts_nothing() {
    let (_temp, root, paths) = folders("recto-leaseless-");
    let (_state, state_paths) = crate::caches_lease::state();
    let other = crate::caches_lease::another_process_holds(&state_paths);
    let runs = Arc::new(AtomicU32::new(0));
    let indexer = Indexer::with_limits(
        &root,
        Box::new(Counts(Arc::clone(&runs))),
        BuildLimits::default(),
        Plan::Memory,
        Arc::new(CachesLease::take(&state_paths)),
    );
    assert_every_starter_refuses(&indexer, &root, &paths, &runs);
    other.unlock().unwrap();
    assert_starters_work(&indexer, &root, &paths);
}

/// Failure: a start whose lease isn't had (a removal's record in the state folder, or its lock held) still starts the sweep's thread at construction, so the old text it tidies, or the corpora it clears, are touched behind a removal that is about to take them away. The sweep stays due, and the first ask that finds the lease had runs it.
#[test]
fn a_start_without_the_lease_sweeps_nothing_until_it_has_it() {
    let (temp, _unused, _paths) = folders("recto-leaseless-sweep-");
    let root = temp.join("corpus.noindex");
    let old = root.join("ab".repeat(32)).join("v3");
    std::fs::create_dir_all(&old).unwrap();
    let (_state, state_paths) = crate::caches_lease::state();
    let other = crate::caches_lease::another_process_holds(&state_paths);
    let indexer = Indexer::new(&root, Plan::Memory, Arc::new(CachesLease::take(&state_paths)));
    let hold = indexer.hold_for_removal(must_succeed()).expect("nothing is going, so the hold is had at once");
    assert!(old.exists(), "the sweep ran without the lease");
    assert_eq!(indexer.0.lock().thread_starts, 0, "a thread was started");
    drop(hold);
    other.unlock().unwrap();
    indexer.note_asked();
    wait_for(|| !old.exists(), || "the sweep didn't run once the lease was had".into());
}

/// Failure: a corpus read or an agent export that is under way when the walk asks for the hold isn't waited for, so its write of `app/used` or its pages lands after the walk has deleted the folder. A use of the key that is out keeps the hold from returning, and once it's dropped the hold is had.
#[test]
fn a_key_use_out_keeps_the_hold_from_returning() {
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Counts(Arc::new(AtomicU32::new(0)))));
    let using = indexer.find_key().expect("the key, from a thread that may wait");
    assert_eq!(
        indexer.hold_for_removal(Instant::now()).unwrap_err(),
        NotQuiet::StillRunning { building: false, uses: 1 }
    );
    drop(using);
    assert!(indexer.hold_for_removal(Instant::now()).is_ok(), "the use ended and the hold wasn't had");
}

/// Failure: a deleter (`recto index clear`, a throw-away of a damaged corpus) that is under way when the walk asks for the hold isn't waited for, so its deletes land among the walk's. A cache use that is out keeps the hold from returning, and once it's dropped the hold is had.
#[test]
fn a_cache_use_out_keeps_the_hold_from_returning() {
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Counts(Arc::new(AtomicU32::new(0)))));
    let deleting = Indexing::cache_use(&indexer).expect("a use of the caches while nothing holds them");
    assert_eq!(
        indexer.hold_for_removal(Instant::now()).unwrap_err(),
        NotQuiet::StillRunning { building: false, uses: 1 }
    );
    drop(deleting);
    assert!(indexer.hold_for_removal(Instant::now()).is_ok(), "the use ended and the hold wasn't had");
}

/// Failure: a deleter starts while the indexer is held, so a clear deletes in the folders the walk is taking out. Held, a cache use is `None` at once, and it leaves nothing counted.
#[test]
fn a_held_indexer_gives_no_cache_use() {
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Counts(Arc::new(AtomicU32::new(0)))));
    let hold = indexer.hold_for_removal(Instant::now()).expect("held");
    assert!(Indexing::cache_use(&indexer).is_none());
    assert_eq!(indexer.0.lock().uses, 0, "a refused use was left counted");
    drop(hold);
    assert!(Indexing::cache_use(&indexer).is_some(), "released, a use is had again");
}

/// Failure: a hold that can be taken twice lets two walks each think it's the one that's quiet, or a dropped hold stays on, so the indexer builds nothing again until the app restarts. A second hold is refused, dropping lets asks run again, and the drop restarts nothing by itself.
#[test]
fn dropping_the_hold_lets_asks_run_again_and_a_second_hold_is_refused() {
    let runs = Arc::new(AtomicU32::new(0));
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Counts(Arc::clone(&runs))));
    let hold = indexer.hold_for_removal(must_succeed()).unwrap();
    assert_eq!(indexer.hold_for_removal(must_succeed()).unwrap_err(), NotQuiet::AlreadyHeld);
    indexer.ask(job(1));
    assert_eq!(indexer.load(), (0, 0));
    drop(hold);
    assert!(!indexer.0.lock().working, "dropping the hold started a thread");
    indexer.ask(job(1));
    wait_for(|| runs.load(Ordering::SeqCst) == 1, || "the ask after the hold didn't run".into());
}

/// Failure: before the key is in hand `find_key_in_hand` counts a use and, with no key, must take it back, or every hold after Find's first search answers `StillRunning { uses: 1 }` for good and no removal can ever walk. A fresh indexer has no key in hand, and is quiet.
#[test]
fn a_look_for_a_key_not_in_hand_leaves_no_use_behind() {
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Counts(Arc::new(AtomicU32::new(0)))));
    assert!(indexer.find_key_in_hand().is_none(), "the key can't be in hand on the first look");
    assert_eq!(indexer.0.lock().uses, 0, "a use was left counted");
    assert!(indexer.hold_for_removal(Instant::now()).is_ok(), "the hold was refused for a use nobody holds");
}

/// Failure: the real indexer says nothing of why it refuses a use of the caches (or says "removal" with no hold, or keeps saying it after the hold is let go), so an agent
/// that is turned away by a removal is told "this program keeps no index". `Removal` while the hold lives and `None` after it; and the `Indexing` answers agree with it.
#[test]
fn the_indexer_says_removal_while_it_is_held_and_nothing_after() {
    use recto_agent::index::CachesRefused;
    let indexer = Indexer::with_runner(Path::new("/nowhere"), Box::new(Counts(Arc::new(AtomicU32::new(0)))));
    assert_eq!(Indexing::caches_refused(&indexer), None);
    let hold = indexer.hold_for_removal(must_succeed()).expect("quiet");
    assert_eq!(Indexing::caches_refused(&indexer), Some(CachesRefused::Removal));
    assert!(indexer.cache_use().is_none(), "the refusal and the answer it explains agree");
    drop(hold);
    assert_eq!(Indexing::caches_refused(&indexer), None);
    assert!(indexer.cache_use().is_some());
}

/// Failure: the real indexer on a lease that was never opened says `Removal`, so `index clear` and an agent's folder claim a removal that isn't there.
#[test]
fn the_indexer_on_an_unopened_lease_says_unopened() {
    use recto_agent::index::CachesRefused;
    let (_dir, paths) = crate::caches_lease::state();
    let made = std::process::Command::new("mkfifo")
        .arg(crate::caches_lease::lock_path(&paths))
        .status()
        .expect("mkfifo");
    assert!(made.success(), "a pipe at the lock's name");
    let lease = Arc::new(CachesLease::take(&paths));
    assert_eq!(lease.report(), "unopened");
    let indexer = Indexer::with_limits(
        Path::new("/nowhere"),
        Box::new(Counts(Arc::new(AtomicU32::new(0)))),
        BuildLimits::default(),
        Plan::Memory,
        lease,
    );
    assert_eq!(Indexing::caches_refused(&indexer), Some(CachesRefused::Unopened));
}

/// Failure: `caches_refused` tries the lock (`have()`), so a lease that another process held and let go is taken by a question that was meant to look, or a refused ask changes what the next one sees. The real indexer on a lease another process holds says `Removal`, and the lease still says `not_had`: nothing was tried.
#[test]
fn asking_why_the_caches_are_refused_tries_nothing() {
    use recto_agent::index::CachesRefused;
    let (_dir, paths) = crate::caches_lease::state();
    let other = crate::caches_lease::another_process_holds(&paths);
    let lease = Arc::new(CachesLease::take(&paths));
    assert_eq!(lease.report(), "not_had");
    let indexer = Indexer::with_limits(
        Path::new("/nowhere"),
        Box::new(Counts(Arc::new(AtomicU32::new(0)))),
        BuildLimits::default(),
        Plan::Memory,
        Arc::clone(&lease),
    );
    other.unlock().unwrap();
    // The other process has let go, so a try would take the lock; a look must not.
    assert_eq!(Indexing::caches_refused(&indexer), Some(CachesRefused::Removal));
    assert_eq!(lease.report(), "not_had", "the question tried the lock");
}
