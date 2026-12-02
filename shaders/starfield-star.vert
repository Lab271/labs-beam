// Ported from labs-input-viewer's starfield.js STAR_VERT; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271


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


in vec2 aCorner;

uniform float uAspect;
uniform vec2 uCentre;
uniform float uWrapped;   // travelled distance modulo Z_SPAN
uniform float uCycle;     // completed wraps, kept on the CPU for precision
uniform float uSpeed;     // current warp speed, depth units per second
uniform float uCore;      // star core radius in world units
uniform float uGain;      // large-display luminance boost
uniform uint uSeedId;

out vec2 vLocal;          // world units: x along the streak, y across it
out float vHalfSeg;
out float vSize;
out float vDecay;
out vec3 vColor;

// One hash chain per star, drawn from in sequence. Cheaper and less
// error-prone than inventing a decorrelated constant per attribute.
uint rngState;
float nextRand() { rngState = hashU(rngState); return hashF(rngState); }

// Blackbody colour: CIE xy on the Planckian locus by the Kang et al. (2002)
// fit, then xyY -> XYZ -> linear sRGB. Ported rather than invented; the
// alternative eyeballed blue-to-amber lerp is what the old shader did and it
// gives a magenta-ish midpoint that no real star has.
//
// Only the two upper temperature branches of the fit are included: the field
// starts at 3200 K, so the 1667-2222 K branch can never be reached.
vec3 blackbody(float kelvin) {
  float t = clamp(kelvin, 2222.0, 25000.0);
  float u = 1000.0 / t;
  float x = t < 4000.0
    ? -0.2661239 * u * u * u - 0.2343589 * u * u + 0.8776956 * u + 0.179910
    : -3.0258469 * u * u * u + 2.1070379 * u * u + 0.2226347 * u + 0.240390;
  float y = t < 4000.0
    ? -0.9549476 * x * x * x - 1.37418593 * x * x + 2.09137015 * x - 0.16748867
    : 3.0817580 * x * x * x - 5.87338670 * x * x + 3.75112997 * x - 0.37001483;

  vec3 xyz = vec3(x / y, 1.0, (1.0 - x - y) / y);
  vec3 rgb = vec3(
    3.2404542 * xyz.x - 1.5371385 * xyz.y - 0.4985314 * xyz.z,
    -0.9692660 * xyz.x + 1.8760108 * xyz.y + 0.0415560 * xyz.z,
    0.0556434 * xyz.x - 0.2040259 * xyz.y + 1.0572252 * xyz.z);
  rgb = max(rgb, 0.0);
  // Normalise to peak channel rather than to luminance, so the temperature
  // controls hue only and the flux term below is the sole owner of brightness.
  rgb /= max(max(rgb.r, max(rgb.g, rgb.b)), 1e-4);
  // Deliberate saturation stretch. A physically exact 3000-11000 K spread is
  // subtle, and what survives an ACES curve plus a bloom halo at wall viewing
  // distance is subtler still -- the first pass looked like a field of white
  // dots. Raising the normalised channels to a power leaves the peak at 1.0
  // and pulls the others down, so the hue is exaggerated without any star
  // changing brightness.
  return pow(rgb, vec3(1.45));
}

