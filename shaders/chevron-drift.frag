// Beam's own shader (#37); not ported from Electron.
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//
// Chevron Drift: flat bands folded into chevrons, the two arms of each fold
// in two shades of one ink, a dark seam between bands. The bands drift slowly
// sideways and upward; nothing glows. Flat family: bloom 0, no tonemap
// (shader_saver.rs), so the colours below come out as written.

// Integer hash, copied from glsl-lib.js (the `hash` snippet: bit-mixing hashes
// after Jarzynski & Olano, "Hash Functions for GPU Rendering", JCGT 2020;
// ADR 0026). No sin(), so no structure at wall scale.
uint hashU(uint x) {
  x += (x << 10u); x ^= (x >>  6u);
  x += (x <<  3u); x ^= (x >> 11u);
  x += (x << 15u);
  return x;
}
uint hashU(uvec2 v) { return hashU(v.x ^ hashU(v.y)); }
float hashF(uint h) { return float(h & 0x007FFFFFu) / float(0x00800000u); }

// A [0,1) value from iSeed.w, independent of iSeed.w itself, one per salt: the
// four iSeed values are uncorrelated, but a pattern wants more than four knobs.
float seedF(uint salt) { return hashF(hashU(floatBitsToUint(iSeed.w) ^ hashU(salt))); }

// Line widths are in pixels and grow with the canvas the way weather.rs
// point_scale does (gl-base.js pointScale): sqrt of the area over 1080p,
// clamped to 1..4, and above 1.5x 1080p nothing is drawn under 4 px. One pixel
// is 1.67 mm on the wall (ADR 0024).
float pointScale(float basePx) {
  float area = iResolution.x * iResolution.y;
  float s = clamp(sqrt(area / (1920.0 * 1080.0)), 1.0, 4.0);
  if (area > 1920.0 * 1080.0 * 1.5) s = max(s, min(4.0 / basePx, 4.0));
  return s;
}

vec3 srgbToLinear(vec3 c) {
  return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(vec3(0.04045), c));
}

// Curated palettes: background, then three inks, as sRGB 0-255. The background
// sits at ~0.01-0.02 linear and the lightest ink is ~0.90 linear (the pale
// blue-white), under the 0.995 blown threshold, so a flat pattern can neither
// blow out nor lose its black floor. Slot 2 of the indigo set is a deliberate
// warm accent. Beam's own picks, not taken from
// any gallery piece.
const vec3 PAL[24] = vec3[24](
  vec3( 22.0,  27.0,  36.0), vec3( 63.0, 184.0, 175.0), vec3(242.0, 166.0,  90.0), vec3( 91.0, 107.0, 140.0),
  vec3( 29.0,  23.0,  27.0), vec3(238.0, 108.0,  90.0), vec3(240.0, 230.0, 210.0), vec3(122.0,  92.0, 143.0),
  vec3( 20.0,  24.0,  44.0), vec3(127.0, 140.0, 255.0), vec3(255.0, 176.0, 128.0), vec3( 74.0,  86.0, 176.0),
  vec3( 24.0,  27.0,  18.0), vec3(200.0, 180.0,  90.0), vec3(224.0, 138.0,  74.0), vec3(110.0, 138.0,  90.0),
  vec3( 17.0,  26.0,  34.0), vec3(154.0, 209.0, 245.0), vec3(232.0, 238.0, 244.0), vec3( 75.0, 122.0, 166.0),
  vec3( 31.0,  20.0,  40.0), vec3(224.0,  82.0, 156.0), vec3( 70.0, 208.0, 224.0), vec3(122.0,  79.0, 181.0));

// slot 0 is the background, 1-3 the inks.
vec3 palette(int pal, int slot) { return srgbToLinear(PAL[pal * 4 + slot] / 255.0); }

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  // World space (ADR 0026): y is -0.5..0.5, x widens with the canvas.
  vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;

  // Seeded, within bounds that keep it a pattern (ADR 0022).
  int pal = int(min(floor(iSeed.x * 6.0), 5.0));
  // tan of the arm angle: 0.45..0.85 is 24..40 degrees. Flatter and the
  // chevrons read as ripples, steeper and neighbouring folds collide.
  float slope = mix(0.45, 0.85, iSeed.y);
  // Apex to valley, in world units: 0.26..0.46 gives 3-5 folds across a 5:1
  // wall and 2-3 across 16:9.
  float halfW = mix(0.26, 0.46, iSeed.z);
  // Band pitch: 0.075..0.11, so 9-13 bands up the canvas height.
  float pitch = mix(0.075, 0.11, seedF(1u));
  // Point up or down, drift one way or the other, tilt up to +-0.07 rad so
  // the folds are not always dead level.
  float flip = seedF(2u) < 0.5 ? 1.0 : -1.0;
  float dir = seedF(3u) < 0.5 ? 1.0 : -1.0;
  float tilt = (seedF(4u) - 0.5) * 0.14;

  vec2 p = mat2(cos(tilt), sin(tilt), -sin(tilt), cos(tilt)) * uv;
  p.y *= flip;
  // About 10 px/s sideways and 6 px/s up on the wall, at 1200 px tall.
  p.x += dir * 0.0085 * iTime;
  float rise = dir * 0.005 * iTime;

  // Triangle wave, 0..halfW: the fold.
  float u = p.x / halfW;
  float tw = halfW * abs(fract(0.5 * u) * 2.0 - 1.0);
  float v = (p.y - slope * tw + rise) / pitch;

  float k = floor(v);
  float f = fract(v);
  // |grad v| is exactly sqrt(1+slope^2)/pitch per world unit (the fold has a
  // constant slope), so the AA needs no derivatives and no spike at the kink.
  float vPerPx = sqrt(1.0 + slope * slope) / (pitch * iResolution.y);
  // Pixels from the nearest band edge. min(f, 1-f) is continuous across the
  // fract() jump, which is why this and not fwidth(f) carries the AA.
  float edgePx = min(f, 1.0 - f) / max(vPerPx, 1e-6);
  // The dark seam: at least 3 px, and a fifth of the pitch either side, so a
  // band is ~60% ink and the dark carries the pattern as much as the colour.
  float seamHalf = max(0.5 * 3.0 * pointScale(3.0), 0.2 * pitch * iResolution.y);
  float band = smoothstep(seamHalf - 0.5, seamHalf + 0.5, edgePx);

  // Which ink: weighted so one tone leads, one answers, and one band in three
  // is left dark -- a rest in the rhythm.
  float r = hashF(hashU(uvec2(uint(int(k) + 8192), uint(pal) + 77u * uint(iSeed.y * 255.0))));
  int slot = r < 0.28 ? 1 : (r < 0.50 ? 2 : (r < 0.66 ? 3 : 0));

  // The two arms of a fold are two shades of the ink, split on the apex.
  float arm = floor(u);
  float inArm = fract(u);
  float apexPx = min(inArm, 1.0 - inArm) * halfW * iResolution.y;
  float own = mod(arm, 2.0) < 0.5 ? 0.78 : 0.46;
  float other = mod(arm, 2.0) < 0.5 ? 0.46 : 0.78;
  float shade = mix(0.5 * (own + other), own, smoothstep(0.0, 1.0, apexPx));

  vec3 bg = palette(pal, 0);
  vec3 ink = slot == 0 ? bg : palette(pal, slot) * shade;
  fragColor = vec4(mix(bg, ink, band), 1.0);
}
