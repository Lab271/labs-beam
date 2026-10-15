//! Spike for #41: can a headless Linux box give Beam a desktop GL 3.3 core
//! context? Creates a surfaceless EGL context on a device (Mesa's software
//! device when present), then compiles Beam's fullscreen vertex shader with a
//! fragment shader that writes an out-of-range value into an RGBA16F target
//! and reads it back. Exits non-zero unless the renderer is llvmpipe, the
//! context is 3.3+ core and the pixel survives unclamped.
//!
//! cargo run --no-default-features --features gl-check --example gl_probe
//! (Linux only; set LIBGL_ALWAYS_SOFTWARE=1 on a machine with a real GPU.)

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("gl_probe: only meaningful on Linux (EGL device + Mesa); nothing to do on this OS.");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(e) = linux::run() {
        eprintln!("gl_probe: FAIL: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::num::NonZeroU32;

    use eframe::glow::{self, HasContext};
    use glutin::api::egl::device::Device;
    use glutin::api::egl::display::Display;
    use glutin::config::{Api, ConfigSurfaceTypes, ConfigTemplateBuilder};
    use glutin::context::{
        ContextApi, ContextAttributesBuilder, GlProfile, NotCurrentGlContext, Version,
    };
    use glutin::display::GlDisplay;
    use glutin::surface::{PbufferSurface, SurfaceAttributesBuilder};

    // Same program text as src/shader_saver.rs VERTEX.
    const VERTEX: &str = "#version 330 core
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}";
    const FRAGMENT: &str = "#version 330 core
out vec4 o;
void main() { o = vec4(1.5, -0.25, 0.5, 1.0); }";
    const WANT: [f32; 4] = [1.5, -0.25, 0.5, 1.0];
    const CONTEXT_PROFILE_MASK: u32 = 0x9126;
    const CONTEXT_CORE_PROFILE_BIT: i32 = 1;

    pub fn run() -> Result<(), String> {
        let devices: Vec<Device> = Device::query_devices()
            .map_err(|e| format!("EGL device enumeration: {e}"))?
            .collect();
        println!("EGL devices: {}", devices.len());
        for (i, d) in devices.iter().enumerate() {
            println!(
                "  [{i}] name={:?} vendor={:?} software={} extensions={:?}",
                d.name(),
                d.vendor(),
                d.extensions().contains("EGL_MESA_device_software"),
                d.extensions()
            );
        }
        let device = devices
            .iter()
            .find(|d| d.extensions().contains("EGL_MESA_device_software"))
            .or_else(|| devices.first())
            .ok_or("no EGL device")?;
        println!("using device: {:?}", device.name());

        let display = unsafe { Display::with_device(device, None) }
            .map_err(|e| format!("Display::with_device: {e}"))?;

        // Surfaceless first; some drivers want a PBUFFER-capable config.
        let find = |types: ConfigSurfaceTypes| {
            let template = ConfigTemplateBuilder::new()
                .with_api(Api::OPENGL)
                .with_surface_type(types)
                .build();
            unsafe { display.find_configs(template) }
                .map_err(|e| format!("find_configs({types:?}): {e}"))
                .and_then(|mut it| it.next().ok_or(format!("no config for {types:?}")))
        };
        let (config, config_kind) = match find(ConfigSurfaceTypes::empty()) {
            Ok(c) => (c, "empty"),
            Err(e) => {
                println!("config with empty surface type failed ({e}); retrying PBUFFER");
                (find(ConfigSurfaceTypes::PBUFFER)?, "pbuffer")
            }
        };
        println!("config surface type used: {config_kind}");

        let attrs = ContextAttributesBuilder::new()
            .with_profile(GlProfile::Core)
            .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
            .build(None);
        let context = unsafe { display.create_context(&config, &attrs) }
            .map_err(|e| format!("create_context 3.3 core: {e}"))?;

        let _current = match context.make_current_surfaceless() {
            Ok(c) => {
                println!("make_current_surfaceless: yes");
                c
            }
            Err(e) => {
                println!("make_current_surfaceless: no ({e})");
                return Err("surfaceless make_current failed".into());
            }
        };

        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|s| display.get_proc_address(s))
        };

        let (vendor, renderer, version, sl) = unsafe {
            (
                gl.get_parameter_string(glow::VENDOR),
                gl.get_parameter_string(glow::RENDERER),
                gl.get_parameter_string(glow::VERSION),
                gl.get_parameter_string(glow::SHADING_LANGUAGE_VERSION),
            )
        };
        let (major, minor, mask) = unsafe {
            (
                gl.get_parameter_i32(glow::MAJOR_VERSION),
                gl.get_parameter_i32(glow::MINOR_VERSION),
                gl.get_parameter_i32(CONTEXT_PROFILE_MASK),
            )
        };
        println!("GL_VENDOR   = {vendor}");
        println!("GL_RENDERER = {renderer}");
        println!("GL_VERSION  = {version}");
        println!("GLSL        = {sl}");
        println!("major.minor = {major}.{minor}, profile mask = {mask:#x}");
        let core = mask & CONTEXT_CORE_PROFILE_BIT != 0;

        let pixel = unsafe { render_probe(&gl)? };
        println!("pixel (RGBA16F FBO, 64x64) = {pixel:?}, want {WANT:?}");
        let pixel_ok = pixel.iter().zip(WANT).all(|(a, b)| (a - b).abs() < 1e-3);

        // Report only: does a 1500x300 pbuffer work too? Uses its own context.
        let pbuffer = (|| -> Result<(), String> {
            let template = ConfigTemplateBuilder::new()
                .with_api(Api::OPENGL)
                .with_surface_type(ConfigSurfaceTypes::PBUFFER)
                .build();
            let cfg = unsafe { display.find_configs(template) }
                .map_err(|e| e.to_string())?
                .next()
                .ok_or("no pbuffer config")?;
            let surface = unsafe {
                display.create_pbuffer_surface(
                    &cfg,
                    &SurfaceAttributesBuilder::<PbufferSurface>::new()
                        .build(NonZeroU32::new(1500).unwrap(), NonZeroU32::new(300).unwrap()),
                )
            }
            .map_err(|e| e.to_string())?;
            let ctx2 = unsafe { display.create_context(&cfg, &attrs) }.map_err(|e| e.to_string())?;
            ctx2.make_current(&surface).map_err(|e| e.to_string())?;
            Ok(())
        })();
        match &pbuffer {
            Ok(()) => println!("pbuffer 1500x300 make_current: yes"),
            Err(e) => println!("pbuffer 1500x300 make_current: no ({e})"),
        }

        let mut failures = Vec::new();
        if !renderer.to_lowercase().contains("llvmpipe") {
            failures.push(format!("renderer {renderer:?} is not llvmpipe"));
        }
        if (major, minor) < (3, 3) {
            failures.push(format!("context is {major}.{minor}, need 3.3"));
        }
        if !core {
            failures.push("not a core profile context".to_string());
        }
        if !pixel_ok {
            failures.push(format!("pixel {pixel:?} differs from {WANT:?}"));
        }
        if failures.is_empty() {
            println!("gl_probe: OK");
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    unsafe fn compile(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader, String> {
        unsafe {
            let sh = gl.create_shader(kind)?;
            gl.shader_source(sh, src);
            gl.compile_shader(sh);
            if gl.get_shader_compile_status(sh) {
                Ok(sh)
            } else {
                Err(format!("shader compile: {}", gl.get_shader_info_log(sh)))
            }
        }
    }

    unsafe fn render_probe(gl: &glow::Context) -> Result<[f32; 4], String> {
        unsafe {
            let vs = compile(gl, glow::VERTEX_SHADER, VERTEX)?;
            let fs = compile(gl, glow::FRAGMENT_SHADER, FRAGMENT)?;
            let prog = gl.create_program()?;
            gl.attach_shader(prog, vs);
            gl.attach_shader(prog, fs);
            gl.link_program(prog);
            if !gl.get_program_link_status(prog) {
                return Err(format!("program link: {}", gl.get_program_info_log(prog)));
            }

            let tex = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA16F as i32,
                64,
                64,
                0,
                glow::RGBA,
                glow::FLOAT,
                glow::PixelUnpackData::Slice(None),
            );
            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(format!("RGBA16F framebuffer incomplete: {status:#x}"));
            }

            let vao = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(vao));
            gl.disable(glow::SCISSOR_TEST);
            gl.viewport(0, 0, 64, 64);
            gl.use_program(Some(prog));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            let mut bytes = [0u8; 16];
            gl.read_pixels(
                32,
                32,
                1,
                1,
                glow::RGBA,
                glow::FLOAT,
                glow::PixelPackData::Slice(Some(&mut bytes)),
            );
            let err = gl.get_error();
            if err != glow::NO_ERROR {
                return Err(format!("GL error after draw/readback: {err:#x}"));
            }
            let mut out = [0f32; 4];
            for (i, c) in bytes.chunks_exact(4).enumerate() {
                out[i] = f32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
            }
            Ok(out)
        }
    }
}
