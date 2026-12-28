//! **The thread that draws:** what it does with each job the page view asks for, outside the page view's lock but for short looks, and how it comes back
//! from a panic. Free functions over the engine's shared state: nothing here is a method, and the one lock order (the page view's, then the pending
//! place's) is the engine's own.

use crate::layout::PageBox;
use crate::paper::{DarkTile, PaperKind, dark_rgb, dim_page, dim_rgb, is_grey, turn_over};
use crate::tiles::{DrawKind, Job, JobKind, JobPlan, Outcome, Renew};
use recto_index::select::PageText;
use recto_render_service::{DocRenderer, Policy, RenderFailure, ServiceConfig, TileKind, TileRequest, TileResult};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::look::{Looks, at_rest, next_heal, tile_look};
use super::{Changed, Shared, lock, note_change, selecting_news, signal_ops, take_pending_follow, tell_selecting};

/// Opens that can be under way at once, counted in threads still in `File::open`, not in what the page view still knows of. Past this, more wait for one to return.
const MAX_OPENINGS: usize = 4;
/// How long a job waits for its file to open before the page says so. It stays being tried.
const OPEN_PATIENCE: Duration = Duration::from_secs(3);
const OPEN_LOOK: Duration = Duration::from_millis(20);
/// A page from a PDF added to this one, which has changed since: its page numbers are about the version it was, so what's there now isn't drawn as it.
const ADDED_FILE_CHANGED: &str = "This page comes from a PDF that has changed or moved since it was added, so it isn't drawn.";
/// A page from a PDF added to this one that needs a password: see [`added_needs_password`].
const ADDED_FILE_NEEDS_PASSWORD: &str = "This page comes from a PDF that needs a password, so it isn't shown here. Open that PDF to see it.";
/// What a page says while its file doesn't answer.
const NOT_ANSWERING: &str = "This file isn't answering. Its disk may have gone to sleep or been disconnected.";
/// What a page says while other files that aren't answering hold every slot for opening, so this one waits its turn.
const TOO_MANY_NOT_ANSWERING: &str = "Too many files aren't answering just now, so this one is waiting its turn.";

/// Panics of the thread that draws that it comes back from, close together. Past this it would only panic again.
const MAX_PANICS_IN_A_ROW: u32 = 4;
/// A panic this long after the last one is a new story.
const PANICS_FORGOTTEN_AFTER: Duration = Duration::from_secs(60);

/// Goes round [`run`] again if it panics, so a panic can't leave pages silently undrawn with nothing left to draw them. What's held in it, workers included, goes with it, and pages are asked for again. A few in a row means trying again won't help, and the page says so.
pub(super) fn run_guarded(shared: &Shared) {
    let mut panics_in_a_row = 0;
    let mut last_panic: Option<Instant> = None;
    loop {
        // Everything shared is behind locks that don't care about poison, and is brought back into line below.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(shared))).is_ok() {
            shared.thread_ended();
            return;
        }
        panics_in_a_row = if last_panic.is_some_and(|last| last.elapsed() < PANICS_FORGOTTEN_AFTER) {
            panics_in_a_row + 1
        } else {
            1
        };
        last_panic = Some(Instant::now());
        let give_up = panics_in_a_row >= MAX_PANICS_IN_A_ROW;
        let mut reader = lock(&shared.reader);
        reader.thread_restarted(give_up);
        let has_ops = reader.host.has_ops();
        let note = reader.note().map(str::to_string);
        let selecting = selecting_news(&mut reader);
        // Told with the view let go: whoever waits for it settled waits for this too, until the thread takes it again or has gone.
        reader.work.set_telling(!give_up);
        drop(reader);
        note_change(shared, note);
        tell_selecting(shared, selecting);
        shared.workers.restarted();
        shared.settled.notify_all();
        if has_ops {
            signal_ops(shared);
        }
        if give_up {
            shared.thread_ended();
            return;
        }
    }
}

/// **Nothing to start:** at rest as ever (but for the wait of a page held to be tried again), or, when there was a plan whose surface the system refused, a wait before it's asked again, only while it's planned
/// (`SurfaceRetry`, in `tiles/jobs.rs`). Workers are let go in the wait as at rest: memory pressure and a refused surface come together.
pub(super) fn rest_or_wait_for_a_surface(
    planned: bool,
    seen: u64,
    shared: &Shared,
    renderers: &mut HashMap<PathBuf, OpenDoc>,
    policy: &Policy,
    resting_since: &mut Option<Instant>,
) {
    // With nothing planned, before the rest is said: one walk for a click's places on a page on show, then round again, where a new view or job comes first. The thread is at rest
    // when this has nothing left to do, so whoever waits for it to rest (a quiet run's settle, a test) finds the places kept.
    if !planned && (prefetch_at_rest(shared, renderers) || at_rest(shared, renderers)) {
        return;
    }
    let retry = {
        let mut reader = lock(&shared.reader);
        // What this turn told is told: the view taken again. Resting is said under the view's lock, which whoever waits for it to rest looks under
        // (`Qa::wait_resting`), and told as it rests ([`rest`]), so the word can't fall between their look and their wait.
        all_told(shared, &mut reader);
        shared.rests(seen);
        if planned {
            Some(reader.work.surfaces.refused())
        } else {
            reader.work.surfaces.clear();
            // A page held for a look or a draw to be tried again has no event coming to ask it: the thread wakes when its wait is over, at once if it's over already (the plan was made before this rest).
            let now = Instant::now();
            // And a look kept for want of an answer, asked again by the time its page's file is due ([`next_heal`]).
            let heal = crate::tiles::relook::on_dark_paper(&mut reader)
                .and_then(|(pages, _)| next_heal(&pages, |file| renderers.get(file).map(|open| &open.looks), now));
            [reader.docs.next_hold_ends(now), heal].into_iter().flatten().min()
        }
    };
    rest(shared, renderers, policy, resting_since, retry);
}

/// **One page's click places read ahead of a click, between the thread's turns,** for a page on show of the tab showing, by the worker that has it, if there is one: so a click
/// after a pause, when the worker has been let go, is answered from what's kept and starts no worker (`host/images.rs`, `prefetch_click_places`, which says what it never does).
/// Done only here, with nothing planned for the view: never a job, nothing before a page's first pixels, and a walk is a few tens of microseconds on most pages and up to
/// about 1.7 ms on the worst of the bench files. Says whether it walked, so the thread comes round again.
fn prefetch_at_rest(shared: &Shared, renderers: &mut HashMap<PathBuf, OpenDoc>) -> bool {
    let wanted = crate::tiles::image_pick::pages_on_show(&mut lock(&shared.reader));
    let Some((pages, generation)) = wanted else { return false };
    pages.into_iter().any(|(file, page)| {
        renderers
            .get_mut(&file)
            .is_some_and(|open| recto_render_service::prefetch_click_places(&mut open.doc, page, generation))
    })
}

