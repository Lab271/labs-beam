# 0056. Capture DeckLink inputs through the DeckLink API, not Media Foundation

| | |
|---|---|
| **Status** | Accepted (the wall check with a 3840x2160 source is pending) |
| **Date** | 2026-12-04 (#110) |
| **Area** | Signal |
| **Evidence** | `src/capture/decklink.rs`; `src/decklink_sdk.rs`; `examples/capture_rate.rs` `--formats`, `--dshow`, `--decklink`; `src/audio/pairing.rs` rule 4 |
| **egui verdict** | Keep (egui-only decision) |
| **egui status** | Done (wall check pending) |

## Context

The wall has a Blackmagic DeckLink 8K Pro next to the two Elgato cards: four
SDI inputs, Desktop Video 16.6. Windows lists each as a WDM device,
`Blackmagic WDM Capture` to `(4)`. Beam could open none of them. Probed on
the wall on 2026-12-04:

- **Media Foundation** cannot even create the source: `ActivateObject`
  fails with `MF_E_INVALIDMEDIATYPE` (`0xC00D36B4`), before a format is
  chosen. No nokhwa patch can fix that.
- **DirectShow** opens it and offers 196 modes per input, from 720x486 to
  3840x2160, as UYVY/HDYC, v210, ARGB32 and r210. The card delivers only the
  mode the source actually sends; any other is black. The Electron app
  (Chromium, which falls back to DirectShow) asks for 1080p, so a laptop at
  1080p showed and a laptop at 3840x2160 did not.
- **The DeckLink API** (`DeckLinkAPI64.dll`, registered by Desktop Video)
  lists the four inputs as "DeckLink 8K Pro (1)" to "(4)", sub-devices 0
  to 3, all with input format detection. A capture from it delivered 60
  frames a second (flagged "no input source" without a signal) and 48 kHz
  audio, even from an SSH session.

## Decision

A DeckLink input keeps its WDM device id, so settings, pickers, health and
the halves treat it like any other input, but its frames come from the
DeckLink API:

- The id ends in `decklinkcaptureN`; the API input with sub-device index N-1
  is the same input.
- Capture starts in any mode with format detection on. On the first frame
  the card reports the source's mode and Beam switches to it, and again
  whenever the source changes; each switch is logged as `[Video] ...: the
  source is WxH @ fps`.
- Frames are 8-bit YUV (UYVY), swapped into YUY2 while they are copied out of
  the card's buffer, which happens anyway, and take the same GPU conversion
  as the Elgato's frames. An RGB source arrives as BGRA and is converted to
  RGBA on the CPU.
- A frame without a source is black and is published like the dark frames
  an Elgato shows with nothing plugged in, so health reads no signal the
  usual way. No frames at all for 5 s ends the stream, and health reopens it.
- The picture is the source's own size: there is no box to crop to, unlike
  the Elgato's 3840x2160 frame (ADR 0015, #40). The fixed 5:1 and 16:10 views
  still cut a 5:1 slide out of a 3840x2160 laptop picture.
- Audio stays on the WASAPI endpoint, paired by the driver's number:
  `Line In (Blackmagic DeckLink 8K Pro (N) Audio)` with `decklinkcaptureN`
  (ADR 0009; rule 4 in `src/audio/pairing.rs`).

The interfaces are written out by hand from the SDK 12.0 IDL, only the
methods up to the last one used, in IDL order (a COM vtable is positional).
Blackmagic's SDK licence allows it, and Desktop Video keeps answering older
interface ids.

## Consequences

- **SDI carries only standard formats.** A laptop at 3840x768 cannot reach
  the DeckLink at all: the HDMI-to-SDI converter passes 720p, 1080i/p and
  2160p and nothing else. For the wall's 5:1, the laptop sends 3840x2160 and
  the fixed 5:1 view cuts the band out. The Elgato inputs take 3840x768
  directly.
- Another program capturing the same input makes the start fail; the error
  is reported like any other open failure.
- Windows only. Elsewhere a DeckLink id cannot occur.
- If the WASAPI `Line In` turns out not to play while the API captures the
  input, the API's own audio (already delivered with each frame) is the
  fallback.
