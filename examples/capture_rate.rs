// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! How fast do capture devices deliver, alone and together?
//!
//! ```sh
//! capture_rate --list
//! capture_rate --match "Game Capture" --seconds 20          # every match, one process
//! capture_rate --match "Game Capture" --nth 0 --seconds 20  # only the first match
//! capture_rate --formats --match Blackmagic                 # every native format (Windows)
//! capture_rate --dshow --match Blackmagic                   # the same through DirectShow
//! capture_rate --decklink                                   # DeckLink inputs, status only
//! capture_rate --decklink --nth 0 --seconds 6               # ...and capture one
//! ```
//!
//! `--formats` skips nokhwa: it lists every media type each matching
//! device's Media Foundation source offers, subtype included (nokhwa drops
//! the ones it cannot decode), and tries to set each and read one frame. For
//! the DeckLink inputs Beam cannot open (#110).
//!
//! Opens each chosen device the way the app does (highest resolution, the
//! patched nokhwa format choice), on its own thread, and reads frames as
//! fast as they come, doing nothing with them. Every 120 frames, and at the
//! end, it prints the rate and the time each read spent waiting.
//!
//! On the wall two Elgato cards gave ~31 fps each when the app opened both,
//! and 60 when it opened one (2026-10-13). Run two cards in one process,
//! then one card in each of two processes at the same time: if the separate
//! processes get 60 each, the limit is in-process (Media Foundation, COM,
//! nokhwa); if they also get ~30, it is the driver or the hardware.

use std::time::{Duration, Instant};

use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{ApiBackend, RequestedFormat, RequestedFormatType};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let seconds: u64 = value("--seconds").and_then(|v| v.parse().ok()).unwrap_or(20);
    let pattern = value("--match").unwrap_or_default().to_lowercase();
    let nth: Option<usize> = value("--nth").and_then(|v| v.parse().ok());

    let (tx, rx) = std::sync::mpsc::channel();
    nokhwa::nokhwa_initialize(move |granted| {
        let _ = tx.send(granted);
    });
    let _ = rx.recv_timeout(Duration::from_secs(30));

    if args.iter().any(|a| a == "--decklink") {
        #[cfg(windows)]
        decklink_probe::run(nth, seconds);
        return;
    }
    if args.iter().any(|a| a == "--dshow") {
        #[cfg(windows)]
        formats::dshow(&pattern);
        return;
    }
    if args.iter().any(|a| a == "--formats") {
        #[cfg(windows)]
        formats::run(&pattern);
        #[cfg(not(windows))]
        eprintln!("--formats is Windows only");
        return;
    }

    let all = nokhwa::query(ApiBackend::Auto).unwrap_or_default();
    if args.iter().any(|a| a == "--list") {
        for (i, info) in all.iter().enumerate() {
            println!("{i}: {} [{}]", info.human_name(), info.index());
        }
        return;
    }
    let matching: Vec<_> = all.into_iter().filter(|i| i.human_name().to_lowercase().contains(&pattern)).collect();
    let chosen: Vec<_> = match nth {
        Some(n) => matching.into_iter().nth(n).into_iter().collect(),
        None => matching,
    };
    if chosen.is_empty() {
        eprintln!("no device matches {pattern:?}");
        std::process::exit(2);
    }
    println!("pid {} reading {} device(s) for {seconds} s", std::process::id(), chosen.len());

    let threads: Vec<_> = chosen.into_iter().map(|info| {
        std::thread::spawn(move || {
            let name = format!("{} [{}]", info.human_name(), info.index());
            let fmt = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::AbsoluteHighestResolution);
            let mut cam = match nokhwa::Camera::new(info.index().clone(), fmt) {
                Ok(c) => c,
                Err(e) => return format!("{name}: open failed: {e}"),
            };
            if let Err(e) = cam.open_stream() {
                return format!("{name}: stream failed: {e}");
            }
            let f = cam.camera_format();
            println!("{name}: {}x{} {:?} @ {}", f.resolution().width_x, f.resolution().height_y, f.format(), f.frame_rate());
            let start = Instant::now();
            let (mut frames, mut waited) = (0u32, Duration::ZERO);
            let (mut win_frames, mut win_start, mut win_wait) = (0u32, Instant::now(), Duration::ZERO);
            while start.elapsed() < Duration::from_secs(seconds) {
                let t = Instant::now();
                if let Err(e) = cam.frame() {
                    return format!("{name}: read failed after {frames} frames: {e}");
                }
                let d = t.elapsed();
                (frames, waited, win_frames, win_wait) = (frames + 1, waited + d, win_frames + 1, win_wait + d);
                if win_frames == 120 {
                    println!("{name}: {:.1} fps, {:.1} ms per read",
                        120.0 / win_start.elapsed().as_secs_f64(), win_wait.as_secs_f64() * 1000.0 / 120.0);
                    (win_frames, win_start, win_wait) = (0, Instant::now(), Duration::ZERO);
                }
            }
            let _ = cam.stop_stream();
            format!("{name}: TOTAL {:.1} fps over {:.0} s, {:.1} ms per read",
                f64::from(frames) / start.elapsed().as_secs_f64(), start.elapsed().as_secs_f64(),
                waited.as_secs_f64() * 1000.0 / f64::from(frames.max(1)))
        })
    }).collect();
    for t in threads {
        println!("{}", t.join().unwrap_or_else(|_| "thread panicked".into()));
    }
}

