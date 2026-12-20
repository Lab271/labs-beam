// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The wall: one or two halves, the pickers laid over the top edge, the legend
//! on the bottom edge, and the no-signal board / screensaver.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Key, Rect, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2, pos2, vec2,
};
use crate::audio;
use crate::artnet::{self, observer, worker::{Msg as ArtnetMsg, Worker as ArtnetWorker}};
use crate::capture::{self, Device, Stream};
use crate::crop::{CropMode, SavedBox};
use crate::developer;
use crate::gpu_video;
use crate::flags::Flags;
use crate::health::{self, Sample, Status, StreamHealth, limits as health_limits};
use crate::render_stats::{RenderStats, Report};
use crate::logo::Logo;
use crate::os_volume::{self, Control};
use crate::reference;
use crate::remote_key;
use crate::review::Review;
use crate::transition::{self, Dip};
use crate::view::{Choice, View};
use crate::screensaver::{self, Rng, Screensaver};
use crate::settings::{Layout, Settings, Store};
use crate::shortcuts::{self, Action};
use crate::update::Updater;
use crate::weather_source;

mod settings_ui;
use settings_ui::Pane;
use crate::filelog::{log_error, log_info, log_warn};

const DROPDOWN_IDLE: Duration = Duration::from_secs(30);
const EDGE_PX: f32 = 6.0;
/// Times the overlay scale (ADR 0054); `EDGE_PX` stays a wall constant.
const CLOSE_MARGIN: f32 = 48.0;
const TOAST_FOR: Duration = Duration::from_secs(2);
/// How long the laptop resolution tip stays up (ADR 0016).
const ASPECT_HINT_FOR: Duration = Duration::from_secs(15);
const ASPECT_HINT_TEXT: &str = "Tip: set your laptop's display to 3840 \u{d7} 768 to fill the whole wall";

/// A crop of this shape gets the tip: narrower than 16:9.
fn aspect_hint_due(ratio: f64) -> bool {
    ratio < 16.0 / 9.0 - 1e-6
}

/// The cursor hides this long after the pointer last moved (ADR 0038).
const CURSOR_IDLE: Duration = Duration::from_secs(3);
/// The green LIVE badge after unfreezing.
const LIVE_FOR: Duration = Duration::from_secs(1);
const FROZEN_RED: Color32 = Color32::from_rgb(200, 30, 30);
const LIVE_GREEN: Color32 = Color32::from_rgb(20, 150, 60);
const DEVICE_POLL: Duration = Duration::from_secs(10);
/// Video is almost always drawn smaller than it arrives (a 3840x2160 card on a
/// ~2133x1200 half of the wall is 1.8x down), and plain bilinear filtering
/// samples only 2x2 texels: past 2x it skips source pixels, and 1px detail --
/// slide text, table rules -- turns to moiré and shimmers. Trilinear
/// mipmapping averages instead. Measured with `--test-pattern --hud`: it
/// fixes the moiré and keeps two 4K60 inputs at 60 fps with no skipped frames.
const VIDEO_TEXTURE: TextureOptions = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));

/// Thumbnail the health check judges flatness on: the size Electron's crop
/// detection shares with it (#314), so a port of cropping can reuse it.
const HEALTH_THUMB: (usize, usize) = (crate::crop::SAMPLE_W, crate::crop::SAMPLE_H);
/// A `[Health]` line per side every 10 minutes, as renderer.js writes.
const HEALTH_SUMMARY_MS: f64 = 10.0 * 60.0 * 1000.0;
/// The mixed audio level in the log: every 5 s in mock and `--hud` runs, to
/// check gains by reading the log; every 10 minutes on the wall.
const AUDIO_LEVEL_TEST: Duration = Duration::from_secs(5);
const AUDIO_LEVEL_WALL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
    Both,
}

/// Which input each half starts on, by Electron's rules (`getVideoDevices` and
/// `openInitialStreams`):
///
/// 1. keep what a half already shows if that device is still there (hot-plug);
/// 2. else the saved left/right device;
/// 3. else the first enabled device on the left, the second on the right
///    (or the first again if there is only one);
/// 4. at startup only, `defaultInputId` overrides both halves if it is
///    present and enabled;
/// 5. with Multi-view off the right half always copies the left.
fn choose_sides(devices: &[Device], s: &Settings, current: &[Option<String>; 2], startup: bool) -> [Option<String>; 2] {
    let present = |id: &Option<String>| id.as_ref().filter(|id| devices.iter().any(|d| &d.id == *id)).cloned();
    let mut enabled = devices.iter().filter(|d| s.is_enabled(&d.id)).map(|d| d.id.clone());
    let first = enabled.next().or_else(|| devices.first().map(|d| d.id.clone()));
    let second = enabled.next().or_else(|| first.clone());

    let mut left = present(&current[0]).or_else(|| present(&s.left_device_id)).or_else(|| first.clone());
    let mut right = present(&current[1]).or_else(|| present(&s.right_device_id)).or(second);
    if startup
        && let Some(default) = present(&s.default_input_id).filter(|id| s.is_enabled(id))
    {
        left = Some(default.clone());
        right = Some(default);
    }
    if !s.multi_view {
        right = left.clone();
    }
    [left, right]
}

/// Real cameras and microphones: never in mock runs, and never in a review
/// run (BEAM_SCREENSHOT), which must not raise a permission prompt.
fn real_capture(mock: Option<usize>, review: bool) -> bool {
    mock.is_none() && !review
}

/// Dual view: left half, logo divider, right half. The halves share what the
/// gap leaves, like the flex layout around `#center-divider`.
pub(crate) fn dual_rects(rect: Rect, gap: f32) -> (Rect, Rect, Rect) {
    let gap = gap.clamp(0.0, rect.width());
    let half = (rect.width() - gap) / 2.0;
    let left = Rect::from_min_size(rect.min, vec2(half, rect.height()));
    let divider = Rect::from_min_size(pos2(left.right(), rect.top()), vec2(gap, rect.height()));
    let right = Rect::from_min_max(pos2(divider.right(), rect.top()), rect.max);
    (left, divider, right)
}

/// The content area once `borderWidth` is taken off each side edge.
fn weather_config(s: &Settings) -> weather_source::Config {
    weather_source::Config { enabled: s.weather_enabled, latitude: s.weather_latitude, longitude: s.weather_longitude }
}

fn wall_rect(rect: Rect, border: f32) -> Rect {
    let b = border.clamp(0.0, rect.width() / 2.0);
    Rect::from_min_max(rect.min + vec2(b, 0.0), rect.max - vec2(b, 0.0))
}

/// `.divider-logo`: contained within 90% of the column's width and 80% of its
/// height, centred. With `width` set (`logoWidth`), that width instead,
/// still capped at 80% of the height.
fn logo_rect(divider: Rect, logo: Vec2, width: Option<f32>) -> Rect {
    let w = width.unwrap_or(divider.width() * 0.9);
    let scale = (w / logo.x).min(divider.height() * 0.8 / logo.y);
    Rect::from_center_size(divider.center(), logo * scale)
}


