//! **Generated contents:** headings distillPDF found in a document, offered when the file's own contents are missing or look bad, and never in their place (owner, 2026-11-07: "dont modify the bad toc, but offer a generated toc using distillpdf").
//!
//! The helper `recto-headings` makes them and says them as one line in [`Generated::encode`]'s form. The session reads that line with [`Generated::decode`], the same reader as for the file kept on disk, so there's one parser to fuzz, and it treats both as hostile: what's in them came from a PDF, and the file sits in a folder something else may have touched.
//!
//! ```text
//! <root>/<path hash>.<key>.<owner>.sealed   One document's, written once, small and capped, sealed under that document's own key ([`crate::doc_seal`]); the owner is the key's id, in the clear, so a sweep lists and never reads. Older versions kept `<path hash>.<key>.json` in plain: they are never read, only removed.
//! ```
//!
//! **Keyed to what the file is,** by [`CorpusKey`], the same identity a search corpus has, so a replaced file never gets its old headings. The path's hash in the name is only so that a new version's write takes the old version's headings away. Nothing else in the name or the file says which file it was.
//!
//! **For the drive's sake** (SPEC §2's disk row): written once per version of a file, when someone asks, at most [`MAX_FILE_BYTES`], and never touched by reading. All of them together are held to [`MAX_FILES`] files, [`MAX_TOTAL_BYTES`] and [`MAX_AGE`], the oldest first, looked at whenever one's written.

pub mod visible;

use crate::corpus::{Cleared, CorpusKey};
use crate::doc_seal;
use recto_core::{NONE, Toc, TocLine, clean_line};
use recto_platform::find_key::FindKey;
use recto_platform::local;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use zeroize::Zeroizing;

/// What the file says it is.
pub const FORMAT: &str = "recto-generated-contents";
/// Bumped when a kept file would mean something else. An older one is then thrown away and made again when asked.
pub const VERSION: u64 = 1;
/// Most entries kept for one document. A real document's headings are a few hundred at most; past this it's a flood, and the list says it was cut.
pub const MAX_ENTRIES: usize = 4000;
/// Longest title, in bytes. A heading is a line, and anything longer is a paragraph taken for one.
pub const MAX_TITLE_BYTES: usize = 240;
/// Deepest nesting. distillPDF's levels go to six.
pub const MAX_DEPTH: u8 = 5;
/// A place on a page, as thousandths of its height from the top: the contents' own scale, as an entry's place becomes its `top` unchanged.
pub const PLACE_SCALE: u16 = recto_core::TOP_SCALE;
/// Largest file or helper answer read, which [`MAX_ENTRIES`] of [`MAX_TITLE_BYTES`] fit in with their JSON.
pub const MAX_FILE_BYTES: u64 = 1536 * 1024;
/// How many documents' contents are kept, how much room they take together, and how long one is kept since it was written.
pub const MAX_FILES: usize = 512;
pub const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_AGE: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// Most pages a document may claim. The same limit as the search corpus's.
pub const MAX_PAGES: u32 = crate::corpus::MAX_PAGES;

/// One heading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedEntry {
    /// 0 is the top level.
    pub depth: u8,
    /// Zero-based page in the file.
    pub page: u32,
    /// Where on its page, in thousandths of the page's height from the top.
    pub place: u16,
    /// Cleaned, never empty, and still the file's text: shown as text, never acted on.
    pub title: String,
}

/// A document's generated contents, and what was left out making them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Generated {
    /// The file's pages when they were made.
    pub pages: u32,
    pub entries: Vec<GeneratedEntry>,
    /// More headings were found than [`MAX_ENTRIES`].
    pub truncated: bool,
    /// Headings left out because their text looked hidden, by the render worker's check that draws the page.
    pub hidden_dropped: u32,
    /// Pages whose headings were left out because the check for hidden text couldn't run on them.
    pub pages_not_checked: u32,
    /// Pages distillPDF couldn't read, whose headings aren't here.
    pub pages_failed: u32,
}

