//! Geometry node ops: `add_geometry_nodes`, `add_node`, `remove_node`,
//! `link_nodes`, `unlink_nodes`, `set_node`, `expose_input` and
//! `set_modifier_input`, plus the [`node_graph`] and [`node_kinds`] reads.
//!
//! Nodes are addressed by name (every node gets a unique one, such as
//! `Distribute` or `UV sphere.001`) or by id as `#4`. Sockets use the
//! snake_case names [`node_kinds`] lists. Every edit re-evaluates the
//! object and reports the result, or the failing node, in the outcome's
//! notes.
use super::{Outcome, Values, resolve, resolve_material};
use crate::geometry_nodes::{
    GeoNode, GeoNodeKind, GeometryGraph, GeometryNodesModifier, GeometryPreset, display_name,
};
use crate::shader_graph::{
    Fallback, GraphKind, SocketDef, SocketType, Value as GraphValue, input_slot,
};
use crate::{EvalMode, Modifier, ModifierKind, Scene};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Add a Geometry Nodes modifier to a mesh object. `preset` picks the
/// starting graph: `passthrough` (Group Input to Group Output, the
/// default) or `scatter_on_surface` (small ico spheres scattered over the
/// surface with random size and rotation; exposes Density, Seed and Size).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AddGeometryNodesOp {
    pub target: String,
    #[serde(default)]
    pub preset: GeometryPreset,
    /// Modifier name (default "Geometry Nodes", made unique).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Add a node to a Geometry Nodes modifier's graph. `kind` is a node type
/// id from `node_kinds` (`uv_sphere`, `distribute_points_on_faces`,
/// `instance_on_points`, `math`...). `settings` choose options such as
/// `{"operation": "multiply"}` or, for `object_info`, `{"object": "Rock"}`
/// (for `set_material`, `{"material": "Red"}`: the object gains a slot for
/// the material if it has none); `values` set unlinked inputs (`{"radius": 0.2}`, vectors as
/// `[x, y, z]`). Setting keys are also accepted in `values`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AddNodeOp {
    pub target: String,
    /// The modifier's name (default: the object's last Geometry Nodes
    /// modifier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
    pub kind: String,
    /// A unique node name (default: the type's label, numbered if taken).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Canvas position in pixels (default: right of the rightmost node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub settings: Values,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub values: Values,
}

/// Remove a node and its links.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RemoveNodeOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
    /// Node name or `#id`.
    pub node: String,
}

/// Link an output of node `from` to an input of node `to`. Without
/// `output` the first output that fits is used; without `input` the first
/// free input that accepts it. A new link into an input replaces the old
/// one, except on Join Geometry, which takes many.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LinkNodesOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
}

/// Remove the links into `input` of node `to` (only those from node `from`
/// when given).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UnlinkNodesOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
    pub to: String,
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// Change a node: `values` for unlinked inputs, `settings` for options
/// (setting keys are also accepted in `values`), `name` to rename it and
/// `at` to move it on the canvas.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetNodeOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
    pub node: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub values: Values,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub settings: Values,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f32; 2]>,
}

/// Expose a node input as a field on the modifier (Blender's group
/// input): it is linked from the Group Input node and its value is set
/// with `set_modifier_input` or on the modifier row in the editor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ExposeInputOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
    pub node: String,
    pub input: String,
    /// The field's name (default: the input's label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Set exposed modifier inputs by name: `{"Density": 25, "Seed": 3}`.
/// Values are clamped to each input's range.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetModifierInputOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifier: Option<String>,
    pub values: Values,
}

// ---------------------------------------------------------------- reads

/// A socket as [`node_graph`] and [`node_kinds`] describe it.
#[derive(Clone, Debug, Serialize)]
pub struct SocketInfo {
    pub name: String,
    pub label: String,
    #[serde(rename = "type")]
    pub ty: SocketType,
    /// The constant an unlinked input uses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    /// What an unlinked field input reads instead of a constant
    /// (`Position`, `Normal`, `ID`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub implicit: Option<&'static str>,
    /// `Node:output` links arriving here.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
}

/// A node option and its choices.
#[derive(Clone, Debug, Serialize)]
pub struct SettingInfo {
    pub key: String,
    pub label: String,
    pub choices: Vec<Value>,
    pub default: Value,
}

