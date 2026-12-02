//! The page text under each document's own key (the simpler removal, S4b), through a real [`Indexer`] with a stand-in for the helper that builds in this process with the key it is given.

use super::*;
use crate::doc_keys::DocKeys;
use recto_index::seal::{CorpusSeal, Owner};

/// One page, as the helper would have fed.
struct OnePage;

impl corpus::PageFeed for OnePage {
    fn page_count(&mut self) -> Result<u32, corpus::FeedError> {
        Ok(1)
    }
    fn read(&mut self, _page: u32) -> Result<corpus::FedPage, corpus::FeedError> {
        Ok(corpus::FedPage {
            chars: "A page of text".chars().map(|c| recto_proto::CharRecord::new(c as u32, 0)).collect(),
            boxes: Vec::new(),
            hidden_checked: true,
            frame: None,
        })
    }
    fn still_the_same_file(&mut self) -> bool {
        true
    }
}

/// Builds in this process under the key it is handed, which is what the helper does.
struct BuildsHere;

impl Runner for BuildsHere {
    fn run(&self, job: &IndexJob, root: &Path, find_key: &FindKey, _started: &mut dyn FnMut(Box<dyn Any + Send>)) -> Value {
        match corpus::build(find_key, root, job.key, &mut OnePage, &corpus::DocMeta::default(), &BuildLimits::default()) {
            Ok(_) => json!({ "state": "ready" }),
            Err(_) => json!({ "state": "failed", "code": "build_failed" }),
        }
    }
}

struct World {
    temp: recto_testpdf::TempDir,
    root: PathBuf,
}

impl World {
    fn new() -> Self {
        let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-doc-keys-index-");
        recto_platform::local::ensure_private_dir(&temp).unwrap();
        let root = temp.join("corpus.noindex");
        Self { temp, root }
    }

    /// A session on the folder's lasting key, as a later session on the same folder is.
    fn indexer(&self) -> Indexer {
        self.indexer_running(Box::new(BuildsHere))
    }

    fn indexer_running(&self, runner: Box<dyn Runner>) -> Indexer {
        Indexer::with_limits(
            &self.root,
            runner,
            BuildLimits::default(),
            Plan::StateFile(self.temp.join("find.key")),
            crate::caches_lease::CachesLease::assumed_for_tests(),
        )
    }

    /// A file of its own, in a folder of its own, with this name.
    fn file(&self, folder: &str, name: &str, content: &str) -> (PathBuf, CorpusKey) {
        let dir = self.temp.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        let key = CorpusKey::of_file(&path).unwrap();
        (path, key)
    }

    fn built(&self, indexer: &Indexer, path: &Path, key: CorpusKey) {
        indexer.ask(IndexJob { path: path.to_path_buf(), key });
        idle(indexer);
        assert_eq!(indexer.job(key), JobState::Idle, "the build didn't end");
    }

    fn owner(&self, key: CorpusKey) -> Option<Owner> {
        CorpusSeal::owner(&std::fs::read(corpus::CorpusPaths::new(&self.root, key).app.join("seal.bin")).ok()?)
    }
}

/// Waits for the indexer's thread to have ended, on the condition it is told on: no spin, and a hang is a failure in 20 s.
fn idle(indexer: &Indexer) {
    let mut inner = indexer.0.lock();
    while inner.working {
        let (woken, timed_out) = indexer.0.ended.wait_timeout(inner, Duration::from_secs(20)).unwrap();
        inner = woken;
        assert!(!timed_out.timed_out(), "the indexer's thread never ended");
    }
}

/// The key a search opens this document's corpus with, as the session gives it.
fn opens(indexer: &Indexer, root: &Path, path: &Path, key: CorpusKey) -> bool {
    match Indexing::document_key(indexer, path) {
        DocKeyUse::Key(find_key) => corpus::ReadyCorpus::open(&find_key, root, key).is_ok_and(|opened| opened.is_some()),
        _ => false,
    }
}

/// Failure (B1): the loop hands the helper the session's key, so a corpus is sealed under the key every document shares, forgetting a document's key can never make its text unreadable, and a search reads the index only because the key it is given is the same.
#[test]
fn a_build_seals_under_its_documents_key_and_search_reads_it() {
    let world = World::new();
    let indexer = world.indexer();
    let (path, key) = world.file("one", "a.pdf", "first");
    world.built(&indexer, &path, key);
    let wrap = indexer.find_key().expect("the session's key");
    let held = DocKeys::beside(&world.root).key_of(&wrap, &path).expect("a build makes its document's key");
    assert_eq!(
        world.owner(key),
        held.document().map(|id| Owner::Document(*id)),
        "the corpus isn't under its document's key"
    );
    assert!(held.document().is_some());
    assert!(opens(&indexer, &world.root, &path, key), "a search can't open what was built");
}