fn run(shared: &Shared) {
    let mut renderers: HashMap<PathBuf, OpenDoc> = HashMap::new();
    let mut wanted = lock(&shared.reader).work.wanted_files();
    let service = shared.config.service.clone().map_or_else(ServiceConfig::discover, Ok);
    let policy = shared.config.policy.clone().unwrap_or_default();
    let mut resting_since: Option<Instant> = None;
    let mut openings: HashMap<PathBuf, Receiver<Result<File, RenderFailure>>> = HashMap::new();
    loop {
        if shared.stopping.load(Ordering::SeqCst) {
            // Dropping them kills each worker and closes its file.
            renderers.clear();
            publish_workers(shared, &mut renderers);
            // Nothing more is told: whoever waits for the view isn't left waiting on the last turn's word.
            all_told(shared, &mut lock(&shared.reader));
            shared.settled.notify_all();
            return;
        }
        let seen = shared.round_begins();
        let (plan, changed) = {
            let mut reader = lock(&shared.reader);
            // What the last turn told is told: the view taken again.
            all_told(shared, &mut reader);
            let files = reader.work.wanted_files();
            if !Arc::ptr_eq(&files, &wanted) {
                wanted = files;
            }
            let told = renew(&mut reader, &mut renderers, &mut openings);
            // Said with the page view's lock let go, as a job's saying is.
            if !told.is_empty() {
                reader.work.set_telling(true);
                drop(reader);
                for (tab, pages, version) in told {
                    shared.events.file_length(tab, pages, version);
                }
                reader = lock(&shared.reader);
                all_told(shared, &mut reader);
            }
            // What the UI thread left is told of as any way of applying it tells it: the selection's notice gone with a selection another pane took, say.
            // And what planning decided of a click's image with no job (`tiles/image_pick.rs`): the app's to hear it now, as no job's end may come to tell it.
            let followed = take_pending_follow(shared, &mut reader);
            let plan = reader.next_plan();
            let changed = (followed || reader.pointer.has_image_news()).then(|| Changed::of(&mut reader));
            reader.work.set_telling(changed.is_some());
            (plan, changed)
        };
        if let Some(changed) = changed {
            changed.tell(shared);
        }
        // Its surface is made with the lock let go, which the UI thread needs on every scroll.
        let planned = plan.is_some();
        let job = plan.and_then(JobPlan::ready);
        let_go_of_unwanted(shared, &mut renderers, &wanted);
        forget_finished_openings(&mut openings, &wanted);
        publish_workers(shared, &mut renderers);
        let Some(job) = job else {
            if !planned
                && (prefetch_at_rest(shared, &mut renderers)
                    || at_rest(shared, &mut renderers)
                    || render_thumbnail_at_rest(shared, &mut renderers, &mut openings, &service, &policy))
            {
                continue;
            }
            rest_or_wait_for_a_surface(planned, seen, shared, &mut renderers, &policy, &mut resting_since);
            continue;
        };
        resting_since = None;
        {
            let mut reader = lock(&shared.reader);
            all_told(shared, &mut reader);
            reader.work.note_started(&job, None);
        }
        // The one check every job meets before its file is read, links included.
        let (refused, own) = refused_now(shared, &job);
        if matches!(job.kind, JobKind::Links) {
            read_links(shared, &renderers, job, refused.is_some(), own);
            continue;
        }
        let mut file_changed = false;
        let outcome = if let Some(message) = refused {
            match job.kind {
                JobKind::Text { .. } => Outcome::TextFailed,
                _ => Outcome::PageFailed {
                    message: message.to_string(),
                    may_pass: false,
                },
            }
        } else {
            match renderer_for(shared, &mut renderers, &mut openings, job.tab, &job.file, &service, &policy) {
                // Refused before anything's said of the file: a job a renderer keyed to another tab won't serve tells this tab nothing of the file's version,
                // length or replacement, as before `job_on` (which refuses it too, for the heal).
                Ok(open) if !open.serves(job.tab, own) => document_failed(RenderFailure::NeedsPassword),
                Ok(open) => {
                    let outcome = job_on(shared, open, &job, own);
                    file_changed = seen_replaced(open) | std::mem::take(&mut open.replaced);
                    if file_changed {
                        open.looks.clear();
                        open.length_told = false;
                        if let Some(thumbs) = shared.config.thumbnails.as_ref() {
                            thumbs.clear();
                        }
                        shared.events.file_replaced(job.tab);
                    }
                    // Which version a worker has, before what it drew is kept, so that's what it's kept as.
                    if let Some(version) = open.doc.known_version() {
                        lock(&shared.reader).note_version(&job.file, version);
                    }
                    // Said only to the tab whose own file it is, and marked said only then: a job for a tab with this file's pages added would otherwise use
                    // up the saying, and the owner, woken from its sleep file, stay unchecked for good.
                    if !open.length_told
                        && let (Some(pages), Some(version)) = (open.doc.known_page_count(), open.doc.known_version())
                        && lock(&shared.reader).docs.is_own_file(job.tab, &job.file)
                    {
                        open.length_told = true;
                        shared.events.file_length(job.tab, pages, version);
                    }
                    outcome
                }
                Err(Unopened::Failed(failure)) => open_failed(failure),
                Err(Unopened::NotWanted) => Outcome::Cancelled,
                Err(Unopened::NotAnswering) => Outcome::PageFailed {
                    message: NOT_ANSWERING.to_string(),
                    may_pass: true,
                },
                Err(Unopened::Busy) => Outcome::PageFailed {
                    message: TOO_MANY_NOT_ANSWERING.to_string(),
                    may_pass: true,
                },
            }
        };
        let outcome = if own { outcome } else { as_an_added_files(outcome, &job) };
        // A renderer this job opened with a password for another tab's file goes now, not when the thread next comes round, which may be a long rest.
        let_go_of_unwanted(shared, &mut renderers, &wanted);
        publish_workers(shared, &mut renderers);
        job_ended(shared, job, outcome, file_changed);
    }
}

/// **What the thread told of its last turn is told,** said with the view's lock held: whoever waits for the view settled is woken, as it may be settled
/// now, and the thread may go straight on to work that settles nothing in view (drawing for a tab off screen's place), which tells nobody till it ends.
pub(super) fn all_told(shared: &Shared, reader: &mut crate::tiles::Reader) {
    if reader.work.set_telling(false) {
        shared.settled.notify_all();
    }
}

/// **A job's end:** taken into the view under its lock (a file found changed first, and a text job's read dropped with it), then told with the lock let go:
/// the note, the selection's notice, the page drawn, and the host's word that there are layers. Until this thread takes the view again, the view isn't
/// settled (`Work::telling`), as what's told may queue the session's work.
fn job_ended(shared: &Shared, job: Job, outcome: Outcome, file_changed: bool) {
    job_ended_with(shared, job, outcome, file_changed, |_| {});
}

