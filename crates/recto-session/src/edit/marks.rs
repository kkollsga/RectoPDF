//! **Highlights made as edits** (SPEC section 6, Annotations; R4.3): what's held of each, the steps that add and take them away, and their records.
//!
//! A highlight belongs to a page by what the page is, `(source, page in that source)` as a [`super::PageSlot`] says, never by its position, so it follows
//! its page through moves and turns, and one on a deleted page is still there to come back with an undo. Its rectangles are in the page's frame as
//! `recto select` gives them: points from the page's top left, y down, past its crop and turned by the file's own `/Rotate`, before any turn an edit adds.
//! What a save writes is worked out from these by `recto_core::annotate`, which has the page in hand.
//!
//! **What it costs.** A tab with none has no list at all (no `PageEdits`), and a list with none holds one empty `Vec`. A highlight is a [`Mark`] of 32
//! bytes plus 16 a line rectangle, boxed in a step only while its step is in the history.
//!
//! **What may be in it,** for a list made from a hostile journal as much as from a person's selection: at most [`MAX_MARKS`] a document,
//! [`MAX_MARK_RECTS`] rectangles each and [`MAX_MARK_LINES`] in all, every edge finite and within [`MAX_EDGE`] points. A step names a highlight by
//! its number, and one that names nothing does nothing, so no record can make a step that panics.
//!
//! **A highlight already in the file** (review of R4.3, S2) is taken out as an edit too: a [`FileMark`] names it by its page, its place in the
//! page's `/Annots` and its `/Rect`, and holds its lines for the history. While unsaved it's hidden ([`Marks::hidden`], keys only: the worker that
//! draws the page leaves it out), and the next save takes it out of the file by a rewrite. Undo puts it back. The history goes on past that save
//! (`saved`): a highlight a save wrote is then a file's highlight, so undoing it takes it out of the file.

use super::Author;
use super::instances::{self, PageInstanceId};
use crate::record::{AddedRecord, AuthorName};
use serde::{Deserialize, Serialize};

mod saved;
pub use saved::{SaveMarks, SavedMarks, drops_owner_steps};
pub(super) use saved::{saved, settle};

/// Most highlights one document may hold as unsaved edits. Far past a person's, and what keeps a hostile journal's list small.
pub const MAX_MARKS: usize = 10_000;
/// Most rectangles one highlight may have: a line each, and `recto select` gives at most 32 pages of them. The save's own limit.
pub const MAX_MARK_RECTS: usize = recto_core::save::MAX_RECTS;
/// Most rectangles a document's unsaved highlights may have in all (review of R4.3): 4 MiB of them, where [`MAX_MARKS`] of [`MAX_MARK_RECTS`] each
/// would be 640 MiB.
pub const MAX_MARK_LINES: usize = 256 * 1024;
/// Largest edge, in points: the save's own limit. PDF's own limit on a page is 14,400 points; past this a rectangle is nonsense.
pub const MAX_EDGE: f32 = recto_core::save::MAX_EDGE;
/// Most highlights of the file one document may hold taken out and unsaved: what one save takes out.
pub const MAX_HIDDEN: usize = recto_core::save::MAX_GONE;
/// Largest place in a page's `/Annots` a removal may name: far past any real page's list.
pub const MAX_FILE_INDEX: u32 = 1 << 20;

/// One line of a highlight, in the page's frame (see the module's notes).
// size: 16 bytes, held per line of each highlight.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarkRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Every rectangle held is [`MarkRect::is_sound`], finite, and JSON can't say NaN, so equality is an equivalence for the records that hold them.
impl Eq for MarkRect {}

impl MarkRect {
    /// Finite, of some area, and inside the bounds any page could have.
    pub fn is_sound(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|edge| edge.is_finite() && edge.abs() <= MAX_EDGE)
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// **A highlight in the file, as a removal names it:** which PDF (only the tab's own, 0, is ever taken out), its page there, its place in that
/// page's `/Annots`, and its `/Rect` as the file has it, `[left, bottom, right, top]`. What's held for each one hidden.
// size: 28 bytes, asserted by `a_mark_stays_small`. Held per file highlight taken out and unsaved, at most MAX_HIDDEN.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileKey {
    pub source: u16,
    pub page: u32,
    pub index: u32,
    pub rect: [f32; 4],
}

/// Every key held is [`FileKey::is_sound`], so equality is an equivalence.
impl Eq for FileKey {}

impl FileKey {
    /// Of the tab's own file, at a place in a list, and a rectangle with finite edges inside any page's bounds.
    pub fn is_sound(&self) -> bool {
        self.source == 0 && self.index <= MAX_FILE_INDEX && self.rect.iter().all(|edge| edge.is_finite() && edge.abs() <= MAX_EDGE)
    }
}

/// **A file's highlight taken out, as a step of the history holds it:** its key, and its lines in the page's frame (as `recto highlights` gives
/// them), so that once a save has taken it out of the file for good, undoing that puts it back as a new highlight where it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMark {
    pub key: FileKey,
    pub rects: Box<[MarkRect]>,
}

impl FileMark {
    fn held_bytes(&self) -> usize {
        size_of::<Self>() + size_of_val::<[MarkRect]>(&self.rects)
    }

    fn is_sound(&self) -> bool {
        self.key.is_sound() && !self.rects.is_empty() && self.rects.len() <= MAX_MARK_RECTS && self.rects.iter().all(|rect| rect.is_sound())
    }

    pub fn to_record(&self) -> FileMarkRecord {
        FileMarkRecord {
            key: self.key,
            rects: self.rects.to_vec(),
        }
    }

    pub fn from_record(record: &FileMarkRecord) -> Option<Self> {
        let mark = Self {
            key: record.key,
            rects: record.rects.clone().into_boxed_slice(),
        };
        mark.is_sound().then_some(mark)
    }
}

/// A file's highlight as a record holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMarkRecord {
    pub key: FileKey,
    #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARK_RECTS>")]
    pub rects: Vec<MarkRect>,
}

impl FileMarkRecord {
    /// Sound, and on a page the file has.
    pub fn fits(&self, file_pages: u32) -> bool {
        self.key.page < file_pages && FileMark::from_record(self).is_some()
    }
}

/// A highlight held as an edit.
// size: asserted <= 32 by `a_mark_stays_small`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// Its number in this list, which the commands name it by. Never reused while the list lives.
    pub id: u32,
    /// 0 is the tab's own PDF; others are added PDFs, as a page slot says.
    pub source: u16,
    /// Zero-based, in that PDF.
    pub page: u32,
    /// Logical page-instance identity of the slot this highlight belongs to (`None` only for legacy v2 records/ops without instance identity).
    pub instance: Option<PageInstanceId>,
    pub rects: Box<[MarkRect]>,
    pub by: Author,
}

impl Mark {
    /// What it holds beyond its own size.
    fn held_bytes(&self) -> usize {
        size_of::<Self>() + size_of_val::<[MarkRect]>(&self.rects)
    }

    fn is_sound(&self) -> bool {
        self.instance.is_none_or(PageInstanceId::is_valid)
            && !self.rects.is_empty()
            && self.rects.len() <= MAX_MARK_RECTS
            && self.rects.iter().all(|rect| rect.is_sound())
    }

    pub fn to_record(&self) -> MarkRecord {
        MarkRecord {
            id: self.id,
            source: self.source,
            page: self.page,
            instance: self.instance,
            rects: self.rects.to_vec(),
            by: self.by.into(),
        }
    }

    /// A highlight from a record, or nothing if what it says can't be one.
    pub fn from_record(record: &MarkRecord) -> Option<Self> {
        let mark = Self {
            id: record.id,
            source: record.source,
            page: record.page,
            instance: record.instance,
            rects: record.rects.clone().into_boxed_slice(),
            by: record.by.into(),
        };
        mark.is_sound().then_some(mark)
    }
}

/// One page's part of a highlight being made: which page, by what it is, its logical instance (when present), and its lines there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkPage {
    pub source: u16,
    pub page: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<PageInstanceId>,
    #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARK_RECTS>")]
    pub rects: Vec<MarkRect>,
}

