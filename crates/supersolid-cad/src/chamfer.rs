//! Chamfers made by editing the flat faces around the picked edges.
//!
//! A chamfer between two flat faces is one more plane that takes a slice off
//! the body. Cutting the slices with booleans fails where two of them meet at
//! a corner: the second tool then touches the face the first one left in a
//! point, and whether truck finds its way through that is a matter of chance.
//! Here every plane trims the straight edges it crosses, and the faces along
//! those get one new edge each, so that corners are mitred exactly and the
//! same part always comes out the same.
use crate::KernelError;
use crate::analytic::{CurveShape, Shape, line_curve, recognize_curve};
use crate::body::Body;
use crate::brep::{self, Edge, EdgeUse, Face, Shell};
use crate::geom::{TriMesh, dvec, point};
use glam::DVec3;

/// The plane that takes one picked edge off.
struct Slice {
    shell: usize,
    edge: usize,
    /// Everything with `n·p > d` near the edge goes.
    n: DVec3,
    d: f64,
    /// The planes of the two faces at the edge.
    beside: [(DVec3, f64); 2],
    /// One end of the edge, its direction and its length.
    from: DVec3,
    along: DVec3,
    length: f64,
}

/// Chamfer the edges between the given points. `None` when something else
/// reaches into a slice, such as a hole close to an edge: that takes a cut.
pub(crate) fn chamfer(
    body: &Body,
    picks: &[(DVec3, DVec3)],
    distance: f64,
) -> Result<Option<Body>, KernelError> {
    let size = body.size();
    let mut shells = brep::lists(body)?;
    let mut slices: Vec<Slice> = Vec::with_capacity(picks.len());
    for pick in picks {
        let (shell, edge) = find(&shells, *pick, size * 1.0e-5).ok_or_else(|| {
            KernelError::new(
                "a chamfered edge no longer exists",
                "An earlier edit changed it · Pick the edge again",
            )
        })?;
        if slices.iter().all(|s| (s.shell, s.edge) != (shell, edge)) {
            slices.push(plan(&shells, shell, edge, distance, size)?);
        }
    }
    if !slices.iter().all(|slice| solid_below(&shells, slice, size)) {
        return Ok(None);
    }
    let corners: Vec<usize> = shells.iter().map(|shell| shell.vertices.len()).collect();
    for slice in &slices {
        let first_new = corners[slice.shell];
        if take_off(&mut shells[slice.shell], slice, first_new, size).is_none() {
            return Ok(None);
        }
    }
    // The new faces are as they stay only after the last slice.
    let mut added = TriMesh::default();
    for slice in &slices {
        for face in &shells[slice.shell].faces {
            if matches!(
                plane_of(face, size),
                Some((n, d)) if n.distance(slice.n) < 1.0e-6 && (d - slice.d).abs() < size * 1.0e-7
            ) {
                add_inside(&mut added, &shells[slice.shell], face);
            }
        }
    }
    let before = body.trimesh(body.tolerance(1.0e-3, 0.2))?;
    if before.edges_cross(&added) || added.edges_cross(&before) {
        return Ok(None);
    }
    let Ok(result) = brep::close(shells, body.min_radius) else {
        return Ok(None);
    };
    let after = result.trimesh(result.tolerance(1.0e-3, 0.2))?.volume();
    Ok((after > 0.0 && after < before.volume()).then_some(result))
}

/// Whether two of the edges end in the same corner.
pub(crate) fn share_a_corner(body: &Body, picks: &[(DVec3, DVec3)]) -> bool {
    let near = body.size() * 1.0e-5;
    let meet = |a: &(DVec3, DVec3), b: &(DVec3, DVec3)| {
        [a.0, a.1]
            .iter()
            .any(|p| p.distance(b.0) <= near || p.distance(b.1) <= near)
    };
    picks
        .iter()
        .enumerate()
        .any(|(k, a)| picks[..k].iter().any(|b| meet(a, b)))
}

fn too_long() -> KernelError {
    KernelError::new(
        "the chamfer distance is larger than the edge",
        "Use a smaller distance",
    )
}

