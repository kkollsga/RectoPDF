use super::*;
use crate::edit::marks::{self, MarkChange, MarkPage, MarkRect, SaveMarks, SavedMarks};
use crate::edit::{Author, EditError, MAX_PAGES, PageEdits};
use crate::record::{
    AuthorName, CURRENT_VERSION, EntryRecord, INSTANCED_JOURNAL_VERSION, JournalHeader, MARKED_JOURNAL_VERSION, RecordError, SlotRun, StepRecord,
    journal_start, parse_journal, validate_edits,
};
use recto_core::save::MarksWritten;
use std::path::Path;

fn rect(y: f32) -> MarkRect {
    MarkRect {
        x: 12.0,
        y,
        width: 80.0,
        height: 12.0,
    }
}

fn highlight_slot(edits: &mut PageEdits, position: u32, y: f32) {
    let slot = edits.slots()[position as usize];
    let inst = instance_at(edits, position).expect("slot in bounds");
    edits
        .mark(MarkChange::Add {
            pages: vec![MarkPage {
                source: slot.source,
                page: slot.page,
                instance: Some(inst),
                rects: vec![rect(y)],
            }],
        })
        .unwrap();
}

/// Failure: highlights on two slots pointing to the same `(source, page)` alias onto each other,
/// bleed across moves/deletes, or resurrect onto a newly inserted third copy of the same page.
#[test]
fn duplicate_source_pages_hold_independent_highlights_across_edits_and_replay() {
    let mut edits = PageEdits::new(1);
    edits.journal_from_now();
    edits.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    assert!(slot_ids(&edits).is_none(), "single copy keeps instances unmaterialized");
    // Inserting a second copy of the same PDF introduces a duplicate origin and materializes instances.
    edits.insert_pdf_noting(2, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    assert!(slot_ids(&edits).is_some(), "duplicate origin materializes independent instances");

    // Highlight copy A at position 1; copy B at position 2 must not receive it.
    highlight_slot(&mut edits, 1, 20.0);
    let placed = marks::on_positions(&edits);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].0, 1, "only copy A gets the highlight");

    // Highlight copy B at position 2 with a distinct rect; each copy shows only its own.
    highlight_slot(&mut edits, 2, 60.0);
    let placed = marks::on_positions(&edits);
    assert_eq!(placed.len(), 2);
    assert_eq!((placed[0].0, placed[0].1.rects[0].y), (1, 20.0));
    assert_eq!((placed[1].0, placed[1].1.rects[0].y), (2, 60.0));

    // Move copy A to position 0; its highlight follows it while copy B stays at position 2.
    edits.move_pages(1, 1, 0).unwrap();
    let placed = marks::on_positions(&edits);
    assert_eq!((placed[0].0, placed[0].1.rects[0].y), (0, 20.0));
    assert_eq!((placed[1].0, placed[1].1.rects[0].y), (2, 60.0));

    // Delete copy A; only copy B's highlight remains visible.
    edits.delete(0, 1).unwrap();
    let placed = marks::on_positions(&edits);
    assert_eq!(placed.len(), 1);
    assert_eq!((placed[0].0, placed[0].1.rects[0].y), (1, 60.0));

    // Inserting a THIRD copy of /d/a.pdf must NOT resurrect deleted copy A's highlight.
    edits.insert_pdf_noting(0, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    let placed = marks::on_positions(&edits);
    assert_eq!(placed.len(), 1);
    assert_eq!((placed[0].0, placed[0].1.rects[0].y), (2, 60.0));

    // Journal replay and record compaction reproduce the exact same instance IDs and marks.
    let ops = edits.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
    let (replayed, applied) = PageEdits::replay(1, None, &ops).unwrap();
    assert_eq!(applied, ops.len());
    assert_eq!(replayed.to_record(), edits.to_record());
    let mut from_rec = PageEdits::from_record(&edits.to_record()).unwrap();
    assert_eq!(from_rec.to_record(), edits.to_record());
    assert_eq!(from_rec.history_bytes(), edits.history_bytes());

    // Undoing the third insert and copy A's delete brings copy A's highlight back on copy A only.
    assert!(from_rec.undo());
    assert!(from_rec.undo());
    let placed = marks::on_positions(&from_rec);
    assert_eq!(placed.len(), 2);
    assert_eq!((placed[0].0, placed[0].1.rects[0].y), (0, 20.0));
    assert_eq!((placed[1].0, placed[1].1.rects[0].y), (2, 60.0));
}

