//! **A key for each document's speed copies, and the file that keeps them** (the simpler removal, S3: owner, 2026-11-29, "important that a rectopdf instance that has crashed cannot mark files active for ever"). This module is the pure half: the format, the table and its rules. It does no I/O and spawns no thread; the store that reads and writes the file is `recto_control::doc_keys`.
//!
//! **Not wired yet** (the simpler removal, S3): S4 puts the page text under these keys and S5 the contents and sleep files. Nothing calls this in production.
//!
//! **The idea.** Every copy a document leaves in the caches (Find's page text, generated contents, an idle tab's facts) is to be sealed under a random key of that document's own. The keys are kept in one small file, wrapped under the Find key that already lives in the Keychain. Marking a document's copies for deletion is then forgetting its key: what was sealed can't be opened by anyone, even before it's been swept off the disk.
//!
//! **The file** (all integers little-endian):
//!
//! ```text
//! MAGIC "RKEYS\0v1" (8) | salt (32, fresh at every write) | nonce (12, fresh at every write) | ciphertext of the body | tag (16)
//!   associated data = the first 52 bytes (magic, salt, nonce)
//!   wrap key        = HKDF-SHA256(ikm = the Find key, salt, info = "recto document keys v1\0")
//! body = count (u16), then `count` entries of 84 bytes, sorted by path hash, ascending:
//!   path hash (16) | dev (u64) | ino (u64) | key id (16) | key (32) | made (u32, days since 1970)
//! ```
//!
//! **What reads.** A body is believed only when its length is `2 + count * 84`, `count` is within the cap, path hashes are strictly increasing (so none repeats), and no key id repeats. A file past the cap, or too short to hold a tag, is damaged; another magic is not ours; a tag that fails is damaged. Every length is checked before any work is done with the bytes.
//!
//! **Keys held, and what is wiped.** Each key is a [`zeroize::Zeroizing`] array, so it's overwritten where it's dropped; an [`Entry`] isn't `Clone` and its `Debug` prints no key; the body's plain bytes are overwritten once they've been parsed or written; a [`Table`]'s `Drop` wipes every entry and the spare room of its `Vec`; every change rebuilds the `Vec` into a new one of the size it needs (never the cap) and wipes the old buffer whole, so no shifted or grown copy is left behind; the random bytes of a new key are drawn into a wiped array. **Not wiped:** the copies a key has in registers and on the stack while it's being moved or handed to the closure (and the cipher's own key schedule, `aes-gcm`'s `zeroize` covers it when the cipher drops), and the file's ciphertext. As the seal's notes say, a process that can read this one's memory has the Find key anyway.
//!
//! **A bound key is refused everywhere.** A key bound to one corpus (the helper's) neither seals nor opens a table: [`decode`] says [`Unread::NotASessionKey`], and [`encode`] refuses, before anything is derived from it.
//!
//! **Cost (rule 1).** The file is at most [`MAX_FILE_BYTES`] (86,086 bytes). In memory a table is its entries, [`MAX_ENTRIES`] at most, each [`std::mem::size_of`]`::<`[`Entry`]`>()` bytes (88 in memory, 84 on the disk), and nothing per tab.

use hkdf::Hkdf;
use recto_platform::find_key::FindKey;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};

const MAGIC: &[u8; 8] = b"RKEYS\0v1";
const SALT_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
/// Magic, salt and nonce: what's read before the ciphertext, and the associated data.
pub const HEADER_BYTES: usize = 52;
/// One entry in the body.
pub const ENTRY_BYTES: usize = PATH_LEN + DEV_LEN + INO_LEN + ID_LEN + KEY_LEN + MADE_LEN;
// The entry's fields, in the order they're written. Every offset below is these added up, so the sizes can't disagree.
const PATH_LEN: usize = 16;
const DEV_LEN: usize = 8;
const INO_LEN: usize = 8;
const ID_LEN: usize = 16;
const KEY_LEN: usize = 32;
const MADE_LEN: usize = 4;
const DEV_AT: usize = PATH_LEN;
const INO_AT: usize = DEV_AT + DEV_LEN;
const ID_AT: usize = INO_AT + INO_LEN;
const KEY_AT: usize = ID_AT + ID_LEN;
const MADE_AT: usize = KEY_AT + KEY_LEN;
/// The most documents a file holds a key for.
pub const MAX_ENTRIES: usize = 1_024;
/// The biggest file there is: the header, the count, a full table and the tag.
pub const MAX_FILE_BYTES: usize = HEADER_BYTES + 2 + MAX_ENTRIES * ENTRY_BYTES + TAG_BYTES;
const _: () = assert!(MADE_AT + MADE_LEN == ENTRY_BYTES && HEADER_BYTES == MAGIC.len() + SALT_BYTES + NONCE_BYTES);
const INFO: &[u8] = b"recto document keys v1\0";