/// `pickerPlan()` from the Electron app: which pickers the dropdown shows and
/// whether their tiles carry number-key chips.
///
/// Per-half pickers carry no chip on purpose: `1`-`4` set both halves, and a
/// chip beside a control that sets one half would document the wrong thing.
fn picker_plan(layout: Layout, multi_view: bool) -> (Vec<(&'static str, Side)>, bool) {
    match (layout, multi_view) {
        (Layout::Dual, true) => (vec![("Left half", Side::Left), ("Right half", Side::Right)], false),
        (Layout::Dual, false) => (vec![("Both halves", Side::Both)], true),
        (Layout::Single, true) => (vec![("Whole wall", Side::Left)], true),
        (Layout::Single, false) => (vec![("Whole wall", Side::Both)], true),
    }
}

/// The picture a slot draws: an egui texture for RGBA frames, or a GPU
/// texture that `gpu_video` converts YUY2 frames into.
#[derive(Clone)]
enum VideoTexture {
    Egui(TextureHandle),
    Gpu { id: egui::TextureId, size: Vec2 },
}

impl VideoTexture {
    fn id(&self) -> egui::TextureId {
        match self {
            VideoTexture::Egui(t) => t.id(),
            VideoTexture::Gpu { id, .. } => *id,
        }
    }
    fn size_vec2(&self) -> Vec2 {
        match self {
            VideoTexture::Egui(t) => t.size_vec2(),
            VideoTexture::Gpu { size, .. } => *size,
        }
    }
}

/// GPU conversion state: compiled once, on the first YUY2 frame.
enum Gpu {
    NotYet,
    Ready(gpu_video::Converter),
    /// Could not set up; YUY2 is converted on the CPU instead (slowly).
    Failed,
}

/// One open capture device, shared by every half that shows it (ADR 0008).
struct Slot {
    /// None between closing the device for a reopen and opening it again.
    stream: Option<Stream>,
    /// When to open again after a reopen's release gap (app clock, ms).
    reopen_at: Option<f64>,
    texture: Option<VideoTexture>,
    shown_seq: u64,
    /// Which pending frame to show on each refresh (ADR 0055).
    pacer: crate::pacing::Pacer,
    /// Outlives the stream across reopens, so the backoff backs off.
    health: StreamHealth,
    next_sample: f64,
    stats: RenderStats,
    /// Black-bar crop for this device's picture (ADR 0015).
    crop: crate::crop::CropTracker,
    /// The status last written to the log, as Electron's healthLastStatus.
    last_logged: Option<Status>,
    /// The "opened" line for this stream has been written.
    announced: bool,
    /// Whether the picture matches a no-signal reference (ADR 0014).
    reference: reference::Debounce,
    /// The smallest this input's picture was drawn in the last paint, in
    /// screen pixels per texel; decides its mip levels (`gpu_video::mip_levels`).
    /// A `Cell` because painting borrows the app immutably.
    drawn_scale: std::cell::Cell<Option<f32>>,
    /// Another program holds the card (#75). Outlives reopens, like `health`.
    in_use: crate::in_use::Episode,
}

impl Slot {
    fn open(device: &Device, ctx: &egui::Context, now: f64) -> Self {
        let mut slot = Self {
            stream: None,
            reopen_at: None,
            texture: None,
            shown_seq: 0,
            pacer: crate::pacing::Pacer::new(crate::pacing::enabled()),
            health: StreamHealth::new(),
            next_sample: 0.0,
            stats: RenderStats::new(),
            crop: crate::crop::CropTracker::default(),
            last_logged: None,
            announced: false,
            reference: reference::Debounce::default(),
            drawn_scale: std::cell::Cell::new(None),
            in_use: crate::in_use::Episode::default(),
        };
        slot.attach(device, ctx, now);
        slot
    }

    fn attach(&mut self, device: &Device, ctx: &egui::Context, now: f64) {
        self.stream = Some(Stream::open(device, ctx.clone()));
        self.reopen_at = None;
        self.shown_seq = 0;
        self.pacer = crate::pacing::Pacer::new(crate::pacing::enabled());
        self.stats = RenderStats::new();
        self.health.opened(now);
        self.next_sample = now + health_limits::SAMPLE_MS;
        self.announced = false;
        // A new stream may be a different source in a different shape.
        self.crop.reset();
    }
}

pub struct Beam {
    window_check: crate::window_mode::WindowCheck,
    flags: Flags,
    settings: Settings,
    store: Store,
    /// None while closed; which pane while open.
    settings_pane: Option<Pane>,
    devices: Vec<Device>,
    /// The first device list has been applied (defaultInputId is startup-only).
    started: bool,
    device_rx: Option<mpsc::Receiver<Vec<Device>>>,
    next_device_poll: Instant,
    /// Device id shown on [left, right].
    sides: [Option<String>; 2],
    /// The view each half shows its input in, when that input has fixed
    /// views (`view.rs`): 5:1 or 16:10. Kept in step by `sync_views`.
    views: [Option<View>; 2],
    /// The capture card's own word on each input's source resolution (#40),
    /// from `card_source`'s thread; and what `logic` last read from it.
    card: Arc<Mutex<crate::card_source::Shared>>,
    card_res: HashMap<String, crate::card_source::Resolution>,
    slots: HashMap<String, Slot>,
    /// Last frame seen per device, for the picker tiles. A snapshot, not a
    /// live preview, so opening the dropdown opens no extra streams.
    stills: HashMap<String, VideoTexture>,
    /// The sweep that fills `stills` for inputs not on screen, one temporary
    /// stream at a time (ADR 0032).
    sweep: crate::thumbs::Sweep<Stream>,
    /// Devices the wall wants open, as of the last `sync_streams`; the sweep
    /// leaves them alone.
    wanted: std::collections::HashSet<String>,
    gpu: Gpu,
    /// Per device, kept across reopens so egui registrations are not leaked.
    gpu_textures: HashMap<String, gpu_video::GpuTexture>,
    /// Per side: the dip to black of an input switch (ADR 0037).
    dips: [Dip; 2],
    /// Where the layout is between single (0) and dual (1); moves toward
    /// the setting, so a change mid-way turns around where it is.
    layout_t: f32,
    /// Started on the first press, so a wall without a remote keyboard
    /// never runs the thread.
    remote: Option<remote_key::Sender>,
    remote_last: Option<remote_key::Last>,
    /// Settings: the API key is shown in clear.
    show_api_key: bool,
    /// Art-Net (ADR 0030). The worker starts the first time Art-Net is
    /// enabled, so a wall without a relay never runs the thread.
    artnet: Option<ArtnetWorker>,
    /// What the worker was last told, so only changes are sent.
    artnet_config: Option<artnet::Config>,
    /// The saver the worker last heard about, as (index, started), which
    /// turns the saver lifecycle into activate / rotate / release.
    artnet_saver: Option<(usize, Instant)>,
    /// The URL the relay's scene names were last asked of.
    artnet_catalogue_for: Option<String>,
    frozen: bool,
    /// Until when the LIVE badge shows, after an unfreeze.
    live_until: Option<Instant>,
    /// The pointer last moved; the cursor hides CURSOR_IDLE after it.
    last_pointer_move: Instant,
    dropdown_open: bool,
    dropdown_bottom: f32,
    /// The overlay scale in force (ADR 0054); 1.0 until the first frame.
    ui_scale: f32,
    /// The context's dark style as eframe made it: always the one scaled from.
    base_style: Arc<egui::Style>,
    /// The (scale, pixels-per-point) `base_style` was last scaled for.
    applied_style: Option<(f32, f32)>,
    legend_open: bool,
    legend_top: f32,
    last_activity: Instant,
    toast: Option<(String, Instant)>,
    board_since: [Option<Instant>; 2],
    /// When each side went dark, for the board's DOWN row (ADR 0019). Kept in `logic`, so it counts while the window is covered.
    down_since: [Option<Instant>; 2],
    wall_dark_since: Option<Instant>,
    saver: Option<Screensaver>,
    saver_on_demand: bool,
    saver_started: Instant,
    /// Shaking the mouse dismisses the saver (ADR 0023).
    shake: crate::shake::Shake,
    /// The laptop resolution tip (ADR 0016): what it was last shown for --
    /// the input and its crop's shape -- and until when it shows.
    aspect_hint: Option<(String, String)>,
    aspect_hint_until: Option<Instant>,
    last_saver: Option<usize>,
    /// The Weather saver's poller, for the app's lifetime (ADR 0027), and
    /// the settings it reads at each poll.
    _weather: weather_source::Source,
    weather_config: Arc<Mutex<weather_source::Config>>,
    rng: Rng,
    last_frame: Instant,
    review: Option<Review>,
    updater: Option<Updater>,
    /// Held for the app's lifetime: the display must not sleep or blank
    /// while it shows the wall (D5). Released on exit by drop.
    _awake: Option<keepawake::KeepAwake>,
    /// Decoded no-signal references per device, and the thread that compares
    /// against them -- started only once some device has references.
    references: HashMap<String, Arc<Vec<reference::Image>>>,
    /// What the last "Save current black box" did, for six seconds, beside
    /// its button: (device id, text, when).
    crop_note: Option<(String, String, Instant)>,
    detector: Option<reference::Detector>,
    next_detect: Instant,
    /// Audio inputs open only once the microphone prompt is answered.
    mic_ready: Arc<AtomicBool>,
    /// Shader warm-up: the canvas size (in pixels) and since when it has
    /// held, and how many savers are compiled for it.
    warm_size: ([i32; 2], Instant),
    warmed: usize,
    logo: Option<Logo>,
    /// --hud: repaints per second, and when the count started.
    ui_fps: f32,
    ui_frames: (u32, Instant),
    /// --hud: time spent in `ui()` (uploads included, egui's own painting
    /// not), summed and counted since `ui_frames` started; and its mean.
    ui_busy: (Duration, u32),
    ui_busy_ms: f32,
    /// Intervals between the last 120 `ui()` calls (ms): the median is the
    /// honest figure for the display's refresh.
    ui_intervals: std::collections::VecDeque<f32>,
    /// The last refresh rate logged, in millihertz, and when to look again.
    display_hz: Option<(u32, String)>,
    display_check: Instant,
    /// `BEAM_PACING` allows pacing, read once.
    pacing_env: bool,
    /// ui() runs about once per display refresh, so pacing can work
    /// (`pacing::Gate`); re-judged every second.
    pacing_gate: crate::pacing::Gate,
    /// The median ui() interval last judged (ms).
    ui_median_ms: Option<f32>,
    /// Origin of the millisecond clock the health policy runs on.
    epoch: Instant,
    /// When the last 10-minute `[Health]` summary was written (ms).
    last_health_summary: f64,
    /// None in review runs, which are for looking at the UI.
    audio: Option<audio::Engine>,
    /// The OS master volume the Output slider shows and sets (ADR 0010);
    /// simulated in test runs.
    master: os_volume::Master,
    /// What the mute buttons restore: left, right, output.
    unmute_to: [f32; 3],
}

impl Beam {
    pub fn new(cc: &eframe::CreationContext<'_>, flags: Flags, fullscreen: bool) -> Self {
        // Always dark: this runs on a video wall, and following a light system
        // theme would put white panels over the picture.
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        // Ctrl/Cmd +/- would zoom the whole wall, not just the overlays (ADR 0054).
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        // A reset, not the scaling mechanism: egui saves its zoom factor with
        // its memory, and with Ctrl+0 off a zoom saved earlier could never be undone.
        cc.egui_ctx.set_zoom_factor(1.0);
        // eframe restores the remembered window over the builder's size, so
        // --window is applied once the window exists (unless --fullscreen
        // overrides it; main.rs then asks for fullscreen instead).
        if let (Some([w, h]), false) = (flags.window, flags.fullscreen == Some(true)) {
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(w, h)));
        }
        let review = Review::from_env();
        // Test runs never change the OS volume: they get a stand-in.
        let master = os_volume::Master::start(flags.mock.is_some() || review.is_some());
        // Mock and review runs neither read nor write settings.json: they are
        // for looking at the UI, and must not be able to change the wall's
        // configuration.
        let (settings, store) = Store::open(flags.mock.is_none() && review.is_none());
        let layout_t = if settings.layout() == Layout::Dual { 1.0 } else { 0.0 };
        let weather_config = Arc::new(Mutex::new(weather_config(&settings)));
        let weather = {
            let config = weather_config.clone();
            weather_source::install(Box::new(move || *config.lock().unwrap()))
        };
        if let Some(i) = flags.weather_state {
            let state = &crate::weather_states::STATES[i];
            log_info!("[TestFlags] Weather pinned to canned state {i}: {}", state.label);
            weather_source::inject(Some(state.reading.clone()));
        }
        let views = [settings.beam_left_view.as_deref(), settings.beam_right_view.as_deref()].map(|k| k.and_then(View::from_key));
        let mut app = Self {
            window_check: crate::window_mode::WindowCheck::new(fullscreen),
            settings,
            store,
            settings_pane: None,
            devices: Vec::new(),
            started: false,
            device_rx: None,
            next_device_poll: Instant::now() + DEVICE_POLL,
            sides: [None, None],
            views,
            card: crate::card_source::start(),
            card_res: HashMap::new(),
            slots: HashMap::new(),
            stills: HashMap::new(),
            sweep: crate::thumbs::Sweep::new(),
            wanted: Default::default(),
            gpu: Gpu::NotYet,
            gpu_textures: HashMap::new(),
            dips: Default::default(),
            layout_t,
            remote: None,
            remote_last: None,
            show_api_key: false,
            artnet: None,
            artnet_config: None,
            artnet_saver: None,
            artnet_catalogue_for: None,
            frozen: false,
            live_until: None,
            last_pointer_move: Instant::now(),
            dropdown_open: false,
            dropdown_bottom: 0.0,
            ui_scale: 1.0,
            base_style: cc.egui_ctx.style_of(egui::Theme::Dark),
            applied_style: None,
            legend_open: false,
            legend_top: f32::MAX,
            last_activity: Instant::now(),
            toast: None,
            board_since: [None, None],
            down_since: [None, None],
            wall_dark_since: None,
            saver: None,
            saver_on_demand: false,
            saver_started: Instant::now(),
            shake: crate::shake::Shake::default(),
            aspect_hint: None,
            aspect_hint_until: None,
            last_saver: None,
            _weather: weather,
            weather_config,
            rng: Rng::new(Rng::clock_seed()),
            last_frame: Instant::now(),
            review,
            // Never in mock or review runs: those are for looking at the UI.
            updater: None,
            _awake: keep_awake(),
            references: HashMap::new(),
            crop_note: None,
            detector: None,
            next_detect: Instant::now(),
            mic_ready: Arc::new(AtomicBool::new(true)),
            warm_size: ([0, 0], Instant::now()),
            warmed: 0,
            logo: Logo::load(&cc.egui_ctx),
            ui_fps: 0.0,
            ui_frames: (0, Instant::now()),
            ui_busy: (Duration::ZERO, 0),
            ui_busy_ms: 0.0,
            ui_intervals: std::collections::VecDeque::new(),
            display_hz: None,
            display_check: Instant::now(),
            pacing_env: crate::pacing::enabled(),
            pacing_gate: crate::pacing::Gate::default(),
            ui_median_ms: None,
            epoch: Instant::now(),
            last_health_summary: 0.0,
            audio: None,
            master,
            unmute_to: [1.0; 3],
            flags,
        };
        if app.review.as_ref().is_some_and(|r| r.orphaned_references) {
            seed_orphaned_references(&mut app.settings);
        }
        app.references = reference::load(app.settings.no_signal_references.as_ref());
        if app.review.is_none() {
            let every = if app.flags.mock.is_some() || app.flags.hud { AUDIO_LEVEL_TEST } else { AUDIO_LEVEL_WALL };
            app.audio = Some(audio::Engine::start(app.flags.mock.is_some(), every));
        }
        if app.flags.mock.is_none() && app.review.is_none() {
            app.updater = Updater::start();
            crate::single_instance::serve(cc.egui_ctx.clone());
        }
        // --artnet-url: only where nothing is written, so a test relay can
        // never be saved into the wall's settings.json.
        if let Some(url) = app.flags.artnet_url.clone() {
            if app.store.is_test_run() {
                log_info!("[TestFlags] Art-Net on for this run, relay {url}");
                app.settings.artnet_enabled = true;
                app.settings.artnet_url = url;
            } else {
                log_warn!("[TestFlags] --artnet-url ignored: only honoured with --mock or in a review run");
            }
        }
        // Electron wrote gpu-report.txt to answer one recurring question --
        // is the wall rendering in software? (#268, #271) -- this line answers
        // it from the log.
        if let Some(gl) = &cc.gl {
            use eframe::glow::HasContext as _;
            let (vendor, renderer, version) = unsafe {
                (
                    gl.get_parameter_string(eframe::glow::VENDOR),
                    gl.get_parameter_string(eframe::glow::RENDERER),
                    gl.get_parameter_string(eframe::glow::VERSION),
                )
            };
            log_info!("[App] GPU: {vendor} / {renderer} / OpenGL {version}");
        }
        if app.flags.no_signal {
            log_info!("[Health] Not started: --no-signal pins the state");
        } else {
            log_info!("[Health] monitoring every {}ms", health_limits::SAMPLE_MS);
        }
        if let Some(n) = app.flags.mock {
            app.set_devices(capture::mock_devices(n, app.flags.test_pattern, app.flags.mock_fault, app.flags.mock_shape));
        } else if real_capture(app.flags.mock, app.review.is_some()) {
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            app.device_rx = Some(rx);
            app.mic_ready.store(false, Ordering::Relaxed);
            let (ready, mctx) = (app.mic_ready.clone(), cc.egui_ctx.clone());
            crate::permissions::request_microphone(move |granted| {
                if !granted {
                    log_warn!("[Audio] microphone access not granted: the inputs will be silent");
                }
                ready.store(true, Ordering::Relaxed);
                mctx.request_repaint();
            });
            capture::camera_initialize(move |granted| {
                if !granted {
                    log_warn!("[Video] camera access not granted");
                }
                let _ = tx.send(capture::camera_devices());
                ctx.request_repaint();
            });
        } else {
            log_info!("[Review] no --mock: no capture devices, so no camera or microphone prompt");
        }
        app
    }

    // ---------------------------------------------------------------- devices

    fn set_devices(&mut self, devices: Vec<Device>) {
        if devices == self.devices {
            return;
        }
        log_info!("[Devices] {}", devices.iter().map(|d| d.label.as_str()).collect::<Vec<_>>().join(", "));
        self.devices = devices;
        self.sides = choose_sides(&self.devices, &self.settings, &self.sides, !self.started);
        if !self.started {
            self.log_orphaned_references();
        }
        self.started |= !self.devices.is_empty();
    }

    fn poll_devices(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.device_rx
            && let Ok(list) = rx.try_recv()
        {
            self.set_devices(list);
        }
        // Hot-plug: re-enumerate off the UI thread now and then.
        if real_capture(self.flags.mock, self.review.is_some()) && Instant::now() >= self.next_device_poll {
            self.next_device_poll = Instant::now() + DEVICE_POLL;
            let (tx, rx) = mpsc::channel();
            self.device_rx = Some(rx);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(capture::camera_devices());
                ctx.request_repaint();
            });
        }
    }

    /// The operator's name for an input, else the device's own label.
    fn label_of(&self, id: Option<&String>) -> String {
        let Some(device) = id.and_then(|id| self.devices.iter().find(|d| &d.id == id)) else {
            return "No input".into();
        };
        self.settings.name_of(&device.id).unwrap_or(&device.label).to_owned()
    }

    /// What the pickers offer and what 1-4 count through: an input with
    /// fixed views twice, 5:1 and 16:10 (`view.rs`).
    fn choices(&self) -> Vec<Choice> {
        crate::view::choices(&self.devices, &self.settings)
    }

    /// A half's input name, with its view: "Presenter 5:1".
    fn side_label(&self, i: usize) -> String {
        crate::view::label(&self.label_of(self.sides[i].as_ref()), self.views[i])
    }

    /// Every half on an input with fixed views has one, and no other half
    /// does: after a switch in Settings, a hot-plug or at startup.
    fn sync_views(&mut self) {
        for i in 0..2 {
            self.views[i] = crate::view::normalise(&self.settings, self.sides[i].as_deref(), self.views[i]);
        }
    }

    // -------------------------------------------------------------- selection

    fn visible_sides(&self) -> &'static [usize] {
        match self.settings.layout() {
            Layout::Dual => &[0, 1],
            Layout::Single => &[0],
        }
    }

    /// Every user-driven switch goes through here, so every one dips -- a
    /// change of view on the same input too.
    fn set_side(&mut self, i: usize, id: Option<String>, view: Option<View>) {
        if self.sides[i] != id || self.views[i] != view {
            let from = self.sides[i].take();
            self.dips[i].switch(from);
            self.sides[i] = id;
            self.views[i] = view;
        }
    }

    fn select(&mut self, choice: Choice, side: Side) {
        let side = if self.settings.multi_view { side } else { Side::Both };
        if matches!(side, Side::Left | Side::Both) {
            self.set_side(0, Some(choice.id.clone()), choice.view);
        }
        if matches!(side, Side::Right | Side::Both) {
            self.set_side(1, Some(choice.id.clone()), choice.view);
        }
        if !self.dropdown_open {
            let label = crate::view::label(&self.label_of(Some(&choice.id)), choice.view);
            self.toast = Some((label, Instant::now()));
        }
    }

    fn set_multi_view(&mut self, on: bool) {
        self.settings.multi_view = on;
        if !on {
            self.set_side(1, self.sides[0].clone(), self.views[0]);
        }
    }

    fn now_ms(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64() * 1000.0
    }

    /// Open a stream for each input on screen and release the rest. A device
    /// closed for a reopen is opened again here once its release gap is over.
    fn sync_streams(&mut self, ctx: &egui::Context, now: f64) {
        // A disabled input is never opened; its half shows no signal.
        // Also kept: an input still fading out, and the right half while
        // the layout is collapsing it.
        let mut shown: Vec<usize> = self.visible_sides().to_vec();
        if self.layout_t > 0.0 && !shown.contains(&1) {
            shown.push(1);
        }
        let wanted: Vec<String> = shown.iter()
            .filter_map(|&i| self.sides[i].clone())
            .chain(self.dips.iter().filter_map(|d| d.fading().map(str::to_owned)))
            .filter(|id| self.settings.is_enabled(id))
            .collect();
        // Kept for the sweep, which must not open what the wall is waiting for
        // (a wanted device with no slot yet is inside its release gap).
        self.wanted = wanted.iter().cloned().collect();
        // A slot closed here frees its device. Its stream is stopped and handed
        // to the sweep, which keeps the device busy until the capture thread has
        // ended plus the release gap (ADR 0013), not just until the drop.
        close_unwanted(&mut self.slots, &wanted, &mut self.sweep, now);
        for id in wanted {
            let Some(device) = self.devices.iter().find(|d| d.id == id).cloned() else { continue };
            match self.slots.get_mut(&id) {
                None => {
                    // A picker thumbnail holds the device, or it was closed
                    // under 500 ms ago (ADR 0008, 0013): wait, and open on a
                    // later tick once it is closed.
                    if self.sweep.claim(&id, now) {
                        self.slots.insert(id, Slot::open(&device, ctx, now));
                    }
                }
                Some(slot) if may_reattach(slot, &mut self.sweep, &id, now) => {
                    slot.attach(&device, ctx, now);
                }
                Some(_) => {}
            }
        }
    }

    /// Step the thumbnail sweep (ADR 0032). In `logic`, not `ui`: it opens and
    /// releases devices, which must go on while the window is covered (ADR
    /// 0052).
    fn sweep_thumbnails(&mut self, ctx: &egui::Context, now: f64) {
        for id in self.sweep.reap_wall(now) {
            let label = self.label_of(Some(&id));
            log_warn!("[Video] {label}: capture thread still running 5 s after it was stopped; released anyway");
        }
        for id in self.sweep.reap(now) {
            let label = self.label_of(Some(&id));
            log_warn!("[Thumbnails] {label}: capture thread still running after 5 s; released anyway");
        }
        if let Some(job) = self.sweep.current() {
            let id = job.id.clone();
            let label = self.label_of(Some(&id));
            let ended = if let Some(f) = job.handle.latest() {
                let ms = now - job.opened_at;
                let still = crate::thumbs::thumbnail(&f);
                let texture = ctx.load_texture(format!("thumb {id}"), still, TextureOptions::LINEAR);
                self.stills.insert(id, VideoTexture::Egui(texture));
                log_info!("[Thumbnails] {label}: still in {ms:.0} ms ({}x{})", f.width(), f.height());
                true
            } else if let Some(e) = job.handle.error() {
                log_info!("[Thumbnails] {label}: no still ({e})");
                true
            } else if self.sweep.timed_out(now) {
                log_info!("[Thumbnails] {label}: no frame within {:.0} ms", crate::thumbs::FRAME_TIMEOUT_MS);
                true
            } else {
                false
            };
            if ended {
                self.sweep.finish(now);
            }
        }
        let devices = self.devices.clone();
        let (settings, slots, wanted) = (&self.settings, &self.slots, &self.wanted);
        self.sweep.open_next(
            now,
            |id| !settings.is_enabled(id) || slots.contains_key(id) || wanted.contains(id) || !devices.iter().any(|d| d.id == id),
            |id| {
                let device = devices.iter().find(|d| d.id == id).expect("skip kept only known devices");
                Stream::open(device, ctx.clone())
            },
        );
    }

    /// The controls just opened: sweep the enabled inputs that have no stream.
    fn request_thumbnails(&mut self) {
        if self.flags.no_signal {
            return;
        }
        let ids: Vec<String> = self.devices.iter()
            .filter(|d| self.settings.is_enabled(&d.id) && !self.slots.contains_key(&d.id) && !self.wanted.contains(&d.id))
            .map(|d| d.id.clone())
            .collect();
        let n = ids.len();
        if n > 0 && self.sweep.request(ids) {
            log_info!("[Thumbnails] sweeping {n} inputs not on screen");
        }
    }

    /// Every 10 s, once and on change: what the OS says the display refreshes
    /// at. Beside the measured `ui interval` in the `[Render]` line it shows
    /// whether the wall's 60 Hz is really 59.94 (ADR 0055).
    fn log_display_rate(&mut self, frame: &eframe::Frame) {
        let now = Instant::now();
        if now < self.display_check {
            return;
        }
        self.display_check = now + Duration::from_secs(10);
        let monitor = frame.winit_window().and_then(|w| w.current_monitor());
        let Some(mhz) = monitor.as_ref().and_then(|m| m.refresh_rate_millihertz()) else { return };
        let name = monitor.and_then(|m| m.name()).unwrap_or_else(|| "unknown".into());
        if self.display_hz.as_ref() != Some(&(mhz, name.clone())) {
            log_info!("[Render] display {name}: {:.3} Hz (reported)", f64::from(mhz) / 1000.0);
            self.display_hz = Some((mhz, name));
        }
    }

    /// The display's refresh period as the OS reports it.
    fn refresh_period_ms(&self) -> Option<f32> {
        // Without it the measured ui() interval would stand in, but that is
        // what is being judged; the source's interval is used by the gate.
        self.display_hz.as_ref().map(|(mhz, _)| 1_000_000.0 / *mhz as f32)
    }

    /// Every second: does ui() run once per refresh (`pacing::Gate`)?
    /// Logs once per change.
    fn judge_pacing(&mut self) {
        if !self.pacing_env || self.ui_intervals.len() < 30 {
            return;
        }
        let source_ms = self.slots.values().filter_map(|s| s.stats.last).map(|r| r.source_fps).filter(|f| *f > 1.0).map(|f| 1000.0 / f).reduce(f32::min);
        let refresh_ms = self.refresh_period_ms();
        let period = crate::pacing::reference_period(refresh_ms, source_ms);
        let v: Vec<f32> = self.ui_intervals.iter().copied().collect();
        let Some(ui_ms) = crate::pacing::representative_interval(&v, period) else { return };
        self.ui_median_ms = Some(ui_ms);
        let before = self.pacing_gate.on();
        if self.pacing_gate.judge(ui_ms, period) != before {
            if self.pacing_gate.on() {
                log_info!("[Render] pacing on");
            } else {
                let against = match (refresh_ms, source_ms) {
                    (Some(r), _) => format!("display {:.1} Hz", 1000.0 / r),
                    (None, Some(src)) => format!("source {:.1} fps (display rate unknown)", 1000.0 / src),
                    (None, None) => "display rate unknown".to_owned(),
                };
                log_info!("[Render] pacing off: ui runs at {:.1} Hz, {against}", 1000.0 / ui_ms);
            }
        }
    }

    fn update_frames(&mut self, ctx: &egui::Context, eframe_frame: &mut eframe::Frame) {
        let now = Instant::now();
        let forced = self.flags.no_signal;
        let pacing_on = crate::pacing::pacing_active(self.pacing_env, self.pacing_gate.on());
        // For counting repeats: the OS-reported period, else what ui() measures.
        let repeat_period = self.refresh_period_ms().or(self.ui_median_ms);
        // Picker tiles and the settings' input list draw these textures at
        // ~1/30 size: the whole chain. Otherwise as many levels as the last
        // paint drew each input small; never drawn yet, the whole chain.
        let tiles = self.dropdown_open || self.settings_pane.is_some();
        let mut levels: HashMap<String, u32> = HashMap::new();
        for (id, slot) in &self.slots {
            let scale = slot.drawn_scale.take();
            let n = if tiles { gpu_video::MAX_LEVELS } else { scale.map_or(gpu_video::MAX_LEVELS, gpu_video::mip_levels) };
            levels.insert(id.clone(), n);
        }
        for (id, slot) in &mut self.slots {
            let Some(stream) = &slot.stream else { continue };
            let frame = stream.latest();
            // While frozen, keep sampling health but stop updating the picture.
            let live = !self.frozen && !forced;
            // The paced pick: one of the few newest frames, not just the
            // newest (ADR 0055). `drops` of the ones passed over were dropped
            // on purpose.
            let mut chosen: Option<(std::sync::Arc<capture::Frame>, u64)> = None;
            slot.pacer.set_enabled(pacing_on);
            if live {
                let pending = stream.newer_than(slot.shown_seq);
                let n = pending.len();
                match slot.pacer.pick(ctx.cumulative_frame_nr(), n) {
                    crate::pacing::Pick::Show(i) => {
                        if i + 1 < n {
                            // Frames left over: a pass at the very next
                            // refresh must show one, not wait for an arrival
                            // (ADR 0055; a delay here disables pacing).
                            match crate::pacing::LEFTOVER_REPAINT_MS {
                                0 => ctx.request_repaint(),
                                ms => ctx.request_repaint_after(Duration::from_millis(ms)),
                            }
                        }
                        chosen = pending.into_iter().nth(i).map(|f| (f, crate::pacing::deliberate_drops(n, i)));
                    }
                    // Repeats are counted per stats window, from time.
                    crate::pacing::Pick::Repeat | crate::pacing::Pick::Hold => {}
                }
            }
            let drops = chosen.as_ref().map_or(0, |c| c.1);
            let shown = chosen.map(|c| c.0);
            if let Some(f) = shown.as_ref() {
                let image = match &f.pixels {
                    // The Arc is handed over as is: no copy, no conversion here.
                    capture::Pixels::Rgba(image) => Some(image.clone()),
                    capture::Pixels::Yuyv(bytes) => {
                        let gl = eframe_frame.gl().cloned();
                        if let (Gpu::NotYet, Some(gl)) = (&self.gpu, &gl) {
                            self.gpu = match unsafe { gpu_video::Converter::new(gl) } {
                                Ok(c) => {
                                    log_info!("[Video] YUY2 frames are converted on the GPU");
                                    Gpu::Ready(c)
                                }
                                Err(e) => {
                                    log_error!("[Video] GPU conversion unavailable, converting YUY2 on the CPU: {e}");
                                    Gpu::Failed
                                }
                            };
                        }
                        match (&self.gpu, gl) {
                            (Gpu::Ready(conv), Some(gl)) => {
                                let tex = match self.gpu_textures.entry(id.clone()) {
                                    std::collections::hash_map::Entry::Occupied(e) => Some(e.into_mut()),
                                    std::collections::hash_map::Entry::Vacant(v) => match unsafe { gpu_video::GpuTexture::new(&gl, eframe_frame) } {
                                        Ok(t) => Some(v.insert(t)),
                                        Err(e) => {
                                            log_error!("[Video] {id}: could not create its GPU texture: {e}");
                                            None
                                        }
                                    },
                                };
                                if let Some(tex) = tex {
                                    let n = levels.get(id).copied().unwrap_or(gpu_video::MAX_LEVELS);
                                    let cost = unsafe { tex.update(&gl, conv, bytes, f.width(), f.height(), n) };
                                    slot.stats.upload(cost.cpu, cost.gpu_ms);
                                    slot.texture = Some(VideoTexture::Gpu {
                                        id: tex.id,
                                        size: vec2(tex.size[0] as f32, tex.size[1] as f32),
                                    });
                                }
                                None
                            }
                            // The slow path, so a machine without the GPU path
                            // still shows a picture.
                            _ => {
                                let rgba = crate::yuv::yuyv_to_rgba(bytes, f.width(), f.height());
                                Some(std::sync::Arc::new(egui::ColorImage::from_rgba_premultiplied([f.width(), f.height()], &rgba)))
                            }
                        }
                    }
                };
                if let Some(image) = image {
                    match &mut slot.texture {
                        Some(VideoTexture::Egui(t)) => t.set(image, VIDEO_TEXTURE),
                        _ => slot.texture = Some(VideoTexture::Egui(ctx.load_texture(id.clone(), image, VIDEO_TEXTURE))),
                    }
                }
                if let Some(t) = &slot.texture {
                    self.stills.insert(id.clone(), t.clone());
                }
                slot.stats.shown(now, f.seq, slot.shown_seq, f.captured_at, drops);
            }
            if let Some(report) = slot.stats.tick(now, repeat_period) {
                // Every 5s in the log, so a run can be judged without
                // watching it.
                if self.flags.hud && slot.stats.reports.is_multiple_of(5) {
                    let w = slot.stats.take_log();
                    let delay = w.delay_ms.map_or_else(String::new, |(lo, hi)| format!(" · delay {lo:.0}-{hi:.0} ms"));
                    let mut ui_ms: Vec<f32> = self.ui_intervals.iter().copied().collect();
                    let interval = crate::render_stats::median(&mut ui_ms).map_or_else(String::new, |m| format!(" · ui interval {m:.2} ms"));
                    let size = frame.as_ref().map_or((0, 0), |f| (f.width(), f.height()));
                    let mips = self.gpu_textures.get(id).map_or_else(String::new, |t| format!(" · mips {}", t.levels()));
                    log_info!("[Render] {} {}x{}: {}{mips} · ui {:.0} fps, {:.1} ms in ui(){interval} · last 5 s: skipped/5s {} · repeated/5s {} · dropped/5s {}{delay} · {} skipped in total",
                        short_id(id), size.0, size.1, report.line(), self.ui_fps, self.ui_busy_ms, w.skipped, w.repeats, w.drops, slot.stats.total_skipped);
                }
            }
            // Frozen: follow the newest frame, so no backlog builds up behind
            // the freeze and unfreezing shows the live picture.
            if let Some(f) = shown.as_ref().or(frame.as_ref().filter(|_| !live)) {
                slot.shown_seq = f.seq;
            }
        }
        // Pictures not updated this frame -- frozen, or a still in a picker
        // tile -- may now be drawn smaller than their levels allow.
        if let Some(gl) = eframe_frame.gl() {
            for (id, tex) in &mut self.gpu_textures {
                let n = if tiles { gpu_video::MAX_LEVELS } else { levels.get(id).copied().unwrap_or(0) };
                unsafe { tex.ensure_levels(gl, n) };
            }
        }
    }

    /// Which halves show each device, and its name, for log lines that read
    /// per side as Electron's do: `[Health] left (Presenter): ...`.
    fn sides_by_device(&self) -> HashMap<String, (Vec<&'static str>, String)> {
        let mut map: HashMap<String, (Vec<&'static str>, String)> = HashMap::new();
        for &i in self.visible_sides() {
            if let Some(id) = &self.sides[i] {
                let label = self.label_of(Some(id));
                map.entry(id.clone()).or_insert_with(|| (Vec::new(), label)).0.push(["left", "right"][i]);
            }
        }
        map
    }

    /// Hand the audio engine what should be heard, and how loud (ADR 0010):
    /// the inputs on the audible halves, enabled and present.
    fn sync_audio(&mut self) {
        if !self.mic_ready.load(Ordering::Relaxed) {
            return;
        }
        let Some(engine) = &mut self.audio else { return };
        let s = &self.settings;
        let videos: Vec<(&str, &str)> = self.devices.iter().map(|d| (d.id.as_str(), d.label.as_str())).collect();
        let overrides: HashMap<String, String> = s.inputs.iter()
            .filter_map(|(id, i)| Some((id.clone(), i.audio_device.clone()?)))
            .collect();
        let audible: &[usize] = match s.layout() {
            Layout::Dual => &[0, 1],
            Layout::Single => &[0],
        };
        let sides = self.sides.clone().map(|id| id.filter(|id| s.is_enabled(id) && videos.iter().any(|(v, _)| v == id)));
        let wanted = audio::device_gains(&sides, audible, [s.left_volume, s.right_volume], self.master.app_gain());
        engine.sync(&videos, &overrides, &wanted);
    }

    /// Health: every 2 s per device, never under --no-signal (it is not
    /// started there in Electron either, rather than run and ignored).
    fn sample_health(&mut self) {
        if self.flags.no_signal {
            return;
        }
        let now_ms = self.now_ms();
        let who = self.sides_by_device();
        let summary = now_ms - self.last_health_summary >= HEALTH_SUMMARY_MS;
        if summary {
            self.last_health_summary = now_ms;
        }
        // Cards streaming now: the consent store is per program, not per
        // device, so Beam's own camera use says nothing about a failing card.
        let live: Vec<String> = self.slots.iter().filter(|(_, s)| s.stream.as_ref().is_some_and(|st| st.latest().is_some())).map(|(id, _)| id.clone()).collect();
        let sweep_open = self.sweep.current().map(|j| j.id.clone());
        for (id, slot) in &mut self.slots {
            let Some((sides, label)) = who.get(id) else { continue };
            let Some(stream) = &slot.stream else { continue };
            let frame = stream.latest();
            if !slot.announced
                && let Some(f) = &frame
            {
                slot.announced = true;
                for side in sides {
                    log_info!("[Health] {side} opened \"{label}\" {}x{} id={}", f.width(), f.height(), short_id(id));
                }
            }
            // A failure is acted on at once, as Electron does on a rejected
            // open or an ended track; everything else waits for the sample.
            let new_failure = stream.error().is_some() && !slot.health.status().is_fault();
            if now_ms < slot.next_sample && !new_failure {
                continue;
            }
            slot.next_sample = now_ms + health_limits::SAMPLE_MS;
            let crop = (self.settings.crop_mode(id), self.settings.crop_boxes(id));
            let elsewhere = beam_streams_elsewhere(&live, sweep_open.as_deref(), id);
            let lookup = || if id.starts_with(capture::MOCK_PREFIX) { None } else { crate::consent_store::holder_now(elsewhere) };
            check_and_hand_over(id, slot, &mut self.sweep, frame.as_deref(), now_ms, (sides, label), summary, &crop, &lookup);
        }
    }

    /// Advance each side's downtime clock (ADR 0019); called from `logic`.
    fn update_down_clocks(&mut self, now: Instant) {
        for i in 0..2 {
            self.down_since[i] = down_clock(self.down_since[i], self.side_no_signal(i), now);
        }
    }

    /// Is this device present and enabled?
    fn device_wanted(&self, id: &str) -> bool {
        self.devices.iter().any(|d| d.id == id) && self.settings.is_enabled(id)
    }

    /// Does this half show the NO SIGNAL board?
    ///
    /// As in Electron: forced, no input, a missing or disabled device, or a
    /// device that cannot be opened -- or, here, one another program holds
    /// (#75: the board says IN USE; the screensaver delay and the DOWN clock
    /// treat it like `OpenFailed`). **Not** a dark, stalled or frameless
    /// stream -- those are reopened by the health policy and stay black
    /// meanwhile; only reference detection (ADR 0014, `detect_references`) turns a
    /// live-but-dark card into the board.
    fn side_no_signal(&self, i: usize) -> bool {
        if self.flags.no_signal {
            return true;
        }
        let Some(id) = self.sides[i].as_ref() else { return true };
        if !self.devices.iter().any(|d| &d.id == id) || !self.settings.is_enabled(id) {
            return true;
        }
        self.slots.get(id).is_some_and(|slot| slot_no_signal(slot, true))
    }

    /// Every 1.6 s, hand each on-screen device that has references to the
    /// detection thread, and apply what came back (ADR 0014). Nothing here
    /// touches pixels: the job holds the frame by `Arc`.
    fn detect_references(&mut self, ctx: &egui::Context) {
        // --no-signal pins the state; detecting would only log verdicts
        // that hideNoSignal refuses to act on (as in Electron).
        if self.flags.no_signal || self.references.is_empty() {
            return;
        }
        let detector = self.detector.get_or_insert_with(|| {
            let ctx = ctx.clone();
            reference::Detector::new(move || ctx.request_repaint())
        });
        for (id, matched) in detector.results() {
            let label = self.devices.iter().find(|d| d.id == id).map_or_else(|| short_id(&id), |d| d.label.clone());
            if let Some(slot) = self.slots.get_mut(&id)
                && slot.reference.feed(matched)
            {
                if slot.reference.no_signal {
                    log_info!("[Detection] {label}: matches a no-signal reference, showing the board");
                } else {
                    log_info!("[Detection] {label}: signal restored");
                }
            }
        }
        let now = Instant::now();
        if now < self.next_detect {
            return;
        }
        self.next_detect = now + reference::EVERY;
        for (id, slot) in &self.slots {
            let (Some(refs), Some(frame)) = (self.references.get(id), slot.stream.as_ref().and_then(Stream::latest)) else { continue };
            detector.submit(id, frame, refs.clone());
        }
    }

    /// Store the device's current picture as a no-signal reference.
    fn capture_reference(&mut self, id: &str) {
        let Some(frame) = self.slots.get(id).and_then(|s| s.stream.as_ref()).and_then(Stream::latest) else { return };
        let img = reference::thumbnail(&frame);
        reference::append(&mut self.settings.no_signal_references, id, &img);
        let refs = self.references.entry(id.to_owned()).or_default();
        Arc::make_mut(refs).push(img);
        log_info!("[Detection] captured reference {} for {}", refs.len(), short_id(id));
    }

    /// Save the black box the device's picture sits in (#42), for Saved boxes
    /// mode. Only a known, snapped shape is stored, and not twice. The result
    /// shows beside the button for a few seconds: the toast is behind the
    /// Settings modal.
    fn save_crop_box(&mut self, id: &str) {
        let Some(frame) = self.slots.get(id).and_then(|s| s.stream.as_ref()).and_then(Stream::latest) else { return };
        let (tw, th) = HEALTH_THUMB;
        let luma = crate::crop::luma_grid(&frame.health_thumbnail(tw, th));
        let note = match crate::crop::box_from_frame(&luma, tw, th, frame.width(), frame.height()) {
            None => "No black bars to save".to_owned(),
            Some(b) => {
                let known = self.settings.crop_boxes(id);
                let bars = crate::crop::measure_bars(&luma, tw, th);
                // The saved box must itself match what is on screen, or it
                // would never be entered: say there is nothing to save.
                let matches_itself = bars.is_some_and(|bars| crate::crop::match_saved_box(&bars, std::slice::from_ref(&b)).is_some());
                let dup = known.iter().find(|k| **k == b).or_else(|| bars.and_then(|bars| crate::crop::match_saved_box(&bars, &known)));
                match (matches_itself, dup) {
                    (false, _) => "No black bars to save".to_owned(),
                    (true, Some(dup)) => format!("Already have {}", dup.describe()),
                    (true, None) => {
                        let text = format!("Saved {}", b.describe());
                        log_info!("[Crop] {}: {text}", short_id(id));
                        self.settings.add_crop_box(id, b);
                        text
                    }
                }
            }
        };
        self.crop_note = Some((id.to_owned(), note, Instant::now()));
    }

    /// Once, on the first device list: references whose device is not
    /// connected. Logged and offered in Settings, never removed (ADR 0014).
    fn log_orphaned_references(&self) {
        let present: Vec<&str> = self.devices.iter().map(|d| d.id.as_str()).collect();
        let orphans = reference::orphans(self.settings.no_signal_references.as_ref(), &present);
        if orphans.is_empty() {
            return;
        }
        let list: Vec<String> = orphans.iter().map(|o| format!("{} ({})", short_id(&o.device), o.count)).collect();
        log_warn!("[Detection] {} reference set(s) belong to devices that are not connected: {}. \
            If a device changed its id, capture its no-signal screen again; Settings > Inputs lists them.",
            orphans.len(), list.join(", "));
    }

    fn clear_references(&mut self, id: &str) {
        reference::clear(&mut self.settings.no_signal_references, id);
        self.references.remove(id);
        if let Some(slot) = self.slots.get_mut(id) {
            slot.reference = reference::Debounce::default();
        }
        log_info!("[Detection] cleared the references for {}", short_id(id));
    }

    // ------------------------------------------------------------ screensaver

    fn start_saver(&mut self, index: Option<usize>) {
        // --screensaver pins the first pick only; rotation stays random.
        let pinned = self.flags.screensaver.take().and_then(|want| {
            let i = screensaver::NAMES.iter().position(|n| crate::flags::normalise(n) == want);
            if i.is_none() {
                log_warn!("[TestFlags] no screensaver called {want:?}");
            }
            i
        });
        // Availability gates the random pick only: --screensaver and the
        // stepping keys still show Weather without a reading.
        let enabled = self.savers_enabled();
        let picked = || screensaver::pick_rotation(&mut self.rng, self.last_saver, &enabled, screensaver::is_available);
        let Some(index) = index.or(pinned).or_else(picked) else {
            // Every saver disabled: the split-flap board stays up.
            self.saver = None;
            self.saver_on_demand = false;
            return;
        };
        self.last_saver = Some(index);
        let seed = self.review.as_ref().and_then(|r| r.saver_seed).unwrap_or_else(Rng::clock_seed);
        self.saver = Some(Screensaver::new(index, seed));
        self.saver_started = Instant::now();
    }

    /// Per saver, in `NAMES` order: whether Settings has it enabled.
    fn savers_enabled(&self) -> Vec<bool> {
        screensaver::NAMES.iter().map(|n| self.settings.saver_enabled(n)).collect()
    }

    /// Take the saver down by hand (`V` or a shake). A wall that is still
    /// dark waits the full delay again before the next one: otherwise
    /// `update_saver` would start another on its next tick.
    fn dismiss_saver(&mut self, now: Instant) {
        self.saver = None;
        self.saver_on_demand = false;
        self.shake.reset();
        if self.wall_dark_since.is_some() {
            self.wall_dark_since = Some(now);
        }
    }

    fn step_saver(&mut self, delta: isize) {
        let cur = self.saver.as_ref().map(|s| s.index);
        let Some(next) = screensaver::step(&self.savers_enabled(), cur, delta) else { return };
        if self.saver.is_none() {
            self.saver_on_demand = true;
        }
        self.start_saver(Some(next));
    }

    fn update_saver(&mut self, now: Instant) {
        let all_dark = self.visible_sides().iter().all(|&i| self.side_no_signal(i));
        if !all_dark {
            self.wall_dark_since = None;
            if !self.saver_on_demand {
                self.saver = None;
            }
        } else {
            let since = *self.wall_dark_since.get_or_insert(now);
            if self.saver.is_none() && now.duration_since(since) >= self.flags.screensaver_delay {
                self.start_saver(None);
            }
        }
        // Rotate every ten minutes, and at once if the running saver has just
        // been disabled in Settings.
        let disabled = self.saver.as_ref().is_some_and(|s| !self.settings.saver_enabled(s.name()));
        if self.saver.is_some() && (disabled || now.duration_since(self.saver_started) >= screensaver::ROTATE_EVERY) {
            self.start_saver(None);
        }
    }

    // ----------------------------------------------------------------- art-net

    /// Developer mode: the settings toggle, or `--developer` for this run.
    pub(super) fn developer(&self) -> bool {
        developer::on(self.flags.developer, &self.settings)
    }

    /// Keep the Art-Net worker in step with settings and the saver, from
    /// `logic` so it carries on while the window is covered (ADR 0052).
    ///
    /// The one place the saver lifecycle reaches the lighting, whatever
    /// started or stopped the saver -- the timer, a key, signal returning --
    /// like Electron's `notifyArtnetSaver`, so no new way of starting a
    /// saver can forget to report it.
    fn sync_artnet(&mut self, ctx: &egui::Context) {
        // Gated (#39): without developer mode a stale artnetEnabled is inert,
        // and turning developer mode off releases the lights as unticking
        // Enable Art-Net does.
        let cfg = developer::artnet_config(&self.settings, self.flags.developer);
        if cfg.enabled && self.artnet.is_none() {
            let ctx = ctx.clone();
            self.artnet = Some(ArtnetWorker::start(cfg.clone(), move || ctx.request_repaint()));
            self.artnet_config = Some(cfg.clone());
            // A saver already up is taken over now.
            self.artnet_saver = None;
        }
        let Some(worker) = &self.artnet else { return };

        if self.artnet_config.as_ref() != Some(&cfg) {
            // A target change switches between the colour and effect paths:
            // release first (renderer.js setArtnetTarget), or an effect we
            // started keeps running with nothing driving it. Unlike Electron
            // the running saver is then taken over again, from a fresh
            // snapshot of the room the release just put back.
            // Switching Art-Net off needs the same, while the client is still
            // live: afterwards a release posts nothing and the room stays on
            // the saver's last colour.
            if self.artnet_config.as_ref().is_some_and(|old| artnet::release_before(old, &cfg)) && self.artnet_saver.is_some() {
                worker.send(ArtnetMsg::Release);
                self.artnet_saver = None;
            }
            worker.send(ArtnetMsg::Config(cfg.clone()));
            self.artnet_config = Some(cfg.clone());
        }

        let current = self.saver.as_ref().map(|s| (s.index, self.saver_started));
        if current != self.artnet_saver {
            match (self.artnet_saver, &self.saver) {
                (None, Some(s)) => worker.send(ArtnetMsg::Activate(s.name().to_owned())),
                (Some(_), Some(s)) => worker.send(ArtnetMsg::Rotate(s.name().to_owned())),
                // After the saver has stopped drawing, so no frame of it can
                // land after the release and light the room again.
                (Some(_), None) => worker.send(ArtnetMsg::Release),
                (None, None) => {}
            }
            self.artnet_saver = current;
        }

        // The readback exists only while Art-Net is enabled (the 40x).
        observer::sync(cfg.enabled, || Some(worker.frames()));
    }

    // ------------------------------------------------------------------- keys

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let pressed: Vec<Key> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
                        if !modifiers.command && !modifiers.ctrl && !modifiers.alt => Some(*key),
                    _ => None,
                })
                .collect()
        });
        if !pressed.is_empty() {
            self.last_activity = Instant::now();
        }
        // Typing an input's name must not switch inputs or quit (Electron's
        // shortcuts ignore every form control for the same reason), and with
        // Settings open nothing behind the dialog should react at all. Esc
        // still gets through, to close it.
        let quiet = self.settings_pane.is_some() || ctx.egui_wants_keyboard_input();
        for key in pressed {
            let Some(action) = shortcuts::action_for(key) else { continue };
            if quiet && action != Action::Escape {
                continue;
            }
            self.run(action, ctx);
        }
    }

    /// A presenter's slide change, sent to the remote keyboard if enabled.
    fn remote_press(&mut self, ctx: &egui::Context, direction: remote_key::Direction) {
        let s = &self.settings;
        if !s.remote_keyboard_enabled || s.remote_keyboard_api_key.is_empty() {
            return;
        }
        let Some(url) = remote_key::url(&s.remote_keyboard_host, direction) else { return };
        let ctx = ctx.clone();
        self.remote
            .get_or_insert_with(|| remote_key::Sender::new(move || ctx.request_repaint()))
            .send(url, s.remote_keyboard_api_key.clone(), direction);
    }

    /// After leaving fullscreen, ask for the usual window size (a fullscreen
    /// builder carries none; see window_mode, #65). Sent in order, same frame.
    fn restore_window_size(&self, ctx: &egui::Context, was_fullscreen: bool) {
        let size = self.flags.window.unwrap_or([1500.0, 500.0]);
        for c in crate::window_mode::after_leaving_fullscreen(
            self.window_check.started_fullscreen(),
            was_fullscreen,
            cfg!(target_os = "macos"),
            size,
        ) {
            ctx.send_viewport_cmd(c);
        }
    }

    /// Freeze is instant both ways (ADR 0037); unfreezing flashes LIVE.
    fn set_frozen(&mut self, on: bool) {
        if self.frozen && !on {
            self.live_until = Some(Instant::now() + LIVE_FOR);
        }
        if on {
            self.live_until = None;
        }
        self.frozen = on;
    }

    fn run(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::SelectInput(i) => {
                if let Some(c) = self.choices().get(i).cloned() {
                    self.select(c, Side::Both);
                }
            }
            Action::LayoutDual => self.settings.layout_mode = Some(Layout::Dual),
            Action::LayoutSingle => self.settings.layout_mode = Some(Layout::Single),
            Action::Freeze => self.set_frozen(!self.frozen),
            Action::ScreensaverToggle => {
                if self.saver.is_some() {
                    self.dismiss_saver(Instant::now());
                } else {
                    self.saver_on_demand = true;
                    self.start_saver(None);
                }
            }
            Action::ScreensaverNext => self.step_saver(1),
            Action::ScreensaverPrev => self.step_saver(-1),
            Action::Fullscreen => {
                let fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
                self.restore_window_size(ctx, fs);
            }
            // One thing per press: close panels if any are open, and stop.
            Action::Escape => {
                if self.settings_pane.is_some() {
                    self.settings_pane = None;
                } else if self.dropdown_open || self.legend_open {
                    self.dropdown_open = false;
                    self.legend_open = false;
                } else {
                    self.set_frozen(false);
                    if self.saver_on_demand {
                        self.saver_on_demand = false;
                        self.saver = None;
                    }
                    let fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                    self.restore_window_size(ctx, fs);
                }
            }
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::RemoteBack => self.remote_press(ctx, remote_key::Direction::Left),
            Action::RemoteForward => self.remote_press(ctx, remote_key::Direction::Right),
        }
    }

    // --------------------------------------------------------------- painting

    fn paint_wall(&mut self, ui: &mut egui::Ui, rect: Rect, now: Instant, dt: f32) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::BLACK);
        // borderWidth: black bars over both side edges, inset from the content.
        let rect = wall_rect(rect, self.settings.border_width);

        if let Some(saver) = &mut self.saver {
            let t = now.duration_since(self.saver_started).as_secs_f32();
            saver.paint(&painter, rect, t, dt);
            if t < 4.0 {
                badge(&painter, rect.left_bottom() + vec2(16.0, -16.0), Align2::LEFT_BOTTOM, BADGE_BG,
                    &format!("{}  ·  seed {}", saver.name(), saver.seed), 1.0);
            }
            return;
        }

        // The halves at `layout_t`: dual at 1, single at 0, sliding between.
        let (l, divider, r) = transition::layout_rects(rect, dual_rects(rect, self.settings.center_gap), self.layout_t);
        let shown = transition::ease(self.layout_t);
        let settled = self.layout_t == 0.0 || self.layout_t == 1.0;
        for (i, half, opacity) in [(0, l, 1.0), (1, r, shown)] {
            if half.width() < 1.0 {
                continue;
            }
            let clipped = painter.with_clip_rect(half);
            let dip = &self.dips[i];
            if self.side_no_signal(i) && dip.fading().is_none() {
                let since = *self.board_since[i].get_or_insert(now);
                let down = self.down_since[i].map(|t| now.saturating_duration_since(t));
                let in_use = self.sides[i].as_ref().and_then(|id| self.slots.get(id).map(|s| in_use_shown(s, self.device_wanted(id)))).unwrap_or(false);
                let rows = screensaver::board_rows(&self.side_label(i), down, in_use);
                let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
                let caption = if in_use { screensaver::IN_USE_CAPTION } else { screensaver::PRESENTER_BOOTH };
                screensaver::paint_split_flap(&clipped, half, &rows, Some(caption),
                    now.duration_since(since).as_secs_f32());
            } else {
                self.board_since[i] = None;
                // While a dip fades, the outgoing input; then the new one.
                let id = dip.fading().map(str::to_owned).or_else(|| self.sides[i].clone());
                self.paint_input(&clipped, half, id.as_deref(), self.views[i], opacity);
            }
            let black = dip.black().max(1.0 - opacity);
            if black > 0.0 {
                clipped.rect_filled(half, 0.0, Color32::BLACK.gamma_multiply(black));
            }
        }
        // After the halves: a logo set wider than the gap lies over them.
        if let Some(logo) = self.logo.as_mut().filter(|_| divider.width() >= 1.0) {
            let r = logo_rect(divider, logo.size(), self.settings.logo_width);
            logo.paint(&painter, r, Color32::WHITE.gamma_multiply(shown), settled);
        }

        self.paint_aspect_hint(&painter, rect, now);

        if self.frozen {
            badge(&painter, rect.right_top() + vec2(-16.0, 16.0), Align2::RIGHT_TOP, FROZEN_RED, "FROZEN", 1.0);
        } else if self.live_until.is_some_and(|t| now < t) {
            badge(&painter, rect.right_top() + vec2(-16.0, 16.0), Align2::RIGHT_TOP, LIVE_GREEN, "LIVE", 1.0);
        } else {
            self.live_until = None;
        }
        if self.flags.hud {
            self.paint_hud(&painter, rect);
        }
    }

    /// Tell the card query which inputs are open, and take in what the cards
    /// reported (#40). Only SC0710s are asked; a mock never is.
    fn sync_card_source(&mut self) {
        let Ok(mut shared) = self.card.lock() else { return };
        shared.wanted = self.slots.keys().filter(|id| crate::card_source::is_sc0710(id)).cloned().collect();
        let answers = shared.answers.clone();
        drop(shared);
        if answers == self.card_res {
            return;
        }
        for id in self.card_res.keys().chain(answers.keys()).collect::<std::collections::BTreeSet<_>>() {
            let (was, now) = (self.card_res.get(id), answers.get(id));
            if was != now {
                let label = self.devices.iter().find(|d| &d.id == id).map_or_else(|| short_id(id), |d| d.label.clone());
                let show = |r: Option<&crate::card_source::Resolution>| r.map_or_else(|| "nothing".to_owned(), |(w, h)| format!("{w}x{h}"));
                log_info!("[Crop] {label}: the card reports {} (was {})", show(now), show(was));
            }
        }
        self.card_res = answers;
    }

    /// The source's shape as the card reports it, if this input crops at all.
    fn card_ratio(&self, id: &str) -> Option<f64> {
        if self.settings.crop_mode(id) == CropMode::Off {
            return None;
        }
        self.card_res.get(id).map(|&(w, h)| f64::from(w) / f64::from(h))
    }

    /// The laptop resolution tip (ADR 0016), as Electron's `updateAspectHint`:
    /// single view, a cropped picture narrower than 16:9 -- a laptop that
    /// could send 3840x768 and fill the wall. Shown for `ASPECT_HINT_FOR`
    /// from when the input or its crop changes; a 16:9 source (the Apple TV)
    /// is never cropped narrower and never gets it.
    fn paint_aspect_hint(&mut self, painter: &egui::Painter, rect: Rect, now: Instant) {
        let key = self.aspect_hint_for();
        if key.is_none() {
            self.aspect_hint_until = None;
        } else if key != self.aspect_hint {
            self.aspect_hint_until = Some(now + ASPECT_HINT_FOR);
            if let Some((id, shape)) = &key {
                log_info!("[Crop] {}: {shape} picture in single view, showing the 3840x768 tip", short_id(id));
            }
        }
        self.aspect_hint = key;
        if self.aspect_hint_until.is_some_and(|t| now < t) {
            let s = self.ui_scale;
            let font = crate::ui_scale::font(28.0, s, painter.ctx().pixels_per_point());
            let galley = painter.layout_no_wrap(ASPECT_HINT_TEXT.to_owned(), font, Color32::WHITE);
            let at = rect.center_top() + vec2(0.0, rect.height() * 0.06);
            let r = Align2::CENTER_TOP.anchor_size(at, galley.size()).expand2(vec2(28.0, 14.0) * s);
            painter.rect_filled(r, 12.0 * s, Color32::from_black_alpha(204));
            painter.galley(r.min + vec2(28.0, 14.0) * s, galley, Color32::WHITE);
        }
    }

    /// The input and crop shape the tip is due for, if any.
    fn aspect_hint_for(&self) -> Option<(String, String)> {
        if !self.settings.aspect_hint || self.settings.layout() != Layout::Single || self.side_no_signal(0) {
            return None;
        }
        let id = self.sides[0].as_ref()?;
        // A fixed view is a shape someone chose; the tip is for a guess.
        if self.views[0].is_some() || self.settings.crop_mode(id) == CropMode::Off {
            return None;
        }
        if let Some(ratio) = self.card_ratio(id) {
            let (w, h) = self.card_res[id];
            return aspect_hint_due(ratio).then(|| (id.clone(), format!("{w}x{h}")));
        }
        let crop = self.slots.get(id)?.crop.current()?;
        aspect_hint_due(crop.ratio).then(|| (id.clone(), crop.shape.clone()))
    }

    /// One input, cropped of its black bars and fitted inside `half`.
    fn paint_input(&self, painter: &egui::Painter, half: Rect, id: Option<&str>, view: Option<View>, opacity: f32) {
        let Some(slot) = id.and_then(|id| self.slots.get(id)) else { return };
        let Some(tex) = slot.texture.as_ref() else { return };
        // The black-bar crop as texture coordinates (Electron:
        // object-view-box), then object-fit: contain on what is left. A
        // fixed view (`view.rs`) is its own crop: nothing detected. Next,
        // the source resolution the card reports (#40): exact, no guessing.
        let [tw, th]: [f32; 2] = tex.size_vec2().into();
        let ([u0, v0], [u1, v1]) = if let Some(view) = view {
            view.uv(tw, th)
        } else if let Some(ratio) = id.and_then(|id| self.card_ratio(id)) {
            crate::view::fit_uv(ratio, tw, th)
        } else {
            let crop = slot.crop.current().filter(|_| id.is_some_and(|id| self.settings.crop_mode(id) != CropMode::Off));
            crop.map_or(([0.0, 0.0], [1.0, 1.0]), crate::crop::Crop::uv)
        };
        let size = tex.size_vec2() * vec2(u1 - u0, v1 - v0);
        let scale = (half.width() / size.x).min(half.height() / size.y);
        let px_scale = scale * painter.ctx().pixels_per_point();
        slot.drawn_scale.set(Some(slot.drawn_scale.get().map_or(px_scale, |s| s.min(px_scale))));
        let fit = Rect::from_center_size(half.center(), size * scale);
        painter.image(tex.id(), fit, Rect::from_min_max(pos2(u0, v0), pos2(u1, v1)), Color32::WHITE.gamma_multiply(opacity));
    }

    /// Compile the screensavers' shaders before they are needed, one per
    /// frame, once the window has kept its size for two seconds -- the size
    /// sets the supersampling, so a program compiled for a laptop window is
    /// not the one the wall uses. A size change starts it over (programs
    /// already built for a size are reused).
    fn warm_savers(&mut self, ctx: &egui::Context, frame: &eframe::Frame, now: Instant) {
        if let Some(gl) = frame.gl() {
            crate::strange_attractor::reclaim(gl);
        }
        let size = ctx.content_rect().size() * ctx.pixels_per_point();
        let px = [size.x.round() as i32, size.y.round() as i32];
        if px != self.warm_size.0 {
            self.warm_size = (px, now);
            self.warmed = 0;
            return;
        }
        // The savers that draw their own passes compile once, whatever the
        // size; after the first round they are no-ops.
        const OWN_PASSES: [fn(&eframe::glow::Context); 8] = [crate::weather::warm, crate::voronoi::warm,
            crate::metaballs::warm, crate::reaction_diffusion::warm, crate::starfield::warm,
            crate::wave_tank::warm, crate::strange_attractor::warm, crate::railyard::warm];
        let shaders = crate::shader_saver::SAVERS.len();
        let total = shaders + OWN_PASSES.len();
        if self.warmed >= total || now.duration_since(self.warm_size.1) < Duration::from_secs(2) {
            return;
        }
        let Some(gl) = frame.gl() else { return };
        if self.warmed < shaders {
            crate::shader_saver::warm(gl, self.warmed, px[0], px[1]);
        } else {
            OWN_PASSES[self.warmed - shaders](gl);
        }
        self.warmed += 1;
        if self.warmed == total {
            log_info!("[Screensaver] shaders compiled ahead for {}x{}", px[0], px[1]);
        }
        ctx.request_repaint();
    }

    /// Advance the layout slide and each side's dip, before painting.
    fn step_transitions(&mut self, dt: f32) {
        let reduced = self.settings.reduced_motion;
        let target = if self.settings.layout() == Layout::Dual { 1.0 } else { 0.0 };
        self.layout_t = transition::approach(self.layout_t, target, dt, transition::LAYOUT_SECS, reduced);
        for i in 0..2 {
            let ready = self.side_no_signal(i)
                || self.sides[i].as_ref().and_then(|id| self.slots.get(id)).is_some_and(|s| s.texture.is_some());
            self.dips[i].step(dt, ready, reduced);
        }
    }

    fn transitioning(&self) -> bool {
        let target = if self.settings.layout() == Layout::Dual { 1.0 } else { 0.0 };
        self.layout_t != target || self.dips.iter().any(transition::Dip::active)
    }

    /// `--hud`: one line per visible half, over its top-left corner.
    fn paint_hud(&self, painter: &egui::Painter, rect: Rect) {
        let halves: Vec<(usize, Rect)> = match self.settings.layout() {
            Layout::Single => vec![(0, rect)],
            Layout::Dual => {
                let (l, _, r) = dual_rects(rect, self.settings.center_gap);
                vec![(0, l), (1, r)]
            }
        };
        for (i, half) in halves {
            let Some(slot) = self.sides[i].as_ref().and_then(|id| self.slots.get(id)) else { continue };
            let size = slot.stream.as_ref().and_then(Stream::latest).map_or((0, 0), |f| (f.width(), f.height()));
            let mips = self.sides[i].as_ref().and_then(|id| self.gpu_textures.get(id)).map(|t| t.levels());
            let text = hud_text(size, slot.stats.last.as_ref(), mips, self.ui_fps, self.ui_busy_ms);
            let max_width = (half.width() - 32.0).max(80.0);
            hud_line(painter, half.left_top() + vec2(12.0, 12.0), &text, max_width);
        }
    }

    /// ADR 0054: the overlays' size, from the flag, settings.json or the
    /// screen. The style is rebuilt from the captured base only when the scale
    /// or pixels-per-point changes; the wall is never drawn from it.
    fn apply_ui_scale(&mut self, ctx: &egui::Context, screen: Vec2) {
        let (s, source) = crate::ui_scale::effective(self.flags.ui_scale, self.settings.ui_scale(), screen);
        let ppp = ctx.pixels_per_point();
        if crate::ui_scale::apply_style(ctx, &self.base_style, &mut self.applied_style, s, ppp) {
            log_info!("[UI] overlay scale {s} ({source}, screen {}x{} pt, ppp {ppp})", screen.x, screen.y);
        }
        self.ui_scale = s;
    }

    fn paint_toast(&mut self, ctx: &egui::Context, rect: Rect, now: Instant) {
        let Some((text, at)) = &self.toast else { return };
        if now.duration_since(*at) > TOAST_FOR || self.dropdown_open {
            self.toast = None;
            return;
        }
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("toast")));
        let s = self.ui_scale;
        badge(&painter, rect.center_bottom() - vec2(0.0, 80.0 * s), Align2::CENTER_BOTTOM, BADGE_BG, text, s);
    }

    fn dropdown(&mut self, ctx: &egui::Context, rect: Rect) {
        let (pickers, chips) = picker_plan(self.settings.layout(), self.settings.multi_view);
        let mut clicked: Option<(Choice, Side)> = None;
        let mut open_settings = false;
        let enabled = self.choices();
        let mut layout = self.settings.layout();
        let mut multi = self.settings.multi_view;
        // Edited as locals: the picker columns below borrow self.
        let mut volumes = [self.settings.left_volume, self.settings.right_volume];
        let shown_output = self.master.shown();
        let mut output = shown_output;
        let output_hint = match self.master.control() {
            Control::Os | Control::Unknown => "The computer's master volume, as in its sound settings",
            Control::App => "Beam's own level: there is no OS volume to set here",
        };
        let mut unmute_to = self.unmute_to;
        let s = self.ui_scale;
        let ppp = ctx.pixels_per_point();

        let resp = egui::Area::new(egui::Id::unique("wall-pickers"))
            .fixed_pos(rect.left_top())
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_width(rect.width());
                panel_frame(s).show(ui, |ui| {
                    ui.set_width(rect.width() - 32.0 * s);
                    ui.vertical_centered(|ui| {
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut layout, Layout::Dual, "Dual  D");
                            ui.selectable_value(&mut layout, Layout::Single, "Single  S");
                            ui.separator();
                            ui.checkbox(&mut multi, "Multi-view");
                            if self.flags.mock.is_some() {
                                ui.separator();
                                ui.weak(format!("mock mode: {} inputs", self.devices.len()));
                            }
                            if self.flags.no_signal {
                                ui.weak("· --no-signal");
                            }
                            ui.separator();
                            volume_row(ui, "Output volume", "Output", output_hint, &mut output, &mut unmute_to[2], s);
                            ui.separator();
                            open_settings = ui.button("Settings").clicked();
                        });
                    });
                    ui.add_space(8.0 * s);
                    ui.columns(pickers.len(), |cols| {
                        for (col, (title, side)) in cols.iter_mut().zip(&pickers) {
                            let half = usize::from(*side == Side::Right);
                            let current = Choice { id: self.sides[half].clone().unwrap_or_default(), view: self.views[half] };
                            col.label(egui::RichText::new(*title).small().weak());
                            col.label(egui::RichText::new(self.side_label(half)).strong());
                            let tile_sz = crate::ui_scale::tile_size(s, col.available_width(), enabled.len(), col.spacing().item_spacing.x, rect.height());
                            egui::ScrollArea::horizontal().id_salt(title).show(col, |ui| {
                                ui.horizontal(|ui| {
                                    for (idx, c) in enabled.iter().enumerate() {
                                        let selected = current == *c;
                                        let chip = chips.then(|| shortcuts::input_key_for(idx)).flatten();
                                        let label = crate::view::label(&self.label_of(Some(&c.id)), c.view);
                                        if tile(ui, &label, self.stills.get(&c.id), selected, chip, tile_sz, s, ppp).clicked() {
                                            clicked = Some((c.clone(), *side));
                                        }
                                    }
                                    if self.devices.is_empty() {
                                        ui.weak("No capture devices found");
                                    } else if enabled.is_empty() {
                                        ui.weak("Every input is disabled. Enable one in Settings.");
                                    }
                                });
                            });
                            // Volume belongs to the half, not the input; a
                            // both-halves picker sets both (ADR 0010).
                            let i = usize::from(*side == Side::Right);
                            let name = match side {
                                Side::Left if pickers.len() > 1 => "Volume, left half",
                                Side::Right => "Volume, right half",
                                Side::Both => "Volume, both halves",
                                Side::Left => "Volume",
                            };
                            col.add_space(4.0 * s);
                            let mut v = volumes[i];
                            if volume_row(col, name, "Volume", "", &mut v, &mut unmute_to[i], s) {
                                match side {
                                    Side::Both => volumes = [v, v],
                                    _ => volumes[i] = v,
                                }
                            }
                        }
                    });
                });
            });
        self.dropdown_bottom = resp.response.rect.bottom();
        self.settings.layout_mode = Some(layout);
        [self.settings.left_volume, self.settings.right_volume] = volumes;
        // Electron's systemVolume records what was last set, only when it
        // was the OS's volume that changed.
        if output != shown_output && self.master.set(output) {
            self.settings.system_volume = Some(os_volume::as_percent(output).into());
        }
        self.unmute_to = unmute_to;
        if open_settings {
            self.settings_pane = Some(Pane::Inputs);
            self.dropdown_open = false;
        }
        if multi != self.settings.multi_view {
            self.set_multi_view(multi);
        }
        if let Some((choice, side)) = clicked {
            self.select(choice, side);
        }
    }

    fn legend(&mut self, ctx: &egui::Context, rect: Rect) {
        let s = self.ui_scale;
        let resp = egui::Area::new(egui::Id::unique("legend"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -8.0 * s))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                panel_frame(s).show(ui, |ui| {
                    ui.set_max_width((rect.width() - 48.0 * s).min(900.0 * s));
                    egui::Grid::new("legend-grid").num_columns(4).spacing([16.0 * s, 6.0 * s]).show(ui, |ui| {
                        for (i, s) in shortcuts::SHORTCUTS.iter().enumerate() {
                            ui.label(egui::RichText::new(s.chips).monospace().strong());
                            ui.label(s.label);
                            if i % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                });
            });
        self.legend_top = resp.response.rect.top();
    }
}

