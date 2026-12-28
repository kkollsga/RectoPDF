//! **Median-size blank page calculation and deterministic PDF synthesis** (Edit Mode M1, owner 2026-12-27).
//!
//! Computes independent medians of displayed page widths and heights across surviving edited pages in physical
//! PDF points — after `/MediaBox` ∩ `/CropBox`, native `/Rotate` plus unsaved `quarter_turns`, and `/UserUnit`
//! scaling — and synthesizes a minimal, self-contained 1-page PDF 1.7 of that exact point size.

use crate::deref;
use crate::nav::frame_of;
use lopdf::{IndexedReader, Object, PageMapEntry};
use recto_platform::FileStamp;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Minimum valid PDF page dimension in points.
pub const MIN_PAGE_PT: f32 = 1.0;
/// Maximum standard PDF 1.7 page dimension in points (200 inches).
pub const MAX_PAGE_PT: f32 = 14_400.0;
/// Fallback blank page size (US Letter) when no surviving page dimensions can be read.
pub const DEFAULT_PAGE_SIZE: [f32; 2] = [612.0, 792.0];
/// Maximum surviving pages measured for exact median calculation (matches `recto_session::edit::MAX_PAGES`).
pub const MAX_MEDIAN_PAGES: usize = 200_000;
/// Upper bound on distinct blank-page dimensions held in the process path cache.
const MAX_BLANK_CACHE_ENTRIES: usize = 64;
/// Prefix and non-`.pdf` extension for managed blank page files (excluded from Spotlight).
pub const BLANK_PREFIX: &str = "managed-blank-";
pub const MANAGED_EXTENSION: &str = "keptpages";

/// Whether `[width, height]` is a finite, valid blank-page point size within `[MIN_PAGE_PT, MAX_PAGE_PT]`.
pub fn is_valid_size(size: [f32; 2]) -> bool {
    size.iter().all(|edge| edge.is_finite() && *edge >= MIN_PAGE_PT && *edge <= MAX_PAGE_PT)
}

/// Normalizes a point dimension to 0.01 pt precision clamped to `[MIN_PAGE_PT, MAX_PAGE_PT]`.
pub fn normalize_pt(value: f32) -> f32 {
    if !value.is_finite() {
        return DEFAULT_PAGE_SIZE[0];
    }
    ((value.clamp(MIN_PAGE_PT, MAX_PAGE_PT)) * 100.0).round() / 100.0
}

/// Reads `/UserUnit` from a page dictionary (PDF 1.6+, default `1.0`). Clamped to sane positive finite values.
fn user_unit_of(reader: &IndexedReader, entry: &PageMapEntry) -> f32 {
    let Ok(Object::Dictionary(dict)) = reader.resolve_object(entry.id()) else {
        return 1.0;
    };
    let Some(value) = dict.get(b"UserUnit").ok().and_then(|obj| deref(reader, obj)) else {
        return 1.0;
    };
    let Ok(unit) = value.as_float() else {
        return 1.0;
    };
    if unit.is_finite() && unit > 0.0 && unit <= 75_000.0 { unit } else { 1.0 }
}

/// Displayed physical size `(width_pt, height_pt)` of one PDF page, honoring an optional staged visible-box
/// user-space override `[w, h]` together with the page's native `/Rotate`, `/UserUnit`, and `extra_quarter_turns`
/// (Astra M5 S18).
pub fn displayed_page_size_with_box(
    reader: &IndexedReader,
    entry: &PageMapEntry,
    extra_quarter_turns: u8,
    staged_box_size: Option<[f32; 2]>,
) -> Option<[f32; 2]> {
    let frame = frame_of(reader, entry);
    let (raw_w, raw_h) = match staged_box_size {
        Some([sw, sh]) => (sw, sh),
        None => (frame.right - frame.left, frame.top - frame.bottom),
    };
    if !(raw_w.is_finite() && raw_h.is_finite()) || raw_w <= 0.0 || raw_h <= 0.0 {
        return None;
    }
    let unit = user_unit_of(reader, entry);
    let (w, h) = (raw_w * unit, raw_h * unit);
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let total_turns = (frame.turns.wrapping_add(extra_quarter_turns)) & 3;
    let (shown_w, shown_h) = if total_turns & 1 == 1 { (h, w) } else { (w, h) };
    Some([shown_w.clamp(MIN_PAGE_PT, MAX_PAGE_PT), shown_h.clamp(MIN_PAGE_PT, MAX_PAGE_PT)])
}

