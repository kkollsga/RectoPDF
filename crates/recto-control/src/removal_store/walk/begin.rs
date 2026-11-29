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
use crate::removal_store::barrier::{self, BeginError, Held};
use crate::removal_store::gate;
use crate::removal_store::leftovers::leases::{Busy, Leases, Outside};
use crate::removal_store::quiesce::{self, QUIESCE_LIMIT, Quieting, Writers};
use recto_core::removal::{
    Ack, Actor, BarrierFacts, Binding, ConfirmRefusal, Confirmations, DESIGN_LIMITS, Effect, FileVersion, Kinds, OrderError, Plan, PlanId, Progress, Refusal,
    Request, Store, TargetKey, Version, Writer,
};
use recto_core::save::Target;
use recto_platform::FileStamp;
use recto_platform::volume::real_volumes_mounted;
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

/// D4's: writes and checks the cleaned copy. `after.rs`'s `Install` adds install and read-back, and part 5's classify the check a resume needs. A port, so the walk is tested over a test writer and D4 fills it.
pub trait Candidate {
    /// Writes the cleaned copy of `source` (which is `stamp`) as a new file in `folder`, removing `kinds`. Never over a file; never the source.
    fn write(&mut self, source: &Path, stamp: FileStamp, folder: &Path, kinds: Kinds) -> Result<CandidateFile, CandidateRefused>;
    /// Reads it back and checks it holds none of `kinds` and is the file `file` says.
    fn verify(&mut self, folder: &Path, file: &CandidateFile) -> Result<(), CandidateRefused>;
    /// Takes its own file away, at a stop before the barrier. Whether it is gone.
    fn discard(&mut self, folder: &Path, file: &CandidateFile) -> bool;
}

/// How many mounts the walk reads: a design limit (`docs/design/removal.md` §10, "Command slice part 3 as built"). A Mac has a dozen; more is refused.
pub(super) const MOUNT_CAP: usize = 128;

/// The mounted volumes with a real UUID: device and UUID, as `recto_platform::volume::real_volumes_mounted` gives them.
type Mounted = Vec<(u64, [u8; 16])>;

/// What a test sees of the walk, and may stop. Before the barrier `false` stops the walk where it is, as a crash would (but with everything let go). Past it
/// `false` is a test's kill, and the walk hands everything back as `Stuck` (`after.rs`): it undoes nothing.
pub trait Watch {
    /// Called at each step: `step` is the step's index in the plan. [`Moment::Acknowledged`] is not asked for the barrier's own step (`begin` ends there; the
    /// steps after it are `after.rs`'s, which asks all three moments of each).
    fn at(&mut self, _step: u32, _moment: Moment) -> bool {
        true
    }

    /// How long the queues have to stop ([`QUIESCE_LIMIT`] in production).
    fn quiesce_limit(&self) -> Duration {
        QUIESCE_LIMIT
    }

    /// A test's: called at each point of `barrier::begin`; `true` stops it there, as a crash would. It may also change what `begin` finds next.
    #[cfg(test)]
    fn barrier_point(&mut self, _point: barrier::Point) -> bool {
        false
    }

    /// A test's: the mounts as the walk reads them, in place of the Mac's table.
    #[cfg(test)]
    fn mounts(&self) -> Option<Option<Mounted>> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// The leases are taken; the first look is not yet made.
    Leased,
    /// Before the step's act.
    Before,
    /// The step's act is done and its slot not yet written. Only the steps after the barrier ask it (`begin` never does).
    Acted,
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

/// What a stop leaves. `Nothing` unless a record, or the candidate's file, could not be taken away.
#[derive(Debug)]
pub enum Left {
    Nothing,
    /// A record `barrier::begin` left (cut short after its rename, or its first slot reaching the drive) and `abandon` could not take away: the holds stay,
    /// with the candidate, for the caller to keep for the process's life (part 7), and the gate withholds at the next launch.
    /// Boxed: a stop is the rare path and `Stopped` is returned by every step.
    Record(Box<Quieting>),
    /// The candidate's file could not be taken away (the port's `discard` said no): its path, so part 7 can tell the person a hidden file was left. Nothing
    /// else is left; everything was let go.
    Candidate(PathBuf),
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
///
/// An order error is the walk's own bug (it acknowledges each step by its own index), never the person's: a debug build stops on it, and part 7 gives it the
/// words 4d-1 uses for a step out of order (`quiesce::COULDNT_LOCK`).
fn done(progress: &mut Progress, plan: &Plan, index: u32) -> Result<(), Why> {
    progress.acknowledge(plan, index, Ack::Done).map(drop).map_err(|error| {
        debug_assert!(false, "the walk acknowledged a step out of order: {error:?}");
        Why::Order(error)
    })
}

fn stop(at: Option<Effect>, why: Why) -> Stopped {
    Stopped { at, why, left: Left::Nothing }
}

/// Asks the watch, and stops the walk where it is if it says so.
fn ask(watch: &mut dyn Watch, index: u32, moment: Moment, effect: Effect) -> Result<(), Stopped> {
    if watch.at(index, moment) {
        Ok(())
    } else {
        Err(stop(Some(effect), Why::Asked))
    }
}

/// The candidate port and the file it wrote, so every way out of the walk takes the file away (`begin` does it, `Drop` backs it up) unless `file` was let go: on the walk's success, and when
/// a stop leaves [`Left::Record`], whose record names the candidate by its SHA and which a resume's classify needs. Every other stop discards it.
struct Written<'c> {
    port: &'c mut dyn Candidate,
    folder: PathBuf,
    file: Option<CandidateFile>,
}

impl Drop for Written<'_> {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            self.port.discard(&self.folder, &file);
        }
    }
}

