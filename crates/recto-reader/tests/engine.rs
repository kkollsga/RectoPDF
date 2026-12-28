//! The engine on the real worker: what the app does, with no window. A pretend host applies what it's told and looks at the surfaces. Each engine is told
//! the system takes back what's discardable only when a test says (`Engine::qa().system_takes_only_when_told`): the host here reads surfaces after they've
//! left their layers, which the kernel may empty under memory pressure.

use recto_platform::local::process_counters;
use recto_reader::engine::EngineEvents;
use recto_reader::paper::dim_rgb;
use recto_reader::tiles::{Op, PageMap, Viewport};
use recto_reader::{Engine, EngineConfig, PaperKind};
use recto_testpdf::{Object, Page, TempPdf, first_extra_object, pages, pages_with, slow_page, text_lines};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Events {
    ops: AtomicU32,
    drawn: AtomicU32,
    copies: AtomicU32,
    panics: AtomicU32,
}

impl EngineEvents for Events {
    fn ops_ready(&self) {
        self.ops.fetch_add(1, Ordering::SeqCst);
    }
    fn note_changed(&self) {}
    fn page_moved(&self) {}
    fn page_drawn(&self, _tab: u32, _page: u32, _failure: Option<&'static str>, _asked: u64) {
        self.drawn.fetch_add(1, Ordering::SeqCst);
        // On the thread that draws: stands in for anything going wrong on it.
        let left = self.panics.load(Ordering::SeqCst);
        if left > 0 {
            self.panics.store(left - 1, Ordering::SeqCst);
            panic!("a test's panic on the thread that draws");
        }
    }
    fn copy_ready(&self) {
        self.copies.fetch_add(1, Ordering::SeqCst);
    }
}

/// How long a test waits for something that must happen: only a hang reaches it. On 2026-11-12 a stall of about 10 s hit unrelated tests at once in the main checkout while other checks ran, and bounds of 5 to 25 s that measured the machine failed. A test that waits longer than this has found a bug, and says what it saw.
const HANG: Duration = Duration::from_secs(60);

/// Waits for the engine to settle, for as long as [`HANG`].
fn settles(engine: &Engine) -> bool {
    engine.wait_settled(HANG)
}

fn view(y: f64) -> Viewport {
    Viewport {
        x: 0.0,
        y,
        width: 1168.0,
        height: 900.0,
        frame_width: 1168.0,
        magnification: 1.0,
        backing: 2.0,
        live: false,
        scrolled_to: u64::MAX,
    }
}

/// Stands in for the host: drains what's there, applies it to nothing, and says so.
fn pump(engine: &Engine, limit: Duration) -> Vec<Op> {
    let started = Instant::now();
    let mut all = Vec::new();
    while started.elapsed() < limit {
        let ops = engine.drain();
        if !ops.is_empty() {
            engine.applied();
            all.extend(ops);
        }
        if engine.wait_settled(Duration::from_millis(5)) {
            break;
        }
    }
    all
}

fn document(pages_of_text: usize) -> TempPdf {
    let list: Vec<Page> = (0..pages_of_text)
        .map(|index| Page::new(text_lines(&[&format!("Page number {index}"), "Some words on it, so it isn't blank"])))
        .collect();
    TempPdf::new("engine.pdf", &pages(&list))
}

fn started(file: &TempPdf, count: u32) -> (Engine, Arc<Events>) {
    let events = Arc::new(Events::default());
    let engine = Engine::new(EngineConfig::default(), events.clone());
    engine.qa().system_takes_only_when_told();
    engine.set_viewport(view(0.0));
    engine.activate(
        1,
        count,
        0,
        PageMap {
            files: vec![file.0.clone()],
            slots: None,
            own: None,
            turns: None,
            expected: Vec::new(),
            follows: None,
        },
        &[],
        None,
        recto_reader::layout::Spread::Single,
    );
    engine.set_viewport(view(0.0));
    (engine, events)
}

/// Failure: the page view never gets tiles from a real worker onto layers: the whole path, from a viewport to a surface a layer can show. Each surface must be a real one, at the size it says, with ink in it somewhere.
#[test]
fn a_real_page_reaches_the_host_as_surfaces() {
    let file = document(3);
    let (engine, events) = started(&file, 3);
    let ops = pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    assert!(ops.iter().any(|op| matches!(op, Op::ShowPage { page: 0, .. })), "{ops:?}");
    let surfaces = ops.iter().filter(|op| matches!(op, Op::Attach { surface, .. } if *surface != 0)).count();
    assert!(surfaces >= 1, "{ops:?}");
    assert!(events.drawn.load(Ordering::SeqCst) >= 1);
    let report = engine.report().0;
    assert_eq!(report["settled"], true);
    assert_eq!(report["low_res_pages"].as_array().unwrap().len(), 0);
    assert!(engine.workers().footprint().0 > 0, "a worker is running, and can be measured");
}

/// The process's context switches over one 2 s look with nothing asked of the engine.
fn switches_in_a_look(pid: u32) -> u64 {
    let before = process_counters(pid).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    process_counters(pid).unwrap().context_switches.saturating_sub(before.context_switches)
}

/// Context switches in a 2 s look at or under this are rest: a poller or a spinning thread is far over it in every look.
const REST: u64 = 40;
/// No look after the first quiet one may pass this: a burst or something that wakes now and then isn't rest.
const BURST: u64 = 400;
/// The most processor time the process may use from "settled" to the end of its first quiet look. Unlike a look's context switches, processor time doesn't grow with load: a busy tail of work that is slow on a loaded Mac still costs what it costs. Measured 2026-11-27, 6 runs at load 9-15: 46-107 microseconds; this is 50 ms, so a thread that works for even a moment after settling fails, and a poller or a spin fails by seconds.
const CPU_TO_REST_NS: u64 = 50_000_000;
/// The most looks to wait for the first quiet one, a hang guard (60 s of looks), not a speed bound: on a loaded Mac the work that follows "settled" (the draw's last replies, the worker's own wind-down) is slowed, and one run's looks were [5442, 745, 23, 2] (2026-11-27, load 20-28), the first two the tail of work and the last two rest.
const MOST_LOOKS: usize = 30;

/// Failure: a document held in the page view spins or polls with nothing to do. Budget: idle CPU about 0%, and no more than 1 wake-up a second. Runs in its own process via nextest, and uses this process's own counters. The property is that the engine comes to rest and stays there: a first quiet look is waited for (a thread that polls never has one, whatever the machine is doing), then each of three more is under [`BURST`] and at least one is [`REST`] or less.
#[test]
fn the_engine_is_silent_at_rest() {
    let file = document(2);
    let (engine, _events) = started(&file, 2);
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    let pid = std::process::id();
    let cpu_at_settle = process_counters(pid).unwrap().cpu_ns;
    let mut looks = Vec::new();
    while looks.last().is_none_or(|last| *last > REST) {
        assert!(
            looks.len() < MOST_LOOKS,
            "never at rest: context switches in each 2 s, with nothing to do: {looks:?}, {}",
            engine.report().0
        );
        looks.push(switches_in_a_look(pid));
    }
    let spent = process_counters(pid).unwrap().cpu_ns.saturating_sub(cpu_at_settle);
    assert!(
        spent <= CPU_TO_REST_NS,
        "the engine used {spent} ns of processor time between settling and its first quiet look ({} looks): busy after it settled",
        looks.len()
    );
    let after: Vec<u64> = (0..3).map(|_| switches_in_a_look(pid)).collect();
    assert!(
        after.iter().all(|woke| *woke <= BURST) && after.iter().min().is_some_and(|woke| *woke <= REST),
        "woke again after rest: first looks {looks:?}, then {after:?}"
    );
}

/// Failure: scrolling away from a page that's slow to draw leaves the worker drawing it, so the next page waits. `cancel_before` must end it, by return or kill, well inside the time it would have taken.
#[test]
fn a_slow_page_scrolled_away_from_is_cancelled() {
    let list = vec![
        Page::new(slow_page(4_000_000)),
        Page::new(text_lines(&["A quick page"])),
        Page::new(text_lines(&["Another"])),
    ];
    let file = TempPdf::new("slow.pdf", &pages(&list));
    let (engine, _events) = started(&file, 3);
    // Scroll only once the slow page's draw is running in the worker: `jobs` counts finished jobs, so 3 of them is the sizes, and on a slow runner
    // the scroll came before the draw was dispatched, which the engine rightly never starts, and nothing was cancelled (CI, 2026-11-28).
    let begun = Instant::now();
    loop {
        engine.drain();
        engine.applied();
        let running = engine.report().0["running"].clone();
        if running["draw"] == true && running["page"] == 1 {
            break;
        }
        assert!(
            begun.elapsed() < Duration::from_secs(40),
            "the slow page's draw never began, so there was nothing to cancel: {}",
            engine.report().0
        );
        std::thread::sleep(Duration::from_millis(5)); // ratchet: poll
    }
    let height = engine.report().0["document_height"].as_f64().unwrap();
    let away = height - 900.0;
    engine.set_viewport(view(away));
    let moved = Instant::now();
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    let took = moved.elapsed();
    let report = engine.report().0;
    assert!(report["visible_pages"].as_array().unwrap().iter().any(|page| page == 3), "{report}");
    // The slow draw being cancelled is the property: it ended by return or kill instead of running to its end. A fixed time for the last page to
    // arrive was a machine's timing, not the property: a loaded Mac took 4.3 s against a 4 s limit (2026-11-08). The settle above is bounded.
    assert!(
        report["counts"]["cancelled"].as_u64().unwrap() >= 1,
        "the slow draw wasn't what ended, after {took:?}: {report}"
    );
}

