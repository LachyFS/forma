//! The scene edit vocabulary shared by every automation surface: the `solid`
//! CLI, the planned WebMCP tools of the browser build and, later, the app.
//!
//! Each [`Op`] is plain serde data with one stable JSON shape, for example
//! `{"op": "add", "kind": "sphere", "at": [0, 1, 0]}`, and [`apply`] performs
//! it on a [`Scene`]. [`apply_batch`] runs a list of ops as one transaction:
//! the scene changes only if every op succeeds and the result validates.
//!
//! `set` and `material` are generic over serde. The addressed section (an
//! object's transform, its first material, its light or camera data, a part's
//! feature history, or the scene's world, render and view settings) is
//! serialized to JSON, dotted paths such as `material.base_color` are written
//! into it, and the result is deserialized and validated by the core
//! validators. Fields added to [`Material`] or [`Light`] later work without
//! changes here, and a path that does not survive the round trip (a typo, or
//! a field that does not exist) is rejected instead of silently dropped.
//!
//! Core has no CAD kernel: ops that create or edit parts leave them pending
//! (see [`PartData::is_pending`]) and the host regenerates them.
use crate::{
    CameraData, FeatureIssue, FeatureKind, FeatureOperation, Light, LightKind, Material, Mesh,
    ObjectData, PartData, Placement, Primitive, PrimitiveFeature, PrimitiveShape, Scene,
    ShaderKind, Transform,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use glam::{EulerRot, Mat3, Quat, Vec3};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod keyframes;
mod nodes;
mod slots;
pub use keyframes::{
    AnimationInfo, DeleteKeyframeOp, InsertKeyframeOp, SetFrameOp, SetFrameRangeOp,
    SetInterpolationOp,
};
pub use nodes::{
    AddGeometryNodesOp, AddNodeOp, ExposeInputOp, GroupInputInfo, LinkNodesOp, NodeGraphInfo,
    NodeInfo, NodeKindInfo, RemoveNodeOp, SetModifierInputOp, SetNodeOp, SettingInfo, SocketInfo,
    UnlinkNodesOp, node_graph, node_kinds,
};
pub use slots::{
    AddMaterialSlotOp, AssignMaterialSlotOp, MoveMaterialSlotOp, RemoveMaterialSlotOp,
    SelectMaterialSlotOp, SetSlotMaterialOp, resolve_material,
};

/// Dotted-path values for `set`, `material` and `add`.
pub type Values = Map<String, Value>;

/// What a person typed for a key of [`Values`], for those read as something
/// other than text. Text fields take it as typed: read as a number, `2024.10`
/// is 2024.1.
pub type Typed = BTreeMap<String, String>;

/// The target name that addresses scene-level settings in `set`:
/// `world.*`, `render.*` and `view.*` (the scene's view camera).
pub const SCENE_TARGET: &str = "@scene";

/// One scene edit. The JSON tag is `op`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Add(AddOp),
    Set(SetOp),
    Remove(RemoveOp),
    Duplicate(DuplicateOp),
    Rename(RenameOp),
    Parent(ParentOp),
    Material(MaterialOp),
    View(ViewOp),
    InsertKeyframe(InsertKeyframeOp),
    DeleteKeyframe(DeleteKeyframeOp),
    SetFrame(SetFrameOp),
    SetFrameRange(SetFrameRangeOp),
    SetInterpolation(SetInterpolationOp),
    AddGeometryNodes(AddGeometryNodesOp),
    AddNode(AddNodeOp),
    RemoveNode(RemoveNodeOp),
    LinkNodes(LinkNodesOp),
    UnlinkNodes(UnlinkNodesOp),
    SetNode(SetNodeOp),
    ExposeInput(ExposeInputOp),
    SetModifierInput(SetModifierInputOp),
    AddMaterialSlot(AddMaterialSlotOp),
    RemoveMaterialSlot(RemoveMaterialSlotOp),
    MoveMaterialSlot(MoveMaterialSlotOp),
    SetSlotMaterial(SetSlotMaterialOp),
    AssignMaterialSlot(AssignMaterialSlotOp),
    SelectMaterialSlot(SelectMaterialSlotOp),
}

impl Op {
    /// The `op` tag of this operation.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Add(_) => "add",
            Self::Set(_) => "set",
            Self::Remove(_) => "remove",
            Self::Duplicate(_) => "duplicate",
            Self::Rename(_) => "rename",
            Self::Parent(_) => "parent",
            Self::Material(_) => "material",
            Self::View(_) => "view",
            Self::InsertKeyframe(_) => "insert_keyframe",
            Self::DeleteKeyframe(_) => "delete_keyframe",
            Self::SetFrame(_) => "set_frame",
            Self::SetFrameRange(_) => "set_frame_range",
            Self::SetInterpolation(_) => "set_interpolation",
            Self::AddGeometryNodes(_) => "add_geometry_nodes",
            Self::AddNode(_) => "add_node",
            Self::RemoveNode(_) => "remove_node",
            Self::LinkNodes(_) => "link_nodes",
            Self::UnlinkNodes(_) => "unlink_nodes",
            Self::SetNode(_) => "set_node",
            Self::ExposeInput(_) => "expose_input",
            Self::SetModifierInput(_) => "set_modifier_input",
            Self::AddMaterialSlot(_) => "add_material_slot",
            Self::RemoveMaterialSlot(_) => "remove_material_slot",
            Self::MoveMaterialSlot(_) => "move_material_slot",
            Self::SetSlotMaterial(_) => "set_slot_material",
            Self::AssignMaterialSlot(_) => "assign_material_slot",
            Self::SelectMaterialSlot(_) => "select_material_slot",
        }
    }

    /// The object an op addresses, for error messages.
    pub fn target(&self) -> Option<&str> {
        match self {
            Self::Add(op) => op.name.as_deref(),
            Self::Set(SetOp { target, .. })
            | Self::Remove(RemoveOp { target, .. })
            | Self::Duplicate(DuplicateOp { target, .. })
            | Self::Rename(RenameOp { target, .. })
            | Self::Parent(ParentOp { target, .. })
            | Self::Material(MaterialOp { target, .. })
            | Self::InsertKeyframe(InsertKeyframeOp { target, .. })
            | Self::DeleteKeyframe(DeleteKeyframeOp { target, .. })
            | Self::SetInterpolation(SetInterpolationOp { target, .. })
            | Self::AddGeometryNodes(AddGeometryNodesOp { target, .. })
            | Self::AddNode(AddNodeOp { target, .. })
            | Self::RemoveNode(RemoveNodeOp { target, .. })
            | Self::LinkNodes(LinkNodesOp { target, .. })
            | Self::UnlinkNodes(UnlinkNodesOp { target, .. })
            | Self::SetNode(SetNodeOp { target, .. })
            | Self::ExposeInput(ExposeInputOp { target, .. })
            | Self::SetModifierInput(SetModifierInputOp { target, .. })
            | Self::AddMaterialSlot(AddMaterialSlotOp { target, .. })
            | Self::RemoveMaterialSlot(RemoveMaterialSlotOp { target, .. })
            | Self::MoveMaterialSlot(MoveMaterialSlotOp { target, .. })
            | Self::SetSlotMaterial(SetSlotMaterialOp { target, .. })
            | Self::AssignMaterialSlot(AssignMaterialSlotOp { target, .. })
            | Self::SelectMaterialSlot(SelectMaterialSlotOp { target, .. }) => Some(target),
            Self::View(_) | Self::SetFrame(_) | Self::SetFrameRange(_) => None,
        }
    }
}

/// Every `op` tag understood by [`apply`], in documentation order.
pub const OP_NAMES: [&str; 27] = [
    "add",
    "set",
    "remove",
    "duplicate",
    "rename",
    "parent",
    "material",
    "view",
    "insert_keyframe",
    "delete_keyframe",
    "set_frame",
    "set_frame_range",
    "set_interpolation",
    "add_geometry_nodes",
    "add_node",
    "remove_node",
    "link_nodes",
    "unlink_nodes",
    "set_node",
    "expose_input",
    "set_modifier_input",
    "add_material_slot",
    "remove_material_slot",
    "move_material_slot",
    "set_slot_material",
    "assign_material_slot",
    "select_material_slot",
];

/// A length or scale given as one number (uniform) or `[x, y, z]`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum Extent {
    Uniform(f32),
    Axes([f32; 3]),
}

impl Extent {
    pub fn vec3(self) -> Vec3 {
        match self {
            Self::Uniform(value) => Vec3::splat(value),
            Self::Axes(axes) => Vec3::from_array(axes),
        }
    }
}

/// What `add` creates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum AddKind {
    #[default]
    Cube,
    Sphere,
    Cylinder,
    Torus,
    Plane,
    Cone,
    PartBox,
    PartCylinder,
    PartSphere,
    Light,
    Camera,
    Empty,
}

impl AddKind {
    pub const ALL: [Self; 12] = [
        Self::Cube,
        Self::Sphere,
        Self::Cylinder,
        Self::Torus,
        Self::Plane,
        Self::Cone,
        Self::PartBox,
        Self::PartCylinder,
        Self::PartSphere,
        Self::Light,
        Self::Camera,
        Self::Empty,
    ];

    /// The JSON and command-line spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::Cube => "cube",
            Self::Sphere => "sphere",
            Self::Cylinder => "cylinder",
            Self::Torus => "torus",
            Self::Plane => "plane",
            Self::Cone => "cone",
            Self::PartBox => "part-box",
            Self::PartCylinder => "part-cylinder",
            Self::PartSphere => "part-sphere",
            Self::Light => "light",
            Self::Camera => "camera",
            Self::Empty => "empty",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cube => "Cube",
            Self::Sphere => "Sphere",
            Self::Cylinder => "Cylinder",
            Self::Torus => "Torus",
            Self::Plane => "Plane",
            Self::Cone => "Cone",
            Self::PartBox => "Box",
            Self::PartCylinder => "Cylinder part",
            Self::PartSphere => "Sphere part",
            Self::Light => "Light",
            Self::Camera => "Camera",
            Self::Empty => "Empty",
        }
    }

    /// Whether the new object has a material slot.
    pub fn has_material(self) -> bool {
        !matches!(self, Self::Light | Self::Camera | Self::Empty)
    }
}

impl std::str::FromStr for AddKind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
            .ok_or_else(|| {
                anyhow!(
                    "Unknown kind `{value}` · expected one of {}",
                    Self::ALL.map(Self::name).join(", ")
                )
            })
    }
}

/// The light type of `add` with `kind: "light"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LightType {
    #[default]
    Point,
    Spot,
    Area,
    Sun,
}

impl LightType {
    fn kind(self) -> LightKind {
        match self {
            Self::Point => LightKind::Point,
            Self::Spot => LightKind::Spot,
            Self::Area => LightKind::Area,
            Self::Sun => LightKind::Sun,
        }
    }

    /// Sensible starting values. Point, spot and area energies are watts and
    /// sun energy is irradiance in W/m², as in Blender. Areas start as a
    /// 1 m square and suns with Blender's 0.526 degree disk.
    pub fn default_light(self) -> Light {
        let base = Light {
            kind: self.kind(),
            ..Light::default()
        };
        match self {
            Self::Point | Self::Spot => Light {
                energy: 1000.0,
                radius: 0.1,
                ..base
            },
            Self::Area => Light {
                energy: 500.0,
                width: 1.0,
                height: 1.0,
                ..base
            },
            Self::Sun => Light {
                energy: 3.0,
                ..base
            },
        }
    }
}

/// Create an object. `at` is a world-space position and `rotate` XYZ Euler
/// angles in degrees; `size` sets the bounding size in metres (one number
/// fits the largest dimension). Cameras and lights can aim with `look_at`.
/// `values` are applied afterwards exactly like `set`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AddOp {
    pub kind: AddKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f32; 3]>,
    /// Degrees, XYZ Euler order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<Extent>,
    /// Bounding size in metres. Meshes bake it into their vertices; parts
    /// turn it into feature parameters; point and spot lights use half of
    /// it as radius; area lights take it as width (x) and height (z).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Extent>,
    /// Aim a camera (local -Z) or light (local -Y) at this world point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look_at: Option<[f32; 3]>,
    /// Parent object; the world placement given by `at` is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Light type for `kind: "light"` (default point).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<LightType>,
    /// Material preset for meshes and parts (see [`material_presets`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub values: Values,
}

/// Write dotted paths into an object (or `@scene`). Keys start with a
/// section: `name`, `visible`, `selectable`, `transform`, `material`,
/// `light`, `camera`, `empty`, `part`; for `@scene`: `world`, `render`,
/// `view`. `transform.rotation_deg` takes degrees.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetOp {
    pub target: String,
    pub values: Values,
}

/// Delete an object. Children keep their world placement unless
/// `children` deletes them too. Data blocks left without users are purged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RemoveOp {
    pub target: String,
    #[serde(default)]
    pub children: bool,
}

/// Copy an object. A normal duplicate owns copies of its mesh, material and
/// part data; `linked` shares them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DuplicateOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub linked: bool,
    /// Local translation of the copy; by default it is offset by
    /// (0.4, 0, 0.4) like the editor's duplicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f32; 3]>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RenameOp {
    pub target: String,
    pub name: String,
}

/// Parent `target` under `parent`, or clear its parent with `null`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ParentOp {
    pub target: String,
    #[serde(default)]
    pub parent: Option<String>,
    /// Keep the world placement (default). Otherwise the local transform is
    /// kept and the object moves with the new parent space.
    #[serde(default = "default_true")]
    pub keep_transform: bool,
}

impl Default for ParentOp {
    fn default() -> Self {
        Self {
            target: String::new(),
            parent: None,
            keep_transform: true,
        }
    }
}

/// Edit the material in one of an object's slots (the first by default):
/// apply a preset, then `values` (keys relative to the material, such as
/// `specular_roughness`). A preset replaces the whole surface response and
/// keeps image textures, mapping and custom code. `single_user` first gives
/// the object a private copy when the material is shared.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MaterialOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub values: Values,
    #[serde(default)]
    pub single_user: bool,
    /// The material slot to edit (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<usize>,
}

