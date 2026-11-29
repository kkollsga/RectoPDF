//! **The proof that the caches' writers are quiet** (`docs/design/removal.md` §10, "Step 4 (quiescence) design" and "Step 4b-2b as built"): [`CachesQuiet`], which
//! [`purge_caches`](super::purge::purge_caches) can't be called without, as `purge_history` can't be called without a `HistoryQuiet`.
//!
//! It is made from three things, and only [`CachesQuiet::quiesce`] makes one: the indexer held ([`IndexHold`]: no build, sweep or key use, no agent folder claimed), the generator
//! held ([`GenHold`]), and **the caches lock held exclusively**, which no other process that uses the caches survives (each holds it shared). The lock is tried once and never
//! waited for. Holds no thread, timer or buffer; one descriptor, which the lease already had.
//!
//! **The claims go here.** Once the lock is held exclusively, this session's agent claims are let go ([`IndexHold::let_go_of_claims`]); a refusal before that, at the generator or at another process, leaves them held.
//!
//! **Dropping it** lets the exclusive lock go and takes the shared one back, then drops the holds, so a queue never starts before the lease is had again, and nothing is started by
//! the drop: whoever wants a build asks again.

use crate::caches_lease::CachesLease;
use crate::generating::GenHold;
use crate::indexing::{IndexHold, NotQuiet};
use std::sync::Arc;

/// What the caches' writers being stopped looks like to the purge: it can't be called without one. No `Clone` and no `Default`.
#[derive(Debug)]
pub struct CachesQuiet {
    /// `None` only for a test's assumed one.
    held: Option<Held>,
}

/// The three things, in the order they go: the lock first, by [`CachesQuiet`]'s drop, and then the holds, by their own.
#[derive(Debug)]
struct Held {
    lease: Arc<CachesLease>,
    _index: IndexHold,
    _generating: GenHold,
}

impl CachesQuiet {
    /// The proof: `index` and `generating` are held already (each one waited for its thread, with its own bound), and the lease is the one they ask before they start anything.
    /// Takes the lock exclusively, **once**: it takes no `until`, since another process's shared lock may last as long as that process.
    ///
    /// - `OtherProcess`: another process holds the caches' lock. Nothing was changed, the lease is as it was, and the holds are dropped.
    /// - `NoLease`: the lease can't be taken exclusively (its lock was never opened), or it isn't the lease these two queues ask.
    ///
    /// On the walk's own thread, never the UI's.
    pub fn quiesce(index: IndexHold, generating: GenHold, lease: &Arc<CachesLease>) -> Result<CachesQuiet, NotQuiet> {
        if !Arc::ptr_eq(index.lease(), lease) || !Arc::ptr_eq(generating.lease(), lease) {
            return Err(NotQuiet::NoLease);
        }
        lease.take_exclusive()?;
        // Only now, with nothing able to be refused after it: this session's agent claims go (a walk refused earlier keeps them).
        index.let_go_of_claims();
        Ok(CachesQuiet {
            held: Some(Held {
                lease: Arc::clone(lease),
                _index: index,
                _generating: generating,
            }),
        })
    }

    /// Stands for "no writer is running": a test runs no writer, or holds the real locks to stand for "not quiet".
    #[cfg(any(test, feature = "test-seams"))]
    pub fn assumed_for_tests() -> Self {
        Self { held: None }
    }
}

impl Drop for CachesQuiet {
    /// The lock goes first and the shared one is taken back; the holds go after, as the fields drop.
    fn drop(&mut self) {
        if let Some(held) = &self.held {
            held.lease.release_exclusive();
        }
    }
}

#[cfg(test)]
mod tests;
