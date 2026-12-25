//! Interactive edit tools. Each one previews live (the scene holds the
//! result while values change, or an overlay shows where a loop cut or knife
//! cut will go), takes values from the pointer, the wheel, typing and the HUD,
//! and commits as one undo step. The last finished tool stays adjustable in
//! the adjust-last-operation panel, re-running from the scene before it.
use super::cage::sorted;
use super::{ModelInfo, ToolToggle, Unit, model_info};
use crate::app::{EditMode, Field, Studio};
use crate::ui::assets::Icon;
use glam::{Mat4, Vec2, Vec3};
use gpui::{Context, KeyDownEvent, MouseButton, Window};
use std::collections::BTreeSet;
use supersolid_core::{
    BevelAffect, BevelOptions, BridgeOptions, Camera, InsetOptions, KnifeOptions, LoopCutOptions,
    Mesh, MeshElement, MeshSelection, MeshTopology, Scene, ScrewOptions, SpinOptions,
};

/// The interactive edit tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    LoopCut,
    Knife,
    Bevel,
    Bridge,
    Inset,
    ExtrudeIndividual,
    Spin,
    Screw,
}

impl ToolKind {
    pub(crate) const ALL: [Self; 8] = [
        Self::LoopCut,
        Self::Knife,
        Self::Bevel,
        Self::Bridge,
        Self::Inset,
        Self::ExtrudeIndividual,
        Self::Spin,
        Self::Screw,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::LoopCut => "Loop cut",
            Self::Knife => "Knife",
            Self::Bevel => "Bevel",
            Self::Bridge => "Bridge loops",
            Self::Inset => "Inset",
            Self::ExtrudeIndividual => "Extrude individual",
            Self::Spin => "Spin",
            Self::Screw => "Screw",
        }
    }

    pub(crate) fn info(self) -> ModelInfo {
        use crate::platform_shortcut as keys;
        match self {
            Self::LoopCut => model_info("Loop cut")
                .key(keys("⌘ R", "Ctrl+R"))
                .palette("Loop cut and slide")
                .detail("Hover an edge ring, scroll for more cuts, click to slide"),
            Self::Knife => model_info("Knife")
                .key("K")
                .palette("Knife cut")
                .detail(keys(
                    "Click points across faces, Return cuts",
                    "Click points across faces, Enter cuts",
                )),
            Self::Bevel => model_info("Bevel")
                .key(keys("⌘ B", "Ctrl+B"))
                .palette("Bevel edges or vertices")
                .detail("Drag for width, scroll for segments"),
            Self::Bridge => model_info("Bridge")
                .palette("Bridge edge loops")
                .detail("Connect two selected edge loops with faces"),
            Self::Inset => model_info("Inset")
                .palette("Inset faces with options")
                .detail("Individual, even and depth options"),
            Self::ExtrudeIndividual => model_info("Extrude each")
                .palette("Extrude individual faces")
                .detail("Push every face out along its own normal"),
            Self::Spin => model_info("Spin")
                .palette("Spin selection")
                .detail("Sweep the selection around the view axis"),
            Self::Screw => model_info("Screw")
                .palette("Screw selection")
                .detail("Sweep the selection into a helix"),
        }
    }

    pub(crate) fn icon(self) -> Icon {
        match self {
            Self::LoopCut => Icon::Edge,
            Self::Knife => Icon::DrawTrim,
            Self::Bevel => Icon::Bevel,
            Self::Bridge => Icon::Join,
            Self::Inset => Icon::Inset,
            Self::ExtrudeIndividual => Icon::Extrude,
            Self::Spin => Icon::Revolve,
            Self::Screw => Icon::CurveArc,
        }
    }

    /// HUD and panel fields, in Tab order.
    pub(crate) fn params(self) -> &'static [ToolParam] {
        use ToolParam as P;
        match self {
            Self::LoopCut => &[P::Cuts, P::Slide, P::Smoothness],
            Self::Knife => &[],
            Self::Bevel => &[P::Width, P::Segments, P::Profile],
            Self::Bridge => &[P::BridgeCuts, P::Twist],
            Self::Inset => &[P::Thickness, P::Depth],
            Self::ExtrudeIndividual => &[P::Distance],
            Self::Spin => &[P::SpinAngle, P::SpinSteps],
            Self::Screw => &[P::ScrewTurns, P::ScrewOffset, P::ScrewSteps],
        }
    }

    /// Option toggles, in HUD order.
    pub(crate) fn toggles(self) -> &'static [ToolToggle] {
        use ToolToggle as T;
        match self {
            Self::LoopCut => &[T::Even, T::Flip],
            Self::Knife => &[T::Snap, T::AngleSnap, T::CutThrough],
            Self::Bevel => &[T::Clamp, T::Vertices],
            Self::Bridge => &[T::Merge, T::Reverse],
            Self::Inset => &[T::Individual, T::Even, T::Outset],
            Self::ExtrudeIndividual | Self::Spin | Self::Screw => &[],
        }
    }

    /// The value the tool starts with; see [`ActiveTool::primary`].
    fn primary(self) -> Option<ToolParam> {
        self.params().first().copied()
    }
}

/// Numeric values of the tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolParam {
    Cuts,
    Slide,
    Smoothness,
    Width,
    Segments,
    Profile,
    Thickness,
    Depth,
    BridgeCuts,
    Twist,
    Distance,
    SpinAngle,
    SpinSteps,
    ScrewTurns,
    ScrewOffset,
    ScrewSteps,
}

impl ToolParam {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cuts | Self::BridgeCuts => "Cuts",
            Self::Slide => "Slide",
            Self::Smoothness => "Smoothness",
            Self::Width => "Width",
            Self::Segments => "Segments",
            Self::Profile => "Profile",
            Self::Thickness => "Thickness",
            Self::Depth => "Depth",
            Self::Twist => "Twist",
            Self::Distance => "Distance",
            Self::SpinAngle => "Angle",
            Self::SpinSteps | Self::ScrewSteps => "Steps",
            Self::ScrewTurns => "Turns",
            Self::ScrewOffset => "Rise",
        }
    }

    pub(crate) fn unit(self) -> Unit {
        match self {
            Self::Cuts
            | Self::Segments
            | Self::BridgeCuts
            | Self::Twist
            | Self::SpinSteps
            | Self::ScrewTurns
            | Self::ScrewSteps => Unit::Count,
            Self::Width | Self::Thickness | Self::Depth | Self::Distance | Self::ScrewOffset => {
                Unit::Length
            }
            Self::SpinAngle => Unit::Angle,
            Self::Slide | Self::Smoothness | Self::Profile => Unit::Plain,
        }
    }

    /// Fields of the same tool, for Tab.
    pub(crate) fn group(self) -> &'static [ToolParam] {
        ToolKind::ALL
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
            Unit::Angle => format!("{}°", trim(value, 1)),
            Unit::Plain => format!("{value:.2}"),
        }
    }

    /// `value` limited to what the operator accepts.
    pub(crate) fn clamp(self, value: f32) -> f32 {
        match self {
            Self::Cuts | Self::Segments => value.round().clamp(1., 64.),
            Self::BridgeCuts => value.round().clamp(0., 63.),
            Self::Twist => value.round().clamp(-64., 64.),
            // The cut needs some width on both sides of the loop.
            Self::Slide => value.clamp(-0.999, 0.999),
            Self::Smoothness => value.clamp(-4., 4.),
            Self::Profile => value.clamp(0., 1.),
            Self::Width | Self::Thickness => value.clamp(0., 1.0e4),
            Self::Depth | Self::Distance | Self::ScrewOffset => value.clamp(-1.0e4, 1.0e4),
            Self::SpinAngle => value.clamp(-360., 360.),
            Self::SpinSteps | Self::ScrewSteps => value.round().clamp(1., 256.),
            Self::ScrewTurns => value.round().clamp(1., 64.),
        }
    }
}

