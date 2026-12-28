//! The menu bar and the sidebar's panel, as Rust's lists, with what each item does and when it's enabled. `recto-ffi` converts them into its records, one for one. The host only draws them and says which was chosen. Later phases add to these lists, and what's on them is what exists: no placeholders for what doesn't.

use recto_reader::tiles::Zoom;
use recto_session::record::Spread;
use recto_session::{EditTool, Paper, ViewSettings};

/// One item of a menu. An empty `id` is a line between items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: String,
    pub title: String,
    /// The key that goes with ⌘, or none.
    pub key: String,
    pub with_control: bool,
    pub checked: bool,
    /// Not listed, but its key works: the same action under another key.
    pub hidden: bool,
    /// The standard selector this goes by, such as `copy:`, so it reaches whatever has the focus first, as it does in any Mac app: a text field in an open panel keeps its own ⌘C. Empty for items that are this app's own.
    pub system_action: String,
    /// The item whose submenu this is in, by its id, such as `file.open_recent`. Empty for an item of the menu itself.
    pub parent: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuModel {
    pub title: String,
    pub entries: Vec<MenuEntry>,
}

/// What the host has to do itself, after an item is chosen. Everything else is done by then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAction {
    None,
    ShowOpenPanel,
    ShowAbout,
    ShowSettings,
    Quit,
    CloseWindow,
    /// Save As's sheet, with what `AppCore::save_panel` says.
    ShowSavePanel,
    /// Closing a document with unsaved edits asks first, with what `AppCore::close_prompt` says.
    ConfirmClose,
    /// The system's print panel, with what `AppCore::print_model` says.
    ShowPrintPanel,
    /// ⌘K: the palette's field in the sidebar takes the keyboard. Rust has opened it.
    FocusPalette,
    /// ⌘F: Find's field in the sidebar takes the keyboard, with what's in it selected. Rust has opened it.
    FocusFind,
    /// Go > Go to Page…: the field the page number opens, with what `AppCore::page_field` says.
    ShowGoTo,
}

/// Crop tool action dispatched via [`Action::Crop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CropAction {
    FitContent,
    Portrait,
    Landscape,
    SizeA5,
    SizeA4,
    SizeA3,
    SwapOrientation,
    Reset,
}

/// What an item does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Clears the showing tab's edit history, SPEC decision 25. Its unsaved edits stay.
    ClearEditHistory,
    Host(HostAction),
    Copy {
        anyway: bool,
    },
    SelectAll,
    Zoom(Zoom),
    /// Lays the tab showing out another way.
    SetSpread(Spread),
    /// The panel's Rotate, by quarter turns: every page outside edit mode, the page being read in it.
    Rotate(i32),
    Undo,
    Redo,
    /// Shows the sidebar, or hides it: its button beside the window's controls, and the View menu.
    ToggleSidebar,
    ToggleAgentIcon,
    SetPaper(Paper),
    TogglePanel,
    /// *Check for Updates…*, or *Update to X.Y.Z…* once there's one.
    Update,
    /// ⌘S, the Save icon beside the window's controls, and File > Save.
    Save,
    /// File > Close, ⌘W: the document showing, asking first if it has unsaved edits.
    CloseDocument,
    /// A comparison's panes scroll together, page for page, or each on its own.
    SetSynced(bool),
    /// ⌘K opens the command palette.
    PaletteOpen,
    /// File > Open Recent's file with this key: the one the menu showed, whatever the list has become since.
    OpenRecent(String),
    /// File > Open Recent > Clear Menu.
    ClearRecent,
    /// ⌘F opens Find, ⌘G and ⇧⌘G go to the next hit or the one before.
    FindOpen,
    FindStep(bool),
    /// Edit mode's Done: back to reading.
    LeaveEditMode,
    /// Enter Edit Mode (`⋯` menu).
    EnterEditMode,
    /// Toggle Edit Mode (`⌘E`, Pages menu).
    ToggleEditMode,
    /// Switch active Edit Mode tool (`Pages` vs `Text`, Edit Mode M4).
    EditTool(EditTool),
    /// Paste copied pages (`⌘V`, `paste:` system selector).
    Paste,
    /// Insert a median-size blank page after the active page.
    PageBlank,
    /// Duplicate selected pages.
    PageDuplicate,
    /// Delete selected pages.
    PageDelete,
    /// Move selected pages up (`-1`) or down (`1`).
    PageMoveStep(i32),
    /// Toggle optional central Page Grid overview (`view --grid toggle`, M5).
    TogglePageGrid,
    /// Open image file picker to insert PNG/JPEG as a page (`page insert-image`, M5).
    PageInsertImage,
    /// Open save panel to extract selected page(s) to a new PDF (`page extract`, M5).
    PageExtract,
    /// Crop tool: fit/uncrop, Portrait/Landscape preset, swap orientation, or reset (`page box`, M5).
    Crop(CropAction),
    /// Crop tool: toggle applying crop actions to all pages vs current/selected page(s).
    CropApplyAll,
    /// Insert tool: switch to Text tool and arm click/drag text-box placement on the page.
    InsertTextBox,
    /// Back in the tab being read's trail, or forward: ⌘[ and ⌘].
    Step(bool),
}

fn entry(id: &str, title: &str, key: &str) -> MenuEntry {
    MenuEntry {
        id: id.into(),
        title: title.into(),
        key: key.into(),
        with_control: false,
        checked: false,
        hidden: false,
        system_action: String::new(),
        parent: String::new(),
    }
}

/// The items that go by a standard selector. In the menu bar and the context menu alike.
fn edit_entries() -> Vec<MenuEntry> {
    vec![
        MenuEntry {
            system_action: "copy:".into(),
            ..entry("edit.copy", "Copy", "c")
        },
        entry("edit.copy_link", crate::core::copy_link::TITLE, ""),
        MenuEntry {
            system_action: "selectAll:".into(),
            ..entry("edit.select_all", "Select All", "a")
        },
    ]
}

/// Undo and Redo, by the standard selectors, so a text field with the focus keeps its own. `Z` is ⇧⌘Z.
fn undo_entries() -> Vec<MenuEntry> {
    vec![
        MenuEntry {
            system_action: "undo:".into(),
            ..entry("edit.undo", "Undo", "z")
        },
        MenuEntry {
            system_action: "redo:".into(),
            ..entry("edit.redo", "Redo", "Z")
        },
    ]
}

/// Find, as on any Mac: ⌘F, ⌘G and ⇧⌘G. `G` is ⇧⌘G.
fn find_entries() -> Vec<MenuEntry> {
    vec![
        entry("find.open", "Find…", "f"),
        entry("find.next", "Find Next", "g"),
        entry("find.previous", "Find Previous", "G"),
    ]
}

/// The layouts, the one showing ticked. Owner, 2026-11-07: "In the right click menu you can select side by side layout, with and without header page."
fn layout_entries(shown: Option<Spread>) -> Vec<MenuEntry> {
    Spread::ALL
        .iter()
        .map(|spread| MenuEntry {
            checked: shown == Some(*spread),
            ..entry(&layout_id(*spread), spread.label(), "")
        })
        .collect()
}

/// View > Paper: its own item, which opens the submenu, then each paper, the one showing ticked. The owner's default of 2026-11-08 (PLAN, decisions waiting): paper goes with the view, so it's in View, and the sidebar's panel keeps to tools.
fn paper_entries(shown: Option<Paper>) -> Vec<MenuEntry> {
    let in_paper = |item: MenuEntry| MenuEntry {
        parent: "view.paper".into(),
        ..item
    };
    std::iter::once(entry("view.paper", "Paper", ""))
        .chain(Paper::ALL.iter().map(|paper| {
            in_paper(MenuEntry {
                checked: shown == Some(*paper),
                ..entry(&format!("paper.{}", paper.name()), paper.label(), "")
            })
        }))
        .collect()
}

fn layout_id(spread: Spread) -> String {
    format!("layout.{}", spread.name().replace('-', "_"))
}

