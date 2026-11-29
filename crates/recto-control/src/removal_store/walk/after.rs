//! The second half of a removal's walk, from the barrier to the record's retirement (`docs/design/removal.md` §10, "Command slice part 4 as built").
//!
//! [`walk_on`] takes a [`Begun`] (the record on the drive with slot 0, every writer held, nothing deleted) and does every step after `PersistBarrier`, in the
//! plan's order: the purges and rewrites of `RETENTION_ORDER`, `VerifyRetired`, `MarkNoReturn`, `InstallTarget`, `ReadBackTarget`, `CleanSession`, `VerifyFinal`,
//! `MarkComplete`, `PublishInvalidation`, `ReleaseLeases` and `RetireBarrier`. **Each step's act comes first and its slot after it** ([`Held::acknowledge`] writes
//! and flushes the slot, and only then acknowledges), so a kill between the two leaves a step to do again, never a slot for what wasn't done.
//!
//! **Two ports.** [`Install`] is D4/D5's: it puts the candidate in place and reads it back. [`InSession`] is the app's (part 6): the session record's rewrite, the
//! Find text and the session made clean, each written through the record store's hold. The tests fill both with fakes.
//!
//! **Past the barrier the walk only goes forward or stops where it is.** A stop never undoes anything: no purge is retried, no file put back, no hold let go. It
//! hands everything it holds back as a [`Stuck`], for the process's life (part 7); resume, and the classify a resume needs, are part 5's. Nothing in production
//! calls [`walk_on`] yet: there is no command, QA verb, word or event here, and a stop is a typed [`Failed`] whose words are part 7's.
//!
//! **What is let go, and when.** `ReleaseLeases` lets go of everything but the record store's hold ([`Quieting::into_history`]): the queues, the caches' exclusive
//! lock and the leases. The hold stays until the record is gone (`RetireBarrier`), since its drop lets the store read the disk again and a store that read it while the
//! record was still there would cache `Pending` and refuse every write for the rest of the process's life. After the record is retired the caches' lease looks at
//! the gate again (`CachesLease::look_again`), and [`Finished`] hands the store's hold to the caller, who drops it (the store then writes) or keeps it (a launch
//! whose session was withheld: owner question A, parts 5 and 7).
//!
//! **Where it runs:** the removal command's own thread, never the UI's, holding no session lock.
//!
//! **The Mac only:** the record's store is.

use super::begin::{Begun, CandidateFile, CandidateRefused, Moment, Watch};
use super::survey::{Inventoried, Where, survey_lineage};
use crate::record_store::RemovalHold;
use crate::removal_store::barrier::{AckError, Held};
use crate::removal_store::quiesce::{Quieting, Writers};
use crate::removal_store::{CacheRoots, HistoryRoots, PurgeStop, Purged, VolumeNow, ack as purge_ack, caches_are_clear, ledger, purge_caches, purge_history};
use recto_core::removal::{
    Ack, ArtifactKey, BarrierFacts, Effect, FileVersion, LEDGER_LIMITS, OrderError, Owner, Pin, Plan, Progress, Step, Store, TargetMode, lineage, wanted,
};
use recto_platform::FileStamp;
use std::path::{Path, PathBuf};

/// What `InstallTarget` did: the target's stamp now, and the stamp of the file it replaced (a Save As over another file; `None` for a new file and a Save).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Installed {
    pub stamp: FileStamp,
    pub replaced: Option<FileStamp>,
}

/// D4/D5's: puts the candidate in place, and reads it back. How it installs is theirs (owner question C: rule 5).
pub trait Install {
    /// Puts the candidate `file` (in `folder`) at `target`, after checking the source is still `source` and the candidate still `file`. Never anything else.
    fn install(&mut self, folder: &Path, file: &CandidateFile, target: &Path, source: FileVersion) -> Result<Installed, CandidateRefused>;
    /// The file at `target` is the candidate: its inode, size, time and SHA-256.
    fn read_back(&mut self, target: &Path, file: &CandidateFile) -> Result<FileStamp, CandidateRefused>;
}

