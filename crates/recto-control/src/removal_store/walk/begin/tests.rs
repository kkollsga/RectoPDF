//! The walk to the barrier over real folders, locks and queues in a temp state root, in process: each test names the failure it catches, and none waits out a
//! default deadline.
#![cfg(target_os = "macos")]

use super::*;
use crate::indexing::{IndexJob, Indexer};
use crate::removal_store::barrier;
use crate::removal_store::barrier::fixture::tree;
use crate::removal_store::destinations_tests::{leave_stores, notes, settled};
use crate::removal_store::gate::{self, Withheld};
use crate::removal_store::leftovers::run::new_store;
use crate::removal_store::quiesce::tests::{Gate, ParkedIndex, READY, World, key, record, wait_for};
use crate::removal_store::record::tests::slot_of_a_tab_at;
use crate::removal_store::testing::put;
use crate::state::StatePaths;
use recto_agent::saving::SaveNote;
use recto_core::removal::{Format, Found, LEDGER_LIMITS, Ledger, Link, Owner, Survey, TargetMode, lineage};
use recto_session::record::{JournalHeader, journal_file_name, journal_start};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const A: [u8; 16] = [0xA; 16];
const B: [u8; 16] = [0xB; 16];

/// A plan over these artifacts (store, owner), every other enumerated store complete, and a whole history.
fn plan_of(found: &[(Store, Owner)]) -> Plan {
    let version = crate::removal_store::testing::version(7);
    let ledger = Ledger {
        links: vec![Link::At {
            version,
            path: "/doc.pdf".into(),
        }],
        destinations: Vec::new(),
        path_bytes: 0,
        began_ns: 0,
        gap: None,
        stopped: None,
        good_len: 0,
        frames: 0,
        overflowed: false,
    };
    let lineage = lineage(&ledger, version, Path::new("/doc.pdf"), &LEDGER_LIMITS).unwrap();
    let mut survey = Survey::new(&DESIGN_LIMITS);
    survey.history(&lineage);
    for store in Store::ALL.into_iter().filter(|s| s.enumerated()) {
        survey.mark_complete(store);
    }
    for (at, (store, owner)) in found.iter().enumerate() {
        let key = recto_core::removal::ArtifactKey::of(*store, format!("{at}").as_bytes());
        survey
            .add(Found {
                store: *store,
                key,
                owner: *owner,
                format: Format::Current,
            })
            .unwrap();
    }
    let surveyed = survey.finish().unwrap();
    recto_core::removal::plan(
        &Request::new(Kinds::from_bits(Kinds::METADATA).unwrap(), TargetMode::Save, false),
        &surveyed.inventory(),
        &DESIGN_LIMITS,
    )
    .unwrap_or_else(|why| panic!("the plan was refused: {why:?}"))
}

/// Failure: a plan with a step the walk can't do (a lopdf temp to the Trash, a legacy session or an update copy to rewrite) is walked, and the walk finds out
/// after the barrier, where a stop leaves a pending record. Each of the three is refused with its store, and what the walk does is not.
#[test]
fn walkable_refuses_a_plan_with_a_step_the_walk_cant_do() {
    for store in [Store::WriterTemp, Store::LegacySession, Store::UpdateCopy] {
        let plan = plan_of(&[(Store::Journal, Owner::Target), (store, Owner::Target)]);
        assert_eq!(walkable(&plan), Err(store), "{store:?}");
    }
    let plan = plan_of(&[
        (Store::Journal, Owner::Target),
        (Store::SessionRecord, Owner::Target),
        (Store::CorpusText, Owner::Target),
        (Store::Backup, Owner::Target),
    ]);
    assert_eq!(walkable(&plan), Ok(()), "journals, a record slot, a corpus and a backup are what the walk does");
}

