//! Non-destructive modifier stacks, Blender's modifiers.
//!
//! A mesh object carries an ordered list of [`Modifier`]s
//! (`ObjectData::Mesh::modifiers`). Each one is a pure function from a mesh
//! to a new mesh; [`evaluate_modifiers`] runs a stack over the object's base
//! mesh, which itself is never changed. The scene evaluates stacks lazily
//! and caches the result per object, so render, picking and export see the
//! evaluated mesh through `Scene::mesh_instance` while edit tools keep
//! working on the base mesh (the *cage*).
//!
//! Every modifier is bounded: it estimates its output size before
//! allocating and refuses to exceed [`MAX_EVALUATED_VERTICES`] or
//! [`MAX_EVALUATED_FACES`], and returns an error rather than panicking on
//! bad input or parameters. In the scene a failing modifier is skipped (its
//! input passes through) and reported as a [`ModifierIssue`], like Blender's
//! modifier error banner.
//!
//! All modifiers preserve mesh attributes (UV maps, weight layers, seam and
//! sharp flags) by building their output with [`crate::MeshBuilder`].
mod array;
mod bevel;
mod boolean;
mod cache;
mod decimate;
mod displace;
mod mirror;
mod noise;
mod screw;
mod smooth;
mod solidify;
mod subdivision;
mod triangulate;
mod util;
mod weld;
mod wireframe;

pub use array::{ArrayModifier, MAX_ARRAY_COUNT};
pub use bevel::{BevelLimitMethod, BevelModifier};
pub use boolean::BooleanModifier;
pub use cache::ModifierCache;
pub use decimate::{DecimateMode, DecimateModifier, MAX_REMESH_VOXELS, RemeshModifier};
pub use displace::{DisplaceDirection, DisplaceModifier, TextureCoordinates};
pub use mirror::MirrorModifier;
pub use noise::{MAX_NOISE_OCTAVES, NoiseKind, NoiseSampler, NoiseTexture};
pub use screw::ScrewModifier;
pub use smooth::{LaplacianSmoothModifier, SmoothModifier};
pub use solidify::SolidifyModifier;
pub(crate) use subdivision::subdivide_once;
pub use subdivision::{MAX_SUBDIVISION_LEVELS, SubdivisionModifier, SubdivisionType};
pub use triangulate::{NgonMethod, QuadMethod, TriangulateModifier};
pub use util::vertex_normals;
pub use weld::{WeldMode, WeldModifier};
pub use wireframe::WireframeModifier;

use crate::geometry_nodes::GeometryNodesModifier;
use crate::{EmptyResult, FxHasher, Mesh, SharedMesh};
use anyhow::{Context, Result, bail, ensure};
use glam::Mat4;
use serde::{Deserialize, Serialize};
use std::hash::Hasher;

/// Most modifiers on one object.
pub const MAX_MODIFIERS: usize = 64;
/// Longest modifier name, in bytes.
pub const MAX_MODIFIER_NAME: usize = 64;
/// Most vertices any modifier may produce.
pub const MAX_EVALUATED_VERTICES: usize = 2_000_000;
/// Most faces any modifier may produce.
pub const MAX_EVALUATED_FACES: usize = 2_000_000;
/// Deepest chain of objects referencing each other's evaluated meshes
/// (for example a boolean cutter that itself has a boolean modifier).
pub const MAX_REFERENCE_DEPTH: usize = 16;

/// Which visibility setting applies, Blender's viewport versus render
/// evaluation. Subdivision also picks its level from the mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalMode {
    #[default]
    Viewport,
    Render,
}

/// One entry of a modifier stack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Modifier {
    /// Display name, unique within the object's stack (1 to 64 bytes).
    pub name: String,
    /// Master switch; a disabled modifier is skipped in every mode.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Evaluate in the viewport (Blender's monitor toggle).
    #[serde(default = "default_true")]
    pub show_in_viewport: bool,
    /// Evaluate for final renders and exports that ask for render settings
    /// (Blender's camera toggle).
    #[serde(default = "default_true")]
    pub show_in_render: bool,
    /// The modifier type and its settings.
    pub kind: ModifierKind,
}

