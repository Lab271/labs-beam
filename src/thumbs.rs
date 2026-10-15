// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Picker thumbnails for inputs that are not on screen (ADR 0032).
//!
//! When the controls open, the enabled inputs with no open stream are swept one
//! at a time: open the device, take one frame as a 256x144 still, release the
//! device. At most one extra stream exists at any moment, a stream that is
//! still closing counts, and a device is never opened again until its capture
//! thread has ended and the driver has had `REOPEN_RELEASE_MS` to see it closed
//! (ADR 0013). That holds for streams the wall closes too (a slot dropped, a
//! health reopen): they are stopped and handed to [`Sweep::close_for_wall`], and
//! the gap counts from the thread ending, with a 5 s give-up. When the wall
//! wants a device the sweep gives it up at once (ADR 0008).
//!
//! The state machine is generic over [`Probe`] so it is tested without a
//! device. It is driven from `App::logic`, not `ui` (ADR 0052), and it never
//! touches the video path: stills are sampled, not converted whole.

use std::collections::{HashMap, VecDeque};

use eframe::egui;

use crate::capture::{self, Pixels};
use crate::health::limits::REOPEN_RELEASE_MS;

pub const THUMB_W: usize = 256;
pub const THUMB_H: usize = 144;
/// A device that shows no frame in this long stays a placeholder (Electron's
/// `FRAME_TIMEOUT_MS`).
pub const FRAME_TIMEOUT_MS: f64 = 2500.0;
/// A capture thread still running this long after being told to stop is
/// forgotten, so one hung driver cannot block the sweep for good.
pub const CLOSE_GIVE_UP_MS: f64 = 5000.0;

/// The `(x0, y0, w, h)` of the largest `tw:th` rectangle centred in a `w`x`h`
/// frame: object-fit cover, since the tile is not the wall.
pub fn cover(w: usize, h: usize, tw: usize, th: usize) -> (usize, usize, usize, usize) {
    if w == 0 || h == 0 {
        return (0, 0, 0, 0);
    }
    let (mut x0, mut y0, mut cw, mut ch) = (0, 0, w, h);
    if w * th > h * tw {
        cw = h * tw / th;
        x0 = (w - cw) / 2;
    } else if w * th < h * tw {
        ch = w * th / tw;
        y0 = (h - ch) / 2;
    }
    (x0, y0, cw, ch)
}

/// A 256x144 still of a frame, by nearest-neighbour sampling of the
/// destination pixels only: a 4K frame costs the same 36 864 reads as a small
/// one, never a pass over the source.
pub fn thumbnail(frame: &capture::Frame) -> egui::ColorImage {
    let (w, h) = (frame.width(), frame.height());
    // A zero-size frame, or YUY2 bytes that do not cover it: black, never a panic.
    if w == 0 || h == 0 || matches!(&frame.pixels, Pixels::Yuyv(b) if !crate::yuv::yuyv_fits(b.len(), w, h)) {
        return egui::ColorImage::new([THUMB_W, THUMB_H], vec![egui::Color32::BLACK; THUMB_W * THUMB_H]);
    }
    let (x0, y0, cw, ch) = cover(w, h, THUMB_W, THUMB_H);
    let mut out = Vec::with_capacity(THUMB_W * THUMB_H);
    for ty in 0..THUMB_H {
        let sy = (y0 + ((2 * ty + 1) * ch) / (2 * THUMB_H)).min(h - 1);
        for tx in 0..THUMB_W {
            let sx = (x0 + ((2 * tx + 1) * cw) / (2 * THUMB_W)).min(w - 1);
            out.push(match &frame.pixels {
                Pixels::Rgba(img) => img.pixels[sy * w + sx],
                Pixels::Yuyv(b) => {
                    let pair = (sy * w + (sx & !1)) * 2;
                    let [r, g, bl] = crate::yuv::ycbcr_to_rgb(b[pair + (sx & 1) * 2], b[pair + 1], b[pair + 3]);
                    egui::Color32::from_rgb(r, g, bl)
                }
            });
        }
    }
    egui::ColorImage::new([THUMB_W, THUMB_H], out)
}