/// A node type for agents: id, sockets and settings.
#[derive(Clone, Debug, Serialize)]
pub struct NodeKindInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<SettingInfo>,
    pub inputs: Vec<SocketInfo>,
    pub outputs: Vec<SocketInfo>,
}

/// One node of a graph.
#[derive(Clone, Debug, Serialize)]
pub struct NodeInfo {
    pub id: u32,
    pub name: String,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub settings: Map<String, Value>,
    pub position: [f32; 2],
    pub inputs: Vec<SocketInfo>,
    pub outputs: Vec<SocketInfo>,
}

/// An exposed modifier input.
#[derive(Clone, Debug, Serialize)]
pub struct GroupInputInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: SocketType,
    pub value: Value,
    pub min: f32,
    pub max: f32,
}

/// A Geometry Nodes modifier's graph and its last evaluation.
#[derive(Clone, Debug, Serialize)]
pub struct NodeGraphInfo {
    pub object: String,
    pub modifier: String,
    pub enabled: bool,
    pub inputs: Vec<GroupInputInfo>,
    pub nodes: Vec<NodeInfo>,
    /// `From:output -> To:input`.
    pub links: Vec<String>,
    /// Why evaluation failed, naming the node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The evaluated object mesh when evaluation succeeded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

/// A value as JSON in its socket's type: integers as whole numbers,
/// booleans as `true`/`false`, floats rounded to six decimals so 0.06 does
/// not print as 0.0599999986.
fn json_value(ty: SocketType, value: GraphValue) -> Value {
    let round = |v: f32| (f64::from(v) * 1.0e6).round() / 1.0e6;
    match (ty, value) {
        (SocketType::Integer, GraphValue::Float(v)) => json!(v.round() as i64),
        (SocketType::Boolean, GraphValue::Float(v)) => json!(v > 0.5),
        (_, GraphValue::Float(v)) => json!(round(v)),
        (_, GraphValue::Vec3(v)) => json!(v.map(round)),
    }
}

/// `Node:output`, with an exposed input's name after Group Input slots.
fn source_label(graph: &GeometryGraph, from: u32, output: &str) -> String {
    let node = graph
        .node(from)
        .map_or("?".to_owned(), |n| display_name(n).to_owned());
    match input_slot(output).and_then(|slot| graph.inputs.get(slot)) {
        Some(input) => format!("{node}:{output} ({})", input.name),
        None => format!("{node}:{output}"),
    }
}

fn implicit(def: &SocketDef) -> Option<&'static str> {
    match def.fallback {
        Fallback::Coord(coord) => Some(coord.label()),
        _ => None,
    }
}

fn socket_info(def: &SocketDef, value: Option<GraphValue>) -> SocketInfo {
    SocketInfo {
        name: def.name.to_owned(),
        label: def.label.to_owned(),
        ty: def.ty,
        value: value.map(|value| json_value(def.ty, value)),
        implicit: implicit(def),
        links: Vec::new(),
    }
}

/// The JSON fields of a node's settings (its kind without the type tag).
fn settings_json(kind: &GeoNodeKind) -> Map<String, Value> {
    match serde_json::to_value(kind) {
        Ok(Value::Object(mut map)) => {
            map.remove("type");
            map
        }
        _ => Map::new(),
    }
}

/// The settings of `kind` with their choices, found by trying every
/// option of the editor's menus.
fn setting_infos(kind: &GeoNodeKind) -> Vec<SettingInfo> {
    let base = settings_json(kind);
    let mut infos = Vec::new();
    for (index, (label, choices, current)) in kind.options().into_iter().enumerate() {
        let values: Vec<Map<String, Value>> = (0..choices.len())
            .map(|choice| {
                let mut copy = kind.clone();
                copy.set_option(index, choice);
                settings_json(&copy)
            })
            .collect();
        let key = values.iter().find_map(|map| {
            map.iter()
                .find(|(key, value)| base.get(*key) != Some(*value))
                .map(|(key, _)| key.clone())
        });
        let Some(key) = key else { continue };
        infos.push(SettingInfo {
            label: label.to_owned(),
            choices: values
                .iter()
                .map(|map| map.get(&key).cloned().unwrap_or(Value::Null))
                .collect(),
            default: values
                .get(current)
                .and_then(|map| map.get(&key).cloned())
                .unwrap_or(Value::Null),
            key,
        });
    }
    if matches!(kind, GeoNodeKind::ObjectInfo { .. }) {
        infos.push(SettingInfo {
            key: "object".into(),
            label: "Object (a mesh object's name or #id)".into(),
            choices: Vec::new(),
            default: Value::Null,
        });
    }
    if matches!(kind, GeoNodeKind::SetMaterial { .. }) {
        infos.push(SettingInfo {
            key: "material".into(),
            label: "Material (a material's name or #id; the object gains a slot for it)".into(),
            choices: Vec::new(),
            default: Value::Null,
        });
    }
    infos
}

