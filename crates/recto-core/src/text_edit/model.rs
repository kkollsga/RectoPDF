//! Core data types, strict untrusted-input bounds, and deterministic block anchors for M3 text editing.

use sha2::{Digest, Sha256};

/// Maximum decoded content stream bytes inspected per page (Rule 6: untrusted input cap).
pub const MAX_STREAM_BYTES: usize = 4 * 1024 * 1024;
/// Maximum PDF content-stream operations parsed per page.
pub const MAX_OPERATIONS: usize = 200_000;
/// Maximum number of content streams in a page's `/Contents` array.
pub const MAX_CONTENT_STREAMS: usize = 256;
/// Maximum graphics state (`q`/`Q`) nesting depth.
pub const MAX_GSTATE_DEPTH: usize = 64;
/// Maximum number of logical text blocks returned per page.
pub const MAX_BLOCKS_PER_PAGE: usize = 512;
/// Maximum positioned text runs collected per page before refusing inspection.
pub const MAX_TEXT_RUNS: usize = 16_384;
/// Maximum replacement text bytes per block edit.
pub const MAX_EDIT_TEXT_BYTES: usize = 64 * 1024;
/// Maximum wrapped lines in a single block layout.
pub const MAX_BLOCK_LINES: usize = 512;
/// Maximum font resources inspected per page.
pub const MAX_FONTS_PER_PAGE: usize = 256;
/// Maximum byte length of a single PDF font resource name accepted during inspection.
pub const MAX_RESOURCE_NAME_BYTES: usize = 128;
/// Minimum allowed font size override in tenths of a PDF point (`4.0 pt`).
pub const MIN_FONT_SIZE_TENTHS: u16 = 40;
/// Maximum allowed font size override in tenths of a PDF point (`144.0 pt`).
pub const MAX_FONT_SIZE_TENTHS: u16 = 1_440;
/// Maximum cumulative decoded text bytes retained across positioned runs on one page (2 MiB).
pub const MAX_PAGE_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum decoded bytes for a single `/ToUnicode` CMap stream.
pub const MAX_CMAP_BYTES: usize = 512 * 1024;
/// Maximum cumulative `/ToUnicode` CMap bytes decoded across a single page.
pub const MAX_TOTAL_CMAP_BYTES: usize = 2 * 1024 * 1024;
/// Maximum distinct character-to-glyph mappings parsed from a single CMap.
pub const MAX_CMAP_ENTRIES: usize = 65_536;
/// Maximum cumulative CMap entry iterations across all fonts on one page (bounds overlapping `bfrange` DoS).
pub const MAX_TOTAL_CMAP_ENTRIES: usize = 65_536;

/// Semantic kind of a detected text block on a PDF page (including running headers & footers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Paragraph,
    Heading,
    Header,
    Footer,
    ListItem,
    Caption,
}

impl BlockKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Paragraph => "paragraph",
            Self::Heading => "heading",
            Self::Header => "header",
            Self::Footer => "footer",
            Self::ListItem => "list_item",
            Self::Caption => "caption",
        }
    }
}

/// Horizontal text alignment within a block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlign {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
}

/// Preserved PDF non-stroking (fill) color state for text operators.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextColor {
    Gray(f32),
    Rgb([f32; 3]),
    Cmyk([f32; 4]),
}

impl Default for TextColor {
    fn default() -> Self {
        Self::Gray(0.0)
    }
}

/// Axis-aligned rectangle in PDF page user-space points (`[x0, y0, x1, y1]`, origin bottom-left).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PdfRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl PdfRect {
    #[must_use]
    pub const fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    #[must_use]
    pub fn width(self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    #[must_use]
    pub fn height(self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    #[must_use]
    pub fn overlaps_x(self, other: Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1
    }

    #[must_use]
    pub fn as_array(self) -> [f32; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }
}

/// Captured typographic style of a block for faithful reflow and PDF operator emission.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    /// PDF font resource name (without leading `/`, e.g. `b"F1"`).
    pub font_name: Vec<u8>,
    /// Effective font size in page user-space points (includes `Tf` size and `Tm`/`CTM` vertical scale).
    pub font_size: f32,
    /// Character spacing `Tc` in unscaled text space units.
    pub char_spacing: f32,
    /// Word spacing `Tw` in unscaled text space units.
    pub word_spacing: f32,
    /// Horizontal scaling `Tz` as percentage (default `100.0`).
    pub horiz_scale: f32,
    /// Text rise `Ts` in unscaled text space units.
    pub rise: f32,
    /// Preserved fill color.
    pub color: TextColor,
    /// Measured line-to-line baseline distance in PDF points.
    pub line_height: f32,
    /// Inferred alignment within the block's box.
    pub align: TextAlign,
    /// First-line indentation relative to `left_x` in PDF points (clamped >= 0).
    pub first_line_indent: f32,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_name: b"F1".to_vec(),
            font_size: 12.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horiz_scale: 100.0,
            rise: 0.0,
            color: TextColor::default(),
            line_height: 14.4,
            align: TextAlign::Left,
            first_line_indent: 0.0,
        }
    }
}

