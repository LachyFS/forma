//! Quadric error metric decimation: Blender's Decimate modifier in Collapse
//! mode.
//!
//! [`Mesh::decimated`] triangulates the mesh and repeatedly collapses the
//! edge whose collapse adds the least error (Garland and Heckbert's quadric
//! error metrics, area weighted) until the triangle count reaches the
//! requested fraction, the way Blender measures its ratio. Each collapse
//! places the merged vertex at the point that minimizes the summed quadric
//! (solving the 3 x 3 system), falling back to the best point on the edge
//! when the system is singular, as it is on flat or creased regions.
//!
//! Collapses are kept in a binary heap with lazy invalidation: every entry
//! records a stamp of both endpoints and is skipped when either vertex has
//! changed since it was pushed. A collapse is rejected when it would
//!
//! - break the link condition (the result would stop being a manifold),
//!   join two boundary (or preserved seam) vertices through an interior
//!   edge, or create a duplicate triangle;
//! - turn any surviving triangle by 90 degrees or more, or make it
//!   degenerate.
//!
//! Boundary edges add constraint planes perpendicular to their triangle so
//! open borders keep their shape. Vertices on non-manifold edges, on
//! inconsistently wound edges or at non-manifold fans are locked: they never
//! move, so such input decimates around them and stays valid.
//!
//! Attributes: UVs live on triangle corners. When an edge collapses, the
//! corners at its two vertices are grouped into wedges (corners that share
//! one UV value, joined across the collapsed edge where it is not a seam).
//! Each wedge receives one new UV, the barycentric interpolation of the new
//! position inside the wedge triangle that contains it best, so UVs stay
//! continuous away from seams and linear layouts are reproduced exactly.
//! Weight layers interpolate along the collapsed edge. Seam and sharp flags
//! follow the edges they were on.
use crate::{
    Mesh, UvMap, WeightLayer,
    attributes::edge_key,
    topology::{FxHashMap, FxHasher},
};
use anyhow::{Result, bail, ensure};
use glam::{DMat3, DVec3, Vec2};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashSet},
    hash::BuildHasherDefault,
};

type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

/// Most vertices and faces a mesh may have.
const ELEMENT_LIMIT: usize = 2_000_000;
/// Most triangles the triangulated input may have.
const TRIANGLE_LIMIT: usize = 4_000_000;
/// Constraint plane weight for preserved boundaries, seams and the symmetry
/// plane, relative to the area weight of ordinary face planes.
const STRONG_WEIGHT: f64 = 1000.0;
/// Constraint plane weight for boundaries that are not preserved.
const WEAK_WEIGHT: f64 = 1.0;
/// Two corner UVs closer than this (in every map) belong to one wedge.
const UV_MATCH: f32 = 1.0e-6;
/// Smallest cosine between a triangle's normal before and after a collapse.
const MIN_NORMAL_COS: f64 = 1.0e-3;
/// Smallest squared doubled triangle area a collapse may produce. The
/// validator rejects `1e-20`; this keeps a margin after rounding to `f32`.
const MIN_AREA2: f64 = 1.0e-18;
/// Smallest doubled triangle area relative to its longest squared edge.
const MIN_SHAPE: f64 = 1.0e-6;
const NO_MIRROR: u32 = u32::MAX;

/// A mirror axis for symmetric decimation. The symmetry plane passes
/// through the mesh origin, as in Blender.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecimateAxis {
    X,
    Y,
    Z,
}

impl DecimateAxis {
    fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

/// Options for [`Mesh::decimated`] (Blender's Decimate modifier, Collapse).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecimateOptions {
    /// Fraction of triangles to keep, from 0 to 1. Counted in triangles like
    /// Blender: a quad counts as two. 1 keeps the mesh unchanged.
    pub ratio: f32,
    /// Hold open borders with strong constraint planes. When off they still
    /// get weak planes so borders do not collapse inwards freely. Blender
    /// always preserves borders strongly, so this defaults to on.
    pub preserve_boundary: bool,
    /// Treat UV seams and UV discontinuities like borders: they keep their
    /// shape and are never merged with each other through other edges.
    pub preserve_seams: bool,
    /// Decimate symmetrically about the plane through the origin normal to
    /// this axis (Blender's Symmetry option). Mirrored edge pairs collapse
    /// together and vertices on the plane stay on it.
    pub symmetry: Option<DecimateAxis>,
    /// Output triangles only. When off (Blender's default), triangle pairs
    /// that still form an untouched part of one original polygon are joined
    /// back into quads where the quad is convex and nearly flat.
    pub triangulate_result: bool,
    /// Name of a weight layer that restricts decimation (Blender's vertex
    /// group): weight 1 decimates freely, weight 0 is preserved.
    pub vertex_group: Option<String>,
    /// How strongly low vertex group weights preserve geometry (Blender's
    /// Factor), from 0 to 1000.
    pub vertex_group_factor: f32,
    /// Use one minus the vertex group weight.
    pub invert_vertex_group: bool,
}

impl Default for DecimateOptions {
    fn default() -> Self {
        Self {
            ratio: 1.0,
            preserve_boundary: true,
            preserve_seams: false,
            symmetry: None,
            triangulate_result: false,
            vertex_group: None,
            vertex_group_factor: 1.0,
            invert_vertex_group: false,
        }
    }
}

