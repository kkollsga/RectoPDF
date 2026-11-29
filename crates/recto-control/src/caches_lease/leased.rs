//! **What `recto local` and `recto session` read the index through:** [`ReadOnlyCorpus`] under the caches lease, and with the Find key taken at the command's first use of the
//! index. A command builds one of these and drops it when it ends, so the lock is held from the command's first use of the index to its end, and never for a command that doesn't
//! use it. Without the lease (a removal's record in the state folder, or its lock held by another process) `find_key` and `cache_use` are `None`, so a search reads pages as it
//! does with no key, and `index clear` is refused as a removal's own clear is (`removal_under_way_clear`), and nothing opens a corpus (which writes `app/used`) or deletes one.
//!
//! An `Unopened` lease (the state folder or the lock file was refused) reads the same way, but says so: [`Indexing::caches_refused`] is `Unopened` for it and `Removal` for
//! every other lease that isn't had, so `index clear` and an agent's folder name the lock that couldn't be opened and not a removal that isn't there.
//!
//! Every method is forwarded by hand, as `KeyInHand` does, so a method added to [`Indexing`] has to be said here too. Those of [`ReadOnlyCorpus`] that don't look at its key are said
//! without building it, because building it loads the key.

use super::CachesLease;
use crate::state::StatePaths;
use recto_agent::index::{CacheUse, CachesRefused, DocKeyUse, Indexing, JobState, KeyUse, ReadOnlyCorpus};
use recto_index::corpus::CorpusKey;
use std::path::Path;
use std::sync::OnceLock;

/// See the module.
pub struct LeasedCorpus<'a> {
    paths: &'a StatePaths,
    /// `paths.corpus`, where corpora live.
    root: &'a Path,
    /// Made, with the key, the first time a key is asked for and the lease is had.
    corpus: OnceLock<ReadOnlyCorpus>,
    /// Taken the first time the index is used, and let go with this.
    lease: OnceLock<CachesLease>,
}

impl<'a> LeasedCorpus<'a> {
    pub fn new(paths: &'a StatePaths) -> Self {
        Self {
            paths,
            root: &paths.corpus,
            corpus: OnceLock::new(),
            lease: OnceLock::new(),
        }
    }

    /// Whether the caches may be used: the lease is taken at the first call, and the answer is the lease's ([`CachesLease::have`]).
    fn had(&self) -> bool {
        self.lease.get_or_init(|| CachesLease::take(self.paths)).have()
    }

    /// The corpus with its key, loaded now: it can read or make `find.key` or call the Keychain, so only a command that asks for the key gets here.
    fn corpus(&self) -> &ReadOnlyCorpus {
        self.corpus.get_or_init(|| ReadOnlyCorpus {
            root: self.paths.corpus.clone(),
            key: crate::find_keys::load(&crate::find_keys::plan(self.paths, crate::find_keys::Host::Cli)).key,
            documents: Some(std::sync::Arc::new(crate::doc_keys::DocKeys::new(self.paths))),
        })
    }
}

impl Indexing for LeasedCorpus<'_> {
    fn root(&self) -> &Path {
        self.root
    }
    fn find_key(&self) -> Option<KeyUse<'_>> {
        if self.had() { self.corpus().find_key() } else { None }
    }
    fn document_key(&self, path: &Path) -> DocKeyUse<'_> {
        if self.had() { self.corpus().document_key(path) } else { DocKeyUse::NoKey }
    }
    fn cache_use(&self) -> Option<CacheUse<'_>> {
        // `ReadOnlyCorpus`'s own answer, which needs no key.
        self.had().then(CacheUse::plain)
    }
    fn caches_refused(&self) -> Option<CachesRefused> {
        // Looks only: a lease not yet taken is not refused, and none is taken here.
        self.lease.get().and_then(CachesLease::refusal)
    }
    fn made_agent_folder(&self, _key: CorpusKey) -> bool {
        self.had()
    }
    fn find_key_report(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    fn want(&self, _path: &Path, _key: CorpusKey) {}
    fn job(&self, _key: CorpusKey) -> JobState {
        JobState::Idle
    }
    fn load(&self) -> (u32, u32) {
        (0, 0)
    }
    fn note_asked(&self) {}
    fn cancel(&self, _key: Option<CorpusKey>) {}
    fn starts_builds(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;
