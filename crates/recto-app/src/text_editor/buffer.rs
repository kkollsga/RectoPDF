//! **Pure-Rust in-place text buffer, grapheme cursor/selection, IME marked text, and local draft undo/redo**
//! (Edit Mode M4; AGENTS.md Rules 2, 6, 7).
//!
//! All editing rules, UTF-8 <-> UTF-16 (`NSTextInputClient` `NSRange`) conversions, word/grapheme stepping,
//! and 64 KiB bounds live here and are unit-tested without launching the app.

use recto_core::text_edit::{EditableBlock, LivePageContext, MAX_EDIT_TEXT_BYTES, ReflowLayout, TextStyleOverride};
use unicode_segmentation::UnicodeSegmentation;

/// Maximum local undo snapshots kept inside a single active draft.
const MAX_DRAFT_UNDO: usize = 64;

/// Uncommitted IME composition range inside the buffer (never written to session history or journals).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkedSpan {
    /// Start byte offset in `text` (guaranteed UTF-8 char boundary).
    pub start: usize,
    /// Byte length of the marked composition substring.
    pub len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DraftSnap {
    text: String,
    caret: usize,
    anchor: usize,
}

/// Pure-Rust editable draft for one verified text block.
#[derive(Clone, Debug)]
pub struct TextDraftBuffer {
    pub initial_text: String,
    pub text: String,
    pub caret: usize,
    pub anchor: usize,
    pub marked: Option<MarkedSpan>,
    pre_marked_snap: Option<DraftSnap>,
    undo: Vec<DraftSnap>,
    redo: Vec<DraftSnap>,
}

