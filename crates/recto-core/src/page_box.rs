//! **Lossless PDF page-box inspection, crop, uncrop, and Fit-to-Content** (Edit Mode M5, owner 2026-12-28).
//!
//! Inspects `/MediaBox`, `/CropBox`, `/Rotate`, `/UserUnit`, and the actual drawn content bounding box
//! (images, paths, visible text, and bounded Form XObjects, respecting `cm` transforms and `W`/`W*` clips)
//! so Edit Mode and `recto page box` can losslessly:
//! - **Uncrop / Fit to Content** (e.g. recovering portrait content clipped by a landscape `/MediaBox` from
//!   AirPrint / `pdftopdf`, or trimming excess margins),
//! - **Swap Box Orientation** (portrait ↔ landscape `/MediaBox` without rotating content),
//! - **Reset Crop** (removing `/CropBox` back to `/MediaBox`),
//! - **Crop / Expand / Reframe** by explicit box, edge insets, or lossless content shift.

use crate::blank::{MAX_PAGE_PT, MIN_PAGE_PT};
use crate::deref;
use lopdf::{Dictionary, IndexedReader, Object, ObjectId, PageMapEntry, content::Content};
use std::collections::HashSet;

mod preset;
mod snap;
pub use preset::{IsoPaperSize, StandardOrientation, StandardPreset, compute_reveal_box, displayed_orientation, displayed_size_pt, modal_standard_page_size};
pub use snap::{CropSnapResult, snap_crop_resize, snap_crop_shift};

/// Minimum allowed box coordinate in PDF user-space points.
pub const MIN_BOX_COORD: f32 = -14_400.0;
/// Maximum allowed box coordinate in PDF user-space points.
pub const MAX_BOX_COORD: f32 = 14_400.0;
/// Maximum content streams inspected on a single page (Rule 6: untrusted input cap).
const MAX_BOX_STREAMS: usize = 256;
/// Maximum total decoded content-stream bytes inspected per page.
const MAX_BOX_STREAM_BYTES: usize = 4 * 1024 * 1024;
/// Maximum content-stream operators walked per page.
const MAX_BOX_OPS: usize = 200_000;
/// Maximum graphics-state stack (`q`/`Q`) nesting depth.
const MAX_GSTATE_DEPTH: usize = 64;
/// Maximum Form XObject recursion depth.
const MAX_XOBJECT_DEPTH: usize = 8;
/// Maximum distinct Form/Image XObject invocations inspected per page.
const MAX_XOBJECT_VISITS: usize = 256;
/// Threshold (PDF points) beyond the visible box that counts as clipped off-page content.
pub const CLIPPED_TOLERANCE_PT: f32 = 2.0;

/// Quantizes a coordinate to 0.01 pt precision (integer hundredths for deterministic equality & journals).
#[must_use]
pub fn pt_to_hundredths(v: f32) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(MIN_BOX_COORD, MAX_BOX_COORD) * 100.0).round() as i32
}

/// Converts hundredths of a point back to `f32`.
#[must_use]
pub fn hundredths_to_pt(v: i32) -> f32 {
    v as f32 / 100.0
}

/// Canonical validated box `[x0, y0, x1, y1]` in hundredths of a PDF point (`x1 > x0`, `y1 > y0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageBoxEdit {
    /// Target `/MediaBox [x0, y0, x1, y1]` in hundredths of a PDF point.
    pub media_box: [i32; 4],
    /// Optional target `/CropBox [x0, y0, x1, y1]` in hundredths of a PDF point (`None` removes `/CropBox`).
    pub crop_box: Option<[i32; 4]>,
}

impl PageBoxEdit {
    /// Constructs a validated [`PageBoxEdit`] from `[x0, y0, x1, y1]` point rectangles.
    pub fn from_points(media_box: [f32; 4], crop_box: Option<[f32; 4]>) -> Result<Self, PageBoxError> {
        let mb = validate_box_f32(media_box)?;
        let cb = crop_box.map(validate_box_f32).transpose()?;
        let edit = Self {
            media_box: mb.map(pt_to_hundredths),
            crop_box: cb.map(|b| b.map(pt_to_hundredths)),
        };
        edit.validate()?;
        Ok(edit)
    }

    /// Validates coordinate bounds, non-degenerate dimensions, and non-empty `media_box ∩ crop_box`.
    pub fn validate(&self) -> Result<(), PageBoxError> {
        let mb = self.media_box_pt();
        let _ = validate_box_f32(mb)?;
        if let Some(cb) = self.crop_box_pt() {
            let _ = validate_box_f32(cb)?;
            let vis = intersect_rect(mb, cb).ok_or(PageBoxError::EmptyVisibleBox)?;
            if (vis[2] - vis[0]) < MIN_PAGE_PT || (vis[3] - vis[1]) < MIN_PAGE_PT {
                return Err(PageBoxError::EmptyVisibleBox);
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn media_box_pt(&self) -> [f32; 4] {
        self.media_box.map(hundredths_to_pt)
    }

    #[must_use]
    pub fn crop_box_pt(&self) -> Option<[f32; 4]> {
        self.crop_box.map(|b| b.map(hundredths_to_pt))
    }

    /// Effective visible box (`crop_box ∩ media_box`, or `media_box` when `crop_box` is `None`).
    #[must_use]
    pub fn visible_box_pt(&self) -> [f32; 4] {
        let mb = self.media_box_pt();
        match self.crop_box_pt() {
            Some(cb) => intersect_rect(mb, cb).unwrap_or(mb),
            None => mb,
        }
    }
}

/// Inspected geometry and drawn-content bounds of one PDF page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageBoxInfo {
    pub media_box: [f32; 4],
    pub crop_box: Option<[f32; 4]>,
    pub visible_box: [f32; 4],
    /// Union of drawn images, paths, visible text, and Form XObjects in PDF user space (clipped by active `W`/`W*`).
    pub content_bounds: Option<[f32; 4]>,
    /// True when `content_bounds` extends outside `visible_box` by more than [`CLIPPED_TOLERANCE_PT`].
    pub has_clipped_content: bool,
    /// True when a `/CropBox` strictly smaller than `/MediaBox` is active.
    pub has_crop: bool,
    /// Native `/Rotate` normalized to `0`, `90`, `180`, or `270`.
    pub rotate_deg: u16,
    /// Page `/UserUnit` (default `1.0`).
    pub user_unit: f32,
    /// True when every stream and Form XObject was completely decoded and walked within safety budgets (S3).
    /// Automatic shrinking (`FitContent`) is refused when `false` so unmeasured content is never clipped.
    pub complete: bool,
}

/// Expands `info.content_bounds` and updates `info.has_clipped_content` with additional user-space rectangles
/// (e.g. staged added/edited text boxes not yet written into the PDF content stream — Astra M5 S3).
pub fn expand_bounds_with_boxes(info: &mut PageBoxInfo, extra_rects: &[[f32; 4]]) {
    for &r in extra_rects {
        info.content_bounds = union_rect(info.content_bounds, r);
    }
    info.has_clipped_content = info.content_bounds.is_some_and(|cb| {
        cb[0] < info.visible_box[0] - CLIPPED_TOLERANCE_PT
            || cb[1] < info.visible_box[1] - CLIPPED_TOLERANCE_PT
            || cb[2] > info.visible_box[2] + CLIPPED_TOLERANCE_PT
            || cb[3] > info.visible_box[3] + CLIPPED_TOLERANCE_PT
    });
}

/// High-level page-box transformation action shared by CLI (`recto page box`) and Edit Mode UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageBoxAction {
    /// Expand or trim the page box to the detected drawn content bounds (plus optional uniform margin in pt).
    FitContent { margin_pt: f32 },
    /// Swap `/MediaBox` width and height around its lower-left origin without rotating content (fixes portrait-in-landscape bugs).
    SwapOrientation,
    /// Remove `/CropBox` so the full `/MediaBox` is visible (uncrops an existing crop).
    ResetCrop,
    /// Set explicit visible box `[x0, y0, x1, y1]` (expands `/MediaBox` if needed, sets `/CropBox` when cropping inside `/MediaBox`).
    SetBox([f32; 4]),
    /// Inset `[top, right, bottom, left]` in PDF points (positive crops inward; negative expands outward!).
    Inset { top: f32, right: f32, bottom: f32, left: f32 },
    /// Losslessly shift the visible window so content moves by `(dx, dy)` PDF points (`+dx` right, `+dy` up).
    Shift { dx: f32, dy: f32 },
    /// Crop or expand directly to portrait or landscape of the document's standard (modal) page size.
    StandardOrientation {
        orientation: StandardOrientation,
        standard_size_pt: [f32; 2],
        extra_turns: u8,
    },
}

/// Errors produced when inspecting or computing page-box edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageBoxError {
    PageOutOfRange,
    UnreadablePage,
    InvalidBox,
    EmptyVisibleBox,
    NoContentBounds,
    TooComplex,
}

impl std::fmt::Display for PageBoxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PageOutOfRange => f.write_str("That page number isn't in this document."),
            Self::UnreadablePage => f.write_str("This page's geometry couldn't be read."),
            Self::InvalidBox => f.write_str("Page box dimensions must be finite and between 1 and 14,400 pt."),
            Self::EmptyVisibleBox => f.write_str("The resulting visible page area would be empty."),
            Self::NoContentBounds => f.write_str("No drawn content bounds were found on this page."),
            Self::TooComplex => f.write_str("This page is too complex to measure content bounds safely."),
        }
    }
}

impl std::error::Error for PageBoxError {}

