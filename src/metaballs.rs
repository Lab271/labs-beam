// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Metaballs, from `metaballs.js` (#99, #175): a lit, refracting fluid --
//! a lava lamp across the wall rather than shaded discs.
//!
//! One fullscreen pass, ported from the Electron app, solves the blobs as a 3D
//! implicit surface. The blobs themselves are a small CPU simulation (pair
//! forces, drifting anchors, breathing radii), ported here from the JS line
//! for line with its constants and bounds, and uploaded as a uniform array
//! each frame. Count and radius come from world area, so the 5:1 wall gets
//! five times the blobs of a square, not five times wider ones (ADR 0026).

use std::f32::consts::TAU;
use std::sync::Arc;

use eframe::egui::{self, Rect};
use eframe::glow::{self, HasContext};

use crate::gl_saver::{self, Lazy, MAX_DT};
use crate::screensaver::Rng;
use crate::shader_saver::{self, Bloom};
use crate::weather::luminance_scale;

const FRAG: &str = include_str!("../shaders/metaballs.frag");

/// The shader's uniform array size (metaballs.js `MAX_BLOBS`); a test holds
/// the two together.
pub const MAX_BLOBS: usize = 24;
/// Isosurface level: an isolated blob shows at r / sqrt(ISO).
const ISO: f32 = 0.6;

// Pair forces, in world units and seconds. REST_RATIO sits above 1 so a
// resting pair's surfaces touch and draw a neck; CUTOFF bounds attraction so
// distant blobs do not all collapse to the centre of mass.
const SPRING: f32 = 1.15;
const DAMP: f32 = 1.05;
const ATTRACT: f32 = 0.34;
const REPEL: f32 = 2.4;
const REST_RATIO: f32 = 1.15;
const CUTOFF: f32 = 2.0;

static GPU: Lazy<glow::Program> = Lazy::new("Metaballs");

pub(crate) unsafe fn setup(gl: &glow::Context) -> Result<glow::Program, String> {
    unsafe { gl_saver::fullscreen(gl, FRAG, "metaballs") }
}

pub fn failed() -> bool {
    GPU.failed()
}

pub fn warm(gl: &glow::Context) {
    GPU.warm(gl, setup);
}

/// The per-activation look, drawn in metaballs.js's order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    /// Blobs per unit of world area.
    pub blob_density: f32,
    /// Fraction of the world the fluid covers: above ~0.22 the wall fuses
    /// into one sheet, below ~0.10 the blobs never meet.
    pub coverage: f32,
    /// Radius variation; at 0.55 the largest swallowed the frame.
    pub size_spread: f32,
    pub hue_base: f32,
    /// 36-61 degrees of hue: an arc, never a spectrum.
    pub hue_spread: f32,
    pub density: f32,
    /// Low, or the fluid reads as rubber rather than liquid.
    pub scatter: f32,
    pub refract: f32,
    /// Above ~0.35 the surface reads as noise on a blob.
    pub ripple: f32,
    pub lamp_fx: f32,
    pub lamp_fy: f32,
    pub lamp_px: f32,
    pub lamp_py: f32,
    pub lamp_gain: f32,
    pub caustic: f32,
}

