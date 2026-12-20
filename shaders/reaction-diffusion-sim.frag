// Ported from labs-input-viewer's reaction-diffusion.js SIM_FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
uniform sampler2D uState;
uniform sampler2D uParam;
uniform vec2 uTexel;
uniform vec2 uGrid;         // grid size in cells, for cell-space distances
uniform vec4 uSeedSeg;      // seed stroke endpoints in uv
uniform float uSeedRadius;  // stroke radius in cells; <= 0 disables
uniform float uSeedFeedMax; // reseeding only ignites below this feed rate
out vec4 outState;

// Distance from p to segment ab. Used in cell space so the splat is round on
// the wall, where a uv-space radius would be a 5:1 ellipse.
float sdSegment(vec2 p, vec2 a, vec2 b) {
  vec2 pa = p - a, ba = b - a;
  float h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
  return length(pa - ba * h);
}

void main() {
  vec2 uv = gl_FragCoord.xy * uTexel;
  // Neighbours are kept separately rather than accumulated straight into the
  // Laplacian because the upwind advection term below needs the individual
  // axis neighbours. Sampling is toroidal: the caller sets REPEAT, so a read
  // past an edge lands on the opposite side instead of a clamped duplicate.
  vec2 s  = texture(uState, uv).xy;
  vec2 xl = texture(uState, uv - vec2(uTexel.x, 0.0)).xy;
  vec2 xr = texture(uState, uv + vec2(uTexel.x, 0.0)).xy;
  vec2 yd = texture(uState, uv - vec2(0.0, uTexel.y)).xy;
  vec2 yu = texture(uState, uv + vec2(0.0, uTexel.y)).xy;
  vec2 dl = texture(uState, uv + vec2(-uTexel.x, -uTexel.y)).xy;
  vec2 dr = texture(uState, uv + vec2( uTexel.x, -uTexel.y)).xy;
  vec2 ul = texture(uState, uv + vec2(-uTexel.x,  uTexel.y)).xy;
  vec2 ur = texture(uState, uv + vec2( uTexel.x,  uTexel.y)).xy;

  // 9-point Laplacian with the standard 0.2 / 0.05 weights.
  vec2 lap = (xl + xr + yd + yu) * 0.2 + (dl + dr + ul + ur) * 0.05 - s;

  vec4 par = texture(uParam, uv);
  float feed = par.x, kill = par.y;
  vec2 vel = par.zw;

  // Upwind advection. A central difference would be unconditionally unstable
  // here; taking the difference from whichever neighbour is upstream is stable
  // for |v| < 1 cell/step and only adds a numerical diffusion of |v|/2, which
  // at the speeds used is three orders of magnitude below dB.
  vec2 gx = vel.x > 0.0 ? (s - xl) : (xr - s);
  vec2 gy = vel.y > 0.0 ? (s - yd) : (yu - s);
  vec2 adv = vel.x * gx + vel.y * gy;

  float A = s.x, B = s.y;
  // Canonical Gray-Scott diffusion rates (Karl Sims). Higher rates diffuse
  // the field to a uniform value within a few steps -> solid color, so keep
  // these modest. The 2:1 ratio between them is what makes the system pattern
  // at all -- it is Turing's short-range activator, long-range inhibitor.
  float dA = 0.2097, dB = 0.105;
  float reaction = A * B * B;
  float na = A + (dA * lap.x - reaction + feed * (1.0 - A)) - adv.x;
  float nb = B + (dB * lap.y + reaction - (kill + feed) * B) - adv.y;

  // Seeding stroke: a soft-edged capsule rather than the old hard disc, so a
  // reseed does not announce itself as a perfect circle appearing from nowhere.
  //
  // Gated on the LOCAL parameters, which is the whole reason the reseed is safe
  // now that the field varies. Low-feed regimes (solitons, moving spots)
  // genuinely burn out and need re-ignition; high-feed ones (coral, u-skate)
  // already fill their zone, and igniting them again is what turned a long run
  // into an undifferentiated sheet of texture. The second gate is the existence
  // bound itself: igniting inside a quench zone would only produce a splat that
  // fades over the next second, which reads as a glitch.
  if (uSeedRadius > 0.0) {
    vec2 cell = uv * uGrid;
    float d = sdSegment(cell, uSeedSeg.xy * uGrid, uSeedSeg.zw * uGrid);
    float m = 1.0 - smoothstep(uSeedRadius * 0.55, uSeedRadius, d);
    m *= 1.0 - smoothstep(uSeedFeedMax * 0.85, uSeedFeedMax, feed);
    m *= smoothstep(0.0, 0.004, sqrt(feed) * 0.5 - feed - kill);
    nb = max(nb, m);
    na = min(na, mix(1.0, 0.25, m));
  }

  outState = vec4(clamp(na, 0.0, 1.0), clamp(nb, 0.0, 1.0), 0.0, 1.0);
}