/// Failure: a volume in use that is also mounted again (a disk and its block copy attached together) passes, so a resume could find the copy; or an unreadable
/// table passes as if nothing were mounted twice; or a mount that is a different volume is read as a copy.
#[test]
fn a_volume_in_use_that_is_also_mounted_again_refuses() {
    let volumes = [Volume { dev: 10, uuid: Some(A) }];
    let once = |mounts: Option<&[(u64, [u8; 16])]>| mounted_once(&[A], &volumes, mounts);
    assert!(once(Some(&[(10, A)])));
    assert!(once(Some(&[(10, A), (20, B)])), "another volume mounted too is no copy");
    assert!(!once(Some(&[(10, A), (20, A)])), "the same UUID on another device is a copy");
    assert!(!once(Some(&[(20, A)])), "the volume in use is not where it was");
    assert!(!once(None), "a table that couldn't be read");
}

/// A test writer of the candidate: copies the source's bytes to `.mine.pdf.removal-1` in the folder, and counts what it was asked.
#[derive(Default)]
pub(crate) struct TestCandidate {
    pub(crate) writes: u32,
    pub(crate) verifies: u32,
    pub(crate) discards: u32,
    pub(crate) refuse: Option<CandidateRefused>,
    /// `discard` says it could not take the file away, and leaves it.
    pub(crate) wont_go: bool,
}

pub(crate) const CANDIDATE: &str = ".mine.pdf.removal-1";

impl Candidate for TestCandidate {
    fn write(&mut self, source: &Path, _stamp: FileStamp, folder: &Path, _kinds: Kinds) -> Result<CandidateFile, CandidateRefused> {
        self.writes += 1;
        if let Some(refused) = self.refuse {
            return Err(refused);
        }
        let path = folder.join(CANDIDATE);
        std::fs::write(&path, std::fs::read(source).unwrap()).unwrap();
        Ok(CandidateFile {
            name: CANDIDATE.into(),
            version: FileVersion::new(recto_platform::file_stamp(&path).unwrap(), recto_platform::volume::volume_identity(&path)),
            sha: [7; 32],
        })
    }

    fn verify(&mut self, folder: &Path, file: &CandidateFile) -> Result<(), CandidateRefused> {
        self.verifies += 1;
        let size = std::fs::metadata(folder.join(&file.name)).map_err(|_| CandidateRefused::Failed)?.len();
        (size == file.version.size).then_some(()).ok_or(CandidateRefused::Failed)
    }

    fn discard(&mut self, folder: &Path, file: &CandidateFile) -> bool {
        self.discards += 1;
        if self.wont_go {
            return false;
        }
        std::fs::remove_file(folder.join(&file.name)).is_ok()
    }
}

/// Something to run at a step: its index, the moment and what to do.
pub(crate) type Run<'a> = (u32, Moment, Box<dyn FnMut() + 'a>);

/// What a test does at the walk's steps: stops it, or runs something, and sets the deadline and the mounts.
#[derive(Default)]
pub(crate) struct Hooks<'a> {
    pub(crate) stop_at: Option<(u32, Moment)>,
    pub(crate) run_at: Option<Run<'a>>,
    pub(crate) limit: Option<Duration>,
    pub(crate) barrier: Option<barrier::Point>,
    pub(crate) at_point: Option<(barrier::Point, Box<dyn FnMut() + 'a>)>,
    pub(crate) mounts: Option<Option<Mounted>>,
}

impl Watch for Hooks<'_> {
    fn at(&mut self, step: u32, moment: Moment) -> bool {
        if let Some((at, when, run)) = &mut self.run_at
            && (*at, *when) == (step, moment)
        {
            run();
        }
        self.stop_at != Some((step, moment))
    }

    fn quiesce_limit(&self) -> Duration {
        self.limit.unwrap_or(QUIESCE_LIMIT)
    }

    fn barrier_point(&mut self, point: barrier::Point) -> bool {
        if let Some((at, run)) = &mut self.at_point
            && *at == point
        {
            run();
        }
        self.barrier == Some(point)
    }

    fn mounts(&self) -> Option<Option<Vec<(u64, [u8; 16])>>> {
        self.mounts.clone()
    }
}

/// A state of the document `mine.pdf`: a ledger, a journal, a backup and a record slot of it, with a world of quiesce holds over it.
pub(crate) struct Fx {
    pub(crate) world: World,
    pub(crate) mine: PathBuf,
    pub(crate) backups: PathBuf,
    pub(crate) stamp: FileStamp,
    pub(crate) confirmations: Mutex<Confirmations<u8>>,
    pub(crate) candidate: TestCandidate,
}

