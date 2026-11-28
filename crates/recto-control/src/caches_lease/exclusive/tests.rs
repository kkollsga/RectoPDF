//! The lease taken exclusively, once: what it is while it is, and what it goes back to.

use crate::caches_lease::{CachesLease, another_process_holds, state};
use crate::indexing::NotQuiet;
use crate::removal_store::barrier::fixture::{Kind, seed};

/// Failure: the exclusive lock is waited for (the test would hang), or a refused try leaves the lease without its shared lock, so a process that was refused
/// is no longer counted by the next removal; or the lease reads as had while it is held exclusively, so a starter that asks it builds beside the purge.
#[test]
fn the_exclusive_lock_is_tried_once_and_a_refusal_leaves_the_lease_as_it_was() {
    let (_dir, paths) = state();
    let lease = CachesLease::take(&paths);
    assert_eq!(lease.report(), "shared");
    assert_eq!(lease.take_exclusive(), Ok(()));
    assert_eq!(lease.report(), "exclusive");
    assert!(!lease.have(), "a lease held exclusively is not had for use");
    assert_eq!(lease.take_exclusive(), Err(NotQuiet::AlreadyHeld), "twice is refused and changes nothing");
    assert_eq!(lease.report(), "exclusive");
    lease.release_exclusive();
    assert_eq!((lease.report(), lease.have()), ("shared", true), "the shared lock is back");
    let other = recto_platform::local::open_private_for_writing(&crate::caches_lease::lock_path(&paths), true).unwrap();
    assert!(other.try_lock().is_err(), "…and held: another descriptor can't have it exclusively");

    // Another process holds it shared: the try is refused, once, and the lease still holds its own shared lock.
    let (_dir, paths) = state();
    let (mine, theirs) = (CachesLease::take(&paths), CachesLease::take(&paths));
    assert_eq!(mine.take_exclusive(), Err(NotQuiet::OtherProcess));
    assert_eq!((mine.report(), mine.have()), ("shared", true), "refused, and back to the shared lock");
    assert_eq!(
        theirs.take_exclusive(),
        Err(NotQuiet::OtherProcess),
        "the refusal didn't drop the other's lock either"
    );
    drop(mine);
    assert_eq!(theirs.take_exclusive(), Ok(()), "once the other is gone the same lease gets it");
}

/// Failure: a lease that wasn't had (a removal in another process holds the lock) is taken exclusively all the same, or is left unable to be had again after a refused try.
#[test]
fn a_lease_that_is_not_had_is_refused_and_still_tried_again() {
    let (_dir, paths) = state();
    let other = another_process_holds(&paths);
    let lease = CachesLease::take(&paths);
    assert_eq!(lease.report(), "not_had");
    assert_eq!(lease.take_exclusive(), Err(NotQuiet::OtherProcess));
    assert_eq!(lease.report(), "not_had");
    other.unlock().unwrap();
    assert_eq!(lease.take_exclusive(), Ok(()), "with the other gone, a lease that was never had takes it");
    lease.release_exclusive();
    assert!(lease.have());
}

/// Failure: a gated lease (a removal's record was there at the take) holds no file, so it can't be quiesced for the removal that resumes; or it is quiesced while another
/// process holds the lock; or letting go clears the gate (that is 4d's), so the old file's text is built back before the removal finishes.
#[test]
fn a_gated_lease_opens_the_lock_and_goes_back_to_gated() {
    let (_dir, paths) = state();
    seed(&paths.root, Kind::Pending(1));
    let lease = CachesLease::take(&paths);
    assert_eq!(lease.report(), "gated");
    let other = another_process_holds(&paths);
    assert_eq!(lease.take_exclusive(), Err(NotQuiet::OtherProcess));
    assert_eq!(lease.report(), "gated");
    other.unlock().unwrap();
    assert_eq!(lease.take_exclusive(), Ok(()));
    assert_eq!(lease.report(), "exclusive");
    assert!(other.try_lock().is_err(), "held exclusively");
    lease.release_exclusive();
    assert_eq!(lease.report(), "gated", "the gate isn't cleared by a removal's quiet going");
    assert!(!lease.have());
    assert!(other.try_lock().is_ok(), "and a gated lease holds no lock again");
}

/// Failure: an unopened lease (no file) is quiesced as if it had one, so a removal proceeds on a process that never proved anything.
#[test]
fn an_unopened_lease_cannot_be_quiesced() {
    // The lock's name is a folder: it can't be opened to write.
    let (_dir, paths) = state();
    std::fs::create_dir(crate::caches_lease::lock_path(&paths)).unwrap();
    let lease = CachesLease::take(&paths);
    assert_eq!(lease.report(), "unopened");
    assert_eq!(lease.take_exclusive(), Err(NotQuiet::NoLease));
    assert_eq!(lease.report(), "unopened");
}

/// The production files (those that aren't a test's) under `dir`, as paths.
fn production_files(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a source folder") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_string();
        if path.is_dir() {
            if name != "tests" {
                production_files(&path, found);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
            found.push(path);
        }
    }
}

/// The places in a source text that call the lease's exclusive take or release.
fn calls_of_exclusive(text: &str) -> usize {
    text.lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with("//"))
        .filter(|line| line.contains(".take_exclusive(") || line.contains(".release_exclusive("))
        .count()
}

/// Failure: a second caller takes the lease exclusively (a command, a host, a purge) without the proof of quiet, so its own queues are shut out of the caches with no hold to say
/// so, and nothing gives it back; or the take is made without the holds that stop this process's writers. Only the production files `caches/quiet.rs` (one take, one release) call
/// them. The reader of the scan is checked on texts, and on the file that has the two calls.
#[test]
fn a_lease_is_taken_exclusively_only_by_the_quiet() {
    assert_eq!(
        calls_of_exclusive("lease.take_exclusive()?;\nheld.lease.release_exclusive();\n// lease.take_exclusive()\n"),
        2
    );
    assert_eq!(calls_of_exclusive("let x = lease.have();\n"), 0);
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    production_files(&src, &mut files);
    assert!(files.len() > 50, "read only {} files", files.len());
    let mut callers = Vec::new();
    for file in &files {
        let calls = calls_of_exclusive(&std::fs::read_to_string(file).expect("a source file"));
        if calls > 0 {
            callers.push((file.strip_prefix(&src).unwrap().to_string_lossy().into_owned(), calls));
        }
    }
    assert_eq!(
        callers,
        vec![("removal_store/caches/quiet.rs".to_string(), 2)],
        "who calls the lease's exclusive take and release"
    );
}