/// What the sweep needs of a temporary stream.
pub trait Probe {
    /// Ask it to stop, keeping the handle to see when it has.
    fn stop(&self);
    /// The capture thread has ended, so the device is closed.
    fn is_finished(&self) -> bool;
}

impl Probe for capture::Stream {
    fn stop(&self) {
        capture::Stream::stop(self);
    }
    fn is_finished(&self) -> bool {
        capture::Stream::is_finished(self)
    }
}

pub struct Job<S> {
    pub id: String,
    /// When it was opened; once in `closing`, when it was told to stop.
    pub opened_at: f64,
    pub handle: S,
}

pub struct Sweep<S: Probe> {
    queue: VecDeque<String>,
    current: Option<Job<S>>,
    closing: Vec<Job<S>>,
    /// Streams the wall closed (a slot dropped, or a health reopen): their device
    /// stays busy until the thread ends + `REOPEN_RELEASE_MS`, but they never hold
    /// back the sweep's other devices (unlike `closing`).
    wall_closing: Vec<Job<S>>,
    /// Per device, until when the driver is still letting go of it.
    released_until: HashMap<String, f64>,
}

impl<S: Probe> Sweep<S> {
    pub fn new() -> Self {
        Self { queue: VecDeque::new(),
            current: None,
            closing: Vec::new(),
            wall_closing: Vec::new(),
            released_until: HashMap::new() }
    }

    /// Queue a sweep. Ignored, with `false`, while one is running: a second
    /// sweep is never queued (ADR 0032).
    pub fn request(&mut self, ids: Vec<String>) -> bool {
        if self.is_running() {
            return false;
        }
        self.queue = ids.into();
        true
    }

    pub fn is_running(&self) -> bool {
        self.current.is_some() || !self.queue.is_empty()
    }

    /// The sweep holds this device, is closing it, or it was closed too
    /// recently to open again.
    pub fn busy(&self, id: &str, now: f64) -> bool {
        self.current.as_ref().is_some_and(|j| j.id == id)
            || self.closing.iter().any(|j| j.id == id)
            || self.wall_closing.iter().any(|j| j.id == id)
            || self.released_until.get(id).is_some_and(|&t| t > now)
    }

    /// Something closed this device just now: leave the gap before the next
    /// open.
    pub fn note_released(&mut self, id: &str, now: f64) {
        self.released_until.insert(id.to_owned(), now + REOPEN_RELEASE_MS);
    }

    /// The wall wants to open this device. `true` if it may now. Otherwise the
    /// sweep's stream on it is stopped, if any, and the wall waits: the device
    /// is still held, or was closed less than the release gap ago.
    pub fn claim(&mut self, id: &str, now: f64) -> bool {
        if self.busy(id, now) {
            self.cancel(id, now);
            return false;
        }
        true
    }

    /// The wall wants this device: stop the temporary stream on it.
    pub fn cancel(&mut self, id: &str, now: f64) {
        if self.current.as_ref().is_some_and(|j| j.id == id) {
            self.finish(now);
        }
    }

    /// Stop the current job and move it to `closing`.
    pub fn finish(&mut self, now: f64) {
        if let Some(mut job) = self.current.take() {
            job.handle.stop();
            job.opened_at = now;
            self.closing.push(job);
        }
    }

    /// The wall closed this stream (a slot dropped, or a health reopen): stop it
    /// and keep it here until its capture thread has ended, so the device is not
    /// opened again, by the wall or the sweep, before then plus the release gap
    /// (ADR 0013). Never blocks, and never holds back the sweep's other devices.
    pub fn close_for_wall(&mut self, id: String, handle: S, now: f64) {
        handle.stop();
        self.wall_closing.push(Job { id, opened_at: now, handle });
    }