/// Why a file or an answer wasn't believed. Only ever said in Rust's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bad(pub &'static str);

impl Generated {
    /// One line of JSON. Titles go through [`clean_line`] first, so nothing a file wrote can make a second line.
    pub fn encode(&self, key: CorpusKey) -> String {
        let entries: Vec<Value> = self
            .entries
            .iter()
            .map(|entry| json!([entry.depth, entry.page, entry.place, clean_line(&entry.title)]))
            .collect();
        json!({
            "format": FORMAT,
            "version": VERSION,
            "key": key.hex(),
            "pages": self.pages,
            "truncated": self.truncated,
            "hidden_dropped": self.hidden_dropped,
            "pages_not_checked": self.pages_not_checked,
            "pages_failed": self.pages_failed,
            "entries": entries,
        })
        .to_string()
    }

    /// Reads what [`Self::encode`] wrote, for `key` and nothing else, believing nothing it hasn't checked. A title that cleans to nothing goes, and so does an entry about a page the file doesn't have.
    pub fn decode(bytes: &[u8], key: CorpusKey) -> Result<Self, Bad> {
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(Bad("too_large"));
        }
        let value: Value = serde_json::from_slice(bytes).map_err(|_| Bad("not_json"))?;
        if value["format"] != FORMAT {
            return Err(Bad("not_this_format"));
        }
        if value["version"].as_u64() != Some(VERSION) {
            return Err(Bad("other_version"));
        }
        if value["key"].as_str() != Some(key.hex().as_str()) {
            return Err(Bad("other_file"));
        }
        let count = |name: &str| value[name].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or(Bad("bad_count"));
        let pages = count("pages")?;
        if pages == 0 || pages > MAX_PAGES {
            return Err(Bad("bad_pages"));
        }
        let Some(list) = value["entries"].as_array() else {
            return Err(Bad("no_entries"));
        };
        if list.len() > MAX_ENTRIES {
            return Err(Bad("too_many_entries"));
        }
        let mut entries = Vec::with_capacity(list.len());
        for item in list {
            let Some([depth, page, place, title]) = item.as_array().map(Vec::as_slice) else {
                return Err(Bad("bad_entry"));
            };
            let (Some(depth), Some(page), Some(place), Some(title)) = (depth.as_u64(), page.as_u64(), place.as_u64(), title.as_str()) else {
                return Err(Bad("bad_entry"));
            };
            if depth > u64::from(MAX_DEPTH) || place > u64::from(PLACE_SCALE) {
                return Err(Bad("bad_entry"));
            }
            if page >= u64::from(pages) {
                return Err(Bad("page_out_of_range"));
            }
            let title = short_title(title);
            if title.is_empty() {
                continue;
            }
            entries.push(GeneratedEntry {
                depth: depth as u8,
                page: page as u32,
                place: place as u16,
                title,
            });
        }
        Ok(Self {
            pages,
            entries,
            truncated: value["truncated"] == true,
            hidden_dropped: count("hidden_dropped").unwrap_or(0),
            pages_not_checked: count("pages_not_checked").unwrap_or(0),
            pages_failed: count("pages_failed").unwrap_or(0),
        })
    }

    /// As contents the sidebar and `recto contents` already know how to show. Depth never jumps by more than one below its parent, so the list nests the way it reads.
    pub fn toc(&self) -> Toc {
        let mut lines = Vec::with_capacity(self.entries.len());
        // The open parents: their depth in the file, their depth as shown, and where they are.
        let mut open: Vec<(u8, u8, u32)> = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            while open.last().is_some_and(|(raw, ..)| *raw >= entry.depth) {
                open.pop();
            }
            let depth = open.last().map_or(0, |(_, shown, _)| shown + 1);
            let parent = open.last().map_or(NONE, |(.., at)| *at);
            lines.push(TocLine {
                title: &entry.title,
                page: entry.page,
                parent,
                depth,
            });
            open.push((entry.depth, depth, u32::try_from(index).unwrap_or(NONE)));
        }
        let tops: Vec<u16> = self.entries.iter().map(|entry| entry.place).collect();
        Toc::from_lines(&lines, self.truncated).with_tops(&tops)
    }
}