/// What's at a surface's top left, red, green and blue, for each surface attached in these ops.
#[allow(unsafe_code)]
fn corners(ops: &[Op]) -> Vec<[u8; 3]> {
    ops.iter()
        .filter_map(|op| if let Op::Attach { surface, .. } = op { Some(*surface) } else { None })
        .filter(|surface| *surface != 0)
        .filter_map(|reference| {
            // SAFETY: each reference in an `Attach` is given up to whoever applies it, and this stand-in host applies it here, once.
            let surface = unsafe { recto_platform::surface::PixelSurface::from_host_reference(reference) }?;
            surface.with_pixels(|pixels| [pixels[2], pixels[1], pixels[0]]).ok()
        })
        .collect()
}

/// Failure: dark paper's tiles reach the screen as white ones, because the turn was skipped for one path. Reads the surfaces themselves: a page's blank corner is white in what's drawn for white paper, and the paper's colour in what's drawn for dark.
#[test]
fn dark_paper_changes_what_is_in_the_surface() {
    let file = document(1);
    let (engine, _events) = started(&file, 1);
    let white = corners(&pump(&engine, HANG));
    assert!(!white.is_empty() && white.iter().all(|corner| *corner == [0xFF, 0xFF, 0xFF]), "{white:?}");
    engine.set_paper(PaperKind::Dark);
    let ops = pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    assert_eq!(engine.report().0["paper"], "dark");
    let dark = corners(&ops);
    let rgb = PaperKind::Dark.rgb();
    let paper = [((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8];
    assert!(!dark.is_empty() && dark.iter().all(|corner| *corner == paper), "{dark:?} against {paper:?}");
}

/// Failure: a page that's mostly a picture goes negative on dark paper, as the USGS map's band went mint. Owner, 2026-11-07: "I agree" that it's dimmed instead. A real worker and a real image over the whole page: every surface and colour on the layers is the image's true colour, dimmed, and none is turned over.
#[test]
fn a_page_that_is_a_picture_keeps_its_colours_on_dark_paper() {
    let red = [0xFF, 0x00, 0x00].repeat(64);
    let image = first_extra_object(1);
    let page = Page::new(b"q 612 0 0 792 0 0 cm /Im0 Do Q".to_vec());
    let extra = vec![Object::Stream {
        dict: "/Type /XObject /Subtype /Image /Width 8 /Height 8 /BitsPerComponent 8 /ColorSpace /DeviceRGB".into(),
        data: red,
    }];
    let file = TempPdf::new("picture.pdf", &pages_with(&[page], &format!("/XObject << /Im0 {image} 0 R >>"), extra));
    let (engine, _events) = started(&file, 1);
    pump(&engine, HANG);
    engine.set_paper(PaperKind::Dark);
    let ops = pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    let dimmed = dim_rgb(0xFF_00_00);
    let want = [(dimmed >> 16) as u8, 0, 0];
    let colours: Vec<u32> = ops
        .iter()
        .filter_map(|op| if let Op::Attach { rgb, surface: 0, .. } = op { *rgb } else { None })
        .collect();
    assert!(colours.iter().all(|rgb| *rgb == dimmed), "{colours:06x?} against {dimmed:06x}");
    let surfaces = corners(&ops);
    assert!(surfaces.iter().all(|corner| *corner == want), "{surfaces:?} against {want:?}");
    assert!(!colours.is_empty() || !surfaces.is_empty(), "something was drawn: {ops:?}");
}

/// Failure: a bar chart on white stays a light box on dark paper, as figure 8 of the EU competitiveness report did for the owner (2026-11-07: "images with a white background should be dark, as a chart with a white background was left light"): its bars are a quarter of it, more colour than a chart was allowed. A real worker and a real image: its white lands on the paper's own tone, as text pages' paper does, and isn't dimmed white.
#[test]
fn a_chart_on_white_turns_over_on_dark_paper() {
    // 40 by 40, white, with three flat bars and an axis, as figure 8 is drawn.
    let mut chart = Vec::with_capacity(40 * 40 * 3);
    for y in 0..40u32 {
        for x in 0..40u32 {
            let rgb: [u8; 3] = match x {
                4..10 if (14..38).contains(&y) => [21, 32, 240],
                14..20 if (24..38).contains(&y) => [74, 138, 198],
                24..30 if (12..38).contains(&y) => [21, 32, 240],
                _ if y == 38 => [80, 80, 80],
                _ => [255, 255, 255],
            };
            chart.extend_from_slice(&rgb);
        }
    }
    let image = first_extra_object(1);
    let page = Page::new(b"q 612 0 0 792 0 0 cm /Im0 Do Q".to_vec());
    let extra = vec![Object::Stream {
        dict: "/Type /XObject /Subtype /Image /Width 40 /Height 40 /BitsPerComponent 8 /ColorSpace /DeviceRGB".into(),
        data: chart,
    }];
    let file = TempPdf::new("chart.pdf", &pages_with(&[page], &format!("/XObject << /Im0 {image} 0 R >>"), extra));
    let (engine, _events) = started(&file, 1);
    pump(&engine, HANG);
    engine.set_paper(PaperKind::Dark);
    let ops = pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    let rgb = PaperKind::Dark.rgb();
    let paper = [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8];
    let surfaces = corners(&ops);
    assert!(!surfaces.is_empty(), "something was drawn: {ops:?}");
    // A tile's corner falls on the chart's white or on a bar, turned over.
    let dimmed = dim_rgb(0xFF_FF_FF);
    let dimmed = [(dimmed >> 16) as u8, (dimmed >> 8) as u8, dimmed as u8];
    assert!(
        surfaces.contains(&paper) && !surfaces.contains(&dimmed),
        "the chart's white is the paper's tone: {surfaces:?} against {paper:?}, and dimmed white is {dimmed:?}"
    );
}

/// Failure: another app, or a save, puts a new file in the open one's place, and the first tile drawn of the new file on dark paper goes by the old file's look of that page, kept from before. That tile is of the new version, so nothing ever draws it again: a part of the page where the old file had a picture stays paper as drawn for white, only dimmed, never turned over. The replacement is a rename of a changed copy, as editors and saves do, and the old page had a picture at its top left that the new one hasn't. Every tile of the new page is on the paper's tone.
#[test]
fn a_replaced_file_gets_its_pages_looked_at_again_on_dark_paper() {
    let red = [0xFF, 0x00, 0x00].repeat(64);
    let image = first_extra_object(1);
    // The top left quarter is a picture, kept as it is on dark paper, and the rest is paper, turned over.
    let page = Page::new(b"q 306 0 0 396 0 396 cm /Im0 Do Q".to_vec());
    let extra = vec![Object::Stream {
        dict: "/Type /XObject /Subtype /Image /Width 8 /Height 8 /BitsPerComponent 8 /ColorSpace /DeviceRGB".into(),
        data: red,
    }];
    let file = TempPdf::new("replaced.pdf", &pages_with(&[page], &format!("/XObject << /Im0 {image} 0 R >>"), extra));
    let (engine, _events) = started(&file, 1);
    engine.set_paper(PaperKind::Dark);
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    // The new file: the same page with text and no picture, written beside it and renamed over it.
    let copy = file.0.with_extension("new");
    std::fs::write(&copy, pages(&[Page::new(text_lines(&["Only words now"]))])).unwrap();
    std::fs::rename(&copy, &file.0).unwrap();
    // Anything that draws again does: here a zoom.
    engine.set_viewport(Viewport {
        magnification: 1.5,
        ..view(0.0)
    });
    let ops = pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    let rgb = PaperKind::Dark.rgb();
    let paper = [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8];
    let colours: Vec<u32> = ops
        .iter()
        .filter_map(|op| if let Op::Attach { rgb, surface: 0, .. } = op { *rgb } else { None })
        .collect();
    // What was on a layer in an early turn and off it by now is discardable: the kernel mustn't be able to empty what's read here (2026-11-14, a full check
    // at load 8 to 13: one tile read [0, 0, 0]).
    assert_eq!(engine.qa().marked_for_the_system(), 0, "the kernel may empty a surface this reads");
    let surfaces = corners(&ops);
    assert!(!colours.is_empty() || !surfaces.is_empty(), "something was drawn: {ops:?}");
    assert!(
        colours.iter().all(|colour| *colour == rgb),
        "every blank tile is the paper's tone: {colours:06x?} against {rgb:06x}"
    );
    // The one line of words is near the top, between the tiles' corners, so every corner is paper, the old picture's quarter included.
    assert!(
        surfaces.iter().all(|corner| *corner == paper),
        "every tile is on the paper's tone: {surfaces:?} against {paper:?}"
    );
}

#[cfg(target_os = "macos")]
const O_NONBLOCK: i32 = 0x0004;
#[cfg(not(target_os = "macos"))]
const O_NONBLOCK: i32 = 0o4000;
/// "Device not configured": a FIFO opened for writing with no reader yet.
const ENXIO: i32 = 6;

/// Failure: a tab's file doesn't answer, on a dead volume, and the page view's one thread sits in `File::open` for it, so a healthy tab gets no tiles. A FIFO with no writer is a file whose open never returns, as a dead volume's does. The reader moving on is all it takes, and that tab's page says what's wrong.
#[test]
fn a_file_that_doesnt_answer_holds_up_no_other_tab() {
    let folder = recto_testpdf::TempDir::new("recto-fifo-");
    std::fs::create_dir_all(&folder).unwrap();
    let dead = folder.join("dead.pdf");
    let _ = std::fs::remove_file(&dead);
    assert!(std::process::Command::new("/usr/bin/mkfifo").arg(&dead).status().unwrap().success());
    let events = Arc::new(Events::default());
    let engine = Engine::new(EngineConfig::default(), events);
    engine.qa().system_takes_only_when_told();
    engine.set_viewport(view(0.0));
    engine.activate(
        1,
        1,
        0,
        PageMap {
            files: vec![dead.clone()],
            slots: None,
            own: None,
            turns: None,
            expected: Vec::new(),
            follows: None,
        },
        &[],
        None,
        recto_reader::layout::Spread::Single,
    );
    engine.set_viewport(view(0.0));
    // Its open is under way and stuck. A healthy tab comes up.
    std::thread::sleep(Duration::from_millis(100));
    let file = document(1);
    engine.activate(
        2,
        1,
        0,
        PageMap {
            files: vec![file.0.clone()],
            slots: None,
            own: None,
            turns: None,
            expected: Vec::new(),
            follows: None,
        },
        &[1],
        None,
        recto_reader::layout::Spread::Single,
    );
    engine.set_viewport(view(0.0));
    // The property is an order, not a time: the healthy tab settles while the dead file's open is still stuck. The fifo gets its writer only at the foot of this test, so the
    // open can't have ended before this point; a tab held up behind it never settles, and fails at the hang bound with the engine's report.
    pump(&engine, HANG);
    assert!(settles(&engine), "the healthy tab never settled: {}", engine.report().0);
    assert!(engine.report().0["tiles"]["attached"].as_u64().unwrap() >= 1);
    // And back on it, it says so rather than waiting for ever.
    engine.activate(
        1,
        1,
        0,
        PageMap {
            files: vec![dead.clone()],
            slots: None,
            own: None,
            turns: None,
            expected: Vec::new(),
            follows: None,
        },
        &[2],
        None,
        recto_reader::layout::Spread::Single,
    );
    engine.set_viewport(view(0.0));
    let deadline = Instant::now() + HANG;
    while engine.note().is_none() && Instant::now() < deadline {
        engine.drain();
        engine.applied();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(engine.note().is_some_and(|note| note.contains("answering")), "{:?}", engine.note());
    // Its open is still under way, and the engine says so.
    assert_eq!(engine.report().0["opens_waiting"], 1, "{}", engine.report().0);
    // Lets its thread go. Not a blocking open: with no reader that would wait for ever (CI run 45789292698); no reader is an error here.
    let writer = open_fifo_writer(&engine, &dead);
    let deadline = Instant::now() + HANG;
    while engine.report().0["opens_waiting"] != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20)); // ratchet: poll
    }
    assert_eq!(engine.report().0["opens_waiting"], 0, "{}", engine.report().0);
    drop(writer);
    let _ = std::fs::remove_dir_all(&folder);
}

