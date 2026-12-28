//! **Virtualized sidebar thumbnail queue & app-wide ≤ 8 MiB byte-accounted LRU cache** (Edit Mode M2, Rule 1).
//!
//! - Renders at most **1 thumbnail in-flight across the entire app**, strictly below visible main-canvas tiles,
//!   inside the owning [`crate::Engine`]'s existing parked-at-rest thread (0 extra threads, 0 extra idle handles, 0 disk files).
//! - Keyed by `(tab, own_file, source path, file stamp, source_page, extra_turns, max_edge, paper, hidden_version)`
//!   so reordering pages within a tab is a 100% cache hit while protected-document ownership and hidden-highlight
//!   authority can never bleed across tabs or stale revisions.
//! - Byte-accounted app-wide LRU strictly capped at [`MAX_THUMBNAIL_CACHE_BYTES`] (8 MiB), charging **2× pixel bytes**
//!   per cached entry (Rust BGRA buffer ≤ 4 MiB + equal host `CGImage` LRU ≤ 4 MiB, keyed by monotonic `image_id`)
//!   so combined Rust + Swift thumbnail memory never exceeds 8 MiB even on a 200,000-page PDF.
//! - Blank pages never enter PDFium or the pixel cache (drawn directly as paper placeholders at exact aspect ratio).
//! - Released immediately on sidebar hide, Contents switch, tab sleep, document close, withholding, hidden-highlight
//!   changes, file replacement, or memory pressure; in-flight renders whose cache generation expired are discarded.

use crate::engine::Engine;
use crate::paper::PaperKind;
use recto_platform::FileStamp;
use recto_platform::surface::PixelSurface;
use recto_proto::TileRect;
use recto_render_service::{DocRenderer, TileRequest, TileResult};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// App-wide memory cap for cached sidebar thumbnails (Rust buffers + equal host `CGImage` backing allowance).
pub const MAX_THUMBNAIL_CACHE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum pixel edge (width or height) for any single rendered sidebar thumbnail (2x Retina cap).
pub const MAX_THUMBNAIL_EDGE: u16 = 320;
/// Maximum pixel edge (width or height) for the single active Crop live-reveal backdrop (bounded inside the 8 MiB LRU).
pub const MAX_REVEAL_EDGE: u16 = 768;
/// Minimum pixel edge for any single rendered thumbnail.
pub const MIN_THUMBNAIL_EDGE: u16 = 16;
/// Maximum desired thumbnails queued at once (visible thumbnails + 1 viewport prefetch).
pub const MAX_DESIRED_THUMBS: usize = 32;

/// Content + authority identity for a cached thumbnail bitmap.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub tab: u32,
    pub own_file: bool,
    pub path: PathBuf,
    pub stamp_key: u64,
    pub source_page: u32,
    pub extra_turns: u8,
    pub max_edge: u16,
    pub paper: PaperKind,
    pub hidden_version: u64,
}

impl ThumbKey {
    /// Derives a compact stamp fingerprint for cache keying.
    #[must_use]
    pub fn stamp_key(stamp: Option<FileStamp>) -> u64 {
        let Some(s) = stamp else { return 0 };
        s.inode.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ s.size.wrapping_mul(0x517c_c1b7_2722_0a95)
            ^ (s.mtime_ns as u64).rotate_left(17)
            ^ s.device.rotate_left(31)
    }
}

/// One queued thumbnail render request bound to a specific cache generation.
#[derive(Clone, Debug)]
pub struct ThumbWant {
    pub tab: u32,
    pub key: ThumbKey,
    pub expected_stamp: Option<FileStamp>,
    pub own_file: bool,
    pub expected_generation: u64,
}

/// Decoded premultiplied BGRA8 pixels ready for host `CGImage` presentation.
#[derive(Clone, Debug)]
pub struct ThumbPixels {
    pub image_id: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<Vec<u8>>,
}

/// Live accounting snapshot for QA and memory verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThumbStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub pending: usize,
    pub generation: u64,
}

struct CacheEntry {
    pixels: ThumbPixels,
    accounted_bytes: usize,
    tick: u64,
}

struct State {
    max_bytes: usize,
    used_bytes: usize,
    tick: u64,
    generation: u64,
    /// Independent generation for sidebar thumbnails so `clear_sidebar()` rejects late in-flight sidebar renders
    /// without invalidating or clearing the active Crop live-reveal backdrop (Astra Round 1 S3).
    sidebar_generation: u64,
    next_image_id: u64,
    in_flight_tab: Option<u32>,
    waiters: Vec<std::thread::Thread>,
    entries: HashMap<ThumbKey, CacheEntry>,
    wanted: VecDeque<ThumbWant>,
    /// Single active Crop live-reveal backdrop request & cache key (never stomped by sidebar `set_wanted`).
    reveal_key: Option<ThumbKey>,
    reveal_wanted: Option<ThumbWant>,
    /// Key of the currently in-flight reveal render so `reveal_reserved_bytes()` stays reserved between
    /// `pop_next_for` and `insert` (Astra Round 3 S1).
    in_flight_reveal_key: Option<ThumbKey>,
}