/// Displayed physical size `(width_pt, height_pt)` of one PDF page after `/MediaBox` ∩ `/CropBox`,
/// native `/Rotate` + `extra_quarter_turns`, and `/UserUnit` scaling.
pub fn displayed_page_size(reader: &IndexedReader, entry: &PageMapEntry, extra_quarter_turns: u8) -> Option<[f32; 2]> {
    displayed_page_size_with_box(reader, entry, extra_quarter_turns, None)
}

/// Computes exact independent medians of displayed page widths and heights in physical PDF points using
/// O(n) selection. Falls back to [`DEFAULT_PAGE_SIZE`] (US Letter) if no finite positive sizes are provided.
pub fn median_page_size(sizes: &[[f32; 2]]) -> [f32; 2] {
    let mut widths: Vec<f32> = Vec::with_capacity(sizes.len());
    let mut heights: Vec<f32> = Vec::with_capacity(sizes.len());
    for &[w, h] in sizes {
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            widths.push(w.clamp(MIN_PAGE_PT, MAX_PAGE_PT));
            heights.push(h.clamp(MIN_PAGE_PT, MAX_PAGE_PT));
        }
    }
    if widths.is_empty() {
        return DEFAULT_PAGE_SIZE;
    }
    let median = |vals: &mut [f32]| -> f32 {
        let len = vals.len();
        let mid = len / 2;
        let (left, hi, _) = vals.select_nth_unstable_by(mid, f32::total_cmp);
        if len % 2 == 1 {
            *hi
        } else {
            let lo = left.iter().copied().max_by(f32::total_cmp).unwrap_or(*hi);
            (lo + *hi) * 0.5
        }
    };
    [normalize_pt(median(&mut widths)), normalize_pt(median(&mut heights))]
}

/// Source file metadata used by [`median_for_slots`]: path, optional password bytes, and optional expected file stamp.
#[derive(Clone, Copy)]
pub struct SourceSpec<'a> {
    pub path: &'a Path,
    pub password: Option<&'a [u8]>,
    pub expected_stamp: Option<FileStamp>,
}

/// Slot descriptor for [`median_for_slots_with_boxes`].
#[derive(Clone, Copy, Debug)]
pub struct MedianSlot {
    pub source: u16,
    pub page: u32,
    pub turns: u8,
    pub blank_pt: Option<[f32; 2]>,
    pub staged_box_pt: Option<[f32; 2]>,
}

/// Computes exact independent medians of displayed page widths and heights, combining staged page-box
/// user-space dimensions with each PDF page's native `/Rotate`, `/UserUnit`, and edit quarter-turns (Astra M5 S18).
pub fn median_for_slots_with_boxes(slots: &[MedianSlot], sources: &HashMap<u16, SourceSpec<'_>>) -> [f32; 2] {
    let count = slots.len().min(MAX_MEDIAN_PAGES);
    if count == 0 {
        return DEFAULT_PAGE_SIZE;
    }
    // Group non-blank slots by `(source, page)` and store `(turns_parity, optional_staged_box_pt)` so each
    // unique source reader & page map is opened once while preserving native `/Rotate` + `/UserUnit`!
    type PageSlotEntries = Vec<(u8, Option<[f32; 2]>)>;
    let mut by_source: HashMap<u16, HashMap<u32, PageSlotEntries>> = HashMap::new();
    let mut sizes = Vec::with_capacity(count);

    for slot in &slots[..count] {
        if let Some(blank) = slot.blank_pt {
            let eff = slot.staged_box_pt.unwrap_or(blank);
            if is_valid_size(eff) {
                let (w, h) = if slot.turns & 1 == 1 { (eff[1], eff[0]) } else { (eff[0], eff[1]) };
                sizes.push([w, h]);
            }
            continue;
        }
        by_source
            .entry(slot.source)
            .or_default()
            .entry(slot.page)
            .or_default()
            .push((slot.turns & 1, slot.staged_box_pt));
    }

    let mut source_ids: Vec<u16> = by_source.keys().copied().collect();
    source_ids.sort_unstable();
    for source in source_ids {
        let Some(spec) = sources.get(&source).copied() else {
            continue;
        };
        if let Some(expected) = spec.expected_stamp {
            let Ok(now) = recto_platform::file_stamp(spec.path) else {
                continue;
            };
            if !now.same_contents(expected) || now.inode != expected.inode || now.device != expected.device {
                continue;
            }
        }
        let Ok(reader) = crate::save::open_for_save_with_password(spec.path, spec.password) else {
            continue;
        };
        let Ok(map) = reader.page_map() else {
            continue;
        };
        if let Some(pages) = by_source.get(&source) {
            for (&page, entries) in pages {
                let Some(page_entry) = map.get(page as usize) else {
                    continue;
                };
                for &(turns_parity, staged_box) in entries {
                    if let Some(sz) = displayed_page_size_with_box(&reader, page_entry, turns_parity, staged_box) {
                        sizes.push(sz);
                    }
                }
            }
        }
    }
    median_page_size(&sizes)
}

