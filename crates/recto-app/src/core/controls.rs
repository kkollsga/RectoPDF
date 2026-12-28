//! **The one way a person's action comes in** (step R2.3): every control the window has (a menu item, a key, a panel button, a row, the Find and go-to fields,
//! a sheet's answer) is a [`UiAction`], and [`Inner::act`] is where it's turned into what it does. An action that's an agent's command too is run as that command,
//! for the person, by the one executor (`core/person.rs`); what's left is the host's alone (a sheet, a panel, focus), which comes back as a [`HostAction`].
//!
//! The bridge has one export for all of it, `AppCore::act`, which is a call to [`Inner::act`]; nothing else of the window's comes in another way.

use super::{HostAction, Inner, lock};
use crate::SidebarRow;
use crate::saving::CloseChoice;
use recto_session::TabId;
use std::path::PathBuf;
use std::sync::Arc;

/// What the person did, as the window reports it: which control, and what it knows. Nothing here decides what it does.
#[derive(Clone, Debug)]
pub enum UiAction {
    /// A menu item, a key, a panel button or the context menu, by its id.
    Menu { id: String },
    /// A sidebar row tapped, or ⌘- or ⌃-clicked (`adding`).
    Row { row: SidebarRow, adding: bool },
    /// A contents row's right-click, Copy Link: the address of the page a tap on it goes to, to the clipboard ([`super::copy_link`]).
    CopyLink { row: SidebarRow },
    /// The reader's moved into another pane, by the pointer or a scroll, as the page views report it: that pane's tab.
    PaneRead { tab: u32 },
    /// A contents row's chevron, by the row's place in the contents.
    Chevron { first: u32 },
    /// A file to open: the Open panel's, a drop, the Finder's, by its path.
    Open { path: String },
    /// A file the system handed over, with what came after `#` in its link (empty for none): the Finder's, another app's.
    OpenAt { path: String, fragment: String },
    /// A `rectopdf:` link the system handed over from another app or a web page, as it was sent: the person's open.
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
    /// A sheet's answer: which feature's (`kind`), which of its sheets (`id`), and the index of the button, or `u32::MAX` for none ([`super::sheets`]).
    SheetAnswered { kind: String, id: u64, button: u32 },
    /// A switch in Settings.
    SettingChosen { id: String, on: bool },
    /// The mouse came up on a page in `pane` after a press: the link the click landed on, if the page view says it landed on one, is followed
    /// ([`super::reconcile::link_clicked`]). A still click off any link is the page view's to look into for an image under it, with nothing sent from here
    /// ([`super::image_select`]).
    LinkClicked { pane: u32 },
    /// The mouse came up with the snapshot tool on: the box or click it took is taken, to the clipboard ([`super::snapshot_tool::taken`]).
    SnapshotTaken,
    /// The system's paste asked for a promised type of the clipboard's offer with this number ([`super::snapshot_tool::pasted`]): its bytes are waited
    /// for by the host's call that asked ([`super::snapshot_tool::Tool::wait_for_paste`]).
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
        /// The host's own number for this answer, which the file it makes comes back with ([`super::printing::Panel::serial`]).
        serial: u64,
    },
    /// Contents | Pages switch in the sidebar (`pages == true` for Pages).
    SidebarTab { pages: bool },
    /// Thumbnail clicked in the sidebar (0-based `page`, with Shift/⌘ modifiers).
    ThumbClick { page: u32, shift: bool, cmd: bool },
    /// Thumbnail table keyboard first-responder focus changed.
    ThumbFocus { focused: bool },
    /// Key pressed while thumbnail table holds focus (`"up"`, `"down"`, `"delete"`, `"escape"`).
    ThumbKey { key: String, shift: bool },
    /// Drag-and-drop selected thumbnails onto insertion gap `gap` (`0..=page_count`), pinned to originating tab & map revision.
    ThumbDragMove { tab: Option<u32>, map_version: Option<u64>, gap: u32 },
    /// External PDF file dropped onto thumbnail insertion gap `gap`.
    ThumbDropPdf { path: String, gap: u32 },
    /// Context menu item chosen on thumbnail `page` (`0`-based).
    ThumbContext { page: u32, id: String },
    /// Clears the person's page clipboard token when the system pasteboard no longer holds it.
    ClearPageClipboard,
    /// In-place text editor interaction (`op`: hover, click, click_block, insert, marked, unmark, key, commit, cancel; M4).
    TextEdit { op: String, text: String, x: f64, y: f64, flags: u32 },
}

