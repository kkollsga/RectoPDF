//! `recto-doclang`: compiles one DocLang (`.dclg`/`.dclx`) document into a vector PDF, and exits.
//!
//! **The document comes on descriptor 3** (`recto_platform::helper::inherited_document`), opened
//! read-only by the host; no job names a file path. Laid out as `Helpers/RectoDocLang.app` it puts
//! up the App Sandbox + Mach wall before reading any job (and in release builds always must).
//!
//! Protocol on stdin/stdout:
//! 1. Helper prints `{"state":"hello","walled":<bool>}\n` and flushes.
//! 2. Host verifies walls from outside, then writes one JSON line: `{"kind":"compile","memory_limit":<u64>}\n`.
//! 3. Helper compiles descriptor 3 and writes either:
//!    - `{"state":"ready","pages":N,"pdf_bytes":L,"formulas":F,"fallbacks":B,"archive":bool,"elapsed_ms":M,"helper_peak_bytes":P}\n`
//!      followed immediately by `L` raw PDF bytes, or
//!    - `{"state":"refused","code":"...","helper_peak_bytes":P}\n` / `{"state":"failed","code":"..."}\n`.

use recto_doclang::archive::ArchiveError;
use recto_doclang::xml::XmlError;
use recto_doclang::{CompileError, Limits, compile_bytes};
use recto_platform::helper;
use recto_platform::helper_app::{doclang_walls_required, exit};
use recto_platform::wall;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MAX_JOB_BYTES: u64 = 64 * 1024;
const SELF_WATCH_EVERY: Duration = Duration::from_millis(50);
const EXIT_OVER_LIMIT: i32 = 3;

fn read_job() -> Option<Value> {
    let mut line = String::new();
    std::io::stdin().lock().take(MAX_JOB_BYTES).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

fn say_json(val: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{val}");
    let _ = out.flush();
}

fn failed(code: &str) {
    say_json(&json!({ "state": "failed", "code": code }));
}

fn peak() -> Option<u64> {
    recto_platform::isolate::process_memory(std::process::id()).map(|m| m.peak_footprint_bytes)
}

fn error_code(err: &CompileError) -> &'static str {
    match err {
        CompileError::Archive(ArchiveError::InputTooLarge | ArchiveError::EntryTooLarge | ArchiveError::TotalTooLarge) => "too_large",
        CompileError::Archive(ArchiveError::ZipBomb) => "zip_bomb",
        CompileError::Archive(ArchiveError::TooManyEntries) => "too_many_entries",
        CompileError::Archive(ArchiveError::UnsafePath | ArchiveError::SymlinkEntry) => "unsafe_archive",
        CompileError::Archive(ArchiveError::MissingDocumentXml | ArchiveError::NotDocLang | ArchiveError::BadArchive(_) | ArchiveError::InvalidUtf8) => {
            "not_doclang"
        }
        CompileError::Xml(XmlError::TooLarge | XmlError::TooDeep | XmlError::TooManyElements) => "too_complex",
        CompileError::Xml(XmlError::Malformed | XmlError::NotDocLangRoot) => "not_doclang",
        CompileError::TypstCompile(_) => "layout_failed",
        CompileError::PdfExport(_) => "pdf_export_failed",
        CompileError::PdfTooLarge => "too_large",
    }
}

fn put_up_walls() -> bool {
    if !doclang_walls_required(std::env::current_exe().ok().as_deref(), recto_platform::RELEASE_BUILD) {
        return false;
    }
    recto_platform::isolate::harden_this_process();
    match wall::put_up() {
        Ok(_) => true,
        Err(wall::NoWall::NotSandboxed) => recto_platform::leave::leave_now(exit::NO_WALL),
        Err(wall::NoWall::NothingToDrop) => recto_platform::leave::leave_now(exit::NO_RIGHTS_TO_DROP),
        Err(wall::NoWall::LaunchdReachable) => recto_platform::leave::leave_now(exit::LAUNCHD_REACHABLE),
    }
}

