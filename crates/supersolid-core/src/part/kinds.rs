//! Features that work on the body already there (rounding, hollowing, holes,
//! copies) and the planes features can be built on.
//!
//! What they act on is found again at every regeneration, by a geometric
//! reference or by the id of an earlier feature. An id nobody has any more is
//! a [`FeatureIssue`](crate::FeatureIssue) on the feature that used it, never
//! a reason to refuse the file: deleting a feature has to stay possible.
use super::{
    EdgeRef, FaceRef, MAX_FEATURE_REFERENCES, MAX_PART_LENGTH, are_sketch_points, is_direction,
    is_length, is_position, is_sweep,
};
use crate::{Sketch, SketchId};
use anyhow::{Result, ensure};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ops::Not;

/// Most copies along one direction of a pattern, the original included.
pub const MAX_PATTERN_COUNT: u32 = 1000;
/// Most copies in one pattern, the original included.
pub const MAX_PATTERN_COPIES: u32 = 2000;
/// Most features one pattern or mirror may repeat.
pub const MAX_REPEATED_FEATURES: usize = 256;
/// Narrowest and widest full angle of a countersink or drill point, in
/// degrees.
pub const TAPER_DEGREES: std::ops::RangeInclusive<f32> = 10.0..=170.0;

/// The id a reference gets when the feature it named was left behind, for
/// example when a part is used as a tool in another one. No feature can have
/// it, so the reference stays broken instead of finding an unrelated feature.
pub const MISSING_FEATURE: u64 = u64::MAX;

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// Round edges with a constant radius.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilletFeature {
    pub edges: Vec<EdgeRef>,
    pub radius: f32,
    /// Also round the edges that carry on smoothly from the picked ones.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub tangent_chain: bool,
}

/// Hollow the body, leaving walls.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShellFeature {
    /// Faces to take away. None leaves a closed cavity.
    pub open: Vec<FaceRef>,
    pub thickness: f32,
    /// Put the walls outside, so the body becomes the cavity.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub outward: bool,
}

/// One or more holes of one size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HoleFeature {
    /// The plane under a sketch's centres, as for
    /// [`ExtrudeFeature::on`](crate::ExtrudeFeature::on). Not used when the
    /// holes are placed on a face.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<PlaneRef>,
    pub positions: HolePositions,
    pub diameter: f32,
    #[serde(default)]
    pub style: HoleStyle,
    #[serde(default)]
    pub extent: HoleExtent,
    /// Drill the other way.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub flip: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum HolePositions {
    /// Centres on one flat face, drilled against its normal.
    Face { face: FaceRef, centers: Vec<Vec3> },
    /// Centres in the plane of a sketch. No `points` means every circle's
    /// centre and every one of [`Sketch::points`], so a dimension that moves
    /// a point moves its hole.
    Sketch { sketch: Sketch, points: Vec<Vec2> },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "style", rename_all = "snake_case")]
pub enum HoleStyle {
    #[default]
    Simple,
    /// A flat seat, for a cap screw.
    Counterbore { diameter: f32, depth: f32 },
    /// A cone, for a countersunk screw. `angle` is the full angle in radians.
    Countersink { diameter: f32, angle: f32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "extent", rename_all = "snake_case")]
