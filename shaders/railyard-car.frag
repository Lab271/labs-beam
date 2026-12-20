// Beam's own shader (#38): Railyard's cars, fragment stage. Stylised: a lit head, window strips, dark gaps between cars.
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
in vec2 vPos;
in vec4 vStyle;
in vec2 vHalf;
in vec2 vLight;
uniform int uPass;      // 0 shadow, 1 body, 2 headlight
uniform float uCell;    // world units per fine cell
uniform float uBeam;
uniform float uLum;
out vec4 outColor;

// Rounded box with a radius per corner: r.x is +x+y, y +x-y, z -x+y, w -x-y.
float sdBox(vec2 p, vec2 b, vec4 r) {
  vec2 rr = p.x > 0.0 ? r.xy : r.zw;
  float rad = p.y > 0.0 ? rr.x : rr.y;
  vec2 q = abs(p) - b + rad;
  return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rad;
}

vec3 hsv(float h, float s, float v) {
  vec3 k = clamp(abs(fract(h + vec3(0.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0 - 3.0) - 1.0, 0.0, 1.0);
  return v * mix(vec3(1.0), k, s);
}

void main() {
  float role = vStyle.y;
  bool leads = role == 1.0 || role == 3.0;
  bool ends = role == 2.0 || role == 3.0;
  float rSmall = 0.22 * vHalf.y;
  float rNose = 0.95 * vHalf.y;
  vec4 R = vec4(leads ? rNose : rSmall, leads ? rNose : rSmall, ends ? 0.7 * vHalf.y : rSmall, ends ? 0.7 * vHalf.y : rSmall);

  if (uPass == 0) {
    // A soft shadow, thrown away from the key light.
    vec2 q = vPos + vLight * 0.045 * uCell;
    float d = sdBox(q, vHalf, R);
    float a = 0.55 * (1.0 - smoothstep(-0.03 * uCell, 0.10 * uCell, d));
    outColor = vec4(0.0, 0.0, 0.0, a);
    return;
  }

  if (uPass == 2) {
    // Light thrown along the rails ahead of the head: premultiplied with no
    // alpha, so it adds, and the bloom picks it up.
    float t = clamp((vPos.x - vHalf.x) / uBeam, 0.0, 1.0);
    // A short pool of light on the rails just ahead of the head. It is
    // too short to leave the track on a curve, and it has no edge to read
    // as a beam: it is where the lamps land.
    float halfw = vHalf.y * (1.1 + 0.5 * t);
    float across = exp(-2.0 * pow(vPos.y / halfw, 2.0));
    float fall = pow(1.0 - t, 1.6);
    vec3 col = vec3(1.0, 0.88, 0.66) * (1.5 * fall * across);
    outColor = vec4(col * uLum, 0.0);
    return;
  }

  float d = sdBox(vPos, vHalf, R);
  float aa = fwidth(d) + 1e-6;
  float cover = 1.0 - smoothstep(-aa, aa, d);
  if (cover <= 0.0) { outColor = vec4(0.0); return; }

  float cyl = clamp(vPos.y / vHalf.y, -1.0, 1.0);
  float ax = vPos.x / vHalf.x;             // -1 at the rear, +1 at the nose
  float rnd = vStyle.w;

  // Paint: saturated and mid-toned, so a car stands out from the dark track.
  vec3 paint = pow(hsv(vStyle.x, 0.85, 0.85), vec3(2.2));
  float shade = 0.78 + 0.32 * cyl * vLight.y;
  vec3 col = paint * shade;
  // A pale roof stripe down the middle.
  float stripe = 1.0 - smoothstep(0.16, 0.26, abs(cyl));
  col = mix(col, vec3(0.55) * shade, 0.30 * stripe);

  // The window strip: a lit band along each side, broken by pillars.
  float wy = smoothstep(0.50, 0.58, abs(cyl)) * (1.0 - smoothstep(0.80, 0.88, abs(cyl)));
  float wx = fract((ax * 0.5 + 0.5) * 4.0);
  float wm = smoothstep(0.07, 0.14, wx) * (1.0 - smoothstep(0.86, 0.93, wx));
  vec3 lit = vec3(1.0, 0.78, 0.46) * (0.75 + 0.35 * rnd);
  col = mix(col, lit, wy * wm * (1.0 - float(leads) * smoothstep(0.45, 0.55, ax)));

  if (leads) {
    // The cab: a dark windscreen with a pale glint, and two lamps.
    float ws = smoothstep(0.48, 0.55, ax) * (1.0 - smoothstep(0.80, 0.92, abs(cyl)));
    ws *= 1.0 - smoothstep(0.93, 0.99, ax);
    vec3 glass = vec3(0.012, 0.03, 0.06) + vec3(0.10, 0.14, 0.2) * smoothstep(0.7, 1.0, cyl * 0.7 + (ax - 0.5));
    col = mix(col, glass, ws);
    for (int i = 0; i < 2; i++) {
      vec2 lp = vec2(vHalf.x * 0.94, (i == 0 ? 0.55 : -0.55) * vHalf.y);
      float lamp = 1.0 - smoothstep(0.07 * vHalf.y, 0.15 * vHalf.y, length(vPos - lp));
      col += vec3(1.0, 0.92, 0.75) * 6.0 * lamp;
    }
  }
  if (ends) {
    for (int i = 0; i < 2; i++) {
      vec2 lp = vec2(-vHalf.x * 0.94, (i == 0 ? 0.55 : -0.55) * vHalf.y);
      float lamp = 1.0 - smoothstep(0.06 * vHalf.y, 0.14 * vHalf.y, length(vPos - lp));
      col += vec3(1.0, 0.10, 0.05) * 2.6 * lamp;
    }
  }

  // A dark rim, so adjacent cars and the track behind keep their edges.
  col *= 1.0 - 0.55 * smoothstep(-0.035 * uCell, 0.0, d);
  outColor = vec4(col * uLum * cover, cover);
}
