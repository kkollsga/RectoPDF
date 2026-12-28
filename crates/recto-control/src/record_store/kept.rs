//! **The copy of pages a save takes out,** kept for undoing past that save (`keep_pages_of`), in the journals' folder. Written under a temp name without the
//! progress lock (it can be 64 MiB, and a journal's write mustn't wait for it), and put in place under the lock, where a removal's hold is looked at again
//! (`hold`).

use std::collections::HashSet;

use super::*;

#[cfg(test)]
mod tests;

/// The name a kept copy is written under before it is put in place: its own without the extension, and `.tmp<pid>`.
fn temp_name(kept: &str, pid: u32) -> String {
    let stem = kept.strip_suffix(&format!(".{}", record::KEPT_EXTENSION)).unwrap_or(kept);
    format!("{stem}.tmp{pid}")
}

impl RecordStore {
    /// **Keeps a copy of the pages a history can put back, from a file about to be replaced,** for undoing past that save: a step that puts back a page the save takes out needs it from somewhere, and the history's the only place. **Only those pages** (owner, 2026-11-07: "keeps only the removed pages"), written by the save's own rewrite, so it works whatever the size of the PDF, within [`recto_session::edit::MAX_HISTORY_BYTES`], the limit a PDF's history has: past that, `None`, and the steps roll off. Synced before it's relied on, so a power cut can't leave the right stamp on the wrong contents. In the journals' folder, private and out of backups, and named so Spotlight has no importer for it: its text isn't indexed. `target` is what the save will put in place, which is what names it. On whatever thread is saving.
    pub fn keep_pages_of(&self, path: &Path, target: FileStamp, pages: &[u32]) -> Option<AddedSource> {
        if self.refuses_writes().is_some() || pages.is_empty() {
            return None;
        }
        let dir = self.dir();
        Self::ensure_dirs(&dir).ok()?;
        let folder = dir.join(JOURNALS);
        let name = (0..64)
            .map(|taken| record::kept_file_name(target, taken))
            .find(|name| std::fs::symlink_metadata(folder.join(name)).is_err())?;
        let kept = folder.join(&name);
        // Copied under the store's own temp name (`kept-<key>[-n].tmp<pid>`), without the progress lock: the copy can be 64 MiB, and a journal's write mustn't
        // wait for it. A kill leaves it for the next launch's sweep (`remove_temp_files`), and a removal's survey places it by its version, as the kept copy's
        // own. It is renamed to its own name under the lock, which is where a removal's hold is looked at again (`hold`).
        let temp = folder.join(temp_name(&name, std::process::id()));
        let _ = std::fs::remove_file(&temp);
        let copied = recto_core::save::keep_pages(path, pages, &temp, recto_session::edit::MAX_HISTORY_BYTES as u64).ok();
        let stamp = copied.and_then(|_| {
            // Its age is its own, which is what the 30 days go by, and it's this user's alone. Synced again, as both are changes since the copy was synced.
            let made = (|| -> std::io::Result<FileStamp> {
                local::make_private_file(&temp)?;
                age_starts_now(&temp)?.sync_all()?;
                file_stamp(&temp)
            })();
            made.ok().filter(|stamp| stamp.size <= recto_session::edit::MAX_HISTORY_BYTES as u64)
        });
        let Some(stamp) = stamp else {
            let _ = std::fs::remove_file(&temp);
            return None;
        };
        hold::parked(&self.root, "kept");
        let progress = self.progress();
        // A hold that came in during the copy: no kept file, and nothing of the copy left. Or the name taken meanwhile: not written over.
        if progress.withholds() || std::fs::symlink_metadata(&kept).is_ok() || std::fs::rename(&temp, &kept).is_err() {
            drop(progress);
            let _ = std::fs::remove_file(&temp);
            return None;
        }
        let _ = local::sync_folder_of(&kept);
        drop(progress);
        let count = u32::try_from(pages.len()).ok()?;
        Some(AddedSource {
            path: kept.into_boxed_path(),
            page_count: count,
            stamp: Some(stamp),
            kept: true,
            protected: false,
            holds: Some(pages.into()),
            blank: None,
            managed: false,
        })
    }
}

