// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The Settings dialog: a side-nav modal, like the Electron one, with a pane
//! per feature that exists here -- Inputs, Layout, Remote keyboard, Art-Net
//! lighting. A pane for something that does nothing would suggest it works.
//!
//! Everything edits `self.settings` in place. Saving is not done here: the
//! frame loop notices the change and writes it, debounced.

use super::*;
use crate::settings::{BORDER_WIDTH_RANGE, CENTER_GAP_RANGE, LOGO_WIDTH_RANGE};
use crate::artnet::target::{saver_select_value, set_saver_mode};
use crate::settings_status::{self as status, ArtnetCounts, InputState, Tone};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Inputs,
    Layout,
    RemoteKeyboard,
    Screensavers,
    Artnet,
    Developer,
}

/// index.html's target options. group:/strip: targets are site-specific and
/// stay file-only; one set by hand is kept as an extra entry rather than
/// coerced to the first option, which would silently repoint the room the
/// moment someone opened this pane to change something unrelated.
const ARTNET_TARGETS: &[(&str, &str)] = &[
    ("all", "All fixtures \u{2014} one flat colour"),
    ("spatial", "Spatial \u{2014} colours follow the wall"),
    ("effect:spot", "Spot \u{2014} follows the bright part of the wall"),
    ("effect:ripple", "Ripple"),
    ("effect:plasma", "Plasma"),
    ("effect:blobs", "Blobs"),
    ("effect:aurora", "Aurora"),
];

/// The target dropdown's entries for `current`: the declared ones, plus the
/// current value if it is not among them, labelled as from settings.json.
pub(super) fn artnet_target_options(current: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = ARTNET_TARGETS.iter().map(|(v, l)| ((*v).to_owned(), (*l).to_owned())).collect();
    if !out.iter().any(|(v, _)| v == current) {
        out.push((current.to_owned(), format!("{current} (set in settings.json)")));
    }
    out
}

/// The per-saver dropdown's entries: Reactive, Spatial, Off, the relay's
/// scenes and effects, and anything already configured that the relay did
/// not offer -- a saved mapping is never silently rewritten for want of a
/// network.
pub(super) fn artnet_saver_options(current: &str, configured: &[String], catalogue: Option<&crate::artnet::client::Catalogue>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![
        ("reactive".into(), "Reactive".into()),
        ("spatial".into(), "Spatial \u{2014} colours follow the wall".into()),
        ("off".into(), "Leave lights alone".into()),
    ];
    if let Some(c) = catalogue {
        out.extend(c.scenes.iter().map(|n| (format!("scene:{n}"), format!("Scene: {n}"))));
        out.extend(c.effects.iter().map(|n| (format!("effect:{n}"), format!("Effect: {n}"))));
    }
    for extra in std::iter::once(current).chain(configured.iter().map(String::as_str)) {
        if !out.iter().any(|(v, _)| v == extra) {
            out.push((extra.to_owned(), format!("{extra} (configured)")));
        }
    }
    out
}

const STILL: Vec2 = vec2(96.0, 54.0);
const NAV_WIDTH: f32 = 180.0;
const BODY_HEIGHT: f32 = 440.0;
const NAME_WIDTH: f32 = 280.0;
const CROP_WIDTH: f32 = 140.0;
/// The modal's width in points at scale 1 (ADR 0035). It does not grow to fit
/// its contents; the Inputs pane is laid out to fit inside it (#77).
const MODAL_WIDTH: f32 = 820.0;
const DIVIDER_WIDTH: f32 = 17.0;
/// The Inputs grid's column gap.
const GRID_GAP: f32 = 12.0;
/// The Enabled and Start-up columns.
const TICK_COLUMN: f32 = 64.0;
/// The Key column.
const KEY_COLUMN: f32 = 24.0;
/// The Inputs grid's columns at scale 1: key, still, name, enabled, start-up.
/// The cells set these as their minimum widths, and `inputs_budget` sums the
/// same array, so the budget is what the grid is given.
const INPUT_COLUMNS: [f32; 5] = [KEY_COLUMN, STILL.x, NAME_WIDTH, TICK_COLUMN, TICK_COLUMN];

/// The width of one Inputs row (the columns and four gaps) and of the pane it
/// has to fit in, both in points at scale `s`. The pane is the modal less the
/// nav, the divider and the two item spacings egui puts around it (8 each,
/// scaled with the style).
#[cfg(test)]
fn inputs_budget(s: f32) -> (f32, f32) {
    let row = (INPUT_COLUMNS.iter().sum::<f32>() + 4.0 * GRID_GAP) * s;
    let pane = (MODAL_WIDTH - NAV_WIDTH - DIVIDER_WIDTH - 2.0 * 8.0) * s;
    (row, pane)
}

/// A cell of the Inputs grid: at least its column wide, because a grid column
/// shrinks to its content's minimum.
fn input_cell(ui: &mut egui::Ui, column: usize, s: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.set_min_width(INPUT_COLUMNS[column] * s);
        add(ui);
    });
}

fn inputs_grid(s: f32) -> egui::Grid {
    egui::Grid::new("settings-inputs").num_columns(INPUT_COLUMNS.len()).min_col_width(0.0).spacing([GRID_GAP * s, 10.0 * s])
}

/// The references line: "No-signal references: 2 [Capture ...] [Clear]",
/// wrapping inside the Name column. Returns (capture clicked, clear clicked).
fn references_line(ui: &mut egui::Ui, count: usize, half: Option<&str>, has_frame: bool) -> (bool, bool) {
    let mut out = (false, false);
    ui.horizontal_wrapped(|ui| {
        ui.weak("No-signal references:");
        ui.label(if count == 0 { "None".to_owned() } else { count.to_string() });
        let label = half.map_or_else(|| "Capture".to_owned(), |h| format!("Capture from {h} half"));
        let capture = ui.add_enabled(half.is_some() && has_frame, egui::Button::new(label))
            .on_hover_text("While the card shows its own no-signal screen: from then on, a picture that \
                looks like this shows the split-flap board. A card has several such screens \
                (no cable, unsupported mode, HDCP); capture each.")
            .on_disabled_hover_text("Put this input on a half first.");
        out.0 = capture.clicked();
        if count > 0 && ui.button("Clear").clicked() {
            out.1 = true;
        }
    });
    out
}

