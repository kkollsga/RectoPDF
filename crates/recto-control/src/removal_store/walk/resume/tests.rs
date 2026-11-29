//! A resume and an abandon over real folders, locks and queues in a temp state root, in process: each test names the failure it catches, and none waits out a
//! default deadline.
#![cfg(target_os = "macos")]

use super::*;

const A: [u8; 16] = [0xA; 16];
const B: [u8; 16] = [0xB; 16];
const SHA: [u8; 32] = [7; 32];

fn version(inode: u64) -> FileVersion {
    FileVersion {
        volume: Some(A),
        inode,
        size: 10,
        mtime_ns: 3,
    }
}

fn facts() -> BarrierFacts {
    BarrierFacts {
        target: "/d/a.pdf".into(),
        source: version(5),
        candidate_name: ".a.pdf.removal-1".into(),
        candidate: version(6),
        candidate_sha: SHA,
        roots: vec![A],
        actor: recto_core::removal::Actor::Person,
        pins: Vec::new(),
    }
}

fn file(version: FileVersion, sha: [u8; 32]) -> Seen {
    Seen::File {
        stamp: FileStamp {
            size: version.size,
            mtime_ns: version.mtime_ns,
            device: 1,
            inode: version.inode,
        },
        volume: version.volume,
        sha,
    }
}

/// The source as the record has it, and the candidate as the record has it.
fn source() -> Seen {
    file(version(5), [1; 32])
}

fn candidate() -> Seen {
    file(version(6), SHA)
}

/// Failure: a resume that decides what the files are by their path, size or time instead of their identity (an inode and a volume), so another file at the
/// target is taken for the source and overwritten, or a candidate that is another file is installed; or one that leaves the SHA out of the candidate's compare.
/// Every rule of the table, for a Save and a Save As.
#[test]
fn standing_decides_by_identity_and_never_by_path_or_size() {
    let facts = facts();
    let stand = |mode, installed, target, candidate| standing(mode, installed, target, candidate, &facts);
    let installed = Standing::Installed(Installed {
        stamp: match candidate() {
            Seen::File { stamp, .. } => stamp,
            _ => unreachable!(),
        },
        replaced: None,
    });
    for mode in [TargetMode::Save, TargetMode::SaveAs] {
        // The install is acknowledged: the target must be the candidate.
        assert_eq!(stand(mode, true, candidate(), Seen::Missing), installed, "{mode:?}: acknowledged, and the candidate is the target");
        assert_eq!(stand(mode, true, source(), Seen::Missing), Standing::Uncertain(Uncertain::TargetNotCandidate), "{mode:?}: acknowledged, the source is there");
        assert_eq!(stand(mode, true, Seen::Missing, Seen::Missing), Standing::Uncertain(Uncertain::TargetNotCandidate), "{mode:?}: acknowledged, nothing is there");
        // Not acknowledged, and the rename landed before its slot: the same as installed.
        assert_eq!(stand(mode, false, candidate(), Seen::Missing), installed, "{mode:?}: the rename landed");
        // Not acknowledged and the candidate is gone, or is another file.
        assert_eq!(stand(mode, false, source(), Seen::Missing), Standing::Uncertain(Uncertain::CandidateGone), "{mode:?}");
        assert_eq!(
            stand(mode, false, source(), file(version(8), SHA)),
            Standing::Uncertain(Uncertain::CandidateGone),
            "{mode:?}: another inode at the candidate's place"
        );
        // The candidate's version with another SHA is not the candidate, wherever it is.
        let other_sha = file(version(6), [9; 32]);
        assert_eq!(stand(mode, false, source(), other_sha), Standing::Uncertain(Uncertain::CandidateGone), "{mode:?}: the SHA decides");
        assert_ne!(stand(mode, false, other_sha, candidate()), installed, "{mode:?}: a target with the candidate's version and another SHA is not the candidate");
        // Anything unreadable is uncertain, at either path.
        for (target, candidate_at) in [(Seen::Unreadable, candidate()), (source(), Seen::Unreadable), (Seen::Unreadable, Seen::Unreadable)] {
            for acked in [false, true] {
                assert_eq!(stand(mode, acked, target, candidate_at), Standing::Uncertain(Uncertain::Unreadable), "{mode:?} {acked}");
            }
        }
    }
    // A Save goes on only when the target is the source.
    assert_eq!(stand(TargetMode::Save, false, source(), candidate()), Standing::GoOn);
    assert_eq!(stand(TargetMode::Save, false, Seen::Missing, candidate()), Standing::Uncertain(Uncertain::SourceChanged));
    // The same size, time and path with another inode is another file.
    let same_size_other_inode = file(FileVersion { inode: 55, ..version(5) }, [1; 32]);
    assert_eq!(
        stand(TargetMode::Save, false, same_size_other_inode, candidate()),
        Standing::Uncertain(Uncertain::SourceChanged),
        "an inode left out of the source compare would call this the source"
    );
    // The same inode on another volume is another file.
    let other_volume = file(FileVersion { volume: Some(B), ..version(5) }, [1; 32]);
    assert_eq!(stand(TargetMode::Save, false, other_volume, candidate()), Standing::Uncertain(Uncertain::SourceChanged));
    // A Save As onto a file that is there, or onto nothing, goes on: the install port checks what it replaces.
    assert_eq!(stand(TargetMode::SaveAs, false, Seen::Missing, candidate()), Standing::GoOn);
    assert_eq!(stand(TargetMode::SaveAs, false, source(), candidate()), Standing::GoOn);
    assert_eq!(stand(TargetMode::SaveAs, false, same_size_other_inode, candidate()), Standing::GoOn);
}

/// Failure: a UUID found on two devices takes the first (a disk and its copy attached together: the resume purges on the copy), or a root that isn't mounted
/// is skipped (the purge's volume is then missing, or another), or an unreadable table is read as an empty one.
#[test]
fn volumes_are_found_by_uuid_once() {
    let vol = |dev, uuid| Volume { dev, uuid: Some(uuid) };
    assert_eq!(volumes_by_uuid(&[A, B], Some(&[(20, B), (10, A), (30, [0xC; 16])])), Some(vec![vol(10, A), vol(20, B)]), "in roots' order");
    assert_eq!(volumes_by_uuid(&[], Some(&[])), Some(vec![]));
    assert_eq!(volumes_by_uuid(&[A], Some(&[(10, A), (20, A)])), None, "a UUID on two devices");
    assert_eq!(volumes_by_uuid(&[A, B], Some(&[(10, A)])), None, "a root that isn't mounted");
    assert_eq!(volumes_by_uuid(&[A], None), None, "a table that couldn't be read");
}


