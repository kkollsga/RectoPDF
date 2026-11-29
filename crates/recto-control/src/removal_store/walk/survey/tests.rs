//! The removal's survey over real folders, and the record's pins made from it. Nothing is launched and nothing waits but the ledger's own thread.

use super::*;
use crate::removal_store::barrier::fixture::walked_to_the_barrier;
use crate::removal_store::caches::tests::World;
use crate::removal_store::coverage_tests::plan_of;
use crate::removal_store::destinations_tests::{leave_stores, notes, settled};
use crate::removal_store::record::tests::slot_of_a_tab_at;
use crate::removal_store::testing::{limits, put, version};
use recto_agent::saving::SaveNote;
use recto_core::removal::{
    Actor, ArtifactKey, BarrierFacts, Decoded, Effect, Format, Found, Kinds, Owner, Plan, Request, decode_barrier, encode_barrier, plan,
};
use recto_platform::folder::Identity;
use recto_testpdf::TempDir;

/// Failure: the removal's survey leaves a store out (an adapter not run), so a plan over an empty state says "incomplete" or, worse, a store is read as
/// "nothing found" when it was never looked at. Over an empty state every enumerated store is complete and the plan is made.
#[test]
fn the_removals_survey_runs_every_adapter() {
    let w = World::new();
    let ledger = w.ledger();
    let lineage = lineage(&ledger, version(7), &w.mine, &LEDGER_LIMITS).unwrap();
    let backups = w.dir.join("backups.noindex");
    let at = Where {
        state_root: &w.dir,
        backups: &backups,
        corpus: &w.corpus,
        contents: &w.contents,
    };
    let (surveyed, _) = survey_lineage(&at, &lineage, TargetMode::Save).unwrap();
    let inventory = surveyed.inventory();
    for store in Store::ALL.into_iter().filter(|s| s.enumerated()) {
        assert!(inventory.complete().contains(store), "{store:?} was not surveyed");
    }
    assert!(inventory.history(), "the lineage was noted");
    plan_of(&surveyed).unwrap();
}

/// Failure: a removal of a real state reaches its barrier with `BadPins` (the record's slot not pinned), pins sit on the wrong volume, or the survey
/// isn't of the document that was asked about. The state has a ledger the app's own notes began, a journal, a backup and a record slot of the document.
#[test]
fn a_real_state_of_the_targets_history_plans_and_its_record_encodes() {
    let dir = TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-walk-");
    let root = dir.join("state");
    let mine = put(&dir, "mine.pdf", b"%PDF-1.4 mine");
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
    let (backups, corpus, contents) = (root.join("backups.noindex"), root.join("corpus.noindex"), root.join("contents.noindex"));
    // A contents file of another document: a removal clears every document's caches (owner, 2026-11-27), so it is the target's and pinned.
    std::fs::create_dir_all(&contents).unwrap();
    let cached = put(&contents, &format!("0123456789abcdef.{}.json", "11".repeat(32)), b"{}");
    let at = Where {
        state_root: &root,
        backups: &backups,
        corpus: &corpus,
        contents: &contents,
    };
    let inventoried = survey_for_removal(&at, &mine, stamp, TargetMode::Save).unwrap();
    let request = Request::new(Kinds::from_bits(Kinds::METADATA).unwrap(), TargetMode::Save, false);
    let removal: Plan = plan(&request, &inventoried.surveyed.inventory(), &DESIGN_LIMITS).unwrap();
    let (_, cached_key) = inventoried
        .surveyed
        .inventory()
        .artifacts()
        .iter()
        .find_map(|a| inventoried.surveyed.key(a.id).filter(|(store, _)| *store == Store::GeneratedContents))
        .expect("the cache file is in the inventory");
    assert_eq!(
        inventoried.pins.get(&cached_key),
        recto_platform::folder::identity_at(&cached),
        "and pinned by what it is"
    );
    let acted_on: Vec<Store> = removal
        .steps()
        .iter()
        .flat_map(|step| removal.artifacts(step))
        .filter_map(|id| inventoried.surveyed.key(*id).map(|(store, _)| store))
        .collect();
    for store in [Store::Journal, Store::Backup, Store::SessionRecord] {
        assert!(acted_on.contains(&store), "the plan doesn't act on {store:?}");
    }

    assert_eq!(
        inventoried.volumes.len(),
        1,
        "the state folder and the backups folder are on one device, which is listed once"
    );
    let (pins, roots) = barrier_pins(&inventoried.surveyed, &inventoried.pins, &inventoried.volumes).unwrap();
    assert_eq!(roots.len(), 1, "one state folder, one volume");
    let facts = BarrierFacts {
        target: inventoried.canonical.clone(),
        source: inventoried.version,
        candidate_name: ".mine.pdf.new-1".into(),
        candidate: FileVersion {
            volume: Some([4; 16]),
            inode: 99,
            size: 20,
            mtime_ns: 5,
        },
        candidate_sha: [9; 32],
        roots,
        actor: Actor::Person,
        pins,
    };
    let progress = walked_to_the_barrier(&removal);
    let encoded = encode_barrier(&removal, &inventoried.surveyed, &DESIGN_LIMITS, &progress, &facts).unwrap();
    let Decoded::Pending(recorded) = decode_barrier(&encoded.bytes) else {
        panic!("the record doesn't read back")
    };
    let mut steps = 0;
    for step in removal.steps() {
        if matches!(step.effect(), Effect::Purge(_) | Effect::Rewrite(_)) {
            assert!(recorded.wanted(step).is_some(), "{:?} names no pinned artifact", step.effect());
            steps += 1;
        }
    }
    assert!(steps >= 3, "a journal, a backup and a record slot are acted on");

    // The file is written after the question was asked: the survey is of another version.
    std::fs::write(&mine, b"%PDF-1.4 mine, edited since").unwrap();
    assert_eq!(survey_for_removal(&at, &mine, stamp, TargetMode::Save).unwrap_err(), SurveyError::Changed);
}

