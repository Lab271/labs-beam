// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Voronoi, from `voronoi.js`: a shattered-slate surface of bevelled, lit
//! facets, with a fracture front sweeping the wall every minute or so.
//!
//! One fullscreen pass. The shader is the Electron one, ported
//! unchanged; the JS around it only drew seeded uniforms, which live in
//! [`Params`] with their bounds copied verbatim (ADR 0022). Chosen early in
//! Electron (#97) as the brightest, highest-contrast design in the set, which
//! is what survives the lit room (#88, ADR 0024).

use std::sync::Arc;

use eframe::egui::{self, Rect};
use eframe::glow::{self, HasContext};

use crate::gl_saver::{self, Lazy};
use crate::screensaver::Rng;
use crate::shader_saver::{self, Bloom};
use crate::weather::luminance_scale;

const FRAG: &str = include_str!("../shaders/voronoi.frag");

static GPU: Lazy<glow::Program> = Lazy::new("Voronoi");

pub(crate) unsafe fn setup(gl: &glow::Context) -> Result<glow::Program, String> {
    unsafe { gl_saver::fullscreen(gl, FRAG, "voronoi") }
}

pub fn failed() -> bool {
    GPU.failed()
}

pub fn warm(gl: &glow::Context) {
    GPU.warm(gl, setup);
}

/// The per-activation look. Each bound is voronoi.js's, comment and all
/// where the comment carries weight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    /// World units per cell. Rows across the short axis, 5 to 7.5: denser
    /// than ~8 reads as crazy paving.
    pub cell_size: f32,
    /// Non-integer, so the shard lattice never lines up with the plates.
    pub sub_div: f32,
    /// Site orbit rate, rad/s: visible movement without cells trading
    /// territory fast enough to flicker.
    pub drift: f32,
    pub hue: f32,
    /// Narrow on purpose: a wide spread looked like sugar paper.
    pub hue_spread: f32,
    /// Past ~0.13 the brighter facets clip a channel.
    pub chroma: f32,
    pub accent_mix: f32,
    /// Bevel and its height are tuned together: tilt at the steepest point
    /// is height * 1.5 / bevel.
    pub bevel: f32,
    pub bevel_height: f32,
    pub facet_tilt: f32,
    pub spec: f32,
    pub rim_gain: f32,
    pub rim_width: f32,
    /// World units per second: a full sweep of the wall in 60-105 s.
    pub front_speed: f32,
    pub front_phase: f32,
    pub light_phase: f32,
}

impl Params {
    /// Drawn in voronoi.js's order.
    pub fn new(rng: &mut Rng) -> Self {
        let rows = rng.range(5.0, 7.5);
        Self {
            cell_size: 1.0 / rows,
            sub_div: rng.range(2.6, 3.7),
            drift: rng.range(0.10, 0.24),
            hue: rng.f32(),
            hue_spread: rng.range(0.05, 0.13),
            chroma: rng.range(0.085, 0.125),
            accent_mix: rng.range(0.03, 0.09),
            bevel: rng.range(0.05, 0.09),
            bevel_height: rng.range(0.8, 1.5),
            facet_tilt: rng.range(0.22, 0.42),
            spec: rng.range(1.1, 2.3),
            rim_gain: rng.range(0.45, 0.95),
            rim_width: rng.range(0.010, 0.020),
            front_speed: rng.range(0.055, 0.10),
            front_phase: rng.range(0.0, 6.0),
            light_phase: rng.f32(),
        }
    }
}

/// Bloom on the speculars and the fracture front, the only terms past 1.0;
/// the cell bodies stay under it.
pub fn bloom(lum: f32) -> Bloom {
    Bloom { threshold: 0.90 * lum, knee: 0.35, intensity: 0.35, radius: 0.9 }
}

pub struct Voronoi {
    params: Params,
}

impl Voronoi {
    pub fn new(seed: u64) -> Self {
        Self { params: Params::new(&mut Rng::new(seed)) }
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: f32) {
        let p = self.params;
        let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
            let v = info.viewport_in_pixels();
            draw(painter.gl(), [v.left_px, v.from_bottom_px, v.width_px, v.height_px], &p, time);
        });
        painter.add(egui::PaintCallback { rect, callback: Arc::new(cb) });
    }
}

fn draw(gl: &glow::Context, viewport: [i32; 4], p: &Params, time: f32) {
    let lum = luminance_scale(viewport[2], viewport[3]);
    shader_saver::render(gl, viewport, &bloom(lum), 1.0, |gl, w, h| {
        GPU.with(gl, setup, |&mut prog| unsafe {
            gl.use_program(Some(prog));
            gl.uniform_3_f32(gl.get_uniform_location(prog, "iResolution").as_ref(), w as f32, h as f32, 1.0);
            gl_saver::floats(gl, prog, &[
                ("iTime", time),
                ("uCellSize", p.cell_size), ("uSubDiv", p.sub_div), ("uDrift", p.drift),
                ("uHue", p.hue), ("uHueSpread", p.hue_spread), ("uChroma", p.chroma),
                ("uAccentMix", p.accent_mix), ("uBevel", p.bevel), ("uBevelHeight", p.bevel_height),
                ("uFacetTilt", p.facet_tilt), ("uSpec", p.spec), ("uRimGain", p.rim_gain),
                ("uRimWidth", p.rim_width), ("uFrontSpeed", p.front_speed), ("uFrontPhase", p.front_phase),
                ("uLightPhase", p.light_phase), ("uLum", lum),
            ]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        })
        .is_some()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_seed_stays_inside_the_curated_bounds() {
        for seed in 1..2000 {
            let p = Params::new(&mut Rng::new(seed));
            assert!((1.0 / 7.5..=1.0 / 5.0).contains(&p.cell_size), "{p:?}");
            assert!((2.6..3.7).contains(&p.sub_div) && p.sub_div.fract() != 0.0);
            assert!((0.10..0.24).contains(&p.drift));
            assert!((0.0..1.0).contains(&p.hue));
            assert!((0.05..0.13).contains(&p.hue_spread));
            assert!((0.085..0.125).contains(&p.chroma), "past ~0.13 a channel clips");
            assert!((0.05..0.09).contains(&p.bevel) && (0.8..1.5).contains(&p.bevel_height));
            assert!((0.010..0.020).contains(&p.rim_width));
            // A full sweep of the 5-unit wall in roughly 50 to 91 s.
            assert!((0.055..0.10).contains(&p.front_speed));
        }
    }

    #[test]
    fn seeds_change_the_look_and_replay_it() {
        assert_eq!(Params::new(&mut Rng::new(7)), Params::new(&mut Rng::new(7)));
        assert_ne!(Params::new(&mut Rng::new(7)), Params::new(&mut Rng::new(8)));
    }

    #[test]
    fn bloom_tracks_the_room_boost() {
        assert_eq!(bloom(luminance_scale(1920, 1080)).threshold, 0.90);
        assert!((bloom(luminance_scale(6000, 1200)).threshold - 1.44).abs() < 1e-6);
    }

    #[test]
    fn the_shader_is_generated_and_declares_every_uniform_drawn() {
        gl_saver::assert_ported("voronoi.frag", FRAG);
        for u in ["uCellSize", "uSubDiv", "uFrontSpeed", "uLightPhase", "uLum", "iResolution", "iTime"] {
            assert!(FRAG.contains(&format!("uniform float {u};")) || FRAG.contains(&format!("uniform vec3 {u};"))
                || FRAG.contains(&format!("uniform float {u} ")), "{u}");
        }
    }
}