/// The app's (part 6): the three steps that are the session's, each written through the record store's hold. An `Ack` other than `Done` stops the walk.
pub trait InSession {
    /// `Rewrite(SessionRecord)`: the slots `wanted` names (by key and pin) no longer name the target's history.
    fn rewrite_record(&mut self, wanted: &[(ArtifactKey, Pin)], hold: &RemovalHold) -> Ack;
    /// `ClearFindText`: the remembered Find search is gone, in memory and in both slots (owner, 2026-11-25).
    fn clear_find(&mut self, hold: &RemovalHold) -> Ack;
    /// `CleanSession`: every tab whose file has the source's inode is at `installed`, with a clean history (Save); for a Save As, as part 6 decides.
    fn clean_session(&mut self, mode: TargetMode, source_inode: u64, installed: FileStamp, hold: &RemovalHold) -> Ack;
    /// `VerifyFinal`'s part: the slots name no history of the source's and no Find text.
    fn verify(&mut self) -> bool;
}

/// The walk done: the record is retired. `store_hold` is the record store's hold, still on: **dropping it lets the store write again** (and the next write reads
/// the disk, which now has no record). A launch whose session was withheld keeps it (owner question A, parts 5 and 7).
#[must_use]
#[derive(Debug)]
pub struct Finished {
    pub store_hold: RemovalHold,
    pub installed: Installed,
}

/// What a stop past the barrier holds, for the process's life: everything, or (from `ReleaseLeases` on) only the record store's hold.
#[derive(Debug)]
pub enum Holding {
    All(Box<Quieting>),
    Store(RemovalHold),
}

/// A walk stopped past the barrier: nothing was undone. Its record stays, and the gate withholds at the next launch.
///
/// `held` is `None` only after `Held::retire` failed (it consumes the `Held`): the record may or may not be gone then, and recovery is needed (part 7).
/// `installed` is what `InstallTarget` did, if it did it (a resume of this walk in this process needs it for `ReadBackTarget` and `CleanSession`).
#[must_use]
#[derive(Debug)]
pub struct Stuck {
    pub at: Effect,
    pub why: Failed,
    pub plan: Plan,
    pub progress: Progress,
    pub held: Option<Held>,
    pub holding: Holding,
    pub inventoried: Inventoried,
    pub facts: BarrierFacts,
    pub candidate: CandidateFile,
    pub folder: PathBuf,
    pub installed: Option<Installed>,
}

/// Why a walk stopped past the barrier. Names a store, never a path.
#[derive(Debug, PartialEq, Eq)]
pub enum Failed {
    /// The record has no keys or no pins for what the step acts on (a bug, or a stranger's record).
    NoWanted(Store),
    /// The step's volume is not among the survey's, or has no UUID the record's roots name.
    NoVolume(Store),
    /// A purge refused or stopped: what an unlink before the stop removed stays gone, and a resume counts it as already gone.
    Purge(Store, PurgeStop),
    /// `VerifyRetired` found something of the target's in this store, or couldn't look.
    Retired(Store),
    /// The caches are not clear when the plan says they are.
    CachesNotClear,
    Install(CandidateRefused),
    ReadBack(CandidateRefused),
    /// The session's port said no at this step.
    Session(Effect),
    /// A purge removed what it was asked to but a folder that lost a name was not synced, so the step is not durable.
    NotSynced(Store),
    /// The step's slot was not written, or not flushed.
    Slot(AckError),
    /// The walk's own order was broken (a proof missing, a step not next): a bug.
    Order(OrderError),
    /// A step the walk can't do: a plan `walkable` should have refused.
    NotWalkable(Effect),
    /// The [`Watch`] said stop.
    Asked,
}

/// What the steps act with, borrowed for the whole walk.
struct Ctx<'a> {
    at: &'a Where<'a>,
    writers: &'a Writers<'a>,
    install: &'a mut dyn Install,
    session: &'a mut dyn InSession,
}

/// The walk's state between steps: a [`Begun`], and what the install did.
struct Walk {
    plan: Plan,
    progress: Progress,
    /// `None` only once `Held::retire` has taken it.
    held: Option<Held>,
    holding: Holding,
    inventoried: Inventoried,
    facts: BarrierFacts,
    candidate: CandidateFile,
    folder: PathBuf,
    installed: Option<Installed>,
}

