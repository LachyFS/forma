//! Superellipse bevel profiles (Blender's profile shape).
//!
//! A profile runs from a start point `S` to an end point `E` across the
//! parallelogram whose corner is the profile middle `M` (a point on the
//! original edge). With `C = S + E - M` the opposite corner, a profile point
//! is `C + x (S - C) + y (E - C)` where `(x, y)` lies on the superellipse
//! `x^r + y^r = 1` of the unit square, from `(1, 0)` to `(0, 1)`. Blender's
//! profile value `p` maps to the exponent `r = -2 ln 2 / ln p`: `p = 0.5`
//! gives a circle (`r = 2`), `p = 0.25` a straight chamfer (`r = 1`), values
//! towards 1 approach the original square corner and values towards 0 the
//! inverted (cove) corner.
use glam::DVec3;

/// Samples per half curve used to distribute points evenly by arc length.
const TABLE_SAMPLES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    /// `r = 1`: the straight chord.
    Line,
    /// `r = 2`: a quarter circle (an ellipse arc on skewed corners).
    Circle,
    /// `r = infinity`: the two sides through the profile middle.
    Square,
    /// `r = 0`: the two sides through the opposite corner.
    SquareIn,
    /// Any other exponent.
    Super(f64),
}

/// Even arc-length spacing of the canonical superellipse for one profile
/// value, shared by every profile of a bevel.
#[derive(Clone, Debug)]
pub(super) struct Spacing {
    shape: Shape,
    /// Half curve from `(1, 0)` to the diagonal: `(parameter, arc length)`.
    table: Vec<(f64, f64)>,
}

impl Spacing {
    /// Spacing for Blender's profile value `profile` in `[0, 1]`.
    pub fn new(profile: f32) -> Self {
        let p = f64::from(profile).clamp(0.0, 1.0);
        let shape = if (p - 0.5).abs() < 1.0e-6 {
            Shape::Circle
        } else if (p - 0.25).abs() < 1.0e-6 {
            Shape::Line
        } else if p >= 0.999 {
            Shape::Square
        } else if p <= 0.001 {
            Shape::SquareIn
        } else {
            Shape::Super(-2.0 * std::f64::consts::LN_2 / p.ln())
        };
        let mut spacing = Self {
            shape,
            table: Vec::new(),
        };
        if let Shape::Super(r) = shape {
            spacing.table = half_curve_table(r);
        }
        spacing
    }

    /// The superellipse exponent (`f64::INFINITY` for the square profile).
    pub fn exponent(&self) -> f64 {
        match self.shape {
            Shape::Line => 1.0,
            Shape::Circle => 2.0,
            Shape::Square => f64::INFINITY,
            Shape::SquareIn => 0.0,
            Shape::Super(r) => r,
        }
    }

    /// Whether the profile is made of straight pieces (line or squares).
    pub fn is_piecewise_linear(&self) -> bool {
        matches!(self.shape, Shape::Line | Shape::Square | Shape::SquareIn)
    }

    /// The canonical point `(x, y)` at arc-length fraction `tau` in `[0, 1]`
    /// from `(1, 0)` to `(0, 1)`.
    pub fn point(&self, tau: f64) -> (f64, f64) {
        let tau = tau.clamp(0.0, 1.0);
        match self.shape {
            Shape::Line => (1.0 - tau, tau),
            Shape::Circle => {
                let angle = tau * std::f64::consts::FRAC_PI_2;
                (angle.cos(), angle.sin())
            }
            Shape::Square => {
                if tau <= 0.5 {
                    (1.0, 2.0 * tau)
                } else {
                    (2.0 - 2.0 * tau, 1.0)
                }
            }
            Shape::SquareIn => {
                if tau <= 0.5 {
                    (1.0 - 2.0 * tau, 0.0)
                } else {
                    (0.0, 2.0 * tau - 1.0)
                }
            }
            Shape::Super(r) => {
                if tau <= 0.5 {
                    self.half_point(r, tau * 2.0)
                } else {
                    let (x, y) = self.half_point(r, (1.0 - tau) * 2.0);
                    (y, x)
                }
            }
        }
    }

