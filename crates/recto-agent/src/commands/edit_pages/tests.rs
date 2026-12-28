use crate::page_clipboard::PageClipboard;
use crate::{Actor, Code, DrawableLoader, Level, SessionAccess, execute, parse};
use recto_session::Session;
use recto_testpdf::{Page, TempPdf, pages, text_lines};
use serde_json::Value;
use std::path::Path;
use std::sync::Mutex;

/// Test host with a real session-scoped `PageClipboard` (and optional person's in-memory password keyring).
struct ClipboardHost {
    session: Mutex<Session<DrawableLoader>>,
    clipboard: PageClipboard,
    keys: Option<crate::keys::PersonsKeys>,
}

impl ClipboardHost {
    fn new() -> Self {
        Self {
            session: Mutex::new(Session::new(DrawableLoader)),
            clipboard: PageClipboard::new(),
            keys: None,
        }
    }

    fn with_keys(keys: crate::keys::PersonsKeys) -> Self {
        Self {
            session: Mutex::new(Session::new(DrawableLoader)),
            clipboard: PageClipboard::new(),
            keys: Some(keys),
        }
    }

    fn run(&self, actor: Actor, line: &str) -> Result<Value, crate::AgentError> {
        let cmd = parse(line).expect("valid command");
        execute(self, actor, &cmd, &mut Vec::new())
    }
}

impl SessionAccess for ClipboardHost {
    type Loader = DrawableLoader;
    fn with<R>(&self, step: impl FnOnce(&mut Session<Self::Loader>) -> R) -> R {
        step(&mut self.session.lock().unwrap())
    }
    fn page_clipboard(&self) -> Option<&PageClipboard> {
        Some(&self.clipboard)
    }
    fn persons_keys(&self, actor: Actor) -> Option<crate::keys::PersonsKeys> {
        actor.sees_protected().then(|| self.keys.clone()).flatten()
    }
}

fn sized_page(width: u32, height: u32, label: &str) -> Page {
    let mut page = Page::new(text_lines(&[label]));
    page.media = (width as f32, height as f32);
    page
}

/// Failure: `page blank` miscomputes median dimensions (or ignores unsaved rotation), leaks virtual paths in `edits`,
/// or fails to save a real PDF whose blank page has the exact median MediaBox.
#[test]
fn median_blank_page_computes_exact_dimensions_and_saves_round_trip() {
    // 3 pages: 400x900, 800x500, 612x700 -> independent medians: width=612, height=700.
    let pdf = TempPdf::new(
        "mixed_sizes.pdf",
        &pages(&[
            sized_page(400, 900, "Page One"),
            sized_page(800, 500, "Page Two"),
            sized_page(612, 700, "Page Three"),
        ]),
    );
    let host = ClipboardHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    // Rotate page 1 (400x900) by 90° -> displayed 900x400.
    // Widths become [612, 800, 900] -> median 800; heights become [400, 500, 700] -> median 500.
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    let res = host.run(Actor::Person, r#"{"cmd":"page_blank","at":2}"#).unwrap();
    assert_eq!(res["pages"], 4);
    assert_eq!(res["blank"]["width_pt"], 800.0);
    assert_eq!(res["blank"]["height_pt"], 500.0);

    // `edits` reports blank cleanly without leaking virtual paths.
    let edits = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"edits"}"#).unwrap();
    let runs = edits["runs"].as_array().unwrap();
    let blank_run = runs.iter().find(|r| r["blank"] == true).expect("blank run in edits");
    assert_eq!(blank_run["pages"], "2");
    assert!(blank_run["untrusted"]["added_file"].is_null());
    assert_eq!(blank_run["size_pt"][0], 800.0);
    assert_eq!(blank_run["size_pt"][1], 500.0);

    // Save round-trip writes a real PDF with 4 pages and exact 800x500 blank page at index 1.
    let out = pdf.0.parent().unwrap().join("mixed_sizes_saved.pdf");
    let save_line = serde_json::json!({ "cmd": "save", "out": out }).to_string();
    host.run(Actor::Person, &save_line).unwrap();
    let reader = recto_core::save::open_for_save(&out).unwrap();
    let map = reader.page_map().unwrap();
    assert_eq!(map.len(), 4);
    let size = recto_core::blank::displayed_page_size(&reader, map.get(1).unwrap(), 0).unwrap();
    assert!((size[0] - 800.0).abs() < 0.05 && (size[1] - 500.0).abs() < 0.05);
}

