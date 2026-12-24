//! truck's curves and surfaces, with the searches booleans need most replaced
//! by formulas.
//!
//! To trace where two faces meet, truck-shapeops asks both surfaces for the
//! parameters nearest to a point, thousands of times per face. truck-modeling
//! answers that for a revolved surface by evaluating 10,000 points of it, and
//! for a spline 2,500: over nine tenths of the time a drilled hole took. The
//! walls of holes, pins, countersinks and rounded corners are straight lines
//! turned around an axis, on which the nearest point is a projection. Other
//! surfaces keep the points they were asked to compare with.
use crate::analytic::{
    CurveShape, Shape, arc_curve, line_curve, recognize, recognize_curve, recognize_samples, settle,
};
use crate::geom::{Bounds, dvec, dvec_v, point, vector};
use glam::{DVec2, DVec3};
use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::sync::{Arc, OnceLock};
use truck_modeling::{
    BoundedCurve, Curve, Cut, D1, D2, EdgeID, Face, IntersectionCurve, Invertible, Leader,
    ParameterDivision1D, ParameterDivision2D, ParameterRange, ParametricCurve, ParametricSurface,
    ParametricSurface3D, Point3, PolylineCurve, SPHint1D, SPHint2D, SearchNearestParameter,
    SearchParameter, Solid, Surface, Tolerance, Transform, Vector3, Vertex, VertexID, algo,
};

/// How closely truck solves for points on two surfaces at once, with some
/// room for the curves fitted through them, in millimetres.
const TRACED: f64 = 4.0e-6;

/// How many steps across a surface the search for a starting point takes.
const STEPS: usize = 50;

pub(crate) type TraceSolid = truck_topology::Solid<Point3, TraceCurve, TraceSurface>;
pub(crate) type Crossing = IntersectionCurve<Leader, TraceSurface>;

/// A separate copy of a solid for truck-shapeops to work on.
pub(crate) fn traceable(solid: &Solid) -> TraceSolid {
    solid.mapped(
        |p| *p,
        |curve| TraceCurve::from(curve),
        |surface| TraceSurface::from(surface),
    )
}

/// The result of an operation in truck's own types. Intersections are
/// replaced by the lines and circles they are, as far as they are: nearly all
/// cuts between flat, drilled and turned faces give those, and every later
/// step is faster and more reliable with them. Edges stay shared.
pub(crate) fn traced(solid: &TraceSolid) -> Solid {
    let result = solid.mapped(
        |p| *p,
        |curve| match curve {
            TraceCurve::Given(curve) => curve.clone(),
            TraceCurve::Crossing(crossing) => exact_curve(crossing).unwrap_or_else(|| {
                let surface = |s: &TraceSurface| Box::new(s.surface.clone());
                Curve::IntersectionCurve(IntersectionCurve::new_unchecked(
                    surface(crossing.surface0()),
                    surface(crossing.surface1()),
                    crossing.leader().clone(),
                    crossing.tolerance(),
                ))
            }),
        },
        |surface| surface.surface.clone(),
    );
    sharpen(solid, &result);
    result
}