/// [`job_ended`], with `before` run under the same hold of the view just before the job is taken into it: what the page view is to do together with it (`engine/look/heal.rs`: the old tiles dropped as the new preview lands, so the host hears both in one batch).
pub(super) fn job_ended_with(shared: &Shared, job: Job, outcome: Outcome, file_changed: bool, before: impl FnOnce(&mut crate::tiles::Reader)) {
    let drawn = match (&job.kind, &outcome) {
        (
            JobKind::Draw {
                what: DrawKind::Tile | DrawKind::Region,
                ..
            },
            Outcome::Drawn { .. },
        ) => Some(None),
        (JobKind::Draw { .. }, Outcome::PageFailed { .. }) => Some(Some("page_failed")),
        _ => None,
    };
    let (tab, page, asked) = (job.tab, job.position, job.asked);
    let mut reader = lock(&shared.reader);
    if file_changed {
        reader.file_changed(tab);
    }
    // What a text job read isn't about what's selected now, if that's gone with the file.
    let outcome = if file_changed && matches!(job.kind, JobKind::Text { .. }) {
        Outcome::Cancelled
    } else {
        outcome
    };
    before(&mut reader);
    reader.finish(job, outcome);
    take_pending_follow(shared, &mut reader);
    let has_ops = reader.host.has_ops();
    let note = reader.note().map(str::to_string);
    let selecting = selecting_news(&mut reader);
    // Its end is told with the view let go: until this thread takes the view again, the view isn't settled, as what's told may queue the session's work.
    reader.work.set_telling(true);
    drop(reader);
    shared.before_telling();
    note_change(shared, note);
    tell_selecting(shared, selecting);
    if let Some(failure) = drawn {
        shared.events.page_drawn(tab, page, failure, asked);
    }
    if has_ops {
        signal_ops(shared);
    }
    shared.settled.notify_all();
}

/// **What's been asked of the renderers since the thread last came round** ([`Renew`]): one with the wrong version open is dropped, which kills its worker and
/// closes its file, and the next job opens what's there now; one whose tab is being shown keeps its worker, which says the file's length again to that tab
/// now if it knows it (a view kept whole has nothing left to draw, so no job would come to say it), or at its next job if it doesn't yet. Says what's to be
/// said, for after the page view's lock is let go.
fn renew(
    reader: &mut crate::tiles::Reader,
    renderers: &mut HashMap<PathBuf, OpenDoc>,
    openings: &mut HashMap<PathBuf, Receiver<Result<File, RenderFailure>>>,
) -> Vec<(u32, u32, u64)> {
    let mut told = Vec::new();
    for (file, how) in reader.work.take_renewals() {
        match how {
            Renew::Reopen => {
                renderers.remove(&file);
                openings.remove(&file);
            }
            Renew::TellLength(tab) => {
                let Some(open) = renderers.get_mut(&file) else { continue };
                match (open.doc.known_page_count(), open.doc.known_version()) {
                    (Some(pages), Some(version)) if reader.docs.is_own_file(tab, &file) => {
                        open.length_told = true;
                        told.push((tab, pages, version));
                    }
                    _ => open.length_told = false,
                }
            }
        }
    }
    told
}

/// With nothing to do, this thread is asleep and costs nothing, but for a worker holding a heavy page's memory: see [`big_workers_rest`]. With `retry`, a
/// surface is waited for, and the thread wakes by then at the latest. Idle workers go here when the system asks for memory, whichever it is.
fn rest(shared: &Shared, renderers: &mut HashMap<PathBuf, OpenDoc>, policy: &Policy, resting_since: &mut Option<Instant>, retry: Option<Duration>) {
    shared.settled.notify_all();
    if shared.workers.take_idle_ask() {
        for open in renderers.values_mut() {
            open.doc.kill_worker();
        }
        publish_workers(shared, renderers);
    }
    match (big_workers_rest(renderers, policy, resting_since), retry) {
        (None, None) => std::thread::park(),
        // Let go just now: the loop says so before it rests again.
        (Some(left), None) if left.is_zero() => {}
        (Some(left), None) => std::thread::park_timeout(left),
        // Waiting for a surface, or for a held page's wait to end: told here, as the loop would only find the same again, and the wait isn't cut short.
        (Some(left), Some(retry)) if left.is_zero() => {
            publish_workers(shared, renderers);
            std::thread::park_timeout(retry);
        }
        (left, Some(retry)) => std::thread::park_timeout(left.map_or(retry, |left| left.min(retry))),
    }
}

/// **A worker holding a lot, which only goes when it does, is let go once nothing has been done for the person for a while that depends on how much** ([`Policy::heavy_rest`]):
/// over the retirement line (64 MiB) after `after` (3 s), and over `over_bytes` (48 MiB) but not over that after `gently_after` (12 s), as a heavy page at rest doesn't hold
/// hundreds of megabytes for the 30 s of the idle rule. The gentler wait is because a worker between the two lines is a page that a person reads on from: the turn after a rest
/// costs a new worker, an open and a page load (265 ms against 51 on the shaded NASA page, measured 2026-11-16), so it isn't let go in an ordinary pause. Looked at only when this
/// thread is about to rest with nothing to do ([`rest`], and so also while a surface is waited for): drawing for a tab off screen's place isn't a rest and doesn't look.
/// Says how long is left to the next one, zero when some have just been let go (the loop publishes that before it rests again), or `None` when no worker is that big.
fn big_workers_rest(renderers: &mut HashMap<PathBuf, OpenDoc>, policy: &Policy, resting_since: &mut Option<Instant>) -> Option<Duration> {
    let rule = policy.heavy_rest;
    let waits: Vec<(PathBuf, Duration)> = renderers
        .iter_mut()
        .filter_map(|(path, open)| {
            let footprint = open.doc.worker_footprint()?;
            let wait = if footprint > policy.retire_bytes {
                rule.after
            } else if footprint > rule.over_bytes {
                rule.gently_after
            } else {
                return None;
            };
            Some((path.clone(), wait))
        })
        .collect();
    if waits.is_empty() {
        *resting_since = None;
        return None;
    }
    let rested = resting_since.get_or_insert_with(Instant::now).elapsed();
    let mut next: Option<Duration> = None;
    let mut let_go = false;
    for (path, wait) in waits {
        match wait.checked_sub(rested).filter(|left| !left.is_zero()) {
            Some(left) => next = Some(next.map_or(left, |soonest| soonest.min(left))),
            None => {
                if let Some(open) = renderers.get_mut(&path) {
                    open.doc.kill_worker();
                    let_go = true;
                }
            }
        }
    }
    Some(if let_go { Duration::ZERO } else { next.unwrap_or_default() })
}

/// A page's links, read from the file's structure, here and with no worker.
fn read_links(shared: &Shared, renderers: &HashMap<PathBuf, OpenDoc>, job: Job, refused: bool, own: bool) {
    // Read from the file's structure, here and with no worker. Only a file a worker already has open and answering, so a disk gone to sleep holds this thread no longer than a draw would: a page that isn't drawn yet has its links read when it is.
    // Through the renderer's own open file and its password, so the links are of the version being drawn, a protected file's too. A file seen replaced and not taken up yet offers none: they'd be the new version's over the old pages.
    // A page [`refused_now`] refuses (the tab's own pages withheld, or an added PDF changed) offers none either: they'd be of a version its page isn't.
    let links = renderers
        .get(&job.file)
        .filter(|_| !refused)
        .filter(|open| !open.replaced && !open.doc.file_seen_changed() && open.serves(job.tab, own))
        .and_then(|open| {
            open.doc.read_structure(|file, password| {
                recto_core::nav::page_links_in(file, password, &[job.source_page])
                    .ok()
                    .and_then(|read| read.into_iter().next())
                    .map(|(_, links)| Arc::new(links))
            })
        });
    let mut reader = lock(&shared.reader);
    let outcome = match links {
        Some(found) => Outcome::Links(found),
        None => Outcome::Cancelled,
    };
    reader.finish(job, outcome);
    drop(reader);
    shared.settled.notify_all();
}

