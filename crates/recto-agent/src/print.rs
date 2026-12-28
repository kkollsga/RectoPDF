//! **Printing** (SPEC section 6, Reading; PLAN phase 3, "Print"). The document's real pages, drawn by PDFium at print resolution through the export path, never the screen's tiles, and written a strip at a time into a new PDF of one picture a page, which the app hands to the system's printing and `recto print --to-pdf` keeps.
//!
//! - **Paper colour never prints** (owner's brief, 2026-11-08): the export path knows nothing of dark or warm paper, so a page is what's in the file.
//! - **Turns print as the edits have them**: a page's unsaved quarter turns go on its page as `/Rotate`, and its picture stays as drawn.
//! - **Streamed and bounded**: one page at a time, each in strips under the export's limits, sharp or refused (owner, 2026-11-07). The host holds one strip, one row and one compressor, whatever the document's length. A page that needs the larger limit waits for the heavy slot, as any export does, so it's for a job thread, never the UI thread.
//! - **Only a new file.** It never writes over anything, least of all the PDF being printed: only the lopdf writers change a document's bytes, and other writers, this one among them, only create new files (AGENTS rule 5).
//! - **A page too large to draw whole at the resolution asked** (A0 at 300 dpi is about 139 Mpx, past the 100 Mpx any export may be) prints at the most it can be, and says so, rather than failing the print.
//! - **A PDF's flag against printing is ignored** (owner, 2026-11-08: "Ignore the flag"): nothing here reads it. A print to a PDF *file* is an export, so a file that asks not to be copied asks "anyway" (owner, the same day), and print to paper never does.
//! - **The person's print never has a name on disk** ([`PrintTo::Window`]): it's written to a file unlinked before its first byte, whose descriptor the
//!   window hands to the system's printing, so the kernel frees it when the window lets it go or the app ends, a crash and a kill included. No path
//!   reaches it in the app: every open of a document by its path goes through the file wall (`recto_platform::document_file`), which refuses `/dev`
//!   and a file with no link, so `/dev/fd/N` doesn't open it again for an agent at any level. What the system then does with it (its spooler's copy, a
//!   Save as PDF) is the system's: `docs/engineering/opening.md`.
//! - **SSD cost.** The app's print is written once to a file with no name and freed when the system's printing is done with it: about 0.3 MB a page of text at 300 dpi and up to about 50 MB a page of a dense map, held to [`MAX_BYTES`] in all. That's one write of what's printed, which the system's own print spooling would make anyway.

use crate::Code;
use crate::TabRef;
use crate::keys::PersonsKeys;
use crate::render::{FileOut, Output, OwnTemp, output_exists, publish_picture};
use crate::{AgentError, Direct, DocLoader, Session, SessionAccess, exit, no_such_page, parse_pages, select, source_changed};
use flate2::{Compression, write::ZlibEncoder};
use recto_proto::BYTES_PER_PIXEL;
use recto_render_service::{
    DocRenderer, ExportRefusal, OutputCaps, PageEvent, Policy, RenderFailure, ServiceConfig, draw_whole_page_sized, fits_at, largest_scale_that_fits,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// The resolution a page prints at when nothing says: what a laser printer and the system's own PDF printing use.
pub const DEFAULT_DPI: u32 = 300;
pub const MIN_DPI: u32 = 72;
pub const MAX_DPI: u32 = 600;
/// The most pages one print takes, past which it says so: a document of millions of pages shouldn't become one print job by accident.
pub const MAX_PAGES: u32 = 10_000;
/// The most one print's file may be. A page of text at 300 dpi is about 0.3 MB and a full-page photo a few MB.
pub const MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// The most files a print keeps a worker open on at once: an edited tab can hold pages from several PDFs, and each worker costs memory.
const MAX_OPEN_FILES: usize = 2;

/// **The renderer a page is printed with:** a worker per file, the most recent kept, as pages of one file usually come together; told which of the
/// file's own highlights the tab has taken out (moved out of `print_with_caps` unchanged but for that, R4.3). Opened with the person's password for a page
/// of the tab's own file, if they typed one for the very file opened ([`key_for`]).
fn renderer_for<'a>(
    open: &'a mut Vec<(PathBuf, DocRenderer)>,
    page: &PrintPage,
    config: &ServiceConfig,
    keys: Option<&PersonsKeys>,
) -> Result<&'a mut DocRenderer, AgentError> {
    let at = match open.iter().position(|(path, _)| *path == page.path) {
        Some(at) => at,
        None => {
            if open.len() >= MAX_OPEN_FILES {
                open.remove(0);
            }
            let doc = crate::render::ask_again::opened_again(|| {
                let file = DocRenderer::open_file(&page.path)?;
                let key = key_for(&file, page, keys);
                DocRenderer::with_file(file, &page.path, key, config.clone(), Policy::default())
            })?;
            open.push((page.path.clone(), doc));
            open.len() - 1
        }
    };
    let doc = &mut open[at].1;
    doc.hidden.draw_for(0, page.hidden.clone());
    Ok(doc)
}

