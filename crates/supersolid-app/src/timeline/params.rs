//! How the values of a feature are typed and laid out. What the values are and
//! what they may be is [`supersolid_core::fields`]; this adds the Tab order,
//! scrubbing, hints and the extents an extrude offers.
//!
//! Values are in display units: metres for lengths and degrees for angles.
use supersolid_core::{ExtrudeExtent, Feature, MIN_PART_LENGTH, Quantity};
pub use supersolid_core::{
    FeatureField,
    fields::{set, value},
};

/// Tab order inside the inspector's feature section.
pub const ORDER: [FeatureField; 30] = [
    FeatureField::Name,
    FeatureField::Size(0),
    FeatureField::Size(1),
    FeatureField::Size(2),
    FeatureField::Radius,
    FeatureField::TopRadius,
    FeatureField::Height,
    FeatureField::MajorRadius,
    FeatureField::MinorRadius,
    FeatureField::Thickness,
    FeatureField::Diameter,
    FeatureField::Depth,
    FeatureField::TipAngle,
    FeatureField::HeadDiameter,
    FeatureField::HeadDepth,
    FeatureField::HeadAngle,
    FeatureField::Distance,
    FeatureField::BackDistance,
    FeatureField::SecondDistance,
    FeatureField::Count(0),
    FeatureField::Spacing(0),
    FeatureField::Count(1),
    FeatureField::Spacing(1),
    FeatureField::Angle,
    FeatureField::Origin(0),
    FeatureField::Origin(1),
    FeatureField::Origin(2),
    FeatureField::Rotation(0),
    FeatureField::Rotation(1),
    FeatureField::Rotation(2),
];

/// Display units per pointer pixel when scrubbing, and typed decimals.
pub fn scrub_step(field: FeatureField) -> (f32, usize) {
    match field.quantity() {
        None => (0., 0),
        Some(Quantity::Length) => (0.005, 3),
        Some(Quantity::Angle) => (0.5, 1),
        Some(Quantity::Number) => (0.05, 0),
    }
}

/// Status-line help while the field is being typed into.
pub fn entry_hint(field: FeatureField) -> &'static str {
    match field.quantity() {
        None => "Feature name · Enter apply · Esc cancel",
        Some(Quantity::Length) => "Length · m / cm / mm / in / ft · Enter apply · Esc cancel",
        Some(Quantity::Angle) => {
            "Angle · Degrees by default, or use deg / rad · Enter apply · Esc cancel"
        }
        Some(Quantity::Number) => "Whole number · Enter apply · Esc cancel",
    }
}

/// Parse typed text into a display value.
pub fn parse(field: FeatureField, text: &str) -> Option<f32> {
    match field.quantity()? {
        Quantity::Length => crate::transform::distance_value(text),
        Quantity::Angle => crate::transform::angle_value(text).map(f32::to_degrees),
        Quantity::Number => crate::transform::numeric_value(text),
    }
}

/// Example input for an error message.
pub fn example(field: FeatureField) -> &'static str {
    match field.quantity() {
        None => "Use a name between 1 and 128 bytes",
        Some(Quantity::Length) => "Enter a distance expression, e.g. 25mm, 1/8in or 1m+2cm",
        Some(Quantity::Angle) => "Enter an angle expression, e.g. 90, 45deg or 1.57rad",
        Some(Quantity::Number) => "Enter a whole number, e.g. 4 or 2*3",
    }
}

/// Whether `feature` has an editable value for `field`.
pub fn applies(feature: &Feature, field: FeatureField) -> bool {
    field == FeatureField::Name || value(feature, field).is_some()
}

/// How far an extrude goes, as the inspector names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtentMode {
    OneSide,
    Symmetric,
    TwoSides,
    ThroughAll,
    ToPlane,
}

impl ExtentMode {
    /// The choices for `extent`. The last two are shown on features that have
    /// them but not offered until the kernel can build them.
    pub fn choices(extent: ExtrudeExtent) -> Vec<Self> {
        let mut choices = vec![Self::OneSide, Self::Symmetric, Self::TwoSides];
        let current = Self::of(extent);
        if !choices.contains(&current) {
            choices.push(current);
        }
        choices
    }