/// The bounds of a table. The store's are [`LIMITS`]; a test sets them small.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_entries: usize,
    /// How many days after it was made an entry is still kept.
    pub max_age_days: u32,
}

pub const LIMITS: Limits = Limits {
    max_entries: MAX_ENTRIES,
    max_age_days: 90,
};

impl Limits {
    /// The largest file these limits allow.
    fn max_file_bytes(&self) -> usize {
        HEADER_BYTES + 2 + self.max_entries * ENTRY_BYTES + TAG_BYTES
    }
}

/// Which key, named in what's sealed under it. Not secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyId(pub [u8; 16]);

/// A document as the table knows it: a hash of its canonical path, and the file's device and inode, so a moved or renamed file still finds its key. Canonicalizing the path is the caller's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Doc {
    pub path: [u8; 16],
    pub dev: u64,
    pub ino: u64,
}

impl Doc {
    /// The first 16 bytes of SHA-256 over the canonical path's bytes, with the file's device and inode.
    #[must_use]
    pub fn of(canonical: &std::path::Path, stamp: &recto_platform::FileStamp) -> Self {
        let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
        let mut path = [0u8; 16];
        path.copy_from_slice(&digest[..16]);
        Self {
            path,
            dev: stamp.device,
            ino: stamp.inode,
        }
    }

    /// Whether this is the document of an entry: by path, or failing that by file. A file with no inode (zero, as where there is no such thing) matches by path only, so no two unrelated files meet at (0, 0).
    fn is(&self, entry: &Entry) -> (bool, bool) {
        (entry.path == self.path, self.ino != 0 && entry.ino == self.ino && entry.dev == self.dev)
    }
}

/// Why a file wasn't a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// Another file's magic.
    NotOurs,
    /// Ours, and not whole: too short or too long, a tag that fails, or a body that breaks a rule.
    Damaged,
    /// The key given is bound to one corpus.
    NotASessionKey,
}

/// One document's key.
pub struct Entry {
    path: [u8; 16],
    dev: u64,
    ino: u64,
    id: KeyId,
    key: Zeroizing<[u8; 32]>,
    made: u32,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("id", &self.id)
            .field("made", &self.made)
            .field("key", &"not shown")
            .finish_non_exhaustive()
    }
}

impl Zeroize for Entry {
    fn zeroize(&mut self) {
        self.path.zeroize();
        self.dev.zeroize();
        self.ino.zeroize();
        self.id.0.zeroize();
        self.key.zeroize();
        self.made.zeroize();
    }
}

/// The keys of the documents, sorted by path hash.
#[derive(Debug, Default)]
pub struct Table {
    entries: Vec<Entry>,
}

impl Drop for Table {
    /// Every entry, and the room the `Vec` has spare, overwritten.
    fn drop(&mut self) {
        self.entries.zeroize();
    }
}

/// Bytes from the OS's randomness, in an array that's overwritten when it goes.
fn random<const N: usize>() -> std::io::Result<Zeroizing<[u8; N]>> {
    let mut bytes = Zeroizing::new([0u8; N]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|_| std::io::Error::other("no randomness"))?;
    Ok(bytes)
}

impl Table {
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every key and its id, for a test that reads what a state folder keeps of every document. Never built into a shipped program.
    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn keys_for_tests(&self) -> Vec<(KeyId, [u8; 32])> {
        self.entries.iter().map(|entry| (entry.id, *entry.key)).collect()
    }

    /// Where the document's entry is: by path hash, or failing that the first by (dev, ino).
    fn find(&self, doc: &Doc) -> Option<usize> {
        match self.entries.binary_search_by(|entry| entry.path.cmp(&doc.path)) {
            Ok(at) => Some(at),
            Err(_) => self.entries.iter().position(|entry| doc.is(entry).1),
        }
    }

