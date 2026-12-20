// Beam's own shader (#38): Railyard's track. There is no Electron original; the lattice is truchet.js's, on the CPU in track.rs.
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
uniform vec3 iResolution;
uniform float iTime;
uniform sampler2D uTile;  // per fine cell: r = log2 of the tile size, g = layout, b = layout it dissolves from, a = how far (1 settled)
uniform vec2 uGrid;       // fine-grid size, in cells
uniform float uCell;      // world units per fine cell
uniform vec3 uGround;
uniform vec3 uBallast;
uniform vec3 uSleeper;
uniform vec3 uRail;
uniform vec2 uKey;        // key-light centre, world space
uniform vec4 uPhase;      // phases of the slow dimming
uniform float uLum;
uniform float uHalfW;     // half the aspect ratio
uniform float uPxScale;   // ADR 0024: grows with sqrt(area), so nothing is a hairline on the wall
out vec4 outColor;

// Integer bit-mixing hashes (glsl-lib.js, Jarzynski & Olano), copied: a
// shader of Beam's own carries the snippets it uses.
uint hashU(uint x) {
  x += (x << 10u); x ^= (x >>  6u);
  x += (x <<  3u); x ^= (x >> 11u);
  x += (x << 15u);
  return x;
}
uint hashU(uvec2 v) { return hashU(v.x ^ hashU(v.y)); }
float hashF(uint h) { return float(h & 0x007FFFFFu) / float(0x00800000u); }
float rand(ivec2 c) { return hashF(hashU(uvec2(c + ivec2(65536)))); }

float vnoise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  f = f * f * (3.0 - 2.0 * f);
  ivec2 c = ivec2(i);
  return mix(mix(rand(c), rand(c + ivec2(1, 0)), f.x), mix(rand(c + ivec2(0, 1)), rand(c + ivec2(1, 1)), f.x), f.y);
}

// All in fine cells. A 1x1 tile's two arcs pass 0.414 apart at the middle,
// so the ballast is 0.41 wide and just touches itself there.
const float BALLAST = 0.205;     // half width
const float GAUGE = 0.20;        // rail centre to rail centre
const float RAIL = 0.024;        // rail half width
const float SLEEPER_HALF = 0.175; // half the sleeper's length
const float SLEEPER_W = 0.034;   // half its width along the track
const float PITCH = 0.13;        // sleeper spacing along the track

float gGain = 1.0;  // the light here, set once per pixel, so the rails can fall away with it

// One strand under a pixel: q is the signed distance across it, s the
// distance along it from its start, len its length and nrm the unit
// direction q grows in. s is arc length (angle times radius), so the
// sleepers keep a constant spacing round a tight curve.
struct Strand { float q; float s; float len; vec2 nrm; float id; };

Strand arcOf(vec2 u, float n, vec2 corner) {
  vec2 v = u - corner;
  float d = max(length(v), 1e-4);
  float k = clamp(floor(d), 0.0, n - 1.0);
  float r = k + 0.5;
  Strand st;
  st.q = d - r;
  st.s = atan(abs(v.y), abs(v.x)) * r;
  st.len = 1.5707963 * r;
  st.nrm = v / d;
  st.id = k;
  return st;
}

// The cheaper-to-read half of the picture: ballast, sleepers, rails, drawn
// over what is already there.
vec3 layer(Strand st, vec3 col, vec2 g, float px, float salt) {
  float aq = abs(st.q);
  float aa = px * 0.9;
  float mb = 1.0 - smoothstep(BALLAST - aa, BALLAST + aa, aq);
  if (mb <= 0.0) return col;

  float rw = max(RAIL, 0.75 * uPxScale * px);
  float rq = abs(aq - 0.5 * GAUGE);

  // Ballast: a rough, slightly lumpy band that is darker at its shoulders
  // and where the rails shade it.
  float grain = 0.5 * rand(ivec2(floor(g * 15.0))) + 0.3 * rand(ivec2(floor(g * 31.0)) + ivec2(7)) + 0.2 * rand(ivec2(floor(g * 7.0)) + ivec2(3));
  float grainAmp = clamp(1.0 - px * 14.0, 0.0, 1.0);
  float shoulder = mix(0.6, 1.0, smoothstep(BALLAST, BALLAST - 0.08, aq));
  float shade = 1.0 - 0.45 * exp(-max(rq - rw, 0.0) * 26.0);
  vec3 ballast = uBallast * (1.0 + grainAmp * (grain - 0.5) * 1.1) * shoulder * shade;
  col = mix(col, ballast, mb);

  // Sleepers: whole numbers of them per strand, evenly spaced along its arc.
  float nS = max(1.0, floor(st.len / PITCH + 0.5));
  float pk = st.len / nS;
  float idx = clamp(floor(st.s / pk), 0.0, nS - 1.0);
  float f = st.s - (idx + 0.5) * pk;
  float sw = max(SLEEPER_W, 0.7 * px);
  float along = 1.0 - smoothstep(sw - aa, sw + aa, abs(f));
  float across = 1.0 - smoothstep(SLEEPER_HALF - aa, SLEEPER_HALF + aa, aq);
  // Below ~4 px of pitch the sleepers would only shimmer: fade them to a tone.
  float legible = smoothstep(2.0, 5.0, pk / px);
  float tone = 0.72 + 0.55 * rand(ivec2(int(idx) + int(salt * 977.0), int(st.id) * 13 + int(salt * 31.0)));
  vec3 sleeper = uSleeper * tone * (0.8 + 0.3 * (1.0 - aq / SLEEPER_HALF));
  float ms = along * across * legible;
  col = mix(col, sleeper, ms);
  col = mix(col, col * 0.8 + uSleeper * 0.2, (1.0 - legible) * across * 0.5);

  // Two rails, rounded: the side facing the key light catches it.
  float mr = 1.0 - smoothstep(rw - aa, rw + aa, rq);
  float t = clamp((aq - 0.5 * GAUGE) / rw, -1.0, 1.0);
  vec2 out2 = st.nrm * sign(st.q) * t * 0.85;
  vec3 N = normalize(vec3(out2, 0.55));
  vec3 L = normalize(vec3(-0.45, 0.6, 0.7));
  vec3 H = normalize(L + vec3(0.0, 0.0, 1.0));
  float diffuse = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), 36.0);
  vec3 rail = (uRail * (0.09 + 0.24 * diffuse) + vec3(spec * 0.20)) * (0.30 + 0.70 * gGain);
  col = mix(col, rail, mr);
  return col;
}

