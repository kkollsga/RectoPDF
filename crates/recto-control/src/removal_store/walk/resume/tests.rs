//! A resume and an abandon over real folders, locks and queues in a temp state root, in process: each test names the failure it catches, and none waits out a
//! default deadline.
#![cfg(target_os = "macos")]

use super::*;
use crate::record_store::HoldRefused;
use crate::removal_store::barrier::fixture::{pending_at, reopened, rig};
use crate::removal_store::barrier::{Flow, Looked, Opts, Point};
use crate::removal_store::quiesce::tests::{READY, World};
use crate::removal_store::walk::after::Failed;
use crate::removal_store::walk::after::tests::{FakeSession, TestInstall, acked_on_disk, begun, fx, go, index_of, stuck_of};
use crate::removal_store::walk::begin::tests::{Fx, Hooks, asked};
use crate::removal_store::walk::begin::{Moment, begin, look, offer};
use recto_core::removal::Plan;
use recto_core::save::Target;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

const A: [u8; 16] = [0xA; 16];
const B: [u8; 16] = [0xB; 16];
const SHA: [u8; 32] = [7; 32];

fn version(inode: u64) -> FileVersion {
    FileVersion {
        volume: Some(A),
        inode,
        size: 10,
        mtime_ns: 3,
    }
}

fn facts() -> BarrierFacts {
    BarrierFacts {
        target: "/d/a.pdf".into(),
        source: version(5),
        candidate_name: ".a.pdf.removal-1".into(),
        candidate: version(6),
        candidate_sha: SHA,
        roots: vec![A],
        actor: recto_core::removal::Actor::Person,
        pins: Vec::new(),
    }
}

fn file(version: FileVersion, sha: [u8; 32]) -> Seen {
    Seen::File {
        stamp: FileStamp {
            size: version.size,
            mtime_ns: version.mtime_ns,
            device: 1,
            inode: version.inode,
        },
        volume: version.volume,
        sha,
    }
}

/// The source as the record has it, and the candidate as the record has it.
fn source() -> Seen {
    file(version(5), [1; 32])
}

fn candidate() -> Seen {
    file(version(6), SHA)
}

