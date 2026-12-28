//! **Bringing the window up to date:** what the session thread publishes after each pass, and the steps it takes on the way.

use super::*;
use recto_session::trail::Stop;

/// A change to how pages are shown, as `recto view` makes it: announced only if something changed (R2.3, accident A2), as `view`'s is.
pub fn set_view(inner: &Inner, events: &mut Vec<Event>, change: impl FnOnce(&mut ViewSettings)) {
    let (was, view) = inner.host.session.with_session(|session| {
        let was = session.viewing().view();
        let mut view = was;
        change(&mut view);
        session.viewing_mut().set_view(view);
        (was, view)
    });
    if view != was {
        events.push(recto_agent::view_changed(view));
    }
}

/// The session's word for a layout, as the page view has it.
pub fn reader_spread(spread: record::Spread) -> recto_reader::layout::Spread {
    match spread {
        record::Spread::Single => recto_reader::layout::Spread::Single,
        record::Spread::TwoUp => recto_reader::layout::Spread::TwoUp,
        record::Spread::TwoUpCover => recto_reader::layout::Spread::TwoUpCover,
    }
}

/// What a page view was last told about the tab in its pane.
#[derive(Default)]
pub struct PaneSynced {
    pub tab: Option<TabId>,
    pub page: u32,
    pub pages: u32,
    pub map: PageMap,
    pub warm: Vec<u32>,
    pub spread: Option<record::Spread>,
    pub marks: super::highlight::MarksSynced,
}

/// **The link a click in `pane` landed on, followed** ([`super::controls::UiAction::LinkClicked`]), by Rust's rule: a page of this document at once, as
/// the person's jump, and Back and Forward, which come back as the command for `act` to send; a web or email address only once the sheet's been answered;
/// and anything else never, with a notice saying why. Nothing if the click landed on no link, or the app's handing off.
pub fn link_clicked(inner: &Arc<Inner>, pane: usize) -> Option<recto_agent::Command> {
    if inner.core.frozen.load(Ordering::SeqCst) {
        return None;
    }
    let engine = inner.panes.engine(&inner.engine, pane)?;
    let hit = engine.links().take_clicked()?;
    let tab = inner.panes.tab_of(pane)?;
    match hit.target {
        recto_core::nav::LinkTarget::Page { page, within } => match engine.links().position_in_same_file(hit.page, page) {
            Some(position) => return Some(super::navigation::link_to_page(tab, position, within)),
            None => person::say(
                inner.window.notices(),
                &inner.core,
                "The page this link goes to isn't in the document as it's been edited.".to_string(),
            ),
        },
        recto_core::nav::LinkTarget::History { back } => return Some(super::navigation::step(back)),
        recto_core::nav::LinkTarget::Web(address) => {
            inner.tools.prompts().ask_link(&address);
            inner.core.push(CoreCall::Reconcile);
        }
        recto_core::nav::LinkTarget::Refused(why) => person::say(inner.window.notices(), &inner.core, why.message().to_string()),
        recto_core::nav::LinkTarget::Nowhere => person::say(inner.window.notices(), &inner.core, "This link goes nowhere in this document.".to_string()),
    }
    None
}

