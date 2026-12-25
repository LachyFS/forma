//! The ordered fan of faces and edges around a beveled vertex.
use crate::{Mesh, MeshTopology};
use anyhow::{Result, ensure};
use glam::DVec3;

/// Cosine of 1 degree: faces closer than this to one plane count as flat, with
/// room for the rounding of imported triangles.
const FLAT_COS: f64 = 0.999_847_695;

/// Faces and edges around one vertex in counter-clockwise order, seen from
/// the front of the faces. Face `k` lies between edge `k` (its outgoing edge
/// at the vertex) and edge `k + 1` (its incoming edge). A closed fan has as
/// many edges as faces; an open fan (a boundary vertex) has one edge more
/// than faces, and its first and last edges are boundary edges.
#[derive(Clone, Debug)]
pub(super) struct Fan {
    pub vertex: u32,
    pub position: DVec3,
    pub closed: bool,
    /// Global corner (see [`MeshTopology`]) of each fan face at the vertex.
    pub corners: Vec<usize>,
    pub faces: Vec<usize>,
    /// Topology edge index of each fan edge.
    pub edges: Vec<usize>,
    /// The far endpoint of each fan edge.
    pub others: Vec<u32>,
    /// Unit direction of each fan edge, from the vertex.
    pub dirs: Vec<DVec3>,
    pub lengths: Vec<f64>,
    /// Unit normal of each fan face.
    pub normals: Vec<DVec3>,
}

