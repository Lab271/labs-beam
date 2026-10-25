// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The shader check (#41): every GLSL program Beam ships is compiled and
//! linked on a real GL 3.3 core context, and every GPU saver's HDR scene is
//! rendered and checked for NaN, negative and blown-out pixels. Electron's
//! `shadercheck.js` did the same, by hand; this runs in CI (`ci.yml`, job
//! `shaders`), on Mesa's llvmpipe, because a type error in a `.frag` file is
//! otherwise only found on the wall, as a saver that quietly becomes the DVD
//! logo (`Screensaver::paint` falls back when a program did not build).
//!
//! The GL test needs a context, which only Linux can make headlessly (EGL
//! device platform, Mesa's software device): elsewhere it is ignored. The
//! pure pieces -- the pixel thresholds, the supersample variants -- run on
//! every OS.
//!
//! It is one test with one context because `shader_saver::GPU` and the
//! savers' `Lazy` statics cache GL names for the life of the process: a
//! second context would be handed the first one's stale handles.

use std::sync::Arc;

use eframe::egui;
use eframe::glow::{self, HasContext};

/// What `shadercheck.js` counts in a frame of linear HDR pixels.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PixelReport {
    /// Pixels with a NaN in r, g or b.
    pub nan: usize,
    /// Pixels with a channel below -1e-4.
    pub negative: usize,
    /// Pixels whose luminance is above 0.995.
    pub blown: usize,
    /// Pixels whose luminance is above 0.004.
    pub lit: usize,
    pub total: usize,
}

impl PixelReport {
    /// shadercheck.js: no NaN, at most 0.1% negative, at most 90% blown, and
    /// something visible.
    pub fn passes(&self) -> bool {
        self.negative_ok() && self.rest_ok()
    }

    /// At most 0.1% negative.
    pub fn negative_ok(&self) -> bool {
        self.negative as f64 <= self.total as f64 * 0.001
    }

    /// Every check but the negative one: no NaN, at most 90% blown, something lit.
    pub fn rest_ok(&self) -> bool {
        self.nan == 0 && self.blown as f64 <= self.total as f64 * 0.9 && self.lit >= 1
    }
}

impl std::fmt::Display for PixelReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "nan {}, negative {}, blown {}, lit {} of {}", self.nan, self.negative, self.blown, self.lit, self.total)
    }
}

/// Count `rgba` (four floats a pixel) the way shadercheck.js does.
pub(crate) fn pixel_report(rgba: &[f32]) -> PixelReport {
    let mut r = PixelReport::default();
    for px in rgba.as_chunks::<4>().0 {
        r.total += 1;
        let [red, green, blue] = [px[0], px[1], px[2]];
        if red.is_nan() || green.is_nan() || blue.is_nan() {
            r.nan += 1;
            continue;
        }
        if red < -1e-4 || green < -1e-4 || blue < -1e-4 {
            r.negative += 1;
        }
        let lum = 0.2126 * red.max(0.0) + 0.7152 * green.max(0.0) + 0.0722 * blue.max(0.0);
        if lum > 0.995 {
            r.blown += 1;
        }
        if lum > 0.004 {
            r.lit += 1;
        }
    }
    r
}

/// A current GL context and whatever must stay alive with it.
struct Gl {
    gl: Arc<glow::Context>,
    _keep: Box<dyn std::any::Any>,
}

