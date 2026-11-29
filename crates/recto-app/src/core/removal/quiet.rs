//! **The two acknowledgments a removal's quiesce takes from the app that need no wait** (`docs/design/removal.md`, "Renders and offers (4c)"): that no
//! page of the old version drawn or read before now will be kept (`Quiesce(Renders)`), and that no copy asked for before now will reach the clipboard
//! (`Quiesce(ClipboardOffers)`). Each is a bump made under the lock that already owns that order, so the return of the call is the acknowledgment:
//! no proof type, as nothing later takes one.
//!
//! Neither waits on a worker, holds a lock past its call or starts a thread (`renders` makes one small list of the panes' page views, one `Vec`), so the plan's walk thread calls them holding no session lock
//! (rule 3). Each is bumped again after the new version is installed (`PublishInvalidation`), by [`InTheApp::published`]: the floor raise
//! comes again through `Removal::publish` (not through `renders`) and `offers` is called again; a job or copy started between the two reads the old file
//! and lands under the new order, and only a second bump refuses it. Both are idempotent.
//!
//! **The carrier's `PublishInvalidation` is [`InTheApp::published`]** (`Step 4d-2 as built`): those same two bumps, and **it does change what a person sees**: every page view
//! of the version that was written over, in every pane, drops its tiles, selection text and links and redraws from the new file in place. It waits on no worker either.

use super::Removal;
use crate::core::Tools;
use crate::panes::Panes;
use recto_agent::{AgentError, Code, exit};
use recto_control::host::SessionHost;
use recto_control::record_store::RecordStore;
use recto_control::removal_store::quiesce::{InApp, Quieting, Refused, Writers, name, words};
use recto_core::removal::Writer;
use recto_platform::FileStamp;
use recto_reader::Engine;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// **Refuses every render asked for before now,** in every pane's page view (pane 0 holds the warm tabs): the sum of the views raised.
// Nothing calls it in production until 4d's carrier does (`removal.md`, "Step 4c as built"); the headless test calls it.
#[allow(dead_code)]
pub(crate) fn renders(engine: &Engine, panes: &Panes) -> u32 {
    panes.engines(engine).iter().map(|engine| engine.removal().raise_floors()).sum()
}

/// **Refuses every copy asked for before now** and drops one that landed and the host hasn't taken (`Tool::raise_ticket_for_removal`): whether one was
/// dropped. What is already on the clipboard is left as it is.
// As `renders`: 4d's carrier calls it.
#[allow(dead_code)]
pub(crate) fn offers(tools: &Tools) -> bool {
    tools.tool().raise_ticket_for_removal()
}

/// The two bumps as the app gives them, for [`Writers::app`]: borrowed for one call, nothing stored in the host.
// As `renders`: 4d's carrier calls it.
#[allow(dead_code)]
pub(crate) struct InTheApp<'a> {
    pub engine: &'a Engine,
    pub panes: &'a Panes,
    pub tools: &'a Tools,
}

impl InApp for InTheApp<'_> {
    fn renders(&self) -> u32 {
        renders(self.engine, self.panes)
    }

    fn offers(&self) -> bool {
        offers(self.tools)
    }

    /// The same two bumps again (one implementation: [`offers`] is the same ticket bump), and the views of `old` dropped in every pane (`Removal::publish`). The sum of
    /// the views dropped. Each engine takes its own lock alone and `panes.engines` has let go of its own.
    fn published(&self, old: Option<FileStamp>) -> u32 {
        let dropped = self.panes.engines(self.engine).iter().map(|engine| engine.removal().publish(old)).sum();
        offers(self.tools);
        dropped
    }
}

/// What a walk's quiesce steps act on, from the session host's own parts and the saver's store: no session lock is taken, and `app` is the bumps.
// As `renders`: 4d's carrier calls it.
#[allow(dead_code)]
pub(crate) fn writers<'a>(host: &'a SessionHost<recto_agent::DrawableLoader>, store: &'a Arc<RecordStore>, app: &'a dyn InApp) -> Writers<'a> {
    Writers {
        store,
        indexer: host.indexer(),
        generator: host.generator(),
        lease: host.caches_lease(),
        app,
    }
}

/// One quiesce step of a walk. **Blocks up to the walk's one deadline** (3 s) for a queue's thread, so it runs on the removal command's own thread, **never the UI thread** (`Quieting::ack` asserts it), and holds no session lock. Acknowledges it, notes it for `qa removal-state`, and maps a refusal to the words a person and an agent are both told.
// As `renders`: 4d's carrier calls it.
#[allow(dead_code)]
pub(crate) fn ack(removal: &Removal, quieting: &mut Quieting, writer: Writer, writers: &Writers<'_>) -> Result<(), AgentError> {
    if quieting.acked() == 0 {
        removal.quiet.begin();
    }
    let result = quieting.ack(writer, writers);
    removal.quiet.noted(quieting.acked(), result.as_ref().err());
    result.map_err(|refused| AgentError::new(Code::REMOVAL_BUSY, words(&refused), exit::BUSY))
}

/// The walk's `ReleaseLeases`: every hold and lease goes, and nothing is acknowledged any more.
// As `renders`: 4d's carrier calls it.
#[allow(dead_code)]
pub(crate) fn release(removal: &Removal, quieting: Quieting) {
    drop(quieting);
    removal.quiet.noted(0, None);
}

/// The writers in plan order, to name the bits of an acknowledged set (`Writer::ALL` is `recto-core`'s and private).
const WRITERS: [Writer; 7] = [
    Writer::Journals,
    Writer::SleepFiles,
    Writer::IndexJobs,
    Writer::HeadingJobs,
    Writer::AgentExports,
    Writer::Renders,
    Writer::ClipboardOffers,
];

// The acknowledged set is one byte, a bit for each writer by `Writer as u8`.
const _: () = assert!(WRITERS.len() <= 8);

/// What `qa removal-state` says of a removal's quiesce: two bytes, no lock, no thread.
#[derive(Default)]
pub(crate) struct Seen {
    /// A bit for each writer held or bumped, by `Writer as u8`.
    acked: AtomicU8,
    /// Where the last walk stopped, as the writer's number plus one; 0 is nowhere. Kept until the next walk's first acknowledgment.
    stopped: AtomicU8,
}

impl Seen {
    fn begin(&self) {
        self.stopped.store(0, Ordering::SeqCst);
    }

    fn noted(&self, acked: u8, refused: Option<&Refused>) {
        self.acked.store(acked, Ordering::SeqCst);
        if let Some(refused) = refused {
            self.stopped.store(refused.writer as u8 + 1, Ordering::SeqCst);
        }
    }

    /// `{ "acked": [codes…], "stopped": code | null }`.
    pub(crate) fn report(&self) -> Value {
        let acked = self.acked.load(Ordering::SeqCst);
        let held: Vec<&str> = WRITERS
            .iter()
            .filter(|writer| acked & (1 << **writer as u8) != 0)
            .map(|writer| name(*writer))
            .collect();
        let stopped = WRITERS
            .iter()
            .find(|writer| **writer as u8 + 1 == self.stopped.load(Ordering::SeqCst))
            .map(|writer| name(*writer));
        json!({ "acked": held, "stopped": stopped })
    }
}

#[cfg(test)]
mod tests;
