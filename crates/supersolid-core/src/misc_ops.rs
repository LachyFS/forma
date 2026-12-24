//! Poke Faces, Separate (by loose parts and selection) and Mirror geometry.
//!
//! - [`Mesh::poke_faces`] turns each selected face into a fan of triangles
//!   around a new centre vertex (Blender: Face > Poke Faces).
//! - [`Mesh::loose_parts`] and [`Mesh::separate_faces`] split geometry into
//!   separate meshes with their attributes renumbered (Blender: Separate >
//!   By Loose Parts and Selection). The scene-level operators live in
//!   `object_mesh_ops`.
//! - [`Mesh::mirror_geometry`] reflects selected faces across an axis plane,
//!   keeping them outward and welding the seam on the plane (Blender: Mesh >
//!   Mirror with duplication, or Symmetrize for a half model).
use crate::merge_ops::{COORDINATE_LIMIT, check_selection, compact_after_edit, ensure_budget};
use crate::{
    Mesh, MeshBuilder, MeshSelection, SelectMode, Vec3, mean_value_weights, mesh::polygon_normal,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// How [`Mesh::poke_faces`] places each face's centre vertex.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PokeCenter {
    /// Mean of the corners weighted by the length of their two edges, so
    /// densely spaced corners do not pull the centre. Blender's default
    /// (Weighted Mean).
    #[default]
    Weighted,
    /// Plain mean of the corners (Blender: Mean).
    Mean,
    /// Centre of the corners' axis-aligned bounding box (Blender: Bounds).
    Bounds,
}

/// Options for [`Mesh::poke_faces`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PokeOptions {
    /// Where the centre vertex goes. Default [`PokeCenter::Weighted`].
    pub center: PokeCenter,
    /// Distance to move the centre along the face normal (negative moves it
    /// inward). Default 0.
    pub offset: f32,
    /// Scale `offset` by the face's mean centre-to-corner distance, so one
    /// value suits faces of every size (Blender: Offset Relative). Default
    /// `false`.
    pub relative_offset: bool,
}

/// A coordinate axis; mirror planes are perpendicular to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    #[default]
    X,
    Y,
    Z,
}

impl Axis {
    /// Component index: 0 for X, 1 for Y, 2 for Z.
    pub fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }

    /// The unit vector along the axis.
    pub fn unit(self) -> Vec3 {
        match self {
            Self::X => Vec3::X,
            Self::Y => Vec3::Y,
            Self::Z => Vec3::Z,
        }
    }
}

/// Options for [`Mesh::mirror_geometry`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MirrorOptions {
    /// Keep the selected faces and add mirrored copies (Blender: Duplicate
    /// then Mirror). When `false` the selected faces are replaced by their
    /// mirror image. Default `true`.
    pub duplicate: bool,
    /// Vertices of the selected faces within this distance of the mirror
    /// plane are welded to their mirror copy on the plane, so a half model
    /// becomes one closed whole. 0 welds only vertices exactly on the plane.
    /// Default 0.001, like Blender's Mirror modifier merge limit.
    pub merge_distance: f32,
    /// Mirror the U coordinate of the mirrored faces' UVs around 0.5 in
    /// every UV map (Blender's Mirror U). Default `false`.
    pub mirror_u: bool,
}

impl Default for MirrorOptions {
    fn default() -> Self {
        Self {
            duplicate: true,
            merge_distance: 0.001,
            mirror_u: false,
        }
    }
}

