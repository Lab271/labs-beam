// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! Railyard's pure side (#38): a quadtree Truchet lattice read as railway
//! track, and the trains that run on it. No GL, no clock; `railyard.rs`
//! draws what this computes.
//!
//! The lattice is `truchet.js`'s (`buildQuadtree`, `rebuildPaths`,
//! `buildGrid`): a macro cell is [`MACRO`] fine cells across and may split
//! twice, so tiles are 4x4, 2x2 or 1x1 fine cells, and the ports always sit
//! at the midpoints of *fine* cell edges. A coarse tile therefore carries a
//! bundle of `n` parallel strands on each edge (a four-track mainline), a
//! 1x1 tile one (a branch line), and the crossing tile `n` straight strands
//! each way (a diamond crossing). Every strand is a [`Segment`] between two
//! ports, with an exact length: a bundle arc of index `k` is a quarter
//! circle of radius `k + 0.5`, so `pi/2 * (k + 0.5)`; a crossing strand is
//! `n` long.
//!
//! Electron's union-find gives membership, not order, and a train needs
//! order. The same loop that would call `union(a, b)` therefore records an
//! adjacency instead: every port has two slots, one for the strand of each
//! tile it borders. Inside the grid that is exactly degree two, so the port
//! graph is cycles plus open chains that end on the grid's boundary, and the
//! grid has a two-macro margin off-screen, so those ends are never visible.
//!
//! Because the network re-tiles, trains navigate locally: a [`Train`] is a
//! queue of the `(segment, direction)` pairs it covers plus a head offset.
//! At the end of a segment it asks the *current* adjacency for the next one.
//! A leaf can only re-tile if no train's queue holds one of its segments, so
//! a train is never cut by construction (a set test, not geometry).
//!
//! Everything advances by the frame delta clamped to `MAX_DT`, and every
//! random choice draws from one seeded [`Rng`], so a seed replays (ADR 0022).

use std::collections::{HashMap, HashSet, VecDeque};
use std::f32::consts::{FRAC_PI_2, PI};

use eframe::egui::{Vec2, vec2};

use crate::gl_saver::MAX_DT;
use crate::screensaver::Rng;

/// truchet.js `MAX_LEVEL`: two splits, so three tile sizes.
pub const MAX_LEVEL: u32 = 2;
/// Fine cells across a macro cell.
pub const MACRO: usize = 1 << MAX_LEVEL;
/// Macro cells of off-screen grid on every side (Electron's two-macro margin).
pub const MARGIN_MACROS: usize = 2;

/// Car body length and the gap between cars, in fine cells. A quarter turn
/// of the tightest curve is a radius of 0.5, so a car much longer than this
/// would visibly cut the corner; the axles sit at [`AXLE`] of the length.
pub const CAR_LEN: f32 = 0.46;
pub const CAR_GAP: f32 = 0.07;
const AXLE: f32 = 0.7;

/// Seconds a re-tiled leaf takes to dissolve into its new layout.
pub const FADE_S: f32 = 1.3;

/// A port index: horizontal edges first (`h_edge`), then vertical ones, as
/// in truchet.js's single node space.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Port(pub u32);
pub type SegId = usize;
pub type LeafId = usize;

/// A tile layout. The numbers are the tile texture's `g` channel and the
/// shader's `state`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Orient {
    /// Bundles around the south-west and north-east corners.
    SwNe = 0,
    /// Bundles around the south-east and north-west corners.
    SeNw = 1,
    Cross = 2,
}

#[derive(Clone, Copy, Debug)]
pub struct Leaf {
    pub x: usize,
    pub y: usize,
    pub n: usize,
    pub orient: Orient,
    /// The layout this one is dissolving from, while `fade < 1`.
    pub prev: Orient,
    pub fade: f32,
    /// Id of the first of this leaf's `2n` segments. They never move, so a
    /// re-tile rewrites them in place.
    first: SegId,
}

#[derive(Clone, Copy, Debug)]
pub enum Geom {
    /// Angles run from `a0` to `a1`, a quarter turn either way.
    Arc { centre: Vec2, r: f32, a0: f32, a1: f32 },
    Straight { p0: Vec2, p1: Vec2 },
}

/// One strand of one leaf, between two ports. Positions are in fine cells,
/// grid origin at the south-west corner.
#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub leaf: LeafId,
    pub a: Port,
    pub b: Port,
    pub len: f32,
    pub geom: Geom,
}

impl Segment {
    /// The point `t` along a-to-b, continuing straight beyond either end.
    pub fn pos_ab(&self, t: f32) -> Vec2 {
        let tc = t.clamp(0.0, self.len);
        let extra = t - tc;
        match self.geom {
            Geom::Arc { centre, r, a0, a1 } => {
                let ang = a0 + (a1 - a0) * tc / self.len;
                let (s, c) = ang.sin_cos();
                let sign = (a1 - a0).signum();
                centre + vec2(c, s) * r + vec2(-s, c) * (sign * extra)
            }
            Geom::Straight { p0, p1 } => {
                let d = (p1 - p0) / self.len;
                p0 + d * t
            }
        }
    }

    /// The point `s` along the direction of travel.
    pub fn point(&self, dir: Dir, s: f32) -> Vec2 {
        self.pos_ab(if dir == Dir::Fwd { s } else { self.len - s })
    }

    /// Smallest distance from `p` to the strand.
    pub fn distance(&self, p: Vec2) -> f32 {
        match self.geom {
            Geom::Arc { centre, r, a0, a1 } => {
                let v = p - centre;
                let (lo, hi) = (a0.min(a1), a0.max(a1));
                // Angle of p within a half-open turn starting at `lo`.
                let mut ang = v.y.atan2(v.x);
                while ang < lo - PI {
                    ang += 2.0 * PI;
                }
                while ang > lo + PI {
                    ang -= 2.0 * PI;
                }
                if (lo..=hi).contains(&ang) {
                    (v.length() - r).abs()
                } else {
                    let (pa, pb) = (self.pos_ab(0.0), self.pos_ab(self.len));
                    (p - pa).length().min((p - pb).length())
                }
            }
            Geom::Straight { p0, p1 } => {
                let d = p1 - p0;
                let t = ((p - p0).dot(d) / d.dot(d)).clamp(0.0, 1.0);
                (p - (p0 + d * t)).length()
            }
        }
    }

    /// Bounding box of the strand: a quarter arc between axis directions is
    /// monotone in both coordinates, so its endpoints bound it.
    pub fn bbox(&self) -> (Vec2, Vec2) {
        let (a, b) = (self.pos_ab(0.0), self.pos_ab(self.len));
        (vec2(a.x.min(b.x), a.y.min(b.y)), vec2(a.x.max(b.x), a.y.max(b.y)))
    }
}

/// A rectangle of fine cells.
#[derive(Clone, Copy, Debug)]
pub struct Area {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Area {
    /// Whether a box overlaps this area grown by `pad` on every side.
    pub fn overlaps(&self, lo: Vec2, hi: Vec2, pad: f32) -> bool {
        hi.x >= self.x0 - pad && lo.x <= self.x1 + pad && hi.y >= self.y0 - pad && lo.y <= self.y1 + pad
    }
}

/// How the quadtree splits: finer near the focus, so the frame has one busy
/// region and large bundles elsewhere (truchet.js `buildQuadtree`).
#[derive(Clone, Copy, Debug)]
pub struct Focus {
    pub x: f32,
    pub y: f32,
    pub sx: f32,
    pub sy: f32,
}

pub struct Lattice {
    pub fx: usize,
    pub fy: usize,
    pub leaves: Vec<Leaf>,
    pub segs: Vec<Segment>,
    /// Two slots per port: the strand of each tile it borders.
    adj: Vec<[Option<SegId>; 2]>,
    /// Per strand, the strands of its own leaf it crosses or passes too
    /// close to for two trains to share: opposite bundles of a coarse tile
    /// cross each other, and so do a crossing's two directions.
    pub conflicts: Vec<Vec<SegId>>,
    cell_leaf: Vec<u32>,
    p_cross: f32,
}

impl Lattice {
    pub fn generate(fx: usize, fy: usize, focus: Focus, p_cross: f32, rng: &mut Rng) -> Self {
        assert!(fx.is_multiple_of(MACRO) && fy.is_multiple_of(MACRO));
        let ports = fx * (fy + 1) + (fx + 1) * fy;
        let mut lat = Self {
            fx, fy, leaves: Vec::new(), segs: Vec::new(),
            adj: vec![[None, None]; ports], conflicts: Vec::new(), cell_leaf: vec![0; fx * fy], p_cross,
        };
        for j in (0..fy).step_by(MACRO) {
            for i in (0..fx).step_by(MACRO) {
                lat.split(i, j, MACRO, 0, &focus, rng);
            }
        }
        lat.conflicts = vec![Vec::new(); lat.segs.len()];
        for id in 0..lat.leaves.len() {
            let lf = lat.leaves[id];
            for dy in 0..lf.n {
                for dx in 0..lf.n {
                    lat.cell_leaf[(lf.y + dy) * fx + lf.x + dx] = id as u32;
                }
            }
            lat.install(id);
        }
        lat
    }

    fn split(&mut self, x: usize, y: usize, n: usize, level: u32, focus: &Focus, rng: &mut Rng) {
        if level < MAX_LEVEL {
            let dx = ((x as f32 + n as f32 / 2.0) - focus.x) / focus.sx;
            let dy = ((y as f32 + n as f32 / 2.0) - focus.y) / focus.sy;
            let near = (-(dx * dx + dy * dy)).exp();
            // Level 0 splits more readily than level 1: without the taper the
            // focus region collapses to all-finest and loses its hierarchy.
            let p = if level == 0 { 0.28 + near * 0.55 } else { 0.16 + near * 0.44 };
            if rng.f32() < p {
                let h = n / 2;
                for (ox, oy) in [(0, 0), (h, 0), (0, h), (h, h)] {
                    self.split(x + ox, y + oy, h, level + 1, focus, rng);
                }
                return;
            }
        }
        // The crossing share is a seeded fraction (truchet.js pCross).
        let orient = if rng.chance(self.p_cross) {
            Orient::Cross
        } else if rng.chance(0.5) {
            Orient::SwNe
        } else {
            Orient::SeNw
        };
        let first = self.segs.len();
        let id = self.leaves.len();
        self.leaves.push(Leaf { x, y, n, orient, prev: orient, fade: 1.0, first });
        // Reserve the leaf's 2n segments; `install` fills them in.
        let filler = Segment {
            leaf: id, a: Port(0), b: Port(0), len: 1.0,
            geom: Geom::Straight { p0: Vec2::ZERO, p1: vec2(1.0, 0.0) },
        };
        self.segs.extend(std::iter::repeat_n(filler, 2 * n));
    }

