//! The caches lock: shared by every holder, never waited for, never had behind a removal's record, and let go however the descriptor is copied.

use super::{CachesLease, another_process_holds, lock_path, state};
use crate::removal_store::barrier::fixture::{Kind, seed};
use crate::state::StatePaths;
use recto_platform::local;

/// Whether an exclusive lock on the file can be had right now, by a descriptor of its own, which lets go again.
fn exclusive_is_free(paths: &StatePaths) -> bool {
    let file = local::open_private_for_writing(&lock_path(paths), true).unwrap();
    let free = file.try_lock().is_ok();
    let _ = file.unlock();
    free
}

/// Failure: `take` locks exclusively, so a second process using the caches (an app and a `recto serve`) starts on hold; or a lease that wasn't had waits for the
/// lock, or is never tried again, so a process that started during a removal's lock is on hold for its whole life; or the lock, once had, is taken without a look at
/// the gate, so a removal that wrote its record and let go partway lets a lease in to build from the old file.
#[test]
fn the_caches_lease_is_shared_and_waits_for_no_one() {
    let (_dir, paths) = state();
    let (first, second) = (CachesLease::take(&paths), CachesLease::take(&paths));
    assert!(first.have() && second.have(), "two holders share it");
    assert!(!exclusive_is_free(&paths), "while they live, another process can't have it exclusively");
    drop((first, second));
    assert!(exclusive_is_free(&paths), "and when they are gone it can");

    let other = another_process_holds(&paths);
    let late = CachesLease::take(&paths);
    assert!(!late.have(), "a lock held exclusively is not had, and nobody waited for it");
    assert!(!late.have(), "and the answer is the same the second time");
    other.unlock().unwrap();
    assert!(late.have(), "tried again on the same descriptor, it is had once the lock is let go");
    assert!(!exclusive_is_free(&paths), "and it is held now");

    // A removal that held the lock exclusively wrote its record and let go partway: the lock is then had, but not by a lease that never looked at the record.
    let (_dir, paths) = state();
    let other = another_process_holds(&paths);
    let late = CachesLease::take(&paths);
    assert!(!late.have());
    seed(&paths.root, Kind::Pending(1));
    other.unlock().unwrap();
    assert!(
        !late.have(),
        "the lock was let go with a removal's record there, and the lease took it and built from the old file"
    );
    assert!(exclusive_is_free(&paths), "a gated lease holds no lock");
}

/// Failure: a removal's record in the state folder at the take (in whatever shape, a damaged one as much as a good one) doesn't keep the lease from being had,
/// so the sweep and the builds run and bring back the text the removal is about to take away; or a gated lease holds the lock, so a removal that resumes
/// can't have it; or the gate is looked at again at every use, a disk read where one look was meant.
#[test]
fn a_removals_record_at_the_take_keeps_the_lease_from_being_had() {
    for kind in [Kind::Pending(1), Kind::Garbage, Kind::TooNew, Kind::FolderIsFile] {
        let (_dir, paths) = state();
        seed(&paths.root, kind);
        let lease = CachesLease::take(&paths);
        assert!(!lease.have(), "{kind:?}");
        assert!(exclusive_is_free(&paths), "{kind:?}: a gated lease holds nothing");
        let record = paths.root.join("removal");
        if record.is_dir() {
            std::fs::remove_dir_all(&record).unwrap();
        } else {
            std::fs::remove_file(&record).unwrap();
        }
        assert!(!lease.have(), "{kind:?}: one look, kept, so the record going doesn't give the lease");
    }
    let (_dir, paths) = state();
    seed(&paths.root, Kind::LedgerOnly);
    assert!(CachesLease::take(&paths).have(), "the ledger alone is no record");
}

/// Failure: the drop closes the descriptor without unlocking it, so a child being started, which holds a copy of every descriptor until its exec, keeps the
/// lock for as long as that takes and a removal on the same state finds it held.
#[test]
fn a_dropped_lease_lets_the_lock_go_while_a_copy_of_its_descriptor_is_open() {
    let (_dir, paths) = state();
    let lease = CachesLease::take(&paths);
    assert!(lease.have());
    // What a child being started holds: a copy of the open description, kept past the drop. Taken from the lock's own file as the lease holds it.
    let copy = match &*lease.state.lock().unwrap() {
        super::State::Shared(file) => file.try_clone().unwrap(),
        _ => panic!("the lease is had, so it holds its file"),
    };
    drop(lease);
    assert!(
        exclusive_is_free(&paths),
        "the lock went with the drop, though a copy of the descriptor is still open"
    );
    drop(copy);
}

