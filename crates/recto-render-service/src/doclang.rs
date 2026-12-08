//! Walled DocLang compiler runner (`Helpers/RectoDocLang.app`) and versioned PDF cache.
//!
//! Runs `recto-doclang` exclusively inside its sandboxed helper app, passing the `.dclg`/`.dclx`
//! file on descriptor 3 with `MallocLargeCache=0` and verifying from outside (`pid_sandboxed` and
//! `pid_may_read == denied`) before writing the job. The helper exits immediately after streaming
//! the compiled PDF, leaving 0 bytes and 0 threads at rest.

use recto_core::doclang::{cache_key, looks_like_doclang_head};
use recto_platform::helper::{Priority, spawn_with_document};
use recto_platform::helper_app::{DOCLANG_APP, DOCLANG_EXE, doclang_helper};
use recto_platform::{document_file, open_file_stamp};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// Hard memory limit enforced from outside on the walled `recto-doclang` helper.
pub const MEMORY_LIMIT: u64 = 512 * 1024 * 1024;
/// Maximum compiled PDF bytes accepted from the helper.
pub const MAX_PDF_BYTES: usize = 128 * 1024 * 1024;
/// Maximum bytes in a single JSON protocol line from the helper.
const MAX_LINE_BYTES: usize = 64 * 1024;
/// Maximum time allowed for one DocLang compilation job.
const COMPILE_DEADLINE: Duration = Duration::from_secs(60);
/// Maximum time allowed for the helper to say hello.
const HELLO_DEADLINE: Duration = Duration::from_secs(20);
/// Poll interval for memory & deadline watching while a job runs.
const WATCH_EVERY: Duration = Duration::from_millis(25);
/// Bounded cache size on disk (oldest entries evicted first).
pub const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// Bounded cache file count on disk.
pub const MAX_CACHE_FILES: usize = 256;
/// Maximum age of cached DocLang PDFs on disk (30 days).
pub const MAX_CACHE_AGE: Duration = Duration::from_secs(30 * 86_400);
/// Exit code used by `recto-doclang`'s self-watch when memory exceeds `memory_limit`.
#[cfg(unix)]
const EXIT_OVER_LIMIT: i32 = 3;
/// Reader thread stack size.
const READER_STACK: usize = 256 * 1024;

static CACHE_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

/// Typed refusal reason returned by the walled `recto-doclang` helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocLangRefusal {
    TooLarge,
    ZipBomb,
    TooManyEntries,
    UnsafeArchive,
    TooComplex,
    NotDocLang,
    Failed,
}

impl DocLangRefusal {
    fn from_wire(raw: &str) -> Self {
        match raw {
            "too_large" => Self::TooLarge,
            "zip_bomb" => Self::ZipBomb,
            "too_many_entries" => Self::TooManyEntries,
            "unsafe_archive" => Self::UnsafeArchive,
            "too_complex" => Self::TooComplex,
            "not_doclang" => Self::NotDocLang,
            _ => Self::Failed,
        }
    }
}

/// Why a DocLang document could not be compiled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocLangError {
    HelperMissing,
    NotSandboxed,
    InsideAnotherSandbox,
    WallsFailed,
    StartRefused,
    Unconfirmed,
    Refused(DocLangRefusal),
    TimedOut,
    OverMemory,
    BadAnswer,
    Changed,
    Io,
}

impl DocLangError {
    /// Whether this failure represents a limit/complexity cap (mapped to `OpenError::TooComplex`).
    #[must_use]
    pub fn is_too_complex(self) -> bool {
        matches!(
            self,
            Self::OverMemory
                | Self::TimedOut
                | Self::Refused(
                    DocLangRefusal::TooLarge
                        | DocLangRefusal::ZipBomb
                        | DocLangRefusal::TooManyEntries
                        | DocLangRefusal::UnsafeArchive
                        | DocLangRefusal::TooComplex
                )
        )
    }

