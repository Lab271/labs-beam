# 0026. Share GLSL through one library, and work in world space divided by the short axis

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-08-07 (PR #138, #115, #114) |
| **Area** | Screensavers |
| **Evidence** | `glsl-lib.js:4-48, 51-86, 243-250, 262-318, 405-414` |
| **egui verdict** | Keep |
| **egui status** | Partial |

## Context

- Clip space is stretched 5:1 on the wall: Boids' 0.06 separation radius
  became a 180x36 px ellipse (#114).
- Value noise shows lattice artefacts at wall scale.
- `fract(sin(dot(...)) * 43758.5453)` shows structure and correlates
  neighbouring samples (Boids neighbour sampling, White Particles respawns).
- Without a torus delta the flock tore at the screen edges.
- GLSL has no imports, so snippets were being copied.

## Decision

- `glsl-lib.js` holds snippets spliced into shaders as strings: integer
  bit-mixing hashes (Jarzynski & Olano, JCGT 2020) via `floatBitsToUint`,
  simplex 2D/3D, fbm with analytic derivatives, OKLab, `worldSpace`,
  `torusDelta` / `torusWrap`.
- World y runs -0.5..0.5 and x +-aspect/2; aspect returns only at
  `gl_Position`. A wider canvas shows **more**, not a magnified copy.
- New snippets are appended at the end of the file to avoid merge conflicts.

## Consequences

Snippets must be deduplicated when composed -- GLSL rejects a function
defined twice.

## Porting to egui

**Keep** (but see *Extraction retired*, below). Until #10 the prototype relied on it: `shaders/extract.mjs`
imports `glsl-lib.js`, *evaluates* each saver's `SHADER` template (so module
constants such as Julia Family's `WINDOW_RANGE` and the template's escapes
come out as the browser sees them), and writes a `.frag` that
runs on GLSL 3.30 unchanged (`floatBitsToUint`, `uint` and `gl_InstanceID`
are all core there).

Its limits, per saver:

| Kind | Savers | Port |
|---|---|---|
| Pure fragment shader | Plasma, Flow Field, Julia Family, Burning Ship, Moire -- **all done**; Bicycle Horizon dropped (not wanted, 2026-10-13) | extract as is (+ supersample footer for two) |
| Shader with JS constants interpolated (`${SAMPLES}` etc.) | Boids, Aquarium, Pong, Starfield, Metaballs, ... | evaluate the template, not a regex |
| JS orchestration: ping-pong, instancing, CPU simulation | Voronoi, Metaballs, Starfield Warp, Reaction Diffusion, Wave Tank, Strange Attractor -- **done** (#10, `gl_saver.rs`, which holds the shared ping-pong; Strange Attractor is the third and the first to draw `GL_POINTS`); the other ~16 | rewrite the orchestration in Rust, keep the GLSL |
| Glyph atlas | Matrix Rain, ASCII Doughnut, Weather, Split Flap | Rust font rasteriser ([0029](0029-text-through-a-baked-glyph-atlas.md)) |

When the port owns the shaders, move them out of JS template literals into
`.frag` files -- which also retires the backtick hazard
([0028](0028-verify-shaders-and-measure-on-a-real-gpu.md)).

- #37 and #38 bring the first shaders Beam writes itself: edited in `shaders/` like every shader now (see below), marked as Beam's, with a decided way to share the glsl-lib snippets.
- Railyard (#38) is a new own-pass saver in the `gl_saver.rs` pattern, on a Rust port of Truchet's lattice (`track.rs`). Done: the union-find became an adjacency (two strands per port), because a train needs order, not membership. Its three shaders are Beam's own (first line says so) and carry a copy of the few glsl-lib hashes they use: no shared include.

## Beam's own savers (#37)

The flat-graphic savers (`chevron-drift`, `iso-lattice`, `line-swell`) were
never in Electron. Their `.frag` files start with `// Beam's own shader (#37)`
(a test checks it) and copy the few `glsl-lib.js` snippets they need (the
integer hash) inline, with a comment naming the source: three small copies, no
Beam-side snippet splicer yet. Line widths are in pixels, scaled like
`weather::point_scale`.

## Extraction retired (2026-10, #10)

With Wave Tank and Strange Attractor the owner declared the port of Electron
savers done (#10), so `shaders/extract.mjs` was removed. The `.frag`/`.vert`
files in `shaders/` are now Beam's own source: each keeps a first line saying
which Electron file it was ported from (`gl_saver::assert_ported` checks it),
and changes are made in place. A later Electron fix is ported by hand, if
wanted. This also drops Node from the development setup.
