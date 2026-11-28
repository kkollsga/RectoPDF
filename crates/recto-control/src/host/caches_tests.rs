//! A host's caches lease: one descriptor for the process however the host is built, and a removal's record in the state folder keeps both of its queues on hold.

use super::SessionHost;
use crate::caches_lease::{lock_path, state};
use crate::removal_store::barrier::fixture::{Kind, seed};
use recto_agent::generated::{GenState, Generating};
use recto_agent::index::{Indexing, JobState};
use recto_index::corpus::CorpusKey;
use std::path::Path;
use std::time::{Duration, Instant};

fn key(number: u8) -> CorpusKey {
    CorpusKey::from_hex(&format!("{number:02x}").repeat(32)).unwrap()
}

fn must_succeed() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn built(paths: &crate::state::StatePaths) -> SessionHost {
    SessionHost::on_state(paths, recto_agent::DrawableLoader)
        .with_indexing(paths, crate::find_keys::Host::Cli)
        .with_generating(paths)
}

/// Failure: the indexer and the generator each take a lock of their own, so a host holds two descriptors where one will do (and a removal that takes the lock
/// exclusively has two to wait for); or a removal's record in the state folder at launch doesn't keep the queues on hold, so the old file's text is built back
/// into the cache before the removal finishes: a sweep of the old folder, a build, a key, a contents job.
/// A clean folder: the build opens exactly one handle, which is the lease, and the host works. A folder with a record: the old folder is left, and nothing is taken.
#[test]
fn a_host_shares_one_lease_and_a_pending_removal_keeps_both_queues_on_hold() {
    let (_dir, paths) = state();
    let before = recto_platform::open_handle_count().expect("this system counts handles");
    let host = built(&paths);
    let after = recto_platform::open_handle_count().unwrap();
    assert_eq!(after, before + 1, "one descriptor for the process, which is the lease; both queues share it");
    assert_eq!(host.caches_report(), "shared", "`qa state` says the lease is had");
    assert!(host.caches_lease().is_some());
    let held = recto_platform::local::open_private_for_writing(&lock_path(&paths), true).unwrap();
    assert!(held.try_lock().is_err(), "the host holds the caches lock shared");
    drop(held);
    assert!(
        Indexing::find_key(host.indexer.as_ref().unwrap()).is_some(),
        "on a clean folder the indexer hands out its key"
    );
    drop(host);

    let (_dir, paths) = state();
    seed(&paths.root, Kind::Pending(1));
    let old = paths.corpus.join("ab".repeat(32)).join("v3");
    std::fs::create_dir_all(&old).unwrap();
    let before = recto_platform::open_handle_count().unwrap();
    let host = built(&paths);
    assert_eq!(recto_platform::open_handle_count().unwrap(), before, "a gated lease holds no descriptor");
    assert_eq!(host.caches_report(), "gated", "`qa state` says why nothing is built");
    let indexer = host.indexer.as_ref().unwrap();
    // The hold waits for any thread the launch started: with the gate, none was.
    let hold = indexer.hold_for_removal(must_succeed()).expect("nothing is going, so the hold is had at once");
    assert!(old.exists(), "the launch swept the old folder with a removal's record in the state folder");
    drop(hold);
    Indexing::want(indexer, Path::new("/nowhere/1.pdf"), key(1));
    assert_eq!(Indexing::job(indexer, key(1)), JobState::Idle, "an ask was taken");
    assert!(Indexing::find_key(indexer).is_none(), "a key was handed out");
    let generator = host.generator().unwrap();
    generator.want_as_person(Path::new("/nowhere/1.pdf"), key(1), 3);
    assert_eq!(generator.state(key(1)), GenState::Idle, "a contents ask was taken");
}

/// Failure: a host with no indexer or generator reports a lease it doesn't have, so `qa state` says "shared" for a process that holds no lock.
#[test]
fn a_host_without_queues_has_no_lease_to_report() {
    let (_dir, paths) = state();
    let host = SessionHost::on_state(&paths, recto_agent::DrawableLoader);
    assert!(host.caches_lease().is_none());
    assert_eq!(host.caches_report(), serde_json::Value::Null);
}