/// Walks a [`Begun`] to the end: `Ok` has the record retired, `Err` has changed nothing more and holds everything (see [`Stuck`]).
pub fn walk_on(
    begun: Begun,
    at: &Where<'_>,
    writers: &Writers<'_>,
    install: &mut dyn Install,
    session: &mut dyn InSession,
    watch: &mut dyn Watch,
) -> Result<Finished, Box<Stuck>> {
    walk_resumed(begun, None, at, writers, install, session, watch)
}

/// [`walk_on`] for a [`Begun`] made from a record (a resume, `resume.rs`): `installed` is what the install did if it was done already (the target is the candidate),
/// so `InstallTarget` doesn't put it there twice. A fresh walk passes `None`.
pub fn walk_resumed(
    begun: Begun,
    installed: Option<Installed>,
    at: &Where<'_>,
    writers: &Writers<'_>,
    install: &mut dyn Install,
    session: &mut dyn InSession,
    watch: &mut dyn Watch,
) -> Result<Finished, Box<Stuck>> {
    let mut ctx = Ctx { at, writers, install, session };
    let mut walk = Walk::new(begun, installed);
    loop {
        match walk.progress.next(&walk.plan).map(|step| step.effect()) {
            Some(Effect::RetireBarrier) => return walk.retire(&ctx, watch),
            _ => walk = walk.step(&mut ctx, watch)?,
        }
    }
}

fn order() -> Failed {
    debug_assert!(false, "the walk's order was broken");
    Failed::Order(OrderError::OutOfOrder)
}

impl Walk {
    fn new(begun: Begun, installed: Option<Installed>) -> Self {
        // A resume whose record has `ReleaseLeases` acknowledged holds only the record store's hold from the start, as a walk that got there does.
        let released = begun
            .plan
            .steps()
            .iter()
            .position(|step| step.effect() == Effect::ReleaseLeases)
            .is_some_and(|at| (at as u32) < begun.progress.acked());
        let walk = Self {
            plan: begun.plan,
            progress: begun.progress,
            held: Some(begun.held),
            holding: Holding::All(Box::new(begun.quieting)),
            inventoried: begun.inventoried,
            facts: begun.facts,
            candidate: begun.candidate,
            folder: begun.folder,
            installed,
        };
        if released { walk.release() } else { walk }
    }

    /// Hands everything back, at `at`: the one place a [`Stuck`] is made. Nothing is let go.
    fn stuck(self, at: Effect, why: Failed) -> Box<Stuck> {
        Box::new(Stuck {
            at,
            why,
            plan: self.plan,
            progress: self.progress,
            held: self.held,
            holding: self.holding,
            inventoried: self.inventoried,
            facts: self.facts,
            candidate: self.candidate,
            folder: self.folder,
            installed: self.installed,
        })
    }

    /// One step: asked, acted, asked, its slot written, asked. A `false` from the watch, a step that failed, or a slot that wasn't written is a [`Stuck`] at it.
    fn step(mut self, ctx: &mut Ctx<'_>, watch: &mut dyn Watch) -> Result<Self, Box<Stuck>> {
        let Some(step) = self.progress.next(&self.plan) else {
            return Err(self.stuck(Effect::RetireBarrier, Failed::Order(OrderError::Finished)));
        };
        let (index, effect) = (self.progress.acked(), step.effect());
        if !watch.at(index, Moment::Before) {
            return Err(self.stuck(effect, Failed::Asked));
        }
        let acted = if effect == Effect::ReleaseLeases {
            // The one act that takes the walk's holds apart, so it takes the walk.
            if matches!(&self.holding, Holding::All(all) if all.store_hold().is_none()) {
                Err(order())
            } else {
                self = self.release();
                Ok(Ack::Done)
            }
        } else {
            self.act(&step, ctx)
        };
        let ack = match acted {
            Ok(ack) => ack,
            Err(why) => {
                // A step that failed writes no slot; it stops the progress, so nothing after it is acknowledged.
                if let Some(held) = &self.held {
                    let _ = held.acknowledge(&self.plan, &mut self.progress, index, Ack::Failed);
                }
                return Err(self.stuck(effect, why));
            }
        };
        if !watch.at(index, Moment::Acted) {
            return Err(self.stuck(effect, Failed::Asked));
        }
        let Some(held) = &self.held else { return Err(self.stuck(effect, order())) };
        // An act that was not durable never gets here (`durable` made it an `Err`), so `ack` is `Done` or a `DoneNotDurable` the step doesn't need durable.
        if let Err(error) = held.acknowledge(&self.plan, &mut self.progress, index, ack) {
            return Err(self.stuck(effect, Failed::Slot(error)));
        }
        if !watch.at(index, Moment::Acknowledged) {
            return Err(self.stuck(effect, Failed::Asked));
        }
        Ok(self)
    }