fn trim(value: f32, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// Every tool's values. Remembered between uses, like Blender's last-used
/// operator settings.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Params {
    pub cuts: u32,
    pub slide: f32,
    pub smoothness: f32,
    pub even: bool,
    pub flip: bool,
    pub width: f32,
    pub segments: u32,
    pub profile: f32,
    pub clamp: bool,
    pub vertices: bool,
    pub thickness: f32,
    pub depth: f32,
    pub individual: bool,
    pub outset: bool,
    pub bridge_cuts: u32,
    pub twist: i32,
    pub merge: bool,
    pub reverse: bool,
    pub distance: f32,
    /// Degrees.
    pub spin_angle: f32,
    pub spin_steps: u32,
    pub screw_turns: u32,
    pub screw_offset: f32,
    pub screw_steps: u32,
    pub snap: bool,
    pub angle_snap: bool,
    pub cut_through: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            cuts: 1,
            slide: 0.,
            smoothness: 0.,
            even: false,
            flip: false,
            width: 0.08,
            segments: 3,
            profile: 0.5,
            clamp: true,
            vertices: false,
            thickness: 0.05,
            depth: 0.,
            individual: false,
            outset: false,
            bridge_cuts: 0,
            twist: 0,
            merge: false,
            reverse: false,
            distance: 0.2,
            spin_angle: 360.,
            spin_steps: 12,
            screw_turns: 2,
            screw_offset: 0.5,
            screw_steps: 16,
            snap: true,
            angle_snap: false,
            cut_through: false,
        }
    }
}

impl Params {
    pub(crate) fn get(&self, param: ToolParam) -> f32 {
        match param {
            ToolParam::Cuts => self.cuts as f32,
            ToolParam::Slide => self.slide,
            ToolParam::Smoothness => self.smoothness,
            ToolParam::Width => self.width,
            ToolParam::Segments => self.segments as f32,
            ToolParam::Profile => self.profile,
            ToolParam::Thickness => self.thickness,
            ToolParam::Depth => self.depth,
            ToolParam::BridgeCuts => self.bridge_cuts as f32,
            ToolParam::Twist => self.twist as f32,
            ToolParam::Distance => self.distance,
            ToolParam::SpinAngle => self.spin_angle,
            ToolParam::SpinSteps => self.spin_steps as f32,
            ToolParam::ScrewTurns => self.screw_turns as f32,
            ToolParam::ScrewOffset => self.screw_offset,
            ToolParam::ScrewSteps => self.screw_steps as f32,
        }
    }

    pub(crate) fn set(&mut self, param: ToolParam, value: f32) {
        let value = param.clamp(value);
        match param {
            ToolParam::Cuts => self.cuts = value as u32,
            ToolParam::Slide => self.slide = value,
            ToolParam::Smoothness => self.smoothness = value,
            ToolParam::Width => self.width = value,
            ToolParam::Segments => self.segments = value as u32,
            ToolParam::Profile => self.profile = value,
            ToolParam::Thickness => self.thickness = value,
            ToolParam::Depth => self.depth = value,
            ToolParam::BridgeCuts => self.bridge_cuts = value as u32,
            ToolParam::Twist => self.twist = value as i32,
            ToolParam::Distance => self.distance = value,
            ToolParam::SpinAngle => self.spin_angle = value,
            ToolParam::SpinSteps => self.spin_steps = value as u32,
            ToolParam::ScrewTurns => self.screw_turns = value as u32,
            ToolParam::ScrewOffset => self.screw_offset = value,
            ToolParam::ScrewSteps => self.screw_steps = value as u32,
        }
    }

    pub(crate) fn toggle(&self, toggle: ToolToggle) -> bool {
        match toggle {
            ToolToggle::Even => self.even,
            ToolToggle::Flip => self.flip,
            ToolToggle::Clamp => self.clamp,
            ToolToggle::Vertices => self.vertices,
            ToolToggle::CutThrough => self.cut_through,
            ToolToggle::AngleSnap => self.angle_snap,
            ToolToggle::Snap => self.snap,
            ToolToggle::Individual => self.individual,
            ToolToggle::Outset => self.outset,
            ToolToggle::Merge => self.merge,
            ToolToggle::Reverse => self.reverse,
        }
    }

    fn flip_toggle(&mut self, toggle: ToolToggle) {
        let value = !self.toggle(toggle);
        match toggle {
            ToolToggle::Even => self.even = value,
            ToolToggle::Flip => self.flip = value,
            ToolToggle::Clamp => self.clamp = value,
            ToolToggle::Vertices => self.vertices = value,
            ToolToggle::CutThrough => self.cut_through = value,
            ToolToggle::AngleSnap => self.angle_snap = value,
            ToolToggle::Snap => self.snap = value,
            ToolToggle::Individual => self.individual = value,
            ToolToggle::Outset => self.outset = value,
            ToolToggle::Merge => self.merge = value,
            ToolToggle::Reverse => self.reverse = value,
        }
    }
}

/// What the running tool is waiting for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Phase {
    /// Loop cut: choosing the ring under the pointer.
    Hover,
    /// Loop cut: sliding the new loops along the ring.
    Slide {
        start: Vec2,
        /// Screen vector of the picked edge, from its first vertex.
        along: Vec2,
        /// The slide with the pointer at `start`.
        slide: f32,
    },
    /// Knife: placing points.
    Points,
    /// A value follows the pointer's distance from the selection.
    Drag {
        start: Vec2,
        center: Vec2,
        value: f32,
        pixel: f32,
    },
    /// Values change only through the HUD.
    Adjust,
}

/// A loop cut's preview under the pointer.
pub(crate) struct LoopPreview {
    pub edge: [u32; 2],
    /// The new loops' edges, world space.
    pub lines: Vec<[Vec3; 2]>,
    /// Ring edges where the cut stops, world space.
    pub stops: Vec<[Vec3; 2]>,
    /// The edges the new loops cross (the target ring), world space.
    pub ring: Vec<[Vec3; 2]>,
    /// The hovered edge that picks the ring, world space.
    pub hovered: [Vec3; 2],
    /// Why the loop stops early, if it does.
    pub note: Option<&'static str>,
    /// `lines` split into what the camera sees and what is behind the
    /// surface, kept until the view changes.
    pub clipped: super::cage::ClippedLines,
}

/// The running tool.
pub(crate) struct ActiveTool {
    pub kind: ToolKind,
    pub object: u64,
    pub before: Box<Scene>,
    pub selection_before: BTreeSet<MeshElement>,
    pub mode_before: EditMode,
    pub params: Params,
    pub phase: Phase,
    /// The view `phase` measures pointer travel in. Unset, or no longer the
    /// current one after an orbit, the next pointer move starts measuring
    /// again from where it is and from the value reached.
    pub anchor: Option<Camera>,
    /// The pointer is still coming in from where the tool or a typed value
    /// left it (see [`arrive`](crate::transform::arrive)).
    pub arriving: bool,
    pub preview: Option<LoopPreview>,
    /// The ring edge a loop cut applies to: the one under the pointer until
    /// it is clicked.
    pub edge: Option<[u32; 2]>,
    /// Knife points, world space.
    pub points: Vec<Vec3>,
    pub pointer: Vec2,
    /// Where the next knife point would go (snapped), world space.
    pub next_point: Option<Vec3>,
    pub error: Option<String>,
    /// The scene holds the tool's result.
    pub applied: bool,
}