/// A modifier type with its settings. Serialized with a `type` tag, for
/// example `{"type": "mirror", "axes": [true, false, false]}`; missing
/// settings take their defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", remote = "Self")]
#[non_exhaustive]
pub enum ModifierKind {
    Mirror(MirrorModifier),
    Array(ArrayModifier),
    Subdivision(SubdivisionModifier),
    Solidify(SolidifyModifier),
    Weld(WeldModifier),
    Displace(DisplaceModifier),
    Triangulate(TriangulateModifier),
    Wireframe(WireframeModifier),
    Smooth(SmoothModifier),
    LaplacianSmooth(LaplacianSmoothModifier),
    Screw(ScrewModifier),
    Bevel(BevelModifier),
    Decimate(DecimateModifier),
    Remesh(RemeshModifier),
    Boolean(BooleanModifier),
    /// A geometry node graph (see [`crate::geometry_nodes`]).
    Nodes(GeometryNodesModifier),
    /// A modifier type written by a newer Supersolid, exactly as the file has
    /// it. It passes its input through and is reported, and saving the scene
    /// writes it back unchanged.
    #[serde(skip)]
    Unsupported(serde_json::Value),
}

/// The `type` tags this version reads. Any other becomes
/// [`ModifierKind::Unsupported`].
const KNOWN_TYPES: [&str; 16] = [
    "mirror",
    "array",
    "subdivision",
    "solidify",
    "weld",
    "displace",
    "triangulate",
    "wireframe",
    "smooth",
    "laplacian_smooth",
    "screw",
    "bevel",
    "decimate",
    "remesh",
    "boolean",
    "nodes",
];

impl Serialize for ModifierKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unsupported(settings) => settings.serialize(serializer),
            // The function the `remote = "Self"` derive generates.
            _ => ModifierKind::serialize(self, serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ModifierKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let settings = serde_json::Value::deserialize(deserializer)?;
        let known = settings
            .get("type")
            .and_then(serde_json::Value::as_str)
            .is_none_or(|tag| KNOWN_TYPES.contains(&tag));
        if !known {
            return Ok(Self::Unsupported(settings));
        }
        ModifierKind::deserialize(settings).map_err(D::Error::custom)
    }
}

/// A modifier that failed during evaluation, so its input passed through, or
/// that left nothing of the object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModifierIssue {
    /// Position in the stack.
    pub index: usize,
    /// The modifier's name.
    pub name: String,
    /// User-facing explanation.
    pub message: String,
}

/// The result of evaluating a stack leniently: the mesh after every
/// modifier that succeeded, and the modifiers that failed. The mesh is empty
/// when a boolean removed everything.
#[derive(Clone, Debug, Default)]
pub struct StackEvaluation {
    pub mesh: SharedMesh,
    pub issues: Vec<ModifierIssue>,
}

/// Access to other scene objects for modifiers that reference them (mirror
/// object, array offset object and, later, boolean operands).
pub trait ObjectResolver {
    /// The matrix mapping `object`'s local space into the local space of the
    /// object being modified (`owner_world.inverse() * object_world`).
    fn relative_transform(&self, object: u64) -> Result<Mat4>;
    /// `object`'s evaluated mesh in its own local space.
    fn evaluated_mesh(&self, object: u64) -> Result<&Mesh>;
    /// The material slots (material ids, in slot order) of the object being
    /// modified.
    fn material_slots(&self) -> &[u64] {
        &[]
    }
}

/// Evaluation settings shared by every modifier of a stack.
#[derive(Clone, Copy, Default)]
pub struct ModifierContext<'a> {
    pub mode: EvalMode,
    /// Resolves referenced objects; `None` outside a scene, where modifiers
    /// that need another object fail with a clear message.
    pub objects: Option<&'a dyn ObjectResolver>,
}

