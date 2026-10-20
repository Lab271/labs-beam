// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The size of the overlay UI (ADR 0054, #73): the dropdown, the picker tiles,
//! the legend, the input toast and Settings.
//!
//! The wall composition -- video, logo gap, borders, split-flap board,
//! screensavers, HUD and the FROZEN/LIVE/saver badges -- is laid out in points
//! at pixels-per-point 1 and never reads any of this. Only the overlays do:
//! through a scaled egui `Style` (`scaled_style`) and, where an overlay draws
//! with explicit sizes, `scale` times those.

use eframe::egui::{self, vec2, FontId, Vec2};
use serde_json::Value;

pub const MIN: f32 = 0.5;
pub const MAX: f32 = 3.0;
/// ADR 0039: 12 px text and 44 px targets, in physical pixels.
pub const MIN_TEXT_PX: f32 = 12.0;
pub const MIN_TARGET_PX: f32 = 44.0;
/// An input tile at scale 1; stills are captured at twice this.
pub const TILE_BASE: Vec2 = vec2(128.0, 72.0);

/// The height of the desk monitor the unscaled sizes were drawn for.
const DESK_HEIGHT: f32 = 1080.0;
/// A screen at least this much wider than tall is the wall.
const WALL_ASPECT: f32 = 3.0;
/// The wall is read from further away than a desk monitor.
const WALL_DISTANCE: f32 = 1.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UiScale {
    Auto,
    Fixed(f32),
}

/// The automatic scale for a screen of this size in points: its height against
/// a 1080 desk, half as large again on a screen shaped like the wall, in steps
/// of a quarter. Never below 1: a small window keeps the sizes it always had.
pub fn auto_scale(screen_pt: Vec2) -> f32 {
    if !(screen_pt.x.is_finite() && screen_pt.y.is_finite()) || screen_pt.x <= 0.0 || screen_pt.y <= 0.0 {
        return 1.0;
    }
    let mut s = screen_pt.y / DESK_HEIGHT;
    if screen_pt.x / screen_pt.y >= WALL_ASPECT {
        s *= WALL_DISTANCE;
    }
    ((s * 4.0).round() / 4.0).clamp(1.0, MAX)
}

/// `beamUiScale` from settings.json, leniently: a file edited by hand must not
/// stop Beam from starting, and anything unreadable means "auto".
pub fn from_setting(v: Option<&Value>) -> UiScale {
    let n = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => {
            let s = s.trim().to_lowercase();
            if s == "auto" {
                return UiScale::Auto;
            }
            s.parse::<f64>().ok()
        }
        _ => None,
    };
    match n.filter(|n| n.is_finite()) {
        Some(n) => UiScale::Fixed((n as f32).clamp(MIN, MAX)),
        None => UiScale::Auto,
    }
}

/// `--ui-scale=` strictly: a typo at the wall is reported, not guessed at.
pub fn parse_flag(v: &str) -> Option<UiScale> {
    if v == "auto" {
        return Some(UiScale::Auto);
    }
    v.parse::<f32>().ok().filter(|n| n.is_finite() && (MIN..=MAX).contains(n)).map(UiScale::Fixed)
}

/// The scale in force, and where it came from: the flag, then settings.json,
/// then the screen. `Auto` at any level falls through to the screen.
pub fn effective(flag: Option<UiScale>, setting: UiScale, screen_pt: Vec2) -> (f32, &'static str) {
    match (flag, setting) {
        (Some(UiScale::Fixed(s)), _) => (s, "--ui-scale"),
        (None, UiScale::Fixed(s)) => (s, "beamUiScale"),
        _ => (auto_scale(screen_pt), "auto"),
    }
}

/// Text at `size` points scaled, but never under the 12 px floor.
pub fn text_pt(size: f32, s: f32, ppp: f32) -> f32 {
    (size * s).max(MIN_TEXT_PX / ppp)
}

