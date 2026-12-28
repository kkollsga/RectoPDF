//! **Disjoint multi-range page edits, median blank pages, and bounded managed sources** (Edit Mode M1, owner 2026-12-27).
//!
//! All operations live in this compartment (free functions taking `&mut PageEdits`) so `impl PageEdits`
//! stays within its ratchet ceiling and `Step` / `Entry` stay within their 32-byte budget.

use super::instances::{self, InstanceRun, PageInstanceId, RestoredSlots};
use super::{AddedSource, EditError, MAX_PAGES, MAX_SOURCES, PageEdits, PageSlot, Step, runs_of, slots_of};
use crate::record::{AddedRecord, AuthorName, JournalOp, SlotRun};
use recto_platform::FileStamp;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Most disjoint runs allowed in a single atomic multi-range operation.
pub const MAX_MULTI_RUNS: usize = 4_096;
/// Maximum total bytes of private managed sources (copied/duplicated packages) attached to one edited document (64 MiB).
pub const MAX_MANAGED_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// Minimum blank page dimension in hundredths of a point (1.00 pt).
pub const MIN_BLANK_CENTIPT: u32 = 100;
/// Maximum blank page dimension in hundredths of a point (14,400.00 pt).
pub const MAX_BLANK_CENTIPT: u32 = 1_440_000;

/// Blank page physical dimensions in hundredths of a PDF point (`[width_centipt, height_centipt]`).
/// Exact integer representation so equality, deduplication, and JSON round-trips never drift on floats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlankSize(pub u32, pub u32);

impl BlankSize {
    pub fn from_pt(width_pt: f32, height_pt: f32) -> Option<Self> {
        if !recto_core::blank::is_valid_size([width_pt, height_pt]) {
            return None;
        }
        let w = (recto_core::blank::normalize_pt(width_pt) * 100.0).round() as u32;
        let h = (recto_core::blank::normalize_pt(height_pt) * 100.0).round() as u32;
        let size = Self(w, h);
        size.is_valid().then_some(size)
    }

    pub fn is_valid(self) -> bool {
        (MIN_BLANK_CENTIPT..=MAX_BLANK_CENTIPT).contains(&self.0) && (MIN_BLANK_CENTIPT..=MAX_BLANK_CENTIPT).contains(&self.1)
    }

    pub fn to_pt(self) -> [f32; 2] {
        [self.0 as f32 / 100.0, self.1 as f32 / 100.0]
    }

    /// Deterministic virtual path for a blank page of this size (used when replaying without disk I/O).
    pub fn virtual_path(self) -> PathBuf {
        PathBuf::from(format!("/recto-blank/{}", recto_core::blank::blank_file_name(self.to_pt())))
    }
}

/// Atomic multi-range page step, boxed inside `Step::Multi` so `Entry` stays <= 32 bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MultiStep {
    Rotate {
        runs: Box<[(u32, u32)]>,
        quarter_turns: u8,
    },
    /// Ascending, strictly disjoint non-empty `(start, len)` runs removed atomically.
    Delete {
        runs: Box<[(u32, u32)]>,
    },
    /// Inverse of `Delete`: ascending `(start, restored_slots)` runs spliced back in ascending order.
    RestoreRuns {
        runs: Box<[(u32, RestoredSlots)]>,
    },
    /// Moves ascending disjoint `(start, len)` runs into a contiguous block starting at `to` in the resulting order.
    Move {
        from: Box<[(u32, u32)]>,
        to: u32,
    },
    /// Inverse of `Move`: drains contiguous block at `from` and scatters it back to ascending `to` runs.
    Scatter {
        from: u32,
        to: Box<[(u32, u32)]>,
    },
}

/// Serialized form of a multi-range edit step for checkpoints (`EditsRecord`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiStepRecord {
    Rotate {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")]
        runs: Vec<(u32, u32)>,
        quarter_turns: u8,
    },
    Delete {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")]
        runs: Vec<(u32, u32)>,
    },
    RestoreRuns {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")]
        runs: Vec<RestoredRunRecord>,
    },
    Move {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")]
        from: Vec<(u32, u32)>,
        to: u32,
    },
    Scatter {
        from: u32,
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")]
        to: Vec<(u32, u32)>,
    },
}

/// One restored run inside [`MultiStepRecord::RestoreRuns`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredRunRecord {
    pub start: u32,
    #[serde(deserialize_with = "crate::record::capped::<_, _, { crate::record::MAX_RUNS }>")]
    pub runs: Vec<SlotRun>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::record::capped::<_, _, { crate::record::MAX_RUNS }>"
    )]
    pub instances: Vec<InstanceRun>,
}

/// Forward journal operation for disjoint multi-range page edits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MultiOp {
    #[serde(rename = "r")]
    Rotate(
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")] Vec<(u32, u32)>,
        u8,
        AuthorName,
    ),
    #[serde(rename = "d")]
    Delete(
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")] Vec<(u32, u32)>,
        AuthorName,
    ),
    #[serde(rename = "m")]
    Move(
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MULTI_RUNS>")] Vec<(u32, u32)>,
        u32,
        AuthorName,
    ),
}

impl MultiStep {
    pub(super) fn to_record(&self) -> MultiStepRecord {
        match self {
            Self::Rotate { runs, quarter_turns } => MultiStepRecord::Rotate {
                runs: runs.to_vec(),
                quarter_turns: *quarter_turns,
            },
            Self::Delete { runs } => MultiStepRecord::Delete { runs: runs.to_vec() },
            Self::RestoreRuns { runs } => MultiStepRecord::RestoreRuns {
                runs: runs
                    .iter()
                    .map(|(start, restored)| RestoredRunRecord {
                        start: *start,
                        runs: runs_of(&restored.slots),
                        instances: restored.instances.as_deref().map(instances::runs_of).unwrap_or_default(),
                    })
                    .collect(),
            },
            Self::Move { from, to } => MultiStepRecord::Move { from: from.to_vec(), to: *to },
            Self::Scatter { from, to } => MultiStepRecord::Scatter { from: *from, to: to.to_vec() },
        }
    }

