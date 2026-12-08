//! Tiers: the warm cache, activating a tab and waking cold ones.

use super::*;

impl<L: DocLoader> Session<L> {
    pub fn tier(&self, id: TabId) -> Tier {
        if self.tabs.active() == Some(id) {
            Tier::Hot
        } else if self.warm.contains(id) {
            Tier::Warm
        } else {
            Tier::Cold
        }
    }

    /// The tab tapping this one would wake from cold, and its file, so that can be read with this session free: a file on a dead volume mustn't hold up everything else that asks about tabs.
    pub fn wake_for_tap(&mut self, id: TabId) -> Option<(TabId, PathBuf)> {
        let file = (self.tabs.active() != Some(id)).then(|| self.dormant().file_to_wake(id)).flatten()?;
        // A sleep file says all a read would, with nothing asked of the PDF.
        if self.sleeper().wake_from_sleep_file(file.0) {
            return None;
        }
        Some(file)
    }

    /// The same, for closing this tab: what becomes active next.
    pub fn wake_for_close(&mut self, id: TabId) -> Option<(TabId, PathBuf)> {
        if self.tabs.active() != Some(id) {
            return None;
        }
        let next = match self.pane_after(id) {
            Some(pane) => pane,
            None => {
                let index = self.tabs.position(id)?;
                self.tabs
                    .at(index + 1)
                    .or_else(|| index.checked_sub(1).and_then(|before| self.tabs.at(before)))?
                    .id
            }
        };
        self.file_to_wake_now(next)
    }

    /// The pane that's read next when the one being read leaves a comparison, by closing or a ⌘-click: the first of those left. `None` without a comparison, or one that ends with it.
    pub(crate) fn pane_after(&self, leaving: TabId) -> Option<TabId> {
        let comparison = self.comparison.as_ref()?;
        comparison
            .contains(leaving)
            .then(|| comparison.tabs.iter().copied().find(|tab| *tab != leaving))
            .flatten()
    }

    /// A cold tab's file to read ahead, unless its sleep file says all a read would.
    pub(crate) fn file_to_wake_now(&mut self, id: TabId) -> Option<(TabId, PathBuf)> {
        let file = self.dormant().file_to_wake(id)?;
        if self.sleeper().wake_from_sleep_file(file.0) {
            return None;
        }
        Some(file)
    }

    /// Makes a restored active tab what it says it is, once its file has been read. No tap, so its fold isn't touched.
    pub fn wake_active(&mut self) {
        if let Some(id) = self.tabs.active() {
            self.activate(id);
        }
    }

    pub(crate) fn activate(&mut self, id: TabId) {
        // Going to a tab that isn't side by side, by opening it, an agent's `goto`, or closing what was showing, shows it alone.
        if self.comparison.as_ref().is_some_and(|comparison| !comparison.contains(id)) {
            self.comparison = None;
        }
        // Only the tab on screen holds a generated list in memory. The rest are on disk, and a cold tab stays a cold tab's size.
        self.generated.keep_ready_only_for(id);
        self.sleeper().wake_list(id);
        leave_for(self, id);
        self.tabs.set_active(Some(id));
        if self.warm.bring_to_front(id) {
            return;
        }
        // Woken from cold: rebuild from disk, or from what was read ahead with the session free. If that fails, the tab stays and says why.
        let (loaded, stamp) = match self.warm.take_read(id) {
            Some(read) => read,
            None => {
                let stamp = self.tabs.path_of(id).and_then(|path| file_stamp(&path).ok());
                (self.tabs.path_of(id).ok_or(OpenError::NotFound).and_then(|path| self.loader.load(&path)), stamp)
            }
        };
        self.compare_read_with_edits(id, loaded.as_ref().ok().map(|facts| facts.page_count), stamp);
        // An edited tab's length is its edit list's, not the file's: added pages must stay reachable. A list still asleep, as one that couldn't be woken just
        // now, is no less the tab's edits: "not in memory" is never "none".
        let pages_with_edits = self.lists.pages(id);
        let mut replaced = None;
        let tab = self.tabs.tab_mut(id);
        match loaded {
            Ok(facts) => {
                if let Some(tab) = tab {
                    // With edits, the numbers in them go by the length the file had, as a changed file's isn't what they're about.
                    if pages_with_edits.is_none() {
                        tab.page_count = facts.page_count;
                    }
                    tab.page = tab.page.min(pages_with_edits.unwrap_or(facts.page_count).saturating_sub(1));
                    tab.problem = None;
                    tab.renderer_only = facts.renderer_only;
                    tab.file.encrypted = facts.encrypted;
                    tab.file.doclang = facts.is_doclang();
                    tab.place_dirty = true;
                    if matches!(tab.file.notice(), Some(FileNotice::Missing | FileNotice::NeedsPassword)) {
                        tab.file.set_notice(None);
                    }
                    // With edits, the numbers in them are about the version they were made on, and that must stay known.
                    if pages_with_edits.is_none() {
                        replaced = tab.file.stamp.filter(|known| stamp.is_some_and(|now| !known.same_contents(now)));
                        tab.file.take_version(stamp);
                    }
                }
                // Another version of the file than the sleep file's about, which won't be read again.
                if let (Some(known), Some(path)) = (replaced, self.tabs.named_path(id)) {
                    self.journals.retire_name(record::sleep_file_name(known, &path).into());
                }
                self.remember_warm(id, Arc::new(facts.toc));
            }
            Err(problem) => {
                if let Some(tab) = tab {
                    tab.problem = Some(problem);
                    // A password is never kept, so a protected file asks again, and says that's why.
                    if problem == OpenError::PasswordNeeded {
                        tab.file.set_notice(Some(FileNotice::NeedsPassword));
                    }
                }
            }
        }
    }

