//! **Logical in-place text edits, undo/redo, instance isolation, and v5 journaling** (Edit Mode M3).
//!
//! All text-edit state and operations live in this compartment (free functions taking `&mut PageEdits`) so
//! `PageEdits` stays within its method ratchet ceiling, idle tabs pay 8 bytes (`Option<Box<TextEdits>>`),
//! and duplicated/pasted copies stay strictly isolated via [`PageInstanceId`].

use super::instances::{self, MAX_INSTANCE_ID, PageInstanceId};
use super::{EditError, PageEdits, Step};
use crate::record::{AddedRecord, AuthorName, JournalOp};
use recto_core::text_edit::{MAX_EDIT_TEXT_BYTES, TextReplacement, TextStyleOverride, format_hash_hex, parse_hash_hex};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Maximum live staged text-block edits in one edited document.
pub const MAX_TEXT_EDITS: usize = 4_096;
/// Maximum cumulative UTF-8 bytes of live staged text edits in one edited document (8 MiB).
pub const MAX_TOTAL_TEXT_EDIT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum byte length of a deterministic block anchor ID (`blk-<16hex>` is 20 bytes).
pub const MAX_BLOCK_ID_BYTES: usize = 32;

/// One staged logical replacement (or added text box when `added_rect` is `Some`) on a specific logical page instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEntry {
    pub instance: PageInstanceId,
    pub source: u16,
    pub page: u32,
    pub block_id: String,
    pub original_hash: [u8; 8],
    pub new_text: String,
    pub style: TextStyleOverride,
    pub added_rect: Option<[i32; 4]>,
}

/// Boxed per-document text-edit store held as `Option<Box<TextEdits>>` on [`PageEdits`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TextEdits {
    /// Deterministic order by `(instance, block_id)` so serialization and Save plans are repeatable.
    entries: BTreeMap<(PageInstanceId, String), TextEntry>,
    total_bytes: usize,
}

impl TextEdits {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn get(&self, instance: PageInstanceId, block_id: &str) -> Option<&TextEntry> {
        self.entries.get(&(instance, block_id.to_owned()))
    }

    pub(super) fn set(&mut self, entry: TextEntry) {
        let key = (entry.instance, entry.block_id.clone());
        let added = entry.new_text.len() + entry.style.heap_bytes();
        if let Some(old) = self.entries.insert(key, entry) {
            self.total_bytes = self.total_bytes.saturating_sub(old.new_text.len() + old.style.heap_bytes());
        }
        self.total_bytes = self.total_bytes.saturating_add(added);
    }

    pub(super) fn remove(&mut self, instance: PageInstanceId, block_id: &str) -> Option<TextEntry> {
        let removed = self.entries.remove(&(instance, block_id.to_owned()))?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.new_text.len() + removed.style.heap_bytes());
        Some(removed)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &TextEntry> {
        self.entries.values()
    }

    pub(super) fn sources_mut(&mut self) -> impl Iterator<Item = &mut u16> {
        self.entries.values_mut().map(|e| &mut e.source)
    }
}

/// Reversible undo/redo step for one logical block edit, boxed inside `Step::Text` so `Entry` stays <= 32 bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TextStep {
    pub(super) instance: PageInstanceId,
    pub(super) source: u16,
    pub(super) page: u32,
    pub(super) block_id: String,
    pub(super) original_hash: [u8; 8],
    pub(super) before: Option<String>,
    pub(super) after: Option<String>,
    pub(super) before_style: TextStyleOverride,
    pub(super) after_style: TextStyleOverride,
    pub(super) added_rect: Option<[i32; 4]>,
}

impl TextStep {
    pub(super) fn held_bytes(&self) -> usize {
        size_of::<Self>()
            + self.block_id.len()
            + self.before.as_ref().map_or(0, String::len)
            + self.after.as_ref().map_or(0, String::len)
            + self.before_style.heap_bytes()
            + self.after_style.heap_bytes()
    }

    pub(super) fn uses_source(&self, source: u16) -> bool {
        source != 0 && self.source == source
    }

    pub(super) fn to_record(&self) -> TextStepRecord {
        TextStepRecord {
            instance: self.instance,
            source: self.source,
            page: self.page,
            block_id: self.block_id.clone(),
            original_hash: format_hash_hex(self.original_hash),
            before: self.before.clone(),
            after: self.after.clone(),
            before_font: self.before_style.font.clone(),
            before_font_size_tenths: self.before_style.font_size_tenths,
            before_color_rgb: self.before_style.color_rgb,
            after_font: self.after_style.font.clone(),
            after_font_size_tenths: self.after_style.font_size_tenths,
            after_color_rgb: self.after_style.color_rgb,
            added_rect: self.added_rect,
        }
    }

    pub(super) fn from_record(rec: &TextStepRecord) -> Self {
        Self {
            instance: rec.instance,
            source: rec.source,
            page: rec.page,
            block_id: rec.block_id.clone(),
            original_hash: parse_hash_hex(&rec.original_hash).unwrap_or([0; 8]),
            before: rec.before.clone(),
            after: rec.after.clone(),
            before_style: rec.before_style(),
            after_style: rec.after_style(),
            added_rect: rec.added_rect,
        }
    }
}

/// Serialized live text-edit entry stored in v5 checkpoints (`EditsRecord::text_edits`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEditRecord {
    pub instance: PageInstanceId,
    pub source: u16,
    pub page: u32,
    pub block_id: String,
    pub original_hash: String,
    pub new_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size_tenths: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_rgb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_rect: Option<[i32; 4]>,
}

impl TextEditRecord {
    #[must_use]
    pub fn style(&self) -> TextStyleOverride {
        TextStyleOverride {
            font: self.font.clone(),
            font_size_tenths: self.font_size_tenths,
            color_rgb: self.color_rgb,
        }
    }
}

/// Serialized reversible text-edit step stored in v5 checkpoints (`StepRecord::Text`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextStepRecord {
    pub instance: PageInstanceId,
    pub source: u16,
    pub page: u32,
    pub block_id: String,
    pub original_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_font_size_tenths: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_color_rgb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_font_size_tenths: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_color_rgb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_rect: Option<[i32; 4]>,
}

impl TextStepRecord {
    #[must_use]
    pub fn before_style(&self) -> TextStyleOverride {
        TextStyleOverride {
            font: self.before_font.clone(),
            font_size_tenths: self.before_font_size_tenths,
            color_rgb: self.before_color_rgb,
        }
    }

    #[must_use]
    pub fn after_style(&self) -> TextStyleOverride {
        TextStyleOverride {
            font: self.after_font.clone(),
            font_size_tenths: self.after_font_size_tenths,
            color_rgb: self.after_color_rgb,
        }
    }
}

/// Forward journal operation for a logical text replacement/deletion/clear (`JournalOp::Text`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextOp {
    Replace {
        position: u32,
        block_id: String,
        original_hash: String,
        new_text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_size_tenths: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color_rgb: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        added_rect: Option<[i32; 4]>,
        by: AuthorName,
    },
    /// Restores a block back to its original PDF text by removing its staged override.
    Clear {
        position: u32,
        block_id: String,
        original_hash: String,
        by: AuthorName,
    },
}

