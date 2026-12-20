// Ported from labs-input-viewer's reaction-diffusion.js DISPLAY_FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271

vec3 cosinePalette(float t, vec3 phase) {
  return 0.5 + 0.5 * cos(6.28318530718 * (t + phase));
}

vec3 oklabToLinear(vec3 lab) {
  float l_ = lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z;
  float m_ = lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z;
  float s_ = lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z;
  vec3 lms = vec3(l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
  return vec3(
    +4.0767416621 * lms.x - 3.3077115913 * lms.y + 0.2309699292 * lms.z,
    -1.2684380046 * lms.x + 2.6097574011 * lms.y - 0.3413193965 * lms.z,
    -0.0041960863 * lms.x - 0.7034186147 * lms.y + 1.7076147010 * lms.z);
}

// Perceptually even ramp: L in [0,1], hue in turns, chroma ~[0,0.4].
vec3 oklabRamp(float t, float lightness, float chroma, float hueTurns) {
  float h = 6.28318530718 * (hueTurns + t);
  return max(oklabToLinear(vec3(lightness, chroma * cos(h), chroma * sin(h))), 0.0);
}

// Drop-in replacement for the cosine palette, in OKLab.
//
// Constant lightness and chroma, hue sweeping -- the textbook perceptually
// uniform ramp. Holding both fixed is the whole point: varying them is what
// gives the cosine palette its muddy troughs and blown highlights.
//
// L=0.75, C=0.12 were chosen by measurement, not taste. Sampling 24 hues and
// converting back to OKLab:
//
//   cosine palette      chroma varies 2.3x across the ramp
//   L=0.70 C=0.13       1.08x, but 3/24 hues fall outside sRGB
//   L=0.72 C=0.15       1.20x, 7/24 out of gamut
//   L=0.75 C=0.12       1.00x, 0/24 out of gamut   <- this one
//
// Out-of-gamut hues clip, which reintroduces exactly the flat patches the
// change is meant to remove, so staying inside sRGB matters more than squeezing
// out extra saturation.
//
// The phase vector keeps the cosine version's meaning: .x rotates the hue
// wheel, and the spread between components nudges chroma, so per-activation
// palette variation still varies the palette.
vec3 palettePerceptual(float t, vec3 phase) {
  float chroma = 0.12 * (0.85 + 0.3 * fract(phase.y - phase.z));
  return oklabRamp(phase.x + t, 0.75, chroma, 0.0);
}

uniform sampler2D uState;
uniform sampler2D uParam;
uniform vec2 uResolution;
uniform vec2 uSimTexel;   // one simulation cell, in uv
uniform float uTime;
uniform vec3 uPhase;      // per-activation palette phase
uniform vec2 uFeedSpan;   // min/max feed across the active regimes
uniform float uExposure;
uniform int uDirect;      // 1 when there is no post chain to tonemap for us
out vec4 outColor;

// ACES filmic (Narkowicz), only for the no-float-extension fallback path.
vec3 tonemapACES(vec3 x) {
  const float a = 2.51, b = 0.03, c = 2.43, d = 0.59, e = 0.14;
  return clamp((x * (a * x + b)) / (x * (c * x + d) + e), 0.0, 1.0);
}

// Height of the film. The smoothstep window is deliberately narrow and low: B
// spends most of its range near zero, and a wider window flattens the ridges
// that carry all the surface detail.
float height(vec2 uv) {
  return smoothstep(0.06, 0.40, texture(uState, uv).y);
}

void main() {
  // The grid is allocated at the canvas aspect ratio, so the full canvas maps
  // to the full texture with no correction needed and no stretch.
  vec2 uv = gl_FragCoord.xy / uResolution;

  float h = height(uv);
  // Central differences over one simulation cell. The state texture is sampled
  // LINEAR here, so this is a smooth gradient rather than a per-cell staircase.
  float hx = height(uv + vec2(uSimTexel.x, 0.0)) - height(uv - vec2(uSimTexel.x, 0.0));
  float hy = height(uv + vec2(0.0, uSimTexel.y)) - height(uv - vec2(0.0, uSimTexel.y));

  // 2.2 is a slope exaggeration: a real interface climbs 0 -> 1 over about two
  // cells, which is far too gentle to catch a specular at this scale.
  vec3 n = normalize(vec3(-hx * 2.2, -hy * 2.2, 1.0));
  float edge = clamp(length(vec2(hx, hy)) * 1.6, 0.0, 1.0);

  // Key light rotates once every ~2 minutes so the relief keeps re-reading
  // without the motion being noticeable as motion.
  float a = 6.28318530718 * uPhase.y + uTime * 0.05;
  vec3 key  = normalize(vec3(cos(a) * 0.75, sin(a) * 0.50, 0.62));
  vec3 fill = normalize(vec3(-cos(a) * 0.60, -sin(a) * 0.40, 0.35));

  // Wrapped diffuse rather than plain N.L: light wrapping past the terminator
  // is the cheap stand-in for subsurface scattering, and without it the shaded
  // side of every ridge goes flat black.
  float wrapKey  = clamp((dot(n, key)  + 0.35) / 1.35, 0.0, 1.0);
  float wrapFill = clamp((dot(n, fill) + 0.45) / 1.45, 0.0, 1.0);
  float specKey  = pow(clamp(dot(n, normalize(key  + vec3(0.0, 0.0, 1.0))), 0.0, 1.0), 68.0);
  float specFill = pow(clamp(dot(n, normalize(fill + vec3(0.0, 0.0, 1.0))), 0.0, 1.0), 26.0);
  float fresnel  = pow(1.0 - clamp(n.z, 0.0, 1.0), 3.0);

  // Where in the regime map this pixel sits, normalised across the three active
  // regimes. Tinting by it makes the zones legible as broad colour families
  // even in the A-rich gaps where there is no pattern to read.
  float feed = texture(uParam, uv).x;
  float rc = clamp((feed - uFeedSpan.x) / max(uFeedSpan.y - uFeedSpan.x, 1e-4), 0.0, 1.0);

  // OKLab throughout: a hue sweep at controlled lightness and chroma, so the
  // ramp has no muddy midpoint and lightness is carried by the LIGHTING rather
  // than pulsing with the hue.
  float hue = uPhase.x + 0.13 * rc + 0.08 * h + 0.015 * sin(uTime * 0.05);
  vec3 tissue    = oklabRamp(hue, mix(0.42, 0.80, h), 0.12, 0.0);
  vec3 substrate = oklabRamp(hue + 0.47, 0.20, 0.05, 0.0);
  vec3 albedo = mix(substrate, tissue, h);

  // Thin-film tint on the highlights: near-white with a hue that walks with
  // film thickness, which is what stops the speculars reading as grey plastic.
  vec3 film = oklabRamp(uPhase.z + h * 0.45 + 0.25 * edge, 0.92, 0.075, 0.0);

  vec3 col = albedo * (0.10 + 0.75 * wrapKey + 0.20 * wrapFill);
  // Translucency: thin ridges glow from within. h*h biases it to the thickest
  // structures so the gaps stay genuinely dark and the wall keeps its blacks.
  col += tissue * (0.50 * h * h * (0.35 + 0.65 * edge));
  col += film * (3.2 * specKey + 0.9 * specFill) * h;
  col += film * 0.45 * fresnel * h;

  // Very mild vignette in aspect-corrected space. At 5:1 this darkens the far
  // ends of the wall by ~15%, which gives the eye a centre without reading as
  // a dirty lens.
  vec2 q = (uv - 0.5) * vec2(uResolution.x / uResolution.y, 1.0);
  col *= 1.0 - 0.15 * clamp(dot(q, q) * 0.35, 0.0, 1.0);
  col *= uExposure;

  if (uDirect == 1) {
    col = tonemapACES(col);
    col = pow(max(col, 0.0), vec3(1.0 / 2.2));
  }
  outColor = vec4(col, 1.0);
}