/// The crop cell's frame: fixed, so a long saved-box line wraps instead of
/// widening the modal.
fn crop_frame(ui: &mut egui::Ui, s: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.set_min_width(CROP_WIDTH * s);
        ui.set_max_width(CROP_WIDTH * s);
        ui.spacing_mut().item_spacing.y = 2.0 * s;
        add(ui);
    });
}

/// How long "Saved 5:4, 14.8% left and right" stays beside its button.
const CROP_NOTE_FOR: Duration = Duration::from_secs(6);

fn tone_color(tone: Tone) -> Color32 {
    match tone {
        Tone::Ok => Color32::from_rgb(80, 200, 120),
        Tone::Warn => Color32::from_rgb(245, 180, 60),
        Tone::Off => Color32::from_gray(110),
    }
}

/// A status dot, sized to sit on a text line.
fn dot(ui: &mut egui::Ui, tone: Tone, s: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0) * s, Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0 * s, tone_color(tone));
}

/// What Settings says about one slot. `wanted`: its device is present and
/// enabled, which an in-use episode needs (a device that vanished is not "in use").
pub(super) fn slot_state(slot: &Slot, wanted: bool) -> InputState {
    if in_use_shown(slot, wanted) {
        return InputState::InUse(slot.in_use.holder().map(crate::consent_store::Holder::describe));
    }
    let Some(stream) = &slot.stream else { return InputState::Reopening };
    match slot.health.status() {
        Status::Ok => match stream.latest() {
            Some(f) => InputState::Live { width: f.width(), height: f.height() },
            None => InputState::Opening,
        },
        Status::Idle | Status::Opening => InputState::Opening,
        Status::Dark => InputState::Dark,
        Status::NoFrames => InputState::Failed("No frames since it opened".into()),
        Status::Stalled => InputState::Failed("Frames stopped".into()),
        Status::Ended => InputState::Failed("The stream ended".into()),
        Status::OpenFailed => InputState::Failed(format!("Could not open: {}", slot.health.info().error.unwrap_or_default())),
    }
}

impl Beam {
    fn input_state(&self, id: &str) -> InputState {
        let on_screen = self.visible_sides().iter().any(|&i| self.sides[i].as_deref() == Some(id));
        if !on_screen {
            return InputState::NotOnScreen;
        }
        let Some(slot) = self.slots.get(id) else { return InputState::Opening };
        slot_state(slot, self.device_wanted(id))
    }