fn make_private(folder: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            make_private(&path);
        } else {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
}

pub(crate) fn asked<'a>(paths: &'a StatePaths, backups: &'a Path, mine: &'a Path, stamp: FileStamp) -> Asked<'a, u8> {
    Asked {
        at: Where::of(paths, backups),
        document: mine,
        stamp,
        epoch: 0,
        target: Target::Same,
        kinds: Kinds::from_bits(Kinds::METADATA).unwrap(),
        signed: false,
        actor: 0,
        who: Actor::Person,
    }
}

impl Fx {
    pub(crate) fn new() -> Self {
        let world = World::new();
        let root = world.paths.root.clone();
        let mine = put(root.parent().unwrap(), "mine.pdf", b"%PDF-1.4 mine");
        let stamp = recto_platform::file_stamp(&mine).unwrap();
        notes(
            &root,
            &SaveNote::Starting {
                path: &mine,
                from: Some(stamp),
                destination: None,
            },
        );
        settled(&root);
        leave_stores(&root, &mine);
        put(&root.join("session"), "record.a.json", &slot_of_a_tab_at(&mine, stamp));
        make_private(&root.join("session"));
        let backups = root.join("backups.noindex");
        Self {
            world,
            mine,
            backups,
            stamp,
            confirmations: new_store(),
            candidate: TestCandidate::default(),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.world.paths.root
    }

    pub(crate) fn offer(&self) -> PlanId {
        let asked = asked(&self.world.paths, &self.backups, &self.mine, self.stamp);
        let looked = look(&asked).unwrap_or_else(|e| panic!("{e:?}"));
        offer(&self.confirmations, &asked, &looked, &mut || 9, Instant::now()).unwrap()
    }

    pub(crate) fn begin(&mut self, id: PlanId, watch: &mut dyn Watch) -> Result<Begun, Stopped> {
        let writers = self.world.writers();
        let asked = asked(&self.world.paths, &self.backups, &self.mine, self.stamp);
        begin(&self.confirmations, &asked, id, READY, &writers, &mut self.candidate, Instant::now(), watch)
    }

    pub(crate) fn candidate_there(&self) -> bool {
        self.mine.parent().unwrap().join(CANDIDATE).exists()
    }

    /// What is under the state's folders a walk that changed nothing leaves as it was.
    pub(crate) fn tree(&self) -> [std::collections::BTreeMap<PathBuf, String>; 2] {
        [tree(&self.root().join("session")), tree(&self.backups)]
    }
}

/// Failure: the walk reaches the barrier with a writer still free, a record the gate can't see, a candidate it never checked, or pins that aren't the survey's.
/// After a walk to the barrier the record is on the drive and the gate reads it, every writer is held, and the candidate was written once and verified once.
#[test]
fn a_walk_to_the_barrier_holds_every_writer_and_leaves_the_record() {
    let mut fx = Fx::new();
    let id = fx.offer();
    let begun = fx.begin(id, &mut Hooks::default()).unwrap_or_else(|stopped| panic!("{stopped:?}"));
    let barrier_at = begun.plan.steps().iter().position(|s| s.effect() == Effect::PersistBarrier).unwrap() as u32;
    assert_eq!(begun.progress.acked(), barrier_at + 1);
    assert_eq!(gate::at(fx.root()), Some(Withheld::Pending));
    assert_eq!(
        fx.world.store.write_record(&record(3), &Default::default(), false).unwrap_err().code,
        "removal_pending"
    );
    assert_eq!(fx.world.lease.report(), "exclusive");
    assert_eq!(begun.quieting.acked().count_ones(), 7);
    let barrier::Looked::Pending(recorded) = barrier::look(fx.root()) else {
        panic!("no record")
    };
    assert_eq!(recorded.plan().digest(), begun.plan.digest());
    let seen = &begun.inventoried;
    assert_eq!(recorded.facts().pins, barrier_pins(&seen.surveyed, &seen.pins, &seen.volumes).unwrap().0);
    assert_eq!(recorded.facts().candidate_name, PathBuf::from(CANDIDATE));
    assert_eq!((fx.candidate.writes, fx.candidate.verifies, fx.candidate.discards), (1, 1, 0));
    assert!(fx.candidate_there());
}

/// Failure: a stop before the barrier leaves a hold, a lease, a record or the candidate (the writers stay quiet for good, a lease is never given again, or a
/// file is left beside the document). For each step from `TakeLeases` to `PersistBarrier`, a stop at its start, and at the moments after it (the leases taken,
/// the step acknowledged), changes nothing and lets everything go.
#[test]
fn a_stop_before_the_barrier_at_any_step_leaves_nothing() {
    let mut stops = vec![(0, Moment::Before), (0, Moment::Leased), (0, Moment::Acknowledged)];
    // The barrier's own step is not asked after: past it nothing may stop.
    stops.extend((1..=10).map(|step| (step, Moment::Before)));
    stops.extend((1..=9).map(|step| (step, Moment::Acknowledged)));
    for (step, moment) in stops {
        let what = format!("step {step} {moment:?}");
        let mut fx = Fx::new();
        let before = fx.tree();
        let id = fx.offer();
        let stopped = fx
            .begin(
                id,
                &mut Hooks {
                    stop_at: Some((step, moment)),
                    ..Hooks::default()
                },
            )
            .unwrap_err();
        assert!(
            matches!(stopped.why, Why::Asked) && matches!(stopped.left, Left::Nothing),
            "{what}: {stopped:?}"
        );
        assert!(!gate::anything_there(fx.root()), "{what}: a record");
        assert_eq!(fx.tree(), before, "{what}: the state changed");
        assert!(!fx.candidate_there(), "{what}: the candidate is left");
        assert_eq!(fx.candidate.writes, fx.candidate.discards, "{what}: what was written was taken away");
        assert!(Leases::take(fx.root(), READY).is_ok(), "{what}: a lease is still held");
        fx.world.assert_everything_is_let_go(&what);
    }
}

/// Failure: the first survey is the only one, so a journal written between it and the holds is in no plan and stays after the removal. A journal of the
/// document written just before the holds stops the walk with `PlanChanged`, before the candidate is written and with no record.
#[test]
fn a_journal_written_before_the_holds_stops_the_walk_before_anything() {
    let mut fx = Fx::new();
    let (root, mine, stamp) = (fx.root().to_path_buf(), fx.mine.clone(), fx.stamp);
    let id = fx.offer();
    let write_another = || {
        let header = JournalHeader::new(1, &mine, Some(stamp), 3, 0);
        put(
            &root.join("session").join("journals"),
            &journal_file_name(Some(stamp), &mine, Some(2)),
            &journal_start(&header, None),
        );
    };
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                run_at: Some((1, Moment::Before, Box::new(write_another))),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    assert!(matches!(stopped.why, Why::PlanChanged), "{stopped:?}");
    assert_eq!(fx.candidate.writes, 0);
    assert!(!gate::anything_there(&root));
    fx.world.assert_everything_is_let_go("after the stop");
}

/// Failure: the confirmation is taken before the leases (a journal made between the check and the walk passes), or a refusal at the leases uses the plan up.
/// A journal added after the offer is `PlanChanged` from the confirmation and uses the plan up; a windowless session holding its lock stops the walk
/// with the plan still there, and once it lets go the same id begins.
#[test]
fn the_confirmation_is_taken_under_the_leases_against_a_plan_made_there() {
    let mut fx = Fx::new();
    let (root, mine, stamp) = (fx.root().to_path_buf(), fx.mine.clone(), fx.stamp);
    let id = fx.offer();
    let header = JournalHeader::new(1, &mine, Some(stamp), 3, 0);
    put(
        &root.join("session").join("journals"),
        &journal_file_name(Some(stamp), &mine, Some(2)),
        &journal_start(&header, None),
    );
    let stopped = fx.begin(id, &mut Hooks::default()).unwrap_err();
    assert!(matches!(stopped.why, Why::Confirm(ConfirmRefusal::PlanChanged)), "{stopped:?}");
    let again = fx.begin(id, &mut Hooks::default()).unwrap_err();
    assert!(matches!(again.why, Why::Confirm(ConfirmRefusal::Unknown)), "used up: {again:?}");

    let mut fx = Fx::new();
    let id = fx.offer();
    let windowless = recto_platform::local::open_private_for_writing(&fx.root().join("run").join("session-windowless.lock"), true).unwrap();
    windowless.try_lock().unwrap();
    let stopped = fx.begin(id, &mut Hooks::default()).unwrap_err();
    assert!(matches!(stopped.why, Why::Busy(Busy::Windowless)), "{stopped:?}");
    drop(windowless);
    let begun = fx.begin(id, &mut Hooks::default());
    assert!(begun.is_ok(), "the plan was not used up by a busy lease: {:?}", begun.err());
}

/// Failure: a queue that ignores its stop is read as quiet, and the walk goes on to write a candidate and a record beside a running index build. The walk
/// stops at `IndexJobs` with `StillRunning`, with every hold let go.
#[test]
fn a_writer_that_wont_stop_stops_the_walk_and_lets_everything_go() {
    let mut fx = Fx::new();
    let gate = Arc::new(Gate::default());
    fx.world.indexer = Indexer::with_runner(&fx.world.paths.corpus, Box::new(ParkedIndex(Arc::clone(&gate))));
    fx.world.indexer.ask(IndexJob {
        path: "/nowhere/1.pdf".into(),
        key: key(1),
    });
    wait_for(|| gate.entered.load(Ordering::SeqCst), "the build never started");
    let id = fx.offer();
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                limit: Some(Duration::ZERO),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(&stopped.why, Why::Quiet(r) if r.writer == recto_core::removal::Writer::IndexJobs && matches!(r.why, quiesce::Why::StillRunning { .. })),
        "{stopped:?}"
    );
    assert!(matches!(stopped.left, Left::Nothing));
    assert_eq!(fx.candidate.writes, 0);
    gate.let_through();
    wait_for(|| fx.world.indexer.hold_for_removal(Instant::now()).is_ok(), "the queue never went quiet");
    fx.world.assert_everything_is_let_go("after the stop");
}

