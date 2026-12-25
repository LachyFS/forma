//! Parametric CAD parts: an ordered, editable feature history stored as plain
//! serializable data.
//!
//! A [`PartData`] block never contains kernel types. `supersolid-cad` regenerates
//! it into a B-rep solid and caches the tessellation in an ordinary
//! [`crate::MeshData`] block referenced by the part's object, so rendering,
//! picking and mesh exports work unchanged. The part's `stamp` identifies its
//! current content; `evaluated` records which stamp the cached tessellation
//! was produced from, so stale caches are detected after edits, undo and load.
use crate::expression::MAX_EXPRESSION_BYTES;
use crate::units::{Units, show_lengths};
use crate::{Expression, Mesh, Sketch, SketchId};
use anyhow::{Context, Result, ensure};
use glam::{EulerRot, Mat4, Quat, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub mod fields;
mod follow;
mod ids;
mod kinds;
pub use fields::{FeatureField, FieldKey};
pub use ids::{remap_feature_ids, renumber_features};
pub use kinds::{
    CapEnd, FilletFeature, HoleExtent, HoleFeature, HolePositions, HoleStyle, HoleTip,
    MAX_PATTERN_COPIES, MAX_PATTERN_COUNT, MAX_REPEATED_FEATURES, MISSING_FEATURE, MirrorFeature,
    PatternAxis, PatternFeature, PatternLayout, PlaneDef, PlaneFeature, PlaneRef, RepeatTarget,
    ShellFeature,
};

/// Most features in one part, counting features nested in combine tools.
pub const MAX_PART_FEATURES: usize = 4096;
/// Deepest nesting of combine tools inside combine tools.
pub const MAX_TOOL_DEPTH: usize = 8;
/// Largest STEP document embedded as a base body.
pub const MAX_PART_STEP_BYTES: usize = 32 * 1024 * 1024;
/// Largest linear dimension or offset accepted by a feature, in metres.
pub const MAX_PART_LENGTH: f32 = 1.0e6;
/// Smallest dimension accepted by a feature, in metres.
pub const MIN_PART_LENGTH: f32 = 1.0e-6;
/// Most profile selection points, edge references or hole centres in one
/// feature.
pub const MAX_FEATURE_REFERENCES: usize = 4096;
/// Raised whenever the kernel learns to build something it used to refuse.
/// Failures recorded by an older kernel are tried again when a file is opened
/// (see [`PartData::is_evaluated`]). 1 is the kernel that works in millimetres.
pub const KERNEL_VERSION: u16 = 1;

/// A parametric part data block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PartData {
    pub id: u64,
    pub name: String,
    /// Ordered history; each feature modifies the body produced by the ones before it.
    #[serde(default)]
    pub features: Vec<Feature>,
    /// Timeline marker: only the first `rollback` features are evaluated.
    /// `None` evaluates the whole history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<usize>,
    #[serde(default)]
    pub quality: TessellationQuality,
    /// Next unused feature id. Feature ids are stable for the part's lifetime.
    #[serde(default = "first_feature_id")]
    pub next_feature_id: u64,
    /// Content identity of `features`, `rollback` and `quality`; see [`PartData::restamp`].
    #[serde(default)]
    pub stamp: u64,
    /// The regeneration that produced the cached tessellation, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluated: Option<PartEvaluation>,
    /// Session only, never saved: the latest regeneration of this content
    /// produced no result (the worker failed, or the tessellation was
    /// rejected), so the cached tessellation is older than the content.
    /// Reopening the file retries.
    #[serde(skip)]
    pub failed: Option<PartEvaluation>,
}

fn first_feature_id() -> u64 {
    1
}

/// Outcome of the regeneration behind a part's cached tessellation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PartEvaluation {
    /// The part stamp that was evaluated.
    pub stamp: u64,
    /// The [`KERNEL_VERSION`] that evaluated it; 0 for files saved before it
    /// was recorded.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub kernel: u16,
    /// Features that failed or were skipped, in history order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<FeatureIssue>,
}

fn is_zero(value: &u16) -> bool {
    *value == 0
}

impl PartEvaluation {
    /// What this build's kernel made of content `stamp`.
    pub fn new(stamp: u64, issues: Vec<FeatureIssue>) -> Self {
        Self {
            stamp,
            kernel: KERNEL_VERSION,
            issues,
        }
    }
}

/// A feature the kernel could not apply. The history continues from the body
/// before that feature, as in a CAD timeline with a failed feature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureIssue {
    /// Feature id; 0 for problems that are not tied to one feature.
    pub feature: u64,
    pub message: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suggestion: String,
    /// The feature did apply, but only approximately (for example a tool
    /// enlarged slightly to separate touching faces). The result is shown;
    /// this is a warning, not a failure.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub warning: bool,
}

impl FeatureIssue {
    /// The issue as people read it. The kernel writes lengths in its messages
    /// as `{len:0.0123}` in metres (see [`show_lengths`]), because the message
    /// is stored with the part and outlives a change of units.
    ///
    /// [`show_lengths`]: crate::units::show_lengths
    pub fn shown(&self, units: Units) -> Self {
        Self {
            message: show_lengths(&self.message, units),
            suggestion: show_lengths(&self.suggestion, units),
            ..self.clone()
        }
    }
}

/// One step of a part history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feature {
    /// Stable within its part (see [`PartData::next_feature_id`]).
    pub id: u64,
    pub name: String,
    /// Suppressed features are kept in the history but not evaluated.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suppressed: bool,
    /// Scene object the feature was created from (a sketch, a mesh, a tool
    /// part), for provenance only. It may no longer exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<u64>,
    pub kind: FeatureKind,
    /// Formulas behind values of `kind`, which holds what they last came to.
    /// Only [`Scene::evaluate_parameters`](crate::Scene::evaluate_parameters)
    /// reads them, so they never count toward the content stamp.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub expressions: BTreeMap<FieldKey, Expression>,
}

impl Feature {
    pub fn new(id: u64, name: impl Into<String>, kind: FeatureKind) -> Self {
        Self {
            id,
            name: name.into(),
            suppressed: false,
            source: None,
            kind,
            expressions: BTreeMap::new(),
        }
    }
}

/// Feature parameters. Every variant is a plain struct so a property inspector
/// can edit one field at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FeatureKind {
    Primitive(PrimitiveFeature),
    Extrude(ExtrudeFeature),
    Revolve(RevolveFeature),
    Combine(CombineFeature),
    PushPull(PushPullFeature),
    Chamfer(ChamferFeature),
    BaseBody(BaseBodyFeature),
    Fillet(FilletFeature),
    Shell(ShellFeature),
    Hole(HoleFeature),
    Pattern(PatternFeature),
    Mirror(MirrorFeature),
    Plane(PlaneFeature),
}

