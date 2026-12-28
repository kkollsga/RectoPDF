//! **The one way a person's action comes in, for the host** (step R2.3, C7): [`AppCore::act`], with [`UiAction`] and [`Acted`] restated for UniFFI as
//! `recto-app` has them. What each does is `Inner::act`'s, and no rule of it is here.

use crate::AppCore;
use crate::menus::HostAction;
use crate::saving::CloseChoice;
use recto_app::SidebarRow;
pub use recto_app::core::controls::{Acted, UiAction};

/// What the person did, as the window reports it: which control, and what it knows. Nothing here decides what it does.
#[uniffi::remote(Enum)]
pub enum UiAction {
    /// A menu item, a key, a panel button or the context menu, by its id.
    Menu { id: String },
    /// A sidebar row tapped, or ⌘- or ⌃-clicked (`adding`).
    Row { row: SidebarRow, adding: bool },
    /// A contents row's right-click, Copy Link.
    CopyLink { row: SidebarRow },
    /// The reader's moved into another pane, by the pointer or a scroll, as the page views report it: that pane's tab.
    PaneRead { tab: u32 },
    /// A contents row's chevron, by the row's place in the contents.
    Chevron { first: u32 },
    /// A file to open: the Open panel's, a drop, the Finder's, by its path.
    Open { path: String },
    /// A file the system handed over, with what came after `#` in its link (empty for none).
    OpenAt { path: String, fragment: String },
    /// A `rectopdf:` link the system handed over, as it was sent.
    OpenLink { link: String },
    /// File > Open Recent's file, by its key.
    OpenRecent { key: String },
    /// What's in the Find field now, as it's typed.
    FindTyped { text: String },
    /// ⌘F's opening of Find, from the field's own button.
    FindOpen,
    /// Escape in the Find field, or its close button.
    FindClose,
    /// Return (forward) or ⇧Return in the Find field.
    FindReturn { forward: bool },
    /// A row of Find's list, clicked.
    FindChoose { row: u32 },
    /// Return in the go-to field.
    PageTyped { text: String },
    /// A swipe on the page, as the system reports it.
    Swiped { delta_x: f64 },
    /// Return in the zoom level's field, with the Mac's decimal sign (its first character; `.` if it has none).
    ZoomTyped { text: String, decimal: String },
    /// The sidebar's button beside the window's controls.
    ToggleSidebar,
    /// A row of the palette, run.
    PaletteRun { id: String },
    /// The close prompt's answer, for the tab it asked about.
    CloseAnswered { tab: u32, choice: CloseChoice },
    /// Save As's sheet answered with this path.
    SaveAs { tab: u32, path: String },
    /// A sheet's answer: the feature's kind, the sheet's id and the button's index (`u32::MAX` for none).
    SheetAnswered { kind: String, id: u64, button: u32 },
    /// A switch in Settings.
    SettingChosen { id: String, on: bool },
    /// The mouse came up on a page in this pane after a press: the link the click landed on, if any, is followed. The bridge's own, from `selection_release`.
    LinkClicked { pane: u32 },
    /// The mouse came up with the snapshot tool on: what it took goes to the clipboard. The bridge's own, from `selection_release`.
    SnapshotTaken,
    /// The system's paste asked for a promised type of the offer with this number. The bridge's own, from `clipboard_data`.
    Pasted { serial: u64, uti: String },
    /// The print panel answered with Print, for the tab it was opened for: all the pages or a range from 1, or just the selection's, on paper or, with
    /// `to_file`, to a PDF the system's printing saves or previews.
    Print {
        tab: u32,
        all: bool,
        first: u32,
        last: u32,
        selection_only: bool,
        to_file: bool,
        /// The host's own number for this answer, which the file it makes comes back with.
        serial: u64,
    },
    /// Switches the active sidebar tab between Contents and Pages (Edit Mode M2).
    SidebarTab { pages: bool },
    /// Clicks a sidebar page thumbnail (0-based `page`, optional Shift/⌘ modifiers).
    ThumbClick { page: u32, shift: bool, cmd: bool },
    /// Reports whether the sidebar thumbnail table holds keyboard first-responder focus.
    ThumbFocus { focused: bool },
    /// Forwards a keyboard navigation/delete/escape key from the focused thumbnail strip.
    ThumbKey { key: String, shift: bool },
    /// Drops selected thumbnails onto 0-based gap `gap`, pinned to originating `tab` and `map_version`.
    ThumbDragMove { tab: Option<u32>, map_version: Option<u64>, gap: u32 },
    /// Drops an external PDF file onto 0-based thumbnail gap `gap`.
    ThumbDropPdf { path: String, gap: u32 },
    /// Chooses a context-menu action on 0-based thumbnail `page`.
    ThumbContext { page: u32, id: String },
    /// Clears the person's page clipboard token when `NSPasteboard` ownership changes externally.
    ClearPageClipboard,
    /// In-place text editor interaction (Edit Mode M4).
    TextEdit { op: String, text: String, x: f64, y: f64, flags: u32 },
}

/// What came of an action for the host: what's left for it to do, and whether the action was something to act on (a typed page or zoom that's understood).
#[uniffi::remote(Record)]
pub struct Acted {
    pub host: HostAction,
    pub understood: bool,
}

#[uniffi::export]
impl AppCore {
    /// **Whatever the person did, at any control:** a menu item, a key, a row, the Find, go-to and zoom fields, a sheet's answer, a switch in Settings. Never
    /// waits, and says what's left for the host.
    pub fn act(&self, action: UiAction) -> Acted {
        self.inner.act(action)
    }
}