/// **Shows a tab in a pane,** or brings what's shown up to date: another tab, another list of pages, a layout, a page an agent sent it to, or the warm tabs. A tab a pane's page view hasn't held starts from its sleep file's pictures, as any wake does.
/// Says the jump it sent, if it sent one, with the place clock the send came to; a jump it didn't send, as while the tab's file is being looked at, is left
/// waiting.
pub fn show_in_pane(inner: &Inner, engine: &Engine, synced: &mut PaneSynced, shown: &PaneSnapshot) -> Option<(TabId, Stop, u64)> {
    let id = shown.id;
    // Its file's being looked at: nothing goes on the page until that's known.
    let holding = inner.life.holding_tab() == Some(id) && synced.tab.is_none();
    if holding {
        return None;
    }
    // Before what's shown is taken up, so no tile of a tab whose pages are withheld goes on a page on the way; and again after, for a view made by it.
    engine.points().withhold_own_pages(id.0, shown.withheld);
    if synced.tab != Some(id) || synced.pages != shown.pages || synced.map != shown.map {
        let back = inner.on_disk.sleeper().queue_those_leaving(
            &sleeper::OnHand::new(&inner.host.session, &inner.panes, &inner.engine),
            id,
            inner.on_disk.starts_writer(),
        );
        // Whichever way it's been asked for, the first frame's what its sleep file has, or what was waiting to be one, if nothing's held of this tab.
        if !engine.waking().holds(id.0) {
            engine.waking().note_wake(id.0, Instant::now());
            sleeper::give_sleep_view(&inner.host.session, &inner.saver.store, engine, id, back);
        }
        engine.activate(
            id.0,
            shown.pages,
            shown.page,
            shown.map.clone(),
            &shown.warm,
            shown.saved,
            reader_spread(shown.spread),
        );
        synced.spread = Some(shown.spread);
        // What was selected comes back on the tab it was on, once.
        if let Some(selection) = inner.window.take_selection_resume(id) {
            engine
                .selection()
                .restore((selection.from_page, selection.from_char), (selection.to_page, selection.to_char));
        }
        engine.points().withhold_own_pages(id.0, shown.withheld);
        synced.marks.shown_anew();
        synced.tab = Some(id);
        synced.pages = shown.pages;
        synced.map = shown.map.clone();
        synced.page = shown.page;
        synced.warm = shown.warm.clone();
        engine.points().set_band(shown.band.map(|band| (band.page, band.lo, band.hi)));
        return send_jump(engine, shown);
    }
    if synced.spread != Some(shown.spread) {
        engine.set_spread(reader_spread(shown.spread));
        synced.spread = Some(shown.spread);
    }
    // Set with each pass, so a band the page view has woken this for is set again, and wakes it again if the top of the view is still out of it.
    engine.points().set_band(shown.band.map(|band| (band.page, band.lo, band.hi)));
    let sent = send_jump(engine, shown);
    if sent.is_some() {
        synced.page = shown.page;
    } else if synced.page != shown.page {
        engine.jump_to(shown.page);
        synced.page = shown.page;
    }
    // A warm tab closed or gone cold: what it held goes now, and not at the next switch.
    if synced.warm != shown.warm {
        engine.set_warm(&shown.warm);
        synced.warm = shown.warm.clone();
    }
    sent
}

/// **A jump lands where it says,** on its page and as far down it: even on the page the reader's on already, as Back to a place higher up the same page
/// does, and on a tab shown anew in the same look, which is shown at its page and the place kept there, the jump being newer (the red `main` of CI run
/// 43411305187: Forward to 0.8 of the way down page 5 landed at the 0.3 kept there). Says the jump if it went to the page view, with the place clock its
/// send came to.
fn send_jump(engine: &Engine, shown: &PaneSnapshot) -> Option<(TabId, Stop, u64)> {
    let stop = shown.jump?;
    let stamp = engine.jump_within(stop.page, f64::from(stop.within))?;
    Some((shown.id, stop, stamp))
}