impl FeatureKind {
    /// Short human-readable type, for timelines and messages.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Primitive(feature) => feature.shape.label(),
            Self::Extrude(_) => "Extrude",
            Self::Revolve(_) => "Revolve",
            Self::Combine(feature) => match feature.operation {
                FeatureOperation::Join | FeatureOperation::NewBody => "Join",
                FeatureOperation::Cut => "Cut",
                FeatureOperation::Intersect => "Intersect",
            },
            Self::PushPull(_) => "Push/pull",
            Self::Chamfer(_) => "Chamfer",
            Self::BaseBody(feature) => match feature.body {
                BaseBody::Mesh { .. } => "Mesh body",
                BaseBody::Step { .. } => "STEP body",
            },
            Self::Fillet(_) => "Fillet",
            Self::Shell(_) => "Shell",
            Self::Hole(feature) => feature.label(),
            Self::Pattern(feature) => feature.label(),
            Self::Mirror(_) => "Mirror",
            Self::Plane(feature) => feature.label(),
        }
    }

    /// How the feature's result combines with the body before it.
    pub fn operation(&self) -> FeatureOperation {
        match self {
            Self::Primitive(feature) => feature.operation,
            Self::Extrude(feature) => feature.operation,
            Self::Revolve(feature) => feature.operation,
            Self::Combine(feature) => feature.operation,
            Self::BaseBody(feature) => feature.operation,
            Self::PushPull(_)
            | Self::Chamfer(_)
            | Self::Fillet(_)
            | Self::Shell(_)
            | Self::Hole(_)
            | Self::Pattern(_)
            | Self::Mirror(_)
            | Self::Plane(_) => FeatureOperation::Join,
        }
    }

    /// The sketch the feature embeds, if it is made from one.
    pub fn sketch(&self) -> Option<&Sketch> {
        match self {
            Self::Extrude(extrude) => Some(&extrude.sketch),
            Self::Revolve(revolve) => Some(&revolve.sketch),
            Self::Hole(HoleFeature {
                positions: HolePositions::Sketch { sketch, .. },
                ..
            }) => Some(sketch),
            Self::Primitive(_)
            | Self::Combine(_)
            | Self::PushPull(_)
            | Self::Chamfer(_)
            | Self::BaseBody(_)
            | Self::Fillet(_)
            | Self::Shell(_)
            | Self::Hole(_)
            | Self::Pattern(_)
            | Self::Mirror(_)
            | Self::Plane(_) => None,
        }
    }

    /// [`FeatureKind::sketch`], to change it.
    pub fn sketch_mut(&mut self) -> Option<&mut Sketch> {
        match self {
            Self::Extrude(extrude) => Some(&mut extrude.sketch),
            Self::Revolve(revolve) => Some(&mut revolve.sketch),
            Self::Hole(HoleFeature {
                positions: HolePositions::Sketch { sketch, .. },
                ..
            }) => Some(sketch),
            _ => None,
        }
    }
}

/// How a feature's new solid combines with the part's current body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureOperation {
    /// Union with the current body (or start the body when it is empty).
    #[default]
    Join,
    /// Subtract from the current body.
    Cut,
    /// Keep only the overlap with the current body.
    Intersect,
    /// Add as a separate lump without a boolean.
    NewBody,
}

impl FeatureOperation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Join => "Join",
            Self::Cut => "Cut",
            Self::Intersect => "Intersect",
            Self::NewBody => "New body",
        }
    }
}

/// Position and orientation of a primitive in part space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub origin: Vec3,
    /// Euler XYZ angles in radians, matching object transforms.
    #[serde(default)]
    pub rotation: Vec3,
}

impl Placement {
    pub fn matrix(&self) -> Mat4 {
        Mat4::from_rotation_translation(
            Quat::from_euler(
                EulerRot::XYZ,
                self.rotation.x,
                self.rotation.y,
                self.rotation.z,
            ),
            self.origin,
        )
    }

    fn is_valid(&self) -> bool {
        is_position(self.origin)
            && self.rotation.is_finite()
            && self.rotation.abs().max_element() <= 1.0e3
    }
}

/// A parametric primitive. Shapes are centered on the placement origin with
/// their axis along local +Y, matching Supersolid's mesh primitives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrimitiveFeature {
    pub shape: PrimitiveShape,
    #[serde(default)]
    pub placement: Placement,
    #[serde(default)]
    pub operation: FeatureOperation,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrimitiveShape {
    Box {
        size: Vec3,
    },
    Cylinder {
        radius: f32,
        height: f32,
    },
    Sphere {
        radius: f32,
    },
    /// A cone or frustum; `top_radius` may be zero.
    Cone {
        bottom_radius: f32,
        top_radius: f32,
        height: f32,
    },
    Torus {
        major_radius: f32,
        minor_radius: f32,
    },
}

impl PrimitiveShape {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Box { .. } => "Box",
            Self::Cylinder { .. } => "Cylinder",
            Self::Sphere { .. } => "Sphere",
            Self::Cone { .. } => "Cone",
            Self::Torus { .. } => "Torus",
        }
    }

    fn validate(&self) -> Result<()> {
        let length = is_length;
        match *self {
            Self::Box { size } => ensure!(
                length(size.x) && length(size.y) && length(size.z),
                "Box sizes must be between 1 µm and 1000 km"
            ),
            Self::Cylinder { radius, height } => ensure!(
                length(radius) && length(height),
                "Cylinder radius and height must be between 1 µm and 1000 km"
            ),
            Self::Sphere { radius } => ensure!(
                length(radius),
                "Sphere radius must be between 1 µm and 1000 km"
            ),
            Self::Cone {
                bottom_radius,
                top_radius,
                height,
            } => ensure!(
                length(bottom_radius)
                    && top_radius.is_finite()
                    && (0.0..=MAX_PART_LENGTH).contains(&top_radius)
                    && length(height),
                "Cone radii and height must be positive and below 1000 km"
            ),
            Self::Torus {
                major_radius,
                minor_radius,
            } => ensure!(
                length(major_radius) && length(minor_radius) && minor_radius < major_radius,
                "Torus radii must be positive and the tube must be thinner than the ring"
            ),
        }
        Ok(())
    }
}

