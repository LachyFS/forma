//! What a sketch knows about its curves beyond their shape: how they relate,
//! the dimensions that drive or measure them, the edges they follow and the
//! face they were drawn on.
//!
//! The curves stay the authoritative geometry, so profiles, the kernel,
//! picking and export never read any of this. Constraints name curves and
//! their points by [`SketchId`]; two curves share a corner only when a
//! [`ConstraintKind::Coincident`] says so.
use super::{
    MAX_SKETCH_COORDINATE, MAX_SKETCH_ENTITIES, SKETCH_JOIN_TOLERANCE, SKETCH_TOLERANCE, Sketch,
    SketchCurve, SketchEntity, arrangement,
};
use crate::expression::{MAX_EXPRESSION_BYTES, check_name};
use crate::{EdgeRef, Expression, FaceRef, FxHashMap, Quantity};
use anyhow::{Result, bail, ensure};
use glam::{DVec2, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::f64::consts::TAU;
use std::ops::Not;

/// Most constraints in one sketch.
pub const MAX_SKETCH_CONSTRAINTS: usize = 50_000;
/// Most dimensions in one sketch.
pub const MAX_SKETCH_DIMENSIONS: usize = 10_000;

/// Names a curve, point, constraint or dimension for the life of its sketch.
/// All four share one id space (see [`Sketch::next_id`]).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct SketchId(pub u32);

impl SketchId {
    /// Not assigned: curves drawn or saved before sketches had ids, until
    /// [`Sketch::adopt`] runs.
    pub const NONE: Self = Self(0);

    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }
}

/// A point that belongs to no curve, such as the corner two filleted lines
/// would have met at.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SketchPoint {
    pub id: SketchId,
    pub at: Vec2,
}

/// A point a constraint or dimension can hold on to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PointRef {
    /// The plane's origin, which never moves.
    Origin,
    /// A [`SketchPoint`].
    Point { id: SketchId },
    /// Where a line or arc starts.
    Start { id: SketchId },
    /// Where a line or arc ends.
    End { id: SketchId },
    /// The centre of an arc or circle.
    Center { id: SketchId },
}

impl PointRef {
    /// The curve or free point this belongs to; `None` for the origin.
    pub fn owner(self) -> Option<SketchId> {
        match self {
            Self::Origin => None,
            Self::Point { id } | Self::Start { id } | Self::End { id } | Self::Center { id } => {
                Some(id)
            }
        }
    }
}

/// A curve a constraint or dimension can hold on to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CurveRef {
    /// The line through the origin along the plane's x axis.
    AxisX,
    /// The line through the origin along the plane's y axis.
    AxisY,
    Entity {
        id: SketchId,
    },
}

impl CurveRef {
    /// The curve named; `None` for the axes.
    pub fn entity(self) -> Option<SketchId> {
        match self {
            Self::AxisX | Self::AxisY => None,
            Self::Entity { id } => Some(id),
        }
    }
}

/// A relation the solver keeps true.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SketchConstraint {
    pub id: SketchId,
    #[serde(flatten)]
    pub kind: ConstraintKind,
    /// Added by a snap or by [`Sketch::adopt`] rather than asked for.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub auto: bool,
}

/// Lines include the axes wherever a [`CurveRef`] is expected to be straight.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConstraintKind {
    /// Two points in one place.
    Coincident { a: PointRef, b: PointRef },
    /// Two points at one height. A horizontal line names its two ends.
    Horizontal { a: PointRef, b: PointRef },
    /// One point straight above the other. A vertical line names its ends.
    Vertical { a: PointRef, b: PointRef },
    /// Two lines in one direction.
    Parallel { a: CurveRef, b: CurveRef },
    /// Two lines at a right angle.
    Perpendicular { a: CurveRef, b: CurveRef },
    /// Two lines on one infinite line.
    Collinear { a: CurveRef, b: CurveRef },
    /// Two curves that touch without crossing; at least one is round.
    Tangent {
        a: CurveRef,
        b: CurveRef,
        /// The end the two curves share, when they meet at one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<PointRef>,
        /// Which of the possible tangencies was drawn. It is stored when the
        /// constraint is made and never worked out again, so a solve cannot
        /// flip the shape. Not used when `at` is given.
        ///
        /// Against a line: 1 when the centre is on the line's left (looking
        /// from its start to its end), -1 on its right. Between two round
        /// curves: 0 when they touch from outside, 1 when `b` is inside `a`,
        /// -1 when `a` is inside `b`.
        #[serde(default)]
        side: i8,
    },
    /// Two lines of one length, or two arcs or circles of one radius.
    Equal { a: CurveRef, b: CurveRef },
    /// Two arcs or circles around one centre.
    Concentric { a: CurveRef, b: CurveRef },
    /// `point` halfway between `a` and `b`.
    Midpoint {
        point: PointRef,
        a: PointRef,
        b: PointRef,
    },
    /// `a` and `b` mirrored across the line `axis`.
    Symmetric {
        a: PointRef,
        b: PointRef,
        axis: CurveRef,
    },
    /// `point` somewhere on `curve`, or on its extension.
    PointOnCurve { point: PointRef, curve: CurveRef },
    /// Held where it is.
    Fixed { target: FixedTarget },
}

/// What a [`ConstraintKind::Fixed`] holds, with the geometry to hold it to.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FixedTarget {
    Point { point: PointRef, at: DVec2 },
    Curve { id: SketchId, curve: SketchCurve },
}

/// A labelled length or angle that drives the geometry, or only measures it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SketchDimension {
    pub id: SketchId,
    /// What formulas call it, by the rules of
    /// [`check_name`](crate::expression::check_name). Unique in its sketch
    /// whatever the case; `d1`, `d2` until renamed.
    pub name: String,
    pub kind: DimensionKind,
    /// Metres or radians. With an `expression`, what it last came to.
    pub value: f64,
    /// The formula typed; `None` for a plain number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<Expression>,
    /// A reference dimension: it follows the geometry instead of driving it.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub driven: bool,
    /// Where the label sits, as an offset from what it measures, in sketch
    /// units.
    #[serde(default)]
    pub label: Vec2,
}

