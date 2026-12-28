//! PDF font inspection (Standard 14, Simple Type1/TrueType, Type0/CID + `/ToUnicode`), glyph width
//! computation, lossless reverse encoding, and bundled Public Domain TrueType fallback font subsetting
//! (`Tuffy.ttf` + `ttf-parser` + `subsetter`).

use super::model::{
    MAX_CMAP_BYTES, MAX_CMAP_ENTRIES, MAX_FONTS_PER_PAGE, MAX_RESOURCE_NAME_BYTES, MAX_TOTAL_CMAP_BYTES, MAX_TOTAL_CMAP_ENTRIES, TextEditError,
};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use lopdf::{Dictionary, IndexedReader, Object, ObjectId, Stream};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::sync::OnceLock;

/// Bundled public-domain proportional TrueType fallback font (`Tuffy.ttf`, 168 KiB, read-only static slice).
const FALLBACK_TTF: &[u8] = include_bytes!("../../assets/fonts/Tuffy.ttf");

/// Read-only bytes of the bundled public-domain fallback TrueType font (`Tuffy.ttf`).
#[must_use]
pub fn bundled_fallback_ttf() -> &'static [u8] {
    FALLBACK_TTF
}

/// Cached parsed metrics of the bundled fallback font (allocated lazily on first fallback use).
struct FallbackFont {
    units_per_em: f32,
    ascent: i16,
    descent: i16,
    bbox: [i16; 4],
    cap_height: i16,
}

static FALLBACK_METRICS: OnceLock<FallbackFont> = OnceLock::new();

fn fallback_metrics() -> &'static FallbackFont {
    FALLBACK_METRICS.get_or_init(|| {
        let face = ttf_parser::Face::parse(FALLBACK_TTF, 0).expect("bundled Tuffy.ttf is valid");
        let bb = face.global_bounding_box();
        FallbackFont {
            units_per_em: f32::from(face.units_per_em()).max(1.0),
            ascent: face.ascender(),
            descent: face.descender(),
            bbox: [bb.x_min, bb.y_min, bb.x_max, bb.y_max],
            cap_height: face.capital_height().unwrap_or(face.ascender()),
        }
    })
}

/// Returns the advance width in 1000-unit PDF glyph space for `ch` in the bundled fallback font,
/// or `None` if the fallback font has no glyph for `ch`.
#[must_use]
pub(crate) fn fallback_char_width_1000(ch: char) -> Option<f32> {
    let face = ttf_parser::Face::parse(FALLBACK_TTF, 0).ok()?;
    let gid = face.glyph_index(ch)?;
    let adv = face.glyph_hor_advance(gid)?;
    let upem = fallback_metrics().units_per_em;
    Some((f32::from(adv) * 1000.0) / upem)
}

/// Returns `(ascent_1000, descent_1000)` above and below the baseline from the actual glyph outline of `ch`
/// in the bundled fallback font (falling back to font ascender/descender for empty/space glyphs).
#[must_use]
pub(crate) fn fallback_char_vertical_extents_1000(ch: char) -> Option<(f32, f32)> {
    let face = ttf_parser::Face::parse(FALLBACK_TTF, 0).ok()?;
    let gid = face.glyph_index(ch)?;
    let metrics = fallback_metrics();
    let scale = 1000.0 / metrics.units_per_em;
    if let Some(bb) = face.glyph_bounding_box(gid) {
        let asc = f32::from(bb.y_max.max(0)) * scale;
        let desc = f32::from((-bb.y_min).max(0)) * scale;
        Some((asc, desc))
    } else {
        let asc = f32::from(metrics.ascent.max(0)) * scale;
        let desc = f32::from((-metrics.descent).max(0)) * scale;
        Some((asc, desc))
    }
}

/// Prepared TrueType subset for embedding as a PDF Type0/CIDFontType2 font with `/ToUnicode`.
#[derive(Clone, Debug)]
pub(crate) struct FallbackFontSubset {
    /// Mapping from Unicode char to its 2-byte remapped CID/GID (`u16`).
    pub(crate) char_to_cid: HashMap<char, u16>,
    /// Uncompressed TrueType subset byte length (PDF `/Length1`).
    pub(crate) font_file2_raw_len: usize,
    /// Compressed TrueType subset bytes (`/FontFile2` stream body, FlateDecode).
    pub(crate) font_file2_flate: Vec<u8>,
    /// Uncompressed `/ToUnicode` CMap stream bytes.
    pub(crate) to_unicode_cmap: Vec<u8>,
    /// `/W` array entries `(cid, width_1000)` sorted by CID.
    pub(crate) widths: Vec<(u16, i64)>,
    /// Base font name (e.g. `"RECTOA+Tuffy"`).
    pub(crate) base_font: String,
    pub(crate) ascent: i64,
    pub(crate) descent: i64,
    pub(crate) cap_height: i64,
    pub(crate) bbox: [i64; 4],
}

impl FallbackFontSubset {
    /// Builds a minimal subset of `Tuffy.ttf` containing only the characters in `chars` (plus `.notdef`).
    pub(crate) fn build(chars: &HashSet<char>, tag_seed: u32) -> Result<Self, TextEditError> {
        let face = ttf_parser::Face::parse(FALLBACK_TTF, 0).map_err(|_| TextEditError::FontSubsetFailed)?;
        let metrics = fallback_metrics();
        let scale = 1000.0 / metrics.units_per_em;

        let mut sorted_chars: Vec<char> = chars.iter().copied().collect();
        sorted_chars.sort_unstable();

        let mut remapper = subsetter::GlyphRemapper::new();
        remapper.remap(0); // `.notdef`
        let mut char_to_orig_gid: Vec<(char, u16)> = Vec::with_capacity(sorted_chars.len());
        for ch in sorted_chars {
            let gid = face.glyph_index(ch).ok_or(TextEditError::FontSubsetFailed)?.0;
            remapper.remap(gid);
            char_to_orig_gid.push((ch, gid));
        }

        let subset_bytes = subsetter::subset(FALLBACK_TTF, 0, &remapper).map_err(|_| TextEditError::FontSubsetFailed)?;
        let font_file2_raw_len = subset_bytes.len();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&subset_bytes).map_err(|_| TextEditError::FontSubsetFailed)?;
        let font_file2_flate = encoder.finish().map_err(|_| TextEditError::FontSubsetFailed)?;

        let mut char_to_cid = HashMap::with_capacity(char_to_orig_gid.len());
        let mut cid_to_char: BTreeMap<u16, char> = BTreeMap::new();
        let mut cid_widths: BTreeMap<u16, i64> = BTreeMap::new();
        let mut sub_xmin = i16::MAX;
        let mut sub_ymin = i16::MAX;
        let mut sub_xmax = i16::MIN;
        let mut sub_ymax = i16::MIN;
        let mut has_glyph_bb = false;
        for (ch, orig_gid) in char_to_orig_gid {
            let new_gid = remapper.get(orig_gid).ok_or(TextEditError::FontSubsetFailed)?;
            char_to_cid.insert(ch, new_gid);
            cid_to_char.entry(new_gid).or_insert(ch);
            let gid = ttf_parser::GlyphId(orig_gid);
            let adv = face.glyph_hor_advance(gid).unwrap_or(500);
            cid_widths.insert(new_gid, (f32::from(adv) * scale).round() as i64);
            if let Some(bb) = face.glyph_bounding_box(gid) {
                sub_xmin = sub_xmin.min(bb.x_min);
                sub_ymin = sub_ymin.min(bb.y_min);
                sub_xmax = sub_xmax.max(bb.x_max);
                sub_ymax = sub_ymax.max(bb.y_max);
                has_glyph_bb = true;
            }
        }

