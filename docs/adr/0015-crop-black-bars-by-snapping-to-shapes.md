# 0015. Crop the card's black bars by snapping to known shapes

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-10-01 (PR #314); #321, #326 (2026-10-02); #329 (2026-10-03) |
| **Area** | Signal |
| **Evidence** | `content-box.js`; `renderer.js:1081-1127`; open: #316 (parked), #340 |
| **egui verdict** | Keep, and reconsider the source |
| **egui status** | Partial |

## Context

The Elgato 4K60 Pro MK.2 always delivers 3840x2160 (measured 2026-10-01:
`left stream: 3840x2160`). A source of another shape arrives fitted inside
it with pure black around it. A laptop at 3840x768 -- the wall's own 5:1 --
arrives as a band a third of the frame tall, and single view showed a 16:9
frame in the middle of a 5:1 wall.

A 96x54 thumbnail could not tell "dual half" (2.433:1) from 21:9 (2.370:1);
both measured 2.400. A mirrored Mac matched nothing until "MacBook" (1.542)
was added.

## Decision

- Measure on a 384x216 thumbnail every 2 s, shared with the health check
  ([0012](0012-judge-health-by-counting-frames.md)).
- A pixel is bar if luma <= 10; a row or column is picture if > 2% of it is
  above that. Bars must be symmetric within 4%.
- **Snap, never crop to the measurement.** The shape must be within 6% of
  one of `SHAPES` (5:1, 32:9, dual half, 21:9, 2:1, 16:9, 16:10, MacBook,
  3:2, 4:3, 5:4). One-axis bars get the exact centred crop; bars on both
  axes (a windowbox) get the shape's box, rounded down so picture is never
  cut.
- Change only after **3 identical results** (~6 s), 1% jitter tolerated.
  Undecidable samples are ignored. Reset on every new stream. An all-black
  or unmatched frame changes nothing -- which is what keeps a dark slide
  from being cropped.
- Applied as CSS `object-view-box`; `cropLetterbox: false` disables it.

## Consequences

- `drawImage` reads the full decoded frame whatever the crop shows, so
  detection keeps seeing the bars after cropping.
- **Known failures:** a false crop on dark content (#316, parked), and on
  2026-10-05 a mirrored MacBook cropped **into** the picture on the wall
  (undiagnosed; its `[Crop]` log lines are still needed).

## Porting to egui

**Keep** the maths (pure, unit tested) and the snapping rules. The crop
becomes UV coordinates on the textured quad -- a one-line change in the
paint call, and the freeze path gets it for free
([0017](0017-freeze-shows-the-live-picture.md)).

**Reconsider the source:** #340 proposes asking the Elgato driver for the
source resolution instead of inferring it from black bars. That is a KS
property query, hard from Electron and ordinary from Rust. Check first that
the query works while the app holds the card ([0006](0006-app-and-wall-setup-live-in-separate-repos.md)).

**Detection is ported** (`crop.rs`, wired in `app.rs`). Reading the source resolution from the driver is #40.

**Saved boxes (#42).** Automatic crops to whatever snaps, so a dark slide with a lopsided title can still be cropped (the known failure above). Each input now has a mode, `beamCropMode`: `off`, `saved` or `automatic`. **Saved boxes is the default** for every input, so an unset key behaves as `saved`; `cropLetterbox: false` still means Off everywhere. Both `beamCropMode` and `beamCropBoxes` are kept as JSON, written back as found, and absent until used (ADR 0041).

- Boxes are insets in percent of the frame. 5:1 and 16:10 are built in, fixed, never stored. Others are saved per input with "Save current black box" (Settings > Inputs), only for a known, snapped shape and not twice.
- **Enter** a box after 3 samples whose bars match it within 1.5% per side (about 3 of the 216 thumbnail rows). **Leave** it only after 3 samples with picture *outside* the box (2% rule, the row or column just beyond the edge skipped for the downscale blend), going to the box the bars match, else none. Black sides or a dark slide *inside* the box never move it. A uniform frame says nothing. Changing mode or a new stream resets.
- Every change is logged as `[Crop] ... 5:1 -> 16:10 (picture outside the 5:1 box, matches saved 16:10 box)`.
- The built-in boxes assume a 16:9 frame, which the wall's cards always deliver; a saved box is relative to whatever frame it was saved from.
- Automatic is unchanged. Detection stays in the health sample in `logic` (ADR 0052).

**Fixed views (2026-12-02).** Saved boxes still have to *enter* a box from uncropped, and a dark slide whose content fills a box's shape edge to edge can still take it there. For the presenter's card the operator can skip detection altogether: "Show as two inputs, 5:1 and 16:10" in Settings > Inputs (`beamFixedViews` on the input, `view.rs`). The pickers and number keys then offer that input twice, "Presenter 5:1" and "Presenter 16:10", and whoever picks one picks the shape:

- The crop is the view's centred box in the frame (`View::inset`, from the texture's own size), drawn in place of the tracker's. Nothing is detected for it; the Cropping mode is hidden while the switch is on.
- Still one capture session per card ([0008](0008-one-capture-session-per-device.md)). The view belongs to the half, like volume ([0010](0010-volume-belongs-to-a-side.md)): each half keeps its own, saved as `beamLeftView` / `beamRightView` (`"5:1"`, `"16:10"`), and a half on a split input always has one, 5:1 unless another was picked.
- A split input takes two number keys in a row, 5:1 first. Switching view on the same input dips like switching input ([0037](0037-transitions-are-interruptible-dips.md)).
- The laptop tip ([0016](0016-laptop-resolution-hint-off-by-default.md)) is never shown for a fixed view: the shape was chosen, not guessed.

**The card reports the source (#40, 2026-12-02).** The wall's 4K60 Pro MK.2 cards are YUAN SC0710s, and their driver answers a vendor KS property set, `{D1E5209F-68FD-4529-BEE0-5E7A1F479226}` (Elgato's `PROPSETID_4K60PROMK2_CUSTOM_PROP`). Property 210 is the source resolution, height in the low 16 bits and width in the high 16; 208 is the frame rate. Probed read-only on the wall while Electron streamed: 1920x1080, 1920x1200, and 3840x768 from a laptop.

- `card_source.rs` asks every open SC0710 input (PCI `ven_12ab&dev_0710` in its id) every 2 s, from its own thread on the card's DirectShow filter, `KSPROPERTY_TYPE_GET` only. Media Foundation's link and DirectShow's path are matched by the device part, without the interface class. Windows only; other systems and other cards report nothing.
- Precedence when painting: a fixed view (above), then **the reported source, fitted into the frame exactly** (`view::fit_inset`), then the input's crop mode. Off still means off. Bar detection keeps running underneath, so it takes over the moment a card stops answering.
- An answer outside 320-8192 x 200-4320 is no answer. What property 210 reads with **no signal** is not yet measured; it is assumed to fall outside that range.
- Every change is logged: `[Crop] Game Capture 4K60 Pro MK.2: the card reports 3840x768 (was 1920x1200)`. Settings > Inputs says "Cropping: to the source, 3840 x 768, as the card reports it".
- A Mac mirroring its 1.54:1 screen into a wider mode still has macOS's own black sides inside what it sends: the card only knows the mode, so that windowbox is not cropped.
