//! Reversible edit steps and compact slot run encoding, split out of `edit.rs` so `edit.rs` stays within its size budget.

use super::PageSlot;
use super::instances::{self, PageInstanceId, RestoredSlots};
use super::marks::{MarkStep, Marks};
use super::multi;
use super::page_box;
use super::text;
use crate::record::{SlotRun, StepRecord};

/// A step and how to reverse it. Each direction of undo and redo produces the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Rotate {
        start: u32,
        len: u32,
        quarter_turns: u8,
    },
    Move {
        start: u32,
        len: u32,
        to: u32,
    },
    Remove {
        start: u32,
        len: u32,
    },
    Restore {
        start: u32,
        restored: Box<RestoredSlots>,
    },
    /// A highlight added or taken away, which no page step depends on (see [`super::marks`]).
    Mark(Box<MarkStep>),
    /// Atomic disjoint multi-range page step (see [`super::multi`]).
    Multi(Box<multi::MultiStep>),
    /// Logical in-place text replacement/deletion step (see [`super::text`]).
    Text(Box<text::TextStep>),
    /// Atomic lossless page-box (`/MediaBox` / `/CropBox`) step (see [`super::page_box`]).
    PageBox(Box<page_box::PageBoxStep>),
}

impl Step {
    pub(super) fn to_record(&self) -> StepRecord {
        match self {
            Self::Rotate { start, len, quarter_turns } => StepRecord::Rotate {
                start: *start,
                len: *len,
                quarter_turns: *quarter_turns,
            },
            Self::Move { start, len, to } => StepRecord::Move {
                start: *start,
                len: *len,
                to: *to,
            },
            Self::Remove { start, len } => StepRecord::Remove { start: *start, len: *len },
            Self::Restore { start, restored } => StepRecord::Restore {
                start: *start,
                runs: runs_of(&restored.slots),
                instances: restored.instances.as_deref().map(instances::runs_of).unwrap_or_default(),
            },
            Self::Mark(step) => StepRecord::Mark(step.to_record()),
            Self::Multi(step) => StepRecord::Multi(step.to_record()),
            Self::Text(step) => StepRecord::Text(step.to_record()),
            Self::PageBox(step) => StepRecord::PageBox(step.to_record()),
        }
    }

    /// From a record already checked by `validate_edits`, whose runs have been counted.
    pub(super) fn from_record(record: &StepRecord) -> Self {
        match record {
            StepRecord::Rotate { start, len, quarter_turns } => Self::Rotate {
                start: *start,
                len: *len,
                quarter_turns: *quarter_turns,
            },
            StepRecord::Move { start, len, to } => Self::Move {
                start: *start,
                len: *len,
                to: *to,
            },
            StepRecord::Remove { start, len } => Self::Remove { start: *start, len: *len },
            StepRecord::Restore { start, runs, instances } => Self::Restore {
                start: *start,
                restored: Box::new(RestoredSlots::new(
                    slots_of(runs).into_boxed_slice(),
                    (!instances.is_empty()).then(|| instances::ids_of(instances).into_boxed_slice()),
                )),
            },
            StepRecord::Mark(step) => Self::Mark(Box::new(MarkStep::from_record(step))),
            StepRecord::Multi(step) => Self::Multi(Box::new(multi::MultiStep::from_record(step))),
            StepRecord::Text(step) => Self::Text(Box::new(text::TextStep::from_record(step))),
            StepRecord::PageBox(step) => Self::PageBox(Box::new(page_box::PageBoxStep::from_record(step))),
        }
    }

    /// What its inverse would hold beyond its own size.
    pub(super) fn uses_source(&self, source: u16) -> bool {
        match self {
            Self::Restore { restored, .. } => restored.slots.iter().any(|slot| slot.source == source),
            // A highlight on a page of the tab's own file needs nothing kept: a save moves it onto the page's new number (`marks::saved`).
            Self::Mark(step) => source != 0 && step.adds().iter().any(|mark| mark.source == source),
            Self::Multi(step) => step.uses_source(source),
            Self::Text(step) => step.uses_source(source),
            Self::PageBox(step) => step.uses_source(source),
            _ => false,
        }
    }

