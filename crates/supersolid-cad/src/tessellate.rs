//! B-rep → Supersolid mesh.
//!
//! `Mesh::groups` numbers the faces a person sees and picks: B-rep faces that
//! lie on one analytic surface, such as the patches truck makes a cylinder's
//! side from, are one group. A fillet and the flat side it runs into are two,
//! however smooth the seam between them.
//!
//! The renderer averages normals over shared vertices. Groups that meet at a
//! crease therefore have vertices of their own, and groups that run into each
//! other smoothly share them, which keeps the seam invisible when shaded.
use crate::KernelError;
use crate::analytic::Shape;
use crate::body::Body;
use crate::brep::root;
use crate::facets::{Detail, Facets};
use crate::protocol::{FaceInfo, SurfaceKind};
use crate::units::{metres3, square_metres};
use glam::{DVec3, Vec3};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use supersolid_core::{Mesh, TessellationQuality};

/// Triangle budget for one part; coarser tolerances are tried beyond it.
const MAX_TRIANGLES: usize = 1_500_000;
/// Faces whose normals agree within this angle all along a seam run into each
/// other smoothly.
const SMOOTH_COS: f64 = 0.999_4; // ≈ 2°

pub(crate) struct Tessellation {
    pub mesh: Mesh,
    pub faces: Vec<FaceInfo>,
    /// B-rep faces the kernel could not tessellate.
    pub missing_faces: usize,
    /// Edges of the mesh with a face on one side only.
    pub open_edges: usize,
}

/// Tessellate for display, with face groups.
pub(crate) fn tessellate(
    body: &Body,
    quality: TessellationQuality,
) -> Result<Tessellation, KernelError> {
    let mut detail = Detail {
        chord: body.size() * quality.chord_fraction(),
        angle: quality.max_angle(),
    };
    for _ in 0..4 {
        let facets = display_facets(body, detail)?;
        if facets.triangles.len() <= MAX_TRIANGLES {
            return group_faces(&facets);
        }
        detail.chord *= 2.5;
        detail.angle *= 1.6;
    }
    Err(KernelError::new(
        "The part is too detailed to display",
        "Choose a coarser tessellation quality",
    ))
}

/// Triangles of a body that stay apart and keep an area once their corners
/// are stored in single precision.
fn display_facets(body: &Body, detail: Detail) -> Result<Facets, KernelError> {
    let mut facets = Facets::new(body, detail)?;
    // Adding zero turns -0 into 0, which has other bits.
    facets.merge_points(|p| (metres3(p) + Vec3::ZERO).to_array().map(f32::to_bits));
    collapse_slivers(&mut facets);
    Ok(facets)
}

/// The lines along which two B-rep faces meet.
fn seams(facets: &Facets) -> BTreeMap<(u32, u32), Vec<[u32; 2]>> {
    let mut open: HashMap<(u32, u32), u32> = HashMap::new();
    let mut seams: BTreeMap<(u32, u32), Vec<[u32; 2]>> = BTreeMap::new();
    for &(face, corners) in &facets.triangles {
        for k in 0..3 {
            let (a, b) = (corners[k], corners[(k + 1) % 3]);
            match open.remove(&(b, a)) {
                Some(other) if other != face => seams
                    .entry((face.min(other), face.max(other)))
                    .or_default()
                    .push([a, b]),
                Some(_) => {}
                None => {
                    open.insert((a, b), face);
                }
            }
        }
    }
    seams
}

/// Whether two faces run into each other without a crease along a seam.
fn is_smooth(facets: &Facets, (f, g): (u32, u32), seam: &[[u32; 2]]) -> bool {
    seam.iter().flatten().all(|&vertex| {
        match (facets.normal(f, vertex), facets.normal(g, vertex)) {
            (Some(n), Some(m)) => n.dot(m) > SMOOTH_COS,
            _ => false,
        }
    })
}

