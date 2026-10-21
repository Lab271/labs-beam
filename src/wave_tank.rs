// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Wave Tank, from `wave-tank.js` (#96, #184): a damped 2D wave equation on
//! a ping-pong pair of RGBA32F textures, with drops, a two-slit pair or a
//! sweeping line stirring it, reflective walls and sometimes a barrier with
//! a slit. Shaded by slope, with refraction, caustics and a specular.
//!
//! Two passes, both ported from the Electron app:
//!
//! 1. SIM -- up to six substeps a frame at 240 a second of wall clock, read
//!    NEAREST with CLAMP (the walls are reflective, not a torus; REPEAT would
//!    wrap a wave round to the far side). Only substep 0 injects a source.
//! 2. DISPLAY -- the surface, read LINEAR, drawn through the post chain
//!    *flat* ([`shader_saver::render_flat`]).
//!
//! The look is Electron's (owner decision, #10): Electron drew these values
//! straight to the canvas, where they are read as sRGB, with no bloom and no
//! tonemap. The chain wants linear HDR, so the display shader gets a footer
//! that decodes its output to linear; the chain's gamma then gives the same
//! picture back, and ACES never touches it.
//!
//! Every constant and every random draw is the JS one, in the JS order
//! (ADR 0022). The grid follows the canvas in pixels (ADR 0024), so a wider
//! canvas shows a longer tank, not a stretched one.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Rect};
use eframe::glow::{self, HasContext};

use crate::filelog::log_error;
use crate::gl_saver::{self, Lazy, PingPong, sampler};
use crate::screensaver::Rng;
use crate::shader_saver;
use crate::weather::luminance_scale;

const SIM_FRAG: &str = include_str!("../shaders/wave-tank-sim.frag");
const DISPLAY_FRAG: &str = include_str!("../shaders/wave-tank-display.frag");

/// Simulation cells per device pixel (#184: 4 was visibly soft on the wall).
const CELL_PX: f32 = 2.0;
/// Cells along the longest axis; the short one is scaled to match, so the
/// grid keeps the canvas shape (the wall is 5:1).
const MAX_CELLS: f32 = 2048.0;
const MIN_CELLS: f32 = 64.0;
/// Simulation steps per second of wall clock, not per frame, so wave speed
/// and decay do not depend on the panel's rate.
const SIM_STEPS_PER_SECOND: f32 = 240.0;
const MAX_STEPS_PER_FRAME: u32 = 6;
/// wave-tank.js' own frame delta cap. Deliberately not `gl_saver::MAX_DT`
/// (0.05): the JS saver uses 0.1 and the event timing is tuned to it.
const MAX_DT: f32 = 0.1;
/// The first frame has no previous time to subtract.
const FIRST_DT: f32 = 0.016;
/// First event almost immediately, so the tank is not blank while somebody
/// is looking at it.
const FIRST_EVENT: f32 = 0.15;

/// The tank's grid for a canvas of `w` x `h` pixels: aspect-preserving,
/// 2 px a cell, at most 2048 along the long axis, never under 64.
pub fn grid(w: i32, h: i32) -> (i32, i32) {
    let (want_w, want_h) = (w as f32 / CELL_PX, h as f32 / CELL_PX);
    let k = (MAX_CELLS / want_w.max(want_h)).min(1.0);
    ((want_w * k).round().max(MIN_CELLS) as i32, (want_h * k).round().max(MIN_CELLS) as i32)
}

/// Substeps for a frame of `dt` seconds: 240 a second, 1 to 6. A long stall
/// would otherwise dump a burst of steps and the tank would jump.
pub fn steps(dt: f32) -> u32 {
    ((dt * SIM_STEPS_PER_SECOND).round() as u32).clamp(1, MAX_STEPS_PER_FRAME)
}

/// The per-activation look, drawn in wave-tank.js' order.
#[derive(Debug, Clone, PartialEq)]
pub struct Params {
    pub palette: [f32; 3],
    /// Per step. The usable band is 0.9990..0.9999 and narrow; this is the
    /// low end of it, where a wave is ~20% after one crossing and the tank
    /// is calm again between events (derived in wave-tank.js).
    pub damping: f32,
    /// x = wall centre x, y = slit centre y, z = slit half height, w = on.
    pub barrier: [f32; 4],
}

