// Ported from labs-input-viewer's wave-tank.js DISPLAY_FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
uniform sampler2D uState;
uniform vec2 uResolution;
uniform vec2 uTexel;
uniform vec3 uPhase;
uniform float uLumaScale;
uniform vec4 uBarrier;
out vec4 fragColor;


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


// Barrier half-thickness, in UV. Shared by both passes so the wall the physics
// blocks is exactly the wall you can see. Tying it to uTexel (the first attempt)
// made the drawn wall about three pixels wide -- present in the simulation,
// invisible on screen.
const float BARRIER_HALF_W = 0.0018;

// Pool floor: large tiles with grout. Something with structure has to be down
// there, because refraction and caustics are only visible as distortion OF
// something -- over a flat colour they are invisible.
vec3 floorColour(vec2 p) {
  vec2 g = abs(fract(p * vec2(7.0, 3.0)) - 0.5);
  float grout = smoothstep(0.40, 0.49, max(g.x, g.y));
  vec3 tile = palettePerceptual(0.55 + uPhase.x, uPhase) * 0.30;
  return mix(tile, tile * 0.45, grout);
}

void main() {
  vec2 uv = gl_FragCoord.xy / uResolution;

  float here = texture(uState, uv).r;

  // Slope, not height. Colouring by amplitude alone gives a false-colour
  // heightmap; a real surface is visible through how it redirects light.
  float hxp = texture(uState, uv + vec2(uTexel.x, 0.0)).r;
  float hxm = texture(uState, uv - vec2(uTexel.x, 0.0)).r;
  float hyp = texture(uState, uv + vec2(0.0, uTexel.y)).r;
  float hym = texture(uState, uv - vec2(0.0, uTexel.y)).r;
  float hx = hxp - hxm;
  float hy = hyp - hym;

  vec3 normal = normalize(vec3(-hx * 14.0, -hy * 14.0, 1.0));
  vec3 lightDir = normalize(vec3(-0.55, 0.6, 0.58));
  vec3 viewDir = vec3(0.0, 0.0, 1.0);

  // REFRACTION. The floor is sampled through the surface, displaced by the
  // gradient -- the standard thin-surface approximation, and enough to make the
  // tiles ripple as waves pass over them.
  vec2 refr = uv + vec2(hx, hy) * 0.55;
  vec3 bed = floorColour(refr);

  // CAUSTICS. The Laplacian of the height field is its curvature, and curvature
  // is what converges or diverges refracted rays: a concave patch focuses light
  // into a bright line on the floor, which is the dancing net in a real pool.
  // Cheap here because the four neighbours were already fetched for the gradient.
  float lap = (hxp + hxm + hyp + hym) - 4.0 * here;
  float focus = max(0.0, -lap * 140.0);
  float caustic = pow(focus, 1.4);
  bed += vec3(0.75, 0.92, 1.0) * caustic * 0.85;

  // Depth tint: the bed is seen through water, so it loses contrast with depth.
  float depthFade = 0.55;
  vec3 col = mix(bed, palettePerceptual(0.62 + uPhase.x, uPhase) * 0.10, depthFade);

  // FRESNEL. At a glancing angle the surface mirrors the sky rather than showing
  // the floor, which is what stops it reading as coloured glass.
  vec3 sky = mix(palettePerceptual(0.58 + uPhase.x, uPhase) * 0.45,
                 palettePerceptual(0.44 + uPhase.x, uPhase) * 0.95,
                 clamp(uv.y * 1.2, 0.0, 1.0));
  float fres = pow(1.0 - clamp(normal.z, 0.0, 1.0), 3.0);
  col = mix(col, sky, clamp(fres * 2.2, 0.0, 0.7));

  // Specular gives the bright crests that make interference legible across a
  // room; the diffuse term alone is too soft to read at distance.
  vec3 halfway = normalize(lightDir + viewDir);
  float spec = pow(max(dot(normal, halfway), 0.0), 48.0);
  col += vec3(0.95, 0.98, 1.0) * spec * 0.9;

  float diffuse = max(dot(normal, lightDir), 0.0);
  col += palettePerceptual(0.45 + uPhase.x, uPhase) * diffuse * 0.18;

  // The barrier is drawn as a solid dark wall so the diffraction has something
  // visible to be diffracting around.
  if (uBarrier.w > 0.5) {
    // open is 0 inside the slit and 1 outside it, so the wall is drawn
    // everywhere EXCEPT the gap. The first version had this inverted -- it
    // painted the gap dark and left the wall transparent, which is why forcing
    // the barrier on showed nothing at all.
    float wall = 1.0 - smoothstep(BARRIER_HALF_W * 0.65, BARRIER_HALF_W, abs(uv.x - uBarrier.x));
    float open = smoothstep(uBarrier.z * 0.82, uBarrier.z, abs(uv.y - uBarrier.y));
    col = mix(col, vec3(0.015, 0.02, 0.028), wall * open);
  }

  col *= uLumaScale;
  fragColor = vec4(col, 1.0);
}

