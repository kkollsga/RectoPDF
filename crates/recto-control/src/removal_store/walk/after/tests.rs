//! The walk after the barrier over real folders, locks and queues in a temp state root, in process, with the install and the session filled by fakes: each test
//! names the failure it catches, and none waits out a default deadline.
#![cfg(target_os = "macos")]

use super::*;
use crate::removal_store::barrier::{self, Looked};
use crate::removal_store::gate::{self, Withheld};
use crate::removal_store::quiesce::tests::{Bumps, record};
use crate::removal_store::testing::put;
use crate::removal_store::walk::begin::tests::{CANDIDATE, Fx, Hooks};
use recto_core::removal::Outcome;
use recto_session::record::{JournalHeader, journal_file_name, journal_start};

/// Renames the candidate onto the target, as D4/D5's install does in the end, and reads the target's stamp.
#[derive(Default)]
pub(crate) struct TestInstall {
    pub(crate) refuse_install: Option<CandidateRefused>,
    pub(crate) refuse_read_back: Option<CandidateRefused>,
    /// `read_back` answers with a stamp that is not the one `install` gave (another file at the target).
    pub(crate) other_file_at_read_back: bool,
    pub(crate) installs: u32,
}

impl Install for TestInstall {
    fn install(&mut self, folder: &Path, file: &CandidateFile, target: &Path, _source: FileVersion) -> Result<Installed, CandidateRefused> {
        self.installs += 1;
        if let Some(refused) = self.refuse_install {
            return Err(refused);
        }
        std::fs::rename(folder.join(&file.name), target).map_err(|_| CandidateRefused::Failed)?;
        Ok(Installed {
            stamp: recto_platform::file_stamp(target).map_err(|_| CandidateRefused::Failed)?,
            replaced: None,
        })
    }

    fn read_back(&mut self, target: &Path, _file: &CandidateFile) -> Result<FileStamp, CandidateRefused> {
        if let Some(refused) = self.refuse_read_back {
            return Err(refused);
        }
        let stamp = recto_platform::file_stamp(target).map_err(|_| CandidateRefused::Failed)?;
        Ok(if self.other_file_at_read_back {
            FileStamp { size: stamp.size + 1, ..stamp }
        } else {
            stamp
        })
    }
}

/// Records each call, and how many publishes had been made when the session was cleaned.
pub(crate) struct FakeSession<'a> {
    bumps: &'a Bumps,
    pub(crate) calls: Vec<&'static str>,
    pub(crate) published_at_clean: Option<usize>,
    pub(crate) rewrite: Ack,
    pub(crate) clean: Ack,
    pub(crate) verified: bool,
}

impl<'a> FakeSession<'a> {
    pub(crate) fn new(bumps: &'a Bumps) -> Self {
        Self {
            bumps,
            calls: Vec::new(),
            published_at_clean: None,
            rewrite: Ack::Done,
            clean: Ack::Done,
            verified: true,
        }
    }
}

impl InSession for FakeSession<'_> {
    fn rewrite_record(&mut self, _wanted: &[(ArtifactKey, Pin)], _hold: &RemovalHold) -> Ack {
        self.calls.push("rewrite_record");
        self.rewrite
    }

    fn clear_find(&mut self, _hold: &RemovalHold) -> Ack {
        self.calls.push("clear_find");
        Ack::Done
    }

    fn clean_session(&mut self, _mode: TargetMode, _source_inode: u64, _installed: FileStamp, _hold: &RemovalHold) -> Ack {
        self.calls.push("clean_session");
        self.published_at_clean = Some(self.bumps.published.lock().unwrap().len());
        self.clean
    }

    fn verify(&mut self) -> bool {
        self.calls.push("verify");
        self.verified
    }
}

/// The state of `Fx`, and another document's corpus folder and contents file besides: the plan then has a `Purge(CorpusText)` and a `Purge(GeneratedContents)`.
pub(crate) fn fx() -> Fx {
    let fx = Fx::new();
    let paths = &fx.world.paths;
    recto_platform::local::ensure_private_dir(&paths.corpus).unwrap();
    let app = paths.corpus.join("ab".repeat(32)).join("v4").join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("text.pack"), b"sealed bytes").unwrap();
    recto_platform::local::ensure_private_dir(&paths.generated).unwrap();
    put(&paths.generated, &format!("0123456789abcdef.{}.json", "11".repeat(32)), b"{}");
    fx
}