/// Stages a verified replacement (`Some(new_text)`, where `""` deletes the block) or restores the original PDF
/// text (`None`, clearing any staged override) on `position` (0-based active page index), recording an undoable
/// `Step::Text` and v5 journal op. Returns `Ok(false)` without mutating when the state would not change.
pub fn replace_block(edits: &mut PageEdits, position: u32, block_id: String, original_hash: [u8; 8], new_text: Option<String>) -> Result<bool, EditError> {
    replace_block_with_style(edits, position, block_id, original_hash, new_text, TextStyleOverride::default())
}

/// Styled variant of [`replace_block`] carrying optional font, size, and colour overrides.
pub fn replace_block_with_style(
    edits: &mut PageEdits,
    position: u32,
    block_id: String,
    original_hash: [u8; 8],
    new_text: Option<String>,
    style: TextStyleOverride,
) -> Result<bool, EditError> {
    replace_or_add_block(edits, position, block_id, original_hash, new_text, style, None)
}

/// Stages a new added text box (or updates/removes an existing added text box) on `position` (0-based),
/// recording an undoable `Step::Text` and journal op (Edit Mode M5).
pub fn add_or_update_text_box(
    edits: &mut PageEdits,
    position: u32,
    block_id: String,
    rect_tenths: [i32; 4],
    new_text: Option<String>,
    style: TextStyleOverride,
) -> Result<bool, EditError> {
    if !recto_core::text_edit::is_added_block_id(&block_id) {
        return Err(EditError::OutOfRange);
    }
    let w = i64::from(rect_tenths[2]) - i64::from(rect_tenths[0]);
    let h = i64::from(rect_tenths[3]) - i64::from(rect_tenths[1]);
    if w < 160 || h < 100 || !rect_tenths.iter().all(|v| (-144_000..=144_000).contains(v)) {
        return Err(EditError::OutOfRange);
    }
    replace_or_add_block(edits, position, block_id, [0; 8], new_text, style, Some(rect_tenths))
}

fn replace_or_add_block(
    edits: &mut PageEdits,
    position: u32,
    block_id: String,
    original_hash: [u8; 8],
    new_text: Option<String>,
    style: TextStyleOverride,
    added_rect: Option<[i32; 4]>,
) -> Result<bool, EditError> {
    let style = if new_text.is_some() { style } else { TextStyleOverride::default() };
    if block_id.is_empty() || block_id.len() > MAX_BLOCK_ID_BYTES || new_text.as_deref().is_some_and(|s| s.len() > MAX_EDIT_TEXT_BYTES) || !style.is_valid() {
        return Err(EditError::OutOfRange);
    }
    let pos = usize::try_from(position).map_err(|_| EditError::OutOfRange)?;
    let slot = *edits.slots.get(pos).ok_or(EditError::OutOfRange)?;
    // Pure non-mutating instance preview; `commit` checks caps and materializes `instances` atomically.
    let instance = instances::instance_at(edits, position).ok_or(EditError::OutOfRange)?;
    // Anchor-hash invariant matching `validate_text_history`: every live entry and surviving undo step for the
    // same `(instance, block_id)` must carry the identical `original_hash` so replay can never produce a
    // checkpoint that `validate_edits` rejects.
    if let Some(existing) = edits.text.as_deref().and_then(|t| t.get(instance, &block_id))
        && (existing.original_hash != original_hash || (added_rect.is_some() && existing.added_rect != added_rect))
    {
        return Err(EditError::OutOfRange);
    }
    if edits
        .history
        .undo
        .iter()
        .any(|entry| matches!(&entry.step, Step::Text(s) if s.instance == instance && s.block_id == block_id && s.original_hash != original_hash))
    {
        return Err(EditError::OutOfRange);
    }
    let existing = edits.text.as_deref().and_then(|t| t.get(instance, &block_id));
    let eff_added_rect = added_rect.or_else(|| existing.and_then(|e| e.added_rect));
    let before = existing.map(|e| e.new_text.clone());
    let before_style = existing.map(|e| e.style.clone()).unwrap_or_default();
    if before == new_text && before_style == style {
        return Ok(false);
    }
    // Enforce live entry count and total byte budgets before mutating.
    if let Some(ref next_text) = new_text {
        let existing_len = before.as_ref().map_or(0, String::len) + before_style.heap_bytes();
        let next_len = next_text.len() + style.heap_bytes();
        let current_count = edits.text.as_deref().map_or(0, |t| t.entries.len());
        let current_bytes = edits.text.as_deref().map_or(0, |t| t.total_bytes);
        if before.is_none() && current_count >= MAX_TEXT_EDITS {
            return Err(EditError::HistoryFull);
        }
        if current_bytes.saturating_sub(existing_len).saturating_add(next_len) > MAX_TOTAL_TEXT_EDIT_BYTES {
            return Err(EditError::HistoryFull);
        }
    }

    let step = TextStep {
        instance,
        source: slot.source,
        page: slot.page,
        block_id,
        original_hash,
        before,
        after: new_text,
        before_style,
        after_style: style,
        added_rect: eff_added_rect,
    };
    edits.commit(Step::Text(Box::new(step)), None)?;
    Ok(true)
}

/// Checks that applying `step` (e.g. during undo/redo) keeps live text edits within `MAX_TEXT_EDITS`
/// and `MAX_TOTAL_TEXT_EDIT_BYTES` so every live state remains checkpoint-valid.
pub(super) fn can_apply(edits: &PageEdits, step: &TextStep) -> bool {
    let Some(after) = step.after.as_ref() else {
        return true;
    };
    let existing = edits.text.as_deref().and_then(|t| t.get(step.instance, &step.block_id));
    let current_count = edits.text.as_deref().map_or(0, |t| t.entries.len());
    let current_bytes = edits.text.as_deref().map_or(0, |t| t.total_bytes);
    if existing.is_none() && current_count >= MAX_TEXT_EDITS {
        return false;
    }
    let existing_len = existing.map_or(0, |e| e.new_text.len() + e.style.heap_bytes());
    let after_len = after.len() + step.after_style.heap_bytes();
    current_bytes.saturating_sub(existing_len).saturating_add(after_len) <= MAX_TOTAL_TEXT_EDIT_BYTES
}

/// Builds the forward v5 [`JournalOp`] for a newly committed [`TextStep`].
pub(super) fn journal_op(edits: &PageEdits, step: &TextStep, by: AuthorName) -> Option<JournalOp> {
    let position = instances::position_of(edits, step.instance)?;
    let original_hash = format_hash_hex(step.original_hash);
    match &step.after {
        Some(new_text) => Some(JournalOp::Text(TextOp::Replace {
            position,
            block_id: step.block_id.clone(),
            original_hash,
            new_text: new_text.clone(),
            font: step.after_style.font.clone(),
            font_size_tenths: step.after_style.font_size_tenths,
            color_rgb: step.after_style.color_rgb,
            added_rect: step.added_rect,
            by,
        })),
        None => Some(JournalOp::Text(TextOp::Clear {
            position,
            block_id: step.block_id.clone(),
            original_hash,
            by,
        })),
    }
}

