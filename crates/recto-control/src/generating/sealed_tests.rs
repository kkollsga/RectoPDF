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
    std::fs::write(&pdf, recto_testpdf::text_lines(&["A line of text"])).unwrap();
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
    let (generator, pdf, key) = made(&temp, Some(Plan::Memory), "a.pdf");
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
                Plan::Memory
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
