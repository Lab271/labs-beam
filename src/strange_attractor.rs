// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Strange Attractor, from `strange-attractor.js` (#10): a Clifford attractor
//! plotted from ~65k to ~147k points that iterate the map on the GPU every
//! frame and are drawn additively over a slowly fading buffer, so the
//! filaments build up. The four parameters drift on slow sinusoids around a
//! curated family centre, so the shape keeps morphing.
//!
//! Four passes, all ported from the Electron app:
//!
//! 1. SIM -- one iteration of the map per point, a ping-pong of RGBA32F
//!    textures (`gl_saver::PingPong`), NEAREST.
//! 2. FADE -- a black quad at `fade_alpha(dt, 0.283)`, so a trail halves in
//!    0.283 s of wall clock at any frame rate (#113).
//! 3. DRAW -- one `GL_POINTS` vertex per particle, additive, with a round
//!    soft sprite. `gl_PointSize` is only honoured in a core profile with
//!    `PROGRAM_POINT_SIZE` on, so it is on for this draw and off after.
//! 4. The post chain: bloom, ACES and dither (`shader_saver::render`).
//!
//! The accumulation buffer is this saver's own RGBA32F target, not the post
//! chain's scene target: that one is shared with every saver and reallocated
//! on a resize, and the trails must survive both. The chain's scene is a copy
//! of it ([`COPY_FRAG`]). Values above 1.0 are kept, since a dense core is
//! what the bloom selects (ADR 0025), up to [`ACCUM_CEILING`] only.
//!
//! Why 32F and a copy pass rather than a half-float target and a blit: when
//! the attractor collapses onto a fixed point or a short cycle, every point
//! lands on one sprite and the accumulated value runs to 1e5 and beyond, past
//! the half-float maximum of 65504. That pixel becomes +inf, the fade keeps it
//! inf, and the bright pass and ACES turn it into NaN: a black blob and NaN
//! bloom until the saver rotates. Electron has the same overflow. The RGBA16F
//! scene target cannot hold such a value either, so the copy clamps to the
//! ceiling on the way in.
//!
//! Every constant and every random draw is the JS one, in the JS order
//! (ADR 0022).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Rect};
use eframe::glow::{self, HasContext};

use crate::filelog::log_error;
use crate::gl_saver::{self, Lazy, PingPong, Target, particle_side, sampler};
use crate::screensaver::Rng;
use crate::shader_saver::{self, Bloom};
use crate::weather::{luminance_scale, point_scale};

const SIM_FRAG: &str = include_str!("../shaders/strange-attractor-sim.frag");
const DRAW_VERT: &str = include_str!("../shaders/strange-attractor-draw.vert");
const DRAW_FRAG: &str = include_str!("../shaders/strange-attractor-draw.frag");
const FADE_FRAG: &str = include_str!("../shaders/strange-attractor-fade.frag");

/// 65,536 points at 1080p.
pub const SIDE: i32 = 256;
/// Scales up with canvas area; capped to bound the worst-case GPU cost.
pub const MAX_SIDE: i32 = 384;

/// The largest value the copy into the scene may carry: under the half-float
/// maximum (65504) the scene target is made of, far above anything the bloom
/// or ACES distinguishes.
pub const ACCUM_CEILING: f32 = 60000.0;

/// Accumulation to scene: the only clamp on the HDR path, and only at the
/// ceiling. A blit would convert 32F to 16F and overflow to inf instead.
const COPY_FRAG: &str = "#version 330 core
uniform sampler2D uAccum;
uniform vec2 uResolution;
uniform float uCeiling;
out vec4 fragColor;
void main() {
  fragColor = vec4(min(texture(uAccum, gl_FragCoord.xy / uResolution).rgb, vec3(uCeiling)), 1.0);
}";

/// Time for a trail to halve in brightness (the old 0.04 alpha at 60 Hz).
const TRAIL_HALF_LIFE_S: f32 = 0.283;
/// The soft round sprite deposits ~39% of the energy of the hard square it
/// replaced, so the bloom threshold scales by it.
const SOFT_SPRITE_ENERGY: f32 = 0.4;

