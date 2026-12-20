// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Fixed views: one capture card offered as two inputs, 5:1 and 16:10.
//!
//! Automatic cropping guesses the source's shape from its black bars, and a
//! dark presentation can look like bars (#42). For the presenter's card the
//! operator can instead switch the input to "Show as 5:1 and 16:10" in
//! Settings > Inputs (`beamFixedViews`). The pickers and the number keys then
//! offer it twice -- "Presenter 5:1", "Presenter 16:10" -- and whoever picks
//! one decides the shape: the crop is fixed, nothing is detected.
//!
//! Still one capture session per card (ADR 0008): a view belongs to a half,
//! like volume (ADR 0010), and only changes how that half crops the card's
//! picture. Pure, and unit tested.

use crate::capture::Device;
use crate::crop::Inset;
use crate::settings::Settings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// The wall's own shape: a laptop at 3840x768.
    Wide,
    /// A laptop at its usual shape.
    Laptop,
}

impl View {
    pub const ALL: [View; 2] = [View::Wide, View::Laptop];

    /// The shape, width over height.
    pub fn ratio(self) -> f64 {
        match self {
            View::Wide => 5.0,
            View::Laptop => 16.0 / 10.0,
        }
    }

    /// Added to the input's name, and the value written to settings.json.
    pub fn key(self) -> &'static str {
        match self {
            View::Wide => "5:1",
            View::Laptop => "16:10",
        }
    }

    pub fn from_key(key: &str) -> Option<View> {
        View::ALL.into_iter().find(|v| v.key() == key)
    }

    /// The centred box of this shape in a frame of `frame_w` x `frame_h`, as
    /// the cards fit a source: percent cut from each side. A view as wide as
    /// the frame or wider cuts top and bottom, a narrower one the sides.
    #[cfg(test)]
    pub fn inset(self, frame_w: f32, frame_h: f32) -> Inset {
        fit_inset(self.ratio(), frame_w, frame_h)
    }

    /// Texture coordinates of that box: min and max, 0..1.
    pub fn uv(self, frame_w: f32, frame_h: f32) -> ([f32; 2], [f32; 2]) {
        fit_uv(self.ratio(), frame_w, frame_h)
    }
}

/// Where a picture of shape `ratio` sits when fitted, shape kept and
/// centred, into a `frame_w` x `frame_h` frame -- as the cards fit a source:
/// percent of the frame cut from each side.
pub fn fit_inset(ratio: f64, frame_w: f32, frame_h: f32) -> Inset {
    let frame = f64::from(frame_w.max(1.0)) / f64::from(frame_h.max(1.0));
    let r = ratio.max(0.01);
    if r >= frame {
        let v = (1.0 - frame / r) / 2.0 * 100.0;
        Inset { top: v, right: 0.0, bottom: v, left: 0.0 }
    } else {
        let v = (1.0 - r / frame) / 2.0 * 100.0;
        Inset { top: 0.0, right: v, bottom: 0.0, left: v }
    }
}

/// `fit_inset` as texture coordinates: min and max, 0..1.
pub fn fit_uv(ratio: f64, frame_w: f32, frame_h: f32) -> ([f32; 2], [f32; 2]) {
    let i = fit_inset(ratio, frame_w, frame_h);
    (
        [(i.left / 100.0) as f32, (i.top / 100.0) as f32],
        [(1.0 - i.right / 100.0) as f32, (1.0 - i.bottom / 100.0) as f32],
    )
}

/// One entry in the pickers and the number keys: an input, and the view it
/// is shown in if it has fixed views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub view: Option<View>,
}

/// What the pickers offer and 1-4 count through, in device order: each
/// enabled input once, or twice -- 5:1, then 16:10 -- with fixed views.
pub fn choices(devices: &[Device], s: &Settings) -> Vec<Choice> {
    devices
        .iter()
        .filter(|d| s.is_enabled(&d.id))
        .flat_map(|d| {
            let views: Vec<Option<View>> = if s.fixed_views(&d.id) { View::ALL.map(Some).to_vec() } else { vec![None] };
            views.into_iter().map(|view| Choice { id: d.id.clone(), view })
        })
        .collect()
}

