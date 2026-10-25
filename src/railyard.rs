// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Railyard (#38): a Truchet lattice read as railway track, with trains on
//! it. A model layout given depth, stylised rather than realistic.
//!
//! The simulation is `track.rs` (pure, tested): a quadtree of tiles, exact
//! port adjacency, and trains that navigate locally so the network can
//! re-tile under them. This file draws it, in the post chain's linear HDR
//! (ADR 0025), in two passes:
//!
//! 1. one fullscreen shader for the track: a per-cell tile texture (leaf
//!    size, layout, the layout it is dissolving from) says where the strands
//!    are, and the fragment works out sleepers at constant *arc* spacing,
//!    two rails and a ballast band. A focus falloff and a slow key light
//!    carry the composition, so the eye has somewhere to rest (ADR 0024).
//! 2. instanced quads for the cars: a shadow, the body with its lit window
//!    strip, and an additive headlight, from at most a few hundred cars.
//!
//! Sizes are in short-axis units: a wider canvas shows more track, not
//! bigger track (ADR 0026).

use std::f32::consts::TAU;
use std::sync::Arc;

use eframe::egui::{self, Rect};
use eframe::glow::{self, HasContext};

use crate::gl_saver::{self, Lazy, MAX_DT};
use crate::screensaver::Rng;
use crate::shader_saver::{self, Bloom};
use crate::track::{self, CAR_GAP, CAR_LEN, Sim, SimParams};
use crate::weather::{luminance_scale, point_scale};

const TRACK_FRAG: &str = include_str!("../shaders/railyard-track.frag");
const CAR_VERT: &str = include_str!("../shaders/railyard-car.vert");
const CAR_FRAG: &str = include_str!("../shaders/railyard-car.frag");

/// Instance capacity: 9 trains of 16 cars is 144, the rest is slack.
const MAX_CARS: usize = 256;
/// Floats per car: pose (x, y, angle, length) and style (hue, role, glow, rand).
const CAR_FLOATS: usize = 8;

/// Car width as a share of a fine cell: the track's ballast is 0.4 wide, and
/// a 1x1 tile's two arcs only clear each other by about that much.
const CAR_WIDTH: f32 = 0.25;
/// How far past a car's silhouette its quad reaches, in cells, for the shadow.
const CAR_MARGIN: f32 = 0.14;
/// The headlight's pool ahead of the head car, in cells: short enough to
/// stay on the track through a curve, where a longer one would cut across
/// other track.
const BEAM_LEN: f32 = 0.7;

pub(crate) struct Gpu {
    track: glow::Program,
    car: glow::Program,
    vao: glow::VertexArray,
    instances: glow::Buffer,
    tiles: glow::Texture,
    tiles_dim: (i32, i32),
}

pub(crate) static GPU: Lazy<Gpu> = Lazy::new("Railyard");

pub(crate) unsafe fn setup(gl: &glow::Context) -> Result<Gpu, String> {
    unsafe {
        let [track, car] = gl_saver::all_or_none(
            [
                &|| gl_saver::fullscreen(gl, TRACK_FRAG, "railyard track"),
                &|| shader_saver::compile(gl, CAR_VERT, CAR_FRAG).map_err(|e| format!("railyard cars: {e}")),
            ],
            |p| gl.delete_program(p),
        )?;
        let free = |gl: &glow::Context| {
            gl.delete_program(track);
            gl.delete_program(car);
        };
        let (vao, instances) = match cars_vao(gl, car) {
            Ok(v) => v,
            Err(e) => {
                free(gl);
                return Err(e);
            }
        };
        let tiles = match gl.create_texture() {
            Ok(t) => t,
            Err(e) => {
                free(gl);
                gl.delete_vertex_array(vao);
                gl.delete_buffer(instances);
                return Err(e);
            }
        };
        Ok(Gpu { track, car, vao, instances, tiles, tiles_dim: (0, 0) })
    }
}

