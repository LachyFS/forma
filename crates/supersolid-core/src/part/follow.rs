//! What was drawn or picked on a flat face goes with that face.
//!
//! Features store places: the plane of a sketch, the ends of an edge, a point
//! on a face. When an earlier step changes, the face under such a place moves
//! and the place would stay behind, so a pocket ends up inside a plate that was
//! made thicker. [`follow`] knows from the features alone which flat faces
//! moved and moves the places on them, step by step down the history.
//!
//! It covers the ends and straight sides of extrusions, boxes, the ends of
//! cylinders and cones, and faces that a push/pull moved. Other faces, such as
//! those of revolved, combined and imported bodies, are not followed.
use super::{
    EdgeRef, EdgeShape, ExtrudeExtent, ExtrudeFeature, FaceRef, Feature, FeatureKind,
    FeatureOperation, PrimitiveShape,
};
use crate::sketch::{Profile, SKETCH_TOLERANCE, Sketch, SketchCurve, SketchPlane};
use glam::{DMat4, DVec2, DVec3, Vec2};
use std::cell::OnceCell;

/// How far apart two directions may be and still be the same, as a cosine.
const SAME_WAY: f64 = 1.0 - 1.0e-5;
/// How far off a face a place on it may be, for its size. Places picked on a
/// tessellation carry single precision noise.
const ON_FACE: f64 = 2.0e-5;

/// Move the places in `features` that lie on faces the edit moved. `before`
/// holds the features that were edited, by index, as they were. Their own
/// places are what the edit made them, so only the others move.
pub(super) fn follow(features: &mut [Feature], before: &[(usize, FeatureKind)]) {
    let old = |index: usize| before.iter().find(|(i, _)| *i == index).map(|(_, k)| k);
    let Some(first) = before.iter().map(|(index, _)| *index).min() else {
        return;
    };
    // Renaming a step or editing a chamfer moves no face.
    let moves_faces = before.iter().any(|(index, kind)| {
        matches!(kind, FeatureKind::PushPull(_)) || {
            let (was, is) = (flats(kind), flats(&features[*index].kind));
            was.iter().any(|flat| {
                !is.iter()
                    .any(|new| new.role == flat.role && new.at == flat.at)
            })
        }
    });
    if !moves_faces {
        return;
    }
    let mut faces: Vec<Face> = Vec::new();
    for (index, feature) in features.iter_mut().enumerate() {
        let was = match old(index) {
            Some(kind) => Some(kind.clone()),
            None if index > first => carried(&feature.kind, &faces)
                .map(|kind| std::mem::replace(&mut feature.kind, kind)),
            None => None,
        };
        let is = &feature.kind;
        add_faces(&mut faces, was.as_ref().unwrap_or(is), is);
    }
}

/// Which of a feature's faces this is, the same before and after an edit.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Role {
    /// The flat end that looks along the axis, or against it.
    End { along: bool },
    /// The face of a box that looks along this axis, or against it.
    Box { axis: usize, along: bool },
    /// The side swept from this curve of the sketch.
    Side { curve: usize },
}

/// A place in space with axes: x and y in the face, `out` away from it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    origin: DVec3,
    x: DVec3,
    y: DVec3,
    out: DVec3,
}

impl Frame {
    fn local(&self, point: DVec3) -> DVec2 {
        let offset = point - self.origin;
        DVec2::new(offset.dot(self.x), offset.dot(self.y))
    }

    fn height(&self, point: DVec3) -> f64 {
        (point - self.origin).dot(self.out)
    }

    /// Where a point on this face is once the face is at `new`.
    fn carry(&self, new: &Frame, point: DVec3) -> DVec3 {
        let at = self.local(point);
        new.origin + new.x * at.x + new.y * at.y
    }

    fn turn(&self, new: &Frame, direction: DVec3) -> DVec3 {
        if (self.x, self.y, self.out) == (new.x, new.y, new.out) {
            return direction;
        }
        new.x * direction.dot(self.x)
            + new.y * direction.dot(self.y)
            + new.out * direction.dot(self.out)
    }

    fn raised(self, by: f64) -> Self {
        Self {
            origin: self.origin + self.out * by,
            ..self
        }
    }
}