/// What's asked of a document's highlights: one made, on one page or across several as a selection runs over them, which is one step, as one ⌘Z
/// takes it back whole; or some made as edits taken away by their numbers, as one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkChange {
    Add {
        pages: Vec<MarkPage>,
    },
    Remove {
        ids: Vec<u32>,
    },
    /// Highlights of the tab's own file taken out, with any made as edits, as one step (review of R4.3, S2).
    RemoveFile {
        files: Vec<FileMark>,
        ids: Vec<u32>,
    },
}

/// Most pages one highlight runs over: more than `recto select` gives rectangles for (32).
pub const MAX_MARK_PAGES: usize = 64;

/// File highlights hidden, and highlights made as edits taken away, as one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hide {
    pub(super) files: Box<[FileMark]>,
    pub(super) ids: Box<[u32]>,
}

/// File highlights shown again, and highlights made as edits put back, as one step: a [`Hide`]'s inverse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Unhide {
    pub(super) files: Box<[FileMark]>,
    pub(super) marks: Box<[Mark]>,
}

/// A step of the history about highlights, and how to reverse it. Boxed, so a step of the history stays small.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MarkStep {
    Add(Box<[Mark]>),
    Remove(Box<[u32]>),
    RemoveFile(Box<Hide>),
    RestoreFile(Box<Unhide>),
}

impl MarkStep {
    /// What it holds beyond its own size.
    pub(super) fn held_bytes(&self) -> usize {
        let files = |files: &[FileMark]| files.iter().map(FileMark::held_bytes).sum::<usize>();
        match self {
            Self::Add(marks) => marks.iter().map(Mark::held_bytes).sum(),
            Self::Remove(ids) => size_of_val::<[u32]>(ids),
            Self::RemoveFile(hide) => size_of::<Hide>() + files(&hide.files) + size_of_val::<[u32]>(&hide.ids),
            Self::RestoreFile(back) => size_of::<Unhide>() + files(&back.files) + back.marks.iter().map(Mark::held_bytes).sum::<usize>(),
        }
    }

    /// What its inverse will hold, from the highlights it acts on: a removal's is the highlights it takes, an addition's their numbers. The same
    /// sum [`Self::held_bytes`] makes of the inverse once it's applied.
    pub(super) fn inverse_held_bytes(&self, marks: &Marks) -> usize {
        let files = |files: &[FileMark], hidden: bool| {
            files
                .iter()
                .filter(|file| marks.hidden.contains(&file.key) == hidden)
                .map(FileMark::held_bytes)
                .sum::<usize>()
        };
        match self {
            Self::Add(added) => size_of::<u32>() * added.iter().filter(|mark| marks.get(mark.id).is_none()).count(),
            Self::Remove(ids) => ids.iter().filter_map(|id| marks.get(*id)).map(Mark::held_bytes).sum(),
            Self::RemoveFile(hide) => {
                size_of::<Unhide>() + files(&hide.files, false) + hide.ids.iter().filter_map(|id| marks.get(*id)).map(Mark::held_bytes).sum::<usize>()
            }
            Self::RestoreFile(back) => {
                size_of::<Hide>() + files(&back.files, true) + size_of::<u32>() * back.marks.iter().filter(|mark| marks.get(mark.id).is_none()).count()
            }
        }
    }

    pub(super) fn to_record(&self) -> MarkStepRecord {
        let files = |files: &[FileMark]| files.iter().map(FileMark::to_record).collect();
        match self {
            Self::Add(marks) => MarkStepRecord::Add(marks.iter().map(Mark::to_record).collect()),
            Self::Remove(ids) => MarkStepRecord::Remove(ids.to_vec()),
            Self::RemoveFile(hide) => MarkStepRecord::RemoveFile {
                files: files(&hide.files),
                ids: hide.ids.to_vec(),
            },
            Self::RestoreFile(back) => MarkStepRecord::RestoreFile {
                files: files(&back.files),
                marks: back.marks.iter().map(Mark::to_record).collect(),
            },
        }
    }

    /// From a record already checked by [`MarkStepRecord::fits`]; a highlight in it that can't be one is left out.
    pub(super) fn from_record(record: &MarkStepRecord) -> Self {
        let files = |files: &[FileMarkRecord]| files.iter().filter_map(FileMark::from_record).collect();
        match record {
            MarkStepRecord::Add(marks) => Self::Add(marks.iter().filter_map(Mark::from_record).collect()),
            MarkStepRecord::Remove(ids) => Self::Remove(ids.clone().into_boxed_slice()),
            MarkStepRecord::RemoveFile { files: of, ids } => Self::RemoveFile(Box::new(Hide {
                files: files(of),
                ids: ids.clone().into_boxed_slice(),
            })),
            MarkStepRecord::RestoreFile { files: of, marks } => Self::RestoreFile(Box::new(Unhide {
                files: files(of),
                marks: marks.iter().filter_map(Mark::from_record).collect(),
            })),
        }
    }

    /// The highlights it brings back, for what's kept of their sources and numbers.
    pub(super) fn adds(&self) -> &[Mark] {
        match self {
            Self::Add(marks) => marks,
            Self::RestoreFile(back) => &back.marks,
            Self::Remove(_) | Self::RemoveFile(_) => &[],
        }
    }

    pub(super) fn adds_mut(&mut self) -> &mut [Mark] {
        match self {
            Self::Add(marks) => marks,
            Self::RestoreFile(back) => &mut back.marks,
            Self::Remove(_) | Self::RemoveFile(_) => &mut [],
        }
    }

    /// The file's highlights it hides or shows again.
    pub(super) fn files(&self) -> &[FileMark] {
        match self {
            Self::RemoveFile(hide) => &hide.files,
            Self::RestoreFile(back) => &back.files,
            Self::Add(_) | Self::Remove(_) => &[],
        }
    }
}

/// A document's highlights made as edits, in the order they were made, and the file's own taken out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Marks {
    list: Vec<Mark>,
    /// The next number given.
    next_id: u32,
    /// The file's highlights taken out and not yet saved: what the worker that draws the page leaves out, and the next save takes out of the file.
    hidden: Vec<FileKey>,
    /// Rectangles the list's highlights have in all, against [`MAX_MARK_LINES`].
    lines: usize,
    /// Some highlight in the list is on a page the document has: worked out as the pages change ([`settle`]). One on a page that was deleted is kept
    /// to come back with it, and isn't something to save.
    shown: bool,
    /// A tick of the whole process's, taken at every change to the list, what's hidden or the pages they're on, so what's made from them can tell
    /// it's out of date without comparing them, whichever list it was made from ([`tick`]).
    changes: u64,
}

static TICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A number no change to any list has had before: one list's state can't be taken for another's, even one made again in its place.
pub(super) fn tick() -> u64 {
    TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The caps a list is held to, set small by tests.
#[derive(Clone, Copy)]
struct Caps {
    marks: usize,
    lines: usize,
    hidden: usize,
}

const CAPS: Caps = Caps {
    marks: MAX_MARKS,
    lines: MAX_MARK_LINES,
    hidden: MAX_HIDDEN,
};

impl Marks {
    /// No highlight made as an edit, and none of the file's taken out.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty() && self.hidden.is_empty()
    }

    /// Whether anything here is something to save: a highlight on a page the document has, or one of the file's taken out.
    pub fn to_save(&self) -> bool {
        self.shown || !self.hidden.is_empty()
    }

    /// The file's highlights taken out and unsaved.
    pub fn hidden(&self) -> &[FileKey] {
        &self.hidden
    }

    /// **The file's own highlights taken out, as the worker that draws a page of the file leaves them out**, by page of the file, at this list's
    /// tick: the one set every drawing of the tab is given, the page view's and an agent's picture, snapshot, SVG or print alike (second review of
    /// R4.3, SF7). `None` when none is taken out, so a tab without costs nothing.
    pub fn hidden_annots(&self) -> Option<std::sync::Arc<recto_proto::hidden::HiddenAnnots>> {
        if self.hidden.is_empty() {
            return None;
        }
        let mut by_page: std::collections::BTreeMap<u32, Vec<(u32, [f32; 4])>> = std::collections::BTreeMap::new();
        for key in &self.hidden {
            by_page.entry(key.page).or_default().push((key.index, key.rect));
        }
        Some(std::sync::Arc::new(recto_proto::hidden::HiddenAnnots {
            generation: self.changes,
            pages: by_page.into_iter().collect(),
        }))
    }

    /// The tick of the last change to the highlights, what's hidden, or the pages they're on: the same tick is the same state.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Mark> {
        self.list.iter()
    }

    pub fn get(&self, id: u32) -> Option<&Mark> {
        self.list.iter().find(|mark| mark.id == id)
    }

    /// The next highlight number to be assigned (high-water mark persisted in checkpoints).
    pub(super) fn next_id(&self) -> u32 {
        self.next_id
    }

    /// Raises the high-water mark to at least `next` (used when restoring from a checkpoint).
    pub(super) fn count_past_raw(&mut self, next: u32) {
        self.next_id = self.next_id.max(next);
    }

    /// The step a change makes, checked, with the numbers new ones take. Nothing changes until it's applied.
    pub(super) fn step_for(&self, change: MarkChange, by: Author) -> Result<MarkStep, MarkRefusal> {
        self.step_within(change, by, CAPS)
    }

    /// [`Self::step_for`] under caps the tests set small. Takes `&self` so a refused commit never advances `next_id`.
    fn step_within(&self, change: MarkChange, by: Author, cap: Caps) -> Result<MarkStep, MarkRefusal> {
        match change {
            MarkChange::Add { pages } => {
                if pages.is_empty() || pages.len() > MAX_MARK_PAGES {
                    return Err(MarkRefusal::Unsound);
                }
                let lines: usize = pages.iter().map(|page| page.rects.len()).sum();
                if self.list.len() + pages.len() > cap.marks || self.lines + lines > cap.lines {
                    return Err(MarkRefusal::TooMany);
                }
                let first = self.next_id;
                // Keep `last < u32::MAX` so `next_id` never reaches the reserved sentinel `u32::MAX` (validated in `validate_edits`).
                let last = u32::try_from(pages.len())
                    .ok()
                    .and_then(|count| first.checked_add(count))
                    .filter(|last| *last < u32::MAX)
                    .ok_or(MarkRefusal::TooMany)?;
                let marks: Box<[Mark]> = pages
                    .into_iter()
                    .zip(first..last)
                    .map(|(page, id)| Mark {
                        id,
                        source: page.source,
                        page: page.page,
                        instance: page.instance,
                        rects: page.rects.into_boxed_slice(),
                        by,
                    })
                    .collect();
                if !marks.iter().all(Mark::is_sound) {
                    return Err(MarkRefusal::Unsound);
                }
                Ok(MarkStep::Add(marks))
            }
            MarkChange::Remove { ids } => {
                if ids.is_empty() || ids.len() > MAX_MARKS || !ids.iter().all(|id| self.get(*id).is_some()) {
                    return Err(MarkRefusal::NoSuch);
                }
                Ok(MarkStep::Remove(ids.into_boxed_slice()))
            }
            MarkChange::RemoveFile { files, ids } => {
                if files.is_empty() || ids.len() > MAX_MARKS || !ids.iter().all(|id| self.get(*id).is_some()) {
                    return Err(MarkRefusal::NoSuch);
                }
                if !files.iter().all(FileMark::is_sound) {
                    return Err(MarkRefusal::Unsound);
                }
                let mut places = std::collections::HashSet::new();
                let once = files.iter().all(|file| places.insert((file.key.page, file.key.index)));
                if !once || files.iter().any(|file| self.hidden.contains(&file.key)) {
                    return Err(MarkRefusal::NoSuch);
                }
                if self.hidden.len() + files.len() > cap.hidden {
                    return Err(MarkRefusal::TooMany);
                }
                Ok(MarkStep::RemoveFile(Box::new(Hide {
                    files: files.into_boxed_slice(),
                    ids: ids.into_boxed_slice(),
                })))
            }
        }
    }

    /// Applies a step and gives back its inverse. A highlight already here, or a number naming none, is passed over either way, so a hostile record
    /// can't make it panic or two highlights share a number.
    pub(super) fn apply(&mut self, step: MarkStep) -> MarkStep {
        self.changes = tick();
        match step {
            MarkStep::Add(marks) => MarkStep::Remove(self.add(marks.into_vec()).into_boxed_slice()),
            MarkStep::Remove(ids) => MarkStep::Add(self.take(&ids).into_boxed_slice()),
            MarkStep::RemoveFile(hide) => {
                let Hide { files, ids } = *hide;
                let mut shown_before = Vec::with_capacity(files.len());
                for file in files {
                    if !self.hidden.contains(&file.key) && self.hidden.len() < MAX_HIDDEN {
                        self.hidden.push(file.key);
                        shown_before.push(file);
                    }
                }
                MarkStep::RestoreFile(Box::new(Unhide {
                    files: shown_before.into_boxed_slice(),
                    marks: self.take(&ids).into_boxed_slice(),
                }))
            }
            MarkStep::RestoreFile(back) => {
                let Unhide { files, marks } = *back;
                let mut hidden_before = Vec::with_capacity(files.len());
                for file in files {
                    if let Some(at) = self.hidden.iter().position(|key| *key == file.key) {
                        self.hidden.remove(at);
                        hidden_before.push(file);
                    }
                }
                MarkStep::RemoveFile(Box::new(Hide {
                    files: hidden_before.into_boxed_slice(),
                    ids: self.add(marks.into_vec()).into_boxed_slice(),
                }))
            }
        }
    }

    /// Puts highlights in the list, within its caps, and gives the numbers of those put in.
    fn add(&mut self, marks: Vec<Mark>) -> Vec<u32> {
        let mut added = Vec::with_capacity(marks.len());
        for mark in marks {
            if self.get(mark.id).is_some() || self.list.len() >= MAX_MARKS || self.lines + mark.rects.len() > MAX_MARK_LINES {
                continue;
            }
            self.next_id = self.next_id.max(mark.id.saturating_add(1));
            self.lines += mark.rects.len();
            added.push(mark.id);
            self.list.push(mark);
        }
        added
    }

    /// Takes highlights out of the list by their numbers, and gives them.
    fn take(&mut self, ids: &[u32]) -> Vec<Mark> {
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(at) = self.list.iter().position(|mark| mark.id == *id) {
                let mark = self.list.remove(at);
                self.lines -= mark.rects.len();
                removed.push(mark);
            }
        }
        removed
    }

    pub(super) fn to_record(&self) -> Vec<MarkRecord> {
        self.list.iter().map(Mark::to_record).collect()
    }

    /// **Each highlight on the positions its page has in `slots`** (an instance-bound highlight matches only its own slot; a legacy highlight
    /// without an instance falls back to `(source, page)`), in position order, as `(position, highlight)`.
    /// Returns `Err(MarkRefusal::TooMany)` if placement count exceeds [`MAX_MARKS`] or line count exceeds [`MAX_MARK_LINES`], so callers like Save refuse
    /// rather than silently dropping highlights.
    pub fn on_positions_checked<'m>(
        &'m self,
        slots: &[super::PageSlot],
        slot_instances: Option<&[PageInstanceId]>,
    ) -> Result<Vec<(u32, &'m Mark)>, MarkRefusal> {
        if self.list.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_instance: std::collections::HashMap<PageInstanceId, Vec<&Mark>> = std::collections::HashMap::new();
        let mut by_page: std::collections::HashMap<(u16, u32), Vec<&Mark>> = std::collections::HashMap::new();
        for mark in &self.list {
            match mark.instance {
                Some(inst) => by_instance.entry(inst).or_default().push(mark),
                None => by_page.entry((mark.source, mark.page)).or_default().push(mark),
            }
        }
        let mut out = Vec::new();
        let mut lines = 0usize;
        for (position, slot) in slots.iter().enumerate() {
            let pos = u32::try_from(position).unwrap_or(u32::MAX);
            if let Some(inst) = slot_instances.and_then(|ids| ids.get(position).copied())
                && let Some(marks) = by_instance.get(&inst)
            {
                for mark in marks {
                    if out.len() >= MAX_MARKS || lines + mark.rects.len() > MAX_MARK_LINES {
                        return Err(MarkRefusal::TooMany);
                    }
                    lines += mark.rects.len();
                    out.push((pos, *mark));
                }
            }
            if let Some(marks) = by_page.get(&(slot.source, slot.page)) {
                for mark in marks {
                    if out.len() >= MAX_MARKS || lines + mark.rects.len() > MAX_MARK_LINES {
                        return Err(MarkRefusal::TooMany);
                    }
                    lines += mark.rects.len();
                    out.push((pos, *mark));
                }
            }
        }
        Ok(out)
    }

    /// Bounded display helper: returns all placements up to [`MAX_MARKS`] / [`MAX_MARK_LINES`].
    pub fn on_positions_in<'m>(&'m self, slots: &[super::PageSlot], slot_instances: Option<&[PageInstanceId]>) -> Vec<(u32, &'m Mark)> {
        if self.list.is_empty() {
            return Vec::new();
        }
        let mut by_instance: std::collections::HashMap<PageInstanceId, Vec<&Mark>> = std::collections::HashMap::new();
        let mut by_page: std::collections::HashMap<(u16, u32), Vec<&Mark>> = std::collections::HashMap::new();
        for mark in &self.list {
            match mark.instance {
                Some(inst) => by_instance.entry(inst).or_default().push(mark),
                None => by_page.entry((mark.source, mark.page)).or_default().push(mark),
            }
        }
        let mut out = Vec::new();
        let mut lines = 0usize;
        for (position, slot) in slots.iter().enumerate() {
            let pos = u32::try_from(position).unwrap_or(u32::MAX);
            if let Some(inst) = slot_instances.and_then(|ids| ids.get(position).copied())
                && let Some(marks) = by_instance.get(&inst)
            {
                for mark in marks {
                    if out.len() >= MAX_MARKS || lines + mark.rects.len() > MAX_MARK_LINES {
                        return out;
                    }
                    lines += mark.rects.len();
                    out.push((pos, *mark));
                }
            }
            if let Some(marks) = by_page.get(&(slot.source, slot.page)) {
                for mark in marks {
                    if out.len() >= MAX_MARKS || lines + mark.rects.len() > MAX_MARK_LINES {
                        return out;
                    }
                    lines += mark.rects.len();
                    out.push((pos, *mark));
                }
            }
        }
        out
    }

    /// [`Self::on_positions_in`] without slot instance IDs (legacy `(source, page)` matching only; test-only so production callers
    /// cannot silently omit instance-bound highlights).
    #[cfg(test)]
    pub(crate) fn on_positions<'m>(&'m self, slots: &[super::PageSlot]) -> Vec<(u32, &'m Mark)> {
        self.on_positions_in(slots, None)
    }

    /// Where each highlight's page is first in `slots`, by number. Computed directly in O(slots + marks) without expanding all placements.
    pub fn first_positions_in(&self, slots: &[super::PageSlot], slot_instances: Option<&[PageInstanceId]>) -> std::collections::HashMap<u32, u32> {
        if self.list.is_empty() {
            return std::collections::HashMap::new();
        }
        let mut first_by_instance: std::collections::HashMap<PageInstanceId, u32> = std::collections::HashMap::new();
        if let Some(ids) = slot_instances {
            for (pos, id) in ids.iter().enumerate() {
                first_by_instance.entry(*id).or_insert(u32::try_from(pos).unwrap_or(u32::MAX));
            }
        }
        let mut first_by_page: std::collections::HashMap<(u16, u32), u32> = std::collections::HashMap::new();
        if self.list.iter().any(|mark| mark.instance.is_none()) {
            for (pos, slot) in slots.iter().enumerate() {
                first_by_page.entry((slot.source, slot.page)).or_insert(u32::try_from(pos).unwrap_or(u32::MAX));
            }
        }
        let mut out = std::collections::HashMap::with_capacity(self.list.len());
        for mark in &self.list {
            let pos = match mark.instance {
                Some(inst) => first_by_instance.get(&inst).copied(),
                None => first_by_page.get(&(mark.source, mark.page)).copied(),
            };
            if let Some(pos) = pos {
                out.insert(mark.id, pos);
            }
        }
        out
    }

    /// Binds legacy (`instance: None`) marks whose `(source, page)` appears at a unique slot in `unique`.
    pub(super) fn bind_legacy(&mut self, unique: &std::collections::HashMap<(u16, u32), Option<PageInstanceId>>) {
        for mark in &mut self.list {
            if mark.instance.is_none()
                && let Some(Some(id)) = unique.get(&(mark.source, mark.page))
            {
                mark.instance = Some(*id);
            }
        }
    }

    /// Retains legacy marks and instance-bound marks whose instance is in `reachable`, recomputing line count.
    pub(super) fn retain_instances(&mut self, reachable: &std::collections::HashSet<PageInstanceId>) {
        let before = self.list.len();
        self.list.retain(|mark| mark.instance.is_none_or(|id| reachable.contains(&id)));
        if self.list.len() != before {
            self.lines = self.list.iter().map(|mark| mark.rects.len()).sum();
            self.changes = tick();
        }
    }

    /// Which PDF each is on, for a list that renumbers its added PDFs.
    pub(super) fn sources_mut(&mut self) -> impl Iterator<Item = &mut u16> {
        self.list.iter_mut().map(|mark| &mut mark.source)
    }

    /// From records: each sound, numbers not repeated, at most [`MAX_MARKS`] and [`MAX_MARK_LINES`], and the file's taken out each sound, none
    /// twice, at most [`MAX_HIDDEN`]. `None` if any isn't.
    pub(super) fn from_record(records: &[MarkRecord], hidden: &[FileKey]) -> Option<Self> {
        if records.len() > MAX_MARKS || hidden.len() > MAX_HIDDEN {
            return None;
        }
        let mut marks = Self::default();
        for record in records {
            let mark = Mark::from_record(record)?;
            if marks.get(mark.id).is_some() || marks.lines + mark.rects.len() > MAX_MARK_LINES {
                return None;
            }
            marks.next_id = marks.next_id.max(mark.id.checked_add(1)?);
            marks.lines += mark.rects.len();
            marks.list.push(mark);
        }
        for key in hidden {
            if !key.is_sound() || marks.hidden.contains(key) {
                return None;
            }
            marks.hidden.push(*key);
        }
        Some(marks)
    }

    pub(super) fn hidden_to_record(&self) -> Vec<FileKey> {
        self.hidden.clone()
    }

    /// **Onto another version of the file** (the page matcher, [`super::rebase`]): each highlight on a page of the tab's own file goes to the page
    /// `onto` gives, or goes where it gives none; the file's highlights taken out are `hidden` now. Those of added PDFs stay as they are.
    pub(super) fn onto(&mut self, onto: impl Fn(&Mark) -> Option<u32>, hidden: Vec<FileKey>) {
        self.list.retain_mut(|mark| {
            if mark.source != 0 {
                return true;
            }
            onto(mark).map(|page| mark.page = page).is_some()
        });
        self.lines = self.list.iter().map(|mark| mark.rects.len()).sum();
        self.hidden = hidden;
        self.changes = tick();
    }

    /// Numbers past any a step names, so one brought back by an undo never meets a new one.
    pub(super) fn count_past(&mut self, step: &MarkStep) {
        for mark in step.adds() {
            self.next_id = self.next_id.max(mark.id.saturating_add(1));
        }
    }
}