/// Failure: going back to a file that doesn't answer starts another open each time, since the page view forgot the one still stuck when it moved on: every revisit of a dead volume's tab left one more `recto-open` thread (and its file handle once it returned) behind, with nothing capping them. A revisit waits on the open already under way, so the count of opens of the one file never passes one, and the total goes to 0 when it's let go.
#[test]
fn going_back_to_a_file_that_doesnt_answer_opens_it_once() {
    let folder = recto_testpdf::TempDir::new("recto-fifo-revisit-");
    std::fs::create_dir_all(&folder).unwrap();
    let dead = fifo_in(&folder, "dead.pdf");
    let healthy = document(1);
    let engine = Engine::new(EngineConfig::default(), Arc::new(Events::default()));
    engine.qa().system_takes_only_when_told();
    let mut most = 0;
    // Looks at the page view for this long, as the host does, and notes the most opens of the dead file at once. An open starts the moment the job reaches it, so a few hundred ms show a leak.
    let mut watch = |limit: Duration| {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            engine.drain();
            engine.applied();
            most = most.max(opens_of(&engine, &dead));
            std::thread::sleep(Duration::from_millis(10)); // ratchet: poll
        }
    };
    // The healthy file is opened first, so the arrangement below is only the dead file's revisits.
    show_one(&engine, 2, &healthy.0, &[]);
    watch(Duration::from_millis(200));
    // More revisits than the page view's cap on opens (4), so a leak shows as the cap and a cap that holds shows as one.
    for revisit in 0..6 {
        show_one(&engine, 1, &dead, &[2]);
        if revisit == 0 {
            // Until the first open is under way, a late thread would leave nothing to count (and nothing for the writer below to release).
            wait_opens(&engine, 1);
        }
        watch(Duration::from_millis(400));
        show_one(&engine, 2, &healthy.0, &[1]);
        watch(Duration::from_millis(200));
    }
    assert!(most <= 1, "{most} opens of one file at once: {}", engine.report().0);
    let writer = open_fifo_writer(&engine, &dead);
    wait_no_opens(&engine);
    drop(writer);
}

/// Failure: a count of all opens read as one file's. The reader keeps one count of every `recto-open` thread, so two files that don't answer read 2 with one open each and no bug; a test that held the total to 1 failed on a healthy file's open under load. The opens of each file are counted by its path.
#[test]
fn a_count_of_one_files_opens_isnt_another_files_open() {
    let folder = recto_testpdf::TempDir::new("recto-fifo-two-");
    std::fs::create_dir_all(&folder).unwrap();
    let dead = fifo_in(&folder, "dead.pdf");
    let other = fifo_in(&folder, "other.pdf");
    let engine = Engine::new(EngineConfig::default(), Arc::new(Events::default()));
    engine.qa().system_takes_only_when_told();
    show_one(&engine, 1, &dead, &[2]);
    wait_opens(&engine, 1);
    show_one(&engine, 2, &other, &[1]);
    wait_opens(&engine, 2);
    assert_eq!(engine.report().0["opens_waiting"], 2, "{}", engine.report().0);
    assert_eq!(opens_of(&engine, &dead), 1, "{}", engine.report().0);
    assert_eq!(opens_of(&engine, &other), 1, "{}", engine.report().0);
    let writers: Vec<_> = [&dead, &other].iter().map(|fifo| open_fifo_writer(&engine, fifo)).collect();
    wait_no_opens(&engine);
    drop(writers);
}

/// Opens a FIFO's write end without blocking, once the engine's `recto-open` thread is reading it.
/// Failure: the engine lists a path as opening before its thread reaches the blocking `File::open`, so one try can find no reader yet (ENXIO) and fail a test whose engine is fine. Retries on ENXIO, bounded by `HANG`, and says the engine's report if no reader came. Not a blocking open: with no reader that would wait for ever (CI run 45789292698).
fn open_fifo_writer(engine: &Engine, path: &std::path::Path) -> std::fs::File {
    use std::os::unix::fs::OpenOptionsExt;
    let deadline = Instant::now() + HANG;
    loop {
        match std::fs::OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(path) {
            Ok(file) => return file,
            Err(error) if error.raw_os_error() == Some(ENXIO) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5)); // ratchet: poll
            }
            Err(error) => panic!("nothing is reading the fifo ({error}): {}", engine.report().0),
        }
    }
}

/// Failure: the fifo helper tried once, so a reader that starts a moment after the engine lists its open (the `recto-open` thread isn't at `File::open` yet) gave ENXIO and failed `a_count_of_one_files_opens_isnt_another_files_open` on CI. A reader that comes late, here by 150 ms, is found by the helper, where one plain attempt gets ENXIO.
#[test]
fn the_fifo_helper_finds_a_reader_that_comes_late() {
    use std::os::unix::fs::OpenOptionsExt;
    let folder = recto_testpdf::TempDir::new("recto-fifo-late-");
    std::fs::create_dir_all(&folder).unwrap();
    let fifo = fifo_in(&folder, "late.pdf");
    let engine = Engine::new(EngineConfig::default(), Arc::new(Events::default()));
    let plain = std::fs::OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(&fifo);
    assert_eq!(
        plain.err().and_then(|error| error.raw_os_error()),
        Some(ENXIO),
        "a single try with no reader yet"
    );
    let reader = {
        let fifo = fifo.clone();
        std::thread::spawn(move || {
            // The reader the test makes comes late: nothing is ever sent, so this waits out its 150 ms.
            let (keep_open, never) = std::sync::mpsc::channel::<()>();
            let _ = never.recv_timeout(Duration::from_millis(150));
            drop(keep_open);
            std::fs::File::open(fifo).map(drop)
        })
    };
    drop(open_fifo_writer(&engine, &fifo));
    reader.join().unwrap().unwrap();
}

/// The opens of this one file that haven't returned (`reader.opening`), not all files' (`opens_waiting`).
fn opens_of(engine: &Engine, path: &std::path::Path) -> u64 {
    let report = engine.report().0;
    let path = path.display().to_string();
    report["opening"]
        .as_array()
        .map_or(0, |list| list.iter().filter(|open| open.as_str() == Some(&path)).count() as u64)
}