impl UiAction {
    /// The control's name, for a stall's record (`qa state` `hangs.over_budget`) and the coverage list: its kind, one word, static so noting it allocates nothing.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Menu { .. } => "Menu",
            Self::Row { .. } => "Row",
            Self::CopyLink { .. } => "CopyLink",
            Self::PaneRead { .. } => "PaneRead",
            Self::Chevron { .. } => "Chevron",
            Self::Open { .. } => "Open",
            Self::OpenAt { .. } => "OpenAt",
            Self::OpenLink { .. } => "OpenLink",
            Self::OpenRecent { .. } => "OpenRecent",
            Self::FindTyped { .. } => "FindTyped",
            Self::FindOpen => "FindOpen",
            Self::FindClose => "FindClose",
            Self::FindReturn { .. } => "FindReturn",
            Self::FindChoose { .. } => "FindChoose",
            Self::PageTyped { .. } => "PageTyped",
            Self::Swiped { .. } => "Swiped",
            Self::ZoomTyped { .. } => "ZoomTyped",
            Self::ToggleSidebar => "ToggleSidebar",
            Self::PaletteRun { .. } => "PaletteRun",
            Self::CloseAnswered { .. } => "CloseAnswered",
            Self::SaveAs { .. } => "SaveAs",
            Self::SheetAnswered { .. } => "SheetAnswered",
            Self::SettingChosen { .. } => "SettingChosen",
            Self::LinkClicked { .. } => "LinkClicked",
            Self::SnapshotTaken => "SnapshotTaken",
            Self::Pasted { .. } => "Pasted",
            Self::Print { .. } => "Print",
            Self::SidebarTab { .. } => "SidebarTab",
            Self::ThumbClick { .. } => "ThumbClick",
            Self::ThumbFocus { .. } => "ThumbFocus",
            Self::ThumbKey { .. } => "ThumbKey",
            Self::ThumbDragMove { .. } => "ThumbDragMove",
            Self::ThumbDropPdf { .. } => "ThumbDropPdf",
            Self::ThumbContext { .. } => "ThumbContext",
            Self::ClearPageClipboard => "ClearPageClipboard",
            Self::TextEdit { .. } => "TextEdit",
        }
    }
}

/// What came of an action for the host: what's left for it to do, and whether the action was something to act on (a typed page or zoom that's understood).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Acted {
    pub host: HostAction,
    pub understood: bool,
}

impl Acted {
    const DONE: Self = Self {
        host: HostAction::None,
        understood: true,
    };

    const NOT_UNDERSTOOD: Self = Self {
        host: HostAction::None,
        understood: false,
    };

    fn host(host: HostAction) -> Self {
        Self { host, understood: true }
    }
}

