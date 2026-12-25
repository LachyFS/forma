//! Exact shapes behind truck's surfaces and curves.
//!
//! truck stores a drilled hole as a rational spline, a turned one as a
//! revolved line and a chamfer as either. Blends, shells, holes, face groups
//! and tessellation need to know that all of them are a cylinder with one
//! axis and one radius. [`recognize`] recovers that from any surface, and
//! [`Shape::surface`] goes the other way.
//!
//! Conventions, which every user of this module relies on:
//!
//! * lengths are millimetres and direction vectors have unit length;
//! * a [`Shape`] is oriented. Its normal is the one of the surface it was
//!   recognized from, so for a face it points out of the material when the
//!   surface is taken with the face's orientation (see
//!   [`crate::brep::face_shapes`]);
//! * `sign` is `1.0` when that normal points away from the axis or centre
//!   (a pin) and `-1.0` when it points towards it (a hole);
//! * `size` is the diagonal of the body. Tolerances are fractions of it.
use crate::geom::{dvec, dvec_v, point, vector};
use glam::{DMat3, DVec3};
use std::f64::consts::{FRAC_1_SQRT_2, PI};
use truck_modeling::{
    BoundedCurve, Curve, Line, ParametricCurve, ParametricSurface3D, Plane, Point3, Processor,
    RevolutedCurve, Surface, Transformed, Vector3, builder,
};

/// Largest distance, as a fraction of the size, between a surface and the
/// shape it is recognized as.
const FIT: f64 = 1.0e-7;
/// Largest difference between unit vectors that count as equal.
const ANGLE: f64 = 1.0e-6;

/// An analytic surface, oriented by its normal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Shape {
    /// All points with `n·p = d`.
    Plane {
        n: DVec3,
        d: f64,
    },
    /// `o` is a point on the axis `a`.
    Cylinder {
        o: DVec3,
        a: DVec3,
        r: f64,
        sign: f64,
    },
    /// One half of a cone: `a` points from the apex into it, and `half_angle`
    /// lies between the axis and the surface.
    Cone {
        apex: DVec3,
        a: DVec3,
        half_angle: f64,
        sign: f64,
    },
    Sphere {
        c: DVec3,
        r: f64,
        sign: f64,
    },
    /// `o` is the centre and `sign` refers to the tube.
    Torus {
        o: DVec3,
        a: DVec3,
        major: f64,
        minor: f64,
        sign: f64,
    },
    /// Anything else: elliptic extrusions, lofts, imported splines.
    Free,
}

/// The analytic shape of `surface`, or [`Shape::Free`]. Works from exact
/// points and normals, so the surface's representation does not matter.
pub(crate) fn recognize<S>(surface: &S, size: f64) -> Shape
where
    S: ParametricSurface3D<Point = Point3, Vector = Vector3>,
{
    let Some(grid) = Grid::new(surface) else {
        return Shape::Free;
    };
    let eps = size * FIT;
    let fits: [fn(&Grid) -> Option<Shape>; 5] = [
        Grid::plane,
        Grid::sphere,
        Grid::round,
        |grid| grid.torus(true),
        |grid| grid.torus(false),
    ];
    fits.iter()
        .filter_map(|fit| fit(&grid))
        .find(|shape| grid.lies_on(shape, eps))
        .unwrap_or(Shape::Free)
}

/// Rows and columns of samples taken from a surface.
const ROWS: usize = 5;

/// Points and unit normals of a surface, row by row.
struct Grid {
    samples: Vec<(DVec3, DVec3)>,
}

impl Grid {
    fn new<S>(surface: &S) -> Option<Self>
    where
        S: ParametricSurface3D<Point = Point3, Vector = Vector3>,
    {
        let (u, v) = surface.parameter_range();
        // Off the ends, where cones and spheres have no normal, and uneven,
        // so that a full turn is not sampled at opposite points only.
        let at = |range: (std::ops::Bound<f64>, std::ops::Bound<f64>), k: usize| {
            let (low, high) = finite_range(range);
            low + (high - low) * [0.031, 0.27, 0.46, 0.71, 0.93][k]
        };
        let mut samples = Vec::with_capacity(ROWS * ROWS);
        for i in 0..ROWS {
            for j in 0..ROWS {
                let (u, v) = (at(u, i), at(v, j));
                let p = dvec(surface.subs(u, v));
                let n = dvec_v(surface.normal(u, v)).try_normalize()?;
                if !p.is_finite() {
                    return None;
                }
                samples.push((p, n));
            }
        }
        Some(Self { samples })
    }

    fn at(&self, i: usize, j: usize) -> DVec3 {
        self.samples[i * ROWS + j].0
    }

    fn lies_on(&self, shape: &Shape, eps: f64) -> bool {
        self.samples.iter().all(|&(p, n)| {
            shape
                .distance(p)
                .is_some_and(|(d, m)| d.abs() <= eps && m.distance(n) <= 10.0 * ANGLE)
        })
    }

    fn plane(&self) -> Option<Shape> {
        let (p, n) = self.samples[0];
        Some(Shape::Plane { n, d: n.dot(p) })
    }

    /// The sample whose normal differs most from the first one's.
    fn opposed(&self) -> (DVec3, DVec3) {
        let first = self.samples[0].1;
        let mut best = self.samples[0];
        for &sample in &self.samples {
            if sample.1.distance_squared(first) > best.1.distance_squared(first) {
                best = sample;
            }
        }
        best
    }