/// Computes which paths to evict under an aggregate byte + age budget, reserving ALL protected (`!may_go`)
/// items FIRST so an older protected file can never push the retained total past `max_bytes` while removable
/// items remain. Removable items are retained youngest-first within the remaining allowance.
pub(super) fn plan_budget_evictions(items: Vec<(u64, PathBuf, u64, bool)>, max_bytes: u64, max_age_secs: u64) -> Vec<PathBuf> {
    let mut total: u64 = items
        .iter()
        .filter(|(_, _, _, may_go)| !*may_go)
        .map(|(_, _, bytes, _)| *bytes)
        .fold(0u64, u64::saturating_add);
    let mut evictable: Vec<(u64, PathBuf, u64)> = items
        .into_iter()
        .filter_map(|(age, path, bytes, may_go)| may_go.then_some((age, path, bytes)))
        .collect();
    evictable.sort_unstable_by_key(|(age, ..)| *age);
    let mut to_remove = Vec::new();
    let mut exceeded = false;
    for (age, path, bytes) in evictable {
        if age > max_age_secs || exceeded || total.saturating_add(bytes) > max_bytes {
            exceeded = true;
            to_remove.push(path);
        } else {
            total = total.saturating_add(bytes);
        }
    }
    to_remove
}

/// Closed PDFs' histories and the files kept for histories, for 30 days within ONE aggregate 1 GiB budget
/// (including any managed page packages stored under `managed_dir`, which are counted toward the limit here
/// and never deleted on mid-session close).
pub(super) fn prune_history(folder: &Path, managed_dir: Option<&Path>, kept_in_use: Option<&[String]>) {
    let now = std::time::SystemTime::now();
    let mut items: Vec<(u64, PathBuf, u64, bool)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let is_kept = record::is_kept_name(name);
            if !is_kept && !is_closed_journal_name(name) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let age = meta
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .map_or(0, |age| age.as_secs());
            let may_go = !is_kept || kept_in_use.is_some_and(|in_use| !in_use.iter().any(|used| used == name));
            Some((age, entry.path(), meta.len(), may_go))
        })
        .collect();
    for entry in managed_dir.and_then(|dir| std::fs::read_dir(dir).ok()).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if let Some(name) = name.to_str()
            && record::is_managed_name(name)
            && let Ok(meta) = std::fs::symlink_metadata(entry.path())
            && meta.file_type().is_file()
        {
            items.push((0, entry.path(), meta.len(), false));
        }
    }
    for path in plan_budget_evictions(items, MAX_CLOSED_JOURNAL_BYTES, CLOSED_JOURNAL_DAYS * 86_400) {
        let _ = std::fs::remove_file(path);
    }
}

/// Flavor stem (`"session"` or `"session-windowless"`) from a `RecordStore` lock path.
pub(super) fn flavor_prefix(lock_path: &Path) -> String {
    lock_path.file_stem().map_or(String::new(), |name| name.to_string_lossy().into_owned())
}

/// Flavor-scoped managed page-package folder under `root`, guarded by that flavor's own exclusive lock.
pub(super) fn managed_dir(root: &Path, flavor_prefix: &str) -> PathBuf {
    if flavor_prefix == "session-windowless" {
        root.join("managed-pages-windowless.noindex")
    } else {
        root.join("managed-pages.noindex")
    }
}

/// Prunes closed journals under the shared 1 GiB budget including this flavor's managed packages.
pub(super) fn prune_closed_with_managed(root: &Path, lock_path: &Path, folder: &Path) {
    let prefix = flavor_prefix(lock_path);
    let managed = managed_dir(root, &prefix);
    prune_history(folder, Some(&managed), None);
}

/// Validates that `managed_dir` is a real, non-symlink private directory owned by this user before any pruning.
fn is_valid_managed_dir(managed_dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(managed_dir) else {
        return false;
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != local::current_uid() || meta.permissions().mode() & 0o077 != 0 {
            return false;
        }
    }
    true
}