impl<'a> ModifierContext<'a> {
    pub fn new(mode: EvalMode) -> Self {
        Self {
            mode,
            objects: None,
        }
    }

    pub fn with_objects(mode: EvalMode, objects: &'a dyn ObjectResolver) -> Self {
        Self {
            mode,
            objects: Some(objects),
        }
    }

    /// See [`ObjectResolver::relative_transform`].
    pub fn relative_transform(&self, object: u64) -> Result<Mat4> {
        let objects = self
            .objects
            .context("This modifier references another object and needs a scene")?;
        let matrix = objects.relative_transform(object)?;
        ensure!(
            matrix.is_finite() && matrix.determinant().abs() > 1.0e-12,
            "The referenced object has a degenerate transform"
        );
        Ok(matrix)
    }

    /// See [`ObjectResolver::evaluated_mesh`].
    pub fn evaluated_mesh(&self, object: u64) -> Result<&'a Mesh> {
        let objects = self
            .objects
            .context("This modifier references another object and needs a scene")?;
        objects.evaluated_mesh(object)
    }

    /// The slot of the object being modified that holds `material`.
    pub fn material_slot(&self, material: u64) -> Result<u32> {
        let objects = self
            .objects
            .context("Setting a material needs the object's material slots and a scene")?;
        let slot = objects
            .material_slots()
            .iter()
            .position(|&id| id == material)
            .context("The material is not in this object's material slots. Add a slot for it")?;
        Ok(slot as u32)
    }
}

impl std::fmt::Debug for ModifierContext<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModifierContext")
            .field("mode", &self.mode)
            .field("objects", &self.objects.is_some())
            .finish()
    }
}

impl Modifier {
    /// A modifier named after its type, enabled in every mode.
    pub fn new(kind: ModifierKind) -> Self {
        Self {
            name: kind.label().to_owned(),
            enabled: true,
            show_in_viewport: true,
            show_in_render: true,
            kind,
        }
    }

    /// Whether the stack evaluates this modifier in `mode`.
    pub fn is_active(&self, mode: EvalMode) -> bool {
        self.enabled
            && match mode {
                EvalMode::Viewport => self.show_in_viewport,
                EvalMode::Render => self.show_in_render,
            }
    }

    /// Check the name and settings.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty()
                && self.name.len() <= MAX_MODIFIER_NAME
                && !self.name.chars().any(char::is_control),
            "Modifier names must be 1 to {MAX_MODIFIER_NAME} printable bytes"
        );
        self.kind
            .validate()
            .with_context(|| format!("Invalid settings in modifier '{}'", self.name))
    }

    /// Objects this modifier reads (their transforms or meshes).
    pub fn referenced_objects(&self) -> Vec<u64> {
        self.kind.referenced_objects()
    }

    /// Objects whose evaluated mesh this modifier reads, a subset of
    /// [`Modifier::referenced_objects`].
    pub fn referenced_meshes(&self) -> Vec<u64> {
        self.kind.referenced_meshes()
    }

    /// Run this one modifier on `mesh`, regardless of its visibility flags.
    pub fn apply(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mesh> {
        self.validate()?;
        let output = self.kind.apply(mesh, context)?;
        ensure!(
            output.positions.len() <= MAX_EVALUATED_VERTICES
                && output.faces.len() <= MAX_EVALUATED_FACES,
            "The result exceeds the two million vertex/face limit"
        );
        Ok(output)
    }
}

