# 0032. Input thumbnails are snapshots, swept one stream at a time

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-08-20 (#242 decision, PR #265, 10b6fd2) |
| **Area** | UI |
| **Evidence** | `input-thumbnails.js` (`FRAME_TIMEOUT_MS = 2500`, 256x144 JPEG q0.72); `styles.css:34`; #242, #261 |
| **egui verdict** | Keep |
| **egui status** | Done |

## Context

Operators wanted to see what each input carries before switching. Live
previews would have meant holding N streams -- the #261 refactor, closed
unbuilt ([0003](0003-model-the-wall-as-two-halves.md)). The first layout used
full-width tiles and measured 292x164 each, 1166 px of content against a
640 px cap.

## Decision

- An input already on screen is snapshotted from its live picture: no
  stream, no negotiation.
- Any other input gets a temporary capture, released the moment a frame is
  drawn. **At most one extra stream at a time**; the sweep is sequential and
  rows fill in as stills land. A second sweep while one runs is ignored.
- A device that never presents a frame times out at 2500 ms and stays a
  placeholder -- as does an exclusive-access device. **A failed capture is a
  normal outcome, not an error.**
- Stills are cached by device id, so re-opening shows the last one
  immediately while a fresh sweep replaces it. Staleness is accepted: no
  refresh timer.
- Tiles are a fixed 128x72 with the name underneath; the strip scrolls
  sideways. Thumbnails use cover (the tile is not the wall).
- Mock inputs take their own branch, or the feature would be untestable in
  test mode.

## Consequences

2500 ms is a guess, never verified on real cards.

## Porting to egui

**Keep.** Prototype: 128x72 tiles from a cache of the last frame each device
showed on screen (`stills`), so on-screen inputs are right and others show
"no preview" until they have been seen.

**Done.** When the controls open, `src/thumbs.rs` sweeps the enabled inputs
with no slot, one at a time: open the device, take one frame, sample it down
to a 256x144 cover still (the 256x144 destination pixels only, never the
whole frame; YUY2 is read in place), and stop the stream. Run from
`App::logic` ([0052](0052-run-background-work-in-app-logic.md)), off the
video path, never opening audio, never writing settings.

- At most one extra stream, a stopping one included. A device is not opened
  again until its capture thread has ended and the 500 ms release gap has
  passed ([0013](0013-reopen-by-releasing-the-device-with-two-backoffs.md)),
  which also holds after a slot closes it: the slot's stream is stopped and
  kept by the sweep (`close_for_wall`) until its thread has ended.
- If the wall wants a device the sweep holds, `sync_streams` stops the
  temporary stream and opens the slot on a later tick, once it is closed
  ([0008](0008-one-capture-session-per-device.md)); the device is never open
  twice.
- The sweep never takes a device the wall wants: `sync_streams` records the
  wanted set each tick, and both the request and the sweep skip it, so a
  wanted device still inside its release gap is not grabbed. Both run on one
  clock reading per `logic` tick.
- Behaviour change on the wall's path: every slot close now delays opening
  that device again until its capture thread has ended plus 500 ms, with or
  without a sweep (see
  [0013](0013-reopen-by-releasing-the-device-with-two-backoffs.md)). The
  stopped stream moves to the sweep's `wall_closing` list, not `closing`, so
  it never blocks the sweep's other devices. The health reopen follows the
  same rule (#34).
- A second request while a sweep runs is ignored, not queued. Timeout 2500 ms;
  a thread still running 5 s after its stop is given up with a warning.
- A failed open is a normal outcome (logged at info), though `Stream::open`
  still logs it at error level.
- Not under `--no-signal`. Mock inputs use the same path.
