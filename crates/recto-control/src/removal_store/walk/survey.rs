//! Every store a removal acts on, surveyed once and pinned (`docs/design/removal.md` §10, "Command slice part 2 as built").
//!
//! [`survey_for_removal`] reads the ledger and runs each adapter in a fixed order over one [`Survey`], collecting one [`Pins`]; [`barrier_pins`] is the one
//! place where an artifact's identity (device, inode, kind) becomes the record's `Pin` (the position of its volume, inode, kind) and where the record's list
//! of volume UUIDs is made. **Reads only**, and it lists folders: call it off the UI thread (a stalled volume stalls a listing).

use crate::removal_store::purge::Pins;
use crate::removal_store::{
    ledger, survey_backups_pinned, survey_caches_to_clear, survey_journals_pinned, survey_legacy_sessions, survey_library, survey_record_pinned,
    survey_update_copy, survey_writer_temps,
};
use crate::state::StatePaths;
use recto_core::removal::{
    Artifact, DESIGN_LIMITS, FileVersion, LEDGER_LIMITS, Lineage, Pin, PinKind, Refusal, Store, Survey, Surveyed, TargetMode, lineage, needs_pin,
};
use recto_platform::FileStamp;
use recto_platform::folder::{Folder, Kind, Opened};
use std::path::{Path, PathBuf};

/// Where a removal's stores are, for one state folder.
#[derive(Clone, Copy, Debug)]
pub struct Where<'a> {
    pub state_root: &'a Path,
    pub backups: &'a Path,
    pub corpus: &'a Path,
    pub contents: &'a Path,
}

impl<'a> Where<'a> {
    /// `backups` is `host::backups_folder(paths)`, which the caller owns.
    pub fn of(paths: &'a StatePaths, backups: &'a Path) -> Self {
        Self {
            state_root: &paths.root,
            backups,
            corpus: &paths.corpus,
            contents: &paths.generated,
        }
    }
}

/// What a removal's survey found: the survey, the pins of every target artifact, and the document as it was looked at.
#[derive(Debug)]
pub struct Inventoried {
    pub surveyed: Surveyed,
    pub pins: Pins,
    /// The document's real path.
    pub canonical: PathBuf,
    pub version: FileVersion,
    /// The volumes of the roots, taken before the adapters ran and again after, and the same both times: what `barrier_pins` is given, never a fresh look.
    pub volumes: Vec<Volume>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SurveyError {
    /// The file is no longer what it was when it was asked about.
    Changed,
    Refused(Refusal),
    /// The roots' volumes were not the same before the adapters ran as after (a disk came or went, or a root was swapped): the pins can't be trusted to
    /// name one volume each.
    VolumesChanged,
}

/// Every store a removal acts on, for the document at `document` as it was when asked (`stamp`). Reads only; off the UI thread.
pub fn survey_for_removal(at: &Where<'_>, document: &Path, stamp: FileStamp, mode: TargetMode) -> Result<Inventoried, SurveyError> {
    survey_taking(at, document, stamp, mode, &|| volumes_of(at))
}

/// `survey_for_removal`, with how the volumes are taken given: it is taken before the adapters run and again after, and the two must be the same.
pub(super) fn survey_taking(
    at: &Where<'_>,
    document: &Path,
    stamp: FileStamp,
    mode: TargetMode,
    take: &dyn Fn() -> Vec<Volume>,
) -> Result<Inventoried, SurveyError> {
    let (canonical, version) = ledger::canonical_version(document, stamp).ok_or(SurveyError::Changed)?;
    let ledger = ledger::read(at.state_root);
    let lineage = lineage(&ledger, version, &canonical, &LEDGER_LIMITS).map_err(SurveyError::Refused)?;
    let before = take();
    let (surveyed, pins) = survey_lineage(at, &lineage, mode).map_err(SurveyError::Refused)?;
    if take() != before {
        return Err(SurveyError::VolumesChanged);
    }
    Ok(Inventoried {
        surveyed,
        pins,
        canonical,
        version,
        volumes: before,
    })
}

/// The adapters alone, over a lineage the caller made: for the tests and for `survey_for_removal`.
///
/// The order is the coverage test's; it changes no id (`finish` sorts them). The legacy-session, update-copy and writer-temp surveys are not pinned: in a
/// removal their target-side entries are always `Unknown`, so the plan refuses before any pin would be asked for.
pub(crate) fn survey_lineage(at: &Where<'_>, lineage: &Lineage<'_>, mode: TargetMode) -> Result<(Surveyed, Pins), Refusal> {
    let mut survey = Survey::new(&DESIGN_LIMITS);
    let mut pins = Pins::default();
    survey.history(lineage);
    survey_journals_pinned(at.state_root, lineage, mode, &mut survey, &mut pins)?;
    survey_backups_pinned(at.backups, lineage, mode, &mut survey, &mut pins)?;
    survey_record_pinned(at.state_root, lineage, mode, &mut survey, &mut pins)?;
    survey_legacy_sessions(at.state_root, lineage, mode, &mut survey)?;
    survey_update_copy(at.state_root, lineage, mode, &mut survey)?;
    survey_writer_temps(lineage, &mut survey)?;
    survey_caches_to_clear(at.corpus, at.contents, &mut survey, &mut pins)?;
    survey_library(&mut survey);
    Ok((survey.finish()?, pins))
}

/// One volume a root is on: its device now, and its UUID if it has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    pub dev: u64,
    pub uuid: Option<[u8; 16]>,
}

