//! Attribute-preserving mesh construction.
//!
//! Topology tools build their output with a [`MeshBuilder`] that remembers
//! where each new element came from:
//!
//! - every new **vertex** records a weighted mix of source vertices
//!   (a copy is one source vertex with weight 1, an edge split is two);
//! - every new **face** records the source face it lies in (its *origin*),
//!   and each of its corners a weighted mix of source face corners. By default
//!   the corner mix is derived from the vertex mix restricted to the origin
//!   face, which is exact for anything that lies inside the origin polygon
//!   (splits, insets, subdivision, extrusion walls).
//!
//! [`MeshBuilder::finish`] then interpolates every UV map from the corner
//! mixes and every weight layer from the vertex mixes, carries face groups
//! and face material indices from origins (a face without an origin takes
//! the material of a neighbour that has one), and keeps a seam or sharp
//! flag on each new edge that lies
//! along a flagged source edge. Sources without attributes skip all of this
//! bookkeeping, so the builder costs nothing extra on plain meshes.
use crate::{Mesh, attributes::edge_key};
use anyhow::Result;
use glam::{Vec2, Vec3};
use std::collections::BTreeSet;

const NO_ORIGIN: u32 = u32::MAX;
const WEIGHT_EPSILON: f32 = 1.0e-6;

/// A weighted source corner: `(source face, corner index in that face, weight)`.
pub type CornerSource = (usize, usize, f32);

/// Builds a mesh from a source mesh while tracking attribute provenance.
pub struct MeshBuilder<'a> {
    source: &'a Mesh,
    track: bool,
    source_corner_offsets: Vec<u32>,
    /// Lazily built: first source corner of each source vertex.
    vertex_first_corner: Option<Vec<u32>>,
    positions: Vec<Vec3>,
    faces: Vec<Vec<u32>>,
    face_origin: Vec<u32>,
    /// Per output face: range into `corner_ranges`.
    face_corners: Vec<[u32; 2]>,
    /// Per output corner: range into `arena` of `(source corner, weight)`.
    corner_ranges: Vec<[u32; 2]>,
    /// Per output vertex: range into `arena` of `(source vertex, weight)`.
    vertex_ranges: Vec<[u32; 2]>,
    arena: Vec<(u32, f32)>,
    explicit_edges: Vec<([u32; 2], [u32; 2])>,
}

impl<'a> MeshBuilder<'a> {
    /// An empty output that draws attributes from `source`.
    pub fn new(source: &'a Mesh) -> Self {
        let track = source.attributes.needs_transfer();
        let source_corner_offsets = if track {
            corner_offsets(source)
        } else {
            Vec::new()
        };
        Self {
            source,
            track,
            source_corner_offsets,
            vertex_first_corner: None,
            positions: Vec::new(),
            faces: Vec::new(),
            face_origin: Vec::new(),
            face_corners: Vec::new(),
            corner_ranges: Vec::new(),
            vertex_ranges: Vec::new(),
            arena: Vec::new(),
            explicit_edges: Vec::new(),
        }
    }

    /// An output that starts as an exact copy of `source`: vertex `i` and face
    /// `f` of the output are vertex `i` and face `f` of the source. Tools that
    /// edit a mesh in place replace faces with [`MeshBuilder::set_face`] and
    /// append new geometry.
    pub fn from_source(source: &'a Mesh) -> Self {
        let mut builder = Self::new(source);
        builder.positions = source.positions.clone();
        builder.faces = source.faces.clone();
        builder.face_origin = (0..source.faces.len() as u32).collect();
        if builder.track {
            builder.arena.reserve(source.positions.len() * 2);
            for vertex in 0..source.positions.len() as u32 {
                let start = builder.arena.len() as u32;
                builder.arena.push((vertex, 1.0));
                builder.vertex_ranges.push([start, 1]);
            }
            for (face, vertices) in source.faces.iter().enumerate() {
                let first = builder.corner_ranges.len() as u32;
                let offset = builder.source_corner_offsets[face];
                for corner in 0..vertices.len() as u32 {
                    let start = builder.arena.len() as u32;
                    builder.arena.push((offset + corner, 1.0));
                    builder.corner_ranges.push([start, 1]);
                }
                builder.face_corners.push([first, vertices.len() as u32]);
            }
        }
        builder
    }