fn group_faces(facets: &Facets) -> Result<Tessellation, KernelError> {
    let size = {
        let mut bounds = crate::geom::Bounds::empty();
        facets.points.iter().for_each(|p| bounds.add(*p));
        bounds.diagonal()
    };
    let seams = seams(facets);
    let mut parent: Vec<usize> = (0..facets.shapes.len()).collect();
    for (&(f, g), seam) in &seams {
        let (a, b) = (facets.shapes[f as usize], facets.shapes[g as usize]);
        // Freeform faces have no shape to compare.
        let one = match (a, b) {
            (Shape::Free, Shape::Free) => is_smooth(facets, (f, g), seam),
            _ => a.same(&b, size),
        };
        if one {
            let (f, g) = (root(&mut parent, f as usize), root(&mut parent, g as usize));
            parent[f.max(g)] = f.min(g);
        }
    }
    // Groups in face order, each with its faces and triangles.
    let mut group_of_root: HashMap<usize, u32> = HashMap::new();
    let mut groups: Vec<(Vec<u32>, Vec<[u32; 3]>)> = Vec::new();
    let mut group_of_face = vec![0; facets.shapes.len()];
    for &(face, corners) in &facets.triangles {
        let root = root(&mut parent, face as usize);
        let group = *group_of_root.entry(root).or_insert_with(|| {
            groups.push(Default::default());
            groups.len() as u32 - 1
        });
        group_of_face[face as usize] = group;
        let (members, triangles) = &mut groups[group as usize];
        if members.last() != Some(&face) {
            members.push(face);
        }
        triangles.push(corners);
    }
    // Every group has its own copy of a point, except along smooth seams.
    let mut corner_of: HashMap<(u32, u32), usize> = HashMap::new();
    let mut corners: Vec<usize> = Vec::new();
    let mut corner = |vertex: u32, group: u32, corners: &mut Vec<usize>| {
        *corner_of.entry((vertex, group)).or_insert_with(|| {
            corners.push(corners.len());
            corners.len() - 1
        })
    };
    for (&(f, g), seam) in &seams {
        let (a, b) = (group_of_face[f as usize], group_of_face[g as usize]);
        if a != b && is_smooth(facets, (f, g), seam) {
            for &vertex in seam.iter().flatten() {
                let (a, b) = (
                    corner(vertex, a, &mut corners),
                    corner(vertex, b, &mut corners),
                );
                let (a, b) = (root(&mut corners, a), root(&mut corners, b));
                corners[a.max(b)] = a.min(b);
            }
        }
    }
    let mut mesh = Mesh::default();
    let mut infos = Vec::with_capacity(groups.len());
    let mut vertex_of: HashMap<usize, u32> = HashMap::new();
    for (group, (members, triangles)) in (0..).zip(groups) {
        let shape = facets.shapes[members[0] as usize];
        let mut area = 0.0;
        let mut normal_sum = DVec3::ZERO;
        let mut largest = (0.0, DVec3::ZERO, DVec3::ZERO);
        let mut normals = Vec::with_capacity(triangles.len());
        for triangle in triangles {
            let [a, b, c] = triangle.map(|i| facets.points[i as usize]);
            let cross = (b - a).cross(c - a);
            let triangle_area = cross.length() * 0.5;
            area += triangle_area;
            normal_sum += cross;
            normals.push(cross.normalize_or_zero());
            if triangle_area > largest.0 {
                largest = (triangle_area, (a + b + c) / 3.0, cross.normalize_or_zero());
            }
            let indices = triangle.map(|i| {
                let corner = corner(i, group, &mut corners);
                let corner = root(&mut corners, corner);
                *vertex_of.entry(corner).or_insert_with(|| {
                    mesh.positions.push(metres3(facets.points[i as usize]));
                    mesh.positions.len() as u32 - 1
                })
            });
            mesh.faces.push(indices.to_vec());
            mesh.groups.push(group);
        }
        let average = normal_sum.normalize_or_zero();
        let planar = match shape {
            Shape::Plane { .. } => true,
            Shape::Free => normals.iter().all(|n| n.dot(average) > 1.0 - 1.0e-6),
            _ => false,
        };
        infos.push(FaceInfo {
            kind: if planar {
                SurfaceKind::Planar
            } else {
                SurfaceKind::Curved
            },
            brep_faces: members,
            point: metres3(largest.1),
            normal: match shape.distance(largest.1) {
                Some((_, normal)) => normal,
                None if planar => average,
                None => largest.2,
            }
            .as_vec3(),
            area: square_metres(area),
            shape: None,
        });
    }
    if mesh.faces.is_empty() {
        return Err(KernelError::new(
            "The part could not be tessellated",
            "Simplify the last feature or choose another tessellation quality",
        ));
    }
    mesh.validate().map_err(|error| {
        KernelError::new(
            format!("The part tessellation is invalid ({error})"),
            "Try another tessellation quality",
        )
    })?;
    Ok(Tessellation {
        mesh,
        faces: infos,
        missing_faces: facets.missing,
        open_edges: facets.open,
    })
}