impl Inner {
    /// **Does what the person did,** whatever the control. Never waits: what's slow goes on the session thread or a thread of its own.
    ///
    /// Each control is its feature's: the feature says what command it is (in the feature's file, from what it reads), and the command is the person's,
    /// sent to the one executor ([`super::person::submit`]). What isn't one command (a menu id's row, the palette's, an open, the close prompt's answer,
    /// Save As, a setting, the zoom, run where it's asked) is its feature's whole, and returns here.
    pub fn act(self: &Arc<Self>, action: UiAction) -> Acted {
        self.window.note_doing(action.name());
        let command = match action {
            UiAction::Menu { id } => return Acted::host(self.perform(id)),
            UiAction::Row { row, adding } => {
                // The list is cloned out, so nothing else is taken under the published lock.
                let contents = Arc::clone(&lock(&self.published).contents);
                super::opening::row_command(row, adding, &self.panes, &self.engine, &contents)
            }
            UiAction::CopyLink { row } => {
                super::copy_link::of_row(super::person::Person::of(self), &self.tools, &self.panes, &self.engine, &row);
                return Acted::DONE;
            }
            UiAction::PaneRead { tab } => Some(super::comparison::reading(TabId(tab))),
            UiAction::Chevron { first } => super::contents::chevron(&lock(&self.published).contents, first),
            UiAction::Open { path } => {
                super::opening::open_for_person(&self.life, &self.core, PathBuf::from(path), None);
                return Acted::DONE;
            }
            UiAction::OpenAt { path, fragment } => {
                super::link_open::open_at(&self.window, &self.life, &self.core, PathBuf::from(path), &fragment);
                return Acted::DONE;
            }
            UiAction::OpenLink { link } => {
                super::link_open::from_outside(&self.window, &self.life, &self.core, link);
                return Acted::DONE;
            }
            UiAction::OpenRecent { key } => {
                let recent = Arc::clone(&lock(&self.published).recent);
                super::opening::open_recent(&recent, &self.life, &self.core, &key);
                return Acted::DONE;
            }
            UiAction::FindTyped { text } => Some(super::find::typed(text)),
            UiAction::FindOpen => Some(super::find::opened()),
            UiAction::FindClose => Some(super::find::closed()),
            // The person's jump to the hit, so Back comes here again. ⌘G and ⇧⌘G are the menu's, and only step.
            UiAction::FindReturn { forward } => Some(super::find::step(forward, true)),
            UiAction::FindChoose { row } => super::find::handle(self, |find| super::find::chosen(find, row)),
            UiAction::PageTyped { text } => {
                let Some(goto) = super::navigation::page_typed(&text, &self.core.frozen, &self.panes) else {
                    return Acted::NOT_UNDERSTOOD;
                };
                Some(goto)
            }
            UiAction::Swiped { delta_x } => super::navigation::swiped(delta_x),
            UiAction::ZoomTyped { text, decimal } => {
                let typed = recto_reader::tiles::typed_zoom(&text, decimal.chars().next().unwrap_or('.'));
                return Acted {
                    host: HostAction::None,
                    understood: typed.is_some_and(|zoom| super::zoom::for_person(&self.host, &self.serving, zoom)),
                };
            }
            UiAction::ToggleSidebar => Some(super::viewing::toggle_sidebar()),
            UiAction::PaletteRun { id } => return Acted::host(super::palette::run(self, &id)),
            UiAction::CloseAnswered { tab, choice } => return Acted::host(self.close_answered(tab, choice)),
            UiAction::SaveAs { tab, path } => {
                self.save_as(tab, path);
                return Acted::DONE;
            }
            UiAction::SheetAnswered { kind, id, button } => {
                return Acted::host(super::sheets::answered(
                    super::person::Person::of(self),
                    &self.tools,
                    &self.core,
                    &kind,
                    id,
                    button,
                ));
            }
            UiAction::SettingChosen { id, on } => super::updates::setting_command(&id, on),
            UiAction::LinkClicked { pane } => super::reconcile::link_clicked(self, pane as usize),
            UiAction::SnapshotTaken => {
                super::snapshot_tool::taken(self);
                return Acted::DONE;
            }
            UiAction::Pasted { serial, uti } => {
                return Acted {
                    host: HostAction::None,
                    understood: super::snapshot_tool::pasted(self, serial, &uti),
                };
            }
            UiAction::Print {
                tab,
                all,
                first,
                last,
                selection_only,
                to_file,
                serial,
            } => {
                let panel = super::printing::Panel {
                    tab,
                    all,
                    first,
                    last,
                    selection_only,
                    to_file,
                    serial,
                };
                return act_print(
                    &self.panes.reading_engine(&self.engine),
                    self.tools.printing(),
                    &self.core,
                    super::person::Person::of(self),
                    panel,
                );
            }
            UiAction::SidebarTab { pages } => return notify_if(self.tools.page_editor().set_sidebar_tab(pages), &*self.listener),
            UiAction::ThumbClick { page, shift, cmd } => {
                let goto = self.tools.page_editor().click(page, shift, cmd);
                self.listener.model_changed();
                goto
            }
            UiAction::ThumbFocus { focused } => return notify_if(self.tools.page_editor().set_focused(focused), &*self.listener),
            UiAction::ThumbKey { key, shift } => {
                if key == "delete" {
                    let p = super::person::Person::of(self);
                    act_thumb_mut(&self.window, &self.core, &*self.listener, p, &self.tools, UiAction::ThumbKey { key, shift })
                } else {
                    let (cmd, changed) = crate::page_editor::handle_thumb_key(self.tools.page_editor(), &key, shift);
                    if changed {
                        self.listener.model_changed();
                    }
                    cmd
                }
            }
            UiAction::ThumbDragMove { .. } | UiAction::ThumbDropPdf { .. } | UiAction::ThumbContext { .. } => {
                let p = super::person::Person::of(self);
                act_thumb_mut(&self.window, &self.core, &*self.listener, p, &self.tools, action)
            }
            UiAction::ClearPageClipboard => return notify_if(self.tools.page_editor().clear_person_clipboard(), &*self.listener),
            UiAction::TextEdit { op, text, x, y, flags } => {
                return act_text_edit(
                    &self.window,
                    &self.core,
                    &*self.listener,
                    super::person::Person::of(self),
                    &self.panes.reading_engine(&self.engine),
                    &self.tools,
                    (&op, &text, x, y, flags),
                );
            }
        };
        if let Some(command) = command {
            super::person::submit(self, command);
        }
        Acted::DONE
    }
}