/// Profiles of an embedded sketch swept along the sketch normal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtrudeFeature {
    /// The consumed sketch, embedded so the part regenerates on its own. Its
    /// plane is in part space.
    pub sketch: Sketch,
    /// Interior points (sketch coordinates) picking regions of the sketch's
    /// arrangement (see `Sketch::profiles`); each point picks the region that
    /// contains it, and adjacent picks merge into one solid. Empty picks the
    /// outermost regions with their holes. Points survive sketch edits better
    /// than region indices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<Vec2>,
    /// Signed distance along the sketch normal (the opposite way when negative).
    pub distance: f32,
    #[serde(default)]
    pub extent: ExtrudeExtent,
    /// Reverse the direction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flip: bool,
    #[serde(default)]
    pub operation: FeatureOperation,
    /// The plane the sketch lies on, when it should follow earlier features.
    /// The kernel then builds there and reports the plane it found (see
    /// `RegenResult::planes` in the CAD crate) instead of using the sketch's
    /// own, which only turns the axes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<PlaneRef>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExtrudeExtent {
    /// From the sketch plane by `distance`.
    #[default]
    OneSide,
    /// `|distance|` in total, centered on the sketch plane.
    Symmetric,
    /// `distance` forward and `back_distance` backward.
    TwoSides { back_distance: f32 },
    /// Past everything in the way. `distance` only gives the direction.
    ThroughAll,
    /// Up to a plane. `distance` only gives the direction.
    ToPlane { target: PlaneRef },
}

/// Profiles of an embedded sketch revolved around an axis in the sketch plane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RevolveFeature {
    pub sketch: Sketch,
    /// Region picks, as for [`ExtrudeFeature::profiles`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<Vec2>,
    /// A point on the axis, in sketch coordinates.
    pub axis_origin: Vec2,
    /// Axis direction in sketch coordinates.
    pub axis_direction: Vec2,
    /// Signed sweep in radians, at most one full turn.
    pub angle: f32,
    #[serde(default)]
    pub operation: FeatureOperation,
    /// As [`ExtrudeFeature::on`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<PlaneRef>,
    /// The line of the sketch the axis was picked from. The two axis fields
    /// are what the kernel turns around; they are taken from this line again
    /// whenever the sketch changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub axis_entity: Option<SketchId>,
}

/// Booleans with tool bodies. Tools keep their own histories, so the combined
/// part stays editable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CombineFeature {
    pub operation: FeatureOperation,
    pub tools: Vec<ToolBody>,
}

/// A body defined by its own feature history, placed in the part.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolBody {
    pub name: String,
    /// Tool space to part space. May include non-uniform scale.
    pub transform: Mat4,
    pub features: Vec<Feature>,
}

/// A persistent reference to a face, stored geometrically and resolved at
/// regeneration time, because kernel face ids do not survive edits. The face
/// whose surface passes nearest `point` with a matching normal is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FaceRef {
    /// A point on the face in part space (for example the picked point).
    pub point: Vec3,
    /// Outward surface normal at `point`.
    pub normal: Vec3,
}

impl FaceRef {
    pub(crate) fn is_valid(&self) -> bool {
        is_position(self.point) && is_direction(self.normal)
    }
}

/// A persistent reference to an edge by points on it in part space.
/// Resolution accepts the edge in either direction. A straight edge also
/// matches one collinear with and covering the same segment.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeRef {
    pub start: Vec3,
    pub end: Vec3,
    /// Left out of the file for straight edges, which keeps parts saved
    /// before curved references byte for byte (and stamp for stamp) the same.
    #[serde(default, skip_serializing_if = "EdgeShape::is_line")]
    pub shape: EdgeShape,
}

/// What an [`EdgeRef`] needs beyond its ends to tell its edge from others
/// between the same points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "curve", rename_all = "snake_case")]
pub enum EdgeShape {
    #[default]
    Line,
    /// An open circular arc; `mid` lies on it between the ends.
    Arc { mid: Vec3 },
    /// A whole rim, whichever arcs the kernel splits it into. `start` and
    /// `end` are both the picked point.
    Circle {
        center: Vec3,
        axis: Vec3,
        radius: f32,
    },
    /// Any other curve, matched by its ends and the point `mid` between them.
    Curve { mid: Vec3 },
}

impl EdgeShape {
    pub fn is_line(&self) -> bool {
        matches!(self, Self::Line)
    }
}

impl EdgeRef {
    /// A straight edge between two points.
    pub fn line(start: Vec3, end: Vec3) -> Self {
        Self {
            start,
            end,
            shape: EdgeShape::Line,
        }
    }

    pub(crate) fn is_valid(&self) -> bool {
        let apart = |a: Vec3, b: Vec3| a.distance(b) >= MIN_PART_LENGTH;
        is_position(self.start)
            && is_position(self.end)
            && match self.shape {
                EdgeShape::Line => apart(self.start, self.end),
                EdgeShape::Arc { mid } => {
                    // Three points on one line have no circle through them.
                    let (chord, rise) = (self.end - self.start, mid - self.start);
                    is_position(mid)
                        && apart(self.start, self.end)
                        && apart(mid, self.start)
                        && apart(mid, self.end)
                        && chord.cross(rise).length() > 1.0e-6 * chord.length_squared()
                }
                EdgeShape::Circle {
                    center,
                    axis,
                    radius,
                } => is_position(center) && is_direction(axis) && is_length(radius),
                // Such a curve may be closed, so its ends may meet.
                EdgeShape::Curve { mid } => {
                    is_position(mid) && apart(mid, self.start) && apart(mid, self.end)
                }
            }
    }
}

/// Offset a planar face along its normal: positive pulls material out,
/// negative pushes into the body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PushPullFeature {
    pub face: FaceRef,
    pub distance: f32,
}

/// Cut edges off at an angle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChamferFeature {
    pub edges: Vec<EdgeRef>,
    /// How far the cut reaches into the faces beside the edge.
    pub distance: f32,
    /// The reach into the second face; `None` when both are `distance`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_distance: Option<f32>,
    /// Also cut the edges that carry on smoothly from the picked ones. False
    /// when absent, which is what chamfers saved before this field meant.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tangent_chain: bool,
}

/// A body without parametric history: a converted mesh or an imported STEP file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BaseBodyFeature {
    pub body: BaseBody,
    #[serde(default)]
    pub operation: FeatureOperation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum BaseBody {
    /// A closed, manifold polygon mesh in part space. Planar polygons become
    /// B-rep faces (coplanar neighbours merge); others are triangulated.
    Mesh { mesh: Mesh },
    /// An embedded STEP (ISO 10303-21) document, rendered and exported as is.
    /// truck cannot yet run booleans on imported STEP geometry.
    Step { text: String },
}

/// Tessellation density relative to the part's size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TessellationQuality {
    Coarse,
    #[default]
    Medium,
    Fine,
}

impl TessellationQuality {
    /// Chord deviation as a fraction of the part's bounding-box diagonal.
    pub fn chord_fraction(self) -> f64 {
        match self {
            Self::Coarse => 4.0e-3,
            Self::Medium => 8.0e-4,
            Self::Fine => 3.0e-4,
        }
    }

