//! Triangles for solids.
//!
//! Every edge is divided once and the faces on both sides use the same
//! points, so a mesh has no gaps to weld shut. Each face is then laid flat in
//! coordinates in which one unit is one step of its surface: a plane as it
//! is, a cylinder or cone unrolled with its straight direction squeezed, a
//! sphere by stereographic projection. A constrained Delaunay triangulation
//! in those coordinates gives a cylinder wall two triangles per step and
//! nothing along it, however its outline was cut, and spreads points only
//! over surfaces that curve both ways.
//!
//! truck's own tessellator handles what this one does not: imported STEP
//! shells, and solids with a face whose outline closes only around its
//! surface.
use crate::KernelError;
use crate::analytic::{CurveShape, Shape, recognize, recognize_curve};
use crate::body::{Body, Geometry, StepShell, guard};
use crate::brep::{self, Shell};
use crate::geom::{TriMesh, dvec, dvec_v, point};
use glam::{DVec2, DVec3};
use spade::{ConstrainedDelaunayTriangulation, Triangulation as _};
use std::collections::HashMap;
use std::f64::consts::{PI, TAU};
use truck_meshalgo::tessellation::{MeshableShape, RobustMeshableShape};
use truck_modeling::{
    BoundedCurve, Curve, Invertible, ParametricCurve, ParametricSurface, ParametricSurface3D,
    SearchParameter, Solid, Surface,
};
use truck_polymesh::PolygonMesh;

/// How closely triangles follow the surfaces.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Detail {
    /// Largest distance between an edge of the mesh and the curve or surface
    /// it stands for, in millimetres.
    pub chord: f64,
    /// Largest turn between neighbouring points, in radians.
    pub angle: f64,
}

impl Detail {
    /// Only the distance matters. Curves still keep a recognizable shape.
    pub fn within(chord: f64) -> Self {
        Self { chord, angle: 0.8 }
    }

    /// The turn around a curve of radius `r` that keeps to both limits.
    fn step(&self, r: f64) -> f64 {
        let ratio = (1.0 - self.chord / r).clamp(-1.0, 1.0);
        (2.0 * ratio.acos()).clamp(1.0e-3, self.angle)
    }
}

/// The triangles of a body.
#[derive(Clone, Debug, Default)]
pub(crate) struct Facets {
    pub points: Vec<DVec3>,
    /// The B-rep face and the corners of every triangle, counter-clockwise
    /// from outside, face by face.
    pub triangles: Vec<(u32, [u32; 3])>,
    /// The shape of every B-rep face, with its normal pointing out.
    pub shapes: Vec<Shape>,
    /// Exact normals on faces whose shape does not give them.
    normals: HashMap<(u32, u32), DVec3>,
    /// Faces that have no triangles because no method could divide them.
    pub missing: usize,
}

impl Facets {
    pub fn new(body: &Body, detail: Detail) -> Result<Self, KernelError> {
        let detail = Detail {
            chord: detail.chord.max(2.0e-6),
            ..detail
        };
        let size = body.size();
        match &body.geometry {
            Geometry::Solid(solid) => {
                let direct = guard(|| {
                    let mut facets = Self::default();
                    for shell in solid.boundaries() {
                        let shell = shell.compress();
                        if !facets.add_shell(&shell, detail, size) {
                            return Ok(None);
                        }
                    }
                    Ok(Some(facets))
                });
                match direct {
                    Ok(Some(facets)) => Ok(facets),
                    _ => Self::by_truck_solid(solid, detail, size),
                }
            }
            Geometry::Step(shells) => Self::by_truck_step(shells, detail, size),
        }
    }

    /// The normal of a face at one of its points, out of the material. The
    /// tip of a cone has none.
    pub fn normal(&self, face: u32, vertex: u32) -> Option<DVec3> {
        let (shape, p) = (self.shapes[face as usize], self.points[vertex as usize]);
        if matches!(shape, Shape::Cone { apex, .. } if apex.distance(p) < 1.0e-6) {
            return None;
        }
        match shape.distance(p) {
            Some((_, normal)) => Some(normal),
            None => self.normals.get(&(face, vertex)).copied(),
        }
    }

    /// Make points that `key` cannot tell apart one point. Triangles without
    /// three different corners disappear, which leaves no gap.
    pub fn merge_points<K: Eq + std::hash::Hash>(&mut self, key: impl Fn(DVec3) -> K) {
        let mut first = HashMap::with_capacity(self.points.len());
        let merged: Vec<u32> = (0_u32..)
            .zip(&self.points)
            .map(|(index, p)| *first.entry(key(*p)).or_insert(index))
            .collect();
        for corner in self.triangles.iter_mut().flat_map(|(_, corners)| corners) {
            *corner = merged[*corner as usize];
        }
        self.triangles
            .retain(|(_, [a, b, c])| a != b && b != c && a != c);
        let normals = std::mem::take(&mut self.normals);
        for ((face, vertex), normal) in normals {
            self.normals
                .entry((face, merged[vertex as usize]))
                .or_insert(normal);
        }
    }

    pub fn trimesh(&self) -> TriMesh {
        let mut mesh = TriMesh::default();
        mesh.positions.clone_from(&self.points);
        for (face, corners) in &self.triangles {
            mesh.triangles.push(*corners);
            mesh.faces.push(*face);
        }
        mesh
    }

