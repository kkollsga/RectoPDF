//! Nothing writes the provenance ledger now, and a load deletes its two files (simple removal S2a): a save through the windowless host or `recto local` leaves
//! `removal/` as it was, a ledger that has begun is never rewritten, and the record store's load unlinks what an earlier build left.

use crate::host::{Host as _, SessionHost};
use crate::record_store::{Flavor, Loaded, RecordStore};
use crate::removal_store::pending_fixture::{Kind, seed};
use crate::state::StatePaths;
use recto_agent::commands::{editing, saving, tabs};
use recto_agent::{Actor, Command, DrawableLoader, Level, TabRef};
use recto_testpdf::TempDir;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

fn folder() -> TempDir {
    TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-old-ledger-")
}

fn one_page() -> Vec<u8> {
    recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&["words"]))])
}

fn state(dir: &Path) -> StatePaths {
    let paths = StatePaths::overridden(&dir.join("state")).unwrap();
    paths.prepare().unwrap();
    crate::levels::store(&paths, Level::Full).unwrap();
    paths
}

/// Failure: the windowless host's save (`recto serve`, `recto session`) still notes its steps in the provenance ledger, so a state folder that never had one grows
/// a `removal/` folder, and with it a file nothing reads and nothing deletes. A rotate and a Save on a fresh state, at Full, leaves no `removal/` at all.
#[test]
fn a_save_through_the_windowless_host_leaves_no_removal_folder() {
    let dir = folder();
    let paths = state(&dir);
    let file = dir.join("doc.pdf");
    std::fs::write(&file, one_page()).unwrap();
    let host = SessionHost::serving(&paths);
    let run = |command: Command| {
        host.run(Actor::Agent(Level::Full), &command, &mut Vec::new())
            .unwrap_or_else(|e| panic!("{}", e.message))
    };
    run(tabs::Open {
        path: file.clone(),
        page: None,
    }
    .into());
    run(editing::PageRotate {
        tab: TabRef::default(),
        pages: "1".into(),
        degrees: 90,
    }
    .into());
    run(saving::Save {
        tab: TabRef::default(),
        out: None,
        replace: false,
    }
    .into());
    assert!(paths.root.join("backups.noindex").exists(), "the save went through and made its backup");
    assert!(!paths.root.join("removal").exists(), "a save notes nothing in a ledger");
}

