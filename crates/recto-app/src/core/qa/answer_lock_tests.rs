//! A host answer must never wait for another QA job to decode JSON.

use super::*;
use crate::testkit::headless::HeadlessApp;
use std::cell::RefCell;
use std::sync::mpsc;

const LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct DecodeHold {
    state: Mutex<(bool, bool)>, // entered, released
    changed: Condvar,
}

impl DecodeHold {
    fn wait(&self) {
        let mut state = lock(&self.state);
        state.0 = true;
        self.changed.notify_all();
        while !state.1 {
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(super) fn entered(&self) -> bool {
        let (state, _) = self
            .changed
            .wait_timeout_while(lock(&self.state), LIMIT, |state| !state.0)
            .unwrap_or_else(PoisonError::into_inner);
        state.0
    }

    pub(super) fn release(&self) {
        lock(&self.state).1 = true;
        self.changed.notify_all();
    }
}

thread_local! {
    pub(super) static DECODING: RefCell<Option<Arc<DecodeHold>>> = const { RefCell::new(None) };
}

/// Only a test's first ask thread arms this; production has no seam or added state.
pub(super) fn before_decode() {
    DECODING.with(|held| {
        if let Some(hold) = held.borrow().as_ref() {
            hold.wait();
        }
    });
}

struct Requests(mpsc::Sender<u64>);

impl crate::Listener for Requests {
    fn model_changed(&self) {}
    fn ops_ready(&self) {}
    fn qa_request(&self, id: u64, _verb: String, _value: String) {
        let _ = self.0.send(id);
    }
    fn session_ended(&self) {}
    fn copy_ready(&self) {}
    fn restore_ready(&self) {}
    fn quit_answer(&self, _answer: crate::listener::QuitAnswer) {}
    fn hand_off_quit(&self) {}
}

/// Release before the scoped threads are joined, including when an assertion unwinds. A failed setup also answers any still-pending test slots.
struct Cleanup<'a> {
    hold: &'a DecodeHold,
    qa: &'a QaBridge,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        self.hold.release();
        if std::thread::panicking() {
            let ids: Vec<_> = lock(&self.qa.answers).keys().copied().collect();
            for id in ids {
                self.qa.answer(id, false, "test ended".to_owned());
            }
        }
    }
}

/// Failure: decoding one host reply holds the answer map, so a second reply blocks the UI thread. Two actual asks have slots before the first decoder is held; the UI's second answer and its ask must finish while that hold remains closed.
#[test]
fn a_host_answer_does_not_wait_for_another_answers_json_decode() {
    let app = HeadlessApp::start();
    let inner = app.core();
    let (requests, heard) = mpsc::channel();
    let qa = QaBridge::new(Arc::new(Requests(requests)), inner.engine.clone(), Watchdog::new(), Arc::clone(&inner.core));
    let hold = Arc::new(DecodeHold::default());
    std::thread::scope(|scope| {
        let cleanup = Cleanup { hold: &hold, qa: &qa };
        let first = scope.spawn(|| {
            DECODING.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&hold)));
            qa.ask("animations", "")
        });
        let first_id = heard.recv_timeout(LIMIT).expect("first ask reached the host");
        let (second_done, second_result) = mpsc::channel();
        let second_qa = &qa;
        let second = scope.spawn(move || {
            let result = second_qa.ask("animations", "");
            second_done.send(result).unwrap();
        });
        let second_id = heard.recv_timeout(LIMIT).expect("second ask has its answer slot");
        qa.answer(first_id, true, "{\"first\":1}".to_owned());
        assert!(hold.entered(), "first ask reached its held JSON decoder");
        let (returned, answer_returned) = mpsc::channel();
        let ui_qa = &qa;
        let ui = scope.spawn(move || {
            ui_qa.answer(second_id, true, "[\"second\"]".to_owned());
            returned.send(()).unwrap();
        });
        let delivered = answer_returned.recv_timeout(LIMIT);
        let second_while_held = delivered.is_ok().then(|| second_result.recv_timeout(LIMIT));
        // Capture what completed under the hold, then always release before joins or an assertion about those observations.
        drop(cleanup);
        let first = first.join().unwrap();
        ui.join().unwrap();
        second.join().unwrap();
        assert!(delivered.is_ok(), "the host answer waited for the held decoder");
        assert_eq!(second_while_held.unwrap().unwrap().unwrap(), json!(["second"]));
        assert_eq!(first.unwrap(), json!({ "first": 1 }));
    });

    // The same ask/answer route still preserves malformed success, explicit failure, and removal before any late duplicate answer.
    for (ok, text) in [(true, "not JSON"), (false, "fixture refusal")] {
        std::thread::scope(|scope| {
            let asked = scope.spawn(|| qa.ask("animations", ""));
            let id = heard.recv_timeout(LIMIT).expect("ask reached the host");
            qa.answer(id, ok, text.to_owned());
            let answer = asked.join().unwrap();
            if ok {
                assert_eq!(answer.unwrap(), Value::Null);
            } else {
                let refused = answer.unwrap_err();
                assert_eq!(refused.code, Code::QA_FAILED);
                assert_eq!(refused.message, text);
            }
            qa.answer(id, true, "[\"late\"]".to_owned());
            assert!(lock(&qa.answers).is_empty(), "a late answer cannot resurrect a removed slot");
        });
    }
    drop(app.quit());
}

