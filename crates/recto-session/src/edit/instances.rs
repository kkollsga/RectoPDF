//! **Independent logical page-instance identity** (Edit Mode M0, owner 2026-12-27): each logical page slot in an edited document can hold a
//! unique [`PageInstanceId`] independent of its `(source, page)` origin.
//!
//! Two slots pointing to the same `(source, page)` — from inserting the same PDF twice, duplicating a page, or pasting a copied page — receive
//! distinct [`PageInstanceId`]s, so highlights and future text edits attached to one copy never alias onto or bleed into another copy.
//!
//! **Memory & ratchet discipline (AGENTS.md Rules 1 & 7):**
//! - Unedited tabs have no `PageEdits` at all (0 bytes).
//! - Edited tabs that only rotate/move/delete/insert distinct pages without instance-bound edits keep `instances: None` (0 heap bytes).
//! - Once materialized, each slot costs 4 bytes (`PageInstanceId(NonZeroU32)`), and `PageSlot` stays 8 bytes.
//! - Serialized records run-length encode consecutive ascending instance IDs ([`InstanceRun`]), so a 200,000-page document with one highlight
//!   serializes to a single run instead of 200,000 integers.
//! - All operations here are compartment functions taking `&PageEdits` / `&mut PageEdits`, adding zero methods to `impl PageEdits`.

use super::{EditError, PageEdits, PageSlot, Step};
use crate::record::{
    CURRENT_VERSION, EditsRecord, INSTANCED_JOURNAL_VERSION, JournalOp, MARKED_JOURNAL_VERSION, MULTI_EDIT_JOURNAL_VERSION, PAGE_BOX_JOURNAL_VERSION, SlotRun,
    StepRecord, TEXT_EDIT_JOURNAL_VERSION,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;

/// Largest valid raw [`PageInstanceId`], leaving half the `u32` space so `next_id` can never overflow across a record's history.
pub const MAX_INSTANCE_ID: u32 = u32::MAX / 2;

/// Unique logical identity of one page slot in a [`PageEdits`] list. Never `0`, never past [`MAX_INSTANCE_ID`], and never reused while the list lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct PageInstanceId(NonZeroU32);

impl<'de> Deserialize<'de> for PageInstanceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = u32::deserialize(deserializer)?;
        Self::new(raw).ok_or_else(|| serde::de::Error::custom("instance id out of range"))
    }
}

impl PageInstanceId {
    /// Creates an instance ID if `raw` is in `1..=MAX_INSTANCE_ID`.
    pub fn new(raw: u32) -> Option<Self> {
        (raw <= MAX_INSTANCE_ID).then(|| NonZeroU32::new(raw)).flatten().map(Self)
    }

    pub fn is_valid(self) -> bool {
        self.0.get() <= MAX_INSTANCE_ID
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// A run of consecutive ascending [`PageInstanceId`]s: `(first_id, count)`.
/// A 200,000-page document whose instances were materialized in order serializes as one `InstanceRun(1, 200_000)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceRun(pub u32, pub u32);

/// Pages and their optional logical instance identities held by a `Step::Restore`.
/// Boxed inside `Step::Restore` so `Step` and `Entry` stay within their size budgets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RestoredSlots {
    pub(super) slots: Box<[PageSlot]>,
    pub(super) instances: Option<Box<[PageInstanceId]>>,
}

impl RestoredSlots {
    pub(super) fn new(slots: Box<[PageSlot]>, instances: Option<Box<[PageInstanceId]>>) -> Self {
        Self { slots, instances }
    }

    pub(super) fn held_bytes(&self) -> usize {
        size_of::<Self>() + size_of_val::<[PageSlot]>(&self.slots) + self.instances.as_deref().map_or(0, size_of_val::<[PageInstanceId]>)
    }
}

/// Per-slot logical page-instance identities for an edited document, kept in lockstep with `PageEdits::slots`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Instances {
    ids: Vec<PageInstanceId>,
    /// Next ID to allocate (`>= 1`, strictly greater than every ID currently in `ids` or in history).
    next_id: u32,
}

impl Instances {
    /// Assigns `1..=len` to `len` initial slots.
    pub(super) fn for_slots(len: usize) -> Self {
        let ids: Vec<PageInstanceId> = (0..len).filter_map(|at| u32::try_from(at + 1).ok().and_then(PageInstanceId::new)).collect();
        debug_assert_eq!(ids.len(), len);
        let next_id = u32::try_from(len).unwrap_or(MAX_INSTANCE_ID).saturating_add(1);
        Self { ids, next_id }
    }