    /// Forget closing jobs whose thread has ended, and those that have not
    /// after [`CLOSE_GIVE_UP_MS`]. Returns the ids given up on.
    pub fn reap(&mut self, now: f64) -> Vec<String> {
        let (gave_up, done) = Self::reap_list(&mut self.closing, now);
        for id in done {
            self.note_released(&id, now);
        }
        gave_up
    }

    /// [`reap`](Self::reap), over the streams the wall closed.
    pub fn reap_wall(&mut self, now: f64) -> Vec<String> {
        let (gave_up, done) = Self::reap_list(&mut self.wall_closing, now);
        for id in done {
            self.note_released(&id, now);
        }
        gave_up
    }

    /// Remove the ended or given-up jobs. Returns `(given up, all removed)`.
    fn reap_list(list: &mut Vec<Job<S>>, now: f64) -> (Vec<String>, Vec<String>) {
        let mut gave_up = Vec::new();
        let mut done = Vec::new();
        list.retain(|j| {
            let finished = j.handle.is_finished();
            if finished || now - j.opened_at >= CLOSE_GIVE_UP_MS {
                if !finished {
                    gave_up.push(j.id.clone());
                }
                done.push(j.id.clone());
                false
            } else {
                true
            }
        });
        (gave_up, done)
    }

    pub fn timed_out(&self, now: f64) -> bool {
        self.current.as_ref().is_some_and(|j| now - j.opened_at >= FRAME_TIMEOUT_MS)
    }

    pub fn current(&self) -> Option<&Job<S>> {
        self.current.as_ref()
    }

    /// Open the next queued device, if allowed: nothing is open or closing,
    /// and the device is free. Devices `skip` says are no longer wanted are
    /// dropped; a busy one is waited for.
    pub fn open_next(&mut self, now: f64, skip: impl Fn(&str) -> bool, open: impl FnOnce(&str) -> S) {
        if self.current.is_some() || !self.closing.is_empty() {
            return;
        }
        while let Some(id) = self.queue.front() {
            if skip(id) {
                self.queue.pop_front();
                continue;
            }
            if self.busy(id, now) {
                // Another queued device may be free: try it first, so one
                // slow release does not hold up the whole sweep.
                if self.queue.iter().skip(1).any(|o| !skip(o) && !self.busy(o, now)) {
                    self.queue.rotate_left(1);
                    continue;
                }
                return;
            }
            let id = self.queue.pop_front().expect("front was Some");
            let handle = open(&id);
            self.current = Some(Job { id, opened_at: now, handle });
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn a_short_yuyv_buffer_gives_black_not_a_panic() {
        let f = capture::Frame::yuyv_unchecked(64, 36, bytes::Bytes::from(vec![128u8; 64 * 36]));
        let t = thumbnail(&f);
        assert_eq!(t.size, [THUMB_W, THUMB_H]);
        assert!(t.pixels.iter().all(|&p| p == egui::Color32::BLACK));
    }

    #[test]
    fn an_odd_width_yuyv_frame_gives_black() {
        let f = capture::Frame::yuyv_unchecked(63, 36, bytes::Bytes::from(vec![128u8; 63 * 36 * 2]));
        let t = thumbnail(&f);
        assert!(t.pixels.iter().all(|&p| p == egui::Color32::BLACK));
    }

    struct Fake {
        stopped: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
    }
    impl Probe for Fake {
        fn stop(&self) {
            self.stopped.store(true, Ordering::Relaxed);
        }
        fn is_finished(&self) -> bool {
            self.finished.load(Ordering::Relaxed)
        }
    }

    type Flags = (Arc<AtomicBool>, Arc<AtomicBool>);

    fn flags() -> Flags {
        (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)))
    }
    fn fake(f: &Flags) -> Fake {
        Fake { stopped: f.0.clone(), finished: f.1.clone() }
    }
    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn no_skip(_: &str) -> bool {
        false
    }

