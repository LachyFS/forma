//! The numbers a feature is made of, each with a name that does not depend on
//! the feature's type.
//!
//! The inspector, dragging, typing and formulas all read and write a feature
//! through [`value`] and [`set`], so they agree on what is allowed. Values are
//! what people type: metres for lengths, degrees for angles, and plain
//! numbers for counts.
//!
//! A number put in with [`set`] takes the place of a formula. To store a
//! formula, set the number it comes to and then add it to
//! [`Feature::expressions`].
use super::kinds::{MAX_PATTERN_COPIES, MAX_PATTERN_COUNT, TAPER_DEGREES};
use super::{
    ExtrudeExtent, Feature, FeatureKind, HoleExtent, HoleStyle, HoleTip, MAX_PART_LENGTH,
    PatternAxis, PatternLayout, PlaneDef, PrimitiveShape, is_length,
};
use crate::Quantity;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// One editable value of a feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FeatureField {
    /// The feature's name (text).
    Name,
    /// Box size along an axis.
    Size(usize),
    /// Cylinder, sphere, cone (bottom) or fillet radius.
    Radius,
    /// Cone top radius; zero makes a point.
    TopRadius,
    Height,
    /// Torus ring radius.
    MajorRadius,
    /// Torus tube radius.
    MinorRadius,
    /// Primitive placement origin along an axis.
    Origin(usize),
    /// Primitive placement rotation about an axis.
    Rotation(usize),
    /// Extrude, push/pull or chamfer distance, or the offset of a plane.
    Distance,
    /// Second extrude distance, for two-sided extrusions.
    BackDistance,
    /// Second chamfer distance, for uneven chamfers.
    SecondDistance,
    /// Revolve sweep, or the angle a circular pattern covers.
    Angle,
    /// Shell wall.
    Thickness,
    /// Hole diameter.
    Diameter,
    /// Depth of a hole that does not go through.
    Depth,
    /// Full angle of a drill point.
    TipAngle,
    /// Counterbore or countersink diameter.
    HeadDiameter,
    /// Counterbore depth.
    HeadDepth,
    /// Full countersink angle.
    HeadAngle,
    /// Distance between copies along a direction of a linear pattern.
    Spacing(usize),
    /// Copies along a direction of a pattern, the original included. A
    /// circular pattern only has the first.
    Count(usize),
}

/// Every field a formula can drive, with its name in files.
const KEYS: [(FeatureField, &str); 29] = [
    (FeatureField::Size(0), "size.x"),
    (FeatureField::Size(1), "size.y"),
    (FeatureField::Size(2), "size.z"),
    (FeatureField::Radius, "radius"),
    (FeatureField::TopRadius, "top_radius"),
    (FeatureField::Height, "height"),
    (FeatureField::MajorRadius, "major_radius"),
    (FeatureField::MinorRadius, "minor_radius"),
    (FeatureField::Origin(0), "origin.x"),
    (FeatureField::Origin(1), "origin.y"),
    (FeatureField::Origin(2), "origin.z"),
    (FeatureField::Rotation(0), "rotation.x"),
    (FeatureField::Rotation(1), "rotation.y"),
    (FeatureField::Rotation(2), "rotation.z"),
    (FeatureField::Distance, "distance"),
    (FeatureField::BackDistance, "back_distance"),
    (FeatureField::SecondDistance, "second_distance"),
    (FeatureField::Angle, "angle"),
    (FeatureField::Thickness, "thickness"),
    (FeatureField::Diameter, "diameter"),
    (FeatureField::Depth, "depth"),
    (FeatureField::TipAngle, "tip_angle"),
    (FeatureField::HeadDiameter, "head_diameter"),
    (FeatureField::HeadDepth, "head_depth"),
    (FeatureField::HeadAngle, "head_angle"),
    (FeatureField::Spacing(0), "spacing.0"),
    (FeatureField::Spacing(1), "spacing.1"),
    (FeatureField::Count(0), "count.0"),
    (FeatureField::Count(1), "count.1"),
];

