//! **The window's edits:** Rotate, Undo, Redo, Clear History, Edit Mode entry/toggle/Done, and sidebar page
//! operations (`page blank`, `page duplicate`, `page delete`, `page move`, `page paste`, `page copy`) all dispatch
//! the exact same `recto-agent` commands through the one executor (`core/person.rs`).

use super::*;
use recto_agent::Actor;
use recto_agent::commands::Edit;
use recto_agent::commands::edit_mode::EditMode;
use recto_agent::commands::edit_pages::{EditTool as AgentEditTool, PageBlank};
use recto_agent::commands::editing::{ClearHistory, PageRotate, Redo, Undo};
use recto_agent::commands::words::OnOff;

/// Builds a pane's right-click context menu from the latest published state (moved out of `recto-ffi`).
#[must_use]
pub fn pane_context_menu(published: &std::sync::Mutex<Published>, pane: u32) -> Vec<crate::menus::MenuEntry> {
    let r = lock(published).reader.clone();
    let layout = r.panes.get(pane as usize).map_or(r.layout.as_str(), |v| v.layout.as_str());
    crate::menus::context_menu(
        recto_session::record::Spread::from_name(layout),
        (!r.panes.is_empty()).then_some(r.compare_synced),
    )
}

/// Builds the sidebar's compact tool card model from the latest published state (moved out of `recto-ffi`).
#[must_use]
pub fn panel_model(window: &Window, published: &std::sync::Mutex<Published>, tools: &Tools) -> crate::menus::PanelModel {
    let r = lock(published).reader.clone();
    let pe = tools.page_editor().view();
    let page_box = &tools.text_editor().page_box;
    let (has_clipped_content, active_orientation, crop_active_paper) = page_box.panel_crop_snapshot();
    let extras = crate::menus::PanelExtras {
        page_grid: crate::page_editor::is_page_grid(tools.page_editor()),
        has_clipped_content,
        crop_apply_all: crate::page_editor::crop_apply_all(tools.page_editor()),
        crop_is_landscape: active_orientation == recto_core::page_box::StandardOrientation::Landscape,
        crop_active_paper,
        can_paste: pe.caps.can_paste,
    };
    crate::menus::window_panel_with_extras(
        window.panel_open(),
        r.edit_mode,
        tools.text_editor().edit_tool(),
        r.can_rotate,
        pe.caps.can_delete,
        pe.selected_count > 1,
        tools.tool().is_on(),
        extras,
    )
}

/// The panel's Rotate, a quarter turn each way: every page, or in edit mode the selected/current page(s).
fn rotate(tab: recto_agent::TabRef, turns: i32, pages: String) -> Command {
    PageRotate {
        tab,
        pages,
        degrees: turns.saturating_mul(90),
    }
    .into()
}

/// Resolves the originating pinned tab (preserving `TabRef::Id(id)` across concurrent tab switches — Astra M2 Round 5 #4),
/// falling back to the session's active tab only when the command explicitly targeted `TabRef::Active`.
fn command_target_tab(session: &recto_session::Session<DrawableLoader>, command: &Command) -> Option<TabId> {
    let tab_ref = match command {
        Command::Edit(Edit::PageRotate(c)) => &c.tab,
        Command::Edit(Edit::PageBlank(c)) => &c.tab,
        Command::Edit(Edit::PageDuplicate(c)) => &c.tab,
        Command::Edit(Edit::PageDelete(c)) => &c.tab,
        Command::Edit(Edit::PageMove(c)) => &c.tab,
        Command::Edit(Edit::PagePaste(c)) => &c.tab,
        Command::Edit(Edit::PageBox(c)) => &c.tab,
        Command::Edit(Edit::PageInsertImage(c)) => &c.tab,
        Command::Edit(Edit::PageExtract(c)) => &c.tab,
        Command::Edit(Edit::PageTransfer(c)) => &c.to,
        _ => return session.tabs().active(),
    };
    match *tab_ref {
        recto_agent::TabRef::Id(id) => Some(id),
        _ => session.tabs().active(),
    }
}

