//! The probe that measured what the volume UUID does (`--ignored`, makes disk images with `hdiutil` in a temp folder and detaches every one it
//! attached, in a drop guard; it touches no other disk), and the checks that run everywhere.

use super::*;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::Command;

/// Failure: a path that can't be looked at, or a non-existent one, is given an identity and joins versions it should not.
#[test]
fn a_missing_path_has_no_identity() {
    assert_eq!(volume_identity(Path::new("/nonexistent/recto/volume")), None);
}

/// Failure: the call is wrong (a bad struct, a wrong flag) and the boot volume reads as having none, so every removal refuses; or it
/// changes between two looks at the same file.
#[test]
fn the_same_folder_gives_the_same_answer_twice() {
    let here = std::env::temp_dir();
    assert_eq!(volume_identity(&here), volume_identity(&here));
    if let Some(uuid) = volume_identity(&here) {
        assert_ne!(uuid, [0; 16]);
    }
}

/// Failure: the descriptor's call is made wrongly (a wrong attribute list or a wrong reading of the reply) and the volume of a folder held reads as
/// another from the volume of its path, so a pin's volume and its UUID disagree.
#[test]
fn the_descriptors_answer_is_the_paths() {
    let here = std::env::temp_dir();
    let held = std::fs::File::open(&here).unwrap();
    assert_eq!(volume_identity_of(std::os::fd::AsFd::as_fd(&held)), volume_identity(&here));
    let (path, fd) = (volume_of(&here).unwrap(), volume_of_fd(std::os::fd::AsFd::as_fd(&held)).unwrap());
    assert_eq!((path.fs_type, path.uuid), (fd.fs_type, fd.uuid));
}

/// Failure: the type name is read from the wrong place in the one `getattrlist` reply (an offset taken from the wrong end), so APFS reads as
/// no type and every file on it joins nothing, or a name is read past the reply.
#[test]
fn the_one_call_names_the_type_statfs_names() {
    let here = std::env::temp_dir();
    let (one, two) = (volume_of(&here).expect("getattrlist"), mount_of(&here).expect("statfs"));
    assert_eq!(one.fs_type, two.fs_type);
    assert!(!one.fs_type.is_empty() && one.fs_type.iter().all(u8::is_ascii_alphanumeric));
}

/// Failure: the mount table gives the device from the wrong field (`f_fsid.val[1]`) or the cap is read off by one, so a volume in use is not found among
/// the mounts (`mounted_once` then sees a copy where there is none, or none where there is one), or a table over the cap is read as if it were whole.
/// A temp folder's volume is listed with the `st_dev` a file on it has; a cap of the number of mounts lists, one fewer is `None`.
#[test]
fn the_mount_table_lists_the_volume_a_folder_is_on() {
    let here = std::env::temp_dir().canonicalize().unwrap();
    let Some(uuid) = volume_identity(&here) else {
        eprintln!("skipped: the temp folder's volume has no UUID of its own");
        return;
    };
    let mounted = real_volumes_mounted(128).expect("the mount table");
    assert!(
        mounted.contains(&(std::fs::metadata(&here).unwrap().dev(), uuid)),
        "{mounted:?} lacks the temp folder's volume"
    );
    assert_eq!(real_volumes_mounted(0), None, "a mount is there, and the cap is 0");
    let count = mount_count().expect("the count");
    if mount_count() == Some(count) {
        assert!(real_volumes_mounted(count).is_some(), "a cap equal to the mounts holds them");
        assert_eq!(real_volumes_mounted(count - 1), None, "one fewer does not");
    }
}

fn volume(fs_type: &str, uuid: [u8; 16]) -> impl FnOnce() -> Option<Volume> {
    let fs_type = fs_type.as_bytes().to_vec();
    move || Some(Volume { fs_type, uuid })
}

/// Failure: a mount whose UUID can't be read is left out of the table (so a disk and its copy, one of them unreadable, pass as one mounting), a snapshot of a
/// volume is listed (so a Time Machine local snapshot, mounted under its volume's UUID, makes every removal refuse), or a type with no UUID of its own is asked
/// about. The rule for one mount: listed, skipped (another type, a snapshot, an all-zero UUID) or unreadable.
#[test]
fn what_one_mount_adds_to_the_table() {
    let snapshot = libc::MNT_SNAPSHOT as u32;
    assert_eq!(listed(b"apfs", 0, 7, volume("apfs", [5; 16])), Ok(Some((7, [5; 16]))));
    assert_eq!(listed(b"hfs", 0, 8, volume("hfs", [6; 16])), Ok(Some((8, [6; 16]))));
    assert_eq!(
        listed(b"apfs", snapshot, 9, volume("apfs", [5; 16])),
        Ok(None),
        "a snapshot is no second mounting"
    );
    assert_eq!(
        listed(b"apfs", 0, 7, || None),
        Err(Unreadable),
        "an apfs mount that can't be read refuses the whole table"
    );
    assert_eq!(listed(b"hfs", 0, 7, || None), Err(Unreadable));
    assert_eq!(listed(b"apfs", 0, 7, volume("apfs", [0; 16])), Ok(None), "an all-zero UUID is none");
    for other in [&b"exfat"[..], b"msdos", b"nfs", b"smbfs", b"devfs"] {
        assert_eq!(listed(other, 0, 7, || panic!("a mount of another type is never asked about")), Ok(None));
    }
}