/// A title cleaned and cut to [`MAX_TITLE_BYTES`] without splitting a character.
pub fn short_title(text: &str) -> String {
    let mut title = clean_line(text);
    if title.len() > MAX_TITLE_BYTES {
        let mut end = MAX_TITLE_BYTES;
        while !title.is_char_boundary(end) {
            end -= 1;
        }
        title.truncate(end);
    }
    title
}

/// The start of a kept file's name for this file: a hash of where it is, so a new version replaces the old. Not the path itself.
fn path_tag(path: &Path) -> String {
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let digest = Sha256::digest(real.as_os_str().as_encoded_bytes());
    digest[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What a kept file's name says. The old plain `<tag>.<key>.json` has no owner; the sealed `<tag>.<key>.<owner>.sealed` has the document's key id, in the clear, so a sweep lists and never reads.
struct Named<'a> {
    tag: &'a str,
    key: CorpusKey,
    owner: Option<[u8; 16]>,
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn owner_from_hex(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut owner = [0u8; 16];
    for (at, byte) in owner.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some(owner)
}

/// A name in the folder, if it's one of ours: either shape.
fn parse_name(name: &str) -> Option<Named<'_>> {
    let (stem, sealed) = match (name.strip_suffix(".json"), name.strip_suffix(".sealed")) {
        (Some(stem), _) => (stem, false),
        (_, Some(stem)) => (stem, true),
        _ => return None,
    };
    let mut parts = stem.split('.');
    let tag = parts.next()?;
    let key = CorpusKey::from_hex(parts.next()?)?;
    let owner = if sealed { Some(owner_from_hex(parts.next()?)?) } else { None };
    if parts.next().is_some() || tag.len() != 16 || !tag.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(Named { tag, key, owner })
}

fn sealed_name(path: &Path, key: CorpusKey, owner: &[u8; 16]) -> String {
    format!("{}.{}.{}.sealed", path_tag(path), key.hex(), hex_of(owner))
}

/// Whether a name in the folder is one of ours, so nothing else is ever removed. Both the old plain names (which are only ever removed) and the sealed ones.
fn is_ours(name: &str) -> bool {
    parse_name(name).is_some()
}

/// The kept contents for this version of this file, if they're there and hold up under this document's key. One that doesn't is removed, which only costs making it again. Only sealed names are read: an old plain one is never believed.
///
/// **An accepted deleter, not counted by a removal's quiescence** (`docs/design/removal.md` §10, "Step 4b-2b as built"). It only unlinks a file of its own name that failed to read, open or
/// decode, in a folder it checked private, and never writes. The purge counts a name already gone as `already_gone` (held by
/// `a_contents_name_gone_by_pass_two_is_already_gone_and_the_step_is_ok`), and the last listing only gets easier. Counting it would put an `Indexing` and a `CacheUse` into
/// `Generating::find`'s callers for no change in what the purge can see. In another process, the caches lease already excludes it.
pub fn read(root: &Path, path: &Path, key: CorpusKey, doc: &FindKey) -> Option<Generated> {
    let owner = doc.document()?;
    if local::check_private_dir(root).is_err() {
        return None;
    }
    let file = root.join(sealed_name(path, key, owner));
    match local::read_private_file(&file, MAX_FILE_BYTES + doc_seal::OVERHEAD as u64) {
        Ok(Some(bytes)) => {
            let mut blob = Zeroizing::new(bytes);
            let plain = doc_seal::open(doc, doc_seal::Purpose::Contents, key.as_bytes(), &mut blob)
                .ok()
                .map(|range| &blob[range]);
            match plain.map(|plain| Generated::decode(plain, key)) {
                Some(Ok(generated)) => Some(generated),
                _ => {
                    let _ = fs::remove_file(&file);
                    None
                }
            }
        }
        Ok(None) => None,
        Err(_) => {
            let _ = fs::remove_file(&file);
            None
        }
    }
}

/// Keeps a document's contents sealed under its key, in one step, and takes away any kept for an older version of the same file, old names and new. Then the folder's held to its limits.
///
/// # Errors
///
/// When the line is over [`MAX_FILE_BYTES`], the key has no document, or the file can't be written.
pub fn write(root: &Path, path: &Path, key: CorpusKey, doc: &FindKey, generated: &Generated) -> io::Result<()> {
    local::ensure_private_dir(root)?;
    let _ = local::exclude_from_backups(root);
    let line = Zeroizing::new(generated.encode(key).into_bytes());
    if line.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "larger than it may be"));
    }
    let owner = doc.document().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no document's key"))?;
    let name = sealed_name(path, key, owner);
    let blob = doc_seal::seal(doc, doc_seal::Purpose::Contents, key.as_bytes(), &line)?;
    local::write_private_file(&root.join(&name), &blob)?;
    let tag = path_tag(path);
    for entry in fs::read_dir(root)?.flatten() {
        let Some(other) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if other != name && parse_name(&other).is_some_and(|named| named.tag == tag) {
            let _ = fs::remove_file(entry.path());
        }
    }
    evict(root, Some(&name));
    Ok(())
}