/// Electron logs `deviceId.slice(0, 8)` -- eight hex characters of a hash.
/// Camera ids here are the device's own path (`\\?\pci#ven_12ab&dev_0710...`
/// on Windows), whose first characters are the same for every card, so they
/// are hashed (FNV-1a) to eight hex characters the same way. Mock ids are
/// already short and readable.
/// ADR 0038: hidden once the pointer has been still for CURSOR_IDLE, but
/// never while the controls, the legend or Settings are open.
fn cursor_hidden(idle: Duration, panels_open: bool) -> bool {
    !panels_open && idle >= CURSOR_IDLE
}

/// ADR 0019: stamped on the transition into no-signal only -- never restarted
/// while dark -- and cleared when signal returns.
fn down_clock(since: Option<Instant>, dark: bool, now: Instant) -> Option<Instant> {
    if dark { Some(since.unwrap_or(now)) } else { None }
}

/// Keep the display on (and the machine out of idle sleep) while the app
/// runs. Electron relied on the wall's power plan; a changed power plan or a
/// Windows update resetting it would blank the wall after the timeout.
fn keep_awake() -> Option<keepawake::KeepAwake> {
    match keepawake::Builder::default()
        .display(true)
        .idle(true)
        .reason("Showing the video wall")
        .app_name("Beam")
        .app_reverse_domain("nl.lab271.beam")
        .create()
    {
        Ok(k) => {
            log_info!("[App] keeping the display awake while running");
            Some(k)
        }
        Err(e) => {
            log_warn!("[App] could not keep the display awake: {e}");
            None
        }
    }
}

