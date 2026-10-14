// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The OS master volume of the default output device: what the capsule's
//! Output slider shows and sets (ADR 0010).
//!
//! Electron's Output slider set the OS master volume (`systemVolume`) by
//! shelling out to AppleScript or to PowerShell compiling C# on every read.
//! Here it is a native call: `IAudioEndpointVolume` on Windows (`wasapi.rs`),
//! the default device's virtual main volume through CoreAudio on macOS
//! (`core_audio.rs`). Those two files are the only place Beam changes the OS
//! (ADR 0043); the rest of this module is pure and tested.
//!
//! - **The OS owns the value.** It is read once at startup and every
//!   [`READ_EVERY`] while the controls are open, so a change made outside
//!   Beam -- the Windows mixer, a keyboard volume key, a new default device
//!   -- shows up on the slider. Beam never applies a saved level at startup:
//!   the OS keeps its own across restarts, and re-applying ours would undo
//!   whatever was set outside Beam meanwhile.
//! - **The default device is looked up on every call**, so the slider follows
//!   a change of default output, as cpal's output does.
//! - **OS mute** shows as 0% with the level kept for the unmute button, as
//!   the Windows mixer shows it; moving the slider above 0 clears it.
//! - **Off the UI thread.** The calls run on one worker thread that coalesces
//!   a slider drag into the latest value, so a slow driver never stalls a
//!   frame, and on Windows COM is initialised on a thread Beam owns.
//! - **Test runs never touch the OS** (`--mock`, `--test-pattern`,
//!   `BEAM_SCREENSHOT`): they get [`Simulated`], an in-memory stand-in that
//!   Beam applies as its own gain, so the slider still audibly works on the
//!   mock tones.
//! - **No OS control** (no default output device, or one without a volume
//!   control, such as some HDMI outputs on macOS): the slider falls back to
//!   Beam's own gain for this run, starting at 100%.

#[cfg(target_os = "macos")]
mod core_audio;
#[cfg(windows)]
mod wasapi;

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::filelog::{log_info, log_warn};

/// How often the OS level is read while the controls are open.
pub const READ_EVERY: Duration = Duration::from_secs(1);
/// A set is logged once the slider has held still this long: one line per
/// drag, not sixty.
const LOG_SETTLE: Duration = Duration::from_millis(500);

/// The OS master volume of the default output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// 0..1, the scalar the OS mixer shows as 0-100.
    pub level: f32,
    pub muted: bool,
}

/// One way of reading and setting the master volume. The worker owns it.
pub trait Backend: Send {
    fn read(&mut self) -> Result<Reading, String>;
    /// Set the level, and clear the OS mute if `level` is above 0.
    fn set(&mut self, level: f32) -> Result<(), String>;
}

/// Test runs' OS: a level in memory, never the real one.
#[derive(Debug, Clone, Copy)]
pub struct Simulated(Reading);

impl Default for Simulated {
    fn default() -> Self {
        Self(Reading { level: 1.0, muted: false })
    }
}

impl Backend for Simulated {
    fn read(&mut self) -> Result<Reading, String> {
        Ok(self.0)
    }
    fn set(&mut self, level: f32) -> Result<(), String> {
        self.0.level = level.clamp(0.0, 1.0);
        if level > 0.0 {
            self.0.muted = false;
        }
        Ok(())
    }
}

/// The real OS master volume, where Beam has a binding for it.
fn system() -> Option<Box<dyn Backend>> {
    #[cfg(windows)]
    return Some(Box::new(wasapi::Endpoint::default()));
    #[cfg(target_os = "macos")]
    return Some(Box::new(core_audio::Endpoint));
    #[allow(unreachable_code)]
    None
}

/// Who applies the Output level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Not read yet: Beam's own gain, at the level the slider shows.
    Unknown,
    /// The OS does: Beam's own gain stays at unity.
    Os,
    /// No OS control: Beam applies the level itself.
    App,
}

/// The slider's side of the OS volume: what it shows, who applies it, and
/// which readings are stale. Pure; [`Master`] wires it to the worker.
#[derive(Debug, Clone, PartialEq)]
pub struct Slider {
    level: f32,
    muted: bool,
    control: Control,
    /// Sets sent to the worker; a reading taken before the latest was
    /// applied would pull the slider back mid-drag, and is dropped.
    sent: u64,
}

