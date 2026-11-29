//! What a state root's `removal/` can hold, for tests of the gate (every reader of the name agreeing), and the plan of a removal for the quiesce's tests. Behind
//! `test-seams` so the app's headless tests (which see the gate through the record store, the updater's check and the QA verb) can leave a name there without
//! a second copy of how it is made. Never in the app.

use recto_core::removal::{
    Ack, ArtifactKey, Binding, CONFIRM_LIMITS, Confirmations, Effect, Format, Found, Kinds, LEDGER_LIMITS, Limits, Owner, Plan, PlanId, Progress, Request,
    Store, Survey, Surveyed, TargetKey, TargetMode, Version, encode_header, lineage, plan, read_ledger,
};
use recto_core::save::Target;
use std::num::NonZeroU16;
use std::path::Path;
use std::time::Instant;

fn version(inode: u64) -> recto_core::removal::FileVersion {
    recto_core::removal::FileVersion {
        volume: Some([3; 16]),
        inode,
        size: 10,
        mtime_ns: 1,
    }
}

fn limits(max: u32) -> Limits {
    Limits {
        max_artifacts: max,
        max_batch: NonZeroU16::new(4).unwrap(),
    }
}

fn found(store: Store, name: &str, owner: Owner) -> Found {
    Found {
        store,
        key: ArtifactKey::of(store, name.as_bytes()),
        owner,
        format: Format::Current,
    }
}

pub struct Rig {
    pub surveyed: Surveyed,
    pub limits: Limits,
    pub plan: Plan,
}

/// A removal of a journal, a writer's temporary and a session record, with another document's journal beside them.
pub fn rig() -> Rig {
    rig_named("")
}

/// The same shape of removal over other files: another plan.
pub fn rig_named(suffix: &str) -> Rig {
    rig_of(suffix, limits(8), 0)
}

fn rig_of(suffix: &str, limits: Limits, more_journals: u32) -> Rig {
    let mut survey = Survey::new(&limits);
    for store in Store::ALL.into_iter().filter(|s| s.enumerated()) {
        survey.mark_complete(store);
    }
    let ledger = read_ledger(&encode_header(1_000), &LEDGER_LIMITS);
    survey.history(&lineage(&ledger, version(5), Path::new("/d/a.pdf"), &LEDGER_LIMITS).unwrap());
    for f in [
        found(Store::Journal, &format!("j1{suffix}"), Owner::Target),
        found(Store::WriterTemp, &format!("t1{suffix}"), Owner::Target),
        found(Store::SessionRecord, &format!("s1{suffix}"), Owner::Target),
        found(Store::Journal, "other", Owner::Unrelated),
    ] {
        survey.add(f).unwrap();
    }
    for n in 0..more_journals {
        survey.add(found(Store::Journal, &format!("more-{n}"), Owner::Target)).unwrap();
    }
    let surveyed = survey.finish().unwrap();
    let request = Request::new(Kinds::from_bits(Kinds::METADATA).unwrap(), TargetMode::Save, false);
    let plan = plan(&request, &surveyed.inventory(), &limits).unwrap();
    Rig { surveyed, limits, plan }
}

/// A new walk of `plan`, confirmed and acknowledged up to the barrier: the one place the confirmation is made.
pub fn walked_to_the_barrier(plan: &Plan) -> Progress {
    let mut confirmations = Confirmations::new(CONFIRM_LIMITS);
    let binding = Binding {
        actor: 0u8,
        version: Version {
            epoch: 1,
            source: recto_platform::FileStamp {
                size: 1,
                mtime_ns: 2,
                device: 3,
                inode: 4,
            },
        },
        target: TargetKey::new(Path::new("/doc.pdf"), Target::Same),
    };
    let now = Instant::now();
    let id = confirmations.offer(binding, plan, now, PlanId::from_raw(9).unwrap()).unwrap();
    let confirmed = confirmations.take(id, &binding, plan, now).unwrap();
    let mut progress = Progress::start(plan, confirmed).unwrap();
    let base = plan.steps().iter().position(|s| s.effect() == Effect::PersistBarrier).unwrap() as u32;
    for i in 0..base {
        progress.acknowledge(plan, i, Ack::Done).unwrap();
    }
    progress
}

impl Rig {
    /// A new walk of the plan, confirmed and acknowledged up to the barrier.
    pub fn progress(&self) -> Progress {
        walked_to_the_barrier(&self.plan)
    }

