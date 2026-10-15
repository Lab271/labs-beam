// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! A motion test pattern for `--test-pattern`: does a 4K60 feed render
//! properly, and if not, how not?
//!
//! Each element answers one question by looking at the screen:
//!
//! | Element | Shows |
//! |---|---|
//! | Lamp row, one cell lit per frame | Dropped or repeated frames: in a photo with a long exposure every cell should be lit once per second, evenly. A gap is a drop, a brighter cell a repeat. |
//! | Timecode `MM:SS:FF` and a 32-bit frame-number strip | Which frame is on screen, so two halves (or a screenshot) can be compared. |
//! | Sweeping bar, red on even frames and cyan on odd | Tearing (the bar splits into two colours along a line) and blending (it goes purple-grey). Moves exactly its own width per frame, so steady motion has no gaps and no overlap -- any judder is the renderer's. |
//! | Coloured corner marks and a 4px border | Cropping and aspect: all four corners must be visible, and unstretched. |
//! | 1px line pairs and checkerboards | Scaling quality: a 4K frame on a smaller half is downscaled, and these turn to grey (good) or to moiré (aliasing). |
//! | Grey and RGB ramps | Banding and gamma. |
//!
//! The static parts are drawn once; a frame redraws and converts only what
//! moves, in horizontal bands across a few cores, into a reused buffer.

use eframe::egui::Color32;

const BG: Color32 = Color32::from_rgb(16, 16, 20);
const PANEL: Color32 = Color32::from_rgb(28, 28, 34);
const DIM: Color32 = Color32::from_rgb(40, 40, 48);
const LIT: Color32 = Color32::WHITE;
const EVEN: Color32 = Color32::from_rgb(255, 40, 40);
const ODD: Color32 = Color32::from_rgb(0, 230, 230);

/// Fractions of the frame, so the layout holds at any test size.
struct Layout {
    w: usize,
    h: usize,
}

impl Layout {
    fn x(&self, f: f32) -> usize {
        ((self.w as f32 * f) as usize).min(self.w)
    }
    fn y(&self, f: f32) -> usize {
        ((self.h as f32 * f) as usize).min(self.h)
    }
    fn lamp_row(&self) -> (usize, usize, usize, usize) {
        (self.x(0.04), self.y(0.05), self.x(0.96), self.y(0.11))
    }
    fn strip(&self) -> (usize, usize, usize, usize) {
        (self.x(0.04), self.y(0.13), self.x(0.96), self.y(0.17))
    }
    fn timecode(&self) -> (usize, usize, usize, usize) {
        (self.x(0.18), self.y(0.22), self.x(0.96), self.y(0.52))
    }
    fn input_number(&self) -> (usize, usize, usize, usize) {
        (self.x(0.04), self.y(0.22), self.x(0.14), self.y(0.52))
    }
    fn sweep(&self) -> (usize, usize) {
        (self.y(0.57), self.y(0.73))
    }
}

/// The pattern as YUY2 frames, the way the cards deliver 4K, made cheaply
/// enough for two 4K60 inputs: the static background is converted once, and
/// each frame redraws and converts only the rectangles that move. Converting
/// the whole frame every time capped the source at ~33 fps on the wall's
/// Threadripper (2026-10-13), and the HUD's "shown" followed it down.
///
/// A frame is written into a buffer the caller passes in, usually one that
/// held an earlier frame of this source: outside the moving rectangles it is
/// already the background, so only they are written. Each frame used to start
/// as a fresh 16.6 MB copy of the background (#9).
///
/// The work is split into horizontal bands, one thread each, spawned once
/// per frame: each band restores, redraws and converts its own rows. It used
/// to be one scoped spawn per rectangle per core -- up to 32 thread spawns a
/// frame per input.
pub struct YuyvSource {
    pattern: Pattern,
    /// RGBA scratch, kept equal to the background outside the moving rects.
    scratch: Vec<Color32>,
    background_yuyv: Vec<u8>,
    /// Row ranges covering the frame top to bottom, with about the same
    /// number of moving pixels in each.
    bands: Vec<(usize, usize)>,
}

impl YuyvSource {
    pub fn new(pattern: Pattern) -> Self {
        let background_yuyv = crate::yuv::rgba_to_yuyv(bytemuck::cast_slice(&pattern.background), pattern.w, pattern.h);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(MAX_BANDS);
        let bands = bands(&pattern.moving_rects(), pattern.h, threads);
        Self { scratch: pattern.background.clone(), pattern, background_yuyv, bands }
    }