impl Params {
    pub fn new(rng: &mut Rng) -> Self {
        let palette = [rng.f32(), 0.33 + rng.f32() * 0.2, 0.67 + rng.f32() * 0.2];
        let damping = rng.range(0.99935, 0.99955);
        let barrier = if rng.chance(0.4) {
            [rng.range(0.48, 0.62), rng.range(0.35, 0.65), rng.range(0.035, 0.075), 1.0]
        } else {
            [0.0; 4]
        };
        Self { palette, damping, barrier }
    }

    pub fn barrier_on(&self) -> bool {
        self.barrier[3] > 0.5
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// One impulse. `fired` so it is exactly one frame, whatever the
    /// frame times do to `age <= dt`.
    Single { fired: bool },
    /// Two sustained sources in phase: a two-slit fringe pattern.
    Pair { y2: f32, freq: f32 },
    /// A line source sweeping along y: a plane wave.
    Line,
}

#[derive(Debug, Clone, Copy)]
struct Event {
    kind: Kind,
    t0: f32,
    dur: f32,
    x: f32,
    y: f32,
}

/// The event choreography: mostly quiet, one deliberate event at a time.
/// Owns the random stream after [`Params`] has drawn its share.
pub struct Events {
    rng: Rng,
    elapsed: f32,
    next: f32,
    ev: Option<Event>,
}

impl Events {
    pub fn new(rng: Rng) -> Self {
        Self { rng, elapsed: 0.0, next: FIRST_EVENT, ev: None }
    }