/// Instance-aware highlights by slot position for `edits`.
pub fn on_positions(edits: &super::PageEdits) -> Vec<(u32, &Mark)> {
    edits.marks().on_positions_in(edits.slots(), instances::slot_ids(edits))
}

/// Instance-aware first slot position for each highlight in `edits`.
pub fn first_positions(edits: &super::PageEdits) -> std::collections::HashMap<u32, u32> {
    edits.marks().first_positions_in(edits.slots(), instances::slot_ids(edits))
}

/// **Whether a journal holds anything an app from before highlights can't read** (review of R4.3, should-fix 3): highlights in its base's list, or
/// a highlight's step in its undo or redo. Such a journal says [`crate::record::MARKED_JOURNAL_VERSION`].
pub fn record_has_marks(base: &crate::record::EditsRecord) -> bool {
    !base.marks.is_empty()
        || !base.hidden.is_empty()
        || base
            .undo
            .iter()
            .chain(&base.redo)
            .any(|entry| matches!(entry.step, crate::record::StepRecord::Mark(_)))
}

/// Whether operations about to be appended to a journal include a highlight's, which an app from before highlights can't read.
pub fn ops_have_marks(ops: &[crate::record::JournalOp]) -> bool {
    ops.iter().any(|op| matches!(op, crate::record::JournalOp::Mark(_)))
}

