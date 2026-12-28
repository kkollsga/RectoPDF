//! **Modal standard PDF page size & Portrait/Landscape crop presets** (owner, 2026-12-28).
//!
//! Computes the document's standard paper dimensions `(short_side_pt, long_side_pt)` as the **mode**
//! (most frequent 1-pt bucket, with exact median inside the winning bucket and deterministic tie-breaking)
//! across surviving pages, and applies Portrait (`short × long`) or Landscape (`long × short`) directly
//! onto any page while respecting native `/Rotate`, staged `extra_turns`, `/UserUnit`, and drawn content.

use super::{MAX_BOX_COORD, MIN_BOX_COORD, PageBoxEdit, PageBoxError, PageBoxInfo, validate_box_f32};
use crate::blank::{DEFAULT_PAGE_SIZE, MAX_PAGE_PT, MIN_PAGE_PT};
use std::collections::BTreeMap;

/// Target orientation preset derived from the document's modal (standard) page dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandardOrientation {
    Portrait,
    Landscape,
}

impl StandardOrientation {
    pub const WORDS: &'static [&'static str] = &["portrait", "landscape"];

    #[must_use]
    pub fn from_name(word: &str) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "portrait" => Some(Self::Portrait),
            "landscape" => Some(Self::Landscape),
            _ => None,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
        }
    }
}

/// Upper sanity bound on physical page dimensions (PDF 1.6 allows `/UserUnit` up to 75,000 × 14,400 pt).
const MAX_PHYSICAL_PAGE_PT: f32 = 1_100_000_000.0;

/// Computes the document's **modal standard paper size** `[short_pt, long_pt]` (`short_pt <= long_pt`)
/// across displayed physical page sizes (preserving large `/UserUnit` dimensions without premature clamping — Astra S6).
///
/// Pages of the same sheet size in portrait (`612 × 792`) and landscape (`792 × 612`) share the same
/// orientation-agnostic bucket `(612, 792)`. Buckets are quantized to 1 pt; the most frequent bucket wins
/// (deterministic tie-break by smallest `(short, long)` bucket), and the exact per-axis median inside the
/// winning bucket is returned. Falls back to US Letter `[612.0, 792.0]` when no valid page sizes are given.
#[must_use]
pub fn modal_standard_page_size(sizes: &[[f32; 2]]) -> [f32; 2] {
    let mut buckets: BTreeMap<(i64, i64), Vec<[f32; 2]>> = BTreeMap::new();
    for &[w, h] in sizes {
        if w.is_finite() && h.is_finite() && w >= MIN_PAGE_PT && h >= MIN_PAGE_PT && w <= MAX_PHYSICAL_PAGE_PT && h <= MAX_PHYSICAL_PAGE_PT {
            let short = w.min(h);
            let long = w.max(h);
            let key = (short.round() as i64, long.round() as i64);
            buckets.entry(key).or_default().push([short, long]);
        }
    }
    let Some((_, best)) = buckets
        .into_iter()
        .max_by(|(ka, va), (kb, vb)| va.len().cmp(&vb.len()).then_with(|| kb.cmp(ka)))
    else {
        return DEFAULT_PAGE_SIZE;
    };
    let mut shorts: Vec<f32> = best.iter().map(|s| s[0]).collect();
    let mut longs: Vec<f32> = best.iter().map(|s| s[1]).collect();
    let round_pt = |v: f32| (v * 100.0).round() / 100.0;
    [round_pt(exact_median(&mut shorts)), round_pt(exact_median(&mut longs))]
}

fn exact_median(vals: &mut [f32]) -> f32 {
    let len = vals.len();
    let mid = len / 2;
    let (left, hi, _) = vals.select_nth_unstable_by(mid, f32::total_cmp);
    if len % 2 == 1 {
        *hi
    } else {
        let lo = left.iter().copied().max_by(f32::total_cmp).unwrap_or(*hi);
        (lo + *hi) * 0.5
    }
}

fn clamp_box_preserving_size(x0: f32, y0: f32, w: f32, h: f32) -> [f32; 4] {
    let max_x0 = (MAX_BOX_COORD - w).max(MIN_BOX_COORD);
    let max_y0 = (MAX_BOX_COORD - h).max(MIN_BOX_COORD);
    let nx0 = x0.clamp(MIN_BOX_COORD, max_x0);
    let ny0 = y0.clamp(MIN_BOX_COORD, max_y0);
    [nx0, ny0, (nx0 + w).min(MAX_BOX_COORD), (ny0 + h).min(MAX_BOX_COORD)]
}