impl ActiveTool {
    /// The value the pointer drives and typing replaces.
    pub(crate) fn primary(&self) -> Option<ToolParam> {
        match self.phase {
            Phase::Slide { .. } => Some(ToolParam::Slide),
            _ => self.kind.primary(),
        }
    }

    /// The value the wheel steps, if any.
    pub(crate) fn wheel_param(&self) -> Option<ToolParam> {
        match (self.kind, self.phase) {
            (ToolKind::LoopCut, Phase::Hover) => Some(ToolParam::Cuts),
            (ToolKind::Bevel, _) => Some(ToolParam::Segments),
            (ToolKind::Bridge, _) => Some(ToolParam::BridgeCuts),
            (ToolKind::Spin, _) => Some(ToolParam::SpinSteps),
            (ToolKind::Screw, _) => Some(ToolParam::ScrewSteps),
            _ => None,
        }
    }

    pub(crate) fn hints(&self) -> Vec<(&'static str, &'static str)> {
        match (self.kind, self.phase) {
            (ToolKind::LoopCut, Phase::Hover) => vec![
                ("Click", "Cut and slide"),
                ("Wheel · 1–9", "Cuts"),
                ("Return", "Cut"),
                ("Esc", "Cancel"),
            ],
            (ToolKind::LoopCut, _) => vec![
                ("Move", "Slide"),
                ("E", "Even"),
                ("F", "Flip"),
                ("Click", "Apply"),
                ("Esc", "Cancel"),
            ],
            (ToolKind::Knife, _) => vec![
                ("Click", "Add point"),
                ("C", "Angle snap"),
                ("X", "Cut through"),
                ("⌫", "Undo point"),
                ("Return", "Cut"),
                ("Esc", "Cancel"),
            ],
            (ToolKind::Bevel, _) => vec![
                ("Move", "Width"),
                ("Wheel", "Segments"),
                ("V", "Vertices"),
                ("C", "Clamp"),
                ("Click", "Apply"),
                ("Esc", "Cancel"),
            ],
            _ => vec![
                ("Move", "Value"),
                ("Tab", "Next field"),
                ("Return", "Apply"),
                ("Esc", "Cancel"),
            ],
        }
    }
}

/// The last finished tool, adjustable from the panel.
pub(crate) struct LastOp {
    pub kind: ToolKind,
    pub object: u64,
    pub before: Box<Scene>,
    pub selection_before: BTreeSet<MeshElement>,
    pub mode: EditMode,
    pub params: Params,
    pub edge: Option<[u32; 2]>,
    /// Knife polyline and view direction, object space.
    pub knife: Vec<Vec3>,
    pub view: Vec3,
    pub eye: Option<Vec3>,
    /// Scene revision after the operation; any other edit hides the panel.
    pub revision: u64,
    pub error: Option<String>,
}

/// What an operator needs besides the mesh and the values.
#[derive(Clone, Debug, Default)]
pub(crate) struct Inputs {
    pub selection: BTreeSet<MeshElement>,
    pub mode: Option<EditMode>,
    pub edge: Option<[u32; 2]>,
    /// Object space.
    pub knife: Vec<Vec3>,
    /// Object space view direction (knife) or spin axis.
    pub view: Vec3,
    /// Object space viewpoint of a perspective view (knife).
    pub eye: Option<Vec3>,
    /// Mean object scale, to turn world distances into object space.
    pub scale: f32,
}

/// Run `kind` on a copy of `mesh`. Returns the new mesh and the selection
/// the tool leaves (as core selection).
pub(crate) fn run(
    kind: ToolKind,
    params: &Params,
    mesh: &Mesh,
    inputs: &Inputs,
) -> anyhow::Result<(Mesh, MeshSelection)> {
    let mut result = mesh.clone();
    let scale = if inputs.scale.is_finite() && inputs.scale > 1e-6 {
        inputs.scale
    } else {
        1.
    };
    let selection = MeshSelection::from_elements(&inputs.selection);
    let mode = inputs.mode.unwrap_or(EditMode::Face).select_mode();
    let faces = || selection.implied_faces(mesh, mode);
    let selection_out = match kind {
        ToolKind::LoopCut => {
            let edge = inputs
                .edge
                .ok_or_else(|| anyhow::anyhow!("Point at an edge ring"))?;
            result.loop_cut(sorted(edge), &loop_cut_options(params))?
        }
        ToolKind::Knife => {
            anyhow::ensure!(inputs.knife.len() >= 2, "Click at least two points to cut");
            result.knife_cut(
                &selection,
                &inputs.knife,
                inputs.view,
                &KnifeOptions {
                    cut_through: params.cut_through,
                    only_selected: false,
                    eye: inputs.eye,
                },
            )?
        }
        ToolKind::Bevel => {
            let mut target = selection.clone();
            let affect = if params.vertices || inputs.mode == Some(EditMode::Vertex) {
                target.vertices = selection.touched_vertices(mesh);
                BevelAffect::Vertices
            } else {
                // Faces bevel along their edges.
                for &face in &selection.faces {
                    if let Some(face) = mesh.faces.get(face) {
                        for k in 0..face.len() {
                            target
                                .edges
                                .insert(sorted([face[k], face[(k + 1) % face.len()]]));
                        }
                    }
                }
                if target.edges.is_empty() && !selection.vertices.is_empty() {
                    target.edges = mesh
                        .edges()
                        .into_iter()
                        .filter(|[a, b]| {
                            selection.vertices.contains(a) && selection.vertices.contains(b)
                        })
                        .collect();
                }
                BevelAffect::Edges
            };
            anyhow::ensure!(params.width > 1e-6, "Drag to set a bevel width");
            result.bevel(
                &target,
                &BevelOptions {
                    affect,
                    width: params.width / scale,
                    segments: params.segments,
                    profile: params.profile,
                    clamp_overlap: params.clamp,
                    ..Default::default()
                },
            )?
        }
        ToolKind::Bridge => {
            let mut target = selection.clone();
            if target.edges.is_empty() {
                target = target.flush(mesh, supersolid_core::SelectMode::Edge);
            }
            result
                .bridge_edge_loops(
                    &target,
                    &BridgeOptions {
                        segments: params.bridge_cuts + 1,
                        twist: params.twist,
                        merge: params.merge,
                        reverse: params.reverse,
                        ..Default::default()
                    },
                )
                .map_err(|error| anyhow::anyhow!("Select two edge loops · {error}"))?
        }
        ToolKind::Inset => {
            let faces = faces();
            anyhow::ensure!(!faces.is_empty(), "Select faces to inset");
            result.inset_faces(
                &faces,
                &InsetOptions {
                    thickness: params.thickness / scale,
                    depth: params.depth / scale,
                    individual: params.individual,
                    even_offset: params.even,
                    outset: params.outset,
                    ..Default::default()
                },
            )?
        }
        ToolKind::ExtrudeIndividual => {
            let faces = faces();
            anyhow::ensure!(!faces.is_empty(), "Select faces to extrude");
            anyhow::ensure!(params.distance.abs() > 1e-6, "Drag to set a distance");
            result.extrude_individual_faces(&faces, params.distance / scale)?
        }
        ToolKind::Spin => {
            anyhow::ensure!(!selection.is_empty(), "Select a profile to spin");
            result.spin(
                &selection,
                &SpinOptions {
                    axis_origin: Vec3::ZERO,
                    axis: axis_or_up(inputs.view),
                    angle: params.spin_angle.to_radians(),
                    steps: params.spin_steps,
                    ..Default::default()
                },
            )?
        }
        ToolKind::Screw => {
            anyhow::ensure!(!selection.is_empty(), "Select a profile to screw");
            result.screw(
                &selection,
                &ScrewOptions {
                    axis_origin: Vec3::ZERO,
                    axis: Vec3::Y,
                    angle: std::f32::consts::TAU,
                    steps: params.screw_steps,
                    turns: params.screw_turns,
                    offset_per_turn: params.screw_offset / scale,
                    ..Default::default()
                },
            )?
        }
    };
    Ok((result, selection_out))
}

