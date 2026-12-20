// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Headless review hook: render, save a PNG of the window, quit.
//!
//! `screencapture` needs Screen Recording permission, which a CI runner or an
//! agent's shell does not have. egui can read back its own framebuffer, so this
//! captures exactly what was drawn without asking the OS.
//!
//! ```sh
//! BEAM_SCREENSHOT=out.png BEAM_OPEN=dropdown beam --mock
//! ```
//!
//! `BEAM_OPEN` (`dropdown`, `legend`, `settings`, `settings:layout`, `settings:remote`,
//! `settings:screensavers`, `settings:artnet` (developer mode only), `settings:developer`)
//! pins a panel open,
//! since there is no pointer to hover with. `BEAM_SCREENSHOT_AFTER` is
//! the delay in ms (default 2500). `BEAM_CAPTURE_REFERENCE=MS` takes
//! a no-signal reference of the left half's input that long after start, so
//! reference detection can be checked end to end with `--mock`.
//! `BEAM_ORPHANED_REFERENCES=1` adds reference sets for devices that are not
//! connected, to show Settings > Inputs' section for them. `BEAM_SAVER_SEED=N`
//! starts every screensaver with seed N (the `[Screensaver] X seed=N` value in
//! the log), so a before and after screenshot show the same scene.

use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use eframe::egui;
use crate::filelog::{log_error, log_info};

pub struct Review {
    path: PathBuf,
    due: Instant,
    /// The screenshot, once requested: egui hands it to a callback, which
    /// sends it here.
    shot: Option<mpsc::Receiver<Arc<egui::ColorImage>>>,
    pub open: Option<String>,
    /// When to capture a reference of the left half; taken once.
    pub capture_reference_at: Option<Instant>,
    /// Seed reference sets for devices that are not connected.
    pub orphaned_references: bool,
    /// Start every screensaver with this seed instead of the clock's.
    pub saver_seed: Option<u64>,
}

/// `BEAM_SAVER_SEED`'s value: a seed, or None when unset or not a number.
fn parse_seed(v: Option<&str>) -> Option<u64> {
    v.and_then(|v| v.trim().parse().ok())
}

impl Review {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("BEAM_SCREENSHOT")?.into();
        let after = std::env::var("BEAM_SCREENSHOT_AFTER").ok().and_then(|v| v.parse().ok()).unwrap_or(2500);
        Some(Self {
            path,
            due: Instant::now() + Duration::from_millis(after),
            shot: None,
            open: std::env::var("BEAM_OPEN").ok(),
            capture_reference_at: std::env::var("BEAM_CAPTURE_REFERENCE").ok()
                .and_then(|v| v.parse().ok())
                .map(|ms| Instant::now() + Duration::from_millis(ms)),
            orphaned_references: std::env::var_os("BEAM_ORPHANED_REFERENCES").is_some(),
            saver_seed: parse_seed(std::env::var("BEAM_SAVER_SEED").ok().as_deref()),
        })
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        if self.shot.is_none() && Instant::now() >= self.due {
            let (tx, rx) = mpsc::channel();
            ctx.request_screenshot(move |image| { let _ = tx.send(image); });
            self.shot = Some(rx);
        }
        if let Some(img) = self.shot.as_ref().and_then(|rx| rx.try_recv().ok()) {
            let [w, h] = img.size;
            let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
            match image::save_buffer(&self.path, &bytes, w as u32, h as u32, image::ExtendedColorType::Rgba8) {
                Ok(()) => log_info!("[Review] saved {} ({w}x{h})", self.path.display()),
                Err(e) => log_error!("[Review] could not save {}: {e}", self.path.display()),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::parse_seed;

    #[test]
    fn a_saver_seed_is_a_number() {
        assert_eq!(parse_seed(Some("123")), Some(123));
        assert_eq!(parse_seed(Some("x")), None);
        assert_eq!(parse_seed(None), None);
    }
}