    /// An output holding copies of all source vertices (vertex `i` is source
    /// vertex `i`) and no faces yet.
    pub fn with_source_vertices(source: &'a Mesh) -> Self {
        let mut builder = Self::new(source);
        builder.positions = source.positions.clone();
        if builder.track {
            builder.arena.reserve(source.positions.len());
            for vertex in 0..source.positions.len() as u32 {
                let start = builder.arena.len() as u32;
                builder.arena.push((vertex, 1.0));
                builder.vertex_ranges.push([start, 1]);
            }
        }
        builder
    }

    /// The mesh attributes are drawn from.
    pub fn source(&self) -> &'a Mesh {
        self.source
    }

    /// Whether the source carries attributes that need provenance.
    pub fn tracking(&self) -> bool {
        self.track
    }

    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    pub fn position(&self, vertex: u32) -> Vec3 {
        self.positions[vertex as usize]
    }

    /// Move an output vertex. Its attribute mix is unchanged.
    pub fn set_position(&mut self, vertex: u32, position: Vec3) {
        self.positions[vertex as usize] = position;
    }

    pub fn positions(&self) -> &[Vec3] {
        &self.positions
    }

    pub fn faces(&self) -> &[Vec<u32>] {
        &self.faces
    }

    pub fn face(&self, face: usize) -> &[u32] {
        &self.faces[face]
    }

    /// Add a vertex whose attributes are `mix`, a weighted list of source
    /// vertices. Weights should sum to one; an empty mix gives zero weights.
    pub fn add_vertex(&mut self, position: Vec3, mix: &[(u32, f32)]) -> u32 {
        let index = self.positions.len() as u32;
        self.positions.push(position);
        if self.track {
            let start = self.arena.len() as u32;
            self.arena
                .extend(mix.iter().copied().filter(|&(vertex, weight)| {
                    (vertex as usize) < self.source.positions.len() && weight.abs() > WEIGHT_EPSILON
                }));
            self.vertex_ranges
                .push([start, self.arena.len() as u32 - start]);
        }
        index
    }

    /// Add a copy of a source vertex at its source position.
    pub fn copy_vertex(&mut self, source_vertex: u32) -> u32 {
        let position = self.source.positions[source_vertex as usize];
        self.add_vertex(position, &[(source_vertex, 1.0)])
    }

    /// Add a vertex at `t` along the source edge `a`–`b`.
    pub fn lerp_vertex(&mut self, a: u32, b: u32, t: f32) -> u32 {
        let position = self.source.positions[a as usize].lerp(self.source.positions[b as usize], t);
        self.add_vertex(position, &[(a, 1.0 - t), (b, t)])
    }

    /// Add a face. With an `origin` source face, each corner interpolates the
    /// origin's corner attributes using the vertex's mix; without one, each
    /// corner takes the attributes of a source corner of its mixed vertices.
    /// Returns the new face index.
    pub fn add_face(&mut self, vertices: Vec<u32>, origin: Option<usize>) -> usize {
        let index = self.faces.len();
        let corners = self.derive_corners(&vertices, origin);
        if self.track {
            self.face_corners.push(corners);
        }
        self.face_origin
            .push(origin.map_or(NO_ORIGIN, |face| face as u32));
        self.faces.push(vertices);
        index
    }

    /// Add a face with explicit corner sources: `corners[k]` lists the source
    /// corners (face, corner, weight) blended for `vertices[k]`.
    pub fn add_face_with_corners(
        &mut self,
        vertices: Vec<u32>,
        origin: Option<usize>,
        corners: &[Vec<CornerSource>],
    ) -> usize {
        let index = self.faces.len();
        let range = self.explicit_corners(corners, vertices.len());
        if self.track {
            self.face_corners.push(range);
        }
        self.face_origin
            .push(origin.map_or(NO_ORIGIN, |face| face as u32));
        self.faces.push(vertices);
        index
    }

    /// Add a face whose corners interpolate the `origin` source face's corner
    /// attributes at each vertex's *current position*, using mean value
    /// coordinates in the origin's plane. Use this for geometry created
    /// inside a face at new positions (inset, knife, poke) so textures stay
    /// in place; linear UV layouts are reproduced exactly.
    pub fn add_face_interpolated(&mut self, vertices: Vec<u32>, origin: usize) -> usize {
        let corners = self.interpolated_corners(&vertices, origin);
        self.add_face_with_corners(vertices, Some(origin), &corners)
    }

    /// Replace an output face, interpolating as [`MeshBuilder::add_face_interpolated`].
    pub fn set_face_interpolated(&mut self, face: usize, vertices: Vec<u32>, origin: usize) {
        let corners = self.interpolated_corners(&vertices, origin);
        self.set_face_with_corners(face, vertices, Some(origin), &corners);
    }

    /// Corner sources for `vertices` interpolated at their output positions
    /// within source face `origin`.
    pub fn interpolated_corners(&self, vertices: &[u32], origin: usize) -> Vec<Vec<CornerSource>> {
        if !self.track {
            return Vec::new();
        }
        let polygon = &self.source.faces[origin];
        let points: Vec<Vec3> = polygon
            .iter()
            .map(|&v| self.source.positions[v as usize])
            .collect();
        vertices
            .iter()
            .map(|&v| {
                mean_value_weights(&points, self.positions[v as usize])
                    .into_iter()
                    .enumerate()
                    .filter(|(_, w)| w.abs() > WEIGHT_EPSILON)
                    .map(|(k, w)| (origin, k, w))
                    .collect()
            })
            .collect()
    }

    /// Replace an output face, deriving its corners as [`MeshBuilder::add_face`].
    pub fn set_face(&mut self, face: usize, vertices: Vec<u32>, origin: Option<usize>) {
        let corners = self.derive_corners(&vertices, origin);
        if self.track {
            self.face_corners[face] = corners;
        }
        self.face_origin[face] = origin.map_or(NO_ORIGIN, |face| face as u32);
        self.faces[face] = vertices;
    }

    /// Replace an output face with explicit corner sources.
    pub fn set_face_with_corners(
        &mut self,
        face: usize,
        vertices: Vec<u32>,
        origin: Option<usize>,
        corners: &[Vec<CornerSource>],
    ) {
        let range = self.explicit_corners(corners, vertices.len());
        if self.track {
            self.face_corners[face] = range;
        }
        self.face_origin[face] = origin.map_or(NO_ORIGIN, |face| face as u32);
        self.faces[face] = vertices;
    }

    /// Reverse an output face together with its corner sources.
    pub fn reverse_face(&mut self, face: usize) {
        self.faces[face].reverse();
        if self.track {
            let [start, len] = self.face_corners[face];
            self.corner_ranges[start as usize..(start + len) as usize].reverse();
        }
    }

    /// Keep only output faces for which `keep[face]` is true, preserving order.
    pub fn retain_faces(&mut self, keep: &[bool]) {
        let mut write = 0;
        #[allow(clippy::needless_range_loop)] // moves several parallel arrays
        for read in 0..self.faces.len() {
            if keep[read] {
                self.faces.swap(write, read);
                self.face_origin.swap(write, read);
                if self.track {
                    self.face_corners.swap(write, read);
                }
                write += 1;
            }
        }
        self.faces.truncate(write);
        self.face_origin.truncate(write);
        if self.track {
            self.face_corners.truncate(write);
        }
    }

    /// Declare that the new edge `new` continues the source edge `old`, so it
    /// inherits that edge's seam and sharp flags. Only needed where the
    /// automatic rule (both endpoints mixed from the old edge's two vertices)
    /// does not apply.
    pub fn inherit_edge(&mut self, new: [u32; 2], old: [u32; 2]) {
        if self.track {
            self.explicit_edges
                .push((edge_key(new[0], new[1]), edge_key(old[0], old[1])));
        }
    }

    /// Build and validate the mesh.
    pub fn finish(self) -> Result<Mesh> {
        let mesh = self.finish_unchecked();
        mesh.validate()?;
        Ok(mesh)
    }

    /// Build the mesh without validating it; the caller validates.
    pub fn finish_unchecked(self) -> Mesh {
        let source = self.source;
        let mut mesh = Mesh::new(self.positions, self.faces);
        if source.has_groups() && self.face_origin.iter().all(|&o| o != NO_ORIGIN) {
            mesh.groups = self
                .face_origin
                .iter()
                .map(|&origin| source.groups[origin as usize])
                .collect();
        }
        if source.has_material_indices() {
            mesh.attributes.material_indices =
                material_from_origins(&mesh, source, &self.face_origin);
            mesh.compact_material_indices();
        }
        if !self.track {
            return mesh;
        }
        let attributes = &source.attributes;
        mesh.attributes.active_uv_map = attributes.active_uv_map;
        for map in &attributes.uv_maps {
            let flat: Vec<Vec2> = map.uvs.iter().flatten().copied().collect();
            let uvs = mesh
                .faces
                .iter()
                .zip(&self.face_corners)
                .map(|(face, &[start, len])| {
                    debug_assert_eq!(face.len(), len as usize);
                    self.corner_ranges[start as usize..(start + len) as usize]
                        .iter()
                        .map(|&[from, count]| {
                            self.arena[from as usize..(from + count) as usize]
                                .iter()
                                .map(|&(corner, weight)| {
                                    flat.get(corner as usize).copied().unwrap_or(Vec2::ZERO)
                                        * weight
                                })
                                .sum()
                        })
                        .collect()
                })
                .collect();
            mesh.attributes.uv_maps.push(crate::UvMap {
                name: map.name.clone(),
                uvs,
            });
        }
        for layer in &attributes.weights {
            let weights = self
                .vertex_ranges
                .iter()
                .map(|&[from, count]| {
                    self.arena[from as usize..(from + count) as usize]
                        .iter()
                        .map(|&(vertex, weight)| layer.weights[vertex as usize] * weight)
                        .sum()
                })
                .collect();
            mesh.attributes.weights.push(crate::WeightLayer {
                name: layer.name.clone(),
                weights,
            });
        }
        if !attributes.seams.is_empty() || !attributes.sharp_edges.is_empty() {
            let support = |vertex: u32| -> Option<([u32; 2], usize)> {
                let [from, count] = self.vertex_ranges[vertex as usize];
                let mut set = [u32::MAX; 2];
                let mut size = 0;
                for &(source_vertex, _) in &self.arena[from as usize..(from + count) as usize] {
                    if set[..size].contains(&source_vertex) {
                        continue;
                    }
                    if size == 2 {
                        return None;
                    }
                    set[size] = source_vertex;
                    size += 1;
                }
                Some((set, size))
            };
            let mut edges = BTreeSet::new();
            for face in &mesh.faces {
                for (k, &a) in face.iter().enumerate() {
                    edges.insert(edge_key(a, face[(k + 1) % face.len()]));
                }
            }
            for &[u, v] in &edges {
                let (Some((su, nu)), Some((sv, nv))) = (support(u), support(v)) else {
                    continue;
                };
                let mut union = [u32::MAX; 2];
                let mut size = 0;
                let mut fits = true;
                for &vertex in su[..nu].iter().chain(&sv[..nv]) {
                    if union[..size].contains(&vertex) {
                        continue;
                    }
                    if size == 2 {
                        fits = false;
                        break;
                    }
                    union[size] = vertex;
                    size += 1;
                }
                if !fits || size != 2 {
                    continue;
                }
                let old = edge_key(union[0], union[1]);
                if attributes.seams.contains(&old) {
                    mesh.attributes.seams.insert([u, v]);
                }
                if attributes.sharp_edges.contains(&old) {
                    mesh.attributes.sharp_edges.insert([u, v]);
                }
            }
            for &(new, old) in &self.explicit_edges {
                if !edges.contains(&new) {
                    continue;
                }
                if attributes.seams.contains(&old) {
                    mesh.attributes.seams.insert(new);
                }
                if attributes.sharp_edges.contains(&old) {
                    mesh.attributes.sharp_edges.insert(new);
                }
            }
        }
        mesh
    }

    fn explicit_corners(&mut self, corners: &[Vec<CornerSource>], count: usize) -> [u32; 2] {
        if !self.track {
            return [0, 0];
        }
        let first = self.corner_ranges.len() as u32;
        for k in 0..count {
            let start = self.arena.len() as u32;
            if let Some(sources) = corners.get(k) {
                for &(face, corner, weight) in sources {
                    if let Some(&offset) = self.source_corner_offsets.get(face)
                        && corner < self.source.faces[face].len()
                    {
                        self.arena.push((offset + corner as u32, weight));
                    }
                }
            }
            self.corner_ranges
                .push([start, self.arena.len() as u32 - start]);
        }
        [first, count as u32]
    }

    fn derive_corners(&mut self, vertices: &[u32], origin: Option<usize>) -> [u32; 2] {
        if !self.track {
            return [0, 0];
        }
        let first = self.corner_ranges.len() as u32;
        for &vertex in vertices {
            let start = self.arena.len();
            let [from, count] = self
                .vertex_ranges
                .get(vertex as usize)
                .copied()
                .unwrap_or([0, 0]);
            match origin {
                Some(face) if face < self.source.faces.len() => {
                    let polygon = &self.source.faces[face];
                    let offset = self.source_corner_offsets[face];
                    let mut total = 0.0;
                    for i in from..from + count {
                        let (source_vertex, weight) = self.arena[i as usize];
                        if let Some(k) = polygon.iter().position(|&v| v == source_vertex) {
                            self.arena.push((offset + k as u32, weight));
                            total += weight;
                        }
                    }
                    if total.abs() <= WEIGHT_EPSILON {
                        // The vertex does not lie on the origin polygon's
                        // corners: use the polygon corner nearest to it.
                        self.arena.truncate(start);
                        let point = self.positions[vertex as usize];
                        let nearest = polygon
                            .iter()
                            .enumerate()
                            .min_by(|(_, a), (_, b)| {
                                let da =
                                    self.source.positions[**a as usize].distance_squared(point);
                                let db =
                                    self.source.positions[**b as usize].distance_squared(point);
                                da.total_cmp(&db)
                            })
                            .map_or(0, |(k, _)| k);
                        self.arena.push((offset + nearest as u32, 1.0));
                    } else if (total - 1.0).abs() > WEIGHT_EPSILON {
                        for entry in &mut self.arena[start..] {
                            entry.1 /= total;
                        }
                    }
                }
                _ => {
                    // No origin: borrow a source corner of each mixed vertex.
                    if self.vertex_first_corner.is_none() {
                        let mut first_corner = vec![u32::MAX; self.source.positions.len()];
                        let mut corner = 0u32;
                        for face in &self.source.faces {
                            for &v in face {
                                if first_corner[v as usize] == u32::MAX {
                                    first_corner[v as usize] = corner;
                                }
                                corner += 1;
                            }
                        }
                        self.vertex_first_corner = Some(first_corner);
                    }
                    let first_corner = self.vertex_first_corner.as_ref().unwrap();
                    let mut found = Vec::new();
                    for i in from..from + count {
                        let (source_vertex, weight) = self.arena[i as usize];
                        let corner = first_corner[source_vertex as usize];
                        if corner != u32::MAX {
                            found.push((corner, weight));
                        }
                    }
                    self.arena.extend(found);
                }
            }
            self.corner_ranges
                .push([start as u32, (self.arena.len() - start) as u32]);
        }
        [first, vertices.len() as u32]
    }
}