/// Polls, bounded, until at least `n` opens are under way.
fn wait_opens(engine: &Engine, n: u64) {
    let deadline = Instant::now() + HANG;
    while engine.report().0["opens_waiting"].as_u64().unwrap() < n && Instant::now() < deadline {
        engine.drain();
        engine.applied();
        std::thread::sleep(Duration::from_millis(10)); // ratchet: poll
    }
    assert!(engine.report().0["opens_waiting"].as_u64().unwrap() >= n, "{}", engine.report().0);
}

/// Polls, bounded, until every open has returned, and says what it saw if not.
fn wait_no_opens(engine: &Engine) {
    let deadline = Instant::now() + HANG;
    while engine.report().0["opens_waiting"] != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20)); // ratchet: poll
    }
    assert_eq!(engine.report().0["opens_waiting"], 0, "{}", engine.report().0);
    assert_eq!(engine.report().0["opening"].as_array().map(Vec::len), Some(0), "{}", engine.report().0);
}

/// A page view's cap on opens that haven't returned (`MAX_OPENINGS` in `engine/run.rs`).
const MAX_OPENS: u64 = 4;

fn fifo_in(folder: &std::path::Path, name: &str) -> PathBuf {
    let path = folder.join(name);
    assert!(std::process::Command::new("/usr/bin/mkfifo").arg(&path).status().unwrap().success());
    path
}

fn show_one(engine: &Engine, tab: u32, file: &std::path::Path, was: &[u32]) {
    engine.activate(
        tab,
        1,
        0,
        PageMap {
            files: vec![file.to_path_buf()],
            slots: None,
            own: None,
            turns: None,
            expected: Vec::new(),
            follows: None,
        },
        was,
        None,
        recto_reader::layout::Spread::Single,
    );
    engine.set_viewport(view(0.0));
}

/// Looks at the page view for this long, as the host does, and returns the most opens that hadn't returned at once.
fn watch_opens(engine: &Engine, limit: Duration) -> u64 {
    let until = Instant::now() + limit;
    let mut most = 0;
    while Instant::now() < until {
        engine.drain();
        engine.applied();
        most = most.max(engine.report().0["opens_waiting"].as_u64().unwrap());
        std::thread::sleep(Duration::from_millis(10)); // ratchet: poll
    }
    most
}

/// Failure: a password given, or a new version of the file, reopens it, and the page view forgot the open still stuck on a dead volume and started another beside it, one more thread at every reopen, past the cap on opens (the cap counted what the page view still knew of, not the threads alive).
#[test]
fn reopening_a_file_that_doesnt_answer_never_passes_the_cap_on_opens() {
    let folder = recto_testpdf::TempDir::new("recto-fifo-reopen-");
    std::fs::create_dir_all(&folder).unwrap();
    let dead = fifo_in(&folder, "dead.pdf");
    let engine = Engine::new(EngineConfig::default(), Arc::new(Events::default()));
    engine.qa().system_takes_only_when_told();
    let healthy = document(1);
    show_one(&engine, 1, &dead, &[]);
    let mut most = watch_opens(&engine, Duration::from_millis(300));
    // The reader moves off the dead file (its open stays stuck), it's reopened while it's off, and the reader comes back: more times than the cap, so a leak shows as past it.
    for _ in 0..(MAX_OPENS + 3) {
        show_one(&engine, 2, &healthy.0, &[1]);
        watch_opens(&engine, Duration::from_millis(100));
        engine.key_given(&dead);
        watch_opens(&engine, Duration::from_millis(100));
        show_one(&engine, 1, &dead, &[2]);
        most = most.max(watch_opens(&engine, Duration::from_millis(300)));
    }
    assert!(
        (1..=MAX_OPENS).contains(&most),
        "{most} opens at once, the cap is {MAX_OPENS}: {}",
        engine.report().0
    );
    let writer = open_fifo_writer(&engine, &dead);
    drop(writer);
}

/// Failure: four files that aren't answering take every slot for opens, and the page of a healthy file that has to wait for one said "This file isn't answering", blaming the healthy file for the others'.
#[test]
fn a_healthy_file_held_up_by_others_that_dont_answer_isnt_blamed() {
    let folder = recto_testpdf::TempDir::new("recto-fifo-busy-");
    std::fs::create_dir_all(&folder).unwrap();
    let engine = Engine::new(EngineConfig::default(), Arc::new(Events::default()));
    engine.qa().system_takes_only_when_told();
    let mut was: Vec<u32> = Vec::new();
    let mut dead_ones = Vec::new();
    for tab in 1..=MAX_OPENS as u32 {
        let dead = fifo_in(&folder, &format!("dead{tab}.pdf"));
        dead_ones.push(dead.clone());
        show_one(&engine, tab, &dead, &was);
        was = vec![tab];
        watch_opens(&engine, Duration::from_millis(300));
    }
    assert_eq!(engine.report().0["opens_waiting"], MAX_OPENS, "{}", engine.report().0);
    let healthy = document(1);
    show_one(&engine, 5, &healthy.0, &was);
    let deadline = Instant::now() + HANG;
    while engine.note().is_none() && Instant::now() < deadline {
        engine.drain();
        engine.applied();
        std::thread::sleep(Duration::from_millis(20)); // ratchet: poll
    }
    let note = engine.note().unwrap_or_default();
    assert!(note.contains("Too many files"), "{note:?}");
    assert!(!note.contains("This file isn't answering"), "{note:?}");
    // Lets their threads go.
    for dead in &dead_ones {
        drop(open_fifo_writer(&engine, dead));
    }
}

/// Failure: closing the window leaves "there are ops" raised with no host to take them, so when the window's back nobody is ever told again, and tiles stop arriving. The host must hear of new ones, even if no ops were taken in between.
#[test]
fn tiles_keep_arriving_after_the_window_comes_back() {
    let file = document(1);
    let (engine, events) = started(&file, 1);
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    // The window's gone: whatever it's told now, nobody takes.
    engine.window_closed();
    let before = events.ops.load(Ordering::SeqCst);
    engine.window_opened();
    engine.set_viewport(view(0.0));
    let deadline = Instant::now() + HANG;
    while events.ops.load(Ordering::SeqCst) == before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(events.ops.load(Ordering::SeqCst) > before, "tiles were drawn, and nobody was told");
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
}

/// Failure: a closed window keeps its worker and file, so it's over the budget for a closed window. Everything goes, and comes back when the window does.
#[test]
fn a_closed_window_lets_the_worker_go() {
    let file = document(1);
    let (engine, _events) = started(&file, 1);
    pump(&engine, HANG);
    assert!(engine.workers().footprint().0 > 0);
    engine.window_closed();
    engine.applied();
    let deadline = Instant::now() + HANG;
    while engine.workers().footprint().0 > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.workers().footprint().0, 0, "the worker should be gone");
    assert_eq!(engine.report().0["tiles"]["attached"], 0);
    engine.window_opened();
    engine.set_viewport(view(0.0));
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    assert!(engine.report().0["tiles"]["attached"].as_u64().unwrap() >= 1);
}

/// An engine on one file with a policy of its own, its page drawn and settled, and the worker's footprint then.
fn settled_with(file: &TempPdf, policy: recto_render_service::Policy) -> (Engine, u64) {
    let engine = Engine::new(
        EngineConfig {
            service: None,
            policy: Some(policy),
            keys: None,
            thumbnails: None,
        },
        Arc::new(Events::default()),
    );
    engine.qa().system_takes_only_when_told();
    engine.set_viewport(view(0.0));
    engine.activate(
        1,
        1,
        0,
        PageMap {
            files: vec![file.0.clone()],
            slots: None,
            own: None,
            turns: None,
            expected: Vec::new(),
            follows: None,
        },
        &[],
        None,
        recto_reader::layout::Spread::Single,
    );
    engine.set_viewport(view(0.0));
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    let held = engine.workers().footprint().0;
    (engine, held)
}

/// Failure: a page at rest holds its worker's memory for the 30 s of the idle rule when it could have gone once the reader had paused (2026-11-16: the shaded NASA page's worker
/// rested at 54 MiB for 30 s under a line of 64, where the map's was let go in 3 s); or, the other way, a worker between the lines is let go in any pause of 3 s while it's read, and
/// each turn after costs a new worker (265 ms against 51 on that page). A worker over the retirement line goes at `after`; one over `over_bytes` and under it at `gently_after`,
/// not before; one under `over_bytes` stays. Each by itself, with nobody calling and the page still on screen. The lines are the test's own, from what the worker really holds
/// here, so nothing depends on how big a page's worker is on this machine.
#[test]
fn a_worker_is_let_go_at_rest_by_how_much_it_holds_and_kept_under_the_line() {
    let file = document(1);
    let gently = Duration::from_millis(1500);
    let policy = |over_bytes: u64, retire_bytes: u64| recto_render_service::Policy {
        retire_bytes,
        heavy_rest: recto_render_service::HeavyRest {
            over_bytes,
            after: Duration::from_millis(300),
            gently_after: gently,
        },
        // The ordinary idle rule can't be what lets the worker go inside the bounds below.
        idle_exit: Duration::from_secs(600),
        ..recto_render_service::Policy::default()
    };
    let gone_after = |engine: &Engine, since: Instant| {
        let deadline = since + Duration::from_secs(20);
        while engine.workers().footprint().0 > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20)); // ratchet: poll
        }
        assert_eq!(engine.workers().footprint().0, 0, "a worker over the rest line should have gone by now");
        assert!(engine.report().0["tiles"]["attached"].as_u64().unwrap() >= 1, "the page stays on screen");
        since.elapsed()
    };
    let (probe, held) = settled_with(&file, policy(u64::MAX, u64::MAX));
    assert!(
        held > 0 && held < recto_render_service::Policy::default().retire_bytes,
        "a text page's worker is small: {held}"
    );
    probe.shut_down();

    // Over the retirement line: at `after`, well before the gentle time.
    let (heavy, _) = settled_with(&file, policy(held / 4, held / 2));
    let since = Instant::now();
    let took = gone_after(&heavy, since);
    assert!(took < gently, "a worker over the retirement line waited the gentle time: {took:?}");
    heavy.shut_down();

    // Between the lines: not at `after`, only at `gently_after`.
    let (between, _) = settled_with(&file, policy(held / 2, held * 4));
    let since = Instant::now();
    let took = gone_after(&between, since);
    // The rest began a little before this clock did, so the bound is half the gentle time: still well past `after`.
    assert!(took >= gently / 2, "a worker between the lines went at {took:?}, before the gentle time");
    between.shut_down();

    // Under the line: kept past the gentle time.
    let (under, _) = settled_with(&file, policy(held * 2, held * 4));
    let until = Instant::now() + gently * 2;
    while Instant::now() < until {
        assert!(under.workers().footprint().0 > 0, "a worker under the rest line was let go");
        std::thread::sleep(Duration::from_millis(50)); // ratchet: poll
    }
    under.shut_down();
}

