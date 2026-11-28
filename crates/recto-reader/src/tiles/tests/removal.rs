//! A removal's bump of the renders' floors (`tiles/removal.rs`).

use super::*;
use recto_core::nav::{Link, LinkTarget, PageLinks};

fn drawn() -> Outcome {
    Outcome::Drawn {
        kind: TileKind::Colour,
        low_res: None,
    }
}

/// Failure: a page of the old version, drawn, read for its text or read for its links before the quiesce, lands after it and is kept: as a tile on
/// screen, as the text a copy or a redaction's selection is made of, or as the links a click follows. Each kind of job planned before the bump lands
/// as cancelled (and is asked for again), and nothing of it is held. Seen failing with `raise_floors` not storing the floor.
#[test]
fn a_draw_text_or_links_job_planned_before_the_bump_lands_as_stale() {
    let mut reader = reader_on(10);

    // A draw: it's asked for again, and nothing is kept of the first.
    let draw = a_draw_job(&mut reader, DrawKind::Tile);
    let (held, cancelled) = (reader.cache.entries.len(), reader.counts().cancelled);
    assert_eq!(super::super::removal::raise_floors(&mut reader), 1);
    reader.finish(draw, drawn());
    assert_eq!(reader.counts().cancelled, cancelled + 1, "a draw planned before the bump isn't kept");
    assert_eq!(reader.cache.entries.len(), held, "no tile of it is kept");

    // A text read.
    settle(&mut reader);
    reader.select_all();
    let read = settle_to_text(&mut reader).expect("what shows is read");
    let (page, cancelled) = (read.position, reader.counts().cancelled);
    super::super::removal::raise_floors(&mut reader);
    reader.finish(
        read,
        Outcome::Text {
            text: page_with_line_at(700.0),
            checked: true,
        },
    );
    assert_eq!(reader.counts().cancelled, cancelled + 1, "a text read planned before the bump isn't kept");
    let again = settle_to_text(&mut reader).expect("its page is read again, under the new floor");
    assert_eq!(again.position, page);
    reader.finish(
        again,
        Outcome::Text {
            text: page_with_line_at(700.0),
            checked: true,
        },
    );
    assert_eq!(reader.counts().cancelled, cancelled + 1, "and that one is kept");

    // A links read.
    let (x, y) = reader.docs.shown().unwrap().document_point(0, 50.0, 20.0).unwrap();
    assert_eq!(reader.pointer_link(x, y), None, "not read yet");
    let job = reader.next_job().expect("its links are asked for first");
    assert!(matches!(job.kind, JobKind::Links), "{job:?}");
    super::super::removal::raise_floors(&mut reader);
    let links = PageLinks {
        links: vec![Link {
            rect: [10.0, 10.0, 100.0, 30.0],
            target: LinkTarget::Page { page: 4, within: None },
        }],
        ..PageLinks::default()
    };
    reader.finish(job, Outcome::Links(Some(Arc::new(links))));
    assert_eq!(reader.pointer.link_pages_held(), 0, "links read before the bump aren't held");
}

/// Failure: a tab that isn't showing (warm) keeps a late render of the old file, because only the tab on screen was raised. A job planned for a warm
/// tab's view before the bump lands as cancelled. Seen failing with only the showing tab's view raised.
#[test]
fn every_held_view_is_raised_not_only_the_one_showing() {
    let mut reader = reader_on(10);
    let job = a_draw_job(&mut reader, DrawKind::Tile);
    assert_eq!(job.tab, 1);
    reader.activate(2, 10, 0, map(), &[1], None, Spread::Single);
    assert!(reader.docs.views.contains_key(&1) && reader.docs.hot == Some(2), "tab 1 is warm");
    let cancelled = reader.counts().cancelled;
    assert_eq!(super::super::removal::raise_floors(&mut reader), 2, "both views");
    reader.finish(job, drawn());
    assert_eq!(reader.counts().cancelled, cancelled + 1, "a warm tab's late render is refused");
}

/// Failure: pages left undrawn during and after a removal, because the floor was put past every generation to come and refuses them too. A job planned
/// after the bump is kept. Seen failing with the floor set one past `next_generation`.
#[test]
fn a_job_planned_after_the_bump_is_kept() {
    let mut reader = reader_on(3);
    super::super::removal::raise_floors(&mut reader);
    // The very first job planned after the bump (a floor one past the next generation refuses exactly this one).
    let job = reader.next_job().expect("a job");
    let outcome = match &job.kind {
        JobKind::Size => Outcome::Size(letter()),
        JobKind::Links => Outcome::Links(None),
        JobKind::Traits => Outcome::Heavy(false),
        _ => drawn(),
    };
    let cancelled = reader.counts().cancelled;
    reader.finish(job, outcome);
    assert_eq!(reader.counts().cancelled, cancelled, "planned after the bump, it lands");
}

/// Failure (the property the removal's second call relies on): work started between the quiesce and the install of the new version reads the old file
/// and lands under the new floor, so an old render publishes after the removal. A job planned between two bumps is refused by the second. Seen failing
/// with a second call that does nothing after a first.
#[test]
fn a_job_planned_between_two_bumps_is_refused_by_the_second() {
    let mut reader = reader_on(3);
    super::super::removal::raise_floors(&mut reader);
    let between = a_draw_job(&mut reader, DrawKind::Tile);
    super::super::removal::raise_floors(&mut reader);
    let cancelled = reader.counts().cancelled;
    reader.finish(between, drawn());
    assert_eq!(reader.counts().cancelled, cancelled + 1, "refused by the second bump");
}

/// Failure: every removal blanks the pages the person is reading: the bump drops the tiles, the selection or sends the host something. Nothing on screen
/// changes: no op for the host, the tiles still cached, the selection kept. Seen failing with `cache.drop_tab` in the bump.
#[test]
fn the_bump_changes_nothing_on_screen() {
    let mut reader = reader_on(10);
    settle(&mut reader);
    reader.select_all();
    let read = settle_to_text(&mut reader).expect("what shows is read");
    reader.finish(
        read,
        Outcome::Text {
            text: page_with_line_at(700.0),
            checked: true,
        },
    );
    let (tiles, selected) = (reader.cache.entries.len(), reader.pointer.selection_range());
    assert!(tiles > 0 && selected.is_some(), "something to keep");
    reader.host.take_ops();
    super::super::removal::raise_floors(&mut reader);
    assert!(reader.host.take_ops().is_empty(), "the host is told nothing");
    assert_eq!(reader.cache.entries.len(), tiles, "every tile is still held");
    assert_eq!(reader.pointer.selection_range(), selected, "the selection is kept");
}

/// What isn't held here: a running job's cancel word comes from a live renderer (`CancelHandle`, `recto-render-service`), which no test here can make
/// without a new seam, so the call to `cancel_before` is untested. The floor refuses the job's result either way and the cancel only saves the drawing
/// thread's time. This holds that a running job without one (as every test's is) is no fault.
#[test]
fn a_running_job_without_a_cancel_word_is_no_fault() {
    let mut reader = reader_on(3);
    let job = a_draw_job(&mut reader, DrawKind::Tile);
    reader.work.note_started(&job, None);
    assert_eq!(super::super::removal::raise_floors(&mut reader), 1);
    let cancelled = reader.counts().cancelled;
    reader.finish(job, drawn());
    assert_eq!(reader.counts().cancelled, cancelled + 1);
}