    pub fn base(&self) -> u32 {
        self.plan.steps().iter().position(|s| s.effect() == Effect::PersistBarrier).unwrap() as u32
    }

    pub fn last(&self) -> u32 {
        self.plan.steps().len() as u32 - 1
    }
}

/// A plain file at the name, as the one unfinished removal will leave.
pub fn pending_at(root: &Path) {
    seed(root, Kind::Pending);
}

/// What a state root's `removal/` can hold, for a test of every answer the gate gives (and of every reader of it agreeing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// No `removal/` at all.
    NoFolder,
    /// `removal/` holding only the ledger's file, which is not the record's name.
    LedgerOnly,
    /// A plain, private file at the name.
    Pending,
    /// Bytes that are no record, in a private plain file: what is in it is never read.
    Garbage,
    /// A plain file that others can read.
    Mode0644,
    /// A plain file that can't be opened for writing, as on a read-only volume.
    ReadOnly,
    /// A link at the name.
    Link,
    /// A pipe at the name.
    Fifo,
    /// `removal` is a link to a folder.
    FolderIsLink,
    /// `removal` is a file.
    FolderIsFile,
}

impl Kind {
    /// What every reader should say of it, in the words of `gate::state`: anything at the name that isn't a plain file can't be taken for nothing.
    pub const fn answer(self) -> &'static str {
        match self {
            Self::NoFolder | Self::LedgerOnly => "nothing",
            Self::Pending | Self::Garbage | Self::Mode0644 | Self::ReadOnly => "pending",
            Self::Link | Self::Fifo | Self::FolderIsLink | Self::FolderIsFile => "unreadable",
        }
    }

    /// Every kind.
    pub const ALL: [Self; 10] = [
        Self::NoFolder,
        Self::LedgerOnly,
        Self::Pending,
        Self::Garbage,
        Self::Mode0644,
        Self::ReadOnly,
        Self::Link,
        Self::Fifo,
        Self::FolderIsLink,
        Self::FolderIsFile,
    ];
}

/// Leaves `<root>/removal` as `kind` says. `root` is an empty folder of the test's.
pub fn seed(root: &Path, kind: Kind) {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let dir = root.join("removal");
    let file = dir.join("pending.v1");
    // The folder is private, as the app makes it (the ledger beside the name refuses a folder others can read), and may be there already.
    let make_dir = || match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => panic!("{error}"),
        _ => {}
    };
    let plain = |mode: u32| {
        make_dir();
        std::fs::write(&file, b"a record").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    match kind {
        Kind::NoFolder => {}
        Kind::LedgerOnly => {
            make_dir();
            std::fs::write(dir.join("ledger.v1"), b"x").unwrap();
        }
        Kind::Pending => plain(0o600),
        Kind::Garbage => {
            make_dir();
            std::fs::write(&file, b"not a record").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        Kind::Mode0644 => plain(0o644),
        Kind::ReadOnly => plain(0o400),
        Kind::Link => {
            plain(0o600);
            let aside = dir.join("aside");
            std::fs::rename(&file, &aside).unwrap();
            std::os::unix::fs::symlink(&aside, &file).unwrap();
        }
        Kind::Fifo => {
            make_dir();
            assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
        }
        Kind::FolderIsLink => {
            let real = root.join("elsewhere");
            std::fs::create_dir(&real).unwrap();
            std::os::unix::fs::symlink(&real, &dir).unwrap();
        }
        Kind::FolderIsFile => std::fs::write(&dir, b"x").unwrap(),
    }
}

/// What is under `root`, by path: what it is, its inode, its size and its time. A change to any of them is a change to the folder (for "nothing was done").
pub fn tree(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, String> {
    fn walk(folder: &Path, root: &Path, found: &mut std::collections::BTreeMap<std::path::PathBuf, String>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            found.insert(
                path.strip_prefix(root).unwrap().to_owned(),
                format!(
                    "{:?} ino {} len {} mtime {}.{}",
                    meta.file_type(),
                    meta.ino(),
                    meta.len(),
                    meta.mtime(),
                    meta.mtime_nsec()
                ),
            );
            if meta.is_dir() {
                walk(&path, root, found);
            }
        }
    }
    use std::os::unix::fs::MetadataExt as _;
    let mut found = std::collections::BTreeMap::new();
    walk(root, root, &mut found);
    found
}