/// Failure: a resume that decides what the files are by their path, size or time instead of their identity (an inode and a volume), so another file at the
/// target is taken for the source and overwritten, or a candidate that is another file is installed; or one that leaves the SHA out of the candidate's compare.
/// Every rule of the table, for a Save and a Save As.
#[test]
fn standing_decides_by_identity_and_never_by_path_or_size() {
    let facts = facts();
    let stand = |mode, installed, target, candidate| standing(mode, installed, target, candidate, &facts);
    let installed = Standing::Installed(Installed {
        stamp: match candidate() {
            Seen::File { stamp, .. } => stamp,
            _ => unreachable!(),
        },
        replaced: None,
    });
    for mode in [TargetMode::Save, TargetMode::SaveAs] {
        // The install is acknowledged: the target must be the candidate.
        assert_eq!(
            stand(mode, true, candidate(), Seen::Missing),
            installed,
            "{mode:?}: acknowledged, and the candidate is the target"
        );
        assert_eq!(
            stand(mode, true, source(), Seen::Missing),
            Standing::Uncertain(Uncertain::TargetNotCandidate),
            "{mode:?}: acknowledged, the source is there"
        );
        assert_eq!(
            stand(mode, true, Seen::Missing, Seen::Missing),
            Standing::Uncertain(Uncertain::TargetNotCandidate),
            "{mode:?}: acknowledged, nothing is there"
        );
        // Not acknowledged, and the rename landed before its slot: the same as installed.
        assert_eq!(stand(mode, false, candidate(), Seen::Missing), installed, "{mode:?}: the rename landed");
        // Not acknowledged and the candidate is gone, or is another file.
        assert_eq!(
            stand(mode, false, source(), Seen::Missing),
            Standing::Uncertain(Uncertain::CandidateGone),
            "{mode:?}"
        );
        assert_eq!(
            stand(mode, false, source(), file(version(8), SHA)),
            Standing::Uncertain(Uncertain::CandidateGone),
            "{mode:?}: another inode at the candidate's place"
        );
        // The candidate's version with another SHA is not the candidate, wherever it is.
        let other_sha = file(version(6), [9; 32]);
        assert_eq!(
            stand(mode, false, source(), other_sha),
            Standing::Uncertain(Uncertain::CandidateGone),
            "{mode:?}: the SHA decides"
        );
        assert_ne!(
            stand(mode, false, other_sha, candidate()),
            installed,
            "{mode:?}: a target with the candidate's version and another SHA is not the candidate"
        );
        // Anything unreadable is uncertain, at either path.
        for (target, candidate_at) in [
            (Seen::Unreadable, candidate()),
            (source(), Seen::Unreadable),
            (Seen::Unreadable, Seen::Unreadable),
        ] {
            for acked in [false, true] {
                assert_eq!(
                    stand(mode, acked, target, candidate_at),
                    Standing::Uncertain(Uncertain::Unreadable),
                    "{mode:?} {acked}"
                );
            }
        }
    }
    // A Save goes on only when the target is the source.
    assert_eq!(stand(TargetMode::Save, false, source(), candidate()), Standing::GoOn);
    assert_eq!(
        stand(TargetMode::Save, false, Seen::Missing, candidate()),
        Standing::Uncertain(Uncertain::SourceChanged)
    );
    // The same size, time and path with another inode is another file.
    let same_size_other_inode = file(FileVersion { inode: 55, ..version(5) }, [1; 32]);
    assert_eq!(
        stand(TargetMode::Save, false, same_size_other_inode, candidate()),
        Standing::Uncertain(Uncertain::SourceChanged),
        "an inode left out of the source compare would call this the source"
    );
    // The same inode on another volume is another file.
    let other_volume = file(FileVersion { volume: Some(B), ..version(5) }, [1; 32]);
    assert_eq!(
        stand(TargetMode::Save, false, other_volume, candidate()),
        Standing::Uncertain(Uncertain::SourceChanged)
    );
    // A Save As onto a file that is there, or onto nothing, goes on: the install port checks what it replaces.
    assert_eq!(stand(TargetMode::SaveAs, false, Seen::Missing, candidate()), Standing::GoOn);
    assert_eq!(stand(TargetMode::SaveAs, false, source(), candidate()), Standing::GoOn);
    assert_eq!(stand(TargetMode::SaveAs, false, same_size_other_inode, candidate()), Standing::GoOn);
}

/// Failure: a UUID found on two devices takes the first (a disk and its copy attached together: the resume purges on the copy), or a root that isn't mounted
/// is skipped (the purge's volume is then missing, or another), or an unreadable table is read as an empty one.
#[test]
fn volumes_are_found_by_uuid_once() {
    let vol = |dev, uuid| Volume { dev, uuid: Some(uuid) };
    assert_eq!(
        volumes_by_uuid(&[A, B], Some(&[(20, B), (10, A), (30, [0xC; 16])])),
        Some(vec![vol(10, A), vol(20, B)]),
        "in roots' order"
    );
    assert_eq!(volumes_by_uuid(&[], Some(&[])), Some(vec![]));
    assert_eq!(volumes_by_uuid(&[A], Some(&[(10, A), (20, A)])), None, "a UUID on two devices");
    assert_eq!(volumes_by_uuid(&[A, B], Some(&[(10, A)])), None, "a root that isn't mounted");
    assert_eq!(volumes_by_uuid(&[A], None), None, "a table that couldn't be read");
}

/// Reads what is at a path by `stat`, with the fake SHA `TestCandidate` gives its file (the SHA's logic is held by the pure `standing`).
struct TestLook;