/// `recto local` and `recto session` run one command in a throwaway session on a test state folder, through `run_here`, as an agent at Full.
fn run(
    session: &mut recto_session::Session<recto_agent::DrawableLoader>,
    paths: &StatePaths,
    command: recto_agent::Command,
) -> Result<serde_json::Value, recto_agent::AgentError> {
    let mut log = crate::log::ActivityLog::new(paths);
    crate::local::run_here(session, paths, &mut log, &command)
}

/// Failure: `recto local index clear` deletes the state folder's corpora from a process that holds no lock and no count, while a removal holds the caches in
/// another process or has its record in the state folder, so the purge finds the folders gone, or the clear races it. Refused, for a tab and for `--all`, with
/// `REMOVAL_BUSY` and `BUSY`; the corpus is still there; a read of it (`index status`) opens nothing. A refused command holds no lock to leak (a lease that isn't had
/// has none), so what holds the lock past a command's end is checked where one has it: after the read that finds the corpus, and after the clear that succeeds.
#[test]
fn recto_local_index_clear_during_a_removal_clears_nothing() {
    use recto_agent::commands::{tabs::Open, text::IndexClear};
    use recto_agent::{Code, Command, TabRef, exit};
    let (dir, paths) = state();
    crate::levels::store(&paths, recto_agent::Level::Full).unwrap();
    let pdf = dir.join("mine.pdf");
    std::fs::write(&pdf, recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&["words"]))])).unwrap();
    let key = recto_index::corpus::CorpusKey::of_file(&pdf).unwrap();
    let find_key = recto_platform::find_key::FindKey::from_state_file(&paths.root.join("find.key")).unwrap();
    recto_platform::local::ensure_private_dir(&paths.corpus).unwrap();
    recto_index::corpus::build_text_corpus(&find_key, &paths.corpus, (key, Some(&pdf)), &[Some("words".to_string())]).unwrap();
    let folder = paths.corpus.join(key.hex());
    assert!(folder.exists(), "the corpus is built");
    let mut session = recto_session::Session::new(recto_agent::DrawableLoader);
    run(&mut session, &paths, Command::from(Open { path: pdf, page: None })).unwrap();
    let clear = |all: bool, session: &mut _| run(session, &paths, Command::from(IndexClear { tab: TabRef::Active, all }));

    // Another process holds the lock exclusively, as a removal does.
    let other = another_process_holds(&paths);
    let status = |session: &mut _| run(session, &paths, Command::from(recto_agent::commands::text::IndexStatus { tab: TabRef::Active })).unwrap();
    // A read of the corpus is a use of the caches too (it writes `app/used`): with the lock held it opens nothing, and with it free the same read finds the corpus.
    assert_eq!(
        status(&mut session)["files"][0]["state"],
        "refused",
        "a read opened a corpus with the lock held by another process"
    );
    other.unlock().unwrap();
    assert_eq!(status(&mut session)["files"][0]["state"], "ready", "the same read, with the lock free");
    other.try_lock().expect("the read held nothing past its end");
    for all in [false, true] {
        let error = clear(all, &mut session).unwrap_err();
        assert_eq!((error.code, error.exit), (Code::REMOVAL_BUSY, exit::BUSY), "held, all: {all}");
        assert!(folder.exists(), "the corpus was cleared with the lock held (all: {all})");
    }
    other.unlock().unwrap();
    drop(other);

    // A removal's record in the state folder.
    seed(&paths.root, Kind::Pending(1));
    for all in [false, true] {
        let error = clear(all, &mut session).unwrap_err();
        assert_eq!((error.code, error.exit), (Code::REMOVAL_BUSY, exit::BUSY), "record, all: {all}");
        assert!(folder.exists(), "the corpus was cleared with a record there (all: {all})");
    }
    std::fs::remove_dir_all(paths.root.join("removal")).unwrap();

    // Neither: the clear is done, and the lock is let go at its end.
    clear(true, &mut session).expect("cleared");
    assert!(!folder.exists(), "the clear didn't clear");
    assert!(exclusive_is_free(&paths), "the clear held the lock past its end");
}

/// Failure: a FIFO planted at the lock's name makes the take wait for a reader in `open` (a launch that never ends, with nothing on screen to say why), or is taken
/// for the lock, or leaves `qa state` saying nothing. The take answers at once with `unopened`, and the planted file is as it was. The take runs on a thread under a
/// hang guard, so a lease that waits fails here instead of hanging the run.
#[test]
fn a_pipe_at_the_locks_name_is_refused_at_once() {
    use std::os::unix::fs::FileTypeExt;
    let (_dir, paths) = state();
    let made = std::process::Command::new("mkfifo").arg(lock_path(&paths)).status().expect("mkfifo");
    assert!(made.success(), "a pipe at the lock's name");
    let (sender, receiver) = std::sync::mpsc::channel();
    let at = paths.clone();
    std::thread::spawn(move || {
        let lease = CachesLease::take(&at);
        let _ = sender.send((lease.report(), lease.have()));
    });
    let answer = receiver
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the take waited on a pipe at the lock's name");
    assert_eq!(answer, ("unopened", false));
    assert!(
        std::fs::symlink_metadata(lock_path(&paths)).unwrap().file_type().is_fifo(),
        "the planted pipe was left alone"
    );
}

