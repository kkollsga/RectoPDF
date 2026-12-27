//! DocLang document export (`export pdf`): writes a `.dclg` or `.dclx` tab out as a standalone vector PDF.

use super::{Cmd, Cx, row_access};
use crate::human::{bytes, count, duration, number, text};
use crate::table::{Arg, BASE, GROUP_READ, Kind, Spec, TAB};
use crate::{Access, AgentError, Code, Level, Runs, SessionAccess, TabRef, exit, render, select};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

/// Writes a DocLang document (`.dclg` / `.dclx`) out as a new standalone vector PDF file. Never overwrites an existing file.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExportPdf {
    #[serde(default)]
    pub tab: TabRef,
    pub out: PathBuf,
}

impl Cmd for ExportPdf {
    const TAG: &'static str = "export_pdf";
    const ROWS: &'static [Spec] = ROWS_EXPORT_PDF;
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
        json!({ "tab": super::log_tab(&self.tab), "untrusted": super::log_file(&self.out) })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let Self { tab, out } = self;
        let access = cx.access;
        crate::quiet_files::check_new_file(access, out)?;
        crate::saving::check_export_path(out, &["pdf"], "PDF")?;
        if std::fs::symlink_metadata(out).is_ok() {
            return Err(render::output_exists());
        }
        let (id, path, is_doclang) = access.with(|s| {
            let id = select(s, tab)?;
            let record = s
                .tabs()
                .tab(id)
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
            let path = s
                .tabs()
                .path_of(id)
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
            Ok::<_, AgentError>((id, path, record.is_doclang()))
        })?;
        if !is_doclang {
            return Err(AgentError::new(
                Code::NOT_DOCLANG,
                "That tab isn't a DocLang document. Only `.dclg` and `.dclx` tabs export this way.",
                exit::USAGE,
            ));
        }
        let started = std::time::Instant::now();
        let cached = recto_render_service::doclang::cached_pdf_path(&path)
            .map_err(|err| {
                AgentError::new(
                    Code::WRITE_FAILED,
                    format!("The DocLang document couldn't be compiled to PDF ({}).", err.detail()),
                    exit::FAILED,
                )
            })?
            .ok_or_else(|| AgentError::new(Code::NOT_DOCLANG, "That file is no longer a DocLang document.", exit::FAILED))?;
        let facts = recto_core::inspect(&cached).map_err(|_| AgentError::new(Code::WRITE_FAILED, "The compiled PDF couldn't be verified.", exit::FAILED))?;
        // Copy into a temp file beside `out` and publish atomically without overwriting anything (Rule 5).
        let (temp, mut dst) = render::OwnTemp::create(out)?;
        let bytes = (|| -> std::io::Result<u64> {
            let mut src = recto_platform::document_file::open_regular(&cached).map_err(|_| std::io::Error::other("cached pdf unavailable"))?;
            let n = std::io::copy(&mut src, &mut dst)?;
            dst.sync_all()?;
            Ok(n)
        })()
        .map_err(|_| AgentError::new(Code::WRITE_FAILED, "The PDF couldn't be written there.", exit::FAILED))?;
        drop(dst);
        render::publish_picture(&temp.path, out)?;
        drop(temp);
        Ok(json!({
            "tab": id.0,
            "out": out,
            "pages": facts.page_count,
            "bytes": bytes,
            "took_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }))
    }
    fn human(data: &Value) -> String {
        format!(
            "Exported {} to {} in {} ({}).",
            count(number(&data["pages"]), "page", "pages"),
            text(&data["out"]),
            duration(number(&data["took_ms"])),
            bytes(number(&data["bytes"])),
        )
    }
}

pub(crate) const ROWS_EXPORT_PDF: &[Spec] = &[Spec {
    name: "export pdf",
    tag: "export_pdf",
    group: GROUP_READ,
    access: Access::At(Level::Full),
    summary: "Exports a DocLang document (`.dclg` or `.dclx`) to a new vector PDF file, with selectable text, tables, math, figures and outline. Never replaces an existing file.",
    args: &[
        Arg {
            key: "out",
            flag: Some("--out"),
            kind: Kind::Path,
            required: true,
            help: "A new file ending in `.pdf`.",
        },
        TAB,
    ],
    data: "`{ tab, out, pages, bytes, took_ms }`.",
    examples: &[
        "recto export pdf --out document.pdf",
        "recto export pdf --tab report --out /tmp/report.pdf --json",
    ],
    client_wait_s: 600,
    ..BASE
}];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Actor, Command, execute};
    use recto_session::{DocLoader, Session};
    use std::sync::Mutex;

