//! **A start or an open the Mac had no descriptors or memory for, for a moment.** `EMFILE`, `ENFILE`, `EAGAIN` and `ENOMEM` from opening the file, and those or `ENOSPC` from the shared memory a renderer needs (`shm_open`, `ftruncate`, `mmap`), say nothing of the file: the Mac was out of something and will have it again. They are [`RenderFailure::OutOfResources`], which [`RenderFailure::is_busy`] counts, so whoever asked asks again by the rule it has for a busy Mac, and the document isn't failed. Any other error stays [`RenderFailure::Unavailable`].

use super::RenderFailure;
use super::busy::MAX_BUSY;
use recto_platform::isolate::SharedMemory;
use std::io;
use std::sync::atomic::{AtomicU8, Ordering};

/// macOS's errno values, named here so this crate takes no dependency for them (the app only runs there).
#[cfg(target_os = "macos")]
mod errno {
    pub const ENOMEM: i32 = 12;
    pub const ENFILE: i32 = 23;
    pub const EMFILE: i32 = 24;
    pub const ENOSPC: i32 = 28;
    pub const EAGAIN: i32 = 35;
}

/// Whether `error` is the Mac being out of descriptors or memory. `enospc` is for the shared memory's errors only: for a file's open it says the disk is full, which isn't this.
#[cfg(target_os = "macos")]
fn is_out_of_resources(error: &io::Error, enospc: bool) -> bool {
    match error.raw_os_error() {
        Some(code) => code == errno::EMFILE || code == errno::ENFILE || code == errno::EAGAIN || code == errno::ENOMEM || (enospc && code == errno::ENOSPC),
        None => false,
    }
}

#[cfg(not(target_os = "macos"))]
fn is_out_of_resources(_error: &io::Error, _enospc: bool) -> bool {
    false
}

/// What a failed open of the document's file is: out of resources for a moment, or `Unavailable`. Says the errno, and nothing of the path.
pub(super) fn of_open(error: &io::Error) -> RenderFailure {
    of(error, false, "open")
}

/// What a failed creation of the renderer's shared memory is.
pub(super) fn of_shared_memory(error: &io::Error) -> RenderFailure {
    of(error, true, "shared memory")
}

fn of(error: &io::Error, enospc: bool, step: &str) -> RenderFailure {
    if !is_out_of_resources(error, enospc) {
        return RenderFailure::Unavailable;
    }
    match hit() {
        // Only the first of a run is said.
        1 => eprintln!("recto-render-service: out of resources at {step}, errno {}", error.raw_os_error().unwrap_or(0)),
        n if n >= MAX_BUSY => return RenderFailure::Unavailable,
        _ => {}
    }
    RenderFailure::OutOfResources
}

/// Out-of-resources answers in a row, process-wide, since the last renderer whose shared memory was had. The failure comes before any renderer exists, so nothing of a document can count it.
static IN_A_ROW: AtomicU8 = AtomicU8::new(0);

/// Counts a hit (saturating) and says how many there are in a row now.
fn hit() -> u8 {
    // One atomic step, so no increment is lost between threads; `try_update` can't fail with a closure that always answers.
    IN_A_ROW
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_add(1)))
        .map_or(u8::MAX, |before| before.saturating_add(1))
}

/// A renderer's shared memory was had: a run of hits ends.
fn worked() {
    IN_A_ROW.store(0, Ordering::Relaxed);
}

/// How many times in a row the Mac has been out of descriptors or memory for a renderer's open or shared memory, for QA (`budget render`). From [`MAX_BUSY`] in a row the answer is `Unavailable`, the failure it is after all, until something works.
pub fn out_of_resources_in_a_row() -> u8 {
    IN_A_ROW.load(Ordering::Relaxed)
}