/// Failure: `page blank` on a V5 AES-256 password-protected PDF fails to read page sizes with person's password
/// or fails to save back encrypted.
#[test]
#[allow(clippy::disallowed_methods)]
fn median_blank_page_works_on_password_protected_pdf_and_saves_encrypted() {
    use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
    use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let mut doc = Document::load_mem(&pages(&[sized_page(500, 700, "Secret")])).unwrap();
    doc.trailer.set(
        "ID",
        Object::Array(vec![Object::string_literal("0123456789abcdef"), Object::string_literal("fedcba9876543210")]),
    );
    let mut filters: BTreeMap<Vec<u8>, Arc<dyn CryptFilter>> = BTreeMap::new();
    filters.insert(b"StdCF".to_vec(), Arc::new(Aes256CryptFilter));
    let state = EncryptionState::try_from(EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: filters,
        file_encryption_key: &[0x5A; 32],
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        user_password: "secret",
        owner_password: "owner",
        permissions: Permissions::PRINTABLE | Permissions::COPYABLE,
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let pdf = TempPdf::new("enc_blank.pdf", &bytes);
    let stamp = recto_platform::file_stamp(&pdf.0).unwrap();

    let pw = Arc::new(recto_core::Password::new("secret").unwrap());
    let expected_id = (stamp.device, stamp.inode);
    let pw_clone = Arc::clone(&pw);
    let keys = crate::keys::PersonsKeys::new(move |id| (id == expected_id).then(|| Arc::clone(&pw_clone)));

    let host = ClipboardHost::with_keys(keys);
    let facts = recto_core::inspect_with_password(&pdf.0, &pw).unwrap();
    {
        let mut s = host.session.lock().unwrap();
        let id = s.open_with_facts(&pdf.0, facts, Some(stamp), None).unwrap();
        s.tabs_mut().note_password_used(id);
    }

    // Agent is refused on protected tab; Person succeeds and saves encrypted!
    let agent_err = host.run(Actor::Agent(Level::Full), r#"{"cmd":"page_blank","at":2}"#).unwrap_err();
    assert_eq!(agent_err.code, Code::PROTECTED);

    let res = host.run(Actor::Person, r#"{"cmd":"page_blank","at":2}"#).unwrap();
    assert_eq!(res["pages"], 2);
    assert_eq!(res["blank"]["width_pt"], 500.0);
    assert_eq!(res["blank"]["height_pt"], 700.0);

    let out = pdf.0.parent().unwrap().join("enc_blank_saved.pdf");
    let save_line = serde_json::json!({ "cmd": "save", "out": out }).to_string();
    host.run(Actor::Person, &save_line).unwrap();
    assert!(recto_core::save::open_for_save(&out).is_err(), "saved output stays encrypted");
    let reader = recto_core::save::open_for_save_with_password(&out, Some(b"secret")).unwrap();
    let map = reader.page_map().unwrap();
    assert_eq!(map.len(), 2);
    let size = recto_core::blank::displayed_page_size(&reader, map.get(1).unwrap(), 0).unwrap();
    assert!((size[0] - 500.0).abs() < 0.05 && (size[1] - 700.0).abs() < 0.05);

    // Copy/duplicate from encrypted doc is refused so plaintext is never written to disk.
    let copy_err = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap_err();
    assert_eq!(copy_err.code, Code::PROTECTED);
}

/// Failure: disjoint `page move`, `page rotate`, and `page delete` break ordering, undo/redo, or save round-trips.
#[test]
fn disjoint_move_rotate_delete_cli_and_save_round_trip() {
    let pdf = TempPdf::new(
        "disjoint.pdf",
        &pages(&[
            sized_page(400, 500, "P1"),
            sized_page(410, 500, "P2"),
            sized_page(420, 500, "P3"),
            sized_page(430, 500, "P4"),
            sized_page(440, 500, "P5"),
            sized_page(450, 500, "P6"),
        ]),
    );
    let host = ClipboardHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    // Move pages 2,4-5 to 1 -> order becomes [P2, P4, P5, P1, P3, P6].
    host.run(Actor::Person, r#"{"cmd":"page_move","pages":"2,4-5","to":1}"#).unwrap();
    // Rotate disjoint pages 1,4 by 90°.
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1,4","degrees":90}"#).unwrap();
    // Delete disjoint pages 3,6 -> leaves [P2(rot90), P4, P1(rot90), P3].
    let del = host.run(Actor::Person, r#"{"cmd":"page_delete","pages":"3,6"}"#).unwrap();
    assert_eq!(del["pages"], 4);

    // Reject overlapping/duplicate ranges.
    assert_eq!(
        host.run(Actor::Person, r#"{"cmd":"page_delete","pages":"1,1"}"#).unwrap_err().code,
        Code::BAD_PAGES
    );
    assert_eq!(
        host.run(Actor::Person, r#"{"cmd":"page_delete","pages":"1-2,2-3"}"#).unwrap_err().code,
        Code::BAD_PAGES
    );

    // Save and verify widths & rotations of all 4 surviving pages.
    let out = pdf.0.parent().unwrap().join("disjoint_saved.pdf");
    host.run(Actor::Person, &serde_json::json!({ "cmd": "save", "out": out }).to_string()).unwrap();
    let reader = recto_core::save::open_for_save(&out).unwrap();
    let map = reader.page_map().unwrap();
    assert_eq!(map.len(), 4);
    let sizes: Vec<[f32; 2]> = (0..4)
        .map(|i| recto_core::blank::displayed_page_size(&reader, map.get(i).unwrap(), 0).unwrap())
        .collect();
    // P2 rotated 90° -> 500x410; P4 -> 430x500; P1 rotated 90° -> 500x400; P3 -> 420x500.
    assert_eq!(sizes, vec![[500.0, 410.0], [430.0, 500.0], [500.0, 400.0], [420.0, 500.0]]);
}

/// Failure: `page copy` / `page paste` fails across tabs after source closes, aliases highlights across pastes,
/// leaks managed paths, or breaches Person vs Agent clipboard isolation.
#[test]
fn copy_paste_works_after_source_closes_keeps_instances_independent_and_isolates_actors() {
    let src = TempPdf::new("source.pdf", &pages(&[sized_page(400, 600, "Src One"), sized_page(450, 650, "Src Two")]));
    let dst = TempPdf::new("dest.pdf", &pages(&[sized_page(612, 792, "Dest One")]));
    let host = ClipboardHost::new();
    let (tab_a, tab_b) = {
        let mut s = host.session.lock().unwrap();
        let a = s.open(&src.0).unwrap();
        let b = s.open(&dst.0).unwrap();
        (a, b)
    };

    // Rotate page 2 in Tab A, then copy it as Person.
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_rotate", "tab": format!("#{}", tab_a.0), "pages": "2", "degrees": 90 }).to_string(),
    )
    .unwrap();
    let copied = host
        .run(
            Actor::Person,
            &serde_json::json!({ "cmd": "page_copy", "tab": format!("#{}", tab_a.0), "pages": "2" }).to_string(),
        )
        .unwrap();
    let person_token = copied["token"].as_str().unwrap().to_string();
    assert_eq!(copied["pages"], 1);

    // Agent CANNOT paste Person's token (strict actor isolation!).
    let err = host
        .run(
            Actor::Agent(Level::Full),
            &serde_json::json!({ "cmd": "page_paste", "tab": format!("#{}", tab_b.0), "from": &person_token, "at": 2 }).to_string(),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::NO_SUCH_CLIPBOARD);

    // Agent copying into its own slot NEVER overwrites Person's slot!
    let agent_copied = host
        .run(
            Actor::Agent(Level::Control),
            &serde_json::json!({ "cmd": "page_copy", "tab": format!("#{}", tab_a.0), "pages": "1" }).to_string(),
        )
        .unwrap();
    let agent_token = agent_copied["token"].as_str().unwrap().to_string();
    assert_ne!(agent_token, person_token);

    // Discard & close Tab A completely — Person's clipboard package stays valid!
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "discard", "tab": format!("#{}", tab_a.0) }).to_string(),
    )
    .unwrap();
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "close", "tab": format!("#{}", tab_a.0) }).to_string(),
    )
    .unwrap();

    // Paste Person's token TWICE into Tab B -> pages 2 and 3 are independent copies!
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_paste", "tab": format!("#{}", tab_b.0), "from": &person_token, "at": 2 }).to_string(),
    )
    .unwrap();
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_paste", "tab": format!("#{}", tab_b.0), "from": &person_token, "at": 3 }).to_string(),
    )
    .unwrap();

    // Overwriting Person's clipboard must NOT unlink the package file still referenced by Tab B!
    let pkg_path = host.clipboard.get(Actor::Person, &person_token).unwrap().path;
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_copy", "tab": format!("#{}", tab_b.0), "pages": "1" }).to_string(),
    )
    .unwrap();
    assert!(pkg_path.exists(), "referenced managed package must survive clipboard overwrite");

    // Highlight copy #1 (page 2) in Tab B; copy #2 (page 3) must remain unhighlighted.
    {
        let mut s = host.session.lock().unwrap();
        s.edit_pages(tab_b, |e| {
            let (source, page, inst) = e.slot_at(1).unwrap();
            e.mark(recto_session::edit::marks::MarkChange::Add {
                pages: vec![recto_session::edit::marks::MarkPage {
                    source,
                    page,
                    instance: Some(inst),
                    rects: vec![recto_session::edit::marks::MarkRect {
                        x: 10.0,
                        y: 10.0,
                        width: 40.0,
                        height: 12.0,
                    }],
                }],
            })
        })
        .unwrap();
        let edits = s.lists().get(tab_b).unwrap();
        let placed = recto_session::edit::marks::on_positions(edits);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].0, 1, "only the first pasted copy carries the highlight");
    }

    // `edits` labels managed copied pages cleanly without leaking temp paths.
    let edits_json = host
        .run(
            Actor::Agent(Level::ReadOnly),
            &serde_json::json!({ "cmd": "edits", "tab": format!("#{}", tab_b.0) }).to_string(),
        )
        .unwrap();
    let copied_run = edits_json["runs"].as_array().unwrap().iter().find(|r| r["added"] == true).unwrap();
    assert_eq!(copied_run["untrusted"]["added_file"], crate::COPIED_LABEL);

    // Save Tab B and confirm rotated 650x450 pasted pages survive in output PDF.
    let out = dst.0.parent().unwrap().join("dest_pasted.pdf");
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "save", "tab": format!("#{}", tab_b.0), "out": out }).to_string(),
    )
    .unwrap();
    let reader = recto_core::save::open_for_save(&out).unwrap();
    let map = reader.page_map().unwrap();
    assert_eq!(map.len(), 3);
    let pasted_size = recto_core::blank::displayed_page_size(&reader, map.get(1).unwrap(), 0).unwrap();
    assert_eq!(pasted_size, [650.0, 450.0]);
}