    #[test]
    fn a_wall_closed_stream_holds_its_device_until_its_thread_ends() {
        let mut s = Sweep::<Fake>::new();
        let f = flags();
        s.close_for_wall("a".into(), fake(&f), 0.0);
        assert!(f.0.load(Ordering::Relaxed));
        assert!(!s.claim("a", 600.0));
        f.1.store(true, Ordering::Relaxed);
        assert!(s.reap_wall(1000.0).is_empty());
        assert!(!s.claim("a", 1499.0));
        assert!(s.claim("a", 1500.0));
    }

    #[test]
    fn a_wall_closed_stream_does_not_hold_back_other_devices() {
        let mut s = Sweep::<Fake>::new();
        let (fa, fb) = (flags(), flags());
        s.request(ids(&["b"]));
        s.close_for_wall("a".into(), fake(&fa), 0.0);
        s.open_next(10.0, no_skip, |_| fake(&fb));
        assert_eq!(s.current().unwrap().id, "b");
    }

    #[test]
    fn a_busy_device_at_the_head_does_not_block_a_free_one_behind_it() {
        let mut s = Sweep::<Fake>::new();
        let (fa, fb) = (flags(), flags());
        s.request(ids(&["a", "b"]));
        s.close_for_wall("a".into(), fake(&fa), 0.0);
        s.open_next(10.0, no_skip, |_| fake(&fb));
        assert_eq!(s.current().unwrap().id, "b");
    }

    #[test]
    fn the_sweep_waits_for_a_wall_closed_stream_on_the_same_device() {
        let mut s = Sweep::<Fake>::new();
        let (fa, fb) = (flags(), flags());
        s.request(ids(&["a"]));
        s.close_for_wall("a".into(), fake(&fa), 0.0);
        s.open_next(600.0, no_skip, |_| fake(&fb));
        assert!(s.current().is_none());
        assert!(s.is_running());
        fa.1.store(true, Ordering::Relaxed);
        s.reap_wall(700.0);
        s.open_next(1199.0, no_skip, |_| fake(&fb));
        assert!(s.current().is_none());
        s.open_next(1200.0, no_skip, |_| fake(&fb));
        assert_eq!(s.current().unwrap().id, "a");
    }

    #[test]
    fn a_wall_closed_thread_that_never_ends_is_given_up_after_5_s() {
        let mut s = Sweep::<Fake>::new();
        let f = flags();
        s.close_for_wall("a".into(), fake(&f), 0.0);
        assert!(s.reap_wall(4999.0).is_empty());
        assert_eq!(s.reap_wall(5000.0), ids(&["a"]));
        assert!(s.busy("a", 5499.0));
        assert!(!s.busy("a", 5500.0));
    }

    #[test]
    fn wall_closing_is_not_a_running_sweep() {
        let mut s = Sweep::<Fake>::new();
        let f = flags();
        s.close_for_wall("a".into(), fake(&f), 0.0);
        assert!(!s.is_running());
        assert!(s.request(ids(&["b"])));
    }

    #[test]
    fn two_wall_closes_of_one_device_hold_it_until_both_end() {
        let mut s = Sweep::<Fake>::new();
        let (f1, f2) = (flags(), flags());
        s.close_for_wall("a".into(), fake(&f1), 0.0);
        s.close_for_wall("a".into(), fake(&f2), 100.0);
        f1.1.store(true, Ordering::Relaxed);
        s.reap_wall(200.0);
        assert!(s.busy("a", 5000.0));
        f2.1.store(true, Ordering::Relaxed);
        s.reap_wall(300.0);
        assert!(s.busy("a", 799.0));
        assert!(!s.busy("a", 800.0));
    }