/// Twice a triangle's area over its squared longest edge below which it is a
/// sliver: its corners are on one line as far as single precision can tell.
/// Twice what [`Mesh::validate`] refuses, which computes in single precision.
const SLIVER: f64 = 2.0e-6;
/// The shortest edge of a sliver, compared to its longest, that is an edge
/// of its own and not the same point twice. Triangles across a shorter one
/// are slivers whichever way they are split.
const NEEDLE: f64 = 1.0e-5;

/// The triangles on the left of directed edges. More than one can be there
/// where parts of a surface that nearly touch were rounded onto each other.
#[derive(Default)]
struct Sides {
    first: HashMap<(u32, u32), usize>,
    more: HashMap<(u32, u32), Vec<usize>>,
}

impl Sides {
    fn edges([a, b, c]: [u32; 3]) -> [(u32, u32); 3] {
        [(a, b), (b, c), (c, a)]
    }

    fn add(&mut self, corners: [u32; 3], triangle: usize) {
        for edge in Self::edges(corners) {
            match self.first.entry(edge) {
                Entry::Vacant(entry) => _ = entry.insert(triangle),
                Entry::Occupied(_) => self.more.entry(edge).or_default().push(triangle),
            }
        }
    }

    fn remove(&mut self, corners: [u32; 3], triangle: usize) {
        for edge in Self::edges(corners) {
            let more = self.more.get_mut(&edge);
            if self.first.get(&edge) != Some(&triangle) {
                if let Some(more) = more {
                    more.retain(|t| *t != triangle);
                }
            } else if let Some(next) = more.and_then(Vec::pop) {
                self.first.insert(edge, next);
            } else {
                self.first.remove(&edge);
            }
        }
    }

    fn at(&self, edge: (u32, u32)) -> impl Iterator<Item = usize> {
        let more = self.more.get(&edge).into_iter().flatten();
        self.first.get(&edge).into_iter().chain(more).copied()
    }

    /// A triangle with these corners.
    fn find(&self, corners: [u32; 3]) -> Option<usize> {
        let [first, second, third] = Self::edges(corners);
        self.at(first)
            .find(|t| self.at(second).any(|u| u == *t) && self.at(third).any(|u| u == *t))
    }
}

/// The corner opposite the longest edge of a triangle whose corners lie on
/// one line, and the length of that edge.
fn sliver(points: &[DVec3], corners: [u32; 3]) -> Option<(usize, f64)> {
    let [a, b, c] = corners.map(|i| points[i as usize]);
    let opposite = [
        b.distance_squared(c),
        c.distance_squared(a),
        a.distance_squared(b),
    ];
    let apex = (0..3).max_by(|i, j| opposite[*i].total_cmp(&opposite[*j]))?;
    let longest = opposite[apex];
    ((b - a).cross(c - a).length() <= SLIVER * longest).then_some((apex, longest.sqrt()))
}

/// The two corners of a sliver that are as good as one point.
fn needle(points: &[DVec3], corners: [u32; 3]) -> Option<[u32; 2]> {
    let (apex, longest) = sliver(points, corners)?;
    let [c, a, b] = [0, 1, 2].map(|k| corners[(apex + k) % 3]);
    let length = |v: u32| points[c as usize].distance(points[v as usize]);
    let near = if length(a) < length(b) { a } else { b };
    (length(near) <= NEEDLE * longest).then_some([c.min(near), c.max(near)])
}

