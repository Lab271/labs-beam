// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Reaction Diffusion, from `reaction-diffusion.js` (#124): Gray-Scott
//! patterns that grow, divide and crawl, lit as a translucent film.
//!
//! Three passes, all ported from the Electron app:
//!
//! 1. PARAM -- a slow noise field giving every cell its own (feed, kill)
//!    from three coexisting regimes plus a quench, and a flow velocity.
//!    Every tenth frame only: it drifts over minutes.
//! 2. SIM -- Gray-Scott on a ping-pong pair of RGBA32F textures, 3-8
//!    substeps a frame, toroidal, with upwind advection.
//! 3. DISPLAY -- B as a height field, lit, into the HDR post chain.
//!
//! The first ping-pong saver in Beam: [`PingPong`] (now in `gl_saver.rs`) is
//! what Wave Tank uses, and Physarum, Game of Life and the particle savers
//! would reuse.
//!
//! The simulation's GPU state outlives a frame, so it sits in a static slot
//! tagged with the activation that owns it; the next activation (or a resize)
//! frees it and builds its own from the CPU-side seed. Every bound and table
//! is reaction-diffusion.js's (ADR 0022), and the curated palette is tested
//! against the generated shader the same way Electron's test does.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Rect};
use eframe::glow::{self, HasContext};

use crate::filelog::log_error;
use crate::gl_saver::{self, Lazy, PingPong, Target, float_target, free, sampler};
use crate::screensaver::Rng;
use crate::shader_saver::{self, Bloom};
use crate::weather::luminance_scale;

const PARAM_FRAG: &str = include_str!("../shaders/reaction-diffusion-param.frag");
const SIM_FRAG: &str = include_str!("../shaders/reaction-diffusion-sim.frag");
const DISPLAY_FRAG: &str = include_str!("../shaders/reaction-diffusion-display.frag");

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Regime {
    pub feed: f32,
    pub kill: f32,
    pub name: &'static str,
}

const fn regime(feed: f32, kill: f32, name: &'static str) -> Regime {
    Regime { feed, kill, name }
}

/// Every entry inside the Gray-Scott existence bound k < sqrt(f)/2 - f
/// (tested): outside it B decays and the zone goes blank.
pub const REGIMES: [Regime; 8] = [
    regime(0.0367, 0.0573, "mitosis"),
    regime(0.0545, 0.0604, "coral"),
    regime(0.0295, 0.0547, "worms"),
    regime(0.0250, 0.0524, "solitons"),
    regime(0.0390, 0.0579, "labyrinth"),
    regime(0.0180, 0.0476, "moving spots"),
    regime(0.0620, 0.0606, "u-skate"),
    regime(0.0340, 0.0564, "spots and stripes"),
];
/// Deliberately *outside* the bound: the negative space over a long run.
pub const QUENCH: Regime = regime(0.0300, 0.0640, "quench");

/// One regime from each group: one sparse for negative space, one dense for
/// somewhere busy, one mid as the border. Three dense regimes filled the
/// wall within minutes.
const SPARSE: &[usize] = &[3, 5];
const MID: &[usize] = &[0, 2, 4, 7];
const DENSE: &[usize] = &[1, 6];
/// Area bias per component (sparse, mid, dense, quench), log weights: about
/// 30/22/16/32 percent of the frame.
const GROUP_BIAS: [f32; 4] = [0.45, 0.15, -0.20, 0.50];

/// Frames between parameter-field passes.
const PARAM_EVERY: u32 = 10;
/// On-screen cell size: a structure is ~10 cells, so ~50 px, ~8 cm on the
/// wall -- readable across the room, no cell resolvable.
const TARGET_CELL_PX: f32 = 5.0;
/// Total cell budget, by scaling both axes so the grid keeps the canvas
/// shape (the wall is 1200x240 = 288k).
const MAX_CELLS: f32 = 420_000.0;
/// Substeps: more is faster chemistry, not a better picture, so it is what
/// gives under load. Below 3 the pattern visibly crawls.
pub const MIN_STEPS: u32 = 3;
pub const MAX_STEPS: u32 = 8;
/// makeSeed's literal for 2pi, kept as written so the arc's shape is the
/// JS one.
#[allow(clippy::approx_constant)]
const ARC_TAU: f32 = 6.283;

