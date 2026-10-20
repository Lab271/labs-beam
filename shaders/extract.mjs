// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
// Regenerates the screensaver shaders and the post-FX passes from the Electron Input Viewer's
// sources (LAB271/labs-input-viewer), so the two cannot drift by hand-copying:
//
//   node shaders/extract.mjs [path/to/labs-input-viewer]
//
// The checkout defaults to ../labs-input-viewer beside this repo.
import { readFileSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'

const here = dirname(fileURLToPath(import.meta.url))
const electron = process.argv[2] ?? join(here, '../../labs-input-viewer')
const savers = join(electron, 'input_viewer_electron/src/renderer/screensavers')
const { GLSL } = await import(join(savers, 'glsl-lib.js'))

// The pure fragment-shader savers (ADR 0026). Their render options (bloom,
// tonemap, exposure, antialias) are transcribed in shader_saver.rs.
// Bicycle Horizon is left out on purpose (2026-10-13): not wanted on the wall.
const SAVERS = ['plasma', 'flow-field', 'julia-family', 'burning-ship', 'moire']

// The SHADER template is *evaluated*, not regex-substituted: some interpolate
// module constants (julia-family's WINDOW_RANGE), and evaluating also applies
// the template's own escapes exactly as the browser does. The module body runs
// with its imports removed and everything from `export default` on dropped,
// so only its top-level constants are defined -- no GL, no DOM.
for (const name of SAVERS) {
  const src = readFileSync(join(savers, `${name}.js`), 'utf8')
  const body = src
    .replace(/^import .*$/gm, '')
    .replace(/^export default[\s\S]*$/m, '')
  const glsl = new Function('GLSL', `${body}\nreturn SHADER`)(GLSL)
  if (typeof glsl !== 'string' || !glsl.includes('mainImage')) throw new Error(`${name}: no SHADER with mainImage`)
  writeFileSync(join(here, `${name}.frag`),
    `// GENERATED from labs-input-viewer's ${name}.js by extract.mjs -- do not edit.\n` + glsl)
  console.log(`${name}.frag: ${glsl.split('\n').length} lines`)
}

// Weather is multi-pass (sky, instanced precipitation), so its shaders are
// complete programs rather than one mainImage. Same evaluation, but its
// imports span several lines and it exports helpers, so both are stripped
// before the body runs. The glyph-atlas readout is not extracted: weather.rs
// draws it with egui's painter (ADR 0029).
{
  const src = readFileSync(join(savers, 'weather.js'), 'utf8')
  const body = src
    .replace(/^import[\s\S]*?from '[^']+'$/gm, '')
    .replace(/^export default[\s\S]*$/m, '')
    .replace(/^export /gm, '')
  const shaders = new Function('GLSL', `${body}\nreturn { SKY_FRAG, DROP_VERT, DROP_FRAG }`)(GLSL)
  for (const [name, file] of [['SKY_FRAG', 'weather-sky.frag'], ['DROP_VERT', 'weather-drop.vert'], ['DROP_FRAG', 'weather-drop.frag']]) {
    const glsl = shaders[name]
    if (!glsl.startsWith('#version 300 es\nprecision highp float;')) throw new Error(`weather ${name}: unexpected header`)
    writeFileSync(join(here, file),
      `// GENERATED from labs-input-viewer's weather.js ${name} by extract.mjs -- do not edit.\n` +
      glsl.replace('#version 300 es\nprecision highp float;', '#version 330 core') + '\n')
    console.log(`${file}: ${glsl.split('\n').length} lines`)
  }
}

// Savers whose JS draws its own passes (issue #10): their shaders are module
// constants, written out as complete programs, and the orchestration around
// them is rewritten in Rust (voronoi.rs, metaballs.rs, starfield.rs,
// reaction_diffusion.rs, wave_tank.rs, strange_attractor.rs). Same evaluation as Weather -- the templates
// interpolate module constants such as MAX_BLOBS and Z_SPAN, so they are
// evaluated, never regex-substituted.
const PROGRAMS = {
  'voronoi': { FRAG: 'voronoi.frag' },
  'metaballs': { FRAG: 'metaballs.frag' },
  'starfield': { NEBULA_FRAG: 'starfield-nebula.frag', STAR_VERT: 'starfield-star.vert', STAR_FRAG: 'starfield-star.frag' },
  'reaction-diffusion': { PARAM_FRAG: 'reaction-diffusion-param.frag', SIM_FRAG: 'reaction-diffusion-sim.frag', DISPLAY_FRAG: 'reaction-diffusion-display.frag' },
  'wave-tank': { SIM_FRAG: 'wave-tank-sim.frag', DISPLAY_FRAG: 'wave-tank-display.frag' },
  'strange-attractor': { SIM_FRAG: 'strange-attractor-sim.frag', DRAW_VERT: 'strange-attractor-draw.vert', DRAW_FRAG: 'strange-attractor-draw.frag', FADE_FRAG: 'strange-attractor-fade.frag' },
}
for (const [saver, consts] of Object.entries(PROGRAMS)) {
  const src = readFileSync(join(savers, `${saver}.js`), 'utf8')
  const body = src
    .replace(/^import[\s\S]*?from '[^']+'$/gm, '')
    .replace(/^export default[\s\S]*$/m, '')
    .replace(/^export /gm, '')
  const names = Object.keys(consts)
  const shaders = new Function('GLSL', `${body}\nreturn { ${names.join(', ')} }`)(GLSL)
  for (const name of names) {
    const glsl = shaders[name]
    const header = '#version 300 es\nprecision highp float;'
    if (typeof glsl !== 'string' || !glsl.startsWith(header)) throw new Error(`${saver} ${name}: unexpected header`)
    writeFileSync(join(here, consts[name]),
      `// GENERATED from labs-input-viewer's ${saver}.js ${name} by extract.mjs -- do not edit.\n` +
      glsl.replace(header, '#version 330 core') + '\n')
    console.log(`${consts[name]}: ${glsl.split('\n').length} lines`)
  }
}

// The post-FX passes are module-private constants, so they are pulled out of
// the source text rather than imported.
const post = readFileSync(join(savers, 'post-fx.js'), 'utf8')
for (const name of ['BRIGHT_PASS', 'DOWNSAMPLE', 'UPSAMPLE', 'COMPOSITE']) {
  const m = post.match(new RegExp(`const ${name} = \`([\\s\\S]*?)\``))
  if (!m) throw new Error(`${name} not found in post-fx.js`)
  // GLSL ES 3.00 -> desktop GLSL 3.30, which is what egui's glow backend gets.
  const glsl = m[1].replace('#version 300 es\nprecision highp float;', '#version 330 core')
  const file = `post-${name.toLowerCase().replace('_pass', '')}.frag`
  writeFileSync(join(here, file),
    `// GENERATED from post-fx.js ${name} by extract.mjs -- do not edit.\n` + glsl + '\n')
  console.log(file)
}