/// **The person's password for a page, if it gets one** (PLAN, "the person can't print a document they opened with its password"): only for a page of
/// the tab's own file, as the page view draws (a page added from another file that needs a password stays unreadable, as on screen), and only the one
/// typed for the very file opened here, by its own identity, so a file put at the path since the person typed it is never given it. The only place a
/// print asks for a key.
pub(crate) fn key_for(file: &File, page: &PrintPage, keys: Option<&PersonsKeys>) -> Option<Arc<recto_core::Password>> {
    keys.filter(|_| page.own)?.for_file(file)
}

/// One page to print: where it really is, its unsaved quarter turns, the file's own highlights its tab has taken out, unsaved, and whether it's from the
/// tab's own file.
#[derive(Clone, Debug, PartialEq)]
pub struct PrintPage {
    pub path: PathBuf,
    /// From 0, in that file.
    pub page: u32,
    pub quarter_turns: u8,
    pub hidden: crate::render::Hidden,
    /// From the tab's own file, a page added from that same file included, rather than another PDF added to it: the page view's rule for which pages
    /// a password typed for the tab reads. Only these are printed with the person's password.
    pub own: bool,
}

/// How a print went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Printed {
    pub pages: u32,
    pub bytes: u64,
    pub worker_peak_bytes: u64,
    /// Starts over in a larger worker, past a memory limit.
    pub heavy_pages: u32,
    /// Pages too large to draw whole at the resolution asked, each printed at the most it can be: the page in the print, from 1, and its resolution.
    pub scaled_down: Vec<(u32, u32)>,
}

impl Printed {
    /// What to tell the reader about pages printed at less than asked, or nothing.
    pub fn scaled_down_note(&self) -> Option<String> {
        match self.scaled_down.as_slice() {
            [] => None,
            [(page, dpi)] => Some(format!(
                "Page {page} is too large to print at full resolution, so it printed at {dpi} dots per inch."
            )),
            pages => Some(format!(
                "{} pages are too large to print at full resolution, so they printed at the most they can be, down to {} dots per inch.",
                pages.len(),
                pages.iter().map(|(_, dpi)| *dpi).min().unwrap_or(0)
            )),
        }
    }
}

/// The resolution a print takes when nothing says, for `recto print`'s default.
pub(crate) fn default_dpi() -> u32 {
    DEFAULT_DPI
}

/// [`print_pages`] on a session in hand, for the app's print.
pub fn print_pages_in<L: DocLoader + Clone>(session: &mut Session<L>, tab: &TabRef, pages: Option<&str>) -> Result<Vec<PrintPage>, AgentError> {
    print_pages(&Direct(RefCell::new(session), None), tab, pages)
}

/// The pages a print takes, as the tab has them, edits and all: each one's file and page there, and its unsaved turn. `pages` is `4`, `4-6` or `4-`, and all of them if left out.
pub fn print_pages<A: SessionAccess>(access: &A, tab: &TabRef, pages: Option<&str>) -> Result<Vec<PrintPage>, AgentError> {
    let range = pages.map(|pages| parse_pages(pages, true)).transpose()?;
    let (own, sources) = access.with(|s| {
        let id = select(s, tab)?;
        let own = s.tabs().path_of(id);
        let total = s.pages().count(id);
        let (start, len) = range.unwrap_or((0, total));
        if start >= total {
            return Err(no_such_page());
        }
        let end = start.saturating_add(len).min(total);
        if end - start > MAX_PAGES {
            return Err(
                AgentError::new(Code::TOO_MANY_PAGES, format!("A print is at most {MAX_PAGES} pages."), exit::FAILED)
                    .then("Print a range of pages at a time, with `--pages`."),
            );
        }
        // Made once and shared by the file's pages (second review of R4.3, SF3).
        let set = crate::highlighting::tab_set(s, id);
        let sources = (start..end)
            .map(|position| {
                let source = s.page_source(id, position).ok_or_else(no_such_page)?;
                let hidden = crate::highlighting::for_page(set.as_ref(), &source);
                Ok((source, hidden))
            })
            .collect::<Result<Vec<_>, AgentError>>()?;
        Ok::<_, AgentError>((own, sources))
    })?;
    sources
        .into_iter()
        .map(|(mut source, hidden)| {
            if !source.is_current() {
                return Err(source_changed(&source.path));
            }
            crate::resolve_page_source(&mut source)?;
            Ok(PrintPage {
                own: own.as_deref() == Some(source.path.as_path()),
                path: source.path,
                page: source.page,
                quarter_turns: source.quarter_turns,
                hidden,
            })
        })
        .collect()
}