/// Move the new corners of a result to where their faces meet exactly, with
/// the lines and arcs that end there. truck takes any point less than a
/// millionth of a millimetre away. The arcs through such points stray a
/// little more, and the next cut then finds that they are not on their faces,
/// which happens about every other time on parts of several metres.
fn sharpen(solid: &TraceSolid, result: &Solid) {
    let crossed = |edge: &truck_topology::Edge<Point3, TraceCurve>| {
        matches!(edge.curve(), TraceCurve::Crossing(_))
    };
    let mut corners: HashMap<VertexID, (Vertex, Vec<usize>)> = HashMap::new();
    let mut edges: HashMap<EdgeID, Vec<usize>> = HashMap::new();
    // Both solids list their edges in the same order.
    for (_, edge) in solid
        .edge_iter()
        .zip(result.edge_iter())
        .filter(|(edge, _)| crossed(edge))
    {
        for vertex in [edge.absolute_front(), edge.absolute_back()] {
            let entry = (vertex.clone(), Vec::new());
            corners.entry(vertex.id()).or_insert(entry);
        }
        edges.entry(edge.id()).or_default();
    }
    let faces: Vec<Face> = result.face_iter().cloned().collect();
    let mut bounds = Bounds::empty();
    for (index, face) in faces.iter().enumerate() {
        for edge in face.edge_iter() {
            bounds.add(dvec(edge.front().point()));
            if let Some(beside) = edges.get_mut(&edge.id()) {
                beside.push(index);
            }
            if let Some((_, around)) = corners.get_mut(&edge.front().id()) {
                around.push(index);
            }
        }
    }
    let size = bounds.diagonal();
    let mut shapes: Vec<Option<Shape>> = vec![None; faces.len()];
    let mut settled = |p: Point3, on: &[usize]| {
        let on: Vec<(Shape, f64)> = on
            .iter()
            .map(|index| {
                let shape = &mut shapes[*index];
                (
                    *shape.get_or_insert_with(|| recognize(&faces[*index].surface(), size)),
                    0.0,
                )
            })
            .collect();
        let exact = settle(dvec(p), &on)?;
        (exact.distance(dvec(p)) <= TRACED).then_some(exact)
    };
    let mut moved = HashSet::new();
    for (id, (vertex, around)) in &corners {
        if let Some(exact) = settled(vertex.point(), around) {
            vertex.set_point(point(exact));
            moved.insert(*id);
        }
    }
    for edge in faces.iter().flat_map(Face::edge_iter) {
        let ends = [edge.absolute_front(), edge.absolute_back()];
        let beside = edges.remove(&edge.id());
        if beside.is_none() && !ends.iter().any(|vertex| moved.contains(&vertex.id())) {
            continue;
        }
        let [a, b] = ends.map(|vertex| dvec(vertex.point()));
        let curve = edge.curve();
        match curve {
            Curve::Line(_) => edge.set_curve(line_curve(a, b)),
            Curve::NurbsCurve(_) if a.distance(b) > TRACED => {
                let (t0, t1) = curve.range_tuple();
                let middle = curve.subs((t0 + t1) * 0.5);
                let middle = beside
                    .and_then(|beside| settled(middle, &beside))
                    .unwrap_or(dvec(middle));
                if let CurveShape::Arc(_) = recognize_curve(&curve, TRACED) {
                    edge.set_curve(arc_curve(a, b, middle));
                }
            }
            _ => {}
        }
    }
}

/// The line or circular arc a traced intersection is, if it is one.
pub(crate) fn exact_curve(crossing: &Crossing) -> Option<Curve> {
    let (t0, t1) = crossing.leader().range_tuple();
    let mut samples = [DVec3::ZERO; 17];
    for (k, sample) in samples.iter_mut().enumerate() {
        let (p, _, _) = crossing.search_triple(t0 + (t1 - t0) * k as f64 / 16.0)?;
        *sample = dvec(p);
    }
    let (start, middle, end) = (samples[0], samples[8], samples[16]);
    if start.distance(end) <= TRACED {
        return None;
    }
    match recognize_samples(&samples, TRACED) {
        CurveShape::Line => Some(line_curve(start, end)),
        CurveShape::Arc(_) => Some(arc_curve(start, end, middle)),
        CurveShape::Free => None,
    }
}

/// An intersection whose points are quick to find.
pub(crate) fn crossing(curve: &IntersectionCurve<Leader, Surface>) -> Crossing {
    IntersectionCurve::new_unchecked(
        Box::new(TraceSurface::from(curve.surface0())),
        Box::new(TraceSurface::from(curve.surface1())),
        curve.leader().clone(),
        curve.tolerance(),
    )
}

// ---------------------------------------------------------------------------
// Curves
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) enum TraceCurve {
    Given(Curve),
    Crossing(Crossing),
}

impl From<&Curve> for TraceCurve {
    fn from(curve: &Curve) -> Self {
        match curve {
            Curve::IntersectionCurve(curve) => Self::Crossing(crossing(curve)),
            curve => Self::Given(curve.clone()),
        }
    }
}

impl From<IntersectionCurve<PolylineCurve<Point3>, TraceSurface>> for TraceCurve {
    fn from(curve: IntersectionCurve<PolylineCurve<Point3>, TraceSurface>) -> Self {
        Self::Crossing(curve.change_leader(Leader::Polyline))
    }
}

macro_rules! either {
    ($curve:expr, $inner:ident => $value:expr) => {
        match $curve {
            Self::Given($inner) => $value,
            Self::Crossing($inner) => $value,
        }
    };
}