    /// Bytes in one frame.
    pub fn frame_len(&self) -> usize {
        self.pattern.w * self.pattern.h * 2
    }

    /// Frame `n` into `out`. `fresh`: `out` does not hold an earlier frame
    /// of this source (a new buffer), so it gets the whole background first.
    pub fn frame_into(&mut self, n: u64, out: &mut [u8], fresh: bool) {
        let p = &self.pattern;
        let w = p.w;
        let rects = p.moving_rects();
        let background = &self.background_yuyv;
        let mut scratch_rest = &mut self.scratch[..];
        let mut out_rest = &mut out[..w * p.h * 2];
        let mut jobs = Vec::with_capacity(self.bands.len());
        for &(b0, b1) in &self.bands {
            let (scratch, s_tail) = std::mem::take(&mut scratch_rest).split_at_mut((b1 - b0) * w);
            let (yuyv, o_tail) = std::mem::take(&mut out_rest).split_at_mut((b1 - b0) * w * 2);
            scratch_rest = s_tail;
            out_rest = o_tail;
            jobs.push((b0, b1, scratch, yuyv));
        }
        let band = |(b0, b1, scratch, yuyv): (usize, usize, &mut [Color32], &mut [u8])| {
            if fresh {
                yuyv.copy_from_slice(&background[b0 * w * 2..b1 * w * 2]);
            }
            let clipped = rects.map(|(x0, y0, x1, y1)| (x0, y0.max(b0), x1, y1.min(b1)));
            for &(x0, y0, x1, y1) in clipped.iter().filter(|r| r.1 < r.3) {
                for y in y0..y1 {
                    let r = (y - b0) * w;
                    scratch[r + x0..r + x1].copy_from_slice(&p.background[y * w + x0..y * w + x1]);
                }
            }
            p.draw_moving(&mut Canvas { px: scratch, w, y0: b0, y1: b1 }, n);
            for &(x0, y0, x1, y1) in clipped.iter().filter(|r| r.1 < r.3) {
                for y in y0..y1 {
                    let r = (y - b0) * w;
                    crate::yuv::rgba_row_to_yuyv(bytemuck::cast_slice(&scratch[r..r + w]), x0, x1, &mut yuyv[r * 2..(r + w) * 2]);
                }
            }
        };
        // The last band on this thread: one spawn fewer.
        let last = jobs.pop();
        std::thread::scope(|scope| {
            for job in jobs {
                scope.spawn(move || band(job));
            }
            if let Some(job) = last {
                band(job);
            }
        });
    }

    /// Frame `n` in a new buffer.
    #[cfg(test)]
    pub fn frame(&mut self, n: u64) -> Vec<u8> {
        let mut out = vec![0; self.frame_len()];
        self.frame_into(n, &mut out, true);
        out
    }
}

/// More bands than this buys nothing: the moving rects are ~4 M pixels.
const MAX_BANDS: usize = 8;

/// Split rows `0..h` into at most `n` contiguous bands with about the same
/// number of moving pixels each. Rows nothing moves in join a neighbour.
pub fn bands(rects: &[(usize, usize, usize, usize)], h: usize, n: usize) -> Vec<(usize, usize)> {
    let weight = |y: usize| -> usize { rects.iter().filter(|r| (r.1..r.3).contains(&y)).map(|r| r.2.saturating_sub(r.0)).sum() };
    let total: usize = (0..h).map(weight).sum();
    let n = n.max(1);
    let mut out = Vec::new();
    let (mut start, mut acc) = (0, 0);
    for y in 0..h {
        acc += weight(y);
        // Close a band once it holds its share of the work done so far.
        if out.len() + 1 < n && acc * n >= total * (out.len() + 1) && total > 0 {
            out.push((start, y + 1));
            start = y + 1;
        }
    }
    if start < h || out.is_empty() {
        out.push((start, h));
    }
    out
}

pub struct Pattern {
    w: usize,
    h: usize,
    fps: u32,
    input: usize,
    background: Vec<Color32>,
}

/// Rows `y0..y1` of a `w`-wide frame; drawing outside them is clipped, so a
/// band can be drawn on its own with the whole frame's coordinates.
struct Canvas<'a> {
    px: &'a mut [Color32],
    w: usize,
    y0: usize,
    y1: usize,
}

impl<'a> Canvas<'a> {
    fn whole(px: &'a mut [Color32], w: usize) -> Self {
        let h = px.len() / w.max(1);
        Self { px, w, y0: 0, y1: h }
    }
}

