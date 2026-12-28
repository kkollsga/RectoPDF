//! **Edit Mode M5 `text-edit add` command (Add Text Box):** places a new editable text box on
//! blank pages, scanned image pages, or regular PDF pages using the shared M3/M4 font, style, and reflow engine.

use super::text_edit::{ExpectedPageTarget, parse_style_override};
use super::{Cmd, Cx, row_access};
use crate::Code;
use crate::actor::Stake;
use crate::human::edit_state;
use crate::page_clipboard::PinnedTarget;
use crate::table::{Access, Arg, BASE, GROUP_EDIT, Kind, PAGE, Spec, TAB};
use crate::{AgentError, Level, Runs, SessionAccess, TabRef, edit_state_json, edits_changed, exit, one_based, select};
use recto_core::text_edit::{MAX_EDIT_TEXT_BYTES, TextEditError, is_added_block_id, make_added_block_id, preview_added_text_box_with_clip, rect_to_tenths};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn allocate_added_block_id(edits: Option<&recto_session::edit::PageEdits>, pos: u32, rect_tenths: [i32; 4], override_id: Option<&str>) -> String {
    if let Some(id) = override_id {
        return id.to_owned();
    }
    let existing_added: Vec<String> = edits
        .map(|e| {
            recto_session::edit::text::staged_replacements_for_position(e, pos)
                .into_iter()
                .filter(|r| r.added_rect.is_some())
                .map(|r| r.block_id)
                .collect()
        })
        .unwrap_or_default();
    let mut seq = existing_added.len() as u64 + 1;
    loop {
        let candidate = make_added_block_id(rect_tenths, seq);
        if !existing_added.contains(&candidate) {
            return candidate;
        }
        seq += 1;
    }
}

fn open_verified_add_reader(
    path: &std::path::Path,
    stamp: Option<recto_platform::FileStamp>,
    blank_pt: Option<[f32; 2]>,
    keys: Option<&crate::keys::PersonsKeys>,
) -> Result<recto_core::page_id::IndexedReader, AgentError> {
    if let Some([w, h]) = blank_pt {
        let p = recto_core::blank::materialize_blank(w, h).map_err(|_| AgentError::new(Code::WRITE_FAILED, "Couldn't read blank page.", exit::FAILED))?;
        return recto_core::save::open_for_save_with_password(&p, None).map_err(|e| AgentError::new(Code::lower(e.code()), e.message(), exit::FAILED));
    }
    let file = recto_platform::document_file::open(path).map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "This PDF couldn't be opened.", exit::FAILED))?;
    if let Some(expected) = stamp {
        let opened =
            recto_platform::open_file_stamp(&file).map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "This PDF couldn't be checked.", exit::FAILED))?;
        if !opened.same_contents(expected) || opened.inode != expected.inode || opened.device != expected.device {
            return Err(AgentError::new(
                Code::CHANGED,
                "The PDF file changed on disk, so the text box wasn't added.",
                exit::FAILED,
            ));
        }
    }
    let pw = stamp.and_then(|st| keys.and_then(|k| k.for_identity((st.device, st.inode))));
    recto_core::save::open_file_for_save_with_password(file, pw.as_deref().map(recto_core::Password::bytes))
        .map_err(|e| AgentError::new(Code::lower(e.code()), e.message(), exit::FAILED))
}

fn parse_rect_tenths(raw: &str) -> Result<[i32; 4], AgentError> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(AgentError::new(
            Code::USAGE,
            "`--rect` needs 4 comma-separated PDF point coordinates `x0,y0,x1,y1`.",
            exit::USAGE,
        ));
    }
    let mut vals = [0.0f32; 4];
    for (i, p) in parts.iter().enumerate() {
        let v: f32 = p
            .parse()
            .map_err(|_| AgentError::new(Code::USAGE, "`--rect` contains an invalid number.", exit::USAGE))?;
        if !v.is_finite() {
            return Err(AgentError::new(Code::USAGE, "`--rect` values must be finite.", exit::USAGE));
        }
        vals[i] = v;
    }
    let r = recto_core::text_edit::PdfRect::new(vals[0].min(vals[2]), vals[1].min(vals[3]), vals[0].max(vals[2]), vals[1].max(vals[3]));
    Ok(rect_to_tenths(r))
}