impl Look for TestLook {
    fn look(&mut self, path: &Path) -> Seen {
        match recto_platform::file_stamp(path) {
            Ok(stamp) => Seen::File {
                stamp,
                volume: recto_platform::volume::volume_identity(path),
                sha: SHA,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Seen::Missing,
            Err(_) => Seen::Unreadable,
        }
    }
}

/// Every name under `dir` (not what they are: a resumed walk's inodes and times differ from an uninterrupted one's).
fn names(dir: &Path) -> BTreeSet<PathBuf> {
    fn go(folder: &Path, root: &Path, out: &mut BTreeSet<PathBuf>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            out.insert(entry.path().strip_prefix(root).unwrap().to_owned());
            if entry.path().is_dir() {
                go(&entry.path(), root, out);
            }
        }
    }
    let mut out = BTreeSet::new();
    go(dir, dir, &mut out);
    out
}

/// What the state looks like after a whole walk that nothing interrupted.
fn uninterrupted() -> BTreeSet<PathBuf> {
    let mut fx = fx();
    let begun = begun(&mut fx);
    let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
    let finished = go(&fx, begun, &mut install, &mut session, &mut Hooks::default()).unwrap_or_else(|stuck| panic!("{:?}", stuck.why));
    drop(finished.store_hold);
    names(fx.root().parent().unwrap())
}

fn index_after(plan: &Plan, effect: Effect) -> u32 {
    index_of(plan, effect)
}

/// One leg of the matrix: a walk killed at `(pick(plan), moment)` (everything dropped whole), a new process over the same folder, and a resume that ends as
/// the uninterrupted walk does.
fn leg(pick: &dyn Fn(&Plan) -> u32, moment: Moment, expected: &BTreeSet<PathBuf>) {
    let mut fx = fx();
    let begun = begun(&mut fx);
    let index = pick(&begun.plan);
    let retire = index_of(&begun.plan, Effect::RetireBarrier);
    let what = format!("step {index} {moment:?}");
    let mut install = TestInstall::default();
    {
        let mut session = FakeSession::new(&fx.world.bumps);
        let mut hooks = Hooks {
            stop_at: Some((index, moment)),
            ..Hooks::default()
        };
        let stuck = stuck_of(go(&fx, begun, &mut install, &mut session, &mut hooks));
        assert_eq!(stuck.why, Failed::Asked, "{what}");
        drop(stuck);
    }
    fx.world = fx.world.restarted();
    assert_eq!(fx.world.lease.report(), "gated", "{what}: a new process, with the record there");

    let (root, store) = (fx.root().to_path_buf(), std::sync::Arc::clone(&fx.world.store));
    let released_at_retire = std::cell::Cell::new(false);
    let mut hooks = Hooks {
        run_at: (index == retire).then(|| -> crate::removal_store::walk::begin::tests::Run<'_> {
            (
                retire,
                Moment::Before,
                Box::new(|| {
                    // `ReleaseLeases` is acknowledged in the record, so the resume holds what a walk that got there holds: the store's hold only, and no slot written.
                    let Looked::Pending(recorded) = barrier::look(&root) else {
                        panic!("no record")
                    };
                    assert_eq!(recorded.acked(), retire, "{what}: the early release wrote a slot");
                    assert_eq!(
                        Leases::take(&root, READY).map(drop),
                        Err(Busy::RemovalPending),
                        "{what}: the leases are free (only the record stops them)"
                    );
                    assert_eq!(store.hold_for_removal().err(), Some(HoldRefused::AlreadyHeld), "{what}: the store stays held");
                    released_at_retire.set(true);
                }),
            )
        }),
        ..Hooks::default()
    };
    let at = Where::of(&fx.world.paths, &fx.backups);
    let writers = fx.world.writers();
    let mut session = FakeSession::new(&fx.world.bumps);
    let finished = resume(&at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut hooks).unwrap_or_else(|stop| panic!("{what}: {stop:?}"));
    assert_eq!(released_at_retire.get(), index == retire, "{what}");
    assert_eq!(install.installs, 1, "{what}: installed once over the whole history");
    assert_eq!(&names(fx.root().parent().unwrap()), expected, "{what}: the state's tree");
    assert!(matches!(barrier::look(fx.root()), Looked::Nothing), "{what}: the record is gone");
    drop(finished.store_hold);
    fx.world.assert_everything_is_let_go(&what);
    let writers = fx.world.writers();
    let again = resume(&at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default());
    assert!(
        matches!(again.as_ref().map_err(|stop| &**stop), Err(ResumeStop::Nothing)),
        "{what}: a second resume"
    );
}