// truck stops the program where it cannot solve for a point of an
// intersection, which in a browser is the end of the page. The guide is close
// enough there for the operation to go on and be refused or tried again.
impl ParametricCurve for TraceCurve {
    type Point = Point3;
    type Vector = Vector3;
    fn subs(&self, t: f64) -> Point3 {
        match self {
            Self::Given(curve) => curve.subs(t),
            Self::Crossing(curve) => match curve.search_triple(t) {
                Some((p, _, _)) => p,
                None => curve.leader().subs(t),
            },
        }
    }
    fn der(&self, t: f64) -> Vector3 {
        let curve = match self {
            Self::Given(curve) => return curve.der(t),
            Self::Crossing(curve) => curve,
        };
        let guide = curve.leader().der(t);
        let Some((_, p, q)) = curve.search_triple(t) else {
            return guide;
        };
        let (n, m) = (
            curve.surface0().normal(p.x, p.y),
            curve.surface1().normal(q.x, q.y),
        );
        let along = dvec_v(n).cross(dvec_v(m)).normalize_or_zero();
        let guide_length = dvec_v(guide).dot(along);
        if guide_length.abs() < 1.0e-9 {
            return guide;
        }
        vector(along * (dvec_v(guide).length_squared() / guide_length))
    }
    fn der2(&self, t: f64) -> Vector3 {
        match self {
            Self::Given(curve) => curve.der2(t),
            Self::Crossing(curve) => curve.leader().der2(t),
        }
    }
    fn parameter_range(&self) -> ParameterRange {
        either!(self, curve => curve.parameter_range())
    }
    fn period(&self) -> Option<f64> {
        either!(self, curve => curve.period())
    }
}

impl BoundedCurve for TraceCurve {}

impl ParameterDivision1D for TraceCurve {
    type Point = Point3;
    fn parameter_division(&self, range: (f64, f64), tol: f64) -> (Vec<f64>, Vec<Point3>) {
        match self {
            Self::Given(curve) => curve.parameter_division(range, tol),
            Self::Crossing(_) => {
                let at = |t: f64| (t, dvec(self.subs(t)));
                let (from, to) = (at(range.0), at(range.1));
                let mut places = vec![from];
                halve(&at, from, to, tol, 12, &mut places);
                places.push(to);
                places.into_iter().map(|(t, p)| (t, point(p))).unzip()
            }
        }
    }
}

/// Places between two others on a curve, close enough together that lines
/// between them are within `tol` of it. The depth is limited because points
/// jump where two surfaces touch.
fn halve(
    at: &impl Fn(f64) -> (f64, DVec3),
    from: (f64, DVec3),
    to: (f64, DVec3),
    tol: f64,
    depth: usize,
    places: &mut Vec<(f64, DVec3)>,
) {
    let along = to.1 - from.1;
    let strays = |k: f64| {
        let off = at(from.0 + (to.0 - from.0) * k).1 - from.1;
        let part = off.dot(along) / along.length_squared().max(f64::MIN_POSITIVE);
        (off - along * part.clamp(0.0, 1.0)).length() > tol
    };
    if depth > 0 && (strays(0.35) || strays(0.6)) {
        let middle = at((from.0 + to.0) * 0.5);
        halve(at, from, middle, tol, depth - 1, places);
        places.push(middle);
        halve(at, middle, to, tol, depth - 1, places);
    }
}

impl Cut for TraceCurve {
    fn cut(&mut self, t: f64) -> Self {
        match self {
            Self::Given(curve) => Self::Given(curve.cut(t)),
            Self::Crossing(curve) => Self::Crossing(curve.cut(t)),
        }
    }
}

impl Invertible for TraceCurve {
    fn invert(&mut self) {
        either!(self, curve => curve.invert());
    }
}

impl SearchParameter<D1> for TraceCurve {
    type Point = Point3;
    fn search_parameter<H: Into<SPHint1D>>(
        &self,
        point: Point3,
        hint: H,
        trials: usize,
    ) -> Option<f64> {
        match self {
            Self::Given(curve) => curve.search_parameter(point, hint, trials),
            Self::Crossing(curve) => {
                let t = curve.search_nearest_parameter(point, hint, trials)?;
                self.subs(t).near(&point).then_some(t)
            }
        }
    }
}

impl SearchNearestParameter<D1> for TraceCurve {
    type Point = Point3;
    fn search_nearest_parameter<H: Into<SPHint1D>>(
        &self,
        point: Point3,
        hint: H,
        trials: usize,
    ) -> Option<f64> {
        either!(self, curve => curve.search_nearest_parameter(point, hint, trials))
    }
}