fn find(shells: &[Shell], (a, b): (DVec3, DVec3), near: f64) -> Option<(usize, usize)> {
    shells.iter().enumerate().find_map(|(index, shell)| {
        let at = |v: usize| dvec(shell.vertices[v]);
        let edge = shell.edges.iter().position(|edge| {
            let (p, q) = (at(edge.vertices.0), at(edge.vertices.1));
            (p.distance(a) <= near && q.distance(b) <= near)
                || (p.distance(b) <= near && q.distance(a) <= near)
        })?;
        Some((index, edge))
    })
}

fn plane_of(face: &Face, size: f64) -> Option<(DVec3, f64)> {
    match crate::analytic::recognize(&face.surface, size) {
        Shape::Plane { n, d } => Some((n, d)),
        _ => None,
    }
}

fn plan(
    shells: &[Shell],
    index: usize,
    edge: usize,
    distance: f64,
    size: f64,
) -> Result<Slice, KernelError> {
    let shell = &shells[index];
    let used = &brep::edge_faces(shell)[edge];
    let &[(f1, forward), (f2, _)] = used.as_slice() else {
        return Err(KernelError::new(
            "a chamfered edge is not shared by two faces",
            "",
        ));
    };
    let plane = |face: usize| plane_of(&shell.faces[face], size);
    let (Some((n1, d1)), Some((n2, d2))) = (plane(f1), plane(f2)) else {
        return Err(KernelError::new(
            "chamfer works on edges between flat faces",
            "Pick a straight edge between two planar faces",
        ));
    };
    let ends = brep::ends(
        shell,
        EdgeUse {
            index: edge,
            orientation: forward,
        },
    );
    let (a, b) = (dvec(shell.vertices[ends.0]), dvec(shell.vertices[ends.1]));
    let length = a.distance(b);
    let e = (b - a).normalize_or_zero();
    if n1.dot(e).abs() > 1.0e-6 || n2.dot(e).abs() > 1.0e-6 || n1.dot(n2) > 0.999 {
        return Err(KernelError::new(
            "chamfer works on straight edges between faces meeting at an angle",
            "",
        ));
    }
    // Loops run counter-clockwise, so each face lies left of its own use.
    let (t1, t2) = (n1.cross(e).normalize(), e.cross(n2).normalize());
    if t1.dot(n2) >= 0.0 {
        return Err(KernelError::new(
            "chamfer supports convex edges only",
            "Pick an outside edge",
        ));
    }
    if distance >= length || distance * 2.0 >= size {
        return Err(too_long());
    }
    // The slice must leave the body at both ends of the edge.
    for (vertex, outward) in [(ends.0, -e), (ends.1, e)] {
        for (index, face) in shell.faces.iter().enumerate() {
            let touches = || {
                face.boundaries.iter().flatten().any(|used| {
                    let (a, b) = shell.edges[used.index].vertices;
                    a == vertex || b == vertex
                })
            };
            if index == f1 || index == f2 || !touches() {
                continue;
            }
            if !matches!(plane(index), Some((n, _)) if n.dot(outward) > 0.2) {
                return Err(KernelError::new(
                    "chamfer supports edges ending at convex corners",
                    "Pick an edge whose ends meet outside faces",
                ));
            }
        }
    }
    let n = (-(t1 + t2)).reject_from(t1 - t2).normalize_or_zero();
    if n == DVec3::ZERO || !distance.is_finite() {
        return Err(too_long());
    }
    Ok(Slice {
        shell: index,
        edge,
        n,
        d: n.dot(a + t1 * distance),
        beside: [(n1, d1), (n2, d2)],
        from: a,
        along: e,
        length,
    })
}

/// Whether the body is solid where the slice comes off, as far as corners of
/// other faces show it. Voids need not reach the surface anywhere.
fn solid_below(shells: &[Shell], slice: &Slice, size: f64) -> bool {
    let slack = size * 1.0e-7;
    shells
        .iter()
        .flat_map(|shell| &shell.vertices)
        .all(|vertex| {
            let p = dvec(*vertex);
            let along = (p - slice.from).dot(slice.along);
            slice.n.dot(p) - slice.d <= slack
                || slice.beside.iter().any(|(n, d)| n.dot(p) - d >= -slack)
                || along <= slack
                || along >= slice.length - slack
        })
}

