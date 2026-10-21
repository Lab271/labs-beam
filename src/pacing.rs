// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Which captured frame to show on this display refresh (ADR 0055).
//!
//! The capture and the display run on two clocks that never agree exactly.
//! With a one-slot mailbox the UI shows the newest frame at each refresh, so
//! "the source made two frames since the last refresh" (a skip) and "it made
//! none" (a repeat) sit at the same threshold. When the arrival phase drifts
//! onto the refresh boundary, arrival jitter lands consecutive frames on
//! either side of it, and skip+repeat pairs follow for as long as the phase
//! stays inside the jitter band: a burst, once per wrap.
//!
//! The fix is a little slack. The capture thread keeps the last few frames
//! (`capture::RECENT_FRAMES`) and this policy picks among them: a repeat
//! needs *no* frame waiting, a drop needs *three* waiting for a long while,
//! and the two thresholds are a full frame period of drift apart. Each
//! correction moves the latency by one period, and the next one needs another
//! period of drift. A wrap costs exactly one repeat or one drop.
//!
//! Pure: no clock and no egui, so the whole policy is tested by simulation.

/// Refreshes with three frames waiting before one is dropped. At the wall's
/// drift of 0.2 ms/s a frame period takes ~83 s to slip, so this is long
/// against any jitter and short against a wrap.
pub const DROP_AFTER: u32 = 30;

/// What to do on this refresh. `Show(i)` indexes the pending frames, oldest
/// first.
#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    Show(usize),
    /// Nothing new: the picture stays and one frame is shown twice.
    Repeat,
    /// A second pass in the same egui frame: do nothing.
    Hold,
}

#[derive(Debug)]
pub struct Pacer {
    /// `BEAM_PACING=0` falls back to the newest frame only (before ADR 0055).
    enabled: bool,
    last_frame_nr: Option<u64>,
    surplus_ticks: u32,
}

impl Default for Pacer {
    fn default() -> Self {
        Self::new(true)
    }
}

/// `BEAM_PACING=0` shows the newest frame only, as before #66, to compare the
/// two on the wall.
pub fn enabled() -> bool {
    std::env::var("BEAM_PACING").map_or(true, |v| v != "0")
}

/// A leftover frame needs a `ui()` pass at the very next refresh, so the
/// repaint for it is immediate (0). The wall's `ui()` otherwise runs only when
/// a frame arrives (or after 500 ms), and a delayed request lets a refresh
/// pass with no pass at all: a repeat, a growing backlog, newest-only results.
/// The simulator's request-driven mode takes this constant, so changing it
/// fails `request_driven_passes_match_every_refresh`.
pub const LEFTOVER_REPAINT_MS: u64 = 0;

/// Pacing on: `BEAM_PACING` allows it and the rate gate says `ui()` fits.
pub fn pacing_active(env_allows: bool, gate_on: bool) -> bool {
    env_allows && gate_on
}

/// The period `ui()` is compared against: the OS-reported refresh, else the
/// source's frame interval.
pub fn reference_period(refresh_ms: Option<f32>, source_ms: Option<f32>) -> Option<f32> {
    refresh_ms.or(source_ms).filter(|p| *p > 0.0)
}

/// The median `ui()` interval, leaving out gaps over 1.5 periods (an idle
/// `ui()` waits for the next arrival or timer: not a rate). If those are most
/// of the samples, `ui()` really is that slow, and nothing is left out.
pub fn representative_interval(intervals: &[f32], period_ms: Option<f32>) -> Option<f32> {
    let mut all = intervals.to_vec();
    let mut kept: Vec<f32> = match period_ms {
        Some(p) => all.iter().copied().filter(|i| *i <= 1.5 * p).collect(),
        None => all.clone(),
    };
    if kept.len() * 2 >= all.len() && !kept.is_empty() {
        crate::render_stats::median(&mut kept)
    } else {
        crate::render_stats::median(&mut all)
    }
}

/// Pacing works only when `ui()` runs once per display refresh. Faster (120
/// Hz of passes on a 60 Hz display) and `Hold` never fires, the slack drains
/// and the result is newest-only with misleading counters; slower (30 or 50
/// Hz) and frames are shown in an uneven 1,3,1,3 cadence with 1.5 frames of
/// added latency. So: on within 3% of the period, off beyond 8%, and only
/// after three judgements in a row agree (no flapping on a mixed rate).
/// With no period known the gate keeps its state (on at the start).
#[derive(Debug)]
pub struct Gate {
    on: bool,
    streak: u32,
}

