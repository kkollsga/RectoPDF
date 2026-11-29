//! The first half of a removal's walk, from the confirmation to the barrier (`docs/design/removal.md` §10, "Command slice part 3 as built").
//!
//! [`look`] surveys, plans and checks the walk can do every step; [`offer`] keeps the plan under a random id for its asker; [`begin`] takes that confirmation
//! and walks: the leases, the confirmation (under them), the seven quiesce holds, the survey **again** (under the holds), the pins and the volumes, the
//! candidate through its port, and the record. When it returns `Ok` the record is on the drive, every writer is held and **nothing has been deleted**. When it
//! stops, nothing has changed: no record, no hold, no lease, no candidate file. The one exception is a record that a `barrier::begin` cut short after its
//! rename could not take away, which [`Left::Record`] hands back together with the holds.
//!
//! The candidate's content is D4's, so the walk writes and checks it through [`Candidate`]. Nothing in production calls this yet (D5's save is its first
//! caller, and part 7 the first command): there is no command, QA verb, word or event here. A stop is a typed [`Why`]; its words are part 7's.
//!
//! **Where it runs:** the removal command's own thread, never the UI's and holding no session lock: [`begin`] waits on the disk and, up to its deadline, on
//! the queues' threads. It borrows [`Writers`], which holds no `Session`.
//!
//! **The Mac only:** the record's store is.

use super::survey::{Inventoried, PinsRefused, SurveyError, Volume, Where, barrier_pins, survey_for_removal};
use crate::removal_store::barrier::{self, BeginError, Held, Looked as Recorded};
use crate::removal_store::leftovers::leases::{Busy, Leases, Outside};
use crate::removal_store::quiesce::{self, QUIESCE_LIMIT, Quieting, Writers};
use recto_core::removal::{
    Ack, Actor, BarrierFacts, Binding, ConfirmRefusal, Confirmations, DESIGN_LIMITS, Effect, FileVersion, Kinds, OrderError, Plan, PlanId, Progress, Refusal,
    Request, Store, TargetKey, Version,
};
use recto_core::save::Target;
use recto_platform::FileStamp;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// What was asked: of which document, by whom, removing what, saved where.
pub struct Asked<'a, A> {
    pub at: Where<'a>,
    /// The tab's file, as the tab has it.
    pub document: &'a Path,
    /// What the file was when asked.
    pub stamp: FileStamp,
    /// The draft's version (D4); 0 where there is no draft.
    pub epoch: u64,
    pub target: Target<'a>,
    pub kinds: Kinds,
    /// The source carries a person's signature (the caller knows it; D5).
    pub signed: bool,
    /// Who the confirmation is bound to.
    pub actor: A,
    /// The same, as the record keeps it.
    pub who: Actor,
}

/// What a look found: the plan, and the survey and pins it was made from.
#[derive(Debug)]
pub struct Looked {
    pub plan: Plan,
    pub inventoried: Inventoried,
}

/// Why a look made no plan the walk can do.
#[derive(Debug, PartialEq, Eq)]
pub enum LookError {
    Survey(SurveyError),
    Refused(Refusal),
    /// The plan has a step the walk can't do (see [`walkable`]).
    NotWalkable(Store),
}

/// Whether the walk can do every step of `plan`, or the store of the first it can't.
///
/// **Settled for the slice (decision 12):** in a removal the writer-temp survey gives every lopdf temp `Unknown` and the copy surveys give every record slot
/// `Unknown`, so a plan refuses `Incomplete` whenever any exists, and the person clears them first with Clear Leftovers. `Trash(store)`,
/// `Rewrite(LegacySession)` and `Rewrite(UpdateCopy)` are therefore not walkable here, and a plan holding one is refused before the leases, with words that
/// point to Clear Leftovers (part 7's). A step the walk can't do is never discovered after the barrier.
pub fn walkable(plan: &Plan) -> Result<(), Store> {
    for step in plan.steps() {
        match step.effect() {
            Effect::Trash(store) | Effect::Rewrite(store @ (Store::LegacySession | Store::UpdateCopy)) => return Err(store),
            _ => {}
        }
    }
    Ok(())
}

