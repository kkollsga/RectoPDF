//! Hardened reader for standalone `.dclg` XML files and `.dclx` OPC/ZIP archives.

use crate::limits::Limits;
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

/// Result of unpacking a `.dclg` or `.dclx` byte buffer.
#[derive(Clone, Debug)]
pub struct LoadedPackage {
    pub xml: String,
    /// Normalized archive-relative asset paths (e.g. `assets/fig1.png`) → raw bytes.
    pub assets: BTreeMap<String, Vec<u8>>,
    pub is_archive: bool,
}

/// Why an untrusted `.dclg`/`.dclx` failed to unpack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveError {
    InputTooLarge,
    NotDocLang,
    BadArchive(&'static str),
    TooManyEntries,
    EntryTooLarge,
    TotalTooLarge,
    ZipBomb,
    UnsafePath,
    SymlinkEntry,
    MissingDocumentXml,
    InvalidUtf8,
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InputTooLarge => write!(f, "DocLang input exceeds size limit"),
            Self::NotDocLang => write!(f, "file is not a DocLang document or archive"),
            Self::BadArchive(msg) => write!(f, "malformed DocLang archive: {msg}"),
            Self::TooManyEntries => write!(f, "DocLang archive has too many entries"),
            Self::EntryTooLarge => write!(f, "DocLang archive entry exceeds size limit"),
            Self::TotalTooLarge => write!(f, "DocLang archive uncompressed size exceeds limit"),
            Self::ZipBomb => write!(f, "DocLang archive compression ratio exceeds limit"),
            Self::UnsafePath => write!(f, "DocLang archive contains an unsafe entry path"),
            Self::SymlinkEntry => write!(f, "DocLang archive contains a symbolic link"),
            Self::MissingDocumentXml => write!(f, "DocLang archive has no document.xml"),
            Self::InvalidUtf8 => write!(f, "DocLang XML is not valid UTF-8"),
        }
    }
}

impl std::error::Error for ArchiveError {}

/// Returns true if the leading bytes look like a ZIP/OPC archive (`PK\x03\x04`).
pub fn looks_like_zip(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[0..4] == [0x50, 0x4B, 0x03, 0x04]
}

/// Returns true if the leading bytes look like a standalone DocLang XML file.
pub fn looks_like_doclang_xml(bytes: &[u8]) -> bool {
    let trimmed = strip_bom_and_ws(bytes);
    trimmed.starts_with(b"<doclang") || trimmed.starts_with(b"<?xml")
}

fn strip_bom_and_ws(mut b: &[u8]) -> &[u8] {
    if b.starts_with(&[0xEF, 0xBB, 0xBF]) {
        b = &b[3..];
    }
    while let Some((&first, rest)) = b.split_first() {
        if first.is_ascii_whitespace() {
            b = rest;
        } else {
            break;
        }
    }
    b
}

/// Normalizes an archive-relative path, rejecting absolute paths, `..`, backslashes, and NULs.
pub fn normalize_archive_path(raw: &str) -> Result<String, ArchiveError> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') || raw.contains('\0') {
        return Err(ArchiveError::UnsafePath);
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => continue,
            ".." => return Err(ArchiveError::UnsafePath),
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(ArchiveError::UnsafePath);
    }
    Ok(parts.join("/"))
}

/// Unpacks raw `.dclg` XML or `.dclx` ZIP bytes under `limits`.
pub fn load_package(bytes: &[u8], limits: &Limits) -> Result<LoadedPackage, ArchiveError> {
    if bytes.len() > limits.max_input_bytes {
        return Err(ArchiveError::InputTooLarge);
    }
    if looks_like_zip(bytes) {
        return load_dclx(bytes, limits);
    }
    if looks_like_doclang_xml(bytes) {
        if bytes.len() > limits.max_xml_bytes {
            return Err(ArchiveError::EntryTooLarge);
        }
        let s = std::str::from_utf8(bytes).map_err(|_| ArchiveError::InvalidUtf8)?;
        let s = s.strip_prefix('\u{feff}').unwrap_or(s);
        return Ok(LoadedPackage {
            xml: s.to_owned(),
            assets: BTreeMap::new(),
            is_archive: false,
        });
    }
    Err(ArchiveError::NotDocLang)
}

fn load_dclx(bytes: &[u8], limits: &Limits) -> Result<LoadedPackage, ArchiveError> {
    let cursor = Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|_| ArchiveError::BadArchive("invalid zip"))?;
    if archive.len() > limits.max_zip_entries {
        return Err(ArchiveError::TooManyEntries);
    }

    let mut total_extracted: usize = 0;
    let mut document_xml: Option<String> = None;
    let mut assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|_| ArchiveError::BadArchive("entry read failed"))?;
        if entry.is_symlink() {
            return Err(ArchiveError::SymlinkEntry);
        }
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().to_owned();
        let norm = normalize_archive_path(&raw_name)?;

        // Decide whether this entry is needed (document.xml or image assets).
        let is_doc = norm == "document.xml" || (document_xml.is_none() && norm.ends_with(".dclg"));
        let is_asset = is_supported_asset(&norm);
        if !is_doc && !is_asset {
            continue;
        }

        let max_for_entry = if is_doc { limits.max_xml_bytes } else { limits.max_zip_entry_bytes };
        let declared = usize::try_from(entry.size()).unwrap_or(usize::MAX);
        if declared > max_for_entry {
            return Err(ArchiveError::EntryTooLarge);
        }
        let compressed = usize::try_from(entry.compressed_size()).unwrap_or(0);

        // Read bounded (+1 byte sentinel to catch lying ZIP headers).
        let cap = max_for_entry.min(limits.max_zip_total_bytes.saturating_sub(total_extracted));
        let mut buf = Vec::with_capacity(declared.min(cap).min(256 * 1024));
        let mut limited = (&mut entry).take((cap as u64).saturating_add(1));
        limited.read_to_end(&mut buf).map_err(|_| ArchiveError::BadArchive("decompression failed"))?;

        if buf.len() > max_for_entry {
            return Err(ArchiveError::EntryTooLarge);
        }
        total_extracted = total_extracted.checked_add(buf.len()).ok_or(ArchiveError::TotalTooLarge)?;
        if total_extracted > limits.max_zip_total_bytes {
            return Err(ArchiveError::TotalTooLarge);
        }
        if buf.len() > 64 * 1024 && (compressed == 0 || buf.len() / compressed > limits.max_zip_ratio) {
            return Err(ArchiveError::ZipBomb);
        }

        if is_doc {
            let s = String::from_utf8(buf).map_err(|_| ArchiveError::InvalidUtf8)?;
            let s = s.strip_prefix('\u{feff}').unwrap_or(&s).to_owned();
            document_xml = Some(s);
        } else {
            assets.insert(norm, buf);
        }
    }

    let xml = document_xml.ok_or(ArchiveError::MissingDocumentXml)?;
    Ok(LoadedPackage { xml, assets, is_archive: true })
}

fn is_supported_asset(norm_path: &str) -> bool {
    let lower = norm_path.to_ascii_lowercase();
    (lower.starts_with("assets/") || lower.starts_with("pages/"))
        && (lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".gif")
            || lower.ends_with(".svg")
            || lower.ends_with(".webp"))
}
