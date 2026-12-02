//! The control socket's OS calls on the Mac: a Unix socket, the peer's user, a blocking wait on many sockets, and files only this user can touch. Nothing here decides anything.

#[cfg(feature = "test-seams")]
#[path = "observed_program.rs"]
mod observed_program;

#[path = "detached_mac.rs"]
mod detached;
pub use detached::{spawn_detached, spawn_detached_child};
#[path = "update_processes.rs"]
mod update_processes;
pub use update_processes::update_app_is_running;
#[path = "update_record_lock.rs"]
mod update_record_lock;
pub use update_record_lock::try_update_record_lock;

use std::ffi::{CStr, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The longest socket path `bind` takes here: `sun_path` is 104 bytes, one of them the end marker.
pub const MAX_SOCKET_PATH: usize = 103;

/// The user this process runs as.
pub fn current_uid() -> u32 {
    // SAFETY: getuid has no arguments, no failure and no side effects.
    unsafe { libc::getuid() }
}

/// This user's real home folder, from the user database. Deliberately not `$HOME`, which a run can point anywhere: this is what a state folder is checked against.
pub fn real_home() -> Option<PathBuf> {
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut text = vec![0u8; 4096];
    let mut found = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the length given, and getpwuid_r writes only inside them. `found` is non-null only if `record` was filled.
    let rc = unsafe { libc::getpwuid_r(libc::getuid(), record.as_mut_ptr(), text.as_mut_ptr().cast(), text.len(), &raw mut found) };
    if rc != 0 || found.is_null() {
        return None;
    }
    // SAFETY: filled, as checked above.
    let record = unsafe { record.assume_init() };
    if record.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir is a NUL-terminated string inside `text`, which is still alive.
    let home = unsafe { CStr::from_ptr(record.pw_dir) };
    Some(PathBuf::from(OsStr::from_bytes(home.to_bytes())))
}

/// **64 bits from the system's random source** (`arc4random_buf`, which the kernel seeds): for a name nobody outside this process can work out.
#[must_use]
pub fn random_u64() -> u64 {
    let mut value = 0u64;
    // SAFETY: the pointer and length describe `value`, which arc4random_buf fills whole.
    unsafe { libc::arc4random_buf((&raw mut value).cast(), std::mem::size_of::<u64>()) };
    value
}

/// This user's own temp folder, from the OS rather than `$TMPDIR`, which a run can point anywhere.
pub fn system_temp_dir() -> Option<PathBuf> {
    // _CS_DARWIN_USER_TEMP_DIR, from <unistd.h>.
    const USER_TEMP_DIR: libc::c_int = 65537;
    let mut text = vec![0u8; 1024];
    // SAFETY: the pointer and length describe `text`, and confstr writes at most that many bytes including the end marker.
    let needed = unsafe { libc::confstr(USER_TEMP_DIR, text.as_mut_ptr().cast(), text.len()) };
    if needed == 0 || needed > text.len() {
        return None;
    }
    text.truncate(needed - 1);
    Some(PathBuf::from(OsStr::from_bytes(&text)))
}

/// A listening socket. Non-blocking: `accept` returns `None` when nobody is waiting, and [`poll`] is what blocks.
#[derive(Debug)]
pub struct Listener(UnixListener);

impl Listener {
    /// Binds at `path`, then narrows it to this user alone. The folder is already private, so the moment between the two exposes nothing.
    pub fn bind(path: &Path) -> io::Result<Self> {
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self(listener))
    }

    pub fn accept(&self) -> io::Result<Option<Stream>> {
        match self.0.accept() {
            Ok((stream, _)) => {
                set_no_sigpipe(stream.as_raw_fd())?;
                Ok(Some(Stream(stream)))
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn token(&self) -> Token {
        Token(self.0.as_raw_fd())
    }
}

/// One end of a local connection.
#[derive(Debug)]
pub struct Stream(UnixStream);

impl Stream {
    pub fn connect(path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        set_no_sigpipe(stream.as_raw_fd())?;
        Ok(Self(stream))
    }

    /// A connected pair, for waking a thread that's blocked in [`poll`].
    pub fn pair() -> io::Result<(Self, Self)> {
        let (a, b) = UnixStream::pair()?;
        set_no_sigpipe(a.as_raw_fd())?;
        set_no_sigpipe(b.as_raw_fd())?;
        Ok((Self(a), Self(b)))
    }

    /// The user on the other end, as the kernel knows it.
    pub fn peer_uid(&self) -> io::Result<u32> {
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: the descriptor is a live socket owned by self, and both pointers are valid for writes.
        let rc = unsafe { libc::getpeereid(self.0.as_raw_fd(), &raw mut uid, &raw mut gid) };
        if rc == 0 { Ok(uid) } else { Err(io::Error::last_os_error()) }
    }

    pub fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        self.0.set_nonblocking(on)
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_write_timeout(timeout)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self(self.0.try_clone()?))
    }

    pub fn token(&self) -> Token {
        Token(self.0.as_raw_fd())
    }
}

impl Read for &Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&self.0).read(buf)
    }
}

impl Write for &Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&self.0).write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer that has gone away gives an error here, never a signal that ends this process. Rust programs ignore that signal, but a host app might not.
fn set_no_sigpipe(fd: RawFd) -> io::Result<()> {
    let on: libc::c_int = 1;
    // SAFETY: `fd` is a live socket, and the option's pointer and length describe `on`.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const on).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Names a socket to [`poll`]. Only valid while the socket it came from is alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token(RawFd);

impl Token {
    /// A place in the list that `poll` skips, because a negative descriptor is ignored.
    pub const NONE: Self = Self(-1);
}

/// One socket to wait on, and what came back.
#[derive(Clone, Copy, Debug)]
pub struct PollEntry {
    pub token: Token,
    pub want_read: bool,
    pub want_write: bool,
    pub readable: bool,
    pub writable: bool,
    /// The other end has gone, or the socket failed.
    pub gone: bool,
}

impl PollEntry {
    pub fn new(token: Token, want_read: bool, want_write: bool) -> Self {
        Self {
            token,
            want_read,
            want_write,
            readable: false,
            writable: false,
            gone: false,
        }
    }
}

/// Blocks until one of the sockets is ready or the timeout passes. With no timeout it uses no CPU and wakes for nothing else. An interrupted wait returns with nothing ready.
pub fn poll(entries: &mut [PollEntry], timeout: Option<Duration>) -> io::Result<()> {
    let mut fds: Vec<libc::pollfd> = entries
        .iter()
        .map(|entry| {
            let mut events = 0;
            if entry.want_read {
                events |= libc::POLLIN;
            }
            if entry.want_write {
                events |= libc::POLLOUT;
            }
            libc::pollfd {
                fd: entry.token.0,
                events,
                revents: 0,
            }
        })
        .collect();
    let millis = timeout.map_or(-1, |t| libc::c_int::try_from(t.as_millis().saturating_add(1)).unwrap_or(libc::c_int::MAX));
    // SAFETY: the pointer and count describe `fds`, which outlives the call.
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
    if rc < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted { Ok(()) } else { Err(error) };
    }
    for (entry, fd) in entries.iter_mut().zip(&fds) {
        entry.readable = fd.revents & libc::POLLIN != 0;
        entry.writable = fd.revents & libc::POLLOUT != 0;
        entry.gone = fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
    }
    Ok(())
}