/// The index of the next step, which must be `effect`.
fn expect(progress: &Progress, plan: &Plan, effect: Effect) -> Result<u32, Stopped> {
    match progress.next(plan) {
        Some(step) if step.effect() == effect => Ok(progress.acked()),
        _ => {
            debug_assert!(false, "the walk's next step is not {effect:?}");
            Err(stop(Some(effect), Why::Order(OrderError::OutOfOrder)))
        }
    }
}

/// The leases, the look under them, the confirmation, and `TakeLeases` acknowledged. A refusal before the confirmation uses no plan up.
fn confirmed<A: Copy + Eq>(
    store: &Mutex<Confirmations<A>>,
    asked: &Asked<'_, A>,
    id: PlanId,
    outside: Outside,
    now: Instant,
    watch: &mut dyn Watch,
) -> Result<(Leases, Looked, Progress), Stopped> {
    let first = Effect::TakeLeases;
    ask(watch, 0, Moment::Before, first)?;
    let mut leases = Leases::take(asked.at.state_root, outside).map_err(|busy| stop(Some(first), Why::Busy(busy)))?;
    ask(watch, 0, Moment::Leased, first)?;
    let looked = look(asked).map_err(|error| stop(Some(first), Why::Look(error)))?;
    // An `update/` that has appeared since the leases is leased now, or the walk doesn't go; and before the confirmation is taken, so a refusal here doesn't
    // use the plan up, as a clear's doesn't.
    leases.look_again().map_err(|busy| stop(Some(first), Why::Busy(busy)))?;
    let taken = store
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take(id, &binding(asked, &looked.inventoried.canonical), &looked.plan, now);
    let confirmed = taken.map_err(|refusal| stop(Some(first), Why::Confirm(refusal)))?;
    let mut progress = Progress::start(&looked.plan, confirmed).map_err(|_| stop(Some(first), Why::Confirm(ConfirmRefusal::PlanChanged)))?;
    done(&mut progress, &looked.plan, 0).map_err(|why| stop(Some(first), why))?;
    ask(watch, 0, Moment::Acknowledged, first)?;
    Ok((leases, looked, progress))
}

/// The seven `Quiesce` steps, each through [`Quieting::ack`], until the plan's next step is not one.
fn quiesce_all(plan: &Plan, progress: &mut Progress, quieting: &mut Quieting, writers: &Writers<'_>, watch: &mut dyn Watch) -> Result<(), Stopped> {
    while let Some(step) = progress.next(plan) {
        let Effect::Quiesce(writer) = step.effect() else { return Ok(()) };
        let (index, effect) = (progress.acked(), step.effect());
        ask(watch, index, Moment::Before, effect)?;
        quieting.ack(writer, writers).map_err(|refused| stop(Some(effect), Why::Quiet(refused)))?;
        done(progress, plan, index).map_err(|why| stop(Some(effect), why))?;
        ask(watch, index, Moment::Acknowledged, effect)?;
    }
    Ok(())
}

/// The mounts as the walk reads them: the Mac's table, or a test's.
pub(super) fn mounts(_watch: &dyn Watch) -> Option<Mounted> {
    #[cfg(test)]
    if let Some(given) = _watch.mounts() {
        return given;
    }
    real_volumes_mounted(MOUNT_CAP)
}

