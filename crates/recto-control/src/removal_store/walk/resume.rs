//! Resume and abandon (`docs/design/removal.md` §10, "Command slice part 5 as built"): the two ways out of a record a stopped walk left, **as mechanisms only**.
//! **Resume** walks the rest of the plan from the record; **abandon** takes away a record under which nothing was done. Who may call either, and what a window says,
//! are part 7's (behind owner question B); nothing here reads `facts.actor`, checks a level or has words, and nothing in production calls it. A refusal is typed.
//!
//! **Two kinds of resume, one core.** [`resume`] is for a new process (after a crash or a quit): the record is found through the gate and reopened. [`resume_stuck`]
//! is for a [`Stuck`] this process kept: its `Held` is the record. Both then do the same: read the walk's place from the record, **classify the target before
//! anything is done** ([`standing`], by identity, never by path, name or page count), take the leases beside the record, take **the seven holds again** (holds are
//! per process; none of them is acknowledged in `Progress`, since the record has them), and walk on with part 4's loop ([`walk_resumed`]).
//!
//! **A resume that refuses before its first step lets everything go,** the `Held` included (its token is given back). The record stays on the disk. The store's gate
//! (cleared by the hold's drop, then reading `Pending`) and the caches' lease (back to `Gated`) refuse every writer as they did at the launch, so nothing protects
//! less. A resume whose walk then stops is [`ResumeStop::Walk`], whose `Stuck` the caller keeps for the process's life, as a fresh walk's.
//!
//! **What the record doesn't hold is never guessed.** A Save As record has the target's path and no path for the source (the record's format has none), and a
//! ledger's `At` link is only a hint a stale one could make a survey look at the wrong place and pass: so a Save As resume that still has `VerifyRetired` ahead is
//! refused [`ResumeStop::SourceUnknown`], with no ledger lookup. Today no Save As removal can be begun (D5), so this costs nothing real; the record carries the
//! path in a later format before D5 allows one (PLAN). A `Stuck` knows its own path and says it.
//!
//! **The Mac only:** the record's store is.

use super::after::Installed;
use super::survey::Volume;
use recto_core::removal::{BarrierFacts, FileVersion, TargetMode};
use recto_platform::FileStamp;
use std::path::Path;

/// What is at a path, as D4/D5's port reads it by its descriptor: nothing, a file (its stamp, its volume's UUID, its SHA-256), or something it can't read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    Missing,
    File { stamp: FileStamp, volume: Option<[u8; 16]>, sha: [u8; 32] },
    Unreadable,
}

/// D4/D5's: what is at a path. A port, so the resume is tested over a test reader and D4/D5 fill it.
pub trait Look {
    fn look(&mut self, path: &Path) -> Seen;
}

/// What the files say about where a resume stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// The install has not happened: the source is where it was and the candidate is there.
    GoOn,
    /// The target is the candidate: the install happened (its slot may or may not have been written).
    Installed(Installed),
    /// The files are not what the record says they must be. Nothing is done, and recovery is needed.
    Uncertain(Uncertain),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uncertain {
    /// The install is acknowledged, but the target is not the candidate.
    TargetNotCandidate,
    /// The install is not acknowledged and the target is not the candidate, but the candidate is not there (or is another file).
    CandidateGone,
    /// A Save whose target is not the source any more (and is not the candidate).
    SourceChanged,
    Unreadable,
}

/// Whether `seen` is the file `version` names: by its volume, inode, size and time. (The candidate is also named by its SHA-256; see `is_candidate`.)
fn is(seen: &Seen, version: FileVersion) -> bool {
    matches!(seen, Seen::File { stamp, volume, .. } if FileVersion::new(*stamp, *volume) == version)
}

/// Whether `seen` is the candidate the record names: its version **and** its SHA-256. A path, a name and a page count never decide.
fn is_candidate(seen: &Seen, facts: &BarrierFacts) -> bool {
    is(seen, facts.candidate) && matches!(seen, Seen::File { sha, .. } if *sha == facts.candidate_sha)
}

/// Pure: what the files are, against what the record says they must be. `installed` is `InstallTarget` acknowledged in the record; `target` is what is at the
/// record's target path and `candidate` what is at the candidate's place (the target's folder and `facts.candidate_name`).
///
/// A target that is the candidate is `Installed` whatever the record says (the install's rename landed before its slot did). Otherwise an acknowledged install
/// is uncertain; and an install not yet made needs the candidate to be there and, for a Save, the target to be the source (a Save As onto anything goes on: the
/// install port checks what it replaces).
pub fn standing(mode: TargetMode, installed: bool, target: Seen, candidate: Seen, facts: &BarrierFacts) -> Standing {
    if target == Seen::Unreadable || candidate == Seen::Unreadable {
        return Standing::Uncertain(Uncertain::Unreadable);
    }
    if is_candidate(&target, facts) {
        let Seen::File { stamp, .. } = target else { unreachable!("a candidate is a file") };
        return Standing::Installed(Installed { stamp, replaced: None });
    }
    if installed {
        return Standing::Uncertain(Uncertain::TargetNotCandidate);
    }
    if !is_candidate(&candidate, facts) {
        return Standing::Uncertain(Uncertain::CandidateGone);
    }
    match mode {
        TargetMode::Save if is(&target, facts.source) => Standing::GoOn,
        TargetMode::Save => Standing::Uncertain(Uncertain::SourceChanged),
        TargetMode::SaveAs => Standing::GoOn,
    }
}

/// Pure: each UUID in `roots` on **exactly one** device of the mount table, as a [`Volume`] in `roots`' order. `None` if one is on none or on two (a disk and its
/// copy attached together, or a disk gone), or the table couldn't be read. The table is `real_volumes_mounted`, which leaves out snapshot mounts (a Time Machine
/// local snapshot carries its volume's UUID under another device).
pub fn volumes_by_uuid(roots: &[[u8; 16]], mounts: Option<&[(u64, [u8; 16])]>) -> Option<Vec<Volume>> {
    let mounts = mounts?;
    roots
        .iter()
        .map(|uuid| {
            let mut on = mounts.iter().filter(|(_, mounted)| mounted == uuid);
            match (on.next(), on.next()) {
                (Some((dev, _)), None) => Some(Volume { dev: *dev, uuid: Some(*uuid) }),
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
