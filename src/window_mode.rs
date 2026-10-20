// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Starting fullscreen on Windows (#65).
//!
//! winit makes the window fullscreen while creating it, and then egui-winit
//! requests the builder's inner size on top of that; Windows obeys, and the
//! window ends up 1500x500 in the corner of the wall while winit still says
//! "fullscreen". So a fullscreen builder carries no size, and a once-only check
//! in `App::logic` (ADR 0052) logs what the window became and corrects it.

use std::time::{Duration, Instant};

use eframe::egui::{self, ViewportBuilder, ViewportCommand, vec2};

use crate::filelog::{log_error, log_info, log_warn};

/// How long a window gets to reach the monitor size (macOS animates ~0.7 s).
pub const SETTLE: Duration = Duration::from_secs(2);
/// Slack between the window and the monitor, in points.
pub const TOLERANCE_PT: f32 = 2.0;
/// Corrections tried before giving up.
pub const MAX_ATTEMPTS: u8 = 2;
/// Give up waiting for sizes that are never reported (RDP, headless).
const NEVER_KNOWN: Duration = Duration::from_secs(5 * SETTLE.as_secs());

/// The `NativeOptions::window_builder` hook for a fullscreen start. It runs
/// after eframe has put the saved window state over the builder, so it has the
/// final say. Title, icon, decorations and min size are left alone. macOS
/// never had the bug and leaving fullscreen there returns to the builder's
/// size, so it keeps it.
pub fn fullscreen_builder(mut vb: ViewportBuilder) -> ViewportBuilder {
    if !cfg!(target_os = "macos") {
        vb.inner_size = None;
    }
    vb.position = None;
    vb.maximized = None;
    vb.fullscreen = Some(true);
    vb
}

/// What the window reports, in points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Seen {
    pub fullscreen: Option<bool>,
    pub inner: Option<[f32; 2]>,
    pub monitor: Option<[f32; 2]>,
}

