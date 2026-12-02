//! **What the app keeps of a removal's gate and quiesce** (`docs/design/removal.md`): `qa removal-state`, and whether this app keeps its record, which a removal's
//! leases ask. Clear Leftovers and the ledger are gone (simple removal, S2a); S9's removal builds on what is left here.

pub(crate) mod quiet;

use super::saver::Saver;
use super::sleeper::OnDisk;
use crate::lifecycle::keeping::Keeping;
use recto_agent::AgentError;
use recto_control::removal_store::leftovers::leases::Outside;
use serde_json::{Value, json};

/// The app's part of a removal: which writers its quiesce holds and where the last walk stopped, two bytes for `qa removal-state`. No thread, buffer or handle.
#[derive(Default)]
pub struct Removal {
    quiet: quiet::Seen,
}

impl Removal {
    /// The QA verb of a removal (`qa removal-state`): `None` for any other verb.
    pub(crate) fn qa_verb(&self, verb: &str, outside: impl FnOnce() -> Outside, record: impl FnOnce() -> Value) -> Option<Result<Option<Value>, AgentError>> {
        if verb != "removal_state" {
            return None;
        }
        let outside = outside();
        let mut state = json!({
            "ready": outside.keeps_record && !outside.beside_newer && outside.sleep_pass_done,
            "quiet": self.quiet.report(),
        });
        // What an unfinished removal's record says (`record`) and what the store withholds because of it (`withheld`): no path, no name.
        if let (Some(state), Some(record)) = (state.as_object_mut(), record().as_object()) {
            state.extend(record.clone());
        }
        Some(Ok(Some(state)))
    }
}

/// Whether this app keeps its record for a removal's lease: the lock is held **and** the lifecycle says it keeps it. A late try's or a restore's read can still run
/// `restore_record` from `update/before` while the lock is held and the state isn't `Keeps` yet, so the lock alone is not the lease.
pub(crate) fn keeps_the_record(keeping: Keeping, holds_the_lock: bool) -> bool {
    holds_the_lock && keeping == Keeping::Keeps
}

/// What the app knows that no folder says, for a removal's lease and for QA's `ready`.
pub(crate) fn outside(saver: &Saver, on_disk: &OnDisk, life: &super::Lifecycle) -> Outside {
    Outside {
        keeps_record: keeps_the_record(life.keeping(), saver.store.holds_the_record()),
        beside_newer: saver.store.beside_newer(),
        sleep_pass_done: on_disk.sleeper().older_pass_done(),
    }
}

/// What `qa removal-state` says of an unfinished removal's record: what is there (`removal_store::gate::state`, which reads the disk once), and what the record
/// store has withheld because of it.
pub(crate) fn record_state(saver: &Saver) -> Value {
    json!({
        "record": recto_control::removal_store::gate::state(saver.store.state_root()),
        "withheld": saver.store.withheld().map(recto_control::removal_store::gate::Withheld::code),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Failure (review round 1, 6): a clear goes while the lock is held but a late try's restore is still being taken in, when `restore_record` can still run
    /// from `update/before` under it. Only the lock held and the state `Keeps` is the lease; every state that can still read or try, and every one that doesn't
    /// keep, refuses.
    #[test]
    fn the_record_is_kept_only_when_the_lock_is_held_and_the_state_says_keeps() {
        let not_keeping = [
            Keeping::NotAsked,
            Keeping::Trying {
                since_ms: 0,
                tries: 1,
                as_read: 0,
                asking: false,
                by_update: false,
            },
            Keeping::Restoring { since_ms: 0, claimed: true },
            Keeping::LettingGo,
            Keeping::NotKept,
        ];
        for keeping in not_keeping {
            assert!(!keeps_the_record(keeping, true), "{keeping:?} with the lock held");
        }
        assert!(!keeps_the_record(Keeping::Keeps, false), "kept by the state with no lock");
        assert!(keeps_the_record(Keeping::Keeps, true));
    }
}
