//! Dissolve operators, as in Blender's Mesh > Delete > Dissolve menu:
//! dissolve vertices, edges and faces, and Limited Dissolve.
//!
//! All four share one engine that joins neighbouring faces across manifold
//! edges, like Blender's face join. Each join merges the two face loops along
//! the maximal run of edges they share and is refused when the result would
//! not be a single simple loop: when the two faces touch anywhere else (the
//! merged loop would visit a vertex twice), share two separate runs (the
//! union would enclose a hole), have inconsistent winding, or would exceed
//! 4096 corners. Refused joins are retried after the other joins, so the
//! order in which edges are listed matters little. Vertices are then removed
//! from the merged loops where requested and possible (only where exactly
//! two edges remain), and every changed polygon is validated on its own. A
//! region whose polygon would be invalid (for example a non-planar merge
//! that folds over when projected) is left as it was and the operation is
//! retried without it.
//!
//! Corner attributes are carried from the source corners: each corner of a
//! merged polygon keeps the UVs it had in one of the faces it came from.
//! Weights are per vertex and unchanged. Seam and sharp flags vanish with the
//! dissolved edges; when a vertex between two flagged edges is removed, the
//! joined edge keeps the flags both had.
use crate::merge_ops::{check_selection, compact_after_edit, valid_polygon};
use crate::{
    CornerSource, Mesh, MeshBuilder, MeshSelection, MeshTopology, attributes::edge_key,
    mesh::polygon_normal, topology::FxHashMap,
};
use anyhow::{Result, ensure};
use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Passes over refused joins before giving up on them.
const JOIN_PASSES: usize = 16;
/// Attempts to find a result after excluding regions that came out invalid.
const SOLVE_ATTEMPTS: usize = 8;
/// Most corners a merged polygon may have (the mesh validation limit).
const MAX_POLYGON: usize = 4096;
/// Limited Dissolve never merges a face that would turn further than this,
/// 80 degrees, from the merged polygon or from the axis it is drawn along (see
/// `Mesh::validate`): near 90 it would stand on edge there and fold the
/// outline over itself.
const MAX_TURN: f64 = 4.0 * std::f64::consts::PI / 9.0;
/// Blender's default Limited Dissolve angle: five degrees.
const DEFAULT_ANGLE_LIMIT: f32 = 5.0 * std::f32::consts::PI / 180.0;

/// Options for [`Mesh::dissolve_vertices`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DissolveVerticesOptions {
    /// Blender's Face Split: instead of merging every face around a dissolved
    /// vertex into one polygon, cut off what remains of each surrounding face
    /// and connect the vertex's former neighbours into a centre polygon, so
    /// the surrounding geometry keeps its shape. Applies to vertices whose
    /// surrounding faces are not also merged by another dissolved vertex.
    /// Default `false`.
    pub face_split: bool,
}

/// Options for [`Mesh::dissolve_edges`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DissolveEdgesOptions {
    /// Blender's Dissolve Vertices: also remove the ends of dissolved edges
    /// that are left with exactly two edges. Default `true`.
    pub dissolve_vertices: bool,
}

impl Default for DissolveEdgesOptions {
    fn default() -> Self {
        Self {
            dissolve_vertices: true,
        }
    }
}

/// Options for [`Mesh::dissolve_faces`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DissolveFacesOptions {
    /// Blender's Dissolve Vertices: also remove vertices of the merged
    /// boundary that lost an edge and are left with exactly two edges.
    /// Default `false`.
    pub dissolve_vertices: bool,
}

/// Options for [`Mesh::limited_dissolve`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimitedDissolveOptions {
    /// Largest angle, in radians, between the normals of two face regions
    /// that still merge, and largest bend at a two-edge vertex that is still
    /// removed. 0 to pi. Default five degrees, as in Blender.
    pub angle_limit: f32,
    /// Do not merge across, or remove vertices along, UV seams. Default `false`.
    pub delimit_seams: bool,
    /// Do not merge across, or remove vertices along, sharp edges. Default `false`.
    pub delimit_sharp: bool,
    /// Do not merge across edges where the UVs of the two faces differ (UV
    /// island borders), so UV layouts stay intact. Default `false`.
    pub delimit_uvs: bool,
}

impl Default for LimitedDissolveOptions {
    fn default() -> Self {
        Self {
            angle_limit: DEFAULT_ANGLE_LIMIT,
            delimit_seams: false,
            delimit_sharp: false,
            delimit_uvs: false,
        }
    }
}

/// What a dissolve did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DissolveReport {
    /// The faces that were merged, split or lost a vertex, flushed down to
    /// their edges and vertices.
    pub selection: MeshSelection,
    /// Net number of faces removed (input faces minus output faces; zero
    /// when Face Split created more faces than it merged).
    pub faces_removed: usize,
    /// Number of vertices removed.
    pub vertices_removed: usize,
    /// Requested elements (vertices, edges or face regions) left in place
    /// because dissolving them would create a hole, a non-manifold or
    /// self-touching polygon, or an invalid face.
    pub skipped: usize,
}