impl Params {
    pub fn new(rng: &mut Rng) -> Self {
        Self {
            blob_density: rng.range(3.2, 4.2),
            coverage: rng.range(0.12, 0.19),
            size_spread: rng.range(0.22, 0.42),
            hue_base: rng.f32(),
            hue_spread: rng.range(0.10, 0.17),
            density: rng.range(5.0, 7.5),
            scatter: rng.range(0.22, 0.40),
            refract: rng.range(2.4, 4.0),
            ripple: rng.range(0.14, 0.30),
            lamp_fx: rng.range(0.006, 0.014),
            lamp_fy: rng.range(0.009, 0.019),
            lamp_px: rng.phase(),
            lamp_py: rng.phase(),
            lamp_gain: rng.range(0.75, 1.25),
            caustic: rng.range(0.05, 0.11),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blob {
    pub x: f32,
    pub y: f32,
    vx: f32,
    vy: f32,
    pub r: f32,
    r_base: f32,
    mass: f32,
    home_x: f32,
    home_y: f32,
    amp_x: f32,
    amp_y: f32,
    freq_x: f32,
    freq_y: f32,
    phase_x: f32,
    phase_y: f32,
    breath_amp: f32,
    breath_freq: f32,
    breath_phase: f32,
    pub hue: f32,
}

/// metaballs.js `seedBlobs`: count from world area, then the radius from
/// the coverage and that count, so the two cannot drift apart. Homes are
/// stratified in x and alternate high and low, so the wall is populated end
/// to end without fusing into one horizontal snake.
pub fn seed_blobs(p: &Params, aspect: f32, rng: &mut Rng) -> Vec<Blob> {
    let area = aspect;
    let half_w = 0.5 * aspect;
    let count = ((area * p.blob_density).round() as usize).clamp(7, MAX_BLOBS);
    let r_visible = (p.coverage * area / (std::f32::consts::PI * count as f32)).sqrt();
    let r_field = r_visible * ISO.sqrt();
    (0..count)
        .map(|i| {
            let lane = ((i as f32 + 0.5) / count as f32 - 0.5) * 2.0 * half_w * 0.88;
            let home_x = lane + rng.around(0.0, half_w / count as f32);
            let band = if i % 2 == 0 { 1.0 } else { -1.0 } * rng.range(0.12, 0.27);
            let home_y = band + rng.around(0.0, 0.06);
            let r = r_field * (1.0 + rng.around(0.0, p.size_spread));
            Blob {
                x: home_x, y: home_y, vx: 0.0, vy: 0.0,
                r, r_base: r,
                mass: (r * r) / (r_field * r_field),
                home_x, home_y,
                amp_x: rng.range(0.18, 0.55), amp_y: rng.range(0.10, 0.24),
                freq_x: rng.range(0.011, 0.040), freq_y: rng.range(0.013, 0.045),
                phase_x: rng.phase(), phase_y: rng.phase(),
                breath_amp: rng.range(0.10, 0.24),
                breath_freq: rng.range(0.020, 0.055),
                breath_phase: rng.phase(),
                hue: rng.f32(),
            }
        })
        .collect()
}

/// metaballs.js `step`: anchors, then pair forces, then damping and soft
/// walls, by `dt` seconds of wall clock.
pub fn step(blobs: &mut [Blob], aspect: f32, time: f32, dt: f32) {
    let half_w = 0.5 * aspect;
    for b in blobs.iter_mut() {
        b.r = b.r_base * (1.0 + b.breath_amp * (TAU * b.breath_freq * time + b.breath_phase).sin());
        let ax = b.home_x + b.amp_x * (TAU * b.freq_x * time + b.phase_x).sin();
        let ay = b.home_y + b.amp_y * (TAU * b.freq_y * time + b.phase_y).cos();
        b.vx += SPRING * (ax - b.x) * dt;
        b.vy += SPRING * (ay - b.y) * dt;
    }
    for i in 0..blobs.len() {
        let (head, tail) = blobs.split_at_mut(i + 1);
        let a = &mut head[i];
        for c in tail.iter_mut() {
            let (dx, dy) = (c.x - a.x, c.y - a.y);
            let d = (dx * dx + dy * dy).sqrt() + 1e-5;
            let x = d / ((a.r + c.r) * REST_RATIO);
            let f = if x < 1.0 {
                // Linear repulsion, bounded at contact.
                -REPEL * (1.0 - x)
            } else if x < CUTOFF {
                // Zero at the rest length and at the cutoff.
                let s = (x - 1.0) / (CUTOFF - 1.0);
                ATTRACT * 4.0 * s * (1.0 - s)
            } else {
                0.0
            };
            // Mass-weighted: a large blob draws a small one in.
            let (ux, uy) = (dx / d * f * dt, dy / d * f * dt);
            a.vx += ux * c.mass;
            a.vy += uy * c.mass;
            c.vx -= ux * a.mass;
            c.vy -= uy * a.mass;
        }
    }
    let decay = (-DAMP * dt).exp();
    for b in blobs.iter_mut() {
        b.vx *= decay;
        b.vy *= decay;
        b.x += b.vx * dt;
        b.y += b.vy * dt;
        // Soft walls: a blob may touch the edge, not sit half outside it.
        let (lx, ly) = (half_w - b.r * 0.8, 0.5 - b.r * 0.8);
        if b.x < -lx { b.x = -lx; b.vx = b.vx.abs() * 0.4; }
        if b.x > lx { b.x = lx; b.vx = -b.vx.abs() * 0.4; }
        if b.y < -ly { b.y = -ly; b.vy = b.vy.abs() * 0.4; }
        if b.y > ly { b.y = ly; b.vy = -b.vy.abs() * 0.4; }
    }
}

/// Bloom above the fluid body and the lamp halo, below the speculars and
/// the lamp core; restrained, because the blobs need a hard edge.
pub fn bloom(lum: f32) -> Bloom {
    Bloom { threshold: 1.15 * lum, knee: 0.4, intensity: 0.35, radius: 0.8 }
}

pub struct Metaballs {
    params: Params,
    rng: Rng,
    aspect: f32,
    blobs: Vec<Blob>,
}

/// One frame's uniforms, copied into the paint callback.
#[derive(Clone, Copy)]
struct Frame {
    time: f32,
    blobs: [[f32; 4]; MAX_BLOBS],
    count: i32,
    lamp: [f32; 2],
    lamp_r: f32,
    p: Params,
}

impl Metaballs {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let params = Params::new(&mut rng);
        Self { params, rng, aspect: 0.0, blobs: Vec::new() }
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: f32, dt: f32) {
        // Re-seed on a material aspect change (a resized window), not on a
        // one-pixel one: count and radius follow the area on screen.
        let a = gl_saver::aspect(rect.width(), rect.height());
        if self.aspect <= 0.0 || (a - self.aspect).abs() / self.aspect > 0.08 {
            self.aspect = a;
            self.blobs = seed_blobs(&self.params, a, &mut self.rng);
        }
        step(&mut self.blobs, self.aspect, time, dt.min(MAX_DT));

        let mut blobs = [[0.0; 4]; MAX_BLOBS];
        for (slot, b) in blobs.iter_mut().zip(&self.blobs) {
            *slot = [b.x, b.y, b.r * b.r, b.hue];
        }
        let p = self.params;
        let half_w = 0.5 * self.aspect;
        let frame = Frame {
            time,
            blobs,
            count: self.blobs.len() as i32,
            // A full traverse in 70-170 s: a change in composition, not a
            // moving object.
            lamp: [(TAU * p.lamp_fx * time + p.lamp_px).sin() * half_w * 0.78,
                   (TAU * p.lamp_fy * time + p.lamp_py).cos() * 0.30],
            // A fifth of the width: a pool the fluid sits in front of, with
            // both ends of the wall left dark.
            lamp_r: 0.21 * self.aspect,
            p,
        };
        let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
            let v = info.viewport_in_pixels();
            draw(painter.gl(), [v.left_px, v.from_bottom_px, v.width_px, v.height_px], &frame);
        });
        painter.add(egui::PaintCallback { rect, callback: Arc::new(cb) });
    }
}

