use crate::page_clipboard::PageClipboard;
use crate::saving::SaveSupport;
use crate::{Actor, Code, DrawableLoader, Level, SessionAccess, execute, parse};
use lopdf::{Dictionary, Document, Object, Stream, content::Content, content::Operation};
use recto_core::text_edit::inspect_file_page_blocks;
use recto_platform::FileStamp;
use recto_session::{JournalOutcome, Session, TabId, edit::PageEdits, record};
use recto_testpdf::TempPdf;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

type JournalDisk = Arc<Mutex<HashMap<String, Vec<u8>>>>;

struct TextEditHost {
    session: Arc<Mutex<Session<DrawableLoader>>>,
    clipboard: PageClipboard,
    keys: Option<crate::keys::PersonsKeys>,
    journal_disk: Option<JournalDisk>,
    save_support: Option<DiskJournalSaveSupport>,
}

impl TextEditHost {
    fn new() -> Self {
        Self {
            session: Arc::new(Mutex::new(Session::new(DrawableLoader))),
            clipboard: PageClipboard::new(),
            keys: None,
            journal_disk: None,
            save_support: None,
        }
    }

    fn with_keys_and_journal_disk(keys: crate::keys::PersonsKeys) -> (Self, JournalDisk) {
        let session = Arc::new(Mutex::new(Session::new(DrawableLoader)));
        let disk = Arc::new(Mutex::new(HashMap::new()));
        let save_support = DiskJournalSaveSupport {
            session: Arc::clone(&session),
            disk: Arc::clone(&disk),
        };
        let host = Self {
            session,
            clipboard: PageClipboard::new(),
            keys: Some(keys),
            journal_disk: Some(Arc::clone(&disk)),
            save_support: Some(save_support),
        };
        (host, disk)
    }

    fn flush_journals(&self) {
        let Some(disk) = &self.journal_disk else { return };
        flush_session_journals(&self.session, disk);
    }

    fn run(&self, actor: Actor, line: &str) -> Result<Value, crate::AgentError> {
        let cmd = parse(line).expect("valid command");
        execute(self, actor, &cmd, &mut Vec::new())
    }
}

fn flush_session_journals(session: &Mutex<Session<DrawableLoader>>, disk: &Mutex<HashMap<String, Vec<u8>>>) {
    let work = session.lock().unwrap().journal_desk().work();
    let mut files = disk.lock().unwrap();
    for retired in work.retired {
        files.remove(&retired);
    }
    let mut written = Vec::new();
    for append in work.appends {
        if let Some(base) = &append.base {
            let bytes = record::journal_start(&append.header, Some(base));
            files.insert(append.name.clone(), bytes);
            if let Some(old) = append.replaces.as_ref().filter(|o| **o != append.name) {
                files.remove(old);
            }
        } else {
            let entry = files.entry(append.name.clone()).or_insert_with(|| record::journal_start(&append.header, None));
            entry.extend_from_slice(&record::journal_lines(&append.ops));
        }
        written.push((append.tab, append.through, append.name));
    }
    drop(files);
    if !written.is_empty() {
        session.lock().unwrap().journal_desk().outcome(JournalOutcome {
            written,
            not_retired: Vec::new(),
            pages: Vec::new(),
        });
    }
}

struct DiskJournalSaveSupport {
    session: Arc<Mutex<Session<DrawableLoader>>>,
    disk: JournalDisk,
}

impl SaveSupport for DiskJournalSaveSupport {
    fn backups(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn note_on_disk(&self, tab: TabId, target: FileStamp) -> Result<(), String> {
        flush_session_journals(&self.session, &self.disk);
        let name = self.session.lock().unwrap().journals().name_of(tab).map(String::from);
        let Some(name) = name else { return Ok(()) };
        let files = self.disk.lock().unwrap();
        let bytes = files.get(&name).ok_or_else(|| "the save's note didn't reach the journal".to_string())?;
        let parsed = record::parse_journal(bytes, record::TEXT_EDIT_JOURNAL_VERSION).map_err(|_| "journal unreadable".to_string())?;
        let says_saving = parsed
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                record::JournalOp::Saving(t) => Some(FileStamp::from(*t)),
                _ => None,
            })
            .or_else(|| parsed.header.saving.map(FileStamp::from))
            .is_some_and(|t| t.same_contents(target));
        if says_saving {
            Ok(())
        } else {
            Err("the save's note didn't reach the journal".into())
        }
    }
}