/// **A journal's bytes with its header saying the newer version,** for one an app from before highlights could read until now that is about to get
/// a highlight's operation: its first line written again, the rest as it is. `None` if it says that version already, or its header doesn't read
/// (which isn't this call's to judge: the append goes on as it would have).
pub fn journal_marked(bytes: &[u8]) -> Option<Vec<u8>> {
    instances::journal_with_version(bytes, crate::record::MARKED_JOURNAL_VERSION)
}

/// Why a change to highlights wasn't made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkRefusal {
    NoSuch,
    TooMany,
    Unsound,
}

/// A highlight as a journal and a record hold it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkRecord {
    pub id: u32,
    pub source: u16,
    pub page: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<PageInstanceId>,
    #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARK_RECTS>")]
    pub rects: Vec<MarkRect>,
    pub by: AuthorName,
}

/// Whether a page is one the document has: of the file's own, or of a PDF added to it.
fn page_fits(source: u16, page: u32, file_pages: u32, added: &[AddedRecord]) -> bool {
    let pages = match source {
        0 => file_pages,
        source => added.get(usize::from(source) - 1).map_or(0, |added| added.page_count),
    };
    page < pages
}

impl MarkRecord {
    /// Sound, and on a page the document has. Valid mark IDs are `< u32::MAX - 1` so `next_mark_id` never reaches `u32::MAX`.
    pub fn fits(&self, file_pages: u32, added: &[AddedRecord]) -> bool {
        page_fits(self.source, self.page, file_pages, added) && self.id < u32::MAX - 1 && Mark::from_record(self).is_some()
    }

    /// A record's whole list: each fits, at most [`MAX_MARKS`], and no number twice.
    pub fn all_fit(records: &[Self], file_pages: u32, added: &[AddedRecord]) -> bool {
        let mut seen = std::collections::HashSet::new();
        records.len() <= MAX_MARKS && records.iter().all(|record| record.fits(file_pages, added) && seen.insert(record.id))
    }
}

/// A list's record as it always printed, with its highlights only when it has some, so what's logged and pinned of lists without any is unchanged.
impl std::fmt::Debug for crate::record::EditsRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = formatter.debug_struct("EditsRecord");
        out.field("file_pages", &self.file_pages)
            .field("pages", &self.pages)
            .field("added", &self.added)
            .field("undo", &self.undo)
            .field("redo", &self.redo)
            .field("history_dropped", &self.history_dropped)
            .field("owner_step_dropped", &self.owner_step_dropped);
        if !self.marks.is_empty() {
            out.field("marks", &self.marks);
        }
        if !self.hidden.is_empty() {
            out.field("hidden", &self.hidden);
        }
        if !self.slot_instances.is_empty() {
            out.field("slot_instances", &self.slot_instances);
        }
        if self.next_instance_id != 0 {
            out.field("next_instance_id", &self.next_instance_id);
        }
        if self.next_mark_id != 0 {
            out.field("next_mark_id", &self.next_mark_id);
        }
        out.finish()
    }
}

/// A step about highlights, as a record holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkStepRecord {
    #[serde(rename = "a")]
    // A step that puts highlights back holds as many as one removal took, which is up to every one the list has: read with the cap they were
    // written under (review of R4.3, S1: read at a highlight's 64 pages, a removal of 65 lost the whole list at the next compaction).
    Add(#[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARKS>")] Vec<MarkRecord>),
    #[serde(rename = "x")]
    Remove(#[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARKS>")] Vec<u32>),
    /// File highlights hidden, with highlights made as edits taken away (review of R4.3, S2).
    #[serde(rename = "xf")]
    RemoveFile {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_HIDDEN>")]
        files: Vec<FileMarkRecord>,
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARKS>")]
        ids: Vec<u32>,
    },
    /// File highlights shown again, with highlights made as edits put back.
    #[serde(rename = "af")]
    RestoreFile {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_HIDDEN>")]
        files: Vec<FileMarkRecord>,
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARKS>")]
        marks: Vec<MarkRecord>,
    },
}

impl MarkStepRecord {
    pub fn fits(&self, file_pages: u32, added: &[AddedRecord]) -> bool {
        let files = |files: &[FileMarkRecord]| files.iter().all(|file| file.fits(file_pages));
        match self {
            Self::Add(marks) => marks.iter().all(|mark| mark.fits(file_pages, added)),
            Self::Remove(_) => true,
            Self::RemoveFile { files: of, .. } => files(of),
            Self::RestoreFile { files: of, marks } => files(of) && marks.iter().all(|mark| mark.fits(file_pages, added)),
        }
    }

    pub(crate) fn adds(&self) -> &[MarkRecord] {
        match self {
            Self::Add(marks) => marks,
            Self::RestoreFile { marks, .. } => marks,
            Self::Remove(_) | Self::RemoveFile { .. } => &[],
        }
    }

    pub(crate) fn has_instances(&self) -> bool {
        self.adds().iter().any(|mark| mark.instance.is_some())
    }
}

/// What a journal notes of a change to highlights: what was asked, forwards, and by whom, to be asked again through the same checked call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkOp {
    #[serde(rename = "a")]
    Add {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARK_PAGES>")]
        pages: Vec<MarkPage>,
        by: AuthorName,
    },
    #[serde(rename = "x")]
    Remove {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARKS>")]
        ids: Vec<u32>,
        by: AuthorName,
    },
    #[serde(rename = "xf")]
    RemoveFile {
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_HIDDEN>")]
        files: Vec<FileMarkRecord>,
        #[serde(deserialize_with = "crate::record::capped::<_, _, MAX_MARKS>")]
        ids: Vec<u32>,
        by: AuthorName,
    },
}

impl MarkOp {
    /// What a step that was just made asks, to be noted.
    pub(super) fn of(step: &MarkStep, by: AuthorName) -> Self {
        match step {
            MarkStep::Add(marks) => Self::Add {
                pages: marks
                    .iter()
                    .map(|mark| MarkPage {
                        source: mark.source,
                        page: mark.page,
                        instance: mark.instance,
                        rects: mark.rects.to_vec(),
                    })
                    .collect(),
                by,
            },
            MarkStep::Remove(ids) => Self::Remove { ids: ids.to_vec(), by },
            MarkStep::RemoveFile(hide) => Self::RemoveFile {
                files: hide.files.iter().map(FileMark::to_record).collect(),
                ids: hide.ids.to_vec(),
                by,
            },
            // Only ever an inverse, never asked for, so never noted: what's noted of an undo is the undo.
            MarkStep::RestoreFile(_) => Self::Remove { ids: Vec::new(), by },
        }
    }