/// Failure (Astra B1): compacting a journal after an allocated instance ID disappears from both slots
/// and history forgets the allocator high-water mark, so subsequent journal ops replay with colliding IDs
/// and truncate recovery.
#[test]
fn compaction_preserves_instance_high_water_mark_for_later_journal_ops() {
    let mut live = PageEdits::new(1);
    live.journal_from_now();
    // 1. Highlight sole original page → materializes ID 1 (next_id = 2).
    highlight_slot(&mut live, 0, 10.0);
    // 2. Insert a page → allocates ID 2 (next_id = 3).
    live.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    // 3. Undo the insert (ID 2 is only in redo? Actually undo of insert removes it, redo would re-allocate).
    assert!(live.undo());
    // 4. Rotate original page → clears redo, erasing every reference to ID 2.
    live.rotate(0, 1, 1).unwrap();

    // 5. Compact checkpoint at this point.
    let base = live.to_record();
    assert_eq!(base.next_instance_id, 3, "high-water mark persisted past erased ID 2");
    live.journal_written(live.journal_seq());

    // 6. Continue editing after compaction: insert another page (gets ID 3) and highlight it.
    live.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    highlight_slot(&mut live, 1, 40.0);
    let tail_ops = live.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();

    // Replay from the compacted base + tail ops must apply every op and match live identically.
    let (replayed, applied) = PageEdits::replay(1, Some(&base), &tail_ops).unwrap();
    assert_eq!(applied, tail_ops.len(), "no tail op truncated");
    assert_eq!(replayed.to_record(), live.to_record());
    assert_eq!(marks::on_positions(&replayed).len(), 2);
}

/// Failure (Astra B2): a refused agent highlight advances `marks.next_id`, causing live and journal
/// replay to assign different highlight IDs and truncating replay on a later removal; or compaction
/// loses `next_mark_id` after save/removal.
#[test]
fn refused_highlight_does_not_advance_mark_id_and_checkpoint_keeps_next_mark_id() {
    let mut live = PageEdits::new(2);
    live.journal_from_now();
    // Owner makes one turn at the bottom of the history.
    live.rotate(0, 1, 1).unwrap();
    // Agent tries to highlight when history cap is 1 step → refused with HistoryFull.
    crate::edit::tests::HISTORY_CAPS.with(|caps| caps.set(Some((1, usize::MAX))));
    live.acting = Author::Agent;
    let refused = live.mark(MarkChange::Add {
        pages: vec![MarkPage {
            source: 0,
            page: 0,
            instance: instance_at(&live, 0),
            rects: vec![rect(10.0)],
        }],
    });
    assert_eq!(refused, Err(EditError::HistoryFull));
    crate::edit::tests::HISTORY_CAPS.with(|caps| caps.set(None));
    assert!(slot_ids(&live).is_none(), "refused highlight must not materialize instances");

    // Now highlight succeeds (must get mark id 0, NOT 1), then remove id 0, and replay must match.
    live.acting = Author::Owner;
    highlight_slot(&mut live, 0, 10.0);
    assert_eq!(live.marks().iter().next().map(|m| m.id), Some(0));
    live.mark(MarkChange::Remove { ids: vec![0] }).unwrap();

    let ops = live.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
    let (replayed, applied) = PageEdits::replay(2, None, &ops).unwrap();
    assert_eq!(applied, ops.len());
    assert_eq!(replayed.to_record(), live.to_record());

    // Compaction after clearing history preserves `next_mark_id` so subsequent highlights never reuse id 0.
    live.drop_history();
    let base = live.to_record();
    assert_eq!(base.next_mark_id, 1);
    live.journal_written(live.journal_seq());
    highlight_slot(&mut live, 1, 20.0);
    assert_eq!(live.marks().iter().next().map(|m| m.id), Some(1));
    let tail = live.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
    let (replayed2, applied2) = PageEdits::replay(2, Some(&base), &tail).unwrap();
    assert_eq!(applied2, tail.len());
    assert_eq!(replayed2.to_record(), live.to_record());
}

/// Failure (Astra B3): a validated record with an ID at `MAX_INSTANCE_ID` and a legacy (`instances: []`)
/// restore step passes validation and panics on undo when allocating fresh IDs.
#[test]
fn validated_record_cannot_exhaust_instance_ids_on_undo() {
    let mut edits = PageEdits::new(2);
    edits.delete(1, 1).unwrap();
    highlight_slot(&mut edits, 0, 10.0);
    let mut bad = edits.to_record();
    // Place the single live slot at MAX_INSTANCE_ID while undo holds a legacy Restore (instances: []).
    bad.slot_instances = vec![InstanceRun(MAX_INSTANCE_ID, 1)];
    bad.next_instance_id = MAX_INSTANCE_ID + 1;
    bad.marks[0].instance = PageInstanceId::new(MAX_INSTANCE_ID);
    assert!(validate_edits(&bad).is_err(), "exhausted allocator + legacy restore must be refused");
}

/// Failure (Astra B4): external rebase silently reuses instance ID 1 when allocation space is exhausted.
#[test]
fn external_rebase_refuses_cleanly_when_instance_ids_would_exhaust() {
    use crate::edit::identity::Known;
    use crate::edit::matcher::Found;
    use crate::edit::rebase;

    let mut edits = PageEdits::new(1);
    highlight_slot(&mut edits, 0, 10.0);
    let mut rec = edits.to_record();
    rec.slot_instances = vec![InstanceRun(MAX_INSTANCE_ID, 1)];
    rec.next_instance_id = MAX_INSTANCE_ID + 1;
    rec.marks[0].instance = PageInstanceId::new(MAX_INSTANCE_ID);
    let mut at_limit = PageEdits::from_record(&rec).unwrap();
    let known = Known {
        digest: [1u8; 16],
        object: (1, 0),
        frame: 0,
    };
    crate::edit::identity::found(&mut at_limit, &[(0, known)], None);
    let found = vec![(0, Found::At { page: 1, now: known })];
    let outcome = rebase::rebase(&at_limit, &found, 2, &[]);
    assert!(outcome.onto.is_none(), "rebase must refuse instead of wrapping IDs");
}