fn fill(c: &mut Canvas, x0: usize, y0: usize, x1: usize, y1: usize, col: Color32) {
    let w = c.w;
    let x1 = x1.min(w);
    for y in y0.max(c.y0)..y1.min(c.y1) {
        let r = (y - c.y0) * w;
        c.px[r + x0.min(x1)..r + x1].fill(col);
    }
}

/// Seven-segment digits: no font rasteriser in a capture thread.
const SEGMENTS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];

#[allow(clippy::too_many_arguments)] // a drawing primitive: position, size, glyph, colours
fn digit(c: &mut Canvas, x: usize, y: usize, dw: usize, dh: usize, d: u8, on: Color32, off: Color32) {
    let t = (dw / 6).max(2);
    let half = dh / 2;
    // a b c d e f g
    let rects = [
        (x + t, y, x + dw - t, y + t),
        (x + dw - t, y + t, x + dw, y + half),
        (x + dw - t, y + half, x + dw, y + dh - t),
        (x + t, y + dh - t, x + dw - t, y + dh),
        (x, y + half, x + t, y + dh - t),
        (x, y + t, x + t, y + half),
        (x + t, y + half - t / 2, x + dw - t, y + half + t - t / 2),
    ];
    for (i, (x0, y0, x1, y1)) in rects.into_iter().enumerate() {
        let lit = SEGMENTS[d as usize % 10] & (1 << i) != 0;
        fill(c, x0, y0, x1, y1, if lit { on } else { off });
    }
}

/// Draw `text` (digits and ':') right-aligned-free, fitted to the box.
fn seven_seg(c: &mut Canvas, (x0, y0, x1, y1): (usize, usize, usize, usize), text: &str, on: Color32, off: Color32) {
    let n = text.chars().count().max(1) as f32;
    let dh = y1 - y0;
    let dw = ((x1 - x0) as f32 / n * 0.8).min(dh as f32 * 0.55) as usize;
    let step = ((x1 - x0) as f32 / n) as usize;
    for (i, ch) in text.chars().enumerate() {
        let x = x0 + i * step + (step - dw) / 2;
        match ch {
            ':' => {
                let s = (dw / 6).max(2);
                let cx = x + dw / 2 - s / 2;
                fill(c, cx, y0 + dh / 3 - s / 2, cx + s, y0 + dh / 3 + s / 2, on);
                fill(c, cx, y0 + 2 * dh / 3 - s / 2, cx + s, y0 + 2 * dh / 3 + s / 2, on);
            }
            ch => digit(c, x, y0, dw, dh, ch.to_digit(10).unwrap_or(0) as u8, on, off),
        }
    }
}

/// `MM:SS:FF` for frame `n` at `fps`.
pub fn timecode(n: u64, fps: u32) -> String {
    let fps = fps.max(1) as u64;
    let (ff, s) = (n % fps, n / fps);
    format!("{:02}:{:02}:{:02}", (s / 60) % 100, s % 60, ff)
}

/// Left edge of the sweeping bar on frame `n`. It advances exactly one bar
/// width per frame and crosses the frame in two seconds.
pub fn sweep_x(n: u64, w: usize, fps: u32) -> (usize, usize) {
    let steps = (fps.max(1) as usize * 2).max(1);
    let bar = (w / steps).max(1);
    ((n as usize % steps) * bar, bar)
}

/// The frame to make after publishing frame `n`, `elapsed` after frame 0
/// was due, and how many frames that skips. Frame `k` is due at `k *
/// period`. Normally `n + 1`; if frame `n + 1` is already due, every frame
/// whose time has passed is skipped and the next one still in the future is
/// made, so it can go out on time -- a card drops frames rather than
/// queueing them.
pub fn next_frame(n: u64, elapsed: std::time::Duration, period: std::time::Duration) -> (u64, u64) {
    let due_now = (elapsed.as_nanos() / period.as_nanos().max(1)) as u64;
    let next = (n + 1).max(due_now + 1);
    (next, next - n - 1)
}

/// Whether `late` frames skipped in total is worth a log line, given the
/// count `logged` at the last one: the first skip, then each time the count
/// passes another power of two, so the log thins out as a slow source keeps
/// falling behind. The old check (`late.is_power_of_two()`) repeated the same
/// line every frame while the count sat on a power of two.
pub fn log_skips(late: u64, logged: u64) -> bool {
    late > 0 && (logged == 0 || late.ilog2() > logged.ilog2())
}