/// The highlight on a page in what the host was last told, keeping what each op said. What's selected is said whole each time.
fn highlight_on(ops: &[Op], page: u32) -> Option<Vec<recto_index::select::Rect>> {
    ops.iter().rev().find_map(|op| match op {
        Op::Highlight { page: on, rects } if *on == page => Some(rects.clone()),
        _ => None,
    })
}

/// Lays a page out and draws it, and says where its top left is in the document.
fn settled_on_page(engine: &Engine, page: u32) -> (f64, f64, f64) {
    let mut ops = engine.set_viewport(view(0.0));
    engine.applied();
    ops.extend(pump(engine, HANG));
    let shown = ops.iter().rev().find_map(|op| match op {
        Op::ShowPage { page: on, x, y, fit, .. } if *on == page => Some((*x, *y, *fit)),
        _ => None,
    });
    shown.expect("the page should be showing")
}

/// Failure: selection blocks on the worker on the UI thread, a press on a page not read is lost, or nothing tells the host when the text arrives, so a highlight comes only on the next move. The host applies what it's told and hears nothing else, as the real one does.
#[test]
fn a_press_returns_at_once_and_the_highlight_comes_when_the_text_does() {
    let file = TempPdf::new(
        "select.pdf",
        &pages(&[
            Page::new(text_lines(&["Alpha beta gamma delta"])),
            Page::new(text_lines(&["Second page words"])),
        ]),
    );
    let (engine, _events) = started(&file, 2);
    let (x, y, fit) = settled_on_page(&engine, 0);
    let at = |page_x: f64, page_y: f64| (x + page_x * fit, y + page_y * fit);
    // The first line's baseline, from the top of a page 792 tall.
    let (press_x, press_y) = at(74.0, 792.0 - 720.0 - 4.0);
    // Had this waited for the worker, it would have the answer. It's the host's next look that does.
    let ops = engine.selection().press(press_x, press_y, 2, false);
    assert_eq!(highlight_on(&ops, 0), None, "its page hasn't been read, so it can't be known");
    let mut later = engine.selection().release();
    engine.applied();
    later.extend(pump(&engine, HANG));
    let rects = highlight_on(&later, 0).expect("a double-click takes a word, once its page is read");
    assert_eq!(rects.len(), 1);
    assert!(rects[0].width > 10.0 && rects[0].width < 60.0, "one word: {:?}", rects[0]);
    assert!(engine.selection().has_any());
    // A click elsewhere clears it, on the UI thread, with no job.
    let ops = engine.selection().press(press_x, press_y, 1, false);
    assert_eq!(highlight_on(&ops, 0), Some(Vec::new()), "cleared at once, from the text that's here");
    engine.selection().release();
    assert!(!engine.selection().has_any());
}

/// Failure: what's selected is drawn in document points, so it's wrong at any zoom, or a click at a zoom hits a different word: the page is drawn in one place and a press on it is read as if it were in another. A zoom moves a page across, as a row is centred in the view, which narrows as it's zoomed in (owner, 2026-11-16), so the press is where the host was last told to draw the page, at that zoom, and the same point on the page must take the same word.
#[test]
fn a_click_takes_the_same_word_at_any_zoom() {
    let file = TempPdf::new(
        "zoom.pdf",
        &pages(&[Page::new(text_lines(&["Alpha beta gamma delta", "Second line of words"]))]),
    );
    let (engine, _events) = started(&file, 1);
    let (x, y, fit) = settled_on_page(&engine, 0);
    let drawn_at = std::cell::Cell::new(x);
    let word_at = |magnification: f64| {
        let mut ops = engine.set_viewport(Viewport {
            magnification,
            width: 1168.0 / magnification,
            height: 900.0 / magnification,
            ..view(0.0)
        });
        engine.applied();
        ops.extend(pump(&engine, HANG));
        if let Some(x) = ops.iter().rev().find_map(|op| match op {
            Op::ShowPage { page: 0, x, .. } => Some(*x),
            _ => None,
        }) {
            drawn_at.set(x);
        }
        let (press_x, press_y) = (drawn_at.get() + 100.0 * fit, y + (792.0 - 720.0 - 4.0) * fit);
        let mut ops = engine.selection().press(press_x, press_y, 2, false);
        ops.extend(engine.selection().release());
        engine.applied();
        ops.extend(pump(&engine, HANG));
        let report = engine.report().0;
        (report["selection"]["start"].clone(), report["selection"]["end"].clone(), ops)
    };
    let (start, end, ops) = word_at(1.0);
    assert!(start.is_object() && start != end, "{start} to {end}");
    assert!(highlight_on(&ops, 0).is_some_and(|rects| !rects.is_empty()));
    for magnification in [0.5, 1.5, 3.0, 8.0] {
        let (other_start, other_end, _) = word_at(magnification);
        assert_eq!((&other_start, &other_end), (&start, &end), "at {magnification}x");
    }
}

/// Failure: selecting everything reads every page, or a copy of a long document holds its text page after page, or a copy blocks the thread drawing tiles. It comes out whole, with what's held staying small.
#[test]
fn select_all_reads_what_shows_and_a_copy_stays_bounded() {
    const COUNT: u32 = 60;
    let file = document(COUNT as usize);
    let (engine, events) = started(&file, COUNT);
    settled_on_page(&engine, 0);
    engine.selection().select_all();
    assert!(engine.selection().has_any());
    let ops = pump(&engine, HANG);
    assert!(highlight_on(&ops, 0).is_some_and(|rects| !rects.is_empty()), "what's showing is highlighted");
    let report = engine.report().0;
    let read = report["selection"]["text_reads"].as_u64().unwrap();
    assert!(read <= 12, "read {read} pages of {COUNT} just to select them");
    engine.selection().copy(false);
    let mut held_most = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    while events.copies.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the copy didn't finish");
        held_most = held_most.max(engine.report().0["selection"]["text_pages_held"].as_u64().unwrap());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(held_most as usize <= recto_reader::selection::MAX_TEXT_PAGES, "{held_most} pages held");
    let copied = engine.selection().take_copied().expect("the copy is ready");
    assert_eq!(copied.pages_read, COUNT);
    assert_eq!(copied.text.matches("Page number").count(), COUNT as usize);
    assert!(
        copied.text.find("Page number 0").unwrap() < copied.text.find("Page number 59").unwrap(),
        "in page order"
    );
    assert!(pump(&engine, Duration::from_secs(5)).iter().all(|op| !matches!(op, Op::Attach { .. })) || settles(&engine));
}

/// A host that pulls from inside `copy_ready`: it selects again, on the thread it was called on, which goes through the page view's selection news once more.
#[derive(Default)]
struct PullsInCopyReady {
    engine: std::sync::OnceLock<Engine>,
    returned: std::sync::atomic::AtomicBool,
    pulled: std::sync::atomic::AtomicBool,
}

impl EngineEvents for PullsInCopyReady {
    fn ops_ready(&self) {}
    fn note_changed(&self) {}
    fn page_moved(&self) {}
    fn page_drawn(&self, _tab: u32, _page: u32, _failure: Option<&'static str>, _asked: u64) {}
    fn copy_ready(&self) {
        if !self.pulled.swap(true, Ordering::SeqCst)
            && let Some(engine) = self.engine.get()
        {
            engine.selection().select_all();
            self.returned.store(true, Ordering::SeqCst);
        }
    }
}

/// Failure: the page view tells the host a copy is ready with its own notice lock still held, so a host that pulls from inside `copy_ready`, or anything that reaches the page view's selection news from it, deadlocks on that lock (`recto_app::Listener`'s promise: the host is never called with the core's locks held). Bounded: a deadlock fails the wait, not the run.
#[test]
fn copy_ready_comes_with_no_lock_of_the_page_views_held() {
    let file = document(2);
    let events = Arc::new(PullsInCopyReady::default());
    let engine = Engine::new(EngineConfig::default(), events.clone());
    engine.qa().system_takes_only_when_told();
    let _ = events.engine.set(engine.clone());
    engine.set_viewport(view(0.0));
    engine.activate(
        1,
        2,
        0,
        PageMap {
            files: vec![file.0.clone()],
            slots: None,
            own: None,
            turns: None,
            expected: Vec::new(),
            follows: None,
        },
        &[],
        None,
        recto_reader::layout::Spread::Single,
    );
    settled_on_page(&engine, 0);
    engine.selection().select_all();
    pump(&engine, Duration::from_secs(20));
    engine.selection().copy(false);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !events.returned.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "copy_ready was called (pulled: {}) and the host's pull never returned",
            events.pulled.load(Ordering::SeqCst)
        );
        std::thread::sleep(Duration::from_millis(5)); // ratchet: poll
    }
    assert!(engine.selection().take_copied().is_some(), "the copy is there to take");
}