fn publish_workers(shared: &Shared, renderers: &mut HashMap<PathBuf, OpenDoc>) {
    let mut walled = 0;
    let mut starved = (0u32, 0u32);
    let by_file: Vec<(PathBuf, u32)> = renderers
        .iter_mut()
        .filter_map(|(path, open)| {
            let stats = open.doc.stats();
            starved = (starved.0.saturating_add(stats.too_busy), starved.1.saturating_add(stats.deadline_kills));
            let pid = open.doc.worker_pid()?;
            walled += u32::from(open.doc.worker_walled() == Some(true));
            Some((path.clone(), pid))
        })
        .collect();
    shared.workers.publish(by_file, walled, starved);
}

/// **Only hot and warm tabs' files keep a renderer, and one given a password the person typed only while the tab it was given for holds it as its own
/// file** ([`OpenDoc::keyed_for`]). Dropping one kills its worker and closes its file. A keyed one is a password the person typed, and no job of a tab
/// that only adds its file may use it, so it isn't held for one: otherwise it outlived the tab it was typed for, and a tab opened on the file again, not
/// marked protected as no key was held to read it with, drew on it with nobody asked (the second review of the measured faults). Nor is it held for
/// another tab whose own file is the same: one opened on the file again before this thread came round, with a job of another tab's under way as the
/// first was closed (a whole-suite run of 2026-11-14), would be that tab.
fn let_go_of_unwanted(shared: &Shared, renderers: &mut HashMap<PathBuf, OpenDoc>, wanted: &[PathBuf]) {
    renderers.retain(|path, open| wanted.contains(path) && open.keyed_for.is_none_or(|tab| lock(&shared.reader).docs.is_own_file(tab, path)));
}

/// A file's renderer, and what's been decided about its pages on dark paper. Each page gets one decision, however many tiles it comes to, at whatever scale.
pub(super) struct OpenDoc {
    /// Whoever's asked has been told how long this file is.
    length_told: bool,
    pub(super) doc: DocRenderer,
    /// Of the file that's open now. A replacement clears them before anything goes by them: see [`seen_replaced`].
    pub(super) looks: Looks,
    /// The file's been seen to be another one in the middle of a job, and whoever's asked hasn't been told yet.
    pub(super) replaced: bool,
    /// Its worker was given a password the person typed, and the tab whose job opened it then: for that tab's jobs on its own file, and no other's
    /// ([`OpenDoc::serves`], [`added_needs_password`]). **The key ends with that tab:** a renderer with it is kept only while that tab is held, hot or warm,
    /// with this as its own file ([`let_go_of_unwanted`]), not as long as any tab wants the path, as a document with a page added from the file does, nor
    /// for another tab on the same file. Dropping it kills its worker, whose copy of the password goes with the process, and lets go of its share of the
    /// key, which is overwritten when the keyring lets go too: the keyring keeps a key only while a tab has its file open, cold ones included, so the
    /// password ends when the last tab that owns it closes. `None`: opened with no password, for any tab.
    keyed_for: Option<u32>,
}

/// Renders at most ONE pending sidebar thumbnail during the owning engine's at-rest cycle (strictly below
/// visible tiles), enforcing a single app-wide in-flight draw, non-blocking opens, full inode+content stamp
/// checks, password/withhold isolation, hidden-highlight sets, and generation-checked cache insertion.
fn render_thumbnail_at_rest(
    shared: &Shared,
    renderers: &mut HashMap<PathBuf, OpenDoc>,
    openings: &mut HashMap<PathBuf, Receiver<Result<File, RenderFailure>>>,
    service: &Result<ServiceConfig, RenderFailure>,
    policy: &Policy,
) -> bool {
    let Some(thumbs) = shared.config.thumbnails.as_ref() else {
        return false;
    };
    // Read hot_tab & urgent work WITHOUT consuming any pending plan (e.g. links_plan) and BEFORE touching `thumbs` mutex (Astra M2 Round 3 #3).
    let hot_tab = {
        let reader = lock(&shared.reader);
        if crate::tiles::plan::has_urgent_work(&reader) {
            return false;
        }
        reader.docs.hot_tab()
    };
    let Some(hot_tab) = hot_tab else {
        return false;
    };
    let Some((want, _in_flight)) = thumbs.pop_next_for(hot_tab) else {
        return false;
    };
    // Register a cancellable thumbnail generation BEFORE opening any renderer so BOTH file-open waits and
    // worker size/render jobs cancel immediately if visible canvas work arrives (Astra M2 Round 3 #4).
    let generation = {
        let mut reader = lock(&shared.reader);
        if !crate::tiles::plan::is_window_open(&reader)
            || reader.docs.hot_tab() != Some(want.tab)
            || crate::tiles::plan::has_urgent_work(&reader)
            || recto_core::blank::parse_blank_virtual_path(&want.key.path).is_some()
            || reader.docs.withholds(want.tab, &want.key.path)
        {
            return true;
        }
        reader.work.begin_thumbnail(want.tab, None)
    };
    struct ThumbRunGuard<'a> {
        shared: &'a Shared,
        generation: u64,
    }
    impl Drop for ThumbRunGuard<'_> {
        fn drop(&mut self) {
            lock(&self.shared.reader).work.end_thumbnail(self.generation);
        }
    }
    let _thumb_guard = ThumbRunGuard { shared, generation };
    let Ok(open) = renderer_for(shared, renderers, openings, want.tab, &want.key.path, service, policy) else {
        return true;
    };
    if !open.serves(want.tab, want.own_file) {
        return true;
    }
    // Verify expected stamp against the already-open file descriptor (`fstat`, never blocking path I/O on the render thread — Astra M2 Round 4 #3).
    if let Some(expected) = want.expected_stamp {
        let matches = open
            .doc
            .read_structure(|file, _| recto_platform::open_file_stamp(&file).ok())
            .flatten()
            .is_some_and(|now| now.same_contents(expected) && now.inode == expected.inode);
        if !matches {
            return true;
        }
    }
    {
        let mut reader = lock(&shared.reader);
        // Recheck `running_is_wanted()` BEFORE attaching the cancel handle so a window close or deactivation
        // during `renderer_for` (while `cancel` was still `None`) stops the thumbnail immediately (Astra M2 Round 5 #2).
        if !reader.running_is_wanted() || crate::tiles::plan::has_urgent_work(&reader) || reader.docs.hot_tab() != Some(want.tab) {
            return true;
        }
        reader.work.set_cancel(open.doc.cancel_handle());
    }
    let hidden = super::selection::hidden_for(shared, want.tab, &want.key.path);
    open.doc.hidden.draw_for(want.tab, hidden);
    let is_reveal = want.key.max_edge > crate::thumbnails::MAX_THUMBNAIL_EDGE;
    let pixels = crate::thumbnails::render_from_doc(&mut open.doc, &mut open.looks, &want.key, generation);
    drop(_thumb_guard);
    // Check replacement BEFORE inserting rendered pixels (Astra M2 Round 2 SF4).
    let file_changed = seen_replaced(open) | std::mem::take(&mut open.replaced);
    if is_reveal {
        // Ephemeral Crop live-reveal PDFs are rendered once and immediately closed (0 idle handles/workers;
        // never emit `file_replaced` for an ephemeral temp PDF).
        renderers.remove(&want.key.path);
        if file_changed {
            return true;
        }
    } else if file_changed {
        open.looks.clear();
        open.length_told = false;
        thumbs.clear();
        shared.events.file_replaced(want.tab);
        return true;
    }
    let Some(pixels) = pixels else {
        return true;
    };
    if thumbs.insert(want.key, pixels, want.expected_generation) {
        shared.events.thumbnails_ready();
    }
    true
}