/// Mesa's software device through EGL (`EGL_MESA_device_software`, llvmpipe),
/// a desktop GL 3.3 core context, current on a pbuffer so that framebuffer 0
/// exists for egui_glow and the final blit. No window system involved.
#[cfg(target_os = "linux")]
fn context() -> Result<Gl, String> {
    use glutin::api::egl::device::Device;
    use glutin::api::egl::display::Display;
    use glutin::config::{Api, ConfigSurfaceTypes, ConfigTemplateBuilder};
    use glutin::context::{ContextApi, ContextAttributesBuilder, GlProfile, Version};
    use glutin::display::GlDisplay;
    use glutin::prelude::*;
    use glutin::surface::{PbufferSurface, SurfaceAttributesBuilder};
    use std::num::NonZeroU32;

    let devices: Vec<Device> = Device::query_devices().map_err(|e| format!("EGL device enumeration: {e}"))?.collect();
    let names: Vec<String> = devices.iter().map(|d| format!("{:?} {:?}", d.name(), d.extensions())).collect();
    let device = devices.iter()
        .find(|d| d.extensions().contains("EGL_MESA_device_software"))
        .ok_or_else(|| format!("no EGL_MESA_device_software device (install libegl-mesa0 / libgl1-mesa-dri); saw {names:?}"))?;
    // SAFETY: no raw display handle is passed.
    let display = unsafe { Display::with_device(device, None) }.map_err(|e| format!("EGL display on the software device: {e}"))?;

    let template = |pbuffer: bool| {
        let t = ConfigTemplateBuilder::new().with_api(Api::OPENGL);
        if pbuffer { t.with_surface_type(ConfigSurfaceTypes::PBUFFER) } else { t }.build()
    };
    let (config, pbuffer) = match unsafe { display.find_configs(template(true)) }.map_err(|e| format!("EGL configs: {e}"))?.next() {
        Some(c) => (c, true),
        None => (
            unsafe { display.find_configs(template(false)) }.map_err(|e| format!("EGL configs: {e}"))?.next()
                .ok_or("no EGL config for desktop OpenGL")?,
            false,
        ),
    };
    let attrs = ContextAttributesBuilder::new()
        .with_profile(GlProfile::Core)
        .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
        .build(None);
    let not_current = unsafe { display.create_context(&config, &attrs) }.map_err(|e| format!("GL 3.3 core context: {e}"))?;
    let (current, surface) = if pbuffer {
        let sa = SurfaceAttributesBuilder::<PbufferSurface>::new()
            .build(NonZeroU32::new(640).unwrap(), NonZeroU32::new(128).unwrap());
        let surface = unsafe { display.create_pbuffer_surface(&config, &sa) }.map_err(|e| format!("pbuffer: {e}"))?;
        let current = not_current.make_current(&surface).map_err(|e| format!("make current: {e}"))?;
        (current, Some(surface))
    } else {
        (not_current.make_current_surfaceless().map_err(|e| format!("make current (surfaceless): {e}"))?, None)
    };
    println!("EGL: pbuffer surface {}", if pbuffer { "yes" } else { "no, surfaceless" });
    let gl = unsafe { glow::Context::from_loader_function_cstr(|s| display.get_proc_address(s)) };
    Ok(Gl { gl: Arc::new(gl), _keep: Box::new((display, current, surface)) })
}

