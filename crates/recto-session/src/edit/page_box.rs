//! **Lossless per-instance page-box edits, atomic multi-page undo/redo, and v6 journaling** (Edit Mode M5).
//!
//! All page-box (`/MediaBox` / `/CropBox`) edit state lives in this compartment (free functions taking
//! `&mut PageEdits`) so `PageEdits` stays within its method ratchet ceiling, idle edited tabs pay 8 bytes
//! (`Option<Box<BoxEdits>>`), and duplicated/pasted copies stay strictly isolated via [`PageInstanceId`].

use super::instances::{self, MAX_INSTANCE_ID, PageInstanceId};
use super::{EditError, PageEdits, Step};
use crate::record::{AddedRecord, AuthorName, JournalOp};
use recto_core::page_box::PageBoxEdit;
use recto_core::save::PageBoxChange;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Maximum live staged page-box edits in one edited document.
pub const MAX_BOX_EDITS: usize = 4_096;
/// Maximum pages mutated in a single atomic `Step::PageBox` step.
pub const MAX_BOX_STEP_ITEMS: usize = 4_096;

/// One staged lossless page-box edit on a specific logical page instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageBoxEntry {
    pub instance: PageInstanceId,
    pub source: u16,
    pub page: u32,
    pub edit: PageBoxEdit,
}

/// Boxed per-document page-box store held as `Option<Box<BoxEdits>>` on [`PageEdits`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct BoxEdits {
    entries: BTreeMap<PageInstanceId, PageBoxEntry>,
}

impl BoxEdits {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn get(&self, instance: PageInstanceId) -> Option<&PageBoxEntry> {
        self.entries.get(&instance)
    }

    pub(super) fn set(&mut self, entry: PageBoxEntry) {
        self.entries.insert(entry.instance, entry);
    }

    pub(super) fn remove(&mut self, instance: PageInstanceId) -> Option<PageBoxEntry> {
        self.entries.remove(&instance)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &PageBoxEntry> {
        self.entries.values()
    }

    pub(super) fn sources_mut(&mut self) -> impl Iterator<Item = &mut u16> {
        self.entries.values_mut().map(|e| &mut e.source)
    }
}

/// One page's before/after box transition inside an atomic [`PageBoxStep`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PageBoxStepItem {
    pub(super) instance: PageInstanceId,
    pub(super) source: u16,
    pub(super) page: u32,
    pub(super) before: Option<PageBoxEdit>,
    pub(super) after: Option<PageBoxEdit>,
}

/// Reversible atomic undo/redo step for one or more page-box edits, boxed inside `Step::PageBox`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PageBoxStep {
    pub(super) items: Vec<PageBoxStepItem>,
}

impl PageBoxStep {
    pub(super) fn held_bytes(&self) -> usize {
        size_of::<Self>() + self.items.len() * size_of::<PageBoxStepItem>()
    }

    pub(super) fn uses_source(&self, source: u16) -> bool {
        source != 0 && self.items.iter().any(|it| it.source == source)
    }

    pub(super) fn to_record(&self) -> PageBoxStepRecord {
        PageBoxStepRecord {
            items: self
                .items
                .iter()
                .map(|it| PageBoxStepItemRecord {
                    instance: it.instance,
                    source: it.source,
                    page: it.page,
                    before_media: it.before.map(|e| e.media_box),
                    before_crop: it.before.and_then(|e| e.crop_box),
                    after_media: it.after.map(|e| e.media_box),
                    after_crop: it.after.and_then(|e| e.crop_box),
                })
                .collect(),
        }
    }

    pub(super) fn from_record(rec: &PageBoxStepRecord) -> Self {
        Self {
            items: rec
                .items
                .iter()
                .map(|it| PageBoxStepItem {
                    instance: it.instance,
                    source: it.source,
                    page: it.page,
                    before: it.before_media.map(|m| PageBoxEdit {
                        media_box: m,
                        crop_box: it.before_crop,
                    }),
                    after: it.after_media.map(|m| PageBoxEdit {
                        media_box: m,
                        crop_box: it.after_crop,
                    }),
                })
                .collect(),
        }
    }
}

/// Serialized live page-box edit stored in v6 checkpoints (`EditsRecord::box_edits`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBoxEditRecord {
    pub instance: PageInstanceId,
    pub source: u16,
    pub page: u32,
    pub media_box: [i32; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_box: Option<[i32; 4]>,
}

