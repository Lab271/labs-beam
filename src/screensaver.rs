// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! No-signal screen: the split-flap board, then a screensaver.
//!
//! The Electron app has ~30 WebGL savers. Ported so far: the pure
//! fragment-shader ones (`shader_saver.rs`), Weather (`weather.rs`), six
//! that draw their own passes (Voronoi, Metaballs, Reaction Diffusion,
//! Starfield Warp, Wave Tank, Strange Attractor; see `gl_saver.rs`), plus two painter-only ones.
//! The lifecycle is Electron's: per-activation seed (logged, so a look can be
//! reproduced), rotation every ten minutes, never repeating the last pick,
//! and the DVD logo when a saver cannot start. A saver that depends on
//! something outside itself can decline the *random* rotation
//! (`is_available`, registry.js `isAvailable`); explicit selection ignores it.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Stroke, pos2, vec2};
use crate::filelog::log_info;

pub const ROTATE_EVERY: Duration = Duration::from_secs(10 * 60);

/// A random enabled saver, avoiding the previous pick when there is any
/// other choice. None when every saver is disabled.
pub fn pick(enabled: &[bool], avoid: Option<usize>, rng: &mut Rng) -> Option<usize> {
    let on: Vec<usize> = (0..enabled.len()).filter(|&i| enabled[i]).collect();
    let others: Vec<usize> = on.iter().copied().filter(|&i| Some(i) != avoid).collect();
    let pool = if others.is_empty() { &on } else { &others };
    (!pool.is_empty()).then(|| pool[rng.index_except(pool.len(), None)])
}

/// The next enabled saver from `current` in the direction of `delta`, for
/// the stepping keys. None when every saver is disabled.
pub fn step(enabled: &[bool], current: Option<usize>, delta: isize) -> Option<usize> {
    let n = enabled.len() as isize;
    let start = current.map_or(if delta > 0 { -1 } else { 0 }, |c| c as isize);
    (1..=n).map(|k| (start + delta.signum() * k).rem_euclid(n) as usize).find(|&i| enabled[i])
}

/// xorshift64*; small, seedable, good enough for visuals.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }
    pub fn clock_seed() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    /// Uniform in [0, 1).
    pub fn f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32()
    }
    /// seed.js `around`: uniform in [centre - spread, centre + spread), for
    /// perturbing a constant rather than choosing it outright.
    pub fn around(&mut self, centre: f32, spread: f32) -> f32 {
        centre + (self.f32() * 2.0 - 1.0) * spread
    }
    /// seed.js `phase`: an angle in [0, 2pi) for a time-driven sinusoid.
    pub fn phase(&mut self) -> f32 {
        self.f32() * std::f32::consts::TAU
    }
    /// seed.js `int`: in [lo, hi], both inclusive.
    pub fn int(&mut self, lo: u32, hi: u32) -> u32 {
        lo + (self.f32() * (hi - lo + 1) as f32) as u32
    }
    /// seed.js `chance`: true with probability `p`.
    pub fn chance(&mut self, p: f32) -> bool {
        self.f32() < p
    }
    /// seed.js `sign`: -1 or +1.
    pub fn sign(&mut self) -> f32 {
        if self.f32() < 0.5 { -1.0 } else { 1.0 }
    }
    /// seed.js `pick`: one item, uniformly.
    pub fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[((self.f32() * items.len() as f32) as usize).min(items.len() - 1)]
    }
    /// An index in `0..n` that is not `avoid` (when n > 1).
    pub fn index_except(&mut self, n: usize, avoid: Option<usize>) -> usize {
        if n <= 1 {
            return 0;
        }
        match avoid {
            Some(a) if a < n => {
                let i = (self.next_u64() % (n as u64 - 1)) as usize;
                if i >= a { i + 1 } else { i }
            }
            _ => (self.next_u64() % n as u64) as usize,
        }
    }
}

