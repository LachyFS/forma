//! Push and pull of a flat face whose neighbours run along its normal.
//!
//! That is most faces people move: the side or the top of a plate, the floor
//! of a pocket. Nothing has to be cut or joined for them. The outline moves,
//! the walls around it grow or shrink, and where the neighbour lies in the
//! same plane, such as the other half of a side drawn as two lines, a step
//! appears between the two.
use crate::KernelError;
use crate::analytic::{CurveShape, Shape, line_curve, recognize_curve};
use crate::body::Body;
use crate::brep::{self, Edge, EdgeUse, Face, Shell};
use crate::geom::{Bounds, TriMesh, dvec, newell, point, vector};
use glam::DVec3;
use truck_modeling::{Curve, Matrix4, Transformed};

/// Move a face, counted over the whole body as in `mesh`, along its normal.
/// `None` when it is not among walls or the way is not free.
pub(crate) fn slide_face(
    body: &Body,
    mesh: &TriMesh,
    face: usize,
    distance: f64,
) -> Result<Option<Body>, KernelError> {
    let size = body.size();
    let mut shells = brep::lists(body)?;
    let mut first = 0;
    let Some(shell) = shells.iter_mut().find(|shell| {
        let here = (first..first + shell.faces.len()).contains(&face);
        if !here {
            first += shell.faces.len();
        }
        here
    }) else {
        return Ok(None);
    };
    let Some(walls) = slide(shell, face - first, distance, size) else {
        return Ok(None);
    };
    let walls: Vec<usize> = walls.into_iter().map(|wall| wall + first).collect();
    let Some(area) = free_way(mesh, face, &walls, distance, size) else {
        return Ok(None);
    };
    let Ok(result) = brep::close(shells, body.min_radius) else {
        return Ok(None);
    };
    let before = mesh.volume();
    let after = result.trimesh(result.tolerance(1.0e-3, 0.2))?.volume();
    let expected = area * distance;
    let error = (after - before - expected).abs();
    let fits = after > 0.0 && error <= expected.abs() * 0.02 + before.abs() * 1.0e-3;
    Ok(fits.then_some(result))
}

/// The area of a face if nothing but its walls lies in the box it moves
/// through. Walls were looked at along their outlines.
fn free_way(mesh: &TriMesh, face: usize, walls: &[usize], distance: f64, size: f64) -> Option<f64> {
    let own = |index: &usize| mesh.faces[*index] as usize == face;
    let area: DVec3 = (0..mesh.triangles.len())
        .filter(own)
        .map(|index| newell(&mesh.triangle(index)) * 0.5)
        .sum();
    let z = area.try_normalize()?;
    let x = z.any_orthonormal_vector();
    let y = z.cross(x);
    let bounds = |triangles: &mut dyn Iterator<Item = usize>| {
        let mut bounds = Bounds::empty();
        for p in triangles.flat_map(|index| mesh.triangle(index)) {
            bounds.add(DVec3::new(p.dot(x), p.dot(y), p.dot(z)));
        }
        bounds
    };
    let mut way = bounds(&mut (0..mesh.triangles.len()).filter(own));
    way.min.z += distance.min(0.0);
    way.max.z += distance.max(0.0);
    let clear = (0..mesh.triangles.len())
        .filter(|index| !own(index) && !walls.contains(&(mesh.faces[*index] as usize)))
        .all(|index| bounds(&mut std::iter::once(index)).disjoint(&way, -size * 1.0e-6));
    clear.then(|| area.length())
}

/// What lies on the other side of an edge of the face.
#[derive(Clone, Copy, PartialEq)]
enum Beside {
    Wall,
    Level,
}