/// `BEAM_ORPHANED_REFERENCES`: reference sets for two devices that are not
/// connected, so the Settings section for them can be looked at with
/// `--mock`. Review runs never write settings, so these go nowhere.
fn seed_orphaned_references(s: &mut Settings) {
    let img = reference::Image { w: 48, h: 27, rgba: vec![0; 48 * 27 * 4] };
    let moved = "camera-\\\\?\\pci#ven_12ab&dev_0710&subsys_000e1cfa&rev_00#4&1f2e3d4&0&0010";
    for _ in 0..3 {
        reference::append(&mut s.no_signal_references, moved, &img);
    }
    s.input_mut(moved).name = Some("Left card (old slot)".into());
    reference::append(&mut s.no_signal_references, "mock-input-7", &img);
}

pub(crate) fn short_id(id: &str) -> String {
    if id.starts_with(capture::MOCK_PREFIX) {
        return id.to_owned();
    }
    let hash = id.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    format!("{hash:08x}")
}

/// `describeHealth()` from renderer.js, character for character:
/// `ok 60fps luma=80+/-64.1 1920x1080 reopens=0`. `+/-` rather than the
/// plus-minus sign, because the log is read with Windows tools that print it
/// as two garbage characters.
fn describe_health(info: &health::Info, frame: Option<&capture::Frame>) -> String {
    let (luma, std) = info.luma.map_or(("-".to_owned(), "-".to_owned()), |l| {
        (format!("{}", l.mean.round()), format!("{}", (l.std * 10.0).round() / 10.0))
    });
    let size = frame.map_or_else(|| "-".to_owned(), |f| format!("{}x{}", f.width(), f.height()));
    let error = info.error.as_deref().map(|e| format!(" error={e}")).unwrap_or_default();
    format!("{} {}fps luma={luma}+/-{std} {size} reopens={}{error}", info.status.name(), info.fps, info.attempts)
}