/// Exact reason a detected text block cannot be safely edited in place (settled owner rule #8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditRefusal {
    /// Text uses clipping rendering mode (`Tr` 4..=7).
    ClippingText,
    /// Text is invisible (`Tr` 3, e.g. an OCR layer over a scanned image).
    InvisibleOcrText,
    /// Text matrix or CTM is rotated or sheared (non-axis-aligned).
    NonAxisAlignedTransform,
    /// Font resource is missing, corrupted, or uses an unsupported vertical writing mode.
    UnsupportedFont,
    /// Font encoding cannot be decoded reliably back to Unicode characters.
    UnmappedEncoding,
    /// Document has a `/StructTreeRoot` and this block is wrapped in tagged `/MCID` structure.
    TaggedPdfStructure,
    /// Text lies inside a Form XObject or interleaved with operators that cannot be safely isolated.
    ComplexContentStructure,
    /// Block contains mixed styles/scripts or RTL/bidirectional text that cannot be safely reflowed yet.
    UnsupportedScriptOrDirection,
}

impl EditRefusal {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ClippingText => "clipping_text",
            Self::InvisibleOcrText => "invisible_ocr_text",
            Self::NonAxisAlignedTransform => "non_axis_aligned_transform",
            Self::UnsupportedFont => "unsupported_font",
            Self::UnmappedEncoding => "unmapped_encoding",
            Self::TaggedPdfStructure => "tagged_pdf_structure",
            Self::ComplexContentStructure => "complex_content_structure",
            Self::UnsupportedScriptOrDirection => "unsupported_script",
        }
    }

    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::ClippingText => "This text is used as a clipping mask and can't be edited in place.",
            Self::InvisibleOcrText => "This text is an invisible OCR layer over a scan and can't be edited in place.",
            Self::NonAxisAlignedTransform => "This text is rotated or skewed and can't be edited in place.",
            Self::UnsupportedFont => "This block uses a font or writing mode that can't be edited safely.",
            Self::UnmappedEncoding => "This block's font encoding can't be mapped unambiguously to text.",
            Self::TaggedPdfStructure => "This text is part of a tagged PDF structure tree that can't be updated safely yet.",
            Self::ComplexContentStructure => "This block's PDF drawing instructions can't be isolated safely for replacement.",
            Self::UnsupportedScriptOrDirection => "This block uses right-to-left or complex shaping that can't be reflowed safely yet.",
        }
    }
}

/// One inclusive operation-index span `[start_op..=end_op]` inside a specific content stream of a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpSpan {
    /// Zero-based index into the page's `/Contents` stream array (0 for a single `/Contents` stream).
    pub stream_index: usize,
    /// Index of the enclosing `BT` operator in that stream.
    pub bt_index: usize,
    /// Index of the enclosing `ET` operator in that stream.
    pub et_index: usize,
    /// First operation belonging to this block (`>= bt_index`, inclusive).
    pub start_op: usize,
    /// Last operation belonging to this block (`<= et_index`, inclusive).
    pub end_op: usize,
    /// Graphics-state nesting depth at the enclosing `BT` (must be 0 or safely matched).
    pub q_depth: usize,
}

/// Column bounds, page clip rect, and active graphics CTM for an [`EditableBlock`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockGeometry {
    /// Page display rectangle in PDF points (hard clip boundary for horizontal/vertical overflow).
    pub page_box: PdfRect,
    /// Graphics-state CTM active when this block was drawn (positive axis-aligned uniform scale/translation).
    pub ctm: [f32; 6],
    /// Left and right text-column edges in PDF points.
    pub left_x: f32,
    pub right_x: f32,
    /// Baseline Y of the first line in PDF points.
    pub first_baseline_y: f32,
}

/// A detected text block on a PDF page, with its verified content-stream anchor and safe expansion bounds.
#[derive(Clone, Debug, PartialEq)]
pub struct EditableBlock {
    /// Stable deterministic anchor `blk-<16hex>`.
    pub id: String,
    /// 8-byte SHA-256 verification fingerprint of the block's original text and operator anchor.
    pub original_hash: [u8; 8],
    pub kind: BlockKind,
    /// Tight text bounding box in PDF page user-space points.
    pub bbox: PdfRect,
    /// Verified safe expansion box (downward into verified free space above obstacles).
    pub max_bbox: PdfRect,
    /// Column bounds, page clip rectangle, and active graphics CTM.
    pub geometry: BlockGeometry,
    /// Extracted Unicode text (lines joined by spaces within a paragraph or `\n` for explicit breaks).
    pub text: String,
    /// Number of original lines detected in this block.
    pub original_lines: u32,
    pub style: TextStyle,
    /// Whether this block passed every verification check and can be replaced safely.
    pub editable: bool,
    /// Explicit refusal reason when `editable == false`.
    pub refusal: Option<EditRefusal>,
    /// Exact content-stream operator spans owned by this block (empty when unverified).
    pub op_spans: Vec<OpSpan>,
}

