//! **Edit Mode M5 `page insert-image` command:** inserts a PNG or JPEG image as a new page
//! (at the document's median page size preserving aspect ratio, or exact image size).

use super::{Cmd, Cx, row_access};
use crate::Code;
use crate::actor::Stake;
use crate::human::edit_state;
use crate::page_clipboard::PinnedTarget;
use crate::table::{Access, Arg, BASE, GROUP_EDIT, Kind, Spec, TAB};
use crate::{AgentError, Level, Runs, SessionAccess, TabRef, edit_state_json, edits_changed, exit, select, with_place_note};
use recto_core::image_page::{IMAGE_PAGE_PREFIX, ImagePageFit, MAX_IMAGE_FILE_BYTES, image_bytes_to_pdf};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read as _, Write as _};
use std::path::PathBuf;

/// Inserts a PNG or JPEG image as a new standalone page into the open PDF.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageInsertImage {
    #[serde(default)]
    pub tab: TabRef,
    pub path: PathBuf,
    #[serde(default)]
    pub at: Option<u32>,
    #[serde(default)]
    pub fit: Option<String>,
}

impl Cmd for PageInsertImage {
    const TAG: &'static str = "page_insert_image";
    const ROWS: &'static [Spec] = ROWS_PAGE_INSERT_IMAGE;
    const DRAWS: bool = false;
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
        json!({
            "tab": super::log_tab(&self.tab),
            "file": crate::file_label(&self.path),
            "at": self.at,
            "fit": self.fit.as_deref().unwrap_or("median"),
        })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let fit_mode = match self.fit.as_deref().unwrap_or("median") {
            "median" => true,
            "image" => false,
            other => {
                return Err(AgentError::new(
                    Code::USAGE,
                    format!("`{}` isn't a valid image fit mode. Choose `median` or `image`.", recto_core::clean_line(other)),
                    exit::USAGE,
                ));
            }
        };
        // Retain the resolved path from the shared file wall (blocks `/dev`, private managed paths, and enforces
        // quiet-run confinement without re-resolving a mutable path spelling later — Astra M5 S6).
        let resolved_image_path = crate::file_wall::to_read(cx.access, &self.path)?.into_owned();

        // Snapshot target tab & median-page inputs under lock (including staged page-box edits — Astra M5 S9).
        let (pinned, insert_at, median_inputs) = cx.access.with(|s| {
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
            let at = match self.at {
                None => count,
                Some(0) => return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "Pages are numbered from 1.", exit::FAILED)),
                Some(p) if p > count + 1 => {
                    return Err(AgentError::new(
                        Code::PAGE_OUT_OF_RANGE,
                        "That page position is past the end of the document.",
                        exit::FAILED,
                    ));
                }
                Some(p) => p - 1,
            };
            let own_path = s
                .tabs()
                .path_of(id)
                .ok_or_else(|| AgentError::new(Code::OUTSIDE_QUIET_RUN, recto_session::confined::OUTSIDE_WORDS, exit::FAILED))?;
            let own_stamp = s.tabs().own_stamp(id);
            let pinned = PinnedTarget::capture(s, id);
            let (slots, added) = collect_median_slots(s.lists().get(id), count);
            Ok::<_, AgentError>((pinned, at, (own_path, own_stamp, slots, added)))
        })?;

        let own_pw = median_inputs
            .1
            .and_then(|st| cx.access.persons_keys(cx.actor).and_then(|k| k.for_identity((st.device, st.inode))));
        let result = read_and_build_image_pdf(&resolved_image_path, fit_mode, median_inputs, own_pw.as_deref())?;
        let clipboard = cx.access.page_clipboard().ok_or_else(super::needs_server)?;
        let (pkg_path, pin) = clipboard.next_managed_path(cx.access, IMAGE_PAGE_PREFIX.trim_end_matches('-'))?;
        let stamp = publish_private_image_package(&pkg_path, &result.pdf_bytes)?;

        let commit_res = cx.access.with(|s| {
            if !pinned.matches(s) {
                return Err(AgentError::new(
                    Code::BUSY,
                    "The document changed while preparing the image page, so nothing was inserted.",
                    exit::BUSY,
                ));
            }
            if !cx.actor.sees_protected() && s.tabs().withheld_from_agents(pinned.tab) {
                return Err(crate::protected_refusal());
            }
            cx.actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(pinned.tab))?;
            cx.actor.note_who_edits(s);
            recto_session::insert_managed_pdf_with_facts(s, pinned.tab, cx.actor.author(), insert_at, &pkg_path, 1, Some(stamp))?;
            cx.events.push(edits_changed(s, pinned.tab));
            let state = edit_state_json(s, cx.actor, pinned.tab);
            Ok::<_, AgentError>(with_place_note(
                s,
                cx.actor,
                pinned.tab,
                json!({
                    "tab": pinned.tab.0,
                    "at": insert_at + 1,
                    "page_size_pt": result.page_size_pt,
                    "image_px": [result.image_width_px, result.image_height_px],
                    "edits": state,
                }),
            ))
        });
        match commit_res {
            Ok(data) => {
                // S22: Register package for ephemeral GC & reclaim any unreferenced retired packages off-lock.
                drop(pin);
                clipboard.track_duplicated(pkg_path);
                let to_remove = cx.access.with(|s| clipboard.collect_gc(s));
                crate::page_clipboard::remove_files(to_remove);
                Ok(data)
            }
            Err(err) => {
                drop(pin);
                let _ = std::fs::remove_file(&pkg_path);
                Err(err)
            }
        }
    }
    fn human(data: &Value) -> String {
        let at = data["at"].as_u64().unwrap_or(1);
        format!("Inserted image as page {at}. {}", edit_state(&data["edits"]))
    }
}