/// Mixes active staged text edits into `hash` so `order_mark` changes whenever visible page text or style changes.
pub(super) fn hash_active(edits: &PageEdits, hash: &mut crc32fast::Hasher) {
    let Some(store) = edits.text.as_deref() else {
        return;
    };
    let Some(insts) = instances::slot_ids(edits) else {
        return;
    };
    for (pos, &inst) in insts.iter().enumerate() {
        for ((k, _), entry) in store.entries.range((inst, String::new())..) {
            if *k != inst {
                break;
            }
            hash.update(&(pos as u32).to_le_bytes());
            hash.update(entry.block_id.as_bytes());
            hash.update(&entry.original_hash);
            hash.update(&(entry.new_text.len() as u64).to_le_bytes());
            hash.update(entry.new_text.as_bytes());
            if let Some(ref font) = entry.style.font {
                hash.update(&[1]);
                hash.update(&(font.len() as u32).to_le_bytes());
                hash.update(font.as_bytes());
            } else {
                hash.update(&[0]);
            }
            hash.update(&entry.style.font_size_tenths.unwrap_or(0).to_le_bytes());
            hash.update(&entry.style.color_rgb.unwrap_or(u32::MAX).to_le_bytes());
            if let Some(r) = entry.added_rect {
                hash.update(&[1]);
                for v in r {
                    hash.update(&v.to_le_bytes());
                }
            } else {
                hash.update(&[0]);
            }
        }
    }
}

/// Applies a [`TextStep`] in-place on `edits` and returns its exact inverse (swapping `before` and `after`).
pub(super) fn apply(edits: &mut PageEdits, step: TextStep) -> TextStep {
    match &step.after {
        Some(new_text) => {
            let store = edits.text.get_or_insert_with(|| Box::new(TextEdits::default()));
            store.set(TextEntry {
                instance: step.instance,
                source: step.source,
                page: step.page,
                block_id: step.block_id.clone(),
                original_hash: step.original_hash,
                new_text: new_text.clone(),
                style: step.after_style.clone(),
                added_rect: step.added_rect,
            });
        }
        None => {
            if let Some(store) = edits.text.as_deref_mut() {
                store.remove(step.instance, &step.block_id);
                if store.is_empty() {
                    edits.text = None;
                }
            }
        }
    }
    TextStep {
        instance: step.instance,
        source: step.source,
        page: step.page,
        block_id: step.block_id,
        original_hash: step.original_hash,
        before: step.after,
        after: step.before,
        before_style: step.after_style,
        after_style: step.before_style,
        added_rect: step.added_rect,
    }
}

/// Replays one forward [`TextOp`] from a v5 journal through the same checked path as live calls.
pub(super) fn apply_op(edits: &mut PageEdits, op: &TextOp) -> bool {
    match op {
        TextOp::Replace {
            position,
            block_id,
            original_hash,
            new_text,
            font,
            font_size_tenths,
            color_rgb,
            added_rect,
            by,
        } => {
            let Some(hash) = parse_hash_hex(original_hash) else {
                return false;
            };
            let style = TextStyleOverride {
                font: font.clone(),
                font_size_tenths: *font_size_tenths,
                color_rgb: *color_rgb,
            };
            edits.acting = (*by).into();
            edits.may_push_owner = true;
            // SF2 + S1: Validate added_rect consistency and reject forged no-op ops.
            if !added_rect_matches_id_and_hash(*added_rect, block_id, hash) {
                return false;
            }
            if let Some(rect) = *added_rect {
                add_or_update_text_box(edits, *position, block_id.clone(), rect, Some(new_text.clone()), style) == Ok(true)
            } else {
                replace_block_with_style(edits, *position, block_id.clone(), hash, Some(new_text.clone()), style) == Ok(true)
            }
        }
        TextOp::Clear {
            position,
            block_id,
            original_hash,
            by,
        } => {
            let Some(hash) = parse_hash_hex(original_hash) else {
                return false;
            };
            edits.acting = (*by).into();
            edits.may_push_owner = true;
            // SF2: Reject forged no-op Clear ops (live edits never journal clearing an absent edit).
            replace_block(edits, *position, block_id.clone(), hash, None) == Ok(true)
        }
    }
}

/// Whether `edits` holds any staged text replacement on a currently active page slot.
#[must_use]
pub fn has_any_on_active_slots(edits: &PageEdits) -> bool {
    let Some(store) = edits.text.as_deref() else {
        return false;
    };
    if store.is_empty() {
        return false;
    }
    let Some(insts) = instances::slot_ids(edits) else {
        return false;
    };
    insts
        .iter()
        .any(|&id| store.entries.range((id, String::new())..).next().is_some_and(|((k, _), _)| *k == id))
}

/// Whether `edits` holds any staged text edits at all (active or on deleted recoverable pages).
#[must_use]
pub fn has_any(edits: &PageEdits) -> bool {
    edits.text.as_deref().is_some_and(|t| !t.is_empty())
}

/// Whether `edits` holds any live text edits or any `Step::Text` in undo/redo history (used to keep
/// password-protected document text strictly in memory and never serialized to plaintext journals on disk).
#[must_use]
pub fn has_any_or_history(edits: &PageEdits) -> bool {
    has_any(edits) || edits.history.undo.iter().chain(&edits.history.redo).any(|e| matches!(e.step, Step::Text(_)))
}

/// Builds a valid [`crate::record::EditsRecord`] preserving all non-text page edits, history, instances, and marks
/// while omitting all staged text edits and `Step::Text` history entries so password-protected document text is
/// never written to plaintext journals or checkpoints on disk.
pub(crate) fn redacted_record(edits: &PageEdits) -> crate::record::EditsRecord {
    let mut rec = edits.to_record();
    rec.text_edits.clear();
    rec.undo.retain(|entry| !matches!(entry.step, crate::record::StepRecord::Text(_)));
    rec.redo.retain(|entry| !matches!(entry.step, crate::record::StepRecord::Text(_)));
    rec
}

/// Returns all staged `(block_id, new_text)` overrides on active page `position` (0-based) in O(log E + K).
#[must_use]
pub fn staged_for_position(edits: &PageEdits, position: u32) -> Vec<(String, String)> {
    staged_for_position_styled(edits, position)
        .into_iter()
        .map(|(id, text, _)| (id, text))
        .collect()
}

