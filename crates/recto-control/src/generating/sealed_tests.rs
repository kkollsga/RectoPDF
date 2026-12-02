//! Generated contents under each document's own key (the simpler removal, S5a), in process: the runner and the keys are injected, and what's waited for is the queue's thread ending, never a sleep.

use super::*;
use crate::find_keys::{AppKey, Plan};
use crate::indexing::IndexJob;
use recto_index::generated::GeneratedEntry;
use recto_platform::find_key::FindKey;

const MARKER: &str = "S5-MARKER-HEADING";

fn marked() -> Generated {
    Generated {
        pages: 3,
        entries: vec![GeneratedEntry {
            depth: 0,
            page: 1,
            place: 10,
            title: MARKER.into(),
        }],
        ..Generated::default()
    }
}

struct Makes;

impl Runner for Makes {
    fn run(&self, _job: &GenJob, _stop: &AtomicBool) -> (Outcome, Value) {
        (Outcome::Ready(Box::new(marked())), json!({}))
    }
}

struct Builds;

impl crate::indexing::Runner for Builds {
    fn run(&self, _job: &IndexJob, _root: &Path, _key: &FindKey, _started: &mut dyn FnMut(Box<dyn std::any::Any + Send>)) -> Value {
        json!({ "state": "done" })
    }
}

/// An indexer for the keys, on a plan, with its key store beside `temp`'s corpus folder.
fn indexer(temp: &Path, plan: Plan) -> Indexer {
    let corpus = temp.join("corpus.noindex");
    recto_platform::local::ensure_private_dir(&corpus).unwrap();
    Indexer::with_limits(
        &corpus,
        Box::new(Builds),
        recto_index::corpus::BuildLimits::default(),
        plan,
        CachesLease::assumed_for_tests(),
    )
}

/// The lasting key of a run on this folder: a state file, as a later run on the same folder has.
fn lasting(temp: &Path) -> Plan {
    Plan::StateFile(temp.join("find.key"))
}

fn for_now(_app: recto_platform::find_key::App) -> Option<(FindKey, Option<&'static str>)> {
    FindKey::in_memory_for_now().ok().map(|key| (key, Some("out_of_reach")))
}

/// Waits, up to 10 s, for the queue's thread to end.
fn settled(generator: &Generator) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while generator.0.lock().working {
        assert!(Instant::now() < deadline, "its thread stayed");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

fn names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .map(|listing| listing.flatten().filter_map(|entry| entry.file_name().to_str().map(str::to_string)).collect())
        .unwrap_or_default();
    names.sort();
    names
}

/// One job made and written by a generator with `plan`'s keys, for a file in its own folder. The folder is returned with the generator.
fn made(temp: &recto_testpdf::TempDir, plan: Option<Plan>, name: &str) -> (Generator, PathBuf, CorpusKey) {
    let pdf = temp.join(name);
    if !pdf.exists() {
        std::fs::write(&pdf, recto_testpdf::text_lines(&["A line of text"])).unwrap();
    }
    let key = CorpusKey::of_file(&pdf).unwrap();
    let generator = Generator::with_runner(&temp.join("contents.noindex"), Box::new(Makes));
    if let Some(plan) = plan {
        generator.set_keys(indexer(temp, plan));
    }
    generator.want(&pdf, key, 3);
    settled(&generator);
    (generator, pdf, key)
}

/// Failure: the contents' headings (text from the file) sit in the caches in plain, or what's kept can't be read back through the document's key, so every look makes them again. The file's name has the document's owner, its bytes don't hold the heading, and what's read equals what was made. Seed: `write` writes the plain line.
#[test]
fn contents_are_kept_sealed_and_read_back() {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-contents-");
    let (generator, pdf, key) = made(&temp, Some(lasting(&temp)), "a.pdf");
    let kept = names(&temp.join("contents.noindex"));
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].ends_with(".sealed") && kept[0].split('.').count() == 4, "{kept:?}");
    let bytes = std::fs::read(temp.join("contents.noindex").join(&kept[0])).unwrap();
    assert!(
        !bytes.windows(MARKER.len()).any(|window| window == MARKER.as_bytes()),
        "the heading is in the file in plain"
    );
    assert!(generator.held(key).is_none(), "kept on disk, so not held in memory");
    assert_eq!(generator.read_kept(&pdf, key), Some(marked()));
}

/// Failure: a generator with no keys writes contents in plain, or loses them. It writes nothing, and holds them for the session. Seed: writing plain when there are no keys.
#[test]
fn with_no_keys_contents_are_held_and_nothing_is_written() {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-nokeys-");
    let (generator, pdf, key) = made(&temp, None, "a.pdf");
    assert_eq!(names(&temp.join("contents.noindex")), Vec::<String>::new());
    assert_eq!(generator.held(key).as_deref(), Some(&marked()));
    assert_eq!(generator.read_kept(&pdf, key), None);
}

