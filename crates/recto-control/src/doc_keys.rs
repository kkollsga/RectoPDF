//! **The store for each document's speed-copy key** (the simpler removal, S3): reads and writes the one file `recto_index::doc_keys` describes, checks it is fresh, and takes the lock for a write.
//!
//! **Wired for the page text** (the simpler removal, S4b): the indexer makes a document's key when it builds, and every read of a corpus goes through [`doc_of`] and [`DocKeys::key_of`], which never make one. S5 puts the contents and sleep files under these keys too.
//!
//! **A call may wait on the disk and is never made on the UI thread.** A read costs one `stat` and, when the file has changed, a read of at most 86,086 bytes; a write waits for the lock for at most [`LOCK_PATIENCE`], then syncs the file to the drive. **Every write is refused on the window's thread** (`Busy`), so no writer can wait there; and a read never writes: a key found old is said used again by whoever may wait ([`DocKeys::use_again_if_old`]).
//!
//! **Which table a call uses is the Find key's source.** A key bound to one corpus is refused before anything is read. A key that lasts (`Keychain`, `StateFile`) uses the file. [`Source::Memory`] uses memory only, and never touches the file or its folder. [`Source::MemoryForNow`] uses memory only too, since the file belongs to the lasting key, which is out of reach for now: `forget` and `expire` then say [`Unforgotten::OutOfReach`], because the file may still hold the document's key from an earlier run. So with the Keychain out of reach the keys live in memory only, and nothing they seal can be opened after RectoPDF quits (`PRIVACY.md`).
//!
//! **Fresh by one `stat`.** Every write is a rename of a new file, so its inode changes, and another process's next use sees the new stamp and reads again. That is how a running process stops using a key another process forgot: no lock, no marker, no wait. A write re-reads the file under the lock and ignores the cache, so one process's forget is never undone by another's write from an older table. The lock is a `flock`, which lapses when its holder dies, so a crashed instance can never hold it for good.
//!
//! **What this holds** (rule 1): the table of the last read, at most 1,024 entries of 88 bytes (about 88 KiB) once a store has been used, rebuilt and wiped as the index module says; nothing for a tab, no thread, no timer, no descriptor between calls, and none of the Find key's bytes (it is passed in for each call). A reload holds the read buffer, the plain bytes and the new table together for a moment (measured: `tests/doc_keys_cost.rs`).
//!
//! **What this does not hold, said plainly.**
//! - The store's `Mutex` is held only for a read's `lstat`, `stat` and, when the file changed, its read and decode, and for a write's install: never through the file lock's wait or a sync. A closure given a key must not call back into the store.
//! - "A forgotten key never comes back" holds against RectoPDF's own writers, which re-read under the lock. It does not hold against another program putting an old copy of the file back: that is a copy of a file the user's own account can write.
//! - The freshness check assumes inode numbers aren't reused on the volume between two looks. Every write makes a new file while the old one is still there, so its inode differs.
//! - An error that isn't a refusal (no descriptors left, a failing drive) is not an empty table: it isn't remembered, so the next use looks again, and a write that meets one writes nothing.
//! - Reads look at the folder with one `lstat`, as writes do: a link or an open folder at `keys.noindex` reads as no key.

use crate::state::{StatePaths, doc_keys_beside};
use recto_index::doc_keys::{Doc, KeyId, LIMITS, MAX_FILE_BYTES, Table, Unread, decode, encode};
use recto_platform::find_key::{FindKey, Source};
use recto_platform::{FileStamp, file_stamp, local};
use std::fs::TryLockError;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a write waits for the lock: a design limit, the same bound the ledger's lock used, never a guess at the machine's speed.
pub const LOCK_PATIENCE: Duration = Duration::from_millis(250);
const LOCK_POLL: Duration = Duration::from_millis(10);