fn draw(gl: &glow::Context, viewport: [i32; 4], f: &Frame) {
    let lum = luminance_scale(viewport[2], viewport[3]);
    shader_saver::render(gl, viewport, &bloom(lum), 1.0, |gl, w, h| {
        GPU.with(gl, setup, |&mut prog| unsafe {
            gl.use_program(Some(prog));
            let u = |name: &str| gl.get_uniform_location(prog, name);
            gl.uniform_3_f32(u("iResolution").as_ref(), w as f32, h as f32, 1.0);
            gl.uniform_4_f32_slice(u("uBlobs").as_ref(), f.blobs.as_flattened());
            gl.uniform_1_i32(u("uCount").as_ref(), f.count);
            gl.uniform_2_f32(u("uLamp").as_ref(), f.lamp[0], f.lamp[1]);
            let p = &f.p;
            gl_saver::floats(gl, prog, &[
                ("iTime", f.time),
                ("uHueBase", p.hue_base), ("uHueSpread", p.hue_spread), ("uDensity", p.density),
                ("uScatter", p.scatter), ("uRefract", p.refract), ("uRipple", p.ripple),
                ("uLampR", f.lamp_r), ("uLampGain", p.lamp_gain), ("uCaustic", p.caustic), ("uLum", lum),
            ]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        })
        .is_some()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: f32 = 5.0;

    fn run(seed: u64, aspect: f32, seconds: f32) -> Vec<Blob> {
        let mut rng = Rng::new(seed);
        let p = Params::new(&mut rng);
        let mut blobs = seed_blobs(&p, aspect, &mut rng);
        let dt = 1.0 / 60.0;
        for i in 0..(seconds / dt) as usize {
            step(&mut blobs, aspect, i as f32 * dt, dt);
        }
        blobs
    }

    #[test]
    fn the_shader_array_matches_max_blobs() {
        gl_saver::assert_ported("metaballs.frag", FRAG);
        assert!(FRAG.contains(&format!("uniform vec4 uBlobs[{MAX_BLOBS}];")));
    }

    #[test]
    fn count_follows_world_area_within_the_array() {
        for seed in 1..300 {
            let mut rng = Rng::new(seed);
            let p = Params::new(&mut rng);
            let wall = seed_blobs(&p, WALL, &mut rng).len();
            let window = seed_blobs(&p, 16.0 / 9.0, &mut rng).len();
            assert!((7..=MAX_BLOBS).contains(&window) && (7..=MAX_BLOBS).contains(&wall));
            assert!(wall > window * 2, "the wall gets more blobs, not wider ones: {wall} vs {window}");
        }
    }

    #[test]
    fn the_wall_is_populated_end_to_end() {
        let mut rng = Rng::new(3);
        let p = Params::new(&mut rng);
        let blobs = seed_blobs(&p, WALL, &mut rng);
        let xs: Vec<f32> = blobs.iter().map(|b| b.x).collect();
        let (lo, hi) = xs.iter().fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
        assert!(lo < -1.8 && hi > 1.8, "{lo}..{hi}");
        // Alternating bands: some above the middle, some below.
        assert!(blobs.iter().any(|b| b.y > 0.0) && blobs.iter().any(|b| b.y < 0.0));
    }

    #[test]
    fn ten_minutes_stays_finite_and_on_the_wall() {
        for seed in [1, 2, 99] {
            for b in run(seed, WALL, 600.0) {
                assert!(b.x.is_finite() && b.y.is_finite(), "seed {seed}");
                assert!(b.x.abs() <= 2.5 && b.y.abs() <= 0.5, "seed {seed}: {b:?}");
            }
        }
    }

    #[test]
    fn coverage_and_spread_stay_in_their_bands() {
        for seed in 1..2000 {
            let p = Params::new(&mut Rng::new(seed));
            assert!((0.12..0.19).contains(&p.coverage), "above ~0.22 the wall fuses into one sheet");
            assert!((0.22..0.42).contains(&p.size_spread));
            assert!((0.10..0.17).contains(&p.hue_spread));
            assert!((0.14..0.30).contains(&p.ripple));
        }
    }
}