    pub(super) fn from_record(record: &MultiStepRecord) -> Self {
        match record {
            MultiStepRecord::Rotate { runs, quarter_turns } => Self::Rotate {
                runs: runs.clone().into_boxed_slice(),
                quarter_turns: *quarter_turns,
            },
            MultiStepRecord::Delete { runs } => Self::Delete {
                runs: runs.clone().into_boxed_slice(),
            },
            MultiStepRecord::RestoreRuns { runs } => Self::RestoreRuns {
                runs: runs
                    .iter()
                    .map(|run| {
                        (
                            run.start,
                            RestoredSlots::new(
                                slots_of(&run.runs).into_boxed_slice(),
                                (!run.instances.is_empty()).then(|| instances::ids_of(&run.instances).into_boxed_slice()),
                            ),
                        )
                    })
                    .collect(),
            },
            MultiStepRecord::Move { from, to } => Self::Move {
                from: from.clone().into_boxed_slice(),
                to: *to,
            },
            MultiStepRecord::Scatter { from, to } => Self::Scatter {
                from: *from,
                to: to.clone().into_boxed_slice(),
            },
        }
    }

    pub(super) fn uses_source(&self, source: u16) -> bool {
        match self {
            Self::RestoreRuns { runs } => runs.iter().any(|(_, r)| r.slots.iter().any(|s| s.source == source)),
            _ => false,
        }
    }

    pub(super) fn held_bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Rotate { runs, .. } | Self::Delete { runs } => size_of_val::<[(u32, u32)]>(runs),
                Self::Move { from, .. } => size_of_val::<[(u32, u32)]>(from),
                Self::Scatter { to, .. } => size_of_val::<[(u32, u32)]>(to),
                Self::RestoreRuns { runs } => {
                    size_of_val::<[(u32, RestoredSlots)]>(runs)
                        + runs
                            .iter()
                            .map(|(_, r)| size_of_val::<[PageSlot]>(&r.slots) + r.instances.as_deref().map_or(0, size_of_val::<[PageInstanceId]>))
                            .sum::<usize>()
                }
            }
    }

    pub(super) fn inverse_held_bytes(&self, has_instances: bool) -> usize {
        size_of::<Self>()
            + match self {
                Self::Rotate { runs, .. } => size_of_val::<[(u32, u32)]>(runs),
                Self::Move { from, .. } => size_of_val::<[(u32, u32)]>(from),
                Self::Scatter { to, .. } => size_of_val::<[(u32, u32)]>(to),
                Self::RestoreRuns { runs } => runs.len() * size_of::<(u32, u32)>(),
                Self::Delete { runs } => {
                    let total_slots: usize = runs.iter().map(|(_, len)| *len as usize).sum();
                    runs.len() * size_of::<(u32, RestoredSlots)>()
                        + total_slots * (size_of::<PageSlot>() + usize::from(has_instances) * size_of::<PageInstanceId>())
                }
            }
    }

    pub(super) fn legacy_restore_slots(&self) -> usize {
        match self {
            Self::RestoreRuns { runs } => runs
                .iter()
                .filter(|(_, r)| r.instances.is_none())
                .map(|(_, r)| r.slots.len())
                .fold(0usize, usize::saturating_add),
            _ => 0,
        }
    }

    pub(super) fn has_instanced_restore(&self) -> bool {
        matches!(self, Self::RestoreRuns { runs } if runs.iter().any(|(_, r)| r.instances.is_some()))
    }
}

/// Validates and merges adjacent ascending runs (rejecting empty, out-of-bounds, overlapping, or unsorted runs).
fn normalize_runs(runs: &[(u32, u32)], doc_len: u32) -> Result<Vec<(u32, u32)>, EditError> {
    if runs.is_empty() || runs.len() > MAX_MULTI_RUNS {
        return Err(EditError::OutOfRange);
    }
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(runs.len());
    for &(start, len) in runs {
        if len == 0 || u64::from(start) + u64::from(len) > u64::from(doc_len) {
            return Err(EditError::OutOfRange);
        }
        if let Some(last) = out.last_mut() {
            let last_end = u64::from(last.0) + u64::from(last.1);
            if u64::from(start) < last_end {
                return Err(EditError::OutOfRange);
            }
            if u64::from(start) == last_end {
                last.1 += len;
                continue;
            }
        }
        out.push((start, len));
    }
    Ok(out)
}

/// Checks whether a sorted, strictly disjoint run list is valid against a document of length `doc_len`.
pub(crate) fn runs_valid_for_len(runs: &[(u32, u32)], doc_len: u64) -> Option<u64> {
    if runs.is_empty() || runs.len() > MAX_MULTI_RUNS {
        return None;
    }
    let mut prev_end = 0u64;
    let mut total = 0u64;
    for &(start, len) in runs {
        if len == 0 {
            return None;
        }
        let s = u64::from(start);
        let l = u64::from(len);
        let end = s.checked_add(l)?;
        if end > doc_len || (total > 0 && s < prev_end) {
            return None;
        }
        prev_end = end;
        total = total.checked_add(l)?;
    }
    Some(total)
}

/// Applies a validated [`MultiStep`] to `edits` in strictly linear O(N) time and returns its exact inverse.
pub(super) fn apply(edits: &mut PageEdits, step: MultiStep) -> MultiStep {
    match step {
        MultiStep::Rotate { runs, quarter_turns } => {
            for &(start, len) in &runs {
                for slot in &mut edits.slots[start as usize..(start + len) as usize] {
                    slot.quarter_turns = (slot.quarter_turns + quarter_turns) % 4;
                }
            }
            MultiStep::Rotate {
                runs,
                quarter_turns: (4 - quarter_turns) % 4,
            }
        }
        MultiStep::Delete { runs } => apply_delete(edits, &runs),
        MultiStep::RestoreRuns { runs } => apply_restore_runs(edits, runs),
        MultiStep::Move { from, to } => apply_move(edits, from, to),
        MultiStep::Scatter { from, to } => apply_scatter(edits, from, to),
    }
}

