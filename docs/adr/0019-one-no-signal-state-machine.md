# 0019. One no-signal state machine per side, with a downtime clock

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-08-21 (#154, PR #270); #248 (2026-08-19) |
| **Area** | Signal |
| **Evidence** | `renderer.js:1663-1702` (`showNoSignal` / `hideNoSignal`), `:1510-1660` (boards, `formatDowntime`, `boardShouldRun`), `:1718-1757` (screensaver trigger) |
| **egui verdict** | Keep |
| **egui status** | Partial |

## Context

Many paths can make a side go dark: a detection verdict, a failed open, a
disabled input, a missing device, a failed enumeration. Each used to manage
the overlay itself.

## Decision

- `showNoSignal(side)` is idempotent and stamps `noSignalSince` only on the
  transition, so a mirrored twin side does not reset the clock.
  `hideNoSignal(side)` clears it and stops the board.
- **`--no-signal` is enforced in exactly one place:** `hideNoSignal()`
  returns early. Every path that would clear the overlay goes through it,
  so one guard covers all of them; pushing the check out to callers is how
  one gets missed ([0042](0042-test-mode-flags.md)).
- The board shows `<INPUT NAME> / NO SIGNAL / DOWN mm:ss` -- `DOWN hH mmM`
  past an hour, `DOWN dD hhH` past a day -- refreshed every 5 s.
- The board runs only while its side is dark and no screensaver covers it.
- The screensaver starts after 5 min with every visible side dark
  ([0023](0023-start-after-5-min-rotate-every-10.md)).

## Consequences

A disabled input and a failed open show the same board.

## Porting to egui

**Keep.** Prototype: `side_no_signal(i)` is the single seam -- forced, no
input, a missing or disabled device, or a device that cannot be opened --
and `board_since` is the per-side clock. As in Electron, a dark, stalled or
frameless stream does **not** put the board up; it is reopened and stays
black meanwhile. Only reference detection
([0014](0014-detect-no-signal-against-references.md)) turns a live-but-dark
card into the board -- so without it, a wall whose cards are dark at night
shows black, never the board or a screensaver. That is today's Electron
behaviour on the wall too, and a reason to settle D1 in
[open-questions.md](open-questions.md).
The DOWN row is done: `down_since` is stamped in `logic` on the transition
into no-signal and never restarted while dark, so it counts while the window
is covered; it is separate from `board_since` (the flip animation). The clock
ticks every second, where Electron updated every 5-9 s. A side with no input
shows "NO INPUT / NO SIGNAL / DOWN ...". Missing: keeping the clock across a
twin side (moot with one session per device).

A card another program holds (#75) is a fourth way in: the capture thread fails
with a Media Foundation HRESULT such as 0xC00D3704, `in_use::classify` names it,
and the half shows "IN USE" with its own caption instead of "NO SIGNAL". The
reopen schedule is unchanged; the log gets one `[Video]` line per episode, not
per retry (the `[Health]` lines still carry the raw error each attempt, ADR
0044). The episode ends at the first frame, or when an attempt opens but
delivers nothing. 0xC00D3704 can also come from Beam's own stuck handle (a
thumbnail close that gave up), so the wording is a best guess that is right on
a wall where Electron runs beside Beam.

The program is named when it can be (#78). On the first in-use failure of an
episode, `consent_store` reads (read-only, `KEY_READ`) the HKCU
`CapabilityAccessManager\ConsentStore\webcam` entries, where Windows writes
`LastUsedTimeStop = 0` while a program has a camera open. Settings says "In use
by Input Viewer.exe. Retrying." and the one `[Video]` line carries the name;
several programs read "A or B". The board text stays as it is. The store is per
program, not per device, so Beam itself is named only when it is the sole
holder and no other card of its own is streaming. The lookup runs once per
episode in `logic`, never on the capture thread, and Beam never stops the
program it names (the startup script does that, ADR 0006).
