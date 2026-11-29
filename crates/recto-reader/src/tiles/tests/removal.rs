//! A removal's bump of the renders' floors (`tiles/removal.rs`).

use super::*;
use recto_core::nav::{Link, LinkTarget, PageLinks};
use recto_platform::FileStamp;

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

// ---- `publish` (4d-2): the second bump, and what the floor can't reach ----

/// The version a removal's walk writes over, as the app's views hold it (device zeroed) and as the walk has it (the whole `stat`, device 42).
fn version(size: u64) -> FileStamp {
    FileStamp {
        size,
        mtime_ns: 1,
        device: 0,
        inode: 7,
    }
}

fn walk(size: u64) -> FileStamp {
    FileStamp { device: 42, ..version(size) }
}

fn own_at(file: &str, stamp: FileStamp) -> PageMap {
    PageMap {
        files: vec![PathBuf::from(file)],
        own: Some(stamp),
        ..map()
    }
}

/// A reader whose tab 1 shows `/d/a.pdf` at `stamp`, settled.
fn shown_at(stamp: FileStamp, pages: u32) -> Reader {
    let mut reader = Reader::new();
    reader.set_viewport(view(0.0));
    reader.activate(1, pages, 0, own_at("/d/a.pdf", stamp), &[], None, Spread::Single);
    reader.set_viewport(view(0.0));
    settle(&mut reader);
    reader
}

fn held_of(reader: &Reader, tab: u32) -> usize {
    reader.cache.entries.values().filter(|entry| entry.tab == tab).count()
}

/// The selection's page texts and the links held, read for what is on screen.
fn read_text_and_links(reader: &mut Reader) {
    reader.select_all();
    let read = settle_to_text(reader).expect("what shows is read");
    reader.finish(
        read,
        Outcome::Text {
            text: page_with_line_at(700.0),
            checked: true,
        },
    );
    let (x, y) = reader.docs.shown().unwrap().document_point(0, 50.0, 20.0).unwrap();
    assert_eq!(reader.pointer_link(x, y), None);
    let job = reader.next_job().expect("its links are asked for");
    let links = PageLinks {
        links: vec![Link {
            rect: [10.0, 10.0, 100.0, 30.0],
            target: LinkTarget::Page { page: 4, within: None },
        }],
        ..PageLinks::default()
    };
    reader.finish(job, Outcome::Links(Some(Arc::new(links))));
}

/// [`settle`], keeping every op the page view hands the host on the way.
fn settle_recording(reader: &mut Reader) -> Vec<Op> {
    let mut ops = Vec::new();
    for _ in 0..10_000 {
        ops.extend(reader.host.take_ops());
        reader.applied();
        let Some(job) = reader.next_job() else { break };
        let outcome = match &job.kind {
            JobKind::Size => Outcome::Size(letter()),
            JobKind::Links => Outcome::Links(None),
            JobKind::ImageBoxes { .. } => Outcome::ImageUnder(crate::image_pick::Under::No),
            JobKind::Traits => Outcome::Heavy(false),
            JobKind::Text { .. } | JobKind::Draw { .. } => drawn_or_failed(&job),
        };
        reader.finish(job, outcome);
        ops.extend(reader.drain(MAX_ATTACH_PER_TURN));
        reader.applied();
    }
    ops.extend(reader.host.take_ops());
    ops
}

fn drawn_or_failed(job: &Job) -> Outcome {
    match job.kind {
        JobKind::Text { .. } => Outcome::TextFailed,
        _ => drawn(),
    }
}

fn text_pages(reader: &Reader) -> u64 {
    reader.pointer.selecting.report()["text_pages_held"].as_u64().unwrap()
}

/// Failure: a redacted page's old pixels, text or links stay held, or come back on screen, after the removal finished. After `publish` of the version
/// written over, the hot view's tiles, texts and links are gone, the screen is cleared, the old worker is let go of, and nothing drawn before is shown
/// again. Seen failing with: no `drop_tab`; `file_changed` left out; no `Reopen`.
#[test]
fn publish_drops_what_the_old_version_left_on_screen_and_in_the_selection() {
    let mut reader = shown_at(version(1), 10);
    read_text_and_links(&mut reader);
    let before: HashSet<u64> = reader.cache.entries.values().filter(|entry| entry.attached).map(|entry| entry.id).collect();
    assert!(
        !before.is_empty() && text_pages(&reader) > 0 && reader.pointer.link_pages_held() > 0,
        "something to drop"
    );
    reader.host.take_ops();
    reader.work.take_renewals();

    assert_eq!(super::super::removal::publish(&mut reader, Some(walk(1))), 1);
    let ops = reader.host.take_ops();
    assert!(ops.contains(&Op::Clear), "the screen is cleared");
    assert!(
        !ops.iter().any(|op| matches!(op, Op::Attach { id, .. } if before.contains(id))),
        "no old tile is put back"
    );
    assert_eq!(held_of(&reader, 1), 0, "no entry of the old version is held");
    assert_eq!(text_pages(&reader), 0, "no text page is held");
    assert_eq!(reader.pointer.link_pages_held(), 0, "no link page is held");
    assert!(
        reader.work.take_renewals().contains(&(PathBuf::from("/d/a.pdf"), crate::tiles::Renew::Reopen)),
        "the worker that has the old file open goes"
    );
    let mut later = ops;
    later.extend(settle_recording(&mut reader));
    assert!(
        !later.iter().any(|op| matches!(op, Op::Attach { id, .. } if before.contains(id))),
        "after the redraw no tile that was on screen before is put back"
    );
    assert!(later.iter().any(|op| matches!(op, Op::Attach { .. })), "and the pages do redraw");
    assert!(held_of(&reader, 1) > 0);
}