/// Failure: plain contents of earlier versions, or sealed ones whose key was forgotten, stay in the caches for ever; or the sweep removes the contents of a document whose key is held, or any sealed ones when the lasting keys are out of reach. At a day's first job, plain goes, an unheld sealed one goes, a held one stays; under a key out of reach for now the sealed ones all stay. Seeds: `holds` not asked; the out-of-reach rule dropped.
#[test]
fn the_daily_sweep_takes_plain_and_unheld_contents() {
    for out_of_reach in [false, true] {
        let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-sweep-");
        let plan = || {
            if out_of_reach {
                Plan::AppKeychain(AppKey::standing_in(for_now))
            } else {
                lasting(&temp)
            }
        };
        let root = temp.join("contents.noindex");
        // A held one: written through this run's own keys, for a document it holds a key of.
        let keys = indexer(&temp, plan());
        let held_pdf = temp.join("held.pdf");
        std::fs::write(&held_pdf, recto_testpdf::text_lines(&["Held"])).unwrap();
        let held_key = CorpusKey::of_file(&held_pdf).unwrap();
        {
            let doc_key = keys.key_for_writing(&held_pdf).expect("a key for the document");
            generated::write(&root, &held_pdf, held_key, &doc_key, &marked()).unwrap();
        }
        // An unheld one, and a plain one of an earlier version.
        let stranger = FindKey::for_document(&FindKey::for_tests(1), [9; 16], &[9; 32]).unwrap();
        let other_pdf = temp.join("other.pdf");
        std::fs::write(&other_pdf, recto_testpdf::text_lines(&["Other"])).unwrap();
        let other_key = CorpusKey::of_file(&other_pdf).unwrap();
        generated::write(&root, &other_pdf, other_key, &stranger, &marked()).unwrap();
        let plain = format!("{}.{}.json", "ab".repeat(8), other_key.hex());
        std::fs::write(root.join(&plain), b"{}").unwrap();
        assert_eq!(names(&root).len(), 3);
        let generator = Generator::with_runner(&root, Box::new(Makes));
        generator.set_keys(keys);
        let pdf = temp.join("new.pdf");
        std::fs::write(&pdf, recto_testpdf::text_lines(&["New"])).unwrap();
        generator.want(&pdf, CorpusKey::of_file(&pdf).unwrap(), 3);
        settled(&generator);
        let left = names(&root);
        assert!(!left.contains(&plain), "the plain file stayed ({out_of_reach}): {left:?}");
        let stranger_stayed = left.iter().any(|name| name.contains(&"09".repeat(16)));
        assert_eq!(stranger_stayed, out_of_reach, "an unheld sealed one (out of reach: {out_of_reach}): {left:?}");
        assert!(
            left.iter().any(|name| name.contains(&held_key.hex())),
            "the held one went ({out_of_reach}): {left:?}"
        );
    }
}

/// Failure (S5a review, B1): a run whose key only lives in memory (the lasting one out of reach for now, or none) writes its contents for a document, and the write takes away the same file's contents the lasting key sealed, which are the person's for the next run that has its key. It writes nothing and holds them; the lasting file is there, byte for byte. Seed: no check that the key lasts.
#[test]
fn a_run_with_only_a_memory_key_leaves_the_lasting_contents_alone() {
    for plan in [Plan::AppKeychain(AppKey::standing_in(for_now)), Plan::Memory] {
        let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-memory-");
        let root = temp.join("contents.noindex");
        let (_first, pdf, key) = made(&temp, Some(lasting(&temp)), "a.pdf");
        let before: Vec<(String, Vec<u8>)> = names(&root)
            .into_iter()
            .map(|name| (name.clone(), std::fs::read(root.join(&name)).unwrap()))
            .collect();
        assert_eq!(before.len(), 1, "{before:?}");
        let (second, _, _) = made(&temp, Some(plan), "a.pdf");
        let after: Vec<(String, Vec<u8>)> = names(&root)
            .into_iter()
            .map(|name| (name.clone(), std::fs::read(root.join(&name)).unwrap()))
            .collect();
        assert_eq!(after, before, "the lasting file was changed or replaced");
        assert_eq!(second.held(key).as_deref(), Some(&marked()), "held for this run");
        let _ = pdf;
    }
}

