// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! YUY2 to RGB on the GPU.
//!
//! The wall's Elgato cards deliver 3840x2160 only as YUY2. Converted on one
//! CPU core that took ~49 ms a frame on the wall's Threadripper, capping
//! capture at ~12 fps (measured 2026-10-12). Chromium never pays that: it
//! hands the GPU the card's own bytes. So does this.
//!
//! Each frame: the packed bytes are uploaded, through a pixel buffer object,
//! as a half-width RGBA8 texture -- one texel per pixel pair, `Y0 U Y1 V` --
//! and a fullscreen pass writes the full-size RGBA8 texture egui draws, then
//! as many mip levels as the picture is drawn small (trilinear, ADR 0018;
//! `mip_levels`). Half the bytes cross the bus compared with uploading RGBA,
//! and the CPU does nothing per pixel.
//!
//! The textures are per device and registered with egui once, so a reopen or
//! a new frame size reuses them rather than leaking registrations.
//!
//! Runs from `App::ui`, where eframe's GL context is current and egui has not
//! yet painted; the state touched here is put back to what egui expects.

use eframe::egui;
use eframe::glow::{self, HasContext};

const VERTEX: &str = "#version 330 core
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}";

/// BT.709 limited range. `yuv::ycbcr_to_rgb` is the same formula on the CPU,
/// where it has unit tests.
const FRAGMENT: &str = "#version 330 core
uniform sampler2D uPacked;
out vec4 outColor;
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy);
  vec4 t = texelFetch(uPacked, ivec2(p.x >> 1, p.y), 0);
  float y = ((p.x & 1) == 0) ? t.r : t.b;
  float Y = (y * 255.0 - 16.0) / 219.0;
  float cb = (t.g * 255.0 - 128.0) / 224.0;
  float cr = (t.a * 255.0 - 128.0) / 224.0;
  vec3 rgb = vec3(Y + 1.5748 * cr, Y - 0.1873 * cb - 0.4681 * cr, Y + 1.8556 * cb);
  outColor = vec4(clamp(rgb, 0.0, 1.0), 1.0);
}";

/// The conversion program, shared by every device.
pub struct Converter {
    program: glow::Program,
    vao: glow::VertexArray,
    fbo: glow::Framebuffer,
    u_packed: Option<glow::UniformLocation>,
}

impl Converter {
    /// # Safety
    /// `gl` must be the current context.
    pub unsafe fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let program = gl.create_program()?;
            let mut shaders = Vec::new();
            for (kind, src) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                let sh = gl.create_shader(kind)?;
                gl.shader_source(sh, src);
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) {
                    return Err(gl.get_shader_info_log(sh));
                }
                gl.attach_shader(program, sh);
                shaders.push(sh);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            for sh in shaders {
                gl.detach_shader(program, sh);
                gl.delete_shader(sh);
            }
            Ok(Self {
                u_packed: gl.get_uniform_location(program, "uPacked"),
                program,
                vao: gl.create_vertex_array()?,
                fbo: gl.create_framebuffer()?,
            })
        }
    }
}

/// Mip levels below the full-size picture that drawing it at `scale` (screen
/// pixels per texel, the smallest it is drawn at) needs.
///
/// Trilinear filtering reads level `log2(1/scale)`, so that many levels are
/// enough and the rest of the chain is never sampled. Near 1:1 none are
/// needed: bilinear still touches every texel there, and trilinear would
/// read level 0 almost only. Past that they are: ADR 0018 measured moiré on
/// 1px line pairs at the wall's 1.8x reduction (3840x2160 on a 1200 px tall
/// half, `scale` 0.56), which is exactly the wall's case -- so on the wall
/// this saves only the levels below the first, about a quarter of the work.
pub fn mip_levels(scale: f32) -> u32 {
    if !scale.is_finite() || scale <= 0.0 {
        return MAX_LEVELS;
    }
    if scale >= NO_MIPS_ABOVE {
        return 0;
    }
    ((1.0 / scale).log2().ceil() as u32).clamp(1, MAX_LEVELS)
}

/// Down to here, a picture draws from the full-size level alone: at most
/// ~15% of level 1 would be blended in by trilinear filtering (lod 0.15).
pub const NO_MIPS_ABOVE: f32 = 0.9;
/// A 4096-texel edge down to one texel.
pub const MAX_LEVELS: u32 = 12;

/// What one upload cost, for `--hud`.
#[derive(Debug, Clone, Copy, Default)]
pub struct UploadCost {
    /// On this thread: mapping, copying into the buffer, issuing the calls.
    pub cpu: std::time::Duration,
    /// On the GPU, upload through mipmaps, from a timer query. Read back a
    /// frame or more later, so `None` most frames.
    pub gpu_ms: Option<f32>,
}

