use super::*;
use crate::core::controls::UiAction;
use crate::testkit::headless::{Disk, HeadlessApp};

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
    let each: Vec<u32> = engines.iter().map(|engine| engine.selection().raise_floors_for_removal()).collect();
    assert!(each.iter().all(|raised| *raised >= 1), "each pane holds a view: {each:?}");
    assert_eq!(renders(&inner.engine, &inner.panes), each.iter().sum::<u32>(), "the sum of every pane's");
    assert_eq!(renders(&inner.engine, &inner.panes), each.iter().sum::<u32>(), "and the same again");
}