/// The part of the plane the face covers.
#[derive(Clone, Debug)]
enum Area {
    /// The picked regions of a sketch, in its own coordinates.
    Regions(Box<Regions>),
    Rectangle {
        low: DVec2,
        high: DVec2,
    },
    Disc {
        radius: f64,
    },
}

#[derive(Clone, Debug)]
struct Regions {
    sketch: Sketch,
    picks: Vec<Vec2>,
    found: OnceCell<Vec<Profile>>,
}

impl Regions {
    fn profiles(&self) -> &[Profile] {
        self.found.get_or_init(|| {
            let mut profiles = self.sketch.profiles(SKETCH_TOLERANCE);
            if !self.picks.is_empty() {
                profiles.retain(|profile| self.picks.iter().any(|pick| profile.contains(*pick)));
            }
            profiles
        })
    }
}

impl Area {
    fn contains(&self, at: DVec2, slack: f64) -> bool {
        match self {
            // Holes count as covered: a sketch may lie over one.
            Self::Regions(regions) => {
                let near = |at: DVec2| {
                    regions
                        .profiles()
                        .iter()
                        .any(|profile| profile.outer.contains(at.as_vec2()))
                };
                // The rim of a region is neither in nor out, so look around.
                near(at)
                    || slack > 0.0
                        && (0..8).any(|k| {
                            let angle = f64::from(k) * std::f64::consts::FRAC_PI_4 + 0.3;
                            near(at + DVec2::from_angle(angle) * slack)
                        })
            }
            Self::Rectangle { low, high } => {
                at.cmpge(*low - slack).all() && at.cmple(*high + slack).all()
            }
            Self::Disc { radius } => at.length() <= radius + slack,
        }
    }

    /// Points the face covers, or that lie on its rim.
    fn samples(&self) -> Vec<DVec2> {
        match self {
            Self::Regions(regions) => regions
                .profiles()
                .iter()
                .flat_map(|profile| &profile.outer.segments)
                .map(|curve| curve.midpoint().as_dvec2())
                .collect(),
            Self::Rectangle { low, high } => vec![(*low + *high) * 0.5],
            Self::Disc { .. } => vec![DVec2::ZERO],
        }
    }
}

/// One flat face of a feature.
struct Flat {
    role: Role,
    at: Frame,
    area: Area,
    /// Which way is out is not known.
    either_way: bool,
    /// The curve of a side, in the coordinates of its sketch.
    line: Option<[DVec2; 2]>,
}

/// One flat face of the part, before and after the edit.
struct Face {
    old: Frame,
    new: Frame,
    area: Area,
    either_way: bool,
}

impl Face {
    fn slack(&self, point: DVec3) -> f64 {
        let size = self.old.origin.distance(point);
        (size.max(point.abs().max_element()) * ON_FACE).max(1.0e-7)
    }

    fn faces(&self, out: DVec3) -> bool {
        let along = self.old.out.dot(out);
        along > SAME_WAY || self.either_way && along < -SAME_WAY
    }

    /// Whether a point lies on the face or on its rim.
    fn holds(&self, point: DVec3) -> bool {
        let slack = self.slack(point);
        self.old.height(point).abs() <= slack
            && self.area.contains(self.old.local(point), slack * 4.0)
    }

    /// Whether a sketch lies on the face and drew something over it.
    fn carries(&self, sketch: &Sketch) -> bool {
        let plane = &sketch.plane;
        let origin = plane.origin.as_dvec3();
        if !self.faces(plane.normal().as_dvec3().normalize_or_zero()) {
            return false;
        }
        let drawn: Vec<Vec2> = sketch
            .entities
            .iter()
            .filter(|entity| !entity.construction)
            .flat_map(|entity| [Some(entity.curve.midpoint()), entity.curve.center()])
            .flatten()
            .collect();
        let Some(&place) = drawn.first() else {
            return false;
        };
        let place = plane.to_world(place).as_dvec3();
        if self.old.height(origin).abs() > self.slack(origin)
            || self.old.height(place).abs() > self.slack(place)
        {
            return false;
        }
        drawn.iter().any(|at| {
            let at = self.old.local(plane.to_world(*at).as_dvec3());
            self.area.contains(at, 0.0)
        }) || {
            // Or it was drawn all the way around the face.
            let samples = self.area.samples();
            let profiles = sketch.profiles(SKETCH_TOLERANCE);
            samples.iter().any(|at| {
                let at = self.old.origin + self.old.x * at.x + self.old.y * at.y;
                let at = plane.to_local(at.as_vec3());
                profiles.iter().any(|profile| profile.outer.contains(at))
            })
        }
    }
}

