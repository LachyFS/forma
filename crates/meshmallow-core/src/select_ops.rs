//! Edit-mode selection operators with Blender semantics: edge loops and
//! rings, face loops, select more and less, select linked, all, none and
//! invert, the boundary loop of a face region, non-manifold geometry, select
//! similar and shortest paths.
//!
//! Every operator reads the mesh (`&self`) and returns a new
//! [`MeshSelection`], flushed so it is meaningful in every select mode.
//! Indices in the input selection are validated; a missing vertex, edge or
//! face is an error rather than a panic. Walks and searches are bounded by
//! the mesh size, and ties are broken by element index so results are
//! deterministic.
use crate::{
    Mesh, MeshElement, MeshSelection, MeshTopology, SelectMode, attributes::edge_key,
    mesh::polygon_normal,
};
use anyhow::{Result, bail, ensure};
use glam::{DVec3, Vec3};
use serde::{Deserialize, Serialize};
use std::{
    cmp::{Ordering, Reverse},
    collections::{BTreeSet, BinaryHeap},
};

/// Largest number of (reference, candidate) comparisons Select Similar makes
/// for directional properties before refusing the request.
const SIMILAR_COMPARISON_LIMIT: usize = 64_000_000;
/// Most neighbour relaxations one shortest-path search may make (a vertex
/// with a huge fan of edges makes edge paths quadratic around it).
const PATH_WORK_LIMIT: usize = 64_000_000;

/// An ordered walk across quads through opposite edges (an edge ring).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EdgeRing {
    /// Ring edges (topology edge indices) in walk order.
    pub edges: Vec<usize>,
    /// `faces[i]` is the quad between `edges[i]` and `edges[(i + 1) % n]`.
    /// An open ring has one face fewer than edges; a closed ring as many.
    pub faces: Vec<usize>,
    /// Whether the walk returned to its first edge.
    pub closed: bool,
}

/// Walk the edge ring through `start` in both directions. The walk crosses
/// quads through their opposite edge and stops at a non-quad, a boundary
/// edge, a non-manifold edge (more than two faces), or when it closes.
pub(crate) fn edge_ring(topology: &MeshTopology, start: usize) -> EdgeRing {
    let start_faces: Vec<usize> = topology.edge_faces(start).collect();
    let mut ring = EdgeRing {
        edges: vec![start],
        faces: Vec::new(),
        closed: false,
    };
    if start_faces.len() > 2 {
        return ring;
    }
    let mut visited = BTreeSet::from([start]);
    let limit = topology.edge_count() + 1;
    // Walk from `start` into `face`; returns the edges and faces found and
    // whether the walk closed back onto `start`.
    let walk = |face: usize, visited: &mut BTreeSet<usize>| {
        let mut edges = Vec::new();
        let mut faces = Vec::new();
        let (mut edge, mut face) = (start, face);
        for _ in 0..limit {
            let Some(next) = topology.opposite_quad_edge(face, edge) else {
                break;
            };
            faces.push(face);
            if next == start {
                return (edges, faces, true);
            }
            if !visited.insert(next) {
                faces.pop();
                break;
            }
            edges.push(next);
            if topology.edge_face_count(next) != 2 {
                break;
            }
            let Some(other) = topology.edge_faces(next).find(|&f| f != face) else {
                break;
            };
            edge = next;
            face = other;
        }
        (edges, faces, false)
    };
    if let Some(&first) = start_faces.first() {
        let (edges, faces, closed) = walk(first, &mut visited);
        ring.edges.extend(edges);
        ring.faces.extend(faces);
        if closed {
            ring.closed = true;
            return ring;
        }
    }
    if let Some(&second) = start_faces.get(1) {
        let (edges, faces, _) = walk(second, &mut visited);
        let mut ordered: Vec<usize> = edges.into_iter().rev().collect();
        ordered.extend(ring.edges);
        let mut ordered_faces: Vec<usize> = faces.into_iter().rev().collect();
        ordered_faces.extend(ring.faces);
        ring.edges = ordered;
        ring.faces = ordered_faces;
    }
    ring
}

/// Walk the edge loop through `start` (Blender's edge loop walker). Returns
/// the loop's edges in walk order and whether it closed.
pub(crate) fn edge_loop(topology: &MeshTopology, start: usize) -> (Vec<usize>, bool) {
    let uses = topology.edge_face_count(start);
    if uses > 2 || uses == 0 {
        return (vec![start], false);
    }
    let boundary = uses == 1;
    let limit = topology.edge_count() + 1;
    let next_edge = |edge: usize, vertex: u32| -> Option<usize> {
        if boundary {
            let mut candidates = topology
                .vertex_edges(vertex)
                .iter()
                .map(|&e| e as usize)
                .filter(|&e| e != edge && topology.is_boundary_edge(e));
            let candidate = candidates.next()?;
            return candidates.next().is_none().then_some(candidate);
        }
        let edges = topology.vertex_edges(vertex);
        if edges.len() != 4
            || topology.vertex_corners(vertex).len() != 4
            || edges
                .iter()
                .any(|&e| !topology.is_manifold_edge(e as usize))
        {
            return None;
        }
        let faces: Vec<usize> = topology.edge_faces(edge).collect();
        let mut candidates = edges
            .iter()
            .map(|&e| e as usize)
            .filter(|&e| e != edge && !topology.edge_faces(e).any(|face| faces.contains(&face)));
        let candidate = candidates.next()?;
        candidates.next().is_none().then_some(candidate)
    };
    let mut visited = BTreeSet::from([start]);
    let [a, b] = topology.edge(start);
    let mut forward = Vec::new();
    let (mut edge, mut vertex) = (start, b);
    let mut closed = false;
    for _ in 0..limit {
        let Some(next) = next_edge(edge, vertex) else {
            break;
        };
        if next == start {
            closed = true;
            break;
        }
        if !visited.insert(next) {
            break;
        }
        forward.push(next);
        vertex = topology.other_vertex(next, vertex);
        edge = next;
    }
    let mut edges = Vec::new();
    if !closed {
        let (mut edge, mut vertex) = (start, a);
        for _ in 0..limit {
            let Some(next) = next_edge(edge, vertex) else {
                break;
            };
            if !visited.insert(next) {
                break;
            }
            edges.push(next);
            vertex = topology.other_vertex(next, vertex);
            edge = next;
        }
        edges.reverse();
    }
    edges.push(start);
    edges.extend(forward);
    (edges, closed)
}