/// Resolves `PageRotate`'s tab and pages at run time on the session thread, preserving any pinned originating tab.
fn rotate_pages_now(session: &recto_session::Session<DrawableLoader>, actor: Actor, command: Command) -> Result<Command, AgentError> {
    let Command::Edit(Edit::PageRotate(mut asked)) = command else {
        return Ok(command);
    };
    let id = match asked.tab {
        recto_agent::TabRef::Id(id) => id,
        _ => match session.tabs().active() {
            Some(id) => id,
            None => return Ok(asked.into()),
        },
    };
    if !actor.sees_protected() && session.tabs().withheld_from_agents(id) {
        return Err(recto_agent::protected_refusal());
    }
    asked.tab = recto_agent::TabRef::Id(id);
    if asked.pages != "all" || session.viewing().edit_mode() {
        // Any Edit Mode rotate or rotate derived from a captured sidebar selection depends on place:
        // enforce the place gate for agents even if Edit Mode exited before execution (Astra M2 Round 6 #2).
        if recto_agent::place::refuses(session, actor, recto_agent::commands::FromPlace::Place, id) {
            return Err(recto_agent::place_withheld_refusal());
        }
        if asked.pages == "all"
            && session.viewing().edit_mode()
            && let Some(tab) = session.tabs().tab(id)
        {
            asked.pages = (tab.page + 1).to_string();
        }
    }
    Ok(asked.into())
}

/// Enforces protected-document, withheld-place, and Edit Mode guards against the command's originating target tab (Astra M2 Round 5 #4).
fn guard_edit_mode_place(session: &recto_session::Session<DrawableLoader>, actor: Actor, command: Command) -> Result<Command, AgentError> {
    let Some(id) = command_target_tab(session, &command) else {
        return Ok(command);
    };
    if !actor.sees_protected() && session.tabs().withheld_from_agents(id) {
        return Err(recto_agent::protected_refusal());
    }
    if !session.viewing().edit_mode() {
        return Err(AgentError::new(
            recto_agent::Code::USAGE,
            "Page editing commands are only available while Edit Mode is active.",
            recto_agent::exit::USAGE,
        )
        .then("Enter Edit Mode first (`recto edit mode on`)."));
    }
    if recto_agent::place::refuses(session, actor, recto_agent::commands::FromPlace::Place, id) {
        return Err(recto_agent::place_withheld_refusal());
    }
    Ok(command)
}

/// Resolves `edit_mode.toggle` (`⌘E`) on the ordered person lane so two rapid toggles cancel cleanly.
fn toggle_edit_mode_now(session: &recto_session::Session<DrawableLoader>, _actor: Actor, _command: Command) -> Result<Command, AgentError> {
    let set = if session.viewing().edit_mode() { OnOff::Off } else { OnOff::On };
    Ok(EditMode { set }.into())
}

/// Resolves `PageBox` target tab & pages on the session thread, enforcing Edit Mode, protected, and place gates.
fn crop_pages_now(session: &recto_session::Session<DrawableLoader>, actor: Actor, command: Command) -> Result<Command, AgentError> {
    let command = guard_edit_mode_place(session, actor, command)?;
    let Command::Edit(Edit::PageBox(mut asked)) = command else {
        return Ok(command);
    };
    let id = match asked.tab {
        recto_agent::TabRef::Id(id) => id,
        _ => match session.tabs().active() {
            Some(id) => id,
            None => return Ok(asked.into()),
        },
    };
    asked.tab = recto_agent::TabRef::Id(id);
    if asked.pages.is_empty()
        && let Some(tab) = session.tabs().tab(id)
    {
        asked.pages = (tab.page + 1).to_string();
    }
    Ok(asked.into())
}

/// Resolves `pages.blank` at run time when triggered from the menu bar or palette, preserving any pinned originating tab.
fn blank_after_now(session: &recto_session::Session<DrawableLoader>, actor: Actor, command: Command) -> Result<Command, AgentError> {
    let command = guard_edit_mode_place(session, actor, command)?;
    let Command::Edit(Edit::PageBlank(mut asked)) = command else {
        return Ok(command);
    };
    let id = match asked.tab {
        recto_agent::TabRef::Id(id) => id,
        _ => match session.tabs().active() {
            Some(id) => id,
            None => return Ok(asked.into()),
        },
    };
    asked.tab = recto_agent::TabRef::Id(id);
    if asked.at == 0
        && let Some(tab) = session.tabs().tab(id)
    {
        asked.at = tab.page.saturating_add(2);
    }
    Ok(asked.into())
}