fn apply_delete(edits: &mut PageEdits, runs: &[(u32, u32)]) -> MultiStep {
    let total: usize = runs.iter().map(|(_, len)| *len as usize).sum();
    let old_len = edits.slots.len();
    let mut new_slots = Vec::with_capacity(old_len - total);
    let mut new_ids = edits.instances.as_ref().map(|_| Vec::with_capacity(old_len - total));
    let mut restored = Vec::with_capacity(runs.len());
    let mut cursor = 0usize;
    for &(start, len) in runs {
        let (s, n) = (start as usize, len as usize);
        new_slots.extend_from_slice(&edits.slots[cursor..s]);
        let run_slots: Box<[PageSlot]> = edits.slots[s..s + n].into();
        let run_ids = if let (Some(inst), Some(out_ids)) = (edits.instances.as_deref(), new_ids.as_mut()) {
            let slice = inst.slice();
            out_ids.extend_from_slice(&slice[cursor..s]);
            Some(slice[s..s + n].into())
        } else {
            None
        };
        restored.push((start, RestoredSlots::new(run_slots, run_ids)));
        cursor = s + n;
    }
    new_slots.extend_from_slice(&edits.slots[cursor..]);
    if let (Some(inst), Some(mut out_ids)) = (edits.instances.as_deref_mut(), new_ids) {
        out_ids.extend_from_slice(&inst.slice()[cursor..]);
        inst.replace_ids(out_ids);
    }
    edits.slots = new_slots;
    MultiStep::RestoreRuns {
        runs: restored.into_boxed_slice(),
    }
}

fn apply_restore_runs(edits: &mut PageEdits, runs: Box<[(u32, RestoredSlots)]>) -> MultiStep {
    let runs_vec = runs.into_vec();
    let total: usize = runs_vec.iter().map(|(_, r)| r.slots.len()).sum();
    // Pre-allocate all fresh IDs before rebuilding `slots` so both parallel vectors stay strictly atomic.
    let prepared: Vec<(u32, RestoredSlots)> = runs_vec
        .into_iter()
        .map(|(start, r)| {
            let ids = edits.instances.as_deref_mut().map(|inst| match r.instances {
                Some(ids) => ids,
                None => inst.alloc(r.slots.len()).expect("prechecked before apply"),
            });
            (start, RestoredSlots::new(r.slots, ids))
        })
        .collect();
    let final_len = edits.slots.len() + total;
    let mut new_slots = Vec::with_capacity(final_len);
    let mut new_ids = edits.instances.as_ref().map(|_| Vec::with_capacity(final_len));
    let mut delete_runs = Vec::with_capacity(prepared.len());
    let mut old_cursor = 0usize;
    for (start, restored) in prepared {
        let target_pos = start as usize;
        let keep_n = target_pos - new_slots.len();
        new_slots.extend_from_slice(&edits.slots[old_cursor..old_cursor + keep_n]);
        new_slots.extend_from_slice(&restored.slots);
        if let (Some(inst), Some(out_ids), Some(ids)) = (edits.instances.as_deref(), new_ids.as_mut(), restored.instances.as_deref()) {
            out_ids.extend_from_slice(&inst.slice()[old_cursor..old_cursor + keep_n]);
            out_ids.extend_from_slice(ids);
        }
        old_cursor += keep_n;
        delete_runs.push((start, u32::try_from(restored.slots.len()).unwrap_or(0)));
    }
    new_slots.extend_from_slice(&edits.slots[old_cursor..]);
    if let (Some(inst), Some(mut out_ids)) = (edits.instances.as_deref_mut(), new_ids) {
        out_ids.extend_from_slice(&inst.slice()[old_cursor..]);
        inst.replace_ids(out_ids);
    }
    edits.slots = new_slots;
    MultiStep::Delete {
        runs: delete_runs.into_boxed_slice(),
    }
}

fn apply_move(edits: &mut PageEdits, from: Box<[(u32, u32)]>, to: u32) -> MultiStep {
    let total: usize = from.iter().map(|(_, len)| *len as usize).sum();
    let old_len = edits.slots.len();
    let mut remaining_slots = Vec::with_capacity(old_len - total);
    let mut extracted_slots = Vec::with_capacity(total);
    let mut remaining_ids = edits.instances.as_ref().map(|_| Vec::with_capacity(old_len - total));
    let mut extracted_ids = edits.instances.as_ref().map(|_| Vec::with_capacity(total));
    let mut cursor = 0usize;
    for &(start, len) in &from {
        let (s, n) = (start as usize, len as usize);
        remaining_slots.extend_from_slice(&edits.slots[cursor..s]);
        extracted_slots.extend_from_slice(&edits.slots[s..s + n]);
        if let (Some(inst), Some(rem), Some(ext)) = (edits.instances.as_deref(), remaining_ids.as_mut(), extracted_ids.as_mut()) {
            let slice = inst.slice();
            rem.extend_from_slice(&slice[cursor..s]);
            ext.extend_from_slice(&slice[s..s + n]);
        }
        cursor = s + n;
    }
    remaining_slots.extend_from_slice(&edits.slots[cursor..]);
    let dest = to as usize;
    let mut new_slots = Vec::with_capacity(old_len);
    new_slots.extend_from_slice(&remaining_slots[..dest]);
    new_slots.extend_from_slice(&extracted_slots);
    new_slots.extend_from_slice(&remaining_slots[dest..]);
    edits.slots = new_slots;
    if let (Some(inst), Some(mut rem), Some(ext)) = (edits.instances.as_deref_mut(), remaining_ids, extracted_ids) {
        rem.extend_from_slice(&inst.slice()[cursor..]);
        let mut out_ids = Vec::with_capacity(old_len);
        out_ids.extend_from_slice(&rem[..dest]);
        out_ids.extend_from_slice(&ext);
        out_ids.extend_from_slice(&rem[dest..]);
        inst.replace_ids(out_ids);
    }
    MultiStep::Scatter { from: to, to: from }
}