impl FeatureField {
    /// What the field holds; `None` for the name.
    pub fn quantity(self) -> Option<Quantity> {
        match self {
            Self::Name => None,
            Self::Rotation(_) | Self::Angle | Self::TipAngle | Self::HeadAngle => {
                Some(Quantity::Angle)
            }
            Self::Count(_) => Some(Quantity::Number),
            Self::Size(_)
            | Self::Radius
            | Self::TopRadius
            | Self::Height
            | Self::MajorRadius
            | Self::MinorRadius
            | Self::Origin(_)
            | Self::Distance
            | Self::BackDistance
            | Self::SecondDistance
            | Self::Thickness
            | Self::Diameter
            | Self::Depth
            | Self::HeadDiameter
            | Self::HeadDepth
            | Self::Spacing(_) => Some(Quantity::Length),
        }
    }

    /// What to call the field in a message about it.
    pub fn label(self) -> &'static str {
        const SIZE: [&str; 3] = ["Size X", "Size Y", "Size Z"];
        const POSITION: [&str; 3] = ["Position X", "Position Y", "Position Z"];
        const ROTATION: [&str; 3] = ["Rotation X", "Rotation Y", "Rotation Z"];
        match self {
            Self::Name => "Name",
            Self::Size(axis) => SIZE.get(axis).copied().unwrap_or("Size"),
            Self::Radius => "Radius",
            Self::TopRadius => "Top radius",
            Self::Height => "Height",
            Self::MajorRadius => "Ring radius",
            Self::MinorRadius => "Tube radius",
            Self::Origin(axis) => POSITION.get(axis).copied().unwrap_or("Position"),
            Self::Rotation(axis) => ROTATION.get(axis).copied().unwrap_or("Rotation"),
            Self::Distance => "Distance",
            Self::BackDistance => "Back distance",
            Self::SecondDistance => "Second distance",
            Self::Angle => "Angle",
            Self::Thickness => "Thickness",
            Self::Diameter => "Diameter",
            Self::Depth => "Depth",
            Self::TipAngle => "Drill point angle",
            Self::HeadDiameter => "Head diameter",
            Self::HeadDepth => "Head depth",
            Self::HeadAngle => "Head angle",
            Self::Spacing(0) => "Spacing",
            Self::Spacing(_) => "Second spacing",
            Self::Count(0) => "Count",
            Self::Count(_) => "Second count",
        }
    }
}

/// A [`FeatureField`] that holds a number, as files name it: `size.x`,
/// `radius`, `spacing.0`. The names never change, because formulas are stored
/// under them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FieldKey(FeatureField);

impl FieldKey {
    /// `None` for the name and for axes that do not exist.
    pub fn new(field: FeatureField) -> Option<Self> {
        KEYS.iter()
            .any(|(known, _)| *known == field)
            .then_some(Self(field))
    }

    /// All of them.
    pub fn all() -> impl Iterator<Item = Self> {
        KEYS.iter().map(|&(field, _)| Self(field))
    }

    pub fn field(self) -> FeatureField {
        self.0
    }

    pub fn as_str(self) -> &'static str {
        KEYS.iter()
            .find(|(field, _)| *field == self.0)
            .map_or("", |(_, key)| key)
    }
}

impl fmt::Display for FieldKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FieldKey {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        KEYS.iter()
            .find(|(_, key)| *key == text)
            .map(|&(field, _)| Self(field))
            .ok_or_else(|| format!("{text:?} is not the name of a feature value"))
    }
}