/// RAII guard enforcing at most one in-flight thumbnail draw across all engines in the app,
/// and waking any sibling pane render thread that parked while this draw was active.
pub(crate) struct InFlightGuard {
    store: Arc<Thumbnails>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let wake = {
            let mut guard = self.store.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.in_flight_tab = None;
            guard.in_flight_reveal_key = None;
            if guard.wanted.is_empty() && guard.reveal_wanted.is_none() {
                guard.waiters.clear();
                Vec::new()
            } else {
                std::mem::take(&mut guard.waiters)
            }
        };
        for thread in wake {
            thread.unpark();
        }
    }
}

/// Shared, thread-safe, byte-accounted thumbnail LRU cache and replaceable desired queue.
pub struct Thumbnails {
    state: Mutex<State>,
}

impl std::fmt::Debug for Thumbnails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stats = self.stats();
        f.debug_struct("Thumbnails")
            .field("entries", &stats.entries)
            .field("used_bytes", &stats.used_bytes)
            .field("max_bytes", &stats.max_bytes)
            .field("pending", &stats.pending)
            .finish()
    }
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self::with_budget(MAX_THUMBNAIL_CACHE_BYTES)
    }
}

impl Thumbnails {
    /// Creates a thumbnail store capped at [`MAX_THUMBNAIL_CACHE_BYTES`] (8 MiB).
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Creates a thumbnail store with a custom byte budget (used by tests to verify tight eviction).
    #[must_use]
    pub fn with_budget(max_bytes: usize) -> Self {
        Self {
            state: Mutex::new(State {
                max_bytes,
                used_bytes: 0,
                tick: 0,
                generation: 1,
                sidebar_generation: 1,
                next_image_id: 1,
                in_flight_tab: None,
                waiters: Vec::new(),
                entries: HashMap::new(),
                wanted: VecDeque::new(),
                reveal_key: None,
                reveal_wanted: None,
                in_flight_reveal_key: None,
            }),
        }
    }

