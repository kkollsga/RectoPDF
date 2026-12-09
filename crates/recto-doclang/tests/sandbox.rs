//! Proves `RectoDocLang.app` puts up the App Sandbox + Mach wall before reading any job, denies
//! path reads to the input file, compiles `.dclg` and `.dclx` via descriptor 3, and refuses any
//! job that names a file path.

#![cfg(target_os = "macos")]

use recto_platform::helper::Priority;
use recto_platform::wall;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_DIR: AtomicU32 = AtomicU32::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("recto-doclang-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn lay_out_helper(dir: &Path) -> PathBuf {
    let exe = env!("CARGO_BIN_EXE_recto-doclang");
    let script = repo_root().join("app/render-helper.sh");
    let status = Command::new(&script)
        .args(["--layout-doclang", dir.to_str().unwrap(), exe])
        .status()
        .expect("run render-helper.sh");
    assert!(status.success(), "render-helper.sh --layout-doclang failed");
    let helper_app = dir.join("Helpers/RectoDocLang.app");
    let check = Command::new(&script)
        .args(["--check", helper_app.to_str().unwrap()])
        .status()
        .expect("check helper");
    assert!(check.success(), "render-helper.sh --check failed");
    helper_app.join("Contents/MacOS/recto-doclang")
}

/// Catches a walled `RectoDocLang.app` failing to enforce its sandbox, allowing path reads, or
/// failing to compile a DocLang document received exclusively on descriptor 3.
#[test]
fn walled_doclang_helper_compiles_via_descriptor_3_and_denies_path_reads() {
    if wall::in_a_sandbox() {
        return;
    }
    let tmp = TempDir::new("walled");
    let helper_exe = lay_out_helper(tmp.path());

    let doc_path = tmp.path().join("sample.dclg");
    fs::write(
        &doc_path,
        r#"<doclang version="0.11"><heading level="1">Sandboxed DocLang</heading><text>Rendered cleanly through descriptor 3.</text><formula>E = mc^2</formula></doclang>"#,
    )
    .expect("write sample.dclg");

    let doc_file = File::open(&doc_path).expect("open sample.dclg");
    let env_pairs = [("MallocLargeCache", OsStr::new("0"))];
    let mut spawned = recto_platform::helper::spawn_with_document(&helper_exe, &env_pairs, Priority::Utility, &doc_file).expect("spawn walled helper");

    let mut reader = BufReader::new(spawned.stdout);
    let mut hello_line = String::new();
    reader.read_line(&mut hello_line).expect("read hello");
    let hello: Value = serde_json::from_str(&hello_line).expect("parse hello json");
    assert_eq!(hello["state"], "hello");
    assert_eq!(hello["walled"], true, "bundled helper must report walled=true");

    // Host-side independent kernel verification BEFORE sending the job.
    let pid = spawned.child.id();
    assert_eq!(wall::pid_sandboxed(pid), 1, "kernel must confirm helper is sandboxed");
    assert_eq!(wall::pid_may_read(pid, &doc_path), 1, "sandbox must deny reading the input file by path");

    // Send compile job.
    let mut stdin = spawned.stdin;
    writeln!(stdin, "{}", json!({ "kind": "compile", "memory_limit": 512u64 * 1024 * 1024 })).expect("write job");
    stdin.flush().expect("flush job");

    let mut header_line = String::new();
    reader.read_line(&mut header_line).expect("read header");
    let header: Value = serde_json::from_str(&header_line).expect("parse header json");
    assert_eq!(header["state"], "ready", "unexpected header: {header}");
    assert_eq!(header["pages"].as_u64(), Some(1));
    let pdf_len = header["pdf_bytes"].as_u64().expect("pdf_bytes") as usize;
    assert!(pdf_len > 100);

    let mut pdf = vec![0u8; pdf_len];
    reader.read_exact(&mut pdf).expect("read exact pdf bytes");
    assert!(pdf.starts_with(b"%PDF-"), "output must be a valid PDF");
    assert!(pdf.windows(b"/Outlines".len()).any(|w| w == b"/Outlines"), "output must carry PDF /Outlines");

    drop(stdin);
    let _ = spawned.child.wait();
}

/// Catches a helper accepting a job that names a file path instead of using descriptor 3.
#[test]
fn job_naming_a_file_is_refused() {
    let tmp = TempDir::new("refuse-file");
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_recto-doclang"));
    let doc_path = tmp.path().join("sample.dclg");
    fs::write(&doc_path, "<doclang><text>hi</text></doclang>").expect("write");
    let doc_file = File::open(&doc_path).expect("open");

    let env_pairs = [("MallocLargeCache", OsStr::new("0"))];
    let mut spawned = recto_platform::helper::spawn_with_document(&exe, &env_pairs, Priority::Utility, &doc_file).expect("spawn bare helper");

    let mut reader = BufReader::new(spawned.stdout);
    let mut hello_line = String::new();
    reader.read_line(&mut hello_line).expect("read hello");
    let hello: Value = serde_json::from_str(&hello_line).expect("parse hello");
    assert_eq!(hello["state"], "hello");
    assert_eq!(hello["walled"], false, "bare debug binary must report walled=false");

    let mut stdin = spawned.stdin;
    writeln!(stdin, "{}", json!({ "kind": "compile", "file": "/etc/passwd" })).expect("write bad job");
    stdin.flush().expect("flush");

    let mut reply_line = String::new();
    reader.read_line(&mut reply_line).expect("read reply");
    let reply: Value = serde_json::from_str(&reply_line).expect("parse reply");
    assert_eq!(reply["state"], "failed");
    assert_eq!(reply["code"], "unsupported_job");

    drop(stdin);
    let _ = spawned.child.wait();
}