/// A unit quad (`aCorner`) plus a per-instance pose and style buffer.
unsafe fn cars_vao(gl: &glow::Context, prog: glow::Program) -> Result<(glow::VertexArray, glow::Buffer), String> {
    unsafe {
        let corners: [f32; 12] = [-0.5, -0.5, 0.5, -0.5, -0.5, 0.5, 0.5, -0.5, 0.5, 0.5, -0.5, 0.5];
        let vao = gl.create_vertex_array()?;
        let corner_buf = gl.create_buffer().inspect_err(|_| gl.delete_vertex_array(vao))?;
        let instances = gl.create_buffer().inspect_err(|_| {
            gl.delete_vertex_array(vao);
            gl.delete_buffer(corner_buf);
        })?;
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(corner_buf));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(&corners), glow::STATIC_DRAW);
        if let Some(loc) = gl.get_attrib_location(prog, "aCorner") {
            gl.enable_vertex_attrib_array(loc);
            gl.vertex_attrib_pointer_f32(loc, 2, glow::FLOAT, false, 0, 0);
        }
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(instances));
        gl.buffer_data_size(glow::ARRAY_BUFFER, (MAX_CARS * CAR_FLOATS * 4) as i32, glow::DYNAMIC_DRAW);
        let stride = (CAR_FLOATS * 4) as i32;
        for (name, offset) in [("aPose", 0), ("aStyle", 16)] {
            if let Some(loc) = gl.get_attrib_location(prog, name) {
                gl.enable_vertex_attrib_array(loc);
                gl.vertex_attrib_pointer_f32(loc, 4, glow::FLOAT, false, stride, offset);
                gl.vertex_attrib_divisor(loc, 1);
            }
        }
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        // The corner buffer stays alive through the VAO's reference to it.
        gl.delete_buffer(corner_buf);
        Ok((vao, instances))
    }
}

pub fn failed() -> bool {
    GPU.failed()
}

pub fn warm(gl: &glow::Context) {
    GPU.warm(gl, setup);
}

/// What the ground and the track are made of, in linear light. Curated: a
/// free hue wheel gave muddy or toy-like yards, so each is a hand-picked
/// mood (ADR 0022).
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub ground: [f32; 3],
    pub ballast: [f32; 3],
    pub sleeper: [f32; 3],
    pub rail: [f32; 3],
}

pub const PALETTES: [Palette; 4] = [
    // Slate dusk: cool ground, grey stone.
    Palette { ground: [0.010, 0.017, 0.026], ballast: [0.085, 0.090, 0.100], sleeper: [0.052, 0.036, 0.028], rail: [0.62, 0.66, 0.72] },
    // Warm earth: a sun-baked yard.
    Palette { ground: [0.026, 0.019, 0.012], ballast: [0.115, 0.098, 0.082], sleeper: [0.060, 0.038, 0.024], rail: [0.66, 0.60, 0.54] },
    // Green verge: a country line.
    Palette { ground: [0.010, 0.024, 0.014], ballast: [0.082, 0.092, 0.078], sleeper: [0.056, 0.040, 0.026], rail: [0.60, 0.66, 0.62] },
    // Night blue: the darkest, the headlights do the most.
    Palette { ground: [0.006, 0.011, 0.028], ballast: [0.062, 0.072, 0.104], sleeper: [0.044, 0.036, 0.042], rail: [0.52, 0.62, 0.80] },
];

/// The look drawn once per activation, on top of the simulation's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub palette: usize,
    /// Key light: a pool that drifts across the wall in 70-170 s, a change
    /// of composition rather than a moving object (as Metaballs' lamp).
    pub key_fx: f32,
    pub key_fy: f32,
    pub key_px: f32,
    pub key_py: f32,
    /// Phases of the slow dimming that lets whole stretches rest.
    pub mask: [f32; 4],
}

impl Look {
    pub fn new(rng: &mut Rng) -> Self {
        Self {
            palette: rng.int(0, PALETTES.len() as u32 - 1) as usize,
            key_fx: rng.range(0.006, 0.014),
            key_fy: rng.range(0.009, 0.019),
            key_px: rng.phase(),
            key_py: rng.phase(),
            mask: [rng.phase(), rng.phase(), rng.phase(), rng.phase()],
        }
    }
}

pub struct Railyard {
    sim_params: SimParams,
    look: Look,
    sim_seed: u64,
    sim: Option<Sim>,
    aspect: f32,
    frames: u32,
}

/// One frame's data, shared into the paint callback.
struct Frame {
    time: f32,
    grid: (usize, usize),
    /// World units per fine cell.
    cell: f32,
    cars: Vec<f32>,
    /// The tile texture, when it changed.
    tiles: Option<Vec<u8>>,
    look: Look,
    key: [f32; 2],
    half_w: f32,
}