/// Every image this probe attached, detached on drop (a failed assertion or a panic included), by the mount folder it made. `-force` only
/// after a plain detach is refused, and only of its own mount points.
struct Attached(Vec<PathBuf>);

impl Drop for Attached {
    fn drop(&mut self) {
        for mount in self.0.drain(..).rev() {
            let plain = Command::new("hdiutil").args(["detach", "-quiet"]).arg(&mount).status();
            if !plain.is_ok_and(|s| s.success()) {
                let _ = Command::new("hdiutil").args(["detach", "-quiet", "-force"]).arg(&mount).status();
            }
        }
    }
}

fn run(program: &str, args: &[&str]) -> String {
    let out = Command::new(program).args(args).output().expect("run");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{program} {args:?} failed: {text}");
    text
}

fn hex(uuid: Option<[u8; 16]>) -> String {
    uuid.map_or("none".into(), |u| u.iter().map(|b| format!("{b:02x}")).collect())
}

fn attach(image: &Path, mount: &Path, attached: &mut Attached) -> Result<(), String> {
    std::fs::create_dir_all(mount).unwrap();
    let out = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-noautoopen", "-mountpoint"])
        .arg(mount)
        .arg(image)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        attached.0.push(mount.to_path_buf());
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn detach(mount: &Path, attached: &mut Attached) {
    run("hdiutil", &["detach", "-quiet", mount.to_str().unwrap()]);
    attached.0.retain(|m| m != mount);
}

fn report(step: &str, mount: &Path) {
    let file = mount.join("probe.txt");
    if !file.exists() {
        // By `touch` (and `cp` below), so the file wall's scan of opens by path has nothing in a probe to review.
        run("touch", &[file.to_str().unwrap()]);
    }
    let meta = std::fs::metadata(&file).unwrap();
    let seen = mount_of(&file).expect("statfs");
    let by_file = volume_of(&file);
    let by_mount = volume_of(Path::new(std::str::from_utf8(&seen.mount_point).unwrap()));
    let uuid = |v: &Option<Volume>| hex(v.as_ref().map(|v| v.uuid));
    println!(
        "{step:<28} st_dev={:<10} fsid={:?} type={:<6} getattrlist_type={:<6} uuid(file)={} uuid(mnt)={} identity={} ino={} size={} mtime_ns={}",
        meta.dev(),
        seen.fsid,
        String::from_utf8_lossy(&seen.fs_type),
        by_file.as_ref().map_or("none".into(), |v| String::from_utf8_lossy(&v.fs_type).into_owned()),
        uuid(&by_file),
        uuid(&by_mount),
        hex(volume_identity(&file)),
        meta.ino(),
        meta.len(),
        meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
    );
}

/// The measurement of design §4 / brief step 0. Not a regression test: it prints what this macOS did.
#[test]
#[ignore = "makes and attaches disk images with hdiutil; run by hand: cargo test -p recto-platform volume_probe -- --ignored --nocapture"]
fn volume_probe() {
    let dir = recto_testpdf::TempDir::new("recto-volume-probe");
    let mut attached = Attached(Vec::new());
    println!("macOS {}", run("sw_vers", &["-productVersion"]).trim());
    for fs in ["APFS", "HFS+", "ExFAT", "MS-DOS"] {
        let tag = fs.replace('+', "plus");
        let image = dir.path().join(format!("{tag}-a.dmg"));
        let copy = dir.path().join(format!("{tag}-b.dmg"));
        run(
            "hdiutil",
            &[
                "create",
                "-quiet",
                "-size",
                "20m",
                "-fs",
                fs,
                "-volname",
                &format!("RPA{tag}"),
                image.to_str().unwrap(),
            ],
        );
        println!("--- {fs}");
        let a = dir.path().join(format!("mnt-{tag}-a"));
        attach(&image, &a, &mut attached).expect("attach A");
        report("A attached", &a);
        detach(&a, &mut attached);
        attach(&image, &a, &mut attached).expect("attach A again");
        report("A re-attached", &a);
        detach(&a, &mut attached);
        run("cp", &[image.to_str().unwrap(), copy.to_str().unwrap()]);
        let b = dir.path().join(format!("mnt-{tag}-b"));
        attach(&copy, &b, &mut attached).expect("attach B alone");
        report("B (cp of A) alone", &b);
        detach(&b, &mut attached);
        attach(&image, &a, &mut attached).expect("attach A");
        match attach(&copy, &b, &mut attached) {
            Ok(()) => {
                report("A with B: A", &a);
                report("A with B: B", &b);
            }
            Err(e) => println!("A and B together: REFUSED: {}", e.trim()),
        }
        detach(&b, &mut attached);
        detach(&a, &mut attached);
    }
}
