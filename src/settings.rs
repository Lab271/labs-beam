// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! `settings.json`, in the Electron app's format.
//!
//! Same keys and the same file layout as Electron's, so it can be read, edited
//! and copied around the same way on the wall. Lives in its own folder,
//! `<config>/Beam/`, next to Electron's `<config>/input-viewer/`, so the two
//! apps never write the same file.
//!
//! On first launch the Electron file is imported. What carries over is the
//! layout -- centerGap, borderWidth, layoutMode, multiView -- the halves'
//! volumes, the remote keyboard and Art-Net keys, and every key this app does
//! not use, kept verbatim in `extra` and written back unchanged. Input names do **not** carry over:
//! Electron keys `inputs` by Chromium's deviceId, a salted hash nothing outside
//! Chromium can reproduce, and stores no label to match on instead. Those
//! entries are kept but stay inert.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use crate::crop::{built_in_boxes, CropMode, SavedBox};
use crate::filelog::{log_error, log_info, log_warn};

/// Electron's `debouncedSaveSettings` delay: a slider drag writes once, after
/// it stops.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);

pub const APP_DIR: &str = "Beam";
/// Electron's `userData` folder name. Not the product name "Input Viewer":
/// with no top-level `productName` in package.json, Electron uses `name`.
/// Checked on the wall 2026-10-12: `%APPDATA%\input-viewer\`.
pub const ELECTRON_APP_DIR: &str = "input-viewer";

/// The ranges of Electron's sliders.
pub const CENTER_GAP_RANGE: std::ops::RangeInclusive<f32> = 20.0..=200.0;
pub const BORDER_WIDTH_RANGE: std::ops::RangeInclusive<f32> = 0.0..=200.0;
/// Volumes, as fractions; the sliders show them as 0-100%.
pub const VOLUME_RANGE: std::ops::RangeInclusive<f32> = 0.0..=1.0;
/// The logo's width when it is not fitted to the gap.
pub const LOGO_WIDTH_RANGE: std::ops::RangeInclusive<f32> = 20.0..=1200.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Dual,
    Single,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InputSettings {
    /// Operator's name for the input; None shows the device's own label.
    pub name: Option<String>,
    pub enabled: bool,
    /// Which audio input plays with this video device, as a case-insensitive
    /// part of its name, or `none`. Unset: paired by name (ADR 0009). The
    /// escape hatch if the wall's two identical cards pair the wrong way
    /// round. Electron ignores the key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_device: Option<String>,
    /// How this input's black bars are cropped (ADR 0015): `"off"`,
    /// `"saved"` or `"automatic"`. `beamCropMode`, because Electron has no
    /// such key and a future one must not collide. Kept as JSON: anything else
    /// reads as Saved and is written back as found (ADR 0041). Never written
    /// until the operator picks a mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beam_crop_mode: Option<Value>,
    /// Offer this input as two, 5:1 and 16:10, each with a fixed crop
    /// (`view.rs`). Beam-only; never written until switched on.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub beam_fixed_views: Option<bool>,
    /// The boxes saved for this input, `[{name, top, right, bottom, left}]`
    /// in percent of the frame. Kept as JSON so an entry Beam cannot read is
    /// written back in place, never dropped or reordered. Never written until
    /// a box is saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beam_crop_boxes: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self { name: None, enabled: true, audio_device: None, beam_crop_mode: None, beam_fixed_views: None, beam_crop_boxes: None, extra: Map::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Electron also allows null ("detect from the screen"); read as dual.
    pub layout_mode: Option<Layout>,
    pub multi_view: bool,
    pub center_gap: f32,
    /// Crop the capture card's black bars (ADR 0015). On by default, as in
    /// Electron; `false` in settings.json turns it off.
    pub crop_letterbox: bool,
    /// The "set your laptop to 3840 x 768" tip (ADR 0016), Electron's key.
    /// Off by default, as in Electron: a resolution change once cost the
    /// wall its picture.
    #[serde(deserialize_with = "lenient")]
    pub aspect_hint: bool,
    /// Switches and layout changes are instant (ADR 0037). Electron read
    /// the OS `prefers-reduced-motion`; egui has no such query, so it is a
    /// setting. Electron ignores the key.
    pub reduced_motion: bool,
    /// The centre logo's width in px. None: fitted to the centre gap, as in
    /// Electron. Set, it may be wider than the gap and is drawn over the
    /// pictures. Electron ignores the key.
    pub logo_width: Option<f32>,
    /// Screensavers left out of the rotation, by display name. A list of the
    /// *disabled* ones, so a saver added later is on by default. Electron has
    /// no such setting and ignores the key.
    pub disabled_screensavers: Vec<String>,
    /// Electron's no-signal references, kept in its shape (`reference.rs`),
    /// so captures made by either app work in the other.
    pub no_signal_references: Option<serde_json::Value>,
    /// The remote keyboard (ADR 0040), under Electron's keys. The API key
    /// is plain text, as it is in Electron and in the firmware.
    pub remote_keyboard_enabled: bool,
    pub remote_keyboard_host: String,
    pub remote_keyboard_api_key: String,
    /// The Weather saver's poller (ADR 0027), under Electron's keys. Off by
    /// default: the only feature that sends anything -- the wall's rounded
    /// location -- to a third party. A null coordinate means "not set".
    pub weather_enabled: bool,
    pub weather_latitude: Option<f64>,
    pub weather_longitude: Option<f64>,
    /// Art-Net lighting (ADR 0030), under Electron's keys and main/index.js's
    /// defaults: off, and no URL -- the URL is the entire capability. Read
    /// leniently: these keys lived untyped in `extra` until the port, and a
    /// hand-edited value of the wrong type must not get the whole file
    /// moved aside as corrupt.
    #[serde(deserialize_with = "lenient")]
    pub artnet_enabled: bool,
    #[serde(deserialize_with = "lenient")]
    pub artnet_url: String,
    /// `all` | `spatial` | `group:<name>` | `strip:<name>` | `effect:<name>`.
    #[serde(deserialize_with = "lenient_target")]
    pub artnet_target: String,
    /// Posted on release when there is no snapshot; empty keeps the last colour.
    #[serde(deserialize_with = "lenient")]
    pub artnet_release_scene: String,
    #[serde(deserialize_with = "lenient_max_brightness")]
    pub artnet_max_brightness: f64,
    #[serde(deserialize_with = "lenient_spot_depth")]
    pub artnet_spot_depth: f64,
    /// `{ "<Saver Display Name>": "reactive"|"off"|"spatial"|"scene:x"|"effect:x" }`.
    #[serde(deserialize_with = "lenient")]
    pub artnet_scene_by_saver: Map<String, Value>,
    /// Developer mode (#39, ADR 0041): features still being proven on the
    /// wall -- see `developer::GATED` -- are hidden and inert without it.
    /// `beamDeveloperMode`, not Electron's proposed `developerMode`: Beam
    /// imports Electron's file, and a future Electron `developerMode: false`
    /// would otherwise block the migration below and silently switch the
    /// wall's Art-Net off. `None` means "never decided", which is what lets
    /// `migrate_developer_mode` tell an old file from a deliberate Off.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub beam_developer_mode: Option<bool>,
    pub border_width: f32,
    /// Each half's volume, 0..1 (ADR 0010). It belongs to the half, not the
    /// input, "so it stays put when you switch inputs". Electron's keys and
    /// its renderer's defaults (main sets none, E7).
    pub left_volume: f32,
    pub right_volume: f32,
    /// The OS master volume Beam last set from the Output slider, 0-100, as
    /// Electron's `systemVolume`: a record, never applied at startup -- the
    /// OS keeps its own level, and it is read from there (`os_volume.rs`).
    /// Kept as JSON: Beam only ever writes a whole percentage, and anything
    /// else found in the file is written back as it was (ADR 0041).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_volume: Option<Value>,
    /// The overlay UI's size (ADR 0054): `"auto"` or a number, 0.5-3.
    /// `beamUiScale`, not a bare `uiScale`, for the reason `beamDeveloperMode`
    /// is: Electron has no such key and a future one must not collide. Kept as
    /// JSON: anything else reads as auto and is written back as found
    /// (ADR 0041). Never written until the user picks a size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beam_ui_scale: Option<Value>,
    pub left_device_id: Option<String>,
    pub right_device_id: Option<String>,
    /// The view each half shows its input in, `"5:1"` or `"16:10"`, when that
    /// input has fixed views (`view.rs`). Beam-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beam_left_view: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beam_right_view: Option<String>,
    /// The input both halves start on. None: the first enabled one.
    pub default_input_id: Option<String>,
    pub inputs: BTreeMap<String, InputSettings>,
    /// Everything this app does not use, preserved for the round trip.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            layout_mode: Some(Layout::Dual),
            multi_view: true,
            center_gap: 60.0,
            crop_letterbox: true,
            aspect_hint: false,
            reduced_motion: false,
            logo_width: None,
            disabled_screensavers: Vec::new(),
            no_signal_references: None,
            remote_keyboard_enabled: false,
            remote_keyboard_host: String::new(),
            remote_keyboard_api_key: String::new(),
            weather_enabled: false,
            weather_latitude: Some(52.37),
            weather_longitude: Some(4.89),
            artnet_enabled: false,
            artnet_url: String::new(),
            artnet_target: "all".into(),
            artnet_release_scene: String::new(),
            artnet_max_brightness: crate::artnet::DEFAULT_MAX_BRIGHTNESS,
            artnet_spot_depth: crate::artnet::DEFAULT_SPOT_DEPTH,
            artnet_scene_by_saver: Map::new(),
            beam_developer_mode: None,
            border_width: 0.0,
            left_volume: 1.0,
            right_volume: 1.0,
            system_volume: None,
            beam_ui_scale: None,
            left_device_id: None,
            beam_left_view: None,
            beam_right_view: None,
            right_device_id: None,
            default_input_id: None,
            inputs: BTreeMap::new(),
            extra: Map::new(),
        }
    }
}