impl Railyard {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let sim_params = SimParams::new(&mut rng);
        let look = Look::new(&mut rng);
        let sim_seed = rng.next_u64();
        let yard = Self { sim_params, look, sim_seed, sim: None, aspect: 0.0, frames: 0 };
        crate::filelog::log_info!("[Screensaver] Railyard: {}", yard.describe());
        yard
    }

    /// The seed-derived choices, for the HUD and the log.
    pub fn describe(&self) -> String {
        let p = &self.sim_params;
        format!("{:.1} rows, {} trains, palette {}", p.fine_rows, p.trains, self.look.palette)
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, _time: f32, dt: f32) {
        // Re-seed on a material aspect change (a resized window), not on a
        // one-pixel one: the grid is sized to the canvas.
        let a = gl_saver::aspect(rect.width(), rect.height());
        if self.sim.is_none() || (a - self.aspect).abs() / self.aspect.max(0.01) > 0.08 {
            self.aspect = a;
            self.sim = Some(Sim::new(self.sim_params, a, self.sim_seed));
        }
        let sim = self.sim.as_mut().expect("built above");
        sim.step(dt.min(MAX_DT));
        self.frames = self.frames.wrapping_add(1);

        let cell = 1.0 / self.sim_params.fine_rows;
        let (fx, fy) = (sim.lat.fx as f32, sim.lat.fy as f32);
        let mut cars = Vec::with_capacity(MAX_CARS * CAR_FLOATS);
        'trains: for (ti, t) in sim.trains.iter().enumerate() {
            let poses = track::car_poses(t, &sim.lat, CAR_LEN, CAR_GAP);
            let n = poses.len();
            for (ci, (p, angle)) in poses.into_iter().enumerate() {
                if cars.len() >= MAX_CARS * CAR_FLOATS {
                    break 'trains;
                }
                let role = match (ci, n) {
                    (_, 1) => 3.0,
                    (0, _) => 1.0,
                    (c, n) if c == n - 1 => 2.0,
                    _ => 0.0,
                };
                // A stable per-car random, for window and paint variation.
                let rand = ((ti * 31 + ci * 17) as f32 * 0.618_034).fract();
                cars.extend_from_slice(&[
                    (p.x - fx / 2.0) * cell, (p.y - fy / 2.0) * cell, angle, CAR_LEN * cell,
                    t.hue, role, 0.0, rand,
                ]);
            }
        }
        let tiles = (sim.tiles_dirty() || self.frames % 240 == 1).then(|| sim.tile_bytes());
        let time = sim.time;
        let l = &self.look;
        let half_w = 0.5 * self.aspect;
        let frame = Arc::new(Frame {
            time,
            grid: (sim.lat.fx, sim.lat.fy),
            cell,
            cars,
            tiles,
            look: *l,
            key: [(TAU * l.key_fx * time + l.key_px).sin() * half_w * 0.75,
                  (TAU * l.key_fy * time + l.key_py).cos() * 0.22],
            half_w,
        });
        let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
            let v = info.viewport_in_pixels();
            draw(painter.gl(), [v.left_px, v.from_bottom_px, v.width_px, v.height_px], &frame);
        });
        painter.add(egui::PaintCallback { rect, callback: Arc::new(cb) });
    }
}

/// Bloom on the lamps and lit windows, above the track and the paint.
pub fn bloom(lum: f32) -> Bloom {
    Bloom { threshold: 1.25 * lum, knee: 0.45, intensity: 0.45, radius: 0.8 }
}

