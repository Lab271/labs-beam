# 0053. Ship the port as Beam, from its own repository

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-10-14 |
| **Area** | Delivery |
| **Evidence** | `LAB271/labs-input-viewer` branch `feat/egui-port` (last commit before the move: the capture-rate probe); this repo's initial commit |
| **egui verdict** | Keep (egui-only decision) |
| **egui status** | Done |

## Context

The port grew up in `input_viewer_egui/` beside the Electron app, and
sharing that repo cost more than it saved:

- **Releases:** port releases needed `egui-v*` tags and could never be
  marked "latest", because electron-updater resolves `/releases/latest`. The
  updater then had to page through the Electron releases to find its own.
- **Versioning:** the version bump had to filter commits by path, so an
  Electron fix would not bump the port.
- **Naming:** both apps were "Input Viewer", and `(egui)` was the only
  difference in the install folder, the log folder and the Start menu.

By 2026-10-13 the port covered everything the wall uses and was installed
there next to Electron.

## Decision

- **Name:** the app is **Beam**.
  - Binary `beam`, Velopack id `Beam`, bundle id `com.lab271.beam`.
  - Settings and logs in `<config>/Beam/`.
  - Review hooks `BEAM_*` (formerly `INPUT_VIEWER_*`).
- **Repository:** `LAB271/labs-beam`, public, started from the port's
  state as one initial commit. The port's history stays in labs-input-viewer.
- **Releases:** tags `v*`, normal releases (latest included). Installs update
  from here.
- **Carried over:**
  - These ADRs, unchanged apart from this one and the index. They cite the
    Electron code as `renderer.js:NNN` etc.; those paths are in
    `LAB271/labs-input-viewer`.
  - The shader extractor, which now takes a labs-input-viewer checkout as
    its argument.
- **Kept from Electron:** the settings import still reads Electron's
  `<config>/input-viewer/settings.json` on first run, so a wall moving from
  Electron to Beam keeps its layout.

## Consequences

- The Electron app and Beam can be installed, updated and rolled back
  independently on the wall; `startup.ps1` (labs-videowall-config) chooses
  which one runs.
- A wall that ran the `egui-v*` builds (InputViewerEgui) needs them
  uninstalled by hand: they update only from labs-input-viewer, which will
  publish no further `egui-v*` releases.
