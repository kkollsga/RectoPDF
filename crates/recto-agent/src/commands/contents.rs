//! **The sidebar's contents as the person uses them** (step R2.3, C5f): `contents fold`, a section folded or opened as its chevron does, and `contents show`
//! and `contents stop`, what the note over a tab's contents does: the file's own shown, or generated ones, made if they aren't yet, or their making stopped.
//!
//! Generated contents come from the text of an untrusted PDF, through a helper (rule 6). These commands only start the helper, stop it and choose which list
//! the sidebar shows: none answers with a heading's words, and none widens what the helper reads, which is what `contents --generated` already asks it for.

use super::{Cmd, Cx, row_access};
use crate::Code;
use crate::generated;
use crate::table::*;
use crate::*;
use recto_session::GeneratedView;
use serde::Deserialize;
use serde_json::{Value, json};

/// A contents section folded, or opened, as its chevron does.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContentsFold {
    /// The entry's number, as `contents` gives it.
    pub entry: u32,
    #[serde(default)]
    pub tab: TabRef,
}

impl Cmd for ContentsFold {
    const TAG: &'static str = "contents_fold";
    const ROWS: &'static [Spec] = ROWS_CONTENTS_FOLD;
    const DRAWS: bool = false;
    const READS_PAGES: bool = false;
    // Which entries have sections under them is the shape of a document's contents.
    const PROTECTED_OK: bool = false;
    const ABOUT: super::About = super::About::Its;
    const WAITS: bool = false;
    /// Folded or opened against what following the place opens, so whether it's open after says whether the reader is in the section.
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::Place
    }
    fn tab(&self) -> Option<&TabRef> {
        Some(&self.tab)
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        json!({ "tab": super::log_tab(&self.tab), "entry": self.entry })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let Self { entry, tab } = self;
        cx.access.with(|s| {
            let id = select(s, tab)?;
            let open = s.toggle_contents_section(id, *entry).ok_or_else(|| {
                AgentError::new(
                    Code::NOT_A_SECTION,
                    "That entry has nothing under it in the contents the sidebar shows, so there's nothing to fold or open.",
                    exit::NOT_FOUND,
                )
                .then("`recto contents` numbers the entries, and an entry with deeper ones after it is a section.")
            })?;
            Ok(json!({ "tab": id.0, "entry": entry, "open": open }))
        })
    }
    fn human(data: &Value) -> String {
        format!(
            "{} entry {}'s section.",
            if data["open"] == true { "Opened" } else { "Folded" },
            crate::human::number(&data["entry"])
        )
    }
}

/// Which contents the sidebar shows for a tab: the file's own, or generated ones, made if they aren't yet.
#[derive(Clone, PartialEq, Eq, serde::Serialize)]
#[serde(into = "line::ContentsShow")]
pub struct ContentsShow {
    pub which: Which,
    pub tab: TabRef,
}

/// Which list of contents: the file's own, or generated ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Own,
    Generated,
}

impl Which {
    /// Every value, in the order of [`Which::WORDS`].
    pub const ALL: [Self; 2] = [Self::Own, Self::Generated];
    /// Its words on the wire, which its row offers.
    pub const WORDS: &'static [&'static str] = &["own", "generated"];

    /// Its word on the wire.
    #[must_use]
    pub fn word(self) -> &'static str {
        super::words::word_of(&Self::ALL, Self::WORDS, &self)
    }

    /// The value a word on the wire means, if it's one.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        super::words::value_of(&Self::ALL, Self::WORDS, word)
    }
}

const _: () = assert!(Which::ALL.len() == Which::WORDS.len(), "a value without a word");

/// `contents show` as it's written on the wire.
pub mod line {
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    pub struct ContentsShow {
        /// `own` or `generated`.
        pub which: String,
        #[serde(default)]
        pub tab: crate::TabRef,
    }
}

impl TryFrom<line::ContentsShow> for ContentsShow {
    type Error = AgentError;
    fn try_from(line: line::ContentsShow) -> Result<Self, AgentError> {
        let which = Which::from_word(&line.which).ok_or_else(|| {
            AgentError::new(
                Code::USAGE,
                format!("`{}` isn't a list of contents. It's `own` or `generated`.", recto_core::clean_line(&line.which)),
                exit::USAGE,
            )
        })?;
        Ok(Self { which, tab: line.tab })
    }
}