        let bbox_raw = if has_glyph_bb {
            [sub_xmin, sub_ymin, sub_xmax, sub_ymax]
        } else {
            metrics.bbox
        };
        let to_unicode_cmap = build_to_unicode_cmap(&cid_to_char);
        let tag = subset_tag(tag_seed);
        Ok(Self {
            char_to_cid,
            font_file2_raw_len,
            font_file2_flate,
            to_unicode_cmap,
            widths: cid_widths.into_iter().collect(),
            base_font: format!("{tag}+RectoTuffy"),
            ascent: (f32::from(metrics.ascent) * scale).round() as i64,
            descent: (f32::from(metrics.descent) * scale).round() as i64,
            cap_height: (f32::from(metrics.cap_height) * scale).round() as i64,
            bbox: [
                (f32::from(bbox_raw[0]) * scale).round() as i64,
                (f32::from(bbox_raw[1]) * scale).round() as i64,
                (f32::from(bbox_raw[2]) * scale).round() as i64,
                (f32::from(bbox_raw[3]) * scale).round() as i64,
            ],
        })
    }

    /// Encodes a fallback text string into 2-byte big-endian CID bytes for `Tj`/`TJ`.
    #[must_use]
    pub(crate) fn encode_bytes(&self, text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() * 2);
        for ch in text.chars() {
            let cid = self.char_to_cid.get(&ch).copied().unwrap_or(0);
            out.extend_from_slice(&cid.to_be_bytes());
        }
        out
    }

    /// Writes the Type0 + CIDFontType2 + FontDescriptor + FontFile2 + ToUnicode objects using `add_obj`,
    /// returning the top-level Type0 font `ObjectId`.
    pub(crate) fn write_objects<E>(&self, mut add_obj: impl FnMut(Object) -> Result<ObjectId, E>) -> Result<ObjectId, E> {
        let mut font_stream_dict = Dictionary::new();
        font_stream_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        font_stream_dict.set("Length1", Object::Integer(self.font_file2_raw_len as i64));
        let font_file2_id = add_obj(Object::Stream(Stream::new(font_stream_dict, self.font_file2_flate.clone())))?;

        let mut descriptor = Dictionary::new();
        descriptor.set("Type", Object::Name(b"FontDescriptor".to_vec()));
        descriptor.set("FontName", Object::Name(self.base_font.as_bytes().to_vec()));
        descriptor.set("Flags", Object::Integer(32)); // Nonsymbolic
        descriptor.set("FontBBox", Object::Array(self.bbox.iter().map(|&v| Object::Integer(v)).collect()));
        descriptor.set("ItalicAngle", Object::Integer(0));
        descriptor.set("Ascent", Object::Integer(self.ascent));
        descriptor.set("Descent", Object::Integer(self.descent));
        descriptor.set("CapHeight", Object::Integer(self.cap_height));
        descriptor.set("StemV", Object::Integer(80));
        descriptor.set("FontFile2", Object::Reference(font_file2_id));
        let descriptor_id = add_obj(Object::Dictionary(descriptor))?;

        let mut w_array: Vec<Object> = Vec::with_capacity(self.widths.len() * 2);
        for &(cid, width) in &self.widths {
            w_array.push(Object::Integer(i64::from(cid)));
            w_array.push(Object::Array(vec![Object::Integer(width)]));
        }
        let mut sys_info = Dictionary::new();
        sys_info.set("Registry", Object::string_literal("Adobe"));
        sys_info.set("Ordering", Object::string_literal("Identity"));
        sys_info.set("Supplement", Object::Integer(0));

        let mut cid_font = Dictionary::new();
        cid_font.set("Type", Object::Name(b"Font".to_vec()));
        cid_font.set("Subtype", Object::Name(b"CIDFontType2".to_vec()));
        cid_font.set("BaseFont", Object::Name(self.base_font.as_bytes().to_vec()));
        cid_font.set("CIDSystemInfo", Object::Dictionary(sys_info));
        cid_font.set("FontDescriptor", Object::Reference(descriptor_id));
        cid_font.set("DW", Object::Integer(500));
        cid_font.set("W", Object::Array(w_array));
        cid_font.set("CIDToGIDMap", Object::Name(b"Identity".to_vec()));
        let cid_font_id = add_obj(Object::Dictionary(cid_font))?;

        let mut cmap_enc = ZlibEncoder::new(Vec::new(), Compression::default());
        let cmap_stream = if cmap_enc.write_all(&self.to_unicode_cmap).is_ok() {
            if let Ok(flated) = cmap_enc.finish() {
                let mut d = Dictionary::new();
                d.set("Filter", Object::Name(b"FlateDecode".to_vec()));
                Stream::new(d, flated)
            } else {
                Stream::new(Dictionary::new(), self.to_unicode_cmap.clone())
            }
        } else {
            Stream::new(Dictionary::new(), self.to_unicode_cmap.clone())
        };
        let to_unicode_id = add_obj(Object::Stream(cmap_stream))?;

        let mut type0 = Dictionary::new();
        type0.set("Type", Object::Name(b"Font".to_vec()));
        type0.set("Subtype", Object::Name(b"Type0".to_vec()));
        type0.set("BaseFont", Object::Name(self.base_font.as_bytes().to_vec()));
        type0.set("Encoding", Object::Name(b"Identity-H".to_vec()));
        type0.set("DescendantFonts", Object::Array(vec![Object::Reference(cid_font_id)]));
        type0.set("ToUnicode", Object::Reference(to_unicode_id));
        add_obj(Object::Dictionary(type0))
    }
}

fn subset_tag(mut seed: u32) -> String {
    let mut tag = String::with_capacity(6);
    for _ in 0..6 {
        let ch = (b'A' + (seed % 26) as u8) as char;
        tag.push(ch);
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    }
    tag
}

fn build_to_unicode_cmap(cid_to_char: &BTreeMap<u16, char>) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n\
         /CMapType 2 def\n\
         1 begincodespacerange\n\
         <0000> <FFFF>\n\
         endcodespacerange\n",
    );
    let entries: Vec<(u16, char)> = cid_to_char.iter().map(|(&k, &v)| (k, v)).collect();
    for chunk in entries.chunks(100) {
        let _ = writeln!(&mut s, "{} beginbfchar", chunk.len());
        for &(cid, ch) in chunk {
            let mut utf16 = [0u16; 2];
            let encoded = ch.encode_utf16(&mut utf16);
            let _ = write!(&mut s, "<{cid:04X}> <");
            for u in encoded {
                let _ = write!(&mut s, "{u:04X}");
            }
            s.push_str(">\n");
        }
        s.push_str("endbfchar\n");
    }
    s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    s.into_bytes()
}

/// Inspected PDF font entry on a page, supporting decoding, width measurement, and reverse encoding.
#[derive(Clone, Debug)]
pub(crate) struct PdfFontInfo {
    pub(crate) is_cid_2byte: bool,
    pub(crate) is_vertical: bool,
    pub(crate) has_reliable_encoding: bool,
    pub(crate) default_width: f32,
    pub(crate) widths: HashMap<u16, f32>,
    /// Forward map from PDF code (1-byte or 2-byte) to Unicode string.
    pub(crate) code_to_unicode: HashMap<u16, String>,
    /// Reverse map from single Unicode `char` to PDF code (only populated for verified encodable glyphs).
    pub(crate) char_to_code: HashMap<char, u16>,
    /// Standard 14 font base name if recognized (used for exact widths & lossless ASCII/WinAnsi encoding).
    pub(crate) is_standard_14: bool,
    /// Raw `/BaseFont` name (subset prefix stripped if present) for Standard 14 font identification.
    pub(crate) base_font: String,
    /// True when this font is a verified RectoPDF Tuffy fallback subset (`/RectoF*` + `<TAG>+RectoTuffy` Type0
    /// whose embedded `/FontFile2` outlines and `/ToUnicode` mapping match bundled `Tuffy.ttf` glyph-for-glyph).
    pub(crate) is_recto_fallback: bool,
    /// Conservative glyph ascent above baseline in 1000-unit glyph space (from `/FontDescriptor` or default 850).
    pub(crate) ascent_1000: f32,
    /// Conservative glyph descent below baseline in 1000-unit glyph space (positive magnitude; default 250).
    pub(crate) descent_1000: f32,
    /// True when an explicit `/FontDescriptor` or its vertical metrics could not be resolved or exceeded finite bounds.
    pub(crate) metrics_broken: bool,
}