fn delete_survivor_index(pages_spec: &str, data: &serde_json::Value) -> u32 {
    let remaining = data
        .get("pages")
        .or_else(|| data.get("page_count"))
        .and_then(serde_json::Value::as_u64)
        .map(|n| n as u32);
    let first_deleted = pages_spec
        .split(',')
        .filter_map(|p| p.trim().split('-').next()?.trim().parse::<u32>().ok())
        .min()
        .map(|p| p.saturating_sub(1));
    match (first_deleted, remaining) {
        (Some(pos), Some(rem)) if rem > 0 => pos.min(rem - 1),
        (Some(pos), _) => pos,
        _ => data.get("page").and_then(serde_json::Value::as_u64).unwrap_or(1).saturating_sub(1) as u32,
    }
}

fn answered_text_edit(parts: &super::answer_parts::AnswerParts<'_>, ran: &person::Ran<'_>) {
    let err = ran.result.as_ref().err().map(|e| e.message.as_str());
    match ran.command {
        Command::Edit(Edit::TextEditReplace(asked)) => {
            if let recto_agent::TabRef::Id(tab) = asked.tab {
                let style = recto_agent::commands::text_edit::parse_style_override(asked.font.as_deref(), asked.size.as_deref(), asked.color.as_deref()).ok();
                parts.text_edit_answered(tab, asked.page, &asked.block, Some(&asked.text), style.as_ref(), err);
            }
        }
        Command::Edit(Edit::TextEditDelete(asked)) => {
            if let recto_agent::TabRef::Id(tab) = asked.tab {
                parts.text_edit_answered(tab, asked.page, &asked.block, None, None, err);
            }
        }
        Command::Edit(Edit::TextEditAdd(asked)) => {
            if let recto_agent::TabRef::Id(tab) = asked.tab {
                let style = recto_agent::commands::text_edit::parse_style_override(asked.font.as_deref(), asked.size.as_deref(), asked.color.as_deref()).ok();
                let block_id = ran
                    .result
                    .as_ref()
                    .ok()
                    .and_then(|v| v.get("block").and_then(serde_json::Value::as_str))
                    .unwrap_or("");
                parts.text_edit_answered(tab, asked.page, block_id, Some(&asked.text), style.as_ref(), err);
            }
        }
        _ => {}
    }
}

fn answered_m5(parts: &super::answer_parts::AnswerParts<'_>, ran: &person::Ran<'_>) {
    match ran.command {
        Command::Edit(Edit::PageBox(_)) => match (ran.result, ran.refused()) {
            (Ok(_), _) => parts.take_notice(),
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't adjust page crop: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageInsertImage(asked)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                parts.take_notice();
                if let Some(tab) = data.get("tab").and_then(serde_json::Value::as_u64) {
                    let at = asked
                        .at
                        .or_else(|| data.get("at").and_then(serde_json::Value::as_u64).map(|n| n as u32))
                        .unwrap_or(1);
                    parts.page_editor_select_after(TabId(tab as u32), at.saturating_sub(1), 1);
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't insert image: {words}"));
                } else {
                    parts.say(error.message.clone());
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageExtract(_)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                let count = data.get("pages").and_then(serde_json::Value::as_u64).unwrap_or(1);
                let msg = if count == 1 {
                    "Extracted 1 page.".to_string()
                } else {
                    format!("Extracted {count} pages.")
                };
                parts.say(msg);
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't extract pages: {words}"));
                } else {
                    parts.say(error.message.clone());
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageTransfer(_)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                let count = data.get("pages").and_then(serde_json::Value::as_u64).unwrap_or(1);
                let msg = if count == 1 {
                    "Copied 1 page to tab.".to_string()
                } else {
                    format!("Copied {count} pages to tab.")
                };
                parts.say(msg);
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't copy pages to tab: {words}"));
                } else {
                    parts.say(error.message.clone());
                }
            }
            (Err(_), None) => {}
        },
        _ => {}
    }
}

