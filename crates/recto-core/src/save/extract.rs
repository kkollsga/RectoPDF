//! **Extract / Split PDF (`recto-core::save::extract`)** (Edit Mode M5).
//!
//! Writes any disjoint selection of pages from a live edited document (preserving rotations, highlights,
//! text edits, added text boxes, page-box crops/uncrops, inserted blanks, images, and copied pages) into a
//! brand-new standalone PDF via the single `lopdf` writer (`save_with_password`).
//!
//! Guarantees:
//! - Never modifies the source document's bytes or signatures (Rule 5).
//! - Preserves encryption when the person extracts from an encrypted document (using their in-memory password).
//! - Refuses overwriting an existing destination file unless `replace == true`.

use super::{SaveHooks, SaveOutcome, SaveRequest, Target, save_with_password};
use crate::Password;
use crate::save_error::SaveError;
use std::path::Path;

/// Extracts the pages listed in `request.pages` to a brand-new standalone PDF at `out` (or replaces `out`
/// when `replace == true`).
pub fn extract_pages_with_password(
    request: &SaveRequest<'_>,
    password: Option<&Password>,
    out: &Path,
    replace: bool,
    hooks: &mut dyn SaveHooks,
) -> Result<SaveOutcome, SaveError> {
    if request.pages.is_empty() {
        return Err(SaveError::EditsDontMatch {
            file_pages: request.file_pages,
        });
    }
    let target = if replace { Target::Replace(out) } else { Target::NewFile(out) };
    save_with_password(request, password, target, None, hooks)
}
