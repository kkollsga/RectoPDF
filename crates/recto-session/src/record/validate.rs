//! What a record's edits must be before a list is made of them, moved out of `record.rs` (R4.3), so the record had room for highlights.

use super::*;
use crate::edit::instances::{self, MAX_INSTANCE_ID};
use crate::edit::marks::MarkRecord;

fn runs_slots(runs: &[SlotRun]) -> u64 {
    runs.iter().map(|run| u64::from(run.2)).sum()
}

/// Whether every run is a real range of a real file: as many pages as it says that file has, not just as many as fit in a number.
fn runs_fit(runs: &[SlotRun], file_pages: u32, added: &[AddedRecord]) -> bool {
    runs.iter().all(|run| {
        let length = if run.0 == 0 {
            Some(file_pages)
        } else {
            added.get(usize::from(run.0) - 1).map(|source| source.page_count)
        };
        run.2 > 0 && run.3 < 4 && length.is_some_and(|length| u64::from(run.1) + u64::from(run.2) <= u64::from(length))
    })
}

/// Follows a list of steps, newest first, from a document this long, for the length alone. What's checked is exactly what `PageEdits::apply` relies on having been checked, so a step that passes can't index out of range there.
fn steps_fit(steps: &[EntryRecord], mut length: u64, file_pages: u32, added: &[AddedRecord]) -> Result<(), RecordError> {
    let bad = RecordError::Damaged;
    for entry in steps.iter().rev() {
        match &entry.step {
            StepRecord::Rotate { start, len, quarter_turns } => {
                if *len == 0 || u64::from(*start) + u64::from(*len) > length || *quarter_turns > 3 {
                    return Err(bad("a step out of range"));
                }
            }
            StepRecord::Move { start, len, to } => {
                if *len == 0 || u64::from(*start) + u64::from(*len) > length || u64::from(*to) + u64::from(*len) > length {
                    return Err(bad("a step out of range"));
                }
            }
            StepRecord::Remove { start, len } => {
                if u64::from(*start) + u64::from(*len) > length {
                    return Err(bad("a step out of range"));
                }
                length -= u64::from(*len);
            }
            StepRecord::Mark(step) if !step.fits(file_pages, added) => return Err(bad("a highlight out of range")),
            StepRecord::Mark(_) => {}
            StepRecord::Restore { start, runs, instances } => {
                let run_len = runs_slots(runs);
                if !runs_fit(runs, file_pages, added) || u64::from(*start) > length || (!instances.is_empty() && !instances::runs_fit(instances, run_len)) {
                    return Err(bad("a step out of range"));
                }
                length += run_len;
                if length > MAX_PAGES as u64 {
                    return Err(bad("too many pages"));
                }
            }
            StepRecord::Multi(step) => {
                if !crate::edit::multi::step_record_fits(step, &mut length, file_pages, added) {
                    return Err(bad("a step out of range"));
                }
            }
            StepRecord::Text(step) => {
                if !crate::edit::text::step_record_fits(step, file_pages, added) {
                    return Err(bad("a text edit out of range"));
                }
            }
            StepRecord::PageBox(_) => {}
        }
    }
    Ok(())
}

