//! Pure-Rust natural text reflow, grapheme-safe wrapping, alignment, overflow detection, and char-range slicing.

use super::fonts::{PdfFontInfo, fallback_char_vertical_extents_1000, fallback_char_width_1000};
use super::model::{
    EditableBlock, MAX_BLOCK_LINES, MAX_EDIT_TEXT_BYTES, PdfRect, ReflowLayout, ReflowLine, ReflowRun, TextAlign, TextEditError, TextStyle, TextStyleOverride,
};
use unicode_bidi::BidiInfo;
use unicode_segmentation::UnicodeSegmentation;

/// Replaces character range `start..end` (0-based Unicode scalar offsets) in `original` with `replacement`.
pub fn replace_char_range(original: &str, start: usize, end: usize, replacement: &str) -> Result<String, TextEditError> {
    if start > end {
        return Err(TextEditError::InvalidCharRange);
    }
    let char_count = original.chars().count();
    if end > char_count {
        return Err(TextEditError::InvalidCharRange);
    }
    let byte_start = original.char_indices().nth(start).map_or(original.len(), |(i, _)| i);
    let byte_end = original.char_indices().nth(end).map_or(original.len(), |(i, _)| i);
    let new_len = byte_start + replacement.len() + (original.len() - byte_end);
    if new_len > MAX_EDIT_TEXT_BYTES {
        return Err(TextEditError::TextTooLong);
    }
    let mut out = String::with_capacity(new_len);
    out.push_str(&original[..byte_start]);
    out.push_str(replacement);
    out.push_str(&original[byte_end..]);
    Ok(out)
}

