//! For a test only, never in the app (`app/build.sh` copies the app's programs by name, and this isn't one): on this process's main thread, as the app's UI thread is, asks the indexer for the Find key, then asks again from another thread, and says what each ask took. The indexer's rule is the same whatever its plan, so a plan of a key in memory stands for the app's: the main thread's ask must take nothing (the plan's loader, the Keychain's in the app, never runs there). `tests/main_thread.rs` runs it.

use recto_control::caches_lease::CachesLease;
use recto_control::find_keys::Plan;
use recto_control::indexing::Indexer;
use recto_control::state::StatePaths;
use std::sync::Arc;

/// The probe's state folder, taken away when the probe ends, however it does (a panic included).
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn main() {
    let root = std::env::temp_dir().join(format!("recto-main-thread-probe-{}", std::process::id()));
    // A real lease, in a folder of its own: the test feature isn't in this program.
    recto_platform::local::ensure_private_dir(&root).expect("the probe's folder, private as a state folder must be");
    let _folder = Folder(root.clone());
    let paths = StatePaths::overridden(&root).expect("the probe's state folder");
    let indexer = Indexer::new(&paths.corpus, Plan::Memory, Arc::new(CachesLease::take(&paths)));
    let on_main = recto_platform::thread::is_main_thread();
    let main_got = indexer.find_key().is_some();
    let main_took = indexer.find_key_report()["source"].clone();
    let elsewhere = indexer.clone();
    let other_got = std::thread::Builder::new()
        .name("recto-main-thread-probe".into())
        .spawn(move || elsewhere.find_key().is_some())
        .is_ok_and(|other| other.join().unwrap_or(false));
    let other_took = indexer.find_key_report()["source"].clone();
    println!("main={on_main} main_got={main_got} main_took={main_took} other_got={other_got} other_took={other_took}");
}