impl PdfFontInfo {
    /// Decodes a PDF string operand into `(unicode_text, total_advance_1000, unmapped_count)`.
    #[must_use]
    pub(crate) fn decode_string(&self, bytes: &[u8]) -> (String, f32, usize) {
        let mut out = String::new();
        let mut advance = 0.0f32;
        let mut unmapped = 0usize;
        if self.is_cid_2byte {
            for chunk in bytes.as_chunks::<2>().0 {
                let code = u16::from_be_bytes([chunk[0], chunk[1]]);
                advance += self.widths.get(&code).copied().unwrap_or(self.default_width);
                if let Some(u) = self.code_to_unicode.get(&code) {
                    out.push_str(u);
                } else {
                    unmapped += 1;
                }
            }
            if !bytes.len().is_multiple_of(2) {
                unmapped += 1;
            }
        } else {
            for &b in bytes {
                let code = u16::from(b);
                advance += self.widths.get(&code).copied().unwrap_or(self.default_width);
                if let Some(u) = self.code_to_unicode.get(&code) {
                    out.push_str(u);
                } else {
                    // Never fall back to raw ASCII when a byte is unmapped or removed by `/Differences` (B10).
                    unmapped += 1;
                }
            }
        }
        (out, advance, unmapped)
    }

    /// Tries to encode `ch` into the original PDF font, returning `(bytes, width_1000)` if lossless.
    #[must_use]
    pub(crate) fn encode_char(&self, ch: char) -> Option<([u8; 2], usize, f32)> {
        if self.is_vertical || !self.has_reliable_encoding {
            return None;
        }
        let code = self.char_to_code.get(&ch).copied()?;
        let width = self.widths.get(&code).copied().unwrap_or(self.default_width);
        if self.is_cid_2byte {
            Some((code.to_be_bytes(), 2, width))
        } else {
            let byte = u8::try_from(code).ok()?;
            Some(([byte, 0], 1, width))
        }
    }
}

/// Collection of inspected font resources on a single PDF page.
#[derive(Clone, Debug, Default)]
pub(crate) struct PageFonts {
    pub(crate) fonts: HashMap<Vec<u8>, PdfFontInfo>,
    /// All `/Font` resource keys on the page (up to `MAX_ALL_FONT_KEYS`), so newly allocated fallback names
    /// never collide with uninspected fonts beyond `MAX_FONTS_PER_PAGE`.
    pub(super) all_font_names: HashSet<Vec<u8>>,
    /// Exact total entry count of the page's `/Font` dictionary (including entries with oversized names).
    pub(super) font_dict_len: usize,
    pub(super) font_dict_truncated: bool,
}

const MAX_ALL_FONT_KEYS: usize = 4_096;
/// Cumulative CID `/W` and simple `/Widths` entries allowed across ALL fonts on one page (B4).
const MAX_TOTAL_WIDTH_ENTRIES: usize = 65_536;

impl PageFonts {
    /// Inspects all `/Font` resources on `page_dict` (falling back to inherited page-tree `/Resources`),
    /// strictly bounded by [`MAX_FONTS_PER_PAGE`], [`MAX_TOTAL_CMAP_BYTES`], [`MAX_TOTAL_CMAP_ENTRIES`],
    /// and [`MAX_TOTAL_WIDTH_ENTRIES`].
    pub(crate) fn load(reader: &IndexedReader, page_dict: &Dictionary) -> Self {
        let mut out = Self::default();
        let Some(resources) = resolve_resources(reader, page_dict) else {
            return out;
        };
        let Some(font_dict) = resources.get(b"Font").ok().and_then(|o| resolve_dict(reader, o)) else {
            return out;
        };
        out.font_dict_len = font_dict.len();
        if font_dict.len() > MAX_ALL_FONT_KEYS {
            out.font_dict_truncated = true;
        }
        let mut total_cmap_bytes = 0usize;
        let mut total_cmap_entries = 0usize;
        let mut total_width_entries = 0usize;
        for (idx, (name, val)) in font_dict.iter().take(MAX_ALL_FONT_KEYS).enumerate() {
            if name.len() <= MAX_RESOURCE_NAME_BYTES {
                out.all_font_names.insert(name.clone());
            }
            if idx < MAX_FONTS_PER_PAGE
                && name.len() <= MAX_RESOURCE_NAME_BYTES
                && let Some(fd) = resolve_dict(reader, val)
            {
                let info = inspect_font_dict(reader, name, &fd, &mut total_cmap_bytes, &mut total_cmap_entries, &mut total_width_entries);
                out.fonts.insert(name.clone(), info);
            }
        }
        out
    }
}

pub(crate) fn resolve_resources(reader: &IndexedReader, page_dict: &Dictionary) -> Option<Dictionary> {
    if let Ok(res) = page_dict.get(b"Resources")
        && let Some(d) = resolve_dict(reader, res)
    {
        return Some(d);
    }
    // Walk `/Parent` up to 32 levels for inherited `/Resources`.
    let mut cur = page_dict.clone();
    for _ in 0..32 {
        let Ok(Object::Reference(parent_id)) = cur.get(b"Parent") else {
            break;
        };
        let Ok(Object::Dictionary(parent)) = reader.resolve_object(*parent_id) else {
            break;
        };
        if let Ok(res) = parent.get(b"Resources")
            && let Some(d) = resolve_dict(reader, res)
        {
            return Some(d);
        }
        cur = parent;
    }
    None
}

/// Extracts bounded (≤ 512 KiB) decompressed `/FontFile2` or `/FontFile3` bytes for a font on `page_dict`
/// when present and valid TrueType/OpenType (`ttf_parser::Face::parse` header check only; no outline traversal).
pub(crate) fn extract_embedded_font_bytes(reader: &IndexedReader, page_dict: &Dictionary, font_name: &[u8]) -> Option<Vec<u8>> {
    const MAX_EMBEDDED_FONT_BYTES: usize = 512 * 1024;
    let resources = resolve_resources(reader, page_dict)?;
    let font_dict = resources.get(b"Font").ok().and_then(|o| resolve_dict(reader, o))?;
    let fd = font_dict.get(font_name).ok().and_then(|o| resolve_dict(reader, o))?;
    let subtype = fd.get(b"Subtype").ok().and_then(|o| o.as_name().ok()).unwrap_or(b"");
    let desc = if subtype == b"Type0" {
        let df_obj = fd.get(b"DescendantFonts").ok()?;
        let first = match df_obj {
            Object::Array(a) => a.first().cloned()?,
            Object::Reference(id) => match reader.resolve_object(*id).ok()? {
                Object::Array(a) => a.first().cloned()?,
                _ => return None,
            },
            _ => return None,
        };
        let cid = resolve_dict(reader, &first)?;
        cid.get(b"FontDescriptor").ok().and_then(|o| resolve_dict(reader, o))?
    } else {
        fd.get(b"FontDescriptor").ok().and_then(|o| resolve_dict(reader, o))?
    };
    let stream_obj = desc.get(b"FontFile2").ok().or_else(|| desc.get(b"FontFile3").ok())?;
    let stream = resolve_stream(reader, stream_obj)?;
    let bytes = decompress_bounded(&stream, MAX_EMBEDDED_FONT_BYTES)?;
    if bytes.len() > MAX_EMBEDDED_FONT_BYTES {
        return None;
    }
    // Header-only validation so hostile streams never reach CoreGraphics CGFont.
    let _ = ttf_parser::Face::parse(&bytes, 0).ok()?;
    Some(bytes)
}

/// Canonical PostScript name for Standard 14 Latin fonts (returns `None` for non-Base14 fonts).
#[must_use]
pub(crate) fn standard_14_postscript_name(base_font: &str) -> Option<&'static str> {
    let stripped = base_font.split_once('+').map_or(base_font, |(_, rest)| rest);
    match stripped {
        "Helvetica" | "Arial" | "ArialMT" => Some("Helvetica"),
        "Helvetica-Bold" | "Arial-BoldMT" => Some("Helvetica-Bold"),
        "Helvetica-Oblique" | "Arial-ItalicMT" => Some("Helvetica-Oblique"),
        "Helvetica-BoldOblique" | "Arial-BoldItalicMT" => Some("Helvetica-BoldOblique"),
        "Times-Roman" | "TimesNewRoman" | "TimesNewRomanPSMT" => Some("Times-Roman"),
        "Times-Bold" | "TimesNewRomanPS-BoldMT" => Some("Times-Bold"),
        "Times-Italic" | "TimesNewRomanPS-ItalicMT" => Some("Times-Italic"),
        "Times-BoldItalic" | "TimesNewRomanPS-BoldItalicMT" => Some("Times-BoldItalic"),
        "Courier" | "CourierNew" | "CourierNewPSMT" => Some("Courier"),
        "Courier-Bold" | "CourierNewPS-BoldMT" => Some("Courier-Bold"),
        "Courier-Oblique" | "CourierNewPS-ItalicMT" => Some("Courier-Oblique"),
        "Courier-BoldOblique" | "CourierNewPS-BoldItalicMT" => Some("Courier-BoldOblique"),
        _ => None,
    }
}

