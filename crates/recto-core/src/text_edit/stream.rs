//! Bounded PDF page stream decoding, auxiliary resource loading (`/Properties`, `/XObject`), and affine geometry helpers.

use super::fonts::{decompress_bounded, obj_as_f32, resolve_dict, resolve_resources};
use super::model::{MAX_CONTENT_STREAMS, MAX_OPERATIONS, MAX_RESOURCE_NAME_BYTES, MAX_STREAM_BYTES, OpSpan, PdfRect, TextEditError};
use crate::nav::frame_of;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, IndexedReader, Object, ObjectId};
use std::collections::HashMap;

/// Resolved bounding-box info for an XObject referenced by `Do`.
#[derive(Clone, Debug)]
pub(crate) enum XObjectKind {
    Image,
    Form { bbox: PdfRect, matrix: [f32; 6] },
    Unknown,
}

pub(crate) fn decode_content_streams(reader: &IndexedReader, page_dict: &Dictionary) -> Result<(Vec<Object>, Vec<Vec<Operation>>), TextEditError> {
    let Ok(contents) = page_dict.get(b"Contents") else {
        return Ok((Vec::new(), Vec::new()));
    };
    let stream_ids: Vec<ObjectId> = match contents {
        Object::Reference(id) => match reader.resolve_object(*id).map_err(|_| TextEditError::UnreadablePage)? {
            Object::Stream(_) => vec![*id],
            Object::Array(arr) => extract_stream_refs(&arr)?,
            _ => return Err(TextEditError::UnreadablePage),
        },
        Object::Array(arr) => extract_stream_refs(arr)?,
        _ => return Err(TextEditError::UnreadablePage),
    };
    if stream_ids.len() > MAX_CONTENT_STREAMS {
        return Err(TextEditError::TooComplex("more than 256 content streams"));
    }

    let mut total_bytes = 0usize;
    let mut total_ops = 0usize;
    let mut objs = Vec::with_capacity(stream_ids.len());
    let mut out = Vec::with_capacity(stream_ids.len());
    for id in stream_ids {
        let Object::Stream(stream) = reader.resolve_object(id).map_err(|_| TextEditError::UnreadablePage)? else {
            return Err(TextEditError::UnreadablePage);
        };
        let remaining = MAX_STREAM_BYTES.saturating_sub(total_bytes);
        let bytes = decompress_bounded(&stream, remaining).ok_or(TextEditError::TooComplex("content stream exceeds 4 MiB or uses unsupported filter"))?;
        total_bytes += bytes.len();
        // Enforce `MAX_OPERATIONS` incrementally in O(1) memory before collecting the AST, then run
        // `Content::decode_strict` so trailing unparsed bytes or syntax errors are strictly rejected (B2, R6 SF4).
        let mut stream_ops = 0usize;
        for item in Content::decode_iter(&bytes) {
            item.map_err(|_| TextEditError::UnreadablePage)?;
            stream_ops += 1;
            if total_ops.saturating_add(stream_ops) > MAX_OPERATIONS {
                return Err(TextEditError::TooComplex("content stream exceeds 200,000 operations"));
            }
        }
        let content = Content::decode_strict(&bytes).map_err(|_| TextEditError::UnreadablePage)?;
        total_ops = total_ops.saturating_add(content.operations.len());
        if total_ops > MAX_OPERATIONS {
            return Err(TextEditError::TooComplex("content stream exceeds 200,000 operations"));
        }
        objs.push(Object::Reference(id));
        out.push(content.operations);
    }
    Ok((objs, out))
}