    /// Reconstructs from validated runs and a persisted `next_id` high-water mark.
    pub(super) fn from_ids(ids: Vec<PageInstanceId>, next_id: u32) -> Self {
        let mut out = Self { ids, next_id: next_id.max(1) };
        for id in &out.ids {
            out.next_id = out.next_id.max(id.get().saturating_add(1));
        }
        out
    }

    pub(super) fn next_id(&self) -> u32 {
        self.next_id
    }

    pub(super) fn slice(&self) -> &[PageInstanceId] {
        &self.ids
    }

    pub(super) fn at(&self, position: u32) -> Option<PageInstanceId> {
        self.ids.get(position as usize).copied()
    }

    pub(super) fn position_of(&self, id: PageInstanceId) -> Option<u32> {
        self.ids.iter().position(|here| *here == id).and_then(|at| u32::try_from(at).ok())
    }

    pub(super) fn can_alloc(&self, count: usize) -> bool {
        u32::try_from(count)
            .ok()
            .and_then(|n| self.next_id.checked_add(n))
            .is_some_and(|end| end <= MAX_INSTANCE_ID.saturating_add(1))
    }

    pub(super) fn alloc(&mut self, count: usize) -> Result<Box<[PageInstanceId]>, EditError> {
        let n = u32::try_from(count).map_err(|_| EditError::TooManyPages)?;
        let end = self
            .next_id
            .checked_add(n)
            .filter(|end| *end <= MAX_INSTANCE_ID.saturating_add(1))
            .ok_or(EditError::TooManyPages)?;
        let ids: Box<[PageInstanceId]> = (self.next_id..end)
            .map(|raw| PageInstanceId::new(raw).expect("checked in 1..=MAX_INSTANCE_ID"))
            .collect();
        self.next_id = end;
        Ok(ids)
    }

    pub(super) fn move_pages(&mut self, start: usize, len: usize, to: usize) {
        if to > start {
            self.ids[start..to + len].rotate_left(len);
        } else {
            self.ids[to..start + len].rotate_right(len);
        }
    }

    pub(super) fn drain(&mut self, start: usize, len: usize) -> Box<[PageInstanceId]> {
        self.ids.drain(start..start + len).collect()
    }

    pub(super) fn splice(&mut self, start: usize, ids: &[PageInstanceId]) {
        self.ids.splice(start..start, ids.iter().copied());
    }

    pub(super) fn replace_ids(&mut self, ids: Vec<PageInstanceId>) {
        self.ids = ids;
    }

    pub(super) fn count_past(&mut self, id: PageInstanceId) {
        self.next_id = self.next_id.max(id.get().saturating_add(1));
    }

    /// Remaps slot instances onto a rebased document after an external file change (`rebase::apply`):
    /// every surviving old slot keeps its `PageInstanceId` at its new position, and any newly introduced
    /// external page receives a fresh `PageInstanceId`. Preflighted by [`can_remap`] in `rebase::rebase`.
    pub(super) fn remap(&mut self, positions: &[Option<u32>], new_len: usize) -> Result<(), EditError> {
        let mut next: Vec<Option<PageInstanceId>> = vec![None; new_len];
        for (old_pos, new_pos) in positions.iter().enumerate() {
            if let (Some(new_pos), Some(id)) = (*new_pos, self.ids.get(old_pos).copied())
                && let Some(slot) = next.get_mut(new_pos as usize)
            {
                *slot = Some(id);
            }
        }
        let missing = next.iter().filter(|slot| slot.is_none()).count();
        let fresh = self.alloc(missing)?;
        let mut fresh_iter = fresh.into_iter();
        let mut out = Vec::with_capacity(new_len);
        for slot in next {
            match slot {
                Some(id) => out.push(id),
                None => out.push(fresh_iter.next().expect("allocated exact count")),
            }
        }
        self.ids = out;
        Ok(())
    }
}

/// Encodes slot instance IDs as consecutive ascending runs.
pub fn runs_of(ids: &[PageInstanceId]) -> Vec<InstanceRun> {
    let mut runs: Vec<InstanceRun> = Vec::new();
    for id in ids {
        let raw = id.get();
        match runs.last_mut() {
            Some(run) if run.0.checked_add(run.1) == Some(raw) => run.1 += 1,
            _ => runs.push(InstanceRun(raw, 1)),
        }
    }
    runs
}