impl From<&ContentsShow> for line::ContentsShow {
    fn from(asked: &ContentsShow) -> Self {
        Self {
            which: asked.which.word().to_string(),
            tab: asked.tab.clone(),
        }
    }
}

impl From<ContentsShow> for line::ContentsShow {
    fn from(asked: ContentsShow) -> Self {
        Self::from(&asked)
    }
}

impl std::fmt::Debug for ContentsShow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        line::ContentsShow::from(self).fmt(f)
    }
}

impl Cmd for ContentsShow {
    const TAG: &'static str = "contents_show";
    const ROWS: &'static [Spec] = ROWS_CONTENTS_SHOW;
    const DRAWS: bool = false;
    const READS_PAGES: bool = false;
    const PROTECTED_OK: bool = false;
    const ABOUT: super::About = super::About::Its;
    // Generated ones not shown yet are looked for: the file's key, and the folder they're kept in.
    const WAITS: bool = true;
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::No
    }
    fn tab(&self) -> Option<&TabRef> {
        Some(&self.tab)
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        json!({ "tab": super::log_tab(&self.tab), "which": self.which.word() })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        show(cx.access, cx.actor, &self.tab, self.which)
    }
    fn human(data: &Value) -> String {
        match (data["shown"].as_str(), data["state"].as_str()) {
            (Some("own"), _) => "The sidebar shows the file's own contents.".to_string(),
            (_, Some("ready")) => "The sidebar shows generated contents.".to_string(),
            (_, Some("making")) => "The sidebar will show generated contents once they're made, in the background.".to_string(),
            (_, Some("none_found")) => "Generated contents were made, and there were no headings to list.".to_string(),
            _ => "Generated contents couldn't be made just now. The sidebar's note says why.".to_string(),
        }
    }
}

/// What the note over a tab's contents comes to once generated ones are asked to be shown: where they stand.
fn view_word(view: Option<&GeneratedView>) -> &'static str {
    match view {
        Some(GeneratedView::Ready(_)) => "ready",
        Some(GeneratedView::Making) => "making",
        Some(GeneratedView::NoneFound) => "none_found",
        Some(GeneratedView::Failed(_)) => "failed",
        Some(GeneratedView::NotKept) | None => "not_made",
    }
}

/// `contents show`, the note's Show and Generate: the file's own chosen, or generated ones, looked for with the session free if they aren't shown yet and
/// asked for if they aren't made, as the note's Generate always did.
fn show<A: SessionAccess>(access: &A, actor: crate::Actor, tab: &TabRef, which: Which) -> Result<Value, AgentError> {
    let generated = which == Which::Generated;
    let generating = if generated {
        Some(access.generating().ok_or_else(generated::no_generating)?)
    } else {
        None
    };
    let (id, look) = access.with(|s| {
        let id = select(s, tab)?;
        s.tabs_mut().choose_generated(id, generated);
        let shown = matches!(s.generated().view(id), Some(GeneratedView::Ready(_) | GeneratedView::Making));
        let look = (generated && !shown)
            .then(|| Some((s.tabs().path_of(id)?, s.tabs().tab(id)?.page_count, s.tabs().own_stamp(id))))
            .flatten();
        if look.is_some() {
            // Mark Making under the same lock as `choose_generated(id, true)` so neither `look_if_chosen`
            // nor a fast `GeneratedFinished` can observe `(generated_contents: true, view: None)` and race.
            s.set_generated_view(id, GeneratedView::Making);
        }
        Ok::<_, AgentError>((id, look))
    })?;
    if let (Some(generating), Some((path, pages, version))) = (generating, look) {
        let outcome = generated::where_they_stand(generating, &path, pages, Some(generated::Asker::of(actor)));
        access.with(|s| {
            let Some(view) = outcome else {
                if s.generated().view(id) == Some(&GeneratedView::Making) {
                    s.set_generated_view_for(id, GeneratedView::NotKept, version);
                }
                return;
            };
            // Never downgrade an already-landed Ready view back to Making, and respect a concurrent `contents stop`.
            let still_chosen = s.tabs().tab(id).is_some_and(|t| t.generated_contents);
            if view == GeneratedView::Making && (!still_chosen || matches!(s.generated().view(id), Some(GeneratedView::Ready(_)))) {
                return;
            }
            s.set_generated_view_for(id, view, version);
        });
    }
    Ok(access
        .with(|s| json!({ "tab": id.0, "shown": if generated { "generated" } else { "own" }, "state": generated.then(|| view_word(s.generated().view(id))) })))
}