/// Parameter regions that give a well-formed Clifford attractor, picked from
/// a sweep: `[a, b, c, d]`.
pub const FAMILIES: [[f32; 4]; 7] = [
    [-1.40, 1.60, 1.00, 0.70],
    [-1.70, 1.80, 1.90, 0.40],
    [-1.80, -2.00, -0.50, -0.90],
    [1.60, -0.60, -1.20, 1.60],
    [-1.10, 1.90, 1.50, 0.60],
    [1.50, -1.80, 1.60, 0.90],
    [-1.35, -1.75, 1.20, -1.10],
];

/// The post chain's bloom: only the densest cores glow. The threshold is
/// scaled by the luminance lift, because `uLum` already multiplies what is
/// drawn, so the same structure blooms on the wall as on a desk.
pub fn bloom(lum: f32) -> Bloom {
    Bloom { threshold: 2.0 * SOFT_SPRITE_ENERGY * lum, knee: 0.6, intensity: 0.22, radius: 0.8 }
}

/// One parameter's drift: `centre + amp * sin(t * rate + phase)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drift {
    pub amp: f32,
    pub rate: f32,
    pub phase: f32,
}

/// The per-activation look, drawn in strange-attractor.js' order.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    pub family: [f32; 4],
    /// The palette phase, `uPhase`.
    pub palette: [f32; 3],
    pub drift: [Drift; 4],
}

impl Params {
    pub fn new(rng: &mut Rng) -> Self {
        let family = rng.pick(&FAMILIES);
        let palette = [rng.f32(), rng.f32() + 0.33, rng.f32() + 0.67];
        let drift = std::array::from_fn(|_| Drift { amp: rng.range(0.18, 0.42), rate: rng.range(0.025, 0.075), phase: rng.phase() });
        Self { family, palette, drift }
    }

    /// `[a, b, c, d]` at `time` seconds into the activation.
    pub fn at(&self, time: f32) -> [f32; 4] {
        std::array::from_fn(|i| {
            let d = self.drift[i];
            self.family[i] + d.amp * (time * d.rate + d.phase).sin()
        })
    }
}

/// The map the SIM shader iterates, for `k = [a, b, c, d]`: a CPU mirror, so
/// the test can check what the GPU will plot stays in frame.
#[cfg(test)]
pub fn clifford(p: [f32; 2], k: [f32; 4]) -> [f32; 2] {
    let [a, b, c, d] = k;
    [(a * p[1]).sin() + c * (a * p[0]).cos(), (b * p[0]).sin() + d * (b * p[1]).cos()]
}

/// The starting state, `side`^2 points as RGBA32F: x, y in [-2, 2), z 0, w 1.
pub fn seed_points(rng: &mut Rng, side: i32) -> Vec<f32> {
    let n = (side * side) as usize;
    let mut data = vec![0.0f32; n * 4];
    for px in data.as_chunks_mut::<4>().0.iter_mut() {
        px[0] = rng.range(-2.0, 2.0);
        px[1] = rng.range(-2.0, 2.0);
        px[3] = 1.0;
    }
    data
}

// ------------------------------------------------------------------ GPU side

pub(crate) struct Programs {
    sim: glow::Program,
    fade: glow::Program,
    draw: glow::Program,
    copy: glow::Program,
    /// Attribute-less: the fullscreen triangle and the points both come from
    /// `gl_VertexID`. Our own, because the post chain binds its own.
    vao: glow::VertexArray,
}

static GPU: Lazy<Programs> = Lazy::new("Strange Attractor");

pub(crate) unsafe fn setup(gl: &glow::Context) -> Result<Programs, String> {
    unsafe {
        let [sim, fade, draw, copy] = gl_saver::all_or_none(
            [
                &|| gl_saver::fullscreen(gl, SIM_FRAG, "sim"),
                &|| gl_saver::fullscreen(gl, FADE_FRAG, "fade"),
                &|| shader_saver::compile(gl, DRAW_VERT, DRAW_FRAG).map_err(|e| format!("draw: {e}")),
                &|| gl_saver::fullscreen(gl, COPY_FRAG, "copy"),
            ],
            |p| gl.delete_program(p),
        )?;
        let vao = gl.create_vertex_array().inspect_err(|_| {
            for p in [sim, fade, draw, copy] {
                gl.delete_program(p);
            }
        })?;
        Ok(Programs { sim, fade, draw, copy, vao })
    }
}

