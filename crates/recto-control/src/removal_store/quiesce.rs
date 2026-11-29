//! **The carrier's quiesce part** (`docs/design/removal.md` §10, "The carrier (4d, the command slice)" and "Step 4d-1 as built"): the seven `Quiesce(Writer)` steps of a
//! removal's plan, mapped to the holds that make each writer quiet, under **one deadline**, and kept until the walk lets go at `ReleaseLeases`.
//!
//! The command slice's walk owns a [`Quieting`] (made after the confirmation, the [`Leases`] moved in) and calls [`Quieting::ack`] for each `Quiesce` step in plan order.
//! Nothing in production calls it yet. A step's `Ok` is the plan's `Ack::Done`; an `Err` is a [`Refused`], which lets every hold go (the leases stay until the walk drops
//! the `Quieting`) and says in [`words`] what a person is told. Nothing is deleted and no record is written: the barrier comes after the last of these steps.
//!
//! **The mapping.** `Journals` and `SleepFiles` are the record store's one hold ([`RecordStore::hold_for_removal`]); `IndexJobs` the indexer's; `HeadingJobs` the generator's;
//! `AgentExports` the caches' proof ([`CachesQuiet::quiesce`], which takes the two holds, takes the caches lock exclusively, and lets this session's agent claims go);
//! `Renders` and `ClipboardOffers` are the app's two bumps, through [`InApp`]. "Both flavors" is the app's own store's hold with the windowless lease in [`Leases`]: the pair
//! [`HistoryQuiet::of`] proves.
//!
//! **One deadline.** `until` is set at the first `ack`, `now + limit` ([`QUIESCE_LIMIT`], the owner's 3 s, and `recto index clear`'s own wait), and both queues' holds get the same
//! `until`. A writer seen still going at `until` refuses; the deadline is a rule, never a guess at a machine's speed.
//!
//! **"Never a force-kill", as read here** (`docs/OWNER-RULES.md`, 2026-11-28, and the coordinator's decision for this slice). Each hold stops its work by the queue's ordinary cancel,
//! the same one `recto index clear` uses: the indexer's helper by its stdin closing, and the generator's by its stop flag, which ends a walled helper that writes nothing. Past
//! `until` nothing more is done: the hold lets go and the walk stops. There is no escalation and nothing here kills harder.
//!
//! **`PublishInvalidation`** is the carrier's third call on the app, [`Quieting::publish`], made after the new version is installed (`InstallTarget`, `CleanSession`,
//! `VerifyFinal` and `MarkComplete` come first): the two bumps again, and the page views of the version that was written over dropped so they redraw from the new file
//! (`Step 4d-2 as built`). It acknowledges nothing new and leaves the acknowledged set as it is.
//!
//! **Off the UI thread, holding no session lock.** [`Writers`] borrows no `Session`, and `ack` takes nothing of the session: the removal command's own thread calls it, as the clear's
//! does. A hold taken under the session lock would stall to its deadline behind the session's blocking calls.
//!
//! **Drop order** of a [`Quieting`] is `caches`, `generating`, `index`, `history`, `leases`: the caches' exclusive lock goes back first, then the queues are let go, then the
//! record store, then the leases.

use crate::caches_lease::CachesLease;
use crate::generating::{GenHold, Generator};
use crate::indexing::{IndexHold, Indexer, NotQuiet};
use crate::record_store::{HoldRefused, RecordStore, RemovalHold};
use crate::removal_store::CachesQuiet;
use crate::removal_store::HistoryQuiet;
use crate::removal_store::leftovers::leases::Leases;
use recto_core::removal::Writer;
use recto_platform::FileStamp;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the walk gives the queues to stop, from its first quiesce step: the owner's 3 s, stated once, as `recto index clear` waits.
pub const QUIESCE_LIMIT: Duration = recto_agent::index::STOP_WAIT;

/// What a person is told when work in this app that will end is still going (the owner's sentence, 2026-11-28, exactly).
pub const COULDNT_STOP: &str =
    "RectoPDF couldn't finish the removal just now because it is still working on a document. Nothing was changed. Try again in a moment.";

/// Another RectoPDF program on this Mac (a `recto serve` or `recto session`) is using the search index. Awaiting the owner's word (Q1): the sentence is the recommended one and
/// is easy to change here.
pub const OTHER_PROGRAM: &str =
    "RectoPDF couldn't finish the removal because another RectoPDF program on this Mac is using the search index. Nothing was changed. Quit it and try again.";

/// RectoPDF couldn't lock its own files (its state folder, session record or lease couldn't be read or locked). Awaiting the owner's word (Q1): the sentence is the recommended one
/// and is easy to change here.
pub const COULDNT_LOCK: &str = "RectoPDF couldn't finish the removal because it couldn't lock its own files. Nothing was changed.";

