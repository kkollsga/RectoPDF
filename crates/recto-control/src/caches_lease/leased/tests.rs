//! `LeasedCorpus` says by hand what `ReadOnlyCorpus` says; they are held to the same answers.

use super::*;
use crate::caches_lease::state;
use recto_agent::index::ReadOnlyCorpus;

/// Failure: `LeasedCorpus` restates the plain answers of `ReadOnlyCorpus` (it can't forward them without loading the key), and one of the two changes alone: a
/// command run through `recto local` then queues a build, reports a load or says a job is under way where the read-only corpus says nothing is, or a read of a
/// corpus with the lease had is refused where the read-only one allows it. Compared answer by answer, with the lease had (and, for the two that look at it,
/// not had).
#[test]
fn the_leased_corpus_answers_what_the_read_only_one_does() {
    let (_dir, paths) = state();
    let leased = LeasedCorpus::new(&paths);
    let plain = ReadOnlyCorpus(paths.corpus.clone(), Some(recto_platform::find_key::FindKey::for_tests(1)));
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