impl Mesh {
    /// Remove each selected vertex (the vertices touched by `selection`),
    /// merging the faces around it into one polygon. Blender: Dissolve
    /// Vertices.
    ///
    /// A vertex with only two edges just joins them (its faces lose a corner;
    /// a triangle cannot lose one, so such a vertex is skipped). A boundary
    /// vertex merges its fan and is removed from the merged boundary. Loose
    /// selected vertices are deleted. Vertices on non-manifold edges, and
    /// vertices whose merge would create a hole or an invalid polygon, are
    /// left untouched (with their faces) and counted in
    /// [`DissolveReport::skipped`]. See [`DissolveVerticesOptions::face_split`].
    ///
    /// Fails without changing the mesh when nothing is selected or nothing
    /// can be dissolved.
    pub fn dissolve_vertices(
        &mut self,
        selection: &MeshSelection,
        options: &DissolveVerticesOptions,
    ) -> Result<DissolveReport> {
        self.validate()?;
        check_selection(self, selection)?;
        let selected = selection.touched_vertices(self);
        ensure!(!selected.is_empty(), "Select vertices to dissolve");
        let topology = MeshTopology::new(self);
        let mut candidates = BTreeSet::new();
        let mut loose = BTreeSet::new();
        let mut non_manifold = 0;
        let mut requested: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
        for &v in &selected {
            let edges = topology.vertex_edges(v);
            if topology.vertex_corners(v).is_empty() {
                loose.insert(v);
                continue;
            }
            if edges
                .iter()
                .any(|&e| topology.edge_face_count(e as usize) > 2)
            {
                non_manifold += 1;
                continue;
            }
            candidates.insert(v);
            if edges.len() > 2 {
                for &e in edges {
                    if topology.edge_face_count(e as usize) == 2 {
                        requested.entry(e as usize).or_default().push(v);
                    }
                }
            }
        }
        let plan = Plan {
            joins: requested.keys().copied().collect(),
            removals: candidates.iter().copied().collect(),
            split: if options.face_split {
                candidates.clone()
            } else {
                BTreeSet::new()
            },
            ..Plan::default()
        };
        let execution = solve(self, &topology, &plan, |execution, edges, vertices| {
            // A vertex that could not be fully dissolved keeps its faces:
            // drop its joins unless another dissolving vertex needs them.
            for &v in &execution.kept {
                if !vertices.insert(v) {
                    continue;
                }
                for &e in topology.vertex_edges(v) {
                    let needed = requested
                        .get(&(e as usize))
                        .is_some_and(|users| users.iter().any(|u| !vertices.contains(u)));
                    if !needed {
                        edges.insert(e as usize);
                    }
                }
            }
        })?;
        let (output, changed, map) = build(self, &execution, |v| loose.contains(&v))?;
        let survived = candidates
            .iter()
            .filter(|&&v| map.get(v as usize).is_some_and(|&m| m != u32::MAX))
            .count();
        let dissolved = candidates.len() - survived + loose.len();
        ensure!(
            dissolved > 0,
            "The selected vertices cannot be dissolved without creating holes or invalid faces"
        );
        Ok(commit(self, output, changed, survived + non_manifold))
    }

    /// Merge the two faces on either side of each selected edge (selected
    /// edges plus the edges of selected faces). Blender: Dissolve Edges.
    ///
    /// Boundary edges are ignored. Non-manifold edges and edges whose merge
    /// would create a hole or an invalid polygon are left in place and
    /// counted in [`DissolveReport::skipped`]. Vertices inside a merged
    /// region disappear; with [`DissolveEdgesOptions::dissolve_vertices`] the
    /// ends of dissolved edges left with two edges are removed too.
    ///
    /// Fails without changing the mesh when no selected edge can be
    /// dissolved.
    pub fn dissolve_edges(
        &mut self,
        selection: &MeshSelection,
        options: &DissolveEdgesOptions,
    ) -> Result<DissolveReport> {
        self.validate()?;
        check_selection(self, selection)?;
        let topology = MeshTopology::new(self);
        let requested = selection.touched_edges(self);
        ensure!(!requested.is_empty(), "Select edges to dissolve");
        let mut joins = Vec::new();
        let mut skipped = 0;
        for &[a, b] in &requested {
            let Some(edge) = topology.find_edge(a, b) else {
                continue;
            };
            match topology.edge_face_count(edge) {
                2 => joins.push(edge),
                1 => {}
                _ => skipped += 1,
            }
        }
        ensure!(
            !joins.is_empty(),
            "Select edges between two faces; boundary and non-manifold edges cannot be dissolved"
        );
        let removals = if options.dissolve_vertices {
            endpoints(&topology, &joins)
        } else {
            Vec::new()
        };
        let plan = Plan {
            joins,
            removals,
            ..Plan::default()
        };
        let execution = solve(self, &topology, &plan, |_, _, _| {})?;
        let refused = execution.rejected.len() + execution.excluded_joins;
        skipped += refused;
        ensure!(
            refused < plan.joins.len(),
            "The selected edges cannot be dissolved without creating holes or invalid faces"
        );
        let (output, changed, _) = build(self, &execution, |_| false)?;
        Ok(commit(self, output, changed, skipped))
    }

    /// Merge each connected region of selected faces into one polygon.
    /// Blender: Dissolve Faces.
    ///
    /// Regions are joined through manifold edges with consistent winding. A
    /// region whose outline is not one simple loop (it surrounds a hole or
    /// touches itself at a vertex), or whose merged polygon would be invalid,
    /// is left unchanged and counted in [`DissolveReport::skipped`]. Single
    /// faces are unchanged. With [`DissolveFacesOptions::dissolve_vertices`]
    /// outline vertices that lost an edge and keep two are removed.
    ///
    /// Fails without changing the mesh when no two selected faces are
    /// adjacent or every region is rejected.
    pub fn dissolve_faces(
        &mut self,
        selection: &MeshSelection,
        options: &DissolveFacesOptions,
    ) -> Result<DissolveReport> {
        self.validate()?;
        check_selection(self, selection)?;
        ensure!(!selection.faces.is_empty(), "Select faces to dissolve");
        let topology = MeshTopology::new(self);
        let (regions, joins) = face_regions(&topology, &selection.faces);
        ensure!(
            !regions.is_empty(),
            "Select two or more adjacent faces to dissolve"
        );
        let removals = if options.dissolve_vertices {
            endpoints(&topology, &joins)
        } else {
            Vec::new()
        };
        let plan = Plan {
            joins,
            removals,
            ..Plan::default()
        };
        let execution = solve(self, &topology, &plan, |execution, edges, _| {
            for (faces, region_edges) in &regions {
                let root = execution.roots[faces[0]];
                if faces.iter().any(|&f| execution.roots[f] != root) {
                    edges.extend(region_edges.iter().copied());
                }
            }
        })?;
        let failed = regions
            .iter()
            .filter(|(faces, _)| {
                let root = execution.roots[faces[0]];
                faces.iter().any(|&f| execution.roots[f] != root)
            })
            .count();
        ensure!(
            failed < regions.len(),
            "The selected faces cannot be merged: each region must have a single outline without holes"
        );
        let (output, changed, _) = build(self, &execution, |_| false)?;
        Ok(commit(self, output, changed, failed))
    }