    /// Every normal line of a sphere passes through its centre.
    fn sphere(&self) -> Option<Shape> {
        let ((p, n), (q, m)) = (self.samples[0], self.opposed());
        let spread = (n - m).length_squared();
        if spread <= ANGLE * ANGLE {
            return None;
        }
        let r = (p - q).dot(n - m) / spread;
        Some(Shape::Sphere {
            c: p - n * r,
            r: r.abs(),
            sign: r.signum(),
        })
    }

    /// A cylinder or cone: the normals make one angle with the axis, so their
    /// differences are perpendicular to it.
    fn round(&self) -> Option<Shape> {
        let (p, n) = self.samples[0];
        let first = self.opposed().1 - n;
        let across = self
            .samples
            .iter()
            .map(|(_, m)| first.cross(*m - n))
            .max_by(|x, y| x.length_squared().total_cmp(&y.length_squared()))?;
        let a = across.try_normalize()?;
        let flat = |v: DVec3| v - a * v.dot(a);
        // Normals projected along the axis meet on it.
        let from = flat(n).try_normalize()?;
        let (q, m) = self
            .samples
            .iter()
            .filter_map(|(q, m)| Some((*q, flat(*m).try_normalize()?)))
            .max_by(|x, y| {
                from.cross(x.1)
                    .length_squared()
                    .total_cmp(&from.cross(y.1).length_squared())
            })?;
        let crossing = from.cross(m).dot(a);
        if crossing.abs() <= ANGLE {
            return None;
        }
        let o = p + from * (flat(q - p).cross(m).dot(a) / crossing);
        let r = flat(p - o).length();
        let sign = flat(p - o).dot(n).signum();
        let slope = n.dot(a);
        if slope.abs() <= ANGLE {
            return Some(Shape::Cylinder { o, a, r, sign });
        }
        // The outward normal of a cone leans back towards its apex.
        let a = if slope * sign > 0.0 { -a } else { a };
        let half_angle = slope.abs().min(1.0).asin();
        Some(Shape::Cone {
            apex: o + a * ((p - o).dot(a) - r / half_angle.tan()),
            a,
            half_angle,
            sign,
        })
    }

    /// The two families of parameter lines of a torus are circles around its
    /// axis and circles around its tube. Rows run around the axis, or not.
    fn torus(&self, rows_around: bool) -> Option<Shape> {
        let row = circle_through(self.at(2, 0), self.at(2, 2), self.at(2, 4))?;
        let column = circle_through(self.at(0, 2), self.at(2, 2), self.at(4, 2))?;
        let (around, tube) = if rows_around {
            (row, column)
        } else {
            (column, row)
        };
        let a = around.axis;
        let o = around.center + a * (tube.center - around.center).dot(a);
        let (p, n) = self.samples[2 * ROWS + 2];
        let ring = o + (p - o).reject_from(a).try_normalize()? * tube.center.distance(o);
        Some(Shape::Torus {
            o,
            a,
            major: tube.center.distance(o),
            minor: tube.radius,
            sign: (p - ring).dot(n).signum(),
        })
    }
}

fn finite_range((low, high): (std::ops::Bound<f64>, std::ops::Bound<f64>)) -> (f64, f64) {
    use std::ops::Bound::{Excluded, Included, Unbounded};
    let value = |bound| match bound {
        Included(x) | Excluded(x) => Some(x),
        Unbounded => None,
    };
    // Unbounded directions of imported planes and cylinders are regular.
    match (value(low), value(high)) {
        (Some(low), Some(high)) => (low, high),
        (Some(low), None) => (low, low + 1.0),
        (None, Some(high)) => (high - 1.0, high),
        (None, None) => (-1.0, 1.0),
    }
}

impl Shape {
    /// The same surface facing the other way.
    pub fn flipped(self) -> Self {
        match self {
            Self::Plane { n, d } => Self::Plane { n: -n, d: -d },
            Self::Cylinder { o, a, r, sign } => Self::Cylinder {
                o,
                a,
                r,
                sign: -sign,
            },
            Self::Cone {
                apex,
                a,
                half_angle,
                sign,
            } => Self::Cone {
                apex,
                a,
                half_angle,
                sign: -sign,
            },
            Self::Sphere { c, r, sign } => Self::Sphere { c, r, sign: -sign },
            Self::Torus {
                o,
                a,
                major,
                minor,
                sign,
            } => Self::Torus {
                o,
                a,
                major,
                minor,
                sign: -sign,
            },
            Self::Free => Self::Free,
        }
    }

    /// Distance of `p` from the surface, positive on the side its normal
    /// points to, and that normal. `None` for free surfaces. On an axis or at
    /// a centre, where every direction is equally near, some normal is
    /// chosen. Behind its apex a cone continues as if it were a plane, which
    /// keeps the distance smooth for [`settle`].
    pub fn distance(&self, p: DVec3) -> Option<(f64, DVec3)> {
        let away = |v: DVec3, axis: DVec3| {
            v.try_normalize()
                .unwrap_or_else(|| axis.any_orthonormal_vector())
        };
        Some(match *self {
            Self::Plane { n, d } => (n.dot(p) - d, n),
            Self::Cylinder { o, a, r, sign } => {
                let q = p - o;
                let q = q - a * q.dot(a);
                ((q.length() - r) * sign, away(q, a) * sign)
            }
            Self::Cone {
                apex,
                a,
                half_angle,
                sign,
            } => {
                let q = p - apex;
                let along = q.dot(a);
                let q = q - a * along;
                let (sin, cos) = half_angle.sin_cos();
                (
                    (q.length() * cos - along * sin) * sign,
                    (away(q, a) * cos - a * sin) * sign,
                )
            }
            Self::Sphere { c, r, sign } => {
                let q = p - c;
                ((q.length() - r) * sign, away(q, DVec3::Y) * sign)
            }
            Self::Torus {
                o,
                a,
                major,
                minor,
                sign,
            } => {
                let q = p - o;
                let q = p - (o + away(q - a * q.dot(a), a) * major);
                ((q.length() - minor) * sign, away(q, a) * sign)
            }
            Self::Free => return None,
        })
    }

