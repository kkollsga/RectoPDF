//! The key store on this Mac's disk, in process, on temp folders: each test names the failure it catches.

use super::*;
use recto_testpdf::TempDir;
use std::time::Duration;

fn temp() -> TempDir {
    TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-dockeys-")
}

fn paths(dir: &TempDir) -> StatePaths {
    StatePaths::overridden(dir.path()).unwrap()
}

fn lasting(dir: &TempDir) -> FindKey {
    FindKey::from_state_file(&dir.path().join("find.key")).unwrap()
}

fn doc(byte: u8) -> Doc {
    Doc {
        path: [byte; 16],
        dev: 1,
        ino: u64::from(byte),
    }
}

const TODAY: u32 = 20_000;

fn key_of(store: &DocKeys, wrap: &FindKey, doc: &Doc) -> Option<[u8; 32]> {
    store.read(wrap, doc, |_, key| *key)
}

/// Failure: a process keeps opening a document's speed copies with a key another process forgot (the forgetting is how a document is removed), because it trusts what it read earlier.
#[test]
fn a_second_store_stops_using_a_key_the_first_forgot() {
    let dir = temp();
    let (a, b, wrap) = (DocKeys::new(&paths(&dir)), DocKeys::new(&paths(&dir)), lasting(&dir));
    a.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    assert!(key_of(&b, &wrap, &doc(1)).is_some());
    assert_eq!(a.forget(&wrap, &doc(1)), Ok(1));
    assert!(key_of(&b, &wrap, &doc(1)).is_none(), "B's very next read sees the forget");
}

/// Failure: a write made from a process's older table (its cache, which the stat check would have refreshed) brings back a key another process forgot in between, so a removed document's copies open again. B's write is called directly, with B's cache stale, so only the re-read under the lock can keep X gone.
#[test]
fn a_forget_and_a_make_at_once_never_bring_a_forgotten_key_back() {
    let dir = temp();
    let (a, b, wrap) = (DocKeys::new(&paths(&dir)), DocKeys::new(&paths(&dir)), lasting(&dir));
    a.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    assert!(key_of(&a, &wrap, &doc(1)).is_some() && key_of(&b, &wrap, &doc(1)).is_some(), "both hold X");
    assert_eq!(a.forget(&wrap, &doc(1)), Ok(1));
    assert!(b.state().table.with_key(&doc(1), |_, _| ()).is_some(), "B's cache still holds X");
    b.write(&wrap, |table| table.make(&doc(2), TODAY, &LIMITS).map(|_| ())).ok().unwrap();
    let fresh = DocKeys::new(&paths(&dir));
    assert!(key_of(&fresh, &wrap, &doc(2)).is_some());
    assert!(key_of(&fresh, &wrap, &doc(1)).is_none(), "X stays forgotten");
}

/// Failure: a write that couldn't take the lock in time changes the file anyway, or waits past its patience: two processes then write over each other.
#[test]
fn a_write_past_its_patience_changes_nothing() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let store = DocKeys::new(&paths).with_patience(Duration::ZERO);
    store.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    let before = std::fs::read(paths.doc_keys()).unwrap();
    let held = local::open_private_lock_file(&paths.doc_keys().with_file_name("document-keys.lock")).unwrap();
    held.try_lock().unwrap();
    assert_eq!(store.forget(&wrap, &doc(1)), Err(Unforgotten::Busy));
    assert_eq!(store.make(&wrap, &doc(2), TODAY, |_, _| ()), Err(Unmade::Busy));
    assert_eq!(std::fs::read(paths.doc_keys()).unwrap(), before);
    drop(held);
    assert_eq!(store.forget(&wrap, &doc(1)), Ok(1), "the lock is the only thing that was in the way");
}

