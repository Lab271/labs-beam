// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The DVD Logo saver: the company logo bouncing, one hue step per contact,
//! and one corner hit scheduled per activation (#48).
//!
//! Painter only, on purpose. This saver is the fallback when a GPU saver or
//! the HDR post chain fails (ADR 0021), so it cannot depend on either. egui
//! textures are fine: they go through egui's own painter.
//!
//! The motion is pure maths (`Motion`) with no egui context, so it is tested:
//! * everything is in **short-axis units** (ADR 0024, 0026): a unit is the
//!   shorter side of the rect, on both axes, so equal speed is equal pixels
//!   per second. The old stand-in moved in 0..1 of the free room per axis and
//!   crossed the 6000x1200 wall about 5.8x faster sideways than up;
//! * the position is analytic (a triangle wave of the unfolded position), not
//!   `pos += vel * dt`, so a scheduled corner cannot drift apart over minutes
//!   of f32 accumulation;
//! * seeded per activation (ADR 0022), in a fixed draw order.
//!
//! Constants are `dvd-logo.js` of LAB271/labs-input-viewer after #252, read
//! in short-axis units.

use std::f32::consts::TAU;

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2, pos2, vec2};
use image::RgbaImage;

use crate::filelog::log_info;
use crate::screensaver::Rng;

/// Logo height as a fraction of the SHORT axis (`dvd-logo.js:64`). Sizing from
/// the width brought "the logo is too big" back once already.
pub const LOGO_H_RANGE: (f32, f32) = (0.09, 0.12);
/// Start, as a fraction of the free room per axis (`:85-86`).
pub const START_RANGE: (f32, f32) = (0.25, 0.75);
/// Speed in short-axis units per second (`:90`).
pub const SPEED_RANGE: (f32, f32) = (0.09, 0.16);
/// Angle from horizontal, radians, about 20-70 degrees (`:91`).
pub const ANGLE_RANGE: (f32, f32) = (0.35, 1.22);
/// `DVD_HUES`: six 60 degree steps (`:66`).
pub const HUES: u32 = 6;
/// Seconds after the logo appears in which the scheduled corner happens.
pub const CORNER_WINDOW: (f32, f32) = (60.0, 480.0);
pub const FLOURISH_SECS: f32 = 1.5;
const LOGO_ASPECT: f32 = 1014.0 / 275.0;
/// The slash of `assets/logo.png`; the lettering is white and stays white.
const SLASH: [f32; 3] = [30.0 / 255.0, 128.0 / 255.0, 237.0 / 255.0];

/// What a call to `Motion::step` saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    None,
    Edge,
    Corner,
}

/// The bounce, in short-axis units. Internally f64: a corner is two walls
/// crossed in the same instant, and f32 rounding would split it across frames.
#[derive(Clone, Debug)]
pub struct Motion {
    // Drawn from the seed.
    start: [f64; 2],
    vel: [f64; 2],
    logo_h: f32,
    corner_at: f32,
    // Planned for a room.
    room: [f64; 2],
    u0: [f64; 2],
    v: [f64; 2],
    corner_time: Option<f32>,
    hue: u32,
    prev_k: Option<[i64; 2]>,
    last_tau: Option<f32>,
}

/// A longer gap between frames than this means the window was covered or
/// minimised (`ui()` stops, ADR 0052): the walls "crossed" meanwhile are not
/// a bounce anyone saw.
pub const MAX_FRAME_GAP: f32 = 0.5;

fn tri(u: f64, r: f64) -> f64 {
    let m = u.rem_euclid(2.0 * r);
    if m > r { 2.0 * r - m } else { m }
}