/// As with [`ConstraintKind`], lines include the axes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DimensionKind {
    /// Between two points, along the line joining them.
    Distance {
        a: PointRef,
        b: PointRef,
    },
    /// From `a` to `b` along x: negative when `b` is to the left.
    DistanceX {
        a: PointRef,
        b: PointRef,
    },
    /// From `a` to `b` along y: negative when `b` is below.
    DistanceY {
        a: PointRef,
        b: PointRef,
    },
    /// From a line to a point. `side` is 1 when the point is on the line's
    /// left and -1 on its right, stored so a solve cannot swap them.
    PointLine {
        point: PointRef,
        line: CurveRef,
        side: i8,
    },
    /// Between parallel lines; `side` places `b` relative to `a`.
    LineLine {
        a: CurveRef,
        b: CurveRef,
        side: i8,
    },
    Length {
        line: SketchId,
    },
    Radius {
        curve: SketchId,
    },
    Diameter {
        curve: SketchId,
    },
    /// Counter clockwise from `a` to `b`, each taken from its start to its
    /// end, or backwards when its flip is set.
    Angle {
        a: CurveRef,
        b: CurveRef,
        #[serde(default, skip_serializing_if = "Not::not")]
        flip_a: bool,
        #[serde(default, skip_serializing_if = "Not::not")]
        flip_b: bool,
    },
}

impl DimensionKind {
    /// What the value measures: a length or an angle.
    pub fn quantity(&self) -> Quantity {
        match self {
            Self::Angle { .. } => Quantity::Angle,
            _ => Quantity::Length,
        }
    }
}

/// Marks a curve that follows an edge of a part.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Projection {
    pub entity: SketchId,
    pub source: ProjectionSource,
}

/// An edge of a part object. The object may no longer exist.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectionSource {
    pub object: u64,
    /// In the object's part space.
    pub edge: EdgeRef,
}

/// The face a sketch was drawn on, for its outline, snaps and name while
/// editing. The object may no longer exist.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FaceSupport {
    pub object: u64,
    /// A point on the face, in the object's space.
    pub point: Vec3,
    /// The outward normal there.
    pub normal: Vec3,
}

/// What an id stands for, as far as references to it care.
#[derive(Clone, Copy, PartialEq)]
enum Item {
    Point,
    Line,
    Arc,
    Circle,
    /// A constraint or dimension. Nothing refers to these.
    Relation,
}

/// Everything in a sketch that has an id, by id.
struct Items(FxHashMap<SketchId, Item>);

impl Items {
    fn of(sketch: &Sketch) -> Self {
        let entities = sketch
            .entities
            .iter()
            .filter(|entity| !entity.id.is_none())
            .map(|entity| (entity.id, Item::from(&entity.curve)));
        let points = sketch.points.iter().map(|point| (point.id, Item::Point));
        let constraints = sketch.constraints.iter().map(|c| (c.id, Item::Relation));
        let dimensions = sketch.dimensions.iter().map(|d| (d.id, Item::Relation));
        Self(
            entities
                .chain(points)
                .chain(constraints)
                .chain(dimensions)
                .collect(),
        )
    }

    fn get(&self, id: SketchId) -> Option<Item> {
        self.0.get(&id).copied()
    }

    fn point(&self, point: PointRef) -> bool {
        match point {
            PointRef::Origin => true,
            PointRef::Point { id } => self.get(id) == Some(Item::Point),
            PointRef::Start { id } | PointRef::End { id } => {
                matches!(self.get(id), Some(Item::Line | Item::Arc))
            }
            PointRef::Center { id } => self.round(id),
        }
    }

    fn round(&self, id: SketchId) -> bool {
        matches!(self.get(id), Some(Item::Arc | Item::Circle))
    }

    fn line(&self, id: SketchId) -> bool {
        self.get(id) == Some(Item::Line)
    }

    fn entity(&self, id: SketchId) -> bool {
        self.line(id) || self.round(id)
    }

    fn straight(&self, curve: CurveRef) -> bool {
        curve.entity().is_none_or(|id| self.line(id))
    }

    fn curved(&self, curve: CurveRef) -> bool {
        curve.entity().is_some_and(|id| self.round(id))
    }
}

impl From<&SketchCurve> for Item {
    fn from(curve: &SketchCurve) -> Self {
        match curve {
            SketchCurve::Line { .. } => Self::Line,
            SketchCurve::Arc { .. } => Self::Arc,
            SketchCurve::Circle { .. } => Self::Circle,
        }
    }
}

fn is_position(p: DVec2) -> bool {
    p.is_finite() && p.abs().max_element() <= f64::from(MAX_SKETCH_COORDINATE)
}

impl ConstraintKind {
    /// Whether everything this names is in the sketch and of the right kind,
    /// and no two references are one thing related to itself.
    fn resolves(&self, items: &Items) -> bool {
        match *self {
            Self::Coincident { a, b } | Self::Horizontal { a, b } | Self::Vertical { a, b } => {
                a != b && items.point(a) && items.point(b)
            }
            Self::Parallel { a, b } | Self::Perpendicular { a, b } | Self::Collinear { a, b } => {
                a != b && items.straight(a) && items.straight(b)
            }
            Self::Tangent { a, b, at, .. } => {
                a != b
                    && [a, b].iter().all(|&c| items.straight(c) || items.curved(c))
                    && (items.curved(a) || items.curved(b))
                    && at.is_none_or(|point| items.point(point))
            }
            Self::Equal { a, b } => {
                let lines = |c: CurveRef| c.entity().is_some_and(|id| items.line(id));
                a != b && ((lines(a) && lines(b)) || (items.curved(a) && items.curved(b)))
            }
            Self::Concentric { a, b } => a != b && items.curved(a) && items.curved(b),
            Self::Midpoint { point, a, b } => {
                a != b && point != a && point != b && [point, a, b].iter().all(|&p| items.point(p))
            }
            Self::Symmetric { a, b, axis } => {
                a != b && items.point(a) && items.point(b) && items.straight(axis)
            }
            Self::PointOnCurve { point, curve } => {
                items.point(point) && (items.straight(curve) || items.curved(curve))
            }
            Self::Fixed { target } => match target {
                FixedTarget::Point { point, .. } => items.point(point),
                FixedTarget::Curve { id, curve } => items.get(id) == Some(Item::from(&curve)),
            },
        }
    }