/// Failure: `recto local`'s save still notes its steps in a ledger that has begun, which is a write by a route that ought to write nothing. With
/// `removal/ledger.v1` holding a header and no entries (a ledger that has begun; a header cut short never began, and a writer leaves it alone), a Save As
/// through [`crate::local::run_here`] leaves it exactly as it was and writes no `ledger.gap`.
#[test]
fn a_save_as_through_local_leaves_a_ledger_that_has_begun_as_it_was() {
    let dir = folder();
    let paths = state(&dir);
    let file = dir.join("doc.pdf");
    std::fs::write(&file, one_page()).unwrap();
    let removal = paths.root.join("removal");
    // As the ledger made them: the folder and the file the owner's alone, which is what a writer of the ledger insists on before it writes.
    std::fs::create_dir_all(&removal).unwrap();
    std::fs::set_permissions(&removal, std::fs::Permissions::from_mode(0o700)).unwrap();
    let begun = recto_core::removal::encode_header(1_000);
    std::fs::write(removal.join("ledger.v1"), begun.as_slice()).unwrap();
    std::fs::set_permissions(removal.join("ledger.v1"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut session = recto_session::Session::new(DrawableLoader);
    let mut log = crate::log::ActivityLog::new(&paths);
    let out = dir.join("copy.pdf");
    for command in [
        Command::from(tabs::Open {
            path: file.clone(),
            page: None,
        }),
        Command::from(saving::Save {
            tab: TabRef::Active,
            out: Some(out.clone()),
            replace: false,
        }),
    ] {
        crate::local::run_here(&mut session, &paths, &mut log, &command).unwrap_or_else(|e| panic!("{}", e.message));
    }
    assert!(out.exists(), "the Save As went through");
    assert_eq!(std::fs::read(removal.join("ledger.v1")).unwrap(), begun, "the ledger is as it was");
    assert!(!removal.join("ledger.gap").exists(), "no gap is written");
}

/// Both ledger files, a note of another kind and an outside file, as an earlier build left them: `removal/` is the owner's alone, as the ledger made it.
fn left_by_an_earlier_build(paths: &StatePaths) -> PathBuf {
    let folder = paths.root.join("removal");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["ledger.v1", "ledger.gap", "other"] {
        std::fs::write(folder.join(name), name).unwrap();
    }
    folder
}

/// Failure: a state folder an earlier build wrote the ledger in keeps it for good (a file of paths nothing reads and nothing deletes, which the privacy
/// statement no longer lists), or the delete takes more than the two names (the unfinished removal's note, or the folder itself, which S9's note write
/// meets). A load of either flavor leaves neither ledger file, `removal/other` byte for byte, and `removal/`.
#[test]
fn a_load_deletes_the_ledgers_two_files_and_nothing_else() {
    for flavor in [Flavor::App, Flavor::Windowless] {
        let dir = folder();
        let paths = state(&dir);
        let folder = left_by_an_earlier_build(&paths);
        let outside = dir.join("elsewhere.txt");
        std::fs::write(&outside, b"mine").unwrap();
        RecordStore::open(&paths, flavor).load();
        assert!(
            !folder.join("ledger.v1").exists() && !folder.join("ledger.gap").exists(),
            "{flavor:?}: the ledger's files are gone"
        );
        assert_eq!(std::fs::read(folder.join("other")).unwrap(), b"other", "{flavor:?}: another name is as it was");
        assert!(folder.is_dir(), "{flavor:?}: the folder stays");
        assert_eq!(std::fs::read(&outside).unwrap(), b"mine");
    }
}

/// Failure: the delete follows a link at the ledger's name and removes what it points at (a person's file outside the state folder), or fails to remove the
/// link itself. With `ledger.v1` a link to `elsewhere.txt`, the link goes and the file is intact.
#[test]
fn a_link_at_the_ledgers_name_is_unlinked_and_never_followed() {
    let dir = folder();
    let paths = state(&dir);
    let folder = left_by_an_earlier_build(&paths);
    let outside = dir.join("elsewhere.txt");
    std::fs::write(&outside, b"mine").unwrap();
    std::fs::remove_file(folder.join("ledger.v1")).unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("ledger.v1")).unwrap();
    RecordStore::open(&paths, Flavor::App).load();
    assert!(std::fs::symlink_metadata(folder.join("ledger.v1")).is_err(), "the link is gone");
    assert_eq!(std::fs::read(&outside).unwrap(), b"mine", "what it pointed at is intact");
}

/// Failure: the delete treats a folder at the ledger's name as a ledger and removes the folder and what is in it (a recursive delete as a fallback). With
/// `ledger.v1` a folder holding a file, the load leaves it whole.
#[test]
fn a_folder_at_the_ledgers_name_is_left_whole() {
    let dir = folder();
    let paths = state(&dir);
    let folder = left_by_an_earlier_build(&paths);
    std::fs::remove_file(folder.join("ledger.v1")).unwrap();
    std::fs::create_dir(folder.join("ledger.v1")).unwrap();
    std::fs::write(folder.join("ledger.v1").join("inside"), b"kept").unwrap();
    RecordStore::open(&paths, Flavor::App).load();
    assert_eq!(std::fs::read(folder.join("ledger.v1").join("inside")).unwrap(), b"kept");
    assert!(!folder.join("ledger.gap").exists(), "the other name, a plain file, still goes");
}

/// Failure: the delete runs before the gate has looked, so while an unfinished removal's record is there (something is purging the state folder) the launch
/// changes a name in `removal/`. With the record there, the load is withheld and both ledger files are still where they were.
#[test]
fn a_load_withheld_by_an_unfinished_removal_deletes_nothing() {
    let dir = folder();
    let paths = state(&dir);
    seed(&paths.root, Kind::Pending);
    let folder = left_by_an_earlier_build(&paths);
    let loaded = RecordStore::open(&paths, Flavor::App).load();
    assert!(matches!(loaded, Loaded::Withheld(_)), "the gate withholds the load");
    assert!(folder.join("ledger.v1").exists() && folder.join("ledger.gap").exists(), "nothing was touched");
}

/// Failure: the delete follows a link at `removal/` itself and unlinks `ledger.v1` and `ledger.gap` in whatever folder it leads to. With `removal` a link to an
/// outside folder holding both names, `remove` leaves both there.
#[test]
fn a_link_at_the_removal_folder_is_not_followed() {
    let dir = folder();
    let paths = state(&dir);
    let outside = dir.join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    for name in ["ledger.v1", "ledger.gap"] {
        std::fs::write(outside.join(name), name).unwrap();
    }
    std::os::unix::fs::symlink(&outside, paths.root.join("removal")).unwrap();
    // The gate withholds a load past a link at the name, so the delete is called itself, as a load whose gate had passed would.
    super::remove(&paths.root);
    for name in ["ledger.v1", "ledger.gap"] {
        assert_eq!(std::fs::read(outside.join(name)).unwrap(), name.as_bytes(), "{name} outside is intact");
    }
}