/// Reflows `new_text` inside `block` with an optional [`TextStyleOverride`] and resolved font.
/// When `force_fallback` is true (`bundled:Tuffy`), all characters route through the bundled fallback font.
pub(crate) fn reflow_block_with_style(
    block: &EditableBlock,
    font: Option<&PdfFontInfo>,
    force_fallback: bool,
    style_override: &TextStyleOverride,
    new_text: &str,
) -> Result<ReflowLayout, TextEditError> {
    if !block.editable {
        return Err(TextEditError::NotEditable(
            block.refusal.unwrap_or(super::model::EditRefusal::ComplexContentStructure),
        ));
    }
    if new_text.len() > MAX_EDIT_TEXT_BYTES {
        return Err(TextEditError::TextTooLong);
    }
    let normalized = normalize_input(new_text)?;
    if new_text.is_empty() {
        return Ok(ReflowLayout {
            lines: Vec::new(),
            used_bbox: block.bbox,
            overflow: false,
            overflow_lines: 0,
            overflow_chars: 0,
            uses_fallback_font: false,
        });
    }
    if normalized.trim().is_empty() {
        return Err(TextEditError::UnsupportedText(
            "replacement text can't be only whitespace; delete the block instead",
        ));
    }

    let bidi = BidiInfo::new(&normalized, None);
    if bidi.levels.iter().any(|l| l.is_rtl()) {
        return Err(TextEditError::UnsupportedText("right-to-left text is not supported yet"));
    }

    let eff_font = if force_fallback { None } else { font };
    let owned_style: TextStyle = style_override.effective_style(&block.style);
    let style = &owned_style;
    let geom = &block.geometry;
    let max_right = geom.right_x.min(block.max_bbox.x1).min(geom.page_box.x1);
    let column_width = (max_right - geom.left_x).max(0.0);
    if column_width < style.font_size * 0.5 {
        return Ok(ReflowLayout {
            lines: Vec::new(),
            used_bbox: block.bbox,
            overflow: true,
            overflow_lines: 1,
            overflow_chars: normalized.chars().count(),
            uses_fallback_font: false,
        });
    }
    let mut wrapped_texts: Vec<String> = Vec::new();
    let mut uses_fallback = false;

    for (para_idx, para) in normalized.split('\n').enumerate() {
        if para.is_empty() {
            wrapped_texts.push(String::new());
            continue;
        }
        let first_indent = if para_idx == 0 {
            style.first_line_indent.min(column_width * 0.4)
        } else {
            0.0
        };
        let para_lines = wrap_paragraph(para, eff_font, style, column_width, first_indent, &mut uses_fallback)?;
        wrapped_texts.extend(para_lines);
    }

    let default_ascent = eff_font.map_or(850.0, |f| f.ascent_1000) / 1000.0 * style.font_size;
    let default_descent = eff_font.map_or(250.0, |f| f.descent_1000) / 1000.0 * style.font_size;
    let mut lines: Vec<ReflowLine> = Vec::with_capacity(wrapped_texts.len());
    let mut line_extents: Vec<(f32, f32)> = Vec::with_capacity(wrapped_texts.len());
    let mut overflow_lines = 0usize;
    let mut overflow_chars = 0usize;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for (idx, line_text) in wrapped_texts.into_iter().enumerate() {
        let indent = if idx == 0 { style.first_line_indent.min(column_width * 0.4) } else { 0.0 };
        let (runs, width, line_fallback, line_asc, line_desc) = shape_line(&line_text, eff_font, style, default_ascent, default_descent)?;
        uses_fallback |= line_fallback;
        line_extents.push((line_asc, line_desc));
        let baseline_y = geom.first_baseline_y - (idx as f32) * style.line_height;
        let baseline_x = match style.align {
            TextAlign::Left => geom.left_x + indent,
            TextAlign::Center => geom.left_x + ((column_width - width) * 0.5).max(0.0),
            TextAlign::Right => (max_right - width).max(geom.left_x),
        };
        let line_bottom = baseline_y - line_desc;
        let line_top = baseline_y + line_asc;
        let horiz_overflow =
            !width.is_finite() || baseline_x < geom.page_box.x0 - 0.5 || baseline_x + width > max_right + 0.5 || baseline_x + width > geom.page_box.x1 + 0.5;
        let vert_overflow = idx >= MAX_BLOCK_LINES
            || line_bottom < block.max_bbox.y0 - 0.5
            || line_bottom < geom.page_box.y0 - 0.5
            || line_top > block.max_bbox.y1 + 0.5
            || line_top > geom.page_box.y1 + 0.5;
        if horiz_overflow || vert_overflow {
            overflow_lines += 1;
            overflow_chars += line_text.chars().count().max(1);
        }
        min_x = min_x.min(baseline_x);
        max_x = max_x.max(baseline_x + width);
        min_y = min_y.min(line_bottom);
        max_y = max_y.max(line_top);
        lines.push(ReflowLine {
            text: line_text,
            baseline_x,
            baseline_y,
            width,
            runs,
        });
    }

    // Round 7–8 Blocking #2/#3: verify adjacent replacement lines never overlap vertically using actual
    // glyph outline extents (e.g. Tuffy `ɣ` descender + `Ů` ascender) as well as font-size floor.
    if lines.len() > 1 {
        let min_floor = style.font_size * 1.05;
        for pair in line_extents.windows(2) {
            let needed = (pair[0].1 + pair[1].0).max(min_floor);
            if !style.line_height.is_finite() || style.line_height < needed {
                return Err(TextEditError::UnsupportedText("line spacing is too tight for multiple lines without overlap"));
            }
        }
    }

    let used_bbox = if lines.is_empty() {
        block.bbox
    } else {
        PdfRect::new(min_x, min_y, max_x.max(min_x), max_y.max(min_y))
    };

    Ok(ReflowLayout {
        lines,
        used_bbox,
        overflow: overflow_lines > 0,
        overflow_lines,
        overflow_chars,
        uses_fallback_font: uses_fallback,
    })
}

fn normalize_input(input: &str) -> Result<String, TextEditError> {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control() => return Err(TextEditError::UnsupportedText("control characters are not allowed")),
            c => out.push(c),
        }
    }
    Ok(out)
}

