//! The modifier stack (UX-AUDIT C1): the first section of the Object page
//! for meshes. Collapsed rows carry a value summary; a click expands the
//! row's settings, built from the inspector's own field, switch and segment
//! components. Rows reorder by dragging their grip, the eye hides a
//! modifier in the viewport (⌥-click shows the stack up to that row), and
//! ⋯ holds Apply, Duplicate, Move and Remove. Every change is one undo step;
//! a scrub is one step when it ends.
use super::assets::{Icon, icon};
use super::components::*;
use super::tokens::*;
use crate::app::{Command, Field, Studio};
use crate::edit_tools::menus::EditMenu;
use crate::edit_tools::{ModelCommand, ModelField, Unit};
use crate::theme::Colors;
use glam::Vec2;
use gpui::{
    AnyElement, Bounds, Context, CursorStyle, DispatchPhase, Div, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, SharedString, Window, canvas, div, prelude::*, px, rgb,
};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use supersolid_core::geometry_nodes::{GeometryNodesModifier, GeometryPreset};
use supersolid_core::modifiers::{
    ArrayModifier, BevelLimitMethod, BevelModifier, BooleanModifier, DecimateMode,
    DecimateModifier, DisplaceDirection, DisplaceModifier, LaplacianSmoothModifier, MirrorModifier,
    NoiseTexture, QuadMethod, RemeshModifier, ScrewModifier, SmoothModifier, SolidifyModifier,
    SubdivisionModifier, SubdivisionType, TriangulateModifier, WeldMode, WeldModifier,
    WireframeModifier,
};
use supersolid_core::shader_graph::{SocketType, Value};
use supersolid_core::{
    BevelAffect, BooleanOperation, EvalMode, Modifier, ModifierKind, Scene, Vec3,
};

/// Add-menu sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModifierSection {
    Generate,
    Deform,
    Nodes,
}

impl ModifierSection {
    pub(crate) const ALL: [Self; 3] = [Self::Generate, Self::Deform, Self::Nodes];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Generate => "Generate",
            Self::Deform => "Deform",
            Self::Nodes => "Nodes",
        }
    }
}

/// The modifier types the stack can add.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModifierType {
    Subdivision,
    Mirror,
    Array,
    Bevel,
    Solidify,
    Boolean,
    Screw,
    Wireframe,
    Weld,
    Triangulate,
    Decimate,
    Remesh,
    Displace,
    Smooth,
    LaplacianSmooth,
    /// A geometry nodes modifier with the starter graph.
    GeometryNodes,
    /// A geometry nodes modifier with the scatter preset.
    ScatterOnSurface,
}

impl ModifierType {
    pub(crate) const ALL: [Self; 17] = [
        Self::Subdivision,
        Self::Mirror,
        Self::Array,
        Self::Bevel,
        Self::Solidify,
        Self::Boolean,
        Self::Screw,
        Self::Wireframe,
        Self::Weld,
        Self::Triangulate,
        Self::Decimate,
        Self::Remesh,
        Self::Displace,
        Self::Smooth,
        Self::LaplacianSmooth,
        Self::GeometryNodes,
        Self::ScatterOnSurface,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Subdivision => "Subdivision",
            Self::Mirror => "Mirror",
            Self::Array => "Array",
            Self::Bevel => "Bevel",
            Self::Solidify => "Solidify",
            Self::Boolean => "Boolean",
            Self::Screw => "Screw",
            Self::Wireframe => "Wireframe",
            Self::Weld => "Weld",
            Self::Triangulate => "Triangulate",
            Self::Decimate => "Decimate",
            Self::Remesh => "Remesh",
            Self::Displace => "Displace",
            Self::Smooth => "Smooth",
            Self::LaplacianSmooth => "Laplacian smooth",
            Self::GeometryNodes => "Geometry nodes",
            Self::ScatterOnSurface => "Scatter on surface",
        }
    }

    /// Whether the type adds a geometry nodes modifier.
    pub(crate) fn is_nodes(self) -> bool {
        matches!(self, Self::GeometryNodes | Self::ScatterOnSurface)
    }

    /// The command palette's label ("Add modifier: Mirror").
    pub(crate) fn palette_label(self) -> &'static str {
        match self {
            Self::Subdivision => "Add modifier: Subdivision",
            Self::Mirror => "Add modifier: Mirror",
            Self::Array => "Add modifier: Array",
            Self::Bevel => "Add modifier: Bevel",
            Self::Solidify => "Add modifier: Solidify",
            Self::Boolean => "Add modifier: Boolean",
            Self::Screw => "Add modifier: Screw",
            Self::Wireframe => "Add modifier: Wireframe",
            Self::Weld => "Add modifier: Weld",
            Self::Triangulate => "Add modifier: Triangulate",
            Self::Decimate => "Add modifier: Decimate",
            Self::Remesh => "Add modifier: Remesh",
            Self::Displace => "Add modifier: Displace",
            Self::Smooth => "Add modifier: Smooth",
            Self::LaplacianSmooth => "Add modifier: Laplacian smooth",
            Self::GeometryNodes => "Add modifier: Geometry nodes",
            Self::ScatterOnSurface => "Add modifier: Scatter on surface",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Subdivision => "Smooth the surface by splitting faces",
            Self::Mirror => "Reflect across the object's axes",
            Self::Array => "Repeat copies in a row",
            Self::Bevel => "Round the sharp edges",
            Self::Solidify => "Give a surface thickness",
            Self::Boolean => "Cut, join or intersect with another object",
            Self::Screw => "Sweep around an axis, like a lathe",
            Self::Wireframe => "Turn every edge into a strut",
            Self::Weld => "Merge vertices that touch",
            Self::Triangulate => "Split faces into triangles",
            Self::Decimate => "Reduce the face count",
            Self::Remesh => "Rebuild as an even voxel mesh",
            Self::Displace => "Push vertices with a noise texture",
            Self::Smooth => "Relax vertex positions",
            Self::LaplacianSmooth => "Relax while keeping volume",
            Self::GeometryNodes => "Build or change the mesh with a node graph",
            Self::ScatterOnSurface => "Scatter small copies over the surface with nodes",
        }
    }

    pub(crate) fn icon(self) -> Icon {
        match self {
            Self::Subdivision => Icon::Subdivide,
            Self::Mirror => Icon::Symmetric,
            Self::Array => Icon::Duplicate,
            Self::Bevel => Icon::Bevel,
            Self::Solidify => Icon::Extrude,
            Self::Boolean => Icon::Subtract,
            Self::Screw => Icon::Revolve,
            Self::Wireframe => Icon::ShadingWire,
            Self::Weld => Icon::Join,
            Self::Triangulate => Icon::Triangulate,
            Self::Decimate => Icon::Minus,
            Self::Remesh => Icon::Grid,
            Self::Displace => Icon::Measure,
            Self::Smooth | Self::LaplacianSmooth => Icon::Sphere,
            Self::GeometryNodes | Self::ScatterOnSurface => Icon::Mesh,
        }
    }

    pub(crate) fn section(self) -> ModifierSection {
        match self {
            Self::Displace | Self::Smooth | Self::LaplacianSmooth => ModifierSection::Deform,
            Self::GeometryNodes | Self::ScatterOnSurface => ModifierSection::Nodes,
            _ => ModifierSection::Generate,
        }
    }

    pub(crate) fn of(kind: &ModifierKind) -> Option<Self> {
        Some(match kind {
            ModifierKind::Mirror(_) => Self::Mirror,
            ModifierKind::Array(_) => Self::Array,
            ModifierKind::Subdivision(_) => Self::Subdivision,
            ModifierKind::Solidify(_) => Self::Solidify,
            ModifierKind::Weld(_) => Self::Weld,
            ModifierKind::Displace(_) => Self::Displace,
            ModifierKind::Triangulate(_) => Self::Triangulate,
            ModifierKind::Wireframe(_) => Self::Wireframe,
            ModifierKind::Smooth(_) => Self::Smooth,
            ModifierKind::LaplacianSmooth(_) => Self::LaplacianSmooth,
            ModifierKind::Screw(_) => Self::Screw,
            ModifierKind::Bevel(_) => Self::Bevel,
            ModifierKind::Decimate(_) => Self::Decimate,
            ModifierKind::Remesh(_) => Self::Remesh,
            ModifierKind::Boolean(_) => Self::Boolean,
            ModifierKind::Nodes(_) => Self::GeometryNodes,
            _ => return None,
        })
    }

    /// Settings a new modifier of this type starts with.
    pub(crate) fn default_kind(self) -> ModifierKind {
        match self {
            Self::Subdivision => ModifierKind::Subdivision(SubdivisionModifier::default()),
            Self::Mirror => ModifierKind::Mirror(MirrorModifier::default()),
            Self::Array => ModifierKind::Array(ArrayModifier {
                count: 3,
                ..Default::default()
            }),
            Self::Bevel => ModifierKind::Bevel(bevel_defaults()),
            Self::Solidify => ModifierKind::Solidify(SolidifyModifier {
                thickness: 0.05,
                ..Default::default()
            }),
            Self::Boolean => ModifierKind::Boolean(BooleanModifier::default()),
            Self::Screw => ModifierKind::Screw(ScrewModifier::default()),
            Self::Wireframe => ModifierKind::Wireframe(WireframeModifier::default()),
            Self::Weld => ModifierKind::Weld(WeldModifier::default()),
            Self::Triangulate => ModifierKind::Triangulate(TriangulateModifier::default()),
            Self::Decimate => ModifierKind::Decimate(DecimateModifier::default()),
            Self::Remesh => ModifierKind::Remesh(RemeshModifier::default()),
            Self::Displace => {
                let texture = NoiseTexture::default();
                ModifierKind::Displace(DisplaceModifier {
                    strength: 0.1,
                    texture: Some(NoiseTexture {
                        // Off the lattice the noise is built on, where it is
                        // flat: the primitives' corners all lie on it.
                        offset: Vec3::new(0.37, 0.71, 0.13) * texture.size,
                        ..texture
                    }),
                    ..Default::default()
                })
            }
            Self::Smooth => ModifierKind::Smooth(SmoothModifier::default()),
            Self::LaplacianSmooth => {
                ModifierKind::LaplacianSmooth(LaplacianSmoothModifier::default())
            }
            Self::GeometryNodes => ModifierKind::Nodes(GeometryNodesModifier::from_preset(
                GeometryPreset::Passthrough,
            )),
            Self::ScatterOnSurface => ModifierKind::Nodes(GeometryNodesModifier::from_preset(
                GeometryPreset::ScatterOnSurface,
            )),
        }
    }

    /// Numeric settings shown when the row is expanded, in Tab order.
    pub(crate) fn params(self) -> &'static [ModParam] {
        use ModParam as P;
        match self {
            Self::Subdivision => &[P::SubdivLevels, P::SubdivRender],
            Self::Mirror => &[P::MirrorMerge],
            Self::Array => &[
                P::ArrayCount,
                P::ArrayOffsetX,
                P::ArrayOffsetY,
                P::ArrayOffsetZ,
                P::ArrayMerge,
            ],
            Self::Bevel => &[
                P::BevelWidth,
                P::BevelSegments,
                P::BevelProfile,
                P::BevelAngle,
            ],
            Self::Solidify => &[P::SolidifyThickness, P::SolidifyOffset],
            Self::Boolean => &[],
            Self::Screw => &[
                P::ScrewAngle,
                P::ScrewRise,
                P::ScrewIterations,
                P::ScrewSteps,
            ],
            Self::Wireframe => &[P::WireThickness, P::WireOffset],
            Self::Weld => &[P::WeldDistance],
            Self::Triangulate => &[P::TriangulateMin],
            Self::Decimate => &[P::DecimateRatio, P::DecimateAngle],
            Self::Remesh => &[P::RemeshVoxel, P::RemeshAdaptivity],
            Self::Displace => &[P::DisplaceStrength, P::DisplaceMidlevel, P::DisplaceSize],
            Self::Smooth => &[P::SmoothFactor, P::SmoothIterations],
            Self::LaplacianSmooth => &[P::LaplacianLambda, P::LaplacianIterations],
            // Exposed graph inputs instead (see `node_input_rows`).
            Self::GeometryNodes | Self::ScatterOnSurface => &[],
        }
    }

    /// On/off settings shown as switches.
    pub(crate) fn toggles(self) -> &'static [ModToggle] {
        use ModToggle as T;
        match self {
            Self::Mirror => &[T::MirrorClip, T::MirrorMerge],
            Self::Array => &[T::ArrayMerge],
            Self::Bevel => &[T::BevelClamp, T::BevelVertices, T::BevelByAngle],
            Self::Solidify => &[T::SolidifyEven, T::SolidifyRim, T::SolidifyFlip],
            Self::Boolean => &[T::BooleanHoles],
            Self::Screw => &[T::ScrewMerge],
            Self::Wireframe => &[T::WireEven, T::WireBoundary, T::WireReplace],
            Self::LaplacianSmooth => &[T::LaplacianVolume, T::LaplacianBoundary],
            _ => &[],
        }
    }
}