pub struct DocKeys {
    file: PathBuf,
    lock: PathBuf,
    patience: Duration,
    /// How the file is read: [`local::read_private_file`], and a test's own where it makes a read fail.
    reader: Reader,
    cached: Mutex<Cached>,
    /// Told when a write starts to wait for the file lock: a test's, to know it is waiting.
    #[cfg(any(test, feature = "test-seams"))]
    waiting: Option<Box<dyn Fn() + Send + Sync>>,
    /// Whether to act as the window's thread: a test's, since a test never runs on it.
    #[cfg(any(test, feature = "test-seams"))]
    as_the_window_thread: bool,
    /// Told when a `make` has written and not yet read back: a test's, to forget the key in between.
    #[cfg(any(test, feature = "test-seams"))]
    written: Option<Box<dyn Fn() + Send + Sync>>,
}

type Reader = fn(&Path, u64) -> std::io::Result<Option<Vec<u8>>>;

struct Cached {
    /// The file as it was when `table` was had from it. `None` when there was no file.
    seen: Option<FileStamp>,
    table: Table,
    /// Why the file didn't read, as of `seen`.
    unread: Option<Unread>,
    /// The table of a key that doesn't last.
    memory: Table,
    /// The last look at the file failed for a reason that says nothing about what it holds (not "no file" and not a refusal), so `table` is no answer to "is this key held".
    failed: bool,
}

/// A key older than this many days (since it was made or last used) is used again by a read that finds it so: one write for a document a month at most.
pub const REFRESH_AFTER_DAYS: u32 = 30;

/// Why a key wasn't made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmade {
    NotASessionKey,
    /// Another process held the lock past the patience. Nothing was changed.
    Busy,
    NoRandomness,
    /// The key was made and written, and another process forgot it before it could be read back. Nothing was lost but the key: ask again to get a new one.
    Forgotten,
    Disk(std::io::ErrorKind),
}

/// Why a key wasn't forgotten, or an expiry wasn't done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unforgotten {
    NotASessionKey,
    Busy,
    /// The lasting key can't be had for now, so the file wasn't touched. What was in memory is forgotten.
    OutOfReach,
    Disk(std::io::ErrorKind),
}

/// Why a write didn't happen.
enum Failed {
    Busy,
    Change(std::io::Error),
    Disk(std::io::ErrorKind),
}

impl DocKeys {
    /// Nothing is read or made.
    #[must_use]
    pub fn new(paths: &StatePaths) -> Self {
        Self::at(paths.doc_keys())
    }

    /// The store beside a corpus root, as [`StatePaths::doc_keys`] says. Nothing is read or made.
    #[must_use]
    pub fn beside(corpus_root: &Path) -> Self {
        Self::at(doc_keys_beside(corpus_root))
    }

    fn at(file: PathBuf) -> Self {
        Self {
            lock: file.with_file_name("document-keys.lock"),
            file,
            patience: LOCK_PATIENCE,
            reader: local::read_private_file,
            cached: Mutex::new(Cached {
                seen: None,
                table: Table::empty(),
                unread: None,
                memory: Table::empty(),
                failed: false,
            }),
            #[cfg(any(test, feature = "test-seams"))]
            waiting: None,
            #[cfg(any(test, feature = "test-seams"))]
            written: None,
            #[cfg(any(test, feature = "test-seams"))]
            as_the_window_thread: false,
        }
    }

    /// Acts as if on the window's thread, where every write is refused.
    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn with_the_window_thread(mut self) -> Self {
        self.as_the_window_thread = true;
        self
    }