    /// Whether the numbers stored beside the references make sense.
    fn values_are_valid(&self, items: &Items) -> bool {
        match *self {
            Self::Tangent { a, b, at, side } => {
                let against_line = at.is_none() && (items.straight(a) || items.straight(b));
                (-1..=1).contains(&side) && (side != 0 || !against_line)
            }
            Self::Fixed { target } => match target {
                FixedTarget::Point { at, .. } => is_position(at),
                FixedTarget::Curve { curve, .. } => curve.is_valid(),
            },
            _ => true,
        }
    }
}

impl DimensionKind {
    /// As [`ConstraintKind::resolves`].
    fn resolves(&self, items: &Items) -> bool {
        match *self {
            Self::Distance { a, b } | Self::DistanceX { a, b } | Self::DistanceY { a, b } => {
                a != b && items.point(a) && items.point(b)
            }
            Self::PointLine { point, line, .. } => items.point(point) && items.straight(line),
            Self::LineLine { a, b, .. } | Self::Angle { a, b, .. } => {
                a != b && items.straight(a) && items.straight(b)
            }
            Self::Length { line } => items.line(line),
            Self::Radius { curve } | Self::Diameter { curve } => items.round(curve),
        }
    }
}

impl SketchDimension {
    /// Whether `value` is one this dimension could have.
    pub fn accepts(&self, value: f64) -> bool {
        // Farther than any two points of a valid sketch can be apart.
        let farthest = f64::from(MAX_SKETCH_COORDINATE) * 8.0;
        let size = value.abs();
        // Comparisons with a value that is not a number are all false.
        match self.kind {
            DimensionKind::Angle { .. } => size <= TAU,
            DimensionKind::DistanceX { .. } | DimensionKind::DistanceY { .. } => size <= farthest,
            // A measured length may well be zero, but nothing can be driven
            // to a length of zero or less.
            _ => size <= farthest && (self.driven || value > 0.0),
        }
    }

    fn values_are_valid(&self) -> bool {
        let side = match self.kind {
            DimensionKind::PointLine { side, .. } | DimensionKind::LineLine { side, .. } => {
                side.abs() == 1
            }
            _ => true,
        };
        // Whether the formula can be worked out is not checked: it may use a
        // name that is gone, and the last value still stands.
        let expression = self.expression.as_ref().is_none_or(|expression| {
            !expression.text.trim().is_empty() && expression.text.len() <= MAX_EXPRESSION_BYTES
        });
        self.accepts(self.value) && side && expression && is_position(self.label.as_dvec2())
    }
}

impl SketchEntity {
    /// The points other geometry can be constrained to, with their places.
    pub fn points(&self) -> impl Iterator<Item = (PointRef, Vec2)> + use<> {
        let (id, curve) = (self.id, self.curve);
        let ends = !curve.is_closed();
        [
            ends.then(|| (PointRef::Start { id }, curve.start())),
            ends.then(|| (PointRef::End { id }, curve.end())),
            curve
                .center()
                .map(|center| (PointRef::Center { id }, center)),
        ]
        .into_iter()
        .flatten()
    }
}

impl Sketch {
    /// The curve with this id.
    pub fn entity(&self, id: SketchId) -> Option<&SketchEntity> {
        self.entities
            .iter()
            .find(|entity| !id.is_none() && entity.id == id)
    }

    /// Where a referenced point is now.
    pub fn position(&self, point: PointRef) -> Option<Vec2> {
        match point {
            PointRef::Origin => Some(Vec2::ZERO),
            PointRef::Point { id } => self.points.iter().find(|p| p.id == id).map(|p| p.at),
            PointRef::Start { id } | PointRef::End { id } | PointRef::Center { id } => self
                .entity(id)?
                .points()
                .find(|(named, _)| *named == point)
                .map(|(_, at)| at),
        }
    }

    /// The next unused id. Ids are never given out twice, so one that was
    /// deleted cannot come to mean something else.
    pub fn allocate_id(&mut self) -> SketchId {
        let id = self.next_id.max(1);
        // At the very end of the range `next_id` stops moving, and
        // validation refuses the edit instead of an id being repeated.
        self.next_id = id.saturating_add(1);
        SketchId(id)
    }

    /// Gives every curve an id, and records corners that only happened to
    /// match as shared: points of curves that had no id become coincident
    /// with the first point within [`SKETCH_JOIN_TOLERANCE`] of them. Nothing
    /// else is guessed, nothing moves, and constraints between curves that
    /// already had ids are left alone. Returns whether anything changed.
    ///
    /// Call it on the copy being edited, not on load, so opening an old
    /// sketch and closing it again changes nothing.
    pub fn adopt(&mut self) -> bool {
        if !self.entities.iter().any(|entity| entity.id.is_none()) {
            return false;
        }
        // Ends the arrangement treats as joined should end up joined.
        let tolerance =
            arrangement::effective_tolerance(&self.entities, f64::from(SKETCH_JOIN_TOLERANCE));
        let mut hubs = Hubs::new(tolerance);
        // Curves with ids go first and their matches are ignored: if two of
        // them meet without a constraint, someone removed it.
        for entity in self.entities.iter().filter(|entity| !entity.id.is_none()) {
            hubs.join(entity).for_each(drop);
        }
        let mut joined = Vec::new();
        for index in 0..self.entities.len() {
            if !self.entities[index].id.is_none() {
                continue;
            }
            self.entities[index].id = self.allocate_id();
            joined.extend(hubs.join(&self.entities[index]));
        }
        // Past the limit the remaining corners stay loose, as they were,
        // rather than making an old sketch impossible to edit.
        joined.truncate(MAX_SKETCH_CONSTRAINTS.saturating_sub(self.constraints.len()));
        for (a, b) in joined {
            let id = self.allocate_id();
            self.constraints.push(SketchConstraint {
                id,
                kind: ConstraintKind::Coincident { a, b },
                auto: true,
            });
        }
        true
    }

    /// Removes constraints, dimensions and projections that name something
    /// the sketch does not have. Returns how many went.
    pub fn drop_dangling(&mut self) -> usize {
        let count = |s: &Self| s.constraints.len() + s.dimensions.len() + s.projections.len();
        let before = count(self);
        if before == 0 {
            return 0;
        }
        let items = Items::of(self);
        self.constraints.retain(|c| c.kind.resolves(&items));
        self.dimensions.retain(|d| d.kind.resolves(&items));
        self.projections.retain(|p| items.entity(p.entity));
        before - count(self)
    }