// ---------------------------------------------------------------------------
// Surfaces
// ---------------------------------------------------------------------------

/// A point of a surface and its parameters.
type Start = (Point3, (f64, f64));

#[derive(Clone, Debug)]
pub(crate) struct TraceSurface {
    surface: Surface,
    turned: Option<TurnedLine>,
    /// Points all over the surface and their parameters, once needed.
    starts: Arc<OnceLock<Vec<Start>>>,
}

impl From<&Surface> for TraceSurface {
    fn from(surface: &Surface) -> Self {
        Self {
            surface: surface.clone(),
            turned: TurnedLine::new(surface),
            starts: Arc::default(),
        }
    }
}

impl TraceSurface {
    /// Parameters to start a search for the point nearest to `p` from.
    fn start(&self, p: Point3) -> Option<(f64, f64)> {
        let starts = self.starts.get_or_init(|| {
            let (Some((u0, u1)), Some((v0, v1))) = self.surface.try_range_tuple() else {
                return Vec::new();
            };
            let at = |low: f64, high: f64, k: usize| low + (high - low) * k as f64 / STEPS as f64;
            (0..=STEPS)
                .flat_map(|i| (0..=STEPS).map(move |j| (at(u0, u1, i), at(v0, v1, j))))
                .map(|(u, v)| (self.surface.subs(u, v), (u, v)))
                .collect()
        });
        let far = |q: &Point3| dvec(*q).distance_squared(dvec(p));
        starts
            .iter()
            .min_by(|(q, _), (r, _)| far(q).total_cmp(&far(r)))
            .map(|(_, start)| *start)
    }
}

impl ParametricSurface for TraceSurface {
    type Point = Point3;
    type Vector = Vector3;
    fn subs(&self, u: f64, v: f64) -> Point3 {
        match &self.turned {
            Some(turned) => point(turned.at(turned.order(u, v))),
            None => self.surface.subs(u, v),
        }
    }
    fn uder(&self, u: f64, v: f64) -> Vector3 {
        match &self.turned {
            Some(turned) => vector(turned.along(turned.order(u, v), !turned.swapped)),
            None => self.surface.uder(u, v),
        }
    }
    fn vder(&self, u: f64, v: f64) -> Vector3 {
        match &self.turned {
            Some(turned) => vector(turned.along(turned.order(u, v), turned.swapped)),
            None => self.surface.vder(u, v),
        }
    }
    fn uuder(&self, u: f64, v: f64) -> Vector3 {
        self.surface.uuder(u, v)
    }
    fn uvder(&self, u: f64, v: f64) -> Vector3 {
        self.surface.uvder(u, v)
    }
    fn vvder(&self, u: f64, v: f64) -> Vector3 {
        self.surface.vvder(u, v)
    }
    fn parameter_range(&self) -> (ParameterRange, ParameterRange) {
        self.surface.parameter_range()
    }
    fn u_period(&self) -> Option<f64> {
        self.surface.u_period()
    }
    fn v_period(&self) -> Option<f64> {
        self.surface.v_period()
    }
}

impl ParametricSurface3D for TraceSurface {
    fn normal(&self, u: f64, v: f64) -> Vector3 {
        match &self.turned {
            Some(turned) => vector(turned.normal(turned.order(u, v).1)),
            None => self.surface.normal(u, v),
        }
    }
}

impl ParameterDivision2D for TraceSurface {
    fn parameter_division(
        &self,
        range: ((f64, f64), (f64, f64)),
        tol: f64,
    ) -> (Vec<f64>, Vec<f64>) {
        self.surface.parameter_division(range, tol)
    }
}

impl Invertible for TraceSurface {
    fn invert(&mut self) {
        self.surface.invert();
        *self = Self::from(&self.surface);
    }
}

impl SearchParameter<D2> for TraceSurface {
    type Point = Point3;
    fn search_parameter<H: Into<SPHint2D>>(
        &self,
        point: Point3,
        hint: H,
        trials: usize,
    ) -> Option<(f64, f64)> {
        match &self.turned {
            Some(turned) => {
                let (u, v) = turned.nearest(dvec(point));
                self.subs(u, v).near(&point).then_some((u, v))
            }
            None => self.surface.search_parameter(point, hint, trials),
        }
    }
}