/// Failure: the volumes are looked at once and a disk that came or went while the adapters ran is not noticed, so a pin's root names a volume that
/// isn't the one it was made on. The second look differs here, and the survey says so.
#[test]
fn volumes_that_changed_while_the_adapters_ran_refuse() {
    let w = World::new();
    let backups = w.dir.join("backups.noindex");
    let at = Where {
        state_root: &w.dir,
        backups: &backups,
        corpus: &w.corpus,
        contents: &w.contents,
    };
    let stamp = recto_platform::file_stamp(&w.mine).unwrap();
    let looks = std::cell::Cell::new(0);
    let take = || {
        looks.set(looks.get() + 1);
        vec![Volume {
            dev: looks.get(),
            uuid: Some([1; 16]),
        }]
    };
    assert_eq!(
        survey_taking(&at, &w.mine, stamp, TargetMode::Save, &take).unwrap_err(),
        SurveyError::VolumesChanged
    );
    let same = || vec![Volume { dev: 1, uuid: Some([1; 16]) }];
    assert!(survey_taking(&at, &w.mine, stamp, TargetMode::Save, &same).is_ok_and(|i| i.volumes == same()));
}

/// Failure: two roots on one device with two UUIDs (one swapped for a link to another disk between the looks) are listed as one volume with the first's
/// UUID, so a pin is made against a UUID that may be the other disk's.
#[test]
fn one_device_seen_with_two_uuids_has_none() {
    let mut seen = volumes_from([(10, Some(A)), (20, Some(B)), (10, Some(B)), (20, Some(B)), (30, None), (30, None)].into_iter());
    seen.sort_by_key(|v| v.dev);
    assert_eq!(
        seen,
        vec![
            Volume { dev: 10, uuid: None },
            Volume { dev: 20, uuid: Some(B) },
            Volume { dev: 30, uuid: None }
        ]
    );
}

const A: [u8; 16] = [0xA; 16];
const B: [u8; 16] = [0xB; 16];

fn identity(dev: u64, ino: u64, kind: Kind) -> Identity {
    Identity { dev, ino, kind }
}