/// Failure: a resume after a kill ends differently from a whole walk: holds not taken again (a purge refused, or `publish` past its assert), an install done
/// twice (the rename of a missing candidate fails), a step repeated that isn't idempotent, a lease left gated, or a state tree that differs. One leg at each
/// phase boundary, so each path between two slots is crossed once: eleven legs. The `RetireBarrier` leg also holds that a resume past `ReleaseLeases` holds only
/// the store, with no slot written.
#[test]
fn a_resume_after_a_kill_at_each_phase_ends_as_a_whole_walk_does() {
    let expected = uninterrupted();
    let before = |effect: Effect| -> Box<dyn Fn(&Plan) -> u32> { Box::new(move |plan| index_after(plan, effect)) };
    let mut legs = 0;
    for effect in [
        Effect::Rewrite(Store::SessionRecord),
        Effect::ClearFindText,
        Effect::Purge(Store::Journal),
        Effect::VerifyRetired,
        Effect::MarkNoReturn,
        Effect::ReadBackTarget,
        Effect::CleanSession,
        Effect::PublishInvalidation,
        Effect::RetireBarrier,
    ] {
        leg(&*before(effect), Moment::Before, &expected);
        legs += 1;
    }
    for (effect, moment) in [(Effect::InstallTarget, Moment::Acted), (Effect::ReleaseLeases, Moment::Acted)] {
        leg(&*before(effect), moment, &expected);
        legs += 1;
    }
    assert_eq!(legs, 11);
}

/// The whole matrix of the test above: every step after the barrier at each moment (`RetireBarrier` at its start only), 46 legs. Slow: run it when the walk's
/// order, its holds or the resume change.
#[test]
#[ignore = "the whole matrix, about 46 legs; the test above holds one leg at each phase boundary"]
fn a_resume_after_a_kill_at_every_step_and_moment_ends_as_a_whole_walk_does() {
    let expected = uninterrupted();
    let probe = {
        let mut fx = fx();
        begun(&mut fx).plan
    };
    let (barrier_at, last) = (index_of(&probe, Effect::PersistBarrier), index_of(&probe, Effect::RetireBarrier));
    let mut legs = 0;
    for index in barrier_at + 1..=last {
        for moment in [Moment::Before, Moment::Acted, Moment::Acknowledged] {
            if index == last && moment != Moment::Before {
                continue;
            }
            leg(&|_| index, moment, &expected);
            legs += 1;
        }
    }
    assert!(legs > 40, "{legs} legs ran");
}

/// Kills a walk at `Before` of `effect` and returns what is left for a new process: the state's tree with identities.
fn killed_before(fx: &mut Fx, effect: Effect, install: &mut TestInstall) {
    let begun = begun(fx);
    let index = index_of(&begun.plan, effect);
    let mut session = FakeSession::new(&fx.world.bumps);
    let mut hooks = Hooks {
        stop_at: Some((index, Moment::Before)),
        ..Hooks::default()
    };
    drop(stuck_of(go(fx, begun, install, &mut session, &mut hooks)));
}

