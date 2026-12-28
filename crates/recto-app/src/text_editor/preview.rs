//! **Bounded single-page PDF preview cache for committed staged text edits & artwork-only live backdrops
//! on UNPROTECTED tabs** (Edit Mode M4; AGENTS.md Rules 1, 5, 6).
//!
//! - Uses one private `FreshDir` (0700 in OS temp dir, auto-removed on drop and cleared on shutdown).
//! - Capped at [`MAX_PREVIEW_PAGES`] entries and [`MAX_TOTAL_PREVIEW_BYTES`] total disk bytes, with a
//!   hard per-file output limit ([`MAX_PREVIEW_OUTPUT_BYTES`]) enforced inside `lopdf`.
//! - Generation/wanted-aware publication: keys retired by `retain` or `clear_all` while building are
//!   deleted immediately and never published; overwritten entries delete their prior file.
//! - **NEVER writes anything for protected/encrypted tabs** — protected text edits stay strictly in memory.
//! - Single worker thread at most (zero idle threads at rest; safe spawn-failure recovery).

use recto_core::page_box::PageBoxEdit;
use recto_core::save::PageBoxChange;
use recto_core::text_edit::{PageTextEdit, TextReplacement};
use recto_platform::FileStamp;
use recto_platform::fresh::FreshDir;
use recto_session::TabId;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Maximum single-page preview PDFs kept in the private temp folder across all tabs.
pub const MAX_PREVIEW_PAGES: usize = 8;
/// Hard per-preview PDF output byte limit passed to `recto-core::save`.
pub const MAX_PREVIEW_OUTPUT_BYTES: u64 = 32 * 1024 * 1024;
/// Hard aggregate disk byte budget across all cached preview PDFs.
pub const MAX_TOTAL_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;

/// Hashable representation of [`FileStamp`] for cache keying.
pub type StampKey = (u64, u64, u64, i64);

#[must_use]
pub fn stamp_key(s: FileStamp) -> StampKey {
    (s.device, s.inode, s.size, s.mtime_ns)
}

/// Cache key identifying one exact source page + its exact staged/artwork-only/reveal replacements.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PreviewKey {
    pub tab: TabId,
    pub position: u32,
    pub source_path: PathBuf,
    pub source_stamp_key: StampKey,
    pub source_page: u32,
    pub edits_hash: [u8; 32],
    /// True for ephemeral Crop live-reveal expanded backdrops (never returned as main-canvas fallback overrides).
    pub is_reveal: bool,
}

/// One pending materialization request snapshotted under the session lock and executed off-thread.
#[derive(Clone, Debug)]
pub struct PreviewJob {
    pub key: PreviewKey,
    pub source_stamp: FileStamp,
    pub file_pages: u32,
    pub blank_size: Option<[f32; 2]>,
    pub replacements: Vec<TextReplacement>,
    pub box_edit: Option<PageBoxEdit>,
    /// Eviction priority (0 = highest priority: active artwork / visible page; larger = evicted first).
    pub priority: u8,
}

struct CachedPreview {
    path: PathBuf,
    stamp: FileStamp,
    bytes: u64,
    touched: u64,
    priority: u8,
    size_changed: bool,
}

#[derive(Default)]
struct State {
    dir: Option<FreshDir>,
    entries: HashMap<PreviewKey, CachedPreview>,
    /// Current wanted keys paired with their proximity priority (0 = highest; updated every reconcile — Astra M4 R3 #5).
    wanted: HashMap<PreviewKey, u8>,
    queued: HashSet<PreviewKey>,
    queue: VecDeque<(u64, PreviewJob, PathBuf)>,
    failed: HashSet<PreviewKey>,
    /// Wanted keys evicted to honor `MAX_TOTAL_PREVIEW_BYTES` / `MAX_PREVIEW_PAGES`, suppressed until `wanted` or priorities change (Astra M4 R2 B3 + R3 #5).
    budget_skipped: HashSet<PreviewKey>,
    worker_running: bool,
    epoch: u64,
    seq: u64,
    clock: u64,
}