pub enum HoleExtent {
    #[default]
    Through,
    /// `depth` is measured to where the full diameter ends.
    Depth {
        depth: f32,
        #[serde(default)]
        tip: HoleTip,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tip", rename_all = "snake_case")]
pub enum HoleTip {
    #[default]
    Flat,
    /// The cone a drill leaves. `angle` is its full angle in radians.
    Drill { angle: f32 },
}

/// What a pattern or mirror repeats.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum RepeatTarget {
    /// Everything built so far.
    #[default]
    Body,
    /// Earlier features of the same history.
    Features { ids: Vec<u64> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PatternFeature {
    #[serde(default)]
    pub target: RepeatTarget,
    pub layout: PatternLayout,
    /// Copies to leave out. The original is 0 and always stays; with two
    /// directions the first counts fastest. Numbers past the last copy do
    /// nothing, so lowering a count and raising it again keeps the choice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "layout", rename_all = "snake_case")]
pub enum PatternLayout {
    Linear {
        first: PatternAxis,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        second: Option<PatternAxis>,
    },
    Circular {
        origin: Vec3,
        axis: Vec3,
        count: u32,
        /// The angle all copies share, in radians. A full turn is divided by
        /// `count`; anything less by `count - 1`, so the last copy lands on it.
        angle: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PatternAxis {
    pub direction: Vec3,
    /// From one copy to the next; the opposite way when negative.
    pub spacing: f32,
    /// Copies along this direction, the original included.
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MirrorFeature {
    #[serde(default)]
    pub target: RepeatTarget,
    /// A point on the mirror plane.
    pub point: Vec3,
    pub normal: Vec3,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub keep_original: bool,
}

/// A plane other features can be built on. It makes no body.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaneFeature {
    pub def: PlaneDef,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "plane", rename_all = "snake_case")]
pub enum PlaneDef {
    /// `distance` along the normal of `from`, or against it when negative.
    Offset { from: PlaneRef, distance: f32 },
    /// Halfway between two planes.
    Midplane { a: PlaneRef, b: PlaneRef },
}

/// A plane found from what came before a feature, so the feature moves with
/// it. The plane stored in the feature's sketch only orients the axes and
/// stands in until the first regeneration.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum PlaneRef {
    /// The flat end of an extrude.
    Cap { feature: u64, end: CapEnd },
    /// The flat side an extrude swept from one line of its sketch.
    Side { feature: u64, entity: SketchId },
    /// Any flat face, found by a point on it.
    Face { face: FaceRef },
    /// A [`PlaneFeature`].
    Plane { feature: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapEnd {
    /// Where the extrude begins: at the sketch, or behind it when the extrude
    /// goes both ways.
    Start,
    /// Where its distance reaches.
    End,
}

impl PlaneRef {
    /// The earlier feature this depends on.
    pub fn feature(&self) -> Option<u64> {
        match self {
            Self::Cap { feature, .. } | Self::Side { feature, .. } | Self::Plane { feature } => {
                Some(*feature)
            }
            Self::Face { .. } => None,
        }
    }

    pub(super) fn feature_mut(&mut self) -> Option<&mut u64> {
        match self {
            Self::Cap { feature, .. } | Self::Side { feature, .. } | Self::Plane { feature } => {
                Some(feature)
            }
            Self::Face { .. } => None,
        }
    }

    pub(super) fn is_valid(&self) -> bool {
        match self {
            Self::Cap { feature, .. } | Self::Plane { feature } => *feature != 0,
            Self::Side { feature, entity } => *feature != 0 && !entity.is_none(),
            Self::Face { face } => face.is_valid(),
        }
    }
}

impl PatternLayout {
    /// Copies the layout makes, the original included.
    pub fn copies(&self) -> u32 {
        match self {
            Self::Linear { first, second } => first
                .count
                .saturating_mul(second.map_or(1, |second| second.count)),
            Self::Circular { count, .. } => *count,
        }
    }
}

impl HoleFeature {
    pub(super) fn label(&self) -> &'static str {
        match self.style {
            HoleStyle::Simple => "Hole",
            HoleStyle::Counterbore { .. } => "Counterbore hole",
            HoleStyle::Countersink { .. } => "Countersink hole",
        }
    }

    /// The width of the counterbore or countersink at the surface.
    pub fn head_diameter(&self) -> Option<f32> {
        match self.style {
            HoleStyle::Simple => None,
            HoleStyle::Counterbore { diameter, .. } | HoleStyle::Countersink { diameter, .. } => {
                Some(diameter)
            }
        }
    }
}

impl PatternFeature {
    pub(super) fn label(&self) -> &'static str {
        match self.layout {
            PatternLayout::Linear { .. } => "Linear pattern",
            PatternLayout::Circular { .. } => "Circular pattern",
        }
    }
}

impl PlaneFeature {
    pub(super) fn label(&self) -> &'static str {
        match self.def {
            PlaneDef::Offset { .. } => "Offset plane",
            PlaneDef::Midplane { .. } => "Midplane",
        }
    }
}

/// Whether a full cone angle in radians is one a tool can have. Slightly
/// generous, so 10° and 170° typed in degrees pass.
pub(super) fn is_taper(angle: f32) -> bool {
    let degrees = angle.to_degrees();
    degrees >= TAPER_DEGREES.start() - 1.0e-3 && degrees <= TAPER_DEGREES.end() + 1.0e-3
}

pub(super) fn validate_edges(edges: &[EdgeRef], what: &str) -> Result<()> {
    ensure!(
        !edges.is_empty() && edges.len() <= MAX_FEATURE_REFERENCES,
        "{what} needs one to {MAX_FEATURE_REFERENCES} edges"
    );
    ensure!(
        edges.iter().all(EdgeRef::is_valid),
        "Invalid {} edge reference",
        what.to_lowercase()
    );
    Ok(())
}

impl FilletFeature {
    pub(super) fn validate(&self) -> Result<()> {
        validate_edges(&self.edges, "Fillet")?;
        ensure!(
            is_length(self.radius),
            "Fillet radius must be positive and below 1000 km"
        );
        Ok(())
    }
}

impl ShellFeature {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.open.len() <= MAX_FEATURE_REFERENCES,
            "Shell can open at most {MAX_FEATURE_REFERENCES} faces"
        );
        ensure!(
            self.open.iter().all(FaceRef::is_valid),
            "Invalid shell face reference"
        );
        ensure!(
            is_length(self.thickness),
            "Shell thickness must be positive and below 1000 km"
        );
        Ok(())
    }
}

impl HoleFeature {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(self.on.is_none_or(|on| on.is_valid()), "Invalid hole plane");
        match &self.positions {
            HolePositions::Face { face, centers } => {
                ensure!(face.is_valid(), "Invalid hole face reference");
                ensure!(
                    !centers.is_empty() && centers.len() <= MAX_FEATURE_REFERENCES,
                    "Hole needs one to {MAX_FEATURE_REFERENCES} centres"
                );
                ensure!(
                    centers.iter().all(|&center| is_position(center)),
                    "Invalid hole centre"
                );
            }
            HolePositions::Sketch { sketch, points } => {
                sketch.validate()?;
                ensure!(are_sketch_points(points), "Invalid hole centre");
            }
        }
        ensure!(
            is_length(self.diameter),
            "Hole diameter must be positive and below 1000 km"
        );
        if let Some(head) = self.head_diameter() {
            ensure!(
                is_length(head) && head > self.diameter,
                "The head of a hole must be wider than the hole"
            );
        }
        match self.style {
            HoleStyle::Simple => {}
            HoleStyle::Counterbore { depth, .. } => ensure!(
                is_length(depth),
                "Counterbore depth must be positive and below 1000 km"
            ),
            HoleStyle::Countersink { angle, .. } => ensure!(
                is_taper(angle),
                "Countersink angle must be between 10° and 170°"
            ),
        }
        if let HoleExtent::Depth { depth, tip } = self.extent {
            ensure!(
                is_length(depth),
                "Hole depth must be positive and below 1000 km"
            );
            if let HoleTip::Drill { angle } = tip {
                ensure!(
                    is_taper(angle),
                    "Drill point angle must be between 10° and 170°"
                );
            }
        }
        Ok(())
    }
}

