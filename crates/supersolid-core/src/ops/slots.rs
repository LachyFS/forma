//! Material slot ops: `add_material_slot`, `remove_material_slot`,
//! `move_material_slot`, `set_slot_material`, `assign_material_slot` and
//! `select_material_slot` (see [`crate::material_slots`]).
//!
//! Slots are numbered from 0 in the object's slot order. Materials are
//! named by their data-block name or `#id`; `add_material_slot` and
//! `set_slot_material` can instead create a new material from a preset.
use super::{Outcome, find_preset, resolve};
use crate::{MAX_MATERIAL_SLOTS, Material, Scene};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

/// Add a material slot after the object's last slot. `material` reuses an
/// existing material by name or `#id`; otherwise a new material is made,
/// from `preset` when given, named `name` (default "Material"). Objects
/// sharing the mesh data get the slot too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AddMaterialSlotOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Name of a new material.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Remove slot `slot`. Its faces fall back to the slot above (slot 0's to
/// the new slot 0), later slots move up one. An object keeps one slot; the
/// material itself stays in the scene.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RemoveMaterialSlotOp {
    pub target: String,
    pub slot: usize,
}

/// Move slot `slot` to position `to`; faces keep their materials.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MoveMaterialSlotOp {
    pub target: String,
    pub slot: usize,
    pub to: usize,
}

/// Put a material in slot `slot` of this object only: an existing material
/// by name or `#id`, or a new one from `preset` (named `name`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetSlotMaterialOp {
    pub target: String,
    pub slot: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Assign faces of a mesh object to slot `slot` (Edit mode Assign).
/// `faces` are face indices; `all` assigns every face. The WebMCP tool
/// uses the current Edit mode face selection when neither is given.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AssignMaterialSlotOp {
    pub target: String,
    pub slot: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faces: Vec<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

/// List the faces that draw with slot `slot` (Edit mode Select). The
/// scene does not change; the outcome's `faces` holds the indices, and the
/// WebMCP tool and the app select them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SelectMaterialSlotOp {
    pub target: String,
    pub slot: usize,
}

/// A material by data-block name, then by `#id`.
pub fn resolve_material(scene: &Scene, name: &str) -> Result<u64> {
    if let Some(data) = scene.materials.iter().find(|data| data.name == name) {
        return Ok(data.id);
    }
    let trimmed = name.trim().trim_start_matches('#');
    if let Ok(id) = trimmed.parse::<u64>()
        && scene.material(id).is_some()
    {
        return Ok(id);
    }
    let names: Vec<&str> = scene
        .materials
        .iter()
        .take(12)
        .map(|data| data.name.as_str())
        .collect();
    if names.is_empty() {
        bail!("No material named `{name}` · the scene has no materials");
    }
    bail!(
        "No material named `{name}` · materials include: {}",
        names.join(", ")
    )
}

/// The material an op names: existing, or new from a preset.
fn chosen_material(
    scene: &mut Scene,
    material: Option<&str>,
    preset: Option<&str>,
    name: Option<&str>,
) -> Result<(u64, bool)> {
    match (material, preset) {
        (Some(_), Some(_)) => bail!("Give `material` or `preset`, not both"),
        (Some(material), None) => {
            ensure!(
                name.is_none(),
                "`name` names a new material; rename existing materials with set"
            );
            Ok((resolve_material(scene, material)?, false))
        }
        (None, preset) => {
            let material = match preset {
                Some(preset) => find_preset(preset)?.material(),
                None => Material::default(),
            };
            let id = scene.create_material_data(name.unwrap_or("Material"), material)?;
            Ok((id, true))
        }
    }
}

fn slot_count(scene: &Scene, id: u64, target: &str) -> Result<usize> {
    let count = scene.material_slots(id).len();
    ensure!(count > 0, "`{target}` has no material slots");
    Ok(count)
}

fn check_slot(scene: &Scene, id: u64, target: &str, slot: usize) -> Result<()> {
    let count = slot_count(scene, id, target)?;
    ensure!(
        slot < count,
        "`{target}` has no slot {slot} · its slots are 0 to {}",
        count - 1
    );
    Ok(())
}

fn material_name(scene: &Scene, id: u64) -> String {
    scene
        .material(id)
        .map_or_else(String::new, |data| data.name.clone())
}

pub(super) fn add_material_slot(scene: &mut Scene, op: &AddMaterialSlotOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    let count = slot_count(scene, id, &op.target)?;
    ensure!(
        count < MAX_MATERIAL_SLOTS,
        "`{}` already has {MAX_MATERIAL_SLOTS} material slots",
        op.target
    );
    let (material, created) = chosen_material(
        scene,
        op.material.as_deref(),
        op.preset.as_deref(),
        op.name.as_deref(),
    )?;
    let slot = scene.push_material_slot(id, material)?;
    let mut outcome = Outcome::object("add_material_slot", scene, id);
    outcome.changed.push(format!(
        "slot {slot}: {}{}",
        material_name(scene, material),
        if created { " (new)" } else { "" }
    ));
    outcome.slot = Some(slot);
    outcome.notes.extend(linked_note(scene, id));
    Ok(outcome)
}