    /// What it asks, to be asked again. A file's highlight that can't be one makes it ask nothing that can be done.
    pub(super) fn change(&self) -> (MarkChange, AuthorName) {
        match self {
            Self::Add { pages, by } => (MarkChange::Add { pages: pages.clone() }, *by),
            Self::Remove { ids, by } => (MarkChange::Remove { ids: ids.clone() }, *by),
            Self::RemoveFile { files, ids, by } => {
                let read: Option<Vec<FileMark>> = files.iter().map(FileMark::from_record).collect();
                (
                    MarkChange::RemoveFile {
                        files: read.unwrap_or_default(),
                        ids: ids.clone(),
                    },
                    *by,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(source: u16, page: u32, rects: Vec<MarkRect>) -> MarkChange {
        MarkChange::Add {
            pages: vec![MarkPage {
                source,
                page,
                instance: None,
                rects,
            }],
        }
    }

    fn rect() -> MarkRect {
        MarkRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 12.0,
        }
    }

    /// Failure: a highlight grows past what the module's notes say it costs, and with it every unsaved highlight's memory.
    #[test]
    fn a_mark_stays_small() {
        assert!(size_of::<Mark>() <= 32, "{}", size_of::<Mark>());
        assert_eq!(size_of::<MarkRect>(), 16);
        assert!(size_of::<MarkStep>() <= 24, "{}", size_of::<MarkStep>());
        // A step of the history holds it boxed, so the history's own step stays small (`an_edit_step_stays_small`).
    }

    /// Failure (second review of R4.3, SF7): the set every drawing of a tab is given splits a page's removals, names another tick than the list's
    /// (so a worker holding the old one keeps drawing it), or is made for a list with none taken out (a set and a worker message for nothing).
    #[test]
    fn the_set_of_what_a_tab_has_taken_out_is_by_page_at_the_lists_tick() {
        let mut marks = Marks::default();
        assert!(marks.hidden_annots().is_none(), "none taken out, no set");
        let key = |page, index| FileKey {
            source: 0,
            page,
            index,
            rect: [1.0, 2.0, 3.0, 4.0],
        };
        marks.hidden = vec![key(3, 7), key(1, 0), key(3, 2)];
        marks.changes = 42;
        let set = marks.hidden_annots().expect("a set");
        assert_eq!(set.generation, 42);
        assert_eq!(
            set.pages,
            vec![
                (1, vec![(0, [1.0, 2.0, 3.0, 4.0])]),
                (3, vec![(7, [1.0, 2.0, 3.0, 4.0]), (2, [1.0, 2.0, 3.0, 4.0])])
            ]
        );
    }

    /// Failure: a rectangle with a NaN, an infinite or enormous edge, or no area, from a hostile journal or a bad pick, reaches the drawing or the save.
    #[test]
    fn only_sound_rectangles_make_a_highlight() {
        let marks = Marks::default();
        for bad in [
            MarkRect { x: f32::NAN, ..rect() },
            MarkRect {
                width: f32::INFINITY,
                ..rect()
            },
            MarkRect { y: MAX_EDGE * 2.0, ..rect() },
            MarkRect { width: 0.0, ..rect() },
            MarkRect { height: -1.0, ..rect() },
        ] {
            let change = one(0, 0, vec![bad]);
            assert_eq!(marks.step_for(change, Author::Owner), Err(MarkRefusal::Unsound), "{bad:?}");
        }
        let none = one(0, 0, vec![]);
        assert_eq!(marks.step_for(none, Author::Owner), Err(MarkRefusal::Unsound));
        let many = one(0, 0, vec![rect(); MAX_MARK_RECTS + 1]);
        assert_eq!(marks.step_for(many, Author::Owner), Err(MarkRefusal::Unsound));
    }

    /// Failure: a record naming a highlight twice, or with a broken rectangle, is taken, and two highlights share a number or a NaN reaches the host.
    #[test]
    fn a_record_with_a_repeated_number_or_a_bad_rectangle_is_refused() {
        let good = MarkRecord {
            id: 3,
            source: 0,
            page: 1,
            instance: None,
            rects: vec![rect()],
            by: AuthorName::Owner,
        };
        assert_eq!(Marks::from_record(std::slice::from_ref(&good), &[]).map(|marks| marks.next_id), Some(4));
        assert!(Marks::from_record(&[good.clone(), good.clone()], &[]).is_none());
        let bad = MarkRecord {
            rects: vec![MarkRect { x: f32::NAN, ..rect() }],
            ..good.clone()
        };
        assert!(Marks::from_record(&[bad], &[]).is_none());
        let last = MarkRecord { id: u32::MAX, ..good };
        assert!(Marks::from_record(&[last], &[]).is_none(), "a number with none after it can't be the list's");
    }

    /// Failure: a step from a hostile record naming a highlight that isn't there, or one that already is, panics or makes two of one number.
    #[test]
    fn a_step_naming_nothing_does_nothing() {
        let mut marks = Marks::default();
        let step = marks.step_for(one(0, 0, vec![rect()]), Author::Agent).unwrap();
        let undo = marks.apply(step.clone());
        assert_eq!(marks.len(), 1);
        assert_eq!(marks.apply(step), MarkStep::Remove(Box::new([])), "the same number twice is nothing");
        assert_eq!(marks.len(), 1);
        assert_eq!(marks.apply(MarkStep::Remove(Box::new([77]))), MarkStep::Add(Box::new([])));
        let redo = marks.apply(undo);
        assert!(marks.is_empty());
        assert_eq!(marks.apply(redo), MarkStep::Remove(Box::new([0])));
        assert_eq!(
            marks.iter().next().map(|mark| mark.by),
            Some(Author::Agent),
            "a highlight stays its author's through undo and redo"
        );
    }

    /// Failure: past a cap a list goes on growing from a journal or an agent's loop: highlights, their lines in all (review of R4.3: 10,000 of 4,096
    /// lines each was 640 MiB), or the file's taken out. Each held at its cap plus one, with the caps set small.
    #[test]
    fn the_count_the_lines_and_the_hidden_are_capped() {
        let caps = Caps { marks: 3, lines: 5, hidden: 2 };
        let mut marks = Marks::default();
        for _ in 0..caps.marks {
            let step = marks.step_within(one(0, 0, vec![rect()]), Author::Owner, caps).unwrap();
            marks.apply(step);
        }
        let one_more = one(0, 0, vec![rect()]);
        assert_eq!(marks.step_within(one_more, Author::Owner, caps), Err(MarkRefusal::TooMany));
        let mut lines = Marks::default();
        let step = lines.step_within(one(0, 0, vec![rect(); 4]), Author::Owner, caps).unwrap();
        lines.apply(step);
        assert!(lines.step_within(one(0, 0, vec![rect()]), Author::Owner, caps).is_ok(), "at the cap");
        assert_eq!(lines.step_within(one(0, 0, vec![rect(); 2]), Author::Owner, caps), Err(MarkRefusal::TooMany));
        let mut hidden = Marks::default();
        let step = hidden.step_within(file_removal(&[0, 1]), Author::Owner, caps).unwrap();
        hidden.apply(step);
        assert_eq!(hidden.hidden().len(), 2);
        assert_eq!(hidden.step_within(file_removal(&[2]), Author::Owner, caps), Err(MarkRefusal::TooMany));
    }

    /// A removal of the file's highlights at these places on its first page.
    fn file_removal(indexes: &[u32]) -> MarkChange {
        MarkChange::RemoveFile {
            files: indexes.iter().map(|index| file_mark(0, *index)).collect(),
            ids: Vec::new(),
        }
    }

    fn file_mark(page: u32, index: u32) -> FileMark {
        FileMark {
            key: FileKey {
                source: 0,
                page,
                index,
                rect: [10.0, 760.0, 110.0, 772.0],
            },
            rects: Box::new([rect()]),
        }
    }

    fn add(edits: &mut super::super::PageEdits, page: u32) {
        edits.mark(one(0, page, vec![rect()])).unwrap();
    }

    /// Failure: a highlight isn't a step of the one history, so ⌘Z undoes a turn made before it, or a highlight survives the undo of everything, or
    /// the tab reads as saved with one on it.
    #[test]
    fn a_highlight_is_a_step_like_a_turn() {
        let mut edits = super::super::PageEdits::new(3);
        edits.rotate(0, 1, 1).unwrap();
        add(&mut edits, 2);
        assert!(edits.is_edited());
        assert_eq!(edits.marks().len(), 1);
        assert!(edits.undo());
        assert!(edits.marks().is_empty(), "the highlight was the last step, so it's the first undone");
        assert_eq!(edits.slots()[0].quarter_turns, 1, "and the turn before it stays");
        assert!(edits.undo());
        assert!(!edits.is_edited(), "back at the file");
        assert!(edits.redo() && edits.redo());
        assert_eq!(
            edits.marks().iter().map(|mark| (mark.page, mark.id)).collect::<Vec<_>>(),
            vec![(2, 0)],
            "it comes back with its number"
        );
        assert_eq!(edits.mark(one(0, 3, vec![rect()])), Err(super::super::EditError::OutOfRange));
        assert_eq!(edits.mark(MarkChange::Remove { ids: vec![9] }), Err(super::super::EditError::NoSuchHighlight));
        edits.mark(MarkChange::Remove { ids: vec![0] }).unwrap();
        assert!(edits.marks().is_empty());
    }

    /// Failure: a highlight across two pages is two steps, so one ⌘Z leaves half of it; or taking one page's part away takes the other's too.
    #[test]
    fn a_highlight_across_pages_is_one_step() {
        let mut edits = super::super::PageEdits::new(3);
        let across = MarkChange::Add {
            pages: vec![
                MarkPage {
                    source: 0,
                    page: 0,
                    instance: None,
                    rects: vec![rect()],
                },
                MarkPage {
                    source: 0,
                    page: 1,
                    instance: None,
                    rects: vec![rect()],
                },
            ],
        };
        edits.mark(across).unwrap();
        assert_eq!(edits.marks().len(), 2);
        assert!(edits.is_edited(), "a highlight is something to save");
        assert_eq!(
            edits.order_mark(),
            0,
            "and changes nothing of the pages' pictures, which are of the pages as the file has them"
        );
        assert!(edits.undo());
        assert!(edits.marks().is_empty(), "one undo takes the whole highlight");
        assert!(edits.redo());
        edits.mark(MarkChange::Remove { ids: vec![1] }).unwrap();
        assert_eq!(edits.marks().iter().map(|mark| mark.page).collect::<Vec<_>>(), vec![0]);
        assert_eq!(
            edits.mark(MarkChange::Remove { ids: vec![0, 1] }),
            Err(super::super::EditError::NoSuchHighlight),
            "all named, or none taken"
        );
    }

    /// Failure (review of R4.3, S1): one step removes more highlights than one highlight has pages, its record is read with the smaller cap, and the
    /// journal's next base doesn't parse, so the whole list, the owner's turns with it, is lost. Held at 65 (one past that cap) through a record and a
    /// journal's compaction, and at the step's own cap plus one, which is refused.
    #[test]
    fn a_removal_of_many_reads_back_from_the_journal() {
        use crate::record::{JournalHeader, MARKED_JOURNAL_VERSION, journal_start, parse_journal};
        let mut edits = super::super::PageEdits::new(2);
        edits.rotate(0, 1, 1).unwrap();
        for _ in 0..65 {
            add(&mut edits, 1);
        }
        let ids: Vec<u32> = edits.marks().iter().map(|mark| mark.id).collect();
        edits.mark(MarkChange::Remove { ids }).unwrap();
        let header = JournalHeader::new(1, std::path::Path::new("/d/a.pdf"), None, 2, 0);
        let read = parse_journal(&journal_start(&header, Some(&edits.to_record())), MARKED_JOURNAL_VERSION).unwrap();
        assert!(!read.lost_lines, "the base reads");
        let (back, _) = super::super::PageEdits::replay(2, read.base.as_ref(), &read.ops).unwrap();
        assert_eq!(
            back.to_record(),
            edits.to_record(),
            "the whole list, its turn and its 65 removed highlights to undo"
        );
        let too_many = MarkStepRecord::Add(vec![
            MarkRecord {
                id: 0,
                source: 0,
                page: 0,
                instance: None,
                rects: vec![rect()],
                by: AuthorName::Owner
            };
            MAX_MARKS + 1
        ]);
        let json = serde_json::to_vec(&too_many).unwrap();
        assert!(serde_json::from_slice::<MarkStepRecord>(&json).is_err(), "past the step's own cap it's refused");
    }

    /// Failure (review of R4.3, should-fix 1): what the history is asked it will hold after a highlight's step isn't what it then holds, so the check
    /// that keeps an agent's steps from pushing the owner's out of the capped history is under-asked of, and an agent's removal of many highlights
    /// trims the owner's oldest steps. Every kind of highlight step, its prediction against the history's own count after it, undone and redone.
    #[test]
    fn what_a_highlight_step_will_hold_is_what_it_holds() {
        let mut edits = super::super::PageEdits::new(3);
        for page in [0, 1, 2, 2] {
            edits.mark(one(0, page, vec![rect(); 40])).unwrap();
        }
        let ids: Vec<u32> = edits.marks().iter().map(|mark| mark.id).collect();
        let kept = ids[3];
        let file = |page: u32, index: u32, lines: usize| FileMark {
            key: FileKey {
                source: 0,
                page,
                index,
                rect: [1.0, 2.0, 3.0, 4.0],
            },
            rects: vec![rect(); lines].into_boxed_slice(),
        };
        // The file's own taken out with a highlight made as an edit (second review of R4.3): `RemoveFile`, whose inverse is `RestoreFile`.
        let changes = [
            MarkChange::Remove { ids: ids[..3].to_vec() },
            one(0, 1, vec![rect(); 7]),
            MarkChange::RemoveFile {
                files: vec![file(0, 2, 5), file(2, 0, 9)],
                ids: vec![kept],
            },
        ];
        for change in changes {
            let step = edits.marks.clone().step_for(change.clone(), Author::Agent).unwrap();
            let predicted = super::super::Step::Mark(Box::new(step)).inverse_held_bytes(&edits.marks, edits.instances.is_some());
            let before = edits.history.bytes;
            edits.mark(change).unwrap();
            assert_eq!(edits.history.bytes - before, predicted, "what it was asked against is what it holds");
        }
        for _ in 0..3 {
            let top = edits.history.undo.last().unwrap();
            let predicted = edits.history.bytes - top.step.held_bytes() + top.step.inverse_held_bytes(&edits.marks, edits.instances.is_some());
            assert!(edits.undo());
            assert_eq!(edits.history.bytes, predicted, "an undo, as try_undo asks");
        }
        for _ in 0..3 {
            let top = edits.history.redo.last().unwrap();
            let predicted = edits.history.bytes - top.step.held_bytes() + top.step.inverse_held_bytes(&edits.marks, edits.instances.is_some());
            assert!(edits.redo());
            assert_eq!(edits.history.bytes, predicted, "a redo, as try_redo asks");
        }
    }

    /// Failure: what a journal or a record says of highlights doesn't bring the list back as it was, so a crash, a sleep or a restart loses a highlight,
    /// changes its author, or gives a new one the number of one the history can bring back.
    #[test]
    fn highlights_come_back_from_the_journal_and_the_record() {
        let mut edits = super::super::PageEdits::new(4);
        edits.journal_from_now();
        add(&mut edits, 1);
        edits.acting = Author::Agent;
        add(&mut edits, 3);
        edits.acting = Author::Owner;
        edits.mark(MarkChange::Remove { ids: vec![0] }).unwrap();
        add(&mut edits, 0);
        assert!(edits.undo() && edits.undo());
        let ops = edits.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
        let (replayed, applied) = super::super::PageEdits::replay(4, None, &ops).unwrap();
        assert_eq!(applied, ops.len());
        assert_eq!(replayed.to_record(), edits.to_record());
        let mut back = super::super::PageEdits::from_record(&edits.to_record()).unwrap();
        assert_eq!(back.to_record(), edits.to_record());
        assert_eq!(back.marks().get(1).map(|mark| mark.by), Some(Author::Agent));
        assert!(back.redo() && back.redo());
        assert_eq!(back.marks().iter().map(|mark| mark.id).collect::<Vec<_>>(), vec![1, 2]);
        add(&mut back, 2);
        assert_eq!(
            back.marks().iter().last().map(|mark| mark.id),
            Some(3),
            "a new one goes past every number the history named"
        );
    }

    /// **Failure (review of R4.3, should-fix): an agent's large removal of highlights trims the owner's oldest steps** out of the capped history, as
    /// the inverse of a removal holds the highlights it took. Held at the bytes' cap plus one, with the caps set small for this thread: the agent's
    /// removal that would push the owner's turn out is refused (`HistoryFull`), and the turn is still there to undo; at Full it may.
    #[test]
    fn an_agents_large_removal_cant_trim_the_owners_oldest_steps() {
        let mut edits = super::super::PageEdits::new(3);
        edits.rotate(0, 1, 1).unwrap();
        edits.acting = Author::Agent;
        for _ in 0..4 {
            add(&mut edits, 1);
        }
        let ids: Vec<u32> = edits.marks().iter().map(|mark| mark.id).collect();
        let removal = MarkChange::Remove { ids: ids.clone() };
        // The removal's inverse holds the four highlights; the cap is one byte short of what the history would then hold.
        let inverse: usize = edits.marks().iter().map(Mark::held_bytes).sum();
        let would_hold = edits.history.bytes + inverse;
        super::super::tests::HISTORY_CAPS.with(|caps| caps.set(Some((1000, would_hold - 1))));
        assert_eq!(
            edits.mark(removal.clone()),
            Err(super::super::EditError::HistoryFull),
            "an agent may not push the owner's turn out"
        );
        assert_eq!(edits.marks().len(), 4, "nothing was removed");
        assert_eq!(
            edits.history.undo.first().map(|entry| entry.by),
            Some(Author::Owner),
            "the owner's turn is still the oldest step"
        );
        super::super::tests::HISTORY_CAPS.with(|caps| caps.set(Some((1000, would_hold))));
        assert!(edits.clone().mark(removal.clone()).is_ok(), "at the cap itself it's made");
        super::super::tests::HISTORY_CAPS.with(|caps| caps.set(Some((1000, would_hold - 1))));
        edits.may_push_owner = true;
        assert!(edits.mark(removal).is_ok(), "at Full the holder may");
        super::super::tests::HISTORY_CAPS.with(|caps| caps.set(None));
    }

    /// **Measurement, not a check** (review of R4.3): what a reconcile pass did with a tab's highlights before (every page looked through the whole
    /// list, `old`) and does now (`on_positions` indexes by page). 10,000 highlights on a 1,000-page document. Run with
    /// `cargo test --release -p recto-session -- --ignored --nocapture reconcile_pass_cost`.
    #[test]
    #[ignore = "a measurement, run by hand in release"]
    fn reconcile_pass_cost() {
        let mut edits = super::super::PageEdits::new(1000);
        for at in 0..10_000u32 {
            edits.mark(one(0, at % 1000, vec![rect()])).unwrap();
        }
        let old = |marks: &Marks, slots: &[super::super::PageSlot]| {
            let mut out = Vec::new();
            for (position, slot) in slots.iter().enumerate() {
                for mark in marks.iter().filter(|mark| (mark.source, mark.page) == (slot.source, slot.page)) {
                    out.push((position, mark.id));
                }
            }
            out.len()
        };
        let time = |what: &str, work: &dyn Fn() -> usize| {
            let started = std::time::Instant::now();
            let mut found = 0;
            for _ in 0..20 {
                found = work();
            }
            eprintln!("{what}: {:?} a pass ({found} placed)", started.elapsed() / 20);
        };
        time("before (each page through the list)", &|| old(edits.marks(), edits.slots()));
        time("now (indexed by page)", &|| edits.marks().on_positions(edits.slots()).len());
    }

    /// Failure (review of R4.3, S2): a removal of the file's highlight doesn't come back from the journal or the record as it was, so a crash or a
    /// restart shows the highlight again, loses the step, or lets an app from before highlights read the journal and lose it.
    #[test]
    fn a_file_highlights_removal_comes_back_from_the_journal_and_the_record() {
        use crate::record::{CURRENT_VERSION, JournalHeader, MARKED_JOURNAL_VERSION, RecordError, journal_start, parse_journal};
        let mut edits = super::super::PageEdits::new(2);
        edits.journal_from_now();
        edits.acting = Author::Agent;
        edits.mark(file_removal(&[3])).unwrap();
        edits.acting = Author::Owner;
        edits.mark(file_removal(&[1])).unwrap();
        assert!(edits.undo());
        let ops = edits.journal_waiting().map(|(_, ops)| ops.to_vec()).unwrap();
        let (replayed, _) = super::super::PageEdits::replay(2, None, &ops).unwrap();
        assert_eq!(replayed.to_record(), edits.to_record());
        assert_eq!(replayed.marks().hidden().len(), 1);
        let back = super::super::PageEdits::from_record(&edits.to_record()).unwrap();
        assert_eq!(back.to_record(), edits.to_record());
        let header = JournalHeader::new(1, std::path::Path::new("/d/a.pdf"), None, 2, 0);
        let journal = journal_start(&header, Some(&edits.to_record()));
        assert_eq!(parse_journal(&journal, CURRENT_VERSION), Err(RecordError::Newer(MARKED_JOURNAL_VERSION)));
        let mut bad = edits.to_record();
        bad.hidden[0].page = 2;
        assert!(super::super::PageEdits::from_record(&bad).is_err(), "a page the file hasn't");
    }

    /// Failure (E2, coordinator 2026-11-14): an app from before highlights reads a journal that has them as if it had none, and its next compaction
    /// writes them away; or a journal goes on saying the newer version once none are left, which locks that app out of the person's other edits.
    #[test]
    fn a_journal_says_the_newer_version_only_while_it_holds_highlights() {
        use crate::record::{CURRENT_VERSION, JournalHeader, MARKED_JOURNAL_VERSION, RecordError, journal_start, parse_journal};
        let header = JournalHeader::new(1, std::path::Path::new("/d/a.pdf"), None, 3, 0);
        let mut edits = super::super::PageEdits::new(3);
        edits.rotate(0, 1, 1).unwrap();
        let plain = journal_start(&header, Some(&edits.to_record()));
        assert_eq!(
            parse_journal(&plain, CURRENT_VERSION).unwrap().header.version,
            CURRENT_VERSION,
            "an app from before reads it"
        );
        add(&mut edits, 2);
        // The highlight's own step rolls off the history: its record holds it only in the list, which an older app would read past.
        for _ in 0..super::super::MAX_UNDO {
            edits.rotate(1, 1, 2).unwrap();
        }
        assert!(edits.history.dropped);
        let marked = journal_start(&header, Some(&edits.to_record()));
        assert_eq!(
            parse_journal(&marked, CURRENT_VERSION),
            Err(RecordError::Newer(MARKED_JOURNAL_VERSION)),
            "an app from before leaves it alone"
        );
        let read = parse_journal(&marked, MARKED_JOURNAL_VERSION).unwrap();
        let (back, _) = super::super::PageEdits::replay(3, read.base.as_ref(), &read.ops).unwrap();
        assert_eq!(back.marks().len(), 1, "and this one reads its highlight back");
        // None in the list, but one in the history to redo: an app from before reads that step no more than the list (should-fix 3).
        edits.mark(MarkChange::Remove { ids: vec![0] }).unwrap();
        edits.drop_history();
        add(&mut edits, 1);
        assert!(edits.undo());
        assert!(edits.marks().is_empty());
        let in_history = journal_start(&header, Some(&edits.to_record()));
        assert_eq!(
            parse_journal(&in_history, CURRENT_VERSION),
            Err(RecordError::Newer(MARKED_JOURNAL_VERSION)),
            "a highlight to redo says so"
        );
        edits.drop_history();
        let again = journal_start(&header, Some(&edits.to_record()));
        assert_eq!(
            parse_journal(&again, CURRENT_VERSION).unwrap().header.version,
            CURRENT_VERSION,
            "none left, so the older app reads it again"
        );
    }
}