/// One item in a serialized [`PageBoxStepRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBoxStepItemRecord {
    pub instance: PageInstanceId,
    pub source: u16,
    pub page: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_media: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_crop: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_media: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_crop: Option<[i32; 4]>,
}

/// Serialized reversible page-box step stored in v6 checkpoints (`StepRecord::PageBox`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBoxStepRecord {
    pub items: Vec<PageBoxStepItemRecord>,
}

/// One page target inside a forward v6 [`PageBoxOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBoxOpItem {
    pub position: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_box: Option<[i32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_box: Option<[i32; 4]>,
}

/// Forward v6 journal operation for atomic single- or multi-page box edits (`JournalOp::PageBox`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBoxOp {
    pub items: Vec<PageBoxOpItem>,
    pub by: AuthorName,
}

/// Stages lossless page-box edits (or clears them with `None`) on one or more active page positions as a
/// single atomic undoable `Step::PageBox`. Returns `Ok(false)` without mutating when nothing changes.
pub fn set_page_boxes(edits: &mut PageEdits, changes: &[(u32, Option<PageBoxEdit>)]) -> Result<bool, EditError> {
    if changes.is_empty() || changes.len() > MAX_BOX_STEP_ITEMS {
        return Err(EditError::OutOfRange);
    }
    let mut seen_pos = HashSet::with_capacity(changes.len());
    let mut items = Vec::with_capacity(changes.len());
    let mut new_entries = 0usize;

    for &(position, target) in changes {
        if !seen_pos.insert(position) {
            return Err(EditError::OutOfRange);
        }
        if let Some(e) = target
            && e.validate().is_err()
        {
            return Err(EditError::OutOfRange);
        }
        let pos = usize::try_from(position).map_err(|_| EditError::OutOfRange)?;
        let slot = *edits.slots.get(pos).ok_or(EditError::OutOfRange)?;
        let instance = instances::instance_at(edits, position).ok_or(EditError::OutOfRange)?;
        let before = edits.boxes.as_deref().and_then(|b| b.get(instance)).map(|e| e.edit);
        if before == target {
            continue;
        }
        if before.is_none() && target.is_some() {
            new_entries += 1;
        }
        items.push(PageBoxStepItem {
            instance,
            source: slot.source,
            page: slot.page,
            before,
            after: target,
        });
    }
    if items.is_empty() {
        return Ok(false);
    }
    let cur_count = edits.boxes.as_deref().map_or(0, |b| b.entries.len());
    if cur_count.saturating_add(new_entries) > MAX_BOX_EDITS {
        return Err(EditError::HistoryFull);
    }
    edits.commit(Step::PageBox(Box::new(PageBoxStep { items })), None)?;
    Ok(true)
}

/// Convenience wrapper for staging a single page's box edit.
pub fn set_page_box(edits: &mut PageEdits, position: u32, edit: Option<PageBoxEdit>) -> Result<bool, EditError> {
    set_page_boxes(edits, &[(position, edit)])
}

pub(super) fn can_apply(edits: &PageEdits, step: &PageBoxStep) -> bool {
    let mut delta: isize = 0;
    for item in &step.items {
        let has = edits.boxes.as_deref().and_then(|b| b.get(item.instance)).is_some();
        match (has, item.after.is_some()) {
            (false, true) => delta += 1,
            (true, false) => delta -= 1,
            _ => {}
        }
    }
    let cur = edits.boxes.as_deref().map_or(0, |b| b.entries.len()) as isize;
    cur + delta <= MAX_BOX_EDITS as isize
}

pub(super) fn journal_op(edits: &PageEdits, step: &PageBoxStep, by: AuthorName) -> Option<JournalOp> {
    // Build ONE reverse instance->position map (O(N + K) instead of O(N * K) — Astra M5 S10).
    let by_pos = instances::by_position(edits);
    let mut items = Vec::with_capacity(step.items.len());
    for it in &step.items {
        let &position = by_pos.get(&it.instance)?;
        items.push(PageBoxOpItem {
            position,
            media_box: it.after.map(|e| e.media_box),
            crop_box: it.after.and_then(|e| e.crop_box),
        });
    }
    Some(JournalOp::PageBox(PageBoxOp { items, by }))
}