impl Default for Gate {
    fn default() -> Self {
        Self { on: true, streak: 0 }
    }
}

pub const GATE_ON_WITHIN: f32 = 0.03;
pub const GATE_OFF_BEYOND: f32 = 0.08;
pub const GATE_JUDGEMENTS: u32 = 3;

impl Gate {
    pub fn on(&self) -> bool {
        self.on
    }

    /// One judgement (once a second); returns the state afterwards.
    pub fn judge(&mut self, ui_interval_ms: f32, period_ms: Option<f32>) -> bool {
        let Some(period) = period_ms.filter(|p| *p > 0.0) else { return self.on };
        let off_by = (ui_interval_ms - period).abs() / period;
        let wants = if self.on { off_by <= GATE_OFF_BEYOND } else { off_by <= GATE_ON_WITHIN };
        if wants == self.on {
            self.streak = 0;
        } else {
            self.streak += 1;
            if self.streak >= GATE_JUDGEMENTS {
                self.on = wants;
                self.streak = 0;
            }
        }
        self.on
    }
}

/// How many of the frames passed over by `Show(i)` out of `pending` were
/// dropped on purpose, rather than skipped because the UI fell behind.
pub fn deliberate_drops(pending: usize, i: usize) -> u64 {
    u64::from(pending == 3 && i == 1)
}

impl Pacer {
    pub fn new(enabled: bool) -> Self {
        Self { enabled, last_frame_nr: None, surplus_ticks: 0 }
    }

