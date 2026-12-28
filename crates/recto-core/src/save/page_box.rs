//! Copy-on-write application of lossless M5 [`crate::page_box::PageBoxEdit`] changes during Save and preview.

use crate::page_box::PageBoxEdit;
use lopdf::{Dictionary, Object};

/// One page-box edit targeting an output page position during Save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageBoxChange {
    /// Zero-based position in `SaveRequest::pages`.
    pub position: u32,
    pub edit: PageBoxEdit,
}

fn rect_object(box_pt: [f32; 4]) -> Object {
    Object::Array(box_pt.into_iter().map(|v| Object::Real(f64::from(v))).collect())
}

/// Applies `edit` losslessly to a page dictionary: sets `/MediaBox`, sets `/CropBox` explicitly (using
/// `media_box` when `crop_box` is `None` so an inherited ancestor `/CropBox` can never re-clip an uncropped
/// or orientation-swapped page — Astra M5 S2), and removes stale `/TrimBox`, `/BleedBox`, and `/ArtBox`.
pub fn apply_page_box_to_dict(dict: &mut Dictionary, edit: PageBoxEdit) {
    let media = edit.media_box_pt();
    dict.set("MediaBox", rect_object(media));
    let crop = edit.crop_box_pt().unwrap_or(media);
    dict.set("CropBox", rect_object(crop));
    dict.remove(b"TrimBox");
    dict.remove(b"BleedBox");
    dict.remove(b"ArtBox");
}