    /// Divide every face of a shell. False when one of them needs truck.
    fn add_shell(&mut self, shell: &Shell, detail: Detail, size: f64) -> bool {
        let shapes = brep::face_shapes(shell, size);
        let base = self.points.len() as u32;
        self.points.extend(shell.vertices.iter().map(|p| dvec(*p)));
        // A line and an arc can make a whole loop. It needs a third point.
        let mut least = vec![1; shell.edges.len()];
        for wire in shell.faces.iter().flat_map(|face| &face.boundaries) {
            if wire.len() < 3 {
                wire.iter().for_each(|used| least[used.index] = 2);
            }
        }
        let mut edges: Vec<Vec<u32>> = Vec::with_capacity(shell.edges.len());
        for ((edge, faces), least) in shell.edges.iter().zip(brep::edge_faces(shell)).zip(least) {
            let beside: Vec<Shape> = faces.iter().map(|(face, _)| shapes[*face]).collect();
            let Some(inner) = divide(&edge.curve, &beside, detail, size, least) else {
                return false;
            };
            let mut line = Vec::with_capacity(inner.len() + 2);
            line.push(base + edge.vertices.0 as u32);
            for p in inner {
                line.push(self.points.len() as u32);
                self.points.push(p);
            }
            line.push(base + edge.vertices.1 as u32);
            edges.push(line);
        }
        for (face, shape) in shell.faces.iter().zip(&shapes) {
            let loops: Vec<Vec<u32>> = face
                .boundaries
                .iter()
                .map(|wire| {
                    let mut around = Vec::new();
                    for used in wire {
                        let line = &edges[used.index];
                        let n = line.len();
                        around.extend(
                            (0..n - 1).map(|k| line[if used.orientation { k } else { n - 1 - k }]),
                        );
                    }
                    // Loops follow the surface; ours follow the outside.
                    if !face.orientation {
                        around.reverse();
                    }
                    around
                })
                .collect();
            let index = self.shapes.len() as u32;
            self.shapes.push(*shape);
            if !self.add_face(index, &face.surface, face.orientation, &loops, detail) {
                return false;
            }
        }
        true
    }

    fn add_face(
        &mut self,
        index: u32,
        surface: &Surface,
        orientation: bool,
        loops: &[Vec<u32>],
        detail: Detail,
    ) -> bool {
        if loops.iter().any(|wire| wire.len() < 3) {
            return false;
        }
        let shape = self.shapes[index as usize];
        let Some(chart) = Chart::new(shape, surface, orientation, loops, &self.points, detail)
        else {
            return false;
        };
        let mut outline = Vec::with_capacity(loops.len());
        for wire in loops {
            let Some(flat) = chart.flatten(wire, &self.points) else {
                return false;
            };
            outline.push(flat);
        }
        let Some(patch) = triangulate(&chart, &outline) else {
            return false;
        };
        let first_inner = self.points.len() as u32;
        self.points
            .extend(patch.inner.iter().map(|q| chart.lift(*q)));
        if let Chart::Free { flip, .. } = &chart {
            let side = if *flip { -1.0 } else { 1.0 };
            let inner = patch.inner.iter().enumerate();
            let inner = inner.map(|(k, q)| (*q, first_inner + k as u32));
            for (q, vertex) in outline.iter().flatten().copied().chain(inner) {
                let (u, v) = chart.parameters(q);
                let normal = dvec_v(surface.normal(u, v)) * side;
                if normal.is_finite() {
                    self.normals
                        .insert((index, vertex), normal.normalize_or_zero());
                }
            }
        }
        let vertices: Vec<u32> = outline
            .iter()
            .flatten()
            .map(|(_, vertex)| *vertex)
            .collect();
        let vertex = |k: usize| {
            vertices
                .get(k)
                .copied()
                .unwrap_or_else(|| first_inner + (k - vertices.len()) as u32)
        };
        for triangle in patch.triangles {
            let [a, b, c] = triangle.map(vertex);
            // Around a pole two corners are the same point.
            if a != b && b != c && a != c {
                self.triangles.push((index, [a, b, c]));
            }
        }
        true
    }
}

/// Points along a curve between its ends, or `None` if it cannot be followed.
/// Bent curves are divided into at least `least` parts, which is 1 or 2.
fn divide(
    curve: &Curve,
    beside: &[Shape],
    detail: Detail,
    size: f64,
    least: usize,
) -> Option<Vec<DVec3>> {
    let thin = |samples: &[(f64, DVec3)]| {
        let mut kept = thin(samples, beside, detail);
        if kept.is_empty() && least > 1 && samples.len() > 2 {
            kept.push(samples[samples.len() / 2]);
        }
        kept
    };
    if let Curve::IntersectionCurve(crossing) = curve {
        // Lines and circles were replaced when the boolean was made. The
        // guide only passes near this curve, so look at its exact points.
        let exact = crate::trace::crossing(crossing);
        let guide = crossing.leader();
        let samples: Vec<(f64, DVec3)> = guide_parameters(guide)
            .into_iter()
            .map(|t| match exact.search_triple(t) {
                Some((p, _, _)) => (t, dvec(p)),
                None => (t, dvec(guide.subs(t))),
            })
            .collect();
        samples.iter().all(|(_, p)| p.is_finite()).then_some(())?;
        let samples = onward(samples);
        return Some(thin(&samples).into_iter().map(|(_, p)| p).collect());
    }
    let (t0, t1) = curve.range_tuple();
    let at = |s: f64| dvec(curve.subs(t0 + (t1 - t0) * s));
    match recognize_curve(curve, size * 1.0e-7) {
        CurveShape::Line => Some(Vec::new()),
        CurveShape::Arc(circle) => {
            let x = (at(0.0) - circle.center).try_normalize()?;
            let y = circle.axis.cross(x);
            let angle = |p: DVec3| {
                let q = p - circle.center;
                q.dot(y).atan2(q.dot(x)).rem_euclid(TAU)
            };
            let sweep = match angle(at(1.0)) {
                end if end > angle(at(0.5)) => end,
                _ => TAU,
            };
            let step = detail.step(circle.radius);
            // Sizes are read off meshes, so circles have corners where they
            // reach farthest along each axis.
            let mut stops = vec![0.0, sweep];
            for axis in DVec3::AXES {
                let far = DVec2::new(x.dot(axis), y.dot(axis));
                if far.length() < 1.0e-6 {
                    continue;
                }
                for turn in [far.to_angle(), far.to_angle() + PI] {
                    let turn = turn.rem_euclid(TAU);
                    if turn < sweep && stops.iter().all(|s| (s - turn).abs() > step * 0.1) {
                        stops.push(turn);
                    }
                }
            }
            stops.sort_by(f64::total_cmp);
            if stops.len() <= least {
                stops.insert(1, sweep * 0.5);
            }
            let at = |turn: f64| {
                let (sin, cos) = turn.sin_cos();
                circle.center + (x * cos + y * sin) * circle.radius
            };
            let mut points = Vec::new();
            for pair in stops.windows(2) {
                let sweep = pair[1] - pair[0];
                let count = (sweep / step - 1.0e-6).ceil().max(1.0);
                points.extend((1..=count as usize).map(|k| at(pair[0] + sweep * k as f64 / count)));
            }
            // The end is a vertex already.
            points.pop();
            Some(points)
        }
        CurveShape::Free => {
            let samples: Vec<(f64, DVec3)> = parameters(curve, (t0, t1))
                .into_iter()
                .map(|t| (t, dvec(curve.subs(t))))
                .collect();
            samples.iter().all(|(_, p)| p.is_finite()).then_some(())?;
            Some(thin(&samples).into_iter().map(|(_, p)| p).collect())
        }
    }
}

