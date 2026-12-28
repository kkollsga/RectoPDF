//! **Where a path a command names becomes a tab or a page's source:** `open` and `page insert`, for every session and actor. The file wall itself is
//! [`recto_platform::document_file`], which every open of a document by its path goes through; this is its first check made before the command looks at
//! anything, by the path as it's spelt and with no call to the disk (the person's open runs on the session thread, which mustn't wait on a volume that
//! doesn't answer: the re-read's SF-A), so the answer for a path into `/dev` is the one refusal whatever is behind it (S1's twins: whether `/dev/fd/N` is
//! open, or the person's print, or a file a tab has open, isn't told); then the quiet run's rule. A link into `/dev` is refused, with the same words, by
//! the wall's open on the thread that reads; it isn't taken for a tab whose file is behind it, as a file reached through `/dev/fd` says devfs's device
//! number, not its own volume's (seen 2026-11-14), so its stamp matches no tab's (the twins test has the case).

use crate::{AgentError, SessionAccess};
use std::borrow::Cow;
use std::path::Path;

/// **The path to read a document by, once it's been put to the walls:** whole, not into `/dev` (refused as any file that isn't a PDF is, "This file
/// couldn't be read as a PDF."), and where a confined session's rule looked.
///
/// # Errors
///
/// A relative path's refusal, the wall's `not_pdf`, or the quiet run's `outside_quiet_run`.
/// Whether `path` names a private managed clipboard/blank package or sits inside this session's clipboard directory.
/// Refused with the same `not_pdf` error as `/dev` so callers cannot bypass actor clipboard isolation or probe paths.
fn is_private_managed_path<A: SessionAccess>(access: &A, path: &Path) -> bool {
    let by_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| recto_session::record::is_managed_name(name) || recto_core::blank::is_blank_file_name(name));
    if by_name {
        return true;
    }
    access.page_clipboard().is_some_and(|clip| clip.contains_path(path))
}

pub(crate) fn to_read<'a, A: SessionAccess>(access: &A, path: &'a Path) -> Result<Cow<'a, Path>, AgentError> {
    crate::require_absolute(path)?;
    if recto_platform::document_file::spelt_into_devices(path) || is_private_managed_path(access, path) {
        return Err(AgentError::from(recto_core::OpenError::NotPdf));
    }
    // The file is read where the session's rule looked, and not wherever its name leads by the time the read starts; the tab keeps the name (F3).
    let resolved = access
        .with(|s| s.confinement().to_read(path))
        .ok_or_else(|| crate::quiet_files::outside_the_run(path))?;
    if is_private_managed_path(access, &resolved) {
        return Err(AgentError::from(recto_core::OpenError::NotPdf));
    }
    Ok(resolved)
}