/// A new Bevel modifier: Blender's angle-limited default with a fine width.
pub(crate) fn bevel_defaults() -> BevelModifier {
    BevelModifier {
        width: 0.02,
        segments: 3,
        limit_method: BevelLimitMethod::Angle,
        angle_limit: 30f32.to_radians(),
        clamp_overlap: true,
        ..Default::default()
    }
}

/// A numeric modifier setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModParam {
    SubdivLevels,
    SubdivRender,
    MirrorMerge,
    ArrayCount,
    ArrayOffsetX,
    ArrayOffsetY,
    ArrayOffsetZ,
    ArrayMerge,
    BevelWidth,
    BevelSegments,
    BevelProfile,
    BevelAngle,
    SolidifyThickness,
    SolidifyOffset,
    ScrewAngle,
    ScrewRise,
    ScrewIterations,
    ScrewSteps,
    WireThickness,
    WireOffset,
    WeldDistance,
    TriangulateMin,
    DecimateRatio,
    DecimateAngle,
    RemeshVoxel,
    RemeshAdaptivity,
    DisplaceStrength,
    DisplaceMidlevel,
    DisplaceSize,
    SmoothFactor,
    SmoothIterations,
    LaplacianLambda,
    LaplacianIterations,
}

impl ModParam {
    pub(crate) fn label(self) -> &'static str {
        use ModParam as P;
        match self {
            P::SubdivLevels => "Levels",
            P::SubdivRender => "Render",
            P::MirrorMerge | P::ArrayMerge | P::WeldDistance => "Distance",
            P::ArrayCount => "Count",
            P::ArrayOffsetX | P::ArrayOffsetY | P::ArrayOffsetZ => "Offset",
            P::BevelWidth => "Width",
            P::BevelSegments => "Segments",
            P::BevelProfile => "Profile",
            P::BevelAngle | P::DecimateAngle => "Angle",
            P::SolidifyThickness | P::WireThickness => "Thickness",
            P::SolidifyOffset | P::WireOffset => "Offset",
            P::ScrewAngle => "Angle",
            P::ScrewRise => "Rise",
            P::ScrewIterations => "Turns",
            P::ScrewSteps => "Steps",
            P::TriangulateMin => "Min sides",
            P::DecimateRatio => "Ratio",
            P::RemeshVoxel => "Voxel size",
            P::RemeshAdaptivity => "Adaptivity",
            P::DisplaceStrength => "Strength",
            P::DisplaceMidlevel => "Midlevel",
            P::DisplaceSize => "Noise size",
            P::SmoothFactor => "Factor",
            P::SmoothIterations | P::LaplacianIterations => "Repeat",
            P::LaplacianLambda => "Lambda",
        }
    }

    /// Element id of the field (unique within one modifier's body).
    pub(crate) fn id(self) -> &'static str {
        use ModParam as P;
        match self {
            P::SubdivLevels => "mod-levels",
            P::SubdivRender => "mod-render-levels",
            P::MirrorMerge => "mod-mirror-merge",
            P::ArrayCount => "mod-array-count",
            P::ArrayOffsetX => "mod-array-x",
            P::ArrayOffsetY => "mod-array-y",
            P::ArrayOffsetZ => "mod-array-z",
            P::ArrayMerge => "mod-array-merge",
            P::BevelWidth => "mod-bevel-width",
            P::BevelSegments => "mod-bevel-segments",
            P::BevelProfile => "mod-bevel-profile",
            P::BevelAngle => "mod-bevel-angle",
            P::SolidifyThickness => "mod-solidify-thickness",
            P::SolidifyOffset => "mod-solidify-offset",
            P::ScrewAngle => "mod-screw-angle",
            P::ScrewRise => "mod-screw-rise",
            P::ScrewIterations => "mod-screw-turns",
            P::ScrewSteps => "mod-screw-steps",
            P::WireThickness => "mod-wire-thickness",
            P::WireOffset => "mod-wire-offset",
            P::WeldDistance => "mod-weld-distance",
            P::TriangulateMin => "mod-tri-min",
            P::DecimateRatio => "mod-decimate-ratio",
            P::DecimateAngle => "mod-decimate-angle",
            P::RemeshVoxel => "mod-remesh-voxel",
            P::RemeshAdaptivity => "mod-remesh-adaptivity",
            P::DisplaceStrength => "mod-displace-strength",
            P::DisplaceMidlevel => "mod-displace-midlevel",
            P::DisplaceSize => "mod-displace-size",
            P::SmoothFactor => "mod-smooth-factor",
            P::SmoothIterations => "mod-smooth-repeat",
            P::LaplacianLambda => "mod-laplacian-lambda",
            P::LaplacianIterations => "mod-laplacian-repeat",
        }
    }

    pub(crate) fn unit(self) -> Unit {
        use ModParam as P;
        match self {
            P::SubdivLevels
            | P::SubdivRender
            | P::ArrayCount
            | P::BevelSegments
            | P::ScrewIterations
            | P::ScrewSteps
            | P::TriangulateMin
            | P::SmoothIterations
            | P::LaplacianIterations => Unit::Count,
            P::MirrorMerge
            | P::ArrayMerge
            | P::BevelWidth
            | P::SolidifyThickness
            | P::ScrewRise
            | P::WireThickness
            | P::WeldDistance
            | P::RemeshVoxel
            | P::DisplaceSize => Unit::Length,
            P::BevelAngle | P::ScrewAngle | P::DecimateAngle => Unit::Angle,
            _ => Unit::Plain,
        }
    }

    /// The unit suffix shown after the label.
    pub(crate) fn suffix(self) -> &'static str {
        match self.unit() {
            Unit::Length => "m",
            Unit::Angle => "°",
            _ => "",
        }
    }

    /// The other fields of the same modifier type, for Tab.
    pub(crate) fn group(self) -> &'static [ModParam] {
        ModifierType::ALL
            .iter()
            .map(|kind| kind.params())
            .find(|params| params.contains(&self))
            .unwrap_or(&[])
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        match self.unit() {
            Unit::Count => (0.1, 0),
            Unit::Length => (0.002, 3),
            Unit::Angle => (0.5, 1),
            Unit::Plain => (0.005, 3),
        }
    }

    pub(crate) fn format(self, value: f32) -> String {
        match self.unit() {
            Unit::Count => format!("{}", value.round() as i64),
            Unit::Length => crate::sketch::overlay::format_length(value),
            Unit::Angle => {
                let text = format!("{value:.1}");
                format!("{}°", text.trim_end_matches('0').trim_end_matches('.'))
            }
            Unit::Plain => format!("{value:.2}"),
        }
    }

    /// `value` limited to what the modifier accepts.
    pub(crate) fn clamp(self, value: f32) -> f32 {
        use ModParam as P;
        match self {
            P::SubdivLevels | P::SubdivRender => value.round().clamp(0., 6.),
            P::ArrayCount => value.round().clamp(1., 1000.),
            P::ArrayOffsetX | P::ArrayOffsetY | P::ArrayOffsetZ => value.clamp(-1.0e3, 1.0e3),
            P::BevelSegments => value.round().clamp(1., 64.),
            P::BevelProfile | P::DecimateRatio | P::RemeshAdaptivity | P::DisplaceMidlevel => {
                value.clamp(0., 1.)
            }
            P::BevelAngle | P::DecimateAngle => value.clamp(0., 180.),
            P::SolidifyOffset | P::WireOffset => value.clamp(-1., 1.),
            P::ScrewAngle => value.clamp(-3600., 3600.),
            P::ScrewIterations => value.round().clamp(1., 64.),
            P::ScrewSteps => value.round().clamp(2., 512.),
            P::TriangulateMin => value.round().clamp(4., 4096.),
            P::SmoothIterations | P::LaplacianIterations => value.round().clamp(0., 200.),
            P::RemeshVoxel => value.clamp(0.001, 100.),
            P::BevelWidth
            | P::SolidifyThickness
            | P::WireThickness
            | P::MirrorMerge
            | P::ArrayMerge
            | P::WeldDistance
            | P::DisplaceSize => value.clamp(0., 1.0e4),
            _ => value.clamp(-1.0e4, 1.0e4),
        }
    }
}

/// An on/off modifier setting, or one of the row's visibility switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModToggle {
    Enabled,
    Viewport,
    Render,
    /// Show the stack up to and including this row in the viewport.
    ShowUpTo,
    MirrorAxis(u8),
    MirrorClip,
    MirrorMerge,
    ArrayMerge,
    BevelClamp,
    BevelVertices,
    BevelByAngle,
    SolidifyEven,
    SolidifyRim,
    SolidifyFlip,
    BooleanHoles,
    ScrewMerge,
    WireEven,
    WireBoundary,
    WireReplace,
    SmoothAxis(u8),
    LaplacianVolume,
    LaplacianBoundary,
}

impl ModToggle {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Enabled => "Enabled",
            Self::Viewport => "Show in viewport",
            Self::Render => "Show in render",
            Self::ShowUpTo => "Show stack up to here",
            Self::MirrorAxis(0) | Self::SmoothAxis(0) => "X",
            Self::MirrorAxis(1) | Self::SmoothAxis(1) => "Y",
            Self::MirrorAxis(_) | Self::SmoothAxis(_) => "Z",
            Self::MirrorClip => "Clipping",
            Self::MirrorMerge | Self::ArrayMerge | Self::ScrewMerge => "Merge",
            Self::BevelClamp => "Clamp overlap",
            Self::BevelVertices => "Vertices only",
            Self::BevelByAngle => "Limit by angle",
            Self::SolidifyEven | Self::WireEven => "Even thickness",
            Self::SolidifyRim => "Fill rim",
            Self::SolidifyFlip => "Flip normals",
            Self::BooleanHoles => "Hole tolerant",
            Self::WireBoundary => "Boundary",
            Self::WireReplace => "Replace original",
            Self::LaplacianVolume => "Preserve volume",
            Self::LaplacianBoundary => "Pin boundary",
        }
    }

    fn id(self) -> SharedString {
        SharedString::from(format!("mod-toggle-{self:?}"))
    }
}

/// A choice among a modifier's modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModChoice {
    SubdivSimple(bool),
    BooleanOp(u8),
    /// The next mesh object as the Boolean's operand.
    BooleanTarget,
    ScrewAxis(u8),
    WeldConnected(bool),
    QuadMethod(u8),
    DecimatePlanar(bool),
    DisplaceDirection(u8),
}

const QUAD_METHODS: [(QuadMethod, &str); 4] = [
    (QuadMethod::Beauty, "Beauty"),
    (QuadMethod::Fixed, "Fixed"),
    (QuadMethod::ShortestDiagonal, "Short"),
    (QuadMethod::LongestDiagonal, "Long"),
];
const BOOLEAN_OPS: [(BooleanOperation, &str); 3] = [
    (BooleanOperation::Difference, "Difference"),
    (BooleanOperation::Union, "Union"),
    (BooleanOperation::Intersect, "Intersect"),
];
const DIRECTIONS: [(DisplaceDirection, &str); 4] = [
    (DisplaceDirection::Normal, "Normal"),
    (DisplaceDirection::X, "X"),
    (DisplaceDirection::Y, "Y"),
    (DisplaceDirection::Z, "Z"),
];
const AXES: [&str; 3] = ["X", "Y", "Z"];