pub fn failed() -> bool {
    GPU.failed()
}

pub fn warm(gl: &glow::Context) {
    GPU.warm(gl, setup);
}

/// The accumulation buffer: RGBA32F, cleared to opaque black.
unsafe fn accum_target(gl: &glow::Context, w: i32, h: i32) -> Result<Target, String> {
    unsafe {
        let t = gl_saver::float_target(gl, w, h, None)?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(t.fbo));
        gl.disable(glow::SCISSOR_TEST);
        gl.clear_color(0.0, 0.0, 0.0, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        Ok(t)
    }
}

/// The running activation's textures, tagged with what they were built for.
struct Sim {
    owner: u64,
    side: i32,
    size: (i32, i32),
    points: PingPong,
    accum: Target,
}

impl Sim {
    unsafe fn free(&self, gl: &glow::Context) {
        unsafe {
            self.points.free(gl);
            gl_saver::free(gl, self.accum);
        }
    }
}

static SIM: Mutex<Option<Sim>> = Mutex::new(None);
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
/// The owner of the activation that has just ended, 0 for none: `Drop` cannot
/// reach GL, so it leaves a note and [`reclaim`] frees on the render thread.
static ENDED: AtomicU64 = AtomicU64::new(0);

/// Free the buffers of an activation that has ended, so the ~115 MB the wall
/// holds is not kept while another saver runs. Called once a frame from where
/// the app has the GL context; one atomic load when there is nothing to do.
pub fn reclaim(gl: &glow::Context) {
    let owner = ENDED.swap(0, Ordering::Relaxed);
    if owner == 0 {
        return;
    }
    let mut slot = SIM.lock().unwrap();
    if slot.as_ref().is_some_and(|s| s.owner == owner)
        && let Some(old) = slot.take()
    {
        unsafe { old.free(gl) };
    }
}

impl Drop for StrangeAttractor {
    fn drop(&mut self) {
        ENDED.store(self.owner, Ordering::Relaxed);
    }
}

// ----------------------------------------------------------------- the saver

pub struct StrangeAttractor {
    params: Arc<Params>,
    rng: Rng,
    owner: u64,
    side: i32,
    /// The starting points for `side`, drawn when the side is first known
    /// and again if it changes.
    seed: Arc<Vec<f32>>,
    /// Wall-clock time of the first frame: the drift's `t` starts at 0 as in
    /// Electron, whatever the app's own clock says.
    t0: Option<f32>,
}

/// One frame, copied into the paint callback.
#[derive(Clone)]
struct Frame {
    params: Arc<Params>,
    owner: u64,
    side: i32,
    seed: Arc<Vec<f32>>,
    time: f32,
    dt: f32,
}

impl StrangeAttractor {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let params = Params::new(&mut rng);
        Self {
            params: Arc::new(params),
            rng,
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            side: 0,
            seed: Arc::new(Vec::new()),
            t0: None,
        }
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: f32, dt: f32) {
        let px = rect.size() * painter.ctx().pixels_per_point();
        let side = particle_side(px.x.round() as i32, px.y.round() as i32, SIDE, MAX_SIDE);
        if side != self.side {
            self.side = side;
            self.seed = Arc::new(seed_points(&mut self.rng, side));
        }
        let t0 = *self.t0.get_or_insert(time);
        let frame = Frame {
            params: self.params.clone(),
            owner: self.owner,
            side,
            seed: self.seed.clone(),
            time: time - t0,
            dt: dt.clamp(0.0, gl_saver::MAX_DT),
        };
        let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
            let v = info.viewport_in_pixels();
            draw(painter.gl(), [v.left_px, v.from_bottom_px, v.width_px, v.height_px], &frame);
        });
        painter.add(egui::PaintCallback { rect, callback: Arc::new(cb) });
    }
}