/// Failure (Astra B5): validation accepts overlapping IDs across active slots and restores, partial
/// representations (restore/mark instances without `slot_instances`), or marks whose instance ID belongs
/// to a different `(source, page)`.
#[test]
fn hostile_global_instance_records_are_refused() {
    let mut edits = PageEdits::new(3);
    highlight_slot(&mut edits, 1, 10.0);
    edits.delete(2, 1).unwrap();
    let base = edits.to_record();
    assert!(validate_edits(&base).is_ok());

    // 1. Overlapping ID between active slot and undo Restore.
    let mut overlap = base.clone();
    if let StepRecord::Restore { instances, .. } = &mut overlap.undo[1].step {
        *instances = vec![InstanceRun(1, 1)];
    }
    assert!(validate_edits(&overlap).is_err(), "active+restore overlap must fail");

    // 2. Partial representation: mark has instance but slot_instances is empty.
    let mut partial = base.clone();
    partial.slot_instances.clear();
    partial.next_instance_id = 0;
    assert!(validate_edits(&partial).is_err(), "partial slot_instances must fail");

    // 3. Forged mark whose instance belongs to slot 0 (page 0), while claiming page 1.
    let mut cross_page = base.clone();
    cross_page.marks[0].instance = PageInstanceId::new(1);
    assert_eq!(cross_page.marks[0].page, 1);
    assert!(validate_edits(&cross_page).is_err(), "cross-page mark instance must fail");

    // 4. `PageInstanceId` rejects raw values > MAX_INSTANCE_ID during JSON deserialization.
    let raw_json = format!("{}", MAX_INSTANCE_ID + 1);
    assert!(serde_json::from_str::<PageInstanceId>(&raw_json).is_err());
    assert!(serde_json::from_str::<PageInstanceId>("0").is_err());
}

/// Failure (Astra B6 + Round 2 #9): pre-M0 (v1/v2) builds read an instance-aware journal and silently discard
/// instance semantics, aliasing highlights onto duplicated pages; meanwhile v1, v2 (legacy mark), and v3
/// journals all remain readable.
#[test]
fn instanced_journals_require_version_3_and_v1_v2_still_parse() {
    let header = JournalHeader::new(1, Path::new("/d/a.pdf"), None, 3, 0);
    // v1: plain page edit
    let mut v1 = PageEdits::new(3);
    v1.rotate(0, 1, 1).unwrap();
    let v1_bytes = journal_start(&header, Some(&v1.to_record()));
    assert_eq!(parse_journal(&v1_bytes, CURRENT_VERSION).unwrap().header.version, CURRENT_VERSION);
    assert_eq!(parse_journal(&v1_bytes, INSTANCED_JOURNAL_VERSION).unwrap().header.version, CURRENT_VERSION);

    // v2: legacy (instance: None) highlight
    let mut v2 = PageEdits::new(3);
    v2.mark(MarkChange::Add {
        pages: vec![MarkPage {
            source: 0,
            page: 1,
            instance: None,
            rects: vec![rect(10.0)],
        }],
    })
    .unwrap();
    let v2_bytes = journal_start(&header, Some(&v2.to_record()));
    assert_eq!(parse_journal(&v2_bytes, CURRENT_VERSION), Err(RecordError::Newer(MARKED_JOURNAL_VERSION)));
    assert_eq!(parse_journal(&v2_bytes, MARKED_JOURNAL_VERSION).unwrap().header.version, MARKED_JOURNAL_VERSION);
    assert_eq!(
        parse_journal(&v2_bytes, INSTANCED_JOURNAL_VERSION).unwrap().header.version,
        MARKED_JOURNAL_VERSION
    );

    // v3: instance-bound highlight
    let mut v3 = PageEdits::new(3);
    highlight_slot(&mut v3, 1, 10.0);
    let v3_bytes = journal_start(&header, Some(&v3.to_record()));
    assert_eq!(
        parse_journal(&v3_bytes, MARKED_JOURNAL_VERSION),
        Err(RecordError::Newer(INSTANCED_JOURNAL_VERSION)),
        "v2 build must leave v3 instanced journal alone"
    );
    let parsed = parse_journal(&v3_bytes, INSTANCED_JOURNAL_VERSION).unwrap();
    assert_eq!(parsed.header.version, INSTANCED_JOURNAL_VERSION);
    let (back, _) = PageEdits::replay(3, parsed.base.as_ref(), &parsed.ops).unwrap();
    assert_eq!(back.to_record(), v3.to_record());
    assert_eq!(journal_version_for_edits(&v1), CURRENT_VERSION);
    assert_eq!(journal_version_for_edits(&v2), MARKED_JOURNAL_VERSION);
    assert_eq!(journal_version_for_edits(&v3), INSTANCED_JOURNAL_VERSION);
}

