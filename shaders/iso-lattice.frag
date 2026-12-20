// Beam's own shader (#37); not ported from Electron.
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//
// Iso Lattice: a honeycomb of isometric cubes in line work. Each cell is a
// cube seen from above or below (three edges from the centre to alternate
// corners), and a few are flipped, so the field reads as stacked blocks. The
// lattice drifts along an isometric axis and a slow band of the second ink
// sweeps across it. Flat family: bloom 0, no tonemap (shader_saver.rs).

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

// Distance from p to the segment from the origin to b.
float segDist(vec2 p, vec2 b) {
  float h = clamp(dot(p, b) / dot(b, b), 0.0, 1.0);
  return length(p - b * h);
}

// Alpha of a line of half-width hw (px) at distance d (px). aa is the
// pixel footprint, from fwidth of something continuous, so it is 1 px at any
// canvas size.
float lineAlpha(float d, float hw, float aa) {
  return 1.0 - smoothstep(hw - 0.5 * aa, hw + 0.5 * aa, d);
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  // World space (ADR 0026): y is -0.5..0.5, x widens with the canvas.
  vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
  float aa = max(fwidth(uv.x) * iResolution.y, 1e-3);

  // Seeded, within bounds that keep it a pattern (ADR 0022).
  int pal = int(min(floor(iSeed.x * 6.0), 5.0));
  // Distance between neighbouring cube centres, world units: 0.17..0.27 is
  // 200-325 px on the wall, a size at which one cube still reads from the
  // far end of the room, and 9-15 cubes across a 5:1 canvas.
  float S = mix(0.17, 0.27, iSeed.y);
  // Drift along one of the three isometric axes (30, 90, 150 degrees), either
  // way: always on the lattice's own grain, never across it.
  float axis = 0.5235988 + 2.0943951 * floor(iSeed.z * 3.0 * 0.999) + (seedF(1u) < 0.5 ? 0.0 : 3.1415927);
  vec2 dir = vec2(cos(axis), sin(axis));
  // Share of cubes seen from the other side, 0.18..0.42: enough that the
  // field is not one repeated block, few enough that it keeps a grain.
  float flipShare = mix(0.18, 0.42, seedF(2u));
  float sweepDir = seedF(3u) * 6.2831853;
  float phase = seedF(4u) * 6.2831853;

  // Drift: 7 px/s on the wall.
  vec2 p = uv + dir * 0.006 * iTime + vec2(seedF(5u), seedF(6u)) * S * 4.0;
  vec2 q = p / S;

  // Pointy-top hexagonal cells, centres 1 apart (the two-lattice trick: the
  // nearer of two offset grids is the cell).
  vec2 r = vec2(1.0, 1.7320508);
  vec2 h = 0.5 * r;
  vec2 a = mod(q, r) - h;
  vec2 b = mod(q - h, r) - h;
  vec2 g = dot(a, a) < dot(b, b) ? a : b;
  vec2 cell = q - g;
  // Integer cell ids: cell centres are on a half-step grid, and rounding
  // keeps the hash from flickering on float noise in q - g.
  ivec2 id = ivec2(round(cell.x * 2.0), round(cell.y / 0.8660254));
  float rnd = hashF(hashU(uvec2(uint(id.x + 4096), uint(id.y + 4096)) + uvec2(uint(iSeed.y * 255.0), 31u)));

  float px = S * iResolution.y;          // pixels per cell unit
  float outlineHalf = 0.5 * 2.6 * pointScale(2.6);
  float edgeHalf = 0.5 * 3.0 * pointScale(3.0);

  // Honeycomb outline: hex distance 0.5 is the cell edge.
  vec2 ag = abs(g);
  float hexD = max(dot(ag, vec2(0.5, 0.8660254)), ag.x);
  float dOutline = (0.5 - hexD) * px;

  // The cube: three edges from the centre to alternate corners. Corners of a
  // pointy-top hexagon of circumradius 1/sqrt(3) sit at 90 + 60k degrees.
  const float R = 0.57735027;
  const vec2 up0 = vec2(0.0, 1.0);
  const vec2 up1 = vec2(-0.8660254, -0.5);
  const vec2 up2 = vec2(0.8660254, -0.5);
  float sgn = rnd < flipShare ? -1.0 : 1.0;
  vec2 gg = g * sgn;
  float dEdge = min(segDist(gg, up0 * R), min(segDist(gg, up1 * R), segDist(gg, up2 * R))) * px;

  // A slow band of the second ink sweeps across the cubes.
  float sweep = 0.5 + 0.5 * sin(dot(vec2(id) * vec2(0.5, 0.8660254), vec2(cos(sweepDir), sin(sweepDir))) * 0.55 - iTime * 0.22 + phase);
  // Snapped per cell: the cube's edges are one ink or the other, never a
  // blend (two inks mixed in linear RGB go khaki or grey-green).
  float lit = step(0.74, sweep);

  vec3 bg = palette(pal, 0);
  vec3 edgeInk = lit > 0.5 ? palette(pal, 2) : palette(pal, 1);
  // The outline is the first ink at half strength: the dim third ink all but
  // vanished in a room at 12-20% ambient.
  vec3 outlineInk = palette(pal, 1) * 0.5;

  vec3 col = bg;
  col = mix(col, outlineInk, lineAlpha(dOutline, outlineHalf, aa));
  col = mix(col, edgeInk, lineAlpha(dEdge, edgeHalf, aa));
  fragColor = vec4(col, 1.0);
}