/// Failure: `page duplicate` fails on blank/edited pages, defaults to wrong `--at`, or exceeds 256-page copy cap.
#[test]
fn duplicate_blank_and_edited_pages_and_enforce_copy_cap() {
    let pdf = TempPdf::new("dup.pdf", &pages(&[sized_page(400, 500, "One"), sized_page(600, 800, "Two")]));
    let host = ClipboardHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    // Insert a blank page at 2, then duplicate ONLY the blank page (no source==0 pages in selection -> must not hit NoPagesLeft!).
    host.run(Actor::Person, r#"{"cmd":"page_blank","at":2}"#).unwrap();
    let dup = host.run(Actor::Person, r#"{"cmd":"page_duplicate","pages":"2"}"#).unwrap();
    assert_eq!(dup["pages"], 4);
    assert_eq!(dup["duplicated_pages"], 1);

    // 257 pages exceeds MAX_COPY_PAGES cap (256).
    let err = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1-257"}"#).unwrap_err();
    assert_eq!(err.code, Code::TOO_MANY_PAGES);
}

/// Failure: `edit tool` allows ReadOnly, accepts invalid tool names, or fails to reset to `pages` when leaving edit mode.
#[test]
fn edit_tool_toggles_and_resets_when_leaving_edit_mode() {
    let host = ClipboardHost::new();
    let refused = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"edit_tool","tool":"text"}"#).unwrap_err();
    assert_eq!(refused.code, Code::PERMISSION_DENIED);
    assert_eq!(parse(r#"{"cmd":"edit_tool","tool":"brush"}"#).unwrap_err().code, Code::USAGE);

    let on = host.run(Actor::Agent(Level::Control), r#"{"cmd":"edit_tool","tool":"text"}"#).unwrap();
    assert_eq!(on["tool"], "text");
    assert_eq!(on["edit_mode"], true);
    assert_eq!(on["changed"], true);

    // Turning edit mode off resets edit tool back to `pages`.
    host.run(Actor::Agent(Level::Control), r#"{"cmd":"edit_mode","set":"off"}"#).unwrap();
    let s = host.session.lock().unwrap();
    assert!(!s.viewing().edit_mode());
    assert_eq!(s.viewing().edit_tool(), recto_session::EditTool::Pages);
}

/// Failure: managed package GC fails to clean up unreferenced retired packages after tab discard.
#[test]
fn retired_packages_are_gc_cleaned_once_no_tab_references_them() {
    let pdf = TempPdf::new("gc.pdf", &pages(&[sized_page(400, 500, "GC")]));
    let host = ClipboardHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    let c1 = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    let t1 = c1["token"].as_str().unwrap().to_string();
    let p1 = host.clipboard.get(Actor::Person, &t1).unwrap().path;
    host.run(Actor::Person, &serde_json::json!({ "cmd": "page_paste", "from": &t1, "at": 2 }).to_string())
        .unwrap();
    // Overwrite clipboard -> p1 stays because tab references it.
    let _c2 = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    assert!(Path::new(&p1).exists());

    // Discard edits + trigger GC via next copy -> p1 is unlinked!
    host.run(Actor::Person, r#"{"cmd":"discard"}"#).unwrap();
    let _c3 = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    assert!(!Path::new(&p1).exists(), "unreferenced retired package should be unlinked");
}

/// Failure (Astra Test Gap #1 & #2): copying a page that already carries an unsaved highlight drops the highlight,
/// aliases a later highlight onto a sibling paste in the saved PDF, or misplaces a duplicated page.
#[test]
fn copy_preserves_existing_highlight_and_keeps_saved_annotations_independent_across_pastes() {
    let src = TempPdf::new("hl_src.pdf", &pages(&[sized_page(400, 600, "Alpha"), sized_page(500, 700, "Beta")]));
    let dst = TempPdf::new("hl_dst.pdf", &pages(&[sized_page(612, 792, "Gamma")]));
    let host = ClipboardHost::new();
    let (tab_a, tab_b) = {
        let mut s = host.session.lock().unwrap();
        (s.open(&src.0).unwrap(), s.open(&dst.0).unwrap())
    };

    // Add an unsaved highlight on Tab A page 1 BEFORE copying.
    {
        let mut s = host.session.lock().unwrap();
        s.edit_pages(tab_a, |e| {
            let (source, page, inst) = e.slot_at(0).unwrap();
            e.mark(recto_session::edit::marks::MarkChange::Add {
                pages: vec![recto_session::edit::marks::MarkPage {
                    source,
                    page,
                    instance: Some(inst),
                    rects: vec![recto_session::edit::marks::MarkRect {
                        x: 20.0,
                        y: 20.0,
                        width: 80.0,
                        height: 14.0,
                    }],
                }],
            })
        })
        .unwrap();
    }

    let copied = host
        .run(
            Actor::Person,
            &serde_json::json!({ "cmd": "page_copy", "tab": format!("#{}", tab_a.0), "pages": "1" }).to_string(),
        )
        .unwrap();
    let token = copied["token"].as_str().unwrap().to_string();

    // Paste TWICE into Tab B at positions 2 and 3.
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_paste", "tab": format!("#{}", tab_b.0), "from": &token, "at": 2 }).to_string(),
    )
    .unwrap();
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_paste", "tab": format!("#{}", tab_b.0), "from": &token, "at": 3 }).to_string(),
    )
    .unwrap();

    // Add a SECOND highlight ONLY on copy #1 (position 1 / page 2).
    {
        let mut s = host.session.lock().unwrap();
        s.edit_pages(tab_b, |e| {
            let (source, page, inst) = e.slot_at(1).unwrap();
            e.mark(recto_session::edit::marks::MarkChange::Add {
                pages: vec![recto_session::edit::marks::MarkPage {
                    source,
                    page,
                    instance: Some(inst),
                    rects: vec![recto_session::edit::marks::MarkRect {
                        x: 20.0,
                        y: 80.0,
                        width: 90.0,
                        height: 14.0,
                    }],
                }],
            })
        })
        .unwrap();
    }

    // Save Tab B and verify actual PDF `/Annots` counts on disk: page 2 has 2 highlights, page 3 has 1!
    let out = dst.0.parent().unwrap().join("hl_dst_saved.pdf");
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "save", "tab": format!("#{}", tab_b.0), "out": out }).to_string(),
    )
    .unwrap();
    let reader = recto_core::save::open_for_save(&out).unwrap();
    let map = reader.page_map().unwrap();
    assert_eq!(map.len(), 3);
    let annot_count = |idx: usize| -> usize {
        let entry = map.get(idx).unwrap();
        let lopdf::Object::Dictionary(dict) = reader.resolve_object(entry.id()).unwrap() else {
            return 0;
        };
        match dict.get(b"Annots").ok().and_then(|o| match o {
            lopdf::Object::Reference(id) => reader.resolve_object(*id).ok(),
            other => Some(other.clone()),
        }) {
            Some(lopdf::Object::Array(arr)) => arr.len(),
            _ => 0,
        }
    };
    assert_eq!(annot_count(0), 0, "original Gamma page untouched");
    assert_eq!(annot_count(1), 2, "copy #1 keeps copied highlight plus new independent highlight");
    assert_eq!(annot_count(2), 1, "copy #2 keeps ONLY copied highlight — zero bleed from copy #1");
}

/// Failure (Astra Should-Fix #7): inserting a blank page into a 1-page PDF and deleting its original page fails Save/Save As with NoPagesLeft.
#[test]
fn deleting_all_original_pages_and_keeping_blank_saves_cleanly() {
    let pdf = TempPdf::new("replace_all.pdf", &pages(&[sized_page(500, 700, "Original")]));
    let host = ClipboardHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    host.run(Actor::Person, r#"{"cmd":"page_blank","at":2}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_delete","pages":"1"}"#).unwrap();

    // Save As succeeds and writes the 1-page 500x700 blank PDF.
    let out = pdf.0.parent().unwrap().join("replace_all_as.pdf");
    host.run(Actor::Person, &serde_json::json!({ "cmd": "save", "out": out }).to_string()).unwrap();
    let reader = recto_core::save::open_for_save(&out).unwrap();
    let map = reader.page_map().unwrap();
    assert_eq!(map.len(), 1);
    assert_eq!(recto_core::blank::displayed_page_size(&reader, map.get(0).unwrap(), 0), Some([500.0, 700.0]));

    // Search over a tab with a blank page succeeds without disk errors or virtual path failures.
    let search_res = host.run(Actor::Person, r#"{"cmd":"search","query":"Original"}"#).unwrap();
    assert_eq!(search_res["hits"].as_array().unwrap().len(), 0);
}

/// Failure (Astra Should-Fix #8): disjoint deletion skips the next surviving page when reading one of the deleted pages.
#[test]
fn disjoint_deletion_selects_exact_next_surviving_page() {
    let pdf = TempPdf::new(
        "survive.pdf",
        &pages(&[
            sized_page(410, 500, "P1"),
            sized_page(420, 500, "P2"),
            sized_page(430, 500, "P3"),
            sized_page(440, 500, "P4"),
            sized_page(450, 500, "P5"),
            sized_page(460, 500, "P6"),
        ]),
    );
    let host = ClipboardHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();
    host.run(Actor::Person, r#"{"cmd":"goto","page":4}"#).unwrap();

    // Reading page 4 of 6; delete pages 2 and 4 -> surviving [P1, P3, P5, P6]; must land on P5 (new page 3), not P6 (new page 4)!
    let res = host.run(Actor::Person, r#"{"cmd":"page_delete","pages":"2,4"}"#).unwrap();
    assert_eq!(res["pages"], 4);
    assert_eq!(res["page"], 3, "must land on original page 5 (now page 3), not skip to page 6");
}

/// Failure (Astra Blocking #1, #3, Should-Fix #6, Test Gap #4):
/// - Mixed-source copy containing a permissions-only encrypted added PDF is allowed.
/// - Direct `open` or `page insert` of a private clipboard package bypasses actor isolation.
/// - Real clipboard host allows agent below Full to overwrite owner's undone steps on `page paste` / `page duplicate`.
/// - Durable clipboard deletes pasted packages on drop instead of preserving them across restart.
#[test]
#[allow(clippy::disallowed_methods)]
fn mixed_encrypted_copy_file_wall_owner_edits_and_durable_survival() {
    use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};

    let plain = TempPdf::new("plain_mix.pdf", &pages(&[sized_page(400, 500, "Plain")]));
    // Build a permissions-only encrypted PDF (empty user password -> opens without password, still encrypted!).
    let mut enc_doc = Document::load_mem(&pages(&[sized_page(420, 520, "Restricted")])).unwrap();
    enc_doc.trailer.set(
        "ID",
        Object::Array(vec![Object::string_literal("0123456789abcdef"), Object::string_literal("fedcba9876543210")]),
    );
    let state = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &enc_doc,
        user_password: "",
        owner_password: "owner",
        key_length: 128,
        permissions: Permissions::PRINTABLE,
    })
    .unwrap();
    enc_doc.encrypt(&state).unwrap();
    let mut enc_bytes = Vec::new();
    enc_doc.save_to(&mut enc_bytes).unwrap();
    let perm_enc = TempPdf::new("perm_only.pdf", &enc_bytes);

    let durable_dir = recto_testpdf::TempDir::new("recto-durable-pkg-");
    let host = ClipboardHost {
        session: Mutex::new(Session::new(DrawableLoader)),
        clipboard: PageClipboard::in_durable_dir(durable_dir.path().to_path_buf()),
        keys: None,
    };
    host.session.lock().unwrap().open(&plain.0).unwrap();
    // Insert the permissions-only encrypted PDF as page 2, then try copying pages 1-2 -> must refuse PROTECTED!
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_insert", "path": perm_enc.0, "at": 2 }).to_string(),
    )
    .unwrap();
    let mix_err = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1-2"}"#).unwrap_err();
    assert_eq!(mix_err.code, Code::PROTECTED, "mixed-source copy with encrypted added source must be refused");

    // Copy plain page 1 as Person -> file_wall must refuse direct `open` or `page insert` of its path!
    let c_person = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    let p_token = c_person["token"].as_str().unwrap().to_string();
    let p_path = host.clipboard.get(Actor::Person, &p_token).unwrap().path;
    assert_eq!(
        host.run(Actor::Agent(Level::Full), &serde_json::json!({ "cmd": "open", "path": &p_path }).to_string())
            .unwrap_err()
            .code,
        Code::NOT_PDF
    );
    assert_eq!(
        host.run(
            Actor::Agent(Level::Full),
            &serde_json::json!({ "cmd": "page_insert", "path": &p_path, "at": 1 }).to_string()
        )
        .unwrap_err()
        .code,
        Code::NOT_PDF
    );

    // Owner creates an undone step; agent at Control has a valid token, yet `page_paste`, `page_blank`, and `page_duplicate`
    // must ALL refuse with `would_clear_redo`!
    let c_agent = host.run(Actor::Agent(Level::Control), r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    let a_token = c_agent["token"].as_str().unwrap().to_string();
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"undo"}"#).unwrap();
    for line in [
        r#"{"cmd":"page_blank","at":1}"#.to_string(),
        serde_json::json!({ "cmd": "page_paste", "from": &a_token, "at": 1 }).to_string(),
        r#"{"cmd":"page_duplicate","pages":"1"}"#.to_string(),
    ] {
        let err = host.run(Actor::Agent(Level::Control), &line).unwrap_err();
        assert_eq!(err.code, Code::WOULD_CLEAR_REDO, "must refuse on owner's undone step: {line}");
    }

    // Paste Person's package, copy an unpasted package, then drop durable clipboard:
    // the promoted durable pasted package MUST survive on disk for restart recovery; unpasted ephemeral copies go on drop!
    host.run(
        Actor::Person,
        &serde_json::json!({ "cmd": "page_paste", "from": &p_token, "at": 1 }).to_string(),
    )
    .unwrap();
    let durable_pasted_path = host
        .clipboard
        .get(Actor::Person, &p_token)
        .unwrap()
        .durable
        .expect("paste in durable mode must promote to durable_dir")
        .0;
    let c_unpasted = host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    let unpasted_path = host.clipboard.get(Actor::Person, c_unpasted["token"].as_str().unwrap()).unwrap().path;
    drop(host);
    assert!(durable_pasted_path.exists(), "pasted durable package must survive session/clipboard drop");
    assert!(!unpasted_path.exists(), "unpasted ephemeral clipboard package should be cleaned on drop");
}

/// Failure: deleting every original page after inserting a blank page breaks in-place Save (`Target::Same`)
/// or encrypted in-place Save (AES-256) or drops original document `/Info` metadata.
#[test]
#[allow(clippy::disallowed_methods)]
fn in_place_plain_and_encrypted_save_succeed_when_all_original_pages_are_deleted() {
    use lopdf::encryption::{EncryptionState, EncryptionVersion, Permissions};
    use lopdf::{Document, Object, dictionary};

    // 1) Plain PDF with `/Info /Title` -> insert blank, delete original page 1 -> in-place Save preserves `/Info`!
    let dir = recto_testpdf::TempDir::new("recto-inplace-all-del-");
    let plain_path = dir.join("plain.pdf");
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 500.into(), 700.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    let info_id = doc.add_object(dictionary! { "Title" => Object::string_literal("Original Title") });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Info", info_id);
    doc.save(&plain_path).unwrap();

    let host = ClipboardHost {
        session: Mutex::new(Session::new(DrawableLoader)),
        clipboard: PageClipboard::new(),
        keys: None,
    };
    host.session.lock().unwrap().open(&plain_path).unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_blank","at":2}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_delete","pages":"1"}"#).unwrap();

    // Search BEFORE Save As: blank page is cleanly skipped without failing search!
    let search_before_save = host.run(Actor::Person, r#"{"cmd":"search","query":"anything"}"#).unwrap();
    assert_eq!(search_before_save["hits"].as_array().map(Vec::len), Some(0));
    assert_eq!(search_before_save["failed_pages"].as_array().map_or(0, Vec::len), 0);

    // In-place Save (`Target::Same`) via core save::save_with_password!
    let (req_pages, blank_path, blank_stamp, own_stamp) = {
        let s = host.session.lock().unwrap();
        let id = s.tabs().active().unwrap();
        let edits = s.lists().get(id).unwrap();
        let blank_size = edits.added_sources()[0].blank.unwrap();
        let [w, h] = blank_size.to_pt();
        let bp = recto_core::blank::materialize_blank(w, h).unwrap();
        let bs = recto_platform::file_stamp(&bp).ok();
        let refs: Vec<recto_core::save::PageRef> = edits
            .slots()
            .iter()
            .map(|sl| recto_core::save::PageRef {
                source: sl.source,
                page: sl.page,
                quarter_turns: sl.quarter_turns,
            })
            .collect();
        (refs, bp, bs, s.tabs().own_stamp(id))
    };
    let added = [recto_core::save::AddedFile {
        path: &blank_path,
        page_count: 1,
        stamp: blank_stamp,
    }];
    let req = recto_core::save::SaveRequest {
        path: &plain_path,
        stamp: own_stamp,
        file_pages: 1,
        pages: &req_pages,
        added: &added,
        highlights: &[],
        highlights_gone: &[],
        text_edits: &[],
        box_edits: &[],
    };
    struct AllowRewrite;
    impl recto_core::save::SaveHooks for AllowRewrite {
        fn may_rewrite(&self) -> bool {
            true
        }
    }
    let out = recto_core::save::save_with_password(&req, None, recto_core::save::Target::Same, None, &mut AllowRewrite).unwrap();
    assert_eq!(out.pages, 1);
    let saved_reader = recto_core::save::open_for_save(&plain_path).unwrap();
    assert_eq!(saved_reader.page_map().unwrap().len(), 1);
    let saved_doc = Document::load(&plain_path).unwrap();
    let info_ref = saved_doc.trailer.get(b"Info").unwrap().as_reference().unwrap();
    let info = saved_doc.get_object(info_ref).unwrap();
    assert_eq!(info.as_dict().unwrap().get(b"Title").unwrap().as_str().unwrap(), b"Original Title");

    // 2) AES-256 Encrypted PDF -> delete original page 1, keep blank -> in-place Encrypted Save preserves encryption!
    let enc_path = dir.join("enc_v5.pdf");
    let mut enc_doc = Document::with_version("1.7");
    let epages_id = enc_doc.new_object_id();
    let epage_id = enc_doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => epages_id,
        "MediaBox" => vec![0.into(), 0.into(), 450.into(), 650.into()],
    });
    enc_doc.objects.insert(
        epages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![epage_id.into()], "Count" => 1 }),
    );
    let ecatalog_id = enc_doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => epages_id });
    enc_doc.trailer.set("Root", ecatalog_id);
    enc_doc.trailer.set(
        "ID",
        Object::Array(vec![Object::string_literal("0123456789abcdef"), Object::string_literal("fedcba9876543210")]),
    );
    let mut filters: std::collections::BTreeMap<Vec<u8>, std::sync::Arc<dyn lopdf::encryption::crypt_filters::CryptFilter>> = std::collections::BTreeMap::new();
    filters.insert(b"StdCF".to_vec(), std::sync::Arc::new(lopdf::encryption::crypt_filters::Aes256CryptFilter));
    let state = EncryptionState::try_from(EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: filters,
        file_encryption_key: &[0x5A; 32],
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        user_password: "secret",
        owner_password: "owner",
        permissions: Permissions::PRINTABLE,
    })
    .unwrap();
    enc_doc.encrypt(&state).unwrap();
    enc_doc.save(&enc_path).unwrap();

    let enc_stamp = recto_platform::file_stamp(&enc_path).ok();
    let enc_blank_path = recto_core::blank::materialize_blank(450.0, 650.0).unwrap();
    let enc_blank_stamp = recto_platform::file_stamp(&enc_blank_path).ok();
    let enc_added = [recto_core::save::AddedFile {
        path: &enc_blank_path,
        page_count: 1,
        stamp: enc_blank_stamp,
    }];
    let enc_pages = [recto_core::save::PageRef {
        source: 1,
        page: 0,
        quarter_turns: 0,
    }];
    let enc_req = recto_core::save::SaveRequest {
        path: &enc_path,
        stamp: enc_stamp,
        file_pages: 1,
        pages: &enc_pages,
        added: &enc_added,
        highlights: &[],
        highlights_gone: &[],
        text_edits: &[],
        box_edits: &[],
    };
    let pw = recto_core::Password::new("secret").unwrap();
    let enc_out = recto_core::save::save_with_password(&enc_req, Some(&pw), recto_core::save::Target::Same, None, &mut AllowRewrite).unwrap();
    assert_eq!(enc_out.pages, 1);
    assert!(
        matches!(recto_core::save::open_for_save(&enc_path), Err(recto_core::save::SaveError::Protected { .. })),
        "in-place encrypted save must keep encryption intact"
    );
    let reopened = recto_core::save::open_for_save_with_password(&enc_path, Some(b"secret")).unwrap();
    assert_eq!(reopened.page_map().unwrap().len(), 1);
}

