//! End-to-end DocLang (`.dclg` / `.dclx`) → vector PDF compiler.

use crate::archive::{ArchiveError, load_package};
use crate::emit::{EmitOptions, emit_typst};
use crate::limits::Limits;
use crate::world::{MemoryWorld, has_sans_headings};
use crate::xml::{XmlError, parse_doclang};
use typst_layout::PagedDocument;
use typst_pdf::PdfOptions;

/// Result of compiling a DocLang document into a vector PDF.
#[derive(Clone, Debug)]
pub struct CompileResult {
    pub pdf: Vec<u8>,
    pub pages: u32,
    pub formula_count: usize,
    pub formula_fallbacks: usize,
    pub is_archive: bool,
}

/// Why DocLang compilation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompileError {
    Archive(ArchiveError),
    Xml(XmlError),
    TypstCompile(String),
    PdfExport(String),
    PdfTooLarge,
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Archive(e) => write!(f, "{e}"),
            Self::Xml(e) => write!(f, "{e}"),
            Self::TypstCompile(msg) => write!(f, "Typst layout failed: {msg}"),
            Self::PdfExport(msg) => write!(f, "PDF export failed: {msg}"),
            Self::PdfTooLarge => write!(f, "compiled PDF exceeds size limit"),
        }
    }
}

impl std::error::Error for CompileError {}

/// Compiles raw `.dclg` XML or `.dclx` ZIP bytes into a vector PDF under `limits`.
pub fn compile_bytes(bytes: &[u8], limits: &Limits) -> Result<CompileResult, CompileError> {
    let pkg = load_package(bytes, limits).map_err(CompileError::Archive)?;
    let doc = parse_doclang(&pkg.xml, limits).map_err(CompileError::Xml)?;

    let sans = has_sans_headings();
    let opts = EmitOptions {
        has_sans_headings: sans,
        ..EmitOptions::default()
    };

    let emitted = emit_typst(&doc, &pkg.assets, limits, &opts);
    let world = MemoryWorld::new(emitted.source, &pkg.assets);
    let warned = typst::compile::<PagedDocument>(&world);

    let (paged, formula_count, formula_fallbacks) = match warned.output {
        Ok(paged) => (paged, emitted.formula_count, emitted.formula_fallbacks),
        Err(first_errs) if emitted.formula_count > 0 => {
            // If an exotic LaTeX formula failed Typst evaluation, retry cleanly with formulas rendered as italic text.
            let fallback_opts = EmitOptions {
                all_formulas_fallback: true,
                has_sans_headings: sans,
                ..EmitOptions::default()
            };
            let emitted2 = emit_typst(&doc, &pkg.assets, limits, &fallback_opts);
            let world2 = MemoryWorld::new(emitted2.source, &pkg.assets);
            match typst::compile::<PagedDocument>(&world2).output {
                Ok(paged) => (paged, emitted2.formula_count, emitted2.formula_fallbacks),
                Err(_) => {
                    let msg = first_errs.iter().take(3).map(|d| d.message.as_str()).collect::<Vec<_>>().join("; ");
                    return Err(CompileError::TypstCompile(msg));
                }
            }
        }
        Err(errs) => {
            let msg = errs.iter().take(3).map(|d| d.message.as_str()).collect::<Vec<_>>().join("; ");
            return Err(CompileError::TypstCompile(msg));
        }
    };

    let pdf_opts = PdfOptions::default();
    let pdf = typst_pdf::pdf(&paged, &pdf_opts).map_err(|errs| {
        let msg = errs.iter().take(3).map(|d| d.message.as_str()).collect::<Vec<_>>().join("; ");
        CompileError::PdfExport(msg)
    })?;

    if pdf.len() > limits.max_pdf_bytes {
        return Err(CompileError::PdfTooLarge);
    }

    let pages = u32::try_from(paged.pages().len()).unwrap_or(u32::MAX);
    Ok(CompileResult {
        pdf,
        pages,
        formula_count,
        formula_fallbacks,
        is_archive: pkg.is_archive,
    })
}