/// Failure (Astra B7): swapping two identical copies leaves `arrangement_mark` unchanged, allowing an
/// in-flight highlight to land on the wrong copy.
#[test]
fn swapping_identical_copies_changes_arrangement_mark() {
    let mut edits = PageEdits::new(1);
    edits.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    edits.insert_pdf_noting(2, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    let order_before = edits.order_mark();
    let arrange_before = arrangement_mark(&edits);
    // Swap position 1 and position 2 (identical source, page, rotation).
    edits.move_pages(1, 1, 2).unwrap();
    assert_eq!(edits.order_mark(), order_before, "render artwork order_mark stays shared");
    assert_ne!(arrangement_mark(&edits), arrange_before, "arrangement_mark must detect identical-copy swap");
}

/// Failure (Astra B8 + Round 2 #5/#9): expanded restore bytes with instances bypass `MAX_EXPANDED_HISTORY_BYTES`,
/// `SaveMarks::try_of` silently truncates highlights or expands unbounded `GoneHighlight` entries, or
/// legacy marks over many duplicate slots explode placement allocations.
#[test]
fn expanded_history_bytes_and_legacy_placements_are_bounded() {
    // Build a step-valid undo sequence (walked in reverse by `steps_fit`: starting from length 1,
    // first Restore +199_999 -> 200_000, then Remove -199_999 -> 1, repeated).
    let make_record = |pairs: u32| {
        let mut undo = Vec::new();
        for i in 0..pairs {
            undo.push(EntryRecord {
                by: AuthorName::Owner,
                step: StepRecord::Remove { start: 0, len: 199_999 },
            });
            undo.push(EntryRecord {
                by: AuthorName::Owner,
                step: StepRecord::Restore {
                    start: 0,
                    runs: vec![SlotRun(0, 0, 199_999, 0)],
                    instances: vec![InstanceRun(10 + i * 200_000, 199_999)],
                },
            });
        }
        EditsRecord {
            file_pages: 200_000,
            pages: vec![SlotRun(0, 0, 1, 0)],
            added: Vec::new(),
            undo,
            redo: Vec::new(),
            history_dropped: false,
            owner_step_dropped: false,
            marks: Vec::new(),
            hidden: Vec::new(),
            slot_instances: vec![InstanceRun(1, 1)],
            next_instance_id: 20_000_000,
            next_mark_id: 0,
            text_edits: Vec::new(),
            box_edits: Vec::new(),
        }
    };
    // 10 pairs (~24 MB) passes both steps_fit and MAX_EXPANDED_HISTORY_BYTES.
    assert!(validate_edits(&make_record(10)).is_ok(), "10 valid pairs fit");
    // 40 pairs (~96 MB > ~72 MB cap, while 40*199_999 = 7,999,960 < MAX_EXPANDED_SLOTS = 8,788,608!)
    // MUST be rejected specifically by the byte cap.
    assert!(validate_edits(&make_record(40)).is_err(), "40 pairs exceed MAX_EXPANDED_HISTORY_BYTES");

    // Legacy mark across 20,000 duplicate slots: display is capped at MAX_MARKS, first_positions works directly,
    // and SaveMarks::try_of refuses instead of silently truncating.
    let slots = vec![
        PageSlot {
            source: 0,
            page: 0,
            quarter_turns: 0,
        };
        20_000
    ];
    let mut marks = marks::Marks::default();
    let step = marks
        .step_for(
            MarkChange::Add {
                pages: vec![MarkPage {
                    source: 0,
                    page: 0,
                    instance: None,
                    rects: vec![rect(10.0)],
                }],
            },
            Author::Owner,
        )
        .unwrap();
    marks.apply(step);
    let placed = marks.on_positions_in(&slots, None);
    assert_eq!(placed.len(), marks::MAX_MARKS);
    assert!(marks.on_positions_checked(&slots, None).is_err(), "checked placement detects overflow");
    let first = marks.first_positions_in(&slots, None);
    assert_eq!(first.get(&0), Some(&0));

    // SaveMarks::try_of refuses unbounded GoneHighlight expansion when duplicate own-file slots * hidden > MAX_GONE.
    let rec = EditsRecord {
        file_pages: 1,
        pages: vec![SlotRun(0, 0, 1, 0); 2_000],
        added: Vec::new(),
        undo: Vec::new(),
        redo: Vec::new(),
        history_dropped: false,
        owner_step_dropped: false,
        marks: Vec::new(),
        hidden: (0..6)
            .map(|idx| marks::FileKey {
                source: 0,
                page: 0,
                index: idx,
                rect: [1.0, 2.0, 3.0, 4.0],
            })
            .collect(),
        slot_instances: Vec::new(),
        next_instance_id: 0,
        next_mark_id: 0,
        text_edits: Vec::new(),
        box_edits: Vec::new(),
    };
    let heavy_hidden = PageEdits::from_record(&rec).unwrap();
    assert_eq!(
        SaveMarks::try_of(&heavy_hidden),
        Err(EditError::TooManyHighlights),
        "2000 slots * 6 hidden = 12,000 > MAX_GONE refused before expansion"
    );
}

/// Failure (Astra S2): loading an older record with a legacy highlight on an added page, then inserting
/// that same PDF again, leaks the legacy highlight onto the newly inserted copy.
#[test]
fn legacy_highlight_does_not_leak_onto_newly_inserted_duplicate() {
    let mut edits = PageEdits::new(1);
    edits.journal_from_now();
    edits.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    // Add legacy (instance: None) highlight as an older v2 build would have.
    edits
        .mark(MarkChange::Add {
            pages: vec![MarkPage {
                source: 1,
                page: 0,
                instance: None,
                rects: vec![rect(15.0)],
            }],
        })
        .unwrap();
    assert!(slot_ids(&edits).is_none());

    // Inserting the same PDF a second time materializes instances and binds the legacy highlight to copy 1 only.
    edits.insert_pdf_noting(2, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    let placed = marks::on_positions(&edits);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].0, 1, "legacy highlight stays on copy 1 and never leaks onto copy 2");

    // Journal replay reproduces the exact same migration deterministically.
    let ops = edits.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
    let (replayed, applied) = PageEdits::replay(1, None, &ops).unwrap();
    assert_eq!(applied, ops.len());
    assert_eq!(replayed.to_record(), edits.to_record());
}