/// **A page view for each pane, and no more,** each showing what the session has for it: one that's gone ends with what it held. The jumps sent are said
/// to the session ([`places::jumps_sent`]); one not sent, as on a pane with no page view yet, waits for the next look. Says whether any pane shows another
/// tab than it did.
fn show_in_panes(inner: &Inner, synced: &mut Synced, panes: &mut [PaneSnapshot], paper: PaperKind) -> bool {
    let queue = Arc::clone(&inner.core);
    let hidden_version = inner.panes.reading_engine(&inner.engine).selection().hidden_version();
    let (overrides_by_pane, wake_reveal_tab) =
        crate::text_editor::collect_page_overrides(inner.tools.text_editor(), &inner.host.session, panes, paper, hidden_version, move || {
            queue.push(CoreCall::Reconcile)
        });
    let count = panes.len().max(1);
    if synced.count != count {
        let window_open = !inner.window.is_closed();
        inner.panes.set_count(&inner.engine, count, paper, window_open);
        synced.count = count;
    }
    synced.panes.resize_with(count, PaneSynced::default);
    if panes.is_empty() && synced.panes[0].tab.take().is_some() {
        inner.engine.deactivate();
        super::highlight::give(&inner.engine, &mut synced.panes[0].marks, TabId(0), None, paper);
    }
    let mut changed = false;
    let mut sent = Vec::new();
    for (pane, snapshot) in panes.iter().enumerate() {
        let Some(engine) = inner.panes.engine(&inner.engine, pane) else { continue };
        changed |= synced.panes[pane].tab != Some(snapshot.id);
        super::highlight::before_showing(&engine, &mut synced.panes[pane].marks, snapshot.marks.as_ref());
        // Each jump with the page view it was sent to, by its number (`Panes::set_count`).
        let view = u8::try_from(pane).unwrap_or(u8::MAX);
        sent.extend(show_in_pane(inner, &engine, &mut synced.panes[pane], snapshot).map(|(id, stop, stamp)| (id, stop, stamp, view)));
        if let Some(overrides) = overrides_by_pane.get(pane) {
            recto_reader::engine::set_page_overrides(&engine, snapshot.id.0, overrides.clone());
            changed |= crate::page_editor::set_page_overrides(inner.tools.page_editor(), snapshot.id, overrides.clone());
        }
        if wake_reveal_tab == Some(snapshot.id) {
            recto_reader::thumbnails::wake_engine(&engine);
        }
        #[cfg(any(test, feature = "testkit"))]
        inner.serving.place_seams.pane_shown(pane);
        super::highlight::give(&engine, &mut synced.panes[pane].marks, snapshot.id, snapshot.marks.as_ref(), paper);
    }
    places::jumps_sent(inner, &sent);
    changed
}

