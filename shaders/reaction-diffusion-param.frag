// Ported from labs-input-viewer's reaction-diffusion.js PARAM_FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0 AND MIT
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271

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

uniform vec2 uTexel;
uniform float uTime;
uniform float uAspect;
uniform vec4 uFeeds;       // three active regimes plus the quench point
uniform vec4 uKills;       // ... and their kill values
uniform vec4 uBias;        // per-component area bias, in log-weight units
uniform float uFieldScale; // regime zones per screen height
uniform vec2 uFieldOrigin; // per-activation offset into the noise field
uniform float uFlowScale;  // curl-noise frequency relative to the regime field
uniform float uAdvect;     // peak advection speed, cells per substep
out vec4 outParam;

// Seamlessly tiling gradient noise over the unit square.
//
// This has to tile, and it is not a nicety. The simulation domain is a torus
// (REPEAT on the state texture), so a cell at u=0.999 diffuses into a cell at
// u=0.001. If the parameter field is not periodic, those two neighbours are
// running different chemistry, and a permanent reaction front pins itself to
// the seam -- which the lighting pass then renders as a bright line down all
// four edges. It was clearly visible before this.
//
// The construction is the standard four-copy blend: sample the field at q and
// at q shifted back by each period, then interpolate with u itself. At u.x = 1
// the weight sits entirely on the copy shifted by P.x, which is by definition
// the value at u.x = 0. A uniform offset (the drift below) is applied to all
// four samples, so it does not break the periodicity.
float tileNoise(vec2 u, vec2 P, vec2 offset) {
  u = fract(u);
  vec2 q = u * P + offset;
  float a = snoise(q);
  float b = snoise(q - vec2(P.x, 0.0));
  float c = snoise(q - vec2(0.0, P.y));
  float d = snoise(q - P);
  return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Curl of the tiling field, i.e. treating it as a stream function. Taking the
// curl of a periodic scalar keeps the flow both periodic AND divergence-free,
// so it shears the chemistry without compressing or rarefying it.
vec2 tileCurl(vec2 u, vec2 P, vec2 offset) {
  const float e = 0.004;
  float n1 = tileNoise(u + vec2(0.0, e), P, offset);
  float n2 = tileNoise(u - vec2(0.0, e), P, offset);
  float n3 = tileNoise(u + vec2(e, 0.0), P, offset);
  float n4 = tileNoise(u - vec2(e, 0.0), P, offset);
  return vec2(n1 - n2, -(n3 - n4)) / (2.0 * e);
}

void main() {
  vec2 uv = gl_FragCoord.xy * uTexel;
  // Aspect-corrected periods (issue #114): scaling x by the aspect ratio keeps
  // noise features round, so the wall gets a row of circular zones rather than
  // the same square field stretched 5:1.
  vec2 P = vec2(uAspect, 1.0) * uFieldScale;

  // Four decorrelated fields, each drifting in its own direction. Sharing one
  // drift vector would translate the whole regime map sideways; independent
  // drifts make the zones grow into and displace each other instead, so the
  // composition keeps changing across a 10-minute rotation slot. 0.005 units
  // per second re-arranges the map about once every three minutes.
  vec4 g = vec4(
    tileNoise(uv, P, uFieldOrigin + vec2( 0.0060,  0.0042) * uTime),
    tileNoise(uv, P, uFieldOrigin + vec2(11.31, 4.77) + vec2(-0.0051, 0.0068) * uTime),
    tileNoise(uv, P, uFieldOrigin + vec2(-6.13, 9.21) + vec2( 0.0034, -0.0059) * uTime),
    tileNoise(uv, P, uFieldOrigin + vec2(17.9, -13.4) + vec2(-0.0038, -0.0047) * uTime));

  // Softmax rather than a plain average. An average sits near the centroid of
  // the components almost everywhere, which is one regime again; the
  // exponential lets a single field dominate over most of its zone and confines
  // the blend to the boundaries between them. uBias shifts how much area each
  // component claims.
  //
  // Blends among the three live regimes are guaranteed to stay in the
  // physically useful part of parameter space, because the existence region
  // k < sqrt(f)/2 - f is convex (sqrt(f)/2 - f is concave), so any weighted
  // average of points that each satisfy the bound satisfies it too. That is
  // why blending curated points is safe where sampling (f,k) freely is not.
  //
  // The fourth component deliberately breaks that: it sits OUTSIDE the bound,
  // so B decays to zero wherever it dominates. Without it there is no negative
  // space in the long run -- Gray-Scott grows outward from wherever B exists
  // and, given ten minutes, a live regime fills every cell it can reach. The
  // quench zones are what the pattern has to grow around, and because they
  // drift, structures are continually eaten at one edge and regrown at another.
  vec4 w = exp(g * 3.5 + uBias);
  w /= dot(w, vec4(1.0));

  // Flow field, finer than the regime zones so structures shear within a zone
  // rather than the zone being moved bodily. Softly saturated rather than hard
  // clamped: the raw curl runs to ~20 in these units, and a hard clamp would
  // flatten it to a constant-speed field with no slow water anywhere.
  vec2 v = tileCurl(uv, P * uFlowScale, uFieldOrigin.yx);
  v = v * (uAdvect / (8.0 + length(v)));

  outParam = vec4(dot(w, uFeeds), dot(w, uKills), v);
}