    fn sample_dclg(heading: &str, body: &str) -> String {
        format!(
            r#"<doclang version="0.11">
  <heading level="1">{heading}</heading>
  <text>{body}</text>
  <table>
    <ched/>Metric<ched/>Value<nl/>
    <fcel/>Speed<fcel/>38 ms<nl/>
  </table>
  <formula>E = mc^2</formula>
</doclang>"#
        )
    }

    struct CacheDirGuard(Option<PathBuf>);
    impl Drop for CacheDirGuard {
        fn drop(&mut self) {
            let _ = recto_render_service::doclang::swap_cache_dir(self.0.take());
        }
    }

    /// Failure: opening a `.dclg` file fails, lacks `<heading>` TOC or selectable text, allows in-place
    /// edits/saves, lets an agent below `Full` export a PDF, overwrites an existing PDF, or serves a
    /// stale cached PDF after the source `.dclg` changes on disk.
    #[test]
    fn doclang_open_contents_text_export_refusals_and_cache_invalidation() {
        // Requires the walled `RectoDocLang.app` helper (laid out by `tools/check.sh` into `target/Helpers/`).
        if recto_render_service::doclang::find_helper().is_none() {
            assert!(
                std::env::var_os("CI").is_none() && std::env::var_os("RECTO_REQUIRE_APP").is_none(),
                "walled RectoDocLang.app must be laid out in target/Helpers/"
            );
            eprintln!("skipped: walled RectoDocLang.app not laid out in target/Helpers/");
            return;
        }
        let dir = recto_testpdf::TempDir::new("recto-doclang-d3-");
        let _cache_guard = CacheDirGuard(recto_render_service::doclang::swap_cache_dir(Some(dir.path().join("doclang.noindex"))));

        let dclg_path = dir.path().join("sample.dclg");
        let original = sample_dclg("Quantum Overview", "DocLang native rendering test paragraph.");
        std::fs::write(&dclg_path, &original).unwrap();

        let session = Mutex::new(Session::new(crate::loader::DrawableLoader));

        // 1. Open `.dclg` via `open` command.
        let open_cmd = Command::from(crate::commands::tabs::Open {
            path: dclg_path.clone(),
            page: None,
        });
        let opened = execute(&session, Actor::Person, &open_cmd, &mut Vec::new()).expect("open .dclg");
        assert_eq!(opened["pages"], 1);
        {
            let s = session.lock().unwrap();
            let id = s.tabs().active().unwrap();
            assert!(s.tabs().tab(id).unwrap().is_doclang());
        }

        // 2. Facts & Contents (native TOC from `<heading>`).
        let facts_cmd = Command::from(crate::commands::reading::Facts { tab: TabRef::default() });
        let facts = execute(&session, Actor::Agent(Level::ReadOnly), &facts_cmd, &mut Vec::new()).expect("facts");
        assert_eq!(facts["pdf_version"], recto_core::doclang::DOCLANG_VERSION);
        assert_eq!(facts["structure"], "readable");
        assert_eq!(facts["has_contents"], true);

        let toc_cmd = Command::from(crate::commands::reading::Contents {
            tab: TabRef::default(),
            from: None,
            limit: None,
            depth: None,
            generated: false,
        });
        let toc = execute(&session, Actor::Agent(Level::ReadOnly), &toc_cmd, &mut Vec::new()).expect("contents");
        assert_eq!(toc["available"], true);
        let entries = toc["entries"].as_array().expect("entries array");
        assert!(!entries.is_empty(), "heading must produce outline entry: {toc}");
        assert_eq!(entries[0]["untrusted"]["title"], "Quantum Overview");

        // 3. Text extraction via `RectoRender.app` sees body and table text.
        let text_cmd = Command::from(crate::commands::text::Text {
            tab: TabRef::default(),
            at: crate::commands::locating::PageOrRef::Page(1),
        });
        let page_text = execute(&session, Actor::Agent(Level::ReadOnly), &text_cmd, &mut Vec::new()).expect("text");
        let extracted = page_text["untrusted"]["text"].as_str().unwrap_or("");
        assert!(extracted.contains("Quantum Overview"), "missing heading in text: {extracted}");
        assert!(extracted.contains("DocLang native rendering"), "missing body in text: {extracted}");
        assert!(extracted.contains("38 ms"), "missing OTSL table cell in text: {extracted}");

        // 4. In-place edits and saves are refused with `doclang_read_only`; source bytes never change.
        let rot_cmd = Command::from(crate::commands::editing::PageRotate {
            tab: TabRef::default(),
            pages: "1".into(),
            degrees: 90,
        });
        let rot_err = execute(&session, Actor::Person, &rot_cmd, &mut Vec::new()).unwrap_err();
        assert_eq!(rot_err.code, Code::DOCLANG_READ_ONLY);

        let save_cmd = Command::from(crate::commands::saving::Save {
            tab: TabRef::default(),
            out: None,
            replace: false,
        });
        let save_err = execute(&session, Actor::Person, &save_cmd, &mut Vec::new()).unwrap_err();
        assert_eq!(save_err.code, Code::DOCLANG_READ_ONLY);

        // 5. `export pdf` requires `Full` for agents (refused at Off, ReadOnly, Control).
        let out_pdf = dir.path().join("exported.pdf");
        let export_cmd = Command::from(ExportPdf {
            tab: TabRef::default(),
            out: out_pdf.clone(),
        });
        for low in [Level::Off, Level::ReadOnly, Level::Control] {
            let err = execute(&session, Actor::Agent(low), &export_cmd, &mut Vec::new()).unwrap_err();
            assert_eq!(err.code, Code::PERMISSION_DENIED, "level {low:?} must be refused");
        }
        assert!(!out_pdf.exists());

        // 6. `export pdf` at Full (and Person) succeeds, writes valid PDF with /Outlines, and refuses overwrite.
        let exported = execute(&session, Actor::Agent(Level::Full), &export_cmd, &mut Vec::new()).expect("export pdf");
        assert_eq!(exported["pages"], 1);
        let pdf_bytes = std::fs::read(&out_pdf).expect("exported pdf exists");
        assert!(pdf_bytes.starts_with(b"%PDF-"));
        assert_eq!(recto_core::inspect(&out_pdf).expect("valid pdf").page_count, 1);

        let overwrite_err = execute(&session, Actor::Person, &export_cmd, &mut Vec::new()).unwrap_err();
        assert_eq!(overwrite_err.code, Code::OUTPUT_EXISTS, "export pdf must never overwrite an existing file");

        // 7. Modifying the `.dclg` on disk invalidates cache key and recompiles fresh content.
        let updated = sample_dclg("Updated Second Revision", "Brand new content after edit on disk.");
        std::fs::write(&dclg_path, &updated).unwrap();
        let fresh_facts = crate::loader::DrawableLoader.load(&dclg_path).expect("reload updated .dclg");
        assert_eq!(fresh_facts.toc.title(&fresh_facts.toc.entries()[0]), "Updated Second Revision");

        // 8. `export pdf` refuses a plain PDF tab with `not_doclang`.
        let plain_pdf = dir.path().join("plain.pdf");
        std::fs::write(&plain_pdf, recto_testpdf::pages(&[recto_testpdf::Page::new("hello")])).unwrap();
        let open_pdf = Command::from(crate::commands::tabs::Open { path: plain_pdf, page: None });
        execute(&session, Actor::Person, &open_pdf, &mut Vec::new()).expect("open pdf");
        let bad_export = Command::from(ExportPdf {
            tab: TabRef::default(),
            out: dir.path().join("plain-export.pdf"),
        });
        let err = execute(&session, Actor::Person, &bad_export, &mut Vec::new()).unwrap_err();
        assert_eq!(err.code, Code::NOT_DOCLANG);

        // Source `.dclg` file bytes were never modified by any operation.
        assert_eq!(std::fs::read_to_string(&dclg_path).unwrap(), updated);
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320u32 & 0u32.wrapping_sub(crc & 1));
            }
        }
        !crc
    }

    /// Minimal uncompressed (Stored) ZIP builder for `.dclx` archive tests without adding a dev-dependency.
    fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let len = data.len() as u32;
            let name_bytes = name.as_bytes();
            let nlen = name_bytes.len() as u16;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // Stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&nlen.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// Failure: a `.dclx` ZIP package with an embedded figure fails to open, misses TOC or `search` hits,
    /// fails `export pdf`, or lets `export pdf` write to a non-`.pdf` extension.
    #[test]
    fn doclang_dclx_archive_search_and_extension_refusal() {
        if recto_render_service::doclang::find_helper().is_none() {
            assert!(
                std::env::var_os("CI").is_none() && std::env::var_os("RECTO_REQUIRE_APP").is_none(),
                "walled RectoDocLang.app must be laid out in target/Helpers/"
            );
            return;
        }
        let dir = recto_testpdf::TempDir::new("recto-doclang-dclx-");
        let _cache_guard = CacheDirGuard(recto_render_service::doclang::swap_cache_dir(Some(dir.path().join("doclang.noindex"))));

        // Valid 1x1 red PNG for the archive's embedded figure.
        let png_1x1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
            0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let xml = br#"<doclang version="0.11">
  <heading level="1">Archive Findings</heading>
  <text>Unique needle xylophone42 inside a bundled dclx document.</text>
  <picture src="assets/fig.png"><caption>Sample Figure</caption></picture>
</doclang>"#;
        let dclx_path = dir.path().join("bundle.dclx");
        std::fs::write(&dclx_path, stored_zip(&[("document.xml", xml), ("assets/fig.png", png_1x1)])).unwrap();

        let session = Mutex::new(Session::new(crate::loader::DrawableLoader));
        let open_cmd = Command::from(crate::commands::tabs::Open {
            path: dclx_path.clone(),
            page: None,
        });
        let opened = execute(&session, Actor::Person, &open_cmd, &mut Vec::new()).expect("open .dclx");
        assert_eq!(opened["pages"], 1);

        // Search finds the unique phrase inside the compiled `.dclx`.
        let search_cmd = Command::from(crate::commands::text::Search {
            tab: TabRef::default(),
            query: "xylophone42".into(),
            pages: None,
            limit: None,
            scan: true,
            regex: false,
            rank: false,
            context: None,
        });
        let found = execute(&session, Actor::Agent(Level::ReadOnly), &search_cmd, &mut Vec::new()).expect("search .dclx");
        let hits = found["hits"].as_array().expect("hits array");
        assert!(!hits.is_empty(), "search must find phrase in .dclx: {found}");

        // Reject non-.pdf output extension.
        let bad_ext = Command::from(ExportPdf {
            tab: TabRef::default(),
            out: dir.path().join("wrong.txt"),
        });
        let err = execute(&session, Actor::Person, &bad_ext, &mut Vec::new()).unwrap_err();
        assert_eq!(err.code, Code::BAD_OUTPUT);

        // Export to PDF succeeds and carries the outline.
        let out_pdf = dir.path().join("bundle-out.pdf");
        let export_cmd = Command::from(ExportPdf {
            tab: TabRef::default(),
            out: out_pdf.clone(),
        });
        let exported = execute(&session, Actor::Person, &export_cmd, &mut Vec::new()).expect("export .dclx pdf");
        assert_eq!(exported["pages"], 1);
        let facts = recto_core::inspect(&out_pdf).expect("valid exported pdf");
        assert_eq!(facts.toc.title(&facts.toc.entries()[0]), "Archive Findings");
    }
}
