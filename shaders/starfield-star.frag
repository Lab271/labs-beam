// Ported from labs-input-viewer's starfield.js STAR_FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271

in vec2 vLocal;
in float vHalfSeg;
in float vSize;
in float vDecay;
in vec3 vColor;
out vec4 outColor;

void main() {
  // Distance to the streak's centre line as a capsule: zero along the segment,
  // then radial at the caps. This is what makes the ends round rather than the
  // chopped-off rectangles the old shader drew.
  float dx = max(abs(vLocal.x) - vHalfSeg, 0.0);
  float d2 = (dx * dx + vLocal.y * vLocal.y) / (vSize * vSize);

  // Two Gaussians: a wide one for the halo and a tight one for the core. A
  // single Gaussian either looks like a soft blob or like a hard dot; the sum
  // gives the sharp centre with a skirt that the bloom pass can pick up.
  float core = exp(-3.0 * d2) + 0.5 * exp(-14.0 * d2);

  float along = vHalfSeg > 1e-6 ? clamp(vLocal.x / vHalfSeg, -1.0, 1.0) * 0.5 + 0.5 : 1.0;
  outColor = vec4(vColor * core * exp(-(1.0 - along) * vDecay), 1.0);
}
