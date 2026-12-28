//! **Insert Image as Page (`recto-core::image_page`)** (Edit Mode M5).
//!
//! Pure-Rust, zero-new-dependency, strictly bounded PNG & JPEG decoder and 1-page PDF generator:
//! - **JPEG**: lossless passthrough via `/Filter /DCTDecode` with EXIF orientation (1–8) matrix handling,
//!   zero pixel decompression, rejecting unsupported arithmetic coding (`SOF9..11`).
//! - **PNG**: streaming bounded `flate2` inflate (≤ 128 MiB decompressed, ≤ 16,384 px per side, ≤ 64 MP),
//!   handles Gray, RGB, Indexed (`PLTE`+`tRNS`), Gray+Alpha, RGBA (8/16-bit, non-interlaced & Adam7),
//!   preserving transparency via PDF `/SMask`.
//! - Places the oriented image centered preserving aspect ratio onto the document's **median page size**
//!   (or exact image size when requested), producing a self-contained `.keptpages` PDF.

use crate::blank::{MAX_PAGE_PT, MIN_PAGE_PT, normalize_pt};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use std::io::{Read as _, Write as _};

/// Maximum input image file size accepted (32 MiB — matches M1 managed-package cap).
pub const MAX_IMAGE_FILE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum width or height in pixels accepted (bounds decompression bombs).
pub const MAX_IMAGE_DIM: u32 = 16_384;
/// Maximum total pixels (`width * height`) accepted (16 MP — bounds combined peak memory, Astra M5 S9).
pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;
/// Maximum decompressed PNG raw scanline bytes accepted (64 MiB).
pub const MAX_PNG_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
/// Combined memory cap for Adam7 interlaced PNG decode buffers (64 MiB — Astra M5 S9).
const MAX_PNG_COMBINED_WORKING_BYTES: usize = 64 * 1024 * 1024;
/// Prefix for managed image-page `.keptpages` files.
pub const IMAGE_PAGE_PREFIX: &str = "managed-image-";

/// How the image is sized onto the new page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImagePageFit {
    /// Center preserving aspect ratio inside the document's median page size `[width_pt, height_pt]`.
    Median([f32; 2]),
    /// Size the page itself to match the oriented image at 72 DPI (clamped to valid PDF dimensions).
    Image,
}

/// Errors produced when decoding or embedding an untrusted image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePageError {
    TooLarge,
    UnsupportedFormat,
    InvalidImage(&'static str),
    DimensionsOutOfRange,
}

impl std::fmt::Display for ImagePageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => f.write_str("This image exceeds the 32 MiB size limit."),
            Self::UnsupportedFormat => f.write_str("Only PNG and JPEG images can be inserted as pages."),
            Self::InvalidImage(reason) => write!(f, "This image couldn't be read safely ({reason})."),
            Self::DimensionsOutOfRange => f.write_str("This image's pixel dimensions exceed RectoPDF's safety limit."),
        }
    }
}

impl std::error::Error for ImagePageError {}

/// Result of converting an image into a self-contained 1-page PDF.
#[derive(Clone, Debug)]
pub struct ImagePdfResult {
    pub pdf_bytes: Vec<u8>,
    pub page_size_pt: [f32; 2],
    pub image_width_px: u32,
    pub image_height_px: u32,
}

enum DecodedImage {
    Jpeg {
        width: u32,
        height: u32,
        color_space: &'static str,
        invert_cmyk: bool,
        orientation: u16,
        bytes: Vec<u8>,
    },
    Flate {
        width: u32,
        height: u32,
        color_space: &'static str,
        color_flate: Vec<u8>,
        alpha_flate: Option<Vec<u8>>,
    },
}

/// Decodes a bounded PNG or JPEG byte slice and emits a self-contained 1-page PDF 1.7.
pub fn image_bytes_to_pdf(raw: &[u8], fit: ImagePageFit) -> Result<ImagePdfResult, ImagePageError> {
    if raw.len() > MAX_IMAGE_FILE_BYTES {
        return Err(ImagePageError::TooLarge);
    }
    let decoded = if raw.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        decode_png(raw)?
    } else if raw.starts_with(&[0xFF, 0xD8]) {
        decode_jpeg(raw)?
    } else {
        return Err(ImagePageError::UnsupportedFormat);
    };

    let (raw_w, raw_h, orient) = match &decoded {
        DecodedImage::Jpeg {
            width, height, orientation, ..
        } => (*width, *height, *orientation),
        DecodedImage::Flate { width, height, .. } => (*width, *height, 1),
    };
    let (disp_w, disp_h) = if matches!(orient, 5..=8) { (raw_h, raw_w) } else { (raw_w, raw_h) };
    let page_size_pt = match fit {
        ImagePageFit::Median([w, h]) => [normalize_pt(w), normalize_pt(h)],
        ImagePageFit::Image => [
            normalize_pt((disp_w as f32).clamp(MIN_PAGE_PT, MAX_PAGE_PT)),
            normalize_pt((disp_h as f32).clamp(MIN_PAGE_PT, MAX_PAGE_PT)),
        ],
    };

    let pw = page_size_pt[0];
    let ph = page_size_pt[1];
    let scale = (pw / disp_w as f32).min(ph / disp_h as f32);
    let draw_w = disp_w as f32 * scale;
    let draw_h = disp_h as f32 * scale;
    let x0 = (pw - draw_w) * 0.5;
    let y0 = (ph - draw_h) * 0.5;

    let cm = oriented_image_cm(x0, y0, draw_w, draw_h, orient);
    let content = format!(
        "q\n{:.4} {:.4} {:.4} {:.4} {:.4} {:.4} cm\n/Im0 Do\nQ\n",
        cm[0], cm[1], cm[2], cm[3], cm[4], cm[5]
    );
    let pdf_bytes = assemble_image_pdf(pw, ph, content.as_bytes(), &decoded);
    Ok(ImagePdfResult {
        pdf_bytes,
        page_size_pt,
        image_width_px: disp_w,
        image_height_px: disp_h,
    })
}

/// Computes the PDF `cm` matrix mapping image unit square `[0,0]..[1,1]` into `[x0, y0, x0+w, y0+h]`
/// while applying EXIF orientation (1..=8).
fn oriented_image_cm(x: f32, y: f32, w: f32, h: f32, orient: u16) -> [f32; 6] {
    // In PDF, `/Im0 Do` draws the top row of the image at y=1 and bottom row at y=0.
    match orient {
        2 => [-w, 0.0, 0.0, h, x + w, y],      // flip horizontal
        3 => [-w, 0.0, 0.0, -h, x + w, y + h], // rotate 180
        4 => [w, 0.0, 0.0, -h, x, y + h],      // flip vertical
        5 => [0.0, -h, -w, 0.0, x + w, y + h], // transpose
        6 => [0.0, -h, w, 0.0, x, y + h],      // rotate 90 CW
        7 => [0.0, h, w, 0.0, x, y],           // transverse
        8 => [0.0, h, -w, 0.0, x + w, y],      // rotate 270 CW (90 CCW)
        _ => [w, 0.0, 0.0, h, x, y],           // normal (1)
    }
}