/// The folder the candidate goes in and the path the target will have: the source's folder and path for a Save, the destination's folder (made real) and name
/// for a Save As. `None` if the destination has no folder or name to speak of.
fn place(canonical: &Path, target: Target<'_>) -> Option<(PathBuf, PathBuf)> {
    match target {
        Target::Same => Some((canonical.parent()?.to_path_buf(), canonical.to_path_buf())),
        Target::NewFile(path) | Target::Replace(path) => {
            let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let folder = std::fs::canonicalize(parent).ok()?;
            let target = folder.join(path.file_name()?);
            Some((folder, target))
        }
    }
}

/// Whether the record a cut-short `barrier::begin` may have left is gone now: none there, or the plan's own, taken away (`abandon` refuses once a slot is written).
fn taken_away(root: &Path, plan: &Plan) -> bool {
    match gate::pending_of(root, plan.digest()) {
        Ok(None) => true,
        Ok(Some(recorded)) => barrier::abandon(root, &recorded).is_ok(),
        Err(_) => false,
    }
}

/// `barrier::begin`; in a test, stopped, or changed, where the watch says.
#[cfg(not(test))]
fn persist(
    root: &Path,
    plan: &Plan,
    surveyed: &recto_core::removal::Surveyed,
    progress: &mut Progress,
    facts: &BarrierFacts,
    _watch: &mut dyn Watch,
) -> Result<Held, BeginError> {
    barrier::begin(root, plan, surveyed, &DESIGN_LIMITS, progress, facts)
}

#[cfg(test)]
fn persist(
    root: &Path,
    plan: &Plan,
    surveyed: &recto_core::removal::Surveyed,
    progress: &mut Progress,
    facts: &BarrierFacts,
    watch: &mut dyn Watch,
) -> Result<Held, BeginError> {
    let watch = std::cell::RefCell::new(watch);
    let at = |point: barrier::Point| {
        if watch.borrow_mut().barrier_point(point) {
            barrier::Flow::Stop
        } else {
            barrier::Flow::Go
        }
    };
    let opts = barrier::Opts {
        at: &at,
        ..barrier::Opts::standard()
    };
    barrier::begin_with(root, plan, surveyed, &DESIGN_LIMITS, progress, facts, &opts)
}

/// Takes the confirmation of plan `id` and walks to the barrier: leases, confirmation, the seven holds, the survey again under them, the pins and volumes, the
/// candidate, the record. `Ok` has the record on the drive and every writer held; an `Err` has changed nothing (see [`Left`]).
#[allow(clippy::too_many_arguments)]
pub fn begin<A: Copy + Eq>(
    store: &Mutex<Confirmations<A>>,
    asked: &Asked<'_, A>,
    id: PlanId,
    outside: Outside,
    writers: &Writers<'_>,
    candidate: &mut dyn Candidate,
    now: Instant,
    watch: &mut dyn Watch,
) -> Result<Begun, Stopped> {
    let (leases, first, mut progress) = confirmed(store, asked, id, outside, now, watch)?;

    // Before any hold is taken: the pins can be made and no volume in use is mounted twice. Reading the mount table asks the disks, which must not be done with
    // the seven holds taken (a stalled disk would hold every writer); the survey under the holds must then find the same volumes (`to_the_barrier`).
    let next = Some(Effect::Quiesce(Writer::Journals));
    let early = &first.inventoried;
    let (_, roots) = barrier_pins(&early.surveyed, &early.pins, &early.volumes).map_err(|refused| stop(next, Why::Pins(refused)))?;
    if !mounted_once(&roots, &early.volumes, mounts(watch).as_deref()) {
        return Err(stop(next, Why::MountedTwice));
    }

    let mut quieting = Quieting::new(leases, watch.quiesce_limit());
    quiesce_all(&first.plan, &mut progress, &mut quieting, writers, watch)?;
    let mut written = Written {
        port: candidate,
        folder: PathBuf::new(),
        file: None,
    };
    let mut walked = to_the_barrier(asked, first, progress, quieting, &mut written, watch);
    // Every stop takes the candidate away; one that can't be taken away is said (the walk's stop is otherwise a change of nothing).
    if let Err(stopped) = &mut walked
        && let Some(file) = written.file.take()
        && !written.port.discard(&written.folder, &file)
    {
        stopped.left = Left::Candidate(written.folder.join(&file.name));
    }
    walked
}

