//! **Bounded, actor-isolated page clipboard & standalone page package builder** (Edit Mode M1, owner 2026-12-27).
//!
//! Copies or duplicates selected edited pages (with unsaved rotations, blank pages, added pages, unsaved highlights,
//! and removed file highlights) into an immutable, standalone `.keptpages` PDF package (non-`.pdf` so Spotlight never
//! indexes it).
//!
//! **Durability & security invariants (AGENTS.md Rules 1, 4, 5, 6, 7):**
//! - Durable sessions (`SessionHost::on_state`) store packages in `<state>/managed-pages.noindex/` with names
//!   `managed-<16hex>-<seq>.keptpages` so pasted/duplicated pages survive sleep, close, and restart, and are pruned
//!   by `RecordStore` only once no open, sleeping, or closed journal references them.
//! - Ephemeral sessions (no state folder) lazily create an exclusive OS-temp [`FreshDir`] (`0700` on Unix, never
//!   caller-controlled `$TMPDIR`, `.noindex`) owned exclusively by this clipboard instance.
//! - Quiet-run confinement is checked BEFORE writing any package file.
//! - At most [`MAX_COPY_PAGES`] (256) pages and [`MAX_CLIPBOARD_PACKAGE_BYTES`] (32 MiB, enforced before copying an
//!   oversized source and before committing output) per package.
//! - 1 active clipboard package per actor (`Person` vs `Agent` strictly isolated via `Actor::is_agent()`).
//! - Every selected source is verified unencrypted (failing closed on inspection error) AND checked against the
//!   parser agreement gate (`crate::agreement::check_sources`) before writing.
//! - Zero filesystem unlink calls happen while holding the session lock.

use crate::actor::Stake;
use crate::{Actor, AgentError, Code, SessionAccess, TabRef, exit, select};
use recto_core::save::{AddedFile, GoneHighlight, NewHighlight, PageRef, SaveError, SaveHooks, SaveRequest, Target};
use recto_platform::FileStamp;
use recto_platform::fresh::FreshDir;
use recto_session::edit::{AddedSource, PageSlot};
use recto_session::{DocLoader, Session, TabId};
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Maximum pages allowed in a single `page copy` or `page duplicate` operation.
pub const MAX_COPY_PAGES: usize = 256;
/// Maximum serialized byte size of one standalone page package (32 MiB).
pub const MAX_CLIPBOARD_PACKAGE_BYTES: u64 = 32 * 1024 * 1024;
/// Non-`.pdf` extension so Spotlight never indexes copied/duplicated page packages.
const PACKAGE_EXT: &str = "keptpages";

static NEXT_CLIPBOARD_ID: AtomicU64 = AtomicU64::new(1);

/// One immutable standalone PDF package holding copied pages.
#[derive(Clone, Debug)]
pub struct Package {
    pub token: String,
    pub path: PathBuf,
    /// Promoted durable path in `<state>/managed-pages.noindex` once pasted in a durable session.
    pub durable: Option<(PathBuf, FileStamp)>,
    pub page_count: u32,
    pub stamp: FileStamp,
    pub bytes: u64,
}

/// Pinned tab & revision identity so slow commands (`page blank`, `page paste`, `page duplicate`)
/// commit only to the exact tab and arrangement revision they snapshotted (surviving discard, sleep,
/// wake, and session restore, without cross-tab invalidation).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PinnedTarget {
    pub tab: TabId,
    pub tab_rev: (u64, u64),
    pub changes: Option<u64>,
    pub arrangement: Option<u64>,
    pub stamp: Option<FileStamp>,
    pub pages: u32,
}

impl PinnedTarget {
    pub(crate) fn capture<L: DocLoader>(session: &Session<L>, id: TabId) -> Self {
        let edits = session.lists().get(id);
        Self {
            tab: id,
            tab_rev: session.lists().tab_revision(id),
            changes: edits.map(recto_session::edit::PageEdits::changes),
            arrangement: edits.map(recto_session::edit::instances::arrangement_mark),
            stamp: session.tabs().own_stamp(id),
            pages: session.pages().count(id),
        }
    }

    pub(crate) fn matches<L: DocLoader>(&self, session: &Session<L>) -> bool {
        let edits = session.lists().get(self.tab);
        session.lists().tab_revision(self.tab) == self.tab_rev
            && edits.map(recto_session::edit::PageEdits::changes) == self.changes
            && edits.map(recto_session::edit::instances::arrangement_mark) == self.arrangement
            && session.tabs().own_stamp(self.tab) == self.stamp
            && session.pages().count(self.tab) == self.pages
    }
}

/// RAII pin keeping an in-flight package filename protected from concurrent `session restore` pruning
/// and ephemeral GC until its operation completes. Reference-counted so overlapping guards for the same
/// filename never drop each other's pin early.
pub(crate) struct InFlightGuard<'a> {
    clipboard: &'a PageClipboard,
    name: Option<String>,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if let Some(name) = self.name.take() {
            let mut guard = self.clipboard.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(count) = guard.in_flight.get_mut(&name) {
                if *count <= 1 {
                    guard.in_flight.remove(&name);
                } else {
                    *count -= 1;
                }
            }
        }
    }
}

/// RAII guard for `page paste`: keeps the chosen package pinned in `in_flight` across Lock #2, and if a fresh
/// durable promotion was written for this paste, publishes it to the clipboard cache on [`Self::commit`] or
/// unlinks the unshared file on drop if Lock #2 fails.
pub(crate) struct PasteGuard<'a> {
    clipboard: &'a PageClipboard,
    _in_flight: InFlightGuard<'a>,
    fresh_durable: Option<(Actor, String, PathBuf, FileStamp)>,
}

impl PasteGuard<'_> {
    /// Commits a freshly promoted durable package into the clipboard slot's cache (if the slot still holds
    /// the same token) and disarms failure cleanup. Call outside the session lock once Lock #2 succeeds.
    pub(crate) fn commit(mut self) {
        if let Some((actor, token, dst, stamp)) = self.fresh_durable.take() {
            let mut state = self.clipboard.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let slot = if actor.is_agent() { &mut state.agent } else { &mut state.person };
            if let Some(live) = slot.as_mut()
                && live.token == token
            {
                live.durable = Some((dst, stamp));
            }
        }
    }
}

