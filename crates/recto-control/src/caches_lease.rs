//! **The caches lock** (`docs/design/removal.md` §10, "Step 4 (quiescence) design", "Other processes" and "Pending at launch"): `run/caches.lock` in the state folder,
//! beside `run/session-windowless.lock`, held **shared** by every process that uses the caches (the corpus and contents folders), one descriptor a process. A host
//! takes it once, when its indexer or generator is built, and keeps it for its life ([`CachesLease::take`]); a `recto local` or `recto session` command takes it at its first use of the index
//! and lets it go when the command ends ([`LeasedCorpus`]). A removal will take it exclusively (the next slice), which no process that holds it shared survives
//! unasked, and a process that can't have it starts on hold: every starter of both queues refuses, at once and without waiting, and the lock is tried again at its next ask or use ([`CachesLease::have`]).
//!
//! **The launch gate is in the same value.** If an unfinished removal's record (or anything unreadable at its name) is in the state folder when the lock is taken, the lock is never
//! had in this process: neither queue sweeps, builds or writes, and the old file's text isn't built back before the removal finishes. One look, after the lock, as
//! `Leases::take` looks after its locks, and kept as the record store keeps its gate. A removal's walk looks again once it has ended
//! ([`CachesLease::look_again`]), so a process that was gated at launch, or by the quiet's drop while the record was still there, can use the caches again.
//!
//! **Memory and handles (rule 1).** One descriptor for the process while it's `Shared` or `NotHad`, none while it's `Gated` or `Unopened`; no thread, timer or buffer.
//!
//! **Two descriptors in one process conflict as two processes do** (a lock belongs to the open description), so a test stands another process with a second descriptor.

use crate::state::StatePaths;
use recto_platform::local;
use std::fs::{File, TryLockError};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

mod exclusive;
mod leased;
pub use leased::LeasedCorpus;

/// The lock's place under the state folder, as `leftovers/leases.rs` names the windowless one.
const CACHES_LOCK: [&str; 2] = ["run", "caches.lock"];

enum State {
    /// A removal's record was there at the take: never had, no descriptor.
    Gated,
    /// The state folder or the file couldn't be made or opened (or locked for any reason but another's lock): never had, no descriptor.
    Unopened,
    /// Open, and held exclusively by another descriptor. Tried again at the next [`CachesLease::have`], and the gate looked at again when it is had.
    NotHad(File),
    Shared(File),
    /// Held exclusively by this process's [`CachesQuiet`](crate::removal_store::CachesQuiet), which the lease goes back from at its drop (`exclusive.rs`).
    Exclusive(File, exclusive::Before),
    /// For a test: had, with no file.
    #[cfg(any(test, feature = "test-seams"))]
    Assumed,
}

/// Whether this process may use the caches: a shared lock on `run/caches.lock`, and no removal's record when it was taken. No `Clone`: one descriptor a lease.
pub struct CachesLease {
    /// The state folder it was taken for, which the gate is looked at in and the lock file is opened under.
    root: PathBuf,
    state: Mutex<State>,
}

impl CachesLease {
    /// Takes the lock once, never waiting: the state folder is made (`prepare`), the file opened as the other locks are (private, created, no link followed, and no wait on
    /// a pipe at its name), the shared lock tried once, and **then** the removal's gate is looked at, so a record that appears now is the removal's own and still stops this.
    /// A record there lets the lock go (unlocked, then closed) and the lease is never had. A lease that is `Unopened` says so once, on stderr.
    pub fn take(paths: &StatePaths) -> Self {
        Self {
            root: paths.root.clone(),
            state: Mutex::new(Self::taken(paths)),
        }
    }

    fn lock_path(&self) -> PathBuf {
        CACHES_LOCK.iter().fold(self.root.clone(), |path, part| path.join(part))
    }

