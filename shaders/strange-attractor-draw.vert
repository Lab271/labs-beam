// Ported from labs-input-viewer's strange-attractor.js DRAW_VERT; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
uniform sampler2D uState;
uniform float uSide;
uniform float uScale;
uniform float uAspect;
out float vIdx;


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

void main() {
  int id = gl_VertexID;
  int x = id % int(uSide);
  int y = id / int(uSide);
  vec2 uv = (vec2(float(x), float(y)) + 0.5) / uSide;
  vec2 p = texture(uState, uv).xy;
  // Clifford output spans roughly [-3,3] on both axes -- it is an intrinsically
  // square attractor. Mapping it to world space keeps it square on any display;
  // the old p/3.0 wrote clip space directly, so on the 5:1 wall it was
  // squashed to a fifth of its height (issue #114).
  //
  // 0.46 rather than 0.5 leaves a small margin: the drifting a,b,c,d change the
  // attractor's extent, so a tight fit clipped it on some parameter sets.
  gl_Position = clipFromWorld(p * (0.46 / 3.0), uAspect);
  gl_PointSize = 1.0 * uScale;
  vIdx = float(id) / (uSide * uSide);
}
