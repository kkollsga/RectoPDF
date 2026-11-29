//! The walk to the barrier over real folders, locks and queues in a temp state root, in process: each test names the failure it catches, and none waits out a
//! default deadline.
#![cfg(target_os = "macos")]

use super::*;
use recto_core::removal::{Format, Found, LEDGER_LIMITS, Ledger, Link, Owner, Survey, TargetMode, lineage};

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