    /// The step's act, and the `Ack` it earns.
    fn act(&mut self, step: &Step, ctx: &mut Ctx<'_>) -> Result<Ack, Failed> {
        match step.effect() {
            effect @ Effect::Rewrite(Store::SessionRecord) => {
                let wanted = self.wanted(step, Store::SessionRecord)?;
                durable(effect, ctx.session.rewrite_record(&wanted, self.hold()?))
            }
            Effect::ClearFindText => durable(Effect::ClearFindText, ctx.session.clear_find(self.hold()?)),
            Effect::Purge(store @ (Store::Journal | Store::JournalVariant | Store::PageIds | Store::KeptPages | Store::SleepFile | Store::Backup)) => {
                self.purge_history_step(step, store, ctx.at)
            }
            Effect::Rewrite(store @ Store::CorpusAliases) | Effect::Purge(store @ (Store::CorpusText | Store::CorpusAgentPages | Store::GeneratedContents)) => {
                self.purge_caches_step(step, store, ctx.at)
            }
            Effect::VerifyRetired => self.verify_retired(ctx.at),
            // The slot is the act: `F_FULLFSYNC` is what marks the point of no return and the completion.
            Effect::MarkNoReturn | Effect::MarkComplete => Ok(Ack::Done),
            Effect::InstallTarget => self.install_step(ctx.install),
            Effect::ReadBackTarget => self.read_back_step(ctx.install),
            Effect::CleanSession => {
                let installed = self.installed.ok_or_else(order)?;
                let ack = ctx
                    .session
                    .clean_session(self.plan.request().mode(), self.facts.source.inode, installed.stamp, self.hold()?);
                durable(Effect::CleanSession, ack)
            }
            Effect::VerifyFinal => match caches_are_clear(ctx.at.corpus, ctx.at.contents) {
                Ok(true) if ctx.session.verify() => Ok(Ack::Done),
                Ok(true) => Err(Failed::Session(Effect::VerifyFinal)),
                _ => Err(Failed::CachesNotClear),
            },
            Effect::PublishInvalidation => self.publish_step(ctx.writers),
            // Taken apart by `step`, which owns the walk.
            Effect::ReleaseLeases => Ok(Ack::Done),
            effect => Err(Failed::NotWalkable(effect)),
        }
    }

    /// The keys and pins of what `step` acts on, from the record's facts and the survey the pins are from.
    fn wanted(&self, step: &Step, store: Store) -> Result<Vec<(ArtifactKey, Pin)>, Failed> {
        let surveyed = &self.inventoried.surveyed;
        wanted(&self.plan, step, &|id| surveyed.key(id).map(|(_, key)| key), &self.facts.pins).ok_or(Failed::NoWanted(store))
    }

    /// The record store's hold: the quieting's until `ReleaseLeases`, then the one that is kept.
    fn hold(&self) -> Result<&RemovalHold, Failed> {
        match &self.holding {
            Holding::All(all) => all.store_hold(),
            Holding::Store(hold) => Some(hold),
        }
        .ok_or_else(order)
    }