    pub(super) fn settings_dialog(&mut self, ctx: &egui::Context, wall: Rect) {
        let Some(mut pane) = self.settings_pane else { return };
        let developer = self.developer();
        // Gated panes are not reachable with developer mode off, even if the
        // pane was open when it was switched off.
        if pane == Pane::Artnet && !developer {
            pane = Pane::Inputs;
        }
        let states: Vec<(bool, InputState)> = self
            .devices
            .iter()
            .map(|d| (self.settings.is_enabled(&d.id), self.input_state(&d.id)))
            .collect();
        let mut close = false;
        let s = self.ui_scale;

        let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width((MODAL_WIDTH * s).min(wall.width() - 64.0 * s));
            ui.horizontal(|ui| {
                ui.heading("Settings");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.button("Close").clicked();
                });
            });
            ui.separator();
            // Fixed height: inside a modal there is no parent to fill, so
            // anything asking for "all the height" -- a vertical separator,
            // say -- takes the whole window instead.
            // Fits a laptop-sized window as well as the wall: header and
            // footer take about 110pt between them.
            let body_height = (BODY_HEIGHT * s).min(wall.height() - 140.0 * s).max(200.0);
            let body = vec2(ui.available_width(), body_height);
            ui.allocate_ui_with_layout(body, egui::Layout::left_to_right(egui::Align::Min), |ui| {
                ui.allocate_ui_with_layout(vec2(NAV_WIDTH * s, body_height), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(NAV_WIDTH * s);
                    let (inputs_text, inputs_tone) = status::inputs_nav(&states);
                    nav_item(ui, &mut pane, Pane::Inputs, "Inputs", &inputs_text, inputs_tone, s);
                    let layout_text = match self.settings.layout() {
                        Layout::Dual => "Dual",
                        Layout::Single => "Single",
                    };
                    nav_item(ui, &mut pane, Pane::Layout, "Layout", layout_text, Tone::Off, s);
                    let (rk_text, rk_tone, _) = self.remote_status();
                    nav_item(ui, &mut pane, Pane::RemoteKeyboard, "Remote keyboard", rk_text, rk_tone, s);
                    let on = screensaver::NAMES.iter().filter(|n| self.settings.saver_enabled(n)).count();
                    let savers_text = format!("{on} of {}", screensaver::NAMES.len());
                    nav_item(ui, &mut pane, Pane::Screensavers, "Screensavers", &savers_text,
                        if on == 0 { Tone::Warn } else { Tone::Off }, s);
                    if developer {
                        let (an_text, an_tone, _) = self.artnet_status();
                        nav_item(ui, &mut pane, Pane::Artnet, developer::Feature::ArtNet.label(), an_text, an_tone, s);
                    }
                    nav_item(ui, &mut pane, Pane::Developer, "Developer", if developer { "On" } else { "Off" },
                        if developer { Tone::Warn } else { Tone::Off }, s);
                });
                let (line, _) = ui.allocate_exact_size(vec2(DIVIDER_WIDTH * s, body_height), Sense::hover());
                ui.painter().vline(line.center().x, line.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
                let width = ui.available_width();
                ui.allocate_ui_with_layout(vec2(width, body_height), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(width);
                    match pane {
                        Pane::Inputs => self.inputs_pane(ui, &states),
                        Pane::Layout => self.layout_pane(ui, wall),
                        Pane::RemoteKeyboard => self.remote_keyboard_pane(ui),
                        Pane::Screensavers => self.screensavers_pane(ui),
                        Pane::Artnet => self.artnet_pane(ui),
                        Pane::Developer => self.developer_pane(ui),
                    }
                });
            });
            ui.separator();
            let (tone, saved) = status::save_status(self.store.path(), self.store.read_error());
            let saved = egui::RichText::new(saved).small();
            ui.label(if tone == Tone::Warn { saved.color(tone_color(Tone::Warn)) } else { saved.weak() });
            // Updates are silent (D3); this is the one place they show.
            let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
            let update = match self.updater.as_ref().map(crate::update::Updater::status) {
                None => format!("{version}. Not installed by the installer, so it does not update itself."),
                Some(crate::update::Status::Idle) => format!("{version}. Updates install by themselves."),
                Some(crate::update::Status::Downloading(v)) => format!("{version}. Downloading {v}…"),
                Some(crate::update::Status::Ready(v)) => format!("{version}. {v} is downloaded and installs when the app next restarts."),
            };
            ui.label(egui::RichText::new(update).small().weak());
        });

        self.settings_pane = if close || modal.should_close() { None } else { Some(pane) };
    }

    fn inputs_pane(&mut self, ui: &mut egui::Ui, states: &[(bool, InputState)]) {
        let s = self.ui_scale;
        ui.label(egui::RichText::new("Inputs").strong());
        ui.label(egui::RichText::new(
            "Name an input to show that name instead of the device's. Disabled inputs are \
             left out of the pickers and the number keys.").small().weak());
        ui.add_space(6.0 * s);

        if self.devices.is_empty() {
            ui.weak("No capture devices found.");
            return;
        }

        // Start-up input: "last used" is Electron's null defaultInputId.
        ui.horizontal(|ui| {
            ui.label("At start-up show");
            let mut last_used = self.settings.default_input_id.is_none();
            if ui.radio_value(&mut last_used, true, "the inputs last on screen").clicked() {
                self.settings.default_input_id = None;
            }
            ui.weak("or the one marked below");
        });
        ui.add_space(4.0 * s);

        let devices = self.devices.clone();
        let mut enabled_index = 0;
        egui::ScrollArea::vertical().max_height(ui.available_height()).show(ui, |ui| {
            inputs_grid(s).show(ui, |ui| {
                ui.weak("Key");
                ui.weak("");
                ui.weak("Name");
                ui.weak("Enabled");
                ui.weak("Start-up");
                ui.end_row();

                for (d, (enabled, state)) in devices.iter().zip(states) {
                    // An input with fixed views takes two keys, 5:1 then 16:10.
                    let split = self.settings.fixed_views(&d.id);
                    let key = if *enabled && split {
                        format!("{}/{}", status::input_key_label(Some(enabled_index)), status::input_key_label(Some(enabled_index + 1)))
                    } else {
                        status::input_key_label(enabled.then_some(enabled_index)).to_owned()
                    };
                    if *enabled {
                        enabled_index += if split { 2 } else { 1 };
                    }
                    input_cell(ui, 0, s, |ui| {
                        ui.label(egui::RichText::new(key).monospace().strong());
                    });

                    let (r, _) = ui.allocate_exact_size(vec2(INPUT_COLUMNS[1], STILL.y) * s, Sense::hover());
                    match self.stills.get(&d.id) {
                        Some(t) => {
                            ui.painter().image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                        }
                        None => {
                            ui.painter().rect_filled(r, 4.0 * s, Color32::from_gray(30));
                        }
                    }

                    input_cell(ui, 2, s, |ui| {
                        let mut name = self.settings.inputs.get(&d.id).and_then(|i| i.name.clone()).unwrap_or_default();
                        let edit = ui.add(egui::TextEdit::singleline(&mut name).hint_text(&d.label).desired_width(NAME_WIDTH * s));
                        if edit.changed() {
                            self.settings.input_mut(&d.id).name = (!name.is_empty()).then_some(name);
                        }
                        // Trimmed when the field is left, as Electron's change
                        // event does -- not per keystroke, which would eat the
                        // space while typing a two-word name.
                        if edit.lost_focus()
                            && let Some(n) = self.settings.input_mut(&d.id).name.as_mut()
                        {
                            *n = n.trim().to_owned();
                            if n.is_empty() {
                                self.settings.input_mut(&d.id).name = None;
                            }
                        }
                        let (tone, line) = status::input_status(*enabled, state);
                        ui.horizontal(|ui| {
                            dot(ui, tone, s);
                            let what = if self.settings.name_of(&d.id).is_some() {
                                format!("{} · {line}", d.label)
                            } else {
                                line
                            };
                            ui.label(egui::RichText::new(what).small().weak());
                        });
                    });

                    input_cell(ui, 3, s, |ui| {
                        let mut on = *enabled;
                        if ui.checkbox(&mut on, "").changed() {
                            self.settings.input_mut(&d.id).enabled = on;
                        }
                    });

                    input_cell(ui, 4, s, |ui| {
                        let is_default = self.settings.default_input_id.as_deref() == Some(d.id.as_str());
                        if ui.add_enabled(*enabled, egui::RadioButton::new(is_default, "")).clicked() {
                            self.settings.default_input_id = Some(d.id.clone());
                        }
                    });
                    ui.end_row();

                    // Second line: references and cropping under the name, so
                    // the row fits the modal instead of widening it (#77).
                    ui.label("");
                    ui.label("");
                    ui.vertical(|ui| {
                        ui.set_max_width(NAME_WIDTH * s);
                        self.references_cell(ui, &d.id);
                        let mut split = self.settings.fixed_views(&d.id);
                        if ui.checkbox(&mut split, "Show as two inputs, 5:1 and 16:10")
                            .on_hover_text("For a presenter's laptop: whoever picks the input picks the shape, and the crop is fixed. A dark slide can never resize the picture.")
                            .changed()
                        {
                            self.settings.input_mut(&d.id).beam_fixed_views = split.then_some(true);
                        }
                        if split {
                            ui.label(egui::RichText::new("Cropping: fixed by the shape picked").small().weak());
                        } else if let Some((w, h)) = self.card_res.get(&d.id).filter(|_| self.settings.crop_mode(&d.id) != CropMode::Off) {
                            // The card says what the source sends (#40): no guessing.
                            ui.label(egui::RichText::new(format!("Cropping: to the source, {w} x {h}, as the card reports it")).small().weak());
                            ui.horizontal_top(|ui| {
                                ui.weak("If the card stops reporting:");
                                self.crop_cell(ui, &d.id);
                            });
                        } else {
                            ui.horizontal_top(|ui| {
                                ui.weak("Cropping:");
                                self.crop_cell(ui, &d.id);
                            });
                        }
                        ui.add_space(4.0 * s);
                    });
                    ui.end_row();
                }
            });
            self.orphaned_references(ui);
        });
    }

    /// Reference sets for devices that are not connected (#12): a count per
    /// set and a Remove button. Never removed by themselves -- an absent
    /// device may just be unplugged (ADR 0014).
    fn orphaned_references(&mut self, ui: &mut egui::Ui) {
        let s = self.ui_scale;
        let present: Vec<&str> = self.devices.iter().map(|d| d.id.as_str()).collect();
        let orphans = reference::orphans(self.settings.no_signal_references.as_ref(), &present);
        let Some(banner) = status::orphan_banner_text(&orphans) else { return };
        ui.add_space(12.0 * s);
        ui.separator();
        ui.horizontal(|ui| {
            dot(ui, Tone::Warn, s);
            ui.label(egui::RichText::new("References for devices that are not connected").strong());
        });
        ui.label(egui::RichText::new(banner).small().weak());
        ui.add_space(4.0 * s);
        let mut remove = None;
        egui::Grid::new("settings-orphans").num_columns(3).spacing([12.0 * s, 6.0 * s]).show(ui, |ui| {
            for o in &orphans {
                ui.vertical(|ui| {
                    ui.set_min_width(NAME_WIDTH * s);
                    let id = short_id(&o.device);
                    match self.settings.name_of(&o.device) {
                        Some(name) => {
                            ui.label(name);
                            ui.label(egui::RichText::new(format!("{id} · not connected")).small().weak());
                        }
                        None => {
                            ui.label(egui::RichText::new(id).monospace());
                            ui.label(egui::RichText::new("Not connected").small().weak());
                        }
                    }
                });
                ui.label(status::references_text(o.count));
                let button = ui.button("Remove").on_hover_text(
                    "Delete these references from settings. If the device is only unplugged, \
                     its no-signal screens will have to be captured again.");
                if button.clicked() {
                    remove = Some(o.device.clone());
                }
                ui.end_row();
            }
        });
        if let Some(device) = remove {
            self.clear_references(&device);
        }
    }

    /// The input's no-signal references: how many, capture one, clear them.
    /// Capture is from whichever half shows the device, as in Electron.
    fn references_cell(&mut self, ui: &mut egui::Ui, id: &str) {
        let count = self.references.get(id).map_or(0, |r| r.len());
        let half = match (self.sides[0].as_deref() == Some(id), self.sides[1].as_deref() == Some(id)) {
            (true, _) => Some("left"),
            (false, true) => Some("right"),
            _ => None,
        };
        let has_frame = self.slots.get(id).and_then(|s| s.stream.as_ref()).and_then(Stream::latest).is_some();
        let (capture, clear) = references_line(ui, count, half, has_frame);
        if capture {
            self.capture_reference(id);
        }
        if clear {
            self.clear_references(id);
        }
    }

    /// The input's black-bar cropping (#42, ADR 0015): the mode, and in Saved
    /// boxes mode the boxes it may crop to. Saving is from whichever half
    /// shows the device, as capturing a reference is.
    fn crop_cell(&mut self, ui: &mut egui::Ui, id: &str) {
        let s = self.ui_scale;
        let mode = self.settings.crop_mode(id);
        let off_for_all = !self.settings.crop_letterbox;
        crop_frame(ui, s, |ui| {
            ui.add_enabled_ui(!off_for_all, |ui| {
                let mut picked = mode;
                egui::ComboBox::from_id_salt(("crop-mode", id)).selected_text(mode.label()).width(120.0 * s).show_ui(ui, |ui| {
                    for m in CropMode::ALL {
                        ui.selectable_value(&mut picked, m, m.label());
                    }
                });
                if picked != mode {
                    self.settings.set_crop_mode(id, picked);
                }
            });
            if off_for_all {
                ui.label(egui::RichText::new("Off for every input (cropLetterbox)").small().weak());
                return;
            }
            if mode != CropMode::Saved {
                return;
            }
            ui.label(egui::RichText::new("5:1 · 16:10, built in").small().weak());
            let built_in = crate::crop::built_in_boxes().len();
            let mut delete = None;
            for (i, b) in self.settings.crop_boxes(id).iter().skip(built_in).enumerate() {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(b.describe()).small());
                    if ui.small_button("Delete").clicked() {
                        delete = Some(i);
                    }
                });
            }
            if let Some(i) = delete {
                self.settings.remove_crop_box(id, i);
            }
            let on_half = self.sides.iter().any(|side| side.as_deref() == Some(id));
            let has_frame = self.slots.get(id).and_then(|s| s.stream.as_ref()).and_then(Stream::latest).is_some();
            let save = ui.add_enabled(on_half && has_frame, egui::Button::new("Save current black box").small())
                .on_hover_text("Remember the black bars this picture has now, so the wall crops to them \
                    whenever the source comes back in this shape. Only a known shape is saved.")
                .on_disabled_hover_text(if on_half { "No picture yet." } else { "Put this input on a half first." });
            if save.clicked() {
                self.save_crop_box(id);
            }
            if let Some((note_id, text, at)) = &self.crop_note
                && note_id == id
            {
                if at.elapsed() < CROP_NOTE_FOR {
                    ui.label(egui::RichText::new(text).small());
                    ui.ctx().request_repaint_after(CROP_NOTE_FOR);
                } else {
                    self.crop_note = None;
                }
            }
        });
    }

    fn screensavers_pane(&mut self, ui: &mut egui::Ui) {
        let s = self.ui_scale;
        ui.label(egui::RichText::new("Screensavers").strong());
        ui.label(egui::RichText::new(
            "After five minutes without a signal the wall rotates through the ticked savers, a new one \
             every ten minutes. With none ticked, the split-flap board stays up.").weak());
        ui.add_space(6.0 * s);
        ui.horizontal(|ui| {
            if ui.button("All").clicked() {
                self.settings.disabled_screensavers.clear();
            }
            if ui.button("None").clicked() {
                self.settings.disabled_screensavers = screensaver::NAMES.iter().map(|n| (*n).to_owned()).collect();
            }
        });
        ui.add_space(6.0 * s);
        let running = self.saver.as_ref().map(Screensaver::name);
        egui::ScrollArea::vertical().show(ui, |ui| {
            for name in screensaver::NAMES {
                ui.horizontal(|ui| {
                    let mut on = self.settings.saver_enabled(name);
                    if ui.checkbox(&mut on, *name).changed() {
                        self.settings.set_saver_enabled(name, on);
                    }
                    if running == Some(name) {
                        ui.label(egui::RichText::new("showing now").small().weak());
                    }
                });
            }
        });
    }

    fn remote_status(&self) -> (&'static str, Tone, String) {
        let s = &self.settings;
        status::remote_keyboard_status(s.remote_keyboard_enabled, &s.remote_keyboard_host,
            &s.remote_keyboard_api_key, self.remote_last.as_ref())
    }

    fn remote_keyboard_pane(&mut self, ui: &mut egui::Ui) {
        let s = self.ui_scale;
        ui.label(egui::RichText::new("Remote keyboard").strong());
        ui.label(egui::RichText::new(
            "Turns Left/PgUp and Right/PgDn on this machine into PageUp and PageDown on the presenter's \
             laptop, through the ESP32 keyboard plugged into it.").weak());
        ui.add_space(6.0 * s);
        ui.checkbox(&mut self.settings.remote_keyboard_enabled, "Send presentation keys to the remote keyboard");
        ui.add_space(6.0 * s);
        ui.add_enabled_ui(self.settings.remote_keyboard_enabled, |ui| {
            egui::Grid::new("settings-remote").num_columns(2).spacing([16.0 * s, 10.0 * s]).show(ui, |ui| {
                ui.label("Hostname");
                ui.add(egui::TextEdit::singleline(&mut self.settings.remote_keyboard_host)
                    .hint_text("space_keyboard").desired_width(280.0 * s));
                ui.end_row();
                ui.label("API key");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.settings.remote_keyboard_api_key)
                        .password(!self.show_api_key).desired_width(280.0 * s));
                    if ui.button(if self.show_api_key { "Hide" } else { "Show" }).clicked() {
                        self.show_api_key = !self.show_api_key;
                    }
                });
                ui.end_row();
            });
            ui.label(egui::RichText::new("A name without a dot gets .local.").small().weak());
        });
        let (_, tone, line) = self.remote_status();
        if !line.is_empty() {
            ui.add_space(8.0 * s);
            ui.horizontal(|ui| {
                dot(ui, tone, s);
                ui.label(line);
            });
        }
    }

    fn artnet_status(&self) -> (&'static str, Tone, String) {
        let shared = self.artnet.as_ref().map(crate::artnet::worker::Worker::shared);
        let counts = shared.as_ref().map(|s| ArtnetCounts {
            sent: s.status.sent,
            failures: s.status.failures,
            last_error: s.status.last_error.as_deref(),
        });
        status::artnet_status(self.settings.artnet_enabled, &self.settings.artnet_url, counts)
    }

    fn developer_pane(&mut self, ui: &mut egui::Ui) {
        let s = self.ui_scale;
        ui.label(egui::RichText::new("Developer").strong());
        ui.label(egui::RichText::new(
            "Features still being proven on the wall stay hidden, and do nothing even if their \
             settings are present, until this is on.").weak());
        ui.add_space(6.0 * s);
        let mut on = self.settings.developer_mode();
        if ui.checkbox(&mut on, "Developer mode").changed() {
            self.settings.beam_developer_mode = Some(on);
        }
        if self.flags.developer {
            ui.label(egui::RichText::new("On for this run (--developer).").small().weak());
        }
        ui.add_space(6.0 * s);
        let unlocks: Vec<&str> = developer::GATED.iter().map(|f| f.label()).collect();
        ui.label(egui::RichText::new(format!("Unlocks: {}", unlocks.join(", "))).small().weak());
    }

    fn artnet_pane(&mut self, ui: &mut egui::Ui) {
        let s = self.ui_scale;
        ui.label(egui::RichText::new("Art-Net lighting").strong());
        ui.label(egui::RichText::new(
            "Drive the room lighting from the active screensaver. Nothing is sent until this is enabled \
             and a URL is given \u{2014} there is no default relay.").weak());
        ui.add_space(6.0 * s);
        ui.checkbox(&mut self.settings.artnet_enabled, "Enable Art-Net");
        if !self.settings.artnet_enabled {
            return;
        }
        let shared = self.artnet.as_ref().map(crate::artnet::worker::Worker::shared);
        ui.add_space(6.0 * s);
        egui::ScrollArea::vertical().max_height(ui.available_height()).auto_shrink([false, true]).show(ui, |ui| {
            let mut editing_url = false;
            egui::Grid::new("settings-artnet").num_columns(2).spacing([16.0 * s, 10.0 * s]).show(ui, |ui| {
                ui.label("Relay URL");
                let url = ui.add(egui::TextEdit::singleline(&mut self.settings.artnet_url)
                    .hint_text("http://artnet-relay.local:8000").desired_width(320.0 * s));
                editing_url = url.has_focus();
                if url.lost_focus() {
                    self.settings.artnet_url = self.settings.artnet_url.trim().to_owned();
                }
                ui.end_row();

                ui.label("");
                let (_, tone, line) = self.artnet_status();
                ui.horizontal(|ui| {
                    dot(ui, tone, s);
                    ui.label(line);
                });
                ui.end_row();

                ui.label("Target");
                let options = artnet_target_options(&self.settings.artnet_target);
                let shown = options.iter().find(|(v, _)| *v == self.settings.artnet_target).map_or("", |(_, l)| l.as_str()).to_owned();
                egui::ComboBox::from_id_salt("artnet-target").width(320.0 * s).selected_text(shown).show_ui(ui, |ui| {
                    for (value, label) in &options {
                        ui.selectable_value(&mut self.settings.artnet_target, value.clone(), label);
                    }
                });
                ui.end_row();

                ui.label("Release scene");
                ui.add(egui::TextEdit::singleline(&mut self.settings.artnet_release_scene)
                    .hint_text("Leave empty to keep the last colour").desired_width(320.0 * s));
                ui.end_row();

                ui.label("Max brightness");
                percent_slider(ui, &mut self.settings.artnet_max_brightness);
                ui.end_row();

                // Depth only means anything for the spot.
                if self.settings.artnet_target == "effect:spot" {
                    ui.label("Spot depth");
                    percent_slider(ui, &mut self.settings.artnet_spot_depth);
                    ui.end_row();
                }
            });

            if let Some(s_status) = shared.as_ref().map(|x| &x.status) {
                last_send(ui, s_status, s);
            }

            // Scene names come from the relay once per URL, when the field
            // is not being typed in -- Electron once asked on every keystroke.
            let url = self.settings.artnet_url.trim().to_owned();
            if !editing_url && status::is_relay_url(&url) && self.artnet_catalogue_for.as_deref() != Some(url.as_str())
                && let Some(worker) = &self.artnet
            {
                worker.send(crate::artnet::worker::Msg::ReadCatalogue);
                self.artnet_catalogue_for = Some(url);
            }

            ui.add_space(12.0 * s);
            let map = &self.settings.artnet_scene_by_saver;
            let customised = screensaver::NAMES.iter().filter(|n| map.contains_key(**n)).count();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Per screensaver").strong());
                ui.label(egui::RichText::new(if customised == 0 { "all default".to_owned() } else { format!("{customised} customised") }).small().weak());
            });
            ui.label(egui::RichText::new(
                "Each screensaver can drive the lights from its own picture (the default), hold a fixed scene, run an \
                 effect, or leave the room alone. When the signal comes back the room returns to however it was before \
                 the screensaver started.").small().weak());
            ui.add_space(4.0 * s);
            let configured: Vec<String> = map.values().filter_map(|v| v.as_str())
                .filter(|v| v.starts_with("scene:") || v.starts_with("effect:")).map(str::to_owned).collect();
            let catalogue = shared.as_ref().and_then(|s| s.catalogue.as_ref());
            egui::Grid::new("settings-artnet-savers").num_columns(2).spacing([16.0 * s, 6.0 * s]).show(ui, |ui| {
                for saver in screensaver::NAMES {
                    let current = saver_select_value(saver, &self.settings.artnet_scene_by_saver);
                    let custom = self.settings.artnet_scene_by_saver.contains_key(*saver);
                    ui.label(if custom { egui::RichText::new(*saver).strong() } else { egui::RichText::new(*saver) });
                    let options = artnet_saver_options(&current, &configured, catalogue);
                    let shown = options.iter().find(|(v, _)| *v == current).map_or(current.clone(), |(_, l)| l.clone());
                    let mut picked = current.clone();
                    egui::ComboBox::from_id_salt(("artnet-saver", *saver)).width(260.0 * s).selected_text(shown).show_ui(ui, |ui| {
                        for (value, label) in &options {
                            ui.selectable_value(&mut picked, value.clone(), label);
                        }
                    });
                    if picked != current {
                        set_saver_mode(&mut self.settings.artnet_scene_by_saver, saver, &picked);
                    }
                    ui.end_row();
                }
            });
        });
    }

    fn layout_pane(&mut self, ui: &mut egui::Ui, wall: Rect) {
        let s = self.ui_scale;
        ui.label(egui::RichText::new("Layout").strong());
        ui.add_space(6.0 * s);
        // Scrolls: at a large Control size the pane outgrows a small window.
        egui::ScrollArea::vertical().max_height(ui.available_height()).auto_shrink([false, true]).show(ui, |ui| {

        egui::Grid::new("settings-layout").num_columns(2).spacing([16.0 * s, 10.0 * s]).show(ui, |ui| {
            ui.label("View");
            ui.horizontal(|ui| {
                let mut layout = self.settings.layout();
                ui.selectable_value(&mut layout, Layout::Dual, "Dual");
                ui.selectable_value(&mut layout, Layout::Single, "Single");
                self.settings.layout_mode = Some(layout);
            });
            ui.end_row();

            ui.label("Multi-view");
            let mut multi = self.settings.multi_view;
            if ui.checkbox(&mut multi, "Each half can show a different input").changed() {
                self.set_multi_view(multi);
            }
            ui.end_row();

            ui.label("Laptop tip");
            ui.checkbox(&mut self.settings.aspect_hint, "In single view, suggest 3840 x 768 to a laptop that does not fill the wall")
                .on_hover_text("Shown for 15 s when a cropped picture is narrower than 16:9. Off by default: on the old HDBaseT link a resolution change lost the picture (ADR 0016).");
            ui.end_row();

            ui.label("Motion");
            ui.checkbox(&mut self.settings.reduced_motion, "Reduce motion: switch inputs and views instantly");
            ui.end_row();

            ui.label("Centre gap");
            ui.add(egui::Slider::new(&mut self.settings.center_gap, CENTER_GAP_RANGE).step_by(1.0).suffix(" px"));
            ui.end_row();

            ui.label("Side borders");
            ui.add(egui::Slider::new(&mut self.settings.border_width, BORDER_WIDTH_RANGE).step_by(1.0).suffix(" px"));
            ui.end_row();

            ui.label("Logo");
            ui.horizontal(|ui| {
                let mut fit = self.settings.logo_width.is_none();
                if ui.checkbox(&mut fit, "Fit the centre gap").changed() {
                    // Unticking starts from the size it has now, not a jump.
                    self.settings.logo_width = if fit { None } else { Some((self.settings.center_gap * 0.9).max(*LOGO_WIDTH_RANGE.start())) };
                }
                if let Some(w) = &mut self.settings.logo_width {
                    ui.add(egui::Slider::new(w, LOGO_WIDTH_RANGE).step_by(1.0).logarithmic(true).suffix(" px"));
                }
            });
            ui.end_row();

            ui.label("Control size");
            self.control_size_combo(ui, wall.size());
            ui.end_row();
        });

        ui.add_space(12.0 * s);
        ui.label(egui::RichText::new("The wall behind this dialog follows as you drag; the diagram is the whole wall to scale.").small().weak());
        ui.add_space(4.0 * s);
        self.layout_diagram(ui, wall);
        });
    }

    /// "Control size" (ADR 0054): how big the overlays are. Nothing is written
    /// until a size is picked; `--ui-scale` overrides it for the run, so the
    /// combo is off then rather than appearing to do nothing.
    fn control_size_combo(&mut self, ui: &mut egui::Ui, screen: Vec2) {
        use crate::ui_scale::{self, UiScale};
        let s = self.ui_scale;
        let auto = ui_scale::auto_scale(screen);
        let current = self.settings.ui_scale();
        let label = |v: f32| format!("{v}\u{d7}");
        let locked = self.flags.ui_scale.is_some();
        // While --ui-scale rules, show the size in force, not the setting.
        let shown = match current {
            _ if locked => label(s),
            UiScale::Auto => format!("Auto ({})", label(auto)),
            UiScale::Fixed(v) => label(v),
        };
        let mut pick = None;
        let resp = ui.add_enabled_ui(!locked, |ui| {
            egui::ComboBox::from_id_salt("control-size").width(160.0 * s).selected_text(shown).show_ui(ui, |ui| {
                if ui.selectable_label(current == UiScale::Auto, format!("Auto ({})", label(auto))).clicked() {
                    pick = Some(serde_json::json!("auto"));
                }
                for v in [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
                    if ui.selectable_label(current == UiScale::Fixed(v), label(v)).clicked() {
                        pick = Some(serde_json::json!(v));
                    }
                }
            });
        });
        if locked {
            resp.response.on_disabled_hover_text("Set by --ui-scale for this run");
        }
        if pick.is_some() {
            self.settings.beam_ui_scale = pick;
        }
    }

    /// The wall to scale, built from the same geometry the wall is painted
    /// with, so the two cannot disagree.
    fn layout_diagram(&self, ui: &mut egui::Ui, wall: Rect) {
        let ui_s = self.ui_scale;
        let ppp = ui.ctx().pixels_per_point();
        let width = ui.available_width().min(560.0 * ui_s);
        let size = vec2(width, width * wall.height() / wall.width().max(1.0));
        let (area, _) = ui.allocate_exact_size(size, Sense::hover());
        let s = area.width() / wall.width().max(1.0);
        let map = |r: Rect| Rect::from_min_max(area.min + (r.min - wall.min) * s, area.min + (r.max - wall.min) * s);
        let p = ui.painter();

        p.rect_filled(area, 2.0, Color32::BLACK);
        let inner = wall_rect(wall, self.settings.border_width);
        let mut logo_at = None;
        let halves: Vec<(usize, Rect)> = match self.settings.layout() {
            Layout::Single => vec![(0, inner)],
            Layout::Dual => {
                let (l, divider, r) = dual_rects(inner, self.settings.center_gap);
                logo_at = Some(logo_rect(divider, self.logo.as_ref().map_or(Vec2::ZERO, Logo::size), self.settings.logo_width));
                vec![(0, l), (1, r)]
            }
        };
        for (i, half) in halves {
            let r = map(half);
            p.rect_filled(r, 0.0, Color32::from_rgb(34, 38, 48));
            let text = self.side_label(i);
            p.text(r.center(), Align2::CENTER_CENTER, text, crate::ui_scale::font(12.0, ui_s, ppp), Color32::from_gray(200));
        }
        if let (Some(logo), Some(r)) = (&self.logo, logo_at) {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            p.image(logo.mipmapped.id(), map(r), uv, Color32::WHITE);
        }
        p.rect_stroke(area, 2.0, Stroke::new(1.0, Color32::from_gray(70)), StrokeKind::Outside);
    }
}

