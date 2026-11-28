//! **The two acknowledgments a removal's quiesce takes from the app that need no wait** (`docs/design/removal.md`, "Renders and offers (4c)"): that no
//! page of the old version drawn or read before now will be kept (`Quiesce(Renders)`), and that no copy asked for before now will reach the clipboard
//! (`Quiesce(ClipboardOffers)`). Each is a bump made under the lock that already owns that order, so the return of the call is the acknowledgment:
//! no proof type, as nothing later takes one.
//!
//! Neither waits on a worker, holds a lock past its call or starts a thread (`renders` makes one small list of the panes' page views, one `Vec`), so the plan's walk thread calls them holding no session lock
//! (rule 3). Each is called again after the new version is installed (`PublishInvalidation`): a job or copy started between the two reads the old file
//! and lands under the new order, and only a second bump refuses it. Both are idempotent and change nothing a person sees.

use crate::core::Tools;
use crate::panes::Panes;
use recto_reader::Engine;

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

#[cfg(test)]
mod tests;
