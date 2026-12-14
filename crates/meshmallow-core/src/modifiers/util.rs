//! Helpers shared by modifiers.
use super::{MAX_EVALUATED_FACES, MAX_EVALUATED_VERTICES};
use crate::{FxHashMap, Mesh};
use anyhow::{Result, ensure};
use glam::Vec3;

/// Angle-weighted vertex normals (each face contributes its normal weighted
/// by the corner angle at the vertex), normalized; zero for unused vertices.
pub fn vertex_normals(mesh: &Mesh) -> Vec<Vec3> {
    let mut normals = vec![Vec3::ZERO; mesh.positions.len()];
    for face in &mesh.faces {
        let normal = crate::mesh::polygon_normal(&mesh.positions, face).normalize_or_zero();
        let n = face.len();
        for (k, &vertex) in face.iter().enumerate() {
            let Some(&point) = mesh.positions.get(vertex as usize) else {
                continue;
            };
            let previous = mesh.positions[face[(k + n - 1) % n] as usize];
            let next = mesh.positions[face[(k + 1) % n] as usize];
            let angle = (previous - point)
                .normalize_or_zero()
                .dot((next - point).normalize_or_zero())
                .clamp(-1.0, 1.0)
                .acos();
            normals[vertex as usize] += normal * angle;
        }
    }
    for normal in &mut normals {
        *normal = normal.normalize_or_zero();
    }
    normals
}

/// Refuse outputs over the evaluated geometry limits before allocating.
pub(crate) fn ensure_budget(vertices: u128, faces: u128) -> Result<()> {
    ensure!(
        vertices <= MAX_EVALUATED_VERTICES as u128 && faces <= MAX_EVALUATED_FACES as u128,
        "The result would exceed the two million vertex/face limit \
         ({vertices} vertices, {faces} faces)"
    );
    Ok(())
}

/// Per-vertex influence from an optional weight layer: `None` when no layer
/// is named (full influence). A named layer that does not exist is an error,
/// so a typo is visible instead of silently changing the result.
pub(crate) fn vertex_group_weights(
    mesh: &Mesh,
    name: Option<&str>,
    invert: bool,
) -> Result<Option<Vec<f32>>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let layer = mesh
        .weight_layer(name)
        .ok_or_else(|| anyhow::anyhow!("The mesh has no weight layer named '{name}'"))?;
    ensure!(
        layer.weights.len() == mesh.positions.len(),
        "Weight layer '{name}' does not match the mesh"
    );
    Ok(Some(
        layer
            .weights
            .iter()
            .map(|&w| {
                let w = if w.is_finite() {
                    w.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if invert { 1.0 - w } else { w }
            })
            .collect(),
    ))
}

/// Check a finite scalar setting within a range.
pub(crate) fn check_range(value: f32, min: f32, max: f32, what: &str) -> Result<()> {
    ensure!(
        value.is_finite() && (min..=max).contains(&value),
        "{what} must be between {min} and {max}"
    );
    Ok(())
}

/// Check an optional vertex group name.
pub(crate) fn check_group_name(name: &Option<String>) -> Result<()> {
    if let Some(name) = name {
        ensure!(
            !name.is_empty() && name.len() <= crate::attributes::MAX_ATTRIBUTE_NAME,
            "Vertex group names must be 1 to {} bytes",
            crate::attributes::MAX_ATTRIBUTE_NAME
        );
    }
    Ok(())
}

/// A uniform grid over points for radius queries.
pub(crate) struct PointGrid<'a> {
    points: &'a [Vec3],
    cell: f32,
    cells: FxHashMap<[i32; 3], Vec<u32>>,
}

impl<'a> PointGrid<'a> {
    /// Index `points`, with cells sized for queries of radius `radius`.
    pub(crate) fn new(points: &'a [Vec3], radius: f32) -> Self {
        let cell = radius.max(1.0e-6) * 2.0;
        let mut cells: FxHashMap<[i32; 3], Vec<u32>> = FxHashMap::default();
        for (index, &point) in points.iter().enumerate() {
            cells
                .entry(Self::key(point, cell))
                .or_default()
                .push(index as u32);
        }
        Self {
            points,
            cell,
            cells,
        }
    }

    fn key(point: Vec3, cell: f32) -> [i32; 3] {
        let scaled = (point / cell).floor();
        [
            scaled.x.clamp(-1.0e9, 1.0e9) as i32,
            scaled.y.clamp(-1.0e9, 1.0e9) as i32,
            scaled.z.clamp(-1.0e9, 1.0e9) as i32,
        ]
    }

    /// The closest indexed point within `radius` of `point` (lowest index
    /// on ties).
    pub(crate) fn nearest_within(&self, point: Vec3, radius: f32) -> Option<u32> {
        let key = Self::key(point, self.cell);
        let mut best: Option<(f32, u32)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(bucket) = self.cells.get(&[
                        key[0].saturating_add(dx),
                        key[1].saturating_add(dy),
                        key[2].saturating_add(dz),
                    ]) else {
                        continue;
                    };
                    for &index in bucket {
                        let distance = self.points[index as usize].distance(point);
                        if distance <= radius
                            && best
                                .is_none_or(|(d, i)| distance < d || (distance == d && index < i))
                        {
                            best = Some((distance, index));
                        }
                    }
                }
            }
        }
        best.map(|(_, index)| index)
    }
}