/// Brings everything into line with the session, on the session thread. The place in a tab can move two ways, by the reader or by an agent, and each is passed to the other side.
pub fn reconcile(inner: &Inner, synced: &mut Synced, events: &mut Vec<Event>) {
    #[cfg(any(test, feature = "testkit"))]
    inner.serving.place_seams.look_began();
    let nothing_held = inner.life.holding_tab().is_none();
    // A tab about to be shown in a pane that wasn't: its file's looked at first, so nothing of a version that's been replaced goes up, held or not.
    let panes_now = inner.host.session.with_session(|session| session.panes());
    for (pane, id) in panes_now.iter().enumerate() {
        if synced.panes.get(pane).and_then(|shown| shown.tab) != Some(*id) && nothing_held {
            inner.on_disk.sleeper().look_before_showing(&inner.host.session, &inner.core, *id);
        }
    }
    // What the page views say of where they are goes in the session first, the tabs they're about to let go of among it, as a cold tab holds nothing there.
    let said = places::Said::read(inner, true);
    #[cfg(any(test, feature = "testkit"))]
    inner.serving.place_seams.look_read();
    let held = {
        let published = lock(&inner.published);
        crate::Held {
            tabs: Arc::clone(&published.tabs),
            contents: Arc::clone(&published.contents),
            sidebar: Arc::clone(&published.sidebar),
            recent_key: published.recent_key,
        }
    };
    // One look at the session for the whole pass, so what's projected is of one moment: the places the page views moved first, then everything the window shows.
    let mut facts = inner.host.session.with_session(|session| {
        let mut jumps = said.take_in_at_the_look(session, synced, events);
        let mut facts = crate::model::read_with_draft(session, &held, inner.tools.text_editor().dirty_draft_tab());
        for snapshot in &mut facts.panes {
            snapshot.jump = places::jump_for(&mut jumps, snapshot.id);
        }
        facts
    });
    // The paper first, so what's asked for next is drawn right.
    let look = crate::paper_look(facts.chosen_paper, inner.window.is_dark());
    let paper = look.kind;
    if synced.paper != Some(paper) {
        synced.paper = Some(paper);
        for engine in inner.panes.engines(&inner.engine) {
            engine.set_paper(paper);
        }
    }
    let active = facts.active;
    let comparison = facts.comparison.take();
    let pane_pages = std::mem::take(&mut facts.pane_pages);
    let shown_tab = facts.reading.shown_tab();
    // A notice about one document doesn't stay over another: a save's note, seen on the next tab, would read as being about that one.
    // The tool goes off for another tab coming forward, not for the pane read moving to another pane of the same comparison (a tab showing in one before this look).
    let moved_within_comparison = comparison.is_some() && synced.panes.iter().any(|pane| pane.tab.is_some_and(|tab| tab.0 == shown_tab));
    if inner.window.shows_tab(shown_tab) && !moved_within_comparison {
        snapshot_tool::tab_came_forward(inner);
    }
    let save = save_state_now(inner, &facts.reading);
    let problem = facts.reading_pane().and_then(|shown| shown.problem.clone());
    // The contents follow the tab being read, whichever pane it's in.
    let holding_now = inner.life.holding_tab();
    if synced.active != active && active.is_some() && holding_now != active {
        inner.window.follow_tab(active);
        synced.active = active;
    }
    let panes_changed = show_in_panes(inner, synced, &mut facts.panes, paper);
    #[cfg(any(test, feature = "testkit"))]
    inner.serving.place_seams.look_done();
    inner.panes.set_given(places::given_to_views(synced));
    let shown_tabs: Vec<TabId> = facts.panes.iter().map(|shown| shown.id).collect();
    let reading_pane = active.and_then(|id| shown_tabs.iter().position(|shown| *shown == id)).unwrap_or(0);
    let comparing = comparison.is_some();
    inner.panes.lay_out(shown_tabs, reading_pane, comparison, pane_pages);
    if panes_changed && comparing {
        inner.panes.even_out_zoom(&inner.engine);
    }
    // A file whose renderer found it needs a password the keyring has none for, as one moved to another volume or replaced while it was open, needs it again: its tab says so, and is asked about as any is.
    for engine in inner.panes.engines(&inner.engine) {
        for path in engine.take_keyless() {
            inner.host.session.with_session(|session| {
                if let Some(id) = session.tabs().for_path(&path) {
                    session.needs_password_again(id);
                }
            });
        }
    }
    // A protected tab showing with no password given is asked about, unless the person said Cancel and hasn't gone to it again, or its tries have run out.
    let (wants, active_tab) = inner.host.session.with_session(|session| {
        let tabs = session.tabs();
        (
            tabs.active().filter(|id| tabs.needs_password(*id)).and_then(|id| Some((id, tabs.path_of(id)?))),
            tabs.active(),
        )
    });
    let asked = lock(&inner.tools.prompts().passwords).tabs_asked();
    let closed: Vec<TabId> = if asked.is_empty() {
        Vec::new()
    } else {
        inner
            .host
            .session
            .with_session(|session| asked.into_iter().filter(|id| session.tabs().tab(*id).is_none()).collect())
    };
    let password_prompt = {
        let mut asks = lock(&inner.tools.prompts().passwords);
        asks.showing_tab(active_tab, &closed);
        if let Some((id, path)) = wants
            && !asks.declined(id)
        {
            asks.ask(passwords::Target::Tab(id), &path);
        }
        asks.prompt()
    };
    // A password goes with its tab: one for a file no tab has open now is let go, and overwritten.
    if !inner.keys.is_empty() {
        let open: Vec<(u64, u64)> = inner
            .host
            .session
            .with_session(|session| session.tabs().own_stamps().map(|stamp| (stamp.device, stamp.inode)).collect());
        inner.keys.keep_only(&open);
    }
    let reading_engine = inner.panes.reading_engine(&inner.engine);
    let note = crate::NoteSources {
        open_failure: inner.window.notices().open_failure(),
        save_failed: inner.saver.has_failed(),
        problem,
        session: lock(&inner.host.notice).as_deref().and_then(record::notices::words).map(str::to_string),
        compare: facts.compare_note.take(),
        engine: reading_engine.note(),
    }
    .note();
    let selection_notice = crate::SelectionSources {
        copy: reading_engine.selection().notice().map(|notice| crate::CopyNotice {
            text: notice.text,
            offers_copy_anyway: notice.offers_copy_anyway,
            fades: notice.fades,
        }),
        printing: inner.tools.printing().selection_notice(),
        tool: inner.tools.tool().selection_notice(),
        action: inner.window.notices().notice(),
        update: inner.updates.notice().map(|notice| (notice.text, notice.fades)),
    }
    .notice();
    let engine_notes: Vec<Option<String>> = if comparing {
        (0..facts.panes.len())
            .map(|pane| inner.panes.engine(&inner.engine, pane).and_then(|engine| engine.note()))
            .collect()
    } else {
        Vec::new()
    };
    let editor_changed = panes_changed | sync_page_editor(&inner.tools, &inner.host, &inner.keys, &inner.core, &mut facts, paper, &reading_engine, events);
    let model = crate::reader_view(
        &facts,
        crate::Surfaces {
            paper: look,
            note,
            selection_notice,
            pane_views: crate::pane_views(&facts.panes, active, comparing, &engine_notes),
            holding: inner.life.holding_tab().is_some(),
            first_pane_empty: synced.panes.first().is_none_or(|pane| pane.tab.is_none()),
            sidebar_width: inner.window.sidebar_width(),
            save: crate::SaveFacts {
                off: save.off,
                note: save.note,
                tooltip: save.tooltip,
            },
            print_ready: inner.tools.printing().has_ready(),
        },
    );
    let mut reader = ReaderView::from(model);
    reader.sheet = super::sheets::showing(&inner.tools);
    reader.link_prompt = lock(&inner.tools.prompts().link).clone();
    reader.password_prompt = password_prompt;
    let pane_tocs: Vec<Option<Arc<recto_core::Toc>>> = facts.panes.iter().map(|shown| shown.toc.clone()).collect();
    let crate::SidebarParts {
        view: sidebar,
        tabs,
        contents,
        rail_filled,
    } = facts.sidebar;
    let mut published = lock(&inner.published);
    published.pane_tocs = pane_tocs;
    published.recent_key = Some(facts.recent_key);
    let recent_changed = facts.recent.is_some_and(|recent| {
        let changed = *published.recent != recent;
        if changed {
            published.recent = Arc::new(recent);
        }
        changed
    });
    let changed = editor_changed
        || recent_changed
        || *published.sidebar != sidebar
        || published.reader != reader
        || published.rail_filled != rail_filled
        || !Arc::ptr_eq(&published.contents, &contents);
    if changed {
        published.tabs = tabs;
        published.sidebar = Arc::new(sidebar);
        published.reader = reader;
        published.contents = contents;
        published.rail_filled = rail_filled;
    }
    drop(published);
    if changed {
        inner.listener.model_changed();
    }
    // What's left alone comes due from here, and what's off screen may be over its budget.
    let on_hand = sleeper::OnHand::new(&inner.host.session, &inner.panes, &inner.engine);
    inner.on_disk.sleeper().after_a_call(&on_hand, &inner.core);
    // Whatever just happened may be something to keep. Nothing's written unless it really differs when its time comes.
    let (retired, journal_work) = super::page_ids::journal_work_after_a_call(&inner.host, inner.tools.page_ids());
    if retired {
        inner.saver.write_soon();
    } else {
        if journal_work {
            inner.saver.edit_made();
        }
        inner.saver.view_changed();
    }
    #[cfg(any(test, feature = "testkit"))]
    inner.serving.place_seams.look_ended();
}