    pub fn h_edge(&self, i: usize, j: usize) -> Port {
        Port((j * self.fx + i) as u32)
    }

    pub fn v_edge(&self, i: usize, j: usize) -> Port {
        Port((self.fx * (self.fy + 1) + j * (self.fx + 1) + i) as u32)
    }

    #[cfg(test)]
    pub fn port_count(&self) -> usize {
        self.adj.len()
    }

    #[cfg(test)]
    /// Where a port sits, in fine cells.
    pub fn port_pos(&self, p: Port) -> Vec2 {
        let id = p.0 as usize;
        let h = self.fx * (self.fy + 1);
        if id < h {
            vec2((id % self.fx) as f32 + 0.5, (id / self.fx) as f32)
        } else {
            let k = id - h;
            vec2((k % (self.fx + 1)) as f32, (k / (self.fx + 1)) as f32 + 0.5)
        }
    }

    #[cfg(test)]
    /// Ports on the grid's outer edge: the only ones with one strand.
    pub fn is_boundary(&self, p: Port) -> bool {
        let id = p.0 as usize;
        let h = self.fx * (self.fy + 1);
        if id < h {
            let j = id / self.fx;
            j == 0 || j == self.fy
        } else {
            let i = (id - h) % (self.fx + 1);
            i == 0 || i == self.fx
        }
    }

    /// The strands that end at a port.
    pub fn at_port(&self, p: Port) -> impl Iterator<Item = SegId> + '_ {
        self.adj[p.0 as usize].iter().flatten().copied()
    }

    #[cfg(test)]
    pub fn leaf_at(&self, i: usize, j: usize) -> LeafId {
        self.cell_leaf[j * self.fx + i] as usize
    }

    /// The `2n` strands of a leaf in its current layout, as
    /// (a, b, geometry, length). Which port pairs with
    /// which is truchet.js `rebuildPaths`, line for line.
    fn strands(&self, lf: &Leaf) -> Vec<(Port, Port, Geom, f32)> {
        let (x, y, n) = (lf.x, lf.y, lf.n);
        let (fx, fy) = (x as f32, y as f32);
        let nf = n as f32;
        let mut v = Vec::with_capacity(2 * n);
        let arc = |centre: Vec2, k: usize, a0: f32, a1: f32| {
            let r = k as f32 + 0.5;
            (Geom::Arc { centre, r, a0, a1 }, FRAC_PI_2 * r)
        };
        match lf.orient {
            Orient::SwNe => {
                for k in 0..n {
                    // SW bundle: S port k to W port k.
                    let (g, l) = arc(vec2(fx, fy), k, 0.0, FRAC_PI_2);
                    v.push((self.h_edge(x + k, y), self.v_edge(x, y + k), g, l));
                }
                for k in 0..n {
                    // NE bundle, counting outward from its corner.
                    let (g, l) = arc(vec2(fx + nf, fy + nf), k, PI, 3.0 * FRAC_PI_2);
                    v.push((self.h_edge(x + n - 1 - k, y + n), self.v_edge(x + n, y + n - 1 - k), g, l));
                }
            }
            Orient::SeNw => {
                for k in 0..n {
                    // SE bundle: S port n-1-k to E port k.
                    let (g, l) = arc(vec2(fx + nf, fy), k, PI, FRAC_PI_2);
                    v.push((self.h_edge(x + n - 1 - k, y), self.v_edge(x + n, y + k), g, l));
                }
                for k in 0..n {
                    // NW bundle: N port k to W port n-1-k.
                    let (g, l) = arc(vec2(fx, fy + nf), k, 0.0, -FRAC_PI_2);
                    v.push((self.h_edge(x + k, y + n), self.v_edge(x, y + n - 1 - k), g, l));
                }
            }
            Orient::Cross => {
                for k in 0..n {
                    let c = k as f32 + 0.5;
                    let g = Geom::Straight { p0: vec2(fx + c, fy), p1: vec2(fx + c, fy + nf) };
                    v.push((self.h_edge(x + k, y), self.h_edge(x + k, y + n), g, nf));
                }
                for k in 0..n {
                    let c = k as f32 + 0.5;
                    let g = Geom::Straight { p0: vec2(fx, fy + c), p1: vec2(fx + nf, fy + c) };
                    v.push((self.v_edge(x, y + k), self.v_edge(x + n, y + k), g, nf));
                }
            }
        }
        v
    }

    fn link(&mut self, p: Port, s: SegId) {
        let slots = &mut self.adj[p.0 as usize];
        let slot = slots.iter_mut().find(|x| x.is_none()).expect("a port has two slots");
        *slot = Some(s);
    }

    fn unlink(&mut self, p: Port, s: SegId) {
        for slot in &mut self.adj[p.0 as usize] {
            if *slot == Some(s) {
                *slot = None;
            }
        }
    }

    /// Write a leaf's segments and their adjacency: the loop where
    /// truchet.js calls `union(a, b)`. Unlinks every old strand before it
    /// links any new one, because two slots per port cannot hold both.
    fn install(&mut self, id: LeafId) {
        let lf = self.leaves[id];
        for sid in lf.first..lf.first + 2 * lf.n {
            let old = self.segs[sid];
            self.unlink(old.a, sid);
            self.unlink(old.b, sid);
        }
        for (idx, (a, b, geom, len)) in self.strands(&lf).into_iter().enumerate() {
            let sid = lf.first + idx;
            self.segs[sid] = Segment { leaf: id, a, b, len, geom };
            self.link(a, sid);
            self.link(b, sid);
        }
        let range = lf.first..lf.first + 2 * lf.n;
        for sid in range.clone() {
            self.conflicts[sid].clear();
        }
        for i in range.clone() {
            for j in i + 1..range.end {
                if strands_conflict(&self.segs[i], &self.segs[j]) {
                    self.conflicts[i].push(j);
                    self.conflicts[j].push(i);
                }
            }
        }
    }

    /// The port a train leaves a segment by, travelling `dir`.
    pub fn exit_port(&self, seg: SegId, dir: Dir) -> Port {
        let s = &self.segs[seg];
        if dir == Dir::Fwd { s.b } else { s.a }
    }

    pub fn entry_port(&self, seg: SegId, dir: Dir) -> Port {
        let s = &self.segs[seg];
        if dir == Dir::Fwd { s.a } else { s.b }
    }

    /// The segment on the far side of `via`, and the port it leaves by.
    /// None at an open end: a boundary port has one strand.
    pub fn next(&self, seg: SegId, via: Port) -> Option<(SegId, Port)> {
        let other = self.at_port(via).find(|&s| s != seg)?;
        let s = &self.segs[other];
        Some((other, if s.a == via { s.b } else { s.a }))
    }

    /// Direction of travel on `seg` when it is entered through `via`.
    pub fn dir_from(&self, seg: SegId, via: Port) -> Dir {
        if self.segs[seg].a == via { Dir::Fwd } else { Dir::Rev }
    }

    /// Re-tile one leaf to a different layout, unless a train occupies it
    /// (or it is still dissolving). Its segment ids are kept; its strands
    /// and the adjacency of its ports are rebuilt. Returns whether it changed.
    pub fn try_retile(&mut self, id: LeafId, rng: &mut Rng, occupied: &HashSet<LeafId>) -> bool {
        if occupied.contains(&id) || self.leaves[id].fade < 1.0 {
            return false;
        }
        let old = self.leaves[id].orient;
        let new = match old {
            Orient::Cross if rng.chance(0.5) => Orient::SwNe,
            Orient::Cross => Orient::SeNw,
            Orient::SwNe | Orient::SeNw if rng.chance(RETILE_TO_CROSS) => Orient::Cross,
            Orient::SwNe => Orient::SeNw,
            Orient::SeNw => Orient::SwNe,
        };
        let lf = &mut self.leaves[id];
        lf.prev = old;
        lf.orient = new;
        lf.fade = 0.0;
        self.install(id);
        true
    }

    /// Put a leaf back to a layout it had (an undone re-tile).
    fn restore(&mut self, id: LeafId, orient: Orient, prev: Orient, fade: f32) {
        let lf = &mut self.leaves[id];
        (lf.orient, lf.prev, lf.fade) = (orient, prev, fade);
        self.install(id);
    }

    /// Whether a strand lies wholly off-screen, with `pad` cells to spare.
    pub fn seg_offscreen(&self, seg: SegId, vis: &Area, pad: f32) -> bool {
        let (lo, hi) = self.segs[seg].bbox();
        !vis.overlaps(lo, hi, pad)
    }

    /// The tile texture (`Fx x Fy` RGBA8): r = log2 of the leaf size,
    /// g = layout, b = the layout it dissolves from, a = how far (255 settled).
    pub fn tile_bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.fx * self.fy * 4];
        for lf in &self.leaves {
            let px = [
                lf.n.trailing_zeros() as u8, lf.orient as u8, lf.prev as u8,
                (lf.fade.clamp(0.0, 1.0) * 255.0).round() as u8,
            ];
            for dy in 0..lf.n {
                for dx in 0..lf.n {
                    let p = ((lf.y + dy) * self.fx + lf.x + dx) * 4;
                    out[p..p + 4].copy_from_slice(&px);
                }
            }
        }
        out
    }
}

/// Two cars on strands closer than this overlap: a car is 0.25 wide, and the
/// two arcs of a 1x1 tile, the closest parallel pair, are 0.414 apart.
const CONFLICT_DIST: f32 = 0.33;

/// Whether two strands of one leaf cross or come within [`CONFLICT_DIST`].
fn strands_conflict(a: &Segment, b: &Segment) -> bool {
    let near = |x: &Segment, y: &Segment| {
        (0..=32).any(|i| y.distance(x.pos_ab(x.len * i as f32 / 32.0)) < CONFLICT_DIST)
    };
    near(a, b) || near(b, a)
}

/// Chance a re-tiled arc leaf becomes a crossing instead of flipping.
const RETILE_TO_CROSS: f32 = 0.10;

/// The grid for a canvas of `aspect` showing `fine_rows` cells top to bottom:
/// the visible region plus a two-macro margin on every side (truchet.js
/// `buildGrid`), and where the visible region sits in it.
pub fn grid_for(aspect: f32, fine_rows: f32) -> (usize, usize, Area) {
    let (vw, vh) = (aspect * fine_rows, fine_rows);
    let span = |v: f32| ((v / MACRO as f32).ceil() as usize + 2 * MARGIN_MACROS) * MACRO;
    let (fx, fy) = (span(vw), span(vh));
    let (cx, cy) = (fx as f32 / 2.0, fy as f32 / 2.0);
    (fx, fy, Area { x0: cx - vw / 2.0, y0: cy - vh / 2.0, x1: cx + vw / 2.0, y1: cy + vh / 2.0 })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Fwd,
    Rev,
}

