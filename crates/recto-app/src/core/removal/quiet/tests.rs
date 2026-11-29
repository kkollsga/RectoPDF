use super::*;
use crate::core::controls::UiAction;
use crate::testkit::headless::{Disk, HeadlessApp, applied_as_the_host};
use recto_agent::{Code, exit};

/// A comparison of two plain documents, laid out in its two panes.
fn compared() -> HeadlessApp {
    compared_files().0
}

/// [`compared`], with the path of its first document.
fn compared_files() -> (HeadlessApp, std::path::PathBuf) {
    let disk = Disk::new();
    let (first, second) = (disk.pdf("one.pdf", 5), disk.pdf("two.pdf", 5));
    let app = disk.start();
    app.open(&first);
    app.open(&second);
    let row = app.tabs().into_iter().find(|row| row.tab == app.tabs()[0].tab).expect("its row");
    app.act(UiAction::Row { row, adding: true });
    app.settle();
    (app, first)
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

/// What an engine holds of tiles, in bytes, and how many jobs it has finished.
fn held(engine: &recto_reader::Engine) -> (u64, u64) {
    let report = engine.report().0;
    let bytes = report["tiles"]["attached_bytes"].as_u64().unwrap() + report["tiles"]["kept_bytes"].as_u64().unwrap();
    (bytes, report["counts"]["jobs"].as_u64().unwrap())
}

/// Failure: a comparison's other pane keeps the target's old pictures after a removal, or a removal redraws documents it didn't touch. `published` with the
/// stamp of `one.pdf` drops that document's tiles in the pane that shows it, whichever pane that is, and the other pane's tiles and jobs are as they were;
/// then the dropped pane redraws. Seen failing with the primary engine only, and with every view matched. The offers bump in it is `offers`, the ticket
/// bump `snapshot_tool.rs`'s own tests hold (`raise_ticket_for_removal`): it isn't shown here, as nothing in the headless app reaches a landed offer without a new seam.
#[test]
fn a_published_removal_drops_the_targets_views_in_every_pane_and_no_other() {
    let (app, one) = compared_files();
    let inner = std::sync::Arc::clone(app.core());
    let engines = inner.panes.engines(&inner.engine);
    // The window's view of each pane, taken as the host takes it, until each holds tiles.
    let view = recto_reader::Viewport {
        x: 0.0,
        y: 0.0,
        width: 600.0,
        height: 900.0,
        frame_width: 600.0,
        magnification: 1.0,
        backing: 2.0,
        live: false,
        scrolled_to: u64::MAX,
    };
    for engine in &engines {
        applied_as_the_host(&engine.set_viewport(view));
    }
    app.wait_until("each pane holds tiles", || {
        for engine in &engines {
            applied_as_the_host(&engine.drain());
            engine.applied();
        }
        engines.iter().all(|engine| held(engine).0 > 0)
    });
    app.settle();
    let before: Vec<(u64, u64)> = engines.iter().map(held).collect();
    assert!(before.iter().all(|(bytes, _)| *bytes > 0), "each pane shows tiles: {before:?}");
    // Nothing is drawn again until it is let go of, so what is held right after is what the drop left.
    for engine in &engines {
        engine.hold_drawing(true);
    }
    let in_app = InTheApp {
        engine: &inner.engine,
        panes: &inner.panes,
        tools: &inner.tools,
    };
    assert_eq!(in_app.published(Some(recto_platform::file_stamp(&one).unwrap())), 1, "one view of that file");
    let after: Vec<(u64, u64)> = engines.iter().map(held).collect();
    let dropped: Vec<usize> = (0..2).filter(|at| after[*at].0 == 0).collect();
    assert_eq!(dropped.len(), 1, "exactly one pane lost its tiles: {before:?} then {after:?}");
    let other = 1 - dropped[0];
    assert_eq!(after[other], before[other], "the other pane's tiles and jobs are as they were");
    for engine in &engines {
        engine.hold_drawing(false);
    }
    app.settle();
    assert!(held(&engines[dropped[0]]).0 > 0, "it redraws from the file");
    assert_eq!(held(&engines[other]).1, before[other].1, "and the other pane drew nothing");
}