/// The shader savers first, in `shader_saver::SAVERS` order (a test holds
/// the two together), then Weather and the other multi-pass GPU savers, then
/// the painter ones. Settings and Art-Net key on the names. They are
/// Electron's, except the flat-graphic three (#37) and Railyard (#38),
/// which are Beam's own.
pub const NAMES: &[&str] = &[
    "Plasma", "Flow Field", "Julia Family", "Burning Ship", "Moire Interference",
    "Chevron Drift", "Iso Lattice", "Line Swell",
    "Weather", "Voronoi", "Metaballs", "Reaction Diffusion", "Starfield Warp",
    "Wave Tank", "Strange Attractor", "Railyard", "DVD Logo", "Lissajous",
];
const WEATHER: usize = 8;
const VORONOI: usize = 9;
const METABALLS: usize = 10;
const REACTION_DIFFUSION: usize = 11;
const STARFIELD: usize = 12;
const WAVE_TANK: usize = 13;
const STRANGE_ATTRACTOR: usize = 14;
const RAILYARD: usize = 15;
const DVD: usize = 16;

/// Whether a saver will take a turn in the random rotation. Only Weather can
/// decline, while there is no reading -- so a wall that is offline, or has
/// the feature off, never lands on it.
pub fn is_available(index: usize) -> bool {
    index != WEATHER || crate::weather_source::current_reading().is_some()
}

/// The rotation's pick: registry.js `pickRandomIndex` within the savers
/// ticked in Settings. Prefers an enabled saver that is available, never the
/// previous one if there is another; if no enabled saver is available,
/// availability is ignored -- a repeat or a saver without data is a smaller
/// problem than a blank wall. None only when every saver is disabled.
pub fn pick_rotation(rng: &mut Rng, avoid: Option<usize>, enabled: &[bool], available: impl Fn(usize) -> bool) -> Option<usize> {
    let both: Vec<bool> = enabled.iter().enumerate().map(|(i, &e)| e && available(i)).collect();
    pick(&both, avoid, rng).or_else(|| pick(enabled, avoid, rng))
}

pub struct Screensaver {
    pub index: usize,
    pub seed: u64,
    state: State,
}

enum State {
    /// GPU, see shader_saver.rs. `seed` is gl-base.js's iSeed: four
    /// uncorrelated randoms fixed for the activation.
    Shader { saver: usize, seed: [f32; 4], frame: i32 },
    Weather(Box<crate::weather::Weather>),
    Voronoi(crate::voronoi::Voronoi),
    Metaballs(Box<crate::metaballs::Metaballs>),
    ReactionDiffusion(Box<crate::reaction_diffusion::ReactionDiffusion>),
    Starfield(Box<crate::starfield::Starfield>),
    WaveTank(Box<crate::wave_tank::WaveTank>),
    StrangeAttractor(Box<crate::strange_attractor::StrangeAttractor>),
    Railyard(Box<crate::railyard::Railyard>),
    Dvd(Box<crate::dvd::Dvd>),
    Lissajous { a: f32, b: f32, phase: f32, hue: f32 },
}

impl Screensaver {
    pub fn new(index: usize, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let state = match index % NAMES.len() {
            i if i < crate::shader_saver::SAVERS.len() =>
                State::Shader { saver: i, seed: [rng.f32(), rng.f32(), rng.f32(), rng.f32()], frame: 0 },
            WEATHER => State::Weather(Box::new(crate::weather::Weather::new(seed))),
            VORONOI => State::Voronoi(crate::voronoi::Voronoi::new(seed)),
            METABALLS => State::Metaballs(Box::new(crate::metaballs::Metaballs::new(seed))),
            REACTION_DIFFUSION => State::ReactionDiffusion(Box::new(crate::reaction_diffusion::ReactionDiffusion::new(seed))),
            STARFIELD => State::Starfield(Box::new(crate::starfield::Starfield::new(seed))),
            WAVE_TANK => State::WaveTank(Box::new(crate::wave_tank::WaveTank::new(seed))),
            STRANGE_ATTRACTOR => State::StrangeAttractor(Box::new(crate::strange_attractor::StrangeAttractor::new(seed))),
            RAILYARD => State::Railyard(Box::new(crate::railyard::Railyard::new(seed))),
            DVD => State::Dvd(Box::new(crate::dvd::Dvd::new(seed))),
            _ => State::Lissajous {
                a: [1.0, 2.0, 3.0, 5.0][(rng.next_u64() % 4) as usize],
                b: [2.0, 3.0, 4.0, 7.0][(rng.next_u64() % 4) as usize],
                phase: rng.f32() * std::f32::consts::TAU,
                hue: rng.f32(),
            },
        };
        log_info!("[Screensaver] {} seed={seed}", NAMES[index % NAMES.len()]);
        Self { index: index % NAMES.len(), seed, state }
    }