impl Serialize for FieldKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for FieldKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The current value of `field`, if the feature has one.
pub fn value(feature: &Feature, field: FeatureField) -> Option<f32> {
    use FeatureField as F;
    match (&feature.kind, field) {
        (FeatureKind::Primitive(primitive), field) => match (primitive.shape, field) {
            (_, F::Origin(axis)) if axis < 3 => Some(primitive.placement.origin[axis]),
            (_, F::Rotation(axis)) if axis < 3 => {
                Some(primitive.placement.rotation[axis].to_degrees())
            }
            (PrimitiveShape::Box { size }, F::Size(axis)) if axis < 3 => Some(size[axis]),
            (PrimitiveShape::Cylinder { radius, .. }, F::Radius) => Some(radius),
            (PrimitiveShape::Cylinder { height, .. }, F::Height) => Some(height),
            (PrimitiveShape::Sphere { radius }, F::Radius) => Some(radius),
            (PrimitiveShape::Cone { bottom_radius, .. }, F::Radius) => Some(bottom_radius),
            (PrimitiveShape::Cone { top_radius, .. }, F::TopRadius) => Some(top_radius),
            (PrimitiveShape::Cone { height, .. }, F::Height) => Some(height),
            (PrimitiveShape::Torus { major_radius, .. }, F::MajorRadius) => Some(major_radius),
            (PrimitiveShape::Torus { minor_radius, .. }, F::MinorRadius) => Some(minor_radius),
            _ => None,
        },
        (FeatureKind::Extrude(extrude), F::Distance) => match extrude.extent {
            ExtrudeExtent::OneSide | ExtrudeExtent::Symmetric | ExtrudeExtent::TwoSides { .. } => {
                Some(extrude.distance)
            }
            // The distance only gives the direction there.
            ExtrudeExtent::ThroughAll | ExtrudeExtent::ToPlane { .. } => None,
        },
        (FeatureKind::Extrude(extrude), F::BackDistance) => match extrude.extent {
            ExtrudeExtent::TwoSides { back_distance } => Some(back_distance),
            _ => None,
        },
        (FeatureKind::Revolve(revolve), F::Angle) => Some(revolve.angle.to_degrees()),
        (FeatureKind::PushPull(push), F::Distance) => Some(push.distance),
        (FeatureKind::Chamfer(chamfer), F::Distance) => Some(chamfer.distance),
        (FeatureKind::Chamfer(chamfer), F::SecondDistance) => chamfer.second_distance,
        (FeatureKind::Fillet(fillet), F::Radius) => Some(fillet.radius),
        (FeatureKind::Shell(shell), F::Thickness) => Some(shell.thickness),
        (FeatureKind::Hole(hole), field) => match (hole.style, hole.extent, field) {
            (_, _, F::Diameter) => Some(hole.diameter),
            (_, _, F::HeadDiameter) => hole.head_diameter(),
            (HoleStyle::Counterbore { depth, .. }, _, F::HeadDepth) => Some(depth),
            (HoleStyle::Countersink { angle, .. }, _, F::HeadAngle) => Some(angle.to_degrees()),
            (_, HoleExtent::Depth { depth, .. }, F::Depth) => Some(depth),
            (
                _,
                HoleExtent::Depth {
                    tip: HoleTip::Drill { angle },
                    ..
                },
                F::TipAngle,
            ) => Some(angle.to_degrees()),
            _ => None,
        },
        (FeatureKind::Pattern(pattern), field) => match (pattern.layout, field) {
            (PatternLayout::Linear { first, .. }, F::Spacing(0)) => Some(first.spacing),
            (PatternLayout::Linear { first, .. }, F::Count(0)) => Some(first.count as f32),
            (PatternLayout::Linear { second, .. }, F::Spacing(1)) => {
                second.map(|second| second.spacing)
            }
            (PatternLayout::Linear { second, .. }, F::Count(1)) => {
                second.map(|second| second.count as f32)
            }
            (PatternLayout::Circular { count, .. }, F::Count(0)) => Some(count as f32),
            (PatternLayout::Circular { angle, .. }, F::Angle) => Some(angle.to_degrees()),
            _ => None,
        },
        (FeatureKind::Plane(plane), F::Distance) => match plane.def {
            PlaneDef::Offset { distance, .. } => Some(distance),
            PlaneDef::Midplane { .. } => None,
        },
        _ => None,
    }
}

fn length(label: &str, value: f32) -> Result<f32, String> {
    if is_length(value) {
        Ok(value)
    } else {
        Err(format!("{label} must be between 0.001 mm and 1000 km"))
    }
}

fn nonzero(label: &str, value: f32) -> Result<f32, String> {
    if is_length(value.abs()) {
        Ok(value)
    } else {
        Err(format!(
            "{label} must be nonzero and below 1000 km · Negative values reverse it"
        ))
    }
}

/// An angle that sweeps something, in radians.
fn sweep(label: &str, degrees: f32) -> Result<f32, String> {
    if degrees.abs() < 0.01 || degrees.abs() > 360.0 {
        return Err(format!("{label} must be nonzero and at most 360°"));
    }
    Ok(degrees
        .to_radians()
        .clamp(-std::f32::consts::TAU, std::f32::consts::TAU))
}

/// The full angle of a cone a tool can cut, in radians.
fn taper(label: &str, degrees: f32) -> Result<f32, String> {
    if TAPER_DEGREES.contains(&degrees) {
        Ok(degrees.to_radians())
    } else {
        Err(format!("{label} must be between 10° and 170°"))
    }
}

const NO_SUCH_VALUE: &str = "This feature has no such value";

