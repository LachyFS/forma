//! Read-only adjacency for polygon meshes: unique edges, the face corners
//! using each edge and vertex, and each face's edges, in compact arrays.
//!
//! Corners are numbered globally in face order: face `f` owns corners
//! `corner_offset(f)..corner_offset(f + 1)`, and corner `c` of face `f`
//! is `faces[f][c - corner_offset(f)]`. The edge *leaving* a corner runs
//! from its vertex to the next vertex of the face. Build a topology once per
//! operation; it does not follow later edits to the mesh.
use crate::{Mesh, attributes::edge_key};
use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
};

/// A small, fast, non-cryptographic hasher for integer keys (FxHash).
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    hash: u64,
}

const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.hash = (self.hash.rotate_left(5) ^ value).wrapping_mul(SEED);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

/// `HashMap` with [`FxHasher`].
pub type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[inline]
fn pack(edge: [u32; 2]) -> u64 {
    (u64::from(edge[0]) << 32) | u64::from(edge[1])
}

/// Edge, vertex and corner adjacency of a mesh.
#[derive(Clone, Debug)]
pub struct MeshTopology {
    edges: Vec<[u32; 2]>,
    lookup: FxHashMap<u64, u32>,
    corner_offsets: Vec<u32>,
    corner_vertex: Vec<u32>,
    corner_face: Vec<u32>,
    /// Edge leaving each corner.
    corner_edge: Vec<u32>,
    edge_corner_offsets: Vec<u32>,
    edge_corner_data: Vec<u32>,
    vertex_corner_offsets: Vec<u32>,
    vertex_corner_data: Vec<u32>,
    vertex_edge_offsets: Vec<u32>,
    vertex_edge_data: Vec<u32>,
}

impl MeshTopology {
    /// Build the adjacency of `mesh`. Faces may reference any vertex index
    /// below `positions.len()`; out-of-range indices are skipped.
    pub fn new(mesh: &Mesh) -> Self {
        let vertex_count = mesh.positions.len();
        let corner_total: usize = mesh.faces.iter().map(Vec::len).sum();
        let mut corner_offsets = Vec::with_capacity(mesh.faces.len() + 1);
        let mut corner_vertex = Vec::with_capacity(corner_total);
        let mut corner_face = Vec::with_capacity(corner_total);
        let mut corner_edge = Vec::with_capacity(corner_total);
        let mut edges = Vec::new();
        let mut lookup: FxHashMap<u64, u32> = FxHashMap::default();
        lookup.reserve(corner_total / 2 + 1);
        for (face, vertices) in mesh.faces.iter().enumerate() {
            corner_offsets.push(corner_vertex.len() as u32);
            for (k, &a) in vertices.iter().enumerate() {
                let b = vertices[(k + 1) % vertices.len()];
                corner_vertex.push(a);
                corner_face.push(face as u32);
                let key = edge_key(a, b);
                let next = edges.len() as u32;
                let edge = *lookup.entry(pack(key)).or_insert(next);
                if edge == next {
                    edges.push(key);
                }
                corner_edge.push(edge);
            }
        }
        corner_offsets.push(corner_vertex.len() as u32);

        let (edge_corner_offsets, edge_corner_data) = compress(
            edges.len(),
            corner_edge.iter().enumerate().map(|(c, &e)| (e, c as u32)),
        );
        let (vertex_corner_offsets, vertex_corner_data) = compress(
            vertex_count,
            corner_vertex
                .iter()
                .enumerate()
                .filter(|(_, v)| (**v as usize) < vertex_count)
                .map(|(c, &v)| (v, c as u32)),
        );
        let (vertex_edge_offsets, vertex_edge_data) = compress(
            vertex_count,
            edges.iter().enumerate().flat_map(|(e, &[a, b])| {
                [(a, e as u32), (b, e as u32)]
                    .into_iter()
                    .filter(|(v, _)| (*v as usize) < vertex_count)
            }),
        );
        Self {
            edges,
            lookup,
            corner_offsets,
            corner_vertex,
            corner_face,
            corner_edge,
            edge_corner_offsets,
            edge_corner_data,
            vertex_corner_offsets,
            vertex_corner_data,
            vertex_edge_offsets,
            vertex_edge_data,
        }
    }