/// Failure (S5a review, B2): the plain contents of an earlier version stay on disk, readable, for a person who never makes contents again, while the policy says they're encrypted. At a run's first job of any kind, with no key anywhere, a plain file goes and a sealed one is untouched. Seed: the removal not run.
#[test]
fn the_first_job_of_a_run_removes_plain_contents_and_touches_no_sealed_one() {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-plain-");
    let root = temp.join("contents.noindex");
    recto_platform::local::ensure_private_dir(&temp).unwrap();
    recto_platform::local::ensure_private_dir(&root).unwrap();
    let stranger = FindKey::for_document(&FindKey::for_tests(1), [9; 16], &[9; 32]).unwrap();
    let other = temp.join("other.pdf");
    std::fs::write(&other, recto_testpdf::text_lines(&["Other"])).unwrap();
    let other_key = CorpusKey::of_file(&other).unwrap();
    generated::write(&root, &other, other_key, &stranger, &marked()).unwrap();
    let sealed = names(&root);
    let plain = format!("{}.{}.json", "ab".repeat(8), other_key.hex());
    std::fs::write(root.join(&plain), b"{}").unwrap();
    // No keys at all: nothing here could take the Keychain, and the sweep by key never runs.
    let (_generator, _, _) = made(&temp, None, "a.pdf");
    assert_eq!(names(&root), sealed, "the plain file stayed, or a sealed one went");
}

/// Failure (S5a review, F2): a key past its 90 days is still in the file until something expires it, so its sealed contents are held for ever. The day's sweep expires keys first. Seed: the expiry not called.
#[test]
fn an_expired_keys_contents_go_at_the_daily_sweep() {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-expired-");
    let root = temp.join("contents.noindex");
    let corpus = temp.join("corpus.noindex");
    recto_platform::local::ensure_private_dir(&corpus).unwrap();
    let old = temp.join("old.pdf");
    std::fs::write(&old, recto_testpdf::text_lines(&["Old"])).unwrap();
    let old_key = CorpusKey::of_file(&old).unwrap();
    let session = FindKey::from_state_file(&temp.join("find.key")).unwrap();
    let expired = crate::doc_keys::DocKeys::beside(&corpus)
        .make(&session, &crate::doc_keys::doc_of(&old).unwrap(), crate::doc_keys::today() - 100, |id, key| {
            FindKey::for_document(&session, id.0, key)
        })
        .unwrap()
        .unwrap();
    generated::write(&root, &old, old_key, &expired, &marked()).unwrap();
    assert_eq!(names(&root).len(), 1);
    let (_generator, _, _) = made(&temp, Some(lasting(&temp)), "new.pdf");
    let left = names(&root);
    assert!(
        !left.iter().any(|name| name.contains(&old_key.hex())),
        "the expired key's contents stayed: {left:?}"
    );
    assert_eq!(left.len(), 1, "the new one is written: {left:?}");
}

/// Waits, up to 10 s, for `gone` to stop being in `root`.
fn waited_for_removal(root: &Path, gone: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while root.join(gone).exists() {
        assert!(Instant::now() < deadline, "{gone} was still there");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

/// Failure (0.1.4 release): a person who never asks for contents again keeps the plain files of 0.1.3 readable for good, though the policy says they're encrypted, since they went only at a first job. Building the generator removes the plain file, with no job asked, and a sealed file beside it is untouched byte for byte. Seed: the construction doesn't start the cleanup.
#[test]
fn building_the_generator_removes_plain_contents_with_no_job_asked() {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-launch-");
    let root = temp.join("contents.noindex");
    recto_platform::local::ensure_private_dir(&temp).unwrap();
    recto_platform::local::ensure_private_dir(&root).unwrap();
    let stranger = FindKey::for_document(&FindKey::for_tests(1), [9; 16], &[9; 32]).unwrap();
    let other = temp.join("other.pdf");
    std::fs::write(&other, recto_testpdf::text_lines(&["Other"])).unwrap();
    let other_key = CorpusKey::of_file(&other).unwrap();
    generated::write(&root, &other, other_key, &stranger, &marked()).unwrap();
    let sealed_name = names(&root).remove(0);
    let sealed_bytes = std::fs::read(root.join(&sealed_name)).unwrap();
    let plain = format!("{}.{}.json", "ab".repeat(8), other_key.hex());
    std::fs::write(root.join(&plain), b"{}").unwrap();
    let generator = Generator::with_runner(&root, Box::new(Makes));
    waited_for_removal(&root, &plain);
    settled(&generator);
    assert_eq!(names(&root), vec![sealed_name.clone()]);
    assert_eq!(std::fs::read(root.join(&sealed_name)).unwrap(), sealed_bytes, "the sealed file changed");
}

/// Failure: every ordinary start pays a thread for a cleanup with nothing to clean. With no plain file the generator starts no thread. Seed: the construction starts one always.
#[test]
fn building_the_generator_with_no_plain_contents_starts_no_thread() {
    let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-s5-nothread-");
    let root = temp.join("contents.noindex");
    recto_platform::local::ensure_private_dir(&temp).unwrap();
    recto_platform::local::ensure_private_dir(&root).unwrap();
    let generator = Generator::with_runner(&root, Box::new(Makes));
    assert_eq!(generator.0.lock().threads_started, 0);
    assert!(!generator.0.lock().working);
}