    /// Largest angle in radians a facet may turn through on a curved face.
    pub fn max_angle(self) -> f64 {
        match self {
            Self::Coarse => 22.0_f64.to_radians(),
            // Holes and bosses stay round at close range: ~48 facets per circle.
            Self::Medium => 7.5_f64.to_radians(),
            Self::Fine => 6.0_f64.to_radians(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Coarse => "Coarse",
            Self::Medium => "Medium",
            Self::Fine => "Fine",
        }
    }
}

impl PartData {
    /// An empty part. Callers normally push a first feature.
    pub fn new(id: u64, name: impl Into<String>) -> Self {
        let mut part = Self {
            id,
            name: name.into(),
            features: Vec::new(),
            rollback: None,
            quality: TessellationQuality::default(),
            next_feature_id: 1,
            stamp: 0,
            evaluated: None,
            failed: None,
        };
        part.restamp();
        part
    }

    /// Append a feature, returning its id. Restamps the part.
    pub fn push_feature(&mut self, name: impl Into<String>, kind: FeatureKind) -> u64 {
        let id = self.allocate_feature_id();
        self.features.push(Feature::new(id, name, kind));
        self.restamp();
        id
    }

    /// A fresh feature id, for callers assembling features themselves.
    pub fn allocate_feature_id(&mut self) -> u64 {
        let highest = all_features(&self.features)
            .map(|feature| feature.id)
            .max()
            .unwrap_or(0);
        let id = self.next_feature_id.max(highest.saturating_add(1)).max(1);
        self.next_feature_id = id.saturating_add(1);
        id
    }

    pub fn feature(&self, id: u64) -> Option<&Feature> {
        self.features.iter().find(|feature| feature.id == id)
    }

    /// Edit one feature in place, then restamp. Later features go with the
    /// faces they were drawn or picked on. Returns false when it does not exist.
    pub fn edit_feature(&mut self, id: u64, edit: impl FnOnce(&mut Feature)) -> bool {
        let Some(index) = self.features.iter().position(|feature| feature.id == id) else {
            return false;
        };
        let feature = &mut self.features[index];
        // Only these have faces to follow, and other kinds may hold a whole mesh.
        let before = matches!(
            feature.kind,
            FeatureKind::Extrude(_) | FeatureKind::Primitive(_) | FeatureKind::PushPull(_)
        )
        .then(|| feature.kind.clone());
        edit(feature);
        if let Some(before) = before.filter(|before| *before != feature.kind) {
            follow::follow(&mut self.features, &[(index, before)]);
        }
        self.restamp();
        true
    }

    /// For edits made without [`PartData::edit_feature`]: move the places of
    /// features `before` has the same with the faces that changed since.
    /// Restamp afterwards.
    pub fn follow_moved_faces(&mut self, before: &PartData) {
        let changed: Vec<(usize, FeatureKind)> = self
            .features
            .iter()
            .zip(&before.features)
            .enumerate()
            .take_while(|(_, (now, was))| now.id == was.id)
            .filter(|(_, (now, was))| now.kind != was.kind)
            .map(|(index, (_, was))| (index, was.kind.clone()))
            .collect();
        follow::follow(&mut self.features, &changed);
    }

    /// Features evaluated at regeneration: before the rollback marker and not suppressed.
    pub fn active_features(&self) -> impl Iterator<Item = &Feature> {
        let end = self
            .rollback
            .unwrap_or(self.features.len())
            .min(self.features.len());
        self.features[..end]
            .iter()
            .filter(|feature| !feature.suppressed)
    }

    /// Stable 64-bit identity of everything that affects regeneration
    /// (features, rollback and quality). Feature and tool names and feature
    /// provenance are excluded (see [`FeatureGeometry`]), so renaming or
    /// relinking never invalidates the cached tessellation. Computed with FNV-1a over canonical JSON, so it is equal
    /// across processes and Supersolid versions that serialize identically.
    pub fn content_hash(&self) -> u64 {
        #[derive(Serialize)]
        struct Content<'a> {
            features: FeaturesGeometry<'a>,
            rollback: Option<usize>,
            quality: TessellationQuality,
        }
        let mut hasher = Fnv1a::default();
        // Serializing plain data into a writer cannot fail.
        let _ = serde_json::to_writer(
            &mut hasher,
            &Content {
                features: FeaturesGeometry(&self.features),
                rollback: self.rollback,
                quality: self.quality,
            },
        );
        // Zero is reserved for "never stamped".
        hasher.0.max(1)
    }

    /// Record the current content identity. Call after editing `features`,
    /// `rollback` or `quality` directly; the editing helpers do it for you.
    pub fn restamp(&mut self) {
        self.stamp = self.content_hash();
    }

    /// Whether the cached tessellation was produced from the current content.
    ///
    /// A result with problems only counts while it comes from this kernel or
    /// a newer one: content that a kernel could not build keeps its stamp
    /// when the kernel improves, and nothing else would ever try it again.
    pub fn is_evaluated(&self) -> bool {
        self.evaluated.as_ref().is_some_and(|evaluated| {
            evaluated.stamp == self.stamp
                && (evaluated.issues.is_empty() || evaluated.kernel >= KERNEL_VERSION)
        })
    }

    /// The latest regeneration of the current content failed outright; the
    /// cached tessellation shows an earlier version (see [`PartData::failed`]).
    pub fn regeneration_failed(&self) -> bool {
        !self.is_evaluated()
            && self
                .failed
                .as_ref()
                .is_some_and(|failed| failed.stamp == self.stamp)
    }

    /// The current content still needs regenerating: neither evaluated nor
    /// failed in this session.
    pub fn is_pending(&self) -> bool {
        !self.is_evaluated() && !self.regeneration_failed()
    }