pub(super) fn remove_material_slot(
    scene: &mut Scene,
    op: &RemoveMaterialSlotOp,
) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    check_slot(scene, id, &op.target, op.slot)?;
    let material = scene.material_slots(id)[op.slot];
    let moved = scene
        .faces_in_slot(id, op.slot)
        .map_or(0, |faces| faces.len());
    scene.remove_material_slot(id, op.slot)?;
    let mut outcome = Outcome::object("remove_material_slot", scene, id);
    outcome.changed.push(format!(
        "removed slot {}: {}",
        op.slot,
        material_name(scene, material)
    ));
    if moved > 0 {
        outcome.notes.push(format!(
            "{moved} face{} moved to slot {}",
            if moved == 1 { "" } else { "s" },
            op.slot.saturating_sub(1)
        ));
    }
    outcome.notes.extend(linked_note(scene, id));
    Ok(outcome)
}

pub(super) fn move_material_slot(scene: &mut Scene, op: &MoveMaterialSlotOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    check_slot(scene, id, &op.target, op.slot)?;
    check_slot(scene, id, &op.target, op.to)?;
    scene.move_material_slot(id, op.slot, op.to)?;
    let mut outcome = Outcome::object("move_material_slot", scene, id);
    outcome
        .changed
        .push(format!("slot {} -> {}", op.slot, op.to));
    outcome.slot = Some(op.to);
    outcome.notes.extend(linked_note(scene, id));
    Ok(outcome)
}

pub(super) fn set_slot_material(scene: &mut Scene, op: &SetSlotMaterialOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    check_slot(scene, id, &op.target, op.slot)?;
    ensure!(
        op.material.is_some() || op.preset.is_some(),
        "Give `material` (an existing material) or `preset` (a new one)"
    );
    let (material, created) = chosen_material(
        scene,
        op.material.as_deref(),
        op.preset.as_deref(),
        op.name.as_deref(),
    )?;
    scene.assign_material(id, op.slot, material)?;
    let mut outcome = Outcome::object("set_slot_material", scene, id);
    outcome.changed.push(format!(
        "slot {}: {}{}",
        op.slot,
        material_name(scene, material),
        if created { " (new)" } else { "" }
    ));
    outcome.slot = Some(op.slot);
    Ok(outcome)
}

pub(super) fn assign_material_slot(
    scene: &mut Scene,
    op: &AssignMaterialSlotOp,
) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    check_slot(scene, id, &op.target, op.slot)?;
    ensure!(
        !(op.all && !op.faces.is_empty()),
        "Give `faces` or `all`, not both"
    );
    let face_count = scene
        .object_mesh(id)
        .with_context(|| format!("`{}` has no mesh", op.target))?
        .faces
        .len();
    let faces: Vec<usize> = if op.all {
        (0..face_count).collect()
    } else {
        ensure!(
            !op.faces.is_empty(),
            "Give the faces to assign (`faces`) or `all`"
        );
        op.faces.clone()
    };
    if let Some(&missing) = faces.iter().find(|&&face| face >= face_count) {
        bail!(
            "`{}` has no face {missing} · it has {face_count} faces",
            op.target
        );
    }
    let changed = scene.assign_faces_to_slot(id, faces.iter().copied(), op.slot)?;
    let mut outcome = Outcome::object("assign_material_slot", scene, id);
    outcome.changed.push(format!(
        "{changed} face{} to slot {}",
        if changed == 1 { "" } else { "s" },
        op.slot
    ));
    outcome.slot = Some(op.slot);
    outcome.faces = faces;
    Ok(outcome)
}

pub(super) fn select_material_slot(scene: &Scene, op: &SelectMaterialSlotOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    check_slot(scene, id, &op.target, op.slot)?;
    let faces = scene.faces_in_slot(id, op.slot)?;
    let mut outcome = Outcome::object("select_material_slot", scene, id);
    outcome.slot = Some(op.slot);
    if faces.is_empty() {
        outcome.notes.push(format!("No faces use slot {}", op.slot));
    }
    outcome.faces = faces;
    Ok(outcome)
}

/// A note when other objects share the mesh and so the slot change.
fn linked_note(scene: &Scene, id: u64) -> Option<String> {
    let mesh = scene.object(id)?.mesh_id()?;
    let users = scene.mesh_users(mesh);
    (users > 1).then(|| {
        format!(
            "{} other object{} sharing this mesh got the same slot change",
            users - 1,
            if users == 2 { "" } else { "s" }
        )
    })
}