/// The app's two bumps, passed in for each call (the host stores nothing of them): `recto-app`'s `core/removal/quiet.rs` gives them.
pub trait InApp {
    /// Raises every held page view's floor, so a render planned before lands as stale. Returns how many views it reached. Waits for no worker.
    fn renders(&self) -> u32;
    /// Raises the snapshot tool's and the text copy's ticket, so an earlier offer is never put after it. Whether anything was in flight.
    fn offers(&self) -> bool;
    /// **A removal's `PublishInvalidation`:** both bumps again, then every page view of the version `old` that was written over drops what the floor can't reach, so it
    /// redraws from the new file in place. Returns how many views were dropped. Called holding no session lock, after the install.
    ///
    /// What `old` is, for the command slice: a Save: the source's stamp before the install (the plan's `Binding.version.source`); a Save As onto an existing file: that
    /// file's stamp before the install; a Save As to a new file: `None`, since nothing was written over, so only the bumps run and a source kept on purpose keeps its pictures.
    /// It is the whole `stat` (the device is not compared).
    fn published(&self, old: Option<FileStamp>) -> u32;
}

/// What the walk's steps act on, borrowed for one call. It holds no `Session`: nothing here may be taken under the session's lock.
pub struct Writers<'a> {
    pub store: &'a Arc<RecordStore>,
    pub indexer: Option<&'a Indexer>,
    pub generator: Option<&'a Generator>,
    pub lease: Option<&'a Arc<CachesLease>>,
    pub app: &'a dyn InApp,
}

/// Why a writer couldn't be made quiet. Nothing was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A queue's thread or a use of its key was still going at the deadline.
    StillRunning { building: bool, uses: u32 },
    /// Another hold is on it already.
    AlreadyHeld,
    /// Another process uses the caches.
    OtherProcess,
    /// A lease, a queue or an earlier step the hold needs isn't there (out of order, or the app has no state folder).
    NoLease,
    /// The record store's refusal.
    Record(HoldRefused),
}

/// A refused step: which writer, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub writer: Writer,
    pub why: Why,
}

impl From<NotQuiet> for Why {
    fn from(not: NotQuiet) -> Self {
        match not {
            NotQuiet::AlreadyHeld => Why::AlreadyHeld,
            NotQuiet::StillRunning { building, uses } => Why::StillRunning { building, uses },
            NotQuiet::OtherProcess => Why::OtherProcess,
            NotQuiet::NoLease => Why::NoLease,
        }
    }
}

/// The words for a refusal, the same for a person and an agent. Work in this app that will end is the owner's sentence; another program and a lock that can't be had are
/// Q1's (pending).
pub fn words(refused: &Refused) -> &'static str {
    match refused.why {
        Why::StillRunning { .. } | Why::AlreadyHeld | Why::Record(HoldRefused::Loading | HoldRefused::AlreadyHeld) => COULDNT_STOP,
        Why::OtherProcess => OTHER_PROGRAM,
        Why::NoLease | Why::Record(HoldRefused::OtherInstance | HoldRefused::Withheld | HoldRefused::Unreadable) => COULDNT_LOCK,
    }
}

/// The writer's name in the QA state, never a refusal's code (named `name`, not `code`, so the table of codes doesn't read it as one: `recto-agent/tests/codes.rs`).
pub fn name(writer: Writer) -> &'static str {
    match writer {
        Writer::Journals => "journals",
        Writer::SleepFiles => "sleep_files",
        Writer::IndexJobs => "index_jobs",
        Writer::HeadingJobs => "heading_jobs",
        Writer::AgentExports => "agent_exports",
        Writer::Renders => "renders",
        Writer::ClipboardOffers => "clipboard_offers",
    }
}

/// The holds of one removal's walk, from its first quiesce step until the walk lets go (`drop`, at `ReleaseLeases`). Fields drop in the order they are declared.
#[derive(Debug)]
pub struct Quieting {
    caches: Option<CachesQuiet>,
    generating: Option<GenHold>,
    index: Option<IndexHold>,
    history: Option<RemovalHold>,
    leases: Leases,
    limit: Duration,
    until: Option<Instant>,
    acked: u8,
    /// Made by [`Quieting::resuming`]: its `Journals` step acknowledges the hold it was given (a record is there, which a fresh hold refuses).
    resumed: bool,
}

impl Quieting {
    /// The walk's, with the leases it took moved in and `limit` as the one deadline's length ([`QUIESCE_LIMIT`] in production).
    pub fn new(leases: Leases, limit: Duration) -> Self {
        Self {
            caches: None,
            generating: None,
            index: None,
            history: None,
            leases,
            limit,
            until: None,
            acked: 0,
            resumed: false,
        }
    }

    /// A resumed walk's: the same as [`Quieting::new`], but with the record store's hold already taken beside the walk's own record (`RemovalHold::resuming`), which
    /// `Quiesce(Journals)` then acknowledges instead of taking another (a fresh hold refuses a record). Every other step is as in `new`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // The walk that resumes is the Mac's, as the record's store is.
    pub fn resuming(leases: Leases, limit: Duration, hold: RemovalHold) -> Self {
        Self {
            history: Some(hold),
            resumed: true,
            ..Self::new(leases, limit)
        }
    }