impl Mesh {
    /// Blender's Poke Faces: replace each selected face with a fan of
    /// triangles around a new vertex at its centre, moved by
    /// [`PokeOptions::offset`] along the face normal.
    ///
    /// The centre's weights and UVs are interpolated at its position inside
    /// the face (mean value coordinates), so linear UV layouts are reproduced
    /// exactly. Returns the new triangles, flushed down to their edges and
    /// vertices. Fails without changing the mesh when no face is selected,
    /// the offset is not finite, or a triangle would be degenerate (a centre
    /// on the line of an edge of a concave face; try another centre mode).
    pub fn poke_faces(
        &mut self,
        selection: &MeshSelection,
        options: &PokeOptions,
    ) -> Result<MeshSelection> {
        ensure!(
            options.offset.is_finite() && options.offset.abs() <= COORDINATE_LIMIT,
            "Poke offset must be finite"
        );
        self.validate()?;
        check_selection(self, selection)?;
        ensure!(!selection.faces.is_empty(), "Select faces to poke");
        let corners: usize = selection.faces.iter().map(|&f| self.faces[f].len()).sum();
        ensure_budget(
            self.positions.len() + selection.faces.len(),
            self.faces.len() + corners - selection.faces.len(),
        )?;
        let mut builder = MeshBuilder::from_source(self);
        let mut created = Vec::with_capacity(corners);
        for &f in &selection.faces {
            let face = &self.faces[f];
            let points: Vec<Vec3> = face.iter().map(|&v| self.positions[v as usize]).collect();
            let centre = poke_centre(&points, options.center);
            let normal = polygon_normal(&self.positions, face).normalize_or_zero();
            let scale = if options.relative_offset {
                points.iter().map(|p| p.distance(centre)).sum::<f32>() / points.len() as f32
            } else {
                1.0
            };
            let position = centre + normal * (options.offset * scale);
            ensure!(
                position.is_finite() && position.abs().max_element() <= COORDINATE_LIMIT,
                "Poke offset moves a centre out of the coordinate range"
            );
            for k in 0..face.len() {
                let (a, b) = (points[k], points[(k + 1) % face.len()]);
                ensure!(
                    crate::mesh::spans_area(
                        &[a, b, position],
                        &[0, 1, 2],
                        (b - a).cross(position - a)
                    ),
                    "Poking face {f} would create a degenerate triangle; try another centre mode"
                );
            }
            let mix: Vec<(u32, f32)> = face
                .iter()
                .copied()
                .zip(mean_value_weights(&points, centre))
                .collect();
            let apex = builder.add_vertex(position, &mix);
            for k in 0..face.len() {
                let triangle = vec![face[k], face[(k + 1) % face.len()], apex];
                if k == 0 {
                    builder.set_face_interpolated(f, triangle, f);
                    created.push(f);
                } else {
                    created.push(builder.add_face_interpolated(triangle, f));
                }
            }
        }
        let output = builder.finish()?;
        *self = output;
        Ok(MeshSelection::from_faces(created).flush_down(self))
    }

    /// Blender's Separate by Loose Parts as a pure query: one mesh per
    /// connected component (faces joined through shared vertices), in order
    /// of each component's lowest face. Each part keeps its UVs, weights,
    /// seam and sharp flags and face groups, renumbered; vertex and face
    /// order within a part follows the source. Loose vertices (used by no
    /// face) are not included. A valid mesh gives valid parts; a mesh
    /// without faces gives none.
    pub fn loose_parts(&self) -> Vec<Mesh> {
        let count = self.positions.len();
        let mut parent: Vec<u32> = (0..count as u32).collect();
        fn find(parent: &mut [u32], v: u32) -> u32 {
            let mut root = v;
            while parent[root as usize] != root {
                root = parent[root as usize];
            }
            let mut current = v;
            while parent[current as usize] != root {
                let next = parent[current as usize];
                parent[current as usize] = root;
                current = next;
            }
            root
        }
        for face in &self.faces {
            let Some(&first) = face.first() else {
                continue;
            };
            if first as usize >= count {
                continue;
            }
            for &v in &face[1..] {
                if (v as usize) < count {
                    let (a, b) = (find(&mut parent, first), find(&mut parent, v));
                    if a != b {
                        parent[a.max(b) as usize] = a.min(b);
                    }
                }
            }
        }
        // Component index per root, in order of each component's first face.
        let mut component = vec![u32::MAX; count];
        let mut parts: Vec<Vec<usize>> = Vec::new();
        for (f, face) in self.faces.iter().enumerate() {
            let Some(&first) = face.first().filter(|&&v| (v as usize) < count) else {
                continue;
            };
            let root = find(&mut parent, first) as usize;
            if component[root] == u32::MAX {
                component[root] = parts.len() as u32;
                parts.push(Vec::new());
            }
            parts[component[root] as usize].push(f);
        }
        // Bucket edge flags by part so each part only scans its own.
        let mut seams = vec![Vec::new(); parts.len()];
        let mut sharp = vec![Vec::new(); parts.len()];
        for (flags, buckets) in [
            (&self.attributes.seams, &mut seams),
            (&self.attributes.sharp_edges, &mut sharp),
        ] {
            for &[a, b] in flags {
                if (a as usize) < count && (b as usize) < count {
                    let root = find(&mut parent, a) as usize;
                    if let Some(bucket) = buckets.get_mut(component[root] as usize) {
                        bucket.push([a, b]);
                    }
                }
            }
        }
        let mut remap = vec![u32::MAX; count];
        parts
            .iter()
            .enumerate()
            .map(|(i, faces)| extract_faces(self, faces, &mut remap, &seams[i], &sharp[i]))
            .collect()
    }