/// A survey of these artifacts (store, name, owner), and the pins its keys are given.
fn surveyed(found: &[(Store, &str, Owner)], pins: &[(usize, Identity)]) -> (Surveyed, Pins) {
    let mut survey = Survey::new(&limits(64));
    let mut noted = Pins::default();
    for (at, (store, name, owner)) in found.iter().enumerate() {
        let key = ArtifactKey::of(*store, name.as_bytes());
        survey
            .add(Found {
                store: *store,
                key,
                owner: *owner,
                format: Format::Current,
            })
            .unwrap();
        if let Some((_, id)) = pins.iter().find(|(position, _)| *position == at) {
            noted.note(key, *id).unwrap();
        }
    }
    (survey.finish().unwrap(), noted)
}

fn volumes() -> Vec<Volume> {
    vec![
        Volume { dev: 10, uuid: Some(A) },
        Volume { dev: 20, uuid: Some(B) },
        Volume { dev: 30, uuid: None },
    ]
}

/// Failure: a pin names the wrong volume (the record's root is read at a resume against the volume list, so a wrong position is another disk's inode), a
/// volume nobody's pinned on is listed, an artifact the plan doesn't act on is pinned, or a pin that can't be placed passes (a link, an inode 0, a volume
/// with no UUID to find it by, two volumes with one UUID) so the barrier would be made of what a resume can't find.
#[test]
fn each_pin_lands_on_its_volume_and_what_cant_be_placed_refuses() {
    let found = [
        (Store::Journal, "j", Owner::Target),
        (Store::CorpusText, "c", Owner::Target),
        (Store::Backup, "u", Owner::Unrelated),
    ];
    let both = [
        (0, identity(10, 5, Kind::File)),
        (1, identity(20, 6, Kind::Folder)),
        (2, identity(10, 7, Kind::File)),
    ];
    let (s, pins) = surveyed(&found, &both);
    let (made, roots) = barrier_pins(&s, &pins, &volumes()).unwrap();
    assert_eq!(roots, vec![A, B]);
    assert_eq!(
        made,
        vec![
            Some(Pin {
                root: 0,
                inode: 5,
                kind: PinKind::File
            }),
            Some(Pin {
                root: 1,
                inode: 6,
                kind: PinKind::Folder
            }),
            None,
        ],
        "the unrelated artifact is not pinned though its key is in the pins"
    );

    // Only the second volume is used: it is root 0, and the first isn't listed.
    let (s, pins) = surveyed(&found[1..2], &[(0, identity(20, 6, Kind::Folder))]);
    let (made, roots) = barrier_pins(&s, &pins, &volumes()).unwrap();
    assert_eq!((roots, made[0].unwrap().root), (vec![B], 0));

    let refused = |pin: Option<Identity>, volumes: &[Volume]| {
        let (s, pins) = surveyed(&found[..1], &pin.map(|id| vec![(0, id)]).unwrap_or_default());
        barrier_pins(&s, &pins, volumes).unwrap_err()
    };
    assert_eq!(refused(None, &volumes()), PinsRefused::Unpinned(Store::Journal));
    assert_eq!(
        refused(Some(identity(40, 5, Kind::File)), &volumes()),
        PinsRefused::NoVolume(Store::Journal),
        "a device that is on no volume"
    );
    assert_eq!(
        refused(Some(identity(30, 5, Kind::File)), &volumes()),
        PinsRefused::NoVolume(Store::Journal),
        "a volume with no UUID"
    );
    assert_eq!(refused(Some(identity(10, 5, Kind::Link)), &volumes()), PinsRefused::BadKind(Store::Journal));
    assert_eq!(refused(Some(identity(10, 0, Kind::File)), &volumes()), PinsRefused::BadKind(Store::Journal));
    let twin = [Volume { dev: 10, uuid: Some(A) }, Volume { dev: 20, uuid: Some(A) }];
    let (s, pins) = surveyed(&found[..2], &both[..2]);
    assert_eq!(barrier_pins(&s, &pins, &twin).unwrap_err(), PinsRefused::SameVolumeTwice);
}