impl Motion {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let sx0 = rng.range(START_RANGE.0, START_RANGE.1);
        let sy0 = rng.range(START_RANGE.0, START_RANGE.1);
        let speed = rng.range(SPEED_RANGE.0, SPEED_RANGE.1);
        let angle = rng.range(ANGLE_RANGE.0, ANGLE_RANGE.1);
        let (sx, sy) = (rng.sign(), rng.sign());
        let logo_h = rng.range(LOGO_H_RANGE.0, LOGO_H_RANGE.1);
        let hue = rng.int(0, HUES - 1);
        let corner_at = rng.range(CORNER_WINDOW.0, CORNER_WINDOW.1);
        let vel = [f64::from(angle.cos() * sx * speed), f64::from(angle.sin() * sy * speed)];
        Self {
            start: [f64::from(sx0), f64::from(sy0)],
            vel,
            logo_h,
            corner_at,
            room: [0.0; 2],
            u0: [0.0; 2],
            v: vel,
            corner_time: None,
            hue,
            prev_k: None,
            last_tau: None,
        }
    }

    /// The logo in pixels on a `screen`: 9-12% of the short axis. It is at
    /// most 0.12 * 3.69 = 0.44 of the short axis wide, so it always fits.
    pub fn logo_size(&self, screen: Vec2) -> Vec2 {
        let h = self.logo_h * screen.x.min(screen.y);
        vec2(h * LOGO_ASPECT, h)
    }

    pub fn room(&self) -> Vec2 {
        vec2(self.room[0] as f32, self.room[1] as f32)
    }

    /// Fix the start and the corner for a free `room` (short-axis units).
    /// The corner: take the wall crossing of x nearest `corner_at` inside
    /// `CORNER_WINDOW`, then nudge only the y speed so y is on a wall at the
    /// same instant. The nudge is at most `Ry / (2 T)`. `now` is the local
    /// time of a re-plan (a resize mid-activation): the corner is then at
    /// least a second ahead, so it is never planned into the past.
    pub fn plan(&mut self, room: Vec2, now: f32) {
        let r = [f64::from(room.x).max(1e-3), f64::from(room.y).max(1e-3)];
        self.room = r;
        self.u0 = [self.start[0] * r[0], self.start[1] * r[1]];
        self.v = self.vel;
        self.corner_time = None;
        self.prev_k = None;
        let (lo, hi) = (f64::from(CORNER_WINDOW.0).max(f64::from(now) + 1.0), f64::from(CORNER_WINDOW.1));
        let (a, b) = ((self.u0[0] + self.v[0] * lo) / r[0], (self.u0[0] + self.v[0] * hi) / r[0]);
        let want = f64::from(self.corner_at);
        let best = ((a.min(b).ceil() as i64)..=(a.max(b).floor() as i64))
            .map(|n| (n as f64 * r[0] - self.u0[0]) / self.v[0])
            .filter(|t| (lo..=hi).contains(t))
            .min_by(|p, q| (p - want).abs().total_cmp(&(q - want).abs()));
        let Some(t) = best else { return };
        let sign = self.vel[1].signum();
        let m_real = (self.u0[1] + self.vel[1] * t) / r[1];
        let vy = [m_real.floor(), m_real.ceil()]
            .into_iter()
            .map(|m| (m * r[1] - self.u0[1]) / t)
            .filter(|vy| vy * sign > 0.0)
            .min_by(|p, q| (p - self.vel[1]).abs().total_cmp(&(q - self.vel[1]).abs()));
        let Some(vy) = vy else { return };
        self.v[1] = vy;
        self.corner_time = Some(t as f32);
    }

    /// Seconds after the logo appears at which the corner is scheduled.
    pub fn corner_time(&self) -> Option<f32> {
        self.corner_time
    }

    /// The pixel velocity per axis is this times the short axis.
    #[cfg(test)]
    pub fn velocity(&self) -> Vec2 {
        vec2(self.v[0] as f32, self.v[1] as f32)
    }

    /// Top-left of the logo within the room, at local time `tau`.
    pub fn pos(&self, tau: f32) -> Vec2 {
        let t = f64::from(tau);
        vec2(
            tri(self.u0[0] + self.v[0] * t, self.room[0]) as f32,
            tri(self.u0[1] + self.v[1] * t, self.room[1]) as f32,
        )
    }

    pub fn hue(&self) -> u32 {
        self.hue
    }

    /// Walls crossed since the previous call. The hue steps once per call
    /// that crossed any wall: a corner is one event, not two.
    pub fn step(&mut self, tau: f32) -> Event {
        let t = f64::from(tau);
        let k = [0, 1].map(|i| ((self.u0[i] + self.v[i] * t) / self.room[i]).floor() as i64);
        let Some(prev) = self.prev_k.replace(k) else { return Event::None };
        let (hit_x, hit_y) = (k[0] != prev[0], k[1] != prev[1]);
        if !(hit_x || hit_y) {
            return Event::None;
        }
        self.hue = (self.hue + 1) % HUES;
        if hit_x && hit_y { Event::Corner } else { Event::Edge }
    }

    /// `step` for live frames: after a gap longer than `MAX_FRAME_GAP` it
    /// only resynchronises, reporting nothing and not stepping the hue.
    pub fn advance(&mut self, tau: f32) -> Event {
        if self.last_tau.replace(tau).is_some_and(|last| tau - last > MAX_FRAME_GAP) {
            self.prev_k = None;
        }
        self.step(tau)
    }

    #[cfg(test)]
    fn with(u0: [f64; 2], v: [f64; 2], room: [f64; 2], hue0: u32) -> Self {
        Self {
            start: [0.5; 2], vel: v, logo_h: 0.1, corner_at: 0.0,
            room, u0, v, corner_time: None, hue: hue0, prev_k: None, last_tau: None,
        }
    }
}