fn push_split_slice<T: Copy>(before: &[T], after: &[T], pos: &mut usize, count: usize, out: &mut Vec<T>) {
    let first_avail = before.len().saturating_sub(*pos);
    let take_first = count.min(first_avail);
    if take_first > 0 {
        out.extend_from_slice(&before[*pos..*pos + take_first]);
        *pos += take_first;
    }
    let left = count - take_first;
    if left > 0 {
        let after_off = *pos - before.len();
        out.extend_from_slice(&after[after_off..after_off + left]);
        *pos += left;
    }
}

fn scatter_vec<T: Copy>(src: &[T], from: usize, to: &[(u32, u32)], total: usize) -> Vec<T> {
    let mut out = Vec::with_capacity(src.len());
    let (before, extracted, after) = (&src[..from], &src[from..from + total], &src[from + total..]);
    let (mut rem_pos, mut ext_pos) = (0usize, 0usize);
    for &(start, len) in to {
        let (target_pos, n) = (start as usize, len as usize);
        let keep_n = target_pos - out.len();
        push_split_slice(before, after, &mut rem_pos, keep_n, &mut out);
        out.extend_from_slice(&extracted[ext_pos..ext_pos + n]);
        ext_pos += n;
    }
    let tail_n = src.len() - out.len();
    push_split_slice(before, after, &mut rem_pos, tail_n, &mut out);
    out
}

fn apply_scatter(edits: &mut PageEdits, from: u32, to: Box<[(u32, u32)]>) -> MultiStep {
    let total: usize = to.iter().map(|(_, len)| *len as usize).sum();
    let f = from as usize;
    edits.slots = scatter_vec(&edits.slots, f, &to, total);
    if let Some(inst) = edits.instances.as_deref_mut() {
        let out_ids = scatter_vec(inst.slice(), f, &to, total);
        inst.replace_ids(out_ids);
    }
    MultiStep::Move { from: to, to: from }
}

/// Rotates one or more disjoint ascending `(start, len)` runs atomically.
pub fn rotate_runs(edits: &mut PageEdits, runs: &[(u32, u32)], quarter_turns: i32) -> Result<(), EditError> {
    let merged = normalize_runs(runs, edits.len())?;
    if merged.len() == 1 {
        return edits.rotate(merged[0].0, merged[0].1, quarter_turns);
    }
    let turns = u8::try_from(quarter_turns.rem_euclid(4)).unwrap_or(0);
    if turns == 0 {
        return Ok(());
    }
    edits.commit(
        Step::Multi(Box::new(MultiStep::Rotate {
            runs: merged.into_boxed_slice(),
            quarter_turns: turns,
        })),
        None,
    )
}

/// Deletes one or more disjoint ascending `(start, len)` runs atomically. Refuses deleting the last page.
pub fn delete_runs(edits: &mut PageEdits, runs: &[(u32, u32)]) -> Result<(), EditError> {
    let merged = normalize_runs(runs, edits.len())?;
    if merged.len() == 1 {
        return edits.delete(merged[0].0, merged[0].1);
    }
    let total: u64 = merged.iter().map(|(_, len)| u64::from(*len)).sum();
    if total >= u64::from(edits.len()) {
        return Err(EditError::LastPage);
    }
    edits.commit(
        Step::Multi(Box::new(MultiStep::Delete {
            runs: merged.into_boxed_slice(),
        })),
        None,
    )
}

/// Moves one or more disjoint ascending `(start, len)` runs atomically so they land contiguously at `to` in the resulting order.
pub fn move_runs(edits: &mut PageEdits, runs: &[(u32, u32)], to: u32) -> Result<(), EditError> {
    let merged = normalize_runs(runs, edits.len())?;
    if merged.len() == 1 {
        return edits.move_pages(merged[0].0, merged[0].1, to);
    }
    let total: u64 = merged.iter().map(|(_, len)| u64::from(*len)).sum();
    if u64::from(to) + total > u64::from(edits.len()) {
        return Err(EditError::OutOfRange);
    }
    edits.commit(
        Step::Multi(Box::new(MultiStep::Move {
            from: merged.into_boxed_slice(),
            to,
        })),
        None,
    )
}

/// Drag-and-drop move of disjoint ascending runs `runs` onto insertion gap `gap` (`0..=edits.len()`),
/// applying the settled destination formula `to = gap - count(s in S where s < gap)`.
pub fn move_runs_to_gap(edits: &mut PageEdits, runs: &[(u32, u32)], gap: u32) -> Result<(), EditError> {
    if gap > edits.len() {
        return Err(EditError::OutOfRange);
    }
    let merged = normalize_runs(runs, edits.len())?;
    let before: u32 = merged
        .iter()
        .map(|&(start, len)| gap.saturating_sub(start).min(len))
        .fold(0u32, u32::saturating_add);
    let to = gap.saturating_sub(before);
    move_runs(edits, &merged, to)
}

/// Inserts a blank page of exact `size` at `at` (`0..=edits.len()`).
/// Deduplicates blank `AddedSource` entries by `size`, materializing independent page instances when the same blank size is added twice.
pub fn insert_blank(edits: &mut PageEdits, at: u32, size: BlankSize) -> Result<(), EditError> {
    if !size.is_valid() || at > edits.len() {
        return Err(EditError::OutOfRange);
    }
    if edits.slots.len() + 1 > MAX_PAGES {
        return Err(EditError::TooManyPages);
    }
    let (sources_before, noted_before) = (edits.added.len(), edits.journal.as_ref().map(|o| (o.seq, o.ops.len())));
    let source = blank_source_for(edits, size)?;
    let slots: Box<[PageSlot]> = Box::new([PageSlot {
        source,
        page: 0,
        quarter_turns: 0,
    }]);
    let committed = edits.commit(
        Step::Restore {
            start: at,
            restored: Box::new(RestoredSlots::new(slots, None)),
        },
        Some(size),
    );
    if committed.is_err() && edits.added.len() > sources_before {
        edits.added.truncate(sources_before);
        if let (Some(outbox), Some((seq, len))) = (&mut edits.journal, noted_before) {
            outbox.seq = seq;
            outbox.ops.truncate(len);
        }
    }
    committed
}