    /// Whether both are one surface with one normal, so that faces on them
    /// are parts of one face. Never true for free surfaces.
    pub fn same(&self, other: &Self, size: f64) -> bool {
        let near = |x: f64, y: f64| (x - y).abs() <= size * 10.0 * FIT;
        let close = |x: DVec3, y: DVec3| x.distance(y) <= size * 10.0 * FIT;
        let parallel = |x: DVec3, y: DVec3| x.cross(y).length() <= ANGLE;
        match (*self, *other) {
            (Self::Plane { n, d }, Self::Plane { n: m, d: e }) => {
                n.distance(m) <= ANGLE && near(d, e)
            }
            (
                Self::Cylinder { o, a, r, sign },
                Self::Cylinder {
                    o: p,
                    a: b,
                    r: q,
                    sign: s,
                },
            ) => {
                sign == s
                    && near(r, q)
                    && parallel(a, b)
                    && close((p - o).reject_from(a), DVec3::ZERO)
            }
            (
                Self::Cone {
                    apex,
                    a,
                    half_angle,
                    sign,
                },
                Self::Cone {
                    apex: p,
                    a: b,
                    half_angle: h,
                    sign: s,
                },
            ) => {
                // The apex of a slender cone is far away and known less well.
                let slack = 1.0 / half_angle.sin().max(ANGLE);
                sign == s
                    && a.distance(b) <= ANGLE
                    && (half_angle - h).abs() <= ANGLE
                    && apex.distance(p) <= size * 10.0 * FIT * slack
            }
            (
                Self::Sphere { c, r, sign },
                Self::Sphere {
                    c: d,
                    r: q,
                    sign: s,
                },
            ) => sign == s && near(r, q) && close(c, d),
            (
                Self::Torus {
                    o,
                    a,
                    major,
                    minor,
                    sign,
                },
                Self::Torus {
                    o: p,
                    a: b,
                    major: m,
                    minor: n,
                    sign: s,
                },
            ) => sign == s && parallel(a, b) && close(o, p) && near(major, m) && near(minor, n),
            _ => false,
        }
    }

    /// The surface `t` below this one: every point moved by `-t` along the
    /// normal, with the normal kept. This is the inside of a wall of
    /// thickness `t`. `None` when nothing is left of it, and for free
    /// surfaces.
    pub fn offset(&self, t: f64) -> Option<Self> {
        let shrink = |r: f64, sign: f64| Some(r - t * sign).filter(|r| *r > 0.0);
        Some(match *self {
            Self::Plane { n, d } => Self::Plane { n, d: d - t },
            Self::Cylinder { o, a, r, sign } => Self::Cylinder {
                o,
                a,
                r: shrink(r, sign)?,
                sign,
            },
            Self::Cone {
                apex,
                a,
                half_angle,
                sign,
            } => Self::Cone {
                apex: apex + a * (t * sign / half_angle.sin()),
                a,
                half_angle,
                sign,
            },
            Self::Sphere { c, r, sign } => Self::Sphere {
                c,
                r: shrink(r, sign)?,
                sign,
            },
            Self::Torus {
                o,
                a,
                major,
                minor,
                sign,
            } => Self::Torus {
                o,
                a,
                major,
                minor: shrink(minor, sign)?,
                sign,
            },
            Self::Free => return None,
        })
    }

    /// A truck surface of this shape for a patch around `probe`, a point on
    /// it, reaching at least `reach` along straight lines. The surface's seam
    /// is on the far side of the axis and a tube is open there too, so the
    /// patch must stay within 170° of the probe around both. A sphere's poles
    /// are a right angle away: its patch must stay within 85°.
    pub fn surface(&self, probe: DVec3, reach: f64) -> Option<Surface> {
        let (_, normal) = self.distance(probe)?;
        Some(match *self {
            Self::Plane { n, .. } => {
                let x = n.any_orthonormal_vector();
                let y = n.cross(x);
                let corner = probe - (x + y) * reach;
                Surface::Plane(Plane::new(
                    point(corner),
                    point(corner + x * reach * 2.0),
                    point(corner + y * reach * 2.0),
                ))
            }
            Self::Cylinder { o, a, .. } => revolved(
                line_curve(probe - a * reach, probe + a * reach),
                o + a * (probe - o).dot(a),
                a,
                probe,
                normal,
            ),
            Self::Cone { apex, a, .. } => {
                let along = probe - apex;
                let length = along.length();
                let along = along.try_normalize()?;
                revolved(
                    line_curve(
                        apex + along * (length - reach).max(0.0),
                        apex + along * (length + reach),
                    ),
                    apex,
                    a,
                    probe,
                    normal,
                )
            }
            Self::Sphere { c, r, .. } => {
                let toward = (probe - c).try_normalize()?;
                sphere_surface(
                    c,
                    r,
                    toward,
                    toward.any_orthonormal_vector(),
                    normal.dot(toward) > 0.0,
                )
            }
            Self::Torus {
                o, a, major, minor, ..
            } => {
                let q = probe - o;
                let ring = o + (q - a * q.dot(a)).try_normalize()? * major;
                let x = (probe - ring).try_normalize()?;
                let y = a.cross(ring - o).normalize().cross(x);
                let at = |angle: f64| ring + (x * angle.cos() + y * angle.sin()) * minor;
                let half = 170.0_f64.to_radians();
                revolved(arc_curve(at(-half), at(half), probe), o, a, probe, normal)
            }
            Self::Free => return None,
        })
    }