/// Validates and normalizes `[x0, y0, x1, y1]` (`x0 < x1`, `y0 < y1`, finite, within PDF limits).
pub fn validate_box_f32(raw: [f32; 4]) -> Result<[f32; 4], PageBoxError> {
    if !raw.iter().all(|v| v.is_finite() && *v >= MIN_BOX_COORD && *v <= MAX_BOX_COORD) {
        return Err(PageBoxError::InvalidBox);
    }
    let x0 = raw[0].min(raw[2]);
    let y0 = raw[1].min(raw[3]);
    let x1 = raw[0].max(raw[2]);
    let y1 = raw[1].max(raw[3]);
    let w = x1 - x0;
    let h = y1 - y0;
    if !(MIN_PAGE_PT..=MAX_PAGE_PT).contains(&w) || !(MIN_PAGE_PT..=MAX_PAGE_PT).contains(&h) {
        return Err(PageBoxError::InvalidBox);
    }
    Ok([x0, y0, x1, y1])
}

#[must_use]
pub fn intersect_rect(a: [f32; 4], b: [f32; 4]) -> Option<[f32; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[2].min(b[2]);
    let y1 = a[3].min(b[3]);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

#[must_use]
fn union_rect(a: Option<[f32; 4]>, b: [f32; 4]) -> Option<[f32; 4]> {
    if !b.iter().all(|v| v.is_finite()) {
        return a;
    }
    let norm = [b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])];
    Some(match a {
        None => norm,
        Some(prev) => [prev[0].min(norm[0]), prev[1].min(norm[1]), prev[2].max(norm[2]), prev[3].max(norm[3])],
    })
}

/// Computes the target [`PageBoxEdit`] for a [`PageBoxAction`] applied on top of `info` (taking into account
/// any already-staged [`PageBoxEdit`] on this page).
pub fn compute_box_edit(info: &PageBoxInfo, current: Option<PageBoxEdit>, action: PageBoxAction) -> Result<PageBoxEdit, PageBoxError> {
    let cur_media = current.map_or(info.media_box, |e| e.media_box_pt());
    let cur_crop = current.map_or(info.crop_box, |e| e.crop_box_pt());
    let cur_vis = current.map_or(info.visible_box, |e| e.visible_box_pt());

    match action {
        PageBoxAction::FitContent { margin_pt } => {
            if !margin_pt.is_finite() || !(-1_000.0..=1_000.0).contains(&margin_pt) {
                return Err(PageBoxError::InvalidBox);
            }
            let cb = info.content_bounds.ok_or(PageBoxError::NoContentBounds)?;
            // Convert point margin to PDF user-space units respecting `/UserUnit` (Astra M5 S3).
            let unit = if info.user_unit.is_finite() && info.user_unit > 0.0 {
                info.user_unit
            } else {
                1.0
            };
            let margin_u = margin_pt / unit;
            let target = [
                (cb[0] - margin_u).clamp(MIN_BOX_COORD, MAX_BOX_COORD),
                (cb[1] - margin_u).clamp(MIN_BOX_COORD, MAX_BOX_COORD),
                (cb[2] + margin_u).clamp(MIN_BOX_COORD, MAX_BOX_COORD),
                (cb[3] + margin_u).clamp(MIN_BOX_COORD, MAX_BOX_COORD),
            ];
            let target = validate_box_f32(target)?;
            // Never shrink any side when content measurement was incomplete (Astra M5 S3).
            let shrinks = target[0] > cur_vis[0] + 0.05 || target[1] > cur_vis[1] + 0.05 || target[2] < cur_vis[2] - 0.05 || target[3] < cur_vis[3] - 0.05;
            if shrinks && !info.complete {
                return Err(PageBoxError::TooComplex);
            }
            // If fitting expands past current MediaBox (uncropping), set MediaBox directly and clear CropBox.
            // If fitting strictly shrinks inside MediaBox (trimming whitespace), preserve MediaBox and set CropBox.
            let expands =
                target[0] < cur_media[0] - 0.05 || target[1] < cur_media[1] - 0.05 || target[2] > cur_media[2] + 0.05 || target[3] > cur_media[3] + 0.05;
            if expands {
                PageBoxEdit::from_points(target, None)
            } else {
                PageBoxEdit::from_points(cur_media, Some(target))
            }
        }
        PageBoxAction::SwapOrientation => {
            let w = cur_media[2] - cur_media[0];
            let h = cur_media[3] - cur_media[1];
            let swapped = [cur_media[0], cur_media[1], cur_media[0] + h, cur_media[1] + w];
            PageBoxEdit::from_points(swapped, None)
        }
        // Reset restores the original document's MediaBox (not an earlier staged expansion/swap — Astra M5 S2).
        PageBoxAction::ResetCrop => PageBoxEdit::from_points(info.media_box, None),
        PageBoxAction::SetBox(raw) => {
            let target = validate_box_f32(raw)?;
            let expands =
                target[0] < cur_media[0] - 0.05 || target[1] < cur_media[1] - 0.05 || target[2] > cur_media[2] + 0.05 || target[3] > cur_media[3] + 0.05;
            if expands {
                let expanded_media = [
                    cur_media[0].min(target[0]),
                    cur_media[1].min(target[1]),
                    cur_media[2].max(target[2]),
                    cur_media[3].max(target[3]),
                ];
                let same_as_media = (0..4).all(|i| (expanded_media[i] - target[i]).abs() < 0.05);
                PageBoxEdit::from_points(expanded_media, (!same_as_media).then_some(target))
            } else {
                let same_as_media = (0..4).all(|i| (cur_media[i] - target[i]).abs() < 0.05);
                PageBoxEdit::from_points(cur_media, (!same_as_media).then_some(target))
            }
        }
        PageBoxAction::Inset { top, right, bottom, left } => {
            if ![top, right, bottom, left].iter().all(|v| v.is_finite()) {
                return Err(PageBoxError::InvalidBox);
            }
            let target = [cur_vis[0] + left, cur_vis[1] + bottom, cur_vis[2] - right, cur_vis[3] - top];
            if target[2] - target[0] < MIN_PAGE_PT || target[3] - target[1] < MIN_PAGE_PT {
                return Err(PageBoxError::EmptyVisibleBox);
            }
            compute_box_edit(info, current, PageBoxAction::SetBox(target))
        }
        PageBoxAction::Shift { dx, dy } => {
            if !dx.is_finite() || !dy.is_finite() {
                return Err(PageBoxError::InvalidBox);
            }
            // Moving content by (+dx, +dy) inside the visible page frame shifts the page box by (-dx, -dy).
            let shifted_vis = [cur_vis[0] - dx, cur_vis[1] - dy, cur_vis[2] - dx, cur_vis[3] - dy];
            let shifted_media = [
                cur_media[0].min(shifted_vis[0]),
                cur_media[1].min(shifted_vis[1]),
                cur_media[2].max(shifted_vis[2]),
                cur_media[3].max(shifted_vis[3]),
            ];
            let has_crop = cur_crop.is_some() || (0..4).any(|i| (shifted_media[i] - shifted_vis[i]).abs() >= 0.05);
            PageBoxEdit::from_points(shifted_media, has_crop.then_some(shifted_vis))
        }
        PageBoxAction::StandardOrientation {
            orientation,
            standard_size_pt,
            extra_turns,
        } => preset::compute_standard_orientation(info, cur_media, cur_vis, orientation, standard_size_pt, extra_turns),
    }
}

/// Inspects `page_index` (0-based) of an already-open [`IndexedReader`].
pub fn inspect_page_box(reader: &IndexedReader, page_index: usize) -> Result<PageBoxInfo, PageBoxError> {
    let map = reader.page_map().map_err(|_| PageBoxError::UnreadablePage)?;
    let entry = map.get(page_index).ok_or(PageBoxError::PageOutOfRange)?;
    inspect_page_entry_box(reader, entry)
}

/// Inspects a single [`PageMapEntry`] geometry (`/MediaBox`, `/CropBox`, `/Rotate`, `/UserUnit`)
/// without decoding content streams (used by bulk non-content actions like Swap/Reset/Inset/Shift — Astra M5 S19).
pub fn inspect_page_entry_geometry(reader: &IndexedReader, entry: &PageMapEntry) -> Result<PageBoxInfo, PageBoxError> {
    let media_box = read_inherited_box(reader, entry.inherited().media_box(), b"MediaBox")
        .and_then(|b| validate_box_f32(b).ok())
        .unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let crop_box = read_inherited_box(reader, entry.inherited().crop_box(), b"CropBox").and_then(|b| validate_box_f32(b).ok());
    let visible_box = crop_box.and_then(|cb| intersect_rect(media_box, cb)).unwrap_or(media_box);
    let has_crop = crop_box.is_some_and(|_| (0..4).any(|i| (visible_box[i] - media_box[i]).abs() > 0.5));
    let rotate_deg = read_inherited_rotate(reader, entry.inherited().rotate());
    let user_unit = read_user_unit(reader, entry.id());
    Ok(PageBoxInfo {
        media_box,
        crop_box,
        visible_box,
        content_bounds: None,
        has_clipped_content: false,
        has_crop,
        rotate_deg,
        user_unit,
        complete: true,
    })
}

/// Inspects a single [`PageMapEntry`] from `reader`.
pub fn inspect_page_entry_box(reader: &IndexedReader, entry: &PageMapEntry) -> Result<PageBoxInfo, PageBoxError> {
    let mut info = inspect_page_entry_geometry(reader, entry)?;
    let page_dict = match reader.resolve_object(entry.id()) {
        Ok(Object::Dictionary(d)) => d,
        _ => return Err(PageBoxError::UnreadablePage),
    };
    let resources = resolve_inherited_resources(reader, entry, &page_dict);
    let (content_bounds, complete) = measure_page_content_bounds(reader, &page_dict, resources.as_ref())?;
    let visible_box = info.visible_box;
    let has_clipped_content = content_bounds.is_some_and(|cb| {
        cb[0] < visible_box[0] - CLIPPED_TOLERANCE_PT
            || cb[1] < visible_box[1] - CLIPPED_TOLERANCE_PT
            || cb[2] > visible_box[2] + CLIPPED_TOLERANCE_PT
            || cb[3] > visible_box[3] + CLIPPED_TOLERANCE_PT
    });
    info.content_bounds = content_bounds;
    info.has_clipped_content = has_clipped_content;
    info.complete = complete;
    Ok(info)
}