fn blank_source_for(edits: &mut PageEdits, size: BlankSize) -> Result<u16, EditError> {
    if let Some(found) = edits.added.iter().position(|added| added.blank == Some(size)) {
        return u16::try_from(found + 1).map_err(|_| EditError::TooManySources);
    }
    if edits.added.len() >= MAX_SOURCES {
        return Err(EditError::TooManySources);
    }
    let added = AddedSource {
        path: size.virtual_path().into_boxed_path(),
        page_count: 1,
        stamp: None,
        kept: false,
        protected: false,
        holds: None,
        blank: Some(size),
        managed: false,
    };
    edits.added.push(added);
    u16::try_from(edits.added.len()).map_err(|_| EditError::TooManySources)
}

/// Inserts pages from a private managed PDF package (copy/paste or duplicate), enforcing the per-document
/// [`MAX_MANAGED_SOURCE_BYTES`] (64 MiB) cap and marking the source as `managed: true`.
pub fn insert_managed_pdf(edits: &mut PageEdits, at: u32, path: &Path, page_count: u32, stamp: Option<FileStamp>, protected: bool) -> Result<(), EditError> {
    if at > edits.len() {
        return Err(EditError::OutOfRange);
    }
    if edits.slots.len() + page_count as usize > MAX_PAGES {
        return Err(EditError::TooManyPages);
    }
    if page_count == 0 {
        return Ok(());
    }
    let existing_idx = edits.added.iter().position(|added| &*added.path == path);
    if existing_idx.is_none() {
        let Some(new_stamp) = stamp else {
            return Err(EditError::OutOfRange);
        };
        let current_managed: u64 = edits
            .added
            .iter()
            .filter(|a| a.managed)
            .map(|a| a.stamp.map_or(0, |s| s.size))
            .fold(0u64, u64::saturating_add);
        if current_managed.saturating_add(new_stamp.size) > MAX_MANAGED_SOURCE_BYTES {
            return Err(EditError::ManagedSourcesTooLarge);
        }
    }
    let (sources_before, noted_before) = (edits.added.len(), edits.journal.as_ref().map(|o| (o.seq, o.ops.len())));
    let source = match existing_idx {
        Some(found) => {
            if edits.added[found].stamp != stamp {
                return Err(EditError::SourceChanged);
            }
            u16::try_from(found + 1).map_err(|_| EditError::TooManySources)?
        }
        None => {
            if edits.added.len() >= MAX_SOURCES {
                return Err(EditError::TooManySources);
            }
            let added = AddedSource {
                path: path.to_path_buf().into_boxed_path(),
                page_count,
                stamp,
                kept: false,
                protected,
                holds: None,
                blank: None,
                managed: true,
            };
            edits.note(|| JournalOp::AddSource(added.to_record()));
            edits.added.push(added);
            u16::try_from(edits.added.len()).map_err(|_| EditError::TooManySources)?
        }
    };
    let slots: Box<[PageSlot]> = (0..page_count)
        .map(|page| PageSlot {
            source,
            page,
            quarter_turns: 0,
        })
        .collect();
    let committed = edits.commit(
        Step::Restore {
            start: at,
            restored: Box::new(RestoredSlots::new(slots, None)),
        },
        None,
    );
    if committed.is_err() && edits.added.len() > sources_before {
        edits.added.truncate(sources_before);
        if let (Some(outbox), Some((seq, len))) = (&mut edits.journal, noted_before) {
            outbox.seq = seq;
            outbox.ops.truncate(len);
        }
    }
    committed
}

/// Applies a replayed [`MultiOp`] from a journal.
pub(super) fn apply_op(edits: &mut PageEdits, op: &MultiOp) -> Result<(), EditError> {
    match op {
        MultiOp::Rotate(runs, turns, by) => {
            edits.acting = (*by).into();
            rotate_runs(edits, runs, i32::from(*turns))
        }
        MultiOp::Delete(runs, by) => {
            edits.acting = (*by).into();
            delete_runs(edits, runs)
        }
        MultiOp::Move(from, to, by) => {
            edits.acting = (*by).into();
            move_runs(edits, from, *to)
        }
    }
}

/// Managed copied/duplicated sources referenced by `edits` (free compartment function so `impl PageEdits` stays within its method budget).
pub fn managed_sources(edits: &PageEdits) -> impl Iterator<Item = (u16, &AddedSource)> {
    edits
        .added
        .iter()
        .enumerate()
        .filter(|(_, added)| added.managed)
        .map(|(at, added)| (u16::try_from(at + 1).unwrap_or(u16::MAX), added))
}

/// If the just-applied edit/redo (reading `undo.last()`) or undo (reading `redo.last()`) was a single or
/// disjoint deletion, returns how many deleted slots sat strictly before `old_index` so `after_change` lands
/// on the exact next surviving page instead of skipping ahead or reusing an unrelated older undo entry.
pub(crate) fn deleted_before_index(edits: &PageEdits, old_index: u32, from_redo: bool) -> u32 {
    let Some(top) = (if from_redo { edits.history.redo.last() } else { edits.history.undo.last() }) else {
        return 0;
    };
    match &top.step {
        Step::Restore { start, restored } => {
            let len = u32::try_from(restored.slots.len()).unwrap_or(0);
            old_index.saturating_sub(*start).min(len)
        }
        Step::Multi(multi) => match &**multi {
            MultiStep::RestoreRuns { runs } => runs
                .iter()
                .map(|(start, restored)| {
                    let len = u32::try_from(restored.slots.len()).unwrap_or(0);
                    old_index.saturating_sub(*start).min(len)
                })
                .fold(0u32, u32::saturating_add),
            _ => 0,
        },
        _ => 0,
    }
}