/// Set `field`, checking the value first, and drop the formula it may have
/// had: left there, it would put its own result back the next time formulas
/// are worked out. On error the feature is unchanged and the message says what
/// is allowed.
pub fn set(feature: &mut Feature, field: FeatureField, value: f32) -> Result<(), String> {
    set_number(&mut feature.kind, field, value)?;
    if let Some(key) = FieldKey::new(field) {
        feature.expressions.remove(&key);
    }
    Ok(())
}

fn set_number(kind: &mut FeatureKind, field: FeatureField, value: f32) -> Result<(), String> {
    use FeatureField as F;
    if !value.is_finite() {
        return Err("Enter a finite value".into());
    }
    match (kind, field) {
        (FeatureKind::Primitive(primitive), field) => {
            let placement = &mut primitive.placement;
            match (&mut primitive.shape, field) {
                (_, F::Origin(axis)) if axis < 3 => {
                    if value.abs() > MAX_PART_LENGTH {
                        return Err("Position must be within ±1000 km".into());
                    }
                    placement.origin[axis] = value;
                }
                (_, F::Rotation(axis)) if axis < 3 => {
                    // Keep typed angles readable (−90 stays −90) but bounded.
                    let radians = value.to_radians();
                    placement.rotation[axis] = if radians.abs() > std::f32::consts::TAU {
                        radians.rem_euclid(std::f32::consts::TAU)
                    } else {
                        radians
                    };
                }
                (PrimitiveShape::Box { size }, F::Size(axis)) if axis < 3 => {
                    size[axis] = length("Box size", value)?;
                }
                (PrimitiveShape::Cylinder { radius, .. }, F::Radius)
                | (PrimitiveShape::Sphere { radius }, F::Radius)
                | (
                    PrimitiveShape::Cone {
                        bottom_radius: radius,
                        ..
                    },
                    F::Radius,
                ) => *radius = length("Radius", value)?,
                (PrimitiveShape::Cylinder { height, .. }, F::Height)
                | (PrimitiveShape::Cone { height, .. }, F::Height) => {
                    *height = length("Height", value)?
                }
                (PrimitiveShape::Cone { top_radius, .. }, F::TopRadius) => {
                    if !(0.0..=MAX_PART_LENGTH).contains(&value) {
                        return Err("Top radius must be zero or positive".into());
                    }
                    *top_radius = value;
                }
                (
                    PrimitiveShape::Torus {
                        major_radius,
                        minor_radius,
                    },
                    F::MajorRadius,
                ) => {
                    let value = length("Ring radius", value)?;
                    if value <= *minor_radius {
                        return Err("The ring must be wider than the tube".into());
                    }
                    *major_radius = value;
                }
                (
                    PrimitiveShape::Torus {
                        major_radius,
                        minor_radius,
                    },
                    F::MinorRadius,
                ) => {
                    let value = length("Tube radius", value)?;
                    if value >= *major_radius {
                        return Err("The tube must be thinner than the ring".into());
                    }
                    *minor_radius = value;
                }
                _ => return Err(NO_SUCH_VALUE.into()),
            }
        }
        (FeatureKind::Extrude(extrude), F::Distance) => match extrude.extent {
            ExtrudeExtent::OneSide | ExtrudeExtent::Symmetric | ExtrudeExtent::TwoSides { .. } => {
                extrude.distance = nonzero("Distance", value)?;
            }
            ExtrudeExtent::ThroughAll | ExtrudeExtent::ToPlane { .. } => {
                return Err("What this extrude reaches sets its length".into());
            }
        },
        (FeatureKind::Extrude(extrude), F::BackDistance) => match &mut extrude.extent {
            ExtrudeExtent::TwoSides { back_distance } => {
                if value.abs() > MAX_PART_LENGTH {
                    return Err("The second distance must be below 1000 km".into());
                }
                *back_distance = value;
            }
            _ => return Err("Only two-sided extrusions have a second distance".into()),
        },
        (FeatureKind::Revolve(revolve), F::Angle) => {
            revolve.angle = sweep("The sweep", value)?;
        }
        (FeatureKind::PushPull(push), F::Distance) => {
            push.distance = nonzero("Distance", value)?;
        }
        (FeatureKind::Chamfer(chamfer), F::Distance) => {
            chamfer.distance = length("Chamfer distance", value)?;
        }
        (FeatureKind::Chamfer(chamfer), F::SecondDistance) => match &mut chamfer.second_distance {
            Some(second) => *second = length("Second chamfer distance", value)?,
            None => return Err("Only uneven chamfers have a second distance".into()),
        },
        (FeatureKind::Fillet(fillet), F::Radius) => {
            fillet.radius = length("Fillet radius", value)?;
        }
        (FeatureKind::Shell(shell), F::Thickness) => {
            shell.thickness = length("Thickness", value)?;
        }
        (FeatureKind::Hole(hole), field) => {
            let head = hole.head_diameter();
            match (&mut hole.style, &mut hole.extent, field) {
                (_, _, F::Diameter) => {
                    let value = length("Diameter", value)?;
                    if head.is_some_and(|head| value >= head) {
                        return Err("The hole must be narrower than its head".into());
                    }
                    hole.diameter = value;
                }
                (
                    HoleStyle::Counterbore { diameter, .. }
                    | HoleStyle::Countersink { diameter, .. },
                    _,
                    F::HeadDiameter,
                ) => {
                    let value = length("Head diameter", value)?;
                    if value <= hole.diameter {
                        return Err("The head must be wider than the hole".into());
                    }
                    *diameter = value;
                }
                (HoleStyle::Counterbore { depth, .. }, _, F::HeadDepth) => {
                    *depth = length("Head depth", value)?;
                }
                (HoleStyle::Countersink { angle, .. }, _, F::HeadAngle) => {
                    *angle = taper("The head angle", value)?;
                }
                (_, HoleExtent::Depth { depth, .. }, F::Depth) => {
                    *depth = length("Depth", value)?;
                }
                (
                    _,
                    HoleExtent::Depth {
                        tip: HoleTip::Drill { angle },
                        ..
                    },
                    F::TipAngle,
                ) => *angle = taper("The drill point angle", value)?,
                _ => return Err(NO_SUCH_VALUE.into()),
            }
        }
        (FeatureKind::Pattern(pattern), field) => match (&mut pattern.layout, field) {
            (PatternLayout::Linear { first, .. }, F::Spacing(0)) => {
                first.spacing = nonzero("Spacing", value)?;
            }
            (
                PatternLayout::Linear {
                    second: Some(second),
                    ..
                },
                F::Spacing(1),
            ) => second.spacing = nonzero("Spacing", value)?,
            (PatternLayout::Circular { angle, .. }, F::Angle) => {
                *angle = sweep("The angle", value)?;
            }
            (layout, F::Count(direction)) => {
                let count = copies_along(layout, direction).ok_or(NO_SUCH_VALUE)?;
                let before = std::mem::replace(count, whole_count(value)?);
                let total = layout.copies();
                if !(2..=MAX_PATTERN_COPIES).contains(&total) {
                    if let Some(count) = copies_along(layout, direction) {
                        *count = before;
                    }
                    return Err(format!(
                        "A pattern makes between 2 and {MAX_PATTERN_COPIES} copies"
                    ));
                }
            }
            _ => return Err(NO_SUCH_VALUE.into()),
        },
        (FeatureKind::Plane(plane), F::Distance) => match &mut plane.def {
            PlaneDef::Offset { distance, .. } => {
                if value.abs() > MAX_PART_LENGTH {
                    return Err("The offset must be below 1000 km".into());
                }
                *distance = value;
            }
            PlaneDef::Midplane { .. } => return Err(NO_SUCH_VALUE.into()),
        },
        _ => return Err(NO_SUCH_VALUE.into()),
    }
    Ok(())
}

/// The count along a direction of a pattern, if it has that direction.
fn copies_along(layout: &mut PatternLayout, direction: usize) -> Option<&mut u32> {
    match (layout, direction) {
        (PatternLayout::Linear { first, .. }, 0) => Some(&mut first.count),
        (
            PatternLayout::Linear {
                second: Some(PatternAxis { count, .. }),
                ..
            },
            1,
        )
        | (PatternLayout::Circular { count, .. }, 0) => Some(count),
        _ => None,
    }
}

fn whole_count(value: f32) -> Result<u32, String> {
    let whole = value.round();
    // Formulas divide and multiply, so a whole number may arrive a hair off.
    if (value - whole).abs() > 1.0e-3 || !(1.0..=MAX_PATTERN_COUNT as f32).contains(&whole) {
        return Err(format!(
            "Counts must be whole numbers between 1 and {MAX_PATTERN_COUNT}"
        ));
    }
    Ok(whole as u32)
}