    /// Plain-English summary for diagnostic messages.
    #[must_use]
    pub fn detail(self) -> &'static str {
        match self {
            Self::HelperMissing => "DocLang helper is missing",
            Self::NotSandboxed => "DocLang helper is not sandboxed",
            Self::InsideAnotherSandbox => "DocLang helper cannot start inside another sandbox",
            Self::WallsFailed => "DocLang helper could not drop privileges",
            Self::StartRefused => "macOS refused to start the DocLang helper",
            Self::Unconfirmed => "DocLang helper sandbox could not be confirmed",
            Self::Refused(DocLangRefusal::TooLarge) => "file exceeds size limit",
            Self::Refused(DocLangRefusal::ZipBomb) => "archive exceeds inflation limit",
            Self::Refused(DocLangRefusal::TooManyEntries) => "archive has too many entries",
            Self::Refused(DocLangRefusal::UnsafeArchive) => "archive contains unsafe paths or links",
            Self::Refused(DocLangRefusal::TooComplex) => "document exceeds complexity limits",
            Self::Refused(DocLangRefusal::NotDocLang) => "not a DocLang document",
            Self::Refused(DocLangRefusal::Failed) => "compilation failed",
            Self::TimedOut => "compilation timed out",
            Self::OverMemory => "compilation exceeded memory limit",
            Self::BadAnswer => "helper returned an invalid answer",
            Self::Changed => "file changed during compilation",
            Self::Io => "I/O error",
        }
    }
}

/// Configures the cache directory (typically `~/Library/Caches/RectoPDF/doclang.noindex` or `<state_dir>/doclang.noindex`).
pub fn set_cache_dir(dir: PathBuf) {
    let _ = swap_cache_dir(Some(dir));
}

/// Replaces the configured cache directory, returning the previous value (for RAII restoration in tests).
pub fn swap_cache_dir(dir: Option<PathBuf>) -> Option<PathBuf> {
    let lock = CACHE_DIR.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        std::mem::replace(&mut *guard, dir)
    } else {
        None
    }
}

/// Active cache directory for compiled DocLang PDFs.
#[must_use]
pub fn cache_dir() -> PathBuf {
    if let Some(lock) = CACHE_DIR.get()
        && let Ok(guard) = lock.lock()
        && let Some(dir) = guard.as_ref()
    {
        return dir.clone();
    }
    if let Some(state) = std::env::var_os("RECTO_STATE_DIR")
        && !state.is_empty()
    {
        return PathBuf::from(state).join("doclang.noindex");
    }
    if let Some(home) = recto_platform::local::real_home() {
        return home.join("Library").join("Caches").join("RectoPDF").join("doclang.noindex");
    }
    std::env::temp_dir().join(format!("recto-doclang-{}.noindex", std::process::id()))
}