#[cfg(not(target_os = "linux"))]
fn context() -> Result<Gl, String> {
    Err("the shader check makes its context with EGL on Linux only".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screensaver::{NAMES, Screensaver};
    use crate::shader_saver::{POST, SAVERS, SCENE_PROBE, VERTEX, compile, scene_source};

    const PINNED_SEED: u64 = 0x5EED_0041;
    /// Savers known to fail the negative-light check, with the issue that
    /// tracks each. They are held to every other check, and to still failing
    /// this one, so fixing one forces its entry out of here.
    const KNOWN_NEGATIVE: &[(&str, &str)] = &[];
    const W: u32 = 640;
    const H: u32 = 128;
    const FRAMES: u32 = 12;

    fn grey(v: f32, n: usize) -> Vec<f32> {
        std::iter::repeat_n([v, v, v, 1.0], n).flatten().collect()
    }

    #[test]
    fn pixel_report_counts_like_shadercheck() {
        let nan = pixel_report(&[f32::NAN, 0.0, 0.0, 1.0]);
        assert_eq!(nan.nan, 1);
        assert!(!nan.passes());

        let negative: Vec<f32> = std::iter::repeat_n([-0.01, 0.5, 0.5, 1.0], 1000).flatten().collect();
        let negative = pixel_report(&negative);
        assert_eq!(negative.negative, 1000);
        assert!(!negative.passes());

        let blown = pixel_report(&grey(1.0, 100));
        assert_eq!(blown.blown, blown.total);
        assert!(!blown.passes());

        let black = pixel_report(&[0.0; 400]);
        assert_eq!(black.lit, 0);
        assert!(!black.passes());

        let mut mix = grey(0.2, 50);
        mix.extend(grey(0.6, 50));
        let mix = pixel_report(&mix);
        assert!(mix.passes(), "{mix}");
        assert_eq!((mix.nan, mix.negative, mix.blown), (0, 0, 0));
    }

    #[test]
    fn pixel_report_tolerates_a_few_negative_pixels() {
        // 1 in 1000 is within shadercheck.js's 0.1%; 2 in 1000 is not.
        let mut px = grey(0.5, 1000);
        px[0] = -0.01;
        assert!(pixel_report(&px).passes());
        px[4] = -0.01;
        assert!(!pixel_report(&px).passes());
    }

    #[test]
    fn every_supersample_variant_is_distinct() {
        let sources: Vec<String> = [1, 2, 4, 8].iter().map(|&n| scene_source(&SAVERS[2], n)).collect();
        for (i, a) in sources.iter().enumerate() {
            for b in &sources[i + 1..] {
                assert!(a != b, "two supersample variants produced the same source");
            }
        }
        // The saver's own mainImage definition is `mainImage(out`, a call is `mainImage(s,`.
        assert_eq!(sources[3].matches("mainImage(s,").count(), 8);
        assert_eq!(sources[2].matches("mainImage(s,").count(), 4);
    }

    /// Every saver that renders on the GPU: all but DVD Logo and Lissajous.
    fn gl_savers() -> std::ops::Range<usize> {
        0..NAMES.iter().position(|n| *n == "DVD Logo").unwrap()
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Run {
        Pinned,
        PinnedAgain,
        Fresh,
    }

    impl Run {
        fn label(self) -> &'static str {
            match self {
                Run::Pinned => "pinned",
                Run::PinnedAgain => "pinned again",
                Run::Fresh => "fresh",
            }
        }
    }

    /// What one render adds to the failures. The "passes now" rule applies to
    /// the pinned seed only (a fresh seed may pass by luck); only a fresh seed
    /// gets the BEAM_SHADER_SEED replay line (the pinned one always runs).
    fn verdict(name: &str, known: Option<&str>, run: Run, seed: u64, report: &PixelReport, size_ok: bool) -> Option<String> {
        let label = run.label();
        let replay = if run == Run::Fresh {
            format!("\n  replay: BEAM_SHADER_SEED={seed} cargo test --no-default-features --bin beam shader_check -- --nocapture")
        } else {
            String::new()
        };
        match known {
            None if !size_ok || !report.passes() => Some(format!("{name} (seed {seed}, {label}): {report}{replay}")),
            Some(_) if !size_ok || !report.rest_ok() => Some(format!("{name} (seed {seed}, {label}): {report}{replay}")),
            Some(issue) if run == Run::Pinned && report.negative_ok() => Some(format!(
                "{name} passes now: remove it from KNOWN_NEGATIVE ({issue}) (seed {seed}, {label}): {report}")),
            _ => None,
        }
    }

    fn negative_only() -> PixelReport {
        let mut px = [-0.01f32, -0.01, -0.01, 1.0].repeat(1000);
        px.extend(grey(0.5, 1000));
        pixel_report(&px)
    }

    #[test]
    fn a_known_saver_passing_on_the_pinned_seed_must_leave_the_list() {
        let p = pixel_report(&grey(0.5, 1000));
        assert!(verdict("X", Some("#1"), Run::Pinned, 1, &p, true).unwrap().contains("remove it from KNOWN_NEGATIVE"));
    }

    #[test]
    fn a_known_saver_passing_on_a_fresh_seed_is_not_a_failure() {
        let p = pixel_report(&grey(0.5, 1000));
        assert_eq!(verdict("X", Some("#1"), Run::Fresh, 9, &p, true), None);
    }

    #[test]
    fn a_known_saver_still_negative_is_quiet() {
        assert_eq!(verdict("X", Some("#1"), Run::Pinned, 1, &negative_only(), true), None);
    }

    #[test]
    fn a_fresh_failure_carries_the_replay_line() {
        assert!(verdict("X", None, Run::Fresh, 42, &negative_only(), true).unwrap().contains("BEAM_SHADER_SEED=42"));
    }

    #[test]
    fn a_pinned_failure_has_no_replay_line() {
        assert!(!verdict("X", None, Run::Pinned, 1, &negative_only(), true).unwrap().contains("BEAM_SHADER_SEED"));
    }

    #[test]
    fn a_wrong_size_fails_even_a_known_saver() {
        let p = pixel_report(&grey(0.5, 1000));
        assert!(verdict("X", Some("#1"), Run::Pinned, 1, &p, false).is_some());
    }

    /// Step 2: compile and link everything directly, and report every failure
    /// at once.
    fn compile_everything(gl: &glow::Context) {
        let mut failures: Vec<String> = Vec::new();
        for s in SAVERS {
            let variants: &[u32] = if s.antialias > 0 { &[1, 2, 4, 8] } else { &[1] };
            for &n in variants {
                if let Err(e) = unsafe { compile(gl, VERTEX, &scene_source(s, n)) } {
                    failures.push(format!("{} ({n}x): {e}", s.name));
                }
            }
        }
        for (name, frag) in POST {
            if let Err(e) = unsafe { compile(gl, VERTEX, frag) } {
                failures.push(format!("post {name}: {e}"));
            }
        }
        // The YUY2 -> RGB converter the capture path draws with.
        if let Err(e) = unsafe { crate::gpu_video::Converter::new(gl) } {
            failures.push(format!("YUY2 converter: {e}"));
        }
        let setups: [(&str, Result<(), String>); 8] = unsafe {
            [
                ("Weather", crate::weather::setup(gl).map(drop)),
                ("Voronoi", crate::voronoi::setup(gl).map(drop)),
                ("Metaballs", crate::metaballs::setup(gl).map(drop)),
                ("Reaction Diffusion", crate::reaction_diffusion::setup(gl).map(drop)),
                ("Starfield Warp", crate::starfield::setup(gl).map(drop)),
                ("Wave Tank", crate::wave_tank::setup(gl).map(drop)),
                ("Strange Attractor", crate::strange_attractor::setup(gl).map(drop)),
                ("Railyard", crate::railyard::setup(gl).map(drop)),
            ]
        };
        for (name, r) in setups {
            if let Err(e) = r {
                failures.push(format!("{name} (setup): {e}"));
            }
        }
        assert!(failures.is_empty(), "{} program(s) failed to compile or link:\n{}", failures.len(), failures.join("\n"));
        println!("compiled and linked: {} shader variants, {} post programs, 8 multi-pass setups",
            SAVERS.iter().map(|s| if s.antialias > 0 { 4 } else { 1 }).sum::<usize>(), POST.len());
    }

    /// Step 3: run `index` for a few frames at wall shape through egui_glow's
    /// real paint path, and return the HDR scene of the last frame.
    fn render_scene(painter: &mut eframe::egui_glow::Painter, index: usize, seed: u64) -> Vec<f32> {
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(W as f32, H as f32));
        let mut saver = Screensaver::new(index, seed);
        for frame in 0..FRAMES {
            if frame == FRAMES - 1 {
                *SCENE_PROBE.lock().unwrap() = Some(Vec::new());
            }
            let input = egui::RawInput { screen_rect: Some(rect), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                let layer = ui.ctx().layer_painter(egui::LayerId::background());
                saver.paint(&layer, rect, 1.0 + frame as f32 / 60.0, 1.0 / 60.0);
            });
            let prims = ctx.tessellate(output.shapes, output.pixels_per_point);
            painter.clear([W, H], [0.0; 4]);
            painter.paint_and_update_textures([W, H], output.pixels_per_point, &prims, &mut output.textures_delta);
        }
        assert_eq!(saver.name(), NAMES[index], "{} fell back to another saver (seed {seed}): its program did not build", NAMES[index]);
        SCENE_PROBE.lock().unwrap().take().expect("the probe stays armed")
    }

    #[test]
    #[cfg_attr(not(target_os = "linux"), ignore = "needs Mesa; see the shaders job in ci.yml")]
    fn gl_checks() {
        let Gl { gl, _keep } = context().unwrap_or_else(|e| panic!("no GL context: {e}"));

        // 1. A real desktop GL 3.3+ core context, and say which.
        let (version, renderer) = unsafe { (gl.get_parameter_string(glow::VERSION), gl.get_parameter_string(glow::RENDERER)) };
        println!("GL_VERSION: {version}");
        println!("GL_RENDERER: {renderer}");
        let (major, minor) = (gl.version().major, gl.version().minor);
        assert!((major, minor) >= (3, 3), "GL {major}.{minor} is below 3.3 ({version})");
        assert!(!gl.version().is_embedded, "an OpenGL ES context ({version})");
        let profile = unsafe { gl.get_parameter_i32(glow::CONTEXT_PROFILE_MASK) } as u32;
        assert!(profile & glow::CONTEXT_CORE_PROFILE_BIT != 0, "not a core profile context (mask {profile:#x})");
        if let Ok(want) = std::env::var("BEAM_GL_RENDERER") {
            assert!(renderer.to_lowercase().contains(&want.to_lowercase()), "GL_RENDERER {renderer:?} does not contain {want:?}");
        }

        // 2. Compile and link every program.
        compile_everything(&gl);

        // 3. Pixels, through the savers' own paint path.
        // BEAM_SHADER_SEED=<n> replays a fresh seed from an earlier failure.
        let fresh = std::env::var("BEAM_SHADER_SEED").ok().and_then(|v| v.parse().ok())
            .unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64));
        let mut painter = eframe::egui_glow::Painter::new(gl.clone(), "", None, false).expect("egui_glow painter");
        let mut failures: Vec<String> = Vec::new();
        for index in gl_savers() {
            let known = KNOWN_NEGATIVE.iter().find(|(n, _)| *n == NAMES[index]).map(|(_, issue)| *issue);
            let mut pinned: Option<PixelReport> = None;
            for (run, seed) in [(Run::Pinned, PINNED_SEED), (Run::PinnedAgain, PINNED_SEED), (Run::Fresh, fresh)] {
                let hdr = render_scene(&mut painter, index, seed);
                let report = pixel_report(&hdr);
                println!("{:<20} seed {seed:<20} ({}): {report}", NAMES[index], run.label());
                let size_ok = hdr.len() == (W * H * 4) as usize;
                failures.extend(verdict(NAMES[index], known, run, seed, &report, size_ok));
                match (run, &pinned) {
                    (Run::Pinned, _) => pinned = Some(report),
                    (Run::PinnedAgain, Some(first)) => assert_eq!(first, &report,
                        "{} is not deterministic: two runs with seed {seed} differ", NAMES[index]),
                    _ => {}
                }
                if index < SAVERS.len() {
                    assert!(!crate::shader_saver::failed(index), "{} is marked broken (seed {seed})", NAMES[index]);
                }
            }
        }
        assert!(!crate::shader_saver::post_failed(), "the post chain failed to set up");
        painter.destroy();
        assert!(failures.is_empty(), "pixel check failed for {} run(s):\n{}", failures.len(), failures.join("\n"));
    }
}