/// Failure (Astra S4): clearing history after deleting a highlighted added copy leaves its unreachable
/// mark consuming highlight capacity and keeping its added source alive.
#[test]
fn dropping_history_prunes_unreachable_deleted_instance_marks() {
    let mut edits = PageEdits::new(1);
    edits.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    highlight_slot(&mut edits, 1, 20.0);
    edits.delete(1, 1).unwrap();
    assert_eq!(edits.marks().len(), 1, "kept while undo can bring the deleted copy back");
    edits.drop_history();
    assert!(edits.marks().is_empty(), "unreachable mark pruned once history is gone");
    assert!(edits.added_sources().is_empty(), "dead added source released too");
}

/// Failure (Astra S5): `history_bytes` drifts from actual `held_bytes` or misses `size_of::<RestoredSlots>()`
/// across delete → materialize → undo → redo → trim.
#[test]
fn history_bytes_matches_actual_across_pre_materialization_delete_and_owner_cap() {
    let actual_held = |edits: &PageEdits| -> usize { edits.history.undo.iter().chain(&edits.history.redo).map(|entry| entry.step.held_bytes()).sum() };
    let mut edits = PageEdits::new(5);
    // Delete BEFORE instances materialize (8B/slot + RestoredSlots).
    edits.delete(1, 2).unwrap();
    let pre_expected = size_of::<RestoredSlots>() + 2 * size_of::<PageSlot>();
    assert_eq!(edits.history_bytes(), pre_expected);
    assert_eq!(edits.history_bytes(), actual_held(&edits));

    // Materialize instances by highlighting slot 0.
    highlight_slot(&mut edits, 0, 10.0);
    assert_eq!(edits.history_bytes(), actual_held(&edits));
    assert!(edits.try_undo().unwrap(), "undo mark");
    assert_eq!(edits.history_bytes(), actual_held(&edits));
    let mark_in_redo = edits.history.redo[0].step.held_bytes();
    assert!(mark_in_redo > 0);

    // Undo pre-materialization delete: releases 8B/slot restore, allocates fresh IDs; only redo mark remains held.
    assert!(edits.try_undo().unwrap(), "undo delete");
    assert_eq!(edits.history_bytes(), mark_in_redo);
    assert_eq!(edits.history_bytes(), actual_held(&edits));

    // Redo delete now with instances materialized: charges 12B/slot + RestoredSlots.
    let post_expected = size_of::<RestoredSlots>() + 2 * (size_of::<PageSlot>() + size_of::<PageInstanceId>());
    // Verify small-cap owner protection refuses an agent redo one byte below the exact post-materialization size.
    edits.acting = Author::Agent;
    crate::edit::tests::HISTORY_CAPS.with(|caps| caps.set(Some((1000, mark_in_redo + post_expected - 1))));
    // Add an owner step at the bottom? Our undo stack is currently empty, so redo pushes onto empty undo (len=1);
    // test with an owner turn at undo[0] instead.
    crate::edit::tests::HISTORY_CAPS.with(|caps| caps.set(None));
    edits.acting = Author::Owner;
    assert!(edits.try_redo().unwrap(), "redo delete with instances");
    assert_eq!(edits.history_bytes(), mark_in_redo + post_expected);
    assert_eq!(edits.history_bytes(), actual_held(&edits));

    // Owner step at bottom + agent delete with materialized instances: cap 1 byte short refuses with HistoryFull.
    let mut guarded = PageEdits::new(5);
    guarded.rotate(0, 1, 1).unwrap();
    guarded.acting = Author::Agent;
    highlight_slot(&mut guarded, 0, 10.0);
    let base = guarded.history_bytes();
    let del_cost = size_of::<RestoredSlots>() + 2 * (size_of::<PageSlot>() + size_of::<PageInstanceId>());
    crate::edit::tests::HISTORY_CAPS.with(|caps| caps.set(Some((1000, base + del_cost - 1))));
    assert_eq!(guarded.delete(1, 2), Err(EditError::HistoryFull));
    assert_eq!(guarded.history_bytes(), actual_held(&guarded));
    crate::edit::tests::HISTORY_CAPS.with(|caps| caps.set(Some((1000, base + del_cost))));
    assert!(guarded.delete(1, 2).is_ok());
    assert_eq!(guarded.history_bytes(), base + del_cost);
    assert_eq!(guarded.history_bytes(), actual_held(&guarded));
    crate::edit::tests::HISTORY_CAPS.with(|caps| caps.set(None));
}