/// Curated base hues in OKLab turns. Gold and amber, which the owner
/// rejected, sit at 0.105-0.260; with the shader's drift every base here
/// sweeps an arc that stays clear of it (tested against the shader).
pub const PALETTE_BASE_HUES: [f32; 8] = [0.30, 0.38, 0.46, 0.55, 0.63, 0.72, 0.80, 0.84];

/// Over the speculars and rim only; the diffuse surface stays under ~0.9.
const BLOOM: Bloom = Bloom { threshold: 0.85, knee: 0.35, intensity: 0.55, radius: 1.15 };

/// Grid cells for a canvas: TARGET_CELL_PX cells, the budget applied to both
/// axes, never under 64.
pub fn sim_size(w: i32, h: i32) -> (i32, i32) {
    let (mut gw, mut gh) = (w as f32 / TARGET_CELL_PX, h as f32 / TARGET_CELL_PX);
    let shrink = (MAX_CELLS / (gw * gh).max(1.0)).sqrt();
    if shrink < 1.0 {
        gw *= shrink;
        gh *= shrink;
    }
    ((gw.round() as i32).max(64), (gh.round() as i32).max(64))
}

/// The opening composition: an arc and some satellites, drawn up front so a
/// rebuild of the grid replays them.
#[derive(Debug, Clone, PartialEq)]
pub struct Opening {
    amp: f32,
    k1: f32,
    k2: f32,
    p1: f32,
    p2: f32,
    base: f32,
    steps: u32,
    /// Fraction of the grid height.
    radius: f32,
}

/// The per-activation look, drawn in reaction-diffusion.js's order.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    pub live: [Regime; 3],
    pub field_scale: f32,
    pub field_origin: [f32; 2],
    pub flow_scale: f32,
    /// Cells per substep: about three cells a second at ~480 substeps/s.
    pub advect: f32,
    /// .x the curated base hue, .y the key-light angle, .z the film tint.
    pub palette: [f32; 3],
    /// Frames between reseeding strokes.
    pub reseed_every: u32,
    pub stroke_phase: [f32; 3],
    pub arc: Opening,
    pub satellites: Vec<[f32; 2]>,
}

impl Params {
    pub fn new(rng: &mut Rng) -> Self {
        let live = [SPARSE, MID, DENSE].map(|g| REGIMES[rng.pick(g)]);
        Self {
            live,
            field_scale: rng.range(1.6, 2.6),
            field_origin: [rng.range(-40.0, 40.0), rng.range(-40.0, 40.0)],
            flow_scale: rng.range(1.4, 2.6),
            advect: rng.range(0.004, 0.009),
            palette: [rng.pick(&PALETTE_BASE_HUES), rng.f32(), rng.f32()],
            reseed_every: rng.int(420, 900),
            stroke_phase: [rng.phase(), rng.phase(), rng.phase()],
            arc: Opening {
                amp: rng.range(0.10, 0.28),
                k1: rng.range(0.7, 1.6),
                k2: rng.range(2.1, 3.7),
                p1: rng.phase(),
                p2: rng.phase(),
                base: rng.range(0.35, 0.65),
                steps: rng.int(26, 44),
                radius: rng.range(0.012, 0.024),
            },
            satellites: (0..rng.int(3, 7)).map(|_| [rng.f32(), rng.f32()]).collect(),
        }
    }

    /// The three live regimes and the quench, as the shader's vec4s.
    fn components(&self) -> [Regime; 4] {
        [self.live[0], self.live[1], self.live[2], QUENCH]
    }

    pub fn feeds(&self) -> [f32; 4] {
        self.components().map(|r| r.feed)
    }

    pub fn kills(&self) -> [f32; 4] {
        self.components().map(|r| r.kill)
    }

    /// Reseeding ignites only below this: the sparse half of the map.
    pub fn seed_feed_max(&self) -> f32 {
        let f = self.live.map(|r| r.feed);
        0.5 * (f.iter().copied().fold(f32::MAX, f32::min) + f.iter().copied().fold(f32::MIN, f32::max))
    }