/// What a right-click on a page offers: Copy and Select All, Capture, then the layouts, and in a comparison, how its panes scroll, `synced` saying which. The system adds Services and the like itself, as it does to any menu that has a selection to act on. Owner, 2026-11-08: "right click menu can enable separate scroll (default) and synced scroll".
pub fn context_menu(shown: Option<Spread>, comparing: Option<bool>) -> Vec<MenuEntry> {
    let mut entries = edit_entries();
    for item in &mut entries {
        item.key = String::new();
    }
    entries.push(crate::snapshot_menu::capture_entry());
    entries.push(line());
    entries.extend(layout_entries(shown));
    if let Some(synced) = comparing {
        entries.push(line());
        entries.push(MenuEntry {
            checked: !synced,
            ..entry("compare.separate", "Separate Scroll", "")
        });
        entries.push(MenuEntry {
            checked: synced,
            ..entry("compare.synced", "Synced Scroll", "")
        });
    }
    entries
}

/// What decides whether a menu item can be chosen. Asked when a menu opens and on its key, so it's cheap, and nothing's rebuilt as a selection comes and goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enable {
    Always,
    /// With a document open in the pane being read.
    Document,
    /// With something selected there.
    Selection,
    // The app's state decides these, in `AppCore::menu_item_enabled`.
    Update,
    Save,
    Print,
    /// Save As: not for a file its two readers disagree about (the agreement gate), as the copy would be written from a reading that isn't what's shown.
    SaveAs,
    Close,
    /// Clear Menu, with files in Open Recent.
    ClearRecent,
    Undo,
    Redo,
    Back,
    Forward,
    /// Page editing operations requiring an editable open document (including reading-mode Rotate All / Enter Edit Mode).
    EditPages,
    /// Page mutations that are only enabled while Edit Mode is active (`SPEC.md:87`).
    EditModePages,
    /// Deleting selected page(s) in Edit Mode when at least one page remains.
    PageDelete,
    /// Moving selected page(s) up/down in Edit Mode.
    PageMoveUp,
    /// Moving selected page(s) down in Edit Mode.
    PageMoveDown,
    /// Pasting copied page(s) in Edit Mode when the person has a copied page package.
    Paste,
}

/// Each menu item's rule, by its id. **No default** (review C8): an id that isn't listed can't be chosen, and a test holds every id the menus list to having one, so a new item that needs a document can't be enabled without one by being forgotten. The panel's items say their own `enabled`.
pub fn enable_rule(id: &str) -> Option<Enable> {
    if let Some(rule) = crate::snapshot_menu::enable_rule(id) {
        return Some(rule);
    }
    Some(match id {
        "app.about" | "app.settings" | "file.settings" | "app.services" | "app.quit" | "file.open" | "file.close_window" => Enable::Always,
        // A submenu's own item opens it, and does nothing itself.
        "file.open_recent" => Enable::Always,
        // View > Paper's own item opens its submenu, and a paper is always there to choose.
        "view.paper" | "paper.white" | "paper.warm" | "paper.dark" => Enable::Always,
        "view.zoom_in" | "view.zoom_out" | "view.actual_size" | "view.fit" | "view.sidebar" | "view.agent_icon" | "palette.open" => Enable::Always,
        "compare.separate" | "compare.synced" => Enable::Always,
        "edit.copy" | "edit.copy_anyway" | "edit.copy_link" => Enable::Selection,
        "edit.select_all"
        | "edit.clear_history"
        | "go.page"
        | "find.open"
        | "find.next"
        | "find.previous"
        | "layout.single"
        | "layout.two_up"
        | "layout.two_up_cover"
        | "view.page_grid" => Enable::Document,
        "app.update" => Enable::Update,
        "file.save" => Enable::Save,
        "file.print" => Enable::Print,
        "file.save_as" => Enable::SaveAs,
        "file.close" => Enable::Close,
        "recent.clear" => Enable::ClearRecent,
        "edit.undo" => Enable::Undo,
        "edit.redo" => Enable::Redo,
        "edit.paste" => Enable::Paste,
        "go.back" => Enable::Back,
        "go.forward" => Enable::Forward,
        "edit_mode.enter" | "edit_mode.toggle" | "edit_tool.pages" | "edit_tool.text" | "edit_tool.crop" | "edit_tool.insert" | "rotate.left"
        | "rotate.right" => Enable::EditPages,
        "pages.blank"
        | "pages.duplicate"
        | "pages.insert_image"
        | "pages.extract"
        | "insert.text_box"
        | "crop.fit_content"
        | "crop.portrait"
        | "crop.landscape"
        | "crop.size_a5"
        | "crop.size_a4"
        | "crop.size_a3"
        | "crop.swap_orientation"
        | "crop.reset"
        | "crop.apply_all" => Enable::EditModePages,
        "pages.delete" => Enable::PageDelete,
        "pages.move_up" => Enable::PageMoveUp,
        "pages.move_down" => Enable::PageMoveDown,
        // A file in Open Recent, by a key `action` takes.
        recent if recent.starts_with("recent.") && action(recent).is_some() => Enable::Always,
        markup if crate::core::highlight::is_menu_id(markup) => Enable::Selection,
        _ => return None,
    })
}

/// The rules that need nothing but the pane being read. `None` for the ones the app's state decides.
pub fn enabled_by_reading(rule: Enable, has_document: bool, has_selection: bool) -> Option<bool> {
    match rule {
        Enable::Always => Some(true),
        Enable::Document => Some(has_document),
        Enable::Selection => Some(has_selection),
        Enable::Update
        | Enable::Save
        | Enable::Print
        | Enable::SaveAs
        | Enable::Close
        | Enable::ClearRecent
        | Enable::Undo
        | Enable::Redo
        | Enable::Back
        | Enable::Forward
        | Enable::EditPages
        | Enable::EditModePages
        | Enable::PageDelete
        | Enable::PageMoveUp
        | Enable::PageMoveDown
        | Enable::Paste => None,
    }
}

fn line() -> MenuEntry {
    entry("", "", "")
}

/// The whole menu bar, as it stands.
/// A file in Open Recent, as the menu has it: its key, which its item's id carries (`recent.<key>`), and its name.
pub struct RecentItem<'a> {
    pub key: &'a str,
    pub name: &'a str,
}

/// Open Recent's submenu: each file by its name, newest first, then Clear Menu, as on any Mac. Names come from file names, cleaned. Empty, it's Clear Menu alone, greyed out.
fn recent_entries(recent: &[RecentItem]) -> Vec<MenuEntry> {
    let in_recent = |item: MenuEntry| MenuEntry {
        parent: "file.open_recent".into(),
        ..item
    };
    let mut entries: Vec<MenuEntry> = recent
        .iter()
        .map(|item| in_recent(entry(&format!("recent.{}", item.key), &recto_core::clean_line(item.name), "")))
        .collect();
    if !entries.is_empty() {
        entries.push(in_recent(line()));
    }
    entries.push(in_recent(entry("recent.clear", "Clear Menu", "")));
    entries
}

#[cfg(test)]
pub fn menu_bar(view: ViewSettings, shown: Option<Spread>, update_title: &str) -> Vec<MenuModel> {
    menu_bar_with(view, shown, update_title, &[])
}

