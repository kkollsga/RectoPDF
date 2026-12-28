//! Journal line encoding, header inspection, and header version upgrades (split out of `record.rs` to keep file size bounded).

use super::{BaseLine, EditsRecord, JOURNAL_KIND, JournalHeader, JournalOp, MAX_JOURNAL_BYTES, MAX_PAGES, PAGE_BOX_JOURNAL_VERSION, RecordError, read_line};

/// One line of a journal: its checksum, then what it says. Each stands alone, so a crash that tears the last one costs that line and no other.
pub fn journal_line(json: &[u8]) -> Vec<u8> {
    let mut line = format!("{:08x} ", crc32fast::hash(json)).into_bytes();
    line.extend_from_slice(json);
    line.push(b'\n');
    line
}

/// A journal's lines for these operations.
pub fn journal_lines(ops: &[JournalOp]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ops.len() * 32);
    for op in ops {
        out.extend_from_slice(&journal_line(&serde_json::to_vec(op).unwrap_or_default()));
    }
    out
}

/// A new journal's beginning: its header, and a base if it's been compacted.
pub fn journal_start(header: &JournalHeader, base: Option<&EditsRecord>) -> Vec<u8> {
    let needed = base.map_or(header.version, crate::edit::instances::journal_version_for_record);
    let upgraded = (needed > header.version).then(|| JournalHeader {
        version: needed,
        ..header.clone()
    });
    let mut out = journal_line(&serde_json::to_vec(upgraded.as_ref().unwrap_or(header)).unwrap_or_default());
    if let Some(base) = base {
        let base = BaseLine { base: base.clone() };
        out.extend_from_slice(&journal_line(&serde_json::to_vec(&base).unwrap_or_default()));
    }
    out
}

/// **A journal's first line alone,** whole and of its checksum, as a header: what a launch reads of a list it keeps beside a tab to say whose it is, with
/// nothing past it read or replayed. `None` for anything else.
pub fn journal_header(bytes: &[u8]) -> Option<JournalHeader> {
    let (json, _) = read_line(bytes)?;
    serde_json::from_slice::<JournalHeader>(json)
        .ok()
        .filter(|header| header.format == JOURNAL_KIND && header.version > 0 && header.tab != 0 && header.path.fits())
}

/// Returns `prefix` with its header version upgraded to at least `min_version`, or `Ok(None)` if already
/// `>= min_version` (and within supported versions). Fails closed (`Err`) if the prefix exceeds bounds,
/// the header is missing/corrupt/invalid, or its version is newer than this build supports (SF3).
pub fn upgrade_journal_header(prefix: &[u8], min_version: u32) -> Result<Option<Vec<u8>>, RecordError> {
    if prefix.len() > MAX_JOURNAL_BYTES || min_version == 0 || min_version > PAGE_BOX_JOURNAL_VERSION {
        return Err(RecordError::Damaged("too large"));
    }
    let (json, used) = read_line(prefix).ok_or(RecordError::Damaged("no header"))?;
    let mut header: JournalHeader = serde_json::from_slice(json).map_err(|_| RecordError::Damaged("bad header"))?;
    if header.format != JOURNAL_KIND || header.version == 0 {
        return Err(RecordError::Damaged("another kind of file"));
    }
    if header.version > PAGE_BOX_JOURNAL_VERSION {
        return Err(RecordError::Newer(header.version));
    }
    if !header.path.fits() || header.tab == 0 || header.file_pages as usize > MAX_PAGES || header.base_seq > u64::MAX / 2 {
        return Err(RecordError::Damaged("a header that breaks a rule"));
    }
    if header.version >= min_version {
        return Ok(None);
    }
    header.version = min_version;
    let mut out = journal_line(&serde_json::to_vec(&header).map_err(|_| RecordError::Damaged("bad header"))?);
    out.extend_from_slice(&prefix[used..]);
    if out.len() > MAX_JOURNAL_BYTES {
        return Err(RecordError::Damaged("too large"));
    }
    Ok(Some(out))
}