/// Returns all staged [`TextReplacement`] entries on active page `position` (0-based), including M5 added text boxes.
#[must_use]
pub fn staged_replacements_for_position(edits: &PageEdits, position: u32) -> Vec<TextReplacement> {
    let Some(store) = edits.text.as_deref() else {
        return Vec::new();
    };
    let Some(inst) = instances::slot_ids(edits).and_then(|s| s.get(position as usize).copied()) else {
        return Vec::new();
    };
    store
        .entries
        .range((inst, String::new())..)
        .take_while(|((k, _), _)| *k == inst)
        .map(|(_, e)| TextReplacement {
            block_id: e.block_id.clone(),
            original_hash: e.original_hash,
            new_text: e.new_text.clone(),
            style: e.style.clone(),
            added_rect: e.added_rect,
        })
        .collect()
}

/// Returns all staged `(block_id, new_text, style)` overrides on active page `position` (0-based) in O(log E + K).
#[must_use]
pub fn staged_for_position_styled(edits: &PageEdits, position: u32) -> Vec<(String, String, TextStyleOverride)> {
    let Some(store) = edits.text.as_deref() else {
        return Vec::new();
    };
    let Some(inst) = instances::slot_ids(edits).and_then(|s| s.get(position as usize).copied()) else {
        return Vec::new();
    };
    store
        .entries
        .range((inst, String::new())..)
        .take_while(|((k, _), _)| *k == inst)
        .map(|(_, e)| (e.block_id.clone(), e.new_text.clone(), e.style.clone()))
        .collect()
}

/// Extracts all staged [`TextReplacement`]s grouped by active output page position (0-based) in O(S log E + E).
#[must_use]
pub fn for_save(edits: &PageEdits) -> Vec<(u32, Vec<TextReplacement>)> {
    let Some(store) = edits.text.as_deref() else {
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
        let repls: Vec<TextReplacement> = store
            .entries
            .range((inst, String::new())..)
            .take_while(|((k, _), _)| *k == inst)
            .map(|(_, e)| TextReplacement {
                block_id: e.block_id.clone(),
                original_hash: e.original_hash,
                new_text: e.new_text.clone(),
                style: e.style.clone(),
                added_rect: e.added_rect,
            })
            .collect();
        if !repls.is_empty() {
            out.push((pos as u32, repls));
        }
    }
    out
}

/// Extracts staged [`TextReplacement`]s for an arbitrary subset of selected active positions in O(K log E + M).
#[must_use]
pub fn for_selected_positions(edits: &PageEdits, selected_positions: &[u32]) -> Vec<(u32, Vec<TextReplacement>)> {
    let Some(store) = edits.text.as_deref() else {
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
        let repls: Vec<TextReplacement> = store
            .entries
            .range((inst, String::new())..)
            .take_while(|((k, _), _)| *k == inst)
            .map(|(_, e)| TextReplacement {
                block_id: e.block_id.clone(),
                original_hash: e.original_hash,
                new_text: e.new_text.clone(),
                style: e.style.clone(),
                added_rect: e.added_rect,
            })
            .collect();
        if !repls.is_empty() {
            out.push((out_pos as u32, repls));
        }
    }
    out
}

/// Drops staged text edits belonging to page instances no longer reachable in active slots or undo/redo restores.
pub(super) fn prune_unreachable(edits: &mut PageEdits, reachable: &HashSet<PageInstanceId>) {
    let Some(store) = edits.text.as_deref_mut() else {
        return;
    };
    let before = store.entries.len();
    store.entries.retain(|(inst, _), _| reachable.contains(inst));
    if store.entries.len() != before {
        store.total_bytes = store.entries.values().map(|e| e.new_text.len() + e.style.heap_bytes()).sum();
        if store.is_empty() {
            edits.text = None;
        }
    }
}

/// Whether saving `edits` will drop any `Author::Owner` text step because an active page carrying staged text
/// edits has its content stream rewritten (B6: feeds the shared `Stake::SaveDropsTextSteps` owner-protection gate).
#[must_use]
pub fn drops_owner_steps(edits: &PageEdits) -> bool {
    let rewritten = active_edited_instances(edits);
    if rewritten.is_empty() {
        return false;
    }
    edits
        .history
        .undo
        .iter()
        .chain(&edits.history.redo)
        .any(|entry| entry.by == super::Author::Owner && matches!(&entry.step, Step::Text(step) if rewritten.contains(&step.instance)))
}

fn active_edited_instances(edits: &PageEdits) -> HashSet<PageInstanceId> {
    let mut out = HashSet::new();
    let Some(store) = edits.text.as_deref() else {
        return out;
    };
    let Some(insts) = instances::slot_ids(edits) else {
        return out;
    };
    for &inst in insts {
        if store.entries.range((inst, String::new())..).next().is_some_and(|((k, _), _)| *k == inst) {
            out.insert(inst);
        }
    }
    out
}

/// Called after a Save lands on disk (B6):
/// - Active pages that had staged text edits baked into the saved PDF clear their live entries and roll off only
///   the history steps targeting those rewritten instances.
/// - Untouched active pages (e.g. an Append save with an undone `Step::Text` in `redo`!) keep their text history
///   intact, remapping `(source, page)` to `(0, saved_position)`.
/// - Deleted recoverable pages keep their staged text edits & history remapped onto `kept` (`own_pages_at`),
///   dropping only if no kept copy preserved that page.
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

    if let Some(store) = edits.text.as_deref_mut() {
        let mut keep = BTreeMap::new();
        let mut total_bytes = 0usize;
        for (key, mut entry) in std::mem::take(&mut store.entries) {
            if rewritten.contains(&entry.instance) {
                continue;
            }
            if let Some(&new_pos) = active_pos.get(&entry.instance) {
                entry.source = 0;
                entry.page = new_pos;
                total_bytes = total_bytes.saturating_add(entry.new_text.len() + entry.style.heap_bytes());
                keep.insert(key, entry);
            } else if let Some((new_src, new_page)) = remap_deleted(entry.source, entry.page) {
                entry.source = new_src;
                entry.page = new_page;
                total_bytes = total_bytes.saturating_add(entry.new_text.len() + entry.style.heap_bytes());
                keep.insert(key, entry);
            }
        }
        store.entries = keep;
        store.total_bytes = total_bytes;
        if store.is_empty() {
            edits.text = None;
        }
    }

    // B6: Drop ONLY the uncarryable `Step::Text` entries (targeting rewritten active instances or deleted pages
    // without a kept copy) via `retain_mut` — NEVER discard unrelated rotations, highlights, moves, or restores!
    let mut rolled_off = 0usize;
    for list in [&mut edits.history.undo, &mut edits.history.redo] {
        list.retain_mut(|entry| match &mut entry.step {
            Step::Text(step) => {
                if rewritten.contains(&step.instance) {
                    rolled_off += 1;
                    false
                } else if let Some(&new_pos) = active_pos.get(&step.instance) {
                    step.source = 0;
                    step.page = new_pos;
                    true
                } else if let Some((new_src, new_page)) = remap_deleted(step.source, step.page) {
                    step.source = new_src;
                    step.page = new_page;
                    true
                } else {
                    rolled_off += 1;
                    false
                }
            }
            _ => true,
        });
    }
    if rolled_off > 0 {
        edits.history.bytes = edits.history.undo.iter().chain(&edits.history.redo).map(|e| e.step.held_bytes()).sum();
        instances::prune_unreachable_marks(edits);
    }
    rolled_off
}