impl ModifierKind {
    /// Blender's name for this modifier type.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Mirror(_) => "Mirror",
            Self::Array(_) => "Array",
            Self::Subdivision(_) => "Subdivision",
            Self::Solidify(_) => "Solidify",
            Self::Weld(_) => "Weld",
            Self::Displace(_) => "Displace",
            Self::Triangulate(_) => "Triangulate",
            Self::Wireframe(_) => "Wireframe",
            Self::Smooth(_) => "Smooth",
            Self::LaplacianSmooth(_) => "Laplacian Smooth",
            Self::Screw(_) => "Screw",
            Self::Bevel(_) => "Bevel",
            Self::Decimate(_) => "Decimate",
            Self::Remesh(_) => "Remesh",
            Self::Boolean(_) => "Boolean",
            Self::Nodes(_) => "Geometry Nodes",
            Self::Unsupported(_) => "Unsupported",
        }
    }

    /// Check settings without evaluating.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Mirror(modifier) => modifier.validate(),
            Self::Array(modifier) => modifier.validate(),
            Self::Subdivision(modifier) => modifier.validate(),
            Self::Solidify(modifier) => modifier.validate(),
            Self::Weld(modifier) => modifier.validate(),
            Self::Displace(modifier) => modifier.validate(),
            Self::Triangulate(modifier) => modifier.validate(),
            Self::Wireframe(modifier) => modifier.validate(),
            Self::Smooth(modifier) => modifier.validate(),
            Self::LaplacianSmooth(modifier) => modifier.validate(),
            Self::Screw(modifier) => modifier.validate(),
            Self::Bevel(modifier) => modifier.validate(),
            Self::Decimate(modifier) => modifier.validate(),
            Self::Remesh(modifier) => modifier.validate(),
            Self::Boolean(modifier) => modifier.validate(),
            Self::Nodes(modifier) => modifier.validate(),
            Self::Unsupported(_) => Ok(()),
        }
    }

    fn referenced_objects(&self) -> Vec<u64> {
        match self {
            Self::Mirror(modifier) => modifier.mirror_object.into_iter().collect(),
            Self::Array(modifier) if modifier.use_object_offset => {
                modifier.offset_object.into_iter().collect()
            }
            Self::Screw(modifier) => modifier.axis_object.into_iter().collect(),
            Self::Boolean(modifier) => modifier.object.into_iter().collect(),
            Self::Nodes(modifier) => modifier.referenced_objects(),
            _ => Vec::new(),
        }
    }

    fn referenced_meshes(&self) -> Vec<u64> {
        match self {
            Self::Boolean(modifier) => modifier.object.into_iter().collect(),
            Self::Nodes(modifier) => modifier.referenced_objects(),
            _ => Vec::new(),
        }
    }

    /// Clear references to a removed object.
    pub(crate) fn forget_object(&mut self, object: u64) {
        match self {
            Self::Mirror(modifier) if modifier.mirror_object == Some(object) => {
                modifier.mirror_object = None;
            }
            Self::Array(modifier) if modifier.offset_object == Some(object) => {
                modifier.offset_object = None;
            }
            Self::Screw(modifier) if modifier.axis_object == Some(object) => {
                modifier.axis_object = None;
            }
            Self::Boolean(modifier) if modifier.object == Some(object) => {
                modifier.object = None;
            }
            Self::Nodes(modifier) => modifier.forget_object(object),
            _ => {}
        }
    }

    /// Point material references at `to` instead of `from` (after an
    /// object's slot got a copy of its material).
    pub(crate) fn replace_material(&mut self, from: u64, to: u64) {
        if let Self::Nodes(modifier) = self {
            modifier.replace_material(from, to);
        }
    }

    fn apply(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mesh> {
        match self {
            Self::Mirror(modifier) => modifier.apply(mesh, context),
            Self::Array(modifier) => modifier.apply(mesh, context),
            Self::Subdivision(modifier) => modifier.apply(mesh, context.mode),
            Self::Solidify(modifier) => modifier.apply(mesh),
            Self::Weld(modifier) => modifier.apply(mesh),
            Self::Displace(modifier) => modifier.apply(mesh),
            Self::Triangulate(modifier) => modifier.apply(mesh),
            Self::Wireframe(modifier) => modifier.apply(mesh),
            Self::Smooth(modifier) => modifier.apply(mesh),
            Self::LaplacianSmooth(modifier) => modifier.apply(mesh),
            Self::Screw(modifier) => modifier.apply(mesh, context),
            Self::Bevel(modifier) => modifier.apply(mesh),
            Self::Decimate(modifier) => modifier.apply(mesh),
            Self::Remesh(modifier) => modifier.apply(mesh),
            Self::Boolean(modifier) => modifier.apply(mesh, context),
            Self::Nodes(modifier) => modifier.apply(mesh, context),
            Self::Unsupported(_) => {
                bail!("This modifier type needs a newer version of Supersolid")
            }
        }
    }
}

