// Beam's own shader (#38): Railyard's cars, vertex stage. One oriented quad per car; pass 0 shadows, 1 bodies, 2 headlights.
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
in vec2 aCorner;
in vec4 aPose;    // centre (world), angle of travel, body length (world)
in vec4 aStyle;   // livery hue (turns), role (0 mid, 1 head, 2 tail, 3 alone), -, per-car random
uniform float uAspect;
uniform float uWidth;   // body width, world
uniform float uMargin;  // how far the quad reaches past the body, for the shadow
uniform float uBeam;    // headlight reach, world
uniform int uPass;
out vec2 vPos;     // car frame, world units: x along the car
out vec4 vStyle;
out vec2 vHalf;    // half the body, car frame
out vec2 vLight;   // direction to the key light, car frame

void main() {
  float L = aPose.w;
  float role = aStyle.y;
  vec2 size;
  vec2 off = vec2(0.0);
  if (uPass == 2) {
    // Only a car that leads has a headlight.
    if (role != 1.0 && role != 3.0) {
      gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
      return;
    }
    size = vec2(uBeam, uWidth * 2.4);
    off = vec2(0.5 * L + 0.5 * uBeam - 0.01, 0.0);
  } else {
    size = vec2(L, uWidth) + 2.0 * uMargin;
  }
  vec2 local = aCorner * size + off;
  float c = cos(aPose.z), s = sin(aPose.z);
  vec2 world = aPose.xy + vec2(c * local.x - s * local.y, s * local.x + c * local.y);
  gl_Position = vec4(world.x * 2.0 / uAspect, world.y * 2.0, 0.0, 1.0);
  vPos = local;
  vStyle = aStyle;
  vHalf = 0.5 * vec2(L, uWidth);
  vec2 ld = normalize(vec2(-0.45, 0.65));
  vLight = vec2(c * ld.x + s * ld.y, -s * ld.x + c * ld.y);
}