impl ModChoice {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::SubdivSimple(false) => "Catmull-Clark",
            Self::SubdivSimple(true) => "Simple",
            Self::BooleanOp(i) => BOOLEAN_OPS[(i as usize).min(2)].1,
            Self::BooleanTarget => "Next object",
            Self::ScrewAxis(i) => AXES[(i as usize).min(2)],
            Self::WeldConnected(false) => "All",
            Self::WeldConnected(true) => "Connected",
            Self::QuadMethod(i) => QUAD_METHODS[(i as usize).min(3)].1,
            Self::DecimatePlanar(false) => "Collapse",
            Self::DecimatePlanar(true) => "Planar",
            Self::DisplaceDirection(i) => DIRECTIONS[(i as usize).min(3)].1,
        }
    }
}

/// A grip drag reordering the stack.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RowDrag {
    pub object: u64,
    pub from: usize,
    pub start_y: f32,
    pub y: f32,
    pub moved: bool,
}

/// ⌘B in Object mode: the new Bevel modifier's width follows the pointer.
pub(crate) struct WidthDrag {
    pub object: u64,
    pub index: usize,
    /// Pointer at the start and the object's center, window pixels.
    pub start: Vec2,
    pub center: Vec2,
    /// World metres per pixel at the object's depth.
    pub pixel: f32,
    pub width: f32,
    /// The width with the pointer at `start`.
    pub start_width: f32,
    /// The view `start`, `center` and `pixel` belong to. Unset after a typed
    /// width, or no longer the current one after an orbit, the next pointer
    /// move measures again from where it is.
    pub anchor: Option<supersolid_core::Camera>,
    /// The pointer is still coming in from where the drag or a typed width
    /// left it (see [`arrive`]).
    ///
    /// [`arrive`]: crate::transform::arrive
    pub arriving: bool,
    /// The scene before the modifier was added: the one undo step.
    pub before: Box<Scene>,
}

/// Each row's index and bounds from the last layout.
pub(crate) type RowBounds = Rc<RefCell<Vec<(usize, Bounds<Pixels>)>>>;

/// Panel state for the stack: expanded rows, the reorder drag, the recently
/// added types and the ⌘B width drag.
#[derive(Default)]
pub(crate) struct ModifierUi {
    /// Expanded rows as (object, index).
    pub expanded: BTreeSet<(u64, usize)>,
    pub recent: Vec<ModifierType>,
    /// The whole section folded to its header.
    pub folded: bool,
    pub drag: Option<RowDrag>,
    /// Row bounds from the last layout, for the drop position.
    pub rows: RowBounds,
    pub width_drag: Option<WidthDrag>,
}

impl ModifierUi {
    pub(crate) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Where a row dropped at `y` goes, as the gap index (0 to len).
    pub(crate) fn drop_gap(&self, y: f32) -> usize {
        self.rows
            .borrow()
            .iter()
            .filter(|(_, bounds)| f32::from(bounds.center().y) < y)
            .count()
    }

    pub(crate) fn remember(&mut self, kind: ModifierType) {
        self.recent.retain(|k| *k != kind);
        self.recent.insert(0, kind);
        self.recent.truncate(3);
    }
}

/// Final index of a row moved from `from` into gap `gap`.
pub(crate) fn drop_index(from: usize, gap: usize) -> usize {
    if gap > from { gap - 1 } else { gap }
}

/// The settings summary of a collapsed row.
pub(crate) fn summary(modifier: &Modifier, scene: &Scene) -> String {
    let length = crate::sketch::overlay::format_length;
    let plural = |n: u32, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let degrees = |radians: f32| ModParam::BevelAngle.format(radians.to_degrees());
    let axes = |axes: [bool; 3]| -> String {
        let names: Vec<&str> = (0..3).filter(|i| axes[*i]).map(|i| AXES[i]).collect();
        if names.is_empty() {
            "No axis".into()
        } else {
            names.join(" ")
        }
    };
    match &modifier.kind {
        ModifierKind::Subdivision(m) => {
            let mut text = if m.render_levels == m.levels {
                format!("Level {}", m.levels)
            } else {
                format!("Level {}, render {}", m.levels, m.render_levels)
            };
            if m.subdivision_type == SubdivisionType::Simple {
                text.push_str(" · simple");
            }
            text
        }
        ModifierKind::Mirror(m) => {
            let mut text = axes(m.axes);
            if m.clipping {
                text.push_str(" · clip");
            }
            if m.merge {
                text.push_str(" · merge");
            }
            text
        }
        ModifierKind::Array(m) => {
            let o = m.relative_offset;
            format!(
                "{} × · offset {}, {}, {}",
                m.count,
                trim(o.x),
                trim(o.y),
                trim(o.z)
            )
        }
        ModifierKind::Bevel(m) => {
            let mut text = format!(
                "{} · {}",
                length(m.width),
                plural(m.segments, "segment", "segments")
            );
            // The angle limit lives in the row's body; the summary keeps to
            // what fits beside the name.
            if m.affect == BevelAffect::Vertices {
                text.push_str(" · vertices");
            }
            text
        }
        ModifierKind::Solidify(m) => format!(
            "{} · {}",
            length(m.thickness),
            if m.offset <= -0.5 {
                "inward"
            } else if m.offset >= 0.5 {
                "outward"
            } else {
                "centered"
            }
        ),
        ModifierKind::Boolean(m) => {
            let op = BOOLEAN_OPS
                .iter()
                .find(|(op, _)| *op == m.operation)
                .map_or("Difference", |(_, label)| label);
            match m.object.and_then(|id| scene.object(id)) {
                Some(object) => format!("{op} · {}", object.name),
                None => format!("{op} · no object"),
            }
        }
        ModifierKind::Screw(m) => format!(
            "{} · {} · {}",
            degrees(m.angle),
            plural(m.steps, "step", "steps"),
            AXES[m.axis.min(2)]
        ),
        ModifierKind::Wireframe(m) => length(m.thickness),
        ModifierKind::Weld(m) => format!(
            "{} · {}",
            length(m.merge_distance),
            if m.mode == WeldMode::Connected {
                "connected"
            } else {
                "all"
            }
        ),
        ModifierKind::Triangulate(m) => QUAD_METHODS
            .iter()
            .find(|(method, _)| *method == m.quad_method)
            .map_or("Beauty", |(_, label)| label)
            .to_owned(),
        ModifierKind::Decimate(m) => match m.mode {
            DecimateMode::Collapse => format!("Ratio {:.2}", m.ratio),
            DecimateMode::Planar => format!("Planar · {}", degrees(m.angle_limit)),
        },
        ModifierKind::Remesh(m) => format!("Voxel {}", length(m.voxel_size)),
        ModifierKind::Displace(m) => format!(
            "Strength {} · {}",
            trim(m.strength),
            DIRECTIONS
                .iter()
                .find(|(d, _)| *d == m.direction)
                .map_or("normal", |(_, label)| label)
                .to_lowercase()
        ),
        ModifierKind::Smooth(m) => format!(
            "{} · {}",
            trim(m.factor),
            plural(m.iterations, "repeat", "repeats")
        ),
        ModifierKind::LaplacianSmooth(m) => format!(
            "λ {} · {}",
            trim(m.lambda),
            plural(m.iterations, "repeat", "repeats")
        ),
        ModifierKind::Nodes(m) => {
            // The exposed inputs say the most; a bare graph its size.
            let inputs: Vec<String> = m
                .graph
                .inputs
                .iter()
                .take(3)
                .map(|input| format!("{} {}", input.name, input_text(input.ty, input.value)))
                .collect();
            if inputs.is_empty() {
                plural(m.graph.nodes.len() as u32, "node", "nodes")
            } else {
                inputs.join(" · ")
            }
        }
        _ => "Made by a newer version".into(),
    }
}

/// A summary on one line that drops whole " · " parts from the end when
/// space runs short, never cutting one mid-word: each part is a nowrap
/// item in a wrapping row one line tall, so a part that does not fit
/// wraps out of sight.
fn summary_line(text: &str) -> Div {
    const LINE: f32 = 16.;
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .h(px(LINE))
        .overflow_hidden()
        .children(text.split(" · ").enumerate().map(|(index, part)| {
            div()
                .h(px(LINE))
                .flex_shrink_0()
                .whitespace_nowrap()
                .child(if index == 0 {
                    part.to_owned()
                } else {
                    format!("\u{a0}· {part}")
                })
        }))
}

/// An exposed input's value as the modifier row shows it.
pub(crate) fn input_text(ty: SocketType, value: Value) -> String {
    match ty {
        SocketType::Integer => format!("{}", value.float().round() as i64),
        SocketType::Boolean => if value.float() > 0.5 { "on" } else { "off" }.into(),
        SocketType::Vector | SocketType::Color => {
            let [x, y, z] = value.vec3();
            format!("{}, {}, {}", trim(x), trim(y), trim(z))
        }
        _ => {
            let v = value.float();
            if v.abs() >= 100. {
                format!("{v:.0}")
            } else {
                trim(v)
            }
        }
    }
}

fn trim(value: f32) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".into()
    } else {
        text.to_owned()
    }
}

/// Whether a modifier's settings show `param`: some apply only in one mode.
pub(crate) fn param_shown(kind: &ModifierKind, param: ModParam) -> bool {
    match (kind, param) {
        (ModifierKind::Decimate(m), ModParam::DecimateRatio) => m.mode != DecimateMode::Planar,
        (ModifierKind::Decimate(m), ModParam::DecimateAngle) => m.mode == DecimateMode::Planar,
        (ModifierKind::Bevel(m), ModParam::BevelAngle) => {
            m.limit_method == BevelLimitMethod::Angle && m.affect == BevelAffect::Edges
        }
        _ => true,
    }
}

/// Read one numeric setting.
pub(crate) fn param_value(kind: &ModifierKind, param: ModParam) -> Option<f32> {
    use ModParam as P;
    use ModifierKind as K;
    Some(match (kind, param) {
        (K::Subdivision(m), P::SubdivLevels) => m.levels as f32,
        (K::Subdivision(m), P::SubdivRender) => m.render_levels as f32,
        (K::Mirror(m), P::MirrorMerge) => m.merge_distance,
        (K::Array(m), P::ArrayCount) => m.count as f32,
        (K::Array(m), P::ArrayMerge) => m.merge_distance,
        (K::Array(m), P::ArrayOffsetX) => m.relative_offset.x,
        (K::Array(m), P::ArrayOffsetY) => m.relative_offset.y,
        (K::Array(m), P::ArrayOffsetZ) => m.relative_offset.z,
        (K::Bevel(m), P::BevelWidth) => m.width,
        (K::Bevel(m), P::BevelSegments) => m.segments as f32,
        (K::Bevel(m), P::BevelProfile) => m.profile,
        (K::Bevel(m), P::BevelAngle) => m.angle_limit.to_degrees(),
        (K::Solidify(m), P::SolidifyThickness) => m.thickness,
        (K::Solidify(m), P::SolidifyOffset) => m.offset,
        (K::Screw(m), P::ScrewAngle) => m.angle.to_degrees(),
        (K::Screw(m), P::ScrewRise) => m.screw_offset,
        (K::Screw(m), P::ScrewIterations) => m.iterations as f32,
        (K::Screw(m), P::ScrewSteps) => m.steps as f32,
        (K::Wireframe(m), P::WireThickness) => m.thickness,
        (K::Wireframe(m), P::WireOffset) => m.offset,
        (K::Weld(m), P::WeldDistance) => m.merge_distance,
        (K::Triangulate(m), P::TriangulateMin) => m.min_vertices as f32,
        (K::Decimate(m), P::DecimateRatio) => m.ratio,
        (K::Decimate(m), P::DecimateAngle) => m.angle_limit.to_degrees(),
        (K::Remesh(m), P::RemeshVoxel) => m.voxel_size,
        (K::Remesh(m), P::RemeshAdaptivity) => m.adaptivity,
        (K::Displace(m), P::DisplaceStrength) => m.strength,
        (K::Displace(m), P::DisplaceMidlevel) => m.midlevel,
        (K::Displace(m), P::DisplaceSize) => m.texture.as_ref()?.size,
        (K::Smooth(m), P::SmoothFactor) => m.factor,
        (K::Smooth(m), P::SmoothIterations) => m.iterations as f32,
        (K::LaplacianSmooth(m), P::LaplacianLambda) => m.lambda,
        (K::LaplacianSmooth(m), P::LaplacianIterations) => m.iterations as f32,
        _ => return None,
    })
}

