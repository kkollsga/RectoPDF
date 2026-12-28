//! The kept copy's temporary, in a temp state root: each test names the failure it catches.

use super::*;
use crate::state::StatePaths;
use recto_testpdf::TempDir;
use std::sync::Arc;

fn five_pages() -> Vec<u8> {
    let pages: Vec<recto_testpdf::Page> = (0..5)
        .map(|at| recto_testpdf::Page::new(recto_testpdf::text_lines(&[&format!("PAGEMARK{at}")])))
        .collect();
    recto_testpdf::pages(&pages)
}

/// Failure: a kill between the kept copy's write and its rename leaves up to 64 MiB of the pages a save took out, under a name nothing sweeps: outside the
/// 30-day prune for ever, and a removal refuses on it (an unplaced name is `Unknown`). The copy is written under the store's own temp name, which the launch
/// sweep (`remove_temp_files`) removes: a leftover made as a kill makes it is gone after the next load.
#[test]
fn a_kill_between_the_kept_copy_and_its_rename_leaves_a_temp_the_next_load_removes() {
    let dir = TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-kept-");
    let paths = StatePaths::overridden(&dir).unwrap();
    paths.prepare().unwrap();
    let store = Arc::new(RecordStore::open(&paths, Flavor::App));
    let file = dir.join("doc.pdf");
    std::fs::write(&file, five_pages()).unwrap();
    let target = FileStamp {
        size: 9,
        mtime_ns: 1,
        device: 1,
        inode: 2,
    };
    let folder = dir.join("session").join(JOURNALS);
    let aside = dir.join("aside");
    std::fs::create_dir(&aside).unwrap();
    // The copy is done and not yet renamed: what a kill there leaves is what is in the folder now, so it is set aside and put back after.
    hold::park::set(
        &store.root,
        "kept",
        Arc::new({
            let (folder, aside) = (folder.clone(), aside.clone());
            move || {
                for entry in std::fs::read_dir(&folder).unwrap().flatten() {
                    if entry.file_name().to_string_lossy().contains("tmp") {
                        std::fs::copy(entry.path(), aside.join(entry.file_name())).unwrap();
                    }
                }
            }
        }),
    );
    assert!(store.keep_pages_of(&file, target, &[1, 3]).is_some());
    hold::park::clear(&store.root);
    let leftovers: Vec<_> = std::fs::read_dir(&aside).unwrap().flatten().collect();
    assert_eq!(leftovers.len(), 1, "one temporary was there mid-copy");
    let name = leftovers[0].file_name();
    std::fs::copy(leftovers[0].path(), folder.join(&name)).unwrap();
    drop(store);
    let next = RecordStore::open(&paths, Flavor::App);
    let _ = next.load();
    assert!(!folder.join(&name).exists(), "the next launch's sweep removed {name:?}");
}