fn assemble_image_pdf(pw: f32, ph: f32, content: &[u8], img: &DecodedImage) -> Vec<u8> {
    let mut pdf = Vec::with_capacity(content.len() + 1024);
    pdf.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = vec![0];
    let has_smask = matches!(img, DecodedImage::Flate { alpha_flate: Some(_), .. });

    // 1: Catalog
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    // 2: Pages
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    // 3: Page
    offsets.push(pdf.len());
    let _ = write!(
        pdf,
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>\nendobj\n"
    );
    // 4: Contents
    offsets.push(pdf.len());
    let _ = write!(pdf, "4 0 obj\n<< /Length {} >>\nstream\n", content.len());
    pdf.extend_from_slice(content);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    // 5: Image XObject
    offsets.push(pdf.len());
    match img {
        DecodedImage::Jpeg {
            width,
            height,
            color_space,
            invert_cmyk,
            bytes,
            ..
        } => {
            let decode = if *invert_cmyk { " /Decode [1 0 1 0 1 0 1 0]" } else { "" };
            let _ = write!(
                pdf,
                "5 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace {color_space} /BitsPerComponent 8 /Filter /DCTDecode{decode} /Length {} >>\nstream\n",
                bytes.len()
            );
            pdf.extend_from_slice(bytes);
            pdf.extend_from_slice(b"\nendstream\nendobj\n");
        }
        DecodedImage::Flate {
            width,
            height,
            color_space,
            color_flate,
            alpha_flate,
        } => {
            let smask = if has_smask { " /SMask 6 0 R" } else { "" };
            let _ = write!(
                pdf,
                "5 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace {color_space} /BitsPerComponent 8 /Filter /FlateDecode{smask} /Length {} >>\nstream\n",
                color_flate.len()
            );
            pdf.extend_from_slice(color_flate);
            pdf.extend_from_slice(b"\nendstream\nendobj\n");
            if let Some(alpha) = alpha_flate {
                offsets.push(pdf.len());
                let _ = write!(
                    pdf,
                    "6 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
                    alpha.len()
                );
                pdf.extend_from_slice(alpha);
                pdf.extend_from_slice(b"\nendstream\nendobj\n");
            }
        }
    }

    let xref = pdf.len();
    let _ = write!(pdf, "xref\n0 {}\n0000000000 65535 f \n", offsets.len());
    for &off in &offsets[1..] {
        let _ = writeln!(pdf, "{off:010} 00000 n ");
    }
    let _ = write!(pdf, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len());
    pdf
}

fn validate_dims(w: u32, h: u32) -> Result<(), ImagePageError> {
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err(ImagePageError::DimensionsOutOfRange);
    }
    if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
        return Err(ImagePageError::DimensionsOutOfRange);
    }
    Ok(())
}

// ── JPEG parser (header + EXIF orientation, lossless /DCTDecode passthrough) ──────────────────────