impl RepeatTarget {
    fn validate(&self) -> Result<()> {
        if let Self::Features { ids } = self {
            ensure!(
                !ids.is_empty() && ids.len() <= MAX_REPEATED_FEATURES,
                "Choose one to {MAX_REPEATED_FEATURES} features to repeat"
            );
            ensure!(
                !ids.contains(&0) && ids.iter().collect::<BTreeSet<_>>().len() == ids.len(),
                "Repeated feature ids must be nonzero and unique"
            );
        }
        Ok(())
    }
}

impl PatternFeature {
    pub(super) fn validate(&self) -> Result<()> {
        self.target.validate()?;
        match self.layout {
            PatternLayout::Linear { first, second } => {
                for axis in [Some(first), second].into_iter().flatten() {
                    ensure!(is_direction(axis.direction), "Invalid pattern direction");
                    ensure!(
                        is_length(axis.spacing.abs()),
                        "Pattern spacing must be nonzero and below 1000 km"
                    );
                    ensure!(
                        (1..=MAX_PATTERN_COUNT).contains(&axis.count),
                        "Pattern counts must be between 1 and {MAX_PATTERN_COUNT}"
                    );
                }
            }
            PatternLayout::Circular {
                origin,
                axis,
                count,
                angle,
            } => {
                ensure!(
                    is_position(origin) && is_direction(axis),
                    "Invalid pattern axis"
                );
                ensure!(
                    count <= MAX_PATTERN_COUNT,
                    "Pattern counts must be between 1 and {MAX_PATTERN_COUNT}"
                );
                ensure!(
                    is_sweep(angle),
                    "Pattern angle must be nonzero and at most one turn"
                );
            }
        }
        ensure!(
            (2..=MAX_PATTERN_COPIES).contains(&self.layout.copies()),
            "A pattern makes between 2 and {MAX_PATTERN_COPIES} copies"
        );
        ensure!(
            self.skipped.len() <= MAX_PATTERN_COPIES as usize && !self.skipped.contains(&0),
            "Invalid list of skipped copies"
        );
        Ok(())
    }
}

impl MirrorFeature {
    pub(super) fn validate(&self) -> Result<()> {
        self.target.validate()?;
        ensure!(
            is_position(self.point) && is_direction(self.normal),
            "Invalid mirror plane"
        );
        Ok(())
    }
}

impl PlaneFeature {
    pub(super) fn validate(&self) -> Result<()> {
        match self.def {
            PlaneDef::Offset { from, distance } => {
                ensure!(from.is_valid(), "Invalid plane reference");
                // Zero is a plane where the first one is, which a drag passes
                // through.
                ensure!(
                    distance.is_finite() && distance.abs() <= MAX_PART_LENGTH,
                    "Plane offset must be below 1000 km"
                );
            }
            PlaneDef::Midplane { a, b } => {
                ensure!(a.is_valid() && b.is_valid(), "Invalid plane reference");
            }
        }
        Ok(())
    }
}
