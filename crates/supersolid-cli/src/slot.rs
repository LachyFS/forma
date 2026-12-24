//! `solid slot`: material slots from the command line. Each editing
//! subcommand runs one of the shared ops (`add_material_slot`,
//! `remove_material_slot`, `move_material_slot`, `set_slot_material`,
//! `assign_material_slot`, `select_material_slot`), so scripts can use the
//! same ops through `solid exec`. `list` prints the slots.
use crate::output::Output;
use crate::{document, edit};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use serde_json::json;
use std::path::PathBuf;
use supersolid_core::ops::{
    self, AddMaterialSlotOp, AssignMaterialSlotOp, MoveMaterialSlotOp, Op, RemoveMaterialSlotOp,
    SelectMaterialSlotOp, SetSlotMaterialOp,
};

#[derive(Args)]
pub struct SlotArgs {
    #[command(subcommand)]
    command: SlotCommand,
}

#[derive(Subcommand)]
enum SlotCommand {
    /// List an object's slots: material, faces per slot.
    List { file: PathBuf, target: String },
    /// Add a slot after the last one, with an existing material or a new one.
    Add {
        file: PathBuf,
        target: String,
        /// An existing material (name or #id).
        #[arg(long, conflicts_with = "preset")]
        material: Option<String>,
        /// Make a new material from this preset (see `solid presets`).
        #[arg(long)]
        preset: Option<String>,
        /// Name of the new material.
        #[arg(long, conflicts_with = "material")]
        name: Option<String>,
    },
    /// Remove a slot; its faces fall back to the slot above.
    Remove {
        file: PathBuf,
        target: String,
        slot: usize,
    },
    /// Move slot SLOT to position TO; faces keep their materials.
    Move {
        file: PathBuf,
        target: String,
        slot: usize,
        to: usize,
    },
    /// Put an existing material (or a new one from --preset) in a slot.
    Set {
        file: PathBuf,
        target: String,
        slot: usize,
        /// An existing material (name or #id).
        material: Option<String>,
        #[arg(long, conflicts_with = "material")]
        preset: Option<String>,
        /// Name of the new material made from --preset.
        #[arg(long, requires = "preset")]
        name: Option<String>,
    },
    /// Assign faces to a slot: --faces 0,3,4 or --all.
    Assign {
        file: PathBuf,
        target: String,
        slot: usize,
        #[arg(long, value_delimiter = ',', required_unless_present = "all")]
        faces: Vec<usize>,
        #[arg(long, conflicts_with = "faces")]
        all: bool,
    },
    /// Print the faces that use a slot.
    Select {
        file: PathBuf,
        target: String,
        slot: usize,
    },
}

pub fn run(args: SlotArgs, out: &mut Output) -> Result<()> {
    match args.command {
        SlotCommand::List { file, target } => list(&file, &target, out),
        SlotCommand::Add {
            file,
            target,
            material,
            preset,
            name,
        } => edit(
            &file,
            Op::AddMaterialSlot(AddMaterialSlotOp {
                target,
                material,
                preset,
                name,
            }),
            out,
        ),
        SlotCommand::Remove { file, target, slot } => edit(
            &file,
            Op::RemoveMaterialSlot(RemoveMaterialSlotOp { target, slot }),
            out,
        ),
        SlotCommand::Move {
            file,
            target,
            slot,
            to,
        } => edit(
            &file,
            Op::MoveMaterialSlot(MoveMaterialSlotOp { target, slot, to }),
            out,
        ),
        SlotCommand::Set {
            file,
            target,
            slot,
            material,
            preset,
            name,
        } => {
            if material.is_none() && preset.is_none() {
                bail!("Give a material name or --preset");
            }
            edit(
                &file,
                Op::SetSlotMaterial(SetSlotMaterialOp {
                    target,
                    slot,
                    material,
                    preset,
                    name,
                }),
                out,
            )
        }
        SlotCommand::Assign {
            file,
            target,
            slot,
            faces,
            all,
        } => edit(
            &file,
            Op::AssignMaterialSlot(AssignMaterialSlotOp {
                target,
                slot,
                faces,
                all,
            }),
            out,
        ),
        SlotCommand::Select { file, target, slot } => {
            let scene = document::load(&file, out)?;
            let outcome = ops::apply(
                &mut scene.clone(),
                &Op::SelectMaterialSlot(SelectMaterialSlotOp { target, slot }),
            )?;
            let faces: Vec<String> = outcome.faces.iter().map(usize::to_string).collect();
            out.line(format!(
                "Slot {slot} of `{}`: {} face{}{}",
                outcome.name.as_deref().unwrap_or_default(),
                faces.len(),
                if faces.len() == 1 { "" } else { "s" },
                if faces.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", faces.join(","))
                }
            ));
            out.set("outcome", serde_json::to_value(&outcome)?);
            Ok(())
        }
    }
}

fn list(file: &PathBuf, target: &str, out: &mut Output) -> Result<()> {
    let scene = document::load(file, out)?;
    let id = ops::resolve(&scene, target)?;
    let counts = scene.slot_face_counts(id);
    let mut slots = Vec::new();
    for (slot, &material) in scene.material_slots(id).iter().enumerate() {
        let data = scene.material(material);
        let name = data.map_or("", |data| data.name.as_str());
        let users = scene.material_users(material);
        let faces = counts.get(slot).copied().unwrap_or(0);
        out.line(format!(
            "{slot:>3}  {name}  {faces} face{}{}",
            if faces == 1 { "" } else { "s" },
            if users > 1 {
                format!(" · shared by {users} objects")
            } else {
                String::new()
            }
        ));
        slots.push(json!({
            "slot": slot,
            "material": name,
            "material_id": material,
            "faces": faces,
            "users": users,
        }));
    }
    if slots.is_empty() {
        out.line(format!("`{target}` has no material slots"));
    }
    out.set("slots", json!(slots));
    out.set("file", json!(file));
    Ok(())
}
