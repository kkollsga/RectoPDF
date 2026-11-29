//! A document's corpus is read with that document's key and nothing else (the simpler removal, S4b): through a search, and through where a corpus stands.

use super::tests::{fixture, settings};
use super::*;
use crate::index::{DocKeyUse, DocumentKeys, FileIndex, ReadOnlyCorpus};
use recto_platform::find_key::FindKey;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

const PAGE: &str = "a page that says needleword";

fn pdf() -> Vec<u8> {
    recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&[PAGE]))])
}

/// A host whose documents have no key yet: it has the session's key and says so, as one whose index was never built under keys is.
struct NoKeyYet {
    root: std::path::PathBuf,
    key: FindKey,
    wants: AtomicU32,
    cleared: AtomicU32,
}

impl Indexing for NoKeyYet {
    fn root(&self) -> &std::path::Path {
        &self.root
    }
    fn find_key(&self) -> Option<crate::index::KeyUse<'_>> {
        Some(crate::index::KeyUse::plain(&self.key))
    }
    fn document_key(&self, _path: &std::path::Path) -> DocKeyUse<'_> {
        DocKeyUse::NotYet(recto_platform::find_key::Source::StateFile)
    }
    fn caches_refused(&self) -> Option<crate::index::CachesRefused> {
        None
    }
    fn cache_use(&self) -> Option<crate::index::CacheUse<'_>> {
        // A corpus thrown away asks for the caches first: counted, so a search that clears one is seen.
        self.cleared.fetch_add(1, Ordering::SeqCst);
        Some(crate::index::CacheUse::plain())
    }
    fn want(&self, _path: &std::path::Path, _key: CorpusKey) {
        self.wants.fetch_add(1, Ordering::SeqCst);
    }
    fn job(&self, _key: CorpusKey) -> crate::index::JobState {
        crate::index::JobState::Idle
    }
    fn load(&self) -> (u32, u32) {
        (0, 0)
    }
}

/// Failure (B5): a document that has no key yet is `Refused("no_find_key")`, which says an index is never kept here and is never asked for, so a first search after the update never starts the build that would give it its key; or it is read as damaged and its corpus thrown away.
#[test]
fn a_document_with_no_key_yet_is_asked_for_not_refused() {
    let fixture = fixture("no-key-yet", &pdf(), vec![Some((PAGE.to_string(), true))]);
    let path = fixture.plan.files[0].path.clone();
    let host = NoKeyYet {
        root: fixture.indexing.root.clone(),
        key: FindKey::for_tests(1),
        wants: AtomicU32::new(0),
        cleared: AtomicU32::new(0),
    };
    let (_, state) = crate::index::file_index(&host, &path, true);
    assert!(matches!(state, FileIndex::NotStarted { pages_done: 0 }), "{state:?}");
    assert_eq!(host.wants.load(Ordering::SeqCst), 1, "a build wasn't asked for");
    // A host that keeps no index is told apart: it refuses, as today.
    let none = ReadOnlyCorpus {
        root: host.root.clone(),
        key: None,
        documents: None,
    };
    assert_eq!(crate::index::file_index(&none, &path, true).1, FileIndex::Refused("no_find_key".to_string()));
    // A search reads the page and finds the word, throws nothing away, and asks for nothing.
    let settings = Settings {
        indexing: Some(&host),
        ..settings(&fixture)
    };
    let answer = run(&fixture.plan, &Query::Phrase("needleword".to_string()), "phrase", &settings).expect("page by page");
    assert_eq!(answer["hits"][0]["page"], 1, "{answer}");
    assert_ne!(answer["route"], "index", "{answer}");
    assert_eq!(host.cleared.load(Ordering::SeqCst), 0, "a corpus was thrown away for want of a key");
    assert!(
        recto_index::corpus::ReadyCorpus::open(&FindKey::for_tests(1), &host.root, CorpusKey::of_file(&path).unwrap()).is_ok_and(|opened| opened.is_some()),
        "the corpus is gone"
    );
}

/// Failure (B6): a read-only route (`recto local`) falls back to the session's key when it has no document keys, so it reads nothing the app built; or it reads the corpus and, finding it unreadable, throws it away. With a way to the document's key it reads the index; without one it reads the pages and leaves the corpus where it is.
#[test]
fn recto_local_reads_what_the_app_built_and_keeps_it() {
    let fixture = fixture("read-only", &pdf(), vec![Some((PAGE.to_string(), true))]);
    let query = Query::Phrase("needleword".to_string());
    let root = fixture.indexing.root.clone();
    let path = fixture.plan.files[0].path.clone();
    let documents: Arc<dyn DocumentKeys> = Arc::new(|_: &FindKey, _: &std::path::Path| Some(FindKey::for_tests(1)));
    let with = ReadOnlyCorpus {
        root: root.clone(),
        key: Some(FindKey::for_tests(1)),
        documents: Some(documents),
    };
    let answer = run(
        &fixture.plan,
        &query,
        "phrase",
        &Settings {
            indexing: Some(&with),
            ..settings(&fixture)
        },
    )
    .unwrap();
    assert_eq!(answer["route"], "index", "{answer}");
    let without = ReadOnlyCorpus {
        root: root.clone(),
        key: Some(FindKey::for_tests(1)),
        documents: None,
    };
    let answer = run(
        &fixture.plan,
        &query,
        "phrase",
        &Settings {
            indexing: Some(&without),
            ..settings(&fixture)
        },
    )
    .unwrap();
    assert_eq!(answer["hits"][0]["page"], 1, "{answer}");
    assert_ne!(
        answer["route"], "index",
        "a route with no document keys read the index with the session's key: {answer}"
    );
    assert!(
        recto_index::corpus::ReadyCorpus::open(&FindKey::for_tests(1), &root, CorpusKey::of_file(&path).unwrap()).is_ok_and(|opened| opened.is_some()),
        "a read that had no key for the document threw its corpus away"
    );
    assert!(matches!(without.document_key(&path), DocKeyUse::NotYet(_)));
}