/// Loads `/Resources/Properties` (for tagged `/MCID` & `/ActualText` detection — SF5) and `/Resources/XObject`
/// (`/Form` `/BBox` + `/Matrix` vs `/Image` — B9) under strict caps.
pub(crate) fn load_aux_resources(reader: &IndexedReader, page_dict: &Dictionary) -> (HashMap<Vec<u8>, bool>, HashMap<Vec<u8>, XObjectKind>) {
    let mut properties = HashMap::new();
    let mut xobjects = HashMap::new();
    let Some(res) = resolve_resources(reader, page_dict) else {
        return (properties, xobjects);
    };
    if let Some(prop_dict) = res.get(b"Properties").ok().and_then(|o| resolve_dict(reader, o)) {
        for (name, val) in prop_dict.iter().take(512) {
            if name.len() <= MAX_RESOURCE_NAME_BYTES {
                // Fail closed (SF5): an unresolved indirect `/Properties` entry may hold `/ActualText` or `/MCID`.
                let tagged = resolve_dict(reader, val).is_none_or(|d| d.has(b"MCID") || d.has(b"ActualText"));
                properties.insert(name.clone(), tagged);
            }
        }
    }
    if let Some(xo_dict) = res.get(b"XObject").ok().and_then(|o| resolve_dict(reader, o)) {
        for (name, val) in xo_dict.iter().take(512) {
            if name.len() > MAX_RESOURCE_NAME_BYTES {
                continue;
            }
            let kind = match val {
                Object::Reference(id) => match reader.resolve_object(*id) {
                    Ok(Object::Stream(s)) => classify_xobject(reader, &s.dict),
                    _ => XObjectKind::Unknown,
                },
                Object::Stream(s) => classify_xobject(reader, &s.dict),
                _ => XObjectKind::Unknown,
            };
            xobjects.insert(name.clone(), kind);
        }
    }
    (properties, xobjects)
}

fn resolve_array(reader: &IndexedReader, obj: &Object) -> Option<Vec<Object>> {
    match obj {
        Object::Array(a) => Some(a.clone()),
        Object::Reference(id) => match reader.resolve_object(*id).ok()? {
            Object::Array(a) => Some(a),
            _ => None,
        },
        _ => None,
    }
}

fn classify_xobject(reader: &IndexedReader, dict: &Dictionary) -> XObjectKind {
    match dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) {
        Some(b"Image") => XObjectKind::Image,
        Some(b"Form") => {
            let bbox = dict
                .get(b"BBox")
                .ok()
                .and_then(|o| resolve_array(reader, o))
                .filter(|a| a.len() == 4)
                .and_then(|a| {
                    let (x0, y0, x1, y1) = (obj_as_f32(&a[0])?, obj_as_f32(&a[1])?, obj_as_f32(&a[2])?, obj_as_f32(&a[3])?);
                    (x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()).then(|| PdfRect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)))
                });
            let matrix = match dict.get(b"Matrix").ok() {
                None => Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
                Some(obj) => resolve_array(reader, obj).filter(|a| a.len() == 6).and_then(|a| parse_matrix(&a)),
            };
            match (bbox, matrix) {
                (Some(b), Some(m)) => XObjectKind::Form { bbox: b, matrix: m },
                _ => XObjectKind::Unknown,
            }
        }
        _ => XObjectKind::Unknown,
    }
}

fn extract_stream_refs(arr: &[Object]) -> Result<Vec<ObjectId>, TextEditError> {
    let mut ids = Vec::with_capacity(arr.len());
    for item in arr {
        match item {
            Object::Reference(id) => ids.push(*id),
            _ => return Err(TextEditError::UnreadablePage),
        }
    }
    Ok(ids)
}

pub(crate) fn page_rect(reader: &IndexedReader, entry: &lopdf::PageMapEntry) -> PdfRect {
    let frame = frame_of(reader, entry);
    if frame.right > frame.left && frame.top > frame.bottom {
        return PdfRect::new(frame.left, frame.bottom, frame.right, frame.top);
    }
    PdfRect::new(0.0, 0.0, 612.0, 792.0)
}

pub(crate) fn parse_matrix(operands: &[Object]) -> Option<[f32; 6]> {
    let m = [
        obj_as_f32(&operands[0])?,
        obj_as_f32(&operands[1])?,
        obj_as_f32(&operands[2])?,
        obj_as_f32(&operands[3])?,
        obj_as_f32(&operands[4])?,
        obj_as_f32(&operands[5])?,
    ];
    m.iter().all(|v| v.is_finite()).then_some(m)
}

