//! What each leftover was when the surveys listed it, so a later act can prove it acts on the same thing (`docs/design/removal.md` §10, D5).
//!
//! The writer-temp and copy surveys hold an optional [`Pins`] in their caps. When it is there, each exact-shape temp is pinned (its folder's device and
//! inode, its own device, inode and kind, its name, and the process number in it) and each copy folder is pinned whole (the root, each step to it, and every
//! entry below it down to [`MAX_DEPTH`] folders, by `fstatat` on the descriptor the survey itself opened), and each copy folder is also one artifact of its
//! store, so a plan can say "2 copies". With no `Pins` the surveys do what they did before. A copy that can't be pinned (too deep, too many entries, a folder
//! swapped while it was pinned) is left out of the pins, and an act on it is refused.
//!
//! Only this module decides what is offerable: a temp whose process may still be running, or on a volume with no Trash, and a copy holding `went-back`
//! (work of an earlier version not yet brought in) are listed by [`PinSet`] and refused by the act.

use super::trash::{MacTrash, Trash};
use crate::record_store::WENT_BACK_NAME;
use recto_core::removal::{ArtifactKey, Owner, Store};
use recto_platform::folder::{Entry, Folder, Identity, Kind, MAX_DEPTH, Opened, Pinned, Tree};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// A crashed save's temporary, as it was listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TempPin {
    pub(crate) key: ArtifactKey,
    /// Where its folder was when listed: to open it again by its path, and never to act by.
    pub(crate) folder: PathBuf,
    pub(crate) folder_id: Identity,
    pub(crate) name: OsString,
    pub(crate) id: Identity,
    /// The process number in its name. `None` when the name's number is no process number: the temp is then taken as still being written.
    pub(crate) pid: Option<u32>,
}

/// A copy of the session record, whole, as it was listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyPin {
    pub(crate) key: ArtifactKey,
    pub(crate) store: Store,
    /// The state root, and what it was.
    pub(crate) root: PathBuf,
    pub(crate) root_id: Identity,
    /// The folders from the root to the copy's own parent (none for a session copy, `update` for the update's), each with what it was.
    pub(crate) chain: Vec<(OsString, Identity)>,
    /// The copy folder's name in its parent.
    pub(crate) name: OsString,
    pub(crate) tree: Tree,
    /// It holds `went-back`: an earlier version worked in it after going back, and its work has not been brought forward.
    pub(crate) went_back: bool,
}

/// Everything the surveys pinned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinSet {
    /// Unfinished saves that may go to the Trash now (their process has ended and their volume has a Trash): the artifacts of `Store::WriterTemp`.
    pub(crate) temps: Vec<TempPin>,
    pub(crate) copies: Vec<CopyPin>,
    /// Unfinished saves whose process may still be running: not artifacts, so they don't stop a clear, and said as "still being written".
    pub(crate) waiting: Vec<TempPin>,
    /// Unfinished saves on a volume that has no Trash: not artifacts, and said as "stays".
    pub(crate) no_trash: Vec<TempPin>,
}

impl TempPin {
    pub fn key(&self) -> &ArtifactKey {
        &self.key
    }
    pub fn folder(&self) -> &Path {
        &self.folder
    }
    pub fn name(&self) -> &OsStr {
        &self.name
    }
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }
}

impl CopyPin {
    pub fn key(&self) -> &ArtifactKey {
        &self.key
    }
    pub fn store(&self) -> Store {
        self.store
    }
    pub fn name(&self) -> &OsStr {
        &self.name
    }
    pub fn went_back(&self) -> bool {
        self.went_back
    }
}

impl PinSet {
    pub fn temps(&self) -> &[TempPin] {
        &self.temps
    }
    pub fn copies(&self) -> &[CopyPin] {
        &self.copies
    }
    pub fn waiting(&self) -> &[TempPin] {
        &self.waiting
    }
    pub fn no_trash(&self) -> &[TempPin] {
        &self.no_trash
    }

    pub fn temp(&self, key: &ArtifactKey) -> Option<&TempPin> {
        self.temps.iter().find(|pin| pin.key == *key)
    }