/// Write one numeric setting (already clamped). Returns whether it applies
/// to this modifier.
pub(crate) fn set_param(kind: &mut ModifierKind, param: ModParam, value: f32) -> bool {
    use ModParam as P;
    use ModifierKind as K;
    let count = value.round().max(0.) as u32;
    match (kind, param) {
        (K::Subdivision(m), P::SubdivLevels) => m.levels = count,
        (K::Subdivision(m), P::SubdivRender) => m.render_levels = count,
        (K::Mirror(m), P::MirrorMerge) => m.merge_distance = value,
        (K::Array(m), P::ArrayCount) => m.count = count.max(1),
        (K::Array(m), P::ArrayMerge) => m.merge_distance = value,
        (K::Array(m), P::ArrayOffsetX) => m.relative_offset.x = value,
        (K::Array(m), P::ArrayOffsetY) => m.relative_offset.y = value,
        (K::Array(m), P::ArrayOffsetZ) => m.relative_offset.z = value,
        (K::Bevel(m), P::BevelWidth) => m.width = value,
        (K::Bevel(m), P::BevelSegments) => m.segments = count.max(1),
        (K::Bevel(m), P::BevelProfile) => m.profile = value,
        (K::Bevel(m), P::BevelAngle) => m.angle_limit = value.to_radians(),
        (K::Solidify(m), P::SolidifyThickness) => m.thickness = value,
        (K::Solidify(m), P::SolidifyOffset) => m.offset = value,
        (K::Screw(m), P::ScrewAngle) => m.angle = value.to_radians(),
        (K::Screw(m), P::ScrewRise) => m.screw_offset = value,
        (K::Screw(m), P::ScrewIterations) => m.iterations = count.max(1),
        (K::Screw(m), P::ScrewSteps) => {
            m.steps = count.max(2);
            m.render_steps = m.steps;
        }
        (K::Wireframe(m), P::WireThickness) => m.thickness = value.max(1.0e-5),
        (K::Wireframe(m), P::WireOffset) => m.offset = value,
        (K::Weld(m), P::WeldDistance) => m.merge_distance = value,
        (K::Triangulate(m), P::TriangulateMin) => m.min_vertices = count.max(4),
        (K::Decimate(m), P::DecimateRatio) => m.ratio = value,
        (K::Decimate(m), P::DecimateAngle) => m.angle_limit = value.to_radians(),
        (K::Remesh(m), P::RemeshVoxel) => m.voxel_size = value,
        (K::Remesh(m), P::RemeshAdaptivity) => m.adaptivity = value,
        (K::Displace(m), P::DisplaceStrength) => m.strength = value,
        (K::Displace(m), P::DisplaceMidlevel) => m.midlevel = value,
        (K::Displace(m), P::DisplaceSize) => match m.texture.as_mut() {
            Some(texture) => texture.size = value.max(1.0e-4),
            None => return false,
        },
        (K::Smooth(m), P::SmoothFactor) => m.factor = value,
        (K::Smooth(m), P::SmoothIterations) => m.iterations = count,
        (K::LaplacianSmooth(m), P::LaplacianLambda) => m.lambda = value,
        (K::LaplacianSmooth(m), P::LaplacianIterations) => m.iterations = count,
        _ => return false,
    }
    true
}

/// Read one switch.
pub(crate) fn toggle_value(modifier: &Modifier, toggle: ModToggle) -> Option<bool> {
    use ModToggle as T;
    use ModifierKind as K;
    Some(match (&modifier.kind, toggle) {
        (_, T::Enabled) => modifier.enabled,
        (_, T::Viewport) => modifier.show_in_viewport,
        (_, T::Render) => modifier.show_in_render,
        (_, T::ShowUpTo) => return None,
        (K::Mirror(m), T::MirrorAxis(i)) => m.axes[(i as usize).min(2)],
        (K::Mirror(m), T::MirrorClip) => m.clipping,
        (K::Mirror(m), T::MirrorMerge) => m.merge,
        (K::Array(m), T::ArrayMerge) => m.merge,
        (K::Bevel(m), T::BevelClamp) => m.clamp_overlap,
        (K::Bevel(m), T::BevelVertices) => m.affect == BevelAffect::Vertices,
        (K::Bevel(m), T::BevelByAngle) => m.limit_method == BevelLimitMethod::Angle,
        (K::Solidify(m), T::SolidifyEven) => m.even_thickness,
        (K::Solidify(m), T::SolidifyRim) => m.rim_fill,
        (K::Solidify(m), T::SolidifyFlip) => m.flip_normals,
        (K::Boolean(m), T::BooleanHoles) => m.hole_tolerant,
        (K::Screw(m), T::ScrewMerge) => m.merge,
        (K::Wireframe(m), T::WireEven) => m.even_thickness,
        (K::Wireframe(m), T::WireBoundary) => m.use_boundary,
        (K::Wireframe(m), T::WireReplace) => m.replace_original,
        (K::Smooth(m), T::SmoothAxis(i)) => m.axes[(i as usize).min(2)],
        (K::LaplacianSmooth(m), T::LaplacianVolume) => m.preserve_volume,
        (K::LaplacianSmooth(m), T::LaplacianBoundary) => m.preserve_boundary,
        _ => return None,
    })
}

/// Flip one switch. Returns whether it applies.
fn flip_toggle(modifier: &mut Modifier, toggle: ModToggle) -> bool {
    use ModToggle as T;
    use ModifierKind as K;
    match (&mut modifier.kind, toggle) {
        (_, T::Enabled) => modifier.enabled = !modifier.enabled,
        (_, T::Viewport) => modifier.show_in_viewport = !modifier.show_in_viewport,
        (_, T::Render) => modifier.show_in_render = !modifier.show_in_render,
        (K::Mirror(m), T::MirrorAxis(i)) => {
            let i = (i as usize).min(2);
            m.axes[i] = !m.axes[i];
        }
        (K::Mirror(m), T::MirrorClip) => m.clipping = !m.clipping,
        (K::Mirror(m), T::MirrorMerge) => m.merge = !m.merge,
        (K::Array(m), T::ArrayMerge) => m.merge = !m.merge,
        (K::Bevel(m), T::BevelClamp) => m.clamp_overlap = !m.clamp_overlap,
        (K::Bevel(m), T::BevelVertices) => {
            m.affect = if m.affect == BevelAffect::Vertices {
                BevelAffect::Edges
            } else {
                BevelAffect::Vertices
            }
        }
        (K::Bevel(m), T::BevelByAngle) => {
            m.limit_method = if m.limit_method == BevelLimitMethod::Angle {
                BevelLimitMethod::None
            } else {
                BevelLimitMethod::Angle
            }
        }
        (K::Solidify(m), T::SolidifyEven) => m.even_thickness = !m.even_thickness,
        (K::Solidify(m), T::SolidifyRim) => m.rim_fill = !m.rim_fill,
        (K::Solidify(m), T::SolidifyFlip) => m.flip_normals = !m.flip_normals,
        (K::Boolean(m), T::BooleanHoles) => m.hole_tolerant = !m.hole_tolerant,
        (K::Screw(m), T::ScrewMerge) => m.merge = !m.merge,
        (K::Wireframe(m), T::WireEven) => m.even_thickness = !m.even_thickness,
        (K::Wireframe(m), T::WireBoundary) => m.use_boundary = !m.use_boundary,
        (K::Wireframe(m), T::WireReplace) => m.replace_original = !m.replace_original,
        (K::Smooth(m), T::SmoothAxis(i)) => {
            let i = (i as usize).min(2);
            m.axes[i] = !m.axes[i];
        }
        (K::LaplacianSmooth(m), T::LaplacianVolume) => m.preserve_volume = !m.preserve_volume,
        (K::LaplacianSmooth(m), T::LaplacianBoundary) => m.preserve_boundary = !m.preserve_boundary,
        _ => return false,
    }
    true
}

/// Whether `choice` is the current one.
fn choice_active(kind: &ModifierKind, choice: ModChoice) -> bool {
    use ModifierKind as K;
    match (kind, choice) {
        (K::Subdivision(m), ModChoice::SubdivSimple(simple)) => {
            (m.subdivision_type == SubdivisionType::Simple) == simple
        }
        (K::Boolean(m), ModChoice::BooleanOp(i)) => {
            BOOLEAN_OPS[(i as usize).min(2)].0 == m.operation
        }
        (K::Screw(m), ModChoice::ScrewAxis(i)) => m.axis == i as usize,
        (K::Weld(m), ModChoice::WeldConnected(connected)) => {
            (m.mode == WeldMode::Connected) == connected
        }
        (K::Triangulate(m), ModChoice::QuadMethod(i)) => {
            QUAD_METHODS[(i as usize).min(3)].0 == m.quad_method
        }
        (K::Decimate(m), ModChoice::DecimatePlanar(planar)) => {
            (m.mode == DecimateMode::Planar) == planar
        }
        (K::Displace(m), ModChoice::DisplaceDirection(i)) => {
            DIRECTIONS[(i as usize).min(3)].0 == m.direction
        }
        _ => false,
    }
}

/// Apply `choice`. `objects` lists mesh objects a Boolean may target.
fn apply_choice(kind: &mut ModifierKind, choice: ModChoice, objects: &[u64]) -> bool {
    use ModifierKind as K;
    match (kind, choice) {
        (K::Subdivision(m), ModChoice::SubdivSimple(simple)) => {
            m.subdivision_type = if simple {
                SubdivisionType::Simple
            } else {
                SubdivisionType::CatmullClark
            }
        }
        (K::Boolean(m), ModChoice::BooleanOp(i)) => {
            m.operation = BOOLEAN_OPS[(i as usize).min(2)].0
        }
        (K::Boolean(m), ModChoice::BooleanTarget) => {
            if objects.is_empty() {
                return false;
            }
            let next = m
                .object
                .and_then(|current| objects.iter().position(|id| *id == current))
                .map_or(0, |i| (i + 1) % objects.len());
            m.object = Some(objects[next]);
        }
        (K::Screw(m), ModChoice::ScrewAxis(i)) => m.axis = (i as usize).min(2),
        (K::Weld(m), ModChoice::WeldConnected(connected)) => {
            m.mode = if connected {
                WeldMode::Connected
            } else {
                WeldMode::All
            }
        }
        (K::Triangulate(m), ModChoice::QuadMethod(i)) => {
            m.quad_method = QUAD_METHODS[(i as usize).min(3)].0
        }
        (K::Decimate(m), ModChoice::DecimatePlanar(planar)) => {
            m.mode = if planar {
                DecimateMode::Planar
            } else {
                DecimateMode::Collapse
            }
        }
        (K::Displace(m), ModChoice::DisplaceDirection(i)) => {
            m.direction = DIRECTIONS[(i as usize).min(3)].0
        }
        _ => return false,
    }
    true
}

/// Choices shown for a modifier type, as labelled segmented rows.
fn choice_rows(kind: ModifierType) -> Vec<(&'static str, Vec<ModChoice>)> {
    match kind {
        ModifierType::Subdivision => vec![(
            "Method",
            vec![
                ModChoice::SubdivSimple(false),
                ModChoice::SubdivSimple(true),
            ],
        )],
        ModifierType::Boolean => vec![("Operation", (0..3).map(ModChoice::BooleanOp).collect())],
        ModifierType::Screw => vec![("Axis", (0..3).map(ModChoice::ScrewAxis).collect())],
        ModifierType::Weld => vec![(
            "Mode",
            vec![
                ModChoice::WeldConnected(false),
                ModChoice::WeldConnected(true),
            ],
        )],
        ModifierType::Triangulate => vec![("Quads", (0..4).map(ModChoice::QuadMethod).collect())],
        ModifierType::Decimate => vec![(
            "Mode",
            vec![
                ModChoice::DecimatePlanar(false),
                ModChoice::DecimatePlanar(true),
            ],
        )],
        ModifierType::Displace => vec![(
            "Direction",
            (0..4).map(ModChoice::DisplaceDirection).collect(),
        )],
        _ => Vec::new(),
    }
}

/// Mesh objects other than `object` (Boolean operands).
fn operand_candidates(scene: &Scene, object: u64) -> Vec<u64> {
    scene
        .objects
        .iter()
        .filter(|o| o.id != object && o.data.is_editable_mesh())
        .map(|o| o.id)
        .collect()
}