impl SearchNearestParameter<D2> for TraceSurface {
    type Point = Point3;
    fn search_nearest_parameter<H: Into<SPHint2D>>(
        &self,
        point: Point3,
        hint: H,
        trials: usize,
    ) -> Option<(f64, f64)> {
        if let Some(turned) = &self.turned {
            return Some(turned.nearest(dvec(point)));
        }
        let hint = hint.into();
        if hint != SPHint2D::None || matches!(self.surface, Surface::Plane(_)) {
            return self.surface.search_nearest_parameter(point, hint, trials);
        }
        self.start(point)
            .and_then(|start| {
                algo::surface::search_nearest_parameter(&self.surface, point, start, trials)
            })
            // Its finer raster may still find a start from which this ends.
            .or_else(|| self.surface.search_nearest_parameter(point, hint, trials))
    }
}

/// A straight line turned around an axis: a cylinder or a cone.
#[derive(Clone, Copy, Debug)]
struct TurnedLine {
    o: DVec3,
    a: DVec3,
    /// Away from the axis without a turn and after a quarter of one.
    x: DVec3,
    y: DVec3,
    /// Height along the axis and radius at parameter zero of the line, and
    /// how they grow with it.
    start: DVec2,
    growth: DVec2,
    /// Which way truck's normal points, 1 or -1.
    side: f64,
    /// Whether the turn is the first parameter instead of the second.
    swapped: bool,
}

impl TurnedLine {
    fn new(surface: &Surface) -> Option<Self> {
        let Surface::RevolutedCurve(revolved) = surface else {
            return None;
        };
        let place = revolved.transform();
        let o = dvec(place.transform_point(revolved.entity().origin()));
        let a = dvec_v(place.transform_vector(revolved.entity().axis())).try_normalize()?;
        let (t0, t1) = revolved.entity().entity_curve().range_tuple();
        let mut turned = Self {
            o,
            a,
            x: DVec3::ZERO,
            y: DVec3::ZERO,
            start: DVec2::ZERO,
            growth: DVec2::ZERO,
            side: 1.0,
            swapped: !revolved.orientation(),
        };
        let at = |t: f64, turn: f64| {
            let (u, v) = turned.order(t, turn);
            dvec(surface.subs(u, v))
        };
        let read =
            |p: DVec3| DVec2::new((p - o).dot(a), (p - o).reject_from_normalized(a).length());
        let (from, to) = (read(at(t0, 0.0)), read(at(t1, 0.0)));
        let wide = if from.y > to.y { t0 } else { t1 };
        let aside = |turn: f64| {
            (at(wide, turn) - o)
                .reject_from_normalized(a)
                .try_normalize()
        };
        let (x, y) = (aside(0.0)?, a.cross(aside(0.0)?));
        let y = if y.dot(aside(FRAC_PI_2)?) < 0.0 {
            -y
        } else {
            y
        };
        turned.growth = (to - from) / (t1 - t0);
        turned.start = from - turned.growth * t0;
        (turned.x, turned.y) = (x, y);
        // Lines askew to the axis and bent ones end up elsewhere.
        let size = from.distance(to) + from.y.max(to.y);
        let straight = [0.0, 0.3, 0.65, 1.0].iter().all(|k| {
            [0.4, 2.9, 5.0].iter().all(|turn| {
                let t = t0 + (t1 - t0) * k;
                let (u, v) = turned.order(t, *turn);
                turned.at((t, *turn)).distance(dvec(surface.subs(u, v))) <= size * 1.0e-9
            })
        });
        straight.then_some(())?;
        let (u, v) = turned.order((t0 + t1) * 0.5, 1.0);
        if dvec_v(surface.normal(u, v)).dot(turned.normal(1.0)) < 0.0 {
            turned.side = -1.0;
        }
        Some(turned)
    }

    /// Surface parameters as line parameter and turn, or the other way round.
    fn order(&self, u: f64, v: f64) -> (f64, f64) {
        if self.swapped { (v, u) } else { (u, v) }
    }

    fn away(&self, turn: f64) -> DVec3 {
        let (sin, cos) = turn.sin_cos();
        self.x * cos + self.y * sin
    }

    fn at(&self, (t, turn): (f64, f64)) -> DVec3 {
        let ring = self.start + self.growth * t;
        self.o + self.a * ring.x + self.away(turn) * ring.y
    }