/// Trim a shell with the plane of `slice`, as far as what is outside of it
/// hangs together with the picked edge. Corners from `first_new` on come from
/// earlier slices. `None` when anything but straight edges and flat corners
/// is in the way; the shell is of no use then.
fn take_off(shell: &mut Shell, slice: &Slice, first_new: usize, size: f64) -> Option<()> {
    let slack = size * 1.0e-7;
    let level = |p: DVec3| slice.n.dot(p) - slice.d;
    let depth = level(slice.from);
    // Corners outside the plane, from the picked edge on.
    let uses = brep::edge_faces(shell);
    let mut at_vertex = vec![Vec::new(); shell.vertices.len()];
    for (index, edge) in shell.edges.iter().enumerate() {
        if !uses[index].is_empty() {
            at_vertex[edge.vertices.0].push(index);
            at_vertex[edge.vertices.1].push(index);
        }
    }
    let mut gone = vec![false; shell.vertices.len()];
    let mut open = if uses[slice.edge].is_empty() {
        // Slices beside it took the whole edge. This one takes what they left
        // of the corners between them.
        let inside = |p: DVec3| {
            let along = (p - slice.from).dot(slice.along);
            level(p) > slack
                && slice.beside.iter().all(|(n, d)| n.dot(p) - d <= slack)
                && (-slack..=slice.length + slack).contains(&along)
        };
        let left = (first_new..shell.vertices.len())
            .filter(|v| !at_vertex[*v].is_empty() && inside(dvec(shell.vertices[*v])));
        left.collect()
    } else {
        let (a, b) = shell.edges[slice.edge].vertices;
        vec![a, b]
    };
    if open.is_empty() {
        return Some(());
    }
    while let Some(vertex) = open.pop() {
        if std::mem::replace(&mut gone[vertex], true) {
            continue;
        }
        if level(dvec(shell.vertices[vertex])) <= slack {
            return None;
        }
        for &index in &at_vertex[vertex] {
            let edge = &shell.edges[index];
            if recognize_curve(&edge.curve, slack) != CurveShape::Line {
                return None;
            }
            let (a, b) = edge.vertices;
            let next = if a == vertex { b } else { a };
            if level(dvec(shell.vertices[next])) > slack {
                open.push(next);
            }
        }
    }
    // Edges across the plane end on it; those outside of it go.
    let mut dead = vec![false; shell.edges.len()];
    for index in 0..shell.edges.len() {
        let (a, b) = shell.edges[index].vertices;
        if uses[index].is_empty() || !(gone[a] || gone[b]) {
            continue;
        }
        let (p, q) = (dvec(shell.vertices[a]), dvec(shell.vertices[b]));
        let kept = if gone[a] { b } else { a };
        let (lost, stays) = if gone[a] { (p, q) } else { (q, p) };
        if gone[kept] || level(stays).abs() <= slack {
            dead[index] = true;
            continue;
        }
        let on = stays + (lost - stays) * (level(stays) / (level(stays) - level(lost)));
        shell.vertices.push(point(on));
        let new = shell.vertices.len() - 1;
        shell.edges[index] = if gone[a] {
            Edge {
                vertices: (new, b),
                curve: line_curve(on, q),
            }
        } else {
            Edge {
                vertices: (a, new),
                curve: line_curve(p, on),
            }
        };
    }
    // Close the outlines along the plane.
    let mut outline: Vec<EdgeUse> = Vec::new();
    let mut removed = vec![false; shell.faces.len()];
    for face in 0..shell.faces.len() {
        let mut wires = shell.faces[face].boundaries.clone();
        let mut closed_with = None;
        for wire in &mut wires {
            wire.retain(|used| !dead[used.index]);
            let mut whole: Vec<EdgeUse> = Vec::with_capacity(wire.len() + 1);
            for (k, used) in wire.iter().enumerate() {
                whole.push(*used);
                let from = brep::ends(shell, *used).1;
                let to = brep::ends(shell, wire[(k + 1) % wire.len()]).0;
                if from == to {
                    continue;
                }
                let line = line_curve(dvec(shell.vertices[from]), dvec(shell.vertices[to]));
                shell.edges.push(Edge {
                    vertices: (from, to),
                    curve: line,
                });
                let new = EdgeUse {
                    index: shell.edges.len() - 1,
                    orientation: true,
                };
                whole.push(new);
                // One slice takes one corner off each outline.
                if closed_with.replace(new).is_some() {
                    return None;
                }
            }
            *wire = whole;
        }
        if wires[0].is_empty() {
            // The whole face was outside.
            if wires.len() > 1 {
                return None;
            }
            removed[face] = true;
            continue;
        }
        if wires.iter().any(Vec::is_empty) {
            return None;
        }
        if let Some(new) = closed_with {
            // Nothing is left of a face whose remaining edges are in the plane.
            let mut others = wires.iter().flatten().filter(|u| u.index != new.index);
            if others.clone().all(|used| {
                let edge = &shell.edges[used.index];
                level(dvec(shell.vertices[edge.vertices.0])).abs() <= slack
                    && level(dvec(shell.vertices[edge.vertices.1])).abs() <= slack
                    && recognize_curve(&edge.curve, slack) == CurveShape::Line
            }) {
                removed[face] = true;
                outline.extend(others.by_ref());
                continue;
            }
            if reaches_in(shell, &wires, new, slice, depth, slack) {
                return None;
            }
            outline.push(EdgeUse {
                index: new.index,
                orientation: false,
            });
        }
        shell.faces[face].boundaries = wires;
    }
    let mut kept = removed.iter().map(|gone| !gone);
    shell.faces.retain(|_| kept.next().unwrap_or(true));
    let wires = brep::loops(shell, &outline).filter(|wires| wires.len() == 1)?;
    if wires[0].len() < 3 {
        return None;
    }
    let corners: DVec3 = wires[0]
        .iter()
        .map(|used| dvec(shell.vertices[brep::ends(shell, *used).0]))
        .sum();
    let (n, d) = (slice.n, slice.d);
    let surface = Shape::Plane { n, d }.surface(corners / wires[0].len() as f64, size)?;
    shell.faces.push(Face {
        boundaries: wires,
        orientation: true,
        surface,
    });
    Some(())
}