pub(crate) type AddedMeta = (u16, PathBuf, Option<recto_platform::FileStamp>);

pub(crate) fn collect_median_slots(edits: Option<&recto_session::edit::PageEdits>, count: u32) -> (Vec<recto_core::blank::MedianSlot>, Vec<AddedMeta>) {
    match edits {
        Some(edits) => (
            edits
                .slots()
                .iter()
                .enumerate()
                .map(|(pos, sl)| {
                    // Keep staged PageBoxEdit separate from synthetic blank so native `/Rotate` and `/UserUnit`
                    // are preserved on real PDF pages (Astra M5 S18).
                    let staged_box_pt = recto_session::edit::page_box::for_position(edits, pos as u32).map(|b| {
                        let v = b.visible_box_pt();
                        [v[2] - v[0], v[3] - v[1]]
                    });
                    let blank_pt = if sl.source == 0 {
                        None
                    } else {
                        edits.added_sources().get(usize::from(sl.source) - 1).and_then(|a| a.blank).map(|sz| sz.to_pt())
                    };
                    recto_core::blank::MedianSlot {
                        source: sl.source,
                        page: sl.page,
                        turns: sl.quarter_turns,
                        blank_pt,
                        staged_box_pt,
                    }
                })
                .collect(),
            edits
                .added_sources()
                .iter()
                .enumerate()
                .map(|(i, a)| ((i + 1) as u16, a.path.to_path_buf(), a.stamp))
                .collect(),
        ),
        None => (
            (0..count)
                .map(|p| recto_core::blank::MedianSlot {
                    source: 0,
                    page: p,
                    turns: 0,
                    blank_pt: None,
                    staged_box_pt: None,
                })
                .collect(),
            Vec::new(),
        ),
    }
}