    /// Unique edges as sorted vertex pairs, in first-use order.
    pub fn edges(&self) -> &[[u32; 2]] {
        &self.edges
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn edge(&self, edge: usize) -> [u32; 2] {
        self.edges[edge]
    }

    /// Index of the edge between `a` and `b`, if it exists.
    pub fn find_edge(&self, a: u32, b: u32) -> Option<usize> {
        self.lookup.get(&pack(edge_key(a, b))).map(|&e| e as usize)
    }

    /// The endpoint of `edge` that is not `vertex`.
    pub fn other_vertex(&self, edge: usize, vertex: u32) -> u32 {
        let [a, b] = self.edges[edge];
        if a == vertex { b } else { a }
    }

    pub fn face_count(&self) -> usize {
        self.corner_offsets.len() - 1
    }

    pub fn corner_count(&self) -> usize {
        self.corner_vertex.len()
    }

    /// First global corner of `face`; `corner_offset(face_count())` is the total.
    pub fn corner_offset(&self, face: usize) -> usize {
        self.corner_offsets[face] as usize
    }

    /// Number of corners of `face`.
    pub fn face_size(&self, face: usize) -> usize {
        (self.corner_offsets[face + 1] - self.corner_offsets[face]) as usize
    }

    pub fn corner_vertex(&self, corner: usize) -> u32 {
        self.corner_vertex[corner]
    }

    pub fn corner_face(&self, corner: usize) -> usize {
        self.corner_face[corner] as usize
    }

    /// Position of `corner` within its face.
    pub fn corner_local(&self, corner: usize) -> usize {
        corner - self.corner_offsets[self.corner_face[corner] as usize] as usize
    }

    /// The next corner around the same face.
    pub fn next_corner(&self, corner: usize) -> usize {
        let face = self.corner_face[corner] as usize;
        let start = self.corner_offsets[face] as usize;
        let end = self.corner_offsets[face + 1] as usize;
        if corner + 1 == end { start } else { corner + 1 }
    }

    /// The previous corner around the same face.
    pub fn prev_corner(&self, corner: usize) -> usize {
        let face = self.corner_face[corner] as usize;
        let start = self.corner_offsets[face] as usize;
        let end = self.corner_offsets[face + 1] as usize;
        if corner == start { end - 1 } else { corner - 1 }
    }

    /// The edge leaving `corner` (towards the next corner's vertex).
    pub fn corner_edge(&self, corner: usize) -> usize {
        self.corner_edge[corner] as usize
    }

    /// Edges of `face` in corner order: entry `k` joins corners `k` and `k + 1`.
    pub fn face_edges(&self, face: usize) -> &[u32] {
        let start = self.corner_offsets[face] as usize;
        let end = self.corner_offsets[face + 1] as usize;
        &self.corner_edge[start..end]
    }

    /// Corners whose leaving edge is `edge` (one per face side using it).
    pub fn edge_corners(&self, edge: usize) -> &[u32] {
        let start = self.edge_corner_offsets[edge] as usize;
        let end = self.edge_corner_offsets[edge + 1] as usize;
        &self.edge_corner_data[start..end]
    }

    /// Faces using `edge`, one entry per use.
    pub fn edge_faces(&self, edge: usize) -> impl Iterator<Item = usize> + '_ {
        self.edge_corners(edge)
            .iter()
            .map(|&c| self.corner_face[c as usize] as usize)
    }

    /// Number of face sides using `edge`.
    pub fn edge_face_count(&self, edge: usize) -> usize {
        (self.edge_corner_offsets[edge + 1] - self.edge_corner_offsets[edge]) as usize
    }

    /// An edge used by exactly one face.
    pub fn is_boundary_edge(&self, edge: usize) -> bool {
        self.edge_face_count(edge) == 1
    }

    /// An edge used by exactly two faces.
    pub fn is_manifold_edge(&self, edge: usize) -> bool {
        self.edge_face_count(edge) == 2
    }

