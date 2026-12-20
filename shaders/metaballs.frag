// Ported from labs-input-viewer's metaballs.js FRAG; Beam's own source since #10 (2026-10).
#version 330 core
// SPDX-License-Identifier: Apache-2.0 AND MIT
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271

uniform vec3 iResolution;
uniform float iTime;
uniform vec4 uBlobs[24];  // xy = centre (world), z = radius^2, w = hue key
uniform int uCount;
uniform float uHueBase;    // centre of the fluid's hue arc, in turns
uniform float uHueSpread;  // width of that arc, in turns
uniform float uDensity;    // Beer-Lambert sigma scale
uniform float uScatter;    // in-scattering gain
uniform float uRefract;    // refraction displacement gain
uniform float uRipple;     // surface ripple amplitude
uniform vec2 uLamp;        // lamp centre, world space
uniform float uLampR;      // lamp radius, world units (a fraction of the width)
uniform float uLampGain;
uniform float uCaustic;
uniform float uLum;
out vec4 outColor;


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


const float EPS = 1e-4;
const float ISO = 0.600;

// Thin bright filaments, the pattern light makes on the floor of a pool.
//
// |noise| has a crease along every zero crossing of the noise; raising that
// crease to a power thins it into a filament. Two layers, the second
// domain-warped by the first so they do not cross on a regular lattice.
//
// The layers are MULTIPLIED as well as summed, and that is the whole look. Two
// summed ridge fields draw two independent sets of closed loops, which read as
// worms crawling on the backdrop — the first two attempts both did exactly
// that. The product lights up only where two ridges cross, giving bright knots
// strung along dimmer filaments, which is what a caustic web actually is.
//
// The domain is anisotropic (x compressed relative to y) so the filaments run
// long and horizontal, with the frame rather than across it. Frequencies are in
// world units and low — a filament is ~150px wide on the 6000x1200 wall — so
// nothing here can crawl or alias.
float caustics(vec2 q, float t) {
  vec2 w = q * vec2(1.9, 3.6) + vec2(t * 0.021, -t * 0.014);
  float a = snoise(w);
  float b = snoise(w * 1.63 + vec2(4.7, -2.3) + a * 0.45);
  float ridgeA = pow(clamp(1.0 - abs(a), 0.0, 1.0), 6.0);
  float ridgeB = pow(clamp(1.0 - abs(b), 0.0, 1.0), 6.0);
  return ridgeA * 0.55 + ridgeA * ridgeB * 2.4;
}

// The room behind the fluid. Also the source the refraction samples, which is
// why it has to have structure: bending a flat field produces a flat field.
//
// Issue #88 wanted washout headroom and the old code answered it with a flat
// tinted grey. The answer here is a bright *localised* source plus caustics on
// an otherwise near-black floor: the same headroom, from something to look at.
vec3 backdrop(vec2 q, float t) {
  vec2 ext = worldExtent(iResolution.x / iResolution.y);

  // Vertical gradient. Both ends are dark — the bottom is fractionally warmer,
  // which reads as depth rather than as a tint because it never gets near grey.
  float v = clamp(q.y / (2.0 * ext.y) + 0.5, 0.0, 1.0);
  vec3 col = mix(vec3(0.018, 0.019, 0.028), vec3(0.003, 0.005, 0.013),
                 smoothstep(0.0, 1.0, v));

  // The lamp. One broad soft source drifting behind the fluid, which is what
  // gives a 5:1 frame a bright end and a dark end instead of a uniform field,
  // and what the refraction has something to bend. Two Gaussians rather than a
  // disc: no edge, so nothing to alias, and a tight core inside a wide halo.
  // Falloff is measured in units of uLampR, which the CPU sets as a fraction of
  // the world WIDTH. A radius fixed in world units is a pool on the 5:1 wall
  // and a full-frame wash at 16:9 — and a full-frame warm wash is precisely the
  // flat brown field this rewrite exists to remove. Scaling with the frame
  // keeps it a pool at both aspects, with genuinely black space beside it.
  vec2 dl = q - uLamp;
  float s = dot(dl, dl) / (uLampR * uLampR);
  float lamp = exp(-s * 4.0) * 0.62 + exp(-s * 1.0) * 0.18;
  col += uLampGain * lamp * vec3(1.00, 0.70, 0.44);

  // Caustics, gated on the lamp. Light has to come from somewhere for a caustic
  // to exist, and gating them keeps the dark end of the wall genuinely dark
  // instead of textured everywhere at equal strength.
  col += uCaustic * caustics(q, t) * exp(-s * 0.85) * vec3(0.50, 0.68, 1.00);

  // Per-axis vignette. A radial one is wrong at 5:1 — it would darken the outer
  // thirds of the wall to nothing. Cubed, so it only bites near the edges.
  float vx = 1.0 - 0.50 * pow(clamp(abs(q.x) / ext.x, 0.0, 1.0), 3.0);
  float vy = 1.0 - 0.38 * pow(clamp(abs(q.y) / ext.y, 0.0, 1.0), 3.0);
  return col * vx * vy;
}