/// Computes the exact independent medians of displayed page widths and heights across an edited document's
/// surviving pages (up to [`MAX_MEDIAN_PAGES`]).
/// `slots` yields `(source_index, page_in_source, extra_quarter_turns, optional_blank_size)`.
/// `sources` maps `source_index` (`0` = own file, `1..` = added files) to its [`SourceSpec`].
///
/// Deduplicates unique `(source, page)` entries per source and opens at most ONE reader at a time (verifying
/// `expected_stamp` before trusting its dimensions) so peak memory and I/O stay tightly bounded even on
/// 200,000-page or periodic alternating-orientation documents.
pub fn median_for_slots(slots: &[(u16, u32, u8, Option<[f32; 2]>)], sources: &HashMap<u16, SourceSpec<'_>>) -> [f32; 2] {
    let wrapped: Vec<MedianSlot> = slots
        .iter()
        .take(MAX_MEDIAN_PAGES)
        .map(|&(source, page, turns, blank_pt)| MedianSlot {
            source,
            page,
            turns,
            blank_pt,
            staged_box_pt: None,
        })
        .collect();
    median_for_slots_with_boxes(&wrapped, sources)
}

/// Deterministic filename for a blank page of `[width_pt, height_pt]`.
pub fn blank_file_name(size: [f32; 2]) -> String {
    let w = (normalize_pt(size[0]) * 100.0).round() as u32;
    let h = (normalize_pt(size[1]) * 100.0).round() as u32;
    format!("{BLANK_PREFIX}{w}x{h}.{MANAGED_EXTENSION}")
}

/// Whether `name` is a managed blank page filename written by [`blank_file_name`].
pub fn is_blank_file_name(name: &str) -> bool {
    parse_blank_file_name(name).is_some()
}

/// Parses a deterministic blank filename (`managed-blank-<w_centipt>x<h_centipt>.keptpages`) back into `[width_pt, height_pt]`.
#[must_use]
pub fn parse_blank_file_name(name: &str) -> Option<[f32; 2]> {
    let stem = name.strip_prefix(BLANK_PREFIX)?.strip_suffix(&format!(".{MANAGED_EXTENSION}"))?;
    let (w, h) = stem.split_once('x')?;
    if w.is_empty() || h.is_empty() || w.len() > 10 || h.len() > 10 || !w.bytes().all(|b| b.is_ascii_digit()) || !h.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let w_pt = w.parse::<u32>().ok()? as f32 / 100.0;
    let h_pt = h.parse::<u32>().ok()? as f32 / 100.0;
    let size = [normalize_pt(w_pt), normalize_pt(h_pt)];
    is_valid_size(size).then_some(size)
}

