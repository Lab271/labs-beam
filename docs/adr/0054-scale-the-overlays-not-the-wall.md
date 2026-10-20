# 0054. Scale the overlays, not the wall

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-10-20 (#73, D8) |
| **Area** | UI |
| **Evidence** | `src/ui_scale.rs`; egui 0.36.2 `context.rs` (`set_zoom_factor`, `set_transform_layer`), `epaint` `text_shape.rs`, `egui-winit` `lib.rs`; eframe `epi_integration.rs` |
| **egui verdict** | Keep (egui-only decision) |
| **egui status** | Done |

## Context

The wall is 6000x1200 at `pixels_per_point` 1. The overlays -- the dropdown,
its tiles, the legend, the input toast, Settings -- were sized for a desk
monitor and are small from the back of the room (D8: 128x72 tiles fill the
top-left corner of a ~3000 px half). The video, the logo gap, the borders,
the split-flap board, the savers, the HUD and the FROZEN/LIVE/saver badges
are laid out in points and must not move by a pixel.

## Decision

**A scaled egui `Style` as the context's dark style, plus explicit overlay
sizes times the scale.** `ui_scale::scaled_style` multiplies fonts, spacing,
scroll bars, interaction radii and corner radii of the style eframe made, and
`Beam::apply_ui_scale` installs it with `set_style_of(Theme::Dark, ..)`
whenever the (scale, `pixels_per_point`) pair changes. It always scales the
captured base, never the current style, so it cannot compound. Nothing on the
wall reads the `Style`, so the wall is untouched; `Area`, `Modal`, combo
popups and tooltips all build from the context style, so one call covers every
overlay. Where an overlay draws with explicit sizes (tiles, panel frame,
legend, toast, the Settings layout) it multiplies them by the same scale.

Rejected, with the evidence:

- **`Context::set_zoom_factor`** changes `pixels_per_point` for everything
  (`context.rs`), so the wall, laid out in points, would double: `centerGap`,
  `borderWidth`, the badge and HUD fonts. `--window=WxH` would double too
  (`egui-winit`), eframe folds the zoom into the saved window settings, and
  `window_mode.rs` reads `pixels_per_point` as "the monitor".
- **`Context::set_transform_layer`** exists and hit-testing follows it, but
  `TextShape::transform` scales text galleys rasterised at 1x, so every label
  blurs, and it is per layer: the Modal backdrop, combo popups and tooltips are
  separate layers and would not follow.

**The scale.** `--ui-scale=N|auto` over `beamUiScale` in settings.json over
auto. Auto is the screen height in points over 1080, half as large again on a
screen at least 3:1 (read from further away), rounded to a quarter and never
below 1: the wall is 1.75, a 1080p desk 1.0. A number is clamped to
0.5-3 in settings.json and rejected outside it on the command line.

**The floors (ADR 0039)** are enforced in `scaled_style`, in physical pixels:
text never under 12 px and `interact_size` never under 44 px, whatever the
scale and `pixels_per_point`.

**Tiles** are 128x72 times the scale, and grow to fill a half that has room,
up to the 256 px width of the stills (`thumbs::THUMB_W`) and no taller than a
quarter of the screen (`tile_size`): a still is never drawn wider than it is,
so the wall at 1.75 shows 256x144 tiles, sharp. Only a scale above 2 makes
them larger than the still.

**The wall's own badges stay wall-exact**; only the input toast scales.

**Keyboard zoom is off** (`Options::zoom_with_keyboard = false`): egui's
Ctrl/Cmd +/- would zoom the whole wall. With Ctrl+0 off too, `Beam::new` calls
`set_zoom_factor(1.0)` once -- a reset of a factor egui may have saved with
its memory, not the scaling mechanism, which never touches it.

## Consequences

Settings, Control size: Auto or 1x-3x. Picking writes `beamUiScale`; nothing
is written before. The combo is off while `--ui-scale` is set. The Layout
pane scrolls when a large scale outgrows a small window.