/// Failure (B2): one document's key opens another's text: a document is told apart by its file's name and not by its place, so two files of one name in two folders share a key, and a removal of one would take the other's index with it.
#[test]
fn one_documents_key_opens_nothing_of_anothers() {
    let world = World::new();
    let indexer = world.indexer();
    let (a, a_key) = world.file("first", "same.pdf", "one document");
    let (b, b_key) = world.file("second", "same.pdf", "another document");
    world.built(&indexer, &a, a_key);
    world.built(&indexer, &b, b_key);
    assert!(opens(&indexer, &world.root, &a, a_key) && opens(&indexer, &world.root, &b, b_key));
    let DocKeyUse::Key(b_doc) = Indexing::document_key(&indexer, &b) else {
        panic!("B has a key")
    };
    assert!(
        !corpus::ReadyCorpus::open(&b_doc, &world.root, a_key).is_ok_and(|opened| opened.is_some()),
        "B's key opened A's text"
    );
    drop(b_doc);
    assert!(world.root.join(a_key.hex()).is_dir(), "a try with another's key threw A's corpus away");
}

/// Failure (B7): a forgotten key leaves its text readable (a search opens it), or a session's first build leaves its folder on the disk for its 90 days, or takes another document's, whose key is held.
#[test]
fn a_forgotten_key_leaves_its_corpus_unread_and_swept() {
    let world = World::new();
    let first = world.indexer();
    let (gone, gone_key) = world.file("gone", "a.pdf", "to be forgotten");
    let (kept, kept_key) = world.file("kept", "b.pdf", "to be kept");
    world.built(&first, &gone, gone_key);
    world.built(&first, &kept, kept_key);
    let wrap = first.find_key().expect("the session's key");
    let docs = DocKeys::beside(&world.root);
    assert_eq!(docs.forget(&wrap, &crate::doc_keys::doc_of(&gone).unwrap()), Ok(1));
    drop(wrap);
    assert!(!opens(&first, &world.root, &gone, gone_key), "the text is still readable by a forgotten key");
    assert!(
        matches!(Indexing::document_key(&first, &gone), DocKeyUse::NotYet(_)),
        "a forgotten key is a document with none"
    );
    assert!(
        world.root.join(gone_key.hex()).is_dir(),
        "forgetting alone removed the folder: that is the sweep's"
    );
    // The next session's first build is where it goes.
    let second = world.indexer();
    let (other, other_key) = world.file("other", "c.pdf", "a third");
    world.built(&second, &other, other_key);
    assert!(!world.root.join(gone_key.hex()).exists(), "the folder of a forgotten key is still on the disk");
    assert!(opens(&second, &world.root, &kept, kept_key), "the sweep took a document whose key is held");
    assert!(opens(&second, &world.root, &other, other_key));
}

/// Failure (review round 1, item 1): a run whose lasting key is only out of reach for now (the Keychain locked) is handed the file's document key, or reads a lasting corpus as one to be built again, so it asks for a helper over the person's index, or throws it away. The document has no key in this run, `NotYet` says whose key is missing, and its first build, and the sweep it starts, leave what a lasting key sealed.
#[test]
fn a_run_whose_lasting_key_is_out_of_reach_has_no_document_keys() {
    fn out_of_reach(_app: recto_platform::find_key::App) -> Option<(FindKey, Option<&'static str>)> {
        Some((FindKey::in_memory_for_now().ok()?, Some("test")))
    }
    let world = World::new();
    let lasting = world.indexer();
    let (path, key) = world.file("one", "a.pdf", "kept by the lasting key");
    world.built(&lasting, &path, key);
    assert!(corpus::sealed_by_a_lasting_key(&world.root, key));
    let for_now = Indexer::with_limits(
        &world.root,
        Box::new(BuildsHere),
        BuildLimits::default(),
        Plan::AppKeychain(crate::find_keys::AppKey::standing_in(out_of_reach)),
        crate::caches_lease::CachesLease::assumed_for_tests(),
    );
    match Indexing::document_key(&for_now, &path) {
        DocKeyUse::NotYet(source) => assert_eq!(source, recto_platform::find_key::Source::MemoryForNow),
        other => panic!("a run with no lasting key was given {other:?}"),
    }
    let (other, other_key) = world.file("two", "b.pdf", "another");
    world.built(&for_now, &other, other_key);
    assert!(
        world.root.join(key.hex()).is_dir(),
        "the first build of a run on a key in memory swept a lasting corpus"
    );
    assert!(opens(&lasting, &world.root, &path, key), "the lasting corpus no longer opens");
}