fn draw(gl: &glow::Context, viewport: [i32; 4], f: &Frame) {
    let [_, _, w, h] = viewport;
    if w <= 0 || h <= 0 {
        return;
    }
    let ready = GPU.with(gl, setup, |progs| unsafe { accumulate(gl, progs, f, w, h) }).unwrap_or(false);
    if !ready {
        return;
    }
    let Some(copy) = GPU.with(gl, setup, |progs| progs.copy) else { return };
    // Only the render thread touches the slot, and the copy needs it held.
    shader_saver::render(gl, viewport, &bloom(luminance_scale(w, h)), 1.0, |gl, w, h| {
        let sim = SIM.lock().unwrap();
        let Some(sim) = sim.as_ref() else { return false };
        unsafe {
            // The scene target is bound; the chain has its triangle's VAO up.
            gl.use_program(Some(copy));
            sampler(gl, 0, sim.accum.tex, glow::NEAREST, false);
            let u = |name: &str| gl.get_uniform_location(copy, name);
            gl.uniform_1_i32(u("uAccum").as_ref(), 0);
            gl.uniform_2_f32(u("uResolution").as_ref(), w as f32, h as f32);
            gl.uniform_1_f32(u("uCeiling").as_ref(), ACCUM_CEILING);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.active_texture(glow::TEXTURE0);
        }
        true
    });
}