    /// [`Shape::offset`] as a truck surface; `probe` lies on the new patch.
    pub fn offset_surface(&self, t: f64, probe: DVec3, reach: f64) -> Option<Surface> {
        self.offset(t)?.surface(probe, reach)
    }

    /// Radius of curvature and `sign` of a cylinder, a sphere or the tube of
    /// a torus: what a wall or a blend inside must stay below.
    pub fn radius(&self) -> Option<(f64, f64)> {
        match *self {
            Self::Cylinder { r, sign, .. } | Self::Sphere { r, sign, .. } => Some((r, sign)),
            Self::Torus { minor, sign, .. } => Some((minor, sign)),
            _ => None,
        }
    }
}

/// The point nearest `p` that lies `t` below every given shape (see
/// [`Shape::offset`]). Shapes that only touch, or fewer than three of them,
/// need no special case: each step is the shortest that corrects all
/// distances. `None` when the shapes have no common point near `p`.
pub(crate) fn settle(mut p: DVec3, on: &[(Shape, f64)]) -> Option<DVec3> {
    let span = on
        .iter()
        .filter_map(|(shape, _)| shape.distance(p))
        .map(|(d, _)| d.abs())
        .fold(p.abs().max_element().max(1.0), f64::max);
    let worst = |p: DVec3| {
        on.iter().try_fold(0.0_f64, |worst, (shape, t)| {
            Some(worst.max((shape.distance(p)?.0 + t).abs()))
        })
    };
    for _ in 0..60 {
        let (mut normals, mut pull) = (DMat3::ZERO, DVec3::ZERO);
        for (shape, t) in on {
            let (d, n) = shape.distance(p)?;
            normals += DMat3::from_cols(n * n.x, n * n.y, n * n.z);
            pull += n * (d + t);
        }
        if worst(p)? <= span * 1.0e-13 {
            return Some(p);
        }
        p -= (normals + DMat3::IDENTITY * 1.0e-9).inverse() * pull;
        if !p.is_finite() {
            return None;
        }
    }
    // Shapes that touch converge slowly but close enough for truck.
    (worst(p)? <= span * 1.0e-9).then_some(p)
}

/// A circle in space. Points run counter-clockwise around `axis`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Circle {
    pub center: DVec3,
    pub axis: DVec3,
    pub radius: f64,
}

/// The circle through three points in order, or `None` when they are on one
/// line.
pub(crate) fn circle_through(a: DVec3, b: DVec3, c: DVec3) -> Option<Circle> {
    // Relative to the middle point, which keeps short arcs accurate.
    let (u, v) = (a - b, c - b);
    let across = v.cross(u);
    let scale = u.length_squared().max(v.length_squared());
    if across.length() <= scale * 1.0e-12 {
        return None;
    }
    let offset = (across.cross(v) * u.length_squared() + u.cross(across) * v.length_squared())
        / (2.0 * across.length_squared());
    Some(Circle {
        center: b + offset,
        axis: across.normalize(),
        radius: offset.length(),
    })
}

/// What a curve is, whatever truck stores it as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CurveShape {
    Line,
    /// Part of a circle, in the direction of the curve.
    Arc(Circle),
    Free,
}

/// The shape of a curve within `tolerance`, an absolute distance.
pub(crate) fn recognize_curve(curve: &Curve, tolerance: f64) -> CurveShape {
    if matches!(curve, Curve::Line(_)) {
        return CurveShape::Line;
    }
    let (t0, t1) = curve.range_tuple();
    recognize_samples(
        &std::array::from_fn(|k| dvec(curve.subs(t0 + (t1 - t0) * k as f64 / 16.0))),
        tolerance,
    )
}

/// [`recognize_curve`] for points taken along a curve from end to end.
pub(crate) fn recognize_samples(samples: &[DVec3; 17], tolerance: f64) -> CurveShape {
    let (start, middle, end) = (samples[0], samples[8], samples[16]);
    if !samples.iter().all(|p| p.is_finite()) {
        return CurveShape::Free;
    }
    if let Some(along) = (end - start).try_normalize()
        && samples
            .iter()
            .all(|p| (*p - start).reject_from(along).length() <= tolerance)
    {
        return CurveShape::Line;
    }
    // Between the ends of a nearly closed arc the circle would be uncertain.
    let circle = if start.distance(end) > start.distance(middle) * 0.1 {
        circle_through(start, middle, end)
    } else {
        circle_through(start, samples[5], samples[11])
    };
    let Some(circle) = circle else {
        return CurveShape::Free;
    };
    let on_circle = samples.iter().all(|p| {
        let q = *p - circle.center;
        (q.length() - circle.radius).abs() <= tolerance && q.dot(circle.axis).abs() <= tolerance
    });
    if on_circle {
        CurveShape::Arc(circle)
    } else {
        CurveShape::Free
    }
}

pub(crate) fn line_curve(a: DVec3, b: DVec3) -> Curve {
    Curve::Line(Line(point(a), point(b)))
}

/// The arc from `a` through `transit` to `b`. The points must not be on one
/// line.
pub(crate) fn arc_curve(a: DVec3, b: DVec3, transit: DVec3) -> Curve {
    builder::circle_arc(
        &builder::vertex(point(a)),
        &builder::vertex(point(b)),
        point(transit),
    )
    .curve()
}

