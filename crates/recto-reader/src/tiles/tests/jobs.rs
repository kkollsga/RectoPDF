use super::*;

/// Failure: a job for a place the reader has left runs to the end, so a fast scroll on a heavy page queues seconds of work. It's told to stop, once, and not while it's still in view.
#[test]
fn a_job_nobody_wants_any_more_is_cancelled() {
    let mut reader = reader_on(100);
    let job = a_draw_job(&mut reader, DrawKind::Tile);
    reader.work.note_started(&job, None);
    reader.set_viewport(view(0.0));
    assert_eq!(reader.counts().cancels_asked, 0, "still in view");
    reader.set_viewport(view(40_000.0));
    assert_eq!(reader.counts().cancels_asked, 1, "the reader left");
    reader.set_viewport(view(41_000.0));
    assert_eq!(reader.counts().cancels_asked, 1, "told once");
    reader.finish(job, Outcome::Cancelled);
}

/// Failure: a tile being drawn for the zoom before this one runs to the end, on a heavy page for seconds, since its scale not being the view's used to count as wanted, to spare previews. It stops, and a preview, whose scale never is the view's, doesn't.
#[test]
fn a_job_for_an_old_zoom_is_cancelled_and_a_preview_is_not() {
    let mut reader = reader_on(100);
    let job = a_draw_job(&mut reader, DrawKind::Tile);
    reader.work.note_started(&job, None);
    reader.set_viewport(Viewport {
        magnification: 1.5,
        ..view(0.0)
    });
    assert_eq!(reader.counts().cancels_asked, 1, "the zoom moved on");
    reader.finish(job, Outcome::Cancelled);

    let mut reader = reader_on(100);
    let job = a_draw_job(&mut reader, DrawKind::Preview);
    reader.work.note_started(&job, None);
    reader.set_viewport(Viewport {
        magnification: 1.5,
        ..view(0.0)
    });
    assert_eq!(reader.counts().cancels_asked, 0, "its page is still in view");
    reader.finish(job, Outcome::Cancelled);
}

/// Failure: a pinch draws at every scale it passes through, so it stutters and throws work away.
#[test]
fn nothing_is_redrawn_during_a_pinch() {
    let mut reader = reader_on(10);
    settle(&mut reader);
    let scale = reader.report().0["tile_scale"].clone();
    reader.set_viewport(Viewport {
        magnification: 1.7,
        live: true,
        ..view(0.0)
    });
    assert_eq!(reader.report().0["tile_scale"], scale);
    assert!(reader.next_job().is_none());
}

/// Failure: a heavy page is drawn a tile at a time, each pass costing it half a second, as the first version did on the USGS map.
#[test]
fn a_heavy_page_is_drawn_in_regions_with_no_preview() {
    let mut reader = reader_on(1);
    let mut kinds = Vec::new();
    for _ in 0..64 {
        let Some(job) = reader.next_job() else { break };
        let outcome = match &job.kind {
            JobKind::Size => Outcome::Size(PageBox { width: 1224.0, height: 1584.0 }),
            JobKind::Text { .. } => panic!("no text was asked for"),
            JobKind::Links => Outcome::Links(None),
            JobKind::ImageBoxes { .. } => Outcome::ImageUnder(crate::image_pick::Under::No),
            JobKind::Traits => Outcome::Heavy(true),
            JobKind::Draw { what, .. } => {
                kinds.push(*what);
                Outcome::Drawn {
                    kind: TileKind::Colour,
                    low_res: None,
                }
            }
        };
        reader.finish(job, outcome);
        reader.drain(64);
        reader.applied();
    }
    assert!(kinds.contains(&DrawKind::Region), "{kinds:?}");
    assert!(!kinds.contains(&DrawKind::Preview), "{kinds:?}");
    assert!(reader.is_settled(), "{}", reader.report().0);
}