/// The menu bar, with the names of files opened lately for Open Recent. `view.paper` is the paper showing, which View > Paper ticks.
pub fn menu_bar_with(view: ViewSettings, shown: Option<Spread>, update_title: &str, recent: &[RecentItem]) -> Vec<MenuModel> {
    vec![
        MenuModel {
            title: "RectoPDF".into(),
            entries: vec![
                entry("app.about", "About RectoPDF", ""),
                entry("app.update", update_title, ""),
                line(),
                entry("app.settings", "Settings…", ","),
                line(),
                entry("app.services", "Services", ""),
                line(),
                entry("app.quit", "Quit RectoPDF", "q"),
            ],
        },
        // Owner, 2026-11-07: "The full app settings should be accessible from file -> settings". The app menu keeps its own, as on any Mac, and both say ⌘,.
        // As in any Mac app: ⌘W closes the document showing, which here is a tab, and ⇧⌘W the window. ⌘S saves, and ⇧⌘S is Save As.
        MenuModel {
            title: "File".into(),
            entries: [entry("file.open", "Open…", "o"), entry("file.open_recent", "Open Recent", "")]
                .into_iter()
                .chain(recent_entries(recent))
                .chain([
                    line(),
                    entry("file.close", "Close", "w"),
                    entry("file.save", "Save", "s"),
                    entry("file.save_as", "Save As…", "S"),
                    line(),
                    entry("file.print", "Print…", "p"),
                    line(),
                    entry("file.settings", "Settings…", ","),
                    line(),
                    entry("file.close_window", "Close Window", "W"),
                ])
                .collect(),
        },
        MenuModel {
            title: "Edit".into(),
            entries: undo_entries()
                .into_iter()
                .chain([line()])
                .chain(edit_entries())
                .chain([MenuEntry {
                    system_action: "paste:".into(),
                    ..entry("edit.paste", "Paste", "v")
                }])
                .chain([line()])
                .chain(find_entries())
                .chain([line(), entry("edit.clear_history", "Clear Edit History", "")])
                .collect(),
        },
        MenuModel {
            title: "Pages".into(),
            entries: vec![
                entry("edit_mode.toggle", "Edit PDF", "e"),
                entry("edit_tool.pages", "Edit Pages", ""),
                entry("edit_tool.text", "Edit Text", ""),
                entry("edit_tool.crop", "Crop Pages", ""),
                entry("edit_tool.insert", "Insert", ""),
                line(),
                entry("pages.blank", "Insert Blank Page", "N"),
                entry("pages.insert_image", "Insert Image…", ""),
                entry("pages.duplicate", "Duplicate Pages", "d"),
                entry("pages.extract", "Extract Pages…", ""),
                entry("pages.delete", "Delete Pages", ""),
                line(),
                entry("pages.move_up", "Move Up", ""),
                entry("pages.move_down", "Move Down", ""),
                line(),
                entry("rotate.left", "Rotate Left", ""),
                entry("rotate.right", "Rotate Right", ""),
            ],
        },
        MenuModel {
            title: "View".into(),
            entries: vec![
                entry("view.zoom_in", "Zoom In", "+"),
                MenuEntry {
                    hidden: true,
                    ..entry("view.zoom_in", "Zoom In", "=")
                },
                entry("view.zoom_out", "Zoom Out", "-"),
                entry("view.actual_size", "Actual Size", "0"),
                entry("view.fit", "Fit", "9"),
                line(),
                // ⌃⌘S, as on any Mac app with a sidebar. The title says what choosing it does.
                MenuEntry {
                    with_control: true,
                    ..entry("view.sidebar", if view.sidebar_hidden { "Show Sidebar" } else { "Hide Sidebar" }, "s")
                },
                MenuEntry {
                    checked: view.page_grid,
                    ..entry("view.page_grid", "Page Grid", "")
                },
                line(),
            ]
            .into_iter()
            .chain(paper_entries(view.paper))
            .chain([line()])
            .chain(layout_entries(shown))
            .chain([
                line(),
                MenuEntry {
                    checked: !view.agent_icon_hidden,
                    ..entry("view.agent_icon", "Show Agent Icon", "")
                },
                line(),
                // SPEC §4: "⌘K finds any command."
                entry("palette.open", "Command Palette…", "k"),
            ])
            .collect(),
        },
        // As in Safari and Preview: ⌘[ and ⌘] go back and forward through jumps, a link, a contents entry or a page typed in.
        MenuModel {
            title: "Go".into(),
            entries: vec![
                entry("go.back", "Back", "["),
                entry("go.forward", "Forward", "]"),
                line(),
                entry("go.page", "Go to Page…", ""),
            ],
        },
    ]
}

/// The zoom level in the top left, and what clicking it offers. Owner, 2026-11-07: "lets show the zoom level in upper left and clicking the zoom value enables you to type in zoom level or reset".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoomLabel {
    /// As it's shown: `125%`.
    pub text: String,
    /// What's put in the field to type over: the number alone.
    pub editing_text: String,
    pub tooltip: String,
    /// The button beside the field, which goes back to the fitted width.
    pub reset_title: String,
}

/// The zoom level's words, from the magnification and the page's fit.
pub fn zoom_label(magnification: f64, fit: f64) -> ZoomLabel {
    let percent = recto_reader::tiles::zoom_percent(magnification, fit).round().clamp(1.0, 100_000.0);
    ZoomLabel {
        text: format!("{percent:.0}%"),
        editing_text: format!("{percent:.0}"),
        tooltip: "Zoom. Click to type a level, or to fit the page again".into(),
        reset_title: "Fit".into(),
    }
}

/// Rust-decided presentation styles for [`PanelSection`]; Swift draws each style without branching on command IDs.
pub mod panel_style {
    pub const LEADING_ACTION: &str = "leading_action";
    pub const TRAILING_ACTION: &str = "trailing_action";
    pub const PRIMARY: &str = "primary";
    pub const SEGMENTS: &str = "segments";
    pub const ACTION_STRIP: &str = "action_strip";
    pub const SECONDARY_STRIP: &str = "secondary_strip";
    pub const TEXT_FORMAT: &str = "text_format";
    pub const ROTATION: &str = "rotation";
    pub const UTILITY_TOGGLE: &str = "utility_toggle";
}

