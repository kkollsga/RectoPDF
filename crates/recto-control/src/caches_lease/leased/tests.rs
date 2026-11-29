//! `LeasedCorpus` says by hand what `ReadOnlyCorpus` says; they are held to the same answers.

use super::*;
use crate::caches_lease::{another_process_holds, state};
use crate::state::StatePaths;
use recto_agent::index::ReadOnlyCorpus;

/// Failure: `LeasedCorpus` restates the plain answers of `ReadOnlyCorpus` (it can't forward them without loading the key), and one of the two changes alone: a
/// command run through `recto local` then queues a build, reports a load or says a job is under way where the read-only corpus says nothing is, or a read of a
/// corpus with the lease had is refused where the read-only one allows it. Compared answer by answer, with the lease had (and, for the two that look at it,
/// not had).
#[test]
fn the_leased_corpus_answers_what_the_read_only_one_does() {
    let (_dir, paths) = state();
    let leased = LeasedCorpus::new(&paths);
    let plain = ReadOnlyCorpus {
        root: paths.corpus.clone(),
        key: Some(recto_platform::find_key::FindKey::for_tests(1)),
        documents: None,
    };
    assert!(leased.had(), "the lease is had on a clean state folder");
    assert_eq!(leased.root(), plain.root());
    assert_eq!(leased.cache_use().is_some(), plain.cache_use().is_some());
    assert_eq!(leased.starts_builds(), plain.starts_builds());
    assert_eq!(leased.load(), plain.load());
    assert_eq!(leased.find_key_report(), plain.find_key_report());
    for number in 1..=3u8 {
        let key = CorpusKey::from_hex(&format!("{number:02x}").repeat(32)).unwrap();
        assert_eq!(leased.job(key), plain.job(key));
        assert_eq!(leased.made_agent_folder(key), plain.made_agent_folder(key));
        leased.want(Path::new("/nowhere/1.pdf"), key);
        assert_eq!(leased.job(key), JobState::Idle, "an ask to a read-only corpus is taken by no one");
    }
    leased.note_asked();
    leased.cancel(None);
    assert_eq!(leased.load(), (0, 0));
}

/// Failure: the not-had half of `LeasedCorpus` drifts from what a read-only corpus would say with nothing to use: with another process holding the caches' lock, a command run
/// through `recto local` reads a corpus (which writes `app/used`), makes an agent's folder or deletes, where it must refuse each; or the answers that don't look at the lease
/// (the root, no jobs, no load, no builds) stop matching `ReadOnlyCorpus`'s. The three that look at the lease are `None` and `false`; the rest are `ReadOnlyCorpus`'s.
#[test]
fn the_leased_corpus_without_the_lease_refuses_what_uses_the_caches_and_answers_the_rest_alike() {
    let (_dir, paths) = state();
    let _other = another_process_holds(&paths);
    let leased = LeasedCorpus::new(&paths);
    let plain = ReadOnlyCorpus {
        root: paths.corpus.clone(),
        key: Some(recto_platform::find_key::FindKey::for_tests(1)),
        documents: None,
    };
    let key = CorpusKey::from_hex(&"01".repeat(32)).unwrap();
    assert!(leased.find_key().is_none(), "a read of the caches was allowed without the lease");
    assert!(leased.cache_use().is_none(), "a delete was allowed without the lease");
    assert!(!leased.made_agent_folder(key), "an agent's folder was allowed without the lease");
    assert!(plain.find_key().is_some() && plain.cache_use().is_some(), "the read-only one has all of them");
    assert_eq!(leased.root(), plain.root());
    assert_eq!(leased.job(key), plain.job(key));
    assert_eq!(leased.load(), plain.load());
    assert_eq!(leased.starts_builds(), plain.starts_builds());
    assert_eq!(leased.find_key_report(), plain.find_key_report());
}

/// Failure: `LeasedCorpus` says "a removal" for a lease that was never opened (a `recto local` command on a state folder whose lock file was refused), or "unopened"
/// for a lease a removal's record or another process holds, or `None` for either, so `index clear` and an agent's folder name the wrong cause. A had lease says `None`.
#[test]
fn the_leased_corpus_says_why_the_caches_are_refused() {
    use recto_agent::index::CachesRefused;
    let (_dir, paths) = state();
    assert_eq!(refused_after_a_use(&paths), None, "a lease that is had refuses nothing");

    let (_dir, paths) = state();
    let _other = another_process_holds(&paths);
    assert_eq!(refused_after_a_use(&paths), Some(CachesRefused::Removal), "another process holds the lock");

    let (_dir, paths) = state();
    crate::removal_store::pending_fixture::seed(&paths.root, crate::removal_store::pending_fixture::Kind::Pending);
    assert_eq!(refused_after_a_use(&paths), Some(CachesRefused::Removal), "a removal's record is there (gated)");

    // A pipe at the lock's name: the take is refused at once and the lease is never opened.
    let (_dir, paths) = state();
    let made = std::process::Command::new("mkfifo")
        .arg(crate::caches_lease::lock_path(&paths))
        .status()
        .expect("mkfifo");
    assert!(made.success(), "a pipe at the lock's name");
    assert_eq!(refused_after_a_use(&paths), Some(CachesRefused::Unopened), "the lock couldn't be opened");
}

/// A command's first use takes the lease, and the reason is asked after it, as `clear` and `make_agent_folder` do. An untaken lease is not refused, and asking never takes it.
fn refused_after_a_use(paths: &StatePaths) -> Option<recto_agent::index::CachesRefused> {
    let leased = LeasedCorpus::new(paths);
    assert_eq!(leased.caches_refused(), None, "asking took or refused a lease nobody had used");
    assert!(leased.lease.get().is_none(), "asking took the lease");
    let _ = leased.cache_use();
    leased.caches_refused()
}