    /// What its inverse would hold, given the highlights it would act on: a highlight's removal holds the highlights it takes (review of R4.3,
    /// should-fix 1: without them an agent's large removal was under-asked of, and could push the owner's oldest steps out).
    pub(super) fn inverse_held_bytes(&self, marks: &Marks, has_instances: bool) -> usize {
        match self {
            Self::Remove { len, .. } => {
                size_of::<RestoredSlots>() + *len as usize * (size_of::<PageSlot>() + usize::from(has_instances) * size_of::<PageInstanceId>())
            }
            Self::Mark(step) => step.inverse_held_bytes(marks),
            Self::Multi(step) => step.inverse_held_bytes(has_instances),
            Self::Text(step) => step.held_bytes(),
            Self::PageBox(step) => step.held_bytes(),
            _ => 0,
        }
    }

    /// What it holds beyond its own size.
    pub(super) fn held_bytes(&self) -> usize {
        match self {
            Self::Restore { restored, .. } => restored.held_bytes(),
            Self::Mark(step) => step.held_bytes(),
            Self::Multi(step) => step.held_bytes(),
            Self::Text(step) => step.held_bytes(),
            Self::PageBox(step) => step.held_bytes(),
            _ => 0,
        }
    }

    pub(super) fn can_apply(&self, edits: &super::PageEdits) -> bool {
        match self {
            Self::Text(step) => super::text::can_apply(edits, step),
            Self::PageBox(step) => super::page_box::can_apply(edits, step),
            _ => true,
        }
    }

    pub(super) fn legacy_restore_slots(&self) -> usize {
        match self {
            Self::Restore { restored, .. } if restored.instances.is_none() => restored.slots.len(),
            Self::Multi(step) => step.legacy_restore_slots(),
            _ => 0,
        }
    }

    pub(super) fn visit_sources(&self, mut f: impl FnMut(u16)) {
        match self {
            Self::Restore { restored, .. } => restored.slots.iter().for_each(|slot| f(slot.source)),
            Self::Multi(multi) => {
                if let multi::MultiStep::RestoreRuns { runs } = &**multi {
                    for (_, restored) in runs {
                        restored.slots.iter().for_each(|slot| f(slot.source));
                    }
                }
            }
            Self::Mark(step) => step.adds().iter().for_each(|mark| f(mark.source)),
            Self::Text(step) => f(step.source),
            Self::PageBox(step) => step.items.iter().for_each(|it| f(it.source)),
            _ => {}
        }
    }

    pub(super) fn remap_sources(&mut self, mut f: impl FnMut(&mut u16)) {
        match self {
            Self::Restore { restored, .. } => restored.slots.iter_mut().for_each(|slot| f(&mut slot.source)),
            Self::Multi(multi) => {
                if let multi::MultiStep::RestoreRuns { runs } = &mut **multi {
                    for (_, restored) in runs {
                        restored.slots.iter_mut().for_each(|slot| f(&mut slot.source));
                    }
                }
            }
            Self::Mark(step) => step.adds_mut().iter_mut().for_each(|mark| f(&mut mark.source)),
            Self::Text(step) => f(&mut step.source),
            Self::PageBox(step) => step.items.iter_mut().for_each(|it| f(&mut it.source)),
            _ => {}
        }
    }
}

/// Pages as runs: a long document with one page turned is three of them, whatever its length.
pub(super) fn runs_of(slots: &[PageSlot]) -> Vec<SlotRun> {
    let mut runs: Vec<SlotRun> = Vec::new();
    for slot in slots {
        match runs.last_mut() {
            Some(run) if run.0 == slot.source && run.3 == slot.quarter_turns && run.1 + run.2 == slot.page => run.2 += 1,
            _ => runs.push(SlotRun(slot.source, slot.page, 1, slot.quarter_turns)),
        }
    }
    runs
}

/// The pages of runs that have been counted.
pub(super) fn slots_of(runs: &[SlotRun]) -> Vec<PageSlot> {
    runs.iter()
        .flat_map(|run| {
            (0..run.2).map(move |at| PageSlot {
                source: run.0,
                page: run.1 + at,
                quarter_turns: run.3,
            })
        })
        .collect()
}
