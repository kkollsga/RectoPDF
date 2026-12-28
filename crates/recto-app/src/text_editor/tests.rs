//! **Tier-1 unit tests for Edit Mode M4 (`text_editor`)** — zero app launches, zero sleeps.
//! Covers grapheme/IME/UTF-16 buffer math, 4-orientation coordinate round-trips, live reflow + overflow
//! blocking, copy-restriction refusal, protected-tab zero-disk-write invariant, and < 16 ms keystroke latency.
#![allow(clippy::disallowed_methods)] // Synthetic PDF fixtures use `lopdf::Document::save_to` in tests only.

use super::buffer::{TextDraftBuffer, utf8_to_utf16, utf16_to_utf8};
use super::preview;
use super::{FLAG_ALT, FLAG_CMD, FLAG_SHIFT, MAX_OVERLAY_BITMAP_BYTES, TextActionOutcome, TextEditor, pdf_to_shown_point, shown_to_pdf};
use lopdf::{
    Dictionary, Document, IndexedReader, Object, Stream,
    content::{Content, Operation},
    dictionary,
};
use recto_core::nav::Frame;
use recto_core::text_edit::LivePageContext;
use recto_session::{EditTool, TabId};
use std::sync::Arc;
use std::time::Instant;

fn make_pdf_bytes(lines: &[(&str, f64, f64, f64)], extra_ops: &[Operation]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut font_dict = Dictionary::new();
    font_dict.set("Type", "Font");
    font_dict.set("Subtype", "Type1");
    font_dict.set("BaseFont", "Helvetica");
    let font_id = doc.add_object(font_dict);

    let mut fonts = Dictionary::new();
    fonts.set("F1", font_id);
    let mut resources = Dictionary::new();
    resources.set("Font", fonts);

    let mut ops = Vec::new();
    for &(text, x, y, size) in lines {
        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(size)]));
        ops.push(Operation::new(
            "Tm",
            vec![
                Object::Real(1.0),
                Object::Real(0.0),
                Object::Real(0.0),
                Object::Real(1.0),
                Object::Real(x),
                Object::Real(y),
            ],
        ));
        ops.push(Operation::new("Tj", vec![Object::string_literal(text)]));
        ops.push(Operation::new("ET", vec![]));
    }
    ops.extend_from_slice(extra_ops);

    let content = Content { operations: ops }.encode().expect("encode");
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content));
    let mut page = Dictionary::new();
    page.set("Type", "Page");
    page.set("Parent", pages_id);
    page.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
    page.set("Resources", resources);
    page.set("Contents", content_id);
    let page_id = doc.add_object(page);

    let mut pages = Dictionary::new();
    pages.set("Type", "Pages");
    pages.set("Kids", vec![page_id.into()]);
    pages.set("Count", 1);
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let mut catalog = Dictionary::new();
    catalog.set("Type", "Catalog");
    catalog.set("Pages", pages_id);
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf).expect("save");
    buf
}

fn live_ctx(bytes: Vec<u8>) -> LivePageContext {
    let reader = IndexedReader::open_with_options(lopdf::BytesSource::new(Arc::from(bytes)), lopdf::IndexedReaderOptions::default()).expect("open");
    LivePageContext::from_reader(&reader, 0).expect("live ctx")
}

/// Failure: PDF <-> shown page coordinate transforms drift on rotated pages or non-zero CropBox origins,
/// causing clicks to miss text blocks or overlays to draw misaligned.
#[test]
fn shown_and_pdf_coordinates_invert_for_all_rotations_and_crop_origins() {
    for turns in 0..4u8 {
        let frame = Frame {
            turns,
            left: 18.0,
            bottom: 24.0,
            right: 612.0,
            top: 792.0,
        };
        for &(px, py) in &[(72.0, 700.0), (300.5, 410.25), (580.0, 40.0)] {
            let (sx, sy) = pdf_to_shown_point(frame, px, py);
            let (rx, ry) = shown_to_pdf(frame, sx, sy);
            assert!(
                (rx - px).abs() < 1e-3 && (ry - py).abs() < 1e-3,
                "turns={turns}: ({px},{py}) -> ({sx},{sy}) -> ({rx},{ry})"
            );
        }
    }
}

/// Failure: IME `NSTextInputClient` UTF-16 ranges mis-index multi-byte UTF-8 or surrogate-pair emoji,
/// panicking or corrupting composition text.
#[test]
fn buffer_handles_graphemes_ime_and_utf16_surrogate_pairs() {
    let mut buf = TextDraftBuffer::new("Hi 👋 world".into());
    assert_eq!(utf8_to_utf16(&buf.text, buf.text.len()), 11);
    assert_eq!(utf16_to_utf8(&buf.text, 5), "Hi 👋".len());

    // Delete word backward removes "world", then backspace removes the whole emoji grapheme.
    assert!(buf.delete_word_backward());
    assert_eq!(buf.text, "Hi 👋 ");
    assert!(buf.delete_backward());
    assert!(buf.delete_backward());
    assert_eq!(buf.text, "Hi ");

    // IME composition sets marked span, then replaces it on commit without leaking intermediate steps into undo.
    assert!(buf.set_marked_text("にほん", 3, 0, None));
    assert_eq!(buf.marked_utf16(), Some((3, 3)));
    assert!(buf.insert_text("日本", None));
    assert_eq!(buf.marked_utf16(), None);
    assert_eq!(buf.text, "Hi 日本");

    // Local draft undo/redo restores cleanly.
    assert!(buf.undo());
    assert_eq!(buf.text, "Hi ");
    assert!(buf.redo());
    assert_eq!(buf.text, "Hi 日本");
}

/// Failure: overflowing draft text silently commits or shrinks font size instead of blocking commit with
/// clear wording while remaining editable; or Escape fails to discard the draft cleanly.
#[test]
fn overflow_blocks_commit_while_keeping_draft_editable_and_escape_cancels() {
    let bytes = make_pdf_bytes(&[("Top line", 72.0, 700.0, 12.0), ("Next block right below", 72.0, 680.0, 12.0)], &[]);
    let ctx = live_ctx(bytes);
    let first_id = ctx.blocks()[0].id.clone();
    let editor = TextEditor::new();
    editor.install_test_context(TabId(1), 0, ctx, false, false);

    assert!(matches!(editor.click_block_id(&first_id), TextActionOutcome::Changed));
    assert!(editor.has_active_draft());

    // Type text long enough to wrap into the sibling block directly below -> overflow!
    let long = " This is a very long replacement sentence that wraps past the narrow vertical room above the sibling block and must overflow cleanly.";
    assert!(matches!(editor.insert_text(long, None), TextActionOutcome::Changed));
    let ov = editor.overlay();
    let draft = ov.draft.as_ref().expect("active draft");
    assert!(draft.status.overflow, "draft must flag overflow");
    assert!(!draft.status.can_commit, "overflowing draft must block commit");
    assert!(draft.status.overflow_banner.is_some(), "overflow banner must be populated in Rust");

    // Attempting to commit is blocked with a clear notice and keeps the draft open for shortening.
    assert!(matches!(editor.commit(), TextActionOutcome::Notice(_)));
    assert!(editor.has_active_draft(), "blocked commit keeps draft editable");

    // Shortening back into bounds restores can_commit = true and emits TextEditReplace via the ONE executor!
    assert!(matches!(editor.key("select_all", 0), TextActionOutcome::Changed));
    assert!(matches!(editor.insert_text("Short fix", None), TextActionOutcome::Changed));
    let ov2 = editor.overlay();
    assert!(!ov2.draft.as_ref().unwrap().status.overflow);
    assert!(ov2.draft.as_ref().unwrap().status.can_commit);
    match editor.commit() {
        TextActionOutcome::Command(recto_agent::Command::Edit(recto_agent::commands::Edit::TextEditReplace(cmd))) => {
            assert_eq!(cmd.block, first_id);
            assert_eq!(cmd.text, "Short fix");
            assert_eq!(cmd.page, 1);
        }
        other => panic!("expected TextEditReplace command, got {other:?}"),
    }
    // While committing, draft stays locked until acknowledged.
    assert!(matches!(editor.click_block_id(&first_id), TextActionOutcome::None));
    let _ = editor.on_commit_answered(TabId(1), 1, &first_id, Some("Short fix"), None, None, None);
    assert!(!editor.has_active_draft());

    // Re-open, type, and hit Escape -> cancels cleanly with no command and flags reconcile (S1).
    assert!(matches!(editor.click_block_id(&first_id), TextActionOutcome::Changed));
    let _ = editor.take_needs_reconcile();
    assert!(matches!(editor.insert_text("discard me", None), TextActionOutcome::Changed));
    assert!(matches!(editor.key("escape", 0), TextActionOutcome::Changed));
    assert!(!editor.has_active_draft());
    assert!(
        editor.take_needs_reconcile(),
        "Escape cancellation must request reconcile to clear artwork override"
    );
}