/// Remove triangles whose corners lie on one line without leaving a gap.
fn collapse_slivers(facets: &mut Facets) {
    // Judge the positions that will be stored.
    let stored: Vec<DVec3> = facets
        .points
        .iter()
        .map(|p| metres3(*p).as_dvec3())
        .collect();
    let is_sliver = |(_, corners): &(u32, [u32; 3])| sliver(&stored, *corners).is_some();
    if !facets.triangles.iter().any(is_sliver) {
        return;
    }
    // Splitting slivers can make new needles.
    const ROUNDS: usize = 8;
    for round in 1..=ROUNDS {
        let mut merged: Vec<u32> = (0..facets.points.len() as u32).collect();
        let mut taken = vec![false; merged.len()];
        for [keep, drop] in facets
            .triangles
            .iter()
            .filter_map(|(_, corners)| needle(&stored, *corners))
        {
            // One at a time, so that a row of points stays where it is.
            if !taken[keep as usize] && !taken[drop as usize] {
                taken[keep as usize] = true;
                taken[drop as usize] = true;
                merged[drop as usize] = keep;
            }
        }
        if taken.contains(&true) {
            facets.replace_points(&merged);
        }
        if !split_slivers(&stored, &mut facets.triangles, round == ROUNDS) {
            break;
        }
    }
    facets.count_open();
}

/// Split the triangles beside slivers. Dropping a sliver alone would leave a
/// crack between the neighbour across its longest edge and the two across its
/// short ones, so that neighbour is split at the third corner instead, even
/// when it belongs to another face. Returns whether needles are left, unless
/// this is the `last` time.
fn split_slivers(points: &[DVec3], triangles: &mut Vec<(u32, [u32; 3])>, last: bool) -> bool {
    let mut pending: Vec<usize> = (0..triangles.len())
        .filter(|&t| sliver(points, triangles[t].1).is_some())
        .collect();
    if pending.is_empty() {
        return false;
    }
    let mut needles = false;
    let mut sides = Sides::default();
    for (t, (_, corners)) in triangles.iter().enumerate() {
        sides.add(*corners, t);
    }
    let mut removed = vec![false; triangles.len()];
    let mut budget = pending.len() * 8 + 64;
    while let Some(t) = pending.pop() {
        let corners = triangles[t].1;
        let Some((apex, _)) = sliver(points, corners).filter(|_| !removed[t]) else {
            continue;
        };
        if !last && needle(points, corners).is_some() {
            needles = true;
            continue;
        }
        let [c, a, b] = [0, 1, 2].map(|k| corners[(apex + k) % 3]);
        removed[t] = true;
        sides.remove(corners, t);
        // The neighbour folded back onto the sliver cancels it.
        if let Some(back) = sides.find([a, c, b]) {
            removed[back] = true;
            sides.remove(triangles[back].1, back);
            continue;
        }
        let Some(n) = sides.at((b, a)).next().filter(|_| budget > 0) else {
            continue;
        };
        budget -= 1;
        let (face, other) = triangles[n];
        let Some(d) = other.into_iter().find(|v| *v != a && *v != b) else {
            continue;
        };
        removed[n] = true;
        sides.remove(other, n);
        for piece in [[c, a, d], [b, c, d]] {
            // Where only three triangles meet at `a` or `b`, the third is the
            // back of one piece. Both go, and the corner with them.
            let [p, q, r] = piece;
            if let Some(back) = sides.find([p, r, q]) {
                removed[back] = true;
                sides.remove(triangles[back].1, back);
                continue;
            }
            let index = triangles.len();
            triangles.push((face, piece));
            removed.push(false);
            sides.add(piece, index);
            if sliver(points, piece).is_some() {
                pending.push(index);
            }
        }
    }
    let mut index = 0;
    triangles.retain(|_| {
        index += 1;
        !removed[index - 1]
    });
    // Keep each face's triangles together.
    triangles.sort_by_key(|(face, _)| *face);
    needles
}