pub(super) fn apply(edits: &mut PageEdits, step: PageBoxStep) -> PageBoxStep {
    let mut inv_items = Vec::with_capacity(step.items.len());
    for it in step.items {
        match it.after {
            Some(edit) => {
                let store = edits.boxes.get_or_insert_with(|| Box::new(BoxEdits::default()));
                store.set(PageBoxEntry {
                    instance: it.instance,
                    source: it.source,
                    page: it.page,
                    edit,
                });
            }
            None => {
                if let Some(store) = edits.boxes.as_deref_mut() {
                    store.remove(it.instance);
                    if store.is_empty() {
                        edits.boxes = None;
                    }
                }
            }
        }
        inv_items.push(PageBoxStepItem {
            instance: it.instance,
            source: it.source,
            page: it.page,
            before: it.after,
            after: it.before,
        });
    }
    PageBoxStep { items: inv_items }
}

pub(super) fn apply_op(edits: &mut PageEdits, op: &PageBoxOp) -> bool {
    if op.items.is_empty() || op.items.len() > MAX_BOX_STEP_ITEMS {
        return false;
    }
    let mut changes = Vec::with_capacity(op.items.len());
    for it in &op.items {
        let edit = match (it.media_box, it.crop_box) {
            (Some(media_box), crop_box) => {
                let e = PageBoxEdit { media_box, crop_box };
                if e.validate().is_err() {
                    return false;
                }
                Some(e)
            }
            (None, None) => None,
            (None, Some(_)) => return false,
        };
        changes.push((it.position, edit));
    }
    edits.acting = op.by.into();
    edits.may_push_owner = true;
    set_page_boxes(edits, &changes) == Ok(true)
}

pub(super) fn hash_active(edits: &PageEdits, hash: &mut crc32fast::Hasher) {
    let Some(store) = edits.boxes.as_deref() else {
        return;
    };
    let Some(insts) = instances::slot_ids(edits) else {
        return;
    };
    for (pos, &inst) in insts.iter().enumerate() {
        if let Some(entry) = store.get(inst) {
            hash.update(&(pos as u32).to_le_bytes());
            for v in entry.edit.media_box {
                hash.update(&v.to_le_bytes());
            }
            match entry.edit.crop_box {
                Some(cb) => {
                    hash.update(&[1]);
                    for v in cb {
                        hash.update(&v.to_le_bytes());
                    }
                }
                None => hash.update(&[0]),
            }
        }
    }
}

#[must_use]
pub fn has_any_on_active_slots(edits: &PageEdits) -> bool {
    let Some(store) = edits.boxes.as_deref() else {
        return false;
    };
    if store.is_empty() {
        return false;
    }
    let Some(insts) = instances::slot_ids(edits) else {
        return false;
    };
    insts.iter().any(|&id| store.get(id).is_some())
}

#[must_use]
pub fn has_any(edits: &PageEdits) -> bool {
    edits.boxes.as_deref().is_some_and(|b| !b.is_empty())
}

#[must_use]
pub fn has_any_or_history(edits: &PageEdits) -> bool {
    has_any(edits) || edits.history.undo.iter().chain(&edits.history.redo).any(|e| matches!(e.step, Step::PageBox(_)))
}

/// Returns the staged [`PageBoxEdit`] on active page `position` (0-based), if any.
#[must_use]
pub fn for_position(edits: &PageEdits, position: u32) -> Option<PageBoxEdit> {
    let store = edits.boxes.as_deref()?;
    let inst = instances::slot_ids(edits)?.get(position as usize).copied()?;
    store.get(inst).map(|e| e.edit)
}

/// Extracts all staged [`PageBoxChange`]s for active pages in output order (0-based).
#[must_use]
pub fn for_save(edits: &PageEdits) -> Vec<PageBoxChange> {
    let Some(store) = edits.boxes.as_deref() else {
        return Vec::new();
    };
    if store.is_empty() {
        return Vec::new();
    }
    let Some(insts) = instances::slot_ids(edits) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (pos, &inst) in insts.iter().enumerate() {
        if let Some(entry) = store.get(inst) {
            out.push(PageBoxChange {
                position: pos as u32,
                edit: entry.edit,
            });
        }
    }
    out
}

/// Extracts staged [`PageBoxChange`]s for an arbitrary subset of selected active positions (for Extract / Copy Page).
#[must_use]
pub fn for_selected_positions(edits: &PageEdits, selected_positions: &[u32]) -> Vec<PageBoxChange> {
    let Some(store) = edits.boxes.as_deref() else {
        return Vec::new();
    };
    if store.is_empty() {
        return Vec::new();
    }
    let Some(insts) = instances::slot_ids(edits) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (out_pos, &orig_pos) in selected_positions.iter().enumerate() {
        let Some(&inst) = insts.get(orig_pos as usize) else {
            continue;
        };
        if let Some(entry) = store.get(inst) {
            out.push(PageBoxChange {
                position: out_pos as u32,
                edit: entry.edit,
            });
        }
    }
    out
}

