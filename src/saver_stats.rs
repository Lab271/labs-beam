// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Frame timing of a running screensaver, for `--hud` (issue #43).
//!
//! The `[Render]` line and the HUD belong to capture inputs; a saver has none,
//! so nothing said how fast it ran. This measures the time between painted
//! frames while a saver is shown: a 5 s window for the log line (one line per
//! 5 s is far inside ADR 0044's 600 lines/min), and a 1 s window for the
//! on-screen readout. Pure: the caller passes the clock.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How often the `[Screensaver]` line is written.
pub const LOG_EVERY: Duration = Duration::from_secs(5);
/// How often the HUD readout is refreshed.
pub const HUD_EVERY: Duration = Duration::from_secs(1);
/// A longer gap than this is not a slow frame but a pause: a stall (a first
/// compile, a driver reset) or `ui()` stopping while the window is covered.
/// It is counted and reported apart, so it does not distort the frame times.
const PAUSE: Duration = Duration::from_secs(2);
/// Room for 5 s at 800 fps; the oldest interval is dropped beyond it.
const CAP: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Report {
    pub fps: f32,
    pub median_ms: f32,
    pub p95_ms: f32,
    pub max_ms: f32,
    /// Median GPU time of the saver's passes, if timer queries came back.
    pub gpu_ms: Option<f32>,
    /// Gaps of `PAUSE` or more in the window: how many, and the longest in ms.
    pub pauses: u32,
    pub longest_pause_ms: f32,
}

/// A ring buffer of frame intervals in milliseconds.
#[derive(Debug, Default)]
pub struct Intervals(VecDeque<f32>);

impl Intervals {
    pub fn push(&mut self, ms: f32) {
        if self.0.len() >= CAP {
            self.0.pop_front();
        }
        self.0.push_back(ms);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// None while there are no intervals. The fps is frames over the time they
    /// took, so it agrees with the mean, not the median.
    pub fn report(&self) -> Option<Report> {
        let mut v: Vec<f32> = self.0.iter().copied().collect();
        let total: f32 = v.iter().sum();
        let median_ms = crate::render_stats::median(&mut v)?;
        // v is sorted now. Nearest rank: the smallest value with at least 95%
        // of the intervals at or below it.
        let rank = (v.len() as f32 * 0.95).ceil() as usize;
        Some(Report {
            fps: if total > 0.0 { v.len() as f32 * 1000.0 / total } else { 0.0 },
            median_ms,
            p95_ms: v[rank.clamp(1, v.len()) - 1],
            max_ms: v[v.len() - 1],
            gpu_ms: None,
            pauses: 0,
            longest_pause_ms: 0.0,
        })
    }
}

/// Which saver run the numbers belong to: its index and when it started.
pub type Key = (usize, Instant);

#[derive(Debug, Default)]
pub struct SaverStats {
    key: Option<Key>,
    last_nr: Option<u64>,
    last_paint: Option<Instant>,
    log: Intervals,
    log_gpu: Intervals,
    log_start: Option<Instant>,
    pauses: u32,
    longest_pause_ms: f32,
    hud: Intervals,
    hud_gpu: Intervals,
    hud_start: Option<Instant>,
    hud_report: Option<Report>,
}

impl SaverStats {
    /// The saver stopped, or measuring cannot go on (shaders still compiling):
    /// start over.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A frame of the saver was painted. `key` says which saver run this is
    /// (a different one starts the window over). `pass_nr` is egui's
    /// `cumulative_frame_nr()`: one per presented frame, so a second pass of
    /// the same frame is not counted twice. Returns the 5 s report when the
    /// log window closes.
    pub fn frame(&mut self, key: Key, pass_nr: u64, now: Instant) -> Option<Report> {
        if self.key != Some(key) {
            self.reset();
            self.key = Some(key);
        }
        if self.last_nr.replace(pass_nr) == Some(pass_nr) {
            return None;
        }
        let prev = self.last_paint.replace(now);
        self.log_start.get_or_insert(now);
        self.hud_start.get_or_insert(now);
        if let Some(gap) = prev.map(|p| now.saturating_duration_since(p)) {
            let ms = gap.as_secs_f32() * 1000.0;
            if gap < PAUSE {
                self.log.push(ms);
                self.hud.push(ms);
            } else {
                self.pauses += 1;
                self.longest_pause_ms = self.longest_pause_ms.max(ms);
            }
        }
        if now.saturating_duration_since(self.hud_start.unwrap_or(now)) >= HUD_EVERY {
            let gpu_ms = self.hud_gpu.report().map(|g| g.median_ms);
            self.hud_report = self.hud.report().map(|r| Report { gpu_ms, ..r }).or(self.hud_report);
            self.hud.clear();
            self.hud_gpu.clear();
            self.hud_start = Some(now);
        }
        if now.saturating_duration_since(self.log_start.unwrap_or(now)) >= LOG_EVERY {
            let gpu_ms = self.log_gpu.report().map(|g| g.median_ms);
            let report = self.log.report().map(|r| Report { gpu_ms, pauses: self.pauses, longest_pause_ms: self.longest_pause_ms, ..r });
            self.log.clear();
            self.log_gpu.clear();
            self.pauses = 0;
            self.longest_pause_ms = 0.0;
            self.log_start = Some(now);
            return report;
        }
        None
    }