pub(crate) fn resolve_dict(reader: &IndexedReader, obj: &Object) -> Option<Dictionary> {
    match obj {
        Object::Dictionary(d) => Some(d.clone()),
        Object::Reference(id) => match reader.resolve_object(*id).ok()? {
            Object::Dictionary(d) => Some(d),
            _ => None,
        },
        _ => None,
    }
}

fn resolve_stream(reader: &IndexedReader, obj: &Object) -> Option<Stream> {
    match obj {
        Object::Stream(s) => Some(s.clone()),
        Object::Reference(id) => match reader.resolve_object(*id).ok()? {
            Object::Stream(s) => Some(s),
            _ => None,
        },
        _ => None,
    }
}

fn resolve_f32(reader: &IndexedReader, obj: &Object) -> Option<f32> {
    match obj {
        Object::Reference(id) => obj_as_f32(&reader.resolve_object(*id).ok()?),
        _ => obj_as_f32(obj),
    }
}

/// Extracts `(ascent_1000, descent_1000, metrics_broken, cid_desc)` from `/FontDescriptor` (resolving
/// indirect numbers and `/FontBBox` arrays without truncating large finite metrics; sets `metrics_broken = true`
/// whenever an explicit `/FontDescriptor` or metric entry cannot be resolved or is non-finite). For Type0 fonts,
/// ALWAYS resolves the descendant CIDFont's `/FontDescriptor` even if the parent dictionary also carries one so
/// a parent descriptor can never shadow a dangling or taller descendant descriptor (Round 11 Blocking #1).
fn extract_vertical_metrics(
    reader: &IndexedReader,
    fd: &Dictionary,
    is_cid_2byte: bool,
    direct_desc: Option<&Dictionary>,
) -> (f32, f32, bool, Option<Dictionary>) {
    let mut broken = fd.has(b"FontDescriptor") && direct_desc.is_none();
    let descendant_desc = if is_cid_2byte {
        if let Ok(df_obj) = fd.get(b"DescendantFonts") {
            let first = match df_obj {
                Object::Array(a) => a.first().cloned(),
                Object::Reference(id) => match reader.resolve_object(*id).ok() {
                    Some(Object::Array(a)) => a.first().cloned(),
                    _ => None,
                },
                _ => None,
            };
            if let Some(cid) = first.and_then(|f| resolve_dict(reader, &f)) {
                let d = cid.get(b"FontDescriptor").ok().and_then(|o| resolve_dict(reader, o));
                if cid.has(b"FontDescriptor") && d.is_none() {
                    broken = true;
                }
                d
            } else {
                broken = true;
                None
            }
        } else {
            broken = true;
            None
        }
    } else {
        None
    };

    let mut ascent = 850.0f32;
    let mut descent = 250.0f32;
    let mut inspect_desc = |d: &Dictionary| {
        if let Ok(a_obj) = d.get(b"Ascent") {
            match resolve_f32(reader, a_obj).filter(|v| v.is_finite()) {
                Some(a) if a > 0.0 => {
                    ascent = ascent.max(a);
                    if a > 100_000.0 {
                        broken = true;
                    }
                }
                Some(_) => {}
                None => broken = true,
            }
        }
        if let Ok(d_obj) = d.get(b"Descent") {
            match resolve_f32(reader, d_obj).filter(|v| v.is_finite()) {
                Some(dn) => {
                    let mag = (-dn).max(0.0);
                    descent = descent.max(mag);
                    if mag > 100_000.0 {
                        broken = true;
                    }
                }
                None => broken = true,
            }
        }
        if let Ok(bb_obj) = d.get(b"FontBBox") {
            let bbox = match bb_obj {
                Object::Array(a) => Some(a.clone()),
                Object::Reference(id) => match reader.resolve_object(*id).ok() {
                    Some(Object::Array(a)) => Some(a),
                    _ => None,
                },
                _ => None,
            };
            if let Some(arr) = bbox.filter(|a| a.len() == 4) {
                match (
                    resolve_f32(reader, &arr[1]).filter(|v| v.is_finite()),
                    resolve_f32(reader, &arr[3]).filter(|v| v.is_finite()),
                ) {
                    (Some(y1), Some(y2)) => {
                        let ymin = y1.min(y2);
                        let ymax = y1.max(y2);
                        let d_mag = (-ymin).max(0.0);
                        let a_mag = ymax.max(0.0);
                        descent = descent.max(d_mag);
                        ascent = ascent.max(a_mag);
                        if d_mag > 100_000.0 || a_mag > 100_000.0 {
                            broken = true;
                        }
                    }
                    _ => broken = true,
                }
            } else {
                broken = true;
            }
        }
    };
    if let Some(d) = direct_desc {
        inspect_desc(d);
    }
    if let Some(d) = descendant_desc.as_ref() {
        inspect_desc(d);
    }
    (ascent, descent, broken, descendant_desc)
}

/// Verifies that a candidate RectoPDF fallback font embeds the exact byte-for-byte canonical TrueType subset
/// deterministically regenerated from bundled `Tuffy.ttf` for its `/ToUnicode` character set, with matching
/// `/CIDToGIDMap /Identity`, CID assignments, and `/W` widths. Never parses untrusted TrueType outlines
/// (avoiding composite-glyph expansion completely — Round 12 Blocking #1).
fn verify_recto_fallback_subset(reader: &IndexedReader, fd: &Dictionary, desc: Option<&Dictionary>, info: &PdfFontInfo) -> bool {
    const MAX_FALLBACK_GLYPHS: usize = 2_048;
    let cid_identity = fd
        .get(b"DescendantFonts")
        .ok()
        .and_then(|o| match o {
            Object::Array(a) => a.first().cloned(),
            Object::Reference(id) => match reader.resolve_object(*id).ok()? {
                Object::Array(a) => a.first().cloned(),
                _ => None,
            },
            _ => None,
        })
        .and_then(|first| resolve_dict(reader, &first))
        .and_then(|cid| cid.get(b"CIDToGIDMap").ok().and_then(|o| o.as_name().ok()).map(|n| n == b"Identity"))
        .unwrap_or(false);
    if !cid_identity || info.code_to_unicode.is_empty() || info.code_to_unicode.len() > MAX_FALLBACK_GLYPHS {
        return false;
    }
    let mut sorted_chars: Vec<char> = Vec::with_capacity(info.code_to_unicode.len());
    for unicode in info.code_to_unicode.values() {
        let mut chars = unicode.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return false;
        };
        sorted_chars.push(ch);
    }
    sorted_chars.sort_unstable();
    sorted_chars.dedup();
    if sorted_chars.len() != info.code_to_unicode.len() {
        return false;
    }

    let Ok(tuffy_face) = ttf_parser::Face::parse(FALLBACK_TTF, 0) else {
        return false;
    };
    let scale = 1000.0 / f32::from(tuffy_face.units_per_em()).max(1.0);
    let mut remapper = subsetter::GlyphRemapper::new();
    remapper.remap(0);
    let mut char_to_orig_gid: Vec<(char, u16)> = Vec::with_capacity(sorted_chars.len());
    for &ch in &sorted_chars {
        let Some(gid) = tuffy_face.glyph_index(ch) else {
            return false;
        };
        remapper.remap(gid.0);
        char_to_orig_gid.push((ch, gid.0));
    }
    for (ch, orig_gid) in char_to_orig_gid {
        let Some(new_gid) = remapper.get(orig_gid) else {
            return false;
        };
        if info.code_to_unicode.get(&new_gid).map(String::as_str) != Some(ch.encode_utf8(&mut [0u8; 4])) {
            return false;
        }
        let adv = tuffy_face.glyph_hor_advance(ttf_parser::GlyphId(orig_gid)).unwrap_or(500);
        let expected_w = ((f32::from(adv) * scale).round() as i64) as f32;
        let Some(&actual_w) = info.widths.get(&new_gid) else {
            return false;
        };
        if actual_w != expected_w {
            return false;
        }
    }

    let Ok(expected_subset) = subsetter::subset(FALLBACK_TTF, 0, &remapper) else {
        return false;
    };
    let Some(desc) = desc else { return false };
    let Ok(ff2_obj) = desc.get(b"FontFile2") else { return false };
    let Some(ff2_stream) = resolve_stream(reader, ff2_obj) else { return false };
    let Some(ff2_bytes) = decompress_bounded(&ff2_stream, expected_subset.len()) else {
        return false;
    };
    ff2_bytes == expected_subset
}

