// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Starfield Warp, from `starfield.js` (#58, #178): flying through a volume
//! of stars, each a motion-blurred streak from the vanishing point, over a
//! slowly zooming nebula, with a jump to lightspeed every minute or two.
//!
//! Replaces the painter-drawn stand-in. Two passes into the HDR post chain:
//! the nebula as one fullscreen shader (opaque, so it is also the clear),
//! then one instanced quad per star, additively. Both were ported from
//! the Electron app. What the JS did per frame -- integrate the travelled
//! distance through the burst schedule, drift the vanishing point -- is
//! here, with its constants and seeded bounds (ADR 0022). The star count
//! follows canvas area, so the wall is as dense as a window (#88).

use std::sync::Arc;

use eframe::egui::{self, Rect};
use eframe::glow::{self, HasContext};

use crate::gl_saver::{self, Lazy, MAX_DT};
use crate::screensaver::Rng;
use crate::shader_saver::{self, Bloom};
use crate::weather::{luminance_scale, point_scale};

const NEBULA: &str = include_str!("../shaders/starfield-nebula.frag");
const STAR_VERT: &str = include_str!("../shaders/starfield-star.vert");
const STAR_FRAG: &str = include_str!("../shaders/starfield-star.frag");

const Z_REST: f32 = 1.0;
const Z_NEAR: f32 = 0.035;
/// Depth a star travels between wraps; interpolated into the vertex shader
/// as a literal, which a test checks.
pub const Z_SPAN: f32 = Z_REST - Z_NEAR;

/// Stars per megapixel: ~3.1k at 1080p, ~11k on the wall, about a third on
/// screen. 5800 was a blizzard.
const STARS_PER_MEGAPIXEL: f32 = 1500.0;
const MIN_STARS: i32 = 1800;
const MAX_STARS: i32 = 64000;

const CRUISE_MIN: f32 = 0.22;
const CRUISE_MAX: f32 = 0.40;

// Bursts: acceleration should feel like a decision, deceleration like
// coasting; long enough apart to be an event, several per 10-minute slot.
const BURST_RAMP_S: f32 = 1.4;
const BURST_HOLD_S: f32 = 2.2;
const BURST_FALL_S: f32 = 9.0;
const BURST_TOTAL_S: f32 = BURST_RAMP_S + BURST_HOLD_S + BURST_FALL_S;
const BURST_PEAK_MIN: f32 = 3.2;
const BURST_PEAK_MAX: f32 = 6.5;
const BURST_GAP_MIN: f32 = 50.0;
const BURST_GAP_MAX: f32 = 135.0;
/// Enough to outlast any plausible slot, drawn up front so a replayed seed
/// replays the journey.
const BURST_COUNT: usize = 24;

/// Core radius at rest depth, px at 1080p, before `point_scale`; below ~1.5
/// a moving highlight crawls between pixels.
const CORE_PX: f32 = 1.6;

/// Nebula zoom cycles per unit of travel: it is far away, so an order of
/// magnitude slower than the stars.
const NEB_RATE: f32 = 0.012;
/// Peak nebula luminance: well under a mid-range star, most of the frame
/// true black.
const NEB_GAIN: f32 = 0.030;

/// The stars are true HDR: at 6000x1200 the 99.9th percentile of the scene
/// is ~0.9 and the peak ~13, so this picks the near field and the hot stars
/// and leaves the dust alone.
const BLOOM: Bloom = Bloom { threshold: 0.85, knee: 0.35, intensity: 0.55, radius: 1.0 };

pub(crate) struct Gpu {
    nebula: glow::Program,
    star: glow::Program,
    quads: glow::VertexArray,
}

static GPU: Lazy<Gpu> = Lazy::new("Starfield Warp");

pub(crate) unsafe fn setup(gl: &glow::Context) -> Result<Gpu, String> {
    unsafe {
        let [nebula, star] = gl_saver::all_or_none(
            [
                &|| { gl_saver::fullscreen(gl, NEBULA, "nebula") },
                &|| { shader_saver::compile(gl, STAR_VERT, STAR_FRAG) }.map_err(|e| format!("stars: {e}")),
            ],
            |p| gl.delete_program(p),
        )?;
        let quads = gl_saver::instanced_quads(gl, star).inspect_err(|_| {
            gl.delete_program(nebula);
            gl.delete_program(star);
        })?;
        Ok(Gpu { nebula, star, quads })
    }
}