    /// Point at fraction `f` of the half curve's arc length.
    fn half_point(&self, r: f64, f: f64) -> (f64, f64) {
        let total = self.table.last().map_or(0.0, |&(_, s)| s);
        let target = f.clamp(0.0, 1.0) * total;
        let index = self
            .table
            .partition_point(|&(_, s)| s < target)
            .clamp(1, self.table.len().saturating_sub(1).max(1));
        let (u0, s0) = self.table[index - 1];
        let (u1, s1) = self.table[index.min(self.table.len() - 1)];
        let t = if s1 > s0 {
            (target - s0) / (s1 - s0)
        } else {
            0.0
        };
        superellipse_half(r, u0 + (u1 - u0) * t.clamp(0.0, 1.0))
    }
}

/// The point of the half curve (from `(1, 0)` to the diagonal) at parameter
/// `u` in `[0, 1]`. Convex curves are graphs over `y`, concave ones over `x`,
/// so the parameter never meets a vertical tangent.
fn superellipse_half(r: f64, u: f64) -> (f64, f64) {
    let diagonal = 0.5f64.powf(1.0 / r);
    if r >= 1.0 {
        let y = u * diagonal;
        let x = (1.0 - y.powf(r)).max(0.0).powf(1.0 / r);
        (x, y)
    } else {
        let x = 1.0 - u * (1.0 - diagonal);
        let y = (1.0 - x.powf(r)).max(0.0).powf(1.0 / r);
        (x, y)
    }
}

fn half_curve_table(r: f64) -> Vec<(f64, f64)> {
    let mut table = Vec::with_capacity(TABLE_SAMPLES + 1);
    let mut length = 0.0;
    let mut previous = superellipse_half(r, 0.0);
    table.push((0.0, 0.0));
    for i in 1..=TABLE_SAMPLES {
        let u = i as f64 / TABLE_SAMPLES as f64;
        let point = superellipse_half(r, u);
        length += ((point.0 - previous.0).powi(2) + (point.1 - previous.1).powi(2)).sqrt();
        table.push((u, length));
        previous = point;
    }
    table
}

/// One bevel profile between two boundary points.
#[derive(Clone, Copy, Debug)]
pub(super) struct Profile {
    pub start: DVec3,
    pub end: DVec3,
    /// The parallelogram corner opposite the profile middle (`S + E - M`),
    /// the centre of a circular profile.
    pub center: DVec3,
    /// The middle lies on the chord (or the profile is degenerate): every
    /// shape reduces to the straight chord.
    pub linear: bool,
}

impl Profile {
    /// The profile from `start` to `end` around the corner `middle`.
    pub fn new(start: DVec3, end: DVec3, middle: DVec3) -> Self {
        let a = start - middle;
        let b = end - middle;
        let scale = a.length().max(b.length());
        let linear = scale <= 1.0e-12
            || a.length() <= scale * 1.0e-9
            || b.length() <= scale * 1.0e-9
            || a.cross(b).length() <= 1.0e-6 * a.length() * b.length();
        Self {
            start,
            end,
            center: start + end - middle,
            linear,
        }
    }

    /// The profile point at arc-length fraction `tau` from `start`.
    pub fn eval(&self, spacing: &Spacing, tau: f64) -> DVec3 {
        if self.linear {
            return self.start.lerp(self.end, tau.clamp(0.0, 1.0));
        }
        let (x, y) = spacing.point(tau);
        self.center + (self.start - self.center) * x + (self.end - self.center) * y
    }
}

/// How far the centre of a corner patch rises above the centroid of its
/// corners, as a multiple of the mean bulge of its sides at their middles.
/// Exact for a cube-like corner, whose patch is a superellipsoid octant.
pub(super) fn center_rise(spacing: &Spacing) -> f64 {
    let r = spacing.exponent();
    if r.is_infinite() {
        return 2.0;
    }
    if r <= 1.0e-6 {
        return 1.0;
    }
    if (r - 1.0).abs() < 1.0e-3 {
        // Limit of the expression below at r = 1.
        return 3.0f64.ln() / 3.0 / (std::f64::consts::LN_2 / 3.0);
    }
    let corner = 3.0f64.powf(-1.0 / r) - 1.0 / 3.0;
    let side = (2.0 / 3.0) * (2.0f64.powf(-1.0 / r) - 0.5);
    corner / side
}