fn wrap_paragraph(
    para: &str,
    font: Option<&PdfFontInfo>,
    style: &super::model::TextStyle,
    column_width: f32,
    first_indent: f32,
    uses_fallback: &mut bool,
) -> Result<Vec<String>, TextEditError> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0.0f32;
    let mut max_w = (column_width - first_indent).max(0.0);

    let tokens = split_words_and_spaces(para);
    for token in tokens {
        let is_space = token.chars().all(char::is_whitespace);
        if is_space && current.is_empty() {
            continue;
        }
        let tok_w = measure_str(token, font, style, uses_fallback)?;
        if current.is_empty() {
            if tok_w <= max_w {
                current.push_str(token);
                current_width = tok_w;
            } else {
                // Hard-break an overlong word at grapheme boundaries so it never protrudes past the margin.
                for g in token.graphemes(true) {
                    let gw = measure_str(g, font, style, uses_fallback)?;
                    if !current.is_empty() && current_width + gw > max_w {
                        lines.push(std::mem::take(&mut current));
                        current_width = 0.0;
                        max_w = column_width;
                    }
                    current.push_str(g);
                    current_width += gw;
                }
            }
        } else if current_width + tok_w <= max_w + 0.25 {
            current.push_str(token);
            current_width += tok_w;
        } else if is_space {
            lines.push(current.trim_end().to_string());
            current.clear();
            current_width = 0.0;
            max_w = column_width;
        } else {
            lines.push(current.trim_end().to_string());
            current.clear();
            current_width = 0.0;
            max_w = column_width;
            if tok_w <= max_w {
                current.push_str(token);
                current_width = tok_w;
            } else {
                for g in token.graphemes(true) {
                    let gw = measure_str(g, font, style, uses_fallback)?;
                    if !current.is_empty() && current_width + gw > max_w {
                        lines.push(std::mem::take(&mut current));
                        current_width = 0.0;
                    }
                    current.push_str(g);
                    current_width += gw;
                }
            }
        }
    }
    if !current.trim_end().is_empty() {
        lines.push(current.trim_end().to_string());
    }
    Ok(lines)
}

