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

    // What one agent command costs a find_key: per round, thread A makes one agent folder and thread B takes one find_key, released together by a barrier, B timed from it.
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let (mut new_key_waits, mut repeat_waits) = (Vec::with_capacity(1000), Vec::with_capacity(1000));
    let rounds = 2000u32;
    let asker = {
        let (indexer, barrier) = (Arc::clone(&indexer), Arc::clone(&barrier));
        std::thread::spawn(move || {
            for round in 0..rounds {
                barrier.wait();
                // Even rounds a new key (mark and claim), odd rounds the one before it (mark only).
                indexer.made_agent_folder(key_numbered(50_000 + round / 2 * 2));
            }
        })
    };
    for round in 0..rounds {
        barrier.wait();
        let started = Instant::now();
        let used = indexer.find_key();
        let waited = started.elapsed();
        assert!(used.is_some());
        drop(used);
        if round % 2 == 0 { &mut new_key_waits } else { &mut repeat_waits }.push(waited);
    }
    asker.join().unwrap();
    say(
        "find_key wait, one made_agent_folder with a new key in the same instant (barrier), 1000 rounds",
        new_key_waits,
    );
    say(
        "find_key wait, one made_agent_folder with a repeat key in the same instant (barrier), 1000 rounds",
        repeat_waits,
    );

    // A flood of back-to-back calls, which is not a pattern any route makes today: a find_key on this thread while another loops made_agent_folder, new keys all the time.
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
    let mut waits = Vec::with_capacity(300);
    for _ in 0..300 {
        let started = Instant::now();
        let used = indexer.find_key();
        waits.push(started.elapsed());
        assert!(used.is_some());
        drop(used);
        std::thread::sleep(Duration::from_micros(200)); // ratchet: poll
    }
    running.store(false, std::sync::atomic::Ordering::SeqCst);
    let calls = worker.join().unwrap();
    say(
        &format!("FLOOD: find_key wait while made_agent_folder loops ({calls} calls ran), 300 samples"),
        waits,
    );
    println!("uptime after: {}", uptime());
}
