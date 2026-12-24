//! A chart prepared for flattening.
//!
//! A chart's *local vertices* are groups of face corners at one mesh vertex
//! joined through glued (non-seam, manifold, consistently wound) edges, so a
//! vertex on a seam becomes one local vertex per side, and every local vertex
//! is a full or half disc. Unglued half-edges form the boundary loops. From
//! the Euler characteristic the chart's genus follows; charts that are not
//! discs (closed charts and charts with handles) are cut along extra edges
//! until they are.
use super::UnionFind;
use crate::{Mesh, MeshTopology, mesh::Triangulation, topology::FxHashMap};
use anyhow::{Result, ensure};
use glam::DVec3;
use std::{cmp::Reverse, collections::BinaryHeap};

const NONE: u32 = u32::MAX;

/// One chart of an unwrap, with its local vertices and boundary.
pub(crate) struct Chart {
    /// Mesh faces, ascending.
    pub faces: Vec<usize>,
    /// Chart face `i` owns chart corners `face_offsets[i]..face_offsets[i + 1]`,
    /// in the face's corner order.
    pub face_offsets: Vec<usize>,
    /// Local vertex of each chart corner.
    pub corner_vertex: Vec<u32>,
    /// Next chart corner around the same face.
    next: Vec<u32>,
    /// Chart face of each chart corner.
    corner_face: Vec<u32>,
    /// Chart corner across the glued half-edge leaving each corner, or NONE.
    partner: Vec<u32>,
    /// Topology edge of the half-edge leaving each corner.
    corner_edge: Vec<u32>,
    /// Position of each local vertex.
    pub positions: Vec<DVec3>,
    /// Boundary loops: `loop[i] -> loop[i + 1]` is a boundary half-edge.
    pub loops: Vec<Vec<u32>>,
    /// Genus from the Euler characteristic.
    pub genus: i64,
}

/// Shortest paths over a chart's glued edges.
struct Paths {
    /// The glued edges, as `Chart::glued_edges` gives them.
    edges: Vec<(u32, u32, u32)>,
    /// Per local vertex, the distance to the nearest source.
    distance: Vec<f64>,
    /// Per local vertex, the edge towards it (`NONE` at a source).
    via: Vec<u32>,
}

impl Paths {
    /// The reachable vertex farthest from the sources.
    fn farthest(&self) -> usize {
        let mut best = 0;
        for (vertex, &d) in self.distance.iter().enumerate() {
            if d.is_finite() && (d > self.distance[best] || !self.distance[best].is_finite()) {
                best = vertex;
            }
        }
        best
    }
}

