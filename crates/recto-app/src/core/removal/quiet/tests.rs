use super::*;
use crate::core::controls::UiAction;
use crate::testkit::headless::{Disk, HeadlessApp};
use recto_agent::{Code, exit};

/// A comparison of two plain documents, laid out in its two panes.
fn compared() -> HeadlessApp {
    let disk = Disk::new();
    let (first, second) = (disk.pdf("one.pdf", 5), disk.pdf("two.pdf", 5));
    let app = disk.start();
    app.open(&first);
    app.open(&second);
    let row = app.tabs().into_iter().find(|row| row.tab == app.tabs()[0].tab).expect("its row");
    app.act(UiAction::Row { row, adding: true });
    app.settle();
    app
}

/// Failure: a comparison's second pane keeps a late render of the old file, because the bump reached the primary page view only. `renders` is the sum of
/// every pane's page view, each of which holds a view; and a second call changes nothing. Seen failing with the primary engine only.
#[test]
fn the_removal_bump_reaches_every_pane() {
    let app = compared();
    let inner = std::sync::Arc::clone(app.core());
    let engines = inner.panes.engines(&inner.engine);
    assert_eq!(engines.len(), 2, "a comparison has two panes");
    let each: Vec<u32> = engines.iter().map(|engine| engine.removal().raise_floors()).collect();
    assert!(each.iter().all(|raised| *raised >= 1), "each pane holds a view: {each:?}");
    assert_eq!(renders(&inner.engine, &inner.panes), each.iter().sum::<u32>(), "the sum of every pane's");
    assert_eq!(renders(&inner.engine, &inner.panes), each.iter().sum::<u32>(), "and the same again");
}

fn removal_state(inner: &crate::core::Inner) -> serde_json::Value {
    inner
        .qa_session_verb("removal_state", "")
        .expect("a QA verb")
        .expect("its answer")
        .expect("a state")
}

/// Failure: an agent can't see that a removal holds the app's writers, or why it stopped; or a walk that stopped leaves the app unable to index or save. Seven
/// acknowledgments show seven codes and the lease exclusive; the walk's release clears them and the lease reads shared; another program using the caches stops the
/// walk at `agent_exports` with `REMOVAL_BUSY`, `BUSY` and Q1's words, the stop is kept in the state, and the lease reads shared.
#[test]
fn a_quiesce_in_the_app_is_seen_in_qa_state_and_let_go() {
    use recto_control::removal_store::leftovers::leases::{Leases, Outside};
    use recto_control::removal_store::quiesce::{OTHER_PROGRAM, Quieting};
    /// A limit no loaded machine reaches: a build that opening the document started is stopped and waited for, however slow the helper is.
    const GENEROUS: std::time::Duration = std::time::Duration::from_secs(60);
    use recto_core::removal::Writer;

    let disk = Disk::new();
    let doc = disk.pdf("one.pdf", 3);
    let root = disk.paths().root.clone();
    let app = disk.builder().indexing(true).open(&doc).start();
    app.settle();
    let inner = std::sync::Arc::clone(app.core());
    let ready = Outside {
        keeps_record: true,
        beside_newer: false,
        sleep_pass_done: true,
    };
    let lease = || inner.host.session.caches_report();
    let removal = inner.tools.removal();
    let in_app = InTheApp {
        engine: &inner.engine,
        panes: &inner.panes,
        tools: &inner.tools,
    };
    let writers = writers(&inner.host.session, &inner.saver.store, &in_app);
    let all = [
        Writer::Journals,
        Writer::SleepFiles,
        Writer::IndexJobs,
        Writer::HeadingJobs,
        Writer::AgentExports,
        Writer::Renders,
        Writer::ClipboardOffers,
    ];
    assert_eq!(removal_state(&inner)["quiet"], serde_json::json!({ "acked": [], "stopped": null }), "at rest");

    let mut quieting = Quieting::new(Leases::take(&root, ready).expect("leases"), GENEROUS);
    for writer in all {
        ack(removal, &mut quieting, writer, &writers).unwrap_or_else(|e| panic!("{writer:?}: {}", e.message));
    }
    let state = removal_state(&inner);
    assert_eq!(state["quiet"]["acked"].as_array().map(Vec::len), Some(7), "{state}");
    assert_eq!(state["quiet"]["stopped"], serde_json::Value::Null);
    assert_eq!(lease(), "exclusive");
    release(removal, quieting);
    assert_eq!(removal_state(&inner)["quiet"]["acked"], serde_json::json!([]));
    assert_eq!(lease(), "shared");

    // Another program uses the caches: a second descriptor holds the lock shared.
    let other = recto_platform::local::open_private_for_writing(&root.join("run").join("caches.lock"), true).unwrap();
    other.try_lock_shared().unwrap();
    let mut quieting = Quieting::new(Leases::take(&root, ready).expect("leases"), GENEROUS);
    let mut stopped = None;
    for writer in all {
        if let Err(error) = ack(removal, &mut quieting, writer, &writers) {
            stopped = Some(error);
            break;
        }
    }
    let error = stopped.expect("the walk went on past another program");
    assert_eq!(
        (error.code, error.exit, error.message.as_str()),
        (Code::REMOVAL_BUSY, exit::BUSY, OTHER_PROGRAM)
    );
    let state = removal_state(&inner);
    assert_eq!(state["quiet"], serde_json::json!({ "acked": [], "stopped": "agent_exports" }), "{state}");
    assert_eq!(lease(), "shared");
    release(removal, quieting);
    other.unlock().unwrap();
}

/// Failure: a writer the plan asks for has no name here (or a bit past the byte), so `qa removal-state` can't show that a removal holds it, and `acked` silently drops
/// it. `Writer::ALL` is `recto-core`'s and private, so the plan's own quiesce steps are the list: they are `WRITERS`, in order.
#[test]
fn every_writer_the_plan_asks_for_is_named_in_plan_order() {
    use recto_control::removal_store::barrier::fixture::rig;
    use recto_core::removal::Effect;
    let planned: Vec<Writer> = rig()
        .plan
        .steps()
        .iter()
        .filter_map(|step| match step.effect() {
            Effect::Quiesce(writer) => Some(writer),
            _ => None,
        })
        .collect();
    assert_eq!(planned, WRITERS.to_vec());
}
