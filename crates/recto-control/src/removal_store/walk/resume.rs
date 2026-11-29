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

use super::after::{Finished, Holding, InSession, Install, Installed, Stuck, walk_resumed};
use super::begin::{Begun, CandidateFile, Watch, mounts, walkable};
use super::survey::{Inventoried, Volume, Where};
use crate::caches_lease::CachesLease;
use crate::record_store::RemovalHold;
use crate::removal_store::barrier::{self, AbandonError, Held};
use crate::removal_store::gate::{self, Withheld};
use crate::removal_store::leftovers::leases::{Busy, Leases, Outside};
use crate::removal_store::purge::Pins;
use crate::removal_store::quiesce::{self, Quieting, Writers};
use recto_core::removal::{BarrierFacts, Effect, FileVersion, Recorded, Store, TargetMode, Writer};
use recto_platform::FileStamp;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What is at a path, as D4/D5's port reads it by its descriptor: nothing, a file (its stamp, its volume's UUID, its SHA-256), or something it can't read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    Missing,
    File {
        stamp: FileStamp,
        volume: Option<[u8; 16]>,
        sha: [u8; 32],
    },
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
        let Seen::File { stamp, .. } = target else {
            unreachable!("a candidate is a file")
        };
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

/// Why a resume went no further. Every one before [`ResumeStop::Walk`] changed nothing and let everything go (the record stays, and the gate and the lease
/// withhold as at the launch). It carries no path and no name; its words are part 7's.
#[derive(Debug)]
pub enum ResumeStop {
    /// No record is there.
    Nothing,
    /// A record is there but no slot is written: nothing was purged, and it is abandoned, not resumed ([`abandon`]).
    NotBegun,
    /// This process holds a walk of a record already (a kept [`Stuck`]): [`resume_stuck`] continues that one.
    InHand,
    /// Something is at the record's name that isn't a record this can act on (damaged, too new, not ours; or, for a kept walk, another plan's).
    NotOurs(Withheld),
    /// The record couldn't be reopened.
    Reopen(AbandonError),
    /// The record's plan has a step the walk can't do ([`walkable`]).
    NotWalkable(Store),
    /// A volume the record names isn't mounted exactly once (or the mount table couldn't be read).
    Volumes,
    /// A Save As record has no path for its source, and `VerifyRetired` still needs it.
    SourceUnknown,
    /// The files are not what the record says they must be: recovery is needed. Nothing was done.
    Uncertain(Uncertain),
    /// A lease isn't had.
    Busy(Busy),
    /// A writer couldn't be held again.
    Quiet(quiesce::Refused),
    /// A kept walk was refused before anything was let go: the reason, and the [`Stuck`] handed back whole (its holds are all still there).
    Kept(Box<ResumeStop>, Box<Stuck>),
    /// The walk stopped past its first step: nothing was undone, and the holds are in the [`Stuck`] for the process's life.
    Walk(Box<Stuck>),
}

/// Why an abandon didn't.
#[derive(Debug, PartialEq, Eq)]
pub enum AbandonStop {
    Nothing,
    /// This process holds a walk of a record already.
    InHand,
    NotOurs(Withheld),
    /// A slot is written, so a step may have run: only going forward is safe, and the record stays.
    RecoveryRequired,
    Failed(AbandonError),
}

/// What a kept [`Stuck`] knows that a record doesn't: the source's path, and what the install said (the file it replaced, for a Save As).
struct Kept {
    canonical: PathBuf,
    installed: Option<Installed>,
}

/// The ports and places of one resume, borrowed for its whole length.
struct Resuming<'a> {
    at: &'a Where<'a>,
    outside: Outside,
    writers: &'a Writers<'a>,
    look: &'a mut dyn Look,
    install: &'a mut dyn Install,
    session: &'a mut dyn InSession,
    watch: &'a mut dyn Watch,
}

/// A resume of the record at `at.state_root`, in a process that holds no walk of it.
#[allow(clippy::too_many_arguments)]
pub fn resume(
    at: &Where<'_>,
    outside: Outside,
    writers: &Writers<'_>,
    look: &mut dyn Look,
    install: &mut dyn Install,
    session: &mut dyn InSession,
    watch: &mut dyn Watch,
) -> Result<Finished, Box<ResumeStop>> {
    let recorded = match gate::pending(at.state_root) {
        Ok(Some(recorded)) => recorded,
        Ok(None) => return Err(Box::new(ResumeStop::Nothing)),
        Err(withheld) => return Err(Box::new(ResumeStop::NotOurs(withheld))),
    };
    let held = reopen(at.state_root, &recorded)?;
    Resuming {
        at,
        outside,
        writers,
        look,
        install,
        session,
        watch,
    }
    .go_on(&recorded, held, None)
}