impl SessionAccess for TextEditHost {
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
    fn saving(&self) -> Option<&dyn SaveSupport> {
        self.save_support.as_ref().map(|s| s as &dyn SaveSupport)
    }
}

#[allow(clippy::disallowed_methods)]
fn make_header_and_body_pdf_bytes() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Font".to_vec())),
        ("Subtype", Object::Name(b"Type1".to_vec())),
        ("BaseFont", Object::Name(b"Helvetica".to_vec())),
    ]));
    let resources_id = doc.add_object(Dictionary::from_iter(vec![(
        "Font",
        Object::Dictionary(Dictionary::from_iter(vec![("F1", Object::Reference(font_id))])),
    )]));
    let content = Content {
        operations: vec![
            // Running header near top of page (y=760)
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(10.0)]),
            Operation::new("Td", vec![Object::Real(72.0), Object::Real(760.0)]),
            Operation::new("Tj", vec![Object::string_literal("Annual Report 2026")]),
            Operation::new("ET", vec![]),
            // Body paragraph (y=680, 666)
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(12.0)]),
            Operation::new("Td", vec![Object::Real(72.0), Object::Real(680.0)]),
            Operation::new("Tj", vec![Object::string_literal("The quick brown fox jumps over")]),
            Operation::new("Td", vec![Object::Real(0.0), Object::Real(-14.0)]),
            Operation::new("Tj", vec![Object::string_literal("the lazy dog near the river.")]),
            Operation::new("ET", vec![]),
            // Horizontal divider rule below paragraph (y=620)
            Operation::new("re", vec![Object::Real(72.0), Object::Real(620.0), Object::Real(468.0), Object::Real(1.0)]),
            Operation::new("f", vec![]),
            // Second paragraph below divider (y=580)
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(12.0)]),
            Operation::new("Td", vec![Object::Real(72.0), Object::Real(580.0)]),
            Operation::new("Tj", vec![Object::string_literal("Untouched closing note.")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));
    let page_id = doc.add_object(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Page".to_vec())),
        ("Parent", Object::Reference(pages_id)),
        ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
        ("Resources", Object::Reference(resources_id)),
        ("Contents", Object::Reference(content_id)),
    ]));
    doc.objects.insert(
        pages_id,
        Object::Dictionary(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Pages".to_vec())),
            ("Kids", Object::Array(vec![Object::Reference(page_id)])),
            ("Count", Object::Integer(1)),
        ])),
    );
    let catalog_id = doc.add_object(Dictionary::from_iter(vec![
        ("Type", Object::Name(b"Catalog".to_vec())),
        ("Pages", Object::Reference(pages_id)),
    ]));
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn temp_header_body_pdf(name: &str) -> TempPdf {
    TempPdf::new(name, &make_header_and_body_pdf_bytes())
}