impl Chart {
    /// Build the chart of `faces` (one seam chart). `slot[f]` is the index of
    /// mesh face `f` in `faces`; `partners` are the glue partners of every
    /// topology edge; edges flagged in `cut` are not glued.
    pub fn build(
        mesh: &Mesh,
        topology: &MeshTopology,
        faces: Vec<usize>,
        slot: &[u32],
        partners: &[[u32; 2]],
        cut: &[bool],
    ) -> Result<Self> {
        let mut face_offsets = Vec::with_capacity(faces.len() + 1);
        let mut total = 0usize;
        for &face in &faces {
            face_offsets.push(total);
            total += topology.face_size(face);
        }
        face_offsets.push(total);
        let mut next = vec![0u32; total];
        let mut corner_face = vec![0u32; total];
        let mut corner_edge = vec![0u32; total];
        let mut partner = vec![NONE; total];
        for (index, &face) in faces.iter().enumerate() {
            let (start, end) = (face_offsets[index], face_offsets[index + 1]);
            let first = topology.corner_offset(face);
            for chart_corner in start..end {
                let corner = first + (chart_corner - start);
                next[chart_corner] = if chart_corner + 1 == end {
                    start as u32
                } else {
                    chart_corner as u32 + 1
                };
                corner_face[chart_corner] = index as u32;
                let edge = topology.corner_edge(corner);
                corner_edge[chart_corner] = edge as u32;
                let [a, b] = partners[edge];
                if a == NONE || cut[edge] {
                    continue;
                }
                let other = if a as usize == corner { b } else { a } as usize;
                let other_face = topology.corner_face(other);
                let other_slot = slot[other_face] as usize;
                ensure!(
                    faces.get(other_slot) == Some(&other_face),
                    "UV chart is inconsistent"
                );
                partner[chart_corner] =
                    (face_offsets[other_slot] + topology.corner_local(other)) as u32;
            }
        }
        // Weld corners across glued edges into local vertices.
        let mut sets = UnionFind::new(total);
        for corner in 0..total {
            let other = partner[corner];
            if other != NONE && (corner as u32) < other {
                sets.union(corner, next[other as usize] as usize);
                sets.union(next[corner] as usize, other as usize);
            }
        }
        let mut root_vertex = vec![NONE; total];
        let mut corner_vertex = vec![0u32; total];
        let mut positions = Vec::new();
        for (index, &face) in faces.iter().enumerate() {
            for (k, &mesh_vertex) in mesh.faces[face].iter().enumerate() {
                let corner = face_offsets[index] + k;
                let root = sets.find(corner);
                if root_vertex[root] == NONE {
                    root_vertex[root] = positions.len() as u32;
                    positions.push(mesh.positions[mesh_vertex as usize].as_dvec3());
                }
                corner_vertex[corner] = root_vertex[root];
            }
        }
        let vertex_count = positions.len();
        let mut boundary_next = vec![NONE; vertex_count];
        let mut boundary_edges = 0usize;
        let mut glued = 0usize;
        for corner in 0..total {
            if partner[corner] != NONE {
                glued += 1;
                continue;
            }
            let from = corner_vertex[corner] as usize;
            ensure!(
                boundary_next[from] == NONE,
                "UV chart has a non-manifold vertex"
            );
            boundary_next[from] = corner_vertex[next[corner] as usize];
            boundary_edges += 1;
        }
        let mut loops = Vec::new();
        let mut visited = vec![false; vertex_count];
        for start in 0..vertex_count {
            if boundary_next[start] == NONE || visited[start] {
                continue;
            }
            let mut boundary = Vec::new();
            let mut vertex = start;
            loop {
                ensure!(
                    !visited[vertex] && boundary.len() < vertex_count,
                    "UV chart boundary is not a simple loop"
                );
                visited[vertex] = true;
                boundary.push(vertex as u32);
                vertex = boundary_next[vertex] as usize;
                ensure!(vertex != NONE as usize, "UV chart boundary is open");
                if vertex == start {
                    break;
                }
            }
            loops.push(boundary);
        }
        let edges = glued / 2 + boundary_edges;
        let euler = vertex_count as i64 - edges as i64 + faces.len() as i64;
        let genus = (2 - euler - loops.len() as i64) / 2;
        Ok(Self {
            faces,
            face_offsets,
            corner_vertex,
            next,
            corner_face,
            partner,
            corner_edge,
            positions,
            loops,
            genus,
        })
    }

    /// A topological disc, possibly with holes: has a boundary and no handles.
    pub fn is_disc(&self) -> bool {
        !self.loops.is_empty() && self.genus == 0
    }

    /// Glued edges as `(chart corner, from, to)` with `from`/`to` local
    /// vertices, one entry per glued pair.
    fn glued_edges(&self) -> Vec<(u32, u32, u32)> {
        (0..self.partner.len())
            .filter(|&corner| {
                let other = self.partner[corner];
                other != NONE && (corner as u32) < other
            })
            .map(|corner| {
                (
                    corner as u32,
                    self.corner_vertex[corner],
                    self.corner_vertex[self.next[corner] as usize],
                )
            })
            .collect()
    }