/// The volumes of `at`'s four roots, in the order state root, backups, corpus, contents, each device once, with the UUID read from the folder held (not
/// by its path, which a swapped link could lead to another disk). A root that isn't a folder of ours (missing, another's, or a link) is left out, and a
/// pin on it is then `NoVolume`. A device seen twice with two UUIDs has none.
pub fn volumes_of(at: &Where<'_>) -> Vec<Volume> {
    volumes_from([at.state_root, at.backups, at.corpus, at.contents].into_iter().filter_map(|root| {
        let Opened::Folder(folder) = Folder::open(root) else { return None };
        Some((folder.identity().ok()?.dev, folder.volume_identity()))
    }))
}

/// `volumes_of` from what each root held: its device and UUID. The first of a device is kept; a later one with another UUID takes the UUID away, so the
/// volume can't be told from another and its pins are refused.
pub(super) fn volumes_from(roots: impl Iterator<Item = (u64, Option<[u8; 16]>)>) -> Vec<Volume> {
    let mut volumes: Vec<Volume> = Vec::with_capacity(4);
    for (dev, uuid) in roots {
        match volumes.iter_mut().find(|v| v.dev == dev) {
            Some(seen) if seen.uuid != uuid => seen.uuid = None,
            Some(_) => {}
            None => volumes.push(Volume { dev, uuid }),
        }
    }
    volumes
}

/// Why a pin could not be made. Names a store, never a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinsRefused {
    /// A target artifact the plan acts on was not pinned by its survey.
    Unpinned(Store),
    /// Its device is on no known volume, or the volume has no UUID of its own to find it by at a resume.
    NoVolume(Store),
    /// It is a link or a pipe, or has no inode.
    BadKind(Store),
    /// Two volumes in use have one UUID (a disk and its copy mounted together): the record couldn't tell them apart.
    SameVolumeTwice,
}

/// What `barrier_pins` makes: the pins in plan order and the volume UUIDs they refer to by position.
pub type BarrierPins = (Vec<Option<Pin>>, Vec<[u8; 16]>);

/// One pin per artifact in plan order (`Some` exactly where `needs_pin`), and the UUIDs those pins' roots are, in `volumes`' order, only the used ones.
/// This is the one place an identity becomes a `Pin`.
pub fn barrier_pins(surveyed: &Surveyed, pins: &Pins, volumes: &[Volume]) -> Result<BarrierPins, PinsRefused> {
    let artifacts = surveyed.inventory().artifacts();
    // Each pin as (position in `volumes`, inode, kind), and which volumes are used.
    let mut found: Vec<Option<(usize, u64, PinKind)>> = Vec::with_capacity(artifacts.len());
    let mut used = vec![false; volumes.len()];
    for artifact in artifacts {
        found.push(if needs_pin(artifact) {
            let (volume, inode, kind) = one(surveyed, pins, volumes, artifact)?;
            used[volume] = true;
            Some((volume, inode, kind))
        } else {
            None
        });
    }
    // A used volume's root is its place among the used ones, in `volumes`' order.
    let mut root_of = vec![0u8; volumes.len()];
    let mut roots: Vec<[u8; 16]> = Vec::with_capacity(volumes.len());
    for (at, volume) in volumes.iter().enumerate().filter(|(at, _)| used[*at]) {
        let Some(uuid) = volume.uuid else { continue }; // every used volume has one: `one` refused the rest
        if roots.contains(&uuid) {
            return Err(PinsRefused::SameVolumeTwice);
        }
        root_of[at] = roots.len() as u8; // at most four volumes
        roots.push(uuid);
    }
    let pins = found
        .into_iter()
        .map(|pin| {
            pin.map(|(volume, inode, kind)| Pin {
                root: root_of[volume],
                inode,
                kind,
            })
        })
        .collect();
    Ok((pins, roots))
}

/// The volume (a position in `volumes`), inode and kind one artifact is pinned at, or why it can't be.
fn one(surveyed: &Surveyed, pins: &Pins, volumes: &[Volume], artifact: &Artifact) -> Result<(usize, u64, PinKind), PinsRefused> {
    let store = artifact.store;
    let (_, key) = surveyed.key(artifact.id).ok_or(PinsRefused::Unpinned(store))?;
    let identity = pins.get(&key).ok_or(PinsRefused::Unpinned(store))?;
    let volume = volumes
        .iter()
        .position(|v| v.dev == identity.dev && v.uuid.is_some())
        .ok_or(PinsRefused::NoVolume(store))?;
    let kind = match identity.kind {
        Kind::File => PinKind::File,
        Kind::Folder => PinKind::Folder,
        Kind::Link | Kind::Other => return Err(PinsRefused::BadKind(store)),
    };
    if identity.ino == 0 {
        return Err(PinsRefused::BadKind(store));
    }
    Ok((volume, identity.ino, kind))
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
