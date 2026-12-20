// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Capture devices and streams.
//!
//! Each open stream is a thread that writes its latest RGBA frame into a shared
//! slot; the UI thread picks it up once per repaint. A stream is opened per
//! *device*, not per side, so both halves showing one card share it -- the same
//! reason the Electron app releases every side on a device before a reopen.
//!
//! Mock inputs (`--mock`) are generated here rather than stubbed in the UI, so
//! detection reads them through exactly the path a capture card takes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use crate::filelog::{log_error, log_info, log_warn};

#[cfg(windows)]
mod decklink;

pub const MOCK_PREFIX: &str = "mock-input-";
const MOCK_WIDTH: usize = 1280;
const MOCK_HEIGHT: usize = 720;
const MOCK_FPS: u64 = 15;

#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// Stable across restarts and replugging: settings are keyed by it.
    pub id: String,
    pub label: String,
    /// Where the backend opens it. Not the id: list positions shift whenever
    /// a device is added, so a setting keyed by position would follow
    /// whichever camera happened to be enumerated there.
    pub index: Option<String>,
    /// Mock inputs only: draw the motion test pattern at this size and rate
    /// instead of colour bars (`--test-pattern`).
    pub test_pattern: Option<PatternFormat>,
    /// Mock inputs only: misbehave this way (`--mock-fault`).
    pub mock_fault: Option<MockFault>,
    /// Mock inputs only: draw the picture at this aspect ratio inside the
    /// frame with pure black around it, as the Elgato cards fit a source of
    /// another shape into 16:9 (`--mock-shape`, to exercise cropping).
    pub mock_shape: Option<f64>,
}

/// How a mock input misbehaves, to drive the health policy without hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockFault {
    /// Frames keep arriving, all one flat dark colour: a card with no source.
    Dark,
    /// Ten seconds of normal frames, then none: a hung card.
    Stall,
    /// The device cannot be opened.
    Fail,
    /// Another program holds the device: the wall's own error, every attempt (#75).
    Busy,
}

/// How long a `Stall` mock delivers before it stops.
const MOCK_STALL_AFTER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatternFormat {
    pub width: usize,
    pub height: usize,
    pub fps: u32,
}

/// A captured frame, already in egui's pixel format.
///
/// Converted on the capture thread, and handed to egui as an `Arc` with no
/// copy. At 3840x2160 a per-pixel conversion on the UI thread costs several
/// milliseconds a frame per input -- for two 4K60 cards, a large part of the
/// frame budget spent before anything is drawn.
pub struct Frame {
    pub pixels: Pixels,
    width: usize,
    height: usize,
    pub seq: u64,
    pub captured_at: Instant,
}

/// What a frame carries.
pub enum Pixels {
    /// Ready for egui, as an `Arc` it can take without a copy.
    Rgba(Arc<egui::ColorImage>),
    /// The card's own packed 4:2:2 bytes, `Y0 U Y1 V` per pixel pair,
    /// converted to RGB on the GPU (`gpu_video.rs`). On the wall's cards this
    /// is the only 4K format, and converting it on one CPU core took ~49 ms a
    /// frame.
    Yuyv(bytes::Bytes),
}

impl Frame {
    pub fn new(width: usize, height: usize, pixels: Vec<egui::Color32>, seq: u64) -> Self {
        let image = Arc::new(egui::ColorImage::new([width, height], pixels));
        Self { pixels: Pixels::Rgba(image), width, height, seq, captured_at: Instant::now() }
    }
    pub fn new_yuyv(width: usize, height: usize, bytes: bytes::Bytes, seq: u64) -> Self {
        debug_assert_eq!(bytes.len(), width * height * 2);
        Self { pixels: Pixels::Yuyv(bytes), width, height, seq, captured_at: Instant::now() }
    }
    /// A YUY2 frame whose bytes may disagree with its size, to test the readers' guards.
    #[cfg(test)]
    pub fn yuyv_unchecked(width: usize, height: usize, bytes: bytes::Bytes) -> Self {
        Self { pixels: Pixels::Yuyv(bytes), width, height, seq: 1, captured_at: Instant::now() }
    }
    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    /// An averaged RGBA thumbnail for the health check, whatever the format.
    pub fn health_thumbnail(&self, tw: usize, th: usize) -> Vec<u8> {
        match &self.pixels {
            Pixels::Rgba(image) => {
                crate::health::thumbnail(bytemuck::cast_slice(&image.pixels), self.width, self.height, tw, th)
            }
            Pixels::Yuyv(bytes) => crate::yuv::luma_thumbnail(bytes, self.width, self.height, tw, th),
        }
    }
}