#[cfg(windows)]
mod formats {
    use std::time::{Duration, Instant};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
    use windows::core::{GUID, PWSTR};

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    pub fn run(pattern: &str) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = MFStartup(MF_API_VERSION, MFSTARTUP_NOSOCKET) {
                eprintln!("MFStartup: {e}");
                return;
            }
            for a in devices() {
                let name = string(&a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME);
                if !name.to_lowercase().contains(pattern) {
                    continue;
                }
                println!("== {name}");
                println!("   {}", string(&a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK));
                device(&a);
            }
        }
    }

    /// DirectShow's view of each matching device: every capability of its
    /// capture pin (Chromium falls back to DirectShow where Media Foundation
    /// cannot open a device).
    pub fn dshow(pattern: &str) {
        use windows::Win32::Media::DirectShow::{IAMStreamConfig, IBaseFilter, ICreateDevEnum, IPin, PINDIR_OUTPUT};
        use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IEnumMoniker, IMoniker};
        use windows::Win32::System::Variant::VARIANT;
        use windows::core::{BSTR, Interface, w};
        const CLSID_SYSTEM_DEVICE_ENUM: GUID = GUID::from_u128(0x62be5d10_60eb_11d0_bd3b_00a0c911ce86);
        const VIDEO_INPUT_CATEGORY: GUID = GUID::from_u128(0x860bb310_5d01_11d0_bd3b_00a0c911ce86);
        const FORMAT_VIDEO_INFO2: GUID = GUID::from_u128(0xf72a76a0_eb0a_11d0_ace4_0000c0cc16ba);
        let r = (|| -> windows::core::Result<()> { unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let devenum: ICreateDevEnum = CoCreateInstance(&CLSID_SYSTEM_DEVICE_ENUM, None, CLSCTX_INPROC_SERVER)?;
            let mut en: Option<IEnumMoniker> = None;
            devenum.CreateClassEnumerator(&VIDEO_INPUT_CATEGORY, &mut en, 0)?;
            let Some(en) = en else { return Ok(()) };
            loop {
                let mut m: [Option<IMoniker>; 1] = [None];
                if en.Next(&mut m, None).is_err() { break }
                let Some(moniker) = m[0].take() else { break };
                let Ok(bag) = moniker.BindToStorage::<_, _, IPropertyBag>(None, None) else { continue };
                let read = |key| {
                    let mut v = VARIANT::default();
                    if bag.Read(key, &mut v, None).is_err() { return String::new() }
                    BSTR::try_from(&v).map(|b| b.to_string()).unwrap_or_default()
                };
                let name = read(w!("FriendlyName"));
                if !name.to_lowercase().contains(pattern) { continue }
                println!("== {name}");
                println!("   {}", read(w!("DevicePath")));
                let filter: IBaseFilter = match moniker.BindToObject(None, None) {
                    Ok(f) => f,
                    Err(e) => { println!("   bind failed: {e}"); continue }
                };
                let pins = filter.EnumPins()?;
                loop {
                    let mut p: [Option<IPin>; 1] = [None];
                    if pins.Next(&mut p, None).is_err() { break }
                    let Some(pin) = p[0].take() else { break };
                    if pin.QueryDirection().ok() != Some(PINDIR_OUTPUT) { continue }
                    let id = pin.QueryId().map(|s| s.to_string().unwrap_or_default()).unwrap_or_default();
                    let Ok(cfg) = pin.cast::<IAMStreamConfig>() else { println!("   pin {id}: no IAMStreamConfig"); continue };
                    let (mut n, mut size) = (0i32, 0i32);
                    cfg.GetNumberOfCapabilities(&mut n, &mut size)?;
                    println!("   pin {id}: {n} capabilities");
                    let mut caps = vec![0u8; size.max(0) as usize + 64];
                    for i in 0..n {
                        let mut mt: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
                        if let Err(e) = cfg.GetStreamCaps(i, &mut mt, caps.as_mut_ptr()) {
                            println!("   [{i}] {e}");
                            continue;
                        }
                        let t = &*mt;
                        let fmt = std::slice::from_raw_parts(t.pbFormat, t.cbFormat as usize);
                        let at = |o: usize| fmt.get(o..o + 4).map(|b| i32::from_le_bytes(b.try_into().unwrap())).unwrap_or(0);
                        let per = fmt.get(40..48).map(|b| i64::from_le_bytes(b.try_into().unwrap())).unwrap_or(0);
                        let bmi = if t.formattype == FORMAT_VIDEO_INFO2 { 72 } else { 48 };
                        let fps = if per > 0 { 10_000_000.0 / per as f64 } else { 0.0 };
                        println!("   [{i}] {} {}x{} @ {fps:.3}{}", fourcc(t.subtype), at(bmi + 4), at(bmi + 8),
                            if t.formattype == FORMAT_VIDEO_INFO2 { " (VideoInfo2)" } else { "" });
                        if !t.pbFormat.is_null() { CoTaskMemFree(Some(t.pbFormat as *const _)) }
                        CoTaskMemFree(Some(mt as *const _));
                    }
                }
            }
            Ok(())
        } })();
        if let Err(e) = r {
            eprintln!("DirectShow: {e}");
        }
    }

    unsafe fn devices() -> Vec<IMFActivate> {
        unsafe {
            let mut attr: Option<IMFAttributes> = None;
            if MFCreateAttributes(&mut attr, 1).is_err() {
                return vec![];
            }
            let Some(attr) = attr else { return vec![] };
            let _ = attr.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID);
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            if MFEnumDeviceSources(&attr, &mut list, &mut count).is_err() || list.is_null() {
                return vec![];
            }
            let out = std::slice::from_raw_parts(list, count as usize).iter().flatten().cloned().collect();
            CoTaskMemFree(Some(list as *const _));
            out
        }
    }

    unsafe fn string(a: &IMFActivate, key: &GUID) -> String {
        unsafe {
            let mut p = PWSTR::null();
            let mut len = 0u32;
            if a.GetAllocatedString(key, &mut p, &mut len).is_err() || p.is_null() {
                return String::new();
            }
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
    }

    fn fourcc(g: GUID) -> String {
        let b = g.data1.to_le_bytes();
        if g.data2 == 0 && g.data3 == 0x0010 && b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
            String::from_utf8_lossy(&b).into_owned()
        } else {
            format!("{g:?}")
        }
    }

    fn ratio(packed: u64) -> String {
        let (n, d) = ((packed >> 32) as u32, packed as u32);
        if d == 0 { "-".into() } else { format!("{:.2}", f64::from(n) / f64::from(d)) }
    }

    unsafe fn describe(mt: &IMFMediaType) -> String {
        unsafe {
            let sub = mt.GetGUID(&MF_MT_SUBTYPE).map(fourcc).unwrap_or_else(|e| format!("? {e}"));
            let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).map(|v| format!("{}x{}", v >> 32, v as u32)).unwrap_or_else(|_| "?x?".into());
            let fps = mt.GetUINT64(&MF_MT_FRAME_RATE).map(ratio).unwrap_or_else(|_| "?".into());
            let max = mt.GetUINT64(&MF_MT_FRAME_RATE_RANGE_MAX).map(ratio).unwrap_or_else(|_| "-".into());
            let il = mt.GetUINT32(&MF_MT_INTERLACE_MODE).map(|v| v.to_string()).unwrap_or_else(|_| "-".into());
            let stride = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|v| (v as i32).to_string()).unwrap_or_else(|_| "-".into());
            format!("{sub} {size} @ {fps} (max {max}) interlace {il} stride {stride}")
        }
    }

    unsafe fn device(a: &IMFActivate) {
        unsafe {
            let source: IMFMediaSource = match a.ActivateObject() {
                Ok(s) => s,
                Err(e) => return println!("   activate failed: {e}"),
            };
            let reader = match MFCreateSourceReaderFromMediaSource(&source, None) {
                Ok(r) => r,
                Err(e) => return println!("   source reader failed: {e}"),
            };
            match reader.GetCurrentMediaType(VIDEO) {
                Ok(mt) => println!("   current: {}", describe(&mt)),
                Err(e) => println!("   current: none ({e})"),
            }
            let mut types = vec![];
            let mut i = 0;
            while let Ok(mt) = reader.GetNativeMediaType(VIDEO, i) {
                println!("   [{i}] {}", describe(&mt));
                types.push(mt);
                i += 1;
            }
            if types.is_empty() {
                println!("   no native media types");
            }
            for (i, mt) in types.iter().enumerate() {
                let r = reader.SetCurrentMediaType(VIDEO, None, mt);
                let read = r.as_ref().map_err(|e| e.to_string()).and_then(|()| one_frame(&reader));
                println!("   try [{i}]: {}", match read { Ok(s) => s, Err(e) => format!("FAILED {e}") });
            }
            let _ = source.Shutdown();
        }
    }

    unsafe fn one_frame(reader: &IMFSourceReader) -> Result<String, String> {
        unsafe {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                let (mut flags, mut ts) = (0u32, 0i64);
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).map_err(|e| e.to_string())?;
                if let Some(s) = sample {
                    let len = s.GetTotalLength().unwrap_or(0);
                    let cur = reader.GetCurrentMediaType(VIDEO).map(|m| describe(&m)).unwrap_or_default();
                    return Ok(format!("frame of {len} bytes after {} ms; now {cur}", start.elapsed().as_millis()));
                }
                if flags != 0 {
                    return Err(format!("no sample, stream flags {flags:#x}"));
                }
            }
            Err("no frame in 3 s".into())
        }
    }
}