    /// Blender's Limited Dissolve: merge neighbouring faces whose normals
    /// differ by less than [`LimitedDissolveOptions::angle_limit`], then
    /// remove vertices left with two edges that bend by less than the limit.
    /// With selected faces it merges only across edges inside the selected
    /// region; otherwise across selected edges and edges between selected
    /// vertices. Vertices touched by the selection may be removed. An empty
    /// selection means the whole mesh.
    ///
    /// Joins are tried flattest first and compare the area-weighted normals
    /// of the regions merged so far, so gently curved surfaces merge into
    /// bounded patches instead of drifting. Regions that would surround a
    /// hole stay split along one edge, and polygons that would be invalid
    /// are left unmerged. Doing nothing is not an error.
    pub fn limited_dissolve(
        &mut self,
        selection: &MeshSelection,
        options: &LimitedDissolveOptions,
    ) -> Result<DissolveReport> {
        let limit = options.angle_limit;
        ensure!(
            limit.is_finite() && (0.0..=std::f32::consts::PI).contains(&limit),
            "Angle limit must be between 0 and 180 degrees"
        );
        self.validate()?;
        check_selection(self, selection)?;
        let topology = MeshTopology::new(self);
        let limit = f64::from(limit);
        let all = selection.is_empty();
        // Face selections dissolve inside the selected region only; edge and
        // vertex selections use the selected edges and the edges between
        // selected vertices.
        let face_mode = !selection.faces.is_empty();
        let in_scope = |edge: usize| -> bool {
            if all {
                return true;
            }
            if face_mode {
                return topology
                    .edge_faces(edge)
                    .all(|f| selection.faces.contains(&f));
            }
            let [a, b] = topology.edge(edge);
            selection.edges.contains(&[a, b])
                || (selection.vertices.contains(&a) && selection.vertices.contains(&b))
        };
        let normals: Vec<DVec3> = self
            .faces
            .iter()
            .map(|face| polygon_normal(&self.positions, face).as_dvec3())
            .collect();
        let mut joins: Vec<(f64, usize)> = Vec::new();
        let mut delimited = BTreeSet::new();
        for edge in 0..topology.edge_count() {
            if topology.edge_face_count(edge) != 2 || !in_scope(edge) {
                continue;
            }
            let [a, b] = topology.edge(edge);
            if (options.delimit_seams && self.attributes.seams.contains(&[a, b]))
                || (options.delimit_sharp && self.attributes.sharp_edges.contains(&[a, b]))
                || (options.delimit_uvs && uv_border(self, &topology, edge))
            {
                delimited.insert(edge);
                continue;
            }
            let mut faces = topology.edge_faces(edge);
            let (Some(f1), Some(f2)) = (faces.next(), faces.next()) else {
                continue;
            };
            let angle = angle_between(normals[f1], normals[f2]);
            if angle < limit {
                joins.push((angle, edge));
            }
        }
        joins.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let removals: Vec<u32> = if all {
            (0..self.positions.len() as u32).collect()
        } else {
            selection.touched_vertices(self).into_iter().collect()
        };
        let plan = Plan {
            joins: joins.into_iter().map(|(_, edge)| edge).collect(),
            delimited,
            angle_limit: Some(limit),
            removals,
            straight_limit: Some(limit),
            delimit_seams: options.delimit_seams,
            delimit_sharp: options.delimit_sharp,
            ..Plan::default()
        };
        let execution = solve(self, &topology, &plan, |_, _, _| {})?;
        if execution.faces.iter().all(|face| !face.changed) {
            return Ok(DissolveReport::default());
        }
        let (output, changed, _) = build(self, &execution, |_| false)?;
        Ok(commit(self, output, changed, 0))
    }
}

/// Replace the mesh with a dissolve result and describe the change.
fn commit(mesh: &mut Mesh, output: Mesh, changed: Vec<usize>, skipped: usize) -> DissolveReport {
    let faces_removed = mesh.faces.len().saturating_sub(output.faces.len());
    let vertices_removed = mesh.positions.len().saturating_sub(output.positions.len());
    *mesh = output;
    DissolveReport {
        selection: MeshSelection::from_faces(changed).flush_down(mesh),
        faces_removed,
        vertices_removed,
        skipped,
    }
}

/// Sorted, unique endpoints of `edges`.
fn endpoints(topology: &MeshTopology, edges: &[usize]) -> Vec<u32> {
    let set: BTreeSet<u32> = edges.iter().flat_map(|&edge| topology.edge(edge)).collect();
    set.into_iter().collect()
}

/// A region of selected faces and the edges inside it, in breadth-first
/// order.
type Region = (Vec<usize>, Vec<usize>);

/// Connected regions (two or more faces) of `faces` through manifold edges
/// whose two faces are both selected, with the edges inside each region in
/// breadth-first order. Also returns all those edges in the same order.
fn face_regions(topology: &MeshTopology, faces: &BTreeSet<usize>) -> (Vec<Region>, Vec<usize>) {
    let mut seen = BTreeSet::new();
    let mut used_edges = BTreeSet::new();
    let mut regions = Vec::new();
    let mut all_edges = Vec::new();
    for &seed in faces {
        if !seen.insert(seed) {
            continue;
        }
        let mut region = vec![seed];
        let mut edges = Vec::new();
        let mut queue = std::collections::VecDeque::from([seed]);
        while let Some(face) = queue.pop_front() {
            for &edge in topology.face_edges(face) {
                let edge = edge as usize;
                if topology.edge_face_count(edge) != 2 {
                    continue;
                }
                let Some(other) = topology.edge_faces(edge).find(|&f| f != face) else {
                    continue;
                };
                if !faces.contains(&other) {
                    continue;
                }
                if used_edges.insert(edge) {
                    edges.push(edge);
                }
                if seen.insert(other) {
                    region.push(other);
                    queue.push_back(other);
                }
            }
        }
        if region.len() >= 2 {
            all_edges.extend(edges.iter().copied());
            regions.push((region, edges));
        }
    }
    (regions, all_edges)
}