fn split_words_and_spaces(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut prev_ws: Option<bool> = None;
    for (idx, ch) in s.char_indices() {
        let ws = ch.is_whitespace();
        if let Some(p) = prev_ws
            && p != ws
        {
            out.push(&s[start..idx]);
            start = idx;
        }
        prev_ws = Some(ws);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn measure_str(s: &str, font: Option<&PdfFontInfo>, style: &super::model::TextStyle, uses_fallback: &mut bool) -> Result<f32, TextEditError> {
    let scale_h = style.horiz_scale / 100.0;
    let neg_spacing = style.char_spacing < 0.0 || style.word_spacing < 0.0;
    let mut cursor = 0.0f32;
    let mut painted_right = 0.0f32;
    for ch in s.chars() {
        // ISO 32000-1 §9.3.3: `Tw` applies ONLY to single-byte code 0x20 (never to 2-byte CID Type0 or fallback fonts).
        let (adv_1000, is_single_byte_space) = if let Some((b, len, w)) = font.and_then(|f| f.encode_char(ch)) {
            (w, len == 1 && b[0] == 0x20)
        } else if let Some(w) = fallback_char_width_1000(ch) {
            *uses_fallback = true;
            (w, false)
        } else {
            return Err(TextEditError::UnsupportedText("character has no glyph in original or fallback font"));
        };
        let extra = style.char_spacing + if is_single_byte_space { style.word_spacing } else { 0.0 };
        let glyph_w = (adv_1000 / 1000.0) * style.font_size * scale_h;
        let ch_w = ((adv_1000 / 1000.0) * style.font_size + extra) * scale_h;
        if !glyph_w.is_finite() || !ch_w.is_finite() || ch_w <= 0.0 || (neg_spacing && glyph_w > 0.0 && ch_w < glyph_w * 0.75) {
            return Err(TextEditError::UnsupportedText("negative character or word spacing causes overlapping glyphs"));
        }
        painted_right = painted_right.max(cursor + glyph_w);
        cursor += ch_w;
    }
    Ok(cursor.max(painted_right))
}

/// Single-character advance width in PDF points matching [`reflow_block`] and [`measure_prefix_width`] identically.
#[must_use]
pub(crate) fn char_advance_pdf_pts(ch: char, font: Option<&PdfFontInfo>, style: &super::model::TextStyle, use_fallback: bool) -> f32 {
    let scale_h = style.horiz_scale / 100.0;
    let (adv_1000, is_single_byte_space) = if !use_fallback && let Some((b, len, w)) = font.and_then(|f| f.encode_char(ch)) {
        (w, len == 1 && b[0] == 0x20)
    } else if let Some(w) = fallback_char_width_1000(ch) {
        (w, false)
    } else {
        (500.0, false)
    };
    let extra = style.char_spacing + if is_single_byte_space { style.word_spacing } else { 0.0 };
    let ch_w = ((adv_1000 / 1000.0) * style.font_size + extra) * scale_h;
    if ch_w.is_finite() && ch_w > 0.0 { ch_w } else { 0.0 }
}

/// Measures the horizontal advance in PDF points of `prefix` for live caret and selection geometry (M4).
pub(crate) fn measure_prefix_width(prefix: &str, font: Option<&PdfFontInfo>, style: &super::model::TextStyle) -> f32 {
    let mut cursor = 0.0f32;
    for ch in prefix.chars() {
        let use_fb = font.and_then(|f| f.encode_char(ch)).is_none();
        cursor += char_advance_pdf_pts(ch, font, style, use_fb);
    }
    cursor
}

fn shape_line(
    line: &str,
    font: Option<&PdfFontInfo>,
    style: &super::model::TextStyle,
    default_ascent: f32,
    default_descent: f32,
) -> Result<(Vec<ReflowRun>, f32, bool, f32, f32), TextEditError> {
    let scale_h = style.horiz_scale / 100.0;
    let neg_spacing = style.char_spacing < 0.0 || style.word_spacing < 0.0;
    let mut runs: Vec<ReflowRun> = Vec::new();
    let mut cursor = 0.0f32;
    let mut painted_right = 0.0f32;
    let mut uses_fallback = false;
    let mut max_asc = style.font_size * 0.85;
    let mut max_desc = style.font_size * 0.25;

    for ch in line.chars() {
        let (use_fb, bytes, byte_len, adv_1000) = if let Some((b, len, w)) = font.and_then(|f| f.encode_char(ch)) {
            max_asc = max_asc.max(default_ascent);
            max_desc = max_desc.max(default_descent);
            (false, b, len, w)
        } else if let Some(w) = fallback_char_width_1000(ch) {
            uses_fallback = true;
            if let Some((a1000, d1000)) = fallback_char_vertical_extents_1000(ch) {
                max_asc = max_asc.max((a1000 / 1000.0) * style.font_size);
                max_desc = max_desc.max((d1000 / 1000.0) * style.font_size);
            }
            (true, [0, 0], 0, w)
        } else {
            return Err(TextEditError::UnsupportedText("character has no glyph in original or fallback font"));
        };
        let is_single_byte_space = !use_fb && byte_len == 1 && bytes[0] == 0x20;
        let extra = style.char_spacing + if is_single_byte_space { style.word_spacing } else { 0.0 };
        let glyph_w = (adv_1000 / 1000.0) * style.font_size * scale_h;
        let ch_w = ((adv_1000 / 1000.0) * style.font_size + extra) * scale_h;
        if !glyph_w.is_finite() || !ch_w.is_finite() || ch_w <= 0.0 || (neg_spacing && glyph_w > 0.0 && ch_w < glyph_w * 0.75) {
            return Err(TextEditError::UnsupportedText("negative character or word spacing causes overlapping glyphs"));
        }
        painted_right = painted_right.max(cursor + glyph_w);
        cursor += ch_w;

        if let Some(last) = runs.last_mut()
            && last.use_fallback == use_fb
        {
            last.text.push(ch);
            if !use_fb {
                last.encoded_original.extend_from_slice(&bytes[..byte_len]);
            }
            last.width += ch_w;
        } else {
            let mut encoded_original = Vec::new();
            if !use_fb {
                encoded_original.extend_from_slice(&bytes[..byte_len]);
            }
            runs.push(ReflowRun {
                text: ch.to_string(),
                use_fallback: use_fb,
                encoded_original,
                width: ch_w,
            });
        }
    }
    Ok((runs, cursor.max(painted_right), uses_fallback, max_asc, max_desc))
}