    pub fn name(&self) -> &'static str {
        NAMES[self.index]
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, t: f32, dt: f32) {
        // registry.js falls back to the DVD logo when a saver cannot start;
        // same here if the GPU path did not come up.
        let failed = match self.state {
            State::Shader { saver, .. } => crate::shader_saver::failed(saver),
            State::Weather(_) => crate::weather::failed(),
            State::Voronoi(_) => crate::voronoi::failed(),
            State::Metaballs(_) => crate::metaballs::failed(),
            State::ReactionDiffusion(_) => crate::reaction_diffusion::failed(),
            State::Starfield(_) => crate::starfield::failed(),
            State::WaveTank(_) => crate::wave_tank::failed(),
            State::StrangeAttractor(_) => crate::strange_attractor::failed(),
            State::Railyard(_) => crate::railyard::failed(),
            _ => false,
        };
        if failed {
            log_info!("[Screensaver] {} unavailable, DVD Logo instead (seed={})", NAMES[self.index], self.seed);
            self.index = DVD;
            self.state = State::Dvd(Box::new(crate::dvd::Dvd::new(self.seed)));
        }
        painter.rect_filled(rect, 0.0, Color32::BLACK);
        let c = rect.center();
        match &mut self.state {
            State::Shader { saver, seed, frame } => {
                let (saver, seed, f) = (*saver, *seed, *frame);
                *frame += 1;
                let cb = eframe::egui_glow::CallbackFn::new(move |info, painter| {
                    let v = info.viewport_in_pixels();
                    crate::shader_saver::paint(painter.gl(), saver, [v.left_px, v.from_bottom_px, v.width_px, v.height_px], t, f, seed);
                });
                painter.add(egui::PaintCallback { rect, callback: std::sync::Arc::new(cb) });
            }
            State::Weather(w) => w.paint(painter, rect, t, dt),
            State::Voronoi(v) => v.paint(painter, rect, t),
            State::Metaballs(m) => m.paint(painter, rect, t, dt),
            State::ReactionDiffusion(r) => r.paint(painter, rect, t, dt),
            State::Starfield(s) => s.paint(painter, rect, t, dt),
            State::WaveTank(w) => w.paint(painter, rect, t, dt),
            State::StrangeAttractor(s) => s.paint(painter, rect, t, dt),
            State::Railyard(r) => r.paint(painter, rect, t, dt),
            State::Dvd(d) => d.paint(painter, rect, t),
            State::Lissajous { a, b, phase, hue } => {
                let r = vec2(rect.width() * 0.45, rect.height() * 0.42);
                let n = 600;
                let pts: Vec<Pos2> = (0..=n)
                    .map(|i| {
                        let s = i as f32 / n as f32 * std::f32::consts::TAU;
                        pos2(c.x + r.x * (*a * s + *phase + t * 0.2).sin(), c.y + r.y * (*b * s).sin())
                    })
                    .collect();
                painter.add(egui::Shape::line(pts, Stroke::new(2.0, hsv((*hue + t * 0.01).fract(), 0.6, 0.9))));
            }
        }
        // Art-Net for the painter savers (ADR 0030). They have no GL target
        // of their own, so a paint callback added after their shapes samples
        // what egui has drawn so far in this rect. In Electron every saver
        // went through gl-base and fed the observer; this keeps that true.
        // Not even the callback is added while Art-Net is off.
        if matches!(self.state, State::Dvd(_) | State::Lissajous { .. }) && crate::artnet::observer::wanted() {
            let cb = eframe::egui_glow::CallbackFn::new(|info, painter| {
                let v = info.viewport_in_pixels();
                crate::artnet::observer::observe(painter.gl(), painter.intermediate_fbo(),
                    [v.left_px, v.from_bottom_px, v.width_px, v.height_px], painter.intermediate_fbo());
            });
            painter.add(egui::PaintCallback { rect, callback: std::sync::Arc::new(cb) });
        }
    }
}

pub fn hsv(h: f32, s: f32, v: f32) -> Color32 {
    egui::ecolor::Hsva::new(h, s, v, 1.0).into()
}

const FLAP_CHARS: &[u8] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-:";