    /// Pacing on or off from now on; a change starts the surplus count over.
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.surplus_ticks = 0;
        }
    }

    /// `frame_nr` is egui's `cumulative_frame_nr()`: one per presented frame,
    /// not per `ui()` call, and not a time. A `ui()` just before a refresh and
    /// one just after can be under a millisecond apart and still present on
    /// different refreshes, so a clock would get both wrong. `pending` is how
    /// many frames are newer than the last one shown.
    pub fn pick(&mut self, frame_nr: u64, pending: usize) -> Pick {
        if self.last_frame_nr == Some(frame_nr) {
            return Pick::Hold;
        }
        self.last_frame_nr = Some(frame_nr);
        if !self.enabled {
            return if pending == 0 { Pick::Repeat } else { Pick::Show(pending - 1) };
        }
        match pending {
            0 => {
                self.surplus_ticks = 0;
                Pick::Repeat
            }
            1 | 2 => {
                self.surplus_ticks = 0;
                Pick::Show(0)
            }
            3 => {
                self.surplus_ticks += 1;
                if self.surplus_ticks >= DROP_AFTER {
                    self.surplus_ticks = 0;
                    Pick::Show(1)
                } else {
                    Pick::Show(0)
                }
            }
            _ => {
                // A hitch in the UI, or the FIFO overflowed: catch up, but
                // keep one frame in reserve.
                self.surplus_ticks = 0;
                Pick::Show(pending - 2)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screensaver::Rng;
    use std::collections::VecDeque;

    struct Sim {
        pacing: bool,
        src_hz: f64,
        disp_hz: f64,
        jitter_ms: f64,
        secs: f64,
        /// `ui()` blocked from this time for this long (seconds).
        stall: Option<(f64, f64)>,
        /// Each `ui()` pass lands this far (+-ms) from its refresh.
        ui_jitter_ms: f64,
        /// Chance that a refresh gets no `ui()` pass at all.
        miss: f64,
        /// None: a `ui()` pass at every refresh. Some(ms): as on the wall,
        /// a pass only if a frame arrived since the last refresh, a repaint
        /// requested for leftover frames is due (`ms` after the pass; 0 is
        /// the next refresh), or 500 ms passed.
        requests: Option<u64>,
    }

    impl Sim {
        fn new(pacing: bool, src_hz: f64, disp_hz: f64, jitter_ms: f64, secs: f64) -> Self {
            Self { pacing, src_hz, disp_hz, jitter_ms, secs, stall: None, ui_jitter_ms: 0.0, miss: 0.0, requests: None }
        }
    }

    #[derive(Debug, Default)]
    struct Events {
        skips: Vec<f64>,
        repeats: Vec<f64>,
        drops: Vec<f64>,
        /// Refreshes `ui()` missed.
        misses: usize,
        /// (time, age in display periods of the frame shown then).
        ages: Vec<(f64, f64)>,
    }

    fn simulate(pacing: bool, src_hz: f64, disp_hz: f64, jitter_ms: f64, secs: f64) -> Events {
        run(&Sim::new(pacing, src_hz, disp_hz, jitter_ms, secs))
    }

    /// Sources at `src_hz` with uniform +-`jitter_ms` on each arrival, a
    /// display at `disp_hz`, the same FIFO as the capture thread. Events are
    /// timed in seconds and start after the first second.
    fn run(sim: &Sim) -> Events {
        let Sim { pacing, src_hz, disp_hz, jitter_ms, secs, .. } = *sim;
        let mut rng = Rng::new(0x9e37_79b9_7f4a_7c15);
        let mut arrivals: Vec<f64> = Vec::new();
        let mut last = 0.0;
        for n in 0.. {
            let nominal = 0.0123 + n as f64 / src_hz;
            if nominal > secs + 1.0 {
                break;
            }
            let t = (nominal + (rng.f32() as f64 * 2.0 - 1.0) * jitter_ms / 1000.0).max(last + 1e-6);
            arrivals.push(t);
            last = t;
        }
        let mut pacer = Pacer::new(pacing);
        let mut fifo: VecDeque<u64> = VecDeque::new();
        let (mut next, mut shown) = (0usize, 0u64);
        let mut ev = Events::default();
        let (mut want, mut last_pass): (Option<f64>, f64) = (None, 0.0);
        for k in 1..=(secs * disp_hz) as u64 {
            let refresh = k as f64 / disp_hz;
            let tick = refresh + (rng.f32() as f64 * 2.0 - 1.0) * sim.ui_jitter_ms / 1000.0;
            // Frames keep arriving whether or not ui() runs.
            let mut arrived = false;
            while next < arrivals.len() && arrivals[next] <= tick {
                arrived = true;
                fifo.push_back(next as u64 + 1);
                if fifo.len() > crate::capture::RECENT_FRAMES {
                    fifo.pop_front();
                }
                next += 1;
            }
            let missed = sim.miss > 0.0 && (rng.f32() as f64) < sim.miss;
            if missed && tick > 1.0 {
                ev.misses += 1;
            }
            if missed || sim.stall.is_some_and(|(from, len)| refresh >= from && refresh < from + len) {
                continue;
            }
            let measured = tick > 1.0;
            if sim.requests.is_some() && !(arrived || want.is_some_and(|w| w <= tick) || tick - last_pass >= 0.5) {
                // No pass: the display repeats the picture.
                if measured {
                    ev.repeats.push(tick);
                }
                continue;
            }
            want = None;
            last_pass = tick;
            let pending: Vec<u64> = fifo.iter().copied().filter(|&s| s > shown).collect();
            match pacer.pick(k, pending.len()) {
                Pick::Show(i) => {
                    let seq = pending[i];
                    if shown != 0 && measured {
                        let gap = seq - shown - 1;
                        let dropped = deliberate_drops(pending.len(), i);
                        ev.drops.extend((0..dropped).map(|_| tick));
                        ev.skips.extend((0..gap - dropped).map(|_| tick));
                    }
                    shown = seq;
                    if let (Some(ms), true) = (sim.requests, i + 1 < pending.len()) {
                        want = Some(tick + ms as f64 / 1000.0);
                    }
                    let arrived = arrivals[seq as usize - 1];
                    ev.ages.push((tick, (tick - arrived) * disp_hz));
                }
                Pick::Repeat if measured => ev.repeats.push(tick),
                Pick::Repeat | Pick::Hold => {}
            }
        }
        ev
    }

    fn show(name: &str, ev: &Events) {
        println!("{name}: {} skips, {} repeats, {} drops", ev.skips.len(), ev.repeats.len(), ev.drops.len());
    }

    fn min_gap(times: &[f64]) -> f64 {
        times.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, f64::min)
    }

    fn worst_window(times: &[f64], secs: f64) -> usize {
        times.iter().map(|&t| times.iter().filter(|&&u| u >= t && u < t + secs).count()).max().unwrap_or(0)
    }

    #[test]
    fn slower_source_repeats_once_per_wrap() {
        let ev = simulate(true, 59.94, 60.0, 2.0, 300.0);
        show("slower", &ev);
        assert!(ev.skips.is_empty(), "{:?}", ev.skips);
        assert!(ev.repeats.len() <= 19, "{} repeats", ev.repeats.len());
        assert!(min_gap(&ev.repeats) >= 10.0, "{:?}", ev.repeats);
    }

    #[test]
    fn faster_source_drops_once_per_wrap() {
        let ev = simulate(true, 60.0, 59.94, 2.0, 300.0);
        show("faster", &ev);
        assert!(ev.repeats.is_empty(), "{:?}", ev.repeats);
        assert!(ev.drops.len() <= 19, "{} drops", ev.drops.len());
        assert!(min_gap(&ev.drops) >= 10.0, "{:?}", ev.drops);
    }

    #[test]
    fn the_walls_drift_costs_one_frame_per_wrap() {
        let ev = simulate(true, 59.988, 60.0, 1.5, 300.0);
        show("wall", &ev);
        assert!(ev.repeats.len() + ev.drops.len() <= 5, "{:?} {:?}", ev.repeats, ev.drops);
        assert!(ev.skips.is_empty(), "{:?}", ev.skips);
    }

    /// +-12 ms is most of a frame: three frames are sometimes waiting for a
    /// tick or two, and that must not read as a surplus. With `DROP_AFTER`
    /// at 1 this makes ~290 spurious drop+repeat pairs.
    #[test]
    fn a_jittery_source_does_not_dither() {
        let ev = simulate(true, 59.988, 60.0, 12.0, 300.0);
        show("jittery", &ev);
        assert!(ev.repeats.len() + ev.drops.len() <= 5, "{:?} {:?}", ev.repeats, ev.drops);
        assert!(ev.skips.is_empty(), "{:?}", ev.skips);
    }

    /// The bug, reproduced: a one-slot mailbox at the wall's drift, with
    /// +-1.5 ms of arrival jitter (the capture thread's wake-up), skips and
    /// repeats in pairs while the phase crosses the refresh boundary.
    /// Measured with the seed above over 300 s: 594 skips and 598 repeats,
    /// 82 skips and 83 repeats in the worst 5 s window. That is a burst
    /// for ~15 s at each of the ~3.6 wraps, not one late frame. The pacer on
    /// the same input: 4 repeats, nothing else.
    #[test]
    fn latest_only_bursts_at_the_wrap() {
        let ev = simulate(false, 59.988, 60.0, 1.5, 300.0);
        let (skips, repeats) = (worst_window(&ev.skips, 5.0), worst_window(&ev.repeats, 5.0));
        println!("latest-only: {} skips, {} repeats in 300 s; worst 5 s window: {skips} skips, {repeats} repeats", ev.skips.len(), ev.repeats.len());
        assert!(skips >= 3, "{skips} skips in the worst 5 s window");
    }

    fn judge_n(g: &mut Gate, ui: f32, period: Option<f32>, n: usize) -> bool {
        (0..n).map(|_| g.judge(ui, period)).last().unwrap()
    }

    #[test]
    fn pacing_needs_one_ui_pass_per_refresh() {
        let p = Some(16.67);
        for (ui, name) in [(8.33, "120 Hz of passes"), (33.3, "30 Hz of passes"), (20.0, "50 Hz of passes")] {
            let mut g = Gate::default();
            assert!(g.on());
            assert!(!judge_n(&mut g, ui, p, 3), "{name}");
        }
        let mut g = Gate::default();
        assert!(judge_n(&mut g, 16.7, p, 20), "a match stays on");
        // The reported rate wins over the source; no rate at all: unchanged.
        assert_eq!(reference_period(Some(16.683), Some(40.0)), Some(16.683));
        assert_eq!(reference_period(None, Some(16.67)), Some(16.67));
        assert_eq!(reference_period(None, None), None);
        assert!(judge_n(&mut Gate::default(), 8.3, None, 10), "nothing known yet: on");
    }

    #[test]
    fn the_gate_needs_three_judgements_and_has_hysteresis() {
        let p = Some(16.67);
        let mut g = Gate::default();
        assert!(g.judge(8.0, p) && g.judge(8.0, p), "two are not enough");
        assert!(g.judge(16.67, p), "a good one starts the count over");
        assert!(g.judge(8.0, p) && g.judge(8.0, p));
        assert!(!g.judge(8.0, p), "the third in a row turns it off");
        // 5% off: inside the off threshold, outside the on one.
        let mut g = Gate::default();
        assert!(judge_n(&mut g, 16.67 * 1.05, p, 10), "on stays on at 5%");
        assert!(!judge_n(&mut Gate { on: false, streak: 0 }, 16.67 * 1.05, p, 10), "off stays off at 5%");
        assert!(judge_n(&mut Gate { on: false, streak: 0 }, 16.67 * 1.02, p, 3), "off turns on within 3%");
    }

    #[test]
    fn a_mix_of_one_and_two_periods_does_not_flap() {
        let mixed: Vec<f32> = (0..120).map(|i| if i % 2 == 0 { 16.7 } else { 33.3 }).collect();
        let ui = representative_interval(&mixed, Some(16.67)).unwrap();
        assert!((ui - 16.7).abs() < 0.01, "{ui}");
        let mut g = Gate::default();
        for _ in 0..30 {
            assert!(g.judge(ui, Some(16.67)));
        }
        // An idle gap or two among good intervals is left out too.
        let mut idle = vec![16.7; 100];
        idle.extend([500.0, 500.0, 40.0]);
        assert!((representative_interval(&idle, Some(16.67)).unwrap() - 16.7).abs() < 0.01);
        // But a ui() that really runs at 30 Hz is not mistaken for idling.
        let slow = vec![33.3; 120];
        assert!((representative_interval(&slow, Some(16.67)).unwrap() - 33.3).abs() < 0.01);
        assert_eq!(representative_interval(&[], Some(16.67)), None);
        // Mostly slow with some fast ones (30%): still the slow rate.
        let mostly_slow: Vec<f32> = (0..120).map(|i| if i % 10 < 3 { 16.7 } else { 33.3 }).collect();
        assert!((representative_interval(&mostly_slow, Some(16.67)).unwrap() - 33.3).abs() < 0.01);
    }

    #[test]
    fn env_and_gate_both_have_to_allow_pacing() {
        assert!(pacing_active(true, true));
        assert!(!pacing_active(false, true));
        assert!(!pacing_active(true, false));
        assert!(!pacing_active(false, false));
    }

    /// `ui()` blocked for 100 ms (six refreshes). Whatever piled up must be
    /// worked off in a few refreshes, with the shown frame never more than two
    /// periods old. With three frames kept, the stall leaves three pending for
    /// 30 refreshes, and the age is over two periods for all of them.
    #[test]
    fn a_ui_stall_recovers_within_two_frames() {
        let sim = Sim { stall: Some((100.0, 0.1)), ..Sim::new(true, 59.988, 60.0, 1.5, 200.0) };
        let ev = run(&sim);
        let after: Vec<f64> = ev.ages.iter().filter(|(t, _)| *t > 100.1 + 5.0 / 60.0 && *t < 130.0).map(|a| a.1).collect();
        let worst = after.iter().copied().fold(0.0, f64::max);
        println!("stall: worst age {worst:.2} periods after 5 refreshes; {} skips {} repeats {} drops", ev.skips.len(), ev.repeats.len(), ev.drops.len());
        assert!(worst < 2.0, "{worst:.2} periods old");
    }

    /// The same drift with `ui()` passes landing +-1 ms off their refresh and
    /// 0.2% of refreshes missed outright (32 in 300 s). A missed refresh
    /// leaves a frame unconsumed, so each one costs one frame later (a drop,
    /// or a skip when two come within half a second): never more than one per
    /// miss, plus the drift's own few corrections, and no cluster. Measured:
    /// 10 skips, 1 repeat, 19 drops, at most 2 in any 5 s. The wall run is the
    /// real proof.
    #[test]
    fn ui_jitter_and_missed_refreshes_do_not_cause_a_burst() {
        let sim = Sim { ui_jitter_ms: 1.0, miss: 0.002, ..Sim::new(true, 59.988, 60.0, 1.5, 300.0) };
        let ev = run(&sim);
        show("ui jitter + 0.2% missed", &ev);
        let burst = worst_window(&ev.repeats, 5.0).max(worst_window(&ev.drops, 5.0));
        println!("{} missed refreshes; worst 5 s window: {burst}", ev.misses);
        let lost = ev.skips.len() + ev.drops.len() + ev.repeats.len();
        assert!(lost <= ev.misses + 5, "{lost} corrections for {} misses", ev.misses);
        assert!(burst <= 3, "{burst} corrections in 5 s");
        let latest = run(&Sim { pacing: false, ..sim });
        show("same, latest-only", &latest);
    }

    /// On the wall `ui()` runs only when a frame arrives. A leftover frame
    /// needs a pass at the next refresh, so its repaint must be immediate
    /// (`LEFTOVER_REPAINT_MS`); with a 50 ms delay that refresh gets no pass,
    /// the backlog grows and the result is newest-only again.
    #[test]
    fn request_driven_passes_match_every_refresh() {
        let base = Sim::new(true, 59.988, 60.0, 1.5, 300.0);
        let every = run(&base);
        let driven = run(&Sim { requests: Some(LEFTOVER_REPAINT_MS), ..base });
        show("every refresh", &every);
        show("request-driven", &driven);
        assert!(driven.skips.is_empty(), "{:?}", driven.skips);
        assert!(driven.repeats.len() + driven.drops.len() <= 5, "{:?} {:?}", driven.repeats, driven.drops);
        let delayed = run(&Sim { requests: Some(50), ..base });
        show("request-driven, 50 ms timer", &delayed);
        assert!(delayed.skips.len() > 50 && delayed.repeats.len() > 50, "the delayed variant should break pacing");
    }

    #[test]
    fn a_second_pass_in_one_frame_holds() {
        let mut p = Pacer::default();
        assert_eq!(p.pick(7, 2), Pick::Show(0));
        assert_eq!(p.pick(7, 2), Pick::Hold);
        assert_eq!(p.pick(8, 2), Pick::Show(0));
    }

    #[test]
    fn a_backlog_after_a_hitch_keeps_one_in_reserve() {
        let mut p = Pacer::default();
        assert_eq!(p.pick(1, 4), Pick::Show(2));
    }

    #[test]
    fn nothing_waiting_repeats() {
        let mut p = Pacer::default();
        assert_eq!(p.pick(1, 0), Pick::Repeat);
    }

    #[test]
    fn three_waiting_drops_one_only_after_a_long_surplus() {
        let mut p = Pacer::default();
        for n in 1..DROP_AFTER as u64 {
            assert_eq!(p.pick(n, 3), Pick::Show(0), "tick {n}");
        }
        assert_eq!(p.pick(DROP_AFTER as u64, 3), Pick::Show(1));
        // The count starts over.
        assert_eq!(p.pick(100, 3), Pick::Show(0));
    }

    #[test]
    fn a_tick_with_less_surplus_resets_the_count() {
        let mut p = Pacer::default();
        for n in 1..DROP_AFTER as u64 {
            p.pick(n, 3);
        }
        assert_eq!(p.pick(1000, 2), Pick::Show(0));
        assert_eq!(p.pick(1001, 3), Pick::Show(0));
    }

    #[test]
    fn disabled_shows_the_newest_and_repeats_when_empty() {
        let mut p = Pacer::new(false);
        assert_eq!(p.pick(1, 3), Pick::Show(2));
        assert_eq!(p.pick(2, 1), Pick::Show(0));
        assert_eq!(p.pick(3, 0), Pick::Repeat);
        assert_eq!(p.pick(3, 1), Pick::Hold);
    }

    #[test]
    fn only_the_three_pending_case_counts_as_a_deliberate_drop() {
        assert_eq!(deliberate_drops(3, 1), 1);
        assert_eq!(deliberate_drops(3, 0), 0);
        assert_eq!(deliberate_drops(4, 2), 0);
        assert_eq!(deliberate_drops(2, 0), 0);
    }
}
