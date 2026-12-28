//! **Text formatting controls & embedded-only font state for Edit Text mode** (owner, 2026-12-28).
//!
//! Rust owns all available embedded fonts, the explicit "Add Font to PDF…" catalog, size bounds/steps,
//! colour swatches, and formatting mutations. Swift only renders [`TextFormatView`] inside the sidebar
//! tool card when the Text tool is active (hiding the Pages actions strip completely).

use super::sync::text_color_rgb;
use super::{ActiveDraft, EditorState, TextActionOutcome, recompute_draft_layout};
use recto_core::text_edit::{LivePageContext, MAX_FONT_SIZE_TENTHS, MIN_FONT_SIZE_TENTHS, TextStyleOverride, addable_font_label};
use serde::Serialize;

/// Maximum fonts a user may explicitly stage into the page's in-session font picker.
const MAX_ADDED_FONTS: usize = 16;

/// Modern 4×4 rainbow editorial colour palette offered in the sidebar Text colour popover (Rust-decided).
/// Row 1: Neutrals (Ink → Graphite → Cool Gray → White)
/// Row 2: Warm spectrum (Crimson → Tangerine → Amber → Gold)
/// Row 3: Cool spectrum (Emerald → Teal → Sky → Cobalt)
/// Row 4: Deep & vivid accents (Indigo → Violet → Fuchsia → Rose)
pub const COLOR_SWATCHES: &[(u32, &str, &str)] = &[
    // Row 1 — Neutrals
    (0x11_18_27, "#111827", "Ink"),
    (0x4B_55_63, "#4B5563", "Graphite"),
    (0x9C_A3_AF, "#9CA3AF", "Cool Gray"),
    (0xFF_FF_FF, "#FFFFFF", "White"),
    // Row 2 — Warm spectrum
    (0xDC_26_26, "#DC2626", "Crimson"),
    (0xEA_58_0C, "#EA580C", "Tangerine"),
    (0xD9_77_06, "#D97706", "Amber"),
    (0xEA_B3_08, "#EAB308", "Gold"),
    // Row 3 — Cool spectrum
    (0x16_A3_4A, "#16A34A", "Emerald"),
    (0x0D_94_88, "#0D9488", "Teal"),
    (0x02_84_C7, "#0284C7", "Sky"),
    (0x25_63_EB, "#2563EB", "Cobalt"),
    // Row 4 — Deep & vivid accents
    (0x4F_46_E5, "#4F46E5", "Indigo"),
    (0x7C_3A_ED, "#7C3AED", "Violet"),
    (0xC0_26_D3, "#C026D3", "Fuchsia"),
    (0xE1_1D_48, "#E11D48", "Rose"),
];

/// One font option in the sidebar Font menu or "Add Font to PDF…" submenu.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FontOption {
    pub id: String,
    pub label: String,
    pub in_pdf: bool,
}

/// One colour swatch in the sidebar Colour strip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ColorSwatch {
    pub rgb: u32,
    pub hex: String,
    pub label: String,
    pub selected: bool,
}

/// Static UI wording for the Text formatting bar (flattened into [`TextFormatView`] JSON).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FormatLabels {
    pub font_menu_label: String,
    pub add_font_label: String,
    pub size_down_help: String,
    pub size_up_help: String,
    pub add_box_label: String,
    pub place_box_mode: bool,
}

/// Complete Rust-decided view model for the Text formatting controls inside the Edit Mode sidebar card.
/// Embedded inside [`super::TextEditorOverlay`] JSON so zero new FFI surface is required.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TextFormatView {
    pub enabled: bool,
    pub has_draft: bool,
    pub selected_font: String,
    pub selected_font_label: String,
    pub font_size: f32,
    pub size_label: String,
    pub can_shrink: bool,
    pub can_grow: bool,
    pub color_rgb: u32,
    pub color_hex: String,
    pub available_fonts: Vec<FontOption>,
    pub addable_fonts: Vec<FontOption>,
    pub swatches: Vec<ColorSwatch>,
    #[serde(flatten)]
    pub labels: FormatLabels,
}

/// Formats an RGB `u32` (`0xRRGGBB`) as `#RRGGBB`.
#[must_use]
pub fn format_rgb_hex(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0xFF_FF_FF)
}

