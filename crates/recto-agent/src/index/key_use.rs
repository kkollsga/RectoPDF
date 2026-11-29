//! **A use of the Find key, counted.** Everything that opens a corpus (the open writes `app/used`) or writes an agent's folder does it while it holds the key, so an indexer that counts the uses it has handed out can tell a removal when none is left (`docs/design/removal.md` §10, "Step 4 (quiescence) design"). [`Indexing::find_key`](super::Indexing::find_key) returns one of these: it derefs to the key, and its being dropped is the end of the use.
//!
//! No thread, timer or buffer: a reference to the key and, when counted, one to whoever counts. A plain one (a host that keeps no count, or a test) counts nothing.

use recto_platform::find_key::FindKey;
use std::ops::Deref;

/// Whoever counts uses: told once for each use that ends.
pub trait UseEnded: Sync {
    fn use_ended(&self);
}

/// A use of the caches for something that only deletes, with no key. One place a use ends: [`KeyUse`] holds one. Not `Clone`.
#[must_use = "a use of the caches ends when this is dropped: hold it until the last delete"]
pub struct CacheUse<'a> {
    counted: Option<&'a dyn UseEnded>,
}

impl CacheUse<'static> {
    /// A use nobody counts.
    pub fn plain() -> Self {
        Self { counted: None }
    }
}

impl<'a> CacheUse<'a> {
    /// A use `counter` has already counted, and is told of when it ends.
    pub fn counted(counter: &'a dyn UseEnded) -> Self {
        Self { counted: Some(counter) }
    }
}

impl Drop for CacheUse<'_> {
    fn drop(&mut self) {
        if let Some(counter) = self.counted {
            counter.use_ended();
        }
    }
}

impl std::fmt::Debug for CacheUse<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("CacheUse").field("counted", &self.counted.is_some()).finish()
    }
}

/// Whose the key is: the session's, borrowed, or one made for the use (a document's, from the key file), which is wiped when the use ends. Neither is `Clone`.
enum Held<'a> {
    Borrowed(&'a FindKey),
    Owned(FindKey),
}

/// The key, for as long as one thing uses it. Not `Clone`: a second use is a second `find_key`. Hold it for as long as what it's used for writes.
#[must_use = "a use of the key ends when this is dropped: hold it for as long as what's opened with the key can write"]
pub struct KeyUse<'a> {
    key: Held<'a>,
    // Dropped with the key's use: the one place a use ends.
    use_of_caches: CacheUse<'a>,
}

impl<'a> KeyUse<'a> {
    /// A use nobody counts.
    pub fn plain(key: &'a FindKey) -> Self {
        Self {
            key: Held::Borrowed(key),
            use_of_caches: CacheUse { counted: None },
        }
    }

    /// A use `counter` has already counted, and is told of when it ends.
    pub fn counted(key: &'a FindKey, counter: &'a dyn UseEnded) -> Self {
        Self {
            key: Held::Borrowed(key),
            use_of_caches: CacheUse::counted(counter),
        }
    }

    /// This same use, with another key, which the use now owns: the count moves across, so it ends once, at this use's own drop. The old key isn't held any more.
    pub fn with_key(self, key: FindKey) -> KeyUse<'a> {
        KeyUse {
            key: Held::Owned(key),
            use_of_caches: self.use_of_caches,
        }
    }
}

impl Deref for KeyUse<'_> {
    type Target = FindKey;

    fn deref(&self) -> &FindKey {
        match &self.key {
            Held::Borrowed(key) => key,
            Held::Owned(key) => key,
        }
    }
}

impl std::fmt::Debug for KeyUse<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the key.
        out.debug_struct("KeyUse")
            .field("counted", &self.use_of_caches.counted.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Counter(AtomicU32);

    impl UseEnded for Counter {
        fn use_ended(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Failure (simple removal S4): a counted use made owned tells its counter twice (the old use dropped and a new one made), or never, so a removal's hold ends while a document's key is still in use, or waits for ever.
    #[test]
    fn an_owned_use_is_one_use_and_ends_once() {
        let (session, document) = (FindKey::for_tests(1), FindKey::for_tests(2));
        let counter = Counter(AtomicU32::new(0));
        let borrowed = KeyUse::counted(&session, &counter);
        assert_eq!(borrowed.bytes(), session.bytes());
        let owned = borrowed.with_key(document);
        assert_eq!(counter.0.load(Ordering::SeqCst), 0, "the use ended when its key changed");
        assert_eq!(owned.bytes(), &[2; 32], "the use still gives the old key");
        assert!(!format!("{owned:?}").contains('2'), "a use's Debug shows a key");
        drop(owned);
        assert_eq!(counter.0.load(Ordering::SeqCst), 1, "a use ends once");
    }
}
