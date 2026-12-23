//! Subdivision Surface modifier and the shared subdivision step.
use super::{EvalMode, util};
use crate::{Mesh, MeshBuilder, MeshTopology};
use anyhow::{Result, ensure};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Most subdivision levels (each level multiplies the face count by about
/// four, so the geometry limit usually binds first).
pub const MAX_SUBDIVISION_LEVELS: u32 = 6;

/// How new vertices are placed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubdivisionType {
    /// Catmull-Clark smoothing with the cubic B-spline boundary rule.
    #[default]
    CatmullClark,
    /// Split faces into quads without moving anything (Blender's "Simple").
    Simple,
}

/// Blender's Subdivision Surface modifier.
///
/// Each level splits every n-gon into n quads and, for Catmull-Clark,
/// smooths positions. Boundaries follow the cubic boundary rule
/// ("Boundary Smooth: All"); `keep_corners` pins boundary vertices used by a
/// single face ("Keep Corners"). UVs and weights interpolate linearly within
/// each face (Blender's "UV Smooth: None"); seam and sharp flags follow
/// split edges. Limit-surface projection and creases are not supported.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubdivisionModifier {
    /// Levels in the viewport (0 to 6).
    pub levels: u32,
    /// Levels for render evaluation (0 to 6).
    pub render_levels: u32,
    pub subdivision_type: SubdivisionType,
    pub keep_corners: bool,
}

impl Default for SubdivisionModifier {
    fn default() -> Self {
        Self {
            levels: 1,
            render_levels: 2,
            subdivision_type: SubdivisionType::CatmullClark,
            keep_corners: false,
        }
    }
}

impl SubdivisionModifier {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.levels <= MAX_SUBDIVISION_LEVELS && self.render_levels <= MAX_SUBDIVISION_LEVELS,
            "Subdivision levels must be between 0 and {MAX_SUBDIVISION_LEVELS}"
        );
        Ok(())
    }

    /// The level used in `mode`.
    pub fn levels_for(&self, mode: EvalMode) -> u32 {
        match mode {
            EvalMode::Viewport => self.levels,
            EvalMode::Render => self.render_levels,
        }
    }

    pub(crate) fn apply(&self, mesh: &Mesh, mode: EvalMode) -> Result<Mesh> {
        self.validate()?;
        let levels = self.levels_for(mode);
        if levels == 0 {
            return Ok(mesh.clone());
        }
        // Estimate the final size before doing any work: the first level
        // makes one quad per corner, each later level four per quad.
        let corners: u128 = mesh.faces.iter().map(|face| face.len() as u128).sum();
        let faces = corners << (2 * (levels - 1));
        util::ensure_budget(faces + 2, faces)?;
        let mut current = subdivide_once(mesh, self.subdivision_type, self.keep_corners)?;
        for _ in 1..levels {
            current = subdivide_once(&current, self.subdivision_type, self.keep_corners)?;
        }
        current.validate()?;
        Ok(current)
    }
}