    /// Calls `hook` when a `make` has written its key and not yet read it back.
    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn with_written_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.written = Some(Box::new(hook));
        self
    }

    /// Calls `hook` when a write starts to wait for the file lock.
    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn with_waiting_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.waiting = Some(Box::new(hook));
        self
    }

    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn with_patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    /// A reader of the file that isn't the real one: for a test that makes a read fail.
    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn with_reader(mut self, reader: Reader) -> Self {
        self.reader = reader;
        self
    }

    /// Why the file didn't read at the last look, if it didn't: another file's, damaged, or refused. `None` when it read, or isn't there.
    pub fn unread(&self) -> Option<Unread> {
        self.state().unread
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Cached> {
        self.cached.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The document's key, given to `use_it` and never copied out. `None` when there is none, or the key is bound.
    pub fn read<R>(&self, wrap: &FindKey, doc: &Doc, use_it: impl FnOnce(KeyId, &[u8; 32]) -> R) -> Option<R> {
        self.read_with_age(wrap, doc, |id, key, _| use_it(id, key))
    }

    /// [`Self::read`], with the day the key was made or last used as well. **A key past its 90 days reads as none** before any sweep has taken it, and nothing here or in a write brings it back.
    pub fn read_with_age<R>(&self, wrap: &FindKey, doc: &Doc, use_it: impl FnOnce(KeyId, &[u8; 32], u32) -> R) -> Option<R> {
        if wrap.binding().is_some() {
            return None;
        }
        let mut cached = self.state();
        if !wrap.source().lasts() {
            return cached.memory.with_live_key(doc, today(), &LIMITS, use_it);
        }
        self.refresh(wrap, &mut cached);
        cached.table.with_live_key(doc, today(), &LIMITS, use_it)
    }

    /// The document's key: the one there is, or a new one. A new one is written to the file before this returns, when the Find key lasts.
    ///
    /// # Errors
    ///
    /// [`Unmade`].
    pub fn make<R>(&self, wrap: &FindKey, doc: &Doc, today: u32, use_it: impl FnOnce(KeyId, &[u8; 32]) -> R) -> Result<R, Unmade> {
        if wrap.binding().is_some() {
            return Err(Unmade::NotASessionKey);
        }
        let mut cached = self.state();
        if !wrap.source().lasts() {
            cached.memory.make(doc, today, &LIMITS).map_err(|_| Unmade::NoRandomness)?;
            return cached
                .memory
                .with_live_key(doc, today, &LIMITS, |id, key, _| use_it(id, key))
                .ok_or(Unmade::NoRandomness);
        }
        self.refresh(wrap, &mut cached);
        // Used today already, so nothing is written: a build that seals under the key is a use of it, once a day.
        if cached.table.is_current(doc) && cached.table.made_of(doc, today, &LIMITS).is_some_and(|made| made >= today) {
            return cached
                .table
                .with_live_key(doc, today, &LIMITS, |id, key, _| use_it(id, key))
                .ok_or(Unmade::NoRandomness);
        }
        // The write waits for the file lock and syncs, so it isn't done under the mutex. Two makes racing give one key: the second's write re-reads under the lock and finds the entry.
        drop(cached);
        self.write(wrap, |table| table.make(doc, today, &LIMITS).map(|_| ()))
            .map_err(|failed| match failed {
                Failed::Busy => Unmade::Busy,
                Failed::Change(_) => Unmade::NoRandomness,
                Failed::Disk(kind) => Unmade::Disk(kind),
            })?;
        #[cfg(any(test, feature = "test-seams"))]
        if let Some(hook) = &self.written {
            hook();
        }
        let mut cached = self.state();
        self.refresh(wrap, &mut cached);
        // Gone again: another process forgot it between the write and this read.
        cached
            .table
            .with_live_key(doc, today, &LIMITS, |id, key, _| use_it(id, key))
            .ok_or(Unmade::Forgotten)
    }

    /// Forgets the document's key, by its path and by its file. Returns how many entries went, once the file is on the drive.
    ///
    /// # Errors
    ///
    /// [`Unforgotten`]. `OutOfReach` for a key that is only in memory for now, after forgetting what memory held.
    pub fn forget(&self, wrap: &FindKey, doc: &Doc) -> Result<u32, Unforgotten> {
        if wrap.binding().is_some() {
            return Err(Unforgotten::NotASessionKey);
        }
        let mut cached = self.state();
        if !wrap.source().lasts() {
            let gone = cached.memory.forget(doc);
            return Self::in_memory_only(wrap, gone);
        }
        self.refresh(wrap, &mut cached);
        if cached.table.with_key(doc, |_, _| ()).is_none() {
            return Ok(0);
        }
        drop(cached);
        self.changed(wrap, |table| Ok(table.forget(doc)))
    }

    /// Forgets every key older than the limit.
    ///
    /// # Errors
    ///
    /// As [`Self::forget`].
    pub fn expire(&self, wrap: &FindKey, today: u32) -> Result<u32, Unforgotten> {
        if wrap.binding().is_some() {
            return Err(Unforgotten::NotASessionKey);
        }
        let mut cached = self.state();
        if !wrap.source().lasts() {
            let gone = cached.memory.expire(today, &LIMITS);
            return Self::in_memory_only(wrap, gone);
        }
        self.refresh(wrap, &mut cached);
        if cached.table.any_expired(today, &LIMITS) {
            drop(cached);
            self.changed(wrap, |table| Ok(table.expire(today, &LIMITS)))
        } else {
            Ok(0)
        }
    }

    /// Whether a key of this id is held. `None` when that can't be said: a key bound to one corpus is no session's, and a file that couldn't be looked at (a failing drive) is not an empty table, so a sweep that asks removes nothing on it. (The start's own sweep, `evict`, still keeps corpora within 90 days and 2 GiB, and takes no key.)
    pub fn holds(&self, wrap: &FindKey, id: KeyId) -> Option<bool> {
        if wrap.binding().is_some() {
            return None;
        }
        let mut cached = self.state();
        if !wrap.source().lasts() {
            return Some(cached.memory.holds(id));
        }
        self.refresh(wrap, &mut cached);
        (!cached.failed).then(|| cached.table.holds(id))
    }

    /// What a forget or an expiry says when the key lives in memory only: done for [`Source::Memory`], and out of reach for [`Source::MemoryForNow`], whose file isn't ours to say anything about.
    fn in_memory_only(wrap: &FindKey, gone: u32) -> Result<u32, Unforgotten> {
        if wrap.source() == Source::MemoryForNow {
            Err(Unforgotten::OutOfReach)
        } else {
            Ok(gone)
        }
    }

    fn changed(&self, wrap: &FindKey, change: impl FnOnce(&mut Table) -> std::io::Result<u32>) -> Result<u32, Unforgotten> {
        let mut count = 0;
        self.write(wrap, |table| {
            count = change(table)?;
            Ok(())
        })
        .map(|()| count)
        .map_err(|failed| match failed {
            Failed::Busy => Unforgotten::Busy,
            Failed::Change(error) => Unforgotten::Disk(error.kind()),
            Failed::Disk(kind) => Unforgotten::Disk(kind),
        })
    }

    /// One `lstat` of the folder and one `stat` of the file, and a read only if the file isn't the one the cache was had from. A read that fails for a reason that isn't a refusal is not remembered, so the next use looks again.
    fn refresh(&self, wrap: &FindKey, cached: &mut Cached) {
        let stamp = match self.stamp() {
            Ok(stamp) => stamp,
            Err(()) => {
                cached.table = Table::empty();
                cached.unread = None;
                cached.seen = None;
                cached.failed = true;
                return;
            }
        };
        if stamp == cached.seen && !cached.failed {
            return;
        }
        let read = match stamp {
            None => Ok((Table::empty(), None)),
            Some(_) => self.read_file(wrap),
        };
        match read {
            Ok((table, unread)) => {
                cached.table = table;
                cached.unread = unread;
                cached.seen = stamp;
                cached.failed = false;
            }
            Err(_) => {
                cached.table = Table::empty();
                cached.unread = None;
                cached.seen = None;
                cached.failed = true;
            }
        }
    }

    /// The file's stamp, if the folder is private to this user and the file is there: a link or an open folder at the folder's name is no file, and nor is a file that isn't there. `Err` for a look that failed some other way (a failing drive), which says nothing of the file.
    fn stamp(&self) -> Result<Option<FileStamp>, ()> {
        let none = |error: &std::io::Error| matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied);
        let Some(folder) = self.file.parent() else { return Ok(None) };
        match local::check_private_dir(folder) {
            Ok(()) => {}
            Err(error) if none(&error) => return Ok(None),
            Err(_) => return Err(()),
        }
        match file_stamp(&self.file) {
            Ok(stamp) => Ok(Some(stamp)),
            Err(error) if none(&error) => Ok(None),
            Err(_) => Err(()),
        }
    }

    /// The file as it is: its table, or an empty one and why it didn't read (a file that is damaged, another's, or refused is as good as none). `Err` for anything else, which says nothing about what the file holds.
    fn read_file(&self, wrap: &FindKey) -> Result<(Table, Option<Unread>), std::io::ErrorKind> {
        match (self.reader)(&self.file, MAX_FILE_BYTES as u64) {
            Ok(None) => Ok((Table::empty(), None)),
            Ok(Some(bytes)) => Ok(match decode(&bytes, wrap, &LIMITS) {
                Ok(table) => (table, None),
                Err(why) => (Table::empty(), Some(why)),
            }),
            Err(error) if Self::refused(&error) => Ok((Table::empty(), Some(Unread::Damaged))),
            Err(error) => Err(error.kind()),
        }
    }

    /// What `read_private_file` says of a file it won't trust: a link (`ELOOP`), a pipe, another user's, one others can write, or too big.
    fn refused(error: &std::io::Error) -> bool {
        error.kind() == std::io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(libc::ELOOP)
    }

    /// What an earlier write that was killed left beside the file: its temporary names. Only plain files of this user's, and only under the lock, where no other writer has one open.
    fn sweep_temps(&self) {
        let Some(folder) = self.file.parent() else { return };
        let Ok(entries) = std::fs::read_dir(folder) else { return };
        for entry in entries.flatten() {
            let leftover = entry.file_name().to_str().is_some_and(|name| name.starts_with("document-keys.tmp"));
            if leftover
                && entry
                    .path()
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_file() && Self::is_ours(&meta))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    #[cfg(unix)]
    fn is_ours(meta: &std::fs::Metadata) -> bool {
        std::os::unix::fs::MetadataExt::uid(meta) == local::current_uid()
    }

    #[cfg(not(unix))]
    fn is_ours(_: &std::fs::Metadata) -> bool {
        true
    }

    fn on_the_window_thread(&self) -> bool {
        #[cfg(any(test, feature = "test-seams"))]
        if self.as_the_window_thread {
            return true;
        }
        recto_platform::thread::is_main_thread()
    }

    #[cfg(any(test, feature = "test-seams"))]
    fn is_waiting(&self) {
        if let Some(hook) = &self.waiting {
            hook();
        }
    }

    #[cfg(not(any(test, feature = "test-seams")))]
    #[allow(clippy::unused_self)]
    fn is_waiting(&self) {}

    /// A change to the file: under the lock, from the file as it is and not from the cache, written whole to the drive. **The cache's mutex isn't held** through the lock's wait or the syncs: it is taken only at the end, to install the table written with the stamp the file had while the lock was still held (so a later write by another process shows as a newer stamp, and the next read looks again).
    fn write(&self, wrap: &FindKey, change: impl FnOnce(&mut Table) -> std::io::Result<()>) -> Result<(), Failed> {
        // Never on the window's thread: a write waits for a lock and syncs. It is refused there, as busy, for every writer.
        if self.on_the_window_thread() {
            return Err(Failed::Busy);
        }
        if let Some(folder) = self.file.parent() {
            local::ensure_private_dir(folder).map_err(|error| Failed::Disk(error.kind()))?;
        }
        let lock = local::open_private_lock_file(&self.lock).map_err(|error| Failed::Disk(error.kind()))?;
        let started = Instant::now();
        let mut told = false;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if started.elapsed() < self.patience => {
                    if !std::mem::replace(&mut told, true) {
                        self.is_waiting();
                    }
                    std::thread::sleep(LOCK_POLL); // ratchet: poll
                }
                Err(TryLockError::WouldBlock) => return Err(Failed::Busy),
                Err(TryLockError::Error(error)) => return Err(Failed::Disk(error.kind())),
            }
        }
        self.sweep_temps();
        let (mut table, _) = self.read_file(wrap).map_err(Failed::Disk)?;
        change(&mut table).map_err(Failed::Change)?;
        let bytes = encode(&table, wrap).map_err(Failed::Change)?;
        local::write_private_file_durably(&self.file, &bytes).map_err(|error| Failed::Disk(error.kind()))?;
        // The folder is in the caches already, so a failure to say so changes nothing. It is what a backup tool and `PRIVACY.md` name, so it is marked as well as the file.
        if let Some(folder) = self.file.parent() {
            let _ = local::exclude_from_backups(folder);
        }
        let _ = local::exclude_from_backups(&self.file);
        let seen = file_stamp(&self.file).ok();
        drop(lock);
        let mut cached = self.state();
        cached.seen = seen;
        cached.table = table;
        cached.unread = None;
        cached.failed = false;
        Ok(())
    }
}