/// Move the scene's view camera, the camera `solid render` uses by
/// default. Steps apply in order: `fov`, `orthographic`, `from`/`to`,
/// `yaw`/`pitch`, then `frame`, which fits the view to visible geometry
/// (or to `objects`) keeping the viewing direction.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ViewOp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<[f32; 3]>,
    /// Orbit angles in degrees around the target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yaw: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch: Option<f32>,
    /// Vertical field of view in degrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fov: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orthographic: Option<bool>,
    #[serde(default)]
    pub frame: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<String>,
    /// Image aspect ratio used for framing (default 16:9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect: Option<f32>,
}

fn default_true() -> bool {
    true
}

/// What an op did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub op: String,
    /// The object created or edited, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Paths that were written, in the order given.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    /// Notices a caller should show: shared data, pending parts and so on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The material slot a slot op added, moved, edited or selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<usize>,
    /// Faces a slot op assigned or selected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faces: Vec<usize>,
}

impl Outcome {
    fn new(op: &str) -> Self {
        Self {
            op: op.into(),
            ..Self::default()
        }
    }

    fn object(op: &str, scene: &Scene, id: u64) -> Self {
        Self {
            op: op.into(),
            id: Some(id),
            name: scene.object(id).map(|object| object.name.clone()),
            ..Self::default()
        }
    }
}

/// A failed op in a batch: its position and the reason.
#[derive(Debug)]
pub struct BatchError {
    pub index: usize,
    pub op: String,
    pub error: anyhow::Error,
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "op {} ({}): {:#}", self.index, self.op, self.error)
    }
}

impl std::error::Error for BatchError {}

/// Apply one op. The scene is unchanged when it fails.
pub fn apply(scene: &mut Scene, op: &Op) -> Result<Outcome> {
    apply_typed(scene, op, &Typed::new())
}

/// [`apply`] for an op whose `values` were typed by a person.
pub fn apply_typed(scene: &mut Scene, op: &Op, typed: &Typed) -> Result<Outcome> {
    let mut staged = scene.clone();
    let outcome = apply_op(&mut staged, op, typed)?;
    *scene = staged;
    Ok(outcome)
}

/// Apply ops in order as one transaction: every op must succeed and the
/// scene must validate after each, or the scene is left unchanged.
pub fn apply_batch(scene: &mut Scene, ops: &[Op]) -> Result<Vec<Outcome>, BatchError> {
    let mut staged = scene.clone();
    let mut outcomes = Vec::with_capacity(ops.len());
    for (index, op) in ops.iter().enumerate() {
        match apply_staged(&mut staged, op) {
            Ok(outcome) => outcomes.push(outcome),
            Err(error) => {
                return Err(BatchError {
                    index,
                    op: op.name().into(),
                    error,
                });
            }
        }
    }
    *scene = staged;
    Ok(outcomes)
}

/// Apply an op to a scene the caller is prepared to discard on error.
pub fn apply_staged(scene: &mut Scene, op: &Op) -> Result<Outcome> {
    apply_op(scene, op, &Typed::new())
}

fn apply_op(scene: &mut Scene, op: &Op, typed: &Typed) -> Result<Outcome> {
    let outcome = match op {
        Op::Add(op) => add(scene, op, typed),
        Op::Set(op) => set(scene, &op.target, &op.values, typed).map(|mut outcome| {
            outcome
                .notes
                .extend(keyframes::animated_note(scene, &op.target, &op.values));
            outcome
        }),
        Op::Remove(op) => remove(scene, op),
        Op::Duplicate(op) => duplicate(scene, op),
        Op::Rename(op) => rename(scene, op),
        Op::Parent(op) => parent(scene, op),
        Op::Material(op) => material(scene, op, typed),
        Op::View(op) => view(scene, op),
        Op::InsertKeyframe(op) => keyframes::insert_keyframe(scene, op),
        Op::DeleteKeyframe(op) => keyframes::delete_keyframe(scene, op),
        Op::SetFrame(op) => keyframes::set_frame(scene, op),
        Op::SetFrameRange(op) => keyframes::set_frame_range(scene, op),
        Op::SetInterpolation(op) => keyframes::set_interpolation(scene, op),
        Op::AddGeometryNodes(op) => nodes::add_geometry_nodes(scene, op),
        Op::AddNode(op) => nodes::add_node(scene, op),
        Op::RemoveNode(op) => nodes::remove_node(scene, op),
        Op::LinkNodes(op) => nodes::link_nodes(scene, op),
        Op::UnlinkNodes(op) => nodes::unlink_nodes(scene, op),
        Op::SetNode(op) => nodes::set_node(scene, op),
        Op::ExposeInput(op) => nodes::expose_input(scene, op),
        Op::SetModifierInput(op) => nodes::set_modifier_input(scene, op),
        Op::AddMaterialSlot(op) => slots::add_material_slot(scene, op),
        Op::RemoveMaterialSlot(op) => slots::remove_material_slot(scene, op),
        Op::MoveMaterialSlot(op) => slots::move_material_slot(scene, op),
        Op::SetSlotMaterial(op) => slots::set_slot_material(scene, op),
        Op::AssignMaterialSlot(op) => slots::assign_material_slot(scene, op),
        Op::SelectMaterialSlot(op) => slots::select_material_slot(scene, op),
    }?;
    scene
        .validate()
        .context("The edit would leave an invalid scene")?;
    Ok(outcome)
}

/// Resolve an object by exact name, then by numeric id.
pub fn resolve(scene: &Scene, target: &str) -> Result<u64> {
    let named: Vec<u64> = scene
        .objects
        .iter()
        .filter(|object| object.name == target)
        .map(|object| object.id)
        .collect();
    match named.as_slice() {
        [id] => return Ok(*id),
        [] => {}
        ids => {
            let list: Vec<String> = ids.iter().take(8).map(|id| format!("#{id}")).collect();
            bail!(
                "{} objects are named `{target}` ({}{}) · target one by id, e.g. `#{}`, or rename them",
                ids.len(),
                list.join(", "),
                if ids.len() > 8 { ", ..." } else { "" },
                ids[0]
            );
        }
    }
    let trimmed = target.trim().trim_start_matches('#');
    if let Ok(id) = trimmed.parse::<u64>()
        && scene.object(id).is_some()
    {
        return Ok(id);
    }
    let lower = target.to_lowercase();
    let mut similar: Vec<&str> = scene
        .objects
        .iter()
        .map(|object| object.name.as_str())
        .filter(|name| {
            let name = name.to_lowercase();
            !lower.is_empty() && (name.contains(&lower) || lower.contains(&name))
        })
        .take(5)
        .collect();
    if similar.is_empty() {
        similar = scene
            .objects
            .iter()
            .map(|object| object.name.as_str())
            .take(8)
            .collect();
        if similar.is_empty() {
            bail!("No object named `{target}` · the scene has no objects");
        }
        bail!(
            "No object named `{target}` · objects include: {}",
            similar.join(", ")
        );
    }
    bail!(
        "No object named `{target}` · did you mean: {}?",
        similar.join(", ")
    )
}

// ---------------------------------------------------------------- add

fn add(scene: &mut Scene, op: &AddOp, typed: &Typed) -> Result<Outcome> {
    let name = op.name.clone().unwrap_or_else(|| op.kind.label().into());
    if op.name.is_some() {
        ensure_name_free(scene, &name)?;
    }
    if op.light.is_some() && op.kind != AddKind::Light {
        bail!("`light` only applies to kind `light`");
    }
    if op.preset.is_some() && !op.kind.has_material() {
        bail!("Kind `{}` has no material for a preset", op.kind.name());
    }
    if op.look_at.is_some() && !matches!(op.kind, AddKind::Light | AddKind::Camera) {
        bail!("`look_at` only aims cameras and lights");
    }
    let mut notes = Vec::new();
    let id = match op.kind {
        AddKind::Cube => add_mesh(scene, &name, Mesh::primitive(Primitive::Cube), op.size)?,
        AddKind::Sphere => add_mesh(scene, &name, Mesh::primitive(Primitive::Sphere), op.size)?,
        AddKind::Cylinder => add_mesh(scene, &name, Mesh::primitive(Primitive::Cylinder), op.size)?,
        AddKind::Torus => add_mesh(scene, &name, Mesh::primitive(Primitive::Torus), op.size)?,
        AddKind::Plane => add_mesh(scene, &name, Mesh::primitive(Primitive::Plane), op.size)?,
        AddKind::Cone => add_mesh(scene, &name, cone_mesh(32), op.size)?,
        AddKind::PartBox | AddKind::PartCylinder | AddKind::PartSphere => {
            let shape = part_shape(op.kind, op.size)?;
            let mut part = PartData::new(0, &name);
            part.push_feature(
                shape.label(),
                FeatureKind::Primitive(PrimitiveFeature {
                    shape,
                    placement: Placement::default(),
                    operation: FeatureOperation::Join,
                }),
            );
            notes.push("Part needs regeneration before it renders or exports".into());
            scene.add_part(&name, part)?
        }
        AddKind::Light => {
            let mut light = op.light.unwrap_or_default().default_light();
            if let Some(size) = op.size {
                match light.kind {
                    LightKind::Sun => bail!(
                        "A sun has no size · set `light.sun_angle`, its angular diameter in radians"
                    ),
                    LightKind::Area => {
                        let [x, _, z] = match size {
                            Extent::Uniform(s) => [s; 3],
                            Extent::Axes(axes) => axes,
                        };
                        ensure!(
                            x.is_finite() && z.is_finite() && x > 0.0 && z > 0.0,
                            "An area light needs a positive width (x) and height (z)"
                        );
                        light.width = x;
                        light.height = z;
                    }
                    _ => light.radius = largest(size)? * 0.5,
                }
            }
            scene.add_light(&name, light)?
        }
        AddKind::Camera => {
            if op.size.is_some() {
                bail!("Cameras have no size · set `camera.focal_length_mm` instead");
            }
            scene.add_camera(&name, CameraData::default())?
        }
        AddKind::Empty => {
            let id = scene.add_empty(&name)?;
            if let Some(size) = op.size {
                let size = largest(size)?;
                if let Some(ObjectData::Empty { display_size }) =
                    scene.object_mut(id).map(|object| &mut object.data)
                {
                    *display_size = size;
                }
            }
            id
        }
    };
    {
        let object = scene.object_mut(id).context("The new object is missing")?;
        if let Some(at) = op.at {
            object.transform.translation = finite_vec(at, "at")?;
        }
        if let Some(rotate) = op.rotate {
            object.transform.rotation = finite_vec(rotate, "rotate")?
                .to_array()
                .map(f32::to_radians)
                .into();
        }
        if let Some(scale) = op.scale {
            object.transform.scale = finite_vec(scale.vec3().to_array(), "scale")?;
        }
        if let Some(target) = op.look_at {
            let target = finite_vec(target, "look_at")?;
            let forward = target - object.transform.translation;
            ensure!(
                forward.length() > 1.0e-6,
                "`look_at` must differ from the object's position"
            );
            object.transform.rotation = if op.kind == AddKind::Camera {
                camera_rotation(forward)
            } else {
                light_rotation(forward)
            };
        }
    }
    if let Some(preset) = &op.preset {
        let mut outcome = material_on(
            scene,
            id,
            &MaterialOp {
                preset: Some(preset.clone()),
                ..MaterialOp::default()
            },
            typed,
        )?;
        notes.append(&mut outcome.notes);
    }
    if !op.values.is_empty() {
        let mut outcome = set_on(scene, Subject::Object(id), &op.values, typed)?;
        notes.append(&mut outcome.notes);
    }
    if let Some(parent_name) = &op.parent {
        let parent = resolve(scene, parent_name)?;
        scene.set_parent(id, Some(parent), true)?;
    }
    let mut outcome = Outcome::object("add", scene, id);
    outcome.notes = notes;
    Ok(outcome)
}

fn add_mesh(scene: &mut Scene, name: &str, mut mesh: Mesh, size: Option<Extent>) -> Result<u64> {
    if let Some(size) = size {
        resize_mesh(&mut mesh, size)?;
    }
    let mesh_id = scene.create_mesh_data(name, mesh)?;
    let material_id = scene.create_material_data(name, Material::default())?;
    scene.instantiate_mesh(name, mesh_id, vec![material_id])
}

/// Scale a mesh about its origin so its bounds measure `size`. One number
/// fits the largest dimension and keeps proportions.
fn resize_mesh(mesh: &mut Mesh, size: Extent) -> Result<()> {
    let (min, max) = mesh_bounds(&mesh.positions).context("The mesh has no vertices")?;
    let extent = max - min;
    let factor = match size {
        Extent::Uniform(value) => {
            ensure!(
                value.is_finite() && value > 0.0,
                "`size` must be a positive number of metres"
            );
            Vec3::splat(value / extent.max_element().max(1.0e-9))
        }
        Extent::Axes(axes) => {
            let axes = Vec3::from_array(axes);
            ensure!(
                axes.is_finite() && axes.min_element() >= 0.0,
                "`size` must be non-negative metres"
            );
            Vec3::new(
                axis_factor(axes.x, extent.x)?,
                axis_factor(axes.y, extent.y)?,
                axis_factor(axes.z, extent.z)?,
            )
        }
    };
    for position in &mut mesh.positions {
        *position *= factor;
    }
    Ok(())
}

fn axis_factor(size: f32, extent: f32) -> Result<f32> {
    if extent <= 1.0e-9 {
        // A flat axis (a plane's thickness) stays flat.
        return Ok(1.0);
    }
    ensure!(size > 0.0, "`size` must be positive on every non-flat axis");
    Ok(size / extent)
}

fn mesh_bounds(points: &[Vec3]) -> Option<(Vec3, Vec3)> {
    let first = *points.first()?;
    Some(
        points
            .iter()
            .fold((first, first), |(min, max), &p| (min.min(p), max.max(p))),
    )
}

fn largest(size: Extent) -> Result<f32> {
    let value = size.vec3().max_element();
    ensure!(
        value.is_finite() && value > 0.0,
        "`size` must be a positive number of metres"
    );
    Ok(value)
}

fn part_shape(kind: AddKind, size: Option<Extent>) -> Result<PrimitiveShape> {
    let size = size.map(Extent::vec3);
    if let Some(size) = size {
        ensure!(
            size.is_finite() && size.min_element() > 0.0,
            "`size` must be positive metres"
        );
    }
    Ok(match kind {
        AddKind::PartBox => PrimitiveShape::Box {
            size: size.unwrap_or(Vec3::splat(2.0)),
        },
        AddKind::PartCylinder => {
            let size = size.unwrap_or(Vec3::splat(2.0));
            PrimitiveShape::Cylinder {
                radius: size.x.max(size.z) * 0.5,
                height: size.y,
            }
        }
        AddKind::PartSphere => PrimitiveShape::Sphere {
            radius: size.map_or(1.0, |size| size.max_element() * 0.5),
        },
        _ => unreachable!("not a part kind"),
    })
}