/// The binding a confirmation is made and taken under: the same for [`offer`] and [`begin`], so the two can't differ. A Save changes the file's stamp; an edit
/// in a tab changes the draft's `epoch`.
fn binding<A: Copy>(asked: &Asked<'_, A>, canonical: &Path) -> Binding<A> {
    Binding {
        actor: asked.actor,
        version: Version {
            epoch: asked.epoch,
            source: asked.stamp,
        },
        target: TargetKey::new(canonical, asked.target),
    }
}

/// Surveys, plans and checks the walk can do every step. Reads only; off the UI thread (it lists folders).
pub fn look<A>(asked: &Asked<'_, A>) -> Result<Looked, LookError> {
    // The mode is the target's kind and doesn't depend on the path the key is made from.
    let mode = TargetKey::new(asked.document, asked.target).mode();
    let inventoried = survey_for_removal(&asked.at, asked.document, asked.stamp, mode).map_err(LookError::Survey)?;
    let request = Request::new(asked.kinds, mode, asked.signed);
    let plan = recto_core::removal::plan(&request, &inventoried.surveyed.inventory(), &DESIGN_LIMITS).map_err(LookError::Refused)?;
    walkable(&plan).map_err(LookError::NotWalkable)?;
    Ok(Looked { plan, inventoried })
}

/// Keeps the plan under a random id for its asker (`ids` is [`crate::removal_store::leftovers::run::random_id`] in production), for [`begin`] to take. An id
/// that is 0 or already pending is tried again, up to eight times.
pub fn offer<A: Copy + Eq>(
    store: &Mutex<Confirmations<A>>,
    asked: &Asked<'_, A>,
    looked: &Looked,
    ids: &mut dyn FnMut() -> u64,
    now: Instant,
) -> Result<PlanId, ConfirmRefusal> {
    let binding = binding(asked, &looked.inventoried.canonical);
    let mut kept = Err(ConfirmRefusal::Collision);
    for _ in 0..8 {
        let Some(id) = PlanId::from_raw(ids()) else { continue };
        kept = store.lock().unwrap_or_else(PoisonError::into_inner).offer(binding, &looked.plan, now, id);
        if kept != Err(ConfirmRefusal::Collision) {
            break;
        }
    }
    kept
}

/// Whether no volume in use is mounted a second time (`docs/design/removal.md` §10, D2b): a disk and its block copy attached together share one UUID, and a
/// resume could then find the copy. `roots` are the UUIDs the record's pins refer to, `volumes` the volumes of the state's roots as the survey took them
/// (a device and its UUID), and `mounts` every mounted volume with a real UUID of its own (`recto_platform::volume::real_volumes_mounted`).
///
/// It is `false` if the table couldn't be read, or if any mount has a UUID in `roots` and a device that is not the device of a volume in `volumes` with that UUID.
fn mounted_once(roots: &[[u8; 16]], volumes: &[Volume], mounts: Option<&[(u64, [u8; 16])]>) -> bool {
    let Some(mounts) = mounts else { return false };
    !mounts
        .iter()
        .any(|(dev, uuid)| roots.contains(uuid) && !volumes.iter().any(|v| v.dev == *dev && v.uuid == Some(*uuid)))
}

/// The candidate's file: its name in the target's folder, what it is, and its SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateFile {
    pub name: OsString,
    pub version: FileVersion,
    pub sha: [u8; 32],
}

/// Why the candidate port refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateRefused {
    /// This file can't be cleaned of what was asked (D4's categories).
    Unsupported,
    Failed,
}