/// Whether the UVs of the two faces at `edge` differ at either end.
fn uv_border(mesh: &Mesh, topology: &MeshTopology, edge: usize) -> bool {
    let corners = topology.edge_corners(edge);
    if corners.len() != 2 || mesh.attributes.uv_maps.is_empty() {
        return false;
    }
    let corner = |c: usize| (topology.corner_face(c), topology.corner_local(c));
    let (c1, c2) = (corners[0] as usize, corners[1] as usize);
    let (n1, n2) = (topology.next_corner(c1), topology.next_corner(c2));
    // c1 -> n1 runs a -> b and c2 -> n2 runs b -> a: compare a with a, b with b.
    let pairs = [(corner(c1), corner(n2)), (corner(n1), corner(c2))];
    mesh.attributes.uv_maps.iter().any(|map| {
        pairs.iter().any(|&((f1, k1), (f2, k2))| {
            let (Some(a), Some(b)) = (
                map.uvs.get(f1).and_then(|uvs| uvs.get(k1)),
                map.uvs.get(f2).and_then(|uvs| uvs.get(k2)),
            ) else {
                return true;
            };
            a.distance(*b) > 1.0e-5
        })
    })
}

fn angle_between(a: DVec3, b: DVec3) -> f64 {
    let (a, b) = (a.normalize_or_zero(), b.normalize_or_zero());
    if a == DVec3::ZERO || b == DVec3::ZERO {
        return std::f64::consts::PI;
    }
    a.dot(b).clamp(-1.0, 1.0).acos()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Join {
    Joined,
    /// The edge was already dissolved by an earlier join.
    Gone,
    Rejected,
}

/// Incremental face joining over doubly linked corner loops. Every source
/// corner is a node; a region (union of joined faces) owns one loop.
struct Joiner<'a> {
    topology: &'a MeshTopology,
    /// Edges no join may dissolve, even inside a longer shared run.
    delimited: &'a BTreeSet<usize>,
    next: Vec<u32>,
    prev: Vec<u32>,
    alive: Vec<bool>,
    /// For a node that died at the end of a shared run: the node that now
    /// carries the edge it used to start.
    carrier: Vec<u32>,
    parent: Vec<u32>,
    loop_len: Vec<u32>,
    head: Vec<u32>,
    face_count: Vec<u32>,
    normal: Vec<DVec3>,
    /// Unit normal of each source face.
    face_normal: Vec<DVec3>,
    /// The next face of the same region, in a ring.
    sibling: Vec<u32>,
    /// Per region: no face turns further than this from the region's normal,
    /// and the face that turned furthest when they were last all measured.
    spread: Vec<f64>,
    furthest: Vec<u32>,
}

impl<'a> Joiner<'a> {
    fn new(mesh: &Mesh, topology: &'a MeshTopology, delimited: &'a BTreeSet<usize>) -> Self {
        let corners = topology.corner_count();
        let faces = topology.face_count();
        let normal: Vec<DVec3> = mesh
            .faces
            .iter()
            .map(|face| polygon_normal(&mesh.positions, face).as_dvec3())
            .collect();
        Self {
            topology,
            delimited,
            next: (0..corners)
                .map(|c| topology.next_corner(c) as u32)
                .collect(),
            prev: (0..corners)
                .map(|c| topology.prev_corner(c) as u32)
                .collect(),
            alive: vec![true; corners],
            carrier: (0..corners as u32).collect(),
            parent: (0..faces as u32).collect(),
            loop_len: (0..faces).map(|f| topology.face_size(f) as u32).collect(),
            head: (0..faces)
                .map(|f| topology.corner_offset(f) as u32)
                .collect(),
            face_count: vec![1; faces],
            face_normal: normal.iter().map(|n| n.normalize_or_zero()).collect(),
            normal,
            sibling: (0..faces as u32).collect(),
            spread: vec![0.0; faces],
            furthest: (0..faces as u32).collect(),
        }
    }

    /// How far the faces of regions `r1` and `r2` would turn from the normal
    /// of their union, and the face that turns furthest; `None` when that is
    /// too far to stay flat ([`MAX_TURN`]).
    fn turn(&self, r1: usize, r2: usize) -> Option<(f64, u32)> {
        let merged = (self.normal[r1] + self.normal[r2]).normalize_or_zero();
        let axis = DVec3::AXES[merged.abs().max_position()];
        let axis = axis * merged.dot(axis).signum();
        let regions = [r1, r2];
        // Usually a bound is enough: a region's faces turn no further than its
        // own normal does, on top of what they had.
        let bounds = regions.map(|r| self.spread[r] + angle_between(merged, self.normal[r]));
        let wider = usize::from(bounds[1] > bounds[0]);
        if bounds[wider] + angle_between(merged, axis) <= MAX_TURN {
            return Some((bounds[wider], self.furthest[regions[wider]]));
        }
        let limit = MAX_TURN.cos();
        let cosine = |face: u32| merged.dot(self.face_normal[face as usize]);
        let folds =
            |face: u32| cosine(face) < limit || axis.dot(self.face_normal[face as usize]) < limit;
        if regions.iter().any(|&r| folds(self.furthest[r])) {
            return None;
        }
        let mut worst = (f64::INFINITY, 0);
        for region in regions {
            let mut face = region as u32;
            loop {
                if folds(face) {
                    return None;
                }
                let value = cosine(face);
                if value < worst.0 {
                    worst = (value, face);
                }
                face = self.sibling[face as usize];
                if face as usize == region {
                    break;
                }
            }
        }
        Some((worst.0.clamp(-1.0, 1.0).acos(), worst.1))
    }

