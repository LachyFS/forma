//! Editing a solid's topology directly.
//!
//! truck's own types share vertices and edges behind locks and refuse
//! half-finished states. Features that change a body locally (blends, holes,
//! shells, glued joins) instead work on [`Shell`], truck's flat form with
//! vertices, edges and faces as indexed lists: [`open`] a body, change the
//! lists, [`close`] it again. Closing checks that the result is a solid.
//!
//! An opened shell is normalized: every face has `orientation == true`, so
//! its surface normal points out of the material and its loops run
//! counter-clockwise seen from outside. Added faces must keep to that.
use crate::KernelError;
use crate::analytic::{CurveShape, Shape, line_curve, move_seam, recognize, recognize_curve};
use crate::body::{Body, guard};
use crate::boolean::bake_intersection_curves;
use crate::geom::dvec;
use glam::DVec3;
use std::collections::HashMap;
use truck_modeling::{BoundedCurve, Curve, Invertible, Point3, Solid, Surface, builder};
use truck_topology::compress::{
    CompressedEdge, CompressedEdgeIndex, CompressedFace, CompressedShell,
};

/// A shell as plain lists.
pub(crate) type Shell = CompressedShell<Point3, Curve, Surface>;
/// A curve between two vertices of a [`Shell`].
pub(crate) type Edge = CompressedEdge<Curve>;
/// One use of an edge by a loop: its index and whether it runs forward.
pub(crate) type EdgeUse = CompressedEdgeIndex;
/// A surface with its loops, the outer one first.
pub(crate) type Face = CompressedFace<Surface>;

/// The shells of a body for editing. Intersection curves become lines, arcs
/// or splines within `tolerance` first; the body itself is not changed.
pub(crate) fn open(body: &Body, tolerance: f64) -> Result<Vec<Shell>, KernelError> {
    let copy = builder::clone(editable(body)?);
    let (_, failed) = bake_intersection_curves(&copy, tolerance)?;
    if failed > 0 {
        return Err(KernelError::new(
            "Some edges of this body are too complex to edit",
            "Move this feature before the last cut or join",
        ));
    }
    solid_lists(&copy)
}

/// The shells of a body with every curve as it is, for changes that leave
/// curves and curved faces alone.
pub(crate) fn lists(body: &Body) -> Result<Vec<Shell>, KernelError> {
    solid_lists(editable(body)?)
}

fn editable(body: &Body) -> Result<&Solid, KernelError> {
    body.as_solid().ok_or_else(|| {
        KernelError::new(
            "This is not available on imported STEP bodies yet",
            "Convert the STEP part to a mesh and back to a part first",
        )
    })
}

fn solid_lists(solid: &Solid) -> Result<Vec<Shell>, KernelError> {
    guard(|| {
        Ok(solid
            .boundaries()
            .iter()
            .map(|shell| {
                let mut shell = shell.compress();
                normalize(&mut shell);
                shell
            })
            .collect())
    })
}

