//! Read-only surveys of what the app has kept about a document, for safe removal (`docs/design/removal.md` §4). One module per store; each
//! lists its own folder and adds what it finds to a `recto_core::removal::Survey`. Nothing here deletes, writes or opens a file for its
//! content, and nothing is wired to a command yet.

mod backups;
/// The record store writes in place by descriptor, which only the Mac's folder helper gives (it is a stand-in elsewhere).
#[cfg(target_os = "macos")]
pub mod barrier;
mod caches;
mod caches_quiet;
#[cfg(test)]
mod copy_fixtures;
#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod destinations_tests;
pub mod gate;
mod history_pins;
mod history_quiet;
mod journals;
pub mod ledger;
pub mod leftovers;
mod legacy_session;
mod library;
mod placing;
mod purge;
pub mod quiesce;
mod record;
mod update_copy;
pub mod walk;
mod writer_temps;

pub use backups::{survey_backups, survey_backups_pinned};
pub use caches::purge::{CacheRoots, purge_caches};
pub use caches::{CacheTarget, caches_are_clear, survey_caches, survey_caches_to_clear};
pub use caches_quiet::CachesQuiet;
pub use history_pins::Pins;
pub use history_quiet::HistoryQuiet;
pub use journals::{survey_journals, survey_journals_pinned};
pub use legacy_session::survey_legacy_sessions;
pub use library::survey_library;
pub use purge::{HistoryRoots, PurgeStop, Purged, VolumeNow, ack, purge_history};
pub use record::{survey_record, survey_record_pinned};
pub use update_copy::survey_update_copy;
pub use writer_temps::survey_writer_temps;
#[cfg(test)]
mod testing;