fn inspect_font_dict(
    reader: &IndexedReader,
    resource_name: &[u8],
    fd: &Dictionary,
    total_cmap_bytes: &mut usize,
    total_cmap_entries: &mut usize,
    total_width_entries: &mut usize,
) -> PdfFontInfo {
    let subtype = fd.get(b"Subtype").ok().and_then(|o| o.as_name().ok()).unwrap_or(b"");
    let base_font = fd.get(b"BaseFont").ok().and_then(|o| o.as_name().ok()).unwrap_or(b"");
    let encoding_name = fd.get(b"Encoding").ok().and_then(|o| o.as_name().ok());
    let is_cid_2byte = subtype == b"Type0";
    // For Type0 fonts, accept ONLY `/Encoding /Identity-H` (2-byte big-endian horizontal CIDs); refuse vertical
    // encodings (`-V`, `Identity-V`) and variable-length / CJK / custom CMap encodings as unsupported.
    let is_vertical = if is_cid_2byte {
        encoding_name != Some(b"Identity-H")
    } else {
        encoding_name.is_some_and(|e| e.ends_with(b"-V") || e == b"Identity-V")
    };
    let is_symbolic_base = matches!(base_font, b"Symbol" | b"ZapfDingbats");
    let font_desc = fd.get(b"FontDescriptor").ok().and_then(|o| resolve_dict(reader, o));
    let is_symbolic_flag = font_desc
        .as_ref()
        .and_then(|desc| desc.get(b"Flags").ok().and_then(|f| f.as_i64().ok()))
        .is_some_and(|flags| (flags & 4) != 0);
    let (ascent_1000, descent_1000, metrics_broken, cid_desc) = extract_vertical_metrics(reader, fd, is_cid_2byte, font_desc.as_ref());
    let is_standard_14 = !is_cid_2byte && !is_symbolic_base && is_standard_14_latin_name(base_font);

    let mut info = PdfFontInfo {
        is_cid_2byte,
        is_vertical,
        has_reliable_encoding: false,
        default_width: default_width_for_base(base_font),
        widths: HashMap::new(),
        code_to_unicode: HashMap::new(),
        char_to_code: HashMap::new(),
        is_standard_14,
        base_font: String::from_utf8_lossy(base_font).into_owned(),
        is_recto_fallback: false,
        ascent_1000,
        descent_1000,
        metrics_broken,
    };

    let mut widths_truncated = false;
    let mut encoding_broken = metrics_broken;
    if is_cid_2byte {
        if !is_vertical {
            widths_truncated = populate_type0_widths(reader, fd, total_width_entries, &mut info);
        }
    } else {
        let has_explicit_widths = populate_simple_widths(reader, fd, base_font, &mut info);
        if !is_symbolic_base && !is_symbolic_flag {
            encoding_broken |= !populate_simple_encoding(reader, fd, base_font, is_standard_14, has_explicit_widths, &mut info);
        } else if let Ok(enc_obj) = fd.get(b"Encoding") {
            // Symbolic simple fonts still fail closed if `/Encoding` or its `/Differences` cannot be resolved
            // (so a partial `/ToUnicode` cannot bypass an unresolved `/Differences` reference).
            let enc_ok = match enc_obj {
                Object::Name(_) => true,
                _ => match resolve_dict(reader, enc_obj) {
                    Some(enc_dict) => match enc_dict.get(b"Differences").ok() {
                        None => true,
                        Some(Object::Array(_)) => true,
                        Some(Object::Reference(id)) => matches!(reader.resolve_object(*id).ok(), Some(Object::Array(_))),
                        Some(_) => false,
                    },
                    None => false,
                },
            };
            encoding_broken |= !enc_ok;
        }
    }

    // `/ToUnicode` overrides or supplies Unicode mappings for both simple and Type0 fonts.
    let mut tounicode_ok = false;
    if let Ok(tu_obj) = fd.get(b"ToUnicode")
        && let Some(stream) = resolve_stream(reader, tu_obj)
        && let Some(cmap) = parse_tounicode_stream(&stream, total_cmap_bytes, total_cmap_entries)
        && !cmap.is_empty()
    {
        for (code, unicode) in cmap {
            if !is_cid_2byte && code > 255 {
                continue;
            }
            info.code_to_unicode.insert(code, unicode);
        }
        tounicode_ok = !info.code_to_unicode.is_empty();
    }

    // Rebuild unambiguous reverse map (`char_to_code`): exclude any character that maps from multiple codes
    // (lossy many-to-one `/ToUnicode` or `/Differences`), and require exact glyph width knowledge.
    let mut ambiguous: HashSet<char> = HashSet::new();
    for (&code, unicode) in &info.code_to_unicode {
        if !is_cid_2byte && code > 255 {
            continue;
        }
        let has_width = info.widths.contains_key(&code);
        if unicode.chars().count() == 1
            && let Some(ch) = unicode.chars().next()
            && has_width
        {
            if let Some(&prev) = info.char_to_code.get(&ch) {
                if prev != code {
                    ambiguous.insert(ch);
                }
            } else {
                info.char_to_code.insert(ch, code);
            }
        }
    }
    for ch in ambiguous {
        info.char_to_code.remove(&ch);
    }

    if is_cid_2byte {
        info.has_reliable_encoding =
            !info.is_vertical && !encoding_broken && !widths_truncated && tounicode_ok && !info.widths.is_empty() && !info.char_to_code.is_empty();
        if info.has_reliable_encoding && resource_name.starts_with(b"RectoF") && base_font.ends_with(b"+RectoTuffy") {
            info.is_recto_fallback = verify_recto_fallback_subset(reader, fd, cid_desc.as_ref(), &info);
        }
    } else {
        let has_metrics = info.is_standard_14 || !info.widths.is_empty();
        let has_mapping = if is_symbolic_base || is_symbolic_flag {
            tounicode_ok
        } else {
            info.has_reliable_encoding || tounicode_ok
        };
        info.has_reliable_encoding = !info.is_vertical && !encoding_broken && has_metrics && has_mapping && !info.char_to_code.is_empty();
    }

    info
}

fn populate_simple_widths(reader: &IndexedReader, fd: &Dictionary, base_font: &[u8], info: &mut PdfFontInfo) -> bool {
    if is_standard_14_latin_name(base_font) {
        for b in 32u8..=126 {
            info.widths.insert(u16::from(b), standard_14_width(base_font, b));
        }
        // Standard-14 fonts with plain `/Encoding /WinAnsiEncoding` also have exact Adobe Core 14 AFM widths
        // for all 46 WinAnsi high-byte glyphs (Astra M4 Round 3 #7).
        if matches!(fd.get(b"Encoding").ok(), Some(Object::Name(n)) if n.as_slice() == b"WinAnsiEncoding") {
            for &(code, _) in WIN_ANSI_HIGH {
                info.widths
                    .insert(u16::from(code), crate::text_edit::style_fonts::standard_14_high_width(base_font, code));
            }
        }
    }
    let first = fd.get(b"FirstChar").ok().and_then(|o| o.as_i64().ok()).unwrap_or(0);
    if !(0..=255).contains(&first) {
        return false;
    }
    let widths_obj = fd.get(b"Widths").ok().and_then(|o| match o {
        Object::Array(a) => Some(a.clone()),
        Object::Reference(id) => match reader.resolve_object(*id).ok()? {
            Object::Array(a) => Some(a),
            _ => None,
        },
        _ => None,
    });
    let mut had_explicit = false;
    if let Some(arr) = widths_obj {
        for (i, obj) in arr.iter().take(256).enumerate() {
            let code = first as usize + i;
            if code <= 255
                && let Some(w) = obj_as_f32(obj)
                && w.is_finite()
                && w >= 0.0
            {
                info.widths.insert(code as u16, w);
                had_explicit = true;
            }
        }
    }
    had_explicit
}