/// Failure: the volumes in use are mounted again (a disk and its copy attached together) and the walk goes on, so a resume could find the copy.
/// With the volume's UUID on a second device, the walk stops `MountedTwice` before the candidate is written; the Mac's own table lets it through (W1).
#[test]
fn a_volume_in_use_that_is_mounted_again_stops_the_walk() {
    let mut fx = Fx::new();
    let id = fx.offer();
    let asked = asked(&fx.world.paths, &fx.backups, &fx.mine, fx.stamp);
    let volume = look(&asked).unwrap().inventoried.volumes[0];
    let uuid = volume.uuid.expect("the temp folder's volume has a UUID");
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                mounts: Some(Some(vec![(volume.dev, uuid), (volume.dev + 1, uuid)])),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    assert!(matches!(stopped.why, Why::MountedTwice), "{stopped:?}");
    assert_eq!(fx.candidate.writes, 0);
    fx.world.assert_everything_is_let_go("after the stop");
}

/// Failure: a `begin` cut short after its rename leaves a record that only `abandon` takes away, and the gate withholds for good; or a record whose first slot
/// reached the drive is taken away (it can't be) or loses its candidate. Stopped at the read-back: no record, nothing left, the candidate gone. Stopped after
/// slot 0: the record stays with the holds and the candidate, which a resume needs.
#[test]
fn a_record_cut_short_before_its_first_slot_is_taken_away() {
    let mut fx = Fx::new();
    let id = fx.offer();
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                barrier: Some(barrier::Point::ReadBack),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    assert!(
        matches!(stopped.why, Why::Barrier(BeginError::Stopped)) && matches!(stopped.left, Left::Nothing),
        "{stopped:?}"
    );
    assert_eq!(gate::at(fx.root()), None, "the record was taken away");
    assert!(!fx.candidate_there() && fx.candidate.discards == 1);
    fx.world.assert_everything_is_let_go("after the cut");

    let mut fx = Fx::new();
    let id = fx.offer();
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                barrier: Some(barrier::Point::Slot0Written),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    let Left::Record(quieting) = stopped.left else {
        panic!("the record was taken away: {:?}", stopped.why)
    };
    assert_eq!(gate::at(fx.root()), Some(Withheld::Pending));
    assert_eq!(quieting.acked().count_ones(), 7, "the holds stay");
    assert!(fx.candidate_there() && fx.candidate.discards == 0, "the record names the candidate");
    assert_eq!(
        fx.world.store.write_record(&record(3), &Default::default(), false).unwrap_err().code,
        "removal_pending"
    );
}