    /// A GPU time that came back from the timer query, in ms.
    pub fn gpu(&mut self, ms: f32) {
        self.log_gpu.push(ms);
        self.hud_gpu.push(ms);
    }

    /// The last finished 1 s window, for the HUD.
    pub fn hud_report(&self) -> Option<Report> {
        self.hud_report
    }
}

/// The `[Screensaver]` log line. A wall runbook greps for this exact shape:
/// everything up to `at <W>x<H>` is fixed; ` gpu X ms` and `, N pause(s)
/// (...)` follow only when there is something to say.
pub fn log_line(name: &str, seed: u64, r: &Report, size: (u32, u32)) -> String {
    format!(
        "[Screensaver] {name} seed={seed}: {:.1} fps, frame {:.1} ms (p95 {:.1} ms, max {:.1} ms) at {}x{}{}{}",
        r.fps,
        r.median_ms,
        r.p95_ms,
        r.max_ms,
        size.0,
        size.1,
        r.gpu_ms.map_or_else(String::new, |g| format!(" gpu {g:.1} ms")),
        match r.pauses {
            0 => String::new(),
            1 => format!(", 1 pause ({:.1} s)", r.longest_pause_ms / 1000.0),
            n => format!(", {n} pauses (longest {:.1} s)", r.longest_pause_ms / 1000.0),
        }
    )
}

/// The on-screen readout in a corner of the wall.
pub fn hud_text(name: &str, seed: u64, r: Option<&Report>) -> String {
    match r {
        Some(r) => format!(
            "{name} · seed {seed} · {:.1} fps · frame {:.1} ms (p95 {:.1}){}",
            r.fps,
            r.median_ms,
            r.p95_ms,
            r.gpu_ms.map_or_else(String::new, |g| format!(" · gpu {g:.1} ms"))
        ),
        None => format!("{name} · seed {seed} · measuring…"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intervals(values: &[f32]) -> Intervals {
        let mut i = Intervals::default();
        values.iter().for_each(|v| i.push(*v));
        i
    }

    fn ms(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_millis(n)
    }

    #[test]
    fn empty_has_no_report() {
        assert_eq!(Intervals::default().report(), None);
    }

    #[test]
    fn steady_frames() {
        let r = intervals(&[16.0; 10]).report().unwrap();
        assert_eq!((r.median_ms, r.p95_ms, r.max_ms), (16.0, 16.0, 16.0));
        assert!((r.fps - 62.5).abs() < 1e-3);
    }

    #[test]
    fn p95_is_nearest_rank() {
        // 1..=20 ms: rank ceil(19.0) = 19, so 19 ms; max 20; median 10.5.
        let v: Vec<f32> = (1..=20).map(|x| x as f32).collect();
        let r = intervals(&v).report().unwrap();
        assert_eq!((r.p95_ms, r.max_ms, r.median_ms), (19.0, 20.0, 10.5));
    }

    #[test]
    fn one_hitch_shows_in_max_not_median() {
        let mut v = vec![10.0; 99];
        v.push(300.0);
        let r = intervals(&v).report().unwrap();
        assert_eq!((r.median_ms, r.p95_ms, r.max_ms), (10.0, 10.0, 300.0));
    }

    #[test]
    fn single_interval() {
        let r = intervals(&[8.0]).report().unwrap();
        assert_eq!((r.median_ms, r.p95_ms, r.max_ms), (8.0, 8.0, 8.0));
    }

    #[test]
    fn ring_drops_the_oldest() {
        let mut i = Intervals::default();
        for _ in 0..CAP {
            i.push(1000.0);
        }
        for _ in 0..CAP {
            i.push(5.0);
        }
        assert_eq!(i.len(), CAP);
        assert_eq!(i.report().unwrap().max_ms, 5.0);
    }

    fn key(t0: Instant) -> Key {
        (3, t0)
    }

    #[test]
    fn log_window_closes_every_five_seconds_and_starts_over() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        let mut reports = Vec::new();
        for k in 0..=1250u64 {
            if let Some(r) = s.frame(key(t0), k, ms(t0, k * 10)) {
                reports.push((k, r));
            }
        }
        // 100 fps: closes at 5.0 s and at 10.0 s, then 2.5 s into the next.
        assert_eq!(reports.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![500, 1000]);
        for (_, r) in &reports {
            assert!((r.fps - 100.0).abs() < 0.5, "{r:?}");
            assert!((r.median_ms - 10.0).abs() < 0.01);
            assert_eq!(r.pauses, 0);
        }
    }

    #[test]
    fn a_pause_is_not_a_slow_frame() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        for (nr, at) in [0, 10, 3010, 3020].into_iter().enumerate() {
            s.frame(key(t0), nr as u64, ms(t0, at));
        }
        // The 3 s gap is a pause, so the frame times only see the 10 ms ones.
        assert_eq!(s.log.report().unwrap().max_ms, 10.0);
    }

    #[test]
    fn pauses_are_counted_with_the_longest() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        // 0, 10 | pause 2.1 s | 2110, 2120 | pause 3.0 s | 5120 closes the window.
        let times = [0, 10, 2110, 2120, 5120];
        let mut closed = None;
        for (nr, at) in times.into_iter().enumerate() {
            closed = s.frame(key(t0), nr as u64, ms(t0, at)).or(closed);
        }
        let r = closed.unwrap();
        assert_eq!(r.pauses, 2);
        assert!((r.longest_pause_ms - 3000.0).abs() < 0.5);
        assert!((r.max_ms - 10.0).abs() < 0.01);
        // The next window starts clean.
        assert_eq!((s.pauses, s.longest_pause_ms), (0, 0.0));
    }