fn populate_simple_encoding(
    reader: &IndexedReader,
    fd: &Dictionary,
    base_font: &[u8],
    is_standard_14: bool,
    has_explicit_widths: bool,
    info: &mut PdfFontInfo,
) -> bool {
    // Per ISO 32000-1 §9.6.6.1, a Standard-14 Latin font with no `/Encoding` uses Adobe StandardEncoding
    // (NOT WinAnsiEncoding: 0x27 is `quoteright` U+2019, 0x60 is `quoteleft` U+2018, and 0x80..0xFF differ).
    let base_enc = match fd.get(b"Encoding").ok() {
        Some(Object::Name(n)) => Some(n.as_slice()),
        Some(obj) => resolve_dict(reader, obj).and_then(|d| match d.get(b"BaseEncoding").ok() {
            Some(Object::Name(n)) => Some(match n.as_slice() {
                b"WinAnsiEncoding" => b"WinAnsiEncoding".as_slice(),
                b"MacRomanEncoding" => b"MacRomanEncoding".as_slice(),
                b"StandardEncoding" => b"StandardEncoding".as_slice(),
                _ => b"",
            }),
            None => is_standard_14.then_some(b"StandardEncoding".as_slice()),
            _ => Some(b"".as_slice()),
        }),
        None => is_standard_14.then_some(b"StandardEncoding".as_slice()),
    };

    if let Some(enc) = base_enc {
        match enc {
            b"WinAnsiEncoding" => {
                for b in 0x20u8..=0x7Eu8 {
                    info.code_to_unicode.insert(u16::from(b), char::from(b).to_string());
                }
                for &(code, ch) in WIN_ANSI_HIGH {
                    info.code_to_unicode.insert(u16::from(code), ch.to_string());
                }
                info.has_reliable_encoding = true;
            }
            b"MacRomanEncoding" => {
                for b in 0x20u8..=0x7Eu8 {
                    info.code_to_unicode.insert(u16::from(b), char::from(b).to_string());
                }
                info.has_reliable_encoding = true;
            }
            b"StandardEncoding" => {
                for b in 0x20u8..=0x7Eu8 {
                    let ch = match b {
                        0x27 => '\u{2019}', // quoteright in Adobe StandardEncoding
                        0x60 => '\u{2018}', // quoteleft in Adobe StandardEncoding
                        _ => char::from(b),
                    };
                    info.code_to_unicode.insert(u16::from(b), ch.to_string());
                }
                info.has_reliable_encoding = true;
            }
            _ => {}
        }
    }

    // Apply `/Differences` overrides if present in an encoding dictionary (resolving indirect arrays; fail closed if unresolvable).
    if let Ok(enc_obj) = fd.get(b"Encoding")
        && let Some(enc_dict) = resolve_dict(reader, enc_obj)
        && let Ok(diff_obj) = enc_dict.get(b"Differences")
    {
        let resolved_diffs = match diff_obj {
            Object::Array(a) => Some(a.clone()),
            Object::Reference(id) => match reader.resolve_object(*id).ok() {
                Some(Object::Array(a)) => Some(a),
                _ => None,
            },
            _ => None,
        };
        let Some(diffs) = resolved_diffs else {
            // Fail closed (Round 5 SF5): clear unverified base mappings and signal broken encoding so a partial
            // `/ToUnicode` cannot restore `has_reliable_encoding`.
            info.code_to_unicode.clear();
            info.has_reliable_encoding = false;
            return false;
        };
        let mut cur_code: Option<u16> = None;
        for item in diffs.iter().take(512) {
            match item {
                Object::Integer(n) if (0..=255).contains(n) => cur_code = Some(*n as u16),
                Object::Name(glyph_name) => {
                    if let Some(code) = cur_code {
                        if let Some(ch) = glyph_name_to_char(glyph_name) {
                            info.code_to_unicode.insert(code, ch.to_string());
                            // When a Standard-14 font has no explicit `/Widths`, remap the overridden byte's
                            // width to the NEW glyph's AFM width (or remove it if non-ASCII so it isn't mismeasured).
                            if is_standard_14 && !has_explicit_widths {
                                if ch.is_ascii() && (32u8..=126).contains(&(ch as u8)) {
                                    info.widths.insert(code, standard_14_width(base_font, ch as u8));
                                } else {
                                    info.widths.remove(&code);
                                }
                            }
                        } else {
                            info.code_to_unicode.remove(&code);
                            if is_standard_14 && !has_explicit_widths {
                                info.widths.remove(&code);
                            }
                        }
                        cur_code = code.checked_add(1).filter(|&c| c <= 255);
                    }
                }
                _ => {}
            }
        }
        info.has_reliable_encoding = !info.code_to_unicode.is_empty();
    }
    true
}

/// Parses a Type0 descendant font's `/W` width array under the page-wide `MAX_TOTAL_WIDTH_ENTRIES` cap (B4).
/// Returns `true` if the table was truncated by the cap (so the caller refuses editing with this font).
fn populate_type0_widths(reader: &IndexedReader, fd: &Dictionary, total_width_entries: &mut usize, info: &mut PdfFontInfo) -> bool {
    let desc_arr = fd.get(b"DescendantFonts").ok().and_then(|o| match o {
        Object::Array(a) => Some(a.clone()),
        Object::Reference(id) => match reader.resolve_object(*id).ok()? {
            Object::Array(a) => Some(a),
            _ => None,
        },
        _ => None,
    });
    let Some(first_desc) = desc_arr.as_deref().and_then(|a| a.first()) else {
        return false;
    };
    let Some(cid_dict) = resolve_dict(reader, first_desc) else {
        return false;
    };
    if let Ok(dw) = cid_dict.get(b"DW")
        && let Some(w) = obj_as_f32(dw)
        && w.is_finite()
        && w > 0.0
    {
        info.default_width = w;
    }
    let w_arr = cid_dict.get(b"W").ok().and_then(|o| match o {
        Object::Array(a) => Some(a.clone()),
        Object::Reference(id) => match reader.resolve_object(*id).ok()? {
            Object::Array(a) => Some(a),
            _ => None,
        },
        _ => None,
    });
    let Some(arr) = w_arr else { return false };
    let mut i = 0usize;
    let mut entries = 0usize;
    while i + 1 < arr.len() {
        if entries >= MAX_CMAP_ENTRIES || *total_width_entries >= MAX_TOTAL_WIDTH_ENTRIES {
            return true;
        }
        let Some(c_start) = arr[i].as_i64().ok().filter(|&v| (0..=65535).contains(&v)) else {
            i += 1;
            continue;
        };
        match &arr[i + 1] {
            Object::Array(widths) => {
                for (offset, w_obj) in widths.iter().enumerate() {
                    if entries >= MAX_CMAP_ENTRIES || *total_width_entries >= MAX_TOTAL_WIDTH_ENTRIES {
                        return true;
                    }
                    let cid = c_start as usize + offset;
                    if cid <= 65535
                        && let Some(w) = obj_as_f32(w_obj)
                        && w.is_finite()
                    {
                        info.widths.insert(cid as u16, w);
                        entries += 1;
                        *total_width_entries += 1;
                    }
                }
                i += 2;
            }
            Object::Integer(c_end) if i + 2 < arr.len() && (c_start..=65535).contains(c_end) => {
                if let Some(w) = obj_as_f32(&arr[i + 2])
                    && w.is_finite()
                {
                    for cid in c_start..=*c_end {
                        if entries >= MAX_CMAP_ENTRIES || *total_width_entries >= MAX_TOTAL_WIDTH_ENTRIES {
                            return true;
                        }
                        info.widths.insert(cid as u16, w);
                        entries += 1;
                        *total_width_entries += 1;
                    }
                }
                i += 3;
            }
            _ => i += 1,
        }
    }
    false
}

