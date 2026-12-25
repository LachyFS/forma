//! Small sparse linear algebra for the UV solvers: a compressed sparse row
//! matrix, CGLS (conjugate gradient on the normal equations of a least
//! squares system) with Jacobi preconditioning, and a matrix-free
//! preconditioned conjugate gradient for symmetric positive definite systems.
//!
//! Everything runs in f64, single threaded, in a fixed order, so results are
//! deterministic. Every solve has an iteration cap, and stops early once its
//! `cancel` flag is set.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Outcome of an iterative solve.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SolveStats {
    pub iterations: usize,
    pub converged: bool,
}

/// A sparse matrix in compressed sparse row form.
#[derive(Clone, Debug, Default)]
pub(crate) struct SparseMatrix {
    cols: usize,
    row_offsets: Vec<usize>,
    columns: Vec<u32>,
    values: Vec<f64>,
}

impl SparseMatrix {
    /// An empty matrix with `cols` columns; add rows with [`Self::push_row`].
    pub fn new(cols: usize) -> Self {
        Self {
            cols,
            row_offsets: vec![0],
            columns: Vec::new(),
            values: Vec::new(),
        }
    }

    /// Reserve room for `rows` more rows of about `per_row` entries.
    pub fn reserve(&mut self, rows: usize, per_row: usize) {
        self.row_offsets.reserve(rows);
        self.columns.reserve(rows * per_row);
        self.values.reserve(rows * per_row);
    }