/// Each output face's material slot: its origin's, or for faces made from
/// nothing (fills, bridges) the slot of an edge neighbour that has an
/// origin, spreading across chains of new faces; slot 0 when none is found.
fn material_from_origins(mesh: &Mesh, source: &Mesh, origins: &[u32]) -> Vec<u32> {
    let mut slots: Vec<Option<u32>> = origins
        .iter()
        .map(|&origin| (origin != NO_ORIGIN).then(|| source.face_material(origin as usize)))
        .collect();
    if slots.iter().any(Option::is_none) {
        let mut faces_of_edge: std::collections::HashMap<[u32; 2], Vec<usize>> =
            std::collections::HashMap::new();
        for (index, face) in mesh.faces.iter().enumerate() {
            for (k, &a) in face.iter().enumerate() {
                faces_of_edge
                    .entry(edge_key(a, face[(k + 1) % face.len()]))
                    .or_default()
                    .push(index);
            }
        }
        // Repeat so a strip of new faces inherits from its first neighbour.
        loop {
            let mut changed = false;
            for (index, face) in mesh.faces.iter().enumerate() {
                if slots[index].is_some() {
                    continue;
                }
                let found = (0..face.len()).find_map(|k| {
                    faces_of_edge[&edge_key(face[k], face[(k + 1) % face.len()])]
                        .iter()
                        .find_map(|&other| slots[other])
                });
                if found.is_some() {
                    slots[index] = found;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }
    slots.into_iter().map(|slot| slot.unwrap_or(0)).collect()
}

/// Mean value coordinates of `point` with respect to a planar polygon
/// (Floater; signed form for concave polygons and outside points). The
/// point is projected onto the polygon's plane. Weights sum to one and
/// reproduce linear functions exactly. Points on a vertex or edge get the
/// vertex or linear edge weights.
pub fn mean_value_weights(polygon: &[Vec3], point: Vec3) -> Vec<f32> {
    let n = polygon.len();
    let mut weights = vec![0.0f32; n];
    if n == 0 {
        return weights;
    }
    let origin = polygon[0];
    let mut normal = Vec3::ZERO;
    for k in 1..n.saturating_sub(1) {
        normal += (polygon[k] - origin).cross(polygon[k + 1] - origin);
    }
    let normal = normal.normalize_or_zero();
    let tangent = if normal == Vec3::ZERO {
        Vec3::X
    } else {
        normal.any_orthonormal_vector()
    };
    let bitangent = normal.cross(tangent);
    let project = |p: Vec3| {
        let d = p - origin;
        glam::DVec2::new(f64::from(d.dot(tangent)), f64::from(d.dot(bitangent)))
    };
    let p = project(point);
    let s: Vec<glam::DVec2> = polygon.iter().map(|&q| project(q) - p).collect();
    let r: Vec<f64> = s.iter().map(|v| v.length()).collect();
    let scale = r.iter().copied().fold(0.0, f64::max).max(1.0e-30);
    for k in 0..n {
        if r[k] <= scale * 1.0e-9 {
            weights[k] = 1.0;
            return weights;
        }
    }
    let mut tangents = vec![0.0f64; n];
    for k in 0..n {
        let j = (k + 1) % n;
        let area = s[k].perp_dot(s[j]);
        let dot = s[k].dot(s[j]);
        if area.abs() <= scale * scale * 1.0e-12 && dot < 0.0 {
            // On edge k: linear interpolation between its endpoints.
            let t = r[k] / (r[k] + r[j]);
            weights[k] = (1.0 - t) as f32;
            weights[j] = t as f32;
            return weights;
        }
        tangents[k] = if area.abs() <= f64::MIN_POSITIVE {
            0.0
        } else {
            (r[k] * r[j] - dot) / area
        };
    }
    let mut raw = vec![0.0f64; n];
    let mut total = 0.0;
    for k in 0..n {
        let previous = tangents[(k + n - 1) % n];
        raw[k] = (previous + tangents[k]) / r[k];
        total += raw[k];
    }
    if !total.is_finite() || total.abs() <= f64::MIN_POSITIVE {
        // Degenerate polygon: fall back to the nearest vertex.
        let nearest = (0..n).min_by(|&a, &b| r[a].total_cmp(&r[b])).unwrap_or(0);
        weights[nearest] = 1.0;
        return weights;
    }
    for k in 0..n {
        weights[k] = (raw[k] / total) as f32;
    }
    weights
}

/// Global index of each face's first corner, plus a final total.
pub(crate) fn corner_offsets(mesh: &Mesh) -> Vec<u32> {
    let mut offsets = Vec::with_capacity(mesh.faces.len() + 1);
    let mut total = 0u32;
    for face in &mesh.faces {
        offsets.push(total);
        total += face.len() as u32;
    }
    offsets.push(total);
    offsets
}