/// A curve of straight pieces through at least two points.
pub(crate) fn polyline_curve(points: &[DVec3]) -> Curve {
    let last = points.len().saturating_sub(1) as f64;
    let mut knots = vec![0.0];
    knots.extend((0..points.len()).map(|k| k as f64));
    knots.push(last);
    Curve::BSplineCurve(truck_modeling::BSplineCurve::new(
        truck_modeling::KnotVec::from(knots),
        points.iter().map(|p| point(*p)).collect(),
    ))
}

/// Where on a revolved surface the middle of a patch belongs, as a turn from
/// its curve: opposite the seam, so that no patch runs across that. truck
/// measures turns with an arc cosine, which loses half of its digits at
/// exactly half a turn, and middles are where symmetric parts have vertices.
pub(crate) const PATCH_TURN: f64 = PI + 0.1;

/// `curve` turned around an axis into a surface whose normal at `probe`
/// agrees with `normal`. The curve must pass through the probe; the seam then
/// lies on the opposite side of the axis.
pub(crate) fn revolved(
    curve: Curve,
    origin: DVec3,
    axis: DVec3,
    probe: DVec3,
    normal: DVec3,
) -> Surface {
    // truck's normal is the curve's tangent crossed with the travel around
    // the axis. The nearest of a few points gives the right side.
    let (t0, t1) = curve.range_tuple();
    let nearest = (0..=64)
        .map(|k| t0 + (t1 - t0) * k as f64 / 64.0)
        .min_by(|x, y| {
            let far = |t: &f64| dvec(curve.subs(*t)).distance_squared(probe);
            far(x).total_cmp(&far(y))
        })
        .unwrap_or(t0);
    let tangent = dvec_v(curve.der(nearest));
    let axis = if tangent.cross(axis.cross(probe - origin)).dot(normal) < 0.0 {
        -axis
    } else {
        axis
    };
    Surface::RevolutedCurve(Processor::new(RevolutedCurve::by_revolution(
        curve.transformed(turned(origin, axis, -PATCH_TURN)),
        point(origin),
        vector(axis),
    )))
}

/// Whether a placement keeps circles circular: turns, moves, mirrors and one
/// scale for all directions do.
pub(crate) fn evenly_scaled(place: &truck_modeling::Matrix4) -> bool {
    let axes = [place.x, place.y, place.z].map(|c| dvec_v(c.truncate()));
    let scale = axes[0].length();
    // truck's STEP writer compares scales with an absolute tolerance.
    let slack = (scale * 1.0e-7).min(5.0e-7);
    let [x, y, z] = axes;
    axes.iter()
        .all(|axis| (axis.length() - scale).abs() <= slack)
        && [x.dot(y), y.dot(z), z.dot(x)]
            .iter()
            .all(|dot| dot.abs() <= slack * scale)
}

/// A turned surface as a rational spline with the same normal. It keeps its
/// shape exactly under any placement, also one that makes circles elliptic.
/// `None` if the turned curve is no spline itself.
pub(crate) fn turned_spline(
    surface: &Processor<RevolutedCurve<Curve>, truck_modeling::Matrix4>,
) -> Option<Surface> {
    use truck_modeling::{BSplineSurface, Invertible, KnotVec, NurbsSurface, Transform, Vector4};
    let turned = surface.entity();
    if matches!(turned.entity_curve(), Curve::IntersectionCurve(_)) {
        return None;
    }
    let curve = turned.entity_curve().clone().lift_up();
    let origin = dvec(turned.origin());
    let axis = dvec_v(turned.axis()).try_normalize()?;
    let place = surface.transform();
    // Four quarter circles, each with a corner between its ends whose weight
    // is the cosine of half of its turn.
    let around = |p: &Vector4, k: usize| {
        let weight = p.w;
        let q = DVec3::new(p.x, p.y, p.z) - origin * weight;
        let along = axis * q.dot(axis);
        let aside = glam::DQuat::from_axis_angle(axis, PI * 0.25 * k as f64) * (q - along);
        let share = if k % 2 == 1 { FRAC_1_SQRT_2 } else { 1.0 };
        let (q, weight) = ((origin * weight + along) * share + aside, weight * share);
        if weight.abs() <= f64::MIN_POSITIVE {
            return None;
        }
        let q = place.transform_point(point(q / weight));
        Some(Vector4::new(
            q.x * weight,
            q.y * weight,
            q.z * weight,
            weight,
        ))
    };
    let points = curve
        .control_points()
        .iter()
        .map(|p| (0..=8).map(|k| around(p, k)).collect())
        .collect::<Option<Vec<Vec<Vector4>>>>()?;
    let quarters = [0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 4];
    let knots = KnotVec::from(quarters.map(|k| f64::from(k) * 0.25).to_vec());
    let spline = BSplineSurface::try_new((curve.knot_vec().clone(), knots), points).ok()?;
    let mut surface_out = Surface::NurbsSurface(NurbsSurface::new(spline));
    if !surface.orientation() {
        surface_out.invert();
    }
    Some(surface_out)
}

/// A turn around an axis.
fn turned(origin: DVec3, axis: DVec3, angle: f64) -> truck_modeling::Matrix4 {
    crate::geom::matrix_d(
        glam::DMat4::from_translation(origin)
            * glam::DMat4::from_axis_angle(axis, angle)
            * glam::DMat4::from_translation(-origin),
    )
}

