//! Where the session keeps its files. One folder per user, private to them. Tests and QA point it elsewhere with [`STATE_ENV`], and that override refuses the real home, so a test can't touch the
//! user's real level, log or session however it's run.

use recto_agent::Code;
use recto_agent::{AgentError, exit};
use recto_platform::local;
use recto_platform::run_folders::resolved;
use std::path::{Path, PathBuf};

/// Points the state folder somewhere else, for tests and QA. It can't raise a level: a new folder starts at Off.
pub const STATE_ENV: &str = "RECTO_STATE_DIR";

/// Longest socket path we'll use directly. `bind` allows a little more; this leaves room for nothing to go wrong.
const SOCKET_PATH_LIMIT: usize = 100;

/// Every file the session uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatePaths {
    pub root: PathBuf,
    /// The private folder the socket and lock live in.
    pub run_dir: PathBuf,
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub level: PathBuf,
    pub log: PathBuf,
    pub old_log: PathBuf,
    /// Everything that doesn't change anything, so it can't push out what does.
    pub other_log: PathBuf,
    pub old_other_log: PathBuf,
    pub overrides_log: PathBuf,
    pub old_overrides_log: PathBuf,
    /// Where a background session's own messages go.
    pub server_messages: PathBuf,
    /// Where search corpora go. With the override, inside its folder, so a QA run leaves nothing of a document anywhere else. Otherwise in the user's caches, since it can all be built again (agent report, §6.1). `.noindex` is how a folder says Spotlight should leave it alone: its page files are plain text.
    pub corpus: PathBuf,
    /// Where generated contents are kept: beside the corpus, in the user's caches, since they can all be made again. With the override, inside its folder.
    pub generated: PathBuf,
    /// Set through [`STATE_ENV`], not the user's real folder.
    pub overridden: bool,
}

impl StatePaths {
    /// The folder this run should use: the override if there is one, after refusing the real home, or else the user's own.
    pub fn from_env() -> Result<Self, AgentError> {
        match std::env::var_os(STATE_ENV) {
            Some(path) => Self::overridden(Path::new(&path)),
            None => Self::users_own(),
        }
    }

    /// The user's own folders, as a run with nothing set has them. Nothing is created.
    ///
    /// # Errors
    ///
    /// When this user's home can't be found.
    pub fn users_own() -> Result<Self, AgentError> {
        Ok(Self::at(default_root()?, false))
    }

    /// A state folder other than the user's own, after checking it isn't their home in disguise. Nothing is created until a checked path comes back.
    pub fn overridden(path: &Path) -> Result<Self, AgentError> {
        let wanted = resolved(path).ok_or_else(|| refused(path))?;
        let home = local::real_home().and_then(|home| home.canonicalize().ok()).ok_or_else(|| refused(path))?;
        // From the OS, because `$TMPDIR` can say anything, including somewhere in the home.
        let temp = local::system_temp_dir().and_then(|temp| temp.canonicalize().ok());
        if refuses_real_home(&wanted, &home, temp.as_deref()) {
            return Err(refused(path));
        }
        Ok(Self::at(wanted, true))
    }

    /// Where each document's speed-copy key is kept, wrapped under the Find key: `keys.noindex/document-keys.v1` beside the corpus, so in the user's caches (a folder of its own, since `~/Library/Caches/RectoPDF` itself may have been made open to others and a private folder is refused there), and with the override inside its folder, moving with the corpus. A method, not a field, so the struct stays within its budget and the path is known only here.
    #[must_use]
    pub fn doc_keys(&self) -> PathBuf {
        doc_keys_beside(&self.corpus)
    }

    /// Where compiled DocLang vector PDFs are cached: `doclang.noindex` beside the corpus, in the user's caches (or inside the state folder when overridden).
    #[must_use]
    pub fn doclang(&self) -> PathBuf {
        self.corpus.with_file_name("doclang.noindex")
    }