/// What a refused resume must have left: the record as it was, every hold and lease free, and the token given back.
fn assert_nothing_done(fx: &Fx, acked: u32, before: &[std::collections::BTreeMap<PathBuf, String>; 2], what: &str) {
    assert_eq!(acked_on_disk(fx), acked, "{what}: the record's slots");
    assert_eq!(&fx.tree(), before, "{what}: the state changed");
    assert_eq!(fx.world.lease.report(), "gated", "{what}: the lease");
    assert_eq!(
        Leases::take(fx.root(), READY).map(drop),
        Err(Busy::RemovalPending),
        "{what}: a lease is still held"
    );
    let soon = Instant::now() + Duration::from_secs(10);
    drop(
        fx.world
            .indexer
            .hold_for_removal(soon)
            .unwrap_or_else(|e| panic!("{what}: the indexer stayed held: {e:?}")),
    );
    drop(
        fx.world
            .generator
            .hold_for_removal(soon)
            .unwrap_or_else(|e| panic!("{what}: the generator stayed held: {e:?}")),
    );
    // Not held (`AlreadyHeld` is looked at first, so `Withheld` means no hold is on it), and the record still withholds.
    assert_eq!(fx.world.store.hold_for_removal().err(), Some(HoldRefused::Withheld), "{what}: the store's hold");
    drop(reopened(fx.root()));
}

/// Failure: a resume classifies a Save by the target's existence, so a document replaced by another file (a new inode) after the kill is overwritten by the
/// install. The resume says `SourceChanged`, does nothing, and lets everything go.
#[test]
fn a_resume_refuses_a_target_that_is_another_file_and_does_nothing() {
    let mut fx = fx();
    let mut install = TestInstall::default();
    killed_before(&mut fx, Effect::InstallTarget, &mut install);
    let other = fx.mine.with_file_name("other.pdf");
    std::fs::write(&other, b"%PDF-1.4 another file").unwrap();
    std::fs::rename(&other, &fx.mine).unwrap();
    fx.world = fx.world.restarted();
    let (acked, before) = (acked_on_disk(&fx), fx.tree());

    let at = Where::of(&fx.world.paths, &fx.backups);
    let (writers, mut session) = (fx.world.writers(), FakeSession::new(&fx.world.bumps));
    let stop = resume(&at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default()).unwrap_err();
    assert!(matches!(*stop, ResumeStop::Uncertain(Uncertain::SourceChanged)), "{stop:?}");
    assert_eq!(install.installs, 0);
    drop((writers, session));
    assert_nothing_done(&fx, acked, &before, "a changed target");
}

