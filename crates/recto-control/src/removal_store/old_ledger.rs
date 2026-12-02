//! The provenance ledger's two files, which builds of `main` from 2026-11-26 wrote and nothing writes now (simple removal S2): unlinked if they are there.
//! A link at either name is unlinked itself and never followed; anything that isn't a plain file or a link (a folder, a pipe) is left as it is. No other
//! name in `removal/` is touched (the unfinished removal's note least of all), and `removal/` itself is left, empty or not.

use std::path::Path;

/// The ledger's file and its gap mark, in the state root's `removal/`.
const NAMES: [&str; 2] = ["ledger.v1", "ledger.gap"];

/// Unlinks each of the ledger's two files in `root`'s `removal/`, if there. One `lstat` each, and one `unlink` for a file or a link; errors, `NotFound` most of all, are
/// ignored, and nothing is opened. Run at each load of the record, on the thread that loads, after the gate has said nothing is withheld: a running older
/// `recto serve` or a build that went back can write the ledger again, and it costs two `lstat`s when nothing is there.
pub(crate) fn remove(root: &Path) {
    let folder = root.join("removal");
    // A link at `removal/` itself would lead the unlinks into somebody else's folder: only a real folder is looked in.
    if !std::fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    for name in NAMES {
        let path = folder.join(name);
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() || meta.is_symlink()) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests;
