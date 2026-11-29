//! No volume identity off the Mac yet: every file reads as on a volume that can't be told from another, so nothing joins by version.

use std::path::Path;

/// Always `None` here.
pub fn volume_identity(_path: &Path) -> Option<[u8; 16]> {
    None
}

/// Always `None` here.
#[cfg(unix)]
pub fn volume_identity_of(_fd: std::os::fd::BorrowedFd<'_>) -> Option<[u8; 16]> {
    None
}

/// The mounts' table is not read off the Mac: `None`, so a caller that needs it refuses.
pub fn real_volumes_mounted(_cap: usize) -> Option<Vec<(u64, [u8; 16])>> {
    None
}

/// How many mounts `real_volumes_mounted` reads at most.
pub const MOUNT_CAP: usize = 128;