pub(super) fn prune_unreachable(edits: &mut PageEdits, reachable: &HashSet<PageInstanceId>) {
    let Some(store) = edits.boxes.as_deref_mut() else {
        return;
    };
    store.entries.retain(|inst, _| reachable.contains(inst));
    if store.is_empty() {
        edits.boxes = None;
    }
}

/// Whether saving `edits` will drop any `Author::Owner` page-box step because an active page carrying a staged
/// box edit is baked into the saved PDF (Astra M5 B5: feeds the shared owner-protection Save gate).
#[must_use]
pub fn drops_owner_steps(edits: &PageEdits) -> bool {
    let rewritten = active_edited_instances(edits);
    if rewritten.is_empty() {
        return false;
    }
    edits.history.undo.iter().chain(&edits.history.redo).any(|entry| {
        entry.by == super::Author::Owner && matches!(&entry.step, Step::PageBox(step) if step.items.iter().any(|it| rewritten.contains(&it.instance)))
    })
}

fn active_edited_instances(edits: &PageEdits) -> HashSet<PageInstanceId> {
    let mut out = HashSet::new();
    let Some(store) = edits.boxes.as_deref() else {
        return out;
    };
    let Some(insts) = instances::slot_ids(edits) else {
        return out;
    };
    for &inst in insts {
        if store.get(inst).is_some() {
            out.insert(inst);
        }
    }
    out
}