/// Failure: loading `Flavor::App` touches `Flavor::Windowless`'s managed dir, deletes a live unjournaled duplicate
/// during `session restore`, prunes despite a partially parsed (`lost_lines`) or `.not-merged` journal, or fails
/// to prune a genuine orphan once nothing references it.
#[test]
fn managed_package_pruning_preserves_cross_flavor_live_closed_and_variants_and_prunes_orphans() {
    let dir = TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-managed-prune-");
    let paths = StatePaths::overridden(&dir).unwrap();
    paths.prepare().unwrap();

    let app_managed = dir.join("managed-pages.noindex");
    let win_managed = dir.join("managed-pages-windowless.noindex");
    local::ensure_private_dir(&app_managed).unwrap();
    local::ensure_private_dir(&win_managed).unwrap();
    let doc_path = dir.join("doc.pdf");
    std::fs::write(&doc_path, five_pages()).unwrap();
    let doc_stamp = file_stamp(&doc_path).unwrap();

    let pkg_windowless_unjournaled = win_managed.join("managed-1111111111111111-1.keptpages");
    let pkg_live = app_managed.join("managed-2222222222222222-1.keptpages");
    let pkg_closed = app_managed.join("managed-3333333333333333-1.keptpages");
    let pkg_orphan = app_managed.join("managed-4444444444444444-1.keptpages");
    for p in [&pkg_windowless_unjournaled, &pkg_live, &pkg_closed, &pkg_orphan] {
        std::fs::write(p, five_pages()).unwrap();
    }
    let pkg_c_stamp = file_stamp(&pkg_closed).unwrap();

    // 1) Write a closed App journal referencing `pkg_closed`.
    let app_journals = dir.join("session").join(JOURNALS);
    local::ensure_private_dir(&app_journals).unwrap();
    let mut c_edits = recto_session::edit::PageEdits::new(5);
    recto_session::edit::multi::insert_managed_pdf(&mut c_edits, 0, &pkg_closed, 5, Some(pkg_c_stamp), false).unwrap();
    let w_header = record::JournalHeader::new(1, &doc_path, Some(doc_stamp), 5, 0);
    let c_jname = record::journal_file_name(Some(doc_stamp), &doc_path, Some(1));
    let c_closed = closed_journal_name(&c_jname).unwrap();
    let c_bytes = record::journal_start(&w_header, Some(&c_edits.to_record()));
    std::fs::write(app_journals.join(&c_closed), &c_bytes).unwrap();

    // 2) Load App with `pkg_live` returned lazily by `live_now` (simulating a concurrent in-flight duplicate/paste
    //    published AFTER load started and queried strictly AFTER `managed_dir` enumeration):
    //    `pkg_windowless_unjournaled`, `pkg_closed`, and `pkg_live` MUST survive; `pkg_orphan` MUST be pruned!
    let app_store = RecordStore::open(&paths, Flavor::App);
    let queried = std::sync::atomic::AtomicBool::new(false);
    let _ = app_store.load_with_live(|| {
        queried.store(true, std::sync::atomic::Ordering::SeqCst);
        vec!["managed-2222222222222222-1.keptpages".to_string()]
    });
    assert!(queried.load(std::sync::atomic::Ordering::SeqCst), "live_now callback must run during pruning");
    assert!(
        pkg_windowless_unjournaled.exists(),
        "windowless unjournaled package must be isolated from App load"
    );
    assert!(
        pkg_live.exists(),
        "live session/clipboard/in-flight managed package must survive session restore"
    );
    assert!(pkg_closed.exists(), "closed journal's managed package must survive App load");
    assert!(!pkg_orphan.exists(), "unreferenced orphan managed package must be pruned");

    // 3) ACTIVE journal with a torn final line (`lost_lines == false`, `good_bytes < length`) MUST fail closed
    //    via `scan_complete = false` carried from `load_journals`!
    let pkg_active_torn_guard = app_managed.join("managed-7777777777777777-1.keptpages");
    std::fs::write(&pkg_active_torn_guard, five_pages()).unwrap();
    let active_jname = record::journal_file_name(Some(doc_stamp), &doc_path, Some(2));
    let mut active_torn = c_bytes.clone();
    active_torn.extend_from_slice(b"{\"partial_torn_tail\":");
    std::fs::write(app_journals.join(&active_jname), &active_torn).unwrap();
    let _ = app_store.load();
    assert!(
        pkg_active_torn_guard.exists(),
        "active journal with torn final line (good_bytes < length) must fail closed and skip pruning"
    );
    let _ = std::fs::remove_file(app_journals.join(&active_jname));

    // 4) Partially parsed CLOSED journal (`good_bytes < length`) MUST fail closed!
    let pkg_partial_guard = app_managed.join("managed-6666666666666666-1.keptpages");
    std::fs::write(&pkg_partial_guard, five_pages()).unwrap();
    let mut damaged_closed = c_bytes.clone();
    damaged_closed.extend_from_slice(b"{not valid json\n");
    std::fs::write(app_journals.join(&c_closed), &damaged_closed).unwrap();
    let _ = app_store.load();
    assert!(pkg_partial_guard.exists(), "partially parsed closed journal must fail closed and skip pruning");

    // 5) Restore clean closed journal, then test `.not-merged` variant also fails closed!
    std::fs::write(app_journals.join(&c_closed), &c_bytes).unwrap();
    let not_merged = app_journals.join("journal-aaaaaaaaaaaaaaaa.log.not-merged");
    std::fs::write(&not_merged, b"unparsed").unwrap();
    let _ = app_store.load();
    assert!(pkg_partial_guard.exists(), "presence of .not-merged journal must fail closed and skip pruning");
    // 5b) Once clean, close-time `prune_with_live` reclaims orphans while preserving live files reported by `live_now`.
    std::fs::remove_file(&not_merged).unwrap();
    let live_mid = app_managed.join("managed-feedfacefeedface-11.keptpages");
    std::fs::write(&live_mid, b"%PDF-1.7\n").unwrap();
    prune_with_live(&app_store, || vec!["managed-feedfacefeedface-11.keptpages".to_string()]);
    assert!(!pkg_partial_guard.exists(), "close-time prune_with_live must reclaim orphaned managed packages");
    assert!(live_mid.exists(), "close-time prune_with_live must preserve live managed packages");
    drop(app_store);

    // 6) Real `SessionHost::serving` (Windowless): duplicate a page BEFORE first `session save`, then run
    //    `session restore` (which returns `Loaded::Nothing`): live unjournaled duplicate MUST survive on disk!
    //    Also copy + durable paste (pinning promotion BEFORE publish) + restore survives cleanly.
    use crate::host::Host as _;
    let host = crate::host::SessionHost::serving(&paths);
    let open_cmd = recto_agent::parse(&serde_json::json!({ "cmd": "open", "path": &doc_path }).to_string()).unwrap();
    host.run(recto_agent::Actor::Person, &open_cmd, &mut Vec::new()).unwrap();
    let dup_cmd = recto_agent::parse(r#"{"cmd":"page_duplicate","pages":"1"}"#).unwrap();
    host.run(recto_agent::Actor::Person, &dup_cmd, &mut Vec::new()).unwrap();
    let copy_cmd = recto_agent::parse(r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    let copied = host.run(recto_agent::Actor::Person, &copy_cmd, &mut Vec::new()).unwrap();
    let paste_cmd = recto_agent::parse(&serde_json::json!({ "cmd": "page_paste", "from": copied["token"].as_str().unwrap(), "at": 1 }).to_string()).unwrap();
    host.run(recto_agent::Actor::Person, &paste_cmd, &mut Vec::new()).unwrap();
    let live_before = host.live_managed_packages();
    assert!(live_before.len() >= 2, "both duplicated and pasted packages must be live before session save");
    let files: Vec<PathBuf> = live_before.iter().map(|n| win_managed.join(n)).collect();
    for f in &files {
        assert!(f.exists());
    }
    let restore_cmd = recto_agent::parse(r#"{"cmd":"session_restore"}"#).unwrap();
    host.run(recto_agent::Actor::Person, &restore_cmd, &mut Vec::new()).unwrap();
    for f in &files {
        assert!(f.exists(), "unjournaled managed package {f:?} must survive session restore");
    }

    // 7) End-to-end windowless `session save` -> `discard` -> `session save` retires journal and prunes orphaned packages.
    let save_cmd = recto_agent::parse(r#"{"cmd":"session_save"}"#).unwrap();
    host.run(recto_agent::Actor::Person, &save_cmd, &mut Vec::new()).unwrap();
    let mid_orphan = win_managed.join("managed-deadbeefdeadbeef-99.keptpages");
    std::fs::write(&mid_orphan, b"%PDF-1.7\n").unwrap();
    let discard_cmd = recto_agent::parse(r#"{"cmd":"discard"}"#).unwrap();
    host.run(recto_agent::Actor::Person, &discard_cmd, &mut Vec::new()).unwrap();
    host.run(recto_agent::Actor::Person, &save_cmd, &mut Vec::new()).unwrap();
    assert!(!mid_orphan.exists(), "session save retiring a journal must reclaim orphaned managed packages");
}

/// Failure (Astra Round 6):
/// 1) An older protected (`!may_go`) file counted in age order lets a younger removable file stay and push the
///    retained total past the budget — protected bytes MUST be reserved first.
/// 2) A `history_of` reopen occurring while `prune_with_live` is scanning must abort eviction via `reopen_epoch`
///    so the reopened journal's managed package is never unlinked.
#[test]
fn budget_reserves_protected_bytes_first_and_prune_aborts_on_concurrent_reopen() {
    // 1) Budget reservation + oldest-first eviction: older protected 700-byte item reserved first (remaining 300),
    //    youngest 200-byte item fits, next 250-byte item exceeds and evicts itself AND any older smaller item.
    let items = vec![
        (10, PathBuf::from("/tmp/young-fits"), 200, true),
        (20, PathBuf::from("/tmp/mid-exceeds"), 250, true),
        (30, PathBuf::from("/tmp/older-small"), 50, true),
        (500, PathBuf::from("/tmp/old-protected"), 700, false),
    ];
    let evicted = plan_budget_evictions(items, 1_000, 10_000);
    assert_eq!(evicted, vec![PathBuf::from("/tmp/mid-exceeds"), PathBuf::from("/tmp/older-small")]);

    // 2) Reopen race: `history_of` reopens a closed journal while `prune_with_live` is mid-scan (inside `live_now`),
    //    advancing `reopen_epoch` so eviction aborts cleanly instead of deleting any file.
    let root = recto_testpdf::TempDir::new("recto-r6-reopen-");
    let paths = StatePaths::overridden(root.path()).expect("paths");
    paths.prepare().expect("prepared");
    let doc_path = root.path().join("doc.pdf");
    std::fs::write(&doc_path, recto_testpdf::pages(&[recto_testpdf::Page::new("")])).unwrap();
    let stamp = recto_platform::file_stamp(&doc_path).unwrap();
    let store = RecordStore::open(&paths, Flavor::App);
    let _ = store.load();
    let app_managed = root.path().join("managed-pages.noindex");
    recto_platform::local::ensure_private_dir(&app_managed).unwrap();
    let pkg = app_managed.join("managed-000000000000cafe-1.keptpages");
    std::fs::write(&pkg, b"%PDF-1.7\n").unwrap();
    let orphan = app_managed.join("managed-000000000000dead-2.keptpages");
    std::fs::write(&orphan, b"%PDF-1.7\n").unwrap();
    let journals = root.path().join("session").join(JOURNALS);
    std::fs::create_dir_all(&journals).unwrap();
    let pkg_stamp = file_stamp(&pkg).unwrap();
    let mut edits = recto_session::edit::PageEdits::new(1);
    recto_session::edit::multi::insert_managed_pdf(&mut edits, 1, &pkg, 1, Some(pkg_stamp), false).unwrap();
    let header = record::JournalHeader::new(1, &doc_path, Some(stamp), 1, 0);
    let active_name = record::journal_file_name(Some(stamp), &doc_path, None);
    let closed_name = closed_journal_name(&active_name).unwrap();
    std::fs::write(journals.join(&closed_name), record::journal_start(&header, Some(&edits.to_record()))).unwrap();

    // During `live_now` (between scan and final unlink), reopen the closed journal via `history_of`.
    let reopened = std::cell::Cell::new(false);
    prune_with_live(&store, || {
        let taken = store.history_of(Some(stamp), &doc_path);
        reopened.set(taken.is_some());
        Vec::new()
    });
    assert!(reopened.get(), "closed journal should reopen cleanly");
    assert!(pkg.exists(), "reopened journal's managed package must survive");
    assert!(
        orphan.exists(),
        "prune pass must abort whole eviction batch when reopen_epoch advances mid-scan"
    );
    // Next prune pass with no reopen cleanly removes the orphan while keeping the now-active journal's package.
    prune_with_live(&store, Vec::new);
    assert!(pkg.exists(), "active journal's managed package must still survive");
    assert!(!orphan.exists(), "subsequent clean prune pass removes orphan");
}
