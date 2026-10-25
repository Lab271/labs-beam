// Ported from labs-input-viewer's voronoi.js FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0 AND MIT
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
uniform vec3 iResolution;
uniform float iTime;
uniform float uCellSize;    // world units per grid cell -- sets cell density
uniform float uSubDiv;      // how many shards a fractured plate breaks into
uniform float uDrift;       // angular speed of the site orbits, rad/s
uniform float uHue;         // palette centre, in turns
uniform float uHueSpread;   // analogous spread around it, in turns
uniform float uChroma;      // OKLab chroma
uniform float uAccentMix;   // fraction of cells taking the complementary hue
uniform float uBevel;       // bevel width, in cell units
uniform float uBevelHeight; // how steeply the bevel tilts the facet normal
uniform float uFacetTilt;   // per-facet plane tilt
uniform float uSpec;        // specular gain
uniform float uRimGain;     // rim brightness
uniform float uRimWidth;    // rim width, in cell units
uniform float uFrontSpeed;  // fracture front sweep, world units/s
uniform float uFrontPhase;
uniform float uLightPhase;
uniform float uLum;
out vec4 outColor;


// Fragment shaders: pixel coordinate -> world space. Needs iResolution.
vec2 worldFromFrag(vec2 fragCoord, vec2 resolution) {
  return (fragCoord - 0.5 * resolution) / resolution.y;
}

// Vertex shaders: world space -> clip space. Needs the aspect ratio (w/h).
// Dividing x by aspect is what undoes the viewport stretch.
vec4 clipFromWorld(vec2 world, float aspect) {
  return vec4(world.x * 2.0 / aspect, world.y * 2.0, 0.0, 1.0);
}

// Half-extent of the visible world region, for placing and wrapping things.
// y is always 0.5; x grows with the aspect ratio.
vec2 worldExtent(float aspect) {
  return vec2(0.5 * aspect, 0.5);
}

// Shortest separation between two points on a torus of the given half-extent.
//
// A plain (b - a) is wrong once a simulation wraps: two points either side of
// the seam are physically adjacent but numerically maximally distant. In boids
// that made neighbours across the edge read as far away, so the flock visibly
// tore at screen edges rather than flowing through them.
vec2 torusDelta(vec2 a, vec2 b, vec2 halfExtent) {
  vec2 d = b - a;
  vec2 span = 2.0 * halfExtent;
  return d - span * floor(d / span + 0.5);
}

// Wrap a position back into [-halfExtent, halfExtent] on both axes.
vec2 torusWrap(vec2 p, vec2 halfExtent) {
  vec2 span = 2.0 * halfExtent;
  return p - span * floor((p + halfExtent) / span);
}


vec3 cosinePalette(float t, vec3 phase) {
  return 0.5 + 0.5 * cos(6.28318530718 * (t + phase));
}