/// A cone of radius 1 and height 2 centred on the origin, axis +Y, matching
/// the proportions of the cylinder primitive.
pub fn cone_mesh(segments: u32) -> Mesh {
    let segments = segments.max(3);
    let mut positions: Vec<Vec3> = (0..segments)
        .map(|segment| {
            let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
            Vec3::new(phi.cos(), -1.0, phi.sin())
        })
        .collect();
    let apex = positions.len() as u32;
    positions.push(Vec3::Y);
    let mut faces: Vec<Vec<u32>> = (0..segments)
        .map(|s| vec![s, apex, (s + 1) % segments])
        .collect();
    faces.push((0..segments).collect());
    Mesh::new(positions, faces)
}

/// Euler angles turning a camera's local -Z towards `forward`, +Y up.
fn camera_rotation(forward: Vec3) -> Vec3 {
    let back = -forward.normalize();
    let hint = if back.cross(Vec3::Y).length_squared() < 1.0e-8 {
        Vec3::NEG_Z
    } else {
        Vec3::Y
    };
    let right = hint.cross(back).normalize();
    let up = back.cross(right);
    euler(Mat3::from_cols(right, up, back))
}

/// Euler angles turning a light's local -Y (its emitting direction) towards
/// `forward`.
fn light_rotation(forward: Vec3) -> Vec3 {
    let y = -forward.normalize();
    let hint = if y.cross(Vec3::Z).length_squared() < 1.0e-8 {
        Vec3::X
    } else {
        Vec3::Z
    };
    let x = y.cross(hint).normalize();
    let z = x.cross(y);
    euler(Mat3::from_cols(x, y, z))
}

fn euler(basis: Mat3) -> Vec3 {
    let (x, y, z) = Quat::from_mat3(&basis).normalize().to_euler(EulerRot::XYZ);
    Vec3::new(x, y, z)
}

fn finite_vec(values: [f32; 3], what: &str) -> Result<Vec3> {
    let vector = Vec3::from_array(values);
    ensure!(vector.is_finite(), "`{what}` must be three finite numbers");
    Ok(vector)
}

// ---------------------------------------------------------------- set

/// One addressable part of an object or of the scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Section {
    Name,
    Visible,
    RenderVisible,
    Selectable,
    Transform,
    Material,
    Light,
    Camera,
    Empty,
    Part,
    World,
    Render,
    View,
}

impl Section {
    fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Visible => "visible",
            Self::RenderVisible => "render_visible",
            Self::Selectable => "selectable",
            Self::Transform => "transform",
            Self::Material => "material",
            Self::Light => "light",
            Self::Camera => "camera",
            Self::Empty => "empty",
            Self::Part => "part",
            Self::World => "world",
            Self::Render => "render",
            Self::View => "view",
        }
    }
}

const OBJECT_SECTIONS: [Section; 10] = [
    Section::Name,
    Section::Visible,
    Section::RenderVisible,
    Section::Selectable,
    Section::Transform,
    Section::Material,
    Section::Light,
    Section::Camera,
    Section::Empty,
    Section::Part,
];
const SCENE_SECTIONS: [Section; 3] = [Section::World, Section::Render, Section::View];

/// Who `set` is editing.
#[derive(Clone, Copy)]
enum Subject {
    Scene,
    Object(u64),
}

fn set(scene: &mut Scene, target: &str, values: &Values, typed: &Typed) -> Result<Outcome> {
    let subject = if target == SCENE_TARGET {
        Subject::Scene
    } else {
        Subject::Object(resolve(scene, target)?)
    };
    set_on(scene, subject, values, typed)
}

/// [`set`] for a target that is already known. Ops that hold an id must not
/// pass it on as a target: names come first there, and `12` or `#12` may be
/// another object's name.
fn set_on(scene: &mut Scene, subject: Subject, values: &Values, typed: &Typed) -> Result<Outcome> {
    ensure!(!values.is_empty(), "Nothing to set · give key=value pairs");
    let mut sections: BTreeMap<Section, Value> = BTreeMap::new();
    let mut written: Vec<(Section, Vec<String>, Value, bool, String)> = Vec::new();
    for (key, value) in values {
        let (section, path, value) = parse_key(scene, subject, key, value)?;
        let json = match sections.get_mut(&section) {
            Some(json) => json,
            None => {
                let json = read_section(scene, subject, section)?;
                sections.entry(section).or_insert(json)
            }
        };
        if let Some(writes) = split_emission(json, section, &path, &value)
            .with_context(|| format!("Invalid value for `{key}`"))?
        {
            for (path, value) in writes {
                write_path(json, &path, value.clone())?;
                written.push((section, path, value, true, key.clone()));
            }
            continue;
        }
        let path = resolve_alias(json, section, path);
        let existing = lookup(json, &path);
        let existed = existing.is_some();
        // A name is text whatever was typed. In other fields null, a list or
        // an object may replace text: some hold a choice, and its other forms
        // are not text.
        let plain = section == Section::Name || value.is_number() || value.is_boolean();
        let value = match typed.get(key) {
            Some(text) if plain && existing.is_some_and(Value::is_string) => {
                Value::String(text.clone())
            }
            _ => coerce(existing, value).with_context(|| format!("Invalid value for `{key}`"))?,
        };
        write_path(json, &path, value.clone()).with_context(|| format!("Cannot set `{key}`"))?;
        written.push((section, path, value, existed, key.clone()));
    }
    let mut notes = Vec::new();
    for (section, json) in &sections {
        let canonical = write_section(scene, subject, *section, json.clone(), &mut notes)
            .with_context(|| {
                let keys: Vec<_> = written
                    .iter()
                    .filter(|entry| entry.0 == *section)
                    .map(|entry| entry.4.as_str())
                    .collect();
                format!("Rejected {}", keys.join(", "))
            })?;
        for (_, path, value, existed, key) in written.iter().filter(|entry| entry.0 == *section) {
            let stored = lookup(canonical.as_ref().unwrap_or(json), path);
            if !stored.is_some_and(|stored| approx_eq(stored, value)) {
                if !existed {
                    bail!(
                        "`{key}` is not a field of {} · known fields: {}",
                        section.key(),
                        field_names(canonical.as_ref().unwrap_or(json)).join(", ")
                    );
                }
                bail!("`{key}` did not keep the value {value} · check its type");
            }
        }
    }
    let mut outcome = match subject {
        Subject::Scene => Outcome::new("set"),
        Subject::Object(id) => Outcome::object("set", scene, id),
    };
    outcome.changed = values.keys().cloned().collect();
    outcome.notes = notes;
    Ok(outcome)
}

fn parse_key(
    scene: &Scene,
    subject: Subject,
    key: &str,
    value: &Value,
) -> Result<(Section, Vec<String>, Value)> {
    let mut segments: Vec<String> = key.split('.').map(str::to_owned).collect();
    ensure!(
        segments.iter().all(|segment| !segment.is_empty()),
        "Invalid key `{key}`"
    );
    let allowed: &[Section] = match subject {
        Subject::Scene => &SCENE_SECTIONS,
        Subject::Object(_) => &OBJECT_SECTIONS,
    };
    let head = segments.remove(0);
    let section = allowed
        .iter()
        .copied()
        .find(|section| section.key() == head)
        .ok_or_else(|| {
            let names: Vec<_> = allowed.iter().map(|section| section.key()).collect();
            let hint = match subject {
                Subject::Scene => String::new(),
                Subject::Object(_) if SCENE_SECTIONS.iter().any(|s| s.key() == head) => {
                    format!(" · `{head}` is scene-level: use the target {SCENE_TARGET}")
                }
                Subject::Object(_) => String::new(),
            };
            anyhow!(
                "Unknown key `{key}` · keys start with one of: {}{hint}",
                names.join(", ")
            )
        })?;
    let mut value = value.clone();
    // Degrees are friendlier to type than radians.
    if section == Section::Transform && segments.first().is_some_and(|s| s == "rotation_deg") {
        segments[0] = "rotation".into();
        value = map_numbers(&value, f64::to_radians)
            .context("`transform.rotation_deg` takes numbers in degrees")?;
    }
    if let Subject::Object(id) = subject {
        let object = scene.object(id).context("Object does not exist")?;
        let fits = match section {
            Section::Material => !object.data.material_ids().is_empty(),
            Section::Light => matches!(object.data, ObjectData::Light { .. }),
            Section::Camera => matches!(object.data, ObjectData::Camera { .. }),
            Section::Empty => matches!(object.data, ObjectData::Empty { .. }),
            Section::Part => object.is_part(),
            _ => true,
        };
        ensure!(
            fits,
            "`{}` does not apply to {} `{}` (a {})",
            section.key(),
            article(object.kind()),
            object.name,
            object.kind()
        );
    }
    Ok((section, segments, value))
}

fn article(kind: &str) -> &'static str {
    if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    }
}

fn read_section(scene: &Scene, subject: Subject, section: Section) -> Result<Value> {
    let value = match (subject, section) {
        (Subject::Scene, Section::World) => serde_json::to_value(&scene.world)?,
        (Subject::Scene, Section::Render) => serde_json::to_value(&scene.render)?,
        (Subject::Scene, Section::View) => serde_json::to_value(scene.camera)?,
        (Subject::Object(id), section) => {
            let object = scene.object(id).context("Object does not exist")?;
            match section {
                Section::Name => Value::String(object.name.clone()),
                Section::Visible => Value::Bool(object.visible),
                Section::RenderVisible => Value::Bool(object.render_visible),
                Section::Selectable => Value::Bool(object.selectable),
                Section::Transform => serde_json::to_value(object.transform)?,
                Section::Material => serde_json::to_value(
                    scene
                        .object_material(id)
                        .context("The object has no material")?,
                )?,
                Section::Light => match &object.data {
                    ObjectData::Light { light } => serde_json::to_value(light)?,
                    _ => bail!("Not a light"),
                },
                Section::Camera => match &object.data {
                    ObjectData::Camera { camera } => serde_json::to_value(camera)?,
                    _ => bail!("Not a camera"),
                },
                Section::Empty => match &object.data {
                    ObjectData::Empty { display_size } => json!({ "display_size": display_size }),
                    _ => bail!("Not an empty"),
                },
                Section::Part => serde_json::to_value(
                    scene.object_part(id).context("The object is not a part")?,
                )?,
                _ => bail!("`{}` is scene-level", section.key()),
            }
        }
        (Subject::Scene, section) => bail!("`{}` needs an object target", section.key()),
    };
    Ok(value)
}

/// Install an edited section. Returns its canonical JSON (after the type's
/// own deserialization) for the round-trip check.
fn write_section(
    scene: &mut Scene,
    subject: Subject,
    section: Section,
    json: Value,
    notes: &mut Vec<String>,
) -> Result<Option<Value>> {
    fn decode<T: DeserializeOwned + Serialize>(json: Value) -> Result<(T, Value)> {
        let value: T = serde_json::from_value(json).map_err(|error| anyhow!("{error}"))?;
        let canonical = serde_json::to_value(&value)?;
        Ok((value, canonical))
    }
    match (subject, section) {
        (Subject::Scene, Section::World) => {
            let (world, canonical) = decode(json)?;
            scene.world = world;
            Ok(Some(canonical))
        }
        (Subject::Scene, Section::Render) => {
            let (render, canonical) = decode(json)?;
            scene.render = render;
            Ok(Some(canonical))
        }
        (Subject::Scene, Section::View) => {
            let (camera, canonical) = decode(json)?;
            scene.camera = camera;
            Ok(Some(canonical))
        }
        (Subject::Object(id), section) => match section {
            Section::Name => {
                let name = json.as_str().context("`name` must be a string")?.to_owned();
                rename_object(scene, id, &name)?;
                Ok(Some(Value::String(name)))
            }
            Section::Visible | Section::RenderVisible | Section::Selectable => {
                let flag = json.as_bool().context("Expected true or false")?;
                let object = scene.object_mut(id).context("Object does not exist")?;
                match section {
                    Section::Visible => object.visible = flag,
                    Section::RenderVisible => object.render_visible = flag,
                    _ => object.selectable = flag,
                }
                Ok(Some(Value::Bool(flag)))
            }
            Section::Transform => {
                let (transform, canonical): (Transform, _) = decode(json)?;
                scene
                    .object_mut(id)
                    .context("Object does not exist")?
                    .transform = transform;
                Ok(Some(canonical))
            }
            Section::Material => {
                let (material, canonical): (Material, _) = decode(json)?;
                material.validate()?;
                let material_id = *scene
                    .object(id)
                    .context("Object does not exist")?
                    .data
                    .material_ids()
                    .first()
                    .context("The object has no material")?;
                let users = scene.material_users(material_id);
                if users > 1 {
                    notes.push(format!(
                        "Material `{}` is shared by {users} objects; all of them changed",
                        scene.material(material_id).map_or("", |m| m.name.as_str())
                    ));
                }
                scene
                    .material_mut(material_id)
                    .context("Material data does not exist")?
                    .material = material;
                Ok(Some(canonical))
            }
            Section::Light => {
                let (light, canonical): (Light, _) = decode(json)?;
                match &mut scene.object_mut(id).context("Object does not exist")?.data {
                    ObjectData::Light { light: target } => *target = light,
                    _ => bail!("Not a light"),
                }
                Ok(Some(canonical))
            }
            Section::Camera => {
                let (camera, canonical): (CameraData, _) = decode(json)?;
                match &mut scene.object_mut(id).context("Object does not exist")?.data {
                    ObjectData::Camera { camera: target } => *target = camera,
                    _ => bail!("Not a camera"),
                }
                Ok(Some(canonical))
            }
            Section::Empty => {
                #[derive(Serialize, Deserialize)]
                #[serde(deny_unknown_fields)]
                struct EmptyData {
                    display_size: f32,
                }
                let (empty, canonical): (EmptyData, _) = decode(json)?;
                match &mut scene.object_mut(id).context("Object does not exist")?.data {
                    ObjectData::Empty { display_size } => *display_size = empty.display_size,
                    _ => bail!("Not an empty"),
                }
                Ok(Some(canonical))
            }
            Section::Part => {
                let (mut part, _): (PartData, Value) = decode(json)?;
                let part_id = scene
                    .object(id)
                    .and_then(|object| object.part_id())
                    .context("The object is not a part")?;
                ensure!(part.id == part_id, "`part.id` cannot change");
                if let Some(before) = scene.part(part_id) {
                    part.follow_moved_faces(before);
                }
                part.restamp();
                part.validate()?;
                let pending = scene
                    .part(part_id)
                    .is_some_and(|old| old.stamp != part.stamp);
                *scene
                    .part_mut(part_id)
                    .context("Part data does not exist")? = part;
                if pending {
                    notes.push("Part needs regeneration before it renders or exports".into());
                }
                let canonical = serde_json::to_value(scene.part(part_id))?;
                Ok(Some(canonical))
            }
            _ => bail!("`{}` is scene-level", section.key()),
        },
        (Subject::Scene, section) => bail!("`{}` needs an object target", section.key()),
    }
}