thread_local! {
    static FAIL_OPEN: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
    static FAIL_SHARED_MEMORY: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

/// Test seam: the next open of a document's file on this thread fails with this errno, once.
#[cfg(any(test, feature = "test-seams"))]
pub fn fail_next_open_with(errno: i32) {
    FAIL_OPEN.with(|cell| cell.set(errno));
}

/// Test seam: the next creation of a renderer's shared memory on this thread fails with this errno, once.
#[cfg(any(test, feature = "test-seams"))]
pub fn fail_next_shared_memory_with(errno: i32) {
    FAIL_SHARED_MEMORY.with(|cell| cell.set(errno));
}

/// Opens the document's file through the wall: what the open said, as the failure it is. The test seam makes the open itself fail with an errno, so the same mapping runs.
pub(super) fn open_document(path: &std::path::Path) -> Result<std::fs::File, RenderFailure> {
    use recto_platform::document_file::{self, Refused};
    let opened = match injected(&FAIL_OPEN) {
        Some(error) => Err(Refused::Open(error)),
        None => document_file::open(path),
    };
    let file = opened.map_err(|refused| match refused {
        Refused::Look(error) | Refused::Open(error) if error.kind() == io::ErrorKind::NotFound => RenderFailure::NotFound,
        Refused::NotADocument => RenderFailure::NotPdf,
        Refused::Look(error) | Refused::Open(error) => of_open(&error),
    })?;
    if let Some(pdf_file) = crate::doclang::open_cached_pdf(path, &file).map_err(|err| {
        use crate::doclang::DocLangError;
        match err {
            DocLangError::StartRefused => RenderFailure::StartRefused,
            DocLangError::HelperMissing
            | DocLangError::NotSandboxed
            | DocLangError::InsideAnotherSandbox
            | DocLangError::WallsFailed
            | DocLangError::Unconfirmed
            | DocLangError::TimedOut
            | DocLangError::OverMemory => RenderFailure::Unavailable,
            _ => RenderFailure::NotPdf,
        }
    })? {
        return Ok(pdf_file);
    }
    // Not a success of the run: the renderer needs its shared memory too, and that is where a run ends ([`create_shared_memory`]).
    Ok(file)
}

/// The renderer's shared memory, or why it couldn't be had. The test seam makes the creation itself fail with an errno, so the same mapping runs.
pub(crate) fn create_shared_memory(len: usize) -> Result<SharedMemory, RenderFailure> {
    let made = match injected(&FAIL_SHARED_MEMORY) {
        Some(error) => Err(error),
        None => SharedMemory::create(len),
    };
    let memory = made.map_err(|error| of_shared_memory(&error))?;
    worked();
    Ok(memory)
}

/// The error a seam asks for, once.
fn injected(_seam: &'static std::thread::LocalKey<std::cell::Cell<i32>>) -> Option<io::Error> {
    #[cfg(any(test, feature = "test-seams"))]
    {
        let code = _seam.with(|cell| cell.replace(0));
        if code != 0 {
            return Some(io::Error::from_raw_os_error(code));
        }
    }
    None
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::host::{DocRenderer, Policy, ServiceConfig};
    use std::os::fd::AsFd;
    use std::path::Path;

    const EACCES: i32 = 13;

    /// The run count is process-wide, so tests that count it take turns.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn config() -> ServiceConfig {
        ServiceConfig {
            worker_exe: "x".into(),
            pdfium_lib: "y".into(),
            heavy_slot: Default::default(),
            extra_env: Vec::new(),
            replace_args: None,
        }
    }

    /// Failure: an open that ran out of descriptors failed the whole document ("The page renderer couldn't be started") for a Mac that was only short for a moment. It's `OutOfResources`, which counts as busy, and an error that is about the file (a refusal) stays `Unavailable` and is not busy.
    #[test]
    fn running_out_of_descriptors_is_busy_and_a_refusal_is_not() {
        let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for errno in [errno::EMFILE, errno::ENFILE, errno::EAGAIN, errno::ENOMEM] {
            worked();
            fail_next_open_with(errno);
            let failure = DocRenderer::open_file(Path::new("/dev/null/anything")).unwrap_err();
            assert_eq!(failure, RenderFailure::OutOfResources, "errno {errno}");
            assert!(failure.is_busy());
        }
        // A disk that is full is not this for a file's open.
        fail_next_open_with(errno::ENOSPC);
        assert_eq!(DocRenderer::open_file(Path::new("/dev/null/anything")).unwrap_err(), RenderFailure::Unavailable);
        fail_next_open_with(EACCES);
        let failure = DocRenderer::open_file(Path::new("/dev/null/anything")).unwrap_err();
        assert_eq!(failure, RenderFailure::Unavailable);
        assert!(!failure.is_busy());
    }

    /// Failure: the shared memory a renderer needs not being had (`shm_open`, `ftruncate` or `mmap` out of descriptors, memory or space) failed the document for good. It's `OutOfResources`; a refusal is `Unavailable`.
    #[test]
    fn shared_memory_out_of_space_is_busy_and_a_refusal_is_not() {
        let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let file = std::fs::File::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        let attempt = |errno: i32| {
            fail_next_shared_memory_with(errno);
            DocRenderer::with_file(file.try_clone().unwrap(), Path::new("/dev/null"), None, config(), Policy::default()).err()
        };
        for errno in [errno::EMFILE, errno::ENFILE, errno::EAGAIN, errno::ENOMEM, errno::ENOSPC] {
            worked();
            assert_eq!(attempt(errno), Some(RenderFailure::OutOfResources), "errno {errno}");
        }
        let failure = attempt(EACCES).unwrap();
        assert_eq!(failure, RenderFailure::Unavailable);
        assert!(!failure.is_busy());
    }

    /// Failure: an out-of-resources that goes on (our own descriptors leaked) was held and asked again for ever with no word, every page blank all session. From `MAX_BUSY` in a row it's `Unavailable`, which the person is told, and a success between them starts the count again.
    #[test]
    fn a_run_of_out_of_resources_ends_as_unavailable_and_a_success_starts_it_again() {
        let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        worked();
        let file = std::fs::File::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        let asked = || {
            fail_next_shared_memory_with(errno::EMFILE);
            DocRenderer::with_file(file.try_clone().unwrap(), Path::new("/dev/null"), None, config(), Policy::default()).err()
        };
        for _ in 1..MAX_BUSY {
            assert_eq!(asked(), Some(RenderFailure::OutOfResources));
        }
        assert_eq!(asked(), Some(RenderFailure::Unavailable), "the run's last allowed answer");
        assert_eq!(asked(), Some(RenderFailure::Unavailable), "and it stays so");
        assert_eq!(out_of_resources_in_a_row(), MAX_BUSY.saturating_add(1));
        // A shared memory that works ends the run.
        assert!(create_shared_memory(4096).is_ok());
        assert_eq!(out_of_resources_in_a_row(), 0);
        assert_eq!(asked(), Some(RenderFailure::OutOfResources), "a new run starts from one");
        assert_eq!(out_of_resources_in_a_row(), 1);
    }

    /// Failure: an open that works followed by a shared memory that doesn't (our own descriptors leaked, one below the limit) reset the count at the open, so it never passed one and the page was held with no word for ever. The run is of the whole renderer: `MAX_BUSY` of these in a row end as `Unavailable`.
    #[test]
    fn an_open_that_works_doesnt_end_a_run_of_shared_memory_failures() {
        let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = std::env::temp_dir().join(format!("recto-oor-{}", std::process::id()));
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        worked();
        let mut last = None;
        for _ in 0..MAX_BUSY {
            let file = DocRenderer::open_file(&path).unwrap();
            fail_next_shared_memory_with(errno::EMFILE);
            last = DocRenderer::with_file(file, &path, None, config(), Policy::default()).err();
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(last, Some(RenderFailure::Unavailable));
    }

    /// Failure: the megabytes of shared memory a page's strips are drawn into (`draw_whole_page`, for a file, a print or a snapshot) not being had for a moment came out as `Unavailable`, which the reader counts as the whole file failing. It's `OutOfResources` (busy), through the same count as a renderer's own memory; a refusal stays `Unavailable`, and a run of them ends at `MAX_BUSY`.
    #[test]
    fn a_strip_surface_out_of_memory_is_busy_and_a_refusal_is_not() {
        let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        use crate::{OutputCaps, draw_whole_page_sized};
        let file = std::fs::File::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        let attempt = |errno: i32| {
            worked();
            let mut doc = DocRenderer::with_file(file.try_clone().unwrap(), Path::new("/dev/null"), None, config(), Policy::default()).unwrap();
            fail_next_shared_memory_with(errno);
            draw_whole_page_sized(&mut doc, 0, (612.0, 792.0), 1.0, 0, &OutputCaps::default(), &mut None, |_| Ok(())).err()
        };
        for errno in [errno::EMFILE, errno::ENFILE, errno::EAGAIN, errno::ENOMEM, errno::ENOSPC] {
            let failure = attempt(errno);
            assert_eq!(failure, Some(RenderFailure::OutOfResources), "errno {errno}");
            assert!(failure.unwrap().is_busy());
        }
        let failure = attempt(EACCES).unwrap();
        assert_eq!(failure, RenderFailure::Unavailable);
        assert!(!failure.is_busy());
        // The run bound counts these too: MAX_BUSY in a row, with nothing had between, end as Unavailable.
        worked();
        let mut doc = DocRenderer::with_file(file.try_clone().unwrap(), Path::new("/dev/null"), None, config(), Policy::default()).unwrap();
        let mut last = None;
        for _ in 0..MAX_BUSY {
            fail_next_shared_memory_with(errno::ENOMEM);
            last = draw_whole_page_sized(&mut doc, 0, (612.0, 792.0), 1.0, 0, &OutputCaps::default(), &mut None, |_| Ok(())).err();
        }
        assert_eq!(last, Some(RenderFailure::Unavailable));
    }
}