    /// Issues from the latest regeneration of the current content, or the
    /// reason it failed.
    pub fn issues(&self) -> &[FeatureIssue] {
        match (&self.evaluated, &self.failed) {
            (Some(evaluated), _) if self.is_evaluated() => &evaluated.issues,
            (_, Some(failed)) if failed.stamp == self.stamp => &failed.issues,
            _ => &[],
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(valid_name(&self.name), "Invalid part name");
        ensure!(
            self.next_feature_id > 0 && self.next_feature_id < u64::MAX,
            "Invalid next feature id in part {}",
            self.name
        );
        if let Some(rollback) = self.rollback {
            ensure!(
                rollback <= self.features.len(),
                "Rollback marker is past the end of part {}",
                self.name
            );
        }
        let mut count = 0;
        let mut ids = BTreeSet::new();
        validate_features(&self.features, 0, &mut count, &mut ids)
            .with_context(|| format!("Invalid feature in part {}", self.name))?;
        ensure!(
            ids.last().is_none_or(|&id| id < self.next_feature_id),
            "Feature ids in part {} must be below its next feature id",
            self.name
        );
        if let Some(evaluated) = &self.evaluated {
            ensure!(
                evaluated.issues.len() <= MAX_PART_FEATURES + 16,
                "Too many feature issues in part {}",
                self.name
            );
            for issue in &evaluated.issues {
                ensure!(
                    issue.message.len() <= 4096 && issue.suggestion.len() <= 4096,
                    "Feature issue text is too long in part {}",
                    self.name
                );
            }
        }
        Ok(())
    }

    /// Rough memory held by this block, for undo history budgets.
    pub fn approximate_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.len()
            + all_features(&self.features)
                .map(|feature| {
                    std::mem::size_of::<Feature>()
                        + feature.name.len()
                        + feature.kind.held_bytes()
                        + feature
                            .expressions
                            .values()
                            .map(|formula| size_of::<(FieldKey, Expression)>() + formula.text.len())
                            .sum::<usize>()
                })
                .sum::<usize>()
    }
}

impl FeatureKind {
    /// Rough heap memory. Tools of a combine are features of their own, which
    /// [`all_features`] visits.
    fn held_bytes(&self) -> usize {
        fn held<T>(items: &[T]) -> usize {
            std::mem::size_of_val(items)
        }
        let repeated = |target: &RepeatTarget| match target {
            RepeatTarget::Body => 0,
            RepeatTarget::Features { ids } => held(ids),
        };
        let own = match self {
            Self::Extrude(extrude) => held(&extrude.profiles),
            Self::Revolve(revolve) => held(&revolve.profiles),
            Self::Chamfer(chamfer) => held(&chamfer.edges),
            Self::Fillet(fillet) => held(&fillet.edges),
            Self::Shell(shell) => held(&shell.open),
            Self::Hole(hole) => match &hole.positions {
                HolePositions::Face { centers, .. } => held(centers),
                HolePositions::Sketch { points, .. } => held(points),
            },
            Self::Pattern(pattern) => repeated(&pattern.target) + held(&pattern.skipped),
            Self::Mirror(mirror) => repeated(&mirror.target),
            Self::BaseBody(base) => match &base.body {
                BaseBody::Mesh { mesh } => {
                    mesh.positions.len() * 12
                        + mesh.faces.iter().map(|f| f.len() * 4 + 24).sum::<usize>()
                }
                BaseBody::Step { text } => text.len(),
            },
            Self::Primitive(_) | Self::Combine(_) | Self::PushPull(_) | Self::Plane(_) => 0,
        };
        own + self.sketch().map_or(0, Sketch::approximate_bytes)
    }
}

/// The parts of a feature that affect its geometry: id, suppression and
/// parameters (recursively through combine tools), but not names, formulas or
/// provenance, nor what an embedded sketch knows beyond its curves. Content
/// stamps and kernel caches hash this view, so renaming a feature, relinking
/// its source or moving a dimension label never forces a regeneration.
pub struct FeatureGeometry<'a>(pub &'a Feature);

/// [`FeatureGeometry`] of each feature in a history.
pub struct FeaturesGeometry<'a>(pub &'a [Feature]);

struct KindGeometry<'a>(&'a FeatureKind);

struct ToolGeometry<'a>(&'a ToolBody);

/// The parts of a sketch that features build from. Constraints, dimensions and
/// the rest explain the curves but never change the body.
///
/// This view and the two below write exactly what the plain feature structs
/// wrote before sketches had more than curves, so parts saved then keep their
/// stamps. The golden parts in `tests/parts.rs` hold them to that.
struct SketchGeometry<'a>(&'a Sketch);

#[derive(Serialize)]
struct EntityGeometry {
    curve: crate::SketchCurve,
    construction: bool,
}

#[derive(Serialize)]
struct ExtrudeGeometry<'a> {
    r#type: &'static str,
    sketch: SketchGeometry<'a>,
    #[serde(skip_serializing_if = "<[Vec2]>::is_empty")]
    profiles: &'a [Vec2],
    distance: f32,
    extent: ExtrudeExtent,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    flip: bool,
    operation: FeatureOperation,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<PlaneRef>,
}

#[derive(Serialize)]
struct RevolveGeometry<'a> {
    r#type: &'static str,
    sketch: SketchGeometry<'a>,
    #[serde(skip_serializing_if = "<[Vec2]>::is_empty")]
    profiles: &'a [Vec2],
    axis_origin: Vec2,
    axis_direction: Vec2,
    angle: f32,
    operation: FeatureOperation,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<PlaneRef>,
}

#[derive(Serialize)]
struct HoleGeometry<'a> {
    r#type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<PlaneRef>,
    positions: HolePositionsGeometry<'a>,
    diameter: f32,
    style: HoleStyle,
    extent: HoleExtent,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    flip: bool,
}

#[derive(Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum HolePositionsGeometry<'a> {
    Face {
        face: FaceRef,
        centers: &'a [Vec3],
    },
    Sketch {
        sketch: SketchGeometry<'a>,
        /// Where the sketch's free points are, because each one can be a
        /// hole. Which id a point has makes no difference to the body.
        marks: Vec<Vec2>,
        points: &'a [Vec2],
    },
}

impl Serialize for SketchGeometry<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        struct Entities<'a>(&'a [crate::SketchEntity]);
        impl Serialize for Entities<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.collect_seq(self.0.iter().map(|entity| EntityGeometry {
                    curve: entity.curve,
                    construction: entity.construction,
                }))
            }
        }
        let mut state = serializer.serialize_struct("Sketch", 2)?;
        state.serialize_field("plane", &self.0.plane)?;
        state.serialize_field("entities", &Entities(&self.0.entities))?;
        state.end()
    }
}

impl Serialize for FeaturesGeometry<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for feature in self.0 {
            seq.serialize_element(&FeatureGeometry(feature))?;
        }
        seq.end()
    }
}

impl Serialize for FeatureGeometry<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Feature", 3)?;
        state.serialize_field("id", &self.0.id)?;
        state.serialize_field("suppressed", &self.0.suppressed)?;
        state.serialize_field("kind", &KindGeometry(&self.0.kind))?;
        state.end()
    }
}

