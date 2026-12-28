//! **Edit Mode M5 `page extract` command:** extracts any disjoint selection of pages from the live
//! edited document into a brand-new standalone PDF (`Full` access).

use super::{Cmd, Cx, row_access};
use crate::page_clipboard;
use crate::table::{Access, Arg, BASE, GROUP_EDIT, Kind, Spec, TAB};
use crate::{AgentError, Level, Runs, SessionAccess, TabRef};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

/// Extracts selected pages from the open edited document into a brand-new standalone PDF.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PageExtract {
    #[serde(default)]
    pub tab: TabRef,
    pub pages: String,
    pub out: PathBuf,
    #[serde(default)]
    pub replace: bool,
}

impl Cmd for PageExtract {
    const TAG: &'static str = "page_extract";
    const ROWS: &'static [Spec] = ROWS_PAGE_EXTRACT;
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
        json!({
            "tab": super::log_tab(&self.tab),
            "pages": crate::clean_range(&self.pages),
            "out": crate::file_label(&self.out),
            "replace": self.replace,
        })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        crate::quiet_files::check_new_file(cx.access, &self.out)?;
        // Resolve the page range & snapshot the tab in ONE atomic session lock so an intervening reorder
        // or insertion can never change which pages the range selects (Astra M5 R3).
        let (tab_id, extracted_pages, bytes) = page_clipboard::extract_selection_spec(cx.access, cx.actor, &self.tab, &self.pages, &self.out, self.replace)?;
        Ok(json!({
            "tab": tab_id.0,
            "pages": extracted_pages,
            "bytes": bytes,
            "out": self.out.display().to_string(),
        }))
    }
    fn human(data: &Value) -> String {
        let n = data["pages"].as_u64().unwrap_or(1);
        let word = if n == 1 { "page" } else { "pages" };
        let out = data["out"].as_str().unwrap_or("file");
        format!("Extracted {n} {word} to {out}.")
    }
}

pub(crate) const ROWS_PAGE_EXTRACT: &[Spec] = &[Spec {
    name: "page extract",
    tag: "page_extract",
    group: GROUP_EDIT,
    access: Access::At(Level::Full),
    summary: "Extracts selected pages (with unsaved edits) into a brand-new standalone PDF without changing the open document.",
    args: &[
        Arg {
            key: "pages",
            flag: None,
            kind: Kind::Text,
            required: true,
            help: "Page number, range, disjoint list (`2,4-6`), or `all`.",
        },
        Arg {
            key: "out",
            flag: Some("--out"),
            kind: Kind::Path,
            required: true,
            help: "Absolute path for the new PDF file.",
        },
        Arg {
            key: "replace",
            flag: Some("--replace"),
            kind: Kind::Switch,
            required: false,
            help: "Overwrite `--out` if it already exists.",
        },
        TAB,
    ],
    data: "`{ tab, pages, bytes, out }`.",
    examples: &["recto page extract 2,4-6 --out /tmp/excerpt.pdf"],
    ..BASE
}];
