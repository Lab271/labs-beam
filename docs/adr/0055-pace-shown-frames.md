# 0055. Pace shown frames: a small FIFO, one repeat or drop per phase wrap

| | |
|---|---|
| **Status** | Accepted (the wall check is pending; pacing is on by default, `BEAM_PACING=0` turns it off) |
| **Date** | 2026-10-21 (#66) |
| **Area** | Signal |
| **Evidence** | `src/pacing.rs` (policy and simulator tests); `src/capture.rs` `Shared`, `newer_than`; `src/app.rs` `update_frames`; `src/render_stats.rs` |
| **egui verdict** | Keep (egui-only decision) |
| **egui status** | Done (wall check pending) |

## Context

On the wall, a run shows a drift-then-burst cycle about once a minute: a
few skipped frames and repeats close together (#66). The source and the
display run on clocks that differ by a fraction of a hertz, so the phase
between a frame arriving and the refresh that could show it slides by about
0.2 ms/s, and a whole frame period every ~83 s.

The mailbox held one frame and the UI showed the newest at each refresh. A
**skip** (two frames arrived since the last refresh) and a **repeat** (none
did) then sit at the same threshold: the arrival crossing the refresh
boundary. Arrival jitter of 1-2 ms (capture-thread wake-ups, the test
pattern's `sleep`) puts consecutive frames on either side of the boundary, so
skip+repeat pairs follow for as long as the phase is inside the jitter band:
~15 s at 0.2 ms/s and +-1.5 ms. It is dithering at one threshold, not one late
frame turning into a burst.

The `[Render]` log made it look worse. It printed every fifth report but showed
only that report's one-second `skipped`, and "in total" jumped by everything
since the previous line.

Nothing else is periodic at this rate: transitions only run on an input switch,
and `logic` has 500 ms, 2 s, 10 s and 10 min cycles (ADR 0052).

## Decision

- The capture thread keeps the last `RECENT_FRAMES = 4` frames (a `VecDeque`
  of `Arc`s under the existing mutex: one push and one pop, no new lock, no
  copy). `Stream::latest()` is the back of it and means what it always did for
  health, stills, references and the HUD. `Stream::newer_than(seq)` gives the
  paced upload its candidates, oldest first.
- `pacing::Pacer::pick(frame_nr, pending)` decides per refresh, keyed on
  egui's `cumulative_frame_nr()` (a second `ui()` pass in the same frame
  holds; a clock would get two passes under 1 ms apart wrong):

  | Pending | Action |
  |---|---|
  | none | repeat the picture |
  | 1 or 2 | show the oldest (one frame of slack absorbs jitter) |
  | 3 | show the oldest; after `DROP_AFTER = 30` such refreshes, drop one |
  | 4 or more (a hitch) | show `pending - 2`, one in reserve; counted as skips |

  The repeat threshold (0) and the drop threshold (3, held for 30 refreshes)
  are a frame period of drift apart. Each correction moves the latency by one
  period and the next needs another period of drift: **one repeat or one
  drop per wrap**.
- `RECENT_FRAMES = 4`, not 3: `a_ui_stall_recovers_within_two_frames` blocks
  `ui()` for 100 ms and requires the shown frame to be under two periods old
  within five refreshes. With three frames kept the stall leaves three
  pending, which the policy treats as a surplus for 30 refreshes, so the age
  stays above two periods; four lets it catch up (`Show(pending - 2)`).
- **Pacing only works when `ui()` runs once per refresh.** Faster (120 passes a
  second on a 60 Hz display) and `Hold` never fires, the slack drains and the
  result is newest-only; slower (30 or 50 Hz) and frames are shown in an
  uneven 1,3,1,3 cadence with 1.5 frames of added latency. So every second
  `pacing::Gate` compares the median `ui()` interval with the OS-reported
  refresh period (else the source's frame interval): on within 3%, off beyond
  8%, and only after three judgements in a row agree. Intervals over 1.5
  periods (an idle `ui()` waiting for an arrival) are left out of the median
  unless they are most of the samples, so a mix of one- and two-period
  intervals does not flap. When off, **pacing is turned off** (newest-only) and
  `[Render] pacing off: ui runs at X Hz, display Y Hz` (or `source Y fps
  (display rate unknown)`) is logged; `pacing on` when it fits again. With
  `BEAM_PACING=0` the gate is not consulted (`pacing_active`).
- **A leftover frame asks for an immediate repaint.** On the wall `ui()` runs
  when a frame arrives, and otherwise every 500 ms. With a frame left over and
  the next arrival just after the next refresh, a delayed repaint request
  (tried: 50 ms) leaves that refresh without a pass: a repeat, a growing
  backlog, and newest-only results (586 skips against 0 in the request-driven
  simulation). `LEFTOVER_REPAINT_MS = 0`, and the simulator takes the
  constant.
- `repeated` is counted per stats window, from time: `round(window / refresh
  period)` less the frames shown in it (reported period, else the measured
  `ui()` interval). Not per `ui()` pass: with an idle `ui()` a pass arrives
  with the frame, and cannot tell a repeat from a refresh. A 44 fps source on
  a 60 Hz display repeats about 16 refreshes a second; that is expected, not a
  fault. A window with nothing shown (frozen, covered) counts none.
- The cost is 0-2 frames (0-33 ms) of extra latency, and up to three more
  pooled frame buffers per card (about 50 MB at 4K YUY2).
- `[Render]` reports repeated and dropped, and its line sums the last 5 s
  (skipped, repeated, dropped, delay min-max, the median `ui()` interval), so a
  burst cannot hide in a counter. `logic` logs the OS-reported refresh rate
  every 10 s, once and on change, to compare with the measured interval.
- `BEAM_PACING=0` shows the newest frame only, as before, for an A/B on the
  wall (the `BEAM_PBO` pattern).

## Consequences

- `pacing.rs` has a deterministic simulator. At the wall's 59.988 Hz source
  against a 60 Hz display with +-1.5 ms jitter, over 300 s, the one-slot
  mailbox makes 594 skips and 598 repeats (82 in the worst 5 s window); the
  pacer makes 4 repeats. 59.94 against 60 Hz: 18 repeats, no skips. 60 against
  59.94 Hz: 17 drops, no repeats.
- The simulator is a model, with arrival jitter and drift, not a measurement.
  It also runs a case with `ui()` passes +-1 ms off their refresh and 0.2%
  of refreshes missed (a missed refresh leaves a frame unconsumed, so each
  costs one drop or skip later; never more than one per miss). The model's
  newest-only burst (82 skips in the worst 5 s) is larger than what the wall
  measured (10-17), so its jitter is probably too wide or too uniform. **The
  wall run, with `BEAM_PACING=0` as the control, is the real proof.**
- Open: whether 0-33 ms of added latency is acceptable. Exact DWM vsync phase
  (`DwmGetCompositionTimingInfo`) would need another `windows` crate feature
  and is left as a follow-up.

## Porting to egui

N/A: Electron's `<video>` was paced by Chromium's compositor.