/// Bake a body into an editable polygon mesh: hole-free planar faces become
/// single n-gons, curved faces stay triangles, and all faces share welded
/// vertices so polygon tools see one connected surface.
pub(crate) fn editable_mesh(
    body: &Body,
    quality: TessellationQuality,
) -> Result<Mesh, KernelError> {
    let detail = Detail {
        chord: body.size() * quality.chord_fraction(),
        angle: quality.max_angle(),
    };
    let joined = display_facets(body, detail)?;
    let mut polygons: Vec<Vec<u32>> = Vec::new();
    for face in joined.triangles.chunk_by(|a, b| a.0 == b.0) {
        let triangles: Vec<[u32; 3]> = face.iter().map(|(_, corners)| *corners).collect();
        if let Some(ngon) = planar_outline(&triangles, &joined.points) {
            polygons.push(ngon);
        } else {
            polygons.extend(triangles.iter().map(|t| t.to_vec()));
        }
    }
    let mesh = welded_mesh(&joined.points, polygons);
    if mesh.validate().is_ok() {
        return Ok(mesh);
    }
    // An n-gon touched itself after welding: fall back to triangles only.
    let triangles = joined.triangles.iter().map(|(_, t)| t.to_vec()).collect();
    let fallback = welded_mesh(&joined.points, triangles);
    fallback.validate().map_err(|error| {
        KernelError::new(
            format!("The baked mesh is invalid ({error})"),
            "Try another tessellation quality",
        )
    })?;
    Ok(fallback)
}

/// A mesh of `polygons` over the kernel points they use.
fn welded_mesh(points: &[DVec3], mut polygons: Vec<Vec<u32>>) -> Mesh {
    let mut vertex_of = vec![u32::MAX; points.len()];
    let mut positions: Vec<Vec3> = Vec::new();
    for corner in polygons.iter_mut().flatten() {
        let vertex = &mut vertex_of[*corner as usize];
        if *vertex == u32::MAX {
            *vertex = positions.len() as u32;
            positions.push(metres3(points[*corner as usize]));
        }
        *corner = *vertex;
    }
    Mesh::new(positions, polygons)
}

