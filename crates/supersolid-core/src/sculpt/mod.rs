//! Sculpting: brushes that push a dense mesh around like clay.
//!
//! [`SculptMesh`] is a working copy of one mesh, prepared for brush strokes:
//! a triangulation, smooth vertex normals, edge neighbours for smoothing and
//! a bounding volume hierarchy, so a dab costs time in proportion to the
//! vertices under the brush rather than the size of the mesh. The editor
//! keeps one while Sculpt mode is open, writes each finished stroke back to
//! the scene mesh and records it as a [`VertexDelta`] undo step that stores
//! only the vertices the stroke touched.
//!
//! The working copy of an unevenly scaled or sheared object holds the shape
//! as the user sees it ([`SculptMesh::with_stretch`]), so a brush stays round
//! and pushes along the normals on screen. Everything that reads or writes
//! the mesh itself converts, and so do the mirror planes, which belong to the
//! mesh.
//!
//! The mask is a per-vertex value from 0 (free) to 1 (protected), kept in
//! the mesh's [`MASK_LAYER`] weight layer so it saves with the file.
mod brush;
mod pbvh;

pub use brush::{Brush, BrushFalloff, BrushSettings, Dab};

use crate::{Mesh, MeshBuilder, history::VertexDelta, mesh::Triangulation};
use anyhow::{Result, ensure};
use brush::symmetry_signs;
use glam::{DMat3, Mat3, Vec3};
use pbvh::Pbvh;

/// Name of the weight layer holding the sculpt mask.
pub const MASK_LAYER: &str = "Sculpt mask";

/// Below this many triangles a mesh is too coarse for brushes to show
/// detail, and the editor offers a remesh.
pub const COARSE_TRIANGLES: usize = 20_000;

const NONE: u32 = u32::MAX;
/// Largest mesh coordinate a brush may move a vertex to (see
/// `Mesh::validate`).
const COORDINATE_LIMIT: f32 = 1.0e8;

/// A ray hit on the sculpt mesh, in the working copy's space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SculptHit {
    pub distance: f32,
    pub position: Vec3,
    /// Smooth surface normal at the hit, facing the side the ray came from.
    pub normal: Vec3,
    pub triangle: u32,
}

/// Edits to the whole mask at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskEdit {
    Clear,
    Invert,
    Fill,
}

/// Compressed adjacency lists.
#[derive(Default)]
struct Adjacency {
    offsets: Vec<u32>,
    items: Vec<u32>,
}

impl Adjacency {
    #[inline]
    fn get(&self, vertex: usize) -> &[u32] {
        &self.items[self.offsets[vertex] as usize..self.offsets[vertex + 1] as usize]
    }
}

/// One vertex under the brush.
#[derive(Clone, Copy)]
struct Hit {
    vertex: u32,
    /// Distance from the brush centre over the radius.
    distance: f32,
    /// Facing factor, 0 to 1 (1 without front-faces-only).
    front: f32,
}

/// What the mirrored passes of one dab do to a vertex. Every pass works from
/// the surface as it was before the dab, and passes that overlap near a mirror
/// plane blend instead of adding up: the summed movement is scaled by the
/// largest weight over the total. A vertex on the plane then moves as far as
/// one pass would move it, and both sides move alike.
#[derive(Clone, Copy, Default)]
struct Blend {
    vertex: u32,
    offset: Vec3,
    /// Largest and total weight of the passes.
    most: f32,
    total: f32,
    /// Largest weight for smoothing after the dab.
    smooth: f32,
    moved: bool,
}

impl Blend {
    fn scale(&self) -> f32 {
        if self.total > 0.0 {
            self.most / self.total
        } else {
            0.0
        }
    }
}

/// Undo record and grab state of the stroke in progress.
#[derive(Default)]
struct Stroke {
    active: bool,
    /// Per vertex: its index in `indices`, or `NONE`.
    slot: Vec<u32>,
    indices: Vec<u32>,
    positions: Vec<Vec3>,
    mask: Vec<f32>,
    mask_changed: bool,
    /// Grab strokes: per slot, how far the vertex follows the pointer on
    /// each axis (mirrored passes have negative components).
    grab: Vec<Vec3>,
}

impl Stroke {
    /// Remember `vertex`'s values before the stroke first changes it.
    #[inline]
    fn record(&mut self, vertex: u32, position: Vec3, mask: f32) -> usize {
        let slot = self.slot[vertex as usize];
        if slot != NONE {
            return slot as usize;
        }
        let slot = self.indices.len();
        self.slot[vertex as usize] = slot as u32;
        self.indices.push(vertex);
        self.positions.push(position);
        self.mask.push(mask);
        slot
    }
}