/// Fail on faces that reference missing vertices, so topology walks cannot
/// index out of range on malformed meshes.
pub(crate) fn check_face_indices(mesh: &Mesh) -> Result<()> {
    let count = mesh.positions.len();
    ensure!(
        mesh.faces
            .iter()
            .all(|face| face.len() >= 3 && face.iter().all(|&v| (v as usize) < count)),
        "Mesh has a face with missing vertices"
    );
    Ok(())
}

/// The topology edge joining `edge`'s two vertices.
pub(crate) fn find_edge(topology: &MeshTopology, edge: [u32; 2]) -> Result<usize> {
    let [a, b] = edge;
    ensure!(a != b, "Pick an edge of the mesh");
    topology
        .find_edge(a, b)
        .ok_or_else(|| anyhow::anyhow!("The edge {a}-{b} is not part of the mesh"))
}

/// Fail when the selection names a vertex, edge or face the mesh lacks.
pub(crate) fn check_selection(
    mesh: &Mesh,
    topology: &MeshTopology,
    selection: &MeshSelection,
) -> Result<()> {
    let count = mesh.positions.len() as u32;
    ensure!(
        selection.vertices.iter().all(|&v| v < count)
            && selection.faces.iter().all(|&f| f < mesh.faces.len())
            && selection
                .edges
                .iter()
                .all(|&[a, b]| a != b && topology.find_edge(a, b).is_some()),
        "Selection contains a missing component"
    );
    Ok(())
}

/// How [`Mesh::select_similar`] compares a candidate's value with the
/// selected elements' values (Blender's Compare).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimilarCompare {
    /// Within `threshold` of a selected value.
    #[default]
    Equal,
    /// At least the smallest selected value, minus `threshold`.
    Greater,
    /// At most the largest selected value, plus `threshold`.
    Less,
}

/// The property [`Mesh::select_similar`] matches. The prefix names the
/// element kind it applies to and the select mode of the result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimilarKind {
    /// Face area, in square mesh units.
    #[default]
    FaceArea,
    /// Face perimeter, in mesh units.
    FacePerimeter,
    /// Face normal direction; the threshold is an angle in radians.
    FaceNormal,
    /// Faces in the same plane: normals within the threshold angle (radians)
    /// and plane offsets within the threshold distance.
    FaceCoplanar,
    /// Number of face corners.
    FaceSides,
    /// Edge length, in mesh units.
    EdgeLength,
    /// Edge direction, ignoring its sign; the threshold is an angle in radians.
    EdgeDirection,
    /// Number of faces using the edge.
    EdgeFaceCount,
    /// Same UV seam flag.
    EdgeSeam,
    /// Same sharp flag.
    EdgeSharp,
    /// Vertex normal direction; the threshold is an angle in radians.
    VertexNormal,
    /// Number of edges at the vertex.
    VertexEdgeCount,
    /// Number of faces using the vertex.
    VertexFaceCount,
}

impl SimilarKind {
    /// The select mode whose elements this property describes.
    pub fn mode(self) -> SelectMode {
        match self {
            Self::FaceArea
            | Self::FacePerimeter
            | Self::FaceNormal
            | Self::FaceCoplanar
            | Self::FaceSides => SelectMode::Face,
            Self::EdgeLength
            | Self::EdgeDirection
            | Self::EdgeFaceCount
            | Self::EdgeSeam
            | Self::EdgeSharp => SelectMode::Edge,
            Self::VertexNormal | Self::VertexEdgeCount | Self::VertexFaceCount => {
                SelectMode::Vertex
            }
        }
    }
}

/// Options for [`Mesh::select_similar`] (Blender's Select Similar, Shift+G).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectSimilarOptions {
    /// The property to match.
    pub kind: SimilarKind,
    /// How candidate values compare with the selected values. Ignored by
    /// directional and flag properties, which always match within the threshold.
    pub compare: SimilarCompare,
    /// Tolerance: mesh units, square units, a count or an angle in radians,
    /// depending on `kind`. Not negative. Blender's default is 0.
    pub threshold: f32,
}

impl Default for SelectSimilarOptions {
    fn default() -> Self {
        Self {
            kind: SimilarKind::FaceArea,
            compare: SimilarCompare::Equal,
            threshold: 0.0,
        }
    }
}

/// Options for [`Mesh::select_linked`] (Blender's Select Linked, Ctrl+L).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectLinkedOptions {
    /// Do not cross UV seams (Blender's default delimit).
    pub delimit_seam: bool,
    /// Do not cross sharp edges.
    pub delimit_sharp: bool,
    /// Do not cross edges whose faces' normals differ by more than `normal_angle`.
    pub delimit_normal: bool,
    /// The largest angle between face normals, in radians, that still links
    /// two faces when `delimit_normal` is set.
    pub normal_angle: f32,
}