/// Evaluate a stack strictly in viewport mode without a scene: the first
/// failing modifier fails the whole evaluation. Modifiers that are not
/// active in the viewport are skipped. Modifiers that reference other
/// objects fail; use [`evaluate_modifiers_with`] and a resolver for those.
pub fn evaluate_modifiers(base: &Mesh, modifiers: &[Modifier]) -> Result<Mesh> {
    evaluate_modifiers_with(base, modifiers, &ModifierContext::default())
}

/// Evaluate a stack strictly with an explicit context.
pub fn evaluate_modifiers_with(
    base: &Mesh,
    modifiers: &[Modifier],
    context: &ModifierContext,
) -> Result<Mesh> {
    ensure!(
        modifiers.len() <= MAX_MODIFIERS,
        "An object may have at most {MAX_MODIFIERS} modifiers"
    );
    base.validate().context("The base mesh is invalid")?;
    let mut current: Option<Mesh> = None;
    for modifier in modifiers.iter().filter(|m| m.is_active(context.mode)) {
        let input = current.as_ref().unwrap_or(base);
        let output = modifier
            .apply(input, context)
            .with_context(|| format!("Modifier '{}' failed", modifier.name))?;
        current = Some(output);
    }
    Ok(current.unwrap_or_else(|| base.clone()))
}

/// Evaluate a stack leniently, as the scene does: a failing modifier is
/// skipped and reported, and evaluation continues with its input. A boolean
/// that leaves nothing ends the stack with an empty mesh and a note.
pub fn evaluate_modifier_stack(
    base: &Mesh,
    modifiers: &[Modifier],
    context: &ModifierContext,
) -> StackEvaluation {
    evaluate_stack_from(base, modifiers, context, None, None).0
}

