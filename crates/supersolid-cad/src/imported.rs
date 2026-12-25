//! Bodies read from STEP files in the kernel's own curves and surfaces.
//!
//! truck-stepio has types of its own for what a file can hold. Here every
//! face that is a plane, cylinder, cone, sphere or torus becomes an exact
//! one, whatever the file calls it, so that imported bodies are divided into
//! triangles by the same code as those made here. Only free-form faces keep
//! the splines they came with.
//!
//! Files come from many programs. A face that refers to an edge or a surface
//! nobody here can read is left out and counted, never guessed.
use crate::analytic::{
    CurveShape, Shape, arc_curve, line_curve, polyline_curve, recognize, recognize_samples,
};
use crate::brep::{self, Edge, EdgeUse, Face, Shell};
use crate::geom::{Bounds, dvec, dvec_v, point};
use glam::DVec3;
use std::collections::HashMap;
use std::f64::consts::FRAC_PI_2;
use truck_modeling::{
    BSplineCurve, BSplineSurface, BoundedCurve, Curve, Cut, KnotVec, Matrix4, NurbsCurve,
    NurbsSurface, ParametricCurve, Point3, RevolutedCurve, Surface, Transform, Transformed,
    Vector3, Vector4,
};
use truck_stepio::r#in::alias::{self, Conic3D, Curve3D};
use truck_topology::compress::CompressedShell;

/// A shell as truck-stepio reads it.
pub(crate) type FileShell = CompressedShell<Point3, Curve3D, alias::Surface>;

/// The shells of a file in millimetres.
#[derive(Clone, Debug, Default)]
pub(crate) struct Imported {
    pub shells: Vec<Shell>,
    /// Faces of the file that could not be read.
    pub missing: usize,
}

/// How far points in files may be from where they belong, in millimetres and
/// as a part of the size: coordinates are rounded to a few digits.
const ROUNDED: (f64, f64) = (2.0e-6, 1.0e-6);
/// How far a curve may end from its corner, as a part of the size. More means
/// that the file, or the reader, mixed up its edges.
const ENDS_MEET: f64 = 1.0e-3;

impl Imported {
    /// Add a shell, `scale` times as large as in the file.
    pub fn add(&mut self, file: &FileShell, scale: f64) {
        let place = Matrix4::from_scale(scale);
        let vertices: Vec<Point3> = file
            .vertices
            .iter()
            .map(|p| place.transform_point(*p))
            .collect();
        let curves: Vec<(Curve3D, [DVec3; 17])> = file
            .edges
            .iter()
            .map(|edge| {
                let curve = edge.curve.transformed(place);
                let along = samples(&curve);
                (curve, along)
            })
            .collect();
        let mut bounds = Bounds::empty();
        for p in vertices.iter().map(|p| dvec(*p)) {
            bounds.add(p);
        }
        for p in curves.iter().flat_map(|(_, along)| along) {
            bounds.add(*p);
        }
        let size = bounds.diagonal();
        if file.edges.is_empty() {
            // Whole spheres and rings have no edges to measure.
            self.add_faces(file, place, empty(), &[], f64::INFINITY);
            return;
        }
        if !size.is_finite() {
            self.missing += file.faces.len();
            return;
        }
        let mut shell = Shell {
            vertices,
            ..empty()
        };
        let edges: Vec<Vec<usize>> = file
            .edges
            .iter()
            .zip(curves)
            .map(|(edge, (curve, along))| {
                add_edge(&mut shell, edge.vertices, curve, &along, size).unwrap_or_default()
            })
            .collect();
        self.add_faces(file, place, shell, &edges, size);
    }

    /// Add the faces of `file` to `shell`, whose edges `edges` has for every
    /// edge of the file. None means that the edge cannot be used.
    fn add_faces(
        &mut self,
        file: &FileShell,
        place: Matrix4,
        mut shell: Shell,
        edges: &[Vec<usize>],
        size: f64,
    ) {
        for face in &file.faces {
            let surface = face.surface.transformed(place);
            let added = outline(&shell, edges, &face.boundaries).and_then(|boundaries| {
                add_face(&mut shell, &surface, face.orientation, boundaries, size)
            });
            self.missing += usize::from(added.is_none());
        }
        self.shells.push(shell);
    }
}

fn empty() -> Shell {
    Shell {
        vertices: Vec::new(),
        edges: Vec::new(),
        faces: Vec::new(),
    }
}