/// Every geometry node type with its sockets and settings.
pub fn node_kinds() -> Vec<NodeKindInfo> {
    let mut kinds = GeoNodeKind::catalog();
    kinds.insert(1, GeoNodeKind::GroupOutput);
    kinds
        .iter()
        .map(|kind| NodeKindInfo {
            id: kind.id(),
            label: kind.label(),
            category: kind.category().label(),
            settings: setting_infos(kind),
            inputs: kind
                .inputs()
                .iter()
                .map(|d| {
                    socket_info(
                        d,
                        match d.fallback {
                            Fallback::Value(v) => Some(v),
                            _ => None,
                        },
                    )
                })
                .collect(),
            outputs: kind
                .outputs_with(&[])
                .iter()
                .map(|d| socket_info(d, None))
                .collect(),
        })
        .collect()
}

/// Describe the Geometry Nodes modifier `modifier` (default: the last one)
/// of `target`, with the result of evaluating it.
pub fn node_graph(scene: &Scene, target: &str, modifier: Option<&str>) -> Result<NodeGraphInfo> {
    let object = resolve(scene, target)?;
    let (index, entry) = find_modifier(scene, object, modifier)?;
    let ModifierKind::Nodes(nodes) = &entry.kind else {
        bail!("`{}` is not a Geometry Nodes modifier", entry.name);
    };
    let graph = &nodes.graph;
    let name_of = |id: u32| {
        graph
            .node(id)
            .map_or("?".to_owned(), |n| display_name(n).to_owned())
    };
    let infos = graph
        .nodes
        .iter()
        .map(|node| node_info(scene, graph, node))
        .collect();
    let links = graph
        .links
        .iter()
        .map(|l| {
            format!(
                "{} -> {}:{}",
                source_label(graph, l.from, &l.output),
                name_of(l.to),
                l.input
            )
        })
        .collect();
    let error = scene
        .modifier_issues(object, EvalMode::Viewport)
        .into_iter()
        .find(|issue| issue.index == index)
        .map(|issue| issue.message);
    let result = (error.is_none() && entry.is_active(EvalMode::Viewport))
        .then(|| scene.evaluated_mesh(object, EvalMode::Viewport))
        .flatten()
        .map(|mesh| json!({"vertices": mesh.positions.len(), "faces": mesh.faces.len()}));
    Ok(NodeGraphInfo {
        object: scene
            .object(object)
            .map(|o| o.name.clone())
            .unwrap_or_default(),
        modifier: entry.name.clone(),
        enabled: entry.is_active(EvalMode::Viewport),
        inputs: graph
            .inputs
            .iter()
            .map(|input| GroupInputInfo {
                name: input.name.clone(),
                ty: input.ty,
                value: json_value(input.ty, input.value),
                min: input.min,
                max: input.max,
            })
            .collect(),
        nodes: infos,
        links,
        error,
        result,
    })
}