    #[test]
    fn cover_keeps_a_16_9_frame_whole() {
        assert_eq!(cover(1920, 1080, 256, 144), (0, 0, 1920, 1080));
    }

    #[test]
    fn cover_crops_the_sides_of_a_wider_frame() {
        assert_eq!(cover(3840, 1080, 256, 144), (960, 0, 1920, 1080));
    }

    #[test]
    fn cover_crops_top_and_bottom_of_a_4_3_frame() {
        assert_eq!(cover(1440, 1080, 256, 144), (0, 135, 1440, 810));
    }

    #[test]
    fn cover_of_an_empty_frame_is_empty() {
        assert_eq!(cover(0, 1080, 256, 144), (0, 0, 0, 0));
        assert_eq!(cover(1920, 0, 256, 144), (0, 0, 0, 0));
    }

    #[test]
    fn thumbnail_is_256x144_and_keeps_left_and_right() {
        let (w, h) = (400, 200);
        let red = egui::Color32::from_rgb(255, 0, 0);
        let blue = egui::Color32::from_rgb(0, 0, 255);
        let pixels = (0..w * h).map(|i| if i % w < w / 2 { red } else { blue }).collect();
        let t = thumbnail(&capture::Frame::new(w, h, pixels, 1));
        assert_eq!(t.size, [THUMB_W, THUMB_H]);
        assert_eq!(t.pixels[72 * THUMB_W], red);
        assert_eq!(t.pixels[72 * THUMB_W + 255], blue);
    }

    #[test]
    fn thumbnail_reads_yuyv_colours() {
        let (w, h) = (64, 36);
        let rgba: Vec<u8> = (0..w * h).flat_map(|_| [200, 60, 40, 255]).collect();
        let yuyv = crate::yuv::rgba_to_yuyv(&rgba, w, h);
        let t = thumbnail(&capture::Frame::new_yuyv(w, h, bytes::Bytes::from(yuyv), 1));
        let c = t.pixels[72 * THUMB_W + 128];
        for (got, want) in [(c.r(), 200i32), (c.g(), 60), (c.b(), 40)] {
            assert!((got as i32 - want).abs() <= 3, "{c:?}");
        }
    }

    #[test]
    fn a_zero_size_frame_gives_black() {
        let t = thumbnail(&capture::Frame::new(0, 0, Vec::new(), 1));
        assert_eq!(t.size, [THUMB_W, THUMB_H]);
        assert!(t.pixels.iter().all(|&p| p == egui::Color32::BLACK));
    }

    #[test]
    fn a_second_request_while_sweeping_is_ignored() {
        let mut s = Sweep::<Fake>::new();
        assert!(s.request(ids(&["a", "b"])));
        assert!(s.is_running());
        assert!(!s.request(ids(&["c"])));
        let f = flags();
        s.open_next(0.0, no_skip, |_| fake(&f));
        assert!(!s.request(ids(&["c"])));
        assert_eq!(s.current().unwrap().id, "a");
    }