/// Failure: a key that doesn't last (in memory, or only for now) writes or removes the file the lasting key's keys are in, so what an earlier run sealed can't be opened, or a folder is made on a machine that keeps nothing.
#[test]
fn a_key_that_does_not_last_never_touches_the_file() {
    // (a) A key for this run alone: it works, and leaves no folder.
    let dir = temp();
    let paths_a = paths(&dir);
    let wrap = FindKey::in_memory().unwrap();
    let store = DocKeys::new(&paths_a);
    let key = store.make(&wrap, &doc(1), TODAY, |_, key| *key).unwrap();
    assert_eq!(key_of(&store, &wrap, &doc(1)), Some(key));
    assert_eq!(store.forget(&wrap, &doc(1)), Ok(1));
    assert!(key_of(&store, &wrap, &doc(1)).is_none());
    assert!(!paths_a.doc_keys().parent().unwrap().exists());
    // (b) The lasting key is out of reach for now: memory only, and the file is as it was.
    let dir = temp();
    let paths_b = paths(&dir);
    let lasting_wrap = lasting(&dir);
    DocKeys::new(&paths_b).make(&lasting_wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    let before = std::fs::read(paths_b.doc_keys()).unwrap();
    let wrap = FindKey::in_memory_for_now().unwrap();
    let store = DocKeys::new(&paths_b);
    store.make(&wrap, &doc(2), TODAY, |_, _| ()).unwrap();
    assert!(key_of(&store, &wrap, &doc(2)).is_some());
    assert!(key_of(&store, &wrap, &doc(1)).is_none(), "the file's keys aren't this key's to read");
    assert_eq!(store.forget(&wrap, &doc(2)), Err(Unforgotten::OutOfReach));
    assert!(key_of(&store, &wrap, &doc(2)).is_none(), "what memory held is forgotten");
    assert_eq!(store.forget(&wrap, &doc(1)), Err(Unforgotten::OutOfReach));
    assert_eq!(store.expire(&wrap, TODAY + 1_000), Err(Unforgotten::OutOfReach));
    assert_eq!(std::fs::read(paths_b.doc_keys()).unwrap(), before);
}

/// Failure: a file that doesn't read (damaged, or another program's) stops a document from ever getting a key, or is kept as it is.
#[test]
fn an_unreadable_file_reads_as_empty_and_is_replaced_at_the_next_write() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    local::ensure_private_dir(paths.doc_keys().parent().unwrap()).unwrap();
    local::write_private_file_durably(&paths.doc_keys(), b"not a key file").unwrap();
    let store = DocKeys::new(&paths);
    assert!(key_of(&store, &wrap, &doc(1)).is_none());
    assert_eq!(store.unread(), Some(Unread::NotOurs), "and it says why");
    store.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    assert_eq!(store.unread(), None);
    assert!(key_of(&DocKeys::new(&paths), &wrap, &doc(1)).is_some());
}

/// Failure: a key bound to one corpus (the helper's) makes, forgets or reads a document's key, or makes the folder.
#[test]
fn a_bound_key_reaches_nothing_on_the_disk() {
    let dir = temp();
    let paths = paths(&dir);
    let session = lasting(&dir);
    let wrap = FindKey::bound(&[9; 32], session.source(), [3; 32], None);
    let store = DocKeys::new(&paths);
    assert!(key_of(&store, &wrap, &doc(1)).is_none());
    assert_eq!(store.make(&wrap, &doc(1), TODAY, |_, _| ()), Err(Unmade::NotASessionKey));
    assert_eq!(store.forget(&wrap, &doc(1)), Err(Unforgotten::NotASessionKey));
    assert_eq!(store.expire(&wrap, TODAY), Err(Unforgotten::NotASessionKey));
    assert_eq!(
        store.holds(&wrap, KeyId([0; 16])),
        None,
        "a bound key was told a key is not held, which a sweep reads as delete"
    );
    assert!(!paths.doc_keys().parent().unwrap().exists());
}