    pub fn copy(&self, key: &ArtifactKey) -> Option<&CopyPin> {
        self.copies.iter().find(|pin| pin.key == *key)
    }
}

/// The sink a survey's caps carry, and so the mode a survey is in: a survey with `Pins` is the Leftovers survey (each copy one artifact, none of its entries
/// listed; each unfinished save whose process has ended and whose volume has a Trash one artifact, the others left out and kept here), one without is the
/// Removal survey as it was. Cheap to clone; the surveys fill it, and [`Pins::set`] takes what they pinned. It carries the two outside facts the offer
/// depends on, so a test can say a process is dead or a volume has no Trash.
#[derive(Clone)]
pub struct Pins {
    set: Arc<Mutex<PinSet>>,
    trash: Arc<dyn Trash>,
    alive: Arc<dyn Fn(u32) -> bool + Send + Sync>,
    local: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
    /// The last folder asked about and what its volume said, so the volume is asked once for a folder and not once for each temp in it:
    /// (folder, has a Trash, is local).
    volume: Arc<Mutex<Option<(PathBuf, bool, bool)>>>,
}

/// Whether a path is on a local volume.
pub type Local = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

impl Pins {
    pub fn new(trash: Arc<dyn Trash>, alive: Arc<dyn Fn(u32) -> bool + Send + Sync>, local: Local) -> Self {
        Self {
            set: Arc::default(),
            trash,
            alive,
            local,
            volume: Arc::default(),
        }
    }

    /// With the Mac's own Trash, process table and volumes.
    pub fn real() -> Self {
        Self::new(
            Arc::new(MacTrash),
            Arc::new(recto_platform::local::process_exists),
            Arc::new(recto_platform::folder::is_local),
        )
    }

    /// What the volume of `folder` says: (has a Trash, is local). Asked once for a folder, however many temps it holds.
    fn volume_of(&self, folder: &Path) -> (bool, bool) {
        let mut last = self.volume.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, trash, local)) = &*last
            && at == folder
        {
            return (*trash, *local);
        }
        let facts = (self.trash.has_trash_for(folder), (self.local)(folder));
        *last = Some((folder.to_path_buf(), facts.0, facts.1));
        facts
    }

    /// What has been pinned so far.
    pub fn set(&self) -> PinSet {
        self.set.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Pins one temporary of `folder` (open as `at`, of identity `folder_id`) that the survey listed as `entry`. `Some(Target)` when it may go to the
    /// Trash now and is an artifact; `None` when it is left out and kept in the pins: a link or anything but a file or folder (whether the Trash would
    /// move the link or what it leads to is not measured), a process that may still run (a pid in a name proves nothing on a volume that isn't local: it may
    /// be another Mac's), or a volume with no Trash.
    pub(in crate::removal_store) fn temp(&self, at: &Path, folder_id: Identity, entry: &Entry, key: ArtifactKey) -> Option<Owner> {
        let pin = TempPin {
            key,
            folder: at.to_path_buf(),
            folder_id,
            name: entry.name.clone(),
            id: entry.identity(),
            pid: temp_pid(entry.name.as_encoded_bytes()),
        };
        let mut set = self.set.lock().unwrap_or_else(PoisonError::into_inner);
        let plain = matches!(pin.id.kind, Kind::File | Kind::Folder);
        if !plain || pin.pid.is_none_or(|pid| (self.alive)(pid)) || !self.volume_of(at).1 {
            set.waiting.push(pin);
            None
        } else if !self.volume_of(at).0 {
            set.no_trash.push(pin);
            None
        } else {
            set.temps.push(pin);
            Some(Owner::Target)
        }
    }

    /// Pins the copy folder `name`, which the survey holds open as `copy`, with everything in it, and says what owner the copy folder is as an artifact:
    /// `Target` for a copy that may be cleared, `Unknown` (a plan refuses it) for one holding `went-back`, whose work is not yet brought in, and for one
    /// that can't be pinned (too deep, too large, changed while it was looked at), which is not recorded and so couldn't be acted on.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::removal_store) fn copy(
        &self,
        store: Store,
        key: ArtifactKey,
        root: &Path,
        root_id: Identity,
        chain: Vec<(OsString, Identity)>,
        name: &OsStr,
        copy: &Folder,
        max_entries: usize,
    ) -> Owner {
        let mut budget = max_entries;
        let Some(device) = copy.identity().ok().map(|id| id.dev) else {
            return Owner::Unknown;
        };
        let Some(tree) = tree_of(copy, 0, &mut budget, device) else {
            return Owner::Unknown;
        };
        // Whatever it is: the record store reads the marker by `exists()`, which a link to anything counts as.
        let went_back = store == Store::LegacySession && tree.entries.iter().any(|pinned| pinned.name.as_encoded_bytes() == WENT_BACK_NAME.as_bytes());
        let pin = CopyPin {
            key,
            store,
            root: root.to_path_buf(),
            root_id,
            chain,
            name: name.to_os_string(),
            tree,
            went_back,
        };
        self.set.lock().unwrap_or_else(PoisonError::into_inner).copies.push(pin);
        if went_back { Owner::Unknown } else { Owner::Target }
    }
}