    /// Looks up cached BGRA pixels in O(1) time and refreshes LRU recency.
    #[must_use]
    pub fn get(&self, key: &ThumbKey) -> Option<ThumbPixels> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.tick = guard.tick.saturating_add(1);
        let tick = guard.tick;
        let entry = guard.entries.get_mut(key)?;
        entry.tick = tick;
        Some(entry.pixels.clone())
    }

    /// Replaces the pending desired queue (capped at [`MAX_DESIRED_THUMBS`]), stamping each request with the
    /// current sidebar cache generation and skipping already-cached keys. Returns `true` if any work is pending.
    pub fn set_wanted(&self, items: Vec<ThumbWant>) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let sidebar_gen = guard.sidebar_generation;
        guard.wanted.clear();
        for mut item in items.into_iter().take(MAX_DESIRED_THUMBS) {
            item.key.max_edge = item.key.max_edge.clamp(MIN_THUMBNAIL_EDGE, MAX_THUMBNAIL_EDGE);
            item.expected_generation = sidebar_gen;
            if !guard.entries.contains_key(&item.key) && !guard.wanted.iter().any(|existing| existing.key == item.key) {
                guard.wanted.push_back(item);
            }
        }
        !guard.wanted.is_empty()
    }

    /// Sets or clears the single active Crop live-reveal backdrop render request (up to [`MAX_REVEAL_EDGE`],
    /// strictly inside the shared 8 MiB LRU). Evicts any previous reveal image immediately when cleared or replaced.
    /// Returns `true` if a render is now queued and the owning engine should be woken.
    pub fn set_reveal(&self, item: Option<ThumbWant>) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(mut item) = item else {
            guard.reveal_wanted = None;
            if let Some(old_key) = guard.reveal_key.take()
                && let Some(evicted) = guard.entries.remove(&old_key)
            {
                guard.used_bytes = guard.used_bytes.saturating_sub(evicted.accounted_bytes);
            }
            return false;
        };
        item.key.max_edge = item.key.max_edge.clamp(MIN_THUMBNAIL_EDGE, MAX_REVEAL_EDGE);
        if guard.reveal_key.as_ref() != Some(&item.key)
            && let Some(old_key) = guard.reveal_key.replace(item.key.clone())
            && let Some(evicted) = guard.entries.remove(&old_key)
        {
            guard.used_bytes = guard.used_bytes.saturating_sub(evicted.accounted_bytes);
        }
        if guard.entries.contains_key(&item.key) {
            guard.reveal_wanted = None;
            return false;
        }
        item.expected_generation = guard.generation;
        guard.reveal_wanted = Some(item);
        true
    }

    /// Clears pending sidebar thumbnail requests without evicting already-cached thumbnails or the active reveal request.
    pub fn cancel_pending(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.wanted.clear();
    }

    /// Drops cached entries and pending requests whose paper differs from `keep_paper`, preserving any newly
    /// queued reveal/sidebar entry already matching `keep_paper` so a paper switch in `reconcile` cannot wipe
    /// the new paper's reveal request queued earlier in the same pass (Astra Round 2 S4).
    pub fn clear_for_paper(&self, keep_paper: PaperKind) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut dropped_sidebar = false;
        let mut dropped_reveal = false;
        let reveal_k = guard.reveal_key.clone();
        let before_entries = guard.entries.len();
        guard.entries.retain(|k, _| {
            if k.paper == keep_paper {
                true
            } else {
                if reveal_k.as_ref() == Some(k) {
                    dropped_reveal = true;
                } else {
                    dropped_sidebar = true;
                }
                false
            }
        });
        if guard.entries.len() != before_entries {
            guard.used_bytes = guard.entries.values().map(|e| e.accounted_bytes).sum();
        }
        let before_wanted = guard.wanted.len();
        guard.wanted.retain(|w| w.key.paper == keep_paper);
        if guard.wanted.len() != before_wanted {
            dropped_sidebar = true;
        }
        if guard.reveal_key.as_ref().is_some_and(|k| k.paper != keep_paper) {
            guard.reveal_key = None;
            dropped_reveal = true;
        }
        if guard.reveal_wanted.as_ref().is_some_and(|w| w.key.paper != keep_paper) {
            guard.reveal_wanted = None;
            dropped_reveal = true;
        }
        // Always bump `sidebar_generation` on paper switch so any in-flight old-paper sidebar render is rejected,
        // and restamp surviving new-paper wants to the fresh generation.
        guard.sidebar_generation = guard.sidebar_generation.saturating_add(1);
        let next_side = guard.sidebar_generation;
        for w in &mut guard.wanted {
            w.expected_generation = next_side;
        }
        if dropped_reveal {
            guard.generation = guard.generation.saturating_add(1);
            let next_gen = guard.generation;
            if let Some(w) = guard.reveal_wanted.as_mut() {
                w.expected_generation = next_gen;
            }
        }
        let _ = dropped_sidebar;
    }

    /// Drops sidebar thumbnails and pending sidebar requests while preserving an active Crop live-reveal backdrop.
    /// Bumps `sidebar_generation` so any already-claimed in-flight sidebar render is rejected on completion (Astra S3).
    pub fn clear_sidebar(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.wanted.clear();
        let keep = guard.reveal_key.clone();
        guard.entries.retain(|k, _| keep.as_ref() == Some(k));
        guard.used_bytes = guard.entries.values().map(|e| e.accounted_bytes).sum();
        guard.sidebar_generation = guard.sidebar_generation.saturating_add(1);
    }

    /// Accounted bytes reserved in the 8 MiB LRU for the active Crop live-reveal backdrop (actual cached bytes, or
    /// worst-case reservation while an active reveal render is pending so sidebar demand cannot starve it — Astra B2).
    #[must_use]
    pub fn reveal_reserved_bytes(&self) -> usize {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(ref rk) = guard.reveal_key else {
            return 0;
        };
        if let Some(entry) = guard.entries.get(rk) {
            entry.accounted_bytes
        } else if guard.reveal_wanted.is_some() || guard.in_flight_reveal_key.as_ref() == Some(rk) {
            let edge = usize::from(rk.max_edge.clamp(MIN_THUMBNAIL_EDGE, MAX_REVEAL_EDGE));
            edge.saturating_mul(edge).saturating_mul(4).saturating_mul(2).min(guard.max_bytes)
        } else {
            0
        }
    }

    /// Immediately drops all cached thumbnail buffers (including any active reveal backdrop) and pending requests,
    /// resetting memory to 0 bytes and advancing both generations so in-flight renders are discarded.
    pub fn clear(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.entries.clear();
        guard.wanted.clear();
        guard.reveal_key = None;
        guard.reveal_wanted = None;
        guard.in_flight_reveal_key = None;
        guard.used_bytes = 0;
        guard.generation = guard.generation.saturating_add(1);
        guard.sidebar_generation = guard.sidebar_generation.saturating_add(1);
    }

    /// Whether any cached entry, pending want, or in-flight thumbnail draw currently exists.
    #[must_use]
    pub fn has_activity(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        !guard.entries.is_empty() || !guard.wanted.is_empty() || guard.reveal_wanted.is_some() || guard.in_flight_tab.is_some()
    }

    /// Evicts cached entries and pending requests for tabs not in `keep`, and bumps `generation` if any
    /// entry/want was retired or an in-flight draw belongs to a retired tab (Astra M2 Round 2 #5).
    pub fn retain_tabs(&self, keep: &[u32]) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut removed = false;
        let before_entries = guard.entries.len();
        guard.entries.retain(|k, _| keep.contains(&k.tab));
        if guard.entries.len() != before_entries {
            guard.used_bytes = guard.entries.values().map(|e| e.accounted_bytes).sum();
            removed = true;
        }
        let before_wanted = guard.wanted.len();
        guard.wanted.retain(|w| keep.contains(&w.tab));
        if guard.wanted.len() != before_wanted {
            removed = true;
        }
        if guard.reveal_key.as_ref().is_some_and(|k| !keep.contains(&k.tab)) {
            guard.reveal_key = None;
            removed = true;
        }
        if guard.reveal_wanted.as_ref().is_some_and(|w| !keep.contains(&w.tab)) {
            guard.reveal_wanted = None;
            removed = true;
        }
        if guard.in_flight_tab.is_some_and(|tab| !keep.contains(&tab)) {
            removed = true;
        }
        if removed {
            guard.generation = guard.generation.saturating_add(1);
            guard.sidebar_generation = guard.sidebar_generation.saturating_add(1);
            let next_gen = guard.generation;
            let next_sidebar_gen = guard.sidebar_generation;
            for want in &mut guard.wanted {
                want.expected_generation = next_sidebar_gen;
            }
            if let Some(want) = guard.reveal_wanted.as_mut() {
                want.expected_generation = next_gen;
            }
        }
    }

    /// Current cache statistics for QA and memory checks.
    #[must_use]
    pub fn stats(&self) -> ThumbStats {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        ThumbStats {
            entries: guard.entries.len(),
            used_bytes: guard.used_bytes,
            max_bytes: guard.max_bytes,
            pending: guard.wanted.len() + usize::from(guard.reveal_wanted.is_some()),
            generation: guard.sidebar_generation,
        }
    }

    /// Inserts rendered pixels into the byte-accounted LRU iff `expected_generation` still matches the live
    /// cache generation (so a `clear()` / `clear_sidebar()` during rendering never repopulates stale pixels).
    /// Evicts oldest entries BEFORE inserting so `used_bytes <= max_bytes` holds at every instant, while
    /// protecting the active Crop reveal entry from eviction by ordinary sidebar thumbnails (Astra B2).
    pub fn insert(&self, key: ThumbKey, mut pixels: ThumbPixels, expected_generation: u64) -> bool {
        let accounted = pixels.bgra.len().saturating_mul(2);
        let is_reveal = key.max_edge > MAX_THUMBNAIL_EDGE;
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if accounted == 0 || accounted > guard.max_bytes {
            return false;
        }
        if is_reveal {
            if guard.generation != expected_generation || guard.reveal_key.as_ref() != Some(&key) {
                return false;
            }
        } else if guard.sidebar_generation != expected_generation {
            return false;
        }
        if let Some(prev) = guard.entries.remove(&key) {
            guard.used_bytes = guard.used_bytes.saturating_sub(prev.accounted_bytes);
        }
        while guard.used_bytes.saturating_add(accounted) > guard.max_bytes {
            let protected_reveal = (!is_reveal).then(|| guard.reveal_key.as_ref()).flatten();
            let Some(oldest_key) = guard
                .entries
                .iter()
                .filter(|(k, _)| protected_reveal != Some(*k))
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(k, _)| k.clone())
            else {
                // Only the protected active reveal entry remains and this sidebar thumbnail doesn't fit beside it.
                return false;
            };
            if let Some(evicted) = guard.entries.remove(&oldest_key) {
                guard.used_bytes = guard.used_bytes.saturating_sub(evicted.accounted_bytes);
            }
        }
        guard.tick = guard.tick.saturating_add(1);
        let tick = guard.tick;
        let id = guard.next_image_id;
        guard.next_image_id = guard.next_image_id.saturating_add(1);
        pixels.image_id = id;
        guard.used_bytes = guard.used_bytes.saturating_add(accounted);
        guard.entries.insert(
            key,
            CacheEntry {
                pixels,
                accounted_bytes: accounted,
                tick,
            },
        );
        true
    }

    /// Claims the next pending thumbnail request owned by `tab` (plain `u32`, never invoking a caller
    /// closure under the mutex so no lock-order inversion with `shared.reader` is possible — Astra M2 Round 2 #1).
    /// Enforces a single app-wide in-flight thumbnail draw and registers waiting sibling engines for handoff wakeup.
    pub(crate) fn pop_next_for(self: &Arc<Self>, tab: u32) -> Option<(ThumbWant, InFlightGuard)> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.in_flight_tab.is_some() {
            let has_for_tab = guard.reveal_wanted.as_ref().is_some_and(|w| w.tab == tab) || guard.wanted.iter().any(|w| w.tab == tab);
            if has_for_tab {
                let current = std::thread::current();
                if guard.waiters.len() < 8 && !guard.waiters.iter().any(|t| t.id() == current.id()) {
                    guard.waiters.push(current);
                }
            }
            return None;
        }
        let generation = guard.generation;
        let sidebar_gen = guard.sidebar_generation;
        // Prioritize the single active Crop live-reveal backdrop ahead of sidebar thumbnails.
        if guard.reveal_wanted.as_ref().is_some_and(|w| w.tab == tab)
            && let Some(want) = guard.reveal_wanted.take()
            && want.expected_generation == generation
            && !guard.entries.contains_key(&want.key)
        {
            guard.in_flight_tab = Some(want.tab);
            guard.in_flight_reveal_key = Some(want.key.clone());
            return Some((want, InFlightGuard { store: Arc::clone(self) }));
        }
        while let Some(pos) = guard.wanted.iter().position(|w| w.tab == tab) {
            let want = guard.wanted.remove(pos)?;
            if want.expected_generation != sidebar_gen {
                continue;
            }
            if !guard.entries.contains_key(&want.key) {
                guard.in_flight_tab = Some(want.tab);
                return Some((want, InFlightGuard { store: Arc::clone(self) }));
            }
        }
        None
    }
}