/// **What the window says of a person's page edits:** captures `PageCopy` clipboard offers for the system
/// pasteboard, selects newly inserted/pasted/duplicated pages in the sidebar, clears notices on success, and
/// explains refusals in the session's words.
pub fn answered(parts: &super::answer_parts::AnswerParts<'_>, ran: &person::Ran<'_>) {
    match ran.command {
        Command::Edit(Edit::PageRotate(_)) => match (ran.result, ran.refused()) {
            (Ok(_), _) => parts.take_notice(),
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't rotate: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageCopy(_)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                if let Some(token) = data.get("token").and_then(serde_json::Value::as_str) {
                    parts.page_copy_answered(token.to_string());
                    let count = data.get("pages").and_then(serde_json::Value::as_u64).unwrap_or(1);
                    let msg = if count == 1 {
                        "Copied 1 page.".to_string()
                    } else {
                        format!("Copied {count} pages.")
                    };
                    parts.say(msg);
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't copy pages: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageBlank(asked)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                parts.take_notice();
                if let Some(tab) = data.get("tab").and_then(serde_json::Value::as_u64) {
                    parts.page_editor_select_after(TabId(tab as u32), asked.at.saturating_sub(1), 1);
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't insert blank page: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PagePaste(asked)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                parts.take_notice();
                if let Some(tab) = data.get("tab").and_then(serde_json::Value::as_u64) {
                    let count = data.get("pasted_pages").and_then(serde_json::Value::as_u64).unwrap_or(1) as u32;
                    parts.page_editor_select_after(TabId(tab as u32), asked.at.saturating_sub(1), count);
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't paste pages: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageDuplicate(_)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                parts.take_notice();
                if let Some(tab) = data.get("tab").and_then(serde_json::Value::as_u64) {
                    let count = data.get("duplicated_pages").and_then(serde_json::Value::as_u64).unwrap_or(1) as u32;
                    if let Some(at) = data.get("inserted_at").or_else(|| data.get("page")).and_then(serde_json::Value::as_u64) {
                        parts.page_editor_select_after(TabId(tab as u32), at.saturating_sub(1) as u32, count);
                    }
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't duplicate pages: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::TextEditReplace(_) | Edit::TextEditDelete(_) | Edit::TextEditAdd(_)) => answered_text_edit(parts, ran),
        Command::Edit(Edit::PageBox(_) | Edit::PageInsertImage(_) | Edit::PageExtract(_) | Edit::PageTransfer(_)) => answered_m5(parts, ran),
        Command::Edit(Edit::PageDelete(asked)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                parts.take_notice();
                if let Some(tab) = data.get("tab").and_then(serde_json::Value::as_u64) {
                    parts.page_editor_select_after(TabId(tab as u32), delete_survivor_index(&asked.pages, data), 1);
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(words.to_string());
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageMove(asked)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                parts.take_notice();
                if let Some(tab) = data.get("tab").and_then(serde_json::Value::as_u64) {
                    let count = asked
                        .pages
                        .split(',')
                        .filter_map(|p| match p.trim().split_once('-') {
                            Some((a, b)) => Some(b.trim().parse::<u32>().ok()?.saturating_sub(a.trim().parse::<u32>().ok()?).saturating_add(1)),
                            None => p.trim().parse::<u32>().ok().map(|_| 1),
                        })
                        .fold(0u32, u32::saturating_add)
                        .max(1);
                    parts.page_editor_select_after(TabId(tab as u32), asked.to.saturating_sub(1), count);
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't update pages: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        Command::Edit(Edit::PageInsert(asked)) => match (ran.result, ran.refused()) {
            (Ok(data), _) => {
                parts.take_notice();
                if let Some(tab) = data.get("tab").and_then(serde_json::Value::as_u64) {
                    let count = data
                        .get("did")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|s| s.strip_prefix("Added "))
                        .and_then(|s| s.split_whitespace().next())
                        .and_then(|n| n.parse::<u32>().ok())
                        .unwrap_or(1)
                        .max(1);
                    parts.page_editor_select_after(TabId(tab as u32), asked.at.saturating_sub(1), count);
                }
            }
            (Err(_), Some(error)) => {
                if let Some(words) = person::session_words(error) {
                    parts.say(format!("Couldn't update pages: {words}"));
                }
            }
            (Err(_), None) => {}
        },
        _ => {}
    }
}

fn crop_row<'a>(parts: &super::row_parts::RowParts<'a>, kind: menus::CropAction) -> super::menu_rows::Row<'a> {
    let editor = parts.page_editor();
    // Always pin the originating shown tab — including for Apply All — so a concurrent tab switch
    // cannot apply Tab A's resolved ISO size or orientation onto every page of Tab B (Astra Round 1 S8).
    let origin_tab = parts.published(|p| Some(TabId(p.reader.shown_tab))).filter(|id| id.0 != 0);
    let (tab, pages) = if crate::page_editor::crop_apply_all(editor) {
        (origin_tab.map_or(recto_agent::TabRef::Active, recto_agent::TabRef::Id), "all".into())
    } else {
        origin_tab
            .and_then(|id| editor.selected_pages_spec(id).map(|spec| (recto_agent::TabRef::Id(id), spec)))
            .unwrap_or_else(|| (origin_tab.map_or(recto_agent::TabRef::Active, recto_agent::TabRef::Id), String::new()))
    };
    let mut cmd = recto_agent::commands::page_box::PageBox {
        tab,
        pages,
        fit_content: false,
        margin: None,
        swap_orientation: false,
        preset: None,
        reset: false,
        r#box: None,
        inset: None,
        shift: None,
    };
    match kind {
        menus::CropAction::FitContent => {
            cmd.fit_content = true;
            cmd.margin = Some(crate::page_box_ui::DEFAULT_FIT_MARGIN_PT.to_string());
        }
        menus::CropAction::Portrait | menus::CropAction::Landscape | menus::CropAction::SizeA5 | menus::CropAction::SizeA4 | menus::CropAction::SizeA3 => {
            let Some(preset) = parts.crop_preset(origin_tab, kind) else {
                return super::menu_rows::Row::Nothing;
            };
            cmd.preset = Some(preset.into());
        }
        menus::CropAction::SwapOrientation => cmd.swap_orientation = true,
        menus::CropAction::Reset => cmd.reset = true,
    }
    super::menu_rows::Row::Command {
        command: cmd.into(),
        when_run: Some(crop_pages_now),
        host: HostAction::None,
    }
}

/// **Editing's menu ids** ([`super::menu_rows`]): Rotate, Undo, Redo, Clear History, Edit Mode enter/toggle/Done,
/// Paste, Blank Page, Duplicate, Delete, and Move Up/Down.
pub fn row<'a>(parts: &super::row_parts::RowParts<'a>, asked: &super::menu_rows::Asked<'_>) -> Option<super::menu_rows::Row<'a>> {
    use super::menu_rows::{Agents, Row};
    let active = || recto_agent::TabRef::Active;
    Some(match asked.action.as_ref()? {
        menus::Action::Rotate(turns) => {
            let editor = parts.page_editor();
            let (tab, pages) = if editor.is_focused() || editor.has_multi_selection() {
                parts
                    .published(|p| p.reader.edit_mode.then_some(TabId(p.reader.shown_tab)))
                    .filter(|id| id.0 != 0)
                    .and_then(|id| editor.selected_pages_spec(id).map(|spec| (recto_agent::TabRef::Id(id), spec)))
                    .unwrap_or_else(|| (active(), "all".into()))
            } else {
                (active(), "all".into())
            };
            Row::Command {
                command: rotate(tab, *turns, pages),
                when_run: Some(rotate_pages_now),
                host: HostAction::None,
            }
        }
        menus::Action::Undo => Row::command(Undo { tab: active() }),
        menus::Action::Redo => Row::command(Redo { tab: active() }),
        menus::Action::ClearEditHistory => Row::command(ClearHistory { tab: active() }),
        menus::Action::LeaveEditMode => Row::command(EditMode { set: OnOff::Off }),
        menus::Action::EnterEditMode => Row::command(EditMode { set: OnOff::On }),
        menus::Action::ToggleEditMode => Row::Command {
            command: EditMode { set: OnOff::On }.into(),
            when_run: Some(toggle_edit_mode_now),
            host: HostAction::None,
        },
        menus::Action::EditTool(tool) => Row::command(AgentEditTool { tool: *tool }),
        menus::Action::Paste => {
            let parts = *parts;
            Row::window("the person's page clipboard", Agents::ItsOwn("page paste"), move || {
                if let Some(cmd) = parts.page_editor().paste_command(None) {
                    parts.person().submit(cmd);
                }
                HostAction::None
            })
        }
        menus::Action::PageBlank => match parts.page_editor().blank_command(None) {
            Some(cmd) => Row::Command {
                command: cmd,
                when_run: Some(blank_after_now),
                host: HostAction::None,
            },
            None => Row::Command {
                command: PageBlank { tab: active(), at: 0 }.into(),
                when_run: Some(blank_after_now),
                host: HostAction::None,
            },
        },
        menus::Action::PageDuplicate => match parts.page_editor().duplicate_command(None) {
            Some(cmd) => Row::Command {
                command: cmd,
                when_run: Some(guard_edit_mode_place),
                host: HostAction::None,
            },
            None => Row::Nothing,
        },
        menus::Action::PageDelete => match parts.page_editor().delete_command(None) {
            Some(cmd) => Row::Command {
                command: cmd,
                when_run: Some(guard_edit_mode_place),
                host: HostAction::None,
            },
            None => Row::Nothing,
        },
        menus::Action::PageMoveStep(delta) => match parts.page_editor().move_step_command(None, *delta) {
            Some(cmd) => Row::Command {
                command: cmd,
                when_run: Some(guard_edit_mode_place),
                host: HostAction::None,
            },
            None => Row::Nothing,
        },
        menus::Action::PageInsertImage => {
            let parts = *parts;
            Row::window("system image open panel", Agents::ItsOwn("page insert-image"), move || {
                crate::page_editor::request_dialog(parts.page_editor(), "insert_image", None);
                parts.reconcile();
                parts.tell_host();
                HostAction::None
            })
        }
        menus::Action::PageExtract => {
            let parts = *parts;
            Row::window("system extract save panel", Agents::ItsOwn("page extract"), move || {
                crate::page_editor::request_dialog(parts.page_editor(), "extract", None);
                parts.reconcile();
                parts.tell_host();
                HostAction::None
            })
        }
        menus::Action::CropApplyAll => {
            let parts = *parts;
            Row::window("crop tool apply-to-all toggle", Agents::AT_FULL, move || {
                crate::page_editor::toggle_crop_apply_all(parts.page_editor());
                parts.reconcile();
                parts.tell_host();
                HostAction::None
            })
        }
        menus::Action::InsertTextBox => {
            let parts = *parts;
            let origin_tab = parts.published(|p| Some(TabId(p.reader.shown_tab))).filter(|id| id.0 != 0);
            let cmd = AgentEditTool {
                tool: recto_session::EditTool::Text,
            };
            Row::own_way(cmd.clone(), "arm click/drag text-box placement while entering Text tool", move || {
                if let Some(tab) = origin_tab {
                    crate::page_editor::request_place_box(parts.page_editor(), tab);
                }
                parts.person().submit(cmd.into());
                HostAction::None
            })
        }
        menus::Action::Crop(kind) => crop_row(parts, *kind),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::controls::UiAction;
    use crate::core::headless::withheld_events::{person_unlocks, protected};
    use crate::testkit::headless::Disk;

    /// Failure (Astra M2 Round 5 #4 & Round 6 #2): a concurrent tab switch between capturing a pinned
    /// selection/insertion and executing `rotate_pages_now` / `blank_after_now` on the session thread rewrites
    /// the command's tab or checks authority against the newly active tab; or exiting Edit Mode lets a captured
    /// selection bypass the withheld-place check.
    #[test]
    fn pinned_rotate_and_blank_preserve_originating_tab_across_tab_switch() {
        let disk = Disk::new();
        let locked = protected(&disk, 5, "Locked");
        let plain = disk.pdf("plain.pdf", 10);
        let active_plain = disk.pdf("active.pdf", 3);
        let app = disk.start();
        app.open(&plain);
        let tab_plain = app.core().host.session.with_session(|s| s.tabs().active()).expect("plain tab");
        person_unlocks(&app, &locked);
        let tab_locked = app.core().host.session.with_session(|s| s.tabs().active()).expect("locked tab");
        // Sync plain beside locked and scroll locked so `tab_plain`'s place becomes and stays withheld for agents.
        let plain_row = app.tabs().into_iter().find(|row| row.tab == tab_plain.0).expect("plain row");
        app.act(UiAction::Row { row: plain_row, adding: true });
        app.act(UiAction::PaneRead { tab: tab_locked.0 });
        app.settle();
        app.act(UiAction::Menu { id: "compare.synced".into() });
        app.settle();
        let inner = std::sync::Arc::clone(app.core());
        let pane = (0..inner.panes.count())
            .find(|pane| inner.panes.tab_of(*pane) == Some(tab_locked))
            .expect("locked pane");
        let engine = inner.panes.engine(&inner.engine, pane).expect("locked engine");
        let place = || engine.places().1.into_iter().find(|(id, _)| *id == tab_locked.0).expect("place").1;
        let at = place();
        let vp = |y: f64, mag: f64| recto_reader::Viewport {
            y,
            magnification: mag,
            backing: 2.0,
            scrolled_to: u64::MAX - 1,
            ..recto_reader::Viewport::default()
        };
        drop(inner.panes.viewport(&inner.engine, pane, false, vp(at.y, at.magnification)));
        let at = place();
        drop(inner.panes.viewport(&inner.engine, pane, true, vp(at.y + at.document_height, at.magnification)));
        app.settle();
        // Open an unrestricted active tab so `session.tabs().active()` differs from both `tab_locked` and `tab_plain`.
        app.open(&active_plain);
        let tab_active = app.core().host.session.with_session(|s| s.tabs().active()).expect("active tab");
        assert_ne!(tab_active, tab_locked);
        assert_ne!(tab_active, tab_plain);
        app.act(UiAction::Menu { id: "edit_mode.enter".into() });
        app.settle();
        let control = Actor::Agent(recto_agent::Level::Control);
        app.core().host.session.with_session(|session| {
            assert_eq!(session.tabs().active(), Some(tab_active), "tab_active is active");
            assert!(session.tabs().withheld_from_agents(tab_locked), "tab_locked must be protected");
            assert!(
                recto_agent::place::refuses(session, control, recto_agent::commands::FromPlace::Place, tab_plain),
                "tab_plain must have a withheld place"
            );
            assert!(
                !recto_agent::place::refuses(session, control, recto_agent::commands::FromPlace::Place, tab_active),
                "tab_active must not be withheld"
            );
            // Person's pinned commands stay on `tab_locked`, not active `tab_active`.
            let rotated = rotate_pages_now(session, Actor::Person, rotate(recto_agent::TabRef::Id(tab_locked), 1, "2".into())).expect("pinned rotate succeeds");
            match rotated {
                Command::Edit(Edit::PageRotate(cmd)) => {
                    assert_eq!(cmd.tab, recto_agent::TabRef::Id(tab_locked), "rotate must stay pinned");
                    assert_eq!(cmd.pages, "2");
                }
                other => panic!("unexpected command: {other:?}"),
            }
            let blanked = blank_after_now(
                session,
                Actor::Person,
                PageBlank {
                    tab: recto_agent::TabRef::Id(tab_locked),
                    at: 2,
                }
                .into(),
            )
            .expect("pinned blank succeeds");
            match blanked {
                Command::Edit(Edit::PageBlank(cmd)) => {
                    assert_eq!(cmd.tab, recto_agent::TabRef::Id(tab_locked), "blank must stay pinned");
                    assert_eq!(cmd.at, 2);
                }
                other => panic!("unexpected command: {other:?}"),
            }
            // Agent's pinned commands on protected `tab_locked` MUST refuse even though plain `tab_active` is active.
            let rot_err = rotate_pages_now(session, control, rotate(recto_agent::TabRef::Id(tab_locked), 1, "2".into())).unwrap_err();
            assert_eq!(rot_err.code, recto_agent::Code::PROTECTED);
            let blank_err = blank_after_now(
                session,
                control,
                PageBlank {
                    tab: recto_agent::TabRef::Id(tab_locked),
                    at: 2,
                }
                .into(),
            )
            .unwrap_err();
            assert_eq!(blank_err.code, recto_agent::Code::PROTECTED);
        });
        // Exit Edit Mode: a captured selection on withheld-place `tab_plain` MUST STILL be refused for agents!
        app.act(UiAction::Menu { id: "edit_mode.done".into() });
        app.settle();
        app.core().host.session.with_session(|session| {
            assert!(!session.viewing().edit_mode(), "Edit Mode is now off");
            assert!(
                recto_agent::place::refuses(session, control, recto_agent::commands::FromPlace::Place, tab_plain),
                "tab_plain still has a withheld place"
            );
            let err = rotate_pages_now(session, control, rotate(recto_agent::TabRef::Id(tab_plain), 1, "2".into())).unwrap_err();
            assert_eq!(err.code, recto_agent::Code::PLACE_WITHHELD);
        });
    }
}
