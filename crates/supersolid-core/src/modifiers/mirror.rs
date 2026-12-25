//! Mirror modifier.
use super::{ModifierContext, util};
use crate::mesh::{Triangulation, polygon_normal};
use crate::{BisectOptions, Mesh, MeshBuilder, MeshSelection};
use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Blender's Mirror modifier: reflect the mesh across one or more of its
/// local axis planes (or another object's), merging vertices on the plane.
///
/// Axes are mirrored in X, Y, Z order, each step mirroring everything built
/// so far, so mirroring two axes gives four copies. Mirrored faces are
/// reversed so normals stay outward, and every attribute is copied
/// (optionally flipping UVs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MirrorModifier {
    /// Mirror across the plane perpendicular to each local axis.
    pub axes: [bool; 3],
    /// Cut the mesh along each mirror plane and discard the half on the far
    /// side before mirroring, so geometry crossing the plane does not overlap.
    pub bisect: [bool; 3],
    /// Keep the negative side instead when bisecting.
    pub bisect_flip: [bool; 3],
    /// Mirror across this object's origin and axes instead of the modified
    /// object's own.
    pub mirror_object: Option<u64>,
    /// Weld each vertex to its mirror image when they are closer than
    /// `merge_distance` (joins the halves). The joint moves onto the plane,
    /// except for corners of features too shallow to survive that.
    pub merge: bool,
    pub merge_distance: f32,
    /// Keep vertices from crossing the mirror plane while editing; applied
    /// by edit tools through [`MirrorModifier::clip_positions`].
    pub clipping: bool,
    /// Flip the U coordinate of mirrored faces around `0.5 + uv_offset[0]`.
    pub mirror_u: bool,
    /// Flip the V coordinate of mirrored faces around `0.5 + uv_offset[1]`.
    pub mirror_v: bool,
    pub uv_offset: [f32; 2],
}

impl Default for MirrorModifier {
    fn default() -> Self {
        Self {
            axes: [true, false, false],
            bisect: [false; 3],
            bisect_flip: [false; 3],
            mirror_object: None,
            merge: true,
            merge_distance: 0.001,
            clipping: false,
            mirror_u: false,
            mirror_v: false,
            uv_offset: [0.0; 2],
        }
    }
}

