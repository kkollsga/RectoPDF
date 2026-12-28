//! The edit lists of tabs: those in memory, those gone to disk with only their summary kept, those that couldn't be read back, and whether an agent's at Full. What's saved of a tab, and whose an edit is, is decided from here (rule 5): the answers that need a list in memory and one asleep alike are these.

use crate::TabId;
use crate::edit::{Author, PageEdits};
use crate::record::{self, EditsSummary};
use std::collections::HashMap;

/// Heap-boxed per-tab revision tracking (allocated lazily on first edit/restore so `Session` stays within its
/// inline size budget and clean/cold tabs allocate zero bytes).
#[derive(Default)]
struct TabRevisions {
    restore_gen: u64,
    next_rev: u64,
    by_tab: HashMap<TabId, u64>,
}

/// Every tab's list of edits, in memory or gone to disk. What's public here reads a list, or says whether an agent's at Full; what puts a list in, takes one
/// out, puts it to sleep or wakes it stays the crate's, as the journals, the saves and the tabs hold something of every list.
pub struct Lists {
    /// Only for tabs with page edits. A tab with none costs nothing here.
    edits: HashMap<TabId, PageEdits>,
    /// Lists that couldn't be read back, to try again, and whose tab says so meanwhile.
    wake_failed: Vec<TabId>,
    /// Lists that have gone to disk, SPEC decision 25: all there is of them in memory is what a look at the tab needs, a cold tab's cost. Woken by [`crate::Sleeper::wake_list`] from their journal.
    asleep: HashMap<TabId, EditsSummary>,
    /// An agent is acting at Full, so losing the owner's history is the holder's call. Set for each command.
    agent_at_full: bool,
    /// Per-tab structural revision & restore generation, lazily boxed (8 bytes inline).
    revisions: Option<Box<TabRevisions>>,
}

impl Lists {
    /// No lists. The crate's: see [`crate::parts::PartMut`].
    pub(crate) fn new() -> Self {
        Self {
            edits: HashMap::new(),
            wake_failed: Vec::new(),
            asleep: HashMap::new(),
            agent_at_full: false,
            revisions: None,
        }
    }

    /// Target-specific structural revision `(restore_gen, tab_rev)` covering edit-list creation,
    /// replacement, discard, sleep, wake, and session restore without cross-tab invalidation.
    pub fn tab_revision(&self, id: TabId) -> (u64, u64) {
        match &self.revisions {
            None => (0, 0),
            Some(rev) => (rev.restore_gen, rev.by_tab.get(&id).copied().unwrap_or(0)),
        }
    }

    fn bump_tab(&mut self, id: TabId) {
        let rev = self.revisions.get_or_insert_with(Box::default);
        rev.next_rev = rev.next_rev.wrapping_add(1);
        rev.by_tab.insert(id, rev.next_rev);
    }

    /// **A tab's list, if it's in memory, which isn't the same as whether it has edits:** `None` for a tab with no list *and* for one whose list is
    /// asleep on disk ([`Self::is_asleep`]), edited or not. A caller asking whether there are edits, unsaved changes or the owner's steps asks
    /// [`Self::is_edited`], [`Self::summary`] or [`Self::holds_owner_edits`], which answer for a list wherever it is; one reading the pages wakes the list
    /// first (`Sleeper::wake_list`), as every agent command about a tab does.
    pub fn get(&self, id: TabId) -> Option<&PageEdits> {
        self.edits.get(&id)
    }