fn refused(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, what)
}

/// Makes a folder only this user can enter, or checks that one already is. A link, someone else's folder or a folder others can reach is refused, never repaired: it may be a trap.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            match create_private_dir(path) {
                // Only ever narrows: what a umask took from this user's own bits.
                Ok(()) => std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    check_private_dir(path)
}

/// **Makes a folder that is private from the moment it exists,** in the one call. Another thread can find it there between this and anything after it, and
/// [`check_private_dir`] refuses a folder others can reach: made wider and narrowed after, as it was, a second writer making the same folder at the same time
/// was refused it, and its write failed (the app's first journal and a sleep file, both making `journals/`).
fn create_private_dir(path: &Path) -> io::Result<()> {
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(path)
}

/// Whether a folder is really this user's alone.
pub fn check_private_dir(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_dir() || meta.uid() != current_uid() || meta.mode() & 0o077 != 0 {
        return Err(refused("this folder isn't private to this user"));
    }
    Ok(())
}

/// The name of the kind of file system a file is on, such as `apfs`.
pub fn file_system_name(file: &File) -> io::Result<String> {
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor is open for as long as `file`, and the buffer is the size `fstatfs` writes.
    let info = unsafe {
        if libc::fstatfs(std::os::fd::AsRawFd::as_raw_fd(file), info.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        info.assume_init()
    };
    let name: Vec<u8> = info.f_fstypename.iter().take_while(|byte| **byte != 0).map(|byte| *byte as u8).collect();
    Ok(String::from_utf8_lossy(&name).into_owned())
}

/// Opens a file for reading, only if it's a plain file of this user's that nobody else can write. A link isn't followed, and a pipe left in its place doesn't wait for a writer.
pub fn open_private_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() || meta.uid() != current_uid() || meta.mode() & 0o022 != 0 {
        return Err(refused("this file isn't a private file of this user's"));
    }
    Ok(file)
}

/// Reads a file only if it's a plain file of this user's that nobody else can write, in at most `max_bytes`. `None` if it isn't there. Anything else is an error, which callers take as "don't trust it".
pub fn read_private_file(path: &Path, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match open_private_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    if meta.len() > max_bytes {
        return Err(refused("this file is larger than it can be"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// Replaces a file in one step, mode 0600, through a new temp file beside it. A planted link at the temp name or the target is never followed.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()));
    match written.and_then(|()| std::fs::rename(&temp, path)) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error)
        }
    }
}

/// [`write_private_file`], and the folder synced after the rename, so that a power cut straight afterwards can't bring the old name back. For what a person's work depends on.
pub fn write_private_file_durably(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_private_file(path, bytes)?;
    sync_folder_of(path)
}

/// Opens a file of ours for writing, making it mode 0600 if it's new, with a planted link at its name not followed. Nothing's cut short: where to write is the caller's to say.
pub fn open_private_for_writing(path: &Path, append: bool) -> io::Result<File> {
    open_private_writer(path, append, 0)
}

/// Opens a file of ours to hold a lock on, as [`open_private_for_writing`] does (appending, made 0600, a link not followed) and **without waiting on a pipe**: a FIFO at the name
/// opens at once (`O_NONBLOCK`) and is then refused, since only a plain file can carry a lock that means anything. Never writes: the descriptor is for `flock`.
pub fn open_private_lock_file(path: &Path) -> io::Result<File> {
    let file = open_private_writer(path, true, libc::O_NONBLOCK)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::from(io::ErrorKind::InvalidInput))
    }
}

/// The one open of the two above: `flags` are added to `O_NOFOLLOW`.
fn open_private_writer(path: &Path, append: bool, flags: i32) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).mode(0o600).custom_flags(libc::O_NOFOLLOW | flags);
    if append {
        options.append(true);
    } else {
        options.write(true).truncate(false);
    }
    options.open(path)
}