impl Default for SelectLinkedOptions {
    fn default() -> Self {
        Self {
            delimit_seam: true,
            delimit_sharp: false,
            delimit_normal: false,
            normal_angle: 30f32.to_radians(),
        }
    }
}

impl SelectLinkedOptions {
    fn any(&self) -> bool {
        self.delimit_seam || self.delimit_sharp || self.delimit_normal
    }
}

/// Which non-manifold elements [`Mesh::select_non_manifold`] selects
/// (Blender's Select Non-Manifold; every kind is on by default).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectNonManifoldOptions {
    /// Loose vertices that no face uses (this mesh type has no wire edges).
    pub wire: bool,
    /// Boundary edges, used by exactly one face.
    pub boundaries: bool,
    /// Edges used by more than two faces.
    pub multi_face: bool,
    /// Edges whose two faces have opposite winding.
    pub non_contiguous: bool,
    /// Vertices joining separate fans of faces (bow ties, touching shells).
    pub vertices: bool,
}

impl Default for SelectNonManifoldOptions {
    fn default() -> Self {
        Self {
            wire: true,
            boundaries: true,
            multi_face: true,
            non_contiguous: true,
            vertices: true,
        }
    }
}

/// How [`Mesh::shortest_path`] measures path length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathMetric {
    /// Edge lengths (vertices), distances between edge midpoints (edges) or
    /// between face centroids (faces).
    #[default]
    Length,
    /// Number of steps, ignoring geometry (Blender's Topology Distance).
    Topology,
}

/// Options for [`Mesh::shortest_path`] (Blender's Pick Shortest Path).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortestPathOptions {
    /// How step costs are measured.
    pub metric: PathMetric,
}