/// Restores what a test made unreadable, so its folder can be removed even when an assertion failed.
struct Unlocked(PathBuf, PathBuf);

impl Drop for Unlocked {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::set_permissions(&self.1, std::fs::Permissions::from_mode(0o600));
    }
}

/// Failure: a `begin` that fails with an I/O error after the record was renamed into place (it can't be read back, and the unlink that would undo it fails
/// too) leaves a record that nothing looks for: the walk says it changed nothing, lets the holds go, and the gate withholds for good. Whatever `begin`
/// failed with, the walk looks for the record; one it can't take away keeps the holds and the candidate as `Left::Record`.
#[test]
fn a_begin_that_fails_after_its_rename_is_looked_for() {
    use std::os::unix::fs::PermissionsExt;
    let mut fx = Fx::new();
    let id = fx.offer();
    let (folder, record) = (fx.root().join("removal"), fx.root().join("removal").join("pending.v1"));
    let _unlock = Unlocked(folder.clone(), record.clone());
    let spoil = || {
        // The record can't be opened again, and the folder won't let it be unlinked.
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    };
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                at_point: Some((barrier::Point::FolderSynced, Box::new(spoil))),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    assert!(matches!(stopped.why, Why::Barrier(BeginError::Io(_))), "{:?}", stopped.why);
    let Left::Record(quieting) = stopped.left else {
        panic!("the record left behind was not looked for: {:?}", stopped.left)
    };
    assert_eq!(gate::at(fx.root()), Some(Withheld::Unreadable));
    assert_eq!(quieting.acked().count_ones(), 7, "the holds stay");
    assert!(fx.candidate_there(), "the candidate stays with the record");
}