impl Settings {
    pub fn ui_scale(&self) -> crate::ui_scale::UiScale {
        crate::ui_scale::from_setting(self.beam_ui_scale.as_ref())
    }

    pub fn layout(&self) -> Layout {
        self.layout_mode.unwrap_or_default()
    }

    /// The input's entry, created with defaults on first touch, as Electron's
    /// `state.settings.inputs[deviceId] ??= { enabled: true }`.
    pub fn input_mut(&mut self, id: &str) -> &mut InputSettings {
        self.inputs.entry(id.to_owned()).or_default()
    }

    /// Is this input offered as 5:1 and 16:10 (`view.rs`)?
    pub fn fixed_views(&self, id: &str) -> bool {
        self.inputs.get(id).and_then(|i| i.beam_fixed_views).unwrap_or(false)
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        self.inputs.get(id).is_none_or(|i| i.enabled)
    }

    /// The operator's name if set and not blank.
    pub fn name_of(&self, id: &str) -> Option<&str> {
        self.inputs.get(id)?.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
    }

    /// The input's cropping mode. `cropLetterbox: false` is Off for every
    /// input; otherwise `beamCropMode`, and an unset or unknown value is Saved.
    pub fn crop_mode(&self, id: &str) -> CropMode {
        if !self.crop_letterbox {
            return CropMode::Off;
        }
        let key = self.inputs.get(id).and_then(|i| i.beam_crop_mode.as_ref()).and_then(Value::as_str);
        CropMode::ALL.into_iter().find(|m| Some(m.key()) == key).unwrap_or_default()
    }

    /// Choosing the default does not write a key nobody had set.
    pub fn set_crop_mode(&mut self, id: &str, mode: CropMode) {
        if mode == CropMode::Saved && self.inputs.get(id).is_none_or(|i| i.beam_crop_mode.is_none()) {
            return;
        }
        self.input_mut(id).beam_crop_mode = Some(Value::String(mode.key().to_owned()));
    }

