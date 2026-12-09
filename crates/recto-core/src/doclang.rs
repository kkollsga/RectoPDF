//! Pure DocLang (`.dclg` / `.dclx`) sniffing and cache key helpers. No OS or thread calls.

use recto_platform::FileStamp;
use sha2::{Digest, Sha256};
use std::path::Path;

/// Version tag folded into every cached PDF filename so typography/compiler upgrades cleanly
/// invalidate stale cache entries without deleting user files.
pub const DOCLANG_RULES_TAG: &str = "recto-doclang/3-a4-typst0.15";

/// Value stored in [`crate::DocFacts::version`] for a DocLang document.
pub const DOCLANG_VERSION: &str = "doclang";

/// Whether `path` has a `.dclg` or `.dclx` extension (ASCII case-insensitive).
#[must_use]
pub fn has_doclang_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dclg") || ext.eq_ignore_ascii_case("dclx"))
}

/// Fast byte-prefix check: returns `false` immediately on any `%PDF-` file, and `true` for
/// DocLang XML (`.dclg` or `<doclang`) and `.dclx` ZIP/OPC archives.
#[must_use]
pub fn looks_like_doclang_head(head: &[u8], path: &Path) -> bool {
    // Fast path: every PDF starts with `%PDF-` (possibly after a small leading header within 1024 B).
    if head.starts_with(b"%PDF-") {
        return false;
    }
    // ZIP/OPC `.dclx` archive.
    if head.len() >= 4 && head[0..4] == [0x50, 0x4B, 0x03, 0x04] {
        return path.extension().and_then(|e| e.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("dclx"));
    }
    // Standalone `.dclg` XML (optional UTF-8 BOM + whitespace).
    let mut b = head;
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
    if b.starts_with(b"<doclang") {
        return true;
    }
    if b.starts_with(b"<?xml") {
        // Accept `<?xml ...>` if it carries `<doclang` in the sniff window or has a `.dclg` extension.
        let has_tag = b.windows(b"<doclang".len()).any(|w| w == b"<doclang");
        let is_dclg_ext = path.extension().and_then(|e| e.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("dclg"));
        return has_tag || is_dclg_ext;
    }
    false
}

/// Deterministic SHA-256 hex cache key for one file version under [`DOCLANG_RULES_TAG`].
#[must_use]
pub fn cache_key(stamp: FileStamp) -> String {
    let mut h = Sha256::new();
    h.update(DOCLANG_RULES_TAG.as_bytes());
    h.update(b"\0");
    h.update(stamp.device.to_le_bytes());
    h.update(stamp.inode.to_le_bytes());
    h.update(stamp.size.to_le_bytes());
    h.update(stamp.mtime_ns.to_le_bytes());
    let digest = h.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches PDF files being misidentified as DocLang or real `.dclg`/`.dclx` files being missed.
    #[test]
    fn sniffs_doclang_without_touching_pdfs() {
        assert!(!looks_like_doclang_head(b"%PDF-1.7\n...", Path::new("report.pdf")));
        assert!(!looks_like_doclang_head(b"%PDF-1.7\n...", Path::new("fake.dclg")));
        assert!(looks_like_doclang_head(b"<doclang version=\"0.11\">", Path::new("a.dclg")));
        assert!(looks_like_doclang_head(b"\xef\xbb\xbf  <doclang><text>hi</text></doclang>", Path::new("noext")));
        assert!(looks_like_doclang_head(b"<?xml version=\"1.0\"?><doclang>", Path::new("doc.xml")));
        assert!(looks_like_doclang_head(b"<?xml version=\"1.0\"?>\n<!-- comment -->", Path::new("doc.dclg")));
        assert!(!looks_like_doclang_head(b"<?xml version=\"1.0\"?><svg>", Path::new("pic.svg")));
        assert!(looks_like_doclang_head(&[0x50, 0x4B, 0x03, 0x04, 0x14, 0x00], Path::new("archive.dclx")));
        assert!(!looks_like_doclang_head(&[0x50, 0x4B, 0x03, 0x04, 0x14, 0x00], Path::new("word.docx")));
    }

    /// Catches cache key collisions across file modifications.
    #[test]
    fn cache_key_changes_when_file_stamp_changes() {
        let a = FileStamp {
            device: 1,
            inode: 42,
            size: 100,
            mtime_ns: 1_000_000_000,
        };
        let b = FileStamp { size: 101, ..a };
        assert_ne!(cache_key(a), cache_key(b));
        assert_eq!(cache_key(a).len(), 64);
    }
}