    fn feed_span(&self) -> [f32; 2] {
        let f = self.feeds();
        [f.iter().copied().fold(f32::MAX, f32::min), f.iter().copied().fold(f32::MIN, f32::max)]
    }

    /// Initial state, RGBA per cell: A = 1 everywhere, B along a perturbed
    /// arc across the frame plus the satellites. Gray-Scott grows out of
    /// wherever B is, so this is the first minute's composition.
    pub fn seed_data(&self, gw: i32, gh: i32) -> Vec<f32> {
        let (w, h) = (gw as usize, gh as usize);
        let mut data = vec![0.0f32; w * h * 4];
        for cell in data.as_chunks_mut::<4>().0 {
            cell[0] = 1.0;
            cell[3] = 1.0;
        }
        let radius = ((gh as f32 * self.arc.radius).round() as i32).max(2);
        let mut splat = |cx: i32, cy: i32| {
            for y in -radius..=radius {
                for x in -radius..=radius {
                    if x * x + y * y > radius * radius {
                        continue;
                    }
                    // Toroidal, like the simulation.
                    let px = (cx + x).rem_euclid(gw) as usize;
                    let py = (cy + y).rem_euclid(gh) as usize;
                    data[(py * w + px) * 4 + 1] = 1.0;
                }
            }
        };
        let a = &self.arc;
        for i in 0..a.steps {
            let t = i as f32 / (a.steps - 1) as f32;
            let y = a.base + a.amp * (0.7 * (t * a.k1 * ARC_TAU + a.p1).sin() + 0.3 * (t * a.k2 * ARC_TAU + a.p2).sin());
            splat((t * (gw - 1) as f32).round() as i32, (y.clamp(0.03, 0.97) * (gh - 1) as f32).round() as i32);
        }
        for [sx, sy] in &self.satellites {
            splat((sx * (gw - 1) as f32).round() as i32, (sy * (gh - 1) as f32).round() as i32);
        }
        data
    }

    /// Where the next reseed goes, in uv: successive strokes walk a slow
    /// Lissajous path, so over a long run they trace a line through the
    /// field instead of peppering it.
    pub fn seed_stroke(&self, time: f32, gw: i32, gh: i32) -> [f32; 4] {
        let p = self.stroke_phase;
        let cx = 0.5 + 0.42 * (time * 0.021 + p[0]).sin();
        let cy = 0.5 + 0.34 * (time * 0.037 + p[1]).sin();
        let ang = time * 0.11 + p[2];
        let hx = 0.018 * ang.cos();
        let hy = 0.018 * ang.sin() * (gw as f32 / gh.max(1) as f32);
        [cx - hx, cy - hy, cx + hx, cy + hy]
    }
}

/// The adaptive substep count: smoothed and rate-limited so it settles
/// rather than oscillating with every hitched frame.
#[derive(Debug, Clone, Copy)]
pub struct Steps {
    pub steps: u32,
    smoothed_dt: f32,
    cooldown: u32,
}

impl Default for Steps {
    fn default() -> Self {
        Self { steps: MAX_STEPS, smoothed_dt: 1.0 / 60.0, cooldown: 0 }
    }
}

impl Steps {
    pub fn update(&mut self, dt: f32) -> u32 {
        self.smoothed_dt = self.smoothed_dt * 0.9 + dt * 0.1;
        if self.cooldown > 0 {
            self.cooldown -= 1;
        } else if self.smoothed_dt > 1.0 / 45.0 && self.steps > MIN_STEPS {
            self.steps -= 1;
            self.cooldown = 30;
        } else if self.smoothed_dt < 1.0 / 57.0 && self.steps < MAX_STEPS {
            self.steps += 1;
            self.cooldown = 30;
        }
        self.steps
    }
}

// ------------------------------------------------------------------ GPU side

pub(crate) struct Programs {
    param: glow::Program,
    sim: glow::Program,
    display: glow::Program,
    /// For the passes drawn outside the post chain, which binds its own.
    vao: glow::VertexArray,
}

static GPU: Lazy<Programs> = Lazy::new("Reaction Diffusion");