/// Failure: with a reader on the pipe the lease's open **succeeds** (a write-only open of a pipe with a reader doesn't wait or fail), so only what follows keeps a pipe from being
/// taken for the lock: the take then reads `shared` for a pipe, which says nothing about any other process. Opened with a reader first, so the open can't be what refuses it:
/// `unopened`, at once. **What refuses it here is `flock`, which a pipe doesn't take on this OS; the plain-file check after the open is defence in depth with no seed that fails
/// this test** (`docs/design/removal.md`, "Step 4b-2b as built").
#[test]
fn a_pipe_with_a_reader_is_refused_at_once() {
    use std::os::unix::fs::OpenOptionsExt;
    let (_dir, paths) = state();
    let made = std::process::Command::new("mkfifo").arg(lock_path(&paths)).status().expect("mkfifo");
    assert!(made.success(), "a pipe at the lock's name");
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(lock_path(&paths))
        .expect("a reader on the pipe");
    let (sender, receiver) = std::sync::mpsc::channel();
    let at = paths.clone();
    std::thread::spawn(move || {
        let lease = CachesLease::take(&at);
        let _ = sender.send((lease.report(), lease.have()));
    });
    let answer = receiver
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the take waited on a pipe with a reader");
    assert_eq!(answer, ("unopened", false), "a pipe was taken for the lock");
    drop(reader);
}

/// Failure: a lease gated at the launch, or by a quiet's drop while the record was still there, stays gated for the process's life after the removal has
/// ended (no index, no contents text until a relaunch); or `look_again` gives the lease over a record that is still there, does nothing, holds a lock while
/// gated, opens a descriptor each time it is asked once the lease is had, or waits on a lock another process holds.
#[test]
fn a_gated_lease_is_had_again_once_the_record_is_gone() {
    let (_dir, paths) = state();
    seed(&paths.root, Kind::Pending(1));
    let lease = CachesLease::take(&paths);
    assert_eq!((lease.report(), lease.have()), ("gated", false));

    lease.look_again();
    assert_eq!((lease.report(), lease.have()), ("gated", false), "the record is still there");
    assert!(exclusive_is_free(&paths), "and a gated lease holds nothing");

    std::fs::remove_file(paths.root.join("removal").join("pending.v1")).unwrap();
    lease.look_again();
    assert_eq!(lease.report(), "shared");
    assert!(lease.have());
    assert!(!exclusive_is_free(&paths), "had again, it holds the shared lock");

    let before = recto_platform::open_handle_count().expect("this system counts handles");
    lease.look_again();
    assert_eq!(
        (lease.report(), recto_platform::open_handle_count()),
        ("shared", Some(before)),
        "a lease that is had is left as it is"
    );

    // Another process holds the lock when the record goes: not had yet, and had once it lets go. Nothing waited.
    let (_dir, paths) = state();
    seed(&paths.root, Kind::Pending(1));
    let lease = CachesLease::take(&paths);
    assert_eq!(lease.report(), "gated");
    let other = another_process_holds(&paths);
    std::fs::remove_file(paths.root.join("removal").join("pending.v1")).unwrap();
    lease.look_again();
    assert_eq!(lease.report(), "not_had");
    assert!(!lease.have());
    other.unlock().unwrap();
    assert!(lease.have());
}

/// Failure: `look_again` reaches a lease a removal's quiet holds exclusively (from `Shared`, or from `Gated`), re-opens the file and takes it for the
/// shared lock, so the quiet's lock goes with the dropped descriptor while the removal is still purging.
#[test]
fn look_again_leaves_a_lease_the_quiet_holds_alone() {
    for gated in [false, true] {
        let (_dir, paths) = state();
        if gated {
            seed(&paths.root, Kind::Pending(1));
        }
        let lease = CachesLease::take(&paths);
        assert_eq!(lease.report(), if gated { "gated" } else { "shared" });
        lease.take_exclusive().expect("the quiet's exclusive lock");
        assert!(!exclusive_is_free(&paths));
        lease.look_again();
        assert_eq!(lease.report(), "exclusive", "gated: {gated}");
        assert!(!exclusive_is_free(&paths), "gated: {gated}: the quiet's lock is still held");
        lease.release_exclusive();
        assert_eq!(
            lease.report(),
            if gated { "gated" } else { "shared" },
            "gated: {gated}: released as the quiet would"
        );
    }
}