/// A key made this many days ago, as an earlier session left it: written to the folder's key file with the lasting key.
fn key_made_days_ago(world: &World, path: &Path, days: u32) -> FindKey {
    let session = FindKey::from_state_file(&world.temp.join("find.key")).unwrap();
    DocKeys::beside(&world.root)
        .make(&session, &crate::doc_keys::doc_of(path).unwrap(), crate::doc_keys::today() - days, |id, key| {
            FindKey::for_document(&session, id.0, key)
        })
        .unwrap()
        .unwrap()
}

/// Failure (review round 1, item 2): the session's first build makes the document's key and only then expires keys past their 90 days, so a document whose key is past its time is built under it, and the key goes with its text a moment later: the new corpus is sealed under a key that is no longer held, and the next sweep removes it, for ever rebuilding. Expired first, the document gets a new key and its corpus reads.
#[test]
fn a_key_past_its_time_is_replaced_before_its_document_is_built() {
    let world = World::new();
    let (path, key) = world.file("one", "a.pdf", "an old document");
    let old = key_made_days_ago(&world, &path, 100);
    let old_id = *old.document().unwrap();
    let indexer = world.indexer();
    world.built(&indexer, &path, key);
    let wrap = indexer.find_key().unwrap();
    let new = DocKeys::beside(&world.root).key_of(&wrap, &path).expect("the document has a key");
    assert_ne!(*new.document().unwrap(), old_id, "the key past its time was kept");
    assert_eq!(world.owner(key), Some(Owner::Document(*new.document().unwrap())));
    assert!(opens(&indexer, &world.root, &path, key), "the corpus built after the expiry doesn't read");
}

/// Failure (review round 1, item 4): a long session expires keys at its first build only, so a key that passes its 90 days on the second day of a session that runs for weeks stays, with its text.
#[test]
fn a_long_session_expires_again_the_next_day() {
    let world = World::new();
    let indexer = world.indexer();
    let (first, first_key) = world.file("one", "a.pdf", "first");
    world.built(&indexer, &first, first_key);
    let (old, _) = world.file("two", "b.pdf", "an old document");
    let old_id = recto_index::doc_keys::KeyId(*key_made_days_ago(&world, &old, 100).document().unwrap());
    let (second, second_key) = world.file("three", "c.pdf", "second");
    world.built(&indexer, &second, second_key);
    let wrap = indexer.find_key().unwrap();
    let docs = DocKeys::beside(&world.root);
    assert_eq!(docs.holds(&wrap, old_id), Some(true), "expired on the same day it was last looked at");
    // The next day.
    indexer.0.lock().swept_on = Some(crate::doc_keys::today() - 1);
    let (third, third_key) = world.file("four", "d.pdf", "third");
    world.built(&indexer, &third, third_key);
    assert_eq!(docs.holds(&wrap, old_id), Some(false), "a session that runs for days never expires a key again");
}

/// Failure (review round 1, item 4): a document the helper refuses (a password, a size, anything that keeps no page text) keeps a key for nothing, one more entry of the 1,024 for as long as a key lives.
#[test]
fn a_refused_build_leaves_no_key_behind() {
    struct Refuses;
    impl Runner for Refuses {
        fn run(&self, _job: &IndexJob, _root: &Path, _find_key: &FindKey, _started: &mut dyn FnMut(Box<dyn Any + Send>)) -> Value {
            json!({ "state": "refused", "code": "needs_password" })
        }
    }
    let world = World::new();
    let indexer = world.indexer_running(Box::new(Refuses));
    let (path, key) = world.file("one", "locked.pdf", "a password protected document");
    indexer.ask(IndexJob { path: path.clone(), key });
    idle(&indexer);
    let wrap = indexer.find_key().unwrap();
    assert!(DocKeys::beside(&world.root).key_of(&wrap, &path).is_none(), "a refused document kept its key");
}

/// Failure (review round 1, item 8): a key with no document (the session's) is written to the helper, so a helper put in the app's place gets every corpus. Refused before anything starts, which is before the helper is even looked for.
#[test]
fn the_helper_is_never_handed_a_key_with_no_document() {
    let session = FindKey::for_tests(1);
    let mut kept = None;
    let report = HelperProcess {
        priority: recto_platform::helper::Priority::Inherited,
    }
    .run(
        &IndexJob {
            path: PathBuf::from("/nowhere/a.pdf"),
            key: CorpusKey::from_hex(&"01".repeat(32)).unwrap(),
        },
        Path::new("/nowhere"),
        &session,
        &mut |stop| kept = Some(stop),
    );
    assert_eq!(report["code"], "no_find_key", "{report}");
    assert!(kept.is_none());
}