/// Parses a `/ToUnicode` CMap stream (`beginbfchar` / `beginbfrange`) under strict byte and page-wide iteration caps.
fn parse_tounicode_stream(stream: &Stream, total_cmap_bytes: &mut usize, total_cmap_entries: &mut usize) -> Option<HashMap<u16, String>> {
    if *total_cmap_bytes >= MAX_TOTAL_CMAP_BYTES || *total_cmap_entries >= MAX_TOTAL_CMAP_ENTRIES {
        return None;
    }
    let decoded = decompress_bounded(stream, MAX_CMAP_BYTES.min(MAX_TOTAL_CMAP_BYTES - *total_cmap_bytes))?;
    *total_cmap_bytes = total_cmap_bytes.saturating_add(decoded.len());
    let text = String::from_utf8_lossy(&decoded);
    let mut map = HashMap::new();
    let tokens = tokenize_cmap(&text);
    let mut i = 0usize;
    while i < tokens.len() && map.len() < MAX_CMAP_ENTRIES && *total_cmap_entries < MAX_TOTAL_CMAP_ENTRIES {
        match tokens[i] {
            "beginbfchar" => {
                i += 1;
                while i + 1 < tokens.len() && tokens[i] != "endbfchar" && map.len() < MAX_CMAP_ENTRIES && *total_cmap_entries < MAX_TOTAL_CMAP_ENTRIES {
                    *total_cmap_entries += 1;
                    if let (Some(src), Some(dst)) = (parse_hex_code(tokens[i]), parse_hex_utf16(tokens[i + 1])) {
                        map.insert(src, dst);
                    }
                    i += 2;
                }
            }
            "beginbfrange" => {
                i += 1;
                while i + 2 < tokens.len() && tokens[i] != "endbfrange" && map.len() < MAX_CMAP_ENTRIES && *total_cmap_entries < MAX_TOTAL_CMAP_ENTRIES {
                    let (Some(start), Some(end)) = (parse_hex_code(tokens[i]), parse_hex_code(tokens[i + 1])) else {
                        i += 1;
                        continue;
                    };
                    if tokens[i + 2] == "[" {
                        i += 3;
                        let mut code = start;
                        while i < tokens.len()
                            && tokens[i] != "]"
                            && code <= end
                            && map.len() < MAX_CMAP_ENTRIES
                            && *total_cmap_entries < MAX_TOTAL_CMAP_ENTRIES
                        {
                            *total_cmap_entries += 1;
                            if let Some(dst) = parse_hex_utf16(tokens[i]) {
                                map.insert(code, dst);
                            }
                            if code == u16::MAX {
                                break;
                            }
                            code += 1;
                            i += 1;
                        }
                        if i < tokens.len() && tokens[i] == "]" {
                            i += 1;
                        }
                    } else {
                        if let Some(base) = parse_hex_utf16(tokens[i + 2])
                            && base.chars().count() == 1
                            && let Some(first_ch) = base.chars().next()
                        {
                            let span = u32::from(end.saturating_sub(start)).min(256);
                            for offset in 0..=span {
                                if map.len() >= MAX_CMAP_ENTRIES || *total_cmap_entries >= MAX_TOTAL_CMAP_ENTRIES {
                                    break;
                                }
                                *total_cmap_entries += 1;
                                if let Some(ch) = char::from_u32(u32::from(first_ch) + offset) {
                                    map.insert(start + offset as u16, ch.to_string());
                                }
                            }
                        }
                        i += 3;
                    }
                }
            }
            _ => i += 1,
        }
    }
    Some(map)
}

fn tokenize_cmap(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && tokens.len() < MAX_CMAP_ENTRIES * 3 {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'<' if i + 1 < bytes.len() && bytes[i + 1] == b'<' => {
                tokens.push(&text[i..i + 2]);
                i += 2;
            }
            b'>' if i + 1 < bytes.len() && bytes[i + 1] == b'>' => {
                tokens.push(&text[i..i + 2]);
                i += 2;
            }
            b'>' => {
                i += 1;
            }
            b'<' => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                tokens.push(&text[start..i]);
            }
            b'[' | b']' => {
                tokens.push(&text[i..i + 1]);
                i += 1;
            }
            _ => {
                let start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'<' | b'>' | b'[' | b']') {
                    i += 1;
                }
                tokens.push(&text[start..i]);
            }
        }
    }
    tokens
}

fn parse_hex_code(tok: &str) -> Option<u16> {
    let inner = tok.strip_prefix('<')?.strip_suffix('>')?.trim();
    if inner.is_empty() || inner.len() > 4 {
        return None;
    }
    u16::from_str_radix(inner, 16).ok()
}

fn parse_hex_utf16(tok: &str) -> Option<String> {
    let inner = tok.strip_prefix('<')?.strip_suffix('>')?.trim();
    if inner.is_empty() || inner.len() % 2 != 0 || inner.len() > 32 {
        return None;
    }
    if inner.len() == 2 {
        let byte = u8::from_str_radix(inner, 16).ok()?;
        return Some(char::from(byte).to_string());
    }
    if !inner.len().is_multiple_of(4) {
        return None;
    }
    let mut units = Vec::with_capacity(inner.len() / 4);
    for chunk in inner.as_bytes().as_chunks::<4>().0 {
        let hex = std::str::from_utf8(chunk).ok()?;
        units.push(u16::from_str_radix(hex, 16).ok()?);
    }
    String::from_utf16(&units).ok()
}

/// Decompresses a PDF stream (`FlateDecode` or uncompressed) up to `max_bytes` so zip bombs are rejected safely.
/// Refuses streams carrying `/DecodeParms` (e.g. PNG/TIFF Flate predictors) so parameters are never silently ignored.
pub(crate) fn decompress_bounded(stream: &Stream, max_bytes: usize) -> Option<Vec<u8>> {
    if let Ok(parms) = stream.dict.get(b"DecodeParms") {
        let benign = match parms {
            Object::Null => true,
            Object::Dictionary(d) => d.is_empty(),
            Object::Array(arr) => arr
                .iter()
                .all(|o| matches!(o, Object::Null) || matches!(o, Object::Dictionary(d) if d.is_empty())),
            _ => false,
        };
        if !benign {
            return None;
        }
    }
    let filter = stream.dict.get(b"Filter").ok();
    match filter {
        None => (stream.content.len() <= max_bytes).then(|| stream.content.clone()),
        Some(Object::Name(name)) if name == b"FlateDecode" => flate_decode_bounded(&stream.content, max_bytes),
        Some(Object::Array(arr)) if arr.len() == 1 && matches!(arr.first(), Some(Object::Name(n)) if n == b"FlateDecode") => {
            flate_decode_bounded(&stream.content, max_bytes)
        }
        _ => None,
    }
}