/// Generated contents on their way stopped, and the file's own shown, as the note's Stop does.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContentsStop {
    #[serde(default)]
    pub tab: TabRef,
}

impl Cmd for ContentsStop {
    const TAG: &'static str = "contents_stop";
    const ROWS: &'static [Spec] = ROWS_CONTENTS_STOP;
    const DRAWS: bool = false;
    const READS_PAGES: bool = false;
    const PROTECTED_OK: bool = false;
    const ABOUT: super::About = super::About::Its;
    const WAITS: bool = false;
    fn starts_from(&self) -> super::FromPlace {
        super::FromPlace::No
    }
    fn tab(&self) -> Option<&TabRef> {
        Some(&self.tab)
    }
    fn access(&self) -> Access {
        row_access(Self::TAG)
    }
    fn route(&self) -> Runs {
        Runs::Session
    }
    fn log_details(&self) -> Value {
        json!({ "tab": super::log_tab(&self.tab) })
    }
    fn run<A: SessionAccess>(&self, cx: &mut Cx<'_, A>) -> Result<Value, AgentError> {
        let access = cx.access;
        let (id, path, making) = access.with(|s| {
            let id = select(s, &self.tab)?;
            Ok::<_, AgentError>((id, s.tabs().path_of(id), s.generated().view(id) == Some(&GeneratedView::Making)))
        })?;
        // Stopped: the helper goes, and the offer's back. Nothing's read for it.
        if let (Some(generating), Some(path)) = (access.generating(), path) {
            generating.cancel_files(Some(&[path]));
        }
        access.with(|s| s.stop_generated_contents(id));
        Ok(json!({ "tab": id.0, "stopped": making }))
    }
    fn human(data: &Value) -> String {
        if data["stopped"] == true {
            "Stopped making generated contents. The sidebar shows the file's own."
        } else {
            "Nothing was being made. The sidebar shows the file's own contents."
        }
        .to_string()
    }
}

pub(crate) const ROWS_CONTENTS_FOLD: &[Spec] = &[Spec {
    name: "contents fold",
    tag: "contents_fold",
    group: GROUP_MOVE,
    access: Access::At(Level::Control),
    summary: "Folds a section of the contents the sidebar shows, or opens it if it's folded, as the chevron beside it does. What's folded is kept with the tab. Changes nothing in the file.",
    args: &[
        Arg {
            key: "entry",
            flag: None,
            kind: Kind::Count(100_000),
            required: true,
            help: "The entry's number, as `contents` gives it (`contents --generated` when generated contents are shown). It has to have deeper entries after it.",
        },
        TAB,
    ],
    data: "`{ tab, entry, open }`: whether the section's open now.",
    examples: &["recto contents fold 3", "recto contents fold 0 --tab \"#2\""],
    ..BASE
}];

pub(crate) const ROWS_CONTENTS_SHOW: &[Spec] = &[Spec {
    name: "contents show",
    tag: "contents_show",
    group: GROUP_MOVE,
    access: Access::At(Level::Control),
    summary: "Which contents the sidebar shows for a tab, as the note over them does: the file's own, or generated ones, made from the headings on its pages if they aren't yet. Making them starts the helper in the background, as `contents --generated` does, and this answers at once. The choice is kept with the tab, and the file never changes.",
    args: &[
        Arg {
            key: "which",
            flag: None,
            kind: Kind::Choice(Which::WORDS),
            required: true,
            help: "`own` or `generated`.",
        },
        TAB,
    ],
    data: "`{ tab, shown, state }`. With `generated`, `state` is `ready`, `making`, `none_found` (made, with no headings to list), `failed` or `not_made`; `recto contents --generated` gives them.",
    examples: &["recto contents show generated", "recto contents show own --tab \"#2\""],
    ..BASE
}];