    /// The built-in boxes, then the input's saved ones that Beam can read.
    pub fn crop_boxes(&self, id: &str) -> Vec<SavedBox> {
        let saved = self.inputs.get(id).and_then(|i| i.beam_crop_boxes.as_ref()).and_then(Value::as_array);
        let readable = saved.into_iter().flatten().filter_map(|v| serde_json::from_value::<SavedBox>(v.clone()).ok());
        built_in_boxes().into_iter().chain(readable).collect()
    }

    pub fn add_crop_box(&mut self, id: &str, b: SavedBox) {
        let Ok(v) = serde_json::to_value(b) else { return };
        let entry = &mut self.input_mut(id).beam_crop_boxes;
        match entry {
            Some(Value::Array(a)) => a.push(v),
            _ => *entry = Some(Value::Array(vec![v])),
        }
    }

    /// Delete the `index`th saved box among those Beam can read (so the list
    /// the Settings pane shows). Entries it cannot read stay where they are.
    pub fn remove_crop_box(&mut self, id: &str, index: usize) {
        let Some(Value::Array(a)) = self.inputs.get_mut(id).and_then(|i| i.beam_crop_boxes.as_mut()) else { return };
        let at = a.iter().enumerate().filter(|(_, v)| serde_json::from_value::<SavedBox>((*v).clone()).is_ok()).nth(index).map(|(i, _)| i);
        if let Some(at) = at {
            a.remove(at);
        }
    }

    pub fn saver_enabled(&self, name: &str) -> bool {
        !self.disabled_screensavers.iter().any(|n| n == name)
    }

    pub fn set_saver_enabled(&mut self, name: &str, on: bool) {
        self.disabled_screensavers.retain(|n| n != name);
        if !on {
            self.disabled_screensavers.push(name.to_owned());
        }
    }

    /// Pull out-of-range values from a hand-edited file back into the sliders'
    /// range rather than rendering a 5000px gap.
    pub fn sanitise(&mut self) {
        let clamp = |v: f32, r: &std::ops::RangeInclusive<f32>, d: f32| {
            if v.is_finite() { v.clamp(*r.start(), *r.end()) } else { d }
        };
        self.center_gap = clamp(self.center_gap, &CENTER_GAP_RANGE, 60.0);
        self.border_width = clamp(self.border_width, &BORDER_WIDTH_RANGE, 0.0);
        for v in [&mut self.left_volume, &mut self.right_volume] {
            *v = clamp(*v, &VOLUME_RANGE, 1.0);
        }
        self.artnet_max_brightness = unit(self.artnet_max_brightness, crate::artnet::DEFAULT_MAX_BRIGHTNESS);
        self.artnet_spot_depth = unit(self.artnet_spot_depth, crate::artnet::DEFAULT_SPOT_DEPTH);
        self.logo_width = self.logo_width.filter(|w| w.is_finite()).map(|w| w.clamp(*LOGO_WIDTH_RANGE.start(), *LOGO_WIDTH_RANGE.end()));
    }
}

impl Settings {
    /// Whether the developer toggle is on in the file; `--developer` is
    /// added on top of this by the app.
    pub fn developer_mode(&self) -> bool {
        self.beam_developer_mode.unwrap_or(false)
    }

    /// The one-off for #39. Art-Net was configured before it was gated, and
    /// the wall has it enabled: a file that never decided keeps whatever
    /// Art-Net was doing, so the update does not switch the lights off.
    /// An explicit choice is never touched. True if the file changed.
    pub fn migrate_developer_mode(&mut self) -> bool {
        if self.beam_developer_mode.is_some() {
            return false;
        }
        self.beam_developer_mode = Some(self.artnet_enabled);
        true
    }
}

/// A fraction for a 0-100% slider; anything else is the default.
fn unit(v: f64, default: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { default }
}

/// The value if it has the right type, else the type's default.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).unwrap_or_default())
}

fn lenient_or<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D, default: T) -> Result<T, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).unwrap_or(default))
}

fn lenient_target<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    lenient_or(d, "all".to_owned())
}

fn lenient_max_brightness<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    lenient_or(d, crate::artnet::DEFAULT_MAX_BRIGHTNESS)
}

fn lenient_spot_depth<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    lenient_or(d, crate::artnet::DEFAULT_SPOT_DEPTH)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Origin {
    Own,
    ImportedFromElectron(PathBuf),
    Defaults,
    /// The file did not parse. It was moved aside, not overwritten.
    Recovered { backup: PathBuf, error: String },
    /// The file exists but could not be read, even after retrying. Nothing is
    /// written this session.
    Unreadable { error: String },
}

/// Tries at reading the settings file before giving up on it (#58): a sync
/// client, antivirus scan or an editor can hold it for a moment.
const READ_TRIES: u32 = 3;
const READ_RETRY_PAUSE: Duration = Duration::from_millis(200);

pub struct Store {
    path: Option<PathBuf>,
    /// Set instead of `path` when the file could not be read: the session
    /// writes nothing, and the dialog says why.
    unreadable: Option<(PathBuf, String)>,
    dirty_since: Option<Instant>,
}

pub fn default_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join(APP_DIR).join("settings.json"))
}

pub fn electron_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join(ELECTRON_APP_DIR).join("settings.json"))
}

pub fn parse(text: &str) -> Result<Settings, serde_json::Error> {
    // A byte-order mark, as PowerShell's `Set-Content -Encoding UTF8` writes
    // one: serde_json reads it as junk, and the file was set aside as corrupt
    // and the wall started on defaults (2026-12-04).
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut s: Settings = serde_json::from_str(text)?;
    s.sanitise();
    Ok(s)
}

/// Read `path`, trying up to `READ_TRIES` times. NotFound and InvalidData are
/// answers, not glitches, and return at once.
fn read_with_retry(
    path: &Path,
    read: &mut dyn FnMut(&Path) -> std::io::Result<String>,
    pause: &mut dyn FnMut(Duration),
) -> std::io::Result<String> {
    let mut tries = 0;
    loop {
        tries += 1;
        match read(path) {
            Ok(text) => return Ok(text),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData) => return Err(e),
            Err(e) => {
                log_warn!("[Settings] cannot read {} (try {tries} of {READ_TRIES}): {e}", path.display());
                if tries >= READ_TRIES {
                    return Err(e);
                }
                pause(READ_RETRY_PAUSE);
            }
        }
    }
}

