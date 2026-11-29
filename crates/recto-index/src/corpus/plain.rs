//! **Text from before it was sealed goes** (owner, 2026-11-15: "Lets store it encrypted"): the one pass that removes the plain formats' folders, at the first launch that can see them.

use recto_platform::local;
use std::fs;
use std::path::Path;

/// Formats before the text was sealed.
const PLAIN_FORMATS: &[&str] = &["v1", "v2", "v3"];

/// Marks a corpus folder whose plain formats have been looked for, so a start needs one look at a file to know there's nothing to do. Not named as a key, so nothing takes it for a corpus.
const SEALED_MARK: &str = "sealed";

/// Whether a start should look for text from before it was sealed: the folder's there and hasn't been looked through since.
pub fn plain_corpora_may_be_there(root: &Path) -> bool {
    root.is_dir() && !root.join(SEALED_MARK).exists()
}

/// **Text from before it was sealed goes.** Every corpus folder's plain formats are removed, and nothing else: only folders named as keys are looked at, and in them only the old formats' folders, never following a link. One pass, a look at each corpus folder and a removal of what it finds, on the indexer's thread at the session's first sweep. Returns how many went.
pub fn remove_plain_corpora(root: &Path) -> u32 {
    let (mut removed, mut left) = (0, 0);
    for (_, dir) in super::key_folders(root) {
        for old in PLAIN_FORMATS {
            let folder = dir.join(old);
            // `remove_dir_all` doesn't follow links, and a link here is left as it is.
            if fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir()) {
                match fs::remove_dir_all(&folder) {
                    Ok(()) => removed += 1,
                    Err(_) => left += 1,
                }
            }
        }
    }
    // Only once everything's gone. A folder that couldn't be removed is looked for again next time.
    if left == 0 {
        let _ = local::write_private_file_unsynced(&root.join(SEALED_MARK), b"");
    }
    removed
}

/// Whether the corpus's header says a key that lasts sealed it. Read without any key, so a hint: for a run with no key for this document, to leave what a lasting key made while it is only out of reach. `false` for no header.
pub fn sealed_by_a_lasting_key(root: &Path, key: super::CorpusKey) -> bool {
    use crate::seal::CorpusSeal;
    matches!(
        local::read_private_file(&super::CorpusPaths::new(root, key).seal(), crate::seal::HEADER_BYTES as u64),
        Ok(Some(header)) if CorpusSeal::lasting(&header) == Some(true)
    )
}

/// **Corpora no key holds go,** at the session's first build, so text sealed by a key that's gone doesn't wait out its 90 days. One small header read for each corpus, and no key derived. A corpus sealed under a document's key that `holds` says is held stays; every other goes (a session's key made it, as before document keys; or it names a document whose key was forgotten), except that a run on a key in memory (`this_run_lasts` false) leaves one whose header says a lasting key sealed it, such as the Keychain's while it's locked. Never one being built (`clear` refuses a held `build.lock`). Returns how many went.
pub fn remove_unheld(root: &Path, this_run_lasts: bool, holds: impl Fn(&[u8; 16]) -> bool) -> u32 {
    use crate::seal::{CorpusSeal, Owner};
    let mut removed = 0;
    for (key, _) in super::key_folders(root) {
        // No header, or one that can't be read, is left: it may be one being made.
        let Ok(Some(header)) = local::read_private_file(&super::CorpusPaths::new(root, key).seal(), crate::seal::HEADER_BYTES as u64) else {
            continue;
        };
        if matches!(CorpusSeal::owner(&header), Some(Owner::Document(id)) if holds(&id)) {
            continue;
        }
        let sweep = this_run_lasts || CorpusSeal::lasting(&header) != Some(true);
        if sweep && super::clear(root, key).is_ok() {
            removed += 1;
        }
    }
    removed
}
