//! The intersection arrangement of two triangle soups.
//!
//! Every point of the arrangement has one id. Input vertices of both meshes
//! are merged by exact position. A new point is created only from an exact
//! symbolic description, so every triangle that meets the same geometric
//! point names it the same way:
//!
//! - an edge crossing the interior of a triangle of the other mesh
//!   (`EdgeFace`), or
//! - two edges, one per mesh, crossing at interior points (`EdgeEdge`).
//!
//! Which description applies is decided with exact `orient3d` / `orient2d`
//! predicates on the input coordinates, never on computed points. Computed
//! coordinates are only used for geometry (where to put the point), in
//! `f64`. Each triangle collects the points on its edges (shared through a
//! per-edge list, so neighbours agree), the points inside it and the cut
//! segments crossing it; segments that run along an edge are recorded as
//! edge cuts instead.
use super::predicates::{orient2d, orient3d};
use crate::{Mesh, topology::FxHashMap};
use anyhow::{Result, bail, ensure};
use glam::{DVec2, DVec3};

/// A triangle of either input.
pub(crate) struct Tri {
    /// Point ids.
    pub v: [u32; 3],
    /// Vertex indices in the source mesh.
    pub orig: [u32; 3],
    /// Corner indices within the source face.
    pub corners: [u32; 3],
    pub face: u32,
    /// 0 for the first operand, 1 for the second.
    pub mesh: u8,
    /// Unnormalized normal, in floating point.
    pub normal: DVec3,
}

/// Constraints collected for one triangle.
#[derive(Default)]
pub(crate) struct TriCuts {
    pub interior: Vec<u32>,
    pub segments: Vec<[u32; 2]>,
    pub coplanar: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    EdgeFace(u64, u32),
    EdgeEdge(u64, u64),
}

/// Where a point lies relative to a coplanar triangle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Outside,
    Vertex,
    /// On the interior of edge `k` (from corner `k` to `k + 1`).
    Edge(usize),
    Inside,
}

pub(crate) struct Arrangement {
    pub points: Vec<DVec3>,
    pub tris: Vec<Tri>,
    /// The point id of every source vertex, per operand.
    pub ids: [Vec<u32>; 2],
    /// Triangles before this index come from the first operand.
    pub split: usize,
    keys: FxHashMap<Key, u32>,
    /// Points strictly inside each edge, sorted along it by `finalize`.
    pub edge_points: FxHashMap<u64, Vec<u32>>,
    pub cuts: FxHashMap<u32, TriCuts>,
    /// Cuts running along an edge: `(edge, from, to)`.
    pub edge_cuts: Vec<(u64, u32, u32)>,
    point_limit: usize,
}

#[inline]
pub(crate) fn pack(a: u32, b: u32) -> u64 {
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    (u64::from(low) << 32) | u64::from(high)
}

#[inline]
pub(crate) fn unpack(key: u64) -> (u32, u32) {
    ((key >> 32) as u32, (key & 0xffff_ffff) as u32)
}

/// The two coordinates other than `axis`, in cyclic order.
#[inline]
pub(crate) fn project(p: DVec3, axis: usize) -> DVec2 {
    DVec2::new(p[(axis + 1) % 3], p[(axis + 2) % 3])
}

/// The axis along which `normal` is largest.
#[inline]
pub(crate) fn dominant_axis(normal: DVec3) -> usize {
    let n = normal.abs();
    if n.x >= n.y && n.x >= n.z {
        0
    } else if n.y >= n.z {
        1
    } else {
        2
    }
}

#[inline]
fn sign(value: f64) -> i8 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