/// Failure: a page whose size can't be read is asked about again at once, for ever: 100% of a core on a hostile page, nothing else is drawn, and everything waiting for it to settle times out.
#[test]
fn a_page_whose_size_cant_be_read_is_asked_once() {
    let mut reader = reader_on(3);
    let mut asked = 0;
    for _ in 0..200 {
        reader.host.take_ops();
        reader.applied();
        let Some(job) = reader.next_job() else { break };
        let outcome = match &job.kind {
            JobKind::Size if job.position == 0 => {
                asked += 1;
                Outcome::PageFailed {
                    message: "This page couldn't be read.".into(),
                    may_pass: false,
                }
            }
            JobKind::Size => Outcome::Size(letter()),
            JobKind::Text { .. } => panic!("no text was asked for"),
            JobKind::Links => Outcome::Links(None),
            JobKind::ImageBoxes { .. } => Outcome::ImageUnder(crate::image_pick::Under::No),
            JobKind::Traits => Outcome::Heavy(false),
            JobKind::Draw { .. } => Outcome::Drawn {
                kind: TileKind::Colour,
                low_res: None,
            },
        };
        reader.finish(job, outcome);
        reader.drain(64);
        reader.applied();
    }
    assert_eq!(asked, 1);
    assert!(reader.is_settled(), "{}", reader.report().0);
    assert_eq!(reader.note(), Some("This page couldn't be read."));
}

/// Failure: a page is deleted while a job on it is running, and when the job ends its old picture goes in the place of the page now there, reading as settled. The same for a size or a heavy answer about what used to be there.
#[test]
fn what_a_job_found_before_an_edit_is_thrown_away() {
    let edited = PageMap {
        files: vec![PathBuf::from("/d/a.pdf")],
        slots: Some(vec![(0, 1), (0, 2)]),
        own: None,
        turns: None,
        expected: Vec::new(),
        follows: None,
    };
    // A job of each kind, caught running.
    let mut reader = reader_on(3);
    let size = reader.next_job().expect("a size");
    assert!(matches!(size.kind, JobKind::Size));
    reader.activate(1, 2, 0, edited.clone(), &[], None, Spread::Single);
    reader.finish(size, Outcome::Size(PageBox { width: 100.0, height: 100.0 }));
    assert!(!reader.docs.shown().unwrap().layout.is_known(0), "that size was the old page's");

    let mut reader = reader_on(3);
    let traits = loop {
        let job = reader.next_job().expect("a job");
        match job.kind {
            JobKind::Size => reader.finish(job, Outcome::Size(letter())),
            JobKind::Text { .. } => panic!("no text was asked for"),
            JobKind::Links => reader.finish(job, Outcome::Links(None)),
            JobKind::ImageBoxes { .. } => reader.finish(job, Outcome::ImageUnder(crate::image_pick::Under::No)),
            JobKind::Traits => break job,
            JobKind::Draw { .. } => panic!("traits come before drawing"),
        }
    };
    let position = traits.position;
    reader.activate(1, 2, 0, edited.clone(), &[], None, Spread::Single);
    reader.finish(traits, Outcome::Heavy(true));
    assert!(!reader.docs.shown().unwrap().drawing.heavy.contains_key(&position), "that was the old page's");

    let mut reader = reader_on(3);
    let draw = loop {
        let job = reader.next_job().expect("a job");
        match job.kind {
            JobKind::Size => reader.finish(job, Outcome::Size(letter())),
            JobKind::Text { .. } => panic!("no text was asked for"),
            JobKind::Links => reader.finish(job, Outcome::Links(None)),
            JobKind::ImageBoxes { .. } => reader.finish(job, Outcome::ImageUnder(crate::image_pick::Under::No)),
            JobKind::Traits => reader.finish(job, Outcome::Heavy(false)),
            JobKind::Draw { .. } => break job,
        }
    };
    reader.work.note_started(&draw, None);
    reader.activate(1, 2, 0, edited, &[], None, Spread::Single);
    reader.finish(
        draw,
        Outcome::Drawn {
            kind: TileKind::Colour,
            low_res: None,
        },
    );
    assert!(reader.cache.entries.is_empty(), "the old page's picture stays out");
    assert!(reader.cache.cover.is_empty());
}