/// The (index, name) after which the stack stops showing in the viewport:
/// some leading rows visible and every row after them hidden.
fn rollback(stack: &[Modifier]) -> Option<usize> {
    let shown = stack
        .iter()
        .take_while(|m| m.enabled && m.show_in_viewport)
        .count();
    (shown > 0 && shown < stack.len() && stack[shown..].iter().all(|m| !m.show_in_viewport))
        .then_some(shown)
}

impl Studio {
    /// The object whose stack the panel edits: the active editable mesh.
    pub(crate) fn modifier_target(&self) -> Option<u64> {
        let id = self.selected?;
        self.scene.object_modifiers(id)?;
        self.scene
            .object(id)
            .filter(|o| o.data.is_editable_mesh())
            .map(|o| o.id)
    }

    /// Change the target's stack as one undo step (a running scrub records
    /// its own step when it ends).
    fn edit_stack(
        &mut self,
        status: impl Into<String>,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Scene, u64) -> anyhow::Result<()>,
    ) -> bool {
        self.end_live_tool(cx);
        let Some(id) = self.modifier_target() else {
            self.status = "Select a mesh object to edit its modifiers".into();
            cx.notify();
            return false;
        };
        let before = self.scene.clone();
        if let Err(error) = edit(&mut self.scene, id) {
            self.scene = before;
            self.status = format!("{error:#}");
            cx.notify();
            return false;
        }
        if self.scene == before {
            cx.notify();
            return false;
        }
        if !self.panels.is_scrubbing() {
            self.history.checkpoint(&before);
        }
        self.mark_edited();
        self.status = status.into();
        self.invalidate(true, cx);
        true
    }

    /// Add `kind` to the end of the stack, expanded. Returns its index.
    pub(crate) fn add_modifier(
        &mut self,
        kind: ModifierType,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let Some(id) = self.modifier_target() else {
            self.status = "Select a mesh object to add a modifier".into();
            cx.notify();
            return None;
        };
        let mut modifier = Modifier::new(kind.default_kind());
        if let ModifierKind::Boolean(boolean) = &mut modifier.kind {
            // Another selected mesh is the natural operand, as in Blender's
            // Ctrl minus; otherwise the panel asks for one.
            boolean.object = self.selected_ids().into_iter().find(|other| {
                *other != id
                    && self
                        .scene
                        .object(*other)
                        .is_some_and(|o| o.data.is_editable_mesh())
            });
        }
        let mut added = None;
        let ok = self.edit_stack(
            format!("Added {} · ⌘Z to undo", kind.label()),
            cx,
            |scene, id| {
                added = Some(scene.add_modifier(id, modifier)?);
                Ok(())
            },
        );
        if ok && let Some(index) = added {
            self.model.modifiers.remember(kind);
            self.model.modifiers.folded = false;
            self.model.modifiers.expanded.insert((id, index));
            if kind == ModifierType::Boolean
                && self
                    .scene
                    .object_modifiers(id)
                    .and_then(|stack| stack.get(index))
                    .is_some_and(
                        |m| matches!(&m.kind, ModifierKind::Boolean(b) if b.object.is_none()),
                    )
            {
                self.status = "Added Boolean · choose the object to combine with".into();
            }
        }
        added.filter(|_| ok)
    }

    /// Scroll the inspector so modifier `index` shows with the start of its
    /// settings, once layout has placed it. A row already in view stays put.
    pub(crate) fn reveal_modifier(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const ABOVE: f32 = 44.;
        const BELOW: f32 = 160.;
        let rows = self.model.modifiers.rows.clone();
        let studio = cx.weak_entity();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                let row = rows
                    .borrow()
                    .iter()
                    .find(|(i, _)| *i == index)
                    .map(|(_, b)| *b);
                let (Some(row), Some(studio)) = (row, studio.upgrade()) else {
                    return;
                };
                let moved = studio.update(cx, |s, _| {
                    let viewport = s.panels.inspector_viewport();
                    let visible = row.top() >= viewport.top()
                        && row.bottom() + px(BELOW) <= viewport.bottom();
                    if visible || viewport.size.height <= px(0.) {
                        return false;
                    }
                    let scrolled = -f32::from(s.panels.inspector_scroll_offset().y);
                    let y = scrolled + f32::from(row.top() - viewport.top()) - ABOVE;
                    s.panels.scroll_inspector_to(y.max(0.));
                    true
                });
                if moved {
                    window.refresh();
                }
            });
        });
    }

    /// ⌘B in Object mode: add a Bevel modifier and drag its width.
    pub(crate) fn add_bevel_modifier(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.modifier_target() else {
            self.status = "Select a mesh object · ⌘B adds a Bevel modifier".into();
            cx.notify();
            return;
        };
        let before = Box::new(self.scene.clone());
        let modifier = Modifier::new(ModifierKind::Bevel(bevel_defaults()));
        let index = match self.scene.add_modifier(id, modifier) {
            Ok(index) => index,
            Err(error) => {
                self.status = format!("{error:#}");
                cx.notify();
                return;
            }
        };
        self.model.modifiers.remember(ModifierType::Bevel);
        self.model.modifiers.folded = false;
        self.model.modifiers.expanded.insert((id, index));
        self.reveal_modifier(index, window, cx);
        let pointer = window.mouse_position();
        // Started from a panel, the way back to the viewport does not count.
        let anchor = self
            .bounds
            .get()
            .contains(&pointer)
            .then_some(self.scene.camera);
        let pointer = Vec2::new(pointer.x.into(), pointer.y.into());
        let (center, pixel) = self.object_screen_scale(id);
        let center = center.unwrap_or(pointer);
        let width = bevel_defaults().width;
        self.model.modifiers.width_drag = Some(WidthDrag {
            object: id,
            index,
            start: pointer,
            center,
            pixel,
            width,
            start_width: width,
            anchor,
            arriving: true,
            before,
        });
        self.status =
            "Bevel modifier · move away from the object to widen it · wheel for segments".into();
        self.invalidate(true, cx);
    }

    /// The object's center on screen and world metres per pixel there.
    fn object_screen_scale(&self, id: u64) -> (Option<Vec2>, f32) {
        let camera = self.scene.camera;
        let bounds = self.bounds.get();
        let world = self.scene.world_transform(id).unwrap_or_default();
        let center = world.transform_point3(glam::Vec3::ZERO);
        let matrix = self.view_projection();
        let screen =
            crate::viewport::project(center, matrix, bounds).map(crate::viewport::mouse_point);
        let depth = if camera.orthographic {
            camera.distance
        } else {
            (-camera.view_matrix().transform_point3(center).z).max(0.001)
        };
        let height = f32::from(bounds.size.height).max(1.);
        let pixel = (camera.fov_y * 0.5).tan() * 2. * depth / height;
        (screen, pixel.max(1.0e-6))
    }

    /// Pointer motion during the ⌘B width drag.
    pub(crate) fn width_drag_moved(&mut self, pointer: Vec2, cx: &mut Context<Self>) {
        let camera = self.scene.camera;
        let Some(drag) = self.model.modifiers.width_drag.as_ref() else {
            return;
        };
        if self.active_field.is_some() {
            // A width is being typed.
            return;
        }
        let moved_view =
            (drag.anchor != Some(camera)).then(|| self.object_screen_scale(drag.object));
        let Some(drag) = self.model.modifiers.width_drag.as_mut() else {
            return;
        };
        if let Some((center, pixel)) = moved_view {
            drag.start = pointer;
            drag.center = center.unwrap_or(pointer);
            drag.pixel = pixel;
            drag.start_width = drag.width;
            drag.anchor = Some(camera);
        }
        drag.arriving =
            crate::transform::arrive(drag.arriving, &mut drag.start, drag.center, pointer);
        let start = drag.start.distance(drag.center);
        let now = pointer.distance(drag.center);
        let width = (drag.start_width + (now - start) * drag.pixel).clamp(0.0005, 1.0e3);
        drag.width = width;
        let (object, index) = (drag.object, drag.index);
        if let Some(stack) = self.scene.object_modifiers_mut(object)
            && let Some(ModifierKind::Bevel(bevel)) = stack.get_mut(index).map(|m| &mut m.kind)
        {
            bevel.width = width;
        }
        self.status = format!(
            "Bevel width {} · wheel for segments · click or {} applies",
            crate::sketch::overlay::format_length(width),
            crate::return_key()
        );
        self.invalidate(true, cx);
    }

    /// Wheel during the width drag steps the segments.
    pub(crate) fn width_drag_segments(&mut self, steps: i32, cx: &mut Context<Self>) {
        let Some(drag) = self.model.modifiers.width_drag.as_ref() else {
            return;
        };
        let (object, index) = (drag.object, drag.index);
        if let Some(stack) = self.scene.object_modifiers_mut(object)
            && let Some(ModifierKind::Bevel(bevel)) = stack.get_mut(index).map(|m| &mut m.kind)
        {
            bevel.segments = (bevel.segments as i32 + steps).clamp(1, 64) as u32;
            self.status = format!("Bevel · {} segments", bevel.segments);
        }
        self.invalidate(true, cx);
    }

    /// Whether modifier `index` of the selected object is the one whose width
    /// follows the pointer.
    pub(crate) fn drags_width_of(&self, index: usize) -> bool {
        self.model
            .modifiers
            .width_drag
            .as_ref()
            .is_some_and(|drag| (Some(drag.object), drag.index) == (self.modifier_target(), index))
    }

    /// End the width drag, keeping the modifier (one undo step) or removing
    /// it.
    pub(crate) fn finish_width_drag(&mut self, cancel: bool, cx: &mut Context<Self>) {
        let Some(drag) = self.model.modifiers.width_drag.take() else {
            return;
        };
        if cancel {
            self.scene = *drag.before;
            self.model
                .modifiers
                .expanded
                .remove(&(drag.object, drag.index));
            self.status = "Bevel modifier cancelled".into();
        } else {
            self.history.checkpoint(&drag.before);
            self.mark_edited();
            self.status = format!(
                "Added Bevel · {} · adjust it in the Modifiers panel",
                crate::sketch::overlay::format_length(drag.width)
            );
        }
        self.invalidate(true, cx);
    }

    pub(crate) fn toggle_modifier(
        &mut self,
        index: usize,
        toggle: ModToggle,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.modifier_target() else {
            return;
        };
        let Some(modifier) = self
            .scene
            .object_modifiers(id)
            .and_then(|stack| stack.get(index))
            .cloned()
        else {
            return;
        };
        if toggle == ModToggle::ShowUpTo {
            let name = modifier.name.clone();
            self.edit_stack(
                format!("Showing the stack up to {name}"),
                cx,
                |scene, id| {
                    let stack = scene.object_modifiers_mut(id).unwrap();
                    for (i, m) in stack.iter_mut().enumerate() {
                        m.show_in_viewport = i <= index;
                        if i <= index {
                            m.enabled = true;
                        }
                    }
                    Ok(())
                },
            );
            return;
        }
        let mut edited = modifier.clone();
        if !flip_toggle(&mut edited, toggle) {
            return;
        }
        let status = match (toggle, toggle_value(&edited, toggle)) {
            (ModToggle::Viewport, Some(false)) => format!("{} hidden in the viewport", edited.name),
            (ModToggle::Viewport, Some(true)) => format!("{} shown in the viewport", edited.name),
            (ModToggle::Render, Some(on)) => format!(
                "{} {} in renders",
                edited.name,
                if on { "shown" } else { "hidden" }
            ),
            (_, Some(on)) => format!(
                "{} · {} {}",
                edited.name,
                toggle.label(),
                if on { "on" } else { "off" }
            ),
            _ => edited.name.clone(),
        };
        self.edit_stack(status, cx, |scene, id| {
            scene.set_modifier(id, index, edited)
        });
    }

    pub(crate) fn choose_modifier(
        &mut self,
        index: usize,
        choice: ModChoice,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.modifier_target() else {
            return;
        };
        let Some(mut modifier) = self
            .scene
            .object_modifiers(id)
            .and_then(|stack| stack.get(index))
            .cloned()
        else {
            return;
        };
        let objects = operand_candidates(&self.scene, id);
        if !apply_choice(&mut modifier.kind, choice, &objects) {
            if choice == ModChoice::BooleanTarget {
                self.status = "Add another mesh object to combine with".into();
                cx.notify();
            }
            return;
        }
        let status = format!("{} · {}", modifier.name, summary(&modifier, &self.scene));
        self.edit_stack(status, cx, |scene, id| {
            scene.set_modifier(id, index, modifier)
        });
    }

    /// Show or hide a row's settings. Returns whether it is now expanded.
    pub(crate) fn expand_modifier(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.modifier_target() else {
            return false;
        };
        let key = (id, index);
        let expanded = !self.model.modifiers.expanded.remove(&key);
        if expanded {
            self.model.modifiers.expanded.insert(key);
        }
        cx.notify();
        expanded
    }

    pub(crate) fn apply_modifier(&mut self, index: usize, cx: &mut Context<Self>) {
        let name = self
            .modifier_target()
            .and_then(|id| {
                self.scene
                    .object_modifiers(id)?
                    .get(index)
                    .map(|m| m.name.clone())
            })
            .unwrap_or_default();
        if self.edit_stack(
            format!("Applied {name} to the mesh · ⌘Z to undo"),
            cx,
            |scene, id| scene.apply_modifier(id, index),
        ) {
            self.forget_rows_from(index);
        }
    }

    pub(crate) fn apply_all_modifiers(&mut self, cx: &mut Context<Self>) {
        if self.edit_stack(
            "Applied the stack to the mesh · ⌘Z to undo",
            cx,
            |scene, id| scene.apply_modifiers(id),
        ) {
            self.forget_rows_from(0);
        }
    }

    pub(crate) fn remove_modifier(&mut self, index: usize, cx: &mut Context<Self>) {
        let name = self
            .modifier_target()
            .and_then(|id| {
                self.scene
                    .object_modifiers(id)?
                    .get(index)
                    .map(|m| m.name.clone())
            })
            .unwrap_or_default();
        if self.edit_stack(
            format!("Removed {name} · ⌘Z to undo"),
            cx,
            |scene, id| scene.remove_modifier(id, index).map(|_| ()),
        ) {
            self.forget_rows_from(index);
        }
    }

    pub(crate) fn duplicate_modifier(&mut self, index: usize, cx: &mut Context<Self>) {
        let mut copied = None;
        if self.edit_stack("Duplicated modifier", cx, |scene, id| {
            let modifier = scene
                .object_modifiers(id)
                .and_then(|stack| stack.get(index))
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Modifier does not exist"))?;
            let last = scene.add_modifier(id, modifier)?;
            scene.move_modifier(id, last, index + 1)?;
            copied = Some(index + 1);
            Ok(())
        }) && let (Some(id), Some(index)) = (self.modifier_target(), copied)
        {
            self.forget_rows_from(index);
            self.model.modifiers.expanded.insert((id, index));
        }
    }

    pub(crate) fn move_modifier(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to {
            return;
        }
        let Some(id) = self.modifier_target() else {
            return;
        };
        let expanded: Vec<usize> = self
            .model
            .modifiers
            .expanded
            .iter()
            .filter(|(object, _)| *object == id)
            .map(|(_, i)| *i)
            .collect();
        if self.edit_stack("Reordered the stack · ⌘Z to undo", cx, |scene, id| {
            scene.move_modifier(id, from, to)
        }) {
            // Expanded rows follow their modifier.
            let len = self.scene.object_modifiers(id).map_or(0, <[_]>::len);
            let mut order: Vec<usize> = (0..len).collect();
            let moved = order.remove(from);
            order.insert(to, moved);
            self.model
                .modifiers
                .expanded
                .retain(|(object, _)| *object != id);
            for (new, old) in order.into_iter().enumerate() {
                if expanded.contains(&old) {
                    self.model.modifiers.expanded.insert((id, new));
                }
            }
        }
    }

    pub(crate) fn copy_modifiers_to_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.modifier_target() else {
            return;
        };
        let stack = self.scene.object_modifiers(id).unwrap_or_default().to_vec();
        let targets: Vec<u64> = self
            .selected_ids()
            .into_iter()
            .filter(|other| *other != id && self.scene.object_modifiers(*other).is_some())
            .collect();
        if targets.is_empty() {
            self.status = "Select other meshes too, then copy the stack to them".into();
            cx.notify();
            return;
        }
        let count = targets.len();
        self.edit_stack(
            format!(
                "Copied the stack to {count} other {}",
                if count == 1 { "object" } else { "objects" }
            ),
            cx,
            |scene, _| {
                for target in targets {
                    let modifiers = stack
                        .iter()
                        .filter(|m| !m.referenced_objects().contains(&target))
                        .cloned()
                        .collect();
                    *scene.object_modifiers_mut(target).unwrap() = modifiers;
                }
                Ok(())
            },
        );
    }

    /// Expanded rows at and after `index` no longer match their modifier.
    fn forget_rows_from(&mut self, index: usize) {
        if let Some(id) = self.selected {
            self.model
                .modifiers
                .expanded
                .retain(|(object, i)| *object != id || *i < index);
        }
    }

    /// Whether Tab may land on this setting now.
    pub(crate) fn modifier_param_shown(&self, index: usize, param: ModParam) -> bool {
        self.modifier_target()
            .and_then(|id| self.scene.object_modifiers(id)?.get(index))
            .is_some_and(|modifier| param_shown(&modifier.kind, param))
    }

    pub(crate) fn modifier_param_value(&self, index: usize, param: ModParam) -> Option<f32> {
        let id = self.modifier_target()?;
        let modifier = self.scene.object_modifiers(id)?.get(index)?;
        param_value(&modifier.kind, param)
    }

    pub(crate) fn set_modifier_param(
        &mut self,
        index: usize,
        param: ModParam,
        value: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.modifier_target() else {
            return;
        };
        let Some(mut modifier) = self
            .scene
            .object_modifiers(id)
            .and_then(|stack| stack.get(index))
            .cloned()
        else {
            return;
        };
        if !set_param(&mut modifier.kind, param, param.clamp(value)) {
            return;
        }
        if self.drags_width_of(index)
            && let ModifierKind::Bevel(bevel) = &modifier.kind
        {
            // Part of adding the modifier, which is one undo step.
            let width = bevel.width;
            if let Err(error) = self.scene.set_modifier(id, index, modifier) {
                self.status = format!("{error:#}");
                cx.notify();
                return;
            }
            if let Some(drag) = self.model.modifiers.width_drag.as_mut() {
                drag.width = width;
                drag.anchor = None;
                drag.arriving = true;
            }
            self.invalidate(true, cx);
            return;
        }
        let status = format!("{} · {}", modifier.name, summary(&modifier, &self.scene));
        self.edit_stack(status, cx, |scene, id| {
            scene.set_modifier(id, index, modifier)
        });
    }

    /// The value of component `component` of exposed input `input` of
    /// geometry nodes modifier `index`.
    pub(crate) fn node_input_value(
        &self,
        index: usize,
        input: usize,
        component: usize,
    ) -> Option<f32> {
        let id = self.modifier_target()?;
        let ModifierKind::Nodes(nodes) = &self.scene.object_modifiers(id)?.get(index)?.kind else {
            return None;
        };
        let input = nodes.graph.inputs.get(input)?;
        Some(match input.ty {
            SocketType::Vector | SocketType::Color => input.value.vec3()[component.min(2)],
            _ => input.value.float(),
        })
    }

    /// Set one component of an exposed input of geometry nodes modifier
    /// `index` (clamped to the input's range).
    pub(crate) fn set_node_input(
        &mut self,
        index: usize,
        input: usize,
        component: usize,
        value: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.modifier_target() else {
            return;
        };
        let Some(mut modifier) = self
            .scene
            .object_modifiers(id)
            .and_then(|stack| stack.get(index))
            .cloned()
        else {
            return;
        };
        let ModifierKind::Nodes(nodes) = &mut modifier.kind else {
            return;
        };
        let Some(current) = nodes.graph.inputs.get(input) else {
            return;
        };
        let value = match current.ty {
            SocketType::Vector | SocketType::Color => {
                let mut v = current.value.vec3();
                v[component.min(2)] = value;
                Value::Vec3(v)
            }
            _ => Value::Float(value),
        };
        if let Err(error) = nodes.graph.set_group_input(input, value) {
            self.status = format!("{error:#}");
            cx.notify();
            return;
        }
        let status = format!("{} · {}", modifier.name, summary(&modifier, &self.scene));
        self.edit_stack(status, cx, |scene, id| {
            scene.set_modifier(id, index, modifier)
        });
    }

    /// Flip a boolean exposed input of geometry nodes modifier `index`.
    pub(crate) fn toggle_node_input(&mut self, index: usize, input: usize, cx: &mut Context<Self>) {
        let on = self
            .node_input_value(index, input, 0)
            .is_some_and(|v| v > 0.5);
        self.set_node_input(index, input, 0, if on { 0. } else { 1. }, cx);
    }

    /// End a grip drag, moving the row to where it was dropped.
    pub(crate) fn finish_modifier_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.model.modifiers.drag.take() else {
            return;
        };
        if drag.moved && Some(drag.object) == self.modifier_target() {
            let to = drop_index(drag.from, self.model.modifiers.drop_gap(drag.y));
            self.move_modifier(drag.from, to, cx);
        }
        cx.notify();
    }
}