impl Fan {
    /// Order the faces around `vertex`. Rejects non-manifold or
    /// inconsistently wound surroundings and zero-length edges.
    pub fn build(mesh: &Mesh, topology: &MeshTopology, vertex: u32) -> Result<Self> {
        let at_vertex = topology.vertex_corners(vertex);
        ensure!(
            !at_vertex.is_empty(),
            "Vertex {vertex} is not part of any face"
        );
        for &edge in topology.vertex_edges(vertex) {
            let edge = edge as usize;
            let uses = topology.edge_corners(edge);
            ensure!(
                uses.len() <= 2,
                "Bevel needs a manifold surface: an edge at vertex {vertex} is shared by more than two faces"
            );
            if uses.len() == 2 {
                ensure!(
                    topology.corner_vertex(uses[0] as usize)
                        != topology.corner_vertex(uses[1] as usize),
                    "Bevel needs consistently oriented faces around vertex {vertex}; recalculate normals first"
                );
            }
        }
        let start = at_vertex
            .iter()
            .map(|&c| c as usize)
            .find(|&c| topology.is_boundary_edge(topology.corner_edge(c)))
            .unwrap_or(at_vertex[0] as usize);
        let mut corners = Vec::with_capacity(at_vertex.len());
        let mut corner = start;
        let closed = loop {
            corners.push(corner);
            ensure!(
                corners.len() <= at_vertex.len(),
                "Bevel needs a manifold surface around vertex {vertex}"
            );
            let previous = topology.prev_corner(corner);
            let incoming = topology.corner_edge(previous);
            let Some(next) = topology
                .edge_corners(incoming)
                .iter()
                .map(|&c| c as usize)
                .find(|&c| c != previous)
            else {
                break false;
            };
            if next == start {
                break true;
            }
            corner = next;
        };
        ensure!(
            corners.len() == at_vertex.len(),
            "Vertex {vertex} joins separate surfaces (a non-manifold vertex); bevel needs one fan of faces around it"
        );
        let mut edges: Vec<usize> = corners.iter().map(|&c| topology.corner_edge(c)).collect();
        let mut others: Vec<u32> = corners
            .iter()
            .map(|&c| topology.corner_vertex(topology.next_corner(c)))
            .collect();
        if !closed {
            let last = topology.prev_corner(*corners.last().unwrap_or(&start));
            edges.push(topology.corner_edge(last));
            others.push(topology.corner_vertex(last));
        }
        ensure!(
            edges.len() == topology.vertex_edges(vertex).len(),
            "Vertex {vertex} joins separate surfaces (a non-manifold vertex); bevel needs one fan of faces around it"
        );
        let position = mesh.positions[vertex as usize].as_dvec3();
        let mut dirs = Vec::with_capacity(edges.len());
        let mut lengths = Vec::with_capacity(edges.len());
        for &other in &others {
            let delta = mesh.positions[other as usize].as_dvec3() - position;
            let length = delta.length();
            ensure!(
                length > 1.0e-12 * (1.0 + position.abs().max_element()),
                "Bevel cannot handle the zero-length edge at vertex {vertex}"
            );
            dirs.push(delta / length);
            lengths.push(length);
        }
        let faces: Vec<usize> = corners.iter().map(|&c| topology.corner_face(c)).collect();
        let mut normals = Vec::with_capacity(faces.len());
        for &face in &faces {
            let normal = face_normal(mesh, face);
            ensure!(
                normal != DVec3::ZERO,
                "Bevel cannot handle the zero-area face {face}"
            );
            normals.push(normal);
        }
        Ok(Self {
            vertex,
            position,
            closed,
            corners,
            faces,
            edges,
            others,
            dirs,
            lengths,
            normals,
        })
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    /// The edge after `k` counter-clockwise (wrapping in closed fans).
    pub fn next_edge(&self, k: usize) -> usize {
        if self.closed {
            (k + 1) % self.edges.len()
        } else {
            k + 1
        }
    }

    /// Fan face on the clockwise side of edge `k` (the face whose incoming
    /// edge it is).
    pub fn cw_face(&self, k: usize) -> Option<usize> {
        if self.closed {
            Some((k + self.edges.len() - 1) % self.edges.len())
        } else {
            k.checked_sub(1)
        }
    }

    /// Fan face on the counter-clockwise side of edge `k` (the face whose
    /// outgoing edge it is).
    pub fn ccw_face(&self, k: usize) -> Option<usize> {
        (k < self.faces.len()).then_some(k)
    }

    /// Whether edge `k` only divides a flat area, as the diagonals of a
    /// triangulated face do, rather than marking a crease or a boundary.
    pub fn is_flat(&self, k: usize) -> bool {
        match (self.cw_face(k), self.ccw_face(k)) {
            (Some(a), Some(b)) => self.normals[a].dot(self.normals[b]) > FLAT_COS,
            _ => false,
        }
    }

    /// Direction `d` projected into the plane of fan face `f`.
    pub fn in_plane(&self, d: DVec3, f: usize) -> DVec3 {
        let n = self.normals[f];
        (d - n * d.dot(n)).try_normalize().unwrap_or(d)
    }

    /// Unit vector in fan face `f` perpendicular to edge `k` (one of the
    /// face's two edges at the vertex), pointing into the face.
    pub fn perp_into(&self, k: usize, f: usize) -> DVec3 {
        let n = self.normals[f];
        let d = self.in_plane(self.dirs[k], f);
        if f == k { n.cross(d) } else { d.cross(n) }
    }

    /// Whether the in-plane direction `q` (relative to the vertex) lies in
    /// the angular wedge of fan face `f` between its two edges.
    pub fn in_wedge(&self, f: usize, q: DVec3) -> bool {
        let n = self.normals[f];
        let out = self.in_plane(self.dirs[f], f);
        let inc = self.in_plane(self.dirs[self.next_edge(f)], f);
        let angle = |u: DVec3| {
            let a = out.cross(u).dot(n).atan2(out.dot(u));
            if a < 0.0 {
                a + std::f64::consts::TAU
            } else {
                a
            }
        };
        q.length_squared() > 0.0 && angle(q) <= angle(inc)
    }
}

/// Unit normal of a face in double precision (zero for degenerate faces).
pub(super) fn face_normal(mesh: &Mesh, face: usize) -> DVec3 {
    let vertices = &mesh.faces[face];
    let origin = mesh.positions[vertices[0] as usize].as_dvec3();
    let mut normal = DVec3::ZERO;
    for pair in vertices[1..].windows(2) {
        let a = mesh.positions[pair[0] as usize].as_dvec3() - origin;
        let b = mesh.positions[pair[1] as usize].as_dvec3() - origin;
        normal += a.cross(b);
    }
    normal.try_normalize().unwrap_or(DVec3::ZERO)
}