impl Default for Slider {
    fn default() -> Self {
        Self { level: 1.0, muted: false, control: Control::Unknown, sent: 0 }
    }
}

impl Slider {
    /// The level the slider shows: 0 while the OS is muted.
    pub fn shown(&self) -> f32 {
        if self.muted { 0.0 } else { self.level }
    }

    pub fn control(&self) -> Control {
        self.control
    }

    /// Beam's own Output gain: unity when the OS applies the level.
    pub fn app_gain(&self) -> f32 {
        match self.control {
            Control::Os => 1.0,
            Control::Unknown | Control::App => self.shown(),
        }
    }

    /// The operator moved the slider. Returns what to send to the OS, with
    /// its sequence number, unless Beam is known to apply the level itself.
    pub fn user_set(&mut self, level: f32) -> Option<(u64, f32)> {
        let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { 1.0 };
        self.level = level;
        if level > 0.0 {
            self.muted = false;
        }
        (self.control != Control::App).then(|| {
            self.sent += 1;
            (self.sent, level)
        })
    }

    /// A reading from the worker, taken after set `seq` was applied. Returns
    /// the level the unmute button should restore when the OS is muted.
    pub fn on_reading(&mut self, seq: u64, reading: &Result<Reading, String>) -> Option<f32> {
        if seq < self.sent {
            return None;
        }
        match reading {
            Ok(r) => {
                self.control = Control::Os;
                self.level = if r.level.is_finite() { r.level.clamp(0.0, 1.0) } else { 1.0 };
                self.muted = r.muted;
                (self.muted && self.level > 0.0).then_some(self.level)
            }
            Err(_) => {
                // From the OS's level to Beam's own gain: unity, not whatever
                // the device that went away was set to.
                if self.control != Control::App {
                    self.level = 1.0;
                    self.muted = false;
                }
                self.control = Control::App;
                None
            }
        }
    }
}

/// Whether to ask the OS for its level now: when the controls open, then
/// every [`READ_EVERY`] while they stay open.
pub fn read_due(was_watching: bool, watching: bool, now: Instant, next: Instant) -> bool {
    watching && (!was_watching || now >= next)
}

/// Electron's `systemVolume`: the OS level as a whole percentage.
pub fn as_percent(level: f32) -> u8 {
    (level.clamp(0.0, 1.0) * 100.0).round() as u8
}

enum Cmd {
    Set(u64, f32),
    Read,
}

/// What the worker last read, after which set.
struct Published {
    seq: u64,
    reading: Result<Reading, String>,
}

/// The Output slider's link to the OS master volume: a [`Slider`] on the UI
/// side, a worker thread holding the [`Backend`] on the other.
pub struct Master {
    slider: Slider,
    /// The backend is [`Simulated`]: Beam applies the level itself even
    /// though it reads like an OS.
    simulated: bool,
    tx: mpsc::Sender<Cmd>,
    latest: Arc<Mutex<Option<Published>>>,
    watching: bool,
    next_read: Instant,
}

impl Master {
    /// Start the worker, and read the level once. `test_run`: never touch
    /// the OS.
    pub fn start(test_run: bool) -> Self {
        let (backend, simulated): (Box<dyn Backend>, bool) = match (test_run, system()) {
            (false, Some(b)) => (b, false),
            _ => (Box::new(Simulated::default()), true),
        };
        if simulated {
            log_info!("[Audio] Output volume is simulated (test run): the OS volume is left alone");
        }
        let (tx, rx) = mpsc::channel();
        let latest = Arc::new(Mutex::new(None));
        let shared = latest.clone();
        let spawned = std::thread::Builder::new()
            .name("os-volume".into())
            .spawn(move || run(backend, &rx, &shared));
        if let Err(e) = spawned {
            log_warn!("[Audio] OS volume thread did not start: {e}");
        }
        let _ = tx.send(Cmd::Read);
        Self { slider: Slider::default(), simulated, tx, latest, watching: false, next_read: Instant::now() }
    }

    pub fn shown(&self) -> f32 {
        self.slider.shown()
    }

    pub fn control(&self) -> Control {
        if self.simulated { Control::App } else { self.slider.control() }
    }

    /// Beam's own gain on top of the per-half volumes.
    pub fn app_gain(&self) -> f32 {
        if self.simulated { self.slider.shown() } else { self.slider.app_gain() }
    }