fn flate_decode_bounded(data: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut decoder = flate2::read::ZlibDecoder::new(data);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = decoder.read(&mut buf).ok()?;
        if n == 0 {
            return Some(out);
        }
        if out.len().saturating_add(n) > max_bytes {
            return None;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

pub(crate) fn obj_as_f32(obj: &Object) -> Option<f32> {
    let v = match obj {
        Object::Real(v) => *v as f32,
        Object::Integer(v) => *v as f32,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

/// Latin Standard 14 fonts (excluding `Symbol` and `ZapfDingbats`, which are symbolic and never WinAnsi Latin).
pub(super) fn is_standard_14_latin_name(name: &[u8]) -> bool {
    matches!(
        name,
        b"Helvetica"
            | b"Helvetica-Bold"
            | b"Helvetica-Oblique"
            | b"Helvetica-BoldOblique"
            | b"Times-Roman"
            | b"Times-Bold"
            | b"Times-Italic"
            | b"Times-BoldItalic"
            | b"Courier"
            | b"Courier-Bold"
            | b"Courier-Oblique"
            | b"Courier-BoldOblique"
    )
}

pub(super) fn default_width_for_base(name: &[u8]) -> f32 {
    if name.starts_with(b"Courier") { 600.0 } else { 556.0 }
}

/// Exact official Adobe Core 14 AFM glyph widths for every Latin Standard 14 font variant (printable ASCII 32..=126).
pub(super) fn standard_14_width(base_font: &[u8], byte: u8) -> f32 {
    if base_font.starts_with(b"Courier") {
        return 600.0;
    }
    let idx = usize::from(byte.saturating_sub(32));
    match base_font {
        b"Helvetica-Bold" | b"Helvetica-BoldOblique" => HELVETICA_BOLD_ASCII_WIDTHS.get(idx).copied().unwrap_or(556) as f32,
        b"Times-Bold" => TIMES_BOLD_ASCII_WIDTHS.get(idx).copied().unwrap_or(500) as f32,
        b"Times-Italic" => TIMES_ITALIC_ASCII_WIDTHS.get(idx).copied().unwrap_or(500) as f32,
        b"Times-BoldItalic" => TIMES_BOLD_ITALIC_ASCII_WIDTHS.get(idx).copied().unwrap_or(500) as f32,
        b"Times-Roman" => TIMES_ASCII_WIDTHS.get(idx).copied().unwrap_or(500) as f32,
        _ => HELVETICA_ASCII_WIDTHS.get(idx).copied().unwrap_or(556) as f32,
    }
}

const HELVETICA_ASCII_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584,
    556, 1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278,
    469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260,
    334, 584,
];

const HELVETICA_BOLD_ASCII_WIDTHS: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584,
    611, 975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333,
    584, 556, 333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280,
    389, 584,
];

const TIMES_ASCII_WIDTHS: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278, 500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564,
    444, 921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722, 556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333,
    469, 500, 333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500, 500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200,
    480, 541,
];

const TIMES_BOLD_ASCII_WIDTHS: [u16; 95] = [
    250, 333, 555, 500, 500, 1000, 833, 278, 333, 333, 500, 570, 250, 333, 250, 278, 500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570,
    500, 930, 722, 667, 722, 722, 667, 611, 778, 778, 389, 500, 778, 667, 944, 722, 778, 611, 778, 722, 556, 667, 722, 722, 1000, 722, 722, 667, 333, 278, 333,
    581, 500, 333, 500, 556, 444, 556, 444, 333, 500, 556, 278, 333, 556, 278, 833, 556, 500, 556, 556, 444, 389, 333, 556, 500, 722, 500, 500, 444, 394, 220,
    394, 520,
];

const TIMES_ITALIC_ASCII_WIDTHS: [u16; 95] = [
    250, 333, 420, 500, 500, 833, 778, 214, 333, 333, 500, 675, 250, 333, 250, 278, 500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 675, 675, 675,
    500, 920, 611, 611, 667, 722, 611, 611, 722, 722, 333, 444, 667, 556, 833, 667, 722, 611, 722, 611, 500, 556, 722, 611, 833, 611, 556, 556, 389, 278, 389,
    422, 500, 333, 500, 500, 444, 500, 444, 278, 500, 500, 278, 278, 444, 278, 722, 500, 500, 500, 500, 389, 389, 278, 500, 444, 667, 444, 444, 389, 400, 275,
    400, 541,
];

const TIMES_BOLD_ITALIC_ASCII_WIDTHS: [u16; 95] = [
    250, 389, 555, 500, 500, 833, 778, 278, 333, 333, 500, 570, 250, 333, 250, 278, 500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570,
    500, 832, 667, 667, 667, 722, 667, 667, 722, 778, 389, 500, 667, 611, 889, 722, 722, 611, 722, 667, 556, 611, 722, 667, 889, 667, 611, 611, 333, 278, 333,
    570, 500, 333, 500, 500, 444, 500, 444, 333, 500, 556, 278, 278, 500, 278, 778, 556, 500, 500, 500, 389, 389, 278, 556, 444, 667, 500, 444, 389, 348, 220,
    348, 570,
];

pub(super) const WIN_ANSI_HIGH: &[(u8, char)] = &[
    (0x80, '\u{20AC}'),
    (0x85, '\u{2026}'),
    (0x91, '\u{2018}'),
    (0x92, '\u{2019}'),
    (0x93, '\u{201C}'),
    (0x94, '\u{201D}'),
    (0x95, '\u{2022}'),
    (0x96, '\u{2013}'),
    (0x97, '\u{2014}'),
    (0xA0, '\u{00A0}'),
    (0xA3, '\u{00A3}'),
    (0xA7, '\u{00A7}'),
    (0xA9, '\u{00A9}'),
    (0xAB, '\u{00AB}'),
    (0xAE, '\u{00AE}'),
    (0xB0, '\u{00B0}'),
    (0xB1, '\u{00B1}'),
    (0xBB, '\u{00BB}'),
    (0xC0, '\u{00C0}'),
    (0xC4, '\u{00C4}'),
    (0xC5, '\u{00C5}'),
    (0xC6, '\u{00C6}'),
    (0xC7, '\u{00C7}'),
    (0xC9, '\u{00C9}'),
    (0xD1, '\u{00D1}'),
    (0xD6, '\u{00D6}'),
    (0xD8, '\u{00D8}'),
    (0xDC, '\u{00DC}'),
    (0xDF, '\u{00DF}'),
    (0xE0, '\u{00E0}'),
    (0xE1, '\u{00E1}'),
    (0xE4, '\u{00E4}'),
    (0xE5, '\u{00E5}'),
    (0xE6, '\u{00E6}'),
    (0xE7, '\u{00E7}'),
    (0xE8, '\u{00E8}'),
    (0xE9, '\u{00E9}'),
    (0xEA, '\u{00EA}'),
    (0xEB, '\u{00EB}'),
    (0xED, '\u{00ED}'),
    (0xF1, '\u{00F1}'),
    (0xF3, '\u{00F3}'),
    (0xF6, '\u{00F6}'),
    (0xF8, '\u{00F8}'),
    (0xFA, '\u{00FA}'),
    (0xFC, '\u{00FC}'),
];

fn glyph_name_to_char(name: &[u8]) -> Option<char> {
    if name.len() == 1 && name[0].is_ascii_alphabetic() {
        return Some(char::from(name[0]));
    }
    match name {
        b"space" => Some(' '),
        b"exclam" => Some('!'),
        b"quotedbl" => Some('"'),
        b"numbersign" => Some('#'),
        b"dollar" => Some('$'),
        b"percent" => Some('%'),
        b"ampersand" => Some('&'),
        b"quotesingle" => Some('\''),
        b"parenleft" => Some('('),
        b"parenright" => Some(')'),
        b"asterisk" => Some('*'),
        b"plus" => Some('+'),
        b"comma" => Some(','),
        b"hyphen" | b"minus" => Some('-'),
        b"period" => Some('.'),
        b"slash" => Some('/'),
        b"zero" => Some('0'),
        b"one" => Some('1'),
        b"two" => Some('2'),
        b"three" => Some('3'),
        b"four" => Some('4'),
        b"five" => Some('5'),
        b"six" => Some('6'),
        b"seven" => Some('7'),
        b"eight" => Some('8'),
        b"nine" => Some('9'),
        b"colon" => Some(':'),
        b"semicolon" => Some(';'),
        b"question" => Some('?'),
        b"at" => Some('@'),
        b"endash" => Some('\u{2013}'),
        b"emdash" => Some('\u{2014}'),
        b"quoteleft" => Some('\u{2018}'),
        b"quoteright" => Some('\u{2019}'),
        b"quotedblleft" => Some('\u{201C}'),
        b"quotedblright" => Some('\u{201D}'),
        b"bullet" => Some('\u{2022}'),
        b"ellipsis" => Some('\u{2026}'),
        b"Euro" => Some('\u{20AC}'),
        b"ae" => Some('\u{00E6}'),
        b"AE" => Some('\u{00C6}'),
        b"oslash" => Some('\u{00F8}'),
        b"Oslash" => Some('\u{00D8}'),
        b"aring" => Some('\u{00E5}'),
        b"Aring" => Some('\u{00C5}'),
        _ => {
            if let Some(hex) = name.strip_prefix(b"uni")
                && hex.len() == 4
                && let Ok(s) = std::str::from_utf8(hex)
                && let Ok(code) = u32::from_str_radix(s, 16)
            {
                return char::from_u32(code);
            }
            None
        }
    }
}