/// Failure: a page with no text keeps being read, holding the settled state open for ever, or says it has a selection. A page that fails has to come to rest too.
#[test]
fn a_page_with_no_text_comes_to_rest_with_nothing_selected() {
    let scan = Page::new(b"0.5 g 100 100 300 300 re f".to_vec());
    let file = TempPdf::new("scan.pdf", &pages(&[scan]));
    let (engine, _events) = started(&file, 1);
    let (x, y, fit) = settled_on_page(&engine, 0);
    engine.selection().press(x + 200.0 * fit, y + 300.0 * fit, 2, false);
    engine.selection().drag(x + 300.0 * fit, y + 400.0 * fit);
    engine.selection().release();
    let ops = pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    assert_eq!(highlight_on(&ops, 0).unwrap_or_default().len(), 0);
    assert!(!engine.selection().has_any());
    assert!(!engine.selection().is_over_text(x + 200.0 * fit, y + 300.0 * fit), "no I-beam on a scan");
}

/// Failure: the I-beam shows in the margin or between lines, or never shows, because the pointer's page is never read. It's read when there's nothing better to do, and only then says yes.
#[test]
fn the_pointer_asks_for_its_page_and_goes_to_an_i_beam_only_over_text() {
    let file = TempPdf::new("pointer.pdf", &pages(&[Page::new(text_lines(&["Words at the top of the page"]))]));
    let (engine, _events) = started(&file, 1);
    let (x, y, fit) = settled_on_page(&engine, 0);
    let (on_x, on_y) = (x + 80.0 * fit, y + (792.0 - 720.0 - 4.0) * fit);
    assert!(!engine.selection().is_over_text(on_x, on_y), "not read yet");
    pump(&engine, HANG);
    assert!(engine.selection().is_over_text(on_x, on_y), "{}", engine.report().0);
    assert!(!engine.selection().is_over_text(x + 80.0 * fit, y + 600.0 * fit), "the blank part of the page");
    assert!(!engine.selection().is_over_text(x - 30.0, on_y), "the margin");
}

/// Failure: the thread that draws dies, and no page draws again, with nothing said: the page just stays blank. It comes back, and pages draw.
#[test]
fn the_thread_that_draws_comes_back_after_a_panic() {
    let file = document(30);
    let (engine, events) = started(&file, 30);
    pump(&engine, HANG);
    events.panics.store(1, Ordering::SeqCst);
    engine.jump_to(10);
    engine.applied();
    let view_at = engine.report().0["document_height"].as_f64().unwrap() / 30.0 * 10.0;
    engine.set_viewport(Viewport {
        scrolled_to: u64::MAX,
        ..view(view_at)
    });
    engine.applied();
    let ops = pump(&engine, HANG);
    assert_eq!(events.panics.load(Ordering::SeqCst), 0, "it did panic");
    assert!(settles(&engine), "{}", engine.report().0);
    let more = ops.iter().filter(|op| matches!(op, Op::Attach { .. })).count();
    assert!(more > 0, "pages draw again: {ops:?}");
    assert_eq!(engine.note(), None);
}

/// Failure: a page that panics the thread every time takes it down for good, and the reader sees a blank window, with no reason. Past a few goes it stops trying, and says so.
#[test]
fn a_thread_that_keeps_dying_says_so() {
    let file = document(30);
    let (engine, events) = started(&file, 30);
    events.panics.store(1000, Ordering::SeqCst);
    engine.set_viewport(view(0.0));
    engine.applied();
    pump(&engine, HANG);
    assert!(engine.note().is_some_and(|note| note.contains("draw")), "{:?}", engine.note());
    assert!(settles(&engine), "nothing's left to wait for: {}", engine.report().0);
}

