//! **What an unfinished removal does to everything that would bring data back** (`docs/design/removal.md` §6, D3b). While a transaction record is in the
//! state folder, nothing reads, moves, copies, rotates, writes or deletes the session's files, because each of those can resurrect what the removal's plan has
//! pinned and is purging: the record store's load (a `session.v<N>` coming back from a going back, a new copy of the history going forward, the
//! temporaries swept, a damaged slot rotated), a write of the session or a history, and, in `recto-update`, the one-time fall back to `update/before` and the
//! install. A record that can't be read is the same: **a broken or too-new record never becomes "nothing pending"**. Only `Nothing` lets anything go on.
//!
//! This is the only caller of [`barrier::look`](super::barrier::look) outside its own tests (a test holds it). It keeps nothing: the decoded record (up to
//! 2 MiB at its cap) is dropped before an answer is given, and the answer is two words. `recto_update::removal_record` looks at the same name from the
//! updater's side without decoding it, which a test holds to the same answer for every shape of folder.

/// Why the session's files are left as they are. It carries no path, no count and nothing from the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Withheld {
    /// A removal began and wasn't finished: its record is there, whatever step it had reached.
    Pending,
    /// Something is at the record's name that can't be read as one (damaged, from a newer RectoPDF, not ours, or on a disk this can't write to).
    Unreadable,
}

impl Withheld {
    /// The code a refused write carries, and what `qa` says.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Pending => "removal_pending",
            Self::Unreadable => "removal_unreadable",
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Withheld;
    use crate::removal_store::barrier::{self, Looked};
    use recto_core::removal::Outcome;
    use std::path::Path;

    /// `None` is `Nothing` and only `Nothing`. `root` is `StatePaths::root`. On the disk, may wait: not for the UI thread.
    pub(crate) fn at(root: &Path) -> Option<Withheld> {
        match barrier::look(root) {
            Looked::Nothing => None,
            Looked::Pending(_) => Some(Withheld::Pending),
            Looked::Damaged | Looked::TooNew | Looked::NotOurs => Some(Withheld::Unreadable),
        }
    }

    /// The record at the name, if it is a readable pending one: how a resume and an abandon find the record they act on. `Ok(None)` is nothing there; `Err` is something
    /// else there (the gate's own words for it, as `at` gives them: damaged, too new or not ours is never a record to act on). A look, nothing else. On the disk, may
    /// wait: not for the UI thread.
    pub(crate) fn pending(root: &Path) -> Result<Option<Box<recto_core::removal::Recorded>>, Withheld> {
        match barrier::look(root) {
            Looked::Nothing => Ok(None),
            Looked::Pending(recorded) => Ok(Some(recorded)),
            Looked::Damaged | Looked::TooNew | Looked::NotOurs => Err(Withheld::Unreadable),
        }
    }

    /// The record at the name if it is the plan `digest`'s own: how the walk finds the record its own cut-short `begin` left (a rename that reached the drive
    /// and a first slot that did not), so that it takes away that one and no other (`abandon`). `Ok(None)` is nothing there; `Err` is something else there (the
    /// gate's own words for it, as `at` gives them: another plan's record is `Pending`), which is not the walk's to take away. A look and a digest compare, nothing
    /// else. On the disk, may wait: not for the UI thread.
    pub(crate) fn pending_of(root: &Path, digest: recto_core::removal::PlanDigest) -> Result<Option<Box<recto_core::removal::Recorded>>, Withheld> {
        match pending(root)? {
            Some(recorded) if recorded.plan().digest() != digest => Err(Withheld::Pending),
            found => Ok(found),
        }
    }

    fn outcome_word(outcome: Outcome) -> &'static str {
        match outcome {
            Outcome::Unchanged => "unchanged",
            Outcome::HistoryRetiring => "history_retiring",
            Outcome::ReplacementInDoubt => "replacement_in_doubt",
            Outcome::SanitizedCleanupPending => "sanitized_cleanup_pending",
            Outcome::Complete => "complete",
            Outcome::PartlyCleared => "partly_cleared",
        }
    }

    /// For `qa removal-state`: what is there, in words, and for a pending one how far it has got. No path, and nothing from the plan beyond two counts.
    pub fn state(root: &Path) -> serde_json::Value {
        match barrier::look(root) {
            Looked::Nothing => serde_json::json!({ "state": "nothing" }),
            Looked::Damaged => serde_json::json!({ "state": "damaged" }),
            Looked::TooNew => serde_json::json!({ "state": "too_new" }),
            Looked::NotOurs => serde_json::json!({ "state": "not_ours" }),
            Looked::Pending(recorded) => serde_json::json!({
                "state": "pending",
                "outcome": outcome_word(recorded.outcome()),
                "acked": recorded.acked(),
                "steps": recorded.plan().steps().len(),
            }),
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::state;
#[cfg(target_os = "macos")]
pub(crate) use mac::{at, pending, pending_of};

/// Nothing writes a record on any other system, and nothing is withheld there.
#[cfg(not(target_os = "macos"))]
pub(crate) fn at(_root: &std::path::Path) -> Option<Withheld> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn state(_root: &std::path::Path) -> serde_json::Value {
    serde_json::json!({ "state": "nothing" })
}

/// Whether anything is withheld: the same as `at`, for a caller that wants only the yes.
pub fn anything_there(root: &std::path::Path) -> bool {
    at(root).is_some()
}

/// Whether a backup of an original may be made or an old one pruned: only with no record there (`!anything_there`, and always on a system that writes none).
/// A backup made while a record is there is a new copy of a file the removal's plan didn't pin, which it would then bring back; one pruned is a file the plan
/// did pin, taken away outside it. A save goes on without its backup. On the disk, may wait: not for the UI thread.
pub fn backups_may_change(root: &std::path::Path) -> bool {
    at(root).is_none()
}

#[cfg(test)]
mod tests;