impl Mesh {
    /// Select the edge loop through `edge` (Blender's Alt+click). The walk
    /// continues straight across vertices with exactly four edges and four
    /// faces, taking the edge that shares no face with the incoming one. A
    /// boundary edge follows the boundary instead, through every boundary
    /// vertex with exactly two boundary edges. The walk stops at poles (other
    /// valences), non-manifold edges, or when the loop closes. Returns the
    /// loop's edges, flushed for edge mode.
    pub fn select_edge_loop(&self, edge: [u32; 2]) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        let start = find_edge(&topology, edge)?;
        let (edges, _) = edge_loop(&topology, start);
        Ok(
            MeshSelection::from_edges(edges.into_iter().map(|e| topology.edge(e)))
                .flush(self, SelectMode::Edge),
        )
    }

    /// Select the edge ring through `edge` (Blender's Ctrl+Alt+click in edge
    /// mode): the edges met by crossing quads through opposite edges in both
    /// directions, stopping at non-quads, boundaries and non-manifold edges.
    /// Returns the ring's edges, flushed for edge mode.
    pub fn select_edge_ring(&self, edge: [u32; 2]) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        let start = find_edge(&topology, edge)?;
        let ring = edge_ring(&topology, start);
        Ok(
            MeshSelection::from_edges(ring.edges.into_iter().map(|e| topology.edge(e)))
                .flush(self, SelectMode::Edge),
        )
    }

    /// Select the face loop crossed by the edge ring through `edge`
    /// (Blender's Alt+click in face mode): the strip of quads the ring walks
    /// across. Empty when the edge has no quad neighbour. Flushed for face mode.
    pub fn select_face_loop(&self, edge: [u32; 2]) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        let start = find_edge(&topology, edge)?;
        let ring = edge_ring(&topology, start);
        Ok(MeshSelection::from_faces(ring.faces).flush(self, SelectMode::Face))
    }

    /// Every vertex, edge and face (Blender's Select All).
    pub fn select_all(&self) -> MeshSelection {
        MeshSelection {
            vertices: (0..self.positions.len() as u32).collect(),
            edges: self.edges().into_iter().collect(),
            faces: (0..self.faces.len()).collect(),
        }
    }

    /// An empty selection (Blender's Select None, Alt+A).
    pub fn select_none(&self) -> MeshSelection {
        MeshSelection::new()
    }

    /// Invert the selection in `mode` (Blender's Select Invert, Ctrl+I):
    /// vertices, edges or faces that were not selected become selected, and
    /// the result is flushed for `mode`.
    pub fn select_invert(
        &self,
        selection: &MeshSelection,
        mode: SelectMode,
    ) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        Ok(match mode {
            SelectMode::Vertex => {
                let selected = selection.touched_vertices(self);
                MeshSelection::from_vertices(
                    (0..self.positions.len() as u32).filter(|v| !selected.contains(v)),
                )
                .flush(self, mode)
            }
            SelectMode::Edge => {
                let selected = selection.touched_edges(self);
                MeshSelection::from_edges(
                    topology
                        .edges()
                        .iter()
                        .copied()
                        .filter(|e| !selected.contains(e)),
                )
                .flush(self, mode)
            }
            SelectMode::Face => MeshSelection::from_faces(
                (0..self.faces.len()).filter(|f| !selection.faces.contains(f)),
            )
            .flush(self, mode),
        })
    }

    /// Grow the selection by one step (Blender's Select More, Ctrl+Numpad+).
    /// In vertex mode, vertices sharing an edge with a selected vertex are
    /// added, or with `face_step` every vertex of a face using one. In edge
    /// mode, the edges at selected vertices are added (with `face_step`, every
    /// edge of the faces using them). In face mode, faces sharing an edge with
    /// a selected face are added, or with `face_step` faces sharing a vertex.
    /// The result is flushed for `mode`.
    pub fn select_more(
        &self,
        selection: &MeshSelection,
        mode: SelectMode,
        face_step: bool,
    ) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        Ok(match mode {
            SelectMode::Vertex => {
                let mut vertices = selection.touched_vertices(self);
                for &v in &selection.touched_vertices(self) {
                    if face_step {
                        for face in topology.vertex_faces(v) {
                            vertices.extend(self.faces[face].iter().copied());
                        }
                    } else {
                        vertices.extend(topology.vertex_neighbors(v));
                    }
                }
                MeshSelection::from_vertices(vertices).flush(self, mode)
            }
            SelectMode::Edge => {
                let mut edges = selection.touched_edges(self);
                let vertices = MeshSelection::from_edges(edges.iter().copied())
                    .touched_vertices(self)
                    .union(&selection.vertices)
                    .copied()
                    .collect::<BTreeSet<u32>>();
                for &v in &vertices {
                    if face_step {
                        for face in topology.vertex_faces(v) {
                            edges.extend(
                                topology
                                    .face_edges(face)
                                    .iter()
                                    .map(|&e| topology.edge(e as usize)),
                            );
                        }
                    } else {
                        edges.extend(
                            topology
                                .vertex_edges(v)
                                .iter()
                                .map(|&e| topology.edge(e as usize)),
                        );
                    }
                }
                MeshSelection::from_edges(edges).flush(self, mode)
            }
            SelectMode::Face => {
                let mut faces = selection.faces.clone();
                for &face in &selection.faces {
                    if face_step {
                        for &v in &self.faces[face] {
                            faces.extend(topology.vertex_faces(v));
                        }
                    } else {
                        faces.extend(topology.face_neighbors(face));
                    }
                }
                MeshSelection::from_faces(faces).flush(self, mode)
            }
        })
    }

    /// Shrink the selection by one step (Blender's Select Less,
    /// Ctrl+Numpad-). In vertex mode, a vertex is dropped when an edge
    /// neighbour (with `face_step`, any vertex of a face using it) is
    /// unselected. In edge mode, an edge is dropped when one of its vertices
    /// touches an unselected edge (with `face_step`, a face with an
    /// unselected edge). In face mode, a face is dropped when a face sharing
    /// an edge (with `face_step`, a vertex) with it is unselected. Mesh
    /// boundaries do not count as unselected, so a fully selected mesh stays
    /// selected. The result is flushed for `mode`.
    pub fn select_less(
        &self,
        selection: &MeshSelection,
        mode: SelectMode,
        face_step: bool,
    ) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        Ok(match mode {
            SelectMode::Vertex => {
                let vertices = selection.touched_vertices(self);
                let kept = vertices.iter().copied().filter(|&v| {
                    if face_step {
                        topology
                            .vertex_faces(v)
                            .all(|face| self.faces[face].iter().all(|u| vertices.contains(u)))
                    } else {
                        topology.vertex_neighbors(v).all(|u| vertices.contains(&u))
                    }
                });
                MeshSelection::from_vertices(kept.collect::<Vec<_>>()).flush(self, mode)
            }
            SelectMode::Edge => {
                let edges = selection.touched_edges(self);
                let interior = |v: u32| -> bool {
                    if face_step {
                        topology.vertex_faces(v).all(|face| {
                            topology
                                .face_edges(face)
                                .iter()
                                .all(|&e| edges.contains(&topology.edge(e as usize)))
                        })
                    } else {
                        topology
                            .vertex_edges(v)
                            .iter()
                            .all(|&e| edges.contains(&topology.edge(e as usize)))
                    }
                };
                let kept: Vec<[u32; 2]> = edges
                    .iter()
                    .copied()
                    .filter(|&[a, b]| interior(a) && interior(b))
                    .collect();
                MeshSelection::from_edges(kept).flush(self, mode)
            }
            SelectMode::Face => {
                let faces = &selection.faces;
                let kept = faces.iter().copied().filter(|&face| {
                    if face_step {
                        self.faces[face]
                            .iter()
                            .all(|&v| topology.vertex_faces(v).all(|f| faces.contains(&f)))
                    } else {
                        topology.face_neighbors(face).all(|f| faces.contains(&f))
                    }
                });
                MeshSelection::from_faces(kept.collect::<Vec<_>>()).flush(self, mode)
            }
        })
    }

    /// Select everything connected to the selection (Blender's Select
    /// Linked, Ctrl+L). Without delimiters, vertex and edge modes follow
    /// edges from the selected vertices, and face mode follows faces across
    /// shared edges. With delimiters the walk goes face to face, never
    /// crossing an edge that is a seam (`delimit_seam`), sharp
    /// (`delimit_sharp`) or a crease sharper than `normal_angle`
    /// (`delimit_normal`); in vertex and edge modes it starts from the faces
    /// using a selected vertex or edge. The result keeps the input selection
    /// and is flushed for `mode`. An empty selection gives an empty result.
    pub fn select_linked(
        &self,
        selection: &MeshSelection,
        mode: SelectMode,
        options: &SelectLinkedOptions,
    ) -> Result<MeshSelection> {
        check_face_indices(self)?;
        ensure!(
            options.normal_angle.is_finite() && options.normal_angle >= 0.0,
            "Normal angle must be finite and not negative"
        );
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        if mode != SelectMode::Face && !options.any() {
            let seeds = selection.touched_vertices(self);
            let mut seen = vec![false; self.positions.len()];
            let mut stack: Vec<u32> = seeds.iter().copied().collect();
            for &v in &stack {
                seen[v as usize] = true;
            }
            while let Some(v) = stack.pop() {
                for u in topology.vertex_neighbors(v) {
                    if !seen[u as usize] {
                        seen[u as usize] = true;
                        stack.push(u);
                    }
                }
            }
            let vertices = (0..self.positions.len() as u32).filter(|&v| seen[v as usize]);
            let mut result = MeshSelection::from_vertices(vertices).flush(self, SelectMode::Vertex);
            result.extend(&selection.flush(self, mode));
            return Ok(result);
        }
        let normals: Vec<Vec3> = if options.delimit_normal {
            (0..self.faces.len()).map(|f| self.face_normal(f)).collect()
        } else {
            Vec::new()
        };
        let cos_limit = options.normal_angle.min(std::f32::consts::PI).cos();
        let delimits = |edge: usize| -> bool {
            let [a, b] = topology.edge(edge);
            if options.delimit_seam && self.is_seam(a, b) {
                return true;
            }
            if options.delimit_sharp && self.is_sharp(a, b) {
                return true;
            }
            if options.delimit_normal {
                let faces: Vec<usize> = topology.edge_faces(edge).collect();
                for (i, &f) in faces.iter().enumerate() {
                    for &g in &faces[i + 1..] {
                        if normals[f].dot(normals[g]) < cos_limit - 1.0e-6 {
                            return true;
                        }
                    }
                }
            }
            false
        };
        let mut seeds: BTreeSet<usize> = selection.faces.clone();
        match mode {
            SelectMode::Face => {}
            SelectMode::Edge => {
                for &[a, b] in &selection.touched_edges(self) {
                    if let Some(edge) = topology.find_edge(a, b) {
                        seeds.extend(topology.edge_faces(edge));
                    }
                }
            }
            SelectMode::Vertex => {
                for &v in &selection.touched_vertices(self) {
                    seeds.extend(topology.vertex_faces(v));
                }
            }
        }
        let mut seen = vec![false; self.faces.len()];
        let mut stack: Vec<usize> = seeds.into_iter().collect();
        for &f in &stack {
            seen[f] = true;
        }
        while let Some(face) = stack.pop() {
            for &edge in topology.face_edges(face) {
                let edge = edge as usize;
                if delimits(edge) {
                    continue;
                }
                for other in topology.edge_faces(edge) {
                    if !seen[other] {
                        seen[other] = true;
                        stack.push(other);
                    }
                }
            }
        }
        let faces = (0..self.faces.len()).filter(|&f| seen[f]);
        let linked = MeshSelection::from_faces(faces).flush(self, SelectMode::Face);
        let mut result = match mode {
            SelectMode::Face => linked,
            SelectMode::Edge => {
                MeshSelection::from_edges(linked.edges.iter().copied()).flush(self, mode)
            }
            SelectMode::Vertex => {
                MeshSelection::from_vertices(linked.vertices.iter().copied()).flush(self, mode)
            }
        };
        result.extend(&selection.flush(self, mode));
        Ok(result)
    }

    /// Select the outline of the selected face region (Blender's Select
    /// Boundary Loop): edges used by a selected face and by an unselected
    /// face, plus mesh boundary edges of selected faces. The region's faces
    /// are not kept; the result is flushed for edge mode, so a face whose
    /// edges all lie on the outline (a lone selected face) stays selected.
    /// Empty when the region has no outline (a whole closed shell).
    pub fn select_boundary_loop(&self, selection: &MeshSelection) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        ensure!(!selection.faces.is_empty(), "Select faces first");
        let mut edges = BTreeSet::new();
        for &face in &selection.faces {
            for &edge in topology.face_edges(face) {
                let edge = edge as usize;
                let total = topology.edge_face_count(edge);
                let selected = topology
                    .edge_faces(edge)
                    .filter(|f| selection.faces.contains(f))
                    .count();
                if total == 1 || selected < total {
                    edges.insert(topology.edge(edge));
                }
            }
        }
        Ok(MeshSelection::from_edges(edges).flush(self, SelectMode::Edge))
    }

    /// Select non-manifold geometry (Blender's Select Non-Manifold): loose
    /// vertices, boundary edges, edges with more than two faces, edges whose
    /// faces disagree on winding, and vertices joining separate face fans,
    /// as chosen in `options`. Edges come with their vertices; faces whose
    /// edges are all selected are selected too (edge-mode flush).
    pub fn select_non_manifold(&self, options: &SelectNonManifoldOptions) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        let mut edges = BTreeSet::new();
        for edge in 0..topology.edge_count() {
            let uses = topology.edge_face_count(edge);
            let corners = topology.edge_corners(edge);
            let selected = (options.boundaries && uses == 1)
                || (options.multi_face && uses > 2)
                || (options.non_contiguous
                    && uses == 2
                    && topology.corner_vertex(corners[0] as usize)
                        == topology.corner_vertex(corners[1] as usize));
            if selected {
                edges.insert(topology.edge(edge));
            }
        }
        let mut vertices = BTreeSet::new();
        if options.wire {
            vertices.extend(
                (0..self.positions.len() as u32).filter(|&v| topology.vertex_corners(v).is_empty()),
            );
        }
        if options.vertices {
            vertices.extend(non_manifold_vertices(&topology, self.positions.len()));
        }
        let mut result = MeshSelection::from_edges(edges).flush(self, SelectMode::Edge);
        result.vertices.extend(vertices);
        Ok(result)
    }

    /// Select elements similar to the selected ones (Blender's Select
    /// Similar, Shift+G). The property in `options.kind` is measured on the
    /// selected faces, edges or vertices (by kind), and every element of that
    /// kind whose value matches one of them under `compare` and `threshold`
    /// is added. Float comparisons allow a tiny relative tolerance so a zero
    /// threshold still matches equal values. The result keeps the input
    /// selection and is flushed for the kind's select mode.
    pub fn select_similar(
        &self,
        selection: &MeshSelection,
        options: &SelectSimilarOptions,
    ) -> Result<MeshSelection> {
        check_face_indices(self)?;
        ensure!(
            options.threshold.is_finite() && options.threshold >= 0.0,
            "Threshold must be finite and not negative"
        );
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        let mode = options.kind.mode();
        let threshold = f64::from(options.threshold);
        let references: Vec<usize> = match mode {
            SelectMode::Face => selection.faces.iter().copied().collect(),
            SelectMode::Edge => selection
                .touched_edges(self)
                .iter()
                .filter_map(|&[a, b]| topology.find_edge(a, b))
                .collect(),
            SelectMode::Vertex => selection
                .touched_vertices(self)
                .iter()
                .map(|&v| v as usize)
                .collect(),
        };
        ensure!(
            !references.is_empty(),
            "Select {} first",
            match mode {
                SelectMode::Face => "faces",
                SelectMode::Edge => "edges",
                SelectMode::Vertex => "vertices",
            }
        );
        let candidates = match mode {
            SelectMode::Face => self.faces.len(),
            SelectMode::Edge => topology.edge_count(),
            SelectMode::Vertex => self.positions.len(),
        };
        let matched: Vec<usize> = match options.kind {
            SimilarKind::FaceNormal | SimilarKind::EdgeDirection | SimilarKind::VertexNormal => {
                let direction = |index: usize| -> DVec3 {
                    match options.kind {
                        SimilarKind::FaceNormal => face_normal_f64(self, index),
                        SimilarKind::EdgeDirection => {
                            let [a, b] = topology.edge(index);
                            (self.positions[b as usize].as_dvec3()
                                - self.positions[a as usize].as_dvec3())
                            .normalize_or_zero()
                        }
                        _ => vertex_normal(self, &topology, index as u32),
                    }
                };
                let unsigned = options.kind == SimilarKind::EdgeDirection;
                let refs = unique_directions(references.iter().map(|&r| direction(r)));
                ensure!(
                    refs.len().saturating_mul(candidates) <= SIMILAR_COMPARISON_LIMIT,
                    "Too many distinct directions are selected; select fewer elements"
                );
                let cos_limit = (threshold.min(std::f64::consts::PI) + 1.0e-5).cos();
                (0..candidates)
                    .filter(|&c| {
                        let d = direction(c);
                        d != DVec3::ZERO
                            && refs.iter().any(|r| {
                                let dot = d.dot(*r);
                                (if unsigned { dot.abs() } else { dot }) >= cos_limit
                            })
                    })
                    .collect()
            }
            SimilarKind::FaceCoplanar => {
                let scale = bounding_diagonal(self).max(1.0e-12);
                let planes: Vec<(DVec3, f64)> = references
                    .iter()
                    .map(|&f| {
                        let n = face_normal_f64(self, f);
                        (n, n.dot(face_centroid(self, f)))
                    })
                    .collect();
                let planes = unique_planes(planes);
                ensure!(
                    planes.len().saturating_mul(candidates) <= SIMILAR_COMPARISON_LIMIT,
                    "Too many distinct planes are selected; select fewer faces"
                );
                let cos_limit = (threshold.min(std::f64::consts::PI) + 1.0e-5).cos();
                let distance_limit = threshold + scale * 1.0e-5;
                (0..candidates)
                    .filter(|&f| {
                        let n = face_normal_f64(self, f);
                        let c = face_centroid(self, f);
                        n != DVec3::ZERO
                            && planes.iter().any(|(rn, rd)| {
                                n.dot(*rn) >= cos_limit && (rn.dot(c) - rd).abs() <= distance_limit
                            })
                    })
                    .collect()
            }
            SimilarKind::EdgeSeam | SimilarKind::EdgeSharp => {
                let flag = |edge: usize| -> bool {
                    let [a, b] = topology.edge(edge);
                    if options.kind == SimilarKind::EdgeSeam {
                        self.is_seam(a, b)
                    } else {
                        self.is_sharp(a, b)
                    }
                };
                let wanted: BTreeSet<bool> = references.iter().map(|&e| flag(e)).collect();
                (0..candidates)
                    .filter(|&e| wanted.contains(&flag(e)))
                    .collect()
            }
            kind => {
                let value = |index: usize| -> f64 {
                    match kind {
                        SimilarKind::FaceArea => {
                            f64::from(polygon_normal(&self.positions, &self.faces[index]).length())
                                * 0.5
                        }
                        SimilarKind::FacePerimeter => face_perimeter(self, index),
                        SimilarKind::FaceSides => self.faces[index].len() as f64,
                        SimilarKind::EdgeLength => {
                            let [a, b] = topology.edge(index);
                            self.positions[a as usize]
                                .as_dvec3()
                                .distance(self.positions[b as usize].as_dvec3())
                        }
                        SimilarKind::EdgeFaceCount => topology.edge_face_count(index) as f64,
                        SimilarKind::VertexEdgeCount => {
                            topology.vertex_edges(index as u32).len() as f64
                        }
                        _ => topology.vertex_corners(index as u32).len() as f64,
                    }
                };
                let mut refs: Vec<f64> = references.iter().map(|&r| value(r)).collect();
                refs.sort_by(f64::total_cmp);
                refs.dedup();
                (0..candidates)
                    .filter(|&c| scalar_matches(value(c), &refs, threshold, options.compare))
                    .collect()
            }
        };
        let mut result = match mode {
            SelectMode::Face => MeshSelection::from_faces(matched),
            SelectMode::Edge => {
                MeshSelection::from_edges(matched.into_iter().map(|e| topology.edge(e)))
            }
            SelectMode::Vertex => {
                MeshSelection::from_vertices(matched.into_iter().map(|v| v as u32))
            }
        };
        match mode {
            SelectMode::Face => result.faces.extend(references.iter().copied()),
            SelectMode::Edge => result
                .edges
                .extend(references.iter().map(|&e| topology.edge(e))),
            SelectMode::Vertex => result.vertices.extend(references.iter().map(|&v| v as u32)),
        }
        Ok(result.flush(self, mode))
    }

    /// Select the shortest path between two elements of the same kind
    /// (Blender's Pick Shortest Path, Ctrl+click). Vertices are joined along
    /// edges, edges through shared vertices (cost: distance between edge
    /// midpoints) and faces across shared edges (cost: distance between face
    /// centroids); [`PathMetric::Topology`] counts steps instead. Dijkstra's
    /// search visits each element at most once; equal-cost ties go to the
    /// lower element index, so the result is deterministic. Returns the path
    /// (for vertices: the path's vertices and edges), including both ends.
    pub fn shortest_path(
        &self,
        from: MeshElement,
        to: MeshElement,
        options: &ShortestPathOptions,
    ) -> Result<MeshSelection> {
        check_face_indices(self)?;
        let topology = MeshTopology::new(self);
        let topological = options.metric == PathMetric::Topology;
        let cost = |a: DVec3, b: DVec3| -> f64 {
            if topological {
                1.0
            } else {
                let d = a.distance(b);
                if d.is_finite() { d } else { 0.0 }
            }
        };
        let position = |v: u32| self.positions[v as usize].as_dvec3();
        match (from, to) {
            (MeshElement::Vertex(a), MeshElement::Vertex(b)) => {
                let count = self.positions.len() as u32;
                ensure!(a < count && b < count, "Pick two vertices of the mesh");
                let path = dijkstra(
                    "vertices",
                    self.positions.len(),
                    a as usize,
                    b as usize,
                    |v, out| {
                        let v = v as u32;
                        for u in topology.vertex_neighbors(v) {
                            out.push((u as usize, cost(position(v), position(u))));
                        }
                    },
                )?;
                let mut result = MeshSelection::from_vertices(path.iter().map(|&v| v as u32));
                result.edges = path
                    .windows(2)
                    .map(|pair| edge_key(pair[0] as u32, pair[1] as u32))
                    .collect();
                Ok(result)
            }
            (MeshElement::Edge(a), MeshElement::Edge(b)) => {
                let start = find_edge(&topology, a)?;
                let end = find_edge(&topology, b)?;
                let midpoint = |e: usize| {
                    let [p, q] = topology.edge(e);
                    (position(p) + position(q)) * 0.5
                };
                let path = dijkstra("edges", topology.edge_count(), start, end, |e, out| {
                    let [p, q] = topology.edge(e);
                    for v in [p, q] {
                        for &other in topology.vertex_edges(v) {
                            let other = other as usize;
                            if other != e {
                                out.push((other, cost(midpoint(e), midpoint(other))));
                            }
                        }
                    }
                })?;
                Ok(
                    MeshSelection::from_edges(path.into_iter().map(|e| topology.edge(e)))
                        .flush(self, SelectMode::Edge),
                )
            }
            (MeshElement::Face(a), MeshElement::Face(b)) => {
                ensure!(
                    a < self.faces.len() && b < self.faces.len(),
                    "Pick two faces of the mesh"
                );
                let centroids: Vec<DVec3> = (0..self.faces.len())
                    .map(|f| face_centroid(self, f))
                    .collect();
                let path = dijkstra("faces", self.faces.len(), a, b, |f, out| {
                    for other in topology.face_neighbors(f) {
                        out.push((other, cost(centroids[f], centroids[other])));
                    }
                })?;
                Ok(MeshSelection::from_faces(path).flush(self, SelectMode::Face))
            }
            _ => bail!("Pick two vertices, two edges or two faces"),
        }
    }
}