fn even(range: (f64, f64), count: usize) -> Vec<f64> {
    (0..=count)
        .map(|k| range.0 + (range.1 - range.0) * k as f64 / count as f64)
        .collect()
}

/// Parameters close enough together to see every bend of a spline.
fn parameters(curve: &Curve, range: (f64, f64)) -> Vec<f64> {
    match curve {
        // Traced intersections are polylines: their corners are all there is.
        Curve::BSplineCurve(spline) if spline.degree() == 1 => {
            let mut knots: Vec<f64> = spline.knot_vec().iter().copied().collect();
            knots.dedup();
            knots
        }
        _ => even(range, 128),
    }
}

/// The same for the guide of an intersection, whose corners were solved for
/// and are the best places.
fn guide_parameters(guide: &truck_modeling::Leader) -> Vec<f64> {
    let parts = match guide {
        truck_modeling::Leader::Polyline(line) => (line.len() - 1).max(1),
        _ => 1,
    };
    even(guide.range_tuple(), parts * 128_usize.div_ceil(parts))
}

/// Samples of a crossing without the ones that run back. Where two surfaces
/// touch in a point, the guide is too coarse to tell which way to go, and the
/// points solved for from it jump to and fro. Crossings turn a corner there,
/// a right angle where two round holes of one size meet, so anything sharper
/// is such a jump.
pub(crate) fn onward(samples: Vec<(f64, DVec3)>) -> Vec<(f64, DVec3)> {
    let mut kept: Vec<(f64, DVec3)> = Vec::with_capacity(samples.len());
    for sample in samples {
        while let [.., (_, a), (_, b)] = kept[..] {
            let (before, after) = (b - a, sample.1 - b);
            if before.dot(after) >= -0.1 * before.length() * after.length() {
                break;
            }
            kept.pop();
        }
        kept.push(sample);
    }
    kept
}

/// The fewest samples, without the two ends, that stay within `detail`: the
/// skipped ones are near the line past them, and neither the curve nor the
/// faces beside it turn too far.
fn thin(samples: &[(f64, DVec3)], beside: &[Shape], detail: Detail) -> Vec<(f64, DVec3)> {
    let mut kept = Vec::new();
    let last = samples.len() - 1;
    let limit = detail.angle.cos();
    let normal = |p: DVec3| -> Vec<DVec3> {
        beside
            .iter()
            .filter(|shape| !matches!(shape, Shape::Plane { .. }))
            .filter_map(|shape| Some(shape.distance(p)?.1))
            .collect()
    };
    let mut from = 0;
    while from < last {
        let start = samples[from].1;
        let normals = normal(start);
        let first = (samples[from + 1].1 - start).normalize_or_zero();
        let mut to = from + 1;
        while to < last {
            let end = samples[to + 1].1;
            let along = (end - start).normalize_or_zero();
            let leaving = (end - samples[to].1).normalize_or_zero();
            let turned = first.dot(leaving) < limit
                || normals
                    .iter()
                    .zip(normal(end))
                    .any(|(n, m)| n.dot(m) < limit);
            let strays = samples[from + 1..=to]
                .iter()
                .any(|(_, p)| (*p - start).reject_from_normalized(along).length() > detail.chord);
            if turned || (along != DVec3::ZERO && strays) {
                break;
            }
            to += 1;
        }
        if to < last {
            kept.push(samples[to]);
        }
        from = to;
    }
    kept
}

/// Flat coordinates of a face in which one unit is one step of its surface.
/// Seen from outside they are right-handed.
enum Chart<'a> {
    Plane {
        o: DVec3,
        x: DVec3,
        y: DVec3,
        scale: f64,
    },
    /// Cylinders and cones: angle around the axis and height along it, the
    /// whole height being one unit. A cone's height is measured from its
    /// apex.
    Round {
        o: DVec3,
        a: DVec3,
        x: DVec3,
        sign: f64,
        /// Radius at height zero and its growth along the axis.
        radius: (f64, f64),
        step: f64,
        height: f64,
    },
    Sphere {
        c: DVec3,
        r: f64,
        x: DVec3,
        y: DVec3,
        /// Towards the middle of the face.
        z: DVec3,
        step: f64,
    },
    Torus {
        o: DVec3,
        a: DVec3,
        x: DVec3,
        major: f64,
        minor: f64,
        sign: f64,
        /// Steps around the axis and around the tube.
        steps: DVec2,
    },
    /// The surface's own parameters.
    Free {
        surface: &'a Surface,
        flip: bool,
        steps: DVec2,
        periods: [Option<f64>; 2],
    },
}