/// Validates all logical page-instance invariants collectively across active slots, undo/redo restores, marks, and high-water marks:
/// - No partial instance representation (if anything carries an instance or high-water mark, `slot_instances` must be present).
/// - Zero overlapping instance IDs across `slot_instances` and all `StepRecord::Restore.instances`.
/// - Instance-to-origin consistency: every `MarkRecord` with `instance: Some(id)` whose `id` exists in active slots or a restore step
///   must name the exact `(source, page)` of that slot.
/// - Sufficient ID space past the high-water mark for every legacy (`instances: []`) restore step that undo/redo could activate.
fn validate_instances(edits: &EditsRecord, length: u64) -> Result<(), RecordError> {
    let bad = RecordError::Damaged;
    let has_slots = !edits.slot_instances.is_empty();
    if has_slots && !instances::runs_fit(&edits.slot_instances, length) {
        return Err(bad("slot instances out of range"));
    }
    if edits.next_instance_id > MAX_INSTANCE_ID.saturating_add(1) {
        return Err(bad("instance allocator out of range"));
    }
    let any_mark_has_instance = edits.marks.iter().any(|m| m.instance.is_some())
        || edits
            .undo
            .iter()
            .chain(&edits.redo)
            .any(|e| matches!(&e.step, StepRecord::Mark(s) if s.has_instances()));
    let any_restore_has_instance = edits.undo.iter().chain(&edits.redo).any(|e| match &e.step {
        StepRecord::Restore { instances, .. } => !instances.is_empty(),
        StepRecord::Multi(crate::edit::multi::MultiStepRecord::RestoreRuns { runs }) => runs.iter().any(|r| !r.instances.is_empty()),
        _ => false,
    });
    let any_text = !edits.text_edits.is_empty() || edits.undo.iter().chain(&edits.redo).any(|e| matches!(&e.step, StepRecord::Text(_)));
    let any_box = !edits.box_edits.is_empty() || edits.undo.iter().chain(&edits.redo).any(|e| matches!(&e.step, StepRecord::PageBox(_)));
    if !has_slots && (edits.next_instance_id > 0 || any_mark_has_instance || any_restore_has_instance || any_text || any_box) {
        return Err(bad("partial slot instances"));
    }
    if !has_slots {
        return Ok(());
    }

    // Collect all instance ranges across active slots and all restores into an O((R + M) log R) index
    // and verify global disjointness in one sort pass.
    let mut index = instances::OriginIndex::new();
    index.push(&edits.pages, &edits.slot_instances);
    let mut legacy_restore_slots = 0u64;
    for entry in edits.undo.iter().chain(&edits.redo) {
        match &entry.step {
            StepRecord::Restore { runs, instances, .. } => {
                if instances.is_empty() {
                    legacy_restore_slots = legacy_restore_slots.saturating_add(runs_slots(runs));
                } else {
                    index.push(runs, instances);
                }
            }
            StepRecord::Multi(crate::edit::multi::MultiStepRecord::RestoreRuns { runs }) => {
                for run in runs {
                    if run.instances.is_empty() {
                        legacy_restore_slots = legacy_restore_slots.saturating_add(runs_slots(&run.runs));
                    } else {
                        index.push(&run.runs, &run.instances);
                    }
                }
            }
            _ => {}
        }
    }
    if !index.finalize() {
        return Err(bad("duplicate slot instance"));
    }
    let mut max_id = index.max_id();

    // Check every mark's instance ID against active slots, restores, and the high-water mark in O(log R).
    let check_mark = |mark: &MarkRecord, max_id: &mut u32| -> Result<(), RecordError> {
        let Some(inst) = mark.instance else { return Ok(()) };
        let raw = inst.get();
        if raw > MAX_INSTANCE_ID {
            return Err(bad("a highlight instance out of range"));
        }
        *max_id = (*max_id).max(raw);
        if let Some(origin) = index.origin_of(raw)
            && origin != (mark.source, mark.page)
        {
            return Err(bad("a highlight instance disagrees with its page"));
        }
        Ok(())
    };
    for mark in &edits.marks {
        check_mark(mark, &mut max_id)?;
    }
    for entry in edits.undo.iter().chain(&edits.redo) {
        match &entry.step {
            StepRecord::Mark(step) => {
                for mark in step.adds() {
                    check_mark(mark, &mut max_id)?;
                }
            }
            StepRecord::Text(step) => {
                let raw = step.instance.get();
                if raw > MAX_INSTANCE_ID {
                    return Err(bad("a text edit instance out of range"));
                }
                max_id = max_id.max(raw);
                match index.origin_of(raw) {
                    Some(origin) if origin == (step.source, step.page) => {}
                    _ => return Err(bad("a text edit instance disagrees with its page")),
                }
            }
            StepRecord::PageBox(step) => {
                for it in &step.items {
                    let raw = it.instance.get();
                    if raw > MAX_INSTANCE_ID {
                        return Err(bad("a page-box instance out of range"));
                    }
                    max_id = max_id.max(raw);
                    match index.origin_of(raw) {
                        Some(origin) if origin == (it.source, it.page) => {}
                        _ => return Err(bad("a page-box instance disagrees with its page")),
                    }
                }
            }
            _ => {}
        }
    }
    for rec in &edits.text_edits {
        let raw = rec.instance.get();
        if raw > MAX_INSTANCE_ID {
            return Err(bad("a text edit instance out of range"));
        }
        max_id = max_id.max(raw);
        match index.origin_of(raw) {
            Some(origin) if origin == (rec.source, rec.page) => {}
            _ => return Err(bad("a text edit instance disagrees with its page")),
        }
    }
    for rec in &edits.box_edits {
        let raw = rec.instance.get();
        if raw > MAX_INSTANCE_ID {
            return Err(bad("a page-box instance out of range"));
        }
        max_id = max_id.max(raw);
        match index.origin_of(raw) {
            Some(origin) if origin == (rec.source, rec.page) => {}
            _ => return Err(bad("a page-box instance disagrees with its page")),
        }
    }
    validate_text_history(edits)?;

    let min_next = max_id.saturating_add(1);
    if edits.next_instance_id != 0 && edits.next_instance_id < min_next {
        return Err(bad("instance allocator behind existing ids"));
    }
    let effective_next = u64::from(edits.next_instance_id.max(min_next));
    if effective_next.saturating_add(legacy_restore_slots) > u64::from(MAX_INSTANCE_ID) + 1 {
        return Err(bad("instance allocator exhausted by history"));
    }
    Ok(())
}