    /// The operator moved the slider. True if the OS was asked to change.
    pub fn set(&mut self, level: f32) -> bool {
        match self.slider.user_set(level) {
            Some((seq, level)) => {
                let _ = self.tx.send(Cmd::Set(seq, level));
                !self.simulated
            }
            None => false,
        }
    }

    /// Call from `App::logic`. `watching`: the slider is on screen. Returns
    /// the level the unmute button should restore when the OS is muted.
    pub fn tick(&mut self, now: Instant, watching: bool) -> Option<f32> {
        if read_due(self.watching, watching, now, self.next_read) {
            let _ = self.tx.send(Cmd::Read);
            self.next_read = now + READ_EVERY;
        }
        self.watching = watching;
        let published = self.latest.lock().ok()?.take()?;
        let before = self.slider.control();
        let unmute_to = self.slider.on_reading(published.seq, &published.reading);
        if self.slider.control() != before && !self.simulated {
            match &published.reading {
                Ok(r) => log_info!("[Audio] Output volume sets the OS master volume, now {}%{}",
                    as_percent(r.level), if r.muted { " (muted)" } else { "" }),
                Err(e) => log_warn!("[Audio] No OS master volume ({e}); Output volume is Beam's own gain"),
            }
        }
        unmute_to
    }
}

