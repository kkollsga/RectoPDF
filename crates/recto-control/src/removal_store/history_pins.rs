//! The pins the history surveys fill: what a target's artifact was when it was listed. Kept for the surveys Clear Leftovers uses until S2 takes them out.

use recto_core::removal::{ArtifactKey, Refusal};
use recto_platform::folder::{Entry, Identity};
use std::collections::BTreeMap;

/// The most pins held: the survey's own cap on artifacts (design limit).
const MAX_PINS: usize = 8_192;

/// What the history surveys saw of each artifact that is the target's: its device, inode and kind when it was listed. Never of another owner's.
#[derive(Debug, Default)]
pub struct Pins {
    pins: BTreeMap<ArtifactKey, Identity>,
}

impl Pins {
    pub fn get(&self, key: &ArtifactKey) -> Option<Identity> {
        self.pins.get(key).copied()
    }

    /// Pins a target's artifact. The 8,193rd is `TooLarge`, as the survey's own cap is.
    pub(super) fn note(&mut self, key: ArtifactKey, identity: Identity) -> Result<(), Refusal> {
        if self.pins.len() >= MAX_PINS && !self.pins.contains_key(&key) {
            return Err(Refusal::TooLarge);
        }
        self.pins.insert(key, identity);
        Ok(())
    }

    /// Pins a target's artifact that was placed by its name alone, so never opened: only if the listed entry is this user's (the owner is read from the
    /// listing, not by a second look at the path). One that isn't is not pinned, so the barrier's encode refuses it.
    pub(super) fn note_named(&mut self, key: ArtifactKey, identity: Identity, entry: &Entry) -> Result<(), Refusal> {
        self.note_owned_by(key, identity, entry.uid)
    }

    /// [`Self::note_named`] once the file's owner is known: pinned only if it is the user this runs as.
    pub(super) fn note_owned_by(&mut self, key: ArtifactKey, identity: Identity, file_uid: u32) -> Result<(), Refusal> {
        if file_uid == recto_platform::local::current_uid() {
            self.note(key, identity)?;
        }
        Ok(())
    }
}
