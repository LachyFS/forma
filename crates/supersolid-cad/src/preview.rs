//! What a part looks like between kernel results.
//!
//! Evaluating a part can take longer than a frame, and a drag changes it on
//! every frame. Until the exact solid arrives, the last one is bent into
//! shape: the face a parameter moves slides to where it will be, the walls
//! beside it stretch or shrink with it, and where the neighbours are not
//! walls new ones are drawn. For the prismatic shapes these parameters make
//! that *is* the exact shape; elsewhere it is close, and the kernel's result
//! replaces it as soon as it is there.
//!
//! [`PartPreview::between`] finds the bend that leads from one version of a part to
//! another, so callers describe no geometry: they hand over the version the
//! mesh was made from and the version to show. A new kind of feature joins in
//! by answering in [`motions`].
//!
//! Nothing here calls the kernel. Finding the movement compares two feature
//! lists, on the UI thread. [`Recipe::mesh`] does the rest on the render
//! thread, linear in the mesh.
use glam::Vec3;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use supersolid_core::{
    ExtrudeExtent, Feature, FeatureGeometry, FeatureKind, Mesh, MeshAttributes, PartData,
    PrimitiveShape, SharedMesh,
};

/// One rigid or radial movement of some faces.
#[derive(Clone, Debug, PartialEq)]
pub enum Motion {
    /// The flat face at `point` facing along `axis` (either way) moves
    /// `distance` along it.
    Slide {
        point: Vec3,
        axis: Vec3,
        distance: f32,
    },
    /// The same for the far end of a step that goes along with another face.
    /// It has none when it runs out of the part, and then nothing moves.
    Along {
        point: Vec3,
        axis: Vec3,
        distance: f32,
    },
    /// The round wall of `radius` about the axis changes its radius `by`.
    Grow {
        origin: Vec3,
        axis: Vec3,
        radius: f32,
        by: f32,
    },
}

impl Motion {
    /// Which faces move how, and how far.
    fn split(mut self) -> (Self, f32) {
        let far = match &mut self {
            Self::Slide { distance, .. } | Self::Along { distance, .. } => std::mem::take(distance),
            Self::Grow { by, .. } => std::mem::take(by),
        };
        (self, far)
    }
}

/// The movements that turn the shape of `before` into that of `after`, or
/// `None` when they differ in something no movement describes (another
/// feature kind, several features, a sketch edit). Lengths are in part space.
pub fn motions(before: &PartData, after: &PartData) -> Option<Vec<Motion>> {
    if before.quality != after.quality {
        return None;
    }
    let (old, new): (Vec<_>, Vec<_>) = (
        before.active_features().collect(),
        after.active_features().collect(),
    );
    let same = old
        .iter()
        .zip(&new)
        .take_while(|(a, b)| FeatureGeometry(a) == FeatureGeometry(b))
        .count();
    // A push/pull was added at the end, or the last one taken away again: its
    // face starts from where the shape before it has it.
    let push = |feature: &Feature, from: f32, to: f32| match &feature.kind {
        FeatureKind::PushPull(push) => Some(vec![Motion::Slide {
            point: push.face.point + push.face.normal * from,
            axis: push.face.normal,
            distance: to - from,
        }]),
        _ => None,
    };
    let distance = |feature: &Feature| match &feature.kind {
        FeatureKind::PushPull(push) => push.distance,
        _ => 0.0,
    };
    match (&old[same..], &new[same..]) {
        ([], []) => Some(Vec::new()),
        ([], added) => {
            // Several faces pushed at once are several features.
            let mut all = Vec::new();
            for feature in added {
                all.extend(push(feature, 0.0, distance(feature))?);
            }
            Some(all)
        }
        ([removed], []) => push(removed, distance(removed), 0.0),
        ([a, rest_a @ ..], [b, rest_b @ ..]) => {
            if a.id != b.id || rest_a.len() != rest_b.len() {
                return None;
            }
            let mut all = changed(&a.kind, &b.kind)?;
            for (a, b) in rest_a.iter().zip(rest_b) {
                if FeatureGeometry(a) != FeatureGeometry(b) {
                    all.extend(went_along(&a.kind, &b.kind)?);
                }
            }
            Some(all)
        }
        _ => None,
    }
}

/// The movements of a later step that only went along with the face it was
/// drawn on: its far end moves as far as the sketch did. The near end lies in
/// the face that moved already.
fn went_along(before: &FeatureKind, after: &FeatureKind) -> Option<Vec<Motion>> {
    let (a, b) = match (before, after) {
        (FeatureKind::Extrude(a), FeatureKind::Extrude(b)) => (a, b),
        // A face takes the chamfers around it along by itself.
        (FeatureKind::Chamfer(a), FeatureKind::Chamfer(b)) => {
            let same = (a.distance, a.second_distance, a.tangent_chain)
                == (b.distance, b.second_distance, b.tangent_chain);
            return same.then(Vec::new);
        }
        _ => return None,
    };
    let (from, to) = (&a.sketch.plane, &b.sketch.plane);
    let normal = from.normal();
    let shift = to.origin - from.origin;
    let distance = shift.dot(normal);
    let straight = (from.x_axis, from.y_axis) == (to.x_axis, to.y_axis)
        && (shift - normal * distance).length() <= 1.0e-5 * shift.length();
    let same = a.sketch.same_curves(&b.sketch)
        && a.profiles == b.profiles
        && (a.distance, a.extent, a.flip) == (b.distance, b.extent, b.flip)
        && (a.operation, a.on) == (b.operation, b.on)
        && a.extent == ExtrudeExtent::OneSide;
    if !straight || !same {
        return None;
    }
    let inside = a.profiles.first().copied().or_else(|| {
        crate::regions::default_region_points(&a.sketch)
            .first()
            .copied()
    })?;
    let reach = a.distance * if a.flip { -1.0 } else { 1.0 };
    Some(vec![Motion::Along {
        point: from.to_world(inside) + normal * reach,
        axis: normal * reach.signum(),
        distance: distance * reach.signum(),
    }])
}