/// Dynamic Mac-idiomatic Undo and Redo menu titles for `edits`' top history steps (Edit Mode M2).
#[must_use]
pub fn undo_redo_labels(edits: &PageEdits) -> (&'static str, &'static str) {
    let undo = edits.history.undo.last().map_or("Undo", |entry| step_label(&entry.step, edits, true));
    let redo = edits.history.redo.last().map_or("Redo", |entry| step_label(&entry.step, edits, false));
    (undo, redo)
}

fn step_label(step: &Step, edits: &PageEdits, is_undo: bool) -> &'static str {
    match step {
        Step::Rotate { len, .. } => match (is_undo, *len == 1) {
            (true, true) => "Undo Rotate Page",
            (true, false) => "Undo Rotate Pages",
            (false, true) => "Redo Rotate Page",
            (false, false) => "Redo Rotate Pages",
        },
        Step::Move { len, .. } => match (is_undo, *len == 1) {
            (true, true) => "Undo Move Page",
            (true, false) => "Undo Move Pages",
            (false, true) => "Redo Move Page",
            (false, false) => "Redo Move Pages",
        },
        // In the undo stack, `Remove` undoes an insertion (blank/paste/insert); in redo, it redoes a deletion.
        Step::Remove { start, len } => {
            if is_undo {
                let first_slot = edits.slots.get(*start as usize);
                let added = first_slot
                    .and_then(|slot| slot.source.checked_sub(1))
                    .and_then(|idx| edits.added.get(usize::from(idx)));
                if added.is_some_and(|src| src.blank.is_some()) {
                    if *len == 1 { "Undo Insert Blank Page" } else { "Undo Insert Blank Pages" }
                } else if added.is_some_and(|src| src.managed && is_dup_source(src)) {
                    if *len == 1 { "Undo Duplicate Page" } else { "Undo Duplicate Pages" }
                } else if added.is_some_and(|src| src.managed) {
                    if *len == 1 { "Undo Paste Page" } else { "Undo Paste Pages" }
                } else if *len == 1 {
                    "Undo Insert Page"
                } else {
                    "Undo Insert Pages"
                }
            } else if *len == 1 {
                "Redo Delete Page"
            } else {
                "Redo Delete Pages"
            }
        }
        // In the undo stack, `Restore` undoes a deletion; in redo, it redoes an insertion.
        Step::Restore { restored, .. } => {
            let single = restored.slots.len() == 1;
            if is_undo {
                if single { "Undo Delete Page" } else { "Undo Delete Pages" }
            } else {
                let added = restored
                    .slots
                    .first()
                    .and_then(|slot| slot.source.checked_sub(1))
                    .and_then(|idx| edits.added.get(usize::from(idx)));
                if added.is_some_and(|src| src.blank.is_some()) {
                    if single { "Redo Insert Blank Page" } else { "Redo Insert Blank Pages" }
                } else if added.is_some_and(|src| src.managed && is_dup_source(src)) {
                    if single { "Redo Duplicate Page" } else { "Redo Duplicate Pages" }
                } else if added.is_some_and(|src| src.managed) {
                    if single { "Redo Paste Page" } else { "Redo Paste Pages" }
                } else if single {
                    "Redo Insert Page"
                } else {
                    "Redo Insert Pages"
                }
            }
        }
        Step::Mark(_) => {
            if is_undo {
                "Undo Highlight"
            } else {
                "Redo Highlight"
            }
        }
        Step::Multi(multi) => match &**multi {
            MultiStep::Rotate { .. } => {
                if is_undo {
                    "Undo Rotate Pages"
                } else {
                    "Redo Rotate Pages"
                }
            }
            MultiStep::Delete { .. } => {
                if is_undo {
                    "Undo Insert Pages"
                } else {
                    "Redo Delete Pages"
                }
            }
            MultiStep::RestoreRuns { .. } => {
                if is_undo {
                    "Undo Delete Pages"
                } else {
                    "Redo Insert Pages"
                }
            }
            MultiStep::Move { .. } | MultiStep::Scatter { .. } => {
                if is_undo {
                    "Undo Move Pages"
                } else {
                    "Redo Move Pages"
                }
            }
        },
        Step::Text(step) => super::text::action_label(step, is_undo),
        Step::PageBox(step) => match (step.items.len(), is_undo) {
            (1, true) => "Undo Crop Page",
            (1, false) => "Redo Crop Page",
            (_, true) => "Undo Crop Pages",
            (_, false) => "Redo Crop Pages",
        },
    }
}

fn is_dup_source(src: &super::AddedSource) -> bool {
    src.path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("managed-dup-"))
}

/// Exact heap byte accounting for a serialized [`MultiStepRecord`], matching `MultiStep::held_bytes()` byte-for-byte
/// so live history and checkpoint validation agree across both restore and non-restore multi-range steps.
pub(crate) fn step_record_held_bytes(step: &MultiStepRecord) -> (u64, u64) {
    let base = size_of::<MultiStep>() as u64;
    match step {
        MultiStepRecord::Rotate { runs, .. } | MultiStepRecord::Delete { runs } => {
            (0, base.saturating_add((runs.len() as u64).saturating_mul(size_of::<(u32, u32)>() as u64)))
        }
        MultiStepRecord::Move { from, .. } => (0, base.saturating_add((from.len() as u64).saturating_mul(size_of::<(u32, u32)>() as u64))),
        MultiStepRecord::Scatter { to, .. } => (0, base.saturating_add((to.len() as u64).saturating_mul(size_of::<(u32, u32)>() as u64))),
        MultiStepRecord::RestoreRuns { runs } => {
            let mut total_slots = 0u64;
            let mut bytes = base.saturating_add((runs.len() as u64).saturating_mul(size_of::<(u32, RestoredSlots)>() as u64));
            for run in runs {
                let slots: u64 = run.runs.iter().map(|r| u64::from(r.2)).fold(0u64, u64::saturating_add);
                total_slots = total_slots.saturating_add(slots);
                bytes = bytes.saturating_add(slots.saturating_mul(size_of::<PageSlot>() as u64));
                if !run.instances.is_empty() {
                    bytes = bytes.saturating_add(slots.saturating_mul(size_of::<PageInstanceId>() as u64));
                }
            }
            (total_slots, bytes)
        }
    }
}

