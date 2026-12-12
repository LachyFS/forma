//! Corner patches (Blender's vertex mesh in "patch" style) over a loop of
//! profiles.
//!
//! A patch with `n` sides of `s` segments is split into `n` quadrants, one
//! per corner. Quadrant `i` is the grid `(a, b)` with `a, b` in
//! `0..=s / 2`: `a` steps in from side `i` (and along side `i - 1`), `b`
//! steps in from side `i - 1` (and along side `i`). Even segment counts meet
//! at a shared centre vertex along spokes from the side midpoints; odd counts
//! leave a central polygon. This is Blender's vertex mesh indexing
//! `(i, j, k)` with `j = a`, `k = b`.
use super::profile::{Profile, Spacing, center_fullness};
use glam::DVec3;

/// Interior point positions of one corner patch.
pub(super) struct Patch<'a> {
    sides: &'a [Profile],
    spacing: &'a Spacing,
    segments: usize,
    mode: Mode,
}

enum Mode {
    /// Three profiles sharing one centre: the superellipsoid octant
    /// `x^r + y^r + z^r = 1`, mapped affinely onto the corner. Exact for
    /// cube-like corners (a sphere octant for circular profiles).
    Canonical {
        origin: DVec3,
        axes: [DVec3; 3],
        r: f64,
        apex: DVec3,
    },
    /// A Coons patch per quadrant, bounded by half profiles and spokes from
    /// the side midpoints to a centre moved from the corners' centroid
    /// towards the original vertex (Blender's profile "fullness").
    Coons {
        center: DVec3,
        mids: Vec<DVec3>,
        controls: Option<Vec<DVec3>>,
    },
}

impl<'a> Patch<'a> {
    /// The patch over `sides` (side `i` runs from corner `i` to corner
    /// `i + 1`, counter-clockwise) around the original `vertex`.
    pub fn new(sides: &'a [Profile], spacing: &'a Spacing, segments: usize, vertex: DVec3) -> Self {
        let mode = canonical(sides, spacing).unwrap_or_else(|| coons_mode(sides, spacing, vertex));
        Self {
            sides,
            spacing,
            segments,
            mode,
        }
    }

    /// The point `(a, b)` of quadrant `i`.
    pub fn point(&self, i: usize, a: usize, b: usize) -> DVec3 {
        let n = self.sides.len();
        let s = self.segments as f64;
        let alpha = a as f64 / s;
        let beta = b as f64 / s;
        let previous = (i + n - 1) % n;
        match &self.mode {
            Mode::Canonical {
                origin,
                axes,
                r,
                apex,
            } => {
                let side = |k: usize, tau: f64| {
                    let (x, y) = self.spacing.point(tau);
                    let mut q = DVec3::ZERO;
                    q[k] = x;
                    q[(k + 1) % 3] = y;
                    q
                };
                let mid = |k: usize| side(k, 0.5);
                let spoke = |k: usize, t: f64| mid(k).lerp(*apex, t);
                let mut corner = DVec3::ZERO;
                corner[i] = 1.0;
                let q = coons(
                    [
                        side(i, beta),
                        spoke(previous, 2.0 * beta),
                        side(previous, 1.0 - alpha),
                        spoke(i, 2.0 * alpha),
                    ],
                    [corner, mid(previous), mid(i), *apex],
                    alpha,
                    beta,
                );
                let q = project_superellipsoid(q, *r);
                *origin + axes[0] * q.x + axes[1] * q.y + axes[2] * q.z
            }
            Mode::Coons {
                center,
                mids,
                controls,
            } => {
                let spoke = |k: usize, t: f64| match controls {
                    Some(controls) => bezier(mids[k], controls[k], *center, t),
                    None => mids[k].lerp(*center, t),
                };
                coons(
                    [
                        self.sides[i].eval(self.spacing, beta),
                        spoke(previous, 2.0 * beta),
                        self.sides[previous].eval(self.spacing, 1.0 - alpha),
                        spoke(i, 2.0 * alpha),
                    ],
                    [self.sides[i].start, mids[previous], mids[i], *center],
                    alpha,
                    beta,
                )
            }
        }
    }
}