impl Mesh {
    /// A decimated copy of this mesh: Blender's Decimate modifier in
    /// Collapse mode, using quadric error metrics.
    ///
    /// The result has about `ratio` times the triangle count of the
    /// triangulated input (fewer collapses happen when the remaining edges
    /// cannot collapse safely). Closed manifold input stays closed and
    /// manifold with consistent winding; open borders, UV seams (optionally),
    /// UVs, weights and edge flags are preserved as described in the module
    /// documentation. Face groups are dropped.
    ///
    /// Limits: at most four million triangles after triangulation. Vertices
    /// on non-manifold or inconsistently wound edges never move.
    pub fn decimated(&self, options: &DecimateOptions) -> Result<Mesh> {
        ensure!(
            options.ratio.is_finite() && (0.0..=1.0).contains(&options.ratio),
            "Decimate ratio must be between 0 and 1"
        );
        ensure!(
            options.vertex_group_factor.is_finite()
                && (0.0..=1000.0).contains(&options.vertex_group_factor),
            "Vertex group factor must be between 0 and 1000"
        );
        self.validate()?;
        let group = match &options.vertex_group {
            Some(name) => {
                let layer = self
                    .weight_layer(name)
                    .ok_or_else(|| anyhow::anyhow!("No vertex group named '{name}'"))?;
                Some(
                    layer
                        .weights
                        .iter()
                        .map(|&w| {
                            let w = w.clamp(0.0, 1.0);
                            if options.invert_vertex_group {
                                1.0 - w
                            } else {
                                w
                            }
                        })
                        .collect(),
                )
            }
            None => None,
        };
        if options.ratio >= 1.0 && !options.triangulate_result {
            return Ok(self.clone());
        }
        let settings = Settings {
            ratio: f64::from(options.ratio),
            max_error: None,
            boundary_weight: if options.preserve_boundary {
                STRONG_WEIGHT
            } else {
                WEAK_WEIGHT
            },
            preserve_seams: options.preserve_seams,
            symmetry: options.symmetry.map(DecimateAxis::index),
            triangulate: options.triangulate_result,
            group,
            group_factor: f64::from(options.vertex_group_factor),
        };
        let mut decimator = Decimator::new(self, settings)?;
        decimator.run();
        decimator.finish(self)
    }

    /// Collapse edges while the mean squared distance a collapse adds stays
    /// below `max_distance` squared. Used by voxel remesh adaptivity.
    /// Returns triangles.
    pub(crate) fn decimated_to_distance(&self, max_distance: f64) -> Result<Mesh> {
        ensure!(
            max_distance.is_finite() && max_distance >= 0.0,
            "Decimation distance must be finite and not negative"
        );
        self.validate()?;
        let settings = Settings {
            ratio: 0.0,
            max_error: Some(max_distance * max_distance),
            boundary_weight: STRONG_WEIGHT,
            preserve_seams: false,
            symmetry: None,
            triangulate: true,
            group: None,
            group_factor: 0.0,
        };
        let mut decimator = Decimator::new(self, settings)?;
        decimator.run();
        decimator.finish(self)
    }
}

struct Settings {
    ratio: f64,
    /// Stop once the cheapest collapse's area-normalized error exceeds this.
    max_error: Option<f64>,
    boundary_weight: f64,
    preserve_seams: bool,
    symmetry: Option<usize>,
    triangulate: bool,
    group: Option<Vec<f32>>,
    group_factor: f64,
}

/// A symmetric 4 x 4 plane quadric plus the face area it accumulated.
#[derive(Clone, Copy, Default)]
struct Quadric {
    /// Upper triangle: xx xy xz xw yy yz yw zz zw ww.
    m: [f64; 10],
    area: f64,
}

impl Quadric {
    fn plane(normal: DVec3, d: f64, weight: f64) -> Self {
        let [a, b, c] = normal.to_array();
        Self {
            m: [
                a * a,
                a * b,
                a * c,
                a * d,
                b * b,
                b * c,
                b * d,
                c * c,
                c * d,
                d * d,
            ]
            .map(|x| x * weight),
            area: 0.0,
        }
    }

    fn add(&mut self, other: &Self) {
        for (a, b) in self.m.iter_mut().zip(&other.m) {
            *a += b;
        }
        self.area += other.area;
    }

    fn sum(a: &Self, b: &Self) -> Self {
        let mut out = *a;
        out.add(b);
        out
    }

    fn matrix(&self) -> DMat3 {
        let m = &self.m;
        DMat3::from_cols(
            DVec3::new(m[0], m[1], m[2]),
            DVec3::new(m[1], m[4], m[5]),
            DVec3::new(m[2], m[5], m[7]),
        )
    }

    fn linear(&self) -> DVec3 {
        DVec3::new(self.m[3], self.m[6], self.m[8])
    }

    fn error(&self, p: DVec3) -> f64 {
        let m = &self.m;
        let (x, y, z) = (p.x, p.y, p.z);
        let value = m[0] * x * x
            + 2.0 * m[1] * x * y
            + 2.0 * m[2] * x * z
            + 2.0 * m[3] * x
            + m[4] * y * y
            + 2.0 * m[5] * y * z
            + 2.0 * m[6] * y
            + m[7] * z * z
            + 2.0 * m[8] * z
            + m[9];
        value.max(0.0)
    }

    /// The point minimizing the quadric, when the system is well conditioned.
    fn optimum(&self) -> Option<DVec3> {
        let a = self.matrix();
        let scale = self.m[0] + self.m[4] + self.m[7];
        let det = a.determinant();
        if !(scale > 0.0 && det.abs() > 1.0e-9 * scale * scale * scale) {
            return None;
        }
        let p = a.inverse() * -self.linear();
        p.is_finite().then_some(p)
    }
}

/// A pending collapse of `gone` into `keep` at `position`.
struct Candidate {
    cost: f64,
    keep: u32,
    gone: u32,
    stamp_keep: u32,
    stamp_gone: u32,
    position: DVec3,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Candidate {}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate {
    /// Reversed so the standard max-heap pops the cheapest collapse first.
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| (other.keep, other.gone).cmp(&(self.keep, self.gone)))
    }
}

#[inline]
fn pack(a: u32, b: u32) -> u64 {
    let [low, high] = edge_key(a, b);
    (u64::from(low) << 32) | u64::from(high)
}

struct Decimator {
    positions: Vec<DVec3>,
    quadrics: Vec<Quadric>,
    vertex_tris: Vec<Vec<u32>>,
    alive: Vec<bool>,
    stamp: Vec<u32>,
    locked: Vec<bool>,
    /// On a border or (with preserved seams) a seam.
    feature: Vec<bool>,
    /// Has an edge whose collapse was rejected; re-evaluated when a
    /// neighbouring collapse changes the surroundings.
    retry: Vec<bool>,
    triangles: Vec<[u32; 3]>,
    tri_alive: Vec<bool>,
    tri_face: Vec<u32>,
    /// `uvs[map][triangle][corner]`.
    uvs: Vec<Vec<[Vec2; 3]>>,
    weights: Vec<Vec<f32>>,
    group: Option<Vec<f32>>,
    group_factor: f64,
    seams: FxHashSet<u64>,
    sharp: FxHashSet<u64>,
    /// Preserved seam edges (treated like borders).
    features: FxHashSet<u64>,
    /// Triangulation diagonals of the input polygons, for rejoining quads.
    diagonals: FxHashSet<u64>,
    /// Mirror vertex of each vertex (itself on the plane); empty without
    /// symmetry.
    mirror: Vec<u32>,
    axis: usize,
    live: usize,
    target: usize,
    max_error: Option<f64>,
    triangulate: bool,
    heap: BinaryHeap<Candidate>,
    scratch_shared: Vec<u32>,
    scratch_a: Vec<u32>,
    scratch_b: Vec<u32>,
}