impl OpenDoc {
    /// A file open as a test has it, its worker running, with no pages decided.
    #[cfg(test)]
    pub(super) fn opened_for_test(path: &Path, keyed_for: Option<u32>) -> Self {
        let service = ServiceConfig::discover().expect("the worker is built");
        let file = DocRenderer::open_file(path).expect("the file opens");
        let mut doc = DocRenderer::with_file(file, path, None, service, Policy::default()).expect("a renderer");
        doc.page_size(0).expect("a page size starts the worker");
        Self {
            length_told: false,
            doc,
            looks: Looks::default(),
            replaced: false,
            keyed_for,
        }
    }

    /// Whether a job of `tab`'s may use this renderer, `own` saying whether the file is the tab's own: any may, with no password given it; with one, only
    /// the tab it was given for, on its own file.
    fn serves(&self, tab: u32, own: bool) -> bool {
        self.keyed_for.is_none_or(|keyed_for| keyed_for == tab && own)
    }
}

/// **The renderer has seen its file replaced: what was decided about the old one's pages goes, now, before anything goes by it.** The renderer opens the new file at the start of whichever job comes next, a draw included, so the tile that job draws is of the new file, and the look it's put on dark paper by has to be too. Says whether it had.
pub(super) fn seen_replaced(open: &mut OpenDoc) -> bool {
    if !open.doc.take_file_changed() {
        return false;
    }
    open.looks.clear();
    open.replaced = true;
    true
}

/// What's no longer wanted is forgotten, except an open whose thread is still stuck in `File::open`: forgetting that one would let the next visit to the same
/// dead file start another thread beside it, one more at every visit and none of them counted against [`MAX_OPENINGS`]. A revisit waits on the open that's under
/// way instead, and the entry goes when its thread has returned. At most [`MAX_OPENINGS`] are ever kept.
fn forget_finished_openings(openings: &mut HashMap<PathBuf, Receiver<Result<File, RenderFailure>>>, wanted: &[PathBuf]) {
    openings.retain(|path, receiver| wanted.contains(path) || matches!(receiver.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
}

/// Why there's no renderer for a job, for now or for good.
enum Unopened {
    Failed(RenderFailure),
    /// The reader left while the file was being opened, so the thread is free for what's wanted now.
    NotWanted,
    /// It hasn't answered in [`OPEN_PATIENCE`], and it's still being tried.
    NotAnswering,
    /// Other files' opens that haven't returned hold every slot ([`MAX_OPENINGS`]), so this one hasn't been tried yet. It's tried again.
    Busy,
}

/// Opens a file's renderer on a thread of its own, the one part of this that a dead volume can hold up for ever, and waits for it only while the job's still wanted. One file not answering is no reason for a healthy tab to get no tiles. The wait is a look every [`OPEN_LOOK`], and only while a file's being opened.
/// A password the keyring has for the file is given it for `tab`, the tab whose job opens it ([`OpenDoc::keyed_for`]).
/// Resolves a render job's file path on the background render thread (off UI thread and off session lock),
/// materializing virtual blank paths (`/recto-blank/...`) reconstructed by journal replay on demand.
fn resolve_render_path(path: &Path) -> Result<PathBuf, Unopened> {
    if let Some([w, h]) = recto_core::blank::parse_blank_virtual_path(path) {
        recto_core::blank::materialize_blank(w, h).map_err(|_| Unopened::Failed(RenderFailure::Unavailable))
    } else {
        Ok(path.to_path_buf())
    }
}

fn renderer_for<'a>(
    shared: &Shared,
    renderers: &'a mut HashMap<PathBuf, OpenDoc>,
    openings: &mut HashMap<PathBuf, Receiver<Result<File, RenderFailure>>>,
    tab: u32,
    path: &Path,
    service: &Result<ServiceConfig, RenderFailure>,
    policy: &Policy,
) -> Result<&'a mut OpenDoc, Unopened> {
    if !renderers.contains_key(path) {
        let config = service.as_ref().map_err(|failure| Unopened::Failed(*failure))?.clone();
        let open_path = resolve_render_path(path)?;
        if !openings.contains_key(path) {
            if openings.len() >= MAX_OPENINGS || shared.opens_waiting.load(Ordering::SeqCst) >= MAX_OPENINGS {
                return Err(Unopened::Busy);
            }
            let (sender, receiver) = sync_channel(1);
            let opening = open_path.clone();
            let waiting = shared.opens_waiting.clone();
            waiting.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            /// Counts an open down, and takes its file off the list of files being opened, when its thread ends, a panic included (a poisoned list too).
            struct Done(Arc<std::sync::atomic::AtomicUsize>, Arc<Mutex<Vec<PathBuf>>>, PathBuf);
            impl Drop for Done {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    let mut list = self.1.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(at) = list.iter().position(|path| *path == self.2) {
                        list.swap_remove(at);
                    }
                }
            }
            shared.opening.lock().unwrap_or_else(PoisonError::into_inner).push(path.to_path_buf());
            let done = Done(waiting, shared.opening.clone(), path.to_path_buf());
            let spawned = std::thread::Builder::new().name("recto-open".into()).stack_size(128 * 1024).spawn(move || {
                let _done = done;
                let _ = sender.send(DocRenderer::open_file(&opening));
            });
            // A spawn that failed dropped the closure, and its guard with it.
            spawned.map_err(|_| Unopened::Failed(RenderFailure::Unavailable))?;
            openings.insert(path.to_path_buf(), receiver);
        }
        let started = Instant::now();
        let opened = loop {
            let receiver = openings.get(path).ok_or(Unopened::Failed(RenderFailure::Unavailable))?;
            match receiver.recv_timeout(OPEN_LOOK) {
                Ok(opened) => break opened,
                Err(RecvTimeoutError::Disconnected) => break Err(RenderFailure::Unavailable),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if !lock(&shared.reader).running_is_wanted() {
                return Err(Unopened::NotWanted);
            }
            if started.elapsed() >= OPEN_PATIENCE {
                return Err(Unopened::NotAnswering);
            }
        };
        openings.remove(path);
        let file = opened.map_err(Unopened::Failed)?;
        // By the file that was opened, not whatever's at its path now.
        let key = shared
            .config
            .keys
            .as_ref()
            .filter(|keys| !keys.is_empty())
            .and_then(|keys| keys.get(recto_platform::secret::open_file_identity(&file)?));
        let keyed_for = key.is_some().then_some(tab);
        let doc = DocRenderer::with_file(file, &open_path, key, config, policy.clone()).map_err(Unopened::Failed)?;
        renderers.insert(
            path.to_path_buf(),
            OpenDoc {
                length_told: false,
                doc,
                looks: Looks::default(),
                replaced: false,
                keyed_for,
            },
        );
    }
    let open = renderers.get_mut(path).ok_or(Unopened::Failed(RenderFailure::Unavailable))?;
    Ok(open)
}