vec3 tile(int state, vec2 u, float n, vec2 g, float px, vec3 col, float salt) {
  if (state == 2) {
    // The crossing: n straight strands each way. Which is on top alternates
    // by cell, so a diamond crossing reads as woven rails, not a blot.
    Strand v, h;
    v.q = u.x - (floor(u.x) + 0.5); v.s = u.y; v.len = n; v.nrm = vec2(1.0, 0.0); v.id = floor(u.x);
    h.q = u.y - (floor(u.y) + 0.5); h.s = u.x; h.len = n; h.nrm = vec2(0.0, 1.0); h.id = floor(u.y) + 8.0;
    bool vFirst = ((int(floor(u.x)) + int(floor(u.y))) & 1) == 0;
    col = layer(vFirst ? v : h, col, g, px, salt);
    return layer(vFirst ? h : v, col, g, px, salt);
  }
  vec2 c0 = state == 0 ? vec2(0.0) : vec2(n, 0.0);
  vec2 c1 = state == 0 ? vec2(n) : vec2(0.0, n);
  Strand a = arcOf(u, n, c0);
  Strand b = arcOf(u, n, c1);
  b.id += 4.0;
  return layer(abs(a.q) < abs(b.q) ? a : b, col, g, px, salt);
}

// The composition: a key-light pool that drifts across the wall, and slow
// low-frequency dimming, so a stretch of the layout can rest the eye. The
// floor keeps a quiet region dim track, not a black patch (ADR 0024).
float lightGain(vec2 p) {
  vec2 d = (p - uKey) / vec2(0.30 + 0.24 * uHalfW, 0.7);
  float key = exp(-dot(d, d));
  float m = 0.5 + 0.5 * (0.55 * sin(p.x * 2.1 + 0.031 * iTime + uPhase.x)
                       + 0.30 * sin(p.x * 3.9 - 0.047 * iTime + uPhase.y + 1.7 * p.y)
                       + 0.15 * sin(p.y * 5.0 + uPhase.z));
  m = smoothstep(0.12, 0.88, m);
  return 0.14 + 0.86 * clamp(0.80 * key + 0.50 * m * m, 0.0, 1.0);
}

void main() {
  vec2 p = (gl_FragCoord.xy - 0.5 * iResolution.xy) / iResolution.y;
  vec2 g = p / uCell + 0.5 * uGrid;
  float px = 1.0 / (iResolution.y * uCell);

  gGain = lightGain(p);
  vec3 col = uGround * (0.70 + 0.55 * vnoise(g * 0.35) + 0.25 * vnoise(g * 1.9));

  ivec2 c = ivec2(floor(g));
  if (c.x >= 0 && c.y >= 0 && c.x < int(uGrid.x) && c.y < int(uGrid.y)) {
    vec4 t = texelFetch(uTile, c, 0) * 255.0;
    float n = float(1 << int(t.r + 0.5));
    int now = int(t.g + 0.5);
    int was = int(t.b + 0.5);
    float done = t.a / 255.0;
    vec2 org = floor(g / n) * n;
    vec2 u = g - org;
    float salt = rand(ivec2(org));
    vec3 a = tile(now, u, n, g, px, col, salt);
    if (done < 0.999) {
      vec3 b = tile(was, u, n, g, px, col, salt);
      a = mix(b, a, smoothstep(0.0, 1.0, done));
    }
    col = a;
  }
  outColor = vec4(col * gGain * uLum, 1.0);
}