    /// The derivative by the line's parameter or by the turn.
    fn along(&self, (t, turn): (f64, f64), line: bool) -> DVec3 {
        if line {
            self.a * self.growth.x + self.away(turn) * self.growth.y
        } else {
            self.away(turn + FRAC_PI_2) * (self.start.y + self.growth.y * t)
        }
    }

    fn normal(&self, turn: f64) -> DVec3 {
        let line = self.along((0.0, turn), true);
        line.cross(self.away(turn + FRAC_PI_2)).normalize() * self.side
    }

    /// Surface parameters of the point nearest to `p`, turns from 0 to 2π.
    fn nearest(&self, p: DVec3) -> (f64, f64) {
        let q = p - self.o;
        let h = q.dot(self.a);
        let aside = q - self.a * h;
        let ring = DVec2::new(h, aside.length());
        let t = (ring - self.start).dot(self.growth) / self.growth.length_squared();
        let turn = aside.dot(self.y).atan2(aside.dot(self.x)).rem_euclid(TAU);
        self.order(t, turn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::{Body, box_body, cone_body, cylinder_body, sphere_body, torus_body};
    use crate::boolean::transform_body;
    use glam::{DMat4, DQuat, EulerRot};

    fn faces(body: &Body) -> Vec<Surface> {
        let solid = body.as_solid().unwrap();
        solid.face_iter().map(|face| face.surface()).collect()
    }

    /// Points around a body, on it and away from it.
    fn probes(body: &Body) -> Vec<DVec3> {
        let bounds = body.trimesh(body.size() * 0.01).unwrap().bounds();
        let (low, span) = (bounds.min, bounds.max - bounds.min);
        (0..12)
            .map(|k| {
                let k = k as f64;
                let place = DVec3::new(k * 0.618, k * 0.755, k * 0.57).fract();
                low + span * (place * 1.2 - 0.1)
            })
            .collect()
    }

    #[test]
    fn formulas_agree_with_truck_wherever_a_surface_is() {
        let turn = DMat4::from_rotation_translation(
            DQuat::from_euler(EulerRot::XYZ, 0.7, -0.4, 2.1),
            DVec3::new(130.0, -45.0, 12.0),
        );
        let mirror = DMat4::from_scale(DVec3::new(-1.0, 1.0, 1.0));
        let bodies = [
            (box_body(DVec3::new(3.0, 4.0, 5.0)).unwrap(), false),
            (cylinder_body(2.0, 9.0).unwrap(), true),
            (cone_body(4.0, 1.5, 6.0).unwrap(), true),
            (sphere_body(3.0).unwrap(), false),
            (torus_body(6.0, 2.0).unwrap(), false),
        ];
        for (body, straight) in bodies {
            for m in [DMat4::IDENTITY, turn, mirror, turn * mirror] {
                let body = transform_body(&body, m).unwrap();
                let (probes, size) = (probes(&body), body.size());
                for surface in faces(&body) {
                    for surface in [surface.inverse(), surface] {
                        let traced = TraceSurface::from(&surface);
                        let flat = matches!(surface, Surface::Plane(_));
                        assert_eq!(traced.turned.is_some(), straight && !flat);
                        for p in &probes {
                            let at = traced.search_nearest_parameter(point(*p), None, 10);
                            let truck = surface.search_nearest_parameter(point(*p), None, 10);
                            // From some places Newton's method runs away.
                            let Some((s, t)) = truck else { continue };
                            let (u, v) = at.unwrap();
                            let (q, r) = (dvec(traced.subs(u, v)), dvec(surface.subs(s, t)));
                            // Newton's method may end on the far side or
                            // short of the point; the formulas never do.
                            let slack = if straight { 1.0e-6 } else { 1.0e-3 };
                            assert!(
                                p.distance(q) <= p.distance(r) + size * slack,
                                "{q} is farther from {p} than {r}"
                            );
                            assert!(q.distance(dvec(surface.subs(u, v))) < size * 1.0e-9);
                            for (ours, theirs) in [
                                (traced.normal(u, v), surface.normal(u, v)),
                                (traced.uder(u, v), surface.uder(u, v)),
                                (traced.vder(u, v), surface.vder(u, v)),
                            ] {
                                assert!(
                                    dvec_v(ours).distance(dvec_v(theirs)) < size * 1.0e-6,
                                    "{ours:?} {theirs:?}"
                                );
                            }
                            let on = traced.search_parameter(point(q), None, 10);
                            assert!(on.is_some(), "a point of the surface was not found");
                        }
                    }
                }
            }
        }
    }
}