/// **A password is for the tab it was typed for** (review round 1 of the measured faults, S1). A page added to another document from a file that needs
/// one, which the loader that adds pages didn't (a crafted file the two readers see differently, as nothing else needing a password can be added), isn't
/// drawn, read or linked from with the password the person typed for that file's own tab, and its document isn't asked for one: the page says why and
/// draws nothing, as any page that can't be drawn. So nothing a password protects is shown in, pictured in the sleep file of, or read by an agent from a
/// document it wasn't typed for. Workers are shared by path, so it's the job's tab that decides, not who opened the file first. An added file that needs
/// no password is drawn as ever.
fn added_needs_password(job: &Job) -> Outcome {
    match job.kind {
        JobKind::Text { .. } => Outcome::TextFailed,
        JobKind::Links => Outcome::Cancelled,
        _ => Outcome::PageFailed {
            message: ADDED_FILE_NEEDS_PASSWORD.to_string(),
            may_pass: false,
        },
    }
}

/// **Why a job's page isn't drawn from its file, if it isn't,** and whether the file is the tab's own: the tab's own pages withheld while its unsaved
/// edits don't fit the file (`tiles/withheld.rs`), or an added PDF that's changed since its pages were added (the saved point's review: a stat, before
/// each job, since drawing goes by path). Either way the page says why and isn't drawn.
fn refused_now(shared: &Shared, job: &Job) -> (Option<&'static str>, bool) {
    let (expected, own, withheld) = {
        let reader = lock(&shared.reader);
        (
            reader.docs.expected_stamp(job.tab, &job.file),
            reader.docs.is_own_file(job.tab, &job.file),
            reader.docs.withholds(job.tab, &job.file),
        )
    };
    if withheld {
        return (Some(crate::tiles::WITHHELD_WORDS), own);
    }
    let changed =
        expected.is_some_and(|expected| !recto_platform::file_stamp(&job.file).is_ok_and(|now| now.same_contents(expected) && now.inode == expected.inode));
    (changed.then_some(ADDED_FILE_CHANGED), own)
}

/// **Whether a job may be drawn from a renderer that's already open, by the checks every job meets** ([`refused_now`], [`OpenDoc::serves`]), and if so whether the file is the tab's own. For what's done with an open renderer outside the loop's own jobs (`engine/look/heal.rs`); a draw made so ends as [`as_an_added_files`] makes it.
pub(super) fn drawable_by(shared: &Shared, open: &OpenDoc, job: &Job) -> Option<bool> {
    let (refused, own) = refused_now(shared, job);
    (refused.is_none() && open.serves(job.tab, own)).then_some(own)
}

/// What a job for a PDF added to the tab came to: a want of a password is the page's, never its document's ([`added_needs_password`]).
pub(super) fn as_an_added_files(outcome: Outcome, job: &Job) -> Outcome {
    match outcome {
        Outcome::DocumentFailed { needs_key: true, .. } => added_needs_password(job),
        outcome => outcome,
    }
}

/// A failure that's about the whole file, saying when it's for want of a password, which the app can ask for again.
fn document_failed(failure: RenderFailure) -> Outcome {
    Outcome::DocumentFailed {
        message: failure.message(),
        needs_key: matches!(failure, RenderFailure::NeedsPassword),
    }
}

/// **Every step between "this tab's job on this renderer" and the draw, in one place, for the job loop and for the healing swap alike** (`engine/look/heal.rs`), so a step added here can't be left out of one of them (the heal's preview once drew a highlight the shown tab had taken out, for want of the third). In order: a renderer keyed to another tab's password isn't drawn from, as though it had none, so its own tab is asked for it and an added page says why it isn't shown ([`OpenDoc::serves`]); the job's tab's set of hidden highlights goes to the renderer ([`super::selection::hidden_for`]); the job is made cancellable by its tab; then [`do_job`]. What comes before it, which doesn't need an open renderer ([`refused_now`], and [`drawable_by`] for a step that asks first), is the caller's, since it decides whether a renderer's opened at all. The only call of `do_job`: a source scan holds that (`engine/selection.rs`).
pub(super) fn job_on(shared: &Shared, open: &mut OpenDoc, job: &Job, own: bool) -> Outcome {
    if !open.serves(job.tab, own) {
        return document_failed(RenderFailure::NeedsPassword);
    }
    open.doc.hidden.draw_for(job.tab, super::selection::hidden_for(shared, job.tab, &job.file));
    lock(&shared.reader).work.set_cancel(open.doc.cancel_handle());
    do_job(open, job)
}

fn do_job(open: &mut OpenDoc, job: &Job) -> Outcome {
    if let JobKind::Text { check } = job.kind {
        let read = open.doc.page_characters_for(job.source_page, true, check, job.generation);
        // Told to stop, a check that didn't finish says nothing about the page, so it's as though it was never tried. What was read on the way is good, and a read that went with its worker isn't a failure of the page's.
        let stopped = open.doc.is_stale(job.generation);
        return match read {
            Ok(page) => Outcome::Text {
                text: Arc::new(PageText::build(&page.chars, &page.boxes, page.frame, page.hidden_checked, page.copy_restricted)),
                checked: check && !stopped,
            },
            Err(failure) => text_outcome(failure, stopped),
        };
    }
    let doc = &mut open.doc;
    match &job.kind {
        JobKind::Text { .. } => Outcome::TextFailed,
        // Read before a renderer's asked for: see the thread's loop.
        JobKind::Links => Outcome::Links(None),
        // A click's filter: where the tab's own worker has the page's pictures, a superset asked for a click and kept apart from dark paper's (`host/images.rs`).
        JobKind::ImageBoxes { at, .. } => {
            let places = doc.image_boxes_for_a_click(job.source_page, job.generation);
            if doc.is_stale(job.generation) {
                Outcome::Cancelled
            } else {
                Outcome::ImageUnder(crate::image_pick::under(places.as_ref(), *at))
            }
        }
        JobKind::Size => size_outcome(doc.page_size(job.source_page)),
        JobKind::Traits => {
            let read = doc.largest_image_pixels(job.source_page, job.generation);
            traits_outcome(read, doc.is_stale(job.generation))
        }
        JobKind::Draw {
            scale,
            rect,
            surface,
            what,
            paper,
        } => {
            let request = TileRequest {
                page: job.source_page,
                rect: *rect,
                scale: *scale,
                stride: surface.stride(),
                generation: job.generation,
            };
            let result = match what {
                DrawKind::Region => doc.render_region(&request, recto_proto::TILE_EDGE, surface),
                DrawKind::Tile | DrawKind::Preview => doc.render_tile(&request, surface),
            };
            match result {
                Ok(TileResult::Done(tile)) => {
                    let mut kind = tile.kind;
                    let low_res = tile.low_res.map(|low| (low.rect, low.why));
                    let low_res_scale = tile.low_res.map(|low| low.scale);
                    if *paper == PaperKind::Dark {
                        let drawn = low_res.map_or(*rect, |(drawn, _)| drawn);
                        let drawn_scale = low_res_scale.unwrap_or(*scale);
                        // A preview is a picture of the whole page, as drawn for white paper, which is what's wanted to judge it: no extra draw.
                        let whole = (*what == DrawKind::Preview && low_res.is_none()).then_some(*rect);
                        let tile = (whole.is_none() && low_res.is_none()).then_some((surface, *rect, *scale));
                        // Replaced as this was drawn, so it's of the new file, and no look of the old one's may go for it.
                        seen_replaced(open);
                        // A look gone stale or to be tried again goes nowhere: the tile isn't handed on, and what's shown of the page stays.
                        let look = tile_look(
                            &mut open.doc,
                            &mut open.looks,
                            job.source_page,
                            job.generation,
                            whole.map(|rect| (surface, rect)),
                            tile,
                            Instant::now(),
                        );
                        let size = look.as_ref().ok().and_then(|_| open.doc.page_size(job.source_page).ok());
                        let page = size.and_then(|(width, height)| recto_proto::device_size(width, height, drawn_scale).ok());
                        // Replaced after it was drawn, while its look or size was being asked: the tile's of the old file, and the look may be of either, or of a draw that failed for it. Neither is kept, and the tile's drawn again.
                        if seen_replaced(open) {
                            return Outcome::Cancelled;
                        }
                        let look = match look {
                            Ok(look) => look,
                            Err(outcome) => return outcome,
                        };
                        // What keeps no surface comes down to its one colour. With the lower-resolution version, the surface is kept whatever's in it.
                        let colour_only = *what == DrawKind::Tile && low_res.is_none();
                        let dark = look.in_tile(page, drawn);
                        let _ = surface.with_pixels(|pixels| kind = onto_dark_paper(pixels, drawn, surface.stride(), kind, dark, colour_only));
                    }
                    Outcome::Drawn { kind, low_res }
                }
                Ok(TileResult::Cancelled { .. }) => Outcome::Cancelled,
                Err(failure) => draw_failed(failure),
            }
        }
    }
}