    /// Whether the run of edges from node `start` to node `end` holds one that
    /// must stay.
    fn is_delimited(&self, start: u32, end: u32) -> bool {
        if self.delimited.is_empty() {
            return false;
        }
        let mut node = start;
        while node != end {
            let next = self.next[node as usize];
            let edge = self
                .topology
                .find_edge(self.vertex(node), self.vertex(next));
            if edge.is_some_and(|edge| self.delimited.contains(&edge)) {
                return true;
            }
            node = next;
        }
        false
    }

    fn find(&mut self, face: usize) -> usize {
        let mut root = face;
        while self.parent[root] as usize != root {
            root = self.parent[root] as usize;
        }
        let mut current = face;
        while self.parent[current] as usize != root {
            let next = self.parent[current] as usize;
            self.parent[current] = root as u32;
            current = next;
        }
        root
    }

    fn vertex(&self, corner: u32) -> u32 {
        self.topology.corner_vertex(corner as usize)
    }

    fn root_of(&mut self, corner: u32) -> usize {
        let face = self.topology.corner_face(corner as usize);
        self.find(face)
    }

    /// Join the regions on either side of `edge`. With `angle_limit`, only
    /// when their area-weighted normals are closer than the limit.
    fn join(&mut self, edge: usize, angle_limit: Option<f64>) -> Join {
        let corners = self.topology.edge_corners(edge);
        if corners.len() != 2 {
            return Join::Rejected;
        }
        let (c1, c2) = (corners[0], corners[1]);
        let a = self.vertex(c1);
        let b = self.vertex(self.topology.next_corner(c1 as usize) as u32);
        if self.vertex(c2) != b {
            // Both faces run the edge the same way: inconsistent winding.
            return Join::Rejected;
        }
        // The live nodes that now start the two half-edges, if they survive.
        let (Some(c1), Some(c2)) = (self.carrier_of(c1), self.carrier_of(c2)) else {
            return Join::Gone;
        };
        if self.vertex(self.next[c1 as usize]) != b || self.vertex(self.next[c2 as usize]) != a {
            return Join::Gone;
        }
        let (r1, r2) = (self.root_of(c1), self.root_of(c2));
        if r1 == r2 {
            return Join::Rejected;
        }
        if let Some(limit) = angle_limit
            && angle_between(self.normal[r1], self.normal[r2]) >= limit
        {
            return Join::Rejected;
        }
        let mut turn = (0.0, r1 as u32);
        if angle_limit.is_some() {
            match self.turn(r1, r2) {
                Some(found) => turn = found,
                None => return Join::Rejected,
            }
        }
        let (len1, len2) = (self.loop_len[r1] as usize, self.loop_len[r2] as usize);
        let bound = len1.min(len2);
        // The shared run: s1..e1 forward in region 1, s2..e2 forward in
        // region 2 (the same vertices in reverse).
        let (mut s1, mut e1, mut s2, mut e2) =
            (c1, self.next[c1 as usize], c2, self.next[c2 as usize]);
        let mut k = 1;
        while k + 1 < bound
            && self.vertex(self.next[e1 as usize]) == self.vertex(self.prev[s2 as usize])
        {
            e1 = self.next[e1 as usize];
            s2 = self.prev[s2 as usize];
            k += 1;
        }
        while k + 1 < bound
            && self.vertex(self.prev[s1 as usize]) == self.vertex(self.next[e2 as usize])
        {
            s1 = self.prev[s1 as usize];
            e2 = self.next[e2 as usize];
            k += 1;
        }
        if self.vertex(self.next[e1 as usize]) == self.vertex(self.prev[s2 as usize])
            || self.vertex(self.prev[s1 as usize]) == self.vertex(self.next[e2 as usize])
        {
            // One loop is entirely shared: the union would have no outline.
            return Join::Rejected;
        }
        if self.is_delimited(s1, e1) {
            return Join::Rejected;
        }
        let merged = len1 + len2 - 2 * k;
        if !(3..=MAX_POLYGON).contains(&merged) {
            return Join::Rejected;
        }
        // The two loops may share no vertex outside the run; walk the
        // shorter remainder and look for its vertices in the other region.
        let (rest1, rest2) = (len1 - k - 1, len2 - k - 1);
        let (start, count, other) = if rest1 <= rest2 {
            (self.next[e1 as usize], rest1, r2)
        } else {
            (self.next[e2 as usize], rest2, r1)
        };
        let mut node = start;
        for _ in 0..count {
            let v = self.vertex(node);
            for &c in self.topology.vertex_corners(v) {
                if self.alive[c as usize] && self.root_of(c) == other {
                    return Join::Rejected;
                }
            }
            node = self.next[node as usize];
        }
        let (q1, q2) = (self.next[e1 as usize], self.next[e2 as usize]);
        self.kill_run(s1, e1, k);
        self.kill_run(s2, e2, k);
        // e1 (vertex B) and e2 (vertex A) die, but the edges they started
        // (B -> q1 and A -> q2) survive, now started by s2 and s1.
        self.carrier[e1 as usize] = s2;
        self.carrier[e2 as usize] = s1;
        self.next[s1 as usize] = q2;
        self.prev[q2 as usize] = s1;
        self.next[s2 as usize] = q1;
        self.prev[q1 as usize] = s2;
        let (root, child) = if self.face_count[r1] >= self.face_count[r2] {
            (r1, r2)
        } else {
            (r2, r1)
        };
        self.parent[child] = root as u32;
        self.loop_len[root] = merged as u32;
        self.head[root] = s1;
        self.face_count[root] += self.face_count[child];
        self.normal[root] = self.normal[r1] + self.normal[r2];
        self.sibling.swap(r1, r2);
        (self.spread[root], self.furthest[root]) = turn;
        Join::Joined
    }