fn collect_parsed_managed(parsed: &ParsedJournal, mut on_name: impl FnMut(String)) {
    if let Some(base) = &parsed.base {
        for added in &base.added {
            if added.managed
                && let Some(p) = added.path.to_path()
                && let Some(n) = p.file_name().and_then(|n| n.to_str())
            {
                on_name(n.to_string());
            }
        }
    }
    for op in &parsed.ops {
        if let record::JournalOp::AddSource(added) = op
            && added.managed
            && let Some(p) = added.path.to_path()
            && let Some(n) = p.file_name().and_then(|n| n.to_str())
        {
            on_name(n.to_string());
        }
    }
}

/// Scans all journal folders belonging to `flavor_prefix` (`<prefix>`, `<prefix>.v*`, `<prefix>.damaged*`)
/// and returns `(active_in_use, closed_min_age)`, or `None` (fail closed) on any error, preserved variant,
/// partially parsed (`lost_lines` / torn tail) journal, disappeared journal, or launch read-budget overflow.
///
/// Queries `live_now` AFTER the caller enumerated `managed_dir` on disk (and reads clipboard + `in_flight`
/// before resident session sources) so concurrent paste/duplicate writes are never mistaken for orphans.
#[allow(clippy::too_many_arguments)]
fn scan_flavor_managed(
    root: &Path,
    flavor_prefix: &str,
    current_journals_dir: &Path,
    loaded: &HashMap<String, RestoredEdits>,
    live_now: &dyn Fn() -> Vec<String>,
    mut read_total: u64,
    scan_complete: bool,
    now: std::time::SystemTime,
) -> Option<(HashSet<String>, HashMap<String, u64>)> {
    if !scan_complete || loaded.values().any(|restored| restored.lost_lines) {
        return None;
    }
    let mut active_in_use: HashSet<String> = HashSet::new();
    let mut closed_min_age: HashMap<String, u64> = HashMap::new();
    for restored in loaded.values() {
        for (_, added) in recto_session::edit::multi::managed_sources(&restored.edits) {
            if let Some(name) = added.path.file_name().and_then(|n| n.to_str()) {
                active_in_use.insert(name.to_string());
            }
        }
    }

    let dotted_prefix = format!("{flavor_prefix}.");
    let mut journal_dirs: Vec<PathBuf> = vec![current_journals_dir.to_path_buf()];
    for entry in std::fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str != flavor_prefix && !name_str.starts_with(&dotted_prefix) {
            continue;
        }
        let jdir = entry.path().join(JOURNALS);
        if !journal_dirs.contains(&jdir) {
            journal_dirs.push(jdir);
        }
    }

    for jdir in &journal_dirs {
        let jrd = match std::fs::read_dir(jdir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        let is_current = jdir == current_journals_dir;
        for entry in jrd {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name_str = name.to_str()?;
            if !name_str.starts_with("journal-") && !name_str.starts_with("closed-") {
                continue;
            }
            let is_active_journal = is_journal_name(name_str);
            let is_closed_journal = is_closed_journal_name(name_str);
            if !is_active_journal && !is_closed_journal {
                return None;
            }
            if is_current && is_active_journal && loaded.contains_key(name_str) {
                continue;
            }
            let path = entry.path();
            let meta = std::fs::metadata(&path).ok()?;
            read_total = read_total.saturating_add(meta.len());
            if read_total > MAX_JOURNAL_BYTES_AT_LAUNCH {
                return None;
            }
            let j_age = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).map_or(0, |d| d.as_secs());
            match read_journal(&path) {
                Ok(Some((parsed, length))) if !parsed.lost_lines && parsed.good_bytes == length => {
                    collect_parsed_managed(&parsed, |managed_name| {
                        if is_active_journal {
                            active_in_use.insert(managed_name);
                        } else {
                            closed_min_age.entry(managed_name).and_modify(|min| *min = (*min).min(j_age)).or_insert(j_age);
                        }
                    });
                }
                _ => return None,
            }
        }
    }
    // Snapshot live clipboard slots, in-flight writes/promotions, and resident session sources AFTER enumerating
    // `managed_dir` and scanning journals so no concurrent duplicate or paste can race into orphan deletion.
    active_in_use.extend(live_now());
    Some((active_in_use, closed_min_age))
}