fn read_inherited_box(reader: &IndexedReader, owner: Option<ObjectId>, key: &[u8]) -> Option<[f32; 4]> {
    let id = owner?;
    let Object::Dictionary(dict) = reader.resolve_object(id).ok()? else {
        return None;
    };
    let obj = dict.get(key).ok().and_then(|o| deref(reader, o))?;
    rect_from_object(reader, &obj)
}

fn rect_from_object(reader: &IndexedReader, obj: &Object) -> Option<[f32; 4]> {
    let Object::Array(arr) = obj else { return None };
    if arr.len() != 4 {
        return None;
    }
    let mut out = [0.0f32; 4];
    for (i, item) in arr.iter().enumerate() {
        let resolved = deref(reader, item)?;
        let v = match resolved {
            Object::Real(r) => r as f32,
            Object::Integer(n) => n as f32,
            _ => return None,
        };
        if !v.is_finite() {
            return None;
        }
        out[i] = v;
    }
    Some([out[0].min(out[2]), out[1].min(out[3]), out[0].max(out[2]), out[1].max(out[3])])
}

fn read_inherited_rotate(reader: &IndexedReader, owner: Option<ObjectId>) -> u16 {
    let Some(id) = owner else { return 0 };
    let Ok(Object::Dictionary(dict)) = reader.resolve_object(id) else {
        return 0;
    };
    let Some(obj) = dict.get(b"Rotate").ok().and_then(|o| deref(reader, o)) else {
        return 0;
    };
    match obj.as_i64() {
        Ok(deg) if deg % 90 == 0 => deg.rem_euclid(360) as u16,
        _ => 0,
    }
}

fn read_user_unit(reader: &IndexedReader, page_id: ObjectId) -> f32 {
    let Ok(Object::Dictionary(dict)) = reader.resolve_object(page_id) else {
        return 1.0;
    };
    let Some(obj) = dict.get(b"UserUnit").ok().and_then(|o| deref(reader, o)) else {
        return 1.0;
    };
    match obj.as_float() {
        Ok(u) if u.is_finite() && u > 0.0 && u <= 75_000.0 => u,
        _ => 1.0,
    }
}

