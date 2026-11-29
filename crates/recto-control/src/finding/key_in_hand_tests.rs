//! What Find reads a document's key through ([`KeyInHand`]): never made here, never waited for.

use super::*;
use crate::find_keys::Plan;

/// Failure (B4): a Find for a document with no key makes one (a write that waits for a file lock and syncs, on the path a person waits on), or waits for the session's key; instead it reads that document page by page and the key file is not made or changed.
#[test]
fn find_never_makes_a_key_and_never_waits_for_one() {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-find-no-key-");
    recto_platform::local::ensure_private_dir(&temp).unwrap();
    let root = temp.join("corpus.noindex");
    let file = temp.join("doc.pdf");
    std::fs::write(&file, "a document").unwrap();
    let indexer = Indexer::with_limits(
        &root,
        Box::new(NeverBuilds),
        recto_index::corpus::BuildLimits::default(),
        Plan::StateFile(temp.join("find.key")),
        crate::caches_lease::CachesLease::assumed_for_tests(),
    );
    let in_hand = KeyInHand(&indexer);
    // The session's key isn't in hand yet: the answer is at once, and it is no key.
    assert!(matches!(in_hand.document_key(&file), recto_agent::index::DocKeyUse::NoKey));
    // Taken on a thread that may wait, as the first build does.
    drop(indexer.find_key().expect("the session's key"));
    let keys = crate::state::doc_keys_beside(&root);
    assert!(
        matches!(in_hand.document_key(&file), recto_agent::index::DocKeyUse::NotYet(_)),
        "a document with no key must read as having none"
    );
    assert!(!keys.exists(), "Find made the key file");
    // With the key made by a build, Find reads it, and still changes nothing.
    let wrap = indexer.find_key().unwrap();
    assert!(crate::doc_keys::DocKeys::beside(&root).make_key_of(&wrap, &file).is_some());
    drop(wrap);
    let before = std::fs::read(&keys).expect("the build's key file");
    assert!(matches!(in_hand.document_key(&file), recto_agent::index::DocKeyUse::Key(_)));
    assert_eq!(std::fs::read(&keys).unwrap(), before, "a read changed the key file");
}

struct NeverBuilds;

impl crate::indexing::Runner for NeverBuilds {
    fn run(
        &self,
        _job: &crate::indexing::IndexJob,
        _root: &std::path::Path,
        _find_key: &recto_platform::find_key::FindKey,
        _started: &mut dyn FnMut(Box<dyn std::any::Any + Send>),
    ) -> serde_json::Value {
        serde_json::json!({ "state": "ready" })
    }
}
