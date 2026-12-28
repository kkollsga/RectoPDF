//! **Rust-decided magnetic snapping & feedback wording for interactive Page Crop / Shift** (AGENTS.md Rules 2, 4, 7; Astra B3 + S6).
//!
//! Pure, bounded geometry engine shared by the window overlay and unit tests without the app:
//! - Resizing crop handles magnetically snaps moving edges to BOTH drawn orange content edges (`content_shown`)
//!   AND predefined ISO paper sizes (`A5`, `A4`, `A3`), respecting `/UserUnit`, minimum valid PDF dimensions,
//!   and `tol_shown <= 0` (`⌥` Option bypass).
//! - Shifting content magnetically snaps the object (`content_shown` when present, else page bounds) to paper
//!   Left / Right / Top / Bottom edges and Horizontal / Vertical Center, translating local page-layer edges
//!   through staged `extra_turns` into accurate displayed edge names and `/UserUnit`-scaled physical dimensions.

use super::{IsoPaperSize, PageBoxInfo};
use crate::blank::{MAX_PAGE_PT, MIN_PAGE_PT};

/// Minimum shown-page local dimension allowed for interactive crop resizing (matches `command_from_shown_rect`
/// and `PageBoxEdit::validate`).
const MIN_INTERACTIVE_SPAN_U: f32 = 24.0;

/// Rust-decided snap result returned to the host for drawing and committing.
#[derive(Clone, Debug, PartialEq)]
pub struct CropSnapResult {
    /// Adjusted rectangle `[x, y, width, height]` in shown page-layer local coordinates.
    pub rect: [f32; 4],
    /// Adjusted shift delta `[dx, dy]` in shown page-layer local coordinates (`[0, 0]` for resize).
    pub delta: [f32; 2],
    /// Optional vertical alignment guide x-coordinate in shown page-layer local coordinates.
    pub guide_x: Option<f32>,
    /// Optional horizontal alignment guide y-coordinate in shown page-layer local coordinates.
    pub guide_y: Option<f32>,
    /// Complete Rust-formatted live floating badge text (e.g. `"Snap: A4 · 595 × 842 pt"` or `"595 × 842 pt"`).
    pub badge: String,
}

fn page_unit(info: &PageBoxInfo) -> f32 {
    if info.user_unit.is_finite() && info.user_unit > 0.0 {
        info.user_unit
    } else {
        1.0
    }
}

struct AxisSnap {
    min: f32,
    max: f32,
    label: Option<&'static str>,
    guide: Option<f32>,
    is_content: bool,
}