/// Hands a file's bytes to the drive, with a plain `fsync`, and doesn't make the drive flush its own cache, which `File::sync_all` does on this OS and which is what costs time and wear.
pub fn hand_to_drive(file: &File) -> io::Result<()> {
    // SAFETY: the descriptor is valid for as long as the file, and fsync takes nothing else.
    if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Makes a file readable and writable by this user alone.
pub fn make_private_file(path: &Path) -> io::Result<()> {
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
}

/// Hands a folder's new names to the drive, as [`hand_to_drive`] does for a file's bytes.
pub fn hand_folder_to_drive(folder: &Path) -> io::Result<()> {
    hand_to_drive(&File::open(folder)?)
}

/// An instant copy of a file on the same volume, sharing its blocks until one is changed, under a new inode. What a test wants for many distinct files at no cost. Fails if it can't, as across two volumes, and never quietly copies: a thousand copies of a large PDF is hundreds of gigabytes.
pub fn clone_file(from: &Path, to: &Path) -> io::Result<()> {
    let (from_c, to_c) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are NUL-terminated, valid for the call, and clonefile writes nothing through them.
    if unsafe { libc::clonefile(from_c.as_ptr(), to_c.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Where to clone a file from into this folder: the file itself if a clone works from there, or else one copy of it in the folder, once, on the volume the clones will be on.
pub fn clone_source_in(file: &Path, folder: &Path) -> io::Result<PathBuf> {
    let probe = folder.join(".clone-probe");
    let _ = std::fs::remove_file(&probe);
    if clone_file(file, &probe).is_ok() {
        std::fs::remove_file(&probe)?;
        return Ok(file.to_path_buf());
    }
    let master = folder.join(".clone-source.pdf");
    let _ = std::fs::remove_file(&master);
    std::fs::copy(file, &master)?;
    Ok(master)
}

/// Opens a file somebody else named, for reading, without ever waiting on it or following a link at its name: a FIFO with no writer opens at once instead of holding the caller, a link at the last part is refused, and the caller looks at what it got (`File::metadata`) before reading. A volume macOS is still asking the person about can hold this call; that is the caller's to bound.
pub fn open_untrusted(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
}

/// The owner of an open file, as the descriptor says it, for a check that holds even if the name has since been changed.
pub fn owner_of(file: &File) -> io::Result<u32> {
    Ok(file.metadata()?.uid())
}

/// A clone of an open file at a new name, sharing its blocks, so nothing is written twice. Made from the descriptor, not the name, so what's cloned is what was looked at. Fails, writing nothing, where a clone can't be made, as across two volumes. The new file is private to this user.
pub fn clone_open_file(from: &File, to: &Path) -> io::Result<()> {
    let to_c = c_path(to)?;
    // SAFETY: the descriptor is open for the call, the path is NUL-terminated, and AT_FDCWD makes it relative to nothing (callers give absolute paths).
    if unsafe { libc::fclonefileat(from.as_raw_fd(), libc::AT_FDCWD, to_c.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    make_private_file(to)
}

/// Swaps two paths on one volume in a single step, so at no moment is either of them missing or half there. What an update stands on: a crash on either side of it leaves one whole app at the app's path. Fails, changing nothing, if the volume can't do this.
pub fn swap_paths(a: &Path, b: &Path) -> io::Result<()> {
    let (a_c, b_c) = (c_path(a)?, c_path(b)?);
    // SAFETY: both are NUL-terminated and valid for the call, and renamex_np writes nothing through them.
    if unsafe { libc::renamex_np(a_c.as_ptr(), b_c.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether this process can move this path to another folder: it needs to be able to write to it, and it can't be locked. What a swap of an app needs, of the bundle and of its folder. A real answer for this user, with whatever ACLs there are.
pub fn can_be_replaced(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt as _;
    let Ok(path_c) = c_path(path) else { return false };
    // SAFETY: NUL-terminated and valid for the call, and it writes nothing.
    if unsafe { libc::access(path_c.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
        return false;
    }
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.st_flags() & (libc::UF_IMMUTABLE | libc::SF_IMMUTABLE) == 0)
}

/// Makes a folder private to this user, where it's theirs and a real folder.
pub fn make_folder_private(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != current_uid() {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// The processes running this very executable, by what the system says each was started from. Bounded: the system's own list, read once.
pub fn processes_running(executable: &Path) -> Vec<u32> {
    let Ok(wanted) = executable.canonicalize() else { return Vec::new() };
    processes_at_canonical_path(&wanted)
}

/// Fixture observation only: a mapped executable can outlive its removed program name. Never a signal target resolver.
#[cfg(feature = "test-seams")]
pub fn observe_missing_program_processes(executable: &Path) -> Vec<u32> {
    let Ok(wanted) = observed_program::path(executable) else { return Vec::new() };
    processes_at_canonical_path(&wanted)
}

fn processes_at_canonical_path(wanted: &Path) -> Vec<u32> {
    // Room for a few more than there are now, as there can be new ones by the second call.
    // SAFETY: a null buffer asks only for how many.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else { return Vec::new() };
    let mut pids = vec![0 as libc::c_int; count + 64];
    let Ok(bytes) = libc::c_int::try_from(pids.len() * size_of::<libc::c_int>()) else {
        return Vec::new();
    };
    // SAFETY: the buffer and its size in bytes describe `pids`.
    let found = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    let Ok(found) = usize::try_from(found) else { return Vec::new() };
    let mut matches = Vec::new();
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    for pid in pids.iter().take(found.min(pids.len())).copied().filter(|pid| *pid > 0) {
        // SAFETY: the buffer and its size describe `path`, and the call writes at most that much.
        let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        let Ok(length) = usize::try_from(length) else { continue };
        if length > 0 && Path::new(OsStr::from_bytes(&path[..length.min(path.len())])) == wanted {
            matches.push(pid.cast_unsigned());
        }
    }
    matches
}

/// The path a process is running, if it can be said. For telling a process from another that's come round with the same number.
pub fn process_path(pid: u32) -> Option<PathBuf> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer and its size describe `path`, and the call writes at most that much.
    let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
    Some(PathBuf::from(OsStr::from_bytes(&path[..length.min(path.len())])))
}

/// Whether a process with this number is running, whoever's it is: `kill` with no signal, where "not permitted" still means it's there. For files a run leaves behind, which go only once their maker is surely gone.
pub fn process_exists(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return true };
    if pid <= 0 {
        return true;
    }
    // SAFETY: only a number goes in, and signal 0 sends nothing.
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) }
}

/// What ended a [`wait_until_gone`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    /// This process ended, or was never there.
    Process(u32),
    /// The path at this place in the list was deleted, renamed or taken away, or was never there.
    Path(usize),
    /// None of it, in the time given.
    TimeUp,
}

/// Waits until one of these processes ends, one of these paths goes, or the time's up. Asleep in one `kevent` the whole time, with no wake-ups and no polling: a process by `NOTE_EXIT`, a path by `NOTE_DELETE`, `NOTE_RENAME` or `NOTE_REVOKE` on a descriptor opened only to watch it. Whatever's gone before it's watched counts at once. For a quiet run to end with what started it.
pub fn wait_until_gone(pids: &[u32], paths: &[&Path], limit: Duration) -> Gone {
    wait_until_gone_watching(pids, paths, limit, &|_| {})
}

/// [`wait_until_gone`], with `opened(at)` called for each path between its descriptor's opening and its watch being added: where a removal lands unseen by
/// the watch, which a test makes happen there every time.
fn wait_until_gone_watching(pids: &[u32], paths: &[&Path], limit: Duration, opened: &dyn Fn(usize)) -> Gone {
    let began = std::time::Instant::now();
    // SAFETY: no arguments, and the result is checked.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        std::thread::sleep(limit);
        return Gone::TimeUp;
    }
    let mut descriptors: Vec<RawFd> = Vec::new();
    let gone = (|| {
        let add = |ident: usize, filter: i16, fflags: u32, udata: usize| {
            let event = libc::kevent {
                ident,
                filter,
                flags: libc::EV_ADD | libc::EV_ONESHOT,
                fflags,
                data: 0,
                udata: udata as *mut libc::c_void,
            };
            // SAFETY: one live change, and no events asked for, so nothing's waited on.
            unsafe { libc::kevent(queue, &raw const event, 1, std::ptr::null_mut(), 0, std::ptr::null()) == 0 }
        };
        for &pid in pids {
            if libc::pid_t::try_from(pid).is_err() || !add(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT, 0) {
                return Some(Gone::Process(pid));
            }
        }
        for (at, path) in paths.iter().enumerate() {
            let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                return Some(Gone::Path(at));
            };
            // SAFETY: a string that ends where it should; the descriptor, if any, is closed below.
            let fd = unsafe { libc::open(name.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
            if fd < 0 {
                return Some(Gone::Path(at));
            }
            descriptors.push(fd);
            opened(at);
            if !add(fd as usize, libc::EVFILT_VNODE, libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE, at) {
                return Some(Gone::Path(at));
            }
            // A removal or a move between the opening and the watch came before the watch, which never hears of it: the path is looked at again now it's watched.
            if !still_names(&name, fd) {
                return Some(Gone::Path(at));
            }
        }
        loop {
            let left = limit.saturating_sub(began.elapsed());
            if left.is_zero() {
                return Some(Gone::TimeUp);
            }
            let timeout = libc::timespec {
                tv_sec: libc::time_t::try_from(left.as_secs()).unwrap_or(libc::time_t::MAX),
                tv_nsec: libc::c_long::from(left.subsec_nanos()),
            };
            // SAFETY: a zeroed `kevent` is a valid buffer for the call to fill.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            // SAFETY: a buffer of one and its length, no changes, and a timeout that lives through the call.
            let count = unsafe { libc::kevent(queue, std::ptr::null(), 0, &raw mut event, 1, &raw const timeout) };
            if count < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return None;
            }
            if count == 0 {
                return Some(Gone::TimeUp);
            }
            return Some(if event.filter == libc::EVFILT_PROC {
                Gone::Process(event.ident as u32)
            } else {
                Gone::Path(event.udata as usize)
            });
        }
    })();
    for fd in descriptors {
        // SAFETY: each was opened above and is closed once.
        unsafe { libc::close(fd) };
    }
    // SAFETY: opened above and closed once.
    unsafe { libc::close(queue) };
    gone.unwrap_or_else(|| {
        // A queue that broke can't watch: the limit still holds.
        std::thread::sleep(limit.saturating_sub(began.elapsed()));
        Gone::TimeUp
    })
}

/// Whether `name` is still the file or folder `fd` was opened on: there, and the same one, not gone, moved away or put back as another.
fn still_names(name: &CStr, fd: RawFd) -> bool {
    // SAFETY: zeroed `stat`s are valid buffers for the calls to fill; the descriptor is open and the string ends where it should.
    unsafe {
        let mut by_descriptor: libc::stat = std::mem::zeroed();
        let mut by_name: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &raw mut by_descriptor) == 0
            && libc::stat(name.as_ptr(), &raw mut by_name) == 0
            && (by_descriptor.st_dev, by_descriptor.st_ino) == (by_name.st_dev, by_name.st_ino)
    }
}

/// Asks a process to end, or tells it to. Says whether it was there to be told.
pub fn signal_process(pid: u32, kill: bool) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    // SAFETY: only a number and a signal go in.
    unsafe { libc::kill(pid, if kill { libc::SIGKILL } else { libc::SIGTERM }) == 0 }
}

/// Signals an owned spawned process group. Zero/current-group, one/all-processes and values outside positive pid_t are refused.
pub fn signal_process_group(group: u32, kill: bool) -> bool {
    let Some(target) = process_group_signal_target(group) else { return false };
    // SAFETY: target is the checked negative identifier of a group greater than one; the caller owns the spawned group.
    unsafe { libc::kill(target, if kill { libc::SIGKILL } else { libc::SIGTERM }) == 0 }
}

fn process_group_signal_target(group: u32) -> Option<libc::pid_t> {
    let group = libc::pid_t::try_from(group).ok()?;
    (group > 1).then_some(-group)
}

/// Syncs the folder a file is in, so what was just renamed or removed there stays that way.
pub fn sync_folder_of(path: &Path) -> io::Result<()> {
    let Some(folder) = path.parent() else { return Ok(()) };
    File::open(folder)?.sync_all()
}

/// Where a file of this number on this volume is now. Asks the file system, so nothing is searched, and a volume that's gone or a number nothing has says `None`. The answer may be a different file that has since taken the number, so a caller compares what it finds.
pub fn path_of_file_number(device: u64, inode: u64) -> Option<PathBuf> {
    #[repr(C)]
    struct Fsid {
        val: [i32; 2],
    }
    unsafe extern "C" {
        // sys/fsgetpath.h, public since macOS 10.13. `libc` keeps `fsid_t`'s field private.
        fn fsgetpath(buf: *mut libc::c_char, buflen: libc::size_t, fsid: *mut Fsid, obj_id: u64) -> libc::ssize_t;
    }
    let mut fsid = Fsid {
        val: [i32::try_from(device).ok()?, 0],
    };
    let mut buffer = vec![0u8; 4096];
    // SAFETY: the buffer is its stated length and lives for the call, and `fsid` is a valid struct for it. The kernel writes at most that length.
    let written = unsafe { fsgetpath(buffer.as_mut_ptr().cast(), buffer.len(), &raw mut fsid, inode) };
    let written = usize::try_from(written).ok().filter(|written| *written > 0)?;
    buffer.truncate(written);
    if buffer.last() == Some(&0) {
        buffer.pop();
    }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buffer)))
}