/// From the seven holds to the record: the survey again under them, the pins, the candidate, the record.
fn to_the_barrier<A: Copy + Eq>(
    asked: &Asked<'_, A>,
    first: Looked,
    mut progress: Progress,
    quieting: Quieting,
    written: &mut Written<'_>,
    watch: &mut dyn Watch,
) -> Result<Begun, Stopped> {
    // The first survey ran before the record store and the queues were held, so a journal, a sleep file or a corpus written since would be in no plan and stay
    // after the removal. Under the holds nothing the plan covers can be written: look again, and what is found must be what was confirmed. Everything after
    // this uses this survey, whose pins are the record's.
    let next = Some(Effect::WriteCandidate);
    let second = look(asked).map_err(|error| stop(next, Why::Look(error)))?;
    if second.plan.digest() != first.plan.digest() || second.inventoried.canonical != first.inventoried.canonical {
        return Err(stop(next, Why::PlanChanged));
    }
    if second.inventoried.volumes != first.inventoried.volumes {
        return Err(stop(next, Why::Look(LookError::Survey(SurveyError::VolumesChanged))));
    }
    let seen = &second.inventoried;
    let (pins, roots) = barrier_pins(&seen.surveyed, &seen.pins, &seen.volumes).map_err(|refused| stop(next, Why::Pins(refused)))?;
    let (folder, target) = place(&seen.canonical, asked.target).ok_or_else(|| stop(next, Why::Candidate(CandidateRefused::Failed)))?;

    let plan = second.plan;
    written.folder = folder.clone();
    let index = expect(&progress, &plan, Effect::WriteCandidate)?;
    ask(watch, index, Moment::Before, Effect::WriteCandidate)?;
    let file = written
        .port
        .write(&seen.canonical, asked.stamp, &folder, asked.kinds)
        .map_err(|refused| stop(next, Why::Candidate(refused)))?;
    written.file = Some(file.clone());
    done(&mut progress, &plan, index).map_err(|why| stop(next, why))?;
    ask(watch, index, Moment::Acknowledged, Effect::WriteCandidate)?;

    let index = expect(&progress, &plan, Effect::VerifyCandidate)?;
    let verifying = Some(Effect::VerifyCandidate);
    ask(watch, index, Moment::Before, Effect::VerifyCandidate)?;
    written
        .port
        .verify(&folder, &file)
        .map_err(|refused| stop(verifying, Why::Candidate(refused)))?;
    done(&mut progress, &plan, index).map_err(|why| stop(verifying, why))?;
    ask(watch, index, Moment::Acknowledged, Effect::VerifyCandidate)?;

    let index = expect(&progress, &plan, Effect::PersistBarrier)?;
    let barrier_step = Some(Effect::PersistBarrier);
    ask(watch, index, Moment::Before, Effect::PersistBarrier)?;
    // The record store was told by its hold, at `Quiesce(Journals)`; the caches' exclusive lock is taken before the record is written. Without both proofs there
    // is a writer that could still write beside the record.
    if quieting.history().is_none() || quieting.caches().is_none() {
        return Err(stop(barrier_step, Why::NotQuiet));
    }
    let facts = BarrierFacts {
        target,
        source: seen.version,
        candidate_name: PathBuf::from(&file.name),
        candidate: file.version,
        candidate_sha: file.sha,
        roots,
        actor: asked.who,
        pins,
    };
    match persist(asked.at.state_root, &plan, &seen.surveyed, &mut progress, &facts, watch) {
        Ok(held) => {
            written.file = None;
            Ok(Begun {
                plan,
                progress,
                held,
                quieting,
                inventoried: second.inventoried,
                facts,
                candidate: file,
                folder,
            })
        }
        Err(error) => {
            // `barrier::begin` takes away what it made on a failure it knows of, but a failure after the rename (a file it could not read, an unlink that failed,
            // an acknowledgment refused after slot 0) can leave the record: look for it after every failure but the two that made nothing (another record was
            // there, or this process had another transaction), and take away the plan's own at once. If that can't be done, the holds stay, and the candidate
            // the record names with them.
            let made_nothing = matches!(error, BeginError::Pending | BeginError::Busy);
            let left = if !made_nothing && !taken_away(asked.at.state_root, &plan) {
                written.file = None;
                Left::Record(Box::new(quieting))
            } else {
                Left::Nothing
            };
            Err(Stopped {
                at: barrier_step,
                why: Why::Barrier(error),
                left,
            })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
