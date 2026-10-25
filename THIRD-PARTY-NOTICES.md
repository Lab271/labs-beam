# Third-party notices

Code that is copied into Beam's own source, as opposed to the dependencies
that `THIRD-PARTY-LICENSES.html` lists.

## webgl-noise

Used in `shaders/flow-field.frag`, `metaballs.frag`, `plasma.frag`,
`reaction-diffusion-param.frag`, `starfield-nebula.frag`, `voronoi.frag` and
`weather-sky.frag` (simplex noise: `mod289`, `permute289`, `taylorInvSqrt`,
`snoise`, `snoised`). Source: <https://github.com/stegu/webgl-noise>. MIT licence:

```
Copyright (C) 2011 by Ashima Arts (Simplex noise)
Copyright (C) 2011-2016 by Stefan Gustavson (Classic noise and others)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

## Inigo Quilez

`shaders/voronoi.frag` (two-pass distance to the cell border) and
`shaders/plasma.frag` (the rotation and the erosion term of the fBM with
derivatives) follow constructions published by Inigo Quilez:

- <https://iquilezles.org/articles/voronoilines/>
- <https://iquilezles.org/articles/morenoise/>

The articles state no licence for their code.
