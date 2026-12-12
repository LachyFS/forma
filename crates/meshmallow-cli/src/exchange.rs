//! OBJ, STL and STEP import and export.
use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use meshmallow_cad::protocol::StepPart;
use meshmallow_core::{ObjectData, Scene, ops};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// A length unit for STL, which stores none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    #[default]
    Mm,
    Cm,
    M,
    In,
}

impl Unit {
    pub fn metres(self) -> f32 {
        match self {
            Self::Mm => 0.001,
            Self::Cm => 0.01,
            Self::M => 1.0,
            Self::In => 0.0254,
        }
    }
}

impl schemars::JsonSchema for Unit {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Unit".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "enum": ["mm", "cm", "m", "in"],
            "description": "STL length unit (STL files carry none)"
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Obj,
    Stl,
    Step,
}

fn format_of(path: &Path) -> Result<Format> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    Ok(match extension.as_str() {
        "obj" => Format::Obj,
        "stl" => Format::Stl,
        "step" | "stp" => Format::Step,
        _ => bail!(
            "{} needs an .obj, .stl, .step or .stp extension",
            path.display()
        ),
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportReport {
    pub id: u64,
    pub name: String,
    pub format: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Import a file as a new object. STEP files become CAD parts and are
/// regenerated immediately.
pub fn import(
    scene: &mut Scene,
    path: &Path,
    name: Option<&str>,
    unit: Unit,
) -> Result<ImportReport> {
    let format = format_of(path)?;
    ensure!(path.is_file(), "{} does not exist", path.display());
    let mut notes = Vec::new();
    let id = match format {
        Format::Obj => scene.import_obj(path)?,
        Format::Stl => {
            notes.push(format!(
                "STL coordinates read as {}",
                format!("{unit:?}").to_lowercase()
            ));
            scene.import_stl(path, unit.metres())?
        }
        Format::Step => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("Could not read {}", path.display()))?;
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("STEP part");
            let label: String = stem.chars().filter(|c| !c.is_control()).take(100).collect();
            let part = crate::cad::import_step(&label, text)?;
            let id = scene.add_part(&label, part)?;
            for report in crate::cad::regenerate_pending(scene)? {
                notes.extend(report.issues);
            }
            id
        }
    };
    if let Some(name) = name {
        ops::apply(
            scene,
            &ops::Op::Rename(ops::RenameOp {
                target: id.to_string(),
                name: name.into(),
            }),
        )?;
    }
    Ok(ImportReport {
        id,
        name: scene
            .object(id)
            .map(|object| object.name.clone())
            .unwrap_or_default(),
        format: match format {
            Format::Obj => "obj",
            Format::Stl => "stl",
            Format::Step => "step",
        },
        notes,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct ExportReport {
    pub path: String,
    pub format: &'static str,
    pub objects: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Export effectively visible geometry, optionally only `selected` objects.
/// Parts must already be regenerated.
pub fn export(scene: &Scene, path: &Path, selected: &[String], unit: Unit) -> Result<ExportReport> {
    let format = format_of(path)?;
    let selection: Option<BTreeSet<u64>> = if selected.is_empty() {
        None
    } else {
        Some(
            selected
                .iter()
                .map(|name| ops::resolve(scene, name.trim()))
                .collect::<Result<_>>()?,
        )
    };
    let included = |id: u64| {
        scene.is_effectively_visible(id) && selection.as_ref().is_none_or(|set| set.contains(&id))
    };
    let mut notes = Vec::new();
    let mut objects = Vec::new();
    match format {
        Format::Obj | Format::Stl => {
            for object in &scene.objects {
                if included(object.id) && scene.object_mesh(object.id).is_some() {
                    objects.push(object.name.clone());
                }
            }
            ensure!(
                !objects.is_empty(),
                "Nothing to export · no visible mesh or part geometry{}",
                if selection.is_some() {
                    " among the selected objects"
                } else {
                    ""
                }
            );
            if format == Format::Obj {
                // The OBJ writer exports every mesh instance; drop the rest
                // from a copy, keeping the hierarchy for world transforms.
                let mut copy = scene.clone();
                for object in &mut copy.objects {
                    if !included(object.id) {
                        object.data = ObjectData::Empty { display_size: 1.0 };
                    }
                }
                copy.purge_orphans();
                copy.export_obj(path)?;
            } else {
                let selection: BTreeSet<u64> = scene
                    .objects
                    .iter()
                    .filter(|object| included(object.id))
                    .map(|object| object.id)
                    .collect();
                scene.export_stl(path, unit.metres(), Some(&selection))?;
                notes.push(format!(
                    "STL written in {}",
                    format!("{unit:?}").to_lowercase()
                ));
            }
        }
        Format::Step => {
            let mut parts = Vec::new();
            for object in &scene.objects {
                if !included(object.id) {
                    continue;
                }
                let transform = scene
                    .world_transform(object.id)
                    .context("Invalid object hierarchy")?;
                if let Some(part) = scene.object_part(object.id) {
                    parts.push(StepPart {
                        name: object.name.clone(),
                        part: part.clone(),
                        transform,
                    });
                    objects.push(object.name.clone());
                } else if object.data.is_editable_mesh()
                    && let Some(mesh) = scene.object_mesh(object.id)
                {
                    match meshmallow_cad::check_closed_manifold(mesh) {
                        Ok(()) => {
                            parts.push(StepPart {
                                name: object.name.clone(),
                                part: meshmallow_cad::part_from_mesh(&object.name, mesh, None),
                                transform,
                            });
                            objects.push(object.name.clone());
                        }
                        Err(reason) => {
                            notes.push(format!("Skipped mesh `{}`: {reason}", object.name))
                        }
                    }
                }
            }
            ensure!(
                !parts.is_empty(),
                "Nothing to export as STEP · it needs parts or closed meshes"
            );
            let text = crate::cad::export_step(parts)?;
            write_atomic(path, text.as_bytes())?;
        }
    }
    Ok(ExportReport {
        path: path.display().to_string(),
        format: match format {
            Format::Obj => "obj",
            Format::Stl => "stl",
            Format::Step => "step",
        },
        objects,
        notes,
    })
}

/// Write beside the destination, then rename over it.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let name = path.file_name().context("A file name is required")?;
    let mut temporary = name.to_os_string();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = path.with_file_name(temporary);
    std::fs::write(&temporary, bytes)
        .with_context(|| format!("Could not write {}", path.display()))?;
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?;
    Ok(())
}