    fn at(root: PathBuf, overridden: bool) -> Self {
        let run_dir = root.join("run");
        let direct = run_dir.join("recto.sock");
        // The state folder can be too long for a socket's name, and the limit is the kernel's. Then the socket lives in a short folder of its own, named for the state folder.
        let (run_dir, socket) = if direct.as_os_str().len() <= SOCKET_PATH_LIMIT {
            (run_dir, direct)
        } else {
            let short = PathBuf::from(format!("/tmp/recto-{}", local::current_uid()));
            let name = format!("{:016x}.sock", fingerprint(root.as_os_str().as_encoded_bytes()));
            (short.clone(), short.join(name))
        };
        Self {
            lock: root.join("run").join("server.lock"),
            level: root.join("level"),
            log: root.join("activity.jsonl"),
            old_log: root.join("activity.1.jsonl"),
            other_log: root.join("activity-other.jsonl"),
            old_other_log: root.join("activity-other.1.jsonl"),
            overrides_log: root.join("activity-overrides.jsonl"),
            old_overrides_log: root.join("activity-overrides.1.jsonl"),
            server_messages: root.join("server-messages.txt"),
            corpus: if overridden {
                root.join("corpus.noindex")
            } else {
                local::real_home().map_or_else(|| root.join("corpus.noindex"), |home| default_corpus_in(&home))
            },
            generated: if overridden {
                root.join("contents.noindex")
            } else {
                local::real_home().map_or_else(
                    || root.join("contents.noindex"),
                    |home| default_corpus_in(&home).with_file_name("contents.noindex"),
                )
            },
            root,
            run_dir,
            socket,
            overridden,
        }
    }

    /// **A quiet run's state** (`AGENTS.md`: quiet runs "use temp state only"): the override, and only one that's a folder inside the system's temp folder,
    /// never the user's own. A quiet run's level starts at Full, and its QA verbs can act as the person, so a state folder named on purpose isn't enough:
    /// it has to be throwaway. `recto qa start` and the app's `--qa` both start here.
    ///
    /// # Errors
    ///
    /// `needs_temp_state`, saying what to set, when nothing was set or the folder is the user's own or outside the temp folders.
    pub fn for_quiet_run() -> Result<Self, AgentError> {
        Self::from_env()?.for_a_quiet_run()
    }

    /// [`Self::for_quiet_run`] on folders already chosen: these, if a quiet run may have them.
    ///
    /// # Errors
    ///
    /// As [`Self::for_quiet_run`].
    pub fn for_a_quiet_run(self) -> Result<Self, AgentError> {
        let paths = self;
        let real = default_root().ok().and_then(|real| resolved(&real));
        let temps = crate::quiet::temp_folders();
        if !paths.overridden || real.as_deref().is_none_or(|real| refuses_for_quiet_run(&paths.root, real, &temps)) {
            return Err(AgentError::new(
                Code::NEEDS_TEMP_STATE,
                if paths.overridden {
                    format!(
                        "A QA run's {STATE_ENV} has to be a new folder in the system's temp folder, and {} isn't.",
                        display(&paths.root)
                    )
                } else {
                    format!("A QA run needs {STATE_ENV} set to a new folder in a temp folder. It won't use the real state.")
                },
                exit::PERMISSION,
            )
            .then(format!("Set {STATE_ENV} to a new folder in a temp folder, as `mktemp -d` makes.")));
        }
        Ok(paths)
    }

    /// Makes the folders, private to this user. A folder that's already there and isn't private is refused, never fixed: it may be a trap.
    pub fn prepare(&self) -> Result<(), AgentError> {
        let failed = |path: &Path| {
            AgentError::new(
                Code::STATE_REFUSED,
                format!("The state folder {} isn't private to this user, or can't be made.", display(path)),
                exit::FAILED,
            )
            .then("Choose another folder, or check who owns this one.")
        };
        local::ensure_private_dir(&self.root).map_err(|_| failed(&self.root))?;
        local::ensure_private_dir(&self.root.join("run")).map_err(|_| failed(&self.root))?;
        local::ensure_private_dir(&self.run_dir).map_err(|_| failed(&self.run_dir))?;
        // A folder named on purpose was checked where it really was; a link planted on a part of it that was missing then would have taken it elsewhere.
        if self.overridden && self.root.canonicalize().ok().as_ref() != Some(&self.root) {
            return Err(failed(&self.root));
        }
        Ok(())
    }
}