    /// The live node that starts the half-edge source corner `corner`
    /// started, or `None` when that half-edge was dissolved.
    fn carrier_of(&mut self, corner: u32) -> Option<u32> {
        let mut node = corner;
        for _ in 0..self.alive.len() {
            if self.alive[node as usize] {
                let carrier = node;
                // Compress the path so repeated lookups stay short.
                let mut current = corner;
                while current != carrier {
                    let next = self.carrier[current as usize];
                    self.carrier[current as usize] = carrier;
                    current = next;
                }
                return Some(carrier);
            }
            let next = self.carrier[node as usize];
            if next == node {
                return None;
            }
            node = next;
        }
        None
    }

    /// Mark the `count` nodes after `start` (up to and including `end`) dead.
    fn kill_run(&mut self, start: u32, end: u32, count: usize) {
        let mut node = self.next[start as usize];
        for _ in 0..count {
            self.alive[node as usize] = false;
            if node == end {
                break;
            }
            node = self.next[node as usize];
        }
    }

    /// The corners of a region's loop, from its head.
    fn walk(&self, root: usize) -> Vec<u32> {
        let mut corners = Vec::with_capacity(self.loop_len[root] as usize);
        let mut node = self.head[root];
        for _ in 0..self.loop_len[root] {
            corners.push(node);
            node = self.next[node as usize];
        }
        corners
    }
}

/// Join `edges` in order, retrying refused joins while others succeed.
/// Returns the edges that were finally refused.
fn run_joins(joiner: &mut Joiner, edges: &[usize], angle_limit: Option<f64>) -> Vec<usize> {
    let mut pending = edges.to_vec();
    for _ in 0..JOIN_PASSES {
        let mut progress = false;
        let mut refused = Vec::new();
        for &edge in &pending {
            match joiner.join(edge, angle_limit) {
                Join::Joined => progress = true,
                Join::Gone => {}
                Join::Rejected => refused.push(edge),
            }
        }
        pending = refused;
        if !progress || pending.is_empty() {
            break;
        }
    }
    pending
}

/// What to dissolve.
#[derive(Default)]
struct Plan {
    /// Manifold edges to join across, in order.
    joins: Vec<usize>,
    /// Edges that stay, even where they lie inside a join's shared run.
    delimited: BTreeSet<usize>,
    /// Only join regions whose normals are within this angle.
    angle_limit: Option<f64>,
    /// Vertices to remove where they are left with exactly two edges.
    removals: Vec<u32>,
    /// Only remove vertices whose two edges bend less than this angle.
    straight_limit: Option<f64>,
    /// Keep vertices whose two edges differ in seam or sharp flags.
    delimit_seams: bool,
    delimit_sharp: bool,
    /// Dissolved vertices whose surrounding faces split off their corners.
    split: BTreeSet<u32>,
}

/// One polygon of the result.
struct OutFace {
    vertices: Vec<u32>,
    corners: Vec<(usize, usize)>,
    origin: usize,
    root: usize,
    changed: bool,
    /// Vertices removed from this polygon.
    removed: Vec<u32>,
}

/// The result of one attempt.
struct Execution {
    faces: Vec<OutFace>,
    /// Joins that were refused.
    rejected: Vec<usize>,
    /// Planned joins left out because their region came out invalid.
    excluded_joins: usize,
    /// Removal candidates still present with more than two edges, or whose
    /// removal would have made an invalid polygon.
    kept: Vec<u32>,
    /// Region root of each source face.
    roots: Vec<usize>,
    seams: BTreeSet<[u32; 2]>,
    sharp: BTreeSet<[u32; 2]>,
}

/// Run `plan`, excluding regions that come out invalid, and let `review`
/// exclude more joins or vertices (for all-or-nothing rules). Fails when no
/// valid result is found within a few attempts, except for a limited dissolve
/// (one with an `angle_limit`), which leaves the faces of such regions alone
/// for good and at worst changes nothing.
fn solve(
    mesh: &Mesh,
    topology: &MeshTopology,
    plan: &Plan,
    mut review: impl FnMut(&Execution, &mut BTreeSet<usize>, &mut BTreeSet<u32>),
) -> Result<Execution> {
    let mut excluded_edges = BTreeSet::new();
    let mut excluded_vertices = BTreeSet::new();
    let limited = plan.angle_limit.is_some();
    for _ in 0..SOLVE_ATTEMPTS {
        let execution = execute(mesh, topology, plan, &excluded_edges, &excluded_vertices);
        let before = (excluded_edges.len(), excluded_vertices.len());
        let mut invalid = false;
        for face in execution.faces.iter().filter(|face| face.changed) {
            if valid_polygon(&mesh.positions, &face.vertices) {
                continue;
            }
            invalid = true;
            if !face.removed.is_empty() {
                excluded_vertices.extend(face.removed.iter().copied());
            } else {
                for &edge in &plan.joins {
                    let mut faces = topology.edge_faces(edge);
                    // The freed faces of a limited dissolve would otherwise
                    // merge with their neighbours into new invalid regions.
                    let excluded = if limited {
                        faces.any(|f| execution.roots[f] == face.root)
                    } else {
                        faces.all(|f| execution.roots[f] == face.root)
                    };
                    if excluded {
                        excluded_edges.insert(edge);
                    }
                }
            }
        }
        if !invalid {
            review(&execution, &mut excluded_edges, &mut excluded_vertices);
        }
        if (excluded_edges.len(), excluded_vertices.len()) == before {
            return Ok(execution);
        }
    }
    ensure!(
        limited,
        "Dissolve could not find a valid result for this selection"
    );
    let nothing = Plan::default();
    Ok(execute(
        mesh,
        topology,
        &nothing,
        &excluded_edges,
        &excluded_vertices,
    ))
}