/// Failure: a key made is not the one read again, or an expiry leaves a key older than the limit, or what is read isn't what a fresh store reads.
#[test]
fn a_made_key_is_the_one_read_and_expires_after_its_age() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let store = DocKeys::new(&paths);
    let (id, key) = store.make(&wrap, &doc(1), TODAY, |id, key| (id, *key)).unwrap();
    assert_eq!(
        store.make(&wrap, &doc(1), TODAY + 5, |id, _| id),
        Ok(id),
        "a document that has a key gets the same one"
    );
    let fresh = DocKeys::new(&paths);
    assert_eq!(key_of(&fresh, &wrap, &doc(1)), Some(key));
    assert_eq!(fresh.holds(&wrap, id), Some(true));
    // The second make, five days on, was a use of the key: it is 90 days from then.
    assert_eq!(fresh.expire(&wrap, TODAY + 95), Ok(0));
    assert_eq!(fresh.expire(&wrap, TODAY + 96), Ok(1));
    assert_eq!(DocKeys::new(&paths).holds(&wrap, id), Some(false));
}

fn input_output_error(_: &std::path::Path, _: u64) -> std::io::Result<Option<Vec<u8>>> {
    Err(std::io::Error::other("a drive that failed to read"))
}

/// Failure: a read that fails for a reason that says nothing about the file (no descriptors left, a failing drive) is taken as an empty file, and the next write replaces the file with one that holds only the new key, so every other document's key is gone for good.
#[test]
fn a_read_that_fails_is_not_an_empty_file() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let maker = DocKeys::new(&paths);
    maker.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    maker.make(&wrap, &doc(2), TODAY, |_, _| ()).unwrap();
    let before = std::fs::read(paths.doc_keys()).unwrap();
    let failing = DocKeys::new(&paths).with_reader(input_output_error);
    assert!(key_of(&failing, &wrap, &doc(1)).is_none());
    assert!(matches!(
        failing.make(&wrap, &doc(3), TODAY, |_, _| ()),
        Err(Unmade::Disk(std::io::ErrorKind::Other))
    ));
    assert!(matches!(failing.forget(&wrap, &doc(1)), Ok(0) | Err(Unforgotten::Disk(_))));
    assert_eq!(std::fs::read(paths.doc_keys()).unwrap(), before, "nothing was written over it");
    let fresh = DocKeys::new(&paths);
    assert!(key_of(&fresh, &wrap, &doc(1)).is_some() && key_of(&fresh, &wrap, &doc(2)).is_some());
}

/// Failure: a file that moved or was saved over gets a second key from the store (it found the key and wrote nothing, so the other name was never learnt), and what was sealed under the first is lost at the next rename.
#[test]
fn a_moved_or_saved_over_document_keeps_its_key_across_stores() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let store = DocKeys::new(&paths);
    let first = Doc {
        path: [1; 16],
        dev: 1,
        ino: 100,
    };
    let (id, key) = store.make(&wrap, &first, TODAY, |id, key| (id, *key)).unwrap();
    // Moved: the same file under another path. Then saved over: that path under a new inode.
    let moved = Doc {
        path: [2; 16],
        dev: 1,
        ino: 100,
    };
    assert_eq!(store.make(&wrap, &moved, TODAY, |id, _| id), Ok(id));
    let saved = Doc {
        path: [2; 16],
        dev: 1,
        ino: 101,
    };
    assert_eq!(store.make(&wrap, &saved, TODAY, |id, _| id), Ok(id));
    let fresh = DocKeys::new(&paths);
    // Found by the new inode alone, by the new path alone, and not under the first name at all.
    assert_eq!(
        key_of(
            &fresh,
            &wrap,
            &Doc {
                path: [9; 16],
                dev: 1,
                ino: 101
            }
        ),
        Some(key)
    );
    assert_eq!(key_of(&fresh, &wrap, &Doc { path: [2; 16], dev: 1, ino: 0 }), Some(key));
    assert!(key_of(&fresh, &wrap, &first).is_none());
}