pub(crate) const ROWS_CONTENTS_STOP: &[Spec] = &[Spec {
    name: "contents stop",
    tag: "contents_stop",
    group: GROUP_MOVE,
    access: Access::At(Level::Control),
    summary: "Stops generated contents being made for a tab and shows the file's own, as the note's Stop does. Nothing's read for it.",
    args: &[TAB],
    data: "`{ tab, stopped }`: whether some were being made.",
    examples: &["recto contents stop"],
    ..BASE
}];

#[cfg(test)]
mod tests {
    use crate::{Actor, DocLoader, Level, execute, parse};
    use recto_core::{DocFacts, NONE, OpenError, Toc, TocLine};
    use recto_session::Session;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    #[derive(Clone)]
    struct Sections;

    /// Two chapters, the first with two sections under it.
    impl DocLoader for Sections {
        fn load(&self, _path: &Path) -> Result<DocFacts, OpenError> {
            let entry = |depth: u8, parent: u32, page: u32| TocLine {
                title: "A heading",
                page,
                parent,
                depth,
            };
            Ok(DocFacts {
                page_count: 8,
                byte_len: 1,
                encrypted: false,
                version: "1.7".into(),
                title: None,
                toc: Toc::from_lines(&[entry(0, NONE, 0), entry(1, 0, 1), entry(1, 0, 2), entry(0, NONE, 4)], false),
                renderer_only: false,
            })
        }
    }

    fn one_tab() -> Mutex<Session<Sections>> {
        let mut session = Session::new(Sections);
        session.open(&PathBuf::from("/d/a.pdf")).expect("opened");
        Mutex::new(session)
    }

    fn run(session: &Mutex<Session<Sections>>, actor: Actor, line: &str) -> Result<serde_json::Value, crate::AgentError> {
        parse(line).and_then(|command| execute(session, actor, &command, &mut Vec::new()))
    }