/// Which lamp is lit on frame `n`: one per frame, `fps` lamps.
pub fn lamp(n: u64, fps: u32) -> usize {
    (n % fps.max(1) as u64) as usize
}

impl Pattern {
    pub fn new(w: usize, h: usize, fps: u32, input: usize) -> Self {
        let mut p = Self { w, h, fps, input, background: vec![BG; w * h] };
        p.draw_static();
        p
    }

    fn draw_static(&mut self) {
        let (w, h) = (self.w, self.h);
        let l = Layout { w, h };
        let fps = self.fps;
        let input = self.input;
        let c = &mut Canvas::whole(&mut self.background, w);

        // Resolution blocks: vertical 1px lines, horizontal 1px lines, 1px
        // and 2px checkerboards.
        let (by0, by1) = (l.y(0.77), l.y(0.95));
        for (i, kind) in [0, 1, 2, 3].into_iter().enumerate() {
            let bx0 = l.x(0.04 + i as f32 * 0.115);
            let bx1 = l.x(0.04 + i as f32 * 0.115 + 0.1);
            for y in by0..by1 {
                for x in bx0..bx1 {
                    let on = match kind {
                        0 => x % 2 == 0,
                        1 => y % 2 == 0,
                        2 => (x + y) % 2 == 0,
                        _ => (x / 2 + y / 2) % 2 == 0,
                    };
                    c.px[y * w + x] = if on { LIT } else { Color32::BLACK };
                }
            }
        }

        // Ramps: grey, then R, G, B, stacked.
        let (rx0, rx1) = (l.x(0.52), l.x(0.96));
        let rows = [(1, 1, 1), (1, 0, 0), (0, 1, 0), (0, 0, 1)];
        let band = (by1 - by0) / rows.len();
        for (i, (r, g, b)) in rows.into_iter().enumerate() {
            for x in rx0..rx1 {
                let v = ((x - rx0) * 255 / (rx1 - rx0 - 1).max(1)) as u8;
                let col = Color32::from_rgb(v * r, v * g, v * b);
                for y in by0 + i * band..by0 + (i + 1) * band {
                    c.px[y * w + x] = col;
                }
            }
        }

        // Panels behind the moving parts, and the unlit lamps.
        let (lx0, ly0, lx1, ly1) = l.lamp_row();
        fill(c, lx0, ly0, lx1, ly1, PANEL);
        let cells = fps.max(1) as usize;
        let cw = (lx1 - lx0) / cells;
        for i in 0..cells {
            let x = lx0 + i * cw;
            fill(c, x + 2, ly0 + 2, x + cw.saturating_sub(2), ly1 - 2, DIM);
        }
        let (sx0, sy0, sx1, sy1) = l.strip();
        fill(c, sx0, sy0, sx1, sy1, PANEL);
        seven_seg(c, l.input_number(), &input.to_string(), Color32::from_rgb(245, 190, 60), PANEL);

        // Border and corner marks: TL red, TR green, BL blue, BR yellow.
        let b = 4.min(w / 2).min(h / 2);
        fill(c, 0, 0, w, b, LIT);
        fill(c, 0, h - b, w, h, LIT);
        fill(c, 0, 0, b, h, LIT);
        fill(c, w - b, 0, w, h, LIT);
        let m = (h / 12).max(4);
        let t = (m / 5).max(2);
        for (cx, cy, col) in [
            (b, b, Color32::RED),
            (w - b - m, b, Color32::GREEN),
            (b, h - b - m, Color32::BLUE),
            (w - b - m, h - b - m, Color32::YELLOW),
        ] {
            fill(c, cx, cy, cx + m, cy + m, col);
            fill(c, cx + t, cy + t, cx + m - t, cy + m - t, BG);
        }
    }

    #[cfg(test)]
    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// Frame `n` in RGBA; the reference `YuyvSource` is tested against.
    #[cfg(test)]
    pub fn frame(&self, n: u64) -> Vec<Color32> {
        let mut px = self.background.clone();
        self.draw_moving(&mut Canvas::whole(&mut px, self.w), n);
        px
    }

    /// Everything that changes between frames lies inside these, the sweep
    /// as its whole band (the bar's last position must be cleared too).
    fn moving_rects(&self) -> [(usize, usize, usize, usize); 4] {
        let l = Layout { w: self.w, h: self.h };
        let (y0, y1) = l.sweep();
        [l.lamp_row(), l.strip(), l.timecode(), (0, y0, self.w, y1)]
    }

