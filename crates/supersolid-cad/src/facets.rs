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
//! Straight pieces can cross where the curves they stand for come close to
//! each other, such as the rims of two holes that nearly touch. The edges of
//! such a face are divided more finely until they no longer do. Curves that
//! really cross by less than the kernel sees never stop, so such a face gets
//! corners where they do, and a tiny fold. truck's own tessellator takes over
//! for a single face that cannot be laid flat, between the same points. What
//! is still open after all that is counted, so that it can be reported.
use crate::KernelError;
use crate::analytic::{CurveShape, Shape, recognize, recognize_curve};
use crate::body::{Body, Geometry, guard};
use crate::brep::{self, EdgeUse, Face, Shell};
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
use truck_polymesh::{PolygonMesh, PolylineCurve};
use truck_topology::compress::{CompressedEdge, CompressedFace, CompressedShell};

/// Closer than this, in millimetres, points of a mesh are of no use.
const LEAST_CHORD: f64 = 2.0e-6;
/// How often the edges of a face are divided more finely when their straight
/// pieces cross. 32 times as many points tell curves apart that are a
/// thousandth of the first distance from each other.
const ROUNDS: i32 = 5;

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

    /// Twice as many points on curves for every round.
    fn finer(self, rounds: i32) -> Self {
        Self {
            chord: (self.chord * 0.25_f64.powi(rounds)).max(LEAST_CHORD),
            angle: self.angle * 0.5_f64.powi(rounds),
        }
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
    /// Edges of triangles without a neighbour on the other side.
    pub open: usize,
}