fn display(path: &Path) -> String {
    recto_core::clean_line(&path.display().to_string())
}

fn refused(path: &Path) -> AgentError {
    AgentError::new(
        Code::STATE_REFUSED,
        format!("{STATE_ENV} can't be {}: it's the real home, or inside it.", display(path)),
        exit::PERMISSION,
    )
    .then("Point it at a new folder in a temp folder.")
}

/// The user's own folder. Under the real home, whatever `$HOME` says.
/// The user's own state folder, with no override. `recto_update::real_state_root` is the same folder, for the installer, and a test holds them to each other.
pub fn default_root() -> Result<PathBuf, AgentError> {
    local::real_home()
        .map(|home| default_root_in(&home))
        .ok_or_else(|| AgentError::new(Code::STATE_REFUSED, "This user's home folder couldn't be found.", exit::FAILED))
}

fn default_corpus_in(home: &Path) -> PathBuf {
    home.join("Library").join("Caches").join("RectoPDF").join("corpus.noindex")
}

fn default_root_in(home: &Path) -> PathBuf {
    home.join("Library").join("Application Support").join("RectoPDF").join("agent")
}

/// The rule. Refused: the home itself, any folder holding it, and anything inside it, unless that's inside the system's temp folder. A temp folder that holds the home proves nothing, so it doesn't count.
pub fn refuses_real_home(wanted: &Path, home: &Path, temp: Option<&Path>) -> bool {
    if wanted == home || home.starts_with(wanted) {
        return true;
    }
    if !wanted.starts_with(home) {
        return false;
    }
    if wanted.starts_with(default_root_in(home)) {
        return true;
    }
    !temp.is_some_and(|temp| !home.starts_with(temp) && wanted.starts_with(temp))
}

/// **The rule for a quiet run's state folder,** with every path already resolved through its links: refused when it's the user's own state folder, holds
/// it or is inside it, and unless it's inside one of the temp folders and isn't the temp folder itself. A temp folder that holds the user's own proves
/// nothing, so it doesn't count.
pub fn refuses_for_quiet_run(wanted: &Path, real: &Path, temps: &[PathBuf]) -> bool {
    if wanted.starts_with(real) || real.starts_with(wanted) {
        return true;
    }
    !temps.iter().any(|temp| wanted.starts_with(temp) && wanted != temp && !real.starts_with(temp))
}

/// Whether a path, wherever links and `..` really take it, is in this user's real home.
pub fn is_in_real_home(path: &Path) -> bool {
    let Some(home) = local::real_home().and_then(|home| home.canonicalize().ok()) else {
        return true;
    };
    resolved(path).is_none_or(|real| real.starts_with(&home) || is_inside(&real, &home))
}

/// Whether any folder up from a path is this one by what the filesystem says it is, and not by its name. `canonicalize` doesn't see through a firmlink, so `/System/Volumes/Data/...` is the same folder as the path without it, under a name that doesn't start the same.
#[cfg(unix)]
fn is_inside(path: &Path, folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(wanted) = std::fs::metadata(folder) else { return true };
    path.ancestors()
        .filter_map(|up| std::fs::metadata(up).ok())
        .any(|found| found.dev() == wanted.dev() && found.ino() == wanted.ino())
}

#[cfg(not(unix))]
fn is_inside(_path: &Path, _folder: &Path) -> bool {
    false
}

