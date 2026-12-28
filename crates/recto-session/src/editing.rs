//! Editing: page edits, undo and redo, and what the edits say of the file.

use super::*;

/// **What a caller's page edit may do to a tab's list: move, turn or delete pages, add or take away a highlight, and nothing else** (R3.5b). The closure handed to
/// [`Session::edit_pages_as`] gets this, not `&mut PageEdits`, so it can't put a new list in the tab's place, which would take the owner's edits past
/// the close and discard rules and drop the author marking and journaling set on the list it replaced, and can't add another PDF's pages, which go only
/// through [`Session::insert_pdf_with_facts`] and its check that a quiet run's file is in its folders. These are what the executor's commands do.
impl crate::parts::PartMut<'_, PageEdits> {
    /// [`PageEdits::rotate`].
    pub fn rotate(&mut self, start: u32, len: u32, quarter_turns: i32) -> Result<(), EditError> {
        self.0.rotate(start, len, quarter_turns)
    }

    /// [`PageEdits::move_pages`].
    pub fn move_pages(&mut self, start: u32, len: u32, to: u32) -> Result<(), EditError> {
        self.0.move_pages(start, len, to)
    }

    /// [`PageEdits::delete`].
    pub fn delete(&mut self, start: u32, len: u32) -> Result<(), EditError> {
        self.0.delete(start, len)
    }

    /// [`crate::edit::multi::rotate_runs`]: rotates one or more disjoint ascending runs atomically.
    pub fn rotate_runs(&mut self, runs: &[(u32, u32)], quarter_turns: i32) -> Result<(), EditError> {
        crate::edit::multi::rotate_runs(self.0, runs, quarter_turns)
    }

    /// [`crate::edit::multi::move_runs`]: moves one or more disjoint ascending runs atomically so they land contiguously at `to`.
    pub fn move_runs(&mut self, runs: &[(u32, u32)], to: u32) -> Result<(), EditError> {
        crate::edit::multi::move_runs(self.0, runs, to)
    }

    /// [`crate::edit::multi::move_runs_to_gap`]: drag-and-drop move of disjoint runs onto insertion gap `gap`.
    pub fn move_runs_to_gap(&mut self, runs: &[(u32, u32)], gap: u32) -> Result<(), EditError> {
        crate::edit::multi::move_runs_to_gap(self.0, runs, gap)
    }

    /// [`crate::edit::multi::delete_runs`]: deletes one or more disjoint ascending runs atomically.
    pub fn delete_runs(&mut self, runs: &[(u32, u32)]) -> Result<(), EditError> {
        crate::edit::multi::delete_runs(self.0, runs)
    }

    /// [`crate::edit::multi::insert_blank`]: inserts a synthetic blank page of exact size `size` at `at`.
    pub fn insert_blank(&mut self, at: u32, size: crate::edit::multi::BlankSize) -> Result<(), EditError> {
        crate::edit::multi::insert_blank(self.0, at, size)
    }

    /// [`PageEdits::mark`]: a highlight added, or one made as an edit taken away.
    pub fn mark(&mut self, change: crate::edit::marks::MarkChange) -> Result<(), EditError> {
        self.0.mark(change)
    }

    /// [`crate::edit::text::replace_block_with_style`]: stages a verified in-place text replacement (`Some(text)`)
    /// with optional style overrides, or restores the original PDF text (`None`, clearing any staged override).
    pub fn replace_text_block(
        &mut self,
        position: u32,
        block_id: String,
        original_hash: [u8; 8],
        new_text: Option<String>,
        style: recto_core::text_edit::TextStyleOverride,
    ) -> Result<bool, EditError> {
        crate::edit::text::replace_block_with_style(self.0, position, block_id, original_hash, new_text, style)
    }

    /// [`crate::edit::text::add_or_update_text_box`]: stages a new added text box (or updates/removes an existing one).
    pub fn add_text_box(
        &mut self,
        position: u32,
        block_id: String,
        rect_tenths: [i32; 4],
        new_text: Option<String>,
        style: recto_core::text_edit::TextStyleOverride,
    ) -> Result<bool, EditError> {
        crate::edit::text::add_or_update_text_box(self.0, position, block_id, rect_tenths, new_text, style)
    }

    /// [`crate::edit::page_box::set_page_boxes`]: stages one or more lossless page-box edits atomically.
    pub fn set_page_boxes(&mut self, changes: &[(u32, Option<recto_core::page_box::PageBoxEdit>)]) -> Result<bool, EditError> {
        crate::edit::page_box::set_page_boxes(self.0, changes)
    }

    /// Which page is at a position, by what it is (`source`, page there): what a highlight is held by.
    pub fn page_at(&self, position: u32) -> Option<(u16, u32)> {
        self.0.slots().get(position as usize).map(|slot| (slot.source, slot.page))
    }

    /// Which page is at a position, together with its logical [`crate::edit::instances::PageInstanceId`] (non-mutating preview).
    pub fn slot_at(&self, position: u32) -> Option<(u16, u32, crate::edit::instances::PageInstanceId)> {
        let slot = self.0.slots().get(position as usize)?;
        let instance = crate::edit::instances::instance_at(self.0, position)?;
        Some((slot.source, slot.page, instance))
    }

    /// [`PageEdits::order_mark`]: whether the pages are in the order a read of them was made in.
    pub fn order_mark(&self) -> u64 {
        self.0.order_mark()
    }

    /// [`crate::edit::instances::arrangement_mark`]: order fingerprint that also changes when two identical copies are swapped.
    pub fn arrangement_mark(&self) -> u64 {
        crate::edit::instances::arrangement_mark(self.0)
    }

    /// How many pages the tab has now, for an edit of all of them. Never none, as a document can't lose its last page, so there's no `is_empty`.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u32 {
        self.0.len()
    }
}