    fn draw_moving(&self, c: &mut Canvas, n: u64) {
        let (w, h) = (self.w, self.h);
        let l = Layout { w, h };

        let (lx0, ly0, lx1, ly1) = l.lamp_row();
        let cw = (lx1 - lx0) / self.fps.max(1) as usize;
        let x = lx0 + lamp(n, self.fps) * cw;
        fill(c, x + 2, ly0 + 2, x + cw.saturating_sub(2), ly1 - 2, LIT);

        let (sx0, sy0, sx1, sy1) = l.strip();
        let bw = (sx1 - sx0) / 32;
        for bit in 0..32 {
            let on = (n >> (31 - bit)) & 1 == 1;
            let x = sx0 + bit * bw;
            fill(c, x + 2, sy0 + 2, x + bw - 2, sy1 - 2, if on { LIT } else { DIM });
        }

        seven_seg(c, l.timecode(), &timecode(n, self.fps), LIT, PANEL);

        let (y0, y1) = l.sweep();
        let (bx, bar) = sweep_x(n, w, self.fps);
        fill(c, bx, y0, bx + bar, y1, if n.is_multiple_of(2) { EVEN } else { ODD });
    }

    /// Read the frame number back from the strip.
    #[cfg(test)]
    pub fn decode_frame_number(&self, px: &[Color32]) -> u64 {
        let l = Layout { w: self.w, h: self.h };
        let (sx0, sy0, sx1, sy1) = l.strip();
        let bw = (sx1 - sx0) / 32;
        let y = (sy0 + sy1) / 2;
        (0..32).fold(0u64, |acc, bit| {
            let c = px[y * self.w + sx0 + bit * bw + bw / 2];
            (acc << 1) | (c == LIT) as u64
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_yuyv_source_matches_converting_the_whole_frame() {
        let pattern = Pattern::new(320, 180, 60, 1);
        let reference = Pattern::new(320, 180, 60, 1);
        let mut source = YuyvSource::new(pattern);
        for n in [0, 1, 2, 37, 59, 60, 61, 500] {
            let whole = crate::yuv::rgba_to_yuyv(bytemuck::cast_slice(&reference.frame(n)), 320, 180);
            assert!(source.frame(n) == whole, "frame {n} differs");
        }
    }

    #[test]
    fn a_reused_buffer_gets_the_same_frame_as_a_fresh_one() {
        let (w, h) = (322, 182);
        let reference = Pattern::new(w, h, 60, 2);
        let mut source = YuyvSource::new(Pattern::new(w, h, 60, 2));
        // Two buffers taking turns, as the pool hands them out.
        let mut bufs = [vec![0u8; w * h * 2], vec![0u8; w * h * 2]];
        for n in 0..130u64 {
            let buf = &mut bufs[n as usize % 2];
            source.frame_into(n, buf, n < 2);
            let whole = crate::yuv::rgba_to_yuyv(bytemuck::cast_slice(&reference.frame(n)), w, h);
            assert!(*buf == whole, "frame {n} differs");
        }
    }

    #[test]
    fn bands_cover_every_row_once_and_share_the_work() {
        let p = Pattern::new(3840, 2160, 60, 1);
        let rects = p.moving_rects();
        for n in [1, 2, 3, 8, 16] {
            let b = bands(&rects, 2160, n);
            assert!(!b.is_empty() && b.len() <= n, "{n}: {b:?}");
            assert_eq!(b[0].0, 0);
            assert_eq!(b.last().unwrap().1, 2160);
            for pair in b.windows(2) {
                assert_eq!(pair[0].1, pair[1].0, "contiguous: {b:?}");
                assert!(pair[0].0 < pair[0].1, "non-empty: {b:?}");
            }
        }
        // Eight bands: none carries more than twice its share.
        let weight = |(a, z): (usize, usize)| -> usize {
            (a..z).map(|y| rects.iter().filter(|r| (r.1..r.3).contains(&y)).map(|r| r.2 - r.0).sum::<usize>()).sum()
        };
        let b = bands(&rects, 2160, 8);
        let total: usize = b.iter().map(|&r| weight(r)).sum();
        for &r in &b {
            assert!(weight(r) * b.len() <= total * 2, "{r:?} of {b:?}");
        }
    }

    #[test]
    fn nothing_moving_is_one_band() {
        assert_eq!(bands(&[], 100, 8), vec![(0, 100)]);
        assert_eq!(bands(&[(0, 10, 5, 20)], 100, 1), vec![(0, 100)]);
    }

    #[test]
    #[ignore = "timing, run with --release --ignored --nocapture"]
    fn time_a_4k_frame() {
        let (w, h) = (3840, 2160);
        let reference = Pattern::new(w, h, 60, 1);
        let mut source = YuyvSource::new(Pattern::new(w, h, 60, 1));
        let t = std::time::Instant::now();
        for n in 0..60 {
            std::hint::black_box(crate::yuv::rgba_to_yuyv(bytemuck::cast_slice(&reference.frame(n)), w, h));
        }
        let old = t.elapsed() / 60;
        let mut bufs = [vec![0u8; w * h * 2], vec![0u8; w * h * 2]];
        for (i, b) in bufs.iter_mut().enumerate() {
            source.frame_into(i as u64, b, true);
        }
        let t = std::time::Instant::now();
        for n in 0..60 {
            let b = &mut bufs[n as usize % 2];
            source.frame_into(n, b, false);
            std::hint::black_box(&b);
        }
        println!("4K frame: whole-frame conversion {old:?}, moving rects into a reused buffer {:?}", t.elapsed() / 60);
    }

    #[test]
    fn on_time_the_next_frame_follows() {
        let p = std::time::Duration::from_micros(16_667);
        // Frame 10 went out 2 ms after it was due: frame 11 is next.
        assert_eq!(next_frame(10, p * 10 + std::time::Duration::from_millis(2), p), (11, 0));
        assert_eq!(next_frame(0, std::time::Duration::ZERO, p), (1, 0));
    }

    #[test]
    fn late_frames_are_skipped_not_queued() {
        let p = std::time::Duration::from_micros(16_667);
        // Frame 10 went out when frame 12 was already due: 11 and 12 are
        // gone, 13 can still be on time.
        assert_eq!(next_frame(10, p * 12 + std::time::Duration::from_millis(1), p), (13, 2));
        // Exactly at frame 11's due time: 11 is already due, so skip it.
        assert_eq!(next_frame(10, p * 11, p), (12, 1));
    }

    #[test]
    fn skips_are_logged_once_per_power_of_two() {
        let mut logged = 0;
        let mut lines = Vec::new();
        for late in [0, 1, 1, 2, 3, 4, 4, 4, 5, 7, 8, 9, 16, 40] {
            if log_skips(late, logged) {
                lines.push(late);
                logged = late;
            }
        }
        assert_eq!(lines, [1, 2, 4, 8, 16, 40]);
    }

    #[test]
    fn timecode_rolls_over_at_the_frame_rate() {
        assert_eq!(timecode(0, 60), "00:00:00");
        assert_eq!(timecode(59, 60), "00:00:59");
        assert_eq!(timecode(60, 60), "00:01:00");
        assert_eq!(timecode(60 * 61 + 7, 60), "01:01:07");
    }

    #[test]
    fn the_sweep_moves_exactly_its_own_width_per_frame() {
        let (x0, bar) = sweep_x(10, 3840, 60);
        let (x1, _) = sweep_x(11, 3840, 60);
        assert_eq!(bar, 32);
        assert_eq!(x1 - x0, bar);
        assert_eq!(sweep_x(120, 3840, 60).0, 0, "wraps every two seconds");
    }

    #[test]
    fn one_lamp_per_frame() {
        let lit: Vec<_> = (0..120).map(|n| lamp(n, 60)).collect();
        assert_eq!(&lit[..3], &[0, 1, 2]);
        assert_eq!(lit[60], 0);
    }

    #[test]
    fn frame_number_round_trips_through_the_strip() {
        let p = Pattern::new(640, 360, 60, 1);
        for n in [0, 1, 59, 60, 12_345, u32::MAX as u64] {
            assert_eq!(p.decode_frame_number(&p.frame(n)), n);
        }
    }

    #[test]
    fn consecutive_frames_differ_and_the_corners_are_marked() {
        let p = Pattern::new(640, 360, 60, 2);
        let (a, b) = (p.frame(0), p.frame(1));
        assert_ne!(a, b);
        let (w, h) = p.size();
        let m = h / 12;
        // Just inside the 4px border, the top-left mark is red.
        assert_eq!(a[(4 + m / 10) * w + 4 + m / 10], Color32::RED);
        assert_eq!(a[(h - 5 - m / 10) * w + w - 5 - m / 10], Color32::YELLOW);
    }
}