/// RGBA bytes to pixels, reusing the allocation when it can.
pub fn pixels_from_rgba(rgba: Vec<u8>) -> Vec<egui::Color32> {
    bytemuck::allocation::try_cast_vec(rgba).unwrap_or_else(|(_, v)| {
        v.as_chunks::<4>().0.iter().map(|p| egui::Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])).collect()
    })
}

/// How many published frames a stream keeps for the paced upload. Up to three
/// more pooled frame buffers per card than the one-slot mailbox held.
pub const RECENT_FRAMES: usize = 4;

#[derive(Default)]
struct Shared {
    /// The newest `RECENT_FRAMES` frames, oldest first (ADR 0055). One mutex,
    /// held for a push and a pop; the Arcs are the same handoff as before.
    recent: Mutex<VecDeque<Arc<Frame>>>,
    error: Mutex<Option<String>>,
}

pub struct Stream {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Stream {
    pub fn open(device: &Device, ctx: egui::Context) -> Self {
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st, d) = (shared.clone(), stop.clone(), device.clone());
        let handle = std::thread::Builder::new()
            .name(format!("capture {}", device.id))
            .spawn(move || {
                let result = if let Some(n) = d.id.strip_prefix(MOCK_PREFIX) {
                    let n = n.parse().unwrap_or(1);
                    match d.test_pattern {
                        Some(f) => {
                            run_test_pattern(n, f, &s, &st, &ctx);
                            Ok(())
                        }
                        None => run_mock(n, d.mock_fault, d.mock_shape, &s, &st, &ctx),
                    }
                } else if let Some(n) = decklink_input(&d.id) {
                    run_decklink(n, &d, &s, &st, &ctx)
                } else {
                    run_camera(&d, &s, &st, &ctx)
                };
                if let Err(e) = result {
                    // A card held by another program fails on every retry;
                    // the app logs that once per episode (`in_use`). After
                    // frames have flowed (preempted mid-stream) it is news.
                    let delivered = !s.recent.lock().unwrap().is_empty();
                    if logs_thread_error(&e, delivered) {
                        log_error!("[Video] {}: {e}", d.label);
                    }
                    *s.error.lock().unwrap() = Some(e);
                    ctx.request_repaint();
                }
            })
            .expect("spawn capture thread");
        Self { shared, stop, handle: Some(handle) }
    }

    /// The newest frame. Health, stills, references and the HUD read this;
    /// only the paced upload in `update_frames` looks further back.
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.shared.recent.lock().unwrap().back().cloned()
    }

    /// Frames newer than `seq`, oldest first: at most `RECENT_FRAMES`.
    pub fn newer_than(&self, seq: u64) -> Vec<Arc<Frame>> {
        self.shared.recent.lock().unwrap().iter().filter(|f| f.seq > seq).cloned().collect()
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().clone()
    }

    /// Ask the capture thread to stop, keeping the handle to see when it has.
    /// `Drop` stores the same flag and then joins, so dropping a stopped
    /// stream later neither blocks nor stops twice.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// The capture thread has ended, so the device is closed.
    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Joined off-thread: a camera blocked in frame() can take a frame
        // interval to notice, and the UI must not stall on an input switch.
        if let Some(h) = self.handle.take() {
            std::thread::spawn(move || {
                let _ = h.join();
            });
        }
    }
}

/// A Blackmagic DeckLink input's number, 1-based, from its WDM device path,
/// which ends in `decklinkcaptureN` (#110). Its frames come from the
/// DeckLink API (`capture/decklink.rs`), and its audio pairs by the number.
pub fn decklink_input(id: &str) -> Option<u32> {
    let id = id.to_ascii_lowercase();
    let i = id.rfind("decklinkcapture")?;
    let rest = &id[i + "decklinkcapture".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|&n| n >= 1)
}

#[cfg(windows)]
fn run_decklink(n: u32, d: &Device, s: &Arc<Shared>, st: &AtomicBool, ctx: &egui::Context) -> Result<(), String> {
    decklink::run(n, d, s, st, ctx)
}