/// Failure (Astra Round 2 B1): a protected tab supplies a `qa state` panel snapshot, then an unprotected tab
/// becomes active before `QaBridge::ask` decodes the JSON reply; the protected Crop orientation/ISO size leaks.
#[test]
fn protected_qa_panel_is_redacted_across_intervening_tab_switch_at_before_decode() {
    use crate::core::controls::UiAction;
    use crate::core::headless::withheld_events::{person_unlocks, protected};
    use crate::testkit::headless::Disk;

    let disk = Disk::new();
    let plain = disk.pdf("plain-unprotected.pdf", 1);
    let locked = protected(&disk, 1, "Secret");
    let app = disk.start();
    app.open(&plain);
    let plain_tab = app.core().host.session.with_session(|s| s.tabs().active()).expect("plain tab");
    person_unlocks(&app, &locked);
    let prot_tab = app.core().host.session.with_session(|s| s.tabs().active()).expect("protected tab");
    let locked2 = plain.parent().unwrap().join("locked2.pdf");
    std::fs::write(&locked2, crate::core::headless::files::locked_with("open sesame", 1)).unwrap();
    person_unlocks(&app, &locked2);
    let prot_tab2 = app.core().host.session.with_session(|s| s.tabs().active()).expect("protected tab 2");
    assert_ne!(prot_tab, prot_tab2, "two distinct protected tabs open (active + inactive)");
    let plain_row_idx = app.tabs().iter().position(|r| r.tab == plain_tab.0).expect("plain idx");
    app.act(UiAction::Menu { id: "edit_mode.enter".into() });
    app.act(UiAction::Menu { id: "edit_tool.crop".into() });
    app.settle();

    // Build real panel model while protected tab is active (atomic `panel_crop_snapshot` stamps protection
    // under the same state lock as clipping/orientation/paper — Astra Round 3 B1).
    let (prot_before_panel, seq_before_panel) = app.core().tools.text_editor().page_box.panel_protection_stamp();
    let prot_panel = crate::core::editing::panel_model(&app.core().window, &app.core().published, &app.core().tools);
    let (prot_after_panel, seq_after_panel) = app.core().tools.text_editor().page_box.panel_protection_stamp();
    assert!(!prot_before_panel || seq_after_panel > seq_before_panel);
    assert!(prot_after_panel, "B1: panel_crop_snapshot must record protected flag atomically");
    assert!(
        seq_after_panel > seq_before_panel,
        "B1: protected panel_crop_snapshot must bump protected_panel_seq"
    );
    let reply_json = json!({
        "panel": {
            "open": prot_panel.open,
            "items": [
                { "id": "crop.fit_content", "title": "Uncrop", "selected": true, "enabled": true },
                { "id": "crop.portrait", "title": "Portrait", "selected": false, "enabled": true },
                { "id": "crop.landscape", "title": "Landscape", "selected": true, "enabled": true },
                { "id": "crop.size_a4", "title": "A4", "selected": true, "enabled": true }
            ]
        },
        "unsaved_tabs": [
            { "row": plain_row_idx, "tab": plain_tab.0 },
            { "row": 5, "tab": prot_tab.0 },
            { "row": 6, "tab": prot_tab2.0 },
            { "row": 9, "tab": 99999 }
        ]
    })
    .to_string();

    let inner = app.core();
    let (requests, heard) = mpsc::channel();
    let qa = QaBridge::new(Arc::new(Requests(requests)), inner.engine.clone(), Watchdog::new(), Arc::clone(&inner.core));
    qa.attach(Arc::downgrade(inner));
    let hold = Arc::new(DecodeHold::default());

    let answer = std::thread::scope(|scope| {
        let cleanup = Cleanup { hold: &hold, qa: &qa };
        let worker = scope.spawn(|| {
            DECODING.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&hold)));
            qa.ask("state", "")
        });
        let req_id = heard.recv_timeout(LIMIT).expect("state ask reached host");
        qa.answer(req_id, true, reply_json);
        assert!(hold.entered(), "ask paused at before_decode()");

        // Switch to the unprotected tab and rebuild `panel_model` while `ask` is paused at `before_decode()`!
        let plain_row = app.tabs().into_iter().find(|row| row.tab == plain_tab.0).expect("plain row");
        app.act(UiAction::Row { row: plain_row, adding: false });
        app.settle();
        let _ = crate::core::editing::panel_model(&app.core().window, &app.core().published, &app.core().tools);
        assert!(!app.core().tools.text_editor().page_box.is_protected_tab(), "active tab is now unprotected");

        drop(cleanup);
        worker.join().unwrap().expect("qa state succeeded")
    });

    let items = answer["panel"]["items"].as_array().expect("panel items");
    for id in ["crop.fit_content", "crop.portrait", "crop.landscape", "crop.size_a4"] {
        let item = items.iter().find(|v| v["id"] == id).expect(id);
        assert_eq!(item["selected"], json!(false), "B1 race: {id} leaked across tab switch");
    }
    assert_eq!(
        items.iter().find(|v| v["id"] == "crop.fit_content").unwrap()["title"],
        json!("Fit"),
        "B1 race: Uncrop title leaked across tab switch"
    );
    assert_eq!(
        answer["unsaved_tabs"],
        json!([plain_row_idx]),
        "B1: active protected, inactive protected, and closed tabs must be stripped from qa state unsaved_tabs"
    );
    drop(app.quit());
}