/// The camera in an object's space: the axis toward the viewer for a spin, or
/// for the knife the direction of view, with the viewpoint in perspective.
fn object_view(
    kind: ToolKind,
    camera: supersolid_core::Camera,
    world: Mat4,
) -> (Vec3, Option<Vec3>) {
    let inverse = world.inverse();
    let back = camera.view_matrix().inverse().z_axis.truncate();
    if kind == ToolKind::Knife && !camera.orthographic {
        // The image plane's normal, which under uneven scale is not the image
        // of the direction of view.
        let normal = world.transpose().transform_vector3(-back);
        return (
            normal.normalize_or_zero(),
            Some(inverse.transform_point3(camera.position())),
        );
    }
    let back = inverse.transform_vector3(back).normalize_or_zero();
    (if kind == ToolKind::Knife { -back } else { back }, None)
}

/// Knife points in object space. A point snapped to a vertex becomes that
/// vertex again, not its position after a round trip through world space.
fn knife_path(points: &[Vec3], mesh: &Mesh, world: Mat4) -> Vec<Vec3> {
    let inverse = world.inverse();
    let mut path: Vec<Vec3> = points
        .iter()
        .map(|&p| inverse.transform_point3(p))
        .collect();
    for &position in &mesh.positions {
        let placed = world.transform_point3(position);
        for (point, own) in points.iter().zip(&mut path) {
            if *point == placed {
                *own = position;
            }
        }
    }
    path
}

fn axis_or_up(axis: Vec3) -> Vec3 {
    let axis = axis.normalize_or_zero();
    if axis == Vec3::ZERO { Vec3::Y } else { axis }
}

fn loop_cut_options(params: &Params) -> LoopCutOptions {
    let even = params.even && params.cuts == 1;
    let slide = ToolParam::Slide.clamp(params.slide);
    LoopCutOptions {
        cuts: params.cuts,
        // Flip turns the slide around, except when Even uses it to choose the
        // side to measure from and the loop keeps following the pointer.
        slide: if params.flip && !even { -slide } else { slide },
        smoothness: params.smoothness,
        even,
        flipped: params.flip,
    }
}

/// A loop cut preview for the ring through `edge`, in world space.
/// `topology` is that of `mesh`.
pub(crate) fn loop_preview(
    mesh: &Mesh,
    topology: &MeshTopology,
    world: Mat4,
    edge: [u32; 2],
    params: &Params,
) -> Option<LoopPreview> {
    // What a click or Return cuts from here.
    let options = LoopCutOptions {
        slide: 0.,
        ..loop_cut_options(params)
    };
    let cut = mesh
        .loop_cut_preview(topology, sorted(edge), &options)
        .ok()?;
    let ends = |edge: [u32; 2]| edge.map(|i| world.transform_point3(mesh.positions[i as usize]));
    Some(LoopPreview {
        edge: sorted(edge),
        lines: cut
            .loops
            .iter()
            .map(|line| line.map(|p| world.transform_point3(p)))
            .collect(),
        stops: cut.stops.iter().map(|&(edge, _)| ends(edge)).collect(),
        ring: cut.ring.iter().map(|&edge| ends(edge)).collect(),
        hovered: ends(edge),
        // Where the ring ends at something other than a quad, say so.
        note: cut.stops.last().map(|&(_, corners)| {
            if corners == 3 {
                "Loop stops at a triangle"
            } else {
                "Loop stops at an n-gon"
            }
        }),
        clipped: Default::default(),
    })
}

fn mean_scale(world: Mat4) -> f32 {
    let (scale, _, _) = world.to_scale_rotation_translation();
    (scale.abs().x + scale.abs().y + scale.abs().z) / 3.
}

impl Studio {
    pub(crate) fn tool_param_value(&self, param: ToolParam) -> Option<f32> {
        if let Some(tool) = &self.model.tool {
            return Some(tool.params.get(param));
        }
        self.model.last.as_ref().map(|last| last.params.get(param))
    }

    /// Begin `kind` on the current selection.
    pub(crate) fn start_model_tool(
        &mut self,
        kind: ToolKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.mesh_editing() {
            self.status = format!(
                "{} works on mesh components · Tab enters Edit mode",
                kind.label()
            );
            cx.notify();
            return;
        }
        if self.transform_drag.is_some() {
            self.finish_transform(true, cx);
        }
        if self.model.tool.is_some() {
            self.cancel_model_tool(cx);
        }
        self.active_field = None;
        let object = self.selected.unwrap();
        let selection = self.component_elements();
        let needs_selection = !matches!(kind, ToolKind::LoopCut | ToolKind::Knife);
        if needs_selection && selection.is_empty() {
            self.status = match kind {
                ToolKind::Bevel => "Select edges or vertices to bevel",
                ToolKind::Bridge => "Select two edge loops",
                ToolKind::Inset | ToolKind::ExtrudeIndividual => "Select faces first",
                _ => "Select a profile first",
            }
            .into();
            cx.notify();
            return;
        }
        let pointer = self.last_mouse;
        let phase = match kind {
            ToolKind::LoopCut => Phase::Hover,
            ToolKind::Knife => Phase::Points,
            ToolKind::Bridge => Phase::Adjust,
            _ => self.drag_phase(kind, pointer, &self.model.params),
        };
        // Started from a panel, the way back to the viewport does not count.
        let anchor = self
            .bounds
            .get()
            .contains(&crate::sketch::overlay::to_point(pointer))
            .then_some(self.scene.camera);
        self.model.tool = Some(ActiveTool {
            kind,
            object,
            before: Box::new(self.scene.clone()),
            selection_before: selection,
            mode_before: self.edit_mode,
            params: self.model.params.clone(),
            phase,
            anchor,
            arriving: true,
            preview: None,
            edge: None,
            points: Vec::new(),
            pointer,
            next_point: None,
            error: None,
            applied: false,
        });
        match kind {
            ToolKind::LoopCut => {
                self.tool_pointer(pointer, cx);
                self.status =
                    "Loop cut · Point at an edge ring · Wheel or 1–9 for cuts · Click to slide"
                        .into();
            }
            ToolKind::Knife => {
                self.status = format!(
                    "Knife · Click points across faces · C angle snap · {} cuts · Esc cancels",
                    crate::return_key()
                );
            }
            _ => {
                if let Some(tool) = self.model.tool.as_mut() {
                    // Which way round the loops run belongs to this selection.
                    tool.params.reverse = false;
                }
                self.rerun_tool(cx);
                let mut failed = self.model.tool.as_ref().and_then(|tool| tool.error.clone());
                if kind == ToolKind::Bridge && failed.is_some() {
                    // The loops may only join the other way round.
                    self.toggle_tool_option(ToolToggle::Reverse, cx);
                    if self.model.tool.as_ref().is_some_and(|tool| tool.applied) {
                        failed = None;
                    }
                }
                if kind == ToolKind::Bridge
                    && let Some(error) = failed
                {
                    // Nothing to adjust: say why and stop.
                    self.cancel_model_tool(cx);
                    self.status = error;
                    cx.notify();
                    return;
                }
                self.status = format!(
                    "{} · Move to adjust · Tab for exact values · Click or {} applies",
                    kind.label(),
                    crate::return_key()
                );
            }
        }
        let _ = window;
        cx.notify();
    }