fn execute(
    mesh: &Mesh,
    topology: &MeshTopology,
    plan: &Plan,
    excluded_edges: &BTreeSet<usize>,
    excluded_vertices: &BTreeSet<u32>,
) -> Execution {
    let mut joiner = Joiner::new(mesh, topology, &plan.delimited);
    let joins: Vec<usize> = plan
        .joins
        .iter()
        .copied()
        .filter(|edge| !excluded_edges.contains(edge))
        .collect();
    let rejected = run_joins(&mut joiner, &joins, plan.angle_limit);

    // Extract one loop per region, ordered by the region's lowest face.
    let face_total = mesh.faces.len();
    let mut roots = vec![0; face_total];
    let mut emitted = vec![usize::MAX; face_total];
    let mut faces: Vec<OutFace> = Vec::new();
    for (face, slot) in roots.iter_mut().enumerate() {
        let root = joiner.find(face);
        *slot = root;
        if emitted[root] != usize::MAX {
            continue;
        }
        emitted[root] = faces.len();
        let changed = joiner.face_count[root] > 1;
        let corners: Vec<(usize, usize)> = if changed {
            joiner
                .walk(root)
                .into_iter()
                .map(|c| {
                    (
                        topology.corner_face(c as usize),
                        topology.corner_local(c as usize),
                    )
                })
                .collect()
        } else {
            (0..mesh.faces[face].len()).map(|k| (face, k)).collect()
        };
        let vertices = corners.iter().map(|&(f, k)| mesh.faces[f][k]).collect();
        faces.push(OutFace {
            vertices,
            corners,
            origin: face,
            root,
            changed,
            removed: Vec::new(),
        });
    }

    // Remove vertices left with two edges.
    let mut editor = LoopEditor::new(&faces, &plan.removals);
    let mut seams = mesh.attributes.seams.clone();
    let mut sharp = mesh.attributes.sharp_edges.clone();
    let mut kept = Vec::new();
    let mut gone = BTreeSet::new();
    for &v in &plan.removals {
        if excluded_vertices.contains(&v) || !editor.present(v) {
            if !editor.present(v) {
                gone.insert(v);
            }
            continue;
        }
        let removed = editor.remove(v, |u, w| {
            let flagged = |set: &BTreeSet<[u32; 2]>, a: u32, b: u32| set.contains(&edge_key(a, b));
            if (plan.delimit_seams && flagged(&seams, u, v) != flagged(&seams, v, w))
                || (plan.delimit_sharp && flagged(&sharp, u, v) != flagged(&sharp, v, w))
            {
                return false;
            }
            plan.straight_limit.is_none_or(|limit| {
                let p = |x: u32| mesh.positions[x as usize].as_dvec3();
                angle_between(p(v) - p(u), p(w) - p(v)) < limit
            })
        });
        match removed {
            Some((u, w)) => {
                gone.insert(v);
                for set in [&mut seams, &mut sharp] {
                    if set.contains(&edge_key(u, v)) && set.contains(&edge_key(v, w)) {
                        set.insert(edge_key(u, w));
                    }
                }
            }
            None => kept.push(v),
        }
    }
    editor.apply(&mut faces);

    // Face split around dissolved vertices whose region is exactly their fan.
    if !plan.split.is_empty() {
        let mut replaced: BTreeMap<usize, Vec<OutFace>> = BTreeMap::new();
        for &v in &plan.split {
            if !gone.contains(&v) {
                continue;
            }
            let mut fan = topology.vertex_faces(v);
            let Some(first) = fan.next() else {
                continue;
            };
            let root = roots[first];
            if topology.vertex_faces(v).any(|f| roots[f] != root)
                || joiner.face_count[root] as usize != topology.vertex_corners(v).len()
            {
                continue;
            }
            let index = emitted[root];
            if replaced.contains_key(&index) {
                continue;
            }
            let neighbours: BTreeSet<u32> = topology.vertex_neighbors(v).collect();
            if let Some(pieces) = split_off_corners(mesh, &faces[index], &neighbours, &editor.edges)
            {
                replaced.insert(index, pieces);
            }
        }
        if !replaced.is_empty() {
            let mut expanded = Vec::with_capacity(faces.len() + replaced.len() * 4);
            for (index, face) in faces.into_iter().enumerate() {
                match replaced.remove(&index) {
                    Some(pieces) => expanded.extend(pieces),
                    None => expanded.push(face),
                }
            }
            faces = expanded;
        }
    }

    Execution {
        faces,
        rejected,
        excluded_joins: plan.joins.len() - joins.len(),
        kept,
        roots,
        seams,
        sharp,
    }
}

/// Split a merged polygon at the former neighbours of a dissolved vertex:
/// one piece per stretch of outline between consecutive neighbours (when it
/// has a corner of its own) and a centre polygon through the neighbours.
fn split_off_corners(
    mesh: &Mesh,
    face: &OutFace,
    neighbours: &BTreeSet<u32>,
    edges: &FxHashMap<[u32; 2], u32>,
) -> Option<Vec<OutFace>> {
    let n = face.vertices.len();
    let marks: Vec<usize> = (0..n)
        .filter(|&i| neighbours.contains(&face.vertices[i]))
        .collect();
    if marks.len() < 2 {
        return None;
    }
    let mut pieces = Vec::new();
    let piece = |indices: Vec<usize>| OutFace {
        vertices: indices.iter().map(|&i| face.vertices[i]).collect(),
        corners: indices.iter().map(|&i| face.corners[i]).collect(),
        origin: face.origin,
        root: face.root,
        changed: true,
        removed: Vec::new(),
    };
    for (j, &from) in marks.iter().enumerate() {
        let to = marks[(j + 1) % marks.len()];
        let span = (to + n - from) % n;
        let span = if span == 0 { n } else { span };
        if span < 2 {
            continue;
        }
        // A new chord must not duplicate an existing edge.
        let (a, b) = (face.vertices[from], face.vertices[to]);
        if edges.get(&edge_key(a, b)).copied().unwrap_or(0) > 0 {
            return None;
        }
        pieces.push(piece((0..=span).map(|s| (from + s) % n).collect()));
    }
    if marks.len() >= 3 {
        pieces.push(piece(marks.clone()));
    }
    if pieces.len() < 2
        || pieces
            .iter()
            .any(|piece| !valid_polygon(&mesh.positions, &piece.vertices))
    {
        return None;
    }
    Some(pieces)
}