impl MirrorModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.merge_distance, 0.0, 1.0e4, "Merge distance")?;
        for offset in self.uv_offset {
            util::check_range(offset, -1.0e4, 1.0e4, "UV offset")?;
        }
        Ok(())
    }

    /// The local-space frame whose axis planes are mirrored.
    fn frame(&self, context: &ModifierContext) -> Result<Mat4> {
        match self.mirror_object {
            Some(object) => context.relative_transform(object),
            None => Ok(Mat4::IDENTITY),
        }
    }

    /// The point and unit normal of the mirror plane of `axis` in `frame`.
    fn plane(frame: Mat4, axis: usize) -> (Vec3, Vec3) {
        let normal = frame
            .inverse()
            .transpose()
            .transform_vector3(Vec3::AXES[axis])
            .normalize_or_zero();
        (frame.transform_point3(Vec3::ZERO), normal)
    }

    pub(crate) fn apply(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mesh> {
        self.validate()?;
        let frame = self.frame(context)?;
        let mut current = Cow::Borrowed(mesh);
        for axis in 0..3 {
            if !self.axes[axis] {
                continue;
            }
            let (point, normal) = Self::plane(frame, axis);
            ensure!(normal != Vec3::ZERO, "The mirror plane is degenerate");
            if self.bisect[axis] {
                current = Cow::Owned(bisect_half(
                    &current,
                    point,
                    normal,
                    self.bisect_flip[axis],
                )?);
            }
            let reflect =
                frame * Mat4::from_scale(Vec3::ONE - 2.0 * Vec3::AXES[axis]) * frame.inverse();
            current = Cow::Owned(self.mirror_once(&current, reflect, (point, normal))?);
        }
        Ok(current.into_owned())
    }

    fn mirror_once(&self, mesh: &Mesh, reflect: Mat4, plane: (Vec3, Vec3)) -> Result<Mesh> {
        let vertex_count = mesh.positions.len();
        let face_count = mesh.faces.len();
        util::ensure_budget(2 * vertex_count as u128, 2 * face_count as u128)?;
        let mut builder = MeshBuilder::from_source(mesh);
        for (vertex, &position) in mesh.positions.iter().enumerate() {
            builder.add_vertex(reflect.transform_point3(position), &[(vertex as u32, 1.0)]);
        }
        for (index, face) in mesh.faces.iter().enumerate() {
            let mirrored = face
                .iter()
                .rev()
                .map(|&vertex| vertex + vertex_count as u32)
                .collect();
            builder.add_face(mirrored, Some(index));
        }
        let mut output = builder.finish_unchecked();
        if self.mirror_u || self.mirror_v {
            for map in &mut output.attributes.uv_maps {
                for face in map.uvs.iter_mut().skip(face_count) {
                    for uv in face {
                        if self.mirror_u {
                            uv.x = 1.0 + 2.0 * self.uv_offset[0] - uv.x;
                        }
                        if self.mirror_v {
                            uv.y = 1.0 + 2.0 * self.uv_offset[1] - uv.y;
                        }
                    }
                }
            }
        }
        let (point, normal) = plane;
        let mut target: Vec<u32> = (0..2 * vertex_count as u32).collect();
        let mut seam = vec![false; vertex_count];
        if self.merge {
            for (vertex, &position) in mesh.positions.iter().enumerate() {
                let distance = 2.0 * (position - point).dot(normal).abs();
                if distance <= self.merge_distance {
                    target[vertex_count + vertex] = vertex as u32;
                    seam[vertex] = true;
                }
            }
        }
        if seam.contains(&true) {
            straighten_seam(&mut output, &seam, point, normal);
            output.weld_vertices(&target)?;
        } else {
            output.validate()?;
        }
        Ok(output)
    }

    /// Blender's mirror clipping for interactive edits: given the positions
    /// before and after a transform, vertices that started on a mirror plane
    /// (within `merge_distance`) stay on it and no vertex crosses a mirror
    /// plane. `frame` is the mirror object's transform relative to the
    /// modified object (identity without a mirror object). Does nothing
    /// unless `clipping` is set.
    pub fn clip_positions(&self, before: &[Vec3], after: &mut [Vec3], frame: Mat4) {
        if !self.clipping || !frame.is_finite() || frame.determinant().abs() < 1.0e-12 {
            return;
        }
        for axis in 0..3 {
            if !self.axes[axis] {
                continue;
            }
            let (point, normal) = Self::plane(frame, axis);
            if normal == Vec3::ZERO {
                continue;
            }
            for (old, new) in before.iter().zip(after.iter_mut()) {
                let start = (*old - point).dot(normal);
                let end = (*new - point).dot(normal);
                if start.abs() <= self.merge_distance || start * end < 0.0 {
                    *new -= normal * end;
                }
            }
        }
    }
}

/// Times [`straighten_seam`] looks again at the faces next to a corner it put
/// back. Neighbours rarely affect each other, so one is usually enough.
const SEAM_ROUNDS: usize = 8;