    /// Failure (R2.3, C5f): `contents fold` folds a section other than the one `contents` numbered, says it did something to an entry with nothing under it,
    /// or lets an agent below Control fold the person's contents.
    #[test]
    fn fold_folds_the_section_contents_numbered() {
        let session = one_tab();
        let listed = run(&session, Actor::Agent(Level::ReadOnly), r#"{"cmd":"contents"}"#).expect("listed");
        let numbers: Vec<_> = listed["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["entry"].clone())
            .collect();
        assert_eq!(numbers, [0, 1, 2, 3], "each entry has its number: {listed}");
        let first = run(&session, Actor::Agent(Level::Control), r#"{"cmd":"contents_fold","entry":0}"#).expect("a section");
        let again = run(&session, Actor::Agent(Level::Control), r#"{"cmd":"contents_fold","entry":0}"#).expect("a section");
        assert_ne!(first["open"], again["open"], "a fold toggles: {first} then {again}");
        let refused = run(&session, Actor::Agent(Level::Control), r#"{"cmd":"contents_fold","entry":1}"#).expect_err("nothing under it");
        assert_eq!(refused.code, "not_a_section");
        let refused = run(&session, Actor::Agent(Level::ReadOnly), r#"{"cmd":"contents_fold","entry":0}"#).expect_err("Read-only");
        assert_eq!(refused.code, "permission_denied");
    }

    /// Failure (S5a review, F3): `contents --generated` reads the kept contents through the document's key, which may wait for the Keychain, on the window's session thread; or the plain `contents` is moved off it for nothing. Only the generated one says it waits.
    #[test]
    fn only_the_generated_contents_say_they_wait() {
        let generated = crate::parse(r#"{"cmd":"contents","generated":true}"#).expect("generated contents");
        let own = crate::parse(r#"{"cmd":"contents"}"#).expect("the file's own");
        assert!(generated.waits(), "reads through a key that may wait");
        assert!(!own.waits(), "the file's own contents read nothing that waits");
    }

    /// Failure (R2.3, C5f): with nothing to make generated contents (a session in one process), `contents show generated` changes what's shown and leaves
    /// the note waiting for them for good; or `own` and `stop` need a helper to go back to the file's own; or a word other than own or generated is taken.
    #[test]
    fn showing_contents_needs_a_helper_only_for_generated_ones() {
        let session = one_tab();
        let generated = run(&session, Actor::Person, r#"{"cmd":"contents_show","which":"generated"}"#).expect_err("no helper here");
        assert_eq!(generated.code, "no_generated_contents");
        let id = session.lock().unwrap().tabs().active().expect("a tab");
        assert!(!session.lock().unwrap().tabs().tab(id).expect("its tab").generated_contents, "nothing chosen");
        assert!(session.lock().unwrap().generated().view(id).is_none(), "and nothing waited for");
        let own = run(&session, Actor::Person, r#"{"cmd":"contents_show","which":"own"}"#).expect("the file's own");
        assert_eq!(own["shown"], "own");
        let stopped = run(&session, Actor::Person, r#"{"cmd":"contents_stop"}"#).expect("nothing to stop");
        assert_eq!(stopped["stopped"], false);
        let wrong = run(&session, Actor::Person, r#"{"cmd":"contents_show","which":"theirs"}"#).expect_err("no such list");
        assert_eq!(wrong.code, "usage");
    }

    /// Counts which way generated contents were asked for.
    #[derive(Default)]
    struct Asked {
        as_agent: Mutex<u32>,
        as_person: Mutex<u32>,
    }

    impl crate::generated::Generating for Asked {
        fn root(&self) -> &Path {
            Path::new("/nonexistent/recto-generated")
        }
        fn want(&self, _: &Path, _: recto_index::corpus::CorpusKey, _: u32) {
            *self.as_agent.lock().unwrap() += 1;
        }
        fn want_as_person(&self, _: &Path, _: recto_index::corpus::CorpusKey, _: u32) {
            *self.as_person.lock().unwrap() += 1;
        }
        fn state(&self, _: recto_index::corpus::CorpusKey) -> crate::generated::GenState {
            crate::generated::GenState::Idle
        }
        fn held(&self, _: recto_index::corpus::CorpusKey) -> Option<std::sync::Arc<recto_index::generated::Generated>> {
            None
        }
        fn read_kept(&self, _: &Path, _: recto_index::corpus::CorpusKey) -> Option<recto_index::generated::Generated> {
            None
        }
        fn cancel(&self, _: Option<recto_index::corpus::CorpusKey>) {}
        fn cancel_files(&self, _: Option<&[PathBuf]>) {}
        fn making(&self, _: Option<&[PathBuf]>) -> bool {
            false
        }
    }

    /// A session of one real file, with a generator that counts who asked.
    struct Counting {
        session: Mutex<Session<crate::DrawableLoader>>,
        asked: Asked,
    }

    impl crate::SessionAccess for Counting {
        type Loader = crate::DrawableLoader;
        fn with<R>(&self, step: impl FnOnce(&mut Session<crate::DrawableLoader>) -> R) -> R {
            step(&mut self.session.lock().unwrap())
        }
        fn generating(&self) -> Option<&dyn crate::generated::Generating> {
            Some(&self.asked)
        }
    }

    /// Failure (R2.3, S4's review): an agent's `contents show generated`, by whatever route its command arrives (the actor is what the route passes in), is asked for as the person: its ask is
    /// put ahead of the person's own waiting ask, which a person's is never given way for (`want_as_person`). Every level that may send it asks with `want`; the person's own ask is the only one that is the
    /// person's, so the counter tells the two apart (the person's own ask is counted too, so a counter that never counts fails).
    #[test]
    fn an_agents_contents_show_asks_as_an_agent_never_the_person() {
        let file = recto_testpdf::TempPdf::new(
            "ask.pdf",
            &recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&["Mine"]))]),
        );
        // A tab already waiting for them isn't asked for again, so each actor gets a session of its own.
        let asked_by = |actor: Actor| {
            let access = Counting {
                session: Mutex::new(Session::new(crate::DrawableLoader)),
                asked: Asked::default(),
            };
            access.session.lock().unwrap().open(&file.0).expect("opened");
            let command = parse(r#"{"cmd":"contents_show","which":"generated"}"#).expect("parsed");
            execute(&access, actor, &command, &mut Vec::new()).expect("a show");
            let as_agent = *access.asked.as_agent.lock().unwrap();
            let as_person = *access.asked.as_person.lock().unwrap();
            (as_agent, as_person)
        };
        for level in [Level::Control, Level::Full] {
            assert_eq!(asked_by(Actor::Agent(level)), (1, 0), "an agent at {level:?} asks as an agent");
        }
        assert_eq!(asked_by(Actor::Person), (0, 1), "and the person's own is the one that goes first");
    }

    /// Failure (real CI/local app test hang on `the_sidebar_offers_generated_contents_and_labels_them`, 2026-12-09):
    /// `contents show generated` set `tab.generated_contents = true` while leaving `session.generated().view(id)` as
    /// `None` across the unlocked `where_they_stand` call. That exposed two races: (1) `look_if_chosen` saw
    /// `(generated_contents: true, view: None)` and spawned a stale read-only `NotKept` look that later overwrote
    /// `Making` so `look_again` missed `GeneratedFinished` permanently; (2) a fast generator finishing before the
    /// second lock had `Making` overwritten over `Ready`.
    #[test]
    fn contents_show_marks_making_before_releasing_session_and_never_downgrades_ready() {
        use recto_session::GeneratedView;
        use std::sync::Arc;

        struct ProbingGenerator {
            session: Arc<Mutex<Session<crate::DrawableLoader>>>,
            saw_making_while_asking: Mutex<bool>,
            deliver_ready_during_ask: bool,
        }

        impl crate::generated::Generating for ProbingGenerator {
            fn root(&self) -> &Path {
                Path::new("/nonexistent/recto-generated")
            }
            fn want(&self, _: &Path, _: recto_index::corpus::CorpusKey, _: u32) {}
            fn want_as_person(&self, _: &Path, _: recto_index::corpus::CorpusKey, _: u32) {
                let mut s = self.session.lock().unwrap();
                let id = s.tabs().active().expect("active tab");
                *self.saw_making_while_asking.lock().unwrap() = s.generated().view(id) == Some(&GeneratedView::Making);
                if self.deliver_ready_during_ask {
                    s.set_generated_view(id, GeneratedView::Ready(Arc::new(recto_core::Toc::from_lines(&[], false))));
                }
            }
            fn state(&self, _: recto_index::corpus::CorpusKey) -> crate::generated::GenState {
                crate::generated::GenState::Queued
            }
            fn held(&self, _: recto_index::corpus::CorpusKey) -> Option<Arc<recto_index::generated::Generated>> {
                None
            }
            fn read_kept(&self, _: &Path, _: recto_index::corpus::CorpusKey) -> Option<recto_index::generated::Generated> {
                None
            }
            fn cancel(&self, _: Option<recto_index::corpus::CorpusKey>) {}
            fn cancel_files(&self, _: Option<&[PathBuf]>) {}
            fn making(&self, _: Option<&[PathBuf]>) -> bool {
                false
            }
        }

        struct ProbingAccess {
            session: Arc<Mutex<Session<crate::DrawableLoader>>>,
            generator: ProbingGenerator,
        }

        impl crate::SessionAccess for ProbingAccess {
            type Loader = crate::DrawableLoader;
            fn with<R>(&self, step: impl FnOnce(&mut Session<crate::DrawableLoader>) -> R) -> R {
                step(&mut self.session.lock().unwrap())
            }
            fn generating(&self) -> Option<&dyn crate::generated::Generating> {
                Some(&self.generator)
            }
        }

        let file = recto_testpdf::TempPdf::new(
            "race.pdf",
            &recto_testpdf::pages(&[recto_testpdf::Page::new(recto_testpdf::text_lines(&["Heading"]))]),
        );
        let session = Arc::new(Mutex::new(Session::new(crate::DrawableLoader)));
        let id = session.lock().unwrap().open(&file.0).expect("opened");
        let access = ProbingAccess {
            session: Arc::clone(&session),
            generator: ProbingGenerator {
                session: Arc::clone(&session),
                saw_making_while_asking: Mutex::new(false),
                deliver_ready_during_ask: true,
            },
        };
        let command = parse(r#"{"cmd":"contents_show","which":"generated"}"#).expect("parsed");
        let out = execute(&access, Actor::Person, &command, &mut Vec::new()).expect("show");

        assert!(
            *access.generator.saw_making_while_asking.lock().unwrap(),
            "view must already be Making before releasing the session lock so look_if_chosen cannot race with NotKept"
        );
        assert!(
            matches!(session.lock().unwrap().generated().view(id), Some(GeneratedView::Ready(_))),
            "a Ready view that landed while show() ran must never be downgraded back to Making (got {out})"
        );
    }
}
