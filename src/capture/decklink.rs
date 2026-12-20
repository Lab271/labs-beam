// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! A Blackmagic DeckLink input, captured through the DeckLink API (#110).
//!
//! Windows lists each DeckLink input as a WDM device (`Blackmagic WDM
//! Capture`), and Beam keeps that device's id, so settings and the pickers
//! treat it like any other input. But Media Foundation cannot open it
//! (`MF_E_INVALIDMEDIATYPE` on activation), and its DirectShow face offers
//! every mode the card knows and delivers only the one the source sends. So
//! the frames come from the DeckLink API instead, with format detection on:
//! the card tells Beam the source's mode and follows it when it changes.
//!
//! The id ends in `decklinkcaptureN`; the API's input with sub-device index
//! N-1 is the same input (measured on the wall: "DeckLink 8K Pro (1)" is
//! sub-device 0 and `decklinkcapture1`).
//!
//! Frames arrive on the DeckLink's own thread, through the callback, and are
//! published from there: UYVY swapped into YUY2 while it is copied out of
//! the card's buffer (the GPU path takes YUY2), BGRA from an RGB source as
//! RGBA. A frame without a source is black, flagged by the card; it is
//! published like the dark frames an Elgato shows, and health reads it as
//! no signal. The picture is the source's own size, unscaled: there is no
//! box to crop to, unlike the Elgato's 3840x2160 (#40).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::core::{BSTR, ComObject, HRESULT, Interface, implement};

use super::{Device, Frame, Shared, pixels_from_rgba, publish};
use crate::decklink_sdk::*;
use crate::filelog::{log_info, log_warn};

/// Capture input `n` (1-based, from the id) until `stop`.
pub fn run(n: u32, d: &Device, shared: &Arc<Shared>, stop: &AtomicBool, ctx: &egui::Context) -> Result<(), String> {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let result = unsafe { capture(n, d, shared, stop, ctx) };
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    result
}

unsafe fn find(n: u32) -> Result<IDeckLink, String> {
    unsafe {
        let it: IDeckLinkIterator = CoCreateInstance(&CLSID_CDECKLINK_ITERATOR, None, CLSCTX_ALL)
            .map_err(|e| format!("the DeckLink API is not available (Blackmagic Desktop Video): {e}"))?;
        loop {
            let mut raw: *mut c_void = std::ptr::null_mut();
            if it.Next(&mut raw).is_err() || raw.is_null() {
                return Err(format!("no DeckLink input with sub-device index {}", n - 1));
            }
            let deck = IDeckLink::from_raw(raw);
            let Ok(attrs) = deck.cast::<IDeckLinkProfileAttributes>() else { continue };
            let mut index = -1i64;
            if attrs.GetInt(ATTR_SUB_DEVICE_INDEX, &mut index).is_ok() && index == i64::from(n) - 1 {
                return Ok(deck);
            }
        }
    }
}

unsafe fn capture(n: u32, d: &Device, shared: &Arc<Shared>, stop: &AtomicBool, ctx: &egui::Context) -> Result<(), String> {
    unsafe {
        let deck = find(n)?;
        let mut name = BSTR::new();
        let _ = deck.GetDisplayName(&mut name);
        let input: IDeckLinkInput = deck.cast().map_err(|e| format!("{name} has no input: {e}"))?;
        let obj = ComObject::new(Callback {
            label: d.label.clone(),
            input: Mutex::new(Some(input.clone())),
            shared: shared.clone(),
            ctx: ctx.clone(),
            pool: Mutex::new(crate::frame_pool::FramePool::new()),
            current: Mutex::new(Some((MODE_HD1080P6000, FORMAT_8BIT_YUV))),
            started: Instant::now(),
            detected: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            frames: AtomicU64::new(0),
        });
        let cb: IDeckLinkInputCallback = obj.to_interface();
        input.SetCallback(cb.as_raw()).ok().map_err(|e| format!("{name}: {e}"))?;
        // Any mode to begin with: detection switches to the source's own on
        // its first frame.
        let started = input
            .EnableVideoInput(MODE_HD1080P6000, FORMAT_8BIT_YUV, INPUT_ENABLE_FORMAT_DETECTION)
            .ok()
            .and_then(|()| input.StartStreams().ok());
        if let Err(e) = started {
            let _ = input.SetCallback(std::ptr::null_mut());
            *obj.input.lock().unwrap() = None;
            // E_ACCESSDENIED when another program captures this input.
            return Err(format!("could not start {name}: {e}"));
        }
        log_info!("[Video] {}: capturing {name} through the DeckLink API, format detection on", d.label);

        let mut last = 0;
        let mut quiet = 0u32;
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            // The card sends frames, black ones without a source, at the
            // mode's rate. None for 5 s is a hung input: end, and health
            // reopens it.
            let now = obj.frames.load(Ordering::Relaxed);
            quiet = if now == last { quiet + 1 } else { 0 };
            last = now;
            if quiet >= 20 {
                break;
            }
        }
        let _ = input.StopStreams();
        let _ = input.DisableVideoInput();
        let _ = input.SetCallback(std::ptr::null_mut());
        *obj.input.lock().unwrap() = None;
        if quiet >= 20 {
            return Err(format!("{name}: no frames for 5 s"));
        }
        Ok(())
    }
}