/// Failure: clicking an uneditable (e.g. invisible OCR `3 Tr`) block silently opens editing or fails to give
/// a clear refusal message; or copy-restricted PDF allows copying/cutting text out of a draft.
#[test]
fn refused_block_reports_clear_reason_and_copy_restriction_blocks_copy_and_cut() {
    let ocr_ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(12.0)]),
        Operation::new("Tr", vec![Object::Integer(3)]),
        Operation::new(
            "Tm",
            vec![
                Object::Real(1.0),
                Object::Real(0.0),
                Object::Real(0.0),
                Object::Real(1.0),
                Object::Real(72.0),
                Object::Real(600.0),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal("Hidden OCR layer")]),
        Operation::new("ET", vec![]),
    ];
    let bytes = make_pdf_bytes(&[("Editable heading", 72.0, 720.0, 14.0)], &ocr_ops);
    let ctx = live_ctx(bytes);
    let editable_id = ctx.blocks().iter().find(|b| b.editable).unwrap().id.clone();
    let ocr_id = ctx.blocks().iter().find(|b| !b.editable).unwrap().id.clone();

    let editor = TextEditor::new();
    editor.install_test_context(TabId(2), 0, ctx, true, true);

    match editor.click_block_id(&ocr_id) {
        TextActionOutcome::Notice(msg) => assert!(!msg.is_empty(), "refusal message must be non-empty"),
        other => panic!("expected Notice for OCR block, got {other:?}"),
    }
    assert!(!editor.has_active_draft());

    // Open editable block on copy-restricted protected tab -> copy/cut refused, qa_report redacts text.
    assert!(matches!(editor.click_block_id(&editable_id), TextActionOutcome::Changed));
    assert!(matches!(editor.key("select_all", 0), TextActionOutcome::Changed));
    assert!(matches!(editor.key("copy", 0), TextActionOutcome::Notice(_)));
    assert!(matches!(editor.key("cut", 0), TextActionOutcome::Notice(_)));
    assert!(editor.take_clipboard_text().is_none());
    // Significant #6: protected tab QA report must return a minimal object omitting page, block IDs/counts, lines, hover, and text.
    let qa = editor.qa_report();
    assert_eq!(qa["protected"], serde_json::json!(true));
    assert!(qa.get("page").is_none(), "protected qa_report must omit page");
    assert!(qa.get("blocks_total").is_none(), "protected qa_report must omit blocks_total");
    assert!(qa.get("blocks_editable").is_none(), "protected qa_report must omit blocks_editable");
    assert!(qa.get("hovered_block").is_none(), "protected qa_report must omit hovered_block");
    assert!(qa.get("draft").is_none(), "protected qa_report must omit draft details");
    assert_eq!(qa["has_draft"], serde_json::json!(true));
}

/// Failure: leaving Edit Text mode retains cached page contexts, active drafts, or queued clipboard text (Rule 1 + Significant #6).
#[test]
fn leaving_text_tool_clears_cache_and_draft_immediately() {
    let bytes = make_pdf_bytes(&[("Hello world", 72.0, 700.0, 12.0)], &[]);
    let ctx = live_ctx(bytes);
    let id = ctx.blocks()[0].id.clone();
    let editor = TextEditor::new();
    editor.install_test_context(TabId(3), 0, ctx, false, false);
    let _ = editor.click_block_id(&id);
    let _ = editor.key("select_all", 0);
    let _ = editor.key("copy", 0);
    assert!(editor.has_active_draft());

    let (spawn_worker, changed) = editor.sync(
        true,
        EditTool::Pages,
        false,
        0xFF_FF_FF,
        None,
        Some((
            1,
            Some((
                0,
                recto_agent::commands::text_edit::ExpectedPageTarget {
                    instance: None,
                    origin: (0, 0),
                },
            )),
        )),
    );
    assert!(!spawn_worker);
    assert!(changed);
    assert!(!editor.has_active_draft());
    assert!(editor.take_clipboard_text().is_none(), "clipboard must clear when leaving Edit Text");
    let ov = editor.overlay();
    assert!(!ov.active);
    assert!(ov.blocks.is_empty());
    assert!(ov.draft.is_none());
}

/// Failure: worst-case multi-paragraph typing, reflow, overlay JSON serialization, and binary-search hit-testing exceed frame budget (Significant #8).
#[test]
fn live_typing_reflow_latency_stays_well_under_frame_budget() {
    let long_para = "The quick brown fox jumps over the lazy dog across a realistic multi-sentence PDF paragraph. ".repeat(40);
    let bytes = make_pdf_bytes(
        &[
            ("The quick brown fox jumps over the lazy dog in a crisp PDF paragraph.", 72.0, 740.0, 12.0),
            ("Footer line well below", 72.0, 40.0, 10.0),
        ],
        &[],
    );
    let ctx = live_ctx(bytes);
    let id = ctx.blocks()[0].id.clone();
    let editor = TextEditor::new();
    editor.install_test_context(TabId(4), 0, ctx, false, false);
    let _ = editor.click_block_id(&id);
    let _ = editor.insert_text(&long_para[..2000], None);

    let mut worst_cpu_us = 0u64;
    for ch in " Adding live keystrokes to test reflow speed.".chars() {
        let cpu0 = recto_platform::thread::own_cpu_us();
        let wall0 = Instant::now();
        let _ = editor.insert_text(&ch.to_string(), None);
        let _ = editor.overlay_json();
        let elapsed_us = match (cpu0, recto_platform::thread::own_cpu_us()) {
            (Some(start), Some(end)) => end.saturating_sub(start),
            _ => wall0.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
        };
        worst_cpu_us = worst_cpu_us.max(elapsed_us);
    }
    // Exercise binary-search hit-testing across the long line.
    let _ = editor.click_page_point(0, 220.0, 52.0, 1, false);
    let _ = editor.key("left", FLAG_SHIFT | FLAG_ALT);
    let _ = editor.key("return", FLAG_CMD);
    // Measure exact per-thread CPU microseconds (`CLOCK_THREAD_CPUTIME_ID`) so EVERY single expensive keystroke
    // (line wrap / paragraph boundary) still fails immediately, while OS VM host preemption cannot flake CI (Astra S9).
    assert!(
        worst_cpu_us < 16_000,
        "worst live keystroke + overlay JSON took {worst_cpu_us} cpu us (budget 16,000 us)"
    );
}