/// Failure: a removal blanks the other document the person is reading, or leaves the target's warm view to be shown with its old pictures. Only the
/// view of the old version is dropped; the hot view of another file keeps its tiles and selection, and the host is told nothing. Seen failing with
/// every view matched, and with only the hot view matched.
#[test]
fn only_views_of_the_old_version_are_dropped() {
    let mut reader = shown_at(version(1), 10);
    let other = FileStamp { inode: 8, ..version(1) };
    reader.activate(2, 10, 0, own_at("/d/b.pdf", other), &[1], None, Spread::Single);
    reader.set_viewport(view(0.0));
    settle(&mut reader);
    reader.select_all();
    let (warm, hot, selected) = (held_of(&reader, 1), held_of(&reader, 2), reader.pointer.selection_range());
    assert!(warm > 0 && hot > 0 && selected.is_some());
    reader.host.take_ops();

    assert_eq!(super::super::removal::publish(&mut reader, Some(walk(1))), 1);
    assert_eq!(held_of(&reader, 1), 0, "the target's warm view is dropped");
    assert_eq!(held_of(&reader, 2), hot, "the other document keeps its tiles");
    assert!(reader.host.take_ops().is_empty(), "the host is told nothing");
    assert_eq!(reader.pointer.selection_range(), selected, "and its selection");
}

/// Failure: a tab that opened the target by another name, or has its pages added, keeps the removed content. The match is by stamp, not by path, and
/// ignores the device (the app zeroes it). Tab 4 is the same inode with another mtime (it opened the file after a write in place) and is dropped too: the inode alone marks the version. Seen failing with: matched by path; the device
/// compared; `expected` ignored; the whole stamp compared (tab 4).
#[test]
fn a_view_by_another_path_or_with_the_pages_added_is_dropped() {
    let mut reader = Reader::new();
    reader.set_viewport(view(0.0));
    let tabs = [
        (1u32, own_at("/d/a.pdf", version(1))),
        (2, own_at("/link/a.pdf", version(1))),
        (
            3,
            PageMap {
                files: vec![PathBuf::from("/d/c.pdf"), PathBuf::from("/d/a.pdf")],
                own: Some(FileStamp { inode: 9, ..version(5) }),
                expected: vec![None, Some(version(1))],
                ..map()
            },
        ),
        (4, own_at("/d/a.pdf", FileStamp { mtime_ns: 2, ..version(1) })),
    ];
    let mut warm = Vec::new();
    for (tab, map) in tabs {
        reader.activate(tab, 6, 0, map, &warm, None, Spread::Single);
        reader.set_viewport(view(0.0));
        settle(&mut reader);
        warm.push(tab);
    }
    for tab in 1..=4 {
        assert!(held_of(&reader, tab) > 0, "tab {tab} holds tiles");
    }
    assert_eq!(super::super::removal::publish(&mut reader, Some(walk(1))), 4);
    assert_eq!(
        [1, 2, 3, 4].map(|tab| held_of(&reader, tab)),
        [0, 0, 0, 0],
        "tab 4, with an old mtime, shows removed pages too"
    );
}

/// Failure: the page the person reads is drawn twice after a removal, because a view the session already moved to the new version is dropped again.
/// Seen failing with the match on the file path.
#[test]
fn a_view_already_at_the_new_version_is_left_alone() {
    // The install renamed a new file over the old: another inode.
    let mut reader = shown_at(FileStamp { inode: 8, ..version(2) }, 10);
    let held = held_of(&reader, 1);
    assert!(held > 0);
    reader.host.take_ops();
    assert_eq!(super::super::removal::publish(&mut reader, Some(walk(1))), 0);
    assert!(!reader.host.take_ops().contains(&Op::Clear), "nothing is cleared");
    assert_eq!(held_of(&reader, 1), held, "the tiles are kept");
}