/// A mesh prepared for sculpting. See the module documentation.
pub struct SculptMesh {
    /// The mesh's positions, stretched.
    positions: Vec<Vec3>,
    stretch: Mat3,
    unstretch: Mat3,
    normals: Vec<Vec3>,
    mask: Vec<f32>,
    triangles: Vec<[u32; 3]>,
    /// The polygon of the source mesh each triangle came from.
    triangle_face: Vec<u32>,
    /// Unnormalized (twice the area) triangle normals.
    triangle_normals: Vec<Vec3>,
    vertex_triangles: Adjacency,
    /// Polygon edge neighbours (triangulation diagonals excluded).
    neighbours: Adjacency,
    /// Parallel to `neighbours.items`: the edge has a face on one side only.
    open_edge: Vec<bool>,
    /// The vertex lies on an open edge.
    boundary: Vec<bool>,
    pbvh: Pbvh,
    stroke: Stroke,
    changed: Vec<u32>,
    changed_mark: Vec<bool>,
    // Scratch space reused by every dab.
    hits: Vec<Hit>,
    blends: Vec<Blend>,
    /// Per vertex: its index in `blends`, or `NONE`.
    blend_slot: Vec<u32>,
    targets: Vec<Vec3>,
    moved: Vec<u32>,
    vertex_pass: Vec<u32>,
    triangle_pass: Vec<u32>,
    pass: u32,
    touched_triangles: Vec<u32>,
    touched_vertices: Vec<u32>,
}

impl SculptMesh {
    pub fn new(mesh: &Mesh) -> Self {
        Self::with_stretch(mesh, Mat3::IDENTITY)
    }

