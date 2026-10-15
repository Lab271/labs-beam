// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Plumbing shared by the savers that draw their own passes (issue #10):
//! Voronoi, Metaballs, Starfield Warp and Reaction Diffusion. Their GLSL is
//! the Electron app's, generated into `shaders/` by `extract.mjs`; what was
//! JS orchestration around it is Rust in each saver's module.
//!
//! Each saver keeps its compiled programs in a [`Lazy`] for the life of the
//! GL context (compiled on first use or ahead of time by `warm`), and renders
//! through the shared HDR post chain (`shader_saver::render`), so all of them
//! emit linear HDR and get the same bloom, ACES and dither (ADR 0025).

use std::sync::Mutex;

use eframe::glow::{self, HasContext};

use crate::filelog::{log_error, log_info};

/// The JS savers' frame delta cap, gl-base.js `MAX_DT`: a hitch of a second
/// must not throw a simulation forward by a second.
pub const MAX_DT: f32 = 0.05;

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

/// Every complete program `extract.mjs` writes: the generated banner, then
/// the desktop header in place of `#version 300 es` + `precision`.
#[cfg(test)]
pub fn assert_generated(name: &str, src: &str) {
    assert!(src.starts_with("// GENERATED from labs-input-viewer's "), "{name}: not generated");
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