/// A 0..1 setting as a 0-100% slider, as Electron's range inputs.
fn percent_slider(ui: &mut egui::Ui, value: &mut f64) {
    let mut pct = (*value * 100.0).round();
    if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).step_by(1.0).suffix("%")).changed() {
        *value = pct / 100.0;
    }
}

/// What the last request was: a swatch of the colour, where it went, when.
fn last_send(ui: &mut egui::Ui, st: &crate::artnet::client::Status, s: f32) {
    let Some((at, url, ok)) = &st.last_request else { return };
    ui.add_space(6.0 * s);
    ui.horizontal(|ui| {
        if let Some(c) = st.last_colour {
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0) * s, Sense::hover());
            let k = c.brightness as f32;
            let scale = |v: u8| (f32::from(v) * k).round() as u8;
            ui.painter().rect_filled(r, 3.0 * s, Color32::from_rgb(scale(c.rgb.r), scale(c.rgb.g), scale(c.rgb.b)));
        }
        let path = url.find("://").and_then(|i| url[i + 3..].find('/').map(|j| &url[i + 3 + j..])).unwrap_or(url);
        let what = match (&st.last_colour, st.active_mode) {
            (Some(c), "reactive" | "effect" | "spatial") if st.last_spot.is_none() && st.last_spatial.is_none() =>
                format!("rgb({}, {}, {}) at {:.0}%", c.rgb.r, c.rgb.g, c.rgb.b, c.brightness * 100.0),
            _ => st.active_saver.clone().map_or_else(String::new, |n| format!("for {n} ({})", st.active_mode)),
        };
        let verb = if *ok { "Sent" } else { "Failed" };
        ui.label(egui::RichText::new(format!("{verb} {what} to {path} at {}", at.strftime("%H:%M:%S"))).small().weak());
    });
}