impl<L: DocLoader> Session<L> {
    /// Applies the owner's page edit: rearranging, rotating or deleting. This is what the app's own edits call, with nothing to say whose they are. Everything from the agent interface goes through [`Self::edit_pages_as`] with [`Author::Agent`].
    pub fn edit_pages(
        &mut self,
        id: TabId,
        change: impl FnOnce(&mut crate::parts::PartMut<'_, PageEdits>) -> Result<(), EditError>,
    ) -> Result<(), SessionError> {
        self.edit_pages_as(id, Author::Owner, change)
    }

    /// Applies a page edit, noting who made it. The list is made the first time a tab is edited, and goes again if that edit was refused. The reader's place follows its page.
    pub fn edit_pages_as(
        &mut self,
        id: TabId,
        by: Author,
        change: impl FnOnce(&mut crate::parts::PartMut<'_, PageEdits>) -> Result<(), EditError>,
    ) -> Result<(), SessionError> {
        if self.saves.is_saving(id) {
            return Err(SessionError::Saving);
        }
        if !self.sleeper().wake_list(id) {
            return Err(SessionError::EditsUnreadable);
        }
        self.sleeper().touch(id);
        let tab = self.tabs.tab(id).ok_or(SessionError::NoSuchTab)?;
        if let Some(refused) = edit_refused(&self.notices(), tab) {
            return Err(refused);
        }
        let page_count = tab.page_count;
        // Its list is 8 bytes a page, so a file or a record claiming billions has to be stopped here.
        if page_count as usize > edit::MAX_PAGES && !self.lists.contains(id) {
            return Err(SessionError::Edit(EditError::TooManyPages));
        }
        let place = self.place_of(id);
        let journaling = self.journals.journaling();
        let protected = self.tabs.withheld_from_agents(id);
        let had_protected_text = protected && self.lists.get(id).is_some_and(edit::text::has_any_or_history);
        let seq_floor = self.journals.seq_floor(id);
        let may_push_owner = self.lists.may_push_owner(by);
        let edits = self.lists.get_or_new(id, page_count);
        let before_changes = edits.changes();
        if journaling && edits.journal_waiting().is_none() {
            edits.set_journal_seq(seq_floor);
        }
        let result = change(&mut crate::parts::PartMut(&mut edits.acting(by, may_push_owner)));
        let changed = self.lists.get(id).is_some_and(|edits| edits.changes() != before_changes);
        // Never write decrypted text of a password-protected document into a plaintext journal or checkpoint on disk.
        // Instead of disabling journaling (which would break Save's crash-recovery marker, risk resurrecting undone
        // non-text edits on restart, or reset sequence numbers), keep journaling alive in redacted-checkpoint mode
        // with a strictly monotonic sequence via `history_starts_again()` + `start_fresh()`.
        if result.is_ok() && changed && journaling && protected && (had_protected_text || self.lists.get(id).is_some_and(edit::text::has_any_or_history)) {
            refresh_protected_text_journal(&mut self.lists, &mut self.journals, id);
        }
        if result.is_ok() && changed {
            self.after_change(
                id,
                Before {
                    deleted_from_redo: Some(false),
                    ..place
                },
            );
        } else {
            self.drop_list_if_idle(id);
        }
        result.map_err(SessionError::Edit)
    }

    /// What the reader is looking at: which file, which page there, its logical instance (previewed deterministically even if
    /// instances are not yet materialized, so an edit that materializes instances keeps reading place and trail exact), and where it is now.
    pub(crate) fn place_of(&self, id: TabId) -> Before {
        let source_of = |position: u32| match self.lists.get(id) {
            Some(edits) => edits
                .slots()
                .get(position as usize)
                .map(|slot| (slot.source, slot.page, edit::instances::instance_at(edits, position))),
            None => Some((0, position, edit::instances::PageInstanceId::new(position.saturating_add(1)))),
        };
        let place = self
            .tabs
            .tab(id)
            .and_then(|tab| source_of(tab.page).map(|(source, page, inst)| (source, page, inst, tab.page)));
        // Where each stop of the trail's page comes from, so it can follow it through the edit.
        let stops = self.tabs.trail_of(id).map(|trail| {
            trail
                .back()
                .iter()
                .chain(trail.forward())
                .map(|stop| (stop.page, source_of(stop.page)))
                .collect()
        });
        Before {
            place,
            stops,
            fit: self.notices().fit(id),
            deleted_from_redo: None,
        }
    }

    /// Everything a change to the page order means: a drawn page's number no longer names that page, and the reader stays on what they were reading.
    pub(crate) fn after_change(&mut self, id: TabId, before: Before) {
        let Before {
            place,
            stops,
            fit,
            deleted_from_redo,
        } = before;
        // Edits that didn't fit their file, undone or discarded back to nothing unsaved: what's left is history about another version, which redo mustn't bring
        // back, so it goes, and the tab is the file as last read, said once, as only history is when its file's found changed (`compare_read_with_edits`).
        // Not for edits whose version is only unknown: their history is about the file they read, whichever version that was.
        if fit.file_known_other() && !self.lists.is_edited(id) {
            self.let_go_of_list(id);
            let own = self.tabs.tab(id).and_then(|tab| tab.file.stamp);
            let now = self.tabs.path_of(id).and_then(|path| file_stamp(&path).ok());
            let replaced = fit != EditsFit::NotThisFile || own.zip(now).is_some_and(|(own, now)| !own.same_contents(now));
            let elsewhere = self.tabs.tab(id).and_then(|tab| tab.file.elsewhere());
            let seen = elsewhere.and_then(|elsewhere| elsewhere.seen).or(now);
            if replaced && seen != own {
                self.journal_desk().retire_sleep_file(id);
            }
            match elsewhere.and_then(|elsewhere| elsewhere.seen_pages) {
                Some(pages) => {
                    if let Some(tab) = self.tabs.tab_mut(id) {
                        tab.page_count = pages;
                    }
                }
                // Looked at and not read yet: what's held isn't of it, and it's read when it's next shown.
                None => self.sleeper().forget_read(id),
            }
            if let Some(tab) = self.tabs.tab_mut(id) {
                tab.file.take_version(seen);
                // A file gone, a password asked for or another tab's edits kept elsewhere is still so, and said over this.
                if !matches!(
                    tab.file.notice(),
                    Some(
                        FileNotice::Missing
                            | FileNotice::NeedsPassword
                            | FileNotice::EditsNotMerged
                            | FileNotice::EditsSetAsideAfterQuit
                            | FileNotice::EditsSetAsideWentBack
                    )
                ) {
                    tab.file
                        .set_notice(Some(if replaced { FileNotice::Changed } else { FileNotice::HistoryRolledOff }));
                }
            }
        }
        // The trail's stops go where their pages went, and a stop whose page went with the edit goes too.
        if let Some(stops) = stops {
            let pages = self.pages().count(id);
            let now: HashMap<u32, Option<u32>> = stops
                .into_iter()
                .map(|(was, source)| {
                    let found = source.and_then(|(source, page, inst)| match self.lists.get(id) {
                        Some(edits) => match inst.filter(|_| edit::instances::slot_ids(edits).is_some()) {
                            Some(inst) => edit::instances::position_of(edits, inst),
                            None => edits
                                .slots()
                                .iter()
                                .position(|slot| slot.source == source && slot.page == page)
                                .and_then(|at| u32::try_from(at).ok()),
                        },
                        None => (source == 0 && page < pages).then_some(page),
                    });
                    (was, found)
                })
                .collect();
            if let Some(trail) = self.tabs.tab_mut(id).and_then(|tab| tab.reading.trail.as_deref_mut()) {
                trail.follow_pages(|page| now.get(&page).copied().flatten());
            }
        }
        self.mail.forget_draws(id);
        self.drop_list_if_idle(id);
        let pages = self.pages().count(id);
        let found = place.and_then(|(source, page, inst, near)| match self.lists.get(id) {
            Some(edits) => match inst.filter(|_| edit::instances::slot_ids(edits).is_some()) {
                Some(inst) => edit::instances::position_of(edits, inst),
                None => edits.nearest_position(source, page, near),
            },
            None => (source == 0 && page < pages).then_some(page),
        });
        let near = place.map_or(0, |(_, _, _, near)| near);
        self.mail.set_place_lost(place.is_some() && found.is_none());
        let last = pages.saturating_sub(1);
        let fallback = if found.is_none() {
            let deleted_before = deleted_from_redo
                .and_then(|from_redo| self.lists.get(id).map(|edits| edit::multi::deleted_before_index(edits, near, from_redo)))
                .unwrap_or(0);
            near.saturating_sub(deleted_before)
        } else {
            near
        };
        if let Some(tab) = self.tabs.tab_mut(id) {
            tab.page = found.unwrap_or(fallback).min(last);
            tab.place_dirty = true;
        }
    }

    /// An edit list with nothing in it costs 8 bytes a page for nothing, and would hold the tab to the file's length as it was. One that's back at the file with steps to go back through stays until those are gone.
    fn drop_list_if_idle(&mut self, id: TabId) {
        if self.lists.get(id).is_some_and(|edits| !edits.is_edited() && !edits.has_history()) {
            self.let_go_of_list(id);
        }
    }

    /// A tab's list is done with: its journal goes, and any files kept for it.
    pub(crate) fn let_go_of_list(&mut self, id: TabId) {
        let prev_seq = self.lists.get(id).map_or(0, PageEdits::journal_seq);
        if let Some(list) = self.lists.remove(id) {
            // With one that a save said it kept and that hasn't been confirmed, which nothing else names.
            let kept: Vec<Box<Path>> = list
                .kept_sources()
                .map(|(_, added)| added.path.clone())
                .chain(list.keeping().filter(|kept| kept.kept).map(|kept| kept.path.clone()))
                .collect();
            self.journals.retire_kept(kept);
        }
        self.journals.mark_retired_through(id, prev_seq);
        self.journals.let_go_of_fresh(id);
        self.journals.retire(id);
    }

    /// A tab's list whole, wherever it is, for QA and a look: one on disk is read for this and stays there.
    pub fn list_record_anywhere(&self, id: TabId) -> Option<record::EditsRecord> {
        self.lists.edits_record(id).or_else(|| {
            self.lists.is_asleep(id).then_some(())?;
            Some(self.journals.history()?.read_list(self.journals.name_of(id)?)?.edits.to_record())
        })
    }

    /// Adds every page of another PDF at a position, as dropping it into the page view does. Only its facts are read.
    pub fn insert_pdf(&mut self, id: TabId, at: u32, path: &Path) -> Result<(), SessionError> {
        let to_read = self.tabs.confinement().to_read(path).ok_or(SessionError::OutsideQuietRun)?;
        let stamp = file_stamp(&to_read).ok();
        let facts = self.loader.load(&to_read).map_err(SessionError::Open)?;
        self.insert_pdf_with_facts(id, Author::Owner, at, path, &facts, stamp)
    }

    /// Adds another PDF's pages from facts already read, for a caller that reads the file without holding the session. A file only the renderer can read can't be added: Save couldn't write it.
    pub fn insert_pdf_with_facts(
        &mut self,
        id: TabId,
        by: Author,
        at: u32,
        path: &Path,
        facts: &DocFacts,
        stamp: Option<FileStamp>,
    ) -> Result<(), SessionError> {
        if !self.tabs.confinement().admits(path) {
            return Err(SessionError::OutsideQuietRun);
        }
        if facts.renderer_only {
            return Err(SessionError::RendererOnly);
        }
        if facts.is_doclang() {
            return Err(SessionError::DocLangReadOnly);
        }
        if facts.page_count == 0 {
            return Err(SessionError::Open(OpenError::NotPdf));
        }
        // Not protected, encrypted or not: a file that needs a password can't be added at all (the loader that read `facts` is given none, and refuses
        // it), so what's added opens for anyone, and its pages are no more private than the file (2026-11-13). A journal written before keeps its flag.
        self.edit_pages_as(id, by, |edits| edits.0.insert_pdf_noting(at, path, facts.page_count, stamp, false))
    }

    /// Where a page of a tab comes from now, counting unsaved edits. Zero-based.
    pub fn page_source(&self, id: TabId, position: u32) -> Option<PageSource> {
        let tab = self.tabs.tab(id)?;
        if self.lists.is_asleep(id) {
            return None;
        }
        let Some(edits) = self.lists.get(id) else {
            return (position < tab.page_count)
                .then(|| {
                    Some(PageSource {
                        path: self.tabs.path_of(id)?,
                        page: position,
                        quarter_turns: 0,
                        added: false,
                        expected: None,
                        blank_size: None,
                    })
                })
                .flatten();
        };
        let slot = *edits.slots().get(position as usize)?;
        match slot.source {
            0 => Some(PageSource {
                path: self.tabs.path_of(id)?,
                page: slot.page,
                quarter_turns: slot.quarter_turns,
                added: false,
                // Edits that don't fit the file name no version of it that can be current.
                expected: Some(tab.file.stamp.filter(|_| self.notices().fit(id).fits())),
                blank_size: None,
            }),
            source => {
                let added = edits.added_sources().get(usize::from(source) - 1)?;
                Some(PageSource {
                    path: added.path.to_path_buf(),
                    page: slot.page,
                    quarter_turns: slot.quarter_turns,
                    added: true,
                    expected: Some(added.stamp),
                    blank_size: added.blank,
                })
            }
        }
    }

    /// **The version of its file a save moved this tab on from,** while it's still on the version that save wrote: every page of that is a page that was shown before, as it was shown, in the same place. `None` once anything else has happened to the file.
    pub fn saved_from(&self, id: TabId) -> Option<FileStamp> {
        let now = self.tabs.own_stamp(id)?;
        self.saves.saved_from(id, now)
    }

    /// Reverses the last page edit. Returns false with nothing to undo.
    pub fn undo_edit(&mut self, id: TabId) -> bool {
        if self.saves.is_saving(id) || !self.sleeper().wake_list(id) {
            return false;
        }
        self.sleeper().touch(id);
        let place = self.place_of(id);
        let undone = self.lists.get_mut(id).is_some_and(PageEdits::undo);
        if undone {
            if self.journals.journaling() && self.tabs.withheld_from_agents(id) && self.lists.get(id).is_some_and(edit::text::has_any_or_history) {
                refresh_protected_text_journal(&mut self.lists, &mut self.journals, id);
            }
            self.after_change(
                id,
                Before {
                    deleted_from_redo: Some(true),
                    ..place
                },
            );
        }
        undone
    }

    /// [`Self::undo_edit`] for whoever's asking: an agent's can be refused, if it would push the owner's steps out of the history.
    pub fn undo_edit_as(&mut self, id: TabId, by: Author) -> Result<bool, SessionError> {
        self.step_back_or_on(id, by, true, PageEdits::try_undo)
    }

    /// Whether a tab's pages can be edited now: it's there, nothing refuses an edit of it (`edit_refused`: more than the renderer reads its file, and its edits aren't about a file known to be another), and its edits can be read. What greys out the panel's Rotate. Cheap: no list is woken for it.
    pub fn can_edit_pages(&self, id: TabId) -> bool {
        self.tabs
            .tab(id)
            .is_some_and(|tab| edit_refused(&self.notices(), tab).is_none() && !matches!(tab.file.notice(), Some(FileNotice::EditsUnreadable)))
    }

    /// The panel's Rotate, by the owner. Outside edit mode it turns every page together, as one step that one undo takes back; in edit mode, the page being read. Owner, 2026-11-07: "When not in edit mode rotate page will rotate all pages together (it still enables save to commit the adjustment). Usefull when there is a scan issue or similar, for a quick fix."
    pub fn rotate_from_panel(&mut self, id: TabId, quarter_turns: i32) -> Result<(), SessionError> {
        let page = self.tabs.tab(id).ok_or(SessionError::NoSuchTab)?.page;
        let one_page = self.viewing.edit_mode();
        self.edit_pages_as(id, Author::Owner, |edits| {
            if one_page {
                edits.rotate(page, 1, quarter_turns)
            } else {
                edits.rotate(0, edits.len(), quarter_turns)
            }
        })
    }

    /// [`Self::redo_edit`] for whoever's asking.
    pub fn redo_edit_as(&mut self, id: TabId, by: Author) -> Result<bool, SessionError> {
        self.step_back_or_on(id, by, false, PageEdits::try_redo)
    }

    fn step_back_or_on(&mut self, id: TabId, by: Author, is_undo: bool, step: fn(&mut PageEdits) -> Result<bool, EditError>) -> Result<bool, SessionError> {
        if self.saves.is_saving(id) {
            return Err(SessionError::Saving);
        }
        if !self.sleeper().wake_list(id) {
            return Err(SessionError::EditsUnreadable);
        }
        self.sleeper().touch(id);
        let place = self.place_of(id);
        let may_push_owner = self.lists.may_push_owner(by);
        let Some(edits) = self.lists.get_mut(id) else { return Ok(false) };
        let result = step(&mut edits.acting(by, may_push_owner));
        let stepped = result.map_err(SessionError::Edit)?;
        if stepped {
            if self.journals.journaling() && self.tabs.withheld_from_agents(id) && self.lists.get(id).is_some_and(edit::text::has_any_or_history) {
                refresh_protected_text_journal(&mut self.lists, &mut self.journals, id);
            }
            self.after_change(
                id,
                Before {
                    deleted_from_redo: Some(is_undo),
                    ..place
                },
            );
        }
        Ok(stepped)
    }

    /// Repeats the last undone page edit. Returns false with nothing to redo.
    pub fn redo_edit(&mut self, id: TabId) -> bool {
        if self.saves.is_saving(id) || !self.sleeper().wake_list(id) {
            return false;
        }
        self.sleeper().touch(id);
        let place = self.place_of(id);
        let redone = self.lists.get_mut(id).is_some_and(PageEdits::redo);
        if redone {
            if self.journals.journaling() && self.tabs.withheld_from_agents(id) && self.lists.get(id).is_some_and(edit::text::has_any_or_history) {
                refresh_protected_text_journal(&mut self.lists, &mut self.journals, id);
            }
            self.after_change(
                id,
                Before {
                    deleted_from_redo: Some(false),
                    ..place
                },
            );
        }
        redone
    }

    /// Throws away a tab's unsaved page edits, and its history with them.
    pub fn discard_edits(&mut self, id: TabId) {
        self.clear_history(id, ClearReason::Discard);
    }
}

/// Advances the journal sequence monotonically, discards any raw queued ops (which could include protected text
/// ops or desynced undo/redo ops), and schedules a fresh redacted checkpoint on disk.
pub(crate) fn refresh_protected_text_journal(lists: &mut Lists, journals: &mut Journals, id: TabId) {
    let floor = journals.seq_floor(id);
    if let Some(edits) = lists.get_mut(id) {
        if edits.journal_waiting().is_none() {
            edits.set_journal_seq(floor);
        }
        edits.history_starts_again();
        let seq = edits.journal_seq();
        journals.note_seq(id, seq);
        journals.start_fresh(id, seq, None);
    }
}

/// **Why a tab takes no new edit, whoever would make it,** or nothing: what [`Session::edit_pages_as`] refuses by and what [`Session::can_edit_pages`] greys
/// the controls by, so a control is never offered that the edit would refuse (review F3). Only the renderer reads its file, so its pages can't be
/// changed; or its edits are about a file known to be another ([`EditsFit::file_known_other`]), and a new one would be about pages it doesn't show.
fn edit_refused(notices: &crate::fit::Notices<'_>, tab: &TabRecord) -> Option<SessionError> {
    if tab.renderer_only {
        return Some(SessionError::RendererOnly);
    }
    if tab.is_doclang() {
        return Some(SessionError::DocLangReadOnly);
    }
    let fit = notices.fit_of(tab);
    fit.file_known_other().then_some(SessionError::EditsDontFit(fit))
}

/// Inserts pages from a private managed PDF package (copy/paste or duplicate), enforcing the per-document
/// [`crate::edit::multi::MAX_MANAGED_SOURCE_BYTES`] cap and confinement rules. `path` must already be resolved
/// outside the session lock so confinement verification performs zero syscalls under the lock. Free compartment
/// function so `impl Session` stays within its method ratchet.
pub fn insert_managed_pdf_with_facts<L: DocLoader>(
    session: &mut Session<L>,
    id: TabId,
    by: Author,
    at: u32,
    path: &Path,
    page_count: u32,
    stamp: Option<FileStamp>,
) -> Result<(), SessionError> {
    if !session.tabs.confinement().admits_resolved(path) {
        return Err(SessionError::OutsideQuietRun);
    }
    if page_count == 0 {
        return Err(SessionError::Open(OpenError::NotPdf));
    }
    session.edit_pages_as(id, by, |edits| {
        crate::edit::multi::insert_managed_pdf(edits.0, at, path, page_count, stamp, false)
    })
}