/// What the question of a page's largest picture gives. A stale question answers zero, which isn't an answer about the page; remembering it would draw a heavy page a tile at a time. A busy Mac is held quietly, as a draw's is; a failure of the file fails it; any other says nothing of weight, so the page isn't heavy.
fn traits_outcome(read: Result<u64, RenderFailure>, stale: bool) -> Outcome {
    match read {
        Ok(_) if stale => Outcome::Cancelled,
        Ok(pixels) => Outcome::Heavy(pixels >= recto_render_service::REGION_MIN_IMAGE_PIXELS),
        Err(failure) if too_busy(failure) => Outcome::LookLater,
        Err(failure) if whole_file(failure) => document_failed(failure),
        Err(_) => Outcome::Heavy(false),
    }
}

/// What a failed read of a page's text is. Told to stop, it's as though it was never tried. A renderer the busy Mac couldn't start or open says nothing of the page's words, so there's no hold: it's asked again at once, bounded by the host's start and open counts. A text read the host bounds itself arrives as `PageReadFailed`, a failure here like any other.
fn text_outcome(failure: RenderFailure, stopped: bool) -> Outcome {
    if stopped {
        Outcome::Cancelled
    } else if too_busy(failure) {
        Outcome::LookLater
    } else {
        Outcome::TextFailed
    }
}

/// What a page-size read gives: the size, or the failure as a draw's is told (a busy Mac is held quietly).
pub(super) fn size_outcome(read: Result<(f32, f32), RenderFailure>) -> Outcome {
    match read {
        Ok((width, height)) => Outcome::Size(PageBox { width, height }),
        Err(failure) => draw_failed(failure),
    }
}

/// What a draw that failed is to the page view. The Mac too busy to run the worker says nothing of the page, so nothing's said and it's asked again after the wait, as a look to be tried again is ([`Outcome::LookLater`]); a page that can't be drawn for now may pass; the rest of a page's failures stay, and a failure of the file fails it.
pub(super) fn draw_failed(failure: RenderFailure) -> Outcome {
    match failure {
        failure if too_busy(failure) => Outcome::LookLater,
        failure if whole_file(failure) => document_failed(failure),
        failure => Outcome::PageFailed {
            message: failure.message(),
            may_pass: matches!(failure, RenderFailure::NotDrawableNow { .. }),
        },
    }
}

/// Puts one tile on dark paper, as the rule says, and says what it is now. With `colour_only` a tile of one colour needs nothing done to its pixels, as it won't keep them.
pub(crate) fn onto_dark_paper(pixels: &mut [u8], drawn: recto_proto::TileRect, stride: u32, kind: TileKind, dark: DarkTile, colour_only: bool) -> TileKind {
    match (dark, kind) {
        (DarkTile::Dim, TileKind::Blank { rgb }) if colour_only => TileKind::Blank { rgb: dim_rgb(rgb) },
        (DarkTile::TurnOver(keeps, whiten), TileKind::Blank { rgb }) if keeps.is_empty() && whiten.is_empty() && colour_only => {
            TileKind::Blank { rgb: dark_rgb(rgb) }
        }
        (DarkTile::Dim, _) => {
            dim_page(pixels, drawn.width, drawn.height, stride);
            if matches!(kind, TileKind::Blank { .. }) { TileKind::Colour } else { kind }
        }
        (DarkTile::TurnOver(keeps, whiten), _) => {
            turn_over(pixels, drawn.width, drawn.height, stride, is_grey(kind), &keeps, &whiten);
            // Part of it stays a picture, so it isn't one colour now.
            if matches!(kind, TileKind::Blank { .. }) { TileKind::Colour } else { kind }
        }
    }
}

/// What a renderer that couldn't be opened is to the job that asked: the Mac too busy to start it is held and asked again, anything else fails the document.
fn open_failed(failure: RenderFailure) -> Outcome {
    if too_busy(failure) { Outcome::LookLater } else { document_failed(failure) }
}

/// The Mac was too busy to give the worker the processor, for a page's draw or for starting or opening the renderer: it says nothing of the page or the file, so it's held and asked again, never remembered as a failure. The service bounds a run of these ([`recto_render_service::MAX_BUSY`]) and says what it was after all.
fn too_busy(failure: RenderFailure) -> bool {
    failure.is_busy()
}