/// The face of the latest step that `wanted` accepts.
fn under(faces: &[Face], wanted: impl Fn(&Face) -> bool) -> Option<&Face> {
    faces.iter().rev().find(|face| wanted(face))
}

/// The feature with its places moved, or `None` when they stay.
fn carried(kind: &FeatureKind, faces: &[Face]) -> Option<FeatureKind> {
    let mut kind = kind.clone();
    let moved = match &mut kind {
        FeatureKind::Extrude(extrude) => carry_sketch(&mut extrude.sketch, faces),
        FeatureKind::Revolve(revolve) => carry_sketch(&mut revolve.sketch, faces),
        FeatureKind::PushPull(push) => carry_face(&mut push.face, faces),
        FeatureKind::Chamfer(chamfer) => {
            let mut moved = false;
            for edge in &mut chamfer.edges {
                moved |= carry_edge(edge, faces);
            }
            moved
        }
        _ => false,
    };
    moved.then_some(kind)
}

fn carry_sketch(sketch: &mut Sketch, faces: &[Face]) -> bool {
    let Some(face) = under(faces, |face| face.carries(sketch)) else {
        return false;
    };
    if face.old == face.new {
        return false;
    }
    let plane = &sketch.plane;
    let turned = |axis: glam::Vec3| face.old.turn(&face.new, axis.as_dvec3()).as_vec3();
    let new = SketchPlane {
        origin: face.old.carry(&face.new, plane.origin.as_dvec3()).as_vec3(),
        x_axis: turned(plane.x_axis),
        y_axis: turned(plane.y_axis),
    };
    let moved = new.is_valid() && new != *plane;
    if moved {
        sketch.plane = new;
    }
    moved
}

fn carry_face(reference: &mut FaceRef, faces: &[Face]) -> bool {
    let Some(face) = under(faces, |face| {
        face.faces(reference.normal.as_dvec3().normalize_or_zero())
            && face.holds(reference.point.as_dvec3())
    }) else {
        return false;
    };
    let new = FaceRef {
        point: face
            .old
            .carry(&face.new, reference.point.as_dvec3())
            .as_vec3(),
        normal: face
            .old
            .turn(&face.new, reference.normal.as_dvec3())
            .as_vec3(),
    };
    let moved = face.old != face.new && new.is_valid() && new != *reference;
    if moved {
        *reference = new;
    }
    moved
}

fn carry_edge(edge: &mut EdgeRef, faces: &[Face]) -> bool {
    let (Some(start), Some(end)) = (
        carry_corner(edge.start.as_dvec3(), faces),
        carry_corner(edge.end.as_dvec3(), faces),
    ) else {
        return false;
    };
    // The middle of a curve goes along when the whole curve does.
    let shift = start - edge.start.as_dvec3();
    let together = shift.abs_diff_eq(end - edge.end.as_dvec3(), 1.0e-6 * (1.0 + shift.length()));
    let place = |point: glam::Vec3| (point.as_dvec3() + shift).as_vec3();
    let shape = match edge.shape {
        EdgeShape::Line => EdgeShape::Line,
        _ if !together => return false,
        EdgeShape::Arc { mid } => EdgeShape::Arc { mid: place(mid) },
        EdgeShape::Curve { mid } => EdgeShape::Curve { mid: place(mid) },
        EdgeShape::Circle {
            center,
            axis,
            radius,
        } => EdgeShape::Circle {
            center: place(center),
            axis,
            radius,
        },
    };
    let new = EdgeRef {
        start: start.as_vec3(),
        end: end.as_vec3(),
        shape,
    };
    let moved = new.is_valid() && new != *edge;
    if moved {
        *edge = new;
    }
    moved
}