/// Failure: recovered blank virtual paths fail to resolve when the process cache is cold, or discard+re-edit
/// reproduces the same `changes` counter and bypasses pinned-target protection, or undoing an insert after an
/// older deletion shifts the cursor using the older deletion's displacement.
#[test]
fn recovered_blank_cold_cache_pinned_discard_race_and_undo_insert_cursor() {
    // 1) Cold-cache virtual blank path recovery (what journal replay produces on restart).
    let size = recto_session::edit::multi::BlankSize::from_pt(420.0, 594.0).unwrap();
    let vpath = size.virtual_path();
    let parsed = recto_core::blank::parse_blank_virtual_path(&vpath).expect("virtual blank path must parse");
    assert_eq!(parsed, [420.0, 594.0]);
    let real = recto_core::blank::materialize_blank(parsed[0], parsed[1]).unwrap();
    let reader = recto_core::save::open_for_save(&real).unwrap();
    assert_eq!(reader.page_map().unwrap().len(), 1);

    // 2) Discard + different 1-step edit reproduces `changes == Some(1)`, same `stamp`, same `pages`,
    //    yet `PinnedTarget::matches` MUST reject it via per-tab `tab_rev` + `arrangement`; editing an
    //    unrelated Tab B must NOT invalidate Tab A; and `restore` on a clean tab MUST invalidate Tab A!
    let doc = TempPdf::new("race.pdf", &pages(&[Page::new(text_lines(&["one"])), Page::new(text_lines(&["two"]))]));
    let doc_b = TempPdf::new("other.pdf", &pages(&[Page::new(text_lines(&["b"]))]));
    let mut session = Session::new(DrawableLoader);
    let id = session.open(&doc.0).unwrap();
    let id_b = session.open(&doc_b.0).unwrap();
    let clean_pinned = crate::page_clipboard::PinnedTarget::capture(&session, id);
    // Editing unrelated Tab B does NOT invalidate Tab A!
    session.edit_pages(id_b, |e| e.rotate(0, 1, 1)).unwrap();
    assert!(clean_pinned.matches(&session), "editing unrelated tab must not invalidate PinnedTarget");
    // Session restore with identical clean tab ID/stamp/pages MUST invalidate clean_pinned via `restore_gen`!
    let rec = session.to_record();
    session.restore(&rec, std::collections::HashMap::new()).unwrap();
    assert!(
        !clean_pinned.matches(&session),
        "session restore must invalidate PinnedTarget even on a clean tab"
    );

    session.edit_pages(id, |e| e.rotate(0, 1, 1)).unwrap();
    let pinned = crate::page_clipboard::PinnedTarget::capture(&session, id);
    assert!(pinned.matches(&session));
    session.discard_edits(id);
    session.edit_pages(id, |e| e.rotate(1, 1, 1)).unwrap();
    assert_eq!(session.lists().get(id).unwrap().changes(), pinned.changes.unwrap());
    assert!(!pinned.matches(&session), "discard + re-edit must invalidate PinnedTarget");

    // 2b) Disjoint page selections stay visible in activity log details (`clean_range`).
    assert_eq!(crate::clean_range("2,4-6,9"), "2,4-6,9");
    assert_eq!(crate::clean_range("bad;input"), "?");

    // 3) Undo of an insertion after an older deletion must NOT apply the older deletion's displacement!
    let six = TempPdf::new(
        "six.pdf",
        &pages(&[
            Page::new(text_lines(&["p1"])),
            Page::new(text_lines(&["p2"])),
            Page::new(text_lines(&["p3"])),
            Page::new(text_lines(&["p4"])),
            Page::new(text_lines(&["p5"])),
            Page::new(text_lines(&["p6"])),
        ]),
    );
    let mut session = Session::new(DrawableLoader);
    let id = session.open(&six.0).unwrap();
    // Delete pages 1 and 2 (0-based 0, 1) -> remaining [p3, p4, p5, p6] (4 pages).
    session.edit_pages(id, |e| e.delete(0, 2)).unwrap();
    // Insert a blank at page 3 (0-based 2) -> [p3, p4, blank, p5, p6] (5 pages).
    session.edit_pages(id, |e| e.insert_blank(2, size)).unwrap();
    // Stand on the blank (0-based 2) and undo the insertion -> blank is removed; must land on p5 (0-based 2),
    // NOT 2 - 2 = 0 (which the older deletion's displacement would wrongly produce!).
    session.go_to(id, 2).unwrap();
    assert!(session.undo_edit(id));
    assert_eq!(
        session.tabs().tab(id).unwrap().page,
        2,
        "undo of insert must not reuse older deletion displacement"
    );
}