/// Validates a [`MultiStepRecord`] against `length` (mutating `length` backwards as `steps_fit` walks undo/redo),
/// checking all runs and nested `RestoreRuns` slots/instances.
pub(crate) fn step_record_fits(step: &MultiStepRecord, length: &mut u64, file_pages: u32, added: &[AddedRecord]) -> bool {
    match step {
        MultiStepRecord::Rotate { runs, quarter_turns } => *quarter_turns < 4 && runs_valid_for_len(runs, *length).is_some(),
        MultiStepRecord::Delete { runs } => {
            let Some(total) = runs_valid_for_len(runs, *length) else {
                return false;
            };
            *length -= total;
            true
        }
        MultiStepRecord::RestoreRuns { runs } => {
            if runs.is_empty() || runs.len() > MAX_MULTI_RUNS {
                return false;
            }
            let mut cur = *length;
            let mut prev_end = 0u64;
            for (idx, run) in runs.iter().enumerate() {
                let s = u64::from(run.start);
                if s > cur || (idx > 0 && s < prev_end) {
                    return false;
                }
                let run_len: u64 = run.runs.iter().map(|r| u64::from(r.2)).sum();
                if run_len == 0
                    || !run.runs.iter().all(|r| {
                        let source_len = if r.0 == 0 {
                            Some(file_pages)
                        } else {
                            added.get(usize::from(r.0) - 1).map(|a| a.page_count)
                        };
                        r.2 > 0 && r.3 < 4 && source_len.is_some_and(|sl| u64::from(r.1) + u64::from(r.2) <= u64::from(sl))
                    })
                    || (!run.instances.is_empty() && !instances::runs_fit(&run.instances, run_len))
                {
                    return false;
                }
                cur += run_len;
                if cur > MAX_PAGES as u64 {
                    return false;
                }
                prev_end = s + run_len;
            }
            *length = cur;
            true
        }
        MultiStepRecord::Move { from, to } => {
            let Some(total) = runs_valid_for_len(from, *length) else {
                return false;
            };
            u64::from(*to) + total <= *length
        }
        MultiStepRecord::Scatter { from, to } => {
            let Some(total) = runs_valid_for_len(to, *length) else {
                return false;
            };
            u64::from(*from) + total <= *length
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::marks::{self, MarkChange, MarkPage, MarkRect};
    use crate::record::{INSTANCED_JOURNAL_VERSION, JournalHeader, MULTI_EDIT_JOURNAL_VERSION, RecordError, journal_start, parse_journal, validate_edits};

    fn order(edits: &PageEdits) -> Vec<u32> {
        edits.slots().iter().map(|s| s.page).collect()
    }

    /// Failure: disjoint move/delete/rotate steps don't round-trip cleanly through undo, redo, checkpoint, and replay.
    #[test]
    fn disjoint_move_delete_rotate_and_gap_move_round_trip() {
        let mut edits = PageEdits::new(7);
        edits.journal_from_now();
        // Move pages 1, 3-4 (0-based: (0,1), (2,2)) to position 3 (0-based 2):
        // Remaining [1, 4, 5, 6]; splice [0, 2, 3] at 2 -> [1, 4, 0, 2, 3, 5, 6].
        move_runs(&mut edits, &[(0, 1), (2, 2)], 2).unwrap();
        assert_eq!(order(&edits), [1, 4, 0, 2, 3, 5, 6]);

        // Rotate disjoint runs (0,1) and (3,2) by 90°.
        rotate_runs(&mut edits, &[(0, 1), (3, 2)], 1).unwrap();
        assert_eq!(edits.slots().iter().map(|s| s.quarter_turns).collect::<Vec<_>>(), [1, 0, 0, 1, 1, 0, 0]);

        // Delete disjoint runs (1,1) and (5,2) -> leaves [1, 0, 2, 3].
        delete_runs(&mut edits, &[(1, 1), (5, 2)]).unwrap();
        assert_eq!(order(&edits), [1, 0, 2, 3]);

        // Checkpoint + replay match live identically.
        let rec = edits.to_record();
        assert!(validate_edits(&rec).is_ok());
        let from_rec = PageEdits::from_record(&rec).unwrap();
        assert_eq!(from_rec.to_record(), rec);
        let ops = edits.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
        let (mut replayed, applied) = PageEdits::replay(7, None, &ops).unwrap();
        assert_eq!(applied, ops.len());
        assert_eq!(replayed.to_record(), rec);

        // Undo all 3 steps back to [0,1,2,3,4,5,6] with 0 turns.
        assert!(replayed.undo() && replayed.undo() && replayed.undo());
        assert!(!replayed.is_edited());
        assert_eq!(order(&replayed), [0, 1, 2, 3, 4, 5, 6]);
        assert!(replayed.slots().iter().all(|s| s.quarter_turns == 0));

        // Redo all 3 back to exact edited state.
        assert!(replayed.redo() && replayed.redo() && replayed.redo());
        assert_eq!(replayed.to_record(), rec);

        // Drag-and-drop gap formula: slots [0,1,2,3,4], select 1 and 3 (0-based), drop onto gap 4:
        // count(s < 4) = 2 -> to = 4 - 2 = 2 -> remaining [0, 2, 4], splice [1, 3] at 2 -> [0, 2, 1, 3, 4].
        let mut drag = PageEdits::new(5);
        move_runs_to_gap(&mut drag, &[(1, 1), (3, 1)], 4).unwrap();
        assert_eq!(order(&drag), [0, 2, 1, 3, 4]);
    }

    /// Failure: deleting all pages via disjoint ranges is allowed instead of refusing with LastPage.
    #[test]
    fn disjoint_delete_refuses_removing_last_page() {
        let mut edits = PageEdits::new(4);
        assert_eq!(delete_runs(&mut edits, &[(0, 2), (2, 2)]), Err(EditError::LastPage));
        assert_eq!(edits.len(), 4);
    }

    /// Failure: inserting two blank pages of the same median size aliases highlights between them or fails replay.
    #[test]
    fn blank_pages_have_independent_instances_and_replay_deterministically() {
        let mut edits = PageEdits::new(2);
        edits.journal_from_now();
        let letter = BlankSize::from_pt(612.0, 792.0).unwrap();
        insert_blank(&mut edits, 1, letter).unwrap();
        insert_blank(&mut edits, 2, letter).unwrap();
        assert_eq!(edits.len(), 4);
        assert_eq!(edits.added_sources().len(), 1, "same blank size shares one synthetic source");
        assert_eq!(edits.added_sources()[0].blank, Some(letter));
        assert!(instances::slot_ids(&edits).is_some(), "duplicate blank size materializes independent instances");

        // Highlight first blank page only; second blank page stays clean.
        let slot = edits.slots()[1];
        let inst = instances::instance_at(&edits, 1).unwrap();
        edits
            .mark(MarkChange::Add {
                pages: vec![MarkPage {
                    source: slot.source,
                    page: slot.page,
                    instance: Some(inst),
                    rects: vec![MarkRect {
                        x: 10.0,
                        y: 10.0,
                        width: 50.0,
                        height: 12.0,
                    }],
                }],
            })
            .unwrap();
        let placed = marks::on_positions(&edits);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].0, 1);

        // Journal requires v4 (refused by M0 v3 reader as Newer(4)) and replays identically without disk I/O.
        let header = JournalHeader::new(1, Path::new("/d/a.pdf"), None, 2, 0);
        let bytes = journal_start(&header, Some(&edits.to_record()));
        assert_eq!(
            parse_journal(&bytes, INSTANCED_JOURNAL_VERSION),
            Err(RecordError::Newer(MULTI_EDIT_JOURNAL_VERSION))
        );
        assert_eq!(
            parse_journal(&bytes, MULTI_EDIT_JOURNAL_VERSION).unwrap().header.version,
            MULTI_EDIT_JOURNAL_VERSION
        );
        let ops = edits.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
        let (replayed, applied) = PageEdits::replay(2, None, &ops).unwrap();
        assert_eq!(applied, ops.len());
        assert_eq!(replayed.to_record(), edits.to_record());
    }

    /// Failure: managed clipboard/duplicate sources exceed the 64 MiB per-document cap or replay bypasses it.
    #[test]
    fn managed_sources_cap_is_enforced() {
        let mut edits = PageEdits::new(1);
        let big = FileStamp {
            size: 40 * 1024 * 1024,
            mtime_ns: 1,
            device: 1,
            inode: 1,
        };
        insert_managed_pdf(&mut edits, 1, Path::new("/tmp/managed-0123456789abcdef-1.keptpages"), 1, Some(big), false).unwrap();
        let big2 = FileStamp { inode: 2, ..big };
        assert_eq!(
            insert_managed_pdf(&mut edits, 2, Path::new("/tmp/managed-0123456789abcdef-2.keptpages"), 1, Some(big2), false,),
            Err(EditError::ManagedSourcesTooLarge),
            "40 + 40 = 80 MiB > 64 MiB cap"
        );

        // Journal replay must enforce the same 64 MiB aggregate cap (Astra Should-Fix #2).
        let mk = |seq: u32, inode: u64| AddedRecord {
            path: crate::record::PathField::Text(format!("/tmp/managed-0123456789abcdef-{seq}.keptpages")),
            page_count: 1,
            file: Some(crate::record::FileRecord {
                size: 40 * 1024 * 1024,
                mtime_ns: 1,
                device: 1,
                inode,
            }),
            kept: false,
            protected: false,
            holds: None,
            blank: None,
            managed: true,
        };
        let ops = vec![JournalOp::AddSource(mk(1, 1)), JournalOp::AddSource(mk(2, 2))];
        let (replayed, applied) = PageEdits::replay(1, None, &ops).unwrap();
        assert_eq!(applied, 1, "second 40 MiB managed source must be refused during replay");
        assert_eq!(replayed.added_sources().len(), 1);
        assert!(validate_edits(&replayed.to_record()).is_ok());
    }

    /// Failure (Astra Blocking #6): live multi-range history byte accounting and checkpoint validation disagree,
    /// causing a valid live multi-range deletion history to fail `validate_edits`.
    #[test]
    fn multi_range_checkpoint_byte_accounting_matches_live_history() {
        let mut edits = PageEdits::new(2_000);
        // Alternating single-page deletes: 500 disjoint 1-page runs in one atomic step.
        let runs: Vec<(u32, u32)> = (0..500).map(|i| (i * 2, 1)).collect();
        delete_runs(&mut edits, &runs).unwrap();
        let rec = edits.to_record();
        assert!(validate_edits(&rec).is_ok());
        // Exact byte parity between live step and validator's `step_record_held_bytes`.
        let live_bytes = edits.history_bytes() as u64;
        let crate::record::StepRecord::Multi(ref step_rec) = rec.undo[0].step else {
            panic!("expected MultiStepRecord");
        };
        let (_, validated_bytes) = step_record_held_bytes(step_rec);
        assert_eq!(validated_bytes, live_bytes);
    }
}