/// The same, for a [`Stuck`] this process kept: its holds are let go first and taken again; its `Held` is the record (or, after a failed `Held::retire`, the record
/// is looked for, and if it is gone the walk is finished).
///
/// **The record is looked at before anything is let go** (read only): a refusal there is [`ResumeStop::Kept`], which hands the `Stuck` back whole.
#[allow(clippy::too_many_arguments)]
pub fn resume_stuck(
    stuck: Box<Stuck>,
    at: &Where<'_>,
    outside: Outside,
    writers: &Writers<'_>,
    look: &mut dyn Look,
    install: &mut dyn Install,
    session: &mut dyn InSession,
    watch: &mut dyn Watch,
) -> Result<Finished, Box<ResumeStop>> {
    let kept_whole = |stuck: Box<Stuck>, why: ResumeStop| Box::new(ResumeStop::Kept(Box::new(why), stuck));
    // Another root's `at`, or a record that has gone from the name, is looked for before any look at a disk that isn't the walk's.
    if stuck.held.as_ref().is_some_and(|held| !held.is_at(at.state_root)) {
        return Err(kept_whole(stuck, ResumeStop::NotOurs(Withheld::Pending)));
    }
    let found = match gate::pending_of(at.state_root, stuck.plan.digest()) {
        Ok(found) => found,
        Err(withheld) => return Err(kept_whole(stuck, ResumeStop::NotOurs(withheld))),
    };
    match (&stuck.held, &found, &stuck.holding, stuck.installed) {
        (Some(held), Some(recorded), _, _) if recorded.layout() == held.layout() => {}
        (Some(_), _, _, _) => return Err(kept_whole(stuck, ResumeStop::NotOurs(Withheld::Pending))),
        // The retirement failed and the record is there: reopened below, whatever the install said.
        (None, Some(_), _, _) => {}
        // The retirement failed and the record is gone: finished, but only a walk that got to the store's hold alone and installed can say so.
        (None, None, Holding::Store(_), Some(_)) => {}
        (None, None, _, _) => return Err(kept_whole(stuck, ResumeStop::NotBegun)),
    }
    let Stuck {
        held,
        holding,
        inventoried,
        installed,
        ..
    } = *stuck;
    let kept = Kept {
        canonical: inventoried.canonical,
        installed,
    };
    // After a failed `Held::retire` there is no `Held`, and the store's hold is what a finished walk hands back, so it is taken out before the rest is let go.
    let mut store_hold = None;
    match (&held, holding) {
        (None, Holding::Store(hold)) => store_hold = Some(hold),
        // The queues' holds, the caches' lock and the leases: let go first, so they are taken again below (the store's gate and the lease's still read the record).
        (_, other) => drop(other),
    }
    let mut resuming = Resuming {
        at,
        outside,
        writers,
        look,
        install,
        session,
        watch,
    };
    match (held, found) {
        (Some(held), Some(recorded)) => resuming.go_on(&recorded, held, Some(kept)),
        // The retirement failed, and the record is gone after all: the walk is finished, and the caches' lease looks at the gate again.
        (None, None) => match (store_hold, kept.installed) {
            (Some(store_hold), Some(installed)) => {
                if let Some(lease) = writers.lease {
                    lease.look_again();
                }
                Ok(Finished { store_hold, installed })
            }
            _ => unreachable!("checked before anything was let go"),
        },
        // The retirement failed and the record is there: it is reopened like any other (the store's hold goes first, so it is taken again).
        (None, Some(recorded)) => {
            drop(store_hold);
            let held = reopen(at.state_root, &recorded)?;
            resuming.go_on(&recorded, held, Some(kept))
        }
        (Some(_), None) => unreachable!("checked before anything was let go"),
    }
}

/// Takes away a record under which nothing was done (no slot written), and looks at the caches' lease again. The store's hold isn't abandon's: a launch whose
/// session was withheld keeps its cached gate until its next load (owner question A, part 7).
pub fn abandon(at: &Where<'_>, lease: Option<&Arc<CachesLease>>) -> Result<(), AbandonStop> {
    let recorded = match gate::pending(at.state_root) {
        Ok(Some(recorded)) => recorded,
        Ok(None) => return Err(AbandonStop::Nothing),
        Err(withheld) => return Err(AbandonStop::NotOurs(withheld)),
    };
    barrier::abandon(at.state_root, &recorded).map_err(|error| match error {
        AbandonError::Busy => AbandonStop::InHand,
        AbandonError::RecoveryRequired => AbandonStop::RecoveryRequired,
        other => AbandonStop::Failed(other),
    })?;
    if let Some(lease) = lease {
        lease.look_again();
    }
    Ok(())
}