impl Serialize for KindGeometry<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        match self.0 {
            FeatureKind::Combine(combine) => {
                let tools: Vec<ToolGeometry<'_>> = combine.tools.iter().map(ToolGeometry).collect();
                let mut state = serializer.serialize_struct("Combine", 3)?;
                state.serialize_field("type", "combine")?;
                state.serialize_field("operation", &combine.operation)?;
                state.serialize_field("tools", &tools)?;
                state.end()
            }
            // Taken apart field by field so that adding a field to one of these
            // features forces a decision here about whether it moves stamps.
            FeatureKind::Extrude(ExtrudeFeature {
                sketch,
                profiles,
                distance,
                extent,
                flip,
                operation,
                on,
            }) => ExtrudeGeometry {
                r#type: "extrude",
                sketch: SketchGeometry(sketch),
                profiles,
                distance: *distance,
                extent: *extent,
                flip: *flip,
                operation: *operation,
                on: *on,
            }
            .serialize(serializer),
            FeatureKind::Revolve(RevolveFeature {
                sketch,
                profiles,
                axis_origin,
                axis_direction,
                angle,
                operation,
                on,
                // Where the axis came from. Where it is, is in the two above.
                axis_entity: _,
            }) => RevolveGeometry {
                r#type: "revolve",
                sketch: SketchGeometry(sketch),
                profiles,
                axis_origin: *axis_origin,
                axis_direction: *axis_direction,
                angle: *angle,
                operation: *operation,
                on: *on,
            }
            .serialize(serializer),
            FeatureKind::Hole(HoleFeature {
                on,
                positions,
                diameter,
                style,
                extent,
                flip,
            }) => HoleGeometry {
                r#type: "hole",
                on: *on,
                positions: match positions {
                    HolePositions::Face { face, centers } => HolePositionsGeometry::Face {
                        face: *face,
                        centers,
                    },
                    HolePositions::Sketch { sketch, points } => HolePositionsGeometry::Sketch {
                        sketch: SketchGeometry(sketch),
                        marks: sketch.points.iter().map(|point| point.at).collect(),
                        points,
                    },
                },
                diameter: *diameter,
                style: *style,
                extent: *extent,
                flip: *flip,
            }
            .serialize(serializer),
            // Everything in these is geometry.
            other @ (FeatureKind::Primitive(_)
            | FeatureKind::PushPull(_)
            | FeatureKind::Chamfer(_)
            | FeatureKind::BaseBody(_)
            | FeatureKind::Fillet(_)
            | FeatureKind::Shell(_)
            | FeatureKind::Pattern(_)
            | FeatureKind::Mirror(_)
            | FeatureKind::Plane(_)) => other.serialize(serializer),
        }
    }
}

/// Equal when both would be written, and so stamped, alike. Drag previews
/// compare features on every pointer move, so this writes neither.
impl PartialEq for FeatureGeometry<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
            && self.0.suppressed == other.0.suppressed
            && KindGeometry(&self.0.kind) == KindGeometry(&other.0.kind)
    }
}

impl PartialEq for SketchGeometry<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.plane == other.0.plane && self.0.same_curves(other.0)
    }
}

impl PartialEq for KindGeometry<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            // Taken apart for the same reason as in `serialize` above.
            (FeatureKind::Extrude(a), FeatureKind::Extrude(b)) => {
                let ExtrudeFeature {
                    sketch,
                    profiles,
                    distance,
                    extent,
                    flip,
                    operation,
                    on,
                } = a;
                (distance, extent, flip) == (&b.distance, &b.extent, &b.flip)
                    && (operation, on) == (&b.operation, &b.on)
                    && *profiles == b.profiles
                    && SketchGeometry(sketch) == SketchGeometry(&b.sketch)
            }
            (FeatureKind::Revolve(a), FeatureKind::Revolve(b)) => {
                let RevolveFeature {
                    sketch,
                    profiles,
                    axis_origin,
                    axis_direction,
                    angle,
                    operation,
                    on,
                    axis_entity: _,
                } = a;
                (axis_origin, axis_direction, angle)
                    == (&b.axis_origin, &b.axis_direction, &b.angle)
                    && (operation, on) == (&b.operation, &b.on)
                    && *profiles == b.profiles
                    && SketchGeometry(sketch) == SketchGeometry(&b.sketch)
            }
            (FeatureKind::Hole(a), FeatureKind::Hole(b)) => {
                let HoleFeature {
                    on,
                    positions,
                    diameter,
                    style,
                    extent,
                    flip,
                } = a;
                (on, diameter, style, extent, flip)
                    == (&b.on, &b.diameter, &b.style, &b.extent, &b.flip)
                    && match (positions, &b.positions) {
                        (
                            HolePositions::Sketch { sketch, points },
                            HolePositions::Sketch {
                                sketch: other,
                                points: picked,
                            },
                        ) => {
                            points == picked
                                && SketchGeometry(sketch) == SketchGeometry(other)
                                && (sketch.points.iter().map(|point| point.at))
                                    .eq(other.points.iter().map(|point| point.at))
                        }
                        (a, b) => a == b,
                    }
            }
            (FeatureKind::Combine(a), FeatureKind::Combine(b)) => {
                a.operation == b.operation
                    && a.tools.len() == b.tools.len()
                    && a.tools.iter().zip(&b.tools).all(|(a, b)| {
                        a.transform == b.transform
                            && a.features.len() == b.features.len()
                            && (a.features.iter().zip(&b.features))
                                .all(|(a, b)| FeatureGeometry(a) == FeatureGeometry(b))
                    })
            }
            (a, b) => a == b,
        }
    }
}

impl Serialize for ToolGeometry<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("ToolBody", 2)?;
        state.serialize_field("transform", &self.0.transform)?;
        state.serialize_field("features", &FeaturesGeometry(&self.0.features))?;
        state.end()
    }
}

/// Every feature, depth first, including features nested in combine tools.
pub fn all_features(features: &[Feature]) -> Box<dyn Iterator<Item = &Feature> + '_> {
    Box::new(features.iter().flat_map(|feature| {
        let nested: Box<dyn Iterator<Item = &Feature>> = match &feature.kind {
            FeatureKind::Combine(combine) => Box::new(
                combine
                    .tools
                    .iter()
                    .flat_map(|tool| all_features(&tool.features)),
            ),
            _ => Box::new(std::iter::empty()),
        };
        std::iter::once(feature).chain(nested)
    }))
}

/// Runs `edit` on every sketch embedded in `features`, including those of
/// features nested in combine tools.
pub(crate) fn edit_sketches(features: &mut [Feature], edit: &mut dyn FnMut(&mut Sketch)) {
    edit_features(features, &mut |feature| {
        if let Some(sketch) = feature.kind.sketch_mut() {
            edit(sketch);
        }
    });
}

/// Runs `edit` on every feature in the order of [`all_features`].
pub(crate) fn edit_features(features: &mut [Feature], edit: &mut dyn FnMut(&mut Feature)) {
    for feature in features {
        edit(feature);
        if let FeatureKind::Combine(combine) = &mut feature.kind {
            for tool in &mut combine.tools {
                edit_features(&mut tool.features, edit);
            }
        }
    }
}

