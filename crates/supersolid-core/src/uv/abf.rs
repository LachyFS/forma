//! Angle based flattening, ABF++ (Sheffer, Lévy, Mogilnitsky and Bogomyakov,
//! 2005), the solver behind Blender's "Angle Based" unwrap.
//!
//! Unknowns are the planar angles `alpha` of every triangle corner. The
//! energy `sum ((alpha - beta) / beta)^2` keeps them close to the optimal
//! angles `beta` (the 3D angles, scaled to sum to 2 pi around interior
//! vertices) subject to three constraint families:
//!
//! - triangle: the angles of each triangle sum to pi;
//! - planarity: the angles around each interior vertex sum to 2 pi;
//! - length: around each interior vertex, the sine rule closes up, written
//!   in log form `sum ln sin(next) - sum ln sin(prev) = 0` (better scaled
//!   than the product form for high-valence vertices).
//!
//! Each Newton step solves the KKT system with ABF++'s reduction: the
//! diagonal energy Hessian and the triangle constraints are eliminated in
//! closed form, leaving a symmetric positive definite system in the
//! planarity and length multipliers, solved matrix-free by preconditioned
//! conjugate gradients. Constraint curvature is dropped from the Hessian as
//! in the paper. Steps are capped at 0.25 rad per angle.
use super::sparse::pcg;
use std::f64::consts::{PI, TAU};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Smallest and largest optimal angle (Blender clamps to 1 and 179 degrees).
const MIN_BETA: f64 = PI / 180.0;
const MAX_BETA: f64 = PI - MIN_BETA;
/// Angles stay strictly inside `(0, pi)` during the iteration.
const MIN_ALPHA: f64 = 1.0e-6;
const MAX_STEP: f64 = 0.25;
const CONSTRAINT_TOLERANCE: f64 = 1.0e-10;
const GRADIENT_TOLERANCE: f64 = 1.0e-6;
/// Constraint residual still accepted when the iteration cap is reached.
const ACCEPT_TOLERANCE: f64 = 1.0e-7;

/// Planar angles found by ABF and the Newton iterations used.
pub(crate) struct AbfSolution {
    pub angles: Vec<[f64; 3]>,
    pub iterations: usize,
}

/// Per corner: up to three (row, coefficient) entries of the planarity and
/// length constraint Jacobian `J2`.
#[derive(Clone, Copy)]
struct Entries {
    rows: [u32; 3],
    coefficients: [f64; 3],
}

const NO_ROW: u32 = u32::MAX;

impl Entries {
    fn dot(&self, x: &[f64]) -> f64 {
        let mut sum = 0.0;
        for (row, coefficient) in self.rows.iter().zip(&self.coefficients) {
            if *row != NO_ROW {
                sum += coefficient * x[*row as usize];
            }
        }
        sum
    }

    fn scatter(&self, value: f64, out: &mut [f64]) {
        for (row, coefficient) in self.rows.iter().zip(&self.coefficients) {
            if *row != NO_ROW {
                out[*row as usize] += coefficient * value;
            }
        }
    }
}