/// Load from `path`, else import from `electron`, else defaults. Only the
/// tests call this now; `Store` goes through `load_with`.
#[cfg(test)]
pub fn load_from(path: &Path, electron: Option<&Path>) -> (Settings, Origin) {
    load_with(path, electron, &mut |p| std::fs::read_to_string(p), &mut std::thread::sleep)
}

/// Move a file that cannot be used aside, so it is never overwritten.
/// If the move fails there is no copy to keep, so the file must not be
/// overwritten either: the session is Unreadable instead.
fn recover(path: &Path, error: String, rename: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>) -> (Settings, Origin) {
    let backup = path.with_extension(format!(
        "json.corrupt-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    ));
    match rename(path, &backup) {
        Ok(()) => (Settings::default(), Origin::Recovered { backup, error }),
        Err(e) => (Settings::default(), Origin::Unreadable { error: format!("{error}; and it could not be moved aside: {e}") }),
    }
}

/// `load_from` with the read and the pause between tries given, so the retry
/// can be tested without a real locked file or a real sleep.
pub(crate) fn load_with(
    path: &Path,
    electron: Option<&Path>,
    read: &mut dyn FnMut(&Path) -> std::io::Result<String>,
    pause: &mut dyn FnMut(Duration),
) -> (Settings, Origin) {
    load_with_rename(path, electron, read, pause, &mut |a, b| std::fs::rename(a, b))
}

/// `load_with` with the move-aside given too, so its failure can be tested.
pub(crate) fn load_with_rename(
    path: &Path,
    electron: Option<&Path>,
    read: &mut dyn FnMut(&Path) -> std::io::Result<String>,
    pause: &mut dyn FnMut(Duration),
    rename: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
) -> (Settings, Origin) {
    match read_with_retry(path, read, pause) {
        Ok(text) => match parse(&text) {
            Ok(s) => return (s, Origin::Own),
            Err(e) => return recover(path, e.to_string(), rename),
        },
        // Not valid UTF-8: as corrupt as a file that does not parse.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return recover(path, e.to_string(), rename),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            // The file is there but unreadable. Importing Electron's now, and
            // writing it over this one, would destroy the wall's settings (#58).
            return (Settings::default(), Origin::Unreadable { error: e.to_string() });
        }
        Err(_) => {}
    }
    if let Some(electron) = electron
        && let Ok(text) = std::fs::read_to_string(electron)
        && let Ok(s) = parse(&text)
    {
        return (s, Origin::ImportedFromElectron(electron.to_owned()));
    }
    (Settings::default(), Origin::Defaults)
}

impl Store {
    /// `enabled: false` (mock mode) loads nothing and never writes: one mock run
    /// must not persist `mock-input-N` as the wall's real selection.
    pub fn open(enabled: bool) -> (Settings, Self) {
        if !enabled {
            return Self::open_at(None, None);
        }
        Self::open_at(default_path(), electron_path().as_deref())
    }

    /// `open` with the paths given, so the update path can be tested against
    /// real files. `None` loads nothing and never writes -- and never
    /// migrates: a test run has no file to migrate.
    pub(crate) fn open_at(path: Option<PathBuf>, electron: Option<&Path>) -> (Settings, Self) {
        Self::open_with(path, electron, &mut |p| std::fs::read_to_string(p), &mut std::thread::sleep)
    }

    /// `open_at` with the read and the pause given (see `load_with`).
    pub(crate) fn open_with(
        path: Option<PathBuf>,
        electron: Option<&Path>,
        read: &mut dyn FnMut(&Path) -> std::io::Result<String>,
        pause: &mut dyn FnMut(Duration),
    ) -> (Settings, Self) {
        let Some(p) = &path else {
            return (Settings::default(), Self { path: None, unreadable: None, dirty_since: None });
        };
        let (mut settings, origin) = load_with(p, electron, read, pause);
        match &origin {
            Origin::Own => log_info!("[Settings] loaded {}", p.display()),
            Origin::ImportedFromElectron(from) => log_info!("[Settings] imported layout from {}", from.display()),
            Origin::Defaults => log_info!("[Settings] none found, using defaults"),
            Origin::Recovered { backup, error } => {
                log_warn!("[Settings] {} did not parse ({error}); moved to {}", p.display(), backup.display())
            }
            Origin::Unreadable { error } => log_error!(
                "[Settings] could not read {} after {READ_TRIES} tries ({error}); running on DEFAULTS and NOT saving \
                 anything this session, so the file is left as it is. Restart Beam once the file is readable.",
                p.display()
            ),
        }
        // Only a file that carried real Art-Net settings can be migrated.
        // Defaults and a recovered (corrupt) file leave it undecided: writing
        // an explicit Off there would destroy the "absent" signal.
        let migrated = matches!(origin, Origin::Own | Origin::ImportedFromElectron(_)) && settings.migrate_developer_mode();
        if migrated {
            log_info!(
                "[Settings] developer mode recorded as {}: Art-Net was {} before it was gated behind it (#39)",
                if settings.developer_mode() { "on" } else { "off" },
                if settings.artnet_enabled { "enabled" } else { "not enabled" },
            );
        }
        // An unreadable file gets no path, so every write returns early.
        let mut store = match &origin {
            Origin::Unreadable { error } => Self { path: None, unreadable: path.map(|p| (p, error.clone())), dirty_since: None },
            _ => Self { path, unreadable: None, dirty_since: None },
        };
        // An import, or a migration, is written straight away, so it happens
        // exactly once.
        if !matches!(origin, Origin::Own) || migrated {
            store.write(&settings);
        }
        (settings, store)
    }

    /// Where settings are written; None in mock and review runs.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The file that could not be read, and why; this session saves nothing.
    pub fn read_error(&self) -> Option<(&Path, &str)> {
        self.unreadable.as_ref().map(|(p, e)| (p.as_path(), e.as_str()))
    }

    /// Mock and review runs: no file at all. Not an unreadable one, which also
    /// has no path but must not be treated as a place to test freely.
    pub fn is_test_run(&self) -> bool {
        self.path.is_none() && self.unreadable.is_none()
    }

    pub fn mark_dirty(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    /// Write if a change has settled. Call every frame.
    pub fn tick(&mut self, settings: &Settings) {
        if self.dirty_since.is_some_and(|t| t.elapsed() >= SAVE_DEBOUNCE) {
            self.write(settings);
        }
    }

    pub fn flush(&mut self, settings: &Settings) {
        if self.dirty_since.is_some() {
            self.write(settings);
        }
    }

    fn write(&mut self, settings: &Settings) {
        self.dirty_since = None;
        let Some(path) = &self.path else { return };
        if let Err(e) = write_atomic(path, settings) {
            log_error!("[Settings] could not save {}: {e}", path.display());
        }
    }
}

/// Write to a temporary file and rename over the real one, so a crash or power
/// cut mid-write leaves the previous settings rather than half a file.
pub fn write_atomic(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(settings)? + "\n")?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trimmed real Electron settings.json.
    const ELECTRON: &str = r#"{
      "leftDeviceId": "4f1c0e9a",
      "rightDeviceId": "4f1c0e9a",
      "layoutMode": "single",
      "centerGap": 80,
      "borderWidth": 12,
      "defaultInputId": null,
      "leftVolume": 0.5,
      "systemVolume": 35,
      "inputs": { "4f1c0e9a": { "name": "Booth", "enabled": true } },
      "multiView": false,
      "artnetEnabled": true,
      "artnetUrl": "http://relay.local",
      "artnetSceneBySaver": { "plasma": "warm" }
    }"#;

    #[test]
    fn reads_the_electron_format() {
        let s = parse(ELECTRON).unwrap();
        assert_eq!(s.layout(), Layout::Single);
        assert_eq!((s.center_gap, s.border_width, s.multi_view), (80.0, 12.0, false));
        assert_eq!(s.name_of("4f1c0e9a"), Some("Booth"));
        // rightVolume is absent: Electron's renderer default, full.
        assert_eq!((s.left_volume, s.right_volume), (0.5, 1.0));
        assert_eq!(s.system_volume, Some(serde_json::json!(35)));
    }

    #[test]
    fn volumes_are_pulled_into_range_and_audio_device_round_trips() {
        let mut s = parse(r#"{ "leftVolume": 7, "rightVolume": -1, "systemVolume": 35.5,
            "inputs": { "x": { "audioDevice": "2- game capture" } } }"#).unwrap();
        assert_eq!((s.left_volume, s.right_volume), (1.0, 0.0));
        assert_eq!(s.system_volume, Some(serde_json::json!(35.5)), "kept as found, ADR 0041");
        assert_eq!(s.inputs["x"].audio_device.as_deref(), Some("2- game capture"));
        s.input_mut("y");
        let back: Value = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back["inputs"]["x"]["audioDevice"], "2- game capture");
        assert!(back["inputs"]["y"].get("audioDevice").is_none(), "unset is not written");
    }

    #[test]
    fn a_system_volume_beam_does_not_use_is_written_back_verbatim() {
        for x in [serde_json::json!(35.5), serde_json::json!("loud"), serde_json::json!(-3), serde_json::json!(250), serde_json::json!({"x": 1})] {
            let s = parse(&serde_json::json!({ "systemVolume": x }).to_string()).unwrap();
            let back = serde_json::to_value(&s).unwrap();
            assert_eq!(back["systemVolume"], x);
        }
    }

    #[test]
    fn ui_scale_absent_is_auto_and_not_written() {
        let s = parse("{}").unwrap();
        assert_eq!(s.ui_scale(), crate::ui_scale::UiScale::Auto);
        assert!(serde_json::to_value(&s).unwrap().get("beamUiScale").is_none());
        assert!(serde_json::to_value(Settings::default()).unwrap().get("beamUiScale").is_none());
    }

    #[test]
    fn an_unknown_ui_scale_is_written_back_verbatim() {
        for x in [serde_json::json!("huge"), serde_json::json!(true), serde_json::json!(1.5), serde_json::json!("1.5"), serde_json::json!(9)] {
            let s = parse(&serde_json::json!({ "beamUiScale": x }).to_string()).unwrap();
            assert_eq!(serde_json::to_value(&s).unwrap()["beamUiScale"], x);
        }
        let s = parse(r#"{"beamUiScale": true}"#).unwrap();
        assert_eq!(s.ui_scale(), crate::ui_scale::UiScale::Auto);
    }

    #[test]
    fn crop_mode_defaults_to_saved_and_is_not_written() {
        let mut s = Settings::default();
        assert_eq!(s.crop_mode("x"), CropMode::Saved);
        s.set_crop_mode("x", CropMode::Saved);
        s.input_mut("y");
        let back = serde_json::to_value(&s).unwrap();
        assert!(back["inputs"]["y"].get("beamCropMode").is_none());
        assert!(back["inputs"]["y"].get("beamCropBoxes").is_none());
        assert!(back["inputs"].get("x").is_none(), "reading a mode creates no entry");
        s.set_crop_mode("y", CropMode::Automatic);
        assert_eq!(s.crop_mode("y"), CropMode::Automatic);
        assert_eq!(serde_json::to_value(&s).unwrap()["inputs"]["y"]["beamCropMode"], "automatic");
    }

    #[test]
    fn aspect_hint_is_off_unless_true() {
        assert!(!Settings::default().aspect_hint);
        assert!(parse(r#"{"aspectHint":true}"#).unwrap().aspect_hint);
        // Electron checks `=== true`; anything else is off, not a corrupt file.
        assert!(!parse(r#"{"aspectHint":"yes"}"#).unwrap().aspect_hint);
    }

    #[test]
    fn crop_letterbox_false_is_off_for_every_input() {
        let s = parse(r#"{"cropLetterbox":false,"inputs":{"x":{"beamCropMode":"automatic"}}}"#).unwrap();
        assert_eq!(s.crop_mode("x"), CropMode::Off);
        assert_eq!(s.crop_mode("elsewhere"), CropMode::Off);
    }

    #[test]
    fn crop_keys_round_trip_and_keep_what_they_do_not_understand() {
        let text = r#"{"inputs":{"x":{"beamCropMode":"sideways","beamCropBoxes":[{"name":"5:4","top":0,"right":14.8,"bottom":0,"left":14.8},42]}}}"#;
        let mut s = parse(text).unwrap();
        assert_eq!(s.crop_mode("x"), CropMode::Saved);
        assert_eq!(s.crop_boxes("x").len(), 3, "two built-ins and the one readable entry");
        let want: Value = serde_json::from_str(text).unwrap();
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["inputs"]["x"]["beamCropMode"], want["inputs"]["x"]["beamCropMode"]);
        assert_eq!(back["inputs"]["x"]["beamCropBoxes"], want["inputs"]["x"]["beamCropBoxes"]);

        // Deleting the readable one leaves the other entry where it was.
        s.remove_crop_box("x", 0);
        assert_eq!(s.crop_boxes("x").len(), 2);
        assert_eq!(serde_json::to_value(&s).unwrap()["inputs"]["x"]["beamCropBoxes"], serde_json::json!([42]));
    }

    #[test]
    fn deleting_counts_readable_boxes_not_raw_entries() {
        let mut s = parse(r#"{"inputs":{"x":{"beamCropBoxes":[42,{"name":"5:4","top":0,"right":14.8,"bottom":0,"left":14.8}]}}}"#).unwrap();
        s.remove_crop_box("x", 0);
        assert_eq!(serde_json::to_value(&s).unwrap()["inputs"]["x"]["beamCropBoxes"], serde_json::json!([42]));
        s.remove_crop_box("x", 0);
        assert_eq!(serde_json::to_value(&s).unwrap()["inputs"]["x"]["beamCropBoxes"], serde_json::json!([42]));
    }

    #[test]
    fn saving_a_box_appends_after_the_ones_there() {
        let mut s = parse(r#"{"inputs":{"x":{"beamCropBoxes":[42]}}}"#).unwrap();
        s.add_crop_box("x", SavedBox { name: "3:2".into(), top: 0.0, right: 8.0, bottom: 0.0, left: 8.0 });
        let boxes = s.crop_boxes("x");
        assert_eq!(boxes.len(), 3);
        assert_eq!(boxes[2].name, "3:2");
        assert_eq!(serde_json::to_value(&s).unwrap()["inputs"]["x"]["beamCropBoxes"][0], 42);
    }

    #[test]
    fn no_system_volume_is_not_written() {
        let back = serde_json::to_value(Settings::default()).unwrap();
        assert!(back.get("systemVolume").is_none());
    }

    #[test]
    fn keys_survive_a_round_trip() {
        let s = parse(ELECTRON).unwrap();
        assert!(s.artnet_enabled);
        assert_eq!(s.artnet_url, "http://relay.local");
        let back: Value = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back["artnetUrl"], "http://relay.local");
        assert_eq!(back["artnetSceneBySaver"]["plasma"], "warm");
        assert_eq!(back["leftVolume"], 0.5);
        assert_eq!(back["systemVolume"], 35, "the OS volume Electron kept is preserved, a whole percentage");
        assert_eq!(back["layoutMode"], "single");
        assert_eq!(back["centerGap"], 80.0);
    }

    #[test]
    fn null_layout_and_missing_keys_get_defaults() {
        let s = parse(r#"{ "layoutMode": null }"#).unwrap();
        assert_eq!(s.layout(), Layout::Dual);
        assert!(s.multi_view);
        assert_eq!(s.center_gap, 60.0);
        assert!(s.is_enabled("never-seen"));
    }

    /// Every artnet* key the Electron app's main/index.js defines, frozen
    /// at labs-input-viewer 3.4.1 when Beam moved to its own repo -- the
    /// Electron side of artnet-settings-ui.test.js's allowlist test. A key
    /// listed here and not typed in `Settings` would still round-trip through
    /// `extra` but do nothing; this makes that a failure.
    fn main_artnet_keys() -> Vec<String> {
        ["artnetEnabled", "artnetUrl", "artnetTarget", "artnetReleaseScene", "artnetMaxBrightness", "artnetSpotDepth", "artnetSceneBySaver"].map(str::to_owned).to_vec()
    }

    #[test]
    fn round_trips_every_artnet_setting_the_electron_main_process_defines() {
        let keys = main_artnet_keys();
        assert!(keys.len() >= 6, "{keys:?}");
        let sentinels = serde_json::json!({
            "artnetEnabled": true,
            "artnetUrl": "https://relay.example",
            "artnetTarget": "effect:spot",
            "artnetReleaseScene": "warm_wit",
            "artnetMaxBrightness": 0.42,
            "artnetSpotDepth": 0.27,
            "artnetSceneBySaver": { "matrixRain": "scene:lab_modus" },
        });
        let mut want: Vec<_> = sentinels.as_object().unwrap().keys().cloned().collect();
        let mut got = keys.clone();
        want.sort();
        got.sort();
        assert_eq!(want, got, "the sentinel list is stale");

        let s = parse(&sentinels.to_string()).unwrap();
        assert!(s.extra.keys().all(|k| !k.starts_with("artnet")), "an artnet key is untyped: {:?}", s.extra.keys());
        let back: Value = serde_json::to_value(&s).unwrap();
        for k in &keys {
            assert_eq!(back[k], sentinels[k], "{k} did not round-trip");
        }
    }

    #[test]
    fn artnet_defaults_are_the_main_processes() {
        let s = Settings::default();
        assert!(!s.artnet_enabled);
        assert_eq!((s.artnet_url.as_str(), s.artnet_target.as_str(), s.artnet_release_scene.as_str()), ("", "all", ""));
        assert_eq!((s.artnet_max_brightness, s.artnet_spot_depth), (0.8, 0.5));
        assert!(s.artnet_scene_by_saver.is_empty());
    }

    #[test]
    fn a_mistyped_artnet_key_falls_back_instead_of_losing_the_file() {
        let s = parse(r#"{ "centerGap": 90, "artnetSceneBySaver": null, "artnetMaxBrightness": "bright",
            "artnetSpotDepth": 7, "artnetTarget": 3, "artnetEnabled": "yes" }"#).unwrap();
        assert_eq!(s.center_gap, 90.0);
        assert!(s.artnet_scene_by_saver.is_empty());
        assert_eq!((s.artnet_max_brightness, s.artnet_spot_depth), (0.8, 1.0));
        assert_eq!(s.artnet_target, "all");
        assert!(!s.artnet_enabled);
    }

    #[test]
    fn weather_is_off_by_default_under_electrons_keys() {
        let s = parse("{}").unwrap();
        assert!(!s.weather_enabled);
        assert_eq!((s.weather_latitude, s.weather_longitude), (Some(52.37), Some(4.89)));
        let s = parse(r#"{ "weatherEnabled": true, "weatherLatitude": 51.92, "weatherLongitude": null }"#).unwrap();
        assert!(s.weather_enabled);
        assert_eq!((s.weather_latitude, s.weather_longitude), (Some(51.92), None));
        let back: Value = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back["weatherLatitude"], 51.92);
    }

    #[test]
    fn hand_edited_values_are_pulled_into_range() {
        let s = parse(r#"{ "centerGap": 5000, "borderWidth": -3 }"#).unwrap();
        assert_eq!((s.center_gap, s.border_width), (200.0, 0.0));
    }

    #[test]
    fn blank_names_fall_back_to_the_device_label() {
        let mut s = Settings::default();
        s.input_mut("a").name = Some("   ".into());
        assert_eq!(s.name_of("a"), None);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("iv-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn imports_electron_once_then_reads_its_own() {
        let dir = scratch("import");
        let (own, electron) = (dir.join("egui/settings.json"), dir.join("electron/settings.json"));
        std::fs::create_dir_all(electron.parent().unwrap()).unwrap();
        std::fs::write(&electron, ELECTRON).unwrap();

        let (s, origin) = load_from(&own, Some(&electron));
        assert!(matches!(origin, Origin::ImportedFromElectron(_)));
        write_atomic(&own, &s).unwrap();

        let (again, origin) = load_from(&own, Some(&electron));
        assert_eq!(origin, Origin::Own);
        assert_eq!(again, s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_not_overwritten() {
        let dir = scratch("corrupt");
        let own = dir.join("settings.json");
        std::fs::write(&own, "{ not json").unwrap();
        let (s, origin) = load_from(&own, None);
        assert_eq!(s, Settings::default());
        let Origin::Recovered { backup, .. } = origin else { panic!("{origin:?}") };
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "{ not json");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn developer_mode_is_off_by_default_and_round_trips() {
        let s = Settings::default();
        assert!(!s.developer_mode());
        assert_eq!(s.beam_developer_mode, None);
        // Undecided stays out of the file, so the migration can see it.
        assert!(serde_json::to_value(&s).unwrap().get("beamDeveloperMode").is_none());
        let on = Settings { beam_developer_mode: Some(true), ..Settings::default() };
        let back = parse(&serde_json::to_string(&on).unwrap()).unwrap();
        assert!(back.developer_mode());
        assert_eq!(serde_json::to_value(&back).unwrap()["beamDeveloperMode"], true);
        // A mistyped value is "undecided", not a corrupt file.
        let bad = parse(r#"{ "beamDeveloperMode": "yes", "centerGap": 90 }"#).unwrap();
        assert_eq!(bad.beam_developer_mode, None);
        assert_eq!(bad.center_gap, 90.0);
    }

    #[test]
    fn migration_keeps_art_net_on_where_it_was_enabled() {
        let mut s = parse(r#"{ "artnetEnabled": true, "artnetUrl": "http://relay.local" }"#).unwrap();
        assert!(s.migrate_developer_mode());
        assert_eq!(s.beam_developer_mode, Some(true));
        assert!(!s.migrate_developer_mode(), "second time is a no-op");
    }

    #[test]
    fn migration_records_off_where_art_net_was_off() {
        let mut s = parse(r#"{ "centerGap": 90 }"#).unwrap();
        assert!(s.migrate_developer_mode());
        assert_eq!(s.beam_developer_mode, Some(false));
    }

    #[test]
    fn migration_never_overrides_an_explicit_choice() {
        let mut off = parse(r#"{ "artnetEnabled": true, "beamDeveloperMode": false }"#).unwrap();
        assert!(!off.migrate_developer_mode());
        assert_eq!(off.beam_developer_mode, Some(false));
        let mut on = parse(r#"{ "artnetEnabled": false, "beamDeveloperMode": true }"#).unwrap();
        assert!(!on.migrate_developer_mode());
        assert_eq!(on.beam_developer_mode, Some(true));
    }

    /// The wall's update, end to end through real files: a settings.json
    /// written before the gate existed, Art-Net on.
    #[test]
    fn the_wall_keeps_art_net_across_the_update() {
        let dir = scratch("wall-update");
        let own = dir.join("settings.json");
        std::fs::write(&own, r#"{ "artnetEnabled": true, "artnetUrl": "http://relay.local" }"#).unwrap();

        let (s, _store) = Store::open_at(Some(own.clone()), None);
        assert!(s.developer_mode());
        assert!(s.artnet_enabled);
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
        assert_eq!(on_disk["beamDeveloperMode"], true, "the migration is written, once");
        assert_eq!(on_disk["artnetEnabled"], true);

        // The next start reads its own file: nothing to migrate.
        let (again, store) = Store::open_at(Some(own.clone()), None);
        assert!(again.developer_mode());
        assert_eq!(again, s);
        assert!(store.path().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_electron_import_brings_art_net_into_developer_mode() {
        let dir = scratch("electron-art-net");
        let (own, electron) = (dir.join("egui/settings.json"), dir.join("electron/settings.json"));
        std::fs::create_dir_all(electron.parent().unwrap()).unwrap();
        std::fs::write(&electron, ELECTRON).unwrap(); // artnetEnabled: true
        let (s, _store) = Store::open_at(Some(own.clone()), Some(&electron));
        assert!(s.developer_mode());
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
        assert_eq!(on_disk["beamDeveloperMode"], true);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn defaults_and_a_recovered_file_stay_undecided() {
        let dir = scratch("undecided");
        let own = dir.join("settings.json");
        let (s, _store) = Store::open_at(Some(own.clone()), None);
        assert_eq!(s.beam_developer_mode, None);
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
        assert!(on_disk.get("beamDeveloperMode").is_none());

        std::fs::write(&own, "{ not json").unwrap();
        let (s, _store) = Store::open_at(Some(own.clone()), None);
        assert_eq!(s.beam_developer_mode, None);
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&own).unwrap()).unwrap();
        assert!(on_disk.get("beamDeveloperMode").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_test_run_neither_migrates_nor_writes() {
        let (s, store) = Store::open_at(None, None);
        assert_eq!(s.beam_developer_mode, None);
        assert!(store.path().is_none());
    }

    fn denied(_: &Path) -> std::io::Result<String> {
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    }

    #[test]
    fn an_unreadable_file_is_never_overwritten() {
        let dir = scratch("unreadable");
        let own = dir.join("settings.json");
        let bytes = r#"{"centerGap": 90, "artnetEnabled": true}"#;
        std::fs::write(&own, bytes).unwrap();
        let mut pauses = vec![];
        let (s, mut store) = Store::open_with(Some(own.clone()), None, &mut denied, &mut |d| pauses.push(d));
        assert_eq!(s, Settings::default());
        assert!(store.path().is_none());
        assert!(store.read_error().is_some());
        assert!(!store.is_test_run());
        assert_eq!(pauses.len(), 2);
        assert_eq!(std::fs::read_to_string(&own).unwrap(), bytes);
        assert!(!own.with_extension("json.tmp").exists());
        store.mark_dirty();
        store.flush(&s);
        assert_eq!(std::fs::read_to_string(&own).unwrap(), bytes);
        assert!(!own.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_directory_at_the_settings_path_is_left_alone() {
        let dir = scratch("directory");
        let (own, electron) = (dir.join("egui/settings.json"), dir.join("electron/settings.json"));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("child"), "x").unwrap();
        std::fs::create_dir_all(electron.parent().unwrap()).unwrap();
        std::fs::write(&electron, ELECTRON).unwrap();

        let (s, store) = Store::open_with(Some(own.clone()), Some(&electron), &mut |p| std::fs::read_to_string(p), &mut |_| {});
        assert_ne!(s.center_gap, 80.0);
        assert_eq!(s, Settings::default());
        assert!(store.path().is_none());
        assert!(own.is_dir());
        assert!(own.join("child").exists());
        assert!(!own.with_extension("json.tmp").exists());

        let (_, origin) = load_with(&own, Some(&electron), &mut |p| std::fs::read_to_string(p), &mut |_| {});
        assert!(matches!(origin, Origin::Unreadable { .. }));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_transient_read_error_is_retried() {
        let dir = scratch("transient");
        let own = dir.join("settings.json");
        let text = r#"{"centerGap": 90}"#;
        std::fs::write(&own, text).unwrap();
        let mut failed = false;
        let mut pauses = vec![];
        let (s, store) = Store::open_with(
            Some(own.clone()),
            None,
            &mut |_| {
                if failed {
                    Ok(text.to_owned())
                } else {
                    failed = true;
                    Err(std::io::Error::other("sharing violation"))
                }
            },
            &mut |d| pauses.push(d),
        );
        assert_eq!(s.center_gap, 90.0);
        assert_eq!(pauses, [Duration::from_millis(200)]);
        assert!(store.path().is_some());
        assert!(store.read_error().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn not_found_imports_and_writes_without_retrying() {
        let dir = scratch("not-found-import");
        let (own, electron) = (dir.join("egui/settings.json"), dir.join("electron/settings.json"));
        std::fs::create_dir_all(electron.parent().unwrap()).unwrap();
        std::fs::write(&electron, ELECTRON).unwrap();
        let mut pauses = vec![];
        let (s, store) = Store::open_with(Some(own.clone()), Some(&electron), &mut |p| std::fs::read_to_string(p), &mut |d| pauses.push(d));
        assert_eq!(s.center_gap, 80.0);
        assert!(pauses.is_empty());
        assert!(store.path().is_some());
        assert!(own.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn not_found_without_electron_uses_defaults_and_writes() {
        let dir = scratch("not-found-defaults");
        let own = dir.join("settings.json");
        let mut pauses = vec![];
        let (s, store) = Store::open_with(Some(own.clone()), None, &mut |p| std::fs::read_to_string(p), &mut |d| pauses.push(d));
        assert_eq!(s, Settings::default());
        assert!(pauses.is_empty());
        assert!(store.path().is_some());
        assert!(own.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_utf8_is_moved_aside() {
        let dir = scratch("invalid-utf8");
        let own = dir.join("settings.json");
        let bytes = [0xffu8, 0xfe, b'{'];
        std::fs::write(&own, bytes).unwrap();
        let mut pauses = vec![];
        let (s, origin) = load_with(&own, None, &mut |p| std::fs::read_to_string(p), &mut |d| pauses.push(d));
        assert_eq!(s, Settings::default());
        let Origin::Recovered { backup, .. } = origin else { panic!("{origin:?}") };
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        assert!(pauses.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_corrupt_file_that_cannot_be_moved_aside_is_not_overwritten() {
        let dir = scratch("rename-fails");
        let own = dir.join("settings.json");
        std::fs::write(&own, "{ not json").unwrap();
        let (s, origin) = load_with_rename(
            &own,
            None,
            &mut |p| std::fs::read_to_string(p),
            &mut |_| {},
            &mut |_, _| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        );
        assert_eq!(s, Settings::default());
        assert!(matches!(origin, Origin::Unreadable { .. }), "{origin:?}");
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "{ not json");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_byte_order_mark_is_not_corruption() {
        let s = parse("\u{feff}{\"layoutMode\": \"single\"}").expect("parses");
        assert_eq!(s.layout_mode, parse("{\"layoutMode\": \"single\"}").unwrap().layout_mode);
        assert_ne!(s.layout_mode, Settings::default().layout_mode, "not the default");
    }
}