/// Redacts all raw document/replacement text from an [`crate::record::EditsRecord`] before it is emitted into
/// diagnostics or `qa state` (B7 / `docs/design/edit-mode.md` §3.3), preserving structural metadata and byte counts.
pub fn redact_record(record: &mut crate::record::EditsRecord) {
    for rec in &mut record.text_edits {
        rec.new_text = format!("<{} bytes>", rec.new_text.len());
    }
    for entry in record.undo.iter_mut().chain(&mut record.redo) {
        if let crate::record::StepRecord::Text(step) = &mut entry.step {
            step.before = step.before.as_ref().map(|s| format!("<{} bytes>", s.len()));
            step.after = step.after.as_ref().map(|s| format!("<{} bytes>", s.len()));
        }
    }
}

/// Serializes live staged text edits for v5 checkpointing (`EditsRecord::text_edits`).
pub(super) fn to_records(edits: &PageEdits) -> Vec<TextEditRecord> {
    let Some(store) = edits.text.as_deref() else {
        return Vec::new();
    };
    store
        .iter()
        .map(|e| TextEditRecord {
            instance: e.instance,
            source: e.source,
            page: e.page,
            block_id: e.block_id.clone(),
            original_hash: format_hash_hex(e.original_hash),
            new_text: e.new_text.clone(),
            font: e.style.font.clone(),
            font_size_tenths: e.style.font_size_tenths,
            color_rgb: e.style.color_rgb,
            added_rect: e.added_rect,
        })
        .collect()
}

/// Rebuilds [`TextEdits`] from validated v5 checkpoint records.
pub(super) fn from_records(records: &[TextEditRecord]) -> Option<Box<TextEdits>> {
    if records.is_empty() {
        return None;
    }
    let mut store = TextEdits::default();
    for rec in records {
        store.set(TextEntry {
            instance: rec.instance,
            source: rec.source,
            page: rec.page,
            block_id: rec.block_id.clone(),
            original_hash: parse_hash_hex(&rec.original_hash).unwrap_or([0; 8]),
            new_text: rec.new_text.clone(),
            style: rec.style(),
            added_rect: rec.added_rect,
        });
    }
    Some(Box::new(store))
}

/// Exact heap byte accounting for a serialized [`TextStepRecord`] matching `TextStep::held_bytes()`.
pub(crate) fn step_record_held_bytes(rec: &TextStepRecord) -> u64 {
    (size_of::<TextStep>()
        + rec.block_id.len()
        + rec.before.as_ref().map_or(0, String::len)
        + rec.after.as_ref().map_or(0, String::len)
        + rec.before_font.as_ref().map_or(0, String::len)
        + rec.after_font.as_ref().map_or(0, String::len)) as u64
}

/// Whether `edits` holds any staged or historical M5 added text box (`added_rect.is_some()`), requiring v6 (S1).
#[must_use]
pub fn has_any_added_box_or_history(edits: &PageEdits) -> bool {
    edits.text.as_deref().is_some_and(|t| t.entries.values().any(|e| e.added_rect.is_some()))
        || edits
            .history
            .undo
            .iter()
            .chain(&edits.history.redo)
            .any(|e| matches!(&e.step, Step::Text(step) if step.added_rect.is_some()))
}

/// Validates added-box invariants: `added_rect` must be `Some` iff `block_id` is an `add-` ID,
/// `original_hash == 0`, and `[x0, y0, x1, y1]` (in tenths of pt) has valid finite non-degenerate dimensions (S1).
fn added_rect_matches_id_and_hash(added_rect: Option<[i32; 4]>, block_id: &str, original_hash: [u8; 8]) -> bool {
    let is_added = recto_core::text_edit::is_added_block_id(block_id);
    match (added_rect, is_added) {
        (None, false) => true,
        (Some(r), true) => {
            const MAX_TENTHS: i32 = 1_440_000;
            original_hash == [0u8; 8]
                && r.iter().all(|&v| (-MAX_TENTHS..=MAX_TENTHS).contains(&v))
                && r[2].saturating_sub(r[0]) >= 10
                && r[3].saturating_sub(r[1]) >= 10
        }
        _ => false,
    }
}

/// Validates a [`TextStepRecord`] against file/added page bounds and byte limits.
pub(crate) fn step_record_fits(rec: &TextStepRecord, file_pages: u32, added: &[AddedRecord]) -> bool {
    let page_ok = if rec.source == 0 {
        rec.page < file_pages
    } else {
        added.get(usize::from(rec.source) - 1).is_some_and(|a| rec.page < a.page_count)
    };
    let Some(hash) = parse_hash_hex(&rec.original_hash) else {
        return false;
    };
    page_ok
        && rec.instance.get() <= MAX_INSTANCE_ID
        && !rec.block_id.is_empty()
        && rec.block_id.len() <= MAX_BLOCK_ID_BYTES
        && added_rect_matches_id_and_hash(rec.added_rect, &rec.block_id, hash)
        && rec.before.as_deref().is_none_or(|s| s.len() <= MAX_EDIT_TEXT_BYTES)
        && rec.after.as_deref().is_none_or(|s| s.len() <= MAX_EDIT_TEXT_BYTES)
        && rec.before_style().is_valid()
        && rec.after_style().is_valid()
        && (rec.before.is_some() || rec.before_style().is_empty())
        && (rec.after.is_some() || rec.after_style().is_empty())
}

/// Validates all live [`TextEditRecord`]s on an untrusted v5/v6 checkpoint (bounds, uniqueness, total bytes, added-box invariants).
pub(crate) fn records_fit(records: &[TextEditRecord], file_pages: u32, added: &[AddedRecord]) -> bool {
    if records.len() > MAX_TEXT_EDITS {
        return false;
    }
    let mut seen: HashSet<(PageInstanceId, &str)> = HashSet::with_capacity(records.len());
    let mut total_bytes = 0usize;
    for rec in records {
        let page_ok = if rec.source == 0 {
            rec.page < file_pages
        } else {
            added.get(usize::from(rec.source) - 1).is_some_and(|a| rec.page < a.page_count)
        };
        let Some(hash) = parse_hash_hex(&rec.original_hash) else {
            return false;
        };
        let style = rec.style();
        if !page_ok
            || rec.instance.get() > MAX_INSTANCE_ID
            || rec.block_id.is_empty()
            || rec.block_id.len() > MAX_BLOCK_ID_BYTES
            || !added_rect_matches_id_and_hash(rec.added_rect, &rec.block_id, hash)
            || rec.new_text.len() > MAX_EDIT_TEXT_BYTES
            || !style.is_valid()
            || !seen.insert((rec.instance, rec.block_id.as_str()))
        {
            return false;
        }
        total_bytes = total_bytes.saturating_add(rec.new_text.len() + style.heap_bytes());
        if total_bytes > MAX_TOTAL_TEXT_EDIT_BYTES {
            return false;
        }
    }
    true
}