    /// The entry by path hash, or failing that the first by (dev, ino), given to `use_it` and never copied out.
    pub fn with_key<R>(&self, doc: &Doc, use_it: impl FnOnce(KeyId, &[u8; 32]) -> R) -> Option<R> {
        let entry = &self.entries[self.find(doc)?];
        Some(use_it(entry.id, &entry.key))
    }

    /// Whether the entry for this document is exactly this document's: found by path, and (when the document has an inode) with the same device and inode. When it isn't, [`Self::make`] re-points it.
    #[must_use]
    pub fn is_current(&self, doc: &Doc) -> bool {
        self.find(doc).is_some_and(|at| {
            let entry = &self.entries[at];
            entry.path == doc.path && (doc.ino == 0 || (entry.dev, entry.ino) == (doc.dev, doc.ino))
        })
    }

    /// Where the document's entry is, **unless it is past its time** (`expired`): an entry that is waits for the sweep, and is no key until then. Nothing brings one back.
    fn live(&self, doc: &Doc, today: u32, limits: &Limits) -> Option<usize> {
        self.find(doc).filter(|at| !expired(&self.entries[*at], today, limits))
    }

    /// [`Self::with_key`] for an entry that isn't past its time, with the day it was made or last used. An expired entry reads as none.
    pub fn with_live_key<R>(&self, doc: &Doc, today: u32, limits: &Limits, use_it: impl FnOnce(KeyId, &[u8; 32], u32) -> R) -> Option<R> {
        let entry = &self.entries[self.live(doc, today, limits)?];
        Some(use_it(entry.id, &entry.key, entry.made))
    }

    /// The day the document's key was made or last used, when it has one that isn't past its time.
    #[must_use]
    pub fn made_of(&self, doc: &Doc, today: u32, limits: &Limits) -> Option<u32> {
        self.live(doc, today, limits).map(|at| self.entries[at].made)
    }

    /// Says the document's key was used `today`: `made` never goes back, and a key past its time isn't brought back. Returns whether anything changed, which is when a write is due.
    pub fn touch(&mut self, doc: &Doc, today: u32, limits: &Limits) -> bool {
        let Some(at) = self.live(doc, today, limits) else { return false };
        let changed = self.entries[at].made < today;
        self.entries[at].made = self.entries[at].made.max(today);
        changed
    }

    /// The entry [`Self::with_key`] finds, or a new one: a key and an id from the OS's randomness, `made = today`. At the cap, the entry with the lowest `made` goes first (ties: the lowest path hash).
    ///
    /// **A match re-points the other identity** (design §(b)2): found by file, the entry takes the document's path hash (a file moved or renamed); found by path, it takes the document's device and inode when it has one (a file saved over), so the next lookup by either finds it. Both are changes to be written.
    ///
    /// # Errors
    ///
    /// Only when the OS gives no randomness, or the limits allow no entry.
    pub fn make(&mut self, doc: &Doc, today: u32, limits: &Limits) -> std::io::Result<KeyId> {
        if let Some(at) = self.find(doc)
            && expired(&self.entries[at], today, limits)
        {
            // Past its time: it is not brought back, and its place goes to a new key.
            self.rebuild(0, |index, _| index != at);
        }
        if let Some(at) = self.find(doc) {
            let id = self.entries[at].id;
            // A build that seals under the key is a use of it.
            self.entries[at].made = self.entries[at].made.max(today);
            self.repoint(at, doc);
            return Ok(id);
        }
        if limits.max_entries == 0 {
            return Err(std::io::Error::other("no room for a key"));
        }
        let key = random::<32>()?;
        let mut id = KeyId(*random()?);
        while id.0 == [0; 16] || self.holds(id) {
            id = KeyId(*random()?);
        }
        // Entries are sorted by path hash, so the first lowest `made` is the lowest path hash among its ties.
        let oldest = (self.entries.len() >= limits.max_entries)
            .then(|| (0..self.entries.len()).min_by_key(|&at| self.entries[at].made))
            .flatten();
        self.rebuild(1, |index, _| oldest != Some(index));
        let at = self.entries.binary_search_by(|entry| entry.path.cmp(&doc.path)).unwrap_or_else(|found| found);
        self.entries.insert(
            at,
            Entry {
                path: doc.path,
                dev: doc.dev,
                ino: doc.ino,
                id,
                key,
                made: today,
            },
        );
        Ok(id)
    }