/// Edit the lists. Returns the walls, or `None` when the face has other
/// neighbours or the walls end before the face arrives.
fn slide(shell: &mut Shell, face: usize, distance: f64, size: f64) -> Option<Vec<usize>> {
    let slack = size * 1.0e-7;
    let shapes = brep::face_shapes(shell, size);
    let Shape::Plane { n, d } = shapes[face] else {
        return None;
    };
    let uses = brep::edge_faces(shell);
    let mut at_vertex = vec![Vec::new(); shell.vertices.len()];
    for (index, edge) in shell.edges.iter().enumerate() {
        at_vertex[edge.vertices.0].push(index);
        at_vertex[edge.vertices.1].push(index);
    }
    let by = n * distance;
    let level = |p: DVec3| n.dot(p) - d;
    // A wall may lean by what truck takes for flat at the far end.
    let upright = |lean: f64| lean.abs() * distance.abs().max(1.0) <= 1.0e-7;
    let beside = |used: EdgeUse| -> Option<(usize, Beside)> {
        let &[(a, _), (b, _)] = uses[used.index].as_slice() else {
            return None;
        };
        let other = if a == face { b } else { a };
        let curve = &shell.edges[used.index].curve;
        let kind = match shapes[other] {
            _ if other == face || matches!(curve, Curve::IntersectionCurve(_)) => return None,
            Shape::Plane { n: m, d: e } if m.dot(n) > 0.5 => {
                let same = m.cross(n).length() <= 1.0e-9 && (e - d).abs() <= slack;
                let straight = recognize_curve(curve, slack) == CurveShape::Line;
                (same && straight).then_some(Beside::Level)?
            }
            Shape::Plane { n: m, .. } => upright(m.dot(n)).then_some(Beside::Wall)?,
            Shape::Cylinder { a, .. } => upright(a.cross(n).length()).then_some(Beside::Wall)?,
            _ => return None,
        };
        Some((other, kind))
    };
    let outlines = shell.faces[face].boundaries.clone();
    let mut neighbours = Vec::with_capacity(outlines.len());
    for wire in &outlines {
        let around = wire.iter().map(|used| beside(*used));
        neighbours.push(around.collect::<Option<Vec<_>>>()?);
    }
    let mut walls: Vec<usize> = neighbours
        .iter()
        .flatten()
        .filter(|(_, kind)| *kind == Beside::Wall)
        .map(|(wall, _)| *wall)
        .collect();
    walls.sort_unstable();
    walls.dedup();
    // Corners between two walls move along the edge below them. Beside a
    // level neighbour the old corner stays, with an edge to its new place.
    let mut seen = vec![false; shell.vertices.len()];
    let mut riser: Vec<Option<(usize, usize)>> = vec![None; shell.vertices.len()];
    let mut changed: Vec<usize> = outlines.iter().flatten().map(|used| used.index).collect();
    for (wire, neighbours) in outlines.iter().zip(&neighbours) {
        for (k, used) in wire.iter().enumerate() {
            let before = (k + wire.len() - 1) % wire.len();
            let vertex = brep::ends(shell, *used).0;
            if std::mem::replace(&mut seen[vertex], true) {
                return None;
            }
            let p = dvec(shell.vertices[vertex]);
            if [neighbours[k].1, neighbours[before].1].contains(&Beside::Level) {
                shell.vertices.push(point(p + by));
                let new = shell.vertices.len() - 1;
                shell.edges.push(Edge {
                    vertices: (vertex, new),
                    curve: line_curve(p, p + by),
                });
                riser[vertex] = Some((new, shell.edges.len() - 1));
                continue;
            }
            let own = [used.index, wire[before].index];
            let mut below = at_vertex[vertex].iter().filter(|edge| !own.contains(edge));
            if let Some(&edge) = below.next() {
                let (a, b) = shell.edges[edge].vertices;
                let other = if a == vertex { b } else { a };
                let q = dvec(shell.vertices[other]);
                let straight = recognize_curve(&shell.edges[edge].curve, slack);
                let reaches = (q - p).dot(by) < 0.0 || (q - p).length() > by.length() + slack;
                if below.next().is_some()
                    || straight != CurveShape::Line
                    || (q - p).reject_from(n).length() > slack
                    || !reaches
                {
                    return None;
                }
                changed.push(edge);
            }
            shell.vertices[vertex] = point(p + by);
        }
    }
    // Anything else on a wall between the old place and the new one, across
    // the width of the face.
    let (x, y) = (
        n.any_orthonormal_vector(),
        n.cross(n.any_orthonormal_vector()),
    );
    let bounds = |points: &[DVec3]| {
        let mut bounds = Bounds::empty();
        for p in points {
            bounds.add(DVec3::new(p.dot(x), p.dot(y), level(*p)));
        }
        bounds
    };
    let outline: Vec<DVec3> = outlines
        .iter()
        .flatten()
        .flat_map(|used| brep::sample(&shell.edges[used.index].curve, 32))
        .collect();
    let mut way = bounds(&outline);
    way.min += DVec3::new(-slack, -slack, distance.min(0.0) + slack);
    way.max += DVec3::new(slack, slack, distance.max(0.0) - slack);
    let on_walls = walls
        .iter()
        .flat_map(|wall| shell.faces[*wall].boundaries.iter().flatten())
        .filter(|used| !changed.contains(&used.index));
    for used in on_walls {
        let samples = brep::sample(&shell.edges[used.index].curve, 32);
        if samples
            .windows(2)
            .any(|pair| !bounds(pair).disjoint(&way, 0.0))
        {
            return None;
        }
    }
    let place = Matrix4::from_translation(vector(by));
    for index in changed.drain(..).skip(outlines.iter().flatten().count()) {
        let (a, b) = shell.edges[index].vertices;
        shell.edges[index].curve = line_curve(dvec(shell.vertices[a]), dvec(shell.vertices[b]));
    }
    let up = |vertex: usize, forward: bool| {
        riser[vertex].map(|(_, index)| EdgeUse {
            index,
            orientation: forward,
        })
    };
    let mut moved = outlines.clone();
    for ((wire, neighbours), moved) in outlines.iter().zip(&neighbours).zip(&mut moved) {
        for ((used, (other, kind)), moved) in wire.iter().zip(neighbours).zip(moved) {
            let (from, to) = brep::ends(shell, *used);
            let new = |vertex: usize| riser[vertex].map_or(vertex, |(new, _)| new);
            match kind {
                Beside::Wall => {
                    let edge = &mut shell.edges[used.index];
                    edge.vertices = (new(edge.vertices.0), new(edge.vertices.1));
                    edge.curve = edge.curve.transformed(place);
                    for wire in &mut shell.faces[*other].boundaries {
                        let Some(at) = wire.iter().position(|u| u.index == used.index) else {
                            continue;
                        };
                        let back = wire[at];
                        let through = [up(to, true), Some(back), up(from, false)];
                        wire.splice(at..=at, through.into_iter().flatten());
                    }
                }
                Beside::Level => {
                    let [a, b, c, e] =
                        [from, to, new(to), new(from)].map(|vertex| dvec(shell.vertices[vertex]));
                    shell.edges.push(Edge {
                        vertices: (new(from), new(to)),
                        curve: line_curve(e, c),
                    });
                    let top = shell.edges.len() - 1;
                    let turned = |orientation: bool| EdgeUse {
                        index: top,
                        orientation,
                    };
                    let m = newell(&[a, b, c, e]).try_normalize()?;
                    let step = Shape::Plane { n: m, d: m.dot(a) };
                    shell.faces.push(Face {
                        boundaries: vec![vec![
                            *used,
                            up(to, true)?,
                            turned(false),
                            up(from, false)?,
                        ]],
                        orientation: true,
                        surface: step.surface((a + b + c + e) * 0.25, size)?,
                    });
                    *moved = turned(true);
                }
            }
        }
    }
    shell.faces[face].boundaries = moved;
    shell.faces[face].surface = shell.faces[face].surface.transformed(place);
    for &wall in &walls {
        let Shape::Cylinder { o, a, r, .. } = shapes[wall] else {
            continue;
        };
        // Round surfaces end somewhere, so a taller wall needs a new one.
        let points: Vec<DVec3> = shell.faces[wall]
            .boundaries
            .iter()
            .flatten()
            .flat_map(|used| brep::sample(&shell.edges[used.index].curve, 8))
            .collect();
        let aside = |p: &DVec3| (*p - o).reject_from(a).normalize_or_zero();
        let toward = points.iter().map(aside).sum::<DVec3>() / points.len() as f64;
        let toward = (toward.length() > 0.02).then(|| toward.normalize())?;
        let middle = points.iter().map(|p| (*p - o).dot(a)).sum::<f64>() / points.len() as f64;
        let probe = o + a * middle + toward * r;
        shell.faces[wall].surface = shapes[wall].surface(probe, size + distance.abs())?;
    }
    Some(walls)
}