/// What's in the sidebar's panel, for now: one tab's worth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelItem {
    pub id: String,
    pub title: String,
    pub selected: bool,
    /// Greyed out when it can't do anything now.
    pub enabled: bool,
    /// SF Symbol name decided by Rust (empty for text-only controls).
    pub symbol: String,
    /// Full tooltip and accessibility label decided by Rust.
    pub help: String,
    /// Visual destructive hint (e.g. turns red on hover/press).
    pub destructive: bool,
    /// Compact label chosen by Rust when the sidebar is narrow (`width < PanelModel::compact_width`).
    pub compact_title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelSection {
    pub title: String,
    pub compact_title: String,
    pub items: Vec<PanelItem>,
    pub style: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelModel {
    pub open: bool,
    pub button_tooltip: String,
    /// Sidebar width threshold (pt) below which Swift uses Rust's `compact_title` (zero layout heuristics in Swift).
    pub compact_width: f32,
    pub sections: Vec<PanelSection>,
}

/// The panel: tools. Owner, 2026-11-07: "The sidebar menu is more for tools, like edit mode etc." Paper is in View > Paper, by the owner's default of 2026-11-08. So Rotate is here: every page together outside edit mode, and the page being read in it. **In edit mode the panel is open on its tools** (SPEC §4: "The panel changes to the edit tools when you enter … and Done returns to reading"), with Done first, whatever the panel button last did: the mode's state is what's drawn.
pub fn panel(open: bool, edit_mode: bool, can_rotate: bool, can_delete: bool) -> PanelModel {
    panel_with_tool_and_scope(open, edit_mode, EditTool::Pages, can_rotate, can_delete, false)
}

/// Like [`panel`], showing the active Edit Mode tool switch (`Pages` | `Text`) when Edit Mode is active (M4).
pub fn panel_with_tool(open: bool, edit_mode: bool, edit_tool: EditTool, can_rotate: bool, can_delete: bool) -> PanelModel {
    panel_with_tool_and_scope(open, edit_mode, edit_tool, can_rotate, can_delete, false)
}

/// M5 extra state for the sidebar tool card (Page Grid toggle + Crop tool clipped-content highlight, scope & paste availability).
#[derive(Clone, Copy, Debug, Default)]
pub struct PanelExtras {
    pub page_grid: bool,
    pub has_clipped_content: bool,
    pub crop_apply_all: bool,
    pub crop_is_landscape: bool,
    pub crop_active_paper: Option<recto_core::page_box::IsoPaperSize>,
    pub can_paste: bool,
}

/// Complete window panel composer (moved out of `recto-ffi`), combining Edit/Reading tools, Snapshot, and selection-aware rotation scope.
pub fn window_panel(
    open: bool,
    edit_mode: bool,
    edit_tool: EditTool,
    can_rotate: bool,
    can_delete: bool,
    multi_selected: bool,
    snapshot_on: bool,
) -> PanelModel {
    window_panel_with_extras(
        open,
        edit_mode,
        edit_tool,
        can_rotate,
        can_delete,
        multi_selected,
        snapshot_on,
        PanelExtras::default(),
    )
}

/// Complete window panel composer including M5 Page Grid & Crop tool status.
#[allow(clippy::too_many_arguments)]
pub fn window_panel_with_extras(
    open: bool,
    edit_mode: bool,
    edit_tool: EditTool,
    can_rotate: bool,
    can_delete: bool,
    multi_selected: bool,
    snapshot_on: bool,
    extras: PanelExtras,
) -> PanelModel {
    let mut panel = panel_with_extras(open, edit_mode, edit_tool, can_rotate, can_delete, multi_selected, extras);
    crate::snapshot_menu::add_to_panel(&mut panel, snapshot_on, edit_mode);
    panel
}

/// Builds the compact rounded tool card model (Astra 2026-12-28 sidebar menu redesign).
pub fn panel_with_tool_and_scope(open: bool, edit_mode: bool, edit_tool: EditTool, can_rotate: bool, can_delete: bool, multi_selected: bool) -> PanelModel {
    panel_with_extras(open, edit_mode, edit_tool, can_rotate, can_delete, multi_selected, PanelExtras::default())
}

#[allow(clippy::too_many_arguments)]
fn panel_item(id: &str, title: &str, compact_title: &str, symbol: &str, help: &str, selected: bool, enabled: bool, destructive: bool) -> PanelItem {
    PanelItem {
        id: id.into(),
        title: title.into(),
        compact_title: compact_title.into(),
        selected,
        enabled,
        symbol: symbol.into(),
        help: help.into(),
        destructive,
    }
}

fn crop_tool_sections(can_rotate: bool, extras: PanelExtras) -> [PanelSection; 2] {
    use recto_core::page_box::IsoPaperSize;
    let (fit_title, fit_compact) = if extras.has_clipped_content { ("Uncrop", "Uncrop") } else { ("Fit", "Fit") };
    [
        PanelSection {
            title: "Crop".into(),
            compact_title: "Crop".into(),
            items: vec![
                panel_item(
                    "crop.fit_content",
                    fit_title,
                    fit_compact,
                    "viewfinder",
                    "Fit or uncrop page box to actual content bounds",
                    extras.has_clipped_content,
                    can_rotate,
                    false,
                ),
                panel_item(
                    "crop.portrait",
                    "Portrait",
                    "Port.",
                    "rectangle.portrait",
                    "Crop or expand to Portrait (default orientation)",
                    !extras.crop_is_landscape,
                    can_rotate,
                    false,
                ),
                panel_item(
                    "crop.landscape",
                    "Landscape",
                    "Land.",
                    "rectangle",
                    "Crop or expand to Landscape orientation",
                    extras.crop_is_landscape,
                    can_rotate,
                    false,
                ),
                panel_item(
                    "crop.reset",
                    "Reset",
                    "Reset",
                    "arrow.uturn.backward",
                    "Reset page crop box to original document bounds",
                    false,
                    can_rotate,
                    false,
                ),
            ],
            style: panel_style::ACTION_STRIP.into(),
        },
        PanelSection {
            title: "Sizes".into(),
            compact_title: "Sizes".into(),
            items: vec![
                panel_item(
                    "crop.size_a5",
                    "A5",
                    "A5",
                    "",
                    "Crop or expand to ISO A5 (148 × 210 mm)",
                    extras.crop_active_paper == Some(IsoPaperSize::A5),
                    can_rotate,
                    false,
                ),
                panel_item(
                    "crop.size_a4",
                    "A4",
                    "A4",
                    "",
                    "Crop or expand to ISO A4 (210 × 297 mm)",
                    extras.crop_active_paper == Some(IsoPaperSize::A4),
                    can_rotate,
                    false,
                ),
                panel_item(
                    "crop.size_a3",
                    "A3",
                    "A3",
                    "",
                    "Crop or expand to ISO A3 (297 × 420 mm)",
                    extras.crop_active_paper == Some(IsoPaperSize::A3),
                    can_rotate,
                    false,
                ),
                panel_item(
                    "crop.apply_all",
                    "All",
                    "All",
                    if extras.crop_apply_all { "checkmark.square.fill" } else { "square" },
                    "Apply crop, paper size, or orientation preset to every page in the document",
                    extras.crop_apply_all,
                    can_rotate,
                    false,
                ),
            ],
            style: panel_style::SECONDARY_STRIP.into(),
        },
    ]
}

fn pages_tool_section(can_rotate: bool, can_delete: bool, extras: PanelExtras) -> PanelSection {
    PanelSection {
        title: "Pages".into(),
        compact_title: "Pages".into(),
        items: vec![
            panel_item(
                "pages.duplicate",
                "Duplicate",
                "Copy",
                "doc.on.doc",
                "Duplicate selected pages",
                false,
                can_rotate,
                false,
            ),
            panel_item("pages.delete", "Delete", "Delete", "trash", "Delete selected pages", false, can_delete, true),
            panel_item(
                "pages.extract",
                "Extract…",
                "Split",
                "rectangle.portrait.and.arrow.right",
                "Extract selected pages to a new PDF",
                false,
                can_rotate,
                false,
            ),
            panel_item(
                "view.page_grid",
                "Grid",
                "Grid",
                "square.grid.2x2",
                "Toggle overview page grid",
                extras.page_grid,
                can_rotate,
                false,
            ),
        ],
        style: panel_style::ACTION_STRIP.into(),
    }
}

fn insert_tool_section(can_rotate: bool, extras: PanelExtras) -> PanelSection {
    PanelSection {
        title: "Insert".into(),
        compact_title: "Insert".into(),
        items: vec![
            panel_item(
                "insert.text_box",
                "Text Box",
                "Text",
                "textbox",
                "Add a new text box on this page",
                false,
                can_rotate,
                false,
            ),
            panel_item(
                "pages.blank",
                "Blank",
                "Blank",
                "doc.badge.plus",
                "Insert a blank page after the active page",
                false,
                can_rotate,
                false,
            ),
            panel_item(
                "pages.insert_image",
                "Image…",
                "Image",
                "photo.badge.plus",
                "Insert a PNG or JPEG image as a page",
                false,
                can_rotate,
                false,
            ),
            panel_item(
                "edit.paste",
                "Paste",
                "Paste",
                "doc.on.clipboard",
                "Paste copied page(s) after the active page",
                false,
                can_rotate && extras.can_paste,
                false,
            ),
        ],
        style: panel_style::ACTION_STRIP.into(),
    }
}

fn edit_mode_sections(edit_tool: EditTool, can_rotate: bool, can_delete: bool, extras: PanelExtras) -> Vec<PanelSection> {
    let mut sections = vec![PanelSection {
        title: "Editing".into(),
        compact_title: "Editing".into(),
        items: vec![panel_item(
            "edit_mode.done",
            "Done Editing",
            "Done",
            "xmark",
            "Close Edit Mode and return to reading",
            false,
            true,
            false,
        )],
        style: panel_style::PRIMARY.into(),
    }];
    let (guidance, compact_guidance) = match edit_tool {
        EditTool::Pages => ("Drag pages to reorder", "Drag to reorder"),
        EditTool::Text => ("Click text on page to edit", "Click text to edit"),
        EditTool::Crop if extras.has_clipped_content => ("Content clipped outside page box", "Content clipped"),
        EditTool::Crop => ("Drag handles to crop or shift", "Drag to crop/shift"),
        EditTool::Insert => ("Insert text box, page, or image", "Insert into PDF"),
    };
    sections.push(PanelSection {
        title: guidance.into(),
        compact_title: compact_guidance.into(),
        items: vec![
            panel_item(
                "edit_tool.pages",
                "Pages",
                "Pages",
                "rectangle.stack",
                "Pages — organize, duplicate, delete, extract",
                edit_tool == EditTool::Pages,
                can_rotate,
                false,
            ),
            panel_item(
                "edit_tool.text",
                "Text",
                "Text",
                "textformat",
                "Text — edit text, font, size, and color",
                edit_tool == EditTool::Text,
                can_rotate,
                false,
            ),
            panel_item(
                "edit_tool.crop",
                "Crop",
                "Crop",
                "crop",
                "Crop — live crop, uncrop, portrait/landscape",
                edit_tool == EditTool::Crop,
                can_rotate,
                false,
            ),
            panel_item(
                "edit_tool.insert",
                "Insert",
                "Insert",
                "plus.square",
                "Insert — text box, blank page, image, paste",
                edit_tool == EditTool::Insert,
                can_rotate,
                false,
            ),
        ],
        style: panel_style::SEGMENTS.into(),
    });
    match edit_tool {
        EditTool::Pages => sections.push(pages_tool_section(can_rotate, can_delete, extras)),
        EditTool::Text => sections.push(PanelSection {
            title: "Text format".into(),
            compact_title: "Text".into(),
            items: Vec::new(),
            style: panel_style::TEXT_FORMAT.into(),
        }),
        EditTool::Crop => sections.extend(crop_tool_sections(can_rotate, extras)),
        EditTool::Insert => sections.push(insert_tool_section(can_rotate, extras)),
    }
    sections
}

fn panel_with_extras(
    open: bool,
    edit_mode: bool,
    edit_tool: EditTool,
    can_rotate: bool,
    can_delete: bool,
    multi_selected: bool,
    extras: PanelExtras,
) -> PanelModel {
    let open = open || edit_mode;
    let mut sections = if edit_mode {
        edit_mode_sections(edit_tool, can_rotate, can_delete, extras)
    } else if open {
        vec![
            PanelSection {
                title: "Tools".into(),
                compact_title: "Tools".into(),
                items: vec![panel_item(
                    "panel.toggle",
                    "Close Tools",
                    "Close Tools",
                    "xmark",
                    "Close Tools",
                    false,
                    true,
                    false,
                )],
                style: panel_style::PRIMARY.into(),
            },
            PanelSection {
                title: "Editing".into(),
                compact_title: "Editing".into(),
                items: vec![panel_item(
                    "edit_mode.enter",
                    "Edit PDF",
                    "Edit",
                    "square.and.pencil",
                    "Edit PDF (⌘E)",
                    false,
                    can_rotate,
                    false,
                )],
                style: panel_style::TRAILING_ACTION.into(),
            },
        ]
    } else {
        Vec::new()
    };
    if open {
        let (scope, compact_scope, left_help, right_help) = if !edit_mode {
            ("Rotate all pages", "Rotate all", "Rotate all pages left", "Rotate all pages right")
        } else if multi_selected {
            ("Rotate selection", "Rotate", "Rotate selected pages left", "Rotate selected pages right")
        } else {
            ("Rotate this page", "Rotate", "Rotate this page left", "Rotate this page right")
        };
        sections.push(PanelSection {
            title: scope.into(),
            compact_title: compact_scope.into(),
            items: vec![
                panel_item("rotate.left", "Rotate left", "Left", "rotate.left", left_help, false, can_rotate, false),
                panel_item("rotate.right", "Rotate right", "Right", "rotate.right", right_help, false, can_rotate, false),
            ],
            style: panel_style::ROTATION.into(),
        });
    }
    PanelModel {
        open,
        button_tooltip: "Tools".into(),
        compact_width: 236.0,
        sections,
    }
}

/// What an id does. Ids from the host, and only these do anything.
pub fn action(id: &str) -> Option<Action> {
    Some(match id {
        "app.about" => Action::Host(HostAction::ShowAbout),
        "app.settings" | "file.settings" => Action::Host(HostAction::ShowSettings),
        "app.update" => Action::Update,
        // The system fills this one.
        "app.services" => Action::Host(HostAction::None),
        "edit.copy" => Action::Copy { anyway: false },
        "edit.copy_anyway" => Action::Copy { anyway: true },
        "edit.select_all" => Action::SelectAll,
        // Its row sends the person's `recto link` ([`crate::core::copy_link`]); nothing here is left for the host.
        "edit.copy_link" => Action::Host(HostAction::None),
        "edit.clear_history" => Action::ClearEditHistory,
        "app.quit" => Action::Host(HostAction::Quit),
        "file.open" => Action::Host(HostAction::ShowOpenPanel),
        "file.close_window" => Action::Host(HostAction::CloseWindow),
        "file.print" => Action::Host(HostAction::ShowPrintPanel),
        "file.save" | "save.button" => Action::Save,
        "file.save_as" => Action::Host(HostAction::ShowSavePanel),
        "file.close" => Action::CloseDocument,
        "view.zoom_in" => Action::Zoom(Zoom::In),
        "view.zoom_out" => Action::Zoom(Zoom::Out),
        "view.actual_size" => Action::Zoom(Zoom::Actual),
        "view.fit" => Action::Zoom(Zoom::Fit),
        "view.sidebar" => Action::ToggleSidebar,
        "layout.single" => Action::SetSpread(Spread::Single),
        "rotate.left" => Action::Rotate(-1),
        "rotate.right" => Action::Rotate(1),
        "edit.undo" => Action::Undo,
        "edit.redo" => Action::Redo,
        "edit.paste" => Action::Paste,
        "layout.two_up" => Action::SetSpread(Spread::TwoUp),
        "layout.two_up_cover" => Action::SetSpread(Spread::TwoUpCover),
        "view.agent_icon" => Action::ToggleAgentIcon,
        "panel.toggle" => Action::TogglePanel,
        "paper.white" => Action::SetPaper(Paper::White),
        "paper.warm" => Action::SetPaper(Paper::Warm),
        "paper.dark" => Action::SetPaper(Paper::Dark),
        "file.open_recent" | "view.paper" => Action::Host(HostAction::None),
        "recent.clear" => Action::ClearRecent,
        recent if recent.starts_with("recent.") => {
            let key = &recent["recent.".len()..];
            if key.len() != 16 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            Action::OpenRecent(key.to_string())
        }
        "go.back" => Action::Step(true),
        "go.forward" => Action::Step(false),
        "go.page" => Action::Host(HostAction::ShowGoTo),
        "compare.separate" => Action::SetSynced(false),
        "compare.synced" => Action::SetSynced(true),
        "palette.open" => Action::PaletteOpen,
        "edit_mode.done" => Action::LeaveEditMode,
        "edit_mode.enter" => Action::EnterEditMode,
        "edit_mode.toggle" => Action::ToggleEditMode,
        "edit_tool.pages" => Action::EditTool(EditTool::Pages),
        "edit_tool.text" => Action::EditTool(EditTool::Text),
        "edit_tool.crop" => Action::EditTool(EditTool::Crop),
        "edit_tool.insert" => Action::EditTool(EditTool::Insert),
        "insert.text_box" => Action::InsertTextBox,
        "pages.blank" => Action::PageBlank,
        "pages.insert_image" => Action::PageInsertImage,
        "pages.duplicate" => Action::PageDuplicate,
        "pages.extract" => Action::PageExtract,
        "pages.delete" => Action::PageDelete,
        "pages.move_up" => Action::PageMoveStep(-1),
        "pages.move_down" => Action::PageMoveStep(1),
        "view.page_grid" => Action::TogglePageGrid,
        "crop.fit_content" => Action::Crop(CropAction::FitContent),
        "crop.portrait" => Action::Crop(CropAction::Portrait),
        "crop.landscape" => Action::Crop(CropAction::Landscape),
        "crop.size_a5" => Action::Crop(CropAction::SizeA5),
        "crop.size_a4" => Action::Crop(CropAction::SizeA4),
        "crop.size_a3" => Action::Crop(CropAction::SizeA3),
        "crop.swap_orientation" => Action::Crop(CropAction::SwapOrientation),
        "crop.reset" => Action::Crop(CropAction::Reset),
        "crop.apply_all" => Action::CropApplyAll,
        "find.open" => Action::FindOpen,
        "find.next" => Action::FindStep(true),
        "find.previous" => Action::FindStep(false),
        _ => return None,
    })
}

/// [`plain_key`] with a Capture waiting, whose end Escape is: the snapshot tool is asked first, the window's own keys after.
pub fn plain_key_with(characters: &str, capture_waiting: bool) -> Option<&'static str> {
    crate::snapshot_menu::plain_key(characters, capture_waiting).or_else(|| plain_key(characters))
}

