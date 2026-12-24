//! Helpers shared by modifiers.
use super::{MAX_EVALUATED_FACES, MAX_EVALUATED_VERTICES};
use crate::{FxHasher, Mesh};
use anyhow::{Result, ensure};
use glam::Vec3;
use std::{collections::HashSet, hash::BuildHasherDefault, ops::Range};

type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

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

/// A k-d tree over points for nearest point queries. Its cost does not depend
/// on the query radius, unlike a grid's, which scans every point once its
/// cells outgrow the mesh.
pub(crate) struct PointTree<'a> {
    points: &'a [Vec3],
    /// Point indices, each half of a range split at its middle entry. Points
    /// at one position are held once, by their lowest index.
    order: Vec<u32>,
    /// The axis each entry of `order` splits.
    axes: Vec<u8>,
}

impl<'a> PointTree<'a> {
    pub(crate) fn new(points: &'a [Vec3]) -> Self {
        let mut seen: FxHashSet<[u32; 3]> = FxHashSet::default();
        let order: Vec<u32> = points
            .iter()
            .enumerate()
            // Adding zero turns -0.0 into 0.0.
            .filter(|(_, p)| seen.insert((**p + Vec3::ZERO).to_array().map(f32::to_bits)))
            .map(|(index, _)| index as u32)
            .collect();
        let mut tree = Self {
            points,
            axes: vec![0; order.len()],
            order,
        };
        split(points, &mut tree.order, &mut tree.axes);
        tree
    }

    /// The closest point within `radius` of `point` (lowest index on ties).
    pub(crate) fn nearest_within(&self, point: Vec3, radius: f32) -> Option<u32> {
        let mut best = (radius, u32::MAX);
        self.search(0..self.order.len(), point, &mut best);
        (best.1 != u32::MAX).then_some(best.1)
    }

    fn search(&self, range: Range<usize>, point: Vec3, best: &mut (f32, u32)) {
        if range.is_empty() {
            return;
        }
        let middle = range.start + range.len() / 2;
        let index = self.order[middle];
        let candidate = self.points[index as usize];
        let distance = candidate.distance(point);
        if distance < best.0 || distance == best.0 && index < best.1 {
            *best = (distance, index);
        }
        let axis = self.axes[middle] as usize;
        let offset = point[axis] - candidate[axis];
        let (near, far) = if offset < 0.0 {
            (range.start..middle, middle + 1..range.end)
        } else {
            (middle + 1..range.end, range.start..middle)
        };
        self.search(near, point, best);
        if offset.abs() <= best.0 {
            self.search(far, point, best);
        }
    }
}

/// Order a range of a [`PointTree`] around its middle entry, along the axis
/// its points spread furthest.
fn split(points: &[Vec3], order: &mut [u32], axes: &mut [u8]) {
    if order.len() <= 1 {
        return;
    }
    let (low, high) = order.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(low, high), &i| (low.min(points[i as usize]), high.max(points[i as usize])),
    );
    let axis = (high - low).max_position();
    let middle = order.len() / 2;
    order.select_nth_unstable_by(middle, |&a, &b| {
        points[a as usize][axis].total_cmp(&points[b as usize][axis])
    });
    axes[middle] = axis as u8;
    let (left, right) = order.split_at_mut(middle);
    let (left_axes, right_axes) = axes.split_at_mut(middle);
    split(points, left, left_axes);
    split(points, &mut right[1..], &mut right_axes[1..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_tree_finds_what_a_full_scan_finds() {
        let mut state = 1u32;
        let mut random = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            // A coarse lattice, so exact ties and duplicates are common.
            ((state >> 24) % 9) as f32 * 0.25
        };
        let points: Vec<Vec3> = (0..600)
            .map(|_| Vec3::new(random(), random(), random()))
            .collect();
        let tree = PointTree::new(&points);
        for query in 0..200 {
            let nudge = if query % 2 == 0 { 0.0 } else { 0.07 };
            let point = Vec3::new(random() - nudge, random(), random() + nudge);
            for radius in [0.0, 0.1, 0.25, 1.0, 1.0e4] {
                let scan = (0..points.len() as u32)
                    .map(|i| (points[i as usize].distance(point), i))
                    .filter(|&(distance, _)| distance <= radius)
                    .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
                    .map(|(_, i)| i);
                assert_eq!(tree.nearest_within(point, radius), scan, "{point} {radius}");
            }
        }
        assert_eq!(PointTree::new(&[]).nearest_within(Vec3::ZERO, 1.0), None);
    }
}