/// Failure: the temporary file a write that was killed left behind stays for ever, in a folder nobody looks at, holding the keys it was about to replace the file with.
#[test]
fn a_write_clears_the_temporary_files_a_killed_one_left() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let store = DocKeys::new(&paths);
    store.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    let left = paths.doc_keys().with_file_name("document-keys.tmp123");
    let other = paths.doc_keys().with_file_name("kept-by-name.tmp123");
    std::fs::write(&left, b"half a file").unwrap();
    std::fs::write(&other, b"not ours to remove").unwrap();
    store.make(&wrap, &doc(2), TODAY, |_, _| ()).unwrap();
    assert!(!left.exists(), "the leftover is gone");
    assert!(other.exists(), "only this file's own temporary names go");
}

/// Failure: a link planted at the key folder's name is followed on a read, so a key file somewhere else is believed, or one planted there is used.
#[test]
fn a_link_at_the_key_folder_reads_as_no_key() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    DocKeys::new(&paths).make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    let folder = paths.doc_keys().parent().unwrap().to_path_buf();
    let moved = dir.path().join("elsewhere");
    std::fs::rename(&folder, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &folder).unwrap();
    let store = DocKeys::new(&paths);
    assert!(key_of(&store, &wrap, &doc(1)).is_none());
    assert!(
        matches!(store.make(&wrap, &doc(2), TODAY, |_, _| ()), Err(Unmade::Disk(_))),
        "and nothing is written through it"
    );
}

/// Failure (simple removal S4: a read on a path a person waits on, Find's, sat behind a write's wait for the file lock, which can be 250 ms and more): a `make` waiting for the file lock holds the store's mutex, so another document's `read` waits for it. No timing assertion: the store has a patience of 10 s, the lock is held by this test until the read has returned, and the make then goes through. With the write under the mutex the read blocks until the make gives up, so the make says `Busy` and this fails at its result, 10 s later (only the failing case pays).
#[test]
fn a_read_doesnt_wait_for_a_write_that_waits_for_the_lock() {
    let dir = temp();
    let wrap = lasting(&dir);
    let (told, waiting) = std::sync::mpsc::channel();
    let told = std::sync::Mutex::new(told);
    let store = std::sync::Arc::new(DocKeys::new(&paths(&dir)).with_patience(Duration::from_secs(10)).with_waiting_hook(move || {
        let _ = told.lock().unwrap().send(());
    }));
    store.make(&wrap, &doc(9), TODAY, |_, _| ()).unwrap();
    waiting.try_recv().expect_err("a make that didn't wait told the hook");
    let held = local::open_private_lock_file(&store.lock).unwrap();
    held.try_lock().unwrap();
    let maker = {
        let (store, wrap) = (store.clone(), lasting(&dir));
        std::thread::spawn(move || store.make(&wrap, &doc(1), TODAY, |_, _| ()))
    };
    waiting.recv_timeout(Duration::from_secs(10)).expect("the make never waited for the lock");
    assert!(key_of(&store, &wrap, &doc(9)).is_some(), "a read of another document found nothing");
    drop(held);
    assert_eq!(maker.join().unwrap(), Ok(()), "the make didn't go through once the lock was free");
    assert!(key_of(&store, &wrap, &doc(1)).is_some());
}

/// Failure: the store beside a corpus root isn't the store `StatePaths` names, so two parts of the app keep two files of keys.
#[test]
fn beside_a_corpus_root_is_where_the_state_paths_say() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    DocKeys::new(&paths).make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    assert!(paths.doc_keys().is_file());
    assert!(key_of(&DocKeys::beside(&paths.corpus), &wrap, &doc(1)).is_some());
    assert_eq!(crate::state::doc_keys_beside(&paths.corpus), paths.doc_keys());
}

