//! Read-only surveys of what the app has kept about a document, for safe removal (`docs/design/removal.md` §4). One module per store; each
//! lists its own folder and adds what it finds to a `recto_core::removal::Survey`. Nothing here deletes, writes or opens a file for its
//! content, and nothing is wired to a command yet. The full removal's walk, purges, cache surveys and record were taken out on 2026-11-29 (the simpler
//! removal, S1); what is left is the gate, the quiesce and its two proofs, and what Clear Leftovers uses.

mod backups;
mod caches_quiet;
#[cfg(test)]
mod copy_fixtures;
#[cfg(test)]
mod destinations_tests;
pub mod gate;
mod history_pins;
mod history_quiet;
mod journals;
pub mod ledger;
pub mod leftovers;
mod legacy_session;
pub(crate) mod old_ledger;
/// What a state root's `removal/` can hold, and a plan to quiesce for: tests only, never the app.
#[cfg(all(target_os = "macos", any(test, feature = "test-seams")))]
pub mod pending_fixture;
mod placing;
pub mod quiesce;
mod update_copy;
mod writer_temps;

pub use backups::{survey_backups, survey_backups_pinned};
pub use caches_quiet::CachesQuiet;
pub use history_pins::Pins;
pub use history_quiet::HistoryQuiet;
pub use journals::{survey_journals, survey_journals_pinned};
pub use legacy_session::survey_legacy_sessions;
pub use update_copy::survey_update_copy;
pub use writer_temps::survey_writer_temps;
#[cfg(test)]
mod testing;