/// Failure: a small output byte budget fails to stop streamed Append or streamed Rewrite before committing.
#[test]
#[allow(clippy::disallowed_methods)]
fn small_output_limit_stops_streamed_append_and_rewrite_packages() {
    use lopdf::{Document, Object, Stream, dictionary};

    // 1) Streamed Rewrite (2-page PDF copying page 1 ONLY -> forces Writer::Rewrite!) under a 2 KiB cap
    //    must refuse CLIPBOARD_TOO_LARGE and leave no file.
    let dir = recto_testpdf::TempDir::new("recto-small-limit-");
    let big_src = dir.join("streamed.pdf");
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let stream_id = doc.add_object(Stream::new(dictionary! {}, vec![b'Z'; 16 * 1024]));
    let page1_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Contents" => stream_id,
    });
    let page2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![page1_id.into(), page2_id.into()], "Count" => 2 }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc.save(&big_src).unwrap();

    // Verify `writer_for_request` genuinely selects Writer::Rewrite when copying 1 of 2 pages!
    let host = ClipboardHost {
        session: Mutex::new(Session::new(DrawableLoader)),
        clipboard: PageClipboard::new(),
        keys: None,
    };
    host.session.lock().unwrap().open(&big_src).unwrap();
    let out_pkg = dir.join("managed-0123456789abcdef-1.keptpages");
    let err = crate::page_clipboard::build_package_with_limit(&host, Actor::Person, &crate::TabRef::Active, &[(0, 1)], &out_pkg, false, 2048).unwrap_err();
    assert_eq!(err.code, Code::CLIPBOARD_TOO_LARGE);
    assert!(!out_pkg.exists(), "oversized rewrite package must not remain on disk");

    // 1b) Existing sentinel destination at `out_path` must NEVER be unlinked when `Target::NewFile` refuses!
    let sentinel = dir.join("managed-0123456789abcdef-99.keptpages");
    std::fs::write(&sentinel, b"DO NOT DELETE").unwrap();
    let exists_err = crate::page_clipboard::build_package(&host, Actor::Person, &crate::TabRef::Active, &[(0, 1)], &sentinel, false).unwrap_err();
    assert_eq!(exists_err.code, Code::TARGET_EXISTS);
    assert_eq!(
        std::fs::read(&sentinel).unwrap(),
        b"DO NOT DELETE",
        "failed package creation must never unlink pre-existing destination"
    );

    // 1c) Group-writable (0664) source PDF copied and pasted into durable clipboard must succeed (normalized to 0600)!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let gw_path = dir.join("group_writable.pdf");
        std::fs::write(&gw_path, pages(&[sized_page(400, 500, "GW")])).unwrap();
        std::fs::set_permissions(&gw_path, std::fs::Permissions::from_mode(0o664)).unwrap();
        let dur = recto_testpdf::TempDir::new("recto-gw-dur-");
        let dur_host = ClipboardHost {
            session: Mutex::new(Session::new(DrawableLoader)),
            clipboard: PageClipboard::in_durable_dir(dur.path().to_path_buf()),
            keys: None,
        };
        dur_host.session.lock().unwrap().open(&gw_path).unwrap();
        let cp = dur_host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
        let tok = cp["token"].as_str().unwrap();
        dur_host
            .run(Actor::Person, &serde_json::json!({ "cmd": "page_paste", "from": tok, "at": 2 }).to_string())
            .unwrap();
        let s = dur_host.session.lock().unwrap();
        let active = s.tabs().active().unwrap();
        assert_eq!(s.pages().count(active), 2);
    }

    // 2) Streamed Append via `save_as` (small base + 16 KiB added page under a 2 KiB cap) must refuse TooLarge.
    let tiny_base = TempPdf::new("tiny.pdf", &pages(&[Page::new(text_lines(&["a"]))]));
    let append_dst = dir.join("append_out.pdf");
    let big_stamp = recto_platform::file_stamp(&big_src).ok();
    let tiny_stamp = recto_platform::file_stamp(&tiny_base.0).ok();
    let added = [recto_core::save::AddedFile {
        path: &big_src,
        page_count: 2,
        stamp: big_stamp,
    }];
    let page_refs = [
        recto_core::save::PageRef {
            source: 0,
            page: 0,
            quarter_turns: 0,
        },
        recto_core::save::PageRef {
            source: 1,
            page: 0,
            quarter_turns: 0,
        },
    ];
    let req = recto_core::save::SaveRequest {
        path: &tiny_base.0,
        stamp: tiny_stamp,
        file_pages: 1,
        pages: &page_refs,
        added: &added,
        highlights: &[],
        highlights_gone: &[],
        text_edits: &[],
        box_edits: &[],
    };
    struct TinyCap;
    impl recto_core::save::SaveHooks for TinyCap {
        fn may_rewrite(&self) -> bool {
            false
        }
        fn max_output_bytes(&self) -> Option<u64> {
            Some(2048)
        }
    }
    let err = recto_core::save::save_with_password(&req, None, recto_core::save::Target::NewFile(&append_dst), None, &mut TinyCap).unwrap_err();
    assert!(
        matches!(err, recto_core::save::SaveError::TooLarge),
        "expected TooLarge on streamed append, got {err:?}"
    );
    assert!(!append_dst.exists(), "oversized append target must not exist");

    // 3) Object-level append overflow (no streams added — highlights cross the tight inline cap during object
    //    serialization, verifying `AppendError::OutputTooLarge` takes precedence over `SaveError::Failed`!).
    let obj_dst = dir.join("append_obj_overflow.pdf");
    let single_page = [recto_core::save::PageRef {
        source: 0,
        page: 0,
        quarter_turns: 0,
    }];
    let rects = [[10.0, 10.0, 50.0, 12.0]; 8];
    let highlights: Vec<_> = (0..12).map(|_| recto_core::save::NewHighlight { position: 0, rects: &rects }).collect();
    let obj_req = recto_core::save::SaveRequest {
        path: &tiny_base.0,
        stamp: tiny_stamp,
        file_pages: 1,
        pages: &single_page,
        added: &[],
        highlights: &highlights,
        highlights_gone: &[],
        text_edits: &[],
        box_edits: &[],
    };
    struct TightObjCap(u64);
    impl recto_core::save::SaveHooks for TightObjCap {
        fn may_rewrite(&self) -> bool {
            false
        }
        fn max_output_bytes(&self) -> Option<u64> {
            Some(self.0)
        }
    }
    let tight = tiny_stamp.unwrap().size + 128;
    let obj_err = recto_core::save::save_with_password(&obj_req, None, recto_core::save::Target::NewFile(&obj_dst), None, &mut TightObjCap(tight)).unwrap_err();
    assert!(
        matches!(obj_err, recto_core::save::SaveError::TooLarge),
        "expected TooLarge on object serialization overflow (not Failed), got {obj_err:?}"
    );
    assert!(!obj_dst.exists(), "overflowed object-append target must not exist");
}