/// Add an edge between two corners. One that ends where it starts becomes
/// two, so that no loop needs fewer than two points. `None` if the curve does
/// not lead from one corner to the other.
fn add_edge(
    shell: &mut Shell,
    (a, b): (usize, usize),
    mut curve: Curve3D,
    along: &[DVec3; 17],
    size: f64,
) -> Option<Vec<usize>> {
    let (start, end) = (dvec(*shell.vertices.get(a)?), dvec(*shell.vertices.get(b)?));
    let slack = size * ENDS_MEET + ROUNDED.0;
    let meets = start.distance(along[0]) <= slack && end.distance(along[16]) <= slack;
    (meets && along.iter().all(|p| p.is_finite())).then_some(())?;
    let first = shell.edges.len();
    if a != b {
        let curve = own_curve((start, end), &curve, along, size);
        shell.edges.push(Edge {
            vertices: (a, b),
            curve,
        });
        return Some(vec![first]);
    }
    let (t0, t1) = curve.range_tuple();
    let rest = curve.cut((t0 + t1) * 0.5);
    let middle = dvec(rest.front());
    shell.vertices.push(point(middle));
    let new = shell.vertices.len() - 1;
    for (curve, vertices, ends) in [
        (curve, (a, new), (start, middle)),
        (rest, (new, a), (middle, start)),
    ] {
        let curve = own_curve(ends, &curve, &samples(&curve), size);
        shell.edges.push(Edge { vertices, curve });
    }
    Some(vec![first, first + 1])
}

/// The loops of a face in the edges of `shell`. `None` if one of them is not
/// closed.
fn outline(
    shell: &Shell,
    edges: &[Vec<usize>],
    boundaries: &[Vec<EdgeUse>],
) -> Option<Vec<Vec<EdgeUse>>> {
    let mut loops = Vec::with_capacity(boundaries.len());
    for wire in boundaries {
        let mut whole = Vec::with_capacity(wire.len());
        for used in wire {
            let parts = edges.get(used.index).filter(|parts| !parts.is_empty())?;
            let part = |index: &usize| EdgeUse {
                index: *index,
                orientation: used.orientation,
            };
            if used.orientation {
                whole.extend(parts.iter().map(part));
            } else {
                whole.extend(parts.iter().rev().map(part));
            }
        }
        let next = |k: usize| brep::ends(shell, whole[(k + 1) % whole.len()]).0;
        let closed = (0..whole.len()).all(|k| brep::ends(shell, whole[k]).1 == next(k));
        closed.then_some(())?;
        // A single point, such as the tip of a cone, limits nothing.
        if !whole.is_empty() {
            loops.push(whole);
        }
    }
    Some(loops)
}

/// Add a face with the given loops. `None` if there is no way to describe its
/// surface.
fn add_face(
    shell: &mut Shell,
    surface: &alias::Surface,
    orientation: bool,
    mut boundaries: Vec<Vec<EdgeUse>>,
    size: f64,
) -> Option<()> {
    let outline: Vec<DVec3> = boundaries
        .iter()
        .flatten()
        .flat_map(|used| brep::sample(&shell.edges[used.index].curve, 8))
        .collect();
    // `recognize` wants what is allowed for exact surfaces, a tenth of this.
    let shape = match size {
        size if size.is_finite() => recognize(surface, size * ROUNDED.1 * 1.0e7),
        // Nothing but the surface itself says how large it is.
        _ => [1.0e-2, 1.0, 1.0e2, 1.0e4, 1.0e6]
            .into_iter()
            .map(|size| recognize(surface, size))
            .find(|shape| *shape != Shape::Free)?,
    };
    if matches!(shape, Shape::Sphere { .. }) {
        // Some programs draw a line from pole to pole. Without it a sphere
        // needs no more than the loops that cut something off.
        boundaries = without_seams(shell, boundaries);
    }
    if boundaries.is_empty() {
        return add_whole(shell, shape, orientation);
    }
    let surface = own_surface(surface, shape, &outline, size)?;
    shell.faces.push(Face {
        boundaries,
        orientation,
        surface,
    });
    Some(())
}

/// Loops without the edges they use in both directions.
fn without_seams(shell: &Shell, boundaries: Vec<Vec<EdgeUse>>) -> Vec<Vec<EdgeUse>> {
    let mut balance: HashMap<usize, i32> = HashMap::new();
    for used in boundaries.iter().flatten() {
        *balance.entry(used.index).or_default() += if used.orientation { 1 } else { -1 };
    }
    if balance.values().all(|count| *count != 0) {
        return boundaries;
    }
    let limits: Vec<EdgeUse> = boundaries
        .iter()
        .flatten()
        .filter(|used| balance[&used.index] != 0)
        .copied()
        .collect();
    brep::loops(shell, &limits).unwrap_or(boundaries)
}