    /// A working copy of `mesh` stretched by `stretch`, which must have an
    /// inverse. Positions, normals, bounds, rays and dabs are in that
    /// stretched space.
    pub fn with_stretch(mesh: &Mesh, stretch: Mat3) -> Self {
        let positions: Vec<Vec3> = mesh.positions.iter().map(|&p| stretch * p).collect();
        let count = positions.len();
        let with_faces = mesh.triangles_with_faces();
        let triangles: Vec<[u32; 3]> = with_faces.iter().map(|(t, _)| *t).collect();
        let triangle_face = with_faces.iter().map(|&(_, f)| f as u32).collect();
        drop(with_faces);

        // Vertex to triangle lists.
        let mut offsets = vec![0u32; count + 1];
        for triangle in &triangles {
            for &v in triangle {
                offsets[v as usize + 1] += 1;
            }
        }
        prefix_sum(&mut offsets);
        let mut next = offsets.clone();
        let mut items = vec![0u32; offsets[count] as usize];
        for (index, triangle) in triangles.iter().enumerate() {
            for &v in triangle {
                items[next[v as usize] as usize] = index as u32;
                next[v as usize] += 1;
            }
        }
        let vertex_triangles = Adjacency { offsets, items };

        let (neighbours, open_edge) = edge_neighbours(mesh, count);
        let boundary = (0..count)
            .map(|v| {
                let range = neighbours.offsets[v] as usize..neighbours.offsets[v + 1] as usize;
                open_edge[range].iter().any(|&open| open)
            })
            .collect();

        let first_triangle: Vec<u32> = (0..count)
            .map(|v| vertex_triangles.get(v).first().copied().unwrap_or(NONE))
            .collect();
        let pbvh = Pbvh::build(&positions, &triangles, &first_triangle);
        drop(first_triangle);

        let mask = match mesh.weight_layer(MASK_LAYER) {
            Some(layer) if layer.weights.len() == count => layer
                .weights
                .iter()
                .map(|&m| {
                    if m.is_finite() {
                        m.clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .collect(),
            _ => vec![0.0; count],
        };

        let triangle_count = triangles.len();
        let mut sculpt = Self {
            normals: vec![Vec3::Y; count],
            mask,
            triangle_normals: vec![Vec3::ZERO; triangle_count],
            triangle_face,
            vertex_triangles,
            neighbours,
            open_edge,
            boundary,
            pbvh,
            stroke: Stroke {
                slot: vec![NONE; count],
                ..Stroke::default()
            },
            changed: Vec::new(),
            changed_mark: vec![false; count],
            hits: Vec::new(),
            blends: Vec::new(),
            blend_slot: vec![NONE; count],
            targets: Vec::new(),
            moved: Vec::new(),
            vertex_pass: vec![0; count],
            triangle_pass: vec![0; triangle_count],
            pass: 0,
            touched_triangles: Vec::new(),
            touched_vertices: Vec::new(),
            positions,
            stretch,
            unstretch: inverse(stretch),
            triangles,
        };
        for index in 0..triangle_count {
            sculpt.triangle_normals[index] = sculpt.triangle_normal(index);
        }
        for v in 0..count {
            sculpt.normals[v] = sculpt.vertex_normal(v, Vec3::Y);
        }
        sculpt
    }

    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    pub fn positions(&self) -> &[Vec3] {
        &self.positions
    }

    /// How the mesh is stretched in the working copy.
    pub fn stretch(&self) -> Mat3 {
        self.stretch
    }

    /// The inverse of [`SculptMesh::stretch`], back to the mesh's own space.
    pub fn unstretch(&self) -> Mat3 {
        self.unstretch
    }

    /// Stretch the working copy by `stretch` instead. `mesh` must be the mesh
    /// it was built from, with every finished stroke written to it. This is
    /// much quicker than a new working copy. The mesh stays as it is, so no
    /// vertex counts as changed.
    pub fn restretch(&mut self, mesh: &Mesh, stretch: Mat3) -> Result<()> {
        ensure!(!self.stroke.active, "A stroke is in progress");
        let before = (self.stretch, self.unstretch);
        (self.stretch, self.unstretch) = (stretch, inverse(stretch));
        let waiting = std::mem::take(&mut self.changed);
        let all: Vec<u32> = (0..self.positions.len() as u32).collect();
        let result = self.sync_from(mesh, &all);
        for v in std::mem::replace(&mut self.changed, waiting) {
            self.changed_mark[v as usize] = false;
        }
        if result.is_err() {
            (self.stretch, self.unstretch) = before;
        }
        result
    }

    /// The position and normal of `vertex` in the mesh's own space, without
    /// the working copy's stretch.
    pub fn mesh_vertex(&self, vertex: usize) -> (Vec3, Vec3) {
        (
            self.unstretch * self.positions[vertex],
            (self.stretch.transpose() * self.normals[vertex]).normalize_or(Vec3::Y),
        )
    }

    /// Smooth (area-weighted) vertex normals.
    pub fn normals(&self) -> &[Vec3] {
        &self.normals
    }

    pub fn mask(&self) -> &[f32] {
        &self.mask
    }

    pub fn triangles(&self) -> &[[u32; 3]] {
        &self.triangles
    }

    pub fn has_mask(&self) -> bool {
        self.mask.iter().any(|&m| m > 0.0)
    }

    /// Too few triangles for brushes to show detail.
    pub fn is_coarse(&self) -> bool {
        self.triangles.len() < COARSE_TRIANGLES
    }

    /// The area of the mesh in its own space, which voxel sizes refer to.
    pub fn surface_area(&self) -> f32 {
        // How cross products follow the unstretched edges.
        let unstretch = self.stretch.transpose() * self.unstretch.determinant();
        self.triangle_normals
            .iter()
            .map(|n| f64::from((unstretch * *n).length()) * 0.5)
            .sum::<f64>() as f32
    }

    /// The bounds of the working copy.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        self.pbvh
            .nodes
            .first()
            .map_or((Vec3::ZERO, Vec3::ZERO), |root| (root.min, root.max))
    }

    /// The nearest surface hit along a ray.
    pub fn raycast(&self, origin: Vec3, direction: Vec3) -> Option<SculptHit> {
        let (distance, triangle, u, v) =
            self.pbvh
                .raycast(origin, direction, &self.positions, &self.triangles)?;
        let [a, b, c] = self.triangles[triangle as usize].map(|i| i as usize);
        let mut normal =
            (self.normals[a] * (1.0 - u - v) + self.normals[b] * u + self.normals[c] * v)
                .normalize_or(self.triangle_normals[triangle as usize].normalize_or(Vec3::Y));
        if normal.dot(direction) > 0.0 {
            normal = -normal;
        }
        Some(SculptHit {
            distance,
            position: origin + direction * distance,
            normal,
            triangle,
        })
    }

    /// Start recording a stroke. Every dab until [`SculptMesh::end_stroke`]
    /// becomes one undo step.
    pub fn begin_stroke(&mut self) {
        if !self.stroke.active {
            self.stroke.active = true;
            self.stroke.mask_changed = false;
        }
    }

    pub fn in_stroke(&self) -> bool {
        self.stroke.active
    }

    /// Finish the stroke and return the values it replaced (an undo step for
    /// `object`), or `None` if it changed nothing. Write the stroke to the
    /// scene with [`SculptMesh::write_to`] using the delta's indices.
    pub fn end_stroke(&mut self, object: u64) -> Option<VertexDelta> {
        if !self.stroke.active {
            return None;
        }
        let stroke = &mut self.stroke;
        stroke.active = false;
        stroke.grab.clear();
        for &v in &stroke.indices {
            stroke.slot[v as usize] = NONE;
        }
        let indices = std::mem::take(&mut stroke.indices);
        let positions = std::mem::take(&mut stroke.positions);
        let mask = std::mem::take(&mut stroke.mask);
        if indices.is_empty() {
            return None;
        }
        Some(VertexDelta {
            object,
            indices,
            positions: positions.iter().map(|&p| self.unstretch * p).collect(),
            mask: stroke.mask_changed.then_some(mask),
        })
    }

    /// Apply one dab, mirrored by the enabled symmetry axes. Starts a stroke
    /// if none is open. Returns the number of vertices changed. Grab strokes
    /// use [`SculptMesh::begin_grab`] instead.
    pub fn apply_dab(&mut self, settings: &BrushSettings, dab: &Dab) -> usize {
        if settings.brush == Brush::Grab || !valid_dab(dab) {
            return 0;
        }
        self.begin_stroke();
        for sign in symmetry_signs(settings.symmetry) {
            self.add_pass(settings, &dab.mirrored(self.mirror(sign)));
        }
        let changed = if settings.brush == Brush::Mask {
            self.commit_mask(settings.subtract)
        } else {
            self.commit_blends(settings)
        };
        for blend in &self.blends {
            self.blend_slot[blend.vertex as usize] = NONE;
        }
        self.blends.clear();
        changed
    }

    /// The reflection across the mesh's own planes that `sign` stands for, as
    /// the working copy sees it. Shear tilts the planes there. Doubles keep
    /// it exact without shear, so both halves of a stroke match to the bit.
    fn mirror(&self, sign: Vec3) -> Mat3 {
        let stretch = self.stretch.as_dmat3();
        (stretch * DMat3::from_diagonal(sign.as_dvec3()) * stretch.inverse()).as_mat3()
    }

    /// Start a grab: the vertices under `dab` (and its mirror images) will
    /// follow [`SculptMesh::grab_to`]. Returns the number of vertices held.
    pub fn begin_grab(&mut self, settings: &BrushSettings, dab: &Dab) -> usize {
        if !valid_dab(dab) {
            return 0;
        }
        self.begin_stroke();
        let strength = settings.strength.clamp(0.0, 1.0) * dab.pressure.clamp(0.0, 1.0);
        // Per slot, the largest and the total weight: mirrored passes that
        // overlap share a vertex instead of pulling it further than the
        // pointer went (see [`Blend`]).
        let mut weights: Vec<(f32, f32)> = Vec::new();
        for sign in symmetry_signs(settings.symmetry) {
            let mirrored = dab.mirrored(self.mirror(sign));
            self.gather(mirrored.center, dab.radius, dab.radius, None);
            for hit in &self.hits {
                let v = hit.vertex as usize;
                let weight =
                    settings.falloff.weight(hit.distance) * (1.0 - self.mask[v]) * strength;
                if weight <= 0.0 {
                    continue;
                }
                let slot = self
                    .stroke
                    .record(hit.vertex, self.positions[v], self.mask[v]);
                if self.stroke.grab.len() <= slot {
                    self.stroke.grab.resize(slot + 1, Vec3::ZERO);
                }
                if weights.len() <= slot {
                    weights.resize(slot + 1, (0.0, 0.0));
                }
                self.stroke.grab[slot] += sign * weight;
                weights[slot].0 = weights[slot].0.max(weight);
                weights[slot].1 += weight;
            }
        }
        for (grab, (most, total)) in self.stroke.grab.iter_mut().zip(weights) {
            if total > 0.0 {
                *grab *= most / total;
            }
        }
        self.stroke
            .grab
            .iter()
            .filter(|k| **k != Vec3::ZERO)
            .count()
    }

    /// Move the grabbed vertices to their start positions plus `offset`,
    /// each scaled by its weight and mirrored per pass.
    pub fn grab_to(&mut self, offset: Vec3) {
        if !offset.is_finite() {
            return;
        }
        self.moved.clear();
        // The passes mirror the offset across the mesh's own planes.
        let offset = self.unstretch * offset;
        for (slot, &k) in self.stroke.grab.iter().enumerate() {
            if k == Vec3::ZERO {
                continue;
            }
            let v = self.stroke.indices[slot];
            let target = self.stroke.positions[slot] + self.stretch * (k * offset);
            if within_limits(target, self.unstretch) {
                self.positions[v as usize] = target;
                self.moved.push(v);
            }
        }
        self.refresh_moved();
    }

    /// Change the whole mask. Starts a stroke if none is open; end it to get
    /// the undo step. Returns the number of vertices changed.
    pub fn edit_mask(&mut self, edit: MaskEdit) -> usize {
        self.begin_stroke();
        let mut changed = 0;
        for v in 0..self.mask.len() {
            let old = self.mask[v];
            let new = match edit {
                MaskEdit::Clear => 0.0,
                MaskEdit::Invert => 1.0 - old,
                MaskEdit::Fill => 1.0,
            };
            if new != old {
                self.stroke.record(v as u32, self.positions[v], old);
                self.mask[v] = new;
                self.mark_changed(v as u32);
                changed += 1;
            }
        }
        if changed > 0 {
            self.stroke.mask_changed = true;
        }
        changed
    }

    /// Hand over the vertices whose position, normal or mask changed since
    /// the last call, appending them to `out`.
    pub fn take_changed(&mut self, out: &mut Vec<u32>) {
        for &v in &self.changed {
            self.changed_mark[v as usize] = false;
        }
        out.append(&mut self.changed);
    }

    /// [`SculptMesh::write_to`] for the stroke `delta` records. `delta` takes
    /// the values it restores from `mesh`, so undo is exact whatever the
    /// working copy's stretch rounds.
    pub fn write_stroke(&self, mesh: &mut Mesh, delta: &mut VertexDelta) -> Result<()> {
        let old: Option<Vec<Vec3>> = delta
            .indices
            .iter()
            .map(|&v| mesh.positions.get(v as usize).copied())
            .collect();
        self.write_to(mesh, &delta.indices)?;
        if let Some(old) = old {
            delta.positions = old;
        }
        Ok(())
    }

    /// Copy the positions and mask values of `indices` into `mesh`, which
    /// must be the mesh this was built from. Creates the mask layer when a
    /// written vertex is masked.
    pub fn write_to(&self, mesh: &mut Mesh, indices: &[u32]) -> Result<()> {
        let count = self.positions.len();
        ensure!(
            mesh.positions.len() == count,
            "The sculpted mesh changed its vertex count"
        );
        ensure!(
            indices.iter().all(|&v| (v as usize) < count),
            "Vertex index out of range"
        );
        for &v in indices {
            let (position, sculpted) =
                (&mut mesh.positions[v as usize], self.positions[v as usize]);
            // A vertex the brush only masked must not drift by a rounding.
            if self.stretch * *position != sculpted {
                *position = self.unstretch * sculpted;
            }
        }
        if mesh.weight_layer(MASK_LAYER).is_none() {
            if indices.iter().all(|&v| self.mask[v as usize] == 0.0) {
                return Ok(());
            }
            mesh.add_weight_layer(MASK_LAYER, 0.0)?;
        }
        let layer = mesh
            .weight_layer_mut(MASK_LAYER)
            .expect("mask layer exists");
        layer.weights.resize(count, 0.0);
        for &v in indices {
            layer.weights[v as usize] = self.mask[v as usize];
        }
        Ok(())
    }

    /// Reload `indices` from `mesh` (after an undo or redo changed them).
    /// Fails if the mesh no longer has the same vertices.
    pub fn sync_from(&mut self, mesh: &Mesh, indices: &[u32]) -> Result<()> {
        let count = self.positions.len();
        ensure!(
            mesh.positions.len() == count,
            "The sculpted mesh changed its vertex count"
        );
        ensure!(
            indices.iter().all(|&v| (v as usize) < count),
            "Vertex index out of range"
        );
        let layer = mesh
            .weight_layer(MASK_LAYER)
            .filter(|layer| layer.weights.len() == count);
        self.moved.clear();
        for &v in indices {
            let i = v as usize;
            self.positions[i] = self.stretch * mesh.positions[i];
            self.mask[i] = layer.map_or(0.0, |layer| layer.weights[i].clamp(0.0, 1.0));
            self.moved.push(v);
            self.mark_changed(v);
        }
        self.refresh_moved();
        Ok(())
    }

    /// Polygons of `mesh` around `vertices` that no longer pass mesh
    /// validation (a quad folded over by a brush, say). `mesh` must be the
    /// mesh this was built from, with the stroke written to it.
    pub fn invalid_faces(&self, mesh: &Mesh, vertices: &[u32]) -> Vec<usize> {
        let mut faces: Vec<usize> = vertices
            .iter()
            .filter(|&&v| (v as usize) < self.positions.len())
            .flat_map(|&v| self.vertex_triangles.get(v as usize))
            .map(|&t| self.triangle_face[t as usize] as usize)
            .collect();
        faces.sort_unstable();
        faces.dedup();
        let mut scratch = Triangulation::default();
        faces.retain(|&face| {
            mesh.faces
                .get(face)
                .is_some_and(|f| !mesh.face_shape_is_valid(f, &mut scratch))
        });
        faces
    }

    /// Replace polygons `faces` of `mesh` (the mesh this was built from) by
    /// the triangles this sculpt mesh uses for them, which stay valid while
    /// their polygon folds. Fails, leaving the mesh unchanged, if the result
    /// is still invalid.
    pub fn split_faces(&self, mesh: &mut Mesh, faces: &[usize]) -> Result<()> {
        let mut split = vec![false; mesh.faces.len()];
        for &face in faces {
            if let Some(flag) = split.get_mut(face) {
                *flag = true;
            }
        }
        let mut by_face: Vec<Vec<[u32; 3]>> = vec![Vec::new(); mesh.faces.len()];
        for (triangle, &face) in self.triangles.iter().zip(&self.triangle_face) {
            if split.get(face as usize).copied().unwrap_or(false) {
                by_face[face as usize].push(*triangle);
            }
        }
        let mut builder = MeshBuilder::with_source_vertices(mesh);
        for (index, face) in mesh.faces.iter().enumerate() {
            if split[index] && !by_face[index].is_empty() {
                for triangle in &by_face[index] {
                    builder.add_face(triangle.to_vec(), Some(index));
                }
            } else {
                builder.add_face(face.clone(), Some(index));
            }
        }
        let edited = builder.finish_unchecked();
        edited.validate()?;
        *mesh = edited;
        Ok(())
    }

    fn triangle_normal(&self, index: usize) -> Vec3 {
        let [a, b, c] = self.triangles[index].map(|v| self.positions[v as usize]);
        (b - a).cross(c - a)
    }

    fn vertex_normal(&self, vertex: usize, fallback: Vec3) -> Vec3 {
        self.vertex_triangles
            .get(vertex)
            .iter()
            .map(|&t| self.triangle_normals[t as usize])
            .sum::<Vec3>()
            .normalize_or(fallback)
    }

    #[inline]
    fn mark_changed(&mut self, vertex: u32) {
        let mark = &mut self.changed_mark[vertex as usize];
        if !*mark {
            *mark = true;
            self.changed.push(vertex);
        }
    }

    fn next_pass(&mut self) -> u32 {
        self.pass = self.pass.wrapping_add(1);
        if self.pass == 0 {
            self.vertex_pass.fill(0);
            self.triangle_pass.fill(0);
            self.pass = 1;
        }
        self.pass
    }

    /// Collect the vertices within `reach` of `center` into `hits`, with
    /// distances relative to `radius`.
    fn gather(&mut self, center: Vec3, reach: f32, radius: f32, view: Option<Vec3>) {
        self.hits.clear();
        let (positions, normals, pbvh, hits) =
            (&self.positions, &self.normals, &self.pbvh, &mut self.hits);
        let reach_squared = reach * reach;
        let inverse = 1.0 / radius;
        pbvh.leaves_in_sphere(center, reach, |leaf| {
            let start = leaf.vertex_start as usize;
            for &v in &pbvh.vertices[start..start + leaf.vertex_count as usize] {
                let distance_squared = positions[v as usize].distance_squared(center);
                if distance_squared > reach_squared {
                    continue;
                }
                let front = match view {
                    Some(view) => {
                        // Fade out over the last stretch before edge-on.
                        let facing = normals[v as usize].dot(view) * 3.0;
                        if facing <= 0.0 {
                            continue;
                        }
                        facing.min(1.0)
                    }
                    None => 1.0,
                };
                hits.push(Hit {
                    vertex: v,
                    distance: distance_squared.sqrt() * inverse,
                    front,
                });
            }
        });
    }

    /// The falloff-weighted average normal and centre of the hits within the
    /// radius.
    fn area_plane(&self, dab: &Dab, falloff: BrushFalloff) -> (Vec3, Vec3) {
        let mut normal = Vec3::ZERO;
        let mut center = Vec3::ZERO;
        let mut total = 0.0;
        for hit in &self.hits {
            if hit.distance > 1.0 {
                continue;
            }
            // A floor keeps rim vertices of sharp curves in the average.
            let weight = (falloff.weight(hit.distance) + 0.05) * hit.front;
            let v = hit.vertex as usize;
            normal += self.normals[v] * weight;
            center += self.positions[v] * weight;
            total += weight;
        }
        let fallback = if dab.normal.length_squared() > 0.0 {
            dab.normal.normalize()
        } else {
            dab.view.normalize_or(Vec3::Y)
        };
        if total <= 0.0 {
            return (fallback, dab.center);
        }
        (normal.normalize_or(fallback), center / total)
    }

    /// Average of a vertex's edge neighbours. Boundary vertices average
    /// their boundary neighbours only, so open edges keep their shape.
    #[inline]
    fn neighbour_average(&self, vertex: usize) -> Vec3 {
        let start = self.neighbours.offsets[vertex] as usize;
        let end = self.neighbours.offsets[vertex + 1] as usize;
        let boundary = self.boundary[vertex];
        let mut sum = Vec3::ZERO;
        let mut count = 0;
        for index in start..end {
            if boundary && !self.open_edge[index] {
                continue;
            }
            sum += self.positions[self.neighbours.items[index] as usize];
            count += 1;
        }
        if count == 0 {
            self.positions[vertex]
        } else {
            sum / count as f32
        }
    }

    /// Add one mirrored pass of a dab to `blends`.
    fn add_pass(&mut self, settings: &BrushSettings, dab: &Dab) {
        let brush = settings.brush;
        let radius = dab.radius;
        // Clay strips stamp a square, so it reaches into the corners.
        let reach = if brush == Brush::ClayStrips {
            radius * std::f32::consts::SQRT_2
        } else {
            radius
        };
        let view = (settings.front_faces_only && dab.view.length_squared() > 0.0)
            .then(|| dab.view.normalize());
        self.gather(dab.center, reach, radius, view);
        if self.hits.is_empty() {
            return;
        }
        let (normal, center) = self.area_plane(dab, settings.falloff);
        let strength = settings.strength.clamp(0.0, 1.0) * dab.pressure.clamp(0.0, 1.0);
        let sign = if settings.subtract { -1.0 } else { 1.0 };
        let spacing = settings.spacing.clamp(0.01, 1.0);
        // Displacement at full weight for brushes that move a distance: over
        // a stroke, dabs overlap 2 / spacing times on average, so this makes
        // a full-strength stroke raise about half the radius.
        let step = radius * strength * spacing / (4.0 * settings.falloff.integral());
        // Per-dab fraction for brushes that move towards a goal.
        let rate = spacing * 2.0;

        // Clay strips: the plane the clay is laid up to, and the square's axes.
        let plane = center + normal * (sign * radius * 0.18);
        let side = {
            let along = dab.tangent - normal * dab.tangent.dot(normal);
            along
                .try_normalize()
                .unwrap_or_else(|| normal.any_orthonormal_vector())
        };
        let across = normal.cross(side);

        for index in 0..self.hits.len() {
            let hit = self.hits[index];
            let v = hit.vertex as usize;
            if brush == Brush::Mask {
                let amount = strength * settings.falloff.weight(hit.distance) * hit.front;
                self.blend(hit.vertex, amount.min(1.0), Vec3::ZERO, 0.0);
                continue;
            }
            let p = self.positions[v];
            let free = 1.0 - self.mask[v];
            let falloff = if brush == Brush::ClayStrips {
                let offset = p - center;
                let t = offset.dot(side).abs().max(offset.dot(across).abs()) / radius;
                settings.falloff.weight(t)
            } else {
                settings.falloff.weight(hit.distance)
            };
            let weight = falloff * hit.front * free;
            let target = if weight <= 0.0 {
                p
            } else {
                match brush {
                    Brush::Draw => p + normal * (sign * step * weight),
                    Brush::Inflate => p + self.normals[v] * (sign * step * weight),
                    Brush::Smooth => {
                        let average = self.neighbour_average(v);
                        let amount = (strength * weight).min(1.0);
                        if settings.subtract {
                            p - (average - p) * (amount * 0.5)
                        } else {
                            p + (average - p) * amount
                        }
                    }
                    Brush::Flatten => {
                        let height = (p - center).dot(normal);
                        let amount = (strength * weight * rate * 2.0).min(1.0);
                        p - normal * (sign * height * amount)
                    }
                    Brush::ClayStrips => {
                        // Only the surface on the near side of the plane fills up.
                        let below = (plane - p).dot(normal) * sign;
                        if below > 0.0 && below < radius {
                            p + normal * (sign * below * (strength * weight * rate * 2.0).min(1.0))
                        } else {
                            p
                        }
                    }
                    Brush::Pinch => {
                        let toward = center - p;
                        let tangential = toward - normal * toward.dot(normal);
                        p + tangential * (sign * (strength * weight * rate).min(0.5))
                    }
                    Brush::Crease => {
                        let toward = center - p;
                        let tangential = toward - normal * toward.dot(normal);
                        // Subtract (the default) cuts in; the sides always close up.
                        p + normal * (sign * step * weight)
                            + tangential * (strength * weight * rate * 0.5).min(0.5)
                    }
                    Brush::Grab | Brush::Mask => p,
                }
            };
            let smooth = settings.falloff.weight(hit.distance.min(1.0)) * hit.front * free;
            self.blend(hit.vertex, weight, target - p, smooth);
        }
    }

    /// Add what one pass does to `vertex`.
    #[inline]
    fn blend(&mut self, vertex: u32, weight: f32, offset: Vec3, smooth: f32) {
        let slot = &mut self.blend_slot[vertex as usize];
        if *slot == NONE {
            *slot = self.blends.len() as u32;
            self.blends.push(Blend {
                vertex,
                ..Blend::default()
            });
        }
        let blend = &mut self.blends[*slot as usize];
        blend.offset += offset;
        blend.most = blend.most.max(weight);
        blend.total += weight.max(0.0);
        blend.smooth = blend.smooth.max(smooth);
    }

    /// Move the blended vertices, then smooth them if the brush asks for it.
    /// Returns how many moved.
    fn commit_blends(&mut self, settings: &BrushSettings) -> usize {
        self.moved.clear();
        self.targets.clear();
        for blend in &self.blends {
            let p = self.positions[blend.vertex as usize];
            self.targets.push(p + blend.offset * blend.scale());
        }
        self.commit_targets();
        if settings.auto_smooth > 0.0 && settings.brush != Brush::Smooth {
            let amount = settings.auto_smooth.clamp(0.0, 1.0);
            self.targets.clear();
            for index in 0..self.blends.len() {
                let Blend { vertex, smooth, .. } = self.blends[index];
                let p = self.positions[vertex as usize];
                let average = self.neighbour_average(vertex as usize);
                self.targets
                    .push(p + (average - p) * (amount * smooth).min(1.0));
            }
            self.commit_targets();
        }
        let moved = self.moved.len();
        self.refresh_moved();
        moved
    }

    /// Write `targets` (parallel to `blends`) to the positions, recording the
    /// old values, and append the vertices that moved to `moved`.
    fn commit_targets(&mut self) {
        for (blend, &target) in self.blends.iter_mut().zip(&self.targets) {
            let v = blend.vertex as usize;
            let old = self.positions[v];
            if target == old || !within_limits(target, self.unstretch) {
                continue;
            }
            self.stroke.record(blend.vertex, old, self.mask[v]);
            self.positions[v] = target;
            if !std::mem::replace(&mut blend.moved, true) {
                self.moved.push(blend.vertex);
            }
        }
    }

    /// Paint or erase the mask by the blended amounts. Returns how many
    /// vertices changed.
    fn commit_mask(&mut self, erase: bool) -> usize {
        let mut changed = 0;
        for index in 0..self.blends.len() {
            let Blend {
                vertex,
                most: amount,
                ..
            } = self.blends[index];
            let v = vertex as usize;
            let old = self.mask[v];
            let new = if erase {
                old - old * amount
            } else {
                old + (1.0 - old) * amount
            }
            .clamp(0.0, 1.0);
            if new != old {
                self.stroke.record(vertex, self.positions[v], old);
                self.mask[v] = new;
                self.mark_changed(vertex);
                changed += 1;
            }
        }
        if changed > 0 {
            self.stroke.mask_changed = true;
        }
        changed
    }

    /// Recompute normals around the vertices in `moved`, refit the tree and
    /// mark everything whose shading changed.
    fn refresh_moved(&mut self) {
        if self.moved.is_empty() {
            return;
        }
        let pass = self.next_pass();
        let mut triangles = std::mem::take(&mut self.touched_triangles);
        let mut vertices = std::mem::take(&mut self.touched_vertices);
        triangles.clear();
        vertices.clear();
        for &v in &self.moved {
            for &t in self.vertex_triangles.get(v as usize) {
                if self.triangle_pass[t as usize] != pass {
                    self.triangle_pass[t as usize] = pass;
                    triangles.push(t);
                }
            }
        }
        for &t in &triangles {
            self.triangle_normals[t as usize] = self.triangle_normal(t as usize);
            for &v in &self.triangles[t as usize] {
                if self.vertex_pass[v as usize] != pass {
                    self.vertex_pass[v as usize] = pass;
                    vertices.push(v);
                }
            }
        }
        for &v in &vertices {
            let previous = self.normals[v as usize];
            self.normals[v as usize] = self.vertex_normal(v as usize, previous);
            self.mark_changed(v);
        }
        self.pbvh
            .refit(&triangles, &self.positions, &self.triangles);
        self.touched_triangles = triangles;
        self.touched_vertices = vertices;
        self.moved.clear();
    }
}

/// A voxel size that remeshes a surface of `area` into about `faces` quads.
pub fn voxel_size_for_faces(area: f32, faces: usize) -> f32 {
    (area / faces.max(1) as f32).sqrt()
}

/// About how many quads a voxel remesh of a surface of `area` makes.
pub fn faces_for_voxel_size(area: f32, voxel_size: f32) -> usize {
    if voxel_size.is_nan() || voxel_size <= 0.0 {
        return 0;
    }
    (f64::from(area) / f64::from(voxel_size).powi(2)).round() as usize
}

fn valid_dab(dab: &Dab) -> bool {
    dab.center.is_finite()
        && dab.radius.is_finite()
        && dab.radius > 0.0
        && dab.normal.is_finite()
        && dab.view.is_finite()
        && dab.tangent.is_finite()
        && dab.pressure.is_finite()
}

/// Whether the mesh can hold the working copy's position `p`.
#[inline]
fn within_limits(p: Vec3, unstretch: Mat3) -> bool {
    p.is_finite()
        && (unstretch * p)
            .abs()
            .cmple(Vec3::splat(COORDINATE_LIMIT))
            .all()
}

/// The inverse of `stretch`, worked out in doubles: strokes go through it.
fn inverse(stretch: Mat3) -> Mat3 {
    stretch.as_dmat3().inverse().as_mat3()
}

/// Turn per-slot counts (stored one place to the right) into offsets.
fn prefix_sum(offsets: &mut [u32]) {
    let mut total = 0;
    for offset in offsets {
        total += *offset;
        *offset = total;
    }
}

/// Polygon edge neighbours of every vertex, and whether each edge is open
/// (used by one polygon only).
fn edge_neighbours(mesh: &Mesh, count: usize) -> (Adjacency, Vec<bool>) {
    let mut offsets = vec![0u32; count + 1];
    let valid = |a: u32, b: u32| a != b && (a as usize) < count && (b as usize) < count;
    for face in &mesh.faces {
        for (a, b) in face_edges(face) {
            if valid(a, b) {
                offsets[a as usize + 1] += 1;
                offsets[b as usize + 1] += 1;
            }
        }
    }
    prefix_sum(&mut offsets);
    let mut next = offsets.clone();
    let mut items = vec![0u32; offsets[count] as usize];
    for face in &mesh.faces {
        for (a, b) in face_edges(face) {
            if valid(a, b) {
                items[next[a as usize] as usize] = b;
                next[a as usize] += 1;
                items[next[b as usize] as usize] = a;
                next[b as usize] += 1;
            }
        }
    }
    // Each polygon adds an edge once from each end, so after sorting a
    // neighbour listed once is across an open edge.
    let mut compact = Vec::with_capacity(items.len() / 2 + count);
    let mut open = Vec::with_capacity(items.len() / 2 + count);
    let mut compact_offsets = Vec::with_capacity(count + 1);
    compact_offsets.push(0u32);
    for v in 0..count {
        let list = &mut items[offsets[v] as usize..offsets[v + 1] as usize];
        list.sort_unstable();
        let mut index = 0;
        while index < list.len() {
            let mut end = index + 1;
            while end < list.len() && list[end] == list[index] {
                end += 1;
            }
            compact.push(list[index]);
            open.push(end - index == 1);
            index = end;
        }
        compact_offsets.push(compact.len() as u32);
    }
    (
        Adjacency {
            offsets: compact_offsets,
            items: compact,
        },
        open,
    )
}

/// The edges of a polygon as (from, to) pairs.
fn face_edges(face: &[u32]) -> impl Iterator<Item = (u32, u32)> + '_ {
    let next = face.iter().cycle().skip(1);
    face.iter().copied().zip(next.copied()).take(face.len())
}