/// Failure: deleting the only highlighted copy of a page leaves `marks.to_save() == true` because
/// another unhighlighted copy of the same `(source, page)` still sits in `slots`.
#[test]
fn deleting_highlighted_copy_clears_marks_to_save_even_when_sibling_copy_exists() {
    let mut edits = PageEdits::new(1);
    edits.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    edits.insert_pdf_noting(2, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    highlight_slot(&mut edits, 1, 20.0);
    assert!(edits.marks().to_save());
    edits.delete(1, 1).unwrap();
    assert!(!edits.marks().to_save(), "deleted copy's highlight must not count as shown on sibling copy");
    assert!(edits.undo());
    assert!(edits.marks().to_save(), "undo restores the highlighted copy");
}

/// Failure: `SaveMarks::of` and `rebase_on_saved` alias an undone or deleted copy's highlight onto a
/// surviving sibling copy of the same `(source, page)` (possibly with the wrong rotation!).
#[test]
fn save_and_rebase_keep_duplicate_page_highlights_on_their_own_instances() {
    let mut edits = PageEdits::new(1);
    edits.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    edits.insert_pdf_noting(2, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    edits.insert_pdf_noting(3, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    edits.rotate(1, 1, 1).unwrap();
    highlight_slot(&mut edits, 1, 10.0);
    highlight_slot(&mut edits, 2, 40.0);
    highlight_slot(&mut edits, 3, 70.0);
    edits.delete(3, 1).unwrap();
    let asked = SaveMarks::of(&edits);
    assert_eq!(asked.highlights.len(), 2, "copy 1 and copy 2 are saved; deleted copy 3 is not");
    assert_eq!(asked.highlights[0].0, 1);
    assert_eq!(asked.highlights[1].0, 2);

    let mut edits2 = PageEdits::new(1);
    edits2.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    edits2.insert_pdf_noting(2, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    edits2.rotate(1, 1, 1).unwrap();
    highlight_slot(&mut edits2, 1, 10.0);
    highlight_slot(&mut edits2, 2, 40.0);
    assert!(edits2.undo(), "copy 2's highlight is now in redo");

    let asked2 = SaveMarks::of(&edits2);
    assert_eq!(asked2.highlights.len(), 1);
    assert_eq!(asked2.highlights[0].0, 1);
    let written = MarksWritten {
        placed: vec![(0, [10.0, 700.0, 90.0, 712.0])],
        turned: vec![(1, [612.0, 792.0])],
        removed: Vec::new(),
    };
    let saved = SavedMarks::of(&asked2, &written).unwrap();
    let pages = edits2.len();
    assert_eq!(edits2.rebase_on_saved(pages, None, Some(&saved)).unwrap().rolled_off, 0);

    // Redoing copy 2's highlight must land on position 2 (unturned), NOT position 1 (turned 90°).
    assert!(edits2.redo());
    let placed = marks::on_positions(&edits2);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].0, 2, "undone highlight stays on copy 2");
    assert_eq!(placed[0].1.rects[0], rect(40.0), "copy 2 was not rotated, so rects stay unturned");
}

/// Failure: a long document with materialized instances writes 200,000 integers instead of compact runs,
/// or `PageInstanceId` grows past 4 bytes.
#[test]
fn instance_runs_stay_compact_on_large_documents() {
    assert_eq!(size_of::<PageInstanceId>(), 4);
    assert_eq!(size_of::<Option<PageInstanceId>>(), 4);
    let mut edits = PageEdits::new(MAX_PAGES as u32);
    highlight_slot(&mut edits, 1000, 10.0);
    let rec = edits.to_record();
    assert_eq!(rec.slot_instances, vec![InstanceRun(1, MAX_PAGES as u32)]);
    edits.move_pages(1000, 1, 0).unwrap();
    let rec = edits.to_record();
    assert_eq!(
        rec.slot_instances,
        vec![InstanceRun(1001, 1), InstanceRun(1, 1000), InstanceRun(1002, MAX_PAGES as u32 - 1001)]
    );
    assert!(validate_edits(&rec).is_ok());
}

/// Failure: rebasing edits onto an externally modified file leaves `instances` out of sync with `slots`.
#[test]
fn external_rebase_remaps_slot_instances() {
    use crate::edit::identity::Known;
    use crate::edit::matcher::Found;
    use crate::edit::rebase;

    let mut edits = PageEdits::new(2);
    highlight_slot(&mut edits, 1, 10.0);
    let inst1 = instance_at(&edits, 1).unwrap();
    let known = |obj| Known {
        digest: [obj as u8; 16],
        object: (obj, 0),
        frame: 0,
    };
    crate::edit::identity::found(&mut edits, &[(0, known(1)), (1, known(2))], None);
    let found = vec![(0, Found::At { page: 1, now: known(1) }), (1, Found::At { page: 2, now: known(2) })];
    let outcome = rebase::rebase(&edits, &found, 3, &[]);
    let onto = outcome.onto.expect("edits follow");
    rebase::apply(&mut edits, onto, None);
    assert_eq!(slot_ids(&edits).map(<[PageInstanceId]>::len), Some(3));
    assert_eq!(instance_at(&edits, 2), Some(inst1), "surviving page keeps its PageInstanceId");
    let placed = marks::on_positions(&edits);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].0, 2, "highlight moved to position 2 with its instance");
}

