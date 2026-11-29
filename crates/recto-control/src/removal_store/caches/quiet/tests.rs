//! The caches' proof of quiet: the lock taken exclusively beside two holds, and everything given back at its drop.

use super::*;
use crate::caches_lease::{lock_path, state};
use crate::generating::Generator;
use crate::indexing::Indexer;
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

/// A lease, and the two queues that ask it, as a host builds them.
fn queues(paths: &crate::state::StatePaths) -> (Arc<CachesLease>, Indexer, Generator) {
    let lease = Arc::new(CachesLease::take(paths));
    let indexer = Indexer::new(&paths.corpus, crate::find_keys::plan(paths, crate::find_keys::Host::Cli), Arc::clone(&lease));
    let generator = Generator::new(&paths.generated, Arc::clone(&lease));
    (lease, indexer, generator)
}

/// Whether another descriptor can take the lock exclusively right now: the proof that no process is counted as using the caches.
fn exclusive_is_free(paths: &crate::state::StatePaths) -> bool {
    let file = recto_platform::local::open_private_for_writing(&lock_path(paths), true).unwrap();
    let free = file.try_lock().is_ok();
    let _ = file.unlock();
    free
}

/// Failure: the proof is made without the lock, or with the lock but not the holds' own lease, or its drop leaves a queue held or the lease without its shared lock:
/// after a removal's quiet goes, the host would build nothing again, or a second removal would find the caches free of this process.
#[test]
fn a_quiet_holds_the_lock_exclusively_and_gives_everything_back_at_its_drop() {
    let (_dir, paths) = state();
    let (lease, indexer, generator) = queues(&paths);
    let quiet = CachesQuiet::quiesce(indexer.hold_for_removal(soon()).unwrap(), generator.hold_for_removal(soon()).unwrap(), &lease)
        .expect("nothing else uses the caches");
    assert_eq!(lease.report(), "exclusive");
    assert!(!lease.have());
    let other = recto_platform::local::open_private_for_writing(&lock_path(&paths), true).unwrap();
    assert!(other.try_lock_shared().is_err(), "no other process can use the caches while it lives");
    // Both queues are still held: a second hold is refused.
    assert_eq!(indexer.hold_for_removal(soon()).unwrap_err(), NotQuiet::AlreadyHeld);
    assert_eq!(generator.hold_for_removal(soon()).unwrap_err(), NotQuiet::AlreadyHeld);
    drop(quiet);
    assert_eq!((lease.report(), lease.have()), ("shared", true), "the shared lock is back");
    assert!(!exclusive_is_free(&paths), "and held");
    drop(indexer.hold_for_removal(soon()).expect("the index hold went with the quiet"));
    drop(generator.hold_for_removal(soon()).expect("the generator hold went with the quiet"));
}

/// Failure: a quiet is made from holds of one lease and a lock of another, so a removal proves quiet a process whose queues were never stopped by this lock.
#[test]
fn a_quiet_of_another_lease_is_refused_and_takes_nothing() {
    let (_dir, paths) = state();
    let (lease, indexer, generator) = queues(&paths);
    let (_other_dir, other_paths) = state();
    let (strange, _, _) = queues(&other_paths);
    let answer = CachesQuiet::quiesce(indexer.hold_for_removal(soon()).unwrap(), generator.hold_for_removal(soon()).unwrap(), &strange);
    assert_eq!(answer.unwrap_err(), NotQuiet::NoLease);
    assert_eq!((strange.report(), lease.report()), ("shared", "shared"), "neither lock was touched");
    drop(indexer.hold_for_removal(soon()).expect("the refused quiet let the holds go"));
}

const CHILD_STATE: &str = "RECTO_TEST_CACHES_QUIET_STATE";

/// The other process: takes the lease on the state folder it is given, says so on stdout, and holds it until its stdin closes. Nothing to do when this binary isn't run for that.
#[test]
fn the_other_process_holds_the_caches_until_its_stdin_closes() {
    let Some(root) = std::env::var_os(CHILD_STATE) else { return };
    let paths = crate::state::StatePaths::overridden(std::path::Path::new(&root)).unwrap();
    let lease = CachesLease::take(&paths);
    println!("{}", if lease.have() { "has the lease" } else { "refused" });
    std::io::stdout().flush().unwrap();
    let mut rest = String::new();
    while std::io::stdin().lock().read_line(&mut rest).is_ok_and(|read| read > 0) {}
    drop(lease);
}