/// Failure: a Save As record is resumed before `VerifyRetired` with a source path guessed from the ledger (a stale link makes the survey look at the wrong
/// place and pass). The record has no path for the source, so the resume says `SourceUnknown` and leaves the record as it was.
#[test]
fn a_save_as_resume_before_verify_retired_refuses_for_want_of_the_source() {
    let mut fx = fx();
    let destination = fx.mine.with_file_name("copy.pdf");
    let mut install = TestInstall::default();
    {
        let mut ask = asked(&fx.world.paths, &fx.backups, &fx.mine, fx.stamp);
        ask.target = Target::NewFile(&destination);
        let looked = look(&ask).unwrap_or_else(|e| panic!("{e:?}"));
        let id = offer(&fx.confirmations, &ask, &looked, &mut || 9, Instant::now()).unwrap();
        let writers = fx.world.writers();
        let begun = begin(
            &fx.confirmations,
            &ask,
            id,
            READY,
            &writers,
            &mut fx.candidate,
            Instant::now(),
            &mut Hooks::default(),
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
        let index = index_of(&begun.plan, Effect::VerifyRetired);
        let mut session = FakeSession::new(&fx.world.bumps);
        let mut hooks = Hooks {
            stop_at: Some((index, Moment::Before)),
            ..Hooks::default()
        };
        let at = Where::of(&fx.world.paths, &fx.backups);
        drop(stuck_of(walk_on_for(&at, &writers, begun, &mut install, &mut session, &mut hooks)));
    }
    fx.world = fx.world.restarted();
    let (acked, before) = (acked_on_disk(&fx), fx.tree());

    let at = Where::of(&fx.world.paths, &fx.backups);
    let (writers, mut session) = (fx.world.writers(), FakeSession::new(&fx.world.bumps));
    let stop = resume(&at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default()).unwrap_err();
    assert!(matches!(*stop, ResumeStop::SourceUnknown), "{stop:?}");
    drop((writers, session));
    assert_nothing_done(&fx, acked, &before, "a Save As");
}

fn walk_on_for(
    at: &Where<'_>,
    writers: &crate::removal_store::quiesce::Writers<'_>,
    begun: Begun,
    install: &mut TestInstall,
    session: &mut FakeSession<'_>,
    watch: &mut Hooks<'_>,
) -> Result<Finished, Box<Stuck>> {
    super::super::after::walk_on(begun, at, writers, install, session, watch)
}

/// Failure: a kept walk can't be continued in its own process: `resume_stuck` doesn't let go of the holds first (the leases are still held, so `take_resuming`, which comes first, says `Busy(Windowless)`), or
/// after a failed `Held::retire` the record is gone and the caches' lease is left gated for the process's life.
#[test]
fn a_kept_stuck_walk_is_resumed_in_its_own_process() {
    let mut fx = fx();
    let walking = begun(&mut fx);
    let backup = index_of(&walking.plan, Effect::Purge(Store::Backup));
    let mut install = TestInstall::default();
    let mut session = FakeSession::new(&fx.world.bumps);
    let mut hooks = Hooks {
        stop_at: Some((backup, Moment::Before)),
        ..Hooks::default()
    };
    let stuck = stuck_of(go(&fx, walking, &mut install, &mut session, &mut hooks));
    let at = Where::of(&fx.world.paths, &fx.backups);
    let writers = fx.world.writers();
    let finished =
        resume_stuck(stuck, &at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default()).unwrap_or_else(|s| panic!("{s:?}"));
    assert!(
        !fx.backups
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".pdf")),
        "the backup is gone"
    );
    assert_eq!(fx.world.lease.report(), "shared");
    drop((finished.store_hold, writers, session));
    fx.world.assert_everything_is_let_go("a kept walk resumed");

    // A retirement that failed after the record was taken away: the walk's `Held` is gone, the record too.
    let mut fx = self::fx();
    let walking = begun(&mut fx);
    let retire = index_of(&walking.plan, Effect::RetireBarrier);
    let mut install = TestInstall::default();
    let mut session = FakeSession::new(&fx.world.bumps);
    let mut hooks = Hooks {
        stop_at: Some((retire, Moment::Before)),
        ..Hooks::default()
    };
    let mut stuck = stuck_of(go(&fx, walking, &mut install, &mut session, &mut hooks));
    stuck.held.take().unwrap().retire(&stuck.plan, &mut stuck.progress).unwrap();
    assert_eq!(fx.world.lease.report(), "gated", "the lease has not looked again");
    let at = Where::of(&fx.world.paths, &fx.backups);
    let writers = fx.world.writers();
    let finished =
        resume_stuck(stuck, &at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default()).unwrap_or_else(|s| panic!("{s:?}"));
    assert_eq!(
        fx.world.lease.report(),
        "shared",
        "the caches' lease looked at the gate again, with the record gone"
    );
    drop((finished.store_hold, writers, session));
    fx.world.assert_everything_is_let_go("a failed retirement resumed");
}