    #[test]
    fn a_second_pass_of_a_frame_is_not_counted() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        // Two ui() passes per presented frame, 16 ms apart in frames.
        for k in 0..10u64 {
            s.frame(key(t0), k, ms(t0, k * 16));
            s.frame(key(t0), k, ms(t0, k * 16 + 1));
        }
        let r = s.log.report().unwrap();
        assert_eq!(s.log.len(), 9);
        assert!((r.fps - 62.5).abs() < 0.1, "{r:?}");
    }

    #[test]
    fn a_new_saver_starts_the_window_over() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        for k in 0..200u64 {
            s.frame(key(t0), k, ms(t0, k * 10));
        }
        assert!(s.hud_report().is_some());
        assert!(s.log.len() > 0);
        // Another saver, and the same saver restarted.
        s.frame((4, t0), 200, ms(t0, 2000));
        assert!(s.hud_report().is_none());
        assert_eq!(s.log.len(), 0, "the first frame has no previous one to measure from");
        s.frame((4, t0), 201, ms(t0, 2010));
        assert_eq!(s.log.len(), 1);
        s.frame((4, ms(t0, 1)), 202, ms(t0, 2020));
        assert_eq!(s.log.len(), 0);
    }

    #[test]
    fn reset_forgets_everything() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        for k in 0..200u64 {
            s.frame(key(t0), k, ms(t0, k * 10));
        }
        s.reset();
        assert!(s.hud_report().is_none());
        assert_eq!(s.log.len(), 0);
    }

    #[test]
    fn hud_report_refreshes_every_second() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        for k in 0..=100u64 {
            s.frame(key(t0), k, ms(t0, k * 10));
        }
        let r = s.hud_report().unwrap();
        assert!((r.fps - 100.0).abs() < 0.5);
    }

    #[test]
    fn gpu_time_is_the_median_of_the_window() {
        let t0 = Instant::now();
        let mut s = SaverStats::default();
        s.frame(key(t0), 0, t0);
        for g in [1.0, 9.0, 2.0] {
            s.gpu(g);
        }
        let mut closed = None;
        for k in 1..=500u64 {
            closed = s.frame(key(t0), k, ms(t0, k * 10)).or(closed);
        }
        assert_eq!(closed.unwrap().gpu_ms, Some(2.0));
    }

    fn report() -> Report {
        Report { fps: 59.94, median_ms: 16.66, p95_ms: 18.04, max_ms: 33.349, gpu_ms: None, pauses: 0, longest_pause_ms: 0.0 }
    }

    #[test]
    fn log_line_format_is_exact() {
        assert_eq!(
            log_line("Plasma", 4242, &report(), (6000, 1200)),
            "[Screensaver] Plasma seed=4242: 59.9 fps, frame 16.7 ms (p95 18.0 ms, max 33.3 ms) at 6000x1200"
        );
    }

    #[test]
    fn log_line_appends_gpu_then_pauses() {
        let r = Report { gpu_ms: Some(3.24), pauses: 1, longest_pause_ms: 2100.0, ..report() };
        assert_eq!(
            log_line("Plasma", 4242, &r, (6000, 1200)),
            "[Screensaver] Plasma seed=4242: 59.9 fps, frame 16.7 ms (p95 18.0 ms, max 33.3 ms) at 6000x1200 gpu 3.2 ms, 1 pause (2.1 s)"
        );
        let r = Report { pauses: 3, longest_pause_ms: 4000.0, ..report() };
        assert!(log_line("Plasma", 1, &r, (1, 1)).ends_with("at 1x1, 3 pauses (longest 4.0 s)"));
    }

    #[test]
    fn hud_text_has_name_seed_and_rates() {
        let r = Report { fps: 60.0, median_ms: 16.7, p95_ms: 17.0, max_ms: 20.0, gpu_ms: Some(2.5), pauses: 0, longest_pause_ms: 0.0 };
        assert_eq!(hud_text("Plasma", 7, Some(&r)), "Plasma · seed 7 · 60.0 fps · frame 16.7 ms (p95 17.0) · gpu 2.5 ms");
        assert_eq!(hud_text("Plasma", 7, None), "Plasma · seed 7 · measuring…");
    }
}