    /// **What a wake read, against what the tab's list is about** (`pages` and `read` are the file's length and stamp as read). Only history, made on another
    /// version than what was read, doesn't apply to it and goes. Unsaved edits are never let go for it, as a file changing never takes a person's edits: the tab
    /// knows they don't fit ([`fit::Notices::fit`]), and nothing is written. Where the version they were made on is still known it stays their stamp, so putting it
    /// back makes them fit again; where it isn't, the stamp goes, so nothing takes this file as theirs. A list still asleep (its journal couldn't be read just
    /// now) is compared by what's kept of it: the length the file had isn't, so only another version is found, never another length.
    fn compare_read_with_edits(&mut self, id: TabId, pages: Option<u32>, read: Option<FileStamp>) {
        let (Some(pages), Some(read), Some(summary)) = (pages, read, self.lists.summary(id)) else {
            return;
        };
        let (edited, list_pages) = (summary.edited, self.lists.get(id).map(PageEdits::file_pages));
        let Some(own) = self.tabs.tab(id).map(|tab| tab.file.stamp) else { return };
        // Under unsaved edits another file in its place is another version whatever its size and time; with none, as before the page matcher.
        let other_version = own.is_some_and(|own| if edited { fit::another_version(own, read) } else { !own.same_contents(read) });
        // The file at the list's own stamp is another length than the list says, so the list isn't about what was read: the file was replaced between its stamp
        // and its read, an edit landed between a change being noticed and the read, or a journal says what isn't so.
        let other_length = own == Some(read) && list_pages.is_some_and(|list_pages| list_pages != pages);
        if !edited {
            // Only history, about another version than what was read or another length: its steps don't apply to this, whichever way it's noticed, and it
            // goes. Nothing unsaved was there, so nothing says any was kept: the file changed, if a look says so, or else undo can't go back as far.
            if other_version || other_length {
                let replaced = other_version
                    || self
                        .tabs
                        .path_of(id)
                        .and_then(|path| file_stamp(&path).ok())
                        .is_some_and(|now| !now.same_contents(read));
                self.clear_history(id, ClearReason::FileChanged);
                if let Some(tab) = self.tabs.tab_mut(id) {
                    tab.file
                        .set_notice(Some(if replaced { FileNotice::Changed } else { FileNotice::HistoryRolledOff }));
                }
            }
            return;
        }
        let Some(tab) = self.tabs.tab(id) else { return };
        let heard_changed = matches!(tab.file.notice(), Some(FileNotice::Changed)) || tab.file.elsewhere().is_some_and(|elsewhere| elsewhere.file_changed);
        let length_differs = list_pages.is_some_and(|list_pages| list_pages != pages);
        let elsewhere = if other_version || own.is_none() {
            // Another version than the edits' own, or edits that name none: what's held is of this one.
            Some((own, read, Some(pages), heard_changed || other_version, length_differs))
        } else if other_length {
            // Replaced mid-read, the stamp is still the version the edits were made on, and a stat, in this one rare case, says so. Otherwise the stamp is the
            // file's as it is, which the edits aren't about, and it goes. The file's said to have changed only where that's known.
            match self
                .tabs
                .path_of(id)
                .and_then(|path| file_stamp(&path).ok())
                .filter(|now| !now.same_contents(read))
            {
                Some(now) => Some((own, now, None, true, true)),
                None => Some((None, read, Some(pages), heard_changed, true)),
            }
        } else {
            None
        };
        let Some(tab) = self.tabs.tab_mut(id) else { return };
        match elsewhere {
            Some((stamp, seen, seen_pages, file_changed, other_length)) => {
                tab.file.stamp = stamp;
                tab.file.set_elsewhere(Some(fit::Elsewhere {
                    seen: Some(seen),
                    seen_pages,
                    file_changed,
                    other_length,
                }));
                if file_changed {
                    tab.file.set_notice(Some(FileNotice::Changed));
                }
            }
            // The version the edits were made on, at their length, as when it's been put back since a look: they fit it.
            None if tab.file.elsewhere().is_some() => {
                tab.file.set_elsewhere(None);
                if matches!(tab.file.notice(), Some(FileNotice::Changed)) {
                    tab.file.set_notice(None);
                }
            }
            None => {}
        }
        // Another version than the edits' own, which is known: they may follow their pages into it (the page matcher, [`crate::version_change`]).
        if let Some((Some(_), seen, Some(_), true, _)) = elsewhere
            && let Some(list) = self.lists.get_mut(id)
        {
            edit::identity::may_follow(list, seen);
        }
    }