pub fn failed() -> bool {
    GPU.failed()
}

pub fn warm(gl: &glow::Context) {
    GPU.warm(gl, setup);
}

/// Smootherstep on [0, 1]: C2 at both ends, so a burst has no velocity kink.
pub fn ease(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Burst {
    pub at: f32,
    pub peak: f32,
}

/// Speed multiplier from one burst at time `t`: 1 outside it, ramping to
/// `peak`, holding, and coasting back down.
pub fn burst_factor(b: Burst, t: f32) -> f32 {
    let dt = t - b.at;
    if !(0.0..=BURST_TOTAL_S).contains(&dt) {
        1.0
    } else if dt < BURST_RAMP_S {
        1.0 + (b.peak - 1.0) * ease(dt / BURST_RAMP_S)
    } else if dt < BURST_RAMP_S + BURST_HOLD_S {
        b.peak
    } else {
        1.0 + (b.peak - 1.0) * (1.0 - ease((dt - BURST_RAMP_S - BURST_HOLD_S) / BURST_FALL_S))
    }
}

/// Instances for a canvas: density per megapixel, within the floor and the
/// cost ceiling.
pub fn star_count(w: i32, h: i32, density_mul: f32) -> i32 {
    let megapixels = w.max(1) as f32 * h.max(1) as f32 / 1e6;
    ((megapixels * STARS_PER_MEGAPIXEL * density_mul).round() as i32).clamp(MIN_STARS, MAX_STARS)
}

/// The flight plan, drawn in starfield.js's order.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    pub cruise: f32,
    /// Two decorrelated slow sinusoids: the speed stays in [0.54, 1.46] of
    /// cruise, never a stall.
    pub breathe: [f32; 2],
    /// Off-centre vanishing point: most of what makes one activation on a
    /// 5:1 canvas differ from the last.
    pub centre0: [f32; 2],
    pub drift: [f32; 2],
    pub drift_phase: [f32; 2],
    pub density_mul: f32,
    /// The cool arc of the OKLab wheel, teal to magenta: orange read as rust.
    pub neb_hue: f32,
    pub neb_offset_a: [f32; 2],
    pub neb_offset_b: [f32; 2],
    pub neb_phase0: f32,
    pub seed_id: u32,
    pub bursts: Vec<Burst>,
}

impl Params {
    pub fn new(rng: &mut Rng) -> Self {
        let cruise = rng.range(CRUISE_MIN, CRUISE_MAX);
        let breathe = [rng.phase(), rng.phase()];
        let centre0 = [rng.around(0.0, 0.55), rng.around(0.0, 0.10)];
        let drift = [rng.range(0.12, 0.28), rng.range(0.03, 0.07)];
        let drift_phase = [rng.phase(), rng.phase()];
        let density_mul = rng.range(0.8, 1.25);
        let neb_hue = rng.range(0.62, 0.95);
        let neb_offset_a = [rng.range(-40.0, 40.0), rng.range(-40.0, 40.0)];
        let neb_offset_b = [rng.range(-40.0, 40.0), rng.range(-40.0, 40.0)];
        let neb_phase0 = rng.f32();
        let seed_id = (rng.next_u64() >> 32) as u32;
        let mut at = rng.range(20.0, 55.0);
        let bursts = (0..BURST_COUNT)
            .map(|_| {
                let b = Burst { at, peak: rng.range(BURST_PEAK_MIN, BURST_PEAK_MAX) };
                at += rng.range(BURST_GAP_MIN, BURST_GAP_MAX);
                b
            })
            .collect();
        Self { cruise, breathe, centre0, drift, drift_phase, density_mul, neb_hue,
            neb_offset_a, neb_offset_b, neb_phase0, seed_id, bursts }
    }
}

