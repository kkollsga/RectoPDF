//! **A measurement, not a rule** (removal Step 4d-3): how long [`Indexer::made_agent_folder`] holds the queue's lock (the lock `find_key`, through `begin_use`, also takes on the UI
//! path), and how long a `find_key` on another thread waits while a loop of them runs. It asserts nothing about time. Run it on a release build, through the queue:
//! `tools/sysguard/heavy.sh cargo test --release -p recto-control agent_folder_lock -- --ignored --nocapture`, and write down `uptime` with the numbers.

use super::*;

struct Never;

impl Runner for Never {
    fn run(&self, _job: &IndexJob, _root: &Path, _find_key: &FindKey, _started: &mut dyn FnMut(Box<dyn Any + Send>)) -> Value {
        json!({ "state": "ready" })
    }
}

fn key_numbered(number: u32) -> CorpusKey {
    CorpusKey::from_hex(&format!("{number:08x}").repeat(8)).unwrap()
}

/// Median, 95th, 99th percentile and largest, in microseconds.
fn say(what: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let at = |per_mille: usize| samples[(samples.len() * per_mille / 1000).min(samples.len() - 1)].as_secs_f64() * 1e6;
    println!(
        "{what}: n={} median {:.1} us, p95 {:.1} us, p99 {:.1} us, max {:.1} us",
        samples.len(),
        at(500),
        at(950),
        at(990),
        samples.last().unwrap().as_secs_f64() * 1e6
    );
}

fn uptime() -> String {
    let out = std::process::Command::new("uptime").output().expect("uptime");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Not a failure test: the numbers the coordinator reads before deciding whether a write moves out of the lock.
#[test]
#[ignore = "a measurement: run it by name, on a release build"]
fn agent_folder_lock_hold_and_wait() {
    let temp = std::env::temp_dir().canonicalize().unwrap();
    let root = recto_testpdf::TempDir::new_in(&temp, "recto-agent-folder-lock-");
    recto_platform::local::ensure_private_dir(&root).unwrap();
    let indexer = Arc::new(Indexer::with_runner(&root, Box::new(Never)));
    drop(indexer.find_key()); // The Find key is taken here, so what's timed below is the lock and nothing else.
    println!("uptime before: {}", uptime());

    let timed = |keys: &mut dyn Iterator<Item = u32>| -> Vec<Duration> {
        keys.map(|number| {
            let started = Instant::now();
            assert!(indexer.made_agent_folder(key_numbered(number)));
            started.elapsed()
        })
        .collect()
    };
    let first = timed(&mut (0..200));
    say(
        "first call, 200 new keys (mark + claim; from the 17th the oldest is also set aside)",
        first.clone(),
    );
    say("first call, the first 16 keys (no set-aside)", first[..16].to_vec());
    let repeat = timed(&mut std::iter::repeat_n(199, 200));
    say("repeat call (mark only), 200", repeat);

    // A find_key on this thread while another loops made_agent_folder, new keys all the time (the longest hold there is).
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let worker = {
        let (indexer, running) = (Arc::clone(&indexer), Arc::clone(&running));
        std::thread::spawn(move || {
            let mut number = 1000;
            while running.load(std::sync::atomic::Ordering::SeqCst) {
                indexer.made_agent_folder(key_numbered(number));
                number += 1;
            }
            number - 1000
        })
    };
    let mut waits = Vec::with_capacity(2000);
    for _ in 0..2000 {
        let started = Instant::now();
        let used = indexer.find_key();
        waits.push(started.elapsed());
        assert!(used.is_some());
        drop(used);
        std::thread::sleep(Duration::from_micros(200)); // ratchet: poll
    }
    running.store(false, std::sync::atomic::Ordering::SeqCst);
    let calls = worker.join().unwrap();
    say(&format!("find_key wait while made_agent_folder loops ({calls} calls ran), 2000 samples"), waits);
    println!("uptime after: {}", uptime());
}