pub(crate) fn begun(fx: &mut Fx) -> Begun {
    let id = fx.offer();
    fx.begin(id, &mut Hooks::default()).unwrap_or_else(|stopped| panic!("{stopped:?}"))
}

pub(crate) fn go(fx: &Fx, begun: Begun, install: &mut TestInstall, session: &mut FakeSession<'_>, watch: &mut dyn Watch) -> Result<Finished, Box<Stuck>> {
    let at = Where::of(&fx.world.paths, &fx.backups);
    walk_on(begun, &at, &fx.world.writers(), install, session, watch)
}

pub(crate) fn index_of(plan: &Plan, effect: Effect) -> u32 {
    plan.steps().iter().position(|s| s.effect() == effect).unwrap() as u32
}

pub(crate) fn acked_on_disk(fx: &Fx) -> u32 {
    let Looked::Pending(recorded) = barrier::look(fx.root()) else {
        panic!("no record")
    };
    recorded.acked()
}

pub(crate) fn stuck_of(result: Result<Finished, Box<Stuck>>) -> Box<Stuck> {
    match result {
        Err(stuck) => stuck,
        Ok(_) => panic!("the walk finished"),
    }
}

/// Failure: a walk that leaves a store of the target's, keeps the record or the gate, lets the lease stay gated or the store stay held. After a whole walk
/// the journal, backup, corpus folder and contents file are gone, the target holds the candidate's file, the session saw its four calls in order, the record
/// is gone, the lease reads shared, and the store writes once its hold is dropped.
#[test]
fn a_whole_walk_purges_what_the_plan_names_and_retires_the_record() {
    let mut fx = fx();
    let begun = begun(&mut fx);
    let candidate = fx.mine.parent().unwrap().join(CANDIDATE);
    let candidate_inode = recto_platform::file_stamp(&candidate).unwrap().inode;
    let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
    let finished = go(&fx, begun, &mut install, &mut session, &mut Hooks::default()).unwrap_or_else(|stuck| panic!("{:?} at {:?}", stuck.why, stuck.at));

    assert!(matches!(barrier::look(fx.root()), Looked::Nothing));
    assert_eq!(gate::at(fx.root()), None);
    let state = fx.root().join("session");
    assert!(!state.join("journals").read_dir().unwrap().any(|e| e.is_ok()), "the journal is gone");
    assert!(
        !fx.backups
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".pdf")),
        "the backup is gone"
    );
    assert!(!fx.world.paths.corpus.join("ab".repeat(32)).exists(), "the corpus folder is gone");
    assert!(!fx.world.paths.generated.read_dir().unwrap().any(|e| e.is_ok()), "the contents file is gone");
    assert_eq!(
        recto_platform::file_stamp(&fx.mine).unwrap().inode,
        candidate_inode,
        "the document's path holds the candidate"
    );
    assert_eq!(finished.installed.stamp.inode, candidate_inode);
    assert_eq!(session.calls, ["rewrite_record", "clear_find", "clean_session", "verify"]);
    assert_eq!(
        fx.world.lease.report(),
        "shared",
        "the caches' lease looked at the gate again, with the record gone"
    );
    drop(finished.store_hold);
    fx.world.assert_everything_is_let_go("after a whole walk");
}