    /// The volume a purge's pins are on: the first pin's root, and the device now of the survey's volume with that root's UUID.
    fn volume(&self, store: Store, wanted: &[(ArtifactKey, Pin)]) -> Result<VolumeNow, Failed> {
        let (_, pin) = wanted.first().ok_or(Failed::NoWanted(store))?;
        let uuid = self.facts.roots.get(usize::from(pin.root)).ok_or(Failed::NoVolume(store))?;
        let volume = self.inventoried.volumes.iter().find(|v| v.uuid.as_ref() == Some(uuid));
        volume.map(|v| VolumeNow { root: pin.root, dev: v.dev }).ok_or(Failed::NoVolume(store))
    }

    /// One history store's batch, by the proof of the record store's hold and the windowless lease.
    fn purge_history_step(&self, step: &Step, store: Store, at: &Where<'_>) -> Result<Ack, Failed> {
        let wanted = self.wanted(step, store)?;
        let volume = self.volume(store, &wanted)?;
        let Holding::All(all) = &self.holding else { return Err(order()) };
        let history = all.history().ok_or_else(order)?;
        let roots = HistoryRoots {
            state_root: at.state_root,
            backups: at.backups,
        };
        settled(store, purge_history(store, &wanted, &roots, volume, &history))
    }

    /// One cache store's batch, by the proof of the caches' exclusive lock.
    fn purge_caches_step(&self, step: &Step, store: Store, at: &Where<'_>) -> Result<Ack, Failed> {
        let wanted = self.wanted(step, store)?;
        let volume = self.volume(store, &wanted)?;
        let Holding::All(all) = &self.holding else { return Err(order()) };
        let caches = all.caches().ok_or_else(order)?;
        let roots = CacheRoots {
            corpus: at.corpus,
            contents: at.contents,
        };
        settled(store, purge_caches(store, &wanted, &roots, volume, caches))
    }

    /// `VerifyRetired`: nothing of the target's, and nothing that couldn't be proven another's, is left in any store the survey lists (one survey, under the
    /// holds, of what every writer is held from: so what is `Unknown` now was written since), and the caches are clear. `SessionRecord` is not looked at: its slots
    /// are the session's, still naming the open tab; `VerifyFinal` asks the session.
    fn verify_retired(&self, at: &Where<'_>) -> Result<Ack, Failed> {
        let ledger = ledger::read(at.state_root);
        let (version, canonical) = (self.inventoried.version, &self.inventoried.canonical);
        let lineage = lineage(&ledger, version, canonical, &LEDGER_LIMITS).map_err(|_| Failed::Retired(Store::SourcePdf))?;
        let (surveyed, _) = survey_lineage(at, &lineage, self.plan.request().mode()).map_err(|_| Failed::Retired(Store::SourcePdf))?;
        let inventory = surveyed.inventory();
        let checked = |store: Store| store.enumerated() && store != Store::SessionRecord;
        if let Some(store) = Store::ALL.into_iter().find(|store| checked(*store) && !inventory.complete().contains(*store)) {
            return Err(Failed::Retired(store));
        }
        let left = inventory
            .artifacts()
            .iter()
            .find(|artifact| checked(artifact.store) && !matches!(artifact.owner, Owner::Unrelated | Owner::SaveAsSource));
        if let Some(artifact) = left {
            return Err(Failed::Retired(artifact.store));
        }
        match caches_are_clear(at.corpus, at.contents) {
            Ok(true) => Ok(Ack::Done),
            _ => Err(Failed::CachesNotClear),
        }
    }

    /// `InstallTarget`: the candidate goes in place through the port (D4/D5's), checked against the source and the candidate the record names.
    fn install_step(&mut self, install: &mut dyn Install) -> Result<Ack, Failed> {
        // Only a resume sets it before this step: the target was seen to be the candidate already, and what is installed is not installed twice.
        if self.installed.is_some() {
            return Ok(Ack::Done);
        }
        let installed = install
            .install(&self.folder, &self.candidate, &self.facts.target, self.facts.source)
            .map_err(Failed::Install)?;
        self.installed = Some(installed);
        Ok(Ack::Done)
    }

    /// `ReadBackTarget`: what is at the target now is what the install said it put there.
    fn read_back_step(&mut self, install: &mut dyn Install) -> Result<Ack, Failed> {
        let installed = self.installed.ok_or_else(order)?;
        let stamp = install.read_back(&self.facts.target, &self.candidate).map_err(Failed::ReadBack)?;
        if stamp == installed.stamp {
            Ok(Ack::Done)
        } else {
            Err(Failed::ReadBack(CandidateRefused::Failed))
        }
    }

