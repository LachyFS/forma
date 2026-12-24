//! `solid exec`: a transactional batch of ops, the primary agent API.
//!
//! The script is a JSON array of ops (or `{"ops": [...]}`). Scene ops are
//! the shared vocabulary of `supersolid_core::ops`; `import`, `export` and
//! `render` are file operations available only here. Every op runs against
//! a staged copy of the scene; the file is saved only if all of them succeed
//! and the scene validates. `export` and `render` see the scene as it is at
//! their position in the batch, but write their files only after the save.
//! Their settings are checked at that position, so a wrong one fails like any
//! other op; an error that shows only while writing reports that the scene
//! was saved. `--dry-run` runs everything except the save and those writes.
use crate::output::Output;
use crate::world::{WorldOptions, parse_world};
use crate::{cad, document, exchange, render};
use anyhow::{Context, Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use supersolid_core::Scene;
use supersolid_core::ops::{
    self, AddGeometryNodesOp, AddMaterialSlotOp, AddNodeOp, AddOp, AssignMaterialSlotOp,
    DeleteKeyframeOp, DuplicateOp, ExposeInputOp, InsertKeyframeOp, LinkNodesOp, MaterialOp,
    MoveMaterialSlotOp, Op, ParentOp, RemoveMaterialSlotOp, RemoveNodeOp, RemoveOp, RenameOp,
    SelectMaterialSlotOp, SetFrameOp, SetFrameRangeOp, SetInterpolationOp, SetModifierInputOp,
    SetNodeOp, SetOp, SetSlotMaterialOp, UnlinkNodesOp, ViewOp,
};

/// One step of an exec script. Scene ops share their shape with the
/// WebMCP tools; `import`, `export` and `render` are CLI-only.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ExecOp {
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
    Import(ImportOp),
    Export(ExportOp),
    Render(RenderOp),
}

/// Import an .obj, .stl, .step, .gltf or .glb file as new objects.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportOp {
    pub path: PathBuf,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub unit: exchange::Unit,
}

/// Export visible geometry (or `selected` objects) to .3mf, .stl, .step,
/// .obj, .gltf or .glb. 3MF is always millimetres with Z up.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportOp {
    pub path: PathBuf,
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub unit: exchange::Unit,
}

/// Render a PNG; fields mirror `solid render`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenderOp {
    pub out: PathBuf,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub samples: Option<u32>,
    /// rendered, preview, solid or wireframe.
    #[serde(default)]
    pub mode: Option<String>,
    /// `view` or a camera object.
    #[serde(default)]
    pub camera: Option<String>,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub denoise: bool,
    #[serde(default)]
    pub exposure: Option<f32>,
    /// Stop sampling after this many seconds.
    #[serde(default)]
    pub time_limit: Option<f64>,
    /// Clamp Indirect (default 10; 0 disables it).
    #[serde(default)]
    pub indirect_clamp: Option<f32>,
    /// constant, studio, courtyard, sunset or hdri:PATH.
    #[serde(default)]
    pub world: Option<String>,
    /// Environment rotation about +Y in degrees.
    #[serde(default)]
    pub world_rotation: Option<f32>,
    #[serde(default)]
    pub world_strength: Option<f32>,
}

impl RenderOp {
    fn options(&self) -> Result<render::Options> {
        let defaults = render::Options::default();
        let mode = match self.mode.as_deref() {
            None | Some("rendered") => render::Mode::Rendered,
            Some("preview") => render::Mode::Preview,
            Some("solid") => render::Mode::Solid,
            Some("wireframe") => render::Mode::Wireframe,
            Some(other) => bail!("Unknown mode `{other}` · rendered, preview, solid or wireframe"),
        };
        let world = WorldOptions {
            world: self
                .world
                .as_deref()
                .map(parse_world)
                .transpose()
                .map_err(anyhow::Error::msg)?,
            world_rotation: self.world_rotation.unwrap_or(0.0),
            world_strength: self.world_strength.unwrap_or(1.0),
        };
        Ok(render::Options {
            width: self.width.unwrap_or(defaults.width),
            height: self.height.unwrap_or(defaults.height),
            samples: self.samples,
            time_limit: self.time_limit,
            mode,
            camera: self.camera.clone().unwrap_or(defaults.camera),
            backend: self.backend.clone().unwrap_or(defaults.backend),
            denoise: self.denoise,
            exposure: self.exposure,
            indirect_clamp: self.indirect_clamp.unwrap_or(defaults.indirect_clamp),
            world,
            ..defaults
        })
    }
}