#[cfg(windows)]
#[path = "../src/decklink_sdk.rs"]
mod decklink_sdk;

/// The DeckLink API's view of the inputs (#110): what each is, whether it
/// sees a signal and in which mode, and -- for `--nth` -- a capture with
/// format detection on, as Beam would run it.
#[cfg(windows)]
mod decklink_probe {
    use super::decklink_sdk::*;
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::core::{BSTR, ComObject, HRESULT, Interface, implement};

    pub fn run(nth: Option<usize>, seconds: u64) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let it: IDeckLinkIterator = match CoCreateInstance(&CLSID_CDECKLINK_ITERATOR, None, CLSCTX_ALL) {
                Ok(i) => i,
                Err(e) => return eprintln!("no DeckLink API: {e}"),
            };
            let mut i = 0;
            loop {
                let mut raw: *mut c_void = std::ptr::null_mut();
                if it.Next(&mut raw).is_err() || raw.is_null() {
                    break;
                }
                let deck = IDeckLink::from_raw(raw);
                describe(i, &deck);
                if nth == Some(i) {
                    capture(&deck, seconds);
                }
                i += 1;
            }
            println!("{i} DeckLink device(s)");
        }
    }

    unsafe fn describe(i: usize, deck: &IDeckLink) {
        unsafe {
            let mut name = BSTR::new();
            let _ = deck.GetDisplayName(&mut name);
            println!("[{i}] {name}");
            if let Ok(a) = deck.cast::<IDeckLinkProfileAttributes>() {
                let int = |id| {
                    let mut v = 0i64;
                    a.GetInt(id, &mut v).ok().map(|()| v)
                };
                let mut handle = BSTR::new();
                let _ = a.GetString(ATTR_DEVICE_HANDLE, &mut handle);
                let mut detect = 0i32;
                let _ = a.GetFlag(ATTR_SUPPORTS_INPUT_FORMAT_DETECTION, &mut detect);
                println!("    sub-device {:?}, persistent id {:?}, topological id {:?}, format detection {}",
                    int(ATTR_SUB_DEVICE_INDEX), int(ATTR_PERSISTENT_ID).map(|v| format!("{v:x}")),
                    int(ATTR_TOPOLOGICAL_ID).map(|v| format!("{v:x}")), detect != 0);
                println!("    handle {handle}");
                let code = |id| int(id).map(|v| format!("'{}'", fourcc(v as u32))).unwrap_or_else(|_| "-".into());
                println!("    profile {}, duplex {}, input connections {:?}, output connections {:?}",
                    code(ATTR_PROFILE_ID), code(ATTR_DUPLEX),
                    int(ATTR_VIDEO_INPUT_CONNECTIONS).map(|v| format!("{v:#x}")),
                    int(ATTR_VIDEO_OUTPUT_CONNECTIONS).map(|v| format!("{v:#x}")));
            }
            if let Ok(c) = deck.cast::<IDeckLinkConfiguration>() {
                let mut v = 0i64;
                let r = c.GetInt(CONFIG_VIDEO_INPUT_CONNECTION, &mut v);
                println!("    configured input connection {v:#x} ({r:?})");
            }
            if let Ok(s) = deck.cast::<IDeckLinkStatus>() {
                let (mut locked, mut detected, mut current) = (0i32, 0i64, 0i64);
                let l = s.GetFlag(STATUS_VIDEO_INPUT_SIGNAL_LOCKED, &mut locked);
                let d = s.GetInt(STATUS_DETECTED_VIDEO_INPUT_MODE, &mut detected);
                let c = s.GetInt(STATUS_CURRENT_VIDEO_INPUT_MODE, &mut current);
                println!("    signal locked {} ({l:?}), detected mode '{}' ({d:?}), current mode '{}' ({c:?})",
                    locked != 0, fourcc(detected as u32), fourcc(current as u32));
                let (mut busy, mut link) = (0i64, 0i64);
                let b = s.GetInt(STATUS_BUSY, &mut busy);
                let k = s.GetInt(STATUS_DETECTED_SDI_LINK, &mut link);
                println!("    busy {busy:#x} ({b:?}), detected SDI link '{}' ({k:?})", fourcc(link as u32));
            }
        }
    }

    #[implement(IDeckLinkInputCallback)]
    struct Callback {
        input: Mutex<Option<IDeckLinkInput>>,
        frames: AtomicU64,
        no_signal: AtomicU64,
        audio_frames: AtomicU64,
        last: Mutex<String>,
    }

    impl IDeckLinkInputCallback_Impl for Callback_Impl {
        unsafe fn VideoInputFormatChanged(&self, events: u32, mode: *mut c_void, flags: u32) -> HRESULT {
            unsafe {
                let Some(mode) = IDeckLinkDisplayMode::from_raw_borrowed(&mode) else { return HRESULT(0) };
                let mut name = BSTR::new();
                let _ = mode.GetName(&mut name);
                let pixel = if flags & DETECTED_RGB444 != 0 { FORMAT_8BIT_BGRA } else { FORMAT_8BIT_YUV };
                println!("    format changed (events {events:#x}, flags {flags:#x}): {name} {}x{} '{}', now '{}'",
                    mode.GetWidth(), mode.GetHeight(), fourcc(mode.GetDisplayMode()), fourcc(pixel));
                if let Some(input) = self.input.lock().unwrap().as_ref() {
                    let _ = input.PauseStreams();
                    let r = input.EnableVideoInput(mode.GetDisplayMode(), pixel, INPUT_ENABLE_FORMAT_DETECTION);
                    let _ = input.FlushStreams();
                    let _ = input.StartStreams();
                    if r.is_err() {
                        println!("    re-enable failed: {r:?}");
                    }
                }
                HRESULT(0)
            }
        }

        unsafe fn VideoInputFrameArrived(&self, frame: *mut c_void, audio: *mut c_void) -> HRESULT {
            unsafe {
                if let Some(f) = IDeckLinkVideoInputFrame::from_raw_borrowed(&frame) {
                    self.frames.fetch_add(1, Ordering::Relaxed);
                    if f.GetFlags() & FRAME_HAS_NO_INPUT_SOURCE != 0 {
                        self.no_signal.fetch_add(1, Ordering::Relaxed);
                    }
                    *self.last.lock().unwrap() = format!("{}x{} '{}' {} bytes/row", f.GetWidth(), f.GetHeight(),
                        fourcc(f.GetPixelFormat()), f.GetRowBytes());
                }
                if let Some(a) = IDeckLinkAudioInputPacket::from_raw_borrowed(&audio) {
                    self.audio_frames.fetch_add(a.GetSampleFrameCount().max(0) as u64, Ordering::Relaxed);
                }
                HRESULT(0)
            }
        }
    }

    unsafe fn capture(deck: &IDeckLink, seconds: u64) {
        unsafe {
            let input: IDeckLinkInput = match deck.cast() {
                Ok(i) => i,
                Err(e) => return println!("    no input: {e}"),
            };
            let obj = ComObject::new(Callback {
                input: Mutex::new(Some(input.clone())),
                frames: AtomicU64::new(0),
                no_signal: AtomicU64::new(0),
                audio_frames: AtomicU64::new(0),
                last: Mutex::new(String::new()),
            });
            let cb: IDeckLinkInputCallback = obj.to_interface();
            let r = input.SetCallback(cb.as_raw());
            let v = input.EnableVideoInput(MODE_HD1080P6000, FORMAT_8BIT_YUV, INPUT_ENABLE_FORMAT_DETECTION);
            let a = input.EnableAudioInput(AUDIO_48KHZ, AUDIO_16BIT, 2);
            let s = input.StartStreams();
            println!("    capture: callback {r:?}, video {v:?}, audio {a:?}, start {s:?}");
            for _ in 0..seconds {
                std::thread::sleep(Duration::from_secs(1));
                let c = &*obj;
                println!("    {} frames ({} without signal), {} audio sample frames, last {}",
                    c.frames.load(Ordering::Relaxed), c.no_signal.load(Ordering::Relaxed),
                    c.audio_frames.load(Ordering::Relaxed), c.last.lock().unwrap());
            }
            let _ = input.StopStreams();
            let _ = input.DisableAudioInput();
            let _ = input.DisableVideoInput();
            let _ = input.SetCallback(std::ptr::null_mut());
            *obj.input.lock().unwrap() = None;
        }
    }
}
