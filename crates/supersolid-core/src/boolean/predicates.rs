//! Robust geometric predicates with exact signs for any finite `f64` input.
//!
//! Each predicate first evaluates its determinant in plain floating point and
//! accepts the result when its magnitude exceeds a static error bound
//! (Shewchuk's stage A bounds, which cover the rounding of the coordinate
//! differences too). Otherwise it recomputes the determinant exactly with
//! floating-point expansion arithmetic: coordinate differences become exact
//! two-term expansions, products use fused multiply-add for their exact
//! error term, and sums are nonoverlapping expansions whose largest
//! component carries the exact sign. The exact path allocates, but it only
//! runs for nearly degenerate input.
//!
//! The returned value has the exact sign of the determinant; its magnitude
//! is approximate.
use glam::{DVec2, DVec3};

/// Half an ulp of one: 2^-53.
const EPSILON: f64 = f64::EPSILON * 0.5;
const ORIENT2D_BOUND: f64 = (3.0 + 16.0 * EPSILON) * EPSILON;
const ORIENT3D_BOUND: f64 = (7.0 + 56.0 * EPSILON) * EPSILON;
const INCIRCLE_BOUND: f64 = (10.0 + 96.0 * EPSILON) * EPSILON;

/// Positive when `a`, `b`, `c` turn counter-clockwise, negative when
/// clockwise, zero when collinear. Equals `(b - a) x (c - a)` in sign.
pub(crate) fn orient2d(a: DVec2, b: DVec2, c: DVec2) -> f64 {
    let left = (a.x - c.x) * (b.y - c.y);
    let right = (a.y - c.y) * (b.x - c.x);
    let det = left - right;
    let bound = ORIENT2D_BOUND * (left.abs() + right.abs());
    if det > bound || -det > bound {
        return det;
    }
    let acx = diff(a.x, c.x);
    let bcy = diff(b.y, c.y);
    let acy = diff(a.y, c.y);
    let bcx = diff(b.x, c.x);
    estimate(&sum(&product(&acx, &bcy), &negate(&product(&acy, &bcx))))
}

/// Positive when `d` lies below the plane through `a`, `b`, `c` (the side
/// opposite to `(b - a) x (c - a)`), negative above, zero when coplanar.
pub(crate) fn orient3d(a: DVec3, b: DVec3, c: DVec3, d: DVec3) -> f64 {
    let adx = a.x - d.x;
    let bdx = b.x - d.x;
    let cdx = c.x - d.x;
    let ady = a.y - d.y;
    let bdy = b.y - d.y;
    let cdy = c.y - d.y;
    let adz = a.z - d.z;
    let bdz = b.z - d.z;
    let cdz = c.z - d.z;
    let bdxcdy = bdx * cdy;
    let cdxbdy = cdx * bdy;
    let cdxady = cdx * ady;
    let adxcdy = adx * cdy;
    let adxbdy = adx * bdy;
    let bdxady = bdx * ady;
    let det = adz * (bdxcdy - cdxbdy) + bdz * (cdxady - adxcdy) + cdz * (adxbdy - bdxady);
    let permanent = (bdxcdy.abs() + cdxbdy.abs()) * adz.abs()
        + (cdxady.abs() + adxcdy.abs()) * bdz.abs()
        + (adxbdy.abs() + bdxady.abs()) * cdz.abs();
    let bound = ORIENT3D_BOUND * permanent;
    if det > bound || -det > bound {
        return det;
    }
    let [adx, ady, adz] = [diff(a.x, d.x), diff(a.y, d.y), diff(a.z, d.z)];
    let [bdx, bdy, bdz] = [diff(b.x, d.x), diff(b.y, d.y), diff(b.z, d.z)];
    let [cdx, cdy, cdz] = [diff(c.x, d.x), diff(c.y, d.y), diff(c.z, d.z)];
    let bc = sum(&product(&bdx, &cdy), &negate(&product(&cdx, &bdy)));
    let ca = sum(&product(&cdx, &ady), &negate(&product(&adx, &cdy)));
    let ab = sum(&product(&adx, &bdy), &negate(&product(&bdx, &ady)));
    let total = sum(
        &sum(&product(&adz, &bc), &product(&bdz, &ca)),
        &product(&cdz, &ab),
    );
    estimate(&total)
}