fn act_text_edit(
    window: &super::Window,
    core: &Arc<super::CoreQueue>,
    listener: &dyn crate::Listener,
    person: super::person::Person<'_>,
    reading: &recto_reader::Engine,
    tools: &super::Tools,
    (op, text, x, y, flags): (&str, &str, f64, f64, u32),
) -> Acted {
    let was_dirty = tools.text_editor().dirty_draft_tab();
    let out = crate::text_editor::dispatch_ui_action(tools.text_editor(), tools.page_editor(), reading, tools.save_ui(), op, text, x, y, flags);
    let _ = handle_text_outcome(window, core, listener, person, tools.text_editor(), out);
    if tools.text_editor().dirty_draft_tab() != was_dirty {
        core.push(super::CoreCall::Reconcile);
    }
    Acted::DONE
}

fn act_thumb_mut(
    window: &super::Window,
    core: &Arc<super::CoreQueue>,
    listener: &dyn crate::Listener,
    person: super::person::Person<'_>,
    tools: &super::Tools,
    action: UiAction,
) -> Option<recto_agent::Command> {
    let is_copy = matches!(&action, UiAction::ThumbContext { id, .. } if id == "thumb.copy");
    if !is_copy && tools.text_editor().dirty_draft_tab().is_some() {
        let out = tools.text_editor().commit();
        let _ = handle_text_outcome(window, core, listener, person, tools.text_editor(), out);
        return None;
    }
    match action {
        UiAction::ThumbDragMove { tab, map_version, gap } => tools.page_editor().drag_move_command_checked(tab, map_version, gap),
        UiAction::ThumbDropPdf { path, gap } => tools.page_editor().drop_pdf_command(PathBuf::from(path), gap),
        UiAction::ThumbContext { page, id } => act_thumb_context(tools.page_editor(), core, listener, page, &id),
        UiAction::ThumbKey { key, shift } => crate::page_editor::handle_thumb_key(tools.page_editor(), &key, shift).0,
        _ => None,
    }
}

fn act_thumb_context(
    editor: &crate::page_editor::PageEditor,
    core: &Arc<super::CoreQueue>,
    listener: &dyn crate::Listener,
    page: u32,
    id: &str,
) -> Option<recto_agent::Command> {
    let cmd = crate::page_editor::handle_thumb_context(editor, page, id);
    if id == "thumb.extract" {
        core.push(super::CoreCall::Reconcile);
        listener.model_changed();
    }
    cmd
}

fn notify_if(changed: bool, listener: &dyn crate::Listener) -> Acted {
    if changed {
        listener.model_changed();
    }
    Acted::DONE
}

fn act_print(
    reading: &recto_reader::Engine,
    printing: &super::printing::Printing,
    core: &Arc<super::CoreQueue>,
    person: super::person::Person<'_>,
    panel: super::printing::Panel,
) -> Acted {
    let Some(print) = super::printing::chosen(reading, printing, panel) else {
        core.push(super::CoreCall::Reconcile);
        return Acted::NOT_UNDERSTOOD;
    };
    core.push(super::CoreCall::Reconcile);
    if !printing.taken(person.submit(print)) {
        return Acted::NOT_UNDERSTOOD;
    }
    Acted::DONE
}

/// Applies a [`crate::text_editor::TextActionOutcome`], returning `true` if a commit or blocking notice handled the transition.
pub(super) fn handle_text_outcome(
    window: &super::Window,
    core: &Arc<super::CoreQueue>,
    listener: &dyn crate::Listener,
    person: super::person::Person<'_>,
    editor: &crate::text_editor::TextEditor,
    outcome: crate::text_editor::TextActionOutcome,
) -> bool {
    match outcome {
        crate::text_editor::TextActionOutcome::None => false,
        crate::text_editor::TextActionOutcome::Changed | crate::text_editor::TextActionOutcome::CopyText(_) => {
            if editor.take_needs_reconcile() {
                core.push(super::CoreCall::Reconcile);
            }
            listener.model_changed();
            false
        }
        crate::text_editor::TextActionOutcome::Notice(words) => {
            super::person::say(window.notices(), core, words);
            listener.model_changed();
            true
        }
        crate::text_editor::TextActionOutcome::Command(cmd) => {
            if !person.submit(cmd) {
                editor.cancel_pending_commit();
            }
            listener.model_changed();
            true
        }
    }
}