/// Failure: the quiet is made while another process (a second app, a `recto serve`, a `recto local` command) uses the caches, so a removal purges a corpus a process is
/// reading; or the refusal waits for that process; or it leaves this one's own queues held or its lease without the shared lock; or, after that process has gone, the quiet
/// can't be had. This test binary is run again as the other process.
#[test]
fn a_quiet_is_refused_while_another_process_uses_the_caches_and_made_after_it_has_gone() {
    let (_dir, paths) = state();
    let (lease, indexer, generator) = queues(&paths);
    let mut child = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "removal_store::caches::quiet::tests::the_other_process_holds_the_caches_until_its_stdin_closes",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_STATE, &paths.root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the test binary again");
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.ends_with("has the lease") || line.ends_with("refused") {
                let _ = sender.send(line);
            }
        }
    });
    let said = receiver
        .recv_timeout(Duration::from_secs(60))
        .expect("the other process never said it had the lease");
    assert!(said.ends_with("has the lease"), "{said}");

    let refused = CachesQuiet::quiesce(indexer.hold_for_removal(soon()).unwrap(), generator.hold_for_removal(soon()).unwrap(), &lease);
    assert_eq!(refused.unwrap_err(), NotQuiet::OtherProcess);
    assert_eq!(
        (lease.report(), lease.have()),
        ("shared", true),
        "refused, and still this process's own shared lock"
    );
    drop(indexer.hold_for_removal(soon()).expect("the refusal dropped the holds"));
    drop(generator.hold_for_removal(soon()).expect("the refusal dropped the holds"));

    drop(child.stdin.take());
    assert!(child.wait().unwrap().success(), "the other process ended");
    let quiet = CachesQuiet::quiesce(indexer.hold_for_removal(soon()).unwrap(), generator.hold_for_removal(soon()).unwrap(), &lease)
        .expect("the other process has gone");
    drop(quiet);
    assert!(lease.have());
}

/// Failure: the claims go with the index hold, so a walk refused at the generator (the owner's 3 s case) or at another process has already lost this session's agent claims and
/// nothing takes them back; or they never go, and the purge's probe reads this session's own `.session` as another session's and stops every removal as busy. They go when the
/// caches are proved quiet, and nothing is renamed or set aside.
#[test]
fn the_claims_go_only_when_the_caches_are_proved_quiet() {
    let (_dir, paths) = state();
    let (lease, indexer, generator) = queues(&paths);
    let key = recto_index::corpus::CorpusKey::from_hex(&"01".repeat(32)).unwrap();
    let corpus_paths = recto_index::corpus::CorpusPaths::new(&paths.corpus, key);
    for dir in [paths.corpus.as_path(), corpus_paths.dir.parent().unwrap(), &corpus_paths.dir, &corpus_paths.app] {
        recto_platform::local::ensure_private_dir(dir).unwrap();
    }
    recto_agent::index::Indexing::made_agent_folder(&indexer, key);
    let session = corpus_paths.agent.join(".session");
    let free = || recto_platform::local::open_private_file(&session).unwrap().try_lock().is_ok();
    assert!(!free(), "the session's claim was never made, so this proves nothing");

    // A refusal at the generator: the index hold was taken and dropped, and the claim stays.
    let busy = generator.hold_for_removal(soon()).unwrap();
    let index = indexer.hold_for_removal(soon()).unwrap();
    assert!(generator.hold_for_removal(soon()).is_err());
    assert!(!free(), "a hold let go of the claims before the caches were proved quiet");
    drop(index);
    drop(busy);

    let quiet = CachesQuiet::quiesce(indexer.hold_for_removal(soon()).unwrap(), generator.hold_for_removal(soon()).unwrap(), &lease).unwrap();
    assert!(free(), "the purge's probe would find this session's own claim held");
    assert!(corpus_paths.agent.is_dir(), "the agent's folder was moved");
    let aside = std::fs::read_dir(&corpus_paths.dir)
        .unwrap()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().starts_with("agent.gone"));
    assert!(!aside, "a folder was set aside");
    drop(quiet);
}