/// The id a key does with no ⌘ held, when no text field has it. Owner, 2026-11-07: "enable + - and command - scroll for zooming".
pub fn plain_key(characters: &str) -> Option<&'static str> {
    match characters {
        "+" | "=" => Some("view.zoom_in"),
        "-" => Some("view.zoom_out"),
        _ => None,
    }
}

/// What `view --zoom` takes.
pub fn zoom_from_word(word: &str) -> Option<Zoom> {
    match word {
        "in" => Some(Zoom::In),
        "out" => Some(Zoom::Out),
        "fit" => Some(Zoom::Fit),
        "actual" => Some(Zoom::Actual),
        level if level.trim_end().ends_with('%') => recto_reader::tiles::typed_zoom(level, '.'),
        number => number.parse::<f64>().ok().filter(|value| value.is_finite()).map(Zoom::To),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rules the pane being read decides, as `AppCore::menu_item_enabled` asks them. False for an id with no rule.
    fn enabled(id: &str, has_document: bool, has_selection: bool) -> bool {
        enable_rule(id)
            .and_then(|rule| enabled_by_reading(rule, has_document, has_selection))
            .unwrap_or(false)
    }

    /// Failure (review C8): a menu item has no rule of its own, so it falls to a default and is enabled with nothing open. Every id in the menu bar, Open Recent, the Tools menu and the right-click menu has a rule, and an id nobody listed can't be chosen.
    #[test]
    fn every_menu_id_has_an_enable_rule() {
        let recent = [RecentItem {
            key: "0123456789abcdef",
            name: "a.pdf",
        }];
        let mut ids: Vec<String> = Vec::new();
        for view in [
            ViewSettings::default(),
            ViewSettings {
                sidebar_hidden: true,
                agent_icon_hidden: true,
                ..ViewSettings::default()
            },
        ] {
            for spread in [None, Some(Spread::TwoUp)] {
                let mut bar = menu_bar_with(view, spread, "Check for Updates…", &recent);
                bar.push(crate::snapshot_menu::tools_menu(false));
                ids.extend(bar.into_iter().flat_map(|menu| menu.entries).map(|item| item.id));
                for comparing in [None, Some(false), Some(true)] {
                    ids.extend(context_menu(spread, comparing).into_iter().map(|item| item.id));
                }
            }
        }
        ids.retain(|id| !id.is_empty());
        assert!(ids.len() > 40, "the menus were all looked at: {ids:?}");
        for id in &ids {
            assert!(enable_rule(id).is_some(), "{id} has no enable rule");
        }
        for unknown in ["anything else", "recent.nothex", "layout.", ""] {
            assert_eq!(enable_rule(unknown), None, "{unknown}");
        }
        assert!(!enabled("anything else", true, true), "an unlisted id can't be chosen");
    }

    /// Failure: edit mode is on and the panel doesn't show it, or shows no way back to reading (SPEC §4: "Done returns to reading"); or Find's keys aren't the Mac's.
    #[test]
    fn edit_mode_opens_the_panel_on_its_tools_and_find_has_the_macs_keys() {
        let editing = panel(false, true, true, true);
        assert!(editing.open, "open in edit mode, whatever the button last did");
        assert_eq!(editing.sections[0].items[0].id, "edit_mode.done");
        assert_eq!(action("edit_mode.done"), Some(Action::LeaveEditMode));
        assert!(!panel(false, false, true, true).open);
        // Single-page / Select-All docs disable panel Delete even when can_rotate is true (Astra M2 Round 3).
        let no_del = panel(false, true, true, false);
        let pages_sec = no_del.sections.iter().find(|s| s.title == "Pages").unwrap();
        assert!(
            !pages_sec.items.iter().find(|i| i.id == "pages.delete").unwrap().enabled,
            "panel Delete must reflect can_delete"
        );
        let edit = menu_bar(ViewSettings::default(), None, "Check for Updates…")
            .into_iter()
            .find(|menu| menu.title == "Edit")
            .unwrap();
        let key = |id: &str| edit.entries.iter().find(|item| item.id == id).map(|item| item.key.clone()).unwrap();
        assert_eq!(
            (key("find.open"), key("find.next"), key("find.previous")),
            ("f".to_string(), "g".to_string(), "G".to_string())
        );

        // Compact tool card contract (owner, 2026-12-28): upper-left `×`, icon tools header (Pages/Text/Crop/Insert), unique IDs.
        let read = window_panel(true, false, EditTool::Pages, true, true, false, true);
        let read_styles: Vec<&str> = read.sections.iter().map(|s| s.style.as_str()).collect();
        assert_eq!(
            read_styles,
            vec![
                panel_style::PRIMARY,
                panel_style::LEADING_ACTION,
                panel_style::TRAILING_ACTION,
                panel_style::ROTATION,
            ]
        );
        assert_eq!(read.sections[0].items[0].id, "panel.toggle");
        assert_eq!(read.sections[0].items[0].symbol, "xmark");
        assert_eq!(read.sections[1].items[0].symbol, "camera.fill");
        assert_eq!(read.sections[3].title, "Rotate all pages");

        let edit_pages = window_panel(false, true, EditTool::Pages, true, true, true, false);
        let edit_pages_styles: Vec<&str> = edit_pages.sections.iter().map(|s| s.style.as_str()).collect();
        assert_eq!(
            edit_pages_styles,
            vec![
                panel_style::PRIMARY,
                panel_style::UTILITY_TOGGLE,
                panel_style::SEGMENTS,
                panel_style::ACTION_STRIP,
                panel_style::ROTATION,
            ]
        );
        assert_eq!(edit_pages.sections[0].items[0].symbol, "xmark");
        assert_eq!(edit_pages.sections[2].items.len(), 4);
        assert!(edit_pages.sections[2].items.iter().all(|i| !i.symbol.is_empty()));
        assert!(edit_pages.sections[3].items[1].destructive);
        assert_eq!(edit_pages.sections[4].title, "Rotate selection");

        let edit_text = window_panel(false, true, EditTool::Text, true, true, true, false);
        let edit_styles: Vec<&str> = edit_text.sections.iter().map(|s| s.style.as_str()).collect();
        assert_eq!(
            edit_styles,
            vec![
                panel_style::PRIMARY,
                panel_style::UTILITY_TOGGLE,
                panel_style::SEGMENTS,
                panel_style::TEXT_FORMAT,
                panel_style::ROTATION,
            ]
        );
        assert!(
            !edit_text.sections.iter().flat_map(|s| &s.items).any(|i| i.id.starts_with("pages.")),
            "Text tool must hide all Pages actions (owner, 2026-12-28)"
        );
        assert_eq!(edit_text.sections[1].items[0].symbol, "camera");
        assert_eq!(edit_text.sections[2].title, "Click text on page to edit");
        assert!(edit_text.sections[2].items[1].selected && !edit_text.sections[2].items[0].selected);
        assert_eq!(edit_text.sections[4].title, "Rotate selection");

        let edit_insert = window_panel(false, true, EditTool::Insert, true, true, false, false);
        let insert_ids: Vec<&str> = edit_insert.sections[3].items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(insert_ids, vec!["insert.text_box", "pages.blank", "pages.insert_image", "edit.paste"]);

        let edit_crop = window_panel(false, true, EditTool::Crop, true, true, false, false);
        let crop_ids: Vec<&str> = edit_crop.sections[3].items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(crop_ids, vec!["crop.fit_content", "crop.portrait", "crop.landscape", "crop.reset"]);

        let ids: Vec<&str> = edit_text.sections.iter().flat_map(|s| &s.items).map(|i| i.id.as_str()).collect();
        let uniq: std::collections::HashSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), uniq.len(), "every panel item id is unique");
        assert!(edit_text.sections.iter().flat_map(|s| &s.items).all(|i| !i.help.is_empty()));
        assert!(!enabled("find.open", false, false), "nothing to find in with nothing open");
    }

    /// Failure: something in the menu bar or the panel does nothing when chosen, as an item with an id nobody handles would, or a list shows what doesn't exist.
    #[test]
    fn everything_listed_does_something() {
        for view in [
            ViewSettings::default(),
            ViewSettings {
                sidebar_hidden: true,
                agent_icon_hidden: true,
                ..ViewSettings::default()
            },
        ] {
            for menu in menu_bar(view, None, "Check for Updates…") {
                assert!(!menu.title.is_empty());
                for item in menu.entries {
                    assert!(item.id.is_empty() || action(&item.id).is_some(), "{}", item.id);
                }
            }
        }
        for section in panel(true, false, true, true).sections {
            for item in section.items {
                assert!(action(&item.id).is_some(), "{}", item.id);
            }
        }
        assert_eq!(action("anything else"), None);
    }

    /// Failure: there's no Print… with ⌘P in File, as on any Mac app, or it can be chosen with nothing open.
    #[test]
    fn file_has_print() {
        let file = menu_bar(ViewSettings::default(), None, "")
            .into_iter()
            .find(|menu| menu.title == "File")
            .unwrap()
            .entries;
        let print = file.iter().find(|item| item.id == "file.print").expect("Print… in File");
        assert_eq!((print.title.as_str(), print.key.as_str()), ("Print…", "p"));
        assert_eq!(action("file.print"), Some(Action::Host(HostAction::ShowPrintPanel)));
        assert_eq!(
            enable_rule("file.print"),
            Some(Enable::Print),
            "the app decides, from what's showing and whether a print's under way"
        );
    }

    /// Failure: Copy can be chosen with nothing selected, or Select All with nothing open, or a menu item that has nothing to do with selection goes grey with it. And Copy goes by the app's own action, so it takes ⌘C from a text field that has the focus.
    #[test]
    fn copy_and_select_all_are_enabled_as_on_any_mac_app() {
        assert!(!enabled("edit.copy", true, false));
        assert!(enabled("edit.copy", true, true));
        assert!(
            !enabled("edit.copy_link", true, false) && enabled("edit.copy_link", true, true),
            "Copy Link goes with a selection"
        );
        assert!(!enabled("edit.select_all", false, false));
        assert!(enabled("edit.select_all", true, false));
        assert!(enabled("view.zoom_in", false, false));
        let edit = menu_bar(ViewSettings::default(), None, "Check for Updates…")
            .into_iter()
            .find(|menu| menu.title == "Edit")
            .unwrap();
        let copy = edit.entries.iter().find(|item| item.id == "edit.copy").unwrap();
        assert_eq!((copy.key.as_str(), copy.system_action.as_str()), ("c", "copy:"));
        let all = edit.entries.iter().find(|item| item.id == "edit.select_all").unwrap();
        assert_eq!((all.key.as_str(), all.system_action.as_str()), ("a", "selectAll:"));
        assert!(
            context_menu(None, Some(false))
                .iter()
                .all(|item| item.key.is_empty() && (item.id.is_empty() || action(&item.id).is_some() || crate::snapshot_menu::enable_rule(&item.id).is_some())),
            "no keys shown in a context menu"
        );
    }

    /// Failure: the toggle doesn't say which way it is, or the paper showing isn't ticked in View > Paper, or the panel has anything in it at rest, or still offers paper, which is View's now (the owner's default of 2026-11-08).
    #[test]
    fn the_lists_say_how_things_stand() {
        let checked = |view, id: &str| {
            menu_bar(view, None, "Check for Updates…")
                .into_iter()
                .flat_map(|menu| menu.entries)
                .find(|item| item.id == id)
                .unwrap()
                .checked
        };
        assert!(checked(ViewSettings::default(), "view.agent_icon"));
        assert!(!checked(
            ViewSettings {
                agent_icon_hidden: true,
                ..ViewSettings::default()
            },
            "view.agent_icon"
        ));
        assert!(panel(false, false, true, true).sections.is_empty(), "only the button at rest");
        let open = panel(true, false, true, true);
        assert!(
            open.sections
                .iter()
                .flat_map(|section| &section.items)
                .all(|item| !item.id.starts_with("paper.")),
            "the panel keeps to tools"
        );
        let view = menu_bar(
            ViewSettings {
                paper: Some(Paper::Warm),
                ..ViewSettings::default()
            },
            None,
            "",
        )
        .into_iter()
        .find(|menu| menu.title == "View")
        .unwrap();
        let paper: Vec<(&str, bool, &str)> = view
            .entries
            .iter()
            .filter(|item| item.id.starts_with("paper."))
            .map(|item| (item.id.as_str(), item.checked, item.parent.as_str()))
            .collect();
        assert_eq!(
            paper,
            [
                ("paper.white", false, "view.paper"),
                ("paper.warm", true, "view.paper"),
                ("paper.dark", false, "view.paper")
            ],
            "in View > Paper, the one showing ticked"
        );
        assert!(
            view.entries
                .iter()
                .any(|item| item.id == "view.paper" && item.parent.is_empty() && item.title == "Paper")
        );
        assert_eq!(action("paper.dark"), Some(Action::SetPaper(Paper::Dark)));
    }

    /// Failure: the sidebar's menu item doesn't say what choosing it does, or hasn't the Mac's usual ⌃⌘S, or focus view is still there. Owner, 2026-11-08: "No need mor a separate mode".
    #[test]
    fn the_view_menu_shows_and_hides_the_sidebar() {
        let item = |view| {
            menu_bar(view, None, "Check for Updates…")
                .into_iter()
                .flat_map(|menu| menu.entries)
                .find(|item| item.id == "view.sidebar")
                .unwrap()
        };
        let shown = item(ViewSettings::default());
        assert_eq!((shown.title.as_str(), shown.key.as_str(), shown.with_control), ("Hide Sidebar", "s", true));
        assert_eq!(
            item(ViewSettings {
                sidebar_hidden: true,
                ..ViewSettings::default()
            })
            .title,
            "Show Sidebar"
        );
        assert_eq!(action("view.sidebar"), Some(Action::ToggleSidebar));
        assert_eq!(action("view.focus"), None);
        assert!(
            menu_bar(ViewSettings::default(), None, "")
                .iter()
                .flat_map(|menu| &menu.entries)
                .all(|item| !item.title.contains("Focus"))
        );
    }

    /// Failure: the panel's Rotate isn't there, or says it turns every page in edit mode where it turns one, or can be pressed where it can't turn anything, or Undo and Redo aren't on the Edit menu with their keys and standard selectors.
    #[test]
    fn the_panel_rotates_and_the_edit_menu_undoes() {
        let rotate = |edit_mode| {
            panel(true, edit_mode, true, true)
                .sections
                .into_iter()
                .find(|section| section.items.iter().any(|item| item.id == "rotate.right"))
                .unwrap()
        };
        assert_eq!(rotate(false).title, "Rotate all pages");
        assert_eq!(rotate(true).title, "Rotate this page");
        assert_eq!(
            (action("rotate.left"), action("rotate.right")),
            (Some(Action::Rotate(-1)), Some(Action::Rotate(1)))
        );
        let greyed = panel(true, false, false, false)
            .sections
            .into_iter()
            .flat_map(|section| section.items)
            .filter(|item| item.id.starts_with("rotate."))
            .all(|item| !item.enabled);
        assert!(greyed, "Rotate is greyed out where it can't turn anything");
        let edit = menu_bar(ViewSettings::default(), None, "")
            .into_iter()
            .find(|menu| menu.title == "Edit")
            .unwrap()
            .entries;
        let keyed = |id: &str| {
            edit.iter()
                .find(|item| item.id == id)
                .map(|item| (item.key.clone(), item.system_action.clone()))
                .unwrap()
        };
        assert_eq!(keyed("edit.undo"), ("z".to_string(), "undo:".to_string()));
        assert_eq!(keyed("edit.redo"), ("Z".to_string(), "redo:".to_string()));
    }

    /// Failure: the right-click menu doesn't offer the three layouts, or doesn't tick the one showing, or offers focus view, which is gone; or a layout can be chosen with nothing open. Owner, 2026-11-07: "In the right click menu you can select side by side layout, with and without header page."
    #[test]
    fn the_right_click_menu_offers_the_layouts() {
        let menu = context_menu(Some(Spread::TwoUpCover), None);
        let layouts: Vec<(&str, bool)> = menu
            .iter()
            .filter(|item| item.id.starts_with("layout."))
            .map(|item| (item.id.as_str(), item.checked))
            .collect();
        assert_eq!(layouts, [("layout.single", false), ("layout.two_up", false), ("layout.two_up_cover", true)]);
        assert!(menu.iter().all(|item| !item.title.contains("Focus")));
        for spread in Spread::ALL {
            assert_eq!(action(&layout_id(spread)), Some(Action::SetSpread(spread)));
        }
        assert!(!enabled("layout.two_up", false, false) && enabled("layout.two_up", true, false));
        let view = menu_bar(ViewSettings::default(), Some(Spread::TwoUp), "")
            .into_iter()
            .find(|menu| menu.title == "View")
            .unwrap();
        assert!(
            view.entries.iter().any(|item| item.id == "layout.two_up" && item.checked),
            "and in the View menu, as on a Mac"
        );
    }

    /// Failure: the right-click menu has no Capture, or has it somewhere else than after Copy and Select All and before the layouts, in one pane or in a comparison; or it can be chosen with nothing open, where it would turn on a tool with no page to use it on. Owner, 2026-11-16: "Right click menu should have a option \"Capture\"".
    #[test]
    fn the_right_click_menu_offers_capture_after_select_all() {
        for comparing in [None, Some(false), Some(true)] {
            let ids: Vec<String> = context_menu(Some(Spread::Single), comparing).into_iter().map(|item| item.id).collect();
            assert_eq!(
                ids[..6],
                ["edit.copy", "edit.copy_link", "edit.select_all", "tools.capture", "", "layout.single"],
                "{comparing:?}"
            );
        }
        let capture = context_menu(None, None).into_iter().find(|item| item.id == "tools.capture").unwrap();
        assert_eq!((capture.title.as_str(), capture.system_action.as_str()), ("Capture", ""));
        assert!(enabled("tools.capture", true, false) && !enabled("tools.capture", false, false));
    }

    /// Failure: the right-click menu has no scroll choice in a comparison, doesn't tick the one in use, or offers it with one tab showing, where it does nothing. Owner, 2026-11-08: "right click menu can enable separate scroll (default) and synced scroll".
    #[test]
    fn a_comparison_right_click_offers_separate_and_synced_scroll() {
        let ticked = |synced| {
            context_menu(None, Some(synced))
                .into_iter()
                .filter(|item| item.id.starts_with("compare."))
                .map(|item| (item.id, item.checked))
                .collect::<Vec<_>>()
        };
        assert_eq!(ticked(false), [("compare.separate".to_string(), true), ("compare.synced".to_string(), false)]);
        assert_eq!(ticked(true), [("compare.separate".to_string(), false), ("compare.synced".to_string(), true)]);
        assert!(
            context_menu(None, None).iter().all(|item| !item.id.starts_with("compare.")),
            "nothing to choose with one tab"
        );
        assert_eq!(
            (action("compare.separate"), action("compare.synced")),
            (Some(Action::SetSynced(false)), Some(Action::SetSynced(true)))
        );
    }

    /// Failure: Check for Updates… isn't in the RectoPDF menu, sits elsewhere, is hidden, or has no words, in some build or state of the updater, as a development build or a quiet run's. Owner, 2026-11-08: "Im not seeing check for updates button in the macos top bar menu". Whatever the updater says, it's the app menu's second item, shown, by its own rule.
    #[test]
    fn check_for_updates_is_always_in_the_app_menu() {
        for title in ["Check for Updates…", "Update to 0.2.0…", "Updating to 0.2.0…"] {
            for view in [
                ViewSettings::default(),
                ViewSettings {
                    sidebar_hidden: true,
                    agent_icon_hidden: true,
                    ..ViewSettings::default()
                },
            ] {
                let bar = menu_bar(view, None, title);
                assert_eq!(bar[0].title, "RectoPDF", "the app menu comes first");
                let item = &bar[0].entries[1];
                assert_eq!((item.id.as_str(), item.title.as_str(), item.hidden), ("app.update", title, false), "{bar:?}");
                assert_eq!(enable_rule("app.update"), Some(Enable::Update));
            }
        }
    }

    /// Failure: the owner's *Check for Updates…* isn't where it was asked for, doesn't turn into the offer, or Settings has no ⌘, as on any Mac app, or isn't under File as the owner asked.
    #[test]
    fn the_app_menu_has_the_update_item_and_settings() {
        let items = menu_bar(ViewSettings::default(), None, "Update to 0.2.0…")
            .into_iter()
            .find(|menu| menu.title == "RectoPDF")
            .unwrap()
            .entries;
        let item = |id: &str| items.iter().find(|item| item.id == id).unwrap().clone();
        assert_eq!(item("app.update").title, "Update to 0.2.0…");
        assert_eq!((item("app.settings").title.as_str(), item("app.settings").key.as_str()), ("Settings…", ","));
        assert_eq!(action("app.update"), Some(Action::Update));
        assert_eq!(action("app.settings"), Some(Action::Host(HostAction::ShowSettings)));
        let file = menu_bar(ViewSettings::default(), None, "")
            .into_iter()
            .find(|menu| menu.title == "File")
            .unwrap()
            .entries;
        let settings = file
            .iter()
            .find(|item| item.id == "file.settings")
            .expect("Settings… in File too: owner, 2026-11-07");
        assert_eq!((settings.title.as_str(), settings.key.as_str()), ("Settings…", ","));
        assert_eq!(action("file.settings"), Some(Action::Host(HostAction::ShowSettings)));
    }

    /// Failure: the zoom level reads oddly, as `124.99999%` or `0%`, or the field to type in starts with a sign in it to delete.
    #[test]
    fn the_zoom_level_reads_as_a_whole_percentage() {
        assert_eq!(zoom_label(1.0, 1.2418).text, "124%");
        assert_eq!(zoom_label(1.0, 1.2418).editing_text, "124");
        assert_eq!(zoom_label(0.25, 0.01).text, "1%", "never 0%");
        assert_eq!(zoom_label(f64::NAN, 1.0).text, "100%");
        assert!(!zoom_label(1.0, 1.0).reset_title.is_empty());
    }

    /// Failure: a key meant for typing or for something else zooms, or `+` on a keyboard that has it as shifted `=` doesn't.
    #[test]
    fn only_plus_and_minus_are_zoom_keys() {
        assert_eq!(plain_key("+"), Some("view.zoom_in"));
        assert_eq!(plain_key("="), Some("view.zoom_in"));
        assert_eq!(plain_key("-"), Some("view.zoom_out"));
        for other in ["a", "0", "", " ", "\u{1b}"] {
            assert_eq!(plain_key(other), None);
        }
        assert_eq!(zoom_from_word("in"), Some(Zoom::In));
        assert_eq!(zoom_from_word("2.5"), Some(Zoom::To(2.5)));
        assert_eq!(zoom_from_word("150%"), Some(Zoom::Percent(150.0)), "a level, as the top left shows it");
        assert_eq!(zoom_from_word("x%"), None);
        assert_eq!(zoom_from_word("NaN"), None);
        assert_eq!(zoom_from_word("zzz"), None);
    }

    /// Failure: File has no Open Recent, it doesn't list the files newest first under it, Clear Menu isn't there, a name with control characters reaches the menu, or an id past the list does something.
    #[test]
    fn open_recent_lists_files_and_clears() {
        let (a, b) = (
            crate::recent_key(std::path::Path::new("/d/report.pdf")),
            crate::recent_key(std::path::Path::new("/e/a.pdf")),
        );
        assert_ne!(a, b);
        assert_eq!(a, crate::recent_key(std::path::Path::new("/d/report.pdf")), "the same file's key every time");
        let file = menu_bar_with(
            ViewSettings::default(),
            None,
            "",
            &[RecentItem { key: &a, name: "report" }, RecentItem { key: &b, name: "a\u{202E}b" }],
        )
        .into_iter()
        .find(|menu| menu.title == "File")
        .unwrap()
        .entries;
        let under: Vec<(String, String)> = file
            .iter()
            .filter(|item| item.parent == "file.open_recent" && !item.id.is_empty())
            .map(|item| (item.id.clone(), item.title.clone()))
            .collect();
        assert_eq!(
            under,
            [
                (format!("recent.{a}"), "report".to_string()),
                (format!("recent.{b}"), "ab".to_string()),
                ("recent.clear".to_string(), "Clear Menu".to_string())
            ]
        );
        assert!(file.iter().any(|item| item.id == "file.open_recent" && item.parent.is_empty()));
        assert_eq!(
            (action(&format!("recent.{b}")), action("recent.clear")),
            (Some(Action::OpenRecent(b.clone())), Some(Action::ClearRecent))
        );
        assert_eq!(action("recent.999"), None, "not an index any more");
        assert_eq!(action("recent.x"), None);
    }

    /// Failure: Back and Forward aren't in the Go menu with Safari's ⌘[ and ⌘], or Go to Page… does nothing or can be chosen with nothing open.
    #[test]
    fn the_go_menu_has_back_forward_and_go_to_page() {
        let go = menu_bar(ViewSettings::default(), None, "")
            .into_iter()
            .find(|menu| menu.title == "Go")
            .expect("a Go menu, as SPEC lists the menus");
        let keyed = |id: &str| {
            go.entries
                .iter()
                .find(|item| item.id == id)
                .map(|item| (item.title.clone(), item.key.clone()))
                .unwrap()
        };
        assert_eq!(keyed("go.back"), ("Back".to_string(), "[".to_string()));
        assert_eq!(keyed("go.forward"), ("Forward".to_string(), "]".to_string()));
        assert_eq!(
            (action("go.back"), action("go.forward"), action("go.page")),
            (Some(Action::Step(true)), Some(Action::Step(false)), Some(Action::Host(HostAction::ShowGoTo)))
        );
        assert!(!enabled("go.page", false, false) && enabled("go.page", true, false));
    }
}