/// The section, or `None` when the selection cannot hold modifiers.
pub(crate) fn modifier_section(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    let id = s.modifier_target()?;
    let stack = s.scene.object_modifiers(id)?;
    let ui = &s.model.modifiers;
    let open = !ui.folded;
    let header = row()
        .id("modifiers-header")
        .h(px(H_LG))
        .flex_shrink_0()
        .px(px(SP_3))
        .gap(px(SP_1_5))
        .cursor_pointer()
        .group("modifiers-header")
        // The same 12 px semibold title as every other inspector section.
        .child(
            div()
                .text_size(px(TEXT_MD))
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(t.text))
                .child("Modifiers"),
        )
        .child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_faint))
                .tabular()
                .child(if stack.is_empty() {
                    "None".to_owned()
                } else {
                    format!("{}", stack.len())
                }),
        )
        .child(spacer())
        .child(on_menu(
            button(t, "modifiers-add", "Add", Some(Icon::Plus), Tone::Secondary)
                .h(px(H_SM))
                .px(px(SP_2))
                .tooltip(tip_detail(
                    t,
                    "Add modifier",
                    "Search Subdivision, Mirror, Bevel and more",
                    None,
                )),
            EditMenu::AddModifier,
            cx,
        ))
        .child(on_menu(
            icon_button(t, "modifiers-more", Icon::More, false, H_SM).tooltip(tip(
                t,
                "Stack actions",
                None,
            )),
            EditMenu::Stack,
            cx,
        ))
        .when(!stack.is_empty(), |d| {
            d.child(
                svg_chevron(t, open)
                    .group_hover("modifiers-header", move |d| d.text_color(rgb(t.text))),
            )
        })
        .tooltip(tip(t, if open { "Collapse" } else { "Expand" }, None))
        .on_click(cx.listener(|s, _, _, cx| {
            s.model.modifiers.folded = !s.model.modifiers.folded;
            cx.notify();
        }));
    let mut body = col().px(px(SP_2)).pb(px(SP_2)).gap(px(1.));
    // An empty stack is just its header: "None" and the Add button say all
    // there is, and the Add menu's search explains each modifier.
    let empty = stack.is_empty();
    if !empty {
        let issues = s.scene.modifier_issues(id, EvalMode::Viewport);
        let marker = rollback(stack);
        let drag = ui.drag.filter(|d| d.moved && d.object == id);
        let gap = drag.map(|d| ui.drop_gap(d.y));
        ui.rows.borrow_mut().clear();
        for (index, modifier) in stack.iter().enumerate() {
            if gap == Some(index) && drag.is_some_and(|d| d.from != index && d.from + 1 != index) {
                body = body.child(insertion_line(t));
            }
            if marker == Some(index) {
                body = body.child(rollback_marker(t, &stack[index - 1].name));
            }
            let issue = issues.iter().find(|issue| issue.index == index);
            body = body.child(modifier_row(
                t,
                s,
                id,
                index,
                index == 0,
                modifier,
                issue.map(|i| i.message.as_str()),
                marker.is_some_and(|m| index >= m),
                drag.is_some_and(|d| d.from == index),
                cx,
            ));
        }
        if let (Some(gap), Some(drag)) = (gap, drag)
            && gap == stack.len()
            && drag.from + 1 != gap
        {
            body = body.child(insertion_line(t));
        }
        body = body.child(stack_result(t, s, id));
    }
    Some(
        col()
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(t.hairline))
            .child(header)
            .when(open && !empty, |d| d.child(body))
            .when(ui.drag.is_some(), |d| d.child(drag_capture(cx))),
    )
}

