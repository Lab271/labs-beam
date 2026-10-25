// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Plumbing shared by the savers that draw their own passes (issue #10):
//! Voronoi, Metaballs, Starfield Warp, Reaction Diffusion, Wave Tank and
//! Strange Attractor, and Railyard (#38), whose shaders are Beam's own. The
//! others' GLSL is
//! the Electron app's, ported into `shaders/`, and Beam's own source since #10; what was
//! JS orchestration around it is Rust in each saver's module.
//!
//! Each saver keeps its compiled programs in a [`Lazy`] for the life of the
//! GL context (compiled on first use or ahead of time by `warm`), and renders
//! through the shared HDR post chain (`shader_saver::render`), so all of them
//! emit linear HDR and get the same bloom, ACES and dither (ADR 0025). Wave
//! Tank is the exception that keeps Electron's look (`shader_saver::render_flat`).
//! Ping-pong state ([`PingPong`], [`float_target`], [`sampler`]) lives here for
//! the savers that simulate on the GPU.

use std::sync::Mutex;

use eframe::glow::{self, HasContext};

use crate::filelog::{log_error, log_info};

/// The JS savers' frame delta cap, gl-base.js `MAX_DT`: a hitch of a second
/// must not throw a simulation forward by a second.
pub const MAX_DT: f32 = 0.05;

/// gl-base.js `particleSide`: the side of a square particle texture for a
/// canvas of `w` x `h` pixels. Scales with canvas area, in steps of 8, never
/// below `base` (the count tuned at 1080p) and never above `cap`, which bounds
/// the worst-case GPU cost.
pub fn particle_side(w: i32, h: i32, base: i32, cap: i32) -> i32 {
    let ratio = f64::from(w.max(1)) * f64::from(h.max(1)) / (1920.0 * 1080.0);
    if ratio <= 1.0 {
        return base;
    }
    let scaled = ((f64::from(base) * ratio.sqrt() / 8.0).round() * 8.0) as i32;
    cap.min(base.max(scaled))
}

/// gl-base.js `fadeAlphaForHalfLife`: the alpha of a black fade quad that
/// halves a trail every `half_life` seconds of wall clock, whatever the frame
/// rate. A half life of zero (or less) clears at once.
pub fn fade_alpha(dt: f32, half_life: f32) -> f32 {
    if half_life.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return 1.0;
    }
    let keep = 2f32.powf(-dt.max(0.0) / half_life);
    (1.0 - keep).clamp(0.0, 1.0)
}

enum Slot<T> {
    Uninit,
    Ready(T),
    Failed,
}

/// One saver's GPU objects, built once per GL context.
pub struct Lazy<T> {
    name: &'static str,
    slot: Mutex<Slot<T>>,
}

impl<T> Lazy<T> {
    pub const fn new(name: &'static str) -> Self {
        Self { name, slot: Mutex::new(Slot::Uninit) }
    }

    /// Whether the saver cannot run here, so the caller falls back to the
    /// DVD logo as registry.js does.
    pub fn failed(&self) -> bool {
        matches!(*self.slot.lock().unwrap(), Slot::Failed) || crate::shader_saver::post_failed()
    }

    /// Build the objects if that has not happened yet, then hand them to
    /// `f`. None once setup has failed.
    pub fn with<R>(&self, gl: &glow::Context, setup: unsafe fn(&glow::Context) -> Result<T, String>,
        f: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut slot = self.slot.lock().unwrap();
        if let Slot::Uninit = *slot {
            let started = std::time::Instant::now();
            *slot = match unsafe { setup(gl) } {
                Ok(t) => {
                    log_info!("[Screensaver] {} compiled in {} ms", self.name, started.elapsed().as_millis());
                    Slot::Ready(t)
                }
                Err(e) => {
                    log_error!("[Screensaver] {} failed to compile, falling back: {e}", self.name);
                    Slot::Failed
                }
            };
        }
        match &mut *slot {
            Slot::Ready(t) => Some(f(t)),
            _ => None,
        }
    }

    /// Compile ahead of the first activation; see `shader_saver::warm`.
    pub fn warm(&self, gl: &glow::Context, setup: unsafe fn(&glow::Context) -> Result<T, String>) {
        self.with(gl, setup, |_| ());
    }
}

/// A fragment-only program over the post chain's fullscreen triangle.
pub unsafe fn fullscreen(gl: &glow::Context, frag: &str, what: &str) -> Result<glow::Program, String> {
    unsafe { crate::shader_saver::compile(gl, crate::shader_saver::VERTEX, frag).map_err(|e| format!("{what}: {e}")) }
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub(crate) fbo: glow::Framebuffer,
    pub(crate) tex: glow::Texture,
}

/// gl-base.js `createFloatTarget`: RGBA32F, NEAREST, for state that must
/// round-trip exactly. Each pass sets the filter and wrap it needs.
pub(crate) unsafe fn float_target(gl: &glow::Context, w: i32, h: i32, data: Option<&[f32]>) -> Result<Target, String> {
    unsafe {
        let tex = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA32F as i32, w, h, 0, glow::RGBA, glow::FLOAT,
            glow::PixelUnpackData::Slice(data.map(bytemuck::cast_slice)));
        for (p, v) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
            (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
        }
        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            gl.delete_texture(tex);
            return Err(format!("float target incomplete: 0x{status:x}"));
        }
        Ok(Target { fbo, tex })
    }
}

/// gl-base.js `createPingPong`: read one, write the other, swap.
pub(crate) struct PingPong {
    targets: [Target; 2],
    read: usize,
}