/// The same with nothing synced, for what a kill or a power cut may lose: a cache that can be made again. A sync per small file costs milliseconds on a real disk.
pub fn write_private_file_unsynced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let written = create_private_file(&temp).and_then(|mut file| file.write_all(bytes));
    match written.and_then(|()| std::fs::rename(&temp, path)) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error)
        }
    }
}

/// Makes a new file, mode 0600, for writing. Refuses if anything's already at that name, and a planted link isn't followed.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// The attribute `tmutil addexclusion` sets, which goes with the item wherever it's moved. Its value is the binary property list for the string `com.apple.backupd`.
const BACKUP_EXCLUDE_NAME: &std::ffi::CStr = c"com.apple.metadata:com_apple_backup_excludeItem";
const BACKUP_EXCLUDE_VALUE: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";

fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

/// Keeps a folder out of Time Machine.
pub fn exclude_from_backups(path: &Path) -> io::Result<()> {
    let path = c_path(path)?;
    // SAFETY: both strings are NUL-terminated and live for the call, and the value is its given length. XATTR_NOFOLLOW so a link isn't what gets marked.
    let rc = unsafe {
        libc::setxattr(
            path.as_ptr(),
            BACKUP_EXCLUDE_NAME.as_ptr(),
            BACKUP_EXCLUDE_VALUE.as_ptr().cast(),
            BACKUP_EXCLUDE_VALUE.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Whether [`exclude_from_backups`] has marked this.
pub fn is_excluded_from_backups(path: &Path) -> bool {
    let Ok(path) = c_path(path) else { return false };
    // SAFETY: a null buffer asks only for the value's length, and the strings live for the call.
    let rc = unsafe { libc::getxattr(path.as_ptr(), BACKUP_EXCLUDE_NAME.as_ptr(), std::ptr::null_mut(), 0, 0, libc::XATTR_NOFOLLOW) };
    rc > 0
}

/// Opens a file for appending, made with mode 0600 if new. A link isn't followed.
pub fn append_private_file(path: &Path) -> io::Result<File> {
    // Not blocking: opening a pipe to write would otherwise wait for a reader for ever.
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// What's at a socket's path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketFile {
    Nothing,
    /// A socket of this user's.
    OwnSocket,
    /// Anything else: a file, a link, or someone else's socket.
    Other,
}

pub fn socket_file(path: &Path) -> io::Result<SocketFile> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(SocketFile::Nothing),
        Err(error) => Err(error),
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == current_uid() => Ok(SocketFile::OwnSocket),
        Ok(_) => Ok(SocketFile::Other),
    }
}

/// `mach_timebase_info_data_t`: what turns the kernel's time units into nanoseconds. On Apple silicon they aren't the same.
#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
}

