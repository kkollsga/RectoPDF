//! **Comprehensive Tier-1 in-process tests for Edit Mode M5 (zero app launches, zero sleeps).**
//!
//! Covers all 6 M5 features, their CLI commands, authority/protected-doc/owner-edit gates,
//! live UI controllers (`page_box_ui`, `page_editor`, `text_editor`), preview overrides, and Save round-trips:
//! 1. Page Crop / Uncrop / Fit-to-Content / Swap Orientation / Shift (`page box-info`, `page box`, `EditTool::Crop`).
//! 2. Add Text Box (`text-edit add`, blank page & scan live `+ Text Box`, protected redaction).
//! 3. Insert Image as Page (`page insert-image`, PNG+alpha & JPEG, median fit, drag-drop routing).
//! 4. Extract / Split PDF (`page extract`, Full-only gate, overwrite refusal, encrypted person extraction).
//! 5. Cross-Document Tab Drag (`page transfer`, independent `PageInstanceId`s, protected gate on both tabs).
//! 6. Optional Central Overview Grid (`view --grid`, persistence, 0 B thumbnail release when off).

use crate::core::controls::UiAction;
use crate::testkit::headless::{Disk, HeadlessApp};
use recto_agent::{Actor, Code, Level};
use recto_session::EditTool;
use serde_json::json;
use std::path::PathBuf;

fn run_agent(app: &HeadlessApp, level: Level, payload: serde_json::Value) -> Result<serde_json::Value, recto_agent::AgentError> {
    let cmd = recto_agent::parse(&payload.to_string()).expect("valid agent command");
    app.core().host.run_as(Actor::Agent(level), &cmd, &mut Vec::new(), crate::queue::Origin::Input)
}

fn run_person(app: &HeadlessApp, payload: serde_json::Value) -> Result<serde_json::Value, recto_agent::AgentError> {
    let cmd = recto_agent::parse(&payload.to_string()).expect("valid person command");
    app.core().host.run_for_person(&cmd, &mut Vec::new(), crate::queue::Origin::Input)
}

/// Builds a synthetic landscape-clipping-portrait PDF matching the iOS/`pdftopdf` bug
/// (`/MediaBox [0 0 841.89 595.28]`, portrait content extending from `y = 36` to `y = 805`).
#[allow(clippy::disallowed_methods)]
fn make_clipped_portrait_pdf() -> Vec<u8> {
    use lopdf::{Dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(Dictionary::from_iter([
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"Type1".to_vec())),
        ("BaseFont", Object::Name(b"Helvetica".to_vec())),
    ]));
    let resources_id = doc.add_object(Dictionary::from_iter([(
        "Font",
        Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(font_id))])),
    )]));
    let content = b"BT /F1 18 Tf 48 790 Td (Portrait Header Clipped By Landscape Box) Tj ET\n\
                    BT /F1 12 Tf 48 520 Td (Visible Middle Line) Tj ET\n\
                    0.2 0.4 0.8 rg 48 40 500 760 re S\n";
    let stream_id = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
    let page_id = doc.add_object(Dictionary::from_iter([
        ("Type", Object::Name(b"Page".to_vec())),
        ("Parent", Object::Reference(pages_id)),
        ("MediaBox", Object::Array(vec![0.into(), 0.into(), Object::Real(841.89), Object::Real(595.28)])),
        ("Resources", Object::Reference(resources_id)),
        ("Contents", Object::Reference(stream_id)),
    ]));
    doc.objects.insert(
        pages_id,
        Object::Dictionary(Dictionary::from_iter([
            ("Type", Object::Name(b"Pages".to_vec())),
            ("Kids", Object::Array(vec![Object::Reference(page_id)])),
            ("Count", Object::Integer(1)),
        ])),
    );
    let catalog_id = doc.add_object(Dictionary::from_iter([
        ("Type", Object::Name(b"Catalog".to_vec())),
        ("Pages", Object::Reference(pages_id)),
    ]));
    doc.trailer.set("Root", catalog_id);
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save synthetic clipped pdf");
    out
}

/// Valid 1×1 RGBA red-pixel PNG (68 bytes, pre-compressed with valid CRC32).
const TINY_RGBA_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
    0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, // IHDR len + type
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
    0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, // 8-bit RGBA + CRC
    0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, // IDAT len + type
    0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, // zlib stream
    0x89, 0x99, 0x3D, 0x1D, // IDAT CRC
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82, // IEND
];

#[allow(clippy::disallowed_methods)]
fn make_locked_pdf(password: &str) -> Vec<u8> {
    let mut doc = lopdf::Document::load_mem(&make_clipped_portrait_pdf()).expect("load pdf");
    let fid = lopdf::Object::String(b"0123456789abcdef".to_vec(), lopdf::StringFormat::Hexadecimal);
    doc.trailer.set("ID", lopdf::Object::Array(vec![fid.clone(), fid]));
    let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
        document: &doc,
        owner_password: password,
        user_password: password,
        key_length: 128,
        permissions: lopdf::Permissions::all(),
    })
    .expect("encryption state");
    doc.encrypt(&state).expect("encrypt");
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save encrypted");
    out
}

/// Failure: `page box-info` fails to detect off-page clipped content on a landscape-clipping-portrait PDF,
/// `page box --fit-content` fails to uncrop and survive Undo/Redo/Save, or Crop UI fails to highlight Uncrop.
#[test]
fn page_box_uncrops_clipped_portrait_pdf_survives_undo_redo_save_and_ui_inspect() {
    let disk = Disk::new();
    let path = disk.file("clipped.pdf", &make_clipped_portrait_pdf());
    let app = disk.start();
    app.open(&path);
    app.settle();

    // 1. `page box-info` detects the clipped off-page portrait content.
    let info = run_agent(&app, Level::ReadOnly, json!({"cmd":"page_box_info","page":1})).expect("box-info");
    assert_eq!(info["has_clipped_content"], true, "clipped portrait content must be detected: {info}");

    // 2. Switch to Edit Mode -> Crop tool and verify off-thread Crop overlay highlights Uncrop!
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();
    let overlay = app.core().tools.text_editor().overlay();
    assert_eq!(overlay.edit_tool, "crop");
    let crop = overlay.m5.crop.expect("crop overlay active");
    assert!(crop.has_clipped_content, "UI crop overlay must flag clipped content");
    assert_eq!(crop.fit_label, "Uncrop to Fit");
    let panel = crate::core::editing::panel_model(&app.core().window, &app.core().published, &app.core().tools);
    let fit_btn = panel
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .find(|i| i.id == "crop.fit_content")
        .expect("crop.fit_content button");
    assert!(fit_btn.selected && fit_btn.title == "Uncrop", "clipped page must highlight Uncrop button");

    // 3. Apply Fit Content (Uncrop) via person menu action, verify uncropped, Undo, Redo, and Save!
    app.act(UiAction::Menu { id: "crop.fit_content".into() });
    app.settle();
    let after = run_agent(&app, Level::ReadOnly, json!({"cmd":"page_box_info","page":1})).expect("box-info after");
    assert_eq!(after["has_clipped_content"], false, "uncropped page must no longer clip: {after}");
    let vis_h = after["visible_box"][3].as_f64().unwrap() - after["visible_box"][1].as_f64().unwrap();
    assert!(vis_h > 750.0, "uncropped height should cover portrait content: {vis_h}");

    // Undo restores clipped box; Redo restores uncropped box.
    app.act(UiAction::Menu { id: "edit.undo".into() });
    app.settle();
    let undone = run_agent(&app, Level::ReadOnly, json!({"cmd":"page_box_info","page":1})).expect("box-info undone");
    assert_eq!(undone["has_clipped_content"], true);

    app.act(UiAction::Menu { id: "edit.redo".into() });
    app.settle();
    let redone = run_agent(&app, Level::ReadOnly, json!({"cmd":"page_box_info","page":1})).expect("box-info redone");
    assert_eq!(redone["has_clipped_content"], false);

    // Save writes updated MediaBox to disk and reopening confirms zero clipping!
    run_person(&app, json!({"cmd":"save"})).expect("save uncropped pdf");
    app.settle();
    let reader = recto_core::save::open_for_save_with_password(&path, None).expect("reopen saved");
    let disk_info = recto_core::page_box::inspect_page_box(&reader, 0).expect("inspect saved");
    assert!(!disk_info.has_clipped_content, "saved PDF must persist uncropped MediaBox");
    assert!(disk_info.visible_box[3] - disk_info.visible_box[1] > 750.0);
}

/// Failure: `page insert-image`, `page extract` (Full-only + overwrite guard + encrypted person preservation),
/// and `page transfer` (cross-tab independent copies + protected tab gates) violate authority or save integrity.
#[test]
fn insert_image_extract_and_cross_tab_transfer_enforce_authority_and_round_trip() {
    let disk = Disk::new();
    let pdf_a = disk.pdf("a.pdf", 3);
    let pdf_b = disk.pdf("b.pdf", 2);
    let png = disk.file("photo.png", TINY_RGBA_PNG);
    let locked = disk.file("locked.pdf", &make_locked_pdf("Secret"));
    let app = disk.start();

    app.open(&pdf_a);
    app.settle();
    let tab_a = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();

    // 1. Insert Image as Page via CLI + verify thumbnail drop routing for .png vs .pdf.
    let ins = run_agent(&app, Level::Control, json!({"cmd":"page_insert_image","path":png,"at":2,"fit":"median"})).expect("insert image");
    assert_eq!(ins["edits"]["pages"], 4);
    app.settle();

    // Thumbnail drop of .png in Edit Mode produces PageInsertImage; .pdf produces PageInsert.
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.settle();
    let drop_img = app.core().tools.page_editor().drop_pdf_command(PathBuf::from(&png), 1).expect("png drop cmd");
    assert!(matches!(drop_img, recto_agent::Command::Edit(recto_agent::commands::Edit::PageInsertImage(_))));
    let drop_pdf = app.core().tools.page_editor().drop_pdf_command(PathBuf::from(&pdf_b), 1).expect("pdf drop cmd");
    assert!(matches!(drop_pdf, recto_agent::Command::Edit(recto_agent::commands::Edit::PageInsert(_))));

    // 2. Extract / Split PDF: Control MUST be refused (Full only); Full succeeds and refuses overwrite without --replace!
    let extracted_out = app.disk().files().join("split.pdf");
    let extract_payload = json!({"cmd":"page_extract","pages":"1,2","out":extracted_out,"replace":false});
    let err = run_agent(&app, Level::Control, extract_payload.clone()).expect_err("Control must be refused page extract");
    assert_eq!(err.code, Code::PERMISSION_DENIED);
    let ok = run_agent(&app, Level::Full, extract_payload.clone()).expect("Full extract succeeds");
    assert_eq!(ok["pages"], 2);
    assert!(extracted_out.exists());
    // Second extract without --replace refuses overwrite!
    let exists_err = run_agent(&app, Level::Full, extract_payload).expect_err("must refuse overwrite without replace");
    assert_eq!(exists_err.code, Code::TARGET_EXISTS);
    // With --replace succeeds!
    run_agent(
        &app,
        Level::Full,
        json!({"cmd":"page_extract","pages":"2,4","out":extracted_out,"replace":true}),
    )
    .expect("extract --replace succeeds");
    let split_reader = recto_core::save::open_for_save_with_password(&extracted_out, None).expect("open extracted pdf");
    assert_eq!(split_reader.page_map().unwrap().len(), 2);

    // 3. Cross-Document Transfer: open tab B, transfer pages 1,2 from tab A -> tab B, and save tab B.
    app.open(&pdf_b);
    app.settle();
    let tab_b = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    let tx = run_agent(
        &app,
        Level::Control,
        json!({"cmd":"page_transfer","from":format!("#{}", tab_a.0),"pages":"1,2","to":format!("#{}", tab_b.0)}),
    )
    .expect("cross-tab transfer succeeds");
    assert_eq!(tx["pages"], 2);
    assert_eq!(tx["edits"]["pages"], 4);
    // Same-tab transfer is refused.
    let same_err = run_agent(
        &app,
        Level::Control,
        json!({"cmd":"page_transfer","from":format!("#{}", tab_b.0),"pages":"1","to":format!("#{}", tab_b.0)}),
    )
    .expect_err("same-tab transfer refused");
    assert_eq!(same_err.code, Code::USAGE);
    // Save tab B and verify 4 valid pages on disk.
    run_person(&app, json!({"cmd":"save","tab":format!("#{}", tab_b.0)})).expect("save tab B");
    let b_reader = recto_core::save::open_for_save_with_password(&pdf_b, None).expect("reopen saved B");
    assert_eq!(b_reader.page_map().unwrap().len(), 4);

    // 4. Protected PDF gates: unlock as person, verify encrypted person extraction preserves encryption, and agents are refused.
    app.open(&locked);
    app.settle();
    let prompt_id = app.reader().password_prompt.expect("password prompt").id;
    app.core()
        .tools
        .prompts()
        .password_answered(prompt_id, Some("Secret".into()), &app.core().core, &app.core().window);
    app.settle();
    let tab_locked = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    let locked_extract = app.disk().files().join("locked-split.pdf");
    let agent_locked_err = run_agent(
        &app,
        Level::Full,
        json!({"cmd":"page_extract","tab":format!("#{}", tab_locked.0),"pages":"1","out":locked_extract,"replace":false}),
    )
    .expect_err("agent cannot extract from protected tab");
    assert_eq!(agent_locked_err.code, Code::PROTECTED);
    let agent_tx_err = run_agent(
        &app,
        Level::Control,
        json!({"cmd":"page_transfer","from":format!("#{}", tab_locked.0),"pages":"1","to":format!("#{}", tab_b.0)}),
    )
    .expect_err("agent cannot transfer from protected tab");
    assert_eq!(agent_tx_err.code, Code::PROTECTED);
    let agent_tx_to_err = run_agent(
        &app,
        Level::Control,
        json!({"cmd":"page_transfer","from":format!("#{}", tab_b.0),"pages":"1","to":format!("#{}", tab_locked.0)}),
    )
    .expect_err("agent cannot transfer into protected tab");
    assert_eq!(agent_tx_to_err.code, Code::PROTECTED);
    // Person extraction succeeds and preserves password encryption on disk!
    run_person(
        &app,
        json!({"cmd":"page_extract","tab":format!("#{}", tab_locked.0),"pages":"1","out":locked_extract,"replace":false}),
    )
    .expect("person encrypted extract succeeds");
    assert!(
        recto_core::save::open_for_save_with_password(&locked_extract, None).is_err(),
        "extracted protected PDF must remain encrypted without password"
    );
    assert_eq!(
        recto_core::save::open_for_save_with_password(&locked_extract, Some(b"Secret"))
            .expect("opens with original password")
            .page_map()
            .unwrap()
            .len(),
        1
    );
}

