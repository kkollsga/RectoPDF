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

/// Failure: a write from a process's older table brings back a key another process forgot in between, so a removed document's copies open again.
#[test]
fn a_forget_and_a_make_at_once_never_bring_a_forgotten_key_back() {
    let dir = temp();
    let (a, b, wrap) = (DocKeys::new(&paths(&dir)), DocKeys::new(&paths(&dir)), lasting(&dir));
    a.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    assert!(key_of(&a, &wrap, &doc(1)).is_some() && key_of(&b, &wrap, &doc(1)).is_some(), "both hold X");
    assert_eq!(a.forget(&wrap, &doc(1)), Ok(1));
    b.make(&wrap, &doc(2), TODAY, |_, _| ()).unwrap();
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
    store.make(&wrap, &doc(1), TODAY, |_, _| ()).unwrap();
    assert!(key_of(&DocKeys::new(&paths), &wrap, &doc(1)).is_some());
}

/// Failure: a key bound to one corpus (the helper's) makes, forgets or reads a document's key, or makes the folder.
#[test]
fn a_bound_key_reaches_nothing_on_the_disk() {
    let dir = temp();
    let paths = paths(&dir);
    let session = lasting(&dir);
    let wrap = FindKey::bound(&[9; 32], session.source(), [3; 32]);
    let store = DocKeys::new(&paths);
    assert!(key_of(&store, &wrap, &doc(1)).is_none());
    assert_eq!(store.make(&wrap, &doc(1), TODAY, |_, _| ()), Err(Unmade::NotASessionKey));
    assert_eq!(store.forget(&wrap, &doc(1)), Err(Unforgotten::NotASessionKey));
    assert_eq!(store.expire(&wrap, TODAY), Err(Unforgotten::NotASessionKey));
    assert!(!store.holds(&wrap, KeyId([0; 16])));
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
    assert!(fresh.holds(&wrap, id));
    assert_eq!(fresh.expire(&wrap, TODAY + 90), Ok(0));
    assert_eq!(fresh.expire(&wrap, TODAY + 91), Ok(1));
    assert!(!DocKeys::new(&paths).holds(&wrap, id));
}