impl Drop for PasteGuard<'_> {
    fn drop(&mut self) {
        if let Some((_, _, dst, _)) = self.fresh_durable.take() {
            // Unlink the unshared, uncommitted durable file BEFORE `_in_flight` drops so a failed paste
            // (e.g. tab changed, closed, or limit exceeded) never leaks durable packages on disk.
            let _ = std::fs::remove_file(dst);
        }
    }
}

#[derive(Default)]
struct State {
    person: Option<Package>,
    agent: Option<Package>,
    /// Reference-counted package filenames currently being read/written/promoted outside the session lock so
    /// neither concurrent `session restore` pruning nor ephemeral GC can unlink them before insertion commits.
    in_flight: HashMap<String, usize>,
    /// Retired ephemeral package paths waiting for safe unlink once unreferenced (bounded: durable packages
    /// are owned and pruned by `RecordStore`, never accumulated here).
    retired_ephemeral: Vec<PathBuf>,
    next_seq: u64,
}

fn pin_in_flight_locked(state: &mut State, path: &Path) -> Option<String> {
    let name = path.file_name().and_then(|n| n.to_str()).map(str::to_string)?;
    *state.in_flight.entry(name.clone()).or_insert(0) += 1;
    Some(name)
}

/// Session-scoped bounded page clipboard store with strict Person vs Agent isolation.
///
/// - Unpasted `page copy` packages live exclusively in a process-scoped OS-temp [`FreshDir`] (removed on
///   drop, never touching durable state and never colliding across App vs Windowless processes).
/// - In durable sessions (`in_durable_dir`), `page paste` promotes a copied package once outside the session
///   lock into `<state>/managed-pages.noindex/managed-<hex>-<seq>.keptpages`, and `page duplicate` writes
///   directly there, so pasted/duplicated pages survive sleep, close, and restart and are pruned safely by
///   `RecordStore`.
pub struct PageClipboard {
    durable_dir: Option<PathBuf>,
    ephemeral_dir: OnceLock<Result<FreshDir, String>>,
    salt: u64,
    state: Mutex<State>,
}