fn node_info(scene: &Scene, graph: &GeometryGraph, node: &GeoNode) -> NodeInfo {
    let mut settings = settings_json(&node.kind);
    if let Some(Value::Number(id)) = settings.get("object")
        && let Some(object) = id.as_u64().and_then(|id| scene.object(id))
    {
        settings.insert("object".into(), json!(object.name));
    }
    if let Some(Value::Number(id)) = settings.get("material")
        && let Some(material) = id.as_u64().and_then(|id| scene.material(id))
    {
        settings.insert("material".into(), json!(material.name));
    }
    let links_into = |input: &str| -> Vec<String> {
        graph
            .links
            .iter()
            .filter(|l| l.to == node.id && l.input == input)
            .map(|l| source_label(graph, l.from, &l.output))
            .collect()
    };
    let inputs = node
        .kind
        .inputs()
        .iter()
        .filter_map(|def| {
            let links = links_into(def.name);
            if !node.kind.input_visible(def.name) && links.is_empty() {
                return None;
            }
            let mut info = socket_info(def, node.value(def.name));
            info.links = links;
            Some(info)
        })
        .collect();
    let outputs = graph
        .outputs_of(node)
        .iter()
        .filter(|def| node.kind.output_visible(def.name))
        .map(|def| {
            let mut info = socket_info(def, None);
            if input_slot(def.name).is_some() {
                info.label = graph.socket_label(def).to_owned();
            }
            info
        })
        .collect();
    NodeInfo {
        id: node.id,
        name: display_name(node).to_owned(),
        kind: node.kind.id(),
        settings,
        position: node.position,
        inputs,
        outputs,
    }
}

// ---------------------------------------------------------------- edits

/// The Geometry Nodes modifier named `name`, or the object's last one.
fn find_modifier<'a>(
    scene: &'a Scene,
    object: u64,
    name: Option<&str>,
) -> Result<(usize, &'a Modifier)> {
    let label = scene
        .object(object)
        .map(|o| o.name.clone())
        .unwrap_or_default();
    let modifiers = scene
        .object_modifiers(object)
        .with_context(|| format!("`{label}` is not a mesh object"))?;
    match name {
        Some(name) => modifiers
            .iter()
            .enumerate()
            .find(|(_, m)| m.name == name)
            .with_context(|| {
                let names: Vec<&str> = modifiers.iter().map(|m| m.name.as_str()).collect();
                format!(
                    "`{label}` has no modifier named `{name}` · modifiers: {}",
                    if names.is_empty() {
                        "none".into()
                    } else {
                        names.join(", ")
                    }
                )
            }),
        None => modifiers
            .iter()
            .enumerate()
            .rev()
            .find(|(_, m)| matches!(m.kind, ModifierKind::Nodes(_)))
            .with_context(|| {
                format!(
                    "`{label}` has no Geometry Nodes modifier · add one with add_geometry_nodes"
                )
            }),
    }
}

/// Edit a Geometry Nodes graph in place: `edit` changes it and returns
/// what changed; the modifier is then validated as a whole (links, object
/// references and dependency cycles) and the result reported.
fn edit_graph(
    scene: &mut Scene,
    op: &str,
    target: &str,
    modifier: Option<&str>,
    edit: impl FnOnce(&Scene, &mut GeometryGraph) -> Result<Vec<String>>,
) -> Result<Outcome> {
    let object = resolve(scene, target)?;
    let (index, entry) = find_modifier(scene, object, modifier)?;
    let mut entry = entry.clone();
    let ModifierKind::Nodes(nodes) = &mut entry.kind else {
        bail!("`{}` is not a Geometry Nodes modifier", entry.name);
    };
    let changed = edit(scene, &mut nodes.graph)?;
    // Set Material nodes assign slots, so the materials they name need one.
    let mut notes = Vec::new();
    for material in nodes.referenced_materials() {
        if !scene.material_slots(object).contains(&material) {
            let slot = scene.push_material_slot(object, material)?;
            let name = scene.material(material).map_or("", |m| m.name.as_str());
            notes.push(format!("Added slot {slot} for material {name}"));
        }
    }
    scene.set_modifier(object, index, entry)?;
    let mut outcome = Outcome::object(op, scene, object);
    outcome.changed = changed;
    outcome.notes = notes;
    outcome.notes.extend(evaluation_notes(scene, object, index));
    Ok(outcome)
}

/// What evaluating the object now gives: its size, or the failing node.
fn evaluation_notes(scene: &Scene, object: u64, index: usize) -> Vec<String> {
    let issues = scene.modifier_issues(object, EvalMode::Viewport);
    if let Some(issue) = issues.iter().find(|issue| issue.index == index) {
        return vec![format!("Geometry nodes failed: {}", issue.message)];
    }
    let active = scene
        .object_modifiers(object)
        .and_then(|m| m.get(index))
        .is_some_and(|m| m.is_active(EvalMode::Viewport));
    match scene.evaluated_mesh(object, EvalMode::Viewport) {
        Some(mesh) if active => vec![format!(
            "Result: {} vertices, {} faces",
            mesh.positions.len(),
            mesh.faces.len()
        )],
        _ => Vec::new(),
    }
}