/// Failure: a surface that held one file's page is handed to another file's worker, so a hostile file reads a page of the one before it. Both ways round: the next file's worker gets surfaces a cold tab's tiles had, and a hostile file that kept a reference, answered "blank" and got its surface taken back then sees the next file's pixels and can repaint them. No surface may ever serve two files. Each is held here, as a hostile worker holds it, so its name can't be given to a new one by chance.
#[test]
fn no_surface_serves_two_files() {
    fn run(reader: &mut Reader, answer: TileKind, held: &mut Vec<PixelSurface>) -> HashSet<u32> {
        let mut seen = HashSet::new();
        for _ in 0..1000 {
            reader.host.take_ops();
            reader.applied();
            let Some(job) = reader.next_job() else { break };
            let outcome = match &job.kind {
                JobKind::Size => Outcome::Size(letter()),
                JobKind::Text { .. } => panic!("no text was asked for"),
                JobKind::Links => Outcome::Links(None),
                JobKind::ImageBoxes { .. } => Outcome::ImageUnder(crate::image_pick::Under::No),
                JobKind::Traits => Outcome::Heavy(false),
                JobKind::Draw { surface, .. } => {
                    seen.insert(surface.id());
                    held.push(surface.clone());
                    Outcome::Drawn { kind: answer, low_res: None }
                }
            };
            reader.finish(job, outcome);
        }
        seen
    }
    let other = |name: &str| PageMap {
        files: vec![PathBuf::from(name)],
        slots: None,
        own: None,
        turns: None,
        expected: Vec::new(),
        follows: None,
    };
    for answer in [TileKind::Colour, TileKind::Blank { rgb: 0xFF_FF_FF }] {
        let mut held = Vec::new();
        let mut reader = reader_on(3);
        let first = run(&mut reader, answer, &mut held);
        reader.activate(2, 3, 0, other("/d/b.pdf"), &[], None, Spread::Single);
        reader.set_viewport(view(0.0));
        let second = run(&mut reader, TileKind::Colour, &mut held);
        assert!(!first.is_empty() && !second.is_empty());
        assert!(first.is_disjoint(&second), "served both: {:?}", first.intersection(&second).collect::<Vec<_>>());
    }
}

/// Failure (review O5): a protected file's renderer finds it needs a password the keyring has none for, as when the file was moved to another volume or replaced while it was open, and the tab only says "needs a password", with no way to type one: the app has to hear of the file, once, to ask with the sheet. Another failure isn't that, and a password given clears it.
#[test]
fn a_file_the_renderer_has_no_password_for_is_told_to_the_app() {
    let mut reader = reader_on(3);
    let job = reader.next_job().expect("a job");
    reader.finish(
        job,
        Outcome::DocumentFailed {
            message: "This PDF needs a password.".into(),
            needs_key: true,
        },
    );
    assert_eq!(reader.work.take_keyless(), [PathBuf::from("/d/a.pdf")]);
    assert!(reader.work.take_keyless().is_empty(), "told once");
    let mut other = reader_on(3);
    let job = other.next_job().expect("a job");
    other.finish(
        job,
        Outcome::DocumentFailed {
            message: "Not a PDF.".into(),
            needs_key: false,
        },
    );
    assert!(other.work.take_keyless().is_empty(), "only for want of a password");
    let job = reader.next_job();
    if let Some(job) = job {
        reader.finish(
            job,
            Outcome::DocumentFailed {
                message: "This PDF needs a password.".into(),
                needs_key: true,
            },
        );
    }
    reader.key_given(Path::new("/d/a.pdf"));
    assert!(reader.work.take_keyless().is_empty(), "a password given takes it off the list");
}

/// Failure: a page that couldn't be drawn is asked for on every scroll, or holds up the rest, or shows no reason.
#[test]
fn a_failed_page_says_why_and_isnt_asked_for_again() {
    let mut reader = reader_on(3);
    for _ in 0..16 {
        let Some(job) = reader.next_job() else { break };
        let outcome = match &job.kind {
            JobKind::Size => Outcome::Size(letter()),
            JobKind::Text { .. } => panic!("no text was asked for"),
            JobKind::Links => Outcome::Links(None),
            JobKind::ImageBoxes { .. } => Outcome::ImageUnder(crate::image_pick::Under::No),
            JobKind::Traits => Outcome::Heavy(false),
            JobKind::Draw { .. } if job.position == 0 => Outcome::PageFailed {
                message: "This page couldn't be drawn.".into(),
                may_pass: false,
            },
            JobKind::Draw { .. } => Outcome::Drawn {
                kind: TileKind::Colour,
                low_res: None,
            },
        };
        reader.finish(job, outcome);
    }
    reader.set_viewport(view(0.0));
    assert_eq!(reader.note(), Some("This page couldn't be drawn."));
    assert!(reader.next_job().is_none_or(|job| job.position != 0));
}

