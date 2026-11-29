//! **The store for each document's speed-copy key** (the simpler removal, S3): reads and writes the one file `recto_index::doc_keys` describes, checks it is fresh, and takes the lock for a write.
//!
//! **Not wired yet** (the simpler removal, S3): S4 puts the page text under these keys and S5 the contents and sleep files. Nothing calls this in production.
//!
//! **A call may wait on the disk and is never made on the UI thread.** A read costs one `stat` and, when the file has changed, a read of at most 86,086 bytes; a write waits for the lock for at most [`LOCK_PATIENCE`], then syncs the file to the drive.
//!
//! **Which table a call uses is the Find key's source.** A key bound to one corpus is refused before anything is read. A key that lasts (`Keychain`, `StateFile`) uses the file. [`Source::Memory`] uses memory only, and never touches the file or its folder. [`Source::MemoryForNow`] uses memory only too, since the file belongs to the lasting key, which is out of reach for now: `forget` and `expire` then say [`Unforgotten::OutOfReach`], because the file may still hold the document's key from an earlier run. So with the Keychain out of reach the keys live in memory only, and nothing they seal can be opened after RectoPDF quits (`PRIVACY.md`).
//!
//! **Fresh by one `stat`.** Every write is a rename of a new file, so its inode changes, and another process's next use sees the new stamp and reads again. That is how a running process stops using a key another process forgot: no lock, no marker, no wait. A write re-reads the file under the lock and ignores the cache, so one process's forget is never undone by another's write from an older table. The lock is a `flock`, which lapses when its holder dies, so a crashed instance can never hold it for good.
//!
//! **What this holds** (rule 1): the table of the last read, at most 1,024 entries of 88 bytes, once a store has been used; nothing for a tab, no thread, no timer, no descriptor between calls, and none of the Find key's bytes (it is passed in for each call).

use crate::state::StatePaths;
use recto_index::doc_keys::{Doc, KeyId, LIMITS, MAX_FILE_BYTES, Table, Unread, decode, encode};
use recto_platform::find_key::{FindKey, Source};
use recto_platform::{FileStamp, file_stamp, local};
use std::fs::TryLockError;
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
    cached: Mutex<Cached>,
}

struct Cached {
    /// The file as it was when `table` was had from it. `None` when there was no file.
    seen: Option<FileStamp>,
    table: Table,
    /// Why the file didn't read, as of `seen`. Said to no one yet: S4 decides what a person is told.
    #[allow(dead_code)]
    unread: Option<Unread>,
    /// The table of a key that doesn't last.
    memory: Table,
}

