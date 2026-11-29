//! **What an unfinished removal does to everything that would bring data back** (`docs/design/removal.md` §6, D3b). While anything is at the removal's name in
//! the state folder, nothing reads, moves, copies, rotates, writes or deletes the session's files, because each of those can resurrect what the removal is
//! purging: the record store's load (a `session.v<N>` coming back from a going back, a new copy of the history going forward, the temporaries swept, a damaged
//! slot rotated), a write of the session or a history, and, in `recto-update`, the one-time fall back to `update/before` and the install. Anything at the name
//! that isn't a plain file is the same: **only a name that is not there is "nothing pending"**, and only `Nothing` lets anything go on.
//!
//! Nothing writes the record yet (the simpler removal's note, S9, will, at this name), so this looks for the name and reads nothing: anything there withholds.
//! One open and one `fstatat`, nothing kept; the answer is two words. `recto_update::removal_record` looks at the same name from the updater's side, which a
//! test holds to the same answer for every shape of folder.

/// Why the session's files are left as they are. It carries no path, no count and nothing from the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Withheld {
    /// A removal began and wasn't finished: its record is there, whatever step it had reached.
    Pending,
    /// Something is at the record's name that isn't a plain file (a link, a pipe, a folder, `removal` itself not a folder), or the name can't be looked at.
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
    use recto_platform::folder::{Folder, Opened};
    use std::ffi::OsStr;
    use std::io::ErrorKind;
    use std::path::Path;

    /// The folder under the state root and the record's name in it: the same name `recto_update::removal_record` looks at; a test holds the two to the same answer.
    const DIR: &str = "removal";
    const NAME: &str = "pending.v1";

    /// `None` is `Nothing` and only `Nothing`. `root` is `StatePaths::root`. One open and one `fstatat`, nothing read. On the disk, may wait: not for the UI thread.
    pub(crate) fn at(root: &Path) -> Option<Withheld> {
        match Folder::open(&root.join(DIR)) {
            Opened::Missing => None,
            Opened::Other => Some(Withheld::Unreadable),
            Opened::Folder(folder) => match folder.look(OsStr::new(NAME)) {
                Ok(entry) if entry.is_file => Some(Withheld::Pending),
                Ok(_) => Some(Withheld::Unreadable),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(_) => Some(Withheld::Unreadable),
            },
        }
    }

    /// For `qa removal-state`: what is there, in words. No path, and nothing from the record.
    pub fn state(root: &Path) -> serde_json::Value {
        let word = match at(root) {
            None => "nothing",
            Some(Withheld::Pending) => "pending",
            Some(Withheld::Unreadable) => "unreadable",
        };
        serde_json::json!({ "state": word })
    }
}

#[cfg(target_os = "macos")]
pub(crate) use mac::at;
#[cfg(target_os = "macos")]
pub use mac::state;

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
