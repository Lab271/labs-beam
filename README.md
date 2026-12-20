# Beam

Beam shows the Lab271 video wall's capture inputs side by side, two halves
on a 6000x1200 wall. When nothing is plugged in it shows a split-flap
"NO SIGNAL" board, then rotating screensavers.

- **What it is:** a native Rust/[egui](https://github.com/emilk/egui)
  rewrite of the Electron Input Viewer
  ([`LAB271/labs-input-viewer`](https://github.com/LAB271/labs-input-viewer)).
- **What it ships as:** one binary (~16 MB), no Chromium, Windows and macOS.
- **Status:** maintained by Lab271 for its video wall; issues are welcome, no support is promised. See [SECURITY.md](SECURITY.md).
- **Its design:** recorded decision by decision in [`docs/adr`](docs/adr/README.md).

```sh
cargo run --release -- --mock                 # 4 synthetic inputs, no hardware
cargo run --release -- --mock=2 --no-signal   # split-flap board
cargo run --release -- --mock=1 --no-signal --screensaver-delay=0 --screensaver=plasma
cargo run --release                           # real capture devices (nokhwa)
cargo run --release -- --test-pattern --hud   # two 4K60 inputs, frame-rate overlay
cargo run --release -- --mock=2 --ui-scale=1.5   # overlay size for this run (Settings, Layout: Control size; default auto)
cargo run --release -- --mock=2 --developer     # developer mode for this run: gated features (Art-Net) appear
cargo run --release -- --mock-fault=stall     # input 2 stalls; watch [Health] reopen it (also dark, fail, busy: a card another program holds)
cargo test
cargo test --no-default-features --bin beam shader_check -- --nocapture   # Linux with Mesa only: compile, link and render every shader (CI job `shaders`)
cargo run --release --example capture_rate -- --list   # how fast do the cards deliver?
```

All test flags are listed in `src/flags.rs`. `--mock` and the other test runs
never write settings and skip the single-instance lock, so they can run
beside a real copy.

## What it does

| Feature | Where | From the Electron app |
|---|---|---|
| Dual / single view, Multi-view, per-half pickers over the top edge | `app.rs` | `renderer.js`, dropdown 2b |
| Shortcut table as single source, legend on the bottom edge | `shortcuts.rs` | `shortcuts.js` |
| Capture health and reopen backoff | `health.rs` | `stream-health.js` |
| YUY2 converted on the GPU, 4K60 per card | `gpu_video.rs`, `yuv.rs` | Chromium |
| Black-bar cropping | `crop.rs` | `content-box.js` |
| Per-input cropping mode: Saved boxes (default; built-in 5:1 and 16:10 plus boxes saved in Settings > Inputs), Automatic, Off (`beamCropMode`, `beamCropBoxes`) | `crop.rs`, `settings.rs`, `app/settings_ui.rs` | new |
| One card as two inputs, 5:1 and 16:10, each with a fixed crop, for the presenter's laptop (`beamFixedViews`, Settings > Inputs) | `view.rs` | new |
| Elgato 4K60 Pro MK.2: cropped exactly to the source resolution the card reports (Windows) | `card_source.rs` | new (#40) |
| "Set your laptop to 3840 x 768" tip in single view, off unless `aspectHint` (Settings > Layout) | `app.rs` | `updateAspectHint` |
| No-signal references, compared off the video path | `reference.rs` | `detection-simple.js` |
| Split-flap board, screensavers after 5 min, 10-min rotation, seeded and logged | `screensaver.rs` | `split-flap.js`, `registry.js` |
| A mouse shake or `V` dismisses the screensaver | `shake.rs` | `detectShake` |
| Plasma, Flow Field, Julia Family, Burning Ship, Moire, with the bloom / ACES / dither chain | `shader_saver.rs`, `shaders/` | `*.js`, `post-fx.js` |
| Chevron Drift, Iso Lattice, Line Swell: flat vector patterns, no bloom and no tonemap (names provisional) | `shader_saver.rs`, `shaders/` | new |
| Weather saver and its Open-Meteo poller (off unless `weatherEnabled`) | `weather*.rs` | `weather*.js` |
| Voronoi, Metaballs, Reaction Diffusion, Starfield Warp, Wave Tank, Strange Attractor: Electron's GLSL, orchestration in Rust | `voronoi.rs`, `metaballs.rs`, `reaction_diffusion.rs`, `starfield.rs`, `wave_tank.rs`, `strange_attractor.rs`, `gl_saver.rs` | same names `.js` |
| Railyard: a Truchet lattice read as railway track with trains on it, re-tiling only where no train is (Beam's own, #38) | `track.rs`, `railyard.rs`, `shaders/railyard-*` | new (lattice from `truchet.js`) |
| Screensavers enabled one by one in Settings | `app/settings_ui.rs` | new |
| Audio paired with its card, per-half volume | `audio.rs`, `audio/` | `startVideoStream` |
| Output volume sets the OS master volume (WASAPI, CoreAudio) | `os_volume.rs` | `set-system-volume` |
| Art-Net lighting following the screensaver (developer mode) | `artnet/`, `developer.rs` | `artnet-sync.js` |
| Developer mode: gated features hidden and inert until on (`beamDeveloperMode`, Settings > Developer, or `--developer`) | `developer.rs` | new |
| Remote keyboard (presenter's PgUp/PgDn) | `remote_key.rs` | `remote-key-send` |
| Interruptible transitions, reduced motion | `transition.rs` | `renderer.js` |
| Silent auto-update, single instance, display kept awake | `update.rs`, `single_instance.rs` | electron-updater |
| Daily log file, bounded | `filelog.rs` | `file-log.js` |

Not carried over: WebGPU compositing, and the ~16 Electron screensavers that
need their JS orchestration rewritten (two painter-drawn savers stand in;
issue #10).

## On the wall

The wall is Windows 11 with two Elgato 4K60 Pro MK.2 cards. Its startup
script lives in `LAB271/labs-videowall-config`.

- **Install:** per user, with the `Setup.exe` from a release, into
  `%LocalAppData%\Beam`.
- **Settings and logs:** `%APPDATA%\Beam\` (`settings.json`,
  `logs\beam-YYYY-MM-DD.log`).
- **Moving from Electron:** on first run Beam imports the Electron app's
  `%APPDATA%\input-viewer\settings.json`.
- **Window:** opens fullscreen and borderless with no arguments, as startup.ps1 launches it; F/F11 toggles, Esc leaves; --windowed opens a window.

Measured on the wall (2026-10-13):

- **One card:** 60 fps.
- **Both cards streaming at once:** about 44 fps each. That ceiling is
  below Beam: `capture_rate` gets the same from two separate processes.

## Releases and auto-update

Built by [`release.yml`](.github/workflows/release.yml) with
[Velopack](https://velopack.io):

```sh
gh workflow run release.yml                 # dry run: installers as artifacts
gh workflow run release.yml -f publish=true # tag + GitHub release (main only)
```

- **Versions:** derived from Conventional Commits since the last `v*` tag, or
  pick one with `-f bump=minor`. There is no bump commit: the tag is the
  source of truth, and `Cargo.toml` stays at `0.0.0` in git.
- **Pull requests:** each one gets the same build as a packaging check.
- **Updates are silent:**
  - Checked a few seconds after start and every six hours.
  - Downloaded in the background.
  - Applied when the app next stops, or at the next start if it was killed.
  - The only UI is a line in the Settings footer.

Updates only run in an installed copy; `cargo run` logs that the updater is
disabled and carries on.

## Settings

`<config>/Beam/settings.json`, in the Electron app's format (same keys).
Every change is written 300 ms after it settles, atomically. A file that does
not parse is moved aside to `settings.json.corrupt-<time>` rather than
overwritten.

The size of the overlays (dropdown, legend, Settings) is `beamUiScale`:
`"auto"` (from the screen: 1.75 on the wall) or 0.5-3, set under Settings,
Layout, Control size. Beam-only; see [ADR 0054](docs/adr/0054-scale-the-overlays-not-the-wall.md).

What the import from Electron carries over:

- **Kept:** layout, Multi-view, volumes, the remote keyboard, Art-Net and
  no-signal references.
- **Lost:** input names and enabled flags. Electron keys them by Chromium's
  salted `deviceId`, which nothing outside Chromium can reproduce. Beam keys
  inputs by the device path (Windows) or AVFoundation's `uniqueID` (macOS),
  so a name stays with its card across restarts.

## Headless screenshots and review variables

`screencapture` needs Screen Recording permission; Beam reads its own
framebuffer instead:

```sh
BEAM_SCREENSHOT=out.png BEAM_OPEN=dropdown cargo run -- --mock
```

Every `BEAM_*` variable there is. The review ones are read only when
`BEAM_SCREENSHOT` is set (`src/review.rs`):

| Variable | Meaning |
|---|---|
| `BEAM_SCREENSHOT=PATH` | Render, save a PNG of the window to PATH, quit. A review run: settings are neither read nor written, there is no single-instance lock, no updater and no audio engine, and the OS volume is simulated. |
| `BEAM_SCREENSHOT_AFTER=MS` | Delay before the capture; default 2500. |
| `BEAM_OPEN=...` | Pins a panel open, since there is no pointer to hover with: `dropdown`, `legend`, `settings` (Inputs), `settings:layout`, `settings:remote`, `settings:screensavers`, `settings:developer`, `settings:artnet` (Inputs unless developer mode is on, as with `--developer`). Any other `settings:...` opens Inputs. |
| `BEAM_CAPTURE_REFERENCE=MS` | MS after start, captures a no-signal reference of the left half's input, to check detection end to end with `--mock`. Set `BEAM_SCREENSHOT_AFTER` later than this. |
| `BEAM_ORPHANED_REFERENCES=1` | Any value. Seeds two reference sets for devices that are not connected, to show Settings > Inputs' orphan section. |
| `BEAM_SAVER_SEED=N` | Start every screensaver with seed N, for same-seed before and after screenshots. Take N from the `[Screensaver] X seed=N` line in the log. |
| `BEAM_PACING=0` | Any run: show the newest frame only, as before #66, to compare with the paced default ([ADR 0055](docs/adr/0055-pace-shown-frames.md), `src/pacing.rs`). |
| `BEAM_PBO=0` | Any run, no `BEAM_SCREENSHOT` needed: upload YUY2 without a pixel buffer object, to compare (`src/gpu_video.rs`). |
| `BEAM_MDNS_NAME`, `BEAM_MDNS_IP` | Only for the ignored test `cargo test live_mdns -- --ignored --nocapture`: the name to resolve (default `space_keyboard.local`) and the IP to expect (`src/mdns.rs`). |

## Screensavers on the GPU

eframe runs on its **glow** (OpenGL) backend, so the Electron savers' GLSL
runs unchanged apart from the `#version` line. The shaders in `shaders/` were
ported from labs-input-viewer (each file's first line says from where), and
since #10 they are Beam's own source: edit them in place.

All shaders compile a couple of seconds after start, so a saver's first
activation never stalls the picture.

## Render test: `--test-pattern --hud`

`--test-pattern[=WxH@FPS]` (default `3840x2160@60`) gives two mock inputs a
motion test pattern in YUY2, the way the cards deliver 4K. `--hud` overlays,
per half:

- line 1: the source and shown frame rates, frames skipped, the delay from
  capture to upload;
- line 2: for YUY2 inputs, what an upload costs on the UI thread (`cpu`) and
  on the GPU (`gpu`, upload + conversion + mipmaps, from a timer query), and
  the mip levels generated (`mips`, 0 near 1:1); then the UI's frame rate and
  the time spent in `ui()`.

It also logs a `[Render]` line every 5 s. Camera inputs log a `[Video]` line
every 120 frames: delivered fps, time waiting for the card, time copying.
`BEAM_PBO=0` uploads without a pixel buffer object, to compare. What each part of the pattern shows
is listed in `src/testpattern.rs`.

## Cameras on macOS

Camera permission belongs to the app that launched the process. Run from
Terminal or iTerm to get the prompt. **OBS Virtual Camera does not work**:
it only offers BGRA, which nokhwa's AVFoundation backend rejects.

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE). The third-party
code and fonts in the binaries, and their licences, are listed in
`THIRD-PARTY-LICENSES.html`, which ships in both installers; the notices for
code copied into the shaders are in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
This software is based in part on the work of the Independent JPEG Group.

Open-sourcing was approved under Jira
[OSS-107](https://schubergphilis1.atlassian.net/browse/OSS-107), filed for the
Electron Input Viewer that Beam replaces and carried over to this repository.
