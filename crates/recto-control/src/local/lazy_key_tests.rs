//! `run_here` takes the Find key only for a command that uses the index.

use super::run_here;
use crate::log::ActivityLog;
use crate::state::StatePaths;
use recto_agent::commands;
use recto_agent::{Command, TabRef};
use recto_testpdf::TempDir;

/// Failure: every `recto local` and `recto session` command loads the Find key, which reads or makes `find.key` (or calls the Keychain), even an
/// `open` that never looks at an index. A test state folder makes the file when the key is first taken, so its absence says no key was loaded. A command
/// that does use the index (`index status` on an open file) takes it.
#[test]
fn a_command_that_never_uses_the_index_loads_no_key() {
    let dir = TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-lazy-key-");
    let paths = StatePaths::overridden(&dir.join("state")).unwrap();
    paths.prepare().unwrap();
    crate::levels::store(&paths, recto_agent::Level::Full).unwrap();
    let pdf = dir.join("mine.pdf");
    std::fs::write(&pdf, recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&["words"]))])).unwrap();
    let mut session = recto_session::Session::new(recto_agent::DrawableLoader);
    let mut log = ActivityLog::new(&paths);
    let key_file = paths.root.join("find.key");

    run_here(&mut session, &paths, &mut log, &Command::from(commands::tabs::Open { path: pdf, page: None })).unwrap();
    assert!(!key_file.exists(), "an open took the key");

    run_here(
        &mut session,
        &paths,
        &mut log,
        &Command::from(commands::text::IndexStatus { tab: TabRef::Active }),
    )
    .unwrap();
    assert!(key_file.exists(), "an index status is a use of the index, and takes the key");
}