    fn taken(paths: &StatePaths) -> State {
        let unopened = |why: &dyn std::fmt::Display| {
            eprintln!(
                "recto: the caches lock was not opened ({why}), so this process builds no index or contents text. `qa state` says `unopened`; the reason is this line only."
            );
            State::Unopened
        };
        if paths.prepare().is_err() {
            return unopened(&"the state folder was refused");
        }
        let path = CACHES_LOCK.iter().fold(paths.root.clone(), |path, part| path.join(part));
        let file = match local::open_private_lock_file(&path) {
            Ok(file) => file,
            Err(error) => return unopened(&error),
        };
        match file.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return State::NotHad(file),
            Err(TryLockError::Error(error)) => return unopened(&error),
        }
        Self::gate_looked_at(file, &paths.root)
    }

    /// A shared lock just had, and the gate looked at: a record there lets the lock go and is `Gated`.
    fn gate_looked_at(file: File, root: &std::path::Path) -> State {
        if crate::removal_store::gate::anything_there(root) {
            let _ = file.unlock();
            State::Gated
        } else {
            State::Shared(file)
        }
    }

    /// The shared lock tried once on an open file that doesn't have it, and the gate looked at when it is had.
    fn regained(&self, file: File) -> State {
        if file.try_lock_shared().is_ok() {
            Self::gate_looked_at(file, &self.root)
        } else {
            State::NotHad(file)
        }
    }

    /// **Only a removal's walk calls this**, after `RetireBarrier`: a lease that was `Gated` (the record was there at the launch, or at the quiet's drop, which
    /// comes at `ReleaseLeases`, before the record is retired) opens its lock file and tries the shared lock once, looking at the gate as `have` does. The record
    /// gone, the lease is `Shared`; still there, it is `Gated` again; the lock held elsewhere, it is `NotHad`, which `have` tries again. A file that can't be opened
    /// leaves it `Gated`. **Every other state is left as it is**, and nothing here waits, takes the exclusive lock (that is [`CachesQuiet`](crate::removal_store::CachesQuiet)'s
    /// alone, so `a_lease_is_taken_exclusively_only_by_the_quiet` is untouched) or touches a lease a quiet holds.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // The walk that calls it is the Mac's, as the record's store is.
    pub(crate) fn look_again(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*state, State::Gated)
            && let Ok(file) = local::open_private_lock_file(&self.lock_path())
        {
            *state = self.regained(file);
        }
    }

    /// Whether the caches may be used now. It never waits: a lock another descriptor holds exclusively is tried once more here, and a gated or unopened lease answers `false` with no system call.
    ///
    /// **When a lock that wasn't had is had, the gate is looked at again, once:** the removal that held it exclusively may have written its record and let go partway, and a lease
    /// that took the shared lock without looking would build from the old file. A record there lets the lock go and the lease is `Gated` for good. This binds the removal to
    /// take the exclusive lock first and write its record second.
    ///
    /// Called under a queue's own lock: the order is the queue's lock, then this one, and nothing under this lock takes a queue's. (`Indexer::new` calls it before anything
    /// else has the indexer, with no queue's lock held at all.)
    pub fn have(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = match std::mem::replace(&mut *state, State::Unopened) {
            State::NotHad(file) => self.regained(file),
            other => other,
        };
        match &*state {
            State::Shared(_) => true,
            #[cfg(any(test, feature = "test-seams"))]
            State::Assumed => true,
            _ => false,
        }
    }

    /// What `qa state` says of the lease, without trying anything: `shared`, `not_had` (another process holds it exclusively, tried again at each use), `gated` (a removal's
    /// record was there at the take), `unopened` (the lock couldn't be opened or locked), or `exclusive` while a [`CachesQuiet`](crate::removal_store::CachesQuiet) lives.
    #[must_use]
    pub fn report(&self) -> &'static str {
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            State::Shared(_) => "shared",
            State::NotHad(_) => "not_had",
            State::Gated => "gated",
            State::Unopened => "unopened",
            State::Exclusive(..) => "exclusive",
            #[cfg(any(test, feature = "test-seams"))]
            State::Assumed => "assumed",
        }
    }

    /// Why the lease isn't had, read from its state and never tried: `None` when it is (`Shared`), `Unopened` when the lock couldn't be opened or locked, and `Removal` for the rest
    /// (another process holds the lock, a removal's record gates it, or this process's own removal holds it exclusively).
    #[must_use]
    pub fn refusal(&self) -> Option<recto_agent::index::CachesRefused> {
        use recto_agent::index::CachesRefused;
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            State::Shared(_) => None,
            #[cfg(any(test, feature = "test-seams"))]
            State::Assumed => None,
            State::Unopened => Some(CachesRefused::Unopened),
            State::NotHad(_) | State::Gated | State::Exclusive(..) => Some(CachesRefused::Removal),
        }
    }

    /// A lease that is had, with no file, for a test of what's around it.
    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn assumed_for_tests() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            root: PathBuf::new(),
            state: Mutex::new(State::Assumed),
        })
    }
}

impl Drop for CachesLease {
    /// Unlocks, then closes: a child being started holds a copy of every descriptor until its exec, and the lock belongs to the description (`record_store/lock.rs`).
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let State::Shared(file) | State::Exclusive(file, _) = state {
            let _ = file.unlock();
        }
    }
}

impl std::fmt::Debug for CachesLease {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("CachesLease")
    }
}

/// For a test: another process, as a second descriptor on the lock that holds it exclusively until it's dropped or [`File::unlock`]ed.
#[cfg(test)]
pub(crate) fn another_process_holds(paths: &StatePaths) -> File {
    paths.prepare().unwrap();
    let path = CACHES_LOCK.iter().fold(paths.root.clone(), |path, part| path.join(part));
    let file = local::open_private_for_writing(&path, true).unwrap();
    file.try_lock().expect("nothing else holds the caches lock");
    file
}

/// For a test: a state folder, made and ready, in a temp folder that goes with the first value.
#[cfg(test)]
pub(crate) fn state() -> (recto_testpdf::TempDir, StatePaths) {
    let dir = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-caches-lease-");
    let paths = StatePaths::overridden(&dir.join("state")).unwrap();
    paths.prepare().unwrap();
    (dir, paths)
}

/// For a test: the lock's path.
#[cfg(test)]
pub(crate) fn lock_path(paths: &StatePaths) -> std::path::PathBuf {
    CACHES_LOCK.iter().fold(paths.root.clone(), |path, part| path.join(part))
}

#[cfg(test)]
mod tests;
