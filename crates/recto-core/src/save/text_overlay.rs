//! Copy-on-write merging of M3 text-edit overlays into own-file and imported PDF page dictionaries during Save.

use super::Copy;
use super::copying::remap;
use super::sinks::Sink;
use crate::save_error::SaveError;
use lopdf::{Dictionary, IndexedReader, Object, ObjectId};
use std::collections::HashMap;

pub(super) fn apply_text_overlay<'c>(
    source: &IndexedReader,
    page_index: usize,
    replacements: &[crate::text_edit::TextReplacement],
    box_override: Option<crate::page_box::PageBoxEdit>,
    writer: &mut impl Sink<'c>,
) -> Result<crate::text_edit::TextOverlay, SaveError> {
    let mut sink_err: Option<SaveError> = None;
    let overlay = crate::text_edit::apply_page_text_edits_overlay(
        source,
        page_index,
        replacements,
        box_override,
        |obj| writer.add(obj),
        |err| {
            sink_err = Some(err);
            crate::text_edit::TextEditError::RewriteFailed("save sink stopped".into())
        },
    );
    match overlay {
        Ok(o) => Ok(o),
        Err(err) => Err(sink_err.unwrap_or_else(|| SaveError::TextEdit(err.to_string()))),
    }
}

pub(super) fn merge_own_overlay(
    reader: &IndexedReader,
    orig_dict: &Dictionary,
    dict: &mut Dictionary,
    overlay: crate::text_edit::TextOverlay,
) -> Result<(), SaveError> {
    crate::text_edit::merge_overlay_into_page_dict(Some((reader, orig_dict)), dict, overlay).map_err(|e| SaveError::TextEdit(e.to_string()))
}

pub(super) fn merge_imported_overlay(
    source: &IndexedReader,
    src_dict: &Dictionary,
    copy: &Copy,
    numbers: &HashMap<u32, ObjectId>,
    dict: &mut Dictionary,
    overlay: crate::text_edit::TextOverlay,
) -> Result<(), SaveError> {
    let mut out = Vec::with_capacity(overlay.streams.len());
    for entry in overlay.streams {
        match entry {
            // B2: Provenance is tracked explicitly per entry so destination IDs never collide with source IDs.
            crate::text_edit::ContentStreamRef::New(id) => out.push(Object::Reference(id)),
            crate::text_edit::ContentStreamRef::Original(orig) => {
                out.push(remap(&orig, copy, numbers).ok_or_else(|| SaveError::TextEdit("couldn't remap page content stream".into()))?);
            }
        }
    }
    let remapped_contents = if out.len() == 1 { out.pop().expect("one") } else { Object::Array(out) };
    dict.set("Contents", remapped_contents);
    if overlay.added_fonts.is_empty() {
        return Ok(());
    }
    // Resolve `/Resources` and `/Font` directly from the original `src_dict` on `source` (using full `(num, gen)`
    // ObjectIds BEFORE `share` ever replaced them), then remap every nested reference copy-on-write; fail closed on error.
    let src_resources = match src_dict.get(b"Resources").ok() {
        None => Dictionary::new(),
        Some(Object::Dictionary(d)) => d.clone(),
        Some(Object::Reference(id)) => match source.resolve_object(*id) {
            Ok(Object::Dictionary(d)) => d,
            _ => return Err(SaveError::TextEdit("couldn't resolve imported page resources".into())),
        },
        Some(_) => return Err(SaveError::TextEdit("imported page resources aren't a dictionary".into())),
    };
    let src_fonts = match src_resources.get(b"Font").ok() {
        None => Dictionary::new(),
        Some(Object::Dictionary(d)) => d.clone(),
        Some(Object::Reference(id)) => match source.resolve_object(*id) {
            Ok(Object::Dictionary(d)) => d,
            _ => return Err(SaveError::TextEdit("couldn't resolve imported page fonts".into())),
        },
        Some(_) => return Err(SaveError::TextEdit("imported page fonts aren't a dictionary".into())),
    };
    let mut resources = match remap(&Object::Dictionary(src_resources), copy, numbers) {
        Some(Object::Dictionary(d)) => d,
        _ => return Err(SaveError::TextEdit("couldn't remap imported page resources".into())),
    };
    let mut fonts = match remap(&Object::Dictionary(src_fonts), copy, numbers) {
        Some(Object::Dictionary(d)) => d,
        _ => return Err(SaveError::TextEdit("couldn't remap imported page fonts".into())),
    };
    for (res_name, font_id) in overlay.added_fonts {
        fonts.set(res_name, Object::Reference(font_id));
    }
    resources.set("Font", Object::Dictionary(fonts));
    dict.set("Resources", Object::Dictionary(resources));
    Ok(())
}
