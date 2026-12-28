//! `recto select` and `recto copy`: what a click, a drag or a range of characters takes on a page, where it shows and what it copies. By the same methods as the app's page view, through `recto_index::select`, with a worker of its own for as long as the command takes.
//!
//! It holds one page's text at a time past the two pages a drag starts and ends on, and the next [`chrome::NEIGHBOURS`] read ahead, so a copy of a whole document costs what its few longest pages do, plus the copy. Running heads, footers and page numbers are left out of body text by comparing each page's edges with its neighbours' (see `recto_index::chrome`): a page past either end of the pick is read for that without the hidden-text check, as only its edge lines are kept.

use crate::Code;
use crate::TabRef;
use crate::commands::words::PickUnit;
use crate::locating::Located;
use crate::render::open_for_text;
use crate::{AgentError, SessionAccess, exit, no_such_page, select as select_tab, source_changed};
use recto_index::chrome::{self, EdgeLine};
use recto_index::select::{
    CopiedText, MAX_COPY_BYTES, MAX_COPY_PAGES, MAX_COPY_TIME, PagePoint, PageText, Place, Range, Selection, Texts, Unit, chrome_for, neighbour_pages,
};
use recto_render_service::DocRenderer;
use recto_session::TabId;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Workers kept through one command. A tab of many inserted files goes from one to the next, and there's no reason to hold on to the others.
const MAX_WORKERS: usize = 2;
/// Pages one `select` gives rectangles for. It's for looking at a stretch, and `copy` is for taking a long one.
const MAX_SELECT_PAGES: u32 = 32;
/// Text one `select` gives, which goes the same way as its rectangles.
const MAX_SELECT_BYTES: usize = 4 * 1024 * 1024;

/// What's been asked for, on the command line or the wire.
pub(crate) struct Pick<'a> {
    pub tab: &'a TabRef,
    pub page: Option<u32>,
    pub to_page: Option<u32>,
    pub chars: Option<&'a str>,
    pub at: Option<&'a str>,
    pub to: Option<&'a str>,
    pub unit: Option<&'a str>,
    pub all: bool,
    pub anyway: bool,
    /// The page a `--ref` found, which this pick is of ([`crate::commands::locating::picking_by_reference`] sets `page` to it): the page is checked to be the page
    /// found when it is read, and the reference's characters against the text of that read, so no second read of it is made.
    pub found: Option<&'a Located>,
}

fn bad(words: impl Into<String>) -> AgentError {
    AgentError::new(Code::USAGE, words.into(), exit::USAGE)
}

/// A place `X,Y` in points, both finite: the one rule for it, for the table's check of a word, `highlight remove --at` and a pick's ends.
pub(crate) fn point(word: &str) -> Option<(f32, f32)> {
    let (x, y) = word.split_once(',')?;
    let (x, y) = (x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?);
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn page_point(word: &str, page: u32) -> Result<PagePoint, AgentError> {
    let (x, y) = point(word).ok_or_else(|| bad("A place on a page is `X,Y`, in points from its top left, as `select` gives its rectangles."))?;
    Ok(PagePoint { page, x, y })
}

pub(crate) fn char_range(word: &str) -> Result<(u32, u32), AgentError> {
    let parsed = word
        .split_once('-')
        .and_then(|(from, to)| Some((from.parse::<u32>().ok()?, to.parse::<u32>().ok()?)));
    parsed
        .filter(|(from, to)| from <= to)
        .ok_or_else(|| bad("`--chars` is `START-END`, counted in characters of `recto text`, with the end not included."))
}

/// Pages as they're read, one worker to a file.
struct Pages<'a, A: SessionAccess> {
    access: &'a A,
    id: TabId,
    /// At most [`MAX_WORKERS`], the most recently used last. Dropping one ends its worker.
    docs: Vec<(PathBuf, DocRenderer)>,
    /// What says where a drag's ends are. They're read once, and kept for as long as this command.
    ends: HashMap<u32, PageText>,
    /// Those of them that couldn't be read, which has nothing to do with having no text.
    failed_ends: HashSet<u32>,
    /// The page a reference found, if this is a pick of one: read as that page, and its characters checked against that read.
    found: Option<&'a Located>,
    /// The reference's characters have been checked against the text of the page found, which was read for this.
    checked: bool,
}