/// Add a whole sphere or ring, which files describe without any edge.
fn add_whole(shell: &mut Shell, shape: Shape, orientation: bool) -> Option<()> {
    let half = |shell: &mut Shell, a: usize, b: usize, through: DVec3| {
        let (from, to) = (dvec(shell.vertices[a]), dvec(shell.vertices[b]));
        shell.edges.push(Edge {
            vertices: (a, b),
            curve: arc_curve(from, to, through),
        });
        shell.edges.len() - 1
    };
    let corner = |shell: &mut Shell, p: DVec3| {
        shell.vertices.push(point(p));
        shell.vertices.len() - 1
    };
    let forward = |index: usize| EdgeUse {
        index,
        orientation: true,
    };
    let backward = |index: usize| EdgeUse {
        index,
        orientation: false,
    };
    let add = |shell: &mut Shell, boundary: Vec<EdgeUse>, probe: DVec3, size: f64| {
        shell.faces.push(Face {
            boundaries: vec![boundary],
            orientation,
            surface: shape.surface(probe, size)?,
        });
        Some(())
    };
    match shape {
        Shape::Sphere { c, r, sign } => {
            let (x, y, z) = (DVec3::X * r, DVec3::Y * r, DVec3::Z * r);
            let (a, b) = (corner(shell, c + x), corner(shell, c - x));
            let (there, back) = (half(shell, a, b, c + y), half(shell, b, a, c - y));
            let (above, below) = (
                vec![forward(there), forward(back)],
                vec![backward(back), backward(there)],
            );
            let (above, below) = if sign > 0.0 {
                (above, below)
            } else {
                (below, above)
            };
            add(shell, above, c + z, r)?;
            add(shell, below, c - z, r)
        }
        Shape::Torus {
            o,
            a,
            major,
            minor,
            sign,
        } if major > minor => {
            let x = a.any_orthonormal_vector();
            let y = a.cross(x);
            let start = corner(shell, o + x * (major + minor));
            let far = corner(shell, o - x * (major + minor));
            let near = corner(shell, o + x * (major - minor));
            let around = [
                half(shell, start, far, o + y * (major + minor)),
                half(shell, far, start, o - y * (major + minor)),
            ];
            let tube = [
                half(shell, start, near, o + x * major + a * minor),
                half(shell, near, start, o + x * major - a * minor),
            ];
            let ahead = |edges: [usize; 2]| edges.map(forward);
            let behind = |[first, second]: [usize; 2]| [second, first].map(backward);
            let (first, last) = if sign > 0.0 {
                (ahead(around), behind(around))
            } else {
                (behind(around), ahead(around))
            };
            let boundary = [first, ahead(tube), last, behind(tube)].concat();
            add(shell, boundary, o + x * (major + minor), major + minor)
        }
        _ => None,
    }
}

fn samples(curve: &Curve3D) -> [DVec3; 17] {
    let (t0, t1) = curve.range_tuple();
    std::array::from_fn(|k| dvec(curve.subs(t0 + (t1 - t0) * k as f64 / 16.0)))
}

/// A curve between two points, exact if it is a line, an arc or part of an
/// ellipse.
fn own_curve((a, b): (DVec3, DVec3), curve: &Curve3D, along: &[DVec3; 17], size: f64) -> Curve {
    // Small curves of a large body need to be told from lines as well.
    let reach = along.iter().map(|p| p.distance(a)).fold(0.0, f64::max);
    let tolerance = ROUNDED.0 + (reach * 1.0e-5).min(size * ROUNDED.1);
    match recognize_samples(along, tolerance) {
        CurveShape::Line => return line_curve(a, b),
        CurveShape::Arc(_) if a.distance(b) > tolerance => return arc_curve(a, b, along[8]),
        _ => {}
    }
    match curve {
        Curve3D::Line(line) => Curve::Line(*line),
        Curve3D::BSplineCurve(spline) => Curve::BSplineCurve(spline.clone()),
        Curve3D::NurbsCurve(spline) => Curve::NurbsCurve(spline.clone()),
        Curve3D::Conic(Conic3D::Ellipse(ellipse)) => ellipse_curve(ellipse),
        Curve3D::Polyline(line) if line.len() > 1 => {
            polyline_curve(&line.iter().map(|p| dvec(*p)).collect::<Vec<_>>())
        }
        _ => {
            // Parabolas, hyperbolas and curves drawn on a surface.
            let (t0, t1) = curve.range_tuple();
            let at = |k: u32| dvec(curve.subs(t0 + (t1 - t0) * f64::from(k) / 512.0));
            polyline_curve(&(0..=512).map(at).collect::<Vec<_>>())
        }
    }
}