    /// The same drawing with every length in sketch coordinates multiplied by
    /// `scale`. Projections and the support stay: they are in the space of
    /// the object they name. Formulas for lengths go, leaving their values,
    /// because they would come to the unscaled lengths again.
    pub fn scaled(&self, scale: f32) -> Self {
        let mut scaled = self.clone();
        let precise = f64::from(scale);
        for entity in &mut scaled.entities {
            entity.curve = entity.curve.scaled(scale);
        }
        for point in &mut scaled.points {
            point.at *= scale;
        }
        for constraint in &mut scaled.constraints {
            if let ConstraintKind::Fixed { target } = &mut constraint.kind {
                match target {
                    FixedTarget::Point { at, .. } => *at *= precise,
                    FixedTarget::Curve { curve, .. } => *curve = curve.scaled(scale),
                }
            }
        }
        for dimension in &mut scaled.dimensions {
            if dimension.kind.quantity() == Quantity::Length {
                dimension.value *= precise;
                dimension.expression = None;
            }
            dimension.label *= scale;
        }
        scaled
    }

    /// Whether both sketches have the same curves in the same order, whatever
    /// their ids and constraints.
    pub fn same_curves(&self, other: &Self) -> bool {
        fn curves(sketch: &Sketch) -> impl Iterator<Item = (SketchCurve, bool)> {
            sketch.entities.iter().map(|e| (e.curve, e.construction))
        }
        curves(self).eq(curves(other))
    }

    /// Rough heap memory, for undo history budgets.
    pub fn approximate_bytes(&self) -> usize {
        fn held<T>(items: &[T]) -> usize {
            std::mem::size_of_val(items)
        }
        held(&self.entities)
            + held(&self.points)
            + held(&self.constraints)
            + held(&self.dimensions)
            + held(&self.projections)
            + self
                .dimensions
                .iter()
                .map(|d| d.name.len() + d.expression.as_ref().map_or(0, |e| e.text.len()))
                .sum::<usize>()
    }

    pub(super) fn validate_relations(&self) -> Result<()> {
        ensure!(
            self.points.len() <= MAX_SKETCH_ENTITIES,
            "Sketch exceeds {MAX_SKETCH_ENTITIES} points"
        );
        ensure!(
            self.constraints.len() <= MAX_SKETCH_CONSTRAINTS,
            "Sketch exceeds {MAX_SKETCH_CONSTRAINTS} constraints"
        );
        ensure!(
            self.dimensions.len() <= MAX_SKETCH_DIMENSIONS,
            "Sketch exceeds {MAX_SKETCH_DIMENSIONS} dimensions"
        );
        if let Some(support) = self.support {
            let face = FaceRef {
                point: support.point,
                normal: support.normal,
            };
            ensure!(face.is_valid(), "Invalid sketch face");
        }
        // Only curves may go without an id.
        let mut count = 0;
        for id in self
            .entities
            .iter()
            .map(|entity| entity.id)
            .filter(|id| !id.is_none())
            .chain(self.points.iter().map(|point| point.id))
            .chain(self.constraints.iter().map(|constraint| constraint.id))
            .chain(self.dimensions.iter().map(|dimension| dimension.id))
        {
            ensure!(
                !id.is_none() && id.0 < self.next_id,
                "Sketch ids must be nonzero and below the sketch's next id"
            );
            count += 1;
        }
        if count == 0 {
            // Every sketch drawn before ids existed, and most previews.
            ensure!(
                self.projections.is_empty(),
                "A projection names a missing sketch curve"
            );
            return Ok(());
        }
        let items = Items::of(self);
        ensure!(items.0.len() == count, "Sketch ids must be unique");
        for point in &self.points {
            ensure!(
                is_position(point.at.as_dvec2()),
                "Invalid sketch point {}",
                point.id.0
            );
        }
        for constraint in &self.constraints {
            ensure!(
                constraint.kind.resolves(&items),
                "Sketch constraint {} names missing or unsuitable geometry",
                constraint.id.0
            );
            ensure!(
                constraint.kind.values_are_valid(&items),
                "Invalid sketch constraint {}",
                constraint.id.0
            );
        }
        let mut names = BTreeSet::new();
        for dimension in &self.dimensions {
            if let Err(reason) = check_name(&dimension.name) {
                bail!("Invalid dimension name {:?}: {reason}", dimension.name);
            }
            ensure!(
                names.insert(dimension.name.to_lowercase()),
                "Two dimensions are named {}",
                dimension.name
            );
            ensure!(
                dimension.kind.resolves(&items),
                "Dimension {} names missing or unsuitable geometry",
                dimension.name
            );
            ensure!(
                dimension.values_are_valid(),
                "Invalid value for dimension {}",
                dimension.name
            );
        }
        let mut projected = BTreeSet::new();
        for projection in &self.projections {
            ensure!(
                items.entity(projection.entity),
                "A projection names a missing sketch curve"
            );
            ensure!(
                projected.insert(projection.entity),
                "Sketch curve {} follows two edges",
                projection.entity.0
            );
            ensure!(
                projection.source.edge.is_valid(),
                "Invalid edge for projected sketch curve {}",
                projection.entity.0
            );
        }
        Ok(())
    }
}

/// Groups points that lie together, found through a grid with cells the size
/// of the tolerance (as `arrangement::PointSet`).
struct Hubs {
    tolerance: f64,
    cells: FxHashMap<(i64, i64), Vec<usize>>,
    hubs: Vec<Hub>,
}

/// The first point of a group, which the others are tied to.
struct Hub {
    point: PointRef,
    at: DVec2,
    /// The curve that joined last. A curve's points arrive together, so this
    /// is enough to tell whether it is already in the group.
    last: SketchId,
}

impl Hubs {
    fn new(tolerance: f64) -> Self {
        Self {
            tolerance,
            cells: FxHashMap::default(),
            hubs: Vec::new(),
        }
    }

    /// Puts each point of `entity` in the nearest group within reach, or
    /// starts one. Yields the points that joined a group, each after the
    /// group's first point.
    fn join(&mut self, entity: &SketchEntity) -> impl Iterator<Item = (PointRef, PointRef)> {
        // A curve shorter than the tolerance would otherwise reach past the
        // corner it belongs to and be tied to the next one along.
        let half = (f64::from(entity.curve.length()) * 0.5).max(f64::from(SKETCH_TOLERANCE));
        let reach = self.tolerance.min(half);
        let owner = entity.id;
        entity.points().filter_map(move |(point, at)| {
            Some((self.add(owner, point, at.as_dvec2(), reach)?, point))
        })
    }