/// Expands already-validated runs into slot instance IDs.
pub fn ids_of(runs: &[InstanceRun]) -> Vec<PageInstanceId> {
    runs.iter()
        .flat_map(|run| (0..run.1).filter_map(move |offset| PageInstanceId::new(run.0.wrapping_add(offset))))
        .collect()
}

/// Counts expanded instance IDs in `runs`, saturating on overflow.
pub fn runs_len(runs: &[InstanceRun]) -> u64 {
    runs.iter().fold(0u64, |sum, run| sum.saturating_add(u64::from(run.1)))
}

/// Validates that `runs` expands to exactly `expected_len` valid, strictly distinct [`PageInstanceId`]s in `1..=MAX_INSTANCE_ID`.
pub fn runs_fit(runs: &[InstanceRun], expected_len: u64) -> bool {
    if runs_len(runs) != expected_len {
        return false;
    }
    let mut ranges: Vec<(u32, u32)> = Vec::with_capacity(runs.len());
    for run in runs {
        if run.0 == 0 || run.1 == 0 {
            return false;
        }
        let Some(end) = run.0.checked_add(run.1) else {
            return false;
        };
        if end > MAX_INSTANCE_ID.saturating_add(1) {
            return false;
        }
        ranges.push((run.0, end));
    }
    ranges.sort_unstable_by_key(|(start, _)| *start);
    ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0)
}

/// Indexed lookup over validated `(SlotRun, InstanceRun)` blocks across active slots and restores,
/// resolving any `PageInstanceId` to its `(source, page)` origin in `O(log R + log S)` instead of scanning.
pub(crate) struct OriginIndex<'a> {
    /// `(slot_runs, prefix_sums_of_slot_run_lengths)` for each source block (index 0 = active slots, 1.. = restores).
    blocks: Vec<(&'a [SlotRun], Vec<u64>)>,
    /// Globally sorted disjoint instance ranges: `(start_id, end_id_exclusive, block_index, slot_offset_within_block)`.
    ranges: Vec<(u32, u32, usize, u64)>,
    max_id: u32,
}

impl<'a> OriginIndex<'a> {
    pub(crate) fn new() -> Self {
        Self {
            blocks: Vec::new(),
            ranges: Vec::new(),
            max_id: 0,
        }
    }

    /// Registers one `(slot_runs, inst_runs)` pair (must already satisfy `runs_fit`).
    pub(crate) fn push(&mut self, slot_runs: &'a [SlotRun], inst_runs: &[InstanceRun]) {
        let block_idx = self.blocks.len();
        let mut prefixes = Vec::with_capacity(slot_runs.len());
        let mut acc = 0u64;
        for run in slot_runs {
            acc = acc.saturating_add(u64::from(run.2));
            prefixes.push(acc);
        }
        self.blocks.push((slot_runs, prefixes));
        let mut offset = 0u64;
        for run in inst_runs {
            let end = run.0.saturating_add(run.1);
            self.ranges.push((run.0, end, block_idx, offset));
            self.max_id = self.max_id.max(end.saturating_sub(1));
            offset = offset.saturating_add(u64::from(run.1));
        }
    }

    /// Sorts all registered ranges and returns `false` if any two instance ranges overlap.
    pub(crate) fn finalize(&mut self) -> bool {
        self.ranges.sort_unstable_by_key(|(start, _, _, _)| *start);
        self.ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0)
    }

    pub(crate) fn max_id(&self) -> u32 {
        self.max_id
    }

    /// Resolves `target_id` to its `(source, page)` origin if present in any registered active/restore block.
    pub(crate) fn origin_of(&self, target_id: u32) -> Option<(u16, u32)> {
        let at = self.ranges.partition_point(|(start, _, _, _)| *start <= target_id).checked_sub(1)?;
        let (start, end, block_idx, base_offset) = self.ranges[at];
        if target_id < start || target_id >= end {
            return None;
        }
        let wanted = base_offset.saturating_add(u64::from(target_id - start));
        let (slot_runs, prefixes) = &self.blocks[block_idx];
        let run_idx = prefixes.partition_point(|prefix| *prefix <= wanted);
        let run = slot_runs.get(run_idx)?;
        let prev = run_idx.checked_sub(1).map_or(0, |i| prefixes[i]);
        let delta = u32::try_from(wanted - prev).ok()?;
        Some((run.0, run.1.saturating_add(delta)))
    }
}