/// Undo/Redo dynamic menu title for a [`TextStep`].
pub(super) fn action_label(step: &TextStep, is_undo: bool) -> &'static str {
    let deleting = if is_undo {
        step.before.as_deref() == Some("")
    } else {
        step.after.as_deref() == Some("")
    };
    match (is_undo, deleting) {
        (true, true) => "Undo Delete Text",
        (false, true) => "Redo Delete Text",
        (true, false) => "Undo Edit Text",
        (false, false) => "Redo Edit Text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Author, multi};
    use crate::record::{
        JournalHeader, MULTI_EDIT_JOURNAL_VERSION, PathField, RecordError, TEXT_EDIT_JOURNAL_VERSION, journal_start, parse_journal, validate_edits,
    };
    use std::path::Path;

    const H1: [u8; 8] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
    const H2: [u8; 8] = [0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10];

    /// Failure: staged text edits do not mark the document dirty/rewriting, break Undo/Redo labels, or fail to return to clean state on full undo or clear-to-original.
    #[test]
    fn text_edit_undo_redo_and_labels() {
        let mut edits = PageEdits::new(2);
        assert!(!edits.is_edited());
        assert!(!edits.rewrites());
        let mark_clean = edits.order_mark();

        // Clearing when nothing is staged is a no-op (SF7).
        assert_eq!(replace_block(&mut edits, 0, "blk-0001".into(), H1, None), Ok(false));
        assert!(!edits.is_edited());

        assert_eq!(replace_block(&mut edits, 0, "blk-0001".into(), H1, Some("Updated".into())), Ok(true));
        assert!(edits.is_edited());
        assert!(edits.rewrites());
        assert_ne!(edits.order_mark(), mark_clean);
        assert_eq!(multi::undo_redo_labels(&edits).0, "Undo Edit Text");
        assert_eq!(staged_for_position(&edits, 0), vec![("blk-0001".into(), "Updated".into())]);
        // Re-staging identical text is a no-op.
        assert_eq!(replace_block(&mut edits, 0, "blk-0001".into(), H1, Some("Updated".into())), Ok(false));

        // Delete text -> Undo label reflects Edit vs Delete accurately.
        assert_eq!(replace_block(&mut edits, 0, "blk-0001".into(), H1, Some(String::new())), Ok(true));
        assert_eq!(staged_for_position(&edits, 0), vec![("blk-0001".into(), String::new())]);

        assert!(edits.undo());
        assert_eq!(staged_for_position(&edits, 0), vec![("blk-0001".into(), "Updated".into())]);
        assert_eq!(multi::undo_redo_labels(&edits).1, "Redo Delete Text");

        // Returning to original text (`None`) clears the staged override and returns `is_edited()` to false (SF7).
        assert_eq!(replace_block(&mut edits, 0, "blk-0001".into(), H1, None), Ok(true));
        assert!(staged_for_position(&edits, 0).is_empty());
        assert!(!edits.is_edited());
        assert!(!edits.rewrites());

        assert!(edits.undo());
        assert_eq!(staged_for_position(&edits, 0), vec![("blk-0001".into(), "Updated".into())]);
        assert!(edits.undo());
        assert!(staged_for_position(&edits, 0).is_empty());
        assert!(!edits.is_edited());
        assert_eq!(edits.order_mark(), 0);
        assert_eq!(multi::undo_redo_labels(&edits).1, "Redo Edit Text");

        assert!(edits.redo());
        assert_eq!(staged_for_position(&edits, 0), vec![("blk-0001".into(), "Updated".into())]);
    }

    /// Failure: editing text on one copy of an inserted PDF bleeds onto the second copy sharing the same `(source, page)` origin.
    #[test]
    fn text_edits_stay_isolated_across_identical_page_copies() {
        let mut edits = PageEdits::new(1);
        edits.insert_pdf_noting(1, Path::new("/d/dup.pdf"), 1, None, false).unwrap();
        edits.insert_pdf_noting(2, Path::new("/d/dup.pdf"), 1, None, false).unwrap();

        replace_block(&mut edits, 1, "blk-header".into(), H1, Some("Copy One".into())).unwrap();
        assert_eq!(staged_for_position(&edits, 1), vec![("blk-header".into(), "Copy One".into())]);
        assert!(staged_for_position(&edits, 2).is_empty(), "second copy must remain untouched");

        // Swap the two copies; the edit follows its logical instance, not its slot index.
        edits.move_pages(1, 1, 2).unwrap();
        assert!(staged_for_position(&edits, 1).is_empty());
        assert_eq!(staged_for_position(&edits, 2), vec![("blk-header".into(), "Copy One".into())]);

        let save_plan = for_save(&edits);
        assert_eq!(save_plan.len(), 1);
        assert_eq!(save_plan[0].0, 2);
        assert_eq!(save_plan[0].1[0].new_text, "Copy One");

        // Selected subset extraction for Copy/Duplicate re-indexes output positions to 0..selected.len().
        let sel = for_selected_positions(&edits, &[0, 2]);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].0, 1);
        assert_eq!(sel[0].1[0].new_text, "Copy One");
    }

    /// Failure: v5 text-edit journals fail round-trip replay/checkpointing or are misread by v4 readers instead of returning `RecordError::Newer(5)`.
    #[test]
    fn v5_journal_round_trip_and_v4_downgrade_refusal() {
        let mut edits = PageEdits::new(2);
        edits.journal_from_now();
        replace_block(&mut edits, 0, "blk-a".into(), H1, Some("First".into())).unwrap();
        replace_block(&mut edits, 1, "blk-b".into(), H2, Some("Second".into())).unwrap();
        replace_block(&mut edits, 1, "blk-b".into(), H2, None).unwrap();

        assert_eq!(instances::journal_version_for_edits(&edits), TEXT_EDIT_JOURNAL_VERSION);
        let ops = edits.journal_waiting().unwrap().1.to_vec();
        assert_eq!(instances::journal_version_for_ops(&ops), TEXT_EDIT_JOURNAL_VERSION);
        let rec = edits.to_record();
        assert_eq!(instances::journal_version_for_record(&rec), TEXT_EDIT_JOURNAL_VERSION);
        validate_edits(&rec).expect("v5 checkpoint validates");

        // Replay forward ops into a fresh list and verify exact checkpoint equality.
        let (replayed, applied) = PageEdits::replay(2, None, &ops).unwrap();
        assert_eq!(applied, ops.len());
        assert_eq!(replayed.to_record(), rec);

        // Downgrade safety: a v4 reader refuses the v5 journal with RecordError::Newer(5).
        let header = JournalHeader {
            format: "recto-journal".to_string(),
            version: TEXT_EDIT_JOURNAL_VERSION,
            tab: 1,
            path: PathField::Text("/d/a.pdf".into()),
            file: None,
            file_pages: 2,
            base_seq: 0,
            saving: None,
            keeping: None,
        };
        let bytes = journal_start(&header, Some(&rec));
        assert_eq!(
            parse_journal(&bytes, MULTI_EDIT_JOURNAL_VERSION),
            Err(RecordError::Newer(TEXT_EDIT_JOURNAL_VERSION))
        );
        let parsed = parse_journal(&bytes, TEXT_EDIT_JOURNAL_VERSION).unwrap();
        assert_eq!(parsed.header.version, TEXT_EDIT_JOURNAL_VERSION);
        let loaded = PageEdits::from_record(parsed.base.as_ref().unwrap()).unwrap();
        assert_eq!(loaded.to_record(), rec);

        // Redaction strips all raw text payloads for diagnostics (B7).
        let mut redacted = rec.clone();
        redact_record(&mut redacted);
        let json_str = serde_json::to_string(&redacted).unwrap();
        assert!(
            !json_str.contains("First") && !json_str.contains("Second"),
            "redacted record leaked text: {json_str}"
        );
    }

    /// Failure (Astra M3 B6): Append save drops an owner's undone text step in `redo`, or saving with a kept copy
    /// loses a deleted page's staged text edit, or saving active rewritten text fails to flag `drops_owner_steps`.
    #[test]
    fn save_preserves_undone_and_deleted_text_history_and_protects_owner_steps() {
        // 1. Append save (rotate + undone text edit in redo): nothing rewritten, so redo text step MUST survive!
        let mut append_edits = PageEdits::new(2);
        append_edits.rotate(0, 1, 1).unwrap();
        replace_block(&mut append_edits, 0, "blk-p1".into(), H1, Some("Undone Owner Text".into())).unwrap();
        assert!(append_edits.undo());
        assert!(!drops_owner_steps(&append_edits), "append save drops zero owner steps");
        let rebased = append_edits.rebase_on_saved(2, None, None).unwrap();
        assert_eq!(rebased.rolled_off, 0, "undone text step must survive append save");
        assert!(append_edits.can_redo(), "owner's undone text edit must remain redoable after append save");
        assert!(append_edits.redo());
        assert_eq!(staged_for_position(&append_edits, 0), vec![("blk-p1".into(), "Undone Owner Text".into())]);

        // 2. Deleted page with staged text edit + kept copy on save: restoring deleted page preserves its text edit!
        let mut del_edits = PageEdits::new(2);
        replace_block(&mut del_edits, 1, "blk-p2".into(), H1, Some("Edited p2".into())).unwrap();
        del_edits.delete(1, 1).unwrap();
        let kept = crate::edit::AddedSource {
            path: std::path::PathBuf::from("/tmp/kept-1.keptpages").into_boxed_path(),
            page_count: 1,
            stamp: None,
            kept: true,
            protected: false,
            holds: Some(vec![1].into_boxed_slice()),
            blank: None,
            managed: false,
        };
        let rebased_del = del_edits.rebase_on_saved(1, Some(kept), None).unwrap();
        assert_eq!(rebased_del.rolled_off, 0, "deleted page text edit remaps onto kept copy");
        assert!(del_edits.undo(), "undoing delete restores page 2 from kept copy");
        assert_eq!(staged_for_position(&del_edits, 1), vec![("blk-p2".into(), "Edited p2".into())]);

        // 3. Drop history prunes unreachable deleted-page text edits.
        del_edits.delete(1, 1).unwrap();
        let _ = del_edits.drop_history();
        assert!(!has_any(&del_edits), "unreachable deleted page text edit must be pruned");

        // 4. Rewriting active staged text flags `drops_owner_steps` when owner steps will roll off.
        let mut edits2 = PageEdits::new(2);
        replace_block(&mut edits2, 0, "blk-p1".into(), H1, Some("Saved text".into())).unwrap();
        assert!(drops_owner_steps(&edits2), "active owner text step rolled off on rewrite save must be flagged");
        let rebased2 = edits2.rebase_on_saved(2, None, None).unwrap();
        assert_eq!(rebased2.rolled_off, 1);
        assert!(!has_any(&edits2));
    }

    /// Failure (Astra M3 SF2): untrusted v5 checkpoints with mismatched instance origins, unreachable instances,
    /// forged undo transitions, missing slot_instances, or oversized text pass validation.
    #[test]
    fn validate_edits_refuses_forged_v5_text_records() {
        let mut edits = PageEdits::new(2);
        replace_block(&mut edits, 0, "blk-01".into(), H1, Some("Hello".into())).unwrap();
        let good = edits.to_record();
        assert!(validate_edits(&good).is_ok());

        // 1. Missing slot_instances when text_edits present.
        let mut missing_inst = good.clone();
        missing_inst.slot_instances.clear();
        missing_inst.next_instance_id = 0;
        assert!(validate_edits(&missing_inst).is_err());

        // 2. Instance disagrees with (source, page) origin (instance 1 is page 0, claim page 1).
        let mut bad_origin = good.clone();
        bad_origin.text_edits[0].page = 1;
        assert!(validate_edits(&bad_origin).is_err());

        // 3. Unreachable/unknown instance ID (instance 99 does not exist in active slots or restores).
        let mut unknown_inst = good.clone();
        unknown_inst.text_edits[0].instance = PageInstanceId::new(99).unwrap();
        unknown_inst.next_instance_id = 100;
        assert!(validate_edits(&unknown_inst).is_err());

        // 4. Forged undo step whose `before` does not match live `text_edits` (SF2).
        let mut bad_transition = good.clone();
        if let crate::record::StepRecord::Text(ref mut step) = bad_transition.undo[0].step {
            step.before = Some("Forged Different Value".into());
        }
        assert!(validate_edits(&bad_transition).is_err());

        // 5. Oversized new_text (> MAX_EDIT_TEXT_BYTES).
        let mut too_big = good.clone();
        too_big.text_edits[0].new_text = "x".repeat(MAX_EDIT_TEXT_BYTES + 1);
        assert!(validate_edits(&too_big).is_err());

        // 6. Invalid original_hash hex.
        let mut bad_hash = good.clone();
        bad_hash.text_edits[0].original_hash = "not-hex".into();
        assert!(validate_edits(&bad_hash).is_err());

        // 7. External rebase refuses while staged text edits exist.
        assert!(crate::edit::rebase::rebase(&edits, &[], 2, &[]).onto.is_none());

        // 8. Owner text edit marks holds_owner_edits.
        let mut owner_edits = PageEdits::new(2);
        {
            let mut acting = owner_edits.acting(Author::Owner, false);
            replace_block(&mut acting, 0, "blk-o".into(), H1, Some("Owner".into())).unwrap();
        }
        assert!(owner_edits.holds_owner_edits());

        // 9. SF2: Mismatched anchor hash between live text_edits and undo step is rejected.
        let mut bad_step_hash = good.clone();
        if let crate::record::StepRecord::Text(ref mut step) = bad_step_hash.undo[0].step {
            step.original_hash = format_hash_hex(H2);
        }
        assert!(validate_edits(&bad_step_hash).is_err());

        // 10. SF2: Forged no-op StepRecord::Text (`before == after`) is rejected, and replay rejects no-op ops.
        let mut noop_step = good.clone();
        if let crate::record::StepRecord::Text(ref mut step) = noop_step.undo[0].step {
            step.after = step.before.clone();
        }
        assert!(validate_edits(&noop_step).is_err());
        let mut replay_edits = PageEdits::new(2);
        assert!(
            !apply_op(
                &mut replay_edits,
                &TextOp::Clear {
                    position: 0,
                    block_id: "blk-a".into(),
                    original_hash: format_hash_hex(H1),
                    by: Author::Owner.into(),
                }
            ),
            "replaying no-op Clear on unstaged block must fail"
        );

        // 11. SF3: `upgrade_journal_header` rejects future versions (> PAGE_BOX_JOURNAL_VERSION).
        let future_hdr = crate::record::JournalHeader {
            format: crate::record::JOURNAL_KIND.into(),
            version: crate::record::PAGE_BOX_JOURNAL_VERSION + 1,
            tab: 1,
            path: crate::record::PathField::from_path(std::path::Path::new("/tmp/a.pdf")),
            file: None,
            file_pages: 1,
            base_seq: 0,
            saving: None,
            keeping: None,
        };
        let line = crate::record::journal_line(&serde_json::to_vec(&future_hdr).unwrap());
        assert!(matches!(
            crate::record::upgrade_journal_header(&line, crate::record::PAGE_BOX_JOURNAL_VERSION),
            Err(crate::record::RecordError::Newer(_))
        ));

        // 12. Replay hash consistency: sequential Replace or Clear+Replace with a different `original_hash` on
        // the same `(instance, block_id)` must be rejected so replay never produces an invalid checkpoint.
        let mut h_edits = PageEdits::new(2);
        assert!(apply_op(
            &mut h_edits,
            &TextOp::Replace {
                position: 0,
                block_id: "blk-a".into(),
                original_hash: format_hash_hex(H1),
                new_text: "v1".into(),
                font: None,
                font_size_tenths: None,
                color_rgb: None,
                added_rect: None,
                by: Author::Owner.into(),
            }
        ));
        assert!(
            !apply_op(
                &mut h_edits,
                &TextOp::Replace {
                    position: 0,
                    block_id: "blk-a".into(),
                    original_hash: format_hash_hex(H2),
                    new_text: "v2".into(),
                    font: None,
                    font_size_tenths: None,
                    color_rgb: None,
                    added_rect: None,
                    by: Author::Owner.into(),
                }
            ),
            "mismatched hash on live block must be rejected"
        );
        assert!(apply_op(
            &mut h_edits,
            &TextOp::Clear {
                position: 0,
                block_id: "blk-a".into(),
                original_hash: format_hash_hex(H1),
                by: Author::Owner.into(),
            }
        ));
        assert!(
            !apply_op(
                &mut h_edits,
                &TextOp::Replace {
                    position: 0,
                    block_id: "blk-a".into(),
                    original_hash: format_hash_hex(H2),
                    new_text: "v2".into(),
                    font: None,
                    font_size_tenths: None,
                    color_rgb: None,
                    added_rect: None,
                    by: Author::Owner.into(),
                }
            ),
            "mismatched hash after Clear with H1 still in undo must be rejected"
        );
        assert!(validate_edits(&h_edits.to_record()).is_ok());

        // 13. Style override round-trip (font, size, colour) through undo/redo, v5 journal replay, and bounds checks.
        let mut s_edits = PageEdits::new(1);
        s_edits.journal_from_now();
        let st1 = TextStyleOverride {
            font: Some("F2".into()),
            font_size_tenths: Some(165),
            color_rgb: Some(0xDC_26_26),
        };
        assert_eq!(
            replace_block_with_style(&mut s_edits, 0, "blk-s".into(), H1, Some("Styled".into()), st1.clone()),
            Ok(true)
        );
        let ops = s_edits.journal_waiting().unwrap().1.to_vec();
        let rec = s_edits.to_record();
        validate_edits(&rec).expect("styled v5 checkpoint validates");
        let (replayed, _) = PageEdits::replay(1, None, &ops).unwrap();
        assert_eq!(replayed.to_record(), rec);
        let for_save_items = for_save(&replayed);
        assert_eq!(for_save_items[0].1[0].style, st1);
        // Out-of-bounds style values fail closed.
        let bad_sz = TextStyleOverride {
            font_size_tenths: Some(10),
            ..TextStyleOverride::default()
        };
        assert_eq!(
            replace_block_with_style(&mut s_edits, 0, "blk-s".into(), H1, Some("X".into()), bad_sz),
            Err(EditError::OutOfRange)
        );

        // 14. B13: Style-only edit (identical text, changed colour/font) on an added text box MUST produce
        // a valid checkpoint across undo, redo, and full journal compaction without `lost_lines`.
        let mut b13 = PageEdits::new(1);
        b13.journal_from_now();
        let box_rect = [720, 6200, 4200, 7200];
        let add_id = recto_core::text_edit::make_added_block_id(box_rect, 1);
        let st_initial = TextStyleOverride {
            font: Some("std14:Helvetica".into()),
            font_size_tenths: Some(120),
            color_rgb: Some(0x00_00_00),
        };
        let st_recolored = TextStyleOverride {
            font: Some("std14:Courier".into()),
            font_size_tenths: Some(160),
            color_rgb: Some(0xDC_26_26),
        };
        assert_eq!(
            add_or_update_text_box(&mut b13, 0, add_id.clone(), box_rect, Some("Same text".into()), st_initial),
            Ok(true)
        );
        assert_eq!(
            add_or_update_text_box(&mut b13, 0, add_id, box_rect, Some("Same text".into()), st_recolored),
            Ok(true)
        );
        let rec_undo = b13.to_record();
        validate_edits(&rec_undo).expect("B13: style-only undo step must validate in checkpoint");
        assert!(b13.undo());
        let rec_redo = b13.to_record();
        validate_edits(&rec_redo).expect("B13: style-only redo step must validate in checkpoint");
        // Verify full compacted journal (`parse_journal`) accepts the checkpoint with zero `lost_lines`.
        let header = crate::record::JournalHeader {
            format: crate::record::JOURNAL_KIND.into(),
            version: crate::record::PAGE_BOX_JOURNAL_VERSION,
            tab: 1,
            path: crate::record::PathField::from_path(std::path::Path::new("/tmp/b13.pdf")),
            file: None,
            file_pages: 1,
            base_seq: 2,
            saving: None,
            keeping: None,
        };
        let journal_bytes = crate::record::journal_start(&header, Some(&rec_redo));
        let parsed = crate::record::parse_journal(&journal_bytes, crate::record::PAGE_BOX_JOURNAL_VERSION).expect("parse compacted journal");
        assert!(!parsed.lost_lines, "B13: compacted style-only checkpoint must not report lost_lines");
        assert_eq!(parsed.base, Some(rec_redo));
    }
}