/// Failure: an abandon takes away a record a step may have been done under (the purged history can then never be got back), or leaves the caches' lease gated
/// for the process's life. A record cut short before its first slot goes, and a gated lease reads shared; one with slot 0 stays, with `RecoveryRequired`.
#[test]
fn abandon_takes_away_only_a_record_nothing_was_done_under() {
    let world = World::new();
    let root = world.paths.root.clone();
    let rig = rig();
    let mut progress = rig.progress();
    let stop_at_read_back = |point: Point| if point == Point::ReadBack { Flow::Stop } else { Flow::Go };
    let opts = Opts {
        at: &stop_at_read_back,
        ..Opts::standard()
    };
    assert!(rig.begin(&root, &mut progress, &opts).is_err());
    let world = world.restarted();
    assert_eq!(world.lease.report(), "gated");
    let backups = root.join("backups.noindex");
    let at = Where::of(&world.paths, &backups);
    assert_eq!(abandon(&at, Some(&world.lease)), Ok(()));
    assert_eq!(gate::at(&root), None);
    assert_eq!(world.lease.report(), "shared", "the lease looked at the gate again");
    assert_eq!(abandon(&at, Some(&world.lease)), Err(AbandonStop::Nothing));

    let world = World::new();
    pending_at(&world.paths.root, 0);
    let world = world.restarted();
    let at = Where::of(&world.paths, &backups);
    assert_eq!(abandon(&at, Some(&world.lease)), Err(AbandonStop::RecoveryRequired));
    assert_eq!(gate::at(&world.paths.root), Some(Withheld::Pending), "the record stays");
}

/// Failure: a resumed walk's `Quiesce(Journals)` is refused as `AlreadyHeld` (or takes a fresh hold the record refuses): a resume could never take the holds
/// again. With a record there a fresh `Quieting` is refused `Withheld`; a resuming one acknowledges the hold it was given, then `SleepFiles`, and asked for
/// `Journals` twice says `AlreadyHeld`.
#[test]
fn a_resuming_quieting_acknowledges_the_hold_it_was_given() {
    use crate::record_store::{HoldRefused, RemovalHold};
    use crate::removal_store::leftovers::leases::Leases;
    use crate::removal_store::quiesce::{Quieting, Refused, Why};
    use recto_core::removal::Writer;
    let mut fx = fx();
    let begun = begun(&mut fx);
    let held = begun.held;
    // Every hold and lease the walk had goes, as in a new process; the record stays.
    drop(begun.quieting.into_history());
    let writers = fx.world.writers();
    let limit = Duration::from_secs(10);
    let root = fx.root().to_path_buf();

    let mut fresh = Quieting::new(Leases::take_resuming(&root, READY, &held).unwrap(), limit);
    assert_eq!(
        fresh.ack(Writer::Journals, &writers),
        Err(Refused {
            writer: Writer::Journals,
            why: Why::Record(HoldRefused::Withheld)
        })
    );
    drop(fresh);

    let hold = RemovalHold::resuming(&fx.world.store, &held).unwrap();
    let mut resuming = Quieting::resuming(Leases::take_resuming(&root, READY, &held).unwrap(), limit, hold);
    assert_eq!(resuming.ack(Writer::Journals, &writers), Ok(()));
    assert_eq!(resuming.ack(Writer::SleepFiles, &writers), Ok(()));
    assert!(resuming.history().is_some(), "the hold is the proof the purges take");
    assert_eq!(
        resuming.ack(Writer::Journals, &writers),
        Err(Refused {
            writer: Writer::Journals,
            why: Why::AlreadyHeld
        })
    );
}

/// Failure: a resume that is refused after the leases and the seven holds were taken (here the indexer is missing at `IndexJobs`, after `Journals` took the
/// store's hold) leaves one of them held for the process's life: a lease, the store's hold or the token. Nothing is left held, and the record stays.
#[test]
fn a_resume_refused_after_the_holds_are_taken_leaves_nothing_held() {
    use crate::removal_store::quiesce::{Refused, Why, Writers};
    let mut fx = fx();
    let mut install = TestInstall::default();
    killed_before(&mut fx, Effect::Purge(Store::Journal), &mut install);
    fx.world = fx.world.restarted();
    let (acked, before) = (acked_on_disk(&fx), fx.tree());

    let at = Where::of(&fx.world.paths, &fx.backups);
    let writers = Writers {
        indexer: None,
        ..fx.world.writers()
    };
    let mut session = FakeSession::new(&fx.world.bumps);
    let stop = resume(&at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default()).unwrap_err();
    assert!(
        matches!(
            *stop,
            ResumeStop::Quiet(Refused {
                writer: Writer::IndexJobs,
                why: Why::NoLease
            })
        ),
        "{stop:?}"
    );
    drop((writers, session));
    assert_nothing_done(&fx, acked, &before, "a refusal after the holds");
}