/// The single boundary loop of a planar triangle fan, when there is exactly one.
fn planar_outline(triangles: &[[u32; 3]], positions: &[DVec3]) -> Option<Vec<u32>> {
    if triangles.len() < 2 {
        return None;
    }
    let normal = |t: &[u32; 3]| {
        let [a, b, c] = t.map(|i| positions[i as usize]);
        (b - a).cross(c - a).normalize_or_zero()
    };
    let reference = normal(&triangles[0]);
    if !triangles
        .iter()
        .all(|t| normal(t).dot(reference) > 1.0 - 1.0e-6)
    {
        return None;
    }
    let mut directed: HashMap<(u32, u32), usize> = HashMap::new();
    for t in triangles {
        for k in 0..3 {
            *directed.entry((t[k], t[(k + 1) % 3])).or_default() += 1;
        }
    }
    let mut next: HashMap<u32, u32> = HashMap::new();
    for &(a, b) in directed
        .keys()
        .filter(|(a, b)| !directed.contains_key(&(*b, *a)))
    {
        if next.insert(a, b).is_some() {
            return None;
        }
    }
    let start = *next.keys().min()?;
    let mut outline = vec![start];
    let mut current = start;
    loop {
        let n = *next.get(&current)?;
        if n == start {
            break;
        }
        if outline.len() > next.len() || outline.len() >= 4096 {
            return None;
        }
        outline.push(n);
        current = n;
    }
    // Every boundary edge must belong to this one loop (no holes).
    (outline.len() == next.len()).then_some(outline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::{box_body, cylinder_body};

    #[test]
    fn cylinders_show_three_faces_with_smooth_sides() {
        let body = cylinder_body(500.0, 2000.0).unwrap();
        let tessellation = tessellate(&body, TessellationQuality::Medium).unwrap();
        // truck builds the side from several patches; they merge into one group.
        assert_eq!(
            tessellation.faces.len(),
            3,
            "{:?}",
            tessellation
                .faces
                .iter()
                .map(|f| &f.brep_faces)
                .collect::<Vec<_>>()
        );
        let curved = tessellation
            .faces
            .iter()
            .filter(|f| f.kind == SurfaceKind::Curved)
            .count();
        assert_eq!(curved, 1);
        let mesh = &tessellation.mesh;
        assert!(mesh.has_groups());
        // Only the two cap circles are drawn: no diagonals, no side seams.
        let edges = mesh.display_edges();
        for [a, b] in edges {
            let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
            assert!(
                (pa.y - pb.y).abs() < 1.0e-6 && (pa.y.abs() - 1.0).abs() < 1.0e-5,
                "edge {pa:?}–{pb:?} is not on a cap rim"
            );
        }
        // Caps and side do not share vertices (crisp creases).
        let cap_vertices: std::collections::HashSet<u32> = mesh
            .faces
            .iter()
            .zip(&mesh.groups)
            .filter(|(_, g)| tessellation.faces[**g as usize].kind == SurfaceKind::Planar)
            .flat_map(|(f, _)| f.iter().copied())
            .collect();
        let side_vertices: std::collections::HashSet<u32> = mesh
            .faces
            .iter()
            .zip(&mesh.groups)
            .filter(|(_, g)| tessellation.faces[**g as usize].kind == SurfaceKind::Curved)
            .flat_map(|(f, _)| f.iter().copied())
            .collect();
        assert!(cap_vertices.is_disjoint(&side_vertices));
    }

    /// A closed mesh of these triangles without its slivers.
    fn collapsed(points: &[DVec3], triangles: impl IntoIterator<Item = [u32; 3]>) -> Facets {
        let mut facets = Facets::default();
        facets.points = points.to_vec();
        facets.triangles = triangles.into_iter().map(|t| (0, t)).collect();
        facets.count_open();
        assert_eq!(facets.open, 0);
        collapse_slivers(&mut facets);
        facets.count_open();
        assert_eq!(facets.open, 0);
        let mut left = facets.triangles.iter();
        assert!(left.all(|(_, t)| sliver(&facets.points, *t).is_none()));
        facets
    }

    #[test]
    fn slivers_leave_no_gap_where_few_triangles_meet() {
        // The floor of a tetrahedron over `a`, `c` and `d` has a corner `b`
        // next to `c`, where only three triangles meet. The sliver between
        // `a`, `c` and `b` and the triangle behind it share both of their
        // sides with the third.
        for gap in [1.0e-5, 1.0e-3] {
            let points = [
                DVec3::ZERO,
                DVec3::X * 10.0,
                DVec3::Y * 10.0,
                DVec3::Z * 10.0,
                DVec3::X * (10.0 + gap),
            ];
            let [a, c, d, top, b] = [0, 1, 2, 3, 4];
            let walls = [[a, c, top], [c, d, top], [d, a, top]];
            for floor in [
                [[c, a, b], [b, a, d], [c, b, d]],
                // The same with the sliver at the front of the list or the back.
                [[c, b, d], [b, a, d], [c, a, b]],
            ] {
                let facets = collapsed(&points, floor.into_iter().chain(walls));
                assert_eq!(facets.triangles.len(), 4, "{:?}", facets.triangles);
                assert!(facets.triangles.iter().all(|(_, t)| !t.contains(&b)));
            }
        }
    }

    #[test]
    fn slivers_across_a_short_edge_go() {
        // The edge from `a` to `b` of a tetrahedron is a strip as wide as the
        // points `c` and `d` in its middle are apart. Its triangles are
        // slivers whichever way it is divided.
        for (gap, along) in [(4.0e-6, 0.0), (4.0e-6, 3.0e-6), (1.0e-6, 1.0e-3)] {
            let points = [
                DVec3::X * -40.0,
                DVec3::X * 40.0,
                DVec3::new(0.0, -gap, 0.0),
                DVec3::new(along, 0.0, gap),
                DVec3::new(0.0, 10.0, 30.0),
                DVec3::new(0.0, 30.0, 10.0),
            ];
            let [a, b, c, d, up, back] = [0, 1, 2, 3, 4, 5];
            let rest = [
                [a, c, back],
                [c, b, back],
                [d, a, up],
                [b, d, up],
                [a, back, up],
                [b, up, back],
            ];
            for strip in [[[c, a, d], [d, b, c]], [[c, a, b], [d, b, a]]] {
                let facets = collapsed(&points, strip.into_iter().chain(rest));
                assert!(facets.triangles.len() >= 4, "{:?}", facets.triangles);
            }
        }
    }

    #[test]
    fn baked_boolean_results_are_closed() {
        use crate::boolean::{BoolOp, boolean};
        let block = box_body(DVec3::splat(2000.0)).unwrap();
        let tool = cylinder_body(400.0, 3000.0).unwrap();
        let drilled = boolean(&block, &tool, BoolOp::Subtract).unwrap();
        let mesh = editable_mesh(&drilled, TessellationQuality::Medium).unwrap();
        crate::convert::check_closed_manifold(&mesh).unwrap();
        let display = tessellate(&drilled, TessellationQuality::Medium).unwrap();
        assert_eq!(display.faces.len(), 7);
    }

    #[test]
    fn baked_boxes_are_six_quads_and_cylinders_keep_ngon_caps() {
        let body = box_body(DVec3::new(1000.0, 2000.0, 3000.0)).unwrap();
        let mesh = editable_mesh(&body, TessellationQuality::Medium).unwrap();
        assert_eq!(mesh.faces.len(), 6);
        assert_eq!(mesh.positions.len(), 8);
        assert!(mesh.faces.iter().all(|f| f.len() == 4));
        assert!(mesh.groups.is_empty());
        let body = cylinder_body(500.0, 1000.0).unwrap();
        let mesh = editable_mesh(&body, TessellationQuality::Medium).unwrap();
        let ngons = mesh.faces.iter().filter(|f| f.len() > 4).count();
        assert_eq!(ngons, 2, "both caps become n-gons");
        // The baked volume matches the solid within the chord tolerance.
        let volume: f64 = mesh
            .triangles()
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|i| mesh.positions[i as usize].as_dvec3());
                a.dot(b.cross(c)) / 6.0
            })
            .sum();
        let exact = std::f64::consts::PI * 0.25;
        assert!((volume - exact).abs() < exact * 0.01, "{volume} vs {exact}");
        // Welded: every edge is shared by exactly two polygons.
        assert!(crate::convert::check_closed_manifold(&mesh).is_ok());
    }
    #[test]
    fn smooth_neighbours_are_separate_faces_without_a_visible_seam() {
        use supersolid_core::{Sketch, SketchCurve, SketchPlane};
        // A slot shape: two flat and two round sides that run into each other.
        let at = |x: f32, y: f32| glam::Vec2::new(x, y) * 0.001;
        let half_turn = std::f32::consts::PI;
        let arc = |x: f32, start_angle: f32| SketchCurve::Arc {
            center: at(x, 0.0),
            radius: 0.004,
            start_angle,
            sweep: half_turn,
        };
        let mut sketch = Sketch::new(SketchPlane::ground());
        sketch.entities = vec![
            SketchCurve::Line {
                start: at(-10.0, -4.0),
                end: at(10.0, -4.0),
            }
            .into(),
            arc(10.0, -half_turn * 0.5).into(),
            SketchCurve::Line {
                start: at(10.0, 4.0),
                end: at(-10.0, 4.0),
            }
            .into(),
            arc(-10.0, half_turn * 0.5).into(),
        ];
        let profiles = crate::body::sketch_profiles(&sketch, &[]).unwrap();
        let body = crate::body::extrude_profiles(&sketch.plane, &profiles, 0.0, 6.0).unwrap();
        let tessellation = tessellate(&body, TessellationQuality::Medium).unwrap();
        assert_eq!(tessellation.faces.len(), 6);
        let planar = |face: &FaceInfo| face.kind == SurfaceKind::Planar;
        assert_eq!(tessellation.faces.iter().filter(|f| planar(f)).count(), 4);
        // The sides share their vertices along the seams, and only there.
        let mesh = &tessellation.mesh;
        let mut groups: Vec<std::collections::BTreeSet<u32>> =
            vec![Default::default(); mesh.positions.len()];
        for (face, group) in mesh.faces.iter().zip(&mesh.groups) {
            face.iter().for_each(|v| {
                groups[*v as usize].insert(*group);
            });
        }
        let shared = groups.iter().filter(|groups| groups.len() == 2).count();
        assert_eq!(shared, 8, "two ends of four seams");
        assert!(groups.iter().all(|groups| groups.len() <= 2));
        // The two caps are drawn around, and the seams once.
        let upright = mesh.display_edges().into_iter().filter(|[a, b]| {
            let [a, b] = [a, b].map(|v| mesh.positions[*v as usize]);
            (a.y - b.y).abs() > 1.0e-4
        });
        assert_eq!(upright.count(), 4);
    }
}