/// Atomic private write -> `sync_all` -> `hard_link` publish (never removes unowned destination on error — Astra M5 B3).
fn publish_private_image_package(pkg_path: &std::path::Path, bytes: &[u8]) -> Result<recto_platform::FileStamp, AgentError> {
    let tmp_path = pkg_path.with_extension("tmp");
    let mut out = recto_platform::local::open_private_for_writing(&tmp_path, true)
        .map_err(|_| AgentError::new(Code::WRITE_FAILED, "Couldn't write the image page package.", exit::FAILED))?;
    if out.write_all(bytes).is_err() || out.sync_all().is_err() {
        drop(out);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(AgentError::new(Code::WRITE_FAILED, "Couldn't write the image page package.", exit::FAILED));
    }
    drop(out);
    if std::fs::hard_link(&tmp_path, pkg_path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(AgentError::new(Code::WRITE_FAILED, "Couldn't publish the image page package.", exit::FAILED));
    }
    let _ = std::fs::remove_file(&tmp_path);
    recto_platform::file_stamp(pkg_path).map_err(|_| {
        let _ = std::fs::remove_file(pkg_path);
        AgentError::new(Code::WRITE_FAILED, "Couldn't stat the image page package.", exit::FAILED)
    })
}

type MedianInputs = (
    PathBuf,
    Option<recto_platform::FileStamp>,
    Vec<recto_core::blank::MedianSlot>,
    Vec<(u16, PathBuf, Option<recto_platform::FileStamp>)>,
);

fn read_and_build_image_pdf(
    path: &std::path::Path,
    fit_median: bool,
    median_inputs: MedianInputs,
    own_password: Option<&recto_core::Password>,
) -> Result<recto_core::image_page::ImagePdfResult, AgentError> {
    let file =
        recto_platform::document_file::open(path).map_err(|_| AgentError::new(Code::NOT_FOUND, "That image file couldn't be opened.", exit::NOT_FOUND))?;
    let mut raw = Vec::new();
    file.take((MAX_IMAGE_FILE_BYTES as u64) + 1)
        .read_to_end(&mut raw)
        .map_err(|_| AgentError::new(Code::FILE_UNREADABLE, "That image file couldn't be read.", exit::FAILED))?;
    if raw.len() > MAX_IMAGE_FILE_BYTES {
        return Err(AgentError::new(Code::TOO_LARGE, "That image exceeds the 32 MiB size limit.", exit::FAILED));
    }
    let fit = if fit_median {
        let (own_path, own_stamp, slots, added) = median_inputs;
        let mut src_map = std::collections::HashMap::new();
        src_map.insert(
            0u16,
            recto_core::blank::SourceSpec {
                path: own_path.as_path(),
                password: own_password.map(recto_core::Password::bytes),
                expected_stamp: own_stamp,
            },
        );
        for (idx, p, st) in &added {
            src_map.insert(
                *idx,
                recto_core::blank::SourceSpec {
                    path: p.as_path(),
                    password: None,
                    expected_stamp: *st,
                },
            );
        }
        ImagePageFit::Median(recto_core::blank::median_for_slots_with_boxes(&slots, &src_map))
    } else {
        ImagePageFit::Image
    };
    image_bytes_to_pdf(&raw, fit).map_err(|e| AgentError::new(Code::FILE_UNREADABLE, e.to_string(), exit::FAILED))
}

pub(crate) const ROWS_PAGE_INSERT_IMAGE: &[Spec] = &[Spec {
    name: "page insert-image",
    tag: "page_insert_image",
    group: GROUP_EDIT,
    access: Access::At(Level::Control),
    summary: "Inserts a PNG or JPEG image as a new PDF page (centered at the document's median page size or exact image size).",
    args: &[
        Arg {
            key: "path",
            flag: None,
            kind: Kind::Path,
            required: true,
            help: "Absolute path to a PNG or JPEG image (up to 32 MiB).",
        },
        Arg {
            key: "at",
            flag: Some("--at"),
            kind: Kind::Page,
            required: false,
            help: "1-based page position where the image page is inserted (defaults to end).",
        },
        Arg {
            key: "fit",
            flag: Some("--fit"),
            kind: Kind::Choice(&["median", "image"]),
            required: false,
            help: "`median` (default, fits into document's median page size) or `image` (sizes page to image).",
        },
        TAB,
    ],
    data: "`{ tab, at, page_size_pt, image_px, edits }`.",
    examples: &["recto page insert-image /tmp/photo.jpg --at 2"],
    ..BASE
}];