    pub(crate) fn remember_warm(&mut self, id: TabId, toc: Arc<Toc>) {
        if let Some(tab) = self.tabs.tab_mut(id) {
            tab.contents_verdict = recto_core::verdict::judge(&toc, tab.page_count);
        }
        // Warm again, it's not on its way to a sleep file any more: a tab is warm, cold with a sleep file on its way, or cold, never two at once.
        self.dormancy.not_leaving(id);
        // The least recent's gone cold, so what its sleep file needs is kept long enough to write that.
        let dormancy = &mut self.dormancy;
        self.warm.push(id, toc, |left| dormancy.note_left(left));
    }
}

/// **The tab showing is left for `id`:** what it said on the way past has been said, and goes (a moved or changed file with nothing riding on it, a
/// changed file whose tab's edits fit the version it shows, a history that rolled off, edits that followed their file, which are then told). The one statement of leaving a tab: going to another
/// ([`Session::activate`], by a tap, an agent's `goto` or `tap`, a file open already, the next tab or pane after a close) and opening another file
/// ([`Session::open_with_facts`]). Not a leaving: closing the tab showing (it's gone, and its news with it), and a restore (a session replaced, with
/// nothing in it shown yet). A function of the session's, not a method: `Session` is held to its method count.
pub(crate) fn leave_for<L: DocLoader>(session: &mut Session<L>, id: TabId) {
    let Some(left) = session.tabs.active().filter(|left| *left != id) else {
        return;
    };
    let clean = !session.lists.has_list(left);
    // A change of the file is news like a clean tab's when what the tab has fits the version it shows (review S1): it goes on the way past. Only once
    // that version has been read in (the tab is warm): heard and not read yet, "changed" is what the read goes by to know edits made meanwhile were made
    // on the version before (`compare_read_with_edits`).
    // Asked only of a tab with a list, which is the rare one: a tap at a thousand tabs searches them no more than it did (`per_tab_work`).
    let fits = !clean
        && session.warm.contains(left)
        && session
            .tabs
            .tab(left)
            .is_some_and(|tab| matches!(tab.file.notice(), Some(FileNotice::Changed)) && session.notices().fit_of(tab).fits());
    session.sleeper().touch(left);
    if let Some(tab) = session.tabs.tab_mut(left)
        && ((clean && matches!(tab.file.notice(), Some(FileNotice::Moved { .. } | FileNotice::Changed)))
            || (fits && matches!(tab.file.notice(), Some(FileNotice::Changed)))
            || matches!(tab.file.notice(), Some(FileNotice::HistoryRolledOff | FileNotice::EditsFollowed { .. })))
    {
        let followed = matches!(tab.file.notice(), Some(FileNotice::EditsFollowed { .. }));
        tab.file.set_notice(None);
        if followed {
            crate::version_change::told(session, left);
        }
    }
}