vec3 oklabToLinear(vec3 lab) {
  float l_ = lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z;
  float m_ = lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z;
  float s_ = lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z;
  vec3 lms = vec3(l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
  return vec3(
    +4.0767416621 * lms.x - 3.3077115913 * lms.y + 0.2309699292 * lms.z,
    -1.2684380046 * lms.x + 2.6097574011 * lms.y - 0.3413193965 * lms.z,
    -0.0041960863 * lms.x - 0.7034186147 * lms.y + 1.7076147010 * lms.z);
}

// Perceptually even ramp: L in [0,1], hue in turns, chroma ~[0,0.4].
vec3 oklabRamp(float t, float lightness, float chroma, float hueTurns) {
  float h = 6.28318530718 * (hueTurns + t);
  return max(oklabToLinear(vec3(lightness, chroma * cos(h), chroma * sin(h))), 0.0);
}

// Drop-in replacement for the cosine palette, in OKLab.
//
// Constant lightness and chroma, hue sweeping -- the textbook perceptually
// uniform ramp. Holding both fixed is the whole point: varying them is what
// gives the cosine palette its muddy troughs and blown highlights.
//
// L=0.75, C=0.12 were chosen by measurement, not taste. Sampling 24 hues and
// converting back to OKLab:
//
//   cosine palette      chroma varies 2.3x across the ramp
//   L=0.70 C=0.13       1.08x, but 3/24 hues fall outside sRGB
//   L=0.72 C=0.15       1.20x, 7/24 out of gamut
//   L=0.75 C=0.12       1.00x, 0/24 out of gamut   <- this one
//
// Out-of-gamut hues clip, which reintroduces exactly the flat patches the
// change is meant to remove, so staying inside sRGB matters more than squeezing
// out extra saturation.
//
// The phase vector keeps the cosine version's meaning: .x rotates the hue
// wheel, and the spread between components nudges chroma, so per-activation
// palette variation still varies the palette.
vec3 palettePerceptual(float t, vec3 phase) {
  float chroma = 0.12 * (0.85 + 0.3 * fract(phase.y - phase.z));
  return oklabRamp(phase.x + t, 0.75, chroma, 0.0);
}


uint hashU(uint x) {
  x += (x << 10u); x ^= (x >>  6u);
  x += (x <<  3u); x ^= (x >> 11u);
  x += (x << 15u);
  return x;
}
uint hashU(uvec2 v) { return hashU(v.x ^ hashU(v.y)); }
uint hashU(uvec3 v) { return hashU(v.x ^ hashU(v.y) ^ hashU(v.z)); }

// [0,1) float from the top 23 bits, so the mantissa is fully populated.
float hashF(uint h) { return float(h & 0x007FFFFFu) / float(0x00800000u); }

float rand(float p)  { return hashF(hashU(floatBitsToUint(p))); }
float rand(vec2 p)   { return hashF(hashU(floatBitsToUint(p))); }
float rand(vec3 p)   { return hashF(hashU(floatBitsToUint(p))); }
vec2  rand2(vec2 p)  { uint h = hashU(floatBitsToUint(p));
                       return vec2(hashF(h), hashF(hashU(h))); }


// The simplex noise below (mod289, permute289, taylorInvSqrt, snoise, snoised)
// is from webgl-noise, https://github.com/stegu/webgl-noise, renamed in places:
//
// Copyright (C) 2011 by Ashima Arts (Simplex noise)
// Copyright (C) 2011-2016 by Stefan Gustavson (Classic noise and others)
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.
vec3 mod289(vec3 x) { return x - floor(x * (1.0 / 289.0)) * 289.0; }
vec2 mod289(vec2 x) { return x - floor(x * (1.0 / 289.0)) * 289.0; }
vec3 permute289(vec3 x) { return mod289(((x * 34.0) + 1.0) * x); }

float snoise(vec2 v) {
  const vec4 C = vec4(0.211324865405187, 0.366025403784439,
                     -0.577350269189626, 0.024390243902439);
  vec2 i  = floor(v + dot(v, C.yy));
  vec2 x0 = v - i + dot(i, C.xx);
  vec2 i1 = (x0.x > x0.y) ? vec2(1.0, 0.0) : vec2(0.0, 1.0);
  vec4 x12 = x0.xyxy + C.xxzz;
  x12.xy -= i1;
  i = mod289(i);
  vec3 p = permute289(permute289(i.y + vec3(0.0, i1.y, 1.0)) + i.x + vec3(0.0, i1.x, 1.0));
  vec3 m = max(0.5 - vec3(dot(x0, x0), dot(x12.xy, x12.xy), dot(x12.zw, x12.zw)), 0.0);
  m = m * m; m = m * m;
  vec3 x = 2.0 * fract(p * C.www) - 1.0;
  vec3 h = abs(x) - 0.5;
  vec3 ox = floor(x + 0.5);
  vec3 a0 = x - ox;
  m *= 1.79284291400159 - 0.85373472095314 * (a0 * a0 + h * h);
  vec3 g;
  g.x  = a0.x  * x0.x  + h.x  * x0.y;
  g.yz = a0.yz * x12.xz + h.yz * x12.yw;
  return 130.0 * dot(m, g);
}


// Feature point of grid cell g, in grid units.
//
// Sites orbit rather than bounce. The old CPU sites reflected off the world
// edge, which reads as a cell stalling and reversing against the frame; a
// closed orbit has no turning point to see.
//
// The orbit radius is capped below half a cell so a site never leaves its own
// bucket. That is what makes the 3x3 search in pass one correct, and it is also
// why the cells come out near-equal in area: a jittered grid at this amplitude
// already sits close to where Lloyd relaxation converges, without needing a
// relaxation pass or any CPU-side site state at all.
vec2 cellSite(vec2 g, float t) {
  vec2 a = rand2(g);
  vec2 b = rand2(g + 19.7);
  float dir = b.x < 0.5 ? -1.0 : 1.0;
  float ang = 6.28318530718 * a.x + t * uDrift * mix(0.55, 1.45, a.y) * dir;
  float rad = 0.16 + 0.26 * b.y;
  return g + 0.5 + rad * vec2(cos(ang), sin(ang));
}

// After Inigo Quilez, "Voronoi - distances" / "Voronoi edges" (2011-2013):
// https://iquilezles.org/articles/voronoilines/ (Shadertoy ldl3W8). The two-pass
// structure, the loop bounds and the bisector formula are his; the site
// jitter, the animation and the rest of the shader are Beam's.
//
// Pass one finds the owning site over the 3x3 neighbourhood; pass two measures
// the perpendicular distance from the sample point to the bisector between
// that site and each neighbour, over 5x5 because a cell two buckets away can
// still own the nearest edge.
//
// The bisector distance is the reason for the second pass. The old shader used
// sqrt(F2) - sqrt(F1), which is not the distance to the boundary: it collapses
// toward zero near a vertex where three cells meet, so those junctions bloom
// into blobs while the middle of an edge stays thin. The bisector form gives a
// genuinely constant-width border, which is what makes it safe to filter with
// fwidth below.
//
// Distances are returned in GRID units, not world units, so every width in the
// shader is a fraction of a cell and stays correct when uCellSize changes.
void voronoiEdges(vec2 x, float t, out vec2 cellId, out vec2 toSite,
                  out float edgeDist, out vec2 edgeDir) {
  vec2 n = floor(x);
  vec2 f = x - n;

  vec2 mg = vec2(0.0), mr = vec2(0.0);
  float md = 8.0;
  for (int j = -1; j <= 1; j++) {
    for (int i = -1; i <= 1; i++) {
      vec2 g = vec2(float(i), float(j));
      vec2 r = cellSite(n + g, t) - n - f;
      float d = dot(r, r);
      if (d < md) { md = d; mr = r; mg = g; }
    }
  }

  md = 8.0;
  vec2 mdir = vec2(1.0, 0.0);
  for (int j = -2; j <= 2; j++) {
    for (int i = -2; i <= 2; i++) {
      vec2 g = mg + vec2(float(i), float(j));
      vec2 r = cellSite(n + g, t) - n - f;
      vec2 diff = r - mr;
      // Skip the owning site itself; anything closer than this is the same
      // point re-found, and normalize() of a zero vector is undefined.
      if (dot(diff, diff) > 1e-5) {
        vec2 dir = normalize(diff);
        float d = dot(0.5 * (mr + r), dir);
        if (d < md) { md = d; mdir = dir; }
      }
    }
  }

  cellId = n + mg;
  toSite = mr;
  edgeDist = md;
  edgeDir = mdir;
}

// Slope of the bevel at distance d from the edge: the derivative of
// smoothstep(0, w, d). Taking it analytically rather than differencing a height
// field keeps the normal smooth -- dFdx of a height is constant across each 2x2
// quad, which shows up as blocky 2px shading steps along every bevel.
float bevelSlope(float d, float w) {
  float u = clamp(d / w, 0.0, 1.0);
  return 6.0 * u * (1.0 - u) / w;
}

// Anti-aliased line of half-width w around the cell boundary. fwidth(d) is the
// world size of one pixel measured in the same units as d, so the transition is
// exactly one pixel wide at any resolution. The width is also floored at 1.5
// pixels: a purely world-space rim thins to nothing at 6000px and then crawls
// as the sites move, which was the old shader's other edge problem.
float edgeLine(float d, float w) {
  float aa = fwidth(d);
  float rw = max(w, 1.5 * aa);
  return 1.0 - smoothstep(rw - aa, rw + aa, d);
}

void main() {
  // World space, so cells are the shape they should be rather than stretched
  // 5:1 on the wall (issue #114 -- and the trap #97 explicitly warns about).
  vec2 p = worldFromFrag(gl_FragCoord.xy, iResolution.xy);
  float t = iTime;
  float halfW = 0.5 * iResolution.x / iResolution.y;

  // ---- the fracture front ------------------------------------------------
  // A front sweeps across the world in +x and re-fractures what it passes. The
  // whole thing is analytic: because the sweep is monotonic, the time since the
  // front last crossed a given column is just the wrapped distance behind it
  // divided by the speed. No per-cell state, no simulation buffer.
  //
  // The front line is bent by a slow noise term so it arrives as a ragged crack
  // rather than a vertical wipe.
  float span = 2.0 * halfW + 0.8;
  float bend = 0.30 * snoise(vec2(p.y * 1.4, t * 0.05));
  float age = mod(t * uFrontSpeed + uFrontPhase - (p.x + bend + halfW + 0.4), span)
            / uFrontSpeed;

  // Fracture rises within half a second of the front passing, then heals with a
  // ~5s half-life. That deliberately keeps the shattered zone as a BAND trailing
  // the front -- roughly a world unit wide, so about a fifth of the wall -- and
  // not a state the whole surface is in. Healing an order of magnitude slower
  // was the first thing tried and it left every plate permanently splintered,
  // which is just a denser Voronoi with extra steps.
  float heal = smoothstep(0.0, 0.5, age) * exp(-age * 0.135);
  // Narrow Gaussian at the front itself, pushed well past 1.0 so the post
  // chain's bright pass picks it out as a travelling glowing crack.
  float front = exp(-age * age * 5.0);

  // ---- the plates --------------------------------------------------------
  vec2 cid, mr, edir;
  float ed;
  voronoiEdges(p / uCellSize, t, cid, mr, ed, edir);

  vec2 c1 = rand2(cid);
  vec2 c2 = rand2(cid + 5.3);
  vec2 c3 = rand2(cid + 91.1);

  // Per-cell fracture. Scaling by a per-cell random staggers the shattering, so
  // plates splinter at visibly different moments instead of in lockstep, and
  // the low-draw cells never fully break up. The subtracted floor matters: an
  // exponential never reaches zero, and a 5%-strength shard layer is still
  // clearly visible as texture, so without it the "healed" half of the wall was
  // never actually a plain plate.
  float fr = clamp((heal * (0.45 + 1.25 * c3.x) - 0.09) / 0.91, 0.0, 1.0);

  // ---- the shards --------------------------------------------------------
  // Second Voronoi layer at uSubDiv times the frequency, offset so its lattice
  // does not sit on top of the coarse one. Only evaluated where a plate is
  // actually fractured; the branch is coherent because fr is constant per
  // plate, so a wavefront takes one side or the other.
  float sd = 8.0;
  vec2 sdir = vec2(1.0, 0.0);
  vec2 sid = vec2(0.0), smr = vec2(0.0);
  if (fr > 0.01) {
    voronoiEdges((p + vec2(11.3, 7.9)) * uSubDiv / uCellSize, t * 1.3,
                 sid, smr, sd, sdir);
  }

  // ---- surface normal ----------------------------------------------------
  // Each facet is a flat plane with its own tilt, so the key light rakes across
  // them at different angles and some catch it nearly head-on. That per-facet
  // tilt is most of the value range in the image; the bevel supplies the rest.
  vec2 tilt = (c2 - 0.5) * uFacetTilt;
  // Plates breathe: a slow per-cell modulation of the bevel depth, so the
  // surface keeps moving even between fracture fronts.
  float lift = uBevelHeight * (0.68 + 0.5 * sin(t * 0.13 + 6.28318530718 * c1.y));
  vec2 grad = edir * bevelSlope(ed, uBevel) * lift;
  if (fr > 0.01) {
    grad += sdir * bevelSlope(sd, uBevel * 0.55) * lift * 0.8 * fr;
  }
  // Surface grain. A perfectly flat facet reads as plastic; a shallow gradient
  // of noise on the normal gives it the slightly uneven cleave of stone. Taken
  // as a central difference of simplex rather than of a value-noise field, so
  // there is no axis-aligned lattice in the highlight.
  // The amplitude is deliberately tiny. At 0.035 the specular broke into a
  // regular field of little highlights and the whole surface read as glazed
  // ceramic tile; 0.010 leaves the same unevenness in the diffuse without
  // giving the highlight anything to catch on, which is also what keeps it from
  // crawling at 6000px.
  const vec2 ge = vec2(0.006, 0.0);
  vec2 gq = p * 30.0;
  vec2 grain = vec2(snoise(gq + ge.xy) - snoise(gq - ge.xy),
                    snoise(gq + ge.yx) - snoise(gq - ge.yx)) / (2.0 * ge.x);
  vec3 nrm = normalize(vec3(tilt + grad + grain * 0.010, 1.0));

  // ---- palette -----------------------------------------------------------
  // Cell centre in world space, used to sample the tonal field. mr is the
  // vector from the sample point to the owning site, in grid units.
  vec2 cellPos = p + mr * uCellSize;

  // Lightness is mostly a low-frequency field sampled at the cell centre, with
  // a per-cell jitter on top. Independent per-cell randomness gives confetti;
  // sampling a field makes neighbouring facets belong to the same tonal zone,
  // so a 5:1 canvas reads as lit regions of stone with dark ground between them
  // rather than as an undifferentiated wall of texture.
  float zone = 0.5 + 0.5 * snoise(cellPos * 0.5 + vec2(t * 0.015, 0.0));
  float lc = clamp(0.05 + 0.58 * zone * zone + 0.20 * (c1.y - 0.5), 0.03, 0.78);
  // Roughly one facet in eight is polished: near the top of the ramp and far
  // glossier. These are the near-white plates the design needs to have any
  // highlights at all -- the tonal field alone is biased dark by the squared
  // term above, and without a deliberate top end the image has no peak.
  float polish = step(0.87, c3.y);
  lc = mix(lc, min(0.93, lc + 0.34), polish);
  // Fractured shards drift apart in lightness, which is what makes a shattered
  // region read as many pieces rather than one textured plate.
  if (fr > 0.01) lc = clamp(lc + (rand(sid) - 0.5) * 0.34 * fr, 0.02, 0.93);

  // Analogous hue family, tracking the tonal field so colour varies at the same
  // large scale as value. A small share of cells take the complementary hue --
  // one accent in a family of near neighbours is what stops a limited palette
  // reading as monochrome mud.
  float hue = uHue + (zone - 0.5) * uHueSpread * 1.2 + (c1.x - 0.5) * uHueSpread * 0.5;
  if (c2.y < uAccentMix) hue += 0.45;
  // Chroma comes down as lightness goes up: near-white facets are where sRGB
  // gamut runs out first, and a clipped channel there would flatten exactly the
  // highlights the design depends on.
  vec3 albedo = oklabRamp(hue, lc, uChroma * (1.0 - 0.5 * lc), 0.0);

  // ---- lighting ----------------------------------------------------------
  // Key light orbits once every ~140s. Slow enough that it is never seen to
  // move, fast enough that the facet that was brightest a minute ago is not the
  // brightest one now.
  float ang = t * 0.045 + 6.28318530718 * uLightPhase;
  vec3 key = normalize(vec3(cos(ang) * 0.85, sin(ang) * 0.5, 0.55));
  vec3 view = vec3(0.0, 0.0, 1.0);
  vec3 half3 = normalize(key + view);

  float diff = max(dot(nrm, key), 0.0);
  float spec = pow(max(dot(nrm, half3), 0.0), 48.0);
  float fres = pow(1.0 - max(nrm.z, 0.0), 4.0);

  // Contact darkening in the bevel trough. Without it the albedo step across a
  // cell boundary is a hard aliased edge wherever the rim happens to be dim;
  // with it, the step happens inside a dark groove and reads as grout.
  float ao = 0.22 + 0.78 * smoothstep(0.0, uBevel * 0.9, ed);
  if (fr > 0.01) ao *= mix(1.0, 0.30 + 0.70 * smoothstep(0.0, uBevel * 0.5, sd), fr);

  // Large-scale pools of key light travelling slowly across the surface. This
  // is composition, not shading: at 5:1 an evenly lit field of facets has
  // nowhere for the eye to rest.
  float pool = 0.5 + 0.9 * (0.5 + 0.5 * snoise(p * 0.28 + vec2(t * 0.02, -t * 0.01)));

  vec3 keyCol = vec3(1.06, 0.99, 0.90);   // slightly warm
  vec3 fillCol = vec3(0.30, 0.38, 0.55);  // cool sky fill, so shadowed facets
                                          // are tinted rather than dead grey
  vec3 col = albedo * ao * (fillCol * 0.60 + keyCol * diff * pool * 1.25);
  // Gloss tracks lightness, and the polished facets get several times more --
  // this is the term that writes past 1.0 and so the one bloom actually sees.
  col += keyCol * spec * uSpec * (0.30 + 1.0 * lc) * (1.0 + 2.6 * polish) * pool;
  col += albedo * fres * 0.30;

  // ---- rims --------------------------------------------------------------
  // Rims are LIT, not drawn. An unconditional bright outline on every cell was
  // the single biggest thing making this read as mosaic wallpaper: it draws the
  // whole tessellation at equal weight, so the eye gets a uniform net instead of
  // a surface. Weighting each edge by how its own bevel faces the key light
  // means only the edges turned toward the light catch it, exactly as a real
  // chamfer would, and the net dissolves into form.
  float rim = edgeLine(ed, uRimWidth);
  float rimLit = rim * (0.14 + 1.25 * max(dot(normalize(vec3(edir * 1.7, 1.0)), key), 0.0));
  if (fr > 0.01) {
    float srim = edgeLine(sd, uRimWidth * 0.75) * fr;
    rim = max(rim, srim);
    rimLit = max(rimLit,
      srim * (0.14 + 1.25 * max(dot(normalize(vec3(sdir * 1.7, 1.0)), key), 0.0)));
  }
  // The rim is the cell's own hue lifted well up the lightness ramp rather than
  // plain white, so the edges stay inside the palette instead of washing it out.
  vec3 rimCol = oklabRamp(hue + 0.02, min(0.96, lc + 0.42), uChroma * 0.45, 0.0);
  col += rimCol * rimLit * uRimGain;

  // The travelling crack: every rim flares, lit or not -- the crack is its own
  // light source, so it is the one place the unweighted rim is correct. Plus a
  // faint wash so the front stays legible crossing a large unbroken plate.
  col += rimCol * rim * front * 4.0;
  col += vec3(1.00, 0.82, 0.60) * front * 0.09;

  outColor = vec4(col * uLum, 1.0);
}
