//! **A removal's quiesce of renders, from the app** (`docs/design/removal.md`, "Renders and offers (4c)"): one call on a page view.

use super::{Engine, lock};

impl Engine {
    /// **Refuses every page of every tab this page view holds that was asked for before now** (`tiles::removal::raise_floors`), and says how many views
    /// it raised. Takes the page view's lock once, as `show_hidden` does, and lets it go. It doesn't call `after`: nothing is asked for here, and a job
    /// it stopped is still on the drawing thread, which finishes it and plans again. Safe from any thread that holds no lock of the session's.
    pub fn raise_floors_for_removal(&self) -> u32 {
        crate::tiles::removal::raise_floors(&mut lock(&self.shared.reader))
    }
}
