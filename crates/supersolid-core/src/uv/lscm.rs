//! Least squares conformal maps and the convex (Tutte) fallback.
//!
//! The LSCM system is built from triangle angles, as in Blender: for a
//! triangle `(v1, v2, v3)` with angles `(a1, a2, a3)` the edge `v1 -> v3` is
//! the edge `v1 -> v2` rotated by `a1` and scaled by `sin a2 / sin a3`. Each
//! triangle gives two rows (real and imaginary part), weighted by
//! `sqrt(sin a3 / (sin a1 sin a2))` so the energy equals the area-weighted
//! conformal energy of the triangle. With 3D angles this is LSCM; with the
//! angles from ABF it is ABF++'s layout step. Two pinned vertices fix the
//! similarity; the rest is a sparse least squares problem solved by CGLS.
use super::sparse::{SolveStats, SparseMatrix, cgls, pcg};
use glam::{DVec2, DVec3};
use std::sync::atomic::AtomicBool;

/// Smallest angle used by the solvers, radians (Blender clamps to 1 degree
/// for ABF; LSCM tolerates far thinner triangles).
pub(crate) const MIN_ANGLE: f64 = 1.0e-4;
/// Largest weight of one triangle's rows, for conditioning.
const MAX_ROW_WEIGHT: f64 = 1.0e3;

/// Clamp angles into `[MIN_ANGLE, PI - 2 MIN_ANGLE]`.
pub(crate) fn clamp_angles(angles: [f64; 3]) -> [f64; 3] {
    angles.map(|a| {
        if a.is_finite() {
            a.clamp(MIN_ANGLE, std::f64::consts::PI - 2.0 * MIN_ANGLE)
        } else {
            std::f64::consts::FRAC_PI_3
        }
    })
}

/// The two (approximately, for long loops) farthest vertices of a loop.
pub(crate) fn farthest_pair(boundary: &[u32], positions: &[DVec3]) -> [u32; 2] {
    let point = |v: u32| positions[v as usize];
    match boundary.len() {
        0 => return [0, 0],
        1 => return [boundary[0], boundary[0]],
        _ => {}
    }
    if boundary.len() <= 1024 {
        let mut best = (-1.0, [boundary[0], boundary[1]]);
        for (i, &a) in boundary.iter().enumerate() {
            for &b in &boundary[i + 1..] {
                let d = point(a).distance_squared(point(b));
                if d > best.0 {
                    best = (d, [a, b]);
                }
            }
        }
        return best.1;
    }
    let farthest_from = |from: u32| {
        let mut best = (-1.0, from);
        for &v in boundary {
            let d = point(from).distance_squared(point(v));
            if d > best.0 {
                best = (d, v);
            }
        }
        best.1
    };
    let mut a = farthest_from(boundary[0]);
    let mut b = farthest_from(a);
    for _ in 0..3 {
        let c = farthest_from(b);
        if c == a {
            break;
        }
        a = b;
        b = c;
    }
    [a, b]
}

/// Project the chart onto a plane through the pins: pin 0 lands on the
/// origin, pin 1 on `(|p1 - p0|, 0)`, and the plane's normal is the chart's
/// area-weighted average normal (so counter-clockwise triangles stay so).
pub(crate) fn planar_guess(
    positions: &[DVec3],
    triangles: &[[u32; 3]],
    pins: [u32; 2],
) -> Vec<DVec2> {
    let normal: DVec3 = triangles
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|v| positions[v as usize]);
            (b - a).cross(c - a)
        })
        .sum();
    let origin = positions[pins[0] as usize];
    let mut axis = (positions[pins[1] as usize] - origin).normalize_or_zero();
    if axis == DVec3::ZERO {
        let unit = normal.normalize_or_zero();
        axis = if unit == DVec3::ZERO {
            DVec3::X
        } else {
            unit.any_orthonormal_vector()
        };
    }
    let mut side = normal.cross(axis).normalize_or_zero();
    if side == DVec3::ZERO {
        side = axis.any_orthonormal_vector();
    }
    positions
        .iter()
        .map(|&p| {
            let d = p - origin;
            DVec2::new(d.dot(axis), d.dot(side))
        })
        .collect()
}

/// Iteration cap for a least squares layout with `unknowns` unknowns.
fn iteration_cap(unknowns: usize) -> usize {
    (2_000 + 4 * unknowns).min(60_000)
}