fn nav_item(ui: &mut egui::Ui, current: &mut Pane, pane: Pane, label: &str, state: &str, tone: Tone, s: f32) {
    let selected = *current == pane;
    let resp = ui
        .horizontal(|ui| {
            let r = ui.selectable_label(selected, label);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(state).small().weak());
                dot(ui, tone, s);
            });
            r
        })
        .inner;
    if resp.clicked() {
        *current = pane;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inputs_row_fits_the_modal_at_every_scale() {
        for s in [0.5, 1.0, 1.75, 3.0] {
            let (row, pane) = inputs_budget(s);
            assert!(row <= pane, "{row} > {pane} at {s}");
        }
    }

    #[test]
    fn the_modal_width_is_820_points() {
        assert_eq!(MODAL_WIDTH, 820.0);
    }

    /// Lays out the modal's skeleton (width, nav, divider, pane) and the real
    /// Inputs grid with the worst-case second line, and returns the right
    /// edges of the grid and of the pane. egui lays the grid out, so this is
    /// the check that the runtime widths fit, not the sum in `inputs_budget`.
    fn grid_and_pane_right(s: f32) -> (f32, f32) {
        let ctx = egui::Context::default();
        let base = ctx.style_of(egui::Theme::Dark);
        crate::ui_scale::apply_style(&ctx, &base, &mut None, s, 1.0);
        let mut out = (0.0, 0.0);
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(4000.0, 2000.0))),
            ..Default::default()
        };
        // Grids size themselves over two passes.
        for _ in 0..3 {
            let output = ctx.run_ui(input(), |root| {
                let ctx = root.ctx().clone();
                egui::Area::new(egui::Id::unique("test-modal")).fixed_pos(pos2(0.0, 0.0)).show(&ctx, |ui| {
                    ui.set_width(MODAL_WIDTH * s);
                    let body = vec2(ui.available_width(), 440.0 * s);
                    ui.allocate_ui_with_layout(body, egui::Layout::left_to_right(egui::Align::Min), |ui| {
                        ui.allocate_ui_with_layout(vec2(NAV_WIDTH * s, body.y), egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.set_width(NAV_WIDTH * s);
                        });
                        ui.allocate_exact_size(vec2(DIVIDER_WIDTH * s, body.y), Sense::hover());
                        let width = ui.available_width();
                        ui.allocate_ui_with_layout(vec2(width, body.y), egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.set_width(width);
                            out.1 = ui.max_rect().right();
                            let grid = inputs_grid(s).show(ui, |ui| {
                                for column in 0..INPUT_COLUMNS.len() {
                                    input_cell(ui, column, s, |ui| {
                                        ui.label("x");
                                    });
                                }
                                ui.end_row();
                                ui.label("");
                                ui.label("");
                                ui.vertical(|ui| {
                                    ui.set_max_width(NAME_WIDTH * s);
                                    references_line(ui, 2, Some("right"), true);
                                    ui.horizontal_top(|ui| {
                                        ui.weak("Cropping:");
                                        crop_frame(ui, s, |ui| {
                                            ui.label("A saved box line that is long enough to wrap, 12.5% left and right");
                                        });
                                    });
                                });
                                ui.end_row();
                            });
                            out.0 = grid.response.rect.right();
                        });
                    });
                });
            });
            output.drop_without_applying_deltas();
        }
        out
    }

    #[test]
    fn the_laid_out_inputs_grid_fits_the_pane_at_every_scale() {
        for s in [0.5, 1.0, 1.75, 3.0] {
            let (grid, pane) = grid_and_pane_right(s);
            assert!(grid > 0.0 && pane > 0.0, "nothing laid out at {s}");
            assert!(grid <= pane + 0.5, "grid right {grid} > pane right {pane} at {s}");
        }
    }
}
