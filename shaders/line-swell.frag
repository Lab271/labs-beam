// Beam's own shader (#37); not ported from Electron.
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//
// Line Swell: a ruled field of horizontal lines carried up and down by two
// slow travelling waves. The lines thicken on the crests (the swell) and every
// fifth one is picked out in a second ink. The one saver of the flat family
// with real motion. Flat family: bloom 0, no tonemap (shader_saver.rs).

// Integer hash, copied from glsl-lib.js (the `hash` snippet: bit-mixing hashes
// after Jarzynski & Olano, "Hash Functions for GPU Rendering", JCGT 2020;
// ADR 0026). No sin(), so no structure at wall scale.
uint hashU(uint x) {
  x += (x << 10u); x ^= (x >>  6u);
  x += (x <<  3u); x ^= (x >> 11u);
  x += (x << 15u);
  return x;
}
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

// One travelling wave: returns (value, d/dx, d/dy) of sin(k . p - w t + phi).
vec3 wave(vec2 p, float lambda, float ang, float speed, float t, float phi) {
  vec2 n = vec2(cos(ang), sin(ang));
  float k = 6.2831853 / lambda;
  float a = k * dot(p, n) - speed * t + phi;
  return vec3(sin(a), cos(a) * k * n);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  // World space (ADR 0026): y is -0.5..0.5, x widens with the canvas.
  vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;

  // Seeded, within bounds that keep it a pattern (ADR 0022).
  int pal = int(min(floor(iSeed.x * 6.0), 5.0));
  // Line spacing in world units: 0.036..0.052 is 43-62 px on the wall, 19-28
  // lines up the canvas. Closer and the swell fills the gaps in; wider and
  // the field stops reading as one surface.
  float spacing = mix(0.036, 0.052, iSeed.y);
  // Main wavelength 0.7..1.3 (about one crest per 4000-8000 px of wall) and a
  // travel direction within +-0.2 rad of the horizontal. The second wave is
  // longer and crosses at 0.35..0.7 rad. With both gradients this small the
  // lines never fold back on themselves, which is the one way this goes wrong.
  float lam1 = mix(0.7, 1.3, iSeed.z);
  float ang1 = (iSeed.w - 0.5) * 0.4;
  float lam2 = lam1 * mix(1.5, 2.1, seedF(1u));
  float ang2 = ang1 + (seedF(2u) < 0.5 ? 1.0 : -1.0) * mix(0.35, 0.7, seedF(3u));
  float phi1 = seedF(4u) * 6.2831853;
  float phi2 = seedF(5u) * 6.2831853;
  int accentOffset = int(floor(seedF(6u) * 5.0));

  // Amplitude in line spacings: 1.0..1.6 lifts a line about one gap.
  float amp1 = spacing * mix(1.0, 1.6, seedF(7u));
  float amp2 = 0.55 * amp1;
  // The swell itself: the whole field breathes about +-25% on a ~90 s cycle.
  float env = 1.0 + 0.25 * sin(iTime * 0.07 + phi2);
  // 0.35 and 0.22 rad/s: a wave repeats every ~18 s and ~29 s, so a crest
  // crosses the canvas height in tens of seconds: a roll, not a ripple.
  vec3 w1 = wave(uv, lam1, ang1, 0.35, iTime, phi1);
  vec3 w2 = wave(uv, lam2, ang2, -0.22, iTime, phi2);
  float f = env * (amp1 * w1.x + amp2 * w2.x);
  vec2 fGrad = env * (amp1 * w1.yz + amp2 * w2.yz);

  // The warped coordinate: lines sit at whole numbers of v. Its gradient
  // converts the offset into a true distance, so the line is as thick across
  // a slope as on the flat.
  float g = uv.y - f;
  vec2 gGrad = vec2(-fGrad.x, 1.0 - fGrad.y);
  float v = g / spacing;
  float k = floor(v + 0.5);
  float u = v - k;
  float dPx = abs(u) * spacing / max(length(gGrad), 1e-3) * iResolution.y;
  // dPx is continuous where it matters (near a line), so fwidth is the pixel
  // footprint.
  float aa = max(fwidth(dPx), 1e-3);

  // Crest: -1..1 from the two waves, weighted like their amplitudes.
  float crest = (amp1 * w1.x + amp2 * w2.x) / (amp1 + amp2);
  bool accent = int(mod(k + float(accentOffset), 5.0)) == 0;
  float basePx = accent ? 5.0 : 3.6;
  // Thickness swings 0.6x..1.4x with the crest. At 6000x1200 pointScale is
  // 1.86, so the thinnest plain line is 3.6 * 1.86 * 0.6 = 4.0 px, the floor
  // ADR 0024 sets for the wall; on a 1080p canvas it is 2.2 px.
  float hw = 0.5 * basePx * pointScale(basePx) * (1.0 + 0.4 * crest);
  float a = 1.0 - smoothstep(hw - 0.5 * aa, hw + 0.5 * aa, dPx);

  vec3 bg = palette(pal, 0);
  // Crests brighten their own ink rather than lean toward another: mixing two
  // inks in linear RGB gives khaki and grey-green.
  float lift = mix(0.72, 1.0, smoothstep(-0.4, 0.9, crest));
  vec3 ink = accent ? palette(pal, 2) : palette(pal, 1) * lift;
  fragColor = vec4(mix(bg, ink, a), 1.0);
}