fn fingerprint(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

/// Where the document-keys file is, for a corpus root: `keys.noindex/document-keys.v1` beside it. The one place this rule is written ([`StatePaths::doc_keys`] and `DocKeys::beside` both ask it).
#[must_use]
pub fn doc_keys_beside(corpus: &Path) -> PathBuf {
    corpus.with_file_name("keys.noindex").join("document-keys.v1")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Failure: Spotlight indexes the corpus's plain text, so a closed or deleted document's words turn up in a search of the whole Mac. A folder named `.noindex` is what it leaves alone.
    #[test]
    fn the_corpus_folder_says_not_to_index_it() {
        let home = Path::new("/Users/someone");
        assert_eq!(default_corpus_in(home), Path::new("/Users/someone/Library/Caches/RectoPDF/corpus.noindex"));
        let temp = local::system_temp_dir().unwrap().join("recto-state-name");
        assert!(StatePaths::overridden(&temp).unwrap().corpus.ends_with("corpus.noindex"));
    }

    /// Failure: a test or QA run points the state folder at the user's real home, or somewhere inside it, and writes over their real level or log.
    #[test]
    fn the_override_refuses_the_real_home() {
        let home = Path::new("/Users/me");
        let temp = Some(Path::new("/private/tmp"));
        assert!(refuses_real_home(home, home, temp));
        assert!(refuses_real_home(Path::new("/Users"), home, temp), "a folder holding the home");
        assert!(refuses_real_home(Path::new("/"), home, temp));
        assert!(refuses_real_home(Path::new("/Users/me/Documents/qa"), home, temp), "inside it");
        assert!(refuses_real_home(&default_root_in(home), home, temp), "the real state folder");
        assert!(refuses_real_home(&default_root_in(home).join("sub"), home, temp));
        assert!(!refuses_real_home(Path::new("/private/tmp/qa"), home, temp));
        assert!(!refuses_real_home(Path::new("/Volumes/Other/qa"), home, temp));
        assert!(!refuses_real_home(Path::new("/Users/other/qa"), home, temp));
        // A temp folder inside the home is fine, but one holding the home proves nothing.
        assert!(!refuses_real_home(Path::new("/Users/me/tmp/qa"), home, Some(Path::new("/Users/me/tmp"))));
        assert!(refuses_real_home(Path::new("/Users/me/qa"), home, Some(home)));
        assert!(refuses_real_home(Path::new("/Users/me/qa"), home, Some(Path::new("/"))));
        assert!(refuses_real_home(Path::new("/Users/me/qa"), home, None));
    }

    /// Failure: a link to the real home passes the check, because the path as written doesn't mention it.
    #[test]
    fn a_link_to_the_home_is_seen_through() {
        let home = local::real_home().unwrap().canonicalize().unwrap();
        let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-home-link-");
        let link = temp.join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let error = StatePaths::overridden(&link).unwrap_err();
        assert_eq!(error.code, "state_refused");
        assert!(StatePaths::overridden(&home).is_err());
        assert!(StatePaths::overridden(&home.join("no-such-folder-recto/deeper")).is_err());
        std::fs::remove_file(&link).unwrap();
    }

    /// Failure: `$TMPDIR` set inside the home makes that count as a temp folder, so a test state there passes. The temp folder comes from the OS.
    #[test]
    fn tmpdir_cant_vouch_for_a_folder_in_the_home() {
        let home = local::real_home().unwrap().canonicalize().unwrap();
        let temp = local::system_temp_dir().unwrap().canonicalize().unwrap();
        assert!(!temp.starts_with(&home), "this Mac's own temp folder is outside the home");
        // SAFETY of the rule rather than of `$TMPDIR`: what's checked is only ever the OS's answer.
        assert!(refuses_real_home(&home.join("somewhere"), &home, Some(&temp)));
    }

    /// Failure: a path that climbs out of somewhere else and back into the home, or a link into it, reads as being outside.
    #[test]
    fn the_real_location_decides_what_is_in_the_home() {
        let home = local::real_home().unwrap().canonicalize().unwrap();
        assert!(is_in_real_home(&home.join("no-such-folder-recto/skill")));
        let climbing = PathBuf::from(format!("/usr/..{}/no-such-folder-recto", home.display()));
        assert!(is_in_real_home(&climbing), "{climbing:?}");
        let temp = recto_testpdf::TempDir::new_in(&std::env::temp_dir().canonicalize().unwrap(), "recto-in-home-");
        let link = temp.join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        assert!(is_in_real_home(&link.join("no-such-folder-recto")));
        std::fs::remove_file(&link).unwrap();
        assert!(!is_in_real_home(&std::env::temp_dir().canonicalize().unwrap().join("skill")));
    }

    /// Failure: a long state folder makes a socket path the kernel refuses, which is what happens on a real home on a long path. The owner's own is close to the limit.
    #[test]
    fn a_long_state_folder_still_gets_a_short_socket() {
        let long = std::env::temp_dir().canonicalize().unwrap().join("x".repeat(90)).join("state");
        let paths = StatePaths::overridden(&long).unwrap();
        assert!(paths.socket.as_os_str().len() <= local::MAX_SOCKET_PATH, "{}", paths.socket.display());
        assert_ne!(paths.run_dir, long.join("run"));
        let other = StatePaths::overridden(&long.with_file_name("state2")).unwrap();
        assert_ne!(paths.socket, other.socket, "two state folders must not share a session");
        let short = StatePaths::overridden(&std::env::temp_dir().join("s")).unwrap();
        assert!(short.socket.ends_with("run/recto.sock"));
    }

    /// Failure: the key file isn't beside the corpus (a QA run's would then leave a key in the user's caches, or the real one would sit where the folder can't be made private).
    #[test]
    fn the_key_file_sits_beside_the_corpus_with_and_without_the_override() {
        let temp = recto_testpdf::TempDir::new("recto-keys-path-");
        let overridden = StatePaths::overridden(&temp.join("state")).unwrap();
        let users = StatePaths::users_own().unwrap();
        for paths in [overridden, users] {
            assert_eq!(paths.doc_keys().parent().unwrap().parent(), paths.corpus.parent(), "{:?}", paths.doc_keys());
            assert_eq!(paths.doc_keys().file_name().unwrap(), "document-keys.v1");
        }
        let inside = StatePaths::overridden(&temp.join("state")).unwrap();
        assert!(inside.doc_keys().starts_with(&inside.root));
    }

    /// Failure: the state folder is made open to others, or one someone else made is used as it is. And the test itself widens no folder but its own (a shared socket folder, widened, refuses every other state folder that uses it).
    #[test]
    fn prepare_makes_private_folders_and_refuses_open_ones() {
        use std::os::unix::fs::PermissionsExt;
        let temp = recto_testpdf::TempDir::new("recto-prepare-");
        let root = temp.join("state");
        let paths = StatePaths::overridden(&root).unwrap();
        assert!(!root.exists(), "checking a path must not create it");
        paths.prepare().unwrap();
        assert_eq!(std::fs::metadata(&paths.root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&paths.run_dir).unwrap().permissions().mode() & 0o777, 0o700);
        // A folder of the test's own. With a long temp folder the socket's folder is the user's shared short one (`/tmp/recto-<uid>`), and widening that refused every state folder whose socket lives there, for good, until someone narrowed it: the log's tests failed by turns on this Mac for that.
        std::fs::set_permissions(paths.root.join("run"), std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(paths.prepare().unwrap_err().code, "state_refused");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Failure: a firmlink's other name for the home folder gets past a check by name, so a QA shot can land in the real home. Run for real on this Mac's own firmlink: the path is only tried if it's there and it is the home, and the home's own path is always tried.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_real_home_is_known_by_any_name() {
        use std::os::unix::fs::MetadataExt;
        let home = local::real_home().unwrap().canonicalize().unwrap();
        assert!(is_in_real_home(&home.join("x.png")));
        assert!(is_in_real_home(&home.join("a/folder/that/isnt/there/x.png")));
        let other_name = PathBuf::from("/System/Volumes/Data").join(home.strip_prefix("/").unwrap());
        if let (Ok(there), Ok(here)) = (std::fs::metadata(&other_name), std::fs::metadata(&home))
            && there.dev() == here.dev()
            && there.ino() == here.ino()
        {
            assert!(is_in_real_home(&other_name.join("x.png")), "{other_name:?}");
            assert!(is_in_real_home(&other_name.join("a/folder/that/isnt/there/x.png")));
        }
        assert!(!is_in_real_home(&std::env::temp_dir().join("x.png")) || std::env::temp_dir().canonicalize().unwrap().starts_with(&home));
    }

    /// Failure: a quiet run, whose level starts at Full and whose QA verbs act as the person, runs on a state folder that isn't throwaway: the user's own,
    /// one somewhere in the home, one reached by a link from a temp folder into the home, or the temp folder itself. With a made-up home and temp folder,
    /// as the paths come out of [`resolved`].
    #[test]
    fn a_quiet_run_takes_only_a_folder_in_a_temp_folder() {
        let made = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("recto-quiet-rule-{}", std::process::id()));
        let (home, temp) = (made.join("home"), made.join("temp"));
        let real = default_root_in(&home);
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(home.join("Documents/state")).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.join("Documents"), temp.join("link")).unwrap();
        let temps = [temp.clone()];
        let refused = |path: &Path| refuses_for_quiet_run(&resolved(path).unwrap(), &real, &temps);
        assert!(refused(&real), "the user's own");
        assert!(refused(&real.join("inside")), "inside the user's own");
        assert!(refused(&home), "the home, which holds it");
        assert!(refused(&home.join("Documents/state")), "a folder in the home");
        #[cfg(unix)]
        assert!(refused(&temp.join("link/state")), "a link from the temp folder into the home");
        assert!(refused(&temp), "the temp folder itself");
        assert!(!refused(&temp.join("run-1")), "a new folder in the temp folder");
        assert!(!refused(&temp.join("run-1/deeper")), "and one inside that");
        assert!(
            refuses_for_quiet_run(&temp.join("a"), &real, std::slice::from_ref(&made)),
            "a temp folder holding the user's own proves nothing"
        );
        assert!(refuses_for_quiet_run(&temp.join("a"), &real, &[]), "no temp folder");
        let _ = std::fs::remove_dir_all(&made);
    }

    /// Failure: a quiet run starts on state that isn't throwaway: with no state folder named (the user's own), or with the user's own folder named, as
    /// the app's `--qa` and `recto qa start` both ask it. A new folder in the temp folder is taken.
    #[test]
    fn a_quiet_run_refuses_the_users_own_state_named_or_not() {
        let refused = StatePaths::users_own().unwrap().for_a_quiet_run().expect_err("none named");
        assert_eq!(refused.code, "needs_temp_state");
        assert!(refused.message.contains(STATE_ENV), "it says what to set: {}", refused.message);
        let real = resolved(&default_root().unwrap()).unwrap();
        assert_eq!(
            StatePaths::at(real, true).for_a_quiet_run().expect_err("the user's own, named").code,
            "needs_temp_state"
        );
        let temp = local::system_temp_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(format!("recto-quiet-{}", std::process::id()));
        assert!(
            StatePaths::overridden(&temp).unwrap().for_a_quiet_run().is_ok(),
            "a new folder in the temp folder"
        );
    }

    /// Failure (review of R2.4, item 8): a state folder checked while a middle part of it was missing is made through a link planted there afterwards, so
    /// the run keeps its state, its level and its socket wherever the link points (the home, say) though the check said a temp folder. What was made is
    /// resolved again, and refused when it isn't the folder that was checked.
    #[test]
    fn a_link_planted_after_the_check_is_refused() {
        let made = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("recto-planted-{}", std::process::id()));
        let (base, elsewhere) = (made.join("base"), made.join("elsewhere"));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let paths = StatePaths::overridden(&base.join("missing/s")).expect("checked while `missing` isn't there");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&elsewhere, base.join("missing")).unwrap();
        let refused = paths.prepare();
        let _ = std::fs::remove_dir_all(&made);
        assert_eq!(refused.expect_err("made through the planted link").code, "state_refused");
    }
}