    /// `PublishInvalidation`, after the session is clean (F4): the app's bumps and the drop of the old version's views. `old` is the source's stamp for a Save
    /// (`publish` compares the inode only, so the record's facts make the same value at a resume) and the file a Save As replaced, if any.
    fn publish_step(&self, writers: &Writers<'_>) -> Result<Ack, Failed> {
        let Holding::All(all) = &self.holding else { return Err(order()) };
        let installed = self.installed.ok_or_else(order)?;
        let old = match self.plan.request().mode() {
            TargetMode::Save => Some(FileStamp {
                size: self.facts.source.size,
                mtime_ns: self.facts.source.mtime_ns,
                device: 0,
                inode: self.facts.source.inode,
            }),
            TargetMode::SaveAs => installed.replaced,
        };
        all.publish(writers, old);
        Ok(Ack::Done)
    }

    /// `ReleaseLeases`: everything but the record store's hold goes (the caches' lock, the queues, the leases). The record store's stays until the record is gone.
    fn release(self) -> Self {
        let holding = match self.holding {
            Holding::All(all) => match all.into_history() {
                Some(hold) => Holding::Store(hold),
                // `step` looked at `store_hold` just before: a `Quieting` always keeps the hold that `Journals` took.
                None => unreachable!("a quieting with no store hold was checked for before it was taken apart"),
            },
            kept @ Holding::Store(_) => kept,
        };
        Self { holding, ..self }
    }

    /// `RetireBarrier`: the record is taken away (the one step with no slot), and the caches' lease looks at the gate again, now with the record gone.
    fn retire(mut self, ctx: &Ctx<'_>, watch: &mut dyn Watch) -> Result<Finished, Box<Stuck>> {
        let effect = Effect::RetireBarrier;
        let index = self.progress.acked();
        if !watch.at(index, Moment::Before) {
            return Err(self.stuck(effect, Failed::Asked));
        }
        // `ReleaseLeases` came first, so the store's hold is what is left, and `InstallTarget` before it: anything else is a bug, and stops here.
        let (Holding::Store(_), Some(installed)) = (&self.holding, self.installed) else {
            return Err(self.stuck(effect, order()));
        };
        let Some(held) = self.held.take() else {
            return Err(self.stuck(effect, order()));
        };
        match held.retire(&self.plan, &mut self.progress) {
            Ok(outcome) => {
                debug_assert_eq!(outcome, recto_core::removal::Outcome::Complete);
                if let Some(lease) = ctx.writers.lease {
                    lease.look_again();
                }
                match self.holding {
                    Holding::Store(store_hold) => Ok(Finished { store_hold, installed }),
                    Holding::All(_) => Err(self.stuck(effect, order())),
                }
            }
            // `held` is gone with the failed retirement: the record may or may not be, and recovery is part 7's.
            Err(error) => Err(self.stuck(effect, Failed::Slot(error))),
        }
    }
}

/// A port's answer for a step that needs to be durable: only `Done` is. A step that failed, or finished but wasn't made durable, is the session's own stop.
fn durable(effect: Effect, ack: Ack) -> Result<Ack, Failed> {
    match ack {
        Ack::Done => Ok(Ack::Done),
        Ack::DoneNotDurable if !effect.needs_durable() => Ok(ack),
        Ack::DoneNotDurable | Ack::Failed => Err(Failed::Session(effect)),
    }
}

/// A purge's result as the walk acknowledges it, and as the walk stops on it.
fn settled(store: Store, result: Result<Purged, PurgeStop>) -> Result<Ack, Failed> {
    match (purge_ack(&result), result) {
        (Ack::Done, Ok(_)) => Ok(Ack::Done),
        // The names are gone but a folder was not synced: not durable, so the step failed (a resume counts them as already gone).
        (_, Ok(_)) => Err(Failed::NotSynced(store)),
        (_, Err(stop)) => Err(Failed::Purge(store, stop)),
    }
}

#[cfg(test)]
pub(crate) mod tests;