pub(crate) unsafe fn setup(gl: &glow::Context) -> Result<Programs, String> {
    unsafe {
        let [param, sim, display] = gl_saver::all_or_none(
            [
                &|| { gl_saver::fullscreen(gl, PARAM_FRAG, "param") },
                &|| { gl_saver::fullscreen(gl, SIM_FRAG, "sim") },
                &|| { gl_saver::fullscreen(gl, DISPLAY_FRAG, "display") },
            ],
            |p| gl.delete_program(p),
        )?;
        let vao = gl.create_vertex_array().inspect_err(|_| {
            for p in [param, sim, display] {
                gl.delete_program(p);
            }
        })?;
        Ok(Programs { param, sim, display, vao })
    }
}

pub fn failed() -> bool {
    GPU.failed()
}

pub fn warm(gl: &glow::Context) {
    GPU.warm(gl, setup);
}

/// The running simulation's textures, tagged with the activation and grid
/// they belong to.
struct Sim {
    owner: u64,
    grid: (i32, i32),
    state: PingPong,
    param: Target,
}

static SIM: Mutex<Option<Sim>> = Mutex::new(None);
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

// ----------------------------------------------------------------- the saver

pub struct ReactionDiffusion {
    params: Arc<Params>,
    owner: u64,
    grid: (i32, i32),
    seed: Arc<Vec<f32>>,
    steps: Steps,
    seed_timer: u32,
    param_age: u32,
}

/// One frame, copied into the paint callback.
#[derive(Clone)]
struct Frame {
    params: Arc<Params>,
    owner: u64,
    grid: (i32, i32),
    seed: Arc<Vec<f32>>,
    time: f32,
    steps: u32,
    param_pass: bool,
    stroke: Option<[f32; 4]>,
}

impl ReactionDiffusion {
    pub fn new(seed: u64) -> Self {
        Self {
            params: Arc::new(Params::new(&mut Rng::new(seed))),
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            grid: (0, 0),
            seed: Arc::new(Vec::new()),
            steps: Steps::default(),
            seed_timer: 0,
            param_age: 0,
        }
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: f32, dt: f32) {
        // The grid follows the canvas in pixels. A change restarts the
        // simulation, which is the honest response: a grid sized for another
        // canvas is the stretch bug again.
        let px = rect.size() * painter.ctx().pixels_per_point();
        let grid = sim_size(px.x.round() as i32, px.y.round() as i32);
        if grid != self.grid {
            self.grid = grid;
            self.seed = Arc::new(self.params.seed_data(grid.0, grid.1));
            self.seed_timer = 0;
            self.param_age = 0;
        }
        let steps = self.steps.update(dt);
        let param_pass = self.param_age == 0;
        self.param_age = if param_pass { PARAM_EVERY - 1 } else { self.param_age - 1 };
        self.seed_timer += 1;
        let stroke = (self.seed_timer > self.params.reseed_every).then(|| {
            self.seed_timer = 0;
            self.params.seed_stroke(time, grid.0, grid.1)
        });
        let frame = Frame {
            params: self.params.clone(),
            owner: self.owner,
            grid,
            seed: self.seed.clone(),
            time,
            steps,
            param_pass,
            stroke,
        };
        let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
            let v = info.viewport_in_pixels();
            draw(painter.gl(), [v.left_px, v.from_bottom_px, v.width_px, v.height_px], &frame);
        });
        painter.add(egui::PaintCallback { rect, callback: Arc::new(cb) });
    }
}