/// Whether any file the pages come from asks not to be copied, each file looked at once, by its own flag and with no page read: a print to a PDF file is an export, and asks "anyway" for one.
pub fn any_copy_restricted(pages: &[PrintPage], keys: Option<&PersonsKeys>) -> bool {
    let mut seen: Vec<&Path> = Vec::new();
    pages.iter().any(|page| {
        if seen.contains(&page.path.as_path()) {
            return false;
        }
        seen.push(&page.path);
        copy_restricted(page, keys)
    })
}

/// **A page's file's flag, read with the person's password where the page is printed with it** ([`key_for`]): a file that opens only with its password
/// can't be read without it, and the read without one fails open ("not restricted"), so its flag is read through the file opened, with its key. A read
/// with the key that fails all the same is taken as asking: the person is offered "Print anyway", where failing open would skip it.
pub(crate) fn copy_restricted(page: &PrintPage, keys: Option<&PersonsKeys>) -> bool {
    if let Ok(file) = DocRenderer::open_file(&page.path)
        && let Some(key) = key_for(&file, page, keys)
    {
        return recto_core::copy_restricted_with_password(file, &key).unwrap_or(true);
    }
    crate::extract::is_copy_restricted(&page.path)
}

/// Counts what's written, so offsets for the cross-reference table are known without seeking.
struct Counted<'a, O: Output> {
    out: &'a mut O,
    written: u64,
    cap: u64,
}

impl<O: Output> Write for Counted<'_, O> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.written.saturating_add(data.len() as u64) > self.cap {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.out.write_all(data)?;
        self.written += data.len() as u64;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// A PDF being written: pages of one picture each, as they're drawn. Objects 1 and 2 are the catalogue and the page tree, written last, as only then are the pages known.
struct PdfOut<'a, O: Output> {
    out: Counted<'a, O>,
    offsets: Vec<u64>,
    pages: Vec<u32>,
}