impl Facets {
    pub fn new(body: &Body, detail: Detail) -> Result<Self, KernelError> {
        let detail = Detail {
            chord: detail.chord.max(LEAST_CHORD),
            ..detail
        };
        let size = body.size();
        match &body.geometry {
            Geometry::Solid(solid) => {
                let direct = guard(|| {
                    let mut facets = Self::default();
                    for shell in solid.boundaries() {
                        facets.add_shell(&shell.compress(), detail, size);
                    }
                    Ok(facets)
                });
                let whole = |facets: &Self| (facets.missing, facets.open);
                match direct {
                    Ok(facets) if whole(&facets) == (0, 0) => Ok(facets),
                    direct => match (direct, Self::by_truck_solid(solid, detail, size)) {
                        (Ok(ours), Ok(other)) if whole(&ours) <= whole(&other) => Ok(ours),
                        (Ok(ours), Err(_)) => Ok(ours),
                        (_, other) => other,
                    },
                }
            }
            Geometry::Step(imported) => guard(|| {
                let mut facets = Self::default();
                for shell in &imported.shells {
                    facets.add_shell(shell, detail, size);
                }
                facets.missing += imported.missing;
                Ok(facets)
            }),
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

    /// Make points that `key` cannot tell apart one point.
    pub fn merge_points<K: Eq + std::hash::Hash>(&mut self, key: impl Fn(DVec3) -> K) {
        let mut first = HashMap::with_capacity(self.points.len());
        let merged: Vec<u32> = (0_u32..)
            .zip(&self.points)
            .map(|(index, p)| *first.entry(key(*p)).or_insert(index))
            .collect();
        self.replace_points(&merged);
    }

    /// Use another point, given by its index, in place of every point.
    /// Triangles without three different corners disappear, which leaves no
    /// gap.
    pub fn replace_points(&mut self, merged: &[u32]) {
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

    /// Divide every face of a shell.
    fn add_shell(&mut self, shell: &Shell, detail: Detail, size: f64) {
        let shapes = brep::face_shapes(shell, size);
        let uses = brep::edge_faces(shell);
        // A line and an arc can make a whole loop. It needs a third point.
        let mut least = vec![1; shell.edges.len()];
        for wire in shell.faces.iter().flat_map(|face| &face.boundaries) {
            if wire.len() < 3 {
                wire.iter().for_each(|used| least[used.index] = 2);
            }
        }
        let cut = |edge: usize, rounds: i32| {
            let beside: Vec<Shape> = uses[edge].iter().map(|(face, _)| shapes[*face]).collect();
            let curve = &shell.edges[edge].curve;
            divide(curve, &beside, detail.finer(rounds), size, least[edge])
        };
        let mut lines: Vec<Option<Vec<DVec3>>> =
            (0..shell.edges.len()).map(|edge| cut(edge, 0)).collect();
        let mut patches: Vec<Option<Patch>> = Vec::new();
        patches.resize_with(shell.faces.len(), || None);
        let mut pending: Vec<usize> = (0..shell.faces.len()).collect();
        let mut crossed = Vec::new();
        for round in 1..=ROUNDS + 1 {
            let mut finer = vec![false; shell.edges.len()];
            crossed.clear();
            for index in pending {
                let face = &shell.faces[index];
                patches[index] = None;
                let Some(loops) = outline(shell, face, &lines) else {
                    continue;
                };
                match Patch::new(shapes[index], face, &loops, detail, false) {
                    Ok(patch) => patches[index] = Some(patch),
                    Err(Undivided::Crossed) => {
                        crossed.push(index);
                        let uses = face.boundaries.iter().flatten();
                        uses.for_each(|used| finer[used.index] = true);
                    }
                    Err(Undivided::NotFlat) => {}
                }
            }
            if round > ROUNDS {
                break;
            }
            for edge in 0..finer.len() {
                // Straight edges have nothing to add.
                finer[edge] = finer[edge] && lines[edge].as_ref().is_some_and(|l| !l.is_empty());
                if finer[edge] {
                    lines[edge] = cut(edge, round);
                }
            }
            let changed = |face: &usize| {
                let mut uses = shell.faces[*face].boundaries.iter().flatten();
                uses.any(|used| finer[used.index])
            };
            pending = (0..shell.faces.len()).filter(changed).collect();
            if pending.is_empty() {
                break;
            }
        }
        // Dividing did not help, so the many points it made are of no use.
        let mut coarse = vec![false; shell.edges.len()];
        for used in crossed
            .iter()
            .flat_map(|face| shell.faces[*face].boundaries.iter().flatten())
        {
            if !std::mem::replace(&mut coarse[used.index], true) {
                lines[used.index] = cut(used.index, 0);
            }
        }
        for (index, face) in shell.faces.iter().enumerate() {
            if face.boundaries.iter().flatten().any(|e| coarse[e.index]) {
                patches[index] = outline(shell, face, &lines)
                    .and_then(|loops| Patch::new(shapes[index], face, &loops, detail, true).ok());
            }
        }
        let mut whole = crossed.is_empty();
        whole &= uses.iter().all(|faces| {
            let forward = faces.iter().filter(|(_, forward)| *forward).count();
            forward * 2 == faces.len()
        });
        for (index, patch) in patches.iter_mut().enumerate() {
            if patch.is_none() {
                let face = &shell.faces[index];
                *patch = outline(shell, face, &lines)
                    .and_then(|loops| Patch::by_truck(face, &loops, detail));
                whole = false;
            }
        }
        // Vertices first, then the points along each edge, then those inside
        // of the faces.
        let base = self.points.len() as u32;
        self.points.extend(shell.vertices.iter().map(|p| dvec(*p)));
        let mut first = Vec::with_capacity(lines.len());
        for line in &lines {
            first.push(self.points.len() as u32);
            self.points.extend(line.iter().flatten());
        }
        for ((face, shape), patch) in shell.faces.iter().zip(shapes).zip(patches) {
            let index = self.shapes.len() as u32;
            self.shapes.push(shape);
            let Some(patch) = patch else {
                self.missing += 1;
                continue;
            };
            let around: Vec<u32> = face
                .boundaries
                .iter()
                .flat_map(|wire| stops(shell, wire, face.orientation, &lines))
                .map(|stop| match stop {
                    Stop::Corner(vertex) => base + vertex as u32,
                    Stop::Along(edge, k) => first[edge] + k as u32,
                })
                .collect();
            let inner = self.points.len() as u32;
            let vertex = |k: usize| match around.get(k) {
                Some(vertex) => *vertex,
                None => inner + (k - around.len()) as u32,
            };
            self.points.extend(patch.inner);
            for (k, normal) in patch.normals {
                self.normals.insert((index, vertex(k)), normal);
            }
            for triangle in patch.triangles {
                let [a, b, c] = triangle.map(vertex);
                // Around a pole two corners are the same point.
                if a != b && b != c && a != c {
                    self.triangles.push((index, [a, b, c]));
                }
            }
        }
        if !whole {
            self.count_open();
        }
    }

    /// Count the edges of triangles without a neighbour.
    pub fn count_open(&mut self) {
        let mut balance: HashMap<(u32, u32), i32> = HashMap::new();
        for (_, corners) in &self.triangles {
            for k in 0..3 {
                let (a, b) = (corners[k], corners[(k + 1) % 3]);
                *balance.entry((a.min(b), a.max(b))).or_default() += if a < b { 1 } else { -1 };
            }
        }
        self.open = balance.values().filter(|count| **count != 0).count();
    }
}

/// What a loop passes: a vertex, or one of the points along an edge.
enum Stop {
    Corner(usize),
    Along(usize, usize),
}

/// The stops of a loop, with the outside of the material towards the viewer.
fn stops(
    shell: &Shell,
    wire: &[EdgeUse],
    orientation: bool,
    lines: &[Option<Vec<DVec3>>],
) -> Vec<Stop> {
    let mut stops = Vec::new();
    for used in wire {
        let count = lines[used.index].as_ref().map_or(0, Vec::len);
        stops.push(Stop::Corner(brep::ends(shell, *used).0));
        stops.extend((0..count).map(|k| {
            let k = if used.orientation { k } else { count - 1 - k };
            Stop::Along(used.index, k)
        }));
    }
    // Loops follow the surface; ours follow the outside.
    if !orientation {
        stops.reverse();
    }
    stops
}

/// The points around a face. `None` if one of its edges cannot be followed.
fn outline(shell: &Shell, face: &Face, lines: &[Option<Vec<DVec3>>]) -> Option<Vec<Vec<DVec3>>> {
    let mut loops = Vec::with_capacity(face.boundaries.len());
    for wire in &face.boundaries {
        wire.iter()
            .all(|used| lines[used.index].is_some())
            .then_some(())?;
        let at = |stop: Stop| match stop {
            Stop::Corner(vertex) => Some(dvec(shell.vertices[vertex])),
            Stop::Along(edge, k) => lines[edge].as_ref().map(|line| line[k]),
        };
        let points = stops(shell, wire, face.orientation, lines);
        loops.push(points.into_iter().map(at).collect::<Option<_>>()?);
    }
    Some(loops)
}

/// Why a face has no triangles yet.
enum Undivided {
    /// Straight pieces of its outline cross or touch.
    Crossed,
    /// It cannot be laid flat.
    NotFlat,
}

/// The triangles of one face. Corners below the number of points around the
/// face are those, loop after loop, and the rest are `inner`.
struct Patch {
    triangles: Vec<[usize; 3]>,
    inner: Vec<DVec3>,
    /// Exact normals out of the material on faces without a shape.
    normals: Vec<(usize, DVec3)>,
}

impl Patch {
    /// `fold` allows an outline that crosses itself a little.
    fn new(
        shape: Shape,
        face: &Face,
        loops: &[Vec<DVec3>],
        detail: Detail,
        fold: bool,
    ) -> Result<Self, Undivided> {
        let around: usize = loops.iter().map(Vec::len).sum();
        if loops.iter().any(|wire| wire.len() < 3) {
            return Err(Undivided::Crossed);
        }
        let chart = Chart::new(shape, &face.surface, face.orientation, loops, detail)
            .ok_or(Undivided::NotFlat)?;
        let mut flat = Vec::with_capacity(loops.len());
        let mut number = 0;
        for wire in loops {
            flat.push(chart.flatten(wire, number).ok_or(Undivided::NotFlat)?);
            number += wire.len();
        }
        let mut inner = Vec::new();
        if let ([(ring, gap)], Shape::Cone { apex, .. }) = (&mut flat[..], shape)
            && *gap != DVec2::ZERO
        {
            // Files may leave out the tip of a cone. The ring goes on to it
            // and back to where it started.
            let (start, vertex) = ring[0];
            let end = start + *gap;
            ring.push((end, vertex));
            ring.push((DVec2::new(end.x, 0.0), around));
            ring.push((DVec2::new(start.x, 0.0), around));
            *gap = DVec2::ZERO;
            inner.push(apex);
        }
        let flat = Rings::new(flat).ok_or(Undivided::NotFlat)?;
        let find = |fold: bool| {
            (0..flat.ways()).find_map(|way| {
                let outline = flat.outline(way, &chart.periods());
                let region = triangulate(&chart, &outline, fold)?;
                Some((outline, region))
            })
        };
        let (outline, region) = find(false)
            .or_else(|| fold.then(|| find(true)).flatten())
            .ok_or(Undivided::Crossed)?;
        let numbers: Vec<usize> = outline.iter().flatten().map(|(_, k)| *k).collect();
        let first = around + inner.len();
        let vertex = |k: usize| match numbers.get(k) {
            Some(number) => *number,
            None => first + k - numbers.len(),
        };
        let mut normals = Vec::new();
        if let Chart::Free { surface, flip, .. } = &chart {
            let side = if *flip { -1.0 } else { 1.0 };
            let inside = region.inner.iter().copied().zip(first..);
            for (q, vertex) in outline.iter().flatten().copied().chain(inside) {
                let (u, v) = chart.parameters(q);
                let normal = dvec_v(surface.normal(u, v)) * side;
                if normal.is_finite() {
                    normals.push((vertex, normal.normalize_or_zero()));
                }
            }
        }
        inner.extend(region.inner.iter().map(|q| chart.lift(*q)));
        let triangles: Vec<[usize; 3]> = region.triangles.iter().map(|t| t.map(vertex)).collect();
        // Folds no wider than the mesh is exact do not show. A wider one
        // means that the outline was not understood.
        let at = |k: usize| match k.checked_sub(around) {
            Some(k) => inner.get(k).copied(),
            None => loops.iter().flatten().nth(k).copied(),
        };
        let narrow = |triangle: &[usize; 3]| {
            let [Some(a), Some(b), Some(c)] = triangle.map(at) else {
                return false;
            };
            let longest = a.distance(b).max(b.distance(c)).max(c.distance(a));
            (b - a).cross(c - a).length() <= longest * detail.chord * 4.0
        };
        if !triangles[region.folded..].iter().all(narrow) {
            return Err(Undivided::Crossed);
        }
        Ok(Self {
            triangles,
            inner,
            normals,
        })
    }

    /// The face divided by truck between the same points.
    fn by_truck(face: &Face, loops: &[Vec<DVec3>], detail: Detail) -> Option<Self> {
        let mut shell = CompressedShell {
            vertices: Vec::new(),
            edges: Vec::new(),
            faces: Vec::new(),
        };
        let mut boundaries = Vec::with_capacity(loops.len());
        let mut apart = f64::INFINITY;
        for wire in loops {
            // Two edges, because no edge ends where it starts.
            (wire.len() > 2).then_some(())?;
            let half = wire.len() / 2;
            let first = shell.vertices.len();
            let (a, b) = (first, first + 1);
            shell.vertices.extend([point(wire[0]), point(wire[half])]);
            let mut boundary = Vec::new();
            for (vertices, range) in [((a, b), 0..=half), ((b, a), half..=wire.len())] {
                let at = |k: usize| point(wire[k % wire.len()]);
                boundary.push(EdgeUse {
                    index: shell.edges.len(),
                    orientation: face.orientation,
                });
                shell.edges.push(CompressedEdge {
                    vertices,
                    curve: PolylineCurve(range.map(at).collect()),
                });
            }
            if !face.orientation {
                boundary.reverse();
            }
            boundaries.push(boundary);
            for (k, p) in wire.iter().enumerate() {
                let next = p.distance(wire[(k + 1) % wire.len()]);
                apart = if next > 0.0 { apart.min(next) } else { apart };
            }
        }
        shell.faces.push(CompressedFace {
            boundaries,
            orientation: true,
            surface: face.surface.clone(),
        });
        let mesh = guard(|| {
            let shell = truck_topology::Shell::extract(shell)
                .map_err(|error| KernelError::new(error.to_string(), ""))?;
            let meshed = shell.robust_triangulation(detail.chord);
            let mesh = meshed.face_iter().next().map(|face| face.surface());
            Ok(mesh.and_then(|mesh| oriented(mesh, face.orientation)))
        });
        let mesh = mesh.ok().flatten()?;
        // Points around the face come back a little off.
        let mut weld = Welder::new((detail.chord * 0.05).min(apart * 0.4));
        let mut points = Vec::new();
        let mut number = Vec::new();
        for (k, p) in loops.iter().flatten().enumerate() {
            if weld.index(*p, &mut points) as usize == number.len() {
                number.push(k);
            }
        }
        let around: usize = loops.iter().map(Vec::len).sum();
        let mut inner = Vec::new();
        let mut normals = Vec::new();
        let mut triangles = Vec::new();
        for triangle in mesh.faces().triangle_iter() {
            triangles.push(triangle.map(|v| {
                let p = dvec(mesh.positions()[v.pos]);
                let index = weld.index(p, &mut points) as usize;
                if index == number.len() {
                    number.push(around + inner.len());
                    inner.push(p);
                }
                let normal = v.nor.and_then(|n| mesh.normals().get(n));
                if let Some(normal) = normal.map(|n| dvec_v(*n)).filter(|n| n.is_finite()) {
                    normals.push((number[index], normal));
                }
                number[index]
            }));
        }
        (!triangles.is_empty()).then_some(Self {
            triangles,
            inner,
            normals,
        })
    }
}

/// The loops of a face in flat coordinates. Two that run around the surface
/// in opposite directions, such as the rims of a whole cylinder, limit it
/// together: they become one with a line there and back between them.
struct Rings {
    closed: Vec<FlatLoop>,
    pair: Option<(FlatLoop, FlatLoop, DVec2)>,
}

/// How many places are tried for the line between two rings. Holes can be in
/// the way.
const PLACES: usize = 12;

impl Rings {
    fn new(loops: Vec<(FlatLoop, DVec2)>) -> Option<Self> {
        let (closed, mut rings): (Vec<_>, Vec<_>) =
            loops.into_iter().partition(|(_, gap)| *gap == DVec2::ZERO);
        let closed = closed.into_iter().map(|(wire, _)| wire).collect();
        let pair = match (rings.pop(), rings.pop(), rings.pop()) {
            (None, ..) => None,
            (Some((b, back)), Some((a, there)), None) if (there + back).length() < 1.0e-3 => {
                Some((a, b, there))
            }
            _ => return None,
        };
        Some(Self { closed, pair })
    }

    /// How many outlines there are to choose from.
    fn ways(&self) -> usize {
        match &self.pair {
            Some((a, ..)) => a.len().min(PLACES),
            None => 1,
        }
    }

    fn outline(&self, way: usize, periods: &[Option<DVec2>; 2]) -> Vec<FlatLoop> {
        let mut loops = self.closed.clone();
        if let Some((a, b, period)) = &self.pair {
            // From one place on a ring all around it to the same place again.
            let around = |ring: &FlatLoop, from: usize, gap: DVec2, shift: DVec2| {
                let count = ring.len();
                (from..=from + count)
                    .map(|k| {
                        let (q, vertex) = ring[k % count];
                        let turns = (k / count) as f64;
                        (q + gap * turns + shift, vertex)
                    })
                    .collect::<FlatLoop>()
            };
            let from = way * a.len() / self.ways();
            let end = a[from].0 + *period;
            // The nearest point of the other ring, whole turns aside.
            let unit = *period / period.length_squared();
            let shift = |q: DVec2| *period * (end - q).dot(unit).round();
            let near = (0..b.len()).min_by(|i, j| {
                let [i, j] = [*i, *j].map(|k| (b[k].0 + shift(b[k].0)).distance(end));
                i.total_cmp(&j)
            });
            let near = near.unwrap_or(0);
            let mut joined = around(a, from, *period, DVec2::ZERO);
            joined.extend(around(b, near, -*period, shift(b[near].0)));
            loops.insert(0, joined);
        }
        if loops.len() > 1 {
            into_one_turn(&mut loops, periods);
        }
        loops
    }
}

/// Move holes by whole turns to where the outline of their face is.
fn into_one_turn(loops: &mut [FlatLoop], periods: &[Option<DVec2>; 2]) {
    if *periods == [None, None] {
        return;
    }
    let area = |wire: &FlatLoop| -> f64 {
        let next = wire.iter().cycle().skip(1);
        wire.iter().zip(next).map(|(a, b)| a.0.perp_dot(b.0)).sum()
    };
    let areas: Vec<f64> = loops.iter().map(area).collect();
    let Some(outer) = (0..loops.len()).max_by(|i, j| areas[*i].total_cmp(&areas[*j])) else {
        return;
    };
    let outline = loops[outer].clone();
    let [u, v] = periods.map(|period| match period {
        Some(period) => vec![DVec2::ZERO, period, -period],
        None => vec![DVec2::ZERO],
    });
    for (index, hole) in loops.iter_mut().enumerate() {
        let start = hole[0].0;
        let shift = u
            .iter()
            .flat_map(|u| v.iter().map(move |v| *u + *v))
            .find(|shift| encloses(&outline, start + *shift));
        if let Some(shift) = shift.filter(|_| index != outer) {
            hole.iter_mut().for_each(|(q, _)| *q += shift);
        }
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
        /// Where splines that close on themselves start again.
        closed: [Option<(f64, f64)>; 2],
    },
}

impl<'a> Chart<'a> {
    fn new(
        shape: Shape,
        surface: &'a Surface,
        orientation: bool,
        loops: &[Vec<DVec3>],
        detail: Detail,
    ) -> Option<Self> {
        let outline = || loops.iter().flatten().copied();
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
                let around: Vec<DVec3> = loops[0].iter().map(|p| *p - c).collect();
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
                let closed = closed_ranges(surface);
                let length = |range: Option<(f64, f64)>| range.map(|(start, end)| end - start);
                let mut chart = Self::Free {
                    surface,
                    flip: !orientation,
                    steps: DVec2::ONE,
                    periods: [
                        surface.u_period().or(length(closed[0])),
                        surface.v_period().or(length(closed[1])),
                    ],
                    closed,
                };
                let mut low = DVec2::MAX;
                let mut high = DVec2::MIN;
                for wire in loops {
                    for (q, _) in chart.flatten(wire, 0)?.0 {
                        low = low.min(q);
                        high = high.max(q);
                    }
                }
                let measured = probe_steps(&chart, low.min(high), high, detail)?;
                if let Self::Free { steps, .. } = &mut chart {
                    *steps = measured;
                }
                chart
            }
        })
    }