impl<'a, A: SessionAccess> Pages<'a, A> {
    fn new(access: &'a A, id: TabId, found: Option<&'a Located>) -> Self {
        Self {
            access,
            id,
            docs: Vec::new(),
            ends: HashMap::new(),
            failed_ends: HashSet::new(),
            found,
            checked: false,
        }
    }

    /// The answer says how the page was found, once the page's read has checked what the reference names.
    fn attach(&self, data: &mut Value) -> Result<(), AgentError> {
        match self.found {
            Some(found) => crate::locating::attach_checked(self.access, found, self.checked, data),
            None => Ok(()),
        }
    }
}

impl<A: SessionAccess> Pages<'_, A> {
    /// A page's text, or `None` if it couldn't be read, which is a page failing and not the command.
    fn read(&mut self, position: u32) -> Result<Option<PageText>, AgentError> {
        self.read_checked(position, true)
    }

    fn read_checked(&mut self, position: u32, hidden_check: bool) -> Result<Option<PageText>, AgentError> {
        let id = self.id;
        let mut source = self.access.with(|s| s.page_source(id, position)).ok_or_else(no_such_page)?;
        if !source.is_current() {
            return Err(source_changed(&source.path));
        }
        crate::resolve_page_source(&mut source)?;
        let is_found = self.found.filter(|found| found.page == position + 1);
        if let Some(found) = is_found {
            crate::locating::agree(found, &source)?;
        }
        // SF6: If this unencrypted page has staged in-place text edits, read the private single-page preview PDF
        // (kept outside `self.docs` so its temp directory drops immediately after extraction) so character offsets
        // and selections match `recto text` before Save.
        let page_result = if let Some((_dir, preview_path)) = crate::commands::text_edit::materialize_staged_text_preview(self.access, id, position, &source)? {
            // Respect `MAX_WORKERS` strictly before spawning the temporary preview worker.
            while self.docs.len() >= MAX_WORKERS {
                self.docs.remove(0);
            }
            let mut doc = open_for_text(&preview_path)?;
            doc.page_characters(0, true, hidden_check)
        } else {
            match self.docs.iter().position(|(path, _)| *path == source.path) {
                Some(at) => {
                    let found = self.docs.remove(at);
                    self.docs.push(found);
                }
                None => {
                    if self.docs.len() >= MAX_WORKERS {
                        self.docs.remove(0);
                    }
                    self.docs.push((source.path.clone(), open_for_text(&source.path)?));
                }
            }
            let Some((_, doc)) = self.docs.last_mut() else { return Ok(None) };
            doc.page_characters(source.page, true, hidden_check)
        };
        let page = match (page_result, is_found) {
            (Ok(page), _) => page,
            // A page nobody can read hasn't had its text changed: the refusal is the read's own, as `text --ref` has it, and the page isn't one that failed.
            (Err(error), Some(found)) if found.characters().is_some() => return Err(error.into()),
            (Err(_), _) => return Ok(None),
        };
        if let Some(found) = is_found {
            // The text as `recto text` gives it, from the same characters this read built its own from, so the offsets are the ones the pick takes.
            found.held_in(&recto_index::read_page(&page.chars, &page.boxes, false).normalized.text)?;
            self.checked = true;
        }
        Ok(Some(PageText::build(
            &page.chars,
            &page.boxes,
            page.frame,
            page.hidden_checked,
            page.copy_restricted,
        )))
    }
}

struct Held<'a>(&'a HashMap<u32, PageText>);

impl Texts for Held<'_> {
    fn page_text(&self, page: u32) -> Option<&PageText> {
        self.0.get(&page)
    }
}