/// Drop the slots no side wants. A stream still running is stopped and handed
/// to the sweep, which keeps its device busy until the capture thread has ended
/// plus the release gap (ADR 0013). A slot with no stream already handed it
/// over (a health reopen).
fn close_unwanted(slots: &mut HashMap<String, Slot>, wanted: &[String], sweep: &mut crate::thumbs::Sweep<Stream>, now: f64) {
    let closed: Vec<String> = slots.keys().filter(|id| !wanted.contains(*id)).cloned().collect();
    for id in closed {
        if let Some(mut slot) = slots.remove(&id)
            && let Some(stream) = slot.stream.take()
        {
            sweep.close_for_wall(id, stream, now);
        }
    }
}

/// A slot closed for a health reopen opens again once its wait is over and the
/// sweep says the device is released (ADR 0008, 0013).
fn may_reattach(slot: &Slot, sweep: &mut crate::thumbs::Sweep<Stream>, id: &str, now: f64) -> bool {
    slot.stream.is_none() && slot.reopen_at.is_some_and(|t| now >= t) && sweep.claim(id, now)
}

/// Does Beam have a camera open on a card other than `id`: one of the wall's
/// streams with frames (`live`), or the thumbnail sweep's open stream? The
/// consent store is per program, so without this a failure on `id` whose
/// holder never writes to HKCU would read as "Beam itself" (#78).
fn beam_streams_elsewhere(live: &[String], sweep_open: Option<&str>, id: &str) -> bool {
    live.iter().any(|l| l != id) || sweep_open.is_some_and(|s| s != id)
}