/// A node input value from JSON: a number, a boolean or `[x, y, z]`.
fn graph_value(key: &str, value: &Value) -> Result<GraphValue> {
    match value {
        Value::Number(n) => Ok(GraphValue::Float(
            n.as_f64().map(|v| v as f32).unwrap_or(f32::NAN),
        )),
        Value::Bool(b) => Ok(GraphValue::Float(f32::from(*b))),
        Value::Array(items) if items.len() == 3 => {
            let mut v = [0.0; 3];
            for (slot, item) in v.iter_mut().zip(items) {
                *slot = item
                    .as_f64()
                    .with_context(|| format!("`{key}` must hold numbers"))?
                    as f32;
            }
            Ok(GraphValue::Vec3(v))
        }
        _ => bail!("`{key}` takes a number, a boolean or [x, y, z]"),
    }
}

/// Keys of `values` that are settings of `kind`, moved into `settings`.
fn split_settings(kind: &GeoNodeKind, settings: &Values, values: &Values) -> (Values, Values) {
    let keys: Vec<String> = setting_infos(kind).into_iter().map(|s| s.key).collect();
    let mut settings = settings.clone();
    let mut inputs = Values::new();
    for (key, value) in values {
        if keys.contains(key) && kind.inputs().iter().all(|d| d.name != key) {
            settings.insert(key.clone(), value.clone());
        } else {
            inputs.insert(key.clone(), value.clone());
        }
    }
    (settings, inputs)
}