pub struct Starfield {
    params: Params,
    /// Accumulated, not a function of time: the speed varies, and
    /// integrating it is the only way the field stays continuous.
    travel: f32,
    burst_index: usize,
}

/// One frame's uniforms, copied into the paint callback.
#[derive(Clone, Copy)]
struct Frame {
    centre: [f32; 2],
    wrapped: f32,
    cycle: f32,
    speed: f32,
    neb_phase: f32,
    neb_hue: f32,
    neb_offset_a: [f32; 2],
    neb_offset_b: [f32; 2],
    density_mul: f32,
    seed_id: u32,
}

impl Starfield {
    pub fn new(seed: u64) -> Self {
        Self { params: Params::new(&mut Rng::new(seed)), travel: 0.0, burst_index: 0 }
    }

    /// The warp speed at `time`, advancing past finished bursts.
    pub fn speed(&mut self, time: f32) -> f32 {
        let bursts = &self.params.bursts;
        while self.burst_index < bursts.len() - 1 && time > bursts[self.burst_index].at + BURST_TOTAL_S {
            self.burst_index += 1;
        }
        let [b0, b1] = self.params.breathe;
        self.params.cruise
            * (1.0 + 0.30 * (time * 0.041 + b0).sin() + 0.16 * (time * 0.017 + b1).sin())
            * burst_factor(bursts[self.burst_index], time)
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: f32, dt: f32) {
        let speed = self.speed(time);
        self.travel += speed * dt.min(MAX_DT);
        let cycle = (self.travel / Z_SPAN).floor();
        let p = &self.params;
        let frame = Frame {
            centre: [p.centre0[0] + (time * 0.043 + p.drift_phase[0]).sin() * p.drift[0],
                     p.centre0[1] + (time * 0.037 + p.drift_phase[1]).cos() * p.drift[1]],
            wrapped: self.travel - cycle * Z_SPAN,
            cycle,
            speed,
            neb_phase: (p.neb_phase0 + self.travel * NEB_RATE).fract(),
            neb_hue: p.neb_hue,
            neb_offset_a: p.neb_offset_a,
            neb_offset_b: p.neb_offset_b,
            density_mul: p.density_mul,
            seed_id: p.seed_id,
        };
        let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
            let v = info.viewport_in_pixels();
            draw(painter.gl(), [v.left_px, v.from_bottom_px, v.width_px, v.height_px], &frame);
        });
        painter.add(egui::PaintCallback { rect, callback: Arc::new(cb) });
    }
}

