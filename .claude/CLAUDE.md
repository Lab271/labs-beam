# Beam

A native Rust/egui app that shows the Lab271 video wall's capture inputs:
two halves on a 6000x1200 wall, a split-flap board and screensavers when
nothing is plugged in. It is a rewrite of the Electron Input Viewer
(`LAB271/labs-input-viewer`). [README](../README.md) for the features;
[docs/adr](../docs/adr/README.md) for why things are the way they are.
**Read the ADR before changing a behaviour it covers.** Most of them record an
incident.

## Commands

```bash
cargo test                                   # ~730 tests, no GPU needed
cargo clippy --all-targets -- -D warnings    # CI fails on any warning
cargo run --release -- --mock=2 --hud        # two synthetic inputs, no hardware
BEAM_SCREENSHOT=/tmp/x.png BEAM_OPEN=settings cargo run --release -- --mock=2
```

`BEAM_SCREENSHOT` is how to look at the UI without a screen-recording
permission: the app renders, saves its own framebuffer, and quits. On macOS
the first run after a rebuild sometimes never produces the PNG; run it again.

## Things worth not re-learning

- **glow, not wgpu.** The screensavers are the Electron app's GLSL, and the
  glow (OpenGL 3.3) backend runs it unchanged apart from `#version`. Paint
  callbacks must disable the scissor test; egui leaves it on.
- **Work that must not stop goes in `App::logic`** (ADR 0052). `ui()` stops
  being called while the window is covered or minimised; health checks,
  reopens, detection and Art-Net would stop with it.
- **YUY2 is converted on the GPU** (`gpu_video.rs`). The wall's cards offer
  4K only as YUY2, and converting it on one CPU core took ~49 ms a frame.
- **Never touch the video path for side work.** Reference detection, audio,
  Art-Net: own threads, frames held by `Arc`, no locks shared with capture.
- **Test runs never write settings** (`--mock`, `--test-pattern`, any
  `BEAM_SCREENSHOT` run) and skip the single-instance lock.
- **Two cards at once cap at ~44 fps each** on the wall. That is below
  Beam: `examples/capture_rate.rs` gets the same from two processes. One
  card does 60.
- **The nokhwa Windows bindings are vendored and patched**
  (`vendor/nokhwa-bindings-windows`, see its `PATCHED.md`): stock nokhwa
  picked a 13 fps format on the Elgato cards.
- **A fullscreen `ViewportBuilder` must not carry an inner size:** on Windows it
  shrinks the fullscreen window and winit still reports fullscreen (#65).
- **Settings use the Electron app's keys**, and the Electron file is imported
  on first run. New keys are camelCase and must not collide with Electron's.

## The wall

Windows 11. Two Elgato 4K60 Pro MK.2 cards (PCIe x4 Gen2 each, separate
root ports), NVIDIA RTX PRO 4000. The SSH login and the user are in
`LAB271/labs-videowall-config` (private), in `acceptance/beam.md`. Its startup
script is there too.

- **Paths:** Beam installs to `%LocalAppData%\Beam`; settings and logs are
  in `%APPDATA%\Beam`.
- **Running things on the wall:** do it in the console session, through a
  scheduled task. An app started over SSH runs without a desktop. The wall
  tests close Electron first and always restart it.

## GitHub

- Pin every action to a full commit SHA.
- Open a PR rather than pushing to `main`. CI runs on PRs to `main` and on
  `main` (macOS + Windows). A PR that touches packaging (`packaging/`,
  `release.yml`, `build.rs`, `Cargo.toml`/`Cargo.lock`) also gets an
  installer build.
- Releases: `gh workflow run release.yml -f publish=true`, from `main`.
  Tags `v*`; the version comes from the commits.

## Commit convention

[Conventional Commits](https://www.conventionalcommits.org/), which drive the
version:

| Prefix | Bump |
|---|---|
| `feat:` | minor |
| `fix:`, `perf:`, `refactor:`, `build:`, `ci:` | patch |
| `docs:`, `style:`, `test:`, `chore:` | none |
| `feat!:` or `BREAKING CHANGE` | major |
