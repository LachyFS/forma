//! Solidify modifier.
use super::util;
use crate::{Mesh, MeshBuilder, MeshTopology};
use anyhow::{Result, ensure};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Blender's Solidify modifier ("Simple" mode): give a surface thickness by
/// adding an offset copy with reversed winding and, optionally, rim faces
/// along open boundaries.
///
/// The original surface and the new shell are placed along the vertex
/// normals so that `offset = -1` keeps the original surface outermost and
/// grows inwards, `1` grows outwards and `0` centres the shell on it.
/// A closed input gives two closed shells; an open input with `rim_fill`
/// gives one closed, consistently wound solid. A negative thickness swaps
/// the sides and keeps the result outward facing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SolidifyModifier {
    /// Shell thickness in local units (nonzero).
    pub thickness: f32,
    /// Where the shell sits relative to the surface, from -1 to 1.
    pub offset: f32,
    /// Scale each vertex's offset so faces stay `thickness` apart at
    /// corners (Blender's "Even Thickness").
    pub even_thickness: bool,
    /// Close open boundaries with rim faces.
    pub rim_fill: bool,
    /// Output only the rim faces.
    pub rim_only: bool,
    /// Reverse every output face.
    pub flip_normals: bool,
    /// Scale thickness per vertex by this weight layer.
    pub vertex_group: Option<String>,
    pub invert_vertex_group: bool,
    /// Thickness factor for vertices with zero weight (Blender's "Factor").
    pub vertex_group_factor: f32,
}

impl Default for SolidifyModifier {
    fn default() -> Self {
        Self {
            thickness: 0.01,
            offset: -1.0,
            even_thickness: false,
            rim_fill: true,
            rim_only: false,
            flip_normals: false,
            vertex_group: None,
            invert_vertex_group: false,
            vertex_group_factor: 0.0,
        }
    }
}

impl SolidifyModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.thickness, -1.0e4, 1.0e4, "Thickness")?;
        ensure!(self.thickness.abs() > 1.0e-6, "Thickness must be nonzero");
        util::check_range(self.offset, -1.0, 1.0, "Offset")?;
        util::check_range(self.vertex_group_factor, 0.0, 1.0, "Vertex group factor")?;
        util::check_group_name(&self.vertex_group)
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        let vertex_count = mesh.positions.len();
        let topology = MeshTopology::new(mesh);
        let boundary: Vec<usize> = (0..topology.edge_count())
            .filter(|&edge| topology.edge_face_count(edge) == 1)
            .collect();
        let rims = if self.rim_fill || self.rim_only {
            boundary.len()
        } else {
            0
        };
        let shells = if self.rim_only {
            0
        } else {
            2 * mesh.faces.len()
        };
        util::ensure_budget(2 * vertex_count as u128, (shells + rims) as u128)?;
        ensure!(shells + rims > 0, "Solidify produced no faces");

        let normals = util::vertex_normals(mesh);
        let scale = if self.even_thickness {
            even_thickness_scale(mesh, &normals)
        } else {
            vec![1.0; vertex_count]
        };
        let weights = util::vertex_group_weights(
            mesh,
            self.vertex_group.as_deref(),
            self.invert_vertex_group,
        )?;
        let outer = self.thickness * (self.offset + 1.0) * 0.5;
        let inner = self.thickness * (self.offset - 1.0) * 0.5;

        let mut builder = MeshBuilder::new(mesh);
        // Vertices whose two shell positions coincide (zero weight) are
        // welded afterwards so rims and shells collapse cleanly there.
        let mut target: Vec<u32> = (0..2 * vertex_count as u32).collect();
        let mut collapsed = false;
        for (vertex, &position) in mesh.positions.iter().enumerate() {
            let factor = weights.as_ref().map_or(1.0, |weights| {
                self.vertex_group_factor + (1.0 - self.vertex_group_factor) * weights[vertex]
            });
            let step = normals[vertex] * (scale[vertex] * factor);
            builder.add_vertex(position + step * outer, &[(vertex as u32, 1.0)]);
            if (step * (outer - inner)).length() <= 1.0e-7 * position.length().max(1.0) {
                target[vertex_count + vertex] = vertex as u32;
                collapsed = true;
            }
        }
        for (vertex, &position) in mesh.positions.iter().enumerate() {
            let factor = weights.as_ref().map_or(1.0, |weights| {
                self.vertex_group_factor + (1.0 - self.vertex_group_factor) * weights[vertex]
            });
            let step = normals[vertex] * (scale[vertex] * factor);
            builder.add_vertex(position + step * inner, &[(vertex as u32, 1.0)]);
        }
        let shift = vertex_count as u32;
        if !self.rim_only {
            for (index, face) in mesh.faces.iter().enumerate() {
                builder.add_face(face.clone(), Some(index));
                builder.add_face(face.iter().rev().map(|&v| v + shift).collect(), Some(index));
            }
        }
        if rims > 0 {
            for &edge in &boundary {
                let Some(&corner) = topology.edge_corners(edge).first() else {
                    continue;
                };
                let corner = corner as usize;
                let face = topology.corner_face(corner);
                let a = topology.corner_vertex(corner);
                let b = topology.corner_vertex(topology.next_corner(corner));
                builder.add_face(vec![b, a, a + shift, b + shift], Some(face));
            }
        }
        // A negative thickness swaps the shells' sides; reversing keeps the
        // solid outward facing.
        if self.flip_normals != (self.thickness < 0.0) {
            for face in 0..builder.face_count() {
                builder.reverse_face(face);
            }
        }
        if collapsed {
            let mut output = builder.finish_unchecked();
            output.weld_vertices(&target)?;
            Ok(output)
        } else {
            builder.finish()
        }
    }
}

/// Per-vertex offset scale so that each adjacent face plane moves by the
/// full thickness: the inverse of the angle-weighted mean cosine between
/// the vertex normal and its faces' normals, clamped to 4.
fn even_thickness_scale(mesh: &Mesh, normals: &[Vec3]) -> Vec<f32> {
    let mut sums = vec![(0.0_f32, 0.0_f32); mesh.positions.len()];
    for face in &mesh.faces {
        let normal = crate::mesh::polygon_normal(&mesh.positions, face).normalize_or_zero();
        let n = face.len();
        for (k, &vertex) in face.iter().enumerate() {
            let point = mesh.positions[vertex as usize];
            let previous = mesh.positions[face[(k + n - 1) % n] as usize];
            let next = mesh.positions[face[(k + 1) % n] as usize];
            let angle = (previous - point)
                .normalize_or_zero()
                .dot((next - point).normalize_or_zero())
                .clamp(-1.0, 1.0)
                .acos();
            let entry = &mut sums[vertex as usize];
            entry.0 += angle * normal.dot(normals[vertex as usize]);
            entry.1 += angle;
        }
    }
    sums.into_iter()
        .map(|(dot, weight)| {
            if weight <= 0.0 {
                1.0
            } else {
                (weight / dot.max(0.25 * weight)).min(4.0)
            }
        })
        .collect()
}