/// An ellipse, or part of one, as a rational spline of quarters or less.
fn ellipse_curve(ellipse: &alias::Ellipse<Point3, Matrix4>) -> Curve {
    let (mut from, mut to) = ellipse.entity().range_tuple();
    if !ellipse.orientation() {
        std::mem::swap(&mut from, &mut to);
    }
    let parts = ((to - from).abs() / FRAC_PI_2 - 1.0e-9).ceil().max(1.0) as usize;
    let half = (to - from) / (2 * parts) as f64;
    let points = (0..=2 * parts).map(|k| {
        let (sin, cos) = (from + half * k as f64).sin_cos();
        // Where the tangents at both ends of a part meet.
        let weight = if k % 2 == 1 { half.cos() } else { 1.0 };
        let p = Point3::new(cos / weight, sin / weight, 0.0);
        let p = ellipse.transform().transform_point(p);
        Vector4::new(p.x * weight, p.y * weight, p.z * weight, weight)
    });
    let last = parts as f64;
    let knots = [0.0]
        .into_iter()
        .chain((0..=parts).flat_map(|k| [k as f64; 2]))
        .chain([last])
        .collect::<Vec<f64>>();
    let spline = BSplineCurve::new(KnotVec::from(knots), points.collect());
    Curve::NurbsCurve(NurbsCurve::new(spline))
}

/// The surface of a face with the given outline, facing the same way.
fn own_surface(
    surface: &alias::Surface,
    shape: Shape,
    outline: &[DVec3],
    size: f64,
) -> Option<Surface> {
    let middle = outline.iter().sum::<DVec3>() / outline.len() as f64;
    let near = |p: DVec3| Some(p - shape.distance(p).map(|(d, n)| n * d)?);
    // On an axis or at a centre every direction is as good as another.
    let exact = [middle]
        .iter()
        .chain(outline)
        .find_map(|p| shape.surface(near(*p)?, size.max(1.0e-3)));
    if exact.is_some() {
        return exact;
    }
    match surface {
        alias::Surface::BSplineSurface(spline) => Some(Surface::BSplineSurface((**spline).clone())),
        alias::Surface::NurbsSurface(spline) => Some(Surface::NurbsSurface((**spline).clone())),
        // These have a shape unless their numbers make no sense.
        alias::Surface::ElementarySurface(_) => None,
        alias::Surface::SweptCurve(swept) => match &**swept {
            alias::SweptCurve::RevolutedCurve(turned) => {
                let curve = free_curve(turned.entity().entity_curve(), size)?;
                let turned = turned.map_ref(|turned| {
                    RevolutedCurve::by_revolution(curve, turned.origin(), turned.axis())
                });
                Some(Surface::RevolutedCurve(turned))
            }
            alias::SweptCurve::ExtrudedCurve(swept) => extruded(
                &free_curve(swept.entity_curve(), size)?,
                swept.extruding_vector(),
                outline,
            ),
        },
    }
}

/// A curve that sweeps out a surface.
fn free_curve(curve: &Curve3D, size: f64) -> Option<Curve> {
    let along = samples(curve);
    let finite = along.iter().all(|p| p.is_finite());
    finite.then(|| own_curve((along[0], along[16]), curve, &along, size))
}

/// A curve swept along a direction as a spline that covers the outline. The
/// surface in the file goes on for ever.
fn extruded(curve: &Curve, along: Vector3, outline: &[DVec3]) -> Option<Surface> {
    let direction = dvec_v(along);
    let unit = direction.length_squared();
    let range = |points: &[DVec3]| {
        points
            .iter()
            .map(|p| p.dot(direction) / unit)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), t| {
                (low.min(t), high.max(t))
            })
    };
    let (face, base) = (range(outline), range(&brep::sample(curve, 32)));
    // A little more than the face needs, so that its edges are inside.
    let (low, high) = (face.0 - base.1, face.1 - base.0);
    let more = (high - low) * 1.0e-3;
    if !(more > 0.0 && more.is_finite()) {
        return None;
    }
    let moved = |t: f64| {
        curve
            .transformed(Matrix4::from_translation(along * t))
            .lift_up()
    };
    let spline = BSplineSurface::homotopy(moved(low - more), moved(high + more));
    Some(Surface::NurbsSurface(NurbsSurface::new(spline)))
}