fn draw(gl: &glow::Context, viewport: [i32; 4], f: &Frame) {
    shader_saver::render(gl, viewport, &BLOOM, 1.0, |gl, w, h| {
        GPU.with(gl, setup, |gpu| unsafe {
            let lum = luminance_scale(w, h);
            // Dust first, opaque: it doubles as the clear.
            let n = gpu.nebula;
            gl.use_program(Some(n));
            let u = |name: &str| gl.get_uniform_location(n, name);
            gl.uniform_2_f32(u("uResolution").as_ref(), w as f32, h as f32);
            gl.uniform_2_f32(u("uCentre").as_ref(), f.centre[0], f.centre[1]);
            gl.uniform_2_f32(u("uOffsetA").as_ref(), f.neb_offset_a[0], f.neb_offset_a[1]);
            gl.uniform_2_f32(u("uOffsetB").as_ref(), f.neb_offset_b[0], f.neb_offset_b[1]);
            gl_saver::floats(gl, n, &[("uPhase", f.neb_phase), ("uHue", f.neb_hue), ("uGain", NEB_GAIN * lum)]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            // Stars accumulate: a crowded patch is genuinely brighter, which
            // gives the bloom something real to select.
            let s = gpu.star;
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE);
            gl.use_program(Some(s));
            let u = |name: &str| gl.get_uniform_location(s, name);
            gl.uniform_2_f32(u("uCentre").as_ref(), f.centre[0], f.centre[1]);
            gl.uniform_1_u32(u("uSeedId").as_ref(), f.seed_id);
            gl_saver::floats(gl, s, &[
                ("uAspect", gl_saver::aspect(w as f32, h as f32)),
                ("uWrapped", f.wrapped), ("uCycle", f.cycle), ("uSpeed", f.speed),
                // World units: world y spans exactly 1.0 over the height.
                ("uCore", CORE_PX * point_scale(w, h, CORE_PX) / h as f32),
                ("uGain", lum),
            ]);
            gl.bind_vertex_array(Some(gpu.quads));
            gl.draw_arrays_instanced(glow::TRIANGLES, 0, 6, star_count(w, h, f.density_mul));
            gl.disable(glow::BLEND);
        })
        .is_some()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaders_are_generated_with_the_constants_this_side_uses() {
        for (name, src) in [("nebula", NEBULA), ("star.vert", STAR_VERT), ("star.frag", STAR_FRAG)] {
            gl_saver::assert_ported(name, src);
        }
        // The wrap is split between Rust (uWrapped, uCycle) and the shader.
        assert!(STAR_VERT.contains(&format!("{Z_SPAN:.4}")));
        assert!(STAR_VERT.contains("uniform uint uSeedId;"));
    }

    #[test]
    fn density_holds_across_canvas_sizes() {
        assert_eq!(star_count(1920, 1080, 1.0), 3110);
        assert_eq!(star_count(6000, 1200, 1.0), 10800);
        assert_eq!(star_count(640, 360, 1.0), MIN_STARS);
        assert_eq!(star_count(15360, 8640, 1.25), MAX_STARS);
    }

    #[test]
    fn a_burst_ramps_holds_and_coasts_back() {
        let b = Burst { at: 10.0, peak: 5.0 };
        assert_eq!(burst_factor(b, 9.0), 1.0);
        assert_eq!(burst_factor(b, 10.0), 1.0);
        assert_eq!(burst_factor(b, 10.0 + BURST_RAMP_S + 1.0), 5.0);
        assert!((burst_factor(b, 10.0 + BURST_TOTAL_S) - 1.0).abs() < 1e-6);
        assert_eq!(burst_factor(b, 10.0 + BURST_TOTAL_S + 0.1), 1.0);
        // Continuous: no jump anywhere across the burst.
        let mut prev = 1.0;
        for i in 0..=2000 {
            let f = burst_factor(b, 9.5 + i as f32 * 0.007);
            assert!((f - prev).abs() < 0.05, "jump at step {i}: {prev} -> {f}");
            prev = f;
        }
    }

    #[test]
    fn the_schedule_spaces_bursts_and_stays_in_bounds() {
        for seed in 1..500 {
            let p = Params::new(&mut Rng::new(seed));
            assert_eq!(p.bursts.len(), BURST_COUNT);
            assert!((20.0..55.0).contains(&p.bursts[0].at));
            for w in p.bursts.windows(2) {
                let gap = w[1].at - w[0].at;
                assert!((BURST_GAP_MIN..BURST_GAP_MAX).contains(&gap), "bursts overlap: {gap}");
            }
            assert!(p.bursts.iter().all(|b| (BURST_PEAK_MIN..BURST_PEAK_MAX).contains(&b.peak)));
            assert!((0.62..0.95).contains(&p.neb_hue), "cool arc only");
            assert!((CRUISE_MIN..CRUISE_MAX).contains(&p.cruise));
        }
    }

    #[test]
    fn speed_never_stalls_and_bursts_arrive() {
        let mut s = Starfield::new(42);
        let first = s.params.bursts[0];
        let (mut lo, mut hi) = (f32::MAX, 0.0f32);
        for i in 0..(600 * 10) {
            let v = s.speed(i as f32 * 0.1);
            lo = lo.min(v);
            hi = hi.max(v);
        }
        assert!(lo >= CRUISE_MIN * 0.54 - 1e-4, "{lo}");
        assert!(hi >= first.peak.min(s.params.bursts[1].peak) * CRUISE_MIN * 0.54, "{hi}");
    }

    #[test]
    fn ease_is_smootherstep() {
        assert_eq!(ease(-1.0), 0.0);
        assert_eq!(ease(0.5), 0.5);
        assert_eq!(ease(2.0), 1.0);
    }
}