/// [`check_health`], handing a stream it closed for a reopen to the sweep.
#[allow(clippy::too_many_arguments)]
fn check_and_hand_over(
    id: &str,
    slot: &mut Slot,
    sweep: &mut crate::thumbs::Sweep<Stream>,
    frame: Option<&capture::Frame>,
    now: f64,
    who: (&[&str], &str),
    summary: bool,
    crop: &(CropMode, Vec<SavedBox>),
    lookup: &dyn Fn() -> Option<crate::consent_store::Holder>,
) {
    if let Some(old) = check_health(id, slot, frame, now, who, summary, crop, lookup) {
        sweep.close_for_wall(id.to_owned(), old, now);
    }
}

/// Is this slot's card held by another program, and its device still there to
/// be held (#75)? A slot outlives its device, so the episode alone is not enough.
fn in_use_shown(slot: &Slot, wanted: bool) -> bool {
    wanted && slot.in_use.active()
}

/// Does this slot put the NO SIGNAL board up: it cannot be opened, another
/// program holds it, or the picture matches a no-signal reference.
/// `wanted`: the device is present and enabled.
fn slot_no_signal(slot: &Slot, wanted: bool) -> bool {
    slot.health.status() == Status::OpenFailed || slot.reference.no_signal || in_use_shown(slot, wanted)
}

/// One health sample for a device: feed the policy, log it per side, and
/// close the device for a reopen when the policy says so. A reopen returns the
/// stream, already taken out of the slot, for the caller to hand to the sweep.
#[allow(clippy::too_many_arguments)]
fn check_health(
    id: &str,
    slot: &mut Slot,
    frame: Option<&capture::Frame>,
    now: f64,
    // The halves showing this device, and its name: for the per-side lines.
    (sides, label): (&[&str], &str),
    summary: bool,
    (crop_mode, boxes): &(CropMode, Vec<SavedBox>),
    // Who holds the card; asked once per in-use episode, never per retry.
    lookup: &dyn Fn() -> Option<crate::consent_store::Holder>,
) -> Option<Stream> {
    let Some(stream) = &slot.stream else { return None };
    match stream.error() {
        // Failed before a single frame: it never opened.
        Some(e) if frame.is_none() => {
            if slot.health.status() != Status::OpenFailed {
                slot.health.open_failed(now, &e);
                // The capture thread stays quiet about a card held elsewhere;
                // say it once per episode, with the raw error as evidence.
                if let Some(crate::in_use::Event::Started) = slot.in_use.failed(crate::in_use::classify(&e), now) {
                    let s = (slot.health.decide(now).wait_ms / 1000.0).round();
                    slot.in_use.set_holder(lookup());
                    log_warn!("{}", crate::in_use::in_use_line(label, slot.in_use.holder(), s, &e));
                }
            }
        }
        Some(_) => {
            slot.health.sample(Sample { frames: frame.map(|f| f.seq), ended: true, stats: None }, now);
        }
        None => {
            if frame.is_some()
                && let Some(crate::in_use::Event::Ended { ms }) = slot.in_use.opened(now)
            {
                log_info!("[Video] {label}: free again after {:.0} s", ms / 1000.0);
            }
            // One thumbnail serves both the flatness check and the crop, as
            // in Electron since #314.
            let (tw, th) = HEALTH_THUMB;
            let thumb = frame.map(|f| f.health_thumbnail(tw, th));
            let stats = thumb.as_ref().map(|t| health::luma_stats(t));
            let uniform = stats.as_ref().is_some_and(health::is_uniform);
            slot.health.sample(Sample { frames: Some(frame.map_or(0, |f| f.seq)), ended: false, stats }, now);
            slot.crop.set_mode(*crop_mode);
            if let (Some(t), Some(f)) = (&thumb, frame) {
                let luma = crate::crop::luma_grid(t);
                let what = match crop_mode {
                    CropMode::Off => None,
                    CropMode::Automatic => {
                        let detected = crate::crop::detect(&luma, tw, th, f.width(), f.height());
                        slot.crop.update(detected.as_ref()).then(|| {
                            slot.crop.current().map_or_else(|| "none".to_owned(), |c| {
                                format!("{} {} of {}x{} (measured {:.3}:1)", c.shape, c.css(), f.width(), f.height(), c.measured)
                            })
                        })
                    }
                    CropMode::Saved => {
                        slot.crop.update_saved(&luma, tw, th, uniform, boxes)
                    }
                };
                if let Some(what) = what {
                    for side in sides {
                        log_info!("[Crop] {side} ({label}): {what}");
                    }
                }
            }
        }
    }
    // An attempt that got past opening but delivers nothing is not "in use"
    // any more: say what it is instead (ADR 0019).
    if matches!(slot.health.status(), Status::NoFrames | Status::Stalled | Status::Ended)
        && let Some(crate::in_use::Event::Ended { ms }) = slot.in_use.cleared(now)
    {
        log_info!("[Video] {label}: no longer in use by another program after {:.0} s, but {}", ms / 1000.0, slot.health.status().name());
    }
    let info = slot.health.info();
    let described = describe_health(&info, frame);
    if slot.last_logged != Some(info.status) {
        let from = slot.last_logged.map_or("start", Status::name);
        for side in sides {
            if matches!(info.status, Status::Ok | Status::Opening | Status::Idle) {
                log_info!("[Health] {side} ({label}): {from} -> {described}");
            } else {
                log_warn!("[Health] {side} ({label}): {from} -> {described}");
            }
        }
        slot.last_logged = Some(info.status);
    } else if summary && info.status != Status::Idle {
        for side in sides {
            log_info!("[Health] {side} ({label}): {described}");
        }
    }
    let decision = slot.health.decide(now);
    if decision.reopen {
        slot.health.reopening(now);
        let reason = decision.reason.map_or("?", Status::name);
        log_warn!(
            "[Health] reopening {} ({label}) for {}: {} {reason}, attempt {}",
            short_id(id), sides.join("+"), sides.first().copied().unwrap_or("?"), slot.health.info().attempts
        );
        // The caller stops the stream and hands it to the sweep, which keeps
        // the device busy until the thread has ended plus the release gap, "so
        // the driver sees the device closed rather than a handover".
        let old = slot.stream.take();
        slot.texture = None;
        slot.reopen_at = Some(now + health_limits::REOPEN_RELEASE_MS);
        return old;
    }
    None
}

fn panel_frame(s: f32) -> egui::Frame {
    egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(16, 16, 20, 235))
        .corner_radius(CornerRadius::same((12.0 * s).round() as u8))
        .inner_margin(16.0 * s)
        .outer_margin(8.0 * s)
}

/// The `--hud` text: two lines, three once a report exists (the pacer's
/// repeated/dropped), so it fits a half of a 1500 pt window.
/// Line 1 is the size and the rates, line 2 the costs, mips and the UI's own timing.
fn hud_text(size: (usize, usize), report: Option<&Report>, mips: Option<u32>, ui_fps: f32, ui_ms: f32) -> String {
    let first = match report {
        Some(r) => format!("{}x{} · {}", size.0, size.1, r.rates()),
        None => format!("{}x{} · measuring…", size.0, size.1),
    };
    let mut second: Vec<String> = Vec::new();
    second.extend(report.and_then(Report::costs));
    second.extend(mips.map(|m| format!("mips {m}")));
    second.push(format!("ui {ui_fps:.0} fps {ui_ms:.1} ms"));
    match report {
        Some(r) => format!("{first}\n{}\n{}", r.pacing(), second.join(" · ")),
        None => format!("{first}\n{}", second.join(" · ")),
    }
}