/// A failed step: which op, and why.
#[derive(Debug)]
pub struct StepError {
    pub index: usize,
    pub op: String,
    pub message: String,
    /// The step failed while writing its file, after the scene was saved.
    /// Running the batch again would apply its edits twice.
    pub saved: bool,
}

impl std::fmt::Display for StepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "op {} ({}) failed: {} · {}",
            self.index,
            self.op,
            self.message,
            if self.saved {
                "the scene was saved"
            } else {
                "nothing was saved"
            }
        )
    }
}

impl std::error::Error for StepError {}

/// Parse a script: an array of ops or an object with an `ops` array. Each
/// op is checked separately so errors name its index.
pub fn parse(text: &str) -> Result<Vec<ExecOp>> {
    let value: Value = serde_json::from_str(text).context("The script is not valid JSON")?;
    let list = match value {
        Value::Array(list) => list,
        Value::Object(mut map) => match map.remove("ops") {
            Some(Value::Array(list)) => list,
            _ => bail!("A script is a JSON array of ops, or an object with an `ops` array"),
        },
        _ => bail!("A script is a JSON array of ops, or an object with an `ops` array"),
    };
    list.into_iter()
        .enumerate()
        .map(|(index, value)| {
            let op = value
                .get("op")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned();
            serde_json::from_value(value).map_err(|error| {
                StepError {
                    index,
                    op,
                    message: format!("{error} · see `solid schema ops`"),
                    saved: false,
                }
                .into()
            })
        })
        .collect()
}

enum Effect {
    Export {
        scene: Box<Scene>,
        op: ExportOp,
    },
    Render {
        scene: Box<Scene>,
        out: PathBuf,
        options: render::Options,
    },
}

#[derive(Serialize)]
struct Step {
    index: usize,
    op: String,
    #[serde(flatten)]
    result: Value,
}

pub fn run(file: &Path, script: &str, dry_run: bool, out: &mut Output) -> Result<()> {
    let text = if script == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("Could not read the script from stdin")?;
        text
    } else {
        std::fs::read_to_string(script).with_context(|| format!("Could not read {script}"))?
    };
    let script_ops = parse(&text)?;
    let mut scene = document::load(file, out)?;
    let mut steps = Vec::new();
    let mut effects = Vec::new();
    let fail = |index: usize, op: &str, error: anyhow::Error, saved: bool| -> anyhow::Error {
        StepError {
            index,
            op: op.into(),
            message: format!("{error:#}"),
            saved,
        }
        .into()
    };
    for (index, step) in script_ops.into_iter().enumerate() {
        let (name, result): (&str, Result<Value>) = match step {
            ExecOp::Import(op) => (
                "import",
                exchange::import(&mut scene, &op.path, op.name.as_deref(), op.unit)
                    .and_then(|report| Ok(serde_json::to_value(report)?)),
            ),
            ExecOp::Export(op) => {
                // Exports need current tessellations of parts added earlier.
                let result = cad::regenerate_pending(&mut scene).and_then(|_| {
                    exchange::check(&scene, &op.path, &op.selected)?;
                    effects.push((
                        index,
                        Effect::Export {
                            scene: Box::new(scene.clone()),
                            op: op.clone(),
                        },
                    ));
                    Ok(json!({"path": op.path, "deferred": true}))
                });
                ("export", result)
            }
            ExecOp::Render(op) => {
                let result = op.options().and_then(|options| {
                    cad::regenerate_pending(&mut scene)?;
                    render::check(&scene, &op.out, &options)?;
                    effects.push((
                        index,
                        Effect::Render {
                            scene: Box::new(scene.clone()),
                            out: op.out.clone(),
                            options,
                        },
                    ));
                    Ok(json!({"out": op.out, "deferred": true}))
                });
                ("render", result)
            }
            scene_op => {
                let op = scene_op_of(scene_op);
                let name = op.name();
                (
                    name,
                    ops::apply_staged(&mut scene, &op)
                        .and_then(|outcome| Ok(serde_json::to_value(outcome)?)),
                )
            }
        };
        match result {
            Ok(result) => steps.push(Step {
                index,
                op: name.into(),
                result,
            }),
            Err(error) => return Err(fail(index, name, error, false)),
        }
    }
    let parts = cad::regenerate_pending(&mut scene)?;
    out.parts(&parts);
    scene
        .validate()
        .context("The batch would leave an invalid scene · nothing was saved")?;
    if dry_run {
        out.line(format!(
            "Dry run: {} op(s) succeeded; {} not modified",
            steps.len(),
            file.display()
        ));
    } else {
        document::save(&scene, file)?;
        out.line(format!(
            "Applied {} op(s) and saved {}",
            steps.len(),
            file.display()
        ));
    }
    let mut outputs = Vec::new();
    if !dry_run {
        for (index, effect) in effects {
            match effect {
                Effect::Export { scene, op } => {
                    let report = exchange::export(&scene, &op.path, &op.selected, op.unit)
                        .with_context(|| format!("Could not export {}", op.path.display()))
                        .map_err(|error| fail(index, "export", error, true))?;
                    out.line(format!("Exported {}", op.path.display()));
                    outputs.push(serde_json::to_value(report)?);
                }
                Effect::Render {
                    scene,
                    out: path,
                    options,
                } => {
                    let report = render::render(*scene, &path, &options)
                        .with_context(|| format!("Could not render {}", path.display()))
                        .map_err(|error| fail(index, "render", error, true))?;
                    out.render(&report);
                    outputs.push(serde_json::to_value(report)?);
                }
            }
        }
    }
    for step in &steps {
        if let Some(notes) = step.result.get("notes").and_then(Value::as_array) {
            for note in notes.iter().filter_map(Value::as_str) {
                out.note(&format!("op {}: {note}", step.index));
            }
        }
    }
    out.set("file", json!(file));
    out.set("dry_run", json!(dry_run));
    out.set("saved", json!(!dry_run));
    out.set("steps", serde_json::to_value(&steps)?);
    if !outputs.is_empty() {
        out.set("outputs", Value::Array(outputs));
    }
    Ok(())
}

