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
        Indexer::with_limits(
            &self.root,
            Box::new(BuildsHere),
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
        let deadline = Instant::now() + Duration::from_secs(20);
        while indexer.0.lock().working && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(indexer.job(key), JobState::Idle, "the build didn't end");
    }

    fn owner(&self, key: CorpusKey) -> Option<Owner> {
        CorpusSeal::owner(&std::fs::read(corpus::CorpusPaths::new(&self.root, key).app.join("seal.bin")).ok()?)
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
    assert!(world.root.join(key.hex()).is_dir(), "the first build of a run on a key in memory swept a lasting corpus");
    assert!(opens(&lasting, &world.root, &path, key), "the lasting corpus no longer opens");
}