/// Vertices whose face corners form more than one fan (joined through
/// manifold edges): bow ties, shells touching at a vertex, and vertices on
/// edges with more than two faces.
fn non_manifold_vertices(topology: &MeshTopology, vertex_count: usize) -> Vec<u32> {
    let mut parent: Vec<u32> = (0..topology.corner_count() as u32).collect();
    fn root(parent: &mut [u32], mut c: u32) -> u32 {
        while parent[c as usize] != c {
            parent[c as usize] = parent[parent[c as usize] as usize];
            c = parent[c as usize];
        }
        c
    }
    for edge in 0..topology.edge_count() {
        if !topology.is_manifold_edge(edge) {
            continue;
        }
        let corners = topology.edge_corners(edge);
        let (c0, c1) = (corners[0] as usize, corners[1] as usize);
        for vertex in topology.edge(edge) {
            let at = |c: usize| -> u32 {
                if topology.corner_vertex(c) == vertex {
                    c as u32
                } else {
                    topology.next_corner(c) as u32
                }
            };
            let (a, b) = (root(&mut parent, at(c0)), root(&mut parent, at(c1)));
            if a != b {
                parent[a.max(b) as usize] = a.min(b);
            }
        }
    }
    let mut out = Vec::new();
    for v in 0..vertex_count as u32 {
        let corners = topology.vertex_corners(v);
        let Some((&first, rest)) = corners.split_first() else {
            continue;
        };
        let r = root(&mut parent, first);
        if rest.iter().any(|&c| root(&mut parent, c) != r) {
            out.push(v);
        }
    }
    out
}