/// Computes a [`PageBoxEdit`] cropping or expanding the page to `orientation` of `standard_size_pt` (`[short, long]`),
/// respecting `/UserUnit`, native `/Rotate`, and staged `extra_turns`.
pub(super) fn compute_standard_orientation(
    info: &PageBoxInfo,
    cur_media: [f32; 4],
    cur_vis: [f32; 4],
    orientation: StandardOrientation,
    standard_size_pt: [f32; 2],
    extra_turns: u8,
) -> Result<PageBoxEdit, PageBoxError> {
    if !standard_size_pt
        .iter()
        .all(|v| v.is_finite() && *v >= MIN_PAGE_PT && *v <= MAX_PHYSICAL_PAGE_PT)
    {
        return Err(PageBoxError::InvalidBox);
    }
    let short = standard_size_pt[0].min(standard_size_pt[1]);
    let long = standard_size_pt[0].max(standard_size_pt[1]);
    let (disp_w, disp_h) = match orientation {
        StandardOrientation::Portrait => (short, long),
        StandardOrientation::Landscape => (long, short),
    };
    let unit = if info.user_unit.is_finite() && info.user_unit > 0.0 {
        info.user_unit
    } else {
        1.0
    };
    let total_turns = (((info.rotate_deg % 360) / 90) as u8).wrapping_add(extra_turns) & 3;
    let (u_w, u_h) = if total_turns & 1 == 1 {
        (disp_h / unit, disp_w / unit)
    } else {
        (disp_w / unit, disp_h / unit)
    };
    if !(MIN_PAGE_PT..=MAX_PAGE_PT).contains(&u_w) || !(MIN_PAGE_PT..=MAX_PAGE_PT).contains(&u_h) {
        return Err(PageBoxError::InvalidBox);
    }

    // Anchor each axis to contain drawn content whenever it fits inside `(u_w, u_h)` (Astra S5).
    // If drawn content is wider/taller than `(u_w, u_h)` (e.g. conservative fallback widths on a clipped
    // landscape-to-portrait sheet), preserve the origin-anchored edge when content starts inside it so left/bottom
    // margins are never cut off; otherwise center on content (or `cur_vis`).
    let origin_cand = clamp_box_preserving_size(cur_media[0], cur_media[1], u_w, u_h);
    let expands_axis = u_w > (cur_media[2] - cur_media[0]) + 0.5 || u_h > (cur_media[3] - cur_media[1]) + 0.5;
    let target = if let Some(cb) = info.content_bounds {
        let cb_w = (cb[2] - cb[0]).max(0.0);
        let cb_h = (cb[3] - cb[1]).max(0.0);
        let pick_axis = |orig0: f32, size: f32, c0: f32, c1: f32, c_span: f32| -> f32 {
            // Strict containment: never clip artwork that actually fits inside `size` (Astra S5).
            if c0 >= orig0 && c1 <= orig0 + size {
                orig0
            } else if c_span <= size {
                // Content fits in the target sheet along this axis -> center around content so none of it is hidden.
                (c0 + c1 - size) * 0.5
            } else if expands_axis && c0 >= orig0 && c0 < orig0 + size {
                // Wider than target (e.g. conservative unmeasured text width) while starting inside origin -> keep origin margin.
                orig0
            } else {
                (c0 + c1 - size) * 0.5
            }
        };
        let x0 = pick_axis(origin_cand[0], u_w, cb[0], cb[2], cb_w);
        let y0 = pick_axis(origin_cand[1], u_h, cb[1], cb[3], cb_h);
        clamp_box_preserving_size(x0, y0, u_w, u_h)
    } else if expands_axis {
        origin_cand
    } else {
        let cx = (cur_vis[0] + cur_vis[2]) * 0.5;
        let cy = (cur_vis[1] + cur_vis[3]) * 0.5;
        clamp_box_preserving_size(cx - u_w * 0.5, cy - u_h * 0.5, u_w, u_h)
    };
    let target = validate_box_f32(target)?;

    // Compare exact quantized boxes strictly (zero tolerance — Astra Round 3 S5): even 0.02 user units at
    // `/UserUnit 1000` is 20 physical points, so any target extending past `cur_media` expands `/MediaBox`.
    let q_target = PageBoxEdit::from_points(target, None)?.media_box_pt();
    let q_media = PageBoxEdit::from_points(cur_media, None)?.media_box_pt();
    let fits_media = q_target[0] >= q_media[0] && q_target[1] >= q_media[1] && q_target[2] <= q_media[2] && q_target[3] <= q_media[3];
    if fits_media {
        let same_as_media = q_target == q_media;
        PageBoxEdit::from_points(q_media, (!same_as_media).then_some(q_target))
    } else {
        PageBoxEdit::from_points(q_target, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page_box::{PageBoxAction, compute_box_edit};

    /// Failure: modal standard size is skewed by outlier pages or splits portrait/landscape copies of the same sheet size.
    #[test]
    fn modal_standard_size_groups_orientations_and_ignores_outliers() {
        // 3 A4 portrait + 2 A4 landscape = 5 A4 pages vs 1 tiny receipt and 1 Letter page -> A4 wins.
        let sizes = [
            [595.28, 841.89],
            [841.89, 595.28],
            [200.0, 300.0],
            [595.28, 841.89],
            [612.0, 792.0],
            [841.89, 595.28],
            [595.28, 841.89],
        ];
        assert_eq!(modal_standard_page_size(&sizes), [595.28, 841.89]);
        assert_eq!(modal_standard_page_size(&[]), DEFAULT_PAGE_SIZE);
    }

    /// Failure: Portrait/Landscape preset clips origin-anchored content on landscape-clipped portrait PDFs
    /// or ignores native `/Rotate` + staged quarter turns.
    #[test]
    fn standard_orientation_uncrops_clipped_portrait_and_honors_rotation() {
        let clipped_landscape = PageBoxInfo {
            media_box: [0.0, 0.0, 842.0, 595.0],
            crop_box: None,
            visible_box: [0.0, 0.0, 842.0, 595.0],
            content_bounds: Some([36.0, 36.0, 559.0, 806.0]),
            has_clipped_content: true,
            has_crop: false,
            rotate_deg: 0,
            user_unit: 1.0,
            complete: true,
        };
        let to_portrait = compute_box_edit(
            &clipped_landscape,
            None,
            PageBoxAction::StandardOrientation {
                orientation: StandardOrientation::Portrait,
                standard_size_pt: [595.0, 842.0],
                extra_turns: 0,
            },
        )
        .expect("portrait preset");
        assert_eq!(to_portrait.media_box_pt(), [0.0, 0.0, 595.0, 842.0]);
        assert_eq!(to_portrait.crop_box_pt(), None);

        // Native `/Rotate 90`: displayed Portrait requires user-space Landscape (842 x 595) so after 90° turn it displays 595 x 842.
        let rotated = PageBoxInfo {
            rotate_deg: 90,
            content_bounds: None,
            ..clipped_landscape
        };
        let rot_portrait = compute_box_edit(
            &rotated,
            None,
            PageBoxAction::StandardOrientation {
                orientation: StandardOrientation::Portrait,
                standard_size_pt: [595.0, 842.0],
                extra_turns: 0,
            },
        )
        .expect("rotated portrait preset");
        assert_eq!(rot_portrait.visible_box_pt(), [0.0, 0.0, 842.0, 595.0]);

        // Astra S5: right-aligned artwork `[650, 100, 810, 500]` on `[0, 0, 842, 595]` must remain completely visible in Portrait!
        let right_aligned = PageBoxInfo {
            content_bounds: Some([650.0, 100.0, 810.0, 500.0]),
            has_clipped_content: false,
            ..clipped_landscape
        };
        let ra_portrait = compute_box_edit(
            &right_aligned,
            None,
            PageBoxAction::StandardOrientation {
                orientation: StandardOrientation::Portrait,
                standard_size_pt: [595.0, 842.0],
                extra_turns: 0,
            },
        )
        .expect("right-aligned portrait");
        let vis = ra_portrait.visible_box_pt();
        assert!(
            vis[0] <= 650.0 && vis[2] >= 810.0 && vis[1] <= 100.0 && vis[3] >= 500.0,
            "artwork hidden: {vis:?}"
        );
        assert!(((vis[2] - vis[0]) - 595.0).abs() < 0.1 && ((vis[3] - vis[1]) - 842.0).abs() < 0.1);

        // Elevated / nonzero-origin artwork `[-200, 900, 200, 1400]` must also be contained completely.
        let elevated = PageBoxInfo {
            media_box: [-250.0, 800.0, 600.0, 1395.0],
            visible_box: [-250.0, 800.0, 600.0, 1395.0],
            content_bounds: Some([-200.0, 900.0, 200.0, 1400.0]),
            ..clipped_landscape
        };
        let el_vis = compute_box_edit(
            &elevated,
            None,
            PageBoxAction::StandardOrientation {
                orientation: StandardOrientation::Portrait,
                standard_size_pt: [595.0, 842.0],
                extra_turns: 0,
            },
        )
        .expect("elevated portrait")
        .visible_box_pt();
        assert!(
            el_vis[0] <= -200.0 && el_vis[2] >= 200.0 && el_vis[1] <= 900.0 && el_vis[3] >= 1400.0,
            "{el_vis:?}"
        );

        // Astra Round 2 S5: strict containment — `[100, 596]` fits inside 595 pt width and must NOT be clipped by 1 pt!
        let near_edge = PageBoxInfo {
            content_bounds: Some([100.0, 50.0, 596.0, 700.0]),
            has_clipped_content: false,
            ..clipped_landscape
        };
        let ne_vis = compute_box_edit(
            &near_edge,
            None,
            PageBoxAction::StandardOrientation {
                orientation: StandardOrientation::Portrait,
                standard_size_pt: [595.0, 842.0],
                extra_turns: 0,
            },
        )
        .expect("near-edge portrait")
        .visible_box_pt();
        assert!(ne_vis[0] <= 100.0 && ne_vis[2] >= 596.0, "1 pt near-edge artwork must never clip: {ne_vis:?}");

        // Astra Round 2 S6: large `/UserUnit 2` page (`8000 x 10000` user space = `16000 x 20000` physical pt)
        // preserves exact physical modal dimensions and validates after dividing by `/UserUnit`.
        let large_modal = modal_standard_page_size(&[[16_000.0, 20_000.0], [20_000.0, 16_000.0]]);
        assert_eq!(large_modal, [16_000.0, 20_000.0]);
        let large_page = PageBoxInfo {
            media_box: [0.0, 0.0, 8_000.0, 10_000.0],
            crop_box: None,
            visible_box: [0.0, 0.0, 8_000.0, 10_000.0],
            content_bounds: None,
            has_clipped_content: false,
            has_crop: false,
            rotate_deg: 0,
            user_unit: 2.0,
            complete: true,
        };
        let large_land = compute_box_edit(
            &large_page,
            None,
            PageBoxAction::StandardOrientation {
                orientation: StandardOrientation::Landscape,
                standard_size_pt: large_modal,
                extra_turns: 0,
            },
        )
        .expect("large UserUnit landscape")
        .visible_box_pt();
        assert_eq!(large_land, [0.0, 0.0, 10_000.0, 8_000.0]);

        // Astra Round 3 S5: strict quantized MediaBox comparison — a 594.98-wide MediaBox with artwork ending at
        // 595.0 and a 595.0-wide target (especially at `/UserUnit 1000`, where 0.02 = 20 physical pt) must expand
        // MediaBox to 595.0 instead of discarding the target as equivalent.
        let sub_pt_media = PageBoxInfo {
            media_box: [0.0, 0.0, 594.98, 842.0],
            crop_box: None,
            visible_box: [0.0, 0.0, 594.98, 842.0],
            content_bounds: Some([10.0, 10.0, 595.0, 800.0]),
            has_clipped_content: true,
            has_crop: false,
            rotate_deg: 0,
            user_unit: 1000.0,
            complete: true,
        };
        let sub_pt_edit = compute_box_edit(
            &sub_pt_media,
            None,
            PageBoxAction::StandardOrientation {
                orientation: StandardOrientation::Portrait,
                standard_size_pt: [595_000.0, 842_000.0],
                extra_turns: 0,
            },
        )
        .expect("sub-point MediaBox expansion");
        assert_eq!(sub_pt_edit.media_box_pt(), [0.0, 0.0, 595.0, 842.0]);
        assert_eq!(sub_pt_edit.crop_box_pt(), None);
    }
}
