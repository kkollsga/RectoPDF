//! Bounded PDF content-stream parser and verified editable-block detector (including running headers/footers).

use super::fonts::{PageFonts, obj_as_f32};
use super::model::{
    BlockGeometry, BlockKind, EditRefusal, EditableBlock, MAX_BLOCKS_PER_PAGE, MAX_GSTATE_DEPTH, MAX_PAGE_TEXT_BYTES, MAX_RESOURCE_NAME_BYTES, MAX_TEXT_RUNS,
    OpSpan, PdfRect, TextAlign, TextColor, TextEditError, TextStyle, block_id_and_hash,
};
pub(crate) use super::stream::page_resources_and_fonts_checked;
use super::stream::{
    XObjectKind, decode_content_streams, decode_text_op, load_aux_resources, mul_matrix, page_rect, parse_matrix, partial_bt_split_is_safe,
    span_has_side_effect_ops, spans_overlap, transform_rect,
};
use lopdf::content::Operation;
use lopdf::{Dictionary, IndexedReader, Object, ObjectId};
use std::collections::HashMap;
use std::sync::Arc;
use unicode_bidi::BidiInfo;

/// Full decoded content of a single page ready for inspection or rewriting.
pub(crate) struct DecodedPage {
    pub(crate) page_id: ObjectId,
    pub(crate) page_dict: Dictionary,
    pub(crate) page_box: PdfRect,
    /// Original `/Contents` stream references (kept verbatim for untouched streams during rewrite).
    pub(crate) stream_objects: Vec<Object>,
    pub(crate) streams: Vec<Vec<Operation>>,
    pub(crate) fonts: PageFonts,
    pub(crate) properties: HashMap<Vec<u8>, bool>,
    pub(crate) xobjects: HashMap<Vec<u8>, XObjectKind>,
}

/// Captures the exact PDF graphics & text state active at a specific operation index (used both when splitting a
/// multi-block `BT..ET` stream cleanly and when preserving persistent state after a whole-`BT..ET` replacement).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SavedTextState {
    pub(crate) font_name: Vec<u8>,
    pub(crate) font_size: f32,
    pub(crate) tm: [f32; 6],
    pub(crate) tlm: [f32; 6],
    pub(crate) leading: f32,
    pub(crate) char_spacing: f32,
    pub(crate) word_spacing: f32,
    pub(crate) horiz_scale: f32,
    pub(crate) rise: f32,
    pub(crate) render_mode: i64,
    pub(crate) fill_color: TextColor,
    /// True when the active non-stroking color space is a tracked Device color space (`DeviceGray`/`DeviceRGB`/`DeviceCMYK`).
    pub(crate) fill_color_is_device: bool,
}

/// Active PDF non-stroking color space tracked in `GState` across `q`/`Q` (Round 4 Blocking #3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum FillColorSpace {
    #[default]
    DeviceGray,
    DeviceRgb,
    DeviceCmyk,
    Unsupported,
}

/// Active PDF clipping region tracked in `GState` across `q`/`Q` (Blocking #3).
#[derive(Clone, Copy, Debug, PartialEq)]
enum ClipState {
    None,
    Rect(PdfRect),
    Complex,
}

/// Pending path, `BT` clipping/split state, and unknown-XObject flag carried across `/Contents` streams.
#[derive(Default)]
struct PendingPath {
    path_bbox: Option<PdfRect>,
    pending_rect: Option<PdfRect>,
    pending_has_non_rect: bool,
    pending_clip: bool,
    bt_had_clip_text: bool,
    in_split_bt: bool,
    has_unknown_xobject: bool,
}

fn intersect_rect(a: PdfRect, b: PdfRect) -> PdfRect {
    let x0 = a.x0.max(b.x0);
    let y0 = a.y0.max(b.y0);
    let x1 = a.x1.min(b.x1);
    let y1 = a.y1.min(b.y1);
    if x1 < x0 || y1 < y0 {
        PdfRect::new(x0, y0, x0, y0)
    } else {
        PdfRect::new(x0, y0, x1, y1)
    }
}

/// PDF graphics state saved/restored by `q`/`Q` (ISO 32000-1 Table 52: text state parameters, color space,
/// and active clipping path live inside graphics state; only `Tm` and `Tlm` are text-object-local).
#[derive(Clone, Debug)]
struct GState {
    ctm: [f32; 6],
    fill_color: TextColor,
    fill_color_space: FillColorSpace,
    clip: ClipState,
    font_name: Arc<[u8]>,
    font_name_oversized: bool,
    font_size: f32,
    leading: f32,
    char_spacing: f32,
    word_spacing: f32,
    horiz_scale: f32,
    rise: f32,
    render_mode: i64,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            fill_color: TextColor::default(),
            fill_color_space: FillColorSpace::DeviceGray,
            clip: ClipState::None,
            font_name: Arc::from(&b""[..]),
            font_name_oversized: false,
            font_size: 0.0,
            leading: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horiz_scale: 100.0,
            rise: 0.0,
            render_mode: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct PositionedRun {
    stream_index: usize,
    bt_index: usize,
    et_index: usize,
    op_index: usize,
    q_depth: usize,
    ctm: [f32; 6],
    clip: Option<PdfRect>,
    text: String,
    bbox: PdfRect,
    baseline_y: f32,
    style: TextStyle,
    refusal: Option<EditRefusal>,
}

#[derive(Clone, Debug)]
struct TextLine {
    runs: Vec<PositionedRun>,
    text: String,
    bbox: PdfRect,
    max_x1: f32,
    baseline_y: f32,
    style: TextStyle,
    refusal: Option<EditRefusal>,
}

/// Decodes a page's content stream(s) and font resources under strict untrusted-input caps.
pub(crate) fn decode_page(reader: &IndexedReader, page_index: usize) -> Result<DecodedPage, TextEditError> {
    let page_map = reader.page_map().map_err(|_| TextEditError::UnreadablePage)?;
    let entry = page_map.get(page_index).ok_or(TextEditError::PageOutOfRange)?;
    let page_id = entry.id();
    let Object::Dictionary(page_dict) = reader.resolve_object(page_id).map_err(|_| TextEditError::UnreadablePage)? else {
        return Err(TextEditError::UnreadablePage);
    };
    let page_box = page_rect(reader, entry);
    let fonts = PageFonts::load(reader, &page_dict);
    let (properties, xobjects) = load_aux_resources(reader, &page_dict);
    let (stream_objects, streams) = decode_content_streams(reader, &page_dict)?;
    Ok(DecodedPage {
        page_id,
        page_dict,
        page_box,
        stream_objects,
        streams,
        fonts,
        properties,
        xobjects,
    })
}

/// Inspects `page` and returns `(blocks, obstacles)` so rewrite can also verify zero overlap against obstacles.
pub(crate) fn inspect_decoded_page_with_obstacles(page: &DecodedPage) -> Result<(Vec<EditableBlock>, Vec<PdfRect>), TextEditError> {
    let mut runs: Vec<PositionedRun> = Vec::new();
    let mut obstacles: Vec<PdfRect> = Vec::new();
    let mut st = StreamState::new();
    let mut pending = PendingPath::default();
    let mut mcid_depth = 0usize;
    let mut mc_stack: Vec<bool> = Vec::new();
    let mut total_text_bytes = 0usize;

    // Carry graphics, text, pending path/clip, and marked-content state continuously across `/Contents` streams.
    for (stream_index, ops) in page.streams.iter().enumerate() {
        walk_stream(
            stream_index,
            ops,
            page,
            &mut st,
            &mut pending,
            &mut mcid_depth,
            &mut mc_stack,
            &mut total_text_bytes,
            &mut runs,
            &mut obstacles,
        )?;
    }

    if runs.is_empty() {
        return Ok((Vec::new(), obstacles));
    }

    let lines = group_runs_into_lines(runs, &page.fonts);
    let mut blocks = group_lines_into_blocks(lines, page.page_box, &page.fonts);
    if blocks.len() > MAX_BLOCKS_PER_PAGE {
        return Err(TextEditError::TooComplex("more than 512 text blocks on one page"));
    }

    let has_unverified_geometry = pending.has_unknown_xobject || page.fonts.fonts.values().any(|f| f.metrics_broken);
    // Verify ownership across ALL blocks (including refused siblings!) before promoting or clearing spans (B1).
    verify_disjoint_spans(&mut blocks, page);
    compute_safe_expansion_boxes(&mut blocks, &obstacles, page.page_box, has_unverified_geometry);
    Ok((blocks, obstacles))
}

/// Inspects `page_index` (0-based) of `reader` and returns all detected text blocks in reading order,
/// marking each block `editable: true` only when exact content-stream replacement is verified.
pub(crate) fn inspect_decoded_page(page: &DecodedPage) -> Result<Vec<EditableBlock>, TextEditError> {
    Ok(inspect_decoded_page_with_obstacles(page)?.0)
}

struct StreamState {
    gstack: Vec<GState>,
    tm: [f32; 6],
    tlm: [f32; 6],
    /// Set when any text op in the active `BT..ET` (including numeric-only `[222] TJ` with empty text)
    /// triggers unsafe backwards/overlapping positioning (Round 8 Blocking #1).
    bt_unsafe_spacing: bool,
}

impl StreamState {
    fn new() -> Self {
        Self {
            gstack: vec![GState::default()],
            tm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            tlm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            bt_unsafe_spacing: false,
        }
    }