/// The split-flap board. Each cell flips through the alphabet until it lands
/// on its letter; `age` is seconds since the board appeared. `caption` is
/// drawn once under the last row.
pub fn paint_split_flap(painter: &egui::Painter, rect: Rect, lines: &[&str], caption: Option<&str>, age: f32) {
    painter.rect_filled(rect, 0.0, Color32::from_rgb(8, 8, 10));
    let cols = board_cols(rect.width(), rect.height());
    let cell_w = (rect.width() * 0.8 / cols as f32).min(rect.height() * 0.22 / 1.4);
    let cell = vec2(cell_w, cell_w * 1.4);
    let gap = cell_w * 0.08;
    let cap_size = (cell.y * 0.25).max(12.0);
    let cap_h = if caption.is_some() { cap_size * 1.2 + gap * 2.0 } else { 0.0 };
    let total_h = lines.len() as f32 * (cell.y + gap * 3.0) + cap_h;
    let mut y = rect.center().y - total_h / 2.0;
    for (row, line) in lines.iter().enumerate() {
        let chars: Vec<char> = fit_line(line, cols).chars().collect();
        let start = (cols - chars.len()) / 2;
        let row_w = cols as f32 * (cell.x + gap);
        let x0 = rect.center().x - row_w / 2.0;
        for col in 0..cols {
            let target = col.checked_sub(start).and_then(|i| chars.get(i)).copied().unwrap_or(' ');
            let target_i = FLAP_CHARS.iter().position(|&c| c as char == target).unwrap_or(0);
            // Each cell settles a little after its left neighbour.
            let flips = ((age - (col + row * 3) as f32 * 0.04) * 24.0).max(0.0) as usize;
            let shown = if flips >= target_i { target } else { FLAP_CHARS[flips] as char };
            let min = pos2(x0 + col as f32 * (cell.x + gap), y);
            let r = Rect::from_min_size(min, cell);
            painter.rect_filled(r, cell.x * 0.08, Color32::from_rgb(28, 28, 32));
            painter.hline(r.x_range(), r.center().y, Stroke::new(1.5, Color32::from_rgb(8, 8, 10)));
            painter.text(r.center(), Align2::CENTER_CENTER, shown, FontId::monospace(cell.y * 0.7),
                if row == 0 { Color32::from_rgb(240, 240, 235) } else { Color32::from_rgb(245, 190, 60) });
        }
        y += cell.y + gap * 3.0;
    }
    if let Some(caption) = caption {
        painter.text(pos2(rect.center().x, y + gap * 2.0), Align2::CENTER_TOP, caption.to_uppercase(),
            FontId::proportional(cap_size), Color32::from_gray(150));
    }
}

/// ADR 0020: the line under the board.
pub const PRESENTER_BOOTH: &str = "Connect your device to the presenter booth";

/// The line under the board while another program holds the card (#75).
pub const IN_USE_CAPTION: &str = "Another program is using this capture card";

const BOARD_ROWS: usize = 3;
const MIN_COLS: usize = 16;
const MAX_COLS: usize = 48;
const TILE_RATIO: f32 = 1.45;

/// ADR 0019: port of Electron's formatDowntime. Only flap characters.
pub fn format_downtime(d: Duration) -> String {
    let total = d.as_secs();
    let (mins, secs) = (total / 60, total % 60);
    if total < 3600 {
        return format!("DOWN {mins:02}:{secs:02}");
    }
    let hours = total / 3600;
    if hours < 24 {
        return format!("DOWN {hours}H {:02}M", mins % 60);
    }
    format!("DOWN {}D {:02}H", hours / 24, hours % 24)
}

/// The board's rows for one dark side: input name first.
/// `in_use`: another program holds the card (#75), so the second row says so.
pub fn board_rows(name: &str, down: Option<Duration>, in_use: bool) -> Vec<String> {
    let mut rows = vec![name.to_owned(), if in_use { "IN USE" } else { "NO SIGNAL" }.to_owned()];
    rows.extend(down.map(format_downtime));
    rows
}

/// Port of Electron's fitLine (split-flap.js:88-94): uppercase, and a line
/// that is too long loses its tail to a ".".
pub fn fit_line(line: &str, cols: usize) -> String {
    let text = line.to_uppercase();
    let len = text.chars().count();
    if cols == 0 {
        return String::new();
    }
    if len <= cols {
        return text;
    }
    if cols == 1 {
        return ".".to_owned();
    }
    text.chars().take(cols - 1).chain(std::iter::once('.')).collect()
}