fn reopen(root: &Path, recorded: &Recorded) -> Result<Held, Box<ResumeStop>> {
    barrier::reopen(root, recorded).map_err(|error| {
        Box::new(match error {
            AbandonError::Busy => ResumeStop::InHand,
            other => ResumeStop::Reopen(other),
        })
    })
}

impl Resuming<'_> {
    /// The core both resumes share: the walk's place from the record, the target classified, the leases, the seven holds again, and the walk on. Every refusal
    /// before the walk drops `held` (its token goes back) and everything taken, and leaves the record.
    fn go_on(&mut self, recorded: &Recorded, held: Held, kept: Option<Kept>) -> Result<Finished, Box<ResumeStop>> {
        let stop = |stop: ResumeStop| Box::new(stop);
        let (plan, progress) = recorded.resume().map_err(|_| stop(ResumeStop::NotBegun))?;
        walkable(&plan).map_err(|store| stop(ResumeStop::NotWalkable(store)))?;
        let facts = recorded.facts().clone();
        let mode = plan.request().mode();
        // The source's path: a kept walk knows it; for a Save it is the target's own; for a Save As the record has none, and a ledger's link is only a hint a stale
        // one could make a survey look at the wrong place and pass. Past `VerifyRetired` nothing reads it, so the target's stands in.
        let canonical = match (&kept, mode) {
            (Some(kept), _) => kept.canonical.clone(),
            (None, TargetMode::SaveAs) if !progress.past(&plan, Effect::VerifyRetired) => return Err(stop(ResumeStop::SourceUnknown)),
            (None, _) => facts.target.clone(),
        };
        // By UUID and without snapshots, before the leases and the holds: a stalled disk must not hold every writer.
        let volumes = volumes_by_uuid(&facts.roots, mounts(&*self.watch).as_deref()).ok_or_else(|| stop(ResumeStop::Volumes))?;
        let installed = self.classify(&facts, mode, progress.past(&plan, Effect::InstallTarget), kept.and_then(|kept| kept.installed))?;

        let leases = Leases::take_resuming(self.at.state_root, self.outside, &held).map_err(|busy| stop(ResumeStop::Busy(busy)))?;
        // The record store's hold, beside the record: the walk's own, then acknowledged by the `Quiesce(Journals)` step below.
        let hold = RemovalHold::resuming(self.writers.store, &held).map_err(|why| {
            stop(ResumeStop::Quiet(quiesce::Refused {
                writer: Writer::Journals,
                why: quiesce::Why::Record(why),
            }))
        })?;
        let mut quieting = Quieting::resuming(leases, self.watch.quiesce_limit(), hold);
        // The seven writers again, in the plan's order and outside `Progress` (the record has them acknowledged already).
        for step in plan.steps() {
            if let Effect::Quiesce(writer) = step.effect() {
                quieting.ack(writer, self.writers).map_err(|refused| stop(ResumeStop::Quiet(refused)))?;
            }
        }

        let folder = facts.target.parent().map(Path::to_path_buf).unwrap_or_default();
        let begun = Begun {
            plan,
            progress,
            held,
            quieting,
            inventoried: Inventoried {
                surveyed: recorded.surveyed(),
                // Not read past the barrier: the steps that remain take their pins from the record's facts.
                pins: Pins::default(),
                canonical,
                version: facts.source,
                volumes,
            },
            candidate: CandidateFile {
                name: facts.candidate_name.clone().into_os_string(),
                version: facts.candidate,
                sha: facts.candidate_sha,
            },
            facts,
            folder,
        };
        walk_resumed(begun, installed, self.at, self.writers, self.install, self.session, self.watch).map_err(|stuck| stop(ResumeStop::Walk(stuck)))
    }

    /// What the files are, before anything is done: `None` to go on from the install, or what the install did if it did it already (what a kept walk knows
    /// of it, if it is the same file).
    fn classify(&mut self, facts: &BarrierFacts, mode: TargetMode, install_acked: bool, told: Option<Installed>) -> Result<Option<Installed>, Box<ResumeStop>> {
        // A record whose target has no folder is a stranger's: the candidate can't be found.
        let Some(folder) = facts.target.parent() else {
            return Err(Box::new(ResumeStop::Uncertain(Uncertain::CandidateGone)));
        };
        let target = self.look.look(&facts.target);
        let candidate = self.look.look(&folder.join(&facts.candidate_name));
        match standing(mode, install_acked, target, candidate, facts) {
            Standing::GoOn => Ok(None),
            Standing::Installed(seen) => Ok(Some(told.filter(|told| told.stamp == seen.stamp).unwrap_or(seen))),
            Standing::Uncertain(why) => Err(Box::new(ResumeStop::Uncertain(why))),
        }
    }
}

#[cfg(test)]
mod tests;