impl Dir {
    pub fn flip(self) -> Self {
        if self == Dir::Fwd { Dir::Rev } else { Dir::Fwd }
    }
}

/// Rolling stock class: how long, how fast. (Liveries are #47.)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Express,
    Regional,
    Shuttle,
}

/// Livery hues in turns: red, orange, yellow, green, teal, blue.
const HUES: [f32; 6] = [0.01, 0.07, 0.13, 0.36, 0.50, 0.60];

/// What a train is, drawn once per train from the seed.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub kind: Kind,
    pub cars: usize,
    /// Fine cells per second.
    pub speed: f32,
    pub hue: f32,
    /// Seconds stuck behind something before the train backs out.
    pub block_limit: f32,
}

impl Spec {
    pub fn roll(rng: &mut Rng) -> Self {
        let r = rng.f32();
        // Lengths and speeds are bands, not choices: a long train must be
        // fast enough to cross the wall in under a minute, a short one slow
        // enough to look like a local working. 4-20 cars is 2.1-10.5 cells.
        let (kind, cars, speed) = if r < 0.30 {
            (Kind::Express, rng.int(12, 20) as usize, rng.range(1.8, 2.6))
        } else if r < 0.75 {
            (Kind::Regional, rng.int(7, 12) as usize, rng.range(1.2, 1.8))
        } else {
            (Kind::Shuttle, rng.int(4, 6) as usize, rng.range(0.8, 1.2))
        };
        let hue = (rng.pick(&HUES) + rng.range(-0.02, 0.02)).rem_euclid(1.0);
        Self { kind, cars, speed, hue, block_limit: rng.range(7.0, 14.0) }
    }
}

pub fn train_len(cars: usize) -> f32 {
    cars as f32 * CAR_LEN + cars.saturating_sub(1) as f32 * CAR_GAP
}

/// A respawned train must be able to reach the picture within this many
/// cells of travel (a dozen seconds at cruise), or the wall sits empty.
const RESPAWN_REACH: f32 = 16.0;

/// Seconds a train may spend wholly out of sight before it is re-placed.
const AWAY_LIMIT: f32 = 3.0;

/// How far ahead of its head a train looks, in cells: past its braking
/// distance (2.6 cells/s needs 2.1 at [`DECEL`]). The track within it is
/// left alone by the re-tiling, so nothing changes in a train's path
/// while it is committed to it.
pub const HORIZON: f32 = 6.0;
/// Comfortable braking, cells per second squared.
const DECEL: f32 = 1.6;
/// The fastest the throttle may fall, for an obstacle that appears late.
const HARD_DECEL: f32 = 5.0;
/// How close to an obstacle a train stops, cells.
const STOP_MARGIN: f32 = 0.04;
/// A train needs its own length of free track, plus this, ahead of the head
/// and behind the tail (the longest strand is 5.5 cells): otherwise the
/// track ahead crosses or rejoins its own body and, being held until the
/// tail clears it, can never be entered. The window slides with the train,
/// so what is clear stays clear until a re-tile changes it.
const RUN_MARGIN: f32 = 6.0;
/// Slack on when a held segment is released, so a train that creeps up to
/// the segment never waits on an equality.
const HOLD_SLACK: f32 = 0.15;
/// The crawl with which a train held by its own body still closes on the
/// segment, cells per second, so the tail has a chance to clear it.
const CREEP: f32 = 0.15;
/// Seconds a train may sit behind its own body before it gives up and
/// backs out.
const SELF_BACK_OUT: f32 = 12.0;
/// Share of re-tiles that change a route ahead of a train rather than the
/// scenery, and how far down its line they reach.
const ROUTE_CHANGE: f32 = 0.3;
const ROUTE_REACH: f32 = 40.0;

#[derive(Clone, Debug)]
pub struct Train {
    /// Oldest (tail) first, head segment last.
    pub segs: VecDeque<(SegId, Dir)>,
    /// Distance travelled along the head segment from where it entered. It
    /// only exceeds the segment's length while `leaving`.
    pub head: f32,
    pub len: f32,
    pub speed: f32,
    pub kind: Kind,
    pub cars: usize,
    pub hue: f32,
    throttle: f32,
    blocked_for: f32,
    block_limit: f32,
    /// Seconds since any part of the train was in or near the picture.
    away: f32,
    /// Seconds the head has been held by this train's own body.
    pub self_blocked: f32,
    /// Times it has backed out.
    pub reversals: u32,
    /// Cells per second it moved at last frame.
    pub speed_now: f32,
    /// The head has run off an open end; the body follows it out.
    pub leaving: bool,
    /// Off the network, seconds until it is placed again.
    pub wait: Option<f32>,
}

impl Train {
    fn blank(spec: &Spec) -> Self {
        Self {
            segs: VecDeque::new(), head: 0.0, len: train_len(spec.cars), speed: spec.speed, kind: spec.kind,
            cars: spec.cars, hue: spec.hue, throttle: 1.0, blocked_for: 0.0, block_limit: spec.block_limit, away: 0.0,
            self_blocked: 0.0, reversals: 0, speed_now: 0.0, leaving: false, wait: None,
        }
    }

    fn spec(&self) -> Spec {
        Spec { kind: self.kind, cars: self.cars, speed: self.speed, hue: self.hue, block_limit: self.block_limit }
    }

    /// A train off the network that will be placed again in `delay` seconds.
    pub fn waiting(spec: &Spec, delay: f32) -> Self {
        Self { wait: Some(delay), ..Self::blank(spec) }
    }

    /// Put a train on the track with its head `head` into `seg`, the body
    /// laid out behind it along the adjacency. None unless the whole body
    /// fits: every segment passes `ok`, none repeats or crosses another,
    /// and no open end is reached.
    pub fn place(lat: &Lattice, seg: SegId, dir: Dir, head: f32, spec: &Spec, ok: &dyn Fn(SegId) -> bool) -> Option<Self> {
        let mut t = Self::blank(spec);
        let mut seen: HashSet<SegId> = HashSet::new();
        let mut admit = |s: SegId| ok(s) && !lat.conflicts[s].iter().any(|c| seen.contains(c)) && seen.insert(s);
        if !admit(seg) {
            return None;
        }
        t.head = head.min(lat.segs[seg].len);
        t.segs.push_back((seg, dir));
        let mut total = t.head;
        let mut cur = (seg, dir);
        while total < t.len {
            let entry = lat.entry_port(cur.0, cur.1);
            let (prev, _) = lat.next(cur.0, entry)?;
            if !admit(prev) {
                return None;
            }
            let pdir = if lat.segs[prev].b == entry { Dir::Fwd } else { Dir::Rev };
            t.segs.push_front((prev, pdir));
            total += lat.segs[prev].len;
            cur = (prev, pdir);
        }
        Some(t)
    }

    /// Whether following the track from the head reaches the visible area
    /// within `max_cells` of travel.
    pub fn reaches_visible(&self, lat: &Lattice, vis: &Area, max_cells: f32) -> bool {
        let Some(&(seg, dir)) = self.segs.back() else { return false };
        let (mut cur, mut dir) = (seg, dir);
        let mut seen: HashSet<SegId> = HashSet::new();
        let mut dist = 0.0;
        while dist < max_cells && seen.insert(cur) {
            let (lo, hi) = lat.segs[cur].bbox();
            if vis.overlaps(lo, hi, 0.0) {
                return true;
            }
            let via = lat.exit_port(cur, dir);
            let Some((s, _)) = lat.next(cur, via) else { return false };
            dir = lat.dir_from(s, via);
            dist += lat.segs[s].len;
            cur = s;
        }
        false
    }

    /// Length of the track the queue covers, head offset included.
    fn covered(&self, lat: &Lattice) -> f32 {
        let n = self.segs.len();
        self.head + self.segs.iter().take(n.saturating_sub(1)).map(|&(s, _)| lat.segs[s].len).sum::<f32>()
    }

    /// Drop tail segments the train has cleared by `hold` cells: a segment
    /// stays claimed for a car gap after the last car leaves it, so a train
    /// behind cannot nose up against the tail.
    fn drop_tail(&mut self, lat: &Lattice) {
        self.trim(lat, CAR_GAP);
    }

    fn trim(&mut self, lat: &Lattice, hold: f32) {
        let mut total = self.covered(lat);
        while self.segs.len() > 1 {
            let front = lat.segs[self.segs[0].0].len;
            if total - front < self.len + hold {
                break;
            }
            total -= front;
            self.segs.pop_front();
        }
    }

    /// Whether `seg` may be entered as far as this train itself is
    /// concerned: not one of its own segments, nor one that crosses a
    /// strand it already holds. `gate` answers for everyone else.
    fn can_enter(&self, lat: &Lattice, seg: SegId, gate: &dyn Fn(SegId) -> bool) -> bool {
        gate(seg) && !self.blocked_by_self(lat, seg)
    }

    /// Whether the track after `seg` is free for the train's length. A
    /// strand that crosses another (a crossing, or the outer arcs of a
    /// coarse tile) is only gone into with this: a train that stopped half
    /// across would block the crossing for as long as it waited, and the
    /// train it waits for may be waiting to cross.
    fn room_beyond(&self, lat: &Lattice, seg: SegId, dir: Dir, gate: &dyn Fn(SegId) -> bool) -> bool {
        let (mut cur, mut dir) = (seg, dir);
        let mut d = 0.0;
        while d < self.len + CAR_GAP {
            let via = lat.exit_port(cur, dir);
            let Some((ns, _)) = lat.next(cur, via) else { return true };
            if !gate(ns) || self.blocked_by_self(lat, ns) {
                return false;
            }
            d += lat.segs[ns].len;
            dir = lat.dir_from(ns, via);
            cur = ns;
        }
        true
    }

    /// Whether `seg` is, or crosses, a strand this train already holds.
    fn blocked_by_self(&self, lat: &Lattice, seg: SegId) -> bool {
        self.segs.iter().any(|&(s, _)| s == seg || lat.conflicts[seg].contains(&s))
    }

    /// The segments the head will enter, in order, until `dist` cells of
    /// travel are covered.
    pub fn ahead(&self, lat: &Lattice, dist: f32) -> Vec<SegId> {
        let mut out = Vec::new();
        let Some(&(mut cur, mut dir)) = self.segs.back() else { return out };
        if self.leaving {
            return out;
        }
        let mut d = lat.segs[cur].len - self.head;
        while d < dist {
            let via = lat.exit_port(cur, dir);
            let Some((ns, _)) = lat.next(cur, via) else { break };
            out.push(ns);
            d += lat.segs[ns].len;
            dir = lat.dir_from(ns, via);
            cur = ns;
        }
        out
    }