/// Where a corner is once the faces that meet there have moved. It stays where
/// it is when none of them did.
fn carry_corner(corner: DVec3, faces: &[Face]) -> Option<DVec3> {
    let mut here: Vec<&Face> = Vec::new();
    for face in faces.iter().rev() {
        // Of two faces in one plane the later one counts.
        let known = here
            .iter()
            .any(|other| other.old.out.dot(face.old.out).abs() > SAME_WAY);
        if !known && face.holds(corner) {
            here.push(face);
        }
    }
    let Some(face) = here.iter().find(|face| face.old != face.new) else {
        return Some(corner);
    };
    // Onto each face in turn until it lies on all of them. Square corners are
    // there after one round.
    let mut at = face.old.carry(&face.new, corner);
    for _ in 0..200 {
        let mut off = 0.0_f64;
        for face in &here {
            let height = face.new.height(at);
            at -= face.new.out * height;
            off = off.max(height.abs());
        }
        if off <= 1.0e-9 {
            break;
        }
    }
    at.is_finite().then_some(at)
}

/// Pair the faces a feature made before with those it makes now.
fn add_faces(faces: &mut Vec<Face>, was: &FeatureKind, is: &FeatureKind) {
    if let (FeatureKind::PushPull(was), FeatureKind::PushPull(is)) = (was, is) {
        let out = was.face.normal.as_dvec3().normalize_or_zero();
        let pushed = under(faces, |face| {
            face.faces(out) && face.holds(was.face.point.as_dvec3())
        })
        .map(|face| {
            // The push knows which way is out of a side.
            let way = if face.old.out.dot(out) < 0.0 {
                -1.0
            } else {
                1.0
            };
            let pushed = |frame: Frame, distance: f32| {
                Frame {
                    out: frame.out * way,
                    ..frame
                }
                .raised(f64::from(distance))
            };
            Face {
                old: pushed(face.old, was.distance),
                new: pushed(face.new, is.distance),
                area: face.area.clone(),
                either_way: false,
            }
        });
        faces.extend(pushed);
        return;
    }
    // What a step adds has no face in common with what it cuts away.
    let cuts = |kind: &FeatureKind| match kind {
        FeatureKind::Extrude(extrude) => extrude.operation == FeatureOperation::Cut,
        FeatureKind::Primitive(primitive) => primitive.operation == FeatureOperation::Cut,
        _ => false,
    };
    if cuts(was) != cuts(is) {
        return;
    }
    let new = flats(is);
    for old in flats(was) {
        let Some(new) = new.iter().find(|new| new.role == old.role) else {
            continue;
        };
        let at = match (old.line, new.line) {
            (Some(from), Some(to)) => {
                let Some(at) = side_moved(from, to, &old.at, &new.at) else {
                    continue;
                };
                at
            }
            _ => new.at,
        };
        faces.push(Face {
            old: old.at,
            new: at,
            area: old.area,
            either_way: old.either_way,
        });
    }
}

/// Where the side of a line is when the line moved. Moving along itself and
/// growing longer leave the side in place. A line that turned is not followed.
fn side_moved(from: [DVec2; 2], to: [DVec2; 2], old: &Frame, new: &Frame) -> Option<Frame> {
    if from == to {
        return Some(*new);
    }
    let along = (from[1] - from[0]).try_normalize()?;
    let now = (to[1] - to[0]).try_normalize()?;
    if along.dot(now) < SAME_WAY {
        return None;
    }
    // `new` sits at the middle of the new line. Go back along the line to where
    // the middle of the old one was.
    let slid = ((to[0] + to[1]) - (from[0] + from[1])).dot(along) * 0.5;
    let origin = new.origin - new.x * slid;
    let same = old.x.dot(new.x) > SAME_WAY && old.y.dot(new.y) > SAME_WAY;
    Some(if same {
        Frame { origin, ..*old }
    } else {
        Frame { origin, ..*new }
    })
}