/// Adds a new text box onto `page` (blank page, scan, or regular PDF page).
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextEditAdd {
    #[serde(default)]
    pub tab: TabRef,
    pub page: u32,
    pub rect: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Internal UI draft page pin (never serialized on the wire).
    #[serde(skip)]
    pub expected_instance: Option<ExpectedPageTarget>,
    /// Optional existing added-box ID when updating an already-placed text box from the live UI.
    #[serde(skip)]
    pub block_id_override: Option<String>,
}

impl std::fmt::Debug for TextEditAdd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextEditAdd")
            .field("tab", &self.tab)
            .field("page", &self.page)
            .field("rect", &self.rect)
            .field("text", &self.text)
            .field("font", &self.font)
            .field("size", &self.size)
            .field("color", &self.color)
            .finish()
    }
}

impl Cmd for TextEditAdd {
    const TAG: &'static str = "text_edit_add";
    const ROWS: &'static [Spec] = ROWS_TEXT_EDIT_ADD;
    const DRAWS: bool = true;
    const READS_PAGES: bool = true;
    const PROTECTED_OK: bool = false;
    const ABOUT: super::About = super::About::Its;
    const WAITS: bool = true;
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::No
    }
    fn tab(&self) -> Option<&TabRef> {
        Some(&self.tab)
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        // Never log document, typed text, or raw untrusted strings (Rule 6)!
        json!({
            "tab": super::log_tab(&self.tab),
            "page": self.page,
        })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let pos = one_based(self.page)?;
        let rect_tenths = parse_rect_tenths(&self.rect)?;
        if self.text.len() > MAX_EDIT_TEXT_BYTES {
            return Err(AgentError::new(Code::TOO_LARGE, "Text exceeds the 64 KiB per-box limit.", exit::FAILED));
        }
        let style = parse_style_override(self.font.as_deref(), self.size.as_deref(), self.color.as_deref())?;
        if let Some(ref id) = self.block_id_override
            && !is_added_block_id(id)
        {
            return Err(AgentError::new(Code::NO_SUCH_BLOCK, "Invalid added text box ID.", exit::NOT_FOUND));
        }

        let (pinned, source_desc, box_edit, block_id) = cx.access.with(|s| {
            let id = select(s, &self.tab)?;
            if !cx.actor.sees_protected() && s.tabs().withheld_from_agents(id) {
                return Err(crate::protected_refusal());
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            if let Some(refused) = crate::unfit::refusal(s.notices().fit(id), crate::unfit::Asked::Save) {
                return Err(refused);
            }
            let rec = s
                .tabs()
                .tab(id)
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
            if rec.renderer_only {
                return Err(AgentError::new(Code::RENDERER_ONLY, "This PDF can't be edited.", exit::FAILED));
            }
            if rec.is_doclang() {
                return Err(AgentError::new(Code::DOCLANG_READ_ONLY, "This document isn't a PDF yet.", exit::FAILED));
            }
            let count = s.pages().count(id);
            if pos >= count {
                return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED));
            }
            // B7: Honor `expected_instance` so an in-flight UI draft can NEVER land on a different logical page!
            if let Some(expected) = self.expected_instance
                && !expected.matches_at(s, id, pos)
            {
                return Err(AgentError::new(
                    Code::CHANGED,
                    "The page moved or changed while editing, so the text box wasn't applied.",
                    exit::FAILED,
                ));
            }
            let own_path = s
                .tabs()
                .path_of(id)
                .ok_or_else(|| AgentError::new(Code::OUTSIDE_QUIET_RUN, recto_session::confined::OUTSIDE_WORDS, exit::FAILED))?;
            let own_stamp = s.tabs().own_stamp(id);
            let pinned = PinnedTarget::capture(s, id);
            let box_edit = s.lists().get(id).and_then(|e| recto_session::edit::page_box::for_position(e, pos));
            let block_id = allocate_added_block_id(s.lists().get(id), pos, rect_tenths, self.block_id_override.as_deref());
            // S10: Never materialize blank files inside the session lock — pass a descriptor out!
            let source_desc = match s.lists().get(id) {
                None => (own_path, own_stamp, pos, None),
                Some(edits) => {
                    let slot = edits.slots()[pos as usize];
                    if slot.source == 0 {
                        (own_path, own_stamp, slot.page, None)
                    } else {
                        let added = &edits.added_sources()[usize::from(slot.source) - 1];
                        (added.path.to_path_buf(), added.stamp, slot.page, added.blank.map(|b| b.to_pt()))
                    }
                }
            };
            Ok::<_, AgentError>((pinned, source_desc, box_edit, block_id))
        })?;

        let (path, stamp, file_page, blank_pt) = source_desc;
        let keys = cx.access.persons_keys(cx.actor);
        let reader = open_verified_add_reader(&path, stamp, blank_pt, keys.as_ref())?;
        let (_block, layout, eff_style) = preview_added_text_box_with_clip(
            &reader,
            file_page as usize,
            block_id.clone(),
            rect_tenths,
            &self.text,
            &style,
            box_edit,
            self.block_id_override.is_some(),
        )
        .map_err(|err| match err {
            TextEditError::Overflow { .. } => AgentError::new(Code::TEXT_EDIT_OVERFLOW, err.to_string(), exit::FAILED),
            other => AgentError::new(Code::TEXT_BLOCK_NOT_EDITABLE, other.to_string(), exit::FAILED),
        })?;

        let new_text = (!self.text.is_empty()).then(|| self.text.clone());
        let (changed, state) = cx.access.with(|s| {
            if !pinned.matches(s) {
                return Err(AgentError::new(
                    Code::BUSY,
                    "The document changed while placing the text box, so nothing was added.",
                    exit::BUSY,
                ));
            }
            if !cx.actor.sees_protected() && s.tabs().withheld_from_agents(pinned.tab) {
                return Err(crate::protected_refusal());
            }
            if let Some(expected) = self.expected_instance
                && !expected.matches_at(s, pinned.tab, pos)
            {
                return Err(AgentError::new(
                    Code::CHANGED,
                    "The page moved or changed while editing, so the text box wasn't applied.",
                    exit::FAILED,
                ));
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(pinned.tab))?;
            cx.actor.note_who_edits(s);
            let mut changed = false;
            s.edit_pages_as(pinned.tab, cx.actor.author(), |edits| {
                changed = edits.add_text_box(pos, block_id.clone(), rect_tenths, new_text, eff_style)?;
                Ok(())
            })
            .map_err(AgentError::from)?;
            if changed {
                cx.events.push(edits_changed(s, pinned.tab));
            }
            Ok::<_, AgentError>((changed, edit_state_json(s, cx.actor, pinned.tab)))
        })?;
        Ok(json!({
            "tab": pinned.tab.0,
            "page": pos + 1,
            "block": block_id,
            "lines": layout.lines.len(),
            "uses_fallback_font": layout.uses_fallback_font,
            "changed": changed,
            "edits": state,
        }))
    }
    fn human(data: &Value) -> String {
        let page = data["page"].as_u64().unwrap_or(1);
        let id = data["block"].as_str().unwrap_or("box");
        format!("Placed text box {id} on page {page}. {}", edit_state(&data["edits"]))
    }
}