/// [`evaluate_modifier_stack`], going on from the result of the stack's first
/// active modifiers when `start` holds one (and how many they are). Also
/// returns the state after the first `keep` active modifiers, if evaluation
/// got there from an earlier one.
pub(crate) fn evaluate_stack_from(
    base: &Mesh,
    modifiers: &[Modifier],
    context: &ModifierContext,
    start: Option<(usize, &StackEvaluation)>,
    keep: Option<usize>,
) -> (StackEvaluation, Option<StackEvaluation>) {
    let (done, mut issues, mut current) = match start {
        Some((done, evaluation)) => (
            done,
            evaluation.issues.clone(),
            Some(std::borrow::Cow::Borrowed(&*evaluation.mesh)),
        ),
        None => (0, Vec::new(), None),
    };
    if start.is_some_and(|(_, evaluation)| evaluation.mesh.faces.is_empty()) {
        // Nothing was left to go on with.
        let mesh = Mesh::default().into();
        return (StackEvaluation { mesh, issues }, None);
    }
    if start.is_none() && modifiers.len() > MAX_MODIFIERS {
        issues.push(ModifierIssue {
            index: MAX_MODIFIERS,
            name: String::new(),
            message: format!("Only the first {MAX_MODIFIERS} modifiers are evaluated"),
        });
    }
    if start.is_none()
        && let Err(error) = base.validate()
    {
        issues.push(ModifierIssue {
            index: 0,
            name: String::new(),
            message: format!("The base mesh is invalid: {error:#}"),
        });
        let mesh = base.clone().into();
        return (StackEvaluation { mesh, issues }, None);
    }
    let mut kept = None;
    let active = modifiers
        .iter()
        .enumerate()
        .take(MAX_MODIFIERS)
        .filter(|(_, modifier)| modifier.is_active(context.mode));
    for (position, (index, modifier)) in active.enumerate().skip(done) {
        let input = current.as_deref().unwrap_or(base);
        if keep == Some(position) && position > done {
            kept = Some(StackEvaluation {
                mesh: input.clone().into(),
                issues: issues.clone(),
            });
        }
        match modifier.apply(input, context) {
            Ok(output) => current = Some(std::borrow::Cow::Owned(output)),
            Err(error) if error.is::<EmptyResult>() => {
                // A valid answer: the object is gone, and showing its input
                // instead would bring it back whole.
                issues.push(ModifierIssue {
                    index,
                    name: modifier.name.clone(),
                    message: "Nothing is left of this object. Move or resize the other one".into(),
                });
                let mesh = Mesh::default().into();
                return (StackEvaluation { mesh, issues }, kept);
            }
            Err(error) => issues.push(ModifierIssue {
                index,
                name: modifier.name.clone(),
                message: format!("{error:#}"),
            }),
        }
    }
    let mesh = current
        .map_or_else(|| base.clone(), std::borrow::Cow::into_owned)
        .into();
    (StackEvaluation { mesh, issues }, kept)
}

/// A content hash of a mesh: positions, faces, groups and attributes.
/// Used to key cached evaluations.
pub fn mesh_fingerprint(mesh: &Mesh) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write_usize(mesh.positions.len());
    for pair in mesh.positions.chunks(2) {
        let a = pair[0];
        let b = pair.get(1).copied().unwrap_or_default();
        hasher.write_u64(u64::from(a.x.to_bits()) | (u64::from(a.y.to_bits()) << 32));
        hasher.write_u64(u64::from(a.z.to_bits()) | (u64::from(b.x.to_bits()) << 32));
        hasher.write_u64(u64::from(b.y.to_bits()) | (u64::from(b.z.to_bits()) << 32));
    }
    hasher.write_usize(mesh.faces.len());
    for face in &mesh.faces {
        hasher.write_usize(face.len());
        for pair in face.chunks(2) {
            let second = pair.get(1).copied().unwrap_or(u32::MAX);
            hasher.write_u64(u64::from(pair[0]) | (u64::from(second) << 32));
        }
    }
    hasher.write_usize(mesh.groups.len());
    for &group in &mesh.groups {
        hasher.write_u32(group);
    }
    let attributes = &mesh.attributes;
    hasher.write_usize(attributes.active_uv_map);
    hasher.write_usize(attributes.uv_maps.len());
    for map in &attributes.uv_maps {
        hasher.write(map.name.as_bytes());
        hasher.write_usize(map.uvs.len());
        for face in &map.uvs {
            hasher.write_usize(face.len());
            for uv in face {
                hasher.write_u64(u64::from(uv.x.to_bits()) | (u64::from(uv.y.to_bits()) << 32));
            }
        }
    }
    hasher.write_usize(attributes.weights.len());
    for layer in &attributes.weights {
        hasher.write(layer.name.as_bytes());
        hasher.write_usize(layer.weights.len());
        for weight in &layer.weights {
            hasher.write_u32(weight.to_bits());
        }
    }
    for flags in [&attributes.seams, &attributes.sharp_edges] {
        hasher.write_usize(flags.len());
        for edge in flags {
            hasher.write_u64(u64::from(edge[0]) | (u64::from(edge[1]) << 32));
        }
    }
    hasher.write_usize(attributes.material_indices.len());
    for &slot in &attributes.material_indices {
        hasher.write_u32(slot);
    }
    hasher.write_usize(attributes.corner_normals.len());
    for &[x, y] in &attributes.corner_normals {
        hasher.write_u32(u32::from(x as u16) | (u32::from(y as u16) << 16));
    }
    hasher.finish()
}