impl<'a, O: Output> PdfOut<'a, O> {
    fn begin(out: &'a mut O, cap: u64) -> io::Result<Self> {
        let mut pdf = Self {
            out: Counted { out, written: 0, cap },
            offsets: vec![0, 0],
            pages: Vec::new(),
        };
        // The binary comment says to anything reading it that this isn't plain text.
        pdf.out.write_all(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(pdf)
    }

    /// Starts the next object, and says its number.
    fn object(&mut self) -> io::Result<u32> {
        self.offsets.push(self.out.written);
        let number = self.offsets.len() as u32;
        writeln!(self.out, "{number} 0 obj")?;
        Ok(number)
    }

    fn finish(mut self) -> io::Result<u64> {
        for (index, body) in [
            (0usize, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
            (
                1,
                format!(
                    "<< /Type /Pages /Count {} /Kids [{}] >>",
                    self.pages.len(),
                    self.pages.iter().map(|page| format!("{page} 0 R")).collect::<Vec<_>>().join(" ")
                ),
            ),
        ] {
            self.offsets[index] = self.out.written;
            write!(self.out, "{} 0 obj\n{body}\nendobj\n", index + 1)?;
        }
        let xref = self.out.written;
        write!(self.out, "xref\n0 {}\n0000000000 65535 f \n", self.offsets.len() + 1)?;
        for offset in &self.offsets {
            writeln!(self.out, "{offset:010} 00000 n ")?;
        }
        write!(
            self.out,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            self.offsets.len() + 1
        )?;
        self.out.flush()?;
        Ok(self.out.written)
    }
}

fn write_failed() -> AgentError {
    AgentError::new(Code::WRITE_FAILED, "The print couldn't be written.", exit::FAILED)
}

fn from_io(error: &io::Error) -> AgentError {
    if error.kind() == io::ErrorKind::FileTooLarge {
        AgentError::new(Code::OUTPUT_TOO_LARGE, "This print would be larger than RectoPDF will write.", exit::FAILED)
    } else {
        write_failed()
    }
}

/// The scale a resolution is, for the renderer: points are 1/72 inch.
pub fn scale_for(dpi: u32) -> f32 {
    dpi as f32 / 72.0
}

/// Prints `pages` into `out` as a PDF, whole or failing. `config` finds the worker, and `keys` are the person's passwords for their own print ([`key_for`]);
/// `progress` hears each page as it's done, and returning false stops the print. Can sleep waiting for the larger limit, so never on a UI thread.
pub(crate) fn print_into<O: Output>(
    (config, keys): (&ServiceConfig, Option<&PersonsKeys>),
    pages: &[PrintPage],
    dpi: u32,
    out: &mut O,
    progress: impl FnMut(u32, u32) -> bool,
) -> Result<Printed, AgentError> {
    print_with_caps((config, keys), pages, dpi, &OutputCaps::default(), out, progress)
}

/// [`print_into`] under these caps, which a test makes small to reach a page too large without drawing 100 Mpx.
fn print_with_caps<O: Output>(
    (config, keys): (&ServiceConfig, Option<&PersonsKeys>),
    pages: &[PrintPage],
    dpi: u32,
    caps: &OutputCaps,
    out: &mut O,
    mut progress: impl FnMut(u32, u32) -> bool,
) -> Result<Printed, AgentError> {
    if !(MIN_DPI..=MAX_DPI).contains(&dpi) {
        return Err(AgentError::new(
            Code::BAD_DPI,
            format!("A print is from {MIN_DPI} to {MAX_DPI} dots per inch."),
            exit::USAGE,
        ));
    }
    if pages.is_empty() {
        return Err(AgentError::new(Code::NO_PAGES, "There are no pages to print.", exit::FAILED));
    }
    if pages.len() > MAX_PAGES as usize {
        return Err(
            AgentError::new(Code::TOO_MANY_PAGES, format!("A print is at most {MAX_PAGES} pages."), exit::FAILED).then("Print a range of pages at a time."),
        );
    }
    let scale = scale_for(dpi);
    let limit = Policy::default().heavy_limit_bytes;
    let mut open: Vec<(PathBuf, DocRenderer)> = Vec::new();
    let mut pdf = PdfOut::begin(out, MAX_BYTES).map_err(|error| from_io(&error))?;
    let mut printed = Printed::default();
    let mut surface = None;
    for (index, page) in pages.iter().enumerate() {
        if !progress(index as u32, pages.len() as u32) {
            return Err(AgentError::new(Code::CANCELLED, "The print was stopped.", exit::FAILED));
        }
        let doc = renderer_for(&mut open, page, config, keys)?;
        // Asked once: the page written says this size, and the drawing goes by the same answer.
        let (width_points, height_points) = doc.page_size(page.page)?;
        let page_scale = if fits_at(width_points, height_points, scale, caps) {
            scale
        } else {
            let most = largest_scale_that_fits(width_points, height_points, caps).ok_or_else(|| {
                AgentError::new(
                    Code::TOO_LARGE_AT_THIS_SCALE,
                    format!(
                        "Page {} is {width_points} x {height_points} points, too large to print at any resolution.",
                        index + 1
                    ),
                    exit::FAILED,
                )
            })?;
            printed.scaled_down.push((index as u32 + 1, (most * 72.0).floor() as u32));
            most
        };
        let restarts_before = doc.stats().heavy_retries;
        let image = pdf.object().map_err(|error| from_io(&error))?;
        let length = image + 1;
        let mut size = None;
        // Compressed into a small buffer that's handed to the file after each strip, so nothing of the page piles up.
        let mut encoder = ZlibEncoder::new(Vec::with_capacity(256 * 1024), Compression::fast());
        let mut sink_error = None;
        let mut row = Vec::new();
        let mut rgb = Vec::new();
        let mut stream_start = 0;
        let counted = &mut pdf.out;
        // The image's dictionary can only be written once its size is known, which `Begin` says, so the stream starts there.
        let drawn = draw_whole_page_sized(doc, page.page, (width_points, height_points), page_scale, 0, caps, &mut surface, |event| {
            let step = (|| -> io::Result<()> {
                match event {
                    PageEvent::Begin { width, height } => {
                        size = Some((width, height));
                        row = vec![0u8; width as usize * BYTES_PER_PIXEL as usize];
                        rgb = vec![0u8; width as usize * 3];
                        write!(
                            counted,
                            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {length} 0 R >>\nstream\n"
                        )?;
                        stream_start = counted.written;
                    }
                    PageEvent::Rows { memory, rect, stride, .. } => {
                        for y in 0..rect.height as usize {
                            // A copy out, never a look in place: the worker still holds this memory, and it isn't trusted.
                            if !memory.copy_out(y * stride as usize, &mut row) {
                                return Err(io::ErrorKind::InvalidData.into());
                            }
                            for (to, from) in rgb.as_chunks_mut::<3>().0.iter_mut().zip(row.as_chunks::<{ BYTES_PER_PIXEL as usize }>().0) {
                                *to = [from[2], from[1], from[0]];
                            }
                            encoder.write_all(&rgb)?;
                        }
                        counted.write_all(encoder.get_ref())?;
                        encoder.get_mut().clear();
                    }
                }
                Ok(())
            })();
            step.map_err(|error| {
                sink_error = Some(from_io(&error));
                RenderFailure::Unavailable
            })
        });
        let drawn = drawn.map_err(|failure| {
            sink_error.take().unwrap_or_else(|| match (failure, size) {
                (
                    RenderFailure::ExportRefused {
                        why: ExportRefusal::TooHeavy, ..
                    },
                    Some(_),
                ) => {
                    let mut error = AgentError::from(failure);
                    error.message = format!(
                        "Page {} wasn't printed, and nothing was written: drawing it needs more than the {} one page may use.",
                        index + 1,
                        crate::human::bytes(limit)
                    );
                    error
                }
                _ => failure.into(),
            })
        })?;
        let rest = encoder.finish().map_err(|error| from_io(&error))?;
        counted.write_all(&rest).map_err(|error| from_io(&error))?;
        let stream_length = counted.written - stream_start;
        counted.write_all(b"\nendstream\nendobj\n").map_err(|error| from_io(&error))?;
        let _ = drawn;
        if pdf.object().map_err(|error| from_io(&error))? != length {
            return Err(write_failed());
        }
        writeln!(pdf.out, "{stream_length}\nendobj").map_err(|error| from_io(&error))?;
        let content = format!("q {width_points} 0 0 {height_points} 0 0 cm /Im Do Q");
        let contents = pdf.object().map_err(|error| from_io(&error))?;
        write!(pdf.out, "<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n", content.len()).map_err(|error| from_io(&error))?;
        let page_object = pdf.object().map_err(|error| from_io(&error))?;
        write!(pdf.out, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width_points} {height_points}] /Rotate {} /Resources << /XObject << /Im {image} 0 R >> >> /Contents {contents} 0 R >>\nendobj\n", u32::from(page.quarter_turns % 4) * 90).map_err(|error| from_io(&error))?;
        pdf.pages.push(page_object);
        printed.pages += 1;
        printed.heavy_pages += u32::from(doc.stats().heavy_retries > restarts_before);
        printed.worker_peak_bytes = printed.worker_peak_bytes.max(doc.stats().peak_footprint_bytes);
    }
    progress(pages.len() as u32, pages.len() as u32);
    printed.bytes = pdf.finish().map_err(|error| from_io(&error))?;
    Ok(printed)
}

/// **The window's own watch over the person's print** ([`crate::SessionAccess::print_watch`]): the line by the page saying how far it's got, with Stop. Given
/// only for the person at the window, so an agent's print shows nothing on the person's window and the person's Stop never stops it. What the print does,
/// and what refuses it, is the command's either way.
pub trait PrintWatch: Send + Sync {
    /// A print of `pages` pages of `tab` is starting. One at a time is the window's, from the person's answer on.
    fn begin(&self, tab: recto_session::TabId, pages: u32);
    /// `done` pages of `of` are printed. False stops the print, as Stop does.
    fn page(&self, done: u32, of: u32) -> bool;
    /// The print's file, whole, with no name ([`PrintTo::Window`]): the window's, to hand to the system's printing, and to let go when that's done with it.
    /// Called once, as the print's last step before it answers.
    fn ready(&self, file: std::fs::File);
    /// The print is over, however it went: what came of it is the person's answer, which the window says.
    fn end(&self);
}

/// A print being watched, ended however its command ends, a refusal or a panic included.
pub(crate) struct Watched<'a>(pub &'a dyn PrintWatch);