/// Failure: `ReleaseLeases` lets go of the record store's hold too, so a write made before the record is retired reads the disk, caches `Pending`, and the store
/// refuses every write for the rest of the process. A write at `RetireBarrier`'s `Before` is refused, and one after the walk and the hold's drop goes on.
#[test]
fn a_write_between_release_and_retire_leaves_the_store_able_to_write() {
    let mut fx = fx();
    let begun = begun(&mut fx);
    let retire = index_of(&begun.plan, Effect::RetireBarrier);
    let store = std::sync::Arc::clone(&fx.world.store);
    let refused = std::cell::Cell::new(None);
    let mut hooks = Hooks {
        run_at: Some((
            retire,
            Moment::Before,
            Box::new(|| refused.set(Some(store.write_record(&record(3), &Default::default(), false).unwrap_err().code))),
        )),
        ..Hooks::default()
    };
    let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
    let finished = go(&fx, begun, &mut install, &mut session, &mut hooks).unwrap_or_else(|stuck| panic!("{:?} at {:?}", stuck.why, stuck.at));
    assert_eq!(refused.get(), Some("removal_pending"));
    drop(finished.store_hold);
    store
        .write_record(&record(4), &Default::default(), false)
        .unwrap_or_else(|e| panic!("the store won't write: {}", e.code));
}

/// Every leg of the stop matrix: each step from the one after the barrier to `RetireBarrier`, at each moment. `wanted` picks the legs to run.
fn stop_legs(wanted: &dyn Fn(Effect, Moment) -> bool) -> usize {
    let probe = {
        let mut fx = fx();
        begun(&mut fx).plan
    };
    let barrier_at = index_of(&probe, Effect::PersistBarrier);
    let release = index_of(&probe, Effect::ReleaseLeases);
    let install_at = index_of(&probe, Effect::InstallTarget);
    let last = index_of(&probe, Effect::RetireBarrier);
    let mut run = 0;
    for index in barrier_at + 1..=last {
        for moment in [Moment::Before, Moment::Acted, Moment::Acknowledged] {
            let effect = probe.steps()[index as usize].effect();
            if (index == last && moment != Moment::Before) || !wanted(effect, moment) {
                continue;
            }
            run += 1;
            let mut fx = fx();
            let begun = begun(&mut fx);
            let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
            let mut hooks = Hooks {
                stop_at: Some((index, moment)),
                ..Hooks::default()
            };
            let what = format!("{effect:?} at {moment:?}");
            let stuck = stuck_of(go(&fx, begun, &mut install, &mut session, &mut hooks));
            assert_eq!((stuck.at, stuck.why), (effect, Failed::Asked), "{what}");
            let expected = if moment == Moment::Acknowledged { index + 1 } else { index };
            assert_eq!(acked_on_disk(&fx), expected, "{what}: the slots written");
            assert_eq!(gate::at(fx.root()), Some(Withheld::Pending), "{what}");
            // `ReleaseLeases`' act is the release itself, so from its `Acted` on only the store's hold is left.
            let released = index > release || (index == release && moment != Moment::Before);
            match (&stuck.holding, released) {
                (Holding::All(_), false) => assert_eq!(fx.world.lease.report(), "exclusive", "{what}"),
                (Holding::Store(_), true) => assert_eq!(fx.world.lease.report(), "gated", "{what}: the lease looked at the gate with the record there"),
                (_, _) => panic!("{what}: holding {:?}", stuck.holding),
            }
            assert_eq!(
                fx.world.store.write_record(&record(3), &Default::default(), false).unwrap_err().code,
                "removal_pending",
                "{what}"
            );
            assert!(stuck.held.is_some(), "{what}");
            // What the install did is handed back from the moment it is done, so a continuation can read back and clean the session with it.
            let installed = index > install_at || (index == install_at && moment != Moment::Before);
            assert_eq!(stuck.installed.is_some(), installed, "{what}: what the install did is handed back");
        }
    }
    run
}

/// Failure: a stop past the barrier undoes something, lets a hold go, hands back less than it holds, or acknowledges a step out of order. At the steps that
/// differ in kind (the first purge, the check, the point of no return, the install, the release, the publish, the retirement) and at the moments that matter, a
/// stop hands back everything: the record holds the steps acknowledged before and no more, the gate still withholds, the holds are all there (the lease
/// exclusive) until `ReleaseLeases` and only the store's after it, the install's result is there once it is done, and the store refuses a write.
#[test]
fn a_stop_at_any_step_past_the_barrier_hands_back_everything_and_undoes_nothing() {
    let first_purge = Effect::Purge(Store::Journal);
    let run = stop_legs(&|effect, moment| {
        effect == first_purge
            || effect == Effect::ReleaseLeases
            || matches!(
                (effect, moment),
                (Effect::VerifyRetired, Moment::Before)
                    | (Effect::MarkNoReturn, Moment::Acted)
                    | (Effect::InstallTarget, Moment::Acted)
                    | (Effect::PublishInvalidation, Moment::Acknowledged)
                    | (Effect::RetireBarrier, Moment::Before)
            )
    });
    assert_eq!(run, 11, "the legs that ran");
}

