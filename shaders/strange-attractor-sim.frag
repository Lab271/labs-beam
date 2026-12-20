// Ported from labs-input-viewer's strange-attractor.js SIM_FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
uniform sampler2D uState;  // xy = point position
uniform vec2 uTexel;
uniform vec4 uParams;      // a, b, c, d
out vec4 outState;
void main() {
  vec2 uv = gl_FragCoord.xy * uTexel;
  vec2 p = texture(uState, uv).xy;
  float a = uParams.x, b = uParams.y, c = uParams.z, d = uParams.w;
  vec2 np = vec2(
    sin(a * p.y) + c * cos(a * p.x),
    sin(b * p.x) + d * cos(b * p.y)
  );
  outState = vec4(np, 0.0, 1.0);
}