fn draw(gl: &glow::Context, viewport: [i32; 4], f: &Frame) {
    let ready = GPU.with(gl, setup, |progs| unsafe { simulate(gl, progs, f) }).unwrap_or(false);
    if !ready {
        return;
    }
    let Some(prog) = GPU.with(gl, setup, |progs| progs.display) else { return };
    let lum = luminance_scale(viewport[2], viewport[3]);
    // The display reads the sim's textures, so it holds the slot for the
    // pass; nothing else touches it on the render thread.
    shader_saver::render(gl, viewport, &BLOOM, lum, |gl, w, h| {
        let sim = SIM.lock().unwrap();
        let Some(sim) = sim.as_ref() else { return false };
        unsafe {
            gl.use_program(Some(prog));
            // LINEAR for the display read only: upscaling the coarse grid
            // NEAREST gave the wall hard-edged blocks (#114). REPEAT, so the
            // interpolation blends across the torus seam.
            sampler(gl, 0, sim.state.read().tex, glow::LINEAR, true);
            sampler(gl, 1, sim.param.tex, glow::LINEAR, false);
            let u = |name: &str| gl.get_uniform_location(prog, name);
            gl.uniform_1_i32(u("uState").as_ref(), 0);
            gl.uniform_1_i32(u("uParam").as_ref(), 1);
            gl.uniform_2_f32(u("uResolution").as_ref(), w as f32, h as f32);
            gl.uniform_2_f32(u("uSimTexel").as_ref(), 1.0 / sim.grid.0 as f32, 1.0 / sim.grid.1 as f32);
            let [a, b, c] = f.params.palette;
            gl.uniform_3_f32(u("uPhase").as_ref(), a, b, c);
            let [lo, hi] = f.params.feed_span();
            gl.uniform_2_f32(u("uFeedSpan").as_ref(), lo, hi);
            // The chain tonemaps and applies the room boost as exposure.
            gl_saver::floats(gl, prog, &[("uTime", f.time), ("uExposure", 1.0)]);
            gl.uniform_1_i32(u("uDirect").as_ref(), 0);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.active_texture(glow::TEXTURE0);
        }
        true
    });
}