/// A size: anything from [`MIN_PART_LENGTH`] to [`MAX_PART_LENGTH`].
fn is_length(value: f32) -> bool {
    (MIN_PART_LENGTH..=MAX_PART_LENGTH).contains(&value)
}

fn is_position(point: Vec3) -> bool {
    point.is_finite() && point.abs().max_element() <= MAX_PART_LENGTH
}

/// Of length one, near enough that rounding explains the rest.
fn is_direction(direction: Vec3) -> bool {
    direction.is_finite() && (direction.length() - 1.0).abs() < 1.0e-3
}

/// Whether an angle in radians sweeps something without passing a full turn.
fn is_sweep(angle: f32) -> bool {
    angle.is_finite() && angle.abs() > 1.0e-4 && angle.abs() <= std::f32::consts::TAU + 1.0e-4
}

/// Points picked in a sketch: not too many, and all on the drawing.
fn are_sketch_points(points: &[Vec2]) -> bool {
    points.len() <= MAX_FEATURE_REFERENCES
        && points
            .iter()
            .all(|p| p.is_finite() && p.abs().max_element() <= crate::MAX_SKETCH_COORDINATE)
}

fn validate_features(
    features: &[Feature],
    depth: usize,
    count: &mut usize,
    ids: &mut BTreeSet<u64>,
) -> Result<()> {
    ensure!(
        depth <= MAX_TOOL_DEPTH,
        "Combine tools are nested too deeply"
    );
    for feature in features {
        *count += 1;
        ensure!(
            *count <= MAX_PART_FEATURES,
            "Part exceeds {MAX_PART_FEATURES} features"
        );
        ensure!(
            feature.id > 0 && ids.insert(feature.id),
            "Feature ids must be nonzero and unique"
        );
        ensure!(valid_name(&feature.name), "Invalid feature name");
        // Whether a formula works is not checked: it may use a name that is
        // gone, and the number it left still stands.
        ensure!(
            feature.expressions.values().all(|formula| {
                !formula.text.trim().is_empty() && formula.text.len() <= MAX_EXPRESSION_BYTES
            }),
            "Feature {} has an empty or oversized formula",
            feature.name
        );
        validate_kind(&feature.kind, depth, count, ids)
            .with_context(|| format!("Feature {}", feature.name))?;
    }
    Ok(())
}

fn validate_kind(
    kind: &FeatureKind,
    depth: usize,
    count: &mut usize,
    ids: &mut BTreeSet<u64>,
) -> Result<()> {
    let distance = |value: f32| is_length(value.abs());
    let on_plane = |on: Option<PlaneRef>| on.is_none_or(|on| on.is_valid());
    match kind {
        FeatureKind::Primitive(feature) => {
            feature.shape.validate()?;
            ensure!(feature.placement.is_valid(), "Invalid primitive placement");
        }
        FeatureKind::Extrude(feature) => {
            feature.sketch.validate()?;
            ensure!(
                are_sketch_points(&feature.profiles),
                "Invalid profile selection"
            );
            ensure!(on_plane(feature.on), "Invalid sketch plane reference");
            ensure!(
                distance(feature.distance),
                "Extrude distance must be nonzero and below 1000 km"
            );
            match feature.extent {
                ExtrudeExtent::OneSide | ExtrudeExtent::Symmetric | ExtrudeExtent::ThroughAll => {}
                ExtrudeExtent::TwoSides { back_distance } => ensure!(
                    back_distance.is_finite() && back_distance.abs() <= MAX_PART_LENGTH,
                    "Invalid second extrude distance"
                ),
                ExtrudeExtent::ToPlane { target } => {
                    ensure!(target.is_valid(), "Invalid extrude target");
                }
            }
        }
        FeatureKind::Revolve(feature) => {
            feature.sketch.validate()?;
            ensure!(
                are_sketch_points(&feature.profiles),
                "Invalid profile selection"
            );
            ensure!(on_plane(feature.on), "Invalid sketch plane reference");
            ensure!(
                feature.axis_origin.is_finite()
                    && feature.axis_origin.abs().max_element() <= crate::MAX_SKETCH_COORDINATE
                    && feature.axis_direction.is_finite()
                    && feature.axis_direction.length() > 1.0e-6,
                "Invalid revolve axis"
            );
            ensure!(
                feature.axis_entity.is_none_or(|line| !line.is_none()),
                "Invalid revolve axis line"
            );
            ensure!(
                is_sweep(feature.angle),
                "Revolve angle must be nonzero and at most one turn"
            );
        }
        FeatureKind::Combine(feature) => {
            ensure!(
                !feature.tools.is_empty() && feature.tools.len() <= 256,
                "Combine needs one to 256 tool bodies"
            );
            for tool in &feature.tools {
                ensure!(valid_name(&tool.name), "Invalid tool name");
                ensure!(
                    tool.transform.is_finite() && tool.transform.determinant().abs() >= 1.0e-12,
                    "Tool transform must be finite and invertible"
                );
                ensure!(!tool.features.is_empty(), "Tool body has no features");
                validate_features(&tool.features, depth + 1, count, ids)?;
            }
        }
        FeatureKind::PushPull(feature) => {
            ensure!(feature.face.is_valid(), "Invalid face reference");
            ensure!(
                distance(feature.distance),
                "Push/pull distance must be nonzero and below 1000 km"
            );
        }
        FeatureKind::Chamfer(feature) => {
            kinds::validate_edges(&feature.edges, "Chamfer")?;
            ensure!(
                is_length(feature.distance) && feature.second_distance.is_none_or(is_length),
                "Chamfer distance must be positive and below 1000 km"
            );
        }
        FeatureKind::Fillet(feature) => feature.validate()?,
        FeatureKind::Shell(feature) => feature.validate()?,
        FeatureKind::Hole(feature) => feature.validate()?,
        FeatureKind::Pattern(feature) => feature.validate()?,
        FeatureKind::Mirror(feature) => feature.validate()?,
        FeatureKind::Plane(feature) => feature.validate()?,
        FeatureKind::BaseBody(feature) => match &feature.body {
            BaseBody::Mesh { mesh } => {
                mesh.validate().context("Invalid base mesh")?;
                ensure!(
                    mesh.faces.len() <= 200_000,
                    "Base meshes are limited to 200,000 faces"
                );
            }
            BaseBody::Step { text } => ensure!(
                !text.is_empty() && text.len() <= MAX_PART_STEP_BYTES,
                "Embedded STEP data must be between 1 byte and 32 MiB"
            ),
        },
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)
}