    /// Topology edges to cut so the chart becomes a disc. A closed chart of
    /// genus 0 is cut along the shortest path between its two (approximately)
    /// farthest vertices; a chart with handles is cut along a tree-cotree cut
    /// graph (the glued edges not crossed by a spanning tree of the faces,
    /// with dangling branches pruned), which also joins any holes to the
    /// outer boundary.
    pub fn cut_edges(&self) -> Vec<u32> {
        if self.loops.is_empty() && self.genus == 0 {
            self.farthest_path_cut()
        } else {
            self.cut_graph()
        }
    }

    fn farthest_path_cut(&self) -> Vec<u32> {
        let first = self.shortest_paths(&[0]).farthest();
        self.path_cut(&[first as u32])
    }

    /// Whether every boundary loop is a single cut edge seen from both sides.
    /// Such a chart has no outline: whatever flattens it folds one side onto
    /// the other, along the line that edge becomes.
    pub fn is_slit(&self) -> bool {
        self.loops.iter().all(|boundary| boundary.len() < 3)
    }

    /// Topology edges that continue the cut of a [`Chart::is_slit`] chart to
    /// the vertex farthest from it, so it opens up. The path leaves the
    /// boundary at once, so it cannot cut a piece off.
    pub fn slit_extension(&self) -> Vec<u32> {
        let boundary: Vec<u32> = self.loops.iter().flatten().copied().collect();
        self.path_cut(&boundary)
    }

    /// Topology edges along the shortest path from any of `sources` to the
    /// vertex farthest from them all.
    fn path_cut(&self, sources: &[u32]) -> Vec<u32> {
        let paths = self.shortest_paths(sources);
        let mut vertex = paths.farthest();
        let mut cut = Vec::new();
        while cut.len() <= self.positions.len() {
            let edge = paths.via[vertex];
            if edge == NONE {
                break;
            }
            let (corner, a, b) = paths.edges[edge as usize];
            cut.push(self.corner_edge[corner as usize]);
            vertex = if a as usize == vertex { b } else { a } as usize;
        }
        cut
    }