/// Failure (Astra S1): reading the second copy of a duplicated PDF and moving it jumps the reader
/// back to the first copy instead of following the copy being read.
#[test]
fn session_reading_place_and_trail_follow_exact_copy_of_duplicate_pdf() {
    use crate::{DocFacts, DocLoader, OpenError, Session};
    #[derive(Clone)]
    struct FixedLoader;
    impl DocLoader for FixedLoader {
        fn load(&self, _: &Path) -> Result<DocFacts, OpenError> {
            Ok(DocFacts {
                page_count: 1,
                byte_len: 1,
                encrypted: false,
                version: "1.7".into(),
                title: None,
                toc: recto_core::Toc::default(),
                renderer_only: false,
            })
        }
    }
    let mut session = Session::new(FixedLoader);
    let id = session.open(Path::new("/d/main.pdf")).unwrap();
    session.insert_pdf(id, 1, Path::new("/d/copy.pdf")).unwrap();
    session.insert_pdf(id, 2, Path::new("/d/copy.pdf")).unwrap();
    // Jump to copy 2 (position 2), then jump to position 1 so copy 2 is recorded as a trail stop in `back`.
    session.jump(id, 2, 0.0).unwrap();
    session.jump(id, 1, 0.0).unwrap();
    assert_eq!(
        session.tabs().trail_of(id).unwrap().back().iter().map(|s| s.page).collect::<Vec<_>>(),
        vec![0, 2]
    );
    // Move copy 2 (position 2) to position 0: trail stop for copy 2 MUST follow it to position 0,
    // while the reader on copy 1 (which shifted from 1 -> 2) stays on copy 1 at position 2!
    session.edit_pages(id, |edits| edits.move_pages(2, 1, 0)).unwrap();
    assert_eq!(session.tabs().tab(id).unwrap().page, 2, "reader stays on copy 1 shifted to pos 2");
    assert_eq!(
        session.tabs().trail_of(id).unwrap().back().iter().map(|s| s.page).collect::<Vec<_>>(),
        vec![1, 0],
        "trail stops follow original page 0 (->1) and copy 2 (->0)"
    );
    // Delete copy 1 at position 2: reader stays near end (position 1), and copy 2's trail stop stays at 0.
    session.edit_pages(id, |edits| edits.delete(2, 1)).unwrap();
    assert_eq!(session.tabs().tab(id).unwrap().page, 1);
    assert_eq!(
        session.tabs().trail_of(id).unwrap().back().iter().map(|s| s.page).collect::<Vec<_>>(),
        vec![1, 0]
    );
}

/// Failure (Astra Round 2 #1): inserting a new page consumes the instance ID reserved for a legacy
/// (`instances: []`) undo restore, leaving the checkpoint invalid and undo unable to run.
#[test]
fn new_inserts_preserve_instance_reservation_for_legacy_restore() {
    let mut edits = PageEdits::new(2);
    edits.delete(1, 1).unwrap();
    highlight_slot(&mut edits, 0, 10.0);
    let mut rec = edits.to_record();
    // 1 slot at MAX_INSTANCE_ID - 1, next_instance_id = MAX_INSTANCE_ID, and 1 legacy restore in undo:
    // exactly 1 ID remains (MAX_INSTANCE_ID), which is reserved for the legacy restore.
    rec.slot_instances = vec![InstanceRun(MAX_INSTANCE_ID - 1, 1)];
    rec.next_instance_id = MAX_INSTANCE_ID;
    rec.marks[0].instance = PageInstanceId::new(MAX_INSTANCE_ID - 1);
    assert!(validate_edits(&rec).is_ok());

    let mut restored = PageEdits::from_record(&rec).unwrap();
    assert_eq!(
        restored.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false),
        Err(EditError::TooManyPages),
        "must not consume ID reserved for legacy undo"
    );
    assert!(restored.undo(), "legacy undo still succeeds using its reserved ID");
    assert!(validate_edits(&restored.to_record()).is_ok());
}

/// Failure (Astra Round 2 #3): a legacy v1/v2 checkpoint that already contains duplicate slots keeps
/// `instances: None` across moves, breaking `arrangement_mark` and reader/trail tracking.
#[test]
fn legacy_checkpoint_with_duplicates_materializes_on_structural_edit() {
    let rec = EditsRecord {
        file_pages: 1,
        pages: vec![SlotRun(0, 0, 1, 0), SlotRun(1, 0, 1, 0), SlotRun(1, 0, 1, 0)],
        added: vec![crate::record::AddedRecord {
            path: crate::record::PathField::Text("/d/a.pdf".into()),
            page_count: 1,
            file: None,
            kept: false,
            protected: false,
            holds: None,
            blank: None,
            managed: false,
        }],
        undo: Vec::new(),
        redo: Vec::new(),
        history_dropped: false,
        owner_step_dropped: false,
        marks: Vec::new(),
        hidden: Vec::new(),
        slot_instances: Vec::new(),
        next_instance_id: 0,
        next_mark_id: 0,
        text_edits: Vec::new(),
        box_edits: Vec::new(),
    };
    let mut edits = PageEdits::from_record(&rec).unwrap();
    assert!(slot_ids(&edits).is_none(), "from_record round-trips unchanged");
    assert_eq!(edits.to_record(), rec);
    let before_arrange = arrangement_mark(&edits);
    edits.move_pages(1, 1, 2).unwrap();
    assert!(slot_ids(&edits).is_some(), "move on duplicate legacy checkpoint materializes instances");
    assert_ne!(arrangement_mark(&edits), before_arrange, "identical-copy swap changes arrangement_mark");
    assert_eq!(journal_version_for_edits(&edits), INSTANCED_JOURNAL_VERSION);
}