/// A hash of what a modifier list computes. Names and visibility switches are
/// left out, and so is node graph layout (positions, collapsed nodes): changing
/// them needs no re-evaluation.
pub(crate) fn modifiers_fingerprint(modifiers: &[Modifier]) -> u64 {
    let mut hasher = FxHasher::default();
    for modifier in modifiers {
        let bytes = match &modifier.kind {
            ModifierKind::Nodes(nodes) => {
                serde_json::to_vec(&ModifierKind::Nodes(nodes.without_layout()))
            }
            kind => serde_json::to_vec(kind),
        };
        match bytes {
            Ok(bytes) => hasher.write(&bytes),
            Err(_) => hasher.write_u64(u64::MAX),
        }
    }
    hasher.write_usize(modifiers.len());
    hasher.finish()
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_type_reads_back_as_itself() {
        let kinds = [
            ModifierKind::Mirror(Default::default()),
            ModifierKind::Array(Default::default()),
            ModifierKind::Subdivision(Default::default()),
            ModifierKind::Solidify(Default::default()),
            ModifierKind::Weld(Default::default()),
            ModifierKind::Displace(Default::default()),
            ModifierKind::Triangulate(Default::default()),
            ModifierKind::Wireframe(Default::default()),
            ModifierKind::Smooth(Default::default()),
            ModifierKind::LaplacianSmooth(Default::default()),
            ModifierKind::Screw(Default::default()),
            ModifierKind::Bevel(Default::default()),
            ModifierKind::Decimate(Default::default()),
            ModifierKind::Remesh(Default::default()),
            ModifierKind::Boolean(Default::default()),
            ModifierKind::Nodes(Default::default()),
        ];
        assert_eq!(kinds.len(), KNOWN_TYPES.len());
        for kind in kinds {
            let json = serde_json::to_value(&kind).unwrap();
            assert!(KNOWN_TYPES.contains(&json["type"].as_str().unwrap()));
            assert_eq!(serde_json::from_value::<ModifierKind>(json).unwrap(), kind);
        }
        // A known type with broken settings is an error, not a newer type.
        let broken = serde_json::json!({"type": "mirror", "axes": 3});
        assert!(serde_json::from_value::<ModifierKind>(broken).is_err());
        assert!(serde_json::from_value::<ModifierKind>(serde_json::json!({})).is_err());
    }

    #[test]
    fn evaluation_goes_on_from_any_stage() {
        let base = Mesh::primitive(crate::Primitive::Cube);
        let stack: Vec<Modifier> = [
            ModifierKind::Subdivision(Default::default()),
            ModifierKind::Mirror(MirrorModifier {
                axes: [false, false, true],
                merge: false,
                ..Default::default()
            }),
            // Fails, and stays reported at its own row.
            ModifierKind::Weld(WeldModifier {
                merge_distance: 100.0,
                ..Default::default()
            }),
            ModifierKind::Array(Default::default()),
        ]
        .into_iter()
        .map(Modifier::new)
        .collect();
        let context = ModifierContext::default();
        let whole = evaluate_modifier_stack(&base, &stack, &context);
        assert_eq!(whole.issues.len(), 1, "{:?}", whole.issues);
        for keep in 1..4 {
            let (again, kept) = evaluate_stack_from(&base, &stack, &context, None, Some(keep));
            assert_eq!((&again.mesh, &again.issues), (&whole.mesh, &whole.issues));
            let kept = kept.unwrap();
            let start = Some((keep, &kept));
            let (resumed, _) = evaluate_stack_from(&base, &stack, &context, start, Some(keep));
            assert_eq!(
                (&resumed.mesh, &resumed.issues),
                (&whole.mesh, &whole.issues)
            );
        }
    }
}