    /// Makes `writer` quiet, and keeps it so. On a refusal every hold is let go (the leases stay) and nothing was changed. On the walk's own thread, never the UI's.
    pub fn ack(&mut self, writer: Writer, writers: &Writers<'_>) -> Result<(), Refused> {
        // Rule 3: this waits up to the deadline for a queue's thread, so the UI thread never calls it.
        debug_assert!(
            !recto_platform::thread::is_main_thread(),
            "a removal's quiesce waits up to its deadline: never on the UI thread"
        );
        let until = *self.until.get_or_insert_with(|| Instant::now() + self.limit);
        match self.hold(writer, writers, until) {
            Ok(()) => {
                self.acked |= 1 << writer as u8;
                Ok(())
            }
            Err(why) => {
                self.let_go_of_holds();
                Err(Refused { writer, why })
            }
        }
    }

    fn hold(&mut self, writer: Writer, writers: &Writers<'_>, until: Instant) -> Result<(), Why> {
        match writer {
            Writer::Journals => {
                // A resumed walk's hold was given with it: acknowledged once, and a second ask is `AlreadyHeld` as in any other.
                let given = self.resumed && self.history.is_some() && self.acked & (1 << Writer::Journals as u8) == 0;
                if self.history.is_some() && !given {
                    return Err(Why::AlreadyHeld);
                }
                if !given {
                    self.history = Some(writers.store.hold_for_removal().map_err(Why::Record)?);
                }
            }
            // The store's one hold acknowledges both; out of order, there is nothing to acknowledge.
            Writer::SleepFiles => {
                if self.history.is_none() {
                    return Err(Why::NoLease);
                }
            }
            Writer::IndexJobs => {
                let indexer = writers.indexer.ok_or(Why::NoLease)?;
                self.index = Some(indexer.hold_for_removal(until)?);
            }
            Writer::HeadingJobs => {
                let generator = writers.generator.ok_or(Why::NoLease)?;
                self.generating = Some(generator.hold_for_removal(until)?);
            }
            Writer::AgentExports => {
                let lease = writers.lease.ok_or(Why::NoLease)?;
                let (Some(index), Some(generating)) = (self.index.take(), self.generating.take()) else {
                    return Err(Why::NoLease);
                };
                self.caches = Some(CachesQuiet::quiesce(index, generating, lease)?);
            }
            Writer::Renders => {
                writers.app.renders();
            }
            Writer::ClipboardOffers => {
                writers.app.offers();
            }
        }
        Ok(())
    }

    /// The walk's `PublishInvalidation`: the app's second bumps and the drop of the old version's views ([`InApp::published`]). Acknowledges nothing and changes no hold.
    /// Only after the `Renders` and `ClipboardOffers` steps (the walk's order, since a refusal clears the acknowledged set).
    pub fn publish(&self, writers: &Writers<'_>, old: Option<FileStamp>) -> u32 {
        debug_assert!(
            self.acked & (1 << Writer::Renders as u8) != 0 && self.acked & (1 << Writer::ClipboardOffers as u8) != 0,
            "PublishInvalidation comes after the quiesce's two bumps"
        );
        writers.app.published(old)
    }

    /// Lets every hold go but the leases, in the drop order.
    fn let_go_of_holds(&mut self) {
        self.caches = None;
        self.generating = None;
        self.index = None;
        self.history = None;
        self.acked = 0;
    }

    /// A bit for each writer acknowledged and still held or bumped, by `Writer as u8`.
    pub fn acked(&self) -> u8 {
        self.acked
    }

    /// The proof the history's purges take: the record store's hold with the windowless lease, once `Journals` is acknowledged.
    pub fn history(&self) -> Option<HistoryQuiet<'_>> {
        HistoryQuiet::of(self.history.as_ref()?, &self.leases)
    }

    /// The proof the caches' purge takes, once `AgentExports` is acknowledged.
    pub fn caches(&self) -> Option<&CachesQuiet> {
        self.caches.as_ref()
    }

    /// The record store's hold, once `Journals` is acknowledged: what the walk's session steps write through.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn store_hold(&self) -> Option<&RemovalHold> {
        self.history.as_ref()
    }

    /// Lets everything go but the record store's hold, which is returned (the walk's `ReleaseLeases`): the caches' exclusive lock, the queues and the leases, in
    /// the declared drop order with `history` taken out. The hold stays until the record is gone, since its drop lets the store read the disk again.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn into_history(self) -> Option<RemovalHold> {
        let Self {
            caches,
            generating,
            index,
            history,
            leases,
            ..
        } = self;
        drop(caches);
        drop(generating);
        drop(index);
        drop(leases);
        history
    }
}

#[cfg(test)]
pub(crate) mod tests;