/// Failure: `+ Text Box` on a blank page fails to open a live draft, commit via `TextEditAdd`, save to disk,
/// or block agent M5 mutations while a dirty text draft is open; or `view --grid` fails to toggle & release memory.
#[test]
fn add_text_box_on_blank_page_and_page_grid_lifecycle_and_dirty_draft_guards() {
    let disk = Disk::new();
    let doc = disk.pdf("notes.pdf", 2);
    let app = disk.start();
    app.open(&doc);
    app.settle();

    // 1. Toggle Page Grid on -> thumbnails become visible even with sidebar hidden; toggle off -> cache releases to 0 bytes!
    app.act(UiAction::Menu { id: "view.sidebar".into() });
    app.act(UiAction::Menu { id: "view.page_grid".into() });
    app.settle();
    assert!(app.core().tools.text_editor().overlay().m5.page_grid);
    assert!(app.core().tools.page_editor().view().caps.thumbs_visible);
    app.act(UiAction::Menu { id: "view.page_grid".into() });
    app.settle();
    assert!(!app.core().tools.text_editor().overlay().m5.page_grid);
    assert_eq!(
        app.core().tools.page_editor().thumb_stats().used_bytes,
        0,
        "grid off must release thumbnail cache"
    );

    // 2. Insert a blank page, switch to Edit Text, place a new text box via UI `place_box`, type, and verify dirty-draft guard!
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "pages.blank".into() });
    app.settle();
    // Navigate to the blank page (page 2, 1-based).
    run_person(&app, json!({"cmd":"goto","page":2})).expect("goto blank page");
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();
    assert_eq!(app.core().tools.text_editor().edit_tool(), EditTool::Text);

    // Toggle `+ Text Box` and drag-place a box in shown coords!
    app.act(UiAction::TextEdit {
        op: "toggle_place_box".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert!(app.core().tools.text_editor().overlay().m5.place_box_mode);
    app.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: "72,72,360,160".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "Added note on blank page".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    assert!(app.core().tools.text_editor().has_dirty_draft());

    // While dirty draft is open, agent switching to Crop or running `page box` MUST be refused as BUSY!
    let crop_switch_err = run_agent(&app, Level::Control, json!({"cmd":"edit_tool","tool":"crop"})).expect_err("dirty draft blocks edit_tool crop");
    assert_eq!(crop_switch_err.code, Code::BUSY);
    let box_err = run_agent(&app, Level::Control, json!({"cmd":"page_box","pages":"1","swap_orientation":true})).expect_err("dirty draft blocks page_box");
    assert_eq!(box_err.code, Code::BUSY);

    // Commit the added text box, save to disk, and verify the text persists on page 2!
    app.act(UiAction::TextEdit {
        op: "commit".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    assert!(!app.core().tools.text_editor().has_active_draft());
    run_person(&app, json!({"cmd":"save"})).expect("save blank page with added text box");
    app.settle();
    let reader = recto_core::save::open_for_save_with_password(&doc, None).expect("reopen saved");
    let blocks = recto_core::text_edit::inspect_page_blocks(&reader, 1).expect("inspect page 2");
    assert!(
        blocks.iter().any(|b| b.text.contains("Added note on blank page")),
        "saved blank page must contain committed added text box: {blocks:?}"
    );
}

/// Failure (Astra M5 Round 1 B1, B2, B4, B5):
/// - B1: Control QA pointer drives while Crop tool is active must be refused (`PERMISSION_DENIED`) and Crop tool marks `is_mutating_pointer_active`.
/// - B2: Extracting ONLY an inserted blank page from an unlocked encrypted PDF must remain encrypted AND refuse overwriting the original (or alias) even with `--replace`.
/// - B4: Transferring from a sleeping edited source tab must wake its edits and NEVER copy a deleted page.
/// - B5: Control agent Save must be refused (`OWNER_EDITS_AT_STAKE`) when owner has staged crop undo history.
#[test]
fn m5_adversarial_authority_encryption_sleeping_transfer_and_owner_crop_save() {
    let app = HeadlessApp::start();

    // B2: Unlocked encrypted PDF + inserted blank page + confidential added text -> extract ONLY the inserted blank page!
    let locked_path = app.disk().files().join("locked-b2.pdf");
    std::fs::write(&locked_path, make_locked_pdf("topsecret")).expect("write locked");
    app.open(&locked_path);
    app.settle();
    let prompt_id = app.reader().password_prompt.expect("password prompt").id;
    app.core()
        .tools
        .prompts()
        .password_answered(prompt_id, Some("topsecret".into()), &app.core().core, &app.core().window);
    app.settle();
    run_person(&app, json!({"cmd":"page_blank","at":2})).expect("insert blank on locked pdf");
    run_person(
        &app,
        json!({"cmd":"text_edit_add","page":2,"rect":"72,420,420,520","text":"Confidential blank note"}),
    )
    .expect("add text on blank page");
    // B2a: Attempting to extract with `--replace` targeting the original PDF (or symlink alias) MUST be refused!
    let alias_path = app.disk().files().join("locked-b2-alias.pdf");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&locked_path, &alias_path).expect("symlink alias");
    let overwrite_orig = run_person(
        &app,
        json!({"cmd":"page_extract","pages":"2","out":locked_path.to_str().unwrap(),"replace":true}),
    );
    assert!(
        overwrite_orig.is_err(),
        "extracting inserted-only page with --replace must NEVER overwrite original PDF"
    );
    #[cfg(unix)]
    {
        let overwrite_alias = run_person(
            &app,
            json!({"cmd":"page_extract","pages":"2","out":alias_path.to_str().unwrap(),"replace":true}),
        );
        assert!(
            overwrite_alias.is_err(),
            "extracting with --replace must NEVER overwrite symlink alias of original PDF"
        );
    }
    // B2b: Extracting ONLY inserted page 2 to a new file MUST stay encrypted (refuse None, open with "topsecret")!
    let ext_blank = app.disk().files().join("extracted-blank-only.pdf");
    run_person(&app, json!({"cmd":"page_extract","pages":"2","out":ext_blank.to_str().unwrap()}))
        .expect("extract inserted-only page from unlocked encrypted PDF");
    assert!(
        recto_core::save::open_for_save_with_password(&ext_blank, None).is_err(),
        "inserted-only extract from encrypted PDF MUST remain encrypted (never plaintext!)"
    );
    let r_ext =
        recto_core::save::open_for_save_with_password(&ext_blank, Some(b"topsecret")).expect("inserted-only encrypted extract opens with owner password");
    let blks = recto_core::text_edit::inspect_page_blocks(&r_ext, 0).expect("inspect extracted blank");
    assert!(blks.iter().any(|b| b.text.contains("Confidential blank note")));

    // B1 + B5: Open plain PDF, enter Crop tool -> `is_mutating_pointer_active` is true; owner crops page 1 -> Control Save refused!
    let plain = app.disk().files().join("crop-b1-b5.pdf");
    std::fs::write(&plain, make_clipped_portrait_pdf()).expect("write plain");
    app.open(&plain);
    app.settle();
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();
    assert!(
        app.core().tools.text_editor().is_mutating_pointer_active(),
        "B1: Crop tool must activate QA pointer mutation gate"
    );
    run_person(&app, json!({"cmd":"page_box","pages":"1","fit_content":true})).expect("owner crops page 1");
    let ctrl_save = run_agent(&app, Level::Control, json!({"cmd":"save"})).expect_err("B5: Control Save must not drop owner crop undo history");
    assert_eq!(ctrl_save.code, Code::OWNER_EDITS_AT_STAKE);

    // B4: Sleeping edited source tab (delete page 1 -> sleep -> transfer page 1 into dest) must copy surviving page, NOT deleted page 1!
    let src_2p = app.disk().files().join("sleep-src.pdf");
    let dst_1p = app.disk().files().join("sleep-dst.pdf");
    {
        use lopdf::{Dictionary, Document, Object, Stream};
        #[allow(clippy::disallowed_methods)]
        let build = |texts: &[&str]| -> Vec<u8> {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Font".to_vec())),
                ("Subtype", Object::Name(b"Type1".to_vec())),
                ("BaseFont", Object::Name(b"Helvetica".to_vec())),
            ]));
            let res_id = doc.add_object(Dictionary::from_iter([(
                "Font",
                Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(font_id))])),
            )]));
            let mut kids = Vec::new();
            for &t in texts {
                let s = format!("BT /F1 14 Tf 72 700 Td ({t}) Tj ET\n");
                let sid = doc.add_object(Stream::new(Dictionary::new(), s.into_bytes()));
                let pid = doc.add_object(Dictionary::from_iter([
                    ("Type", Object::Name(b"Page".to_vec())),
                    ("Parent", Object::Reference(pages_id)),
                    ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                    ("Resources", Object::Reference(res_id)),
                    ("Contents", Object::Reference(sid)),
                ]));
                kids.push(Object::Reference(pid));
            }
            doc.objects.insert(
                pages_id,
                Object::Dictionary(Dictionary::from_iter([
                    ("Type", Object::Name(b"Pages".to_vec())),
                    ("Kids", Object::Array(kids)),
                    ("Count", Object::Integer(texts.len() as i64)),
                ])),
            );
            let cat = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Catalog".to_vec())),
                ("Pages", Object::Reference(pages_id)),
            ]));
            doc.trailer.set("Root", cat);
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            out
        };
        std::fs::write(&src_2p, build(&["SECRET DELETED PAGE ONE", "SURVIVING PAGE TWO"])).unwrap();
        std::fs::write(&dst_1p, build(&["DESTINATION PAGE"])).unwrap();
    }
    app.open(&src_2p);
    let src_tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    run_person(&app, json!({"cmd":"page_delete","pages":"1"})).expect("delete page 1 on src");
    app.open(&dst_1p);
    let dst_tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    app.settle();
    // Put src_tab's edit list to sleep via `session_sleep` and ASSERT it actually slept (Astra M5 R2)!
    let slept = run_agent(&app, Level::Full, json!({"cmd":"session_sleep","tab":format!("#{}", src_tab.0)})).expect("session_sleep on src_tab must succeed");
    assert_eq!(slept["list_asleep"], true, "expected src_tab list to be asleep: {slept}");
    assert!(
        app.core().host.session.with_session(|s| s.lists().is_asleep(src_tab)),
        "src_tab edit list must actually be asleep before transfer"
    );
    run_person(
        &app,
        json!({"cmd":"page_transfer","from":format!("#{}", src_tab.0),"to":format!("#{}", dst_tab.0),"pages":"1"}),
    )
    .expect("transfer surviving page 1 from sleeping source tab");
    run_person(&app, json!({"cmd":"save","tab":format!("#{}", dst_tab.0)})).expect("save dest after transfer");
    let r_dst = recto_core::save::open_for_save_with_password(&dst_1p, None).expect("open saved dest");
    let transferred_blocks = recto_core::text_edit::inspect_page_blocks(&r_dst, 1).expect("inspect transferred page");
    assert!(
        transferred_blocks.iter().any(|b| b.text.contains("SURVIVING PAGE TWO")),
        "B4: transferred page must be SURVIVING PAGE TWO, got {transferred_blocks:?}"
    );
    assert!(
        !transferred_blocks.iter().any(|b| b.text.contains("SECRET DELETED")),
        "B4: deleted page 1 must NEVER leak from a sleeping source tab!"
    );

    // Separately exercise failed wake: put src_tab back to sleep, corrupt its journal on disk, and verify
    // `page_transfer` refuses with `edits_unreadable` rather than reading raw unedited pages!
    app.settle();
    let slept2 = run_agent(&app, Level::Full, json!({"cmd":"session_sleep","tab":format!("#{}", src_tab.0)})).expect("re-sleep src_tab");
    assert_eq!(slept2["list_asleep"], true);
    assert!(app.core().host.session.with_session(|s| s.lists().is_asleep(src_tab)));
    let journals = app.core().saver.store.main_folder().join("journals");
    for entry in std::fs::read_dir(&journals).expect("the journals").flatten() {
        if entry.file_name().to_string_lossy().starts_with("journal-") {
            std::fs::write(entry.path(), b"not a journal").expect("corrupt journal");
        }
    }
    let failed_wake = run_person(
        &app,
        json!({"cmd":"page_transfer","from":format!("#{}", src_tab.0),"to":format!("#{}", dst_tab.0),"pages":"1"}),
    )
    .expect_err("failed wake of sleeping source must refuse transfer");
    assert_eq!(failed_wake.code, Code::EDITS_UNREADABLE);
}