/// The flat faces that can be told from the feature alone.
fn flats(kind: &FeatureKind) -> Vec<Flat> {
    match kind {
        FeatureKind::Extrude(extrude) => extrude_flats(extrude),
        FeatureKind::Primitive(primitive) => {
            let place = primitive.placement.matrix().as_dmat4();
            let cut = primitive.operation == FeatureOperation::Cut;
            match primitive.shape {
                PrimitiveShape::Box { size } => {
                    let half = size.as_dvec3() * 0.5;
                    (0..3)
                        .flat_map(|axis| [(axis, true), (axis, false)])
                        .map(|(axis, along)| {
                            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                            let reach = DVec2::new(half[u], half[v]);
                            Flat {
                                role: Role::Box { axis, along },
                                at: placed(&place, axis, along != cut, along, half[axis]),
                                area: Area::Rectangle {
                                    low: -reach,
                                    high: reach,
                                },
                                either_way: false,
                                line: None,
                            }
                        })
                        .collect()
                }
                PrimitiveShape::Cylinder { radius, height } => {
                    round_ends(&place, cut, height, [radius, radius])
                }
                PrimitiveShape::Cone {
                    bottom_radius,
                    top_radius,
                    height,
                } => round_ends(&place, cut, height, [bottom_radius, top_radius]),
                PrimitiveShape::Sphere { .. } | PrimitiveShape::Torus { .. } => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// The frame of a primitive's face `reach` from its middle on one side of an
/// axis. `looks_along` says which way is out, which a cut turns around.
fn placed(place: &DMat4, axis: usize, looks_along: bool, side: bool, reach: f64) -> Frame {
    let axes = [DVec3::X, DVec3::Y, DVec3::Z];
    let turn = |axis: usize| place.transform_vector3(axes[axis]).normalize_or_zero();
    let reach = if side { reach } else { -reach };
    Frame {
        origin: place.transform_point3(axes[axis] * reach),
        x: turn((axis + 1) % 3),
        y: turn((axis + 2) % 3),
        out: if looks_along { turn(axis) } else { -turn(axis) },
    }
}

fn round_ends(place: &DMat4, cut: bool, height: f32, radii: [f32; 2]) -> Vec<Flat> {
    [(false, radii[0]), (true, radii[1])]
        .into_iter()
        .filter(|(_, radius)| *radius > 0.0)
        .map(|(along, radius)| Flat {
            role: Role::End { along },
            at: placed(place, 1, along != cut, along, f64::from(height) * 0.5),
            area: Area::Disc {
                radius: f64::from(radius),
            },
            either_way: false,
            line: None,
        })
        .collect()
}

fn extrude_flats(extrude: &ExtrudeFeature) -> Vec<Flat> {
    let distance = f64::from(extrude.distance) * if extrude.flip { -1.0 } else { 1.0 };
    let (start, end) = match extrude.extent {
        ExtrudeExtent::OneSide => (0.0, distance),
        ExtrudeExtent::Symmetric => (-distance.abs() * 0.5, distance.abs() * 0.5),
        ExtrudeExtent::TwoSides { back_distance } => {
            let back = f64::from(back_distance);
            (if extrude.flip { back } else { -back }, distance)
        }
        ExtrudeExtent::ThroughAll | ExtrudeExtent::ToPlane { .. } => return Vec::new(),
    };
    let plane = &extrude.sketch.plane;
    let (x, y) = (plane.x_axis.as_dvec3(), plane.y_axis.as_dvec3());
    let normal = x.cross(y).normalize_or_zero();
    let origin = plane.origin.as_dvec3();
    let (low, high) = (start.min(end), start.max(end));
    // A cut leaves faces that look into the space it made.
    let cut = extrude.operation == FeatureOperation::Cut;
    let regions = Area::Regions(Box::new(Regions {
        sketch: extrude.sketch.clone(),
        picks: extrude.profiles.clone(),
        found: OnceCell::new(),
    }));
    let mut flats: Vec<Flat> = [(false, low), (true, high)]
        .into_iter()
        .map(|(up, offset)| Flat {
            role: Role::End { along: up != cut },
            at: Frame {
                origin: origin + normal * offset,
                x,
                y,
                out: if up != cut { normal } else { -normal },
            },
            area: regions.clone(),
            either_way: false,
            line: None,
        })
        .collect();
    for (curve, entity) in extrude.sketch.entities.iter().enumerate() {
        let SketchCurve::Line { start, end } = entity.curve else {
            continue;
        };
        let line = [start.as_dvec2(), end.as_dvec2()];
        let Some(along) = (line[1] - line[0]).try_normalize() else {
            continue;
        };
        if entity.construction {
            continue;
        }
        let middle = (line[0] + line[1]) * 0.5;
        let across = x * along.x + y * along.y;
        let half = line[0].distance(line[1]) * 0.5;
        flats.push(Flat {
            role: Role::Side { curve },
            at: Frame {
                origin: origin + x * middle.x + y * middle.y,
                x: across,
                y: normal,
                out: across.cross(normal),
            },
            area: Area::Rectangle {
                low: DVec2::new(-half, low),
                high: DVec2::new(half, high),
            },
            either_way: true,
            line: Some(line),
        });
    }
    flats
}

#[cfg(test)]
mod tests;
