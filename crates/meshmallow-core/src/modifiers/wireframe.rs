//! Wireframe modifier.
use super::util;
use crate::{Mesh, MeshBuilder, MeshTopology, mean_value_weights};
use anyhow::{Result, ensure};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Blender's Wireframe modifier: turn every edge into a square beam.
///
/// Each face is inset by half the thickness around its rim, both the rim
/// and the inset loop are pushed to two shells along vertex normals, and
/// the inset loop gets inner walls, so every edge becomes a closed beam
/// `thickness` wide and deep. A closed input gives a closed, consistently
/// wound output. UVs interpolate within each source face.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireframeModifier {
    /// Beam width and depth in local units.
    pub thickness: f32,
    /// Where the beams sit relative to the surface, from -1 (inside) to 1.
    pub offset: f32,
    /// Keep the beams' width constant at sharp corners (mitred insets).
    pub even_thickness: bool,
    /// Close beams along open boundary edges; without it boundary edges
    /// get no beam, as in Blender.
    pub use_boundary: bool,
    /// Drop the original faces (otherwise they are kept alongside).
    pub replace_original: bool,
}

impl Default for WireframeModifier {
    fn default() -> Self {
        Self {
            thickness: 0.02,
            offset: -1.0,
            even_thickness: true,
            use_boundary: false,
            replace_original: true,
        }
    }
}

impl WireframeModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.thickness, 1.0e-6, 1.0e4, "Thickness")?;
        util::check_range(self.offset, -1.0, 1.0, "Offset")
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        let topology = MeshTopology::new(mesh);
        let corners = topology.corner_count();
        let vertex_count = mesh.positions.len();
        let (kept_vertices, kept_faces) = if self.replace_original {
            (0, 0)
        } else {
            (vertex_count, mesh.faces.len())
        };
        util::ensure_budget(
            (2 * (vertex_count + corners) + kept_vertices) as u128,
            (4 * corners + kept_faces) as u128,
        )?;
        let normals = util::vertex_normals(mesh);
        let half = self.thickness * 0.5;
        let top = self.thickness * (self.offset + 1.0) * 0.5;
        let bottom = self.thickness * (self.offset - 1.0) * 0.5;

        let mut builder = MeshBuilder::new(mesh);
        // Rim vertices: top shell then bottom shell.
        for depth in [top, bottom] {
            for (vertex, &position) in mesh.positions.iter().enumerate() {
                builder.add_vertex(position + normals[vertex] * depth, &[(vertex as u32, 1.0)]);
            }
        }
        // Inset corners, top and bottom, mixed from their face's vertices.
        let mut inset_top = vec![0u32; corners];
        let mut inset_bottom = vec![0u32; corners];
        let mut mix = Vec::new();
        for (face_index, face) in mesh.faces.iter().enumerate() {
            let points: Vec<Vec3> = face.iter().map(|&v| mesh.positions[v as usize]).collect();
            let normal = crate::mesh::polygon_normal(&mesh.positions, face).normalize_or_zero();
            ensure!(normal != Vec3::ZERO, "Face {face_index} is degenerate");
            let centroid = points.iter().sum::<Vec3>() / points.len() as f32;
            let offset = topology.corner_offset(face_index);
            for (k, &vertex) in face.iter().enumerate() {
                let point = self.inset_point(&points, k, normal, centroid, half);
                mix.clear();
                if builder.tracking() {
                    mix.extend(
                        mean_value_weights(&points, point)
                            .into_iter()
                            .enumerate()
                            .map(|(corner, weight)| (face[corner], weight)),
                    );
                }
                let n = normals[vertex as usize];
                inset_top[offset + k] = builder.add_vertex(point + n * top, &mix);
                inset_bottom[offset + k] = builder.add_vertex(point + n * bottom, &mix);
            }
        }
        let shift = vertex_count as u32;
        for (face_index, face) in mesh.faces.iter().enumerate() {
            let offset = topology.corner_offset(face_index);
            let n = face.len();
            for k in 0..n {
                let corner = offset + k;
                let next = offset + (k + 1) % n;
                let (a, b) = (face[k], face[(k + 1) % n]);
                let boundary = topology.is_boundary_edge(topology.corner_edge(corner));
                if boundary && !self.use_boundary {
                    continue;
                }
                let (ia_t, ib_t) = (inset_top[corner], inset_top[next]);
                let (ia_b, ib_b) = (inset_bottom[corner], inset_bottom[next]);
                builder.add_face(vec![a, b, ib_t, ia_t], Some(face_index));
                builder.add_face(vec![a + shift, ia_b, ib_b, b + shift], Some(face_index));
                builder.add_face(vec![ia_t, ib_t, ib_b, ia_b], Some(face_index));
                if boundary {
                    builder.add_face(vec![b, a, a + shift, b + shift], Some(face_index));
                }
            }
        }
        if !self.replace_original {
            let base = builder.vertex_count() as u32;
            for vertex in 0..vertex_count as u32 {
                builder.copy_vertex(vertex);
            }
            for (face_index, face) in mesh.faces.iter().enumerate() {
                builder.add_face(face.iter().map(|&v| base + v).collect(), Some(face_index));
            }
        }
        ensure!(builder.face_count() > 0, "Wireframe produced no faces");
        let mut output = builder.finish()?;
        output.groups.clear();
        Ok(output)
    }

    /// The inset position of corner `k` in its face plane, `distance` in
    /// from both adjacent edges (mitred) or along the bisector.
    fn inset_point(
        &self,
        points: &[Vec3],
        k: usize,
        normal: Vec3,
        centroid: Vec3,
        distance: f32,
    ) -> Vec3 {
        let n = points.len();
        let point = points[k];
        let to_previous = (points[(k + n - 1) % n] - point).normalize_or_zero();
        let to_next = (points[(k + 1) % n] - point).normalize_or_zero();
        // Interior sides of the two edges, in the face plane.
        let inward_next = normal.cross(to_next);
        let inward_previous = to_previous.cross(normal);
        let along_previous = to_previous.dot(inward_next);
        let along_next = to_next.dot(inward_previous);
        let miter = if along_previous.abs() < 1.0e-4 || along_next.abs() < 1.0e-4 {
            inward_next * distance
        } else {
            to_previous * (distance / along_previous) + to_next * (distance / along_next)
        };
        let length = miter.length();
        let mut offset = if self.even_thickness {
            miter.clamp_length_max(distance * 4.0)
        } else if length > 0.0 {
            miter * (distance / length)
        } else {
            inward_next * distance
        };
        // Never move past most of the way to the centre.
        let limit = 0.9 * centroid.distance(point);
        if offset.length() > limit {
            offset = offset.normalize_or_zero() * limit;
        }
        point + offset
    }
}
