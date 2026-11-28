//! The UI thread never calls the Keychain (rule 3; the security review's ask on the Find text's design, 2026-11-15), shown on a real main thread: a test's own runs on a thread the harness made, so the probe is a program of its own.

/// Failure: the indexer takes the Find key on the process's main thread, the app's UI thread, where the Keychain is one call that may block; or it never takes it at all, from any thread; or the probe leaves its state folder behind in the temp folder on every run. On the main thread it answers no key and doesn't reach the loader; from another thread it reaches it and has the key.
#[test]
fn the_main_thread_never_reaches_the_keys_loader() {
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_recto-main-thread-probe"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the probe runs");
    let folder = std::env::temp_dir().join(format!("recto-main-thread-probe-{}", child.id()));
    let out = child.wait_with_output().expect("the probe ends");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "main=true main_got=false main_took=null other_got=true other_took=\"memory\""
    );
    assert!(!folder.exists(), "the probe left its state folder in the temp folder, one more for every run");
}
