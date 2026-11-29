//! What the document-key store holds and costs (rule 1; the simpler removal, S3): live bytes after a read at 0, 10 and 1,024 entries, the peak during a reload at 1,024, and the time of a read with the file unchanged (the stat only) and changed (a reload). In its own binary, because its counting allocator would be every test's in one it shared. Ignored in the normal run:
//! `cargo test --release -p recto-control --test doc_keys_cost -- --ignored --nocapture --test-threads=1`
#![allow(unsafe_code)]

use recto_control::StatePaths;
use recto_control::doc_keys::DocKeys;
use recto_index::doc_keys::Doc;
use recto_platform::find_key::FindKey;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

// SAFETY: forwards every call to the system allocator unchanged and only adds to atomics.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed) + layout.size() as isize;
        PEAK.fetch_max(now, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let now = LIVE.fetch_add(new_size as isize - layout.size() as isize, Ordering::Relaxed) + new_size as isize - layout.size() as isize;
        PEAK.fetch_max(now, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn doc(at: u32) -> Doc {
    let mut path = [0u8; 16];
    path[..4].copy_from_slice(&at.to_be_bytes());
    Doc {
        path,
        dev: 1,
        ino: u64::from(at) + 1,
    }
}

fn live() -> isize {
    LIVE.load(Ordering::Relaxed)
}

fn median(mut times: Vec<f64>) -> f64 {
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

#[test]
#[ignore = "a measurement: release build, its own run"]
fn what_the_store_holds_and_costs() {
    let dir = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-dockeys-cost-");
    let paths = StatePaths::overridden(dir.path()).unwrap();
    let wrap = FindKey::from_state_file(&dir.path().join("find.key")).unwrap();
    let maker = DocKeys::new(&paths);
    let mut made = 0;
    for target in [0u32, 10, 1_024] {
        while made < target {
            maker.make(&wrap, &doc(made), 20_000, |_, _| ()).unwrap();
            made += 1;
        }
        // A fresh store: what it holds once it has read this file, over what it held before.
        let before = live();
        let store = DocKeys::new(&paths);
        let _ = store.read(&wrap, &doc(0), |_, _| ());
        let held = live() - before;
        println!(
            "DOC_KEYS_COST live after a read at {target} entries: {held} bytes ({:.1} KiB)",
            held as f64 / 1024.0
        );
        if target == 1_024 {
            // The peak of a reload: a store that holds a table, whose file then changes.
            maker.make(&wrap, &doc(5_000), 20_000, |_, _| ()).unwrap();
            let before = live();
            PEAK.store(before, Ordering::Relaxed);
            let _ = store.read(&wrap, &doc(0), |_, _| ());
            let peak = PEAK.load(Ordering::Relaxed) - before;
            println!(
                "DOC_KEYS_COST peak over live during a reload at 1,025 entries: {peak} bytes ({:.1} KiB); live after: {} bytes",
                peak as f64 / 1024.0,
                live() - before
            );
            let file = std::fs::metadata(paths.doc_keys()).unwrap().len();
            println!("DOC_KEYS_COST file at 1,025 entries: {file} bytes");
        }
    }
    let store = DocKeys::new(&paths);
    let _ = store.read(&wrap, &doc(0), |_, _| ());
    let mut unchanged = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let _ = store.read(&wrap, &doc(0), |_, _| ());
        unchanged.push(started.elapsed().as_secs_f64() * 1e6);
    }
    let mut changed = Vec::new();
    for round in 0..5u32 {
        maker.forget(&wrap, &doc(9_000 + round)).unwrap();
        maker.make(&wrap, &doc(9_000 + round), 20_000, |_, _| ()).unwrap();
        let started = Instant::now();
        let _ = store.read(&wrap, &doc(0), |_, _| ());
        changed.push(started.elapsed().as_secs_f64() * 1e6);
    }
    println!(
        "DOC_KEYS_COST median of 5 reads, file unchanged: {:.0} us; changed (a reload): {:.0} us",
        median(unchanged),
        median(changed)
    );
}