    /// **How a tab's pages are ordered now, as far as that's known,** for whatever maps the file's page numbers to positions (labels, the go-to field,
    /// a link, the contents): the file's own order with no list, the list's, or not known while it's asleep (a wake that failed), when nothing may be
    /// read from the file's numbers, as [`Self::get`]'s `None` would have it.
    pub(crate) fn order(&self, id: TabId) -> Order<'_> {
        match self.edits.get(&id) {
            Some(edits) => Order::Edited(edits),
            None if self.asleep.contains_key(&id) => Order::Unknown,
            None => Order::File,
        }
    }

    pub(crate) fn get_mut(&mut self, id: TabId) -> Option<&mut PageEdits> {
        self.edits.get_mut(&id)
    }

    /// Whether a tab's list is in memory.
    pub(crate) fn contains(&self, id: TabId) -> bool {
        self.edits.contains_key(&id)
    }

    pub(crate) fn insert(&mut self, id: TabId, list: PageEdits) {
        self.bump_tab(id);
        self.edits.insert(id, list);
    }

    pub(crate) fn remove(&mut self, id: TabId) -> Option<PageEdits> {
        let removed = self.edits.remove(&id);
        if removed.is_some() {
            self.bump_tab(id);
        }
        removed
    }

    /// Retires a permanently closed tab's revision entry so closed tabs never accumulate entries over a long
    /// session (tab IDs are monotonic and never reused until `restore`, which bumps `restore_gen`).
    pub(crate) fn retire_tab(&mut self, id: TabId) {
        if let Some(rev) = self.revisions.as_deref_mut() {
            rev.by_tab.remove(&id);
        }
    }

    /// A tab's list, made for a file of this many pages if it has none.
    pub(crate) fn get_or_new(&mut self, id: TabId, page_count: u32) -> &mut PageEdits {
        if !self.edits.contains_key(&id) {
            self.bump_tab(id);
            self.edits.insert(id, PageEdits::new(page_count));
        }
        self.edits.get_mut(&id).expect("just inserted")
    }

    /// Every tab with a list in memory.
    pub(crate) fn ids(&self) -> impl Iterator<Item = TabId> + '_ {
        self.edits.keys().copied()
    }

    /// Every list in memory, by its tab.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&TabId, &PageEdits)> {
        self.edits.iter()
    }

    /// How many lists are in memory.
    #[cfg(test)]
    pub(crate) fn in_memory(&self) -> usize {
        self.edits.len()
    }

    /// Whether a tab has a list of edits, in memory or on disk.
    pub(crate) fn has_list(&self, id: TabId) -> bool {
        self.edits.contains_key(&id) || self.asleep.contains_key(&id)
    }

    /// Whether a tab has unsaved changes.
    pub fn is_edited(&self, id: TabId) -> bool {
        self.edits.get(&id).is_some_and(PageEdits::is_edited) || self.asleep.get(&id).is_some_and(|summary| summary.edited)
    }

    /// **How many tabs have unsaved changes,** by [`Self::is_edited`], the read the close and quit rules go by: a list asleep counts by its summary,
    /// and a list in memory with every step undone doesn't count. What `session save` says as `edited_tabs`, for every host.
    pub fn edited_tabs(&self) -> usize {
        self.edits.values().filter(|list| list.is_edited()).count() + self.asleep.values().filter(|summary| summary.edited).count()
    }

    /// Whether saving this tab's edits writes the file anew.
    pub fn needs_rewrite(&self, id: TabId) -> bool {
        match self.edits.get(&id) {
            Some(list) => list.rewrites(),
            None => self.asleep.get(&id).is_some_and(|summary| summary.edited && summary.rewrites),
        }
    }

    /// Whether the owner's edits on this tab have been undone and can still be redone.
    pub fn has_undone_owner_steps(&self, id: TabId) -> bool {
        self.edits.get(&id).is_some_and(PageEdits::owner_steps_undone) || self.asleep.get(&id).is_some_and(|summary| summary.owner_steps_undone)
    }

    /// Whether there's a step to undo and one to redo, wherever its list is.
    pub fn undo_and_redo(&self, id: TabId) -> (bool, bool) {
        self.edits
            .get(&id)
            .map(|list| (list.can_undo(), list.can_redo()))
            .or_else(|| self.asleep.get(&id).map(|summary| (summary.undo > 0, summary.redo > 0)))
            .unwrap_or((false, false))
    }

    /// Whether any list holds the owner's unsaved edits or their history.
    pub fn holds_owner_edits(&self) -> bool {
        self.edits.values().any(PageEdits::holds_owner_edits) || self.asleep.values().any(|summary| summary.holds_owner_edits)
    }

    /// How many pages a tab's list has, wherever it is.
    pub(crate) fn pages(&self, id: TabId) -> Option<u32> {
        self.edits
            .get(&id)
            .map(PageEdits::len)
            .or_else(|| self.asleep.get(&id).map(|summary| summary.pages))
    }

    /// What's kept of a tab's list for a look without opening it, wherever it is.
    pub fn summary(&self, id: TabId) -> Option<EditsSummary> {
        self.edits.get(&id).map(PageEdits::summary).or_else(|| self.asleep.get(&id).copied())
    }

    /// Whether a tab's list is on disk now.
    pub fn is_asleep(&self, id: TabId) -> bool {
        self.asleep.contains_key(&id)
    }

    /// What's known of a list that's on disk.
    pub(crate) fn asleep_summary(&self, id: TabId) -> Option<EditsSummary> {
        self.asleep.get(&id).copied()
    }

    /// Every list on disk, by its tab.
    pub(crate) fn asleep(&self) -> impl Iterator<Item = (&TabId, &EditsSummary)> {
        self.asleep.iter()
    }

    /// A tab's list goes to disk, with only its summary kept here. Says whether it had one in memory.
    pub(crate) fn put_to_sleep(&mut self, id: TabId) -> bool {
        let Some(list) = self.edits.remove(&id) else { return false };
        self.asleep.insert(id, list.summary());
        self.bump_tab(id);
        true
    }

    /// A list on disk was read back as this. Says whether its tab had been told it couldn't be.
    pub(crate) fn woken(&mut self, id: TabId, list: PageEdits) -> bool {
        self.asleep.remove(&id);
        self.edits.insert(id, list);
        self.bump_tab(id);
        let said_unreadable = self.wake_failed.contains(&id);
        self.wake_failed.retain(|failed| *failed != id);
        said_unreadable
    }

    /// A list on disk couldn't be read back, to be tried again.
    pub(crate) fn wake_failed(&mut self, id: TabId) {
        if !self.wake_failed.contains(&id) {
            self.wake_failed.push(id);
        }
    }

    /// A list on disk is given up on, and that it couldn't be read with it.
    pub(crate) fn forget_asleep(&mut self, id: TabId) {
        if self.asleep.remove(&id).is_some() {
            self.bump_tab(id);
        }
        self.wake_failed.retain(|failed| *failed != id);
    }

    /// A restore: no tab has a list till the record says. Who an agent's acting as stays, as it's set for each command.
    pub(crate) fn restored(&mut self) {
        self.edits.clear();
        self.asleep.clear();
        self.wake_failed.clear();
        let rev = self.revisions.get_or_insert_with(Box::default);
        rev.by_tab.clear();
        rev.restore_gen = rev.restore_gen.wrapping_add(1);
    }

    /// Whether an edit by this author may push the owner's steps out of the history: an agent's, at Full.
    pub(crate) fn may_push_owner(&self, by: Author) -> bool {
        by == Author::Agent && self.agent_at_full
    }

    /// Every part that holds something of this tab, by name.
    #[cfg(test)]
    pub(crate) fn holding(&self, id: TabId) -> [(&'static str, bool); 3] {
        [
            ("edits", self.edits.contains_key(&id)),
            ("asleep", self.asleep.contains_key(&id)),
            ("wake_failed", self.wake_failed.contains(&id)),
        ]
    }

    /// The file's pages this tab's history can put back, ascending: what a save keeps a copy of. Nothing for a tab without a history.
    pub fn own_pages_needed(&self, id: TabId) -> Vec<u32> {
        self.get(id).map(PageEdits::own_pages_needed).unwrap_or_default()
    }

    /// What a tab's pictures are about, as the session has it, for telling if a sleep file's are.
    pub fn list_mark(&self, id: TabId) -> u64 {
        self.get(id).map_or(0, PageEdits::order_mark)
    }

    /// A tab's edits whole, as QA reads them and for a journal's checkpoint.
    pub fn edits_record(&self, id: TabId) -> Option<record::EditsRecord> {
        self.get(id).map(PageEdits::to_record)
    }
}

/// What a caller outside the crate may change of the lists: only who the next edits are by. A list goes in, out, to sleep or wakes with the session.
impl crate::parts::PartMut<'_, Lists> {
    /// An agent's next edits are at Full, where the owner's history can be pushed out, or not.
    pub fn set_agent_at_full(&mut self, full: bool) {
        self.0.agent_at_full = full;
    }
}

/// How a tab's pages are ordered now: [`Lists::order`].
#[derive(Clone, Copy)]
pub(crate) enum Order<'a> {
    /// No list: position is the file's page.
    File,
    /// As its list has them.
    Edited(&'a PageEdits),
    /// Its list is asleep and couldn't be read: no position can be had from a file's page, or a page from a position.
    Unknown,
}