#[derive(Clone, Copy, Default)]
struct EdgeUse {
    count: u32,
    /// Sum of +1 for each use running low to high, -1 otherwise.
    direction: i32,
    first: u32,
    second: u32,
}

impl Decimator {
    fn new(mesh: &Mesh, settings: Settings) -> Result<Self> {
        let source = mesh.triangles_with_faces();
        ensure!(!source.is_empty(), "Mesh has no triangles to decimate");
        ensure!(
            source.len() <= TRIANGLE_LIMIT,
            "Decimate supports at most {TRIANGLE_LIMIT} triangles"
        );
        let vertex_count = mesh.positions.len();
        let positions: Vec<DVec3> = mesh.positions.iter().map(|p| p.as_dvec3()).collect();
        let mut triangles = Vec::with_capacity(source.len());
        let mut tri_face = Vec::with_capacity(source.len());
        let mut corner_of = Vec::with_capacity(source.len());
        for &(triangle, face) in &source {
            let polygon = &mesh.faces[face];
            let corner_index = triangle
                .map(|vertex| polygon.iter().position(|&v| v == vertex).unwrap_or(0) as u32);
            triangles.push(triangle);
            tri_face.push(face as u32);
            corner_of.push(corner_index);
        }
        let uvs: Vec<Vec<[Vec2; 3]>> = mesh
            .attributes
            .uv_maps
            .iter()
            .map(|map| {
                source
                    .iter()
                    .zip(&corner_of)
                    .map(|(&(_, face), corners)| {
                        corners.map(|c| {
                            map.uvs
                                .get(face)
                                .and_then(|uvs| uvs.get(c as usize))
                                .copied()
                                .unwrap_or(Vec2::ZERO)
                        })
                    })
                    .collect()
            })
            .collect();

        let mut vertex_tris: Vec<Vec<u32>> = vec![Vec::new(); vertex_count];
        for (t, triangle) in triangles.iter().enumerate() {
            for &v in triangle {
                vertex_tris[v as usize].push(t as u32);
            }
        }

        // Edge uses, for borders, non-manifold and inconsistent edges.
        let mut edges: FxHashMap<u64, EdgeUse> = FxHashMap::default();
        edges.reserve(triangles.len() * 3 / 2 + 1);
        for (t, triangle) in triangles.iter().enumerate() {
            for k in 0..3 {
                let (a, b) = (triangle[k], triangle[(k + 1) % 3]);
                let entry = edges.entry(pack(a, b)).or_default();
                if entry.count == 0 {
                    entry.first = t as u32;
                } else if entry.count == 1 {
                    entry.second = t as u32;
                }
                entry.count += 1;
                entry.direction += if a < b { 1 } else { -1 };
            }
        }
        let mut locked = vec![false; vertex_count];
        let mut feature = vec![false; vertex_count];
        for (&key, edge) in &edges {
            let (a, b) = ((key >> 32) as usize, (key & 0xffff_ffff) as usize);
            if edge.count > 2 || (edge.count == 2 && edge.direction != 0) {
                locked[a] = true;
                locked[b] = true;
            } else if edge.count == 1 {
                feature[a] = true;
                feature[b] = true;
            }
        }
        // Non-manifold fans: a vertex whose triangles form several fans.
        let mut fan_parent: Vec<usize> = Vec::new();
        let mut fan_first: FxHashMap<u32, usize> = FxHashMap::default();
        for (v, tris) in vertex_tris.iter().enumerate() {
            if tris.len() < 2 || locked[v] {
                continue;
            }
            fan_parent.clear();
            fan_parent.extend(0..tris.len());
            fan_first.clear();
            for (i, &t) in tris.iter().enumerate() {
                for &w in &triangles[t as usize] {
                    if w as usize == v {
                        continue;
                    }
                    match fan_first.get(&w) {
                        Some(&j) => {
                            let (ri, rj) = (find(&mut fan_parent, i), find(&mut fan_parent, j));
                            fan_parent[ri] = rj;
                        }
                        None => {
                            fan_first.insert(w, i);
                        }
                    }
                }
            }
            let root = find(&mut fan_parent, 0);
            if (1..tris.len()).any(|i| find(&mut fan_parent, i) != root) {
                locked[v] = true;
            }
        }

        // Quadrics: area-weighted face planes plus border constraint planes.
        let mut quadrics = vec![Quadric::default(); vertex_count];
        let mut tri_normals = Vec::with_capacity(triangles.len());
        for triangle in &triangles {
            let [a, b, c] = triangle.map(|v| positions[v as usize]);
            let cross = (b - a).cross(c - a);
            let length = cross.length();
            let normal = if length > 0.0 {
                cross / length
            } else {
                DVec3::ZERO
            };
            tri_normals.push(normal);
            let area = 0.5 * length;
            let mut quadric = Quadric::plane(normal, -normal.dot(a), area);
            quadric.area = area;
            for &v in triangle {
                quadrics[v as usize].add(&quadric);
            }
        }
        let constrain = |quadrics: &mut [Quadric], a: u32, b: u32, t: u32, weight: f64| {
            let (pa, pb) = (positions[a as usize], positions[b as usize]);
            let edge = pb - pa;
            let normal = edge.cross(tri_normals[t as usize]).normalize_or_zero();
            if normal == DVec3::ZERO {
                return;
            }
            let quadric = Quadric::plane(normal, -normal.dot(pa), weight * edge.length_squared());
            quadrics[a as usize].add(&quadric);
            quadrics[b as usize].add(&quadric);
        };
        let mut features = FxHashSet::default();
        if settings.preserve_seams {
            let seam_keys: FxHashSet<u64> = mesh
                .attributes
                .seams
                .iter()
                .map(|&[a, b]| pack(a, b))
                .collect();
            for (&key, edge) in &edges {
                if edge.count != 2 || edge.direction != 0 {
                    continue;
                }
                let (a, b) = ((key >> 32) as u32, (key & 0xffff_ffff) as u32);
                let discontinuous = seam_keys.contains(&key)
                    || uvs.iter().any(|map| {
                        [a, b].iter().any(|&v| {
                            let first = corner_uv(&triangles, map, edge.first, v);
                            let second = corner_uv(&triangles, map, edge.second, v);
                            (first - second).abs().max_element() > UV_MATCH
                        })
                    });
                if discontinuous {
                    features.insert(key);
                    feature[a as usize] = true;
                    feature[b as usize] = true;
                }
            }
        }
        for (&key, edge) in &edges {
            let (a, b) = ((key >> 32) as u32, (key & 0xffff_ffff) as u32);
            if edge.count == 1 {
                constrain(&mut quadrics, a, b, edge.first, settings.boundary_weight);
            } else if features.contains(&key) {
                constrain(&mut quadrics, a, b, edge.first, STRONG_WEIGHT);
                constrain(&mut quadrics, a, b, edge.second, STRONG_WEIGHT);
            }
        }

        let mut diagonals = FxHashSet::default();
        if !settings.triangulate {
            for (t, triangle) in triangles.iter().enumerate() {
                let size = mesh.faces[tri_face[t] as usize].len() as u32;
                if size == 3 {
                    continue;
                }
                let corners = corner_of[t];
                for k in 0..3 {
                    let (ca, cb) = (corners[k], corners[(k + 1) % 3]);
                    if (ca + 1) % size != cb && (cb + 1) % size != ca {
                        diagonals.insert(pack(triangle[k], triangle[(k + 1) % 3]));
                    }
                }
            }
        }

        let mut mirror = Vec::new();
        let axis = settings.symmetry.unwrap_or(0);
        if settings.symmetry.is_some() {
            mirror = mirror_map(&positions, axis);
            let mut normal = DVec3::ZERO;
            normal[axis] = 1.0;
            for (v, &m) in mirror.iter().enumerate() {
                if m == v as u32 {
                    let area = quadrics[v].area.max(f64::MIN_POSITIVE);
                    quadrics[v].add(&Quadric::plane(normal, 0.0, STRONG_WEIGHT * area));
                }
            }
        }

        let target = match settings.max_error {
            Some(_) => 0,
            None => (settings.ratio * triangles.len() as f64).round() as usize,
        };
        let live = triangles.len();
        let mut decimator = Self {
            positions,
            quadrics,
            vertex_tris,
            alive: vec![true; vertex_count],
            stamp: vec![0; vertex_count],
            locked,
            feature,
            retry: vec![false; vertex_count],
            tri_alive: vec![true; triangles.len()],
            triangles,
            tri_face,
            uvs,
            weights: mesh
                .attributes
                .weights
                .iter()
                .map(|layer| layer.weights.clone())
                .collect(),
            group: settings.group,
            group_factor: settings.group_factor,
            seams: mesh
                .attributes
                .seams
                .iter()
                .map(|&[a, b]| pack(a, b))
                .collect(),
            sharp: mesh
                .attributes
                .sharp_edges
                .iter()
                .map(|&[a, b]| pack(a, b))
                .collect(),
            features,
            diagonals,
            mirror,
            axis,
            live,
            target,
            max_error: settings.max_error,
            triangulate: settings.triangulate,
            heap: BinaryHeap::with_capacity(edges.len() * 2),
            scratch_shared: Vec::new(),
            scratch_a: Vec::new(),
            scratch_b: Vec::new(),
        };
        let mut keys: Vec<u64> = edges.keys().copied().collect();
        keys.sort_unstable();
        for key in keys {
            let (a, b) = ((key >> 32) as u32, (key & 0xffff_ffff) as u32);
            if let Some(candidate) = decimator.evaluate(a, b) {
                decimator.heap.push(candidate);
            }
        }
        Ok(decimator)
    }