/// Wraps at `max_width` as a backstop, so a line never runs past its half.
fn hud_line(painter: &egui::Painter, at: egui::Pos2, text: &str, max_width: f32) {
    let galley = painter.layout(text.to_owned(), FontId::monospace(14.0), Color32::from_rgb(120, 255, 140), max_width);
    let r = Rect::from_min_size(at, galley.size()).expand2(vec2(8.0, 4.0));
    painter.rect_filled(r, 4.0, Color32::from_black_alpha(200));
    painter.galley(at, galley, Color32::WHITE);
}

const BADGE_BG: Color32 = Color32::from_black_alpha(190);

/// `s` is 1.0 for the wall's own badges (FROZEN, LIVE, the saver's name) and
/// the overlay scale for the input toast (ADR 0054).
fn badge(painter: &egui::Painter, at: egui::Pos2, align: Align2, fill: Color32, text: &str, s: f32) {
    // 22 at s = 1, and never under the 12 px floor (ADR 0039).
    let font = crate::ui_scale::font(22.0, s, painter.ctx().pixels_per_point());
    let galley = painter.layout_no_wrap(text.to_owned(), font, Color32::WHITE);
    let r = align.anchor_size(at, galley.size()).expand2(vec2(16.0, 8.0) * s);
    painter.rect_filled(r, 8.0 * s, fill);
    painter.galley(r.min + vec2(16.0, 8.0) * s, galley, Color32::WHITE);
}

/// A speaker button, a label and a 0-100% slider over a 0..1 volume, as
/// Electron's `.picker-volume` / `.capsule-volume`. The button mutes (volume
/// 0, there is no separate mute state) and restores what was there before.
/// True if the volume changed.
fn volume_row(ui: &mut egui::Ui, a11y: &str, label: &str, hint: &str, volume: &mut f32, unmute_to: &mut f32, s: f32) -> bool {
    let before = *volume;
    ui.horizontal(|ui| {
        let muted = *volume <= 0.0;
        // The level icon steps at a third and two thirds, as Electron's.
        let icon = match *volume {
            v if v <= 0.0 => "\u{1F507}",
            v if v < 1.0 / 3.0 => "\u{1F508}",
            v if v < 2.0 / 3.0 => "\u{1F509}",
            _ => "\u{1F50A}",
        };
        let button = ui.add(egui::Button::new(icon).frame(false).min_size(Vec2::splat(ui.spacing().interact_size.y)))
            .on_hover_text(if muted { "Unmute" } else { "Mute" });
        if button.clicked() {
            if muted {
                *volume = if *unmute_to > 0.0 { *unmute_to } else { 1.0 };
            } else {
                *unmute_to = *volume;
                *volume = 0.0;
            }
        }
        let label = ui.label(egui::RichText::new(label).small().weak());
        if !hint.is_empty() {
            label.on_hover_text(hint);
        }
        let mut pct = (*volume * 100.0).round();
        ui.spacing_mut().slider_width = 140.0 * s;
        let slider = ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).step_by(1.0).fixed_decimals(0).suffix("%"));
        slider.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, a11y));
        if slider.changed() {
            *volume = pct / 100.0;
        }
    });
    *volume != before
}