/// The movements for one feature whose parameters changed.
fn changed(before: &FeatureKind, after: &FeatureKind) -> Option<Vec<Motion>> {
    match (before, after) {
        (FeatureKind::PushPull(a), FeatureKind::PushPull(b)) => (a.face == b.face).then(|| {
            vec![Motion::Slide {
                point: a.face.point + a.face.normal * a.distance,
                axis: a.face.normal,
                distance: b.distance - a.distance,
            }]
        }),
        (FeatureKind::Extrude(a), FeatureKind::Extrude(b)) => {
            // What a sketch knows beyond its curves may have changed too.
            let same = a.sketch.plane == b.sketch.plane
                && a.sketch.same_curves(&b.sketch)
                && a.on == b.on
                && a.profiles == b.profiles
                && a.flip == b.flip
                && a.operation == b.operation
                // Turning inside out or vanishing is not a slide.
                && a.distance * b.distance > 0.0;
            if !same {
                return None;
            }
            let axis = a.sketch.plane.normal() * if a.flip { -1.0 } else { 1.0 };
            // A point the swept region covers: a corner of its sketch would
            // lie on the edge of the face.
            let inside = a.profiles.first().copied().or_else(|| {
                crate::regions::default_region_points(&a.sketch)
                    .first()
                    .copied()
            })?;
            let on_plane = a.sketch.plane.to_world(inside);
            let cap = |from: f32, to: f32| Motion::Slide {
                point: on_plane + axis * from,
                axis,
                distance: to - from,
            };
            match (a.extent, b.extent) {
                (ExtrudeExtent::OneSide, ExtrudeExtent::OneSide) => {
                    Some(vec![cap(a.distance, b.distance)])
                }
                (ExtrudeExtent::Symmetric, ExtrudeExtent::Symmetric) => Some(vec![
                    cap(a.distance * 0.5, b.distance * 0.5),
                    cap(a.distance * -0.5, b.distance * -0.5),
                ]),
                (
                    ExtrudeExtent::TwoSides { back_distance: x },
                    ExtrudeExtent::TwoSides { back_distance: y },
                ) => Some(vec![cap(a.distance, b.distance), cap(-x, -y)]),
                _ => None,
            }
        }
        (FeatureKind::Primitive(a), FeatureKind::Primitive(b)) => {
            if a.placement != b.placement || a.operation != b.operation {
                return None;
            }
            let place = a.placement.matrix();
            let center = place.transform_point3(Vec3::ZERO);
            // Primitives are centred: both ends move half the difference.
            let ends = |axis: Vec3, from: f32, to: f32| {
                let axis = place.transform_vector3(axis).normalize_or_zero();
                [1.0, -1.0].map(|side| Motion::Slide {
                    point: center + axis * (from * 0.5 * side),
                    axis,
                    distance: (to - from) * 0.5 * side,
                })
            };
            match (a.shape, b.shape) {
                (PrimitiveShape::Box { size: x }, PrimitiveShape::Box { size: y }) => Some(
                    [Vec3::X, Vec3::Y, Vec3::Z]
                        .into_iter()
                        .enumerate()
                        .filter(|(k, _)| x[*k] != y[*k])
                        .flat_map(|(k, axis)| ends(axis, x[k], y[k]))
                        .collect(),
                ),
                (
                    PrimitiveShape::Cylinder {
                        radius: r,
                        height: h,
                    },
                    PrimitiveShape::Cylinder {
                        radius: s,
                        height: g,
                    },
                ) => {
                    let mut all = Vec::new();
                    if r != s {
                        all.push(Motion::Grow {
                            origin: center,
                            axis: place.transform_vector3(Vec3::Y).normalize_or_zero(),
                            radius: r,
                            by: s - r,
                        });
                    }
                    if h != g {
                        all.extend(ends(Vec3::Y, h, g));
                    }
                    Some(all)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// How far a face normal may lean from square and still count as a wall
/// along the axis (about a degree).
const WALL: f32 = 0.02;

/// A mesh prepared to be moved in one way, by any distance.
enum Bend {
    Slide(Slide),
    Grow(Grow),
    /// Nothing there moves.
    Still,
}

struct Slide {
    /// Out of the face.
    axis: Vec3,
    /// The motion's axis runs into the face instead.
    against: bool,
    /// Vertices that move the whole way.
    carried: Vec<u32>,
    /// Vertices of the walls beside the face and their height over it.
    walls: Vec<(u32, f32)>,
    /// Polygons of those walls: squashed ones are left out.
    wall_faces: HashSet<u32>,
    /// New walls where the neighbours are none: the face's rim (directed as
    /// the face winds) and the group of the neighbour across each edge.
    rims: Vec<([u32; 2], u32)>,
    /// Distances the shape survives.
    limits: (f32, f32),
}

struct Grow {
    origin: Vec3,
    axis: Vec3,
    radius: f32,
    moved: Vec<u32>,
}

/// Vertices of a mesh by place: faces of a part keep vertices of their own
/// along the edges they share.
struct Welded {
    /// The first vertex at each vertex's place.
    first: Vec<u32>,
    /// All vertices at a place, by its first.
    same: HashMap<u32, Vec<u32>>,
    /// Polygons at a place, by its first.
    faces: HashMap<u32, Vec<u32>>,
    size: f32,
}

impl Welded {
    fn new(mesh: &Mesh) -> Self {
        let (mut low, mut high) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for &p in &mesh.positions {
            low = low.min(p);
            high = high.max(p);
        }
        let size = (high - low).max_element().max(1.0e-6);
        let tolerance = size * 2.0e-6;
        let cell = |p: Vec3| (p / (tolerance * 4.0)).round().as_i64vec3();
        let mut cells: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
        let mut first = Vec::with_capacity(mesh.positions.len());
        let mut same: HashMap<u32, Vec<u32>> = HashMap::new();
        for (index, &p) in mesh.positions.iter().enumerate() {
            let index = index as u32;
            let home = cell(p);
            let mut found = None;
            // A point near a cell's side may have its twin next door.
            let near = |axis: usize| {
                let inside = p[axis] / (tolerance * 4.0) - home[axis] as f32;
                if inside > 0.25 {
                    0..=1
                } else if inside < -0.25 {
                    -1..=0
                } else {
                    0..=0
                }
            };
            'search: for x in near(0) {
                for y in near(1) {
                    for z in near(2) {
                        let key = [home.x + x, home.y + y, home.z + z];
                        for &other in cells.get(&key).into_iter().flatten() {
                            if mesh.positions[other as usize].distance(p) <= tolerance {
                                found = Some(other);
                                break 'search;
                            }
                        }
                    }
                }
            }
            let place = found.unwrap_or_else(|| {
                cells.entry(home.to_array()).or_default().push(index);
                index
            });
            first.push(place);
            same.entry(place).or_default().push(index);
        }
        let mut faces: HashMap<u32, Vec<u32>> = HashMap::new();
        for (index, face) in mesh.faces.iter().enumerate() {
            for &v in face {
                faces
                    .entry(first[v as usize])
                    .or_default()
                    .push(index as u32);
            }
        }
        Self {
            first,
            same,
            faces,
            size,
        }
    }
}

fn group(mesh: &Mesh, face: u32) -> u32 {
    mesh.groups.get(face as usize).copied().unwrap_or(face)
}

/// Whether `point`, in the plane of the triangle or beside it, lies over it.
fn over_triangle(point: Vec3, [a, b, c]: [Vec3; 3], axis: Vec3) -> bool {
    let side = |p: Vec3, q: Vec3| (q - p).cross(point - p).dot(axis);
    let (x, y, z) = (side(a, b), side(b, c), side(c, a));
    (x >= 0.0 && y >= 0.0 && z >= 0.0) || (x <= 0.0 && y <= 0.0 && z <= 0.0)
}

impl Bend {
    /// Prepares `mesh` for movements like `motion`, whatever its distance.
    /// `None` when the mesh has no such face.
    fn new(mesh: &Mesh, motion: &Motion) -> Option<Self> {
        Some(match motion {
            Motion::Slide { point, axis, .. } => {
                Self::Slide(Slide::new(mesh, *point, axis.try_normalize()?, false)?)
            }
            Motion::Along { point, axis, .. } => {
                Slide::new(mesh, *point, axis.try_normalize()?, true)
                    .map_or(Self::Still, Self::Slide)
            }
            Motion::Grow {
                origin,
                axis,
                radius,
                ..
            } => Self::Grow(Grow::new(mesh, *origin, axis.try_normalize()?, *radius)?),
        })
    }

    /// Adds how far each vertex of `source` moves to `positions`.
    fn displace(&self, by: f32, source: &Mesh, positions: &mut [Vec3]) {
        match self {
            Self::Slide(slide) => slide.displace(slide.distance(by), positions),
            Self::Grow(grow) => grow.displace(by, source, positions),
            Self::Still => {}
        }
    }
}

impl Slide {
    /// `along` is for a step that goes along with another face: its own face
    /// must be under the point, and may go as far as that one does.
    fn new(mesh: &Mesh, point: Vec3, axis: Vec3, along: bool) -> Option<Self> {
        let welded = Welded::new(mesh);
        let near = welded.size * 1.0e-4;
        let level = point.dot(axis);
        // The flat face under the point; the nearest one, if the point lies
        // just outside every one of them.
        let mut best: Option<(bool, f32, u32)> = None;
        for (index, face) in mesh.faces.iter().enumerate() {
            if face
                .iter()
                .any(|&v| (mesh.positions[v as usize].dot(axis) - level).abs() > near)
                || mesh.face_normal(index).dot(axis).abs() < 1.0 - 1.0e-3
            {
                continue;
            }
            let corner = |k: usize| mesh.positions[face[k] as usize];
            let over = (1..face.len() - 1)
                .any(|k| over_triangle(point, [corner(0), corner(k), corner(k + 1)], axis));
            let distance = face
                .iter()
                .map(|&v| mesh.positions[v as usize].distance_squared(point))
                .fold(f32::INFINITY, f32::min);
            let candidate = (over, distance, index as u32);
            if best.is_none_or(|(o, d, _)| (over, -distance) > (o, -d)) {
                best = Some(candidate);
            }
        }
        let (over, _, face) = best?;
        if along && !over {
            return None;
        }
        let chosen = group(mesh, face);
        // From here on heights are over the face, along its outward normal.
        let against = mesh.face_normal(face as usize).dot(axis) < 0.0;
        let (axis, level) = if against {
            (-axis, -level)
        } else {
            (axis, level)
        };
        let height = |v: u32| mesh.positions[v as usize].dot(axis) - level;
        let mut moving: HashSet<u32> = (0..mesh.faces.len() as u32)
            .filter(|&f| group(mesh, f) == chosen)
            .collect();
        let mut by_group: HashMap<u32, Vec<u32>> = HashMap::new();
        for face in 0..mesh.faces.len() as u32 {
            by_group.entry(group(mesh, face)).or_default().push(face);
        }
        // A chamfer or fillet along the face's edges goes with it. It is
        // small: a sloping neighbour that reaches half way through the part
        // is the part's side, and stays.
        let (mut below, mut above) = (0.0_f32, 0.0_f32);
        for v in 0..mesh.positions.len() as u32 {
            below = below.min(height(v));
            above = above.max(height(v));
        }
        let edge_strip = below * 0.45..=above * 0.45;
        // Judged by area: the slivers in a kernel mesh point anywhere.
        let walls_by_group: HashMap<u32, bool> = by_group
            .iter()
            .map(|(&group, faces)| {
                let (mut leaning, mut whole) = (0.0_f32, 0.0_f32);
                for &face in faces {
                    let area = area_vector(&mesh.positions, &mesh.faces[face as usize]);
                    leaning += area.dot(axis).abs();
                    whole += area.length();
                }
                (group, leaning <= whole * WALL)
            })
            .collect();
        let is_wall = |face: u32| walls_by_group[&group(mesh, face)];
        let mut open: Vec<u32> = vec![chosen];
        let mut seen: HashSet<u32> = open.iter().copied().collect();
        while let Some(current) = open.pop() {
            for &face in &by_group[&current] {
                for &v in &mesh.faces[face as usize] {
                    for &other in &welded.faces[&welded.first[v as usize]] {
                        let neighbour = group(mesh, other);
                        if seen.contains(&neighbour) {
                            continue;
                        }
                        let faces = &by_group[&neighbour];
                        let carried = !walls_by_group[&neighbour]
                            && faces.iter().all(|&f| {
                                let mut corners = mesh.faces[f as usize].iter();
                                corners.all(|&v| {
                                    let h = height(v);
                                    h.abs() <= near || edge_strip.contains(&h)
                                })
                            });
                        if carried {
                            seen.insert(neighbour);
                            open.push(neighbour);
                            moving.extend(faces);
                        }
                    }
                }
            }
        }
        let carried_groups = seen;
        let mut places: HashSet<u32> = HashSet::new();
        for &face in &moving {
            places.extend(
                mesh.faces[face as usize]
                    .iter()
                    .map(|&v| welded.first[v as usize]),
            );
        }
        // The rim: edges with a face that stays on the other side.
        let mut edges: HashMap<[u32; 2], u32> = HashMap::new();
        for (index, face) in mesh.faces.iter().enumerate() {
            for (k, &v) in face.iter().enumerate() {
                let w = face[(k + 1) % face.len()];
                edges.insert(
                    [welded.first[v as usize], welded.first[w as usize]],
                    index as u32,
                );
            }
        }
        let mut rim = Vec::new();
        for &face in &moving {
            let corners = &mesh.faces[face as usize];
            for (k, &v) in corners.iter().enumerate() {
                let w = corners[(k + 1) % corners.len()];
                let across = edges.get(&[welded.first[w as usize], welded.first[v as usize]]);
                match across {
                    Some(other) if moving.contains(other) => {}
                    Some(&other) => rim.push(([v, w], Some(other))),
                    None => rim.push(([v, w], None)),
                }
            }
        }
        // Follow connected stretches of the rim: a stretch slides when
        // everything that stays there is a wall along the axis.
        let mut parent: HashMap<u32, u32> = HashMap::new();
        fn root(parent: &mut HashMap<u32, u32>, mut v: u32) -> u32 {
            while let Some(&up) = parent.get(&v)
                && up != v
            {
                v = up;
            }
            parent.entry(v).or_insert(v);
            v
        }
        for ([v, w], _) in &rim {
            let (a, b) = (
                root(&mut parent, welded.first[*v as usize]),
                root(&mut parent, welded.first[*w as usize]),
            );
            parent.insert(a, b);
        }
        let mut stuck: HashSet<u32> = HashSet::new();
        for ([v, _], across) in &rim {
            let place = welded.first[*v as usize];
            let walled = across.is_some()
                && welded.faces[&place]
                    .iter()
                    .filter(|f| !moving.contains(f))
                    .all(|&f| is_wall(f));
            if !walled {
                let root = root(&mut parent, place);
                stuck.insert(root);
            }
        }
        let mut wall_groups: HashSet<u32> = HashSet::new();
        let mut rims = Vec::new();
        let mut held: HashSet<u32> = HashSet::new();
        for (edge, across) in &rim {
            let place = welded.first[edge[0] as usize];
            if stuck.contains(&root(&mut parent, place)) {
                rims.push((*edge, across.map_or(u32::MAX, |f| group(mesh, f))));
                held.insert(place);
                held.insert(welded.first[edge[1] as usize]);
            } else {
                for &face in &welded.faces[&place] {
                    if !moving.contains(&face) {
                        wall_groups.insert(group(mesh, face));
                    }
                }
            }
        }
        // Every vertex at a moving place goes along, except those of faces
        // that stay behind a stretch that does not slide.
        let staying: HashSet<u32> = held
            .iter()
            .flat_map(|place| &welded.faces[place])
            .filter(|f| !moving.contains(f))
            .flat_map(|&f| &mesh.faces[f as usize])
            .copied()
            .filter(|&v| held.contains(&welded.first[v as usize]))
            .collect();
        let own: HashSet<u32> = moving
            .iter()
            .flat_map(|&f| &mesh.faces[f as usize])
            .copied()
            .collect();
        if own.iter().any(|v| staying.contains(v)) {
            // A mesh whose faces share vertices cannot be opened at its rim
            // by moving them.
            return None;
        }
        let mut carried: Vec<u32> = places
            .iter()
            .flat_map(|place| &welded.same[place])
            .copied()
            .filter(|v| !staying.contains(v))
            .collect();
        carried.sort_unstable();
        let is_carried: HashSet<u32> = carried.iter().copied().collect();
        let mut walls = Vec::new();
        let mut wall_faces = HashSet::new();
        let mut limits = (f32::NEG_INFINITY, f32::INFINITY);
        let mut taken = HashSet::new();
        for wall in wall_groups.difference(&carried_groups) {
            let (mut low, mut high) = (0.0_f32, 0.0_f32);
            for &face in &by_group[wall] {
                wall_faces.insert(face);
                for &v in &mesh.faces[face as usize] {
                    let h = height(v);
                    low = low.min(h);
                    high = high.max(h);
                    if !is_carried.contains(&v) && taken.insert(v) {
                        walls.push((v, h));
                    }
                }
            }
            // A wall can be pushed no further than its other end.
            if -low > high {
                limits.0 = limits.0.max(low);
            } else {
                limits.1 = limits.1.min(high);
            }
        }
        if along {
            // The walls' other ends move as far: nothing on them is passed.
            walls.clear();
        }
        Some(Self {
            axis,
            against,
            carried,
            walls,
            wall_faces,
            rims,
            limits: if along {
                (f32::NEG_INFINITY, f32::INFINITY)
            } else {
                limits
            },
        })
    }

    /// How far the face really goes: a hair short of the walls' ends, so no
    /// face lands on another.
    fn distance(&self, by: f32) -> f32 {
        let by = if self.against { -by } else { by };
        by.clamp(self.limits.0 * 0.999, self.limits.1 * 0.999)
    }

    fn displace(&self, by: f32, positions: &mut [Vec3]) {
        for &v in &self.carried {
            positions[v as usize] += self.axis * by;
        }
        for &(v, height) in &self.walls {
            // Rows of vertices the face passes on its way go with it.
            if (height < 0.0 && by < height) || (height > 0.0 && by > height) {
                positions[v as usize] += self.axis * (by - height);
            }
        }
    }

    /// Walls from where the face was to where it is.
    fn add_rims(&self, source: &Mesh, by: f32, mesh: &mut Mesh) {
        let mut next = mesh.groups.iter().max().map_or(0, |g| g + 1);
        let mut groups: HashMap<u32, u32> = HashMap::new();
        // A ring of vertices per neighbour, so a round rim shades smoothly.
        let mut corners: HashMap<(u32, u32), [u32; 2]> = HashMap::new();
        for &([v, w], neighbour) in &self.rims {
            let group = *groups.entry(neighbour).or_insert_with(|| {
                next += 1;
                next - 1
            });
            let mut pair = |vertex: u32| {
                *corners.entry((vertex, group)).or_insert_with(|| {
                    let base = source.positions[vertex as usize];
                    let at = mesh.positions.len() as u32;
                    mesh.positions.extend([base, base + self.axis * by]);
                    [at, at + 1]
                })
            };
            let ([a, a_moved], [b, b_moved]) = (pair(v), pair(w));
            mesh.faces.push(vec![a, b, b_moved, a_moved]);
            if !source.groups.is_empty() {
                mesh.groups.push(group);
            }
        }
    }
}

impl Grow {
    fn new(mesh: &Mesh, origin: Vec3, axis: Vec3, radius: f32) -> Option<Self> {
        let welded = Welded::new(mesh);
        let near = (welded.size * 1.0e-4).max(radius * 2.0e-3);
        let from_axis = |v: u32| {
            let offset = mesh.positions[v as usize] - origin;
            (offset - axis * offset.dot(axis)).length()
        };
        let mut places = HashSet::new();
        for (index, face) in mesh.faces.iter().enumerate() {
            if mesh.face_normal(index).dot(axis).abs() <= WALL
                && face.iter().all(|&v| (from_axis(v) - radius).abs() <= near)
            {
                places.extend(face.iter().map(|&v| welded.first[v as usize]));
            }
        }
        if places.is_empty() {
            return None;
        }
        let mut moved: Vec<u32> = places
            .iter()
            .flat_map(|place| &welded.same[place])
            .copied()
            .collect();
        moved.sort_unstable();
        Some(Self {
            origin,
            axis,
            radius,
            moved,
        })
    }

    fn displace(&self, by: f32, source: &Mesh, positions: &mut [Vec3]) {
        let stretch = ((self.radius + by) / self.radius).max(1.0e-3) - 1.0;
        for &v in &self.moved {
            let offset = source.positions[v as usize] - self.origin;
            positions[v as usize] += (offset - self.axis * offset.dot(self.axis)) * stretch;
        }
    }
}

/// The last exact mesh of a part, ready to show other versions of it.
#[derive(Clone)]
pub struct PartPreview {
    exact: SharedMesh,
    part: PartData,
    /// The bends used last. One drag uses the same ones on every frame.
    bends: Vec<Arc<Prepared>>,
    last: Option<Recipe>,
}

/// A bend that is worked out when it is first drawn, on the render thread.
struct Prepared {
    exact: SharedMesh,
    motion: Motion,
    bend: OnceLock<Option<Bend>>,
}

impl Prepared {
    fn bend(&self) -> Option<&Bend> {
        self.bend
            .get_or_init(|| Bend::new(&self.exact, &self.motion))
            .as_ref()
    }
}

/// How to get from the exact mesh to what should be shown. Cheap to clone;
/// clones share the mesh made from it.
#[derive(Clone)]
pub struct Recipe(Arc<Steps>);

struct Steps {
    bends: Vec<(Arc<Prepared>, f32)>,
    mesh: OnceLock<Option<SharedMesh>>,
}

impl Recipe {
    /// The mesh to show, for display only: faces that a movement squashes
    /// flat are left out, and it need not be closed. `None` when the exact
    /// mesh has no such face; show it as it is then. Linear in the mesh the
    /// first time: call it on the render thread.
    pub fn mesh(&self) -> Option<SharedMesh> {
        self.0.mesh.get_or_init(|| self.0.bent()).clone()
    }

    /// The exact mesh this starts from.
    pub fn exact(&self) -> &SharedMesh {
        &self.0.bends[0].0.exact
    }
}

impl Steps {
    fn bent(&self) -> Option<SharedMesh> {
        let source = &self.bends.first()?.0.exact;
        let bends = self
            .bends
            .iter()
            .map(|(prepared, by)| Some((prepared.bend()?, *by)))
            .collect::<Option<Vec<_>>>()?;
        let mut positions = source.positions.clone();
        for (bend, by) in &bends {
            bend.displace(*by, source, &mut positions);
        }
        let slides = || {
            bends.iter().filter_map(|(bend, by)| match bend {
                Bend::Slide(slide) => Some((slide, slide.distance(*by))),
                Bend::Grow(_) | Bend::Still => None,
            })
        };
        let mut mesh = Mesh {
            positions,
            faces: Vec::with_capacity(source.faces.len()),
            groups: Vec::with_capacity(source.groups.len()),
            attributes: MeshAttributes::default(),
        };
        for (index, face) in source.faces.iter().enumerate() {
            let squeezed = slides().any(|(slide, _)| slide.wall_faces.contains(&(index as u32)));
            if squeezed && is_flat(&mesh.positions, face) {
                continue;
            }
            mesh.faces.push(face.clone());
            mesh.groups.extend(source.groups.get(index));
        }
        for (slide, by) in slides() {
            if by.abs() > 1.0e-6 {
                slide.add_rims(source, by, &mut mesh);
            }
        }
        Some(SharedMesh::assume_valid(mesh))
    }
}

/// Twice a polygon's area, along its normal.
fn area_vector(positions: &[Vec3], face: &[u32]) -> Vec3 {
    let corner = |k: usize| positions[face[k] as usize] - positions[face[0] as usize];
    (1..face.len() - 1)
        .map(|k| corner(k).cross(corner(k + 1)))
        .sum()
}

/// Whether a polygon has no area left, relative to its length.
fn is_flat(positions: &[Vec3], face: &[u32]) -> bool {
    let first = positions[face[0] as usize];
    let reach = face
        .iter()
        .map(|&v| positions[v as usize].distance_squared(first))
        .fold(0.0, f32::max);
    area_vector(positions, face).length() <= reach * 1.0e-6
}

impl PartPreview {
    /// `exact` is what the kernel made of `part`.
    pub fn new(exact: SharedMesh, part: PartData) -> Self {
        Self {
            exact,
            part,
            bends: Vec::new(),
            last: None,
        }
    }

    /// The exact mesh.
    pub fn exact(&self) -> &SharedMesh {
        &self.exact
    }

    /// The part version the exact mesh belongs to.
    pub fn stamp(&self) -> u64 {
        self.part.stamp
    }

    /// How to show `wanted`, or `None` when the exact mesh cannot be bent
    /// into it (see [`motions`]). Compares the two feature lists, and looks
    /// at no geometry: a missing face is noticed when the first recipe is
    /// drawn, and this returns `None` from then on.
    pub fn between(&mut self, wanted: &PartData) -> Option<Recipe> {
        let mut bends = Vec::new();
        for motion in motions(&self.part, wanted)? {
            let (motion, by) = motion.split();
            let known = self.bends.iter().find(|bend| bend.motion == motion);
            let bend = known.cloned().unwrap_or_else(|| {
                let bend = Arc::new(Prepared {
                    exact: self.exact.clone(),
                    motion,
                    bend: OnceLock::new(),
                });
                // Two ends of a box, or a few pushed faces.
                if self.bends.len() >= 16 {
                    self.bends.clear();
                }
                self.bends.push(bend.clone());
                bend
            });
            if matches!(bend.bend.get(), Some(None)) {
                return None;
            }
            bends.push((bend, by));
        }
        if bends.is_empty() {
            return None;
        }
        // Asked again for the same thing: the mesh is there already.
        if let Some(last) = &self.last
            && last.0.bends.len() == bends.len()
            && (last.0.bends.iter().zip(&bends)).all(|((a, x), (b, y))| Arc::ptr_eq(a, b) && x == y)
        {
            return Some(last.clone());
        }
        let recipe = Recipe(Arc::new(Steps {
            bends,
            mesh: OnceLock::new(),
        }));
        self.last = Some(recipe.clone());
        Some(recipe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RegenCache, RegenRequest, regenerate};
    use supersolid_core::{
        EdgeRef, ExtrudeFeature, FaceRef, FeatureOperation, Placement, PrimitiveFeature,
        PushPullFeature, Sketch, SketchCurve, SketchPlane, Vec2,
    };

    fn exact(part: &PartData) -> SharedMesh {
        let result = regenerate(
            &RegenRequest {
                part_id: part.id,
                part: part.clone(),
                skip: Vec::new(),
            },
            &mut RegenCache::default(),
            &mut |_| {},
        );
        assert!(result.issues.is_empty(), "{:?}", result.issues);
        SharedMesh::new(result.mesh.expect("a body"))
    }

    fn volume(mesh: &Mesh) -> f32 {
        let corner = |i: u32| mesh.positions[i as usize];
        let six: f32 = mesh
            .triangles()
            .iter()
            .map(|t| corner(t[0]).dot(corner(t[1]).cross(corner(t[2]))))
            .sum();
        six / 6.0
    }

    fn distance_to(point: Vec3, mesh: &Mesh) -> f32 {
        let closest = |[a, b, c]: [Vec3; 3]| {
            let (ab, ac, n) = (b - a, c - a, (b - a).cross(c - a));
            let foot = point - n * ((point - a).dot(n) / n.length_squared());
            if over_triangle(foot, [a, b, c], n) {
                return foot.distance(point);
            }
            let edge = |p: Vec3, d: Vec3| {
                let t = ((point - p).dot(d) / d.length_squared()).clamp(0.0, 1.0);
                (p + d * t).distance(point)
            };
            edge(a, ab).min(edge(a, ac)).min(edge(b, c - b))
        };
        mesh.triangles()
            .iter()
            .map(|t| closest(t.map(|i| mesh.positions[i as usize])))
            .fold(f32::INFINITY, f32::min)
    }

    /// The preview from `before` to `after` has the shape the kernel gives
    /// `after`: its volume, and no vertex off its surface.
    fn assert_exact(name: &str, before: &PartData, after: &PartData) {
        let mut preview = PartPreview::new(exact(before), before.clone());
        let bent = preview
            .between(after)
            .unwrap_or_else(|| panic!("{name}: no preview"))
            .mesh()
            .unwrap();
        let wanted = exact(after);
        let (v, w) = (volume(&bent), volume(&wanted));
        assert!(
            (v - w).abs() < w.abs() * 2.0e-3,
            "{name}: volume {v} for {w}"
        );
        assert_eq!(bent.groups.len(), bent.faces.len());
        for face in &bent.faces {
            for &v in face {
                let off = distance_to(bent.positions[v as usize], &wanted);
                assert!(
                    off < 2.0e-3,
                    "{name}: {} is {off} off",
                    bent.positions[v as usize]
                );
            }
        }
    }

    fn cuboid(size: Vec3) -> PartData {
        let mut part = PartData::new(1, "Box");
        part.push_feature(
            "Box",
            FeatureKind::Primitive(PrimitiveFeature {
                shape: PrimitiveShape::Box { size },
                placement: Placement {
                    origin: Vec3::new(0.3, 0.2, -0.1),
                    rotation: Vec3::new(0.0, 0.4, 0.0),
                },
                operation: FeatureOperation::Join,
            }),
        );
        part
    }

    fn rectangle(plane: SketchPlane, low: Vec2, high: Vec2) -> Sketch {
        let mut sketch = Sketch::new(plane);
        let corners = [
            low,
            Vec2::new(high.x, low.y),
            high,
            Vec2::new(low.x, high.y),
        ];
        sketch.entities = (0..4)
            .map(|k| {
                SketchCurve::Line {
                    start: corners[k],
                    end: corners[(k + 1) % 4],
                }
                .into()
            })
            .collect();
        sketch
    }

    fn circle(plane: SketchPlane, center: Vec2, radius: f32) -> Sketch {
        let mut sketch = Sketch::new(plane);
        sketch.entities = vec![SketchCurve::Circle { center, radius }.into()];
        sketch
    }

    fn at_height(height: f32) -> SketchPlane {
        SketchPlane {
            origin: Vec3::new(0.0, height, 0.0),
            ..SketchPlane::ground()
        }
    }

    fn extrude(sketch: Sketch, distance: f32, operation: FeatureOperation) -> FeatureKind {
        FeatureKind::Extrude(ExtrudeFeature {
            sketch,
            profiles: Vec::new(),
            distance,
            extent: ExtrudeExtent::OneSide,
            flip: operation == FeatureOperation::Cut,
            operation,
            on: None,
        })
    }

    /// A plate with a boss on it and a blind pocket in it.
    fn plate() -> (PartData, [u64; 3]) {
        let mut part = PartData::new(1, "Plate");
        let (low, high) = (Vec2::new(-1.0, -0.7), Vec2::new(1.0, 0.7));
        let base = part.push_feature(
            "Plate",
            extrude(
                rectangle(SketchPlane::ground(), low, high),
                0.3,
                FeatureOperation::Join,
            ),
        );
        let boss = part.push_feature(
            "Boss",
            extrude(
                circle(at_height(0.3), Vec2::new(-0.4, 0.0), 0.25),
                0.4,
                FeatureOperation::Join,
            ),
        );
        let pocket = part.push_feature(
            "Pocket",
            extrude(
                circle(at_height(0.3), Vec2::new(0.5, 0.1), 0.2),
                0.15,
                FeatureOperation::Cut,
            ),
        );
        (part, [base, boss, pocket])
    }

    fn with(part: &PartData, feature: u64, edit: impl Fn(&mut FeatureKind)) -> PartData {
        let mut part = part.clone();
        part.edit_feature(feature, |f| edit(&mut f.kind));
        part
    }

    fn set_distance(to: f32) -> impl Fn(&mut FeatureKind) {
        move |kind| match kind {
            FeatureKind::Extrude(extrude) => extrude.distance = to,
            FeatureKind::PushPull(push) => push.distance = to,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_boxs_dimensions_are_previewed_exactly() {
        let size = Vec3::new(1.0, 0.6, 0.8);
        let before = cuboid(size);
        for after in [
            Vec3::new(1.0, 0.9, 0.8),
            Vec3::new(0.4, 0.6, 0.8),
            Vec3::new(1.5, 0.3, 1.1),
        ] {
            assert_exact(&format!("{after}"), &before, &cuboid(after));
        }
    }

    #[test]
    fn extrusions_and_pockets_follow_their_distance_exactly() {
        let (part, [_, boss, pocket]) = plate();
        for distance in [0.1, 0.39, 0.8] {
            assert_exact("boss", &part, &with(&part, boss, set_distance(distance)));
        }
        for distance in [0.05, 0.1, 0.25] {
            assert_exact(
                "pocket",
                &part,
                &with(&part, pocket, set_distance(distance)),
            );
        }
    }

    #[test]
    fn a_plate_takes_what_is_on_it_along_exactly() {
        let (mut part, [base, ..]) = plate();
        for distance in [0.2, 0.31, 0.6] {
            assert_exact("plate", &part, &with(&part, base, set_distance(distance)));
        }
        // A hole that runs out of the part has no far end to move.
        part.push_feature(
            "Hole",
            extrude(
                circle(at_height(0.3), Vec2::new(0.0, 0.3), 0.05),
                2.0,
                FeatureOperation::Cut,
            ),
        );
        assert_exact("drilled", &part, &with(&part, base, set_distance(0.5)));
    }

    /// Constraints and dimensions leave a part's stamp alone, so the kernel is
    /// not asked again when they change, and the exact mesh goes on belonging
    /// to the version without them.
    #[test]
    fn a_sketch_that_gains_constraints_keeps_its_preview() {
        let (part, [base, boss, _]) = plate();
        let explained = with(&part, base, |kind| {
            assert!(kind.sketch_mut().unwrap().adopt());
        });
        assert_eq!(explained.stamp, part.stamp);
        assert_ne!(explained, part);
        assert_eq!(motions(&part, &explained), Some(Vec::new()));
        // The feature with the constraints, and one after it.
        for feature in [base, boss] {
            let wanted = with(&explained, feature, set_distance(0.5));
            let plain = with(&part, feature, set_distance(0.5));
            let motion = motions(&part, &wanted);
            assert!(motion.is_some());
            assert_eq!(motion, motions(&part, &plain));
        }
        // A plane to follow is no slide.
        let follows = with(&part, boss, |kind| {
            let FeatureKind::Extrude(extrude) = kind else {
                unreachable!()
            };
            extrude.distance = 0.5;
            extrude.on = Some(supersolid_core::PlaneRef::Cap {
                feature: base,
                end: supersolid_core::CapEnd::End,
            });
        });
        assert_eq!(motions(&part, &follows), None);
    }

    #[test]
    fn pushes_and_pulls_are_previewed_before_the_kernel_knows_them() {
        let base = cuboid(Vec3::new(1.0, 0.6, 0.8));
        let top = FaceRef {
            point: Vec3::new(0.35, 0.5, -0.05),
            normal: Vec3::Y,
        };
        let pushed = |distance: f32| {
            let mut part = base.clone();
            part.push_feature(
                "Push/pull",
                FeatureKind::PushPull(PushPullFeature {
                    face: top,
                    distance,
                }),
            );
            part
        };
        for distance in [0.4, -0.2] {
            assert_exact("added", &base, &pushed(distance));
        }
        // Changed afterwards, and taken away again by undo.
        assert_exact("changed", &pushed(0.4), &pushed(-0.1));
        assert_exact("removed", &pushed(0.4), &base);
    }

    #[test]
    fn a_cylinders_radius_and_height_are_previewed_exactly() {
        let cylinder = |radius: f32, height: f32| {
            let mut part = PartData::new(1, "Rod");
            part.push_feature(
                "Rod",
                FeatureKind::Primitive(PrimitiveFeature {
                    shape: PrimitiveShape::Cylinder { radius, height },
                    placement: Placement::default(),
                    operation: FeatureOperation::Join,
                }),
            );
            part
        };
        // The kernel divides a rounder wall more finely, so its volume moves
        // a little by itself: compare small changes.
        assert_exact("radius", &cylinder(0.5, 1.0), &cylinder(0.52, 1.0));
        assert_exact("both", &cylinder(0.5, 1.0), &cylinder(0.49, 1.6));
    }

    #[test]
    fn chamfered_edges_travel_with_their_face() {
        let chamfered = |height: f32| {
            let mut part = PartData::new(1, "Block");
            part.push_feature(
                "Block",
                extrude(
                    rectangle(
                        SketchPlane::ground(),
                        Vec2::new(-0.5, -0.5),
                        Vec2::new(0.5, 0.5),
                    ),
                    height,
                    FeatureOperation::Join,
                ),
            );
            let corners = [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)];
            part.push_feature(
                "Chamfer",
                FeatureKind::Chamfer(supersolid_core::ChamferFeature {
                    edges: vec![EdgeRef::line(
                        Vec3::new(corners[0].0, height, corners[0].1),
                        Vec3::new(corners[1].0, height, corners[1].1),
                    )],
                    distance: 0.1,
                    second_distance: None,
                    tangent_chain: false,
                }),
            );
            part
        };
        let before = chamfered(0.6);
        // The chamfer names its edge by position, so the kernel only finds it
        // again once the edge reference moves too; the preview needs neither.
        let mut after = before.clone();
        let block = after.features[0].id;
        after.edit_feature(block, |f| set_distance(0.8)(&mut f.kind));
        let bent = PartPreview::new(exact(&before), before.clone())
            .between(&after)
            .unwrap()
            .mesh()
            .unwrap();
        let wanted = exact(&chamfered(0.8));
        assert!((volume(&bent) - volume(&wanted)).abs() < 1.0e-3);
    }

    #[test]
    fn sloping_sides_get_new_walls() {
        // A pyramid frustum: pulling its top adds a straight-sided block.
        let mesh = Mesh {
            positions: [
                (-1.0, 0.0, -1.0),
                (1.0, 0.0, -1.0),
                (1.0, 0.0, 1.0),
                (-1.0, 0.0, 1.0),
                (-0.5, 1.0, -0.5),
                (0.5, 1.0, -0.5),
                (0.5, 1.0, 0.5),
                (-0.5, 1.0, 0.5),
            ]
            .map(|(x, y, z)| Vec3::new(x, y, z))
            .to_vec(),
            faces: vec![
                vec![0, 1, 2, 3],
                vec![7, 6, 5, 4],
                vec![0, 4, 5, 1],
                vec![1, 5, 6, 2],
                vec![2, 6, 7, 3],
                vec![3, 7, 4, 0],
            ],
            groups: vec![0, 1, 2, 3, 4, 5],
            ..Default::default()
        };
        // Faces with vertices of their own, as the kernel's meshes have.
        let mut split = Mesh::default();
        for (face, group) in mesh.faces.iter().zip(&mesh.groups) {
            let at = split.positions.len() as u32;
            split
                .positions
                .extend(face.iter().map(|&v| mesh.positions[v as usize]));
            split.faces.push((at..at + face.len() as u32).collect());
            split.groups.push(*group);
        }
        let split = SharedMesh::new(split);
        let slide = |distance| Motion::Slide {
            point: Vec3::new(0.1, 1.0, 0.0),
            axis: Vec3::Y,
            distance,
        };
        let bent = |by: f32| {
            let prepared = Prepared {
                exact: split.clone(),
                motion: slide(0.0),
                bend: OnceLock::new(),
            };
            let steps = Steps {
                bends: vec![(Arc::new(prepared), by)],
                mesh: OnceLock::new(),
            };
            steps.bent().unwrap()
        };
        let whole = volume(&mesh);
        assert!((volume(&bent(0.5)) - (whole + 0.5)).abs() < 1.0e-4);
        // Pushed in, it leaves a pocket.
        assert!((volume(&bent(-0.25)) - (whole - 0.25)).abs() < 1.0e-4);
        assert_eq!(bent(0.5).faces.len(), 10);
        assert_eq!(bent(0.5).groups[6..], [6, 7, 8, 9]);
        // Shared vertices leave nothing to open, so there is no preview.
        assert!(Bend::new(&mesh, &slide(0.0)).is_none());
    }

    #[test]
    fn a_face_stops_before_the_far_side() {
        let base = cuboid(Vec3::ONE);
        let mut through = base.clone();
        through.push_feature(
            "Push/pull",
            FeatureKind::PushPull(PushPullFeature {
                face: FaceRef {
                    point: Vec3::new(0.3, 0.7, -0.1),
                    normal: Vec3::Y,
                },
                distance: -5.0,
            }),
        );
        let mesh = PartPreview::new(exact(&base), base.clone())
            .between(&through)
            .unwrap()
            .mesh()
            .unwrap();
        let v = volume(&mesh);
        assert!(v > 0.0 && v < 2.0e-3, "{v}");
    }

    #[test]
    fn a_recipe_is_made_once_and_a_missing_face_is_remembered() {
        let base = cuboid(Vec3::ONE);
        let mut preview = PartPreview::new(exact(&base), base.clone());
        let taller = cuboid(Vec3::new(1.0, 1.5, 1.0));
        let first = preview.between(&taller).unwrap().mesh().unwrap();
        let again = preview.between(&taller).unwrap().mesh().unwrap();
        assert!(first.same(&again));
        let mut elsewhere = base.clone();
        elsewhere.push_feature(
            "Push/pull",
            FeatureKind::PushPull(PushPullFeature {
                face: FaceRef {
                    point: Vec3::new(0.0, 40.0, 0.0),
                    normal: Vec3::Y,
                },
                distance: 0.2,
            }),
        );
        assert!(preview.between(&elsewhere).unwrap().mesh().is_none());
        assert!(preview.between(&elsewhere).is_none());
    }

    #[test]
    fn other_differences_wait_for_the_kernel() {
        let (part, [base, boss, _]) = plate();
        let mut preview = PartPreview::new(exact(&part), part.clone());
        assert!(preview.between(&part).is_none(), "nothing to change");
        let sketch = with(&part, boss, |kind| {
            if let FeatureKind::Extrude(extrude) = kind {
                extrude.sketch = circle(at_height(0.3), Vec2::ZERO, 0.3);
            }
        });
        assert!(preview.between(&sketch).is_none());
        let flipped = with(&part, boss, set_distance(-0.4));
        assert!(preview.between(&flipped).is_none());
        let two = with(
            &with(&part, base, set_distance(0.5)),
            boss,
            set_distance(0.5),
        );
        assert!(preview.between(&two).is_none());
        let mut gone = part.clone();
        gone.features.pop();
        gone.restamp();
        assert!(preview.between(&gone).is_none());
    }
}