/// Failure (Astra M5 Round 1 B7, B8, B9, B10, S2, S4, S5):
/// - B8: Dirty text draft blocks agent `PageExtract`, `PageTransfer` (from OR to), and `View --grid on`.
/// - B9: Right-clicking unselected page 2 -> `thumb.extract` -> `ack_dialog` -> `extract_pages` exports page 2 (not selected page 1).
/// - B10: Placing a text box on a tiny 20×20 pt legal page returns a clean notice without panicking.
/// - S2: Uncropping a page with an inherited ancestor `/CropBox` stays uncropped after Save & reopen.
/// - S4: Adding a text box onto a page with an unclosed CTM/clip places the text cleanly in page coordinates.
/// - S5: Emptying an added text box via `TextEditDelete` removes it cleanly.
#[test]
fn m5_adversarial_draft_guards_dialog_target_tiny_clamp_inherited_crop_and_unbalanced_ctm() {
    let app = HeadlessApp::start();

    // S2 + S4: Build a 2-page PDF with an INHERITED ancestor `/CropBox [0 0 300 300]` AND an unbalanced `q 0.1 0 0 0.1 0 0 cm` scan stream on page 2!
    let edge_pdf = app.disk().files().join("edge-s2-s4.pdf");
    {
        use lopdf::{Dictionary, Document, Object, Stream};
        #[allow(clippy::disallowed_methods)]
        let bytes = {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Font".to_vec())),
                ("Subtype", Object::Name(b"Type1".to_vec())),
                ("BaseFont", Object::Name(b"Helvetica".to_vec())),
            ]));
            let res_id = doc.add_object(Dictionary::from_iter([(
                "Font",
                Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(font_id))])),
            )]));
            let s1 = doc.add_object(Stream::new(
                Dictionary::new(),
                b"BT /F1 14 Tf 50 500 Td (Inherited Crop Clipped) Tj ET\n".to_vec(),
            ));
            let p1 = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Page".to_vec())),
                ("Parent", Object::Reference(pages_id)),
                ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                ("Resources", Object::Reference(res_id)),
                ("Contents", Object::Reference(s1)),
            ]));
            // Unclosed `q` with tiny scale + tiny clip (S4 hostile scan stream!).
            let s2 = doc.add_object(Stream::new(Dictionary::new(), b"q 0 0 5 5 re W n 0.05 0 0 0.05 0 0 cm\n".to_vec()));
            let p2 = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Page".to_vec())),
                ("Parent", Object::Reference(pages_id)),
                ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                ("CropBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                ("Resources", Object::Reference(res_id)),
                ("Contents", Object::Reference(s2)),
            ]));
            doc.objects.insert(
                pages_id,
                Object::Dictionary(Dictionary::from_iter([
                    ("Type", Object::Name(b"Pages".to_vec())),
                    ("Kids", Object::Array(vec![Object::Reference(p1), Object::Reference(p2)])),
                    ("Count", Object::Integer(2)),
                    // Ancestor inherited CropBox!
                    ("CropBox", Object::Array(vec![0.into(), 0.into(), 300.into(), 300.into()])),
                ])),
            );
            let cat = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Catalog".to_vec())),
                ("Pages", Object::Reference(pages_id)),
            ]));
            doc.trailer.set("Root", cat);
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            out
        };
        std::fs::write(&edge_pdf, bytes).unwrap();
    }
    app.open(&edge_pdf);
    app.settle();

    // S2: Reset/uncrop page 1 (which inherits ancestor CropBox [0,0,300,300]), Save, and verify reopened visible_box is full [0,0,612,792]!
    run_person(&app, json!({"cmd":"page_box","pages":"1","reset":true})).expect("reset inherited crop");
    // S4: Add text box on page 2 despite unclosed scaled/clipped stream, Save, and verify block is placed cleanly at x≈72, y≈620..720!
    let add_res = run_person(
        &app,
        json!({"cmd":"text_edit_add","page":2,"rect":"72,620,420,720","text":"Isolated Added Box"}),
    )
    .expect("add box over unbalanced stream");
    let added_id = add_res["block"].as_str().expect("added block id").to_string();
    // S5: Deleting added box via `text_edit_delete` works cleanly, then re-add and Save!
    run_person(&app, json!({"cmd":"text_edit_delete","page":2,"block":added_id})).expect("S5: delete added box");
    run_person(
        &app,
        json!({"cmd":"text_edit_add","page":2,"rect":"72,620,420,720","text":"Isolated Added Box"}),
    )
    .expect("re-add box");
    run_person(&app, json!({"cmd":"save"})).expect("save S2+S4");
    let reopened = recto_core::save::open_for_save_with_password(&edge_pdf, None).expect("reopen S2+S4");
    let p1_info = recto_core::page_box::inspect_page_box(&reopened, 0).expect("inspect p1");
    assert!(
        (p1_info.visible_box[2] - 612.0).abs() < 1.0 && (p1_info.visible_box[3] - 792.0).abs() < 1.0,
        "S2: inherited ancestor CropBox must be overridden on Save, got {:?}",
        p1_info.visible_box
    );
    let p2_blocks = recto_core::text_edit::inspect_page_blocks(&reopened, 1).expect("inspect p2");
    let found = p2_blocks.iter().find(|b| b.text.contains("Isolated Added Box")).expect("S4: added box visible");
    assert!(
        found.bbox.x0 >= 65.0 && found.bbox.y0 >= 600.0,
        "S4: added box must NOT inherit 0.05x CTM, got {:?}",
        found.bbox
    );

    // B9: Select page 1, right-click UNSELECTED page 2 -> `thumb.extract` -> `ack_dialog` -> `extract_pages` -> exports ONLY page 2!
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.settle();
    app.act(UiAction::ThumbClick {
        page: 0,
        shift: false,
        cmd: false,
    });
    app.act(UiAction::ThumbContext {
        page: 1,
        id: "thumb.extract".into(),
    });
    app.settle();
    app.act(UiAction::TextEdit {
        op: "ack_dialog".into(),
        text: "extract".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    let b9_out = app.disk().files().join("b9-page2.pdf");
    app.act(UiAction::TextEdit {
        op: "extract_pages".into(),
        text: b9_out.to_str().unwrap().into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    let extract_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !b9_out.exists() {
        assert!(std::time::Instant::now() < extract_deadline, "timed out waiting for B9 extract file");
        std::thread::sleep(std::time::Duration::from_millis(10)); // ratchet: poll
    }
    let r_b9 = recto_core::save::open_for_save_with_password(&b9_out, None).expect("open B9 extract");
    let b9_blocks = recto_core::text_edit::inspect_page_blocks(&r_b9, 0).expect("inspect B9 extracted page");
    assert!(
        b9_blocks.iter().any(|b| b.text.contains("Isolated Added Box")),
        "B9: right-clicking unselected page 2 must extract page 2 (not selected page 1!), got {b9_blocks:?}"
    );

    // B8: Open a dirty text draft on tab A; agent `PageExtract`, `PageTransfer` (from A!), and `View --grid on` MUST all refuse as BUSY!
    let other_pdf = app.disk().files().join("other-b8.pdf");
    std::fs::write(&other_pdf, make_clipped_portrait_pdf()).unwrap();
    app.open(&other_pdf);
    let tab_b = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    app.open(&edge_pdf);
    let tab_a = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();
    app.act(UiAction::TextEdit {
        op: "toggle_place_box".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: "72,72,300,150".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "Unsaved draft".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    assert!(app.core().tools.text_editor().has_dirty_draft());
    let b8_grid = run_agent(&app, Level::Control, json!({"cmd":"view","grid":"on"})).expect_err("B8: grid blocked while dirty draft");
    assert_eq!(b8_grid.code, Code::BUSY);
    let b8_ext = run_agent(
        &app,
        Level::Full,
        json!({"cmd":"page_extract","tab":format!("#{}", tab_a.0),"pages":"1","out":app.disk().files().join("b8-ext.pdf").to_str().unwrap()}),
    )
    .expect_err("B8: extract blocked while dirty draft");
    assert_eq!(b8_ext.code, Code::BUSY);
    let b8_xfer = run_agent(
        &app,
        Level::Control,
        json!({"cmd":"page_transfer","from":format!("#{}", tab_a.0),"to":format!("#{}", tab_b.0),"pages":"1"}),
    )
    .expect_err("B8: transfer FROM dirty-draft tab blocked");
    assert_eq!(b8_xfer.code, Code::BUSY);
    app.act(UiAction::TextEdit {
        op: "cancel".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });

    // B10: Tiny legal 20×20 pt page — click & drag text-box placement must NOT panic!
    let tiny_pdf = app.disk().files().join("tiny-20pt.pdf");
    std::fs::write(&tiny_pdf, recto_core::blank::create_blank_pdf(20.0, 20.0).unwrap()).unwrap();
    app.open(&tiny_pdf);
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();
    app.act(UiAction::TextEdit {
        op: "toggle_place_box".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: String::new(),
        x: 10.0,
        y: 10.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "toggle_place_box".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: "2,2,18,18".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert!(
        !app.core().tools.text_editor().has_active_draft(),
        "B10: tiny 20x20 page must refuse placement without panicking"
    );
}

/// Failure (Astra M5 Round 2 B11): an intervening active-tab switch from unprotected tab A to unlocked
/// password-protected tab B between authorization and execution redirects `Active` onto protected B!
#[test]
fn m5_b11_intervening_active_switch_cannot_redirect_agent_onto_protected_tab() {
    use recto_agent::SessionAccess;
    use recto_session::{DiskLoader, DocLoader, Session, TabId};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SwitchingAccess<'a, L: DocLoader + Clone> {
        session: Mutex<Session<L>>,
        switch_to: TabId,
        locks: AtomicUsize,
        clip: &'a recto_agent::page_clipboard::PageClipboard,
    }
    impl<L: DocLoader + Clone> SessionAccess for SwitchingAccess<'_, L> {
        type Loader = L;
        fn with<R>(&self, step: impl FnOnce(&mut Session<L>) -> R) -> R {
            let mut guard = self.session.lock().unwrap();
            // Lock 0 = quiet_files::check confinement, Lock 1 = execute authorize+wake+hold.
            // Switch active tab to protected B right BEFORE Lock 2 (`run()`'s snapshot lock)!
            if self.locks.fetch_add(1, Ordering::SeqCst) == 2 {
                let _ = guard.tap(self.switch_to);
            }
            step(&mut guard)
        }
        fn page_clipboard(&self) -> Option<&recto_agent::page_clipboard::PageClipboard> {
            Some(self.clip)
        }
    }

    let dir = recto_platform::fresh::FreshDir::new_in(&std::env::temp_dir(), "recto-b11-", "").unwrap();
    let pdf_a = dir.path().join("unprotected-a.pdf");
    let pdf_b = dir.path().join("protected-b.pdf");
    std::fs::write(&pdf_a, recto_core::blank::create_blank_pdf(612.0, 792.0).unwrap()).unwrap();
    std::fs::write(&pdf_b, recto_core::blank::create_blank_pdf(612.0, 792.0).unwrap()).unwrap();
    let png_path = dir.path().join("tiny.png");
    std::fs::write(&png_path, TINY_RGBA_PNG).unwrap();

    let clip = recto_agent::page_clipboard::PageClipboard::new();
    let mut session = Session::new(DiskLoader);
    let tab_a = session.open(&pdf_a).unwrap();
    let tab_b = session.open(&pdf_b).unwrap();
    session.tabs_mut().note_password_used(tab_b);
    let _ = session.tap(tab_a);
    let access = SwitchingAccess {
        session: Mutex::new(session),
        switch_to: tab_b,
        locks: AtomicUsize::new(0),
        clip: &clip,
    };

    // Run `page insert-image --fit image` with `TabRef::Active` while `SwitchingAccess` switches active -> B!
    let cmd = recto_agent::parse(
        &json!({
            "cmd": "page_insert_image",
            "path": png_path.to_str().unwrap(),
            "fit": "image"
        })
        .to_string(),
    )
    .unwrap();
    let mut events = Vec::new();
    let res = recto_agent::execute(&access, Actor::Agent(Level::Control), &cmd, &mut events).expect("bound to A");
    assert_eq!(res["tab"].as_u64(), Some(u64::from(tab_a.0)), "must stay bound to tab A");
    let (pages_a, pages_b) = {
        let s = access.session.lock().unwrap();
        (s.pages().count(tab_a), s.pages().count(tab_b))
    };
    assert_eq!(pages_a, 2, "unprotected tab A received the image page");
    assert_eq!(pages_b, 1, "B11: protected tab B must NEVER be modified by redirected Active!");

    // Reset active back to A, run `page_box` and `text_edit_add` with `Active` under the same intervening switch.
    let _ = access.session.lock().unwrap().tap(tab_a);
    access.locks.store(0, Ordering::SeqCst);
    let box_cmd = recto_agent::parse(&json!({"cmd":"page_box","pages":"1","swap_orientation":true}).to_string()).unwrap();
    let box_res = recto_agent::execute(&access, Actor::Agent(Level::Control), &box_cmd, &mut events).expect("box bound to A");
    assert_eq!(box_res["tab"].as_u64(), Some(u64::from(tab_a.0)));
    assert!(
        !access.session.lock().unwrap().lists().is_edited(tab_b),
        "B11: protected B untouched by page_box"
    );

    let _ = access.session.lock().unwrap().tap(tab_a);
    access.locks.store(0, Ordering::SeqCst);
    let add_cmd = recto_agent::parse(&json!({"cmd":"text_edit_add","page":1,"rect":"50,500,300,600","text":"Bound A"}).to_string()).unwrap();
    let add_res = recto_agent::execute(&access, Actor::Agent(Level::Control), &add_cmd, &mut events).expect("add bound to A");
    assert_eq!(add_res["tab"].as_u64(), Some(u64::from(tab_a.0)));
    assert!(
        !access.session.lock().unwrap().lists().is_edited(tab_b),
        "B11: protected B untouched by text_edit_add"
    );

    // B11 (Round 3): Non-edit command (`goto` with `Active`) stays bound to unprotected A under the same switch!
    let _ = access.session.lock().unwrap().tap(tab_a);
    access.locks.store(0, Ordering::SeqCst);
    let goto_cmd = recto_agent::parse(&json!({"cmd":"goto","page":2}).to_string()).unwrap();
    let goto_res = recto_agent::execute(&access, Actor::Agent(Level::Control), &goto_cmd, &mut events).expect("goto bound to A");
    assert_eq!(goto_res["tab"].as_u64(), Some(u64::from(tab_a.0)), "B11: non-edit goto must stay bound to A");

    // B11 (Round 4): `find` with implicit active tab stays bound to unprotected A under the same switch!
    let _ = access.session.lock().unwrap().tap(tab_a);
    access.locks.store(0, Ordering::SeqCst);
    let find_cmd = recto_agent::parse(&json!({"cmd":"find","query":"Bound"}).to_string()).unwrap();
    let find_res = recto_agent::execute(&access, Actor::Agent(Level::Control), &find_cmd, &mut events).expect("find bound to A");
    assert_eq!(
        find_res["tab"].as_u64(),
        Some(u64::from(tab_a.0)),
        "B11: Find must stay bound to unprotected A, never B!"
    );

    // B11 (Round 3): Ambiguous tab name fails immediately in `execute` (never skips auth to resolve later)!
    let ambig_dir1 = dir.path().join("d1");
    let ambig_dir2 = dir.path().join("d2");
    std::fs::create_dir_all(&ambig_dir1).unwrap();
    std::fs::create_dir_all(&ambig_dir2).unwrap();
    let dup1 = ambig_dir1.join("shared.pdf");
    let dup2 = ambig_dir2.join("shared.pdf");
    std::fs::write(&dup1, recto_core::blank::create_blank_pdf(612.0, 792.0).unwrap()).unwrap();
    std::fs::write(&dup2, recto_core::blank::create_blank_pdf(612.0, 792.0).unwrap()).unwrap();
    let (dup_id1, dup_id2) = {
        let mut s = access.session.lock().unwrap();
        let i1 = s.open(&dup1).unwrap();
        let i2 = s.open(&dup2).unwrap();
        s.tabs_mut().note_password_used(i2);
        (i1, i2)
    };
    let ambig_cmd = recto_agent::parse(&json!({"cmd":"page_rotate","tab":"shared","pages":"1","degrees":90}).to_string()).unwrap();
    access.locks.store(0, Ordering::SeqCst);
    let err = recto_agent::execute(&access, Actor::Agent(Level::Control), &ambig_cmd, &mut events)
        .expect_err("B11: ambiguous name must be refused immediately in execute");
    assert_eq!(err.code, Code::AMBIGUOUS);
    assert_eq!(
        access.locks.load(Ordering::SeqCst),
        2,
        "B11: ambiguous name must fail inside execute's atomic auth lock (confinement + auth) before run()"
    );
    assert!(!access.session.lock().unwrap().lists().is_edited(dup_id1));
    assert!(!access.session.lock().unwrap().lists().is_edited(dup_id2));
}

/// Failure (Astra M5 Round 2 B12, B14, S12):
/// - B12: Thumbnail keyboard Delete protects both valid and overflowing uncommitted drafts.
/// - B14: `place_box` honors the generation-aware Save interlock.
/// - S12: Protected tab with ONLY an added text box retains committed overlays after leaving Edit Text & returning.
#[test]
fn m5_round2_draft_delete_save_interlock_and_protected_added_overlay() {
    let app = HeadlessApp::start();
    let pdf = app.disk().files().join("r2-2p.pdf");
    {
        use lopdf::{Dictionary, Document, Object, Stream};
        #[allow(clippy::disallowed_methods)]
        let bytes = {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Font".to_vec())),
                ("Subtype", Object::Name(b"Type1".to_vec())),
                ("BaseFont", Object::Name(b"Helvetica".to_vec())),
            ]));
            let res_id = doc.add_object(Dictionary::from_iter([(
                "Font",
                Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(font_id))])),
            )]));
            let mut kids = Vec::new();
            for label in ["First Page Hello", "Second Page World"] {
                let s = doc.add_object(Stream::new(Dictionary::new(), format!("BT /F1 14 Tf 72 700 Td ({label}) Tj ET\n").into_bytes()));
                let p = doc.add_object(Dictionary::from_iter([
                    ("Type", Object::Name(b"Page".to_vec())),
                    ("Parent", Object::Reference(pages_id)),
                    ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                    ("Resources", Object::Reference(res_id)),
                    ("Contents", Object::Reference(s)),
                ]));
                kids.push(Object::Reference(p));
            }
            doc.objects.insert(
                pages_id,
                Object::Dictionary(Dictionary::from_iter([
                    ("Type", Object::Name(b"Pages".to_vec())),
                    ("Kids", Object::Array(kids)),
                    ("Count", Object::Integer(2)),
                ])),
            );
            let cat = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Catalog".to_vec())),
                ("Pages", Object::Reference(pages_id)),
            ]));
            doc.trailer.set("Root", cat);
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            out
        };
        std::fs::write(&pdf, bytes).unwrap();
    }
    app.open(&pdf);
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();

    // B14: `place_box` MUST refuse when Save is queued/running!
    app.core().tools.save_ui().queued.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    app.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: "60,60,300,140".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert!(
        !app.core().tools.text_editor().has_active_draft(),
        "B14: place_box must NOT open a draft while Save is queued"
    );
    app.core().tools.save_ui().queued.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);

    // B12 (overflowing draft): place a small text box, type overflowing text, press ThumbKey Delete -> MUST preserve draft & NOT delete page!
    app.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: "60,60,120,90".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert!(app.core().tools.text_editor().has_active_draft());
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "Overflowing text line one two three four five six seven eight nine ten".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    app.act(UiAction::ThumbKey {
        key: "delete".into(),
        shift: false,
    });
    app.settle();
    assert_eq!(
        app.core().tools.page_editor().view().page_count,
        2,
        "B12: overflowing draft must refuse keyboard Delete"
    );
    assert!(app.core().tools.text_editor().has_active_draft(), "B12: overflowing draft must stay preserved");

    // B12 (valid draft): replace with short valid text, press ThumbKey Delete -> commits draft WITHOUT losing text or deleting page!
    app.act(UiAction::TextEdit {
        op: "cancel".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: "60,60,300,140".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "Saved Draft Text".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    app.act(UiAction::ThumbKey {
        key: "delete".into(),
        shift: false,
    });
    app.settle();
    assert_eq!(
        app.core().tools.page_editor().view().page_count,
        2,
        "B12: keyboard Delete must commit valid draft first"
    );
    let tab_id = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    let has_saved_text = app.core().host.session.with_session(|s| {
        s.lists().get(tab_id).is_some_and(|e| {
            recto_session::edit::text::staged_replacements_for_position(e, 0)
                .iter()
                .any(|r| r.new_text == "Saved Draft Text")
        })
    });
    assert!(has_saved_text, "B12: uncommitted draft text must be committed instead of discarded on Delete");

    // S12: Insert blank page 3 with ONLY an added text box, mark tab protected, leave Edit Mode (Done), navigate away & back -> overlay survives!
    run_person(&app, json!({"cmd":"page_blank","at":3})).expect("insert blank page 3");
    run_person(
        &app,
        json!({"cmd":"text_edit_add","page":3,"rect":"72,620,420,720","text":"Protected Added Only"}),
    )
    .expect("add text on blank");
    app.core().host.session.with_session(|s| s.tabs_mut().note_password_used(tab_id));
    run_person(&app, json!({"cmd":"goto","page":3})).expect("goto blank page 3");
    app.act(UiAction::Menu { id: "edit_mode.done".into() });
    app.settle();
    assert!(
        !app.core().tools.text_editor().overlay().committed_overlays.is_empty(),
        "S12: protected added-only overlay must survive leaving Edit Text (Done)"
    );
    run_person(&app, json!({"cmd":"goto","page":2})).expect("navigate away to page 2");
    app.settle();
    run_person(&app, json!({"cmd":"goto","page":3})).expect("return to page 3");
    app.settle();
    assert!(
        !app.core().tools.text_editor().overlay().committed_overlays.is_empty(),
        "S12: protected added-only overlay must reappear after navigation and return"
    );
}

/// Failure (Astra M5 Round 2 S13, S21, S22):
/// - S13: `recto text` staged preview succeeds on an inserted blank page with an added text box (no FileChanged).
/// - S21: `PageEditor::thumbs` with a viewport exceeding 8 MiB cache capacity caps wants and stops churning.
/// - S22: Ephemeral image-page & transfer packages are registered for GC and reclaimed after discard.
#[test]
fn m5_round2_blank_preview_grid_budget_and_ephemeral_gc() {
    let app = HeadlessApp::start();
    let pdf = app.disk().files().join("r2-s13-s21.pdf");
    std::fs::write(&pdf, recto_core::blank::create_blank_pdf(612.0, 792.0).unwrap()).unwrap();
    app.open(&pdf);
    app.settle();

    // S13: Insert blank page 2, add a text box, and run real `recto text` on page 2!
    run_person(&app, json!({"cmd":"page_blank","at":2})).expect("insert blank page 2");
    run_person(&app, json!({"cmd":"text_edit_add","page":2,"rect":"72,620,420,720","text":"Blank Box Preview"})).expect("add text on blank");
    let text_res = run_person(&app, json!({"cmd":"text","page":2})).expect("S13: text on blank page with added box must succeed");
    assert!(
        text_res["untrusted"]["text"].as_str().unwrap_or("").contains("Blank Box Preview"),
        "S13: staged text preview on inserted blank must return added text, got {text_res}"
    );

    // S21: Grid viewport exceeding 8 MiB double-charged cache capacity at 220px caps queued wants & never churns!
    let thumbs_cache = recto_reader::thumbnails::Thumbnails::new();
    let pe = crate::page_editor::PageEditor::new(std::sync::Arc::clone(&thumbs_cache));
    let stamp = recto_platform::FileStamp {
        device: 9,
        inode: 123,
        size: 4096,
        mtime_ns: 77,
    };
    let map = recto_reader::tiles::PageMap {
        files: vec![PathBuf::from("/grid-40.pdf")],
        own: Some(stamp),
        ..recto_reader::tiles::PageMap::default()
    };
    pe.sync(crate::page_editor::SyncInput {
        tab: Some(recto_session::TabId(7)),
        page_count: 40,
        current_page: 0,
        edit_mode: false,
        can_edit: true,
        has_outline: false,
        toc_open: false,
        sidebar_hidden: true,
        page_grid: true,
        withheld: false,
        hidden_version: 0,
        paper: recto_reader::PaperKind::White,
        map,
        undo_redo_titles: ("Undo", "Redo"),
        page_labels: None,
    });
    let (rows, wake1) = pe.thumbs(0, 40, 220, |_| Some((612.0, 792.0)));
    assert_eq!(rows.len(), 40);
    assert!(wake1);
    let stats1 = thumbs_cache.stats();
    assert!(
        stats1.pending <= 20,
        "S21: queued wants ({}) must fit inside 8 MiB double-charged cache at 220px",
        stats1.pending
    );
    let stamp_key = recto_reader::thumbnails::ThumbKey::stamp_key(Some(stamp));
    for page_idx in 0..(stats1.pending as u32) {
        let key = recto_reader::thumbnails::ThumbKey {
            tab: 7,
            own_file: true,
            path: PathBuf::from("/grid-40.pdf"),
            stamp_key,
            source_page: page_idx,
            extra_turns: 0,
            max_edge: 220,
            paper: recto_reader::PaperKind::White,
            hidden_version: 0,
        };
        let px = recto_reader::thumbnails::ThumbPixels {
            image_id: 0,
            width: 220,
            height: 220,
            bgra: std::sync::Arc::from(vec![0u8; 220 * 220 * 4]),
        };
        assert!(thumbs_cache.insert(key, px, stats1.generation));
    }
    let (rows2, wake2) = pe.thumbs(0, 40, 220, |_| Some((612.0, 792.0)));
    assert!(rows2[0].image_id != 0, "S21: cached thumbnail 0 must stay resident");
    assert!(!wake2, "S21: once cache working set is filled, re-fetching 0..40 must NOT churn or re-queue!");

    // S21 (Round 4): 72-card Grid (12×6 viewport > 64) at Swift's adaptive edge (119px) returns all 72 rows & completes in 32 + 32 + 8 batches!
    pe.sync(crate::page_editor::SyncInput {
        tab: Some(recto_session::TabId(7)),
        page_count: 72,
        current_page: 0,
        edit_mode: false,
        can_edit: true,
        has_outline: false,
        toc_open: false,
        sidebar_hidden: true,
        page_grid: true,
        withheld: false,
        hidden_version: 0,
        paper: recto_reader::PaperKind::White,
        map: recto_reader::tiles::PageMap {
            files: vec![PathBuf::from("/grid-40.pdf")],
            own: Some(stamp),
            ..recto_reader::tiles::PageMap::default()
        },
        undo_redo_titles: ("Undo", "Redo"),
        page_labels: None,
    });
    thumbs_cache.clear();
    let insert_range = |range: std::ops::Range<u32>, generation: u64| {
        for page_idx in range {
            let key = recto_reader::thumbnails::ThumbKey {
                tab: 7,
                own_file: true,
                path: PathBuf::from("/grid-40.pdf"),
                stamp_key,
                source_page: page_idx,
                extra_turns: 0,
                max_edge: 119,
                paper: recto_reader::PaperKind::White,
                hidden_version: 0,
            };
            let px = recto_reader::thumbnails::ThumbPixels {
                image_id: 0,
                width: 119,
                height: 119,
                bgra: std::sync::Arc::from(vec![0u8; 119 * 119 * 4]),
            };
            assert!(thumbs_cache.insert(key, px, generation));
        }
    };
    let (r72_1, w1) = pe.thumbs(0, 72, 119, |_| Some((612.0, 792.0)));
    assert_eq!(r72_1.len(), 72, "S21: 72-card Grid must return all 72 visible rows");
    assert!(w1 && thumbs_cache.stats().pending == 32);
    insert_range(0..32, thumbs_cache.stats().generation);
    let (_, w2) = pe.thumbs(0, 72, 119, |_| Some((612.0, 792.0)));
    assert!(w2 && thumbs_cache.stats().pending == 32);
    insert_range(32..64, thumbs_cache.stats().generation);
    let (_, w3) = pe.thumbs(0, 72, 119, |_| Some((612.0, 792.0)));
    assert!(w3 && thumbs_cache.stats().pending == 8);
    insert_range(64..72, thumbs_cache.stats().generation);
    let (r72_done, w4) = pe.thumbs(0, 72, 119, |_| Some((612.0, 792.0)));
    assert!(!w4 && r72_done.iter().all(|r| r.image_id != 0), "S21: all 72 visible cards complete cleanly");

    // R6 #1: 256-card Grid (e.g. 26×10 on 4608×2400) at Swift's adaptive edge (63px) omits 0 cards & completes all 256!
    pe.sync(crate::page_editor::SyncInput {
        tab: Some(recto_session::TabId(7)),
        page_count: 256,
        current_page: 0,
        edit_mode: false,
        can_edit: true,
        has_outline: false,
        toc_open: false,
        sidebar_hidden: true,
        page_grid: true,
        withheld: false,
        hidden_version: 0,
        paper: recto_reader::PaperKind::White,
        map: recto_reader::tiles::PageMap {
            files: vec![PathBuf::from("/grid-40.pdf")],
            own: Some(stamp),
            ..recto_reader::tiles::PageMap::default()
        },
        undo_redo_titles: ("Undo", "Redo"),
        page_labels: None,
    });
    thumbs_cache.clear();
    let gen256 = thumbs_cache.stats().generation;
    for batch in 0..8u32 {
        let (rows256, wake) = pe.thumbs(0, 256, 63, |_| Some((612.0, 792.0)));
        assert_eq!(rows256.len(), 256, "R6 #1: 256-card Grid must return all 256 rows");
        assert!(wake && thumbs_cache.stats().pending == 32);
        for page_idx in (batch * 32)..((batch + 1) * 32) {
            let key = recto_reader::thumbnails::ThumbKey {
                tab: 7,
                own_file: true,
                path: PathBuf::from("/grid-40.pdf"),
                stamp_key,
                source_page: page_idx,
                extra_turns: 0,
                max_edge: 63,
                paper: recto_reader::PaperKind::White,
                hidden_version: 0,
            };
            let px = recto_reader::thumbnails::ThumbPixels {
                image_id: 0,
                width: 63,
                height: 63,
                bgra: std::sync::Arc::from(vec![0u8; 63 * 63 * 4]),
            };
            assert!(thumbs_cache.insert(key, px, gen256));
        }
    }
    let (r256_done, w256) = pe.thumbs(0, 256, 63, |_| Some((612.0, 792.0)));
    assert!(
        !w256 && r256_done.len() == 256 && r256_done.iter().all(|r| r.image_id != 0),
        "R6 #1: all 256 visible cards complete inside 8 MiB cache with zero starvation"
    );

    // S22: Ephemeral image-page package is registered for GC and unlinked after discard + next insertion!
    let dir_s22 = recto_platform::fresh::FreshDir::new_in(&std::env::temp_dir(), "recto-s22-", "").unwrap();
    let s22_pdf = dir_s22.path().join("base.pdf");
    let s22_png = dir_s22.path().join("pic.png");
    std::fs::write(&s22_pdf, recto_core::blank::create_blank_pdf(612.0, 792.0).unwrap()).unwrap();
    std::fs::write(&s22_png, TINY_RGBA_PNG).unwrap();
    let clip_s22 = recto_agent::page_clipboard::PageClipboard::new();
    struct EphemAccess<'a> {
        s: std::sync::Mutex<recto_session::Session<recto_session::DiskLoader>>,
        c: &'a recto_agent::page_clipboard::PageClipboard,
    }
    impl recto_agent::SessionAccess for EphemAccess<'_> {
        type Loader = recto_session::DiskLoader;
        fn with<R>(&self, step: impl FnOnce(&mut recto_session::Session<Self::Loader>) -> R) -> R {
            step(&mut self.s.lock().unwrap())
        }
        fn page_clipboard(&self) -> Option<&recto_agent::page_clipboard::PageClipboard> {
            Some(self.c)
        }
    }
    let mut s_ephem = recto_session::Session::new(recto_session::DiskLoader);
    let tid_s22 = s_ephem.open(&s22_pdf).unwrap();
    let acc_s22 = EphemAccess {
        s: std::sync::Mutex::new(s_ephem),
        c: &clip_s22,
    };
    let mut evs = Vec::new();
    let img_cmd = recto_agent::parse(&json!({"cmd":"page_insert_image","path":s22_png.to_str().unwrap(),"fit":"image"}).to_string()).unwrap();
    recto_agent::execute(&acc_s22, Actor::Person, &img_cmd, &mut evs).expect("first image insert");
    let first_pkg = acc_s22
        .s
        .lock()
        .unwrap()
        .lists()
        .get(tid_s22)
        .unwrap()
        .added_sources()
        .first()
        .unwrap()
        .path
        .to_path_buf();
    assert!(first_pkg.exists(), "inserted image package exists on disk");
    let discard_cmd = recto_agent::parse(&json!({"cmd":"discard"}).to_string()).unwrap();
    recto_agent::execute(&acc_s22, Actor::Person, &discard_cmd, &mut evs).expect("discard edits");
    recto_agent::execute(&acc_s22, Actor::Person, &img_cmd, &mut evs).expect("second image insert");
    assert!(!first_pkg.exists(), "S22: discarded ephemeral image package must be reclaimed by GC!");

    // R4 Protected Crop Frame: on a protected tab with a staged PageBox edit, PageBoxUi keeps `frame` aligned
    // with the displayed original canvas (`orig_vis`) since disk preview overrides are skipped (Rule 5).
    let app_crop = HeadlessApp::start();
    let prot_pdf = app_crop.disk().files().join("prot-crop.pdf");
    std::fs::write(&prot_pdf, recto_core::blank::create_blank_pdf(612.0, 792.0).unwrap()).unwrap();
    app_crop.open(&prot_pdf);
    app_crop.settle();
    app_crop.core().host.session.with_session(|s| {
        let id = s.tabs().active().expect("active protected tab");
        s.tabs_mut().note_password_used(id);
    });
    app_crop.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app_crop.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app_crop.settle();
    let wait_loaded = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !app_crop.core().tools.text_editor().page_box.overlay().is_some_and(|o| !o.loading) {
        assert!(std::time::Instant::now() < wait_loaded, "PageBoxUi timed out initial inspect");
        std::thread::sleep(std::time::Duration::from_millis(10)); // ratchet: poll
    }
    // Apply an inset crop via the real UI drag action as Person on the protected tab.
    app_crop.act(UiAction::TextEdit {
        op: "crop_set_box".into(),
        text: "100,100,512,692".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app_crop.settle();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if app_crop.core().tools.text_editor().page_box.overlay().is_some_and(|o| o.has_box_edit) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "PageBoxUi timed out loading protected crop");
        std::thread::sleep(std::time::Duration::from_millis(10)); // ratchet: poll
    }
    let pb_view = app_crop.core().tools.text_editor().page_box.overlay().expect("crop overlay");
    // Displayed canvas is still [0,0,612,792], so staged visible_box [100,100,512,692] must draw INSET at [100,100,412,592]!
    let vr = pb_view.visible_rect;
    assert!(
        (vr[0] - 100.0).abs() < 1.0 && (vr[2] - 412.0).abs() < 1.0,
        "protected crop frame aligned to orig_vis: {vr:?}"
    );
    let drag_cmd = app_crop
        .core()
        .tools
        .text_editor()
        .page_box
        .command_from_shown_rect("50,50,562,742", None, None)
        .expect("shown rect converts against orig_vis");
    match drag_cmd {
        recto_agent::Command::Edit(recto_agent::commands::Edit::PageBox(pb)) => {
            assert_eq!(pb.r#box.as_deref(), Some("50.00,50.00,562.00,742.00"));
        }
        other => panic!("expected PageBox command, got {other:?}"),
    }

    // 4×4 modern rainbow palette: 16 distinct valid swatches, and re-selecting the active swatch on an added
    // text box must keep that color instead of resetting to black (Astra M5 R5 #3).
    assert_eq!(crate::text_editor::format::COLOR_SWATCHES.len(), 16);
    for &(rgb, hex, label) in crate::text_editor::format::COLOR_SWATCHES {
        assert!(!label.is_empty());
        assert_eq!(crate::text_editor::format::parse_rgb_hex(hex), Some(rgb));
    }
    app_crop.act(UiAction::Menu { id: "edit_tool.text".into() });
    app_crop.settle();
    app_crop.act(UiAction::TextEdit {
        op: "place_box".into(),
        text: "60,60,300,140".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app_crop.act(UiAction::TextEdit {
        op: "set_color".into(),
        text: "#7C3AED".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert_eq!(app_crop.core().tools.text_editor().overlay().format.unwrap().color_hex, "#7C3AED");
    // Clicking Violet a second time must keep Violet (#7C3AED), NOT reset to #000000!
    app_crop.act(UiAction::TextEdit {
        op: "set_color".into(),
        text: "#7C3AED".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert_eq!(
        app_crop.core().tools.text_editor().overlay().format.unwrap().color_hex,
        "#7C3AED",
        "R5 #3: selecting the active color swatch twice on an added text box must preserve it"
    );
}

/// Failure: Portrait/Landscape standard-size crop presets fail to use the document's modal page size,
/// `PageBoxUi` re-parses the PDF from disk on subsequent crop edits instead of hitting its base cache,
/// or `EditTool::Insert` -> `insert.text_box` fails to enter Text tool with `place_box_mode` armed.
#[test]
fn crop_standard_presets_cache_and_insert_tool_work_end_to_end() {
    let disk = Disk::new();
    let pdf = disk.file("clipped-a4.pdf", &make_clipped_portrait_pdf());
    let app = disk.start();
    app.open(&pdf);
    app.settle();

    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.settle();

    // 1. Insert tool switches cleanly, and `insert.text_box` switches into Text tool with `place_box_mode` armed.
    app.act(UiAction::Menu { id: "edit_tool.insert".into() });
    app.settle();
    assert_eq!(app.core().tools.text_editor().edit_tool(), EditTool::Insert);
    app.act(UiAction::Menu { id: "insert.text_box".into() });
    app.settle();
    assert_eq!(app.core().tools.text_editor().edit_tool(), EditTool::Text);
    assert!(
        app.core().tools.text_editor().overlay().m5.place_box_mode,
        "Insert -> Text Box must arm place_box_mode after entering Text tool"
    );

    // 2. Crop tool: Portrait & Landscape presets directly target the document's modal standard size (595.28 x 841.89 / 841.89 x 595.28).
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();
    let before = app.core().tools.text_editor().overlay().m5.crop.expect("crop overlay");
    assert!(before.has_clipped_content, "initial landscape box clips portrait content");
    assert!((before.pdf_visible_box[2] - 841.89).abs() < 1.0);
    assert!((before.pdf_visible_box[3] - 595.28).abs() < 1.0);
    let initial_inspects = app.core().tools.text_editor().page_box.inspect_count();
    assert_eq!(initial_inspects, 1, "first Crop entry inspects PDF once");

    // Click Portrait preset -> uncrops cleanly to origin-anchored A4 Portrait [0, 0, 595.28, 841.89] and hits base_cache (0 extra PDF reads!).
    app.act(UiAction::Menu { id: "crop.portrait".into() });
    app.settle();
    let after_portrait = app.core().tools.text_editor().overlay().m5.crop.expect("portrait crop overlay");
    assert!((after_portrait.pdf_visible_box[0] - 0.0).abs() < 0.5, "{after_portrait:?}");
    assert!((after_portrait.pdf_visible_box[1] - 0.0).abs() < 0.5, "{after_portrait:?}");
    assert!((after_portrait.pdf_visible_box[2] - 595.28).abs() < 1.0, "{after_portrait:?}");
    assert!((after_portrait.pdf_visible_box[3] - 841.89).abs() < 1.0, "{after_portrait:?}");
    assert_eq!(
        app.core().tools.text_editor().page_box.inspect_count(),
        initial_inspects,
        "Portrait preset on same source page must hit base_cache with 0 disk re-inspections"
    );

    // Click Landscape preset -> returns to [0, 0, 841.89, 595.28], still hitting base_cache!
    app.act(UiAction::Menu { id: "crop.landscape".into() });
    app.settle();
    let after_landscape = app.core().tools.text_editor().overlay().m5.crop.expect("landscape crop overlay");
    assert!((after_landscape.pdf_visible_box[0] - 0.0).abs() < 0.5, "{after_landscape:?}");
    assert!((after_landscape.pdf_visible_box[1] - 0.0).abs() < 0.5, "{after_landscape:?}");
    assert!((after_landscape.pdf_visible_box[2] - 841.89).abs() < 1.0, "{after_landscape:?}");
    assert!((after_landscape.pdf_visible_box[3] - 595.28).abs() < 1.0, "{after_landscape:?}");
    assert_eq!(
        app.core().tools.text_editor().page_box.inspect_count(),
        initial_inspects,
        "Landscape preset on same source page must hit base_cache with 0 disk re-inspections"
    );

    // 3. Astra S9: `qa panel/menu insert.*` must be refused for Control agents (requires Full + dev build).
    struct NoopListener;
    impl crate::Listener for NoopListener {
        fn model_changed(&self) {}
        fn ops_ready(&self) {}
        fn qa_request(&self, _id: u64, _verb: String, _value: String) {}
        fn session_ended(&self) {}
        fn copy_ready(&self) {}
        fn restore_ready(&self) {}
        fn quit_answer(&self, _answer: crate::listener::QuitAnswer) {}
        fn hand_off_quit(&self) {}
    }
    let inner = app.core();
    let qa = std::sync::Arc::new(crate::core::qa::QaBridge::new(
        std::sync::Arc::new(NoopListener),
        inner.engine.clone(),
        crate::watchdog::Watchdog::new(),
        std::sync::Arc::clone(&inner.core),
    ));
    qa.attach(std::sync::Arc::downgrade(inner));
    let control = recto_agent::Actor::Agent(Level::Control);
    for (verb, value) in [
        ("panel", "insert.text_box"),
        ("panel", "insert.blank_page"),
        ("panel", "insert.paste"),
        ("menu", "insert.text_box"),
    ] {
        let qa_err = qa
            .run(
                control,
                &recto_agent::commands::Qa::QaDrive(recto_agent::commands::qa::QaDrive {
                    verb: verb.into(),
                    value: value.into(),
                    timeout_ms: None,
                    tab: None,
                }),
            )
            .expect_err("Control QA must not invoke person-acting insert.*");
        assert_eq!(qa_err.code, Code::PERMISSION_DENIED, "{verb} {value}");
    }

    // 4. Astra M3: invalid `--preset` string must never leak untrusted text into activity log_details.
    let bad_preset = recto_agent::commands::page_box::PageBox {
        tab: recto_agent::TabRef::Active,
        pages: "1".into(),
        fit_content: false,
        margin: None,
        swap_orientation: false,
        preset: Some("untrusted-secret-payload".into()),
        reset: false,
        r#box: None,
        inset: None,
        shift: None,
    };
    let logged = recto_agent::commands::Cmd::log_details(&bad_preset);
    assert_eq!(logged["preset"], "<invalid>", "untrusted preset string must be sanitized in logs: {logged}");
}

/// Failure: Modal standard size computation uses raw MediaBox instead of displayed CropBox/staged dimensions,
/// causing `crop.portrait` to target the wrong standard paper size on cropped or staged documents.
#[test]
#[allow(clippy::disallowed_methods)]
fn modal_size_uses_cropbox_and_staged_visible_dimensions() {
    use lopdf::dictionary;
    let disk = Disk::new();
    // 2-page PDF: both pages have a huge A3 MediaBox [0 0 841.89 1190.55] but Letter CropBox [0 0 612 792].
    let mut doc = lopdf::Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for _ in 0..2 {
        let cid = doc.add_object(lopdf::Stream::new(lopdf::dictionary! {}, b"0 0 0 rg 72 700 200 40 re f".to_vec()));
        let pid = doc.add_object(lopdf::dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 841.89f32.into(), 1190.55f32.into()],
            "CropBox" => vec![0.into(), 0.into(), 612.0f32.into(), 792.0f32.into()],
            "Contents" => cid,
        });
        kids.push(pid.into());
    }
    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(lopdf::dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => 2,
        }),
    );
    let cat_id = doc.add_object(lopdf::dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save");

    let pdf = disk.file("a3-media-letter-crop.pdf", &bytes);
    let app = disk.start();
    app.open(&pdf);
    app.settle();

    // `page box --preset landscape` must pick US Letter Landscape (792 x 612), NOT A3 Landscape (1190.55 x 841.89)!
    let out = run_agent(&app, Level::Full, json!({"cmd": "page_box", "pages": "1", "preset": "landscape"})).expect("preset landscape");
    let vb = out["visible_box"].as_array().expect("visible_box");
    let w = vb[2].as_f64().unwrap() - vb[0].as_f64().unwrap();
    let h = vb[3].as_f64().unwrap() - vb[1].as_f64().unwrap();
    assert!(
        (w - 792.0).abs() < 1.0 && (h - 612.0).abs() < 1.0,
        "expected Letter landscape (792x612), got {w}x{h} ({out})"
    );

    // Stage an actual box edit shrinking both pages to Legal (612 x 1008) and verify `--preset landscape` reflects the staged dimensions (Astra Round 2 S6).
    let _ = run_agent(&app, Level::Full, json!({"cmd": "page_box", "pages": "1-2", "box": "0,0,612,1008"})).expect("stage legal boxes");
    let staged_out = run_agent(&app, Level::Full, json!({"cmd": "page_box", "pages": "1", "preset": "landscape"})).expect("staged preset landscape");
    let svb = staged_out["visible_box"].as_array().expect("staged visible_box");
    let sw = svb[2].as_f64().unwrap() - svb[0].as_f64().unwrap();
    let sh = svb[3].as_f64().unwrap() - svb[1].as_f64().unwrap();
    assert!(
        (sw - 1008.0).abs() < 1.0 && (sh - 612.0).abs() < 1.0,
        "expected staged Legal landscape (1008x612), got {sw}x{sh} ({staged_out})"
    );
}

/// Failure (Astra Round 2 S1 + S8 + S9):
/// - Repeated crops drop the previous preview override while its replacement builds (causing snap-back to original PDF);
/// - Failed `PageBoxUi` inspection clears `loaded_key` and retries infinitely on every reconcile;
/// - Armed `place_box_mode` leaks across tab switches.
#[test]
fn crop_fallback_retention_failed_inspect_no_loop_and_place_box_clears_on_tab_switch() {
    let disk = Disk::new();
    let pdf_a = disk.file("tab-a.pdf", &make_clipped_portrait_pdf());
    let pdf_b = disk.file("tab-b.pdf", &make_clipped_portrait_pdf());
    let app = disk.start();
    app.open(&pdf_a);
    app.settle();
    let tab_a = app.core().host.session.with_session(|s| s.tabs().active()).expect("tab_a");
    app.open(&pdf_b);
    app.settle();
    let tab_b = app.core().host.session.with_session(|s| s.tabs().active()).expect("tab_b");

    // 1. Astra Round 2 S9: arm `place_box_mode` on Tab B, switch to Tab A while Edit Text stays active -> must disarm!
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "edit_tool.insert".into() });
    app.act(UiAction::Menu { id: "insert.text_box".into() });
    app.settle();
    assert!(app.core().tools.text_editor().overlay().m5.place_box_mode, "place_box_mode armed on origin tab");
    let _ = run_agent(&app, Level::Control, json!({"cmd": "tap", "tab": format!("#{}", tab_a.0)})).expect("switch to tab A");
    app.settle();
    assert!(
        !app.core().tools.text_editor().overlay().m5.place_box_mode,
        "place_box_mode must clear on tab switch"
    );

    // 2. Astra Round 2 S1: first crop builds preview #1; on second crop `collect_page_overrides` retains preview #1 as fallback
    // while preview #2 builds (never dropping to empty override / original uncropped PDF) and sets `preview_ready = false` until ready.
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();
    let _ = run_agent(&app, Level::Full, json!({"cmd": "page_box", "pages": "1", "preset": "portrait"})).expect("crop 1");
    app.settle();
    let crop1 = app.core().tools.text_editor().overlay().m5.crop.expect("crop1");
    assert!(
        crop1.preview.preview_ready && crop1.preview.override_gen != 0,
        "crop 1 preview should be ready with non-zero override_gen: {crop1:?}"
    );

    // Hold the session thread across crop 2 + pending-state assertion so background reconcile cannot race ahead
    // and finish the preview worker before we inspect `preview_ready == false` (Astra Round 8).
    let held_session = app.hold_session_thread();
    let _ = run_agent(&app, Level::Full, json!({"cmd": "page_box", "pages": "1", "box": "20,20,560,800"})).expect("crop 2");
    let held = crate::Held {
        tabs: std::sync::Arc::new(Vec::new()),
        contents: std::sync::Arc::new(Vec::new()),
        sidebar: std::sync::Arc::new(crate::empty_sidebar()),
        recent_key: None,
    };
    let panes = app.core().host.session.with_session(|s| crate::read(s, &held).panes);
    let q = std::sync::Arc::clone(&app.core().core);
    let (immediate, _) = crate::text_editor::collect_page_overrides(
        app.core().tools.text_editor(),
        &app.core().host.session,
        &panes,
        recto_reader::paper::PaperKind::White,
        0,
        move || q.push(crate::queue::CoreCall::Reconcile),
    );
    assert!(
        immediate.first().and_then(|m| m.get(&0)).is_some(),
        "S1: previous ready preview must remain installed as fallback while replacement builds"
    );
    let while_building = app.core().tools.text_editor().overlay().m5.crop.expect("while building");
    assert!(
        !while_building.preview.preview_ready,
        "Round 7 S1: slow/in-flight preview must keep preview_ready == false so hold is retained: {while_building:?}"
    );
    drop(held_session);
    app.settle();
    let crop2 = app.core().tools.text_editor().overlay().m5.crop.expect("crop2");
    assert!(
        crop2.preview.preview_ready && crop2.preview.override_gen != 0 && crop2.preview.override_gen != crop1.preview.override_gen,
        "crop 2 must advance override_gen: {crop1:?} -> {crop2:?}"
    );

    // Round 7 S1: when a replacement preview terminally fails (source disappears before preview materialization),
    // `preview_ready` must flip back to `true` and retire the stale fallback (`override_gen == 0`) instead of
    // pinning `preview_ready == false` indefinitely.
    std::fs::remove_file(&pdf_a).expect("remove pdf_a so crop 3 preview terminally fails");
    app.core().host.session.with_session(|s| {
        let edit = recto_core::page_box::PageBoxEdit::from_points([30.0, 30.0, 540.0, 780.0], None).unwrap();
        let _ = s.edit_pages_as(tab_a, recto_session::edit::Author::Owner, |edits| {
            edits.set_page_boxes(&[(0, Some(edit))])?;
            Ok(())
        });
    });
    app.core().core.push(crate::queue::CoreCall::Reconcile);
    app.settle();
    let after_failed_preview = app.core().tools.text_editor().overlay().m5.crop.expect("after failed preview");
    assert!(
        after_failed_preview.preview.preview_ready && after_failed_preview.preview.override_gen == 0,
        "Round 7 S1: terminal preview failure must set preview_ready == true and retire stale fallback: {after_failed_preview:?}"
    );

    // 3. Astra Round 2 S8: an unreadable/missing source file must fail inspection ONCE and never retry-loop on reconcile.
    std::fs::remove_file(&pdf_b).expect("remove pdf_b to simulate unreadable source");
    let before_count = app.core().tools.text_editor().page_box.inspect_count();
    let _ = run_agent(&app, Level::Control, json!({"cmd": "tap", "tab": format!("#{}", tab_b.0)})).expect("switch to tab B");
    app.settle();
    let after_fail = app.core().tools.text_editor().page_box.inspect_count();
    assert_eq!(after_fail, before_count + 1, "expected exactly 1 failed inspect on unreadable tab_b");
    // Repeated reconciles must NOT spawn another inspection worker!
    for _ in 0..3 {
        app.core().core.push(crate::queue::CoreCall::Reconcile);
        app.settle();
    }
    assert_eq!(
        app.core().tools.text_editor().page_box.inspect_count(),
        after_fail,
        "S8: failed inspect must not loop on reconcile"
    );

    // 4. Astra Round 3 S9: on an unreadable tab where Text inspection fails (`!is_busy_or_loaded()`), arming
    // `place_box_mode`, exiting Text tool, and re-entering Text tool must NOT leave `place_box_mode` armed!
    app.act(UiAction::Menu { id: "edit_tool.insert".into() });
    app.act(UiAction::Menu { id: "insert.text_box".into() });
    app.settle();
    assert!(
        app.core().tools.text_editor().overlay().m5.place_box_mode,
        "place_box_mode armed even after failed inspection"
    );
    app.act(UiAction::Menu { id: "edit_tool.pages".into() });
    app.settle();
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();
    assert!(
        !app.core().tools.text_editor().overlay().m5.place_box_mode,
        "S9: exiting Text after failed inspection must clear place_box_mode"
    );
}

/// Failure: predefined ISO paper sizes (`A5`/`A4`/`A3`), active Portrait/Landscape selected state in the Crop
/// sidebar menu, magnetic `snap_sizes` in `CropOverlay`, or the live-reveal backdrop (and protected isolation) break.
#[test]
fn crop_iso_sizes_active_orientation_snap_sizes_and_live_reveal() {
    let disk = Disk::new();
    let pdf = disk.files().join("iso-reveal.pdf");
    std::fs::write(&pdf, make_clipped_portrait_pdf()).expect("write clipped pdf");
    let locked = disk.files().join("iso-locked.pdf");
    std::fs::write(&locked, make_locked_pdf("Secret")).expect("write locked pdf");
    let app = disk.start();
    app.open(&pdf);
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();

    // 1. Landscape A4 highlights `crop.landscape` + `crop.size_a4` in sidebar panel and emits A5/A4/A3 snap sizes.
    let panel = crate::core::editing::panel_model(&app.core().window, &app.core().published, &app.core().tools);
    let find_item = |p: &crate::menus::PanelModel, id: &str| p.sections.iter().flat_map(|s| &s.items).find(|i| i.id == id).cloned();
    assert!(
        find_item(&panel, "crop.landscape").unwrap().selected,
        "Landscape must be selected on landscape page"
    );
    assert!(
        !find_item(&panel, "crop.portrait").unwrap().selected,
        "Portrait must be unselected on landscape page"
    );
    assert!(find_item(&panel, "crop.size_a4").unwrap().selected, "A4 must be selected on A4 page");
    assert!(!find_item(&panel, "crop.size_a5").unwrap().selected);
    assert!(!find_item(&panel, "crop.size_a3").unwrap().selected);

    let crop = app.core().tools.text_editor().overlay().m5.crop.expect("crop overlay");
    assert!(crop.preview.is_landscape);
    assert_eq!(crop.preview.active_paper, Some("a4"));
    let snap_labels: Vec<&str> = crop.preview.snap_sizes.iter().map(|s| s.label).collect();
    assert_eq!(snap_labels, vec!["A5", "A4", "A3"]);
    assert!(crop.preview.reveal_rect.is_some(), "clipped content must expose reveal_rect");
    // Wait briefly for the sandboxed reveal thumbnail to land in `Thumbnails` and verify `crop_reveal:<id>` bytes decode cleanly.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut reveal_id = 0u64;
    while std::time::Instant::now() < deadline {
        if let Some(c) = app.core().tools.text_editor().overlay().m5.crop
            && c.preview.reveal_image_id != 0
        {
            reveal_id = c.preview.reveal_image_id;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20)); // ratchet: poll
    }
    assert_ne!(reveal_id, 0, "unprotected clipped page must render a sandboxed reveal image");
    let raw = app
        .core()
        .tools
        .text_editor()
        .font_bytes(&format!("crop_reveal:{reveal_id}"))
        .expect("crop_reveal bytes");
    assert!(raw.len() > 8);
    let rw = u32::from_le_bytes(raw[0..4].try_into().unwrap());
    let rh = u32::from_le_bytes(raw[4..8].try_into().unwrap());
    assert!(rw > 0 && rh > 0 && rw <= 768 && rh <= 768 && raw.len() == 8 + (rw as usize) * (rh as usize) * 4);
    // Reject wrong image_id (cannot probe arbitrary thumbnails).
    assert!(app.core().tools.text_editor().font_bytes(&format!("crop_reveal:{}", reveal_id + 999)).is_none());

    // 2. Toggle to Portrait: keeps A4 size (`595.28 × 841.89`) and flips selected state to Portrait + A4!
    app.act(UiAction::Menu { id: "crop.portrait".into() });
    app.settle();
    let panel = crate::core::editing::panel_model(&app.core().window, &app.core().published, &app.core().tools);
    assert!(find_item(&panel, "crop.portrait").unwrap().selected);
    assert!(!find_item(&panel, "crop.landscape").unwrap().selected);
    assert!(find_item(&panel, "crop.size_a4").unwrap().selected);

    // 3. Click A5 while Portrait is active -> `419.53 × 595.28` Portrait, A5 + Portrait selected; then Landscape -> A5 Landscape!
    app.act(UiAction::Menu { id: "crop.size_a5".into() });
    app.settle();
    let c_a5 = app.core().tools.text_editor().overlay().m5.crop.expect("crop a5");
    assert!(!c_a5.preview.is_landscape && c_a5.preview.active_paper == Some("a5"));
    assert!(((c_a5.pdf_visible_box[2] - c_a5.pdf_visible_box[0]) - 419.53).abs() < 0.1);
    assert!(((c_a5.pdf_visible_box[3] - c_a5.pdf_visible_box[1]) - 595.28).abs() < 0.1);

    app.act(UiAction::Menu { id: "crop.landscape".into() });
    app.settle();
    let c_a5l = app.core().tools.text_editor().overlay().m5.crop.expect("crop a5 landscape");
    assert!(c_a5l.preview.is_landscape && c_a5l.preview.active_paper == Some("a5"));
    assert!(((c_a5l.pdf_visible_box[2] - c_a5l.pdf_visible_box[0]) - 595.28).abs() < 0.1);
    assert!(((c_a5l.pdf_visible_box[3] - c_a5l.pdf_visible_box[1]) - 419.53).abs() < 0.1);

    // 4. Click A3 while Landscape is active -> A3 Landscape (`1190.55 × 841.89`).
    app.act(UiAction::Menu { id: "crop.size_a3".into() });
    app.settle();
    let c_a3l = app.core().tools.text_editor().overlay().m5.crop.expect("crop a3 landscape");
    assert!(c_a3l.preview.is_landscape && c_a3l.preview.active_paper == Some("a3"));

    // 4b. Reset back to clipped landscape A4 and verify Rust-owned `crop_snap:*` queries (B3 + S5 + S6).
    app.act(UiAction::Menu { id: "crop.reset".into() });
    app.settle();
    let snap_raw = app
        .core()
        .tools
        .text_editor()
        .font_bytes("crop_snap:resize:4:0,0,612,792:-15,51:8")
        .expect("crop_snap resize");
    let snap_json: serde_json::Value = serde_json::from_slice(&snap_raw).expect("snap json");
    assert_eq!(snap_json["badge"].as_str(), Some("Snap: A4 · 595 × 842 pt"));

    // 4c. S2: Both staged rotation AND `tab.view_rotation` must update displayed orientation, snap labels,
    // and invalidate/rebuild the reveal bitmap with the matching orientation.
    let wait_reveal = |old_id: u64| -> u64 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Some(c) = app.core().tools.text_editor().overlay().m5.crop
                && c.preview.reveal_image_id != 0
                && c.preview.reveal_image_id != old_id
            {
                return c.preview.reveal_image_id;
            }
            std::thread::sleep(std::time::Duration::from_millis(20)); // ratchet: poll
        }
        0
    };
    let rev_before_rot = wait_reveal(0);
    assert_ne!(rev_before_rot, 0, "reveal ready before rotation");
    app.act(UiAction::Menu { id: "rotate.right".into() });
    app.settle();
    let rev_after_rot = wait_reveal(rev_before_rot);
    assert_ne!(rev_after_rot, 0, "S2: staged rotated page must produce a fresh reveal image id");
    assert_ne!(rev_after_rot, rev_before_rot);
    app.act(UiAction::Menu { id: "edit.undo".into() });
    app.settle();
    let rev_after_undo = wait_reveal(rev_after_rot);
    assert_ne!(rev_after_undo, 0);

    // Exercise `tab.view_rotation = 1` (view-only quarter turn on landscape A4 -> displays Portrait!):
    let active_tab = app.core().host.session.with_session(|s| s.tabs().active()).expect("active tab");
    app.core().host.session.with_session(|s| {
        s.tabs_mut().set_view_rotation(active_tab, 1);
    });
    app.core().core.push(crate::queue::CoreCall::Reconcile);
    app.settle();
    let c_vrot = app.core().tools.text_editor().overlay().m5.crop.expect("crop view_rotation");
    assert!(
        !c_vrot.preview.is_landscape,
        "S2: view_rotation=1 must flip landscape A4 into displayed Portrait"
    );
    let vrot_shift_raw = app
        .core()
        .tools
        .text_editor()
        .font_bytes("crop_snap:shift:0,0,841.89,595.28:-48,0:8")
        .expect("vrot shift snap");
    let vrot_shift: serde_json::Value = serde_json::from_slice(&vrot_shift_raw).expect("vrot shift json");
    assert!(
        vrot_shift["badge"].as_str().is_some_and(|b| b.starts_with("Snap: Top edge")),
        "S2: view_rotation=1 local minX snap must report Top edge, got {vrot_shift}"
    );
    let rev_after_vrot = wait_reveal(rev_after_undo);
    assert_ne!(rev_after_vrot, 0, "S2: view_rotation must rebuild reveal bitmap with rotated pixels");
    // Round 3 S2: Clicking Landscape while `view_rotation = 1` (currently displayed Portrait) must honor
    // `view_rotation` in `PageBox` execution so the resulting displayed page becomes Landscape!
    app.act(UiAction::Menu { id: "crop.landscape".into() });
    app.settle();
    let c_vrot_land = app.core().tools.text_editor().overlay().m5.crop.expect("crop vrot landscape");
    assert!(
        c_vrot_land.preview.is_landscape,
        "Round 3 S2: clicking Landscape under view_rotation=1 must produce displayed Landscape"
    );
    app.act(UiAction::Menu { id: "edit.undo".into() });
    app.settle();
    app.core().host.session.with_session(|s| {
        s.tabs_mut().set_view_rotation(active_tab, 0);
    });
    app.core().core.push(crate::queue::CoreCall::Reconcile);
    app.settle();
    let rev_after_vrot_reset = wait_reveal(0);
    assert_ne!(rev_after_vrot_reset, 0);

    // 4c2. S4: Switching paper (`paper.dark`) while Crop reveal is active must NOT discard the newly queued Dark reveal.
    app.act(UiAction::Menu { id: "paper.dark".into() });
    app.settle();
    let rev_dark = wait_reveal(rev_after_vrot_reset);
    assert_ne!(rev_dark, 0, "S4: paper change must preserve and complete the newly queued Dark reveal");
    app.act(UiAction::Menu { id: "paper.white".into() });
    app.settle();
    let rev_ready = wait_reveal(rev_dark);
    assert_ne!(rev_ready, 0);

    // 4c3. S1: Visible sidebar thumbnails adapt their edge to the remaining cache budget under an active 768px reveal
    // so 6 visible rows at 320px all schedule and stay resident simultaneously without starving or evicting the reveal.
    let s1_cache = recto_reader::thumbnails::Thumbnails::new();
    let s1_pe = crate::page_editor::PageEditor::new(std::sync::Arc::clone(&s1_cache));
    let s1_stamp = recto_platform::FileStamp {
        device: 9,
        inode: 99,
        size: 4096,
        mtime_ns: 99,
    };
    let rev_key = recto_reader::thumbnails::ThumbKey {
        tab: 55,
        own_file: false,
        path: PathBuf::from("/s1-reveal.pdf"),
        stamp_key: recto_reader::thumbnails::ThumbKey::stamp_key(Some(s1_stamp)),
        source_page: 0,
        extra_turns: 0,
        max_edge: 768,
        paper: recto_reader::PaperKind::White,
        hidden_version: 0,
    };
    s1_pe.sync(crate::page_editor::SyncInput {
        tab: Some(recto_session::TabId(55)),
        page_count: 6,
        current_page: 0,
        edit_mode: true,
        can_edit: true,
        has_outline: false,
        toc_open: true,
        sidebar_hidden: false,
        page_grid: false,
        withheld: false,
        hidden_version: 0,
        paper: recto_reader::PaperKind::White,
        map: recto_reader::tiles::PageMap {
            files: vec![PathBuf::from("/s1-doc.pdf")],
            own: Some(s1_stamp),
            ..recto_reader::tiles::PageMap::default()
        },
        undo_redo_titles: ("Undo", "Redo"),
        page_labels: None,
    });
    let rev_gen = s1_cache.stats().generation;
    assert!(s1_cache.set_reveal(Some(recto_reader::thumbnails::ThumbWant {
        tab: 55,
        own_file: false,
        expected_stamp: Some(s1_stamp),
        key: rev_key.clone(),
        expected_generation: rev_gen,
    })));
    assert!(s1_cache.insert(
        rev_key.clone(),
        recto_reader::thumbnails::ThumbPixels {
            image_id: 0,
            width: 768,
            height: 768,
            bgra: std::sync::Arc::from(vec![0u8; 768 * 768 * 4]),
        },
        rev_gen,
    ));
    let (s1_rows, s1_wake) = s1_pe.thumbs(0, 6, 320, |_| Some((595.0, 842.0)));
    assert_eq!(s1_rows.len(), 6);
    assert!(s1_wake);
    let s1_stats = s1_cache.stats();
    assert!(
        s1_stats.pending >= 6,
        "S1: all 6 visible rows must be scheduled at adapted edge alongside 768px reveal (pending={})",
        s1_stats.pending
    );
    let avail = s1_stats.max_bytes.saturating_sub(s1_cache.reveal_reserved_bytes());
    let expected_edge = (((avail / 7) / 8) as f64).sqrt().floor() as u16;
    assert!(
        expected_edge < 320,
        "S1: edge ({expected_edge}) must adapt down below 320px to fit 6 rows beside 768px reveal"
    );
    let s1_stamp_key = recto_reader::thumbnails::ThumbKey::stamp_key(Some(s1_stamp));
    for page_idx in 0..6u32 {
        let k = recto_reader::thumbnails::ThumbKey {
            tab: 55,
            own_file: true,
            path: PathBuf::from("/s1-doc.pdf"),
            stamp_key: s1_stamp_key,
            source_page: page_idx,
            extra_turns: 0,
            max_edge: expected_edge,
            paper: recto_reader::PaperKind::White,
            hidden_version: 0,
        };
        let e = u32::from(expected_edge);
        assert!(s1_cache.insert(
            k,
            recto_reader::thumbnails::ThumbPixels {
                image_id: 0,
                width: e,
                height: e,
                bgra: std::sync::Arc::from(vec![0u8; (e * e * 4) as usize]),
            },
            s1_stats.generation,
        ));
    }
    let (s1_rows_after, s1_wake_after) = s1_pe.thumbs(0, 6, 320, |_| Some((595.0, 842.0)));
    assert!(!s1_wake_after, "S1: all 6 adapted visible rows must remain cached with zero churn");
    assert!(s1_rows_after.iter().all(|r| r.image_id != 0), "S1: every visible row must have an image_id");
    assert!(s1_cache.get(&rev_key).is_some(), "S1: active 768px reveal must remain resident");
    assert!(s1_cache.stats().used_bytes <= s1_cache.stats().max_bytes);

    // 4d. S4: Memory pressure must immediately clear the reveal backdrop AND suppress reconstruction across reconcile.
    app.core().core.push(crate::queue::CoreCall::MemoryPressure(true));
    app.settle();
    app.core().core.push(crate::queue::CoreCall::Reconcile);
    app.settle();
    let after_mp = app.core().tools.text_editor().overlay().m5.crop.expect("crop after pressure");
    assert_eq!(after_mp.preview.reveal_image_id, 0, "S4: memory pressure must keep reveal suppressed");
    assert_eq!(app.core().tools.text_editor().previews().stats().0, 0, "S4: reveal preview PDF retired");

    // Re-entering Crop lifts pressure suppression; leaving Crop directly from a ready unprotected reveal
    // must immediately retire BOTH the reveal preview PDF AND thumbnail bytes on that exact reconcile (S1 + M2).
    app.act(UiAction::Menu { id: "edit_tool.pages".into() });
    app.settle();
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();
    let rev_again = wait_reveal(0);
    assert_ne!(rev_again, 0, "re-entering Crop restores reveal after memory pressure");
    assert!(app.core().tools.text_editor().previews().stats().0 >= 1);
    app.act(UiAction::Menu { id: "edit_tool.pages".into() });
    app.settle();
    assert_eq!(
        app.core().tools.text_editor().previews().stats().0,
        0,
        "S1: exiting Crop must retire expanded reveal preview PDF immediately"
    );
    assert_eq!(
        app.core().tools.page_editor().thumb_stats().used_bytes,
        0,
        "M2: exiting Crop must free reveal bytes immediately"
    );
    assert!(
        app.core().tools.text_editor().font_bytes(&format!("crop_reveal:{rev_again}")).is_none(),
        "M2: stale reveal id rejected after Crop exit"
    );

    // 4e. S8: `preset_for_action` rejects a mismatched originating tab so Apply All cannot leak Tab A's preset to Tab B.
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();
    assert!(
        app.core()
            .tools
            .text_editor()
            .page_box
            .preset_for_action(Some(recto_session::TabId(99_999)), crate::menus::CropAction::Portrait)
            .is_none(),
        "S8: mismatched tab must refuse stale preset resolution"
    );

    // 5. Protected tab: person sees true Landscape + A4 in `panel_model`, while agent-facing QA redaction strips
    // all document-derived Crop state (B1) and reveal stays completely disabled (Rule 5).
    app.open(&locked);
    app.settle();
    let prompt_id = app.reader().password_prompt.expect("password prompt").id;
    app.core()
        .tools
        .prompts()
        .password_answered(prompt_id, Some("Secret".into()), &app.core().core, &app.core().window);
    app.settle();
    let c_prot = app.core().tools.text_editor().overlay().m5.crop.expect("crop protected");
    assert!(c_prot.protected_tab);
    assert!(c_prot.preview.reveal_rect.is_none());
    assert_eq!(c_prot.preview.reveal_image_id, 0);
    assert!(app.core().tools.text_editor().font_bytes(&format!("crop_reveal:{reveal_id}")).is_none());

    let prot_panel = crate::core::editing::panel_model(&app.core().window, &app.core().published, &app.core().tools);
    assert!(find_item(&prot_panel, "crop.landscape").unwrap().selected, "person still sees Landscape");
    assert!(find_item(&prot_panel, "crop.size_a4").unwrap().selected, "person still sees A4");
    let mut qa_json = json!({
        "panel": {
            "open": prot_panel.open,
            "items": prot_panel.sections.iter().flat_map(|s| &s.items).map(|i| json!({
                "id": i.id,
                "title": i.title,
                "selected": i.selected,
                "enabled": i.enabled,
            })).collect::<Vec<_>>(),
        }
    });
    crate::core::qa::redact_protected_qa_panel(&mut qa_json);
    let qa_items = qa_json["panel"]["items"].as_array().expect("qa items");
    for id in [
        "crop.fit_content",
        "crop.portrait",
        "crop.landscape",
        "crop.size_a5",
        "crop.size_a4",
        "crop.size_a3",
    ] {
        let item = qa_items.iter().find(|v| v["id"] == id).expect(id);
        assert_eq!(item["selected"], json!(false), "B1: protected QA panel must redact {id}");
    }
    let fit_item = qa_items.iter().find(|v| v["id"] == "crop.fit_content").unwrap();
    assert_eq!(fit_item["title"], json!("Fit"), "B1: protected QA panel must redact Uncrop title");

    // 6. Exiting Edit Mode cleanly closes Crop.
    app.act(UiAction::Menu { id: "edit_mode.done".into() });
    app.settle();
    assert!(app.core().tools.text_editor().overlay().m5.crop.is_none());
}
