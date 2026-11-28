//! **A removal's quiesce of renders, in the page view** (`docs/design/removal.md`, "Renders and offers (4c)"). Everything a job read or drew before the
//! bump is refused when it lands, whichever kind it was, and nothing on screen changes.
//!
//! The order already exists: every job is planned under a generation from [`Work::next_generation`], which only rises, and [`Reader::finish`] refuses
//! a job whose generation is under its view's `floor` (it counts it cancelled and `refresh` asks for the page again). This sets every held view's floor
//! to the next generation, as a changed set of hidden highlights does (`marks.rs`) and a withheld tab does (`withheld.rs`), and drops nothing: no tile,
//! selection, link or op for the host. Called again after the new version is installed, it refuses what was planned between the two calls.

use super::Reader;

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