impl Seen {
    pub fn from_info(info: &egui::ViewportInfo) -> Self {
        Self {
            fullscreen: info.fullscreen,
            inner: info.inner_rect.map(|r| [r.width(), r.height()]),
            monitor: info.monitor_size.map(|s| [s.x, s.y]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    Refullscreen,
    ResizeToMonitor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    Fits,
    NotFullscreen,
    Retry(Remedy),
    GiveUp,
}

pub fn decide(wanted: bool, seen: Seen, waited: Duration, attempts: u8, can_retry: bool) -> Step {
    let (Some(inner), Some(monitor)) = (seen.inner, seen.monitor) else {
        return Step::Wait;
    };
    if !wanted {
        // Let a `--window` InnerSize apply before the size is logged.
        return if waited < SETTLE { Step::Wait } else { Step::Fits };
    }
    if (inner[0] - monitor[0]).abs() <= TOLERANCE_PT && (inner[1] - monitor[1]).abs() <= TOLERANCE_PT {
        return Step::Fits;
    }
    if waited < SETTLE {
        return Step::Wait;
    }
    // The operator pressed Esc or F; do not fight them.
    if seen.fullscreen == Some(false) {
        return Step::NotFullscreen;
    }
    if can_retry && attempts < MAX_ATTEMPTS {
        return Step::Retry(if attempts == 0 { Remedy::Refullscreen } else { Remedy::ResizeToMonitor });
    }
    Step::GiveUp
}

pub fn commands(remedy: Remedy, monitor_pt: [f32; 2]) -> Vec<ViewportCommand> {
    match remedy {
        Remedy::Refullscreen => vec![ViewportCommand::Fullscreen(false), ViewportCommand::Fullscreen(true)],
        Remedy::ResizeToMonitor => vec![
            ViewportCommand::InnerSize(vec2(monitor_pt[0], monitor_pt[1])),
            ViewportCommand::OuterPosition(egui::pos2(0.0, 0.0)),
        ],
    }
}

/// What to send behind `Fullscreen(false)`. A builder without a size (Windows)
/// leaves winit's 800x600 default when fullscreen ends, so ask for the usual
/// window size right after it.
pub fn after_leaving_fullscreen(
    started_fullscreen: bool,
    was_fullscreen: bool,
    macos: bool,
    size: [f32; 2],
) -> Vec<ViewportCommand> {
    if started_fullscreen && was_fullscreen && !macos {
        vec![ViewportCommand::InnerSize(vec2(size[0], size[1]))]
    } else {
        Vec::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

/// What one check wants done; pure, so it can be tested.
#[derive(Debug, Default)]
pub struct Outcome {
    pub commands: Vec<ViewportCommand>,
    pub log: Option<(Level, String)>,
    pub repaint_after: Option<Duration>,
}

/// Checks the window once after start-up. Call `tick` from `App::logic`.
pub struct WindowCheck {
    wanted: bool,
    can_retry: bool,
    first: Option<Instant>,
    since: Option<Instant>,
    attempts: u8,
    done: bool,
}

impl WindowCheck {
    pub fn new(wanted: bool) -> Self {
        Self { wanted, can_retry: !cfg!(target_os = "macos"), first: None, since: None, attempts: 0, done: false }
    }

    /// Whether the run started fullscreen (for `after_leaving_fullscreen`).
    pub fn started_fullscreen(&self) -> bool {
        self.wanted
    }

    pub fn tick(&mut self, ctx: &egui::Context, now: Instant) {
        if self.done {
            return;
        }
        let info = ctx.input(|i| i.viewport().clone());
        let outer_min = info.outer_rect.map(|r| [r.min.x, r.min.y]);
        let out = self.step(Seen::from_info(&info), outer_min, ctx.pixels_per_point(), now);
        for c in out.commands {
            ctx.send_viewport_cmd(c);
        }
        match out.log {
            Some((Level::Info, m)) => log_info!("{m}"),
            Some((Level::Warn, m)) => log_warn!("{m}"),
            Some((Level::Error, m)) => log_error!("{m}"),
            None => {}
        }
        if let Some(d) = out.repaint_after {
            ctx.request_repaint_after(d);
        }
    }

    /// One check. `ppp` turns points into the physical pixels that
    /// GetWindowRect reports.
    pub fn step(&mut self, seen: Seen, outer_min: Option<[f32; 2]>, ppp: f32, now: Instant) -> Outcome {
        let mut out = Outcome::default();
        if self.done {
            return out;
        }
        let first = *self.first.get_or_insert(now);
        if self.since.is_none() && seen.inner.is_some() && seen.monitor.is_some() {
            self.since = Some(now);
        }
        let waited = self.since.map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
        let px = |v: [f32; 2]| format!("{}x{}", (v[0] * ppp).round(), (v[1] * ppp).round());
        let size = seen.inner.map_or("?".to_string(), px);
        let monitor = seen.monitor.map_or("?".to_string(), px);
        match decide(self.wanted, seen, waited, self.attempts, self.can_retry) {
            Step::Wait => {
                if self.since.is_none() && now.saturating_duration_since(first) >= NEVER_KNOWN {
                    self.done = true;
                    out.log = Some((
                        Level::Warn,
                        format!("[App] window: {size} px, monitor {monitor} px: the size was never reported"),
                    ));
                } else {
                    out.repaint_after = Some(Duration::from_millis(250));
                }
            }
            Step::Retry(remedy) => {
                self.attempts += 1;
                let what = match remedy {
                    Remedy::Refullscreen => "re-entering fullscreen",
                    Remedy::ResizeToMonitor => "resizing to the monitor",
                };
                out.log = Some((
                    Level::Warn,
                    format!(
                        "[App] window: {size} px, monitor {monitor} px: not the monitor size; {what} (attempt {})",
                        self.attempts
                    ),
                ));
                out.commands = commands(remedy, seen.monitor.unwrap_or_default());
                self.since = Some(now);
                out.repaint_after = Some(SETTLE);
            }
            Step::Fits => {
                self.done = true;
                let at = outer_min
                    .map_or(String::new(), |p| format!(" at {},{}", (p[0] * ppp).round(), (p[1] * ppp).round()));
                let mode = if self.wanted { "fullscreen" } else { "windowed" };
                out.log = Some((Level::Info, format!("[App] window: {size} px{at}, monitor {monitor} px, {mode}")));
            }
            Step::NotFullscreen => {
                self.done = true;
                out.log = Some((Level::Warn, "[App] window: left fullscreen before it was checked".to_string()));
            }
            Step::GiveUp => {
                self.done = true;
                out.log = Some(if self.can_retry {
                    (
                        Level::Error,
                        format!(
                            "[App] window: {size} px, monitor {monitor} px: still not the monitor size after {MAX_ATTEMPTS} attempts"
                        ),
                    )
                } else {
                    (Level::Info, format!("[App] window: {size} px, monitor {monitor} px (macOS: not corrected)"))
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: [f32; 2] = [6000.0, 1200.0];

    fn secs(s: f32) -> Duration {
        Duration::from_secs_f32(s)
    }

    fn seen(inner: [f32; 2], fs: bool) -> Seen {
        Seen { fullscreen: Some(fs), inner: Some(inner), monitor: Some(WALL) }
    }

    #[test]
    fn fullscreen_builder_drops_size_position_and_maximized() {
        let vb = ViewportBuilder::default()
            .with_title("Beam")
            .with_inner_size([1500.0, 500.0])
            .with_position([10.0, 10.0])
            .with_maximized(true)
            .with_decorations(false)
            .with_min_inner_size([480.0, 160.0]);
        let vb = fullscreen_builder(vb);
        // macOS keeps the size (it never had the bug); elsewhere it must go.
        assert_eq!(vb.inner_size.is_some(), cfg!(target_os = "macos"));
        assert_eq!(vb.position, None);
        assert_eq!(vb.maximized, None);
        assert_eq!(vb.fullscreen, Some(true));
        assert_eq!(vb.title.as_deref(), Some("Beam"));
        assert_eq!(vb.decorations, Some(false));
        assert!(vb.min_inner_size.is_some());
    }

    #[test]
    fn waits_until_both_sizes_are_known() {
        let mut s = seen(WALL, true);
        s.inner = None;
        assert_eq!(decide(true, s, secs(10.0), 0, true), Step::Wait);
        let mut s = seen(WALL, true);
        s.monitor = None;
        assert_eq!(decide(true, s, secs(10.0), 0, true), Step::Wait);
    }

    #[test]
    fn fits_within_tolerance() {
        assert_eq!(decide(true, seen([5999.0, 1199.0], true), secs(0.0), 0, true), Step::Fits);
    }

    #[test]
    fn waits_out_the_settle_time() {
        assert_eq!(decide(true, seen([1500.0, 500.0], true), secs(1.9), 0, true), Step::Wait);
    }

    #[test]
    fn the_wall_bug_re_enters_fullscreen_first() {
        assert_eq!(
            decide(true, seen([1500.0, 500.0], true), secs(2.1), 0, true),
            Step::Retry(Remedy::Refullscreen)
        );
    }

    #[test]
    fn second_attempt_resizes_to_the_monitor() {
        assert_eq!(
            decide(true, seen([1500.0, 500.0], true), secs(2.1), 1, true),
            Step::Retry(Remedy::ResizeToMonitor)
        );
    }

    #[test]
    fn gives_up_after_two_attempts() {
        assert_eq!(decide(true, seen([1500.0, 500.0], true), secs(2.1), MAX_ATTEMPTS, true), Step::GiveUp);
    }

    #[test]
    fn macos_never_retries() {
        assert_eq!(decide(true, seen([1500.0, 500.0], true), secs(2.1), 0, false), Step::GiveUp);
    }

    #[test]
    fn windowed_is_never_corrected() {
        assert_eq!(decide(false, seen([1500.0, 500.0], false), secs(10.0), 0, true), Step::Fits);
    }

    #[test]
    fn windowed_waits_one_settle_before_logging() {
        assert_eq!(decide(false, seen([1500.0, 500.0], false), secs(1.0), 0, true), Step::Wait);
    }

    #[test]
    fn does_not_fight_an_operator_who_left_fullscreen() {
        assert_eq!(decide(true, seen([1500.0, 500.0], false), secs(2.1), 0, true), Step::NotFullscreen);
    }

    #[test]
    fn refullscreen_is_off_then_on() {
        let c = commands(Remedy::Refullscreen, WALL);
        assert!(matches!(c.as_slice(), [ViewportCommand::Fullscreen(false), ViewportCommand::Fullscreen(true)]));
    }

    #[test]
    fn resize_uses_the_monitor_size_and_the_origin() {
        let c = commands(Remedy::ResizeToMonitor, WALL);
        assert!(matches!(
            c.as_slice(),
            [ViewportCommand::InnerSize(v), ViewportCommand::OuterPosition(p)]
                if *v == vec2(6000.0, 1200.0) && *p == egui::pos2(0.0, 0.0)
        ));
    }

    #[test]
    fn leaving_fullscreen_restores_the_window_size_on_windows_only() {
        let size = [1500.0, 500.0];
        let c = after_leaving_fullscreen(true, true, false, size);
        assert!(matches!(c.as_slice(), [ViewportCommand::InnerSize(v)] if *v == vec2(1500.0, 500.0)));
        assert!(after_leaving_fullscreen(true, true, true, size).is_empty());
        assert!(after_leaving_fullscreen(false, true, false, size).is_empty());
        assert!(after_leaving_fullscreen(true, false, false, size).is_empty());
    }

    #[test]
    fn macos_gating_matches_the_platform() {
        assert_eq!(WindowCheck::new(true).can_retry, !cfg!(target_os = "macos"));
    }

    /// The Windows path, whatever the host.
    fn wall_check() -> WindowCheck {
        let mut c = WindowCheck::new(true);
        c.can_retry = true;
        c
    }

    fn at(t0: Instant, s: f32) -> Instant {
        t0 + secs(s)
    }

    #[test]
    fn fits_logs_once_and_latches() {
        let t0 = Instant::now();
        let mut c = wall_check();
        let first = c.step(seen(WALL, true), Some([0.0, 0.0]), 1.0, t0);
        let (level, msg) = first.log.expect("logged");
        assert_eq!(level, Level::Info);
        assert_eq!(msg, "[App] window: 6000x1200 px at 0,0, monitor 6000x1200 px, fullscreen");
        assert!(c.done);
        let again = c.step(seen([1500.0, 500.0], true), None, 1.0, at(t0, 10.0));
        assert!(again.log.is_none() && again.commands.is_empty());
    }

    #[test]
    fn retries_count_up_and_send_once_per_settle() {
        let t0 = Instant::now();
        let mut c = wall_check();
        let small = seen([1500.0, 500.0], true);
        assert!(c.step(small, None, 1.0, t0).commands.is_empty());
        let r1 = c.step(small, None, 1.0, at(t0, 2.1));
        assert_eq!(c.attempts, 1);
        assert!(matches!(
            r1.commands.as_slice(),
            [ViewportCommand::Fullscreen(false), ViewportCommand::Fullscreen(true)]
        ));
        // Inside the next settle period nothing is sent.
        let quiet = c.step(small, None, 1.0, at(t0, 3.0));
        assert!(quiet.commands.is_empty() && quiet.log.is_none());
        assert_eq!(c.attempts, 1);
        let r2 = c.step(small, None, 1.0, at(t0, 4.2));
        assert_eq!(c.attempts, 2);
        assert!(matches!(
            r2.commands.as_slice(),
            [ViewportCommand::InnerSize(_), ViewportCommand::OuterPosition(_)]
        ));
        let end = c.step(small, None, 1.0, at(t0, 6.4));
        assert_eq!(end.log.expect("logged").0, Level::Error);
        assert!(c.done);
    }

    #[test]
    fn stops_waiting_for_a_size_that_is_never_reported() {
        let t0 = Instant::now();
        let mut c = wall_check();
        let unknown = Seen { fullscreen: Some(true), inner: Some([100.0, 100.0]), monitor: None };
        assert!(c.step(unknown, None, 1.0, t0).log.is_none());
        assert!(!c.done);
        let (level, msg) = c.step(unknown, None, 1.0, at(t0, 10.1)).log.expect("logged");
        assert_eq!(level, Level::Warn);
        assert!(msg.contains("monitor ? px"), "{msg}");
        assert!(c.done);
    }

    #[test]
    fn logged_pixels_use_the_given_scale() {
        let t0 = Instant::now();
        let mut c = wall_check();
        let s = Seen { fullscreen: Some(true), inner: Some([3000.0, 600.0]), monitor: Some([3000.0, 600.0]) };
        let (_, msg) = c.step(s, None, 2.0, t0).log.expect("logged");
        assert!(msg.contains("6000x1200 px"), "{msg}");
    }
}