/// Lay out the chart from per-triangle angles by least squares with two
/// pinned vertices (pinned at their `initial` positions). `initial` also
/// seeds the iteration. Returns per-vertex UVs and solver statistics.
pub(crate) fn solve_from_angles(
    triangles: &[[u32; 3]],
    angles: &[[f64; 3]],
    pins: [u32; 2],
    initial: &[DVec2],
    cancel: &AtomicBool,
) -> (Vec<DVec2>, SolveStats) {
    let vertex_count = initial.len();
    let mut column = vec![u32::MAX; vertex_count];
    let mut free = 0u32;
    for (vertex, slot) in column.iter_mut().enumerate() {
        if vertex as u32 != pins[0] && vertex as u32 != pins[1] {
            *slot = free;
            free += 1;
        }
    }
    let cols = 2 * free as usize;
    let mut matrix = SparseMatrix::new(cols);
    matrix.reserve(2 * triangles.len(), 5);
    let mut rhs = Vec::with_capacity(2 * triangles.len());
    let mut entries = Vec::with_capacity(6);
    for (triangle, angle) in triangles.iter().zip(angles) {
        let mut v = *triangle;
        let mut a = *angle;
        let mut sines = a.map(f64::sin);
        // Put the largest sine last so the ratio below is well conditioned.
        let largest = (0..3)
            .max_by(|&i, &j| sines[i].total_cmp(&sines[j]))
            .unwrap_or(2);
        let shift = (largest + 1) % 3;
        v.rotate_left(shift);
        a.rotate_left(shift);
        sines.rotate_left(shift);
        let [s1, s2, s3] = sines.map(|s| s.max(1.0e-12));
        let ratio = s2 / s3;
        let (cosine, sine) = (a[0].cos() * ratio, s1 * ratio);
        let weight = (s3 / (s1 * s2)).sqrt().min(MAX_ROW_WEIGHT);
        // Rows: (w3 - w1) - (cosine + i sine) (w2 - w1) = 0, real then imaginary.
        for row in [
            [cosine - 1.0, -sine, -cosine, sine, 1.0, 0.0],
            [sine, cosine - 1.0, -sine, -cosine, 0.0, 1.0],
        ] {
            entries.clear();
            let mut b = 0.0;
            for (k, &vertex) in v.iter().enumerate() {
                let (cu, cv) = (row[2 * k] * weight, row[2 * k + 1] * weight);
                let slot = column[vertex as usize];
                if slot == u32::MAX {
                    let fixed = initial[vertex as usize];
                    b -= cu * fixed.x + cv * fixed.y;
                } else {
                    entries.push((2 * slot as usize, cu));
                    entries.push((2 * slot as usize + 1, cv));
                }
            }
            matrix.push_row(&entries);
            rhs.push(b);
        }
    }
    let mut x = vec![0.0; cols];
    for (vertex, &slot) in column.iter().enumerate() {
        if slot != u32::MAX {
            x[2 * slot as usize] = initial[vertex].x;
            x[2 * slot as usize + 1] = initial[vertex].y;
        }
    }
    let stats = cgls(&matrix, &rhs, &mut x, iteration_cap(cols), 1.0e-10, cancel);
    let uv = (0..vertex_count)
        .map(|vertex| match column[vertex] {
            u32::MAX => initial[vertex],
            slot => DVec2::new(x[2 * slot as usize], x[2 * slot as usize + 1]),
        })
        .collect();
    (uv, stats)
}