/// Optional style overrides applied when replacing a text block (owner, 2026-12-28).
/// - `font`: an existing PDF page font resource name (e.g. `"F1"`), `"std14:<BaseFont>"`, or `"bundled:Tuffy"`.
/// - `font_size_tenths`: font size in tenths of a PDF point (`40..=1440` = `4.0..=144.0 pt`), keeping exact `Eq`/`Hash`.
/// - `color_rgb`: 24-bit `0xRRGGBB` fill colour (`0..=0xFF_FF_FF`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextStyleOverride {
    pub font: Option<String>,
    pub font_size_tenths: Option<u16>,
    pub color_rgb: Option<u32>,
}

impl TextStyleOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.font.is_none() && self.font_size_tenths.is_none() && self.color_rgb.is_none()
    }

    #[must_use]
    pub fn font_size(&self) -> Option<f32> {
        self.font_size_tenths.map(|t| f32::from(t) / 10.0)
    }

    /// Quantizes a requested PDF point size to tenths (`4.0..=144.0 pt`), returning `None` if non-finite or out of range.
    #[must_use]
    pub fn quantize_font_size(pt: f32) -> Option<u16> {
        if !pt.is_finite() {
            return None;
        }
        let tenths = (pt * 10.0).round();
        if !(f32::from(MIN_FONT_SIZE_TENTHS)..=f32::from(MAX_FONT_SIZE_TENTHS)).contains(&tenths) {
            return None;
        }
        Some(tenths as u16)
    }

    /// Whether every present override field satisfies strict untrusted-input bounds.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        if let Some(ref f) = self.font
            && (f.is_empty() || f.len() > MAX_RESOURCE_NAME_BYTES || f.bytes().any(|b| b < 0x20 || b == 0x7F))
        {
            return false;
        }
        if let Some(sz) = self.font_size_tenths
            && !(MIN_FONT_SIZE_TENTHS..=MAX_FONT_SIZE_TENTHS).contains(&sz)
        {
            return false;
        }
        if let Some(rgb) = self.color_rgb
            && rgb > 0xFF_FF_FF
        {
            return false;
        }
        true
    }

    /// Computes the effective [`TextStyle`] by applying size and colour overrides onto `base`.
    #[must_use]
    pub fn effective_style(&self, base: &TextStyle) -> TextStyle {
        let mut out = base.clone();
        if let Some(new_sz) = self.font_size() {
            let ratio = if base.font_size > 0.1 && base.line_height.is_finite() {
                (base.line_height / base.font_size).clamp(1.15, 2.5)
            } else {
                1.2
            };
            out.font_size = new_sz;
            out.line_height = new_sz * ratio;
        }
        if let Some(rgb) = self.color_rgb {
            let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
            let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
            let b = (rgb & 0xFF) as f32 / 255.0;
            out.color = TextColor::Rgb([r, g, b]);
        }
        out
    }

    /// Approximate heap bytes owned by this style override (for history byte-budget accounting).
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.font.as_ref().map_or(0, String::len)
    }
}

/// Logical text replacement (or added text box when `added_rect` is `Some`) to apply to a single page during Save rewrite or preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextReplacement {
    /// Deterministic block ID (`blk-<16hex>` for existing blocks, `add-<16hex>` for added text boxes).
    pub block_id: String,
    /// 8-byte original fingerprint verified before rewriting (`[0; 8]` for added text boxes).
    pub original_hash: [u8; 8],
    /// Replacement Unicode text (`""` deletes the block cleanly).
    pub new_text: String,
    /// Optional font, size, and colour overrides (empty = preserve original block style).
    pub style: TextStyleOverride,
    /// When `Some([x0, y0, x1, y1])` in tenths of a PDF point, creates a new text box at this rectangle
    /// instead of replacing an existing inspected block (M5 Add Text Box).
    pub added_rect: Option<[i32; 4]>,
}

/// All staged text replacements targeting one output page position during Save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageTextEdit<'a> {
    /// Zero-based position in `SaveRequest::pages`.
    pub position: u32,
    /// Ordered text replacements on this page (each block ID appears at most once).
    pub replacements: &'a [TextReplacement],
}