/// Works out what's picked, reading only the pages a drag starts and ends on.
fn range_of<A: SessionAccess>(pick: &Pick, pages: u32, reading: &mut Pages<A>) -> Result<Range, AgentError> {
    if pick.all {
        if pick.page.is_some() || pick.to_page.is_some() || pick.chars.is_some() || pick.at.is_some() {
            return Err(bad("`--all` is the whole document, so it takes no pages or places."));
        }
        if pages == 0 {
            return Err(no_such_page());
        }
        return Ok(Range::all(pages));
    }
    let page = pick.page.ok_or_else(|| bad("It needs `--page`, or `--all`."))?;
    let first = page.checked_sub(1).filter(|first| *first < pages).ok_or_else(no_such_page)?;
    let to_page = pick.to_page.unwrap_or(page);
    if to_page < page {
        return Err(bad(
            "`--to-page` comes after `--page`. A drag that goes back up says where it starts with `--page` and where it ends with `--to-page`, the earlier page first, and comes out the same.",
        ));
    }
    let last = to_page.checked_sub(1).filter(|last| *last < pages).ok_or_else(no_such_page)?;
    if pick.chars.is_some() && pick.at.is_some() {
        return Err(bad("It's `--chars` or `--at`, not both."));
    }
    if pick.at.is_none() && (pick.to.is_some() || pick.unit.is_some()) {
        return Err(bad("`--to` and `--unit` go with `--at`."));
    }
    if let Some(word) = pick.chars {
        let (from, to) = char_range(word)?;
        return Ok(Range {
            start: Place { page: first, at: from },
            end: Place { page: last, at: to },
        });
    }
    let Some(at) = pick.at else { return Ok(Range::pages(first, last)) };
    let unit = match (pick.unit.map(PickUnit::from_word), pick.to) {
        (None, Some(_)) => Unit::Char,
        (None | Some(Some(PickUnit::Word)), _) => Unit::Word,
        (Some(Some(PickUnit::Line)), _) => Unit::Line,
        _ => Unit::Char,
    };
    let clicks = match unit {
        Unit::Char => 1,
        Unit::Word => 2,
        Unit::Line => 3,
    };
    let mut selection = Selection::default();
    selection.press(page_point(at, first)?, clicks, false);
    if let Some(to) = pick.to {
        selection.drag(page_point(to, last)?);
    } else if last != first {
        return Err(bad("`--to-page` needs `--to`, to say where on that page."));
    }
    selection.release();
    for wanted in [first, last] {
        if !reading.ends.contains_key(&wanted) {
            let text = reading.read(wanted)?;
            if text.is_none() {
                reading.failed_ends.insert(wanted);
            }
            reading.ends.insert(wanted, text.unwrap_or_default());
        }
    }
    selection.range(&Held(&reading.ends)).ok_or_else(no_such_page)
}

/// Both commands: `rects` for what `select` gives page by page. `copy` has no use for them and goes as far as its limits.
pub(crate) fn run<A: SessionAccess>(access: &A, pick: &Pick, rects: bool) -> Result<Value, AgentError> {
    run_counted(access, pick, rects, &mut Counted::default())
}

/// What a command cost, for the tests that hold it to its limits.
#[derive(Debug, Default)]
struct Counted {
    reads: u32,
    most_workers: usize,
}