/// Solve for planar angles. `interior[v]` marks vertices whose angle sums
/// and sine rule are constrained. Returns `None` when the iteration fails or
/// ends without satisfying the constraints.
pub(crate) fn solve(
    triangles: &[[u32; 3]],
    angles_3d: &[[f64; 3]],
    interior: &[bool],
    max_iterations: usize,
    cancel: &AtomicBool,
) -> Option<AbfSolution> {
    let corner_count = triangles.len() * 3;
    let vertex_count = interior.len();
    let mut interior_row = vec![NO_ROW; vertex_count];
    let mut interior_count = 0usize;
    for (vertex, &flag) in interior.iter().enumerate() {
        if flag {
            interior_row[vertex] = interior_count as u32;
            interior_count += 1;
        }
    }
    let row_count = 2 * interior_count;
    // Optimal angles: clamped 3D angles, scaled to 2 pi around interior vertices.
    let mut beta: Vec<f64> = angles_3d
        .iter()
        .flat_map(|a| a.map(|a| if a.is_finite() { a } else { PI / 3.0 }))
        .map(|a| a.clamp(MIN_BETA, MAX_BETA))
        .collect();
    let mut angle_sum = vec![0.0; vertex_count];
    for (corner, &b) in beta.iter().enumerate() {
        angle_sum[triangles[corner / 3][corner % 3] as usize] += b;
    }
    for (corner, b) in beta.iter_mut().enumerate() {
        let vertex = triangles[corner / 3][corner % 3] as usize;
        if interior[vertex] && angle_sum[vertex] > 0.0 {
            *b = (*b * TAU / angle_sum[vertex]).clamp(MIN_BETA, MAX_BETA);
        }
    }
    let hessian: Vec<f64> = beta.iter().map(|b| 2.0 / (b * b)).collect();
    let inverse: Vec<f64> = hessian.iter().map(|h| 1.0 / h).collect();
    let mut alpha = beta.clone();
    let mut lambda_triangle = vec![0.0; triangles.len()];
    let mut lambda = vec![0.0; row_count];
    let mut entries = vec![
        Entries {
            rows: [NO_ROW; 3],
            coefficients: [0.0; 3],
        };
        corner_count
    ];
    let mut gradient = vec![0.0; corner_count];
    let mut constraint = vec![0.0; row_count];
    let mut triangle_constraint = vec![0.0; triangles.len()];
    let mut iterations = 0;
    let mut converged = false;
    let mut residual: f64;
    loop {
        if cancel.load(Relaxed) {
            return None;
        }
        // Jacobian entries and constraint values at the current angles.
        constraint.iter_mut().for_each(|c| *c = 0.0);
        for (t, triangle) in triangles.iter().enumerate() {
            triangle_constraint[t] = alpha[3 * t] + alpha[3 * t + 1] + alpha[3 * t + 2] - PI;
            for k in 0..3 {
                let corner = 3 * t + k;
                let (x, y, z) = (
                    triangle[k] as usize,
                    triangle[(k + 2) % 3] as usize,
                    triangle[(k + 1) % 3] as usize,
                );
                let cot = alpha[corner].cos() / alpha[corner].sin();
                let log_sin = alpha[corner].sin().ln();
                let mut entry = Entries {
                    rows: [NO_ROW; 3],
                    coefficients: [0.0; 3],
                };
                if interior_row[x] != NO_ROW {
                    let row = interior_row[x] as usize;
                    entry.rows[0] = row as u32;
                    entry.coefficients[0] = 1.0;
                    constraint[row] += alpha[corner];
                }
                // This corner is "next" around y and "prev" around z.
                if interior_row[y] != NO_ROW {
                    let row = interior_count + interior_row[y] as usize;
                    entry.rows[1] = row as u32;
                    entry.coefficients[1] = cot;
                    constraint[row] += log_sin;
                }
                if interior_row[z] != NO_ROW {
                    let row = interior_count + interior_row[z] as usize;
                    entry.rows[2] = row as u32;
                    entry.coefficients[2] = -cot;
                    constraint[row] -= log_sin;
                }
                entries[corner] = entry;
            }
        }
        for c in &mut constraint[..interior_count] {
            *c -= TAU;
        }
        for (t, &lt) in lambda_triangle.iter().enumerate() {
            for k in 0..3 {
                let corner = 3 * t + k;
                gradient[corner] = hessian[corner] * (alpha[corner] - beta[corner])
                    + lt
                    + entries[corner].dot(&lambda);
            }
        }
        residual = constraint
            .iter()
            .chain(&triangle_constraint)
            .fold(0.0f64, |m, c| m.max(c.abs()));
        let stationarity = gradient.iter().fold(0.0f64, |m, g| m.max(g.abs()));
        if !residual.is_finite() || !stationarity.is_finite() {
            return None;
        }
        if residual < CONSTRAINT_TOLERANCE && stationarity < GRADIENT_TOLERANCE {
            converged = true;
            break;
        }
        if iterations >= max_iterations {
            break;
        }
        iterations += 1;

        // Newton step. b1 = -grad, b2 = -constraints.
        let mut r1 = vec![0.0; triangles.len()];
        let mut a_inv = vec![0.0; triangles.len()];
        let mut q = vec![0.0; corner_count];
        for t in 0..triangles.len() {
            let corners = [3 * t, 3 * t + 1, 3 * t + 2];
            let a: f64 = corners.iter().map(|&c| inverse[c]).sum();
            a_inv[t] = 1.0 / a;
            r1[t] = corners
                .iter()
                .map(|&c| -inverse[c] * gradient[c])
                .sum::<f64>()
                + triangle_constraint[t];
            for &c in &corners {
                q[c] = inverse[c] * (-gradient[c] - r1[t] * a_inv[t]);
            }
        }
        let mut rhs = constraint.clone();
        for (corner, entry) in entries.iter().enumerate() {
            entry.scatter(q[corner], &mut rhs);
        }
        // rhs = J2 q - b2 = J2 q + constraints.
        let mut diagonal = vec![0.0; row_count];
        for t in 0..triangles.len() {
            let mut rows = [NO_ROW; 9];
            let mut values = [[0.0f64; 3]; 9];
            let mut used = 0;
            for k in 0..3 {
                let entry = &entries[3 * t + k];
                for (row, coefficient) in entry.rows.iter().zip(&entry.coefficients) {
                    if *row == NO_ROW {
                        continue;
                    }
                    let slot = match rows[..used].iter().position(|r| r == row) {
                        Some(slot) => slot,
                        None => {
                            rows[used] = *row;
                            used += 1;
                            used - 1
                        }
                    };
                    values[slot][k] += coefficient;
                }
            }
            for slot in 0..used {
                let v = values[slot];
                let d = [inverse[3 * t], inverse[3 * t + 1], inverse[3 * t + 2]];
                let weighted: f64 = (0..3).map(|k| d[k] * v[k]).sum();
                let quadratic: f64 = (0..3).map(|k| d[k] * v[k] * v[k]).sum();
                diagonal[rows[slot] as usize] += quadratic - weighted * weighted * a_inv[t];
            }
        }
        let mut delta_lambda = vec![0.0; row_count];
        if row_count > 0 {
            let mut spread = vec![0.0; corner_count];
            let apply = |x: &[f64], out: &mut [f64]| {
                for (corner, entry) in entries.iter().enumerate() {
                    spread[corner] = entry.dot(x);
                }
                out.iter_mut().for_each(|o| *o = 0.0);
                for (t, &scale) in a_inv.iter().enumerate() {
                    let corners = [3 * t, 3 * t + 1, 3 * t + 2];
                    let mean = corners.iter().map(|&c| inverse[c] * spread[c]).sum::<f64>() * scale;
                    for &c in &corners {
                        let value = inverse[c] * (spread[c] - mean);
                        entries[c].scatter(value, out);
                    }
                }
            };
            let cap = (500 + 2 * row_count).min(20_000);
            pcg(
                apply,
                &diagonal,
                &rhs,
                &mut delta_lambda,
                cap,
                1.0e-9,
                cancel,
            );
        }
        // Back-substitute the triangle multipliers and the angle step.
        let mut delta_alpha = vec![0.0; corner_count];
        let mut delta_triangle = vec![0.0; triangles.len()];
        let mut largest = 0.0f64;
        for t in 0..triangles.len() {
            let corners = [3 * t, 3 * t + 1, 3 * t + 2];
            let spread: [f64; 3] = corners.map(|c| entries[c].dot(&delta_lambda));
            let coupling: f64 = (0..3).map(|k| inverse[corners[k]] * spread[k]).sum();
            delta_triangle[t] = (r1[t] - coupling) * a_inv[t];
            for k in 0..3 {
                let c = corners[k];
                delta_alpha[c] = inverse[c] * (-gradient[c] - delta_triangle[t] - spread[k]);
                largest = largest.max(delta_alpha[c].abs());
            }
        }
        if !largest.is_finite() {
            return None;
        }
        let step = if largest > MAX_STEP {
            MAX_STEP / largest
        } else {
            1.0
        };
        for (a, d) in alpha.iter_mut().zip(&delta_alpha) {
            *a = (*a + step * d).clamp(MIN_ALPHA, PI - MIN_ALPHA);
        }
        for (l, d) in lambda_triangle.iter_mut().zip(&delta_triangle) {
            *l += step * d;
        }
        for (l, d) in lambda.iter_mut().zip(&delta_lambda) {
            *l += step * d;
        }
    }
    if !converged && residual >= ACCEPT_TOLERANCE {
        return None;
    }
    Some(AbfSolution {
        angles: alpha.as_chunks::<3>().0.to_vec(),
        iterations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_flag_ends_the_solve() {
        // A four sided pyramid, seen from above.
        let triangles = [[0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 1]];
        let angles = [[0.9, (PI - 0.9) / 2.0, (PI - 0.9) / 2.0]; 4];
        let interior = [true, false, false, false, false];
        let run = |cancelled| {
            let cancel = AtomicBool::new(cancelled);
            solve(&triangles, &angles, &interior, 50, &cancel).is_some()
        };
        assert!(run(false));
        assert!(!run(true));
    }
}