impl State {
    fn total_bytes(&self) -> u64 {
        self.entries.values().map(|e| e.bytes).sum()
    }
}

/// Bounded asynchronous preview cache owned by [`crate::text_editor::TextEditor`].
#[derive(Default)]
pub struct PreviewCache {
    state: Mutex<State>,
}

impl PreviewCache {
    /// Looks up a ready single-page preview PDF `(path, stamp)` for `key` (zero I/O, short lock).
    pub fn get(&self, key: &PreviewKey) -> Option<(PathBuf, FileStamp)> {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.clock = st.clock.wrapping_add(1);
        let now = st.clock;
        let entry = st.entries.get_mut(key)?;
        entry.touched = now;
        Some((entry.path.clone(), entry.stamp))
    }

    /// Returns the most recent already-built preview for the same `(tab, position, source_path, source_stamp_key, source_page)`
    /// while a newer `edits_hash` (`target`) is still building, preventing snap-back to the uncropped original PDF (Astra S1).
    /// Returns `None` once `target` has failed or been budget-skipped so stale previews are never frozen indefinitely.
    pub fn latest_fallback_for(&self, target: &PreviewKey) -> Option<(PreviewKey, PathBuf, FileStamp, bool)> {
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.failed.contains(target) || st.budget_skipped.contains(target) {
            return None;
        }
        st.entries
            .iter()
            .filter(|(k, _)| {
                k.tab == target.tab
                    && k.position == target.position
                    && k.source_page == target.source_page
                    && k.source_stamp_key == target.source_stamp_key
                    && k.source_path == target.source_path
                    && k.is_reveal == target.is_reveal
                    && k.edits_hash != target.edits_hash
            })
            .max_by_key(|(_, v)| v.touched)
            .map(|(k, v)| (k.clone(), v.path.clone(), v.stamp, v.size_changed))
    }

    /// Whether any preview build is currently queued or running off-thread (wired into `settled.rs` — S8).
    #[must_use]
    pub fn is_busy(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.worker_running || !st.queue.is_empty()
    }

    /// Whether `key` has terminally failed or been budget-skipped so no build is pending for it (Astra Round 7 S1).
    #[must_use]
    pub fn is_terminal(&self, key: &PreviewKey) -> bool {
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.failed.contains(key) || st.budget_skipped.contains(key)
    }

    /// Snapshot of current cache counts for diagnostics and deterministic tests.
    #[cfg(test)]
    pub fn stats(&self) -> (usize, usize, bool) {
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (st.entries.len(), st.queue.len() + usize::from(st.worker_running), st.dir.is_some())
    }