/// Whether an outline of a trimmed face still runs through the strip between
/// the new edge and the picked one, `depth` outside of it.
fn reaches_in(
    shell: &Shell,
    wires: &[Vec<EdgeUse>],
    new: EdgeUse,
    slice: &Slice,
    depth: f64,
    slack: f64,
) -> bool {
    let (from, to) = shell.edges[new.index].vertices;
    let (from, to) = (dvec(shell.vertices[from]), dvec(shell.vertices[to]));
    let length = from.distance(to);
    let along = (to - from).normalize_or_zero();
    wires.iter().flatten().any(|used| {
        if used.index == new.index {
            return false;
        }
        let curve = &shell.edges[used.index].curve;
        let straight = recognize_curve(curve, slack) == CurveShape::Line;
        let samples = brep::sample(curve, if straight { 1 } else { 96 });
        samples.windows(2).any(|pair| {
            // Curves bulge a little between the samples.
            let bulge = if straight {
                -slack
            } else {
                pair[0].distance(pair[1]) * 0.02
            };
            let height = |p: DVec3| slice.n.dot(p) - slice.d;
            let place = |p: DVec3| (p - from).dot(along);
            let mut part = (0.0_f64, 1.0_f64);
            for (a, b, low, high) in [
                (height(pair[0]), height(pair[1]), -bulge, depth + bulge),
                (place(pair[0]), place(pair[1]), -bulge, length + bulge),
            ] {
                if (b - a).abs() <= f64::MIN_POSITIVE {
                    if a <= low || a >= high {
                        return false;
                    }
                    continue;
                }
                let (s, t) = ((low - a) / (b - a), (high - a) / (b - a));
                part = (part.0.max(s.min(t)), part.1.min(s.max(t)));
            }
            part.0 < part.1
        })
    })
}

/// Triangles over a flat face with a convex outline, clear of its edges.
fn add_inside(mesh: &mut TriMesh, shell: &Shell, face: &Face) {
    let corners: Vec<DVec3> = face.boundaries[0]
        .iter()
        .map(|used| dvec(shell.vertices[brep::ends(shell, *used).0]))
        .collect();
    let middle = corners.iter().sum::<DVec3>() / corners.len() as f64;
    let first = mesh.positions.len() as u32;
    let count = corners.len() as u32;
    mesh.positions.push(middle);
    let inset = |p: &DVec3| middle + (*p - middle) * (1.0 - 1.0e-4);
    mesh.positions.extend(corners.iter().map(inset));
    for k in 0..count {
        mesh.triangles
            .push([first, first + 1 + k, first + 1 + (k + 1) % count]);
        mesh.faces.push(0);
    }
}