/// The parameter pass when due and the substeps, outside the post chain.
/// False when the simulation could not be set up.
unsafe fn simulate(gl: &glow::Context, progs: &Programs, f: &Frame) -> bool {
    unsafe {
        let mut slot = SIM.lock().unwrap();
        let (gw, gh) = f.grid;
        let fresh = slot.as_ref().is_none_or(|s| s.owner != f.owner || s.grid != f.grid);
        if fresh {
            if let Some(old) = slot.take() {
                old.state.free(gl);
                free(gl, old.param);
            }
            if f.seed.len() != (gw * gh * 4) as usize {
                return false;
            }
            let built = PingPong::new(gl, gw, gh, &f.seed).and_then(|state| match float_target(gl, gw, gh, None) {
                Ok(param) => Ok((state, param)),
                Err(e) => {
                    state.free(gl);
                    Err(e)
                }
            });
            match built {
                Ok((state, param)) => *slot = Some(Sim { owner: f.owner, grid: f.grid, state, param }),
                Err(e) => {
                    log_error!("[Screensaver] Reaction Diffusion: {e}");
                    return false;
                }
            }
        }
        let sim = slot.as_mut().unwrap();
        let p = &f.params;

        // egui leaves the scissor test on; the sim targets are not its.
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::FRAMEBUFFER_SRGB);
        gl.bind_vertex_array(Some(progs.vao));
        gl.viewport(0, 0, gw, gh);
        let texel = [1.0 / gw as f32, 1.0 / gh as f32];

        // A fresh grid needs a parameter field before its first substep.
        if f.param_pass || fresh {
            let prog = progs.param;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(sim.param.fbo));
            gl.use_program(Some(prog));
            let u = |name: &str| gl.get_uniform_location(prog, name);
            gl.uniform_2_f32(u("uTexel").as_ref(), texel[0], texel[1]);
            let v4 = |name: &str, v: [f32; 4]| gl.uniform_4_f32(u(name).as_ref(), v[0], v[1], v[2], v[3]);
            v4("uFeeds", p.feeds());
            v4("uKills", p.kills());
            v4("uBias", GROUP_BIAS);
            gl.uniform_2_f32(u("uFieldOrigin").as_ref(), p.field_origin[0], p.field_origin[1]);
            gl_saver::floats(gl, prog, &[
                ("uTime", f.time), ("uAspect", gl_saver::aspect(gw as f32, gh as f32)),
                ("uFieldScale", p.field_scale), ("uFlowScale", p.flow_scale), ("uAdvect", p.advect),
            ]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }

        let prog = progs.sim;
        gl.use_program(Some(prog));
        let u = |name: &str| gl.get_uniform_location(prog, name);
        gl.uniform_1_i32(u("uState").as_ref(), 0);
        gl.uniform_1_i32(u("uParam").as_ref(), 1);
        gl.uniform_2_f32(u("uTexel").as_ref(), texel[0], texel[1]);
        gl.uniform_2_f32(u("uGrid").as_ref(), gw as f32, gh as f32);
        gl.uniform_1_f32(u("uSeedFeedMax").as_ref(), p.seed_feed_max());
        // A reseed is the same physical size on any display.
        let seed_radius = (gh as f32 * 0.02).max(2.5);
        for i in 0..f.steps {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(sim.state.write().fbo));
            // NEAREST and REPEAT: exact neighbours on a torus. Clamping fed
            // the Laplacian duplicated borders and pinned patterns to the
            // frame edge (#113).
            sampler(gl, 0, sim.state.read().tex, glow::NEAREST, true);
            sampler(gl, 1, sim.param.tex, glow::NEAREST, false);
            // Only the first substep injects: one stroke, not `steps` copies.
            let stroke = f.stroke.filter(|_| i == 0);
            let s = stroke.unwrap_or([0.0; 4]);
            gl.uniform_4_f32(u("uSeedSeg").as_ref(), s[0], s[1], s[2], s[3]);
            gl.uniform_1_f32(u("uSeedRadius").as_ref(), if stroke.is_some() { seed_radius } else { -1.0 });
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            sim.state.swap();
        }
        gl.active_texture(glow::TEXTURE0);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.bind_vertex_array(None);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gray-Scott's existence bound: above it B cannot persist.
    fn alive(r: &Regime) -> bool {
        r.kill < r.feed.sqrt() / 2.0 - r.feed
    }

    #[test]
    fn every_regime_lives_and_the_quench_does_not() {
        for r in &REGIMES {
            assert!(alive(r), "{} is outside the existence bound", r.name);
        }
        assert!(!alive(&QUENCH));
    }

    #[test]
    fn one_regime_from_each_density_group() {
        for seed in 1..500 {
            let p = Params::new(&mut Rng::new(seed));
            let idx = p.live.map(|r| REGIMES.iter().position(|x| *x == r).unwrap());
            assert!(SPARSE.contains(&idx[0]) && MID.contains(&idx[1]) && DENSE.contains(&idx[2]), "{idx:?}");
            assert!(PALETTE_BASE_HUES.contains(&p.palette[0]));
            assert!((420..=900).contains(&p.reseed_every));
            assert!((3..=7).contains(&p.satellites.len()) && (26..=44).contains(&p.arc.steps));
            assert!((0.004..0.009).contains(&p.advect));
            // Reseeding ignites only where the live regimes are sparse.
            assert!(p.seed_feed_max() > p.live[0].feed && p.seed_feed_max() < p.live[2].feed);
        }
    }

    #[test]
    fn the_grid_keeps_the_canvas_shape_within_budget() {
        assert_eq!(sim_size(6000, 1200), (1200, 240));
        assert_eq!(sim_size(1920, 1080), (384, 216));
        assert_eq!(sim_size(100, 100), (64, 64));
        let (w, h) = sim_size(7680, 4320);
        assert!((w * h) as f32 <= MAX_CELLS * 1.01);
        assert!(((w as f32 / h as f32) - 16.0 / 9.0).abs() < 0.01);
    }

    #[test]
    fn the_seed_is_all_a_with_b_along_the_arc() {
        let p = Params::new(&mut Rng::new(9));
        let (w, h) = (300, 60);
        let d = p.seed_data(w, h);
        assert_eq!(d.len(), (w * h * 4) as usize);
        assert!(d.as_chunks::<4>().0.iter().all(|c| c[0] == 1.0 && c[3] == 1.0 && (c[1] == 0.0 || c[1] == 1.0)));
        let b = d.as_chunks::<4>().0.iter().filter(|c| c[1] == 1.0).count();
        assert!(b > 50 && b < (w * h / 4) as usize, "{b} seeded cells");
        // The arc spans the frame: B in the first and last column.
        let col = |x: i32| (0..h).any(|y| d[((y * w + x) * 4 + 1) as usize] == 1.0);
        assert!(col(0) && col(w - 1));
    }

    #[test]
    fn strokes_stay_on_the_grid() {
        let p = Params::new(&mut Rng::new(4));
        for i in 0..2000 {
            let s = p.seed_stroke(i as f32 * 0.7, 1200, 240);
            assert!(s.iter().all(|v| (-0.1..1.1).contains(v)), "{s:?}");
        }
    }

    #[test]
    fn substeps_give_way_under_load_and_come_back() {
        let mut s = Steps::default();
        for _ in 0..600 {
            s.update(1.0 / 30.0);
        }
        assert_eq!(s.steps, MIN_STEPS);
        for _ in 0..600 {
            s.update(1.0 / 60.0);
        }
        assert_eq!(s.steps, MAX_STEPS);
        // Rate-limited: one hitch does not move it.
        let mut s = Steps::default();
        s.update(0.5);
        assert!(s.steps >= MAX_STEPS - 1);
    }

    #[test]
    fn shaders_are_generated() {
        for (name, src) in [("param", PARAM_FRAG), ("sim", SIM_FRAG), ("display", DISPLAY_FRAG)] {
            gl_saver::assert_ported(name, src);
        }
    }

    // reaction-diffusion-palette.test.js, ported: the curated bases can
    // never reach gold or amber, given the drift the generated shader adds.

    fn oklab_to_srgb(l: f64, a: f64, b: f64) -> [f64; 3] {
        let l_ = l + 0.3963377774 * a + 0.2158037573 * b;
        let m_ = l - 0.1055613458 * a - 0.0638541728 * b;
        let s_ = l - 0.0894841775 * a - 1.2914855480 * b;
        let (l3, m3, s3) = (l_.powi(3), m_.powi(3), s_.powi(3));
        let lin = [
            4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3,
            -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3,
            -0.0041960863 * l3 - 0.7034186147 * m3 + 1.7076147010 * s3,
        ];
        lin.map(|c| {
            let v = c.clamp(0.0, 1.0);
            if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
        })
    }

    fn hue_degrees(turns: f64) -> Option<f64> {
        let h = std::f64::consts::TAU * turns;
        let [r, g, b] = oklab_to_srgb(0.80, 0.12 * h.cos(), 0.12 * h.sin());
        let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
        let d = mx - mn;
        if d < 1e-6 {
            return None;
        }
        let deg = if mx == r { 60.0 * (((g - b) / d) % 6.0) } else if mx == g { 60.0 * ((b - r) / d + 2.0) } else { 60.0 * ((r - g) / d + 4.0) };
        Some((deg + 360.0) % 360.0)
    }

    fn is_amber(turns: f64) -> bool {
        hue_degrees(turns).is_some_and(|d| (14.0..50.0).contains(&d))
    }

    /// The drift the display shader adds to the base hue, read from the
    /// generated source: `uPhase.x + RC * rc + H * h + OSC * sin(...)`.
    fn drift() -> (f64, f64) {
        let line = DISPLAY_FRAG.lines().find(|l| l.contains("float hue = uPhase.x +")).expect("hue expression");
        let nums: Vec<f64> = line.split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .filter_map(|t| t.parse().ok()).collect();
        let (rc, h, osc) = (nums[0], nums[1], nums[2]);
        (-osc, rc + h + osc)
    }

    #[test]
    fn the_curated_bases_never_reach_gold_or_amber() {
        let (lo, hi) = drift();
        assert!((hi - lo - 0.24).abs() < 0.005, "the drift changed shape: {lo}..{hi}");
        let band: Vec<f64> = (0..2000).map(|i| f64::from(i) / 2000.0).filter(|&t| is_amber(t)).collect();
        assert!(band.first().unwrap() >= &0.09 && band.last().unwrap() <= &0.28);
        for base in PALETTE_BASE_HUES {
            for k in 0..=200 {
                let t = (f64::from(base) + lo + (hi - lo) * f64::from(k) / 200.0).rem_euclid(1.0);
                assert!(!is_amber(t), "base {base} reaches {t:.3}, inside gold/amber");
            }
        }
        let degs: Vec<f64> = PALETTE_BASE_HUES.iter().filter_map(|&t| hue_degrees(f64::from(t))).collect();
        let spread = degs.iter().copied().fold(f64::MIN, f64::max) - degs.iter().copied().fold(f64::MAX, f64::min);
        assert!(spread > 150.0, "still a wide range of looks: {spread}");
    }
}