pub(crate) const ROWS_TEXT_EDIT_ADD: &[Spec] = &[Spec {
    name: "text-edit add",
    tag: "text_edit_add",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Places a new editable text box onto a blank page, scan, or regular PDF page.",
    args: &[
        PAGE,
        Arg {
            key: "rect",
            flag: Some("--rect"),
            kind: Kind::Text,
            required: true,
            help: "Bounding box `x0,y0,x1,y1` in PDF user-space points.",
        },
        Arg {
            key: "text",
            flag: Some("--text"),
            kind: Kind::Text,
            required: true,
            help: "Text to place inside the new text box.",
        },
        Arg {
            key: "font",
            flag: Some("--font"),
            kind: Kind::Text,
            required: false,
            help: "Optional font ID (embedded PDF font, `std14:<Name>`, or `bundled:Tuffy`).",
        },
        Arg {
            key: "size",
            flag: Some("--size"),
            kind: Kind::Text,
            required: false,
            help: "Optional font size in points (`4..=144`, defaults to `12`).",
        },
        Arg {
            key: "color",
            flag: Some("--color"),
            kind: Kind::Text,
            required: false,
            help: "Optional 6-digit hex RGB colour such as `#1E40AF`.",
        },
        TAB,
    ],
    data: "`{ tab, page, block, lines, uses_fallback_font, changed, edits }`.",
    examples: &["recto text-edit add --page 1 --rect 72,620,420,720 --text \"Notes\""],
    ..BASE
}];
