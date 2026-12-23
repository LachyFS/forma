//! Merge operators, as in Blender's Merge menu (M): collapse the selected
//! vertices to one point (at their centre, at the 3D cursor, or at the first
//! or last selected vertex), collapse each connected island of the selection
//! separately, and merge by distance inside a selection.
//!
//! Every merge goes through [`Mesh::weld_vertices`], so corner UVs stay per
//! face (each face keeps the UVs it had at the merged corner), weights of the
//! merged vertices are averaged, faces that come to repeat a vertex are split
//! or dropped, and the mesh is left unchanged when the result would be
//! invalid.
//!
//! This module also holds small helpers shared by the cut and merge tools:
//! selection validation, the geometry budget and a single polygon validity
//! check.
use crate::{Mesh, MeshSelection, MeshTopology, SelectMode, Vec3};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Most vertices or faces any edit may produce (the mesh validation limit).
pub(crate) const GEOMETRY_LIMIT: usize = 2_000_000;

/// Largest coordinate magnitude a vertex may have (the mesh validation limit).
pub(crate) const COORDINATE_LIMIT: f32 = 1.0e8;

/// Where [`Mesh::merge_vertices`] places the merged vertex.
///
/// Blender equivalents: At Center, At Cursor, Collapse, At First, At Last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMode {
    /// Merge every selected vertex into one at their mean position.
    #[default]
    Center,
    /// Merge every selected vertex into one at this object-space point
    /// (Blender's 3D cursor). A single selected vertex is simply moved.
    Cursor(Vec3),
    /// Merge each connected island of selected vertices (joined by mesh edges
    /// whose both ends are selected) into one vertex at the island's mean.
    Collapse,
    /// Merge every selected vertex into this vertex, which keeps its
    /// position. The app tracks selection order and passes the vertex that
    /// was selected first; it must be part of the selection.
    First(u32),
    /// Merge every selected vertex into this vertex, which keeps its
    /// position. The app passes the vertex that was selected last (the
    /// active vertex); it must be part of the selection.
    Last(u32),
}

impl Mesh {
    /// Merge the vertices touched by `selection` (selected vertices, the ends
    /// of selected edges and the corners of selected faces) according to
    /// `mode`. Blender: Mesh > Merge (M).
    ///
    /// Corner UVs stay per face, weights are averaged over each merged group
    /// and seam or sharp flags follow the surviving edges. Faces that lose
    /// all area are removed; faces that come to visit a vertex twice are
    /// split there. Returns the surviving merged vertices, flushed in vertex
    /// mode (so edges and faces between them are selected too).
    ///
    /// Fails without changing the mesh when nothing is selected, when fewer
    /// than two vertices would merge (except [`MergeMode::Cursor`], which
    /// moves a single vertex), when a `First`/`Last` target is not selected,
    /// or when the result would be invalid (for example merging the whole
    /// mesh into a point).
    pub fn merge_vertices(
        &mut self,
        selection: &MeshSelection,
        mode: MergeMode,
    ) -> Result<MeshSelection> {
        self.validate()?;
        check_selection(self, selection)?;
        let touched = selection.touched_vertices(self);
        ensure!(!touched.is_empty(), "Select vertices to merge");
        let count = self.positions.len();
        let mut target: Vec<u32> = (0..count as u32).collect();
        let mut edited = self.clone();
        let mut survivors = BTreeSet::new();
        match mode {
            MergeMode::Collapse => {
                let islands = vertex_islands(self, &touched);
                ensure!(
                    islands.iter().any(|island| island.len() >= 2),
                    "Select connected vertices to collapse"
                );
                for island in islands {
                    let Some(&root) = island.first() else {
                        continue;
                    };
                    survivors.insert(root);
                    if island.len() < 2 {
                        continue;
                    }
                    edited.positions[root as usize] = mean_position(self, &island);
                    for &v in &island {
                        target[v as usize] = root;
                    }
                }
            }
            MergeMode::Center | MergeMode::Cursor(_) | MergeMode::First(_) | MergeMode::Last(_) => {
                let (root, point) = match mode {
                    MergeMode::First(v) | MergeMode::Last(v) => {
                        ensure!(
                            touched.contains(&v),
                            "The merge target must be one of the selected vertices"
                        );
                        (v, self.positions[v as usize])
                    }
                    MergeMode::Cursor(point) => {
                        ensure!(
                            point.is_finite() && point.abs().max_element() <= COORDINATE_LIMIT,
                            "The merge point must be finite and within the coordinate range"
                        );
                        (*touched.first().unwrap_or(&0), point)
                    }
                    _ => {
                        let members: Vec<u32> = touched.iter().copied().collect();
                        (members[0], mean_position(self, &members))
                    }
                };
                if !matches!(mode, MergeMode::Cursor(_)) {
                    ensure!(touched.len() >= 2, "Select at least two vertices to merge");
                }
                edited.positions[root as usize] = point;
                for &v in &touched {
                    target[v as usize] = root;
                }
                survivors.insert(root);
            }
        }
        let map = edited.weld_vertices(&target)?;
        let survivors: BTreeSet<u32> = survivors.iter().filter_map(|&v| map.vertex(v)).collect();
        *self = edited;
        Ok(MeshSelection::from_vertices(survivors).flush(self, SelectMode::Vertex))
    }