/// Pre-OpenPBR material names, accepted as input for the OpenPBR fields so
/// older scripts keep working. Output always uses the OpenPBR names. The
/// classic RGB `emission` radiance is handled by [`split_emission`].
pub const MATERIAL_ALIASES: [(&str, &str); 3] = [
    ("metallic", "base_metalness"),
    ("roughness", "specular_roughness"),
    ("ior", "specular_ior"),
];

fn resolve_alias(json: &Value, section: Section, path: Vec<String>) -> Vec<String> {
    if section != Section::Material || path.is_empty() || lookup(json, &path[..1]).is_some() {
        return path;
    }
    for (classic, openpbr) in MATERIAL_ALIASES {
        if path[0] == classic && json.get(openpbr).is_some() {
            let mut path = path;
            path[0] = openpbr.into();
            return path;
        }
    }
    path
}

/// A dotted path and the value to write there.
type PathValue = (Vec<String>, Value);

/// The classic `material.emission` (an RGB radiance, or one component of it
/// as `emission.x`) written as OpenPBR `emission_luminance` (the largest
/// component) and `emission_color` (normalized), whose product is exact.
/// Returns the two paths and values to write, or `None` when the key is not
/// the classic emission.
fn split_emission(
    json: &Value,
    section: Section,
    path: &[String],
    value: &Value,
) -> Result<Option<[PathValue; 2]>> {
    if section != Section::Material
        || path.first().map(String::as_str) != Some("emission")
        || json.get("emission").is_some()
        || path.len() > 2
    {
        return Ok(None);
    }
    let number = |key: &str| json.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let luminance = number("emission_luminance");
    let mut radiance: Vec<f64> = (0..3)
        .map(|i| {
            json.get("emission_color")
                .and_then(|color| color.get(i))
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                * luminance
        })
        .collect();
    let invalid = || anyhow!("`material.emission` is linear RGB radiance, 0 or more per channel");
    if let Some(component) = path.get(1) {
        let index = index_of(component)
            .filter(|index| *index < 3)
            .with_context(|| format!("`emission.{component}` is not a color component"))?;
        let value = coerce(Some(&json!(0.0)), value.clone())?;
        radiance[index] = value.as_f64().ok_or_else(invalid)?;
    } else {
        let value = coerce(Some(&json!([0.0, 0.0, 0.0])), value.clone())?;
        radiance = value
            .as_array()
            .filter(|items| items.len() == 3)
            .and_then(|items| items.iter().map(Value::as_f64).collect())
            .ok_or_else(invalid)?;
    }
    ensure!(
        radiance.iter().all(|v| v.is_finite() && *v >= 0.0),
        invalid()
    );
    let mut material = Material::default();
    material.set_emission(Vec3::new(
        radiance[0] as f32,
        radiance[1] as f32,
        radiance[2] as f32,
    ));
    Ok(Some([
        (
            vec!["emission_luminance".into()],
            json!(material.emission_luminance),
        ),
        (
            vec!["emission_color".into()],
            json!(material.emission_color.to_array()),
        ),
    ]))
}

fn field_names(json: &Value) -> Vec<String> {
    json.as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}

fn index_of(segment: &str) -> Option<usize> {
    match segment {
        "x" | "r" => Some(0),
        "y" | "g" => Some(1),
        "z" | "b" => Some(2),
        "w" | "a" => Some(3),
        other => other.parse().ok(),
    }
}

fn lookup<'a>(json: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut current = json;
    for segment in path {
        current = match current {
            Value::Object(map) => map.get(segment)?,
            Value::Array(items) => items.get(index_of(segment)?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn write_path(json: &mut Value, path: &[String], value: Value) -> Result<()> {
    let Some((last, parents)) = path.split_last() else {
        *json = value;
        return Ok(());
    };
    let mut current = json;
    for segment in parents {
        current = match current {
            Value::Object(map) => map
                .get_mut(segment)
                .with_context(|| format!("`{segment}` is not a field"))?,
            Value::Array(items) => {
                let index =
                    index_of(segment).with_context(|| format!("`{segment}` is not an index"))?;
                let len = items.len();
                items
                    .get_mut(index)
                    .with_context(|| format!("Index {index} is out of range (length {len})"))?
            }
            _ => bail!("`{segment}` is not a field"),
        };
    }
    match current {
        Value::Object(map) => {
            map.insert(last.clone(), value);
        }
        Value::Array(items) => {
            let index = index_of(last).with_context(|| format!("`{last}` is not an index"))?;
            let len = items.len();
            *items
                .get_mut(index)
                .with_context(|| format!("Index {index} is out of range (length {len})"))? = value;
        }
        _ => bail!("`{last}` is not a field"),
    }
    Ok(())
}

/// Shape a value like the one it replaces: `"#rrggbb"` (sRGB) becomes a
/// linear RGB array, `"1,2,3"` a number array, `"0.5"` a number, and a number
/// or boolean for a text field its text (an object can be named `2024`).
fn coerce(existing: Option<&Value>, value: Value) -> Result<Value> {
    let Some(existing) = existing else {
        return Ok(value);
    };
    let Value::String(text) = &value else {
        if let (Value::Array(old), Value::Number(n)) = (existing, &value)
            && old.len() == 3
            && old.iter().all(Value::is_number)
        {
            // A single number for a vector fills every component.
            return Ok(Value::Array(vec![Value::Number(n.clone()); 3]));
        }
        if existing.is_string() && (value.is_number() || value.is_boolean()) {
            return Ok(Value::String(value.to_string()));
        }
        return Ok(value);
    };
    match existing {
        Value::Array(old) if old.iter().all(Value::is_number) => {
            let text = text.trim();
            if let Some(hex) = text.strip_prefix('#') {
                let rgb = parse_hex(hex)?;
                ensure!(
                    old.len() == 3,
                    "Hex colors fill three components, this field has {}",
                    old.len()
                );
                return Ok(json!(rgb));
            }
            let numbers: Vec<f64> = text
                .trim_matches(|c| c == '[' || c == ']')
                .split(',')
                .map(|part| part.trim().parse::<f64>())
                .collect::<Result<_, _>>()
                .map_err(|_| anyhow!("Expected {} comma-separated numbers", old.len()))?;
            if numbers.len() == 1 && old.len() > 1 {
                return Ok(json!(vec![numbers[0]; old.len()]));
            }
            ensure!(
                numbers.len() == old.len(),
                "Expected {} numbers, got {}",
                old.len(),
                numbers.len()
            );
            Ok(json!(numbers))
        }
        Value::Number(_) => Ok(json!(
            text.trim()
                .parse::<f64>()
                .map_err(|_| anyhow!("Expected a number, got `{text}`"))?
        )),
        Value::Bool(_) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Ok(Value::Bool(true)),
            "false" | "no" | "off" | "0" => Ok(Value::Bool(false)),
            _ => bail!("Expected true or false, got `{text}`"),
        },
        _ => Ok(value),
    }
}

/// `rrggbb` or `rgb` in sRGB, returned as linear RGB.
pub fn parse_hex(hex: &str) -> Result<[f32; 3]> {
    let hex = hex.trim();
    // Slicing below counts bytes, and the number parser takes a sign.
    ensure!(
        hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid hex color `#{hex}`"
    );
    let digits: Vec<u8> = match hex.len() {
        6 => (0..3)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16))
            .collect::<Result<_, _>>()
            .map_err(|_| anyhow!("Invalid hex color `#{hex}`"))?,
        3 => hex
            .chars()
            .map(|c| u8::from_str_radix(&format!("{c}{c}"), 16))
            .collect::<Result<_, _>>()
            .map_err(|_| anyhow!("Invalid hex color `#{hex}`"))?,
        _ => bail!("Hex colors look like #ff8800"),
    };
    let linear = |byte: u8| {
        let c = byte as f32 / 255.0;
        let value = if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        };
        (value * 10_000.0).round() / 10_000.0
    };
    Ok([linear(digits[0]), linear(digits[1]), linear(digits[2])])
}

fn map_numbers(value: &Value, f: fn(f64) -> f64) -> Result<Value> {
    match value {
        Value::Number(n) => Ok(json!(f(n.as_f64().context("Expected a number")?))),
        Value::Array(items) => Ok(Value::Array(
            items
                .iter()
                .map(|item| map_numbers(item, f))
                .collect::<Result<_>>()?,
        )),
        Value::String(text) => {
            let numbers: Vec<f64> = text
                .trim_matches(|c| c == '[' || c == ']')
                .split(',')
                .map(|part| part.trim().parse::<f64>().map(f))
                .collect::<Result<_, _>>()
                .map_err(|_| anyhow!("Expected numbers"))?;
            Ok(json!(numbers))
        }
        _ => bail!("Expected numbers"),
    }
}

/// JSON equality with f32 tolerance, since sections round-trip through f32.
fn approx_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (
                x.as_f64().unwrap_or(f64::NAN),
                y.as_f64().unwrap_or(f64::NAN),
            );
            x == y || (x - y).abs() <= 1.0e-5 * x.abs().max(y.abs()).max(1.0)
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| approx_eq(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(key, value)| y.get(key).is_some_and(|other| approx_eq(value, other)))
        }
        _ => a == b,
    }
}

// ---------------------------------------------------------------- object ops

fn ensure_name_free(scene: &Scene, name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control),
        "Invalid object name `{name}`"
    );
    ensure!(
        name != SCENE_TARGET,
        "`{SCENE_TARGET}` is reserved for scene settings"
    );
    ensure!(
        !scene.objects.iter().any(|object| object.name == name),
        "An object named `{name}` already exists · names identify objects, so they must be unique"
    );
    Ok(())
}

/// Give object `id` a new, unique name.
pub fn rename_object(scene: &mut Scene, id: u64, name: &str) -> Result<()> {
    if scene.object(id).is_some_and(|object| object.name == name) {
        return Ok(());
    }
    ensure_name_free(scene, name)?;
    scene.object_mut(id).context("Object does not exist")?.name = name.into();
    Ok(())
}

fn rename(scene: &mut Scene, op: &RenameOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    rename_object(scene, id, &op.name)?;
    Ok(Outcome::object("rename", scene, id))
}

fn remove(scene: &mut Scene, op: &RemoveOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    let name = scene.object(id).map(|object| object.name.clone());
    let mut doomed = vec![id];
    if op.children {
        let mut index = 0;
        while index < doomed.len() {
            let parent = doomed[index];
            doomed.extend(
                scene
                    .objects
                    .iter()
                    .filter(|object| object.parent == Some(parent))
                    .map(|object| object.id),
            );
            index += 1;
        }
    }
    // Remove leaves first so surviving children of a removed parent keep
    // their world placement.
    doomed.reverse();
    remove_objects(scene, &doomed);
    let mut outcome = Outcome::new("remove");
    outcome.id = Some(id);
    outcome.name = name;
    if doomed.len() > 1 {
        outcome.notes.push(format!(
            "Removed {} objects including children",
            doomed.len()
        ));
    }
    Ok(outcome)
}

/// Remove `ids` in order, with those of their meshes, materials and parts
/// that no other object uses. Data blocks no object used before stay.
pub fn remove_objects(scene: &mut Scene, ids: &[u64]) {
    let mut blocks = BTreeSet::new();
    for &id in ids {
        if let Some(object) = scene.object(id) {
            blocks.extend(object.mesh_id());
            blocks.extend(object.data.material_ids().iter().copied());
            blocks.extend(object.part_id());
        }
        scene.remove(id);
    }
    scene.meshes.retain(|data| {
        !blocks.contains(&data.id) || scene_uses(&scene.objects, data.id, Block::Mesh)
    });
    scene.materials.retain(|data| {
        !blocks.contains(&data.id) || scene_uses(&scene.objects, data.id, Block::Material)
    });
    scene.parts.retain(|data| {
        !blocks.contains(&data.id) || scene_uses(&scene.objects, data.id, Block::Part)
    });
}

enum Block {
    Mesh,
    Material,
    Part,
}

fn scene_uses(objects: &[crate::Object], id: u64, block: Block) -> bool {
    objects.iter().any(|object| match block {
        Block::Mesh => object.mesh_id() == Some(id),
        Block::Material => object.data.material_ids().contains(&id),
        Block::Part => object.part_id() == Some(id),
    })
}

fn duplicate(scene: &mut Scene, op: &DuplicateOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    if let Some(name) = &op.name {
        ensure_name_free(scene, name)?;
    }
    let copy = if op.linked {
        scene.duplicate_linked(id)
    } else {
        scene.duplicate(id)
    }
    .context("Could not duplicate the object")?;
    if let Some(name) = &op.name {
        scene.object_mut(copy).context("The copy is missing")?.name = name.clone();
    }
    if let Some(at) = op.at {
        scene
            .object_mut(copy)
            .context("The copy is missing")?
            .transform
            .translation = finite_vec(at, "at")?;
    }
    let mut outcome = Outcome::object("duplicate", scene, copy);
    if op.linked {
        outcome
            .notes
            .push("Linked duplicate: mesh and material edits affect both objects".into());
    }
    Ok(outcome)
}

fn parent(scene: &mut Scene, op: &ParentOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    let parent = op
        .parent
        .as_deref()
        .map(|parent| resolve(scene, parent))
        .transpose()?;
    scene.set_parent(id, parent, op.keep_transform)?;
    Ok(Outcome::object("parent", scene, id))
}