#[implement(IDeckLinkInputCallback)]
struct Callback {
    label: String,
    /// Held to switch modes; taken out before the input is released, so the
    /// two never keep each other alive.
    input: Mutex<Option<IDeckLinkInput>>,
    shared: Arc<Shared>,
    ctx: egui::Context,
    pool: Mutex<crate::frame_pool::FramePool>,
    /// The display mode and pixel format the input is enabled with.
    current: Mutex<Option<(u32, u32)>>,
    /// When the stream started, and whether the card has reported the
    /// source's mode since: until then its frames are black placeholders in
    /// the starting mode, and a still taken from one showed an input with a
    /// source as black (2026-12-04).
    started: Instant,
    detected: AtomicBool,
    seq: AtomicU64,
    frames: AtomicU64,
}

impl IDeckLinkInputCallback_Impl for Callback_Impl {
    unsafe fn VideoInputFormatChanged(&self, events: u32, mode: *mut c_void, flags: u32) -> HRESULT {
        unsafe {
            let Some(mode) = IDeckLinkDisplayMode::from_raw_borrowed(&mode) else { return HRESULT(0) };
            let rgb = flags & DETECTED_RGB444 != 0;
            let pixel = if rgb { FORMAT_8BIT_BGRA } else { FORMAT_8BIT_YUV };
            // The card repeats the notice (colorspace "changed") after every
            // re-enable: switching again on the same mode looped ~10 times a
            // second and cut 30 fps to ~10 on the wall. Only a real change
            // switches.
            self.detected.store(true, Ordering::Relaxed);
            let wanted = (mode.GetDisplayMode(), pixel);
            {
                let mut current = self.current.lock().unwrap();
                if *current == Some(wanted) {
                    return HRESULT(0);
                }
                *current = Some(wanted);
            }
            let (mut duration, mut scale) = (0i64, 0i64);
            let _ = mode.GetFrameRate(&mut duration, &mut scale);
            let fps = if duration > 0 { scale as f64 / duration as f64 } else { 0.0 };
            log_info!("[Video] {}: the source is {}x{} @ {fps:.2} ('{}'), {}{}", self.label, mode.GetWidth(), mode.GetHeight(),
                fourcc(mode.GetDisplayMode()), if rgb { "RGB" } else { "YUV" },
                if events & INPUT_DISPLAY_MODE_CHANGED != 0 { "" } else { ", same mode" });
            log_info!("[Crop] {}: the DeckLink delivers the source unscaled, {}x{}: no box to crop to", self.label,
                mode.GetWidth(), mode.GetHeight());
            if let Some(input) = self.input.lock().unwrap().as_ref() {
                let _ = input.PauseStreams();
                if let Err(e) = input.EnableVideoInput(mode.GetDisplayMode(), pixel, INPUT_ENABLE_FORMAT_DETECTION).ok() {
                    log_warn!("[Video] {}: could not switch to the source's mode: {e}", self.label);
                }
                let _ = input.FlushStreams();
                let _ = input.StartStreams();
            }
            HRESULT(0)
        }
    }

    unsafe fn VideoInputFrameArrived(&self, frame: *mut c_void, _audio: *mut c_void) -> HRESULT {
        unsafe {
            let Some(f) = IDeckLinkVideoInputFrame::from_raw_borrowed(&frame) else { return HRESULT(0) };
            self.frames.fetch_add(1, Ordering::Relaxed);
            if held_back(f.GetFlags(), self.detected.load(Ordering::Relaxed), self.started.elapsed()) {
                return HRESULT(0);
            }
            let (w, h, stride) = (f.GetWidth().max(0) as usize, f.GetHeight().max(0) as usize, f.GetRowBytes().max(0) as usize);
            let mut bytes: *mut c_void = std::ptr::null_mut();
            if w == 0 || h == 0 || f.GetBytes(&mut bytes).is_err() || bytes.is_null() {
                return HRESULT(0);
            }
            let src = std::slice::from_raw_parts(bytes as *const u8, stride * h);
            let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
            let out = match f.GetPixelFormat() {
                FORMAT_8BIT_YUV if w % 2 == 0 && stride >= w * 2 => {
                    let mut pool = self.pool.lock().unwrap();
                    let mut buf = pool.take(w * h * 2);
                    crate::yuv::uyvy_to_yuyv(src, stride, w, h, &mut buf);
                    (buf.len() == w * h * 2).then(|| Frame::new_yuyv(w, h, pool.share(buf), seq))
                }
                FORMAT_8BIT_BGRA if stride >= w * 4 => {
                    Some(Frame::new(w, h, pixels_from_rgba(crate::yuv::bgra_to_rgba(src, stride, w, h)), seq))
                }
                _ => None,
            };
            if let Some(out) = out {
                publish(&self.shared, out, &self.ctx);
            }
            HRESULT(0)
        }
    }
}

/// How long a new stream may wait for the card to detect the source before
/// its black frames are shown: a source takes ~1-5 s to be detected (5 s at
/// 2160p30 on the wall), and with none at all the black frames are what
/// health needs to see.
const DETECTION_GRACE: Duration = Duration::from_secs(2);

/// Whether a frame is held back rather than published: a frame without a
/// source, before the card has reported one, within the grace period.
fn held_back(flags: u32, detected: bool, since_start: Duration) -> bool {
    flags & FRAME_HAS_NO_INPUT_SOURCE != 0 && !detected && since_start < DETECTION_GRACE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_frames_wait_for_detection_but_not_forever() {
        let none = FRAME_HAS_NO_INPUT_SOURCE;
        assert!(held_back(none, false, Duration::from_millis(500)));
        assert!(!held_back(none, true, Duration::from_millis(500)), "detected: a real no-signal");
        assert!(!held_back(none, false, Duration::from_secs(3)), "no source at all: show black");
        assert!(!held_back(0, false, Duration::ZERO), "a picture is never held");
    }
}