impl Default for PageClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl PageClipboard {
    /// Ephemeral session clipboard backed by an exclusively created OS-temp [`FreshDir`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            durable_dir: None,
            ephemeral_dir: OnceLock::new(),
            salt: make_salt(),
            state: Mutex::new(State::default()),
        }
    }

    /// Durable session clipboard promoting pasted/duplicated packages into `dir` (`<state>/managed-pages.noindex`).
    #[must_use]
    pub fn in_durable_dir(dir: PathBuf) -> Self {
        Self {
            durable_dir: Some(dir),
            ephemeral_dir: OnceLock::new(),
            salt: make_salt(),
            state: Mutex::new(State::default()),
        }
    }

    fn is_durable(&self) -> bool {
        self.durable_dir.is_some()
    }

    /// Whether `path` lies inside either the durable or ephemeral private clipboard directory (used by `file_wall`
    /// to prevent direct `open` or `page insert` bypassing actor isolation).
    pub(crate) fn contains_path(&self, path: &Path) -> bool {
        let mut dirs: Vec<&Path> = Vec::with_capacity(2);
        if let Some(dir) = &self.durable_dir {
            dirs.push(dir.as_path());
        }
        if let Some(Ok(fresh)) = self.ephemeral_dir.get() {
            dirs.push(fresh.path());
        }
        for dir in dirs {
            if path.starts_with(dir) {
                return true;
            }
            if let (Ok(real_dir), Some(real_path)) = (dir.canonicalize(), recto_platform::run_folders::resolved(path))
                && real_path.starts_with(&real_dir)
            {
                return true;
            }
        }
        false
    }

    /// Returns any promoted durable managed-package filenames currently held in live clipboard slots or
    /// actively in flight so mid-session `session restore` never prunes them.
    #[must_use]
    pub fn live_file_names(&self) -> Vec<String> {
        let guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .person
            .iter()
            .chain(guard.agent.iter())
            .filter_map(|pkg| pkg.durable.as_ref())
            .filter_map(|(path, _)| path.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .chain(guard.in_flight.keys().cloned())
            .collect()
    }

    /// Pins `path`'s basename in `in_flight` until the returned RAII guard drops.
    pub(crate) fn guard_in_flight(&self, path: &Path) -> InFlightGuard<'_> {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let name = pin_in_flight_locked(&mut guard, path);
        drop(guard);
        InFlightGuard { clipboard: self, name }
    }

    fn ensure_ephemeral_dir(&self) -> Result<&Path, AgentError> {
        let res = self.ephemeral_dir.get_or_init(|| {
            let base = recto_platform::local::system_temp_dir().ok_or_else(|| "system temporary directory is unavailable".to_string())?;
            FreshDir::new_in(&base, "recto-pkg-", ".noindex").map_err(|e| e.to_string())
        });
        match res {
            Ok(fresh) => Ok(fresh.path()),
            Err(_) => Err(AgentError::new(
                Code::WRITE_FAILED,
                "RectoPDF couldn't prepare its temporary folder for copied pages.",
                exit::FAILED,
            )),
        }
    }

    fn ensure_durable_dir(&self) -> Result<&Path, AgentError> {
        let dir = self.durable_dir.as_deref().ok_or_else(|| {
            AgentError::new(
                Code::WRITE_FAILED,
                "RectoPDF couldn't prepare its private folder for copied pages.",
                exit::FAILED,
            )
        })?;
        recto_platform::local::ensure_private_dir(dir).map_err(|_| {
            AgentError::new(
                Code::WRITE_FAILED,
                "RectoPDF couldn't prepare its private folder for copied pages.",
                exit::FAILED,
            )
        })?;
        // Match RecordStore's backup-exclusion policy: managed page packages are part of undo/edit history.
        if !recto_platform::local::is_excluded_from_backups(dir) {
            let _ = recto_platform::local::exclude_from_backups(dir);
        }
        Ok(dir)
    }

    fn allocate_in<A: SessionAccess>(&self, access: &A, dir: &Path, prefix: &str) -> Result<PathBuf, AgentError> {
        // Resolve ONLY the parent directory — never follow a pre-existing symlink at the target filename!
        let real_dir = dir.canonicalize().map_err(|_| {
            AgentError::new(
                Code::WRITE_FAILED,
                "RectoPDF couldn't resolve its private folder for copied pages.",
                exit::FAILED,
            )
        })?;
        for _ in 0..64 {
            let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.next_seq = guard.next_seq.saturating_add(1);
            let seq = guard.next_seq;
            drop(guard);
            let path = real_dir.join(format!("{prefix}-{:016x}-{seq}.{PACKAGE_EXT}", self.salt));
            if let Some(folders) = access.confinement()
                && !folders.admits_resolved(&path)
            {
                return Err(crate::quiet_files::outside_the_run(&path));
            }
            if std::fs::symlink_metadata(&path).is_err() {
                return Ok(path);
            }
        }
        Err(AgentError::new(
            Code::WRITE_FAILED,
            "RectoPDF couldn't allocate a fresh file for copied pages.",
            exit::FAILED,
        ))
    }

    /// Allocates a unique resolved path in the process-scoped ephemeral `FreshDir` for an unpasted `page copy`,
    /// checking quiet-run confinement BEFORE writing any file.
    pub fn next_copy_path<A: SessionAccess>(&self, access: &A) -> Result<PathBuf, AgentError> {
        let dir = self.ensure_ephemeral_dir()?;
        self.allocate_in(access, dir, "managed")
    }

    /// Allocates a unique resolved path in durable storage (if durable) or ephemeral `FreshDir` with `prefix`,
    /// checking quiet-run confinement AND pinning the filename in `in_flight` BEFORE any file is written on disk.
    pub(crate) fn next_managed_path<A: SessionAccess>(&self, access: &A, prefix: &str) -> Result<(PathBuf, InFlightGuard<'_>), AgentError> {
        let dir = if self.is_durable() {
            self.ensure_durable_dir()?
        } else {
            self.ensure_ephemeral_dir()?
        };
        let path = self.allocate_in(access, dir, prefix)?;
        let guard = self.guard_in_flight(&path);
        Ok((path, guard))
    }

    /// Allocates a unique resolved path in durable storage (if durable) or ephemeral `FreshDir` for `page duplicate`,
    /// checking quiet-run confinement AND pinning the filename in `in_flight` BEFORE any file is written on disk.
    pub(crate) fn next_duplicate_path<A: SessionAccess>(&self, access: &A) -> Result<(PathBuf, InFlightGuard<'_>), AgentError> {
        self.next_managed_path(access, "managed-dup")
    }

    /// Replaces `actor`'s single clipboard slot, retiring any previous ephemeral package path for deferred GC.
    pub fn put(&self, actor: Actor, path: PathBuf, page_count: u32, stamp: FileStamp, bytes: u64) -> Package {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.next_seq = guard.next_seq.saturating_add(1);
        let seq = guard.next_seq;
        let token = format!("pg-{:08x}-{seq:08x}", (self.salt ^ seq.wrapping_mul(0x517c_c1b7_2722_0a95)) as u32);
        let pkg = Package {
            token,
            path,
            durable: None,
            page_count,
            stamp,
            bytes,
        };
        let slot = if actor.is_agent() { &mut guard.agent } else { &mut guard.person };
        if let Some(old) = slot.replace(pkg.clone()) {
            guard.retired_ephemeral.push(old.path);
        }
        pkg
    }

    /// Looks up `token` exclusively in `actor`'s clipboard slot.
    pub fn get(&self, actor: Actor, token: &str) -> Option<Package> {
        let guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = if actor.is_agent() { guard.agent.as_ref() } else { guard.person.as_ref() };
        slot.filter(|pkg| pkg.token == token).cloned()
    }

    /// Resolves (and, in durable mode, promotes once outside any session lock) the managed package file to insert
    /// for `token`. Acquires the `in_flight` pin atomically with clipboard lookup (and BEFORE publishing any fresh
    /// durable file on disk), returning a [`PasteGuard`] that commits the durable cache entry on success or
    /// unlinks an unshared fresh promotion on failure.
    pub(crate) fn ensure_paste_path<A: SessionAccess>(
        &self,
        access: &A,
        actor: Actor,
        token: &str,
    ) -> Result<(PathBuf, u32, FileStamp, PasteGuard<'_>), AgentError> {
        let (pkg, ephemeral_pin, cached_durable) = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let pkg = {
                let slot = if actor.is_agent() { state.agent.as_ref() } else { state.person.as_ref() };
                slot.filter(|pkg| pkg.token == token).cloned()
            }
            .ok_or_else(|| {
                AgentError::new(Code::NO_SUCH_CLIPBOARD, "No copied pages match that token.", exit::NOT_FOUND)
                    .then("Run `recto page copy <pages>` first to get a token.")
            })?;
            // Pin the ephemeral source atomically with lookup so concurrent copy + GC can never unlink it
            // while this paste is reading or returning it.
            let ephemeral_name = pin_in_flight_locked(&mut state, &pkg.path);
            let ephemeral_pin = InFlightGuard {
                clipboard: self,
                name: ephemeral_name,
            };
            // In durable mode, also pin any cached durable path atomically under the SAME lock so a concurrent
            // copy replacing the slot + `session restore` can never classify the durable file as orphaned.
            let cached_durable = if self.is_durable() {
                pkg.durable.as_ref().map(|(durable_path, durable_stamp)| {
                    let durable_name = pin_in_flight_locked(&mut state, durable_path);
                    let durable_pin = InFlightGuard {
                        clipboard: self,
                        name: durable_name,
                    };
                    (durable_path.clone(), *durable_stamp, durable_pin)
                })
            } else {
                None
            };
            (pkg, ephemeral_pin, cached_durable)
        };
        if !self.is_durable() {
            return Ok((
                pkg.path,
                pkg.page_count,
                pkg.stamp,
                PasteGuard {
                    clipboard: self,
                    _in_flight: ephemeral_pin,
                    fresh_durable: None,
                },
            ));
        }
        if let Some((durable_path, durable_stamp, durable_pin)) = cached_durable {
            if recto_platform::file_stamp(&durable_path).is_ok_and(|now| now == durable_stamp) {
                drop(ephemeral_pin);
                return Ok((
                    durable_path,
                    pkg.page_count,
                    durable_stamp,
                    PasteGuard {
                        clipboard: self,
                        _in_flight: durable_pin,
                        fresh_durable: None,
                    },
                ));
            }
            drop(durable_pin);
        }
        let dir = self.ensure_durable_dir()?;
        let dst = self.allocate_in(access, dir, "managed")?;
        // Pin `dst` in `in_flight` BEFORE publishing on disk so a concurrent `session restore` never prunes it!
        let dst_pin = self.guard_in_flight(&dst);
        let bytes = recto_platform::local::read_private_file(&pkg.path, MAX_CLIPBOARD_PACKAGE_BYTES)
            .ok()
            .flatten()
            .ok_or_else(|| AgentError::new(Code::WRITE_FAILED, "RectoPDF couldn't read the copied pages package.", exit::FAILED))?;
        drop(ephemeral_pin);
        let (temp, mut file) = crate::render::OwnTemp::create(&dst)?;
        let wrote = (|| -> std::io::Result<()> {
            recto_platform::local::make_private_file(&temp.path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        if wrote.is_err() {
            return Err(AgentError::new(
                Code::WRITE_FAILED,
                "RectoPDF couldn't store the pasted pages in its private folder.",
                exit::FAILED,
            ));
        }
        crate::render::publish_picture(&temp.path, &dst)?;
        drop(temp);
        let _ = recto_platform::local::sync_folder_of(&dst);
        let stamp = match recto_platform::file_stamp(&dst) {
            Ok(stamp) => stamp,
            Err(_) => {
                let _ = std::fs::remove_file(&dst);
                return Err(AgentError::new(
                    Code::WRITE_FAILED,
                    "RectoPDF couldn't verify the pasted pages in its private folder.",
                    exit::FAILED,
                ));
            }
        };
        Ok((
            dst.clone(),
            pkg.page_count,
            stamp,
            PasteGuard {
                clipboard: self,
                _in_flight: dst_pin,
                fresh_durable: Some((actor, token.to_string(), dst, stamp)),
            },
        ))
    }

    /// Tracks an ephemeral duplicated package for deferred GC once unreferenced. In durable mode, duplicated
    /// packages live in `<state>/managed-pages.noindex` and are owned by `RecordStore`, so nothing accumulates here.
    pub fn track_duplicated(&self, path: PathBuf) {
        if !self.is_durable() {
            let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retired_ephemeral.push(path);
        }
    }

    /// Computes which retired ephemeral package files are strictly safe to unlink WITHOUT performing any disk I/O
    /// under the session lock. Call [`remove_files`] with the returned paths AFTER releasing the session lock.
    pub fn collect_gc<L: DocLoader>(&self, session: &Session<L>) -> Vec<PathBuf> {
        let any_asleep = session.tabs().iter().any(|tab| session.lists().is_asleep(tab.id));
        let mut referenced: HashSet<PathBuf> = HashSet::new();
        for tab in session.tabs().iter() {
            if let Some(edits) = session.lists().get(tab.id) {
                for added in edits.added_sources() {
                    if added.managed {
                        referenced.insert(added.path.to_path_buf());
                    }
                }
            }
        }
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pkg) = &guard.person {
            referenced.insert(pkg.path.clone());
        }
        if let Some(pkg) = &guard.agent {
            referenced.insert(pkg.path.clone());
        }
        let durable = self.is_durable();
        let mut keep = Vec::new();
        let mut unlink = Vec::new();
        for path in std::mem::take(&mut guard.retired_ephemeral) {
            let pinned = path.file_name().and_then(|n| n.to_str()).is_some_and(|name| guard.in_flight.contains_key(name));
            if referenced.contains(&path) || pinned || (!durable && any_asleep) {
                keep.push(path);
            } else {
                unlink.push(path);
            }
        }
        guard.retired_ephemeral = keep;
        unlink
    }
}