    /// Blender's Separate Selection, geometry half: remove the selected
    /// faces from this mesh and return them as a new mesh. Both meshes keep
    /// their attributes, renumbered; vertices used only by the separated
    /// faces leave this mesh. Fails without changing the mesh when no face
    /// is selected, an index is missing, or every face is selected (the
    /// remaining mesh would be empty).
    pub fn separate_faces(&mut self, faces: &BTreeSet<usize>) -> Result<Mesh> {
        self.validate()?;
        ensure!(!faces.is_empty(), "Select faces to separate");
        ensure!(
            faces.iter().all(|&f| f < self.faces.len()),
            "Selection contains a missing face"
        );
        ensure!(
            faces.len() < self.faces.len(),
            "Cannot separate every face; the object would be left empty"
        );
        let selected: Vec<usize> = faces.iter().copied().collect();
        let mut remap = vec![u32::MAX; self.positions.len()];
        let seams: Vec<[u32; 2]> = self.attributes.seams.iter().copied().collect();
        let sharp: Vec<[u32; 2]> = self.attributes.sharp_edges.iter().copied().collect();
        let part = extract_faces(self, &selected, &mut remap, &seams, &sharp);
        let keep: Vec<bool> = (0..self.faces.len()).map(|f| !faces.contains(&f)).collect();
        let mut rest = self.clone();
        rest.faces = self
            .faces
            .iter()
            .zip(&keep)
            .filter(|(_, k)| **k)
            .map(|(face, _)| face.clone())
            .collect();
        if self.has_groups() {
            rest.groups = self
                .groups
                .iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|(g, _)| *g)
                .collect();
        }
        rest.retain_face_attributes(&keep);
        compact_after_edit(&mut rest, self, |_| false);
        part.validate()?;
        rest.validate()?;
        *self = rest;
        Ok(part)
    }

    /// Mirror the selected faces across the plane through `pivot`
    /// perpendicular to `axis` (Blender: Mesh > Mirror, or Symmetrize for a
    /// half model). Mirrored faces have their winding reversed so they stay
    /// outward. Vertices of the selected faces lying within
    /// [`MirrorOptions::merge_distance`] of the plane are moved onto it and
    /// welded to their mirror copy, so an open half model becomes a closed
    /// whole (a face lying on the plane and its mirror cancel out). Weights,
    /// UVs (optionally mirrored in U) and seam or sharp flags are copied.
    ///
    /// Uses the selected faces, or in vertex mode the faces whose vertices
    /// are all selected. Returns the mirrored faces, flushed down. Fails
    /// without changing the mesh on an empty selection, a non-finite pivot or
    /// distance, or an invalid result. When a weld happens, vertices used by
    /// no face anywhere in the mesh are removed.
    pub fn mirror_geometry(
        &mut self,
        selection: &MeshSelection,
        axis: Axis,
        pivot: Vec3,
        options: &MirrorOptions,
    ) -> Result<MeshSelection> {
        ensure!(
            pivot.is_finite() && pivot.abs().max_element() <= COORDINATE_LIMIT,
            "Mirror pivot must be finite and within the coordinate range"
        );
        ensure!(
            options.merge_distance.is_finite() && options.merge_distance >= 0.0,
            "Merge distance must be finite and not negative"
        );
        self.validate()?;
        check_selection(self, selection)?;
        let faces: BTreeSet<usize> = if selection.faces.is_empty() {
            selection.implied_faces(self, SelectMode::Vertex)
        } else {
            selection.faces.clone()
        };
        ensure!(!faces.is_empty(), "Select faces to mirror");
        let vertices: BTreeSet<u32> = faces
            .iter()
            .flat_map(|&f| self.faces[f].iter().copied())
            .collect();
        ensure_budget(
            self.positions.len() + vertices.len(),
            self.faces.len() + faces.len(),
        )?;
        let k = axis.index();
        let plane = pivot[k];
        let mut builder = MeshBuilder::from_source(self);
        let mut mirrored = vec![u32::MAX; self.positions.len()];
        let mut welds = Vec::new();
        for &v in &vertices {
            let mut p = self.positions[v as usize];
            let on_plane = (p[k] - plane).abs() <= options.merge_distance;
            p[k] = 2.0 * plane - p[k];
            ensure!(
                p.is_finite() && p.abs().max_element() <= COORDINATE_LIMIT,
                "Mirrored geometry would leave the coordinate range"
            );
            mirrored[v as usize] = builder.add_vertex(p, &[(v, 1.0)]);
            if on_plane {
                welds.push(v);
            }
        }
        let first_new = self.faces.len();
        for &f in &faces {
            let face: Vec<u32> = self.faces[f]
                .iter()
                .rev()
                .map(|&v| mirrored[v as usize])
                .collect();
            builder.add_face(face, Some(f));
        }
        let mut keep: Vec<bool> = vec![true; first_new + faces.len()];
        if !options.duplicate {
            for &f in &faces {
                keep[f] = false;
            }
        }
        builder.retain_faces(&keep);
        let mut output = builder.finish_unchecked();
        output.groups.clear();
        let kept_originals = keep[..first_new].iter().filter(|&&k| k).count();
        let new_faces: BTreeSet<usize> = (kept_originals..output.faces.len()).collect();
        if options.mirror_u {
            for map in &mut output.attributes.uv_maps {
                for &f in &new_faces {
                    for uv in &mut map.uvs[f] {
                        uv.x = 1.0 - uv.x;
                    }
                }
            }
        }
        let selected = if welds.is_empty() {
            compact_after_edit(&mut output, self, |v| vertices.contains(&v));
            output.validate()?;
            new_faces
        } else {
            let mut target: Vec<u32> = (0..output.positions.len() as u32).collect();
            for &v in &welds {
                output.positions[v as usize][k] = plane;
                target[mirrored[v as usize] as usize] = v;
            }
            let map = output.weld_vertices(&target)?;
            map.faces_from(&new_faces)
        };
        *self = output;
        Ok(MeshSelection::from_faces(selected).flush_down(self))
    }
}