/// One subdivision step without validating the output. The input must be a
/// valid mesh. Every face becomes one quad per corner.
pub(crate) fn subdivide_once(
    mesh: &Mesh,
    subdivision_type: SubdivisionType,
    keep_corners: bool,
) -> Result<Mesh> {
    let output_faces: usize = mesh.faces.iter().map(Vec::len).sum();
    ensure!(
        output_faces <= super::MAX_EVALUATED_FACES,
        "Subdivision would exceed the two million face limit"
    );
    let topology = MeshTopology::new(mesh);
    let edge_count = topology.edge_count();
    ensure!(
        mesh.positions.len() + edge_count + mesh.faces.len() <= super::MAX_EVALUATED_VERTICES,
        "Subdivision would exceed the two million vertex limit"
    );
    let smooth = subdivision_type == SubdivisionType::CatmullClark;
    let positions = &mesh.positions;
    let face_points: Vec<Vec3> = mesh
        .faces
        .iter()
        .map(|face| face.iter().map(|&i| positions[i as usize]).sum::<Vec3>() / face.len() as f32)
        .collect();
    let mut builder = MeshBuilder::new(mesh);
    for (index, &point) in positions.iter().enumerate() {
        let vertex = index as u32;
        let position = if smooth {
            smoothed_vertex(mesh, &topology, &face_points, vertex, keep_corners)
        } else {
            point
        };
        builder.add_vertex(position, &[(vertex, 1.0)]);
    }
    // Number edge points in sorted edge order so the output does not depend
    // on face order.
    let mut order: Vec<usize> = (0..edge_count).collect();
    order.sort_unstable_by_key(|&edge| topology.edge(edge));
    let mut edge_vertex = vec![0u32; edge_count];
    for edge in order {
        let [a, b] = topology.edge(edge);
        let midpoint = positions[a as usize] + positions[b as usize];
        let point = if smooth && topology.edge_face_count(edge) == 2 {
            let mut faces = topology.edge_faces(edge);
            match (faces.next(), faces.next()) {
                (Some(first), Some(second)) => {
                    (midpoint + face_points[first] + face_points[second]) * 0.25
                }
                _ => midpoint * 0.5,
            }
        } else {
            midpoint * 0.5
        };
        edge_vertex[edge] = builder.add_vertex(point, &[(a, 0.5), (b, 0.5)]);
    }
    let face_offset = builder.vertex_count() as u32;
    let mut mix = Vec::new();
    for (index, face) in mesh.faces.iter().enumerate() {
        mix.clear();
        if builder.tracking() {
            let weight = 1.0 / face.len() as f32;
            mix.extend(face.iter().map(|&v| (v, weight)));
        }
        builder.add_vertex(face_points[index], &mix);
    }
    for (index, face) in mesh.faces.iter().enumerate() {
        let edges = topology.face_edges(index);
        let n = face.len();
        for corner in 0..n {
            builder.add_face(
                vec![
                    face[corner],
                    edge_vertex[edges[corner] as usize],
                    face_offset + index as u32,
                    edge_vertex[edges[(corner + n - 1) % n] as usize],
                ],
                Some(index),
            );
        }
    }
    Ok(builder.finish_unchecked())
}

/// The Catmull-Clark position of an original vertex.
fn smoothed_vertex(
    mesh: &Mesh,
    topology: &MeshTopology,
    face_points: &[Vec3],
    vertex: u32,
    keep_corners: bool,
) -> Vec3 {
    let point = mesh.positions[vertex as usize];
    let edges = topology.vertex_edges(vertex);
    if edges.is_empty() {
        return point;
    }
    let mut boundary = [0u32; 2];
    let mut boundary_count = 0;
    let mut manifold = true;
    for &edge in edges {
        match topology.edge_face_count(edge as usize) {
            1 => {
                if boundary_count < 2 {
                    boundary[boundary_count] = topology.other_vertex(edge as usize, vertex);
                }
                boundary_count += 1;
            }
            2 => {}
            _ => manifold = false,
        }
    }
    if boundary_count == 2 {
        if keep_corners && topology.vertex_corners(vertex).len() == 1 {
            return point;
        }
        return (point * 6.0
            + mesh.positions[boundary[0] as usize]
            + mesh.positions[boundary[1] as usize])
            / 8.0;
    }
    if boundary_count == 0 && manifold && topology.vertex_corners(vertex).len() == edges.len() {
        let n = edges.len() as f32;
        let f = topology
            .vertex_faces(vertex)
            .map(|face| face_points[face])
            .sum::<Vec3>()
            / n;
        let r = topology
            .vertex_neighbors(vertex)
            .map(|other| (point + mesh.positions[other as usize]) * 0.5)
            .sum::<Vec3>()
            / n;
        return (f + 2.0 * r + (n - 3.0) * point) / n;
    }
    point
}