/// Removes all cached DocLang PDFs in the active cache directory.
pub fn clear_cache() {
    let dir = cache_dir();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Removes the cached DocLang PDF for `path`'s current file version, if present.
pub fn clear_file(path: &Path) {
    let Ok(stamp) = recto_platform::file_stamp(path) else {
        return;
    };
    let target = cache_dir().join(format!("{}.pdf", cache_key(stamp)));
    let _ = fs::remove_file(target);
}

/// Finds the installed walled `RectoDocLang.app` executable. Never returns an unwalled bare binary.
pub fn find_helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let dir = exe.parent()?;

    // 1. Shipped app layout: `RectoPDF.app/Contents/MacOS/<exe>` -> `../Helpers/RectoDocLang.app/...`
    if let Some(bundled) = doclang_helper(dir)
        && bundled.is_file()
    {
        return Some(bundled);
    }

    // 2. Development & test builds only: `target/Helpers/RectoDocLang.app/...` (2 or 3 levels up from target/debug/deps).
    #[cfg(debug_assertions)]
    {
        if let Some(over) = std::env::var_os("RECTO_DOCLANG_HELPER") {
            let p = PathBuf::from(over);
            if p.is_file() {
                return Some(p);
            }
        }
        let rel = Path::new("Helpers")
            .join(DOCLANG_APP)
            .join("Contents/MacOS")
            .join(format!("{DOCLANG_EXE}{}", std::env::consts::EXE_SUFFIX));
        for anc in dir.ancestors().take(4) {
            let candidate = anc.join(&rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Peeks up to 256 bytes from `opened` (restoring offset 0) and returns `Ok(Some(pdf_file))` if
/// `path` is a DocLang document, or `Ok(None)` immediately if it is a PDF or other format.
pub fn open_cached_pdf(path: &Path, opened: &File) -> Result<Option<File>, DocLangError> {
    let mut head = [0u8; 256];
    let n = peek_head(opened, &mut head).map_err(|_| DocLangError::Io)?;
    if !looks_like_doclang_head(&head[..n], path) {
        return Ok(None);
    }
    let (_, pdf_file) = ensure_compiled(path, opened)?;
    Ok(Some(pdf_file))
}

/// If `path` is a DocLang file, compiles (or reuses the cache for) its backing vector PDF and
/// returns the cached PDF's path. Returns `Ok(None)` immediately on any PDF file.
pub fn cached_pdf_path(path: &Path) -> Result<Option<PathBuf>, DocLangError> {
    let file = match document_file::open_regular(path) {
        Ok(f) => f,
        Err(_) => return Ok(None),
    };
    let mut head = [0u8; 256];
    let n = peek_head(&file, &mut head).map_err(|_| DocLangError::Io)?;
    if !looks_like_doclang_head(&head[..n], path) {
        return Ok(None);
    }
    ensure_compiled(path, &file).map(|(p, _)| Some(p))
}

fn peek_head(file: &File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut clone = file.try_clone()?;
    clone.seek(SeekFrom::Start(0))?;
    let mut total = 0;
    while total < buf.len() {
        match clone.read(&mut buf[total..])? {
            0 => break,
            n => total += n,
        }
    }
    clone.seek(SeekFrom::Start(0))?;
    Ok(total)
}

fn ensure_compiled(path: &Path, doc_file: &File) -> Result<(PathBuf, File), DocLangError> {
    let stamp = open_file_stamp(doc_file).map_err(|_| DocLangError::Io)?;
    let key = cache_key(stamp);
    let dir = cache_dir();
    let target = dir.join(format!("{key}.pdf"));

    // Fast cache hit: regular non-symlink file starting with `%PDF-`, returned as an open handle directly.
    if let Some(hit) = open_valid_cached_pdf(&target) {
        return Ok((target, hit));
    }

    // Rewind descriptor 3 before passing to helper.
    let mut for_helper = doc_file.try_clone().map_err(|_| DocLangError::Io)?;
    for_helper.seek(SeekFrom::Start(0)).map_err(|_| DocLangError::Io)?;

    let pdf_bytes = run_walled_helper(path, &for_helper)?;

    // Confirm file did not change on disk during compilation.
    let stamp_after = open_file_stamp(&for_helper).map_err(|_| DocLangError::Io)?;
    if stamp_after != stamp {
        return Err(DocLangError::Changed);
    }

    write_cache_atomic(&dir, &target, &pdf_bytes)?;
    // Open handle BEFORE eviction so concurrent/immediate eviction cannot race with the returned File.
    let opened = open_valid_cached_pdf(&target).ok_or(DocLangError::Io)?;
    evict_cache(&dir);
    Ok((target, opened))
}

fn open_valid_cached_pdf(path: &Path) -> Option<File> {
    let mut f = document_file::open_regular(path).ok()?;
    let meta = f.metadata().ok()?;
    if meta.len() < 8 {
        return None;
    }
    let mut magic = [0u8; 5];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"%PDF-" {
        return None;
    }
    f.seek(SeekFrom::Start(0)).ok()?;
    Some(f)
}

/// Ensures the DocLang cache directory exists with private permissions (`0700`) and is excluded from Time Machine backups.
pub fn ensure_cache_dir(dir: &Path) -> std::io::Result<()> {
    recto_platform::local::ensure_private_dir(dir)?;
    let _ = recto_platform::local::exclude_from_backups(dir);
    Ok(())
}

fn write_cache_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), DocLangError> {
    ensure_cache_dir(dir).map_err(|_| DocLangError::Io)?;
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    // Use `.tmp` extension (not `.pdf`) so `evict_cache` never touches in-flight temporary files.
    let tmp = dir.join(format!(".tmp-{}-{seq}.tmp", std::process::id()));
    {
        let mut f = recto_platform::local::open_private_for_writing(&tmp, true).map_err(|_| DocLangError::Io)?;
        f.write_all(bytes).map_err(|_| DocLangError::Io)?;
        f.flush().map_err(|_| DocLangError::Io)?;
    }
    if fs::rename(&tmp, target).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(DocLangError::Io);
    }
    Ok(())
}

fn evict_cache(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let now = std::time::SystemTime::now();
    let mut items: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("pdf") {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&p)
            && meta.file_type().is_file()
        {
            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            if now.duration_since(mtime).is_ok_and(|age| age > MAX_CACHE_AGE) {
                let _ = fs::remove_file(&p);
                continue;
            }
            total = total.saturating_add(meta.len());
            items.push((p, meta.len(), mtime));
        }
    }
    if total <= MAX_CACHE_BYTES && items.len() <= MAX_CACHE_FILES {
        return;
    }
    items.sort_by_key(|(_, _, t)| *t);
    let mut remaining = items.len();
    for (p, len, _) in items {
        if total <= MAX_CACHE_BYTES && remaining <= MAX_CACHE_FILES {
            break;
        }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(len);
            remaining = remaining.saturating_sub(1);
        }
    }
}