/// Positive when `d` lies inside the circle through the counter-clockwise
/// triangle `a`, `b`, `c`, negative outside, zero on it.
pub(crate) fn incircle(a: DVec2, b: DVec2, c: DVec2, d: DVec2) -> f64 {
    let adx = a.x - d.x;
    let bdx = b.x - d.x;
    let cdx = c.x - d.x;
    let ady = a.y - d.y;
    let bdy = b.y - d.y;
    let cdy = c.y - d.y;
    let bdxcdy = bdx * cdy;
    let cdxbdy = cdx * bdy;
    let alift = adx * adx + ady * ady;
    let cdxady = cdx * ady;
    let adxcdy = adx * cdy;
    let blift = bdx * bdx + bdy * bdy;
    let adxbdy = adx * bdy;
    let bdxady = bdx * ady;
    let clift = cdx * cdx + cdy * cdy;
    let det = alift * (bdxcdy - cdxbdy) + blift * (cdxady - adxcdy) + clift * (adxbdy - bdxady);
    let permanent = (bdxcdy.abs() + cdxbdy.abs()) * alift
        + (cdxady.abs() + adxcdy.abs()) * blift
        + (adxbdy.abs() + bdxady.abs()) * clift;
    let bound = INCIRCLE_BOUND * permanent;
    if det > bound || -det > bound {
        return det;
    }
    let [adx, ady] = [diff(a.x, d.x), diff(a.y, d.y)];
    let [bdx, bdy] = [diff(b.x, d.x), diff(b.y, d.y)];
    let [cdx, cdy] = [diff(c.x, d.x), diff(c.y, d.y)];
    let lift = |x: &[f64], y: &[f64]| sum(&product(x, x), &product(y, y));
    let bc = sum(&product(&bdx, &cdy), &negate(&product(&cdx, &bdy)));
    let ca = sum(&product(&cdx, &ady), &negate(&product(&adx, &cdy)));
    let ab = sum(&product(&adx, &bdy), &negate(&product(&bdx, &ady)));
    let total = sum(
        &sum(
            &product(&lift(&adx, &ady), &bc),
            &product(&lift(&bdx, &bdy), &ca),
        ),
        &product(&lift(&cdx, &cdy), &ab),
    );
    estimate(&total)
}

/// `a + b` as a value and its exact rounding error.
#[inline]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let bv = x - a;
    let av = x - bv;
    (x, (a - av) + (b - bv))
}

/// `a - b` exactly, as a nonoverlapping expansion (smallest first).
fn diff(a: f64, b: f64) -> Vec<f64> {
    let x = a - b;
    let bv = a - x;
    let av = x + bv;
    let error = (a - av) + (bv - b);
    let mut out = Vec::with_capacity(2);
    if error != 0.0 {
        out.push(error);
    }
    out.push(x);
    out
}

/// `e + b` for an expansion `e` (Shewchuk's grow-expansion, zero-eliminating).
fn grow(e: &[f64], b: f64) -> Vec<f64> {
    let mut out = Vec::with_capacity(e.len() + 1);
    let mut q = b;
    for &component in e {
        let (sum, error) = two_sum(q, component);
        if error != 0.0 {
            out.push(error);
        }
        q = sum;
    }
    if q != 0.0 || out.is_empty() {
        out.push(q);
    }
    out
}

fn sum(e: &[f64], f: &[f64]) -> Vec<f64> {
    let mut out = e.to_vec();
    for &component in f {
        out = grow(&out, component);
    }
    out
}