impl<'a> Chart<'a> {
    fn new(
        shape: Shape,
        surface: &'a Surface,
        orientation: bool,
        loops: &[Vec<u32>],
        points: &[DVec3],
        detail: Detail,
    ) -> Option<Self> {
        let outline = || loops.iter().flatten().map(|v| points[*v as usize]);
        let first = outline().next()?;
        // Away from the axis at the first point that is not on it.
        let aside = |o: DVec3, a: DVec3| {
            outline()
                .find_map(|p| {
                    let q = (p - o).reject_from(a);
                    (q.length() > (p - o).length() * 1.0e-6)
                        .then(|| q.try_normalize())
                        .flatten()
                })
                .unwrap_or_else(|| a.any_orthonormal_vector())
        };
        let extent = |a: DVec3| {
            outline()
                .map(|p| p.dot(a))
                .fold((f64::MAX, f64::MIN), |(low, high), h| {
                    (low.min(h), high.max(h))
                })
        };
        Some(match shape {
            Shape::Plane { n, .. } => {
                let x = n.any_orthonormal_vector();
                let far = outline().map(|p| p.distance(first)).fold(0.0, f64::max);
                Self::Plane {
                    o: first,
                    x,
                    y: n.cross(x),
                    scale: 1.0 / far.max(f64::MIN_POSITIVE),
                }
            }
            Shape::Cylinder { o, a, r, sign } => {
                let (low, high) = extent(a);
                (high > low).then_some(())?;
                Self::Round {
                    o: o + a * (low - o.dot(a)),
                    a,
                    x: aside(o, a),
                    sign,
                    radius: (r, 0.0),
                    step: detail.step(r),
                    height: high - low,
                }
            }
            Shape::Cone {
                apex,
                a,
                half_angle,
                sign,
            } => {
                let height = extent(a).1 - apex.dot(a);
                (height > 0.0).then_some(())?;
                // As fine as the wide end needs.
                let r = height * half_angle.tan();
                Self::Round {
                    o: apex,
                    a,
                    x: aside(apex, a),
                    sign,
                    radius: (0.0, half_angle.tan()),
                    step: detail.step(r),
                    height,
                }
            }
            Shape::Sphere { c, r, sign } => {
                // A loop runs around the face with the face on its left, so
                // its area points to the middle of the face even when that is
                // more than half of the sphere.
                let around: Vec<DVec3> = loops[0].iter().map(|v| points[*v as usize] - c).collect();
                let z = (crate::geom::newell(&around) * sign).try_normalize()?;
                let x = z.any_orthonormal_vector();
                Self::Sphere {
                    c,
                    r,
                    x,
                    y: z.cross(x) * sign,
                    z,
                    step: detail.step(r),
                }
            }
            Shape::Torus {
                o,
                a,
                major,
                minor,
                sign,
            } => {
                // Tubes that reach their own axis have poles.
                (major > minor * 1.001).then_some(())?;
                Self::Torus {
                    o,
                    a,
                    x: aside(o, a),
                    major,
                    minor,
                    sign,
                    steps: DVec2::new(detail.step(major + minor), detail.step(minor)),
                }
            }
            Shape::Free => {
                let mut chart = Self::Free {
                    surface,
                    flip: !orientation,
                    steps: DVec2::ONE,
                    periods: [surface.u_period(), surface.v_period()],
                };
                let mut low = DVec2::MAX;
                let mut high = DVec2::MIN;
                for wire in loops {
                    for (q, _) in chart.flatten(wire, points)? {
                        low = low.min(q);
                        high = high.max(q);
                    }
                }
                let measured = probe_steps(surface, low.min(high), high, !orientation, detail)?;
                if let Self::Free { steps, .. } = &mut chart {
                    *steps = measured;
                }
                chart
            }
        })
    }

    /// The loop in flat coordinates. A pole on it, where all directions meet,
    /// becomes the two ends of a line. `None` when it does not close there.
    fn flatten(&self, wire: &[u32], points: &[DVec3]) -> Option<Vec<(DVec2, u32)>> {
        let at = |k: usize| points[wire[k % wire.len()] as usize];
        let mut flat = Vec::with_capacity(wire.len() + 1);
        match self {
            Self::Plane { o, x, y, scale } => {
                flat.extend((0..wire.len()).map(|k| {
                    let q = at(k) - *o;
                    (DVec2::new(q.dot(*x), q.dot(*y)) * *scale, wire[k])
                }));
            }
            Self::Sphere {
                c,
                r,
                x,
                y,
                z,
                step,
            } => {
                for (k, vertex) in wire.iter().enumerate() {
                    let q = (at(k) - *c) / *r;
                    let below = 1.0 + q.dot(*z);
                    if below < 1.0e-3 {
                        return None;
                    }
                    let q = DVec2::new(q.dot(*x), q.dot(*y)) * (2.0 / (below * step));
                    flat.push((q, *vertex));
                }
            }
            Self::Round {
                o,
                a,
                x,
                sign,
                radius,
                step,
                height,
            } => {
                let y = a.cross(*x);
                // Signed turn and height; no turn at the apex.
                let read = |p: DVec3| {
                    let q = p - *o;
                    let h = q.dot(*a);
                    let q = q - *a * h;
                    let pole = radius.0 == 0.0 && h <= height * 1.0e-6;
                    let turn = (!pole).then(|| q.dot(y).atan2(q.dot(*x)) * sign);
                    (turn, h)
                };
                let first = (0..wire.len()).find(|k| read(at(*k)).0.is_some())?;
                let mut last = read(at(first)).0?;
                let start = last;
                let mut after_pole: Option<(u32, f64)> = None;
                for k in first..first + wire.len() {
                    let vertex = wire[k % wire.len()];
                    let (turn, h) = read(at(k));
                    let Some(turn) = turn else {
                        if after_pole.is_some() {
                            return None;
                        }
                        flat.push((DVec2::new(last / step, h / height), vertex));
                        after_pole = Some((vertex, h));
                        continue;
                    };
                    let turn = match after_pole.take() {
                        None => near(turn, last, TAU),
                        // Past the apex the face continues to the left.
                        Some((pole, h)) => {
                            let turn = last + forward(turn - last);
                            flat.push((DVec2::new(turn / step, h / height), pole));
                            turn
                        }
                    };
                    flat.push((DVec2::new(turn / step, h / height), vertex));
                    last = turn;
                }
                if let Some((pole, h)) = after_pole {
                    let turn = last + forward(start - last);
                    flat.push((DVec2::new(turn / step, h / height), pole));
                    last = turn;
                }
                if (near(start, last, TAU) - start).abs() > 1.0e-6 {
                    return None;
                }
            }
            Self::Torus {
                o,
                a,
                x,
                major,
                sign,
                steps,
                ..
            } => {
                let y = a.cross(*x);
                let read = |p: DVec3| {
                    let q = p - *o;
                    let h = q.dot(*a);
                    let q = q - *a * h;
                    DVec2::new(
                        q.dot(y).atan2(q.dot(*x)) * sign,
                        h.atan2(q.length() - major),
                    )
                };
                let start = read(at(0));
                let mut last = start;
                for (k, vertex) in wire.iter().enumerate() {
                    let q = read(at(k));
                    last = DVec2::new(near(q.x, last.x, TAU), near(q.y, last.y, TAU));
                    flat.push((last / *steps, *vertex));
                }
                let end = DVec2::new(near(start.x, last.x, TAU), near(start.y, last.y, TAU));
                if end.distance(start) > 1.0e-6 {
                    return None;
                }
            }
            Self::Free {
                surface,
                flip,
                steps,
                periods,
            } => {
                let mut last: Option<(f64, f64)> = None;
                let mut start = DVec2::ZERO;
                for k in 0..=wire.len() {
                    let p = point(at(k));
                    let (mut u, mut v) = surface
                        .search_parameter(p, last, 100)
                        .or_else(|| surface.search_parameter(p, None, 100))
                        .or_else(|| {
                            use truck_modeling::SearchNearestParameter;
                            surface.search_nearest_parameter(p, last, 100)
                        })?;
                    if let Some((u0, v0)) = last {
                        u = periods[0].map_or(u, |period| near(u, u0, period));
                        v = periods[1].map_or(v, |period| near(v, v0, period));
                    }
                    last = Some((u, v));
                    let q = DVec2::new(if *flip { -u } else { u }, v) / *steps;
                    if k == 0 {
                        start = q;
                    } else if k == wire.len() {
                        if q.distance(start) > 1.0e-3 {
                            return None;
                        }
                        break;
                    }
                    flat.push((q, wire[k]));
                }
            }
        }
        Some(flat)
    }