fn run_counted<A: SessionAccess>(access: &A, pick: &Pick, rects: bool, counted: &mut Counted) -> Result<Value, AgentError> {
    let (id, pages) = access.with(|s| {
        let id = select_tab(s, pick.tab)?;
        Ok::<_, AgentError>((id, s.pages().count(id)))
    })?;
    let mut reading = Pages::new(access, id, pick.found);
    let range = range_of(pick, pages, &mut reading)?;
    let (page_cap, room, time) = if rects {
        (MAX_SELECT_PAGES, MAX_SELECT_BYTES, Duration::from_secs(60))
    } else {
        (MAX_COPY_PAGES, MAX_COPY_BYTES, MAX_COPY_TIME)
    };
    let started = Instant::now();
    let last_page = range.end.page.min(pages.saturating_sub(1));
    let mut copied = CopiedText::default();
    let mut listed = Vec::new();
    let mut ran_out = None;
    let (mut start_at, mut end_at) = (None, None);
    let mut page = range.start.page;
    // Pages read ahead for their edges, which the copy reaches next, and every edge read so far that a page still to come compares with.
    let mut ahead: HashMap<u32, PageText> = HashMap::new();
    let mut edges: HashMap<u32, Vec<EdgeLine>> = HashMap::new();
    while page <= last_page {
        if page - range.start.page >= page_cap || started.elapsed() >= time {
            ran_out = Some(page);
            break;
        }
        let text = match (reading.ends.remove(&page), ahead.remove(&page)) {
            (Some(_), _) if reading.failed_ends.contains(&page) => None,
            (Some(text), _) | (None, Some(text)) => Some(text),
            (None, None) => {
                counted.reads += 1;
                reading.read(page)?
            }
        };
        counted.most_workers = counted.most_workers.max(reading.docs.len());
        let Some(text) = text else {
            copied.add_failed_page();
            if rects {
                listed.push(json!({ "page": page + 1, "failed": true, "rects": [] }));
            }
            edges.insert(page, Vec::new());
            page += 1;
            continue;
        };
        // Its first page already says so, and the same goes for the rest: the permissions are the file's. Before anything else is read.
        if !rects {
            crate::copying::refuse_unless_anyway(pick.anyway, || text.copy_restricted(), crate::copying::Copying::Text)?;
        }
        edges.insert(page, text.edge_lines().to_vec());
        for other in neighbour_pages(page, pages) {
            if edges.contains_key(&other) {
                continue;
            }
            // An end page already read, with the check, goes by that read.
            if let Some(end) = reading.ends.get(&other) {
                edges.insert(
                    other,
                    if reading.failed_ends.contains(&other) {
                        Vec::new()
                    } else {
                        end.edge_lines().to_vec()
                    },
                );
                continue;
            }
            // One the copy reaches is read as it would be then, and kept. One past the pick is read only for its edges, and a failure there is only less to compare with.
            let reaches = other > page && other <= last_page;
            counted.reads += 1;
            let read = if reaches {
                reading.read(other)?
            } else {
                reading.read_checked(other, false).ok().flatten()
            };
            counted.most_workers = counted.most_workers.max(reading.docs.len());
            edges.insert(other, read.as_ref().map(|text| text.edge_lines().to_vec()).unwrap_or_default());
            if reaches && let Some(text) = read {
                ahead.insert(other, text);
            }
        }
        edges.retain(|seen, _| *seen + chrome::NEIGHBOURS >= page);
        let leave_out = chrome_for(page, &text, pages, |other| edges.get(&other).map(Vec::as_slice));
        if rects {
            let (start, end) = range.on_page(page).unwrap_or((0, 0));
            let shapes: Vec<[f64; 4]> = text
                .rects(start, end)
                .iter()
                .map(|rect| [round(rect.x), round(rect.y), round(rect.width), round(rect.height)])
                .collect();
            let (width, height) = text.size();
            listed.push(
                json!({ "page": page + 1, "start": start.min(text.len()), "end": end.min(text.len()), "width": width, "height": height, "rects": shapes }),
            );
        }
        if page == range.start.page {
            start_at = Some(range.start.at.min(text.len()));
        }
        if page == range.end.page {
            end_at = Some(range.end.at.min(text.len()));
        }
        let room_left = copied.add_page(page, &text, &range, room, &leave_out);
        if !room_left {
            break;
        }
        page += 1;
    }
    copied.finish();
    let withheld = crate::copying::asks_anyway(pick.anyway, || copied.restricted);
    let stopped_at = copied.stopped_at.or(ran_out);
    let mut note = Vec::new();
    if withheld {
        note.push(
            "This file's permissions ask that its text isn't copied, so the text is left out. `--anyway` includes it, once the user has said to.".to_string(),
        );
    }
    if copied.hidden_left_out > 0 {
        note.push(format!("{} characters of text that looks hidden are left out.", copied.hidden_left_out));
    }
    if copied.chrome_left_out > 0 {
        note.push(format!(
            "{} characters of running heads, footers and page numbers are left out of the body text. Pick only them to copy them.",
            copied.chrome_left_out
        ));
    }
    if copied.text.is_empty() && !withheld && !range.is_empty() && copied.pages_failed == 0 && copied.pages_too_long == 0 {
        note.push("There's no text there to select. It may be a scan.".to_string());
    }
    let mut data = json!({
        "tab": id.0,
        "start": { "page": range.start.page + 1, "at": start_at },
        "end": { "page": range.end.page.min(last_page) + 1, "at": end_at },
        "chars": if withheld { None } else { Some(copied.text.chars().count()) },
        "hidden_left_out": copied.hidden_left_out,
        "chrome_left_out": copied.chrome_left_out,
        "pages_read": copied.pages_read,
        "pages_unchecked": copied.pages_unchecked,
        "pages_failed": copied.pages_failed,
        "pages_too_long": copied.pages_too_long,
        "stopped_at_page": stopped_at.map(|page| page + 1),
        "restricted": copied.restricted,
        "note": (!note.is_empty()).then(|| note.join(" ")),
        "untrusted": { "text": if withheld { None } else { Some(&copied.text) } },
    });
    if rects {
        data["pages"] = json!(listed);
    }
    reading.attach(&mut data)?;
    Ok(data)
}