/// Wakes `engine`'s parked-at-rest render thread so it picks up newly queued thumbnail requests without
/// adding any method to `Engine` or spawning any new thread.
pub fn wake_engine(engine: &Engine) {
    engine.unpark_thread();
}

/// Renders one thumbnail from an already-open sandboxed [`DocRenderer`], using a fresh cancellable generation,
/// skipping synchronous path `stat`/`reopen` (Astra M2 Round 5 #3), honoring any low-resolution rendered
/// rectangle, and applying photo-preserving dark-paper conversion + rotation.
pub(crate) fn render_from_doc(doc: &mut DocRenderer, looks: &mut crate::engine::look::Looks, key: &ThumbKey, generation: u64) -> Option<ThumbPixels> {
    recto_render_service::render_without_path_reopen(doc, |doc| render_from_doc_inner(doc, looks, key, generation))
}

fn render_from_doc_inner(doc: &mut DocRenderer, looks: &mut crate::engine::look::Looks, key: &ThumbKey, generation: u64) -> Option<ThumbPixels> {
    let (pt_w, pt_h) = recto_render_service::page_size_for(doc, key.source_page, generation).ok()?;
    if !(pt_w.is_finite() && pt_h.is_finite()) || pt_w <= 0.0 || pt_h <= 0.0 {
        return None;
    }
    let max_edge_u32 = u32::from(key.max_edge.clamp(MIN_THUMBNAIL_EDGE, MAX_REVEAL_EDGE));
    let max_edge = max_edge_u32 as f32;
    // Never dip below the render protocol's `MIN_SCALE` (`1/64`). For huge poster/CAD pages (> 14,080 pt)
    // where `MIN_SCALE` exceeds `max_edge`, render the full page (up to 1024px) and downsample cleanly so the
    // entire page is preserved without cropping (Astra M2 Round 4 #4).
    let scale = (max_edge / pt_w.max(pt_h)).clamp(recto_proto::MIN_SCALE, 4.0);
    let (raw_w, raw_h) = recto_proto::device_size(pt_w, pt_h, scale).ok()?;
    if raw_w == 0 || raw_h == 0 || raw_w > 1024 || raw_h > 1024 {
        return None;
    }
    let surface = PixelSurface::create(raw_w, raw_h).ok()?;
    let request = TileRequest {
        page: key.source_page,
        rect: TileRect {
            x: 0,
            y: 0,
            width: raw_w,
            height: raw_h,
        },
        scale,
        stride: surface.stride(),
        generation,
    };
    let TileResult::Done(tile) = doc.render_tile(&request, &surface).ok()? else {
        return None;
    };
    // Honor low-resolution rendered bounds if the worker returned a downscaled rectangle.
    let drawn = tile.low_res.as_ref().map_or(request.rect, |lr| lr.rect);
    let src_x = drawn.x.min(raw_w);
    let src_y = drawn.y.min(raw_h);
    let out_w = drawn.width.min(raw_w.saturating_sub(src_x));
    let out_h = drawn.height.min(raw_h.saturating_sub(src_y));
    if out_w == 0 || out_h == 0 {
        return None;
    }
    // For dark paper, reuse/compute the page's real `PageLook` (preserving photos and dimming dark pages — SF10).
    let dark_look = if key.paper == PaperKind::Dark {
        let whole = tile.low_res.is_none().then_some((&surface, drawn));
        match crate::engine::look::tile_look(doc, looks, key.source_page, generation, whole, None, std::time::Instant::now()) {
            Ok(look) => Some(look),
            Err(_) if doc.is_stale(generation) => return None,
            Err(_) => None,
        }
    } else {
        None
    };
    let stride = surface.stride() as usize;
    let row_bytes = (out_w as usize).saturating_mul(4);
    let x_bytes = (src_x as usize).saturating_mul(4);
    let mut bgra = Vec::with_capacity(row_bytes.saturating_mul(out_h as usize));
    surface
        .with_pixels(|pixels| {
            for y in 0usize..(out_h as usize) {
                let start = (src_y as usize + y).saturating_mul(stride).saturating_add(x_bytes);
                let end = start.saturating_add(row_bytes);
                if end <= pixels.len() {
                    bgra.extend_from_slice(&pixels[start..end]);
                }
            }
        })
        .ok()?;
    if bgra.len() != row_bytes.saturating_mul(out_h as usize) {
        return None;
    }
    if key.paper == PaperKind::Dark {
        let thumb_rect = TileRect {
            x: 0,
            y: 0,
            width: out_w,
            height: out_h,
        };
        if let Some(look) = dark_look {
            let dark = look.in_tile(Some((out_w, out_h)), thumb_rect);
            let _ = crate::engine::run::onto_dark_paper(&mut bgra, thumb_rect, out_w.saturating_mul(4), tile.kind, dark, false);
        } else {
            crate::paper::turn_over(&mut bgra, out_w, out_h, out_w.saturating_mul(4), false, &[], &[]);
        }
    }
    let (fit_w, fit_h, fit_bgra) = if out_w > max_edge_u32 || out_h > max_edge_u32 {
        let shrink = max_edge / (out_w.max(out_h) as f32);
        let dst_w = ((out_w as f32) * shrink).round().clamp(1.0, max_edge) as u32;
        let dst_h = ((out_h as f32) * shrink).round().clamp(1.0, max_edge) as u32;
        (dst_w, dst_h, downsample_bgra(&bgra, out_w, out_h, dst_w, dst_h))
    } else {
        (out_w, out_h, bgra)
    };
    let (final_w, final_h, final_bgra) = rotate_bgra(&fit_bgra, fit_w, fit_h, key.extra_turns);
    Some(ThumbPixels {
        image_id: 0,
        width: final_w,
        height: final_h,
        bgra: Arc::new(final_bgra),
    })
}