    /// Shortest paths along glued edges from the nearest of `sources`.
    fn shortest_paths(&self, sources: &[u32]) -> Paths {
        let edges = self.glued_edges();
        let vertex_count = self.positions.len();
        let mut offsets = vec![0usize; vertex_count + 1];
        for &(_, a, b) in &edges {
            offsets[a as usize + 1] += 1;
            offsets[b as usize + 1] += 1;
        }
        for i in 0..vertex_count {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor = offsets.clone();
        let mut adjacency = vec![(0u32, 0u32); offsets[vertex_count]];
        for (index, &(_, a, b)) in edges.iter().enumerate() {
            adjacency[cursor[a as usize]] = (b, index as u32);
            cursor[a as usize] += 1;
            adjacency[cursor[b as usize]] = (a, index as u32);
            cursor[b as usize] += 1;
        }
        let length = |index: usize| {
            let (_, a, b) = edges[index];
            self.positions[a as usize].distance(self.positions[b as usize])
        };
        let mut distance = vec![f64::INFINITY; vertex_count];
        let mut via = vec![NONE; vertex_count];
        let mut heap = BinaryHeap::new();
        for &source in sources {
            distance[source as usize] = 0.0;
            heap.push(Reverse((0u64, source)));
        }
        while let Some(Reverse((key, vertex))) = heap.pop() {
            let vertex = vertex as usize;
            if f64::from_bits(key) > distance[vertex] {
                continue;
            }
            for &(other, edge) in &adjacency[offsets[vertex]..offsets[vertex + 1]] {
                let candidate = distance[vertex] + length(edge as usize);
                if candidate < distance[other as usize] {
                    distance[other as usize] = candidate;
                    via[other as usize] = edge;
                    // Non-negative floats order like their bit patterns.
                    heap.push(Reverse((candidate.to_bits(), other)));
                }
            }
        }
        Paths {
            edges,
            distance,
            via,
        }
    }

    fn cut_graph(&self) -> Vec<u32> {
        let face_count = self.faces.len();
        let mut in_tree = vec![false; self.partner.len()];
        let mut reached = vec![false; face_count];
        let mut queue = std::collections::VecDeque::new();
        for seed in 0..face_count {
            if reached[seed] {
                continue;
            }
            reached[seed] = true;
            queue.push_back(seed);
            while let Some(face) = queue.pop_front() {
                for corner in self.face_offsets[face]..self.face_offsets[face + 1] {
                    let other = self.partner[corner];
                    if other == NONE {
                        continue;
                    }
                    let neighbor = self.corner_face[other as usize] as usize;
                    if !reached[neighbor] {
                        reached[neighbor] = true;
                        in_tree[corner] = true;
                        in_tree[other as usize] = true;
                        queue.push_back(neighbor);
                    }
                }
            }
        }
        let candidates: Vec<(u32, u32, u32)> = self
            .glued_edges()
            .into_iter()
            .filter(|&(corner, _, _)| !in_tree[corner as usize])
            .collect();
        let vertex_count = self.positions.len();
        let mut degree = vec![0u32; vertex_count];
        let mut incident: Vec<Vec<u32>> = vec![Vec::new(); vertex_count];
        for (index, &(_, a, b)) in candidates.iter().enumerate() {
            degree[a as usize] += 1;
            degree[b as usize] += 1;
            incident[a as usize].push(index as u32);
            incident[b as usize].push(index as u32);
        }
        // Boundary half-edges count towards degree but are never pruned.
        for corner in 0..self.partner.len() {
            if self.partner[corner] == NONE {
                degree[self.corner_vertex[corner] as usize] += 1;
                degree[self.corner_vertex[self.next[corner] as usize] as usize] += 1;
            }
        }
        let mut removed = vec![false; candidates.len()];
        let mut stack: Vec<u32> = (0..vertex_count as u32)
            .filter(|&v| degree[v as usize] == 1)
            .collect();
        while let Some(vertex) = stack.pop() {
            if degree[vertex as usize] != 1 {
                continue;
            }
            let Some(&edge) = incident[vertex as usize]
                .iter()
                .find(|&&edge| !removed[edge as usize])
            else {
                continue;
            };
            removed[edge as usize] = true;
            let (_, a, b) = candidates[edge as usize];
            for end in [a, b] {
                degree[end as usize] -= 1;
                if degree[end as usize] == 1 {
                    stack.push(end);
                }
            }
        }
        candidates
            .iter()
            .zip(&removed)
            .filter(|(_, removed)| !**removed)
            .map(|(&(corner, _, _), _)| self.corner_edge[corner as usize])
            .collect()
    }

    /// Triangulate every face (ear clipping, as the mesh renders it) into
    /// local vertex triangles, with each triangle's chart face.
    pub fn triangulate(&self, mesh: &Mesh) -> (Vec<[u32; 3]>, Vec<u32>) {
        let corner_count = self.corner_vertex.len();
        let mut triangles = Vec::with_capacity(corner_count);
        let mut triangle_face = Vec::with_capacity(corner_count);
        let mut clipper = CornerTriangulator::default();
        for (index, &face) in self.faces.iter().enumerate() {
            let start = self.face_offsets[index];
            for &[a, b, c] in clipper.triangulate(mesh, face) {
                let local = |k: u32| self.corner_vertex[start + k as usize];
                triangles.push([local(a), local(b), local(c)]);
                triangle_face.push(index as u32);
            }
        }
        (triangles, triangle_face)
    }
}

/// Triangulates faces into triangles of corner positions (indices into the
/// face), reusing scratch storage.
#[derive(Default)]
pub(crate) struct CornerTriangulator {
    scratch: Triangulation,
    lookup: FxHashMap<u32, u32>,
    triangles: Vec<[u32; 3]>,
}

impl CornerTriangulator {
    /// Ear-clipped triangles of `face` as corner positions, as the mesh
    /// renders it; a fan if the face does not clip (not reachable for valid
    /// meshes).
    pub fn triangulate(&mut self, mesh: &Mesh, face: usize) -> &[[u32; 3]] {
        self.triangles.clear();
        let Some(vertices) = mesh.faces.get(face) else {
            return &self.triangles;
        };
        let n = vertices.len();
        if n < 3 {
            return &self.triangles;
        }
        if n == 3 {
            self.triangles.push([0, 1, 2]);
            return &self.triangles;
        }
        let clipped = mesh.triangulate_face(vertices, &mut self.scratch);
        if clipped.len() + 2 != n {
            for k in 1..n as u32 - 1 {
                self.triangles.push([0, k, k + 1]);
            }
            return &self.triangles;
        }
        if n > 16 {
            self.lookup.clear();
            self.lookup.extend(
                vertices
                    .iter()
                    .enumerate()
                    .map(|(k, &vertex)| (vertex, k as u32)),
            );
        }
        let lookup = &self.lookup;
        let position = |vertex: u32| -> u32 {
            if n <= 16 {
                vertices.iter().position(|&v| v == vertex).unwrap_or(0) as u32
            } else {
                lookup.get(&vertex).copied().unwrap_or(0)
            }
        };
        self.triangles
            .extend(clipped.iter().map(|triangle| triangle.map(position)));
        &self.triangles
    }
}

/// Unsigned angles at the three corners of a 3D triangle.
pub(crate) fn triangle_angles(a: DVec3, b: DVec3, c: DVec3) -> [f64; 3] {
    let angle = |p: DVec3, q: DVec3, r: DVec3| {
        let (u, v) = (q - p, r - p);
        u.cross(v).length().atan2(u.dot(v))
    };
    [angle(a, b, c), angle(b, c, a), angle(c, a, b)]
}

/// Total 3D length of a boundary loop.
pub(crate) fn loop_length(boundary: &[u32], positions: &[DVec3]) -> f64 {
    (0..boundary.len())
        .map(|i| {
            positions[boundary[i] as usize]
                .distance(positions[boundary[(i + 1) % boundary.len()] as usize])
        })
        .sum()
}

/// Fill a hole loop with triangles by repeatedly clipping the corner with
/// the smallest 3D angle (Blender's hole filling). The triangles are wound to
/// match the chart. Loops shorter than three vertices (slits) are left open.
pub(crate) fn fill_hole(boundary: &[u32], positions: &[DVec3]) -> Vec<[u32; 3]> {
    let n = boundary.len();
    if n < 3 {
        return Vec::new();
    }
    let mut prev: Vec<usize> = (0..n).map(|i| (i + n - 1) % n).collect();
    let mut next: Vec<usize> = (0..n).map(|i| (i + 1) % n).collect();
    let mut version = vec![0u32; n];
    let angle = |i: usize, prev: &[usize], next: &[usize]| -> f64 {
        let p = positions[boundary[i] as usize];
        let a = positions[boundary[prev[i]] as usize] - p;
        let b = positions[boundary[next[i]] as usize] - p;
        a.cross(b).length().atan2(a.dot(b))
    };
    let mut heap = BinaryHeap::new();
    for i in 0..n {
        heap.push(Reverse((angle(i, &prev, &next).to_bits(), i, 0u32)));
    }
    let mut triangles = Vec::with_capacity(n - 2);
    let mut remaining = n;
    while remaining > 3 {
        let Some(Reverse((_, i, stamp))) = heap.pop() else {
            break;
        };
        if stamp != version[i] {
            continue;
        }
        let (a, c) = (prev[i], next[i]);
        triangles.push([boundary[a], boundary[c], boundary[i]]);
        next[a] = c;
        prev[c] = a;
        version[i] = u32::MAX;
        remaining -= 1;
        for j in [a, c] {
            version[j] += 1;
            heap.push(Reverse((angle(j, &prev, &next).to_bits(), j, version[j])));
        }
    }
    if let Some(i) = (0..n).find(|&i| version[i] != u32::MAX) {
        triangles.push([boundary[prev[i]], boundary[next[i]], boundary[i]]);
    }
    triangles
}