/// Steps the points, fades the accumulation and draws the points into it.
/// False when the saver could not be set up.
unsafe fn accumulate(gl: &glow::Context, progs: &Programs, f: &Frame, w: i32, h: i32) -> bool {
    unsafe {
        let mut slot = SIM.lock().unwrap();
        let stale = slot.as_ref().is_none_or(|s| s.owner != f.owner || s.side != f.side || s.size != (w, h));
        if stale {
            if let Some(old) = slot.take() {
                old.free(gl);
            }
            let built = PingPong::new(gl, f.side, f.side, &f.seed).and_then(|points| match accum_target(gl, w, h) {
                Ok(accum) => Ok(Sim { owner: f.owner, side: f.side, size: (w, h), points, accum }),
                Err(e) => {
                    points.free(gl);
                    Err(e)
                }
            });
            match built {
                Ok(sim) => *slot = Some(sim),
                Err(e) => {
                    log_error!("[Screensaver] Strange Attractor: {e}");
                    return false;
                }
            }
        }
        let sim = slot.as_mut().unwrap();

        // egui leaves the scissor test on; none of these targets are its.
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::FRAMEBUFFER_SRGB);
        gl.bind_vertex_array(Some(progs.vao));

        // Advance the points.
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(sim.points.write().fbo));
        gl.viewport(0, 0, f.side, f.side);
        let prog = progs.sim;
        gl.use_program(Some(prog));
        sampler(gl, 0, sim.points.read().tex, glow::NEAREST, false);
        let u = |p: glow::Program, name: &str| gl.get_uniform_location(p, name);
        gl.uniform_1_i32(u(prog, "uState").as_ref(), 0);
        gl.uniform_2_f32(u(prog, "uTexel").as_ref(), 1.0 / f.side as f32, 1.0 / f.side as f32);
        let [a, b, c, d] = f.params.at(f.time);
        gl.uniform_4_f32(u(prog, "uParams").as_ref(), a, b, c, d);
        gl.draw_arrays(glow::TRIANGLES, 0, 3);
        sim.points.swap();

        // Fade what is there, then add the points.
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(sim.accum.fbo));
        gl.viewport(0, 0, w, h);
        gl.enable(glow::BLEND);
        gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
        gl.use_program(Some(progs.fade));
        gl_saver::floats(gl, progs.fade, &[("uFadeAlpha", gl_saver::fade_alpha(f.dt, TRAIL_HALF_LIFE_S))]);
        gl.draw_arrays(glow::TRIANGLES, 0, 3);

        gl.blend_func(glow::SRC_ALPHA, glow::ONE);
        let prog = progs.draw;
        gl.use_program(Some(prog));
        sampler(gl, 0, sim.points.read().tex, glow::NEAREST, false);
        gl.uniform_1_i32(u(prog, "uState").as_ref(), 0);
        let [pa, pb, pc] = f.params.palette;
        gl.uniform_3_f32(u(prog, "uPhase").as_ref(), pa, pb, pc);
        gl_saver::floats(gl, prog, &[
            ("uSide", f.side as f32),
            ("uTime", f.time),
            ("uScale", point_scale(w, h, 1.0)),
            ("uAspect", gl_saver::aspect(w as f32, h as f32)),
            ("uLum", luminance_scale(w, h)),
        ]);
        // A core profile ignores gl_PointSize unless this is on.
        gl.enable(glow::PROGRAM_POINT_SIZE);
        gl.draw_arrays(glow::POINTS, 0, f.side * f.side);
        gl.disable(glow::PROGRAM_POINT_SIZE);

        gl.disable(glow::BLEND);
        gl.active_texture(glow::TEXTURE0);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.bind_vertex_array(None);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_point_count_scales_with_area_within_its_cap() {
        assert_eq!(particle_side(1920, 1080, SIDE, MAX_SIDE), 256);
        assert_eq!(particle_side(1280, 720, SIDE, MAX_SIDE), 256);
        assert_eq!(particle_side(2560, 1440, SIDE, MAX_SIDE), 344);
        assert_eq!(particle_side(6000, 1200, SIDE, MAX_SIDE), 384);
    }

    #[test]
    fn trails_halve_in_a_fixed_time_whatever_the_frame_rate() {
        let a = |dt| gl_saver::fade_alpha(dt, TRAIL_HALF_LIFE_S);
        assert!((a(1.0 / 60.0) - 0.04).abs() < 0.001);
        assert_eq!(a(0.283), 0.5);
        assert_eq!(a(0.0), 0.0);
        assert_eq!(a(-1.0), 0.0);
        assert_eq!(gl_saver::fade_alpha(0.1, 0.0), 1.0);
        // Two 120 Hz frames keep what one 60 Hz frame keeps.
        let (one, two) = (1.0 - a(1.0 / 60.0), (1.0 - a(1.0 / 120.0)).powi(2));
        assert!((one - two).abs() < 1e-5);
    }

    #[test]
    fn params_come_from_the_families_and_the_bands() {
        let mut seen = std::collections::BTreeSet::new();
        for seed in 1..=500 {
            let p = Params::new(&mut Rng::new(seed));
            let i = FAMILIES.iter().position(|f| *f == p.family).expect("a curated family");
            seen.insert(i);
            assert!((0.0..1.0).contains(&p.palette[0]));
            assert!((0.33..1.33).contains(&p.palette[1]) && (0.67..1.67).contains(&p.palette[2]), "{:?}", p.palette);
            for d in p.drift {
                assert!((0.18..0.42).contains(&d.amp) && (0.025..0.075).contains(&d.rate));
                assert!((0.0..std::f32::consts::TAU).contains(&d.phase));
            }
        }
        assert_eq!(seen.len(), FAMILIES.len(), "every family turns up");
    }

    #[test]
    fn parameters_drift_around_the_family_centre() {
        let p = Params::new(&mut Rng::new(9));
        for t in (0..2000).map(|i| i as f32 * 0.5) {
            for (i, v) in p.at(t).into_iter().enumerate() {
                assert!((v - p.family[i]).abs() <= p.drift[i].amp + 1e-5);
            }
        }
        assert_ne!(p.at(0.0), p.at(30.0));
    }

    #[test]
    fn seed_points_fill_the_start_square() {
        let data = seed_points(&mut Rng::new(3), 32);
        assert_eq!(data.len(), 32 * 32 * 4);
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for px in data.as_chunks::<4>().0.iter() {
            assert!((-2.0..2.0).contains(&px[0]) && (-2.0..2.0).contains(&px[1]));
            assert_eq!((px[2], px[3]), (0.0, 1.0));
            lo = lo.min(px[0]);
            hi = hi.max(px[0]);
        }
        assert!(lo < -1.9 && hi > 1.9, "spread over the square: {lo}..{hi}");
    }

    #[test]
    fn the_same_seed_is_the_same_attractor() {
        let make = |seed| {
            let mut rng = Rng::new(seed);
            let p = Params::new(&mut rng);
            (p, seed_points(&mut rng, 16))
        };
        assert_eq!(make(42), make(42));
        assert_ne!(make(42).0, make(43).0);
    }

    /// The largest |x| and |y| any orbit of `k` reaches once settled; None if
    /// it ever stops being finite.
    fn extent(k: [f32; 4]) -> Option<[f32; 2]> {
        let mut worst = [0.0f32; 2];
        for start in [[0.3, -0.7], [1.9, 1.9], [-2.0, 0.5]] {
            let mut p = start;
            for step in 0..4000 {
                p = clifford(p, k);
                if !(p[0].is_finite() && p[1].is_finite()) {
                    return None;
                }
                if step > 20 {
                    worst = [worst[0].max(p[0].abs()), worst[1].max(p[1].abs())];
                }
            }
        }
        Some(worst)
    }

    /// The draw shader maps [-3, 3] to 0.46 of the frame height; a point
    /// beyond it is clipped. Every family at its centre stays inside.
    #[test]
    fn every_family_centre_stays_in_frame() {
        for (i, centre) in FAMILIES.iter().enumerate() {
            let e = extent(*centre).unwrap_or_else(|| panic!("family {i} diverged"));
            assert!(e[0] <= 3.0 && e[1] <= 3.0, "family {i} reaches {e:?}");
        }
    }

    /// Under drift the second family ([-1.7, 1.8, 1.9, 0.4]) can reach ~3.3,
    /// about 0.6% of the height past the frame; that is Electron's behaviour
    /// and is reported, not asserted away. What holds for every drifted
    /// parameter set is the map's own per-axis bound, |x| <= 1 + |c| and
    /// |y| <= 1 + |d|, which is also a guard against NaN and divergence.
    #[test]
    fn drifted_orbits_obey_the_maps_own_bound() {
        for seed in 1..=60 {
            let p = Params::new(&mut Rng::new(seed));
            for t in (0..40).map(|i| i as f32 * 25.0) {
                let k = p.at(t);
                let e = extent(k).unwrap_or_else(|| panic!("seed {seed} t {t}: {k:?} diverged"));
                assert!(e[0] <= 1.0 + k[2].abs() + 1e-4 && e[1] <= 1.0 + k[3].abs() + 1e-4, "{k:?}: {e:?}");
            }
        }
    }

    #[test]
    fn the_accumulation_cannot_overflow_the_scene_target() {
        // The scene target is RGBA16F; its largest finite value is 65504.
        const { assert!(ACCUM_CEILING < 65504.0) };
        const { assert!(ACCUM_CEILING > 1000.0, "far above anything the bloom tells apart") };
        // The copy pass is the only clamp, and it clamps to that ceiling.
        assert!(COPY_FRAG.contains("min(texture(uAccum") && COPY_FRAG.contains("uCeiling"));
    }

    #[test]
    fn the_bloom_is_electrons_and_follows_the_luminance_lift() {
        let b = bloom(1.0);
        assert_eq!((b.threshold, b.knee, b.intensity, b.radius), (0.8, 0.6, 0.22, 0.8));
        assert!((bloom(1.6).threshold - 1.28).abs() < 1e-6);
    }

    #[test]
    fn shaders_are_generated() {
        for (name, src) in [("sim", SIM_FRAG), ("draw.vert", DRAW_VERT), ("draw.frag", DRAW_FRAG), ("fade", FADE_FRAG)] {
            gl_saver::assert_ported(name, src);
        }
        assert!(DRAW_VERT.contains("gl_PointSize") && DRAW_VERT.contains("gl_VertexID"));
        assert!(DRAW_FRAG.contains("gl_PointCoord"));
        let code: String = DRAW_FRAG.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
        assert!(!code.contains("clamp") && !code.contains("min(1."), "no clamp in the HDR path");
    }
}