/// Why a key wasn't made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmade {
    NotASessionKey,
    /// Another process held the lock past the patience. Nothing was changed.
    Busy,
    NoRandomness,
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
        Self {
            lock: paths.doc_keys.with_file_name("document-keys.lock"),
            file: paths.doc_keys.clone(),
            patience: LOCK_PATIENCE,
            cached: Mutex::new(Cached {
                seen: None,
                table: Table::empty(),
                unread: None,
                memory: Table::empty(),
            }),
        }
    }

    #[cfg(any(test, feature = "test-seams"))]
    #[must_use]
    pub fn with_patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Cached> {
        self.cached.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The document's key, given to `use_it` and never copied out. `None` when there is none, or the key is bound.
    pub fn read<R>(&self, wrap: &FindKey, doc: &Doc, use_it: impl FnOnce(KeyId, &[u8; 32]) -> R) -> Option<R> {
        if wrap.binding().is_some() {
            return None;
        }
        let mut cached = self.state();
        if !wrap.source().lasts() {
            return cached.memory.with_key(doc, use_it);
        }
        self.refresh(wrap, &mut cached);
        cached.table.with_key(doc, use_it)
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
            return cached.memory.with_key(doc, use_it).ok_or(Unmade::NoRandomness);
        }
        self.refresh(wrap, &mut cached);
        if cached.table.with_key(doc, |_, _| ()).is_none() {
            let written = self.write(wrap, &mut cached, |table| table.make(doc, today, &LIMITS).map(|_| ()));
            written.map_err(|failed| match failed {
                Failed::Busy => Unmade::Busy,
                Failed::Change(_) => Unmade::NoRandomness,
                Failed::Disk(kind) => Unmade::Disk(kind),
            })?;
        }
        cached.table.with_key(doc, use_it).ok_or(Unmade::NoRandomness)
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
        self.changed(wrap, &mut cached, |table| Ok(table.forget(doc)))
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
            self.changed(wrap, &mut cached, |table| Ok(table.expire(today, &LIMITS)))
        } else {
            Ok(0)
        }
    }

    /// Whether a key of this id is held.
    pub fn holds(&self, wrap: &FindKey, id: KeyId) -> bool {
        if wrap.binding().is_some() {
            return false;
        }
        let mut cached = self.state();
        if !wrap.source().lasts() {
            return cached.memory.holds(id);
        }
        self.refresh(wrap, &mut cached);
        cached.table.holds(id)
    }

    /// What a forget or an expiry says when the key lives in memory only: done for [`Source::Memory`], and out of reach for [`Source::MemoryForNow`], whose file isn't ours to say anything about.
    fn in_memory_only(wrap: &FindKey, gone: u32) -> Result<u32, Unforgotten> {
        if wrap.source() == Source::MemoryForNow {
            Err(Unforgotten::OutOfReach)
        } else {
            Ok(gone)
        }
    }

    fn changed(&self, wrap: &FindKey, cached: &mut Cached, change: impl FnOnce(&mut Table) -> std::io::Result<u32>) -> Result<u32, Unforgotten> {
        let mut count = 0;
        self.write(wrap, cached, |table| {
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

    /// One `stat`, and a read only if the file isn't the one the cache was had from.
    fn refresh(&self, wrap: &FindKey, cached: &mut Cached) {
        let stamp = file_stamp(&self.file).ok();
        if stamp == cached.seen {
            return;
        }
        let (table, unread) = match stamp {
            None => (Table::empty(), None),
            Some(_) => self.read_file(wrap),
        };
        cached.table = table;
        cached.unread = unread;
        cached.seen = stamp;
    }

    /// The file as it is, or an empty table and why it didn't read.
    fn read_file(&self, wrap: &FindKey) -> (Table, Option<Unread>) {
        match local::read_private_file(&self.file, MAX_FILE_BYTES as u64) {
            Ok(None) => (Table::empty(), None),
            Ok(Some(bytes)) => match decode(&bytes, wrap, &LIMITS) {
                Ok(table) => (table, None),
                Err(why) => (Table::empty(), Some(why)),
            },
            Err(_) => (Table::empty(), Some(Unread::Damaged)),
        }
    }

    /// A change to the file: under the lock, from the file as it is and not from the cache, written whole to the drive.
    fn write(&self, wrap: &FindKey, cached: &mut Cached, change: impl FnOnce(&mut Table) -> std::io::Result<()>) -> Result<(), Failed> {
        if let Some(folder) = self.file.parent() {
            local::ensure_private_dir(folder).map_err(|error| Failed::Disk(error.kind()))?;
        }
        let lock = local::open_private_lock_file(&self.lock).map_err(|error| Failed::Disk(error.kind()))?;
        let started = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if started.elapsed() < self.patience => std::thread::sleep(LOCK_POLL), // ratchet: poll
                Err(TryLockError::WouldBlock) => return Err(Failed::Busy),
                Err(TryLockError::Error(error)) => return Err(Failed::Disk(error.kind())),
            }
        }
        let (mut table, _) = self.read_file(wrap);
        change(&mut table).map_err(Failed::Change)?;
        let bytes = encode(&table, wrap).map_err(Failed::Change)?;
        local::write_private_file_durably(&self.file, &bytes).map_err(|error| Failed::Disk(error.kind()))?;
        // The folder is in the caches already, so a failure to say so changes nothing.
        let _ = local::exclude_from_backups(&self.file);
        cached.seen = file_stamp(&self.file).ok();
        cached.table = table;
        cached.unread = None;
        drop(lock);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