/// Failure: a worker dying in the middle of a copy loses the copy, or leaves it running for ever, or leaves pages undrawn. It comes out with what could be read, says what couldn't, and the page view goes on.
#[test]
fn a_worker_dying_in_a_copy_leaves_a_copy_that_says_what_happened() {
    const COUNT: u32 = 40;
    let mut content = slow_page(2_000);
    content.extend_from_slice(&text_lines(&["Page words"]));
    let list: Vec<Page> = (0..COUNT).map(|_| Page::new(content.clone())).collect();
    let file = TempPdf::new("dying.pdf", &pages(&list));
    let (engine, events) = started(&file, COUNT);
    settled_on_page(&engine, 0);
    engine.selection().select_all();
    pump(&engine, HANG);
    engine.selection().copy(false);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut killed = 0;
    while events.copies.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the copy didn't finish: {}", engine.report().0);
        if killed < 3
            && engine.report().0["selection"]["copying"] == true
            && let Some(pid) = engine.workers().pids().first()
        {
            let _ = std::process::Command::new("/bin/kill").arg("-9").arg(pid.to_string()).status();
            killed += 1;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(killed > 0, "the worker never got killed, so this tested nothing");
    let copied = engine.selection().take_copied().expect("the copy is ready");
    assert_eq!(copied.pages_read, COUNT);
    assert_eq!(
        copied.text.matches("Page words").count() as u32 + copied.pages_failed,
        COUNT,
        "every page is in it, or counted as not"
    );
    pump(&engine, HANG);
    assert!(engine.wait_settled(Duration::from_secs(1)), "{}", engine.report().0);
    assert_eq!(engine.report().0["selection"]["copying"], false);
}

/// Failure: the file changes on disk, and a selection and a copy go on with places and pages that were about the old one. A copy stopped this way says why.
#[test]
fn a_file_changing_ends_a_selection_and_says_so_to_a_copy() {
    let file = TempPdf::new(
        "changing.pdf",
        &pages(&[
            Page::new(text_lines(&["First"])),
            Page::new(text_lines(&["Second"])),
            Page::new(text_lines(&["Third"])),
        ]),
    );
    let (engine, _events) = started(&file, 3);
    settled_on_page(&engine, 0);
    engine.selection().select_all();
    pump(&engine, HANG);
    assert!(engine.selection().has_any());
    std::fs::write(&file.0, pages(&[Page::new(text_lines(&["Only this now"]))])).unwrap();
    for pid in engine.workers().pids() {
        let _ = std::process::Command::new("/bin/kill").arg("-9").arg(pid.to_string()).status();
    }
    std::thread::sleep(Duration::from_millis(50));
    engine.selection().copy(false);
    let deadline = Instant::now() + HANG;
    while engine.selection().has_any() {
        assert!(Instant::now() < deadline, "still selected: {}", engine.report().0);
        pump(&engine, Duration::from_millis(50));
    }
    assert!(engine.selection().take_copied().is_none(), "none of it is about this file");
    assert!(
        engine.selection().notice().is_some_and(|notice| notice.text.contains("changed")),
        "{:?}",
        engine.selection().notice()
    );
}

/// Failure (the saved point's review): a page added from another PDF is drawn by path, so once that PDF is rewritten, by another app or a save of its own, the page shows whatever is at its page number now. Drawing checks the file is still what it was when its pages were added, and says why it isn't drawn when it's not, while the tab's own pages draw.
#[test]
fn a_page_from_an_added_pdf_that_changed_isnt_drawn() {
    let own = document(1);
    let added = TempPdf::new("added.pdf", &pages(&[Page::new(text_lines(&["Added page as it was"]))]));
    let was = recto_platform::file_stamp(&added.0).unwrap();
    // Rewritten since, longer, in place.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&added.0, pages(&[Page::new(text_lines(&["Something else entirely, at the same page number"]))])).unwrap();
    let events = Arc::new(Events::default());
    let engine = Engine::new(EngineConfig::default(), events);
    engine.qa().system_takes_only_when_told();
    engine.set_viewport(view(0.0));
    let map = PageMap {
        files: vec![own.0.clone(), added.0.clone()],
        slots: Some(vec![(1, 0), (0, 0)]),
        own: None,
        turns: None,
        expected: vec![None, Some(was)],
        follows: None,
    };
    engine.activate(1, 2, 0, map, &[], None, recto_reader::layout::Spread::Single);
    engine.set_viewport(view(0.0));
    let deadline = Instant::now() + HANG;
    while engine.note().is_none() && Instant::now() < deadline {
        pump(&engine, Duration::from_millis(200));
    }
    assert!(
        engine.note().is_some_and(|note| note.contains("changed or moved since it was added")),
        "{:?}",
        engine.note()
    );
    // With the file as it was, it draws.
    let fresh = TempPdf::new("added2.pdf", &pages(&[Page::new(text_lines(&["Added page as it was"]))]));
    let stamp = recto_platform::file_stamp(&fresh.0).unwrap();
    let engine = Engine::new(EngineConfig::default(), Arc::new(Events::default()));
    engine.qa().system_takes_only_when_told();
    engine.set_viewport(view(0.0));
    engine.activate(
        1,
        2,
        0,
        PageMap {
            files: vec![own.0.clone(), fresh.0.clone()],
            slots: Some(vec![(1, 0), (0, 0)]),
            own: None,
            turns: None,
            expected: vec![None, Some(stamp)],
            follows: None,
        },
        &[],
        None,
        recto_reader::layout::Spread::Single,
    );
    engine.set_viewport(view(0.0));
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    assert_eq!(engine.note(), None);
    assert!(engine.report().0["tiles"]["attached"].as_u64().unwrap() >= 1);
}

/// Failure (the QA pass before 0.1.1): a tab whose unsaved edits were held when its file was replaced kept showing the earlier version's drawn tiles
/// until a scroll happened to ask for a page, and drew the new file's pages under the held list's numbers, with their text selectable. Withheld: every
/// tile of it goes at once, nothing more of its own file is drawn or read for the selection, each page says why and the view settles; shown again,
/// it draws, at the place it was.
#[test]
fn a_tabs_own_pages_withheld_are_neither_drawn_nor_selectable_and_come_back_when_shown_again() {
    let file = TempPdf::new(
        "held.pdf",
        &pages(&[Page::new(text_lines(&["Alpha beta gamma delta"])), Page::new(text_lines(&["Second page"]))]),
    );
    let (engine, _events) = started(&file, 2);
    let (x, y, fit) = settled_on_page(&engine, 0);
    assert!(
        engine.report().0["tiles"]["attached"].as_u64().unwrap() >= 1,
        "drawn first: {}",
        engine.report().0
    );
    engine.points().withhold_own_pages(1, true);
    let ops = pump(&engine, HANG);
    assert!(settles(&engine), "a withheld page is as it'll be: {}", engine.report().0);
    let report = engine.report().0;
    assert_eq!(report["pages_withheld"], true, "{report}");
    assert_eq!(report["tiles"]["attached"], 0, "no tile of it shows: {report}");
    assert_eq!(report["tiles"]["kept"], 0, "nor is any kept: {report}");
    assert!(!ops.iter().any(|op| matches!(op, Op::Attach { .. })), "nothing new goes on a page: {ops:?}");
    assert!(
        engine.note().is_some_and(|note| note.contains("unsaved edits don't fit")),
        "the page says why: {:?}",
        engine.note()
    );
    // The person's double-click on a word of it takes nothing: its text isn't read.
    let mut ops = engine.selection().press(x + 74.0 * fit, y + (792.0 - 720.0 - 4.0) * fit, 2, false);
    ops.extend(engine.selection().release());
    engine.applied();
    ops.extend(pump(&engine, HANG));
    assert!(
        !engine.selection().has_any(),
        "nothing selectable on a withheld page: {}",
        engine.report().0["selection"]
    );
    assert!(highlight_on(&ops, 0).is_none_or(|rects| rects.is_empty()), "{ops:?}");
    // Shown again: its pages draw, at the place it was.
    engine.points().withhold_own_pages(1, false);
    pump(&engine, HANG);
    assert!(settles(&engine), "{}", engine.report().0);
    let report = engine.report().0;
    assert_eq!(report["pages_withheld"], false, "{report}");
    assert!(report["tiles"]["attached"].as_u64().unwrap() >= 1, "drawn again: {report}");
    assert_eq!(engine.note(), None);
}

/// Failure (review F2 of `build/shorter-file-pages`): links jobs went around the drawing thread's one check, so a tab whose own pages are withheld would
/// still offer the links of the file there now over its empty pages, and nothing held it. Withheld, the link under the pointer is none, asked as often
/// as it likes; shown again, the same point is the link.
#[test]
fn a_withheld_tab_offers_no_links() {
    let file = TempPdf::new("linked.pdf", &recto_testpdf::linked_document());
    let (engine, _events) = started(&file, 12);
    let (x, y, fit) = settled_on_page(&engine, 0);
    // The first link on page 1, in points from its top left.
    let (link_x, link_y) = (x + 100.0 * fit, y + 120.0 * fit);
    // Asked as the pointer asks, over and over, for a bounded time: a page's links come a moment after they're first asked for.
    let asked = |engine: &Engine, within: Duration| {
        let deadline = Instant::now() + within;
        loop {
            let hit = engine.links().at(link_x, link_y);
            if hit.is_some() || Instant::now() >= deadline {
                return hit;
            }
            pump(engine, Duration::from_millis(10));
            std::thread::sleep(Duration::from_millis(10)); // ratchet: poll
        }
    };
    assert!(asked(&engine, HANG).is_some(), "the link is there first");
    engine.points().withhold_own_pages(1, true);
    pump(&engine, HANG);
    // Asked once, its job answered (the only job left once it's settled), and asked again: none.
    let jobs = |engine: &Engine| engine.report().0["counts"]["jobs"].as_u64().unwrap();
    let before = jobs(&engine);
    assert!(engine.links().at(link_x, link_y).is_none(), "not held yet");
    let deadline = Instant::now() + HANG;
    while jobs(&engine) == before && Instant::now() < deadline {
        pump(&engine, Duration::from_millis(10));
        std::thread::sleep(Duration::from_millis(5)); // ratchet: poll
    }
    assert!(jobs(&engine) > before, "the links were asked for: {}", engine.report().0);
    assert!(engine.links().at(link_x, link_y).is_none(), "no link of the file over a withheld page");
    assert!(settles(&engine), "and asking doesn't keep it busy: {}", engine.report().0);
    engine.points().withhold_own_pages(1, false);
    pump(&engine, HANG);
    assert!(asked(&engine, HANG).is_some(), "shown again, the link is there");
}

/// Failure (review of `build/shorter-file-pages`): a copy on its way when a tab's own pages became withheld was dropped with the selection and said
/// nothing, so the person waited for a copy that never came. It's told as stopped, in the words a file changing has, and nothing of it is given.
#[test]
fn a_copy_on_its_way_when_pages_are_withheld_says_it_stopped() {
    let file = TempPdf::new("copying.pdf", &pages(&[Page::new(text_lines(&["First"])), Page::new(text_lines(&["Second"]))]));
    let (engine, _events) = started(&file, 2);
    settled_on_page(&engine, 0);
    engine.selection().select_all();
    pump(&engine, HANG);
    assert!(engine.selection().has_any());
    engine.selection().copy(false);
    engine.points().withhold_own_pages(1, true);
    pump(&engine, HANG);
    assert!(!engine.selection().has_any(), "nothing selected on withheld pages");
    assert!(engine.selection().take_copied().is_none(), "nothing of it given");
    assert!(
        engine.selection().notice().is_some_and(|notice| notice.text.contains("copy stopped")),
        "{:?}",
        engine.selection().notice()
    );
}

/// Failure: a snapshot box dragged from one page across the break onto the next reads the pointer in the next page's coordinates, so the box jumps to near the top of the pressed page, or comes out with the wrong size. The point must be taken onto the pressed page and held to its edge.
#[test]
fn a_snapshot_box_dragged_across_a_page_break_stays_on_its_page() {
    use recto_reader::snapshot::{SnapshotTool, Taken};
    let file = document(2);
    let (engine, _events) = started(&file, 2);
    settled_on_page(&engine, 0);
    let (press_x, press_y) = engine.points().document_point(0, 100.0, 700.0).unwrap();
    let (drag_x, drag_y) = engine.points().document_point(1, 300.0, 50.0).unwrap();
    assert_eq!(
        engine.points().on_page(drag_x, drag_y).map(|(point, _)| point.page),
        Some(1),
        "the drag really is over the next page"
    );
    let mut tool = SnapshotTool::default();
    tool.set_on(true);
    let (pressed, size) = engine.points().on_page(press_x, press_y).unwrap();
    tool.press(pressed, size);
    let point = engine.points().on_given_page(tool.pressed_page().unwrap(), drag_x, drag_y).unwrap();
    assert!(point.y > size.1, "past the pressed page's bottom: {point:?}");
    tool.drag(point);
    let Taken::Box { page, rect } = tool.release() else { panic!("a box") };
    assert_eq!(page, 0);
    assert!(
        (rect.y - 700.0).abs() < 0.5 && (rect.y + rect.height - size.1).abs() < 0.5,
        "from the press down to the page's edge: {rect:?}"
    );
    assert!((rect.x - 100.0).abs() < 0.5 && (rect.width - 200.0).abs() < 0.5, "{rect:?}");
}

/// A tab's pages, all of its one file's.
fn tab_map(file: &TempPdf) -> PageMap {
    PageMap {
        files: vec![file.0.clone()],
        slots: None,
        own: None,
        turns: None,
        expected: Vec::new(),
        follows: None,
    }
}

/// **Input to first frame, a tab switch to a tab not drawn yet, measured** (R3.6; since 2026-11-15 no tab left is drawn for a sleep file, so nothing
/// else is owed pages as the switch comes). Tab 1 is drawn, and at once a third tab, never shown, is switched to: from that call to the first frame the
/// host applies with something on every page in view (`last_wake.first_frame_us`, the page view's own reckoning), and to sharp. A real worker, started for
/// the new tab's file as a switch to a file not open does: what a wake with nothing in memory costs. Not a check: it asserts nothing about time, and runs
/// only when asked, on a release build:
///
/// `tools/sysguard/heavy.sh cargo nextest run --release --locked -p recto-reader -p recto-render-service --run-ignored only --no-capture -E 'test(=tab_switch_input_to_first_frame)'`
///
/// (`-p recto-render-service` so the worker it runs is built from the same tree.) Seven runs, each on a fresh page view, printed sorted, with the load.
#[test]
#[ignore = "a measurement, run on a release build when asked"]
fn tab_switch_input_to_first_frame() {
    let (first, third) = (document(40), document(3));
    let mut first_frames = Vec::new();
    let mut sharp = Vec::new();
    for _ in 0..7 {
        let (engine, _events) = started(&first, 40);
        pump(&engine, HANG);
        assert!(settles(&engine), "{}", engine.report().0);
        let began = Instant::now();
        engine.waking().note_wake(3, began);
        engine.activate(3, 3, 0, tab_map(&third), &[1], None, recto_reader::layout::Spread::Single);
        engine.set_viewport(view(0.0));
        let deadline = Instant::now() + HANG;
        let wake = loop {
            // As the host does: what it was given is applied, and it says so, which is when the page view looks at how the wake is going.
            engine.drain();
            engine.applied();
            let wake = engine.report().0["last_wake"].clone();
            if wake["tab"] == 3 && !wake["sharp_us"].is_null() || Instant::now() >= deadline {
                break wake;
            }
            engine.wait_settled(Duration::from_millis(1));
        };
        let micros = |key: &str| wake[key].as_u64().unwrap_or_else(|| panic!("{key} in {wake}")) as f64 / 1000.0;
        first_frames.push(micros("first_frame_us"));
        sharp.push(micros("sharp_us"));
        engine.shut_down();
    }
    first_frames.sort_by(f64::total_cmp);
    sharp.sort_by(f64::total_cmp);
    let load = std::process::Command::new("uptime")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default();
    println!("tab switch, input to first frame (ms, sorted): {first_frames:.1?}");
    println!("tab switch, input to sharp (ms, sorted): {sharp:.1?}");
    println!("load: {load}");
}

/// A real protected file of one page, "Locked page 1", that opens only with `password`.
#[allow(clippy::disallowed_methods)] // A test fixture built with lopdf's eager writer, which alone encrypts; never over a user's file.
fn locked(password: &str) -> TempPdf {
    use lopdf::encryption::{EncryptionState, EncryptionVersion, Permissions};
    let mut document = lopdf::Document::load_mem(&pages(&[Page::new(text_lines(&["Locked page 1"]))])).unwrap();
    document.trailer.set(
        "ID",
        lopdf::Object::Array(vec![
            lopdf::Object::string_literal("0123456789abcdef"),
            lopdf::Object::string_literal("0123456789abcdef"),
        ]),
    );
    let encryption = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &document,
        owner_password: "owner",
        user_password: password,
        key_length: 128,
        permissions: Permissions::all(),
    })
    .unwrap();
    document.encrypt(&encryption).unwrap();
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    TempPdf::new("locked.pdf", &bytes)
}