    #[test]
    fn only_one_temporary_stream_at_a_time() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["a", "b"]));
        let (fa, fb) = (flags(), flags());
        s.open_next(0.0, no_skip, |_| fake(&fa));
        let mut opened = 0;
        s.open_next(10.0, no_skip, |_| {
            opened += 1;
            fake(&fb)
        });
        assert_eq!(opened, 0);
        s.finish(100.0);
        assert!(fa.0.load(Ordering::Relaxed));
        // Stopping but not finished counts as a stream: another device waits
        // for it, however long it takes.
        s.open_next(3000.0, no_skip, |_| {
            opened += 1;
            fake(&fb)
        });
        assert_eq!(opened, 0);
        fa.1.store(true, Ordering::Relaxed);
        assert!(s.reap(3000.0).is_empty());
        s.open_next(3000.0, no_skip, |_| {
            opened += 1;
            fake(&fb)
        });
        assert_eq!(opened, 1);
        assert_eq!(s.current().unwrap().id, "b");
    }

    #[test]
    fn the_release_gap_holds_the_same_device_back() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["a", "a"]));
        let (fa, fb) = (flags(), flags());
        s.open_next(0.0, no_skip, |_| fake(&fa));
        s.finish(100.0);
        fa.1.store(true, Ordering::Relaxed);
        s.reap(3000.0);
        let mut opened = 0;
        s.open_next(3499.0, no_skip, |_| {
            opened += 1;
            fake(&fb)
        });
        assert_eq!(opened, 0);
        s.open_next(3500.0, no_skip, |_| {
            opened += 1;
            fake(&fb)
        });
        assert_eq!(opened, 1);
    }

    #[test]
    fn the_wall_reopening_a_closed_slot_waits_out_500_ms() {
        let mut s = Sweep::<Fake>::new();
        s.note_released("a", 1000.0);
        assert!(!s.claim("a", 1100.0));
        assert!(!s.claim("a", 1499.0));
        assert!(s.claim("a", 1500.0));
        assert!(s.claim("other", 1100.0));
    }

    #[test]
    fn the_wall_claiming_a_swept_device_stops_it_and_waits() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["a"]));
        let f = flags();
        s.open_next(0.0, no_skip, |_| fake(&f));
        assert!(!s.claim("a", 100.0));
        assert!(f.0.load(Ordering::Relaxed));
        // Still closing: wait.
        assert!(!s.claim("a", 200.0));
        f.1.store(true, Ordering::Relaxed);
        s.reap(300.0);
        assert!(!s.claim("a", 799.0));
        assert!(s.claim("a", 800.0));
    }

    #[test]
    fn skips_inputs_on_screen_or_gone() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["on_screen", "gone", "b"]));
        let f = flags();
        s.open_next(0.0, |id| id != "b", |id| {
            assert_eq!(id, "b");
            fake(&f)
        });
        assert_eq!(s.current().unwrap().id, "b");
    }

    #[test]
    fn waits_out_the_release_gap_after_a_slot_closes() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["a"]));
        s.note_released("a", 0.0);
        let f = flags();
        s.open_next(100.0, no_skip, |_| fake(&f));
        assert!(s.current().is_none());
        assert!(s.is_running());
        s.open_next(500.0, no_skip, |_| fake(&f));
        assert_eq!(s.current().unwrap().id, "a");
    }

    #[test]
    fn cancel_hands_the_device_back() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["a"]));
        let f = flags();
        s.open_next(0.0, no_skip, |_| fake(&f));
        assert!(s.busy("a", 10.0));
        s.cancel("b", 10.0);
        assert!(!f.0.load(Ordering::Relaxed));
        s.cancel("a", 10.0);
        assert!(f.0.load(Ordering::Relaxed));
        assert!(s.current().is_none());
        // Still held until its thread ends, then for the release gap.
        assert!(s.busy("a", 20.0));
        f.1.store(true, Ordering::Relaxed);
        s.reap(30.0);
        assert!(s.busy("a", 100.0));
        assert!(!s.busy("a", 530.0));
        assert!(!s.is_running());
    }

    #[test]
    fn times_out_after_2500_ms() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["a"]));
        let f = flags();
        s.open_next(1000.0, no_skip, |_| fake(&f));
        assert!(!s.timed_out(3499.0));
        assert!(s.timed_out(3500.0));
    }

    #[test]
    fn a_capture_thread_that_never_ends_is_given_up_after_5_s() {
        let mut s = Sweep::<Fake>::new();
        s.request(ids(&["a"]));
        let f = flags();
        s.open_next(0.0, no_skip, |_| fake(&f));
        s.finish(0.0);
        assert!(s.reap(4999.0).is_empty());
        assert_eq!(s.reap(5000.0), ids(&["a"]));
        assert!(s.busy("a", 5100.0));
        assert!(!s.busy("a", 5500.0));
    }
}