fn svg_chevron(t: Colors, open: bool) -> Div {
    div().flex().text_color(rgb(t.text_faint)).child(
        gpui::svg()
            .path(if open {
                Icon::ChevronDown.path()
            } else {
                Icon::ChevronRight.path()
            })
            .size(px(ICON_SM))
            .text_color(rgb(t.text_faint)),
    )
}

/// Open `menu` from a press on `element`.
fn on_menu<E: InteractiveElement + StatefulInteractiveElement>(
    element: E,
    menu: EditMenu,
    cx: &mut Context<Studio>,
) -> E {
    element.on_click(cx.listener(move |s, _, w, cx| {
        cx.stop_propagation();
        s.execute(Command::Model(ModelCommand::Menu(menu)), w, cx);
    }))
}

fn insertion_line(t: Colors) -> Div {
    div()
        .mx(px(SP_1))
        .h(px(2.))
        .rounded_full()
        .bg(rgb(t.preview))
}

fn rollback_marker(t: Colors, name: &str) -> Div {
    row()
        .h(px(20.))
        .gap(px(SP_1_5))
        .px(px(SP_1))
        .child(div().w(px(10.)).h(px(2.)).rounded_full().bg(rgb(t.accent)))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.accent_text))
                .child(format!("Showing up to {name}")),
        )
        .child(div().flex_1().h(px(2.)).rounded_full().bg(rgb(t.accent)))
}

/// X of the stack line through the type glyphs, from the row's left edge.
const STACK_X: f32 = 2. + 12. + SP_1 + 12. + SP_1 + 10.;

/// The stack line: a 1.5 px rule through the glyph column, from the middle
/// of the first header down to the result row, so the order reads as a flow.
fn stack_line(t: Colors, first: bool) -> Div {
    div()
        .absolute()
        .left(px(STACK_X - 0.75))
        .w(px(1.5))
        .top(px(if first { H_LG * 0.5 } else { 0. }))
        .bottom_0()
        .bg(rgb(t.border))
}

/// One visibility switch in a row header: an icon that dims when off.
#[allow(clippy::too_many_arguments)]
fn row_switch(
    t: Colors,
    id: (&'static str, usize),
    glyph: Icon,
    on: bool,
    label_on: &'static str,
    label_off: &'static str,
    detail: &'static str,
    command: Command,
    cx: &mut Context<Studio>,
) -> gpui::Stateful<Div> {
    button_base(t, id, Tone::Ghost, H_XS)
        .w(px(18.))
        .child(
            icon(glyph, ICON_SM, if on { t.text_muted } else { t.text_faint }).opacity(if on {
                1.
            } else {
                0.45
            }),
        )
        .tooltip(tip_detail(
            t,
            if on { label_on } else { label_off },
            detail,
            None,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, _: &MouseDownEvent, w, cx| {
                cx.stop_propagation();
                s.execute(command, w, cx);
            }),
        )
}

#[allow(clippy::too_many_arguments)]
fn modifier_row(
    t: Colors,
    s: &Studio,
    object: u64,
    index: usize,
    first: bool,
    modifier: &Modifier,
    issue: Option<&str>,
    rolled_back: bool,
    lifted: bool,
    cx: &mut Context<Studio>,
) -> Div {
    let kind = ModifierType::of(&modifier.kind);
    let expanded = s.model.modifiers.expanded.contains(&(object, index));
    let hidden = !modifier.enabled || !modifier.show_in_viewport;
    let i = index as u8;
    let group = SharedString::from(format!("modifier-row-{index}"));
    let glyph_color = match (issue, hidden) {
        (Some(_), _) => t.danger,
        (None, true) => t.text_faint,
        (None, false) => t.text_muted,
    };
    let glyph = div()
        .size(px(20.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(R_SM))
        .bg(rgb(if expanded { t.surface } else { t.raised }))
        .border_1()
        .border_color(rgb(if issue.is_some() { t.danger } else { t.border }))
        .child(match (issue, kind) {
            (Some(_), _) | (None, None) => icon(Icon::Error, ICON_SM, t.danger),
            (None, Some(kind)) => icon(kind.icon(), ICON_SM, glyph_color),
        });
    let summary_text = match issue {
        Some(message) => message.to_owned(),
        None if !modifier.enabled => format!("Off · {}", summary(modifier, &s.scene)),
        None if hidden => format!("Hidden · {}", summary(modifier, &s.scene)),
        None => summary(modifier, &s.scene),
    };
    let rows = s.model.modifiers.rows.clone();
    let grip = div()
        .id(("modifier-grip", index))
        .w(px(12.))
        .h(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor(CursorStyle::OpenHand)
        .opacity(if lifted { 1. } else { 0.55 })
        .group_hover(group.clone(), |d| d.opacity(1.))
        .child(icon(Icon::Grip, ICON_SM, t.text_faint))
        .tooltip(tip_detail(
            t,
            "Drag to reorder",
            "The stack runs top to bottom · ⌥↑ ⌥↓ in the stack",
            None,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let y = f32::from(event.position.y);
                s.model.modifiers.drag = Some(RowDrag {
                    object,
                    from: index,
                    start_y: y,
                    y,
                    moved: false,
                });
                cx.notify();
            }),
        );
    let enabled = row_switch(
        t,
        ("modifier-enabled", index),
        Icon::Power,
        modifier.enabled,
        "Turn off",
        "Turn on",
        "Off skips this modifier everywhere",
        Command::Model(ModelCommand::ModifierToggle(i, ModToggle::Enabled)),
        cx,
    );
    let viewport_on = modifier.show_in_viewport && modifier.enabled;
    let viewport = button_base(t, ("modifier-eye", index), Tone::Ghost, H_XS)
        .w(px(18.))
        .child(
            icon(
                Icon::Monitor,
                ICON_SM,
                if viewport_on {
                    t.text_muted
                } else {
                    t.text_faint
                },
            )
            .opacity(if viewport_on { 1. } else { 0.45 }),
        )
        .tooltip(tip_detail(
            t,
            if modifier.show_in_viewport {
                "Hide in viewport"
            } else {
                "Show in viewport"
            },
            "⌥-click shows the stack up to this modifier",
            None,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, event: &MouseDownEvent, w, cx| {
                cx.stop_propagation();
                let toggle = if event.modifiers.alt {
                    ModToggle::ShowUpTo
                } else {
                    ModToggle::Viewport
                };
                s.execute(
                    Command::Model(ModelCommand::ModifierToggle(i, toggle)),
                    w,
                    cx,
                );
            }),
        );
    let render = row_switch(
        t,
        ("modifier-render", index),
        Icon::Camera,
        modifier.show_in_render && modifier.enabled,
        "Hide in render",
        "Show in render",
        "Renders and exports use the render setting",
        Command::Model(ModelCommand::ModifierToggle(i, ModToggle::Render)),
        cx,
    );
    let more = on_menu(
        icon_button(t, ("modifier-more", index), Icon::More, false, H_XS)
            .w(px(18.))
            .tooltip(tip(t, "Apply, duplicate, move or remove", None)),
        EditMenu::ModifierRow(i),
        cx,
    );
    let header = row()
        .id(("modifier-head", index))
        .relative()
        .h(px(H_LG))
        .pl(px(2.))
        .pr(px(2.))
        .gap(px(SP_1))
        .rounded(px(R_SM))
        .cursor_pointer()
        .hover(move |d| d.bg(rgb(t.control_hover)))
        .child(grip)
        .child(svg_chevron(t, expanded))
        .child(glyph)
        .child(
            div()
                .ml(px(2.))
                .flex_shrink_0()
                .min_w(px(0.))
                .max_w(px(140.))
                .truncate()
                .font_weight(WEIGHT_MEDIUM)
                .text_color(rgb(if hidden { t.text_faint } else { t.text }))
                .child(modifier.name.clone()),
        )
        .child(
            summary_line(&summary_text)
                .flex_1()
                .min_w(px(0.))
                .text_size(px(TEXT_SM))
                .tabular()
                .text_color(rgb(if issue.is_some() {
                    t.danger
                } else {
                    t.text_faint
                })),
        )
        .child(
            row()
                .flex_shrink_0()
                .child(enabled)
                .child(viewport)
                .child(render)
                .child(more),
        )
        .child(
            canvas(
                move |bounds, _, _| rows.borrow_mut().push((index, bounds)),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .on_click(cx.listener(move |s, _, w, cx| {
            s.execute(Command::Model(ModelCommand::ExpandModifier(i)), w, cx);
        }));
    let mut card = col()
        .relative()
        .rounded(px(R_SM))
        .group(group)
        .when(rolled_back, |d| d.opacity(0.5))
        .when(lifted, |d| {
            d.bg(rgb(t.overlay))
                .border_1()
                .border_color(rgb(t.border))
                .shadow(elevation(t, 2))
        })
        .when(expanded && !lifted, |d| d.bg(rgb(t.raised)))
        .when(!lifted, |d| d.child(stack_line(t, first)))
        .child(header);
    if expanded && let Some(kind) = kind {
        card = card.child(modifier_body(
            t, s, object, index, kind, modifier, issue, cx,
        ));
    }
    card
}

/// The end of the stack line: what the stack produces.
fn stack_result(t: Colors, s: &Studio, object: u64) -> Div {
    let faces = s
        .scene
        .mesh_instance(object)
        .map(|instance| instance.mesh.faces.len())
        .unwrap_or(0);
    row()
        .relative()
        .h(px(24.))
        .pl(px(STACK_X - 4.))
        .gap(px(SP_2))
        .text_size(px(TEXT_SM))
        .child(
            div()
                .absolute()
                .left(px(STACK_X - 0.75))
                .top_0()
                .h(px(12.))
                .w(px(1.5))
                .bg(rgb(t.border)),
        )
        .child(
            div()
                .size(px(8.))
                .flex_shrink_0()
                .rounded_full()
                .border_1()
                .border_color(rgb(t.text_faint))
                .bg(rgb(t.surface)),
        )
        .child(
            div()
                .ml(px(SP_2 + 2.))
                .text_color(rgb(t.text_muted))
                .child("Result"),
        )
        .child(div().text_color(rgb(t.text_faint)).tabular().child(format!(
            "{} {}",
            group_digits(faces),
            if faces == 1 { "face" } else { "faces" }
        )))
}

use crate::ui::format::count as group_digits;

#[allow(clippy::too_many_arguments)]
fn modifier_body(
    t: Colors,
    s: &Studio,
    object: u64,
    index: usize,
    kind: ModifierType,
    modifier: &Modifier,
    issue: Option<&str>,
    cx: &mut Context<Studio>,
) -> gpui::Stateful<Div> {
    let i = index as u8;
    // The body sits right of the stack line, under the row's name.
    let mut body = col()
        .id(("modifier-body", index))
        .pl(px(STACK_X + SP_3))
        .pr(px(SP_1))
        .pb(px(SP_2))
        .gap(px(2.));
    if let Some(message) = issue {
        body = body.child(
            row()
                .gap(px(SP_1_5))
                .py(px(SP_1))
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.danger))
                .child(icon(Icon::Error, ICON_SM, t.danger))
                .child(div().flex_1().min_w(px(0.)).child(message.to_owned())),
        );
    }
    for (label, choices) in choice_rows(kind) {
        let mut seg = segmented(t).flex_1();
        for choice in choices {
            let active = choice_active(&modifier.kind, choice);
            seg = seg.child(on_command(
                segment(
                    t,
                    SharedString::from(format!("mod-choice-{choice:?}")),
                    active,
                    H_XS,
                )
                .flex_1()
                .text_size(px(TEXT_SM))
                .child(choice.label()),
                Command::Model(ModelCommand::ModifierChoice(i, choice)),
                cx,
            ));
        }
        body = body.child(property_row(t, label, seg));
    }
    if kind == ModifierType::Boolean {
        let name = match &modifier.kind {
            ModifierKind::Boolean(b) => b
                .object
                .and_then(|id| s.scene.object(id))
                .map(|o| o.name.clone()),
            _ => None,
        };
        let missing = name.is_none();
        body = body.child(property_row(
            t,
            "Object",
            row()
                .flex_1()
                .gap(px(SP_1))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_color(rgb(if missing { t.danger } else { t.text }))
                        .child(name.unwrap_or_else(|| "Needs a target object".into())),
                )
                .child(command_button(
                    t,
                    "mod-boolean-next",
                    if missing { "Choose" } else { "Next" },
                    None,
                    Command::Model(ModelCommand::ModifierChoice(i, ModChoice::BooleanTarget)),
                    Tone::Secondary,
                    cx,
                )),
        ));
    }
    if kind == ModifierType::Mirror || kind == ModifierType::Smooth {
        let mut seg = segmented(t).flex_1();
        for axis in 0..3u8 {
            let toggle = if kind == ModifierType::Mirror {
                ModToggle::MirrorAxis(axis)
            } else {
                ModToggle::SmoothAxis(axis)
            };
            let on = toggle_value(modifier, toggle).unwrap_or(false);
            seg = seg.child(on_command(
                segment(t, SharedString::from(format!("mod-axis-{axis}")), on, H_XS)
                    .flex_1()
                    .text_size(px(TEXT_SM))
                    .child(
                        row()
                            .gap(px(SP_1))
                            .child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(rgb(t.axis[axis as usize])),
                            )
                            .child(toggle.label()),
                    ),
                Command::Model(ModelCommand::ModifierToggle(i, toggle)),
                cx,
            ));
        }
        body = body.child(property_row(t, "Axes", seg));
    }
    let params = kind.params();
    let offsets = [
        ModParam::ArrayOffsetX,
        ModParam::ArrayOffsetY,
        ModParam::ArrayOffsetZ,
    ];
    for param in params {
        match param {
            param if !param_shown(&modifier.kind, *param) => continue,
            ModParam::ArrayOffsetY | ModParam::ArrayOffsetZ => continue,
            ModParam::ArrayOffsetX => {
                body = body.child(vector_row(
                    t,
                    s,
                    "Offset",
                    "×",
                    "mod-array-offset",
                    move |axis| Field::Model(ModelField::Modifier(i, offsets[axis])),
                    [
                        "Offset X, in object widths",
                        "Offset Y, in object widths",
                        "Offset Z, in object widths",
                    ],
                    false,
                    cx,
                ));
            }
            _ => {
                body = body.child(numeric_row(
                    t,
                    s,
                    param.id(),
                    param.label(),
                    param.suffix(),
                    Field::Model(ModelField::Modifier(i, *param)),
                    cx,
                ));
            }
        }
    }
    if let ModifierKind::Nodes(nodes) = &modifier.kind {
        body = node_input_rows(t, s, i, nodes, body, cx);
    }
    for toggle in kind.toggles() {
        let on = toggle_value(modifier, *toggle).unwrap_or(false);
        body = body.child(switch_row(
            t,
            toggle.id(),
            toggle.label(),
            None,
            on,
            Command::Model(ModelCommand::ModifierToggle(i, *toggle)),
            cx,
        ));
    }
    let _ = object;
    if kind.is_nodes() {
        body = body.child(
            row().pt(px(SP_1)).child(
                on_command(
                    button(t, "mod-edit-graph", "Edit graph", None, Tone::Secondary).flex_1(),
                    Command::Model(ModelCommand::EditNodeGraph(i)),
                    cx,
                )
                .tooltip(tip_detail(
                    t,
                    "Edit graph",
                    "Open the node graph in the Nodes tab",
                    None,
                )),
            ),
        );
    }
    body.child(
        row()
            .pt(px(SP_1))
            .gap(px(SP_1))
            .child(spacer())
            .child(command_button(
                t,
                "mod-remove",
                "Remove",
                Some(Icon::Delete),
                Command::Model(ModelCommand::RemoveModifier(i)),
                Tone::Ghost,
                cx,
            ))
            .child(
                on_command(
                    button(t, "mod-apply", "Apply", Some(Icon::Check), Tone::Secondary),
                    Command::Model(ModelCommand::ApplyModifier(i)),
                    cx,
                )
                .tooltip(tip_detail(
                    t,
                    "Apply",
                    "Bake this modifier into the mesh",
                    None,
                )),
            ),
    )
}