/// The centre of a polygon for poking.
fn poke_centre(points: &[Vec3], mode: PokeCenter) -> Vec3 {
    let n = points.len().max(1);
    let mean = points.iter().copied().sum::<Vec3>() / n as f32;
    match mode {
        PokeCenter::Mean => mean,
        PokeCenter::Bounds => {
            let low = points
                .iter()
                .copied()
                .fold(Vec3::splat(f32::INFINITY), Vec3::min);
            let high = points
                .iter()
                .copied()
                .fold(Vec3::splat(f32::NEG_INFINITY), Vec3::max);
            (low + high) * 0.5
        }
        PokeCenter::Weighted => {
            let mut sum = Vec3::ZERO;
            let mut total = 0.0;
            for (k, &p) in points.iter().enumerate() {
                let before = points[(k + n - 1) % n];
                let after = points[(k + 1) % n];
                let weight = p.distance(before) + p.distance(after);
                sum += p * weight;
                total += weight;
            }
            if total > 0.0 { sum / total } else { mean }
        }
    }
}

/// A new mesh holding `faces` of `mesh` (in order) and the vertices they
/// use (in ascending index order), with UVs, weights, flags and groups.
/// `seams` and `sharp` list the source flags that may apply. `remap` must
/// be `u32::MAX` everywhere and is left that way.
fn extract_faces(
    mesh: &Mesh,
    faces: &[usize],
    remap: &mut [u32],
    seams: &[[u32; 2]],
    sharp: &[[u32; 2]],
) -> Mesh {
    let mut used: Vec<u32> = faces
        .iter()
        .flat_map(|&f| mesh.faces[f].iter().copied())
        .filter(|&v| (v as usize) < remap.len())
        .collect();
    used.sort_unstable();
    used.dedup();
    for (new, &old) in used.iter().enumerate() {
        remap[old as usize] = new as u32;
    }
    let mut part = Mesh::new(
        used.iter().map(|&v| mesh.positions[v as usize]).collect(),
        faces
            .iter()
            .map(|&f| mesh.faces[f].iter().map(|&v| remap[v as usize]).collect())
            .collect(),
    );
    if mesh.has_groups() {
        part.groups = faces.iter().map(|&f| mesh.groups[f]).collect();
    }
    let attributes = &mesh.attributes;
    part.attributes.active_uv_map = attributes.active_uv_map;
    if mesh.has_material_indices() {
        part.attributes.material_indices = faces.iter().map(|&f| mesh.face_material(f)).collect();
        part.compact_material_indices();
    }
    for map in &attributes.uv_maps {
        part.attributes.uv_maps.push(crate::UvMap {
            name: map.name.clone(),
            uvs: faces
                .iter()
                .map(|&f| map.uvs.get(f).cloned().unwrap_or_default())
                .collect(),
        });
    }
    for layer in &attributes.weights {
        part.attributes.weights.push(crate::WeightLayer {
            name: layer.name.clone(),
            weights: used
                .iter()
                .map(|&v| layer.weights.get(v as usize).copied().unwrap_or(0.0))
                .collect(),
        });
    }
    let renumber = |flags: &[[u32; 2]]| -> BTreeSet<[u32; 2]> {
        flags
            .iter()
            .filter_map(|&[a, b]| {
                let (a, b) = (*remap.get(a as usize)?, *remap.get(b as usize)?);
                (a != u32::MAX && b != u32::MAX).then(|| crate::edge_key(a, b))
            })
            .collect()
    };
    part.attributes.seams = renumber(seams);
    part.attributes.sharp_edges = renumber(sharp);
    part.prune_edge_flags();
    for &old in &used {
        remap[old as usize] = u32::MAX;
    }
    part
}
