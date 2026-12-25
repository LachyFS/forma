//! OBJ, STL, STEP and glTF import and export, and 3MF export.
use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use supersolid_cad::protocol::StepPart;
use supersolid_core::{EvalMode, GltfExportOptions, Mesh, Scene, ThreeMfOptions, ops, threemf};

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
    ThreeMf,
    Gltf,
    Glb,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Obj => "obj",
            Self::Stl => "stl",
            Self::Step => "step",
            Self::ThreeMf => "3mf",
            Self::Gltf => "gltf",
            Self::Glb => "glb",
        }
    }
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
        "3mf" => Format::ThreeMf,
        "gltf" => Format::Gltf,
        "glb" => Format::Glb,
        _ => bail!(
            "{} needs an .obj, .stl, .step, .stp, .3mf, .gltf or .glb extension",
            path.display()
        ),
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportReport {
    /// The new object; for glTF, the first top-level object.
    pub id: u64,
    pub name: String,
    pub format: &'static str,
    /// Every object a glTF import created.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Import a file as a new object. STEP files become CAD parts and are
/// regenerated immediately. glTF files bring their whole node hierarchy,
/// with cameras, lights, materials and animation.
pub fn import(
    scene: &mut Scene,
    path: &Path,
    name: Option<&str>,
    unit: Unit,
) -> Result<ImportReport> {
    let format = format_of(path)?;
    ensure!(path.is_file(), "{} does not exist", path.display());
    let mut notes = Vec::new();
    let mut objects = Vec::new();
    let id = match format {
        Format::Obj => {
            let (id, left_out) = scene.import_obj_with_notes(path)?;
            notes.extend(left_out);
            id
        }
        Format::Stl => {
            notes.push(format!(
                "STL coordinates read as {}",
                format!("{unit:?}").to_lowercase()
            ));
            let (id, left_out) = scene.import_stl_with_notes(path, unit.metres())?;
            notes.extend(left_out);
            id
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
        Format::ThreeMf => bail!(
            "3MF files can only be written. Import {} as STL, STEP or glTF instead",
            path.display()
        ),
        Format::Gltf | Format::Glb => {
            let report = scene.import_gltf(path)?;
            notes.extend(report.notes);
            objects = report
                .objects
                .iter()
                .filter_map(|id| scene.object(*id))
                .map(|object| object.name.clone())
                .collect();
            if name.is_some() && report.roots.len() > 1 {
                notes.push(format!(
                    "--name renamed the first of {} top-level objects",
                    report.roots.len()
                ));
            }
            *report
                .roots
                .first()
                .context("The glTF file created no objects")?
        }
    };
    if let Some(name) = name {
        ops::rename_object(scene, id, name)?;
        scene
            .validate()
            .context("The edit would leave an invalid scene")?;
    }
    Ok(ImportReport {
        id,
        name: scene
            .object(id)
            .map(|object| object.name.clone())
            .unwrap_or_default(),
        format: format.name(),
        objects,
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

/// What an export covers.
struct Plan {
    format: Format,
    /// The objects named by the caller, visible or not.
    selection: Option<BTreeSet<u64>>,
    /// The visible objects among them.
    included: BTreeSet<u64>,
}

/// Whether the modifiers of a mesh object take all of it away, as a boolean
/// with a larger object does.
fn nothing_left(scene: &Scene, id: u64) -> bool {
    scene
        .object(id)
        .is_some_and(|object| object.data.is_editable_mesh())
        && scene
            .evaluated_mesh(id, EvalMode::Viewport)
            .is_some_and(|mesh| mesh.faces.is_empty())
}

fn plan(scene: &Scene, path: &Path, selected: &[String]) -> Result<Plan> {
    let format = format_of(path)?;
    check_folder(path)?;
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
    let included: BTreeSet<u64> = scene
        .objects
        .iter()
        .map(|object| object.id)
        .filter(|&id| {
            scene.is_effectively_visible(id)
                && selection.as_ref().is_none_or(|set| set.contains(&id))
        })
        .collect();
    let (any, needs) = match format {
        Format::Obj | Format::Stl | Format::ThreeMf => (
            included
                .iter()
                .any(|&id| scene.object_mesh(id).is_some() && !nothing_left(scene, id)),
            "mesh or part geometry",
        ),
        Format::Step | Format::Gltf | Format::Glb => (!included.is_empty(), "objects"),
    };
    ensure!(
        any,
        "Nothing to export · no visible {needs}{}",
        if selection.is_some() {
            " among the selected objects"
        } else {
            ""
        }
    );
    Ok(Plan {
        format,
        selection,
        included,
    })
}

/// Check everything about an export that shows before the file is written:
/// its format, folder and selection, and that there is something to write.
/// What STEP can hold is only known once the kernel has built it.
pub fn check(scene: &Scene, path: &Path, selected: &[String]) -> Result<()> {
    let plan = plan(scene, path, selected)?;
    if plan.format == Format::Step {
        step_file(scene, &plan.included, &mut Vec::new())?;
    }
    Ok(())
}

/// Six times the volume a closed mesh encloses, negative when its faces
/// point inward as those of a cavity do.
fn signed_volume(mesh: &Mesh) -> f64 {
    let origin = mesh.positions[0].as_dvec3();
    mesh.triangles()
        .iter()
        .map(|triangle| {
            let [a, b, c] = triangle.map(|i| mesh.positions[i as usize].as_dvec3() - origin);
            a.dot(b.cross(c))
        })
        .sum()
}

/// The solids a mesh object becomes in a STEP file, or why it cannot be
/// one. A solid is one connected body, and modifiers such as Array make
/// several.
fn mesh_solids(mesh: &Mesh) -> std::result::Result<Vec<Mesh>, String> {
    supersolid_cad::check_closed_manifold(mesh)?;
    let pieces = mesh.loose_parts();
    if pieces.len() > 1 && pieces.iter().any(|piece| signed_volume(piece) < 0.0) {
        return Err("The mesh encloses a cavity, which STEP export cannot write".into());
    }
    Ok(pieces)
}

/// What one object adds to a STEP file.
struct StepObject<'a> {
    name: &'a str,
    mesh: bool,
    solids: Vec<StepPart>,
}

/// The objects of a STEP file: CAD parts as they are, and closed meshes with
/// their modifiers applied. Meshes that cannot be solid go to `notes`.
fn step_objects<'a>(
    scene: &'a Scene,
    included: &BTreeSet<u64>,
    notes: &mut Vec<String>,
) -> Result<Vec<StepObject<'a>>> {
    let mut objects = Vec::new();
    for object in &scene.objects {
        if !included.contains(&object.id) || nothing_left(scene, object.id) {
            continue;
        }
        let part = scene.object_part(object.id);
        let solids = if let Some(part) = part {
            vec![part.clone()]
        } else if object.data.is_editable_mesh()
            && let Some(mesh) = scene.evaluated_mesh(object.id, EvalMode::Viewport)
        {
            match mesh_solids(mesh) {
                Ok(pieces) => pieces
                    .iter()
                    .map(|piece| supersolid_cad::part_from_mesh(&object.name, piece, None))
                    .collect(),
                Err(reason) => {
                    notes.push(format!("Skipped mesh `{}`: {reason}", object.name));
                    continue;
                }
            }
        } else {
            continue;
        };
        let transform = scene
            .world_transform(object.id)
            .context("Invalid object hierarchy")?;
        let solids = solids.into_iter().enumerate();
        objects.push(StepObject {
            name: &object.name,
            mesh: part.is_none(),
            solids: solids
                .map(|(index, part)| StepPart {
                    name: match index {
                        0 => object.name.clone(),
                        _ => format!("{}.{index:03}", object.name),
                    },
                    part,
                    transform,
                })
                .collect(),
        });
    }
    Ok(objects)
}

/// The text of a STEP file, and the names of the objects in it. The kernel
/// refuses some closed meshes, such as one whose pieces touch at a corner.
/// Those go to `notes`, so that they do not cost the file.
fn step_file(
    scene: &Scene,
    included: &BTreeSet<u64>,
    notes: &mut Vec<String>,
) -> Result<(String, Vec<String>)> {
    let mut objects = step_objects(scene, included, notes)?;
    let write = |objects: &[StepObject]| {
        let solids = objects.iter().flat_map(|object| &object.solids);
        crate::cad::export_step(solids.cloned().collect(), scene.units)
    };
    let mut text = None;
    if !objects.is_empty() {
        text = write(&objects).ok();
    }
    if text.is_none() {
        // The kernel does not say which object it refused.
        let mut accepted = Vec::new();
        for object in objects {
            match write(std::slice::from_ref(&object)) {
                Ok(_) => accepted.push(object),
                Err(error) if object.mesh => {
                    // The reason starts with the feature `part_from_mesh`
                    // made, which nobody has seen.
                    let reason = format!("{error:#}");
                    let reason = reason.trim_start_matches("Mesh body: ");
                    notes.push(format!("Skipped mesh `{}`: {reason}", object.name));
                }
                Err(error) => {
                    return Err(error.context(format!("Could not export part `{}`", object.name)));
                }
            }
        }
        objects = accepted;
    }
    if objects.is_empty() {
        let reasons: String = notes.iter().take(3).map(|n| format!(" · {n}")).collect();
        let more = match notes.len().saturating_sub(3) {
            0 => String::new(),
            more => format!(" · and {more} more"),
        };
        bail!("Nothing to export as STEP · it needs parts or closed meshes{reasons}{more}");
    }
    let text = match text {
        Some(text) => text,
        None => write(&objects)?,
    };
    let names = objects.iter().map(|object| object.name.to_owned());
    Ok((text, names.collect()))
}

/// Export effectively visible geometry, optionally only `selected` objects.
/// glTF also carries the hierarchy, cameras, lights, materials and
/// animation. 3MF is millimetres with Z up. Parts must already be
/// regenerated.
pub fn export(scene: &Scene, path: &Path, selected: &[String], unit: Unit) -> Result<ExportReport> {
    let Plan {
        format,
        selection,
        included,
    } = plan(scene, path, selected)?;
    let mut notes = Vec::new();
    let objects = match format {
        Format::Obj | Format::Stl => {
            if format == Format::Obj {
                scene.export_obj_selected(path, &included)?;
            } else {
                scene.export_stl(path, unit.metres(), Some(&included))?;
                notes.push(format!(
                    "STL written in {}",
                    format!("{unit:?}").to_lowercase()
                ));
            }
            scene
                .objects
                .iter()
                .filter(|object| {
                    included.contains(&object.id)
                        && scene.object_mesh(object.id).is_some()
                        && !nothing_left(scene, object.id)
                })
                .map(|object| object.name.clone())
                .collect()
        }
        Format::Step => {
            let (text, objects) = step_file(scene, &included, &mut notes)?;
            write_atomic(path, text.as_bytes())?;
            objects
        }
        Format::ThreeMf => {
            let export = threemf::encode(
                scene,
                &ThreeMfOptions {
                    title: path
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    selection: selection.clone(),
                    thumbnail: None,
                },
            )?;
            write_atomic(path, &export.bytes)?;
            notes.extend(export.notes);
            export.objects
        }
        Format::Gltf | Format::Glb => {
            let export = scene.export_gltf(
                path,
                &GltfExportOptions {
                    binary: format == Format::Glb,
                    selection,
                    animation: true,
                },
            )?;
            notes.extend(export.notes);
            export.objects
        }
    };
    // A modifier that fails is skipped, so the file lacks what it does. One
    // that takes all of the object away ends the stack with the last issue.
    for &id in &included {
        let object = scene.object(id).map_or("", |object| object.name.as_str());
        let mut issues = scene.modifier_issues(id, EvalMode::Viewport);
        let last = nothing_left(scene, id).then(|| issues.pop()).flatten();
        notes.extend(issues.iter().map(|issue| {
            format!(
                "`{object}` is exported without its {} modifier: {}",
                issue.name, issue.message
            )
        }));
        notes.extend(last.map(|issue| {
            format!(
                "`{object}` has no shape in the file: its {} modifier leaves nothing of it",
                issue.name
            )
        }));
    }
    Ok(ExportReport {
        path: path.display().to_string(),
        format: format.name(),
        objects,
        notes,
    })
}

/// Refuse an output whose folder is missing, before any work is done.
pub fn check_folder(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure!(
            parent.is_dir(),
            "Folder {} does not exist",
            parent.display()
        );
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::Primitive;

    #[test]
    fn a_mesh_becomes_one_solid_for_each_piece() {
        let cube = Mesh::primitive(Primitive::Cube);
        assert_eq!(mesh_solids(&cube).unwrap().len(), 1);
        let with = |scale: f32, x: f32| {
            let mut mesh = cube.clone();
            let base = mesh.positions.len() as u32;
            for point in &cube.positions {
                mesh.positions
                    .push(*point * scale.abs() + supersolid_core::Vec3::X * x);
            }
            for face in &cube.faces {
                let mut face: Vec<u32> = face.iter().map(|v| v + base).collect();
                if scale < 0.0 {
                    face.reverse();
                }
                mesh.faces.push(face);
            }
            Mesh::new(mesh.positions, mesh.faces)
        };
        assert_eq!(mesh_solids(&with(1.0, 5.0)).unwrap().len(), 2);
        // Faces that point inward bound a hole in the solid around them.
        let error = mesh_solids(&with(-0.5, 0.0)).unwrap_err();
        assert!(error.contains("cavity"), "{error}");
        assert!(mesh_solids(&Mesh::primitive(Primitive::Plane)).is_err());
    }
}
