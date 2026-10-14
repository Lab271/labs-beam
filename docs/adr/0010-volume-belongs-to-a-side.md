# 0010. Volume belongs to a side; the OS volume is shown and set directly

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-01-24 (#25, 6caf489); 2026-08-25 (#283); 2026-10-14 (Beam #11) |
| **Area** | Capture |
| **Evidence** | `renderer.js:1329-1404` (gain node per side), `:1436-1489` (polling), `buildPickerVolume` :2885; `src/main/index.js:682-795`; USER_GUIDE |
| **egui verdict** | Adapt |
| **egui status** | Done |

## Context

Each half has a volume slider in its picker, and the capsule has an output
volume control. The OS volume was read by shelling out: AppleScript on
macOS, PowerShell compiling an inline C# `IAudioEndpointVolume` interop on
Windows, every 2 s for the app's life. PID churn on the wall confirmed it
(#283).

## Decision

- `<video>` elements are muted; audio goes MediaStreamSource -> GainNode ->
  destination, one per side. Volume 0..1 per side, persisted as
  `leftVolume` / `rightVolume`. It belongs to the half, "so it stays put
  when you switch inputs" (USER_GUIDE). A both-halves picker sets both.
- OS master volume is polled every 2 s **only while the dropdown is open**,
  once at startup, with a 30 s safety stop (#283).

## Consequences

The volume UI is accurate only while visible, which is the only time it
matters.

## Porting to egui

**Adapt.** Keep per-side volume and the OS volume control as product
behaviour. Replace the shell-out with WASAPI (`windows` crate) and CoreAudio
calls; the polling concern disappears, since a native read costs
microseconds. Keep `leftVolume` / `rightVolume` and `systemVolume` in
`settings.json`.

Prototype: **done** (`src/audio.rs`, `src/os_volume.rs`).

- Each wall picker has its half's volume slider, a "Both halves" picker
  sets both, and the capsule has Output volume, as dropdown 2b
  ([0033](0033-controls-laid-over-the-wall.md)). The speaker button mutes
  by setting 0 and restores the previous level; there is no separate mute
  state. Persisted as `leftVolume` / `rightVolume` (0..1, default 1, the
  renderer's defaults since main sets none, E7).
- **Gain rule.** One capture per device, not per side, so a device's gain
  is the **largest** volume among the audible halves showing it (times
  Beam's own output gain, which is unity whenever the OS applies the Output
  level; see below). Dual: both halves audible; single: only the left. Max, not
  sum: a sum is E12's double level; not average: turning one copy down must
  not quiet the other half. All audible devices are mixed into the default
  output device (which cpal follows when the default changes).
- **Output is the OS master volume** of the default output device, as in
  Electron: WASAPI `IAudioEndpointVolume` on Windows, the default device's
  virtual main volume through CoreAudio on macOS, both looked up afresh on
  every call so a change of default device is followed. The calls run on
  their own thread, coalescing a drag into its latest value.
  - **The OS owns the value.** It is read at startup and every second while
    the controls are open, so a change made outside Beam (the Windows mixer,
    a volume key) shows. A saved level is never applied at startup: the OS
    keeps its own, and re-applying ours would undo outside changes.
    `systemVolume` (0-100) records what Beam last set, as Electron's did.
  - **OS mute** shows as 0%, and the speaker button restores the OS level;
    setting a level above 0 clears the mute.
  - **Beam's own gain is unity** while the OS applies the level, so nothing
    is attenuated twice. The prototype's app-level `outputVolume` is gone
    (an existing key is kept untouched in settings.json).
  - **Test runs never touch the OS** (`--mock`, `--test-pattern`,
    `BEAM_SCREENSHOT`): the slider drives an in-memory stand-in applied as
    Beam's own gain, so the mock tones still follow it. Where there is no OS
    volume to set (no default output, or a device without a volume control)
    the slider falls back to Beam's own gain for that run, from 100%.
- The mixed level is logged (`[Audio] output rms ... dBFS`) every 5 s in
  mock and `--hud` runs and every 10 min otherwise, so a gain can be
  checked from the log.
