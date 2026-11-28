//! **The lease taken exclusively, once, for a removal** (`docs/design/removal.md` §10, "Step 4b-2b as built"): what [`CachesQuiet`](crate::removal_store::CachesQuiet) does to the lease
//! it is made under, and undoes at its drop. Nothing here waits: the exclusive lock is tried once, on the descriptor the lease already has.
//!
//! **A lock that is shared is let go before the exclusive is tried**, since a failed conversion with `LOCK_NB` drops the shared lock anyway; on a failure the shared lock is taken
//! back at once, as `have` takes it (and the gate looked at), so a process that is refused is as it was: `Shared`, or `NotHad` if even that fails.
//!
//! **A `Gated` lease has no descriptor, so it opens the file and tries the exclusive lock once** (the removal that resumes is the one the gate waits for), and goes back to `Gated`
//! when it lets go: whether a finished removal clears the gate is 4d's, and nothing here does it. An `Unopened` lease is never had, so it can't be quiesced.

use super::{CachesLease, State};
use crate::indexing::NotQuiet;
use recto_platform::local;
use std::fs::{File, TryLockError};
use std::sync::PoisonError;

/// What the lease was before it was taken exclusively, for what it goes back to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Before {
    /// It had a descriptor, shared or not had: it goes back to `have`'s own retry.
    Open,
    /// A removal's record was there at the take, and it still is as far as the lease is concerned.
    Gated,
}

impl CachesLease {
    /// **Only [`CachesQuiet`](crate::removal_store::CachesQuiet) calls this** (and [`Self::release_exclusive`], at its drop): nothing else may hold the lock exclusively, since a lease
    /// that is held that way answers `have() == false` to its own queues. `a_lease_is_taken_exclusively_only_by_the_quiet` holds it.
    ///
    /// Tries the exclusive lock once. `Ok` means no other process uses the caches and none will start until [`Self::release_exclusive`]; the lease answers `have() == false` meanwhile.
    pub(crate) fn take_exclusive(&self) -> Result<(), NotQuiet> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (next, answer) = match std::mem::replace(&mut *state, State::Unopened) {
            State::Shared(file) => {
                let _ = file.unlock();
                self.exclusive_tried(file, Before::Open)
            }
            State::NotHad(file) => self.exclusive_tried(file, Before::Open),
            State::Gated => match local::open_private_lock_file(&self.lock_path()) {
                Ok(file) => self.exclusive_tried(file, Before::Gated),
                Err(_) => (State::Gated, Err(NotQuiet::NoLease)),
            },
            State::Unopened => (State::Unopened, Err(NotQuiet::NoLease)),
            held @ State::Exclusive(..) => (held, Err(NotQuiet::AlreadyHeld)),
            #[cfg(any(test, feature = "test-seams"))]
            State::Assumed => (State::Assumed, Ok(())),
        };
        *state = next;
        answer
    }

    /// The lock tried once, and the lease as it is after.
    fn exclusive_tried(&self, file: File, before: Before) -> (State, Result<(), NotQuiet>) {
        match file.try_lock() {
            Ok(()) => (State::Exclusive(file, before), Ok(())),
            Err(TryLockError::WouldBlock) => (self.back(file, before), Err(NotQuiet::OtherProcess)),
            Err(TryLockError::Error(_)) => (self.back(file, before), Err(NotQuiet::NoLease)),
        }
    }

    /// What the lease is when the exclusive lock isn't (or is no longer) held on its file.
    fn back(&self, file: File, before: Before) -> State {
        match before {
            Before::Gated => State::Gated,
            Before::Open => self.regained(file),
        }
    }

    /// **Only [`CachesQuiet`](crate::removal_store::CachesQuiet) calls this**, at its drop, after [`Self::take_exclusive`] gave `Ok`.
    ///
    /// Lets the exclusive lock go and takes the shared one back, looking at the gate as `have` does. Does nothing when the lease isn't held exclusively.
    pub(crate) fn release_exclusive(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = match std::mem::replace(&mut *state, State::Unopened) {
            State::Exclusive(file, before) => {
                let _ = file.unlock();
                self.back(file, before)
            }
            other => other,
        };
    }
}

#[cfg(test)]
mod tests;