    pub fn leaves_ahead(&self, lat: &Lattice, dist: f32) -> Vec<LeafId> {
        self.ahead(lat, dist).into_iter().map(|s| lat.segs[s].leaf).collect()
    }

    /// How far the head can go before a segment it cannot enter, up to
    /// `cap`, and whether that segment is its own body. `cap` means clear.
    fn clear_run(&self, lat: &Lattice, gate: &dyn Fn(SegId) -> bool, cap: f32) -> (f32, bool) {
        let Some(&(mut cur, mut dir)) = self.segs.back() else { return (cap, false) };
        let v = self.speed * self.throttle;
        let committed = v * v / (2.0 * HARD_DECEL) + 0.05;
        let mut d = (lat.segs[cur].len - self.head).max(0.0);
        while d < cap {
            let via = lat.exit_port(cur, dir);
            let Some((ns, _)) = lat.next(cur, via) else { return (cap, false) };
            let ndir = lat.dir_from(ns, via);
            if !self.can_enter(lat, ns, gate) {
                return (d, self.blocked_by_self(lat, ns));
            }
            // Only while there is room to stop: what lies beyond can change
            // late, and a train too close to stop goes on through.
            if d >= committed && !lat.conflicts[ns].is_empty() && !self.room_beyond(lat, ns, ndir, gate) {
                return (d, false);
            }

            d += lat.segs[ns].len;
            dir = lat.dir_from(ns, via);
            cur = ns;
        }
        (cap, false)
    }

    /// Where the track ahead of the head first cannot be entered because of
    /// the train's own body, as cells of travel from the head; `len +
    /// RUN_MARGIN` when it never is. A body segment only blocks while it is
    /// still held, and one is held until the tail is a car gap past it: a
    /// segment whose head-side end is `e` behind the head is released once
    /// the head has gone `len + gap - e` further. So the track `D` ahead
    /// blocks when it meets a held segment with `e + D < len + gap`, and
    /// that sum does not change as the train moves.
    fn run_forward(&self, lat: &Lattice) -> f32 {
        let cap = self.scan();
        let n = self.segs.len();
        // Every segment the train holds or will hold, with where its
        // head-side end lies measured forward from the head (negative for
        // the body already passed).
        let mut held: Vec<(SegId, f32)> = Vec::with_capacity(n + 8);
        let mut acc = self.head;
        for k in (0..n.saturating_sub(1)).rev() {
            held.push((self.segs[k].0, -acc));
            acc += lat.segs[self.segs[k].0].len;
        }
        let Some(&(mut cur, mut dir)) = self.segs.back() else { return cap };
        let mut d = (lat.segs[cur].len - self.head).max(0.0);
        held.push((cur, d));
        while d < cap {
            let via = lat.exit_port(cur, dir);
            let Some((ns, _)) = lat.next(cur, via) else { return cap };
            let blocked = held.iter().any(|&(s, end)| {
                (s == ns || lat.conflicts[ns].contains(&s)) && d - end < self.len + CAR_GAP + HOLD_SLACK
            });
            if blocked {
                return d;
            }
            d += lat.segs[ns].len;
            held.push((ns, d));
            dir = lat.dir_from(ns, via);
            cur = ns;
        }
        cap
    }

    /// How far to look for a block: a held segment can be up to a train
    /// length plus the segment that holds it ahead of one that blocks, which
    /// can itself be a train length ahead.
    fn scan(&self) -> f32 {
        2.0 * (self.len + RUN_MARGIN)
    }

    /// The same for the other end: what the train would meet backing out.
    fn run(&self, lat: &Lattice, forward: bool) -> f32 {
        if forward {
            return self.run_forward(lat);
        }
        let mut other = self.clone();
        other.reverse_in_place(lat);
        other.run_forward(lat)
    }

    /// Whether the track has closed round the train: it has less than its
    /// length plus [`RUN_MARGIN`] to run on at either end, and could neither
    /// go on nor back out.
    pub fn shut_in(&self, lat: &Lattice) -> bool {
        !self.segs.is_empty() && !self.leaving && (self.run(lat, true) < self.scan() || self.run(lat, false) < self.scan())
    }

    /// Move the head `d` cells. At a segment's end, ask the current
    /// adjacency for the next segment and push it; if it cannot be entered
    /// the head stops at the end, and at an open end the train starts to
    /// leave. Tail segments past the train's length are dropped. Returns
    /// whether the head is held back.
    pub fn advance(&mut self, lat: &Lattice, d: f32, gate: &dyn Fn(SegId) -> bool) -> bool {
        let Some(&(mut seg, mut dir)) = self.segs.back() else { return false };
        self.head += d;
        let mut held = false;
        while !self.leaving && self.head > lat.segs[seg].len {
            let via = lat.exit_port(seg, dir);
            match lat.next(seg, via) {
                None => self.leaving = true,
                Some((ns, _)) if self.can_enter(lat, ns, gate) => {
                    self.head -= lat.segs[seg].len;
                    dir = lat.dir_from(ns, via);
                    seg = ns;
                    self.segs.push_back((ns, dir));
                }
                Some(_) => {
                    self.head = lat.segs[seg].len;
                    held = true;
                    break;
                }
            }
        }
        self.drop_tail(lat);
        held
    }

    /// One frame of driving: look [`HORIZON`] cells ahead, brake along a
    /// constant deceleration for anything it cannot enter, ease the
    /// throttle, move. A standoff with another train ends with this one
    /// backing out; its own body is the Sim's to free.
    pub fn drive(&mut self, lat: &Lattice, dt: f32, gate: &dyn Fn(SegId) -> bool) {
        if self.segs.is_empty() {
            return;
        }
        let (run, own) = if self.leaving { (HORIZON, false) } else { self.clear_run(lat, gate, HORIZON) };
        let margin = if own { 0.0 } else { STOP_MARGIN };
        let mut allowed = if run >= HORIZON { self.speed } else { (2.0 * DECEL * (run - margin).max(0.0)).sqrt() };
        if own {
            allowed = allowed.max(CREEP);
        }
        let target = (allowed / self.speed).min(1.0);
        if target >= self.throttle {
            self.throttle += (target - self.throttle).min(dt / 1.5);
        } else {
            self.throttle = target.max(self.throttle - dt * HARD_DECEL / self.speed);
        }
        let held = self.advance(lat, self.speed * self.throttle * dt, gate);
        self.speed_now = if held { 0.0 } else { self.speed * self.throttle };
        if run < 0.3 && self.throttle < 0.1 {
            if own {
                self.self_blocked += dt;
                self.blocked_for = 0.0;
                if self.self_blocked > SELF_BACK_OUT {
                    self.reverse(lat);
                }
            } else {
                self.blocked_for += dt;
                self.self_blocked = 0.0;
                if self.blocked_for > self.block_limit {
                    self.reverse(lat);
                }
            }
        } else {
            self.blocked_for = 0.0;
            self.self_blocked = 0.0;
        }
    }

    /// Back out of a standoff: the tail becomes the head. The body stays
    /// exactly where it is; only which end leads changes.
    fn reverse(&mut self, lat: &Lattice) {
        self.blocked_for = 0.0;
        self.self_blocked = 0.0;
        self.throttle = 0.0;
        self.reversals += 1;
        self.reverse_in_place(lat);
    }

    fn reverse_in_place(&mut self, lat: &Lattice) {
        self.trim(lat, 0.0);
        let tail = (self.covered(lat) - self.len).max(0.0);
        let Some(&(front, _)) = self.segs.front() else { return };
        self.segs = self.segs.iter().rev().map(|&(s, d)| (s, d.flip())).collect();
        self.head = (lat.segs[front].len - tail).clamp(0.0, lat.segs[front].len);
    }

    /// Whether the whole body has left through an open end.
    pub fn finished(&self, lat: &Lattice) -> bool {
        self.leaving && self.segs.len() == 1 && self.head - self.len >= lat.segs[self.segs[0].0].len
    }

    /// The point `back` cells behind the head along the path, extended
    /// straight past either end of the queue.
    pub fn path_point(&self, lat: &Lattice, back: f32) -> Vec2 {
        let mut idx = self.segs.len() - 1;
        let mut off = self.head - back;
        loop {
            let (seg, dir) = self.segs[idx];
            if off >= 0.0 || idx == 0 {
                return lat.segs[seg].point(dir, off);
            }
            idx -= 1;
            off += lat.segs[self.segs[idx].0].len;
        }
    }
}

/// Rigid cars as chords on the exact path: each car's axles sit on the
/// track, its centre is the midpoint between them and it points along the
/// chord. Head car first; positions in fine cells, angles of travel.
pub fn car_poses(t: &Train, lat: &Lattice, car_len: f32, gap: f32) -> Vec<(Vec2, f32)> {
    if t.segs.is_empty() {
        return Vec::new();
    }
    (0..t.cars)
        .map(|i| {
            let mid = i as f32 * (car_len + gap) + car_len / 2.0;
            let front = t.path_point(lat, mid - AXLE * car_len / 2.0);
            let rear = t.path_point(lat, mid + AXLE * car_len / 2.0);
            let d = front - rear;
            ((front + rear) * 0.5, d.y.atan2(d.x))
        })
        .collect()
}

/// Every leaf any train has a segment in. A leaf outside this set may be
/// re-tiled; one inside never is.
pub fn occupied_leaves(trains: &[Train], lat: &Lattice) -> HashSet<LeafId> {
    trains.iter().flat_map(|t| t.segs.iter().map(|&(s, _)| lat.segs[s].leaf)).collect()
}

/// How far ahead of its head a train locks track against the others. The
/// lock is taken on the first come, first served basis, and kept until the
/// train is past, so a train that wants the same track finds it locked while
/// it is still far enough off to stop (twice [`HORIZON`], where braking
/// needs about 2): nothing is ever taken from under a train that is too
/// close to stop for it.
const LOCK_AHEAD: f32 = 2.0 * HORIZON;

/// What the other trains hold or have locked, so one train does not run
/// into another.
struct Claims {
    segs: HashSet<SegId>,
    locked: HashSet<SegId>,
}

impl Claims {
    fn of(trains: &[Train], skip: usize, locks: &HashMap<SegId, usize>) -> Self {
        let segs = trains.iter().enumerate().filter(|&(i, _)| i != skip)
            .flat_map(|(_, t)| t.segs.iter().map(|&(s, _)| s)).collect();
        let locked = locks.iter().filter(|&(_, &o)| o != skip).map(|(&s, _)| s).collect();
        Self { segs, locked }
    }