    fn on_plane(&self, v: u32) -> bool {
        self.mirror.get(v as usize) == Some(&v)
    }

    /// The cheapest way to collapse edge `a`-`b`, if it may collapse at all.
    fn evaluate(&self, a: u32, b: u32) -> Option<Candidate> {
        let (ia, ib) = (a as usize, b as usize);
        if !self.alive[ia] || !self.alive[ib] || (self.locked[ia] && self.locked[ib]) {
            return None;
        }
        let symmetric = !self.mirror.is_empty();
        let (keep, gone) = if self.locked[ib] {
            (b, a)
        } else if self.locked[ia] {
            (a, b)
        } else if symmetric && self.on_plane(b) && !self.on_plane(a) {
            (b, a)
        } else {
            (a, b)
        };
        let crossing = symmetric && self.mirror[keep as usize] == gone;
        if symmetric && self.on_plane(gone) && !self.on_plane(keep) && !crossing {
            return None;
        }
        let (pk, pg) = (self.positions[keep as usize], self.positions[gone as usize]);
        let quadric = Quadric::sum(&self.quadrics[keep as usize], &self.quadrics[gone as usize]);
        let mut position = if self.locked[keep as usize] {
            pk
        } else {
            place(&quadric, pk, pg)
        };
        if symmetric && (crossing || self.on_plane(keep)) {
            position[self.axis] = 0.0;
        }
        let length2 = pk.distance_squared(pg);
        let error = quadric.error(position);
        let area = quadric.area.max(f64::MIN_POSITIVE);
        let mut cost = if self.max_error.is_some() {
            error / area
        } else {
            error + 1.0e-6 * length2 * area
        };
        if let Some(group) = &self.group {
            let weight = 2.0 - f64::from(group[ia] + group[ib]);
            if weight > 0.0 {
                let factor = weight * self.group_factor;
                cost = cost * (1.0 + factor) + factor * length2 * area;
            }
        }
        cost.is_finite().then_some(Candidate {
            cost,
            keep,
            gone,
            stamp_keep: self.stamp[keep as usize],
            stamp_gone: self.stamp[gone as usize],
            position,
        })
    }