    /// Makes entry `at` say what `doc` says of it.
    fn repoint(&mut self, at: usize, doc: &Doc) {
        if self.entries[at].path == doc.path {
            if doc.ino != 0 {
                self.entries[at].dev = doc.dev;
                self.entries[at].ino = doc.ino;
            }
            return;
        }
        // Found by file: the path hash is the sort key, so it moves.
        let mut entry = self.entries.remove(at);
        entry.path = doc.path;
        entry.dev = doc.dev;
        entry.ino = doc.ino;
        let to = self.entries.binary_search_by(|other| other.path.cmp(&entry.path)).unwrap_or_else(|found| found);
        self.entries.insert(to, entry);
        // What the shifts left in the spare room is wiped with the buffer.
        self.rebuild(0, |_, _| true);
    }

    /// Moves the entries `keep` says to keep into a new `Vec` of just the room needed (and `extra`), and overwrites the old buffer whole, so a shifted or removed key leaves no copy in spare room.
    fn rebuild(&mut self, extra: usize, mut keep: impl FnMut(usize, &Entry) -> bool) {
        let mut old = std::mem::take(&mut self.entries);
        let mut new = Vec::with_capacity(old.len() + extra);
        for (index, entry) in old.drain(..).enumerate() {
            if keep(index, &entry) {
                new.push(entry);
            }
        }
        old.zeroize();
        self.entries = new;
    }

    /// Removes every entry whose path hash is `doc.path` **or** whose (dev, ino) is `doc`'s. Returns how many went.
    pub fn forget(&mut self, doc: &Doc) -> u32 {
        self.drop_where(|entry| {
            let (by_path, by_file) = doc.is(entry);
            by_path || by_file
        })
    }

    /// Removes every entry with `made + max_age_days < today`. Returns how many went.
    pub fn expire(&mut self, today: u32, limits: &Limits) -> u32 {
        self.drop_where(|entry| expired(entry, today, limits))
    }

    /// Whether [`Self::expire`] would remove anything.
    #[must_use]
    pub fn any_expired(&self, today: u32, limits: &Limits) -> bool {
        self.entries.iter().any(|entry| expired(entry, today, limits))
    }

    fn drop_where(&mut self, gone: impl Fn(&Entry) -> bool) -> u32 {
        let before = self.entries.len();
        self.rebuild(0, |_, entry| !gone(entry));
        u32::try_from(before - self.entries.len()).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn holds(&self, id: KeyId) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
    }

    /// What's encrypted: the count, then each entry. Overwritten when it's dropped.
    #[must_use]
    pub fn body(&self) -> Zeroizing<Vec<u8>> {
        let mut body = Zeroizing::new(Vec::with_capacity(2 + self.entries.len() * ENTRY_BYTES));
        body.extend_from_slice(&u16::try_from(self.entries.len()).unwrap_or(u16::MAX).to_le_bytes());
        for entry in &self.entries {
            body.extend_from_slice(&entry.path);
            body.extend_from_slice(&entry.dev.to_le_bytes());
            body.extend_from_slice(&entry.ino.to_le_bytes());
            body.extend_from_slice(&entry.id.0);
            body.extend_from_slice(entry.key.as_slice());
            body.extend_from_slice(&entry.made.to_le_bytes());
        }
        body
    }

    /// A table from a body, if it keeps every rule: `2 + count * 84` is its length, `count` is within the cap, path hashes strictly increase, and no key id repeats.
    ///
    /// # Errors
    ///
    /// [`Unread::Damaged`] for anything else.
    pub fn parse_body(body: &[u8], limits: &Limits) -> Result<Self, Unread> {
        let count = usize::from(u16::from_le_bytes(
            body.get(..2).and_then(|bytes| bytes.try_into().ok()).ok_or(Unread::Damaged)?,
        ));
        if count > limits.max_entries || body.len() != 2 + count * ENTRY_BYTES {
            return Err(Unread::Damaged);
        }
        let mut entries: Vec<Entry> = Vec::with_capacity(count);
        for raw in body[2..].as_chunks::<ENTRY_BYTES>().0.iter() {
            let number = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap_or_default());
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&raw[KEY_AT..KEY_AT + KEY_LEN]);
            let entry = Entry {
                path: raw[..PATH_LEN].try_into().unwrap_or_default(),
                dev: number(DEV_AT),
                ino: number(INO_AT),
                id: KeyId(raw[ID_AT..ID_AT + ID_LEN].try_into().unwrap_or_default()),
                key,
                made: u32::from_le_bytes(raw[MADE_AT..MADE_AT + MADE_LEN].try_into().unwrap_or_default()),
            };
            if entries.last().is_some_and(|last| last.path >= entry.path) {
                return Err(Unread::Damaged);
            }
            entries.push(entry);
        }
        let mut ids: Vec<KeyId> = entries.iter().map(|entry| entry.id).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Unread::Damaged);
        }
        Ok(Self { entries })
    }
}