/// Parses a virtual blank path reconstructed by journal replay (`/recto-blank/managed-blank-<w>x<h>.keptpages`
/// or `/recto-blank/<w>x<h>.keptpages`) into validated `[width_pt, height_pt]` so the background render thread
/// can materialize it on demand off the UI thread.
#[must_use]
pub fn parse_blank_virtual_path(path: &Path) -> Option<[f32; 2]> {
    if path.parent().and_then(Path::to_str) != Some("/recto-blank") {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if let Some(size) = parse_blank_file_name(name) {
        return Some(size);
    }
    let stem = name.strip_suffix(&format!(".{MANAGED_EXTENSION}"))?;
    let (w, h) = stem.split_once('x')?;
    let w_pt = w.parse::<f32>().ok()?;
    let h_pt = h.parse::<f32>().ok()?;
    let size = [normalize_pt(w_pt), normalize_pt(h_pt)];
    is_valid_size(size).then_some(size)
}

/// Formats a finite point number cleanly without trailing zeros or `-0`.
fn fmt_pt(value: f32) -> String {
    let text = format!("{:.2}", normalize_pt(value));
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0".into() } else { text.into() }
}

/// Synthesizes a minimal, deterministic, spec-compliant 1-page blank PDF 1.7 of exact size `[width_pt, height_pt]`.
pub fn create_blank_pdf(width_pt: f32, height_pt: f32) -> Result<Vec<u8>, &'static str> {
    if !is_valid_size([width_pt, height_pt]) {
        return Err("blank page size out of bounds");
    }
    let w = fmt_pt(width_pt);
    let h = fmt_pt(height_pt);
    let mut pdf: Vec<u8> = Vec::with_capacity(420);
    pdf.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = [0usize; 4];
    offsets[1] = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets[2] = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets[3] = pdf.len();
    let _ = write!(
        pdf,
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << >> >>\nendobj\n"
    );
    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 4\n0000000000 65535 f \n");
    for &offset in &offsets[1..] {
        let _ = writeln!(pdf, "{offset:010} 00000 n ");
    }
    let _ = write!(pdf, "trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n");
    Ok(pdf)
}

/// Ensures the deterministic blank PDF for `[width_pt, height_pt]` exists inside `dir`, writing atomically if absent.
/// Verifies that any pre-existing path is a regular file of exact expected byte length (never trusting symlinks or altered files).
pub fn ensure_blank_file(dir: &Path, width_pt: f32, height_pt: f32) -> std::io::Result<PathBuf> {
    let bytes = create_blank_pdf(width_pt, height_pt).map_err(|msg| std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))?;
    let path = dir.join(blank_file_name([width_pt, height_pt]));
    if let Ok(meta) = std::fs::symlink_metadata(&path)
        && meta.file_type().is_file()
        && meta.len() == bytes.len() as u64
    {
        return Ok(path);
    }
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".tmp-blank-{}-{seq}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())
    ));
    let mut file = recto_platform::local::open_private_for_writing(&tmp, true)?;
    file.write_all(&bytes)?;
    drop(file);
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && meta.file_type().is_file()
            && meta.len() == bytes.len() as u64
        {
            return Ok(path);
        }
        return Err(err);
    }
    Ok(path)
}

fn blank_cache_key(width_pt: f32, height_pt: f32) -> (u32, u32) {
    (
        (normalize_pt(width_pt) * 100.0).round() as u32,
        (normalize_pt(height_pt) * 100.0).round() as u32,
    )
}

fn blank_path_cache() -> &'static Mutex<HashMap<(u32, u32), PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32), PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn blank_fresh_dir() -> std::io::Result<&'static Path> {
    static DIR: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    let res = DIR.get_or_init(|| {
        let base = recto_platform::local::system_temp_dir().ok_or_else(|| "system temporary directory is unavailable".to_string())?;
        recto_platform::fresh::create_process_exit_dir(&base, "recto-blanks-", ".noindex").map_err(|e| e.to_string())
    });
    match res {
        Ok(dir) => Ok(dir.as_path()),
        Err(msg) => Err(std::io::Error::other(msg.clone())),
    }
}

/// Zero-I/O lookup of a previously materialized blank PDF path (used by UI-thread model builders that must
/// never touch the filesystem under the session lock).
pub fn blank_path_if_ready(width_pt: f32, height_pt: f32) -> Option<PathBuf> {
    let key = blank_cache_key(width_pt, height_pt);
    blank_path_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key).cloned()
}