/// Moves the `seam` vertices onto the mirror plane, so neither half is
/// stretched across it. `mesh` holds the half followed by its mirror image,
/// not yet welded.
///
/// A slot or step shallower than the merge distance would fold or flatten the
/// faces it cuts into. The corners that cause it, furthest from the plane
/// first, stay where they are, and both halves meet there.
fn straighten_seam(mesh: &mut Mesh, seam: &[bool], point: Vec3, normal: Vec3) {
    let count = seam.len();
    let half = mesh.faces.len() / 2;
    let before = mesh.positions.clone();
    let offset = |vertex: usize| (before[vertex] - point).dot(normal);
    // Both images of a welded vertex end up in one place.
    let place = |mesh: &mut Mesh, vertex: usize, position: Vec3| {
        mesh.positions[vertex] = position;
        mesh.positions[count + vertex] = position;
    };
    for vertex in (0..count).filter(|&v| seam[v]) {
        place(mesh, vertex, before[vertex] - normal * offset(vertex));
    }
    let moved = |mesh: &Mesh, vertex: u32| {
        let vertex = vertex as usize;
        seam[vertex] && mesh.positions[vertex] != before[vertex]
    };
    // A face wholly in the seam cancels out with its image, whatever its shape.
    let faces: Vec<usize> = (0..half)
        .filter(|&index| {
            let face = &mesh.faces[index];
            face.iter().any(|&v| moved(mesh, v)) && !face.iter().all(|&v| seam[v as usize])
        })
        .collect();
    let mut scratch = Triangulation::default();
    let mut sound = |mesh: &Mesh, index: usize| {
        [index, half + index].iter().all(|&index| {
            let face = &mesh.faces[index];
            mesh.face_shape_is_valid(face, &mut scratch)
                && polygon_normal(&mesh.positions, face).dot(polygon_normal(&before, face)) > 0.0
        })
    };
    for _ in 0..SEAM_ROUNDS {
        let mut changed = false;
        for &index in &faces {
            if sound(mesh, index) {
                continue;
            }
            let mut corners: Vec<usize> = mesh.faces[index]
                .iter()
                .filter(|&&v| moved(mesh, v))
                .map(|&v| v as usize)
                .collect();
            corners.sort_by(|&a, &b| offset(b).abs().total_cmp(&offset(a).abs()));
            // Twice as many each time, so a face of thousands takes few tries.
            let mut back = 0;
            while back < corners.len() && !sound(mesh, index) {
                let next = (2 * back).clamp(1, corners.len());
                for &vertex in &corners[back..next] {
                    place(mesh, vertex, before[vertex]);
                }
                back = next;
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
    // Still not settled: a seam off the plane beats no mirror at all.
    for vertex in (0..count).filter(|&v| seam[v]) {
        place(mesh, vertex, before[vertex]);
    }
}

/// Vertices this close to a bisect plane count as on it.
const BISECT_THRESHOLD: f32 = 1.0e-4;

/// The part of `mesh` on the side of the plane that `normal` points to (the
/// other side with `flip`), cut along the plane. Returns the mesh unchanged
/// when nothing lies on the discarded side and fails when everything does
/// (meshes cannot be empty).
fn bisect_half(mesh: &Mesh, point: Vec3, normal: Vec3, flip: bool) -> Result<Mesh> {
    let normal = if flip { -normal } else { normal };
    // Measured exactly as `Mesh::bisect` does, so the shortcuts agree with it.
    let unit = normal.as_dvec3().normalize();
    let origin = point.as_dvec3();
    let threshold = f64::from(BISECT_THRESHOLD);
    let (mut lowest, mut highest) = (f64::INFINITY, f64::NEG_INFINITY);
    for &vertex in mesh.faces.iter().flatten() {
        let distance = unit.dot(mesh.positions[vertex as usize].as_dvec3() - origin);
        lowest = lowest.min(distance);
        highest = highest.max(distance);
    }
    if mesh.faces.is_empty() || lowest >= -threshold {
        return Ok(mesh.clone());
    }
    ensure!(
        highest > threshold,
        "Bisect would remove the whole mesh: flip the bisect side or move the mirror plane"
    );
    let mut half = mesh.clone();
    half.bisect(
        &MeshSelection::new(),
        point,
        normal,
        &BisectOptions {
            clear_inner: true,
            threshold: BISECT_THRESHOLD,
            ..Default::default()
        },
    )?;
    Ok(half)
}