// Environment sampled by the reflected direction: a dark room with one bright
// source above. The Fresnel rim picks up a glint that slides as the surface
// curves, rather than a flat tint, and the glint is written well above 1.0 so
// the bloom has something real to select.
//
// Under an orthographic view the reflected ray turns to face *away* from the
// camera as the surface approaches its silhouette (n.z -> 0 gives rd.z -> -1),
// so at the rim it is looking back into the scene. Blending toward the local
// backdrop there is both what the geometry says and what fixes the look: a
// constant dark sky drew a uniform grey outline around every blob, which read
// as a sticker edge rather than as a meniscus. Now the rim is bright where it
// sits over the lamp and dark where it does not.
// Capillary ripple on the surface normal.
//
// A perfectly smooth implicit surface reads as moulded plastic, and the tell is
// that every specular highlight is a clean oval. Perturbing the normal by the
// gradient of a slow noise field breaks the highlights up and gives the body
// some internal movement, without touching the silhouette — the amplitude is
// faded out as the surface turns edge-on (n.z -> 0) so the outline stays clean.
//
// The field is coarse (about 200px per ripple on the wall) and drifts slowly,
// which is what keeps it from shimmering or crawling at that size.
vec3 rippleNormal(vec3 n, vec2 q, float t, float amp) {
  const float e = 0.02;
  vec2 w = q * 5.5 + vec2(t * 0.012, t * 0.045);
  float gx = snoise(w + vec2(e, 0.0)) - snoise(w - vec2(e, 0.0));
  float gy = snoise(w + vec2(0.0, e)) - snoise(w - vec2(0.0, e));
  return normalize(n + amp * smoothstep(0.0, 0.30, n.z) * vec3(gx, gy, 0.0));
}

vec3 environment(vec3 rd, vec3 keyDir, vec3 behindCol) {
  vec3 sky = mix(vec3(0.008, 0.012, 0.026), vec3(0.10, 0.13, 0.21),
                 rd.y * 0.5 + 0.5);
  vec3 env = mix(behindCol * 1.25, sky, smoothstep(-0.35, 0.35, rd.z));
  return env + vec3(1.00, 0.86, 0.72) * pow(max(dot(rd, keyDir), 0.0), 48.0) * 5.0;
}