/// One device's textures: the packed upload and the converted picture.
pub struct GpuTexture {
    packed: glow::Texture,
    rgba: glow::Texture,
    /// The frame is copied into this and the texture filled from it, so the
    /// transfer to the GPU is the driver's DMA rather than a copy the driver
    /// makes on this thread before `tex_sub_image_2d` returns (#7). None:
    /// upload straight from the frame's memory (`BEAM_PBO=0`, or creation
    /// failed).
    pbo: Option<glow::Buffer>,
    /// GPU time of one update, in flight until its result is available.
    query: Option<glow::Query>,
    query_pending: bool,
    /// Mip levels below level 0 that are currently generated and sampled.
    levels: u32,
    /// What egui paints with.
    pub id: egui::TextureId,
    pub size: [usize; 2],
}

impl GpuTexture {
    /// # Safety
    /// `gl` must be the current context.
    pub unsafe fn new(gl: &glow::Context, frame: &mut eframe::Frame) -> Result<Self, String> {
        unsafe {
            let packed = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(packed));
            // texelFetch reads exact texels; no filtering on the packed data.
            for (p, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
            }
            let rgba = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(rgba));
            for (p, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
            }
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, MAX_LEVELS as i32);
            gl.bind_texture(glow::TEXTURE_2D, None);
            let id = frame.register_native_glow_texture(rgba);
            let pbo = if pbo_enabled() { gl.create_buffer().ok() } else { None };
            Ok(Self { packed, rgba, pbo, query: gl.create_query().ok(), query_pending: false, levels: MAX_LEVELS, id, size: [0, 0] })
        }
    }

    unsafe fn allocate(&mut self, gl: &glow::Context, w: usize, h: usize) {
        unsafe {
            let (w, h) = (w as i32, h as i32);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.packed));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w / 2, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.rgba));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    /// Mip levels currently generated below the full-size picture.
    pub fn levels(&self) -> u32 {
        self.levels
    }

    /// Sample `levels` mip levels from now on. With none, the filter is
    /// plain bilinear, so levels left over from older frames are never read.
    unsafe fn set_levels(&mut self, gl: &glow::Context, levels: u32) {
        unsafe {
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, levels as i32);
            let min = if levels == 0 { glow::LINEAR } else { glow::LINEAR_MIPMAP_LINEAR };
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, min as i32);
        }
        self.levels = levels;
    }

    /// Make sure at least `levels` mip levels exist, without a new frame: a
    /// frozen picture drawn smaller after a layout change, or a picker tile
    /// showing a texture last uploaded for the full-size view.
    ///
    /// # Safety
    /// `gl` must be the current context.
    pub unsafe fn ensure_levels(&mut self, gl: &glow::Context, levels: u32) {
        if self.size == [0, 0] || levels <= self.levels {
            return;
        }
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.rgba));
            self.set_levels(gl, levels);
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    /// Upload one YUY2 frame and convert it, with `levels` mip levels below
    /// it (`mip_levels`). Width must be even.
    ///
    /// # Safety
    /// `gl` must be the current context.
    pub unsafe fn update(&mut self, gl: &glow::Context, conv: &Converter, yuyv: &[u8], w: usize, h: usize, levels: u32) -> UploadCost {
        let t0 = std::time::Instant::now();
        let mut cost = UploadCost::default();
        unsafe {
            if self.size != [w, h] {
                self.allocate(gl, w, h);
                self.size = [w, h];
            }
            let (wi, hi) = (w as i32, h as i32);
            let len = w * h * 2;

            if let Some(q) = self.query {
                if self.query_pending && query_u64(gl, q, glow::QUERY_RESULT_AVAILABLE) != 0 {
                    cost.gpu_ms = Some(query_u64(gl, q, glow::QUERY_RESULT) as f32 / 1e6);
                    self.query_pending = false;
                }
                if !self.query_pending {
                    gl.begin_query(glow::TIME_ELAPSED, q);
                }
            }

            // Upload. Rows are w*2 bytes, a multiple of 4, so the default
            // alignment is right; reset anyway in case egui left it at 1.
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.packed));
            let mut uploaded = false;
            if let Some(pbo) = self.pbo {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(pbo));
                // Orphan last frame's storage: the GPU may still be reading
                // it, and this must not wait for that.
                gl.buffer_data_size(glow::PIXEL_UNPACK_BUFFER, len as i32, glow::STREAM_DRAW);
                let dst = gl.map_buffer_range(glow::PIXEL_UNPACK_BUFFER, 0, len as i32, glow::MAP_WRITE_BIT | glow::MAP_INVALIDATE_BUFFER_BIT);
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(yuyv.as_ptr(), dst, len);
                    // glUnmapBuffer returns GL_FALSE if the store was lost
                    // while mapped (a display mode change, say), but glow
                    // drops that value and its raw function table is
                    // private, so it cannot be checked here. The cost is at
                    // most one bad frame: the next one is written afresh.
                    gl.unmap_buffer(glow::PIXEL_UNPACK_BUFFER);
                    gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, wi / 2, hi, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::BufferOffset(0));
                    uploaded = true;
                }
                // Unbound before anything else uploads: egui's own texture
                // uploads read client memory, and with a buffer bound they
                // would be taken as offsets into it.
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            }
            if !uploaded {
                gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, wi / 2, hi, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&yuyv[..len])));
            }

            // Convert into the picture egui draws. Row y of the output comes
            // from row y of the input, so the orientation is unchanged.
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(conv.fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(self.rgba), 0);
            gl.viewport(0, 0, wi, hi);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            gl.use_program(Some(conv.program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.packed));
            gl.uniform_1_i32(conv.u_packed.as_ref(), 0);
            gl.bind_vertex_array(Some(conv.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            // Mipmaps, as many as the picture is drawn small (ADR 0018).
            gl.bind_texture(glow::TEXTURE_2D, Some(self.rgba));
            if levels != self.levels {
                self.set_levels(gl, levels);
            }
            if levels > 0 {
                gl.generate_mipmap(glow::TEXTURE_2D);
            }

            if self.query.is_some() && !self.query_pending {
                gl.end_query(glow::TIME_ELAPSED);
                self.query_pending = true;
            }

            // Back to what egui expects to find.
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        cost.cpu = t0.elapsed();
        cost
    }
}