impl PingPong {
    pub(crate) unsafe fn new(gl: &glow::Context, w: i32, h: i32, seed: &[f32]) -> Result<Self, String> {
        unsafe {
            let a = float_target(gl, w, h, Some(seed))?;
            let b = float_target(gl, w, h, None).inspect_err(|_| free(gl, a))?;
            Ok(Self { targets: [a, b], read: 0 })
        }
    }
    pub(crate) fn read(&self) -> Target {
        self.targets[self.read]
    }
    pub(crate) fn write(&self) -> Target {
        self.targets[1 - self.read]
    }
    pub(crate) fn swap(&mut self) {
        self.read = 1 - self.read;
    }
    pub(crate) unsafe fn free(&self, gl: &glow::Context) {
        unsafe {
            for t in self.targets {
                free(gl, t);
            }
        }
    }
}

pub(crate) unsafe fn free(gl: &glow::Context, t: Target) {
    unsafe {
        gl.delete_framebuffer(t.fbo);
        gl.delete_texture(t.tex);
    }
}

/// Bind `tex` on `unit` with one filter for both min and mag, and either
/// REPEAT or CLAMP_TO_EDGE wrapping: each pass asserts what it needs, since
/// the display pass reuses the sim's textures with another filter.
pub(crate) unsafe fn sampler(gl: &glow::Context, unit: u32, tex: glow::Texture, filter: u32, repeat: bool) {
    unsafe {
        gl.active_texture(glow::TEXTURE0 + unit);
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
        let wrap = if repeat { glow::REPEAT } else { glow::CLAMP_TO_EDGE };
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap as i32);
    }
}

/// Run `steps` in order; if one fails, `free` the ones already built
/// (newest first) and return its error. A saver that fails half-way
/// through setup leaves nothing behind on the GL context.
pub fn all_or_none<T: Copy, const N: usize>(
    steps: [&dyn Fn() -> Result<T, String>; N],
    free: impl Fn(T),
) -> Result<[T; N], String> {
    let mut built = Vec::with_capacity(N);
    for step in steps {
        match step() {
            Ok(t) => built.push(t),
            Err(e) => {
                for t in built.into_iter().rev() {
                    free(t);
                }
                return Err(e);
            }
        }
    }
    Ok(std::array::from_fn(|i| built[i]))
}

/// glsl-lib.js `createInstancedQuads`: a unit quad as two triangles,
/// `aCorner` per vertex, for `draw_arrays_instanced(TRIANGLES, 0, 6, n)`.
pub unsafe fn instanced_quads(gl: &glow::Context, prog: glow::Program) -> Result<glow::VertexArray, String> {
    unsafe {
        let corners: [f32; 12] = [-0.5, -0.5, 0.5, -0.5, -0.5, 0.5, 0.5, -0.5, 0.5, 0.5, -0.5, 0.5];
        let vao = gl.create_vertex_array()?;
        let vbo = gl.create_buffer().inspect_err(|_| gl.delete_vertex_array(vao))?;
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(&corners), glow::STATIC_DRAW);
        if let Some(loc) = gl.get_attrib_location(prog, "aCorner") {
            gl.enable_vertex_attrib_array(loc);
            gl.vertex_attrib_pointer_f32(loc, 2, glow::FLOAT, false, 0, 0);
        }
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        Ok(vao)
    }
}

/// Set float uniforms by name on the bound program.
pub unsafe fn floats(gl: &glow::Context, prog: glow::Program, values: &[(&str, f32)]) {
    unsafe {
        for (name, v) in values {
            gl.uniform_1_f32(gl.get_uniform_location(prog, name).as_ref(), *v);
        }
    }
}

/// glsl-lib.js `canvasAspect`, guarded against an empty rect.
pub fn aspect(w: f32, h: f32) -> f32 {
    w.max(1.0) / h.max(1.0)
}

/// Every ported program: the provenance banner, then
/// the desktop header in place of `#version 300 es` + `precision`.
#[cfg(test)]
pub fn assert_ported(name: &str, src: &str) {
    assert!(src.starts_with("// Ported from labs-input-viewer's "), "{name}: no provenance banner");
    assert_eq!(src.lines().nth(1), Some("#version 330 core"), "{name}");
    assert!(src.contains("void main()"), "{name}");
    assert!(!src.contains("${"), "{name}: an unevaluated template");
    assert!(!src.contains("300 es"), "{name}: still GLSL ES");
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::all_or_none;

    #[test]
    fn all_or_none_frees_what_was_built_when_a_step_fails() {
        let freed = RefCell::new(Vec::new());
        let ran_after = Cell::new(0);
        let r = all_or_none(
            [
                &|| Ok(1),
                &|| Ok(2),
                &|| Err("third".to_string()),
                &|| {
                    ran_after.set(ran_after.get() + 1);
                    Ok(4)
                },
            ],
            |t| freed.borrow_mut().push(t),
        );
        assert_eq!(r, Err("third".to_string()));
        assert_eq!(*freed.borrow(), vec![2, 1]);
        assert_eq!(ran_after.get(), 0, "later steps never ran");
    }

    #[test]
    fn all_or_none_frees_nothing_on_success() {
        let freed = RefCell::new(Vec::new());
        let r = all_or_none([&|| Ok(1), &|| Ok(2), &|| Ok(3)], |t| freed.borrow_mut().push(t));
        assert_eq!(r, Ok([1, 2, 3]));
        assert!(freed.borrow().is_empty());
    }
}