enum HelperMsg {
    Hello(Value),
    Result(Result<Vec<u8>, DocLangError>),
}

fn run_walled_helper(path: &Path, doc_file: &File) -> Result<Vec<u8>, DocLangError> {
    let helper_exe = find_helper().ok_or(DocLangError::HelperMissing)?;
    let env_pairs = [("MallocLargeCache", OsStr::new("0"))];
    let mut spawned = spawn_with_document(&helper_exe, &env_pairs, Priority::Utility, doc_file).map_err(|err| {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            DocLangError::StartRefused
        } else {
            DocLangError::Io
        }
    })?;

    let pid = spawned.child.id();
    let stdout = spawned.stdout;
    let mut stdin = spawned.stdin;
    let (tx, rx) = mpsc::sync_channel::<HelperMsg>(2);

    let reader = std::thread::Builder::new()
        .name("recto-doclang-out".into())
        .stack_size(READER_STACK)
        .spawn(move || {
            let mut br = BufReader::new(stdout);
            let Some(hello_line) = read_bounded_line(&mut br, MAX_LINE_BYTES) else {
                let _ = tx.send(HelperMsg::Result(Err(DocLangError::Unconfirmed)));
                return;
            };
            let Ok(hello) = serde_json::from_slice::<Value>(&hello_line) else {
                let _ = tx.send(HelperMsg::Result(Err(DocLangError::Unconfirmed)));
                return;
            };
            if tx.send(HelperMsg::Hello(hello)).is_err() {
                return;
            }
            let Some(header_line) = read_bounded_line(&mut br, MAX_LINE_BYTES) else {
                let _ = tx.send(HelperMsg::Result(Err(DocLangError::BadAnswer)));
                return;
            };
            let Ok(header) = serde_json::from_slice::<Value>(&header_line) else {
                let _ = tx.send(HelperMsg::Result(Err(DocLangError::BadAnswer)));
                return;
            };
            match header["state"].as_str() {
                Some("ready") => {
                    let Some(len) = header["pdf_bytes"].as_u64().and_then(|n| usize::try_from(n).ok()) else {
                        let _ = tx.send(HelperMsg::Result(Err(DocLangError::BadAnswer)));
                        return;
                    };
                    if !(8..=MAX_PDF_BYTES).contains(&len) {
                        let _ = tx.send(HelperMsg::Result(Err(DocLangError::BadAnswer)));
                        return;
                    }
                    let mut pdf = vec![0u8; len];
                    if br.read_exact(&mut pdf).is_err() || !pdf.starts_with(b"%PDF-") {
                        let _ = tx.send(HelperMsg::Result(Err(DocLangError::BadAnswer)));
                        return;
                    }
                    let _ = tx.send(HelperMsg::Result(Ok(pdf)));
                }
                Some("refused") => {
                    let refusal = DocLangRefusal::from_wire(header["code"].as_str().unwrap_or(""));
                    let _ = tx.send(HelperMsg::Result(Err(DocLangError::Refused(refusal))));
                }
                _ => {
                    let _ = tx.send(HelperMsg::Result(Err(DocLangError::BadAnswer)));
                }
            }
        })
        .map_err(|_| DocLangError::Io)?;

    // 1. Wait for hello within HELLO_DEADLINE.
    let hello = match rx.recv_timeout(HELLO_DEADLINE) {
        Ok(HelperMsg::Hello(v)) => v,
        Ok(HelperMsg::Result(Err(e))) => {
            let exit_err = finish_helper(&mut spawned.child, stdin, reader);
            return Err(exit_err.unwrap_or(e));
        }
        _ => {
            let _ = spawned.child.kill();
            let exit_err = finish_helper(&mut spawned.child, stdin, reader);
            return Err(exit_err.unwrap_or(DocLangError::Unconfirmed));
        }
    };

    // 2. Independent host-side sandbox & path-denial verification BEFORE sending the job.
    if !verify_walls(pid, path, &hello) {
        let _ = spawned.child.kill();
        let _ = finish_helper(&mut spawned.child, stdin, reader);
        return Err(if hello["walled"].as_bool() == Some(false) {
            DocLangError::NotSandboxed
        } else {
            DocLangError::Unconfirmed
        });
    }

    // 3. Send compile job.
    let job = json!({ "kind": "compile", "memory_limit": MEMORY_LIMIT });
    if writeln!(stdin, "{job}").is_err() || stdin.flush().is_err() {
        let _ = spawned.child.kill();
        let _ = finish_helper(&mut spawned.child, stdin, reader);
        return Err(DocLangError::Io);
    }

    // 4. Watch footprint and deadline until compilation completes.
    let deadline = Instant::now() + COMPILE_DEADLINE;
    let outcome = loop {
        if Instant::now() >= deadline {
            let _ = spawned.child.kill();
            break Err(DocLangError::TimedOut);
        }
        if let Some(mem) = recto_platform::isolate::process_memory(pid)
            && mem.footprint_bytes > MEMORY_LIMIT
        {
            let _ = spawned.child.kill();
            break Err(DocLangError::OverMemory);
        }
        match rx.recv_timeout(WATCH_EVERY) {
            Ok(HelperMsg::Result(res)) => break res,
            Ok(HelperMsg::Hello(_)) => {
                let _ = spawned.child.kill();
                break Err(DocLangError::BadAnswer);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err(DocLangError::BadAnswer),
        }
    };

    let exit_err = finish_helper(&mut spawned.child, stdin, reader);
    match outcome {
        Err(DocLangError::BadAnswer) if exit_err.is_some() => Err(exit_err.unwrap()),
        other => other,
    }
}

