//! **A removal's calls on the page view, from the app** (`docs/design/removal.md`, "Renders and offers (4c)"): the extension point for what a removal asks
//! of a page view. `Engine` has the one accessor, [`Engine::removal`]; each call a later step adds goes on [`Removal`], not on `Engine`.
//!
//! A borrow of the [`Engine`], built inline: each method takes the page view's lock once, as `Selection::show_hidden` does, and lets it go.

use super::{Engine, lock};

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
}