/// Multiplies 3×2 PDF affine matrices `a * b` (applying `a` first, then `b`).
pub(crate) fn mul_matrix(a: [f32; 6], b: [f32; 6]) -> [f32; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

pub(crate) fn transform_rect(ctm: [f32; 6], x: f32, y: f32, w: f32, h: f32) -> PdfRect {
    let corners = [(x, y), (x + w, y), (x, y + h), (x + w, y + h)];
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for (cx, cy) in corners {
        let tx = ctm[0] * cx + ctm[2] * cy + ctm[4];
        let ty = ctm[1] * cx + ctm[3] * cy + ctm[5];
        x0 = x0.min(tx);
        y0 = y0.min(ty);
        x1 = x1.max(tx);
        y1 = y1.max(ty);
    }
    PdfRect::new(x0, y0, x1, y1)
}

/// Resolves `/Resources` and `/Font` from `page_dict` (including inherited page-tree `/Resources`), failing
/// closed (`Err`) if an existing `/Resources` or `/Font` reference cannot be resolved (B5).
pub(crate) fn page_resources_and_fonts_checked(reader: &IndexedReader, page_dict: &Dictionary) -> Result<(Dictionary, Dictionary), TextEditError> {
    let resources = match resolve_resources(reader, page_dict) {
        Some(d) => d,
        None => {
            if page_dict.has(b"Resources") {
                return Err(TextEditError::RewriteFailed("couldn't resolve page resources".into()));
            }
            Dictionary::new()
        }
    };
    let fonts = match resources.get(b"Font").ok() {
        None => Dictionary::new(),
        Some(obj) => resolve_dict(reader, obj).ok_or_else(|| TextEditError::RewriteFailed("couldn't resolve page fonts".into()))?,
    };
    Ok((resources, fonts))
}

/// Allowlist of pure text/Device-fill operators that `SavedTextState` captures and restores. Any other operator
/// (including `cs`/`scn`, stroking colors `G`/`RG`/`K`, line styles `w`/`d`, `q`/`Q`, paths, XObjects, marked
/// content, or unknown ops) prevents whole-`BT` deletion or in-span replacement so trailing graphics-state
/// mutations are preserved intact (Round 5 Blocking #3).
pub(crate) fn span_has_side_effect_ops(ops: &[Operation]) -> bool {
    ops.iter().any(|op| {
        !matches!(
            op.operator.as_str(),
            "BT" | "ET" | "Tf" | "TL" | "Tc" | "Tw" | "Tz" | "Ts" | "Tr" | "Tm" | "Td" | "TD" | "T*" | "Tj" | "TJ" | "'" | "\"" | "g" | "rg" | "k"
        )
    })
}

/// A partial `BT..ET` split re-opens `BT` and emits `Tm` for the trailing sibling lines. Because `Tm` sets both
/// `Tm` and `Tlm` to the same matrix, splitting is safe unless trailing ops depend on `Tm != Tlm` (a bare `Tj`/`TJ`
/// before any positioning operator, followed later in the same `BT` by a relative `Td`/`TD`/`T*`/`'`/`"`).
pub(crate) fn partial_bt_split_is_safe(ops: &[Operation], span: &OpSpan) -> bool {
    let trailing = &ops[(span.end_op + 1)..span.et_index];
    let mut saw_bare_show = false;
    let mut saw_position_reset = false;
    for op in trailing {
        match op.operator.as_str() {
            "Tm" | "Td" | "TD" | "T*" | "'" | "\"" => {
                if saw_bare_show && !saw_position_reset && op.operator.as_str() != "Tm" {
                    return false;
                }
                saw_position_reset = true;
            }
            "Tj" | "TJ" if !saw_position_reset => saw_bare_show = true,
            _ => {}
        }
    }
    true
}

pub(crate) fn spans_overlap(a: &[OpSpan], b: &[OpSpan]) -> bool {
    for sa in a {
        for sb in b {
            if sa.stream_index == sb.stream_index && sa.start_op <= sb.end_op && sb.start_op <= sa.end_op {
                return true;
            }
        }
    }
    false
}

/// Decodes one PDF text-showing operator (`Tj`/`TJ`/`'`/`"`), returning
/// `(text, advance, painted_min_x, painted_max_x, unmapped_count, unsafe_spacing)`.
pub(crate) fn decode_text_op(
    op: &Operation,
    font: Option<&super::fonts::PdfFontInfo>,
    font_size: f32,
    tc: f32,
    tw: f32,
    tz: f32,
) -> (String, f32, f32, f32, usize, bool) {
    #[derive(Default)]
    struct Acc {
        out: String,
        advance: f32,
        painted_min_x: f32,
        painted_max_x: f32,
        last_glyph_adv: f32,
        pending_back_shift: f32,
        unmapped: usize,
        unsafe_spacing: bool,
    }
    let scale_h = if tz > 0.0 && tz.is_finite() { tz / 100.0 } else { 0.01 };
    let neg_spacing = tc < 0.0 || tw < 0.0;
    let mut acc = Acc::default();

    let decode_chunk = |bytes: &[u8], acc: &mut Acc| {
        if let Some(f) = font {
            let (decoded, _, bad) = f.decode_string(bytes);
            if f.is_cid_2byte {
                for chunk in bytes.as_chunks::<2>().0 {
                    let code = u16::from_be_bytes([chunk[0], chunk[1]]);
                    let w = f.widths.get(&code).copied().unwrap_or(f.default_width);
                    let glyph_w = (w / 1000.0) * font_size * scale_h;
                    let step_w = ((w / 1000.0) * font_size + tc) * scale_h;
                    if neg_spacing && (!step_w.is_finite() || step_w <= 0.0 || (glyph_w > 0.0 && step_w < glyph_w * 0.75)) {
                        acc.unsafe_spacing = true;
                    }
                    acc.painted_min_x = acc.painted_min_x.min(acc.advance).min(acc.advance + glyph_w);
                    acc.painted_max_x = acc.painted_max_x.max(acc.advance).max(acc.advance + glyph_w);
                    acc.advance += step_w;
                    acc.last_glyph_adv = step_w;
                    acc.pending_back_shift = 0.0;
                }
            } else {
                for &b in bytes {
                    let w = f.widths.get(&u16::from(b)).copied().unwrap_or(f.default_width);
                    let extra = tc + if b == 0x20 { tw } else { 0.0 };
                    let glyph_w = (w / 1000.0) * font_size * scale_h;
                    let step_w = ((w / 1000.0) * font_size + extra) * scale_h;
                    if neg_spacing && (!step_w.is_finite() || step_w <= 0.0 || (glyph_w > 0.0 && step_w < glyph_w * 0.75)) {
                        acc.unsafe_spacing = true;
                    }
                    acc.painted_min_x = acc.painted_min_x.min(acc.advance).min(acc.advance + glyph_w);
                    acc.painted_max_x = acc.painted_max_x.max(acc.advance).max(acc.advance + glyph_w);
                    acc.advance += step_w;
                    acc.last_glyph_adv = step_w;
                    acc.pending_back_shift = 0.0;
                }
            }
            acc.unmapped += bad;
            acc.out.push_str(&decoded);
        } else {
            let step = (bytes.len() as f32) * font_size * 0.5 * scale_h;
            acc.unmapped += bytes.len().max(1);
            acc.painted_min_x = acc.painted_min_x.min(acc.advance);
            acc.advance += step;
            acc.painted_max_x = acc.painted_max_x.max(acc.advance);
            if !bytes.is_empty() {
                acc.last_glyph_adv = font_size * 0.5 * scale_h;
                acc.pending_back_shift = 0.0;
            }
        }
    };

    match op.operator.as_str() {
        "Tj" | "'" => {
            if let Some(Object::String(bytes, _)) = op.operands.first() {
                decode_chunk(bytes, &mut acc);
            }
        }
        "\"" => {
            if let Some(Object::String(bytes, _)) = op.operands.get(2) {
                decode_chunk(bytes, &mut acc);
            }
        }
        "TJ" => {
            if let Some(Object::Array(items)) = op.operands.first() {
                for item in items {
                    match item {
                        Object::String(bytes, _) => decode_chunk(bytes, &mut acc),
                        num => {
                            if let Some(kern) = obj_as_f32(num)
                                && kern.is_finite()
                            {
                                // Cumulative positive `TJ` adjustments shift the cursor backwards over the
                                // preceding glyph; refuse if displacement exceeds 25% of that glyph's advance
                                // (Round 7 Blocking #2).
                                let shift = -(kern / 1000.0) * font_size * scale_h;
                                if kern > 0.0 {
                                    acc.pending_back_shift += -shift;
                                    if acc.last_glyph_adv <= 0.0 || acc.pending_back_shift > acc.last_glyph_adv * 0.25 {
                                        acc.unsafe_spacing = true;
                                    }
                                } else if kern < 0.0 {
                                    acc.pending_back_shift = (acc.pending_back_shift - shift).max(0.0);
                                }
                                acc.advance += shift;
                                if kern < -180.0 && !acc.out.is_empty() && !acc.out.ends_with(' ') {
                                    acc.out.push(' ');
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    acc.painted_min_x = acc.painted_min_x.min(acc.advance);
    acc.painted_max_x = acc.painted_max_x.max(acc.advance);
    (acc.out, acc.advance, acc.painted_min_x, acc.painted_max_x, acc.unmapped, acc.unsafe_spacing)
}