    /// Free to be entered: nobody's segment or lock, nothing that crosses
    /// or nearly touches a strand someone is on, and not dissolving.
    fn free(&self, lat: &Lattice, s: SegId) -> bool {
        lat.leaves[lat.segs[s].leaf].fade >= 1.0
            && !self.locked.contains(&s)
            && !self.segs.contains(&s)
            && !lat.conflicts[s].iter().any(|c| self.segs.contains(c))
    }
}

/// The per-activation simulation look, drawn once per seed. Each bound is
/// commented where it carries weight (ADR 0022).
#[derive(Clone, Copy, Debug)]
pub struct SimParams {
    /// Fine cells across the short axis. At 1200 px 9 gives ~130 px cells, a
    /// car ~33 px wide and 60 px long: large enough to be the subject beside
    /// the track. Electron warns below 11 that coarse bundles leave only
    /// three or four cells in the height; with railway that is the layout of
    /// a yard, but below 8 it stops reading as a network.
    pub fine_rows: f32,
    /// Share of crossing leaves: a clear minority, or the wall is a basket.
    pub p_cross: f32,
    /// Where the finest tiles gather, as a fraction of the visible width
    /// and height from the centre.
    pub focus: [f32; 2],
    /// 6-10 trains: fewer reads as empty at 5:1, more as traffic.
    pub trains: usize,
    /// Seconds between re-tile attempts: a switch somewhere every second or
    /// two, each leaf only every few minutes.
    pub retile_every: [f32; 2],
}

impl SimParams {
    pub fn new(rng: &mut Rng) -> Self {
        Self {
            fine_rows: rng.range(8.0, 10.5),
            p_cross: rng.range(0.06, 0.12),
            focus: [rng.range(-0.25, 0.25), rng.range(-0.12, 0.12)],
            trains: rng.int(6, 10) as usize,
            retile_every: [rng.range(0.9, 1.4), rng.range(1.8, 2.8)],
        }
    }
}

/// The lattice and its trains.
pub struct Sim {
    pub lat: Lattice,
    pub trains: Vec<Train>,
    pub vis: Area,
    /// Seconds of (clamped) simulated time.
    pub time: f32,
    /// How many trains have been placed again after running off an end.
    pub respawns: u32,
    rng: Rng,
    params: SimParams,
    retile_in: f32,
    fading: Vec<LeafId>,
    /// Track each train has locked ahead of it, and who by.
    locks: HashMap<SegId, usize>,
    vis_leaves: Vec<LeafId>,
    tiles_dirty: bool,
}

impl Sim {
    pub fn new(params: SimParams, aspect: f32, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let (fx, fy, vis) = grid_for(aspect, params.fine_rows);
        let (vw, vh) = (vis.x1 - vis.x0, vis.y1 - vis.y0);
        // As in truchet.js: separate radii, because the grid is far wider
        // than tall; about a fifth of the width and half the height.
        let focus = Focus {
            x: (vis.x0 + vis.x1) / 2.0 + params.focus[0] * vw,
            y: (vis.y0 + vis.y1) / 2.0 + params.focus[1] * vh,
            sx: 0.18 * vw,
            sy: 0.5 * vh,
        };
        let lat = Lattice::generate(fx, fy, focus, params.p_cross, &mut rng);
        let vis_leaves = (0..lat.leaves.len())
            .filter(|&i| {
                let l = &lat.leaves[i];
                vis.overlaps(vec2(l.x as f32, l.y as f32), vec2((l.x + l.n) as f32, (l.y + l.n) as f32), 0.0)
            })
            .collect();
        let retile_in = rng.range(params.retile_every[0], params.retile_every[1]);
        let mut sim = Self {
            lat, trains: Vec::new(), vis, time: 0.0, respawns: 0, rng, params, retile_in,
            fading: Vec::new(), locks: HashMap::new(), vis_leaves, tiles_dirty: true,
        };
        // Spread the first trains across the width, so the wall is
        // populated end to end from the first frame.
        let n = params.trains;
        for i in 0..n {
            let spec = Spec::roll(&mut sim.rng);
            let band = (vis.x0 + vw * i as f32 / n as f32, vis.x0 + vw * (i + 1) as f32 / n as f32);
            let train = sim.place_visible(&spec, band).unwrap_or_else(|| Train::waiting(&spec, 1.0));
            sim.trains.push(train);
        }
        sim.update_locks();
        sim
    }

    fn place_visible(&mut self, spec: &Spec, band: (f32, f32)) -> Option<Train> {
        let claims = Claims::of(&self.trains, usize::MAX, &self.locks);
        let lat = &self.lat;
        let ok = |s: SegId| claims.free(lat, s);
        for attempt in 0..600 {
            let seg = self.rng.int(0, lat.segs.len() as u32 - 1) as usize;
            let (lo, hi) = lat.segs[seg].bbox();
            let in_band = (band.0..band.1).contains(&((lo.x + hi.x) / 2.0));
            if !self.vis.overlaps(lo, hi, -0.5) || (attempt < 400 && !in_band) {
                continue;
            }
            let dir = if self.rng.chance(0.5) { Dir::Fwd } else { Dir::Rev };
            let head = self.rng.range(0.1, 0.9) * lat.segs[seg].len;
            if let Some(t) = Train::place(lat, seg, dir, head, spec, &ok)
                && !t.shut_in(lat)
                && t.ahead(lat, HORIZON).iter().all(|&s| ok(s))
                && (lat.conflicts[seg].is_empty() || t.room_beyond(lat, seg, dir, &ok))
            {
                return Some(t);
            }
        }
        None
    }

    /// Put a train that ran off an end back on the network, on a segment
    /// wholly outside the visible area, facing a route that leads into it.
    fn try_respawn(&mut self, i: usize) -> bool {
        let spec = self.trains[i].spec();
        let claims = Claims::of(&self.trains, i, &self.locks);
        let (lat, vis) = (&self.lat, self.vis);
        let ok = |s: SegId| claims.free(lat, s) && lat.seg_offscreen(s, &vis, 1.0) && lat.leaves[lat.segs[s].leaf].fade >= 1.0;
        for _ in 0..300 {
            let seg = self.rng.int(0, lat.segs.len() as u32 - 1) as usize;
            if !ok(seg) {
                continue;
            }
            let dir = if self.rng.chance(0.5) { Dir::Fwd } else { Dir::Rev };
            let head = self.rng.range(0.1, 0.9) * lat.segs[seg].len;
            if let Some(t) = Train::place(lat, seg, dir, head, &spec, &ok)
                && !t.shut_in(lat)
                && t.ahead(lat, HORIZON).iter().all(|&s| ok(s))
                && (lat.conflicts[seg].is_empty() || t.room_beyond(lat, seg, dir, &ok))
                && t.reaches_visible(lat, &vis, RESPAWN_REACH)
            {
                self.trains[i] = t;
                self.respawns += 1;
                return true;
            }
        }
        false
    }

    /// Whether the tile texture changed since [`Sim::tile_bytes`] last ran.
    pub fn tiles_dirty(&self) -> bool {
        self.tiles_dirty
    }

    pub fn tile_bytes(&mut self) -> Vec<u8> {
        self.tiles_dirty = false;
        self.lat.tile_bytes()
    }