#[allow(clippy::too_many_arguments)]
fn sync_page_editor(
    tools: &super::tools::Tools,
    host: &super::AppHost,
    keys: &Arc<recto_reader::engine::Keyring>,
    core: &Arc<CoreQueue>,
    facts: &mut crate::model::Facts,
    paper: PaperKind,
    reading_engine: &Engine,
    events: &mut Vec<Event>,
) -> bool {
    // Retire cached/pending thumbnails against the app-wide live set across ALL panes so one comparison pane
    // can never evict another live pane's thumbnails (Astra M2 Round 3 #5).
    let mut live_tabs: Vec<u32> = Vec::with_capacity(facts.panes.len() * 4);
    for pane in &facts.panes {
        live_tabs.push(pane.id.0);
        live_tabs.extend_from_slice(&pane.warm);
    }
    tools.page_editor().retain_live_tabs(&live_tabs);
    let page_changed = crate::page_editor::sync_from_reconcile(
        tools.page_editor(),
        facts,
        paper,
        reading_engine.selection().hidden_version(),
        &host.session,
        events,
    );
    let dirty_before = tools.text_editor().dirty_draft_tab();
    let text_changed = crate::text_editor::sync_from_reconcile(
        tools.text_editor(),
        tools.page_editor(),
        &host.session,
        keys,
        core,
        facts,
        paper.rgb(),
        tools.tool().is_on(),
    );
    let dirty_after = tools.text_editor().dirty_draft_tab();
    if dirty_after != dirty_before {
        // Acquire the session lock at most ONCE (only for cleared `dirty_before`), locate the 1-2 affected
        // tabs (O(1) fast-path via `active_index`), and mutate in-place via `Arc::make_mut` when unique (Astra S5).
        let mut updates = [(0u32, false); 2];
        let mut len = 0usize;
        if let Some(d) = dirty_after {
            updates[len] = (d.0, true);
            len += 1;
        }
        if let Some(prev) = dirty_before.filter(|p| Some(*p) != dirty_after) {
            updates[len] = (prev.0, host.session.with_session(|s| s.lists().is_edited(prev)));
            len += 1;
        }
        let active_idx = facts.sidebar.view.active_index.map(|i| i as usize);
        let mut slots = [(0usize, false); 2];
        let mut slot_len = 0usize;
        for &(tid, want) in &updates[..len] {
            let found = active_idx
                .filter(|&i| facts.sidebar.tabs.get(i).is_some_and(|r| r.tab == tid))
                .or_else(|| facts.sidebar.tabs.iter().position(|r| r.tab == tid));
            if let Some(idx) = found
                && facts.sidebar.tabs[idx].edited != want
            {
                slots[slot_len] = (idx, want);
                slot_len += 1;
            }
        }
        if slot_len > 0 {
            let tabs = Arc::make_mut(&mut facts.sidebar.tabs);
            for &(idx, want) in &slots[..slot_len] {
                tabs[idx].edited = want;
            }
            facts.sidebar.view.tabs_version = facts.sidebar.view.tabs_version.saturating_add(1);
        }
    }
    let box_changed = tools.text_editor().page_box.sync_from_reconcile(&host.session, keys, core, facts);
    page_changed || text_changed || box_changed
}