    fn run(&mut self) {
        let budget = self.heap.len().saturating_mul(64).saturating_add(1024);
        let mut pops = 0usize;
        while self.live > self.target {
            let Some(candidate) = self.heap.pop() else {
                break;
            };
            pops += 1;
            if pops > budget {
                break;
            }
            let (keep, gone) = (candidate.keep, candidate.gone);
            if !self.alive[keep as usize]
                || !self.alive[gone as usize]
                || self.stamp[keep as usize] != candidate.stamp_keep
                || self.stamp[gone as usize] != candidate.stamp_gone
            {
                continue;
            }
            if let Some(limit) = self.max_error
                && candidate.cost > limit
            {
                break;
            }
            let position = candidate.position;
            if !self.try_collapse(keep, gone, position) {
                self.retry[keep as usize] = true;
                self.retry[gone as usize] = true;
            }
        }
    }

    /// Collapse `gone` into `keep` (and its mirror image) when allowed.
    fn try_collapse(&mut self, keep: u32, gone: u32, position: DVec3) -> bool {
        if self.mirror.is_empty() {
            if !self.check(keep, gone, position) {
                return false;
            }
            self.collapse(keep, gone, position);
            return true;
        }
        let (mk, mg) = (self.mirror[keep as usize], self.mirror[gone as usize]);
        let single = mk == NO_MIRROR
            || mg == NO_MIRROR
            || (mk == keep && mg == gone)
            || (mk == gone && mg == keep);
        if single {
            if !self.check(keep, gone, position) {
                return false;
            }
            let crossing = mk == gone;
            self.collapse(keep, gone, position);
            if crossing {
                self.mirror[keep as usize] = keep;
            }
            return true;
        }
        if mk == keep || mk == gone || mg == keep || mg == gone || self.locked[mg as usize] {
            return false;
        }
        let mut mirrored = position;
        mirrored[self.axis] = -mirrored[self.axis];
        if !self.check(keep, gone, position) || !self.check(mk, mg, mirrored) {
            return false;
        }
        // Both collapses must not touch the same triangles.
        let mut first = std::mem::take(&mut self.scratch_a);
        let mut second = std::mem::take(&mut self.scratch_b);
        self.region(keep, gone, &mut first);
        self.region(mk, mg, &mut second);
        let disjoint = sorted_disjoint(&first, &second);
        self.scratch_a = first;
        self.scratch_b = second;
        if !disjoint {
            return false;
        }
        self.collapse(keep, gone, position);
        self.collapse(mk, mg, mirrored);
        true
    }