/// Parses `#RRGGBB` or `RRGGBB` into `0xRRGGBB`.
#[must_use]
pub fn parse_rgb_hex(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// Formats a point size compactly for the size pill (`12` or `12.5`).
#[must_use]
fn format_pt_label(pt: f32) -> String {
    let tenths = (pt * 10.0).round() as i32;
    if tenths % 10 == 0 {
        format!("{} pt", tenths / 10)
    } else {
        format!("{:.1} pt", f32::from(tenths as i16) / 10.0)
    }
}

/// Builds the complete [`TextFormatView`] from the inspected page context, active draft, and session-added fonts.
#[must_use]
pub(super) fn build_format_view(ctx: Option<&LivePageContext>, draft: Option<&ActiveDraft>, added_fonts: &[String], place_box_mode: bool) -> TextFormatView {
    let mut available_fonts: Vec<FontOption> = ctx
        .map(|c| {
            c.available_fonts()
                .into_iter()
                .map(|f| FontOption {
                    id: f.id,
                    label: f.label,
                    in_pdf: f.in_pdf,
                })
                .collect()
        })
        .unwrap_or_default();

    // Append fonts the user explicitly chose via "Add Font to PDF…" (never included by default!).
    for added_id in added_fonts {
        if !available_fonts.iter().any(|f| f.id == *added_id)
            && let Some(label) = addable_font_label(added_id)
        {
            available_fonts.push(FontOption {
                id: added_id.clone(),
                label: label.to_owned(),
                in_pdf: false,
            });
        }
    }

    let addable_fonts: Vec<FontOption> = ctx
        .map(|c| {
            c.addable_fonts()
                .into_iter()
                .filter(|f| !added_fonts.iter().any(|a| a == &f.id))
                .map(|f| FontOption {
                    id: f.id,
                    label: f.label,
                    in_pdf: false,
                })
                .collect()
        })
        .unwrap_or_default();

    let (enabled, has_draft, selected_font, selected_font_label, font_size, color_rgb) = match (ctx, draft) {
        (Some(c), Some(d)) => {
            let default_style = TextStyleOverride::default();
            let synthetic = d
                .added_rect
                .and_then(|r| c.added_box_block(&d.block_id, r, &default_style).ok())
                .map(|(b, _)| b);
            let block = synthetic.as_ref().or_else(|| c.block(&d.block_id));
            let orig_font_id = block.map(|b| String::from_utf8_lossy(&b.style.font_name).into_owned()).unwrap_or_default();
            let sel_font = d.style_override.font.clone().unwrap_or(orig_font_id);
            let sel_label = available_fonts
                .iter()
                .find(|f| f.id == sel_font)
                .map(|f| f.label.clone())
                .or_else(|| addable_font_label(&sel_font).map(str::to_owned))
                .or_else(|| block.map(|b| c.block_font_label(b)))
                .unwrap_or_else(|| sel_font.clone());
            let base_sz = block.map_or(12.0, |b| b.style.font_size);
            let sz = d.style_override.font_size().unwrap_or(base_sz);
            let base_rgb = block.map_or(0x11_18_27, |b| text_color_rgb(b.style.color));
            let rgb = d.style_override.color_rgb.unwrap_or(base_rgb);
            (d.committing.is_none(), true, sel_font, sel_label, sz, rgb)
        }
        _ => {
            let (first_id, first_label) = available_fonts
                .first()
                .map(|f| (f.id.clone(), f.label.clone()))
                .unwrap_or_else(|| (String::new(), "Embedded Font".to_owned()));
            (false, false, first_id, first_label, 12.0, 0x11_18_27)
        }
    };

    let min_pt = f32::from(MIN_FONT_SIZE_TENTHS) / 10.0;
    let max_pt = f32::from(MAX_FONT_SIZE_TENTHS) / 10.0;
    let swatches = COLOR_SWATCHES
        .iter()
        .map(|&(rgb, hex, label)| ColorSwatch {
            rgb,
            hex: hex.to_owned(),
            label: label.to_owned(),
            selected: has_draft && is_close_swatch(color_rgb, rgb),
        })
        .collect();

    TextFormatView {
        enabled,
        has_draft,
        selected_font,
        selected_font_label,
        font_size,
        size_label: format_pt_label(font_size),
        can_shrink: enabled && font_size > min_pt + 0.05,
        can_grow: enabled && font_size < max_pt - 0.05,
        color_rgb,
        color_hex: format_rgb_hex(color_rgb),
        available_fonts,
        addable_fonts,
        swatches,
        labels: FormatLabels {
            font_menu_label: "Fonts in this PDF".to_owned(),
            add_font_label: "Add Font to PDF…".to_owned(),
            size_down_help: "Decrease font size".to_owned(),
            size_up_help: "Increase font size".to_owned(),
            add_box_label: if place_box_mode {
                "Click or drag on page…".to_owned()
            } else {
                "+ Text Box".to_owned()
            },
            place_box_mode,
        },
    }
}

fn is_close_swatch(actual: u32, swatch: u32) -> bool {
    if actual == swatch {
        return true;
    }
    // Treat pure PDF black (#000000..#181818) as matching our Ink (#111827) swatch.
    swatch == 0x11_18_27 && actual <= 0x18_18_18 && {
        let r = (actual >> 16) & 0xFF;
        let g = (actual >> 8) & 0xFF;
        let b = actual & 0xFF;
        r.max(g).max(b) - r.min(g).min(b) <= 8
    }
}

/// Applies a formatting UI action (`"set_font"`, `"add_font"`, `"set_size"`, `"set_color"`) cleanly on `st`.
pub(super) fn apply_format_op(st: &mut EditorState, op: &str, text: &str, flags: u32) -> TextActionOutcome {
    if !(st.edit_mode && st.edit_tool == recto_session::EditTool::Text) {
        return TextActionOutcome::None;
    }
    if st.cache.loaded.is_none() && st.draft.is_none() {
        return TextActionOutcome::None;
    }

    if op == "add_font" {
        let trimmed = text.trim();
        if addable_font_label(trimmed).is_none() {
            return TextActionOutcome::Notice("That font isn't in the supported catalog.".into());
        }
        if !st.cache.added_fonts.iter().any(|f| f == trimmed) {
            if st.cache.added_fonts.len() >= MAX_ADDED_FONTS {
                return TextActionOutcome::Notice("Too many fonts added on this page.".into());
            }
            st.cache.added_fonts.push(trimmed.to_owned());
        }
        // If a draft is open on the current page (and not committing), immediately apply the newly added font to it!
        let tab = st.tab;
        let page = st.page;
        if let Some(draft) = st.draft.as_mut()
            && tab == Some(draft.target.tab)
            && page == draft.target.position
            && draft.committing.is_none()
        {
            draft.style_override.font = Some(trimmed.to_owned());
            let dctx = std::sync::Arc::clone(&draft.ctx);
            recompute_draft_layout(draft, &dctx, &st.staged);
        }
        st.version = st.version.wrapping_add(1);
        return TextActionOutcome::Changed;
    }

    let tab = st.tab;
    let page = st.page;
    let Some(draft) = st.draft.as_mut() else {
        return TextActionOutcome::None;
    };
    if tab != Some(draft.target.tab) || page != draft.target.position || draft.committing.is_some() {
        return TextActionOutcome::None;
    }
    let dctx = std::sync::Arc::clone(&draft.ctx);
    let default_style = TextStyleOverride::default();
    let synthetic = draft
        .added_rect
        .and_then(|r| dctx.added_box_block(&draft.block_id, r, &default_style).ok())
        .map(|(b, _)| b);
    let Some(block) = synthetic.as_ref().or_else(|| dctx.block(&draft.block_id)) else {
        return TextActionOutcome::None;
    };

    let changed = match op {
        "set_font" => {
            let trimmed = text.trim();
            let in_pdf = dctx.available_fonts().iter().any(|f| f.id == trimmed);
            let in_added = st.cache.added_fonts.iter().any(|f| f == trimmed);
            if !in_pdf && !in_added {
                return TextActionOutcome::Notice("That font isn't embedded in this PDF. Use Add Font to PDF… first.".into());
            }
            let orig_id = String::from_utf8_lossy(&block.style.font_name);
            let next_font = if trimmed == orig_id { None } else { Some(trimmed.to_owned()) };
            if draft.style_override.font != next_font {
                draft.style_override.font = next_font;
                true
            } else {
                false
            }
        }
        "set_size" => {
            let current = draft.style_override.font_size().unwrap_or(block.style.font_size);
            let next_pt = match text.trim() {
                "+1" | "up" | "grow" => (current.floor() + 1.0).clamp(4.0, 144.0),
                "-1" | "down" | "shrink" => (current.ceil() - 1.0).clamp(4.0, 144.0),
                other => match other.parse::<f32>() {
                    Ok(v) if v.is_finite() => v.clamp(4.0, 144.0),
                    _ => return TextActionOutcome::None,
                },
            };
            let Some(next_tenths) = TextStyleOverride::quantize_font_size(next_pt) else {
                return TextActionOutcome::None;
            };
            let orig_tenths = TextStyleOverride::quantize_font_size(block.style.font_size);
            let next_override = if Some(next_tenths) == orig_tenths { None } else { Some(next_tenths) };
            if draft.style_override.font_size_tenths != next_override {
                draft.style_override.font_size_tenths = next_override;
                true
            } else {
                false
            }
        }
        "set_color" => {
            let rgb = if !text.trim().is_empty() {
                match parse_rgb_hex(text) {
                    Some(v) => v,
                    None => return TextActionOutcome::None,
                }
            } else {
                flags & 0xFF_FF_FF
            };
            let orig_rgb = text_color_rgb(block.style.color);
            let next_override = if rgb == orig_rgb { None } else { Some(rgb) };
            if draft.style_override.color_rgb != next_override {
                draft.style_override.color_rgb = next_override;
                true
            } else {
                false
            }
        }
        _ => return TextActionOutcome::None,
    };

    if !changed {
        return TextActionOutcome::None;
    }
    recompute_draft_layout(draft, &dctx, &st.staged);
    st.version = st.version.wrapping_add(1);
    TextActionOutcome::Changed
}

/// Converts a [`TextStyleOverride`] into `(font, size, color)` CLI/command strings for `TextEditReplace`.
#[must_use]
pub(super) fn style_to_command_args(style: &TextStyleOverride) -> (Option<String>, Option<String>, Option<String>) {
    let font = style.font.clone();
    let size = style.font_size_tenths.map(|t| {
        if t % 10 == 0 {
            format!("{}", t / 10)
        } else {
            format!("{:.1}", f32::from(t) / 10.0)
        }
    });
    let color = style.color_rgb.map(format_rgb_hex);
    (font, size, color)
}
