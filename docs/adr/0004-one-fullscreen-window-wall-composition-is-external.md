# 0004. One borderless fullscreen window; the wall's composition is someone else's job

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2025-12-30 (3b5bd3d) |
| **Area** | Product |
| **Evidence** | `src/main/index.js:217-243, 537-548`; labs-videowall-config `startup/startup.ps1` |
| **egui verdict** | Keep |
| **egui status** | Done |

## Context

The wall is several projectors made to look like one 6000x1200 display by
NVIDIA Mosaic and Scalable Warp, which the wall's own startup script
engages before launching the app ([0006](0006-app-and-wall-setup-live-in-separate-repos.md)).

## Decision

- One window, black background, borderless on Windows and Linux
  (`hiddenInset` title bar on macOS), fullscreen on whichever display the OS
  gives it.
- No display selection, no multi-monitor logic, no kiosk mode, no
  always-on-top. Rationale for avoiding kiosk mode is not recorded.
- The operator can leave fullscreen (Esc, F, F11) and quit (Q).

## Consequences

- Entirely dependent on Mosaic. If Mosaic is not up at launch, the app is
  fullscreen on whatever single display exists -- which is why the startup
  script waits for a stable 6000x1200 desktop first.
- Nothing pins the window above other windows.

## Porting to egui

**Keep.** `ViewportCommand::Fullscreen` already backs F/F11/Esc and
`ViewportCommand::Close` backs Q. Release builds open fullscreen and
borderless (`with_fullscreen(true)`, `with_decorations(false)`); development
builds and test runs keep the 1500x500 window. `--fullscreen` and `--windowed`
override either default.

eframe applies the window state saved by the last run over the builder,
fullscreen included, so the fullscreen builder (the `window_builder` hook,
which runs after that and so wins) carries no size: egui-winit requests the
builder's size after winit went fullscreen and Windows obeys, which left a
1500x500 window on the wall while winit still reported fullscreen (#65). A
once-only check logs the result and re-enters fullscreen if the window is not
the monitor size. A fullscreen run does not persist its window state. macOS keeps
its title bar, as Electron did (`hiddenInset`).
