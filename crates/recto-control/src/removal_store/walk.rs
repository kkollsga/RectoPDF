//! The walk of a removal's plan (`docs/design/removal.md` §10): the compartment where it lives. [`survey`] is the survey it walks: [`survey_for_removal`] runs every
//! store's survey once, with a pin on every artifact the plan will act on, and [`barrier_pins`] turns those pins into the record's (root position, inode, kind) and its
//! list of volume UUIDs. [`begin`] is the walk from the confirmation to the barrier (the Mac only, as the record's store is): when it returns `Ok` the record is on the
//! drive and every writer is held, and when it stops nothing has changed. [`after`] walks on from there to the record's retirement: the purges, the install, the session's steps and the release (the Mac only).

#[cfg(target_os = "macos")]
mod after;
#[cfg(target_os = "macos")]
mod begin;
#[cfg(target_os = "macos")]
mod resume;
mod survey;

#[cfg(target_os = "macos")]
pub use after::{Failed, Finished, Holding, InSession, Install, Installed, Stuck, walk_on};
#[cfg(target_os = "macos")]
pub use begin::{Asked, Begun, Candidate, CandidateFile, CandidateRefused, Left, LookError, Looked, Moment, Stopped, Watch, Why, begin, look, offer, walkable};
pub use survey::{BarrierPins, Inventoried, PinsRefused, SurveyError, Volume, Where, barrier_pins, survey_for_removal, volumes_of};