/// Advances materialized instance allocator past every ID referenced by loaded marks, text edits, and history steps.
pub(super) fn sync_after_load(edits: &mut PageEdits) {
    let Some(inst) = edits.instances.as_deref_mut() else {
        return;
    };
    for mark in edits.marks.iter() {
        if let Some(id) = mark.instance {
            inst.count_past(id);
        }
    }
    if let Some(store) = edits.text.as_deref() {
        for entry in store.iter() {
            inst.count_past(entry.instance);
        }
    }
    for entry in edits.history.undo.iter().chain(&edits.history.redo) {
        match &entry.step {
            Step::Mark(step) => {
                for mark in step.adds() {
                    if let Some(id) = mark.instance {
                        inst.count_past(id);
                    }
                }
            }
            Step::Restore { restored, .. } => {
                if let Some(ids) = restored.instances.as_deref() {
                    for id in ids {
                        inst.count_past(*id);
                    }
                }
            }
            Step::Multi(multi) => {
                if let super::multi::MultiStep::RestoreRuns { runs } = &**multi {
                    for (_, restored) in runs {
                        if let Some(ids) = restored.instances.as_deref() {
                            for id in ids {
                                inst.count_past(*id);
                            }
                        }
                    }
                }
            }
            Step::Text(step) => inst.count_past(step.instance),
            Step::PageBox(step) => {
                for it in &step.items {
                    inst.count_past(it.instance);
                }
            }
            _ => {}
        }
    }
}

/// Returns the active slot instance IDs if materialized, or `None` if this list has not materialized instances yet.
pub fn slot_ids(edits: &PageEdits) -> Option<&[PageInstanceId]> {
    edits.instances.as_deref().map(Instances::slice)
}

/// Pure, non-mutating preview of the logical [`PageInstanceId`] of `position`: returns the materialized ID if active,
/// or the deterministic ID (`position + 1`) that materializing on commit will assign.
/// Returns `None` if `position` is out of range.
pub fn instance_at(edits: &PageEdits, position: u32) -> Option<PageInstanceId> {
    if position as usize >= edits.slots.len() {
        return None;
    }
    match &edits.instances {
        Some(instances) => instances.at(position),
        None => position.checked_add(1).and_then(PageInstanceId::new),
    }
}

/// Finds the current slot position of `id` in `edits`, or `None` if not present.
pub fn position_of(edits: &PageEdits, id: PageInstanceId) -> Option<u32> {
    match &edits.instances {
        Some(instances) => instances.position_of(id),
        None => {
            let pos = id.get().checked_sub(1)?;
            ((pos as usize) < edits.slots.len()).then_some(pos)
        }
    }
}

/// Logical arrangement fingerprint including slot instances when materialized.
/// Unlike [`PageEdits::order_mark`] (which intentionally ignores instance identity so identical copies share rendered
/// artwork caches), this changes whenever two identical copies are swapped so in-flight highlight commits detect the move.
pub fn arrangement_mark(edits: &PageEdits) -> u64 {
    let base = edits.order_mark();
    let Some(ids) = slot_ids(edits) else {
        return base;
    };
    let mut hash = crc32fast::Hasher::new_with_initial((base as u32) ^ 0x9e37_79b9);
    hash.update(&((base >> 32) as u32).to_le_bytes());
    for id in ids {
        hash.update(&id.get().to_le_bytes());
    }
    (base & 0xFFFF_FFFF_0000_0000) ^ (u64::from(hash.finalize()) << 32) ^ u64::from(base as u32) | 1
}

/// Total slots across legacy (`instances: None`) restore entries (`Step::Restore` and `MultiStep::RestoreRuns`)
/// in `undo` and `redo` that will need fresh IDs if undone/redone after instances are materialized. Reserved across all subsequent allocations.
pub(super) fn legacy_restore_slots(edits: &PageEdits) -> usize {
    edits
        .history
        .undo
        .iter()
        .chain(&edits.history.redo)
        .map(|entry| match &entry.step {
            Step::Restore { restored, .. } if restored.instances.is_none() => restored.slots.len(),
            Step::Multi(multi) => multi.legacy_restore_slots(),
            _ => 0,
        })
        .fold(0usize, usize::saturating_add)
}

