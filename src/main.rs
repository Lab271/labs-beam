// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Beam: the video wall's capture inputs side by side, with the split-flap
//! board and screensavers when nothing is plugged in. A native rewrite of the
//! Electron Input Viewer (`LAB271/labs-input-viewer`) on egui.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// First, so its macros are in scope everywhere below.
mod filelog;

mod app;
mod audio;
mod artnet;
mod capture;
mod card_source;
mod consent_store;
mod crop;
mod developer;
mod dvd;
#[cfg(windows)]
mod decklink_sdk;
mod flags;
mod frame_pool;
mod gl_saver;
mod gpu_video;
mod health;
mod in_use;
mod logo;
mod mdns;
mod metaballs;
mod os_volume;
mod pacing;
mod permissions;
mod railyard;
mod reaction_diffusion;
mod reference;
mod remote_key;
mod render_stats;
mod review;
mod screensaver;
mod settings;
mod shake;
mod shader_saver;
#[cfg(test)]
mod shader_check;
mod settings_status;
mod shortcuts;
mod single_instance;
mod starfield;
mod strange_attractor;
mod testpattern;
mod thumbs;
mod track;
mod transition;
mod ui_scale;
mod update;
mod view;
mod voronoi;
mod wave_tank;
mod weather;
mod weather_source;
mod weather_states;
mod window_mode;
mod yuv;

use crate::filelog::{log_error, log_info};

/// The log file, the startup banner and the panic hook (ADR 0044).
/// The taskbar / title-bar icon. The executable's own icon (Explorer,
/// shortcuts) is embedded by build.rs on Windows; the .app's is the .icns.
fn window_icon() -> eframe::egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default()
}

fn start_log() {
    if let Some(config) = dirs::config_dir() {
        filelog::init(config.join(settings::APP_DIR).join("logs"));
    }
    // OS uptime is here because the question after a bad boot is usually
    // "how long after the machine came up did the app open the cards".
    log_info!(
        "[App] Beam {} starting; {} {}, OS up {}s, pid {}, log {}",
        env!("CARGO_PKG_VERSION"),
        sysinfo::System::long_os_version().unwrap_or_else(|| std::env::consts::OS.to_owned()),
        std::env::consts::ARCH,
        sysinfo::System::uptime(),
        std::process::id(),
        filelog::dir().map_or_else(|| "(none)".to_owned(), |d| d.display().to_string()),
    );
    // A panic is the one exit that would otherwise leave no trace in the file.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_error!("[App] panic: {info}");
        default_hook(info);
    }));
}

fn main() -> eframe::Result {
    // Must run first: when the installer or an update launches the app with
    // its hook arguments, this handles them and exits before any window opens.
    velopack::VelopackApp::build().run();

    start_log();
    update::apply_staged_on_start();
    let flags = flags::parse(std::env::args().skip(1));
    for arg in &flags.unrecognised {
        log_error!("[TestFlags] unrecognised argument: {arg}");
    }
    if flags.mock.is_some() || flags.no_signal || flags.developer || flags.screensaver_delay != flags::DEFAULT_SCREENSAVER_DELAY || flags.ui_scale.is_some() {
        log_info!("[TestFlags] test mode: {flags:?}");
    }
    // Test runs may sit beside the real app; only a real one takes the lock.
    let test_run = flags.mock.is_some() || flags.test_pattern.is_some() || std::env::var_os("BEAM_SCREENSHOT").is_some();
    if !test_run && matches!(single_instance::acquire(), single_instance::Outcome::Second) {
        return Ok(());
    }
    // --window asks for a window of that size, so it implies windowed.
    let fullscreen = flags::starts_fullscreen(
        flags.fullscreen.or(flags.window.map(|_| false)), !cfg!(debug_assertions), test_run);
    log_info!("[App] window: {}", if fullscreen { "fullscreen, borderless" } else { "windowed" });

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Beam")
            .with_inner_size(flags.window.unwrap_or([1500.0, 500.0]))
            // A wall-sized review window is wider than any desk monitor.
            .with_clamp_size_to_monitor_size(flags.window.is_none())
            .with_min_inner_size([480.0, 160.0])
            .with_fullscreen(fullscreen)
            .with_decorations(!fullscreen || cfg!(target_os = "macos"))
            .with_icon(window_icon()),
        renderer: eframe::Renderer::Glow,
        // Neither a fullscreen run nor a --window run saves its window: the
        // next launch must not inherit fullscreen=true or a review size.
        persist_window: !fullscreen && flags.window.is_none(),
        // Runs after the saved window state is applied, so it has the final say.
        window_builder: fullscreen
            .then(|| Box::new(window_mode::fullscreen_builder) as eframe::WindowBuilderHook),
        ..Default::default()
    };
    eframe::run_native(
        "Beam",
        options,
        Box::new(move |cc| {
            // Fullscreen comes from window_mode::fullscreen_builder (#65).
            Ok(Box::new(app::Beam::new(cc, flags, fullscreen)))
        }),
    )
}