#[cfg(not(windows))]
fn run_decklink(_: u32, _: &Device, _: &Arc<Shared>, _: &AtomicBool, _: &egui::Context) -> Result<(), String> {
    Err("DeckLink inputs are captured on Windows only".into())
}

fn publish(shared: &Shared, frame: Frame, ctx: &egui::Context) {
    {
        let mut recent = shared.recent.lock().unwrap();
        recent.push_back(Arc::new(frame));
        if recent.len() > RECENT_FRAMES {
            recent.pop_front();
        }
    }
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// Mock inputs
// ---------------------------------------------------------------------------

/// `fault`, if any, applies to the last input only, so the others stay
/// healthy to compare against.
pub fn mock_devices(count: usize, test_pattern: Option<PatternFormat>, fault: Option<MockFault>, shape: Option<f64>) -> Vec<Device> {
    (1..=count)
        .map(|i| Device {
            id: format!("{MOCK_PREFIX}{i}"),
            label: match test_pattern {
                Some(f) => format!("Test {i} {}x{}@{}", f.width, f.height, f.fps),
                None => format!("Mock Input {i}"),
            },
            index: None,
            test_pattern,
            mock_fault: fault.filter(|_| i == count),
            mock_shape: shape,
        })
        .collect()
}

const BARS: [[u8; 3]; 7] = [
    [0xc0, 0xc0, 0xc0], [0xc0, 0xc0, 0x00], [0x00, 0xc0, 0xc0], [0x00, 0xc0, 0x00],
    [0xc0, 0x00, 0xc0], [0xc0, 0x00, 0x00], [0x00, 0x00, 0xc0],
];

/// Colour bars plus a sweeping bar, so consecutive frames differ and detection
/// reads the input as live. Each input's bars are rotated by its number, so a
/// glance tells them apart without rasterising a label.
pub fn draw_mock_frame(n: usize, phase: f32, w: usize, h: usize) -> Vec<u8> {
    let mut px = vec![0u8; w * h * 4];
    let bar_h = h * 2 / 3;
    let sweep_w = (w as f32 * 0.012).max(2.0);
    let sweep_x = phase * (w as f32 + sweep_w) - sweep_w;
    for y in 0..h {
        for x in 0..w {
            let mut c = if y < bar_h {
                BARS[(x * BARS.len() / w + n - 1) % BARS.len()]
            } else {
                [0x10, 0x10, 0x14]
            };
            if (x as f32) >= sweep_x && (x as f32) < sweep_x + sweep_w {
                for ch in &mut c {
                    *ch = (*ch as f32 * 0.45 + 255.0 * 0.55) as u8;
                }
            }
            let i = (y * w + x) * 4;
            px[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    px
}

/// A mock frame of `ratio` fitted, shape kept, into the 16:9 mock frame with
/// pure black around it -- what the Elgato driver does to a source of another
/// shape.
fn letterboxed(n: usize, phase: f32, ratio: f64) -> Vec<u8> {
    let (w, h) = (MOCK_WIDTH, MOCK_HEIGHT);
    let frame_ratio = w as f64 / h as f64;
    let (cw, ch) = if ratio > frame_ratio {
        (w, ((h as f64 * frame_ratio / ratio).round() as usize).max(2))
    } else {
        (((w as f64 * ratio / frame_ratio).round() as usize).max(2), h)
    };
    let content = draw_mock_frame(n, phase, cw, ch);
    let mut px = vec![0u8; w * h * 4];
    for p in px.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    let (x0, y0) = ((w - cw) / 2, (h - ch) / 2);
    for y in 0..ch {
        let dst = ((y0 + y) * w + x0) * 4;
        px[dst..dst + cw * 4].copy_from_slice(&content[y * cw * 4..(y + 1) * cw * 4]);
    }
    px
}

/// The error the busy mock fails with: the wall's own (#75).
const MOCK_BUSY_ERROR: &str = "Could not capture frame: Hardware MFT failed to start streaming due to lack of hardware resources. (0xC00D3704)";

/// Whether the capture thread logs the error it ended with. A card held by
/// another program before any frame is the app's to log, once per episode
/// (`in_use::Episode`); after frames flowed it is news (preempted).
fn logs_thread_error(error: &str, frame_delivered: bool) -> bool {
    frame_delivered || crate::in_use::classify(error).is_none()
}

fn run_mock(n: usize, fault: Option<MockFault>, shape: Option<f64>, shared: &Shared, stop: &AtomicBool, ctx: &egui::Context) -> Result<(), String> {
    if fault == Some(MockFault::Fail) {
        return Err("could not open (--mock-fault=fail)".into());
    }
    if fault == Some(MockFault::Busy) {
        return Err(MOCK_BUSY_ERROR.into());
    }
    let period = Duration::from_millis(1000 / MOCK_FPS);
    let start = Instant::now();
    let mut seq = 0;
    while !stop.load(Ordering::Relaxed) {
        let stalled = fault == Some(MockFault::Stall) && start.elapsed() >= MOCK_STALL_AFTER;
        if !stalled {
            let pixels = if fault == Some(MockFault::Dark) {
                // The near-black a card shows with nothing plugged in.
                vec![egui::Color32::from_rgb(10, 10, 12); MOCK_WIDTH * MOCK_HEIGHT]
            } else {
                let phase = (start.elapsed().as_secs_f32() / 4.0).fract();
                pixels_from_rgba(match shape {
                    Some(ratio) => letterboxed(n, phase, ratio),
                    None => draw_mock_frame(n, phase, MOCK_WIDTH, MOCK_HEIGHT),
                })
            };
            seq += 1;
            publish(shared, Frame::new(MOCK_WIDTH, MOCK_HEIGHT, pixels, seq), ctx);
        }
        std::thread::sleep(period);
    }
    Ok(())
}

/// `--test-pattern`: frames on an absolute schedule, so the rate is exactly
/// `fps` on average rather than drifting by the time each frame takes to draw.
/// Each frame is made ahead and published at its due time, as a card delivers
/// on its clock. A frame that cannot be made in time is skipped, not queued,
/// the way a capture card drops rather than buffers -- and logged, because
/// then the *source* is the bottleneck and the renderer's numbers mean
/// nothing.
///
/// Every 120 frames a line says where a frame's time went: making it, waking
/// late from the sleep until its due time, publishing it (#9).
fn run_test_pattern(n: usize, f: PatternFormat, shared: &Shared, stop: &AtomicBool, ctx: &egui::Context) {
    use crate::testpattern::{YuyvSource, Pattern, next_frame, log_skips};
    let mut source = YuyvSource::new(Pattern::new(f.width, f.height, f.fps, n));
    let mut pool = crate::frame_pool::FramePool::new();
    let period = Duration::from_secs_f64(1.0 / f.fps.max(1) as f64);
    let start = Instant::now();
    let (mut late, mut logged) = (0u64, 0u64);
    let mut frame = 0u64;
    let (mut making, mut oversleep, mut publishing, mut count) = (Duration::ZERO, Duration::ZERO, Duration::ZERO, 0u32);
    let mut window = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let t0 = Instant::now();
        // YUY2, as the wall's cards deliver at 4K, so the test exercises the
        // same GPU conversion path a real input takes. Into a buffer an
        // earlier frame used, once the UI has let go of it.
        let (mut buf, fresh) = pool.take_reusable(source.frame_len());
        source.frame_into(frame, &mut buf, fresh);
        let t1 = Instant::now();
        let due = start + period.mul_f64(frame as f64);
        if t1 < due {
            std::thread::sleep(due - t1);
        }
        let t2 = Instant::now();
        // seq starts at 1 like every other source; the pattern counts from 0.
        publish(shared, Frame::new_yuyv(f.width, f.height, pool.share(buf), frame + 1), ctx);
        let t3 = Instant::now();
        making += t1 - t0;
        oversleep += t2.saturating_duration_since(due.max(t1));
        publishing += t3 - t2;
        count += 1;

        let (next, skipped) = next_frame(frame, t3.saturating_duration_since(start), period);
        late += skipped;
        frame = next;
        if log_skips(late, logged) {
            log_warn!("[TestPattern] input {n}: source fell behind, {late} frames skipped so far");
            logged = late;
        }
        if count == 120 {
            let ms = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(count);
            log_info!("[TestPattern] input {n}: {:.1} fps published; per frame {:.2} ms making, {:.2} ms waking late, {:.2} ms publishing; {late} skipped in total, {} buffers",
                f64::from(count) / window.elapsed().as_secs_f64(), ms(making), ms(oversleep), ms(publishing), pool.allocated);
            (making, oversleep, publishing, count) = (Duration::ZERO, Duration::ZERO, Duration::ZERO, 0);
            window = Instant::now();
        }
    }
}

// ---------------------------------------------------------------------------
// Real capture devices
// ---------------------------------------------------------------------------

#[cfg(feature = "camera")]
mod camera {
    use super::*;
    use nokhwa::pixel_format::RgbAFormat;
    use nokhwa::utils::{ApiBackend, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType};

    const PREFIX: &str = "camera-";

    /// Ask for camera permission. macOS needs this before `query` returns
    /// anything; elsewhere it completes immediately.
    pub fn initialize(on_done: impl Fn(bool) + Send + Sync + 'static) {
        nokhwa::nokhwa_initialize(on_done);
    }

    pub fn devices() -> Vec<Device> {
        match nokhwa::query(ApiBackend::Auto) {
            Ok(list) => list
                .into_iter()
                .map(|info| {
                    // misc() is AVFoundation's uniqueID on macOS and the
                    // device's symbolic link on Windows: both survive a
                    // restart and a replug into the same port.
                    let stable = info.misc();
                    let key = if stable.trim().is_empty() { info.index().as_string() } else { stable };
                    Device {
                        id: format!("{PREFIX}{key}"),
                        label: info.human_name(),
                        index: Some(info.index().as_string()),
                        test_pattern: None,
                        mock_fault: None,
                        mock_shape: None,
                    }
                })
                .collect(),
            Err(e) => {
                log_error!("[Devices] device query failed: {e}");
                Vec::new()
            }
        }
    }

    pub fn run(d: &Device, shared: &Shared, stop: &AtomicBool, ctx: &egui::Context) -> Result<(), String> {
        let raw = d.index.as_deref().ok_or("not a camera")?;
        let index = match raw.parse::<u32>() {
            Ok(i) => CameraIndex::Index(i),
            Err(_) => CameraIndex::String(raw.to_owned()),
        };
        let format = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::AbsoluteHighestResolution);
        let mut cam = nokhwa::Camera::new(index, format).map_err(|e| e.to_string())?;
        cam.open_stream().map_err(|e| e.to_string())?;
        // The negotiated format, pixel format and rate included: the wall's
        // ~13 fps came down to which native format nokhwa had picked, and
        // only "3840x2160" was logged.
        let f = cam.camera_format();
        log_info!("[Video] {} stream: {}x{} {:?} @ {}fps", d.label, f.resolution().width_x,
            f.resolution().height_y, f.format(), f.frame_rate());
        let mut seq = 0;
        let mut pool = crate::frame_pool::FramePool::new();
        // Where a frame's time goes, once per 120 frames: waiting for the
        // card, or copying/converting it on this one thread.
        let (mut read_time, mut convert_time, mut n) = (Duration::ZERO, Duration::ZERO, 0u32);
        let mut window = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            let t0 = Instant::now();
            seq += 1;
            let (frame, t1) = next_frame(&mut cam, &mut pool, seq)?;
            let t2 = Instant::now();
            publish(shared, frame, ctx);
            read_time += t1 - t0;
            convert_time += t2 - t1;
            n += 1;
            if n == 120 {
                let secs = window.elapsed().as_secs_f64();
                log_info!("[Video] {}: {:.1} fps delivered; per frame {:.1} ms waiting for the card, {:.1} ms copying/converting; {} frame buffers",
                    d.label, f64::from(n) / secs,
                    read_time.as_secs_f64() * 1000.0 / f64::from(n),
                    convert_time.as_secs_f64() * 1000.0 / f64::from(n),
                    pool.allocated);
                (read_time, convert_time, n) = (Duration::ZERO, Duration::ZERO, 0);
                window = Instant::now();
            }
        }
        let _ = cam.stop_stream();
        Ok(())
    }

    /// One frame, and when the card handed it over.
    ///
    /// Windows: the patched bindings lend the locked Media Foundation buffer
    /// (`vendor/nokhwa-bindings-windows`, PATCHED.md), and a YUY2 frame is
    /// copied once, into a pooled buffer whose pages are already mapped. It
    /// used to be copied twice, each time into a fresh 16.6 MB allocation:
    /// into a `Vec` in the bindings, then into `Bytes` in nokhwa's `Buffer`
    /// (#7).
    #[cfg(windows)]
    fn next_frame(cam: &mut nokhwa::Camera, pool: &mut crate::frame_pool::FramePool, seq: u64) -> Result<(Frame, Instant), String> {
        let format = cam.camera_format();
        let res = format.resolution();
        let (w, h) = (res.width_x as usize, res.height_y as usize);
        let raw = cam.frame_raw().map_err(|e| e.to_string())?;
        let got = Instant::now();
        if format.format() == FrameFormat::YUYV && w % 2 == 0 && raw.len() == w * h * 2 {
            let mut buf = pool.take(raw.len());
            buf.extend_from_slice(&raw);
            return Ok((Frame::new_yuyv(w, h, pool.share(buf), seq), got));
        }
        // Not 4K YUY2 as the wall's cards send, or the bytes disagree with
        // the format: decode as before, and re-read the format afterwards,
        // as `frame()` does before every frame.
        let buf = nokhwa::Buffer::new(res, &raw, format.format());
        let _ = cam.refresh_camera_format();
        let img = buf.decode_image::<RgbAFormat>().map_err(|e| e.to_string())?;
        Ok((Frame::new(img.width() as usize, img.height() as usize, pixels_from_rgba(img.into_raw()), seq), got))
    }

    /// Elsewhere nokhwa's `Buffer` already shares its bytes (`buffer_bytes`
    /// is a refcount, not a copy), so YUY2 goes to the GPU as it arrived.
    #[cfg(not(windows))]
    fn next_frame(cam: &mut nokhwa::Camera, _pool: &mut crate::frame_pool::FramePool, seq: u64) -> Result<(Frame, Instant), String> {
        let buf = cam.frame().map_err(|e| e.to_string())?;
        let got = Instant::now();
        let res = buf.resolution();
        let (w, h) = (res.width_x as usize, res.height_y as usize);
        if buf.source_frame_format() == FrameFormat::YUYV && w % 2 == 0 && buf.buffer().len() == w * h * 2 {
            return Ok((Frame::new_yuyv(w, h, buf.buffer_bytes(), seq), got));
        }
        let img = buf.decode_image::<RgbAFormat>().map_err(|e| e.to_string())?;
        Ok((Frame::new(img.width() as usize, img.height() as usize, pixels_from_rgba(img.into_raw()), seq), got))
    }
}

#[cfg(feature = "camera")]
pub use camera::{devices as camera_devices, initialize as camera_initialize};

#[cfg(feature = "camera")]
fn run_camera(d: &Device, s: &Shared, st: &AtomicBool, ctx: &egui::Context) -> Result<(), String> {
    camera::run(d, s, st, ctx)
}

#[cfg(not(feature = "camera"))]
pub fn camera_initialize(on_done: impl Fn(bool) + Send + Sync + 'static) {
    on_done(false);
}

#[cfg(not(feature = "camera"))]
pub fn camera_devices() -> Vec<Device> {
    Vec::new()
}

#[cfg(not(feature = "camera"))]
fn run_camera(_: &Device, _: &Shared, _: &AtomicBool, _: &egui::Context) -> Result<(), String> {
    Err("built without the `camera` feature".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::in_use::Problem;

    #[test]
    fn an_in_use_error_before_any_frame_is_left_to_the_app() {
        assert!(!logs_thread_error(MOCK_BUSY_ERROR, false));
    }

    #[test]
    fn an_in_use_error_after_frames_is_logged() {
        assert!(logs_thread_error(MOCK_BUSY_ERROR, true));
    }

    #[test]
    fn any_other_error_is_logged() {
        for f in [false, true] {
            assert!(logs_thread_error("could not open (--mock-fault=fail)", f));
        }
    }

    #[test]
    fn decklink_inputs_are_numbered_by_their_device_path() {
        let id = r"camera-\\?\decklink#avstream#6&29f5cae&0&0#{e5323777-f976-4f5b-9b55-b94699c46e44}\decklinkcapture3";
        assert_eq!(decklink_input(id), Some(3));
        assert_eq!(decklink_input(&id.to_uppercase()), Some(3));
        assert_eq!(decklink_input(r"camera-\\?\pci#ven_12ab&dev_0710#4&381bec2"), None);
        assert_eq!(decklink_input("decklinkcapture"), None);
        assert_eq!(decklink_input("decklinkcapture0"), None);
    }

    #[test]
    fn the_busy_mock_is_classified_in_use() {
        assert_eq!(crate::in_use::classify(MOCK_BUSY_ERROR), Some(Problem::InUse));
    }
}