/// The view a half shows `id` in: an input with fixed views always has one
/// (5:1 unless one was chosen), any other input never does.
pub fn normalise(s: &Settings, id: Option<&str>, view: Option<View>) -> Option<View> {
    match id {
        Some(id) if s.fixed_views(id) => view.or(Some(View::Wide)),
        _ => None,
    }
}

/// "Presenter 5:1", or the name alone without a view.
pub fn label(name: &str, view: Option<View>) -> String {
    match view {
        Some(v) => format!("{name} {}", v.key()),
        None => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devs(ids: &[&str]) -> Vec<Device> {
        ids.iter().map(|id| Device { id: (*id).into(), label: id.to_uppercase(), index: None, test_pattern: None, mock_fault: None, mock_shape: None }).collect()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn five_to_one_in_the_cards_16_9_frame_is_the_built_in_box() {
        let i = View::Wide.inset(3840.0, 2160.0);
        assert!(close(i.top, 32.22) && close(i.bottom, 32.22), "{i:?}");
        assert_eq!((i.left, i.right), (0.0, 0.0));
    }

    #[test]
    fn sixteen_ten_in_a_16_9_frame_cuts_five_percent_each_side() {
        let i = View::Laptop.inset(3840.0, 2160.0);
        assert!(close(i.left, 5.0) && close(i.right, 5.0), "{i:?}");
        assert_eq!((i.top, i.bottom), (0.0, 0.0));
    }

    #[test]
    fn a_frame_already_in_the_views_shape_is_not_cut() {
        let i = View::Wide.inset(3840.0, 768.0);
        assert!(close(i.top, 0.0) && close(i.left, 0.0), "{i:?}");
        let ([u0, v0], [u1, v1]) = View::Laptop.uv(1920.0, 1200.0);
        assert!((u0, v0, u1, v1) == (0.0, 0.0, 1.0, 1.0));
    }

    #[test]
    fn a_reported_3840x768_source_is_cut_exactly_from_the_cards_frame() {
        let i = fit_inset(3840.0 / 768.0, 3840.0, 2160.0);
        assert!(close(i.top, 32.22) && close(i.left, 0.0), "{i:?}");
        let i = fit_inset(1920.0 / 1200.0, 3840.0, 2160.0);
        assert!(close(i.left, 5.0) && close(i.top, 0.0), "{i:?}");
        let i = fit_inset(1920.0 / 1080.0, 3840.0, 2160.0);
        assert!(close(i.left, 0.0) && close(i.top, 0.0), "16:9 fills the frame: {i:?}");
    }

    #[test]
    fn keys_round_trip() {
        for v in View::ALL {
            assert_eq!(View::from_key(v.key()), Some(v));
        }
        assert_eq!(View::from_key("21:9"), None);
    }

    #[test]
    fn an_input_with_fixed_views_is_offered_twice_in_place() {
        let mut s = Settings::default();
        s.input_mut("b").beam_fixed_views = Some(true);
        s.input_mut("c").enabled = false;
        let got: Vec<(String, Option<View>)> = choices(&devs(&["a", "b", "c", "d"]), &s).into_iter().map(|c| (c.id, c.view)).collect();
        assert_eq!(got, vec![
            ("a".into(), None),
            ("b".into(), Some(View::Wide)),
            ("b".into(), Some(View::Laptop)),
            ("d".into(), None),
        ]);
    }

    #[test]
    fn a_half_on_a_split_input_always_has_a_view_and_others_never() {
        let mut s = Settings::default();
        s.input_mut("p").beam_fixed_views = Some(true);
        assert_eq!(normalise(&s, Some("p"), None), Some(View::Wide));
        assert_eq!(normalise(&s, Some("p"), Some(View::Laptop)), Some(View::Laptop));
        assert_eq!(normalise(&s, Some("x"), Some(View::Laptop)), None, "switched off, or another input");
        assert_eq!(normalise(&s, None, Some(View::Wide)), None);
    }

    #[test]
    fn labels_carry_the_shape() {
        assert_eq!(label("Presenter", Some(View::Wide)), "Presenter 5:1");
        assert_eq!(label("Presenter", Some(View::Laptop)), "Presenter 16:10");
        assert_eq!(label("Apple TV", None), "Apple TV");
    }
}