    pub fn of(extent: ExtrudeExtent) -> Self {
        match extent {
            ExtrudeExtent::OneSide => Self::OneSide,
            ExtrudeExtent::Symmetric => Self::Symmetric,
            ExtrudeExtent::TwoSides { .. } => Self::TwoSides,
            ExtrudeExtent::ThroughAll => Self::ThroughAll,
            ExtrudeExtent::ToPlane { .. } => Self::ToPlane,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OneSide => "One side",
            Self::Symmetric => "Symmetric",
            Self::TwoSides => "Two sides",
            Self::ThroughAll => "Through all",
            Self::ToPlane => "To face",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::OneSide => "From the sketch plane by the distance",
            Self::Symmetric => "The distance in total, centred on the sketch plane",
            Self::TwoSides => "Separate distances forward and backward",
            Self::ThroughAll => "Past everything in the way",
            Self::ToPlane => "Up to a face or plane",
        }
    }

    /// The extent for this mode, keeping the current distance sensible: a
    /// new second side starts at half the first. Going up to a face needs one
    /// to have been picked, so without one nothing changes.
    pub fn apply(self, current: ExtrudeExtent, distance: f32) -> ExtrudeExtent {
        match (self, current) {
            (Self::OneSide, _) => ExtrudeExtent::OneSide,
            (Self::Symmetric, _) => ExtrudeExtent::Symmetric,
            (Self::TwoSides, ExtrudeExtent::TwoSides { back_distance }) => {
                ExtrudeExtent::TwoSides { back_distance }
            }
            (Self::TwoSides, _) => ExtrudeExtent::TwoSides {
                back_distance: (distance.abs() * 0.5).max(MIN_PART_LENGTH),
            },
            (Self::ThroughAll, _) => ExtrudeExtent::ThroughAll,
            (Self::ToPlane, current) => current,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::{
        ChamferFeature, EdgeRef, ExtrudeFeature, FeatureKind, FeatureOperation, FieldKey,
        Placement, PlaneRef, PrimitiveFeature, PrimitiveShape, RevolveFeature, Sketch, SketchPlane,
        Vec2, Vec3,
    };

    fn primitive(shape: PrimitiveShape) -> Feature {
        Feature::new(
            1,
            "Shape",
            FeatureKind::Primitive(PrimitiveFeature {
                shape,
                placement: Placement::default(),
                operation: FeatureOperation::Join,
            }),
        )
    }

    #[test]
    fn primitive_dimensions_round_trip_and_validate() {
        let mut boxed = primitive(PrimitiveShape::Box {
            size: Vec3::new(1.0, 2.0, 3.0),
        });
        assert_eq!(value(&boxed, FeatureField::Size(1)), Some(2.0));
        assert_eq!(value(&boxed, FeatureField::Radius), None);
        set(&mut boxed, FeatureField::Size(2), 0.5).unwrap();
        assert_eq!(value(&boxed, FeatureField::Size(2)), Some(0.5));
        assert!(set(&mut boxed, FeatureField::Size(0), 0.0).is_err());
        assert!(set(&mut boxed, FeatureField::Size(0), -1.0).is_err());
        assert_eq!(value(&boxed, FeatureField::Size(0)), Some(1.0), "unchanged");
        set(&mut boxed, FeatureField::Rotation(1), -90.0).unwrap();
        assert!((value(&boxed, FeatureField::Rotation(1)).unwrap() + 90.0).abs() < 1.0e-4);
        set(&mut boxed, FeatureField::Origin(0), 0.25).unwrap();
        assert_eq!(value(&boxed, FeatureField::Origin(0)), Some(0.25));

        let mut torus = primitive(PrimitiveShape::Torus {
            major_radius: 1.0,
            minor_radius: 0.25,
        });
        assert!(set(&mut torus, FeatureField::MinorRadius, 1.5).is_err());
        assert!(set(&mut torus, FeatureField::MajorRadius, 0.2).is_err());
        set(&mut torus, FeatureField::MinorRadius, 0.5).unwrap();
        let mut cone = primitive(PrimitiveShape::Cone {
            bottom_radius: 1.0,
            top_radius: 0.5,
            height: 2.0,
        });
        set(&mut cone, FeatureField::TopRadius, 0.0).unwrap();
        assert!(set(&mut cone, FeatureField::TopRadius, -0.1).is_err());
        assert!(applies(&cone, FeatureField::Height) && !applies(&cone, FeatureField::Size(0)));
    }

    #[test]
    fn sketch_feature_values_respect_their_extent() {
        let mut extrude = Feature::new(
            2,
            "Extrude",
            FeatureKind::Extrude(ExtrudeFeature {
                sketch: Sketch::new(SketchPlane::ground()),
                profiles: Vec::new(),
                distance: 0.4,
                extent: ExtrudeExtent::OneSide,
                flip: false,
                operation: FeatureOperation::Join,
                on: None,
            }),
        );
        assert!(!applies(&extrude, FeatureField::BackDistance));
        assert!(set(&mut extrude, FeatureField::BackDistance, 0.1).is_err());
        set(&mut extrude, FeatureField::Distance, -0.2).unwrap();
        assert!(set(&mut extrude, FeatureField::Distance, 0.0).is_err());
        if let FeatureKind::Extrude(feature) = &mut extrude.kind {
            feature.extent = ExtentMode::TwoSides.apply(feature.extent, feature.distance);
            assert_eq!(
                feature.extent,
                ExtrudeExtent::TwoSides { back_distance: 0.1 }
            );
        }
        set(&mut extrude, FeatureField::BackDistance, 0.3).unwrap();
        assert_eq!(value(&extrude, FeatureField::BackDistance), Some(0.3));

        let mut revolve = Feature::new(
            3,
            "Revolve",
            FeatureKind::Revolve(RevolveFeature {
                sketch: Sketch::new(SketchPlane::front()),
                profiles: Vec::new(),
                axis_origin: Vec2::ZERO,
                axis_direction: Vec2::Y,
                angle: std::f32::consts::PI,
                operation: FeatureOperation::Join,
                on: None,
                axis_entity: None,
            }),
        );
        assert!((value(&revolve, FeatureField::Angle).unwrap() - 180.0).abs() < 1.0e-3);
        set(&mut revolve, FeatureField::Angle, 360.0).unwrap();
        assert!(set(&mut revolve, FeatureField::Angle, 400.0).is_err());
        assert!(set(&mut revolve, FeatureField::Angle, 0.0).is_err());

        let mut chamfer = Feature::new(
            4,
            "Chamfer",
            FeatureKind::Chamfer(ChamferFeature {
                edges: vec![EdgeRef::line(Vec3::ZERO, Vec3::X)],
                distance: 0.1,
                second_distance: None,
                tangent_chain: false,
            }),
        );
        assert!(set(&mut chamfer, FeatureField::Distance, -0.1).is_err());
        set(&mut chamfer, FeatureField::Distance, 0.05).unwrap();
        assert_eq!(value(&chamfer, FeatureField::Distance), Some(0.05));
    }

    #[test]
    fn every_editable_field_scrubs_and_parses() {
        for field in ORDER {
            if field == FeatureField::Name {
                assert_eq!(scrub_step(field).0, 0.0);
                continue;
            }
            assert!(scrub_step(field).0 > 0.0, "{field:?}");
            assert!(parse(field, "1").is_some(), "{field:?}");
        }
        assert_eq!(parse(FeatureField::Distance, "25mm"), Some(0.025));
        assert!((parse(FeatureField::Angle, "1.5707964rad").unwrap() - 90.0).abs() < 1.0e-3);
        assert_eq!(parse(FeatureField::Count(0), "2*3"), Some(6.0));
        assert_eq!(parse(FeatureField::Count(0), "2mm"), None);
        // Tab reaches every value there is, once.
        for key in FieldKey::all() {
            assert_eq!(
                ORDER.iter().filter(|&&field| field == key.field()).count(),
                1,
                "{key}"
            );
        }
        assert_eq!(ORDER.len(), FieldKey::all().count() + 1);
    }

    #[test]
    fn extents_the_kernel_cannot_build_show_but_are_not_offered() {
        let through = ExtrudeExtent::ThroughAll;
        let face = ExtrudeExtent::ToPlane {
            target: PlaneRef::Plane { feature: 2 },
        };
        let plain = ExtentMode::choices(ExtrudeExtent::OneSide);
        assert_eq!(plain.len(), 3);
        assert!(!plain.contains(&ExtentMode::ThroughAll));
        for extent in [through, face] {
            let mode = ExtentMode::of(extent);
            assert_eq!(ExtentMode::choices(extent).last(), Some(&mode));
            assert_eq!(mode.apply(extent, 0.1), extent);
            assert_eq!(
                ExtentMode::OneSide.apply(extent, 0.1),
                ExtrudeExtent::OneSide
            );
        }
        // There is no face to go to.
        assert_eq!(
            ExtentMode::ToPlane.apply(ExtrudeExtent::Symmetric, 0.1),
            ExtrudeExtent::Symmetric
        );
    }
}