    /// Merge by Distance restricted to the vertices touched by `selection`
    /// (Blender: Mesh > Clean Up > Merge by Distance, which acts on the
    /// selection). Vertices closer than `distance` merge into the
    /// lowest-index vertex of their cluster, which keeps its position.
    ///
    /// Returns the surviving selected vertices (flushed in vertex mode) and
    /// how many vertices were removed. Nothing merging is not an error: the
    /// count is zero and the mesh is unchanged. Fails without changing the
    /// mesh on an empty or invalid selection, a negative or non-finite
    /// distance, or an invalid result.
    pub fn merge_by_distance_selected(
        &mut self,
        selection: &MeshSelection,
        distance: f32,
    ) -> Result<(MeshSelection, usize)> {
        self.validate()?;
        check_selection(self, selection)?;
        let touched = selection.touched_vertices(self);
        ensure!(!touched.is_empty(), "Select vertices to merge by distance");
        let (removed, map) = self.merge_by_distance(Some(&touched), distance)?;
        let survivors: BTreeSet<u32> = touched.iter().filter_map(|&v| map.vertex(v)).collect();
        Ok((
            MeshSelection::from_vertices(survivors).flush(self, SelectMode::Vertex),
            removed,
        ))
    }
}

/// Mean position of `vertices`, accumulated in double precision.
fn mean_position(mesh: &Mesh, vertices: &[u32]) -> Vec3 {
    let sum = vertices
        .iter()
        .map(|&v| mesh.positions[v as usize].as_dvec3())
        .sum::<glam::DVec3>();
    (sum / vertices.len().max(1) as f64).as_vec3()
}

/// Connected islands of `vertices` through mesh edges whose both ends are in
/// the set. Each island is sorted; islands are ordered by their lowest vertex.
fn vertex_islands(mesh: &Mesh, vertices: &BTreeSet<u32>) -> Vec<Vec<u32>> {
    let topology = MeshTopology::new(mesh);
    let mut seen = BTreeSet::new();
    let mut islands = Vec::new();
    for &seed in vertices {
        if !seen.insert(seed) {
            continue;
        }
        let mut island = vec![seed];
        let mut stack = vec![seed];
        while let Some(v) = stack.pop() {
            for other in topology.vertex_neighbors(v) {
                if vertices.contains(&other) && seen.insert(other) {
                    island.push(other);
                    stack.push(other);
                }
            }
        }
        island.sort_unstable();
        islands.push(island);
    }
    islands
}

/// Reject selections that reference missing vertices, faces or edges.
pub(crate) fn check_selection(mesh: &Mesh, selection: &MeshSelection) -> Result<()> {
    let count = mesh.positions.len() as u32;
    ensure!(
        selection.vertices.iter().all(|&v| v < count),
        "Selection contains a missing vertex"
    );
    ensure!(
        selection.faces.iter().all(|&f| f < mesh.faces.len()),
        "Selection contains a missing face"
    );
    if !selection.edges.is_empty() {
        let topology = MeshTopology::new(mesh);
        ensure!(
            selection.edges.iter().all(|&[a, b]| a != b
                && a < count
                && b < count
                && topology.find_edge(a, b).is_some()),
            "Selection contains an edge that is not part of the mesh"
        );
    }
    Ok(())
}

/// Reject an edit whose output would exceed the mesh size limits.
pub(crate) fn ensure_budget(vertices: usize, faces: usize) -> Result<()> {
    ensure!(
        vertices <= GEOMETRY_LIMIT && faces <= GEOMETRY_LIMIT,
        "The result would exceed the two million vertex/face limit"
    );
    Ok(())
}

/// Whether `polygon` (vertex indices into `positions`) is a face
/// [`Mesh::validate`] accepts on its own: 3 to 4096 distinct vertices, non-zero
/// area, simple (no crossing or touching edges) and triangulable.
pub(crate) fn valid_polygon(positions: &[Vec3], polygon: &[u32]) -> bool {
    if !(3..=4096).contains(&polygon.len())
        || polygon.iter().any(|&v| v as usize >= positions.len())
    {
        return false;
    }
    let mut sorted = polygon.to_vec();
    sorted.sort_unstable();
    if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
        return false;
    }
    let points: Vec<Vec3> = polygon.iter().map(|&v| positions[v as usize]).collect();
    let face: Vec<u32> = (0..polygon.len() as u32).collect();
    Mesh::new(points, vec![face]).validate().is_ok()
}

/// Remove vertices that the edit left unused, but keep vertices that were
/// already loose in `source` unless `drop` says otherwise. Returns the new
/// index of each old vertex (`u32::MAX` when removed).
pub(crate) fn compact_after_edit(
    mesh: &mut Mesh,
    source: &Mesh,
    drop: impl Fn(u32) -> bool,
) -> Vec<u32> {
    let mut used_before = vec![false; source.positions.len()];
    for face in &source.faces {
        for &v in face {
            if let Some(slot) = used_before.get_mut(v as usize) {
                *slot = true;
            }
        }
    }
    let mut keep = vec![false; mesh.positions.len()];
    for face in &mesh.faces {
        for &v in face {
            if let Some(slot) = keep.get_mut(v as usize) {
                *slot = true;
            }
        }
    }
    for (v, slot) in keep.iter_mut().enumerate() {
        if !*slot && v < used_before.len() && !used_before[v] && !drop(v as u32) {
            *slot = true;
        }
    }
    mesh.compact_vertices(&keep)
}