/// Bilinearly blended Coons patch of a quadrant at `(alpha, beta)` in
/// `[0, 1/2]^2`. `edges` are the boundary values at `alpha = 0`,
/// `alpha = 1/2`, `beta = 0` and `beta = 1/2`; `corners` are the values at
/// `(0, 0)`, `(1/2, 0)`, `(0, 1/2)` and `(1/2, 1/2)`.
fn coons(edges: [DVec3; 4], corners: [DVec3; 4], alpha: f64, beta: f64) -> DVec3 {
    let u = (2.0 * alpha).clamp(0.0, 1.0);
    let v = (2.0 * beta).clamp(0.0, 1.0);
    let [a0, a1, b0, b1] = edges;
    let [p00, p10, p01, p11] = corners;
    (1.0 - u) * a0 + u * a1 + (1.0 - v) * b0 + v * b1
        - ((1.0 - u) * (1.0 - v) * p00 + u * (1.0 - v) * p10 + (1.0 - u) * v * p01 + u * v * p11)
}

fn bezier(a: DVec3, control: DVec3, b: DVec3, t: f64) -> DVec3 {
    let s = 1.0 - t;
    a * (s * s) + control * (2.0 * s * t) + b * (t * t)
}

/// Scale `q` onto the superellipsoid `|x|^r + |y|^r + |z|^r = 1`.
fn project_superellipsoid(q: DVec3, r: f64) -> DVec3 {
    let largest = q.abs().max_element();
    if largest <= 1.0e-12 {
        return q;
    }
    let scaled = q.abs() / largest;
    let norm = largest * (scaled.x.powf(r) + scaled.y.powf(r) + scaled.z.powf(r)).powf(1.0 / r);
    if norm > 1.0e-12 { q / norm } else { q }
}

fn canonical(sides: &[Profile], spacing: &Spacing) -> Option<Mode> {
    let r = spacing.exponent();
    if sides.len() != 3 || !(0.2..=64.0).contains(&r) || sides.iter().any(|side| side.linear) {
        return None;
    }
    let origin = (sides[0].center + sides[1].center + sides[2].center) / 3.0;
    let axes = [
        sides[0].start - origin,
        sides[1].start - origin,
        sides[2].start - origin,
    ];
    let scale = axes.iter().map(|a| a.length()).fold(0.0, f64::max);
    if scale <= 1.0e-12 {
        return None;
    }
    let spread = sides
        .iter()
        .map(|side| side.center.distance(origin))
        .fold(0.0, f64::max);
    let volume = axes[0].dot(axes[1].cross(axes[2])).abs();
    let lengths: f64 = axes.iter().map(|a| a.length()).product();
    if spread > 1.0e-3 * scale || volume < 1.0e-3 * lengths {
        return None;
    }
    Some(Mode::Canonical {
        origin,
        axes,
        r,
        apex: DVec3::splat(3.0f64.powf(-1.0 / r)),
    })
}

fn coons_mode(sides: &[Profile], spacing: &Spacing, vertex: DVec3) -> Mode {
    let n = sides.len() as f64;
    let corners: Vec<DVec3> = sides.iter().map(|side| side.start).collect();
    let mids: Vec<DVec3> = sides.iter().map(|side| side.eval(spacing, 0.5)).collect();
    let centroid = corners.iter().copied().sum::<DVec3>() / n;
    let center = centroid + (vertex - centroid) * center_fullness(spacing);
    let scale = corners
        .iter()
        .map(|c| c.distance(centroid))
        .fold(0.0, f64::max);
    let rise = center - centroid;
    let controls = if spacing.is_piecewise_linear() || rise.length() <= 1.0e-9 * scale {
        None
    } else {
        // Spokes rise from the side midpoints and level off at the centre.
        let up = rise.normalize();
        Some(
            mids.iter()
                .map(|&mid| {
                    let to_center = center - mid;
                    let lift = up * to_center.dot(up);
                    mid + lift + (to_center - lift) * 0.5
                })
                .collect(),
        )
    };
    Mode::Coons {
        center,
        mids,
        controls,
    }
}