fn input_output_error(_: &Path, _: u64) -> std::io::Result<Option<Vec<u8>>> {
    Err(std::io::Error::other("a drive that failed to read"))
}

/// Failure (review round 2, F1): the first build's sweep, with a key file it couldn't look at (a failing drive), reads that as no keys held and removes every corpus there is, though each is still sealed under a key the file holds. A look that failed holds everything, and what the sweep removes is only what a look that worked says no key holds.
#[test]
fn a_sweep_that_cant_look_at_the_keys_removes_nothing() {
    let world = World::new();
    let first = world.indexer();
    let (one, one_key) = world.file("one", "a.pdf", "kept");
    world.built(&first, &one, one_key);
    let failing = Indexer::with_keys(
        &world.root,
        Box::new(BuildsHere),
        BuildLimits::default(),
        Plan::StateFile(world.temp.join("find.key")),
        crate::caches_lease::CachesLease::assumed_for_tests(),
        DocKeys::beside(&world.root).with_reader(input_output_error),
    );
    let (two, two_key) = world.file("two", "b.pdf", "a new one");
    // Its key can't be made either, so this build fails: what matters is that the sweep before it took nothing.
    failing.ask(IndexJob { path: two, key: two_key });
    idle(&failing);
    assert!(
        world.root.join(one_key.hex()).is_dir(),
        "a sweep that couldn't read the key file removed a corpus"
    );
}

/// Failure (review round 2, S2): a read of an old key (Find's, on its own thread) writes the file, or the key is never said used again so it expires 90 days after it was made. The read answers at once with the key and leaves a note; the indexer's thread, at its next turn, says it used today.
#[test]
fn an_old_key_a_search_reads_is_said_used_again_by_the_indexer() {
    let world = World::new();
    let indexer = world.indexer();
    let (path, key) = world.file("one", "a.pdf", "a document read every month");
    world.built(&indexer, &path, key);
    let wrap = indexer.find_key().unwrap();
    let doc = crate::doc_keys::doc_of(&path).unwrap();
    let today = crate::doc_keys::today();
    // The key file as an older session left it.
    let old = DocKeys::beside(&world.root);
    old.forget(&wrap, &doc).unwrap();
    old.make(&wrap, &doc, today - 40, |_, _| ()).unwrap();
    assert_eq!(old.key_and_age_of(&wrap, &path).map(|(_, made)| made), Some(today - 40));
    assert!(matches!(Indexing::document_key(&indexer, &path), DocKeyUse::Key(_)), "the key is read at once");
    idle(&indexer);
    assert_eq!(
        DocKeys::beside(&world.root).key_and_age_of(&wrap, &path).map(|(_, made)| made),
        Some(today),
        "the indexer never said the key used again"
    );
}

/// Failure (S5a review, F8): a writer of a speed copy that finds a key over a month old leaves it to expire 90 days after it was made, though it is in use; or one found past its time is kept, so contents are sealed under a key a sweep takes a moment later. It says the old one used (the same id, today) and makes a new id over an expired one.
#[test]
fn a_writer_renews_an_old_key_and_replaces_an_expired_one() {
    let world = World::new();
    let indexer = world.indexer();
    let today = crate::doc_keys::today();
    let (old, _) = world.file("one", "a.pdf", "a document written every month");
    let old_id = *key_made_days_ago(&world, &old, 40).document().unwrap();
    let used = indexer.key_for_writing(&old).expect("a key for writing");
    assert_eq!(used.document(), Some(&old_id), "an old key is the same key");
    drop(used);
    let wrap = indexer.find_key().unwrap();
    assert_eq!(
        DocKeys::beside(&world.root).key_and_age_of(&wrap, &old).map(|(_, made)| made),
        Some(today),
        "said used again"
    );
    let (gone, _) = world.file("two", "b.pdf", "a document last written long ago");
    let gone_id = *key_made_days_ago(&world, &gone, 100).document().unwrap();
    let made = indexer.key_for_writing(&gone).expect("a key for writing");
    assert_ne!(made.document(), Some(&gone_id), "a key past its time was kept");
    assert_eq!(DocKeys::beside(&world.root).key_and_age_of(&wrap, &gone).map(|(_, made)| made), Some(today));
}
