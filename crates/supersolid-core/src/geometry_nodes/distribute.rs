//! Distribute Points on Faces: random and Poisson disk scattering.
//!
//! Every triangle draws from its own seeded random stream, so a point's
//! place and ID depend only on its triangle, the seed and the density there:
//! changing the selection or density of some faces leaves the points on the
//! others where they were.
use super::field::{euler_degrees, hash3, unit};
use super::geometry::{MAX_POINTS, PointCloud};
use crate::Mesh;
use anyhow::{Result, ensure};
use glam::{IVec3, Quat, Vec3};
use std::collections::HashMap;

/// Point IDs keep 24 bits so they stay exact in float fields.
const ID_MASK: u32 = 0x00ff_ffff;

struct Stream(u32);

impl Stream {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9);
        unit(hash3(self.0, 0x2545_f491, 0x6c8e_9cf5))
    }
}

struct Triangle {
    /// Position among all triangles of the mesh, selected or not: the seed
    /// of the triangle's random stream.
    index: u32,
    corners: [Vec3; 3],
    face: usize,
    area: f32,
    normal: Vec3,
}

fn triangles(mesh: &Mesh, selection: &[bool]) -> Vec<Triangle> {
    mesh.triangles_with_faces()
        .into_iter()
        .enumerate()
        .filter(|(_, (_, face))| selection.get(*face).copied().unwrap_or(false))
        .filter_map(|(index, (tri, face))| {
            let corners = tri.map(|v| mesh.positions.get(v as usize).copied());
            let corners = [corners[0]?, corners[1]?, corners[2]?];
            let cross = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
            let area = cross.length() * 0.5;
            (area.is_finite() && area > 0.0).then(|| Triangle {
                index: index as u32,
                corners,
                face,
                area,
                normal: cross.normalize_or_zero(),
            })
        })
        .collect()
}

fn check_estimate(expected: f64) -> Result<()> {
    ensure!(
        expected.is_finite() && expected <= MAX_POINTS as f64,
        "This would scatter about {} points, over the limit of {MAX_POINTS}; lower the density",
        if expected.is_finite() {
            format!("{}", expected.round() as u64)
        } else {
            "infinitely many".into()
        }
    );
    Ok(())
}

/// Scatter points over the selected faces, `density[face]` points per
/// square unit. `selection` and `density` hold one entry per face.
pub fn random(mesh: &Mesh, selection: &[bool], density: &[f32], seed: u32) -> Result<PointCloud> {
    let triangles = triangles(mesh, selection);
    let density_of = |t: &Triangle| density.get(t.face).copied().unwrap_or(0.0).max(0.0);
    let expected: f64 = triangles
        .iter()
        .map(|t| t.area as f64 * density_of(t) as f64)
        .sum();
    check_estimate(expected)?;
    let mut cloud = PointCloud::default();
    for triangle in &triangles {
        scatter(triangle, density_of(triangle), seed, &mut cloud);
    }
    Ok(cloud)
}

fn scatter(triangle: &Triangle, density: f32, seed: u32, cloud: &mut PointCloud) {
    let mut stream = Stream(hash3(triangle.index, seed, 0x51ed_270b));
    let expected = triangle.area * density;
    let count = expected.floor() as u32 + u32::from(stream.next() < expected.fract());
    let rotation = euler_degrees(Quat::from_rotation_arc(Vec3::Y, triangle.normal));
    let [a, b, c] = triangle.corners;
    for k in 0..count {
        let (r1, r2) = (stream.next().sqrt(), stream.next());
        let point = a * (1.0 - r1) + b * (r1 * (1.0 - r2)) + c * (r1 * r2);
        cloud.positions.push(point);
        cloud.normals.push(triangle.normal);
        cloud.rotations.push(rotation);
        cloud.ids.push(hash3(triangle.index, k, seed) & ID_MASK);
    }
}

/// Poisson disk scattering: candidates at `density_max`, thinned so no two
/// points are closer than `distance_min`, then kept with probability
/// `density_factor[face]`.
pub fn poisson(
    mesh: &Mesh,
    selection: &[bool],
    distance_min: f32,
    density_max: f32,
    density_factor: &[f32],
    seed: u32,
) -> Result<PointCloud> {
    let triangles = triangles(mesh, selection);
    let density_max = density_max.max(0.0);
    let expected: f64 = triangles
        .iter()
        .map(|t| t.area as f64 * density_max as f64)
        .sum();
    check_estimate(expected)?;
    let mut candidates = PointCloud::default();
    let mut faces = Vec::new();
    for triangle in &triangles {
        let before = candidates.len();
        scatter(triangle, density_max, seed, &mut candidates);
        faces.extend(std::iter::repeat_n(
            triangle.face,
            candidates.len() - before,
        ));
    }
    let mut keep = vec![true; candidates.len()];
    if distance_min > 0.0 && distance_min.is_finite() {
        // Visit candidates in a random order so no region is favoured.
        let mut order: Vec<usize> = (0..candidates.len()).collect();
        order.sort_by_key(|&i| (hash3(candidates.ids[i], seed, 0x0bad_5eed), i));
        let cell = |p: Vec3| (p / distance_min).floor().as_ivec3();
        let mut grid: HashMap<IVec3, Vec<u32>> = HashMap::new();
        let limit = distance_min * distance_min;
        for i in order {
            let p = candidates.positions[i];
            let home = cell(p);
            let mut close = false;
            'search: for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        if let Some(list) = grid.get(&(home + IVec3::new(dx, dy, dz)))
                            && list.iter().any(|&j| {
                                candidates.positions[j as usize].distance_squared(p) < limit
                            })
                        {
                            close = true;
                            break 'search;
                        }
                    }
                }
            }
            if close {
                keep[i] = false;
            } else {
                grid.entry(home).or_default().push(i as u32);
            }
        }
    }
    for (i, kept) in keep.iter_mut().enumerate() {
        let factor = density_factor.get(faces[i]).copied().unwrap_or(1.0);
        if *kept && factor < 1.0 {
            *kept = unit(hash3(candidates.ids[i], seed, 0x7f4a_7c15)) < factor;
        }
    }
    Ok(candidates.retain(&keep))
}