/// Failure (review round 1 of the measured faults, S1): the page view's workers open every file with whatever password the keyring holds for it, an
/// added PDF's too. A file lopdf opens with no password but PDFium asks one for (a crafted `/Encrypt` seen through an update chain) can be added to a
/// plain document, as the loader that adds pages finds no password needed; once the person has typed its password for its own tab, the plain document's
/// pages from it were drawn with that password, put in its sleep file, and shown to an agent looking at it. A password is for the tab it was typed for:
/// the protected file's own tab draws with it, and the same file as a page added to another tab is a page issue and draws nothing, whichever tab's
/// asked first (a worker for the file is shared by path), and with no password held at all.
#[test]
fn a_password_draws_its_own_tabs_file_and_never_a_page_added_from_it() {
    let protected = locked("right");
    let plain = document(1);
    let keys = Arc::new(recto_reader::engine::Keyring::default());
    let identity = recto_platform::secret::open_file_identity(&std::fs::File::open(&protected.0).unwrap()).unwrap();
    keys.set(identity, Arc::new(recto_platform::Password::new("right").unwrap()));
    let added = PageMap {
        files: vec![plain.0.clone(), protected.0.clone()],
        slots: Some(vec![(1, 0), (0, 0)]),
        own: None,
        turns: None,
        expected: vec![None, recto_platform::file_stamp(&protected.0).ok()],
        follows: None,
    };
    // With no password held, the added page is the same page issue: its document isn't asked for a password, nor its own pages left undrawn.
    for (keys, own_tab_first) in [(Some(&keys), true), (Some(&keys), false), (None, false)] {
        let engine = Engine::new(
            EngineConfig {
                keys: keys.cloned(),
                ..EngineConfig::default()
            },
            Arc::new(Events::default()),
        );
        engine.qa().system_takes_only_when_told();
        engine.set_viewport(view(0.0));
        if own_tab_first {
            engine.activate(1, 1, 0, tab_map(&protected), &[], None, recto_reader::layout::Spread::Single);
            engine.set_viewport(view(0.0));
            pump(&engine, HANG);
            assert!(settles(&engine), "{}", engine.report().0);
            assert_eq!(engine.note(), None, "its own tab draws with its password");
            assert!(engine.report().0["tiles"]["attached"].as_u64().unwrap() >= 1, "{}", engine.report().0);
        }
        engine.activate(2, 2, 0, added.clone(), &[1], None, recto_reader::layout::Spread::Single);
        engine.set_viewport(view(0.0));
        let deadline = Instant::now() + HANG;
        while engine.note().is_none() && Instant::now() < deadline {
            pump(&engine, Duration::from_millis(200));
        }
        assert!(
            engine.note().is_some_and(|note| note.contains("comes from a PDF that needs a password")),
            "a page added from it isn't drawn with the password (own tab first: {own_tab_first}, a password held: {}): {:?}; {}",
            keys.is_some(),
            engine.note(),
            engine.report().0
        );
        assert!(engine.take_keyless().is_empty(), "nobody's asked for its password for the plain document");
        pump(&engine, HANG);
        assert!(settles(&engine), "{}", engine.report().0);
        assert!(own_page_drew(&engine), "and the plain document's own page draws: {}", engine.report().0);
        engine.shut_down();
    }
}

/// Brings the plain document's own page, its second, into view beside the added one and says whether anything was drawn: the added page draws nothing.
fn own_page_drew(engine: &Engine) -> bool {
    let height = engine.report().0["document_height"].as_f64().expect("laid out");
    engine.set_viewport(view(height / 2.0 - 450.0));
    pump(engine, HANG);
    assert!(settles(engine), "{}", engine.report().0);
    let report = engine.report().0;
    report["visible_pages"] == serde_json::json!([1, 2]) && report["tiles"]["attached"].as_u64().is_some_and(|attached| attached >= 1)
}

/// Failure this guards against: `keyed` goes by the opened file's identity and a job's own file by its path, so a hard link or a symlink to the protected
/// file, used as the path a page was added from, could have been taken for a file of its own that needs no password. It's refused like the file itself:
/// its renderer finds the key by identity, and the path isn't the tab's own. The own tab is drawn first, so the key's held and in use.
#[test]
fn a_link_to_a_protected_file_added_to_another_document_is_refused_too() {
    let protected = locked("right");
    let plain = document(1);
    let keys = Arc::new(recto_reader::engine::Keyring::default());
    let identity = recto_platform::secret::open_file_identity(&std::fs::File::open(&protected.0).unwrap()).unwrap();
    keys.set(identity, Arc::new(recto_platform::Password::new("right").unwrap()));
    let hard = protected.0.with_file_name("hard-link.pdf");
    let soft = protected.0.with_file_name("symlink.pdf");
    std::fs::hard_link(&protected.0, &hard).unwrap();
    std::os::unix::fs::symlink(&protected.0, &soft).unwrap();
    for link in [&hard, &soft] {
        let engine = Engine::new(
            EngineConfig {
                keys: Some(Arc::clone(&keys)),
                ..EngineConfig::default()
            },
            Arc::new(Events::default()),
        );
        engine.qa().system_takes_only_when_told();
        engine.set_viewport(view(0.0));
        engine.activate(1, 1, 0, tab_map(&protected), &[], None, recto_reader::layout::Spread::Single);
        engine.set_viewport(view(0.0));
        pump(&engine, HANG);
        assert!(settles(&engine), "{}", engine.report().0);
        assert_eq!(engine.note(), None, "its own tab draws with its password");
        let added = PageMap {
            files: vec![plain.0.clone(), link.clone()],
            slots: Some(vec![(1, 0), (0, 0)]),
            own: None,
            turns: None,
            expected: vec![None, recto_platform::file_stamp(link).ok()],
            follows: None,
        };
        engine.activate(2, 2, 0, added, &[1], None, recto_reader::layout::Spread::Single);
        engine.set_viewport(view(0.0));
        let deadline = Instant::now() + HANG;
        while engine.note().is_none() && Instant::now() < deadline {
            pump(&engine, Duration::from_millis(200));
        }
        assert!(
            engine.note().is_some_and(|note| note.contains("comes from a PDF that needs a password")),
            "a page added through {link:?} isn't drawn with the password: {:?}; {}",
            engine.note(),
            engine.report().0
        );
        assert!(engine.take_keyless().is_empty(), "nobody's asked for its password for the plain document");
        engine.shut_down();
    }
}