    /// Surface parameters of a point of a free chart.
    fn parameters(&self, q: DVec2) -> (f64, f64) {
        match self {
            Self::Free { flip, steps, .. } => {
                let q = q * *steps;
                (if *flip { -q.x } else { q.x }, q.y)
            }
            _ => (q.x, q.y),
        }
    }

    /// The point of the surface at flat coordinates `q`.
    fn lift(&self, q: DVec2) -> DVec3 {
        match self {
            Self::Plane { o, x, y, scale } => *o + (*x * q.x + *y * q.y) / *scale,
            Self::Round {
                o,
                a,
                x,
                sign,
                radius,
                step,
                height,
            } => {
                let (sin, cos) = (q.x * step * sign).sin_cos();
                let h = q.y * height;
                let r = radius.0 + radius.1 * h;
                *o + *a * h + (*x * cos + a.cross(*x) * sin) * r
            }
            Self::Sphere {
                c,
                r,
                x,
                y,
                z,
                step,
            } => {
                let q = q * (step * 0.5);
                let k = q.length_squared();
                *c + ((*x * q.x + *y * q.y) * 2.0 + *z * (1.0 - k)) * (r / (1.0 + k))
            }
            Self::Torus {
                o,
                a,
                x,
                major,
                minor,
                sign,
                steps,
            } => {
                let q = q * *steps;
                let (sin, cos) = (q.x * sign).sin_cos();
                let e = *x * cos + a.cross(*x) * sin;
                let (sin, cos) = q.y.sin_cos();
                *o + e * (major + minor * cos) + *a * (minor * sin)
            }
            Self::Free { surface, .. } => {
                let (u, v) = self.parameters(q);
                dvec(surface.subs(u, v))
            }
        }
    }

    /// Places for points inside the bounds of a face, one step apart. Those
    /// outside of its outline are sorted out later.
    fn lattice(&self, low: DVec2, high: DVec2) -> Vec<DVec2> {
        let mut places = Vec::new();
        match self {
            Self::Plane { .. } | Self::Round { .. } => {}
            Self::Sphere { step, .. } => {
                // Rings around the middle of the face.
                let reach = low.abs().max(high.abs()).length();
                places.push(DVec2::ZERO);
                for ring in 1.. {
                    let angle = ring as f64 * step;
                    let r = 2.0 * (angle * 0.5).tan() / step;
                    if angle > 3.0 || r > reach {
                        break;
                    }
                    let count = (TAU * angle.sin() / step).ceil().max(3.0) as usize;
                    places.extend((0..count).map(|k| {
                        let turn = TAU * (k as f64 + 0.5 * (ring % 2) as f64) / count as f64;
                        DVec2::from_angle(turn) * r
                    }));
                }
            }
            Self::Torus { .. } | Self::Free { .. } => {
                let count = (high - low - 1.0e-6).ceil().max(DVec2::ONE);
                let cell = (high - low) / count;
                for i in 1..count.x as usize {
                    for j in 1..count.y as usize {
                        places.push(low + cell * DVec2::new(i as f64, j as f64));
                    }
                }
            }
        }
        places
    }

    /// Whether a line between two points of a face leaves the surface by much
    /// more than one step does.
    fn too_long(&self, p: DVec2, q: DVec2) -> bool {
        match self {
            Self::Plane { .. } => false,
            Self::Round { radius, .. } => {
                // At the apex a turn moves nothing.
                let pole = |p: DVec2| radius.0 == 0.0 && p.y <= 1.0e-6;
                (p.x - q.x).abs() > 1.4 && !pole(p) && !pole(q)
            }
            Self::Sphere { r, step, .. } => self.lift(p).distance(self.lift(q)) > r * step * 1.7,
            Self::Torus { .. } | Self::Free { .. } => (p - q).abs().max_element() > 1.7,
        }
    }
}

/// `angle` moved by whole periods to the value closest to `to`.
fn near(angle: f64, to: f64, period: f64) -> f64 {
    angle - ((angle - to) / period).round() * period
}

/// `angle` as a turn to the left of at most one round, and never none.
fn forward(angle: f64) -> f64 {
    match angle.rem_euclid(TAU) {
        turn if turn < 1.0e-9 => TAU,
        turn => turn,
    }
}