    fn drag_phase(&self, kind: ToolKind, pointer: Vec2, params: &Params) -> Phase {
        let center = self
            .selection_center()
            .and_then(|c| self.world_to_screen(c))
            .unwrap_or(pointer);
        let pixel = self
            .selection_center()
            .map(|c| self.world_per_pixel(c))
            .unwrap_or(0.005);
        let value = kind.primary().map(|p| params.get(p)).unwrap_or_default();
        Phase::Drag {
            start: pointer,
            center,
            value,
            pixel,
        }
    }

    /// The screen vector of ring edge `edge`, from its first vertex.
    fn ring_edge_on_screen(&self, edge: [u32; 2]) -> Option<Vec2> {
        let cage = self.selected_cage()?;
        let [a, b] = edge.map(|i| {
            cage.world_transform
                .transform_point3(cage.mesh.positions[i as usize])
        });
        Some(self.world_to_screen(b)? - self.world_to_screen(a)?)
    }

    /// Measure the running tool's value from `position` on.
    fn anchor_tool(&mut self, position: Vec2) {
        let Some(tool) = self.model.tool.as_ref() else {
            return;
        };
        let phase = match tool.phase {
            Phase::Slide { along, .. } => Phase::Slide {
                start: position,
                along: tool
                    .edge
                    .and_then(|edge| self.ring_edge_on_screen(edge))
                    .unwrap_or(along),
                slide: tool.params.slide,
            },
            Phase::Drag { .. } => self.drag_phase(tool.kind, position, &tool.params),
            other => other,
        };
        let camera = self.scene.camera;
        if let Some(tool) = self.model.tool.as_mut() {
            tool.phase = phase;
            tool.anchor = Some(camera);
        }
    }

    /// Re-run the running tool from the scene before it.
    pub(crate) fn rerun_tool(&mut self, cx: &mut Context<Self>) {
        let Some(object) = self.model.tool.as_ref().map(|tool| tool.object) else {
            return;
        };
        if self.scene.object_mesh(object).is_none() {
            // The object is gone, and with it what the tool was for.
            self.cancel_model_tool(cx);
            return;
        }
        let Some(tool) = self.model.tool.as_mut() else {
            return;
        };
        let Some(base) = tool.before.object_mesh(object) else {
            return;
        };
        let world = tool.before.world_transform(object).unwrap_or_default();
        let (view, eye) = object_view(tool.kind, self.scene.camera, world);
        let inputs = Inputs {
            selection: tool.selection_before.clone(),
            mode: Some(tool.mode_before),
            edge: tool.edge,
            knife: knife_path(&tool.points, base, world),
            view,
            eye,
            scale: mean_scale(world),
        };
        match run(tool.kind, &tool.params, base, &inputs) {
            Ok((mesh, selection)) => {
                tool.error = None;
                tool.applied = true;
                let mode = tool.mode_before;
                *self.scene.object_mesh_mut(object).unwrap() = mesh;
                self.model.params = tool.params.clone();
                self.edit_mode = result_mode(tool.kind, mode);
                let elements = selection.to_elements(self.select_mode());
                self.set_components(elements);
                self.invalidate(true, cx);
            }
            Err(error) => {
                tool.error = Some(error.to_string());
                if tool.applied {
                    // Show the scene before the tool while the value is invalid.
                    tool.applied = false;
                    let before = tool.before.object_mesh(object).cloned();
                    let selection = tool.selection_before.clone();
                    self.edit_mode = tool.mode_before;
                    if let Some(before) = before {
                        *self.scene.object_mesh_mut(object).unwrap() = before;
                    }
                    self.set_components(selection);
                    self.invalidate(true, cx);
                } else {
                    cx.notify();
                }
            }
        }
    }

    pub(crate) fn set_tool_param(&mut self, param: ToolParam, value: f32, cx: &mut Context<Self>) {
        if let Some(tool) = self.model.tool.as_mut() {
            tool.params.set(param, value);
            // The pointer goes on from this value, wherever it is by then.
            tool.anchor = None;
            tool.arriving |= tool.primary() == Some(param);
            self.model.params = tool.params.clone();
            match (tool.kind, tool.phase) {
                (ToolKind::LoopCut, Phase::Hover) => self.refresh_loop_preview(cx),
                (ToolKind::Knife, _) => cx.notify(),
                _ => self.rerun_tool(cx),
            }
            return;
        }
        if let Some(last) = self.model.last.as_mut() {
            last.params.set(param, value);
            self.model.params = last.params.clone();
            self.rerun_last(cx);
        }
    }