/// The document at `path` as the table knows it: its canonical path and the file's device and inode. `None` when the file can't be canonicalized or stamped, which is no document. One `canonicalize` and one `stat`.
#[must_use]
pub fn doc_of(path: &Path) -> Option<Doc> {
    let canonical = std::fs::canonicalize(path).ok()?;
    let stamp = file_stamp(&canonical).ok()?;
    Some(Doc::of(&canonical, &stamp))
}

impl DocKeys {
    /// The key of the document at `path`, as a Find key that is that document's. **Never makes one, and never writes:** `None` when it has none (a key past its time has none), or the file can't be looked at.
    pub fn key_of(&self, wrap: &FindKey, path: &Path) -> Option<FindKey> {
        self.key_and_age_of(wrap, path).map(|(key, _)| key)
    }

    /// [`Self::key_of`], with the day the key was made or last used, from the same look. The caller says a key over [`REFRESH_AFTER_DAYS`] old was used ([`Self::use_again_if_old`]), on a thread that may wait: a read never does.
    pub fn key_and_age_of(&self, wrap: &FindKey, path: &Path) -> Option<(FindKey, u32)> {
        let doc = doc_of(path)?;
        self.read_with_age(wrap, &doc, |id, key, made| FindKey::for_document(wrap, id.0, key).map(|key| (key, made)))
            .flatten()
    }