/// Failure: a removal moves the reader, or leaves its pages blank longer than a save does. Two readers settled alike: one gets `publish`, the other the
/// save's `activate` (new version, `follows` the old). The publish costs no more jobs, keeps the place, zoom and document height, and a scroll step
/// during its redraw counts no blank page seen before. Seen failing with: `seen` not cleared.
#[test]
fn the_target_redraws_where_it_was_no_longer_than_after_a_save() {
    let at = |reader: &mut Reader| {
        reader.zoom(Zoom::To(1.5));
        reader.set_viewport(Viewport {
            magnification: 1.5,
            ..view(6000.0)
        });
        settle(reader);
    };
    let mut removed = shown_at(version(1), 20);
    at(&mut removed);
    let mut saved = shown_at(version(1), 20);
    at(&mut saved);
    let (places, height, zoom) = (
        removed.places(),
        removed.docs.shown().unwrap().layout.document_height(),
        removed.docs.shown().unwrap().place.magnification,
    );
    let blank = removed.counts().blank_seen_steps;

    super::super::removal::publish(&mut removed, Some(walk(1)));
    removed.set_viewport(Viewport {
        magnification: 1.5,
        ..view(6040.0)
    });
    assert_eq!(
        removed.counts().blank_seen_steps,
        blank,
        "a scroll step during the redraw shows nothing blank that was seen"
    );
    let publish_jobs = settle(&mut removed).len();

    let new = PageMap {
        follows: Some(version(1)),
        ..own_at("/d/a.pdf", version(2))
    };
    saved.activate(1, 20, 0, new, &[], None, Spread::Single);
    saved.set_viewport(Viewport {
        magnification: 1.5,
        ..view(6040.0)
    });
    let save_jobs = settle(&mut saved).len();

    assert!(publish_jobs <= save_jobs, "{publish_jobs} jobs against a save's {save_jobs}");
    assert_eq!(removed.docs.shown().unwrap().layout.document_height(), height);
    assert_eq!(removed.docs.shown().unwrap().place.magnification, zoom);
    assert_eq!(removed.places()[0].1.page, places[0].1.page, "still on the same page");
}

/// Failure: a Save As to a new file blanks the source kept on purpose, or the second bump is skipped. With no old version only the floors rise: no op,
/// every tile kept, and a job planned before it is refused. Seen failing with `None` matching every view, and with `raise_floors` skipped for `None`.
#[test]
fn publish_with_no_old_version_only_raises_the_floors() {
    let mut reader = shown_at(version(1), 20);
    let held = held_of(&reader, 1);
    reader.set_viewport(view(6000.0));
    let job = a_draw_job(&mut reader, DrawKind::Tile);
    reader.host.take_ops();
    assert_eq!(super::super::removal::publish(&mut reader, None), 0);
    assert!(reader.host.take_ops().is_empty());
    assert!(held_of(&reader, 1) >= held, "every tile is kept");
    let cancelled = reader.counts().cancelled;
    reader.finish(job, drawn());
    assert_eq!(reader.counts().cancelled, cancelled + 1, "the job planned before is refused");
}

/// Failure: old text is handed to the clipboard after the removal, or a copy is dropped without a word. A copy waiting on a page's text stops with a
/// notice; a finished copy the host hasn't taken is not handed over. Seen failing with `selecting.reset()` for `file_changed` (no notice) and with no
/// selection drop at all (the finished copy is still there).
#[test]
fn a_copy_under_way_stops_and_hands_over_none_of_the_old_text() {
    // Waiting on a page's text.
    let mut reader = shown_at(version(1), 3);
    reader.select_all();
    reader.start_copy(false);
    assert!(reader.pointer.selecting.is_copying(), "it waits for text");
    super::super::removal::publish(&mut reader, Some(walk(1)));
    assert!(!reader.pointer.selecting.is_copying());
    assert_eq!(reader.pointer.take_copied().map(|copied| copied.text), None);
    assert!(reader.pointer.selection_notice().is_some(), "and it says so");

    // Finished, and the host hasn't asked.
    let mut reader = shown_at(version(1), 3);
    reader.select_all();
    for _ in 0..20 {
        let Some(read) = settle_to_text(&mut reader) else { break };
        reader.finish(
            read,
            Outcome::Text {
                text: page_with_line_at(700.0),
                checked: true,
            },
        );
    }
    reader.start_copy(false);
    assert!(
        reader.pointer.selecting.report()["copy_waiting_for_host"].as_bool().unwrap(),
        "a finished copy waits"
    );
    super::super::removal::publish(&mut reader, Some(walk(1)));
    assert_eq!(
        reader.pointer.take_copied().map(|copied| copied.text),
        None,
        "none of the old text is handed over"
    );
}