fn scalar_matches(value: f64, refs: &[f64], threshold: f64, compare: SimilarCompare) -> bool {
    let (Some(&low), Some(&high)) = (refs.first(), refs.last()) else {
        return false;
    };
    let slack = |a: f64, b: f64| threshold + 1.0e-5 * a.abs().max(b.abs()) + 1.0e-12;
    match compare {
        SimilarCompare::Greater => value >= low - slack(value, low),
        SimilarCompare::Less => value <= high + slack(value, high),
        SimilarCompare::Equal => {
            let index = refs.partition_point(|&r| r < value);
            [index.checked_sub(1), Some(index)]
                .into_iter()
                .flatten()
                .filter_map(|i| refs.get(i))
                .any(|&r| (value - r).abs() <= slack(value, r))
        }
    }
}

fn unique_directions(directions: impl Iterator<Item = DVec3>) -> Vec<DVec3> {
    let mut seen = BTreeSet::new();
    directions
        .filter(|d| *d != DVec3::ZERO && d.is_finite())
        .filter(|d| {
            let key = (*d * 1.0e6).round().as_i64vec3().to_array();
            seen.insert(key)
        })
        .collect()
}

fn unique_planes(planes: Vec<(DVec3, f64)>) -> Vec<(DVec3, f64)> {
    let mut seen = BTreeSet::new();
    planes
        .into_iter()
        .filter(|(n, d)| *n != DVec3::ZERO && n.is_finite() && d.is_finite())
        .filter(|(n, d)| {
            let key = (
                (*n * 1.0e6).round().as_i64vec3().to_array(),
                (d * 1.0e6).round() as i64,
            );
            seen.insert(key)
        })
        .collect()
}