/// D4's: writes and checks the cleaned copy. Part 4 adds install, read-back and classify. A port, so the walk is tested over a test writer and D4 fills it.
pub trait Candidate {
    /// Writes the cleaned copy of `source` (which is `stamp`) as a new file in `folder`, removing `kinds`. Never over a file; never the source.
    fn write(&mut self, source: &Path, stamp: FileStamp, folder: &Path, kinds: Kinds) -> Result<CandidateFile, CandidateRefused>;
    /// Reads it back and checks it holds none of `kinds` and is the file `file` says.
    fn verify(&mut self, folder: &Path, file: &CandidateFile) -> Result<(), CandidateRefused>;
    /// Takes its own file away, at a stop before the barrier. Whether it is gone.
    fn discard(&mut self, folder: &Path, file: &CandidateFile) -> bool;
}

/// What a test sees of the walk, and may stop. `false` stops the walk where it is, as a crash would (but with everything let go).
pub trait Watch {
    /// Called at each step before the barrier's: `step` is the step's index in the plan. [`Moment::Acknowledged`] is not asked for the barrier's own step: past
    /// it nothing may stop.
    fn at(&mut self, _step: u32, _moment: Moment) -> bool {
        true
    }

    /// How long the queues have to stop ([`QUIESCE_LIMIT`] in production).
    fn quiesce_limit(&self) -> Duration {
        QUIESCE_LIMIT
    }

    /// A test's: where `barrier::begin` is stopped, as a crash would.
    #[cfg(test)]
    fn stop_barrier_at(&self) -> Option<barrier::Point> {
        None
    }

    /// A test's: the mounts as the walk reads them, in place of the Mac's table.
    #[cfg(test)]
    fn mounts(&self) -> Option<Option<Vec<(u64, [u8; 16])>>> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// The leases are taken; the first look is not yet made.
    Leased,
    /// Before the step's act.
    Before,
    /// The step's acknowledgment is made.
    Acknowledged,
}

/// The walk at its barrier: the record is on the drive, every writer held. Part 4 walks on from it.
#[derive(Debug)]
#[must_use]
pub struct Begun {
    pub plan: Plan,
    pub progress: Progress,
    pub held: Held,
    pub quieting: Quieting,
    /// The survey made under the holds, which the record's pins are from.
    pub inventoried: Inventoried,
    pub facts: BarrierFacts,
    pub candidate: CandidateFile,
    /// The folder the candidate is in.
    pub folder: PathBuf,
}

/// Why the walk stopped before the barrier, and what it leaves.
#[derive(Debug)]
pub struct Stopped {
    /// The step it stopped at; `None` for a stop that is not at a step.
    pub at: Option<Effect>,
    pub why: Why,
    pub left: Left,
}

/// What a stop leaves. `Nothing` unless a record could not be taken away.
#[derive(Debug)]
pub enum Left {
    Nothing,
    /// A record `barrier::begin` left (cut short after its rename, or its first slot reaching the drive) and `abandon` could not take away: the holds stay,
    /// with the candidate, for the caller to keep for the process's life (part 7), and the gate withholds at the next launch.
    Record(Quieting),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Why {
    Busy(Busy),
    Look(LookError),
    Confirm(ConfirmRefusal),
    Quiet(quiesce::Refused),
    /// What was found under the holds is not what was confirmed: something was written between the first look and the holds.
    PlanChanged,
    Pins(PinsRefused),
    /// A volume in use is mounted a second time, or the mount table couldn't be read.
    MountedTwice,
    Candidate(CandidateRefused),
    /// The record's proofs (the history's and the caches') are not both held: a bug, which plan order can't cause.
    NotQuiet,
    Barrier(BeginError),
    /// The plan's order was broken: a bug.
    Order(OrderError),
    /// The [`Watch`] said stop.
    Asked,
}

/// The acknowledgment every step here gives.
fn done(progress: &mut Progress, plan: &Plan, index: u32) -> Result<(), Why> {
    progress.acknowledge(plan, index, Ack::Done).map(drop).map_err(Why::Order)
}

#[cfg(test)]
mod tests;