/// Failure: the candidate's file can't be taken away and the walk says it changed nothing, so a hidden file is left beside the document unsaid. A stop with
/// a candidate that won't go is `Left::Candidate` with its path, and everything else is let go.
#[test]
fn a_candidate_that_wont_go_is_said() {
    let mut fx = Fx::new();
    fx.candidate.wont_go = true;
    let id = fx.offer();
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                stop_at: Some((9, Moment::Before)),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    let Left::Candidate(path) = &stopped.left else { panic!("{stopped:?}") };
    assert_eq!(path, &fx.mine.parent().unwrap().join(CANDIDATE));
    assert!(path.exists());
    assert!(!gate::anything_there(fx.root()));
    fx.world.assert_everything_is_let_go("after the stop");
}

/// Failure: the document is a different file by the time the holds are taken (a link swapped for another file with the same stamp, as a hard link has) and the
/// walk goes on, writing a candidate from, and a record for, a file that is not the one confirmed. A changed real path is `PlanChanged`, before the candidate.
#[test]
fn a_document_that_is_another_file_under_the_holds_stops_the_walk() {
    let mut fx = Fx::new();
    let dir = fx.mine.parent().unwrap().to_path_buf();
    for folder in ["a", "b"] {
        std::fs::create_dir(dir.join(folder)).unwrap();
        std::fs::hard_link(&fx.mine, dir.join(folder).join("mine.pdf")).unwrap();
    }
    std::os::unix::fs::symlink(dir.join("a"), dir.join("via")).unwrap();
    fx.mine = dir.join("via").join("mine.pdf");
    let id = fx.offer();
    let retarget = || {
        std::fs::remove_file(dir.join("via")).unwrap();
        std::os::unix::fs::symlink(dir.join("b"), dir.join("via")).unwrap();
    };
    let stopped = fx
        .begin(
            id,
            &mut Hooks {
                run_at: Some((1, Moment::Before, Box::new(retarget))),
                ..Hooks::default()
            },
        )
        .unwrap_err();
    assert!(matches!(stopped.why, Why::PlanChanged), "{stopped:?}");
    assert_eq!(fx.candidate.writes, 0);
    fx.world.assert_everything_is_let_go("after the stop");
}