pub(crate) fn face_normal_f64(mesh: &Mesh, face: usize) -> DVec3 {
    let vertices = &mesh.faces[face];
    let origin = mesh.positions[vertices[0] as usize].as_dvec3();
    let mut normal = DVec3::ZERO;
    for pair in vertices[1..].windows(2) {
        normal += (mesh.positions[pair[0] as usize].as_dvec3() - origin)
            .cross(mesh.positions[pair[1] as usize].as_dvec3() - origin);
    }
    normal.normalize_or_zero()
}

pub(crate) fn face_centroid(mesh: &Mesh, face: usize) -> DVec3 {
    let vertices = &mesh.faces[face];
    vertices
        .iter()
        .map(|&v| mesh.positions[v as usize].as_dvec3())
        .sum::<DVec3>()
        / vertices.len().max(1) as f64
}

fn face_perimeter(mesh: &Mesh, face: usize) -> f64 {
    let vertices = &mesh.faces[face];
    (0..vertices.len())
        .map(|k| {
            mesh.positions[vertices[k] as usize]
                .as_dvec3()
                .distance(mesh.positions[vertices[(k + 1) % vertices.len()] as usize].as_dvec3())
        })
        .sum()
}

/// Area-weighted average of the normals of the faces using `vertex`.
pub(crate) fn vertex_normal(mesh: &Mesh, topology: &MeshTopology, vertex: u32) -> DVec3 {
    topology
        .vertex_faces(vertex)
        .map(|f| polygon_normal(&mesh.positions, &mesh.faces[f]).as_dvec3())
        .sum::<DVec3>()
        .normalize_or_zero()
}