/// Failure (Astra M4 Blocking #2 & Significant #4): Done / palette / block-switch silently discards edits on commit failure,
/// exits Edit Mode before commit succeeds, or loses a commit command when switching blocks; or direct agent mode switch discards a person's dirty draft.
#[test]
fn done_palette_block_switch_and_failed_commit_preserve_draft_and_defer_exit() {
    use crate::core::controls::UiAction;
    use crate::testkit::headless::Disk;

    let disk = Disk::new();
    let pdf_path = disk.files().join("m4-defer.pdf");
    let bytes = make_pdf_bytes(
        &[
            ("Quarterly Report", 72.0, 720.0, 16.0),
            ("Revenue grew steadily across all regions.", 72.0, 690.0, 12.0),
            ("Close sibling directly underneath.", 72.0, 656.0, 12.0),
        ],
        &[],
    );
    std::fs::write(&pdf_path, bytes).expect("write pdf");

    let app = disk.start();
    app.open(&pdf_path);
    app.settle();

    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();
    let editor = app.core().tools.text_editor();
    // S8: `app.settle()` must wait for off-thread text inspection without any polling loop!
    assert!(!editor.is_busy(), "settle() must wait for text inspection");
    let ov = editor.overlay();
    assert!(ov.active && ov.accepts_pointer);
    assert!(!ov.blocks.is_empty(), "blocks must already be loaded right after settle()");
    assert_eq!(ov.max_bitmap_bytes, MAX_OVERLAY_BITMAP_BYTES);
    let heading_id = ov.blocks[0].id.clone();
    let body_id = ov.blocks[1].id.clone();

    // Verify Rust-shaped glyph runs + bundled Tuffy bytes + dark-paper ink + artwork-only mask_needed flag.
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: body_id.clone(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    let d0 = editor.overlay().draft.expect("draft open");
    assert!(!d0.lines.is_empty());
    assert!(!d0.lines[0].runs.is_empty(), "lines must carry Rust-shaped glyph runs");
    assert_eq!(d0.lines[0].runs[0].x_offsets.len(), d0.lines[0].runs[0].text.chars().count());
    assert!((d0.horiz_scale - 100.0).abs() < 1e-3);
    assert!(
        editor.font_bytes("tuffy").is_some_and(|b| !b.is_empty()),
        "bundled Tuffy bytes served from Rust"
    );

    // S7: `qa_report()` must omit raw draft text even on unprotected tabs.
    let qa_unprotected = editor.qa_report();
    assert!(qa_unprotected["draft"].get("text").is_none(), "qa_report must never emit raw draft text");
    assert!(qa_unprotected["draft"]["text_len"].as_u64().unwrap_or(0) > 0);

    // 1. Direct agent `edit mode off`, `edit tool pages`, `palette --run` (B1), `close` (R3 B1),
    // `undo`/`redo` (R4 B3), and `save` (R4 B2) must ALL fail specifically with `Code::BUSY` (R5 #5).
    app.act(UiAction::TextEdit {
        op: "key".into(),
        text: "select_all".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "Draft edit in progress.".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    let expect_busy = |res: Result<serde_json::Value, recto_agent::AgentError>, label: &str| {
        let err = res.expect_err(label);
        assert_eq!(err.code, recto_agent::Code::BUSY, "{label}: expected BUSY, got {:?}", err.code);
    };
    expect_busy(app.agent(recto_agent::Level::Full, r#"{"cmd":"edit_mode","set":"off"}"#), "agent edit_mode off");
    expect_busy(
        app.agent(recto_agent::Level::Full, r#"{"cmd":"edit_tool","tool":"pages"}"#),
        "agent edit_tool pages",
    );
    expect_busy(app.agent(recto_agent::Level::Control, r#"{"cmd":"close"}"#), "agent close");
    expect_busy(app.agent(recto_agent::Level::Control, r#"{"cmd":"undo"}"#), "agent undo");
    expect_busy(app.agent(recto_agent::Level::Control, r#"{"cmd":"redo"}"#), "agent redo");
    expect_busy(app.agent(recto_agent::Level::Full, r#"{"cmd":"save"}"#), "agent save");
    // R6 #3: unresolved named selector must also fail closed with BUSY rather than slipping through unbound!
    expect_busy(
        app.agent(recto_agent::Level::Control, r#"{"cmd":"close","tab":"nonexistent.pdf"}"#),
        "agent close unresolved named selector",
    );
    assert_eq!(
        app.act(UiAction::Menu { id: "file.close".into() }).host,
        crate::menus::HostAction::ConfirmClose,
        "window file.close must ask ConfirmClose when a dirty draft is open on an otherwise clean tab (R3 B1)"
    );
    // R4 B1: close_prompt() for a draft-only document must offer Save (NOT "no unsaved changes / Close")!
    let prompt = app.core().close_prompt();
    assert!(
        prompt.buttons.iter().any(|b| b.choice == crate::saving::CloseChoice::Save),
        "close_prompt for draft-only document must offer Save, got {:?}",
        prompt.buttons
    );
    // R6 #1: Actual queued `PersonCommand::finishing(Close)` via `CoreQueue` (exercising `person::run` -> `run_for_person_reading_later`)
    // AND `after_save` must refuse to close the tab when a dirty draft exists!
    let active_tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    let finishing_close = recto_agent::Command::from(recto_agent::commands::tabs::Close {
        tab: recto_agent::TabRef::Id(active_tab),
    });
    app.core()
        .core
        .push(crate::queue::CoreCall::Run(Box::new(crate::queue::PersonCommand::finishing(
            finishing_close,
            None,
        ))));
    app.settle();
    assert!(
        app.core().host.session.with_session(|s| s.tabs().tab(active_tab).is_some()),
        "queued PersonCommand::finishing(Close) must keep tab open when a dirty draft exists (R6 #1)"
    );
    crate::core::closing::after_save(app.core(), active_tab);
    app.settle();
    assert!(
        app.core().host.session.with_session(|s| s.tabs().tab(active_tab).is_some()),
        "after_save must keep tab open when a newer dirty draft exists (R5 #3)"
    );
    let mut evs = Vec::new();
    let palette_done = app.core().host.run_menu_id(
        recto_agent::Actor::Agent(recto_agent::Level::Full),
        app.core(),
        "edit_mode.done",
        None,
        &mut evs,
    );
    assert!(
        palette_done.is_err(),
        "agent palette --run edit_mode.done must be refused while dirty draft is active (B1)"
    );
    let palette_pages = app.core().host.run_menu_id(
        recto_agent::Actor::Agent(recto_agent::Level::Full),
        app.core(),
        "edit_tool.pages",
        None,
        &mut evs,
    );
    assert!(
        palette_pages.is_err(),
        "agent palette --run edit_tool.pages must be refused while dirty draft is active (B1)"
    );
    assert!(editor.has_dirty_draft());

    // 2. Switching blocks commits the dirty first block cleanly and opens the second block upon commit success!
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: heading_id.clone(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    assert_eq!(
        editor.overlay().draft.as_ref().map(|d| d.block_id.as_str()),
        Some(heading_id.as_str()),
        "second block must open after first block's commit succeeds"
    );

    // 3. Failed commit (simulated via unit callback) preserves draft intact and does NOT exit Edit Mode!
    let tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: " 2026".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    let out = editor.commit_for_transition("edit_mode.done");
    assert!(matches!(out, TextActionOutcome::Command(_)));
    let (deferred_err, notice_err) = editor.on_commit_answered(tab, 1, &heading_id, Some("Quarterly Report 2026"), None, Some("disk conflict"), None);
    assert!(deferred_err.is_none(), "failed commit must NOT defer-exit Edit Mode");
    assert!(notice_err.is_some());
    assert!(editor.has_active_draft(), "failed commit must preserve the user's draft");
    assert_eq!(editor.overlay().draft.unwrap().status.text, "Quarterly Report 2026");

    // 4. Overflow blocks BOTH Done AND Palette `edit_mode.done`!
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "\nOverflow line 2\nOverflow line 3\nOverflow line 4\nOverflow line 5".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    assert!(editor.overlay().draft.as_ref().unwrap().status.overflow);
    assert!(editor.overlay().draft.as_ref().unwrap().status.overflow_banner_rect.is_some());
    let _ = crate::core::palette::run(app.core(), "edit_mode.done");
    app.settle();
    assert!(editor.has_active_draft(), "palette edit_mode.done must not discard overflowing draft");
    assert!(app.reader().edit_mode);

    // 5. Shorten back into bounds -> Done commits via M3 executor, defers exit until commit succeeds, and publishes preview!
    app.act(UiAction::TextEdit {
        op: "key".into(),
        text: "select_all".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "Q4 Report".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    app.act(UiAction::Menu { id: "edit_mode.done".into() });
    app.settle();
    assert!(!editor.has_active_draft());
    assert!(!app.reader().edit_mode);

    let staged = app.core().host.session.with_session(|s| {
        s.lists()
            .get(tab)
            .map(|e| recto_session::edit::text::staged_for_position(e, 0))
            .unwrap_or_default()
    });
    assert!(staged.iter().any(|(id, t)| id == &body_id && t == "Draft edit in progress."));
    assert!(staged.iter().any(|(id, t)| id == &heading_id && t == "Q4 Report"));

    // S8: `app.settle()` waits for unprotected preview PDF materialization too!
    assert!(!editor.is_busy(), "settle() must wait for preview materialization");
    assert!(editor.previews().stats().0 >= 1, "unprotected staged edit must materialize preview PDF");
    editor.shutdown();
    assert_eq!(editor.previews().stats(), (0, 0, false), "shutdown must delete all preview files and temp dir");
}

/// Failure (Astra M4 Blocking #3): > 8 edited pages trigger an infinite preview rewrite & eviction loop.
#[test]
fn preview_cache_reaches_genuine_idle_with_nine_edited_pages() {
    use crate::testkit::headless::Disk;
    use recto_core::text_edit::inspect_file_page_blocks;

    // Build a 9-page PDF where each page has one editable block.
    let mut doc = lopdf::Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(lopdf::dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(lopdf::dictionary! { "Font" => lopdf::dictionary! { "F1" => font_id } });
    let mut kids = Vec::new();
    for p in 0..9u32 {
        let stream_bytes = format!("BT /F1 12 Tf 1 0 0 1 72 700 Tm (Page {} original text) Tj ET", p + 1).into_bytes();
        let content_id = doc.add_object(lopdf::Stream::new(lopdf::dictionary! {}, stream_bytes));
        let page_id = doc.add_object(lopdf::dictionary! {
            "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id, "Contents" => content_id,
        });
        kids.push(lopdf::Object::Reference(page_id));
    }
    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(lopdf::dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 9 }),
    );
    let catalog_id = doc.add_object(lopdf::dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);

    let disk = Disk::new();
    let pdf_path = disk.files().join("nine-pages.pdf");
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save 9-page pdf");
    std::fs::write(&pdf_path, bytes).expect("write 9-page pdf");

    let app = disk.start();
    app.open(&pdf_path);
    app.settle();

    // Stage a text edit on ALL 9 pages via CLI command.
    for p in 1..=9u32 {
        let blocks = inspect_file_page_blocks(&pdf_path, None, (p - 1) as usize).expect("inspect");
        let id = &blocks[0].id;
        let cmd = format!(r#"{{"cmd":"text_edit_replace","page":{p},"block":"{id}","text":"Edited page {p}"}}"#);
        app.agent(recto_agent::Level::Control, &cmd).expect("stage text edit");
    }
    app.settle();

    let editor = app.core().tools.text_editor();
    assert!(!editor.is_busy(), "settle() must wait for preview worker to reach idle");
    let (cached, pending, _) = editor.previews().stats();
    assert_eq!(pending, 0, "preview worker must reach genuine idle with 9 edited pages");
    assert!(cached <= 4, "bounded visible working set kept cached={cached}");
}

/// Failure (Astra M4 Significant #5): IME reconversion, cancellation, active-composition undo, or Done during composition corrupts undo/redo or commits unfinished syllables.
#[test]
fn ime_reconversion_cancel_undo_and_commit_guard_are_strictly_isolated() {
    let bytes = make_pdf_bytes(&[("Hello world", 72.0, 700.0, 12.0)], &[]);
    let ctx = live_ctx(bytes);
    let id = ctx.blocks()[0].id.clone();
    let editor = TextEditor::new();
    editor.install_test_context(TabId(9), 0, ctx, false, false);
    let _ = editor.click_block_id(&id);

    // 1. Reconversion: replace "world" (UTF-16 range 6..11) with marked composition "sekai".
    let _ = editor.set_marked_text("sekai", 5, 0, Some((6, 5)));
    let d = editor.overlay().draft.unwrap();
    assert_eq!(d.status.text, "Hello sekai");
    assert_eq!(d.status.marked_utf16, Some([6, 5]));
    assert!(!d.status.can_commit, "cannot commit while IME composition is active");

    // 2. Commit & Done MUST refuse while composition is active (never silently unmark & commit).
    assert!(matches!(editor.commit(), TextActionOutcome::Notice(_)));
    assert!(matches!(editor.commit_for_transition("edit_mode.done"), TextActionOutcome::Notice(_)));
    assert!(editor.has_active_draft());

    // 3. Undo during active composition restores pre-marked text and leaves redo COMPLETELY EMPTY!
    assert!(matches!(editor.key("undo", 0), TextActionOutcome::Changed));
    let d2 = editor.overlay().draft.unwrap();
    assert_eq!(d2.status.text, "Hello world");
    assert!(d2.status.marked_utf16.is_none());
    assert!(matches!(editor.key("redo", 0), TextActionOutcome::Changed));
    assert_eq!(
        editor.overlay().draft.unwrap().status.text,
        "Hello world",
        "redo must not resurrect cancelled composition"
    );

    // 4. Escape during active composition cancels composition first without closing draft.
    let _ = editor.set_marked_text("nihon", 5, 0, Some((6, 5)));
    assert!(matches!(editor.key("escape", 0), TextActionOutcome::Changed));
    assert!(editor.has_active_draft());
    assert_eq!(editor.overlay().draft.unwrap().status.text, "Hello world");
}

/// Failure (Astra M4 Blocking #1): QA routes (`panel edit_mode.done`, `menu edit_mode.toggle`, `menu edit_tool.pages`,
/// `palette`, `mouse_down`) commit a dirty text draft at Control level or in a release build.
#[test]
fn qa_text_edit_verbs_and_commit_routes_require_full_and_are_refused_in_release() {
    use crate::core::qa::{is_text_draft_commit_item, refused_in_a_release_for_text_commit};
    use crate::testkit::headless::Disk;
    use recto_agent::commands::Qa;
    use recto_agent::commands::qa::{QaDrive, verbs};

    for verb in ["text_edit_click", "text_edit_type", "text_edit_key", "text_edit_commit", "text_edit_cancel"] {
        let info = verbs::find(verb).unwrap_or_else(|| panic!("missing QA verb {verb}"));
        assert_eq!(info.kind, verbs::QaKind::Person, "{verb} must be QaKind::Person");
        let cmd = recto_agent::Command::from(QaDrive {
            verb: verb.into(),
            value: String::new(),
            timeout_ms: None,
            tab: None,
        });
        assert_eq!(cmd.access(), recto_agent::table::Access::At(recto_agent::Level::Full));
    }

    // Release build refusal check for every text-draft commit route (including file.save — R5 #1).
    for id in ["edit_mode.done", "edit_mode.toggle", "edit_tool.pages", "file.save"] {
        assert!(is_text_draft_commit_item(id));
        assert!(refused_in_a_release_for_text_commit(true, true, id).is_err());
        assert!(refused_in_a_release_for_text_commit(false, true, id).is_ok());
    }

    // Live Control-level refusal with an active dirty draft across panel, menu, and mouse_down!
    let disk = Disk::new();
    let pdf_path = disk.files().join("auth-draft.pdf");
    std::fs::write(&pdf_path, make_pdf_bytes(&[("Hello world", 72.0, 700.0, 12.0)], &[])).expect("write");
    let app = disk.start();
    app.open(&pdf_path);
    app.settle();

    let ctx = live_ctx(std::fs::read(&pdf_path).unwrap());
    let blk_id = ctx.blocks()[0].id.clone();
    let tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    app.core().tools.text_editor().install_test_context(tab, 0, ctx, false, false);
    let _ = app.core().tools.text_editor().click_block_id(&blk_id);
    let _ = app.core().tools.text_editor().insert_text(" modified", None);
    assert!(app.core().tools.text_editor().has_dirty_draft());

    let inner = app.core();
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
    let qa = Arc::new(crate::core::qa::QaBridge::new(
        Arc::new(NoopListener),
        inner.engine.clone(),
        crate::watchdog::Watchdog::new(),
        Arc::clone(&inner.core),
    ));
    qa.attach(Arc::downgrade(inner));
    let control = recto_agent::Actor::Agent(recto_agent::Level::Control);
    for (verb, value) in [
        ("panel", "edit_mode.done"),
        ("menu", "edit_mode.toggle"),
        ("menu", "edit_tool.pages"),
        ("menu", "file.save"),
        ("button", "save"),
        ("sheet_answer", "first"),
        ("mouse_down", "1 100 100"),
    ] {
        let res = qa.run(
            control,
            &Qa::QaDrive(QaDrive {
                verb: verb.into(),
                value: value.into(),
                timeout_ms: None,
                tab: None,
            }),
        );
        let err = res.expect_err(&format!("Control agent must be refused `{verb} {value}` while a dirty text draft is active"));
        assert_eq!(
            err.code,
            recto_agent::Code::PERMISSION_DENIED,
            "`{verb} {value}` must be refused with PERMISSION_DENIED, got {:?}",
            err.code
        );
    }
    assert!(
        app.core().tools.text_editor().has_dirty_draft(),
        "refused QA routes must leave dirty draft untouched"
    );
}

/// Failure: Text Tool sidebar formatting exposes un-embedded fonts by default, fails to support explicit
/// `add_font` / `set_size` / `set_color`, or fails to commit styled edits through the shared M3 executor.
#[test]
fn text_format_embedded_only_fonts_explicit_add_size_and_color_commit() {
    use crate::core::controls::UiAction;
    use crate::testkit::headless::Disk;

    let disk = Disk::new();
    let pdf_path = disk.files().join("m4-text-format.pdf");
    let bytes = make_pdf_bytes(
        &[
            ("Quarterly Report", 72.0, 720.0, 16.0),
            ("Revenue grew steadily across all regions.", 72.0, 680.0, 12.0),
        ],
        &[],
    );
    std::fs::write(&pdf_path, bytes).expect("write pdf");

    let app = disk.start();
    app.open(&pdf_path);
    app.settle();
    let editor = app.core().tools.text_editor();

    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();

    // Panel hides Pages actions in Text mode and shows `text_format` instead!
    let panel = crate::core::editing::panel_model(&app.core().window, &app.core().published, &app.core().tools);
    assert!(
        panel.sections.iter().any(|s| s.style == crate::menus::panel_style::TEXT_FORMAT),
        "Edit Text panel must show text_format section"
    );
    assert!(
        !panel.sections.iter().flat_map(|s| &s.items).any(|i| i.id.starts_with("pages.")),
        "Edit Text panel must hide all Pages actions"
    );

    let ov = editor.overlay();
    assert!(!ov.blocks.is_empty(), "settle() must have finished page inspection");
    let fmt = ov.format.as_ref().expect("format view active in Text mode");
    assert!(!fmt.has_draft);
    assert_eq!(fmt.available_fonts.len(), 1, "only embedded PDF font F1 should be listed by default");
    assert!(fmt.available_fonts[0].in_pdf);
    assert!(fmt.addable_fonts.iter().any(|f| f.id == "std14:Courier"));

    // Open heading block, verify un-added font is refused, then explicitly add Courier, bump size, set Red, and commit!
    let heading_id = ov.blocks[0].id.clone();
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: heading_id.clone(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert!(matches!(editor.apply_format("set_font", "std14:Courier", 0), TextActionOutcome::Notice(_)));
    app.act(UiAction::TextEdit {
        op: "add_font".into(),
        text: "std14:Courier".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "set_size".into(),
        text: "+1".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "set_color".into(),
        text: "#DC2626".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });

    let ov2 = editor.overlay();
    let fmt2 = ov2.format.as_ref().expect("format view");
    assert!(fmt2.has_draft && fmt2.enabled);
    assert_eq!(fmt2.selected_font, "std14:Courier");
    assert_eq!(fmt2.color_hex, "#DC2626");
    assert!(fmt2.swatches.iter().any(|s| s.hex == "#DC2626" && s.selected));
    assert!(ov2.draft.as_ref().unwrap().status.dirty, "style-only change must mark draft dirty");

    // Commit styled edit (same text, new style!) and verify session recorded the exact TextStyleOverride.
    app.act(UiAction::TextEdit {
        op: "commit".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    assert!(!editor.has_active_draft(), "styled commit must succeed and close draft");
    let tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    let staged = app.core().host.session.with_session(|s| {
        s.lists()
            .get(tab)
            .map(|e| recto_session::edit::text::staged_for_position_styled(e, 0))
            .unwrap_or_default()
    });
    let (_, _, st) = staged.iter().find(|(id, _, _)| id == &heading_id).expect("styled staged edit");
    assert_eq!(st.font.as_deref(), Some("std14:Courier"));
    assert_eq!(st.color_rgb, Some(0xDC_26_26));
    assert!(st.font_size_tenths.is_some());
}

/// Failure (Astra M4 Round 2/3 B2, B3, #4): switching pages/tabs loses dirty draft, drops copy-restriction
/// permission on return, commits to a moved/wrong page instance, or leaves an orphan when a background tab closes.
#[test]
fn dirty_draft_survives_page_and_tab_navigation_and_commits_on_return() {
    use super::InspectTarget;
    use recto_agent::commands::text_edit::ExpectedPageTarget;

    let bytes = make_pdf_bytes(&[("Original heading", 72.0, 720.0, 14.0)], &[]);
    let ctx = live_ctx(bytes);
    let blk_id = ctx.blocks()[0].id.clone();
    let editor = TextEditor::new();
    // Mark TabId(1) copy-restricted to test R3 B2 permission preservation across tab switches!
    editor.install_test_context(TabId(1), 0, ctx, false, true);
    let pin0 = ExpectedPageTarget {
        instance: None,
        origin: (0, 0),
    };

    assert!(matches!(editor.click_block_id(&blk_id), TextActionOutcome::Changed));
    assert!(matches!(editor.insert_text(" edited", None), TextActionOutcome::Changed));
    assert!(editor.has_dirty_draft());

    let draft_gen = editor.draft_identity().expect("draft identity").0;
    // Navigate to page 2 of the same tab (without loading a new file on disk).
    let page2 = InspectTarget {
        tab: TabId(1),
        position: 1,
        page_pin: ExpectedPageTarget {
            instance: None,
            origin: (0, 1),
        },
        source_path: None,
        source_stamp: None,
        source_page: 1,
        blank_size: None,
        box_edit: None,
        use_own_pw: false,
        protected_tab: false,
        staged: Vec::new(),
        staged_added: Vec::new(),
    };
    let _ = editor.sync(true, EditTool::Text, false, 0xFF_FF_FF, Some(page2), Some((draft_gen, Some((0, pin0)))));
    assert!(editor.has_dirty_draft(), "dirty draft must survive page navigation");
    assert!(editor.overlay().draft.is_none(), "draft from page 0 must not draw on page 1");

    // R4 #4: a stale reconcile snapshot with a mismatched generation (or None) must NEVER discard the newer draft!
    let _ = editor.sync(true, EditTool::Text, false, 0xFF_FF_FF, None, Some((draft_gen.wrapping_add(99), None)));
    assert!(editor.has_dirty_draft(), "stale draft_sync generation must not drop active draft (R4 #4)");

    // Switch to UNRESTRICTED TabId(2) while TabId(1) remains open -> draft still preserved!
    let tab2 = InspectTarget {
        tab: TabId(2),
        position: 0,
        page_pin: pin0,
        source_path: None,
        source_stamp: None,
        source_page: 0,
        blank_size: None,
        box_edit: None,
        use_own_pw: false,
        protected_tab: false,
        staged: Vec::new(),
        staged_added: Vec::new(),
    };
    let _ = editor.sync(true, EditTool::Text, false, 0xFF_FF_FF, Some(tab2.clone()), Some((draft_gen, Some((0, pin0)))));
    assert!(editor.has_dirty_draft(), "dirty draft must survive tab switch");
    assert!(editor.overlay().draft.is_none(), "draft from tab 1 must not draw on tab 2");

    // Simulate page 0 moving to position 2 before returning -> draft follows its exact ExpectedPageTarget! (R3 B3)
    let back_moved = InspectTarget {
        tab: TabId(1),
        position: 2,
        page_pin: pin0,
        source_path: None,
        source_stamp: None,
        source_page: 0,
        blank_size: None,
        box_edit: None,
        use_own_pw: false,
        protected_tab: false,
        staged: Vec::new(),
        staged_added: Vec::new(),
    };
    let _ = editor.sync(true, EditTool::Text, false, 0xFF_FF_FF, Some(back_moved), Some((draft_gen, Some((2, pin0)))));
    let returned = editor.overlay().draft.expect("draft must follow its page pin to position 2");
    assert_eq!(returned.status.text, "Original heading edited");
    assert!(
        returned.status.copy_restricted,
        "draft must keep its own copy_restricted flag before re-inspection (R3 B2)"
    );
    // Copy & Cut MUST still be refused immediately on return (before inspection completes)!
    let _ = editor.key("select_all", 0);
    assert!(
        matches!(editor.key("copy", 0), TextActionOutcome::Notice(_)),
        "copy bypass on return must be blocked (R3 B2)"
    );
    assert!(
        matches!(editor.key("cut", 0), TextActionOutcome::Notice(_)),
        "cut bypass on return must be blocked (R3 B2)"
    );

    // Committing targets moved page 3 (1-based) with exact `expected_instance = Some(pin0)`!
    match editor.commit() {
        TextActionOutcome::Command(recto_agent::Command::Edit(recto_agent::commands::Edit::TextEditReplace(cmd))) => {
            assert_eq!(cmd.page, 3);
            assert_eq!(cmd.expected_instance, Some(pin0));
        }
        other => panic!("expected TextEditReplace targeting moved page 3 with expected_instance, got {other:?}"),
    }

    // R3 #4: Closing TabId(1) in the background while TabId(2) remains active (unchanged target, no reload!)
    // MUST immediately drop the orphaned draft!
    let _ = editor.sync(true, EditTool::Text, false, 0xFF_FF_FF, Some(tab2.clone()), Some((draft_gen, Some((2, pin0)))));
    assert!(editor.has_active_draft());
    let (_, notify) = editor.sync(true, EditTool::Text, false, 0xFF_FF_FF, Some(tab2), Some((draft_gen, None)));
    assert!(notify);
    assert!(
        !editor.has_active_draft(),
        "closing background draft's tab while another tab stays active must drop orphan (R3 #4)"
    );
}

/// Failure (Astra M4 Round 2 B3 & Round 3 #5): 4 wanted previews of 20 MiB each (80 MiB > 64 MiB aggregate budget)
/// either loop endlessly OR keep the evicted 4th page permanently skipped even after navigating to it.
#[test]
fn preview_cache_64mib_budget_stops_eviction_loop_without_requeueing() {
    use std::collections::HashMap;
    use std::path::PathBuf;

    let cache = Arc::new(preview::PreviewCache::default());
    let mk_key = |pos: u32| preview::PreviewKey {
        tab: TabId(1),
        position: pos,
        source_path: PathBuf::from("/tmp/big.pdf"),
        source_stamp_key: (1, 1, 100, 0),
        source_page: pos,
        edits_hash: [pos as u8; 32],
        is_reveal: false,
    };
    let keys: Vec<_> = (0..4u32).map(mk_key).collect();
    let wanted: HashMap<_, u8> = keys.iter().enumerate().map(|(i, k)| (k.clone(), i as u8)).collect();
    cache.retain(&wanted);

    // 4 × 20 MiB = 80 MiB > 64 MiB budget: priorities 0, 1, 2 fit (60 MiB), priority 3 is evicted & budget-skipped!
    let twenty_mib = 20 * 1024 * 1024;
    assert!(cache.record_test_entry(keys[0].clone(), 0, twenty_mib));
    assert!(cache.record_test_entry(keys[1].clone(), 1, twenty_mib));
    assert!(cache.record_test_entry(keys[2].clone(), 2, twenty_mib));
    assert!(
        !cache.record_test_entry(keys[3].clone(), 3, twenty_mib),
        "4th 20 MiB entry must be evicted under 64 MiB cap"
    );
    assert!(cache.is_budget_skipped(&keys[3]), "evicted wanted entry must enter budget_skipped");
    assert_eq!(cache.stats().0, 3);

    // Reconcile retaining the exact same wanted priorities must preserve `budget_skipped` and refuse to re-queue keys[3]!
    cache.retain(&wanted);
    assert!(cache.is_budget_skipped(&keys[3]));
    cache.ensure(
        preview::PreviewJob {
            key: keys[3].clone(),
            source_stamp: recto_platform::FileStamp {
                device: 1,
                inode: 1,
                size: 100,
                mtime_ns: 0,
            },
            file_pages: 4,
            blank_size: None,
            replacements: Vec::new(),
            box_edit: None,
            priority: 3,
        },
        || {},
    );
    assert!(!cache.is_busy(), "budget-skipped entry must NOT re-queue or spawn a worker");

    // R3 #5: Navigating to keys[3] keeps the SAME 4 keys in `wanted` but reverses their priorities (keys[3] is now priority 0, keys[0] is priority 3)!
    // Must refresh cached priorities, clear `budget_skipped`, allow keys[3] to publish, and evict distant keys[0] instead!
    let reordered: HashMap<_, u8> = [(keys[3].clone(), 0), (keys[2].clone(), 1), (keys[1].clone(), 2), (keys[0].clone(), 3)]
        .into_iter()
        .collect();
    cache.retain(&reordered);
    assert!(
        !cache.is_budget_skipped(&keys[3]),
        "priority change when navigating to skipped page must clear budget_skipped (R3 #5)"
    );
    assert!(cache.record_test_entry(keys[3].clone(), 0, twenty_mib), "newly visible page must now publish");
    assert!(
        cache.is_budget_skipped(&keys[0]),
        "newly distant page 0 must be evicted in favor of visible page 3"
    );
}

/// Failure (Astra M4 Round 2 S4 & B6, Round 3 #8): protected committed overlays omit expanded `rect` bounds,
/// omit `horiz_scale` (`Tz`), or stay visible underneath an active reopened draft (leaving stale suffix glyphs when shortened).
#[test]
fn protected_committed_overlay_reports_expanded_rect_and_horiz_scale() {
    let tz_ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), Object::Real(12.0)]),
        Operation::new("Tz", vec![Object::Real(80.0)]),
        Operation::new(
            "Tm",
            vec![
                Object::Real(1.0),
                Object::Real(0.0),
                Object::Real(0.0),
                Object::Real(1.0),
                Object::Real(72.0),
                Object::Real(700.0),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal("Short")]),
        Operation::new("ET", vec![]),
    ];
    let bytes = make_pdf_bytes(&[], &tz_ops);
    let ctx = live_ctx(bytes);
    let blk_id = ctx.blocks()[0].id.clone();

    let editor = TextEditor::new();
    editor.install_test_context(TabId(5), 0, ctx, true, false);
    assert!(matches!(editor.click_block_id(&blk_id), TextActionOutcome::Changed));
    let draft = editor.overlay().draft.expect("draft");
    assert!((draft.horiz_scale - 80.0).abs() < 1e-3, "draft must carry Tz horiz_scale");

    // Commit a longer replacement on the protected tab -> in-memory CommittedOverlay must expand `rect` beyond `mask_rect`!
    assert!(matches!(
        editor.insert_text(" expanded onto much wider text line", None),
        TextActionOutcome::Changed
    ));
    assert!(matches!(editor.commit(), TextActionOutcome::Command(_)));
    let _ = editor.on_commit_answered(TabId(5), 1, &blk_id, Some("Short expanded onto much wider text line"), None, None, None);
    let ov = editor.overlay();
    assert_eq!(ov.committed_overlays.len(), 1);
    let c = &ov.committed_overlays[0];
    assert!((c.horiz_scale - 80.0).abs() < 1e-3, "committed overlay must preserve Tz horiz_scale");
    assert!(
        c.rect[2] > c.mask_rect[2],
        "committed overlay rect must cover expanded width ({:?} vs {:?})",
        c.rect,
        c.mask_rect
    );

    // R3 #8: Reopening that expanded block omits its CommittedOverlay while the draft is active so shortening leaves no stale suffix!
    assert!(matches!(editor.click_block_id(&blk_id), TextActionOutcome::Changed));
    assert!(
        editor.overlay().committed_overlays.is_empty(),
        "active draft's block must be omitted from committed_overlays while editing (R3 #8)"
    );
}

/// Failure (Astra M4 Round 3 B3): a live text commit whose target page moved or was replaced by another page
/// instance with the same block ID silently edits the wrong page instead of refusing with `Code::CHANGED`.
#[test]
fn expected_instance_refuses_commit_if_page_moved_or_was_replaced() {
    use crate::testkit::headless::Disk;
    use recto_core::text_edit::inspect_file_page_blocks;

    // 2-page PDF where BOTH pages have identical content -> identical deterministic block IDs!
    let mut doc = lopdf::Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(lopdf::dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(lopdf::dictionary! { "Font" => lopdf::dictionary! { "F1" => font_id } });
    let mut kids = Vec::new();
    for _ in 0..2u32 {
        let content_id = doc.add_object(lopdf::Stream::new(
            lopdf::dictionary! {},
            b"BT /F1 12 Tf 1 0 0 1 72 700 Tm (Identical block) Tj ET".to_vec(),
        ));
        let page_id = doc.add_object(lopdf::dictionary! {
            "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id, "Contents" => content_id,
        });
        kids.push(lopdf::Object::Reference(page_id));
    }
    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(lopdf::dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
    );
    let catalog_id = doc.add_object(lopdf::dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);

    let disk = Disk::new();
    let pdf_path = disk.files().join("identical-pages.pdf");
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save");
    std::fs::write(&pdf_path, bytes).expect("write");

    let app = disk.start();
    app.open(&pdf_path);
    app.settle();
    let blk_id = inspect_file_page_blocks(&pdf_path, None, 0).expect("inspect")[0].id.clone();
    let tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();

    // Delete page 1 so page 2 (PageInstanceId 2) shifts into position 0, then attempt a stale commit expecting PageInstanceId 1!
    app.agent(recto_agent::Level::Control, r#"{"cmd":"edit_mode","set":"on"}"#).unwrap();
    app.agent(recto_agent::Level::Control, r#"{"cmd":"page_delete","pages":"1"}"#).unwrap();
    app.settle();

    let stale_cmd = recto_agent::Command::from(recto_agent::commands::text_edit::TextEditReplace {
        tab: recto_agent::TabRef::Id(tab),
        block: blk_id,
        page: 1,
        text: "Wrong target".into(),
        chars: None,
        font: None,
        size: None,
        color: None,
        expected_instance: Some(recto_agent::commands::text_edit::ExpectedPageTarget {
            instance: None,
            origin: (0, 0),
        }),
    });
    let mut evs = Vec::new();
    let res = app.core().host.run_for_person(&stale_cmd, &mut evs, crate::queue::Origin::Input);
    let err = res.expect_err("stale commit targeting deleted page (0,0) must be refused");
    assert_eq!(err.code, recto_agent::Code::CHANGED);
}

/// Failure (Astra M4 Round 4 #5): pasting raw clipboard text prefixed with `\x1E` JSON is misinterpreted as an
/// IME replacement range, overwriting text outside the selection instead of inserting literally.
#[test]
fn literal_paste_does_not_interpret_ime_control_payload() {
    use crate::core::controls::UiAction;
    use crate::testkit::headless::Disk;

    let disk = Disk::new();
    let pdf_path = disk.files().join("paste-ime.pdf");
    std::fs::write(&pdf_path, make_pdf_bytes(&[("Hello world", 72.0, 700.0, 12.0)], &[])).expect("write");
    let app = disk.start();
    app.open(&pdf_path);
    app.settle();
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();
    let editor = app.core().tools.text_editor();
    let blk_id = editor.overlay().blocks[0].id.clone();
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: blk_id,
        x: 0.0,
        y: 0.0,
        flags: 0,
    });

    // Caret is at end of "Hello world". Pasting a crafted `\x1E` payload via `"insert"` must NOT replace 0..5!
    let crafted = "\x1E{\"t\":\"PWN\",\"rl\":0,\"rn\":5,\"sl\":0,\"sn\":0}";
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: crafted.into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    let text = editor.overlay().draft.unwrap().status.text;
    assert!(
        text.starts_with("Hello world"),
        "literal paste must never overwrite text outside selection: {text:?}"
    );
    assert!(
        text.contains("\"t\":\"PWN\""),
        "literal paste must insert text literally rather than interpreting IME JSON: {text:?}"
    );

    // Dedicated `"ime_insert"` op DOES honor structured replacement ranges for genuine NSTextInputClient IME commits.
    app.act(UiAction::TextEdit {
        op: "ime_insert".into(),
        text: crafted.into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    let text2 = editor.overlay().draft.unwrap().status.text;
    assert!(
        text2.starts_with("PWN world"),
        "ime_insert must apply explicit IME replacement range: {text2:?}"
    );
}

/// Failure (Astra M4 Round 4 B2): Save As while a dirty draft is open bypasses draft commitment instead of
/// committing the draft first and writing the updated text to the saved file.
#[test]
fn save_as_defers_behind_dirty_draft_commit_and_writes_edited_text() {
    use crate::core::controls::UiAction;
    use crate::testkit::headless::Disk;
    use recto_core::text_edit::inspect_file_page_blocks;

    let disk = Disk::new();
    let pdf_path = disk.files().join("draft-save-as.pdf");
    let out_path = disk.files().join("draft-saved-copy.pdf");
    std::fs::write(&pdf_path, make_pdf_bytes(&[("Before save", 72.0, 700.0, 12.0)], &[])).expect("write");

    let app = disk.start();
    app.open(&pdf_path);
    app.settle();
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();

    let editor = app.core().tools.text_editor();
    let blk_id = editor.overlay().blocks[0].id.clone();
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: blk_id,
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "key".into(),
        text: "select_all".into(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: "Saved via draft".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    assert!(editor.has_dirty_draft());

    let tab = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    app.core().save_as(tab.0, out_path.to_string_lossy().into_owned());
    app.settle();

    assert!(!editor.has_active_draft(), "save_as must commit and close draft");
    let saved_blocks = inspect_file_page_blocks(&out_path, None, 0).expect("inspect saved copy");
    assert_eq!(saved_blocks[0].text, "Saved via draft", "saved copy must include the committed draft text");
}

/// Failure (Astra M4 Round 7): a real agent save held at `save_writing` allows a new text draft to open on a
/// surviving page whose origin is about to be renumbered from `(0, 1)` to `(0, 0)`, silently discarding the draft on reconcile.
#[test]
fn real_agent_save_held_at_save_writing_blocks_draft_open_and_preserves_post_save_edits() {
    use crate::core::controls::UiAction;
    use crate::testkit::headless::{Disk, WAIT_LIMIT};

    // Build a 2-page PDF so deleting page 1 leaves surviving page 2 with non-materialized origin `(0, 1)`.
    let mut doc = lopdf::Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(lopdf::dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(lopdf::dictionary! { "Font" => lopdf::dictionary! { "F1" => font_id } });
    let mut kids = Vec::new();
    for label in ["Page one to delete", "Page two survivor"] {
        let content_id = doc.add_object(lopdf::Stream::new(
            lopdf::dictionary! {},
            format!("BT /F1 12 Tf 1 0 0 1 72 700 Tm ({label}) Tj ET").into_bytes(),
        ));
        let page_id = doc.add_object(lopdf::dictionary! {
            "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id, "Contents" => content_id,
        });
        kids.push(lopdf::Object::Reference(page_id));
    }
    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(lopdf::dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
    );
    let catalog_id = doc.add_object(lopdf::dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);

    let disk = Disk::new();
    let pdf_path = disk.files().join("agent-save-hold.pdf");
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save 2-page pdf");
    std::fs::write(&pdf_path, bytes).expect("write");

    let app = disk.start();
    app.open(&pdf_path);
    app.settle();

    // Delete page 1 (no materialized instances yet; surviving page has origin (0, 1)) and enter Edit Text mode.
    app.agent(recto_agent::Level::Control, r#"{"cmd":"edit_mode","set":"on"}"#).unwrap();
    app.agent(recto_agent::Level::Control, r#"{"cmd":"page_delete","pages":"1"}"#).unwrap();
    app.act(UiAction::Menu { id: "edit_tool.text".into() });
    app.settle();

    let editor = app.core().tools.text_editor();
    let blk_id = editor.overlay().blocks[0].id.clone();

    // Hold a REAL agent `save` at `save_writing`!
    let (held, go) = app.hold_next("save_writing");
    let core = Arc::clone(app.core());
    let save_thread = std::thread::spawn(move || {
        let cmd = recto_agent::Command::from(recto_agent::commands::saving::Save {
            tab: recto_agent::TabRef::Active,
            out: None,
            replace: false,
        });
        let mut evs = Vec::new();
        core.host
            .run_as(recto_agent::Actor::Agent(recto_agent::Level::Full), &cmd, &mut evs, crate::queue::Origin::Input)
    });
    held.recv_timeout(WAIT_LIMIT).expect("agent save must pause at save_writing");

    // While the real agent save is actively writing on disk, opening a draft MUST be refused!
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: blk_id.clone(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    assert!(!editor.has_active_draft(), "draft must not open during an active agent save (R7)");

    // Release the save and settle through reconciliation.
    drop(go);
    save_thread.join().expect("join").expect("agent save succeeds");
    app.settle();

    // Now open a draft on the renumbered post-save page (origin `(0, 0)`), edit, reconcile, and commit cleanly!
    let post_blk_id = editor.overlay().blocks[0].id.clone();
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: post_blk_id.clone(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: " updated".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    app.settle();
    assert!(editor.has_dirty_draft(), "post-save draft must survive reconciliation cleanly");
    app.act(UiAction::TextEdit {
        op: "commit".into(),
        text: String::new(),
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.settle();
    assert!(!editor.has_active_draft(), "post-save draft must commit cleanly");

    // R8 #2: Cross-tab case — open a SECOND tab (Tab A with a dirty draft) while Tab B (pdf_path) is saving!
    // Clicking Tab B commits Tab A via deferred `AfterCommit::OpenBlock`, which MUST refuse to open Tab B while Save is held!
    let tab_b = app.core().host.session.with_session(|s| s.tabs().active()).unwrap();
    let tab_a_path = pdf_path.parent().unwrap().join("tab-a-draft.pdf");
    std::fs::write(&tab_a_path, make_pdf_bytes(&[("Tab A original", 72.0, 700.0, 12.0)], &[])).expect("write tab A");
    app.open(&tab_a_path);
    app.settle();
    let tab_a_blk = editor.overlay().blocks[0].id.clone();
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: tab_a_blk,
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    app.act(UiAction::TextEdit {
        op: "insert".into(),
        text: " dirty".into(),
        x: -1.0,
        y: -1.0,
        flags: 0,
    });
    assert!(editor.has_dirty_draft());

    // Switch back to Tab B, which has the committed text edit ready to save, and hold an agent save on Tab B at `save_writing`!
    app.agent(recto_agent::Level::Control, &format!(r##"{{"cmd":"tap","tab":"#{}"}}"##, tab_b.0))
        .unwrap();
    app.settle();
    let tab_b_blk = editor.overlay().blocks[0].id.clone();

    let (held2, go2) = app.hold_next("save_writing");
    let core2 = Arc::clone(app.core());
    let save_b = std::thread::spawn(move || {
        let cmd = recto_agent::Command::from(recto_agent::commands::saving::Save {
            tab: recto_agent::TabRef::Active,
            out: None,
            replace: false,
        });
        let mut evs = Vec::new();
        core2
            .host
            .run_as(recto_agent::Actor::Agent(recto_agent::Level::Full), &cmd, &mut evs, crate::queue::Origin::Input)
    });
    held2.recv_timeout(WAIT_LIMIT).expect("agent save on Tab B must pause at save_writing");

    // Click Tab B's block while Tab A's dirty draft is open AND Tab B's save is held at `save_writing`:
    // Tab A commits cleanly, and deferred `AfterCommit::OpenBlock` for Tab B MUST be refused while Save is in flight!
    app.act(UiAction::TextEdit {
        op: "click_block".into(),
        text: tab_b_blk,
        x: 0.0,
        y: 0.0,
        flags: 0,
    });
    let wait_commit = Instant::now() + WAIT_LIMIT;
    while editor.has_dirty_draft() && Instant::now() < wait_commit {
        std::thread::yield_now();
    }
    assert!(
        !editor.has_active_draft(),
        "deferred OpenBlock on saving Tab B must be blocked even when replacing a prior draft on Tab A (R8 #2)"
    );

    drop(go2);
    save_b.join().expect("join").expect("Tab B agent save succeeds");
    app.settle();
}