// ---------------------------------------------------------------- materials

/// Where a preset's surface comes from.
#[derive(Clone, Debug)]
enum PresetSource {
    /// One of the OpenPBR presets of [`crate::MaterialPreset`].
    Core(crate::MaterialPreset),
    /// An everyday surface defined here, also a complete OpenPBR material.
    Library(Box<Material>),
}

/// A named starting point for a material. Applying it replaces the whole
/// surface response (every OpenPBR field) and keeps image textures, mapping,
/// normal strength and custom shader code, as the app's presets do.
#[derive(Clone, Debug, Serialize)]
pub struct PresetInfo {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// The OpenPBR fields where the preset differs from the default material.
    pub values: Value,
    #[serde(skip)]
    source: PresetSource,
}

impl PresetInfo {
    /// The preset's complete material.
    pub fn material(&self) -> Material {
        match &self.source {
            PresetSource::Core(preset) => preset.material(),
            PresetSource::Library(material) => (**material).clone(),
        }
    }

    /// Replace `material`'s surface response with this preset's.
    pub fn apply(&self, material: &mut Material) {
        match &self.source {
            PresetSource::Core(preset) => material.apply_preset(*preset),
            PresetSource::Library(preset) => {
                let keep = std::mem::take(material);
                *material = Material {
                    shader: if keep.shader == ShaderKind::Custom {
                        ShaderKind::Custom
                    } else {
                        preset.shader
                    },
                    normal_strength: keep.normal_strength,
                    mapping: keep.mapping,
                    texture_scale: keep.texture_scale,
                    texture_offset: keep.texture_offset,
                    textures: keep.textures,
                    custom_code: keep.custom_code,
                    custom_language: keep.custom_language,
                    ..(**preset).clone()
                };
            }
        }
    }
}

/// Preset names from before the OpenPBR model that now resolve to another
/// preset.
pub const PRESET_ALIASES: [(&str, &str); 5] = [
    ("glass", "clear-glass"),
    ("crystal", "dispersive-crystal"),
    ("aluminum", "aluminium"),
    ("brushed-aluminium", "brushed-aluminum"),
    ("paint", "car-paint"),
];

fn preset_slug(label: &str) -> String {
    label.to_lowercase().replace(' ', "-")
}

/// The name and description of a core preset. Names are the label in
/// lowercase with hyphens (checked by a test).
fn core_info(preset: crate::MaterialPreset) -> (&'static str, &'static str) {
    use crate::MaterialPreset as P;
    match preset {
        P::Gold => ("gold", "Polished gold; F0 and F82 tint from measured n, k"),
        P::Copper => (
            "copper",
            "Polished copper; F0 and F82 tint from measured n, k",
        ),
        P::BrushedAluminum => (
            "brushed-aluminum",
            "Brushed aluminium: anisotropic metal (anisotropy 0.85)",
        ),
        P::CarPaint => ("car-paint", "Red metallic base under a smooth clear coat"),
        P::ClearGlass => ("clear-glass", "Smooth clear glass, IOR 1.5"),
        P::DispersiveCrystal => (
            "dispersive-crystal",
            "Lead crystal: IOR 1.75, Abbe number 20 (dispersion)",
        ),
        P::Jade => ("jade", "Green stone with subsurface scattering"),
        P::Wax => ("wax", "Candle wax with subsurface scattering"),
        P::Skin => ("skin", "Skin: short, red-weighted subsurface scattering"),
        P::Velvet => ("velvet", "Deep red cloth under a fuzz (sheen) layer"),
        P::SoapBubble => (
            "soap-bubble",
            "Thin-walled water film with thin-film iridescence",
        ),
        P::OilSlick => ("oil-slick", "Dark glossy base with an iridescent thin film"),
        P::Rubber => ("rubber", "Black rubber: rough Oren-Nayar diffuse"),
        P::Ceramic => (
            "ceramic",
            "Glazed ceramic: rough diffuse under a smooth coat",
        ),
    }
}

/// Fields of `material` that differ from the default material.
fn preset_values(material: &Material) -> Value {
    let value = serde_json::to_value(material).unwrap_or_default();
    let default = serde_json::to_value(Material::default()).unwrap_or_default();
    let mut out = Map::new();
    if let (Value::Object(fields), Value::Object(defaults)) = (value, default) {
        for (key, field) in fields {
            if matches!(key.as_str(), "textures" | "custom_code" | "custom_language") {
                continue;
            }
            if !defaults.get(&key).is_some_and(|d| approx_eq(d, &field)) {
                out.insert(key, field);
            }
        }
    }
    Value::Object(out)
}

/// The presets: the 14 OpenPBR presets of [`crate::MaterialPreset`] (gold,
/// copper, brushed-aluminum, car-paint, clear-glass, dispersive-crystal,
/// jade, wax, skin, velvet, soap-bubble, oil-slick, rubber, ceramic), then
/// a library of everyday surfaces. Metal colors are linear F0 reflectances.
pub fn material_presets() -> Vec<PresetInfo> {
    let mut presets: Vec<PresetInfo> = crate::MaterialPreset::ALL
        .iter()
        .map(|preset| {
            let (name, description) = core_info(*preset);
            PresetInfo {
                name,
                label: preset.label(),
                description,
                values: preset_values(&preset.material()),
                source: PresetSource::Core(*preset),
            }
        })
        .collect();
    let base = Material::default;
    let dielectric = |color: [f32; 3], roughness: f32| Material {
        base_color: Vec3::from_array(color),
        specular_roughness: roughness,
        ..base()
    };
    let metal = |color: [f32; 3], roughness: f32| Material {
        base_color: Vec3::from_array(color),
        base_metalness: 1.0,
        specular_roughness: roughness,
        ..base()
    };
    let glass = |ior: f32, roughness: f32| Material {
        base_color: Vec3::ONE,
        specular_ior: ior,
        specular_roughness: roughness,
        transmission_weight: 1.0,
        ..base()
    };
    let library: Vec<(&'static str, &'static str, &'static str, Material)> = vec![
        (
            "default",
            "Default",
            "Supersolid's neutral blue-grey default",
            base(),
        ),
        (
            "matte-white",
            "Matte white",
            "Diffuse white paint or paper",
            dielectric([0.8, 0.8, 0.8], 0.9),
        ),
        (
            "white-plastic",
            "White plastic",
            "Glossy white plastic",
            dielectric([0.8, 0.8, 0.8], 0.3),
        ),
        (
            "red-plastic",
            "Red plastic",
            "Glossy red plastic",
            dielectric([0.6, 0.04, 0.03], 0.3),
        ),
        (
            "black-plastic",
            "Black plastic",
            "Satin black plastic",
            dielectric([0.02, 0.02, 0.02], 0.4),
        ),
        (
            "clay",
            "Clay",
            "Unglazed terracotta clay",
            Material {
                base_diffuse_roughness: 0.5,
                ..dielectric([0.5, 0.25, 0.15], 0.95)
            },
        ),
        (
            "concrete",
            "Concrete",
            "Grey concrete",
            Material {
                base_diffuse_roughness: 0.5,
                ..dielectric([0.42, 0.41, 0.39], 0.9)
            },
        ),
        (
            "wood",
            "Wood",
            "Untextured mid-tone oak",
            dielectric([0.36, 0.2, 0.09], 0.6),
        ),
        (
            "silver",
            "Silver",
            "Polished silver",
            metal([0.972, 0.96, 0.915], 0.15),
        ),
        ("brass", "Brass", "Brass", metal([0.91, 0.778, 0.423], 0.3)),
        (
            "aluminium",
            "Aluminium",
            "Machined aluminium",
            metal([0.913, 0.922, 0.924], 0.3),
        ),
        (
            "steel",
            "Steel",
            "Satin steel",
            metal([0.56, 0.57, 0.58], 0.35),
        ),
        (
            "chrome",
            "Chrome",
            "Mirror chrome",
            metal([0.55, 0.556, 0.554], 0.05),
        ),
        (
            "titanium",
            "Titanium",
            "Titanium",
            metal([0.542, 0.497, 0.449], 0.3),
        ),
        (
            "frosted-glass",
            "Frosted glass",
            "Rough clear glass",
            glass(1.5, 0.35),
        ),
        ("water", "Water", "Water (IOR 1.33)", glass(1.33, 0.0)),
        (
            "diamond",
            "Diamond",
            "Diamond: IOR 2.42, Abbe number 55",
            Material {
                transmission_dispersion_scale: 1.0,
                transmission_dispersion_abbe_number: 55.0,
                ..glass(2.42, 0.0)
            },
        ),
        (
            "emitter",
            "Emitter",
            "A white light panel: emission is linear radiance (10)",
            Material {
                base_color: Vec3::ONE,
                specular_roughness: 0.5,
                emission_luminance: 10.0,
                ..base()
            },
        ),
    ];
    for (name, label, description, material) in library {
        presets.push(PresetInfo {
            name,
            label,
            description,
            values: preset_values(&material),
            source: PresetSource::Library(Box::new(material)),
        });
    }
    presets
}