    pub fn rows(&self) -> usize {
        self.row_offsets.len() - 1
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Append a row. Entries with out-of-range columns or zero values are
    /// dropped; repeated columns are summed.
    pub fn push_row(&mut self, entries: &[(usize, f64)]) {
        let start = self.columns.len();
        for &(column, value) in entries {
            if column >= self.cols || value == 0.0 || !value.is_finite() {
                continue;
            }
            match self.columns[start..]
                .iter()
                .position(|&c| c as usize == column)
            {
                Some(k) => self.values[start + k] += value,
                None => {
                    self.columns.push(column as u32);
                    self.values.push(value);
                }
            }
        }
        self.row_offsets.push(self.columns.len());
    }

    /// `out = A x`.
    pub fn mul(&self, x: &[f64], out: &mut [f64]) {
        for (row, value) in out.iter_mut().enumerate() {
            let range = self.row_offsets[row]..self.row_offsets[row + 1];
            *value = self.columns[range.clone()]
                .iter()
                .zip(&self.values[range])
                .map(|(&c, &v)| v * x[c as usize])
                .sum();
        }
    }

    /// `out = Aᵀ y`.
    pub fn mul_transpose(&self, y: &[f64], out: &mut [f64]) {
        out.iter_mut().for_each(|v| *v = 0.0);
        for (row, &weight) in y.iter().enumerate() {
            if weight == 0.0 {
                continue;
            }
            let range = self.row_offsets[row]..self.row_offsets[row + 1];
            for (&c, &v) in self.columns[range.clone()].iter().zip(&self.values[range]) {
                out[c as usize] += v * weight;
            }
        }
    }

    /// Squared Euclidean norm of every column (the diagonal of `AᵀA`).
    pub fn column_norms_squared(&self) -> Vec<f64> {
        let mut norms = vec![0.0; self.cols];
        for (&c, &v) in self.columns.iter().zip(&self.values) {
            norms[c as usize] += v * v;
        }
        norms
    }
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Minimize `|A x - b|` by CGLS, the conjugate gradient method applied to the
/// normal equations `AᵀA x = Aᵀ b`, with Jacobi preconditioning (columns
/// scaled to unit norm). `x` holds the initial guess and receives the result.
/// Columns that are entirely zero keep their initial value. Stops when the
/// preconditioned normal-equation residual falls below `tolerance` relative
/// to its initial value, or after `max_iterations`.
pub(crate) fn cgls(
    a: &SparseMatrix,
    b: &[f64],
    x: &mut [f64],
    max_iterations: usize,
    tolerance: f64,
    cancel: &AtomicBool,
) -> SolveStats {
    let (rows, cols) = (a.rows(), a.cols());
    debug_assert_eq!(b.len(), rows);
    debug_assert_eq!(x.len(), cols);
    let scale: Vec<f64> = a
        .column_norms_squared()
        .into_iter()
        .map(|n| if n > 1.0e-300 { 1.0 / n.sqrt() } else { 0.0 })
        .collect();
    let mut residual = vec![0.0; rows];
    a.mul(x, &mut residual);
    for (r, &target) in residual.iter_mut().zip(b) {
        *r = target - *r;
    }
    let mut s = vec![0.0; cols];
    a.mul_transpose(&residual, &mut s);
    for (value, &d) in s.iter_mut().zip(&scale) {
        *value *= d;
    }
    let mut p = s.clone();
    let mut gamma = dot(&s, &s);
    // Relative to the right-hand side so a perfect initial guess stops at once.
    let mut reference = vec![0.0; cols];
    a.mul_transpose(b, &mut reference);
    let reference_norm = reference
        .iter()
        .zip(&scale)
        .map(|(v, d)| (v * d) * (v * d))
        .sum::<f64>()
        .sqrt()
        .max(gamma.sqrt())
        .max(1.0e-300);
    let mut stats = SolveStats::default();
    let mut z = vec![0.0; cols];
    let mut q = vec![0.0; rows];
    while stats.iterations < max_iterations && !cancel.load(Relaxed) {
        if gamma.sqrt() <= tolerance * reference_norm {
            stats.converged = true;
            break;
        }
        for ((zi, &pi), &d) in z.iter_mut().zip(&p).zip(&scale) {
            *zi = pi * d;
        }
        a.mul(&z, &mut q);
        let qq = dot(&q, &q);
        if qq <= 0.0 || !qq.is_finite() {
            break;
        }
        let alpha = gamma / qq;
        for (xi, &zi) in x.iter_mut().zip(&z) {
            *xi += alpha * zi;
        }
        for (ri, &qi) in residual.iter_mut().zip(&q) {
            *ri -= alpha * qi;
        }
        a.mul_transpose(&residual, &mut s);
        for (value, &d) in s.iter_mut().zip(&scale) {
            *value *= d;
        }
        let next = dot(&s, &s);
        let beta = next / gamma;
        for (pi, &si) in p.iter_mut().zip(&s) {
            *pi = si + beta * *pi;
        }
        gamma = next;
        stats.iterations += 1;
    }
    if !stats.converged && gamma.sqrt() <= tolerance * reference_norm {
        stats.converged = true;
    }
    stats
}

/// Solve the symmetric positive (semi)definite system `M x = b` by the
/// conjugate gradient method with a Jacobi preconditioner. `apply` computes
/// `out = M v`; `diagonal` is the diagonal of `M` (entries that are not
/// positive leave their unknown unpreconditioned). `x` holds the initial guess
/// and receives the result.
pub(crate) fn pcg(
    mut apply: impl FnMut(&[f64], &mut [f64]),
    diagonal: &[f64],
    b: &[f64],
    x: &mut [f64],
    max_iterations: usize,
    tolerance: f64,
    cancel: &AtomicBool,
) -> SolveStats {
    let n = b.len();
    let inverse: Vec<f64> = diagonal
        .iter()
        .map(|&d| if d > 1.0e-300 { 1.0 / d } else { 1.0 })
        .collect();
    let mut residual = vec![0.0; n];
    apply(x, &mut residual);
    for (r, &target) in residual.iter_mut().zip(b) {
        *r = target - *r;
    }
    let reference = dot(b, b).sqrt().max(1.0e-300);
    let mut z: Vec<f64> = residual.iter().zip(&inverse).map(|(r, d)| r * d).collect();
    let mut p = z.clone();
    let mut rz = dot(&residual, &z);
    let mut q = vec![0.0; n];
    let mut stats = SolveStats::default();
    while stats.iterations < max_iterations && !cancel.load(Relaxed) {
        if dot(&residual, &residual).sqrt() <= tolerance * reference {
            stats.converged = true;
            break;
        }
        apply(&p, &mut q);
        let pq = dot(&p, &q);
        if pq <= 0.0 || !pq.is_finite() {
            break;
        }
        let alpha = rz / pq;
        for (xi, &pi) in x.iter_mut().zip(&p) {
            *xi += alpha * pi;
        }
        for (ri, &qi) in residual.iter_mut().zip(&q) {
            *ri -= alpha * qi;
        }
        for ((zi, &ri), &d) in z.iter_mut().zip(&residual).zip(&inverse) {
            *zi = ri * d;
        }
        let next = dot(&residual, &z);
        let beta = next / rz;
        for (pi, &zi) in p.iter_mut().zip(&z) {
            *pi = zi + beta * *pi;
        }
        rz = next;
        stats.iterations += 1;
    }
    if !stats.converged && dot(&residual, &residual).sqrt() <= tolerance * reference {
        stats.converged = true;
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgls_solves_an_overdetermined_system() {
        // Fit y = 2x + 1 through four exact points.
        let mut a = SparseMatrix::new(2);
        let mut b = Vec::new();
        for x in 0..4 {
            a.push_row(&[(0, x as f64), (1, 1.0)]);
            b.push(2.0 * x as f64 + 1.0);
        }
        let mut x = vec![0.0; 2];
        let stats = cgls(&a, &b, &mut x, 100, 1.0e-12, &AtomicBool::new(false));
        assert!(stats.converged);
        assert!((x[0] - 2.0).abs() < 1.0e-9 && (x[1] - 1.0).abs() < 1.0e-9);
    }

    #[test]
    fn a_set_flag_stops_both_solvers_before_they_start() {
        let mut a = SparseMatrix::new(1);
        a.push_row(&[(0, 2.0)]);
        let cancel = AtomicBool::new(true);
        let (mut x, mut y) = (vec![0.0], vec![0.0]);
        let least_squares = cgls(&a, &[6.0], &mut x, 100, 1.0e-12, &cancel);
        let gradient = pcg(
            |v, out| out[0] = 2.0 * v[0],
            &[2.0],
            &[6.0],
            &mut y,
            100,
            1.0e-12,
            &cancel,
        );
        for stats in [least_squares, gradient] {
            assert_eq!((stats.iterations, stats.converged), (0, false));
        }
        assert_eq!((x[0], y[0]), (0.0, 0.0));
    }

    #[test]
    fn pcg_solves_a_tridiagonal_system() {
        let n = 50;
        let apply = |v: &[f64], out: &mut [f64]| {
            for i in 0..n {
                let mut value = 4.0 * v[i];
                if i > 0 {
                    value -= v[i - 1];
                }
                if i + 1 < n {
                    value -= v[i + 1];
                }
                out[i] = value;
            }
        };
        let b = vec![1.0; n];
        let mut x = vec![0.0; n];
        let stats = pcg(
            apply,
            &vec![4.0; n],
            &b,
            &mut x,
            200,
            1.0e-12,
            &AtomicBool::new(false),
        );
        assert!(stats.converged);
        let mut check = vec![0.0; n];
        apply(&x, &mut check);
        assert!(check.iter().all(|v| (v - 1.0).abs() < 1.0e-9));
    }
}
