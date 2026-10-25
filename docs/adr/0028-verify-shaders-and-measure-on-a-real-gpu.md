# 0028. Verify shaders with a direct harness and structure baselines; measure speed only on a real GPU

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-08-06 (shadercheck, PR #132); baselines 2026-08-09 (#156) to 2026-08-18 (#227); #155 (backtick check); #225 (open) |
| **Area** | Screensavers |
| **Evidence** | `scripts/shader-check.mjs:9-80`; `screensavers/shadercheck.js:1-140`; `structure-baselines.js`; `scripts/update-structure-baselines.mjs`; `test/screensaver-seed.test.js:273-345`; `scripts/check-glsl-templates.mjs`; `raymarch.js:39-64, 113-131, 206-208` |
| **egui verdict** | Adapt |
| **egui status** | Partial (compile + pixels in CI; baselines not ported) |

## Context

- `npm test` has no WebGL2 context, and headless-gl would add a native build
  to `npm ci`.
- The first shadercheck went through the registry and reported **60/60
  passing while the driver rejected a shader** -- the fallback
  ([0021](0021-screensaver-registry-contract.md)) hid it.
- Raymarch compiled cleanly and rendered wrongly (#140); an unguarded
  `normalize()` gave NaN only on a real GPU.
- Physarum rendered a flat gradient that passed every pixel check.
- A backtick inside a GLSL comment ends the JS template literal; it "broke
  the build four times in one session" (#155).
- Several PRs claimed frame cost "cannot be measured headlessly" because
  they had seen SwiftShader numbers. Headless Chrome gives ANGLE/Metal on an
  M3 Pro, and every figure in #225 was measured that way.

## Decision

- **shadercheck** forces SwiftShader (a deterministic yes/no beats a fast
  one), calls `create()`/`start()` **directly**, runs each saver with a
  pinned seed twice and a fresh one, and checks pixels: no NaN, <= 0.1%
  negative, <= 90% blown out, at least one lit pixel. If you touch it,
  re-verify by injecting a type error and confirming a non-zero exit.
- **Structure baselines:** per-saver edge density, minimum over seeds of the
  maximum over frames 5 and 12, failing on a 35% drop (and an absolute 0.0015).
  `npm run baselines` regenerates all 29 lines from one noisy measurement, so
  a deliberately redesigned saver's line is edited by hand instead; entries
  stay in descending order (tested).
- **Static checks in `npm test`:** GLSL extractable, balanced braces,
  malformed literals, `iSeed` declared, used and validly swizzled; the user
  guide's saver list matches the registry.
- **Speed is measured on a real GPU at 6000x1200.** Raymarch's loop budgets
  lowered one at a time gained nothing (16.3 to 16.4 fps); lowered together,
  16.3 to 31.3 fps (register occupancy). Budgets change as a set.

## Consequences

- **shadercheck is not in CI**; a shader regression merges unless someone
  runs it locally.
- No saver has been measured on the wall host (#225 open; the measuring
  script `shot.mjs` is not committed). The Art-Net readback cost was measured
  at 4% on Apple Silicon and was 1.4 vs 118.9 fps on the wall's discrete GPU
  ([0030](0030-art-net-reactive-lighting.md)).
- Low baselines (Plasma 0.0001, Wave Tank 0.0007, Julia 0.0001) and Tree
  Growth (0) are unprotected by the drop rule.

## Porting to egui

**Adapt.** Compile every extracted shader in `cargo test` -- a hidden 1x1
glow context, or naga/glslang validation -- which closes the not-in-CI gap.
Keep the direct-call rule and the pixel checks; the prototype's
`BEAM_SCREENSHOT` hook (`review.rs`) already renders headlessly.
Re-measure baselines and frame cost in the Rust build on the wall's NVIDIA
driver: budgets tuned against ANGLE/Metal may not hold under desktop GL.
Retire the backtick check once shaders live in `.frag` files.

- **Done (#41): the shader check.** `src/shader_check.rs`, run by the `shaders` job in `ci.yml` on every PR, on Ubuntu 24.04 and Mesa's llvmpipe through an EGL device context (no display). One test, one context, because the savers cache GL names per process. It compiles and links every program directly -- each saver at each supersample count (1, 2, 4, 8 where it antialiases), the four post programs, the seven multi-pass setups -- and collects every failure, so a fallback to the DVD logo cannot hide one. Then it renders every GPU saver 12 frames at 640x128 (the wall's shape) through egui_glow's own paint path and applies `shadercheck.js`'s thresholds to the HDR scene before tonemapping: no NaN, at most 0.1% negative, at most 90% blown, something lit. Each saver runs with a pinned seed twice and a fresh one (printed). The YUY2 converter is compiled too. Its first run found Flow Field's vignette going negative past |x| of about 1.58 at 5:1 (on main the ACES curve turns that into bright, washed-out filaments in the outer bands). That was fixed in #76: the vignette is now scaled by the canvas's own half-extent (identical at 16:9, never negative at any aspect), so `KNOWN_NEGATIVE` in `shader_check.rs` is empty. A saver added to it later is held to every other check and must still fail the negative one, so the entry has to go when its issue is fixed.
- Not ported: the structure baselines (renderer- and size-dependent). A follow-up.
- Llvmpipe checks correctness, not the wall's driver: Mesa accepts and rejects GLSL differently from NVIDIA's. #43 stays.
- No saver has been measured on the wall's NVIDIA under desktop GL. #43 is the per-saver run with `--mock=2 --no-signal --hud` and a forced saver, and it asks for a per-saver frame-time log line.