fn draw(gl: &glow::Context, viewport: [i32; 4], f: &Frame) {
    let lum = luminance_scale(viewport[2], viewport[3]);
    shader_saver::render(gl, viewport, &bloom(lum), 1.0, |gl, w, h| {
        GPU.with(gl, setup, |gpu| unsafe {
            upload_tiles(gl, gpu, f);
            let pal = PALETTES[f.look.palette];

            // Pass 1: the track, opaque, which is also the clear.
            let p = gpu.track;
            gl.use_program(Some(p));
            let u = |name: &str| gl.get_uniform_location(p, name);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(gpu.tiles));
            gl.uniform_1_i32(u("uTile").as_ref(), 0);
            gl.uniform_3_f32(u("iResolution").as_ref(), w as f32, h as f32, 1.0);
            gl.uniform_2_f32(u("uGrid").as_ref(), f.grid.0 as f32, f.grid.1 as f32);
            gl.uniform_2_f32(u("uKey").as_ref(), f.key[0], f.key[1]);
            gl.uniform_4_f32_slice(u("uPhase").as_ref(), &f.look.mask);
            for (name, c) in [("uGround", pal.ground), ("uBallast", pal.ballast), ("uSleeper", pal.sleeper), ("uRail", pal.rail)] {
                gl.uniform_3_f32(u(name).as_ref(), c[0], c[1], c[2]);
            }
            gl_saver::floats(gl, p, &[
                ("iTime", f.time), ("uCell", f.cell), ("uLum", lum), ("uHalfW", f.half_w),
                ("uPxScale", point_scale(w, h, 1.0)),
            ]);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            // Pass 2: the cars, premultiplied, in three draws: shadows
            // first, so no shadow lands on a neighbouring body, then the
            // bodies, then the additive headlights.
            let count = (f.cars.len() / CAR_FLOATS) as i32;
            if count > 0 {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(gpu.instances));
                gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, bytemuck::cast_slice(&f.cars));
                gl.bind_buffer(glow::ARRAY_BUFFER, None);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                let c = gpu.car;
                gl.use_program(Some(c));
                let u = |name: &str| gl.get_uniform_location(c, name);
                gl.bind_vertex_array(Some(gpu.vao));
                gl_saver::floats(gl, c, &[
                    ("uAspect", gl_saver::aspect(w as f32, h as f32)),
                    ("uWidth", CAR_WIDTH * f.cell), ("uMargin", CAR_MARGIN * f.cell),
                    ("uBeam", BEAM_LEN * f.cell), ("uCell", f.cell), ("uLum", lum),
                ]);
                for pass in 0..3 {
                    gl.uniform_1_i32(u("uPass").as_ref(), pass);
                    gl.draw_arrays_instanced(glow::TRIANGLES, 0, 6, count);
                }
                gl.bind_vertex_array(None);
                gl.disable(glow::BLEND);
            }
        })
        .is_some()
    });
}

/// Send the tile texture when it changed: allocated when the grid's size
/// changes, then only written into. NEAREST and clamped, because it is a
/// table addressed by `texelFetch`, not an image.
unsafe fn upload_tiles(gl: &glow::Context, gpu: &mut Gpu, f: &Frame) {
    unsafe {
        let dim = (f.grid.0 as i32, f.grid.1 as i32);
        if gpu.tiles_dim != dim {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(gpu.tiles));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, dim.0, dim.1, 0, glow::RGBA,
                glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(f.tiles.as_deref()));
            for (p, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
            }
            gpu.tiles_dim = dim;
        } else if let Some(bytes) = f.tiles.as_deref() {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(gpu.tiles));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, dim.0, dim.1, glow::RGBA, glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(bytes)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shaders_are_beams_own() {
        for (name, src) in [("track", TRACK_FRAG), ("car.vert", CAR_VERT), ("car.frag", CAR_FRAG)] {
            assert!(src.starts_with("// Beam's own shader (#38)"), "{name}: no ownership banner");
            assert_eq!(src.lines().nth(1), Some("#version 330 core"), "{name}");
            assert!(src.contains("void main()"), "{name}");
            assert!(!src.contains("300 es"), "{name}");
        }
    }

    #[test]
    fn the_instance_layout_matches_the_vertex_shader() {
        assert_eq!(CAR_FLOATS, 8, "aPose and aStyle are a vec4 each");
        assert!(CAR_VERT.contains("in vec4 aPose;") && CAR_VERT.contains("in vec4 aStyle;"));
    }

    #[test]
    fn the_look_stays_in_its_bands() {
        for seed in 1..2000 {
            let l = Look::new(&mut Rng::new(seed));
            assert!(l.palette < PALETTES.len());
            assert!((0.006..0.014).contains(&l.key_fx) && (0.009..0.019).contains(&l.key_fy));
        }
    }

    #[test]
    fn a_car_fits_the_narrowest_gap() {
        // Two arcs of a 1x1 tile are 0.414 cells apart at their closest; a
        // car plus the ballast either side of its rails must not reach the
        // other track, and a car is wider than its own rails.
        const { assert!(CAR_WIDTH < 0.30) };
        const { assert!(CAR_LEN < 0.5, "a longer car would cut the tightest curve") };
        const { assert!(BEAM_LEN <= 0.8, "a headlight longer than this leaves the track on a curve") };
    }

    #[test]
    fn the_same_seed_is_the_same_yard() {
        let (a, b) = (Railyard::new(7), Railyard::new(7));
        assert_eq!(a.look, b.look);
        assert_eq!(a.describe(), b.describe());
        assert_ne!(Railyard::new(8).look, a.look);
    }
}