/// `glGetQueryObjectui64v` (core since GL 3.3). glow's own query getters pick
/// the core function only when a GL 4.5 one is loaded and otherwise call an
/// EXT variant, which panics on macOS's GL 4.1; `_with_offset` checks the
/// right function, and with no query buffer bound the "offset" is where the
/// value is written.
///
/// # Safety
/// `gl` must be the current context, with no `QUERY_BUFFER` bound (egui binds
/// none).
pub(crate) unsafe fn query_u64(gl: &glow::Context, q: glow::Query, parameter: u32) -> u64 {
    let mut value = 0u64;
    unsafe { gl.get_query_parameter_u64_with_offset(q, parameter, std::ptr::from_mut(&mut value) as usize) };
    value
}

/// `BEAM_PBO=0` uploads straight from the frame's memory, as before #7, to
/// compare the two on the wall.
fn pbo_enabled() -> bool {
    std::env::var("BEAM_PBO").map_or(true, |v| v != "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_one_to_one_needs_no_mipmaps() {
        assert_eq!(mip_levels(1.0), 0);
        assert_eq!(mip_levels(2.5), 0, "magnified");
        assert_eq!(mip_levels(0.95), 0);
        assert_eq!(mip_levels(NO_MIPS_ABOVE), 0);
    }

    #[test]
    fn the_wall_still_needs_one_level() {
        // 3840x2160 contained in a 3000x1200 half (dual) or the 6000x1200
        // wall (single): 1200/2160 either way. ADR 0018: moiré without.
        let scale = (3000.0f32 / 3840.0).min(1200.0 / 2160.0);
        assert_eq!(mip_levels(scale), 1);
        assert_eq!(mip_levels((6000.0f32 / 3840.0).min(1200.0 / 2160.0)), 1);
    }

    #[test]
    fn smaller_needs_more_levels() {
        assert_eq!(mip_levels(0.85), 1);
        assert_eq!(mip_levels(0.5), 1);
        assert_eq!(mip_levels(0.49), 2);
        assert_eq!(mip_levels(0.25), 2);
        // A 128 px picker tile of a 3840 px frame.
        assert_eq!(mip_levels(128.0 / 3840.0), 5);
        assert_eq!(mip_levels(1e-6), MAX_LEVELS);
    }

    #[test]
    fn an_unknown_scale_gets_the_whole_chain() {
        assert_eq!(mip_levels(f32::INFINITY), MAX_LEVELS);
        assert_eq!(mip_levels(f32::NAN), MAX_LEVELS);
        assert_eq!(mip_levels(0.0), MAX_LEVELS);
    }
}