    /// Two points of one curve never share a group: joining the ends of a
    /// short line would make it vanish.
    fn add(&mut self, owner: SketchId, point: PointRef, at: DVec2, reach: f64) -> Option<PointRef> {
        let cell = |v: f64| (v / self.tolerance).floor() as i64;
        let (x, y) = (cell(at.x), cell(at.y));
        let nearest = (-1..=1)
            .flat_map(|dx| (-1..=1).map(move |dy| (x + dx, y + dy)))
            .filter_map(|key| self.cells.get(&key))
            .flatten()
            .map(|&index| (index, self.hubs[index].at.distance(at)))
            .filter(|&(index, distance)| distance <= reach && self.hubs[index].last != owner)
            .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        if let Some((index, _)) = nearest {
            self.hubs[index].last = owner;
            return Some(self.hubs[index].point);
        }
        self.cells.entry((x, y)).or_default().push(self.hubs.len());
        self.hubs.push(Hub {
            point,
            at,
            last: owner,
        });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EdgeShape, LengthUnit, SketchPlane};

    const MM: f32 = 1.0e-3;

    fn id(value: u32) -> SketchId {
        SketchId(value)
    }

    fn start(value: u32) -> PointRef {
        PointRef::Start { id: id(value) }
    }

    fn end(value: u32) -> PointRef {
        PointRef::End { id: id(value) }
    }

    fn center(value: u32) -> PointRef {
        PointRef::Center { id: id(value) }
    }

    fn curve(value: u32) -> CurveRef {
        CurveRef::Entity { id: id(value) }
    }

    /// Millimetres in, a line without an id out.
    fn line(a: (f32, f32), b: (f32, f32)) -> SketchEntity {
        SketchEntity::new(SketchCurve::Line {
            start: Vec2::new(a.0, a.1) * MM,
            end: Vec2::new(b.0, b.1) * MM,
        })
    }

    fn circle(center: (f32, f32), radius: f32) -> SketchEntity {
        SketchEntity::new(SketchCurve::Circle {
            center: Vec2::new(center.0, center.1) * MM,
            radius: radius * MM,
        })
    }

    /// Two lines sharing a corner (1, 2), an arc (3), a circle around the
    /// arc's centre (4) and one of everything a sketch can hold.
    fn full() -> Sketch {
        let arc = SketchCurve::Arc {
            center: Vec2::new(40.0, 10.0) * MM,
            radius: 10.0 * MM,
            start_angle: -1.5,
            sweep: 3.0,
        };
        let mut entities = vec![
            line((0.0, 0.0), (40.0, 0.0)),
            line((40.0, 0.0), (40.0, 20.0)),
            SketchEntity::new(arc),
            circle((40.0, 10.0), 4.0).construction(true),
        ];
        for (index, entity) in entities.iter_mut().enumerate() {
            entity.id = id(index as u32 + 1);
        }
        let mut sketch = Sketch::with_entities(SketchPlane::front(), entities);
        sketch.next_id = 5;
        let corner = sketch.allocate_id();
        sketch.points.push(SketchPoint {
            id: corner,
            at: Vec2::new(5.0, 6.0) * MM,
        });
        let fixed = FixedTarget::Point {
            point: start(1),
            at: DVec2::new(0.1, 0.2),
        };
        for kind in [
            ConstraintKind::Coincident {
                a: end(1),
                b: start(2),
            },
            ConstraintKind::Horizontal {
                a: start(1),
                b: end(1),
            },
            ConstraintKind::Vertical {
                a: PointRef::Origin,
                b: PointRef::Point { id: corner },
            },
            ConstraintKind::Parallel {
                a: curve(1),
                b: CurveRef::AxisX,
            },
            ConstraintKind::Perpendicular {
                a: curve(1),
                b: curve(2),
            },
            ConstraintKind::Collinear {
                a: curve(2),
                b: CurveRef::AxisY,
            },
            ConstraintKind::Tangent {
                a: curve(1),
                b: curve(3),
                at: None,
                side: 1,
            },
            ConstraintKind::Tangent {
                a: curve(2),
                b: curve(3),
                at: Some(end(3)),
                side: 0,
            },
            ConstraintKind::Equal {
                a: curve(1),
                b: curve(2),
            },
            ConstraintKind::Concentric {
                a: curve(3),
                b: curve(4),
            },
            ConstraintKind::Midpoint {
                point: center(4),
                a: start(2),
                b: end(2),
            },
            ConstraintKind::Symmetric {
                a: start(1),
                b: end(1),
                axis: CurveRef::AxisY,
            },
            ConstraintKind::PointOnCurve {
                point: start(3),
                curve: curve(4),
            },
            ConstraintKind::Fixed { target: fixed },
            ConstraintKind::Fixed {
                target: FixedTarget::Curve {
                    id: id(3),
                    curve: arc,
                },
            },
        ] {
            let id = sketch.allocate_id();
            sketch.constraints.push(SketchConstraint {
                id,
                kind,
                auto: id.0.is_multiple_of(2),
            });
        }
        for (kind, value) in [
            (
                DimensionKind::Distance {
                    a: start(1),
                    b: end(2),
                },
                0.05,
            ),
            (
                DimensionKind::DistanceX {
                    a: end(1),
                    b: start(1),
                },
                -0.04,
            ),
            (
                DimensionKind::DistanceY {
                    a: start(2),
                    b: end(2),
                },
                0.02,
            ),
            (
                DimensionKind::PointLine {
                    point: center(4),
                    line: curve(1),
                    side: 1,
                },
                0.01,
            ),
            (
                DimensionKind::LineLine {
                    a: curve(1),
                    b: CurveRef::AxisX,
                    side: -1,
                },
                0.01,
            ),
            (DimensionKind::Length { line: id(1) }, 0.04),
            (DimensionKind::Radius { curve: id(3) }, 0.01),
            (DimensionKind::Diameter { curve: id(4) }, 0.008),
            (
                DimensionKind::Angle {
                    a: curve(1),
                    b: curve(2),
                    flip_a: true,
                    flip_b: false,
                },
                1.5,
            ),
        ] {
            let id = sketch.allocate_id();
            sketch.dimensions.push(SketchDimension {
                id,
                name: format!("d{}", sketch.dimensions.len() + 1),
                kind,
                value,
                expression: None,
                driven: matches!(kind, DimensionKind::Length { .. }),
                label: Vec2::new(0.0, 3.0) * MM,
            });
        }
        for (index, text) in [(6, "wall*2 + 1"), (8, "90 - 4")] {
            sketch.dimensions[index].expression = Some(Expression {
                text: text.into(),
                unit: LengthUnit::Millimetre,
            });
        }
        let edge = EdgeRef {
            start: Vec3::new(0.0, 0.0, 0.01),
            end: Vec3::new(0.0, 0.0, -0.01),
            shape: EdgeShape::Arc {
                mid: Vec3::new(0.01, 0.0, 0.0),
            },
        };
        sketch.projections.push(Projection {
            entity: id(3),
            source: ProjectionSource { object: 12, edge },
        });
        sketch.support = Some(FaceSupport {
            object: 12,
            point: Vec3::new(0.0, 0.01, 0.0),
            normal: Vec3::Y,
        });
        sketch.validate().unwrap();
        sketch
    }