    fn top(&self) -> &GState {
        self.gstack.last().expect("gstack non-empty")
    }

    fn top_mut(&mut self) -> &mut GState {
        self.gstack.last_mut().expect("gstack non-empty")
    }

    fn snapshot(&self) -> SavedTextState {
        let g = self.top();
        SavedTextState {
            font_name: g.font_name.as_ref().to_vec(),
            font_size: g.font_size,
            tm: self.tm,
            tlm: self.tlm,
            leading: g.leading,
            char_spacing: g.char_spacing,
            word_spacing: g.word_spacing,
            horiz_scale: g.horiz_scale,
            rise: g.rise,
            render_mode: g.render_mode,
            fill_color: g.fill_color,
            fill_color_is_device: g.fill_color_space != FillColorSpace::Unsupported,
        }
    }

    fn step_graphics(&mut self, op: &Operation, enforce_depth: bool) -> Result<bool, TextEditError> {
        match op.operator.as_str() {
            "q" => {
                if self.gstack.len() >= MAX_GSTATE_DEPTH {
                    if enforce_depth {
                        return Err(TextEditError::TooComplex("graphics state nesting exceeds 64"));
                    }
                    return Ok(true);
                }
                let top = self.top().clone();
                self.gstack.push(top);
            }
            "Q" => {
                if self.gstack.len() > 1 {
                    self.gstack.pop();
                }
            }
            "cm" if op.operands.len() == 6 => {
                if let Some(m) = parse_matrix(&op.operands) {
                    let top = self.top_mut();
                    let next = mul_matrix(m, top.ctm);
                    if next.iter().all(|v| v.is_finite()) {
                        top.ctm = next;
                    }
                }
            }
            "g" => {
                if let Some(v) = op.operands.first().and_then(obj_as_f32) {
                    let top = self.top_mut();
                    top.fill_color_space = FillColorSpace::DeviceGray;
                    top.fill_color = TextColor::Gray(v.clamp(0.0, 1.0));
                }
            }
            "rg" if op.operands.len() == 3 => {
                if let (Some(r), Some(g), Some(b)) = (obj_as_f32(&op.operands[0]), obj_as_f32(&op.operands[1]), obj_as_f32(&op.operands[2])) {
                    let top = self.top_mut();
                    top.fill_color_space = FillColorSpace::DeviceRgb;
                    top.fill_color = TextColor::Rgb([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]);
                }
            }
            "k" if op.operands.len() == 4 => {
                if let (Some(c), Some(m), Some(y), Some(k)) = (
                    obj_as_f32(&op.operands[0]),
                    obj_as_f32(&op.operands[1]),
                    obj_as_f32(&op.operands[2]),
                    obj_as_f32(&op.operands[3]),
                ) {
                    let top = self.top_mut();
                    top.fill_color_space = FillColorSpace::DeviceCmyk;
                    top.fill_color = TextColor::Cmyk([c.clamp(0.0, 1.0), m.clamp(0.0, 1.0), y.clamp(0.0, 1.0), k.clamp(0.0, 1.0)]);
                }
            }
            // Track non-stroking color spaces (`cs`, `sc`, `scn`) so DeviceRGB/Gray/CMYK colors are preserved
            // faithfully and ICC/Separation/Pattern color spaces fail closed (Round 4 Blocking #3).
            "cs" => {
                let top = self.top_mut();
                match op.operands.first().and_then(|o| o.as_name().ok()) {
                    Some(b"DeviceGray") => {
                        top.fill_color_space = FillColorSpace::DeviceGray;
                        top.fill_color = TextColor::Gray(0.0);
                    }
                    Some(b"DeviceRGB") => {
                        top.fill_color_space = FillColorSpace::DeviceRgb;
                        top.fill_color = TextColor::Rgb([0.0, 0.0, 0.0]);
                    }
                    Some(b"DeviceCMYK") => {
                        top.fill_color_space = FillColorSpace::DeviceCmyk;
                        top.fill_color = TextColor::Cmyk([0.0, 0.0, 0.0, 1.0]);
                    }
                    _ => {
                        top.fill_color_space = FillColorSpace::Unsupported;
                    }
                }
            }
            "sc" | "scn" => {
                let top = self.top_mut();
                match (top.fill_color_space, op.operands.as_slice()) {
                    (FillColorSpace::DeviceGray, [g]) if obj_as_f32(g).is_some() => {
                        top.fill_color = TextColor::Gray(obj_as_f32(g).expect("checked").clamp(0.0, 1.0));
                    }
                    (FillColorSpace::DeviceRgb, [r, g, b]) if obj_as_f32(r).is_some() && obj_as_f32(g).is_some() && obj_as_f32(b).is_some() => {
                        top.fill_color = TextColor::Rgb([
                            obj_as_f32(r).expect("checked").clamp(0.0, 1.0),
                            obj_as_f32(g).expect("checked").clamp(0.0, 1.0),
                            obj_as_f32(b).expect("checked").clamp(0.0, 1.0),
                        ]);
                    }
                    (FillColorSpace::DeviceCmyk, [c, m, y, k])
                        if obj_as_f32(c).is_some() && obj_as_f32(m).is_some() && obj_as_f32(y).is_some() && obj_as_f32(k).is_some() =>
                    {
                        top.fill_color = TextColor::Cmyk([
                            obj_as_f32(c).expect("checked").clamp(0.0, 1.0),
                            obj_as_f32(m).expect("checked").clamp(0.0, 1.0),
                            obj_as_f32(y).expect("checked").clamp(0.0, 1.0),
                            obj_as_f32(k).expect("checked").clamp(0.0, 1.0),
                        ]);
                    }
                    _ => {
                        top.fill_color_space = FillColorSpace::Unsupported;
                    }
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn step_text_state(&mut self, op: &Operation) -> bool {
        match op.operator.as_str() {
            "BT" => {
                self.tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                self.tlm = self.tm;
                self.bt_unsafe_spacing = false;
            }
            "Tf" if op.operands.len() >= 2 => {
                let top = self.top_mut();
                if let Ok(name) = op.operands[0].as_name() {
                    if name.len() <= MAX_RESOURCE_NAME_BYTES {
                        top.font_name = Arc::from(name);
                        top.font_name_oversized = false;
                    } else {
                        top.font_name = Arc::from(&b""[..]);
                        top.font_name_oversized = true;
                    }
                }
                if let Some(sz) = obj_as_f32(&op.operands[1])
                    && sz.is_finite()
                {
                    top.font_size = sz;
                }
            }
            "Tm" if op.operands.len() == 6 => {
                if let Some(m) = parse_matrix(&op.operands) {
                    self.tm = m;
                    self.tlm = m;
                }
            }
            "Td" if op.operands.len() == 2 => {
                if let (Some(tx), Some(ty)) = (obj_as_f32(&op.operands[0]), obj_as_f32(&op.operands[1])) {
                    self.tlm = mul_matrix([1.0, 0.0, 0.0, 1.0, tx, ty], self.tlm);
                    self.tm = self.tlm;
                }
            }
            "TD" if op.operands.len() == 2 => {
                if let (Some(tx), Some(ty)) = (obj_as_f32(&op.operands[0]), obj_as_f32(&op.operands[1])) {
                    self.top_mut().leading = -ty;
                    self.tlm = mul_matrix([1.0, 0.0, 0.0, 1.0, tx, ty], self.tlm);
                    self.tm = self.tlm;
                }
            }
            "T*" => {
                let leading = self.top().leading;
                self.tlm = mul_matrix([1.0, 0.0, 0.0, 1.0, 0.0, -leading], self.tlm);
                self.tm = self.tlm;
            }
            "TL" => {
                if let Some(v) = op.operands.first().and_then(obj_as_f32)
                    && v.is_finite()
                {
                    self.top_mut().leading = v;
                }
            }
            "Tc" => {
                if let Some(v) = op.operands.first().and_then(obj_as_f32)
                    && v.is_finite()
                {
                    self.top_mut().char_spacing = v;
                }
            }
            "Tw" => {
                if let Some(v) = op.operands.first().and_then(obj_as_f32)
                    && v.is_finite()
                {
                    self.top_mut().word_spacing = v;
                }
            }
            "Tz" => {
                if let Some(v) = op.operands.first().and_then(obj_as_f32)
                    && v.is_finite()
                {
                    self.top_mut().horiz_scale = v;
                }
            }
            "Ts" => {
                if let Some(v) = op.operands.first().and_then(obj_as_f32)
                    && v.is_finite()
                {
                    self.top_mut().rise = v;
                }
            }
            "Tr" => {
                if let Some(Object::Integer(v)) = op.operands.first() {
                    self.top_mut().render_mode = *v;
                }
            }
            _ => return false,
        }
        true
    }

    fn apply_show_prefix(&mut self, op: &Operation) {
        if op.operator == "'" {
            let leading = self.top().leading;
            self.tlm = mul_matrix([1.0, 0.0, 0.0, 1.0, 0.0, -leading], self.tlm);
            self.tm = self.tlm;
        } else if op.operator == "\"" && op.operands.len() >= 3 {
            if let (Some(aw), Some(ac)) = (obj_as_f32(&op.operands[0]), obj_as_f32(&op.operands[1])) {
                let top = self.top_mut();
                top.word_spacing = aw;
                top.char_spacing = ac;
            }
            let leading = self.top().leading;
            self.tlm = mul_matrix([1.0, 0.0, 0.0, 1.0, 0.0, -leading], self.tlm);
            self.tm = self.tlm;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_text_op(
        &mut self,
        stream_index: usize,
        idx: usize,
        bt_info: (usize, usize, usize),
        force_refuse: bool,
        mcid_depth: usize,
        op: &Operation,
        page: &DecodedPage,
        total_text_bytes: &mut usize,
        runs: &mut Vec<PositionedRun>,
    ) -> Result<(), TextEditError> {
        self.apply_show_prefix(op);
        if runs.len() >= MAX_TEXT_RUNS {
            return Err(TextEditError::TooComplex("too many text runs on one page"));
        }
        let (bt_index, et_index, q_depth) = bt_info;
        let top = self.top().clone();
        let trm = mul_matrix(self.tm, top.ctm);
        let mut refusal = if force_refuse {
            Some(EditRefusal::ComplexContentStructure)
        } else if top.font_name_oversized {
            Some(EditRefusal::UnsupportedFont)
        } else if matches!(top.clip, ClipState::Complex) {
            Some(EditRefusal::ClippingText)
        } else if top.fill_color_space == FillColorSpace::Unsupported {
            Some(EditRefusal::ComplexContentStructure)
        } else {
            classify_run_refusal(
                page,
                &top.font_name,
                top.font_size,
                top.ctm,
                trm,
                top.horiz_scale,
                top.rise,
                top.render_mode,
                mcid_depth,
            )
        };

        let font_info = page.fonts.fonts.get(top.font_name.as_ref());
        let (text, adv_text_space, painted_min_x, painted_max_x, unmapped, unsafe_spacing) =
            decode_text_op(op, font_info, top.font_size, top.char_spacing, top.word_spacing, top.horiz_scale);
        *total_text_bytes = total_text_bytes.saturating_add(text.len());
        if *total_text_bytes > MAX_PAGE_TEXT_BYTES {
            return Err(TextEditError::TooComplex("decoded text on one page exceeds 2 MiB"));
        }
        if (unsafe_spacing || adv_text_space < 0.0) && !self.bt_unsafe_spacing {
            self.bt_unsafe_spacing = true;
            // Propagate refusal retroactively ONCE when unsafe positioning first fires in this `BT`,
            // guaranteeing O(runs) total work even under repeated numeric-only `TJ` adjustments.
            for prev in runs.iter_mut().rev() {
                if prev.stream_index == stream_index && prev.bt_index == bt_index {
                    prev.refusal = prev.refusal.or(Some(EditRefusal::ComplexContentStructure));
                } else {
                    break;
                }
            }
        }
        if self.bt_unsafe_spacing {
            refusal = refusal.or(Some(EditRefusal::ComplexContentStructure));
        }
        if unmapped > 0 && refusal.is_none() {
            refusal = Some(EditRefusal::UnmappedEncoding);
        }
        let eff_size = (top.font_size * trm[3]).abs();
        let x0 = trm[4];
        let baseline_y = trm[5] + top.rise * trm[3];
        let bx0 = x0 + painted_min_x * trm[0];
        let bx1 = x0 + painted_max_x * trm[0];
        if !eff_size.is_finite() || !x0.is_finite() || !baseline_y.is_finite() || !bx0.is_finite() || !bx1.is_finite() {
            return Err(TextEditError::TooComplex("non-finite text coordinates"));
        }
        let eff_size_safe = eff_size.clamp(0.5, 1000.0);
        if eff_size < 0.5 || eff_size > 1000.0 {
            refusal = refusal.or(Some(EditRefusal::ComplexContentStructure));
        }
        let (asc_1000, desc_1000) = font_info.map_or((850.0, 250.0), |f| (f.ascent_1000, f.descent_1000));
        let asc_pt = (asc_1000 / 1000.0) * eff_size_safe;
        let desc_pt = (desc_1000 / 1000.0) * eff_size_safe;
        let bbox = PdfRect::new(bx0.min(bx1), baseline_y - desc_pt, bx0.max(bx1), baseline_y + asc_pt);
        let run_clip = match top.clip {
            ClipState::Rect(clip_r) => {
                let sub_page = clip_r.x0 > page.page_box.x0 + 0.5
                    || clip_r.y0 > page.page_box.y0 + 0.5
                    || clip_r.x1 < page.page_box.x1 - 0.5
                    || clip_r.y1 < page.page_box.y1 - 0.5;
                if sub_page {
                    if bbox.x0 < clip_r.x0 - 0.5 || bbox.x1 > clip_r.x1 + 0.5 || bbox.y0 < clip_r.y0 - 0.5 || bbox.y1 > clip_r.y1 + 0.5 {
                        refusal = refusal.or(Some(EditRefusal::ClippingText));
                    }
                    Some(clip_r)
                } else {
                    None
                }
            }
            ClipState::None | ClipState::Complex => None,
        };
        // Store `char_spacing` and `word_spacing` in PAGE-SPACE (scaled by `trm[0]`, matching `font_size`)
        // so reflow and emission agree at any uniform CTM or Tm scale (Blocking #4).
        let eff_tc = top.char_spacing * trm[0];
        let eff_tw = top.word_spacing * trm[0];
        if !eff_tc.is_finite() || !eff_tw.is_finite() {
            return Err(TextEditError::TooComplex("non-finite text spacing"));
        }
        self.tm[4] += adv_text_space * self.tm[0];

        if !text.is_empty() || unmapped > 0 {
            runs.push(PositionedRun {
                stream_index,
                bt_index,
                et_index,
                op_index: idx,
                q_depth,
                ctm: top.ctm,
                clip: run_clip,
                text,
                bbox,
                baseline_y,
                style: TextStyle {
                    font_name: top.font_name.as_ref().to_vec(),
                    font_size: eff_size_safe,
                    char_spacing: eff_tc,
                    word_spacing: eff_tw,
                    horiz_scale: top.horiz_scale,
                    rise: top.rise,
                    color: top.fill_color,
                    line_height: if top.leading.abs() > 0.01 && (top.leading * trm[3]).is_finite() {
                        (top.leading * trm[3]).abs()
                    } else {
                        eff_size_safe * 1.25
                    },
                    align: TextAlign::Left,
                    first_line_indent: 0.0,
                },
                refusal,
            });
        }
        Ok(())
    }
}

/// Walks all streams ONCE in O(total_ops) time (B4), capturing the exact PDF graphics & text state at every
/// requested `(stream_index, op_index)` checkpoint (exclusive of `op_index`, including `op_index == ops.len()`).
pub(crate) fn compute_saved_states_at(
    streams: &[Vec<Operation>],
    targets: &std::collections::HashSet<(usize, usize)>,
    fonts: &PageFonts,
) -> HashMap<(usize, usize), SavedTextState> {
    let mut out = HashMap::with_capacity(targets.len());
    if targets.is_empty() {
        return out;
    }
    let mut st = StreamState::new();
    for (s_idx, ops) in streams.iter().enumerate() {
        for (op_idx, op) in ops.iter().enumerate() {
            if targets.contains(&(s_idx, op_idx)) {
                out.insert((s_idx, op_idx), st.snapshot());
            }
            let _ = st.step_graphics(op, false);
            if !st.step_text_state(op) && matches!(op.operator.as_str(), "Tj" | "TJ" | "'" | "\"") {
                st.apply_show_prefix(op);
                let top = st.top();
                let font_info = fonts.fonts.get(top.font_name.as_ref());
                let (_, adv, _, _, _, _) = decode_text_op(op, font_info, top.font_size, top.char_spacing, top.word_spacing, top.horiz_scale);
                if adv.is_finite() {
                    st.tm[4] += adv * st.tm[0];
                }
            }
        }
        if targets.contains(&(s_idx, ops.len())) {
            out.insert((s_idx, ops.len()), st.snapshot());
        }
    }
    out
}

impl PendingPath {
    /// Handles path-construction, clipping (`W`/`W*`), painting (`S`/`f`/`B`/`n`), inline-image (`BI`), and
    /// XObject (`Do`) operators outside `BT..ET`, returning `true` when `op` was consumed.
    fn step_op(&mut self, op: &Operation, st: &mut StreamState, page: &DecodedPage, obstacles: &mut Vec<PdfRect>) -> bool {
        match op.operator.as_str() {
            "re" if op.operands.len() == 4 => {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    obj_as_f32(&op.operands[0]),
                    obj_as_f32(&op.operands[1]),
                    obj_as_f32(&op.operands[2]),
                    obj_as_f32(&op.operands[3]),
                ) {
                    let ctm = st.top().ctm;
                    let rect = transform_rect(ctm, x, y, w, h);
                    self.path_bbox = Some(self.path_bbox.map_or(rect, |cur| cur.union(rect)));
                    let axis_aligned = ctm[1].abs() <= 1e-4 && ctm[2].abs() <= 1e-4;
                    if !self.pending_has_non_rect && self.pending_rect.is_none() && axis_aligned {
                        self.pending_rect = Some(rect);
                    } else {
                        self.pending_has_non_rect = true;
                        self.pending_rect = None;
                    }
                }
            }
            "m" | "l" if op.operands.len() == 2 => {
                self.pending_has_non_rect = true;
                self.pending_rect = None;
                if let (Some(x), Some(y)) = (obj_as_f32(&op.operands[0]), obj_as_f32(&op.operands[1])) {
                    let pt = transform_rect(st.top().ctm, x, y, 0.0, 0.0);
                    self.path_bbox = Some(self.path_bbox.map_or(pt, |cur| cur.union(pt)));
                }
            }
            // Bézier curves (`c`: 6 args, `v`/`y`: 4 args): convex hull of control/end points encloses the curve.
            "c" | "v" | "y" => {
                self.pending_has_non_rect = true;
                self.pending_rect = None;
                let ctm = st.top().ctm;
                for pair in op.operands.as_chunks::<2>().0 {
                    if let (Some(x), Some(y)) = (obj_as_f32(&pair[0]), obj_as_f32(&pair[1])) {
                        let pt = transform_rect(ctm, x, y, 0.0, 0.0);
                        self.path_bbox = Some(self.path_bbox.map_or(pt, |cur| cur.union(pt)));
                    }
                }
            }
            "W" | "W*" => self.pending_clip = true,
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                if self.pending_clip {
                    let next_clip = if !self.pending_has_non_rect
                        && let Some(r) = self.pending_rect
                    {
                        match st.top().clip {
                            ClipState::None => ClipState::Rect(r),
                            ClipState::Rect(cur) => ClipState::Rect(intersect_rect(cur, r)),
                            ClipState::Complex => ClipState::Complex,
                        }
                    } else {
                        ClipState::Complex
                    };
                    st.top_mut().clip = next_clip;
                }
                if op.operator != "n"
                    && let Some(rect) = self.path_bbox.take()
                {
                    push_obstacle(obstacles, rect, page.page_box);
                } else {
                    self.path_bbox = None;
                }
                self.pending_clip = false;
                self.pending_rect = None;
                self.pending_has_non_rect = false;
            }
            // Inline images (`BI..ID..EI`, decoded as `BI`) draw into the unit square under CTM.
            "BI" => push_obstacle(obstacles, transform_rect(st.top().ctm, 0.0, 0.0, 1.0, 1.0), page.page_box),
            "Do" => {
                let ctm = st.top().ctm;
                let name = op.operands.first().and_then(|o| o.as_name().ok());
                match name.and_then(|n| page.xobjects.get(n)) {
                    Some(XObjectKind::Form { bbox, matrix }) => {
                        let m = mul_matrix(*matrix, ctm);
                        push_obstacle(obstacles, transform_rect(m, bbox.x0, bbox.y0, bbox.width(), bbox.height()), page.page_box);
                    }
                    Some(XObjectKind::Image) => {
                        push_obstacle(obstacles, transform_rect(ctm, 0.0, 0.0, 1.0, 1.0), page.page_box);
                    }
                    Some(XObjectKind::Unknown) | None => {
                        // Unresolved/unknown XObject geometry: refuse uncertain expansion beyond original text boxes.
                        self.has_unknown_xobject = true;
                        push_obstacle(obstacles, transform_rect(ctm, 0.0, 0.0, 1.0, 1.0), page.page_box);
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_stream(
    stream_index: usize,
    ops: &[Operation],
    page: &DecodedPage,
    st: &mut StreamState,
    pending: &mut PendingPath,
    mcid_depth: &mut usize,
    mc_stack: &mut Vec<bool>,
    total_text_bytes: &mut usize,
    runs: &mut Vec<PositionedRun>,
    obstacles: &mut Vec<PdfRect>,
) -> Result<(), TextEditError> {
    let mut bt_to_et: HashMap<usize, usize> = HashMap::new();
    let mut open_bt: Option<usize> = None;
    for (idx, op) in ops.iter().enumerate() {
        match op.operator.as_str() {
            "BT" => open_bt = Some(idx),
            "ET" => {
                if let Some(start) = open_bt.take() {
                    bt_to_et.insert(start, idx);
                }
            }
            _ => {}
        }
    }

    let mut in_bt: Option<(usize, usize, usize)> = None;

    for (idx, op) in ops.iter().enumerate() {
        if st.step_graphics(op, true)? {
            continue;
        }
        if in_bt.is_none() && !pending.in_split_bt && pending.step_op(op, st, page, obstacles) {
            continue;
        }
        match op.operator.as_str() {
            "BMC" => mc_stack.push(false),
            "BDC" => {
                let tagged = bdc_is_tagged_or_actual_text(op.operands.get(1), page);
                mc_stack.push(tagged);
                if tagged {
                    *mcid_depth += 1;
                }
            }
            "EMC" => {
                if mc_stack.pop() == Some(true) {
                    *mcid_depth = mcid_depth.saturating_sub(1);
                }
            }
            "BT" => {
                if pending.bt_had_clip_text {
                    st.top_mut().clip = ClipState::Complex;
                    pending.bt_had_clip_text = false;
                }
                st.step_text_state(op);
                if let Some(&et_idx) = bt_to_et.get(&idx) {
                    in_bt = Some((idx, et_idx, st.gstack.len().saturating_sub(1)));
                    pending.in_split_bt = false;
                } else {
                    in_bt = None;
                    pending.in_split_bt = true;
                }
            }
            "ET" => {
                // ISO 32000-1 §9.3.6: glyph outlines shown in clipping modes 4..=7 intersect the current
                // clipping path at `ET` and persist until `Q`, including across stream boundaries (Round 4–5 Blocking #2).
                if pending.bt_had_clip_text {
                    st.top_mut().clip = ClipState::Complex;
                    pending.bt_had_clip_text = false;
                }
                in_bt = None;
                pending.in_split_bt = false;
                st.bt_unsafe_spacing = false;
            }
            "Tj" | "TJ" | "'" | "\"" if in_bt.is_some() || pending.in_split_bt => {
                if (4..=7).contains(&st.top().render_mode) {
                    pending.bt_had_clip_text = true;
                }
                let (bt_info, force_refuse) = match in_bt {
                    Some(info) => (info, false),
                    None => ((idx, idx, st.gstack.len().saturating_sub(1)), true),
                };
                st.record_text_op(stream_index, idx, bt_info, force_refuse, *mcid_depth, op, page, total_text_bytes, runs)?;
            }
            _ => {
                st.step_text_state(op);
            }
        }
    }
    Ok(())
}

fn push_obstacle(obstacles: &mut Vec<PdfRect>, rect: PdfRect, page_box: PdfRect) {
    if !rect.x0.is_finite() || !rect.y0.is_finite() || !rect.x1.is_finite() || !rect.y1.is_finite() {
        return;
    }
    // Include thin divider rules (e.g. 468 x 0.25pt) while ignoring degenerate points and full-page backgrounds.
    if rect.width().max(rect.height()) >= 1.0 && !(rect.width() >= page_box.width() * 0.9 && rect.height() >= page_box.height() * 0.9) {
        obstacles.push(rect);
    }
}

fn bdc_is_tagged_or_actual_text(props: Option<&Object>, page: &DecodedPage) -> bool {
    match props {
        Some(Object::Dictionary(d)) => d.has(b"MCID") || d.has(b"ActualText"),
        // Fail closed (SF5): any named `/Properties` resource that is missing, unresolved, or past our cap
        // could carry `/ActualText` or `/MCID` even in an untagged document.
        Some(Object::Name(name)) => page.properties.get(name).copied().unwrap_or(true),
        _ => true,
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_run_refusal(
    page: &DecodedPage,
    font_name: &[u8],
    font_size: f32,
    ctm: [f32; 6],
    trm: [f32; 6],
    horiz_scale: f32,
    rise: f32,
    render_mode: i64,
    mcid_depth: usize,
) -> Option<EditRefusal> {
    if render_mode == 3 {
        return Some(EditRefusal::InvisibleOcrText);
    }
    if (4..=7).contains(&render_mode) {
        return Some(EditRefusal::ClippingText);
    }
    if render_mode != 0 {
        // Stroked / fill+stroke text (`1`, `2`) depends on stroke color & line width not preserved by simple fill.
        return Some(EditRefusal::ComplexContentStructure);
    }
    if mcid_depth > 0 {
        return Some(EditRefusal::TaggedPdfStructure);
    }
    if !ctm.iter().all(|v| v.is_finite())
        || !trm.iter().all(|v| v.is_finite())
        || !font_size.is_finite()
        || !horiz_scale.is_finite()
        || !rise.is_finite()
        || horiz_scale < 1.0
        || ctm[0] <= 1e-4
        || ctm[3] <= 1e-4
        || (ctm[0] - ctm[3]).abs() > 1e-3 * ctm[0]
        || ctm[1].abs() > 1e-4
        || ctm[2].abs() > 1e-4
        || trm[1].abs() > 1e-3
        || trm[2].abs() > 1e-3
        || trm[0] <= 1e-4
        || trm[3] <= 1e-4
        || (trm[0] - trm[3]).abs() > 1e-3 * trm[0]
        || font_size <= 0.0
    {
        return Some(EditRefusal::NonAxisAlignedTransform);
    }
    if rise.abs() > 0.01 {
        return Some(EditRefusal::ComplexContentStructure);
    }
    let Some(font) = page.fonts.fonts.get(font_name) else {
        return Some(EditRefusal::UnsupportedFont);
    };
    if font.is_vertical {
        return Some(EditRefusal::UnsupportedFont);
    }
    if !font.has_reliable_encoding {
        return Some(EditRefusal::UnmappedEncoding);
    }
    None
}

fn group_runs_into_lines(mut runs: Vec<PositionedRun>, fonts: &PageFonts) -> Vec<TextLine> {
    // Sort top-to-bottom (higher Y first in PDF coordinates), then left-to-right.
    runs.sort_by(|a, b| {
        b.baseline_y
            .total_cmp(&a.baseline_y)
            .then_with(|| a.bbox.x0.total_cmp(&b.bbox.x0))
            .then_with(|| a.stream_index.cmp(&b.stream_index))
            .then_with(|| a.op_index.cmp(&b.op_index))
    });

    let mut lines: Vec<TextLine> = Vec::new();
    for run in runs {
        let joined = lines.last_mut().filter(|line| {
            let base_size = line.style.font_size.min(run.style.font_size).max(1.0);
            let y_tol = (base_size * 0.35).max(1.5);
            let same_y = (line.baseline_y - run.baseline_y).abs() <= y_tol;
            let same_size = (line.style.font_size / run.style.font_size.max(0.1)).max(run.style.font_size / line.style.font_size.max(0.1)) <= 1.15;
            let close_x = run.bbox.x0 - line.max_x1 <= base_size * 3.0;
            same_y && same_size && close_x
        });
        if let Some(line) = joined {
            line.max_x1 = line.max_x1.max(run.bbox.x1);
            line.runs.push(run);
        } else {
            let style = run.style.clone();
            let baseline_y = run.baseline_y;
            let bbox = run.bbox;
            let max_x1 = bbox.x1;
            lines.push(TextLine {
                runs: vec![run],
                text: String::new(),
                bbox,
                max_x1,
                baseline_y,
                style,
                refusal: None,
            });
        }
    }

    for line in &mut lines {
        line.runs.sort_by(|a, b| a.bbox.x0.total_cmp(&b.bbox.x0));
        // Prefer the first non-fallback run as primary style so reopened original+Tuffy blocks stay editable.
        let primary_style = line
            .runs
            .iter()
            .find(|r| !is_fallback_font(fonts, &r.style.font_name))
            .unwrap_or(&line.runs[0])
            .style
            .clone();
        let mut bbox = line.runs[0].bbox;
        let mut text = String::new();
        let mut prev_x1: Option<f32> = None;
        let space_gap = primary_style.font_size * 0.22;
        for r in &line.runs {
            bbox = bbox.union(r.bbox);
            if line.refusal.is_none() {
                line.refusal = r.refusal;
            }
            // Blocking #2: Refuse mixed-style runs on the same line (different non-fallback font, size, color,
            // or spacing) rather than silently stripping bold/italic/color emphasis during reflow.
            if line.refusal.is_none() && !styles_match(&primary_style, &r.style, fonts) {
                line.refusal = Some(EditRefusal::ComplexContentStructure);
            }
            if let Some(x1) = prev_x1
                && r.bbox.x0 - x1 > space_gap
                && !text.ends_with(' ')
                && !r.text.starts_with(' ')
            {
                text.push(' ');
            }
            text.push_str(&r.text);
            prev_x1 = Some(r.bbox.x1);
        }
        line.style = primary_style;
        line.bbox = bbox;
        line.text = text.trim_end().to_string();
    }

    lines.retain(|l| !l.text.trim().is_empty() || l.refusal.is_some());
    lines
}

fn group_lines_into_blocks(lines: Vec<TextLine>, page_box: PdfRect, fonts: &PageFonts) -> Vec<EditableBlock> {
    if lines.is_empty() {
        return Vec::new();
    }
    let median_size = {
        let mut sizes: Vec<f32> = lines.iter().map(|l| l.style.font_size).collect();
        sizes.sort_by(f32::total_cmp);
        sizes[sizes.len() / 2]
    };

    let mut groups: Vec<Vec<TextLine>> = Vec::new();
    for line in lines {
        let can_merge = groups.last().is_some_and(|group| {
            let prev = group.last().expect("non-empty");
            lines_belong_to_same_block(prev, &line, page_box, fonts)
        });
        if can_merge {
            groups.last_mut().expect("non-empty").push(line);
        } else {
            groups.push(vec![line]);
        }
    }

    groups.into_iter().map(|group| finalize_block(group, page_box, median_size, fonts)).collect()
}

fn lines_belong_to_same_block(prev: &TextLine, next: &TextLine, page_box: PdfRect, fonts: &PageFonts) -> bool {
    // Running header/footer zones stay isolated from body paragraphs.
    let top_band = page_box.y1 - page_box.height() * 0.12;
    let bot_band = page_box.y0 + page_box.height() * 0.12;
    if (prev.baseline_y >= top_band) != (next.baseline_y >= top_band) {
        return false;
    }
    if (prev.baseline_y <= bot_band) != (next.baseline_y <= bot_band) {
        return false;
    }
    // Style match: same font (or paired RectoPDF Tuffy fallback), similar size, same fill color.
    let size_ratio = (prev.style.font_size / next.style.font_size.max(0.1)).max(next.style.font_size / prev.style.font_size.max(0.1));
    let font_ok =
        prev.style.font_name == next.style.font_name || is_fallback_font(fonts, &prev.style.font_name) || is_fallback_font(fonts, &next.style.font_name);
    if !font_ok || size_ratio > 1.15 || prev.style.color != next.style.color {
        return false;
    }
    // Vertical distance between baselines must be a normal line spacing.
    let dy = prev.baseline_y - next.baseline_y;
    let base_size = prev.style.font_size.max(next.style.font_size);
    if dy < base_size * 0.65 || dy > base_size * 1.95 {
        return false;
    }
    // Horizontal column alignment (left, right, or center).
    let left_match = (prev.bbox.x0 - next.bbox.x0).abs() <= base_size * 2.5;
    let center_prev = (prev.bbox.x0 + prev.bbox.x1) * 0.5;
    let center_next = (next.bbox.x0 + next.bbox.x1) * 0.5;
    let center_match = (center_prev - center_next).abs() <= base_size * 1.5;
    let right_match = (prev.bbox.x1 - next.bbox.x1).abs() <= base_size * 1.5;
    left_match || center_match || right_match
}

fn is_fallback_font(fonts: &PageFonts, name: &[u8]) -> bool {
    fonts.fonts.get(name).is_some_and(|f| f.is_recto_fallback)
}

fn styles_match(a: &TextStyle, b: &TextStyle, fonts: &PageFonts) -> bool {
    let font_ok = a.font_name == b.font_name || is_fallback_font(fonts, &a.font_name) || is_fallback_font(fonts, &b.font_name);
    font_ok
        && (a.font_size - b.font_size).abs() <= 0.15
        && a.color == b.color
        && (a.char_spacing - b.char_spacing).abs() <= 0.05
        && (a.word_spacing - b.word_spacing).abs() <= 0.05
        && (a.horiz_scale - b.horiz_scale).abs() <= 0.5
}

fn finalize_block(lines: Vec<TextLine>, page_box: PdfRect, median_size: f32, fonts: &PageFonts) -> EditableBlock {
    let mut bbox = lines[0].bbox;
    for l in &lines[1..] {
        bbox = bbox.union(l.bbox);
    }
    let mut style = lines
        .iter()
        .find(|l| !is_fallback_font(fonts, &l.style.font_name))
        .unwrap_or(&lines[0])
        .style
        .clone();
    if lines.len() >= 2 {
        let mut gaps: Vec<f32> = lines.windows(2).map(|w| (w[0].baseline_y - w[1].baseline_y).abs()).collect();
        gaps.sort_by(f32::total_cmp);
        style.line_height = gaps[gaps.len() / 2];
    }

    let left_x = lines.iter().map(|l| l.bbox.x0).fold(f32::INFINITY, f32::min);
    let right_x = lines.iter().map(|l| l.bbox.x1).fold(f32::NEG_INFINITY, f32::max);
    let first_baseline_y = lines[0].baseline_y;
    style.align = infer_alignment(&lines, page_box);
    if style.align == TextAlign::Left && lines.len() >= 2 {
        let rest_left = lines[1..].iter().map(|l| l.bbox.x0).fold(f32::INFINITY, f32::min);
        let indent = lines[0].bbox.x0 - rest_left;
        if indent > style.font_size * 0.4 && indent < style.font_size * 4.0 {
            style.first_line_indent = indent;
        }
    }

    // Join lines cleanly (de-hyphenating simple trailing line-wrap hyphens? Keep literal text to avoid surprise).
    let mut text = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i > 0 && !text.ends_with(' ') && !l.text.starts_with(' ') {
            text.push(' ');
        }
        text.push_str(l.text.trim());
    }

    let first_ctm = lines[0].runs[0].ctm;
    let mixed_ctm = lines
        .iter()
        .flat_map(|l| l.runs.iter())
        .any(|r| r.ctm.iter().zip(&first_ctm).any(|(a, b)| (a - b).abs() > 1e-3));
    let mixed_style = lines.iter().any(|l| !styles_match(&style, &l.style, fonts));
    let first_clip = lines[0].runs[0].clip;
    let mixed_clip = lines.iter().flat_map(|l| l.runs.iter()).any(|r| r.clip != first_clip);

    let mut refusal = lines.iter().find_map(|l| l.refusal);
    if refusal.is_none() && (mixed_ctm || mixed_style) {
        refusal = Some(EditRefusal::ComplexContentStructure);
    }
    if refusal.is_none() && mixed_clip {
        refusal = Some(EditRefusal::ClippingText);
    }
    if refusal.is_none() && contains_rtl(&text) {
        refusal = Some(EditRefusal::UnsupportedScriptOrDirection);
    }
    // Clamp sub-page rectangular clip onto `page_box` in `BlockGeometry` so expansion, reflow, and preview
    // can never extend replacement text outside an active `re W n` clip region (Blocking #3).
    let effective_page_box = match first_clip {
        Some(clip_r) => intersect_rect(page_box, clip_r),
        None => page_box,
    };

    let op_spans = build_op_spans(&lines);
    if refusal.is_none() && op_spans.is_empty() {
        refusal = Some(EditRefusal::ComplexContentStructure);
    }

    let kind = classify_block_kind(&lines, &text, bbox, page_box, median_size);
    let (id, original_hash) = block_id_and_hash(page_box, bbox, &op_spans, &text);
    let editable = refusal.is_none();

    let right_x = right_x.min(effective_page_box.x1).max(left_x);
    EditableBlock {
        id,
        original_hash,
        kind,
        bbox,
        max_bbox: bbox,
        geometry: BlockGeometry {
            page_box: effective_page_box,
            ctm: first_ctm,
            left_x,
            right_x,
            first_baseline_y,
        },
        text,
        original_lines: lines.len() as u32,
        style,
        editable,
        refusal,
        // Retain `op_spans` on refused blocks until AFTER `verify_disjoint_spans` so refused siblings
        // inside a shared `BT..ET` are counted as owners (B1)!
        op_spans,
    }
}

fn infer_alignment(lines: &[TextLine], page_box: PdfRect) -> TextAlign {
    if lines.len() < 2 {
        let mid_page = (page_box.x0 + page_box.x1) * 0.5;
        let mid_line = (lines[0].bbox.x0 + lines[0].bbox.x1) * 0.5;
        if (mid_line - mid_page).abs() <= lines[0].style.font_size * 1.0 && lines[0].bbox.width() < page_box.width() * 0.7 {
            return TextAlign::Center;
        }
        return TextAlign::Left;
    }
    let left_spread = lines.iter().map(|l| l.bbox.x0).fold(f32::NEG_INFINITY, f32::max) - lines.iter().map(|l| l.bbox.x0).fold(f32::INFINITY, f32::min);
    let right_spread = lines.iter().map(|l| l.bbox.x1).fold(f32::NEG_INFINITY, f32::max) - lines.iter().map(|l| l.bbox.x1).fold(f32::INFINITY, f32::min);
    let centers: Vec<f32> = lines.iter().map(|l| (l.bbox.x0 + l.bbox.x1) * 0.5).collect();
    let center_spread = centers.iter().copied().fold(f32::NEG_INFINITY, f32::max) - centers.iter().copied().fold(f32::INFINITY, f32::min);
    let tol = lines[0].style.font_size * 0.5;
    if left_spread <= tol {
        TextAlign::Left
    } else if center_spread <= tol && center_spread < right_spread {
        TextAlign::Center
    } else if right_spread <= tol {
        TextAlign::Right
    } else {
        TextAlign::Left
    }
}

fn classify_block_kind(lines: &[TextLine], text: &str, bbox: PdfRect, page_box: PdfRect, median_size: f32) -> BlockKind {
    let top_band = page_box.y1 - page_box.height() * 0.12;
    let bot_band = page_box.y0 + page_box.height() * 0.12;
    if lines.len() <= 2 && bbox.y0 >= top_band {
        return BlockKind::Header;
    }
    if lines.len() <= 2 && bbox.y1 <= bot_band {
        return BlockKind::Footer;
    }
    let trimmed = text.trim_start();
    if trimmed.starts_with('\u{2022}') || trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("1. ") || trimmed.starts_with("2. ") {
        return BlockKind::ListItem;
    }
    if lines[0].style.font_size >= median_size * 1.18 && lines.len() <= 3 {
        return BlockKind::Heading;
    }
    if trimmed.starts_with("Figure ") || trimmed.starts_with("Fig. ") || trimmed.starts_with("Table ") {
        return BlockKind::Caption;
    }
    BlockKind::Paragraph
}

fn build_op_spans(lines: &[TextLine]) -> Vec<OpSpan> {
    let mut by_bt: HashMap<(usize, usize, usize, usize), (usize, usize)> = HashMap::new();
    for line in lines {
        for run in &line.runs {
            let key = (run.stream_index, run.bt_index, run.et_index, run.q_depth);
            by_bt
                .entry(key)
                .and_modify(|(lo, hi)| {
                    *lo = (*lo).min(run.op_index);
                    *hi = (*hi).max(run.op_index);
                })
                .or_insert((run.op_index, run.op_index));
        }
    }
    let mut spans: Vec<OpSpan> = by_bt
        .into_iter()
        .map(|((stream_index, bt_index, et_index, q_depth), (start_op, end_op))| OpSpan {
            stream_index,
            bt_index,
            et_index,
            start_op,
            end_op,
            q_depth,
        })
        .collect();
    spans.sort_by_key(|s| (s.stream_index, s.start_op, s.end_op));
    spans
}

/// Promotes complete `BT..=ET` spans ONLY when a single editable block owns every text op in its `BT..ET`
/// (counting refused blocks too — B1!) and the `BT..ET` contains no side-effect operators (`q`/`Q`/`cm`/`gs`/
/// marked content/paths). Also checks partial-`BT` split safety and pairwise span overlap, then clears spans on
/// non-editable blocks.
fn verify_disjoint_spans(blocks: &mut [EditableBlock], page: &DecodedPage) {
    let mut bt_owners: HashMap<(usize, usize), usize> = HashMap::new();
    for b in blocks.iter() {
        for s in &b.op_spans {
            *bt_owners.entry((s.stream_index, s.bt_index)).or_insert(0) += 1;
        }
    }
    for b in blocks.iter_mut() {
        if !b.editable {
            continue;
        }
        let mut unsafe_span = false;
        for s in &mut b.op_spans {
            let Some(ops) = page.streams.get(s.stream_index) else {
                unsafe_span = true;
                break;
            };
            if s.end_op >= ops.len() || s.et_index >= ops.len() || s.start_op > s.end_op {
                unsafe_span = true;
                break;
            }
            if span_has_side_effect_ops(&ops[s.start_op..=s.end_op]) {
                unsafe_span = true;
                break;
            }
            if bt_owners.get(&(s.stream_index, s.bt_index)).copied() == Some(1) && !span_has_side_effect_ops(&ops[s.bt_index..=s.et_index]) {
                s.start_op = s.bt_index;
                s.end_op = s.et_index;
            } else if (s.start_op > s.bt_index || s.end_op < s.et_index) && !partial_bt_split_is_safe(ops, s) {
                unsafe_span = true;
                break;
            }
        }
        if unsafe_span {
            b.editable = false;
            b.refusal = Some(EditRefusal::ComplexContentStructure);
        }
    }
    let mut bad = vec![false; blocks.len()];
    for i in 0..blocks.len() {
        for j in (i + 1)..blocks.len() {
            if spans_overlap(&blocks[i].op_spans, &blocks[j].op_spans) {
                bad[i] = true;
                bad[j] = true;
            }
        }
    }
    for (idx, is_bad) in bad.into_iter().enumerate() {
        if is_bad && blocks[idx].editable {
            blocks[idx].editable = false;
            blocks[idx].refusal = Some(EditRefusal::ComplexContentStructure);
        }
        if !blocks[idx].editable {
            blocks[idx].op_spans.clear();
        }
    }
}

/// Computes each block's verified safe expansion rectangle (and horizontal free room for single-line
/// headings/headers/footers) without overlapping any sibling block, drawing rectangle, XObject, or margin.
/// When an unknown/unresolved XObject is drawn on the page, expansion beyond each block's original box is refused.
fn compute_safe_expansion_boxes(blocks: &mut [EditableBlock], obstacles: &[PdfRect], page_box: PdfRect, has_unknown_xobject: bool) {
    let all_rects: Vec<PdfRect> = blocks.iter().map(|b| b.bbox).collect();
    let bottom_margin = page_box.y0 + 24.0f32.min(page_box.height() * 0.05);
    for (i, block) in blocks.iter_mut().enumerate() {
        let bbox = block.bbox;
        if has_unknown_xobject {
            block.geometry.right_x = bbox.x1.max(block.geometry.left_x);
            block.max_bbox = bbox;
            continue;
        }
        let bound = block.geometry.page_box;
        let gap = (block.style.font_size * 0.4).max(4.0);
        // Single-line blocks (running headers, headings, short lines) may expand horizontally into verified
        // free space on their own Y band up to the nearest sibling/obstacle, active clip, or symmetric right margin.
        if block.original_lines == 1 && block.style.align == TextAlign::Left {
            let max_m = (page_box.width() * 0.25).max(0.0);
            let min_m = 18.0f32.min(max_m);
            let left_margin = (block.geometry.left_x - page_box.x0).clamp(min_m, max_m);
            let mut right_limit = (page_box.x1 - left_margin).min(bound.x1).max(block.geometry.right_x);
            for (j, other) in all_rects.iter().enumerate() {
                if i == j {
                    continue;
                }
                if other.y0 < bbox.y1 && bbox.y0 < other.y1 && other.x0 >= bbox.x1 - 1.0 {
                    right_limit = right_limit.min((other.x0 - gap).max(block.geometry.right_x));
                }
            }
            for obs in obstacles {
                if obs.y0 < bbox.y1 && bbox.y0 < obs.y1 && obs.x0 >= bbox.x1 - 1.0 {
                    right_limit = right_limit.min((obs.x0 - gap).max(block.geometry.right_x));
                }
            }
            block.geometry.right_x = right_limit.min(bound.x1).max(block.geometry.left_x);
        }

        let mut floor_y = bottom_margin.max(bound.y0);
        // Running headers stay confined to their header band above body text.
        if block.kind == BlockKind::Header {
            floor_y = floor_y.max(bbox.y0 - block.style.line_height * 0.5);
        }
        let mut ceil_y = page_box.y1.min(bound.y1).max(bbox.y1);
        let expand_x = PdfRect::new(block.geometry.left_x, bbox.y0, block.geometry.right_x, bbox.y1);
        for (j, other) in all_rects.iter().enumerate() {
            if i == j {
                continue;
            }
            if expand_x.overlaps_x(*other) && other.y1 <= bbox.y0 + 1.0 {
                floor_y = floor_y.max(other.y1 + gap);
            }
            if expand_x.overlaps_x(*other) && other.y0 >= bbox.y1 - 1.0 {
                ceil_y = ceil_y.min((other.y0 - gap).max(bbox.y1));
            }
        }
        for obs in obstacles {
            if expand_x.overlaps_x(*obs) && obs.y1 <= bbox.y0 + 1.0 {
                floor_y = floor_y.max(obs.y1 + gap);
            }
            if expand_x.overlaps_x(*obs) && obs.y0 >= bbox.y1 - 1.0 {
                ceil_y = ceil_y.min((obs.y0 - gap).max(bbox.y1));
            }
        }
        block.max_bbox = PdfRect::new(block.geometry.left_x, floor_y.min(bbox.y0), block.geometry.right_x, ceil_y.max(bbox.y1));
    }
}

fn contains_rtl(text: &str) -> bool {
    let bidi = BidiInfo::new(text, None);
    bidi.levels.iter().any(|lvl| lvl.is_rtl())
}