/// `kind` with `settings` applied. Object names resolve to ids.
fn apply_settings(scene: &Scene, kind: &GeoNodeKind, settings: &Values) -> Result<GeoNodeKind> {
    if settings.is_empty() {
        return Ok(kind.clone());
    }
    let infos = setting_infos(kind);
    let mut json = match serde_json::to_value(kind)? {
        Value::Object(map) => map,
        _ => bail!("Node settings could not be read"),
    };
    for (key, value) in settings {
        let Some(info) = infos.iter().find(|i| i.key == *key) else {
            let known: Vec<&str> = infos.iter().map(|i| i.key.as_str()).collect();
            bail!(
                "{} has no setting `{key}` · settings: {}",
                kind.label(),
                if known.is_empty() {
                    "none".into()
                } else {
                    known.join(", ")
                }
            );
        };
        let value = match (key.as_str(), value) {
            ("object", Value::Null) => Value::Null,
            ("object", Value::String(name)) => json!(resolve(scene, name)?),
            ("object", _) => bail!("`object` takes an object name"),
            ("material", Value::Null) => Value::Null,
            ("material", Value::String(name)) => json!(resolve_material(scene, name)?),
            ("material", _) => bail!("`material` takes a material name"),
            (_, Value::String(text)) => {
                let normalized = text.trim().to_lowercase().replace(['-', ' '], "_");
                Value::String(normalized)
            }
            (_, other) => other.clone(),
        };
        if !info.choices.is_empty() && !info.choices.contains(&value) {
            bail!(
                "`{key}` of {} must be one of {}",
                kind.label(),
                info.choices
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if value.is_null() {
            json.remove(key);
        } else {
            json.insert(key.clone(), value);
        }
    }
    serde_json::from_value(Value::Object(json))
        .map_err(|error| anyhow!("Invalid settings for {}: {error}", kind.label()))
}

fn set_values(graph: &mut GeometryGraph, node: u32, values: &Values) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    for (key, value) in values {
        graph.set_input(node, key, graph_value(key, value)?)?;
        changed.push(key.clone());
    }
    Ok(changed)
}

fn node_name(graph: &GeometryGraph, id: u32) -> String {
    graph
        .node(id)
        .map(|n| display_name(n).to_owned())
        .unwrap_or_default()
}

pub(super) fn add_geometry_nodes(scene: &mut Scene, op: &AddGeometryNodesOp) -> Result<Outcome> {
    let object = resolve(scene, &op.target)?;
    let mut modifier = Modifier::new(ModifierKind::Nodes(GeometryNodesModifier::from_preset(
        op.preset,
    )));
    if let Some(name) = &op.name {
        modifier.name = name.clone();
    }
    let index = scene.add_modifier(object, modifier)?;
    let mut outcome = Outcome::object("add_geometry_nodes", scene, object);
    let modifier = &scene.object_modifiers(object).unwrap_or_default()[index];
    outcome.changed = vec![format!("modifiers.{}", modifier.name)];
    if let ModifierKind::Nodes(nodes) = &modifier.kind
        && !nodes.graph.inputs.is_empty()
    {
        let inputs: Vec<&str> = nodes.graph.inputs.iter().map(|i| i.name.as_str()).collect();
        outcome
            .notes
            .push(format!("Exposed inputs: {}", inputs.join(", ")));
    }
    outcome.notes.extend(evaluation_notes(scene, object, index));
    Ok(outcome)
}

pub(super) fn add_node(scene: &mut Scene, op: &AddNodeOp) -> Result<Outcome> {
    let kind = GeoNodeKind::from_id(&op.kind).with_context(|| {
        let ids: Vec<&str> = node_kinds().iter().map(|k| k.id).collect();
        format!(
            "Unknown node kind `{}` · kinds: {}",
            op.kind,
            ids.join(", ")
        )
    })?;
    edit_graph(
        scene,
        "add_node",
        &op.target,
        op.modifier.as_deref(),
        |scene, graph| {
            let (settings, values) = split_settings(&kind, &op.settings, &op.values);
            let kind = apply_settings(scene, &kind, &settings)?;
            let id = graph.add_named_node(kind, op.name.as_deref(), op.at)?;
            set_values(graph, id, &values)?;
            Ok(vec![node_name(graph, id)])
        },
    )
}

pub(super) fn remove_node(scene: &mut Scene, op: &RemoveNodeOp) -> Result<Outcome> {
    edit_graph(
        scene,
        "remove_node",
        &op.target,
        op.modifier.as_deref(),
        |_, graph| {
            let id = graph.find_node(&op.node)?;
            let name = node_name(graph, id);
            graph.remove_nodes(&[id]);
            Ok(vec![name])
        },
    )
}

/// The output and input `link_nodes` uses when they are not named.
fn pick_sockets(
    graph: &GeometryGraph,
    from: u32,
    output: Option<&str>,
    to: u32,
    input: Option<&str>,
) -> Result<(String, String)> {
    let (Some(a), Some(b)) = (graph.node(from), graph.node(to)) else {
        bail!("That node does not exist");
    };
    let outputs: Vec<SocketDef> = graph
        .outputs_of(a)
        .iter()
        .filter(|d| output.is_none_or(|o| o == d.name) && a.kind.output_visible(d.name))
        .copied()
        .collect();
    let inputs: Vec<&SocketDef> = b
        .kind
        .inputs()
        .iter()
        .filter(|d| {
            input.is_none_or(|i| i == d.name)
                && !b.kind.socketless(d.name)
                && (input.is_some() || b.kind.input_visible(d.name))
        })
        .collect();
    if let Some(name) = output
        && outputs.is_empty()
    {
        let names: Vec<&str> = graph.outputs_of(a).iter().map(|d| d.name).collect();
        bail!(
            "{} has no output `{name}` · outputs: {}",
            display_name(a),
            names.join(", ")
        );
    }
    if let Some(name) = input
        && inputs.is_empty()
    {
        let names: Vec<&str> = b
            .kind
            .inputs()
            .iter()
            .filter(|d| !b.kind.socketless(d.name))
            .map(|d| d.name)
            .collect();
        bail!(
            "{} has no input `{name}` · inputs: {}",
            display_name(b),
            names.join(", ")
        );
    }
    let free = |d: &SocketDef| b.kind.multi_input(d.name) || graph.link_into(to, d.name).is_none();
    for prefer_free in [true, false] {
        for out in &outputs {
            if let Some(inp) = inputs
                .iter()
                .find(|d| out.ty.connects_to(d.ty) && (!prefer_free || free(d)))
            {
                return Ok((out.name.to_owned(), inp.name.to_owned()));
            }
        }
    }
    bail!(
        "No output of {} fits an input of {}",
        display_name(a),
        display_name(b)
    )
}

pub(super) fn link_nodes(scene: &mut Scene, op: &LinkNodesOp) -> Result<Outcome> {
    edit_graph(
        scene,
        "link_nodes",
        &op.target,
        op.modifier.as_deref(),
        |_, graph| {
            let from = graph.find_node(&op.from)?;
            let to = graph.find_node(&op.to)?;
            let (output, input) =
                pick_sockets(graph, from, op.output.as_deref(), to, op.input.as_deref())?;
            graph.link(from, &output, to, &input)?;
            Ok(vec![format!(
                "{}:{output} -> {}:{input}",
                node_name(graph, from),
                node_name(graph, to)
            )])
        },
    )
}

pub(super) fn unlink_nodes(scene: &mut Scene, op: &UnlinkNodesOp) -> Result<Outcome> {
    edit_graph(
        scene,
        "unlink_nodes",
        &op.target,
        op.modifier.as_deref(),
        |_, graph| {
            let to = graph.find_node(&op.to)?;
            let from = op
                .from
                .as_deref()
                .map(|from| graph.find_node(from))
                .transpose()?;
            let before = graph.links.len();
            graph.links.retain(|l| {
                !(l.to == to && l.input == op.input && from.is_none_or(|f| f == l.from))
            });
            ensure!(
                graph.links.len() < before,
                "Nothing is linked into {}:{}",
                node_name(graph, to),
                op.input
            );
            Ok(vec![format!("{}:{}", node_name(graph, to), op.input)])
        },
    )
}

pub(super) fn set_node(scene: &mut Scene, op: &SetNodeOp) -> Result<Outcome> {
    edit_graph(
        scene,
        "set_node",
        &op.target,
        op.modifier.as_deref(),
        |scene, graph| {
            let id = graph.find_node(&op.node)?;
            let kind = graph
                .node(id)
                .map(|n| n.kind.clone())
                .unwrap_or(GeoNodeKind::Value);
            let (settings, values) = split_settings(&kind, &op.settings, &op.values);
            let mut changed: Vec<String> = settings.keys().cloned().collect();
            let kind = apply_settings(scene, &kind, &settings)?;
            if let Some(node) = graph.node_mut(id) {
                node.kind = kind;
            }
            changed.extend(set_values(graph, id, &values)?);
            if let Some(name) = &op.name {
                let name = name.trim();
                ensure!(
                    !name.is_empty() && !name.starts_with('#'),
                    "Node names must not be empty or start with #"
                );
                ensure!(
                    !graph.nodes.iter().any(|n| n.id != id && n.name == name),
                    "A node is already named `{name}`"
                );
                if let Some(node) = graph.node_mut(id) {
                    node.name = name.to_owned();
                }
                changed.push("name".into());
            }
            if let Some(at) = op.at {
                if let Some(node) = graph.node_mut(id) {
                    node.position = at;
                }
                changed.push("position".into());
            }
            ensure!(!changed.is_empty(), "Nothing to change");
            Ok(changed
                .into_iter()
                .map(|key| format!("{}.{key}", node_name(graph, id)))
                .collect())
        },
    )
}

pub(super) fn expose_input(scene: &mut Scene, op: &ExposeInputOp) -> Result<Outcome> {
    edit_graph(
        scene,
        "expose_input",
        &op.target,
        op.modifier.as_deref(),
        |_, graph| {
            let id = graph.find_node(&op.node)?;
            let index = graph.expose_input(id, &op.input, op.name.as_deref())?;
            Ok(vec![format!("inputs.{}", graph.inputs[index].name)])
        },
    )
}

pub(super) fn set_modifier_input(scene: &mut Scene, op: &SetModifierInputOp) -> Result<Outcome> {
    ensure!(!op.values.is_empty(), "Give at least one input value");
    edit_graph(
        scene,
        "set_modifier_input",
        &op.target,
        op.modifier.as_deref(),
        |_, graph| {
            let mut changed = Vec::new();
            for (key, value) in &op.values {
                let index = graph.find_input(key)?;
                graph.set_group_input(index, graph_value(key, value)?)?;
                changed.push(format!("inputs.{}", graph.inputs[index].name));
            }
            Ok(changed)
        },
    )
}