impl TextDraftBuffer {
    /// Creates a new draft initialized with `initial_text` and caret at the end.
    #[must_use]
    pub fn new(initial_text: String) -> Self {
        let end = initial_text.len();
        Self {
            text: initial_text.clone(),
            initial_text,
            caret: end,
            anchor: end,
            marked: None,
            pre_marked_snap: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Whether the committed text differs from what the block held when editing began.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.text != self.initial_text
    }

    /// Ordered `(start, end)` byte range of the current selection.
    #[must_use]
    pub fn selection_bytes(&self) -> (usize, usize) {
        if self.caret <= self.anchor {
            (self.caret, self.anchor)
        } else {
            (self.anchor, self.caret)
        }
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }

    #[must_use]
    pub fn selected_text(&self) -> &str {
        let (a, b) = self.selection_bytes();
        &self.text[a..b]
    }

    /// Selection as UTF-16 `(location, length)` for `NSTextInputClient`.
    #[must_use]
    pub fn selection_utf16(&self) -> (u32, u32) {
        let (a, b) = self.selection_bytes();
        let start = utf8_to_utf16(&self.text, a);
        let end = utf8_to_utf16(&self.text, b);
        (start, end.saturating_sub(start))
    }

    /// Marked IME range as UTF-16 `(location, length)` for `NSTextInputClient`, or `None`.
    #[must_use]
    pub fn marked_utf16(&self) -> Option<(u32, u32)> {
        let m = self.marked?;
        let start = utf8_to_utf16(&self.text, m.start);
        let end = utf8_to_utf16(&self.text, m.start.saturating_add(m.len).min(self.text.len()));
        Some((start, end.saturating_sub(start)))
    }

    /// Converts a UTF-16 `(location, length)` range to valid UTF-8 byte bounds clamped to `self.text`.
    #[must_use]
    pub fn utf16_range_to_bytes(&self, loc: u32, len: u32) -> (usize, usize) {
        let a = utf16_to_utf8(&self.text, loc);
        let b = utf16_to_utf8(&self.text, loc.saturating_add(len));
        (a.min(b), a.max(b))
    }

    fn push_undo_snap(&mut self, snap: DraftSnap) {
        if self.undo.last().is_some_and(|prev| prev == &snap) {
            return;
        }
        if self.undo.len() >= MAX_DRAFT_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(snap);
        self.redo.clear();
    }

    fn push_undo(&mut self) {
        let snap = self.pre_marked_snap.take().unwrap_or_else(|| DraftSnap {
            text: self.text.clone(),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.push_undo_snap(snap);
    }

    /// Inserts committed text (replacing any active IME marked span, explicit replacement UTF-16 range, or selection).
    /// Returns `false` if inserting would exceed `MAX_EDIT_TEXT_BYTES`.
    pub fn insert_text(&mut self, incoming: &str, replace_utf16: Option<(u32, u32)>) -> bool {
        let cleaned = sanitize_insert(incoming);
        let (start, end) = if let Some((loc, len)) = replace_utf16 {
            self.utf16_range_to_bytes(loc, len)
        } else if let Some(m) = self.marked {
            (m.start.min(self.text.len()), m.start.saturating_add(m.len).min(self.text.len()))
        } else {
            self.selection_bytes()
        };
        let new_len = self.text.len().saturating_sub(end - start).saturating_add(cleaned.len());
        if new_len > MAX_EDIT_TEXT_BYTES {
            return false;
        }
        self.push_undo();
        self.text.replace_range(start..end, &cleaned);
        let pos = start + cleaned.len();
        self.caret = pos;
        self.anchor = pos;
        self.marked = None;
        true
    }

    /// Updates uncommitted IME composition text (never pushed to undo/journal until committed).
    pub fn set_marked_text(&mut self, incoming: &str, sel_loc_utf16: u32, sel_len_utf16: u32, replace_utf16: Option<(u32, u32)>) -> bool {
        let cleaned = sanitize_insert(incoming);
        let (start, end) = if let Some((loc, len)) = replace_utf16 {
            self.utf16_range_to_bytes(loc, len)
        } else if let Some(m) = self.marked {
            (m.start.min(self.text.len()), m.start.saturating_add(m.len).min(self.text.len()))
        } else {
            self.selection_bytes()
        };
        let new_len = self.text.len().saturating_sub(end - start).saturating_add(cleaned.len());
        if new_len > MAX_EDIT_TEXT_BYTES {
            return false;
        }
        if self.marked.is_none() {
            self.pre_marked_snap = Some(DraftSnap {
                text: self.text.clone(),
                caret: self.caret,
                anchor: self.anchor,
            });
        }
        self.text.replace_range(start..end, &cleaned);
        if cleaned.is_empty() {
            self.marked = None;
            if let Some(snap) = self.pre_marked_snap.take()
                && snap.text != self.text
            {
                self.push_undo_snap(snap);
            }
            self.caret = start;
            self.anchor = start;
        } else {
            let rel_a = utf16_to_utf8(&cleaned, sel_loc_utf16);
            let rel_b = utf16_to_utf8(&cleaned, sel_loc_utf16.saturating_add(sel_len_utf16));
            self.marked = Some(MarkedSpan { start, len: cleaned.len() });
            self.anchor = start + rel_a;
            self.caret = start + rel_b;
        }
        true
    }

    /// Whether an uncommitted IME composition span is active.
    #[must_use]
    pub fn has_marked_text(&self) -> bool {
        self.marked.is_some()
    }

    /// Cancels an active IME composition, restoring the pre-composition text/selection without polluting undo or redo.
    pub fn cancel_marked(&mut self) -> bool {
        if self.marked.take().is_none() {
            return false;
        }
        if let Some(snap) = self.pre_marked_snap.take() {
            self.text = snap.text;
            self.caret = snap.caret.min(self.text.len());
            self.anchor = snap.anchor.min(self.text.len());
        }
        true
    }

    /// Finalizes any active IME marked text without changing characters (pushing the pre-marked snapshot only if text changed).
    pub fn unmark_text(&mut self) {
        if self.marked.take().is_some()
            && let Some(snap) = self.pre_marked_snap.take()
            && snap.text != self.text
        {
            self.push_undo_snap(snap);
        }
    }

    /// Deletes one grapheme cluster backward (or the active selection).
    pub fn delete_backward(&mut self) -> bool {
        self.unmark_text();
        let (a, b) = self.selection_bytes();
        let del = if a != b {
            (a, b)
        } else if a == 0 {
            return false;
        } else {
            (prev_grapheme(&self.text, a), a)
        };
        self.push_undo();
        self.text.replace_range(del.0..del.1, "");
        self.caret = del.0;
        self.anchor = del.0;
        true
    }

    /// Deletes one grapheme cluster forward (or the active selection).
    pub fn delete_forward(&mut self) -> bool {
        self.unmark_text();
        let (a, b) = self.selection_bytes();
        let del = if a != b {
            (a, b)
        } else if b >= self.text.len() {
            return false;
        } else {
            (b, next_grapheme(&self.text, b))
        };
        self.push_undo();
        self.text.replace_range(del.0..del.1, "");
        self.caret = del.0;
        self.anchor = del.0;
        true
    }

    /// Deletes one word backward (or the active selection).
    pub fn delete_word_backward(&mut self) -> bool {
        self.unmark_text();
        let (a, b) = self.selection_bytes();
        let del = if a != b {
            (a, b)
        } else if a == 0 {
            return false;
        } else {
            (prev_word(&self.text, a), a)
        };
        self.push_undo();
        self.text.replace_range(del.0..del.1, "");
        self.caret = del.0;
        self.anchor = del.0;
        true
    }

    /// Cuts the current selection, returning the removed text (caller enforces copy restrictions first!).
    pub fn cut_selection(&mut self) -> Option<String> {
        self.unmark_text();
        let (a, b) = self.selection_bytes();
        if a == b {
            return None;
        }
        let cut = self.text[a..b].to_string();
        self.push_undo();
        self.text.replace_range(a..b, "");
        self.caret = a;
        self.anchor = a;
        Some(cut)
    }

    pub fn select_all(&mut self) {
        self.unmark_text();
        self.anchor = 0;
        self.caret = self.text.len();
    }

    pub fn move_left(&mut self, extend: bool, word: bool) {
        self.unmark_text();
        if !extend && self.has_selection() {
            let (a, _) = self.selection_bytes();
            self.caret = a;
            self.anchor = a;
            return;
        }
        let next = if word {
            prev_word(&self.text, self.caret)
        } else {
            prev_grapheme(&self.text, self.caret)
        };
        self.caret = next;
        if !extend {
            self.anchor = next;
        }
    }

    pub fn move_right(&mut self, extend: bool, word: bool) {
        self.unmark_text();
        if !extend && self.has_selection() {
            let (_, b) = self.selection_bytes();
            self.caret = b;
            self.anchor = b;
            return;
        }
        let next = if word {
            next_word(&self.text, self.caret)
        } else {
            next_grapheme(&self.text, self.caret)
        };
        self.caret = next;
        if !extend {
            self.anchor = next;
        }
    }

    pub fn move_doc_start(&mut self, extend: bool) {
        self.unmark_text();
        self.caret = 0;
        if !extend {
            self.anchor = 0;
        }
    }

    pub fn move_doc_end(&mut self, extend: bool) {
        self.unmark_text();
        self.caret = self.text.len();
        if !extend {
            self.anchor = self.caret;
        }
    }

    pub fn move_line_edge(&mut self, start: bool, extend: bool, layout: &ReflowLayout) {
        self.unmark_text();
        let spans = map_layout_line_spans(&self.text, layout);
        let idx = line_for_offset(&spans, self.caret);
        let target = spans
            .get(idx)
            .map_or(if start { 0 } else { self.text.len() }, |(a, b)| if start { *a } else { *b });
        self.caret = target;
        if !extend {
            self.anchor = target;
        }
    }

    pub fn move_vertical(&mut self, down: bool, extend: bool, ctx: &LivePageContext, block: &EditableBlock, style: &TextStyleOverride, layout: &ReflowLayout) {
        self.unmark_text();
        let spans = map_layout_line_spans(&self.text, layout);
        if spans.is_empty() {
            return;
        }
        let cur = line_for_offset(&spans, self.caret);
        let next = if down {
            if cur + 1 >= spans.len() {
                self.move_doc_end(extend);
                return;
            }
            cur + 1
        } else {
            if cur == 0 {
                self.move_doc_start(extend);
                return;
            }
            cur - 1
        };
        let (a, b) = spans[cur];
        let clamped = self.caret.clamp(a, b);
        let cur_x = layout.lines.get(cur).map_or(block.geometry.left_x, |l| {
            l.baseline_x + ctx.measure_prefix_with_style(block, style, &self.text[a..clamped])
        });
        let target = offset_at_x(ctx, block, style, layout, &spans, &self.text, next, cur_x);
        self.caret = target;
        if !extend {
            self.anchor = target;
        }
    }

    /// Places caret or selects word/line from a click in PDF user-space `(pdf_x, pdf_y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn click_pdf_point(
        &mut self,
        pdf_x: f32,
        pdf_y: f32,
        clicks: u32,
        extend: bool,
        ctx: &LivePageContext,
        block: &EditableBlock,
        style: &TextStyleOverride,
        layout: &ReflowLayout,
    ) {
        self.unmark_text();
        let spans = map_layout_line_spans(&self.text, layout);
        if spans.is_empty() || layout.lines.is_empty() {
            self.caret = self.text.len();
            if !extend {
                self.anchor = self.caret;
            }
            return;
        }
        // Pick line whose baseline is closest to `pdf_y`.
        let (asc, desc) = ctx.font_vertical_extents_with_style(block, style);
        let mut best_line = 0usize;
        let mut best_dist = f32::INFINITY;
        for (i, line) in layout.lines.iter().enumerate() {
            let mid_y = line.baseline_y + (asc - desc) * 0.5;
            let dist = (pdf_y - mid_y).abs();
            if dist < best_dist {
                best_dist = dist;
                best_line = i;
            }
        }
        let target = offset_at_x(ctx, block, style, layout, &spans, &self.text, best_line, pdf_x);
        if clicks >= 3 {
            let (a, b) = spans[best_line];
            self.anchor = a;
            self.caret = b;
        } else if clicks == 2 {
            let (a, b) = word_bounds_at(&self.text, target);
            self.anchor = a;
            self.caret = b;
        } else {
            self.caret = target;
            if !extend {
                self.anchor = target;
            }
        }
    }

    pub fn undo(&mut self) -> bool {
        if self.marked.is_some() {
            // Undo during active IME composition cancels the uncommitted composition without polluting redo (Significant #5).
            return self.cancel_marked();
        }
        let Some(prev) = self.undo.pop() else { return false };
        self.redo.push(DraftSnap {
            text: self.text.clone(),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.text = prev.text;
        self.caret = prev.caret.min(self.text.len());
        self.anchor = prev.anchor.min(self.text.len());
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(next) = self.redo.pop() else { return false };
        self.undo.push(DraftSnap {
            text: self.text.clone(),
            caret: self.caret,
            anchor: self.anchor,
        });
        self.text = next.text;
        self.caret = next.caret.min(self.text.len());
        self.anchor = next.anchor.min(self.text.len());
        true
    }
}

/// Maps each `ReflowLine` back to its `(start, end)` byte range inside `text` so caret, selection, and
/// IME underline rects align accurately with wrapped lines even across soft wraps and explicit newlines.
#[must_use]
pub fn map_layout_line_spans(text: &str, layout: &ReflowLayout) -> Vec<(usize, usize)> {
    let mut spans = Vec::with_capacity(layout.lines.len());
    let mut cursor = 0usize;
    for (idx, line) in layout.lines.iter().enumerate() {
        if idx > 0 && cursor < text.len() {
            // Skip the single wrap separator (newline or spaces trimmed at wrap boundary).
            let rem = &text[cursor..];
            if rem.starts_with('\n') {
                cursor += 1;
            } else if !line.text.is_empty() {
                while cursor < text.len() && text.as_bytes()[cursor] == b' ' && !text[cursor..].starts_with(&line.text) {
                    cursor += 1;
                }
            }
        }
        let start = cursor.min(text.len());
        let end = if line.text.is_empty() {
            start
        } else if text[start..].starts_with(&line.text) {
            start + line.text.len()
        } else {
            // Fallback: advance by character count on valid UTF-8 boundaries.
            let n = line.text.chars().count();
            text[start..].char_indices().nth(n).map_or(text.len(), |(off, _)| start + off)
        };
        spans.push((start, end));
        cursor = end;
    }
    spans
}

/// Returns which wrapped line index owns byte offset `offset`.
#[must_use]
pub fn line_for_offset(spans: &[(usize, usize)], offset: usize) -> usize {
    for (i, &(a, b)) in spans.iter().enumerate() {
        if offset <= b || i + 1 == spans.len() {
            let _ = a;
            return i;
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn offset_at_x(
    ctx: &LivePageContext,
    block: &EditableBlock,
    style: &TextStyleOverride,
    layout: &ReflowLayout,
    spans: &[(usize, usize)],
    text: &str,
    line_idx: usize,
    pdf_x: f32,
) -> usize {
    let Some(&(a, b)) = spans.get(line_idx) else { return text.len() };
    let Some(line) = layout.lines.get(line_idx) else { return a };
    let target_w = (pdf_x - line.baseline_x).max(0.0);
    let slice = &text[a..b];
    if slice.is_empty() || target_w <= 0.0 {
        return a;
    }
    // Collect grapheme boundary byte offsets once and binary-search (`O(log k)` prefix measures — Significant #8).
    let mut bounds: Vec<usize> = Vec::with_capacity(slice.len().min(64) + 1);
    bounds.push(a);
    let mut pos = a;
    for g in slice.graphemes(true) {
        pos += g.len();
        bounds.push(pos);
    }
    let mut lo = 0usize;
    let mut hi = bounds.len() - 1;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        let w = ctx.measure_prefix_with_style(block, style, &text[a..bounds[mid]]);
        if w < target_w {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let w_lo = ctx.measure_prefix_with_style(block, style, &text[a..bounds[lo]]);
    let w_hi = ctx.measure_prefix_with_style(block, style, &text[a..bounds[hi]]);
    if (w_hi - target_w).abs() < (w_lo - target_w).abs() {
        bounds[hi]
    } else {
        bounds[lo]
    }
}

fn sanitize_insert(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\t' => out.push(' '),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn utf8_to_utf16(text: &str, byte_offset: usize) -> u32 {
    let clamped = floor_char_boundary(text, byte_offset);
    text[..clamped].encode_utf16().count() as u32
}

pub fn utf16_to_utf8(text: &str, utf16_offset: u32) -> usize {
    let mut units = 0u32;
    for (idx, ch) in text.char_indices() {
        if units >= utf16_offset {
            return idx;
        }
        units = units.saturating_add(ch.len_utf16() as u32);
    }
    text.len()
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn prev_grapheme(text: &str, offset: usize) -> usize {
    let clamped = floor_char_boundary(text, offset);
    text[..clamped].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
}

fn next_grapheme(text: &str, offset: usize) -> usize {
    let clamped = floor_char_boundary(text, offset);
    if clamped >= text.len() {
        return text.len();
    }
    text[clamped..].grapheme_indices(true).nth(1).map_or(text.len(), |(i, _)| clamped + i)
}

fn prev_word(text: &str, offset: usize) -> usize {
    let clamped = floor_char_boundary(text, offset);
    let mut best = 0usize;
    for (idx, seg) in text[..clamped].split_word_bound_indices() {
        if !seg.chars().all(char::is_whitespace) && idx < clamped {
            best = idx;
        }
    }
    best
}

fn next_word(text: &str, offset: usize) -> usize {
    let clamped = floor_char_boundary(text, offset);
    for (idx, seg) in text[clamped..].split_word_bound_indices() {
        let end = clamped + idx + seg.len();
        if !seg.chars().all(char::is_whitespace) && end > clamped {
            return end;
        }
    }
    text.len()
}

fn word_bounds_at(text: &str, offset: usize) -> (usize, usize) {
    let clamped = floor_char_boundary(text, offset);
    for (idx, seg) in text.split_word_bound_indices() {
        let end = idx + seg.len();
        if clamped >= idx && clamped <= end && !seg.is_empty() {
            return (idx, end);
        }
    }
    (clamped, clamped)
}