fn bounding_diagonal(mesh: &Mesh) -> f64 {
    let mut low = DVec3::splat(f64::INFINITY);
    let mut high = DVec3::splat(f64::NEG_INFINITY);
    for p in &mesh.positions {
        low = low.min(p.as_dvec3());
        high = high.max(p.as_dvec3());
    }
    if low.cmple(high).all() {
        low.distance(high)
    } else {
        0.0
    }
}

/// A path cost with a total order, for the search queue.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cost(f64);

impl Eq for Cost {}

impl PartialOrd for Cost {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Cost {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Dijkstra's search from `source` to `target` over `nodes` nodes, with
/// `neighbors(node, out)` pushing `(neighbor, step cost)`. Each node is
/// settled once; equal costs settle the lower index first and a node keeps
/// its first-found predecessor, so the path is deterministic. Returns the
/// nodes from `source` to `target`; fails when they are not connected or
/// the search would examine more than [`PATH_WORK_LIMIT`] neighbours.
fn dijkstra(
    kind: &str,
    nodes: usize,
    source: usize,
    target: usize,
    mut neighbors: impl FnMut(usize, &mut Vec<(usize, f64)>),
) -> Result<Vec<usize>> {
    let disconnected = || anyhow::anyhow!("The two {kind} are not connected");
    if source >= nodes || target >= nodes {
        return Err(disconnected());
    }
    let mut work = 0usize;
    let mut distance = vec![f64::INFINITY; nodes];
    let mut previous = vec![usize::MAX; nodes];
    let mut settled = vec![false; nodes];
    let mut queue = BinaryHeap::new();
    let mut scratch = Vec::new();
    distance[source] = 0.0;
    queue.push(Reverse((Cost(0.0), source)));
    while let Some(Reverse((Cost(d), node))) = queue.pop() {
        if settled[node] {
            continue;
        }
        settled[node] = true;
        if node == target {
            break;
        }
        scratch.clear();
        neighbors(node, &mut scratch);
        work += scratch.len();
        ensure!(
            work <= PATH_WORK_LIMIT,
            "The path search is too large; pick closer {kind}"
        );
        for &(next, step) in &scratch {
            if next >= nodes || settled[next] {
                continue;
            }
            let candidate = d + step.max(0.0);
            if candidate < distance[next] {
                distance[next] = candidate;
                previous[next] = node;
                queue.push(Reverse((Cost(candidate), next)));
            }
        }
    }
    if !settled[target] {
        return Err(disconnected());
    }
    let mut path = vec![target];
    let mut node = target;
    while node != source {
        node = previous[node];
        if node == usize::MAX || path.len() > nodes {
            return Err(disconnected());
        }
        path.push(node);
    }
    path.reverse();
    Ok(path)
}