/// The same revolved surface with its seam opposite `middle`, a point of the
/// patch that uses it. `None` if the middle is on the axis.
pub(crate) fn move_seam(
    surface: &Processor<RevolutedCurve<Curve>, truck_modeling::Matrix4>,
    middle: DVec3,
) -> Option<Surface> {
    use truck_modeling::{SquareMatrix, Transform};
    let revolved = surface.entity();
    let (origin, axis) = (dvec(revolved.origin()), dvec_v(revolved.axis()));
    let aside = |p: DVec3| (p - origin).reject_from(axis);
    let to = aside(dvec(
        surface.transform().invert()?.transform_point(point(middle)),
    ))
    .try_normalize()?;
    // The end of the curve may lie on the axis.
    let curve = revolved.entity_curve();
    let (t0, t1) = curve.range_tuple();
    let from = [0.5, 0.0, 1.0]
        .map(|k| aside(dvec(curve.subs(t0 + (t1 - t0) * k))))
        .into_iter()
        .max_by(|x, y| x.length().total_cmp(&y.length()))?
        .try_normalize()?;
    let turn = from.cross(to).dot(axis).atan2(from.dot(to));
    let curve = curve.transformed(turned(origin, axis, turn - PATCH_TURN));
    Some(Surface::RevolutedCurve(surface.clone().map(|_| {
        RevolutedCurve::by_revolution(curve, point(origin), vector(axis))
    })))
}

