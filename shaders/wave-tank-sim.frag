// Ported from labs-input-viewer's wave-tank.js SIM_FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
uniform sampler2D uState;   // r = current height, g = previous height
uniform vec2 uTexel;
uniform float uDamping;
uniform vec4 uSrcA;         // xy = position (0..1), z = radius in texels, w = amplitude
uniform vec4 uSrcB;
uniform vec4 uBarrier;      // x = centre x (0..1), y = slit centre y, z = slit half height, w = on
out vec4 fragColor;

// Barrier half-thickness, in UV. Shared by both passes so the wall the physics
// blocks is exactly the wall you can see. Tying it to uTexel (the first attempt)
// made the drawn wall about three pixels wide -- present in the simulation,
// invisible on screen.
const float BARRIER_HALF_W = 0.0018;

// A source displaces the surface over a cosine profile. A hard disc injects
// frequencies the grid cannot represent, which spreads as square artefacts.
float sourceAt(vec4 src, vec2 uv, vec2 texel) {
  if (src.z <= 0.0) return 0.0;
  float d = length((uv - src.xy) / texel);
  if (d >= src.z) return 0.0;
  return cos(d / src.z * 1.5707963) * src.w;
}

// The barrier is a vertical wall with a gap. Cells inside it are held at zero,
// exactly like the tank boundary, so a wave reflects off the wall and diffracts
// through the gap -- which is what a wave tank in a physics lab is FOR.
bool insideBarrier(vec2 uv, vec2 texel) {
  if (uBarrier.w < 0.5) return false;
  bool inWall = abs(uv.x - uBarrier.x) < BARRIER_HALF_W;
  bool inSlit = abs(uv.y - uBarrier.y) < uBarrier.z;
  return inWall && !inSlit;
}

void main() {
  vec2 uv = gl_FragCoord.xy * uTexel;

  // Reflective walls: the update only touches interior cells, so the boundary
  // holds its value and ripples bounce. This is the tank look #96 prefers.
  bool edge = uv.x < uTexel.x * 1.5 || uv.x > 1.0 - uTexel.x * 1.5 ||
              uv.y < uTexel.y * 1.5 || uv.y > 1.0 - uTexel.y * 1.5;
  if (edge || insideBarrier(uv, uTexel)) {
    fragColor = vec4(0.0, 0.0, 0.0, 1.0);
    return;
  }

  float here = texture(uState, uv).r;
  float prev = texture(uState, uv).g;

  float n = texture(uState, uv + vec2(0.0, uTexel.y)).r
          + texture(uState, uv - vec2(0.0, uTexel.y)).r
          + texture(uState, uv + vec2(uTexel.x, 0.0)).r
          + texture(uState, uv - vec2(uTexel.x, 0.0)).r;

  // Discrete wave step, second-order. With the neighbourSum/2 - prev form the
  // CFL number is 0.5, so a disturbance travels sqrt(0.5) ~ 0.707 cells per step.
  float next = (n * 0.5 - prev) * uDamping;

  // Sources are applied after the step, so a displacement is genuine rather than
  // something the stencil immediately averages away.
  next -= sourceAt(uSrcA, uv, uTexel);
  next -= sourceAt(uSrcB, uv, uTexel);

  fragColor = vec4(next, here, 0.0, 1.0);
}

