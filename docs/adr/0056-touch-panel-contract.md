# 0056. Let an external touch panel pick inputs and Dual/Single, by Beam polling it

| | |
|---|---|
| **Status** | Proposed |
| **Date** | 2026-10-22 (owner's decisions on #72) |
| **Area** | UI |
| **Evidence** | #72; [0040](0040-remote-keyboard.md) (the precedent for a LAN ESP32), [0030](0030-art-net-reactive-lighting.md) (network I/O and developer gating); `src/developer.rs` `GATED` |
| **egui verdict** | Keep (egui-only decision) |
| **egui status** | Not started |

## Context

Presenters and operators pick inputs today with the controls laid over the
wall ([0033](0033-controls-laid-over-the-wall.md)) or the number keys, which
both need a pointer or keyboard at the wall PC. On a 6000x1200 wall seen from
a distance the controls are small. #72 asks for an ESP32 with a touchscreen
at the presenter booth that shows the inputs and a Dual/Single switch.

The remote keyboard ([0040](0040-remote-keyboard.md)) set the pattern: an
ESP32 on the LAN, a `.local` name, an `X-API-Key` header, plain HTTP, off by
default. Art-Net ([0030](0030-art-net-reactive-lighting.md)) set the other:
network I/O on its own worker thread, driven from `App::logic`
([0052](0052-run-background-work-in-app-logic.md)), gated behind developer
mode while it is unconfirmed on the wall.

The wall PC has no listening sockets today, and a panel that is off,
unplugged or hung is a normal state there, not an error.

This ADR is written before any code, so the panel firmware and Beam can be
built against one contract.

## Decision

### Shape

- **Beam is an HTTP client; the panel is the server.** Beam polls the
  panel. Beam opens no listening socket on the wall. Cost: up to one poll
  interval of latency, which the numbers below keep inside the issue's
  acceptance.
- **v1 scope: input pick and Dual/Single only.** See "Out of scope".
- **Firmware lives in a new repo, `labs-wall-panel`**
  ([0006](0006-app-and-wall-setup-live-in-separate-repos.md): setup lives
  apart from the app). Beam's repo holds this contract and a loopback
  stand-in device for tests, never firmware.
- **Gated behind developer mode while new**, like Art-Net: a new
  `Feature::Panel` in `developer::GATED` (label "Touch panel"), and a
  `developer::panel_config(settings, flag)` that forces `enabled` off unless
  developer mode allows it. A stale `beamPanelEnabled` is inert with
  developer mode off, and switching developer mode off stops the worker.
  Lifting the gate is a later edit to this ADR, once the wall confirms it.

### Settings

Three keys, camelCase and `beam`-prefixed, so they cannot collide with the
Electron app's file ([0041](0041-settings-json.md)):

| Key | Type | Default |
|---|---|---|
| `beamPanelEnabled` | bool | unset = off |
| `beamPanelUrl` | string | unset |
| `beamPanelKey` | string | unset |

- All three are `Option`s with `skip_serializing_if`: **an unset key is
  never written**, so a Beam that never touched the panel leaves the file as
  it found it. Read leniently, like the `artnet*` keys, so a mistyped value
  cannot get the file moved aside.
- The URL follows [0040](0040-remote-keyboard.md)'s rule: a bare host gets
  `.local` before the scheme is added; `http` or `https` only; **a URL with
  user information (`user:pass@`) is rejected**, so a key is never pasted into
  the URL. **A query or fragment is rejected too**, so a pasted `?key=...`
  can never reach a log line. Logs and status lines print the origin
  (scheme, host, port) only. The `.local` fallback (OS resolver 1 s, then
  `mdns.rs`) is shared with the remote keyboard, not copied. Panels should
  use a valid host label (`wall-panel.local`, no underscore), per the lesson
  in 0040.
- **An empty or unset key, or an unset URL, means the worker does not
  start**, as the remote keyboard skips a press with no key. The status line
  says what is missing.
- The key is masked in Settings with Show/Hide. It is stored in plain text,
  like 0040's key, with the same consequence.
- Like Art-Net's, the panel's Settings pane is hidden while developer mode
  is off (the nav lists only what `GATED` allows), so it has no "developer
  mode is off" status.
- `--panel-url=URL` turns the panel on for a mock or review run and implies
  `--developer`, like `--artnet-url` ([0042](0042-test-mode-flags.md)); it is
  honoured only in test runs, which never write settings
  ([0041](0041-settings-json.md)). **The key is never a flag** (argv is
  visible in process lists): a test run reads it from the environment
  variable `BEAM_PANEL_KEY` (only `--panel-url` runs read it). Unit tests
  pass the key as a parameter and never touch the environment.

### Transport

All requests carry `X-API-Key: <key>`. **The key is only ever a header:**
never in the URL or query string, never in a log line, the HUD, the status
line or a screenshot (masked). Beam follows no redirects, so a redirect
cannot carry the key to another host: ureq follows up to 10 by default, so
the client is built with `max_redirects(0)` (and a redirect answer is a
failure).

The panel serves, on port 80 (or the URL's port):

| Request | Who | Auth | Answer |
|---|---|---|---|
| `GET /` | anyone | none | a status page (like the keyboard firmware) |
| `GET /state` | Beam | key | `200` JSON below |
| `PUT /inputs` | Beam | key | `204`; `400` for a body it cannot use |

A missing or wrong key is `401` on `/state` and `/inputs`. Bodies are
`application/json`, UTF-8, at most 4 KiB; Beam rejects a larger response.
Unknown fields are ignored on both sides. Every body carries `"v": 1`; a
reply with another `v` is a failure with its own status text ("panel speaks
protocol N").

#### `GET /state` -- what the panel wants

```json
{ "v": 1, "epoch": 3141592, "seq": 44,
  "touched": { "left":  { "seq": 43, "age_ms": 900 },
               "right": { "seq": 44, "age_ms": 180 } },
  "layout": "dual", "left": "<input id>", "right": "<input id>" }
```

- `epoch` is a number the panel picks at random each time it boots. `seq` is
  a counter that **increments on every touch** (the newest touch's number)
  and starts at 0 after boot. The pair detects a panel reboot. `epoch` and
  `touched` are additions to the issue's sketch.
- `touched` has an entry for each of `"layout"`, `"left"`, `"right"` that a
  touch has changed and no `PUT` has acknowledged yet. Each entry holds
  **the `seq` of the last touch of that field** and **its `age_ms`**: the
  time since that touch, by the panel's own clock (saturating at 60000). The
  panel drops an entry when a `PUT` arrives with `seq_applied >=` that
  entry's `seq`. Beam applies **only the touched fields**, each only if its
  own `seq` is newer than what Beam has consumed; the other fields are the
  panel's stale copy of what it was last told and are ignored. Per-field
  `age_ms` lets Beam tell a fresh tap from a stale one after an outage, field
  by field (see the handshake).
- `layout` is `"dual"` or `"single"`. `left` and `right` are ids from the
  last `PUT /inputs`. **Before its first `PUT` the panel sends `null` for
  `left` and `right`** (not an empty string), and Beam ignores `null`
  fields.
- **Ids from the panel are validated before they are logged or looked up:**
  at most 16 printable ASCII characters (0x20-0x7E). A reply with any other
  id is rejected as malformed (status "panel sent a bad reply"), like any
  other parse failure; no byte of it reaches the log.
- The fields are the panel's desired state, not an event: if two touches of
  one field land between polls, that field carries the latest `seq` and
  value, and Beam applies it once.
- Before any touch since boot, `seq` is 0 and `touched` is empty. Beam never
  applies seq 0.

#### `PUT /inputs` -- what the wall actually shows

```json
{ "v": 1, "epoch": 3141592, "seq_applied": 42,
  "inputs": [ { "id": "a1b2c3d4", "name": "Presenter", "enabled": true, "signal": true } ],
  "layout": "dual", "multi_view": true, "left": "a1b2c3d4", "right": "e5f6a7b8" }
```

- `inputs` is the picker's list in picker order, **at most 12**, `name`
  truncated to 40 characters (12 inputs stay well under the 4 KiB cap).
  `enabled` is the operator's flag from Settings; the panel hides disabled
  inputs. `signal` is "delivering a picture", i.e. not in the no-signal state
  of [0019](0019-one-no-signal-state-machine.md).
- **`id` is a short opaque id, not the capture device id**: the same
  `short_id` the log uses (an 8-hex hash for cameras, the readable id for
  mocks). Beam keeps the map back to the real ids, so Windows device paths
  never cross the LAN, and the 4 KiB cap holds. The panel treats ids as
  opaque strings of at most 16 bytes. If two inputs collide, Beam leaves the
  later one off the list and logs it.
- `layout`, `left`, `right` are **what the wall shows now**, including
  changes made by keys or the overlay. `multi_view` tells the panel whether
  two pickers make sense ([0031](0031-what-a-picker-tap-sets.md)); it is
  display only, the panel cannot change it. `multi_view` is an addition to
  the issue's sketch.
- `epoch` echoes the panel's epoch from the `GET` Beam is answering.
  `seq_applied` is the highest `seq` Beam has **consumed** under that epoch
  (applied, or deliberately ignored), 0 if none. A panel ignores a `PUT`
  whose `epoch` is not its own.

### The `seq` / `seq_applied` handshake

Beam keeps `last_seen = (epoch, seq)` from the panel. The worker parses each
reply and hands the change to `App::logic`; **`logic` is what applies it and
what knows the result**, so `seq_applied` travels through `logic` (below).

1. **Baseline, nothing applied,** only on: the first poll after Beam starts
   or the panel is enabled; **a new epoch**; or **a lower `seq` under the same
   epoch** (a reboot whose epoch repeated). A tap that sat in the panel
   while Beam was off is never replayed. The baseline `seq` is reported as
   `seq_applied` at once, so a touch the panel left pending clears
   immediately instead of hanging for 3 s.
2. **Same epoch, a touched field whose `seq > last_seen.seq`:** apply that
   field. When the poll follows a failure or backoff, **only if that field's
   `age_ms` <= 3000**, the panel's own pending and "listening" window (see
   Timing for the arithmetic): a tap made during a short outage is applied,
   an older one is consumed and ignored (the wall may have moved on). After
   handling the reply, `last_seen.seq` becomes the reply's `seq`. A failure
   is never a reason to baseline.
3. **Same epoch, a touched field whose `seq <= last_seen.seq`:** ignore. This
   is what makes a tap apply exactly once, however many polls see it, and it
   is per field: a field already applied stays ignored while the panel still
   lists it (its `PUT` ack has not landed) and a later touch of another
   field arrives.
4. A failed `PUT` only causes a resend. It never baselines or re-applies.

Applying goes through the same setter a picker tap uses (`App::select(id,
side)`, the table in [0031](0031-what-a-picker-tap-sets.md), which
`picker_plan()` only lists), with the usual transition
([0037](0037-transitions-are-interruptible-dips.md)), on the **touched
fields only**:

- `layout` touched: set the layout.
- `left` touched: a tap in the left (or whole-wall) picker. `right` touched
  and the layout is dual: a tap in the right picker. With Multi-view off,
  `right` follows `left`, as a tap would.
- An untouched field is never applied, so a keyboard change to the other
  half is not undone by the panel's stale copy of it.
- An id Beam does not know, or that is disabled, is ignored (one log line);
  its `seq` still counts as consumed.
- Beam applies **at most one panel change per 250 ms**. With one request in
  flight and a 300 ms poll this should never trigger; it is a guard against a
  panel bug (a runaway `seq`), coalesced to the latest state, so such a bug
  cannot make the wall flicker. A change the guard holds back **stays queued in
  `logic` until it is applied, never dropped**, because `last_seen.seq`
  advances when the reply is handled, so the panel will not send it again.

**How `seq_applied` is reported.** After applying or consuming, `logic`
builds Beam's snapshot (inputs, layout, ids, `multi_view`, **and the
`seq_applied` it just reached**) and puts it in the worker's slot. The worker
sends a `PUT` **whenever that snapshot differs from the last one it sent
successfully**, `seq_applied` included. So a tap that changes nothing (the
input already shown, two taps that cancel, an unknown id) still gets a `PUT`
that carries the new `seq_applied`, and the pending panel settles at once. The
`PUT` carries Beam's real state after applying, never the state before.

The panel's side: after a touch it shows the tapped state as *pending* until
a `PUT` arrives with `seq_applied >=` that field's `seq`, or **3 s** pass,
after which it shows Beam's state again. While a field is pending it ignores
that field from `PUT`, so the wall's older state does not flash over the
touch.

**Why `touched` with per-field seqs, and not a snapshot id.** A snapshot id
would need Beam to keep a history of the states it sent and diff against the
one the panel saw. With per-field `seq`s Beam keeps only one number about
the panel, and a lost `PUT` costs only a resend (the `seq` check keeps a
repeated field from applying twice). The panel already tracks each touched
field for its pending display. Two cases:

- The panel shows left=A, right=B; a key sets right=C before the `PUT`
  reaches the panel; the presenter taps left=D (seq 43). The panel sends
  `touched={left:43}`, left=D, right=B (stale). Beam applies left only, and
  right stays C.
- Left=D (seq 43) is applied; a key then sets left=X before the ack lands;
  the presenter taps right=E (seq 44). The panel still lists `left:43` and
  adds `right:44`. Beam sees left's `seq` 43 is not newer than 43 and skips
  it, applies right only, and left stays X. (A plain list of touched names
  would have re-applied D here.)

### Last writer wins

- A change on the wall (key, remote, overlay) lands in the next `PUT`; the
  panel replaces its display, unless a touch of its own is pending.
- For a field both touch, the last one Beam observes wins: a touch Beam sees
  after a keyboard change overrides it, and the reverse. Order is the order
  Beam sees them, not wall-clock time; within one logic tick the panel is
  applied after local changes. Fields only one side changed are never
  overridden by the other. Nothing flaps: an unchanged `seq` never
  re-applies.
- A tap during a screensaver takes the same path as a click or key on the
  picker ([0023](0023-start-after-5-min-rotate-every-10.md): dismissal is
  still open); it adds no rule of its own.

### Timing

| | |
|---|---|
| Poll | `GET /state` every **300 ms** while healthy (one request in flight, never overlapping) |
| `PUT /inputs` | after a `GET`, when the snapshot (with `seq_applied`) differs from the last one sent successfully, or the epoch changed, or the previous `PUT` failed; at most 4 per second (a guard, like the 250 ms apply limit) |
| Timeouts | connect 500 ms, whole request 1 s, no retry inside a cycle |
| Backoff after a failure | wait 300 ms, 1, 2, 4, 8, then **10 s** (the cap); back to 300 ms on the first success |
| Name resolution | as 0040 (OS resolver 1 s, then mDNS 1 s), but **the resolved address is cached** for 120 s and re-resolved after a failure (**the first retry goes to the cached address once**, before any new lookup, so one dropped packet does not cost a resolve), so a healthy poll does no lookup. The cache is a `ureq` `Resolver`, for `http` and `https` alike: rewriting the URL to the IP (the `via_ip` form) would break an `https` certificate's host-name check |
| Tap age window | **3 s**: Beam's `age_ms` limit, the panel's pending window and the panel's "listening" window are one number |

The 3 s window, worked out: a tap lands just after a good poll at t=0. One
lost `GET`: the next poll at 0.3 s times out at 1.3 s, the first backoff is
0.3 s, the next poll at 1.6 s succeeds, so the tap is about 1.6 s old (plus
a re-resolve if the name is `.local`, usually instant, up to 2 s if both the
OS resolver and mDNS time out). Two lost `GET`s in a row: the second times out
at 2.6 s, a 1 s backoff, success at 3.6 s, **outside** the window, and the
panel itself shows "Wall not listening" after 3 s without a poll. So the
window covers one lost poll with margin and treats two as an outage, on both
sides of the link. With a 2 s window, one lost `GET` plus the old 1 s first
backoff (about 2.2 s) lost the tap.

300 ms keeps a touch to the wall inside the issue's 0.5 s: half an interval
on average, plus a LAN round trip. When the worker has a tap it calls
`ctx.request_repaint()`, because `App::logic` otherwise wakes only every
500 ms ([0052](0052-run-background-work-in-app-logic.md)). A wall change is
noticed by `logic` on its next run (up to 500 ms idle) and reaches the panel
on the next poll cycle (up to 300 ms): **up to about 0.9 s**, inside the
issue's 1 s.

### Threads: never on the video path

- One `panel` worker thread owns the HTTP client, the backoff, the address
  cache and the sequence parsing. `App::logic` starts and stops it, builds
  the snapshot each tick, and applies taps, as Art-Net's lifecycle does.
- `App::logic` to worker: **a latest-value slot** (a `Mutex<Option<Snapshot>>`
  the worker takes, like `weather_config`): `logic` overwrites it, so the
  newest snapshot always wins and nothing queues. Worker to `App::logic`: a
  small channel of tap events and status, read with `try_recv`. **Neither
  side blocks on the other.** Applying and building the snapshot happen in
  `logic`, not `ui`, so the panel keeps working while the window is covered or
  minimised.
- No lock is shared with capture, the frame queue or the GPU upload. Frames
  are untouched (`.claude/CLAUDE.md`: never touch the video path for side
  work).
- A hung or slow panel costs the worker at most one request timeout (1 s)
  per cycle, plus name resolution (up to about 2 s) on the first cycle or
  after a failure. The worker is a separate thread, so **`App::logic`, the
  UI and the health checks never wait for it**, whatever it is doing.

### When the panel is gone

Nothing changes on the wall. The worker backs off; Settings shows
"panel unreachable" with the reason
([0035](0035-settings-is-a-side-nav-modal.md)'s status pattern); the log is
bounded. On return a tap whose field `age_ms` is <= 3000 still applies;
nothing older replays (rule 2).

Settings status line, kept in memory only (like 0040): `Panel off`, `Set a
URL and a key`, `Connecting`, `Connected, last tap 12 s ago`, `panel
unreachable (<timeout | refused | no route | name not found>)`, `panel
rejected the key`, `panel speaks protocol N`.

### When Beam is gone

The panel knows Beam is up only because Beam's authenticated `GET /state`
keeps arriving. **If none has arrived for 3 s** (10 intervals), or none ever
since boot, it dims its controls, greys the last names it knew, shows "Wall
not listening", and **ignores touches rather than queueing them**. The same
holds when Beam is running with the panel off or developer mode off, since
Beam does not poll then. The panel may count rejected (`401`) requests on its
own status page.

### Logging

Tag `[Panel]`, flat ASCII, one line per event, following
[0044](0044-a-bounded-log-file-is-the-operator-contract.md): the shared
600 lines/min and 2000 characters per line bound it, and the panel stays
well inside by logging **transitions, not polls**. Lines print the origin
only, never a path or query:

```
[Panel] http://wall-panel.local: connected (protocol 1, epoch 3141592)
[Panel] applied seq=42 touched=left layout=dual left=a1b2c3d4 right=e5f6a7b8
[Panel] seq=43 names unknown input 9f8e7d6c, ignored
[Panel] seq=44 left age 4100 ms after an outage, ignored
[Panel] http://wall-panel.local: unreachable (timeout); retry in 1s
[Panel] http://wall-panel.local: still unreachable after 10 min (62 attempts)
[Panel] http://wall-panel.local: recovered after 3 min 12 s (19 attempts)
[Panel] http://wall-panel.local: rejected the key (HTTP 401)
```

A failure logs once; repeats of the same reason fold into one line per 10
minutes. A tap logs one line, at most 4 per second by the 250 ms rule. Ids
are the same `short_id` as the reopen line. **The key is never logged.**

### Tests

A loopback stand-in device (a thread on 127.0.0.1) serves `GET /state` and
takes `PUT /inputs`, so the tests need no hardware. The key is a parameter
of the code under test; `BEAM_PANEL_KEY` is read only by `--panel-url` runs.
They cover state parsing (bad JSON, an oversize body, a wrong `v`, an id
that is too long or not printable ASCII), the `seq` rules (baseline, apply
once, repeat, new epoch, a lower `seq`, per-field `age_ms` after an outage,
the window arithmetic at its edges), applying only `touched` fields with
per-field `seq`s (the keyboard-race case, and the case where an applied
field is still listed when another field is touched: left=D applied, a key
sets left=X, a tap on right=E must leave left at X), a no-op tap still
getting its `PUT`, last writer wins, the 250 ms coalescing, backoff and its reset, the header on every
request and no key in the URL, query and fragment rejection, the redirect
refusal, the developer gate and "unset keys are never written".

## Consequences

- A tap reaches the wall in about 0.3 s plus a round trip; a wall change
  reaches the panel within about 0.9 s. Latency is bounded by polling and
  `logic`'s wake-up, not by anything on the video path.
- A panel that is off, hung or unplugged changes nothing on the wall except
  one Settings line and bounded log lines.
- The key is plain text in `settings.json` and in the panel firmware, and
  travels in clear on the LAN, as with 0040. A rogue device on the LAN with
  the key can switch inputs and nothing else: Beam accepts only known ids
  and executes nothing from a reply. Device paths never leave the wall PC.
- Taps made while Beam is away or restarting are lost by design; the panel
  shows that it is not connected. A tap made during a short outage still
  applies (`age_ms` <= 3000).
- Any later change to the picker rules
  ([0031](0031-what-a-picker-tap-sets.md)) also changes what the panel does,
  because it applies through the same setter.
- One more feature behind developer mode, and one more module of pure logic
  to keep tested.
- One panel only. Two panels would fight under last-writer-wins.

Alternatives considered and rejected:

- **The panel pushes to Beam** (Beam listens). Lowest latency, but a listening
  socket on a wall PC that has none, a firewall prompt on Windows, and an
  authentication surface to defend. Rejected by the owner.
- **A persistent connection** (SSE or WebSocket): lower latency, more state on
  an ESP32, and reconnect logic on both sides. A 300 ms poll is enough.
- **A single `POST /sync` instead of `GET` + `PUT`.** One round trip, but one
  route that reads and writes. Kept to the issue's two routes; it can change
  before code.
- **An event queue instead of `seq` with absolute state.** Exact order of
  taps, but a missed event is a lost tap and the panel needs a replay
  buffer. Absolute state with a counter is idempotent.
- **A snapshot id, or a plain list of touched names, instead of per-field
  `seq`s** to avoid stale fields: needs a
  history of sent states in Beam (see the handshake).
- **Applying the panel's whole state each time.** Simpler, but a stale field
  would undo a wall-side change to the other half.
- **Key in the URL** (`?key=`): leaks into logs, history and screenshots.
  Rejected.
- **mDNS service discovery (`_http._tcp`) instead of a URL.** Nicer setup,
  more code on Windows. The URL plus 0040's fallback is what is proven.

## Out of scope

- Freeze, the Multi-view toggle, volume, screensavers, renaming or enabling
  inputs, Settings from the panel.
- Thumbnails or video on the panel: names and a signal dot only.
- TLS, per-panel keys, key rotation, and more than one panel.
- Firmware, the case, mounting and OTA updates: those are in
  `labs-wall-panel`.
- Lifting the developer-mode gate.

## Open questions

For the owner:

1. **Hardware:** which ESP32 touchscreen board (an ESP32-S3 with a 4-5"
   capacitive display was suggested in #72)? Does it need PoE or a USB
   supply at the booth?
2. **Mounting and placement:** where at the presenter booth, and on which
   network and address (a DHCP reservation, or `wall-panel.local` with the
   mDNS fallback)?
3. **Poll interval:** 300 ms is proposed to meet the 0.5 s acceptance; is
   400-500 ms preferable if the panel's Wi-Fi is poor?
4. **Single layout:** one whole-wall picker in Single (as proposed), or
   per-half pickers always?
5. **Screensaver:** should a panel tap dismiss a running screensaver, or
   follow whatever 0023 decides? (Proposed: the picker path decides.)
6. **Panel when Beam is down:** is "Wall not listening" with disabled
   controls enough, or should the panel offer more (Wake-on-LAN, say)?
   (Proposed: no.)
7. **Firmware repo:** public or private `labs-wall-panel`? A private repo
   gets no branch protection on the Free plan.
8. **v2:** Freeze next, or volume? Either needs an edit to this ADR first.

## Porting to egui

- **Verdict** -- *Keep* (an egui-only decision): there is no Electron
  counterpart.
- **Where it will live:** a `panel` module with the pure parts split out and
  unit-tested (parse, `seq` tracker, apply plan, backoff, URL rule), a
  `panel/worker.rs` with `ureq`, and a Settings pane like Remote keyboard.
  The apply path calls `App::select(id, side)` per `picker_plan()`'s table.
  The `ureq` agent is built with `max_redirects(0)` (the remote keyboard's
  is not, today), connect and total timeouts, and the shared address cache.
- **Beam stands:** not started. This ADR comes before the code.