    /// Advance by `dt` seconds, clamped to `MAX_DT` so a hitch cannot throw
    /// the trains forward (ADR 0022).
    pub fn step(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, MAX_DT);
        self.time += dt;
        if !self.fading.is_empty() {
            for &l in &self.fading {
                let lf = &mut self.lat.leaves[l];
                lf.fade = (lf.fade + dt / FADE_S).min(1.0);
                if lf.fade >= 1.0 {
                    lf.prev = lf.orient;
                }
            }
            let leaves = &self.lat.leaves;
            self.fading.retain(|&l| leaves[l].fade < 1.0);
            self.tiles_dirty = true;
        }
        self.retile_in -= dt;
        if self.retile_in <= 0.0 {
            self.retile_in = self.rng.range(self.params.retile_every[0], self.params.retile_every[1]);
            self.retile_one();
        }
        self.update_locks();
        for i in 0..self.trains.len() {
            self.step_train(i, dt);
        }
    }

    /// Each running train locks the track ahead of it for [`LOCK_AHEAD`]
    /// cells, up to the first segment someone else holds or has locked.
    /// A lock a train already has is kept; new ones go to the lowest
    /// number first, so the outcome does not depend on anything but state.
    fn update_locks(&mut self) {
        let lat = &self.lat;
        let body: HashMap<SegId, usize> = self.trains.iter().enumerate()
            .flat_map(|(i, t)| t.segs.iter().map(move |&(s, _)| (s, i))).collect();
        let wants: Vec<Vec<SegId>> = self.trains.iter()
            .map(|t| if t.segs.is_empty() || t.leaving { Vec::new() } else { t.ahead(lat, LOCK_AHEAD) })
            .collect();
        let mut locks: HashMap<SegId, usize> = HashMap::new();
        for (i, w) in wants.iter().enumerate() {
            for &s in w.iter().filter(|s| self.locks.get(s) == Some(&i)) {
                locks.entry(s).or_insert(i);
                for &c in &lat.conflicts[s] {
                    locks.entry(c).or_insert(i);
                }
            }
        }
        for (i, w) in wants.iter().enumerate() {
            for &s in w {
                let theirs = |g: &SegId| locks.get(g).is_some_and(|&o| o != i) || body.get(g).is_some_and(|&o| o != i);
                if theirs(&s) || lat.conflicts[s].iter().any(theirs) {
                    break;
                }
                locks.entry(s).or_insert(i);
                for &c in &lat.conflicts[s] {
                    locks.entry(c).or_insert(i);
                }
            }
        }
        self.locks = locks;
    }


    /// Leaves a re-tile must not touch: under any train, and on the way of
    /// any head for [`HORIZON`] cells, so the track does not change in a
    /// train's face (or under its braking).
    fn protected(&self) -> HashSet<LeafId> {
        let mut p = occupied_leaves(&self.trains, &self.lat);
        for t in &self.trains {
            p.extend(t.leaves_ahead(&self.lat, HORIZON));
        }
        p
    }

    /// Re-tile `leaf` unless that is forbidden or would shut a train in:
    /// the change is applied, every train's room to run is checked, and it
    /// is undone if any train has less than it had. Returns whether it stuck.
    fn retile_checked(&mut self, leaf: LeafId, protected: &HashSet<LeafId>) -> bool {
        let before: Vec<bool> = self.trains.iter().map(|t| t.shut_in(&self.lat)).collect();
        let lf = self.lat.leaves[leaf];
        if !self.lat.try_retile(leaf, &mut self.rng, protected) {
            return false;
        }
        let worse = self.trains.iter().zip(&before).any(|(t, &was)| !was && t.shut_in(&self.lat));
        if worse {
            self.lat.restore(leaf, lf.orient, lf.prev, lf.fade);
            return false;
        }
        self.fading.push(leaf);
        self.tiles_dirty = true;
        true
    }

    fn retile_one(&mut self) {
        let protected = self.protected();
        // Now and then, change a route rather than the scenery: a leaf a
        // little way down the line of a running train, so the line leads
        // somewhere new and a train never circles one stretch for good.
        if self.rng.chance(ROUTE_CHANGE) {
            let i = self.rng.int(0, self.trains.len() as u32 - 1) as usize;
            let on_the_way = self.trains[i].leaves_ahead(&self.lat, ROUTE_REACH);
            let free: Vec<LeafId> = on_the_way.into_iter().filter(|l| !protected.contains(l)).collect();
            if !free.is_empty() {
                let leaf = self.rng.pick(&free);
                self.retile_checked(leaf, &protected);
                return;
            }
        }
        let leaf = if self.rng.chance(0.75) && !self.vis_leaves.is_empty() {
            self.rng.pick(&self.vis_leaves)
        } else {
            self.rng.int(0, self.lat.leaves.len() as u32 - 1) as usize
        };
        self.retile_checked(leaf, &protected);
    }

    /// A train whose line ahead runs into its own body (a kink shorter than
    /// the train, which it could never get through): re-tile a leaf of that
    /// line, beyond the part it is committed to, until it is clear. Each
    /// try is undone unless it frees this train and shuts no other in.
    /// Returns whether the line is now clear.
    fn unstick(&mut self, i: usize) -> bool {
        let protected = self.protected();
        let mut line: Vec<LeafId> = Vec::new();
        for l in self.trains[i].leaves_ahead(&self.lat, ROUTE_REACH) {
            if !protected.contains(&l) && !line.contains(&l) && self.lat.leaves[l].fade >= 1.0 {
                line.push(l);
            }
        }
        for _ in 0..line.len().min(12) {
            let leaf = line.swap_remove(self.rng.int(0, line.len() as u32 - 1) as usize);
            let before: Vec<bool> = self.trains.iter().map(|t| t.shut_in(&self.lat)).collect();
            let lf = self.lat.leaves[leaf];
            if !self.lat.try_retile(leaf, &mut self.rng, &protected) {
                continue;
            }
            let freed = self.trains[i].run(&self.lat, true) >= self.trains[i].scan();
            let others_worse = self.trains.iter().zip(&before).enumerate().any(|(k, (t, &was))| k != i && !was && t.shut_in(&self.lat));
            if freed && !others_worse {
                self.fading.push(leaf);
                self.tiles_dirty = true;
                return true;
            }
            self.lat.restore(leaf, lf.orient, lf.prev, lf.fade);
        }
        false
    }

    fn step_train(&mut self, i: usize, dt: f32) {
        if let Some(w) = self.trains[i].wait {
            if w - dt > 0.0 {
                self.trains[i].wait = Some(w - dt);
            } else if !self.try_respawn(i) {
                self.trains[i].wait = Some(0.5);
            }
            return;
        }
        let claims = Claims::of(&self.trains, i, &self.locks);
        let lat = &self.lat;
        let gate = |s: SegId| claims.free(lat, s);
        self.trains[i].drive(lat, dt, &gate);
        // A train that has been out of sight for a while, on track that
        // does not come back, is put somewhere it will be seen. It is wholly
        // off-screen, so nothing visibly disappears.
        let t = &mut self.trains[i];
        if t.segs.iter().any(|&(s, _)| !lat.seg_offscreen(s, &self.vis, 2.0)) {
            t.away = 0.0;
        } else {
            t.away += dt;
        }
        // Twice a second, check the line ahead for a kink the train could
        // not get through, and re-tile it away while it is far enough off.
        let tick = (self.time * 2.0) as u32 != ((self.time - dt) * 2.0) as u32;
        let stuck = tick && !t.leaving && t.run(lat, true) < t.scan();
        if t.finished(lat) || t.away > AWAY_LIMIT {
            let spec = Spec::roll(&mut self.rng);
            self.trains[i] = Train::waiting(&spec, self.rng.range(1.0, 5.0));
        } else if stuck {
            self.unstick(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: f32 = 5.0;

    fn params(seed: u64) -> SimParams {
        SimParams::new(&mut Rng::new(seed))
    }

    fn sim(seed: u64, aspect: f32) -> Sim {
        Sim::new(params(seed), aspect, seed.wrapping_mul(0x9e37_79b9) | 1)
    }

    fn lattice(seed: u64, p_cross: f32) -> Lattice {
        let mut rng = Rng::new(seed);
        let (fx, fy, vis) = grid_for(WALL, 12.0);
        let focus = Focus { x: (vis.x0 + vis.x1) / 2.0, y: (vis.y0 + vis.y1) / 2.0, sx: 12.0, sy: 6.0 };
        Lattice::generate(fx, fy, focus, p_cross, &mut rng)
    }

    /// Every consecutive pair in a queue is joined by the current adjacency.
    fn assert_connected(lat: &Lattice, t: &Train, what: &str) {
        let queue: Vec<(SegId, Dir)> = t.segs.iter().copied().collect();
        for w in queue.windows(2) {
            let ((a, da), (b, db)) = (w[0], w[1]);
            let via = lat.exit_port(a, da);
            assert_eq!(lat.entry_port(b, db), via, "{what}: {a} -> {b} do not share a port");
            assert_eq!(lat.next(a, via).map(|(s, _)| s), Some(b), "{what}: adjacency no longer leads {a} -> {b}");
        }
    }

    /// The two fine cells a port sits between, as grid coordinates.
    fn cells_beside(lat: &Lattice, p: Port) -> ((usize, usize), (usize, usize)) {
        let pos = lat.port_pos(p);
        if pos.x.fract() != 0.0 {
            let (i, j) = (pos.x as usize, pos.y as usize);
            ((i, j - 1), (i, j))
        } else {
            let (i, j) = (pos.x as usize, pos.y as usize);
            ((i - 1, j), (i, j))
        }
    }

    #[test]
    fn every_inner_port_has_degree_two() {
        let mut live = 0;
        for seed in 1..12 {
            let lat = lattice(seed, 0.2);
            for p in (0..lat.port_count() as u32).map(Port).filter(|&p| !lat.is_boundary(p)) {
                let (a, b) = cells_beside(&lat, p);
                if lat.leaf_at(a.0, a.1) == lat.leaf_at(b.0, b.1) {
                    // Between two cells of one coarse tile: no strand ends here.
                    assert_eq!(lat.at_port(p).count(), 0, "seed {seed}, port {p:?}");
                } else {
                    assert_eq!(lat.at_port(p).count(), 2, "seed {seed}, port {p:?} at {:?}", lat.port_pos(p));
                    live += 1;
                }
            }
        }
        assert!(live > 10_000);
    }

    #[test]
    fn boundary_ports_have_degree_one() {
        for seed in 1..12 {
            let lat = lattice(seed, 0.2);
            let boundary: Vec<Port> = (0..lat.port_count() as u32).map(Port).filter(|&p| lat.is_boundary(p)).collect();
            assert_eq!(boundary.len(), 2 * (lat.fx + lat.fy), "the grid's perimeter");
            for p in boundary {
                assert_eq!(lat.at_port(p).count(), 1, "seed {seed}, port {p:?}");
            }
        }
    }

    #[test]
    fn open_ends_are_far_off_screen() {
        for seed in 1..12 {
            let s = sim(seed, WALL);
            for p in (0..s.lat.port_count() as u32).map(Port).filter(|&p| s.lat.is_boundary(p)) {
                let pos = s.lat.port_pos(p);
                let gap = (s.vis.x0 - pos.x).max(pos.x - s.vis.x1).max(s.vis.y0 - pos.y).max(pos.y - s.vis.y1);
                assert!(gap >= (MARGIN_MACROS * MACRO) as f32 - 0.5, "seed {seed}: {pos:?} is {gap} cells from the picture");
            }
        }
    }

    #[test]
    fn arc_lengths_are_exact() {
        let lat = lattice(4, 0.2);
        let mut arcs = 0;
        for s in &lat.segs {
            if let Geom::Arc { r, .. } = s.geom {
                arcs += 1;
                let k = (r - 0.5).round();
                assert!((r - (k + 0.5)).abs() < 1e-6, "radii are k + 0.5");
                assert!((s.len - FRAC_PI_2 * (k + 0.5)).abs() < 1e-6, "k {k}: {}", s.len);
                // The endpoints are a chord of a quarter turn of that radius.
                let chord = (s.pos_ab(0.0) - s.pos_ab(s.len)).length();
                assert!((chord - r * 2f32.sqrt()).abs() < 1e-4);
            }
        }
        assert!(arcs > 100);
    }

    #[test]
    fn a_crossing_is_n_long() {
        let lat = lattice(5, 0.6);
        let mut crossings = 0;
        for lf in lat.leaves.iter().filter(|l| l.orient == Orient::Cross) {
            for seg in &lat.segs[lf.first..lf.first + 2 * lf.n] {
                crossings += 1;
                assert!((seg.len - lf.n as f32).abs() < 1e-6);
            }
        }
        assert!(crossings > 40);
        assert!(lat.leaves.iter().any(|l| l.n == 4) && lat.leaves.iter().any(|l| l.n == 1), "three tile scales");
    }

    #[test]
    fn a_train_follows_adjacency() {
        let mut s = sim(7, WALL);
        let mut moved = 0;
        for _ in 0..10_000 {
            s.step(1.0 / 60.0);
            for t in s.trains.iter().filter(|t| !t.segs.is_empty()) {
                assert_connected(&s.lat, t, "running");
                moved += 1;
            }
        }
        assert!(moved > 10_000, "trains ran: {moved}");
    }

    #[test]
    fn retile_never_touches_an_occupied_leaf() {
        let mut s = sim(11, WALL);
        s.trains.truncate(6);
        let mut rng = Rng::new(99);
        let (mut changed, mut refused) = (0, 0);
        for step in 0..10_000 {
            // Keep the trains moving, so occupancy changes underneath.
            if step % 4 == 0 {
                s.step(1.0 / 60.0);
            }
            let leaf = rng.int(0, s.lat.leaves.len() as u32 - 1) as usize;
            // Settle any dissolve, so only occupancy can refuse.
            s.lat.leaves[leaf].fade = 1.0;
            s.lat.leaves[leaf].prev = s.lat.leaves[leaf].orient;
            let occupied = occupied_leaves(&s.trains, &s.lat);
            let before: Vec<Orient> = occupied.iter().map(|&l| s.lat.leaves[l].orient).collect();
            let was = s.lat.leaves[leaf].orient;
            let did = s.lat.try_retile(leaf, &mut rng, &occupied);
            if occupied.contains(&leaf) {
                assert!(!did, "step {step}: re-tiled an occupied leaf");
                refused += 1;
            } else {
                assert!(did && s.lat.leaves[leaf].orient != was);
                changed += 1;
            }
            let after: Vec<Orient> = occupied.iter().map(|&l| s.lat.leaves[l].orient).collect();
            assert_eq!(before, after, "step {step}: an occupied leaf changed");
        }
        assert!(changed > 1000 && refused > 20, "changed {changed}, refused {refused}");
    }

    #[test]
    fn a_train_is_never_cut() {
        let mut s = sim(13, WALL);
        let mut retiles = 0;
        for _ in 0..6000 {
            s.step(1.0 / 60.0);
            // Far more switching than the real schedule, to stress it.
            for _ in 0..6 {
                let before = s.fading.len();
                s.retile_one();
                retiles += s.fading.len() - before;
            }
            for t in s.trains.iter().filter(|t| !t.segs.is_empty()) {
                assert_connected(&s.lat, t, "after a retile");
            }
        }
        assert!(retiles > 2000, "{retiles}");
    }

    #[test]
    fn an_open_end_respawns_off_screen() {
        let mut s = sim(3, WALL);
        let spec = Spec { kind: Kind::Shuttle, cars: 3, speed: 1.0, hue: 0.1, block_limit: 10.0 };
        let lat = &s.lat;
        let train = (0..lat.port_count() as u32)
            .map(Port)
            .filter(|&p| lat.is_boundary(p))
            .find_map(|p| {
                let seg = lat.at_port(p).next()?;
                let dir = if lat.segs[seg].b == p { Dir::Fwd } else { Dir::Rev };
                Train::place(lat, seg, dir, lat.segs[seg].len * 0.9, &spec, &|_| true)
            })
            .expect("a train fits against some open end");
        s.trains = vec![train];
        let mut saw_leaving = false;
        for _ in 0..60 * 90 {
            s.step(1.0 / 60.0);
            saw_leaving |= s.trains[0].leaving;
            if s.respawns > 0 {
                break;
            }
        }
        assert!(saw_leaving, "the train ran off its end");
        assert_eq!(s.respawns, 1, "and came back");
        let t = &s.trains[0];
        assert!(!t.leaving && !t.segs.is_empty());
        for &(seg, _) in &t.segs {
            assert!(s.lat.seg_offscreen(seg, &s.vis, 0.0), "segment {seg} is on screen at respawn");
        }
        assert_connected(&s.lat, t, "respawned");
    }

    #[test]
    fn same_seed_same_run() {
        let run = || {
            let mut s = sim(21, WALL);
            for _ in 0..600 {
                s.step(1.0 / 60.0);
            }
            s
        };
        let (a, b) = (run(), run());
        let heads = |s: &Sim| s.trains.iter().map(|t| (t.head.to_bits(), t.segs.iter().copied().collect::<Vec<_>>())).collect::<Vec<_>>();
        assert_eq!(heads(&a), heads(&b));
        let orients = |s: &Sim| s.lat.leaves.iter().map(|l| l.orient as u8).collect::<Vec<_>>();
        assert_eq!(orients(&a), orients(&b));
        let other = sim(22, WALL);
        assert_ne!(orients(&a), orients(&other), "another seed is another yard");
    }

    #[test]
    fn dt_is_clamped() {
        let mut s = sim(5, WALL);
        let mut capped = sim(5, WALL);
        let t = &s.trains[0];
        assert!(!t.segs.is_empty());
        let before = t.path_point(&s.lat, 0.0);
        let speed = t.speed;
        s.step(5.0);
        capped.step(MAX_DT);
        let after = s.trains[0].path_point(&s.lat, 0.0);
        assert!((after - before).length() <= speed * MAX_DT * 1.001, "moved {}", (after - before).length());
        assert_eq!(s.trains[0].head.to_bits(), capped.trains[0].head.to_bits(), "a 5 s hitch is a 50 ms step");
        assert_eq!(s.time, MAX_DT);
    }

    #[test]
    fn cars_lie_on_the_track() {
        let mut s = sim(17, WALL);
        let mut checked = 0;
        for _ in 0..3000 {
            s.step(1.0 / 60.0);
            for t in s.trains.iter().filter(|t| !t.segs.is_empty() && !t.leaving) {
                for (centre, _) in car_poses(t, &s.lat, CAR_LEN, CAR_GAP) {
                    let d = t.segs.iter().map(|&(seg, _)| s.lat.segs[seg].distance(centre)).fold(f32::MAX, f32::min);
                    // The sagitta of a chord: car_len^2 / 8r, on the tightest radius.
                    assert!(d <= CAR_LEN * CAR_LEN / (8.0 * 0.5), "a car is {d} cells off the track");
                    checked += 1;
                }
            }
        }
        assert!(checked > 10_000);
    }

    #[test]
    fn trains_never_share_or_cross_a_strand() {
        let mut s = sim(29, WALL);
        for step in 0..20_000 {
            s.step(1.0 / 60.0);
            let mut segs = HashSet::new();
            for t in s.trains.iter().filter(|t| !t.segs.is_empty()) {
                for &(seg, _) in &t.segs {
                    assert!(segs.insert(seg), "step {step}: segment {seg} is held by two trains");
                }
            }
            for t in s.trains.iter().filter(|t| !t.segs.is_empty()) {
                for &(seg, _) in &t.segs {
                    let mine: HashSet<SegId> = t.segs.iter().map(|&(g, _)| g).collect();
                    for c in &s.lat.conflicts[seg] {
                        assert!(mine.contains(c) || !segs.contains(c), "step {step}: segment {seg} crosses {c}, held by another train");
                    }
                }
            }
        }
    }

    #[test]
    fn backing_out_keeps_the_body_where_it_is() {
        let mut s = sim(8, WALL);
        for _ in 0..200 {
            s.step(1.0 / 60.0);
        }
        let mut t = s.trains.iter().find(|t| !t.segs.is_empty() && !t.leaving).unwrap().clone();
        let before = car_poses(&t, &s.lat, CAR_LEN, CAR_GAP);
        t.reverse(&s.lat);
        let after = car_poses(&t, &s.lat, CAR_LEN, CAR_GAP);
        assert_eq!(before.len(), after.len());
        for (b, a) in before.iter().zip(after.iter().rev()) {
            assert!((b.0 - a.0).length() < 1e-3, "{:?} vs {:?}", b.0, a.0);
        }
        assert_connected(&s.lat, &t, "reversed");
    }

    #[test]
    fn trains_start_spread_across_the_wall() {
        for seed in 1..30 {
            let s = sim(seed, WALL);
            assert_eq!(s.trains.len(), s.params.trains);
            let placed: Vec<f32> = s.trains.iter().filter(|t| !t.segs.is_empty())
                .map(|t| t.path_point(&s.lat, 0.0).x).collect();
            assert!(placed.len() + 1 >= s.trains.len(), "seed {seed}: only {} of {} placed", placed.len(), s.trains.len());
            let (lo, hi) = placed.iter().fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
            assert!(hi - lo > 0.4 * (s.vis.x1 - s.vis.x0), "seed {seed}: {lo}..{hi}");
        }
    }

    #[test]
    fn no_two_cars_of_different_trains_touch() {
        for seed in 1..40u64 {
            let mut s = sim(seed, WALL);
            for step in 0..60 * 120 {
                s.step(1.0 / 60.0);
                if step % 6 != 0 {
                    continue;
                }
                let cars: Vec<(usize, Vec2)> = s.trains.iter().enumerate()
                    .flat_map(|(i, t)| car_poses(t, &s.lat, CAR_LEN, CAR_GAP).into_iter().map(move |(c, _)| (i, c)))
                    .collect();
                for (a, ca) in cars.iter().enumerate() {
                    for cb in &cars[a + 1..] {
                        assert!(ca.0 == cb.0 || (ca.1 - cb.1).length() >= 0.3,
                            "seed {seed} step {step}: trains {} and {} overlap at {:?}\n{:?}\n{:?}", ca.0, cb.0, ca.1,
                            s.trains[ca.0].segs.iter().map(|&(g, d)| (g, d, s.lat.segs[g].leaf, s.lat.leaves[s.lat.segs[g].leaf].orient, s.lat.leaves[s.lat.segs[g].leaf].fade, s.lat.segs[g].bbox())).collect::<Vec<_>>(),
                            s.trains[cb.0].segs.iter().map(|&(g, d)| (g, d, s.lat.segs[g].leaf, s.lat.leaves[s.lat.segs[g].leaf].orient, s.lat.leaves[s.lat.segs[g].leaf].fade, s.lat.segs[g].bbox())).collect::<Vec<_>>());
                    }
                }
            }
        }
    }

    /// How a seeded run goes, for the numbers in the PR: trains on screen
    /// for over 60 s without reaching a segment they have not been on, the
    /// longest a train sat behind its own body, and hard stops on screen.
    /// Run with `--ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn probe_stagnation() {
        let (mut episodes, mut worst, mut hard_stops, mut self_worst) = (0, 0.0f32, 0, 0.0f32);
        let mut train_minutes = 0.0f32;
        for seed in 1..40u64 {
            let mut s = sim(seed, WALL);
            let n = s.trains.len();
            let mut seen: Vec<HashSet<SegId>> = vec![HashSet::new(); n];
            let mut stale = vec![0.0f32; n];
            let mut flagged = vec![false; n];
            let mut respawns = 0;
            let mut last: Vec<(f32, u32)> = vec![(0.0, 0); n];
            for _ in 0..60 * 300 {
                s.step(1.0 / 60.0);
                if s.respawns != respawns {
                    respawns = s.respawns;
                    seen.iter_mut().for_each(HashSet::clear);
                    last.iter_mut().for_each(|l| l.0 = 0.0);
                }
                for (i, t) in s.trains.iter().enumerate() {
                    if t.segs.is_empty() || t.leaving {
                        stale[i] = 0.0;
                        last[i] = (0.0, t.reversals);
                        continue;
                    }
                    let p = t.path_point(&s.lat, 0.0);
                    let on = p.x > s.vis.x0 && p.x < s.vis.x1 && p.y > s.vis.y0 && p.y < s.vis.y1;
                    if seen[i].insert(t.segs.back().unwrap().0) || !on {
                        stale[i] = 0.0;
                        flagged[i] = false;
                    } else {
                        stale[i] += 1.0 / 60.0;
                    }
                    if stale[i] > 60.0 && !flagged[i] {
                        flagged[i] = true;
                        episodes += 1;
                    }
                    worst = worst.max(stale[i]);
                    self_worst = self_worst.max(t.self_blocked);
                    if on {
                        train_minutes += 1.0 / 3600.0;
                        if last[i].0 > 0.8 && t.speed_now <= 1e-4 && last[i].1 == t.reversals {
                            hard_stops += 1;
                        }
                    }
                    last[i] = (t.speed_now, t.reversals);
                }
            }
        }
        println!("PROBE episodes>60s: {episodes}, worst stale {worst:.0}s, worst self-blocked {self_worst:.0}s, hard stops {hard_stops} in {train_minutes:.0} train-minutes on screen ({:.2}/min)", hard_stops as f32 / train_minutes);
    }

    #[test]
    fn no_train_stays_held_by_its_own_body() {
        let mut worst = 0.0f32;
        for seed in 1..26u64 {
            let mut s = sim(seed, WALL);
            for _ in 0..60 * 240 {
                s.step(1.0 / 60.0);
                for t in &s.trains {
                    worst = worst.max(t.self_blocked);
                }
            }
        }
        assert!(worst < 20.0, "a train sat behind its own body for {worst:.0} s");
    }

    #[test]
    fn no_train_stops_dead() {
        let (mut frames, mut moving) = (0u64, 0u64);
        for seed in 1..26u64 {
            let mut s = sim(seed, WALL);
            let mut last: Vec<(f32, u32, u32)> = s.trains.iter().map(|t| (0.0, t.reversals, 0)).collect();
            for step in 0..60 * 240 {
                s.step(1.0 / 60.0);
                for (i, t) in s.trains.iter().enumerate() {
                    let fresh = t.segs.is_empty() || t.leaving;
                    // A train just placed, or backing out, is not braking.
                    if !fresh && last[i].1 == t.reversals && last[i].2 == s.respawns {
                        frames += 1;
                        moving += u64::from(last[i].0 > 0.8);
                        assert!(!(last[i].0 > 0.8 && t.speed_now <= 1e-4),
                            "seed {seed} step {step}: train {i} went from {:.2} cells/s to a stop in one frame", last[i].0);
                    }
                    last[i] = (if fresh { 0.0 } else { t.speed_now }, t.reversals, s.respawns);
                }
            }
        }
        assert!(moving * 2 > frames, "the trains were mostly running: {moving} of {frames}");
    }

    #[test]
    fn a_train_never_enters_a_dissolving_leaf() {
        let mut s = sim(31, WALL);
        for _ in 0..120 {
            s.step(1.0 / 60.0);
        }
        // A leaf that stays mid-dissolve for the whole test, in the way of
        // a running train: its next segment's leaf.
        let i = s.trains.iter().position(|t| !t.segs.is_empty() && !t.leaving).unwrap();
        let leaf = s.trains[i].leaves_ahead(&s.lat, 100.0)[0];
        s.lat.leaves[leaf].fade = 0.0;
        for step in 0..60 * 20 {
            s.step(1.0 / 60.0);
            for (k, t) in s.trains.iter().enumerate() {
                for &(seg, _) in &t.segs {
                    assert!(s.lat.segs[seg].leaf != leaf, "step {step}: train {k} entered a dissolving leaf");
                }
            }
        }
    }

    #[test]
    fn the_track_ahead_of_a_head_is_left_alone() {
        let mut s = sim(37, WALL);
        let mut checked = 0;
        for step in 0..60 * 90 {
            s.step(1.0 / 60.0);
            let watched: Vec<(LeafId, Orient)> = s.trains.iter()
                .flat_map(|t| t.leaves_ahead(&s.lat, HORIZON))
                .map(|l| (l, s.lat.leaves[l].orient))
                .collect();
            for _ in 0..8 {
                s.retile_one();
            }
            for (l, was) in watched {
                assert_eq!(s.lat.leaves[l].orient, was, "step {step}: leaf {l} changed within a head's horizon");
                checked += 1;
            }
        }
        assert!(checked > 5000, "{checked}");
    }

    #[test]
    fn a_retile_never_shuts_a_train_in() {
        let mut s = sim(41, WALL);
        let mut refused = 0;
        for step in 0..60 * 120 {
            s.step(1.0 / 60.0);
            for _ in 0..4 {
                let before: Vec<bool> = s.trains.iter().map(|t| t.shut_in(&s.lat)).collect();
                let (orients, fading) = (s.lat.leaves.iter().map(|l| l.orient).collect::<Vec<_>>(), s.fading.len());
                s.retile_one();
                let now: Vec<bool> = s.trains.iter().map(|t| t.shut_in(&s.lat)).collect();
                for (k, (&b, &n)) in before.iter().zip(&now).enumerate() {
                    assert!(b || !n, "step {step}: a retile shut train {k} in");
                }
                refused += usize::from(s.fading.len() == fading && orients != s.lat.leaves.iter().map(|l| l.orient).collect::<Vec<_>>());
            }
        }
        assert_eq!(refused, 0, "an undone retile leaves the layout as it was");
    }

    #[test]
    fn crossings_are_entered_only_with_room_beyond() {
        let (mut backed_out, mut minutes) = (0u32, 0.0f32);
        for seed in 1..26u64 {
            let mut s = sim(seed, WALL);
            for _ in 0..60 * 240 {
                s.step(1.0 / 60.0);
            }
            backed_out += s.trains.iter().map(|t| t.reversals).sum::<u32>();
            minutes += 4.0 * s.trains.len() as f32;
        }
        // Without the room rule it is 64 in 804 train-minutes.
        assert!(backed_out as f32 / minutes < 0.06, "{backed_out} standoffs in {minutes} train-minutes");
    }

    #[test]
    fn a_tail_segment_is_held_a_car_gap_past_the_last_car() {
        let s = sim(5, WALL);
        let mut t = s.trains.iter().find(|t| t.segs.len() > 2).expect("a train over several segments").clone();
        let front = s.lat.segs[t.segs[0].0].len;
        let queued = t.segs.len();
        // The last car is half a gap clear of the front segment: it stays.
        t.head += t.len + CAR_GAP * 0.5 + front - t.covered(&s.lat);
        t.head = t.head.max(0.0);
        let at = t.covered(&s.lat) - front - t.len;
        assert!((at - CAR_GAP * 0.5).abs() < 1e-3 || t.head == 0.0, "the setup: {at}");
        if t.head > 0.0 {
            t.drop_tail(&s.lat);
            assert_eq!(t.segs.len(), queued, "released before the tail was a gap past it");
            t.head += CAR_GAP;
            t.drop_tail(&s.lat);
            assert_eq!(t.segs.len(), queued - 1, "and released once it was");
        }
    }

    #[test]
    fn trains_are_not_left_shut_in() {
        let (mut frames, mut shut) = (0u32, 0u32);
        for seed in 1..16u64 {
            let mut s = sim(seed, WALL);
            for _ in 0..60 * 120 {
                s.step(1.0 / 60.0);
                for t in s.trains.iter().filter(|t| !t.segs.is_empty() && !t.leaving) {
                    frames += 1;
                    shut += u32::from(t.shut_in(&s.lat));
                }
            }
        }
        assert!(shut * 100 < frames, "{shut} of {frames} train-frames were shut in");
    }

    #[test]
    fn a_train_keeps_a_car_gap_behind_the_one_ahead() {
        let mut pairs = 0;
        for seed in 1..26u64 {
            let mut s = sim(seed, WALL);
            for step in 0..60 * 240 {
                s.step(1.0 / 60.0);
                for (a, ta) in s.trains.iter().enumerate() {
                    if ta.segs.is_empty() {
                        continue;
                    }
                    let rest = s.lat.segs[ta.segs.back().unwrap().0].len - ta.head;
                    let Some(&next) = ta.ahead(&s.lat, rest + 0.01).first() else { continue };
                    for (b, tb) in s.trains.iter().enumerate() {
                        // (A train that has backed out has its tail where its
                        // head was, stopped a margin short: closer than the
                        // gap, but never touching.)
                        if a == b || ta.reversals > 0 || tb.reversals > 0 || tb.segs.front().map(|&(g, _)| g) != Some(next) {
                            continue;
                        }
                        pairs += 1;
                        let gap = (ta.path_point(&s.lat, 0.0) - tb.path_point(&s.lat, tb.len)).length();
                        assert!(gap >= CAR_GAP * 0.9, "seed {seed} step {step}: train {a} is {gap:.3} cells behind train {b} (reversals {} {}, head {:.2}, tail offset {:.2})", ta.reversals, tb.reversals, ta.head, tb.covered(&s.lat) - tb.len);
                    }
                }
            }
        }
        assert!(pairs > 100, "trains did queue behind one another: {pairs}");
    }

    #[test]
    fn params_stay_in_their_bands() {
        for seed in 1..2000 {
            let p = params(seed);
            assert!((8.0..10.5).contains(&p.fine_rows));
            assert!((0.06..0.12).contains(&p.p_cross));
            assert!((6..=10).contains(&p.trains));
            assert!(p.retile_every[0] < p.retile_every[1]);
        }
    }

    #[test]
    fn the_tile_texture_describes_every_cell() {
        let mut s = sim(2, WALL);
        let bytes = s.tile_bytes();
        assert_eq!(bytes.len(), s.lat.fx * s.lat.fy * 4);
        assert!(!s.tiles_dirty());
        for j in 0..s.lat.fy {
            for i in 0..s.lat.fx {
                let lf = &s.lat.leaves[s.lat.leaf_at(i, j)];
                let p = (j * s.lat.fx + i) * 4;
                assert_eq!(1usize << bytes[p], lf.n);
                assert_eq!(bytes[p + 1], lf.orient as u8);
                assert_eq!(bytes[p + 3], 255, "settled");
                assert!(i >= lf.x && i < lf.x + lf.n && j >= lf.y && j < lf.y + lf.n);
            }
        }
        // A re-tile starts a dissolve from one layout to another.
        let mut rng = Rng::new(1);
        let leaf = s.lat.leaves.iter().position(|l| l.n == 1).unwrap();
        assert!(s.lat.try_retile(leaf, &mut rng, &HashSet::new()));
        let lf = s.lat.leaves[leaf];
        let p = (lf.y * s.lat.fx + lf.x) * 4;
        let fresh = s.lat.tile_bytes();
        assert_eq!(fresh[p + 3], 0);
        assert_ne!(fresh[p + 1], fresh[p + 2]);
    }
}