fn resolve_inherited_resources(reader: &IndexedReader, entry: &PageMapEntry, page_dict: &Dictionary) -> Option<Dictionary> {
    if let Ok(obj) = page_dict.get(b"Resources")
        && let Some(Object::Dictionary(d)) = deref(reader, obj)
    {
        return Some(d);
    }
    let owner = entry.inherited().resources()?;
    let Object::Dictionary(owner_dict) = reader.resolve_object(owner).ok()? else {
        return None;
    };
    let obj = owner_dict.get(b"Resources").ok()?;
    match deref(reader, obj)? {
        Object::Dictionary(d) => Some(d),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Matrix {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// PDF concatenation: `new * current` (row-vector convention `[x y 1] * M`).
    fn concat(self, m: Self) -> Self {
        Self {
            a: m.a * self.a + m.b * self.c,
            b: m.a * self.b + m.b * self.d,
            c: m.c * self.a + m.d * self.c,
            d: m.c * self.b + m.d * self.d,
            e: m.e * self.a + m.f * self.c + self.e,
            f: m.e * self.b + m.f * self.d + self.f,
        }
    }

    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }

    fn transform_rect(self, r: [f32; 4]) -> Option<[f32; 4]> {
        let corners = [self.apply(r[0], r[1]), self.apply(r[2], r[1]), self.apply(r[0], r[3]), self.apply(r[2], r[3])];
        if !corners.iter().all(|(x, y)| x.is_finite() && y.is_finite()) {
            return None;
        }
        let x0 = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
        let y0 = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
        let x1 = corners.iter().map(|c| c.0).fold(f32::NEG_INFINITY, f32::max);
        let y1 = corners.iter().map(|c| c.1).fold(f32::NEG_INFINITY, f32::max);
        Some([x0, y0, x1, y1])
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ClipState {
    None,
    Rect([f32; 4]),
    Empty,
}

#[derive(Clone)]
struct GState {
    ctm: Matrix,
    clip: ClipState,
    line_width: f32,
    line_cap: i64,
    line_join: i64,
    miter_limit: f32,
    /// Resource-scoped `(res_scope, font_name)` resolved & cached when `Tf` executes, so inherited fonts
    /// keep the parent's resolved font binding across Form XObject recursion (Astra M5 R8).
    font_key: Option<(u32, Vec<u8>)>,
    font_size: f32,
    horiz_scale: f32,
    char_spacing: f32,
    word_spacing: f32,
    text_rise: f32,
    leading: f32,
    render_mode: i64,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            clip: ClipState::None,
            line_width: 1.0,
            line_cap: 0,
            line_join: 0,
            miter_limit: 10.0,
            font_key: None,
            font_size: 12.0,
            horiz_scale: 1.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            text_rise: 0.0,
            leading: 0.0,
            render_mode: 0,
        }
    }
}

impl GState {
    /// Conservative half-stroke expansion in path local space accounting for line width, caps, and joins (S14).
    /// Honors real miter limits up to 100×; marks measurement incomplete for non-finite or extreme (> 100) limits.
    fn stroke_pad(&self, pure_rect: bool) -> (f32, bool) {
        const MAX_COMPLETE_MITER_LIMIT: f32 = 100.0;
        let lw = self.line_width.abs().max(0.5);
        let half = 0.5 * lw;
        if pure_rect {
            (half, true)
        } else if self.line_join == 0 {
            if !self.miter_limit.is_finite() || self.miter_limit > MAX_COMPLETE_MITER_LIMIT {
                (half * MAX_COMPLETE_MITER_LIMIT, false)
            } else {
                (half * self.miter_limit.max(1.0), true)
            }
        } else if self.line_cap == 2 {
            (half * std::f32::consts::SQRT_2, true)
        } else {
            (half, true)
        }
    }
}

/// Conservative resolved glyph width table for one PDF font resource (Astra M5 S3).
struct BoxFontMetrics {
    /// Simple-font per-byte widths in thousandths of em (index 0..256), when available.
    simple_widths: Option<[f32; 256]>,
    /// Conservative upper-bound advance per byte (thousandths of em) for composite/unknown fonts.
    fallback_advance_per_byte: f32,
    ascent_em: f32,
    descent_em: f32,
}

impl Default for BoxFontMetrics {
    fn default() -> Self {
        Self {
            simple_widths: None,
            fallback_advance_per_byte: 1000.0,
            ascent_em: 1.15,
            descent_em: 0.35,
        }
    }
}

struct WalkBudget {
    bytes_left: usize,
    ops_left: usize,
    xobjects_left: usize,
    bounds: Option<[f32; 4]>,
    complete: bool,
    /// True once a text operator in the current `BT..ET` advanced `tm` using fallback (non-exact) widths,
    /// persisting across `Tf` font switches until `tm` is reset (Astra M5 R6 #2).
    tm_advance_uncertain: bool,
    /// Monotonic resource-dictionary scope ID so Form XObjects with their own `/Resources` never collide
    /// with the page's cached font metrics of the same name (Astra M5 R7 #2).
    res_scope: u32,
    next_res_scope: u32,
    /// Tracks active Form XObject `ObjectId`s on the recursion stack to refuse cycles.
    active_forms: HashSet<ObjectId>,
    font_cache: std::collections::HashMap<(u32, Vec<u8>), BoxFontMetrics>,
}

fn measure_page_content_bounds(
    reader: &IndexedReader,
    page_dict: &Dictionary,
    resources: Option<&Dictionary>,
) -> Result<(Option<[f32; 4]>, bool), PageBoxError> {
    let mut budget = WalkBudget {
        bytes_left: MAX_BOX_STREAM_BYTES,
        ops_left: MAX_BOX_OPS,
        xobjects_left: MAX_XOBJECT_VISITS,
        bounds: None,
        complete: true,
        tm_advance_uncertain: false,
        res_scope: 0,
        next_res_scope: 1,
        active_forms: HashSet::new(),
        font_cache: std::collections::HashMap::new(),
    };
    let streams = collect_page_streams(reader, page_dict, &mut budget.bytes_left)?;
    if streams.is_empty() {
        return Ok((None, true));
    }
    let mut state = GState::default();
    let mut stack: Vec<GState> = Vec::new();
    let mut path_bbox: Option<[f32; 4]> = None;
    let mut path_pure_rect = true;
    let mut pending_clip = false;
    let mut in_text = false;
    let mut tm = Matrix::IDENTITY;
    let mut tlm = Matrix::IDENTITY;

    for raw in streams {
        let Ok(content) = Content::decode(&raw) else {
            return Err(PageBoxError::UnreadablePage);
        };
        walk_ops(
            reader,
            resources,
            &content.operations,
            0,
            &mut state,
            &mut stack,
            &mut path_bbox,
            &mut path_pure_rect,
            &mut pending_clip,
            &mut in_text,
            &mut tm,
            &mut tlm,
            &mut budget,
        )?;
    }
    Ok((budget.bounds, budget.complete))
}

fn collect_page_streams(reader: &IndexedReader, page_dict: &Dictionary, bytes_left: &mut usize) -> Result<Vec<Vec<u8>>, PageBoxError> {
    let Ok(contents) = page_dict.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    match contents {
        Object::Reference(id) => match reader.resolve_object(*id) {
            Ok(Object::Stream(mut stream)) => {
                out.push(decompress_bounded(&mut stream, bytes_left)?);
            }
            Ok(Object::Array(arr)) => {
                if arr.len() > MAX_BOX_STREAMS {
                    return Err(PageBoxError::TooComplex);
                }
                for item in arr {
                    if let Object::Reference(sid) = item
                        && let Ok(Object::Stream(mut stream)) = reader.resolve_object(sid)
                    {
                        out.push(decompress_bounded(&mut stream, bytes_left)?);
                    }
                }
            }
            _ => return Err(PageBoxError::UnreadablePage),
        },
        Object::Array(arr) => {
            if arr.len() > MAX_BOX_STREAMS {
                return Err(PageBoxError::TooComplex);
            }
            for item in arr {
                if let Object::Reference(sid) = item
                    && let Ok(Object::Stream(mut stream)) = reader.resolve_object(*sid)
                {
                    out.push(decompress_bounded(&mut stream, bytes_left)?);
                }
            }
        }
        Object::Stream(stream) => {
            let mut s = stream.clone();
            out.push(decompress_bounded(&mut s, bytes_left)?);
        }
        _ => {}
    }
    Ok(out)
}

fn decompress_bounded(stream: &mut lopdf::Stream, bytes_left: &mut usize) -> Result<Vec<u8>, PageBoxError> {
    let limit = (*bytes_left).min(MAX_BOX_STREAM_BYTES);
    let data = if stream.is_compressed() {
        stream.decompressed_content_with_limit(limit).map_err(|_| PageBoxError::TooComplex)?
    } else {
        if stream.content.len() > limit {
            return Err(PageBoxError::TooComplex);
        }
        stream.content.clone()
    };
    if data.len() > *bytes_left {
        return Err(PageBoxError::TooComplex);
    }
    *bytes_left -= data.len();
    Ok(data)
}

#[allow(clippy::too_many_arguments)]
fn walk_ops(
    reader: &IndexedReader,
    resources: Option<&Dictionary>,
    ops: &[lopdf::content::Operation],
    depth: usize,
    state: &mut GState,
    stack: &mut Vec<GState>,
    path_bbox: &mut Option<[f32; 4]>,
    path_pure_rect: &mut bool,
    pending_clip: &mut bool,
    in_text: &mut bool,
    tm: &mut Matrix,
    tlm: &mut Matrix,
    budget: &mut WalkBudget,
) -> Result<(), PageBoxError> {
    for op in ops {
        if budget.ops_left == 0 {
            return Err(PageBoxError::TooComplex);
        }
        budget.ops_left -= 1;
        let args = &op.operands;
        match op.operator.as_str() {
            "q" => {
                if stack.len() >= MAX_GSTATE_DEPTH {
                    return Err(PageBoxError::TooComplex);
                }
                stack.push(state.clone());
            }
            "Q" => {
                if let Some(prev) = stack.pop() {
                    *state = prev;
                }
            }
            "cm" if args.len() >= 6 => {
                if let Some(m) = matrix_from_args(&args[..6]) {
                    state.ctm = state.ctm.concat(m);
                }
            }
            "w" if !args.is_empty() => {
                if let Some(lw) = arg_f32(&args[0]) {
                    state.line_width = lw.abs();
                }
            }
            "J" if !args.is_empty() => {
                if let Ok(cap) = args[0].as_i64() {
                    state.line_cap = cap;
                }
            }
            "j" if !args.is_empty() => {
                if let Ok(join) = args[0].as_i64() {
                    state.line_join = join;
                }
            }
            "M" if !args.is_empty() => {
                if let Some(ml) = arg_f32(&args[0]) {
                    state.miter_limit = ml.abs();
                }
            }
            "gs" => apply_ext_gstate(reader, resources, args, state, budget),
            "m" | "l" if args.len() >= 2 => {
                *path_pure_rect = false;
                if let (Some(x), Some(y)) = (arg_f32(&args[0]), arg_f32(&args[1])) {
                    *path_bbox = union_rect(*path_bbox, [x, y, x, y]);
                }
            }
            "c" if args.len() >= 6 => {
                *path_pure_rect = false;
                for pair in [(0, 1), (2, 3), (4, 5)] {
                    if let (Some(x), Some(y)) = (arg_f32(&args[pair.0]), arg_f32(&args[pair.1])) {
                        *path_bbox = union_rect(*path_bbox, [x, y, x, y]);
                    }
                }
            }
            "v" | "y" if args.len() >= 4 => {
                *path_pure_rect = false;
                for pair in [(0, 1), (2, 3)] {
                    if let (Some(x), Some(y)) = (arg_f32(&args[pair.0]), arg_f32(&args[pair.1])) {
                        *path_bbox = union_rect(*path_bbox, [x, y, x, y]);
                    }
                }
            }
            "re" if args.len() >= 4 => {
                if let (Some(x), Some(y), Some(w), Some(h)) = (arg_f32(&args[0]), arg_f32(&args[1]), arg_f32(&args[2]), arg_f32(&args[3])) {
                    *path_bbox = union_rect(*path_bbox, [x, y, x + w, y + h]);
                }
            }
            "W" | "W*" => {
                *pending_clip = true;
            }
            "n" => {
                apply_pending_clip(state, path_bbox, pending_clip);
                *path_bbox = None;
                *path_pure_rect = true;
            }
            "f" | "F" | "f*" => {
                if let Some(pb) = *path_bbox
                    && let Some(world) = state.ctm.transform_rect(pb)
                {
                    record_bounds(state.clip, world, &mut budget.bounds);
                }
                apply_pending_clip(state, path_bbox, pending_clip);
                *path_bbox = None;
                *path_pure_rect = true;
            }
            "S" | "s" | "B" | "B*" | "b" | "b*" => {
                if let Some(pb) = *path_bbox {
                    let (pad, pad_complete) = state.stroke_pad(*path_pure_rect);
                    if !pad_complete {
                        budget.complete = false;
                    }
                    let stroked = [pb[0] - pad, pb[1] - pad, pb[2] + pad, pb[3] + pad];
                    if let Some(world) = state.ctm.transform_rect(stroked) {
                        record_bounds(state.clip, world, &mut budget.bounds);
                    }
                }
                apply_pending_clip(state, path_bbox, pending_clip);
                *path_bbox = None;
                *path_pure_rect = true;
            }
            "sh" | "BI" | "ID" => {
                // Shadings and inline images can paint arbitrary geometry not measured by path ops (S3).
                budget.complete = false;
            }
            "BT" | "ET" | "Tf" | "Tz" | "Tc" | "Tw" | "Ts" | "TL" | "Tr" | "Tm" | "Td" | "TD" | "T*" | "Tj" | "TJ" | "'" | "\"" => {
                walk_text_op(reader, resources, &op.operator, args, state, in_text, tm, tlm, budget);
            }
            "Do" => {
                if let Some(Ok(name)) = args.first().map(Object::as_name) {
                    handle_xobject(reader, resources, name, depth, state, budget)?;
                } else {
                    budget.complete = false;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn apply_ext_gstate(reader: &IndexedReader, resources: Option<&Dictionary>, args: &[Object], state: &mut GState, budget: &mut WalkBudget) {
    let Some(Ok(name)) = args.first().map(Object::as_name) else {
        budget.complete = false;
        return;
    };
    let Some(res) = resources else {
        budget.complete = false;
        return;
    };
    let Some(Object::Dictionary(gs_map)) = res.get(b"ExtGState").ok().and_then(|o| deref(reader, o)) else {
        budget.complete = false;
        return;
    };
    let Some(Object::Dictionary(gs)) = gs_map.get(name).ok().and_then(|o| deref(reader, o)) else {
        budget.complete = false;
        return;
    };
    if let Some(lw) = gs.get(b"LW").ok().and_then(|o| deref(reader, o)).as_ref().and_then(arg_f32) {
        state.line_width = lw.abs();
    }
    if let Some(Ok(lc)) = gs.get(b"LC").ok().and_then(|o| deref(reader, o)).map(|o| o.as_i64()) {
        state.line_cap = lc;
    }
    if let Some(Ok(lj)) = gs.get(b"LJ").ok().and_then(|o| deref(reader, o)).map(|o| o.as_i64()) {
        state.line_join = lj;
    }
    if let Some(ml) = gs.get(b"ML").ok().and_then(|o| deref(reader, o)).as_ref().and_then(arg_f32) {
        state.miter_limit = ml.abs();
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_text_op(
    reader: &IndexedReader,
    resources: Option<&Dictionary>,
    operator: &str,
    args: &[Object],
    state: &mut GState,
    in_text: &mut bool,
    tm: &mut Matrix,
    tlm: &mut Matrix,
    budget: &mut WalkBudget,
) {
    match operator {
        "BT" => {
            *in_text = true;
            *tm = Matrix::IDENTITY;
            *tlm = Matrix::IDENTITY;
            budget.tm_advance_uncertain = false;
        }
        "ET" => {
            *in_text = false;
            budget.tm_advance_uncertain = false;
        }
        "Tf" if args.len() >= 2 => {
            if let Ok(name) = args[0].as_name() {
                let key = (budget.res_scope, name.to_vec());
                if !budget.font_cache.contains_key(&key) && budget.font_cache.len() < 128 {
                    let m = resolve_box_font_metrics(reader, resources, name);
                    budget.font_cache.insert(key.clone(), m);
                }
                state.font_key = Some(key);
            }
            if let Some(sz) = arg_f32(&args[1]) {
                state.font_size = sz.abs();
            }
        }
        "Tz" if !args.is_empty() => {
            if let Some(tz) = arg_f32(&args[0])
                && tz > 0.0
            {
                state.horiz_scale = tz / 100.0;
            }
        }
        "Tc" if !args.is_empty() => {
            if let Some(tc) = arg_f32(&args[0]) {
                state.char_spacing = tc;
            }
        }
        "Tw" if !args.is_empty() => {
            if let Some(tw) = arg_f32(&args[0]) {
                state.word_spacing = tw;
            }
        }
        "Ts" if !args.is_empty() => {
            if let Some(ts) = arg_f32(&args[0]) {
                state.text_rise = ts;
            }
        }
        "TL" if !args.is_empty() => {
            if let Some(tl) = arg_f32(&args[0]) {
                state.leading = tl;
            }
        }
        "Tr" if !args.is_empty() => {
            if let Ok(tr) = args[0].as_i64() {
                state.render_mode = tr;
            }
        }
        "Tm" if args.len() >= 6 && *in_text => {
            if let Some(m) = matrix_from_args(&args[..6]) {
                *tm = m;
                *tlm = m;
                budget.tm_advance_uncertain = false;
            }
        }
        "Td" | "TD" if args.len() >= 2 && *in_text => {
            if let (Some(tx), Some(ty)) = (arg_f32(&args[0]), arg_f32(&args[1])) {
                if operator == "TD" {
                    state.leading = -ty;
                }
                *tlm = tlm.concat(Matrix {
                    e: tx,
                    f: ty,
                    ..Matrix::IDENTITY
                });
                *tm = *tlm;
                budget.tm_advance_uncertain = false;
            }
        }
        "T*" if *in_text => {
            *tlm = tlm.concat(Matrix {
                e: 0.0,
                f: -state.leading,
                ..Matrix::IDENTITY
            });
            *tm = *tlm;
            budget.tm_advance_uncertain = false;
        }
        "Tj" | "TJ" | "'" | "\"" if *in_text => {
            if operator == "\"" && args.len() >= 3 {
                if let Some(aw) = arg_f32(&args[0]) {
                    state.word_spacing = aw;
                }
                if let Some(ac) = arg_f32(&args[1]) {
                    state.char_spacing = ac;
                }
            }
            if operator == "'" || operator == "\"" {
                *tlm = tlm.concat(Matrix {
                    e: 0.0,
                    f: -state.leading,
                    ..Matrix::IDENTITY
                });
                *tm = *tlm;
                budget.tm_advance_uncertain = false;
            }
            let (min_x, max_x, final_advance, any_glyphs, ascent_em, descent_em) = measure_text_advance(operator, args, state, budget);
            if matches!(state.render_mode, 4..=7) {
                budget.complete = false;
            }
            if state.render_mode != 3 && state.render_mode != 7 && any_glyphs && max_x > min_x {
                let trm = state.ctm.concat(*tm);
                let rise = state.text_rise;
                let stroke_pad = if matches!(state.render_mode, 1 | 2 | 5 | 6) {
                    0.5 * state.line_width.abs().max(0.5)
                } else {
                    0.0
                };
                let local = [
                    min_x - stroke_pad,
                    rise - descent_em * state.font_size - stroke_pad,
                    max_x + stroke_pad,
                    rise + ascent_em * state.font_size + stroke_pad,
                ];
                if let Some(world) = trm.transform_rect(local) {
                    record_bounds(state.clip, world, &mut budget.bounds);
                }
            }
            *tm = tm.concat(Matrix {
                e: final_advance,
                f: 0.0,
                ..Matrix::IDENTITY
            });
        }
        _ => {}
    }
}

fn apply_pending_clip(state: &mut GState, path_bbox: &Option<[f32; 4]>, pending_clip: &mut bool) {
    if !*pending_clip {
        return;
    }
    *pending_clip = false;
    let Some(pb) = *path_bbox else { return };
    let Some(world) = state.ctm.transform_rect(pb) else {
        return;
    };
    state.clip = match state.clip {
        ClipState::None => ClipState::Rect(world),
        ClipState::Rect(prev) => intersect_rect(prev, world).map_or(ClipState::Empty, ClipState::Rect),
        ClipState::Empty => ClipState::Empty,
    };
}

fn record_bounds(clip: ClipState, world: [f32; 4], bounds: &mut Option<[f32; 4]>) {
    let effective = match clip {
        ClipState::None => Some(world),
        ClipState::Rect(c) => intersect_rect(world, c),
        ClipState::Empty => None,
    };
    if let Some(r) = effective {
        *bounds = union_rect(*bounds, r);
    }
}

fn handle_xobject(
    reader: &IndexedReader,
    resources: Option<&Dictionary>,
    name: &[u8],
    depth: usize,
    state: &GState,
    budget: &mut WalkBudget,
) -> Result<(), PageBoxError> {
    if budget.xobjects_left == 0 {
        budget.complete = false;
        return Err(PageBoxError::TooComplex);
    }
    budget.xobjects_left -= 1;
    let Some(res) = resources else {
        budget.complete = false;
        return Ok(());
    };
    let Some(Object::Dictionary(xobjs)) = res.get(b"XObject").ok().and_then(|o| deref(reader, o)) else {
        budget.complete = false;
        return Ok(());
    };
    let Ok(entry) = xobjs.get(name) else {
        budget.complete = false;
        return Ok(());
    };
    let obj_id = entry.as_reference().ok();
    let Some(Object::Stream(mut stream)) = deref(reader, entry) else {
        budget.complete = false;
        return Ok(());
    };
    match stream.dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) {
        Some(b"Image") => {
            if let Some(world) = state.ctm.transform_rect([0.0, 0.0, 1.0, 1.0]) {
                record_bounds(state.clip, world, &mut budget.bounds);
            }
        }
        Some(b"Form") => {
            let form_bbox = stream.dict.get(b"BBox").ok().and_then(|o| rect_from_object(reader, o));
            let form_matrix = stream
                .dict
                .get(b"Matrix")
                .ok()
                .and_then(|o| deref(reader, o))
                .and_then(|o| match o {
                    Object::Array(a) if a.len() >= 6 => matrix_from_args(&a[..6]),
                    _ => None,
                })
                .unwrap_or(Matrix::IDENTITY);
            let child_ctm = state.ctm.concat(form_matrix);
            let form_clip = form_bbox.and_then(|bb| child_ctm.transform_rect(bb));
            // Preserve Empty clip instead of collapsing disjoint intersections into ClipState::None (Astra M5 S3).
            let child_clip = match (state.clip, form_clip) {
                (ClipState::Empty, _) => ClipState::Empty,
                (ClipState::Rect(a), Some(b)) => intersect_rect(a, b).map_or(ClipState::Empty, ClipState::Rect),
                (ClipState::Rect(a), None) => ClipState::Rect(a),
                (ClipState::None, Some(b)) => ClipState::Rect(b),
                (ClipState::None, None) => ClipState::None,
            };
            if child_clip == ClipState::Empty {
                return Ok(());
            }
            if depth >= MAX_XOBJECT_DEPTH || obj_id.is_some_and(|id| !budget.active_forms.insert(id)) {
                budget.complete = false;
                if let Some(world) = form_clip {
                    record_bounds(state.clip, world, &mut budget.bounds);
                }
                return Ok(());
            }
            let form_res = stream.dict.get(b"Resources").ok().and_then(|o| deref(reader, o)).and_then(|o| match o {
                Object::Dictionary(d) => Some(d),
                _ => None,
            });
            let res_ref = form_res.as_ref().or(resources);
            let decoded = decompress_bounded(&mut stream, &mut budget.bytes_left);
            if let Ok(raw) = decoded
                && let Ok(content) = Content::decode(&raw)
            {
                let mut child_state = GState {
                    ctm: child_ctm,
                    clip: child_clip,
                    ..state.clone()
                };
                let mut child_stack = Vec::new();
                let mut path_bbox = None;
                let mut path_pure_rect = true;
                let mut pending_clip = false;
                let mut in_text = false;
                let mut tm = Matrix::IDENTITY;
                let mut tlm = Matrix::IDENTITY;
                let saved_uncertain = budget.tm_advance_uncertain;
                let saved_scope = budget.res_scope;
                budget.tm_advance_uncertain = false;
                if form_res.is_some() {
                    budget.res_scope = budget.next_res_scope;
                    budget.next_res_scope = budget.next_res_scope.saturating_add(1);
                }
                let walk_res = walk_ops(
                    reader,
                    res_ref,
                    &content.operations,
                    depth + 1,
                    &mut child_state,
                    &mut child_stack,
                    &mut path_bbox,
                    &mut path_pure_rect,
                    &mut pending_clip,
                    &mut in_text,
                    &mut tm,
                    &mut tlm,
                    budget,
                );
                budget.tm_advance_uncertain = saved_uncertain;
                budget.res_scope = saved_scope;
                if walk_res.is_err() {
                    budget.complete = false;
                    if let Some(world) = form_clip {
                        record_bounds(state.clip, world, &mut budget.bounds);
                    }
                }
            } else {
                budget.complete = false;
                if let Some(world) = form_clip {
                    record_bounds(state.clip, world, &mut budget.bounds);
                }
            }
            if let Some(id) = obj_id {
                budget.active_forms.remove(&id);
            }
        }
        _ => {
            budget.complete = false;
        }
    }
    Ok(())
}

fn resolve_box_font_metrics(reader: &IndexedReader, resources: Option<&Dictionary>, name: &[u8]) -> BoxFontMetrics {
    let mut out = BoxFontMetrics::default();
    let Some(res) = resources else { return out };
    let Some(Object::Dictionary(fonts)) = res.get(b"Font").ok().and_then(|o| deref(reader, o)) else {
        return out;
    };
    let Some(Object::Dictionary(fdict)) = fonts.get(name).ok().and_then(|o| deref(reader, o)) else {
        return out;
    };
    let subtype = fdict.get(b"Subtype").ok().and_then(|o| o.as_name().ok());
    if subtype != Some(b"Type0")
        && let Ok(first_char) = fdict.get(b"FirstChar").and_then(|o| o.as_i64())
        && let Some(Object::Array(widths)) = fdict.get(b"Widths").ok().and_then(|o| deref(reader, o))
        && (0..=255).contains(&first_char)
    {
        let mut table = [600.0f32; 256];
        let mut max_w = 600.0f32;
        for (i, obj) in widths.iter().take(256).enumerate() {
            let code = (first_char as usize) + i;
            if code >= 256 {
                break;
            }
            if let Some(w) = deref(reader, obj).and_then(|o| arg_f32(&o))
                && (0.0..=4000.0).contains(&w)
            {
                table[code] = w;
                max_w = max_w.max(w);
            }
        }
        out.simple_widths = Some(table);
        out.fallback_advance_per_byte = max_w;
    } else if subtype == Some(b"Type0") {
        // Composite/CID fonts typically use 2-byte codes; use conservative max width from DW/W (capped safely).
        let mut max_w = 1000.0f32;
        if let Some(Object::Array(descs)) = fdict.get(b"DescendantFonts").ok().and_then(|o| deref(reader, o))
            && let Some(Object::Dictionary(cid)) = descs.first().and_then(|o| deref(reader, o))
            && let Some(dw) = cid.get(b"DW").ok().and_then(|o| deref(reader, o)).and_then(|o| arg_f32(&o))
            && (0.0..=4000.0).contains(&dw)
        {
            max_w = max_w.max(dw);
        }
        out.fallback_advance_per_byte = max_w;
    }
    if let Some(Object::Dictionary(fd)) = fdict.get(b"FontDescriptor").ok().and_then(|o| deref(reader, o)) {
        if let Some(asc) = fd.get(b"Ascent").ok().and_then(|o| deref(reader, o)).and_then(|o| arg_f32(&o))
            && (0.0..=3000.0).contains(&asc)
        {
            out.ascent_em = out.ascent_em.max(asc / 1000.0);
        }
        if let Some(desc) = fd.get(b"Descent").ok().and_then(|o| deref(reader, o)).and_then(|o| arg_f32(&o))
            && (-3000.0..=0.0).contains(&desc)
        {
            out.descent_em = out.descent_em.max((-desc) / 1000.0);
        }
    }
    out
}

/// Returns `(min_x, max_x, final_advance, any_glyphs, ascent_em, descent_em)` in text space so `TJ` arrays
/// with positive positioning adjustments shifting glyphs left of origin are measured accurately (Astra M5 R4).
fn measure_text_advance(op: &str, args: &[Object], state: &GState, budget: &mut WalkBudget) -> (f32, f32, f32, bool, f32, f32) {
    let metrics = state.font_key.as_ref().and_then(|key| budget.font_cache.get(key));
    let default_metrics = BoxFontMetrics::default();
    let m = metrics.unwrap_or(&default_metrics);
    let fs = state.font_size.max(0.5);
    let hs = state.horiz_scale;
    let tc = state.char_spacing;
    let tw = state.word_spacing;
    let has_exact_widths = m.simple_widths.is_some();
    let mut advance_uncertain = budget.tm_advance_uncertain;
    let mut uncertain_leftward = (!has_exact_widths || advance_uncertain) && (tc < 0.0 || tw < 0.0);
    let str_advance = |bytes: &[u8]| -> f32 {
        let mut adv = 0.0f32;
        if let Some(table) = m.simple_widths {
            for &b in bytes {
                adv += (table[usize::from(b)] / 1000.0) * fs * hs + tc * hs;
                if b == b' ' {
                    adv += tw * hs;
                }
            }
        } else {
            let per = (m.fallback_advance_per_byte / 1000.0) * fs * hs + tc.max(0.0) * hs;
            adv += bytes.len() as f32 * per;
        }
        adv.max(0.0)
    };
    let (min_x, max_x, final_adv, any_glyphs) = match op {
        "Tj" | "'" => args.first().and_then(|o| o.as_str().ok()).map_or((0.0, 0.0, 0.0, false), |b| {
            let a = str_advance(b);
            let drawn = !b.is_empty() && a > 0.0;
            if drawn && !has_exact_widths {
                advance_uncertain = true;
            }
            (0.0, a, a, drawn)
        }),
        "\"" => args.get(2).and_then(|o| o.as_str().ok()).map_or((0.0, 0.0, 0.0, false), |b| {
            let a = str_advance(b);
            let drawn = !b.is_empty() && a > 0.0;
            if drawn && !has_exact_widths {
                advance_uncertain = true;
            }
            (0.0, a, a, drawn)
        }),
        "TJ" => {
            let Some(Object::Array(arr)) = args.first() else {
                return (0.0, 0.0, 0.0, false, m.ascent_em, m.descent_em);
            };
            let mut cur_min = 0.0f32;
            let mut cur_max = 0.0f32;
            let mut min_x = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut any_glyphs = false;
            for item in arr {
                match item {
                    Object::String(bytes, _) => {
                        let adv = str_advance(bytes);
                        if !bytes.is_empty() && adv > 0.0 {
                            min_x = min_x.min(cur_min);
                            if has_exact_widths {
                                cur_min += adv;
                            } else {
                                advance_uncertain = true;
                            }
                            cur_max += adv;
                            max_x = max_x.max(cur_max);
                            any_glyphs = true;
                        }
                    }
                    Object::Real(n) if n.is_finite() => {
                        let delta = -(*n as f32 / 1000.0) * fs * hs;
                        if advance_uncertain && delta < 0.0 {
                            uncertain_leftward = true;
                        }
                        cur_min += delta;
                        cur_max += delta;
                    }
                    Object::Integer(n) => {
                        let delta = -(*n as f32 / 1000.0) * fs * hs;
                        if advance_uncertain && delta < 0.0 {
                            uncertain_leftward = true;
                        }
                        cur_min += delta;
                        cur_max += delta;
                    }
                    _ => {}
                }
            }
            if any_glyphs {
                (min_x, max_x, cur_max, true)
            } else {
                (0.0, 0.0, cur_max, false)
            }
        }
        _ => (0.0, 0.0, 0.0, false),
    };
    budget.tm_advance_uncertain = advance_uncertain;
    if uncertain_leftward {
        budget.complete = false;
    }
    (min_x, max_x, final_adv, any_glyphs, m.ascent_em, m.descent_em)
}

fn arg_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Real(r) if r.is_finite() => Some(*r as f32),
        Object::Integer(i) => Some(*i as f32),
        _ => None,
    }
}

fn matrix_from_args(args: &[Object]) -> Option<Matrix> {
    Some(Matrix {
        a: arg_f32(&args[0])?,
        b: arg_f32(&args[1])?,
        c: arg_f32(&args[2])?,
        d: arg_f32(&args[3])?,
        e: arg_f32(&args[4])?,
        f: arg_f32(&args[5])?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::BytesSource;

    /// Builds a minimal PDF mirroring the real AirPrint / `pdftopdf` bug from the owner's Downloads PDF:
    /// Landscape A4 `/MediaBox [0 0 841.89 595.28]` while the content stream draws an A4 portrait image
    /// `[0.05, 0, 595.23, 841.89]` so the top ~247 pt is clipped off-page.
    fn landscape_clipping_portrait_pdf() -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n");
        let mut offsets = vec![0usize];
        let mut add_obj = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        add_obj(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        add_obj(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        add_obj(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 841.8898 595.2756] /Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        );
        add_obj(b"4 0 obj\n<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x00\nendstream\nendobj\n");
        let content = b"q 0.0485 0 595.1786 841.8898 re W n q 0 842.8497 -595.1786 0 595.2271 0 cm /Im1 Do Q Q\n";
        let stream_obj = format!(
            "5 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
            content.len(),
            std::str::from_utf8(content).unwrap()
        );
        add_obj(stream_obj.as_bytes());
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for &off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    /// Failure: `inspect_page_box` misses portrait content clipped outside a landscape `/MediaBox` (the real
    /// AirPrint / `pdftopdf` bug reported by the owner), or Fit-to-Content / Swap Orientation fails to recover it.
    #[test]
    fn detects_and_uncrops_portrait_content_clipped_by_landscape_mediabox() {
        let reader = IndexedReader::open(BytesSource::new(landscape_clipping_portrait_pdf().into())).unwrap();
        let info = inspect_page_box(&reader, 0).unwrap();
        assert!((info.media_box[2] - 841.8898).abs() < 0.05);
        assert!((info.media_box[3] - 595.2756).abs() < 0.05);
        assert!(info.has_clipped_content, "must detect portrait image extending to y=841.89 beyond y=595.28");
        let cb = info.content_bounds.expect("content bounds");
        assert!((cb[0] - 0.0485).abs() < 0.1);
        assert!((cb[2] - 595.2271).abs() < 0.1);
        assert!((cb[3] - 841.8898).abs() < 0.1);

        let fitted = compute_box_edit(&info, None, PageBoxAction::FitContent { margin_pt: 0.0 }).unwrap();
        assert!(fitted.crop_box.is_none(), "expanding MediaBox clears CropBox");
        assert!((fitted.media_box_pt()[2] - 595.23).abs() < 0.1);
        assert!((fitted.media_box_pt()[3] - 841.89).abs() < 0.1);

        let swapped = compute_box_edit(&info, None, PageBoxAction::SwapOrientation).unwrap();
        assert!((swapped.media_box_pt()[2] - 595.28).abs() < 0.1);
        assert!((swapped.media_box_pt()[3] - 841.89).abs() < 0.1);
    }

    /// Failure: inset crop, negative inset uncrop, shift reframe, or reset crop produces invalid or wrong boxes.
    #[test]
    fn inset_shift_and_reset_crop_behave_losslessly() {
        let info = PageBoxInfo {
            media_box: [0.0, 0.0, 612.0, 792.0],
            crop_box: None,
            visible_box: [0.0, 0.0, 612.0, 792.0],
            content_bounds: Some([50.0, 60.0, 562.0, 732.0]),
            has_clipped_content: false,
            has_crop: false,
            rotate_deg: 0,
            user_unit: 1.0,
            complete: true,
        };
        let cropped = compute_box_edit(
            &info,
            None,
            PageBoxAction::Inset {
                top: 36.0,
                right: 36.0,
                bottom: 36.0,
                left: 36.0,
            },
        )
        .unwrap();
        assert_eq!(cropped.media_box_pt(), [0.0, 0.0, 612.0, 792.0]);
        assert_eq!(cropped.crop_box_pt(), Some([36.0, 36.0, 576.0, 756.0]));

        let shifted = compute_box_edit(&info, Some(cropped), PageBoxAction::Shift { dx: 10.0, dy: -20.0 }).unwrap();
        assert_eq!(shifted.crop_box_pt(), Some([26.0, 56.0, 566.0, 776.0]));

        let reset = compute_box_edit(&info, Some(cropped), PageBoxAction::ResetCrop).unwrap();
        assert_eq!(reset.crop_box, None);
        assert_eq!(reset.media_box_pt(), [0.0, 0.0, 612.0, 792.0]);

        // S2: Reset after an earlier MediaBox expansion/swap must restore the ORIGINAL info.media_box!
        let swapped = compute_box_edit(&info, None, PageBoxAction::SwapOrientation).unwrap();
        assert_eq!(swapped.media_box_pt(), [0.0, 0.0, 792.0, 612.0]);
        let reset_after_swap = compute_box_edit(&info, Some(swapped), PageBoxAction::ResetCrop).unwrap();
        assert_eq!(reset_after_swap.media_box_pt(), [0.0, 0.0, 612.0, 792.0]);

        // S3: Incomplete measurement refuses automatic shrinking (`FitContent`).
        let mut incomplete = info;
        incomplete.complete = false;
        assert_eq!(
            compute_box_edit(&incomplete, None, PageBoxAction::FitContent { margin_pt: 0.0 }),
            Err(PageBoxError::TooComplex)
        );
        // S3: UserUnit scales point margins into user space.
        let mut uu = info;
        uu.user_unit = 2.0;
        let fit_uu = compute_box_edit(&uu, None, PageBoxAction::FitContent { margin_pt: 20.0 }).unwrap();
        assert_eq!(fit_uu.visible_box_pt(), [40.0, 50.0, 572.0, 742.0]);

        // Over-cropping to empty area must fail cleanly.
        assert_eq!(
            compute_box_edit(
                &info,
                None,
                PageBoxAction::Inset {
                    top: 400.0,
                    right: 0.0,
                    bottom: 400.0,
                    left: 0.0
                }
            ),
            Err(PageBoxError::EmptyVisibleBox)
        );
    }

    /// Failure: saving a Fit-to-Content uncrop or extracting a page with a page-box edit loses the updated
    /// `/MediaBox` or fails round-trip verification.
    #[test]
    fn save_and_extract_round_trip_uncrops_clipped_landscape_pdf_to_portrait() {
        use crate::save::{NoHooks, PageBoxChange, PageRef, SaveRequest, Target, extract_pages_with_password, save};
        use recto_testpdf::TempPdf;

        let pdf = TempPdf::new("m5_uncrop_save.pdf", &landscape_clipping_portrait_pdf());
        let stamp = recto_platform::file_stamp(&pdf.0).unwrap();
        let reader = crate::save::open_for_save(&pdf.0).unwrap();
        let info = inspect_page_box(&reader, 0).unwrap();
        assert!(info.has_clipped_content);
        let edit = compute_box_edit(&info, None, PageBoxAction::FitContent { margin_pt: 0.0 }).unwrap();

        let out_extract = pdf.0.with_file_name("m5_uncrop_extracted.pdf");
        let req = SaveRequest {
            path: &pdf.0,
            stamp: Some(stamp),
            file_pages: 1,
            pages: &[PageRef {
                source: 0,
                page: 0,
                quarter_turns: 0,
            }],
            added: &[],
            highlights: &[],
            highlights_gone: &[],
            text_edits: &[],
            box_edits: &[PageBoxChange { position: 0, edit }],
        };
        // First verify Extract writes a brand-new standalone uncropped PDF without modifying source.
        extract_pages_with_password(&req, None, &out_extract, false, &mut NoHooks).expect("extract uncropped page");
        let ext_reader = crate::save::open_for_save(&out_extract).unwrap();
        let ext_info = inspect_page_box(&ext_reader, 0).unwrap();
        assert!(!ext_info.has_clipped_content, "extracted uncropped PDF must no longer clip content");
        assert!((ext_info.media_box[2] - 595.23).abs() < 0.1);
        assert!((ext_info.media_box[3] - 841.89).abs() < 0.1);
        // Existing file without replace=true must be refused!
        assert!(extract_pages_with_password(&req, None, &out_extract, false, &mut NoHooks).is_err());

        // Now Save in-place and verify source is uncropped!
        save(&req, Target::Same, None, &mut NoHooks).expect("save uncropped page in place");
        let saved_reader = crate::save::open_for_save(&pdf.0).unwrap();
        let saved_info = inspect_page_box(&saved_reader, 0).unwrap();
        assert!(!saved_info.has_clipped_content);
        assert!((saved_info.media_box[3] - 841.89).abs() < 0.1);
        let _ = std::fs::remove_file(&out_extract);
    }

    /// Failure (Astra M5 S14): `40 w 100 100 200 200 re S` clips 20 pt off every stroked side on zero-margin
    /// Fit-to-Content, or an unresolved `/Missing Do` XObject is treated as complete and allows shrinking.
    #[test]
    fn stroke_width_and_unresolved_xobject_prevent_clipping_in_fit_to_content() {
        use lopdf::{BytesSource, Dictionary, Document, Object, Stream};
        let make_pdf = |stream_bytes: &[u8]| -> Vec<u8> {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let sid = doc.add_object(Stream::new(Dictionary::new(), stream_bytes.to_vec()));
            let pid = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Page".to_vec())),
                ("Parent", Object::Reference(pages_id)),
                ("MediaBox", Object::Array(vec![0.into(), 0.into(), 600.into(), 600.into()])),
                ("Contents", Object::Reference(sid)),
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
            let mut out = Vec::new();
            #[allow(clippy::disallowed_methods)]
            doc.save_to(&mut out).unwrap();
            out
        };
        let stroked = make_pdf(b"40 w 100 100 200 200 re S\n");
        let r1 = IndexedReader::open(BytesSource::new(stroked.into())).unwrap();
        let info1 = inspect_page_box(&r1, 0).unwrap();
        assert!(info1.complete);
        let cb1 = info1.content_bounds.expect("stroked rect bounds");
        assert!(
            cb1[0] <= 80.1 && cb1[1] <= 80.1 && cb1[2] >= 319.9 && cb1[3] >= 319.9,
            "S14: 40 w stroke on 100,100..300,300 must expand to at least [80,80,320,320], got {cb1:?}"
        );
        let fit1 = compute_box_edit(&info1, None, PageBoxAction::FitContent { margin_pt: 0.0 }).unwrap();
        let vis1 = fit1.visible_box_pt();
        assert!(vis1[0] <= 80.1 && vis1[1] <= 80.1 && vis1[2] >= 319.9 && vis1[3] >= 319.9);

        let missing_xobj = make_pdf(b"100 100 50 50 re f /Missing Do\n");
        let r2 = IndexedReader::open(BytesSource::new(missing_xobj.into())).unwrap();
        let info2 = inspect_page_box(&r2, 0).unwrap();
        assert!(!info2.complete, "S14: unresolved XObject must mark measurement incomplete");
        assert!(
            compute_box_edit(&info2, None, PageBoxAction::FitContent { margin_pt: 0.0 }).is_err(),
            "S14: incomplete measurement must refuse shrinking Fit-to-Content"
        );

        // S14 (Round 3): Sharp miter join with `30 M 10 w` must expand by 0.5*10*30 = 150 pt (not clamp to 10!),
        // and extreme `200 M` must mark measurement incomplete!
        let sharp_miter = make_pdf(b"10 w 30 M 200 200 m 300 200 l 200 210 l S\n");
        let r3 = IndexedReader::open(BytesSource::new(sharp_miter.into())).unwrap();
        let info3 = inspect_page_box(&r3, 0).unwrap();
        assert!(info3.complete);
        let cb3 = info3.content_bounds.expect("sharp miter bounds");
        assert!(cb3[0] <= 50.1 && cb3[2] >= 449.9, "S14: 30 M miter pad must be 150 pt, got {cb3:?}");

        let extreme_miter = make_pdf(b"10 w 200 M 200 200 m 300 200 l 200 210 l S\n");
        let r4 = IndexedReader::open(BytesSource::new(extreme_miter.into())).unwrap();
        let info4 = inspect_page_box(&r4, 0).unwrap();
        assert!(!info4.complete, "S14: miter limit > 100 must mark measurement incomplete");

        // R4: `TJ` with positive positioning adjustment shifting glyphs LEFT of starting origin MUST NOT be clipped!
        let left_tj = make_pdf(b"BT /F1 12 Tf 200 300 Td [ 10000 (Leftward) ] TJ ET\n");
        let r5 = IndexedReader::open(BytesSource::new(left_tj.into())).unwrap();
        let info5 = inspect_page_box(&r5, 0).unwrap();
        assert!(info5.complete);
        let cb5 = info5.content_bounds.expect("leftward TJ bounds");
        assert!(
            cb5[0] <= 80.5,
            "R4: positive TJ adjustment 10000 at 12pt shifts 120pt left of x=200 (to x=80), got {cb5:?}"
        );

        // R5/R6 #2: Real Font resources with Standard-14 Courier `/F1` (no `/Widths`) and explicit-width `/F2`.
        // Verify BOTH single-font `[(AAAAAAAAAA) 10000 (X)] TJ` AND mixed-font `(AAAAAAAAAA) Tj /F2 10 Tf [10000 (X)] TJ`
        // preserve advance uncertainty across `Tf`, mark measurement incomplete, and refuse unsafe Fit shrinking!
        let make_font_pdf = |stream_bytes: &[u8]| -> Vec<u8> {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let f1 = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Font".to_vec())),
                ("Subtype", Object::Name(b"Type1".to_vec())),
                ("BaseFont", Object::Name(b"Courier".to_vec())),
            ]));
            let f2 = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Font".to_vec())),
                ("Subtype", Object::Name(b"Type1".to_vec())),
                ("BaseFont", Object::Name(b"Helvetica".to_vec())),
                ("FirstChar", Object::Integer(32)),
                ("LastChar", Object::Integer(122)),
                ("Widths", Object::Array(vec![Object::Integer(600); 91])),
            ]));
            let res = doc.add_object(Dictionary::from_iter([(
                "Font",
                Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(f1)), ("F2", Object::Reference(f2))])),
            )]));
            let s = doc.add_object(Stream::new(Dictionary::new(), stream_bytes.to_vec()));
            let p = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Page".to_vec())),
                ("Parent", Object::Reference(pages_id)),
                ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                ("Resources", Object::Reference(res)),
                ("Contents", Object::Reference(s)),
            ]));
            doc.objects.insert(
                pages_id,
                Object::Dictionary(Dictionary::from_iter([
                    ("Type", Object::Name(b"Pages".to_vec())),
                    ("Kids", Object::Array(vec![Object::Reference(p)])),
                    ("Count", Object::Integer(1)),
                ])),
            );
            let cat = doc.add_object(Dictionary::from_iter([
                ("Type", Object::Name(b"Catalog".to_vec())),
                ("Pages", Object::Reference(pages_id)),
            ]));
            doc.trailer.set("Root", cat);
            let mut out = Vec::new();
            #[allow(clippy::disallowed_methods)]
            doc.save_to(&mut out).unwrap();
            out
        };
        let courier_tj = make_font_pdf(b"BT /F1 10 Tf 200 400 Td [(AAAAAAAAAA) 10000 (X)] TJ ET\n");
        let r6 = IndexedReader::open(BytesSource::new(courier_tj.into())).unwrap();
        let info6 = inspect_page_box(&r6, 0).unwrap();
        assert!(!info6.complete, "R5 #2: Standard-14 Courier without /Widths leftward TJ must mark incomplete");
        let cb6 = info6.content_bounds.expect("Courier TJ bounds");
        assert!(cb6[0] <= 160.0, "R5 #2: conservative lower bound must cover X at x=160, got {cb6:?}");
        assert!(
            compute_box_edit(&info6, None, PageBoxAction::FitContent { margin_pt: 0.0 }).is_err(),
            "R5 #2: incomplete Courier leftward TJ must refuse unsafe shrinking"
        );

        let mixed_tj = make_font_pdf(b"BT /F1 10 Tf 200 400 Td (AAAAAAAAAA) Tj /F2 10 Tf [10000 (X)] TJ ET\n");
        let r7 = IndexedReader::open(BytesSource::new(mixed_tj.into())).unwrap();
        let info7 = inspect_page_box(&r7, 0).unwrap();
        assert!(
            !info7.complete,
            "R6 #2: mixed-font Courier -> explicit-width /F2 leftward TJ must preserve advance uncertainty"
        );
        assert!(
            compute_box_edit(&info7, None, PageBoxAction::FitContent { margin_pt: 0.0 }).is_err(),
            "R6 #2: mixed-font uncertain advance must refuse unsafe Fit shrinking"
        );

        // R7 #2: Page defines explicit-width `/F1`; Form XObject defines its OWN `/Resources` with `/F1` = Courier
        // without `/Widths`. Page draws with `/F1` first (populating page cache), then invokes Form `/Fm1 Do`.
        // Resource-scoped font cache MUST NOT mask the Form's Courier `/F1` with the page's `/F1`!
        let mut doc8 = Document::with_version("1.7");
        let pages_id8 = doc8.new_object_id();
        let page_f1 = doc8.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Font".to_vec())),
            ("Subtype", Object::Name(b"Type1".to_vec())),
            ("BaseFont", Object::Name(b"Helvetica".to_vec())),
            ("FirstChar", Object::Integer(32)),
            ("LastChar", Object::Integer(122)),
            ("Widths", Object::Array(vec![Object::Integer(600); 91])),
        ]));
        let form_f1 = doc8.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Font".to_vec())),
            ("Subtype", Object::Name(b"Type1".to_vec())),
            ("BaseFont", Object::Name(b"Courier".to_vec())),
        ]));
        let form_res = doc8.add_object(Dictionary::from_iter([(
            "Font",
            Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(form_f1))])),
        )]));
        let form_stream = doc8.add_object(Stream::new(
            Dictionary::from_iter([
                ("Type", Object::Name(b"XObject".to_vec())),
                ("Subtype", Object::Name(b"Form".to_vec())),
                ("BBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                ("Resources", Object::Reference(form_res)),
            ]),
            b"BT /F1 10 Tf 200 400 Td [(AAAAAAAAAA) 10000 (X)] TJ ET\n".to_vec(),
        ));
        let page_res8 = doc8.add_object(Dictionary::from_iter([
            ("Font", Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(page_f1))]))),
            ("XObject", Object::Dictionary(Dictionary::from_iter([("Fm1", Object::Reference(form_stream))]))),
        ]));
        let page_stream8 = doc8.add_object(Stream::new(Dictionary::new(), b"BT /F1 10 Tf 200 500 Td (Hi) Tj ET\n/Fm1 Do\n".to_vec()));
        let page_id8 = doc8.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Page".to_vec())),
            ("Parent", Object::Reference(pages_id8)),
            ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
            ("Resources", Object::Reference(page_res8)),
            ("Contents", Object::Reference(page_stream8)),
        ]));
        doc8.objects.insert(
            pages_id8,
            Object::Dictionary(Dictionary::from_iter([
                ("Type", Object::Name(b"Pages".to_vec())),
                ("Kids", Object::Array(vec![Object::Reference(page_id8)])),
                ("Count", Object::Integer(1)),
            ])),
        );
        let cat8 = doc8.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Catalog".to_vec())),
            ("Pages", Object::Reference(pages_id8)),
        ]));
        doc8.trailer.set("Root", cat8);
        let mut out8 = Vec::new();
        #[allow(clippy::disallowed_methods)]
        doc8.save_to(&mut out8).unwrap();
        let r8 = IndexedReader::open(BytesSource::new(out8.into())).unwrap();
        let info8 = inspect_page_box(&r8, 0).unwrap();
        assert!(
            !info8.complete,
            "R7 #2: Form XObject's Courier /F1 must not be masked by page's cached explicit-width /F1"
        );
        let cb8 = info8.content_bounds.expect("Form Courier TJ bounds");
        assert!(cb8[0] <= 160.0, "R7 #2: Form conservative lower bound must cover X at x=160, got {cb8:?}");
        assert!(
            compute_box_edit(&info8, None, PageBoxAction::FitContent { margin_pt: 0.0 }).is_err(),
            "R7 #2: Form Courier leftward TJ must refuse unsafe Fit shrinking"
        );

        // R8: Inherited font across Form XObject! Page selects Standard-14 Courier `/F1` (no `/Widths`) at 10pt,
        // then invokes Form `/Fm1 Do` whose own `/Resources` defines `/F1` with explicit 1000-unit `/Widths` and
        // draws `BT 200 400 Td [(AAAAAAAAAA) 10000 (X)] TJ ET` WITHOUT a new `Tf`. The Form inherits the page's
        // Courier binding (not the Form's `/F1`), so measurement MUST be incomplete and cover x=160!
        let mut doc9 = Document::with_version("1.7");
        let pages_id9 = doc9.new_object_id();
        let page_courier = doc9.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Font".to_vec())),
            ("Subtype", Object::Name(b"Type1".to_vec())),
            ("BaseFont", Object::Name(b"Courier".to_vec())),
        ]));
        let form_1000 = doc9.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Font".to_vec())),
            ("Subtype", Object::Name(b"Type1".to_vec())),
            ("BaseFont", Object::Name(b"Helvetica".to_vec())),
            ("FirstChar", Object::Integer(32)),
            ("LastChar", Object::Integer(122)),
            ("Widths", Object::Array(vec![Object::Integer(1000); 91])),
        ]));
        let form_res9 = doc9.add_object(Dictionary::from_iter([(
            "Font",
            Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(form_1000))])),
        )]));
        let form_stream9 = doc9.add_object(Stream::new(
            Dictionary::from_iter([
                ("Type", Object::Name(b"XObject".to_vec())),
                ("Subtype", Object::Name(b"Form".to_vec())),
                ("BBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
                ("Resources", Object::Reference(form_res9)),
            ]),
            b"BT 200 400 Td [(AAAAAAAAAA) 10000 (X)] TJ ET\n".to_vec(),
        ));
        let page_res9 = doc9.add_object(Dictionary::from_iter([
            ("Font", Object::Dictionary(Dictionary::from_iter([("F1", Object::Reference(page_courier))]))),
            ("XObject", Object::Dictionary(Dictionary::from_iter([("Fm1", Object::Reference(form_stream9))]))),
        ]));
        let page_stream9 = doc9.add_object(Stream::new(Dictionary::new(), b"/F1 10 Tf\n/Fm1 Do\n".to_vec()));
        let page_id9 = doc9.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Page".to_vec())),
            ("Parent", Object::Reference(pages_id9)),
            ("MediaBox", Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()])),
            ("Resources", Object::Reference(page_res9)),
            ("Contents", Object::Reference(page_stream9)),
        ]));
        doc9.objects.insert(
            pages_id9,
            Object::Dictionary(Dictionary::from_iter([
                ("Type", Object::Name(b"Pages".to_vec())),
                ("Kids", Object::Array(vec![Object::Reference(page_id9)])),
                ("Count", Object::Integer(1)),
            ])),
        );
        let cat9 = doc9.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Catalog".to_vec())),
            ("Pages", Object::Reference(pages_id9)),
        ]));
        doc9.trailer.set("Root", cat9);
        let mut out9 = Vec::new();
        #[allow(clippy::disallowed_methods)]
        doc9.save_to(&mut out9).unwrap();
        let r9 = IndexedReader::open(BytesSource::new(out9.into())).unwrap();
        let info9 = inspect_page_box(&r9, 0).unwrap();
        assert!(
            !info9.complete,
            "R8: Form inheriting page Courier /F1 must not resolve against Form's 1000-unit /F1"
        );
        let cb9 = info9.content_bounds.expect("inherited Courier TJ bounds");
        assert!(
            cb9[0] <= 160.0,
            "R8: inherited Courier conservative lower bound must cover X at x=160, got {cb9:?}"
        );
        assert!(
            compute_box_edit(&info9, None, PageBoxAction::FitContent { margin_pt: 0.0 }).is_err(),
            "R8: inherited Courier leftward TJ must refuse unsafe Fit shrinking"
        );
    }
}