    /// The loop in flat coordinates, its points numbered from `number` on, and
    /// how far from its start it ends: not zero for a loop around the surface.
    /// A pole on it, where all directions meet, becomes the two ends of a
    /// line. `None` if a point has no coordinates.
    fn flatten(&self, wire: &[DVec3], number: usize) -> Option<(FlatLoop, DVec2)> {
        let at = |k: usize| wire[k % wire.len()];
        let vertex = |k: usize| number + k % wire.len();
        let mut flat = Vec::with_capacity(wire.len() + 1);
        let mut gap = DVec2::ZERO;
        match self {
            Self::Plane { o, x, y, scale } => {
                flat.extend((0..wire.len()).map(|k| {
                    let q = at(k) - *o;
                    (DVec2::new(q.dot(*x), q.dot(*y)) * *scale, vertex(k))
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
                for (k, p) in wire.iter().enumerate() {
                    let q = (*p - *c) / *r;
                    let below = 1.0 + q.dot(*z);
                    if below < 1.0e-3 {
                        return None;
                    }
                    let q = DVec2::new(q.dot(*x), q.dot(*y)) * (2.0 / (below * step));
                    flat.push((q, vertex(k)));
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
                let mut after_pole: Option<(usize, f64)> = None;
                for k in first..first + wire.len() {
                    let vertex = vertex(k);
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
                gap.x = (near(start, last, TAU) - start) / step;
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
                for (k, p) in wire.iter().enumerate() {
                    let q = read(*p);
                    last = DVec2::new(near(q.x, last.x, TAU), near(q.y, last.y, TAU));
                    flat.push((last / *steps, vertex(k)));
                }
                let end = DVec2::new(near(start.x, last.x, TAU), near(start.y, last.y, TAU));
                gap = (end - start) / *steps;
            }
            Self::Free {
                surface,
                flip,
                steps,
                periods,
                ..
            } => {
                let side = if *flip { -1.0 } else { 1.0 };
                let mut last: Option<(f64, f64)> = None;
                let mut start = DVec2::ZERO;
                for k in 0..=wire.len() {
                    let p = point(at(k));
                    let hint = last.map(|(u, v)| self.wrapped(u, v));
                    let (mut u, mut v) = surface
                        .search_parameter(p, hint, 100)
                        .or_else(|| surface.search_parameter(p, None, 100))
                        .or_else(|| {
                            use truck_modeling::SearchNearestParameter;
                            surface.search_nearest_parameter(p, hint, 100)
                        })?;
                    if let Some((u0, v0)) = last {
                        u = periods[0].map_or(u, |period| near(u, u0, period));
                        v = periods[1].map_or(v, |period| near(v, v0, period));
                    }
                    last = Some((u, v));
                    let q = DVec2::new(u * side, v) / *steps;
                    if k == 0 {
                        start = q;
                    } else if k == wire.len() {
                        gap = q - start;
                        break;
                    }
                    flat.push((q, vertex(k)));
                }
            }
        }
        if gap.length() < 1.0e-3 {
            gap = DVec2::ZERO;
        }
        // Around the surface means a whole number of times, once.
        let turns = self
            .periods()
            .map(|period| period.is_some_and(|period| (gap.abs() - period).length() < 1.0e-3));
        (gap == DVec2::ZERO || turns.contains(&true)).then_some((flat, gap))
    }

    /// The ways along which coordinates repeat.
    fn periods(&self) -> [Option<DVec2>; 2] {
        match self {
            Self::Plane { .. } | Self::Sphere { .. } => [None, None],
            Self::Round { step, .. } => [Some(DVec2::X * TAU / *step), None],
            Self::Torus { steps, .. } => [
                Some(DVec2::X * TAU / steps.x),
                Some(DVec2::Y * TAU / steps.y),
            ],
            Self::Free { steps, periods, .. } => [
                periods[0].map(|period| DVec2::X * period / steps.x),
                periods[1].map(|period| DVec2::Y * period / steps.y),
            ],
        }
    }

    /// Surface parameters of a point of a free chart.
    fn parameters(&self, q: DVec2) -> (f64, f64) {
        match self {
            Self::Free { flip, steps, .. } => {
                let q = q * *steps;
                self.wrapped(if *flip { -q.x } else { q.x }, q.y)
            }
            _ => (q.x, q.y),
        }
    }

    /// Parameters moved into the range of a spline that closes on itself,
    /// which ends where others go on.
    fn wrapped(&self, u: f64, v: f64) -> (f64, f64) {
        let wrap = |value: f64, range: Option<(f64, f64)>| match range {
            Some((start, end)) if value < start || value > end => {
                start + (value - start).rem_euclid(end - start)
            }
            _ => value,
        };
        match self {
            Self::Free { closed, .. } => (wrap(u, closed[0]), wrap(v, closed[1])),
            _ => (u, v),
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

/// The ranges of both parameters of a surface that ends where it starts
/// without going round again by itself, such as a spline that is a tube.
fn closed_ranges(surface: &Surface) -> [Option<(f64, f64)>; 2] {
    let (Some(u), Some(v)) = surface.try_range_tuple() else {
        return [None, None];
    };
    let meets = |ends: [&dyn Fn(f64) -> (f64, f64); 2], along: (f64, f64)| {
        even(along, 6).into_iter().all(|t| {
            let [p, q] = ends.map(|end| {
                let (u, v) = end(t);
                dvec(surface.subs(u, v))
            });
            p.distance(q) < 1.0e-5
        })
    };
    [
        (surface.u_period().is_none() && meets([&|v| (u.0, v), &|v| (u.1, v)], v)).then_some(u),
        (surface.v_period().is_none() && meets([&|u| (u, v.0), &|u| (u, v.1)], u)).then_some(v),
    ]
}

/// Steps for a chart whose steps are still one, over part of its range, from
/// lines across it in both directions.
fn probe_steps(chart: &Chart, low: DVec2, high: DVec2, detail: Detail) -> Option<DVec2> {
    let span = high - low;
    (span.min_element() > 0.0 && span.is_finite()).then_some(())?;
    let count = |along: DVec2, across: DVec2| {
        let mut count = 1.0;
        for side in [0.02, 0.35, 0.65, 0.98] {
            let samples: Vec<(f64, DVec3)> = even((0.0, 1.0), 64)
                .into_iter()
                .map(|t| (t, chart.lift(low + along * t + across * side)))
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

/// A divided region of the plane: corners below the number of outline points
/// are those, in order, and the rest are `inner`.
/// The triangles of an outline. Corners below its number of points are
/// those, the others `inner`.
struct Region {
    triangles: Vec<[usize; 3]>,
    inner: Vec<DVec2>,
    /// Where the triangles start that lie in folds of the outline.
    folded: usize,
}

type Cdt = ConstrainedDelaunayTriangulation<spade::Point2<f64>>;
/// A loop in flat coordinates with the number of each point.
type FlatLoop = Vec<(DVec2, usize)>;

/// Triangles between the loops of a face. `None` when loops touch or cross,
/// unless they may `fold`. Then they get corners where they do, and a part
/// they run around the wrong way gets triangles that face the other way, so
/// that the sides of the triangles still make up the outline exactly.
fn triangulate(chart: &Chart, outline: &[FlatLoop], fold: bool) -> Option<Region> {
    let outside: Vec<DVec2> = outline.iter().flatten().map(|(q, _)| *q).collect();
    if outside.len() < 3 || outside.iter().any(|q| !q.is_finite()) {
        return None;
    }
    let net = if fold {
        Net::untangled(outline)?
    } else {
        Net::new(outline)
    };
    let corners = &net.places;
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
    for piece in net.sides.iter().flat_map(|side| side.windows(2)) {
        let (a, b) = (handle(piece[0]), handle(piece[1]));
        // Folded outlines can run along the same line twice.
        if !cdt.exists_constraint(a, b) || !fold {
            if !cdt.can_add_constraint(a, b) {
                return None;
            }
            cdt.add_constraint(a, b);
        }
        segments.push((a, b));
    }
    let around = |cdt: &Cdt| {
        if fold {
            windings(cdt, &segments)
        } else {
            fill(cdt, &segments)
        }
    };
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
    let mut turns = around(&cdt)?;
    // Split lines that cut through the surface.
    for _ in 0..6 {
        let mut middles = Vec::new();
        for edge in cdt.undirected_edges() {
            let edge = edge.as_directed();
            let is_inside = |face: Option<usize>| face.is_some_and(|face| turns[face] != 0);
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
        turns = around(&cdt)?;
    }
    let number = |k: usize| match net.numbers.get(k) {
        Some(number) => *number,
        None => k + outside.len() - net.corners(),
    };
    let mut triangles = Vec::with_capacity(cdt.num_inner_faces());
    let mut folds = Vec::new();
    for face in cdt.inner_faces() {
        let [a, b, c] = face.vertices().map(|v| number(v.fix().index()));
        match turns[face.fix().index()] {
            0 => {}
            1 => triangles.push([a, b, c]),
            turns => {
                let triangle = if turns > 0 { [a, b, c] } else { [a, c, b] };
                folds.extend((0..turns.abs()).map(|_| triangle));
            }
        }
    }
    let folded = triangles.len();
    if fold {
        triangles.extend(folds);
        triangles.extend(net.seams());
        let places = corners[net.corners()..].iter().copied();
        inner.splice(0..0, places);
    } else {
        // Euler's formula for a region with holes: anything else has a gap.
        let expected = corners.len() + 2 * inner.len() + 2 * outline.len() - 4;
        (triangles.len() == expected).then_some(())?;
    }
    Some(Region {
        triangles,
        inner,
        folded,
    })
}

/// The lines around a face as a net whose lines only meet in its places.
struct Net {
    /// The different corners of the outline, then where its sides cross.
    places: Vec<DVec2>,
    /// Which corner of the outline each of the first places is.
    numbers: Vec<usize>,
    /// The first and the last corner of every side.
    ends: Vec<(usize, usize)>,
    /// The places on the way along every side.
    sides: Vec<Vec<usize>>,
}

/// Places closer than this part of a step are the same.
const SAME_PLACE: f64 = 1.0e-9;

impl Net {
    fn new(outline: &[FlatLoop]) -> Self {
        let places: Vec<DVec2> = outline.iter().flatten().map(|(q, _)| *q).collect();
        let mut ends = Vec::with_capacity(places.len());
        for wire in outline {
            let first = ends.len();
            ends.extend((0..wire.len()).map(|k| (first + k, first + (k + 1) % wire.len())));
        }
        Self {
            numbers: (0..places.len()).collect(),
            sides: ends.iter().map(|(a, b)| vec![*a, *b]).collect(),
            places,
            ends,
        }
    }

    /// How many places are corners of the outline.
    fn corners(&self) -> usize {
        self.numbers.len()
    }

    /// The net of an outline that crosses or touches itself. `None` if its
    /// sides still cross after the crossings became places a few times over,
    /// which moves them by rounding.
    fn untangled(outline: &[FlatLoop]) -> Option<Self> {
        let mut net = Self::new(outline);
        let mut places: Vec<DVec2> = Vec::with_capacity(net.places.len());
        net.numbers.clear();
        let mut place = Vec::with_capacity(net.places.len());
        for (number, q) in net.places.iter().enumerate() {
            place.push(find_place(&mut places, *q));
            if places.len() > net.numbers.len() {
                net.numbers.push(number);
            }
        }
        net.places = places;
        for side in &mut net.sides {
            side.iter_mut().for_each(|k| *k = place[*k]);
            side.dedup();
        }
        for _ in 0..8 {
            let cuts = net.cuts();
            if cuts.is_empty() {
                return Some(net);
            }
            // From the end, so that the places before stay where they are.
            for (side, after, _, place) in cuts.into_iter().rev() {
                net.sides[side].insert(after + 1, place);
            }
            net.sides.iter_mut().for_each(Vec::dedup);
        }
        None
    }

    /// Where the pieces of the sides touch or cross: the side, the place on it
    /// before, how far along the piece, and the place there, in this order.
    fn cuts(&mut self) -> Vec<(usize, usize, f64, usize)> {
        let pieces: Vec<(usize, usize, [usize; 2])> = (0..)
            .zip(&self.sides)
            .flat_map(|(side, places)| {
                let pairs = places.windows(2).enumerate();
                pairs.map(move |(after, pair)| (side, after, [pair[0], pair[1]]))
            })
            .collect();
        let mut cuts = Vec::new();
        for (i, &(side, after, ends)) in pieces.iter().enumerate() {
            let [a, b] = ends.map(|k| self.places[k]);
            let (low, high) = (a.min(b) - SAME_PLACE, a.max(b) + SAME_PLACE);
            for &(other, later, others) in &pieces[i + 1..] {
                let [c, d] = others.map(|k| self.places[k]);
                if c.min(d).cmpgt(high).any() || c.max(d).cmplt(low).any() {
                    continue;
                }
                let mut touched = false;
                for (side, after, line, [a, b], places) in [
                    (side, after, ends, [a, b], others),
                    (other, later, others, [c, d], ends),
                ] {
                    for place in places {
                        let q = self.places[place];
                        let along = (q - a).dot(b - a) / (b - a).length_squared();
                        if line.contains(&place) {
                            touched = true;
                        } else if (0.0..=1.0).contains(&along)
                            && a.lerp(b, along).distance(q) < SAME_PLACE
                        {
                            touched = true;
                            cuts.push((side, after, along, place));
                        }
                    }
                }
                let across = (b - a).perp_dot(d - c);
                let s = (c - a).perp_dot(d - c) / across;
                let t = (c - a).perp_dot(b - a) / across;
                if !touched && s > 0.0 && s < 1.0 && t > 0.0 && t < 1.0 {
                    let place = find_place(&mut self.places, a.lerp(b, s));
                    cuts.push((side, after, s, place));
                    cuts.push((other, later, t, place));
                }
            }
        }
        cuts.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(a.2.total_cmp(&b.2)));
        cuts.dedup_by_key(|(side, after, _, place)| (*side, *after, *place));
        cuts
    }

    /// Flat triangles between every side of the outline and the places on it,
    /// so that the next face finds the side in one piece.
    fn seams(&self) -> Vec<[usize; 3]> {
        let total = self.ends.len();
        let number = |k: &usize| match self.numbers.get(*k) {
            Some(number) => *number,
            None => k + total - self.corners(),
        };
        let mut triangles = Vec::new();
        for (side, (a, b)) in self.sides.iter().zip(&self.ends) {
            let mut way = vec![*a];
            way.extend(side.iter().map(number));
            way.push(*b);
            way.dedup();
            let pairs = way[1..].windows(2);
            triangles.extend(pairs.map(|pair| [*a, pair[1], pair[0]]));
        }
        triangles
    }
}

/// The place at `q`, which is added if there is none yet.
fn find_place(places: &mut Vec<DVec2>, q: DVec2) -> usize {
    let same = places.iter().position(|p| p.distance(q) < SAME_PLACE);
    same.unwrap_or_else(|| {
        places.push(q);
        places.len() - 1
    })
}

type Segment = (
    spade::handles::FixedVertexHandle,
    spade::handles::FixedVertexHandle,
);

/// How often the outline runs around every face of the triangulation, by
/// index. Clockwise counts less than zero.
fn windings(cdt: &Cdt, segments: &[Segment]) -> Option<Vec<i32>> {
    let mut lines: HashMap<Segment, i32> = HashMap::new();
    for &(a, b) in segments {
        *lines.entry((a, b)).or_default() += 1;
        *lines.entry((b, a)).or_default() -= 1;
    }
    let mut turns = vec![None; cdt.num_all_faces()];
    let mut open = vec![cdt.outer_face().fix()];
    turns[open[0].index()] = Some(0);
    let mut beside: HashMap<usize, Vec<_>> = HashMap::new();
    for edge in cdt.directed_edges() {
        let face = edge.face().fix().index();
        beside.entry(face).or_default().push(edge);
    }
    while let Some(face) = open.pop() {
        let here: i32 = turns[face.index()]?;
        for edge in beside.get(&face.index()).into_iter().flatten() {
            let line = lines.get(&(edge.from().fix(), edge.to().fix()));
            if line.is_none() && edge.is_constraint_edge() {
                return None;
            }
            // The left of a line is once more around than its right.
            let next = edge.rev().face().fix();
            let there = here - line.copied().unwrap_or(0);
            match &mut turns[next.index()] {
                Some(turns) if *turns != there => return None,
                Some(_) => {}
                turns => {
                    *turns = Some(there);
                    open.push(next);
                }
            }
        }
    }
    turns.into_iter().collect()
}

/// Which faces of the triangulation, by index, lie left of the outline. They
/// get a 1.
fn fill(cdt: &Cdt, segments: &[Segment]) -> Option<Vec<i32>> {
    let mut inside = vec![0; cdt.num_all_faces()];
    let mut open = Vec::new();
    for &(a, b) in segments {
        let face = cdt.get_edge_from_neighbors(a, b)?.face().as_inner()?.fix();
        if std::mem::replace(&mut inside[face.index()], 1) == 0 {
            open.push(face);
        }
    }
    while let Some(face) = open.pop() {
        for edge in cdt.face(face).adjacent_edges() {
            if edge.is_constraint_edge() {
                continue;
            }
            let next = edge.rev().face().as_inner()?.fix();
            if std::mem::replace(&mut inside[next.index()], 1) == 0 {
                open.push(next);
            }
        }
    }
    Some(inside)
}

/// Whether `q` is inside a loop.
fn encloses(wire: &FlatLoop, q: DVec2) -> bool {
    let mut crossings = false;
    for (k, (a, _)) in wire.iter().enumerate() {
        let b = wire[(k + 1) % wire.len()].0;
        if (a.y > q.y) != (b.y > q.y) && q.x < a.x + (b.x - a.x) * (q.y - a.y) / (b.y - a.y) {
            crossings = !crossings;
        }
    }
    crossings
}

/// Whether `q` is inside the outline and not within half a step of it.
fn well_inside(q: DVec2, outline: &[FlatLoop]) -> bool {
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
        facets.count_open();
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
    fn outlines_that_cross_themselves_keep_their_sides() {
        let chart = Chart::Plane {
            o: DVec3::ZERO,
            x: DVec3::X,
            y: DVec3::Y,
            scale: 1.0,
        };
        // A square whose top comes down to its bottom side in one point.
        let square = |middle: [(f64, f64); 2]| {
            let [a, b] = middle;
            vec![(0.0, 0.0), (4.0, 0.0), (4.0, 3.0), a, b, (0.0, 3.0)]
        };
        let hole = vec![(3.0, 1.0), (3.0, 2.0), (4.5, 2.0), (4.5, 1.0)];
        for (name, loops, area) in [
            ("apart", vec![square([(2.0, 1.0), (1.9, 1.0)])], 7.9),
            ("across", vec![square([(2.0, -0.01), (1.9, -0.01)])], 5.8295),
            ("on it", vec![square([(2.0, 0.0), (1.9, 0.5)])], 6.35),
            ("on a corner", vec![square([(4.0, 0.0), (2.0, 1.0)])], 5.0),
            ("along it", vec![square([(3.0, 0.0), (1.0, 0.0)])], 3.0),
            (
                "there and back",
                vec![square([(2.0, 3.0), (6.0, 3.0)])],
                12.0,
            ),
            (
                "over the side",
                vec![square([(2.0, 3.0), (1.0, 3.0)]), hole],
                10.5,
            ),
        ] {
            let mut count = 0;
            let outline: Vec<FlatLoop> = loops
                .iter()
                .map(|wire| {
                    let first = count;
                    count += wire.len();
                    let points = wire.iter().map(|(x, y)| DVec2::new(*x, *y));
                    points.zip(first..).collect()
                })
                .collect();
            assert_eq!(
                triangulate(&chart, &outline, false).is_some(),
                name == "apart",
                "{name}"
            );
            let region = triangulate(&chart, &outline, true).expect(name);
            let mut points: Vec<DVec2> = outline.iter().flatten().map(|(q, _)| *q).collect();
            points.extend(&region.inner);
            let mut sides: HashMap<(usize, usize), i32> = HashMap::new();
            let mut total = 0.0;
            for t in &region.triangles {
                let [a, b, c] = t.map(|k| points[k]);
                total += (b - a).perp_dot(c - a) * 0.5;
                for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                    *sides.entry((a.min(b), a.max(b))).or_default() += if a < b { 1 } else { -1 };
                }
            }
            for wire in &outline {
                for k in 0..wire.len() {
                    let (a, b) = (wire[k].1, wire[(k + 1) % wire.len()].1);
                    *sides.entry((a.min(b), a.max(b))).or_default() -= if a < b { 1 } else { -1 };
                }
            }
            assert!(sides.values().all(|count| *count == 0), "{name}: {sides:?}");
            assert!((total - area).abs() < 1.0e-9, "{name}: {total}");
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