/// Failures about the file or the renderer rather than one page.
fn whole_file(failure: RenderFailure) -> bool {
    !matches!(
        failure,
        RenderFailure::BadPage
            | RenderFailure::BadRequest
            | RenderFailure::TooLargeAtThisScale
            | RenderFailure::PageFailed { .. }
            | RenderFailure::PageReadFailed { .. }
            | RenderFailure::NotDrawableNow { .. }
            | RenderFailure::TooBusy { .. }
            | RenderFailure::TooBusyToStart
            | RenderFailure::OutOfResources
            | RenderFailure::ExportRefused { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use recto_render_service::KillReason;

    /// Failure (long session review): a page size the Mac was too busy to read became a page that can never pass, bare for good though it said it would be tried again. Held quietly, as a draw is.
    #[test]
    fn a_size_the_mac_was_too_busy_to_read_is_held_quietly() {
        assert!(matches!(size_outcome(Err(RenderFailure::TooBusy { page: 2 })), Outcome::LookLater));
        assert!(matches!(size_outcome(Ok((10.0, 20.0))), Outcome::Size(_)));
        assert!(matches!(
            size_outcome(Err(RenderFailure::PageReadFailed {
                page: 2,
                reason: KillReason::Deadline
            })),
            Outcome::PageFailed { may_pass: false, .. }
        ));
    }

    /// Failure (the long session, 2026-11-25): a draw the Mac was too busy to run the worker for is told to the person as a page that took too long, for good: the page stays bare and the wake never gets a first frame. It ends as [`Outcome::LookLater`], with no words and a try after the wait, and a page that really can't be drawn is still said, as it was. Seen failing with `TooBusy` mapped to a failure that can't pass.
    #[test]
    fn a_draw_the_mac_was_too_busy_for_is_held_quietly_and_a_failed_page_is_still_said() {
        assert!(matches!(draw_failed(RenderFailure::TooBusy { page: 3 }), Outcome::LookLater));
        assert!(matches!(draw_failed(RenderFailure::TooBusyToStart), Outcome::LookLater));
        assert!(matches!(
            draw_failed(RenderFailure::PageFailed {
                page: 3,
                reason: KillReason::Deadline
            }),
            Outcome::PageFailed { may_pass: false, .. }
        ));
        assert!(matches!(
            draw_failed(RenderFailure::NotDrawableNow {
                page: 3,
                why: recto_render_service::LowResWhy::HeavyBusy
            }),
            Outcome::PageFailed { may_pass: true, .. }
        ));
        assert!(matches!(
            draw_failed(RenderFailure::NeedsPassword),
            Outcome::DocumentFailed { needs_key: true, .. }
        ));
    }

    /// Failure: a page's text read that the Mac was too busy to start the renderer for is remembered as a failed page (no words, Find saying it couldn't be read) instead of asked again. A stopped read is cancelled, and any other failure is the page's. Seen failing with the busy arm gone back to `TextFailed`.
    #[test]
    fn a_busy_start_of_a_text_read_is_asked_again_and_a_stopped_read_is_cancelled() {
        assert!(matches!(text_outcome(RenderFailure::TooBusyToStart, false), Outcome::LookLater));
        assert!(matches!(text_outcome(RenderFailure::TooBusyToStart, true), Outcome::Cancelled));
        assert!(matches!(
            text_outcome(
                RenderFailure::PageFailed {
                    page: 1,
                    reason: KillReason::Deadline
                },
                false
            ),
            Outcome::TextFailed
        ));
        assert!(matches!(text_outcome(RenderFailure::Unavailable, false), Outcome::TextFailed));
    }

    /// Failure: a picture-size question the Mac was too busy to run is remembered as a page that isn't heavy, so a heavy page is drawn whole for the session; or a stale answer is kept. Busy is held quietly, the file's failure fails the file, and any other failure of the page is a page that isn't heavy. Seen failing with `TooBusy` mapped back to `Heavy(false)`.
    #[test]
    fn a_busy_traits_read_is_held_and_a_stale_one_is_not_kept() {
        assert!(matches!(traits_outcome(Err(RenderFailure::TooBusy { page: 1 }), false), Outcome::LookLater));
        assert!(matches!(traits_outcome(Err(RenderFailure::TooBusyToStart), false), Outcome::LookLater));
        assert!(matches!(
            traits_outcome(
                Err(RenderFailure::PageFailed {
                    page: 1,
                    reason: KillReason::Deadline
                }),
                false
            ),
            Outcome::Heavy(false)
        ));
        assert!(matches!(traits_outcome(Err(RenderFailure::Unavailable), false), Outcome::DocumentFailed { .. }));
        assert!(matches!(traits_outcome(Ok(0), true), Outcome::Cancelled));
        assert!(matches!(traits_outcome(Ok(u64::MAX), false), Outcome::Heavy(true)));
    }

    /// Failure: the Mac out of descriptors or memory for a moment (the renderer's file or shared memory couldn't be had) failed the whole document, "The page renderer couldn't be started", though asking again would have drawn it. `OutOfResources` is held on every path a job takes, as a busy start is, and isn't about the file; the same moment's refusal (`Unavailable`) still fails it.
    #[test]
    fn a_renderer_the_mac_was_out_of_resources_for_is_held_and_asked_again() {
        assert!(matches!(open_failed(RenderFailure::OutOfResources), Outcome::LookLater));
        assert!(matches!(draw_failed(RenderFailure::OutOfResources), Outcome::LookLater));
        assert!(matches!(size_outcome(Err(RenderFailure::OutOfResources)), Outcome::LookLater));
        assert!(matches!(text_outcome(RenderFailure::OutOfResources, false), Outcome::LookLater));
        assert!(matches!(traits_outcome(Err(RenderFailure::OutOfResources), false), Outcome::LookLater));
        assert!(!whole_file(RenderFailure::OutOfResources));
        assert!(matches!(open_failed(RenderFailure::Unavailable), Outcome::DocumentFailed { .. }));
    }

    /// Failure (2026-11-25, a full check at load 37 after an update): the renderer was slow to start on a busy Mac, and the whole document was failed for the session: "The page renderer couldn't be started", no page drawn again, Find saying a page couldn't be read. A start or open the Mac was too busy for is held on every path a job takes (a draw, a size, a renderer that couldn't be had), with no document problem; a renderer that really can't start, which the service says after a run of them, still fails the document and says so.
    #[test]
    fn a_renderer_the_mac_was_too_busy_to_start_is_held_and_one_that_cant_start_is_said() {
        assert!(matches!(draw_failed(RenderFailure::TooBusyToStart), Outcome::LookLater));
        assert!(matches!(size_outcome(Err(RenderFailure::TooBusyToStart)), Outcome::LookLater));
        assert!(!whole_file(RenderFailure::TooBusyToStart));
        for failure in [RenderFailure::Unavailable, RenderFailure::LibraryMissing, RenderFailure::StartRefused] {
            assert!(matches!(draw_failed(failure), Outcome::DocumentFailed { .. }), "{failure:?}");
            assert!(matches!(open_failed(failure), Outcome::DocumentFailed { .. }), "{failure:?}");
        }
    }

    /// Failure: a recovered blank page carries its virtual journal path (`/recto-blank/...`) with a cold
    /// materialization cache; `renderer_for`'s path resolver must materialize a real readable PDF on disk.
    #[test]
    fn renderer_path_resolution_materializes_recovered_virtual_blank_paths() {
        let vpath = PathBuf::from("/recto-blank/managed-blank-42000x59400.keptpages");
        assert!(!vpath.exists(), "virtual path must not exist directly on disk");
        let resolved = resolve_render_path(&vpath).ok().expect("renderer must materialize virtual blank path");
        assert_ne!(resolved, vpath);
        let file = DocRenderer::open_file(&resolved).expect("materialized blank PDF must open through DocRenderer");
        assert!(file.metadata().unwrap().len() > 100);
    }
}
