//! The in-process route: the same dispatch, the same levels and the same log as the socket, with no server. Tests and QA scripts use it. Tabs last only as long as this process.

use crate::log::ActivityLog;
use crate::{levels, state::StatePaths};
use recto_agent::index::{CacheUse, Indexing, JobState, KeyUse, ReadOnlyCorpus};
use recto_agent::{AgentError, Command, Level, Refused, acted_tab, allowed, refusal, run_supported, table, with_acted_tab};
use recto_index::corpus::CorpusKey;
use recto_session::{DocLoader, Session};
use serde_json::Value;
use std::path::Path;
use std::sync::OnceLock;

/// Runs a command in this process, at the level the user set, and logs it. Nothing about this route raises a level.
pub fn run_here<L: DocLoader + Clone>(session: &mut Session<L>, paths: &StatePaths, log: &mut ActivityLog, command: &Command) -> Result<Value, AgentError> {
    // A session on a test state folder uses only files in its own folders, however many commands it's given.
    crate::quiet::confine(session, paths);
    let level = levels::current(paths);
    let acted = acted_tab(session, command);
    // What's been built gets read. Nothing lives long enough here to build one.
    let corpus = KeyWhenUsed {
        paths,
        corpus: OnceLock::new(),
    };
    let result = if allowed(level, command.access()) {
        run_supported(session, level, command, Some(&corpus), &crate::removal_store::ledger::ProvenanceOnly::of(paths))
    } else {
        Err(refusal(table::display_name(command.tag()), level, command.access()))
    };
    let outcome = result.as_ref().map_or_else(|error| error.code.as_str(), |_| "ok");
    log.record(command.tag(), level, outcome, &with_acted_tab(command.log_details(), acted, &result, command));
    result
}

/// [`ReadOnlyCorpus`] that takes the Find key at the command's first use of the index, never for a command that doesn't use it: loading it can read or make
/// a file, or call the Keychain, and most commands (`status`, `open`, `tabs`) never ask for an index.
struct KeyWhenUsed<'a> {
    paths: &'a StatePaths,
    corpus: OnceLock<ReadOnlyCorpus>,
}

impl KeyWhenUsed<'_> {
    fn corpus(&self) -> &ReadOnlyCorpus {
        self.corpus.get_or_init(|| {
            ReadOnlyCorpus(
                self.paths.corpus.clone(),
                crate::find_keys::load(&crate::find_keys::plan(self.paths, crate::find_keys::Host::Cli)).key,
            )
        })
    }
}

/// Everything but the key is what `ReadOnlyCorpus` says without looking at its key.
impl Indexing for KeyWhenUsed<'_> {
    fn root(&self) -> &Path {
        &self.paths.corpus
    }
    fn find_key(&self) -> Option<KeyUse<'_>> {
        self.corpus().find_key()
    }
    fn cache_use(&self) -> Option<CacheUse<'_>> {
        Some(CacheUse::plain())
    }
    fn want(&self, _path: &Path, _key: CorpusKey) {}
    fn job(&self, _key: CorpusKey) -> JobState {
        JobState::Idle
    }
    fn load(&self) -> (u32, u32) {
        (0, 0)
    }
    fn starts_builds(&self) -> bool {
        false
    }
}

/// Reads one line a client sent, and logs a refusal of it under the command it was for: `unknown` for a line that's no command, and the command's own name
/// for one whose arguments its type refuses (step R2.5). The first of a kind is a line of its own and the repeats are counted
/// ([`ActivityLog::record_refused_as_read`]): this runs before the level is looked at, so an agent at Off can repeat it. Only the name and the code: nothing
/// of what the line held. The socket and `recto session` read every line through this, so a refusal reads and is logged alike by either.
pub fn read_line(log: &mut ActivityLog, level: impl FnOnce() -> Level, line: &[u8]) -> Result<Command, Refused> {
    let read = std::str::from_utf8(line).map_or_else(|_| Err(Refused::not_a_command()), recto_agent::read);
    if let Err(refused) = &read {
        log.record_refused_as_read(refused.tag, level(), refused.error.code);
    }
    read
}

#[cfg(test)]
mod lazy_key_tests;