    /// Removes cached files whose keys are not in `wanted` (closing tabs, saving, discarding, or changing edits),
    /// refreshes cached priorities from `wanted`, and clears `budget_skipped` whenever either the wanted set OR
    /// any entry's priority changes so navigating to a previously skipped page immediately builds its preview (R3 #5).
    pub fn retain(&self, wanted: &HashMap<PreviewKey, u8>) {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut removed = Vec::new();
        let priorities_changed = st.wanted != *wanted;
        st.wanted = wanted.clone();
        if priorities_changed {
            st.budget_skipped.clear();
        } else {
            st.budget_skipped.retain(|k| wanted.contains_key(k));
        }
        st.entries.retain(|k, v| {
            if let Some(&prio) = wanted.get(k) {
                v.priority = prio;
                true
            } else {
                removed.push(v.path.clone());
                false
            }
        });
        st.failed.retain(|k| wanted.contains_key(k));
        st.queue.retain(|(_, job, _)| wanted.contains_key(&job.key));
        for (_, job, _) in &mut st.queue {
            if let Some(&prio) = wanted.get(&job.key) {
                job.priority = prio;
            }
        }
        st.queued.retain(|k| wanted.contains_key(k));
        if st.entries.is_empty() && !st.worker_running && st.queue.is_empty() {
            st.dir = None;
        }
        drop(st);
        for path in removed {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Immediately clears all cached preview files, drops the temp `FreshDir`, and bumps `epoch` so any
    /// in-flight worker discards and unlinks its output on shutdown (Astra M4 Significant #2).
    pub fn clear_all(&self) {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.epoch = st.epoch.wrapping_add(1);
        st.wanted.clear();
        st.queued.clear();
        st.queue.clear();
        st.failed.clear();
        st.budget_skipped.clear();
        let removed: Vec<PathBuf> = st.entries.drain().map(|(_, v)| v.path).collect();
        let dir = st.dir.take();
        drop(st);
        for path in removed {
            let _ = std::fs::remove_file(path);
        }
        drop(dir);
    }

    /// Enqueues asynchronous materialization for `job` if not already cached, queued, failed, or budget-skipped.
    /// Runs on at most one worker thread at a time; calls `notify()` once a job finishes so `reconcile` updates overrides.
    pub fn ensure(self: &Arc<Self>, job: PreviewJob, notify: impl Fn() + Send + Sync + 'static) {
        let mut dir_failed = false;
        let spawn = {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.wanted.entry(job.key.clone()).or_insert(job.priority);
            if st.entries.contains_key(&job.key) || st.queued.contains(&job.key) || st.failed.contains(&job.key) || st.budget_skipped.contains(&job.key) {
                return;
            }
            if st.queue.len() >= MAX_PREVIEW_PAGES {
                return;
            }
            if st.dir.is_none() {
                match recto_platform::local::system_temp_dir().and_then(|base| FreshDir::new_in(&base, "recto-m4-preview-", ".noindex").ok()) {
                    Some(dir) => st.dir = Some(dir),
                    None => {
                        st.failed.insert(job.key.clone());
                        dir_failed = true;
                    }
                }
            }
            if dir_failed {
                false
            } else {
                st.seq = st.seq.wrapping_add(1);
                let seq = st.seq;
                let epoch = st.epoch;
                let Some(dir) = st.dir.as_ref() else { return };
                let out_path = dir.path().join(format!("p-{seq}.pdf"));
                st.queued.insert(job.key.clone());
                st.queue.push_back((epoch, job, out_path));
                if st.worker_running {
                    false
                } else {
                    st.worker_running = true;
                    true
                }
            }
        };
        if dir_failed {
            // Notify on terminal dir-creation failure so `preview_ready` flips true and retires fallbacks (Astra Round 8).
            notify();
            return;
        }
        if !spawn {
            return;
        }

        let cache = Arc::clone(self);
        let notify = Arc::new(notify);
        let notify_on_spawn_err = Arc::clone(&notify);
        let spawned = std::thread::Builder::new()
            .name("recto-text-preview".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                loop {
                    let next = {
                        let mut st = cache.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        match st.queue.pop_front() {
                            Some(item) => item,
                            None => {
                                st.worker_running = false;
                                if st.entries.is_empty() {
                                    st.dir = None;
                                }
                                break;
                            }
                        }
                    };
                    let (job_epoch, job, out_path) = next;
                    let result = materialize_single_page(&job, &out_path);
                    let (evicted, should_notify) = {
                        let mut st = cache.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        Self::record_completion(&mut st, job_epoch, job.key, job.priority, job.box_edit.is_some(), out_path, result)
                    };
                    // Keep `worker_running == true` through file cleanup AND `notify()` (which enqueues
                    // `CoreCall::Reconcile`), clearing it on the next loop check so `settled.rs` never sees
                    // an idle gap before cleanup & notification complete (Astra M4 Round 3 #9).
                    for path in evicted {
                        let _ = std::fs::remove_file(path);
                    }
                    if should_notify {
                        notify();
                    }
                }
            });
        if spawned.is_err() {
            {
                let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.worker_running = false;
                while let Some((_, job, _)) = st.queue.pop_front() {
                    st.queued.remove(&job.key);
                    st.failed.insert(job.key);
                }
                if st.entries.is_empty() {
                    st.dir = None;
                }
            }
            // Notify on worker-spawn failure so `preview_ready` flips true and retires fallbacks (Astra Round 8).
            notify_on_spawn_err();
        }
    }

    fn record_completion(
        st: &mut State,
        job_epoch: u64,
        key: PreviewKey,
        priority: u8,
        size_changed: bool,
        out_path: PathBuf,
        result: Result<FileStamp, ()>,
    ) -> (Vec<PathBuf>, bool) {
        st.queued.remove(&key);
        let mut evicted = Vec::new();
        let still_wanted = st.epoch == job_epoch && st.wanted.contains_key(&key);
        let live_priority = st.wanted.get(&key).copied().unwrap_or(priority);
        if !still_wanted {
            // Retired or cleared while building: unlink immediately and never publish.
            evicted.push(out_path);
            return (evicted, false);
        }
        match result {
            Ok(stamp) => {
                if stamp.size > MAX_PREVIEW_OUTPUT_BYTES {
                    st.failed.insert(key);
                    evicted.push(out_path);
                    // Notify so `collect_page_overrides` retires any retained fallback for this failed target (Astra S1).
                    return (evicted, true);
                }
                st.clock = st.clock.wrapping_add(1);
                let now = st.clock;
                if let Some(prev) = st.entries.insert(
                    key.clone(),
                    CachedPreview {
                        path: out_path,
                        stamp,
                        bytes: stamp.size,
                        touched: now,
                        priority: live_priority,
                        size_changed,
                    },
                ) {
                    evicted.push(prev.path);
                }
                while st.entries.len() > MAX_PREVIEW_PAGES || st.total_bytes() > MAX_TOTAL_PREVIEW_BYTES {
                    // Evict lowest-priority (highest `priority` number) first, oldest `touched` on tie.
                    if let Some(victim_key) = st
                        .entries
                        .iter()
                        .max_by_key(|(_, v)| (v.priority, std::cmp::Reverse(v.touched)))
                        .map(|(k, _)| k.clone())
                        && let Some(old) = st.entries.remove(&victim_key)
                    {
                        evicted.push(old.path);
                        if st.wanted.contains_key(&victim_key) {
                            st.budget_skipped.insert(victim_key);
                        }
                    } else {
                        break;
                    }
                }
                let published = st.entries.contains_key(&key);
                // Also notify when `key` immediately self-evicted into `budget_skipped` so `preview_ready` flips true
                // and retires any retained fallback instead of stalling until an unrelated reconcile (Astra Round 8).
                (evicted, published || st.budget_skipped.contains(&key))
            }
            Err(()) => {
                st.failed.insert(key);
                evicted.push(out_path);
                // Notify so `collect_page_overrides` retires any retained fallback for this failed target (Astra S1).
                (evicted, true)
            }
        }
    }

    /// Test-only helper simulating completion of a preview entry of arbitrary size without writing multi-MiB files.
    #[cfg(test)]
    pub(crate) fn record_test_entry(&self, key: PreviewKey, priority: u8, bytes: u64) -> bool {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.wanted.entry(key.clone()).or_insert(priority);
        let epoch = st.epoch;
        let stamp = FileStamp {
            device: 1,
            inode: st.seq + 1,
            size: bytes,
            mtime_ns: 0,
        };
        let _ = Self::record_completion(&mut st, epoch, key.clone(), priority, false, PathBuf::new(), Ok(stamp));
        st.entries.contains_key(&key)
    }

    /// Test-only query for whether `key` is suppressed from re-queueing under the current `wanted` set.
    #[cfg(test)]
    pub(crate) fn is_budget_skipped(&self, key: &PreviewKey) -> bool {
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.budget_skipped.contains(key)
    }
}

/// Computes a deterministic hash of a page's staged text replacements and optional box edit for cache keying.
#[must_use]
pub fn hash_page_edits(repls: &[TextReplacement], box_edit: Option<PageBoxEdit>) -> [u8; 32] {
    let mut sorted: Vec<&TextReplacement> = repls.iter().collect();
    sorted.sort_by(|a, b| a.block_id.cmp(&b.block_id));
    let mut h = Sha256::new();
    h.update(b"recto-m5-preview-v4:");
    for r in sorted {
        h.update((r.block_id.len() as u64).to_le_bytes());
        h.update(r.block_id.as_bytes());
        h.update(r.original_hash);
        h.update((r.new_text.len() as u64).to_le_bytes());
        h.update(r.new_text.as_bytes());
        if let Some(rect) = r.added_rect {
            h.update([1]);
            for v in rect {
                h.update(v.to_le_bytes());
            }
        } else {
            h.update([0]);
        }
        if let Some(ref f) = r.style.font {
            h.update([1]);
            h.update((f.len() as u32).to_le_bytes());
            h.update(f.as_bytes());
        } else {
            h.update([0]);
        }
        h.update(r.style.font_size_tenths.unwrap_or(0).to_le_bytes());
        h.update(r.style.color_rgb.unwrap_or(u32::MAX).to_le_bytes());
    }
    if let Some(be) = box_edit {
        h.update([1]);
        for v in be.media_box {
            h.update(v.to_le_bytes());
        }
        if let Some(crop) = be.crop_box {
            h.update([1]);
            for v in crop {
                h.update(v.to_le_bytes());
            }
        } else {
            h.update([0]);
        }
    } else {
        h.update([0]);
    }
    h.finalize().into()
}

/// Computes a deterministic hash of a page's staged text replacements for cache keying.
#[must_use]
pub fn hash_replacements(repls: &[TextReplacement]) -> [u8; 32] {
    hash_page_edits(repls, None)
}

fn materialize_single_page(job: &PreviewJob, out_path: &std::path::Path) -> Result<FileStamp, ()> {
    let mut temp_blank: Option<PathBuf> = None;
    let (src_path, src_stamp, src_page, file_pages) = if let Some(size) = job.blank_size {
        let tmp = out_path.with_extension("blank-src.pdf");
        let bytes = recto_core::blank::create_blank_pdf(size[0], size[1]).map_err(|_| ())?;
        std::fs::write(&tmp, bytes).map_err(|_| ())?;
        let st = recto_platform::file_stamp(&tmp).map_err(|_| ())?;
        temp_blank = Some(tmp.clone());
        (tmp, st, 0u32, 1u32)
    } else {
        (job.key.source_path.clone(), job.source_stamp, job.key.source_page, job.file_pages)
    };
    let pages = [recto_core::save::PageRef {
        source: 0,
        page: src_page,
        quarter_turns: 0,
    }];
    let text_edits = if job.replacements.is_empty() {
        Vec::new()
    } else {
        vec![PageTextEdit {
            position: 0,
            replacements: &job.replacements,
        }]
    };
    let box_edits: Vec<PageBoxChange> = job.box_edit.map(|edit| PageBoxChange { position: 0, edit }).into_iter().collect();
    let req = recto_core::save::SaveRequest {
        path: &src_path,
        stamp: Some(src_stamp),
        file_pages,
        pages: &pages,
        added: &[],
        highlights: &[],
        highlights_gone: &[],
        text_edits: &text_edits,
        box_edits: &box_edits,
    };
    let res = recto_core::save::write_ephemeral_preview(&req, out_path, MAX_PREVIEW_OUTPUT_BYTES);
    if let Some(tmp) = temp_blank {
        let _ = std::fs::remove_file(tmp);
    }
    res.map_err(|_| ())?;
    recto_platform::file_stamp(out_path).map_err(|_| ())
}