fn expired(entry: &Entry, today: u32, limits: &Limits) -> bool {
    u64::from(entry.made) + u64::from(limits.max_age_days) < u64::from(today)
}

/// The cipher a file's salt and the Find key give. The key material is overwritten once the cipher is made.
fn wrap_cipher(wrap: &FindKey, salt: &[u8]) -> Aes256Gcm {
    let mut okm = Zeroizing::new([0u8; 32]);
    let hkdf = Hkdf::<Sha256>::new(Some(salt), wrap.bytes());
    // 32 bytes is far inside HKDF-SHA256's limit of 8,160.
    let _ = hkdf.expand(INFO, okm.as_mut_slice());
    Aes256Gcm::new(&(*okm).into())
}

/// Opens and parses a whole file under `wrap`. A bound key is [`Unread::NotASessionKey`], and nothing is tried with it.
///
/// # Errors
///
/// [`Unread`].
pub fn decode(file: &[u8], wrap: &FindKey, limits: &Limits) -> Result<Table, Unread> {
    if wrap.binding().is_some() {
        return Err(Unread::NotASessionKey);
    }
    if file.len() >= MAGIC.len() && !file.starts_with(MAGIC) {
        return Err(Unread::NotOurs);
    }
    if file.len() < HEADER_BYTES + TAG_BYTES || file.len() > limits.max_file_bytes() {
        return Err(Unread::Damaged);
    }
    let (head, rest) = file.split_at(HEADER_BYTES);
    let (sealed, tag) = rest.split_at(rest.len() - TAG_BYTES);
    let cipher = wrap_cipher(wrap, &head[MAGIC.len()..MAGIC.len() + SALT_BYTES]);
    let nonce = Nonce::try_from(&head[MAGIC.len() + SALT_BYTES..]).map_err(|_| Unread::Damaged)?;
    let tag = Tag::try_from(tag).map_err(|_| Unread::Damaged)?;
    let mut plain = Zeroizing::new(sealed.to_vec());
    cipher
        .decrypt_inout_detached(&nonce, head, plain.as_mut_slice().into(), &tag)
        .map_err(|_| Unread::Damaged)?;
    Table::parse_body(&plain, limits)
}

/// The whole file, with a fresh salt and nonce.
///
/// # Errors
///
/// `InvalidInput` for a bound key; otherwise only when the OS gives no randomness.
pub fn encode(table: &Table, wrap: &FindKey) -> std::io::Result<Vec<u8>> {
    if wrap.binding().is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a key bound to one corpus seals no table",
        ));
    }
    let body = table.body();
    let mut out = Vec::with_capacity(HEADER_BYTES + body.len() + TAG_BYTES);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(random::<SALT_BYTES>()?.as_slice());
    out.extend_from_slice(random::<NONCE_BYTES>()?.as_slice());
    out.extend_from_slice(&body);
    drop(body);
    let cipher = wrap_cipher(wrap, &out[MAGIC.len()..MAGIC.len() + SALT_BYTES]);
    let (head, plain) = out.split_at_mut(HEADER_BYTES);
    let nonce = Nonce::try_from(&head[MAGIC.len() + SALT_BYTES..]).map_err(|_| std::io::Error::other("nonce"))?;
    let tag = cipher
        .encrypt_inout_detached(&nonce, head, plain.into())
        .map_err(|_| std::io::Error::other("too large to seal"));
    match tag {
        Ok(tag) => {
            out.extend_from_slice(&tag);
            Ok(out)
        }
        Err(error) => {
            out.zeroize();
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests;