impl Drop for Watched<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// **Where a print goes.**
#[derive(Clone, Copy)]
pub(crate) enum PrintTo<'a> {
    /// `recto print --to-pdf`: a new file there, whole or not at all, as any export.
    File(&'a Path),
    /// **The person's print at the window:** a file with no name, theirs alone ([`OwnTemp::create_unnamed`]), handed to the window's printing once it's
    /// whole ([`PrintWatch::ready`]). It never has a name on disk, and the file wall refuses a path to its descriptor (`/dev/fd/N`), so nothing in the
    /// app opens it but the window's printing, and it's gone when the window lets it go
    /// or the app ends, however it ends. With the person's passwords for their own pages: only a print with no name gets them, so a document opened with
    /// its password is never printed to a file with a name, however the app ends.
    Window(&'a dyn PrintWatch, Option<&'a PersonsKeys>),
}

/// The refusal for a print that names no file and has no window to go to: an agent's, which always names one (`--to-pdf`).
pub(crate) fn needs_a_file() -> AgentError {
    AgentError::new(Code::USAGE, "A print goes to a new PDF file, named with `--to-pdf`.", exit::USAGE).then("`recto print --to-pdf /tmp/printed.pdf`.")
}

/// `recto print --to-pdf`, and the person's print at the window: pages to a new PDF, through the same drawing the app prints with, whole or not at all.
/// `progress` hears each page, and returning false stops it.
pub(crate) fn print_to_file(pages: &[PrintPage], dpi: u32, to: PrintTo<'_>, anyway: bool, progress: impl FnMut(u32, u32) -> bool) -> Result<Value, AgentError> {
    let keys = match to {
        PrintTo::File(out) => {
            crate::saving::check_export_path(out, &["pdf"], "PDF")?;
            None
        }
        PrintTo::Window(_, keys) => keys,
    };
    // An export, so a file that asks not to be copied asks "anyway", as Copy does (owner, 2026-11-08).
    crate::copying::refuse_unless_anyway(anyway, || any_copy_restricted(pages, keys), crate::copying::Copying::PrintToPdf)?;
    // Never over anything, least of all the PDF being printed: only the lopdf writers change a PDF's bytes.
    if let PrintTo::File(out) = to
        && std::fs::symlink_metadata(out).is_ok()
    {
        return Err(output_exists());
    }
    let started = Instant::now();
    let config = ServiceConfig::discover()?;
    let (out, printed) = match to {
        PrintTo::File(out) => {
            let (temp, file) = OwnTemp::create(out)?;
            let mut written = FileOut(file);
            let printed = print_into((&config, None), pages, dpi, &mut written, progress)?;
            drop(written);
            publish_picture(&temp.path, out)?;
            drop(temp);
            (Some(out), printed)
        }
        PrintTo::Window(watch, keys) => {
            let mut written = FileOut(OwnTemp::create_unnamed()?);
            let printed = print_into((&config, keys), pages, dpi, &mut written, progress)?;
            watch.ready(written.0);
            (None, printed)
        }
    };
    Ok(json!({
        "out": out,
        "pages": printed.pages,
        "dpi": dpi,
        "bytes": printed.bytes,
        "heavy_pages": printed.heavy_pages,
        "scaled_down": printed.scaled_down.iter().map(|(page, dpi)| json!({ "page": page, "dpi": dpi })).collect::<Vec<_>>(),
        "anyway": anyway,
        "worker_peak_bytes": printed.worker_peak_bytes,
        "took_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "turned_pages": pages.iter().filter(|page| page.quarter_turns % 4 != 0).count(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::MemoryOut;

    /// Failure: the PDF a print writes isn't one a reader takes: a wrong offset in its table, a length that isn't its stream's, or a turn that doesn't reach the page. Read back by the lazy reader the app opens files with.
    #[test]
    fn a_print_is_a_pdf_with_a_page_for_each_and_their_turns() {
        let file = recto_testpdf::TempPdf::new(
            "print.pdf",
            &recto_testpdf::pages(&[
                recto_testpdf::Page::new(recto_testpdf::text_lines(&["One"])),
                recto_testpdf::Page::new(recto_testpdf::text_lines(&["Two"])),
            ]),
        );
        let pages = [
            PrintPage {
                path: file.0.clone(),
                page: 1,
                quarter_turns: 0,
                hidden: None,
                own: false,
            },
            PrintPage {
                path: file.0.clone(),
                page: 0,
                quarter_turns: 1,
                hidden: None,
                own: false,
            },
        ];
        let mut out = MemoryOut::new(64 * 1024 * 1024);
        let mut heard = Vec::new();
        let printed = print_into((&ServiceConfig::discover().unwrap(), None), &pages, 72, &mut out, |done, of| {
            heard.push((done, of));
            true
        })
        .unwrap();
        assert_eq!((printed.pages, printed.bytes), (2, out.bytes.len() as u64));
        assert_eq!(heard.last(), Some(&(2, 2)), "progress reaches the end");
        let printed_file = file.0.with_file_name("printed-out.pdf");
        std::fs::write(&printed_file, &out.bytes).unwrap();
        assert_eq!(recto_core::inspect(&printed_file).unwrap().page_count, 2);
        let text = String::from_utf8_lossy(&out.bytes);
        assert!(text.contains("/Rotate 90") && text.contains("/Rotate 0"), "the turn reaches its page");
        assert_xref_is_exact(&out.bytes);
        std::fs::remove_file(&printed_file).unwrap();
    }

    /// The cross-reference table as written, checked by hand: every offset lands on its own object's first line. A reader that repairs a broken table, as the lazy reader and PDFium both do, would pass a print whose table is wrong, and other printers' readers may not repair it.
    fn assert_xref_is_exact(bytes: &[u8]) {
        // By bytes, as the offsets are: the pictures' streams aren't text.
        let at = |offset: usize, wanted: &str| bytes.get(offset..offset + wanted.len()) == Some(wanted.as_bytes());
        let tail = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(64)..]).into_owned();
        let startxref: usize = tail.rsplit("startxref\n").next().unwrap().lines().next().unwrap().trim().parse().unwrap();
        assert!(at(startxref, "xref\n"), "startxref points at the table");
        let table = String::from_utf8_lossy(&bytes[startxref..]).into_owned();
        let mut lines = table.lines().skip(1);
        let (first, count) = lines.next().unwrap().split_once(' ').unwrap();
        assert_eq!(first, "0");
        let count: usize = count.parse().unwrap();
        assert!(lines.next().unwrap().ends_with("65535 f "), "object 0 is free");
        for number in 1..count {
            let entry = lines.next().unwrap();
            assert_eq!(entry.len(), 19, "each entry is 20 bytes with its end of line: {entry:?}");
            let offset: usize = entry[..10].parse().unwrap();
            assert!(
                at(offset, &format!("{number} 0 obj\n")),
                "object {number}'s offset {offset} lands on {:?}",
                String::from_utf8_lossy(&bytes[offset..(offset + 12).min(bytes.len())])
            );
        }
        assert!(lines.next().unwrap().starts_with("trailer"), "the table has as many entries as it says");
    }

    /// Failure: a page too large to draw whole at the resolution asked, as a map at A0 is at 300 dpi, fails the whole print; it must print at the most it can be, and say which page and at what.
    #[test]
    fn a_page_too_large_prints_smaller_and_says_so() {
        let file = recto_testpdf::TempPdf::new(
            "print.pdf",
            &recto_testpdf::pages(&[
                recto_testpdf::Page::new(recto_testpdf::text_lines(&["Large"])),
                recto_testpdf::Page::new(recto_testpdf::text_lines(&["Also"])),
            ]),
        );
        let pages = [
            PrintPage {
                path: file.0.clone(),
                page: 0,
                quarter_turns: 0,
                hidden: None,
                own: false,
            },
            PrintPage {
                path: file.0.clone(),
                page: 1,
                quarter_turns: 0,
                hidden: None,
                own: false,
            },
        ];
        // Letter at 72 dpi is 484 kpx, so a cap of 200 kpx makes every page too large.
        let caps = OutputCaps {
            max_pixels: 200_000,
            ..OutputCaps::default()
        };
        let mut out = MemoryOut::new(64 * 1024 * 1024);
        let printed = print_with_caps((&ServiceConfig::discover().unwrap(), None), &pages, 72, &caps, &mut out, |_, _| true).unwrap();
        assert_eq!(printed.pages, 2);
        assert_eq!(printed.scaled_down.iter().map(|(page, _)| *page).collect::<Vec<_>>(), [1, 2]);
        assert!(printed.scaled_down.iter().all(|(_, dpi)| (40..72).contains(dpi)), "{:?}", printed.scaled_down);
        assert!(printed.scaled_down_note().unwrap().contains("2 pages"));
        let text = String::from_utf8_lossy(&out.bytes);
        assert!(
            text.contains("/MediaBox [0 0 612 792]"),
            "each page keeps its own size in points, only its picture is smaller"
        );
        assert_xref_is_exact(&out.bytes);
    }

    /// A one-page file that opens only with `password`, saying `words`: lopdf's eager writer, which alone encrypts.
    #[allow(clippy::disallowed_methods)] // A test fixture, written to a new temp file; never over a user's file.
    fn locked(password: &str, words: &str) -> Vec<u8> {
        use lopdf::encryption::{EncryptionState, EncryptionVersion, Permissions};
        let mut document = lopdf::Document::load_mem(&recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&[words]))])).unwrap();
        document.trailer.set(
            "ID",
            lopdf::Object::Array(vec![
                lopdf::Object::string_literal("0123456789abcdef"),
                lopdf::Object::string_literal("0123456789abcdef"),
            ]),
        );
        let state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &document,
            owner_password: "owner",
            user_password: password,
            key_length: 128,
            permissions: Permissions::all(),
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    /// The person's keys as the app's keyring gives them: the password for the files `typed_for` names by device and inode, and none for any other;
    /// counting the files asked about.
    fn keys_for(typed_for: Vec<(u64, u64)>, asked: &std::sync::Arc<std::sync::Mutex<Vec<(u64, u64)>>>) -> PersonsKeys {
        let asked = std::sync::Arc::clone(asked);
        PersonsKeys::new(move |identity| {
            asked.lock().unwrap().push(identity);
            typed_for
                .contains(&identity)
                .then(|| Arc::new(recto_core::Password::new("open sesame").unwrap()))
        })
    }

    fn page_of(file: &std::path::Path, own: bool) -> PrintPage {
        PrintPage {
            path: file.to_path_buf(),
            page: 0,
            quarter_turns: 0,
            hidden: None,
            own,
        }
    }

    /// Failure (design point 2): the person's password reaches a page that isn't of the tab's own file, a page added from another file that needs one,
    /// which the page view leaves unreadable: a print would show what the password protects in a document it wasn't typed for, as a picture. With keys
    /// that would open both files: the tab's own page prints, and the added page's file isn't even asked about, and fails as it needs a password.
    #[test]
    fn a_key_serves_only_the_tabs_own_file() {
        // About the keys, not how fast a starved worker opens an encrypted file (PLAN, the print's starved Open).
        recto_render_service::page_deadline_for_this_process(std::time::Duration::from_secs(20));
        let own = recto_testpdf::TempPdf::new("own.pdf", &locked("open sesame", "Own page"));
        let added = recto_testpdf::TempPdf::new("added.pdf", &locked("open sesame", "Added page"));
        let identity = |path: &std::path::Path| recto_platform::secret::file_identity(path).unwrap();
        let asked = std::sync::Arc::default();
        let keys = keys_for(vec![identity(&own.0), identity(&added.0)], &asked);
        let config = ServiceConfig::discover().unwrap();
        let mut out = MemoryOut::new(64 * 1024 * 1024);
        let printed = print_into((&config, Some(&keys)), &[page_of(&own.0, true)], 72, &mut out, |_, _| true);
        assert_eq!(
            printed.map(|printed| printed.pages).map_err(|error| error.code),
            Ok(1),
            "the tab's own page prints with its password"
        );
        let mut out = MemoryOut::new(64 * 1024 * 1024);
        let refused = print_into(
            (&config, Some(&keys)),
            &[page_of(&own.0, true), page_of(&added.0, false)],
            72,
            &mut out,
            |_, _| true,
        );
        assert_eq!(
            refused.map(drop).map_err(|error| error.code),
            Err(Code::NEEDS_PASSWORD),
            "the added page needs one"
        );
        assert!(!asked.lock().unwrap().contains(&identity(&added.0)), "the added page's file was asked about");
        assert!(!any_copy_restricted(&[page_of(&added.0, false)], Some(&keys)));
        assert!(!asked.lock().unwrap().contains(&identity(&added.0)), "its flag was read with a key");
    }

    /// Failure (design point 1): the person's password goes to whatever file is at the path when the print opens it, as a lookup by path gives it, so a
    /// file put there after they typed it (between the print's check that the file is current and its open, or for a tab with no edits, which checks
    /// nothing) is opened with their password. The key is looked up by the file opened: the file put there gets none, and its print needs a password.
    #[test]
    fn a_file_put_at_the_path_gets_no_key() {
        // About the keys, not how fast a starved worker opens an encrypted file (PLAN, the print's starved Open).
        recto_render_service::page_deadline_for_this_process(std::time::Duration::from_secs(20));
        let folder = recto_testpdf::TempDir::new("put-at-path-");
        let path = folder.join("protected.pdf");
        std::fs::write(&path, locked("open sesame", "Typed for")).unwrap();
        let typed_for = recto_platform::secret::file_identity(&path).unwrap();
        let asked = std::sync::Arc::default();
        let keys = keys_for(vec![typed_for], &asked);
        let config = ServiceConfig::discover().unwrap();
        let mut out = MemoryOut::new(64 * 1024 * 1024);
        assert!(
            print_into((&config, Some(&keys)), &[page_of(&path, true)], 72, &mut out, |_, _| true).is_ok(),
            "printed with its key"
        );
        let other = folder.join("other.pdf");
        std::fs::write(&other, locked("open sesame", "Put there after")).unwrap();
        std::fs::rename(&other, &path).unwrap();
        let mut out = MemoryOut::new(64 * 1024 * 1024);
        let refused = print_into((&config, Some(&keys)), &[page_of(&path, true)], 72, &mut out, |_, _| true);
        assert_eq!(
            refused.map(drop).map_err(|error| error.code),
            Err(Code::NEEDS_PASSWORD),
            "the file put there gets no key"
        );
        let now = recto_platform::secret::file_identity(&path).unwrap();
        assert_ne!(now, typed_for);
        assert_eq!(asked.lock().unwrap().last(), Some(&now), "asked by the file opened, which got none");
        // The race itself, made to happen: the print opens the file put at the path, and the file the password was typed for is back at the path by the
        // time the key is looked up. A look-up by path would give the opened file the password; by the file opened, it gets none.
        let opened = DocRenderer::open_file(&path).unwrap();
        let put_there = folder.join("put-there.pdf");
        std::fs::rename(&path, &put_there).unwrap();
        std::fs::write(&other, locked("open sesame", "Typed for, again")).unwrap();
        let typed_again = recto_platform::secret::file_identity(&other).unwrap();
        let keys = keys_for(vec![typed_again], &asked);
        std::fs::rename(&other, &path).unwrap();
        assert!(keys.for_find()(&path).is_some(), "by path, the key would be given");
        assert!(
            key_for(&opened, &page_of(&path, true), Some(&keys)).is_none(),
            "the file opened was given the key typed for another"
        );
    }

    /// Failure: a print can be asked for at a resolution that costs gigabytes a page, or of nothing, or stopped and still look finished.
    #[test]
    fn a_print_refuses_what_it_shouldnt_do() {
        let file = recto_testpdf::TempPdf::new(
            "print.pdf",
            &recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&["One"]))]),
        );
        let page = PrintPage {
            path: file.0.clone(),
            page: 0,
            quarter_turns: 0,
            hidden: None,
            own: false,
        };
        let config = ServiceConfig::discover().unwrap();
        let mut out = MemoryOut::new(1024 * 1024);
        assert_eq!(
            print_into((&config, None), std::slice::from_ref(&page), 2400, &mut out, |_, _| true)
                .unwrap_err()
                .code,
            "bad_dpi"
        );
        assert_eq!(print_into((&config, None), &[], 300, &mut out, |_, _| true).unwrap_err().code, "no_pages");
        assert_eq!(
            print_into((&config, None), std::slice::from_ref(&page), 300, &mut out, |_, _| false)
                .unwrap_err()
                .code,
            "cancelled"
        );
        let mut tiny = MemoryOut::new(100);
        assert_eq!(
            print_into((&config, None), std::slice::from_ref(&page), 72, &mut tiny, |_, _| true)
                .unwrap_err()
                .code,
            "output_too_large"
        );
    }
}