/// Gives the document's key to its first ask (the look at where its index stands) and says it has none after (the read of it): a key forgotten between the two.
struct Forgotten {
    inner: ReadOnlyCorpus,
    asked: AtomicU32,
}

impl Indexing for Forgotten {
    fn root(&self) -> &std::path::Path {
        self.inner.root()
    }
    fn find_key(&self) -> Option<crate::index::KeyUse<'_>> {
        self.inner.find_key()
    }
    fn document_key(&self, path: &std::path::Path) -> DocKeyUse<'_> {
        if self.asked.fetch_add(1, Ordering::SeqCst) == 0 {
            self.inner.document_key(path)
        } else {
            DocKeyUse::NotYet(recto_platform::find_key::Source::StateFile)
        }
    }
    fn caches_refused(&self) -> Option<crate::index::CachesRefused> {
        None
    }
    fn cache_use(&self) -> Option<crate::index::CacheUse<'_>> {
        self.inner.cache_use()
    }
    fn want(&self, _path: &std::path::Path, _key: CorpusKey) {}
    fn job(&self, _key: CorpusKey) -> crate::index::JobState {
        crate::index::JobState::Idle
    }
    fn load(&self) -> (u32, u32) {
        (0, 0)
    }
}

/// Failure (review round 1, item 9): a key forgotten between the look at the index and the read of it is told to an agent as `no_find_key` ("this program isn't the app"), which is not what happened and which an agent can't act on; it is a cause of the moment, `not_now`, and the page is read live with the corpus left.
#[test]
fn a_key_forgotten_between_two_reads_is_a_cause_of_the_moment() {
    let fixture = fixture("forgotten", &pdf(), vec![Some((PAGE.to_string(), true))]);
    let path = fixture.plan.files[0].path.clone();
    let indexing = Forgotten {
        inner: ReadOnlyCorpus::for_tests(fixture.indexing.root.clone(), 1),
        asked: AtomicU32::new(0),
    };
    let settings = Settings {
        indexing: Some(&indexing),
        ..settings(&fixture)
    };
    let answer = run(&fixture.plan, &Query::Phrase("needleword".to_string()), "phrase", &settings).unwrap();
    assert_eq!(answer["hits"][0]["page"], 1, "{answer}");
    assert_eq!(answer["index"]["state"], "not_now", "{answer}");
    assert!(!answer.to_string().contains("no_find_key"), "{answer}");
    assert!(
        recto_index::corpus::ReadyCorpus::open(&FindKey::for_tests(1), &indexing.inner.root, CorpusKey::of_file(&path).unwrap())
            .is_ok_and(|opened| opened.is_some()),
        "the corpus was thrown away"
    );
}

/// A feed that refuses the document, as a password-protected file does.
struct Refuses;

impl recto_index::corpus::PageFeed for Refuses {
    fn page_count(&mut self) -> Result<u32, recto_index::corpus::FeedError> {
        Err(recto_index::corpus::FeedError::Refused("needs_password"))
    }
    fn read(&mut self, _page: u32) -> Result<recto_index::corpus::FedPage, recto_index::corpus::FeedError> {
        Err(recto_index::corpus::FeedError::Refused("needs_password"))
    }
    fn still_the_same_file(&mut self) -> bool {
        true
    }
}

/// Failure (review round 1, item 4): a refused document forgets its key, and with no key `file_index` says it has no corpus, so a password-protected file is built again at every ask, and `wait indexing-done` never ends. It is still said to be refused, from the marker, and asked for nothing.
#[test]
fn a_refused_document_is_still_said_to_be_refused_with_no_key() {
    let fixture = fixture("refused", &pdf(), vec![Some((PAGE.to_string(), true))]);
    let folder = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-search-refused-");
    recto_platform::local::ensure_private_dir(&folder).unwrap();
    let path = folder.join("locked.pdf");
    std::fs::write(&path, b"a locked file").unwrap();
    let key = CorpusKey::of_file(&path).unwrap();
    let root = folder.join("corpus.noindex");
    let built = recto_index::corpus::build(
        &FindKey::for_tests(1),
        &root,
        key,
        &mut Refuses,
        &recto_index::corpus::DocMeta::default(),
        &recto_index::corpus::BuildLimits::default(),
    )
    .unwrap();
    assert!(matches!(built, recto_index::corpus::BuildOutcome::Refused(_)), "{built:?}");
    let host = NoKeyYet {
        root,
        key: FindKey::for_tests(1),
        wants: AtomicU32::new(0),
        cleared: AtomicU32::new(0),
    };
    let (_, state) = crate::index::file_index(&host, &path, true);
    assert_eq!(state, FileIndex::Refused("needs_password".to_string()));
    assert_eq!(host.wants.load(Ordering::SeqCst), 0, "a refused document was asked for again");
    drop(fixture);
}