/// `dvd-logo.js:41-45`: rotate rgb about the grey axis (Rodrigues), clamped.
pub fn rotate_rgb(c: [f32; 3], angle: f32) -> [f32; 3] {
    rotate_sin_cos(c, angle.sin_cos())
}

fn rotate_sin_cos(c: [f32; 3], (s, co): (f32, f32)) -> [f32; 3] {
    let [r, g, b] = c;
    let k = 1.0 / 3f32.sqrt();
    let cross = [(b - g) * k, (r - b) * k, (g - r) * k];
    let dot = (r + g + b) / 3.0 * (1.0 - co);
    [0, 1, 2].map(|i| (c[i] * co + cross[i] * s + dot).clamp(0.0, 1.0))
}

/// The logo with its colours rotated; straight alpha in, egui's out.
pub fn hue_rotated(src: &RgbaImage, angle: f32) -> egui::ColorImage {
    let mut raw = Vec::with_capacity(src.as_raw().len());
    let sc = angle.sin_cos();
    for p in src.pixels() {
        if p[3] == 0 {
            raw.extend([0, 0, 0, 0]);
            continue;
        }
        let rgb = rotate_sin_cos([f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, f32::from(p[2]) / 255.0], sc);
        raw.extend(rgb.map(|c| (c * 255.0).round() as u8));
        raw.push(p[3]);
    }
    egui::ColorImage::from_rgba_unmultiplied([src.width() as usize, src.height() as usize], &raw)
}

/// Short-axis units to pixels: the same factor on both axes, which is what
/// keeps the speed the same sideways and up on a 5:1 wall.
fn to_px(units: Vec2, screen: Vec2) -> Vec2 {
    units * screen.x.min(screen.y)
}

fn hue_angle(index: u32) -> f32 {
    (index % HUES) as f32 * TAU / HUES as f32
}

fn slash_colour(index: u32) -> Color32 {
    let [r, g, b] = rotate_rgb(SLASH, hue_angle(index)).map(|c| (c * 255.0).round() as u8);
    Color32::from_rgb(r, g, b)
}

/// Log the plan the first time, and when a re-plan moves the corner by more
/// than a second (a resize re-plans every frame).
fn should_log_corner(logged: Option<Option<f32>>, now: Option<f32>) -> bool {
    match (logged, now) {
        (None, _) => true,
        (Some(Some(a)), Some(b)) => (a - b).abs() > 1.0,
        (Some(a), b) => a != b,
    }
}

pub struct Dvd {
    motion: Motion,
    t0: Option<f32>,
    textures: Option<Vec<TextureHandle>>,
    tried_textures: bool,
    /// Local time of the corner and the screen corner it touched.
    flourish: Option<(f32, Pos2)>,
    /// The corner time last logged, so a resize does not log every frame.
    logged_corner: Option<Option<f32>>,
}

impl Dvd {
    pub fn new(seed: u64) -> Self {
        Self { motion: Motion::new(seed), t0: None, textures: None, tried_textures: false, flourish: None, logged_corner: None }
    }