/// Lists all valid `managed-*.keptpages` files inside `managed_dir`, failing closed (`None`) on any dir/entry error.
fn list_managed_files(managed_dir: &Path) -> Option<Vec<(String, PathBuf, u64)>> {
    if !is_valid_managed_dir(managed_dir) {
        return None;
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(managed_dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !record::is_managed_name(name_str) {
            continue;
        }
        let meta = std::fs::symlink_metadata(entry.path()).ok()?;
        if meta.file_type().is_file() {
            files.push((name_str.to_string(), entry.path(), meta.len()));
        }
    }
    Some(files)
}

/// Prunes closed journals, orphaned managed packages, and over-budget closed-only managed packages for `store`'s
/// flavor using a live-filename callback (clipboard slots + in-flight + resident session sources). Runs outside
/// the progress lock while scanning/calling `live_now` (preserving `session -> progress` lock order), and
/// synchronizes eviction against `history_of` via `reopen_epoch` under `store.progress()`.
pub fn prune_with_live(store: &RecordStore, live_now: impl Fn() -> Vec<String>) {
    if store.refuses_writes().is_some() {
        return;
    }
    let folder = store.dir().join(JOURNALS);
    prune_history_and_managed(store, &folder, &HashMap::new(), None, &live_now, 0, true);
}

/// Unified pruning for closed journals, kept undo copies, AND flavor-scoped managed page packages under ONE
/// aggregate 30-day / 1 GiB (`CLOSED_JOURNAL_DAYS` / `MAX_CLOSED_JOURNAL_BYTES`) disk budget.
///
/// Synchronizes against concurrent `history_of` journal reopening via `Progress::reopen_epoch`: snapshots the
/// epoch before scanning, collects all candidate removals without unlinking, then acquires `store.progress()`
/// around the final unlinks and aborts cleanly if `withholds()` became true or a journal was reopened in between.
#[allow(clippy::too_many_arguments)]
pub(super) fn prune_history_and_managed(
    store: &RecordStore,
    current_journals_dir: &Path,
    loaded: &HashMap<String, RestoredEdits>,
    kept_in_use: Option<&[String]>,
    live_now: &dyn Fn() -> Vec<String>,
    read_total: u64,
    scan_complete: bool,
) {
    let before_epoch = {
        let progress = store.progress();
        if progress.withholds() {
            return;
        }
        store.reopen_epoch.load(std::sync::atomic::Ordering::SeqCst)
    };
    let prefix = flavor_prefix(&store.lock_path);
    let managed = managed_dir(&store.root, &prefix);
    let now = std::time::SystemTime::now();
    let mut budget_items: Vec<(u64, PathBuf, u64, bool)> = std::fs::read_dir(current_journals_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let is_kept = record::is_kept_name(name);
            if !is_kept && !is_closed_journal_name(name) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let age = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).map_or(0, |d| d.as_secs());
            let may_go = !is_kept || kept_in_use.is_some_and(|in_use| !in_use.iter().any(|used| used == name));
            Some((age, entry.path(), meta.len(), may_go))
        })
        .collect();

    let mut to_remove = Vec::new();
    if let Some(managed_files) = list_managed_files(&managed).filter(|f| !f.is_empty()) {
        if let Some((active_in_use, closed_min_age)) =
            scan_flavor_managed(&store.root, &prefix, current_journals_dir, loaded, live_now, read_total, scan_complete, now)
        {
            for (name, path, len) in managed_files {
                if active_in_use.contains(&name) {
                    budget_items.push((0, path, len, false));
                } else if let Some(&ref_age) = closed_min_age.get(&name) {
                    budget_items.push((ref_age, path, len, true));
                } else {
                    to_remove.push(path);
                }
            }
        } else {
            // Fail closed on incomplete journal scan: never delete managed files, but still count their bytes
            // toward the aggregate history budget.
            for (_, path, len) in managed_files {
                budget_items.push((0, path, len, false));
            }
        }
    }

    to_remove.extend(plan_budget_evictions(budget_items, MAX_CLOSED_JOURNAL_BYTES, CLOSED_JOURNAL_DAYS * 86_400));
    if to_remove.is_empty() {
        return;
    }
    let progress = store.progress();
    if progress.withholds() || store.reopen_epoch.load(std::sync::atomic::Ordering::SeqCst) != before_epoch {
        return;
    }
    for path in to_remove {
        let _ = std::fs::remove_file(path);
    }
}