fn find_block_by_substr(blocks: &Value, needle: &str) -> Value {
    blocks["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["untrusted"]["original_text"].as_str().is_some_and(|t| t.contains(needle)))
        .cloned()
        .unwrap_or_else(|| panic!("expected block containing {needle:?} in {blocks}"))
}

/// Failure: `text-edit blocks` skips running headers or leaks raw document text outside `untrusted`.
#[test]
fn blocks_lists_running_headers_and_body_and_wraps_text_in_untrusted() {
    let pdf = temp_header_body_pdf("m3_blocks.pdf");
    let host = TextEditHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    let res = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    assert_eq!(res["count"], 3);
    let header = find_block_by_substr(&res, "Annual Report 2026");
    assert_eq!(header["kind"], "header");
    assert_eq!(header["editable"], true);
    assert_eq!(header["staged"], false);
    // Top-level block fields must not duplicate PDF-derived text or font names outside `untrusted` (Rule 6 / M4 S7).
    assert!(header.get("text").is_none());
    assert!(header.get("original_text").is_none());
    assert!(header.get("font").is_none());
    assert!(header["untrusted"]["font"].is_string());
    assert!(res.get("available_fonts").is_none());
    assert!(res["untrusted"]["available_fonts"].is_array());
}

/// Failure: preview/replace allow overflowing text, fail `--chars` editing, or mutate on overflow refusal.
#[test]
fn preview_and_replace_enforce_overflow_refusal_and_chars_range() {
    let pdf = temp_header_body_pdf("m3_preview.pdf");
    let host = TextEditHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    let blocks = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let body = find_block_by_substr(&blocks, "quick brown fox");
    let body_id = body["id"].as_str().unwrap();

    // Preview with huge text overflows and reports fits=false.
    let huge = "Overflowing text content. ".repeat(40);
    let preview = host
        .run(
            Actor::Agent(Level::ReadOnly),
            &json!({"cmd":"text_edit_preview","block":body_id,"page":1,"text":huge}).to_string(),
        )
        .unwrap();
    assert_eq!(preview["fits"], false);
    assert!(preview["overflow_chars"].as_u64().unwrap() > 0);

    // Replace with overflowing text is refused with TEXT_EDIT_OVERFLOW and leaves doc unedited.
    let err = host
        .run(
            Actor::Agent(Level::Control),
            &json!({"cmd":"text_edit_replace","block":body_id,"page":1,"text":huge}).to_string(),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::TEXT_EDIT_OVERFLOW);
    assert!(!host.session.lock().unwrap().lists().is_edited(recto_session::TabId(1)));

    // Partial `--chars` replacement ("quick" at 4..9 -> "swift").
    let res = host
        .run(
            Actor::Agent(Level::Control),
            &json!({"cmd":"text_edit_replace","block":body_id,"page":1,"text":"swift","chars":"4-9"}).to_string(),
        )
        .unwrap();
    assert_eq!(res["changed"], true);

    let after = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let updated = find_block_by_substr(&after, "quick brown fox");
    assert_eq!(updated["staged"], true);
    assert!(updated["untrusted"]["current_text"].as_str().unwrap().starts_with("The swift brown fox"));
}

/// Failure: ReadOnly can mutate text, Control can save rewrites or bypass owner-edit refusals, or Save fails to persist Unicode + header edits.
#[test]
fn replace_save_undo_redo_and_authority_levels() {
    let pdf = temp_header_body_pdf("m3_authority.pdf");
    let host = TextEditHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    let blocks = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let header_id = find_block_by_substr(&blocks, "Annual Report 2026")["id"].as_str().unwrap().to_string();
    let body_id = find_block_by_substr(&blocks, "quick brown fox")["id"].as_str().unwrap().to_string();

    // ReadOnly cannot replace or delete.
    let err = host
        .run(
            Actor::Agent(Level::ReadOnly),
            &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Nope"}).to_string(),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::PERMISSION_DENIED);
    let err = host
        .run(
            Actor::Agent(Level::ReadOnly),
            &json!({"cmd":"text_edit_delete","block":header_id,"page":1}).to_string(),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::PERMISSION_DENIED);

    // Person stages an edit and undoes it -> owner undone step is now at stake.
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Owner Header"}).to_string(),
    )
    .unwrap();
    host.run(Actor::Person, r#"{"cmd":"undo"}"#).unwrap();

    // Control agent CANNOT bypass owner-edit refusal.
    let err = host
        .run(
            Actor::Agent(Level::Control),
            &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Agent Header"}).to_string(),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::WOULD_CLEAR_REDO);

    // Person redoes, then Full agent edits both header (with Unicode fallback!) and body, and saves.
    host.run(Actor::Person, r#"{"cmd":"redo"}"#).unwrap();
    host.run(
        Actor::Agent(Level::Control),
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Summary Ωαβ 2027"}).to_string(),
    )
    .unwrap();
    // Control cannot save when an owner's text step would roll off during rewrite!
    let err = host.run(Actor::Agent(Level::Control), r#"{"cmd":"save"}"#).unwrap_err();
    assert_eq!(err.code, Code::OWNER_EDITS_AT_STAKE);

    // Full can save; verify written PDF reads back new Unicode header & keeps closing note untouched.
    host.run(
        Actor::Agent(Level::Full),
        &json!({"cmd":"text_edit_replace","block":body_id,"page":1,"text":"Short clean body."}).to_string(),
    )
    .unwrap();
    let saved = host.run(Actor::Agent(Level::Full), r#"{"cmd":"save"}"#).unwrap();
    assert_eq!(saved["writer"], "rewrite");

    let persisted = inspect_file_page_blocks(&pdf.0, None, 0).unwrap();
    assert!(persisted.iter().any(|b| b.text.contains("Summary Ωαβ 2027")), "saved blocks: {persisted:?}");
    assert!(persisted.iter().any(|b| b.text.contains("Short clean body.")));
    assert!(persisted.iter().any(|b| b.text.contains("Untouched closing note.")));
}

/// Failure: activity log details leak document or edited text payloads (Rule 6 privacy violation).
#[test]
fn activity_log_details_never_contain_document_or_edited_text() {
    let secret = "TOP-SECRET-SALARY-999999";
    for line in [
        json!({"cmd":"text_edit_blocks","page":1}).to_string(),
        json!({"cmd":"text_edit_preview","block":"blk-0123456789abcdef","page":1,"text":secret}).to_string(),
        json!({"cmd":"text_edit_replace","block":"blk-0123456789abcdef","page":1,"text":secret}).to_string(),
        json!({"cmd":"text_edit_delete","block":"blk-0123456789abcdef","page":1}).to_string(),
    ] {
        let cmd = parse(&line).unwrap();
        let details = cmd.log_details().to_string();
        assert!(!details.contains(secret), "log_details leaked text: {details}");
    }
}

/// Failure: duplicating a page with unsaved text edits loses those edits or couples the duplicate to later edits on the original.
#[test]
fn copy_and_duplicate_bake_unsaved_text_edits_independently() {
    let pdf = temp_header_body_pdf("m3_dup.pdf");
    let host = TextEditHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    let blocks = host.run(Actor::Person, r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let header_id = find_block_by_substr(&blocks, "Annual Report 2026")["id"].as_str().unwrap().to_string();

    // Edit page 1 -> duplicate page 1 (creates page 2 with baked "First Draft") -> edit page 1 again -> Save.
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"First Draft"}).to_string(),
    )
    .unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_duplicate","pages":"1"}"#).unwrap();
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Second Draft"}).to_string(),
    )
    .unwrap();
    host.run(Actor::Person, r#"{"cmd":"save"}"#).unwrap();

    let p1 = inspect_file_page_blocks(&pdf.0, None, 0).unwrap();
    let p2 = inspect_file_page_blocks(&pdf.0, None, 1).unwrap();
    assert!(p1.iter().any(|b| b.text.contains("Second Draft")), "p1: {p1:?}");
    assert!(p2.iter().any(|b| b.text.contains("First Draft")), "p2: {p2:?}");
}

/// Failure: `text-edit delete` leaves deleted text behind or paints an opaque white rectangle over it.
#[test]
fn delete_text_removes_operators_cleanly_without_white_box() {
    let pdf = temp_header_body_pdf("m3_delete.pdf");
    let host = TextEditHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    let blocks = host.run(Actor::Person, r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let body_id = find_block_by_substr(&blocks, "quick brown fox")["id"].as_str().unwrap().to_string();

    host.run(Actor::Person, &json!({"cmd":"text_edit_delete","block":body_id,"page":1}).to_string())
        .unwrap();
    host.run(Actor::Person, r#"{"cmd":"save"}"#).unwrap();

    let persisted = inspect_file_page_blocks(&pdf.0, None, 0).unwrap();
    assert!(!persisted.iter().any(|b| b.text.contains("quick brown fox")));
    assert!(persisted.iter().any(|b| b.text.contains("Annual Report 2026")));
    assert!(persisted.iter().any(|b| b.text.contains("Untouched closing note.")));

    // Verify no white-fill rectangle was injected into the page content stream.
    let doc = Document::load(&pdf.0).unwrap();
    let page_id = *doc.get_pages().get(&1).unwrap();
    let stream_bytes = doc.get_page_content(page_id);
    let decoded = String::from_utf8_lossy(&stream_bytes);
    assert!(!decoded.contains("1 1 1 rg"), "must never white-box mask deleted text: {decoded}");
}

/// Failure: agents access a password-protected PDF's text blocks, or the person cannot edit and save an encrypted PDF in place.
#[test]
#[allow(clippy::disallowed_methods)]
fn encrypted_pdf_blocks_agents_and_person_edits_and_saves_encrypted() {
    use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
    use lopdf::{EncryptionState, EncryptionVersion, Permissions};
    use std::collections::BTreeMap;

    let plain_bytes = make_header_and_body_pdf_bytes();
    let mut doc = Document::load_mem(&plain_bytes).unwrap();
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
        user_password: "secret-pw",
        owner_password: "owner-pw",
        permissions: Permissions::PRINTABLE | Permissions::COPYABLE,
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    let mut enc_bytes = Vec::new();
    doc.save_to(&mut enc_bytes).unwrap();
    let pdf = TempPdf::new("m3_encrypted.pdf", &enc_bytes);

    let stamp = recto_platform::file_stamp(&pdf.0).unwrap();
    let pw = Arc::new(recto_core::Password::new("secret-pw").unwrap());
    let expected_id = (stamp.device, stamp.inode);
    let pw_clone = Arc::clone(&pw);
    let keys = crate::keys::PersonsKeys::new(move |id| (id == expected_id).then(|| Arc::clone(&pw_clone)));
    let (host, disk) = TextEditHost::with_keys_and_journal_disk(keys);
    let facts = recto_core::inspect_with_password(&pdf.0, &pw).unwrap();
    {
        let mut s = host.session.lock().unwrap();
        let id = s.open_with_facts(&pdf.0, facts, Some(stamp), None).unwrap();
        s.tabs_mut().note_password_used(id);
        s.journals_mut().set_journaling(true);
    }

    // Agents (even Full!) are refused PROTECTED on all 4 commands.
    for line in [
        r#"{"cmd":"text_edit_blocks","page":1}"#,
        r#"{"cmd":"text_edit_preview","block":"blk-0123456789abcdef","page":1,"text":"x"}"#,
        r#"{"cmd":"text_edit_replace","block":"blk-0123456789abcdef","page":1,"text":"x"}"#,
        r#"{"cmd":"text_edit_delete","block":"blk-0123456789abcdef","page":1}"#,
    ] {
        let err = host.run(Actor::Agent(Level::Full), line).unwrap_err();
        assert_eq!(err.code, Code::PROTECTED, "agent must be refused on {line}");
    }

    // Person can inspect, rotate, edit text, and save encrypted in place with real journal-on-disk verification!
    let blocks = host.run(Actor::Person, r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let header_id = find_block_by_substr(&blocks, "Annual Report 2026")["id"].as_str().unwrap().to_string();

    // Round 6 Blocking #3 (no resurrection of undone rotation):
    // 1) Rotate protected PDF and persist journal on disk.
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    host.flush_journals();
    // 2) Edit text -> flush journal -> verify ZERO decrypted text on disk, rotation preserved, AND flush warns!
    let secret_text = "TOP-SECRET-PROTECTED-TEXT";
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":secret_text}).to_string(),
    )
    .unwrap();
    host.flush_journals();
    {
        let files = disk.lock().unwrap();
        assert!(!files.is_empty(), "non-text journal stays live for crash recovery");
        for bytes in files.values() {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains(secret_text), "decrypted protected text must never reach disk: {text}");
            let parsed = record::parse_journal(bytes, record::TEXT_EDIT_JOURNAL_VERSION).unwrap();
            let (replayed, _) = PageEdits::replay(parsed.header.file_pages, parsed.base.as_ref(), &parsed.ops).unwrap();
            assert!(replayed.is_edited(), "non-text rotation stays recoverable on crash");
        }
        let s = host.session.lock().unwrap();
        assert!(
            s.journal_look().checkpoint_if_caught_up(TabId(1)).is_none(),
            "dormancy must not evict live protected text edits"
        );
        assert!(
            s.journal_look().has_unpersisted_protected_text_edits(),
            "flush/quit must report unpersisted protected text edits"
        );
    }
    // 3) Undo text edit, then undo rotation -> flush -> verify ZERO plaintext, flush reports clean, AND
    //    replaying the persisted journal does NOT resurrect the undone rotation!
    host.run(Actor::Person, r#"{"cmd":"undo"}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"undo"}"#).unwrap();
    host.flush_journals();
    {
        let s = host.session.lock().unwrap();
        assert!(!s.journal_look().has_unpersisted_protected_text_edits());
        let files = disk.lock().unwrap();
        for bytes in files.values() {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains(secret_text), "undone protected text must never reach disk");
            let parsed = record::parse_journal(bytes, record::TEXT_EDIT_JOURNAL_VERSION).unwrap();
            let (replayed, _) = PageEdits::replay(parsed.header.file_pages, parsed.base.as_ref(), &parsed.ops).unwrap();
            assert!(!replayed.is_edited(), "undone rotation must not resurrect on restart");
        }
    }

    // Round 6 Blocking #4 (stale in-flight write outcome must NOT acknowledge newer protected checkpoint):
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    let stale_work = host.session.lock().unwrap().journal_desk().work();
    assert_eq!(stale_work.appends.len(), 1);
    let stale_through = stale_work.appends[0].through;
    let stale_name = stale_work.appends[0].name.clone();
    // Perform intervening protected text edit -> undo -> second rotation BEFORE old write finishes:
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Intervening Secret"}).to_string(),
    )
    .unwrap();
    host.run(Actor::Person, r#"{"cmd":"undo"}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    // Deliver stale outcome from the first rotation's write:
    host.session.lock().unwrap().journal_desk().outcome(JournalOutcome {
        written: vec![(TabId(1), stale_through, stale_name)],
        not_retired: Vec::new(),
        pages: Vec::new(),
    });
    let after_stale = host.session.lock().unwrap().journal_desk().work();
    assert!(
        !after_stale.appends.is_empty() && after_stale.appends[0].base.is_some() && after_stale.appends[0].through > stale_through,
        "stale write acknowledgement must not drop newer fresh checkpoint: {after_stale:?}"
    );
    host.flush_journals();

    // Round 7 Blocking #1 (stale acknowledgement across `discard` recreating the list must NOT clear the new list's
    // fresh checkpoint or overwrite its journal name):
    host.run(Actor::Person, r#"{"cmd":"discard"}"#).unwrap();
    host.flush_journals();
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Before Discard Secret"}).to_string(),
    )
    .unwrap();
    let pre_discard_work = host.session.lock().unwrap().journal_desk().work();
    assert_eq!(pre_discard_work.appends.len(), 1);
    let pre_through = pre_discard_work.appends[0].through;
    let pre_name = pre_discard_work.appends[0].name.clone();
    // Discard removes the old list, then a brand-new list is created with a rotation + protected text edit:
    host.run(Actor::Person, r#"{"cmd":"discard"}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"After Discard Secret"}).to_string(),
    )
    .unwrap();
    // Now deliver the stale pre-discard write acknowledgement:
    host.session.lock().unwrap().journal_desk().outcome(JournalOutcome {
        written: vec![(TabId(1), pre_through, pre_name)],
        not_retired: Vec::new(),
        pages: Vec::new(),
    });
    let post_discard_work = host.session.lock().unwrap().journal_desk().work();
    assert!(
        !post_discard_work.appends.is_empty() && post_discard_work.appends[0].base.is_some() && post_discard_work.appends[0].through > pre_through,
        "pre-discard write acknowledgement must not acknowledge post-discard checkpoint: {post_discard_work:?}"
    );
    host.flush_journals();

    // Round 6 Blocking #2 (real AppSaving::note_on_disk contract): persisted rotation journal + protected text edit
    // + Save MUST succeed via `SaveSupport::note_on_disk` without leaking plaintext!
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Encrypted Report 2027"}).to_string(),
    )
    .unwrap();
    host.run(Actor::Person, r#"{"cmd":"save"}"#).unwrap();
    {
        let files = disk.lock().unwrap();
        for bytes in files.values() {
            assert!(
                !String::from_utf8_lossy(bytes).contains("Encrypted Report 2027"),
                "save journal marker must never contain decrypted text"
            );
        }
    }

    // Verify file is STILL encrypted on disk and contains the edited text when unlocked with password.
    let reader = recto_core::save::open_for_save_with_password(Path::new(&pdf.0), Some(b"secret-pw")).unwrap();
    assert!(reader.is_encrypted(), "saved PDF must remain encrypted");
    let persisted = inspect_file_page_blocks(&pdf.0, Some(b"secret-pw"), 0).unwrap();
    assert!(
        persisted.iter().any(|b| b.text.contains("Encrypted Report 2027")),
        "persisted encrypted blocks: {persisted:?}"
    );
}

/// Failure (Astra M3 B6, B7, SF6, SF7, Minor):
/// - Append save drops an owner's undone text step in `redo` instead of preserving it.
/// - Control text-edit save refusal misleads with "removes pages" instead of naming text edits.
/// - Arbitrary secret string passed as `--block` leaks into `log_details()` or invalid-block error messages.
/// - Replacing a block with its original PDF text creates a spurious edit, or returning to original stays dirty.
/// - `recto text --page 1` disagrees with staged text edits before Save (also proves PDFium extraction!).
#[test]
fn round1_review_regressions_b6_b7_sf6_sf7() {
    let pdf = temp_header_body_pdf("m3_r1_regressions.pdf");
    let host = TextEditHost::new();
    host.session.lock().unwrap().open(&pdf.0).unwrap();

    let blocks = host.run(Actor::Person, r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let header_id = find_block_by_substr(&blocks, "Annual Report 2026")["id"].as_str().unwrap().to_string();

    // B7: Arbitrary secret passed as `--block` MUST be scrubbed to "invalid" in log_details and omitted from errors.
    let secret = "SECRET-CLIENT-NAME-42";
    let bad_cmd = parse(&json!({"cmd":"text_edit_replace","block":secret,"page":1,"text":"x"}).to_string()).unwrap();
    assert_eq!(bad_cmd.log_details()["block"], "invalid");
    assert!(!bad_cmd.log_details().to_string().contains(secret));
    let bad_err = execute(&host, Actor::Person, &bad_cmd, &mut Vec::new()).unwrap_err();
    assert_eq!(bad_err.code, Code::NO_SUCH_BLOCK);
    assert!(
        !bad_err.message.contains(secret),
        "error message must not echo raw block arg: {}",
        bad_err.message
    );

    // SF7: Replacing with identical original text is a clean no-op (zero edits, zero history).
    let noop = host
        .run(
            Actor::Person,
            &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Annual Report 2026"}).to_string(),
        )
        .unwrap();
    assert_eq!(noop["changed"], false);
    assert!(!host.session.lock().unwrap().lists().is_edited(recto_session::TabId(1)));

    // Stage an agent text edit first: Control save refusal must say "text edits" (not "removes pages").
    host.run(
        Actor::Agent(Level::Control),
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Agent Preview 2027"}).to_string(),
    )
    .unwrap();
    let save_err = host.run(Actor::Agent(Level::Control), r#"{"cmd":"save"}"#).unwrap_err();
    assert_eq!(save_err.code, Code::PERMISSION_DENIED);
    assert!(
        save_err.message.contains("text edits"),
        "expected text-edit refusal wording, got: {}",
        save_err.message
    );

    // Stage a person text edit: Control save refusal is OWNER_EDITS_AT_STAKE (B6), and `recto text --page 1`
    // reads the updated text through PDFium before Save (SF6!).
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Live Preview Ω 2027"}).to_string(),
    )
    .unwrap();
    let owner_err = host.run(Actor::Agent(Level::Control), r#"{"cmd":"save"}"#).unwrap_err();
    assert_eq!(owner_err.code, Code::OWNER_EDITS_AT_STAKE);
    assert!(
        owner_err.message.contains("text edits"),
        "expected text-edit owner-step wording, got: {}",
        owner_err.message
    );
    let extracted = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"text","page":1}"#).unwrap();
    let page_text = extracted["untrusted"]["text"].as_str().unwrap_or("");
    assert!(
        page_text.contains("Live Preview") && page_text.contains("2027") && !page_text.contains("Annual Report 2026"),
        "recto text must reflect staged text edit through PDFium: {page_text:?}"
    );
    // SF6: `recto search` and `recto select` MUST agree with `recto text` on staged text edits before Save!
    let searched = host.run(Actor::Agent(Level::ReadOnly), r#"{"cmd":"search","query":"Live Preview"}"#).unwrap();
    assert!(
        searched["hits"].as_array().is_some_and(|h| !h.is_empty()),
        "recto search must find staged text before Save: {searched:?}"
    );
    let selected = host.run(Actor::Agent(Level::Control), r#"{"cmd":"select","page":1,"chars":"0-12"}"#).unwrap();
    let sel_text = selected["untrusted"]["text"].as_str().unwrap_or("");
    assert!(
        sel_text.contains("Live Preview"),
        "recto select must extract staged text before Save: {sel_text:?}"
    );

    // Blocking #5: Staged preview on an unsaved-rotated page keeps coordinates in the original file's frame so
    // `select` and `highlight` never double-rotate coordinates when saved.
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    let sel_rot = host.run(Actor::Agent(Level::Control), r#"{"cmd":"select","page":1,"chars":"0-12"}"#).unwrap();
    let unrot_boxes = selected["pages"][0]["rects"].as_array().unwrap();
    let rot_boxes = sel_rot["pages"][0]["rects"].as_array().unwrap();
    assert!(!unrot_boxes.is_empty());
    assert_eq!(
        unrot_boxes, rot_boxes,
        "staged preview must not bake unsaved quarter_turns into selection rects"
    );
    host.run(Actor::Person, r#"{"cmd":"undo"}"#).unwrap();

    // SF7: Returning to original text clears staged edit -> document is no longer dirty/rewriting.
    let restored = host
        .run(
            Actor::Person,
            &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Annual Report 2026"}).to_string(),
        )
        .unwrap();
    assert_eq!(restored["changed"], true);
    assert!(!host.session.lock().unwrap().lists().is_edited(recto_session::TabId(1)));

    // B6: Person rotates page 1, edits text, undoes text edit -> Control runs Append Save ->
    // owner's undone text step MUST survive in redo!
    host.run(Actor::Person, r#"{"cmd":"discard"}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    host.run(
        Actor::Person,
        &json!({"cmd":"text_edit_replace","block":header_id,"page":1,"text":"Owner Undone Header"}).to_string(),
    )
    .unwrap();
    host.run(Actor::Person, r#"{"cmd":"undo"}"#).unwrap();
    let saved = host.run(Actor::Agent(Level::Control), r#"{"cmd":"save"}"#).unwrap();
    assert_eq!(saved["writer"], "append");
    assert_eq!(saved["can_redo"], true, "owner's undone text step must survive append save");
    let redone = host.run(Actor::Person, r#"{"cmd":"redo"}"#).unwrap();
    assert_eq!(redone["edited"], true);

    // B6 (#5): Saving a rewritten text edit MUST NOT discard earlier unrelated history (like the rotation)!
    let saved_rewrite = host.run(Actor::Person, r#"{"cmd":"save"}"#).unwrap();
    assert_eq!(saved_rewrite["writer"], "rewrite");
    assert_eq!(
        saved_rewrite["can_undo"], true,
        "unrelated rotation step before a rewritten text edit must survive Save in undo"
    );

    // Round 6 Blocking #1: `text_edit_replace` MUST call `note_who_edits(s)` so Control never inherits Full's
    // owner-eviction authority at `MAX_UNDO`, and Full is never stuck at Control's restriction.
    host.run(Actor::Person, r#"{"cmd":"discard"}"#).unwrap();
    let fresh_blocks = host.run(Actor::Person, r#"{"cmd":"text_edit_blocks","page":1}"#).unwrap();
    let fresh_id = find_block_by_substr(&fresh_blocks, "Owner Undone Header")["id"].as_str().unwrap().to_string();
    // Place an owner edit at the bottom of undo history, then fill to `MAX_UNDO` with Full page edits.
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    for _ in 1..recto_session::edit::MAX_UNDO {
        host.run(Actor::Agent(Level::Full), r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#)
            .unwrap();
    }
    // Last session editor was Full; Control's text_edit_replace MUST NOT inherit Full and MUST be refused!
    let ctrl_err = host
        .run(
            Actor::Agent(Level::Control),
            &json!({"cmd":"text_edit_replace","block":fresh_id,"page":1,"text":"Control Evict"}).to_string(),
        )
        .unwrap_err();
    assert_eq!(ctrl_err.code, "history_full", "Control must not inherit Full authority");

    // Reverse transition: a Control edit sets session authority to Control; Full's text_edit_replace
    // at `MAX_UNDO` MUST still succeed!
    host.run(Actor::Person, r#"{"cmd":"discard"}"#).unwrap();
    host.run(Actor::Person, r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#).unwrap();
    for _ in 1..recto_session::edit::MAX_UNDO {
        host.run(Actor::Agent(Level::Control), r#"{"cmd":"page_rotate","pages":"1","degrees":90}"#)
            .unwrap();
    }
    host.run(
        Actor::Agent(Level::Full),
        &json!({"cmd":"text_edit_replace","block":fresh_id,"page":1,"text":"Full Allowed"}).to_string(),
    )
    .expect("Full must not stay stuck at Control authority");
}