void main() {
  vec2 p = worldFromFrag(gl_FragCoord.xy, iResolution.xy);
  float t = iTime;
  vec3 bg = backdrop(p, t);

  // ---- the field on the z = 0 slice -------------------------------------
  // u0 is the Newton seed: for blob i alone, r^2/(a + u) = ISO solves exactly
  // at u = r^2/ISO - a. Adding the other blobs only raises the field, so the
  // true root is at or above the largest single-blob solution -- which makes
  // this both a valid starting point (F(u0) >= ISO) and a tight one.
  //
  // Starting at u = 0 instead is what put a dimple at the centre of every blob
  // on the first attempt: there F is ~10^2 with a slope of ~10^6, so a Newton
  // step advances u by ~10^-4 and four steps never reach r^2.
  float f0 = 0.0;
  float u0 = 0.0;
  for (int i = 0; i < 24; i++) {
    if (i >= uCount) break;
    vec2 d = p - uBlobs[i].xy;
    float a = dot(d, d) + EPS;
    f0 += uBlobs[i].z / a;
    u0 = max(u0, uBlobs[i].z / ISO - a);
  }

  // Analytic coverage across the silhouette: one field-unit of change per pixel
  // is exactly one pixel of edge. fwidth is evaluated HERE, before the early
  // out below — derivatives taken in control flow that only part of a quad
  // enters are undefined, and this saver's silhouette is where that would show.
  float cov = clamp((f0 - ISO) / max(fwidth(f0), 1e-5) + 0.5, 0.0, 1.0);
  if (cov <= 0.0) {
    outColor = vec4(bg * uLum, 1.0);
    return;
  }

  // ---- solve for the surface height -------------------------------------
  // In u = z^2 the field is sum r_i^2/(a_i + u): decreasing and convex, so a
  // Newton step from a point where F > ISO lands on the tangent, which lies
  // below F, and therefore short of the root. The iterate is monotone upward
  // and always stays inside the surface — no bracketing, no fallback.
  float u = u0;
  for (int k = 0; k < 6; k++) {
    float f = 0.0;
    float fp = 0.0;
    for (int i = 0; i < 24; i++) {
      if (i >= uCount) break;
      vec2 d = p - uBlobs[i].xy;
      float inv = 1.0 / (dot(d, d) + u + EPS);
      float q = uBlobs[i].z * inv;
      f += q;
      fp -= q * inv;
    }
    u = max(u + (f - ISO) / max(-fp, 1e-5), 0.0);
  }
  float z = sqrt(u);

  // Optical thickness. Exact rather than estimated: the field is symmetric
  // about z = 0 and the view is orthographic, so a ray enters at +z and leaves
  // at -z. This is what makes the interior depth physical instead of painted.
  float thickness = 2.0 * z;

  // ---- normal and blob identity at the surface point ---------------------
  vec3 sp = vec3(p, z);
  vec3 grad = vec3(0.0);
  float identNum = 0.0;
  float identDen = 1e-6;
  for (int i = 0; i < 24; i++) {
    if (i >= uCount) break;
    vec3 d = sp - vec3(uBlobs[i].xy, 0.0);
    float a = dot(d, d) + EPS;
    float w = uBlobs[i].z / a;
    // -grad F points out of the surface; the constant factor drops out in the
    // normalize. A true 3D normal, not the screen-space gradient the old code
    // used, which shaded the silhouette and made every blob a bevelled disc.
    grad += w * d / a;
    // Blob identity, weighted by the square of each blob's contribution so a
    // blob keeps its own colour except in the necks between merged ones.
    //
    // A plain weighted mean of the keys, NOT a circular one. Blending hue as a
    // direction on the wheel cancels to zero wherever two near-opposite keys
    // meet, and the resulting atan is discontinuous there -- that showed as
    // hard straight seams cutting across merged blobs on the first attempt.
    float w2 = w * w;
    identNum += w2 * uBlobs[i].w;
    identDen += w2;
  }
  vec3 n = rippleNormal(normalize(grad), p, t, uRipple);

  // BOUNDED BY CONSTRUCTION: a convex combination of keys that are themselves
  // in [0,1), so ident is in [-0.5, 0.5] and continuous everywhere. This is the
  // fix for the rainbow contouring -- the old code indexed the palette by the
  // raw field, which is unbounded and swept most of the wheel inside one blob.
  float ident = identNum / identDen - 0.5;

  // A narrow OKLab arc — two or three neighbouring colours, so the fluid reads
  // as one material with variation in it rather than as a thermal camera.
  // L and C are held constant across the arc, which is the whole reason for
  // working in OKLab: lightness does not pulse as the hue moves.
  vec3 body = oklabRamp(uHueBase + uHueSpread * ident, 0.72, 0.13, 0.0);
  // Chromaticity only, so the absorption below is a pure tint and its strength
  // is set by uDensity alone.
  vec3 tint = clamp(body / max(max(body.r, max(body.g, body.b)), 1e-4), 0.0, 1.0);

  // ---- shade -------------------------------------------------------------
  const vec3 V = vec3(0.0, 0.0, 1.0);   // orthographic: the view ray is +z
  vec3 key = normalize(vec3(-0.42, 0.55, 0.72));
  vec3 fill = normalize(vec3(0.60, -0.35, 0.45));

  // Fresnel-Schlick. F0 = 0.02 is a water/oil interface at normal incidence;
  // the point is that it climbs to 1 at the silhouette, and that climb is most
  // of what makes a surface read as liquid rather than as painted.
  float fres = 0.02 + 0.98 * pow(1.0 - clamp(dot(n, V), 0.0, 1.0), 5.0);

  // Refraction. eta = 1/1.33, air into water. The exit point is displaced along
  // the refracted direction by the distance travelled, so the distortion is
  // strongest through the thick middle and vanishes at the rim — which is the
  // correct way round, and the reason the background needs structure.
  vec3 rdir = refract(-V, n, 1.0 / 1.33);
  vec3 behind = backdrop(p + rdir.xy * thickness * uRefract, t);

  // Beer-Lambert through the measured thickness. sigma is the complement of the
  // body chromaticity, so what survives is tinted toward the fluid's own colour
  // and gets deeper as the fluid gets thicker.
  vec3 trans = exp(-uDensity * (1.0 - tint) * thickness);
  vec3 col = behind * trans;

  // In-scattering: the light that did not make it through, re-emitted in the
  // body colour. Scalar opacity rather than 1 - trans, which would be the
  // complementary colour. Modulated by the lights so thick regions still shade.
  float ndl = max(dot(n, key), 0.0);
  float ndf = max(dot(n, fill), 0.0);
  float opacity = 1.0 - exp(-uDensity * thickness);
  col += body * uScatter * opacity * (0.28 + 0.80 * ndl + 0.22 * ndf);

  // Fresnel-weighted reflection, then a Blinn-Phong specular on top of it so a
  // highlight can be brighter than the environment it sits in. The specular is
  // the only genuinely HDR term in the frame and is what the bloom threshold is
  // set against — written raw into the HDR target, never pre-tonemapped (#140).
  col = mix(col, environment(reflect(-V, n), key, behind), fres);
  // Two lobes: a tight glint plus a broad sheen. A single exponent-90 lobe gave
  // one clean oval per blob and read as moulded plastic; the tight lobe is what
  // a liquid surface actually does, and the wide one is the wet sheen around it.
  vec3 halfV = normalize(key + V);
  float ndh = max(dot(n, halfV), 0.0);
  // The wide lobe is kept weak and fairly tight (40, not 22): a broad sheen at
  // any real strength washes the body colour out of every blob that happens to
  // be lit from behind, which turned the one over the lamp into frosted glass.
  float spec = pow(ndh, 240.0) * 7.0 + pow(ndh, 40.0) * 0.16;
  col += vec3(1.00, 0.93, 0.84) * spec * (0.15 + 0.85 * fres);

  outColor = vec4(mix(bg, col, cov) * uLum, 1.0);
}