/// Convex (Tutte) embedding: the outer loop on a circle (spaced by 3D arc
/// length) and every other vertex at a positive weighted average of its
/// neighbours, using symmetrized mean value weights. For a disc (holes
/// filled) this is injective, so it is the fallback when other solvers fold
/// a chart. Returns `None` when the boundary is too short.
pub(crate) fn convex_layout(
    triangles: &[[u32; 3]],
    angles: &[[f64; 3]],
    positions: &[DVec3],
    outer: &[u32],
    cancel: &AtomicBool,
) -> Option<(Vec<DVec2>, SolveStats)> {
    let vertex_count = positions.len();
    if outer.len() < 3 {
        return None;
    }
    let mut uv = vec![DVec2::ZERO; vertex_count];
    let mut boundary = vec![false; vertex_count];
    let lengths: Vec<f64> = (0..outer.len())
        .map(|i| {
            positions[outer[i] as usize].distance(positions[outer[(i + 1) % outer.len()] as usize])
        })
        .collect();
    let total: f64 = lengths.iter().sum();
    let floor = total.max(1.0e-12) * 1.0e-6 / outer.len() as f64;
    let spaced: Vec<f64> = lengths.iter().map(|l| l.max(floor)).collect();
    let perimeter: f64 = spaced.iter().sum();
    let radius = (total / std::f64::consts::TAU).max(1.0e-9);
    let mut walked = 0.0;
    for (i, &vertex) in outer.iter().enumerate() {
        let angle = std::f64::consts::TAU * walked / perimeter;
        uv[vertex as usize] = DVec2::new(angle.cos(), angle.sin()) * radius;
        boundary[vertex as usize] = true;
        walked += spaced[i];
    }
    // Mean value weights: tan(theta / 2) / length from each corner to its
    // two neighbours, averaged in both directions.
    let mut pairs: Vec<(u64, f64)> = Vec::with_capacity(triangles.len() * 6);
    for (triangle, angle) in triangles.iter().zip(angles) {
        for k in 0..3 {
            let i = triangle[k];
            let t = (angle[k] * 0.5).tan().max(1.0e-12);
            for j in [triangle[(k + 1) % 3], triangle[(k + 2) % 3]] {
                let length = positions[i as usize]
                    .distance(positions[j as usize])
                    .max(1.0e-12);
                let key = (u64::from(i.min(j)) << 32) | u64::from(i.max(j));
                pairs.push((key, 0.5 * t / length));
            }
        }
    }
    pairs.sort_unstable_by_key(|pair| pair.0);
    let mut merged: Vec<(u32, u32, f64)> = Vec::with_capacity(pairs.len() / 2);
    for (key, weight) in pairs {
        let (i, j) = ((key >> 32) as u32, key as u32);
        match merged.last_mut() {
            Some(last) if last.0 == i && last.1 == j => last.2 += weight,
            _ => merged.push((i, j, weight)),
        }
    }
    let mut row = vec![u32::MAX; vertex_count];
    let mut count = 0usize;
    for vertex in 0..vertex_count {
        if !boundary[vertex] {
            row[vertex] = count as u32;
            count += 1;
        }
    }
    if count == 0 {
        return Some((uv, SolveStats::default()));
    }
    let mut diagonal = vec![0.0; count];
    let mut rhs = [vec![0.0; count], vec![0.0; count]];
    let mut offsets = vec![0usize; count + 1];
    for &(i, j, _) in &merged {
        if row[i as usize] != u32::MAX && row[j as usize] != u32::MAX {
            offsets[row[i as usize] as usize + 1] += 1;
            offsets[row[j as usize] as usize + 1] += 1;
        }
    }
    for r in 0..count {
        offsets[r + 1] += offsets[r];
    }
    let mut cursor = offsets.clone();
    let mut neighbours = vec![(0u32, 0.0f64); offsets[count]];
    for &(i, j, weight) in &merged {
        let (ri, rj) = (row[i as usize], row[j as usize]);
        for (r, other, other_row) in [(ri, j, rj), (rj, i, ri)] {
            if r == u32::MAX {
                continue;
            }
            diagonal[r as usize] += weight;
            if other_row == u32::MAX {
                let fixed = uv[other as usize];
                rhs[0][r as usize] += weight * fixed.x;
                rhs[1][r as usize] += weight * fixed.y;
            } else {
                neighbours[cursor[r as usize]] = (other_row, weight);
                cursor[r as usize] += 1;
            }
        }
    }
    let apply = |x: &[f64], out: &mut [f64]| {
        for r in 0..count {
            let mut value = diagonal[r] * x[r];
            for &(other, weight) in &neighbours[offsets[r]..offsets[r + 1]] {
                value -= weight * x[other as usize];
            }
            out[r] = value;
        }
    };
    let cap = (1_000 + 4 * count).min(60_000);
    let mut stats = SolveStats {
        iterations: 0,
        converged: true,
    };
    for (axis, rhs) in rhs.iter().enumerate() {
        let mut x = vec![0.0; count];
        let solved = pcg(apply, &diagonal, rhs, &mut x, cap, 1.0e-12, cancel);
        stats.iterations += solved.iterations;
        stats.converged &= solved.converged;
        for vertex in 0..vertex_count {
            if row[vertex] != u32::MAX {
                let value = x[row[vertex] as usize];
                if axis == 0 {
                    uv[vertex].x = value;
                } else {
                    uv[vertex].y = value;
                }
            }
        }
    }
    Some((uv, stats))
}