/// Look a preset up by name, label or old alias, case-insensitively.
pub fn find_preset(name: &str) -> Result<PresetInfo> {
    let wanted = preset_slug(name.trim());
    let wanted = PRESET_ALIASES
        .iter()
        .find(|(alias, _)| *alias == wanted)
        .map_or(wanted.as_str(), |(_, target)| target)
        .to_owned();
    let presets = material_presets();
    presets
        .iter()
        .find(|preset| preset.name == wanted)
        .cloned()
        .ok_or_else(|| {
            anyhow!(
                "Unknown preset `{name}` · presets: {}",
                presets
                    .iter()
                    .map(|preset| preset.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

fn shared_note(scene: &Scene, material_id: u64) -> Option<String> {
    let users = scene.material_users(material_id);
    (users > 1).then(|| {
        format!(
            "Material `{}` is shared by {users} objects; all of them changed",
            scene.material(material_id).map_or("", |m| m.name.as_str())
        )
    })
}

fn material(scene: &mut Scene, op: &MaterialOp, typed: &Typed) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    material_on(scene, id, op, typed)
}

/// [`material`] on object `id`; `op.target` is not read (see [`set_on`]).
fn material_on(scene: &mut Scene, id: u64, op: &MaterialOp, typed: &Typed) -> Result<Outcome> {
    let object = scene.object(id).context("Object does not exist")?;
    ensure!(
        !object.data.material_ids().is_empty(),
        "`{}` has no material",
        object.name
    );
    let slot = op.slot.unwrap_or(0);
    if slot > 0 {
        // Edit slot `slot` as if it were the first: swap it to the front of
        // the staged scene's slot list, edit, and swap back. Only material
        // data changes, so face indices never see the swap.
        let count = scene.material_slots(id).len();
        ensure!(
            slot < count,
            "`{}` has no slot {slot} · its slots are 0 to {}",
            object.name,
            count - 1
        );
        let swap = |scene: &mut Scene| {
            if let Some(slots) = scene
                .object_mut(id)
                .and_then(|object| object.data.material_ids_mut())
            {
                slots.swap(0, slot);
            }
        };
        swap(scene);
        let outcome = material_on(
            scene,
            id,
            &MaterialOp {
                slot: None,
                ..op.clone()
            },
            typed,
        );
        swap(scene);
        let mut outcome = outcome?;
        outcome.slot = Some(slot);
        return Ok(outcome);
    }
    ensure!(
        op.preset.is_some() || !op.values.is_empty(),
        "Give a preset or key=value pairs for the material"
    );
    let mut notes = Vec::new();
    if op.single_user {
        let before = scene.object(id).unwrap().data.material_ids()[0];
        let after = scene.make_material_single_user(id, 0)?;
        if before != after {
            notes.push("Gave the object its own copy of the material".into());
        }
    }
    let mut changed = Vec::new();
    if let Some(name) = &op.preset {
        let preset = find_preset(name)?;
        let material_id = scene.object(id).unwrap().data.material_ids()[0];
        notes.extend(shared_note(scene, material_id));
        let data = scene
            .material_mut(material_id)
            .context("Material data does not exist")?;
        preset.apply(&mut data.material);
        data.material.validate()?;
        changed.push(format!("preset {}", preset.name));
    }
    let mut outcome = if op.values.is_empty() {
        Outcome::object("material", scene, id)
    } else {
        let full = |key: &String| {
            if key.starts_with("material.") {
                key.clone()
            } else {
                format!("material.{key}")
            }
        };
        let values: Values = op
            .values
            .iter()
            .map(|(k, v)| (full(k), v.clone()))
            .collect();
        let typed: Typed = typed.iter().map(|(k, v)| (full(k), v.clone())).collect();
        set_on(scene, Subject::Object(id), &values, &typed)?
    };
    outcome.op = "material".into();
    changed.append(&mut outcome.changed);
    outcome.changed = changed;
    for note in std::mem::take(&mut outcome.notes) {
        if !notes.contains(&note) {
            notes.push(note);
        }
    }
    outcome.notes = notes;
    Ok(outcome)
}

// ---------------------------------------------------------------- view

fn view(scene: &mut Scene, op: &ViewOp) -> Result<Outcome> {
    let mut camera = scene.camera;
    let mut changed = Vec::new();
    if let Some(fov) = op.fov {
        ensure!(
            fov.is_finite() && (1.0..=170.0).contains(&fov),
            "`fov` is a vertical angle of 1 to 170 degrees"
        );
        camera.fov_y = fov.to_radians();
        changed.push("fov".to_owned());
    }
    if let Some(orthographic) = op.orthographic {
        camera.orthographic = orthographic;
        changed.push("orthographic".into());
    }
    match (op.from, op.to) {
        (Some(from), Some(to)) => {
            let (from, to) = (finite_vec(from, "from")?, finite_vec(to, "to")?);
            let back = from - to;
            ensure!(back.length() > 1.0e-4, "`from` and `to` must differ");
            camera.target = to;
            camera.distance = back.length();
            let back = back.normalize();
            camera.pitch = back.y.clamp(-1.0, 1.0).asin().clamp(-1.5533, 1.5533);
            camera.yaw = back.x.atan2(back.z).rem_euclid(std::f32::consts::TAU);
            changed.extend(["from".into(), "to".into()]);
        }
        (None, Some(to)) => {
            camera.target = finite_vec(to, "to")?;
            changed.push("to".into());
        }
        (Some(from), None) => {
            let from = finite_vec(from, "from")?;
            let back = from - camera.target;
            ensure!(back.length() > 1.0e-4, "`from` must differ from the target");
            camera.distance = back.length();
            let back = back.normalize();
            camera.pitch = back.y.clamp(-1.0, 1.0).asin().clamp(-1.5533, 1.5533);
            camera.yaw = back.x.atan2(back.z).rem_euclid(std::f32::consts::TAU);
            changed.push("from".into());
        }
        (None, None) => {}
    }
    if let Some(yaw) = op.yaw {
        ensure!(yaw.is_finite(), "`yaw` must be finite");
        camera.yaw = yaw.to_radians().rem_euclid(std::f32::consts::TAU);
        changed.push("yaw".into());
    }
    if let Some(pitch) = op.pitch {
        ensure!(
            pitch.is_finite() && pitch.abs() <= 89.0,
            "`pitch` must be between -89 and 89 degrees"
        );
        camera.pitch = pitch.to_radians();
        changed.push("pitch".into());
    }
    if op.frame || !op.objects.is_empty() {
        let ids: Vec<u64> = if op.objects.is_empty() {
            scene
                .objects
                .iter()
                .filter(|object| scene.is_effectively_visible(object.id))
                .map(|object| object.id)
                .collect()
        } else {
            op.objects
                .iter()
                .map(|name| resolve(scene, name))
                .collect::<Result<_>>()?
        };
        let (min, max) = world_bounds(scene, &ids).context("Nothing visible to frame")?;
        let center = (min + max) * 0.5;
        let radius = ((max - min) * 0.5).length().max(0.01);
        let aspect = op.aspect.unwrap_or(16.0 / 9.0);
        ensure!(
            aspect.is_finite() && aspect > 0.0,
            "`aspect` must be positive"
        );
        camera.frame_in_viewport(center, radius, aspect);
        changed.push("frame".into());
    }
    ensure!(!changed.is_empty(), "Nothing to change in the view");
    scene.camera = camera;
    let mut outcome = Outcome::new("view");
    outcome.changed = changed;
    Ok(outcome)
}

/// World-space bounds of the mesh geometry of `ids`.
pub fn world_bounds(scene: &Scene, ids: &[u64]) -> Option<(Vec3, Vec3)> {
    let mut bounds: Option<(Vec3, Vec3)> = None;
    for &id in ids {
        let Some(instance) = scene.mesh_instance(id) else {
            continue;
        };
        for &point in &instance.mesh.positions {
            let p = instance.world_transform.transform_point3(point);
            bounds = Some(match bounds {
                Some((min, max)) => (min.min(p), max.max(p)),
                None => (p, p),
            });
        }
    }
    bounds
}

// ---------------------------------------------------------------- info

/// Axis-aligned world bounds.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub center: [f32; 3],
    pub size: [f32; 3],
}

impl Bounds {
    fn new((min, max): (Vec3, Vec3)) -> Self {
        Self {
            min: round3(min),
            max: round3(max),
            center: round3((min + max) * 0.5),
            size: round3(max - min),
        }
    }
}

fn round3(v: Vec3) -> [f32; 3] {
    v.to_array().map(round)
}

fn round(value: f32) -> f32 {
    (value * 1.0e5).round() / 1.0e5
}

#[derive(Clone, Debug, Serialize)]
pub struct TransformInfo {
    pub translation: [f32; 3],
    pub rotation_deg: [f32; 3],
    pub scale: [f32; 3],
}

#[derive(Clone, Debug, Serialize)]
pub struct MeshStats {
    pub vertices: usize,
    pub faces: usize,
    pub triangles: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct FeatureInfo {
    pub id: u64,
    pub name: String,
    pub kind: String,
    pub suppressed: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PartInfo {
    pub id: u64,
    pub features: Vec<FeatureInfo>,
    /// The cached tessellation matches the current history.
    pub evaluated: bool,
    pub pending: bool,
    pub issues: Vec<FeatureIssue>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ObjectInfo {
    pub id: u64,
    pub name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    pub visible: bool,
    pub effectively_visible: bool,
    /// Off when renders leave the object out (the viewport still draws it).
    pub render_visible: bool,
    pub transform: TransformInfo,
    pub world_position: [f32; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Bounds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mesh: Option<MeshStats>,
    /// Material names in slot order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub materials: Vec<String>,
    /// Faces of the editable mesh per slot, when the object has more than
    /// one slot.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub slot_faces: Vec<usize>,
    /// The first material emits light (mesh lights are what Rendered mode
    /// samples today).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub emissive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<PartInfo>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MaterialInfo {
    pub id: u64,
    pub name: String,
    pub users: Vec<String>,
    /// All material fields; embedded texture pixels are summarized.
    pub material: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct HierarchyNode {
    pub id: u64,
    pub name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<HierarchyNode>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SceneStats {
    pub objects: usize,
    pub kinds: BTreeMap<String, usize>,
    pub meshes: usize,
    pub materials: usize,
    pub parts: usize,
    pub collections: usize,
    /// Totals over visible mesh instances, counting each instance.
    pub vertices: usize,
    pub faces: usize,
    pub triangles: usize,
    pub pending_parts: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ViewInfo {
    pub target: [f32; 3],
    pub position: [f32; 3],
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub distance: f32,
    pub fov_deg: f32,
    pub orthographic: bool,
}

/// A read-only description of a scene for agents and tools.
#[derive(Clone, Debug, Serialize)]
pub struct SceneInfo {
    pub stats: SceneStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Bounds>,
    pub view: ViewInfo,
    pub world: Value,
    pub render: Value,
    pub hierarchy: Vec<HierarchyNode>,
    pub objects: Vec<ObjectInfo>,
    pub materials: Vec<MaterialInfo>,
    pub lights: Vec<String>,
    pub cameras: Vec<String>,
    /// Playback settings and keyed channels, when the scene is animated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animation: Option<AnimationInfo>,
}

/// Describe a scene: objects, hierarchy, materials, lights, cameras, bounds
/// and statistics.
pub fn info(scene: &Scene) -> SceneInfo {
    let name_of = |id: u64| scene.object(id).map(|object| object.name.clone());
    let mut stats = SceneStats {
        objects: scene.objects.len(),
        meshes: scene.meshes.len(),
        materials: scene.materials.len(),
        parts: scene.parts.len(),
        collections: scene.collections.len(),
        pending_parts: scene
            .parts
            .iter()
            .filter(|part| part.is_pending() && scene.part_users(part.id) > 0)
            .count(),
        ..SceneStats::default()
    };
    let mut objects = Vec::with_capacity(scene.objects.len());
    for object in &scene.objects {
        *stats.kinds.entry(object.kind().to_owned()).or_default() += 1;
        let visible = scene.is_effectively_visible(object.id);
        let world = scene.world_transform(object.id).unwrap_or_default();
        let mesh = scene.object_mesh(object.id).map(|mesh| MeshStats {
            vertices: mesh.positions.len(),
            faces: mesh.faces.len(),
            triangles: mesh
                .faces
                .iter()
                .map(|face| face.len().saturating_sub(2))
                .sum(),
        });
        if visible && let Some(mesh) = &mesh {
            stats.vertices += mesh.vertices;
            stats.faces += mesh.faces;
            stats.triangles += mesh.triangles;
        }
        let light = match &object.data {
            ObjectData::Light { light } => {
                let mut value = serde_json::to_value(light).unwrap_or_default();
                if light.kind != LightKind::Point
                    && let Some(map) = value.as_object_mut()
                {
                    let direction = world.transform_vector3(Vec3::NEG_Y).normalize_or_zero();
                    map.insert("direction".into(), json!(round3(direction)));
                }
                Some(value)
            }
            _ => None,
        };
        let camera = match &object.data {
            ObjectData::Camera { camera } => {
                let mut value = serde_json::to_value(camera).unwrap_or_default();
                if let Some(map) = value.as_object_mut() {
                    let direction = world.transform_vector3(Vec3::NEG_Z).normalize_or_zero();
                    map.insert("direction".into(), json!(round3(direction)));
                }
                Some(value)
            }
            _ => None,
        };
        let part = scene.object_part(object.id).map(|part| PartInfo {
            id: part.id,
            features: part
                .features
                .iter()
                .map(|feature| FeatureInfo {
                    id: feature.id,
                    name: feature.name.clone(),
                    kind: feature.kind.label().to_owned(),
                    suppressed: feature.suppressed,
                })
                .collect(),
            evaluated: part.is_evaluated(),
            pending: part.is_pending(),
            issues: part
                .issues()
                .iter()
                .map(|issue| issue.shown(scene.units))
                .collect(),
        });
        let t = object.transform;
        objects.push(ObjectInfo {
            id: object.id,
            name: object.name.clone(),
            kind: object.kind().to_owned(),
            parent: object.parent.and_then(name_of),
            children: scene
                .objects
                .iter()
                .filter(|child| child.parent == Some(object.id))
                .map(|child| child.name.clone())
                .collect(),
            visible: object.visible,
            effectively_visible: visible,
            render_visible: object.render_visible,
            transform: TransformInfo {
                translation: round3(t.translation),
                rotation_deg: round3(Vec3::from_array(t.rotation.to_array().map(f32::to_degrees))),
                scale: round3(t.scale),
            },
            world_position: round3(world.transform_point3(Vec3::ZERO)),
            bounds: world_bounds(scene, &[object.id]).map(Bounds::new),
            mesh,
            materials: object
                .data
                .material_ids()
                .iter()
                .filter_map(|id| scene.material(*id).map(|data| data.name.clone()))
                .collect(),
            slot_faces: if object.data.material_ids().len() > 1 {
                scene.slot_face_counts(object.id)
            } else {
                Vec::new()
            },
            emissive: scene
                .object_material(object.id)
                .is_some_and(|material| material.emission().max_element() > 0.0),
            light,
            camera,
            part,
        });
    }
    let visible: Vec<u64> = scene
        .objects
        .iter()
        .filter(|object| scene.is_effectively_visible(object.id))
        .map(|object| object.id)
        .collect();
    let materials = scene
        .materials
        .iter()
        .map(|data| MaterialInfo {
            id: data.id,
            name: data.name.clone(),
            users: scene
                .objects
                .iter()
                .filter(|object| object.data.material_ids().contains(&data.id))
                .map(|object| object.name.clone())
                .collect(),
            material: material_summary(&data.material),
        })
        .collect();
    let camera = scene.camera;
    SceneInfo {
        stats,
        bounds: world_bounds(scene, &visible).map(Bounds::new),
        view: ViewInfo {
            target: round3(camera.target),
            position: round3(camera.position()),
            yaw_deg: round(camera.yaw.to_degrees()),
            pitch_deg: round(camera.pitch.to_degrees()),
            distance: round(camera.distance),
            fov_deg: round(camera.fov_y.to_degrees()),
            orthographic: camera.orthographic,
        },
        world: serde_json::to_value(&scene.world).unwrap_or_default(),
        render: serde_json::to_value(&scene.render).unwrap_or_default(),
        hierarchy: hierarchy(scene, None),
        objects,
        materials,
        lights: scene
            .objects
            .iter()
            .filter(|object| matches!(object.data, ObjectData::Light { .. }))
            .map(|object| object.name.clone())
            .collect(),
        cameras: scene
            .objects
            .iter()
            .filter(|object| matches!(object.data, ObjectData::Camera { .. }))
            .map(|object| object.name.clone())
            .collect(),
        animation: keyframes::info(scene),
    }
}

fn hierarchy(scene: &Scene, parent: Option<u64>) -> Vec<HierarchyNode> {
    scene
        .objects
        .iter()
        .filter(|object| {
            object.parent == parent
                // Orphaned parent links (invalid scenes) still show at the root.
                || (parent.is_none() && object.parent.is_some_and(|p| scene.object(p).is_none()))
        })
        .map(|object| HierarchyNode {
            id: object.id,
            name: object.name.clone(),
            kind: object.kind().to_owned(),
            children: hierarchy(scene, Some(object.id)),
        })
        .collect()
}

/// Material JSON with embedded images reduced to their names and sizes and
/// custom code omitted unless the custom shader is selected.
pub fn material_summary(material: &Material) -> Value {
    let mut value = serde_json::to_value(material).unwrap_or_default();
    if let Some(map) = value.as_object_mut() {
        if let Some(Value::Array(textures)) = map.get_mut("textures") {
            for texture in textures.iter_mut() {
                if let Value::Object(image) = texture {
                    image.remove("rgba");
                }
            }
        }
        if material.shader != ShaderKind::Custom {
            map.remove("custom_code");
            map.remove("custom_language");
        }
    }
    value
}

// ---------------------------------------------------------------- schema

/// Describe the serialized fields of `T` from its default value: each
/// field's dotted path, JSON type, default and, for unit enums, the
/// accepted values (read back from serde's own error message). Generated
/// from the types themselves, so new fields appear automatically.
pub fn describe_fields<T: Default + Serialize + DeserializeOwned>() -> Vec<Value> {
    let root = serde_json::to_value(T::default()).unwrap_or(Value::Null);
    let mut fields = Vec::new();
    describe_value::<T>(&root, &root, &mut Vec::new(), &mut fields);
    fields
}

fn describe_value<T: DeserializeOwned>(
    root: &Value,
    value: &Value,
    path: &mut Vec<String>,
    out: &mut Vec<Value>,
) {
    let entry = |kind: &str, extra: Option<(&str, Value)>| {
        let mut map = Map::new();
        map.insert("path".into(), json!(path.join(".")));
        map.insert("type".into(), json!(kind));
        map.insert("default".into(), value.clone());
        if let Some((key, value)) = extra {
            map.insert(key.into(), value);
        }
        Value::Object(map)
    };
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, child) in map {
                path.push(key.clone());
                describe_value::<T>(root, child, path, out);
                path.pop();
            }
        }
        Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_number) => {
            let kind = match items.len() {
                2 => "vec2",
                3 => "vec3",
                4 => "vec4",
                _ => "number[]",
            };
            out.push(entry(kind, None));
        }
        Value::Number(n) => out.push(entry(if n.is_f64() { "number" } else { "integer" }, None)),
        Value::Bool(_) => out.push(entry("boolean", None)),
        Value::String(_) => {
            let variants = enum_variants::<T>(root, path);
            match variants {
                Some(variants) => out.push(entry("enum", Some(("values", json!(variants))))),
                None => out.push(entry("string", None)),
            }
        }
        Value::Null => out.push(entry("optional", None)),
        _ => out.push(entry("array", None)),
    }
}

/// Probe a string field with an impossible value; unit enums answer with
/// "unknown variant `x`, expected one of `a`, `b`".
fn enum_variants<T: DeserializeOwned>(root: &Value, path: &[String]) -> Option<Vec<String>> {
    let mut probe = root.clone();
    write_path(&mut probe, path, json!("\u{1}probe")).ok()?;
    let error = serde_json::from_value::<T>(probe).err()?.to_string();
    let list = error.split("expected one of").nth(1).or_else(|| {
        error
            .split("expected ")
            .nth(1)
            .filter(|_| error.contains("unknown variant"))
    })?;
    let variants: Vec<String> = list
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    (!variants.is_empty()).then_some(variants)
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn op(json: Value) -> Op {
        serde_json::from_value(json).expect("valid op JSON")
    }

    fn scene_with(ops: Value) -> Scene {
        let ops: Vec<Op> = serde_json::from_value(ops).unwrap();
        let mut scene = Scene::empty();
        apply_batch(&mut scene, &ops).unwrap();
        scene
    }

    #[test]
    fn add_places_sizes_and_names_objects() {
        let mut scene = Scene::empty();
        let outcome = apply(
            &mut scene,
            &op(
                json!({"op": "add", "kind": "cube", "name": "Box", "at": [1, 2, 3],
                       "rotate": [0, 90, 0], "size": 1}),
            ),
        )
        .unwrap();
        let id = outcome.id.unwrap();
        assert_eq!(outcome.name.as_deref(), Some("Box"));
        let object = scene.object(id).unwrap();
        assert_eq!(object.transform.translation, Vec3::new(1.0, 2.0, 3.0));
        assert!((object.transform.rotation.y - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        let (min, max) = mesh_bounds(&scene.object_mesh(id).unwrap().positions).unwrap();
        assert!((max - min - Vec3::ONE).abs().max_element() < 1e-5);
        // Names are lookup keys, so a second explicit "Box" is refused.
        let error = apply(
            &mut scene,
            &op(json!({"op": "add", "kind": "cube", "name": "Box"})),
        );
        assert!(error.unwrap_err().to_string().contains("already exists"));
        assert_eq!(scene.objects.len(), 1);
    }

    #[test]
    fn duplicate_names_from_files_need_an_id() {
        // Files written elsewhere may repeat names; a name must not silently
        // pick one of several objects.
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "Rib"},
            {"op": "add", "kind": "cube", "name": "Rib 2"}
        ]));
        let second = resolve(&scene, "Rib 2").unwrap();
        scene.object_mut(second).unwrap().name = "Rib".into();
        let error = resolve(&scene, "Rib").unwrap_err().to_string();
        assert!(error.contains("2 objects are named `Rib`"), "{error}");
        assert_eq!(resolve(&scene, &format!("#{second}")).unwrap(), second);
    }

    #[test]
    fn every_kind_adds_a_valid_object() {
        let mut scene = Scene::empty();
        for kind in AddKind::ALL {
            let outcome = apply(
                &mut scene,
                &Op::Add(AddOp {
                    kind,
                    ..AddOp::default()
                }),
            )
            .unwrap_or_else(|error| panic!("{}: {error:#}", kind.name()));
            let object = scene.object(outcome.id.unwrap()).unwrap();
            let expected = match kind {
                AddKind::PartBox | AddKind::PartCylinder | AddKind::PartSphere => "part",
                AddKind::Light => "light",
                AddKind::Camera => "camera",
                AddKind::Empty => "empty",
                _ => "mesh",
            };
            assert_eq!(object.kind(), expected);
        }
        scene.validate().unwrap();
        assert_eq!(scene.parts.len(), 3);
        assert!(scene.parts.iter().all(PartData::is_pending));
    }

    #[test]
    fn cone_is_closed_and_outward() {
        let mesh = cone_mesh(16);
        mesh.validate().unwrap();
        let volume: f32 = mesh
            .triangles()
            .into_iter()
            .map(|[a, b, c]| {
                let [a, b, c] = [a, b, c].map(|i| mesh.positions[i as usize]);
                a.dot(b.cross(c)) / 6.0
            })
            .sum();
        assert!(volume > 0.0);
    }

    #[test]
    fn set_round_trips_material_light_and_transform_paths() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "sphere", "name": "Ball"},
            {"op": "add", "kind": "light", "name": "Key", "light": "area"}
        ]));
        apply(
            &mut scene,
            &op(json!({"op": "set", "target": "Ball", "values": {
                "material.base_color": [1, 0.5, 0],
                "material.specular_roughness": "0.25",
                "transform.translation": "0,1,0",
                "transform.scale.y": 2,
                "transform.rotation_deg": [0, 180, 0],
            }})),
        )
        .unwrap();
        let ball = resolve(&scene, "Ball").unwrap();
        let material = scene.object_material(ball).unwrap();
        assert_eq!(material.base_color, Vec3::new(1.0, 0.5, 0.0));
        assert_eq!(material.specular_roughness, 0.25);
        let t = scene.object(ball).unwrap().transform;
        assert_eq!(t.translation, Vec3::Y);
        assert_eq!(t.scale, Vec3::new(1.0, 2.0, 1.0));
        assert!((t.rotation.y - std::f32::consts::PI).abs() < 1e-5);

        apply(
            &mut scene,
            &op(json!({"op": "set", "target": "Key",
                       "values": {"light.energy": 500, "light.kind": "spot",
                                  "light.color": "#ff8000"}})),
        )
        .unwrap();
        let key = resolve(&scene, "Key").unwrap();
        let ObjectData::Light { light } = &scene.object(key).unwrap().data else {
            panic!("not a light")
        };
        assert_eq!(light.energy, 500.0);
        assert_eq!(light.kind, LightKind::Spot);
        assert_eq!(light.color.x, 1.0);
        assert!(light.color.y > 0.2 && light.color.y < 0.23 && light.color.z == 0.0);
    }

    #[test]
    fn render_visibility_is_set_inspected_and_saved_only_when_off() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "Helper"},
            {"op": "add", "kind": "sphere", "name": "Hero"}
        ]));
        let helper = resolve(&scene, "Helper").unwrap();
        assert!(scene.object(helper).unwrap().render_visible);
        // A scene without render-hidden objects saves exactly as before.
        assert!(
            !String::from_utf8(scene.to_bytes().unwrap())
                .unwrap()
                .contains("render_visible")
        );
        apply(
            &mut scene,
            &op(json!({"op": "set", "target": "Helper", "values": {"render_visible": false}})),
        )
        .unwrap();
        assert!(!scene.object(helper).unwrap().render_visible);
        assert!(scene.object(helper).unwrap().visible);
        assert!(scene.is_drawn(helper, crate::Pass::Viewport));
        assert!(!scene.is_drawn(helper, crate::Pass::Render));
        assert!(scene.has_render_hidden());
        let info = info(&scene);
        let row = info
            .objects
            .iter()
            .find(|row| row.name == "Helper")
            .unwrap();
        assert!(row.visible && !row.render_visible);
        // It survives saving; files from before the flag load as rendered.
        let restored = Scene::from_bytes(&scene.to_bytes().unwrap()).unwrap();
        assert!(!restored.object(helper).unwrap().render_visible);
        let mut old: serde_json::Value = serde_json::to_value(Scene::empty()).unwrap();
        old["objects"] = serde_json::to_value(&scene.objects).unwrap();
        for object in old["objects"].as_array_mut().unwrap() {
            object.as_object_mut().unwrap().remove("render_visible");
        }
        let loaded: Scene = serde_json::from_value(old).unwrap();
        assert!(loaded.objects.iter().all(|object| object.render_visible));
        let error = apply(
            &mut scene,
            &op(json!({"op": "set", "target": "Helper", "values": {"render_visible": "maybe"}})),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("true or false"));
    }

    #[test]
    fn set_rejects_typos_invalid_values_and_wrong_sections() {
        let mut scene = scene_with(json!([{"op": "add", "kind": "cube", "name": "A"}]));
        let before = scene.clone();
        for (values, expected) in [
            (json!({"material.rougness": 0.2}), "not a field of material"),
            (
                json!({"material.specular_roughness": 4.0}),
                "Invalid material values",
            ),
            (json!({"material.base_color": "red"}), "comma-separated"),
            (json!({"light.energy": 3}), "does not apply"),
            (json!({"world.strength": 1}), "@scene"),
            (json!({"transform.scale": [0, 1, 1]}), "invalid scene"),
            (json!({"bogus": 1}), "Unknown key"),
        ] {
            let error = apply(
                &mut scene,
                &Op::Set(SetOp {
                    target: "A".into(),
                    values: values.as_object().unwrap().clone(),
                }),
            )
            .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains(expected), "{values}: {message}");
            assert_eq!(scene, before, "a failed set must not change the scene");
        }
    }

    #[test]
    fn scene_target_edits_world_render_and_view() {
        let mut scene = Scene::empty();
        apply(
            &mut scene,
            &op(json!({"op": "set", "target": "@scene", "values": {
                "world.strength": 0.8, "world.color": [0.1, 0.2, 0.3],
                "render.exposure": 0.5, "view.fov_y": 0.5}})),
        )
        .unwrap();
        assert_eq!(scene.world.strength, 0.8);
        assert_eq!(scene.render.exposure, 0.5);
        assert_eq!(scene.camera.fov_y, 0.5);
    }

    #[test]
    fn batches_are_transactional() {
        let mut scene = Scene::empty();
        let ops: Vec<Op> = serde_json::from_value(json!([
            {"op": "add", "kind": "sphere", "name": "S"},
            {"op": "set", "target": "S", "values": {"material.base_metalness": 2}}
        ]))
        .unwrap();
        let error = apply_batch(&mut scene, &ops).unwrap_err();
        assert_eq!(error.index, 1);
        assert!(scene.objects.is_empty());
    }

    #[test]
    fn unknown_op_fields_are_rejected() {
        let result: Result<Op, _> =
            serde_json::from_value(json!({"op": "add", "kind": "cube", "colour": [1, 0, 0]}));
        assert!(result.unwrap_err().to_string().contains("unknown field"));
        let result: Result<Op, _> = serde_json::from_value(json!({"op": "explode"}));
        assert!(result.is_err());
    }

    #[test]
    fn material_presets_apply_and_validate() {
        let mut scene = scene_with(json!([{"op": "add", "kind": "sphere", "name": "S"}]));
        for preset in material_presets() {
            apply(
                &mut scene,
                &Op::Material(MaterialOp {
                    target: "S".into(),
                    preset: Some(preset.name.into()),
                    ..MaterialOp::default()
                }),
            )
            .unwrap_or_else(|error| panic!("{}: {error:#}", preset.name));
        }
        apply(
            &mut scene,
            &op(json!({"op": "material", "target": "S", "preset": "gold",
                       "values": {"roughness": 0.4}})),
        )
        .unwrap();
        let material = scene
            .object_material(resolve(&scene, "S").unwrap())
            .unwrap();
        assert_eq!(material.base_metalness, 1.0);
        assert_eq!(material.specular_roughness, 0.4);
        assert!(
            apply(
                &mut scene,
                &op(json!({"op": "material", "target": "S", "preset": "unobtainium"}))
            )
            .is_err()
        );
    }

    #[test]
    fn presets_are_the_openpbr_presets_and_replace_the_whole_surface() {
        let presets = material_presets();
        for core in crate::MaterialPreset::ALL {
            let preset = presets
                .iter()
                .find(|preset| preset.label == core.label())
                .unwrap_or_else(|| panic!("{} is listed", core.label()));
            assert_eq!(preset.name, preset_slug(core.label()));
            assert_eq!(preset.material(), core.material());
        }
        let mut names: Vec<_> = presets.iter().map(|preset| preset.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), presets.len(), "preset names are unique");

        let mut scene = scene_with(json!([
            {"op": "add", "kind": "sphere", "name": "S", "preset": "glass"}
        ]));
        let id = resolve(&scene, "S").unwrap();
        let glass = scene.object_material(id).unwrap().clone();
        assert_eq!(glass, crate::MaterialPreset::ClearGlass.material());
        // A metal after glass must not keep the glass's transmission.
        apply(
            &mut scene,
            &op(json!({"op": "material", "target": "S", "preset": "Gold"})),
        )
        .unwrap();
        let gold = scene.object_material(id).unwrap();
        assert_eq!(gold.transmission_weight, 0.0);
        assert_eq!(*gold, crate::MaterialPreset::Gold.material());
        assert_eq!(find_preset("aluminum").unwrap().name, "aluminium");
        let velvet = find_preset("velvet").unwrap();
        assert_eq!(velvet.values["fuzz_weight"], json!(1.0));
        assert!(velvet.values.get("base_metalness").is_none());
    }

    #[test]
    fn classic_material_names_are_input_aliases() {
        let mut scene = scene_with(json!([{"op": "add", "kind": "plane", "name": "Panel"}]));
        apply(
            &mut scene,
            &op(json!({"op": "set", "target": "Panel", "values": {
                "material.metallic": 0.5,
                "material.ior": 1.33,
                "material.emission": [12.0, 6.0, 3.0],
            }})),
        )
        .unwrap();
        let id = resolve(&scene, "Panel").unwrap();
        let material = scene.object_material(id).unwrap();
        assert_eq!(material.base_metalness, 0.5);
        assert_eq!(material.specular_ior, 1.33);
        assert_eq!(material.emission_luminance, 12.0);
        assert_eq!(material.emission_color, Vec3::new(1.0, 0.5, 0.25));
        apply(
            &mut scene,
            &op(json!({"op": "material", "target": "Panel", "values": {"emission.z": 24}})),
        )
        .unwrap();
        let material = scene.object_material(id).unwrap();
        assert!(
            material
                .emission()
                .abs_diff_eq(Vec3::new(12.0, 6.0, 24.0), 1e-4)
        );
        assert!(
            apply(
                &mut scene,
                &op(json!({"op": "set", "target": "Panel",
                           "values": {"material.emission": [-1, 0, 0]}}))
            )
            .is_err()
        );
    }

    #[test]
    fn light_sizes_follow_the_light_type() {
        let scene = scene_with(json!([
            {"op": "add", "kind": "light", "light": "area", "name": "Soft",
             "size": [2.0, 0.0, 0.5]},
            {"op": "add", "kind": "light", "light": "spot", "name": "Spot", "size": 0.3},
            {"op": "add", "kind": "light", "light": "sun", "name": "Sun"}
        ]));
        let light = |name: &str| match &scene.object(resolve(&scene, name).unwrap()).unwrap().data {
            ObjectData::Light { light } => light.clone(),
            _ => panic!("not a light"),
        };
        let soft = light("Soft");
        assert_eq!((soft.width, soft.height), (2.0, 0.5));
        assert!((light("Spot").radius - 0.15).abs() < 1e-6);
        assert_eq!(light("Sun").sun_angle, Light::default().sun_angle);
        let mut scene = scene;
        assert!(
            apply(
                &mut scene,
                &op(json!({"op": "add", "kind": "light", "light": "sun", "size": 1}))
            )
            .is_err()
        );
    }

    #[test]
    fn shared_materials_are_reported_and_can_be_split() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "A"},
            {"op": "duplicate", "target": "A", "name": "B", "linked": true}
        ]));
        let outcome = apply(
            &mut scene,
            &op(json!({"op": "material", "target": "B", "values": {"roughness": 0.9}})),
        )
        .unwrap();
        assert!(outcome.notes.iter().any(|note| note.contains("shared")));
        let a = scene
            .object_material(resolve(&scene, "A").unwrap())
            .unwrap();
        assert_eq!(a.specular_roughness, 0.9);
        apply(
            &mut scene,
            &op(json!({"op": "material", "target": "B", "single_user": true,
                       "values": {"roughness": 0.1}})),
        )
        .unwrap();
        let a = scene
            .object_material(resolve(&scene, "A").unwrap())
            .unwrap();
        let b = scene
            .object_material(resolve(&scene, "B").unwrap())
            .unwrap();
        assert_eq!((a.specular_roughness, b.specular_roughness), (0.9, 0.1));
    }

    #[test]
    fn remove_purges_only_unused_blocks_and_keeps_children_in_place() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "Parent", "at": [2, 0, 0]},
            {"op": "add", "kind": "sphere", "name": "Child", "at": [3, 0, 0], "parent": "Parent"},
            {"op": "duplicate", "target": "Parent", "name": "Twin", "linked": true}
        ]));
        let child = resolve(&scene, "Child").unwrap();
        let before = scene.world_transform(child).unwrap();
        apply(&mut scene, &op(json!({"op": "remove", "target": "Parent"}))).unwrap();
        // The linked twin still uses the mesh and material.
        assert_eq!(scene.meshes.len(), 2);
        assert_eq!(scene.materials.len(), 2);
        let after = scene.world_transform(child).unwrap();
        assert!(after.abs_diff_eq(before, 1e-5));
        apply(&mut scene, &op(json!({"op": "remove", "target": "Twin"}))).unwrap();
        assert_eq!(scene.meshes.len(), 1);
        assert_eq!(scene.materials.len(), 1);
    }

    #[test]
    fn rename_parent_and_duplicate() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "A"},
            {"op": "add", "kind": "empty", "name": "Rig", "at": [0, 1, 0]},
            {"op": "rename", "target": "A", "name": "Crate"},
            {"op": "parent", "target": "Crate", "parent": "Rig"},
            {"op": "duplicate", "target": "Crate", "name": "Crate 2", "at": [5, 0, 0]}
        ]));
        let crate_id = resolve(&scene, "Crate").unwrap();
        assert_eq!(
            scene.object(crate_id).unwrap().parent,
            resolve(&scene, "Rig").ok()
        );
        // Parenting kept the world placement.
        let world = scene.world_transform(crate_id).unwrap();
        assert!(world.transform_point3(Vec3::ZERO).length() < 1e-5);
        let copy = resolve(&scene, "Crate 2").unwrap();
        assert_ne!(
            scene.object(copy).unwrap().mesh_id(),
            scene.object(crate_id).unwrap().mesh_id()
        );
        apply(
            &mut scene,
            &op(json!({"op": "parent", "target": "Crate", "parent": null})),
        )
        .unwrap();
        assert_eq!(scene.object(crate_id).unwrap().parent, None);
    }

    #[test]
    fn look_at_aims_cameras_and_lights() {
        let scene = scene_with(json!([
            {"op": "add", "kind": "camera", "name": "Cam", "at": [0, 2, 5], "look_at": [0, 2, 0]},
            {"op": "add", "kind": "light", "light": "spot", "name": "Spot", "at": [3, 3, 0],
             "look_at": [0, 0, 0]}
        ]));
        let cam = scene
            .world_transform(resolve(&scene, "Cam").unwrap())
            .unwrap();
        let forward = cam.transform_vector3(Vec3::NEG_Z);
        assert!(forward.abs_diff_eq(Vec3::NEG_Z, 1e-5), "{forward}");
        assert!(cam.transform_vector3(Vec3::Y).abs_diff_eq(Vec3::Y, 1e-5));
        let spot = scene
            .world_transform(resolve(&scene, "Spot").unwrap())
            .unwrap();
        let direction = spot.transform_vector3(Vec3::NEG_Y);
        assert!(direction.abs_diff_eq(Vec3::new(-1.0, -1.0, 0.0).normalize(), 1e-5));
    }

    #[test]
    fn view_frames_visible_geometry() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "cube", "at": [10, 0, 0]},
            {"op": "view", "from": [10, 5, 10], "to": [10, 0, 0], "fov": 30}
        ]));
        assert!((scene.camera.fov_y.to_degrees() - 30.0).abs() < 1e-4);
        assert!(
            scene
                .camera
                .position()
                .abs_diff_eq(Vec3::new(10.0, 5.0, 10.0), 1e-4)
        );
        apply(&mut scene, &op(json!({"op": "view", "frame": true}))).unwrap();
        assert!(
            scene
                .camera
                .target
                .abs_diff_eq(Vec3::new(10.0, 0.0, 0.0), 1e-4)
        );
    }

    #[test]
    fn part_history_is_editable_through_set() {
        let mut scene =
            scene_with(json!([{"op": "add", "kind": "part-box", "name": "P", "size": [1, 2, 3]}]));
        let part = scene.object_part(resolve(&scene, "P").unwrap()).unwrap();
        let FeatureKind::Primitive(feature) = &part.features[0].kind else {
            panic!("not a primitive")
        };
        assert_eq!(
            feature.shape,
            PrimitiveShape::Box {
                size: Vec3::new(1.0, 2.0, 3.0)
            }
        );
        let stamp = part.stamp;
        let outcome = apply(
            &mut scene,
            &op(json!({"op": "set", "target": "P",
                       "values": {"part.features.0.kind.shape.size": [2, 2, 2]}})),
        )
        .unwrap();
        assert!(
            outcome
                .notes
                .iter()
                .any(|note| note.contains("regeneration"))
        );
        assert_ne!(
            scene
                .object_part(resolve(&scene, "P").unwrap())
                .unwrap()
                .stamp,
            stamp
        );
    }

    #[test]
    fn info_reports_hierarchy_bounds_and_stats() {
        let scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "A", "size": 2},
            {"op": "add", "kind": "sphere", "name": "B", "parent": "A", "at": [3, 0, 0]},
            {"op": "add", "kind": "light", "name": "L"},
            {"op": "add", "kind": "camera", "name": "C"}
        ]));
        let info = info(&scene);
        assert_eq!(info.stats.objects, 4);
        assert_eq!(info.hierarchy.len(), 3);
        assert_eq!(info.hierarchy[0].children[0].name, "B");
        assert_eq!(info.lights, vec!["L"]);
        assert_eq!(info.cameras, vec!["C"]);
        let bounds = info.bounds.unwrap();
        assert_eq!(bounds.min, [-1.0, -1.0, -1.0]);
        assert_eq!(bounds.max, [4.0, 1.0, 1.0]);
        let json = serde_json::to_value(&info).unwrap();
        assert!(json["materials"][0]["material"]["base_color"].is_array());
    }

    #[test]
    fn field_descriptions_come_from_the_types() {
        let fields = describe_fields::<Material>();
        let find = |path: &str| fields.iter().find(|field| field["path"] == path).cloned();
        assert_eq!(find("base_color").unwrap()["type"], "vec3");
        assert_eq!(find("specular_roughness").unwrap()["type"], "number");
        assert_eq!(find("geometry_thin_walled").unwrap()["type"], "boolean");
        assert!(
            find("roughness").is_none(),
            "classic names are input aliases only"
        );
        let shader = find("shader").unwrap();
        assert_eq!(shader["type"], "enum");
        assert_eq!(shader["values"], json!(["pbr", "glass", "custom"]));
        let light = describe_fields::<Light>();
        assert!(light.iter().any(|field| field["path"] == "kind"
            && field["values"] == json!(["point", "sun", "spot", "area"])));
    }

    #[test]
    fn hex_colors_are_srgb() {
        assert_eq!(parse_hex("ffffff").unwrap(), [1.0, 1.0, 1.0]);
        assert_eq!(parse_hex("000").unwrap(), [0.0, 0.0, 0.0]);
        let mid = parse_hex("808080").unwrap()[0];
        assert!((mid - 0.2159).abs() < 1e-3);
        assert!(parse_hex("12345").is_err());
    }

    #[test]
    fn hex_colors_with_other_characters_are_refused() {
        let mut scene = scene_with(json!([{"op": "add", "kind": "cube", "name": "Cube"}]));
        for text in [
            "fff\u{2014}",
            "12\u{20ac}4",
            "\u{e9}\u{e9}\u{e9}",
            "+1+2+3",
            "+f0",
            "ggg",
        ] {
            let error = parse_hex(text).unwrap_err().to_string();
            assert!(error.contains("Invalid hex color"), "{error}");
            let edit = op(json!({"op": "material", "target": "Cube",
                "values": {"base_color": format!("#{text}")}}));
            assert!(apply(&mut scene, &edit).is_err(), "{text}");
        }
    }

    /// Cubes named after other cubes' ids: "1" has id 4, "4" has id 13.
    #[test]
    fn ops_edit_the_object_they_resolved_when_names_look_like_ids() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "1"},
            {"op": "add", "kind": "cube", "name": "2"},
            {"op": "add", "kind": "cube", "name": "3"},
            {"op": "add", "kind": "cube", "name": "4"}
        ]));
        let id =
            |scene: &Scene, name: &str| scene.objects.iter().find(|o| o.name == name).unwrap().id;
        assert_eq!((id(&scene, "1"), id(&scene, "4")), (4, 13));
        let red = Vec3::new(1.0, 0.0, 0.0);
        let color = |scene: &Scene, name: &str, slot: u32| {
            scene
                .slot_material(id(scene, name), slot)
                .unwrap()
                .base_color
        };
        let outcome = apply(
            &mut scene,
            &op(json!({"op": "material", "target": "1", "values": {"base_color": "#ff0000"}})),
        )
        .unwrap();
        assert_eq!(outcome.id, Some(4));
        assert_eq!(color(&scene, "1", 0), red);
        assert_ne!(color(&scene, "4", 0), red);

        // A later slot goes through the same path twice.
        for step in [
            json!({"op": "add_material_slot", "target": "1"}),
            json!({"op": "add_material_slot", "target": "4"}),
            json!({"op": "material", "target": "1", "slot": 1, "values": {"base_color": "#ff0000"}}),
        ] {
            apply(&mut scene, &op(step)).unwrap();
        }
        assert_eq!(color(&scene, "1", 1), red);
        assert_ne!(color(&scene, "4", 1), red);

        // `add` styles the object it just made: "30" gets the id 10.
        let scene = scene_with(json!([
            {"op": "add", "kind": "cube", "name": "10"},
            {"op": "add", "kind": "cube", "name": "20"},
            {"op": "add", "kind": "cube", "name": "30", "preset": "gold",
             "values": {"transform.translation.y": 2.0}}
        ]));
        assert_eq!(id(&scene, "30"), 10);
        let metal = |name: &str| {
            scene
                .object_material(id(&scene, name))
                .unwrap()
                .base_metalness
        };
        assert_eq!((metal("10"), metal("30")), (0.0, 1.0));
        let height = |name: &str| {
            scene
                .object(id(&scene, name))
                .unwrap()
                .transform
                .translation
                .y
        };
        assert_eq!((height("10"), height("30")), (0.0, 2.0));
    }

    #[test]
    fn text_fields_take_numbers_and_booleans_as_text() {
        let mut scene = scene_with(json!([{"op": "add", "kind": "cube", "name": "Cube"}]));
        apply(
            &mut scene,
            &op(json!({"op": "set", "target": "Cube", "values": {"name": 2024}})),
        )
        .unwrap();
        assert_eq!(scene.objects[0].name, "2024");
        apply(
            &mut scene,
            &op(json!({"op": "set", "target": "@scene",
                "values": {"render.output.file_name": true}})),
        )
        .unwrap();
        assert_eq!(scene.render.output.file_name, "true");
        let error = apply(
            &mut scene,
            &op(json!({"op": "set", "target": "2024", "values": {"name": [1]}})),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("must be a string"),
            "{error:#}"
        );
    }

    #[test]
    fn set_node_moves_wires_off_outputs_it_hides() {
        let mut scene = scene_with(json!([
            {"op": "add", "kind": "plane", "name": "Ground"},
            {"op": "add_geometry_nodes", "target": "Ground", "preset": "scatter_on_surface"},
        ]));
        let scale_wire = |scene: &Scene| {
            let info = node_graph(scene, "Ground", None).unwrap();
            let wires: Vec<_> = info
                .links
                .iter()
                .filter(|link| link.starts_with("Random scale:"))
                .cloned()
                .collect();
            assert_eq!(wires.len(), 1, "{wires:?}");
            wires[0].clone()
        };
        assert_eq!(
            scale_wire(&scene),
            "Random scale:value -> Instance:scale",
            "the preset this test starts from"
        );
        apply(
            &mut scene,
            &op(
                json!({"op": "set_node", "target": "Ground", "node": "Random scale",
                "settings": {"data_type": "vector"}}),
            ),
        )
        .unwrap();
        assert_eq!(scale_wire(&scene), "Random scale:vector -> Instance:scale");
    }
}