    /// Preview the ring under the pointer again, after an option changed it.
    fn refresh_loop_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(tool) = self.model.tool.as_mut() {
            let pointer = tool.pointer;
            tool.edge = None;
            tool.preview = None;
            self.tool_pointer(pointer, cx);
        }
    }

    pub(crate) fn toggle_tool_option(&mut self, toggle: ToolToggle, cx: &mut Context<Self>) {
        if let Some(tool) = self.model.tool.as_mut() {
            tool.params.flip_toggle(toggle);
            self.model.params = tool.params.clone();
            match (tool.kind, tool.phase) {
                (ToolKind::LoopCut, Phase::Hover) => self.refresh_loop_preview(cx),
                (ToolKind::Knife, _) => cx.notify(),
                _ => self.rerun_tool(cx),
            }
            return;
        }
        if let Some(last) = self.model.last.as_mut() {
            last.params.flip_toggle(toggle);
            self.model.params = last.params.clone();
            self.rerun_last(cx);
        }
    }

    /// Re-run the last operation with its current values, amending its undo
    /// step rather than adding one.
    pub(crate) fn rerun_last(&mut self, cx: &mut Context<Self>) {
        let Some(last) = self.model.last.as_mut() else {
            return;
        };
        if self.scene.object_mesh(last.object).is_none() {
            self.model.last = None;
            cx.notify();
            return;
        }
        let Some(base) = last.before.object_mesh(last.object) else {
            return;
        };
        let world = last.before.world_transform(last.object).unwrap_or_default();
        let inputs = Inputs {
            selection: last.selection_before.clone(),
            mode: Some(last.mode),
            edge: last.edge,
            knife: last.knife.clone(),
            view: last.view,
            eye: last.eye,
            scale: mean_scale(world),
        };
        match run(last.kind, &last.params, base, &inputs) {
            Ok((mesh, selection)) => {
                last.error = None;
                let kind = last.kind;
                let mode = last.mode;
                *self.scene.object_mesh_mut(last.object).unwrap() = mesh;
                self.edit_mode = result_mode(kind, mode);
                let elements = selection.to_elements(self.select_mode());
                self.set_components(elements);
                self.mark_edited();
                self.invalidate(true, cx);
                if let Some(last) = self.model.last.as_mut() {
                    last.revision = self.scene_revision;
                }
            }
            Err(error) => {
                last.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    /// Whether the adjust panel still describes the scene.
    pub(crate) fn last_op_current(&self) -> Option<&LastOp> {
        self.model.last.as_ref().filter(|last| {
            last.revision == self.scene_revision
                && self.selected == Some(last.object)
                && self.edit_mode.is_component()
                && self.model.tool.is_none()
        })
    }

    pub(crate) fn finish_model_tool(&mut self, cx: &mut Context<Self>) {
        let Some(mut tool) = self.model.tool.take() else {
            return;
        };
        if tool.phase == Phase::Hover && !tool.applied {
            // Return while hovering cuts where the preview shows it.
            if let Some(preview) = tool.preview.as_ref() {
                tool.edge = Some(preview.edge);
                tool.params.slide = 0.;
                self.model.tool = Some(tool);
                self.rerun_tool(cx);
                // Running it again ends a tool whose object is gone.
                let Some(cut) = self.model.tool.take() else {
                    return;
                };
                tool = cut;
            }
        }
        if tool.kind == ToolKind::Knife && !tool.applied {
            if tool.points.len() < 2 {
                self.model.tool = Some(tool);
                self.status = format!("Click at least two points · {} cuts", crate::return_key());
                cx.notify();
                return;
            }
            self.model.tool = Some(tool);
            self.rerun_tool(cx);
            let Some(cut) = self.model.tool.take() else {
                return;
            };
            tool = cut;
        }
        if let Some(error) = tool.error.clone().filter(|_| !tool.applied) {
            self.model.tool = Some(tool);
            self.status = error;
            cx.notify();
            return;
        }
        if !tool.applied {
            self.model.tool = Some(tool);
            self.cancel_model_tool(cx);
            return;
        }
        self.history.checkpoint(&tool.before);
        self.mark_edited();
        let world = tool.before.world_transform(tool.object).unwrap_or_default();
        let (view, eye) = object_view(tool.kind, self.scene.camera, world);
        let knife = tool
            .before
            .object_mesh(tool.object)
            .map(|mesh| knife_path(&tool.points, mesh, world))
            .unwrap_or_default();
        let label = tool.kind.label();
        self.invalidate(true, cx);
        self.model.last = Some(LastOp {
            kind: tool.kind,
            object: tool.object,
            before: tool.before,
            selection_before: tool.selection_before,
            mode: tool.mode_before,
            params: tool.params,
            edge: tool.edge,
            knife,
            view,
            eye,
            revision: self.scene_revision,
            error: None,
        });
        self.status = format!("{label} applied · Adjust it in the panel · ⌘Z to undo");
        cx.notify();
    }

    pub(crate) fn cancel_model_tool(&mut self, cx: &mut Context<Self>) {
        let Some(tool) = self.model.tool.take() else {
            return;
        };
        if self
            .active_field
            .as_ref()
            .is_some_and(|(field, _)| matches!(field, Field::Model(super::ModelField::Tool(_))))
        {
            self.active_field = None;
        }
        if tool.applied
            && let Some(before) = tool.before.object_mesh(tool.object).cloned()
            && let Some(mesh) = self.scene.object_mesh_mut(tool.object)
        {
            *mesh = before;
            self.edit_mode = tool.mode_before;
            self.set_components(tool.selection_before);
            self.invalidate(true, cx);
        } else {
            cx.notify();
        }
        self.status = format!("{} cancelled", tool.kind.label());
    }

    /// Take back the knife's last point. Returns whether there was one.
    pub(super) fn remove_knife_point(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tool) = self
            .model
            .tool
            .as_mut()
            .filter(|tool| tool.kind == ToolKind::Knife)
        else {
            return false;
        };
        let removed = tool.points.pop().is_some();
        if removed {
            self.status = knife_status(tool.points.len());
        }
        cx.notify();
        removed
    }

    /// Step the wheel's value by `steps`.
    pub(crate) fn step_wheel_param(&mut self, steps: i32, cx: &mut Context<Self>) {
        let Some(param) = self.model.tool.as_ref().and_then(|t| t.wheel_param()) else {
            return;
        };
        let value = self.model.tool.as_ref().unwrap().params.get(param) + steps as f32;
        self.set_tool_param(param, value, cx);
        if let Some(tool) = &self.model.tool {
            self.status = format!(
                "{} · {} {}",
                tool.kind.label(),
                param.format(tool.params.get(param)),
                param.label().to_lowercase()
            );
        }
    }

    /// Keys while a tool runs. The tool owns the keyboard except for
    /// command shortcuts, which mostly end it first (see
    /// `model_before_command`).
    pub(crate) fn model_tool_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if mods.platform || mods.control {
            return false;
        }
        let Some(tool) = self.model.tool.as_ref() else {
            return false;
        };
        let kind = tool.kind;
        let primary = tool.primary();
        let hovering = tool.phase == Phase::Hover;
        let toggle = |t: ToolToggle| kind.toggles().contains(&t).then_some(t);
        match key {
            "escape" => self.cancel_model_tool(cx),
            "enter" => self.finish_model_tool(cx),
            "tab" => {
                if let Some(param) = primary {
                    self.begin_field(Field::Model(super::ModelField::Tool(param)), window, cx);
                }
            }
            "backspace" | "delete" if kind == ToolKind::Knife => {
                self.remove_knife_point(cx);
            }
            "=" | "+" if hovering => self.step_wheel_param(1, cx),
            "-" if hovering => self.step_wheel_param(-1, cx),
            _ if hovering
                && event
                    .keystroke
                    .key_char
                    .as_deref()
                    .is_some_and(|c| c.len() == 1 && c.as_bytes()[0].is_ascii_digit()) =>
            {
                let digit = event.keystroke.key_char.as_deref().unwrap().as_bytes()[0] - b'0';
                let cuts = if digit == 0 { 10 } else { digit as u32 };
                self.set_tool_param(ToolParam::Cuts, cuts as f32, cx);
            }
            "e" if toggle(ToolToggle::Even).is_some() => {
                self.toggle_tool_option(ToolToggle::Even, cx)
            }
            "f" if toggle(ToolToggle::Flip).is_some() => {
                self.toggle_tool_option(ToolToggle::Flip, cx)
            }
            "c" if toggle(ToolToggle::Clamp).is_some() => {
                self.toggle_tool_option(ToolToggle::Clamp, cx)
            }
            "c" | "a" if toggle(ToolToggle::AngleSnap).is_some() => {
                self.toggle_tool_option(ToolToggle::AngleSnap, cx)
            }
            "v" if toggle(ToolToggle::Vertices).is_some() => {
                self.toggle_tool_option(ToolToggle::Vertices, cx)
            }
            "x" if toggle(ToolToggle::CutThrough).is_some() => {
                self.toggle_tool_option(ToolToggle::CutThrough, cx)
            }
            "s" if toggle(ToolToggle::Snap).is_some() => {
                self.toggle_tool_option(ToolToggle::Snap, cx)
            }
            "i" if toggle(ToolToggle::Individual).is_some() => {
                self.toggle_tool_option(ToolToggle::Individual, cx)
            }
            "o" if toggle(ToolToggle::Outset).is_some() => {
                self.toggle_tool_option(ToolToggle::Outset, cx)
            }
            "m" if toggle(ToolToggle::Merge).is_some() => {
                self.toggle_tool_option(ToolToggle::Merge, cx)
            }
            "r" if toggle(ToolToggle::Reverse).is_some() => {
                self.toggle_tool_option(ToolToggle::Reverse, cx)
            }
            _ => {
                // Typing a number edits the tool's main value.
                if let Some(chars) = event.keystroke.key_char.as_deref()
                    && !hovering
                    && chars
                        .chars()
                        .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
                    && let Some(param) = primary
                {
                    let field = Field::Model(super::ModelField::Tool(param));
                    self.begin_field(field, window, cx);
                    self.insert_field_text(chars, cx);
                }
            }
        }
        true
    }

    /// Presses in the viewport while a tool runs.
    pub(crate) fn tool_mouse_down(
        &mut self,
        button: MouseButton,
        position: Vec2,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let _ = window;
        let camera = self.scene.camera;
        if button == MouseButton::Right {
            self.cancel_model_tool(cx);
            return true;
        }
        if button != MouseButton::Left {
            return false;
        }
        let Some(tool) = self.model.tool.as_mut() else {
            return false;
        };
        tool.pointer = position;
        match (tool.kind, tool.phase) {
            (ToolKind::LoopCut, Phase::Hover) => {
                let Some(edge) = tool.preview.as_ref().map(|p| p.edge) else {
                    self.status = "Point at an edge ring to cut it".into();
                    cx.notify();
                    return true;
                };
                let along = self.ring_edge_on_screen(edge).unwrap_or(Vec2::X * 100.);
                let tool = self.model.tool.as_mut().unwrap();
                tool.edge = Some(edge);
                tool.params.slide = 0.;
                tool.phase = Phase::Slide {
                    start: position,
                    along,
                    slide: 0.,
                };
                tool.anchor = Some(camera);
                self.rerun_tool(cx);
                self.status =
                    "Slide · Move along the ring · E even · F flip · Click applies".into();
            }
            (ToolKind::Knife, _) => {
                if clicks >= 2 && tool.points.len() >= 2 {
                    self.finish_model_tool(cx);
                    return true;
                }
                if let Some(point) = tool.next_point.or_else(|| self.knife_point(position)) {
                    let tool = self.model.tool.as_mut().unwrap();
                    if tool
                        .points
                        .last()
                        .is_none_or(|last| last.distance(point) > 1e-5)
                    {
                        tool.points.push(point);
                    }
                    self.status = knife_status(tool.points.len());
                }
                cx.notify();
            }
            _ => self.finish_model_tool(cx),
        }
        true
    }

    /// Where a knife click at `pointer` lands: a cage vertex within snap
    /// range, the cage surface, or the plane through the last point facing
    /// the camera. Angle snap turns the segment in 45° steps on screen.
    pub(crate) fn knife_point(&self, pointer: Vec2) -> Option<Vec3> {
        let tool = self.model.tool.as_ref()?;
        let mut pointer = pointer;
        if tool.params.angle_snap
            && let Some(last) = tool.points.last()
            && let Some(origin) = self.world_to_screen(*last)
        {
            let delta = pointer - origin;
            let step = std::f32::consts::FRAC_PI_4;
            let angle = (delta.y.atan2(delta.x) / step).round() * step;
            pointer = origin + Vec2::new(angle.cos(), angle.sin()) * delta.length();
        } else if tool.params.snap
            && let Some(vertex) = self.pick_cage_vertex(pointer)
            && let Some(cage) = self.selected_cage()
        {
            return Some(
                cage.world_transform
                    .transform_point3(cage.mesh.positions[vertex as usize]),
            );
        }
        if let Some((_, hit)) = self.pick_cage_face(pointer) {
            return Some(hit);
        }
        let ray = self.pointer_ray(pointer)?;
        let anchor = tool
            .points
            .last()
            .copied()
            .or_else(|| self.selection_center())
            .or_else(|| {
                self.selected_cage()
                    .map(|c| c.world_transform.transform_point3(Vec3::ZERO))
            })?;
        let normal = self.scene.camera.view_matrix().inverse().z_axis.truncate();
        let denominator = ray.direction.dot(normal);
        if denominator.abs() < 1e-6 {
            return None;
        }
        let t = (anchor - ray.origin).dot(normal) / denominator;
        Some(ray.origin + ray.direction * t)
    }

    /// Pointer motion while a tool runs.
    pub(crate) fn tool_pointer(&mut self, position: Vec2, cx: &mut Context<Self>) {
        let camera = self.scene.camera;
        let Some(tool) = self.model.tool.as_mut() else {
            return;
        };
        tool.pointer = position;
        let drives_value = matches!(tool.phase, Phase::Slide { .. } | Phase::Drag { .. });
        if drives_value && self.active_field.is_some() {
            // A value is being typed.
            return;
        }
        if drives_value && tool.anchor != Some(camera) {
            self.anchor_tool(position);
            cx.notify();
            return;
        }
        match (tool.kind, tool.phase) {
            (ToolKind::LoopCut, Phase::Hover) => {
                let picked = self.pick_cage_edge(position).map(|(edge, _)| sorted(edge));
                let tool = self.model.tool.as_ref().unwrap();
                // Also while an edge without a ring stays under the pointer.
                if tool.edge != picked {
                    let preview = picked.and_then(|edge| {
                        let cage = self.selected_cage()?;
                        let topology = self.cage_topology()?;
                        loop_preview(
                            cage.mesh,
                            &topology,
                            cage.world_transform,
                            edge,
                            &tool.params,
                        )
                    });
                    let tool = self.model.tool.as_mut().unwrap();
                    tool.edge = picked;
                    tool.preview = preview;
                }
                cx.notify();
            }
            (
                ToolKind::LoopCut,
                Phase::Slide {
                    start,
                    along,
                    slide,
                },
            ) => {
                let length = along.length().max(1.);
                let travel = (position - start).dot(along / length) / (length * 0.5);
                if travel.is_finite() {
                    tool.params.set(ToolParam::Slide, slide + travel);
                }
                self.rerun_tool(cx);
            }
            (ToolKind::Knife, _) => {
                let next = self.knife_point(position);
                self.model.tool.as_mut().unwrap().next_point = next;
                cx.notify();
            }
            (
                kind,
                Phase::Drag {
                    mut start,
                    center,
                    value,
                    pixel,
                },
            ) => {
                let Some(param) = kind.primary() else {
                    return;
                };
                // These stop at zero, where nothing is left to see.
                if matches!(param, ToolParam::Width | ToolParam::Thickness) {
                    tool.arriving =
                        crate::transform::arrive(tool.arriving, &mut start, center, position);
                    tool.phase = Phase::Drag {
                        start,
                        center,
                        value,
                        pixel,
                    };
                }
                let moved = position.distance(center) - start.distance(center);
                let new = match param {
                    ToolParam::SpinAngle => value + (position.x - start.x) * 0.5,
                    ToolParam::ScrewTurns => value + ((position.x - start.x) / 40.).round(),
                    _ => value + moved * pixel,
                };
                let tool = self.model.tool.as_mut().unwrap();
                tool.params.set(param, new);
                self.rerun_tool(cx);
            }
            _ => {}
        }
    }
}