/// Removes vertices from result loops while keeping them consistent: a
/// vertex goes only where it has exactly two neighbours in every loop it is
/// in, the joined edge does not exist yet, and every loop keeps three
/// corners.
struct LoopEditor {
    loops: Vec<Vec<u32>>,
    removed: Vec<Vec<bool>>,
    alive: Vec<usize>,
    occurrences: FxHashMap<u32, Vec<(u32, u32)>>,
    edges: FxHashMap<[u32; 2], u32>,
}

impl LoopEditor {
    fn new(faces: &[OutFace], candidates: &[u32]) -> Self {
        let wanted: BTreeSet<u32> = candidates.iter().copied().collect();
        let mut occurrences: FxHashMap<u32, Vec<(u32, u32)>> = FxHashMap::default();
        let mut edges: FxHashMap<[u32; 2], u32> = FxHashMap::default();
        for (f, face) in faces.iter().enumerate() {
            let n = face.vertices.len();
            for (i, &v) in face.vertices.iter().enumerate() {
                if wanted.contains(&v) {
                    occurrences.entry(v).or_default().push((f as u32, i as u32));
                }
                *edges
                    .entry(edge_key(v, face.vertices[(i + 1) % n]))
                    .or_default() += 1;
            }
        }
        Self {
            loops: faces.iter().map(|face| face.vertices.clone()).collect(),
            removed: faces
                .iter()
                .map(|face| vec![false; face.vertices.len()])
                .collect(),
            alive: faces.iter().map(|face| face.vertices.len()).collect(),
            occurrences,
            edges,
        }
    }

    fn present(&self, v: u32) -> bool {
        self.occurrences.get(&v).is_some_and(|occurrences| {
            occurrences
                .iter()
                .any(|&(f, i)| !self.removed[f as usize][i as usize])
        })
    }

    /// The nearest kept vertex before (or after) position `i` of loop `f`.
    fn neighbour(&self, f: usize, i: usize, forward: bool) -> u32 {
        let n = self.loops[f].len();
        let mut j = i;
        for _ in 0..n {
            j = if forward {
                (j + 1) % n
            } else {
                (j + n - 1) % n
            };
            if !self.removed[f][j] {
                return self.loops[f][j];
            }
        }
        self.loops[f][i]
    }

    /// Remove `v` if allowed and `accept(prev, next)` agrees. Returns the
    /// two vertices it joined.
    fn remove(&mut self, v: u32, accept: impl FnOnce(u32, u32) -> bool) -> Option<(u32, u32)> {
        let occurrences: Vec<(usize, usize)> = self
            .occurrences
            .get(&v)?
            .iter()
            .map(|&(f, i)| (f as usize, i as usize))
            .filter(|&(f, i)| !self.removed[f][i])
            .collect();
        if occurrences.is_empty() || occurrences.len() > 2 {
            return None;
        }
        let (f0, i0) = occurrences[0];
        let (u, w) = (self.neighbour(f0, i0, false), self.neighbour(f0, i0, true));
        if u == w || u == v || w == v {
            return None;
        }
        if let Some(&(f1, i1)) = occurrences.get(1)
            && (self.neighbour(f1, i1, false) != w || self.neighbour(f1, i1, true) != u)
        {
            return None;
        }
        if occurrences.iter().any(|&(f, _)| self.alive[f] <= 3)
            || self.edges.get(&edge_key(u, w)).copied().unwrap_or(0) > 0
            || !accept(u, w)
        {
            return None;
        }
        let uses = occurrences.len() as u32;
        for &(f, i) in &occurrences {
            self.removed[f][i] = true;
            self.alive[f] -= 1;
        }
        for edge in [edge_key(u, v), edge_key(v, w)] {
            if let Some(count) = self.edges.get_mut(&edge) {
                *count = count.saturating_sub(uses);
            }
        }
        *self.edges.entry(edge_key(u, w)).or_default() += uses;
        Some((u, w))
    }

    /// Drop removed vertices from the result polygons.
    fn apply(&self, faces: &mut [OutFace]) {
        for (f, face) in faces.iter_mut().enumerate() {
            if !self.removed[f].iter().any(|&r| r) {
                continue;
            }
            let mut vertices = Vec::with_capacity(self.alive[f]);
            let mut corners = Vec::with_capacity(self.alive[f]);
            for (i, &removed) in self.removed[f].iter().enumerate() {
                if removed {
                    face.removed.push(face.vertices[i]);
                } else {
                    vertices.push(face.vertices[i]);
                    corners.push(face.corners[i]);
                }
            }
            face.vertices = vertices;
            face.corners = corners;
            face.changed = true;
        }
    }
}

/// Build the result mesh. Unchanged faces are copied exactly; changed faces
/// take each corner's attributes from its source corner. Returns the mesh,
/// the indices of changed faces and the vertex renumbering.
fn build(
    mesh: &Mesh,
    execution: &Execution,
    drop_loose: impl Fn(u32) -> bool,
) -> Result<(Mesh, Vec<usize>, Vec<u32>)> {
    let mut builder = MeshBuilder::with_source_vertices(mesh);
    let mut changed = Vec::new();
    for face in &execution.faces {
        if face.changed {
            let corners: Vec<Vec<CornerSource>> = face
                .corners
                .iter()
                .map(|&(f, k)| vec![(f, k, 1.0)])
                .collect();
            changed.push(builder.add_face_with_corners(
                face.vertices.clone(),
                Some(face.origin),
                &corners,
            ));
        } else {
            builder.add_face(face.vertices.clone(), Some(face.origin));
        }
    }
    let mut output = builder.finish_unchecked();
    if !mesh.attributes.seams.is_empty() || !mesh.attributes.sharp_edges.is_empty() {
        let edges: BTreeSet<[u32; 2]> = output.edges().into_iter().collect();
        output.attributes.seams = execution.seams.intersection(&edges).copied().collect();
        output.attributes.sharp_edges = execution.sharp.intersection(&edges).copied().collect();
    }
    let map = compact_after_edit(&mut output, mesh, drop_loose);
    output.validate()?;
    Ok((output, changed, map))
}