fn verify_walls(pid: u32, path: &Path, hello: &Value) -> bool {
    if hello["state"].as_str() != Some("hello") || hello["walled"].as_bool() != Some(true) {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        use recto_platform::wall;
        if wall::pid_sandboxed(pid) != 1 {
            return false;
        }
        if wall::pid_may_read(pid, path) != 1 {
            return false;
        }
        if let Ok(real) = path.canonicalize()
            && real != path
            && wall::pid_may_read(pid, &real) != 1
        {
            return false;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pid, path);
    }
    true
}

fn finish_helper(child: &mut recto_platform::helper::Helper, stdin: File, reader: std::thread::JoinHandle<()>) -> Option<DocLangError> {
    drop(stdin);
    let status = child.wait();
    let _ = reader.join();
    #[cfg(unix)]
    {
        use recto_platform::helper_app::exit;
        if let Ok(st) = status {
            if let Some(code) = st.code() {
                return match code {
                    exit::NO_WALL => Some(DocLangError::NotSandboxed),
                    exit::NO_RIGHTS_TO_DROP | exit::LAUNCHD_REACHABLE => Some(DocLangError::WallsFailed),
                    EXIT_OVER_LIMIT => Some(DocLangError::OverMemory),
                    _ => None,
                };
            }
            if recto_platform::wall::in_a_sandbox() {
                return Some(DocLangError::InsideAnotherSandbox);
            }
        }
    }
    let _ = status;
    None
}

fn read_bounded_line(br: &mut BufReader<File>, cap: usize) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut limited = br.take((cap as u64).saturating_add(1));
    let n = limited.read_until(b'\n', &mut line).ok()?;
    if n == 0 || line.len() > cap || !line.ends_with(b"\n") {
        return None;
    }
    Some(line)
}
