//! **A removal's calls on the page view, from the app** (`docs/design/removal.md`, "Renders and offers (4c)"): the extension point for what a removal asks
//! of a page view. `Engine` has the one accessor, [`Engine::removal`]; each call a later step adds goes on [`Removal`], not on `Engine`.
//!
//! A borrow of the [`Engine`], built inline: each method takes the page view's lock once, as `Selection::show_hidden` does, and lets it go.

use super::{Engine, lock};
use recto_platform::FileStamp;

/// What a removal asks of this page view.
#[derive(Clone, Copy)]
pub struct Removal<'a> {
    engine: &'a Engine,
}

// size: one reference, so taking it costs what calling a method of `Engine` did.
const _: () = assert!(size_of::<Removal<'static>>() <= size_of::<usize>(), "a facade of the engine grew");

impl Engine {
    /// What a removal asks of this page view.
    #[inline]
    pub fn removal(&self) -> Removal<'_> {
        Removal { engine: self }
    }
}

impl Removal<'_> {
    /// **Refuses every page of every tab this page view holds that was asked for before now** (`tiles::removal::raise_floors`), and says how many views
    /// it raised. Takes the page view's lock once and lets it go. It doesn't call `after`: nothing is asked for here, and a job it stopped is still on the
    /// drawing thread, which finishes it and plans again. Safe from any thread that holds no lock of the session's.
    pub fn raise_floors(&self) -> u32 {
        crate::tiles::removal::raise_floors(&mut lock(&self.engine.shared.reader))
    }

    /// **A removal's `PublishInvalidation`** (`tiles::removal::publish`): raises every floor again, then drops what the views of the version `old` held (the
    /// version that was written over; `None` when nothing was) so they redraw from the new file, and says how many views it dropped. Takes the page view's
    /// lock once. If it dropped anything it tells the host the ops and unparks the drawing thread, which plans the redraw (as `Points::withhold_own_pages`
    /// does); otherwise it lets the lock go. Safe from any thread that holds no lock of the session's.
    pub fn publish(&self, old: Option<FileStamp>) -> u32 {
        let mut reader = lock(&self.engine.shared.reader);
        let dropped = crate::tiles::removal::publish(&mut reader, old);
        if dropped > 0 {
            self.engine.after(reader);
        }
        dropped
    }
}