fn round(value: f32) -> f64 {
    (f64::from(value) * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Direct, Level, exit, run as run_command};
    use lopdf::encryption::{EncryptionState, EncryptionVersion, Permissions};
    use recto_session::Session;
    use recto_testpdf::{Page, TempPdf, pages, text_lines};
    use std::cell::RefCell;

    fn words(line: &str, count: usize) -> Vec<u8> {
        pages(&(0..count).map(|_| Page::new(text_lines(&[line]))).collect::<Vec<_>>())
    }

    fn opened(file: &TempPdf) -> Session<crate::DrawableLoader> {
        let mut session = Session::new(crate::DrawableLoader);
        run_command(
            &mut session,
            Level::Control,
            &Command::from(crate::commands::tabs::Open {
                path: file.0.clone(),
                page: None,
            }),
        )
        .unwrap();
        session
    }

    fn whole<'a>() -> Pick<'a> {
        Pick {
            tab: &crate::tab_ref::ACTIVE,
            page: None,
            to_page: None,
            chars: None,
            at: None,
            to: None,
            unit: None,
            all: true,
            anyway: false,
            found: None,
        }
    }

    // An encrypted test file, built into memory: lopdf's eager writer is the only one that encrypts, and nothing here goes near a user's file.
    #[allow(clippy::disallowed_methods)]
    fn restricted(count: usize) -> Vec<u8> {
        let mut document = lopdf::Document::load_mem(&words("Words that ask not to be copied", count)).unwrap();
        document.trailer.set(
            "ID",
            lopdf::Object::Array(vec![
                lopdf::Object::string_literal("0123456789abcdef"),
                lopdf::Object::string_literal("0123456789abcdef"),
            ]),
        );
        let state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &document,
            owner_password: "owner",
            user_password: "",
            key_length: 128,
            permissions: Permissions::all() - Permissions::COPYABLE,
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        let mut out = Vec::new();
        document.save_to(&mut out).unwrap();
        out
    }

    /// Failure: `recto copy --all` on a file that asks not to be copied reads all of it before refusing, for minutes on a long file, when its first page already says so.
    #[test]
    fn a_restricted_file_is_refused_at_its_first_page() {
        let file = TempPdf::new("restricted.pdf", &restricted(12));
        let mut session = opened(&file);
        let mut counted = Counted::default();
        let access = Direct(RefCell::new(&mut session), None);
        let refused = run_counted(&access, &whole(), false, &mut counted).unwrap_err();
        assert_eq!((refused.code.as_str(), refused.exit), ("copy_restricted", exit::PROTECTED));
        assert_eq!(counted.reads, 1, "it knew at the first page");
    }

    /// Failure: a tab with many PDFs inserted keeps a worker running for each through `copy --all`, at up to hundreds of MiB each, since none is let go. Shown with one file more than the cap, which is where it has to let one go.
    #[test]
    fn a_copy_over_many_files_keeps_few_workers() {
        let file = TempPdf::new("main.pdf", &words("The main file", 1));
        let added: Vec<TempPdf> = (0..MAX_WORKERS)
            .map(|at| TempPdf::new("added.pdf", &words(&format!("Added file {at}"), 1)))
            .collect();
        let mut session = opened(&file);
        for one in &added {
            run_command(
                &mut session,
                Level::Control,
                &Command::from(crate::commands::editing::PageInsert {
                    tab: "active".into(),
                    path: one.0.clone(),
                    at: 1,
                }),
            )
            .unwrap();
        }
        let mut counted = Counted::default();
        let access = Direct(RefCell::new(&mut session), None);
        let answer = run_counted(&access, &whole(), false, &mut counted).unwrap();
        let text = answer["untrusted"]["text"].as_str().unwrap();
        for at in 0..MAX_WORKERS {
            assert!(text.contains(&format!("Added file {at}")), "{text}");
        }
        assert_eq!(counted.reads as usize, MAX_WORKERS + 1);
        assert!(counted.most_workers <= MAX_WORKERS, "{}", counted.most_workers);
    }

    /// Failure: a select by a reference to characters reads the page found a second time to check them (or the neighbours of a page it needn't), so `--ref`
    /// costs more worker reads than the `--page --chars` it is the same as; or it gives other words than those, or none of how the page was found.
    #[test]
    fn a_pick_by_a_character_reference_reads_what_a_page_and_chars_read() {
        let pages_of: Vec<Page> = (1..=5).map(|page| Page::new(text_lines(&[&format!("Mine page {page}")]))).collect();
        let file = TempPdf::new("mine.pdf", &pages(&pages_of));
        let mut session = opened(&file);
        let access = Direct(RefCell::new(&mut session), None);
        let tab: &TabRef = &crate::tab_ref::ACTIVE;
        let made = crate::locating::reference(&access, tab, 3, Some((0, 4))).expect("a reference to characters");
        let token = crate::locating::read_reference(made["ref"].as_str().expect("its token")).expect("a reference");
        let found = crate::locating::page_of(&access, tab, &token, crate::locating::CharsChecked::AgainstItsText).expect("found");
        let by = |page, chars, found| Pick {
            page,
            chars,
            found,
            all: false,
            ..whole()
        };
        let (mut by_ref, mut by_page) = (Counted::default(), Counted::default());
        let said = run_counted(&access, &by(Some(found.page), Some("0-4"), Some(&found)), true, &mut by_ref).expect("by reference");
        let plain = run_counted(&access, &by(Some(3), Some("0-4"), None), true, &mut by_page).expect("by page");
        assert_eq!(by_ref.reads, by_page.reads, "the reference reads no more than the pick it is");
        assert_eq!(said["untrusted"]["text"], "Mine");
        assert_eq!(said["untrusted"]["text"], plain["untrusted"]["text"]);
        assert_eq!(said["ref"]["status"], "found");
        assert!(plain.get("ref").is_none(), "a pick that wasn't by reference says nothing of one");
    }

    /// Failure: a page a drag ends on is read a second time, without the hidden-text check, as a neighbour of the page before it, so pages before it compare with an unchecked read (review of e3fc6e0), and a pick costs a worker read more than it needs. A drag over pages 2 and 3 of 6 reads its ends, then pages 1, 4 and 5 for their edges, and nothing twice.
    #[test]
    fn an_end_page_isnt_read_again_as_a_neighbour() {
        let file = TempPdf::new("six.pdf", &words("Some words on the page", 6));
        let mut session = opened(&file);
        let mut counted = Counted::default();
        let access = Direct(RefCell::new(&mut session), None);
        let pick = Pick {
            page: Some(2),
            at: Some("80,80"),
            to_page: Some(3),
            to: Some("200,80"),
            all: false,
            ..whole()
        };
        run_counted(&access, &pick, false, &mut counted).unwrap();
        assert_eq!(counted.reads, 3, "pages 1, 4 and 5, past the two ends already read");
    }

    /// Failure: the page a drag ends on can't be read, and the answer says "it may be a scan", which sends someone looking for the wrong thing. It says the page couldn't be read.
    #[test]
    fn an_end_page_that_cant_be_read_isnt_called_a_scan() {
        let file = TempPdf::new("shrinks.pdf", &words("Some words", 3));
        let mut session = opened(&file);
        std::fs::write(&file.0, words("Some words", 1)).unwrap();
        let access = Direct(RefCell::new(&mut session), None);
        let answer = run(
            &access,
            &Pick {
                page: Some(3),
                at: Some("100,100"),
                all: false,
                ..whole()
            },
            true,
        )
        .unwrap();
        assert_eq!(answer["pages_failed"], 1, "{answer}");
        assert!(answer["note"].is_null() || !answer["note"].as_str().unwrap().contains("scan"), "{answer}");
    }
}