/// Failure (simple removal S4 review): a key forgotten by another process between a `make`'s write and its read-back is reported as the OS having no randomness, which tells the caller nothing it can act on. The hook runs a second store's forget at exactly that moment.
#[test]
fn a_key_forgotten_before_it_is_read_back_says_so() {
    let dir = temp();
    let wrap = lasting(&dir);
    let other = DocKeys::new(&paths(&dir));
    let forgetter = lasting(&dir);
    let store = DocKeys::new(&paths(&dir)).with_written_hook(move || {
        other.forget(&forgetter, &doc(1)).unwrap();
    });
    assert_eq!(store.make(&wrap, &doc(1), TODAY, |_, _| ()), Err(Unmade::Forgotten));
    // Only that document is affected: another is made and read as usual.
    assert_eq!(store.make(&wrap, &doc(2), TODAY, |_, _| ()), Ok(()));
}

/// Failure (review round 1, item 3): a key's age is when it was made and not when it was last used, so a document read every week loses its key, and its text, 90 days after the first build. A build that seals under it, and a read that finds it older than 30 days, say it was used today, so it expires 90 days after its last use; a read of a key used this month writes nothing.
#[test]
fn a_key_expires_ninety_days_after_its_last_use() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let store = DocKeys::new(&paths);
    let today = today();
    let (id, _) = store.make(&wrap, &doc(1), today - 100, |id, key| (id, *key)).unwrap();
    // A build, 60 days after it was made.
    assert_eq!(store.make(&wrap, &doc(1), today - 40, |id, _| id), Ok(id));
    assert_eq!(
        DocKeys::new(&paths).expire(&wrap, today + 49),
        Ok(0),
        "a build that sealed under the key was not a use of it"
    );
    // A read 10 days on writes nothing, and one 31 days on does.
    let before = std::fs::read(paths.doc_keys()).unwrap();
    store.use_again_if_old(&wrap, &doc(1), today - 30);
    assert_eq!(
        std::fs::read(paths.doc_keys()).unwrap(),
        before,
        "a read of a key used this month wrote the file"
    );
    store.use_again_if_old(&wrap, &doc(1), today);
    assert_eq!(
        DocKeys::new(&paths).expire(&wrap, today + 90),
        Ok(0),
        "a read that found the key old didn't say it was used"
    );
    assert_eq!(DocKeys::new(&paths).expire(&wrap, today + 91), Ok(1));
    assert_eq!(DocKeys::new(&paths).holds(&wrap, id), Some(false));
}

/// Failure (review round 1, item 3): the path that every search reads a key by never says it was used, so only builds keep a key alive.
#[test]
fn a_read_by_path_uses_an_old_key_again() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let file = dir.join("doc.pdf");
    std::fs::write(&file, b"a document").unwrap();
    let store = DocKeys::new(&paths);
    let today = today();
    store.make(&wrap, &crate::doc_keys::doc_of(&file).unwrap(), today - 40, |_, _| ()).unwrap();
    assert!(store.key_of(&wrap, &file).is_some());
    assert_eq!(
        DocKeys::new(&paths).expire(&wrap, today + 90),
        Ok(0),
        "a read of a key made 40 days ago left it as old"
    );
}

/// Failure (review round 1, item 7): a look at the key file that failed (a failing drive) reads as an empty table, so `holds` says no key is held and the sweep removes every corpus there is. It says nothing then, and a bound key is told nothing either.
#[test]
fn a_failed_look_holds_everything() {
    let dir = temp();
    let paths = paths(&dir);
    let wrap = lasting(&dir);
    let maker = DocKeys::new(&paths);
    let (id, _) = maker.make(&wrap, &doc(1), TODAY, |id, key| (id, *key)).unwrap();
    assert_eq!(DocKeys::new(&paths).holds(&wrap, id), Some(true));
    let failing = DocKeys::new(&paths).with_reader(input_output_error);
    assert_eq!(failing.holds(&wrap, id), None, "a file that couldn't be read said its keys weren't held");
    assert_eq!(failing.holds(&wrap, KeyId([9; 16])), None);
}