/// A sphere around `c` for a patch around the direction `toward`. Its poles
/// lie across `side`, so an arc from `toward` in that direction follows a
/// parameter line.
pub(crate) fn sphere_surface(
    c: DVec3,
    r: f64,
    toward: DVec3,
    side: DVec3,
    outward: bool,
) -> Surface {
    let x = toward.normalize();
    let axis = x
        .cross(side)
        .try_normalize()
        .unwrap_or_else(|| x.any_orthonormal_vector());
    let at = |angle: f64| c + (x * angle.cos() + axis * angle.sin()) * r;
    // Short of the poles, where the surface has no normal.
    let half = 88.0_f64.to_radians();
    revolved(
        arc_curve(at(-half), at(half), at(0.0)),
        c,
        axis,
        at(0.0),
        if outward { x } else { -x },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::{Body, extrude_profiles, primitive, revolve_profiles, sketch_profiles};
    use crate::boolean::transform_body;
    use crate::brep;
    use glam::{DMat4, Vec2, Vec3};
    use supersolid_core::{PrimitiveShape, Sketch, SketchCurve, SketchPlane};

    fn shapes(body: &Body) -> Vec<Shape> {
        brep::open(body, 1.0e-3)
            .unwrap()
            .iter()
            .flat_map(|shell| brep::face_shapes(shell, body.size()))
            .collect()
    }

    /// Placements every shape must survive: turned, moved and mirrored.
    fn placements() -> [DMat4; 4] {
        let turned = DMat4::from_rotation_translation(
            glam::DQuat::from_euler(glam::EulerRot::XYZ, 0.7, -0.4, 2.1),
            DVec3::new(130.0, -45.0, 12.0),
        );
        let mirror = DMat4::from_scale(DVec3::new(-1.0, 1.0, 1.0));
        [DMat4::IDENTITY, turned, mirror, turned * mirror]
    }

    fn moved(shape: Shape, m: DMat4) -> Shape {
        let at = |p| m.transform_point3(p);
        let turn = |v| m.transform_vector3(v);
        match shape {
            Shape::Plane { n, d } => {
                let (p, n) = (at(n * d), turn(n));
                Shape::Plane { n, d: n.dot(p) }
            }
            Shape::Cylinder { o, a, r, sign } => Shape::Cylinder {
                o: at(o),
                a: turn(a),
                r,
                sign,
            },
            Shape::Cone {
                apex,
                a,
                half_angle,
                sign,
            } => Shape::Cone {
                apex: at(apex),
                a: turn(a),
                half_angle,
                sign,
            },
            Shape::Sphere { c, r, sign } => Shape::Sphere { c: at(c), r, sign },
            Shape::Torus {
                o,
                a,
                major,
                minor,
                sign,
            } => Shape::Torus {
                o: at(o),
                a: turn(a),
                major,
                minor,
                sign,
            },
            Shape::Free => Shape::Free,
        }
    }

    /// Every face of `body`, wherever it is placed, is one of `expected`, and
    /// every one of those is found.
    fn assert_shapes(name: &str, body: &Body, expected: &[Shape]) {
        for m in placements() {
            let body = transform_body(body, m).unwrap();
            let (size, found) = (body.size(), shapes(&body));
            let expected: Vec<Shape> = expected.iter().map(|s| moved(*s, m)).collect();
            // `same` allows ten times what recognition promises.
            for shape in &found {
                assert!(
                    expected.iter().any(|e| e.same(shape, size * 0.1)),
                    "{name}: {shape:?} is none of {expected:?}"
                );
            }
            for shape in &expected {
                assert!(
                    found.iter().any(|f| f.same(shape, size * 0.1)),
                    "{name}: {shape:?} was not found in {found:?}"
                );
            }
        }
    }

    fn flat(n: DVec3, d: f64) -> Shape {
        Shape::Plane { n, d }
    }

    const MM: f32 = 0.001;

    #[test]
    fn primitives_are_recognized_wherever_they_are() {
        let y = DVec3::Y;
        let body = |shape| primitive(&shape).unwrap();
        assert_shapes(
            "box",
            &body(PrimitiveShape::Box {
                size: Vec3::new(40.0, 5.0, 30.0) * MM,
            }),
            &[
                flat(DVec3::X, 20.0),
                flat(-DVec3::X, 20.0),
                flat(y, 2.5),
                flat(-y, 2.5),
                flat(DVec3::Z, 15.0),
                flat(-DVec3::Z, 15.0),
            ],
        );
        assert_shapes(
            "cylinder",
            &body(PrimitiveShape::Cylinder {
                radius: 4.0 * MM,
                height: 20.0 * MM,
            }),
            &[
                flat(y, 10.0),
                flat(-y, 10.0),
                Shape::Cylinder {
                    o: DVec3::ZERO,
                    a: y,
                    r: 4.0,
                    sign: 1.0,
                },
            ],
        );
        assert_shapes(
            "sphere",
            &body(PrimitiveShape::Sphere { radius: 7.0 * MM }),
            &[Shape::Sphere {
                c: DVec3::ZERO,
                r: 7.0,
                sign: 1.0,
            }],
        );
        assert_shapes(
            "cone",
            &body(PrimitiveShape::Cone {
                bottom_radius: 9.0 * MM,
                top_radius: 3.0 * MM,
                height: 12.0 * MM,
            }),
            &[
                flat(y, 6.0),
                flat(-y, 6.0),
                Shape::Cone {
                    apex: y * 12.0,
                    a: -y,
                    half_angle: 0.5_f64.atan(),
                    sign: 1.0,
                },
            ],
        );
        assert_shapes(
            "pointed cone",
            &body(PrimitiveShape::Cone {
                bottom_radius: 9.0 * MM,
                top_radius: 0.0,
                height: 12.0 * MM,
            }),
            &[
                flat(-y, 6.0),
                Shape::Cone {
                    apex: y * 6.0,
                    a: -y,
                    half_angle: 0.75_f64.atan(),
                    sign: 1.0,
                },
            ],
        );
        assert_shapes(
            "torus",
            &body(PrimitiveShape::Torus {
                major_radius: 20.0 * MM,
                minor_radius: 5.0 * MM,
            }),
            &[Shape::Torus {
                o: DVec3::ZERO,
                a: y,
                major: 20.0,
                minor: 5.0,
                sign: 1.0,
            }],
        );
    }

    /// A block from (10, 0) to (20, 8) whose right side is a groove of
    /// radius 4 and whose top slopes to (10, 11).
    fn grooved() -> Sketch {
        let at = |x: f32, y: f32| Vec2::new(x, y) * MM;
        let mut sketch = Sketch::new(SketchPlane::front());
        sketch.entities = vec![
            SketchCurve::Line {
                start: at(10.0, 0.0),
                end: at(20.0, 0.0),
            }
            .into(),
            SketchCurve::arc_through(at(20.0, 0.0), at(16.0, 4.0), at(20.0, 8.0))
                .unwrap()
                .into(),
            SketchCurve::Line {
                start: at(20.0, 8.0),
                end: at(10.0, 11.0),
            }
            .into(),
            SketchCurve::Line {
                start: at(10.0, 11.0),
                end: at(10.0, 0.0),
            }
            .into(),
        ];
        sketch
    }

    #[test]
    fn extruded_and_revolved_profiles_are_recognized() {
        let sketch = grooved();
        let profiles = sketch_profiles(&sketch, &[]).unwrap();
        let (x, y, z) = (DVec3::X, DVec3::Y, DVec3::Z);
        let slope = DVec3::new(3.0, 10.0, 0.0).normalize();
        let body = extrude_profiles(&sketch.plane, &profiles, 0.0, 6.0).unwrap();
        assert_shapes(
            "extrusion",
            &body,
            &[
                flat(-y, 0.0),
                flat(-x, -10.0),
                flat(slope, slope.dot(DVec3::new(10.0, 11.0, 0.0))),
                flat(z, 6.0),
                flat(-z, 0.0),
                Shape::Cylinder {
                    o: DVec3::new(20.0, 4.0, 0.0),
                    a: z,
                    r: 4.0,
                    sign: -1.0,
                },
            ],
        );
        let turned = |angle: f64| {
            revolve_profiles(&sketch.plane, &profiles, Vec2::ZERO, Vec2::Y, angle).unwrap()
        };
        let around = [
            flat(-y, 0.0),
            Shape::Cylinder {
                o: DVec3::ZERO,
                a: y,
                r: 10.0,
                sign: -1.0,
            },
            Shape::Cone {
                apex: y * 14.0,
                a: -y,
                half_angle: (10.0_f64 / 3.0).atan(),
                sign: 1.0,
            },
            Shape::Torus {
                o: y * 4.0,
                a: y,
                major: 20.0,
                minor: 4.0,
                sign: -1.0,
            },
        ];
        assert_shapes("ring", &turned(std::f64::consts::TAU), &around);
        let mut part = around.to_vec();
        let turn = |angle: f64| glam::DQuat::from_rotation_y(angle) * z;
        part.extend([flat(-turn(0.0), 0.0), flat(turn(1.2), 0.0)]);
        // The sketch faces +Z; turning it by a positive angle moves it to -Z.
        let shapes = shapes(&turned(1.2));
        assert_eq!(
            shapes.iter().filter(|s| matches!(s, Shape::Free)).count(),
            0
        );
        for shape in &around {
            assert!(shapes.iter().any(|s| s.same(shape, 10.0)), "{shape:?}");
        }
    }

    #[test]
    fn stretched_cylinders_are_free() {
        let pin = primitive(&PrimitiveShape::Cylinder {
            radius: 4.0 * MM,
            height: 20.0 * MM,
        })
        .unwrap();
        let oval = transform_body(&pin, DMat4::from_scale(DVec3::new(1.0, 1.0, 1.4))).unwrap();
        let shapes = shapes(&oval);
        let free = shapes.iter().filter(|s| **s == Shape::Free).count();
        assert_eq!(free, shapes.len() - 2, "{shapes:?}");
    }

    fn samples() -> Vec<(Shape, DVec3)> {
        let a = DVec3::new(0.3, 0.9, -0.2).normalize();
        let x = a.any_orthonormal_vector();
        let o = DVec3::new(12.0, -7.0, 30.0);
        let half_angle = 0.6_f64;
        let mut all = Vec::new();
        for sign in [1.0, -1.0] {
            all.extend([
                (
                    Shape::Plane {
                        n: a * sign,
                        d: o.dot(a) * sign,
                    },
                    o + x * 3.0,
                ),
                (
                    Shape::Cylinder { o, a, r: 6.0, sign },
                    o + x * 6.0 + a * 11.0,
                ),
                (
                    Shape::Cone {
                        apex: o,
                        a,
                        half_angle,
                        sign,
                    },
                    o + (a * half_angle.cos() + x * half_angle.sin()) * 15.0,
                ),
                (Shape::Sphere { c: o, r: 6.0, sign }, o + x * 6.0),
                (
                    Shape::Torus {
                        o,
                        a,
                        major: 20.0,
                        minor: 6.0,
                        sign,
                    },
                    o + x * 20.0 + (x * 0.6 + a * 0.8) * 6.0,
                ),
            ]);
        }
        all
    }

    #[test]
    fn shapes_and_surfaces_convert_both_ways() {
        for (shape, probe) in samples() {
            let (d, n) = shape.distance(probe).unwrap();
            assert!(d.abs() < 1.0e-9, "{shape:?}");
            let surface = shape.surface(probe, 25.0).unwrap();
            let back = recognize(&surface, 50.0);
            assert!(back.same(&shape, 1.0), "{shape:?} came back as {back:?}");
            assert!(!back.same(&shape.flipped(), 50.0));
            // A wall 1.5 thick: the offset is where the distance says.
            let inner = shape.offset(1.5).unwrap();
            let below = probe - n * 1.5;
            let (d, m) = inner.distance(below).unwrap();
            assert!(d.abs() < 1.0e-9 && m.distance(n) < 1.0e-9, "{shape:?}");
            let surface = shape.offset_surface(1.5, below, 25.0).unwrap();
            assert!(recognize(&surface, 50.0).same(&inner, 1.0), "{shape:?}");
        }
        // A pin of radius 6 has no inside 6 deep; a hole only grows.
        let pin = Shape::Sphere {
            c: DVec3::ZERO,
            r: 6.0,
            sign: 1.0,
        };
        assert_eq!(pin.offset(6.0), None);
        assert!(pin.flipped().offset(6.0).is_some());
        assert_eq!(pin.radius(), Some((6.0, 1.0)));
    }

    #[test]
    fn settling_finds_offset_corners() {
        // A box corner, 2 mm in from each side.
        let sides = [DVec3::X, DVec3::Y, DVec3::Z].map(|n| (flat(n, 10.0), 2.0));
        let corner = settle(DVec3::splat(10.0), &sides).unwrap();
        assert!(corner.distance(DVec3::splat(8.0)) < 1.0e-11);
        // Two sides leave the third direction alone.
        let edge = settle(DVec3::new(10.0, 10.0, 3.0), &sides[..2]).unwrap();
        assert!(edge.distance(DVec3::new(8.0, 8.0, 3.0)) < 1.0e-9);
        // A side that runs smoothly into a cylinder.
        let round = Shape::Cylinder {
            o: DVec3::ZERO,
            a: DVec3::Z,
            r: 10.0,
            sign: 1.0,
        };
        let seam = settle(
            DVec3::new(10.0, 0.0, 4.0),
            &[(round, 2.0), (flat(DVec3::X, 10.0), 2.0)],
        );
        assert!(seam.unwrap().distance(DVec3::new(8.0, 0.0, 4.0)) < 1.0e-6);
        // Parallel sides never meet.
        let apart = [(flat(DVec3::X, 10.0), 0.0), (flat(-DVec3::X, 10.0), 0.0)];
        assert_eq!(settle(DVec3::ZERO, &apart), None);
        assert_eq!(settle(DVec3::ZERO, &[(Shape::Free, 0.0)]), None);
    }

    #[test]
    fn curves_are_recognized() {
        let (a, b) = (DVec3::new(3.0, 1.0, 0.0), DVec3::new(-3.0, 1.0, 0.0));
        assert_eq!(recognize_curve(&line_curve(a, b), 1.0e-6), CurveShape::Line);
        let arc = arc_curve(a, b, DVec3::new(0.0, 4.0, 0.0));
        let CurveShape::Arc(circle) = recognize_curve(&arc, 1.0e-6) else {
            panic!("not an arc");
        };
        assert!(circle.center.distance(DVec3::Y) < 1.0e-9);
        assert!(circle.axis.distance(DVec3::Z) < 1.0e-9 && (circle.radius - 3.0).abs() < 1.0e-9);
        let bent = polyline_curve(&[a, DVec3::ZERO, b]);
        assert_eq!(recognize_curve(&bent, 1.0e-6), CurveShape::Free);
        let straight = polyline_curve(&[a, DVec3::Y, b]);
        assert_eq!(recognize_curve(&straight, 1.0e-6), CurveShape::Line);
        assert_eq!(circle_through(a, DVec3::Y, b), None);
    }
}