fn scene_op_of(op: ExecOp) -> Op {
    match op {
        ExecOp::Add(op) => Op::Add(op),
        ExecOp::Set(op) => Op::Set(op),
        ExecOp::Remove(op) => Op::Remove(op),
        ExecOp::Duplicate(op) => Op::Duplicate(op),
        ExecOp::Rename(op) => Op::Rename(op),
        ExecOp::Parent(op) => Op::Parent(op),
        ExecOp::Material(op) => Op::Material(op),
        ExecOp::View(op) => Op::View(op),
        ExecOp::InsertKeyframe(op) => Op::InsertKeyframe(op),
        ExecOp::DeleteKeyframe(op) => Op::DeleteKeyframe(op),
        ExecOp::SetFrame(op) => Op::SetFrame(op),
        ExecOp::SetFrameRange(op) => Op::SetFrameRange(op),
        ExecOp::SetInterpolation(op) => Op::SetInterpolation(op),
        ExecOp::AddGeometryNodes(op) => Op::AddGeometryNodes(op),
        ExecOp::AddNode(op) => Op::AddNode(op),
        ExecOp::RemoveNode(op) => Op::RemoveNode(op),
        ExecOp::LinkNodes(op) => Op::LinkNodes(op),
        ExecOp::UnlinkNodes(op) => Op::UnlinkNodes(op),
        ExecOp::SetNode(op) => Op::SetNode(op),
        ExecOp::ExposeInput(op) => Op::ExposeInput(op),
        ExecOp::SetModifierInput(op) => Op::SetModifierInput(op),
        ExecOp::AddMaterialSlot(op) => Op::AddMaterialSlot(op),
        ExecOp::RemoveMaterialSlot(op) => Op::RemoveMaterialSlot(op),
        ExecOp::MoveMaterialSlot(op) => Op::MoveMaterialSlot(op),
        ExecOp::SetSlotMaterial(op) => Op::SetSlotMaterial(op),
        ExecOp::AssignMaterialSlot(op) => Op::AssignMaterialSlot(op),
        ExecOp::SelectMaterialSlot(op) => Op::SelectMaterialSlot(op),
        ExecOp::Import(_) | ExecOp::Export(_) | ExecOp::Render(_) => {
            unreachable!("file ops are handled by the caller")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_parse_with_indexed_errors() {
        let ops = parse(r#"[{"op":"add","kind":"sphere"},{"op":"render","out":"a.png"}]"#).unwrap();
        assert_eq!(ops.len(), 2);
        let ops = parse(r#"{"ops":[{"op":"view","frame":true}]}"#).unwrap();
        assert_eq!(ops.len(), 1);
        let error =
            parse(r#"[{"op":"add","kind":"cube"},{"op":"add","kind":"blob"}]"#).unwrap_err();
        let step = error.downcast_ref::<StepError>().unwrap();
        assert_eq!((step.index, step.op.as_str()), (1, "add"));
        assert!(parse("{}").is_err());
    }
}