#[allow(clippy::too_many_arguments)]
fn snap_resize_axis(
    min_v: f32,
    max_v: f32,
    other_span: f32,
    moves_min: bool,
    moves_max: bool,
    content_min: Option<f32>,
    content_max: Option<f32>,
    snap_sizes: &[(&'static str, f32, f32)],
    min_span: f32,
    tol: f32,
) -> AxisSnap {
    let mut out = AxisSnap {
        min: min_v,
        max: max_v,
        label: None,
        guide: None,
        is_content: false,
    };
    if !((moves_min || moves_max) && tol.is_finite() && tol > 0.0) {
        return out;
    }
    let cur_span = max_v - min_v;
    let mut best_dist = tol + 0.001;
    let mut best_other_dist = f32::INFINITY;
    let mut best_edge: Option<f32> = None;
    let mut best_span: Option<f32> = None;
    let mut best_is_content = false;
    let mut best_label: Option<&'static str> = None;

    if let Some(target_edge) = if moves_min { content_min } else { content_max } {
        let cur_edge = if moves_min { min_v } else { max_v };
        let new_span = if moves_min { max_v - target_edge } else { target_edge - min_v };
        let d = (cur_edge - target_edge).abs();
        if new_span >= min_span && new_span <= MAX_PAGE_PT && d < best_dist {
            best_dist = d;
            best_edge = Some(target_edge);
            best_span = None;
            best_is_content = true;
            best_label = Some("Content");
        }
    }

    for &(label, short_u, long_u) in snap_sizes {
        for (cand, other) in [(short_u, long_u), (long_u, short_u)] {
            let d = (cur_span - cand).abs();
            let od = (other_span - other).abs();
            if d < best_dist - 0.01 || (!best_is_content && (d - best_dist).abs() <= 0.01 && od < best_other_dist) {
                best_dist = d;
                best_other_dist = od;
                best_edge = None;
                best_span = Some(cand);
                best_is_content = false;
                best_label = Some(label);
            }
        }
    }

    if let Some(edge) = best_edge {
        if moves_min {
            out.min = edge;
        } else {
            out.max = edge;
        }
        out.guide = Some(edge);
        out.is_content = true;
        out.label = best_label;
    } else if let Some(tw) = best_span {
        if moves_min {
            out.min = out.max - tw;
        } else {
            out.max = out.min + tw;
        }
        out.label = best_label;
    }
    out
}

/// Evaluates interactive resize geometry & magnetic edge snapping while dragging one of the 8 crop handles
/// (`handle_idx` `0..8`) from `start_rect` (`[x, y, w, h]`) by pointer delta `delta` (`[dx, dy]`) in shown
/// page-layer local coordinates.
///
/// Rust owns edge selection, minimum-span clamping, and snapping (Astra Round 2 S5):
/// - An untouched axis is NEVER altered (e.g. dragging the bottom handle of a valid 20-unit-wide `/UserUnit` page
///   keeps width bit-for-bit at 20.0, even with snapping or Option bypass).
/// - `tol_shown <= 0` disables snapping (`⌥` Option bypass).
#[must_use]
pub fn snap_crop_resize(
    info: &PageBoxInfo,
    extra_turns: u8,
    start_rect: [f32; 4],
    delta: [f32; 2],
    content_shown: Option<[f32; 4]>,
    handle_idx: u8,
    tol_shown: f32,
) -> CropSnapResult {
    let unit = page_unit(info);
    let min_span = MIN_INTERACTIVE_SPAN_U.max(MIN_PAGE_PT);
    let moves_left = matches!(handle_idx, 0 | 6 | 7);
    let moves_right = matches!(handle_idx, 2..=4);
    let moves_top = matches!(handle_idx, 0..=2);
    let moves_bottom = matches!(handle_idx, 4..=6);

    let start_min_x = start_rect[0];
    let start_min_y = start_rect[1];
    let start_max_x = start_rect[0] + start_rect[2].max(0.0);
    let start_max_y = start_rect[1] + start_rect[3].max(0.0);

    // Apply pointer delta ONLY to the moving edge(s), preserving untouched dimensions bit-for-bit (Astra Round 2 S5).
    let min_x_span = min_span.min(start_rect[2].max(MIN_PAGE_PT));
    let min_y_span = min_span.min(start_rect[3].max(MIN_PAGE_PT));
    let mut min_x0 = start_min_x;
    let mut max_x0 = start_max_x;
    let mut min_y0 = start_min_y;
    let mut max_y0 = start_max_y;
    if moves_left {
        min_x0 = (start_min_x + delta[0]).min(start_max_x - min_x_span);
    } else if moves_right {
        max_x0 = (start_max_x + delta[0]).max(start_min_x + min_x_span);
    }
    if moves_top {
        min_y0 = (start_min_y + delta[1]).min(start_max_y - min_y_span);
    } else if moves_bottom {
        max_y0 = (start_max_y + delta[1]).max(start_min_y + min_y_span);
    }

    let snap_sizes: Vec<(&'static str, f32, f32)> = IsoPaperSize::ALL
        .iter()
        .filter_map(|size| {
            let [s, l] = size.size_pt();
            let (su, lu) = (s / unit, l / unit);
            ((min_span..=MAX_PAGE_PT).contains(&su) && (min_span..=MAX_PAGE_PT).contains(&lu)).then_some((size.label(), su, lu))
        })
        .collect();

    let x_snap = snap_resize_axis(
        min_x0,
        max_x0,
        max_y0 - min_y0,
        moves_left,
        moves_right,
        content_shown.map(|c| c[0]),
        content_shown.map(|c| c[0] + c[2]),
        &snap_sizes,
        min_x_span,
        tol_shown,
    );
    let y_snap = snap_resize_axis(
        min_y0,
        max_y0,
        x_snap.max - x_snap.min,
        moves_top,
        moves_bottom,
        content_shown.map(|c| c[1]),
        content_shown.map(|c| c[1] + c[3]),
        &snap_sizes,
        min_y_span,
        tol_shown,
    );

    let out_w = (x_snap.max - x_snap.min).max(0.0);
    let out_h = (y_snap.max - y_snap.min).max(0.0);
    // Physical displayed dimensions account for `/UserUnit` and staged `extra_turns` (Astra S6).
    let (phys_w, phys_h) = if (extra_turns & 1) == 1 {
        (out_h * unit, out_w * unit)
    } else {
        (out_w * unit, out_h * unit)
    };
    let exact_paper = (!x_snap.is_content && !y_snap.is_content && (x_snap.label.is_some() || y_snap.label.is_some()))
        .then(|| IsoPaperSize::match_size_pt(phys_w, phys_h))
        .flatten();
    let local_x_is_disp_height = (extra_turns & 1) == 1;
    let dim_x_word = if local_x_is_disp_height { "height" } else { "width" };
    let dim_y_word = if local_x_is_disp_height { "width" } else { "height" };

    let snap_tag = if let Some(exact) = exact_paper {
        Some(format!("Snap: {}", exact.label()))
    } else if x_snap.is_content && y_snap.is_content {
        Some("Snap: Content corner".to_string())
    } else if let (Some(wl), Some(hl)) = (x_snap.label, y_snap.label) {
        Some(if wl == hl { format!("Snap: {wl}") } else { format!("Snap: {wl} · {hl}") })
    } else if let Some(wl) = x_snap.label {
        Some(if x_snap.is_content {
            "Snap: Content edge".into()
        } else {
            format!("Snap: {wl} {dim_x_word}")
        })
    } else {
        y_snap.label.map(|hl| {
            if y_snap.is_content {
                "Snap: Content edge".into()
            } else {
                format!("Snap: {hl} {dim_y_word}")
            }
        })
    };

    let dims = format!("{} × {} pt", phys_w.round() as i64, phys_h.round() as i64);
    let badge = match snap_tag {
        Some(tag) => format!("{tag} · {dims}"),
        None => dims,
    };

    CropSnapResult {
        rect: [x_snap.min, y_snap.min, out_w, out_h],
        delta: [0.0, 0.0],
        guide_x: x_snap.guide,
        guide_y: y_snap.guide,
        badge,
    }
}

/// Maps a local flipped page-layer edge (`0=minX`, `1=maxX`, `2=minY`, `3=maxY`) through clockwise `extra_turns`
/// into the real displayed screen edge name (Astra S6).
fn displayed_edge_name(local_edge: u8, extra_turns: u8) -> &'static str {
    // Clockwise order in flipped Y-down coordinates: Left(0) -> Top(1) -> Right(2) -> Bottom(3).
    let base = match local_edge {
        0 => 0u8, // local minX = Left
        2 => 1u8, // local minY = Top
        1 => 2u8, // local maxX = Right
        _ => 3u8, // local maxY = Bottom
    };
    match (base + (extra_turns & 3)) & 3 {
        0 => "Left edge",
        1 => "Top edge",
        2 => "Right edge",
        _ => "Bottom edge",
    }
}

/// Evaluates magnetic alignment snapping while shifting content inside the page (`base_shown` `[x, y, w, h]`).
/// Snaps `content_shown` (or `base_shown` when no content bounds exist) to paper Left/Right/Top/Bottom edges and
/// Horizontal/Vertical Center, with displayed edge labels and physical `/UserUnit` deltas honoring `extra_turns`.
#[must_use]
pub fn snap_crop_shift(
    info: &PageBoxInfo,
    extra_turns: u8,
    base_shown: [f32; 4],
    content_shown: Option<[f32; 4]>,
    delta_shown: [f32; 2],
    tol_shown: f32,
) -> CropSnapResult {
    let unit = page_unit(info);
    let obj = content_shown.unwrap_or(base_shown);
    let base_min_x = base_shown[0];
    let base_max_x = base_shown[0] + base_shown[2];
    let base_mid_x = base_shown[0] + base_shown[2] * 0.5;
    let base_min_y = base_shown[1];
    let base_max_y = base_shown[1] + base_shown[3];
    let base_mid_y = base_shown[1] + base_shown[3] * 0.5;

    let obj_min_x = obj[0];
    let obj_max_x = obj[0] + obj[2];
    let obj_mid_x = obj[0] + obj[2] * 0.5;
    let obj_min_y = obj[1];
    let obj_max_y = obj[1] + obj[3];
    let obj_mid_y = obj[1] + obj[3] * 0.5;

    let mut out_dx = delta_shown[0];
    let mut out_dy = delta_shown[1];
    let mut guide_x: Option<f32> = None;
    let mut guide_y: Option<f32> = None;
    let mut tag_x: Option<&'static str> = None;
    let mut tag_y: Option<&'static str> = None;

    if tol_shown.is_finite() && tol_shown > 0.0 {
        let x_cands = [
            (base_mid_x - obj_mid_x, base_mid_x, "Center"),
            (base_min_x - obj_min_x, base_min_x, displayed_edge_name(0, extra_turns)),
            (base_max_x - obj_max_x, base_max_x, displayed_edge_name(1, extra_turns)),
        ];
        let mut best_x = tol_shown + 0.001;
        for (cand_dx, gx, tag) in x_cands {
            let d = (delta_shown[0] - cand_dx).abs();
            if d < best_x {
                best_x = d;
                out_dx = cand_dx;
                guide_x = Some(gx);
                tag_x = Some(tag);
            }
        }

        let y_cands = [
            (base_mid_y - obj_mid_y, base_mid_y, "Center"),
            (base_min_y - obj_min_y, base_min_y, displayed_edge_name(2, extra_turns)),
            (base_max_y - obj_max_y, base_max_y, displayed_edge_name(3, extra_turns)),
        ];
        let mut best_y = tol_shown + 0.001;
        for (cand_dy, gy, tag) in y_cands {
            let d = (delta_shown[1] - cand_dy).abs();
            if d < best_y {
                best_y = d;
                out_dy = cand_dy;
                guide_y = Some(gy);
                tag_y = Some(tag);
            }
        }
    }

    // Rotate local flipped shift delta into displayed screen-axis delta and scale by `/UserUnit`.
    let (disp_dx, disp_dy) = match extra_turns & 3 {
        0 => (out_dx * unit, out_dy * unit),
        1 => (-out_dy * unit, out_dx * unit),
        2 => (-out_dx * unit, -out_dy * unit),
        _ => (out_dy * unit, -out_dx * unit),
    };
    let delta_str = format!("{:+.0}, {:+.0} pt", disp_dx.round(), disp_dy.round());
    let snap_tag = match (tag_x, tag_y) {
        (Some("Center"), Some("Center")) => Some("Snap: Centered".to_string()),
        (Some(x), Some(y)) => Some(format!("Snap: {x} · {y}")),
        (Some(x), None) => Some(format!("Snap: {x}")),
        (None, Some(y)) => Some(format!("Snap: {y}")),
        (None, None) => None,
    };
    let badge = match snap_tag {
        Some(tag) => format!("{tag} · {delta_str}"),
        None => delta_str,
    };

    CropSnapResult {
        rect: [base_shown[0] + out_dx, base_shown[1] + out_dy, base_shown[2], base_shown[3]],
        delta: [out_dx, out_dy],
        guide_x,
        guide_y,
        badge,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_info(user_unit: f32) -> PageBoxInfo {
        PageBoxInfo {
            media_box: [0.0, 0.0, 612.0, 792.0],
            crop_box: None,
            visible_box: [0.0, 0.0, 612.0, 792.0],
            content_bounds: Some([40.0, 60.0, 540.0, 720.0]),
            has_clipped_content: false,
            has_crop: false,
            rotate_deg: 0,
            user_unit,
            complete: true,
        }
    }

    /// Failure (Astra B3 + S6): crop resize fails to snap to orange content edges or ISO sizes (`A5`/`A4`/`A3`),
    /// ignores `/UserUnit` physical dimensions or `extra_turns` display swaps, or fails Option bypass (`tol == 0`).
    #[test]
    fn crop_resize_snaps_to_content_edges_iso_sizes_user_unit_and_respects_option_bypass() {
        let info = sample_info(1.0);
        let content = Some([40.0, 72.0, 500.0, 660.0]); // x: 40..540, y: 72..732

        // 1. Right handle near orange content right edge (540) -> snaps to 540 with guide & message!
        let r = snap_crop_resize(&info, 0, [0.0, 0.0, 612.0, 792.0], [-68.0, 0.0], content, 3, 8.0);
        assert!((r.rect[2] - 540.0).abs() < 0.01);
        assert_eq!(r.guide_x, Some(540.0));
        assert!(r.badge.starts_with("Snap: Content edge · 540 × 792 pt"), "got {}", r.badge);

        // 2. Bottom-right corner handle near A4 (`595.28 × 841.89`) -> snaps to exact A4!
        let a4 = snap_crop_resize(&info, 0, [0.0, 0.0, 612.0, 792.0], [-14.0, 53.0], content, 4, 8.0);
        assert!((a4.rect[2] - 595.28).abs() < 0.01 && (a4.rect[3] - 841.89).abs() < 0.01);
        assert_eq!(a4.badge, "Snap: A4 · 595 × 842 pt");

        // 3. Option bypass (`tol == 0`): no snapping, no guides, plain physical dimensions.
        let bypass = snap_crop_resize(&info, 0, [0.0, 0.0, 612.0, 792.0], [-14.0, 53.0], content, 4, 0.0);
        assert!((bypass.rect[2] - 598.0).abs() < 0.01 && (bypass.rect[3] - 845.0).abs() < 0.01);
        assert!(bypass.guide_x.is_none() && bypass.guide_y.is_none());
        assert_eq!(bypass.badge, "598 × 845 pt");

        // 4. `/UserUnit = 2.0` + staged 90° turn (`extra_turns = 1`): physical A4 width is 297.64 user units,
        // badge displays physical points with width/height swapped for 90° rotation!
        let uu = sample_info(2.0);
        let r_uu = snap_crop_resize(&uu, 1, [0.0, 0.0, 306.0, 396.0], [-7.0, 24.0], None, 4, 4.0);
        assert!((r_uu.rect[2] - 297.64).abs() < 0.05 && (r_uu.rect[3] - 420.945).abs() < 0.05);
        assert_eq!(r_uu.badge, "Snap: A4 · 842 × 595 pt");

        // 5. Astra Round 2 S5: dragging the bottom handle (`5`) of a valid 20-unit-wide page MUST preserve
        // untouched width `20.0` bit-for-bit (both with snapping enabled and with Option bypass)!
        let narrow = snap_crop_resize(&uu, 0, [0.0, 0.0, 20.0, 100.0], [0.0, 20.0], None, 5, 8.0);
        assert_eq!(narrow.rect[2], 20.0, "untouched narrow width must never expand to 24");
        assert!((narrow.rect[3] - 120.0).abs() < 0.01);
        let narrow_opt = snap_crop_resize(&uu, 0, [0.0, 0.0, 20.0, 100.0], [0.0, 20.0], None, 5, 0.0);
        assert_eq!(narrow_opt.rect[2], 20.0, "Option bypass must preserve untouched narrow width");
    }

    /// Failure (Astra B3 + S6): shift snapping reports local edge names instead of rotated display edges
    /// or fails to snap object edges & center to the paper.
    #[test]
    fn crop_shift_snaps_edges_and_center_with_rotated_display_labels() {
        let info = sample_info(1.0);
        let base = [0.0, 0.0, 600.0, 800.0];
        let content = Some([50.0, 80.0, 400.0, 500.0]); // mid = (250, 330); paper mid = (300, 400) -> center dx=+50, dy=+70

        // Center snap at 0° rotation:
        let c = snap_crop_shift(&info, 0, base, content, [47.0, 73.0], 8.0);
        assert!((c.delta[0] - 50.0).abs() < 0.01 && (c.delta[1] - 70.0).abs() < 0.01);
        assert_eq!(c.guide_x, Some(300.0));
        assert_eq!(c.guide_y, Some(400.0));
        assert_eq!(c.badge, "Snap: Centered · +50, +70 pt");

        // Local minX snap (`dx = -50`) at `extra_turns = 1` (90° CW): local Left becomes displayed Top edge!
        let r90 = snap_crop_shift(&info, 1, base, content, [-48.0, 10.0], 8.0);
        assert!((r90.delta[0] - (-50.0)).abs() < 0.01);
        assert!(r90.badge.starts_with("Snap: Top edge · "), "got {}", r90.badge);

        // Local minX snap at `extra_turns = 2` (180°): local Left becomes displayed Right edge!
        let r180 = snap_crop_shift(&info, 2, base, content, [-48.0, 10.0], 8.0);
        assert!(r180.badge.starts_with("Snap: Right edge · "), "got {}", r180.badge);

        // Local minX snap at `extra_turns = 3` (270° CW): local Left becomes displayed Bottom edge!
        let r270 = snap_crop_shift(&info, 3, base, content, [-48.0, 10.0], 8.0);
        assert!(r270.badge.starts_with("Snap: Bottom edge · "), "got {}", r270.badge);
    }
}