impl Arrangement {
    pub(crate) fn new(
        a: &Mesh,
        b: &Mesh,
        triangle_limit: usize,
        point_limit: usize,
    ) -> Result<Self> {
        let mut points = Vec::with_capacity(a.positions.len() + b.positions.len());
        let mut lookup: FxHashMap<[u64; 3], u32> = FxHashMap::default();
        let mut tris = Vec::new();
        let mut split = 0;
        let mut vertex_ids: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
        for (index, mesh) in [a, b].into_iter().enumerate() {
            let ids: Vec<u32> = mesh
                .positions
                .iter()
                .map(|p| {
                    let p = p.as_dvec3() + DVec3::ZERO; // normalizes -0.0
                    let key = [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
                    *lookup.entry(key).or_insert_with(|| {
                        points.push(p);
                        (points.len() - 1) as u32
                    })
                })
                .collect();
            let triangles = mesh.triangles_with_faces();
            ensure!(
                triangles.len() <= triangle_limit,
                "Boolean operands may have at most {triangle_limit} triangles"
            );
            for (triangle, face) in triangles {
                let polygon = &mesh.faces[face];
                let corners =
                    triangle.map(|v| polygon.iter().position(|&w| w == v).unwrap_or(0) as u32);
                let v = triangle.map(|i| ids[i as usize]);
                let [p0, p1, p2] = v.map(|i| points[i as usize]);
                let normal = (p1 - p0).cross(p2 - p0);
                let axis = dominant_axis(normal);
                ensure!(
                    v[0] != v[1]
                        && v[1] != v[2]
                        && v[0] != v[2]
                        && orient2d(project(p0, axis), project(p1, axis), project(p2, axis)) != 0.0,
                    "Boolean operand has a degenerate triangle"
                );
                tris.push(Tri {
                    v,
                    orig: triangle,
                    corners,
                    face: face as u32,
                    mesh: index as u8,
                    normal,
                });
            }
            if index == 0 {
                split = tris.len();
            }
            vertex_ids[index] = ids;
        }
        Ok(Self {
            points,
            tris,
            ids: vertex_ids,
            split,
            keys: FxHashMap::default(),
            edge_points: FxHashMap::default(),
            cuts: FxHashMap::default(),
            edge_cuts: Vec::new(),
            point_limit,
        })
    }

    #[inline]
    fn pos(&self, id: u32) -> DVec3 {
        self.points[id as usize]
    }

    fn edge(&self, t: usize, k: usize) -> (u32, u32) {
        let v = self.tris[t].v;
        (v[k], v[(k + 1) % 3])
    }

    fn add_edge_point(&mut self, edge: u64, point: u32) {
        self.edge_points.entry(edge).or_default().push(point);
    }

    fn cuts_mut(&mut self, t: usize) -> &mut TriCuts {
        self.cuts.entry(t as u32).or_default()
    }

    fn point(&mut self, key: Key, make: impl FnOnce(&Self) -> DVec3) -> Result<u32> {
        if let Some(&id) = self.keys.get(&key) {
            return Ok(id);
        }
        ensure!(
            self.points.len() < self.point_limit,
            "Boolean would create more than {} intersection points",
            self.point_limit
        );
        let position = make(self);
        ensure!(position.is_finite(), "Boolean produced a non-finite point");
        let id = self.points.len() as u32;
        self.points.push(position);
        self.keys.insert(key, id);
        Ok(id)
    }

    /// Where `point` (coplanar with triangle `t`) lies relative to it.
    fn locate(&self, point: u32, t: usize) -> Result<Location> {
        let tri = &self.tris[t];
        if tri.v.contains(&point) {
            return Ok(Location::Vertex);
        }
        let axis = dominant_axis(tri.normal);
        let p = tri.v.map(|v| project(self.pos(v), axis));
        let q = project(self.pos(point), axis);
        let area = sign(orient2d(p[0], p[1], p[2]));
        let mut zero = None;
        let mut zeros = 0;
        for k in 0..3 {
            let side = sign(orient2d(p[k], p[(k + 1) % 3], q)) * area;
            if side < 0 {
                return Ok(Location::Outside);
            }
            if side == 0 {
                zeros += 1;
                zero = Some(k);
            }
        }
        match (zeros, zero) {
            (0, _) => Ok(Location::Inside),
            (1, Some(k)) => Ok(Location::Edge(k)),
            _ => bail!("Boolean met two distinct points at one position"),
        }
    }

    /// Intersect triangle `t` (first operand) with `u` (second operand).
    pub(crate) fn intersect(&mut self, t: usize, u: usize) -> Result<()> {
        let tp = self.tris[t].v.map(|v| self.pos(v));
        let up = self.tris[u].v.map(|v| self.pos(v));
        let ot = tp.map(|p| sign(orient3d(up[0], up[1], up[2], p)));
        if ot.iter().all(|&s| s > 0) || ot.iter().all(|&s| s < 0) {
            return Ok(());
        }
        let ou = up.map(|p| sign(orient3d(tp[0], tp[1], tp[2], p)));
        if ou.iter().all(|&s| s > 0) || ou.iter().all(|&s| s < 0) {
            return Ok(());
        }
        if ot.iter().all(|&s| s == 0) {
            return self.coplanar(t, u);
        }
        let mut found = Vec::with_capacity(4);
        self.collect(t, u, ot, &mut found)?;
        self.collect(u, t, ou, &mut found)?;
        found.sort_unstable();
        found.dedup();
        match found.len() {
            0 | 1 => Ok(()),
            2 => {
                let (p, q) = (found[0], found[1]);
                for (x, o) in [(t, ot), (u, ou)] {
                    match (0..3).find(|&k| o[k] == 0 && o[(k + 1) % 3] == 0) {
                        Some(k) => {
                            let (a, b) = self.edge(x, k);
                            self.edge_cuts.push((pack(a, b), p, q));
                        }
                        None => self.cuts_mut(x).segments.push([p, q]),
                    }
                }
                Ok(())
            }
            _ => bail!("Boolean met a degenerate intersection between two triangles"),
        }
    }

    /// Points where the boundary of triangle `a` meets the plane of `b`
    /// inside `b`. `oa` holds each corner of `a` against `b`'s plane.
    fn collect(&mut self, a: usize, b: usize, oa: [i8; 3], found: &mut Vec<u32>) -> Result<()> {
        let av = self.tris[a].v;
        let bv = self.tris[b].v;
        for i in 0..3 {
            if oa[i] != 0 {
                continue;
            }
            match self.locate(av[i], b)? {
                Location::Outside => {}
                Location::Vertex => found.push(av[i]),
                Location::Edge(k) => {
                    let (x, y) = self.edge(b, k);
                    self.add_edge_point(pack(x, y), av[i]);
                    found.push(av[i]);
                }
                Location::Inside => {
                    self.cuts_mut(b).interior.push(av[i]);
                    found.push(av[i]);
                }
            }
        }
        let bp = bv.map(|v| self.pos(v));
        for i in 0..3 {
            let j = (i + 1) % 3;
            if oa[i] * oa[j] >= 0 {
                continue;
            }
            let (e0, e1) = (av[i], av[j]);
            let edge = pack(e0, e1);
            let (p0, p1) = (self.pos(e0), self.pos(e1));
            let s = [0, 1, 2].map(|k| sign(orient3d(p0, p1, bp[k], bp[(k + 1) % 3])));
            let positive = s.iter().any(|&x| x > 0);
            let negative = s.iter().any(|&x| x < 0);
            if positive && negative {
                continue;
            }
            let zeros: Vec<usize> = (0..3).filter(|&k| s[k] == 0).collect();
            let point = match zeros.len() {
                0 => {
                    let id = self.point(Key::EdgeFace(edge, b as u32), |this| {
                        edge_plane_point(p0, p1, this.tris[b].normal, bp[0])
                    })?;
                    self.cuts_mut(b).interior.push(id);
                    id
                }
                1 => {
                    let k = zeros[0];
                    let (f0, f1) = (bv[k], bv[(k + 1) % 3]);
                    let other = pack(f0, f1);
                    let key = Key::EdgeEdge(edge.min(other), edge.max(other));
                    let id = self.point(key, |this| {
                        line_line_point(p0, p1, this.pos(f0), this.pos(f1))
                    })?;
                    self.add_edge_point(other, id);
                    id
                }
                2 => {
                    // Through the corner shared by the two zero edges.
                    let corner = match (zeros[0], zeros[1]) {
                        (0, 1) => 1,
                        (1, 2) => 2,
                        _ => 0,
                    };
                    bv[corner]
                }
                _ => continue,
            };
            self.add_edge_point(edge, point);
            found.push(point);
        }
        Ok(())
    }

    /// Two coplanar triangles: share their overlap's outline.
    fn coplanar(&mut self, t: usize, u: usize) -> Result<()> {
        let axis = dominant_axis(self.tris[t].normal);
        let tv = self.tris[t].v;
        let uv = self.tris[u].v;
        let loc_t = [
            self.locate(tv[0], u)?,
            self.locate(tv[1], u)?,
            self.locate(tv[2], u)?,
        ];
        let loc_u = [
            self.locate(uv[0], t)?,
            self.locate(uv[1], t)?,
            self.locate(uv[2], t)?,
        ];
        for (vertices, locations, other) in [(tv, loc_t, u), (uv, loc_u, t)] {
            for (&vertex, &location) in vertices.iter().zip(&locations) {
                match location {
                    Location::Inside => self.cuts_mut(other).interior.push(vertex),
                    Location::Edge(k) => {
                        let (x, y) = self.edge(other, k);
                        self.add_edge_point(pack(x, y), vertex);
                    }
                    _ => {}
                }
            }
        }
        let p2 = |this: &Self, id: u32| project(this.pos(id), axis);
        // Proper crossings between the two outlines.
        let mut crossings: Vec<(usize, usize, u32)> = Vec::new();
        for i in 0..3 {
            let (e0, e1) = (tv[i], tv[(i + 1) % 3]);
            for k in 0..3 {
                let (f0, f1) = (uv[k], uv[(k + 1) % 3]);
                if e0 == f0 || e0 == f1 || e1 == f0 || e1 == f1 {
                    continue;
                }
                let (a0, a1, b0, b1) = (p2(self, e0), p2(self, e1), p2(self, f0), p2(self, f1));
                let (s0, s1) = (sign(orient2d(b0, b1, a0)), sign(orient2d(b0, b1, a1)));
                let (s2, s3) = (sign(orient2d(a0, a1, b0)), sign(orient2d(a0, a1, b1)));
                if s0 * s1 < 0 && s2 * s3 < 0 {
                    let (ek, fk) = (pack(e0, e1), pack(f0, f1));
                    let key = Key::EdgeEdge(ek.min(fk), ek.max(fk));
                    let id = self.point(key, |this| {
                        line_line_point(this.pos(e0), this.pos(e1), this.pos(f0), this.pos(f1))
                    })?;
                    self.add_edge_point(ek, id);
                    self.add_edge_point(fk, id);
                    crossings.push((i, k, id));
                }
            }
        }
        // Boxes that overlap do not mean triangles do, and a large face meets
        // the boxes of every small one resting on it.
        if crossings.is_empty()
            && loc_t
                .iter()
                .chain(&loc_u)
                .all(|&location| location == Location::Outside)
        {
            return Ok(());
        }
        self.cuts_mut(t).coplanar.push(u as u32);
        self.cuts_mut(u).coplanar.push(t as u32);
        // Each outline's edges clipped to the other triangle become cuts.
        for (own, own_loc, other, other_loc, other_tri, flip) in [
            (uv, loc_u, tv, loc_t, t, false),
            (tv, loc_t, uv, loc_u, u, true),
        ] {
            for k in 0..3 {
                let (f0, f1) = (own[k], own[(k + 1) % 3]);
                let mut on: Vec<u32> = Vec::with_capacity(4);
                if own_loc[k] != Location::Outside {
                    on.push(f0);
                }
                if own_loc[(k + 1) % 3] != Location::Outside {
                    on.push(f1);
                }
                for &(i, j, id) in &crossings {
                    let edge_index = if flip { i } else { j };
                    if edge_index == k {
                        on.push(id);
                    }
                }
                for (index, &location) in other_loc.iter().enumerate() {
                    if location == Location::Edge(k) {
                        on.push(other[index]);
                    }
                }
                on.sort_unstable();
                on.dedup();
                if on.len() < 2 {
                    continue;
                }
                let origin = self.pos(f0);
                let direction = self.pos(f1) - origin;
                on.sort_by(|&x, &y| {
                    (self.pos(x) - origin)
                        .dot(direction)
                        .total_cmp(&(self.pos(y) - origin).dot(direction))
                });
                let (p, q) = (on[0], on[on.len() - 1]);
                // Along this triangle's own edge it is an edge cut here.
                self.edge_cuts.push((pack(f0, f1), p, q));
                // In the other triangle: an edge cut if collinear with one of
                // its edges, otherwise an interior segment.
                let (a0, a1) = (p2(self, f0), p2(self, f1));
                let collinear = (0..3).find(|&e| {
                    let (g0, g1) = (other[e], other[(e + 1) % 3]);
                    orient2d(a0, a1, p2(self, g0)) == 0.0 && orient2d(a0, a1, p2(self, g1)) == 0.0
                });
                match collinear {
                    Some(e) => {
                        let (g0, g1) = (other[e], other[(e + 1) % 3]);
                        self.edge_cuts.push((pack(g0, g1), p, q));
                    }
                    None => self.cuts_mut(other_tri).segments.push([p, q]),
                }
            }
        }
        Ok(())
    }

    /// Sort each edge's points from its lower to its higher endpoint id.
    pub(crate) fn finalize(&mut self) {
        let points = &self.points;
        for (&edge, list) in &mut self.edge_points {
            let (a, b) = unpack(edge);
            let origin = points[a as usize];
            let direction = points[b as usize] - origin;
            list.sort_unstable();
            list.dedup();
            list.retain(|&p| p != a && p != b);
            list.sort_by(|&x, &y| {
                (points[x as usize] - origin)
                    .dot(direction)
                    .total_cmp(&(points[y as usize] - origin).dot(direction))
            });
        }
        for cuts in self.cuts.values_mut() {
            cuts.interior.sort_unstable();
            cuts.interior.dedup();
            cuts.segments.retain(|s| s[0] != s[1]);
            for s in &mut cuts.segments {
                s.sort_unstable();
            }
            cuts.segments.sort_unstable();
            cuts.segments.dedup();
            cuts.coplanar.sort_unstable();
            cuts.coplanar.dedup();
        }
    }

    /// The points along edge `a`-`b` from `a` to `b`, endpoints included.
    pub(crate) fn edge_chain(&self, a: u32, b: u32) -> Vec<u32> {
        let mut chain = vec![a];
        if let Some(list) = self.edge_points.get(&pack(a, b)) {
            if a < b {
                chain.extend_from_slice(list);
            } else {
                chain.extend(list.iter().rev());
            }
        }
        chain.push(b);
        chain
    }
}

/// Where segment `p0`-`p1` crosses the plane through `on` with `normal`.
fn edge_plane_point(p0: DVec3, p1: DVec3, normal: DVec3, on: DVec3) -> DVec3 {
    let d0 = normal.dot(p0 - on);
    let d1 = normal.dot(p1 - on);
    let denominator = d0 - d1;
    if denominator == 0.0 {
        return (p0 + p1) * 0.5;
    }
    let t = (d0 / denominator).clamp(0.0, 1.0);
    if t <= 0.5 {
        p0 + (p1 - p0) * t
    } else {
        p1 + (p0 - p1) * (1.0 - t)
    }
}

/// The meeting point of two coplanar, crossing segments.
fn line_line_point(e0: DVec3, e1: DVec3, f0: DVec3, f1: DVec3) -> DVec3 {
    let de = e1 - e0;
    let df = f1 - f0;
    let cross = de.cross(df);
    let length2 = cross.length_squared();
    if length2 == 0.0 {
        return (e0 + e1) * 0.5;
    }
    let s = ((f0 - e0).cross(df).dot(cross) / length2).clamp(0.0, 1.0);
    e0 + de * s
}