/// Parameter steps for a free surface over part of its range, from lines
/// across it in both directions.
fn probe_steps(
    surface: &Surface,
    low: DVec2,
    high: DVec2,
    flip: bool,
    detail: Detail,
) -> Option<DVec2> {
    let at = |p: DVec2| dvec(surface.subs(if flip { -p.x } else { p.x }, p.y));
    let span = high - low;
    (span.min_element() > 0.0 && span.is_finite()).then_some(())?;
    let count = |along: DVec2, across: DVec2| {
        let mut count = 1.0;
        for side in [0.02, 0.35, 0.65, 0.98] {
            let samples: Vec<(f64, DVec3)> = even((0.0, 1.0), 64)
                .into_iter()
                .map(|t| (t, at(low + along * t + across * side)))
                .collect();
            // Even steps have to be as short as the shortest needed.
            let mut last = 0.0;
            for (t, _) in thin(&samples, &[], detail) {
                count = f64::max(count, 1.0 / (t - last));
                last = t;
            }
        }
        count
    };
    let steps = span
        / DVec2::new(
            count(DVec2::X * span.x, DVec2::Y * span.y).ceil(),
            count(DVec2::Y * span.y, DVec2::X * span.x).ceil(),
        );
    steps.is_finite().then_some(steps)
}

/// A divided face: corners below the number of outline points are those, in
/// order, and the rest are `inner`.
struct Patch {
    triangles: Vec<[usize; 3]>,
    inner: Vec<DVec2>,
}

type Cdt = ConstrainedDelaunayTriangulation<spade::Point2<f64>>;

/// Triangles between the loops of a face. `None` when loops touch or cross.
fn triangulate(chart: &Chart, outline: &[Vec<(DVec2, u32)>]) -> Option<Patch> {
    let corners: Vec<DVec2> = outline.iter().flatten().map(|(q, _)| *q).collect();
    if corners.len() < 3 || corners.iter().any(|q| !q.is_finite()) {
        return None;
    }
    let to_spade = |q: DVec2| {
        let clean = |c: f64| if c.abs() < 1.0e-100 { 0.0 } else { c };
        spade::Point2::new(clean(q.x), clean(q.y))
    };
    let mut cdt = Cdt::new();
    for (k, q) in corners.iter().enumerate() {
        // Points that coincide would leave a loop crossing itself.
        if cdt.insert(to_spade(*q)).ok()?.index() != k {
            return None;
        }
    }
    let handle = spade::handles::FixedVertexHandle::from_index;
    let mut segments = Vec::with_capacity(corners.len());
    let mut first = 0;
    for wire in outline {
        let n = wire.len();
        for k in 0..n {
            let (a, b) = (handle(first + k), handle(first + (k + 1) % n));
            if n < 3 || !cdt.can_add_constraint(a, b) {
                return None;
            }
            cdt.add_constraint(a, b);
            segments.push((a, b));
        }
        first += n;
    }
    let mut inner = Vec::new();
    let mut add = |cdt: &mut Cdt, q: DVec2| -> Option<()> {
        let index = cdt.insert(to_spade(q)).ok()?.index();
        // An existing point is as good.
        if index == corners.len() + inner.len() {
            inner.push(q);
        }
        Some(())
    };
    let (low, high) = corners
        .iter()
        .fold((DVec2::MAX, DVec2::MIN), |(low, high), q| {
            (low.min(*q), high.max(*q))
        });
    for q in chart.lattice(low, high) {
        if well_inside(q, outline) {
            add(&mut cdt, q)?;
        }
    }
    let mut inside = fill(&cdt, &segments)?;
    // Split lines that cut through the surface.
    for _ in 0..6 {
        let mut middles = Vec::new();
        for edge in cdt.undirected_edges() {
            let edge = edge.as_directed();
            let is_inside = |face: Option<usize>| face.is_some_and(|face| inside[face]);
            let faces = [edge, edge.rev()].map(|e| e.face().as_inner().map(|f| f.fix().index()));
            if edge.is_constraint_edge() || !faces.into_iter().any(is_inside) {
                continue;
            }
            let [p, q] = [edge.from(), edge.to()].map(|v| {
                let p = v.position();
                DVec2::new(p.x, p.y)
            });
            if chart.too_long(p, q) {
                middles.push((p + q) * 0.5);
            }
        }
        if middles.is_empty() {
            break;
        }
        for q in middles {
            add(&mut cdt, q)?;
        }
        inside = fill(&cdt, &segments)?;
    }
    let triangles: Vec<[usize; 3]> = cdt
        .inner_faces()
        .filter(|face| inside[face.fix().index()])
        .map(|face| face.vertices().map(|v| v.fix().index()))
        .collect();
    // Euler's formula for a region with holes: anything else has a gap.
    let expected = corners.len() + 2 * inner.len() + 2 * outline.len() - 4;
    (triangles.len() == expected).then_some(Patch { triangles, inner })
}

/// Which faces of the triangulation, by index, lie left of the outline.
fn fill(
    cdt: &Cdt,
    segments: &[(
        spade::handles::FixedVertexHandle,
        spade::handles::FixedVertexHandle,
    )],
) -> Option<Vec<bool>> {
    let mut inside = vec![false; cdt.num_all_faces()];
    let mut open = Vec::new();
    for &(a, b) in segments {
        let face = cdt.get_edge_from_neighbors(a, b)?.face().as_inner()?.fix();
        if !std::mem::replace(&mut inside[face.index()], true) {
            open.push(face);
        }
    }
    while let Some(face) = open.pop() {
        for edge in cdt.face(face).adjacent_edges() {
            if edge.is_constraint_edge() {
                continue;
            }
            let next = edge.rev().face().as_inner()?.fix();
            if !std::mem::replace(&mut inside[next.index()], true) {
                open.push(next);
            }
        }
    }
    Some(inside)
}

/// Whether `q` is inside the outline and not within half a step of it.
fn well_inside(q: DVec2, outline: &[Vec<(DVec2, u32)>]) -> bool {
    let mut crossings = false;
    for wire in outline {
        for (k, (a, _)) in wire.iter().enumerate() {
            let b = wire[(k + 1) % wire.len()].0;
            let (ap, ab) = (q - *a, b - *a);
            let t = (ap.dot(ab) / ab.length_squared().max(f64::MIN_POSITIVE)).clamp(0.0, 1.0);
            if (ap - ab * t).length_squared() < 0.25 {
                return false;
            }
            if (a.y > q.y) != (b.y > q.y) && q.x < a.x + ab.x * (q.y - a.y) / ab.y {
                crossings = !crossings;
            }
        }
    }
    crossings
}

// ---------------------------------------------------------------------------
// truck's tessellator
// ---------------------------------------------------------------------------