/// The same, at every step and every moment (the whole matrix of the test above). Slow: run it when the walk's order or its holds change.
#[test]
#[ignore = "the whole matrix, about 46 legs; the test above holds one of each kind"]
fn a_stop_at_every_step_and_moment_past_the_barrier_hands_back_everything() {
    let run = stop_legs(&|_, _| true);
    assert!(run > 40, "{run} legs ran");
}

/// Failure: `VerifyRetired` acknowledges without looking again, or looks only at the stores the plan purged, so something of the target's written since
/// (with every writer held, so by a bug) is left behind by a removal that says it is done: a journal (a purged store) and a lopdf temp beside the document (a
/// store the plan never acts on, which a survey under the holds reads as `Unknown`).
#[test]
fn something_of_the_targets_that_came_back_stops_verify_retired() {
    for store in [Store::Journal, Store::WriterTemp] {
        let mut fx = fx();
        let begun = begun(&mut fx);
        let at = index_of(&begun.plan, Effect::VerifyRetired);
        let (root, mine, stamp) = (fx.root().to_path_buf(), fx.mine.clone(), fx.stamp);
        let mut hooks = Hooks {
            run_at: Some((
                at,
                Moment::Before,
                Box::new(|| match store {
                    Store::Journal => {
                        let journals = root.join("session").join("journals");
                        let header = JournalHeader::new(1, &mine, Some(stamp), 3, 0);
                        put(&journals, &journal_file_name(Some(stamp), &mine, None), &journal_start(&header, None));
                    }
                    _ => {
                        let temp = format!("{}1-2.tmp", recto_core::save::writer_temp_prefix(&mine));
                        put(mine.parent().unwrap(), &temp, b"%PDF-1.4 half a save");
                    }
                }),
            )),
            ..Hooks::default()
        };
        let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
        let stuck = stuck_of(go(&fx, begun, &mut install, &mut session, &mut hooks));
        assert_eq!((stuck.at, stuck.why), (Effect::VerifyRetired, Failed::Retired(store)));
        assert_eq!(install.installs, 0, "nothing past the check ran");
    }
}

/// Failure: a purge that stopped (a wanted file got a second name) is acknowledged as done, so the walk goes on past a file it did not remove. The walk stops
/// at the purge with every hold, and the backup is still there.
#[test]
fn a_purge_that_meets_a_hard_link_stops_there_and_keeps_the_holds() {
    let mut fx = fx();
    let begun = begun(&mut fx);
    let at = begun.plan.steps().iter().position(|s| s.effect() == Effect::Purge(Store::Backup)).unwrap() as u32;
    let backup = fx
        .backups
        .read_dir()
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "pdf"))
        .unwrap();
    let link = fx.backups.parent().unwrap().join("second-name");
    let mut hooks = Hooks {
        run_at: Some((at, Moment::Before, Box::new(|| std::fs::hard_link(&backup, &link).unwrap()))),
        ..Hooks::default()
    };
    let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
    let stuck = stuck_of(go(&fx, begun, &mut install, &mut session, &mut hooks));
    assert_eq!(
        (stuck.at, stuck.why),
        (Effect::Purge(Store::Backup), Failed::Purge(Store::Backup, PurgeStop::Linked))
    );
    assert!(matches!(stuck.holding, Holding::All(_)));
    assert!(backup.exists());
}