/// Unlinks retired package paths collected by [`PageClipboard::collect_gc`] outside any session lock.
pub fn remove_files(paths: Vec<PathBuf>) {
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

fn make_salt() -> u64 {
    let id = NEXT_CLIPBOARD_ID.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    nanos ^ (u64::from(std::process::id()) << 32) ^ id.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// Snapshot of the selected pages to materialize into a standalone PDF package.
struct PackageSnapshot {
    pinned: PinnedTarget,
    own_path: PathBuf,
    own_stamp: Option<FileStamp>,
    own_file_pages: u32,
    selected_slots: Vec<PageSlot>,
    added: Vec<AddedSource>,
    highlights: Vec<(u32, Vec<[f32; 4]>)>,
    gone: Vec<GoneHighlight>,
    text_edits: Vec<(u32, Vec<recto_core::text_edit::TextReplacement>)>,
    box_edits: Vec<recto_core::save::PageBoxChange>,
}

/// Captures the selected edited pages (including rotations, blank pages, unsaved highlights, and removed file
/// highlights) under ONE session lock acquisition (optionally enforcing owner-edits-at-stake for `duplicate`),
/// then verifies encryption & parser agreement and writes a self-contained immutable `.keptpages` PDF outside the lock.
pub(crate) fn build_package<A: SessionAccess>(
    access: &A,
    actor: Actor,
    tab: &TabRef,
    runs: &[(u32, u32)],
    out_path: &Path,
    check_owner_edits: bool,
) -> Result<(PinnedTarget, u32, FileStamp, u64), AgentError> {
    build_package_with_limit(access, actor, tab, runs, out_path, check_owner_edits, MAX_CLIPBOARD_PACKAGE_BYTES)
}

pub(crate) fn build_package_pinned<A: SessionAccess>(
    access: &A,
    actor: Actor,
    expected_from: &PinnedTarget,
    runs: &[(u32, u32)],
    out_path: &Path,
    check_owner_edits: bool,
) -> Result<(PinnedTarget, u32, FileStamp, u64), AgentError> {
    let total_pages: u64 = runs.iter().map(|&(_, len)| u64::from(len)).sum();
    if total_pages == 0 {
        return Err(AgentError::new(Code::BAD_PAGES, "Choose at least one page.", exit::FAILED));
    }
    if total_pages > MAX_COPY_PAGES as u64 {
        return Err(AgentError::new(
            Code::TOO_MANY_PAGES,
            format!("You can copy or duplicate at most {MAX_COPY_PAGES} pages at a time."),
            exit::FAILED,
        )
        .then("Select fewer pages and copy them in smaller groups."));
    }
    let snapshot = snapshot_selection_ext(
        access,
        actor,
        &TabRef::Id(expected_from.tab),
        SelectionSpec::Runs(runs),
        Some(expected_from),
        check_owner_edits,
        false,
    )?;
    let (page_count, stamp, bytes) = write_package(&snapshot, out_path, MAX_CLIPBOARD_PACKAGE_BYTES)?;
    Ok((snapshot.pinned, page_count, stamp, bytes))
}

pub(crate) fn build_package_with_limit<A: SessionAccess>(
    access: &A,
    actor: Actor,
    tab: &TabRef,
    runs: &[(u32, u32)],
    out_path: &Path,
    check_owner_edits: bool,
    max_output_bytes: u64,
) -> Result<(PinnedTarget, u32, FileStamp, u64), AgentError> {
    let total_pages: u64 = runs.iter().map(|&(_, len)| u64::from(len)).sum();
    if total_pages == 0 {
        return Err(AgentError::new(Code::BAD_PAGES, "Choose at least one page.", exit::FAILED));
    }
    if total_pages > MAX_COPY_PAGES as u64 {
        return Err(AgentError::new(
            Code::TOO_MANY_PAGES,
            format!("You can copy or duplicate at most {MAX_COPY_PAGES} pages at a time."),
            exit::FAILED,
        )
        .then("Select fewer pages and copy them in smaller groups."));
    }
    let snapshot = snapshot_selection_ext(access, actor, tab, SelectionSpec::Runs(runs), None, check_owner_edits, false)?;
    let (page_count, stamp, bytes) = write_package(&snapshot, out_path, max_output_bytes)?;
    Ok((snapshot.pinned, page_count, stamp, bytes))
}

/// Atomically resolves `pages_spec` and extracts selected edited pages of `tab` to a brand-new standalone PDF
/// at `out_path` in ONE lock (so an intervening reorder cannot change which pages the range selects — Astra M5 R3).
pub(crate) fn extract_selection_spec<A: SessionAccess>(
    access: &A,
    actor: Actor,
    tab: &TabRef,
    pages_spec: &str,
    out_path: &Path,
    replace: bool,
) -> Result<(TabId, u32, u64), AgentError> {
    let snapshot = snapshot_selection_ext(access, actor, tab, SelectionSpec::Spec(pages_spec), None, false, actor.sees_protected())?;
    let persons_keys = access.persons_keys(actor);
    let password = persons_keys
        .as_ref()
        .zip(snapshot.own_stamp)
        .and_then(|(keys, stamp)| keys.for_identity((stamp.device, stamp.inode)));
    let (pages, bytes) = write_extract(&snapshot, password.as_deref(), out_path, replace)?;
    Ok((snapshot.pinned.tab, pages, bytes))
}

enum SelectionSpec<'a> {
    Runs(&'a [(u32, u32)]),
    Spec(&'a str),
}

fn expand_selected_positions(spec: SelectionSpec<'_>, page_count: u32) -> Result<Vec<u32>, AgentError> {
    let owned;
    let runs: &[(u32, u32)] = match spec {
        SelectionSpec::Runs(r) => r,
        SelectionSpec::Spec(raw) => {
            owned = if raw == "all" { vec![(0, page_count)] } else { crate::parse_page_runs(raw)? };
            &owned
        }
    };
    let total_pages: u64 = runs.iter().map(|&(_, len)| u64::from(len)).sum();
    if total_pages == 0 {
        return Err(AgentError::new(Code::BAD_PAGES, "Choose at least one page.", exit::FAILED));
    }
    if total_pages > recto_session::edit::MAX_PAGES as u64 {
        return Err(AgentError::new(Code::TOO_MANY_PAGES, "Too many pages selected.", exit::FAILED));
    }
    let mut positions = Vec::with_capacity(total_pages as usize);
    for &(start, len) in runs {
        if u64::from(start) + u64::from(len) > u64::from(page_count) {
            return Err(AgentError::new(Code::PAGE_OUT_OF_RANGE, "That page isn't in this document.", exit::FAILED));
        }
        for pos in start..start + len {
            positions.push(pos);
        }
    }
    Ok(positions)
}

fn snapshot_selection_ext<A: SessionAccess>(
    access: &A,
    actor: Actor,
    tab: &TabRef,
    spec: SelectionSpec<'_>,
    expected_pinned: Option<&PinnedTarget>,
    check_owner_edits: bool,
    allow_protected_person: bool,
) -> Result<PackageSnapshot, AgentError> {
    access
        .with(|s| {
            let id = select(s, tab)?;
            if let Some(expected) = expected_pinned
                && !expected.matches(s)
            {
                return Err(AgentError::new(
                    Code::BUSY,
                    "The source document changed while preparing the transfer, so nothing was copied.",
                    exit::BUSY,
                ));
            }
            if check_owner_edits {
                actor.refuse_owner_edits_at_stake(s, Stake::UndoneSteps(id))?;
            }
            if let Some(refused) = crate::unfit::refusal(s.notices().fit(id), crate::unfit::Asked::Save) {
                return Err(refused);
            }
            let rec = s
                .tabs()
                .tab(id)
                .ok_or_else(|| AgentError::new(Code::NO_SUCH_TAB, "That tab isn't open.", exit::NOT_FOUND))?;
            if rec.renderer_only {
                return Err(AgentError::new(
                    Code::RENDERER_ONLY,
                    "This PDF could only be read by the renderer, so its pages can't be copied as a standalone PDF.",
                    exit::FAILED,
                ));
            }
            if rec.is_doclang() {
                return Err(AgentError::new(
                    Code::DOCLANG_READ_ONLY,
                    "This document isn't a PDF yet, so its pages can't be copied directly.",
                    exit::FAILED,
                ));
            }
            if (!allow_protected_person || !actor.sees_protected()) && s.tabs().withheld_from_agents(id) {
                if !actor.sees_protected() {
                    return Err(crate::protected_refusal());
                }
                return Err(AgentError::new(
                    Code::PROTECTED,
                    "Copying or duplicating pages from a password-protected PDF isn't supported yet, so its pages are never written unencrypted to disk.",
                    exit::PROTECTED,
                ));
            }
            let own_path = s
                .tabs()
                .path_of(id)
                .ok_or_else(|| AgentError::new(Code::OUTSIDE_QUIET_RUN, recto_session::confined::OUTSIDE_WORDS, exit::FAILED))?;
            let own_stamp = s.tabs().own_stamp(id);
            let page_count = s.pages().count(id);
            let pinned = PinnedTarget::capture(s, id);
            let selected_positions = expand_selected_positions(spec, page_count)?;
            let (own_file_pages, selected_slots, added, highlights, hidden_keys, text_edits, box_edits) = match s.lists().get(id) {
                None => {
                    let slots = selected_positions
                        .iter()
                        .map(|&page| PageSlot {
                            source: 0,
                            page,
                            quarter_turns: 0,
                        })
                        .collect();
                    (rec.page_count, slots, Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
                }
                Some(edits) => {
                    let slots: Vec<PageSlot> = selected_positions.iter().filter_map(|&pos| edits.slots().get(pos as usize).copied()).collect();
                    let pos_to_pkg: HashMap<u32, u32> = selected_positions
                        .iter()
                        .enumerate()
                        .map(|(pkg_idx, &old_pos)| (old_pos, u32::try_from(pkg_idx).unwrap_or(0)))
                        .collect();
                    let placed = edits
                        .marks()
                        .on_positions_checked(edits.slots(), recto_session::edit::instances::slot_ids(edits))
                        .map_err(|_| {
                            AgentError::new(
                                Code::TOO_MANY_HIGHLIGHTS,
                                "This document has too many unsaved highlights to copy these pages.",
                                exit::FAILED,
                            )
                        })?;
                    let mut highlights = Vec::new();
                    for (old_pos, mark) in placed {
                        if let Some(&pkg_pos) = pos_to_pkg.get(&old_pos) {
                            highlights.push((pkg_pos, mark.rects.iter().map(|r| [r.x, r.y, r.width, r.height]).collect()));
                        }
                    }
                    let hidden_keys = edits.marks().hidden().to_vec();
                    let text_edits = recto_session::edit::text::for_selected_positions(edits, &selected_positions);
                    let box_edits = recto_session::edit::page_box::for_selected_positions(edits, &selected_positions);
                    (
                        edits.file_pages(),
                        slots,
                        edits.added_sources().to_vec(),
                        highlights,
                        hidden_keys,
                        text_edits,
                        box_edits,
                    )
                }
            };
            Ok::<_, AgentError>((
                pinned,
                own_path,
                own_stamp,
                own_file_pages,
                selected_slots,
                added,
                highlights,
                hidden_keys,
                text_edits,
                box_edits,
            ))
        })
        .and_then(
            |(pinned, own_path, own_stamp, own_file_pages, selected_slots, added, highlights, hidden_keys, text_edits, box_edits)| {
                let gone = map_hidden_highlights_off_lock(&selected_slots, hidden_keys)?;
                Ok(PackageSnapshot {
                    pinned,
                    own_path,
                    own_stamp,
                    own_file_pages,
                    selected_slots,
                    added,
                    highlights,
                    gone,
                    text_edits,
                    box_edits,
                })
            },
        )
}

/// S20: Builds a reverse `source0_page -> output positions` index ONCE off-lock (O(N + H) instead of O(N × H)
/// under the session lock), preserving duplicate slots accurately.
fn map_hidden_highlights_off_lock(
    selected_slots: &[PageSlot],
    hidden_keys: Vec<recto_session::edit::marks::FileKey>,
) -> Result<Vec<GoneHighlight>, AgentError> {
    let mut gone = Vec::new();
    if hidden_keys.is_empty() {
        return Ok(gone);
    }
    let mut src0_positions: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pkg_idx, slot) in selected_slots.iter().enumerate() {
        if slot.source == 0 {
            src0_positions.entry(slot.page).or_default().push(u32::try_from(pkg_idx).unwrap_or(0));
        }
    }
    for key in hidden_keys {
        if let Some(positions) = src0_positions.get(&key.page) {
            for &position in positions {
                if gone.len() >= recto_core::save::MAX_GONE {
                    return Err(AgentError::new(
                        Code::TOO_MANY_HIGHLIGHTS,
                        "This document has too many highlight removals to copy these pages.",
                        exit::FAILED,
                    ));
                }
                gone.push(GoneHighlight {
                    position,
                    index: key.index,
                    rect: key.rect,
                });
            }
        }
    }
    Ok(gone)
}

struct PackageHooks {
    max_output_bytes: u64,
}
impl SaveHooks for PackageHooks {
    fn may_rewrite(&self) -> bool {
        true
    }
    fn max_output_bytes(&self) -> Option<u64> {
        Some(self.max_output_bytes)
    }
}

/// Checks that one non-blank source is readable and unencrypted (failing closed on any error).
fn verify_unencrypted_source(path: &Path) -> Result<(), AgentError> {
    match recto_core::save::open_for_save_with_password(path, None) {
        Ok(reader) if reader.is_encrypted() => Err(AgentError::new(
            Code::PROTECTED,
            "Copying or duplicating pages from an encrypted PDF isn't supported yet, so its pages are never written unencrypted to disk.",
            exit::PROTECTED,
        )),
        Ok(_) => Ok(()),
        Err(SaveError::Protected { .. } | SaveError::AddedFileProtected { .. }) => Err(AgentError::new(
            Code::PROTECTED,
            "Copying or duplicating pages from an encrypted PDF isn't supported yet, so its pages are never written unencrypted to disk.",
            exit::PROTECTED,
        )),
        Err(other) => Err(AgentError::new(Code::lower(other.code()), other.message(), exit::FAILED)),
    }
}

fn write_package(snapshot: &PackageSnapshot, out_path: &Path, max_output_bytes: u64) -> Result<(u32, FileStamp, u64), AgentError> {
    // Pick base source: source 0 if ANY selected slot comes from the tab's own file (preserving GoneHighlights);
    // otherwise the first selected slot's source (so copying only blank or added pages never triggers NoPagesLeft).
    let base_source = if snapshot.selected_slots.iter().any(|slot| slot.source == 0) {
        0u16
    } else {
        snapshot.selected_slots[0].source
    };

    let resolve_source = |source: u16| -> Result<(PathBuf, u32, Option<FileStamp>, bool), AgentError> {
        if source == 0 {
            return Ok((snapshot.own_path.clone(), snapshot.own_file_pages, snapshot.own_stamp, false));
        }
        let added = snapshot
            .added
            .get(usize::from(source) - 1)
            .ok_or_else(|| AgentError::new(Code::INTERNAL, "A selected page's source wasn't found.", exit::FAILED))?;
        if let Some(size) = added.blank {
            let [w, h] = size.to_pt();
            let path = recto_core::blank::materialize_blank(w, h)
                .map_err(|_| AgentError::new(Code::WRITE_FAILED, "RectoPDF couldn't prepare the blank page for copying.", exit::FAILED))?;
            let stamp = recto_platform::file_stamp(&path).ok();
            Ok((path, 1, stamp, true))
        } else {
            Ok((added.path.to_path_buf(), added.page_count, added.stamp, false))
        }
    };

    let (base_path, base_pages, base_stamp, base_is_blank) = resolve_source(base_source)?;
    let mut source_remap: HashMap<u16, u16> = HashMap::new();
    source_remap.insert(base_source, 0);
    let mut extra_sources: Vec<(PathBuf, u32, Option<FileStamp>, bool)> = Vec::new();
    let mut page_refs: Vec<PageRef> = Vec::with_capacity(snapshot.selected_slots.len());
    for slot in &snapshot.selected_slots {
        let mapped = match source_remap.get(&slot.source) {
            Some(&idx) => idx,
            None => {
                let resolved = resolve_source(slot.source)?;
                extra_sources.push(resolved);
                let idx = u16::try_from(extra_sources.len())
                    .map_err(|_| AgentError::new(Code::TOO_MANY_SOURCES, "Too many PDFs referenced by copied pages.", exit::FAILED))?;
                source_remap.insert(slot.source, idx);
                idx
            }
        };
        page_refs.push(PageRef {
            source: mapped,
            page: slot.page,
            quarter_turns: slot.quarter_turns,
        });
    }

    // Blocking #3: Verify EVERY non-blank selected source is unencrypted (fail closed on any open error).
    if !base_is_blank {
        verify_unencrypted_source(&base_path)?;
    }
    for (path, _, _, is_blank) in &extra_sources {
        if !*is_blank {
            verify_unencrypted_source(path)?;
        }
    }

    // Blocking #4: Run the parser agreement gate across EVERY non-blank selected source before writing!
    let mut to_check: Vec<(&Path, Option<FileStamp>, bool)> = Vec::new();
    if !base_is_blank {
        to_check.push((base_path.as_path(), base_stamp, base_source != 0));
    }
    for (path, _, stamp, is_blank) in &extra_sources {
        if !*is_blank {
            to_check.push((path.as_path(), *stamp, true));
        }
    }
    if let Some(refusal) = crate::agreement::check_sources(to_check.into_iter()) {
        return Err(refusal);
    }

    let added_files: Vec<AddedFile<'_>> = extra_sources
        .iter()
        .map(|(path, page_count, stamp, _)| AddedFile {
            path,
            page_count: *page_count,
            stamp: *stamp,
        })
        .collect();
    let new_highlights: Vec<NewHighlight<'_>> = snapshot
        .highlights
        .iter()
        .map(|(position, rects)| NewHighlight { position: *position, rects })
        .collect();
    let gone = if base_source == 0 { snapshot.gone.as_slice() } else { &[] };
    let text_edits: Vec<recto_core::text_edit::PageTextEdit<'_>> = snapshot
        .text_edits
        .iter()
        .map(|(position, replacements)| recto_core::text_edit::PageTextEdit {
            position: *position,
            replacements,
        })
        .collect();
    let request = SaveRequest {
        path: &base_path,
        stamp: base_stamp,
        file_pages: base_pages,
        pages: &page_refs,
        added: &added_files,
        highlights: &new_highlights,
        highlights_gone: gone,
        text_edits: &text_edits,
        box_edits: &snapshot.box_edits,
    };
    let mut hooks = PackageHooks { max_output_bytes };
    // Never unlink `out_path` on writer error: `lopdf` removes its own temporary file on failure, and `Target::NewFile`
    // may have refused because a pre-existing file sat at `out_path` (which we must never delete!).
    let outcome = recto_core::save::save_with_password(&request, None, Target::NewFile(out_path), None, &mut hooks).map_err(|err| match err {
        SaveError::Protected { .. } | SaveError::AddedFileProtected { .. } => AgentError::new(
            Code::PROTECTED,
            "Copying or duplicating pages from an encrypted PDF isn't supported yet.",
            exit::PROTECTED,
        ),
        SaveError::TooLarge => AgentError::new(
            Code::CLIPBOARD_TOO_LARGE,
            "Those copied pages exceed the 32 MiB clipboard package limit.",
            exit::FAILED,
        )
        .then("Copy fewer pages at a time."),
        other => AgentError::new(Code::lower(other.code()), other.message(), exit::FAILED),
    })?;
    // Normalize permissions to 0600 before recording the final stamp so copying a group-writable (0664) source
    // never produces a package that `read_private_file` refuses during durable paste promotion.
    recto_platform::local::make_private_file(out_path).map_err(|_| {
        let _ = std::fs::remove_file(out_path);
        AgentError::new(Code::WRITE_FAILED, "RectoPDF couldn't secure the copied page package.", exit::FAILED)
    })?;
    if outcome.new_len > max_output_bytes {
        let _ = std::fs::remove_file(out_path);
        return Err(AgentError::new(
            Code::CLIPBOARD_TOO_LARGE,
            "Those copied pages exceed the 32 MiB clipboard package limit.",
            exit::FAILED,
        )
        .then("Copy fewer pages at a time."));
    }
    let stamp = recto_platform::file_stamp(out_path).map_err(|_| {
        let _ = std::fs::remove_file(out_path);
        AgentError::new(Code::WRITE_FAILED, "RectoPDF couldn't verify the copied page package.", exit::FAILED)
    })?;
    Ok((outcome.pages, stamp, outcome.new_len))
}

/// Rejects `out_path` if it aliases `own_path` or any added source file by `(device, inode)` or canonical path,
/// ensuring extraction can NEVER overwrite the original or any input PDF even with `--replace` (Astra M5 B2).
fn refuse_overwrite_of_sources(out_path: &Path, own_path: &Path, own_stamp: Option<FileStamp>, added: &[AddedSource]) -> Result<(), AgentError> {
    let out_stamp = recto_platform::file_stamp(out_path).ok();
    let out_canon = std::fs::canonicalize(out_path).ok();
    let matches_input = |input_path: &Path, input_stamp: Option<FileStamp>| -> bool {
        if input_path == out_path {
            return true;
        }
        if let (Some(os), Some(is)) = (out_stamp, input_stamp.or_else(|| recto_platform::file_stamp(input_path).ok()))
            && os.device == is.device
            && os.inode == is.inode
        {
            return true;
        }
        if let (Some(oc), Ok(ic)) = (&out_canon, std::fs::canonicalize(input_path))
            && *oc == ic
        {
            return true;
        }
        false
    };
    if matches_input(own_path, own_stamp) || added.iter().any(|a| a.blank.is_none() && matches_input(&a.path, a.stamp)) {
        return Err(AgentError::new(
            Code::USAGE,
            "Extracting can't overwrite the original or an input PDF. Choose a different output file.",
            exit::USAGE,
        ));
    }
    Ok(())
}

/// Writes `snapshot`'s selected pages to a brand-new standalone PDF at `out_path` (or replaces `out_path` when
/// `replace == true`), preserving original document identity, source-overwrite protection, and encryption via
/// `password` even when only inserted/blank pages are selected (Astra M5 B2).
fn write_extract(snapshot: &PackageSnapshot, password: Option<&recto_core::Password>, out_path: &Path, replace: bool) -> Result<(u32, u64), AgentError> {
    refuse_overwrite_of_sources(out_path, &snapshot.own_path, snapshot.own_stamp, &snapshot.added)?;
    let resolve_added = |source: u16| -> Result<(PathBuf, u32, Option<FileStamp>), AgentError> {
        let added = snapshot
            .added
            .get(usize::from(source) - 1)
            .ok_or_else(|| AgentError::new(Code::INTERNAL, "A selected page's source wasn't found.", exit::FAILED))?;
        if let Some(size) = added.blank {
            let [w, h] = size.to_pt();
            let path = recto_core::blank::materialize_blank(w, h)
                .map_err(|_| AgentError::new(Code::WRITE_FAILED, "RectoPDF couldn't prepare the blank page.", exit::FAILED))?;
            let stamp = recto_platform::file_stamp(&path).ok();
            Ok((path, 1, stamp))
        } else {
            Ok((added.path.to_path_buf(), added.page_count, added.stamp))
        }
    };
    // Always keep source 0 as the original document (`snapshot.own_path`) so `save_with_password` enforces
    // original overwrite protection AND preserves original encryption even for inserted-only extracts (B2).
    let mut source_remap: HashMap<u16, u16> = HashMap::new();
    source_remap.insert(0, 0);
    let mut extra_sources: Vec<(PathBuf, u32, Option<FileStamp>)> = Vec::new();
    let mut page_refs: Vec<PageRef> = Vec::with_capacity(snapshot.selected_slots.len());
    for slot in &snapshot.selected_slots {
        let mapped = match source_remap.get(&slot.source) {
            Some(&idx) => idx,
            None => {
                let resolved = resolve_added(slot.source)?;
                extra_sources.push(resolved);
                let idx = u16::try_from(extra_sources.len())
                    .map_err(|_| AgentError::new(Code::TOO_MANY_SOURCES, "Too many PDFs referenced by selected pages.", exit::FAILED))?;
                source_remap.insert(slot.source, idx);
                idx
            }
        };
        page_refs.push(PageRef {
            source: mapped,
            page: slot.page,
            quarter_turns: slot.quarter_turns,
        });
    }
    let added_files: Vec<AddedFile<'_>> = extra_sources
        .iter()
        .map(|(path, page_count, stamp)| AddedFile {
            path,
            page_count: *page_count,
            stamp: *stamp,
        })
        .collect();
    let new_highlights: Vec<NewHighlight<'_>> = snapshot
        .highlights
        .iter()
        .map(|(position, rects)| NewHighlight { position: *position, rects })
        .collect();
    let text_edits: Vec<recto_core::text_edit::PageTextEdit<'_>> = snapshot
        .text_edits
        .iter()
        .map(|(position, replacements)| recto_core::text_edit::PageTextEdit {
            position: *position,
            replacements,
        })
        .collect();
    let request = SaveRequest {
        path: &snapshot.own_path,
        stamp: snapshot.own_stamp,
        file_pages: snapshot.own_file_pages,
        pages: &page_refs,
        added: &added_files,
        highlights: &new_highlights,
        highlights_gone: &snapshot.gone,
        text_edits: &text_edits,
        box_edits: &snapshot.box_edits,
    };
    struct AllowExtract;
    impl SaveHooks for AllowExtract {
        fn may_rewrite(&self) -> bool {
            true
        }
    }
    let outcome = recto_core::save::extract_pages_with_password(&request, password, out_path, replace, &mut AllowExtract)
        .map_err(|other| AgentError::new(Code::lower(other.code()), other.message(), exit::FAILED))?;
    Ok((outcome.pages, outcome.new_len))
}