/// **What the window's Save is for the tab being read, decided by Rust.** A signed file's (SPEC decision 27): an edit a Save over it would break the signature
/// with turns Save off, and Save As says its copy won't be signed. Asked only with edits to save, off this thread, and the window's brought up to date again once
/// it's known. A file nothing can save (opened with its password, or whose readers disagree) has Save and Save As off.
fn save_state_now(inner: &Inner, reading: &crate::model::ReadingFacts) -> crate::saving::SaveState {
    let core_queue = Arc::clone(&inner.core);
    let save_ui = inner.tools.save_ui();
    let password = reading.file.as_ref().and_then(|(_, _, stamp)| inner.keys.get((stamp.device, stamp.inode)));
    let signature = if reading.edited {
        reading
            .file
            .as_ref()
            .and_then(|(id, path, stamp)| {
                save_ui.signature_facts_with_password(*id, path, *stamp, password.clone(), move || core_queue.push(CoreCall::Reconcile))
            })
            .unwrap_or_default()
    } else {
        recto_core::save::SignatureFacts::default()
    };
    let core_queue = Arc::clone(&inner.core);
    save_ui.save_state_with_password(
        signature,
        reading.needs_rewrite,
        password,
        reading
            .file
            .as_ref()
            .filter(|_| reading.edited)
            .map(|(_, path, stamp)| (path.as_path(), *stamp)),
        move || core_queue.push(CoreCall::Reconcile),
    )
}