/// Materializes (or reuses) a deterministic blank `.keptpages` PDF in an exclusively created OS-temp directory
/// (`0700` on Unix, never caller-controlled `$TMPDIR`, `.noindex` for Spotlight exclusion, removed on normal
/// process exit) so rendering, printing, search, export, and saving all read a verified on-disk blank PDF
/// without storing host temp paths in checkpoints.
pub fn materialize_blank(width_pt: f32, height_pt: f32) -> std::io::Result<PathBuf> {
    let dir = blank_fresh_dir()?;
    let path = ensure_blank_file(dir, width_pt, height_pt)?;
    let key = blank_cache_key(width_pt, height_pt);
    let mut cache = blank_path_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !cache.contains_key(&key) && cache.len() >= MAX_BLANK_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, path.clone());
    Ok(path)
}

#[cfg(test)]
pub fn clear_blank_cache_for_tests() {
    blank_path_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{BytesSource, IndexedReader};
    use recto_testpdf::{Page, TempPdf, pages};

    /// Failure: median_page_size fails to compute independent width/height medians for odd, even,
    /// mixed portrait/landscape, or empty inputs.
    #[test]
    fn independent_medians_for_odd_even_and_empty_sets() {
        assert_eq!(median_page_size(&[]), DEFAULT_PAGE_SIZE);
        assert_eq!(median_page_size(&[[595.0, 842.0]]), [595.0, 842.0]);
        // Odd count: widths [400, 612, 800] -> 612; heights [500, 700, 900] -> 700 (independent!).
        assert_eq!(median_page_size(&[[400.0, 900.0], [800.0, 500.0], [612.0, 700.0]]), [612.0, 700.0]);
        // Even count: widths [400, 600, 700, 900] -> 650; heights [500, 700, 800, 1000] -> 750.
        assert_eq!(
            median_page_size(&[[400.0, 1000.0], [600.0, 800.0], [700.0, 500.0], [900.0, 700.0]]),
            [650.0, 750.0]
        );
    }

    /// Failure: displayed_page_size ignores CropBox intersection, native Rotate, unsaved quarter_turns, or UserUnit.
    #[test]
    fn displayed_page_size_respects_crop_rotate_extra_turns_and_user_unit() {
        let mut p1 = Page::new("");
        p1.page_extra = "/CropBox [10 20 310 520] /Rotate 90 /UserUnit 2".into();
        let pdf = TempPdf::new("blank_size_test.pdf", &pages(&[p1]));
        let reader = crate::save::open_for_save(&pdf.0).unwrap();
        let map = reader.page_map().unwrap();
        let entry = map.get(0).unwrap();
        // Raw cropped box is 300 x 500, * UserUnit 2 = 600 x 1000, rotated 90° -> 1000 x 600.
        assert_eq!(displayed_page_size(&reader, entry, 0), Some([1000.0, 600.0]));
        // Adding 1 unsaved quarter turn rotates to 180° -> back to 600 x 1000.
        assert_eq!(displayed_page_size(&reader, entry, 1), Some([600.0, 1000.0]));
    }

    /// Failure: create_blank_pdf emits invalid PDF bytes or wrong MediaBox dimensions.
    #[test]
    fn create_blank_pdf_round_trips_through_indexed_reader() {
        let bytes = create_blank_pdf(595.28, 841.89).unwrap();
        let reader = IndexedReader::open(BytesSource::new(bytes.into())).unwrap();
        let map = reader.page_map().unwrap();
        assert_eq!(map.len(), 1);
        let size = displayed_page_size(&reader, map.get(0).unwrap(), 0).unwrap();
        assert!((size[0] - 595.28).abs() < 0.02);
        assert!((size[1] - 841.89).abs() < 0.02);
        assert!(create_blank_pdf(0.0, 100.0).is_err());
        assert!(create_blank_pdf(f32::NAN, 100.0).is_err());
        assert!(create_blank_pdf(20_000.0, 100.0).is_err());
    }

    /// Failure (Astra Should-Fix #4): median sampling for 4,097..8,191 pages only samples the first 4,096 pages,
    /// returning the wrong median on a 6,000-page document whose majority size sits in the second half.
    #[test]
    fn median_for_slots_samples_unbiased_across_entire_6000_page_document() {
        let mut slots: Vec<(u16, u32, u8, Option<[f32; 2]>)> = Vec::with_capacity(6_000);
        for _ in 0..2_500 {
            slots.push((1, 0, 0, Some([400.0, 500.0])));
        }
        for _ in 0..3_500 {
            slots.push((2, 0, 0, Some([800.0, 900.0])));
        }
        let sources = HashMap::new();
        assert_eq!(median_for_slots(&slots, &sources), [800.0, 900.0]);
    }

    /// Failure (Astra Round 5): periodic alternating portrait/landscape layouts with 8,192 pages were biased
    /// by stride sampling; exact independent medians across all surviving pages must return [700.0, 700.0].
    #[test]
    fn median_for_slots_is_exact_on_8192_alternating_portrait_and_landscape_pages() {
        let mut slots: Vec<(u16, u32, u8, Option<[f32; 2]>)> = Vec::with_capacity(8_192);
        for i in 0..8_192 {
            let size = if i % 2 == 0 { [600.0, 800.0] } else { [800.0, 600.0] };
            slots.push((1, 0, 0, Some(size)));
        }
        let sources = HashMap::new();
        assert_eq!(median_for_slots(&slots, &sources), [700.0, 700.0]);
    }

    /// Failure: concurrent same-process calls to `ensure_blank_file` within the same microsecond collided on
    /// `.tmp-blank-{pid}-{nanos}.tmp` and failed with `EEXIST` (`policy_guards` parallel walk).
    #[test]
    fn ensure_blank_file_handles_concurrent_same_process_materialization() {
        let dir = recto_platform::fresh::create_process_exit_dir(&std::env::temp_dir(), "recto-blank-race-", "").unwrap();
        let barrier = std::sync::Barrier::new(16);
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for _ in 0..16 {
                let d = dir.as_path();
                let b = &barrier;
                handles.push(s.spawn(move || {
                    b.wait();
                    ensure_blank_file(d, 612.0, 792.0)
                }));
            }
            for h in handles {
                let path = h.join().unwrap().expect("concurrent ensure_blank_file must never collide on temp filename");
                assert!(path.is_file());
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Failure (Astra M5 S18): staged page-box dimensions passed through the synthetic-blank branch lose
    /// native `/Rotate 90` and `/UserUnit 2`, returning `100×200` instead of `400×200` physical points.
    #[test]
    fn median_for_slots_with_boxes_preserves_native_rotate_and_user_unit() {
        use lopdf::{Dictionary, Document, Object};
        use recto_testpdf::TempPdf;

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let pid = doc.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Page".to_vec())),
            ("Parent", Object::Reference(pages_id)),
            ("MediaBox", Object::Array(vec![0.into(), 0.into(), 300.into(), 400.into()])),
            ("Rotate", Object::Integer(90)),
            ("UserUnit", Object::Real(2.0)),
        ]));
        doc.objects.insert(
            pages_id,
            Object::Dictionary(Dictionary::from_iter([
                ("Type", Object::Name(b"Pages".to_vec())),
                ("Kids", Object::Array(vec![Object::Reference(pid)])),
                ("Count", Object::Integer(1)),
            ])),
        );
        let cat = doc.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Catalog".to_vec())),
            ("Pages", Object::Reference(pages_id)),
        ]));
        doc.trailer.set("Root", cat);
        let mut bytes = Vec::new();
        #[allow(clippy::disallowed_methods)]
        doc.save_to(&mut bytes).unwrap();
        let pdf = TempPdf::new("m5_s18_rotate_userunit.pdf", &bytes);
        let stamp = recto_platform::file_stamp(&pdf.0).unwrap();

        let slots = [MedianSlot {
            source: 0,
            page: 0,
            turns: 0,
            blank_pt: None,
            staged_box_pt: Some([100.0, 200.0]),
        }];
        let mut sources = HashMap::new();
        sources.insert(
            0u16,
            SourceSpec {
                path: &pdf.0,
                password: None,
                expected_stamp: Some(stamp),
            },
        );
        assert_eq!(median_for_slots_with_boxes(&slots, &sources), [400.0, 200.0]);
    }
}