/// Failure: `PublishInvalidation` is given the wrong `old` (the candidate's stamp, or none for a Save), so the views of the version that was written over
/// aren't dropped; or it runs before the session is clean. It is given the source's inode, once, and after `CleanSession`.
#[test]
fn publish_is_given_the_sources_inode_after_the_session_is_clean() {
    let mut fx = fx();
    let begun = begun(&mut fx);
    let source_inode = begun.facts.source.inode;
    let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
    let finished = go(&fx, begun, &mut install, &mut session, &mut Hooks::default()).unwrap_or_else(|stuck| panic!("{:?}", stuck.why));
    let published = fx.world.bumps.published.lock().unwrap().clone();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].map(|stamp| stamp.inode), Some(source_inode));
    assert_ne!(
        published[0].map(|stamp| stamp.inode),
        Some(finished.installed.stamp.inode),
        "not the candidate's"
    );
    assert_eq!(session.published_at_clean, Some(0), "the session was clean before anything was published");
}

/// Failure: a refused install or read-back is acknowledged, so the walk reports a replacement that didn't happen (or happened and was not read back) as done.
/// Both stop at their step, with the point of no return passed: the outcome is `ReplacementInDoubt` and nothing is said to be unwritten.
#[test]
fn an_install_or_read_back_that_fails_stops_with_the_replacement_in_doubt() {
    for (install_fails, other_file, at, why) in [
        (true, false, Effect::InstallTarget, Failed::Install(CandidateRefused::Failed)),
        (false, false, Effect::ReadBackTarget, Failed::ReadBack(CandidateRefused::Failed)),
        // The read-back answers, but with another file than the install put there.
        (false, true, Effect::ReadBackTarget, Failed::ReadBack(CandidateRefused::Failed)),
    ] {
        let mut fx = fx();
        let begun = begun(&mut fx);
        let mut install = TestInstall::default();
        let refusal = Some(CandidateRefused::Failed);
        if install_fails {
            install.refuse_install = refusal;
        } else if other_file {
            install.other_file_at_read_back = true;
        } else {
            install.refuse_read_back = refusal;
        }
        let mut session = FakeSession::new(&fx.world.bumps);
        let stuck = stuck_of(go(&fx, begun, &mut install, &mut session, &mut Hooks::default()));
        assert_eq!((stuck.at, stuck.why), (at, why));
        let outcome = stuck.progress.outcome(&stuck.plan).unwrap();
        assert_eq!(outcome, Outcome::ReplacementInDoubt);
        assert!(!outcome.nothing_written());
        assert!(
            session.calls.iter().all(|call| *call != "clean_session"),
            "the session was not made clean over a replacement in doubt"
        );
    }
}

/// Failure: the session port's answer is ignored, so a session that could not be cleaned (or that still names the removed history, or that wrote its record
/// but not durably) ends a walk that says it is complete.
#[test]
fn a_session_step_that_fails_stops_the_walk() {
    let cases = [
        (Ack::Done, Ack::Failed, true, Effect::CleanSession),
        (Ack::Done, Ack::Done, false, Effect::VerifyFinal),
        (Ack::DoneNotDurable, Ack::Done, true, Effect::Rewrite(Store::SessionRecord)),
    ];
    for (rewrite, clean, verified, at) in cases {
        let mut fx = fx();
        let begun = begun(&mut fx);
        let (mut install, mut session) = (TestInstall::default(), FakeSession::new(&fx.world.bumps));
        (session.rewrite, session.clean, session.verified) = (rewrite, clean, verified);
        let stuck = stuck_of(go(&fx, begun, &mut install, &mut session, &mut Hooks::default()));
        assert_eq!((stuck.at, stuck.why), (at, Failed::Session(at)));
        assert!(matches!(barrier::look(fx.root()), Looked::Pending(_)), "the record stays");
    }
}

/// What the walk hands back stays small: a `Stuck` is boxed (a stop is the rare path) and the walk moves its state by value between steps, so a field added to
/// either is seen here. The bounds are from the compiler at 1,224 bytes for `Stuck`.
#[test]
fn what_the_walk_hands_back_stays_small() {
    assert!(size_of::<Stuck>() <= 1280, "Stuck is {} bytes", size_of::<Stuck>());
    assert!(size_of::<Walk>() <= 1280, "Walk is {} bytes", size_of::<Walk>());
}