/// `base` scaled by `s` for the overlays. Always from the base, never from a
/// style already scaled. Strokes and colours are left alone.
pub fn scaled_style(base: &egui::Style, s: f32, ppp: f32) -> egui::Style {
    let mut st = base.clone();
    for font in st.text_styles.values_mut() {
        font.size = text_pt(font.size, s, ppp);
    }
    let sp = &mut st.spacing;
    sp.item_spacing *= s;
    sp.window_margin *= s;
    sp.menu_margin *= s;
    sp.button_padding *= s;
    sp.indent *= s;
    sp.slider_width *= s;
    sp.slider_rail_height *= s;
    sp.combo_width *= s;
    sp.text_edit_width *= s;
    sp.icon_width *= s;
    sp.icon_width_inner *= s;
    sp.icon_spacing *= s;
    sp.default_area_size *= s;
    sp.tooltip_width *= s;
    sp.menu_width *= s;
    sp.menu_spacing *= s;
    sp.combo_height *= s;
    sp.scroll.bar_width *= s;
    sp.scroll.handle_min_length *= s;
    sp.scroll.bar_inner_margin *= s;
    sp.scroll.bar_outer_margin *= s;
    sp.scroll.floating_width *= s;
    sp.scroll.floating_allocated_width *= s;
    let floor = MIN_TARGET_PX / ppp;
    sp.interact_size = vec2((base.spacing.interact_size.x * s).max(floor), (base.spacing.interact_size.y * s).max(floor));
    st.interaction.interact_radius *= s;
    st.interaction.resize_grab_radius_side *= s;
    st.interaction.resize_grab_radius_corner *= s;
    let v = &mut st.visuals;
    v.window_corner_radius *= s;
    v.menu_corner_radius *= s;
    let w = &mut v.widgets;
    for wv in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        wv.corner_radius *= s;
    }
    st
}

/// The width of the stills the tiles show (`thumbs::THUMB_W`, 256 px). A tile
/// grows to this and no further unless the scale itself asks for more: a still
/// drawn wider than it is would be soft.
const STILL_W: f32 = 256.0;

/// The size of a picker tile: `scale` times the base, grown to fill a half
/// that has room for it up to the still's own width, and no taller than a
/// quarter of the screen. Always 16:9.
pub fn tile_size(scale: f32, strip_w: f32, n: usize, gap: f32, screen_h: f32) -> Vec2 {
    let base = TILE_BASE.x * scale;
    let w = if n == 0 {
        base
    } else {
        let fit = (strip_w - gap * (n as f32 - 1.0)) / n as f32;
        fit.clamp(base, base.max(STILL_W)).min(screen_h * 0.25 * 16.0 / 9.0).max(base)
    };
    vec2(w, w * 9.0 / 16.0)
}

/// Installs the overlay style on `ctx` when (scale, ppp) differs from what is
/// applied, and says whether it did. Always scales `base`, the style as eframe
/// made it, never the context's current one, so the scale cannot compound.
pub fn apply_style(ctx: &egui::Context, base: &egui::Style, applied: &mut Option<(f32, f32)>, s: f32, ppp: f32) -> bool {
    if *applied == Some((s, ppp)) {
        return false;
    }
    ctx.set_style_of(egui::Theme::Dark, scaled_style(base, s, ppp));
    *applied = Some((s, ppp));
    true
}