/// Make a body from edited shells. Vertices and edges no face uses are left
/// out. Fails when a shell has a gap or an edge with more than two faces.
pub(crate) fn close(shells: Vec<Shell>, min_radius: f64) -> Result<Body, KernelError> {
    let broken = |detail: String| {
        KernelError::new(
            format!("The changed faces do not form a solid ({detail})"),
            "Use a slightly different size",
        )
    };
    guard(|| {
        let shells = shells
            .into_iter()
            .map(|mut shell| {
                compact(&mut shell);
                truck_modeling::Shell::extract(shell).map_err(|error| broken(error.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let solid = Solid::try_new(shells).map_err(|error| broken(error.to_string()))?;
        Ok(Body::solid(solid, min_radius))
    })
}

/// Give every face `orientation == true` without changing the solid.
pub(crate) fn normalize(shell: &mut Shell) {
    for face in shell.faces.iter_mut().filter(|face| !face.orientation) {
        face.surface.invert();
        face.orientation = true;
        for wire in &mut face.boundaries {
            wire.reverse();
            for used in wire {
                used.orientation = !used.orientation;
            }
        }
    }
}

/// The oriented shape of every face of a normalized shell.
pub(crate) fn face_shapes(shell: &Shell, size: f64) -> Vec<Shape> {
    shell
        .faces
        .iter()
        .map(|face| {
            let shape = recognize(&face.surface, size);
            if face.orientation {
                shape
            } else {
                shape.flipped()
            }
        })
        .collect()
}

/// For every edge, the faces that use it and in which direction.
pub(crate) fn edge_faces(shell: &Shell) -> Vec<Vec<(usize, bool)>> {
    let mut faces = vec![Vec::new(); shell.edges.len()];
    for (index, face) in shell.faces.iter().enumerate() {
        for used in face.boundaries.iter().flatten() {
            faces[used.index].push((index, used.orientation));
        }
    }
    faces
}

/// First and last vertex of an edge as a loop runs through it.
pub(crate) fn ends(shell: &Shell, used: EdgeUse) -> (usize, usize) {
    let (front, back) = shell.edges[used.index].vertices;
    if used.orientation {
        (front, back)
    } else {
        (back, front)
    }
}

/// Order edge uses head to tail into closed loops. `None` when one does not
/// close or two loops touch at a vertex, which leaves the order open.
pub(crate) fn loops(shell: &Shell, uses: &[EdgeUse]) -> Option<Vec<Vec<EdgeUse>>> {
    let mut leaving = HashMap::with_capacity(uses.len());
    for used in uses {
        if leaving.insert(ends(shell, *used).0, *used).is_some() {
            return None;
        }
    }
    let mut found = Vec::new();
    for first in uses {
        let start = ends(shell, *first).0;
        let Some(first) = leaving.remove(&start) else {
            continue;
        };
        let mut wire = vec![first];
        let mut at = ends(shell, first).1;
        while at != start {
            let next = leaving.remove(&at)?;
            at = ends(shell, next).1;
            wire.push(next);
        }
        found.push(wire);
    }
    Some(found)
}

/// Drop edges and vertices that no face uses. Returns the new index of every
/// edge, `usize::MAX` for dropped ones.
pub(crate) fn compact(shell: &mut Shell) -> Vec<usize> {
    let mut edge_map = vec![usize::MAX; shell.edges.len()];
    let mut vertex_map = vec![usize::MAX; shell.vertices.len()];
    let (mut edges, mut vertices) = (Vec::new(), Vec::new());
    for used in shell
        .faces
        .iter_mut()
        .flat_map(|face| face.boundaries.iter_mut().flatten())
    {
        if edge_map[used.index] == usize::MAX {
            let mut edge = shell.edges[used.index].clone();
            for vertex in [&mut edge.vertices.0, &mut edge.vertices.1] {
                if vertex_map[*vertex] == usize::MAX {
                    vertex_map[*vertex] = vertices.len();
                    vertices.push(shell.vertices[*vertex]);
                }
                *vertex = vertex_map[*vertex];
            }
            edge_map[used.index] = edges.len();
            edges.push(edge);
        }
        used.index = edge_map[used.index];
    }
    shell.edges = edges;
    shell.vertices = vertices;
    edge_map
}

/// Give faces surfaces that truck can search quickly and without surprises:
/// flat ones a plane, round ones a line or arc turned around their axis, with
/// the seam on the far side of the face. truck makes extruded arcs splines,
/// on which finding a point takes thousands of evaluations instead of one
/// division, and starts turned faces at their seam, where the two ends of the
/// turn are confused by rounding. The solid does not change.
pub(crate) fn standardize(shell: &mut Shell, size: f64) {
    let shapes = face_shapes(shell, size);
    for (index, shape) in shapes.into_iter().enumerate() {
        let face = &shell.faces[index];
        if matches!(face.surface, Surface::Plane(_)) {
            continue;
        }
        let points: Vec<DVec3> = face
            .boundaries
            .iter()
            .flatten()
            .flat_map(|used| sample(&shell.edges[used.index].curve, 8))
            .collect();
        let average = points.iter().sum::<DVec3>() / points.len() as f64;
        // The middle of the face around an axis, if it leaves a side free.
        let middle = |o: DVec3, a: DVec3| {
            let aside = |p: &DVec3| (*p - o).reject_from(a).normalize_or_zero();
            let toward = points.iter().map(aside).sum::<DVec3>();
            let toward =
                (toward.length() > points.len() as f64 * 0.02).then(|| toward.normalize())?;
            points
                .iter()
                .all(|p| aside(p).dot(toward) > -0.94)
                .then_some(toward)
        };
        let surface = match (&face.surface, shape) {
            (_, Shape::Plane { n, d }) => shape.surface(average - n * (n.dot(average) - d), size),
            (Surface::RevolutedCurve(revolved), _) => {
                use truck_modeling::Transform;
                let entity = revolved.entity();
                let place = revolved.transform();
                let o = dvec(place.transform_point(entity.origin()));
                let a = crate::geom::dvec_v(place.transform_vector(entity.axis()));
                a.try_normalize().and_then(|a| {
                    let toward = middle(o, a)?;
                    move_seam(revolved, o + toward)
                })
            }
            (_, Shape::Cylinder { o, a, r, .. }) => middle(o, a).and_then(|toward| {
                let foot = o + a * (average - o).dot(a);
                shape.surface(foot + toward * r, size)
            }),
            (
                _,
                Shape::Cone {
                    apex,
                    a,
                    half_angle,
                    ..
                },
            ) => middle(apex, a).and_then(|toward| {
                let height = (average - apex).dot(a);
                let probe = apex + (a + toward * half_angle.tan()) * height;
                shape.surface(probe, size)
            }),
            _ => None,
        };
        if let Some(mut surface) = surface {
            // Shapes face out of the material, and so must the surface.
            if !shell.faces[index].orientation
                && !matches!(face.surface, Surface::RevolutedCurve(_))
            {
                surface.invert();
            }
            shell.faces[index].surface = surface;
        }
    }
}

/// Merge neighbouring faces that lie in one plane into single faces, and the
/// straight edges this leaves in a row into single edges. A glued join leaves
/// one flat side in two halves, which later features could not cut across.
/// Do not use this on what a sketch drew: there two lines in a row are two
/// sides (see [`merge_sectors`]). Faces whose merged outline would touch itself are left alone.
/// Returns how many faces disappeared.
pub(crate) fn merge_flat_faces(shell: &mut Shell, size: f64) -> usize {
    merge_across(shell, size, |_| true)
}

/// Merge only the sectors truck makes the flat ends of a turned part from.
/// They meet in straight edges. Rings meet in arcs, and stay apart because
/// they come from separate lines of the sketch, each a side to select and
/// move on its own.
pub(crate) fn merge_sectors(shell: &mut Shell, size: f64) -> usize {
    let tolerance = size * 1.0e-7;
    merge_across(shell, size, |edge| {
        recognize_curve(&edge.curve, tolerance) == CurveShape::Line
    })
}

fn merge_across(shell: &mut Shell, size: f64, open: impl Fn(&Edge) -> bool) -> usize {
    let shapes = face_shapes(shell, size);
    let mut group: Vec<usize> = (0..shell.faces.len()).collect();
    for (edge, used) in shell.edges.iter().zip(edge_faces(shell)) {
        if let [(a, _), (b, _)] = used[..]
            && open(edge)
            && matches!(shapes[a], Shape::Plane { .. })
            && shapes[a].same(&shapes[b], size)
        {
            let (a, b) = (root(&mut group, a), root(&mut group, b));
            group[a.max(b)] = a.min(b);
        }
    }
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); shell.faces.len()];
    for face in 0..shell.faces.len() {
        members[root(&mut group, face)].push(face);
    }
    let mut merged_away = vec![false; shell.faces.len()];
    for faces in members.into_iter().filter(|faces| faces.len() > 1) {
        let uses: Vec<EdgeUse> = faces
            .iter()
            .flat_map(|&face| shell.faces[face].boundaries.iter().flatten().copied())
            .collect();
        // Edges used in both directions are inside the merged face.
        let mut balance: HashMap<usize, i32> = HashMap::new();
        for used in &uses {
            *balance.entry(used.index).or_default() += if used.orientation { 1 } else { -1 };
        }
        let outline: Vec<EdgeUse> = uses
            .into_iter()
            .filter(|used| balance[&used.index] != 0)
            .collect();
        let Shape::Plane { n, .. } = shapes[faces[0]] else {
            continue;
        };
        let Some(mut wires) = loops(shell, &outline) else {
            continue;
        };
        let area = |wire: &Vec<EdgeUse>| {
            let points: Vec<DVec3> = wire
                .iter()
                .flat_map(|used| {
                    let samples = sample(&shell.edges[used.index].curve, 8);
                    let forward = used.orientation;
                    (0..8).map(move |k| samples[if forward { k } else { 8 - k }])
                })
                .collect();
            crate::geom::newell(&points).dot(n)
        };
        wires.sort_by(|a, b| area(b).total_cmp(&area(a)));
        // One outline, and holes that run the other way round.
        if wires.is_empty() || area(&wires[0]) <= 0.0 || wires[1..].iter().any(|w| area(w) >= 0.0) {
            continue;
        }
        if !matches!(shell.faces[faces[0]].surface, Surface::Plane(_)) {
            let corners: DVec3 = outline
                .iter()
                .map(|used| dvec(shell.vertices[ends(shell, *used).0]))
                .sum();
            let Some(plane) = shapes[faces[0]].surface(corners / outline.len() as f64, size) else {
                continue;
            };
            shell.faces[faces[0]].surface = plane;
        }
        shell.faces[faces[0]].boundaries = wires;
        for &face in &faces[1..] {
            merged_away[face] = true;
        }
    }
    let count = merged_away.iter().filter(|gone| **gone).count();
    if count > 0 {
        let mut index = 0;
        shell.faces.retain(|_| {
            index += 1;
            !merged_away[index - 1]
        });
        merge_straight_edges(shell, size);
        compact(shell);
    }
    count
}

/// Replace pairs of edges on one line, joined at a vertex nothing else uses,
/// by single edges.
fn merge_straight_edges(shell: &mut Shell, size: f64) {
    let mut at_vertex: Vec<Vec<usize>> = vec![Vec::new(); shell.vertices.len()];
    let uses = edge_faces(shell);
    for (edge, _) in uses
        .iter()
        .enumerate()
        .filter(|(_, faces)| !faces.is_empty())
    {
        let (a, b) = shell.edges[edge].vertices;
        at_vertex[a].push(edge);
        at_vertex[b].push(edge);
    }
    let tolerance = size * 1.0e-7;
    for vertex in 0..at_vertex.len() {
        let [first, second] = at_vertex[vertex][..] else {
            continue;
        };
        let other_end = |shell: &Shell, edge: usize| {
            let (a, b) = shell.edges[edge].vertices;
            if a == vertex { b } else { a }
        };
        let (a, b) = (other_end(shell, first), other_end(shell, second));
        let straight =
            |edge: usize| recognize_curve(&shell.edges[edge].curve, tolerance) == CurveShape::Line;
        if first == second || a == b || !straight(first) || !straight(second) {
            continue;
        }
        let at = |v: usize| dvec(shell.vertices[v]);
        let Some(along) = (at(b) - at(a)).try_normalize() else {
            continue;
        };
        let offset = at(vertex) - at(a);
        if offset.reject_from(along).length() > tolerance
            || offset.dot(along) <= 0.0
            || offset.dot(along) >= at(a).distance(at(b))
        {
            continue;
        }
        // `first` keeps its direction and `second` leaves the loops.
        let forward = shell.edges[first].vertices.1 == vertex;
        let vertices = if forward { (a, b) } else { (b, a) };
        shell.edges[first] = Edge {
            vertices,
            curve: line_curve(at(vertices.0), at(vertices.1)),
        };
        for wire in shell
            .faces
            .iter_mut()
            .flat_map(|face| face.boundaries.iter_mut())
        {
            wire.retain(|used| used.index != second);
        }
        for edge in &mut at_vertex[b] {
            if *edge == second {
                *edge = first;
            }
        }
        at_vertex[vertex].clear();
    }
}

/// `count + 1` points along a curve, evenly spaced in its parameter.
pub(crate) fn sample(curve: &Curve, count: usize) -> Vec<DVec3> {
    use truck_modeling::ParametricCurve;
    let (t0, t1) = curve.range_tuple();
    (0..=count)
        .map(|k| dvec(curve.subs(t0 + (t1 - t0) * k as f64 / count as f64)))
        .collect()
}

/// The representative of `i` in a union-find forest.
pub(crate) fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::{box_body, cone_body, cylinder_body};
    use crate::boolean::{BoolOp, boolean, transform_body};
    use glam::DMat4;

    #[test]
    fn opening_and_closing_keeps_the_solid() {
        let block = box_body(DVec3::new(40.0, 5.0, 30.0)).unwrap();
        let drilled = boolean(&block, &cylinder_body(4.0, 9.0).unwrap(), BoolOp::Subtract).unwrap();
        let shells = open(&drilled, 0.01).unwrap();
        assert_eq!(shells.len(), 1);
        assert!(shells[0].faces.iter().all(|face| face.orientation));
        let shapes = face_shapes(&shells[0], drilled.size());
        // The wall of a hole faces its axis.
        let walls = shapes.iter().filter(|shape| {
            matches!(shape, Shape::Cylinder { r, sign, .. } if (r - 4.0).abs() < 1.0e-6 && *sign < 0.0)
        });
        assert!(walls.count() >= 2);
        assert!(edge_faces(&shells[0]).iter().all(|faces| faces.len() == 2));
        let closed = close(shells, drilled.min_radius).unwrap();
        let (before, after) = (drilled.volume(0.01).unwrap(), closed.volume(0.01).unwrap());
        assert!((before - after).abs() < before * 1.0e-6, "{before} {after}");
        // A missing face is noticed.
        let mut torn = open(&block, 0.01).unwrap();
        torn[0].faces.pop();
        assert!(close(torn, f64::INFINITY).is_err());
    }

    #[test]
    fn flat_faces_split_by_construction_merge() {
        // Two halves of a block, joined without their common side.
        let half = box_body(DVec3::splat(10.0)).unwrap();
        let other = transform_body(&half, DMat4::from_translation(DVec3::X * 10.0)).unwrap();
        let mut whole = open(&half, 0.01).unwrap().remove(0);
        let right = open(&other, 0.01).unwrap().remove(0);
        let same = |a: Point3, b: Point3| dvec(a).distance(dvec(b)) < 1.0e-9;
        let vertices: Vec<usize> = right
            .vertices
            .iter()
            .map(|v| {
                whole
                    .vertices
                    .iter()
                    .position(|w| same(*v, *w))
                    .unwrap_or_else(|| {
                        whole.vertices.push(*v);
                        whole.vertices.len() - 1
                    })
            })
            .collect();
        let edges: Vec<(usize, bool)> = right
            .edges
            .iter()
            .map(|edge| {
                let (a, b) = (vertices[edge.vertices.0], vertices[edge.vertices.1]);
                let known = whole
                    .edges
                    .iter()
                    .position(|e| e.vertices == (a, b) || e.vertices == (b, a));
                match known {
                    Some(k) => (k, whole.edges[k].vertices == (a, b)),
                    None => {
                        whole.edges.push(Edge {
                            vertices: (a, b),
                            curve: edge.curve.clone(),
                        });
                        (whole.edges.len() - 1, true)
                    }
                }
            })
            .collect();
        for mut face in right.faces {
            for used in face.boundaries.iter_mut().flatten() {
                let (index, forward) = edges[used.index];
                *used = EdgeUse {
                    index,
                    orientation: used.orientation == forward,
                };
            }
            whole.faces.push(face);
        }
        // The sides the halves share are the two at x = 5.
        let inside = face_shapes(&whole, 20.0).into_iter().map(|shape| {
            matches!(shape, Shape::Plane { n, d } if n.x.abs() > 0.5 && (n.x * d - 5.0).abs() < 1.0e-9)
        });
        let mut inside = inside.collect::<Vec<_>>().into_iter();
        whole.faces.retain(|_| !inside.next().unwrap());
        assert_eq!(whole.faces.len(), 10);
        assert_eq!(merge_flat_faces(&mut whole, 20.0), 4);
        assert_eq!(
            (whole.faces.len(), whole.edges.len(), whole.vertices.len()),
            (6, 12, 8)
        );
        let body = close(vec![whole], f64::INFINITY).unwrap();
        assert!((body.volume(0.01).unwrap() - 2000.0).abs() < 1.0e-6);
    }

    #[test]
    fn turned_ends_are_single_faces() {
        let cone = cone_body(10.0, 4.0, 12.0).unwrap();
        let shell = open(&cone, 0.01).unwrap().remove(0);
        let shapes = face_shapes(&shell, cone.size());
        let flat = shapes
            .iter()
            .filter(|s| matches!(s, Shape::Plane { .. }))
            .count();
        assert_eq!(flat, 2, "{shapes:?}");
        // The axis is an ordinary place to drill.
        let bored = boolean(&cone, &cylinder_body(2.0, 20.0).unwrap(), BoolOp::Subtract).unwrap();
        let expected = std::f64::consts::PI * (4.0 * (100.0 + 40.0 + 16.0) - 48.0);
        let volume = bored.volume(0.002).unwrap();
        assert!(
            (volume - expected).abs() < expected * 1.0e-3,
            "{volume} {expected}"
        );
    }
}