/// `folder` and everything in it, `depth` folders below the copy's own. `None` when it is deeper than [`MAX_DEPTH`], holds more entries in all, at every
/// level together, than `budget`, has an entry on another device than `device` (the copy's own: a volume mounted inside it), (which counts down as it goes: the copy's, not each folder's), can't be listed, or a folder was swapped between its
/// listing and its opening.
pub(super) fn tree_of(folder: &Folder, depth: usize, budget: &mut usize, device: u64) -> Option<Tree> {
    tree_accepting(folder, depth, budget, device, &|_| true)
}

/// [`tree_of`] that also stops (`None`) at the first entry `accept` refuses, before it is counted against `budget`: the caches' pin takes only plain files
/// of this user's with one link and this user's folders (the caches survey, taken out in simple removal S1), and the leftovers' takes everything.
pub(in crate::removal_store) fn tree_accepting(
    folder: &Folder,
    depth: usize,
    budget: &mut usize,
    device: u64,
    accept: &dyn Fn(&Entry) -> bool,
) -> Option<Tree> {
    if depth > MAX_DEPTH {
        return None;
    }
    let id = folder.identity().ok()?;
    let mut entries = Vec::new();
    // The listing is read to its end (at most `budget` + 1 entries: one over is refused below) and closed before any folder below is opened, so a tree four
    // folders deep holds one descriptor for a folder at each level and one listing at a time, not a listing at each level as well.
    let listed = folder.entries().ok()?.take(budget.saturating_add(1)).collect::<Result<Vec<_>, _>>().ok()?;
    for entry in listed {
        if !accept(&entry) {
            return None;
        }
        *budget = budget.checked_sub(1)?;
        // A volume mounted inside a copy is another device: it is never part of the copy, and the copy is not pinned.
        if entry.dev != device {
            return None;
        }
        let below = if entry.kind == Kind::Folder {
            let Opened::Folder(inner) = folder.open_in(&entry.name) else { return None };
            if inner.identity().ok()? != entry.identity() {
                return None;
            }
            Some(tree_accepting(&inner, depth + 1, budget, device, accept)?)
        } else {
            None
        };
        entries.push(Pinned {
            id: entry.identity(),
            name: entry.name,
            below,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Some(Tree { id, entries })
}

/// The process number in a writer temporary's name, `.append-<16 hex>-<pid>-<attempt>.tmp` or `.d`; `None` for any other shape or a number past `u32`.
///
/// Restates the second number of `recto_core::save::writer_temp_shape`'s grammar, which says only whether a name has the shape.
pub(crate) fn temp_pid(name: &[u8]) -> Option<u32> {
    if !recto_core::save::writer_temp_shape(name) {
        return None;
    }
    let rest = name.strip_prefix(b".append-")?;
    let rest = rest.strip_suffix(b".tmp").or_else(|| rest.strip_suffix(b".d"))?;
    let mut parts = rest.get(17..)?.split(|b| *b == b'-');
    std::str::from_utf8(parts.next()?).ok()?.parse().ok()
}
