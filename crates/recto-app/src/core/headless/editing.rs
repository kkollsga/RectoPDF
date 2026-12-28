//! **The window's edits, as the person makes them** (step R2.3, C5d): the panel's Rotate, Edit > Undo and Redo are each the command an agent sends, run for
//! the person, whose edits are the owner's.

use super::twins::{Twins, names};
use crate::core::controls::UiAction;
use crate::testkit::headless::HeadlessApp;
use recto_agent::Level;

fn menu(id: &str) -> UiAction {
    UiAction::Menu { id: id.into() }
}

/// One edit: its name, what the person does, and the agent's line.
type Step = (&'static str, UiAction, String);

/// Who the steps of the tab's edits are by, as the record keeps them: `o` for the owner's, `a` for an agent's.
fn by(app: &HeadlessApp) -> Vec<String> {
    let record = app.session_json();
    let edits = &record["edits_full"]["1"];
    ["undo", "redo"]
        .iter()
        .flat_map(|list| edits[*list].as_array().cloned().unwrap_or_default())
        .filter_map(|step| step["by"].as_str().map(String::from))
        .collect()
}

/// Failure (R2.3, C5d): the panel's Rotate, Undo or Redo does something other than the command an agent sends: other pages turned, another event, the
/// edit-mode Rotate turning every page or another page, or something else kept; or the person's edit isn't the owner's. Each on one app, and its line at
/// Full on another with the same file: the same shown, said and kept, but for whose edits they are.
#[test]
fn the_windows_edits_are_the_agents_commands() {
    let twins = Twins::on(&[("a.pdf", 5)]);
    let rotate = |pages: &str, degrees: i32| format!(r#"{{"cmd":"page_rotate","tab":"active","pages":"{pages}","degrees":{degrees}}}"#);
    let steps: Vec<Step> = vec![
        ("Rotate right", menu("rotate.right"), rotate("all", 90)),
        ("Rotate left", menu("rotate.left"), rotate("all", -90)),
        ("Undo", menu("edit.undo"), r#"{"cmd":"undo"}"#.into()),
        ("Redo", menu("edit.redo"), r#"{"cmd":"redo"}"#.into()),
        ("Undo again", menu("edit.undo"), r#"{"cmd":"undo"}"#.into()),
        ("Clear History", menu("edit.clear_history"), r#"{"cmd":"clear_history"}"#.into()),
        ("Rotate after the clear", menu("rotate.right"), rotate("all", 90)),
    ];
    for (what, action, line) in steps {
        let before = twins.person.session_json();
        let (said, agent_said) = twins.both(action, &line);
        assert_eq!(said, agent_said, "{what} and {line}: the same said");
        assert_eq!(names(&said), ["edits_changed"], "{what}");
        assert_ne!(twins.person.session_json(), before, "{what}: something changed");
        // Whose the steps are, and so whether a step of the owner's was dropped, is the actor's; a journal's name is its disk's.
        twins.assert_same(
            &format!("{what} and {line}"),
            &[
                "by",
                "holds_owner_edits",
                "owner_steps_undone",
                "undone_owner_steps",
                "owner_step_dropped",
                "journal",
            ],
        );
    }
    assert!(
        by(&twins.person).iter().all(|by| by == "o"),
        "the person's edits are the owner's: {:?}",
        by(&twins.person)
    );
    assert!(by(&twins.agent).iter().all(|by| by == "a"), "an agent's are an agent's: {:?}", by(&twins.agent));
    // In edit mode, the panel's Rotate turns the page being read, by the edit mode the session has when it runs.
    for app in [&twins.person, &twins.agent] {
        app.agent(recto_agent::Level::Full, r##"{"cmd":"goto","tab":"#1","page":3}"##)
            .expect("to page 3");
        app.settle();
        app.recto(recto_agent::Level::Control, &["edit", "mode", "on"])
            .expect("an agent at Control turns it on");
        app.settle();
        drop(app.heard_events());
    }
    let (said, agent_said) = twins.both(menu("rotate.right"), &rotate("3", 90));
    assert_eq!(said, agent_said, "edit mode's Rotate: the same said");
    twins.assert_same(
        "edit mode's Rotate and page rotate 3",
        &[
            "by",
            "holds_owner_edits",
            "owner_steps_undone",
            "undone_owner_steps",
            "owner_step_dropped",
            "journal",
        ],
    );
    let runs = |app: &HeadlessApp| app.session_json()["edits_full"]["1"]["pages"].as_array().map_or(0, Vec::len);
    assert_eq!(
        runs(&twins.person),
        3,
        "one page turned, between two runs that aren't: {}",
        twins.person.session_json()
    );
}

/// Failure (R2.3, C5d): the panel's Done does something other than `edit mode off`, or `recto edit mode on` at Control doesn't turn on the window's edit mode
/// (its tools in the sidebar, its Rotate of the page being read).
#[test]
fn the_panels_done_is_edit_mode_off() {
    let twins = Twins::on(&[("a.pdf", 5)]);
    for app in [&twins.person, &twins.agent] {
        let on = app.recto(recto_agent::Level::Control, &["edit", "mode", "on"]).expect("turned on at Control");
        assert_eq!(on["changed"], true);
        app.settle();
        assert!(app.reader().edit_mode, "the window's in edit mode");
        drop(app.heard_events());
    }
    let (said, agent_said) = twins.both(menu("edit_mode.done"), r#"{"cmd":"edit_mode","set":"off"}"#);
    assert_eq!(said, agent_said, "the same said");
    assert!(!twins.person.reader().edit_mode, "out of edit mode");
    twins.assert_same("Done and edit mode off", &[]);
}

/// Failure (R2.3, by A2's rule): Clear History is announced other than by whether there was history to clear: the window's said nothing when it cleared some,
/// and an agent's `clear-history` said `edits_changed` when there was none. For the person and an agent, a clear of some history is announced, and one of
/// none isn't.
#[test]
fn clear_history_is_announced_only_when_there_was_history() {
    let app = crate::testkit::headless::Disk::new().start();
    let file = app.disk().pdf("a.pdf", 3);
    app.open(&file);
    app.hear_events();
    let edit = || {
        app.person(r#"{"cmd":"page_rotate","tab":"active","pages":"all","degrees":90}"#);
        app.settle();
        drop(app.heard_events());
    };
    let person = || {
        app.act(menu("edit.clear_history"));
        app.settle();
        names(&app.heard_events())
    };
    let agent = || {
        let (result, mut said) = app.agent_heard(recto_agent::Level::Full, r#"{"cmd":"clear_history"}"#);
        result.expect("cleared");
        app.settle();
        said.extend(app.heard_events());
        names(&said)
    };
    edit();
    assert_eq!(person(), ["edits_changed"], "the person's clear of a step");
    assert!(person().is_empty(), "and of none");
    edit();
    assert_eq!(agent(), ["edits_changed"], "an agent's clear of a step");
    assert!(agent().is_empty(), "and of none");
}

/// An app whose tab `#1` has the owner's rotation on page 1, its list asleep and its journal written over, so it can't be read back; `#2` is showing.
fn edits_that_cant_be_read() -> crate::testkit::headless::HeadlessApp {
    let disk = crate::testkit::headless::Disk::new();
    let (a, b) = (disk.pdf("a.pdf", 3), disk.pdf("b.pdf", 3));
    let app = disk.start();
    app.open(&a);
    app.open(&b);
    for line in [
        r##"{"cmd":"page_rotate","tab":"#1","pages":"1","degrees":90}"##,
        r##"{"cmd":"tap","tab":"#2"}"##,
    ] {
        app.person(line);
        app.settle();
    }
    let slept = app.agent(Level::Full, r##"{"cmd":"session_sleep","tab":"#1"}"##).expect("put to sleep");
    assert_eq!(slept["list_asleep"], true, "{slept}");
    super::closing::journals_written_over(&app);
    app
}

/// **Failure (R3.5a): `edits` on a tab whose list can't be read back answers that nothing is reordered or turned** (`runs: []`, from the list not being
/// in memory), when the tab is edited and what's on its pages can't be known. It refuses as anything reading the pages does, `edits_unreadable`, with
/// what to do.
#[test]
fn edits_of_a_list_that_cant_be_read_back_is_refused_not_empty() {
    let app = edits_that_cant_be_read();
    let refused = app
        .agent(Level::Full, r##"{"cmd":"edits","tab":"#1"}"##)
        .map_err(|error| (error.code.as_str(), error.next.clone()));
    let Err((code, next)) = refused else { panic!("answered: {refused:?}") };
    assert_eq!(code, "edits_unreadable");
    assert!(next.contains("recto discard"), "it says what to do: {next}");
}

/// Failure (review of R2.3, round 2, B2): an agent's `discard` or `clear-history` of a tab whose edit list is asleep and can't be read back throws away the
/// owner's edits: the guards read the owner's edits from a list in memory, which an asleep one isn't, so an agent at Control got past them, the list was
/// given up, and `discard` said there had been no edits. Where what it would lose can't all be read, an agent is refused `edits_unreadable` at Control and
/// at Full, and nothing is given up; the person's own discard still throws them away, and says so.
#[test]
fn an_agent_neither_discards_nor_clears_edits_it_cant_read() {
    let app = edits_that_cant_be_read();
    let asleep = || {
        app.core()
            .host
            .session
            .with_session(|session| session.lists().is_asleep(recto_session::TabId(1)))
    };
    for line in [r##"{"cmd":"discard","tab":"#1"}"##, r##"{"cmd":"clear_history","tab":"#1"}"##] {
        for level in [Level::Control, Level::Full] {
            let refused = app.agent(level, line).map(drop).map_err(|error| error.code.as_str());
            app.settle();
            assert_eq!(refused, Err("edits_unreadable"), "{line} at {level:?}");
            let edited = app
                .core()
                .host
                .session
                .with_session(|session| session.lists().is_edited(recto_session::TabId(1)));
            assert!(asleep() && edited, "{line} at {level:?}: nothing given up");
        }
    }
    drop(app.heard_events());
    app.hear_events();
    app.person(r##"{"cmd":"discard","tab":"#1"}"##);
    app.settle();
    assert!(!asleep(), "the person's discard gives the list up");
    let said = app.heard_events();
    assert!(said.iter().any(|event| event.name() == "edits_changed"), "and says so: {said:?}");
}

/// **Failure (R3.5a): the app's `session save` counts lists in memory with a journal as `edited_tabs`,** so a tab whose edited list went to disk isn't
/// counted. Its count is the session's one read, `Lists::edited_tabs` (whose rules, a list asleep counted and one all undone not, are held in
/// `recto-session`'s `sleep_tests`): this is that the app's save is wired to it, with `#1` edited and asleep, and `#2` showing.
#[test]
fn a_save_counts_the_tabs_with_unsaved_changes_wherever_their_lists_are() {
    let disk = crate::testkit::headless::Disk::new();
    let (a, b) = (disk.pdf("a.pdf", 3), disk.pdf("b.pdf", 3));
    let app = disk.start();
    app.open(&a);
    app.open(&b);
    app.person(r##"{"cmd":"page_rotate","tab":"#1","pages":"1","degrees":90}"##);
    app.person(r##"{"cmd":"tap","tab":"#2"}"##);
    app.settle();
    let slept = app.agent(Level::Full, r##"{"cmd":"session_sleep","tab":"#1"}"##).expect("put to sleep");
    assert_eq!(slept["list_asleep"], true, "{slept}");
    let saved = app.agent(Level::Full, r#"{"cmd":"session_save"}"#).expect("saved");
    assert_eq!(saved["edited_tabs"], 1, "{saved}");
}

/// Failure (Edit Mode M2): sidebar thumbnail copy fails in reading mode or after the source closes; mutating
/// page commands run outside Edit Mode; paste, blank, duplicate, drag reorder, PDF drop, delete, moved-page
/// selection, dynamic undo/redo titles, or `map_version` invalidation fail through the person's window route;
/// comparison-view edits mutate the unfocused pane; or an agent at Control can invoke mutating `qa thumb-*` verbs.
#[test]
fn sidebar_page_editor_workflow_and_comparison_focus_work_in_process() {
    let disk = crate::testkit::headless::Disk::new();
    let (src, dst, extra) = (disk.pdf("src.pdf", 3), disk.pdf("dst.pdf", 2), disk.pdf("extra.pdf", 2));
    let app = disk.start();
    app.open(&src);
    app.settle();
    let ed = || app.core().tools.page_editor().view();

    // 1. PowerPoint-style copy works in reading mode (Edit Mode OFF) when thumbnails are focused,
    // while mutating page actions are refused outside Edit Mode (Astra M2 B7).
    assert!(!ed().edit_mode);
    app.act(UiAction::SidebarTab { pages: true });
    app.act(UiAction::ThumbFocus { focused: true });
    app.act(UiAction::ThumbClick {
        page: 0,
        shift: false,
        cmd: false,
    });
    app.settle();
    assert!(ed().focused && ed().caps.can_copy);
    assert!(!ed().caps.can_paste && !ed().caps.can_delete && !ed().caps.can_move_up && !ed().caps.can_move_down);
    for id in ["pages.blank", "pages.duplicate", "pages.delete", "pages.move_up", "pages.move_down"] {
        assert!(!app.core().menu_item_enabled(id.to_string()), "{id} must be disabled outside Edit Mode");
        app.act(menu(id));
    }
    app.settle();
    assert_eq!(ed().page_count, 3, "mutating page actions must not fire outside Edit Mode");

    app.act(menu("edit.copy"));
    app.wait_until("page clipboard offer queued", || app.core().tools.page_editor().has_person_clipboard());
    let offer = app.core().tools.page_editor().take_clipboard_offer().expect("NSPasteboard PDF offer");
    assert!(offer.pdf_bytes.starts_with(b"%PDF-"), "offered bytes must be a standalone PDF");
    // Even with a page on the clipboard, Paste is still blocked outside Edit Mode.
    assert!(!app.core().menu_item_enabled("edit.paste".to_string()));
    app.act(menu("edit.paste"));
    app.settle();
    assert_eq!(ed().page_count, 3);

    // Control-level agents must be refused mutating `qa thumb-*` verbs at the command-table access gate (Astra M2 B6).
    for args in [
        &["qa", "thumb-drag", "1"][..],
        &["qa", "thumb-key", "delete"][..],
        &["qa", "thumb-context", "0:thumb.delete"][..],
        &["qa", "thumb-drop-pdf", "0:/tmp/a.pdf"][..],
    ] {
        let err = app.recto(Level::Control, args).expect_err("Control must not run mutating page QA");
        assert_eq!(err.exit, recto_agent::exit::PERMISSION, "expected PERMISSION refusal for {args:?}, got {err:?}");
    }

    // 2. Close source tab, open destination, enter Edit Mode via `edit_mode.enter`, paste copied page.
    app.act(menu("file.close"));
    app.open(&dst);
    app.settle();
    let v0 = ed().map_version;
    app.act(menu("edit_mode.enter"));
    app.settle();
    assert!(ed().edit_mode && ed().pages_tab);
    assert!(app.core().menu_item_enabled("edit.paste".to_string()));
    app.act(menu("edit.paste"));
    app.wait_until("pasted into dst", || ed().page_count == 3);
    app.settle();
    assert!(ed().map_version > v0, "map_version must bump on paste so host clears index-keyed CGImages");
    assert_eq!(ed().labels.undo_title, "Undo Paste Page");
    assert_eq!(ed().active_page, 1, "pasted page after page 1 must become active selection (Astra M2 B9)");

    // 3. Insert blank page, duplicate (distinct Undo Duplicate title — SF7), drag-move (selection follows moved page — B9),
    // drop external PDF onto gap, delete, and verify dynamic Undo/Redo.
    let v1 = ed().map_version;
    app.act(menu("pages.blank"));
    app.wait_until("blank inserted", || ed().page_count == 4);
    app.settle();
    assert!(ed().map_version > v1);
    assert_eq!(ed().labels.undo_title, "Undo Insert Blank Page");
    assert_eq!(ed().active_page, 2, "inserted blank page must become active selection");

    app.act(menu("pages.duplicate"));
    app.wait_until("page duplicated", || ed().page_count == 5);
    app.settle();
    assert_eq!(ed().labels.undo_title, "Undo Duplicate Page");
    assert_eq!(ed().active_page, 3, "duplicated copy must become active selection");

    app.act(UiAction::ThumbClick {
        page: 0,
        shift: false,
        cmd: false,
    });
    let snap = ed();
    // Stale map_version drag is ignored (B8).
    app.act(UiAction::ThumbDragMove {
        tab: Some(snap.tab_id),
        map_version: Some(snap.map_version + 99),
        gap: 5,
    });
    app.settle();
    assert_eq!(ed().active_page, 0, "stale drag must not move page");
    // Valid drag moves page 0 to index 4 and updates active_page to 4 (B9).
    app.act(UiAction::ThumbDragMove {
        tab: Some(snap.tab_id),
        map_version: Some(snap.map_version),
        gap: 5,
    });
    app.wait_until("drag moved page 0 to end", || ed().active_page == 4);

    app.act(UiAction::ThumbDropPdf {
        path: extra.display().to_string(),
        gap: 2,
    });
    app.wait_until("dropped PDF inserted", || ed().page_count == 7);
    app.settle();
    assert_eq!(ed().active_page, 2, "dropped PDF pages must become active selection");

    // Right-clicking Delete on an unselected page (page 4 while reading page 0) selects the next surviving page (B9).
    app.act(UiAction::ThumbClick {
        page: 0,
        shift: false,
        cmd: false,
    });
    app.act(UiAction::ThumbContext {
        page: 4,
        id: "thumb.delete".into(),
    });
    app.wait_until("unselected page deleted", || ed().page_count == 6);
    app.settle();
    assert_eq!(ed().active_page, 4, "deleting unselected page 4 must select surviving page at index 4");
    assert_eq!(ed().labels.undo_title, "Undo Delete Page");
    app.act(menu("edit.undo"));
    app.wait_until("undo restored page", || ed().page_count == 7);
    assert_eq!(ed().labels.redo_title, "Redo Delete Page");

    // Ordered lane arbitration for WAITS=true `submit_when_run` edits (Blank + Duplicate + Undo — Astra M2 Round 2 #4):
    // queued back-to-back without settling in between, they must execute in strict FIFO order.
    app.act(menu("pages.blank"));
    app.act(menu("pages.duplicate"));
    app.act(menu("edit.undo"));
    app.wait_until("ordered blank + duplicate + undo settled", || {
        ed().page_count == 8 && ed().labels.undo_title == "Undo Insert Blank Page" && ed().labels.redo_title == "Redo Duplicate Page"
    });

    // 4. Comparison view: edits act ONLY on the focused reading pane, tested in BOTH directions.
    assert_comparison_focus_both_panes(&app);
}

fn assert_comparison_focus_both_panes(app: &HeadlessApp) {
    let ed = || app.core().tools.page_editor().view();
    let other = app.disk().pdf("other.pdf", 2);
    app.open(&other);
    app.settle();
    let rows = app.tabs();
    app.act(UiAction::Row {
        row: rows[0].clone(),
        adding: true,
    });
    app.settle();
    let pane_counts = || {
        app.core()
            .host
            .session
            .with_session(|s| s.panes().into_iter().map(|id| (id.0, s.pages().count(id))).collect::<Vec<_>>())
    };
    let panes = pane_counts();
    assert_eq!(panes.len(), 2, "comparison view must have two open panes: {panes:?}");

    for target_idx in [0usize, 1usize] {
        let target_tab = panes[target_idx].0;
        let other_tab = panes[1 - target_idx].0;
        app.act(UiAction::PaneRead { tab: target_tab });
        app.settle();
        if !ed().edit_mode {
            app.act(menu("edit_mode.enter"));
            app.settle();
        }
        assert_eq!(ed().tab_id, target_tab, "page editor must follow focused comparison pane");
        let before = pane_counts();
        let before_target = before.iter().find(|&&(id, _)| id == target_tab).unwrap().1;
        let before_other = before.iter().find(|&&(id, _)| id == other_tab).unwrap().1;
        app.act(menu("pages.blank"));
        app.wait_until("blank added to focused pane only", || ed().page_count == before_target + 1);
        let after = pane_counts();
        assert_eq!(after.iter().find(|&&(id, _)| id == target_tab).unwrap().1, before_target + 1);
        assert_eq!(
            after.iter().find(|&&(id, _)| id == other_tab).unwrap().1,
            before_other,
            "unfocused pane {other_tab} must not change when editing focused pane {target_tab}"
        );
    }
}

/// Failure (owner, 2026-12-28): unsaved tab marker fails to appear on edited active/inactive/asleep tabs or
/// dirty text drafts, clicking the marker switches tabs instead of saving that tab, clicking on an inactive
/// read-only tab or retrying Save As opens Save As for the wrong tab, or a Control agent / release QA build
/// can trigger tab save.
#[test]
fn unsaved_tab_marker_saves_target_tab_including_inactive_draft_readonly_and_guards_authority() {
    use std::os::unix::fs::PermissionsExt;

    let disk = crate::testkit::headless::Disk::new();
    let (a, b, ro) = (disk.pdf("alpha.pdf", 2), disk.pdf("beta.pdf", 2), disk.pdf("readonly.pdf", 2));
    let app = disk.start();
    app.open(&a);
    app.open(&b);
    app.settle();

    let tab_row = |name: &str| app.tabs().into_iter().find(|r| r.text == name).unwrap_or_else(|| panic!("tab {name} missing"));
    assert!(!tab_row("alpha").edited, "clean tab has no unsaved marker");
    assert!(!tab_row("beta").edited, "clean tab has no unsaved marker");
    assert!(tab_row("alpha").action.is_none(), "S5: tab marker must not allocate an action string");

    // 1. Edit alpha, switch to beta, sleep alpha: alpha keeps its unsaved marker even while inactive & asleep!
    let alpha_id = tab_row("alpha").tab;
    let beta_id = tab_row("beta").tab;
    app.person(&format!(r##"{{"cmd":"page_rotate","tab":"#{alpha_id}","pages":"1","degrees":90}}"##));
    app.person(&format!(r##"{{"cmd":"tap","tab":"#{beta_id}"}}"##));
    app.settle();
    assert!(tab_row("alpha").edited, "inactive edited tab shows unsaved marker");
    assert!(!tab_row("beta").edited, "clean active tab has no unsaved marker");
    let slept = app
        .agent(Level::Full, &format!(r##"{{"cmd":"session_sleep","tab":"#{alpha_id}"}}"##))
        .expect("sleep alpha");
    assert_eq!(slept["list_asleep"], true);
    app.settle();
    assert!(tab_row("alpha").edited, "asleep edited tab still shows unsaved marker");

    // 2. Control-level agent CANNOT save via `palette --run tab.save:<id>` or `menu_rows::for_agent`.
    assert!(
        app.recto(Level::Control, &["palette", "--run", &format!("tab.save:{alpha_id}")]).is_err(),
        "palette must not expose or run tab.save:<id> for Control"
    );
    match crate::core::menu_rows::for_agent(app.core(), &format!("tab.save:{alpha_id}"), |_, cmd| Ok(cmd)).expect("for_agent") {
        crate::core::menu_rows::ForAgent::Command(cmd) => {
            assert_eq!(
                cmd.wire(),
                recto_agent::Command::from(recto_agent::commands::saving::Save {
                    tab: recto_agent::TabRef::Id(recto_session::TabId(alpha_id)),
                    out: None,
                    replace: false,
                })
                .wire(),
                "tab.save:<id> must map to the exact Save command targeting that tab"
            );
        }
        _ => panic!("tab.save:<id> must map to the single Save command for agents"),
    }
    assert!(crate::core::qa::qa_commits_text_draft("click_row", "save:0"));
    assert!(crate::core::qa::is_text_draft_commit_item(&format!("tab.save:{alpha_id}")));

    // 3. Clicking alpha's unsaved marker while beta is active saves alpha WITHOUT switching away from beta!
    app.act(menu(&format!("tab.save:{alpha_id}")));
    app.wait_until("inactive alpha saved via tab marker", || !tab_row("alpha").edited);
    app.settle();
    assert_eq!(app.reader().shown_tab, beta_id, "saving inactive tab must NOT switch active tab");
    assert!(!tab_row("alpha").edited, "saved tab clears unsaved marker");
    let saved_alpha = recto_core::save::open_for_save(&a).expect("reopen alpha");
    let alpha_box = recto_core::page_box::inspect_page_box(&saved_alpha, 0).expect("inspect alpha p0");
    assert_eq!(alpha_box.rotate_deg, 90, "alpha's rotation reached disk via tab-marker save");

    // 4. Undoing back to clean clears the unsaved marker without saving.
    app.person(&format!(r##"{{"cmd":"page_rotate","tab":"#{beta_id}","pages":"1","degrees":90}}"##));
    app.settle();
    assert!(tab_row("beta").edited);
    app.act(menu("edit.undo"));
    app.settle();
    assert!(!tab_row("beta").edited, "undoing back to saved state clears unsaved marker");

    // 5. Real dirty Text Editor draft (Astra S6): typing lights up tab marker, cancel clears it,
    // and clicking the tab marker commits the draft, writes to disk, and clears the marker!
    assert_dirty_draft_tab_marker_flow(&app, beta_id, &b);

    // 6. Inactive read-only tab (Astra B2): clicking its unsaved marker refuses safely, pins Save As to `ro_id`,
    // preserves `ro_id` across `appeared_after_answer()` retry, and fails closed when target panel is absent!
    app.open(&ro);
    app.settle();
    let ro_id = tab_row("readonly").tab;
    app.person(&format!(r##"{{"cmd":"page_rotate","tab":"#{ro_id}","pages":"1","degrees":90}}"##));
    app.person(&format!(r##"{{"cmd":"tap","tab":"#{beta_id}"}}"##));
    app.settle();
    assert!(tab_row("readonly").edited);
    let ro_bytes_before = std::fs::read(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o444)).unwrap();
    app.act(menu(&format!("tab.save:{ro_id}")));
    app.wait_until("save problem sheet shown for inactive read-only tab", || {
        app.reader().sheet.as_ref().is_some_and(|s| s.kind == crate::core::saving::SHEET_KIND)
    });
    assert_eq!(std::fs::read(&ro).unwrap(), ro_bytes_before, "read-only file must remain untouched");
    let acted = app.core().act(UiAction::SheetAnswered {
        kind: crate::core::saving::SHEET_KIND.into(),
        id: 0,
        button: 1,
    });
    assert_eq!(acted.host, crate::menus::HostAction::ShowSavePanel);
    let panel = app.core().save_panel();
    assert_eq!(panel.tab, ro_id, "Save As panel must target inactive readonly tab, not beta");
    assert_eq!(panel.suggested_name, "readonly copy.pdf");
    app.settle();
    assert!(app.reader().sheet.is_none(), "first save-problem sheet cleared before retry");

    let raced_dest = ro.parent().unwrap().join("raced-out.pdf");
    let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::write(&raced_dest, b"pre-existing").unwrap();
    crate::core::saving::start_save(app.core(), recto_session::TabId(ro_id), Some(raced_dest), false, Some(earlier));
    app.wait_until("appeared_after_answer retry sheet shown", || {
        app.reader().sheet.as_ref().is_some_and(|s| s.kind == crate::core::saving::SHEET_KIND)
    });
    let retry_acted = app.core().act(UiAction::SheetAnswered {
        kind: crate::core::saving::SHEET_KIND.into(),
        id: 0,
        button: 1,
    });
    assert_eq!(retry_acted.host, crate::menus::HostAction::ShowSavePanel);
    assert_eq!(
        app.core().save_panel().tab,
        ro_id,
        "B2: appeared_after_answer retry must stay pinned to inactive readonly tab, not beta"
    );

    app.core()
        .tools
        .save_ui()
        .set_problem_with_panel(Some(crate::saving::appeared_after_answer()), None);
    assert!(
        app.core().tools.save_ui().problem().unwrap().save_as_title.is_none(),
        "B2: missing target panel must fail closed without offering Save As"
    );
    assert!(!app.core().tools.save_ui().answer_problem(true));
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o644)).unwrap();
}

fn assert_dirty_draft_tab_marker_flow(app: &HeadlessApp, beta_id: u32, beta_path: &std::path::Path) {
    let beta_edited = || app.tabs().into_iter().find(|r| r.tab == beta_id).expect("beta row").edited;
    app.act(menu("edit_mode.enter"));
    app.act(menu("edit_tool.text"));
    app.settle();
    app.wait_until("text blocks inspected on beta", || !app.core().tools.text_editor().overlay().blocks.is_empty());
    let blk = app.core().tools.text_editor().overlay().blocks[0].clone();
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: blk.id.clone(),
        x: 0.0,
        y: 0.0,
        flags: 1,
    });
    app.settle();
    assert!(app.core().tools.text_editor().has_active_draft(), "draft opened on beta");
    assert!(!beta_edited(), "clean draft must not show unsaved marker yet");
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: " DraftMarker".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    assert!(beta_edited(), "S6: clean->dirty draft transition must light up tab unsaved marker");
    app.act(UiAction::TextEdit {
        op: "cancel".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    assert!(!beta_edited(), "S6: cancelling dirty draft must clear tab unsaved marker");
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: blk.id,
        x: 0.0,
        y: 0.0,
        flags: 1,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: " SavedViaDot".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    assert!(beta_edited());
    app.act(menu(&format!("tab.save:{beta_id}")));
    app.wait_until("dirty draft committed and saved via tab marker", || {
        !app.core().tools.text_editor().has_active_draft() && !beta_edited()
    });
    app.settle();
    let saved_beta = recto_core::save::open_for_save(beta_path).expect("reopen saved beta");
    let beta_blocks = recto_core::text_edit::inspect_page_blocks(&saved_beta, 0).expect("inspect beta blocks");
    assert!(
        beta_blocks.iter().any(|b| b.text.contains("SavedViaDot")),
        "S6: tab-marker save must commit dirty draft to disk, got {beta_blocks:?}"
    );
    app.act(menu("edit_mode.done"));
    app.settle();
}