/// One input tile: a still of `size` (`ui_scale::tile_size`: 128x72 times the
/// overlay scale, more when the half has room, never the whole strip -- a
/// first pass at `width: 100%` in the Electron app measured 292x164) with the
/// name under it.
#[allow(clippy::too_many_arguments)]
fn tile(ui: &mut egui::Ui, label: &str, still: Option<&VideoTexture>, selected: bool, chip: Option<&str>, size: Vec2, s: f32, ppp: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size.x, size.y + 22.0 * s), Sense::click());
    let img = Rect::from_min_size(rect.min, size);
    let p = ui.painter();
    match still {
        Some(t) => {
            p.image(t.id(), img, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            p.rect_filled(img, 6.0 * s, Color32::from_gray(30));
            p.text(img.center(), Align2::CENTER_CENTER, "no preview", crate::ui_scale::font(12.0, s, ppp), Color32::from_gray(110));
        }
    }
    let stroke = if selected {
        Stroke::new(3.0 * s, Color32::from_rgb(90, 160, 255))
    } else if resp.hovered() {
        Stroke::new(2.0 * s, Color32::from_gray(160))
    } else {
        Stroke::new(1.0 * s, Color32::from_gray(60))
    };
    p.rect_stroke(img, 6.0 * s, stroke, StrokeKind::Inside);
    let name_pos = pos2(img.left(), img.bottom() + 4.0 * s);
    let name = p.layout(label.to_owned(), crate::ui_scale::font(12.0, s, ppp), Color32::from_gray(220), size.x - 20.0 * s);
    p.galley(name_pos, name, Color32::from_gray(220));
    if let Some(k) = chip {
        let c = Rect::from_min_size(pos2(img.right() - 18.0 * s, img.bottom() + 3.0 * s), vec2(18.0, 16.0) * s);
        p.rect_filled(c, 4.0 * s, Color32::from_gray(70));
        p.text(c.center(), Align2::CENTER_CENTER, k, FontId::monospace(crate::ui_scale::text_pt(12.0, s, ppp)), Color32::WHITE);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl eframe::App for Beam {
    /// Everything that must keep running when nobody can see the window.
    ///
    /// eframe skips `ui()` entirely while the window is hidden or covered, and
    /// calls only this. Health, reopening and device polling lived in `ui()`
    /// at first, and a covered window simply stopped recovering its cards --
    /// found by `--mock-fault` with the window behind others. On the wall any
    /// window over the app (an update prompt, say) would have done the same.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.window_check.tick(ctx, Instant::now());
        self.log_display_rate(frame);
        self.poll_devices(ctx);
        // One clock reading for both, so they agree on who is busy.
        let now = self.now_ms();
        self.sync_streams(ctx, now);
        self.sweep_thumbnails(ctx, now);
        self.sample_health();
        self.detect_references(ctx);
        self.sync_card_source();
        // Read while the controls are open, so a change made outside Beam
        // shows; an OS mute leaves the unmute button its level.
        if let Some(level) = self.master.tick(Instant::now(), self.dropdown_open) {
            self.unmute_to[2] = level;
        }
        self.sync_audio();
        self.update_saver(Instant::now());
        *self.weather_config.lock().unwrap() = weather_config(&self.settings);
        self.sync_artnet(ctx);
        if let Some(last) = self.remote.as_ref().and_then(remote_key::Sender::poll) {
            self.remote_last = Some(last);
        }
        self.update_down_clocks(Instant::now());
        self.store.tick(&self.settings);
        // Wake up on our own: with every input stalled or failed no frames
        // arrive to request a repaint, and the reopen timers would never fire.
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        // Every change to settings, from any control or key, is caught by
        // comparing against this at the end of the frame -- one place, like
        // Electron's saveSettings(), so no call site can forget to save.
        let before = self.settings.clone();
        self.ui_frames.0 += 1;
        let since = now.duration_since(self.ui_frames.1);
        if since >= Duration::from_secs(1) {
            self.ui_fps = self.ui_frames.0 as f32 / since.as_secs_f32();
            self.ui_frames = (0, now);
            self.ui_busy_ms = self.ui_busy.0.as_secs_f32() * 1000.0 / self.ui_busy.1.max(1) as f32;
            self.ui_busy = (Duration::ZERO, 0);
            self.judge_pacing();
        }
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
        // Only intervals between flowing frames say anything about vsync.
        if dt < 0.1 {
            if self.ui_intervals.len() >= 120 {
                self.ui_intervals.pop_front();
            }
            self.ui_intervals.push_back(dt * 1000.0);
        }
        self.last_frame = now;

        let rect = ui.max_rect();
        self.apply_ui_scale(&ctx, rect.size());
        self.handle_keys(&ctx);
        self.update_frames(&ctx, frame);
        self.warm_savers(&ctx, frame, now);

        self.sync_views();
        self.step_transitions(dt);
        self.paint_wall(ui, rect, now, dt);

        // Hover-to-reveal on the top and bottom edges; a tap there toggles.
        let was_open = self.dropdown_open;
        let (pointer, moved, tapped) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.is_moving(), i.pointer.primary_clicked()));
        if moved || tapped {
            self.last_activity = now;
            self.last_pointer_move = now;
        }
        match pointer.filter(|_| self.saver.is_some() && moved) {
            Some(p) if self.shake.moved(p.x, now) => {
                log_info!("[Screensaver] dismissed by a mouse shake");
                self.dismiss_saver(now);
            }
            Some(_) => {}
            None if self.saver.is_none() => self.shake.reset(),
            None => {}
        }
        if let Some(p) = pointer.filter(|_| self.settings_pane.is_none()) {
            if p.y <= rect.top() + EDGE_PX {
                self.dropdown_open = true;
            } else if self.dropdown_open && p.y > self.dropdown_bottom + CLOSE_MARGIN * self.ui_scale {
                self.dropdown_open = false;
            }
            if p.y >= rect.bottom() - EDGE_PX {
                self.legend_open = true;
            } else if self.legend_open && p.y < self.legend_top - CLOSE_MARGIN * self.ui_scale {
                self.legend_open = false;
            }
        }
        if let Some(open) = self.review.as_ref().and_then(|r| r.open.clone()) {
            self.dropdown_open = open == "dropdown";
            self.legend_open = open == "legend";
            if let Some(pane) = open.strip_prefix("settings") {
                self.settings_pane.get_or_insert(match pane { ":layout" => Pane::Layout, ":remote" => Pane::RemoteKeyboard, ":screensavers" => Pane::Screensavers, ":artnet" if self.developer() => Pane::Artnet, ":developer" => Pane::Developer, _ => Pane::Inputs });
            }
            self.last_activity = now;
        }
        if self.dropdown_open && now.duration_since(self.last_activity) > DROPDOWN_IDLE {
            self.dropdown_open = false;
        }
        if self.dropdown_open && !was_open {
            self.request_thumbnails();
        }
        if self.dropdown_open {
            self.dropdown(&ctx, rect);
        }
        if self.legend_open {
            self.legend(&ctx, rect);
        }
        self.paint_toast(&ctx, rect, now);
        self.settings_dialog(&ctx, rect);

        // Last, so it overrides whatever cursor a widget asked for.
        let panels_open = self.dropdown_open || self.legend_open || self.settings_pane.is_some();
        if cursor_hidden(now.duration_since(self.last_pointer_move), panels_open) {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        // The halves' current inputs are part of settings (leftDeviceId /
        // rightDeviceId). Not overwritten with None before a side has an
        // input: that is how Electron once forgot the wall's input on restart.
        self.sync_views();
        for (i, saved) in [&mut self.settings.left_device_id, &mut self.settings.right_device_id].into_iter().enumerate() {
            if self.sides[i].is_some() {
                saved.clone_from(&self.sides[i]);
            }
        }
        // Alongside, each half's view; only while it has one, so a file
        // without fixed views gains no keys.
        for (i, saved) in [&mut self.settings.beam_left_view, &mut self.settings.beam_right_view].into_iter().enumerate() {
            if let Some(v) = self.views[i] {
                *saved = Some(v.key().to_owned());
            }
        }
        if self.settings != before {
            self.store.mark_dirty();
        }
        self.store.tick(&self.settings);
        if let Some(review) = &mut self.review {
            review.tick(&ctx);
        }
        if let Some(r) = self.review.as_mut().filter(|r| r.capture_reference_at.is_some_and(|at| now >= at)) {
            r.capture_reference_at = None;
            if let Some(id) = self.sides[0].clone() {
                self.capture_reference(&id);
            }
        }

        self.ui_busy.0 += now.elapsed();
        self.ui_busy.1 += 1;

        // Animate the board and savers; capture threads request repaints for
        // new frames themselves.
        if self.saver.is_some() || self.board_since.iter().any(Option::is_some) || self.toast.is_some() || self.live_until.is_some() || self.transitioning() {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.store.flush(&self.settings);
        if let Some(u) = &self.updater {
            u.on_exit();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn review_runs_never_touch_real_capture() {
        assert!(super::real_capture(None, false), "the wall");
        assert!(!super::real_capture(None, true), "BEAM_SCREENSHOT without --mock");
        assert!(!super::real_capture(Some(2), false));
        assert!(!super::real_capture(Some(2), true));
    }

    #[test]
    fn hud_puts_timing_below_the_rates_for_every_input() {
        let mut r = crate::render_stats::Report { source_fps: 60.0, shown_fps: 60.0, skipped: 0, repeats: 0, drops: 0, delay_ms: 1.0, upload_ms: None, gpu_ms: None };
        let t = super::hud_text((1280, 720), Some(&r), None, 60.0, 3.0);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 3, "{t}");
        assert_eq!(lines[1], "repeated 0 · dropped 0", "{t}");
        assert!(lines[2].starts_with("ui "), "{t}");
        r.upload_ms = Some(1.0);
        r.gpu_ms = Some(2.0);
        let t = super::hud_text((3840, 2160), Some(&r), Some(1), 60.0, 3.0);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 3, "{t}");
        assert!(lines[2].starts_with("upload ") && lines[2].contains("mips 1"), "{t}");
        assert_eq!(super::hud_text((0, 0), None, None, 60.0, 3.0).lines().count(), 2);
    }

    #[test]
    fn hud_lines_fit_half_a_1500_point_window() {
        let r = crate::render_stats::Report { source_fps: 60.0, shown_fps: 60.0, skipped: 9999, repeats: 9999, drops: 9999, delay_ms: 999.9, upload_ms: Some(99.9), gpu_ms: Some(99.9) };
        let t = super::hud_text((3840, 2160), Some(&r), Some(12), 120.0, 99.9);
        for l in t.lines() {
            assert!(l.chars().count() <= 80, "{} chars: {l}", l.chars().count());
        }
    }

    use super::*;

    #[test]
    fn only_pictures_narrower_than_16_9_get_the_laptop_tip() {
        for (shape, ratio) in [("16:10", 1.6), ("MacBook", 1.542), ("4:3", 4.0 / 3.0)] {
            assert!(aspect_hint_due(ratio), "{shape}");
        }
        for (shape, ratio) in [("16:9", 16.0 / 9.0), ("21:9", 64.0 / 27.0), ("5:1", 5.0)] {
            assert!(!aspect_hint_due(ratio), "{shape}");
        }
    }

    fn devs(ids: &[&str]) -> Vec<Device> {
        ids.iter().map(|id| Device { id: (*id).into(), label: id.to_uppercase(), index: None, test_pattern: None, mock_fault: None, mock_shape: None }).collect()
    }

    fn ids(sides: [Option<String>; 2]) -> [Option<&'static str>; 2] {
        sides.map(|s| s.map(|s| &*s.leak()))
    }

    #[test]
    fn first_launch_takes_the_first_two_enabled_inputs() {
        let mut s = Settings::default();
        s.input_mut("a").enabled = false;
        let d = devs(&["a", "b", "c"]);
        assert_eq!(ids(choose_sides(&d, &s, &[None, None], true)), [Some("b"), Some("c")]);
    }

    #[test]
    fn saved_sides_beat_the_defaults_and_vanished_ones_are_ignored() {
        let s = Settings { left_device_id: Some("c".into()), right_device_id: Some("gone".into()), ..Default::default() };
        assert_eq!(ids(choose_sides(&devs(&["a", "b", "c"]), &s, &[None, None], true)), [Some("c"), Some("b")]);
    }

    #[test]
    fn default_input_wins_at_startup_only_and_only_if_enabled() {
        let mut s = Settings { default_input_id: Some("b".into()), left_device_id: Some("a".into()), ..Default::default() };
        let d = devs(&["a", "b"]);
        assert_eq!(ids(choose_sides(&d, &s, &[None, None], true)), [Some("b"), Some("b")]);
        // A hot-plug later keeps what is on screen.
        let on_screen = [Some("a".to_string()), Some("a".to_string())];
        assert_eq!(ids(choose_sides(&d, &s, &on_screen, false)), [Some("a"), Some("a")]);
        s.input_mut("b").enabled = false;
        assert_eq!(ids(choose_sides(&d, &s, &[None, None], true))[0], Some("a"));
    }

    #[test]
    fn without_multi_view_the_right_half_copies_the_left() {
        let s = Settings { multi_view: false, ..Default::default() };
        assert_eq!(ids(choose_sides(&devs(&["a", "b"]), &s, &[None, None], true)), [Some("a"), Some("a")]);
    }

    fn running_slot(id: &str) -> Slot {
        let mut device = capture::mock_devices(1, None, None, None).remove(0);
        device.id = id.into();
        Slot::open(&device, &egui::Context::default(), 0.0)
    }

    #[test]
    fn off_resets_the_crop_so_saved_does_not_bring_back_a_stale_one() {
        let device = capture::mock_devices(1, None, None, None).remove(0);
        let mut slot = Slot::open(&device, &egui::Context::default(), 0.0);
        let started = Instant::now();
        let frame = loop {
            if let Some(f) = slot.stream.as_ref().and_then(Stream::latest) {
                break f;
            }
            assert!(started.elapsed().as_secs() < 5, "the mock never produced a frame");
            std::thread::sleep(Duration::from_millis(5));
        };
        // A 5:1 band entered in Saved mode.
        let boxes = crate::crop::built_in_boxes().to_vec();
        let (w, h) = (crate::crop::SAMPLE_W, crate::crop::SAMPLE_H);
        let mut luma = vec![0u8; w * h];
        for y in 70..147 {
            luma[y * w..(y + 1) * w].fill(128);
        }
        for _ in 0..crate::crop::STABLE_SAMPLES {
            slot.crop.update_saved(&luma, w, h, false, &boxes);
        }
        assert!(slot.crop.current().is_some());
        let sides: &[&str] = &["left"];
        let check = |slot: &mut Slot, mode| {
            check_health("m1", slot, Some(&frame), 0.0, (sides, "Mock"), false, &(mode, boxes.clone()), &|| None);
        };
        check(&mut slot, CropMode::Off);
        assert!(slot.crop.current().is_none(), "Off drops the crop");
        check(&mut slot, CropMode::Saved);
        assert!(slot.crop.current().is_none(), "Saved starts over, and the mock has no bars");
    }

    /// Reap at `at` until the sweep says `id` is free at `free_at`.
    fn reap_until_free(sweep: &mut crate::thumbs::Sweep<Stream>, id: &str, at: f64, free_at: f64) {
        let started = Instant::now();
        while sweep.busy(id, free_at) {
            sweep.reap_wall(at);
            assert!(started.elapsed().as_secs() < 2, "the stopped stream was never reaped");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_health_reopen_hands_its_stream_over() {
        let device = capture::mock_devices(1, None, Some(capture::MockFault::Fail), None).remove(0);
        let mut slot = Slot::open(&device, &egui::Context::default(), 0.0);
        let started = Instant::now();
        while slot.stream.as_ref().is_some_and(|s| s.error().is_none()) {
            assert!(started.elapsed().as_secs() < 2, "the mock never failed");
            std::thread::sleep(Duration::from_millis(5));
        }
        let sides: &[&str] = &["left"];
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        let mut check = |slot: &mut Slot, now| check_and_hand_over("mock-input-1", slot, &mut sweep, None, now, (sides, "Mock"), false, &(CropMode::Off, Vec::new()), &|| None);
        check(&mut slot, 0.0);
        assert!(slot.stream.is_some());
        check(&mut slot, 2000.0);
        assert!(slot.stream.is_none());
        assert_eq!(slot.reopen_at, Some(2500.0));
        // The sweep holds the device, even far later, until it reaps the thread.
        assert!(sweep.busy("mock-input-1", 12_000.0));
        reap_until_free(&mut sweep, "mock-input-1", 3000.0, 3500.0);
    }

    use crate::settings_status::InputState;
    use settings_ui::slot_state;

    fn failed_slot(fault: capture::MockFault) -> Slot {
        let device = capture::mock_devices(1, None, Some(fault), None).remove(0);
        let slot = Slot::open(&device, &egui::Context::default(), 0.0);
        let started = Instant::now();
        while slot.stream.as_ref().is_some_and(|s| s.error().is_none()) {
            assert!(started.elapsed().as_secs() < 2, "the mock never failed");
            std::thread::sleep(Duration::from_millis(5));
        }
        slot
    }

    #[test]
    fn a_busy_card_is_in_use_across_reopens() {
        let mut slot = failed_slot(capture::MockFault::Busy);
        let sides: &[&str] = &["left"];
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        let mut check = |slot: &mut Slot, now| check_and_hand_over("mock-input-1", slot, &mut sweep, None, now, (sides, "Mock"), false, &(CropMode::Off, Vec::new()), &|| None);
        assert!(!slot.in_use.active());
        check(&mut slot, 0.0);
        assert!(slot.in_use.active());
        assert!(slot_no_signal(&slot, true));
        check(&mut slot, 2000.0);
        assert!(slot.stream.is_none(), "the reopen closes the stream");
        assert!(slot.in_use.active(), "the episode outlives the stream");
        reap_until_free(&mut sweep, "mock-input-1", 3000.0, 3500.0);
        let device = capture::mock_devices(1, None, Some(capture::MockFault::Busy), None).remove(0);
        slot.attach(&device, &egui::Context::default(), 3500.0);
        assert!(slot.in_use.active(), "attach must not end the episode");
        assert!(slot_no_signal(&slot, true), "the board stays up through Opening");
        assert_eq!(slot_state(&slot, true), InputState::InUse(None));
    }

    #[test]
    fn the_holder_is_looked_up_once_per_episode() {
        use crate::consent_store::Holder;
        let calls = std::cell::Cell::new(0);
        let lookup = || {
            calls.set(calls.get() + 1);
            Some(Holder::Programs(vec!["X".into()]))
        };
        let mut slot = failed_slot(capture::MockFault::Busy);
        let sides: &[&str] = &["left"];
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        let check = |slot: &mut Slot, sweep: &mut crate::thumbs::Sweep<Stream>, now| {
            check_and_hand_over("mock-input-1", slot, sweep, None, now, (sides, "Mock"), false, &(CropMode::Off, Vec::new()), &lookup)
        };
        check(&mut slot, &mut sweep, 0.0);
        check(&mut slot, &mut sweep, 2000.0);
        assert!(slot.stream.is_none(), "the reopen closes the stream");
        reap_until_free(&mut sweep, "mock-input-1", 3000.0, 3500.0);
        let device = capture::mock_devices(1, None, Some(capture::MockFault::Busy), None).remove(0);
        slot.attach(&device, &egui::Context::default(), 3500.0);
        let started = Instant::now();
        while slot.stream.as_ref().is_some_and(|s| s.error().is_none()) {
            assert!(started.elapsed().as_secs() < 2, "the mock never failed");
            std::thread::sleep(Duration::from_millis(5));
        }
        check(&mut slot, &mut sweep, 3500.0);
        assert_eq!(slot.health.status(), Status::OpenFailed, "the second attempt failed too");
        assert_eq!(calls.get(), 1, "once per episode, not per retry");
        assert_eq!(slot_state(&slot, true), InputState::InUse(Some("X".into())));
    }

    #[test]
    fn beam_streaming_elsewhere_counts_the_wall_and_the_sweep() {
        let live = vec!["a".to_owned()];
        assert!(beam_streams_elsewhere(&live, None, "b"), "card A streams while B fails");
        assert!(!beam_streams_elsewhere(&live, None, "a"), "its own stream is not elsewhere");
        assert!(!beam_streams_elsewhere(&[], None, "b"));
        assert!(beam_streams_elsewhere(&[], Some("c"), "b"), "the sweep holds card C");
        assert!(!beam_streams_elsewhere(&[], Some("b"), "b"));
    }

    #[test]
    fn a_failed_open_for_another_reason_is_not_in_use() {
        let mut slot = failed_slot(capture::MockFault::Fail);
        let sides: &[&str] = &["left"];
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        check_and_hand_over("mock-input-1", &mut slot, &mut sweep, None, 0.0, (sides, "Mock"), false, &(CropMode::Off, Vec::new()), &|| None);
        assert!(!slot.in_use.active());
        assert!(slot_no_signal(&slot, true), "still the plain NO SIGNAL board");
        assert!(matches!(slot_state(&slot, true), InputState::Failed(_)));
    }

    #[test]
    fn an_attempt_that_opens_but_delivers_nothing_ends_the_episode() {
        let mut slot = running_slot("mock-input-1");
        slot.in_use.failed(Some(crate::in_use::Problem::InUse), 0.0);
        let sides: &[&str] = &["left"];
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        let mut check = |slot: &mut Slot, now| check_and_hand_over("mock-input-1", slot, &mut sweep, None, now, (sides, "Mock"), false, &(CropMode::Off, Vec::new()), &|| None);
        check(&mut slot, 1000.0);
        assert!(slot.in_use.active(), "still opening");
        check(&mut slot, 20_000.0);
        assert_eq!(slot.health.status(), Status::NoFrames);
        assert!(!slot.in_use.active());
        assert!(!matches!(slot_state(&slot, true), InputState::InUse(_)), "the policy reopens it, so Settings says Reopening");
    }

    #[test]
    fn a_vanished_device_is_not_shown_as_in_use() {
        let mut slot = running_slot("mock-input-1");
        slot.in_use.failed(Some(crate::in_use::Problem::InUse), 0.0);
        assert!(in_use_shown(&slot, true));
        assert!(!in_use_shown(&slot, false));
        assert!(!slot_no_signal(&slot, false));
        assert!(!matches!(slot_state(&slot, false), InputState::InUse(_)));
    }

    #[test]
    fn a_closed_slot_keeps_its_device_busy_until_its_thread_ends() {
        let mut slots = HashMap::from([("m1".to_owned(), running_slot("m1"))]);
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        close_unwanted(&mut slots, &[], &mut sweep, 100.0);
        assert!(slots.is_empty());
        assert!(sweep.busy("m1", 100.0 + 10_000.0), "dropping the stream must not free the device");
        assert!(!sweep.claim("m1", 100.0));
        reap_until_free(&mut sweep, "m1", 2000.0, 2500.0);
        assert!(sweep.busy("m1", 2499.0), "the gap counts from the thread ending");
    }

    #[test]
    fn a_wanted_slot_is_left_alone_by_close_unwanted() {
        let mut slots = HashMap::from([("m1".to_owned(), running_slot("m1"))]);
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        close_unwanted(&mut slots, &["m1".to_owned()], &mut sweep, 0.0);
        assert!(slots["m1"].stream.is_some());
        assert!(!sweep.busy("m1", 0.0));
    }

    #[test]
    fn a_health_reopened_slot_waits_for_its_old_stream_before_reattaching() {
        let mut slot = running_slot("m1");
        let mut sweep = crate::thumbs::Sweep::<Stream>::new();
        // What a health reopen leaves: no stream, a wait, the old stream in the sweep.
        let old = slot.stream.take().unwrap();
        slot.reopen_at = Some(500.0);
        sweep.close_for_wall("m1".into(), old, 0.0);
        assert!(!may_reattach(&slot, &mut sweep, "m1", 499.0), "before its own wait");
        assert!(!may_reattach(&slot, &mut sweep, "m1", 600.0), "old thread not yet reaped");
        reap_until_free(&mut sweep, "m1", 700.0, 1200.0);
        assert!(!may_reattach(&slot, &mut sweep, "m1", 1199.0), "inside the release gap");
        assert!(may_reattach(&slot, &mut sweep, "m1", 1200.0));
    }

    #[test]
    fn short_ids_are_eight_hex_for_cameras_and_readable_for_mocks() {
        let a = short_id("camera-\\\\?\\pci#ven_12ab&dev_0710&subsys_000e1cfa&rev_00#4&381bec2&0&0019");
        let b = short_id("camera-\\\\?\\pci#ven_12ab&dev_0710&subsys_000e1cfa&rev_00#4&64a0be6&0&0019");
        assert_eq!(a.len(), 8);
        assert_ne!(a, b, "the wall's two cards must not share an id in the log");
        assert_eq!(short_id("mock-input-2"), "mock-input-2");
    }

    #[test]
    fn side_borders_inset_the_content_and_never_cross() {
        let wall = Rect::from_min_size(pos2(0.0, 0.0), vec2(6000.0, 1200.0));
        let inner = wall_rect(wall, 100.0);
        assert_eq!((inner.left(), inner.right()), (100.0, 5900.0));
        assert_eq!(wall_rect(wall, 9999.0).width(), 0.0);
    }

    #[test]
    fn dual_halves_split_what_the_gap_leaves() {
        let wall = Rect::from_min_size(pos2(0.0, 0.0), vec2(6000.0, 1200.0));
        let (l, d, r) = dual_rects(wall, 60.0);
        assert_eq!((l.width(), d.width(), r.width()), (2970.0, 60.0, 2970.0));
        assert_eq!((l.right(), r.left()), (d.left(), d.right()));
        assert_eq!(dual_rects(wall, 9000.0).1.width(), 6000.0);
    }

    #[test]
    fn logo_fits_the_divider_column() {
        let d = Rect::from_min_size(pos2(2970.0, 0.0), vec2(60.0, 1200.0));
        let r = logo_rect(d, vec2(1014.0, 275.0), None);
        assert!((r.width() - 54.0).abs() < 0.01, "90% of the column: {r:?}");
        assert_eq!(r.center(), d.center());
        // A set width may exceed the gap, but never 80% of the height.
        assert!((logo_rect(d, vec2(1014.0, 275.0), Some(400.0)).width() - 400.0).abs() < 0.01);
        let tall = logo_rect(d, vec2(100.0, 100.0), Some(5000.0));
        assert!((tall.height() - 960.0).abs() < 0.01);
    }

    #[test]
    fn cursor_hides_when_idle_but_never_over_open_panels() {
        assert!(!cursor_hidden(Duration::from_millis(2900), false));
        assert!(cursor_hidden(CURSOR_IDLE, false));
        assert!(!cursor_hidden(Duration::from_secs(60), true));
    }

    #[test]
    fn picker_plan_matches_the_electron_table() {
        let sides = |l, m| picker_plan(l, m).0.into_iter().map(|(_, s)| s).collect::<Vec<_>>();
        assert_eq!(sides(Layout::Dual, true), [Side::Left, Side::Right]);
        assert_eq!(sides(Layout::Dual, false), [Side::Both]);
        assert_eq!(sides(Layout::Single, true), [Side::Left]);
        assert_eq!(sides(Layout::Single, false), [Side::Both]);
        assert!(!picker_plan(Layout::Dual, true).1, "per-half pickers carry no key chips");
        assert!(picker_plan(Layout::Single, true).1);
    }

    #[test]
    fn down_clock_starts_on_the_transition_into_no_signal() {
        let t = Instant::now();
        assert_eq!(down_clock(None, true, t), Some(t));
        assert_eq!(down_clock(None, false, t), None);
    }

    #[test]
    fn down_clock_is_not_restarted_while_dark() {
        let t = Instant::now();
        let later = t + Duration::from_secs(30);
        assert_eq!(down_clock(Some(t), true, later), Some(t));
    }

    #[test]
    fn down_clock_clears_when_signal_returns() {
        let t = Instant::now();
        assert_eq!(down_clock(Some(t), false, t + Duration::from_secs(5)), None);
    }
}