/// Validates that every `StepRecord::Text` transition in `undo` and `redo` is consistent with live `text_edits`
/// (SF2 + Astra M5 B13): walking each stack in execution order (newest first) must find full `(text, style)` matching
/// `step.before`/`before_style`, at least one of text or style changing (so legitimate style-only edits pass!),
/// consistent `original_hash` and `added_rect` per `(instance, block_id)`, and live count/bytes (including style
/// heap allocations) within bounds.
fn validate_text_history(edits: &EditsRecord) -> Result<(), RecordError> {
    use recto_core::text_edit::TextStyleOverride;
    let bad = RecordError::Damaged;
    let has_text_steps = edits.undo.iter().chain(&edits.redo).any(|e| matches!(e.step, StepRecord::Text(_)));
    if !has_text_steps {
        return Ok(());
    }
    type LiveVal<'a> = (&'a str, TextStyleOverride);
    let mut base_live: std::collections::HashMap<(instances::PageInstanceId, &str), LiveVal<'_>> =
        std::collections::HashMap::with_capacity(edits.text_edits.len());
    let mut hashes: std::collections::HashMap<(instances::PageInstanceId, &str), &str> = std::collections::HashMap::with_capacity(edits.text_edits.len());
    let mut added_rects: std::collections::HashMap<(instances::PageInstanceId, &str), Option<[i32; 4]>> =
        std::collections::HashMap::with_capacity(edits.text_edits.len());
    let mut base_bytes = 0usize;
    for rec in &edits.text_edits {
        let style = TextStyleOverride {
            font: rec.font.clone(),
            font_size_tenths: rec.font_size_tenths,
            color_rgb: rec.color_rgb,
        };
        if !style.is_valid() {
            return Err(bad("invalid style in live text edit"));
        }
        let key = (rec.instance, rec.block_id.as_str());
        if let Some(&prev_hash) = hashes.get(&key)
            && prev_hash != rec.original_hash.as_str()
        {
            return Err(bad("text edit anchor hash disagrees"));
        }
        if let Some(&prev_rect) = added_rects.get(&key)
            && prev_rect != rec.added_rect
        {
            return Err(bad("added text box geometry disagrees"));
        }
        hashes.insert(key, rec.original_hash.as_str());
        added_rects.insert(key, rec.added_rect);
        base_bytes = base_bytes.saturating_add(rec.new_text.len() + style.heap_bytes());
        base_live.insert(key, (rec.new_text.as_str(), style));
    }
    for stack in [&edits.undo, &edits.redo] {
        let mut live = base_live.clone();
        let mut bytes = base_bytes;
        for entry in stack.iter().rev() {
            let StepRecord::Text(step) = &entry.step else {
                continue;
            };
            let before_style = TextStyleOverride {
                font: step.before_font.clone(),
                font_size_tenths: step.before_font_size_tenths,
                color_rgb: step.before_color_rgb,
            };
            let after_style = TextStyleOverride {
                font: step.after_font.clone(),
                font_size_tenths: step.after_font_size_tenths,
                color_rgb: step.after_color_rgb,
            };
            if !before_style.is_valid() || !after_style.is_valid() {
                return Err(bad("invalid style in text edit history"));
            }
            if (step.before.is_none() && !before_style.is_empty()) || (step.after.is_none() && !after_style.is_empty()) {
                return Err(bad("style present on empty text state in history"));
            }
            if step.before == step.after && before_style == after_style {
                return Err(bad("no-op text edit step in history"));
            }
            let key = (step.instance, step.block_id.as_str());
            if let Some(&prev_hash) = hashes.get(&key) {
                if prev_hash != step.original_hash.as_str() {
                    return Err(bad("text edit history anchor hash disagrees"));
                }
            } else {
                hashes.insert(key, step.original_hash.as_str());
            }
            if let Some(&prev_rect) = added_rects.get(&key) {
                if prev_rect != step.added_rect {
                    return Err(bad("text edit history added_rect disagrees"));
                }
            } else {
                added_rects.insert(key, step.added_rect);
            }
            if let Some(rect) = step.added_rect
                && (!recto_core::text_edit::is_added_block_id(&step.block_id)
                    || step.original_hash != "0000000000000000"
                    || rect[0] >= rect[2]
                    || rect[1] >= rect[3])
            {
                return Err(bad("invalid added text box step in history"));
            }
            let expected_before = step.before.as_deref().map(|t| (t, &before_style));
            let current = live.get(&key).map(|(t, s)| (*t, s));
            if current != expected_before {
                return Err(bad("text edit history disagrees with live state"));
            }
            if let Some((old_text, old_style)) = live.remove(&key) {
                bytes = bytes.saturating_sub(old_text.len() + old_style.heap_bytes());
            }
            if let Some(next) = step.after.as_deref() {
                bytes = bytes.saturating_add(next.len() + after_style.heap_bytes());
                live.insert(key, (next, after_style));
                if live.len() > crate::edit::text::MAX_TEXT_EDITS || bytes > crate::edit::text::MAX_TOTAL_TEXT_EDIT_BYTES {
                    return Err(bad("text edit history exceeds cap"));
                }
            }
        }
    }
    Ok(())
}