/// Turns the kernel's time units, as `proc_pid_rusage` gives them, into nanoseconds.
pub(crate) fn ticks_to_ns(ticks: u64) -> u64 {
    let mut timebase = Timebase { numer: 0, denom: 0 };
    // SAFETY: the pointer is valid for writes, and the struct matches the C one.
    let rc = unsafe { mach_timebase_info(&raw mut timebase) };
    let ns = if rc == 0 && timebase.denom != 0 {
        u128::from(ticks) * u128::from(timebase.numer) / u128::from(timebase.denom)
    } else {
        u128::from(ticks)
    };
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// What a process has used so far, for a test or a budget to compare at two moments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessCounters {
    pub cpu_ns: u64,
    /// Package and interrupt wake-ups, the numbers Activity Monitor's Energy tab is built from.
    pub wakeups: u64,
    pub context_switches: u64,
    pub threads: u32,
    /// Bytes it's had written to disk in its life, the number SSD wear goes by. Counted when the write reaches the file system, whatever happens to the file after.
    pub disk_bytes_written: u64,
    /// Pages it has had read in from disk (or swap) in its life: a start held up by memory pressure shows here and hardly at all in `cpu_ns`.
    pub page_ins: u64,
}

/// A process's counters. `None` if it's gone or belongs to someone else.
pub fn process_counters(pid: u32) -> Option<ProcessCounters> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::uninit();
    // SAFETY: the buffer is the size the V4 flavour writes.
    let rc = unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast::<libc::rusage_info_t>()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: filled, as rc says.
    let info = unsafe { info.assume_init() };
    let mut task = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = libc::c_int::try_from(size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: the buffer and its size describe `task`, and a return of `size` means it was filled.
    let written = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, task.as_mut_ptr().cast(), size) };
    if written != size {
        return None;
    }
    // SAFETY: filled, as checked.
    let task = unsafe { task.assume_init() };
    Some(ProcessCounters {
        cpu_ns: ticks_to_ns(info.ri_user_time.saturating_add(info.ri_system_time)),
        wakeups: info.ri_pkg_idle_wkups.saturating_add(info.ri_interrupt_wkups),
        context_switches: u64::try_from(task.pti_csw).unwrap_or(0),
        threads: u32::try_from(task.pti_threadnum).unwrap_or(0),
        disk_bytes_written: info.ri_diskio_byteswritten,
        page_ins: info.ri_pageins,
    })
}

/// The most threads [`thread_names`] lists: far past any app's, so a count is never cut short in practice, and bounded all the same.
const MAX_LISTED_THREADS: usize = 512;

/// The names of a process's threads, as each set it (`unnamed` for one that didn't, as libdispatch's workers don't), sorted, for a test that counts threads to say which ones they were. `None` if it's gone or belongs to someone else. Each is read one after another, so a thread that ends meanwhile is left out.
pub fn thread_names(pid: u32) -> Option<Vec<String>> {
    // <sys/proc_info.h>: not in the libc crate.
    const PROC_PIDLISTTHREADS: libc::c_int = 6;
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut handles = vec![0u64; MAX_LISTED_THREADS];
    let room = libc::c_int::try_from(handles.len() * size_of::<u64>()).ok()?;
    // SAFETY: the buffer and its size in bytes describe `handles`; what's written is a count of bytes within it.
    let written = unsafe { libc::proc_pidinfo(pid, PROC_PIDLISTTHREADS, 0, handles.as_mut_ptr().cast(), room) };
    let written = usize::try_from(written).ok().filter(|&bytes| bytes > 0)?;
    handles.truncate(written / size_of::<u64>());
    let size = libc::c_int::try_from(size_of::<libc::proc_threadinfo>()).ok()?;
    let mut names: Vec<String> = handles
        .iter()
        .filter_map(|&handle| {
            let mut info = std::mem::MaybeUninit::<libc::proc_threadinfo>::uninit();
            // SAFETY: the buffer and its size describe `info`, and a return of `size` means it was filled.
            let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTHREADINFO, handle, info.as_mut_ptr().cast(), size) };
            if got != size {
                return None;
            }
            // SAFETY: filled, as checked.
            let info = unsafe { info.assume_init() };
            let bytes: Vec<u8> = info.pth_name.iter().take_while(|&&byte| byte != 0).map(|&byte| byte as u8).collect();
            let name = String::from_utf8_lossy(&bytes).into_owned();
            Some(if name.is_empty() { "unnamed".to_string() } else { name })
        })
        .collect();
    names.sort();
    Some(names)
}

/// What a copy of a file carries over from the original. Only those a new file of the same document should have: where it came from, which keeps Gatekeeper's word on a download, and nothing that's about this copy alone.
const CARRIED_TO_A_COPY: [&str; 2] = ["com.apple.quarantine", "com.apple.metadata:kMDItemWhereFroms"];