    #[test]
    fn everything_a_sketch_holds_survives_saving() {
        let sketch = full();
        let json = serde_json::to_string(&sketch).unwrap();
        let back: Sketch = serde_json::from_str(&json).unwrap();
        assert_eq!(back, sketch);
        // The names other programs see.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["constraints"][0],
            serde_json::json!({
                "id": 6,
                "type": "coincident",
                "a": { "type": "end", "id": 1 },
                "b": { "type": "start", "id": 2 },
                "auto": true
            })
        );
        assert_eq!(value["dimensions"][5]["kind"]["type"], "length");
        assert_eq!(value["dimensions"][5]["driven"], true);
        assert!(value["dimensions"][5].get("expression").is_none());
        assert_eq!(
            value["dimensions"][6]["expression"],
            serde_json::json!({ "text": "wall*2 + 1", "unit": "mm" })
        );
        assert_eq!(
            value["projections"][0]["source"]["edge"]["shape"]["curve"],
            "arc"
        );
    }

    #[test]
    fn a_sketch_without_relations_saves_only_its_plane_and_curves() {
        let sketch = Sketch::with_entities(
            SketchPlane::ground(),
            vec![line((0.0, 0.0), (1.0, 0.0)), circle((0.0, 0.0), 2.0)],
        );
        let value = serde_json::to_value(&sketch).unwrap();
        let keys: BTreeSet<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, BTreeSet::from(["entities", "plane"]));
        for entity in value["entities"].as_array().unwrap() {
            assert!(entity.get("id").is_none());
        }
    }

    #[test]
    fn references_must_name_geometry_of_the_right_kind() {
        let relation = |kind| {
            let mut sketch = full();
            sketch.constraints.truncate(1);
            sketch.constraints[0].kind = kind;
            sketch.validate()
        };
        let missing = curve(99);
        for bad in [
            ConstraintKind::Coincident {
                a: end(1),
                b: start(99),
            },
            // A circle has no ends and a line has no centre.
            ConstraintKind::Coincident {
                a: end(1),
                b: start(4),
            },
            ConstraintKind::Coincident {
                a: end(1),
                b: center(2),
            },
            // The id of a point, not of a curve.
            ConstraintKind::Coincident {
                a: end(1),
                b: start(5),
            },
            ConstraintKind::Horizontal {
                a: end(1),
                b: end(1),
            },
            ConstraintKind::Parallel {
                a: curve(1),
                b: curve(3),
            },
            ConstraintKind::Parallel {
                a: curve(1),
                b: missing,
            },
            ConstraintKind::Tangent {
                a: curve(1),
                b: curve(2),
                at: None,
                side: 1,
            },
            ConstraintKind::Equal {
                a: curve(1),
                b: curve(3),
            },
            ConstraintKind::Equal {
                a: curve(1),
                b: CurveRef::AxisX,
            },
            ConstraintKind::Concentric {
                a: curve(1),
                b: curve(3),
            },
            ConstraintKind::Midpoint {
                point: start(1),
                a: start(1),
                b: end(1),
            },
            ConstraintKind::Fixed {
                target: FixedTarget::Curve {
                    id: id(3),
                    curve: circle((0.0, 0.0), 1.0).curve,
                },
            },
            // Without a shared end, a line needs to know which side.
            ConstraintKind::Tangent {
                a: curve(1),
                b: curve(3),
                at: None,
                side: 0,
            },
            ConstraintKind::Tangent {
                a: curve(3),
                b: curve(4),
                at: None,
                side: 2,
            },
            ConstraintKind::Fixed {
                target: FixedTarget::Point {
                    point: start(1),
                    at: DVec2::new(f64::NAN, 0.0),
                },
            },
        ] {
            assert!(relation(bad).is_err(), "{bad:?}");
        }
        assert!(
            relation(ConstraintKind::Tangent {
                a: curve(3),
                b: curve(4),
                at: None,
                side: 0,
            })
            .is_ok()
        );
    }

    #[test]
    fn dimensions_need_a_name_and_a_sensible_value() {
        let edited = |edit: &dyn Fn(&mut SketchDimension)| {
            let mut sketch = full();
            edit(&mut sketch.dimensions[0]);
            sketch.validate()
        };
        assert!(edited(&|_| {}).is_ok());
        assert!(edited(&|d| d.value = 0.0).is_err());
        assert!(edited(&|d| d.value = f64::INFINITY).is_err());
        assert!(edited(&|d| d.value = f64::NAN).is_err());
        assert!(edited(&|d| d.label.x = f32::NAN).is_err());
        // Two measured points may well be in one place.
        assert!(
            edited(&|d| {
                d.value = 0.0;
                d.driven = true;
            })
            .is_ok()
        );
        assert!(edited(&|d| d.name.clear()).is_err());
        assert!(edited(&|d| d.name = "wall thickness".into()).is_err());
        assert!(edited(&|d| d.name = "x".repeat(65)).is_err());
        assert!(edited(&|d| d.name = "mm".into()).is_err());
        let formula = |text: &str| {
            let text = text.to_owned();
            Some(Expression {
                text,
                unit: LengthUnit::Millimetre,
            })
        };
        // `wall` is defined nowhere here. The last value still stands.
        assert!(edited(&|d| d.expression = formula("wall * 2")).is_ok());
        assert!(edited(&|d| d.expression = formula(" ")).is_err());
        assert!(edited(&|d| d.expression = formula(&"1+".repeat(129))).is_err());
        // Formulas look names up without regard to case.
        assert!(edited(&|d| d.name = "D2".into()).is_err());
        assert!(edited(&|d| d.kind = DimensionKind::Length { line: id(3) }).is_err());
        assert!(edited(&|d| d.kind = DimensionKind::Radius { curve: id(1) }).is_err());
        assert!(
            edited(&|d| {
                d.kind = DimensionKind::PointLine {
                    point: center(4),
                    line: curve(1),
                    side: 0,
                }
            })
            .is_err()
        );
        let mut turn = full();
        turn.dimensions[8].value = -TAU;
        turn.validate().unwrap();
        turn.dimensions[8].value = 7.0;
        assert!(turn.validate().is_err());
    }

    #[test]
    fn ids_are_unique_and_below_the_next_one() {
        let edited = |edit: &dyn Fn(&mut Sketch)| {
            let mut sketch = full();
            edit(&mut sketch);
            sketch.validate()
        };
        assert!(edited(&|s| s.next_id -= 1).is_err());
        assert!(edited(&|s| s.points[0].id = id(2)).is_err());
        assert!(edited(&|s| s.constraints[1].id = s.constraints[0].id).is_err());
        assert!(edited(&|s| s.constraints[0].id = SketchId::NONE).is_err());
        // Curves drawn by tools that do not know about ids may join in.
        assert!(edited(&|s| s.entities.push(circle((0.0, 0.0), 1.0))).is_ok());
        // Ids run out by refusing the edit, not by repeating one.
        assert!(
            edited(&|s| {
                s.next_id = u32::MAX;
                let id = s.allocate_id();
                s.points.push(SketchPoint { id, at: Vec2::ZERO });
            })
            .is_err()
        );
        let mut fresh = Sketch::default();
        assert_eq!([fresh.allocate_id(), fresh.allocate_id()], [id(1), id(2)]);
    }

    #[test]
    fn projections_and_the_support_are_checked() {
        let edited = |edit: &dyn Fn(&mut Sketch)| {
            let mut sketch = full();
            edit(&mut sketch);
            sketch.validate()
        };
        assert!(edited(&|s| s.projections[0].entity = id(5)).is_err());
        assert!(edited(&|s| s.projections.push(s.projections[0])).is_err());
        assert!(edited(&|s| s.projections[0].source.edge.shape = EdgeShape::Line).is_ok());
        assert!(
            edited(&|s| {
                let edge = &mut s.projections[0].source.edge;
                edge.shape = EdgeShape::Arc { mid: edge.start };
            })
            .is_err()
        );
        assert!(edited(&|s| s.support.as_mut().unwrap().normal = Vec3::ZERO).is_err());
        let mut without_ids =
            Sketch::with_entities(SketchPlane::ground(), vec![line((0.0, 0.0), (1.0, 0.0))]);
        without_ids.projections = full().projections;
        assert!(without_ids.validate().is_err());
    }

    #[test]
    fn dangling_references_are_dropped_and_the_rest_kept() {
        let mut sketch = full();
        assert_eq!(sketch.drop_dangling(), 0);
        assert_eq!(sketch, full());
        // Remove the arc: two tangencies, one concentricity, a point on the
        // circle, a held curve, a radius and the projection go with it.
        sketch.entities.remove(2);
        assert!(sketch.validate().is_err());
        assert_eq!(sketch.drop_dangling(), 7);
        sketch.validate().unwrap();
        assert_eq!(sketch.constraints.len(), full().constraints.len() - 5);
        assert_eq!(sketch.dimensions.len(), full().dimensions.len() - 1);
        assert!(sketch.projections.is_empty());
    }

    #[test]
    fn trimming_away_a_whole_curve_leaves_a_valid_sketch() {
        let mut sketch = Sketch::with_entities(
            SketchPlane::ground(),
            vec![
                line((0.0, 0.0), (10.0, 0.0)),
                line((10.0, 0.0), (10.0, 10.0)),
                circle((50.0, 0.0), 5.0),
            ],
        );
        sketch.adopt();
        let dimension = sketch.allocate_id();
        sketch.dimensions.push(SketchDimension {
            id: dimension,
            name: "hole".into(),
            kind: DimensionKind::Diameter { curve: id(3) },
            value: 0.01,
            expression: None,
            driven: false,
            label: Vec2::ZERO,
        });
        sketch.validate().unwrap();
        // The circle meets nothing, so trimming takes all of it.
        assert!(sketch.trim(2, Vec2::new(0.055, 0.0), SKETCH_TOLERANCE));
        sketch.validate().unwrap();
        assert!(sketch.entity(id(3)).is_none());
        assert!(sketch.dimensions.is_empty());
        assert_eq!(sketch.constraints.len(), 1);
    }

    #[test]
    fn a_held_curve_is_held_as_the_trim_left_it() {
        for (held, cutter, at) in [
            // A circle becomes an arc.
            (
                circle((0.0, 0.0), 5.0),
                line((-9.0, 0.0), (9.0, 0.0)),
                Vec2::new(0.0, 5.0),
            ),
            // A line stays one, but shorter.
            (
                line((0.0, 0.0), (10.0, 0.0)),
                line((4.0, -5.0), (4.0, 5.0)),
                Vec2::new(8.0, 0.0),
            ),
        ] {
            let mut sketch = Sketch::with_entities(SketchPlane::ground(), vec![held, cutter]);
            sketch.adopt();
            for id in [id(1), id(2)] {
                let constraint = sketch.allocate_id();
                let curve = sketch.entity(id).unwrap().curve;
                sketch.constraints.push(SketchConstraint {
                    id: constraint,
                    kind: ConstraintKind::Fixed {
                        target: FixedTarget::Curve { id, curve },
                    },
                    auto: false,
                });
            }
            sketch.validate().unwrap();
            assert!(sketch.trim(0, at * MM, SKETCH_TOLERANCE));
            sketch.validate().unwrap();
            assert_ne!(sketch.entities[0].curve, held.curve);
            for (constraint, entity) in sketch.constraints.iter().zip(&sketch.entities) {
                let target = FixedTarget::Curve {
                    id: entity.id,
                    curve: entity.curve,
                };
                assert_eq!(constraint.kind, ConstraintKind::Fixed { target });
            }
        }
    }

    #[test]
    fn adopting_names_curves_in_order_and_joins_only_shared_points() {
        // A slot: two lines and two arcs, with a hole around one arc centre
        // and a stray line that only comes close to a corner.
        let arc = |x: f32, from: f32| {
            SketchEntity::new(SketchCurve::Arc {
                center: Vec2::new(x, 5.0) * MM,
                radius: 5.0 * MM,
                start_angle: from,
                sweep: std::f32::consts::PI,
            })
        };
        let quarter = std::f32::consts::FRAC_PI_2;
        let before = Sketch::with_entities(
            SketchPlane::ground(),
            vec![
                line((0.0, 0.0), (30.0, 0.0)),
                arc(30.0, -quarter),
                line((30.0, 10.0), (0.0, 10.0)),
                arc(0.0, quarter),
                circle((30.0, 5.0), 2.0),
                line((0.0, 10.05), (0.0, 20.0)),
            ],
        );
        let mut sketch = before.clone();
        assert!(sketch.adopt());
        sketch.validate().unwrap();
        assert!(sketch.same_curves(&before), "adopting moves nothing");
        let ids: Vec<u32> = sketch.entities.iter().map(|e| e.id.0).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6]);
        let joined: Vec<_> = sketch.constraints.iter().map(|c| c.kind).collect();
        let coincident = |a, b| ConstraintKind::Coincident { a, b };
        assert_eq!(
            joined,
            [
                coincident(end(1), start(2)),
                coincident(end(2), start(3)),
                coincident(end(3), start(4)),
                coincident(start(1), end(4)),
                coincident(center(2), center(5)),
            ]
        );
        assert!(sketch.constraints.iter().all(|c| c.auto));
        assert_eq!(sketch.next_id, 12);
        // A second run has nothing left to do.
        let adopted = sketch.clone();
        assert!(!sketch.adopt());
        assert_eq!(sketch, adopted);
    }

    #[test]
    fn a_corner_of_several_curves_ties_each_to_the_first() {
        let mut sketch = Sketch::with_entities(
            SketchPlane::ground(),
            vec![
                line((0.0, 0.0), (10.0, 0.0)),
                line((10.03, 0.0), (10.0, 10.0)),
                line((20.0, 0.0), (9.98, 0.0)),
                line((0.0, 0.0), (-10.0, 0.0)),
            ],
        );
        assert!(sketch.adopt());
        let joined: Vec<_> = sketch.constraints.iter().map(|c| c.kind).collect();
        assert_eq!(
            joined,
            [
                ConstraintKind::Coincident {
                    a: end(1),
                    b: start(2)
                },
                ConstraintKind::Coincident {
                    a: end(1),
                    b: end(3)
                },
                ConstraintKind::Coincident {
                    a: start(1),
                    b: start(4)
                },
            ]
        );
    }

    #[test]
    fn short_curves_keep_their_ends_apart() {
        // 0.02 mm steps, shorter than the 0.04 mm join distance.
        let steps: Vec<_> = (0..4)
            .map(|i| line((i as f32 * 0.02, 0.0), ((i + 1) as f32 * 0.02, 0.0)))
            .collect();
        let mut sketch = Sketch::with_entities(SketchPlane::ground(), steps);
        assert!(sketch.adopt());
        let joined: Vec<_> = sketch.constraints.iter().map(|c| c.kind).collect();
        assert_eq!(
            joined,
            (1..4)
                .map(|i| ConstraintKind::Coincident {
                    a: end(i),
                    b: start(i + 1)
                })
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn adopting_new_curves_leaves_older_corners_as_they_were() {
        let mut sketch = Sketch::with_entities(
            SketchPlane::ground(),
            vec![
                line((0.0, 0.0), (10.0, 0.0)),
                line((10.0, 0.0), (10.0, 10.0)),
            ],
        );
        sketch.adopt();
        // The user pulls the corner apart, then an older tool adds a curve.
        sketch.constraints.clear();
        sketch.entities.insert(0, line((10.0, 0.0), (20.0, 0.0)));
        assert!(sketch.adopt());
        sketch.validate().unwrap();
        assert_eq!(sketch.entities[0].id, id(4));
        let joined: Vec<_> = sketch.constraints.iter().map(|c| c.kind).collect();
        assert_eq!(
            joined,
            [ConstraintKind::Coincident {
                a: end(1),
                b: start(4)
            }]
        );
    }

    #[test]
    fn scaling_carries_values_labels_and_held_places() {
        let sketch = full();
        let scaled = sketch.scaled(2.0);
        scaled.validate().unwrap();
        assert_eq!(scaled.entities[0].id, id(1));
        assert_eq!(scaled.position(end(1)), Some(Vec2::new(80.0, 0.0) * MM));
        assert_eq!(scaled.points[0].at, sketch.points[0].at * 2.0);
        assert_eq!(scaled.dimensions[1].value, -0.08);
        assert_eq!(scaled.dimensions[1].label, sketch.dimensions[1].label * 2.0);
        assert_eq!(scaled.dimensions[6].expression, None);
        assert_eq!(
            scaled.dimensions[8], // Only its label is a length.
            SketchDimension {
                label: sketch.dimensions[8].label * 2.0,
                ..sketch.dimensions[8].clone()
            }
        );
        assert!(scaled.constraints.iter().any(|c| matches!(
            c.kind,
            ConstraintKind::Fixed {
                target: FixedTarget::Point { at, .. }
            } if at == DVec2::new(0.2, 0.4)
        )));
        assert_eq!(scaled.projections, sketch.projections);
        assert_eq!(scaled.support, sketch.support);
    }

    #[test]
    fn replacing_the_geometry_keeps_everything_else() {
        let sketch = full();
        let moved = sketch.with_geometry(SketchPlane::ground(), sketch.scaled(3.0).entities);
        assert_eq!(moved.plane, SketchPlane::ground());
        assert_eq!(
            Sketch {
                plane: sketch.plane,
                entities: sketch.entities.clone(),
                ..moved
            },
            sketch
        );
    }

    #[test]
    fn history_budgets_count_what_a_sketch_holds() {
        let sketch = full();
        let plain = Sketch::with_entities(sketch.plane, sketch.entities.clone());
        let extra = sketch.constraints.len() * std::mem::size_of::<SketchConstraint>()
            + sketch.dimensions.len() * std::mem::size_of::<SketchDimension>();
        assert!(sketch.approximate_bytes() >= plain.approximate_bytes() + extra);
    }
}