/// Everything `PageEdits` relies on, checked before any run is expanded, as a run of a few bytes can claim billions of pages.
pub fn validate_edits(edits: &EditsRecord) -> Result<(), RecordError> {
    let bad = RecordError::Damaged;
    let sources = edits.added.len();
    if sources > MAX_SOURCES || edits.undo.len() > MAX_JOURNAL_STEPS || edits.redo.len() > MAX_JOURNAL_STEPS {
        return Err(bad("too long a list"));
    }
    if !runs_fit(&edits.pages, edits.file_pages, &edits.added) {
        return Err(bad("a page out of range"));
    }
    let length = runs_slots(&edits.pages);
    if length == 0 && edits.file_pages > 0 {
        return Err(bad("a document with no pages"));
    }
    if length > MAX_PAGES as u64 || edits.file_pages as usize > MAX_PAGES {
        return Err(bad("too many pages"));
    }
    let (mut held_slots, mut held_bytes) = (0u64, 0u64);
    for entry in edits.undo.iter().chain(&edits.redo) {
        match &entry.step {
            StepRecord::Restore { runs, instances, .. } => {
                let slots = runs_slots(runs);
                held_slots = held_slots.saturating_add(slots);
                let slot_bytes = slots.saturating_mul(size_of::<crate::edit::PageSlot>() as u64);
                let inst_bytes = if instances.is_empty() {
                    0
                } else {
                    slots.saturating_mul(size_of::<crate::edit::instances::PageInstanceId>() as u64)
                };
                held_bytes = held_bytes
                    .saturating_add(size_of::<crate::edit::instances::RestoredSlots>() as u64)
                    .saturating_add(slot_bytes)
                    .saturating_add(inst_bytes);
            }
            StepRecord::Multi(step) => {
                let (slots, bytes) = crate::edit::multi::step_record_held_bytes(step);
                held_slots = held_slots.saturating_add(slots);
                held_bytes = held_bytes.saturating_add(bytes);
            }
            StepRecord::Text(step) => {
                held_bytes = held_bytes.saturating_add(crate::edit::text::step_record_held_bytes(step));
            }
            StepRecord::PageBox(step) => {
                held_bytes = held_bytes.saturating_add(
                    (size_of::<crate::edit::page_box::PageBoxEditRecord>() as u64)
                        .saturating_mul(step.items.len() as u64)
                        .saturating_add(32),
                );
            }
            _ => {}
        }
    }
    if held_slots > MAX_EXPANDED_SLOTS || held_bytes > MAX_EXPANDED_HISTORY_BYTES {
        return Err(bad("too much history"));
    }
    if !crate::edit::text::records_fit(&edits.text_edits, edits.file_pages, &edits.added) {
        return Err(bad("a text edit out of range"));
    }
    if !crate::edit::page_box::validate_box_records(
        &edits.box_edits,
        &edits.undo,
        &edits.redo,
        edits.file_pages,
        &edits.added,
        if edits.next_instance_id == 0 {
            MAX_INSTANCE_ID
        } else {
            edits.next_instance_id
        },
    ) {
        return Err(bad("a page-box edit out of range"));
    }
    if !MarkRecord::all_fit(&edits.marks, edits.file_pages, &edits.added) {
        return Err(bad("a highlight out of range"));
    }
    if edits.next_mark_id == u32::MAX {
        return Err(bad("highlight allocator out of range"));
    }
    let mut max_mark_next = 0u32;
    for mark in &edits.marks {
        max_mark_next = max_mark_next.max(mark.id.saturating_add(1));
    }
    for entry in edits.undo.iter().chain(&edits.redo) {
        if let StepRecord::Mark(step) = &entry.step {
            for mark in step.adds() {
                max_mark_next = max_mark_next.max(mark.id.saturating_add(1));
            }
        }
    }
    if edits.next_mark_id != 0 && edits.next_mark_id < max_mark_next {
        return Err(bad("highlight allocator behind existing marks"));
    }
    if !edits.hidden.iter().all(|key| key.is_sound() && key.page < edits.file_pages) {
        return Err(bad("a file's highlight out of range"));
    }
    steps_fit(&edits.undo, length, edits.file_pages, &edits.added)?;
    steps_fit(&edits.redo, length, edits.file_pages, &edits.added)?;
    validate_instances(edits, length)?;
    let mut managed_bytes = 0u64;
    for added in &edits.added {
        if !added_fits(added) {
            return Err(bad("an added file"));
        }
        if added.managed {
            managed_bytes = managed_bytes.saturating_add(added.file.map_or(0, |f| f.size));
        }
    }
    if managed_bytes > crate::edit::multi::MAX_MANAGED_SOURCE_BYTES {
        return Err(bad("managed sources too large"));
    }
    Ok(())
}

/// Whether an added file's a possible one: a path that fits, a length that does, and a kept/blank/managed one matching its invariants.
pub fn added_fits(added: &AddedRecord) -> bool {
    if !added.path.fits() || added.page_count as usize > MAX_PAGES {
        return false;
    }
    if let Some(size) = added.blank {
        return size.is_valid()
            && added.page_count == 1
            && !added.kept
            && !added.managed
            && !added.protected
            && added.holds.is_none()
            && added.file.is_none()
            && added.path == PathField::from_path(&size.virtual_path());
    }
    if added.managed {
        return !added.kept
            && added.holds.is_none()
            && added.file.is_some()
            && added
                .path
                .to_path()
                .is_some_and(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(is_managed_name));
    }
    !added.kept
        || added
            .path
            .to_path()
            .is_some_and(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(is_kept_name))
}