void main() {
  uint id = uint(gl_InstanceID);

  // Draws that must survive a wrap: depth offset, temperature, size and the
  // hero flag belong to the star, not to its current pass.
  rngState = hashU(uvec2(id, uSeedId));
  float z0 = nextRand() * 0.9650;
  float tempR = nextRand();
  float sizeR = nextRand();
  float fluxR = nextRand();
  float hero = step(0.9940, nextRand());

  // Depth. uWrapped rises through one span and resets, with the whole-span
  // count carried separately, so travelling for ten minutes never eats into
  // the mantissa of the subtraction the way a monotonic distance would.
  float d = z0 - uWrapped;
  float extraCycle = d < 0.0 ? 1.0 : 0.0;
  d += extraCycle * 0.9650;
  float z = 0.0350 + d;

  // Direction is re-hashed on every wrap, so the tunnel is genuinely endless
  // rather than a loop of the same few thousand rays. Safe to do at the wrap
  // point because that is where the star is furthest away and dimmest.
  rngState = hashU(uvec3(id, uint(uCycle + extraCycle), uSeedId));
  // Placed across the frame rather than in a square: on a 5:1 wall a square
  // placement would leave the far field bunched in the middle fifth.
  vec2 ext = worldExtent(uAspect) * 1.06;
  vec2 q = (vec2(nextRand(), nextRand()) * 2.0 - 1.0) * ext;

  // The streak is where this star was one persistence window ago -- further
  // away, therefore closer to the vanishing point -- to where it is now.
  vec2 pNow = q / z + uCentre;
  vec2 pPrev = q / (z + uSpeed * 0.0550) + uCentre;
  vec2 axis = pNow - pPrev;
  float rawLen = length(axis);
  vec2 dir = rawLen > 1e-6 ? axis / rawLen : vec2(1.0, 0.0);
  float segLen = min(rawLen, 6.00);
  // Clamp from the tail, keeping the head at the star's true position.
  vec2 mid = pNow - dir * (segLen * 0.5);

  // Size: mostly the depth cue that survives when a star is only a few pixels
  // across. The exponent is well under 1 because a star is a point source --
  // what grows with proximity is the apparent glare, not the disc.
  float size = uCore * mix(0.8, 1.45, sizeR)
             * clamp(pow(1.0 / z, 0.42), 1.0, 3.2)
             * mix(1.0, 1.70, hero);

  // Temperature. Biased hot: the exponent below 1 pushes the median to about
  // 8000 K (blue-white) while leaving a long amber tail, which is the spread
  // that reads as a star field rather than as a colour wheel.
  float kelvin = mix(3200.0, 11000.0, pow(tempR, 0.7));
  // Hotter stars are intrinsically more luminous. The real main-sequence
  // relation is nearer L ~ T^5, which would make every blue star a searchlight
  // and every red one invisible; 1.3 keeps the correlation legible.
  float tempLum = pow(kelvin / 6500.0, 1.3);

  float flux = 0.130 * mix(0.35, 1.8, fluxR) * tempLum
             * mix(1.0, 5.0, hero) * uGain / (z * z);

  // Motion blur spreads a fixed amount of light over the streak, so a longer
  // streak is a dimmer one. See SPREAD_ALPHA for why this is deliberately
  // partial rather than energy-exact.
  float spread = pow((2.0 * size) / (2.0 * size + segLen), 0.40);

  // Fade in at the wrap and out at closest approach, so nothing pops.
  float fadeFar = smoothstep(1.00, 0.88, z);
  float fadeNear = smoothstep(0.0350, 0.0840, z);

  vColor = blackbody(kelvin) * flux * spread * fadeFar * fadeNear;

  // Tail falloff. Within a single exposure the deposit really is uniform (that
  // is the cancellation in SPREAD_ALPHA's note), so this taper is persistence
  // of vision rather than exposure: the tail is older light and has decayed.
  // Only applied once a streak is meaningfully longer than the core, otherwise
  // a distant star would be a lopsided dot.
  vDecay = 1.7 * smoothstep(size * 1.5, size * 6.0, segLen);

  // The quad: half a streak plus two core radii of slack at each end, so the
  // Gaussian below has faded to nothing before it reaches the geometry edge.
  vec2 perp = vec2(-dir.y, dir.x);
  float halfAlong = segLen * 0.5 + size * 2.0;
  float halfAcross = size * 2.0;
  vLocal = vec2(aCorner.x * 2.0 * halfAlong, aCorner.y * 2.0 * halfAcross);
  vHalfSeg = segLen * 0.5;
  vSize = size;
  gl_Position = clipFromWorld(mid + dir * vLocal.x + perp * vLocal.y, uAspect);
}
