//! Triangulate modifier.
use super::util;
use crate::{Mesh, MeshBuilder, mesh::Triangulation};
use anyhow::{Result, ensure};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Largest polygon the Beauty method refines (its cost grows quickly).
const MAX_BEAUTY_CORNERS: usize = 128;

/// How quads are split.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuadMethod {
    /// The diagonal giving the larger smallest angle.
    Beauty,
    /// Always the first-to-third corner diagonal.
    Fixed,
    /// Always the second-to-fourth corner diagonal.
    FixedAlternate,
    /// The shorter diagonal (Blender's default).
    #[default]
    ShortestDiagonal,
    /// The longer diagonal.
    LongestDiagonal,
}

/// How polygons with five or more corners are split.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NgonMethod {
    /// Ear clipping followed by edge flips that improve the smallest angle
    /// (polygons of up to 128 corners; larger ones are clipped).
    #[default]
    Beauty,
    /// Plain ear clipping.
    Clip,
}

/// Blender's Triangulate modifier. Non-convex quads always use their one
/// valid diagonal. Corner UVs and weights are kept exactly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TriangulateModifier {
    pub quad_method: QuadMethod,
    pub ngon_method: NgonMethod,
    /// Only faces with at least this many corners are split (4 or more).
    pub min_vertices: u32,
}

impl Default for TriangulateModifier {
    fn default() -> Self {
        Self {
            quad_method: QuadMethod::ShortestDiagonal,
            ngon_method: NgonMethod::Beauty,
            min_vertices: 4,
        }
    }
}

impl TriangulateModifier {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (4..=4096).contains(&self.min_vertices),
            "Minimum vertices must be between 4 and 4096"
        );
        Ok(())
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        let min = self.min_vertices as usize;
        let faces: u128 = mesh
            .faces
            .iter()
            .map(|face| {
                if face.len() >= min {
                    face.len() as u128 - 2
                } else {
                    1
                }
            })
            .sum();
        util::ensure_budget(mesh.positions.len() as u128, faces)?;
        let mut builder = MeshBuilder::with_source_vertices(mesh);
        let mut scratch = Triangulation::default();
        for (index, face) in mesh.faces.iter().enumerate() {
            if face.len() < min || face.len() == 3 {
                builder.add_face(face.clone(), Some(index));
                continue;
            }
            let normal = crate::mesh::polygon_normal(&mesh.positions, face);
            let triangles = if face.len() == 4 {
                self.split_quad(&mesh.positions, face, normal).to_vec()
            } else {
                let mut triangles = mesh.triangulate_face(face, &mut scratch).to_vec();
                ensure!(
                    triangles.len() == face.len() - 2,
                    "Face {index} cannot be triangulated"
                );
                if self.ngon_method == NgonMethod::Beauty && face.len() <= MAX_BEAUTY_CORNERS {
                    beautify(&mesh.positions, normal, &mut triangles);
                }
                triangles
            };
            for triangle in triangles {
                builder.add_face(triangle.to_vec(), Some(index));
            }
        }
        let mut output = builder.finish_unchecked();
        output.groups.clear();
        output.validate()?;
        Ok(output)
    }

    fn split_quad(&self, positions: &[Vec3], quad: &[u32], normal: Vec3) -> [[u32; 3]; 2] {
        let [a, b, c, d] = [quad[0], quad[1], quad[2], quad[3]];
        let first = [[a, b, c], [a, c, d]];
        let second = [[a, b, d], [b, c, d]];
        let valid = |pair: &[[u32; 3]; 2]| {
            pair.iter()
                .all(|&triangle| orientation(positions, triangle, normal) > 0.0)
        };
        match (valid(&first), valid(&second)) {
            (true, false) => return first,
            (false, true) => return second,
            _ => {}
        }
        let point = |v: u32| positions[v as usize];
        let use_first = match self.quad_method {
            QuadMethod::Fixed => true,
            QuadMethod::FixedAlternate => false,
            QuadMethod::ShortestDiagonal => {
                point(a).distance_squared(point(c)) <= point(b).distance_squared(point(d))
            }
            QuadMethod::LongestDiagonal => {
                point(a).distance_squared(point(c)) > point(b).distance_squared(point(d))
            }
            QuadMethod::Beauty => min_angle(positions, &first) >= min_angle(positions, &second),
        };
        if use_first { first } else { second }
    }
}

fn orientation(positions: &[Vec3], [a, b, c]: [u32; 3], normal: Vec3) -> f32 {
    let (a, b, c) = (
        positions[a as usize],
        positions[b as usize],
        positions[c as usize],
    );
    (b - a).cross(c - a).dot(normal)
}

fn triangle_min_angle(positions: &[Vec3], triangle: [u32; 3]) -> f32 {
    let mut smallest = std::f32::consts::PI;
    for k in 0..3 {
        let p = positions[triangle[k] as usize];
        let u = (positions[triangle[(k + 1) % 3] as usize] - p).normalize_or_zero();
        let v = (positions[triangle[(k + 2) % 3] as usize] - p).normalize_or_zero();
        smallest = smallest.min(u.dot(v).clamp(-1.0, 1.0).acos());
    }
    smallest
}

fn min_angle(positions: &[Vec3], pair: &[[u32; 3]; 2]) -> f32 {
    triangle_min_angle(positions, pair[0]).min(triangle_min_angle(positions, pair[1]))
}

/// Flip interior diagonals of a polygon's triangulation while that makes
/// the smallest angle of the two triangles larger and both stay correctly
/// oriented. Bounded by a fixed number of passes.
fn beautify(positions: &[Vec3], normal: Vec3, triangles: &mut [[u32; 3]]) {
    const EPSILON: f32 = 1.0e-4;
    let passes = triangles.len() * 4 + 8;
    for _ in 0..passes {
        let mut flipped = false;
        for i in 0..triangles.len() {
            for j in i + 1..triangles.len() {
                let Some((a, b, c, d)) = shared_diagonal(triangles[i], triangles[j]) else {
                    continue;
                };
                // Triangles (a, b, c) and (a, c, d) share diagonal a-c.
                let old = [[a, b, c], [a, c, d]];
                let new = [[a, b, d], [b, c, d]];
                if new
                    .iter()
                    .all(|&triangle| orientation(positions, triangle, normal) > 0.0)
                    && min_angle(positions, &new) > min_angle(positions, &old) + EPSILON
                {
                    triangles[i] = new[0];
                    triangles[j] = new[1];
                    flipped = true;
                }
            }
        }
        if !flipped {
            break;
        }
    }
}

/// If two consistently wound triangles share an edge, return `(a, b, c, d)`
/// with the triangles rotated to `(a, b, c)` and `(a, c, d)`.
fn shared_diagonal(first: [u32; 3], second: [u32; 3]) -> Option<(u32, u32, u32, u32)> {
    for k in 0..3 {
        // Edge c -> a of the first triangle appears as a -> c in the second.
        let (a, b, c) = (first[k], first[(k + 1) % 3], first[(k + 2) % 3]);
        for m in 0..3 {
            if second[m] == a && second[(m + 1) % 3] == c {
                return Some((a, b, c, second[(m + 2) % 3]));
            }
        }
    }
    None
}