impl Facets {
    fn by_truck_solid(solid: &Solid, detail: Detail, size: f64) -> Result<Self, KernelError> {
        // One tolerance for everything: that of the tightest curve.
        let tightest = solid
            .edge_iter()
            .filter_map(|edge| match recognize_curve_safely(&edge.curve(), size) {
                CurveShape::Arc(circle) => Some(circle.radius),
                _ => None,
            })
            .fold(f64::INFINITY, f64::min);
        let sagitta = tightest * (1.0 - (detail.angle * 0.5).cos());
        let tolerance = detail.chord.min(sagitta).max(size * 2.0e-5);
        let traced = crate::trace::traceable(solid);
        let attempt = |robust: bool| {
            guard(|| {
                let meshed = if robust {
                    traced.robust_triangulation(tolerance)
                } else {
                    traced.triangulation(tolerance)
                };
                Ok(meshed
                    .face_iter()
                    .map(|face| oriented(face.surface(), face.orientation()))
                    .collect::<Vec<_>>())
            })
        };
        let faces = match attempt(false) {
            Ok(faces) if faces.iter().all(Option::is_some) => faces,
            // Edges approximating intersection curves need the slower
            // nearest-point search.
            _ => attempt(true)?,
        };
        let shapes = solid.face_iter().map(|face| {
            let shape = recognize(&face.surface(), size);
            if face.orientation() {
                shape
            } else {
                shape.flipped()
            }
        });
        Ok(Self::joined(faces, shapes.collect(), tolerance, size))
    }

    fn by_truck_step(shells: &[StepShell], detail: Detail, size: f64) -> Result<Self, KernelError> {
        guard(|| {
            let (mut faces, mut shapes) = (Vec::new(), Vec::new());
            for shell in shells {
                let meshed = shell.robust_triangulation(detail.chord);
                for (face, meshed) in shell.face_iter().zip(meshed.face_iter()) {
                    faces.push(oriented(meshed.surface(), meshed.orientation()));
                    // Coordinates in files are rounded to a few digits.
                    let shape = recognize(&face.surface(), size * 10.0);
                    shapes.push(if face.orientation() {
                        shape
                    } else {
                        shape.flipped()
                    });
                }
            }
            Ok(Self::joined(faces, shapes, detail.chord, size))
        })
    }

    /// Join separately divided faces: points on shared edges coincide, but a
    /// loop's closing point can repeat a few micrometres away. A twentieth of
    /// the tolerance is still far below what can be seen.
    fn joined(
        faces: Vec<Option<PolygonMesh>>,
        shapes: Vec<Shape>,
        tolerance: f64,
        size: f64,
    ) -> Self {
        let mut facets = Self {
            shapes,
            missing: faces.iter().filter(|face| face.is_none()).count(),
            ..Self::default()
        };
        let mut weld = Welder::new((tolerance * 5.0e-2).max(size * 1.0e-10));
        for (index, poly) in faces.into_iter().enumerate() {
            let Some(poly) = poly else { continue };
            let index = index as u32;
            let mut local = vec![u32::MAX; poly.positions().len()];
            for triangle in poly.faces().triangle_iter() {
                let corners = triangle.map(|v| {
                    if local[v.pos] == u32::MAX {
                        local[v.pos] =
                            weld.index(dvec(poly.positions()[v.pos]), &mut facets.points);
                        let normal = v.nor.and_then(|n| poly.normals().get(n));
                        if let Some(normal) = normal.map(|n| dvec_v(*n)).filter(|n| n.is_finite()) {
                            facets.normals.insert((index, local[v.pos]), normal);
                        }
                    }
                    local[v.pos]
                });
                if corners[0] != corners[1] && corners[1] != corners[2] && corners[0] != corners[2]
                {
                    facets.triangles.push((index, corners));
                }
            }
        }
        facets
    }
}

/// [`recognize_curve`] for curves that may be unfinished intersections, whose
/// evaluation can panic.
fn recognize_curve_safely(curve: &Curve, size: f64) -> CurveShape {
    match curve {
        Curve::IntersectionCurve(_) => CurveShape::Free,
        curve => recognize_curve(curve, size * 1.0e-7),
    }
}

/// A meshed face with its triangles counter-clockwise from outside, or `None`
/// if truck left it out or produced points that are no numbers.
fn oriented(surface: Option<PolygonMesh>, orientation: bool) -> Option<PolygonMesh> {
    let mut poly = surface?;
    if !orientation {
        poly.invert();
    }
    poly.positions()
        .iter()
        .all(|p| dvec(*p).is_finite())
        .then_some(poly)
}

/// Merges points closer than a tolerance. Unlike rounding to a grid, points
/// straddling a cell boundary still merge, because neighbouring cells are
/// searched too.
struct Welder {
    tolerance: f64,
    cells: HashMap<[i64; 3], Vec<u32>>,
}

impl Welder {
    fn new(tolerance: f64) -> Self {
        Self {
            tolerance,
            cells: HashMap::new(),
        }
    }