/// The worker: apply the latest set, read back, publish. A drag's sets are
/// coalesced into the last one.
fn run(mut backend: Box<dyn Backend>, rx: &mpsc::Receiver<Cmd>, latest: &Mutex<Option<Published>>) {
    let mut applied = 0;
    let mut unlogged: Option<f32> = None;
    let mut last_error = String::new();
    loop {
        let first = match rx.recv_timeout(LOG_SETTLE) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(level) = unlogged.take() {
                    log_info!("[Audio] OS master volume set to {}%", as_percent(level));
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut set = None;
        for cmd in std::iter::once(first).chain(rx.try_iter()) {
            if let Cmd::Set(seq, level) = cmd {
                set = Some((seq, level));
            }
        }
        if let Some((seq, level)) = set {
            match backend.set(level) {
                Ok(()) => unlogged = Some(level),
                Err(e) => warn_once(&mut last_error, &e),
            }
            applied = seq;
        }
        let reading = backend.read();
        match &reading {
            Ok(_) => last_error.clear(),
            Err(e) => warn_once(&mut last_error, e),
        }
        if let Ok(mut slot) = latest.lock() {
            *slot = Some(Published { seq: applied, reading });
        }
    }
}

/// An error the OS keeps returning is logged once, not every second.
fn warn_once(last: &mut String, e: &str) {
    if last != e {
        log_warn!("[Audio] OS master volume: {e}");
        e.clone_into(last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(level: f32, muted: bool) -> Result<Reading, String> {
        Ok(Reading { level, muted })
    }

    #[test]
    fn before_the_first_reading_the_set_is_sent_and_applied_here_too() {
        let mut s = Slider::default();
        assert_eq!((s.shown(), s.control(), s.app_gain()), (1.0, Control::Unknown, 1.0));
        assert_eq!(s.user_set(0.4), Some((1, 0.4)));
        assert_eq!(s.app_gain(), 0.4);
        s.on_reading(0, &ok(1.0, false));
        assert_eq!(s.shown(), 0.4, "the startup reading predates the set");
        s.on_reading(1, &ok(0.4, false));
        assert_eq!((s.control(), s.app_gain()), (Control::Os, 1.0));
    }

    #[test]
    fn an_os_reading_takes_over_the_slider_and_unity_gain() {
        let mut s = Slider::default();
        assert_eq!(s.on_reading(0, &ok(0.35, false)), None);
        assert_eq!((s.shown(), s.control(), s.app_gain()), (0.35, Control::Os, 1.0));
        assert_eq!(s.user_set(0.6), Some((1, 0.6)));
        assert_eq!(s.user_set(0.7), Some((2, 0.7)));
        assert_eq!(s.app_gain(), 1.0, "the OS applies it, so Beam must not attenuate twice");
    }

    #[test]
    fn a_reading_from_before_the_latest_set_is_dropped() {
        let mut s = Slider::default();
        s.on_reading(0, &ok(0.5, false));
        s.user_set(0.6);
        s.user_set(0.8);
        s.on_reading(1, &ok(0.6, false));
        assert_eq!(s.shown(), 0.8, "a stale reading must not pull the slider back mid-drag");
        s.on_reading(2, &ok(0.8, false));
        assert_eq!(s.shown(), 0.8);
    }

    #[test]
    fn a_change_outside_beam_shows_up() {
        let mut s = Slider::default();
        s.on_reading(0, &ok(0.5, false));
        s.user_set(0.6);
        s.on_reading(1, &ok(0.6, false));
        s.on_reading(1, &ok(0.2, false));
        assert_eq!(s.shown(), 0.2);
    }

    #[test]
    fn os_mute_shows_as_zero_and_unmute_restores_the_os_level() {
        let mut s = Slider::default();
        assert_eq!(s.on_reading(0, &ok(0.45, true)), Some(0.45));
        assert_eq!(s.shown(), 0.0);
        assert_eq!(s.user_set(0.45), Some((1, 0.45)));
        assert_eq!(s.shown(), 0.45, "setting a level above 0 clears the mute");
        assert_eq!(s.on_reading(0, &ok(0.0, true)), None, "stale");
        assert_eq!(s.on_reading(1, &ok(0.0, true)), None, "nothing to restore from 0");
    }

    #[test]
    fn losing_the_os_control_falls_back_to_unity_app_gain() {
        let mut s = Slider::default();
        s.on_reading(0, &ok(0.3, false));
        s.on_reading(0, &Err("no default output".into()));
        assert_eq!((s.shown(), s.control(), s.app_gain()), (1.0, Control::App, 1.0));
        assert_eq!(s.user_set(0.5), None);
        s.on_reading(0, &Err("no default output".into()));
        assert_eq!(s.app_gain(), 0.5, "a repeated error keeps the operator's level");
        s.on_reading(0, &ok(0.9, false));
        assert_eq!((s.shown(), s.app_gain()), (0.9, 1.0), "and the OS takes over again when it is back");
    }

    #[test]
    fn levels_are_clamped() {
        let mut s = Slider::default();
        s.on_reading(0, &ok(1.5, false));
        assert_eq!(s.shown(), 1.0);
        assert_eq!(s.user_set(-1.0), Some((1, 0.0)));
        assert_eq!(s.user_set(f32::NAN), Some((2, 1.0)));
    }

    #[test]
    fn reads_when_the_controls_open_then_every_second() {
        let t = Instant::now();
        assert!(!read_due(false, false, t, t));
        assert!(read_due(false, true, t, t + READ_EVERY), "at once on opening");
        assert!(!read_due(true, true, t, t + READ_EVERY));
        assert!(read_due(true, true, t + READ_EVERY, t + READ_EVERY));
        assert!(!read_due(true, false, t + READ_EVERY, t), "never while closed");
    }

    #[test]
    fn percent_is_electrons_whole_number() {
        assert_eq!(as_percent(0.354), 35);
        assert_eq!(as_percent(1.2), 100);
        assert_eq!(as_percent(-0.1), 0);
    }

    #[test]
    fn simulated_set_unmutes_above_zero_only() {
        let mut b = Simulated(Reading { level: 0.5, muted: true });
        b.set(0.0).unwrap();
        assert_eq!(b.read(), ok(0.0, true));
        b.set(0.3).unwrap();
        assert_eq!(b.read(), ok(0.3, false));
    }

    /// The real binding on this machine: reads the level, sets it to what it
    /// already is. `cargo test -- --ignored os_volume`.
    #[test]
    #[ignore = "touches the OS volume"]
    fn the_system_binding_reads_and_sets_back() {
        let mut b = system().expect("a binding on this OS");
        let before = b.read().expect("the default output's volume");
        b.set(before.level).unwrap();
        let after = b.read().unwrap();
        assert!((after.level - before.level).abs() < 0.01, "{before:?} -> {after:?}");
        eprintln!("OS master volume: {before:?}");
    }

    #[test]
    fn a_test_run_never_reaches_the_os() {
        let mut m = Master::start(true);
        assert!(m.simulated);
        assert!(!m.set(0.25), "a test run's set is never an OS change");
        assert_eq!(m.app_gain(), 0.25, "and Beam applies it to the mix instead");
        // The worker answers; the reading is the simulated one.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && m.slider.control() != Control::Os {
            m.tick(Instant::now(), false);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(m.control(), Control::App);
        assert_eq!((m.shown(), m.app_gain()), (0.25, 0.25));
    }
}