/// Failure: a tile or a region still being drawn for the tab just left (a heavy page's region can run seconds, in a worker of up to a gigabyte) goes on to its
/// deadline for nobody, as if it were the tab showing's. Once another tab is shown, what's running for the one left is wanted no longer, so it's cancelled.
#[test]
fn a_tile_still_drawing_for_the_tab_just_left_is_wanted_no_longer() {
    let other = PageMap {
        files: vec![PathBuf::from("/d/2.pdf")],
        ..map()
    };
    let mut reader = Reader::new();
    reader.set_viewport(view(0.0));
    reader.activate(2, 10, 0, other.clone(), &[], None, Spread::Single);
    reader.set_viewport(view(0.0));
    settle(&mut reader);
    reader.activate(1, 40, 0, map(), &[2], None, Spread::Single);
    reader.set_viewport(view(0.0));
    let job = a_draw_job(&mut reader, DrawKind::Tile);
    reader.work.note_started(&job, None);
    assert!(reader.running_is_wanted(), "drawing for the tab showing");
    reader.activate(2, 10, 0, other, &[1], None, Spread::Single);
    reader.set_viewport(view(0.0));
    assert!(!reader.running_is_wanted(), "a tile for a tab off screen is wanted by nobody");
}

/// Failure (Astra M2 Round 4 #5 & Round 5 #2): closing the window or deactivating a reader while a thumbnail
/// job is in flight (either with its `CancelHandle` attached or during the `cancel: None` registration window)
/// fails to mark the thumbnail generation stale or fails to flip `running_is_wanted()` to `false`.
#[test]
fn thumbnail_cancellation_marks_live_generation_stale_on_window_close_and_deactivate() {
    let dir = std::env::temp_dir().join(format!("recto-thumb-cancel-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let pdf = dir.join("sample.pdf");
    let bytes = recto_core::blank::create_blank_pdf(612.0, 792.0).expect("blank pdf");
    std::fs::write(&pdf, &bytes).expect("write pdf");
    for deactivate in [false, true] {
        let fresh_file = recto_render_service::DocRenderer::open_file(&pdf).expect("open pdf");
        let fresh_doc = recto_render_service::DocRenderer::with_file(
            fresh_file,
            &pdf,
            None,
            recto_render_service::ServiceConfig::discover().expect("worker"),
            recto_render_service::Policy::default(),
        )
        .expect("fresh renderer");
        let mut reader = Reader::new();
        reader.activate(1, 1, 0, PageMap::default(), &[], None, Spread::Single);
        let thumb_gen = reader.work.begin_thumbnail(1, Some(fresh_doc.cancel_handle()));
        // Regression: `report()` must never panic (e.g. `position + 1` overflow) while a thumbnail is running.
        assert!(reader.report().0["running"].is_object());
        assert!(reader.running_is_wanted(), "thumbnail must be wanted while canvas is at rest");
        assert!(!fresh_doc.is_stale(thumb_gen), "thumb_gen must be strictly LIVE before cancellation");
        if deactivate {
            reader.deactivate();
        } else {
            reader.window_closed();
        }
        assert!(
            fresh_doc.is_stale(thumb_gen),
            "deactivate={deactivate}: cancelling thumbnail must transition thumb_gen from live to stale"
        );
        assert!(
            !reader.running_is_wanted(),
            "deactivate={deactivate}: running_is_wanted must flip false immediately"
        );
    }
    // Registration race: when `cancel` is still `None` (during file open) and the window closes before `set_cancel`.
    let mut race_reader = Reader::new();
    race_reader.activate(1, 1, 0, PageMap::default(), &[], None, Spread::Single);
    let _gen = race_reader.work.begin_thumbnail(1, None);
    assert!(race_reader.running_is_wanted());
    race_reader.window_closed();
    assert!(
        !race_reader.running_is_wanted(),
        "closing the window before set_cancel must make running_is_wanted() return false"
    );
    // Regression (CI run 52251488178 `everything_comes_back_after_a_quit`: `panes.panes[1].settled: false then true`):
    // low-priority at-rest sidebar thumbnail rendering must not flip an open, settled canvas back to `settled == false`,
    // and competing urgent work (scrolling to an undrawn page) must still cancel the thumbnail immediately.
    let mut open_settled = reader_on(20);
    settle(&mut open_settled);
    assert!(open_settled.is_settled(), "open canvas must be settled before thumbnail starts");
    let g = open_settled.work.begin_thumbnail(1, None);
    assert!(
        open_settled.is_settled(),
        "at-rest thumbnail render must not mark an open settled reader unsettled"
    );
    assert!(open_settled.running_is_wanted(), "thumbnail stays wanted while canvas is idle");
    open_settled.set_viewport(view(10_000.0));
    assert!(!open_settled.is_settled(), "scrolling to undrawn pages makes canvas unsettled");
    assert!(
        !open_settled.running_is_wanted(),
        "competing urgent canvas work must cancel the running thumbnail"
    );
    open_settled.work.end_thumbnail(g);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Failure (Astra M4 Round 1 Significant #3): substituting a staged text preview via `PageMap.slots`/`files`
/// changed `same_pages`, resetting layout, scroll anchor, and internal links (`position_in_same_file`).
/// Keeping rendering overrides in `PageMap.overrides` preserves identity, scroll, and links while invalidating
/// only the overridden page's tiles.
#[test]
fn page_override_preserves_identity_scroll_and_links_while_invalidating_only_affected_page() {
    let mut reader = reader_on(5);
    settle(&mut reader);
    reader.set_viewport(view(1200.0));
    settle(&mut reader);
    let before_anchor = reader.docs.shown().unwrap().place.anchor;
    let before_link = reader.docs.shown().unwrap().position_in_same_file(1, 3);
    assert_eq!(before_link, Some(3));

    let preview_path = PathBuf::from("/tmp/recto-override-page1.pdf");
    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert(
        1,
        PageOverride {
            path: preview_path.clone(),
            source_page: 0,
            expected: None,
            size_changed: false,
        },
    );
    crate::tiles::set_page_overrides(&mut reader, 1, overrides);
    let doc = reader.docs.shown().unwrap();
    assert_eq!(doc.place.anchor, before_anchor, "scroll anchor must not reset on page override");
    assert_eq!(doc.position_in_same_file(1, 3), Some(3), "internal links must stay intact");
    assert_eq!(doc.source(1), Some((preview_path.clone(), 0)), "overridden page resolves to preview PDF");
    assert_eq!(doc.source(2), Some((PathBuf::from("/d/a.pdf"), 2)), "untouched page keeps original source");
    assert!(!reader.is_settled(), "overridden visible page must drop its stale tiles and redraw");
    // B4: an in-flight job started BEFORE `set_page_overrides` must be rejected by the bumped generation floor.
    let stale_job = JobPlan {
        tab: 1,
        position: 1,
        file: PathBuf::from("/d/a.pdf"),
        source_page: 1,
        generation: 1,
        asked: 0,
        kind: crate::tiles::PlanKind::Size,
    }
    .ready()
    .unwrap();
    let before_cancelled = reader.counts.cancelled;
    reader.finish(stale_job, Outcome::Size(letter()));
    assert_eq!(reader.counts.cancelled, before_cancelled + 1, "stale pre-override job must be rejected");
    // S5: internal links must read from the original multi-page PDF, NOT the single-page preview override.
    let _ = reader.pointer.linking.at(recto_index::select::PagePoint { page: 1, x: 10.0, y: 10.0 });
    let link_plan = reader.next_plan().expect("link plan");
    assert!(matches!(link_plan.kind, crate::tiles::PlanKind::Links));
    assert_eq!(link_plan.file, PathBuf::from("/d/a.pdf"), "links_plan must keep original source PDF");
    assert_eq!(link_plan.source_page, 1);
    let plan = reader.next_plan().expect("overridden visible page must schedule a draw plan");
    assert_eq!(plan.position, 1);
    assert_eq!(
        plan.file, preview_path,
        "page_plan must render from the override preview PDF, not the original file"
    );
    assert_eq!(plan.source_page, 0);
}

/// Failure (Astra Round 4 S1): installing a `size_changed` crop override calls `layout::forget_page` and emits
/// `Op::HidePage` for the already-shown visible page, tearing down its `pageLayer` and held stale pixels.
#[test]
fn size_changed_override_keeps_visible_page_on_paper_without_hide_page() {
    let mut reader = reader_on(3);
    settle(&mut reader);
    reader.set_viewport(view(0.0));
    settle(&mut reader);
    let _ = reader.host.take_ops();
    assert!(reader.host.shown.contains_key(&0), "page 0 must be shown before crop override");

    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert(
        0,
        PageOverride {
            path: PathBuf::from("/tmp/recto-crop-page0.pdf"),
            source_page: 0,
            expected: None,
            size_changed: true,
        },
    );
    crate::tiles::set_page_overrides(&mut reader, 1, overrides);
    let ops = reader.host.take_ops();
    assert!(
        !ops.iter().any(|op| matches!(op, Op::HidePage { page: 0 })),
        "size_changed override on already-shown page 0 must NOT emit HidePage: {ops:?}"
    );
    assert!(reader.host.shown.contains_key(&0), "page 0 must stay on paper while its new size is measured");
    let plan = reader.next_plan().expect("must still schedule Size measurement for page 0");
    assert_eq!(plan.position, 0);
    assert!(matches!(plan.kind, crate::tiles::PlanKind::Size));
    assert!(
        !crate::tiles::refresh::is_page_covered(&reader, 1, 0),
        "overridden page must report uncovered until replacement tiles attach"
    );
}

/// Failure (Astra Round 5 S1): partial visible-cell coverage falsely reports a page covered:
/// (1) at scale 16 (512 px tile = 32 pt), three adjacent tiles covering 96 pt leave 0.5 pt (8 device px)
///     of a 96.5 pt viewport unrendered;
/// (2) a 3×3 visible grid with an unrendered interior center cell `(1, 1)` leaves a blank hole.
#[test]
fn is_page_covered_requires_exact_visible_cell_completeness_at_high_zoom_and_no_interior_gaps() {
    let settle_all_tiles = |reader: &mut Reader, size: PageBox| {
        for _ in 0..64 {
            let Some(job) = reader.next_job() else { break };
            let outcome = match &job.kind {
                JobKind::Size => Outcome::Size(size),
                JobKind::Traits => Outcome::Heavy(false),
                JobKind::Draw { .. } => Outcome::Drawn {
                    kind: TileKind::Colour,
                    low_res: None,
                },
                JobKind::Links => Outcome::Links(None),
                JobKind::ImageBoxes { .. } => Outcome::ImageUnder(crate::image_pick::Under::No),
                JobKind::Text { .. } => Outcome::Cancelled,
            };
            reader.finish(job, outcome);
            reader.drain(64);
            reader.applied();
        }
    };

    // Case 1: high zoom (scale 16: 512 px tile = 32 pt), viewport spanning EXACTLY 3 tiles + 8 device pixels (96.5 pt).
    let mut reader = reader_on(1);
    let page_size = PageBox { width: 612.0, height: 792.0 };
    reader.set_viewport(Viewport {
        x: 0.0,
        y: 0.0,
        width: 96.5,
        height: 30.0,
        frame_width: 652.0,
        magnification: 8.0,
        backing: 2.0,
        live: false,
        scrolled_to: 0,
    });
    settle_all_tiles(&mut reader, page_size);
    let (page_rect, scale, fit) = {
        let doc = reader.docs.shown().unwrap();
        (doc.layout.rect(0), doc.drawing.tile_scale, doc.layout.fit())
    };
    let three_tiles_plus_8px_doc = ((3.0 * f64::from(recto_proto::TILE_EDGE) + 8.0) / f64::from(scale)) * fit;
    let one_row_doc = ((f64::from(recto_proto::TILE_EDGE) - 16.0) / f64::from(scale)) * fit;
    reader.set_viewport(Viewport {
        x: page_rect.x,
        y: page_rect.y,
        width: three_tiles_plus_8px_doc,
        height: one_row_doc,
        frame_width: 652.0,
        magnification: 8.0,
        backing: 2.0,
        live: false,
        scrolled_to: 0,
    });
    settle_all_tiles(&mut reader, page_size);

    // Once all 4 individual tiles attach, `refresh` detaches the full-page preview, leaving ONLY the 4 cells attached.
    let vis_cells = reader.visible_cells(reader.docs.shown().unwrap(), 0, scale).expect("visible cells");
    assert_eq!(vis_cells.len(), 4, "3 tiles + 8 device px must require exactly 4 visible cells: {vis_cells:?}");
    assert!(crate::tiles::refresh::is_page_covered(&reader, 1, 0), "all 4 cells delivered -> covered");

    // Mark ONLY the 4th tile `(3, 0)` (which covers the final 8 device px / 0.5 pt) as unattached:
    // the 3 adjacent tiles `[0..96]` must NOT satisfy coverage for the `96.5`-pt viewport!
    let fourth_key = super::super::cache::TileKey::tile(1, 0, scale, (3, 0), reader.paper);
    let fourth_id = *reader.cache.cover.get(&fourth_key).expect("4th cell (3,0) must be cached");
    reader.cache.entries.get_mut(&fourth_id).unwrap().attached = false;
    assert!(
        !crate::tiles::refresh::is_page_covered(&reader, 1, 0),
        "3 of 4 tiles leaving 8 device px unrendered must NOT report covered"
    );

    // Re-attaching the 4th tile queues an `Op::Attach`; before `drain()` delivers it to the host, still false!
    reader.refresh(64);
    assert!(
        !crate::tiles::refresh::is_page_covered(&reader, 1, 0),
        "queued Attach op not yet drained by host must NOT report covered"
    );
    reader.drain(64);
    reader.applied();
    assert!(crate::tiles::refresh::is_page_covered(&reader, 1, 0), "4th tile drained -> exact coverage true");

    // Case 2: 3×3 visible grid missing ONLY the interior center cell `(1, 1)` (with no preview attached).
    let mut r2 = reader_on(1);
    r2.set_viewport(Viewport {
        x: 0.0,
        y: 0.0,
        width: 360.0,
        height: 360.0,
        frame_width: 652.0,
        magnification: 2.0,
        backing: 2.0,
        live: false,
        scrolled_to: 0,
    });
    settle_all_tiles(&mut r2, page_size);
    let (r2_rect, r2_scale, r2_fit) = {
        let doc = r2.docs.shown().unwrap();
        (doc.layout.rect(0), doc.drawing.tile_scale, doc.layout.fit())
    };
    let three_cells_doc = ((2.5 * f64::from(recto_proto::TILE_EDGE)) / f64::from(r2_scale)) * r2_fit;
    r2.set_viewport(Viewport {
        x: r2_rect.x,
        y: r2_rect.y,
        width: three_cells_doc,
        height: three_cells_doc,
        frame_width: 652.0,
        magnification: 2.0,
        backing: 2.0,
        live: false,
        scrolled_to: 0,
    });
    settle_all_tiles(&mut r2, page_size);
    let r2_cells = r2.visible_cells(r2.docs.shown().unwrap(), 0, r2_scale).expect("3x3 visible cells");
    assert_eq!(r2_cells.len(), 9, "3×3 grid must require all 9 cells: {r2_cells:?}");
    assert!(crate::tiles::refresh::is_page_covered(&r2, 1, 0), "all 9/9 cells delivered -> covered");

    // Mark ONLY the interior center tile `(1, 1)` as unattached (8 outer tiles still attached, no preview).
    let center_key = super::super::cache::TileKey::tile(1, 0, r2_scale, (1, 1), r2.paper);
    let center_id = *r2.cache.cover.get(&center_key).expect("center cell (1,1) must be cached");
    r2.cache.entries.get_mut(&center_id).unwrap().attached = false;
    assert!(
        !crate::tiles::refresh::is_page_covered(&r2, 1, 0),
        "missing interior center cell (1,1) surrounded by 8 outer tiles must NOT report covered"
    );
    r2.refresh(64);
    r2.drain(64);
    r2.applied();
    assert!(
        crate::tiles::refresh::is_page_covered(&r2, 1, 0),
        "restoring center cell (1,1) restores coverage"
    );
}