    /// Advance by `dt` seconds and return this frame's two sources, each
    /// `[x, y, radius in texels, amplitude]` (zeros for none).
    pub fn tick(&mut self, dt: f32, barrier_on: bool) -> ([f32; 4], [f32; 4]) {
        self.elapsed += dt;
        let rng = &mut self.rng;
        if self.ev.is_none() && self.elapsed >= self.next {
            let r = rng.f32();
            let t0 = self.elapsed;
            self.ev = Some(if r < 0.42 {
                // A single large drop: one ring that crosses the tank and
                // reflects off both distant end walls.
                Event { kind: Kind::Single { fired: false }, t0, dur: 0.05, x: rng.range(0.15, 0.85), y: rng.range(0.2, 0.8) }
            } else if r < 0.75 {
                // Fringes are steady state, so this is a sustained drive.
                let y = rng.range(0.22, 0.42);
                let dur = rng.range(4.0, 7.0);
                let x = if barrier_on { rng.range(0.12, 0.24) } else { rng.range(0.18, 0.32) };
                let y2 = 1.0 - y + rng.range(-0.05, 0.05);
                let freq = rng.range(1.6, 2.6);
                Event { kind: Kind::Pair { y2, freq }, t0, dur, x, y }
            } else {
                let dur = rng.range(0.5, 0.8);
                Event { kind: Kind::Line, t0, dur, x: rng.range(0.08, 0.16), y: 0.0 }
            });
        }
        let (mut a, mut b) = ([0.0; 4], [0.0; 4]);
        let Some(ev) = &mut self.ev else { return (a, b) };
        let age = self.elapsed - ev.t0;
        if age > ev.dur {
            self.ev = None;
            self.next = self.elapsed + rng.range(6.0, 14.0);
            return (a, b);
        }
        match &mut ev.kind {
            Kind::Single { fired } => {
                if !*fired {
                    *fired = true;
                    a = [ev.x, ev.y, rng.range(12.0, 22.0), 0.6];
                }
            }
            Kind::Pair { y2, freq } => {
                let amp = 0.018 * (age * *freq * std::f32::consts::TAU).sin();
                a = [ev.x, ev.y, 5.0, amp];
                b = [ev.x, *y2, 5.0, amp];
            }
            Kind::Line => a = [ev.x, 0.06 + (age / ev.dur).min(1.0) * 0.88, 7.0, 0.10],
        }
        (a, b)
    }
}

/// This frame's dt: 0.016 on the first, then the caller's, capped at 0.1 so a
/// stall cannot throw the events or the sim forward.
fn frame_dt(first: bool, dt: f32) -> f32 {
    if first { FIRST_DT } else { dt.clamp(0.0, MAX_DT) }
}

/// The display shader as compiled: Electron's, with its `main` renamed and a
/// footer that decodes the colour it wrote for the canvas (sRGB) to the
/// linear the chain expects. The file on disk is generated and untouched.
fn display_source() -> String {
    // Electron drew these values straight to the canvas, seen as sRGB; decode
    // to linear and the chain's gamma gives the same picture back. Clamped
    // to 1 like Electron's RGBA8 canvas, so a bright value cannot overflow
    // the RGBA16F scene to Inf.
    const FOOTER: &str = "
void main() {
  waveTankDisplay();
  fragColor = vec4(pow(clamp(fragColor.rgb, 0.0, 1.0), vec3(2.2)), 1.0);
}
";
    DISPLAY_FRAG.replacen("void main()", "void waveTankDisplay()", 1) + FOOTER
}

// ------------------------------------------------------------------ GPU side

pub(crate) struct Programs {
    sim: glow::Program,
    display: glow::Program,
    /// For the sim passes, drawn outside the post chain, which binds its own.
    vao: glow::VertexArray,
}

static GPU: Lazy<Programs> = Lazy::new("Wave Tank");

pub(crate) unsafe fn setup(gl: &glow::Context) -> Result<Programs, String> {
    unsafe {
        let display_src = display_source();
        let [sim, display] = gl_saver::all_or_none(
            [
                &|| { gl_saver::fullscreen(gl, SIM_FRAG, "sim") },
                &|| { gl_saver::fullscreen(gl, &display_src, "display") },
            ],
            |p| gl.delete_program(p),
        )?;
        let vao = gl.create_vertex_array().inspect_err(|_| {
            gl.delete_program(sim);
            gl.delete_program(display);
        })?;
        Ok(Programs { sim, display, vao })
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
}

static SIM: Mutex<Option<Sim>> = Mutex::new(None);
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

// ----------------------------------------------------------------- the saver

pub struct WaveTank {
    params: Arc<Params>,
    events: Events,
    owner: u64,
    grid: (i32, i32),
    first: bool,
}

/// One frame, copied into the paint callback.
#[derive(Clone)]
struct Frame {
    params: Arc<Params>,
    owner: u64,
    grid: (i32, i32),
    steps: u32,
    src_a: [f32; 4],
    src_b: [f32; 4],
}

impl WaveTank {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let params = Params::new(&mut rng);
        Self {
            params: Arc::new(params),
            events: Events::new(rng),
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            grid: (0, 0),
            first: true,
        }
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, _time: f32, dt: f32) {
        // The grid follows the canvas in pixels; a change restarts the tank
        // flat (the render thread builds it), the events carry on.
        let px = rect.size() * painter.ctx().pixels_per_point();
        self.grid = grid(px.x.round() as i32, px.y.round() as i32);
        let dt = frame_dt(std::mem::take(&mut self.first), dt);
        let (src_a, src_b) = self.events.tick(dt, self.params.barrier_on());
        let frame = Frame { params: self.params.clone(), owner: self.owner, grid: self.grid, steps: steps(dt), src_a, src_b };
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
    shader_saver::render_flat(gl, viewport, |gl, w, h| {
        let sim = SIM.lock().unwrap();
        let Some(sim) = sim.as_ref() else { return false };
        unsafe {
            gl.use_program(Some(prog));
            // LINEAR for the display read only: the grid is coarser than the
            // canvas, and NEAREST showed hard cell blocks on the wall (#114).
            sampler(gl, 0, sim.state.read().tex, glow::LINEAR, false);
            let u = |name: &str| gl.get_uniform_location(prog, name);
            gl.uniform_1_i32(u("uState").as_ref(), 0);
            gl.uniform_2_f32(u("uResolution").as_ref(), w as f32, h as f32);
            gl.uniform_2_f32(u("uTexel").as_ref(), 1.0 / sim.grid.0 as f32, 1.0 / sim.grid.1 as f32);
            let [a, b, c] = f.params.palette;
            gl.uniform_3_f32(u("uPhase").as_ref(), a, b, c);
            gl.uniform_1_f32(u("uLumaScale").as_ref(), lum);
            let b = f.params.barrier;
            gl.uniform_4_f32(u("uBarrier").as_ref(), b[0], b[1], b[2], b[3]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.active_texture(glow::TEXTURE0);
        }
        true
    });
}

/// The substeps, outside the post chain. False when the tank could not be
/// set up.
unsafe fn simulate(gl: &glow::Context, progs: &Programs, f: &Frame) -> bool {
    unsafe {
        let mut slot = SIM.lock().unwrap();
        let (gw, gh) = f.grid;
        if slot.as_ref().is_none_or(|s| s.owner != f.owner || s.grid != f.grid) {
            if let Some(old) = slot.take() {
                old.state.free(gl);
            }
            // Starts flat; the first drop arrives within a second.
            let flat = vec![0.0f32; (gw * gh * 4) as usize];
            match PingPong::new(gl, gw, gh, &flat) {
                Ok(state) => *slot = Some(Sim { owner: f.owner, grid: f.grid, state }),
                Err(e) => {
                    log_error!("[Screensaver] Wave Tank: {e}");
                    return false;
                }
            }
        }
        let sim = slot.as_mut().unwrap();

        // egui leaves the scissor test on; the sim targets are not its.
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::FRAMEBUFFER_SRGB);
        gl.bind_vertex_array(Some(progs.vao));
        gl.viewport(0, 0, gw, gh);

        let prog = progs.sim;
        gl.use_program(Some(prog));
        let u = |name: &str| gl.get_uniform_location(prog, name);
        gl.uniform_1_i32(u("uState").as_ref(), 0);
        gl.uniform_2_f32(u("uTexel").as_ref(), 1.0 / gw as f32, 1.0 / gh as f32);
        gl.uniform_1_f32(u("uDamping").as_ref(), f.params.damping);
        let b = f.params.barrier;
        gl.uniform_4_f32(u("uBarrier").as_ref(), b[0], b[1], b[2], b[3]);
        let (src_a, src_b) = (u("uSrcA"), u("uSrcB"));
        for i in 0..f.steps {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(sim.state.write().fbo));
            // NEAREST, so the stencil reads exact neighbours, and CLAMP: the
            // tank has reflective walls, not a torus.
            sampler(gl, 0, sim.state.read().tex, glow::NEAREST, false);
            // Only the first substep injects, or a source would be applied
            // once per substep at several times its intended strength.
            let (a, b) = if i == 0 { (f.src_a, f.src_b) } else { ([0.0; 4], [0.0; 4]) };
            gl.uniform_4_f32(src_a.as_ref(), a[0], a[1], a[2], a[3]);
            gl.uniform_4_f32(src_b.as_ref(), b[0], b[1], b[2], b[3]);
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

    #[test]
    fn the_grid_keeps_the_canvas_shape_within_budget() {
        assert_eq!(grid(6000, 1200), (2048, 410));
        assert_eq!(grid(1920, 1080), (960, 540));
        assert_eq!(grid(100, 100), (64, 64));
    }

    #[test]
    fn substeps_follow_the_clock_within_bounds() {
        assert_eq!(steps(1.0 / 60.0), 4);
        assert_eq!(steps(1.0 / 120.0), 2);
        assert_eq!(steps(0.1), 6);
        assert_eq!(steps(0.001), 1);
    }

    #[test]
    fn params_stay_in_their_bands() {
        let mut on = 0;
        for seed in 1..=1000 {
            let p = Params::new(&mut Rng::new(seed));
            assert!((0.0..1.0).contains(&p.palette[0]));
            assert!((0.33..=0.53).contains(&p.palette[1]) && (0.67..=0.87).contains(&p.palette[2]), "{:?}", p.palette);
            assert!((0.99935..=0.99955).contains(&p.damping), "{}", p.damping);
            if p.barrier_on() {
                on += 1;
                let [x, y, h, w] = p.barrier;
                assert!((0.48..=0.62).contains(&x) && (0.35..=0.65).contains(&y) && (0.035..=0.075).contains(&h) && w == 1.0);
            } else {
                assert_eq!(p.barrier, [0.0; 4]);
            }
        }
        let frac = on as f32 / 1000.0;
        assert!(frac > 0.3 && frac < 0.5, "barrier on in {frac}");
    }

    fn tank(seed: u64) -> (Params, Events) {
        let mut rng = Rng::new(seed);
        let p = Params::new(&mut rng);
        (p, Events::new(rng))
    }

    /// Every tick's sources for `secs` at 60 fps.
    fn run(seed: u64, secs: f32) -> Vec<([f32; 4], [f32; 4])> {
        let (p, mut ev) = tank(seed);
        (0..(secs * 60.0) as usize).map(|_| ev.tick(1.0 / 60.0, p.barrier_on())).collect()
    }

    /// Which kind a source is, from its radius: only the single drop's is
    /// above 10, a pair's is 5 and a line's 7.
    fn kind_of(a: [f32; 4]) -> &'static str {
        match a[2] {
            z if z >= 12.0 => "single",
            5.0 => "pair",
            7.0 => "line",
            z => panic!("unknown radius {z}"),
        }
    }

    #[test]
    fn the_same_seed_is_the_same_tank() {
        let a = run(42, 60.0);
        assert_eq!(a.len(), 3600);
        assert_eq!(a, run(42, 60.0));
        assert_ne!(a, run(43, 60.0));
    }

    #[test]
    fn the_first_event_comes_within_a_fifth_of_a_second() {
        for seed in 1..=50 {
            let first = run(seed, 1.0).iter().position(|(a, _)| a[2] > 0.0).expect("an event");
            assert!(first as f32 / 60.0 <= 0.2, "seed {seed}: first event at tick {first}");
        }
    }

    #[test]
    fn events_are_spaced_and_every_kind_turns_up() {
        let mut kinds = std::collections::BTreeSet::new();
        for seed in 1..=50 {
            let ticks = run(seed, 120.0);
            let mut starts = Vec::new();
            for (i, (a, _)) in ticks.iter().enumerate() {
                if a[2] > 0.0 {
                    kinds.insert(kind_of(*a));
                    if i == 0 || ticks[i - 1].0[2] == 0.0 {
                        starts.push(i as f32 / 60.0);
                    }
                }
            }
            for w in starts.windows(2) {
                assert!(w[1] - w[0] >= 6.0, "seed {seed}: events {:.2}s apart", w[1] - w[0]);
            }
        }
        assert_eq!(kinds.len(), 3, "{kinds:?}");
    }

    #[test]
    fn a_single_drop_is_exactly_one_impulse_frame() {
        let mut checked = 0;
        for seed in 1..=50 {
            let ticks = run(seed, 1.0);
            let Some(first) = ticks.iter().find(|(a, _)| a[2] > 0.0) else { continue };
            if kind_of(first.0) != "single" {
                continue;
            }
            // The event lasts 0.05 s, three frames; one of them has the drop.
            assert_eq!(ticks.iter().filter(|(a, _)| a[2] > 0.0).count(), 1, "seed {seed}");
            assert_eq!(first.0[3], 0.6);
            assert!((12.0..=22.0).contains(&first.0[2]));
            assert_eq!(first.1, [0.0; 4], "a single has no second source");
            checked += 1;
        }
        assert!(checked >= 5, "only {checked} seeds opened with a single");
    }

    #[test]
    fn a_pair_drives_both_sources_in_phase_and_sources_stay_off_the_walls() {
        let mut pairs = 0;
        for seed in 1..=50 {
            for (a, b) in run(seed, 120.0) {
                if a[2] == 0.0 {
                    assert_eq!(b, [0.0; 4]);
                    continue;
                }
                assert!((0.08..=0.85).contains(&a[0]) && (0.06..=0.94).contains(&a[1]), "{a:?}");
                if kind_of(a) == "pair" {
                    pairs += 1;
                    assert_eq!((a[2], b[2]), (5.0, 5.0));
                    assert_eq!(a[3], b[3], "in phase");
                    assert!(a[3].abs() <= 0.018);
                    assert!((0.08..=0.85).contains(&b[0]) && (0.06..=0.94).contains(&b[1]), "{b:?}");
                } else {
                    assert_eq!(b, [0.0; 4]);
                }
            }
        }
        assert!(pairs > 100);
    }

    #[test]
    fn frame_dt_is_capped_and_the_first_frame_is_fixed() {
        assert_eq!(frame_dt(false, 5.0), 0.1);
        assert_eq!(frame_dt(true, 0.5), 0.016);
        assert_eq!(frame_dt(true, 0.0), 0.016);
        assert_eq!(frame_dt(false, -1.0), 0.0);
        assert_eq!(frame_dt(false, 1.0 / 60.0), 1.0 / 60.0);
        assert_eq!(steps(frame_dt(false, 5.0)), MAX_STEPS_PER_FRAME);
    }

    #[test]
    fn shaders_are_generated() {
        for (name, src) in [("sim", SIM_FRAG), ("display", DISPLAY_FRAG)] {
            gl_saver::assert_ported(name, src);
            assert!(src.contains("BARRIER_HALF_W"), "{name}: the wall constant is shared");
        }
    }

    #[test]
    fn the_display_decode_wraps_main_once() {
        let src = display_source();
        assert_eq!(src.matches("void waveTankDisplay()").count(), 1);
        assert_eq!(src.matches("void main()").count(), 1);
        assert!(src.contains("waveTankDisplay();") && src.contains("pow(clamp(fragColor.rgb, 0.0, 1.0), vec3(2.2))"));
        // The wrapper comes last, after the shader's own body.
        assert!(src.rfind("void main()").unwrap() > src.find("void waveTankDisplay()").unwrap());
        assert!(src.starts_with(DISPLAY_FRAG.split("void main()").next().unwrap()));
    }
}