    /// The index of the point at `p`, added to `points` if it is new.
    fn index(&mut self, p: DVec3, points: &mut Vec<DVec3>) -> u32 {
        let [x, y, z] = (p / self.tolerance).round().to_array().map(|c| c as i64);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let near = self.cells.get(&[x + dx, y + dy, z + dz]);
                    if let Some(index) = near.and_then(|near| {
                        near.iter()
                            .find(|i| points[**i as usize].distance(p) <= self.tolerance)
                    }) {
                        return *index;
                    }
                }
            }
        }
        let index = points.len() as u32;
        points.push(p);
        self.cells.entry([x, y, z]).or_default().push(index);
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::{box_body, cone_body, cylinder_body, sphere_body, torus_body};
    use crate::boolean::{BoolOp, boolean, transform_body};
    use glam::DMat4;

    /// What the display uses at medium quality for a part of this size.
    fn medium(body: &Body) -> Detail {
        Detail {
            chord: body.size() * 8.0e-4,
            angle: 7.5_f64.to_radians(),
        }
    }

    fn facets(body: &Body, detail: Detail) -> Facets {
        let facets = Facets::new(body, detail).unwrap();
        assert_eq!(facets.missing, 0);
        // Every side of a triangle has exactly one neighbour.
        let mut sides = HashMap::new();
        for (_, corners) in &facets.triangles {
            for k in 0..3 {
                *sides.entry((corners[k], corners[(k + 1) % 3])).or_insert(0) += 1;
            }
        }
        for ((a, b), count) in &sides {
            assert!(*count == 1 && sides.contains_key(&(*b, *a)), "an open edge");
        }
        facets
    }

    /// The body is closed, no larger than `most` triangles at medium quality,
    /// follows its surfaces, and has the right volume when divided finely.
    fn check(name: &str, body: &Body, most: usize, volume: f64) {
        let detail = medium(body);
        let coarse = facets(body, detail);
        let count = coarse.triangles.len();
        assert!(count <= most, "{name}: {count} triangles");
        for (face, corners) in &coarse.triangles {
            let shape = coarse.shapes[*face as usize];
            let [a, b, c] = corners.map(|v| coarse.points[v as usize]);
            let normal = (b - a).cross(c - a).normalize_or_zero();
            for (corner, vertex) in [a, b, c].iter().zip(corners) {
                let (d, _) = shape.distance(*corner).unwrap();
                assert!(d.abs() < 1.0e-5, "{name}: a corner is {d} off its surface");
                // Facets lean at most a few steps away from the surface.
                let Some(n) = coarse.normal(*face, *vertex) else {
                    continue;
                };
                let slack = if normal == DVec3::ZERO { 2.0 } else { 0.0 };
                assert!(
                    normal.dot(n) + slack > 0.86,
                    "{name}: a facet faces {normal}, its surface {n}"
                );
            }
            for p in [(a + b) * 0.5, (b + c) * 0.5, (c + a) * 0.5] {
                let (d, _) = shape.distance(p).unwrap();
                assert!(d.abs() < detail.chord * 4.0, "{name}: {d} off its surface");
            }
        }
        let fine = facets(
            body,
            Detail {
                chord: body.size() * 1.0e-4,
                angle: 0.03,
            },
        );
        let found = fine.trimesh().volume();
        assert!(
            (found - volume).abs() < volume * 5.0e-4,
            "{name}: volume {found}, expected {volume}"
        );
        println!(
            "{name}: {count} triangles, volume {:+.1e}",
            found / volume - 1.0
        );
    }

    #[test]
    fn meshes_are_light_closed_and_exact() {
        let bore = |r: f64, h: f64, at: DVec3| {
            transform_body(&cylinder_body(r, h).unwrap(), DMat4::from_translation(at)).unwrap()
        };
        check(
            "cylinder",
            &cylinder_body(10.0, 20.0).unwrap(),
            220,
            PI * 2000.0,
        );
        check(
            "long pin",
            &cylinder_body(0.5, 100.0).unwrap(),
            200,
            PI * 25.0,
        );
        check(
            "cone",
            &cone_body(10.0, 4.0, 12.0).unwrap(),
            220,
            PI * 4.0 * 156.0,
        );
        check(
            "pointed cone",
            &cone_body(10.0, 0.0, 20.0).unwrap(),
            160,
            PI * 2000.0 / 3.0,
        );
        check(
            "sphere",
            &sphere_body(10.0).unwrap(),
            3000,
            PI * 4000.0 / 3.0,
        );
        check(
            "torus",
            &torus_body(20.0, 5.0).unwrap(),
            6000,
            2.0 * PI * PI * 500.0,
        );
        let mut plate = box_body(DVec3::new(40.0, 5.0, 30.0)).unwrap();
        for (x, z) in [(-15.0, -10.0), (15.0, -10.0), (-15.0, 10.0), (15.0, 10.0)] {
            let tool = bore(2.0, 9.0, DVec3::new(x, 0.0, z));
            plate = boolean(&plate, &tool, BoolOp::Subtract).unwrap();
        }
        check("drilled plate", &plate, 1000, 6000.0 - 80.0 * PI);
        // A bore across a cylinder: what it removes is an integral.
        let cross = transform_body(
            &cylinder_body(3.0, 40.0).unwrap(),
            DMat4::from_rotation_z(PI * 0.5),
        )
        .unwrap();
        let tube = boolean(
            &cylinder_body(10.0, 20.0).unwrap(),
            &cross,
            BoolOp::Subtract,
        )
        .unwrap();
        let steps = 20_000;
        let removed: f64 = (0..steps)
            .map(|i| {
                let x = 3.0 * (PI * 0.5 * (i as f64 + 0.5) / steps as f64).sin();
                (100.0 - x * x).sqrt() * (9.0 - x * x)
            })
            .sum::<f64>()
            * 8.0
            * PI
            * 0.5
            / steps as f64;
        check("cross bore", &tube, 1400, PI * 2000.0 - removed);
        // Bores of one size touch each other in two points. Together they
        // share 16/3 r³.
        for spin in [0.0, 0.1, 0.25] {
            let mut block = box_body(DVec3::splat(13.0)).unwrap();
            let across = DMat4::from_rotation_z(PI * 0.5) * DMat4::from_rotation_y(PI * spin);
            for turn in [across, DMat4::from_rotation_x(PI * 0.5)] {
                let tool = transform_body(&cylinder_body(3.0, 20.0).unwrap(), turn).unwrap();
                block = boolean(&block, &tool, BoolOp::Subtract).unwrap();
            }
            let volume = 13.0_f64.powi(3) - 2.0 * PI * 9.0 * 13.0 + 16.0 * 9.0;
            check("touching bores", &block, 1400, volume);
        }
    }

    #[test]
    fn stretched_shapes_are_followed_by_their_parameters() {
        let stretch = DMat4::from_scale(DVec3::new(1.0, 1.0, 1.5));
        for (body, volume) in [
            (cylinder_body(10.0, 20.0).unwrap(), PI * 3000.0),
            (torus_body(20.0, 5.0).unwrap(), 3.0 * PI * PI * 500.0),
        ] {
            let body = transform_body(&body, stretch).unwrap();
            let light = facets(&body, medium(&body));
            assert!(light.triangles.len() < 9000, "{}", light.triangles.len());
            let fine = Detail {
                chord: 0.004,
                angle: 0.05,
            };
            let found = facets(&body, fine).trimesh().volume();
            assert!((found - volume).abs() < volume * 1.0e-3, "{found} {volume}");
        }
    }
}