/// Whether `slots` already contains two slots sharing the same `(source, page)` (e.g. a legacy v1/v2 checkpoint).
pub(super) fn has_duplicate_origins(slots: &[PageSlot]) -> bool {
    let mut seen = HashSet::with_capacity(slots.len().min(1024));
    slots.iter().any(|slot| !seen.insert((slot.source, slot.page)))
}

/// Collects origins `(source, page)` that currently have any legacy (`instance: None`) highlight in `marks` or `undo`/`redo`.
fn legacy_marked_origins(edits: &PageEdits) -> HashSet<(u16, u32)> {
    let mut origins = HashSet::new();
    for mark in edits.marks.iter() {
        if mark.instance.is_none() {
            origins.insert((mark.source, mark.page));
        }
    }
    for entry in edits.history.undo.iter().chain(&edits.history.redo) {
        if let Step::Mark(step) = &entry.step {
            for mark in step.adds() {
                if mark.instance.is_none() {
                    origins.insert((mark.source, mark.page));
                }
            }
        }
    }
    origins
}

/// Whether deleting `slots[start..start+len]` removes any slot carrying a legacy (`instance: None`) highlight.
pub(super) fn deletes_legacy_marked_slot(edits: &PageEdits, start: u32, len: u32) -> bool {
    let origins = legacy_marked_origins(edits);
    if origins.is_empty() {
        return false;
    }
    edits
        .slots
        .get(start as usize..(start + len) as usize)
        .unwrap_or_default()
        .iter()
        .any(|slot| origins.contains(&(slot.source, slot.page)))
}

/// Whether deleting disjoint `runs` removes any slot carrying a legacy (`instance: None`) highlight.
pub(super) fn deletes_legacy_marked_runs(edits: &PageEdits, runs: &[(u32, u32)]) -> bool {
    let origins = legacy_marked_origins(edits);
    if origins.is_empty() {
        return false;
    }
    runs.iter().any(|&(start, len)| {
        edits
            .slots
            .get(start as usize..(start + len) as usize)
            .unwrap_or_default()
            .iter()
            .any(|slot| origins.contains(&(slot.source, slot.page)))
    })
}