    /// Sorted vertices of every triangle around `a` and `b`.
    fn region(&self, a: u32, b: u32, out: &mut Vec<u32>) {
        out.clear();
        for v in [a, b] {
            for &t in &self.vertex_tris[v as usize] {
                out.extend_from_slice(&self.triangles[t as usize]);
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// Sorted, deduplicated neighbours of `v`, excluding `skip`.
    fn ring(&self, v: u32, skip: u32, out: &mut Vec<u32>) {
        out.clear();
        for &t in &self.vertex_tris[v as usize] {
            for &w in &self.triangles[t as usize] {
                if w != v && w != skip {
                    out.push(w);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// Whether collapsing `gone` into `keep` at `p` keeps the mesh valid.
    fn check(&mut self, keep: u32, gone: u32, p: DVec3) -> bool {
        let mut shared = std::mem::take(&mut self.scratch_shared);
        let mut ring_keep = std::mem::take(&mut self.scratch_a);
        let mut ring_gone = std::mem::take(&mut self.scratch_b);
        shared.clear();
        shared.extend(
            self.vertex_tris[keep as usize]
                .iter()
                .copied()
                .filter(|&t| self.triangles[t as usize].contains(&gone)),
        );
        let ok = self.check_with(keep, gone, p, &shared, &mut ring_keep, &mut ring_gone);
        self.scratch_shared = shared;
        self.scratch_a = ring_keep;
        self.scratch_b = ring_gone;
        ok
    }

    fn check_with(
        &self,
        keep: u32,
        gone: u32,
        p: DVec3,
        shared: &[u32],
        ring_keep: &mut Vec<u32>,
        ring_gone: &mut Vec<u32>,
    ) -> bool {
        if shared.is_empty() || shared.len() > 2 || !p.is_finite() {
            return false;
        }
        let border = shared.len() == 1;
        if !border
            && self.feature[keep as usize]
            && self.feature[gone as usize]
            && !self.features.contains(&pack(keep, gone))
        {
            return false;
        }
        let mut opposite = [u32::MAX; 2];
        for (slot, &t) in opposite.iter_mut().zip(shared) {
            *slot = self.triangles[t as usize]
                .into_iter()
                .find(|&w| w != keep && w != gone)
                .unwrap_or(u32::MAX);
        }
        // Link condition: the only common neighbours are the opposite vertices.
        self.ring(keep, gone, ring_keep);
        self.ring(gone, keep, ring_gone);
        let mut common = 0;
        let (mut i, mut j) = (0, 0);
        while i < ring_keep.len() && j < ring_gone.len() {
            match ring_keep[i].cmp(&ring_gone[j]) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    if !opposite.contains(&ring_keep[i]) {
                        return false;
                    }
                    common += 1;
                    i += 1;
                    j += 1;
                }
            }
        }
        if common != shared.len() {
            return false;
        }
        // No duplicate triangle: keep-a-b and gone-a-b must not both exist.
        if !border {
            let [a, b] = opposite;
            let has = |v: u32| {
                self.vertex_tris[v as usize].iter().any(|&t| {
                    let tri = &self.triangles[t as usize];
                    tri.contains(&a) && tri.contains(&b)
                })
            };
            if has(keep) && has(gone) {
                return false;
            }
        }
        let tris_keep = &self.vertex_tris[keep as usize];
        let tris_gone = &self.vertex_tris[gone as usize];
        if tris_keep.len() + tris_gone.len() <= 2 * shared.len() {
            return false;
        }
        for &a in opposite.iter().take(shared.len()) {
            if self.vertex_tris[a as usize].len() <= 1 {
                return false;
            }
        }
        // Geometry: no flipped or degenerate surviving triangle.
        for &t in tris_keep.iter().chain(tris_gone) {
            if shared.contains(&t) {
                continue;
            }
            let triangle = self.triangles[t as usize];
            let old = triangle.map(|v| self.positions[v as usize]);
            let new = triangle.map(|v| {
                if v == keep || v == gone {
                    p
                } else {
                    self.positions[v as usize]
                }
            });
            let before = (old[1] - old[0]).cross(old[2] - old[0]);
            let after = (new[1] - new[0]).cross(new[2] - new[0]);
            let area2 = after.length_squared();
            if area2 <= MIN_AREA2 {
                return false;
            }
            let longest = (new[1] - new[0])
                .length_squared()
                .max((new[2] - new[1]).length_squared())
                .max((new[0] - new[2]).length_squared());
            if area2.sqrt() <= MIN_SHAPE * longest {
                return false;
            }
            if after.dot(before) <= MIN_NORMAL_COS * area2.sqrt() * before.length() {
                return false;
            }
        }
        true
    }

    /// Collapse `gone` into `keep` at `p`. The caller checked validity.
    fn collapse(&mut self, keep: u32, gone: u32, p: DVec3) {
        let (ik, ig) = (keep as usize, gone as usize);
        let mut shared = std::mem::take(&mut self.scratch_shared);
        shared.clear();
        shared.extend(
            self.vertex_tris[ik]
                .iter()
                .copied()
                .filter(|&t| self.triangles[t as usize].contains(&gone)),
        );
        if !self.uvs.is_empty() {
            self.update_uvs(keep, gone, p, &shared);
        }
        let (pk, pg) = (self.positions[ik], self.positions[ig]);
        let edge = pg - pk;
        let t = if edge.length_squared() > 0.0 {
            ((p - pk).dot(edge) / edge.length_squared()).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        for layer in &mut self.weights {
            layer[ik] = layer[ik] * (1.0 - t) + layer[ig] * t;
        }
        if let Some(group) = &mut self.group {
            group[ik] = group[ik] * (1.0 - t) + group[ig] * t;
        }

        // Edge flags follow their edges: gone-w becomes keep-w.
        let mut ring = std::mem::take(&mut self.scratch_a);
        self.ring(gone, keep, &mut ring);
        let mut keep_ring = std::mem::take(&mut self.scratch_b);
        self.ring(keep, gone, &mut keep_ring);
        let collapsed = pack(keep, gone);
        for set in [&mut self.seams, &mut self.sharp, &mut self.features] {
            if set.is_empty() {
                continue;
            }
            set.remove(&collapsed);
            for &w in &ring {
                if set.remove(&pack(gone, w)) {
                    set.insert(pack(keep, w));
                }
            }
        }
        if !self.diagonals.is_empty() {
            self.diagonals.remove(&collapsed);
            for &w in &ring {
                let was = self.diagonals.remove(&pack(gone, w));
                let existing = keep_ring.binary_search(&w).is_ok();
                if existing {
                    if !was {
                        self.diagonals.remove(&pack(keep, w));
                    }
                } else if was {
                    self.diagonals.insert(pack(keep, w));
                }
            }
        }

        for &t in &shared {
            self.tri_alive[t as usize] = false;
            self.live -= 1;
            for &w in &self.triangles[t as usize] {
                if w != keep && w != gone {
                    self.vertex_tris[w as usize].retain(|&x| x != t);
                }
            }
        }
        let gone_tris = std::mem::take(&mut self.vertex_tris[ig]);
        self.vertex_tris[ik].retain(|t| !shared.contains(t));
        for &t in &gone_tris {
            if shared.contains(&t) {
                continue;
            }
            for v in &mut self.triangles[t as usize] {
                if *v == gone {
                    *v = keep;
                }
            }
            self.vertex_tris[ik].push(t);
        }
        self.positions[ik] = p;
        let gone_quadric = self.quadrics[ig];
        self.quadrics[ik].add(&gone_quadric);
        self.alive[ig] = false;
        self.stamp[ik] = self.stamp[ik].wrapping_add(1);
        self.stamp[ig] = self.stamp[ig].wrapping_add(1);
        self.feature[ik] |= self.feature[ig];
        if let Some(m) = self.mirror.get_mut(ig) {
            *m = NO_MIRROR;
        }

        // New candidates around the merged vertex; retry rejected neighbours.
        self.ring(keep, u32::MAX, &mut ring);
        for &w in &ring {
            if let Some(candidate) = self.evaluate(keep, w) {
                self.heap.push(candidate);
            }
        }
        for &w in &ring {
            if self.retry[w as usize] {
                self.retry[w as usize] = false;
                self.ring(w, u32::MAX, &mut keep_ring);
                for &x in &keep_ring {
                    if x != keep
                        && let Some(candidate) = self.evaluate(w, x)
                    {
                        self.heap.push(candidate);
                    }
                }
            }
        }
        self.scratch_a = ring;
        self.scratch_b = keep_ring;
        self.scratch_shared = shared;
    }

    /// Give each wedge of corners at `keep` and `gone` one UV at `p`.
    fn update_uvs(&mut self, keep: u32, gone: u32, p: DVec3, shared: &[u32]) {
        let mut corners: Vec<(u32, usize)> = Vec::new();
        for v in [keep, gone] {
            for &t in &self.vertex_tris[v as usize] {
                if let Some(k) = self.triangles[t as usize].iter().position(|&w| w == v) {
                    corners.push((t, k));
                }
            }
        }
        let count = corners.len();
        let mut parent: Vec<usize> = (0..count).collect();
        for i in 0..count {
            for j in i + 1..count {
                let (ti, ki) = corners[i];
                let (tj, kj) = corners[j];
                if self.triangles[ti as usize][ki] != self.triangles[tj as usize][kj] {
                    continue;
                }
                let same = self.uvs.iter().all(|map| {
                    (map[ti as usize][ki] - map[tj as usize][kj])
                        .abs()
                        .max_element()
                        <= UV_MATCH
                });
                if same {
                    let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                    parent[ri] = rj;
                }
            }
        }
        for &t in shared {
            let mut pair = corners
                .iter()
                .enumerate()
                .filter(|(_, (ct, _))| *ct == t)
                .map(|(i, _)| i);
            if let (Some(i), Some(j)) = (pair.next(), pair.next()) {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                parent[ri] = rj;
            }
        }
        let roots: Vec<usize> = (0..count).map(|i| find(&mut parent, i)).collect();
        let mut done = vec![false; count];
        for start in 0..count {
            let root = roots[start];
            if done[root] {
                continue;
            }
            done[root] = true;
            // The wedge triangle containing p best.
            let mut best: Option<(f64, u32, [f64; 3])> = None;
            for (i, &(t, _)) in corners.iter().enumerate() {
                if roots[i] != root {
                    continue;
                }
                let triangle = self.triangles[t as usize].map(|v| self.positions[v as usize]);
                if let Some(weights) = barycentric(triangle, p) {
                    let score = weights[0].min(weights[1]).min(weights[2]);
                    if best.is_none_or(|(s, _, _)| score > s) {
                        best = Some((score, t, weights));
                    }
                }
            }
            let Some((score, reference, mut weights)) = best else {
                continue;
            };
            if score < -0.25 {
                for w in &mut weights {
                    *w = w.max(0.0);
                }
                let total: f64 = weights.iter().sum();
                if total <= 0.0 {
                    continue;
                }
                for w in &mut weights {
                    *w /= total;
                }
            }
            for map in &mut self.uvs {
                let source = map[reference as usize];
                let uv = source[0] * weights[0] as f32
                    + source[1] * weights[1] as f32
                    + source[2] * weights[2] as f32;
                if !uv.is_finite() {
                    continue;
                }
                for (i, &(t, k)) in corners.iter().enumerate() {
                    if roots[i] == root && !shared.contains(&t) {
                        map[t as usize][k] = uv;
                    }
                }
            }
        }
    }

    /// Build the output mesh.
    fn finish(self, source: &Mesh) -> Result<Mesh> {
        let mut remap = vec![u32::MAX; self.positions.len()];
        let mut positions = Vec::new();
        for (t, triangle) in self.triangles.iter().enumerate() {
            if !self.tri_alive[t] {
                continue;
            }
            for &v in triangle {
                if remap[v as usize] == u32::MAX {
                    remap[v as usize] = positions.len() as u32;
                    positions.push(self.positions[v as usize].as_vec3());
                }
            }
        }
        ensure!(
            !positions.is_empty(),
            "Decimation removed every face of the mesh"
        );
        ensure!(
            positions.len() <= ELEMENT_LIMIT,
            "Decimated mesh exceeds the two million vertex limit"
        );
        let map_count = self.uvs.len();
        let mut faces: Vec<Vec<u32>> = Vec::new();
        let mut face_uvs: Vec<Vec<Vec<Vec2>>> = vec![Vec::new(); map_count];
        let mut merged = vec![false; self.triangles.len()];
        // The source polygon of each output face, for material indices.
        let mut face_source: Vec<u32> = Vec::new();
        if !self.triangulate {
            let mut keys: Vec<u64> = self.diagonals.iter().copied().collect();
            keys.sort_unstable();
            for key in keys {
                let (a, b) = ((key >> 32) as u32, (key & 0xffff_ffff) as u32);
                if !self.alive[a as usize] || !self.alive[b as usize] {
                    continue;
                }
                let pair: Vec<u32> = self.vertex_tris[a as usize]
                    .iter()
                    .copied()
                    .filter(|&t| self.triangles[t as usize].contains(&b))
                    .collect();
                let [t1, t2] = pair[..] else {
                    continue;
                };
                if merged[t1 as usize]
                    || merged[t2 as usize]
                    || self.tri_face[t1 as usize] != self.tri_face[t2 as usize]
                {
                    continue;
                }
                if let Some((quad, corners)) = self.joined_quad(t1, t2, a, b) {
                    merged[t1 as usize] = true;
                    merged[t2 as usize] = true;
                    faces.push(quad.iter().map(|&v| remap[v as usize]).collect());
                    face_source.push(self.tri_face[t1 as usize]);
                    for (out, map) in face_uvs.iter_mut().zip(&self.uvs) {
                        out.push(corners.iter().map(|&(t, k)| map[t as usize][k]).collect());
                    }
                }
            }
        }
        for (t, triangle) in self.triangles.iter().enumerate() {
            if !self.tri_alive[t] || merged[t] {
                continue;
            }
            faces.push(triangle.iter().map(|&v| remap[v as usize]).collect());
            face_source.push(self.tri_face[t]);
            for (out, map) in face_uvs.iter_mut().zip(&self.uvs) {
                out.push(map[t].to_vec());
            }
        }
        ensure!(
            faces.len() <= ELEMENT_LIMIT,
            "Decimated mesh exceeds the two million face limit"
        );
        let mut mesh = Mesh::new(positions, faces);
        mesh.attributes.uv_maps = source
            .attributes
            .uv_maps
            .iter()
            .zip(face_uvs)
            .map(|(map, uvs)| UvMap {
                name: map.name.clone(),
                uvs,
            })
            .collect();
        mesh.attributes.active_uv_map = source.attributes.active_uv_map;
        if source.has_material_indices() {
            mesh.attributes.material_indices = face_source
                .iter()
                .map(|&face| source.face_material(face as usize))
                .collect();
            mesh.compact_material_indices();
        }
        let vertex_count = mesh.positions.len();
        mesh.attributes.weights = source
            .attributes
            .weights
            .iter()
            .zip(&self.weights)
            .map(|(layer, values)| {
                let mut weights = vec![0.0; vertex_count];
                for (v, &r) in remap.iter().enumerate() {
                    if r != u32::MAX {
                        weights[r as usize] = values[v];
                    }
                }
                WeightLayer {
                    name: layer.name.clone(),
                    weights,
                }
            })
            .collect();
        for (set, out) in [
            (&self.seams, &mut mesh.attributes.seams),
            (&self.sharp, &mut mesh.attributes.sharp_edges),
        ] {
            for &key in set {
                let (a, b) = (
                    remap[(key >> 32) as usize],
                    remap[(key & 0xffff_ffff) as usize],
                );
                if a != u32::MAX && b != u32::MAX && a != b {
                    out.insert(edge_key(a, b));
                }
            }
        }
        mesh.prune_edge_flags();
        if let Err(error) = mesh.validate() {
            bail!("Decimation produced invalid geometry: {error}");
        }
        Ok(mesh)
    }

    /// Join two triangles sharing the diagonal `a`-`b` into a convex, nearly
    /// flat quad with matching UVs. Returns the quad and its corner sources.
    #[allow(clippy::type_complexity)]
    fn joined_quad(
        &self,
        t1: u32,
        t2: u32,
        a: u32,
        b: u32,
    ) -> Option<([u32; 4], [(u32, usize); 4])> {
        // Orient so t1 runs a -> b.
        let first = self.triangles[t1 as usize];
        let k = first.iter().position(|&v| v == a)?;
        let (t1, t2) = if first[(k + 1) % 3] == b {
            (t1, t2)
        } else {
            (t2, t1)
        };
        let one = self.triangles[t1 as usize];
        let two = self.triangles[t2 as usize];
        let ka = one.iter().position(|&v| v == a)?;
        let kc = (ka + 2) % 3;
        let kb2 = two.iter().position(|&v| v == b)?;
        if two[(kb2 + 1) % 3] != a {
            return None;
        }
        let kd = (kb2 + 2) % 3;
        let ka2 = (kb2 + 1) % 3;
        let kb = (ka + 1) % 3;
        let quad = [a, two[kd], b, one[kc]];
        // Corner UVs must agree across the diagonal.
        for map in &self.uvs {
            let close = |x: Vec2, y: Vec2| (x - y).abs().max_element() <= UV_MATCH.max(1.0e-5);
            if !close(map[t1 as usize][ka], map[t2 as usize][ka2])
                || !close(map[t1 as usize][kb], map[t2 as usize][kb2])
            {
                return None;
            }
        }
        let p = quad.map(|v| self.positions[v as usize]);
        let n1 = (p[2] - p[0]).cross(p[3] - p[0]);
        let n2 = (p[1] - p[0]).cross(p[2] - p[0]);
        let (l1, l2) = (n1.length(), n2.length());
        if l1 <= 0.0 || l2 <= 0.0 || n1.dot(n2) < 0.94 * l1 * l2 {
            return None;
        }
        // Strictly convex in the quad's plane.
        let normal = n1 + n2;
        let scale = (0..4)
            .map(|i| p[i].distance_squared(p[(i + 1) % 4]))
            .fold(0.0, f64::max);
        for i in 0..4 {
            let (prev, cur, next) = (p[(i + 3) % 4], p[i], p[(i + 1) % 4]);
            let turn = (cur - prev).cross(next - cur).dot(normal) / normal.length();
            if turn <= 1.0e-3 * scale {
                return None;
            }
        }
        Some((quad, [(t1, ka), (t2, kd), (t1, kb), (t1, kc)]))
    }
}

/// The corner UV of vertex `v` in triangle `t`.
fn corner_uv(triangles: &[[u32; 3]], map: &[[Vec2; 3]], t: u32, v: u32) -> Vec2 {
    let triangle = triangles[t as usize];
    let k = triangle.iter().position(|&w| w == v).unwrap_or(0);
    map[t as usize][k]
}

fn find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn sorted_disjoint(a: &[u32], b: &[u32]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => return false,
        }
    }
    true
}

/// The best collapse position for an edge: the quadric optimum when it is
/// well conditioned and near the edge, otherwise the best point on the edge.
fn place(quadric: &Quadric, a: DVec3, b: DVec3) -> DVec3 {
    let mid = (a + b) * 0.5;
    let length = a.distance(b);
    if let Some(p) = quadric.optimum()
        && p.distance(mid) <= length
    {
        return p;
    }
    let mut best = mid;
    let mut best_error = quadric.error(mid);
    let d = b - a;
    let matrix = quadric.matrix();
    let curvature = d.dot(matrix * d);
    let mut candidates = [None, Some(a), Some(b)];
    if curvature > 0.0 {
        let slope = (matrix * a + quadric.linear()).dot(d);
        let t = (-slope / curvature).clamp(0.0, 1.0);
        candidates[0] = Some(a + d * t);
    }
    for p in candidates.into_iter().flatten() {
        let error = quadric.error(p);
        if error < best_error * (1.0 - 1.0e-12) {
            best = p;
            best_error = error;
        }
    }
    best
}

/// Barycentric coordinates of `p` projected onto the triangle's plane.
fn barycentric(triangle: [DVec3; 3], p: DVec3) -> Option<[f64; 3]> {
    let v0 = triangle[1] - triangle[0];
    let v1 = triangle[2] - triangle[0];
    let v2 = p - triangle[0];
    let d00 = v0.dot(v0);
    let d01 = v0.dot(v1);
    let d11 = v1.dot(v1);
    let d20 = v2.dot(v0);
    let d21 = v2.dot(v1);
    let denominator = d00 * d11 - d01 * d01;
    if denominator.partial_cmp(&(1.0e-24 * d00 * d11)) != Some(std::cmp::Ordering::Greater) {
        return None;
    }
    let v = (d11 * d20 - d01 * d21) / denominator;
    let w = (d00 * d21 - d01 * d20) / denominator;
    let weights = [1.0 - v - w, v, w];
    weights.iter().all(|x| x.is_finite()).then_some(weights)
}

/// Mirror vertex of each vertex about the plane normal to `axis`: itself on
/// the plane, [`NO_MIRROR`] without a counterpart.
fn mirror_map(positions: &[DVec3], axis: usize) -> Vec<u32> {
    let (low, high) = positions.iter().fold(
        (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
        |(lo, hi), &p| (lo.min(p), hi.max(p)),
    );
    let epsilon = ((high - low).length() * 1.0e-5).max(1.0e-7);
    let cell = epsilon * 2.0;
    let key = |p: DVec3| {
        let q = (p / cell).floor();
        (q.x as i64, q.y as i64, q.z as i64)
    };
    let mut grid: FxHashMap<(i64, i64, i64), Vec<u32>> = FxHashMap::default();
    for (v, &p) in positions.iter().enumerate() {
        grid.entry(key(p)).or_default().push(v as u32);
    }
    let mut mirror = vec![NO_MIRROR; positions.len()];
    for (v, &p) in positions.iter().enumerate() {
        if p[axis].abs() <= epsilon {
            mirror[v] = v as u32;
            continue;
        }
        let mut target = p;
        target[axis] = -target[axis];
        let (x, y, z) = key(target);
        let mut best: Option<(f64, u32)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(list) = grid.get(&(x + dx, y + dy, z + dz)) else {
                        continue;
                    };
                    for &w in list {
                        let d = positions[w as usize].distance(target);
                        if w as usize != v
                            && d <= epsilon
                            && best.is_none_or(|(bd, bw)| d < bd || (d == bd && w < bw))
                        {
                            best = Some((d, w));
                        }
                    }
                }
            }
        }
        if let Some((_, w)) = best {
            mirror[v] = w;
        }
    }
    let found = mirror.clone();
    for (v, slot) in mirror.iter_mut().enumerate() {
        let m = found[v];
        if m != NO_MIRROR && m as usize != v && found[m as usize] != v as u32 {
            *slot = NO_MIRROR;
        }
    }
    mirror
}