/// The graph's exposed inputs as fields, in the order the graph lists
/// them: numbers scrub or take typing, vectors show three axes, booleans a
/// switch.
fn node_input_rows(
    t: Colors,
    s: &Studio,
    i: u8,
    nodes: &GeometryNodesModifier,
    mut body: gpui::Stateful<Div>,
    cx: &mut Context<Studio>,
) -> gpui::Stateful<Div> {
    if nodes.graph.inputs.is_empty() {
        return body.child(
            div()
                .py(px(SP_1))
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_faint))
                .child("Expose a node input in the graph to set it here"),
        );
    }
    for (slot, input) in nodes.graph.inputs.iter().enumerate() {
        let field = |component: usize| {
            Field::Model(ModelField::NodeInput {
                modifier: i,
                input: slot as u8,
                component: component as u8,
                integer: input.ty == SocketType::Integer,
            })
        };
        let id =
            |component: usize| SharedString::from(format!("mod-node-input-{slot}-{component}"));
        let value = match input.ty {
            SocketType::Boolean => {
                let on = input.value.float() > 0.5;
                switch(t, on)
                    .id(id(0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        s.execute(
                            Command::Model(ModelCommand::NodeInputToggle(i, slot as u8)),
                            w,
                            cx,
                        );
                    }))
                    .into_any_element()
            }
            SocketType::Vector | SocketType::Color => row()
                .flex_1()
                .min_w(px(0.))
                .gap(px(SP_1))
                .children((0..3).map(|axis| {
                    numeric_field(t, s, id(axis), field(axis), FieldMark::Axis(axis), "", cx)
                        .flex_1()
                        .flex_basis(px(0.))
                }))
                .into_any_element(),
            _ => numeric_field(t, s, id(0), field(0), FieldMark::None, "", cx)
                .flex_1()
                .min_w(px(0.))
                .into_any_element(),
        };
        body = body.child(property_row(t, input.name.clone(), value));
    }
    body
}

/// Window-wide capture while a row is dragged, so the drop works anywhere.
fn drag_capture(cx: &mut Context<Studio>) -> impl IntoElement {
    let on_move = cx.listener(|s, event: &MouseMoveEvent, _, cx| {
        if let Some(drag) = s.model.modifiers.drag.as_mut() {
            if event.pressed_button != Some(MouseButton::Left) {
                s.finish_modifier_drag(cx);
                return;
            }
            let y = f32::from(event.position.y);
            drag.y = y;
            if (y - drag.start_y).abs() > 3. {
                drag.moved = true;
            }
            cx.notify();
        }
    });
    let on_up = cx.listener(|s, _: &MouseUpEvent, _, cx| {
        s.finish_modifier_drag(cx);
    });
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    on_move(event, window, cx);
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    on_up(event, window, cx);
                }
            });
        },
    )
    .absolute()
    .size_full()
}

/// Unused rows the drag-capture element never needs.
#[allow(dead_code)]
fn _assert_any(_: AnyElement) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_studio::Fixture;
    use supersolid_core::{Mesh, Primitive};

    #[gpui::test]
    fn tab_stays_on_the_settings_the_modifier_shows(cx: &mut gpui::TestAppContext) {
        let mut f = Fixture::new(cx);
        let field = |param| Field::Model(ModelField::Modifier(0, param));
        let object = f.objects[0];
        let angle = |f: &Fixture| {
            f.read(|s| {
                let modifier = &s.scene.object_modifiers(object).unwrap()[0];
                param_value(&modifier.kind, ModParam::DecimateAngle).unwrap()
            })
        };
        f.update(|s, window, cx| {
            s.add_modifier(ModifierType::Decimate, cx).unwrap();
            s.begin_field(field(ModParam::DecimateRatio), window, cx);
        });
        let before = angle(&f);
        f.cx.simulate_keystrokes("tab");
        assert!(f.read(|s| s.field_is_active(field(ModParam::DecimateRatio))));
        f.cx.simulate_keystrokes("0 . 5 enter");
        assert_eq!(angle(&f), before);
        f.read(|s| {
            let value = s.modifier_param_value(0, ModParam::DecimateRatio);
            assert_eq!(value, Some(0.5));
            assert!(!s.modifier_param_shown(0, ModParam::DecimateAngle));
        });
    }

    #[test]
    fn every_type_round_trips_through_its_kind_and_params() {
        for kind in ModifierType::ALL {
            let mut modifier = Modifier::new(kind.default_kind());
            // Both node presets are one geometry nodes modifier.
            let of = if kind.is_nodes() {
                ModifierType::GeometryNodes
            } else {
                kind
            };
            assert_eq!(ModifierType::of(&modifier.kind), Some(of));
            modifier.validate().unwrap();
            // Settings hidden in one mode show in another.
            assert!(
                kind.params()
                    .iter()
                    .any(|param| param_shown(&modifier.kind, *param))
                    || kind.params().is_empty()
            );
            for param in kind.params() {
                let value = param_value(&modifier.kind, *param).unwrap();
                assert!(set_param(&mut modifier.kind, *param, param.clamp(value)));
                assert_eq!(param.group(), kind.params());
            }
            for toggle in kind.toggles() {
                let on = toggle_value(&modifier, *toggle).unwrap();
                assert!(flip_toggle(&mut modifier, *toggle));
                assert_eq!(toggle_value(&modifier, *toggle), Some(!on));
            }
            assert!(!summary(&modifier, &Scene::empty()).is_empty());
        }
    }

    #[test]
    fn a_new_displace_moves_the_primitives() {
        for primitive in [Primitive::Cube, Primitive::Plane] {
            let base = Mesh::primitive(primitive);
            let modifier = Modifier::new(ModifierType::Displace.default_kind());
            let moved = modifier.apply(&base, &Default::default()).unwrap();
            let most = moved
                .positions
                .iter()
                .zip(&base.positions)
                .map(|(p, q)| p.distance(*q))
                .fold(0., f32::max);
            assert!(most > 0.005, "{primitive:?} moved {most}");
        }
    }

    #[test]
    fn scatter_rows_summarise_the_exposed_inputs() {
        let modifier = Modifier::new(ModifierType::ScatterOnSurface.default_kind());
        let text = summary(&modifier, &Scene::empty());
        assert!(text.starts_with("Density "), "{text}");
        assert!(text.contains("Seed 0"), "{text}");
        let empty = Modifier::new(ModifierType::GeometryNodes.default_kind());
        assert_eq!(summary(&empty, &Scene::empty()), "2 nodes");
        assert_eq!(input_text(SocketType::Boolean, Value::Float(1.)), "on");
        assert_eq!(input_text(SocketType::Integer, Value::Float(2.6)), "3");
    }

    #[test]
    fn drop_positions_and_rollback_marker() {
        assert_eq!(drop_index(0, 3), 2);
        assert_eq!(drop_index(2, 0), 0);
        assert_eq!(drop_index(1, 1), 1);
        let mut stack: Vec<Modifier> = [
            ModifierType::Subdivision,
            ModifierType::Mirror,
            ModifierType::Bevel,
        ]
        .into_iter()
        .map(|kind| Modifier::new(kind.default_kind()))
        .collect();
        assert_eq!(rollback(&stack), None);
        stack[2].show_in_viewport = false;
        assert_eq!(rollback(&stack), Some(2));
        stack[1].show_in_viewport = false;
        assert_eq!(rollback(&stack), Some(1));
        stack[0].show_in_viewport = false;
        assert_eq!(rollback(&stack), None);
    }

    #[test]
    fn summaries_read_like_the_spec() {
        let scene = Scene::empty();
        let subdivision = Modifier::new(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            render_levels: 3,
            ..Default::default()
        }));
        assert_eq!(summary(&subdivision, &scene), "Level 2, render 3");
        let bevel = Modifier::new(ModifierKind::Bevel(BevelModifier {
            width: 0.08,
            segments: 3,
            limit_method: BevelLimitMethod::None,
            ..Default::default()
        }));
        assert_eq!(summary(&bevel, &scene), "0.08 m · 3 segments");
        let mirror = Modifier::new(ModifierKind::Mirror(MirrorModifier {
            clipping: true,
            merge: false,
            ..Default::default()
        }));
        assert_eq!(summary(&mirror, &scene), "X · clip");
    }
}