/// 64-bit FNV-1a, used for stable content stamps.
struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl std::io::Write for Fnv1a {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SketchCurve, SketchPlane};

    fn box_feature() -> FeatureKind {
        FeatureKind::Primitive(PrimitiveFeature {
            shape: PrimitiveShape::Box {
                size: Vec3::new(1.0, 2.0, 3.0),
            },
            placement: Placement::default(),
            operation: FeatureOperation::Join,
        })
    }

    #[test]
    fn stamps_follow_content_and_ignore_names() {
        let mut part = PartData::new(7, "Bracket");
        let empty = part.stamp;
        let id = part.push_feature("Box", box_feature());
        assert_ne!(part.stamp, empty);
        let stamp = part.stamp;
        part.name = "Renamed".into();
        assert_eq!(part.content_hash(), stamp);
        assert!(part.edit_feature(id, |feature| feature.suppressed = true));
        assert_ne!(part.stamp, stamp);
        assert_eq!(part.active_features().count(), 0);
        part.edit_feature(id, |feature| feature.suppressed = false);
        assert_eq!(part.stamp, stamp, "identical content restores the stamp");
        part.evaluated = Some(PartEvaluation::new(stamp, Vec::new()));
        assert!(part.is_evaluated());
        part.rollback = Some(0);
        part.restamp();
        assert!(!part.is_evaluated());
        assert_eq!(part.active_features().count(), 0);
    }

    #[test]
    fn names_and_provenance_never_change_the_stamp() {
        // Review case: renaming a feature or relinking its sketch changed the
        // hash without a restamp, so reopened files regenerated the part.
        let mut part = PartData::new(1, "Part");
        let id = part.push_feature("Box", box_feature());
        let tool = ToolBody {
            name: "Tool".into(),
            transform: Mat4::IDENTITY,
            features: vec![Feature::new(50, "Inner", box_feature())],
        };
        part.features.push(Feature::new(
            40,
            "Join",
            FeatureKind::Combine(CombineFeature {
                operation: FeatureOperation::Join,
                tools: vec![tool],
            }),
        ));
        part.next_feature_id = 100;
        part.restamp();
        let stamp = part.stamp;
        part.features[0].name = "Renamed".into();
        part.features[0].source = Some(77);
        part.name = "Other".into();
        if let FeatureKind::Combine(combine) = &mut part.features[1].kind {
            combine.tools[0].name = "Renamed tool".into();
            combine.tools[0].features[0].name = "Renamed inner".into();
            combine.tools[0].features[0].source = Some(5);
        }
        assert_eq!(part.content_hash(), stamp);
        // Geometry still counts, including inside tools.
        if let FeatureKind::Combine(combine) = &mut part.features[1].kind {
            combine.tools[0].transform = Mat4::from_translation(Vec3::X);
        }
        assert_ne!(part.content_hash(), stamp);
        if let FeatureKind::Combine(combine) = &mut part.features[1].kind {
            combine.tools[0].transform = Mat4::IDENTITY;
        }
        assert_eq!(part.content_hash(), stamp);
        part.edit_feature(id, |feature| feature.suppressed = true);
        assert_ne!(part.stamp, stamp);
    }

    #[test]
    fn features_round_trip_through_tagged_json() {
        let mut part = PartData::new(3, "Housing");
        part.push_feature("Box", box_feature());
        let mut sketch = Sketch::new(SketchPlane::ground());
        sketch.entities.push(
            SketchCurve::Circle {
                center: Vec2::ZERO,
                radius: 0.25,
            }
            .into(),
        );
        part.push_feature(
            "Extrude",
            FeatureKind::Extrude(ExtrudeFeature {
                sketch,
                profiles: vec![Vec2::ZERO],
                distance: 0.5,
                extent: ExtrudeExtent::TwoSides { back_distance: 0.1 },
                flip: false,
                operation: FeatureOperation::Cut,
                on: None,
            }),
        );
        let json = serde_json::to_string(&part).unwrap();
        assert!(json.contains("\"type\":\"extrude\"") && json.contains("\"mode\":\"two_sides\""));
        let back: PartData = serde_json::from_str(&json).unwrap();
        assert_eq!(back, part);
        assert_eq!(back.content_hash(), part.stamp);
        back.validate().unwrap();
    }

    #[test]
    fn validation_rejects_bad_parameters_and_duplicate_ids() {
        let mut part = PartData::new(1, "Part");
        part.push_feature("Box", box_feature());
        part.validate().unwrap();
        let mut bad = part.clone();
        bad.features[0].kind = FeatureKind::Primitive(PrimitiveFeature {
            shape: PrimitiveShape::Box {
                size: Vec3::new(f32::NAN, 1.0, 1.0),
            },
            placement: Placement::default(),
            operation: FeatureOperation::Join,
        });
        assert!(bad.validate().is_err());
        let mut duplicate = part.clone();
        duplicate.features.push(duplicate.features[0].clone());
        assert!(duplicate.validate().is_err());
        let mut rolled = part.clone();
        rolled.rollback = Some(5);
        assert!(rolled.validate().is_err());
        let mut torus = part.clone();
        torus.features[0].kind = FeatureKind::Primitive(PrimitiveFeature {
            shape: PrimitiveShape::Torus {
                major_radius: 0.2,
                minor_radius: 0.5,
            },
            placement: Placement::default(),
            operation: FeatureOperation::Join,
        });
        assert!(torus.validate().is_err());
        let mut deep = part.clone();
        let mut tool = ToolBody {
            name: "Tool".into(),
            transform: Mat4::IDENTITY,
            features: vec![Feature::new(100, "Box", box_feature())],
        };
        for depth in 0..=MAX_TOOL_DEPTH {
            tool = ToolBody {
                name: "Tool".into(),
                transform: Mat4::IDENTITY,
                features: vec![Feature::new(
                    200 + depth as u64,
                    "Join",
                    FeatureKind::Combine(CombineFeature {
                        operation: FeatureOperation::Join,
                        tools: vec![tool],
                    }),
                )],
            };
        }
        deep.features.push(Feature::new(
            50,
            "Join",
            FeatureKind::Combine(CombineFeature {
                operation: FeatureOperation::Join,
                tools: vec![tool],
            }),
        ));
        deep.next_feature_id = 1000;
        assert!(deep.validate().is_err());
    }

    #[test]
    fn nested_tool_features_reserve_ids() {
        let mut part = PartData::new(1, "Part");
        part.features.push(Feature::new(
            1,
            "Join",
            FeatureKind::Combine(CombineFeature {
                operation: FeatureOperation::Join,
                tools: vec![ToolBody {
                    name: "Tool".into(),
                    transform: Mat4::IDENTITY,
                    features: vec![Feature::new(9, "Box", box_feature())],
                }],
            }),
        ));
        assert_eq!(part.allocate_feature_id(), 10);
        assert_eq!(all_features(&part.features).count(), 2);
    }
}