fn knife_status(points: usize) -> String {
    format!(
        "Knife · {} · {} cuts · ⌫ removes the last",
        crate::ui::format::plural(points, "point", "points"),
        crate::return_key()
    )
}

/// Select mode a tool's result is shown in.
fn result_mode(kind: ToolKind, before: EditMode) -> EditMode {
    match kind {
        ToolKind::LoopCut | ToolKind::Knife | ToolKind::Bridge if before == EditMode::Face => {
            EditMode::Edge
        }
        ToolKind::Inset | ToolKind::ExtrudeIndividual => EditMode::Face,
        _ => before,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::Primitive;

    fn cube() -> Mesh {
        Mesh::primitive(Primitive::Cube)
    }

    fn inputs(selection: BTreeSet<MeshElement>, mode: EditMode) -> Inputs {
        Inputs {
            selection,
            mode: Some(mode),
            scale: 1.,
            ..Default::default()
        }
    }

    #[test]
    fn loop_cut_adds_one_loop_per_cut_and_previews_the_same() {
        let mesh = cube();
        let edge = mesh.edges()[0];
        let params = Params {
            cuts: 2,
            ..Default::default()
        };
        let input = Inputs {
            edge: Some(edge),
            ..inputs(BTreeSet::new(), EditMode::Edge)
        };
        let (result, selection) = run(ToolKind::LoopCut, &params, &mesh, &input).unwrap();
        assert_eq!(result.positions.len(), mesh.positions.len() + 8);
        assert_eq!(selection.edges.len(), 8);
        let topology = MeshTopology::new(&mesh);
        let preview = loop_preview(&mesh, &topology, Mat4::IDENTITY, edge, &params).unwrap();
        assert_eq!(preview.lines.len(), 8);
        assert!(preview.note.is_none());
    }

    #[test]
    fn sliding_a_loop_cut_to_the_end_still_cuts() {
        let mesh = cube();
        let edge = mesh.edges()[0];
        for (slide, even) in [(1., false), (-1., false), (1., true), (-1., true)] {
            let params = Params {
                slide,
                even,
                ..Default::default()
            };
            let input = Inputs {
                edge: Some(edge),
                ..inputs(BTreeSet::new(), EditMode::Edge)
            };
            let (result, _) = run(ToolKind::LoopCut, &params, &mesh, &input).unwrap();
            result.validate().unwrap();
            assert_eq!(result.positions.len(), mesh.positions.len() + 4);
        }
    }

    #[test]
    fn knife_follows_the_camera_of_a_placed_object() {
        let mesh = cube();
        let world = Mat4::from_translation(Vec3::new(2., 1., -3.))
            * Mat4::from_rotation_y(0.6)
            * Mat4::from_scale(Vec3::new(1.5, 0.5, 4.));
        let mut camera = supersolid_core::Camera {
            target: world.transform_point3(Vec3::ZERO),
            ..Default::default()
        };
        // Opposite corners of the top face, as clicks snapped to them.
        let corners = [Vec3::new(-1., 1., -1.), Vec3::new(1., 1., 1.)];
        let points = corners.map(|p| world.transform_point3(p));
        assert_eq!(knife_path(&points, &mesh, world), corners);
        for orthographic in [false, true] {
            camera.orthographic = orthographic;
            let (view, eye) = object_view(ToolKind::Knife, camera, world);
            assert_eq!(eye.is_none(), orthographic);
            let input = Inputs {
                knife: knife_path(&points, &mesh, world),
                view,
                eye,
                ..inputs(BTreeSet::new(), EditMode::Edge)
            };
            let (result, _) = run(ToolKind::Knife, &Params::default(), &mesh, &input).unwrap();
            assert_eq!(result.positions.len(), 8);
            assert_eq!(result.faces.len(), 7);
        }
    }

    #[test]
    fn flip_changes_the_side_of_an_even_loop_on_a_tapered_shape() {
        // Narrow the top face, so a loop around the cube crosses edges of
        // two lengths.
        let mut mesh = cube();
        for p in &mut mesh.positions {
            if p.y > 0. {
                p.x *= 0.5;
            }
        }
        let edge = [0, 1];
        let ends = edge.map(|i| mesh.positions[i as usize]);
        let gaps = |even: bool, flip: bool| -> Vec<f32> {
            let params = Params {
                slide: 0.5,
                even,
                flip,
                ..Default::default()
            };
            let input = Inputs {
                edge: Some(edge),
                ..inputs(BTreeSet::new(), EditMode::Edge)
            };
            let (result, _) = run(ToolKind::LoopCut, &params, &mesh, &input).unwrap();
            // Distance to the side each ring edge starts or ends on.
            let side = if flip { ends[0].x } else { ends[1].x };
            result.positions[mesh.positions.len()..]
                .iter()
                .map(|p| {
                    let width = if p.y > 0. { 0.5 } else { 1. };
                    (side * width - p.x).abs()
                })
                .collect()
        };
        for (flip, expected) in [(false, 0.25), (true, 0.75)] {
            for gap in gaps(true, flip) {
                assert!((gap - expected).abs() < 1e-5, "{flip} {gap}");
            }
        }
        assert!(
            gaps(false, false)
                .iter()
                .any(|gap| (gap - 0.5).abs() < 1e-5)
        );
    }

    #[test]
    fn bevel_inset_and_extrude_respect_their_values() {
        let mesh = cube();
        let edges: BTreeSet<_> = [MeshElement::Edge(mesh.edges()[0])].into();
        let params = Params::default();
        let (beveled, _) = run(
            ToolKind::Bevel,
            &params,
            &mesh,
            &inputs(edges, EditMode::Edge),
        )
        .unwrap();
        assert!(beveled.faces.len() > mesh.faces.len());
        let face: BTreeSet<_> = [MeshElement::Face(0)].into();
        let (inset, selection) = run(
            ToolKind::Inset,
            &params,
            &mesh,
            &inputs(face.clone(), EditMode::Face),
        )
        .unwrap();
        assert_eq!(inset.faces.len(), mesh.faces.len() + 4);
        assert_eq!(selection.faces.len(), 1);
        let (extruded, _) = run(
            ToolKind::ExtrudeIndividual,
            &params,
            &mesh,
            &inputs(face, EditMode::Face),
        )
        .unwrap();
        assert!(extruded.faces.len() > mesh.faces.len());
        let zero = Params {
            width: 0.,
            ..Default::default()
        };
        let edges: BTreeSet<_> = [MeshElement::Edge(mesh.edges()[0])].into();
        assert!(
            run(
                ToolKind::Bevel,
                &zero,
                &mesh,
                &inputs(edges, EditMode::Edge)
            )
            .is_err()
        );
    }

    #[test]
    fn face_tools_take_only_faces_the_selection_outlines() {
        let mesh = cube();
        let inset = |elements: BTreeSet<_>, mode| {
            run(
                ToolKind::Inset,
                &Params::default(),
                &mesh,
                &inputs(elements, mode),
            )
            .map(|(result, _)| result.faces.len())
        };
        let outline: BTreeSet<_> = mesh.faces[0]
            .iter()
            .zip(mesh.faces[0].iter().cycle().skip(1))
            .map(|(&a, &b)| MeshElement::Edge(sorted([a, b])))
            .collect();
        assert_eq!(inset(outline, EditMode::Edge).unwrap(), 10);
        // Four parallel edges touch every corner, but outline no face.
        let ring = mesh
            .select_edge_ring(mesh.edges()[0])
            .unwrap()
            .to_elements(supersolid_core::SelectMode::Edge);
        assert!(inset(ring, EditMode::Edge).is_err());
        let corners = mesh.faces[0].iter().map(|&v| MeshElement::Vertex(v));
        assert_eq!(inset(corners.collect(), EditMode::Vertex).unwrap(), 10);
    }

    #[test]
    fn tool_values_clamp_and_tab_stays_in_the_tool() {
        let mut params = Params::default();
        params.set(ToolParam::Cuts, 400.);
        assert_eq!(params.cuts, 64);
        // Just inside the range the cut accepts.
        params.set(ToolParam::Slide, -3.);
        assert_eq!(params.slide, -0.999);
        assert_eq!(ToolParam::Slide.group(), ToolKind::LoopCut.params());
        assert_eq!(ToolParam::Segments.group(), ToolKind::Bevel.params());
        assert_eq!(ToolParam::Cuts.format(2.), "2");
        assert_eq!(ToolParam::SpinAngle.format(180.), "180°");
        // The angle control offers what the operator accepts.
        params.set(ToolParam::SpinAngle, 360.5);
        assert_eq!(params.spin_angle, 360.);
        params.set(ToolParam::SpinAngle, -720.);
        assert_eq!(params.spin_angle, -360.);
    }
}