/// A `FontId` for an overlay with an explicit size.
pub fn font(size: f32, s: f32, ppp: f32) -> FontId {
    FontId::proportional(text_pt(size, s, ppp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn auto_scale_is_one_on_a_1080p_desk() {
        assert_eq!(auto_scale(vec2(1920.0, 1080.0)), 1.0);
        assert_eq!(auto_scale(vec2(2560.0, 1440.0)), 1.25);
        assert_eq!(auto_scale(vec2(3840.0, 2160.0)), 2.0);
    }

    #[test]
    fn auto_scale_on_the_wall_is_1_75() {
        assert_eq!(auto_scale(vec2(6000.0, 1200.0)), 1.75);
    }

    #[test]
    fn auto_scale_never_shrinks_a_window() {
        assert_eq!(auto_scale(vec2(1500.0, 500.0)), 1.0);
        assert_eq!(auto_scale(vec2(3000.0, 600.0)), 1.0);
        assert_eq!(auto_scale(vec2(800.0, 600.0)), 1.0);
    }

    #[test]
    fn auto_scale_steps_in_quarters() {
        for h in [1100.0, 1234.0, 1500.0, 1777.0] {
            let s = auto_scale(vec2(h * 1.6, h));
            assert_eq!(s * 4.0, (s * 4.0).round(), "{h} -> {s}");
        }
        assert_eq!(auto_scale(vec2(1920.0, 1300.0)), 1.25);
    }

    #[test]
    fn auto_scale_tops_out_at_3() {
        assert_eq!(auto_scale(vec2(20000.0, 4000.0)), 3.0);
    }

    #[test]
    fn auto_scale_survives_a_degenerate_screen() {
        for v in [vec2(0.0, 0.0), vec2(f32::NAN, 100.0), vec2(100.0, f32::INFINITY), vec2(-5.0, -5.0), vec2(100.0, 0.0)] {
            assert_eq!(auto_scale(v), 1.0, "{v:?}");
        }
    }

    #[test]
    fn setting_reads_auto_numbers_and_numeric_strings() {
        assert_eq!(from_setting(None), UiScale::Auto);
        assert_eq!(from_setting(Some(&json!("auto"))), UiScale::Auto);
        assert_eq!(from_setting(Some(&json!(" AUTO "))), UiScale::Auto);
        assert_eq!(from_setting(Some(&json!(1.5))), UiScale::Fixed(1.5));
        assert_eq!(from_setting(Some(&json!("1.5"))), UiScale::Fixed(1.5));
        assert_eq!(from_setting(Some(&json!(9))), UiScale::Fixed(3.0));
        assert_eq!(from_setting(Some(&json!(0.1))), UiScale::Fixed(0.5));
    }

    #[test]
    fn setting_reads_anything_else_as_auto() {
        for v in [json!("huge"), json!(true), json!(null), json!([]), json!({}), json!("")] {
            assert_eq!(from_setting(Some(&v)), UiScale::Auto, "{v}");
        }
        assert_eq!(from_setting(Some(&json!("NaN"))), UiScale::Auto);
        assert_eq!(from_setting(Some(&json!("inf"))), UiScale::Auto);
    }

    #[test]
    fn flag_is_strict() {
        assert_eq!(parse_flag("2"), Some(UiScale::Fixed(2.0)));
        assert_eq!(parse_flag("auto"), Some(UiScale::Auto));
        for v in ["9", "0", "big", "", "NaN", "0.4", "inf"] {
            assert_eq!(parse_flag(v), None, "{v:?}");
        }
    }

    #[test]
    fn flag_beats_setting_beats_auto() {
        let wall = vec2(6000.0, 1200.0);
        assert_eq!(effective(Some(UiScale::Fixed(2.0)), UiScale::Fixed(1.5), wall), (2.0, "--ui-scale"));
        assert_eq!(effective(None, UiScale::Fixed(1.5), wall), (1.5, "beamUiScale"));
        assert_eq!(effective(None, UiScale::Auto, wall), (1.75, "auto"));
        assert_eq!(effective(Some(UiScale::Auto), UiScale::Fixed(1.5), wall), (1.75, "auto"));
    }

    #[test]
    fn scaled_style_doubles_fonts_and_spacing() {
        let base = egui::Style::default();
        let st = scaled_style(&base, 2.0, 1.0);
        assert_eq!(st.text_styles[&egui::TextStyle::Body].size, base.text_styles[&egui::TextStyle::Body].size * 2.0);
        assert_eq!(st.text_styles[&egui::TextStyle::Heading].size, base.text_styles[&egui::TextStyle::Heading].size * 2.0);
        assert_eq!(st.spacing.item_spacing, base.spacing.item_spacing * 2.0);
        assert_eq!(st.spacing.button_padding, base.spacing.button_padding * 2.0);
        assert_eq!(st.spacing.slider_width, base.spacing.slider_width * 2.0);
        assert_eq!(st.spacing.scroll.bar_width, base.spacing.scroll.bar_width * 2.0);
        assert_eq!(st.interaction.interact_radius, base.interaction.interact_radius * 2.0);
        assert_eq!(st.visuals.window_corner_radius, base.visuals.window_corner_radius * 2.0);
        assert_eq!(st.visuals.widgets.inactive.corner_radius, base.visuals.widgets.inactive.corner_radius * 2.0);
        // Colours and strokes are not scaled.
        assert_eq!(st.visuals.widgets.inactive.bg_stroke, base.visuals.widgets.inactive.bg_stroke);
        assert_eq!(st.visuals.panel_fill, base.visuals.panel_fill);
    }

    #[test]
    fn scaled_style_keeps_touch_targets_44_px() {
        let base = egui::Style::default();
        for s in [0.5, 1.0, 1.5, 2.0, 3.0] {
            for ppp in [1.0, 2.0] {
                let st = scaled_style(&base, s, ppp);
                assert!(st.spacing.interact_size.x * ppp >= MIN_TARGET_PX - 1e-3, "x at {s} {ppp}");
                assert!(st.spacing.interact_size.y * ppp >= MIN_TARGET_PX - 1e-3, "y at {s} {ppp}");
            }
        }
    }

    #[test]
    fn scaled_style_text_never_below_12_px() {
        let base = egui::Style::default();
        for s in [0.5, 1.0, 1.5, 2.0, 3.0] {
            for ppp in [1.0, 2.0] {
                let st = scaled_style(&base, s, ppp);
                for (name, f) in &st.text_styles {
                    assert!(f.size * ppp >= MIN_TEXT_PX - 1e-3, "{name:?} at {s} {ppp}: {}", f.size);
                }
            }
        }
        assert!(text_pt(12.0, 0.5, 1.0) >= 12.0);
    }

    #[test]
    fn scaled_style_is_a_pure_function_of_the_base() {
        let base = egui::Style::default();
        let once = scaled_style(&base, 1.5, 1.0);
        let _ = scaled_style(&base, 2.0, 1.0);
        let again = scaled_style(&base, 1.5, 1.0);
        assert_eq!(once.spacing.item_spacing, again.spacing.item_spacing);
        assert_eq!(once.text_styles, again.text_styles);
        assert_eq!(scaled_style(&base, 1.0, 1.0).spacing.item_spacing, base.spacing.item_spacing);
    }

    #[test]
    fn applying_scales_in_turn_does_not_compound() {
        let ctx = egui::Context::default();
        let base = ctx.style_of(egui::Theme::Dark);
        let body = |ctx: &egui::Context| ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
        let base_body = base.text_styles[&egui::TextStyle::Body].size;
        let mut applied = None;
        assert!(apply_style(&ctx, &base, &mut applied, 1.75, 1.0));
        assert_eq!(body(&ctx), base_body * 1.75);
        assert!(apply_style(&ctx, &base, &mut applied, 2.0, 1.0));
        assert_eq!(body(&ctx), base_body * 2.0);
        assert!(apply_style(&ctx, &base, &mut applied, 1.75, 1.0));
        assert_eq!(body(&ctx), base_body * 1.75);
        assert!(!apply_style(&ctx, &base, &mut applied, 1.75, 1.0), "unchanged: not rebuilt");
        assert!(apply_style(&ctx, &base, &mut applied, 1.75, 2.0), "a new ppp rebuilds");
        // The light style is never touched.
        assert_eq!(ctx.style_of(egui::Theme::Light).text_styles[&egui::TextStyle::Body].size, base_body);
    }

    #[test]
    fn tile_is_the_base_when_crowded() {
        assert_eq!(tile_size(1.0, 400.0, 4, 8.0, 600.0), vec2(128.0, 72.0));
    }

    #[test]
    fn tile_grows_with_scale() {
        assert_eq!(tile_size(2.0, 400.0, 4, 16.0, 1200.0), vec2(256.0, 144.0));
    }

    #[test]
    fn tile_fills_a_wide_half_up_to_the_still_width() {
        // The wall at 1.75: 224 wide at the scale, grown to the 256 px still.
        assert_eq!(tile_size(1.75, 2950.0, 2, 14.0, 1200.0), vec2(256.0, 144.0));
        assert_eq!(tile_size(1.0, 2950.0, 2, 14.0, 1200.0), vec2(256.0, 144.0));
        assert_eq!(tile_size(2.0, 2950.0, 2, 24.0, 1200.0), vec2(256.0, 144.0));
    }

    #[test]
    fn tile_is_not_stretched_past_its_still() {
        assert_eq!(tile_size(1.5, 2950.0, 2, 14.0, 1200.0), vec2(256.0, 144.0));
        // Past the still's width only the scale itself grows it.
        assert_eq!(tile_size(3.0, 2950.0, 2, 24.0, 2400.0), vec2(384.0, 216.0));
    }

    #[test]
    fn tile_is_capped_by_screen_height() {
        // A quarter of 400 is 100 high, 177.8 wide: under the 256 still.
        let t = tile_size(1.0, 2950.0, 2, 14.0, 400.0);
        assert!((t.x - 177.778).abs() < 0.01 && (t.y - 100.0).abs() < 0.01, "{t:?}");
    }

    #[test]
    fn tile_with_no_inputs_is_the_base() {
        assert_eq!(tile_size(1.5, 2000.0, 0, 8.0, 1200.0), vec2(192.0, 108.0));
    }

    #[test]
    fn tile_is_always_16_by_9() {
        for s in [0.5, 1.0, 1.75, 3.0] {
            for n in [0, 1, 3, 8] {
                let t = tile_size(s, 1500.0, n, 10.0, 900.0);
                assert!((t.x / t.y - 16.0 / 9.0).abs() < 1e-4, "{s} {n} {t:?}");
            }
        }
    }
}