fn main() {
    // Debug-only standalone CLI convenience (`--cli <in> <out>`), never permitted in release or walled builds.
    #[cfg(debug_assertions)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.len() == 3 && args[0] == "--cli" && !doclang_walls_required(std::env::current_exe().ok().as_deref(), false) {
            run_debug_cli(&args[1], &args[2]);
            return;
        }
    }

    let walled = put_up_walls();
    say_json(&json!({ "state": "hello", "walled": walled }));

    let Some(job) = read_job() else {
        return failed("bad_job");
    };
    if job["kind"].as_str() != Some("compile") || job.get("file").is_some() {
        return failed("unsupported_job");
    }

    // Watch stdin EOF so the helper exits immediately if the host dies or cancels.
    let stdin_ok = std::thread::Builder::new()
        .name("doclang-stdin".into())
        .spawn(|| {
            let mut sink = [0u8; 64];
            while std::io::stdin().lock().read(&mut sink).is_ok_and(|n| n > 0) {}
            recto_platform::leave::leave_now(0);
        })
        .is_ok();

    let (_stop_tx, stop_rx) = mpsc::channel::<()>();
    let mem_ok = job["memory_limit"].as_u64().is_none_or(|limit| {
        std::thread::Builder::new()
            .name("doclang-watch".into())
            .spawn(move || {
                loop {
                    if recto_platform::footprint_bytes().is_some_and(|b| b > limit) {
                        recto_platform::leave::leave_now(EXIT_OVER_LIMIT);
                    }
                    if stop_rx.recv_timeout(SELF_WATCH_EVERY).is_ok() {
                        break;
                    }
                }
            })
            .is_ok()
    });
    if !(stdin_ok && mem_ok) {
        return failed("no_watch");
    }

    let Ok(mut doc_file) = helper::inherited_document() else {
        return say_json(&json!({ "state": "refused", "code": "no_document" }));
    };

    let started = Instant::now();
    let limits = Limits::default();
    let mut input = Vec::new();
    let cap = (limits.max_input_bytes as u64).saturating_add(1);
    if (&mut doc_file).take(cap).read_to_end(&mut input).is_err() {
        return say_json(&json!({ "state": "refused", "code": "read_failed", "helper_peak_bytes": peak() }));
    }
    drop(doc_file);

    match compile_bytes(&input, &limits) {
        Ok(res) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let header = json!({
                "state": "ready",
                "pages": res.pages,
                "pdf_bytes": res.pdf.len(),
                "formulas": res.formula_count,
                "fallbacks": res.formula_fallbacks,
                "archive": res.is_archive,
                "elapsed_ms": elapsed_ms,
                "helper_peak_bytes": peak(),
            });
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{header}").is_ok() && out.write_all(&res.pdf).is_ok() {
                let _ = out.flush();
            }
        }
        Err(err) => {
            say_json(&json!({
                "state": "refused",
                "code": error_code(&err),
                "helper_peak_bytes": peak(),
            }));
        }
    }
    recto_platform::leave::leave_now(0);
}

#[cfg(debug_assertions)]
fn run_debug_cli(in_path: &str, out_path: &str) {
    let t0 = Instant::now();
    let input = match std::fs::read(in_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("read failed: {e}");
            std::process::exit(1);
        }
    };
    match compile_bytes(&input, &Limits::default()) {
        Ok(res) => {
            if let Err(e) = std::fs::write(out_path, &res.pdf) {
                eprintln!("write failed: {e}");
                std::process::exit(1);
            }
            println!(
                "ok: pages={} pdf_bytes={} formulas={} fallbacks={} archive={} elapsed_ms={:.1}",
                res.pages,
                res.pdf.len(),
                res.formula_count,
                res.formula_fallbacks,
                res.is_archive,
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
        Err(e) => {
            eprintln!("compile failed: {e}");
            std::process::exit(1);
        }
    }
}