/// Failure (Astra Round 5): overlapping `in_flight` guards for the same filename prematurely drop the pin on
/// the first drop, ephemeral GC ignores `in_flight` pins, or an out-of-range `page paste --at` leaks an
/// unreferenced durable package on disk.
#[test]
fn in_flight_pins_are_refcounted_honored_by_gc_and_failed_paste_leaks_no_durable_file() {
    let dir = recto_testpdf::TempDir::new("recto-r5-pin-");
    let src = dir.join("one.pdf");
    std::fs::write(&src, pages(&[sized_page(400, 500, "One")])).unwrap();

    // 1) Refcounted `in_flight` + ephemeral `collect_gc` honors pins.
    let eph = ClipboardHost {
        session: Mutex::new(Session::new(DrawableLoader)),
        clipboard: PageClipboard::new(),
        keys: None,
    };
    eph.session.lock().unwrap().open(&src).unwrap();
    let first = eph.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    let first_tok = first["token"].as_str().unwrap();
    let first_path = eph.clipboard.get(Actor::Person, first_tok).unwrap().path;
    let g1 = eph.clipboard.guard_in_flight(&first_path);
    let g2 = eph.clipboard.guard_in_flight(&first_path);
    // Replace slot so `first_path` moves into `retired_ephemeral`.
    let _second = eph.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    // Dropping g1 must keep the pin alive (refcount 2 -> 1), and `collect_gc` must NOT return `first_path`.
    drop(g1);
    let gc1 = eph.clipboard.collect_gc(&eph.session.lock().unwrap());
    assert!(!gc1.contains(&first_path), "ephemeral GC must honor refcounted in_flight pin");
    assert!(first_path.exists());
    // Dropping g2 drops refcount 1 -> 0; now `collect_gc` may reclaim it.
    drop(g2);
    let gc2 = eph.clipboard.collect_gc(&eph.session.lock().unwrap());
    assert!(gc2.contains(&first_path), "once all in_flight guards drop, retired ephemeral file is collected");

    // 2) Durable clipboard: out-of-range `--at` refuses in Lock #1 and writes ZERO durable files.
    let dur = recto_testpdf::TempDir::new("recto-r5-dur-");
    let dur_host = ClipboardHost {
        session: Mutex::new(Session::new(DrawableLoader)),
        clipboard: PageClipboard::in_durable_dir(dur.path().to_path_buf()),
        keys: None,
    };
    dur_host.session.lock().unwrap().open(&src).unwrap();
    let cp = dur_host.run(Actor::Person, r#"{"cmd":"page_copy","pages":"1"}"#).unwrap();
    let tok = cp["token"].as_str().unwrap();
    let err = dur_host
        .run(Actor::Person, &serde_json::json!({ "cmd": "page_paste", "from": tok, "at": 99 }).to_string())
        .unwrap_err();
    assert_eq!(err.code.as_str(), "page_out_of_range");
    let durable_files: Vec<_> = std::fs::read_dir(dur.path())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".keptpages")))
        .collect();
    assert!(
        durable_files.is_empty(),
        "failed out-of-range paste must not leak durable files: {durable_files:?}"
    );
}