/// Failure (Astra Round 2 #4): a legacy highlight on a deleted added page resurrects onto a newly
/// inserted copy of that same PDF (both live and after loading a legacy v2 checkpoint).
#[test]
fn deleted_legacy_highlight_does_not_resurrect_on_newly_inserted_copy() {
    // 1. Live flow: legacy mark → delete → insert same PDF again.
    let mut live = PageEdits::new(1);
    live.journal_from_now();
    live.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    live.mark(MarkChange::Add {
        pages: vec![MarkPage {
            source: 1,
            page: 0,
            instance: None,
            rects: vec![rect(20.0)],
        }],
    })
    .unwrap();
    live.delete(1, 1).unwrap();
    live.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    assert!(
        marks::on_positions(&live).is_empty(),
        "deleted legacy highlight must not resurrect onto newly inserted copy"
    );
    let ops = live.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
    let (replayed, applied) = PageEdits::replay(1, None, &ops).unwrap();
    assert_eq!(applied, ops.len());
    assert_eq!(replayed.to_record(), live.to_record());

    // 2. Legacy v2 checkpoint where the delete ALREADY happened before M0 (instances: None in undo Restore).
    let rec = EditsRecord {
        file_pages: 1,
        pages: vec![SlotRun(0, 0, 1, 0)],
        added: vec![crate::record::AddedRecord {
            path: crate::record::PathField::Text("/d/a.pdf".into()),
            page_count: 1,
            file: None,
            kept: false,
            protected: false,
            holds: None,
            blank: None,
            managed: false,
        }],
        undo: vec![EntryRecord {
            by: AuthorName::Owner,
            step: StepRecord::Restore {
                start: 1,
                runs: vec![SlotRun(1, 0, 1, 0)],
                instances: Vec::new(),
            },
        }],
        redo: Vec::new(),
        history_dropped: false,
        owner_step_dropped: false,
        marks: vec![marks::MarkRecord {
            id: 0,
            source: 1,
            page: 0,
            instance: None,
            rects: vec![rect(20.0)],
            by: AuthorName::Owner,
        }],
        hidden: Vec::new(),
        slot_instances: Vec::new(),
        next_instance_id: 0,
        next_mark_id: 1,
        text_edits: Vec::new(),
        box_edits: Vec::new(),
    };
    let mut from_v2 = PageEdits::from_record(&rec).unwrap();
    from_v2.insert_pdf_noting(1, Path::new("/d/a.pdf"), 1, None, false).unwrap();
    assert!(
        marks::on_positions(&from_v2).is_empty(),
        "legacy deleted mark from v2 checkpoint must not resurrect onto newly inserted copy"
    );
    assert!(from_v2.undo() && from_v2.undo());
    assert_eq!(marks::on_positions(&from_v2).len(), 1, "undoing back brings original highlighted copy back");
}

/// Failure (Astra Round 2 #8): `roll_off_kept` discards the last restore for a deleted highlighted copy
/// without pruning its now-unreachable mark.
#[test]
fn roll_off_kept_prunes_unreachable_deleted_instance_marks() {
    let mut edits = PageEdits::new(1);
    edits.insert_pdf_noting(1, Path::new("/d/kept.pdf"), 1, None, false).unwrap();
    highlight_slot(&mut edits, 1, 20.0);
    edits.delete(1, 1).unwrap();
    assert_eq!(edits.marks().len(), 1);
    assert!(edits.roll_off_kept(1) > 0);
    assert!(edits.marks().is_empty(), "unreachable mark pruned after roll_off_kept");
}

/// Failure (Astra Round 2 #6): mark allocator starting at `u32::MAX - 1` produces a checkpoint rejected
/// by `validate_edits`.
#[test]
fn mark_allocator_refuses_overflow_consistently_with_validator() {
    let rec = EditsRecord {
        file_pages: 1,
        pages: vec![SlotRun(0, 0, 1, 0)],
        added: Vec::new(),
        undo: Vec::new(),
        redo: Vec::new(),
        history_dropped: false,
        owner_step_dropped: false,
        marks: Vec::new(),
        hidden: Vec::new(),
        slot_instances: Vec::new(),
        next_instance_id: 0,
        next_mark_id: u32::MAX - 1,
        text_edits: Vec::new(),
        box_edits: Vec::new(),
    };
    assert!(validate_edits(&rec).is_ok());
    let mut edits = PageEdits::from_record(&rec).unwrap();
    let res = edits.mark(MarkChange::Add {
        pages: vec![MarkPage {
            source: 0,
            page: 0,
            instance: None,
            rects: vec![rect(10.0)],
        }],
    });
    assert_eq!(res, Err(EditError::TooManyHighlights));
    assert!(validate_edits(&edits.to_record()).is_ok());
}