/// Extra history bytes that [`ensure`] will add when attaching instances to legacy restore steps that hold
/// previously deleted legacy-marked slots (so `pushes_owner` predicts the exact byte total).
pub(super) fn ensure_extra_history_bytes(edits: &PageEdits) -> usize {
    if edits.instances.is_some() {
        return 0;
    }
    let origins = legacy_marked_origins(edits);
    if origins.is_empty() {
        return 0;
    }
    let mut slots = 0usize;
    for entry in edits.history.undo.iter().chain(&edits.history.redo) {
        match &entry.step {
            Step::Restore { restored, .. } if restored.instances.is_none() && restored.slots.iter().any(|slot| origins.contains(&(slot.source, slot.page))) => {
                slots = slots.saturating_add(restored.slots.len());
            }
            Step::Multi(multi) => {
                if let super::multi::MultiStep::RestoreRuns { runs } = &**multi {
                    for (_, restored) in runs {
                        if restored.instances.is_none() && restored.slots.iter().any(|slot| origins.contains(&(slot.source, slot.page))) {
                            slots = slots.saturating_add(restored.slots.len());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    slots.saturating_mul(size_of::<PageInstanceId>())
}

/// Materializes `edits.instances` if not already allocated, and migrates any unambiguous legacy (`instance: None`)
/// highlights — both on active slots AND on deleted slots held in legacy restore history entries — so future
/// inserted copies can never inherit or resurrect them. Must only be called on committed mutations.
pub(super) fn ensure(edits: &mut PageEdits) {
    if edits.instances.is_some() {
        return;
    }
    let mut inst = Instances::for_slots(edits.slots.len());
    let origins = legacy_marked_origins(edits);
    if !origins.is_empty() {
        let mut unique: HashMap<(u16, u32), Option<PageInstanceId>> = HashMap::new();
        for (pos, slot) in edits.slots.iter().enumerate() {
            let id = inst.slice()[pos];
            unique
                .entry((slot.source, slot.page))
                .and_modify(|existing| *existing = None)
                .or_insert(Some(id));
        }
        let mut bind_restored = |restored: &mut RestoredSlots, history_bytes: &mut usize| {
            if restored.instances.is_none()
                && restored.slots.iter().any(|slot| origins.contains(&(slot.source, slot.page)))
                && let Ok(ids) = inst.alloc(restored.slots.len())
            {
                for (slot, id) in restored.slots.iter().zip(ids.iter()) {
                    unique
                        .entry((slot.source, slot.page))
                        .and_modify(|existing| *existing = None)
                        .or_insert(Some(*id));
                }
                *history_bytes += size_of_val::<[PageInstanceId]>(&ids);
                restored.instances = Some(ids);
            }
        };
        // Also assign instances to legacy restore steps holding any legacy-marked deleted origin, so a deleted
        // legacy highlight binds to its deleted restore slot and cannot resurrect onto a later copy of that origin.
        for entry in edits.history.undo.iter_mut().chain(&mut edits.history.redo) {
            match &mut entry.step {
                Step::Restore { restored, .. } => bind_restored(restored, &mut edits.history.bytes),
                Step::Multi(multi) => {
                    if let super::multi::MultiStep::RestoreRuns { runs } = &mut **multi {
                        for (_, restored) in runs {
                            bind_restored(restored, &mut edits.history.bytes);
                        }
                    }
                }
                _ => {}
            }
        }
        edits.marks.bind_legacy(&unique);
        for entry in edits.history.undo.iter_mut().chain(&mut edits.history.redo) {
            if let Step::Mark(step) = &mut entry.step {
                for mark in step.adds_mut() {
                    if mark.instance.is_none()
                        && let Some(Some(id)) = unique.get(&(mark.source, mark.page))
                    {
                        mark.instance = Some(*id);
                    }
                }
            }
        }
    }
    edits.instances = Some(Box::new(inst));
}

/// Whether inserting `slots` would introduce a `(source, page)` already present in `edits.slots`, in any
/// recoverable restore entry, or referenced by a legacy (`instance: None`) highlight.
pub(super) fn would_duplicate_origin(edits: &PageEdits, incoming: &[PageSlot]) -> bool {
    if incoming.is_empty() {
        return false;
    }
    let mut existing: HashSet<(u16, u32)> = edits.slots.iter().map(|slot| (slot.source, slot.page)).collect();
    for entry in edits.history.undo.iter().chain(&edits.history.redo) {
        match &entry.step {
            Step::Restore { restored, .. } => {
                existing.extend(restored.slots.iter().map(|slot| (slot.source, slot.page)));
            }
            Step::Multi(multi) => {
                if let super::multi::MultiStep::RestoreRuns { runs } = &**multi {
                    for (_, restored) in runs {
                        existing.extend(restored.slots.iter().map(|slot| (slot.source, slot.page)));
                    }
                }
            }
            _ => {}
        }
    }
    existing.extend(legacy_marked_origins(edits));
    let mut seen_incoming: HashSet<(u16, u32)> = HashSet::with_capacity(incoming.len());
    incoming
        .iter()
        .any(|slot| existing.contains(&(slot.source, slot.page)) || !seen_incoming.insert((slot.source, slot.page)))
}

/// Builds a map from [`PageInstanceId`] to slot position for fast lookup during save rebasing.
pub(super) fn by_position(edits: &PageEdits) -> HashMap<PageInstanceId, u32> {
    let Some(ids) = slot_ids(edits) else {
        return HashMap::new();
    };
    ids.iter().enumerate().filter_map(|(pos, id)| Some((*id, u32::try_from(pos).ok()?))).collect()
}

/// Whether `edits` has enough instance ID headroom for an external rebase producing `new_len` slots with `mapped_count` surviving slots.
pub(super) fn can_remap(edits: &PageEdits, positions: &[Option<u32>], new_len: usize) -> bool {
    let Some(instances) = edits.instances.as_deref() else {
        return true;
    };
    let mapped = positions.iter().filter(|pos| pos.is_some_and(|p| (p as usize) < new_len)).count();
    let fresh = new_len.saturating_sub(mapped);
    instances.can_alloc(fresh)
}

/// Remaps materialized instances after an external file rebase (`rebase::apply`).
pub(super) fn remap(edits: &mut PageEdits, positions: &[Option<u32>], new_len: usize) -> Result<(), EditError> {
    if let Some(instances) = edits.instances.as_deref_mut() {
        instances.remap(positions, new_len)?;
    }
    Ok(())
}

/// Prunes instance-bound marks and staged text edits whose logical instance is neither in active `slots`
/// nor in any remaining restore step in `undo`/`redo`, freeing capacity and letting unused added sources drop.
pub(super) fn prune_unreachable_marks(edits: &mut PageEdits) {
    let has_marks = !edits.marks.is_empty() && edits.marks.iter().any(|mark| mark.instance.is_some());
    let has_text = super::text::has_any(edits);
    let has_boxes = super::page_box::has_any(edits);
    if !has_marks && !has_text && !has_boxes {
        return;
    }
    let mut reachable: HashSet<PageInstanceId> = slot_ids(edits).map_or_else(HashSet::new, |ids| ids.iter().copied().collect());
    for entry in edits.history.undo.iter().chain(&edits.history.redo) {
        match &entry.step {
            Step::Restore { restored, .. } => {
                if let Some(ids) = restored.instances.as_deref() {
                    reachable.extend(ids.iter().copied());
                }
            }
            Step::Multi(multi) => {
                if let super::multi::MultiStep::RestoreRuns { runs } = &**multi {
                    for (_, restored) in runs {
                        if let Some(ids) = restored.instances.as_deref() {
                            reachable.extend(ids.iter().copied());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if has_marks {
        edits.marks.retain_instances(&reachable);
    }
    if has_text {
        super::text::prune_unreachable(edits, &reachable);
    }
    if has_boxes {
        super::page_box::prune_unreachable(edits, &reachable);
    }
}

/// Whether a checkpoint record carries Edit Mode M5 (v6) page-box or added-text-box edits (Astra M5 S1).
pub fn record_has_page_box(base: &EditsRecord) -> bool {
    !base.box_edits.is_empty()
        || base.text_edits.iter().any(|e| e.added_rect.is_some())
        || base.undo.iter().chain(&base.redo).any(|entry| match &entry.step {
            StepRecord::PageBox(_) => true,
            StepRecord::Text(t) => t.added_rect.is_some(),
            _ => false,
        })
}

/// Whether journal operations carry Edit Mode M5 (v6) page-box or added-text-box edits (Astra M5 S1).
pub fn ops_have_page_box(ops: &[JournalOp]) -> bool {
    ops.iter().any(|op| match op {
        JournalOp::PageBox(_) => true,
        JournalOp::Text(super::text::TextOp::Replace { added_rect, .. }) => added_rect.is_some(),
        JournalOp::Text(super::text::TextOp::Clear { block_id, .. }) => recto_core::text_edit::is_added_block_id(block_id),
        _ => false,
    })
}

/// Whether a checkpoint record carries Edit Mode M3 (v5) logical text edits.
pub fn record_has_text_edit(base: &EditsRecord) -> bool {
    !base.text_edits.is_empty() || base.undo.iter().chain(&base.redo).any(|entry| matches!(entry.step, StepRecord::Text(_)))
}

/// Whether journal operations carry Edit Mode M3 (v5) logical text edits.
pub fn ops_have_text_edit(ops: &[JournalOp]) -> bool {
    ops.iter().any(|op| matches!(op, JournalOp::Text(_)))
}

/// Whether a checkpoint record carries Edit Mode M1 (v4) features (multi-range steps, blank pages, or managed sources)
/// that M0 (v3) and earlier builds cannot parse.
pub fn record_has_multi_edit(base: &EditsRecord) -> bool {
    base.added.iter().any(|a| a.blank.is_some() || a.managed) || base.undo.iter().chain(&base.redo).any(|entry| matches!(entry.step, StepRecord::Multi(_)))
}

/// Whether a checkpoint record carries M0 page-instance state (v3) that pre-M0 (v1/v2) builds cannot safely interpret.
pub fn record_has_instances(base: &EditsRecord) -> bool {
    !base.slot_instances.is_empty()
        || base.next_instance_id > 0
        || base.marks.iter().any(|mark| mark.instance.is_some())
        || base.undo.iter().chain(&base.redo).any(|entry| match &entry.step {
            StepRecord::Restore { instances, .. } => !instances.is_empty(),
            StepRecord::Mark(step) => step.has_instances(),
            _ => false,
        })
}

/// Whether journal operations carry Edit Mode M1 (v4) ops that M0 (v3) and earlier builds cannot parse.
pub fn ops_have_multi_edit(ops: &[JournalOp]) -> bool {
    ops.iter().any(|op| match op {
        JournalOp::Multi(_) | JournalOp::Blank(..) => true,
        JournalOp::AddSource(added) => added.blank.is_some() || added.managed,
        _ => false,
    })
}

/// Whether journal operations carry M0 instance-bound highlights (v3) that pre-M0 (v1/v2) builds would misread.
pub fn ops_have_instances(ops: &[JournalOp]) -> bool {
    ops.iter().any(|op| match op {
        JournalOp::Mark(super::marks::MarkOp::Add { pages, .. }) => pages.iter().any(|page| page.instance.is_some()),
        _ => false,
    })
}

/// Minimum journal version required to faithfully read `base`.
pub fn journal_version_for_record(base: &EditsRecord) -> u32 {
    if record_has_page_box(base) {
        PAGE_BOX_JOURNAL_VERSION
    } else if record_has_text_edit(base) {
        TEXT_EDIT_JOURNAL_VERSION
    } else if record_has_multi_edit(base) {
        MULTI_EDIT_JOURNAL_VERSION
    } else if record_has_instances(base) {
        INSTANCED_JOURNAL_VERSION
    } else if super::marks::record_has_marks(base) {
        MARKED_JOURNAL_VERSION
    } else {
        CURRENT_VERSION
    }
}

/// Minimum journal version required to faithfully represent the live state of `edits`.
pub fn journal_version_for_edits(edits: &PageEdits) -> u32 {
    if super::page_box::has_any_or_history(edits) || super::text::has_any_added_box_or_history(edits) {
        PAGE_BOX_JOURNAL_VERSION
    } else if super::text::has_any_or_history(edits) {
        TEXT_EDIT_JOURNAL_VERSION
    } else {
        journal_version_for_edits_redacted(edits)
    }
}

/// Minimum journal version required to represent `edits` when protected text edits are redacted from disk.
pub(crate) fn journal_version_for_edits_redacted(edits: &PageEdits) -> u32 {
    if super::page_box::has_any_or_history(edits) {
        PAGE_BOX_JOURNAL_VERSION
    } else if edits.added.iter().any(|a| a.blank.is_some() || a.managed)
        || edits
            .history
            .undo
            .iter()
            .chain(&edits.history.redo)
            .any(|entry| matches!(entry.step, Step::Multi(_)))
    {
        MULTI_EDIT_JOURNAL_VERSION
    } else if edits.instances.is_some() {
        INSTANCED_JOURNAL_VERSION
    } else if !edits.marks.is_empty()
        || edits
            .history
            .undo
            .iter()
            .chain(&edits.history.redo)
            .any(|entry| matches!(entry.step, Step::Mark(_)))
    {
        MARKED_JOURNAL_VERSION
    } else {
        CURRENT_VERSION
    }
}

/// Minimum journal version required to faithfully read `ops`.
pub fn journal_version_for_ops(ops: &[JournalOp]) -> u32 {
    if ops_have_page_box(ops) {
        PAGE_BOX_JOURNAL_VERSION
    } else if ops_have_text_edit(ops) {
        TEXT_EDIT_JOURNAL_VERSION
    } else if ops_have_multi_edit(ops) {
        MULTI_EDIT_JOURNAL_VERSION
    } else if ops_have_instances(ops) {
        INSTANCED_JOURNAL_VERSION
    } else if super::marks::ops_have_marks(ops) {
        MARKED_JOURNAL_VERSION
    } else {
        CURRENT_VERSION
    }
}

/// Rewrites a journal's header line to at least `min_version` if its current version is lower; returns `None` if already at or above `min_version`.
pub fn journal_with_version(bytes: &[u8], min_version: u32) -> Option<Vec<u8>> {
    let (json, used) = crate::record::read_line(bytes)?;
    let mut header: crate::record::JournalHeader = serde_json::from_slice(json).ok()?;
    if header.version >= min_version {
        return None;
    }
    header.version = min_version;
    let mut out = crate::record::journal_line(&serde_json::to_vec(&header).ok()?);
    out.extend_from_slice(&bytes[used..]);
    Some(out)
}

#[cfg(test)]
mod tests;