    /// Whether a key last used on `made` is old enough to be said used again.
    #[must_use]
    pub fn is_old(made: u32, today: u32) -> bool {
        made.saturating_add(REFRESH_AFTER_DAYS) < today
    }

    /// Says the document's key was used `today` when it was last used (or made) over [`REFRESH_AFTER_DAYS`] ago, so a key expires 90 days after its last use. A key past its 90 days is not brought back. A failed write changes nothing: the next read finds it old again.
    pub fn use_again_if_old(&self, wrap: &FindKey, doc: &Doc, today: u32) {
        if wrap.binding().is_some() || !wrap.source().lasts() {
            return;
        }
        let old = {
            let mut cached = self.state();
            self.refresh(wrap, &mut cached);
            cached.table.made_of(doc, today, &LIMITS).is_some_and(|made| Self::is_old(made, today))
        };
        if old {
            let _ = self.write(wrap, |table| {
                table.touch(doc, today, &LIMITS);
                Ok(())
            });
        }
    }

    /// Forgets the key of the document at `path`, for a build that was refused and keeps no page text. `false` when it had none or couldn't be forgotten.
    pub fn forget_key_of(&self, wrap: &FindKey, path: &Path) -> bool {
        doc_of(path).is_some_and(|doc| self.forget(wrap, &doc).is_ok_and(|gone| gone > 0))
    }

    /// The key of the document at `path`: the one there is, or a new one, written before this returns when the Find key lasts. `None` for any reason it isn't had (no such file, the lock busy, the drive failing).
    pub fn make_key_of(&self, wrap: &FindKey, path: &Path) -> Option<FindKey> {
        let doc = doc_of(path)?;
        self.make(wrap, &doc, today(), |id, key| FindKey::for_document(wrap, id.0, key)).ok().flatten()
    }
}

impl recto_agent::index::DocumentKeys for DocKeys {
    fn read(&self, wrap: &FindKey, path: &Path) -> Option<FindKey> {
        self.key_of(wrap, path)
    }
}

/// Today, as days since 1970 (UTC), which is what an entry's `made` says.
#[must_use]
pub fn today() -> u32 {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    u32::try_from(seconds / 86_400).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests;