/// Columns for a board filling `w` x `h`: tiles are about 1.45x taller than wide.
fn board_cols(w: f32, h: f32) -> usize {
    if h <= 0.0 {
        return MIN_COLS;
    }
    ((BOARD_ROWS as f32 * (w / h) * TILE_RATIO).round() as usize).clamp(MIN_COLS, MAX_COLS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_sign_gives_both_signs() {
        let mut rng = Rng::new(7);
        let signs: Vec<f32> = (0..100).map(|_| rng.sign()).collect();
        assert!(signs.contains(&-1.0) && signs.contains(&1.0));
        assert!(signs.iter().all(|&s| s == -1.0 || s == 1.0));
    }

    #[test]
    fn shader_savers_lead_the_list_in_the_same_order() {
        let shaders: Vec<_> = crate::shader_saver::SAVERS.iter().map(|s| s.name).collect();
        assert_eq!(&NAMES[..shaders.len()], &shaders[..]);
        assert_eq!(NAMES[WEATHER], "Weather");
        assert_eq!(NAMES[VORONOI], "Voronoi");
        assert_eq!(NAMES[METABALLS], "Metaballs");
        assert_eq!(NAMES[REACTION_DIFFUSION], "Reaction Diffusion");
        assert_eq!(NAMES[STARFIELD], "Starfield Warp");
        assert_eq!(NAMES[WAVE_TANK], "Wave Tank");
        assert_eq!(NAMES[STRANGE_ATTRACTOR], "Strange Attractor");
        assert_eq!(NAMES[DVD], "DVD Logo");
    }

    /// Every index a sweep of picks can produce.
    fn reachable(avoid: Option<usize>, available: impl Fn(usize) -> bool) -> std::collections::BTreeSet<usize> {
        let mut rng = Rng::new(11);
        let all = [true; NAMES.len()];
        (0..4000).filter_map(|_| pick_rotation(&mut rng, avoid, &all, &available)).collect()
    }

    #[test]
    fn the_rotation_never_picks_weather_without_a_reading() {
        let seen = reachable(None, |i| i != WEATHER);
        assert!(!seen.contains(&WEATHER));
        assert_eq!(seen.len(), NAMES.len() - 1, "every other saver is still reached");
    }

    #[test]
    fn the_rotation_picks_weather_once_a_reading_arrives() {
        assert!(reachable(None, |_| true).contains(&WEATHER));
    }

    #[test]
    fn filtering_still_never_repeats_the_previous_pick() {
        for avoid in 0..NAMES.len() {
            assert!(!reachable(Some(avoid), |i| i != WEATHER).contains(&avoid), "avoid {avoid}");
        }
    }

    #[test]
    fn a_valid_index_even_when_nothing_is_available() {
        let seen = reachable(Some(3), |_| false);
        assert!(seen.iter().all(|&i| i < NAMES.len() && i != 3));
    }

    /// The only test that touches the injected reading, so parallel tests
    /// cannot race on it.
    #[test]
    fn availability_never_brings_back_a_disabled_saver() {
        let mut rng = Rng::new(5);
        let mut enabled = [false; NAMES.len()];
        enabled[WEATHER] = true;
        enabled[DVD] = true;
        for _ in 0..500 {
            // Weather has no reading: DVD is the only choice, repeats and all.
            assert_eq!(pick_rotation(&mut rng, Some(DVD), &enabled, |i| i != WEATHER), Some(DVD));
        }
        assert_eq!(pick_rotation(&mut rng, None, &[false; NAMES.len()], |_| true), None);
    }

    #[test]
    fn weather_is_available_exactly_when_there_is_a_reading() {
        crate::weather_source::inject(None);
        assert!(!is_available(WEATHER));
        assert!(is_available(DVD));
        crate::weather_source::inject(Some(crate::weather::FALLBACK));
        assert!(is_available(WEATHER));
        crate::weather_source::inject(None);
    }

    #[test]
    fn rotation_only_picks_enabled_savers() {
        let mut r = Rng::new(3);
        let enabled = [false, true, false, true];
        for _ in 0..200 {
            assert_eq!(pick(&enabled, Some(1), &mut r), Some(3));
        }
        // The only enabled one repeats rather than leaving the wall blank.
        assert_eq!(pick(&[false, true], Some(1), &mut r), Some(1));
        assert_eq!(pick(&[false, false], None, &mut r), None);
    }

    #[test]
    fn stepping_skips_disabled_savers_and_wraps() {
        let enabled = [true, false, true, false];
        assert_eq!(step(&enabled, Some(0), 1), Some(2));
        assert_eq!(step(&enabled, Some(2), 1), Some(0));
        assert_eq!(step(&enabled, Some(0), -1), Some(2));
        assert_eq!(step(&enabled, None, 1), Some(0));
        assert_eq!(step(&[false, false], Some(0), 1), None);
    }

    #[test]
    fn same_seed_same_sequence() {
        let (mut a, mut b) = (Rng::new(42), Rng::new(42));
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn floats_stay_in_unit_interval() {
        let mut r = Rng::new(7);
        assert!((0..10_000).map(|_| r.f32()).all(|v| (0.0..1.0).contains(&v)));
    }

    #[test]
    fn rotation_never_repeats_the_previous_pick() {
        let mut r = Rng::new(9);
        for prev in 0..NAMES.len() {
            for _ in 0..200 {
                assert_ne!(r.index_except(NAMES.len(), Some(prev)), prev);
            }
        }
        assert_eq!(r.index_except(1, Some(0)), 0);
    }

    #[test]
    fn downtime_under_an_hour_is_minutes_and_seconds() {
        let f = |s: f32| format_downtime(Duration::from_secs_f32(s));
        assert_eq!(f(0.0), "DOWN 00:00");
        assert_eq!(f(31.0), "DOWN 00:31");
        assert_eq!(f(271.0), "DOWN 04:31");
        assert_eq!(f(3599.0), "DOWN 59:59");
        assert_eq!(f(59.9), "DOWN 00:59");
    }

    #[test]
    fn downtime_in_hours() {
        let f = |s| format_downtime(Duration::from_secs(s));
        assert_eq!(f(3600), "DOWN 1H 00M");
        assert_eq!(f(8040), "DOWN 2H 14M");
        assert_eq!(f(86399), "DOWN 23H 59M");
    }

    #[test]
    fn downtime_in_days() {
        let f = |s| format_downtime(Duration::from_secs(s));
        assert_eq!(f(86400), "DOWN 1D 00H");
        assert_eq!(f(273600), "DOWN 3D 04H");
    }

    #[test]
    fn downtime_uses_only_flap_characters() {
        for s in (0..100_000).step_by(37) {
            for c in format_downtime(Duration::from_secs(s)).chars() {
                assert!(FLAP_CHARS.contains(&(c as u8)), "{c} in {s}");
            }
        }
    }

    #[test]
    fn board_rows_name_the_input_first() {
        assert_eq!(board_rows("HDMI 01", Some(Duration::from_secs(271)), false), ["HDMI 01", "NO SIGNAL", "DOWN 04:31"]);
        assert_eq!(board_rows("HDMI 01", None, false), ["HDMI 01", "NO SIGNAL"]);
    }

    #[test]
    fn board_rows_say_in_use() {
        assert_eq!(board_rows("HDMI 01", None, true), ["HDMI 01", "IN USE"]);
    }

    #[test]
    fn fit_line_matches_electron() {
        assert_eq!(fit_line("NO SIGNAL", 16), "NO SIGNAL");
        assert_eq!(fit_line("Podium Laptop", 20), "PODIUM LAPTOP");
        assert_eq!(fit_line("BLACKMAGIC ULTRASTUDIO RECORDER", 12), "BLACKMAGIC .");
        assert_eq!(fit_line("ABC", 1), ".");
        assert_eq!(fit_line("ABC", 0), "");
        assert_eq!(fit_line("", 10), "");
    }

    #[test]
    fn board_columns_16_per_half_22_for_the_wall() {
        assert_eq!(board_cols(2948., 1200.), 16);
        assert_eq!(board_cols(2133., 1200.), 16);
        assert_eq!(board_cols(5976., 1200.), 22);
        assert_eq!(board_cols(100000., 100.), 48);
        assert_eq!(board_cols(0., 0.), 16);
    }
}