fn decode_jpeg(raw: &[u8]) -> Result<DecodedImage, ImagePageError> {
    if raw.len() < 4 || raw[0] != 0xFF || raw[1] != 0xD8 {
        return Err(ImagePageError::InvalidImage("missing JPEG SOI"));
    }
    let mut i = 2usize;
    let mut orientation = 1u16;
    let mut adobe_transform: Option<u8> = None;
    let mut dqt_present = [false; 4];
    let mut dht_dc: [Option<JpegHuffTable>; 4] = [None, None, None, None];
    let mut dht_ac: [Option<JpegHuffTable>; 4] = [None, None, None, None];
    let mut dri = 0u16;
    let mut sof: Option<JpegFrame> = None;
    let mut covered_mask = 0u8;
    let mut saw_eoi = false;

    while i + 1 < raw.len() {
        if raw[i] != 0xFF {
            return Err(ImagePageError::InvalidImage("invalid JPEG marker alignment"));
        }
        while i < raw.len() && raw[i] == 0xFF {
            i += 1;
        }
        if i >= raw.len() {
            break;
        }
        let marker = raw[i];
        i += 1;
        if marker == 0xD9 {
            saw_eoi = true;
            break; // EOI
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if i + 2 > raw.len() {
            return Err(ImagePageError::InvalidImage("truncated JPEG segment"));
        }
        let len = u16::from_be_bytes([raw[i], raw[i + 1]]) as usize;
        if len < 2 || i + len > raw.len() {
            return Err(ImagePageError::InvalidImage("invalid JPEG segment length"));
        }
        let payload = &raw[i + 2..i + len];
        match marker {
            0xE1 => {
                if let Some(o) = parse_exif_orientation(payload) {
                    orientation = o;
                }
            }
            0xEE if payload.len() >= 12 && payload.starts_with(b"Adobe") => {
                adobe_transform = Some(payload[11]);
            }
            0xDB => parse_jpeg_dqt(payload, &mut dqt_present)?,
            0xC4 => parse_jpeg_dht(payload, &mut dht_dc, &mut dht_ac)?,
            0xDD => {
                if payload.len() != 2 {
                    return Err(ImagePageError::InvalidImage("invalid JPEG DRI segment"));
                }
                dri = u16::from_be_bytes([payload[0], payload[1]]);
            }
            0xC0 | 0xC1 => {
                if sof.is_some() {
                    return Err(ImagePageError::InvalidImage("duplicate JPEG frame header"));
                }
                sof = Some(parse_jpeg_sof(payload)?);
            }
            0xC2 => {
                // S17: Refuse progressive JPEG until full multi-scan MCU validation is implemented so no
                // unverified/truncated progressive stream can enter `/DCTDecode`.
                return Err(ImagePageError::InvalidImage("progressive JPEG is not supported yet"));
            }
            0xC3 | 0xC5..=0xCB | 0xCD..=0xCF => {
                return Err(ImagePageError::InvalidImage("unsupported JPEG compression mode"));
            }
            0xDA => {
                let frame = sof.as_ref().ok_or(ImagePageError::InvalidImage("JPEG SOS before SOF"))?;
                i = validate_jpeg_sos_and_scan(raw, i + len, payload, frame, &dqt_present, &dht_dc, &dht_ac, dri, &mut covered_mask)?;
                continue;
            }
            _ => {}
        }
        i += len;
    }

    let frame = sof.ok_or(ImagePageError::InvalidImage("missing JPEG frame header"))?;
    let expected_mask = (1u8 << frame.comps.len()) - 1;
    if !saw_eoi || covered_mask != expected_mask {
        return Err(ImagePageError::InvalidImage("incomplete JPEG scan data or missing EOI"));
    }
    let (width, height, comps) = (frame.width, frame.height, frame.comps.len() as u8);
    let (color_space, invert_cmyk) = match comps {
        1 => ("/DeviceGray", false),
        3 => ("/DeviceRGB", false),
        4 => ("/DeviceCMYK", adobe_transform.is_some()),
        _ => return Err(ImagePageError::InvalidImage("unsupported JPEG channel count")),
    };
    Ok(DecodedImage::Jpeg {
        width,
        height,
        color_space,
        invert_cmyk,
        orientation,
        bytes: raw.to_vec(),
    })
}

#[derive(Clone)]
struct JpegFrame {
    width: u32,
    height: u32,
    max_h: u8,
    max_v: u8,
    comps: Vec<JpegComp>,
}

#[derive(Clone, Copy)]
struct JpegComp {
    id: u8,
    h_samp: u8,
    v_samp: u8,
    tq: u8,
}

#[derive(Clone)]
struct JpegHuffTable {
    /// For each code length `1..=16`: `(max_code_plus_one, val_offset, first_code)`.
    levels: [(u32, usize, u32); 16],
    symbols: Vec<u8>,
}

impl JpegHuffTable {
    fn from_counts_and_symbols(counts: &[u8; 16], symbols: Vec<u8>) -> Result<Self, ImagePageError> {
        let mut levels = [(0u32, 0usize, 0u32); 16];
        let mut code = 0u32;
        let mut off = 0usize;
        for (bits_idx, &cnt) in counts.iter().enumerate() {
            let c = u32::from(cnt);
            let limit = 1u32 << (bits_idx + 1);
            if code + c > limit {
                return Err(ImagePageError::InvalidImage("over-subscribed JPEG Huffman table"));
            }
            levels[bits_idx] = (code + c, off, code);
            code = (code + c) << 1;
            off += cnt as usize;
        }
        Ok(Self { levels, symbols })
    }
}

fn parse_jpeg_dqt(payload: &[u8], dqt_present: &mut [bool; 4]) -> Result<(), ImagePageError> {
    let mut off = 0usize;
    if payload.is_empty() {
        return Err(ImagePageError::InvalidImage("empty JPEG DQT segment"));
    }
    while off < payload.len() {
        let pq = payload[off] >> 4;
        let tq = payload[off] & 0x0F;
        off += 1;
        if pq > 1 || tq > 3 {
            return Err(ImagePageError::InvalidImage("invalid JPEG DQT precision or selector"));
        }
        let table_bytes = if pq == 0 { 64 } else { 128 };
        if off + table_bytes > payload.len() {
            return Err(ImagePageError::InvalidImage("truncated JPEG DQT table"));
        }
        dqt_present[usize::from(tq)] = true;
        off += table_bytes;
    }
    Ok(())
}

fn parse_jpeg_dht(payload: &[u8], dht_dc: &mut [Option<JpegHuffTable>; 4], dht_ac: &mut [Option<JpegHuffTable>; 4]) -> Result<(), ImagePageError> {
    let mut off = 0usize;
    if payload.is_empty() {
        return Err(ImagePageError::InvalidImage("empty JPEG DHT segment"));
    }
    while off < payload.len() {
        let tc = payload[off] >> 4;
        let th = payload[off] & 0x0F;
        off += 1;
        if tc > 1 || th > 3 || off + 16 > payload.len() {
            return Err(ImagePageError::InvalidImage("invalid JPEG DHT header"));
        }
        let mut counts = [0u8; 16];
        counts.copy_from_slice(&payload[off..off + 16]);
        off += 16;
        let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
        if total == 0 || total > 256 || off + total > payload.len() {
            return Err(ImagePageError::InvalidImage("invalid JPEG DHT symbol count"));
        }
        let symbols = payload[off..off + total].to_vec();
        off += total;
        let table = JpegHuffTable::from_counts_and_symbols(&counts, symbols)?;
        if tc == 0 {
            dht_dc[usize::from(th)] = Some(table);
        } else {
            dht_ac[usize::from(th)] = Some(table);
        }
    }
    Ok(())
}

fn parse_jpeg_sof(payload: &[u8]) -> Result<JpegFrame, ImagePageError> {
    if payload.len() < 6 {
        return Err(ImagePageError::InvalidImage("truncated JPEG SOF"));
    }
    let bits = payload[0];
    let height = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
    let width = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
    let n_comps = usize::from(payload[5]);
    if bits != 8 {
        return Err(ImagePageError::InvalidImage("only 8-bit JPEG is supported"));
    }
    if !matches!(n_comps, 1 | 3 | 4) || payload.len() != 6 + 3 * n_comps {
        return Err(ImagePageError::InvalidImage("invalid JPEG SOF component descriptors"));
    }
    validate_dims(width, height)?;
    let mut comps = Vec::with_capacity(n_comps);
    let mut max_h = 1u8;
    let mut max_v = 1u8;
    let mut mcu_blocks = 0u32;
    for k in 0..n_comps {
        let base = 6 + k * 3;
        let id = payload[base];
        let h_samp = payload[base + 1] >> 4;
        let v_samp = payload[base + 1] & 0x0F;
        let tq = payload[base + 2];
        if comps.iter().any(|c: &JpegComp| c.id == id) || !(1..=4).contains(&h_samp) || !(1..=4).contains(&v_samp) || tq > 3 {
            return Err(ImagePageError::InvalidImage("invalid JPEG component sampling or table"));
        }
        max_h = max_h.max(h_samp);
        max_v = max_v.max(v_samp);
        mcu_blocks += u32::from(h_samp) * u32::from(v_samp);
        comps.push(JpegComp { id, h_samp, v_samp, tq });
    }
    if mcu_blocks > 10 {
        return Err(ImagePageError::InvalidImage("JPEG MCU block count exceeds spec limit"));
    }
    Ok(JpegFrame {
        width,
        height,
        max_h,
        max_v,
        comps,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_jpeg_sos_and_scan(
    raw: &[u8],
    scan_start: usize,
    payload: &[u8],
    frame: &JpegFrame,
    dqt_present: &[bool; 4],
    dht_dc: &[Option<JpegHuffTable>; 4],
    dht_ac: &[Option<JpegHuffTable>; 4],
    dri: u16,
    covered_mask: &mut u8,
) -> Result<usize, ImagePageError> {
    if payload.is_empty() {
        return Err(ImagePageError::InvalidImage("truncated JPEG SOS"));
    }
    let ns = usize::from(payload[0]);
    if ns == 0 || ns > frame.comps.len() || payload.len() != 1 + ns * 2 + 3 {
        return Err(ImagePageError::InvalidImage("invalid JPEG SOS component count"));
    }
    let ss = payload[1 + ns * 2];
    let se = payload[1 + ns * 2 + 1];
    let ah = payload[1 + ns * 2 + 2] >> 4;
    let al = payload[1 + ns * 2 + 2] & 0x0F;
    if ss != 0 || se != 63 || ah != 0 || al != 0 {
        return Err(ImagePageError::InvalidImage("invalid JPEG baseline spectral parameters"));
    }
    let mut scan_comps: Vec<(usize, usize, usize)> = Vec::with_capacity(ns);
    let mut scan_mask = 0u8;
    for k in 0..ns {
        let cs = payload[1 + k * 2];
        let td = usize::from(payload[1 + k * 2 + 1] >> 4);
        let ta = usize::from(payload[1 + k * 2 + 1] & 0x0F);
        let Some(comp_idx) = frame.comps.iter().position(|c| c.id == cs) else {
            return Err(ImagePageError::InvalidImage("JPEG SOS references unknown component"));
        };
        let bit = 1u8 << comp_idx;
        if (scan_mask & bit) != 0 || td > 3 || ta > 3 || !dqt_present[usize::from(frame.comps[comp_idx].tq)] {
            return Err(ImagePageError::InvalidImage("invalid JPEG SOS table or duplicate component"));
        }
        if dht_dc[td].is_none() {
            return Err(ImagePageError::InvalidImage("missing JPEG DC Huffman table"));
        }
        if dht_ac[ta].is_none() {
            return Err(ImagePageError::InvalidImage("missing JPEG AC Huffman table"));
        }
        scan_mask |= bit;
        scan_comps.push((comp_idx, td, ta));
    }
    let next_pos = decode_baseline_scan_mcus(raw, scan_start, frame, &scan_comps, dht_dc, dht_ac, dri)?;
    *covered_mask |= scan_mask;
    Ok(next_pos)
}

struct JpegBitReader<'a> {
    raw: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u8,
    hit_marker: Option<usize>,
}

impl<'a> JpegBitReader<'a> {
    fn new(raw: &'a [u8], pos: usize) -> Self {
        Self {
            raw,
            pos,
            buf: 0,
            bits: 0,
            hit_marker: None,
        }
    }

    fn next_bit(&mut self) -> Result<u32, ImagePageError> {
        if self.bits == 0 {
            if self.hit_marker.is_some() || self.pos >= self.raw.len() {
                return Err(ImagePageError::InvalidImage("truncated JPEG entropy bitstream"));
            }
            let b = self.raw[self.pos];
            if b == 0xFF {
                let marker_pos = self.pos;
                let mut j = self.pos + 1;
                while j < self.raw.len() && self.raw[j] == 0xFF {
                    j += 1;
                }
                if j >= self.raw.len() {
                    return Err(ImagePageError::InvalidImage("truncated JPEG marker in scan"));
                }
                if self.raw[j] == 0x00 {
                    self.pos = j + 1;
                    self.buf = 0xFF;
                    self.bits = 8;
                } else {
                    self.hit_marker = Some(marker_pos);
                    return Err(ImagePageError::InvalidImage("unexpected JPEG marker inside MCU"));
                }
            } else {
                self.pos += 1;
                self.buf = u32::from(b);
                self.bits = 8;
            }
        }
        self.bits -= 1;
        Ok((self.buf >> self.bits) & 1)
    }

    fn skip_bits(&mut self, n: u8) -> Result<(), ImagePageError> {
        for _ in 0..n {
            let _ = self.next_bit()?;
        }
        Ok(())
    }

    fn decode_huff(&mut self, table: &JpegHuffTable) -> Result<u8, ImagePageError> {
        let mut code = 0u32;
        for &(max_plus_one, off, first_code) in &table.levels {
            code = (code << 1) | self.next_bit()?;
            if code < max_plus_one {
                let idx = off + (code - first_code) as usize;
                return table
                    .symbols
                    .get(idx)
                    .copied()
                    .ok_or(ImagePageError::InvalidImage("invalid JPEG Huffman symbol"));
            }
        }
        Err(ImagePageError::InvalidImage("invalid JPEG Huffman code"))
    }

    fn expect_restart(&mut self, expected_rst: u8) -> Result<(), ImagePageError> {
        self.bits = 0;
        self.buf = 0;
        if self.pos < self.raw.len() && self.raw[self.pos] == 0xFF {
            let mut j = self.pos + 1;
            while j < self.raw.len() && self.raw[j] == 0xFF {
                j += 1;
            }
            if j < self.raw.len() && self.raw[j] == 0xD0 + (expected_rst & 7) {
                self.pos = j + 1;
                return Ok(());
            }
        }
        Err(ImagePageError::InvalidImage("missing JPEG restart marker"))
    }

    fn finish_to_next_marker(&mut self) -> Result<usize, ImagePageError> {
        if let Some(m) = self.hit_marker {
            return Ok(m);
        }
        // Skip any remaining byte-padding 1-bits and advance to the terminating marker.
        while self.pos < self.raw.len() {
            if self.raw[self.pos] == 0xFF {
                let marker_pos = self.pos;
                let mut j = self.pos + 1;
                while j < self.raw.len() && self.raw[j] == 0xFF {
                    j += 1;
                }
                if j >= self.raw.len() {
                    return Err(ImagePageError::InvalidImage("truncated JPEG scan tail"));
                }
                if self.raw[j] == 0x00 || (0xD0..=0xD7).contains(&self.raw[j]) {
                    self.pos = j + 1;
                    continue;
                }
                return Ok(marker_pos);
            }
            // Extra unstuffed bytes after all MCUs are only tolerated if trailing padding (allow at most 1 byte).
            return Err(ImagePageError::InvalidImage("unexpected trailing data after JPEG MCUs"));
        }
        Err(ImagePageError::InvalidImage("unterminated JPEG scan"))
    }
}

fn decode_baseline_scan_mcus(
    raw: &[u8],
    scan_start: usize,
    frame: &JpegFrame,
    scan_comps: &[(usize, usize, usize)],
    dht_dc: &[Option<JpegHuffTable>; 4],
    dht_ac: &[Option<JpegHuffTable>; 4],
    dri: u16,
) -> Result<usize, ImagePageError> {
    let (mcu_cols, mcu_rows) = if scan_comps.len() == 1 {
        let comp = frame.comps[scan_comps[0].0];
        let cw = frame.width.saturating_mul(u32::from(comp.h_samp)).div_ceil(u32::from(frame.max_h));
        let ch = frame.height.saturating_mul(u32::from(comp.v_samp)).div_ceil(u32::from(frame.max_v));
        (cw.div_ceil(8), ch.div_ceil(8))
    } else {
        (
            frame.width.div_ceil(8 * u32::from(frame.max_h)),
            frame.height.div_ceil(8 * u32::from(frame.max_v)),
        )
    };
    let total_mcus = u64::from(mcu_cols).saturating_mul(u64::from(mcu_rows));
    let mut br = JpegBitReader::new(raw, scan_start);
    let mut rst_idx = 0u8;
    for mcu in 0..total_mcus {
        if dri > 0 && mcu > 0 && (mcu % u64::from(dri)) == 0 {
            br.expect_restart(rst_idx)?;
            rst_idx = rst_idx.wrapping_add(1);
        }
        for &(comp_idx, td, ta) in scan_comps {
            let dc_tab = dht_dc[td].as_ref().ok_or(ImagePageError::InvalidImage("missing JPEG DC table"))?;
            let ac_tab = dht_ac[ta].as_ref().ok_or(ImagePageError::InvalidImage("missing JPEG AC table"))?;
            let blocks = if scan_comps.len() == 1 {
                1usize
            } else {
                usize::from(frame.comps[comp_idx].h_samp) * usize::from(frame.comps[comp_idx].v_samp)
            };
            for _ in 0..blocks {
                let dc_cat = br.decode_huff(dc_tab)?;
                if dc_cat > 11 {
                    return Err(ImagePageError::InvalidImage("invalid JPEG DC category"));
                }
                br.skip_bits(dc_cat)?;
                let mut coeff = 1usize;
                while coeff < 64 {
                    let sym = br.decode_huff(ac_tab)?;
                    if sym == 0x00 {
                        break; // EOB
                    }
                    let run = usize::from(sym >> 4);
                    let cat = sym & 0x0F;
                    if sym == 0xF0 {
                        coeff += 16;
                        if coeff > 64 {
                            return Err(ImagePageError::InvalidImage("JPEG AC ZRL overflow"));
                        }
                        continue;
                    }
                    if cat == 0 || cat > 10 {
                        return Err(ImagePageError::InvalidImage("invalid JPEG AC category"));
                    }
                    coeff += run + 1;
                    if coeff > 64 {
                        return Err(ImagePageError::InvalidImage("JPEG AC coefficient overflow"));
                    }
                    br.skip_bits(cat)?;
                }
            }
        }
    }
    br.finish_to_next_marker()
}

fn parse_exif_orientation(payload: &[u8]) -> Option<u16> {
    if payload.len() < 14 || !payload.starts_with(b"Exif\0\0") {
        return None;
    }
    let tiff = &payload[6..];
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let r16 = |off: usize| -> Option<u16> {
        let b = tiff.get(off..off + 2)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let r32 = |off: usize| -> Option<u32> {
        let b = tiff.get(off..off + 4)?;
        Some(if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    if r16(2)? != 42 {
        return None;
    }
    let ifd = r32(4)? as usize;
    let count = usize::from(r16(ifd)?).min(128);
    for idx in 0..count {
        let entry = ifd.checked_add(2 + idx * 12)?;
        if r16(entry)? == 0x0112 {
            let val = r16(entry + 8)?;
            if (1..=8).contains(&val) {
                return Some(val);
            }
        }
    }
    None
}

// ── PNG decoder (strictly bounded streaming inflate + unfilter + optional /SMask) ─────────────────

fn decode_png(raw: &[u8]) -> Result<DecodedImage, ImagePageError> {
    let mut pos = 8usize;
    let mut ihdr: Option<(u32, u32, u8, u8, u8)> = None;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut saw_iend = false;

    while pos + 12 <= raw.len() {
        let len = u32::from_be_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
        let kind = &raw[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len).ok_or(ImagePageError::InvalidImage("PNG chunk overflow"))?;
        if data_end + 4 > raw.len() {
            return Err(ImagePageError::InvalidImage("truncated PNG chunk"));
        }
        let chunk = &raw[data_start..data_end];
        let expected_crc = u32::from_be_bytes([raw[data_end], raw[data_end + 1], raw[data_end + 2], raw[data_end + 3]]);
        if png_crc32(&raw[pos + 4..data_end]) != expected_crc {
            return Err(ImagePageError::InvalidImage("PNG chunk CRC mismatch"));
        }
        pos = data_end + 4;
        match kind {
            b"IHDR" => {
                if chunk.len() != 13 || ihdr.is_some() {
                    return Err(ImagePageError::InvalidImage("invalid PNG IHDR"));
                }
                let w = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let h = u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                let bit_depth = chunk[8];
                let color_type = chunk[9];
                let comp = chunk[10];
                let filter = chunk[11];
                let interlace = chunk[12];
                if comp != 0 || filter != 0 || interlace > 1 {
                    return Err(ImagePageError::InvalidImage("unsupported PNG header flags"));
                }
                validate_dims(w, h)?;
                validate_png_depth(color_type, bit_depth)?;
                ihdr = Some((w, h, bit_depth, color_type, interlace));
            }
            b"PLTE" => {
                if !chunk.len().is_multiple_of(3) || chunk.len() > 768 {
                    return Err(ImagePageError::InvalidImage("invalid PNG palette"));
                }
                palette = chunk.as_chunks::<3>().0.to_vec();
            }
            b"tRNS" => {
                if chunk.len() > 256 {
                    return Err(ImagePageError::InvalidImage("invalid PNG tRNS"));
                }
                trns = chunk.to_vec();
            }
            b"IDAT" => {
                if idat.len().saturating_add(chunk.len()) > MAX_IMAGE_FILE_BYTES {
                    return Err(ImagePageError::TooLarge);
                }
                idat.extend_from_slice(chunk);
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
    }

    let (width, height, bit_depth, color_type, interlace) = ihdr.ok_or(ImagePageError::InvalidImage("missing PNG IHDR"))?;
    if !saw_iend || idat.is_empty() {
        return Err(ImagePageError::InvalidImage("incomplete PNG stream"));
    }
    if color_type == 3 && palette.is_empty() {
        return Err(ImagePageError::InvalidImage("indexed PNG missing PLTE"));
    }

    let channels: usize = match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err(ImagePageError::InvalidImage("unsupported PNG color type")),
    };
    let bits_per_pixel = channels * usize::from(bit_depth);
    let bpp_bytes = bits_per_pixel.div_ceil(8);

    let expected_raw = png_expected_raw_bytes(width, height, bits_per_pixel, interlace)?;
    if expected_raw > MAX_PNG_DECOMPRESSED_BYTES {
        return Err(ImagePageError::TooLarge);
    }

    let _pixel_count = (width as usize).checked_mul(height as usize).ok_or(ImagePageError::DimensionsOutOfRange)?;
    let is_gray = matches!(color_type, 0 | 4);
    let out_channels = if is_gray { 1 } else { 3 };
    let has_alpha = matches!(color_type, 4 | 6) || !trns.is_empty();

    let (color_flate, alpha_flate) = if interlace == 0 {
        // Stream non-interlaced PNG row-by-row directly into Flate encoders (O(width) RAM — Astra M5 S9).
        stream_png_progressive(
            &idat,
            width as usize,
            height as usize,
            bits_per_pixel,
            bpp_bytes,
            bit_depth,
            color_type,
            &palette,
            &trns,
            out_channels,
            has_alpha,
        )?
    } else {
        decode_png_adam7_flate(
            &idat,
            expected_raw,
            width as usize,
            height as usize,
            bits_per_pixel,
            bpp_bytes,
            bit_depth,
            color_type,
            &palette,
            &trns,
            out_channels,
            has_alpha,
        )?
    };

    Ok(DecodedImage::Flate {
        width,
        height,
        color_space: if is_gray { "/DeviceGray" } else { "/DeviceRGB" },
        color_flate,
        alpha_flate,
    })
}

#[allow(clippy::too_many_arguments)]
fn decode_png_adam7_flate(
    idat: &[u8],
    expected_raw: usize,
    width: usize,
    height: usize,
    bits_per_pixel: usize,
    bpp_bytes: usize,
    bit_depth: u8,
    color_type: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
    out_channels: usize,
    has_alpha: bool,
) -> Result<(Vec<u8>, Option<Vec<u8>>), ImagePageError> {
    let pixel_count = width.checked_mul(height).ok_or(ImagePageError::DimensionsOutOfRange)?;
    let out_bytes = pixel_count.checked_mul(out_channels + usize::from(has_alpha)).ok_or(ImagePageError::TooLarge)?;
    if expected_raw.saturating_add(out_bytes) > MAX_PNG_COMBINED_WORKING_BYTES {
        return Err(ImagePageError::TooLarge);
    }
    let mut inflated = Vec::with_capacity(expected_raw.min(4 * 1024 * 1024));
    let mut decoder = ZlibDecoder::new(idat).take((expected_raw as u64).saturating_add(1));
    decoder
        .read_to_end(&mut inflated)
        .map_err(|_| ImagePageError::InvalidImage("corrupt PNG zlib data"))?;
    if inflated.len() != expected_raw {
        return Err(ImagePageError::InvalidImage("PNG decoded size mismatch"));
    }
    let mut color_buf = vec![0u8; pixel_count.checked_mul(out_channels).ok_or(ImagePageError::TooLarge)?];
    let mut alpha_buf = if has_alpha { vec![255u8; pixel_count] } else { Vec::new() };
    decode_png_adam7(
        &inflated,
        width,
        height,
        bits_per_pixel,
        bpp_bytes,
        bit_depth,
        color_type,
        palette,
        trns,
        &mut color_buf,
        &mut alpha_buf,
        out_channels,
    )?;
    drop(inflated);
    let cf = flate_compress(&color_buf)?;
    drop(color_buf);
    let af = if has_alpha && alpha_buf.iter().any(|&a| a != 255) {
        Some(flate_compress(&alpha_buf)?)
    } else {
        None
    };
    Ok((cf, af))
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[allow(clippy::too_many_arguments)]
fn stream_png_progressive(
    idat: &[u8],
    width: usize,
    height: usize,
    bits_per_pixel: usize,
    bpp_bytes: usize,
    bit_depth: u8,
    color_type: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
    out_channels: usize,
    has_alpha: bool,
) -> Result<(Vec<u8>, Option<Vec<u8>>), ImagePageError> {
    let row_bytes = (width * bits_per_pixel).div_ceil(8);
    let mut decoder = ZlibDecoder::new(idat);
    let mut raw_row = vec![0u8; 1 + row_bytes];
    let mut prev_row = vec![0u8; row_bytes];
    let mut curr_row = vec![0u8; row_bytes];
    let mut color_row = vec![0u8; width.checked_mul(out_channels).ok_or(ImagePageError::TooLarge)?];
    let mut alpha_row = if has_alpha { vec![255u8; width] } else { Vec::new() };
    let mut color_enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    let mut alpha_enc = has_alpha.then(|| ZlibEncoder::new(Vec::new(), Compression::fast()));
    let mut any_non_opaque = false;

    for y in 0..height {
        // S16: Reset reusable alpha row to opaque before every scanline so prior transparent pixels never bleed!
        if has_alpha {
            alpha_row.fill(255);
        }
        decoder
            .read_exact(&mut raw_row)
            .map_err(|_| ImagePageError::InvalidImage("truncated PNG zlib scanline"))?;
        unfilter_row(raw_row[0], &raw_row[1..], if y > 0 { Some(&prev_row) } else { None }, &mut curr_row, bpp_bytes)?;
        for x in 0..width {
            write_png_pixel(
                &curr_row,
                x,
                bit_depth,
                color_type,
                palette,
                trns,
                &mut color_row,
                &mut alpha_row,
                x,
                out_channels,
            )?;
        }
        color_enc
            .write_all(&color_row)
            .map_err(|_| ImagePageError::InvalidImage("flate write failed"))?;
        if let Some(ref mut aenc) = alpha_enc {
            if !any_non_opaque && alpha_row.iter().any(|&a| a != 255) {
                any_non_opaque = true;
            }
            aenc.write_all(&alpha_row).map_err(|_| ImagePageError::InvalidImage("flate write failed"))?;
        }
        std::mem::swap(&mut prev_row, &mut curr_row);
    }
    // Reject trailing unexpected bytes in the zlib stream.
    let mut extra = [0u8; 1];
    if decoder.read(&mut extra).unwrap_or(0) != 0 {
        return Err(ImagePageError::InvalidImage("PNG decoded size mismatch"));
    }
    let color_flate = color_enc.finish().map_err(|_| ImagePageError::InvalidImage("flate finish failed"))?;
    let alpha_flate = match alpha_enc {
        Some(aenc) if any_non_opaque => Some(aenc.finish().map_err(|_| ImagePageError::InvalidImage("flate finish failed"))?),
        _ => None,
    };
    Ok((color_flate, alpha_flate))
}

fn unfilter_row(filter: u8, scan: &[u8], prev: Option<&[u8]>, out: &mut [u8], bpp: usize) -> Result<(), ImagePageError> {
    for x in 0..scan.len() {
        let a = if x >= bpp { out[x - bpp] } else { 0 };
        let b = prev.map_or(0, |p| p[x]);
        let c = if x >= bpp { prev.map_or(0, |p| p[x - bpp]) } else { 0 };
        out[x] = match filter {
            0 => scan[x],
            1 => scan[x].wrapping_add(a),
            2 => scan[x].wrapping_add(b),
            3 => scan[x].wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
            4 => scan[x].wrapping_add(paeth(a, b, c)),
            _ => return Err(ImagePageError::InvalidImage("unknown PNG filter")),
        };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_png_adam7(
    inflated: &[u8],
    width: usize,
    height: usize,
    bits_per_pixel: usize,
    bpp_bytes: usize,
    bit_depth: u8,
    color_type: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
    color_buf: &mut [u8],
    alpha_buf: &mut [u8],
    out_channels: usize,
) -> Result<(), ImagePageError> {
    const STARTING_ROW: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
    const STARTING_COL: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
    const ROW_INC: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];
    const COL_INC: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];
    let mut cursor = 0usize;
    for pass in 0..7 {
        let pw = adam7_dim(width, STARTING_COL[pass], COL_INC[pass]);
        let ph = adam7_dim(height, STARTING_ROW[pass], ROW_INC[pass]);
        if pw == 0 || ph == 0 {
            continue;
        }
        let row_bytes = (pw * bits_per_pixel).div_ceil(8);
        let pass_len = ph * (1 + row_bytes);
        let decoded_rows = unfilter_pass(&inflated[cursor..cursor + pass_len], ph, row_bytes, bpp_bytes)?;
        cursor += pass_len;
        for py in 0..ph {
            let y = STARTING_ROW[pass] + py * ROW_INC[pass];
            let row = &decoded_rows[py * row_bytes..(py + 1) * row_bytes];
            for px in 0..pw {
                let x = STARTING_COL[pass] + px * COL_INC[pass];
                let dst = y * width + x;
                write_png_pixel(row, px, bit_depth, color_type, palette, trns, color_buf, alpha_buf, dst, out_channels)?;
            }
        }
    }
    Ok(())
}

fn validate_png_depth(color_type: u8, bit_depth: u8) -> Result<(), ImagePageError> {
    let ok = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(ImagePageError::InvalidImage("invalid PNG color_type/bit_depth"))
    }
}

fn adam7_dim(size: usize, start: usize, step: usize) -> usize {
    if size <= start { 0 } else { (size - start).div_ceil(step) }
}

fn png_expected_raw_bytes(width: u32, height: u32, bits_per_pixel: usize, interlace: u8) -> Result<usize, ImagePageError> {
    if interlace == 0 {
        let row = (width as usize).checked_mul(bits_per_pixel).ok_or(ImagePageError::TooLarge)?.div_ceil(8);
        return (height as usize).checked_mul(row + 1).ok_or(ImagePageError::TooLarge);
    }
    const STARTING_ROW: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
    const STARTING_COL: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
    const ROW_INC: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];
    const COL_INC: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];
    let mut total = 0usize;
    for pass in 0..7 {
        let pw = adam7_dim(width as usize, STARTING_COL[pass], COL_INC[pass]);
        let ph = adam7_dim(height as usize, STARTING_ROW[pass], ROW_INC[pass]);
        if pw == 0 || ph == 0 {
            continue;
        }
        let row = pw.checked_mul(bits_per_pixel).ok_or(ImagePageError::TooLarge)?.div_ceil(8);
        let pass_bytes = ph.checked_mul(row + 1).ok_or(ImagePageError::TooLarge)?;
        total = total.checked_add(pass_bytes).ok_or(ImagePageError::TooLarge)?;
    }
    Ok(total)
}

fn unfilter_pass(src: &[u8], rows: usize, row_bytes: usize, bpp: usize) -> Result<Vec<u8>, ImagePageError> {
    let mut out = vec![0u8; rows.checked_mul(row_bytes).ok_or(ImagePageError::TooLarge)?];
    for y in 0..rows {
        let in_off = y * (1 + row_bytes);
        let filter = src[in_off];
        let scan = &src[in_off + 1..in_off + 1 + row_bytes];
        let out_off = y * row_bytes;
        for x in 0..row_bytes {
            let a = if x >= bpp { out[out_off + x - bpp] } else { 0 };
            let b = if y > 0 { out[out_off - row_bytes + x] } else { 0 };
            let c = if y > 0 && x >= bpp { out[out_off - row_bytes + x - bpp] } else { 0 };
            out[out_off + x] = match filter {
                0 => scan[x],
                1 => scan[x].wrapping_add(a),
                2 => scan[x].wrapping_add(b),
                3 => scan[x].wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
                4 => scan[x].wrapping_add(paeth(a, b, c)),
                _ => return Err(ImagePageError::InvalidImage("unknown PNG filter")),
            };
        }
    }
    Ok(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (i32::from(a), i32::from(b), i32::from(c));
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

#[allow(clippy::too_many_arguments)]
fn write_png_pixel(
    row: &[u8],
    x: usize,
    bit_depth: u8,
    color_type: u8,
    palette: &[[u8; 3]],
    trns: &[u8],
    color_buf: &mut [u8],
    alpha_buf: &mut [u8],
    dst: usize,
    out_channels: usize,
) -> Result<(), ImagePageError> {
    match color_type {
        0 => {
            let (raw_val, g) = match bit_depth {
                1 => {
                    let v = (row[x / 8] >> (7 - (x % 8))) & 1;
                    (u16::from(v), if v != 0 { 255 } else { 0 })
                }
                2 => {
                    let v = (row[x / 4] >> (6 - 2 * (x % 4))) & 3;
                    (u16::from(v), v * 85)
                }
                4 => {
                    let v = (row[x / 2] >> (4 - 4 * (x % 2))) & 0x0F;
                    (u16::from(v), v * 17)
                }
                8 => (u16::from(row[x]), row[x]),
                16 => (u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]), row[x * 2]),
                _ => return Err(ImagePageError::InvalidImage("invalid gray bit depth")),
            };
            color_buf[dst] = g;
            if !alpha_buf.is_empty() {
                alpha_buf[dst] = if trns.len() >= 2 && raw_val == u16::from_be_bytes([trns[0], trns[1]]) {
                    0
                } else {
                    255
                };
            }
        }
        2 => {
            let (r, g, b, r16, g16, b16) = if bit_depth == 8 {
                let o = x * 3;
                (row[o], row[o + 1], row[o + 2], u16::from(row[o]), u16::from(row[o + 1]), u16::from(row[o + 2]))
            } else {
                let o = x * 6;
                (
                    row[o],
                    row[o + 2],
                    row[o + 4],
                    u16::from_be_bytes([row[o], row[o + 1]]),
                    u16::from_be_bytes([row[o + 2], row[o + 3]]),
                    u16::from_be_bytes([row[o + 4], row[o + 5]]),
                )
            };
            let o = dst * out_channels;
            color_buf[o] = r;
            color_buf[o + 1] = g;
            color_buf[o + 2] = b;
            if !alpha_buf.is_empty() {
                alpha_buf[dst] = if trns.len() >= 6
                    && r16 == u16::from_be_bytes([trns[0], trns[1]])
                    && g16 == u16::from_be_bytes([trns[2], trns[3]])
                    && b16 == u16::from_be_bytes([trns[4], trns[5]])
                {
                    0
                } else {
                    255
                };
            }
        }
        3 => {
            let idx = match bit_depth {
                1 => usize::from((row[x / 8] >> (7 - (x % 8))) & 1),
                2 => usize::from((row[x / 4] >> (6 - 2 * (x % 4))) & 3),
                4 => usize::from((row[x / 2] >> (4 - 4 * (x % 2))) & 0x0F),
                8 => usize::from(row[x]),
                _ => return Err(ImagePageError::InvalidImage("invalid palette bit depth")),
            };
            let rgb = *palette.get(idx).ok_or(ImagePageError::InvalidImage("PNG palette index out of range"))?;
            let o = dst * out_channels;
            color_buf[o] = rgb[0];
            color_buf[o + 1] = rgb[1];
            color_buf[o + 2] = rgb[2];
            if !alpha_buf.is_empty() {
                alpha_buf[dst] = trns.get(idx).copied().unwrap_or(255);
            }
        }
        4 => {
            let (g, a) = if bit_depth == 8 {
                (row[x * 2], row[x * 2 + 1])
            } else {
                (row[x * 4], row[x * 4 + 2])
            };
            color_buf[dst] = g;
            alpha_buf[dst] = a;
        }
        6 => {
            let (r, g, b, a) = if bit_depth == 8 {
                let o = x * 4;
                (row[o], row[o + 1], row[o + 2], row[o + 3])
            } else {
                let o = x * 8;
                (row[o], row[o + 2], row[o + 4], row[o + 6])
            };
            let o = dst * out_channels;
            color_buf[o] = r;
            color_buf[o + 1] = g;
            color_buf[o + 2] = b;
            alpha_buf[dst] = a;
        }
        _ => return Err(ImagePageError::InvalidImage("unsupported PNG color type")),
    }
    Ok(())
}

fn flate_compress(bytes: &[u8]) -> Result<Vec<u8>, ImagePageError> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes).map_err(|_| ImagePageError::InvalidImage("flate write failed"))?;
    enc.finish().map_err(|_| ImagePageError::InvalidImage("flate finish failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{BytesSource, IndexedReader};

    fn make_test_png(width: u32, height: u32, color_type: u8, raw_rows: &[u8]) -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut write_chunk = |kind: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(kind);
            hasher.update(data);
            out.extend_from_slice(&hasher.finalize().to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, color_type, 0, 0, 0]);
        write_chunk(b"IHDR", &ihdr);
        let compressed = flate_compress(raw_rows).unwrap();
        write_chunk(b"IDAT", &compressed);
        write_chunk(b"IEND", &[]);
        out
    }

    /// Builds a genuinely decodable Baseline DCT JPEG (SOI + optional EXIF + DQT + SOF0 + DHT DC/AC +
    /// 3-component SOS + exact valid Huffman-coded MCUs + EOI) where every MCU block encodes DC=0, AC=EOB
    /// (bit `0` for DC cat 0 + bit `0` for AC EOB = 2 zero bits per block, 6 zero bits per 3-component MCU).
    fn make_valid_baseline_jpeg(width: u16, height: u16, orient: Option<u16>) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        if let Some(o) = orient {
            let mut app1 = Vec::new();
            app1.extend_from_slice(b"Exif\0\0");
            app1.extend_from_slice(b"II");
            app1.extend_from_slice(&42u16.to_le_bytes());
            app1.extend_from_slice(&8u32.to_le_bytes());
            app1.extend_from_slice(&1u16.to_le_bytes());
            app1.extend_from_slice(&0x0112u16.to_le_bytes());
            app1.extend_from_slice(&3u16.to_le_bytes());
            app1.extend_from_slice(&1u32.to_le_bytes());
            app1.extend_from_slice(&o.to_le_bytes());
            app1.extend_from_slice(&0u16.to_le_bytes());
            app1.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&[0xFF, 0xE1]);
            out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&app1);
        }
        // DQT table 0 (8-bit precision, 64 ones)
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x00]);
        out.extend_from_slice(&[1u8; 64]);
        // SOF0: 8-bit, RGB (3 components, 1x1 sampling, DQT 0)
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 8]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
        // DHT DC table 0: 1-bit code `0` -> symbol 0 (DC diff = 0)
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
        // DHT AC table 0: 1-bit code `0` -> symbol 0 (EOB)
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
        // SOS: all 3 components using DC 0 / AC 0, Ss=0, Se=63, Ah/Al=0
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x00, 3, 0x00, 0, 63, 0]);
        let mcus = usize::from(width.div_ceil(8)) * usize::from(height.div_ceil(8));
        // Each MCU has 3 blocks × 2 zero bits = 6 zero bits; pad final partial byte with 1-bits per JPEG spec.
        let total_bits = mcus * 6;
        let full_bytes = total_bits / 8;
        let rem_bits = total_bits % 8;
        out.extend(std::iter::repeat_n(0x00u8, full_bytes));
        if rem_bits > 0 {
            out.push((1u8 << (8 - rem_bits)) - 1);
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    fn make_malformed_tableless_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 8]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 1, 1, 0, 0, 63, 0, 0x7F, 0xFF, 0xD9]);
        out
    }

    /// Failure: RGBA PNG fails to preserve alpha `/SMask` or produces an invalid PDF page.
    #[test]
    fn rgba_png_embeds_with_smask_and_median_page_size() {
        // 2x2 RGBA PNG with filter byte 0 per row and semi-transparent pixel.
        let rows = [0, 255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 0, 255, 255, 255, 255, 0, 0];
        let png = make_test_png(2, 2, 6, &rows);
        let res = image_bytes_to_pdf(&png, ImagePageFit::Median([595.28, 841.89])).unwrap();
        assert_eq!(res.page_size_pt, [595.28, 841.89]);
        let reader = IndexedReader::open(BytesSource::new(res.pdf_bytes.into())).unwrap();
        assert_eq!(reader.page_map().unwrap().len(), 1);
        // Verify SMask object 6 exists and is linked from image object 5.
        let img = reader.resolve_object((5, 0)).unwrap();
        let lopdf::Object::Stream(stream) = img else {
            panic!("expected image stream")
        };
        assert!(stream.dict.has(b"SMask"));
    }

    /// Failure (Astra M5 S16): streaming PNG tRNS decoding bleeds transparency from row 0 into opaque row 1.
    #[test]
    fn trns_png_preserves_exact_alpha_across_scanlines() {
        // 1x2 RGB PNG with tRNS key (0,0,0): row 0 is (0,0,0) -> alpha 0, row 1 is (255,255,255) -> alpha 255!
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut write_chunk = |kind: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(kind);
            hasher.update(data);
            out.extend_from_slice(&hasher.finalize().to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        write_chunk(b"IHDR", &ihdr);
        // RGB tRNS key = (0, 0, 0) as 3 big-endian u16s.
        write_chunk(b"tRNS", &[0, 0, 0, 0, 0, 0]);
        let raw_rows = [0u8, 0, 0, 0, 0, 255, 255, 255];
        write_chunk(b"IDAT", &flate_compress(&raw_rows).unwrap());
        write_chunk(b"IEND", &[]);

        let res = image_bytes_to_pdf(&out, ImagePageFit::Image).unwrap();
        let reader = IndexedReader::open(BytesSource::new(res.pdf_bytes.into())).unwrap();
        let lopdf::Object::Stream(smask) = reader.resolve_object((6, 0)).unwrap() else {
            panic!("expected SMask stream object 6");
        };
        let alpha = smask.decompressed_content().unwrap();
        assert_eq!(alpha, vec![0u8, 255u8], "row 0 must be transparent and row 1 must stay opaque");
    }

    /// Failure: JPEG with EXIF Orientation 6 (90° CW) swaps displayed dimensions and embeds via `/DCTDecode`.
    #[test]
    fn jpeg_exif_orientation_rotates_display_dimensions_and_passes_through_dct() {
        let jpg = make_valid_baseline_jpeg(400, 200, Some(6));
        let res = image_bytes_to_pdf(&jpg, ImagePageFit::Image).unwrap();
        assert_eq!(res.image_width_px, 200);
        assert_eq!(res.image_height_px, 400);
        assert_eq!(res.page_size_pt, [200.0, 400.0]);
        let reader = IndexedReader::open(BytesSource::new(res.pdf_bytes.into())).unwrap();
        assert_eq!(reader.page_map().unwrap().len(), 1);
    }

    /// Failure (S9 + S17): untrusted, malformed, tableless, truncated, or oversized images are rejected cleanly.
    #[test]
    fn rejects_unsupported_and_oversized_images_safely() {
        assert_eq!(
            image_bytes_to_pdf(b"not an image", ImagePageFit::Image).unwrap_err(),
            ImagePageError::UnsupportedFormat
        );
        // S17: tableless, single-component-scan 400x200 JPEG with 1 entropy byte MUST be rejected!
        let malformed = make_malformed_tableless_jpeg(400, 200);
        assert!(matches!(
            image_bytes_to_pdf(&malformed, ImagePageFit::Image),
            Err(ImagePageError::InvalidImage(_))
        ));
        let huge_jpg = make_malformed_tableless_jpeg(20_000, 100);
        assert_eq!(
            image_bytes_to_pdf(&huge_jpg, ImagePageFit::Image).unwrap_err(),
            ImagePageError::DimensionsOutOfRange
        );
        // S17: truncated valid baseline JPEG (missing final MCU bytes) must be rejected!
        let mut truncated = make_valid_baseline_jpeg(32, 32, None);
        let eoi = truncated.len() - 2;
        truncated.remove(eoi - 1);
        assert!(matches!(
            image_bytes_to_pdf(&truncated, ImagePageFit::Image),
            Err(ImagePageError::InvalidImage(_))
        ));
        let mut no_eoi = make_valid_baseline_jpeg(16, 16, None);
        no_eoi.truncate(no_eoi.len() - 2);
        assert!(matches!(image_bytes_to_pdf(&no_eoi, ImagePageFit::Image), Err(ImagePageError::InvalidImage(_))));
        // S17 (Round 3): progressive SOF2 JPEG with 1 entropy byte must be rejected cleanly.
        let mut prog = make_valid_baseline_jpeg(16, 16, None);
        if let Some(pos) = prog.windows(2).position(|w| w == [0xFF, 0xC0]) {
            prog[pos + 1] = 0xC2;
        }
        assert!(matches!(image_bytes_to_pdf(&prog, ImagePageFit::Image), Err(ImagePageError::InvalidImage(_))));
        // S9: PNG chunk with corrupted CRC must be rejected.
        let rows = [0, 255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 0, 255, 255, 255, 255, 0, 0];
        let mut bad_crc = make_test_png(2, 2, 6, &rows);
        bad_crc[30] ^= 0xFF;
        assert!(matches!(
            image_bytes_to_pdf(&bad_crc, ImagePageFit::Image),
            Err(ImagePageError::InvalidImage("PNG chunk CRC mismatch"))
        ));
    }
}