    /// Corners at `vertex`, one per face use.
    pub fn vertex_corners(&self, vertex: u32) -> &[u32] {
        let v = vertex as usize;
        if v + 1 >= self.vertex_corner_offsets.len() {
            return &[];
        }
        let start = self.vertex_corner_offsets[v] as usize;
        let end = self.vertex_corner_offsets[v + 1] as usize;
        &self.vertex_corner_data[start..end]
    }

    /// Faces using `vertex`.
    pub fn vertex_faces(&self, vertex: u32) -> impl Iterator<Item = usize> + '_ {
        self.vertex_corners(vertex)
            .iter()
            .map(|&c| self.corner_face[c as usize] as usize)
    }

    /// Edges incident to `vertex`.
    pub fn vertex_edges(&self, vertex: u32) -> &[u32] {
        let v = vertex as usize;
        if v + 1 >= self.vertex_edge_offsets.len() {
            return &[];
        }
        let start = self.vertex_edge_offsets[v] as usize;
        let end = self.vertex_edge_offsets[v + 1] as usize;
        &self.vertex_edge_data[start..end]
    }

    /// Vertices sharing an edge with `vertex`.
    pub fn vertex_neighbors(&self, vertex: u32) -> impl Iterator<Item = u32> + '_ {
        self.vertex_edges(vertex)
            .iter()
            .map(move |&e| self.other_vertex(e as usize, vertex))
    }

    /// Whether `vertex` lies on a boundary edge.
    pub fn is_boundary_vertex(&self, vertex: u32) -> bool {
        self.vertex_edges(vertex)
            .iter()
            .any(|&e| self.is_boundary_edge(e as usize))
    }

    /// Faces sharing an edge with `face`, one entry per shared edge use.
    pub fn face_neighbors(&self, face: usize) -> impl Iterator<Item = usize> + '_ {
        self.face_edges(face).iter().flat_map(move |&e| {
            self.edge_faces(e as usize)
                .filter(move |&other| other != face)
        })
    }

    /// The corner of `face` whose leaving edge is `edge`, if any.
    pub fn face_corner_on_edge(&self, face: usize, edge: usize) -> Option<usize> {
        let start = self.corner_offsets[face] as usize;
        self.face_edges(face)
            .iter()
            .position(|&e| e as usize == edge)
            .map(|k| start + k)
    }

    /// For a quad face entered through `edge`, the opposite edge.
    pub fn opposite_quad_edge(&self, face: usize, edge: usize) -> Option<usize> {
        if self.face_size(face) != 4 {
            return None;
        }
        let edges = self.face_edges(face);
        let k = edges.iter().position(|&e| e as usize == edge)?;
        Some(edges[(k + 2) % 4] as usize)
    }

    /// Connected face components (faces joined through shared edges).
    pub fn face_components(&self) -> Vec<Vec<usize>> {
        let mut seen = vec![false; self.face_count()];
        let mut components = Vec::new();
        for seed in 0..self.face_count() {
            if seen[seed] {
                continue;
            }
            seen[seed] = true;
            let mut stack = vec![seed];
            let mut component = Vec::new();
            while let Some(face) = stack.pop() {
                component.push(face);
                for neighbor in self.face_neighbors(face) {
                    if !seen[neighbor] {
                        seen[neighbor] = true;
                        stack.push(neighbor);
                    }
                }
            }
            component.sort_unstable();
            components.push(component);
        }
        components
    }
}

/// Group `(key, value)` pairs by key into CSR arrays.
fn compress(keys: usize, pairs: impl Iterator<Item = (u32, u32)> + Clone) -> (Vec<u32>, Vec<u32>) {
    let mut offsets = vec![0u32; keys + 1];
    for (key, _) in pairs.clone() {
        offsets[key as usize + 1] += 1;
    }
    for i in 0..keys {
        offsets[i + 1] += offsets[i];
    }
    let mut cursor = offsets.clone();
    let mut data = vec![0u32; offsets[keys] as usize];
    for (key, value) in pairs {
        let slot = &mut cursor[key as usize];
        data[*slot as usize] = value;
        *slot += 1;
    }
    (offsets, data)
}