/// Attributes the system keeps for itself, which no app may write.
const SYSTEM_ATTRIBUTES: [&str; 3] = ["com.apple.macl", "com.apple.rootless", "com.apple.provenance"];

/// The longest attribute or list of names carried. Far past a quarantine flag or a set of tags.
const MAX_ATTRIBUTE_BYTES: usize = 1024 * 1024;

/// One attribute's value, read at its own size: `None` if it isn't there.
fn read_attribute(path: &std::ffi::CStr, name: &std::ffi::CStr) -> io::Result<Option<Vec<u8>>> {
    // SAFETY: a null buffer asks only for the value's length, and the strings live for the call.
    let size = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
    if size < 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ENOATTR) { Ok(None) } else { Err(error) };
    }
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    if size > MAX_ATTRIBUTE_BYTES {
        return Err(io::Error::other("an attribute too long to carry"));
    }
    let mut value = vec![0u8; size];
    // SAFETY: the buffer is valid for its length, and the strings live for the call. If it grew meanwhile this fails with ERANGE, and isn't carried.
    let read = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), value.as_mut_ptr().cast(), value.len(), 0, 0) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    value.truncate(usize::try_from(read).unwrap_or(0));
    Ok(Some(value))
}

fn write_attribute(path: &std::ffi::CStr, name: &std::ffi::CStr, value: &[u8]) -> io::Result<()> {
    // SAFETY: both strings are NUL-terminated, the value is its own length, and all live for the call.
    let rc = unsafe { libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The names of a file's extended attributes.
fn attribute_names(path: &std::ffi::CStr) -> io::Result<Vec<std::ffi::CString>> {
    // SAFETY: a null buffer asks only for the list's length.
    let size = unsafe { libc::listxattr(path.as_ptr(), std::ptr::null_mut(), 0, 0) };
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    let size = usize::try_from(size).unwrap_or(usize::MAX).min(MAX_ATTRIBUTE_BYTES);
    let mut names = vec![0u8; size];
    // SAFETY: the buffer is valid for its length, and the path lives for the call.
    let read = unsafe { libc::listxattr(path.as_ptr(), names.as_mut_ptr().cast(), names.len(), 0) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    names.truncate(usize::try_from(read).unwrap_or(0));
    Ok(names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .filter_map(|name| std::ffi::CString::new(name).ok())
        .collect())
}

/// **Gives a replacement file what the one it replaces had,** for a save that writes a new file and moves it into place: every extended attribute it can,
/// among them Finder tags and `com.apple.quarantine`, and the ACL. A save over a file is the same file to the person using it. Each attribute goes by
/// itself, so one the system protects, as `com.apple.macl` is, doesn't stop the rest. Says how many couldn't be carried; the save goes on either way, and
/// says so. Its times and mode aren't touched.
pub fn carry_attributes(from: &Path, to: &Path) -> io::Result<usize> {
    let (from_c, to_c) = (c_path(from)?, c_path(to)?);
    let mut missed = 0;
    for name in attribute_names(&from_c)? {
        // What the system keeps for itself and won't let a process set, as the sandbox's access list is: not carried, and not worth a note on every save (review).
        if SYSTEM_ATTRIBUTES.iter().any(|system| name.to_bytes().starts_with(system.as_bytes())) {
            continue;
        }
        match read_attribute(&from_c, &name).and_then(|value| value.map_or(Ok(()), |value| write_attribute(&to_c, &name, &value))) {
            Ok(()) => {}
            Err(_) => missed += 1,
        }
    }
    // Last: a restrictive ACL can deny the attribute writes above. copyfile(COPYFILE_ACL) also rewrites quarantine on macOS 27,
    // losing the original download's time and agent, so copy only the native ACL through checked descriptors.
    if carry_acl(from, to).is_err() {
        missed += 1;
    }
    Ok(missed)
}

/// Native extended ACLs, with no copyfile quarantine side effect. Both files stay open until the final ACL is installed.
fn carry_acl(from: &Path, to: &Path) -> io::Result<()> {
    // sys/acl.h: acl_type_t is a C enum; acl_t is an opaque pointer, owned until acl_free.
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_set_fd_np(fd: libc::c_int, acl: *mut libc::c_void, kind: libc::c_int) -> libc::c_int;
        fn acl_init(count: libc::c_int) -> *mut libc::c_void;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }
    const EXTENDED: libc::c_int = 0x0000_0100;
    let from = crate::document_file::open_regular(from).map_err(crate::document_file::Refused::into_io)?;
    let to = crate::document_file::open_regular(to).map_err(crate::document_file::Refused::into_io)?;
    // SAFETY: the descriptor remains live, and EXTENDED is ACL_TYPE_EXTENDED from sys/acl.h.
    let mut acl = unsafe { acl_get_fd_np(from.as_raw_fd(), EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ENOENT) {
            return Err(error);
        }
        // An open file cannot be a missing path: ENOENT here means it has no extended ACL. Install an empty one, not the target's inherited ACL.
        // SAFETY: zero asks the system for an empty owned ACL; null is checked before any use.
        acl = unsafe { acl_init(0) };
        if acl.is_null() {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: the target descriptor and owned ACL are live, with the ABI's (fd, acl, type) argument order.
    let changed = unsafe { acl_set_fd_np(to.as_raw_fd(), acl, EXTENDED) };
    let error = (changed != 0).then(io::Error::last_os_error);
    // SAFETY: this is the one release of the non-null ACL returned by acl_get_fd_np or acl_init. No early return follows allocation.
    unsafe { acl_free(acl) };
    error.map_or(Ok(()), Err)
}

/// **Gives a copy of a file what it should keep of the original:** the quarantine flag and where it was downloaded from, so a copy of a download is still one. A Save As, which is another file, gets only these. Says how many couldn't be carried.
pub fn carry_origin(from: &Path, to: &Path) -> io::Result<usize> {
    let (from_c, to_c) = (c_path(from)?, c_path(to)?);
    let mut missed = 0;
    for name in CARRIED_TO_A_COPY {
        let name = std::ffi::CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        match read_attribute(&from_c, &name).and_then(|value| value.map_or(Ok(()), |value| write_attribute(&to_c, &name, &value))) {
            Ok(()) => {}
            Err(_) => missed += 1,
        }
    }
    Ok(missed)
}

/// The value of one extended attribute, for tests and reports. `None` if it isn't there.
pub fn attribute(path: &Path, name: &str) -> Option<Vec<u8>> {
    let (path, name) = (c_path(path).ok()?, std::ffi::CString::new(name).ok()?);
    read_attribute(&path, &name).ok().flatten()
}

/// Sets one extended attribute, for tests.
pub fn set_attribute(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
    let (path, name) = (
        c_path(path)?,
        std::ffi::CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
    );
    // SAFETY: both strings are NUL-terminated, the value is its own length, and all live for the call.
    let rc = unsafe { libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn note_interrupt(_signal: libc::c_int) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Ctrl-C, as a flag a long job looks at between its steps, so it can clean up after itself and end cleanly instead of being cut off where it stands. Installed once; the flag is the same one every time.
pub fn interrupt_flag() -> &'static std::sync::atomic::AtomicBool {
    // SAFETY: the handler only stores into an atomic, which is async-signal-safe, and `signal` takes a function pointer of that shape.
    unsafe {
        libc::signal(libc::SIGINT, note_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    &INTERRUPTED
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Failure: an invalid owned-group number becomes kill's current-group or all-processes sentinel, or overflows pid_t. Test conversion without signalling anything.
    #[test]
    fn group_signal_targets_never_address_current_or_all_processes() {
        for group in [0, 1, libc::pid_t::MAX as u32 + 1, u32::MAX] {
            assert_eq!(process_group_signal_target(group), None, "group {group}");
        }
        assert_eq!(process_group_signal_target(2), Some(-2));
        assert_eq!(process_group_signal_target(libc::pid_t::MAX as u32), Some(-libc::pid_t::MAX));
    }

    /// Failure: a process of another user (launchd, pid 1: `kill` answers "not permitted", not "no such process") reads as gone, so a file its maker still
    /// owns is taken for a dead process's and moved; or a pid no process has reads as alive.
    #[test]
    fn a_process_that_cant_be_signalled_still_exists() {
        assert!(process_exists(std::process::id()));
        assert!(process_exists(1), "launchd answers EPERM, which is alive");
        assert!(process_exists(0), "a number that isn't a process number is taken as alive");
        assert!(!process_exists(4_000_001), "no process has this number");
    }

    fn temp(name: &str) -> recto_testpdf::TempDir {
        recto_testpdf::TempDir::new(&format!("recto-local-{name}-"))
    }

    /// Failure: the names of a process's threads, which a failing thread count prints, are missing, cut short or garbled, so a CI log can't say which threads were over. A thread named here is listed by its name, as many names as the count, and a process that isn't there gives none.
    #[test]
    fn a_threads_name_is_listed() {
        let (ready, wait) = std::sync::mpsc::channel();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let named = std::thread::Builder::new()
            .name("recto-named-for-a-test".into())
            .spawn(move || {
                ready.send(()).unwrap();
                let _ = stopped.recv();
            })
            .unwrap();
        wait.recv().unwrap();
        let names = thread_names(std::process::id()).unwrap();
        assert!(names.iter().any(|name| name == "recto-named-for-a-test"), "{names:?}");
        assert!(names.len() >= 2, "{names:?}");
        stop.send(()).unwrap();
        named.join().unwrap();
        assert_eq!(thread_names(999_999), None);
    }

    /// Failure (PLAN, "A quiet QA app outlives a test or script"): a quiet run whose test was killed, or whose worktree was removed, runs on to its time limit, as nothing was watching for either. A watch ends when the process does, when a folder or file goes, or at the limit, and what's already gone counts at once.
    #[test]
    fn a_watch_ends_with_what_it_watches() {
        let dir = temp("gone");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app");
        std::fs::write(&file, "x").unwrap();
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            child.kill().unwrap();
            child.wait().unwrap();
        });
        assert_eq!(wait_until_gone(&[pid], &[&dir, &file], Duration::from_secs(20)), Gone::Process(pid));
        killer.join().unwrap();
        assert_eq!(wait_until_gone(&[pid], &[], Duration::from_secs(20)), Gone::Process(pid), "already gone");
        let me = std::process::id();
        let remover = {
            let file = file.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::remove_file(file).unwrap();
            })
        };
        assert_eq!(wait_until_gone(&[me], &[&dir, &file], Duration::from_secs(20)), Gone::Path(1));
        remover.join().unwrap();
        assert_eq!(wait_until_gone(&[me], &[&file], Duration::from_secs(20)), Gone::Path(0), "never there");
        let remover = {
            let dir = dir.to_path_buf();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                std::fs::remove_dir_all(dir).unwrap();
            })
        };
        assert_eq!(wait_until_gone(&[me], &[&dir], Duration::from_secs(20)), Gone::Path(0), "the folder went");
        remover.join().unwrap();
        let began = std::time::Instant::now();
        assert_eq!(wait_until_gone(&[me], &[], Duration::from_millis(200)), Gone::TimeUp);
        assert!(began.elapsed() >= Duration::from_millis(200));
    }

    /// Failure: a path removed between its descriptor's opening and its watch being added is never seen to go, as the removal came before the watch, and the wait runs
    /// to its limit (`a_removed_fixture_lease_ends_its_observer_then_restores`, a full check under load, 2026-12-02: `TimeUp` after 60 s). A quiet run whose state folder
    /// or program went in that moment ran on to its time limit. Here the removal lands in that moment every time.
    #[test]
    fn a_path_removed_as_its_watch_is_added_still_ends_the_wait() {
        let dir = temp("gone-between");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app");
        std::fs::write(&file, "x").unwrap();
        let me = std::process::id();
        let remove = |_: usize| std::fs::remove_file(&file).unwrap();
        assert_eq!(
            wait_until_gone_watching(&[me], &[&file], Duration::from_secs(2), &remove),
            Gone::Path(0),
            "removed"
        );
        std::fs::write(&file, "x").unwrap();
        let moved = dir.join("moved");
        let rename = |_: usize| std::fs::rename(&file, &moved).unwrap();
        assert_eq!(
            wait_until_gone_watching(&[me], &[&file], Duration::from_secs(2), &rename),
            Gone::Path(0),
            "moved away"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Failure: the wait spins or misses a closed peer, so a dead client holds its slot until a deadline, or an idle server burns CPU.
    #[test]
    fn poll_blocks_until_ready_and_sees_a_closed_peer() {
        let (a, b) = Stream::pair().unwrap();
        let mut entries = [PollEntry::new(a.token(), true, false)];
        poll(&mut entries, Some(Duration::from_millis(10))).unwrap();
        assert!(!entries[0].readable && !entries[0].gone);
        (&b).write_all(b"x").unwrap();
        poll(&mut entries, None).unwrap();
        assert!(entries[0].readable);
        let mut byte = [0];
        (&a).read_exact(&mut byte).unwrap();
        drop(b);
        // A closed peer shows as readable, with nothing to read. It needs read interest here: macOS reports no hang-up for a socket with no interest at all.
        poll(&mut entries, None).unwrap();
        assert!(entries[0].readable || entries[0].gone);
        assert_eq!((&a).read(&mut byte).unwrap(), 0);
        // A place in the list that's skipped doesn't wake anything and doesn't fail.
        let mut skipped = [PollEntry::new(Token::NONE, true, true)];
        poll(&mut skipped, Some(Duration::from_millis(1))).unwrap();
        assert!(!skipped[0].readable && !skipped[0].writable && !skipped[0].gone);
    }

    /// Failure: the socket is reachable by other users, or the peer's user can't be read, so the check it rests on means nothing.
    #[test]
    fn a_bound_socket_is_private_and_knows_its_peer() {
        let dir = temp("bind");
        ensure_private_dir(&dir).unwrap();
        let path = dir.join("s");
        let listener = Listener::bind(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(socket_file(&path).unwrap(), SocketFile::OwnSocket);
        let client = Stream::connect(&path).unwrap();
        let mut entries = [PollEntry::new(listener.token(), true, false)];
        poll(&mut entries, None).unwrap();
        let server = listener.accept().unwrap().unwrap();
        assert_eq!(server.peer_uid().unwrap(), current_uid());
        assert_eq!(client.peer_uid().unwrap(), current_uid());
        assert!(listener.accept().unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Failure: a folder another thread is making at the same moment is refused, so that thread's own write fails: the folder is seen as it is the moment
    /// it exists, before the maker narrows it, which [`check_private_dir`] refuses. The step that makes it leaves it private already.
    #[test]
    fn a_folder_is_private_the_moment_it_exists() {
        let root = temp("at-once");
        let dir = root.join("made");
        create_private_dir(&dir).unwrap();
        check_private_dir(&dir).expect("what another thread sees, with nothing after the call that made it");
    }

    /// Failure: a folder others can reach, or a link planted where the private folder should be, is used anyway.
    #[test]
    fn folders_that_arent_private_are_refused() {
        let dir = temp("private");
        ensure_private_dir(&dir).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_private_dir(&dir).is_err(), "a group-readable folder was accepted");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.with_extension("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err(), "a link was accepted");
        std::fs::remove_file(&link).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Failure: a file moved to another folder can't be found, so a tab that could have followed it says it's gone. Or a number nothing has, or a volume that isn't there, answers with something other than nothing.
    #[test]
    fn a_moved_file_is_found_by_its_number() {
        let dir = temp("moved");
        ensure_private_dir(&dir).unwrap();
        ensure_private_dir(&dir.join("elsewhere")).unwrap();
        let (from, to) = (dir.join("a.pdf"), dir.join("elsewhere/b.pdf"));
        std::fs::write(&from, b"x").unwrap();
        let meta = std::fs::metadata(&from).unwrap();
        let (device, inode) = (meta.dev(), meta.ino());
        std::fs::rename(&from, &to).unwrap();
        let found = path_of_file_number(device, inode).expect("found").canonicalize().unwrap();
        assert_eq!(found, to.canonicalize().unwrap());
        std::fs::remove_file(&to).unwrap();
        assert!(path_of_file_number(device, inode).is_none_or(|path| path != found), "it's gone");
        assert_eq!(path_of_file_number(0x7fff_fff0, 2), None, "no such volume");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Failure: a file others can write, a planted link or a huge file is read as if it were ours.
    #[test]
    fn only_private_files_are_read() {
        let dir = temp("files");
        ensure_private_dir(&dir).unwrap();
        let file = dir.join("f");
        assert_eq!(read_private_file(&file, 16).unwrap(), None);
        write_private_file(&file, b"hello").unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(read_private_file(&file, 16).unwrap().unwrap(), b"hello");
        assert!(read_private_file(&file, 2).is_err(), "too long");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_private_file(&file, 16).is_err(), "writable by others");
        let link = dir.join("l");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_private_file(&link, 16).is_err(), "through a link");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Failure: the numbers budgets depend on read as zero, so an "idle" test passes whatever the server does.
    #[test]
    fn counters_report_this_process() {
        let before = process_counters(std::process::id()).unwrap();
        let mut spin = 0u64;
        for i in 0..5_000_000u64 {
            spin = spin.wrapping_add(i).rotate_left(3);
        }
        std::hint::black_box(spin);
        let after = process_counters(std::process::id()).unwrap();
        assert!(after.cpu_ns > before.cpu_ns);
        assert!(after.threads >= 1);
        assert!(real_home().is_some());
        assert!(system_temp_dir().is_some_and(|temp| temp.is_absolute()), "{:?}", system_temp_dir());
    }

    /// Failure: a swap loses one side, or a process can't be found by what it's running, so the updater would replace an app that's still in use.
    #[test]
    fn a_swap_is_whole_and_a_process_is_found_by_its_program() {
        let dir = temp("swap");
        ensure_private_dir(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(a.join("from-a"), b"x").unwrap();
        std::fs::write(b.join("from-b"), b"y").unwrap();
        swap_paths(&a, &b).unwrap();
        assert!(a.join("from-b").exists() && b.join("from-a").exists());
        assert!(swap_paths(&a, &dir.join("missing")).is_err());
        assert!(a.join("from-b").exists(), "a failed swap changes nothing");
        std::fs::remove_dir_all(&dir).unwrap();
        let me = std::env::current_exe().unwrap();
        assert!(processes_running(&me).contains(&std::process::id()));
        assert_eq!(
            process_path(std::process::id()).map(|path| path.canonicalize().unwrap()),
            Some(me.canonicalize().unwrap())
        );
        assert!(processes_running(Path::new("/no/such/program")).is_empty());
    }

    /// Failure: what's started to install an update ends with the app that started it, or takes the app's output as its own.
    #[test]
    fn a_detached_program_writes_its_log_on_its_own() {
        let dir = temp("detached");
        ensure_private_dir(&dir).unwrap();
        let log = dir.join("log");
        let pid = spawn_detached(
            Path::new("/bin/sh"),
            &["-c".into(), "echo hello \"$X\"; [ -t 0 ] && echo tty || echo no-tty".into()],
            &[("X".into(), "there".into())],
            &log,
        )
        .unwrap();
        assert!(pid > 0);
        for _ in 0..200 {
            if std::fs::read_to_string(&log).is_ok_and(|text| text.contains("tty")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "hello there\nno-tty\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