/// Instance-aware Save rebasing (mirrors `text::saved`, Astra M5 B5):
/// - Active pages with staged box edits baked into the saved PDF clear their live entries and roll off only
///   history steps referencing those rewritten instances (accounting for every dropped step & history bytes).
/// - Untouched active pages (e.g. an undone `Step::PageBox` in `redo`) keep their history intact, remapping
///   `(source, page)` to `(0, saved_position)`.
/// - Deleted recoverable pages keep their staged box edits & history remapped onto `kept` (`own_pages_at`),
///   rolling off cleanly only when no kept copy preserved that page.
pub(super) fn saved(edits: &mut PageEdits, own_pages_at: Option<(u16, Option<&[u32]>)>) -> usize {
    let active_pos = instances::by_position(edits);
    let rewritten = active_edited_instances(edits);
    let remap_deleted = |source: u16, page: u32| -> Option<(u16, u32)> {
        if source != 0 {
            return Some((source, page));
        }
        let (kept_src, holds) = own_pages_at?;
        match holds {
            None => Some((kept_src, page)),
            Some(pages) => pages.binary_search(&page).ok().and_then(|at| Some((kept_src, u32::try_from(at).ok()?))),
        }
    };

    if let Some(store) = edits.boxes.as_deref_mut() {
        let mut keep = BTreeMap::new();
        for (inst, mut entry) in std::mem::take(&mut store.entries) {
            if rewritten.contains(&inst) {
                continue;
            }
            if let Some(&new_pos) = active_pos.get(&inst) {
                entry.source = 0;
                entry.page = new_pos;
                keep.insert(inst, entry);
            } else if let Some((new_src, new_page)) = remap_deleted(entry.source, entry.page) {
                entry.source = new_src;
                entry.page = new_page;
                keep.insert(inst, entry);
            }
        }
        store.entries = keep;
        if store.is_empty() {
            edits.boxes = None;
        }
    }

    let mut rolled_off = 0usize;
    let mut dropped_bytes = 0usize;
    for list in [&mut edits.history.undo, &mut edits.history.redo] {
        list.retain_mut(|entry| match &mut entry.step {
            Step::PageBox(step) => {
                let mut ok = true;
                for it in &mut step.items {
                    if rewritten.contains(&it.instance) {
                        ok = false;
                        break;
                    } else if let Some(&new_pos) = active_pos.get(&it.instance) {
                        it.source = 0;
                        it.page = new_pos;
                    } else if let Some((new_src, new_page)) = remap_deleted(it.source, it.page) {
                        it.source = new_src;
                        it.page = new_page;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    rolled_off += 1;
                    dropped_bytes = dropped_bytes.saturating_add(entry.step.held_bytes());
                }
                ok
            }
            _ => true,
        });
    }
    edits.history.bytes = edits.history.bytes.saturating_sub(dropped_bytes);
    rolled_off
}

pub(super) fn to_records(edits: &PageEdits) -> Vec<PageBoxEditRecord> {
    let Some(store) = edits.boxes.as_deref() else {
        return Vec::new();
    };
    store
        .iter()
        .map(|e| PageBoxEditRecord {
            instance: e.instance,
            source: e.source,
            page: e.page,
            media_box: e.edit.media_box,
            crop_box: e.edit.crop_box,
        })
        .collect()
}

pub(super) fn from_records(records: &[PageBoxEditRecord]) -> Option<Box<BoxEdits>> {
    if records.is_empty() {
        return None;
    }
    let mut store = BoxEdits::default();
    for r in records {
        store.set(PageBoxEntry {
            instance: r.instance,
            source: r.source,
            page: r.page,
            edit: PageBoxEdit {
                media_box: r.media_box,
                crop_box: r.crop_box,
            },
        });
    }
    Some(Box::new(store))
}

/// Validates checkpoint `box_edits` and `StepRecord::PageBox` entries against source bounds, valid box geometry,
/// and reachable logical page-instance IDs.
pub(crate) fn validate_box_records(
    box_edits: &[PageBoxEditRecord],
    undo: &[crate::record::EntryRecord],
    redo: &[crate::record::EntryRecord],
    file_pages: u32,
    added: &[AddedRecord],
    next_instance_id: u32,
) -> bool {
    if box_edits.len() > MAX_BOX_EDITS {
        return false;
    }
    let page_in_source = |source: u16, page: u32| -> bool {
        if source == 0 {
            page < file_pages
        } else {
            added.get(usize::from(source) - 1).is_some_and(|a| page < a.page_count)
        }
    };
    let mut seen = HashSet::with_capacity(box_edits.len());
    for rec in box_edits {
        let raw = rec.instance.get();
        if raw == 0 || raw > MAX_INSTANCE_ID || raw > next_instance_id {
            return false;
        }
        if !seen.insert(rec.instance) || !page_in_source(rec.source, rec.page) {
            return false;
        }
        let edit = PageBoxEdit {
            media_box: rec.media_box,
            crop_box: rec.crop_box,
        };
        if edit.validate().is_err() {
            return false;
        }
    }
    for entry in undo.iter().chain(redo) {
        if let crate::record::StepRecord::PageBox(step) = &entry.step {
            if step.items.is_empty() || step.items.len() > MAX_BOX_STEP_ITEMS {
                return false;
            }
            let mut step_seen = HashSet::with_capacity(step.items.len());
            for it in &step.items {
                let raw = it.instance.get();
                if raw == 0 || raw > MAX_INSTANCE_ID || raw > next_instance_id {
                    return false;
                }
                if !step_seen.insert(it.instance) || !page_in_source(it.source, it.page) {
                    return false;
                }
                for (m, c) in [(it.before_media, it.before_crop), (it.after_media, it.after_crop)] {
                    match (m, c) {
                        (Some(media_box), crop_box) => {
                            if (PageBoxEdit { media_box, crop_box }).validate().is_err() {
                                return false;
                            }
                        }
                        (None, None) => {}
                        (None, Some(_)) => return false,
                    }
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{
        JournalHeader, PAGE_BOX_JOURNAL_VERSION, PathField, RecordError, TEXT_EDIT_JOURNAL_VERSION, journal_start, parse_journal, validate_edits,
    };
    use std::path::Path;

    /// Failure: multi-page box edit fails to undo/redo atomically, or v6 journal replay loses box edits.
    #[test]
    fn page_box_atomic_undo_redo_and_v6_journal_round_trip() {
        let mut edits = PageEdits::new(3);
        edits.journal_from_now();
        let edit0 = PageBoxEdit::from_points([0.0, 0.0, 595.28, 841.89], None).unwrap();
        let edit2 = PageBoxEdit::from_points([0.0, 0.0, 612.0, 792.0], Some([36.0, 36.0, 576.0, 756.0])).unwrap();
        assert!(set_page_boxes(&mut edits, &[(0, Some(edit0)), (2, Some(edit2))]).unwrap());
        assert!(edits.is_edited());
        assert_eq!(for_position(&edits, 0), Some(edit0));
        assert_eq!(for_position(&edits, 1), None);
        assert_eq!(for_position(&edits, 2), Some(edit2));

        // Checkpoint & v6 journal version gating.
        let rec = edits.to_record();
        assert!(validate_edits(&rec).is_ok());
        assert_eq!(instances::journal_version_for_edits(&edits), PAGE_BOX_JOURNAL_VERSION);
        assert_eq!(instances::journal_version_for_record(&rec), PAGE_BOX_JOURNAL_VERSION);

        let header = JournalHeader {
            version: PAGE_BOX_JOURNAL_VERSION,
            ..JournalHeader::new(1, Path::new("/tmp/a.pdf"), None, 3, 0)
        };
        let bytes = journal_start(&header, Some(&rec));
        assert_eq!(
            parse_journal(&bytes, TEXT_EDIT_JOURNAL_VERSION),
            Err(RecordError::Newer(PAGE_BOX_JOURNAL_VERSION))
        );
        let parsed = parse_journal(&bytes, PAGE_BOX_JOURNAL_VERSION).unwrap();
        let restored = PageEdits::from_record(parsed.base.as_ref().unwrap()).unwrap();
        assert_eq!(for_save(&restored), for_save(&edits));

        // Single atomic undo clears BOTH pages!
        assert!(edits.undo());
        assert_eq!(for_position(&edits, 0), None);
        assert_eq!(for_position(&edits, 2), None);
        assert!(!edits.is_edited());

        // Single atomic redo restores BOTH pages!
        assert!(edits.redo());
        assert_eq!(for_position(&edits, 0), Some(edit0));
        assert_eq!(for_position(&edits, 2), Some(edit2));
        let _ = PathField::from_path(Path::new("/tmp/a.pdf"));
    }

    /// Failure (Astra M5 B3 + B5 + S1): Save drops owner crop history silently, loses deleted-page box edits
    /// on undo, fails to prune unreachable box edits without text, rejects managed image/xfer package names,
    /// or encodes added text boxes at v5 instead of v6.
    #[test]
    fn b3_b5_s1_box_save_rebasing_pruning_managed_names_and_v6_added_text() {
        // B3: managed image & transfer package names pass strict validation.
        assert!(crate::record::is_managed_name("managed-image-0123456789abcdef-1.keptpages"));
        assert!(crate::record::is_managed_name("managed-xfer-0123456789abcdef-42.keptpages"));
        assert!(!crate::record::is_managed_name("managed-evil-0123456789abcdef-1.keptpages"));

        // B5: undone crop step in redo survives append Save; active crop flags `drops_owner_steps` and counts rolled_off.
        let edit0 = PageBoxEdit::from_points([0.0, 0.0, 595.28, 841.89], None).unwrap();
        let mut e = PageEdits::new(2);
        e.rotate(0, 1, 1).unwrap();
        set_page_box(&mut e, 0, Some(edit0)).unwrap();
        assert!(drops_owner_steps(&e));
        assert!(e.undo());
        assert!(!drops_owner_steps(&e), "undone crop in redo is not rewritten on save");
        let rebased = e.rebase_on_saved(2, None, None).unwrap();
        assert_eq!(rebased.rolled_off, 0);
        assert!(e.can_redo());
        assert!(e.redo());
        assert_eq!(for_position(&e, 0), Some(edit0));
        assert!(drops_owner_steps(&e));
        let rebased2 = e.rebase_on_saved(2, None, None).unwrap();
        assert_eq!(rebased2.rolled_off, 1);
        assert!(!has_any(&e));

        // B5: drop_history prunes unreachable deleted-page box edit even when NO text edits exist!
        let mut del = PageEdits::new(2);
        set_page_box(&mut del, 1, Some(edit0)).unwrap();
        del.delete(1, 1).unwrap();
        assert!(has_any(&del));
        let _ = del.drop_history();
        assert!(!has_any(&del), "unreachable box edit must be pruned independently of has_text");

        // S1: added text box requires v6 (`PAGE_BOX_JOURNAL_VERSION`) and rejects forged non-add ID / nonzero hash.
        let mut te = PageEdits::new(1);
        let add_id = recto_core::text_edit::make_added_block_id([720, 6200, 4200, 7200], 1);
        crate::edit::text::add_or_update_text_box(
            &mut te,
            0,
            add_id.clone(),
            [720, 6200, 4200, 7200],
            Some("Hello".into()),
            recto_core::text_edit::TextStyleOverride::default(),
        )
        .unwrap();
        let trec = te.to_record();
        assert_eq!(instances::journal_version_for_edits(&te), PAGE_BOX_JOURNAL_VERSION);
        assert_eq!(instances::journal_version_for_record(&trec), PAGE_BOX_JOURNAL_VERSION);
        let mut bad = trec.clone();
        bad.text_edits[0].block_id = "blk-0123456789abcdef".into();
        assert!(validate_edits(&bad).is_err(), "forged blk- ID with added_rect must fail validation");
    }
}
