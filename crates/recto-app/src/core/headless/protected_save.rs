//! Saving a document the person opened with its password: the person can Save and Save As while preserving
//! encryption (keeping the tab unlocked across the new inode), and an agent is still refused as protected.

use super::files::locked_allowing;
use crate::testkit::headless::HeadlessApp;
use lopdf::encryption::Permissions;
use recto_agent::Level;

/// A protected file with only printing and copying allowed, opened with its password and edited by the person.
fn opened_and_edited() -> (HeadlessApp, std::path::PathBuf, Vec<u8>) {
    let app = HeadlessApp::start();
    let file = app
        .disk()
        .file("locked.pdf", &locked_allowing("right", 3, Permissions::PRINTABLE | Permissions::COPYABLE));
    let original = std::fs::read(&file).expect("the file");
    app.act(crate::core::controls::UiAction::Open {
        path: file.clone().display().to_string(),
    });
    app.settle();
    let id = app.reader().password_prompt.expect("it asks for its password").id;
    app.core()
        .tools
        .prompts()
        .password_answered(id, Some("right".into()), &app.core().core, &app.core().window);
    app.settle();
    app.core().perform("rotate.right".into());
    app.settle();
    assert!(app.reader().edited, "the person's edit");
    (app, file, original)
}

/// Failure (2026-12-27, encrypted save): Save or Save As stays disabled on a password-protected PDF the person unlocked,
/// strips encryption on save, or loses the in-memory password across the new inode after atomic replacement.
#[test]
fn a_document_opened_with_its_password_can_be_saved_and_stays_protected() {
    let (app, file, original) = opened_and_edited();
    let reader = app.reader();
    assert!(reader.save_enabled, "Save is enabled for unlocked encrypted document");
    assert!(app.core().menu_item_enabled("file.save".into()), "and its menu item");
    assert!(app.core().menu_item_enabled("file.save_as".into()), "and Save As");
    let prompt = app.core().close_prompt();
    let choices: Vec<_> = prompt.buttons.iter().map(|button| button.choice).collect();
    assert_eq!(
        choices,
        [
            crate::saving::CloseChoice::Save,
            crate::saving::CloseChoice::Cancel,
            crate::saving::CloseChoice::DontSave
        ],
        "closing offers Save"
    );

    // Person saves over the encrypted file (append path: rotate).
    app.core().perform("file.save".into());
    app.settle();
    assert!(
        app.core().tools.save_ui().problem().is_none(),
        "save succeeded: {:?}",
        app.core().tools.save_ui().problem()
    );
    assert!(!app.reader().edited, "tab is clean after save");
    let saved = std::fs::read(&file).expect("the saved file");
    assert_ne!(saved, original, "the file was updated on disk");
    assert_eq!(
        recto_core::save::open_for_save(&file).err(),
        Some(recto_core::save::SaveError::Protected { password: true }),
        "saved file must stay password-protected"
    );
    let reopened = recto_core::save::open_for_save_with_password(&file, Some(b"right")).expect("reopens with password");
    assert!(reopened.is_encrypted());
    assert_eq!(reopened.page_map().unwrap().len(), 3);

    // Keyring carried the password to the new inode: a second edit + Save As (rewrite path) succeeds without re-prompting.
    let copy_path = file.with_file_name("locked-copy.pdf");
    app.core().perform("rotate.right".into());
    app.settle();
    assert!(app.reader().password_prompt.is_none(), "no re-prompt after save");
    let tab = app.reader().shown_tab;
    app.core().save_as(tab, copy_path.display().to_string());
    app.settle();
    assert!(
        app.core().tools.save_ui().problem().is_none(),
        "save-as succeeded: {:?}",
        app.core().tools.save_ui().problem()
    );
    assert_eq!(
        recto_core::save::open_for_save(&copy_path).err(),
        Some(recto_core::save::SaveError::Protected { password: true }),
        "Save As copy must stay password-protected"
    );
    let copy_reopened = recto_core::save::open_for_save_with_password(&copy_path, Some(b"right")).expect("copy reopens with password");
    assert!(copy_reopened.is_encrypted());
    assert_eq!(copy_reopened.page_map().unwrap().len(), 3);
}

/// Failure: an agent's `save` of a document the person opened with its password goes through, or says something other than that it's protected.
#[test]
fn an_agents_save_of_a_document_opened_with_its_password_is_refused_as_protected() {
    let (app, file, original) = opened_and_edited();
    let refused = app.agent(Level::Full, r##"{"cmd":"save","tab":"#1"}"##).expect_err("refused");
    assert_eq!(refused.code, "protected");
    assert_eq!(std::fs::read(&file).expect("the file"), original);
}