/// Whether a plain `.json` contents file of ours may be in `root`, which `remove_unheld` would remove: one capped listing, stopping at the first, no reads and no key.
pub fn plain_may_be_there(root: &Path) -> bool {
    let Ok(listing) = fs::read_dir(root) else { return false };
    listing
        .flatten()
        .take(MAX_FILES * 8)
        .any(|entry| entry.file_name().to_str().and_then(parse_name).is_some_and(|named| named.owner.is_none()))
}

/// One listing, no reads: every plain `.json` of ours, and every `.sealed` whose owner `holds` says isn't held (`Some(false)`). `None` keeps it. Says how many went.
pub fn remove_unheld(root: &Path, holds: impl Fn(&[u8; 16]) -> Option<bool>) -> u32 {
    let Ok(listing) = fs::read_dir(root) else { return 0 };
    let mut removed = 0;
    // A folder past any sane count is looked at no further, as `evict` does: the rest goes at a later sweep.
    for entry in listing.flatten().take(MAX_FILES * 8) {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(named) = parse_name(&name) else { continue };
        let go = match named.owner {
            None => true,
            Some(owner) => holds(&owner) == Some(false),
        };
        if go && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Takes away everything kept for a file, every version that's still there, and says how many went and how many couldn't be removed, whose headings are still on disk.
///
/// Kept under this path's tag, or under any `keys` (the versions the file is known to have had, as the search index finds them), whatever tag: contents kept while the file was somewhere else are still its own. Decided by the name alone, no file is opened.
pub fn clear(root: &Path, path: &Path, keys: &[CorpusKey]) -> Cleared {
    let tag = format!("{}.", path_tag(path));
    remove_ours(root, |name| {
        name.starts_with(&tag) || parse_name(name).is_some_and(|named| keys.contains(&named.key))
    })
}

/// Takes away every document's kept contents: `recto index clear --all`. Only files named as ours, so nothing else in the folder is touched.
pub fn clear_all(root: &Path) -> Cleared {
    remove_ours(root, |_| true)
}

fn remove_ours(root: &Path, which: impl Fn(&str) -> bool) -> Cleared {
    let mut report = Cleared::default();
    let listing = match fs::read_dir(root) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return report,
        Err(error) => {
            report.note(Err(error));
            return report;
        }
    };
    for entry in listing.flatten() {
        if entry.file_name().to_str().is_some_and(|name| is_ours(name) && which(name)) {
            report.note(fs::remove_file(entry.path()));
        }
    }
    report
}

/// Holds the folder to [`MAX_FILES`], [`MAX_TOTAL_BYTES`] and [`MAX_AGE`], the oldest first, never removing `keep`. Only files named as ours are looked at.
pub fn evict(root: &Path, keep: Option<&str>) -> u32 {
    let Ok(listing) = fs::read_dir(root) else { return 0 };
    let mut files: Vec<(SystemTime, u64, PathBuf, bool)> = Vec::new();
    for entry in listing.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_ours(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        files.push((
            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            meta.len(),
            entry.path(),
            keep == Some(name.as_str()),
        ));
        // A folder past any sane count is looked at no further: what's here is enough to go on.
        if files.len() > MAX_FILES * 8 {
            break;
        }
    }
    files.sort_by_key(|(when, ..)| *when);
    let now = SystemTime::now();
    let mut total: u64 = files.iter().map(|(_, bytes, ..)| *bytes).sum();
    let mut count = files.len();
    let mut removed = 0;
    for (when, bytes, path, kept) in &files {
        let old = now.duration_since(*when).is_ok_and(|age| age > MAX_AGE);
        if *kept || !(old || count > MAX_FILES || total > MAX_TOTAL_BYTES) {
            continue;
        }
        if fs::remove_file(path).is_ok() {
            removed += 1;
            count -= 1;
            total = total.saturating_sub(*bytes);
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> CorpusKey {
        CorpusKey::from_hex(&format!("{byte:02x}").repeat(32)).unwrap()
    }

    /// A document's key, of id `[7; 16]`.
    fn doc() -> FindKey {
        FindKey::for_document(&FindKey::for_tests(1), [7; 16], &[9; 32]).unwrap()
    }

    fn sample() -> Generated {
        Generated {
            pages: 10,
            entries: vec![
                GeneratedEntry {
                    depth: 0,
                    page: 0,
                    place: 100,
                    title: "Introduction".into(),
                },
                GeneratedEntry {
                    depth: 1,
                    page: 1,
                    place: 0,
                    title: "Background".into(),
                },
                GeneratedEntry {
                    depth: 3,
                    page: 2,
                    place: 500,
                    title: "A deep one".into(),
                },
                GeneratedEntry {
                    depth: 0,
                    page: 9,
                    place: 1000,
                    title: "Appendix".into(),
                },
            ],
            ..Generated::default()
        }
    }

    /// Failure: what's written can't be read back the same, so every look makes them again, or a kept file answers for another version of the file.
    #[test]
    fn what_is_written_reads_back_for_its_own_key_only() {
        let line = sample().encode(key(1));
        assert!(!line.contains('\n'));
        assert_eq!(Generated::decode(line.as_bytes(), key(1)), Ok(sample()));
        assert_eq!(Generated::decode(line.as_bytes(), key(2)), Err(Bad("other_file")));
    }

    /// Failure: a forged or damaged file is believed: a page past the end sends the reader nowhere, a huge depth or count sizes something, or a title carries a second line or invisible characters into the sidebar.
    #[test]
    fn a_forged_file_is_refused_or_cleaned() {
        let good: Value = serde_json::from_str(&sample().encode(key(1))).unwrap();
        let with = |field: &str, value: Value| {
            let mut forged = good.clone();
            forged[field] = value;
            Generated::decode(forged.to_string().as_bytes(), key(1))
        };
        assert!(with("pages", json!(0)).is_err());
        assert!(with("pages", json!(u64::MAX)).is_err());
        assert!(with("version", json!(VERSION + 1)).is_err());
        assert!(with("entries", json!([[0, 10, 0, "past the end"]])).is_err());
        assert!(with("entries", json!([[200, 1, 0, "too deep"]])).is_err());
        assert!(with("entries", json!([[0, 1, 1001, "below the page"]])).is_err());
        assert!(with("entries", json!([[0, 1, 0]])).is_err());
        assert!(with("entries", json!(vec![json!([0, 1, 0, "x"]); MAX_ENTRIES + 1])).is_err());
        let cleaned = with("entries", json!([[0, 1, 0, "Line one\nline two\u{200B}\u{E0041}"], [0, 2, 0, " \u{200B} "]])).unwrap();
        assert_eq!(cleaned.entries.len(), 1, "a title that cleans to nothing goes");
        assert_eq!(cleaned.entries[0].title, "Line one line two");
        let long = with("entries", json!([[0, 1, 0, "é".repeat(400)]])).unwrap();
        assert!(long.entries[0].title.len() <= MAX_TITLE_BYTES);
        assert!(Generated::decode(&vec![b' '; MAX_FILE_BYTES as usize + 1], key(1)).is_err());
        assert!(Generated::decode(b"{\"format\":", key(1)).is_err());
    }

    /// Failure: a heading two levels under its parent shows as a jump in the sidebar, or hangs under the wrong section.
    #[test]
    fn depth_never_jumps_and_parents_are_the_heading_above() {
        let toc = sample().toc();
        let depths: Vec<u8> = toc.entries().iter().map(|entry| entry.depth).collect();
        assert_eq!(depths, [0, 1, 2, 0]);
        let parents: Vec<u32> = toc.entries().iter().map(|entry| entry.parent).collect();
        assert_eq!(parents, [NONE, 0, 1, NONE]);
        // A list that starts deep starts at the top.
        let deep = Generated {
            pages: 3,
            entries: vec![
                GeneratedEntry {
                    depth: 4,
                    page: 0,
                    place: 0,
                    title: "Deep".into(),
                },
                GeneratedEntry {
                    depth: 2,
                    page: 1,
                    place: 0,
                    title: "Less deep".into(),
                },
            ],
            ..Generated::default()
        };
        let depths: Vec<u8> = deep.toc().entries().iter().map(|entry| entry.depth).collect();
        assert_eq!(depths, [0, 0]);
    }

    /// Failure: a new version of a file leaves the old version's headings on disk, a forged file in the folder is used, or the folder grows past its limits, or something not ours is removed.
    #[test]
    fn a_new_version_replaces_the_old_and_the_folder_keeps_to_its_limits() {
        let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-generated-");
        local::ensure_private_dir(&temp).unwrap();
        let root = temp.join("contents.noindex");
        let pdf = temp.join("a.pdf");
        fs::write(&pdf, b"%PDF-1.7").unwrap();
        write(&root, &pdf, key(1), &doc(), &sample()).unwrap();
        assert_eq!(read(&root, &pdf, key(1), &doc()), Some(sample()));
        write(&root, &pdf, key(2), &doc(), &sample()).unwrap();
        assert_eq!(read(&root, &pdf, key(1), &doc()), None, "the old version's headings went");
        assert_eq!(read(&root, &pdf, key(2), &doc()), Some(sample()));
        // Forged in place: thrown away, and not believed.
        let name = root.join(sealed_name(&pdf, key(2), &[7; 16]));
        local::write_private_file(&name, b"{\"format\":\"recto-generated-contents\"}").unwrap();
        assert_eq!(read(&root, &pdf, key(2), &doc()), None);
        assert!(!name.exists());
        // Something of someone else's is never looked at. The folder's filled past its count by placing files as `write` names them, oldest first, so the
        // one `write` after that holds it to its limit: a `write` for each cost 517 listings of a growing folder (3.7 s on CI).
        fs::write(root.join("notes.txt"), b"keep me").unwrap();
        let line = sample().encode(key(3));
        let placed: Vec<PathBuf> = (0..(MAX_FILES + 5))
            .map(|n| {
                let placed = root.join(sealed_name(&temp.join(format!("{n}.pdf")), key((n % 250) as u8), &[7; 16]));
                fs::write(&placed, line.as_bytes()).unwrap();
                placed
            })
            .collect();
        let newest = temp.join("newest.pdf");
        fs::write(&newest, b"%PDF").unwrap();
        write(&root, &newest, key(4), &doc(), &sample()).unwrap();
        let ours = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(is_ours))
            .count();
        assert!(ours <= MAX_FILES, "{ours} kept");
        assert!(!placed[0].exists(), "the oldest goes first");
        assert_eq!(read(&root, &newest, key(4), &doc()), Some(sample()), "and never the one just written");
        assert!(root.join("notes.txt").exists());
        let _ = fs::remove_dir_all(&temp);
    }

    /// Failure: `recto index clear` leaves a document's generated contents on disk, heading text from the file, though it says it removes the copy of documents' text; or clearing one file takes another's, or something in the folder that isn't ours.
    #[test]
    fn clearing_takes_one_files_contents_or_all_and_nothing_else() {
        let temp = recto_testpdf::TempDir::new("recto-generated-clear-");
        let root = temp.join("generated");
        let (one, two) = (temp.join("one.pdf"), temp.join("two.pdf"));
        local::ensure_private_dir(&temp).unwrap();
        fs::write(&one, b"%PDF").unwrap();
        fs::write(&two, b"%PDF").unwrap();
        write(&root, &one, key(1), &doc(), &sample()).unwrap();
        write(&root, &two, key(2), &doc(), &sample()).unwrap();
        fs::write(root.join("notes.txt"), b"not ours").unwrap();
        assert_eq!(clear(&root, &one, &[]).cleared, 1);
        assert!(read(&root, &one, key(1), &doc()).is_none());
        assert!(read(&root, &two, key(2), &doc()).is_some(), "another file's stay");
        assert_eq!(clear(&root, &one, &[]), Cleared::default(), "nothing left to take");
        let all = clear_all(&root);
        assert_eq!((all.cleared, all.failed), (1, 0));
        assert!(read(&root, &two, key(2), &doc()).is_none());
        assert!(root.join("notes.txt").exists(), "only ours are removed");
        assert_eq!(clear_all(&temp.join("never made")), Cleared::default());
        let _ = fs::remove_dir_all(&temp);
    }

    /// Failure: a file that was renamed or moved keeps its old generated contents (heading text from the file) after `recto index clear`, since they sit under the old path's tag; or the clear by key takes another document's contents.
    #[test]
    fn clearing_also_takes_contents_kept_under_an_older_path_for_the_files_versions() {
        let temp = recto_testpdf::TempDir::new("recto-generated-clear-old-");
        let root = temp.join("generated");
        let (old, now, other) = (temp.join("old.pdf"), temp.join("now.pdf"), temp.join("other.pdf"));
        for path in [&old, &now, &other] {
            local::ensure_private_dir(&temp).unwrap();
            fs::write(path, b"%PDF").unwrap();
        }
        write(&root, &old, key(1), &doc(), &sample()).unwrap();
        write(&root, &now, key(3), &doc(), &sample()).unwrap();
        write(&root, &other, key(9), &doc(), &sample()).unwrap();
        let report = clear(&root, &now, &[key(1), key(3)]);
        assert_eq!((report.cleared, report.failed), (2, 0), "key 1 under the old path, key 3 under this one");
        assert!(
            read(&root, &old, key(1), &doc()).is_none(),
            "the older path's contents for a known key are gone"
        );
        assert!(read(&root, &now, key(3), &doc()).is_none());
        assert!(read(&root, &other, key(9), &doc()).is_some(), "another document's stay");
        let _ = fs::remove_dir_all(&temp);
    }

    /// Failure: a kept file copied to another version's name (another corpus key) is believed there, so one version of a file shows another's headings. Seed: `bind` empty.
    #[test]
    fn contents_copied_to_another_versions_name_dont_open() {
        let temp = recto_testpdf::TempDir::new("recto-generated-bind-");
        let root = temp.join("contents.noindex");
        let pdf = temp.join("a.pdf");
        fs::write(&pdf, b"%PDF").unwrap();
        write(&root, &pdf, key(1), &doc(), &sample()).unwrap();
        let (from, to) = (root.join(sealed_name(&pdf, key(1), &[7; 16])), root.join(sealed_name(&pdf, key(2), &[7; 16])));
        assert!(!fs::read(&from).unwrap().windows(12).any(|w| w == b"Introduction"), "kept sealed");
        // The seal alone refuses it: `decode` also checks the corpus key, so the seal's own bind is asked directly.
        let mut moved = fs::read(&from).unwrap();
        assert!(doc_seal::open(&doc(), doc_seal::Purpose::Contents, key(2).as_bytes(), &mut moved.clone()).is_err());
        assert!(
            doc_seal::open(&doc(), doc_seal::Purpose::Contents, key(1).as_bytes(), &mut moved).is_ok(),
            "bound to its own corpus key"
        );
        fs::rename(&from, &to).unwrap();
        assert_eq!(read(&root, &pdf, key(2), &doc()), None);
        assert!(!to.exists(), "and the copy that doesn't open is removed");
    }

    /// Failure: the sweep keeps a plain file of an earlier version, removes a document's contents whose key is held or unknown, or takes something that isn't ours. (That it only lists and never reads can't be seen from here: the files hold one byte, so a reader would find nothing to refuse.) Seed: `holds` not asked.
    #[test]
    fn remove_unheld_takes_plain_and_unheld_and_keeps_the_rest() {
        let temp = recto_testpdf::TempDir::new("recto-generated-unheld-");
        let root = temp.join("contents.noindex");
        local::ensure_private_dir(&temp).unwrap();
        local::ensure_private_dir(&root).unwrap();
        let name = |n: u8, owner: u8| root.join(sealed_name(&temp.join(format!("{n}.pdf")), key(n), &[owner; 16]));
        let plain = root.join(format!("{}.{}.json", path_tag(&temp.join("p.pdf")), key(5).hex()));
        for file in [&plain, &name(1, 1), &name(2, 2), &name(3, 3)] {
            fs::write(file, b"x").unwrap();
        }
        fs::write(root.join("notes.txt"), b"not ours").unwrap();
        let holds = |id: &[u8; 16]| match id[0] {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        };
        assert_eq!(remove_unheld(&root, holds), 2);
        assert!(!plain.exists() && !name(2, 2).exists());
        assert!(name(1, 1).exists() && name(3, 3).exists() && root.join("notes.txt").exists());
    }

    /// Failure: the launch cleanup starts for nothing (an empty or missing folder, sealed names only) and costs a thread at every start, or it misses a plain file among sealed ones and the contents stay readable. Seed: the owner test dropped (true for sealed too) or always false.
    #[test]
    fn plain_may_be_there_is_true_only_with_a_plain_name() {
        let temp = recto_testpdf::TempDir::new("recto-generated-maybe-");
        let root = temp.join("contents.noindex");
        assert!(!plain_may_be_there(&root), "a missing folder");
        local::ensure_private_dir(&temp).unwrap();
        local::ensure_private_dir(&root).unwrap();
        assert!(!plain_may_be_there(&root), "an empty folder");
        fs::write(root.join(sealed_name(&temp.join("a.pdf"), key(1), &[1; 16])), b"x").unwrap();
        fs::write(root.join("notes.txt"), b"not ours").unwrap();
        assert!(!plain_may_be_there(&root), "sealed names and a stranger only");
        fs::write(root.join(format!("{}.{}.json", path_tag(&temp.join("p.pdf")), key(5).hex())), b"x").unwrap();
        assert!(plain_may_be_there(&root), "one plain name among the rest");
    }
}