/// A kept walk stopped at `Before` of `effect`, with the world it is in.
fn kept_at(effect: Effect) -> (Fx, Box<Stuck>, TestInstall) {
    let mut fx = fx();
    let walking = begun(&mut fx);
    let index = index_of(&walking.plan, effect);
    let mut install = TestInstall::default();
    let mut session = FakeSession::new(&fx.world.bumps);
    let mut hooks = Hooks {
        stop_at: Some((index, Moment::Before)),
        ..Hooks::default()
    };
    let stuck = stuck_of(go(&fx, walking, &mut install, &mut session, &mut hooks));
    drop(session);
    (fx, stuck, install)
}

/// Failure: a kept walk is resumed under another state root's `at` (a copy of the same record there passes every look but the one that asks whose it is), or a
/// record that has gone from its name, and the walk's holds are let go before the refusal, so the `Stuck` the caller keeps is no longer whole. Both are
/// `Kept(NotOurs)` with the `Stuck` handed back, still holding everything, and the first is refused before any look at the other root.
#[test]
fn a_kept_stuck_walk_is_refused_whole_for_another_root_or_a_record_that_is_gone() {
    let (fx, stuck, mut install) = kept_at(Effect::Purge(Store::Backup));
    let other = World::new();
    let removal = other.paths.root.join("removal");
    recto_platform::local::ensure_private_dir(&removal).unwrap();
    std::fs::copy(fx.root().join("removal").join("pending.v1"), removal.join("pending.v1")).unwrap();
    let (writers, mut session) = (fx.world.writers(), FakeSession::new(&fx.world.bumps));
    let elsewhere = Where::of(&other.paths, &fx.backups);
    let stop = resume_stuck(
        stuck,
        &elsewhere,
        READY,
        &writers,
        &mut TestLook,
        &mut install,
        &mut session,
        &mut Hooks::default(),
    )
    .unwrap_err();
    let ResumeStop::Kept(why, stuck) = *stop else { panic!("{stop:?}") };
    assert!(matches!(*why, ResumeStop::NotOurs(Withheld::Pending)), "{why:?}");
    assert!(matches!(stuck.holding, Holding::All(_)) && stuck.held.is_some());
    assert_eq!(fx.world.lease.report(), "exclusive", "nothing was let go");
    // And it is still whole: the right root continues it.
    let at = Where::of(&fx.world.paths, &fx.backups);
    let finished =
        resume_stuck(stuck, &at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default()).unwrap_or_else(|s| panic!("{s:?}"));
    drop(finished.store_hold);

    let (fx, stuck, mut install) = kept_at(Effect::Purge(Store::Backup));
    std::fs::remove_file(fx.root().join("removal").join("pending.v1")).unwrap();
    let (writers, mut session) = (fx.world.writers(), FakeSession::new(&fx.world.bumps));
    let at = Where::of(&fx.world.paths, &fx.backups);
    let stop = resume_stuck(stuck, &at, READY, &writers, &mut TestLook, &mut install, &mut session, &mut Hooks::default()).unwrap_err();
    let ResumeStop::Kept(why, stuck) = *stop else { panic!("{stop:?}") };
    assert!(matches!(*why, ResumeStop::NotOurs(Withheld::Pending)), "{why:?}");
    assert!(matches!(stuck.holding, Holding::All(_)) && stuck.held.is_some());
    assert_eq!(fx.world.lease.report(), "exclusive", "nothing was let go");
}
