//! **A removal's quiesce of renders, in the page view** (`docs/design/removal.md`, "Renders and offers (4c)"). Everything a job read or drew before the
//! bump is refused when it lands, whichever kind it was, and nothing on screen changes.
//!
//! The order already exists: every job is planned under a generation from [`Work::next_generation`], which only rises, and [`Reader::finish`] refuses
//! a job whose generation is under its view's `floor` (it counts it cancelled and `refresh` asks for the page again). This sets every held view's floor
//! to the next generation, as a changed set of hidden highlights does (`marks.rs`) and a withheld tab does (`withheld.rs`), and drops nothing: no tile,
//! selection, link or op for the host. Called again after the new version is installed, it refuses what was planned between the two calls.
//!
//! **`publish` (4d-2) is that second call, and the drop of what the floor can't reach:** the views of the version that was written over lose their
//! tiles, text, links and render worker, so they redraw from the new file in place (`docs/design/removal.md`, "Step 4d-2 as built").

use super::{MAX_ATTACH_PER_TURN, Reader};
use recto_platform::FileStamp;
use std::path::PathBuf;

/// **Raises the floor of every view this page view holds** to the next generation, and asks the job under way, if it has a cancel word, to stop:
/// what it brings is refused whether it stops or not (a stop only saves the drawing thread's time). Says how many views were raised.
///
/// Every held view and not those of one path: a page view runs one job at a time, so this costs at most one page asked for again; a tab that opened
/// the same file by another path, or has its pages added, is raised too; and no path is compared under the page view's lock. A cold tab has no
/// view and holds nothing, and a view made again starts at the then-current generation (`DocView::from_saved`), so it refuses every older job.
///
/// An image-box job (`JobKind::ImageBoxes`) isn't held to the floor: it returns before the check, and carries a click's yes or no (`image_pick::Under`),
/// nothing of the page's pixels or text.
pub(crate) fn raise_floors(reader: &mut Reader) -> u32 {
    let floor = reader.work.next_generation;
    let mut raised = 0;
    for doc in reader.docs.views.values_mut() {
        doc.drawing.floor = doc.drawing.floor.max(floor);
        raised += 1;
    }
    if let Some(running) = &reader.work.running
        && let Some(cancel) = &running.cancel
    {
        cancel.cancel_before(running.generation + 1);
    }
    raised
}

/// Whether two stamps are the same version of a file: the inode, the size and the modification time, **not the device.** The app zeroes the device in
/// every view's `own` (`recto-app`'s `version_of`: a volume can come back under another device number), while the stamp a removal's walk holds is the
/// whole `stat`, so comparing the device would match no view at all.
fn same_version(a: FileStamp, b: FileStamp) -> bool {
    a.inode == b.inode && a.size == b.size && a.mtime_ns == b.mtime_ns
}

/// **A removal's `PublishInvalidation`, in the page view:** the second of the two bumps ([`raise_floors`], first, so the bump and the drop are under the
/// same lock and no job is planned between them), then, for every view of the version `old` that was written over, everything the floor can't reach:
/// its tiles held and waiting, its previews, the page texts and copy of its selection, its links, and the render worker that holds the old document.
/// Says how many views it dropped.
///
/// **Which views:** those whose own file's stamp, or the stamp of an added file, is `old` (no I/O and no path compared under the lock; a tab that opened
/// the file by another path has the same inode, and one with its pages added is caught by `expected`). A view already at the new version (the session's
/// re-activation came first, and `activate` dropped everything of it) doesn't match, so its pages aren't drawn twice. A view whose `own` is `None`
/// isn't matched. `None` for `old` (a Save As to a new file wrote over nothing) only bumps.
///
/// **What it leaves:** layout and place, so the reader stays where they were; the ops already queued for the host (`Op::Attach` of an old tile is followed
/// in the same batch by the `Op::Clear` of the hot view, which the host applies in one transaction). A copy under way stops with the words a file
/// changing under it has, never dropped unsaid. Costs the same as `withheld::set` on the same cache.
pub(crate) fn publish(reader: &mut Reader, old: Option<FileStamp>) -> u32 {
    raise_floors(reader);
    let Some(old) = old else { return 0 };
    let hit = |stamp: Option<FileStamp>| stamp.is_some_and(|stamp| same_version(stamp, old));
    let matched: Vec<(u32, Vec<PathBuf>)> = reader
        .docs
        .views
        .iter()
        .filter_map(|(&tab, doc)| {
            let mut files = Vec::new();
            if hit(doc.map.own)
                && let Some(own) = doc.map.files.first()
            {
                files.push(own.clone());
            }
            for (at, file) in doc.map.files.iter().enumerate().skip(1) {
                if hit(doc.map.expected.get(at).copied().flatten()) {
                    files.push(file.clone());
                }
            }
            (!files.is_empty()).then_some((tab, files))
        })
        .collect();
    for (tab, files) in &matched {
        if let Some(doc) = reader.docs.views.get_mut(tab) {
            doc.drawing.issues.clear();
            doc.drawing.heavy.clear();
            doc.drawing.seen.clear();
            doc.drawing.problem = None;
        }
        for file in files {
            reader.work.renew(Some(file), super::jobs::Renew::Reopen);
        }
        let parts = &mut *reader;
        parts.cache.drop_tab(*tab, &mut parts.host);
    }
    if let Some((tab, _)) = matched.iter().find(|(tab, _)| reader.docs.hot == Some(*tab)) {
        let tab = *tab;
        reader.clear_screen();
        reader.file_changed(tab);
        reader.refresh(MAX_ATTACH_PER_TURN);
    }
    u32::try_from(matched.len()).unwrap_or(u32::MAX)
}
