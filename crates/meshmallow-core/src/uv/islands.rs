//! UV islands (faces joined by matching UVs), seam charts (faces joined by
//! non-seam manifold edges) and Seams from Islands.
use super::{UV_CONNECT_LIMIT, UnionFind, collect_groups, edge_seams, glue_partners, query_faces};
use crate::{Mesh, MeshTopology};
use anyhow::{Result, ensure};
use glam::Vec2;
use std::collections::BTreeSet;

fn same_uv(a: Vec2, b: Vec2) -> bool {
    (a - b).abs().max_element() <= UV_CONNECT_LIMIT
}

/// Whether the UVs of the two face sides at corners `a` and `b` (both using
/// the same edge) agree at both edge ends.
fn corners_share_uvs(topology: &MeshTopology, uvs: &[Vec<Vec2>], a: usize, b: usize) -> bool {
    let uv = |corner: usize| -> Option<Vec2> {
        let face = topology.corner_face(corner);
        uvs.get(face)?.get(topology.corner_local(corner)).copied()
    };
    let (a_next, b_next) = (topology.next_corner(a), topology.next_corner(b));
    // Pair each end of `a`'s side with the corner of `b`'s side at the same vertex.
    let (b_at_a, b_at_a_next) = if topology.corner_vertex(b) == topology.corner_vertex(a) {
        (b, b_next)
    } else {
        (b_next, b)
    };
    match (uv(a), uv(a_next), uv(b_at_a), uv(b_at_a_next)) {
        (Some(p), Some(q), Some(r), Some(s)) => same_uv(p, r) && same_uv(q, s),
        _ => false,
    }
}

/// Islands of the faces in `mask` under `uvs`: faces joined through edges
/// whose corner UVs match on both sides.
pub(crate) fn islands_of(
    topology: &MeshTopology,
    mask: &[bool],
    uvs: &[Vec<Vec2>],
) -> Vec<Vec<usize>> {
    let mut sets = UnionFind::new(mask.len());
    for edge in 0..topology.edge_count() {
        let corners = topology.edge_corners(edge);
        for (i, &a) in corners.iter().enumerate() {
            for &b in &corners[i + 1..] {
                let (a, b) = (a as usize, b as usize);
                let (fa, fb) = (topology.corner_face(a), topology.corner_face(b));
                if fa != fb && mask[fa] && mask[fb] && corners_share_uvs(topology, uvs, a, b) {
                    sets.union(fa, fb);
                }
            }
        }
    }
    collect_groups(&mut sets, mask)
}

/// Charts of the faces in `mask`: faces joined through edges that are not
/// seams, are used by exactly two faces of the mask, and are wound
/// consistently.
pub(crate) fn charts_of(mesh: &Mesh, topology: &MeshTopology, mask: &[bool]) -> Vec<Vec<usize>> {
    let seams = edge_seams(mesh, topology);
    let partners = glue_partners(topology, mask, &seams);
    let mut sets = UnionFind::new(mask.len());
    for [a, b] in partners {
        if a != u32::MAX {
            sets.union(
                topology.corner_face(a as usize),
                topology.corner_face(b as usize),
            );
        }
    }
    collect_groups(&mut sets, mask)
}

impl Mesh {
    /// UV islands of UV map `map` (an index into `attributes.uv_maps`):
    /// groups of faces connected through edges whose two corner UVs match on
    /// both sides (within 1e-5). Considers only `faces` (an empty set means
    /// every face; indices that do not exist are ignored). Islands are
    /// ordered by their smallest face and list faces ascending. Returns no
    /// islands when the map does not exist.
    ///
    /// Blender: the islands the UV editor selects with Select Linked.
    pub fn uv_islands(&self, faces: &BTreeSet<usize>, map: usize) -> Vec<Vec<usize>> {
        let Some(map) = self.attributes.uv_maps.get(map) else {
            return Vec::new();
        };
        let mask = query_faces(self, faces);
        let topology = MeshTopology::new(self);
        islands_of(&topology, &mask, &map.uvs)
    }

    /// Seam charts: groups of faces connected through edges that are not
    /// marked as seams, are shared by exactly two faces of the set, and are
    /// wound consistently by both. These are the pieces [`Mesh::unwrap`]
    /// flattens; each becomes one UV island. Considers only `faces` (empty
    /// means every face; indices that do not exist are ignored). Charts are
    /// ordered by their smallest face and list faces ascending.
    pub fn seam_charts(&self, faces: &BTreeSet<usize>) -> Vec<Vec<usize>> {
        let mask = query_faces(self, faces);
        let topology = MeshTopology::new(self);
        charts_of(self, &topology, &mask)
    }

    /// Mark every edge on a UV island boundary of the active UV map as a
    /// seam: edges shared by faces whose corner UVs differ across it. Edges
    /// used by a single face are left alone, and existing seams are kept.
    /// Returns how many edges were newly marked. Fails without changing the
    /// mesh when the mesh has no UV map or is invalid.
    ///
    /// Blender: UV > Seams from Islands.
    pub fn seams_from_islands(&mut self) -> Result<usize> {
        self.validate()?;
        let map = self
            .active_uv_map()
            .ok_or_else(|| anyhow::anyhow!("Mesh has no UV map"))?;
        let topology = MeshTopology::new(self);
        let mut marked = Vec::new();
        for edge in 0..topology.edge_count() {
            let corners = topology.edge_corners(edge);
            let split = corners.iter().enumerate().any(|(i, &a)| {
                corners[i + 1..]
                    .iter()
                    .any(|&b| !corners_share_uvs(&topology, &map.uvs, a as usize, b as usize))
            });
            if split && !self.attributes.seams.contains(&topology.edge(edge)) {
                marked.push(topology.edge(edge));
            }
        }
        ensure!(
            marked.len() <= super::GEOMETRY_LIMIT,
            "Too many seams to mark"
        );
        let count = marked.len();
        self.attributes.seams.extend(marked);
        Ok(count)
    }
}