    pub fn paint(&mut self, painter: &egui::Painter, rect: Rect, t: f32) {
        let short = rect.width().min(rect.height());
        if !short.is_finite() || short <= 0.0 {
            return;
        }
        let tau = (t - *self.t0.get_or_insert(t)).max(0.0);
        let logo_px = self.motion.logo_size(rect.size());
        let room = (rect.size() - logo_px) / short;
        let old = self.motion.room();
        if (room.x - old.x).abs() > 1e-3 || (room.y - old.y).abs() > 1e-3 {
            self.motion.plan(room, tau);
            let corner = self.motion.corner_time();
            if should_log_corner(self.logged_corner, corner) {
                self.logged_corner = Some(corner);
                match corner {
                    Some(t) => log_info!("[Screensaver] DVD Logo: corner scheduled at {t:.0}s"),
                    None => log_info!("[Screensaver] DVD Logo: no corner fits this window"),
                }
            }
        }
        let pos = self.motion.pos(tau);
        let logo_rect = Rect::from_min_size(rect.min + to_px(pos, rect.size()), logo_px);
        if self.motion.advance(tau) == Event::Corner {
            let corner = pos2(
                if pos.x < self.motion.room()[0] / 2.0 { rect.left() } else { rect.right() },
                if pos.y < self.motion.room()[1] / 2.0 { rect.top() } else { rect.bottom() },
            );
            self.flourish = Some((tau, corner));
            log_info!("[Screensaver] DVD Logo: corner hit at {tau:.1}s");
        }
        let progress = self.flourish.map(|(at, _)| (tau - at) / FLOURISH_SECS).filter(|p| (0.0..1.0).contains(p));
        let steady = self.motion.hue();
        // The hue cycles through all six during the flourish, ending where it began.
        let shown = progress.map_or(steady, |p| (steady + (p * 12.0) as u32) % HUES);

        if !self.tried_textures {
            self.tried_textures = true;
            self.textures = crate::logo::decode().map(|src| {
                (0..HUES)
                    .map(|i| {
                        painter.ctx().load_texture(
                            format!("dvd-hue-{i}"),
                            hue_rotated(&src, hue_angle(i)),
                            TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)),
                        )
                    })
                    .collect()
            });
        }
        match &self.textures {
            Some(tex) => {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(tex[shown as usize].id(), logo_rect, uv, Color32::WHITE);
            }
            // The PNG did not decode: still never a blank saver.
            None => {
                painter.rect_stroke(logo_rect, 0.0, Stroke::new(0.01 * short, slash_colour(shown)), StrokeKind::Inside);
            }
        }
        if let (Some(p), Some((_, corner))) = (progress, self.flourish) {
            let col = slash_colour(steady);
            for i in 0..3 {
                let r = (p + i as f32 * 0.12) * 0.6 * short;
                painter.circle_stroke(corner, r, Stroke::new(0.006 * short, col.gamma_multiply((1.0 - p).powi(2))));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: Vec2 = vec2(6000.0, 1200.0);
    const HD: Vec2 = vec2(1920.0, 1080.0);
    const PORTRAIT: Vec2 = vec2(1080.0, 1920.0);

    fn planned(seed: u64, screen: Vec2) -> Motion {
        let mut m = Motion::new(seed);
        let short = screen.x.min(screen.y);
        m.plan((screen - m.logo_size(screen)) / short, 0.0);
        m
    }

    #[test]
    fn logo_is_9_to_12_percent_of_the_short_axis() {
        for seed in 1..=500 {
            let m = Motion::new(seed);
            for screen in [WALL, HD, PORTRAIT] {
                let size = m.logo_size(screen);
                let ratio = size.y / screen.x.min(screen.y);
                assert!((LOGO_H_RANGE.0 - 1e-4..=LOGO_H_RANGE.1 + 1e-4).contains(&ratio), "seed {seed} {screen:?}: {ratio}");
                assert!((size.x / size.y - LOGO_ASPECT).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn start_direction_and_speed_are_dvd_logo_js_bounds() {
        let mut signs = std::collections::BTreeSet::new();
        for seed in 1..=500 {
            let m = Motion::new(seed);
            assert!(m.start.iter().all(|&s| (f64::from(START_RANGE.0)..f64::from(START_RANGE.1)).contains(&s)));
            let speed = m.vel[0].hypot(m.vel[1]) as f32;
            assert!((SPEED_RANGE.0 - 1e-4..=SPEED_RANGE.1 + 1e-4).contains(&speed), "speed {speed}");
            let angle = (m.vel[1].abs() / m.vel[0].abs()).atan() as f32;
            assert!((ANGLE_RANGE.0 - 1e-4..=ANGLE_RANGE.1 + 1e-4).contains(&angle), "angle {angle}");
            signs.insert((m.vel[0] > 0.0, m.vel[1] > 0.0));
        }
        assert_eq!(signs.len(), 4, "every direction occurs: {signs:?}");
    }

    #[test]
    fn pixel_speed_is_isotropic_on_the_wall() {
        for seed in 1..=500 {
            let v = to_px(planned(seed, WALL).velocity(), WALL);
            assert!(v.x.abs() / v.y.abs() < 3.0, "seed {seed}: {v:?}");
        }
    }

    #[test]
    fn a_corner_steps_the_hue_once() {
        let mut m = Motion::with([0.95, 0.95], [0.1, 0.1], [1.0, 1.0], 0);
        assert_eq!(m.step(0.0), Event::None);
        assert_eq!(m.step(1.0), Event::Corner);
        assert_eq!(m.hue(), 1);
    }

    #[test]
    fn an_edge_steps_the_hue_once() {
        let mut m = Motion::with([0.95, 0.5], [0.1, 0.0], [1.0, 1.0], 0);
        m.step(0.0);
        assert_eq!(m.step(1.0), Event::Edge);
        assert_eq!(m.hue(), 1);
        assert_eq!(m.step(1.1), Event::None);
        assert_eq!(m.hue(), 1);
    }

    #[test]
    fn the_hue_wraps_after_six_steps() {
        let mut m = Motion::with([0.5, 0.5], [1.0, 0.0], [1.0, 1.0], HUES - 1);
        m.step(0.0);
        assert_eq!(m.step(0.6), Event::Edge);
        assert_eq!(m.hue(), 0);
    }

    #[test]
    fn a_hitch_across_several_walls_is_one_event() {
        let mut m = Motion::with([0.5, 0.5], [1.0, 0.0], [1.0, 1.0], 0);
        m.step(0.0);
        assert_eq!(m.step(5.0), Event::Edge);
        assert_eq!(m.hue(), 1);
    }

    /// Step at 60 fps; (events, the last position seen) for each frame.
    fn run(m: &mut Motion, secs: f32, mut f: impl FnMut(f32, Event, Vec2)) {
        let mut i = 0;
        loop {
            let tau = i as f32 / 60.0;
            if tau > secs {
                break;
            }
            let e = m.step(tau);
            f(tau, e, m.pos(tau));
            i += 1;
        }
    }

    #[test]
    fn the_scheduled_corner_happens_in_its_window() {
        for screen in [WALL, HD] {
            for seed in 1..=200 {
                let mut m = planned(seed, screen);
                let at = m.corner_time().unwrap_or_else(|| panic!("no corner for seed {seed}"));
                assert!((CORNER_WINDOW.0..=CORNER_WINDOW.1).contains(&at), "seed {seed}: {at}");
                let mut near = false;
                let mut corners = 0;
                run(&mut m, CORNER_WINDOW.1 + 1.0, |tau, e, _| {
                    if e == Event::Corner {
                        corners += 1;
                        near |= (tau - at).abs() <= 1.0 / 60.0 + 1e-4;
                    }
                });
                assert!(corners >= 1 && near, "seed {seed} {screen:?}: corner at {at}, corners {corners}");
            }
        }
    }

    #[test]
    fn the_logo_stays_on_screen() {
        for screen in [WALL, HD, PORTRAIT, vec2(300.0, 300.0)] {
            for seed in 1..=30 {
                let mut m = planned(seed, screen);
                let logo = m.logo_size(screen);
                let rect = Rect::from_min_size(pos2(40.0, 25.0), screen);
                run(&mut m, CORNER_WINDOW.1 + 1.0, |_, _, p| {
                    let r = Rect::from_min_size(rect.min + to_px(p, screen), logo);
                    let slack = rect.expand(1e-2);
                    assert!(slack.contains_rect(r), "seed {seed} {screen:?}: {r:?} outside {rect:?}");
                });
            }
        }
    }

    #[test]
    fn a_replan_mid_activation_keeps_the_corner_in_the_future() {
        for seed in 1..=200 {
            let mut m = planned(seed, WALL);
            let screen = vec2(3000.0, 600.0);
            let room = (screen - m.logo_size(screen)) / 600.0;
            for now in [100.0, 250.0, 300.0] {
                m.plan(room, now);
                let at = m.corner_time().expect("a crossing exists");
                assert!(at >= now + 1.0 - 1e-3 && at <= CORNER_WINDOW.1, "seed {seed} now {now}: {at}");
            }
        }
    }

    #[test]
    fn a_replanned_corner_still_lands() {
        let mut m = planned(9, WALL);
        let now = 100.0;
        m.plan(m.room(), now);
        let at = m.corner_time().unwrap();
        let mut hit = false;
        let mut tau = now;
        while tau < CORNER_WINDOW.1 + 1.0 {
            hit |= m.step(tau) == Event::Corner && (tau - at).abs() <= 1.0 / 60.0 + 1e-4;
            tau += 1.0 / 60.0;
        }
        assert!(hit);
    }

    #[test]
    fn a_gap_in_frames_is_not_a_corner() {
        let mut m = Motion::with([0.95, 0.95], [0.1, 0.1], [1.0, 1.0], 0);
        assert_eq!(m.advance(0.0), Event::None);
        assert_eq!(m.advance(MAX_FRAME_GAP + 0.1), Event::None, "walls crossed while nobody watched");
        assert_eq!(m.hue(), 0);
        // Ordinary frames still see the next one.
        let mut m = Motion::with([0.95, 0.95], [0.1, 0.1], [1.0, 1.0], 0);
        m.advance(0.0);
        assert_eq!(m.advance(0.4), Event::None);
        assert_eq!(m.advance(0.8), Event::Corner);
    }

    #[test]
    fn the_schedule_is_logged_once_not_per_resize_frame() {
        assert!(should_log_corner(None, Some(100.0)));
        assert!(!should_log_corner(Some(Some(100.0)), Some(100.4)));
        assert!(should_log_corner(Some(Some(100.0)), Some(130.0)));
        assert!(should_log_corner(Some(Some(100.0)), None));
        assert!(!should_log_corner(Some(None), None));
    }

    #[test]
    fn same_seed_same_path() {
        let (a, b) = (planned(42, WALL), planned(42, WALL));
        for tau in [0.0, 17.3, 299.9] {
            assert_eq!(a.pos(tau), b.pos(tau));
        }
        assert_ne!(planned(43, WALL).pos(100.0), a.pos(100.0));
    }

    #[test]
    fn vy_is_only_nudged_by_the_schedule() {
        for seed in 1..=500 {
            for screen in [WALL, HD] {
                let m = planned(seed, screen);
                let ry = m.room[1];
                let limit = ry / (2.0 * f64::from(CORNER_WINDOW.0)) + 1e-6;
                assert!((m.v[1] - m.vel[1]).abs() <= limit, "seed {seed}");
                assert_eq!(m.v[0], m.vel[0]);
            }
        }
    }

    #[test]
    fn hue_rotation_keeps_white_and_alpha() {
        let mut img = RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([255, 255, 255, 255]));
        img.put_pixel(1, 0, image::Rgba([31, 128, 240, 128]));
        let rotated = |angle: f32| hue_rotated(&img, angle).pixels.iter().map(|c| c.to_srgba_unmultiplied()).collect::<Vec<_>>();
        let third = rotated(TAU / 3.0);
        assert!(third[0][..3].iter().all(|&c| c >= 254), "white stays white: {:?}", third[0]);
        assert_eq!(third[0][3], 255);
        assert_eq!(third[1][3], 128, "alpha is untouched");
        let moved: i32 = (0..3).map(|i| (i32::from(third[1][i]) - [31, 128, 240][i]).abs()).sum();
        assert!(moved > 60, "blue moved by {moved}");
        let full = rotated(TAU);
        for (i, want) in [31i32, 128, 240].into_iter().enumerate() {
            assert!((i32::from(full[1][i]) - want).abs() <= 2, "{:?}", full[1]);
        }
    }

    #[test]
    fn rotate_rgb_leaves_greys_alone_and_is_a_rotation() {
        for angle in [0.0, 1.0, 2.5] {
            let g = rotate_rgb([0.4, 0.4, 0.4], angle);
            assert!(g.iter().all(|&c| (c - 0.4).abs() < 1e-5));
        }
        let [r, g, b] = rotate_rgb([1.0, 0.0, 0.0], TAU / 3.0);
        assert!(r < 0.01 && g > 0.99 && b < 0.01, "red to green at 120 degrees: {r} {g} {b}");
    }

    #[test]
    fn the_logo_decodes() {
        let img = crate::logo::decode().expect("assets/logo.png");
        assert_eq!((img.width(), img.height()), (1014, 275));
    }
}