/// One shaped run within a reflowed line, selecting either the page's original font or the bundled fallback font.
#[derive(Clone, Debug, PartialEq)]
pub struct ReflowRun {
    pub text: String,
    pub use_fallback: bool,
    /// Pre-encoded bytes for the original PDF font when `!use_fallback`.
    pub encoded_original: Vec<u8>,
    /// Total advance width in PDF points.
    pub width: f32,
}

/// One wrapped line produced by pure-Rust reflow.
#[derive(Clone, Debug, PartialEq)]
pub struct ReflowLine {
    pub text: String,
    pub baseline_x: f32,
    pub baseline_y: f32,
    pub width: f32,
    pub runs: Vec<ReflowRun>,
}

/// Complete layout result of reflowing replacement text into an [`EditableBlock`].
#[derive(Clone, Debug, PartialEq)]
pub struct ReflowLayout {
    pub lines: Vec<ReflowLine>,
    pub used_bbox: PdfRect,
    pub overflow: bool,
    pub overflow_lines: usize,
    pub overflow_chars: usize,
    pub uses_fallback_font: bool,
}

/// Errors produced by text-edit inspection, reflow, or content-stream rewriting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextEditError {
    PageOutOfRange,
    UnreadablePage,
    TooComplex(&'static str),
    BlockNotFound,
    BlockChanged,
    NotEditable(EditRefusal),
    TextTooLong,
    Overflow { overflow_lines: usize, overflow_chars: usize },
    UnsupportedText(&'static str),
    InvalidCharRange,
    FontSubsetFailed,
    RewriteFailed(String),
}

impl std::fmt::Display for TextEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PageOutOfRange => f.write_str("That page number isn't in this document."),
            Self::UnreadablePage => f.write_str("This page's content stream couldn't be read."),
            Self::TooComplex(reason) => write!(f, "This page is too complex for safe in-place text editing ({reason})."),
            Self::BlockNotFound => f.write_str("That text block wasn't found on this page."),
            Self::BlockChanged => f.write_str("That text block changed since it was inspected."),
            Self::NotEditable(reason) => f.write_str(reason.message()),
            Self::TextTooLong => f.write_str("Replacement text exceeds the 64 KiB per-block limit."),
            Self::Overflow {
                overflow_lines,
                overflow_chars,
            } => write!(
                f,
                "Text overflows this block by {overflow_lines} line(s) ({overflow_chars} characters). Shorten the text so it fits."
            ),
            Self::UnsupportedText(reason) => write!(f, "This replacement text can't be shaped safely yet ({reason})."),
            Self::InvalidCharRange => f.write_str("Character range is out of bounds for this text block."),
            Self::FontSubsetFailed => f.write_str("Couldn't build the embedded fallback font subset."),
            Self::RewriteFailed(msg) => write!(f, "Couldn't rewrite the page content stream: {msg}"),
        }
    }
}

impl std::error::Error for TextEditError {}

/// Computes the deterministic block ID (`blk-<16hex>`) and 8-byte verification hash from the page box,
/// rounded block bounds, operator span anchor, and original extracted text.
#[must_use]
pub(crate) fn block_id_and_hash(page_box: PdfRect, bbox: PdfRect, op_spans: &[OpSpan], original_text: &str) -> (String, [u8; 8]) {
    let mut hasher = Sha256::new();
    for val in [page_box.x0, page_box.y0, page_box.x1, page_box.y1, bbox.x0, bbox.y0, bbox.x1, bbox.y1] {
        // Quantize to 0.1 pt to keep IDs stable across benign floating-point formatting differences.
        let q = (val * 10.0).round() as i64;
        hasher.update(q.to_le_bytes());
    }
    hasher.update((op_spans.len() as u64).to_le_bytes());
    for span in op_spans {
        hasher.update((span.stream_index as u64).to_le_bytes());
        hasher.update((span.start_op as u64).to_le_bytes());
        hasher.update((span.end_op as u64).to_le_bytes());
    }
    hasher.update((original_text.len() as u64).to_le_bytes());
    hasher.update(original_text.as_bytes());
    let digest = hasher.finalize();
    let mut id_bytes = [0u8; 8];
    id_bytes.copy_from_slice(&digest[..8]);
    let mut hash_bytes = [0u8; 8];
    hash_bytes.copy_from_slice(&digest[8..16]);
    let mut hex = String::with_capacity(20);
    hex.push_str("blk-");
    for b in id_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    (hex, hash_bytes)
}

/// Formats an 8-byte original hash as 16 lowercase hex characters (for journals and CLI responses).
#[must_use]
pub fn format_hash_hex(hash: [u8; 8]) -> String {
    let mut out = String::with_capacity(16);
    for b in hash {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Parses a 16-hex-char string back into an 8-byte hash.
#[must_use]
pub fn parse_hash_hex(s: &str) -> Option<[u8; 8]> {
    if s.len() != 16 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 8];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