/// `e * b` exactly (Shewchuk's scale-expansion, zero-eliminating).
fn scale(e: &[f64], b: f64) -> Vec<f64> {
    let mut out = Vec::with_capacity(e.len() * 2);
    let Some((&first, rest)) = e.split_first() else {
        return vec![0.0];
    };
    let mut q = first * b;
    let error = first.mul_add(b, -q);
    if error != 0.0 {
        out.push(error);
    }
    for &component in rest {
        let high = component * b;
        let low = component.mul_add(b, -high);
        let (sum, error) = two_sum(q, low);
        if error != 0.0 {
            out.push(error);
        }
        let (total, error) = two_sum(high, sum);
        if error != 0.0 {
            out.push(error);
        }
        q = total;
    }
    if q != 0.0 || out.is_empty() {
        out.push(q);
    }
    out
}

fn product(e: &[f64], f: &[f64]) -> Vec<f64> {
    let mut out = vec![0.0];
    for &component in f {
        out = sum(&out, &scale(e, component));
    }
    out
}

fn negate(e: &[f64]) -> Vec<f64> {
    e.iter().map(|x| -x).collect()
}

/// The largest component, which carries the expansion's exact sign.
fn estimate(e: &[f64]) -> f64 {
    e.iter().rev().copied().find(|&x| x != 0.0).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_signs_for_nearly_degenerate_input() {
        // Points on a line with tiny perturbations that plain arithmetic
        // misjudges.
        let a = DVec2::new(0.1, 0.1);
        let b = DVec2::new(0.3, 0.3);
        let c = DVec2::new(0.7, 0.7);
        assert_eq!(orient2d(a, b, c), 0.0);
        let above = DVec2::new(0.7, f64::from_bits(0.7f64.to_bits() + 1));
        assert!(orient2d(a, b, above) > 0.0);
        let below = DVec2::new(0.7, f64::from_bits(0.7f64.to_bits() - 1));
        assert!(orient2d(a, b, below) < 0.0);

        let p = [
            DVec3::new(0.1, 0.2, 0.3),
            DVec3::new(1.7, 0.4, 0.9),
            DVec3::new(0.3, 1.1, 0.5),
        ];
        let on = p[0] * 0.25 + p[1] * 0.5 + p[2] * 0.25;
        let normal = (p[1] - p[0]).cross(p[2] - p[0]);
        let exact = orient3d(p[0], p[1], p[2], on);
        // The rounded affine combination is off the plane by at most an ulp;
        // the sign must match a nudge far larger than that rounding.
        for scale in [1.0e-9, -1.0e-9] {
            let nudged = on + normal * scale;
            let value = orient3d(p[0], p[1], p[2], nudged);
            assert_eq!(value.signum(), -scale.signum(), "{value}");
        }
        assert!(exact.abs() < 1.0e-14);
        let flat = [
            DVec3::new(0.0, 0.0, 1.0),
            DVec3::new(1.0, 0.0, 1.0),
            DVec3::new(0.0, 1.0, 1.0),
        ];
        assert_eq!(
            orient3d(flat[0], flat[1], flat[2], DVec3::new(0.3, 0.7, 1.0)),
            0.0
        );
        assert!(orient3d(flat[0], flat[1], flat[2], DVec3::new(0.3, 0.7, 0.0)) > 0.0);

        let square = [
            DVec2::new(0.0, 0.0),
            DVec2::new(1.0, 0.0),
            DVec2::new(1.0, 1.0),
        ];
        assert_eq!(
            incircle(square[0], square[1], square[2], DVec2::new(0.0, 1.0)),
            0.0
        );
        assert!(incircle(square[0], square[1], square[2], DVec2::new(0.5, 0.5)) > 0.0);
        assert!(incircle(square[0], square[1], square[2], DVec2::new(2.0, 2.0)) < 0.0);
        let nudge = DVec2::new(0.0, f64::from_bits(1.0f64.to_bits() + 1));
        assert!(incircle(square[0], square[1], square[2], nudge) < 0.0);
    }
}