/// Area/nearest downsampler for rare oversized pages (> 14,080 pt) rendered at `MIN_SCALE` so the entire page fits `<= max_edge`.
fn downsample_bgra(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; dw.saturating_mul(dh).saturating_mul(4)];
    for dy in 0..dh {
        let sy = (dy * sh / dh).min(sh - 1);
        for dx in 0..dw {
            let sx = (dx * sw / dw).min(sw - 1);
            let s = (sy * sw + sx) * 4;
            let d = (dy * dw + dx) * 4;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    out
}

/// Rotates a tightly packed BGRA8 buffer clockwise by `turns & 3` quarter-turns.
pub fn rotate_bgra(src: &[u8], w: u32, h: u32, turns: u8) -> (u32, u32, Vec<u8>) {
    let (wu, hu) = (w as usize, h as usize);
    match turns & 3 {
        0 => (w, h, src.to_vec()),
        1 => {
            let mut dst = vec![0u8; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    let s = (y * wu + x) * 4;
                    let dx = hu - 1 - y;
                    let dy = x;
                    let d = (dy * hu + dx) * 4;
                    dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
                }
            }
            (h, w, dst)
        }
        2 => {
            let mut dst = vec![0u8; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    let s = (y * wu + x) * 4;
                    let dx = wu - 1 - x;
                    let dy = hu - 1 - y;
                    let d = (dy * wu + dx) * 4;
                    dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
                }
            }
            (w, h, dst)
        }
        _ => {
            let mut dst = vec![0u8; src.len()];
            for y in 0..hu {
                for x in 0..wu {
                    let s = (y * wu + x) * 4;
                    let dx = y;
                    let dy = wu - 1 - x;
                    let d = (dy * hu + dx) * 4;
                    dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
                }
            }
            (h, w, dst)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(tab: u32, page: u32) -> ThumbKey {
        ThumbKey {
            tab,
            own_file: true,
            path: PathBuf::from("/doc.pdf"),
            stamp_key: 42,
            source_page: page,
            extra_turns: 0,
            max_edge: 160,
            paper: PaperKind::White,
            hidden_version: 0,
        }
    }

    fn pixels(byte_len: usize) -> ThumbPixels {
        ThumbPixels {
            image_id: 0,
            width: 1,
            height: (byte_len / 4) as u32,
            bgra: Arc::new(vec![0xAA; byte_len]),
        }
    }

    /// Failure: LRU thumbnail cache exceeds its byte cap, fails to charge 2x (Rust + host), or leaks on clear.
    #[test]
    fn thumbnail_lru_enforces_2x_byte_cap_evicts_oldest_and_clears_to_zero() {
        let store = Thumbnails::with_budget(1024);
        let generation = store.stats().generation;
        assert!(store.insert(key(1, 0), pixels(200), generation));
        assert!(store.insert(key(1, 1), pixels(200), generation));
        assert_eq!(store.stats().used_bytes, 800);
        // Touch page 0 so page 1 becomes LRU.
        let p0 = store.get(&key(1, 0)).expect("page 0 cached");
        assert!(p0.image_id > 0);
        // Inserting page 2 (400 accounted) must evict page 1 BEFORE inserting so cap <= 1024 never breaks.
        assert!(store.insert(key(1, 2), pixels(200), generation));
        assert!(store.stats().used_bytes <= 1024);
        assert!(store.get(&key(1, 1)).is_none(), "oldest entry must be evicted");
        assert!(store.get(&key(1, 0)).is_some(), "recently touched entry retained");
        assert!(store.get(&key(1, 2)).is_some());
        // Single entry larger than cap is refused cleanly.
        assert!(!store.insert(key(1, 3), pixels(600), generation));
        store.clear();
        assert_eq!(store.stats().used_bytes, 0);
        assert_eq!(store.stats().entries, 0);
        assert!(store.stats().generation > generation);
    }

    /// Failure (Astra M2 B2): an in-flight render completes after `clear()` and repopulates stale/withheld pixels.
    #[test]
    fn insert_discards_result_when_generation_expired_mid_render() {
        let store = Thumbnails::with_budget(4096);
        let before_clear = store.stats().generation;
        store.clear();
        assert!(!store.insert(key(1, 0), pixels(100), before_clear), "expired generation must be discarded");
        assert_eq!(store.stats().entries, 0);
        assert_eq!(store.stats().used_bytes, 0);
    }

    /// Failure (Astra M2 Round 2 #1, #5, #6): multiple panes concurrently pop from the shared queue, render
    /// another tab's page, miss in-flight clear/retirement, or strand a waiting sibling thread.
    #[test]
    fn pop_next_for_enforces_single_app_wide_in_flight_retirement_and_wakeup() {
        let store = Thumbnails::new();
        let generation = store.stats().generation;
        store.set_wanted(vec![
            ThumbWant {
                tab: 2,
                key: key(2, 0),
                expected_stamp: None,
                own_file: true,
                expected_generation: generation,
            },
            ThumbWant {
                tab: 1,
                key: key(1, 0),
                expected_stamp: None,
                own_file: true,
                expected_generation: generation,
            },
        ]);
        // Engine owning only tab 1 skips tab 2 and claims tab 1.
        let (want, guard) = store.pop_next_for(1).expect("tab 1 claimed");
        assert_eq!(want.tab, 1);
        assert!(store.has_activity(), "in-flight draw counts as active even with empty entries");
        // Retiring tab 1 while in flight bumps generation so its completion is discarded.
        store.retain_tabs(&[2]);
        assert!(!store.insert(want.key.clone(), pixels(100), want.expected_generation));
        // Spawn a sibling thread waiting for tab 2; use a channel so a panic/regression disconnects immediately instead of hanging (Astra M2 Round 4 #6).
        let sibling_store = Arc::clone(&store);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            assert!(sibling_store.pop_next_for(2).is_none());
            let _ = tx.send(());
            std::thread::park_timeout(std::time::Duration::from_secs(5));
            sibling_store.pop_next_for(2).map(|(w, _)| w.tab)
        });
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("sibling must register waiter without panicking");
        let started = std::time::Instant::now();
        drop(guard);
        assert_eq!(handle.join().expect("sibling joined"), Some(2), "dropping guard must wake waiting sibling");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "sibling must wake promptly via unpark, not via 5 s timeout (elapsed {:?})",
            started.elapsed()
        );
    }

    /// Failure (Astra M2 B3 & Round 2 #6): cancelling a canvas job advances `DocRenderer`'s cancel cutoff, causing
    /// subsequent thumbnail renders on the same renderer to fail if stale; and a fresh thumbnail generation must
    /// still be cancellable when new canvas work arrives.
    #[test]
    fn thumbnail_render_succeeds_after_canvas_job_cancellation_on_same_renderer() {
        let dir = std::env::temp_dir().join(format!("recto-thumb-b3-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let pdf = dir.join("sample.pdf");
        let bytes = recto_core::blank::create_blank_pdf(612.0, 792.0).expect("blank pdf");
        std::fs::write(&pdf, &bytes).expect("write pdf");
        let service = recto_render_service::ServiceConfig::discover().expect("render worker built");
        let file = DocRenderer::open_file(&pdf).expect("open pdf");
        let mut doc = DocRenderer::with_file(file, &pdf, None, service, recto_render_service::Policy::default()).expect("renderer");
        let mut looks = crate::engine::look::Looks::default();
        // Advance cancellation cutoff just like normal canvas scrolling does (`cancel_before(42)`).
        doc.cancel_handle().cancel_before(42);
        assert!(doc.is_stale(41), "generations below 42 are stale");
        assert!(!doc.is_stale(42), "fresh generation 42 is live");
        let k = ThumbKey {
            tab: 1,
            own_file: true,
            path: pdf.clone(),
            stamp_key: 1,
            source_page: 0,
            extra_turns: 0,
            max_edge: 120,
            paper: PaperKind::White,
            hidden_version: 0,
        };
        let rendered = render_from_doc(&mut doc, &mut looks, &k, 42).expect("thumbnail must succeed at fresh generation 42");
        assert!(rendered.width > 0 && rendered.height > 0 && !rendered.bgra.is_empty());
        // Cancelling generation 42 (`cancel_before(43)`) cancels a thumbnail running at generation 42!
        doc.cancel_handle().cancel_before(43);
        assert!(
            render_from_doc(&mut doc, &mut looks, &k, 42).is_none(),
            "cancelled thumbnail generation must stop"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Failure: rotating a non-square thumbnail buffer corrupts dimensions or pixel positions.
    #[test]
    fn rotate_bgra_preserves_dimensions_and_corners_for_all_quarter_turns() {
        let src = vec![1, 0, 0, 255, 2, 0, 0, 255, 3, 0, 0, 255, 4, 0, 0, 255, 5, 0, 0, 255, 6, 0, 0, 255];
        let (w1, h1, r1) = rotate_bgra(&src, 3, 2, 1);
        assert_eq!((w1, h1), (2, 3));
        assert_eq!(r1[0], 4);
        assert_eq!(r1[4], 1);
        assert_eq!(r1[20], 3);
        let (w2, h2, r2) = rotate_bgra(&r1, w1, h1, 1);
        let (w3, h3, r3) = rotate_bgra(&r2, w2, h2, 1);
        let (w4, h4, r4) = rotate_bgra(&r3, w3, h3, 1);
        assert_eq!((w4, h4, r4), (3, 2, src));
    }

    /// Failure (Astra M2 Round 2 #1): concurrent `withhold_own_pages` (acquires `reader` then `thumbs.clear`)
    /// and thumbnail claiming (`pop_next_for`) deadlock via lock-order inversion.
    #[test]
    fn concurrent_withholding_and_thumbnail_claiming_never_deadlocks() {
        struct Quiet;
        impl crate::engine::EngineEvents for Quiet {
            fn ops_ready(&self) {}
            fn note_changed(&self) {}
            fn page_moved(&self) {}
            fn page_drawn(&self, _tab: u32, _page: u32, _failure: Option<&'static str>, _asked: u64) {}
        }
        let thumbs = Thumbnails::new();
        let config = crate::EngineConfig {
            service: None,
            policy: None,
            keys: None,
            thumbnails: Some(Arc::clone(&thumbs)),
        };
        let engine = crate::Engine::new(config, Arc::new(Quiet));
        let map = crate::tiles::PageMap {
            files: vec![PathBuf::from("/nonexistent/lock-order.pdf")],
            ..crate::tiles::PageMap::default()
        };
        engine.activate(1, 2, 0, map, &[], None, crate::layout::Spread::Single);
        let t_thumbs = Arc::clone(&thumbs);
        let t_engine = engine.clone();
        let worker = std::thread::spawn(move || {
            for i in 0u32..500 {
                let generation = t_thumbs.stats().generation;
                t_thumbs.set_wanted(vec![ThumbWant {
                    tab: 1,
                    key: key(1, i % 2),
                    expected_stamp: None,
                    own_file: true,
                    expected_generation: generation,
                }]);
                let _ = t_thumbs.pop_next_for(1);
                if i % 10 == 0 {
                    t_thumbs.retain_tabs(&[1]);
                }
            }
        });
        for i in 0u32..500 {
            t_engine.points().withhold_own_pages(1, i % 2 == 0);
        }
        worker.join().expect("lock-order stress thread finished without deadlock");
    }

    /// Failure (Astra Round 1 B2 + S3): `clear_sidebar()` allows a late in-flight sidebar render to repopulate
    /// hidden thumbnails, OR ordinary sidebar inserts evict the active Crop live-reveal backdrop.
    #[test]
    fn clear_sidebar_rejects_late_sidebar_render_and_protects_active_reveal_from_eviction() {
        let store = Arc::new(Thumbnails::with_budget(400));
        let mut reveal_k = key(1, 0);
        reveal_k.max_edge = MAX_REVEAL_EDGE;
        assert!(store.set_reveal(Some(ThumbWant {
            tab: 1,
            key: reveal_k.clone(),
            expected_stamp: None,
            own_file: false,
            expected_generation: 0,
        })));
        let (rev_want, rev_guard) = store.pop_next_for(1).expect("claim reveal");
        assert!(
            store.reveal_reserved_bytes() > 0,
            "Round 3 S1: reveal bytes must stay reserved while in-flight between pop_next_for and insert"
        );
        drop(rev_guard);
        assert!(store.insert(reveal_k.clone(), pixels(120), rev_want.expected_generation)); // 240 accounted bytes
        assert_eq!(store.reveal_reserved_bytes(), 240);

        // Claim an ordinary sidebar thumbnail, then hide sidebar (`clear_sidebar()`): late completion MUST be rejected,
        // while the active reveal entry stays intact!
        let side0 = key(1, 0);
        assert!(store.set_wanted(vec![ThumbWant {
            tab: 1,
            key: side0.clone(),
            expected_stamp: None,
            own_file: true,
            expected_generation: 0,
        }]));
        let (side_want, side_guard) = store.pop_next_for(1).expect("claim sidebar");
        drop(side_guard);
        store.clear_sidebar();
        assert!(
            !store.insert(side0.clone(), pixels(60), side_want.expected_generation),
            "S3: late sidebar completion after clear_sidebar must be rejected"
        );
        assert!(store.get(&reveal_k).is_some(), "S3: clear_sidebar must preserve active reveal");

        // Ordinary sidebar insert that fits alongside reveal succeeds (240 + 120 = 360 <= 400),
        // while one that would overflow 400 evicts older sidebar entries first and NEVER evicts active reveal (B2)!
        let cur_side_gen = store.stats().generation;
        assert!(store.insert(side0.clone(), pixels(60), cur_side_gen));
        let side1 = key(1, 1);
        assert!(store.insert(side1.clone(), pixels(60), cur_side_gen));
        assert!(store.get(&side0).is_none(), "older sidebar thumbnail evicted");
        assert!(store.get(&reveal_k).is_some(), "B2: active reveal must survive sidebar pressure");
        // Oversized sidebar thumbnail (100*2=200 > 160 remaining) cannot evict active reveal either!
        let side2 = key(1, 2);
        assert!(!store.insert(side2.clone(), pixels(100), cur_side_gen));
        assert!(store.get(&reveal_k).is_some(), "B2: oversized sidebar insert must not evict active reveal");
    }
}
