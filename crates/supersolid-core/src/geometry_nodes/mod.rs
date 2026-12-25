//! Geometry nodes: procedural modeling with node graphs, Blender's
//! Geometry Nodes modifier.
//!
//! A [`GeometryNodesModifier`] holds a [`GeometryGraph`]. The Group Input
//! node supplies the mesh coming into the modifier and the graph's exposed
//! inputs ([`GraphInput`]s, shown as fields on the modifier row); whatever
//! reaches the Group Output node, realized into one mesh, is the result.
//! Geometry flows as [`GeometrySet`]s (a mesh, points and instances) and
//! every other socket carries a lazily evaluated [`Field`], so a Random
//! Value or Noise Texture evaluates per vertex, face, point or instance of
//! the geometry node that reads it.
//!
//! Graphs are plain data: saved in `.supersolid` files and edited by the node
//! dock, the op vocabulary (`add_node`, `link_nodes`, ...) and the CLI.
//! Evaluation is deterministic (seeds and IDs only) and bounded: point,
//! instance and realized mesh counts are checked before anything is
//! allocated.
pub mod distribute;
pub mod eval;
pub mod field;
pub mod geometry;
pub mod kinds;
mod presets;
pub mod primitives;
#[cfg(test)]
mod tests;

pub use eval::{NodeError, Socket, display_name, evaluate, evaluate_geometry};
pub use field::{Field, FieldContext, FieldInput};
pub use geometry::{
    GeometrySet, Instance, Instances, MAX_INSTANCES, MAX_POINTS, MAX_REALIZED_ELEMENTS, PointCloud,
    concat_meshes,
};
pub use kinds::GeoNodeKind;

use crate::Mesh;
use crate::modifiers::ModifierContext;
use crate::shader_graph::{
    Fallback, GraphInput, GraphKind, GraphNode, MAX_GRAPH_INPUTS, MAX_INPUT_NAME, MAX_LINKS,
    MAX_NODES, NodeGraph, SocketType, Value, input_slot,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

/// A geometry node graph.
pub type GeometryGraph = NodeGraph<GeoNodeKind>;
/// A geometry graph node.
pub type GeoNode = GraphNode<GeoNodeKind>;

/// Starter graphs the Add modifier menu and `add_geometry_nodes` offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum GeometryPreset {
    /// Group Input straight to Group Output.
    #[default]
    Passthrough,
    /// Small ico spheres scattered over the surface with random size and
    /// rotation; exposes Density, Seed and Size.
    ScatterOnSurface,
}

impl GeometryPreset {
    pub const ALL: [Self; 2] = [Self::Passthrough, Self::ScatterOnSurface];
    pub fn label(self) -> &'static str {
        match self {
            Self::Passthrough => "Empty",
            Self::ScatterOnSurface => "Scatter on surface",
        }
    }
    pub fn graph(self) -> GeometryGraph {
        match self {
            Self::Passthrough => presets::passthrough(),
            Self::ScatterOnSurface => presets::scatter_on_surface(),
        }
    }
}

/// Blender's Geometry Nodes modifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeometryNodesModifier {
    pub graph: GeometryGraph,
}

impl Default for GeometryNodesModifier {
    fn default() -> Self {
        Self {
            graph: presets::passthrough(),
        }
    }
}

impl GeometryNodesModifier {
    pub fn from_preset(preset: GeometryPreset) -> Self {
        Self {
            graph: preset.graph(),
        }
    }

    /// Reject malformed graphs (bad links, ids, names or exposed inputs).
    /// Problems that only show when evaluating, such as a missing Group
    /// Output or an Object Info node without an object, are reported by
    /// [`GeometryNodesModifier::apply`] instead so half-built graphs can be
    /// saved.
    pub fn validate(&self) -> Result<()> {
        if let Some(issue) = self.graph.structure_issues().into_iter().next() {
            match issue.node.and_then(|id| self.graph.node(id)) {
                Some(node) => bail!("Node '{}': {}", display_name(node), issue.message),
                None => bail!("{}", issue.message),
            }
        }
        for input in &self.graph.inputs {
            ensure!(
                matches!(
                    input.ty,
                    SocketType::Float
                        | SocketType::Integer
                        | SocketType::Vector
                        | SocketType::Boolean
                ),
                "Exposed input '{}' must be a float, integer, vector or boolean",
                input.name
            );
        }
        let mut names = std::collections::HashSet::new();
        for input in &self.graph.inputs {
            ensure!(
                names.insert(input.name.as_str()),
                "Two exposed inputs are named '{}'",
                input.name
            );
        }
        Ok(())
    }

    /// Objects Object Info nodes read.
    pub fn referenced_objects(&self) -> Vec<u64> {
        let mut objects: Vec<u64> = self
            .graph
            .nodes
            .iter()
            .filter_map(|n| match n.kind {
                GeoNodeKind::ObjectInfo { object, .. } => object,
                _ => None,
            })
            .collect();
        objects.sort_unstable();
        objects.dedup();
        objects
    }

    /// Clear Object Info references to a removed object.
    pub fn forget_object(&mut self, object: u64) {
        for node in &mut self.graph.nodes {
            if let GeoNodeKind::ObjectInfo { object: o, .. } = &mut node.kind
                && *o == Some(object)
            {
                *o = None;
            }
        }
    }

    /// Materials Set Material nodes assign.
    pub fn referenced_materials(&self) -> Vec<u64> {
        let mut materials: Vec<u64> = self
            .graph
            .nodes
            .iter()
            .filter_map(|n| match n.kind {
                GeoNodeKind::SetMaterial { material } => material,
                _ => None,
            })
            .collect();
        materials.sort_unstable();
        materials.dedup();
        materials
    }

    /// Point Set Material nodes at `to` instead of `from`.
    pub fn replace_material(&mut self, from: u64, to: u64) {
        for node in &mut self.graph.nodes {
            if let GeoNodeKind::SetMaterial { material } = &mut node.kind
                && *material == Some(from)
            {
                *material = Some(to);
            }
        }
    }

    pub fn apply(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mesh> {
        evaluate(&self.graph, mesh, context)
    }

    /// A copy without canvas layout, so moving or collapsing nodes does not
    /// count as a change that needs re-evaluation.
    pub fn without_layout(&self) -> Self {
        let mut copy = self.clone();
        for node in &mut copy.graph.nodes {
            node.position = [0.0, 0.0];
            node.collapsed = false;
            node.preview = false;
        }
        copy.graph.reroutes.clear();
        copy
    }
}

/// A value for a node input or exposed input: a number (floats, integers,
/// booleans as 0 or 1) or a vector.
pub fn value_for(ty: SocketType, value: Value) -> Result<Value> {
    Ok(match (ty, value) {
        (SocketType::Vector | SocketType::Color, Value::Vec3(v)) => Value::Vec3(v),
        (SocketType::Vector | SocketType::Color, Value::Float(v)) => Value::Vec3([v; 3]),
        (SocketType::Float, Value::Float(v)) => Value::Float(v),
        (SocketType::Integer, Value::Float(v)) => Value::Float(v.trunc()),
        (SocketType::Boolean, Value::Float(v)) => Value::Float(f32::from(v > 0.0)),
        (SocketType::Float | SocketType::Integer | SocketType::Boolean, Value::Vec3(_)) => {
            bail!("This input takes a number, not a vector")
        }
        (SocketType::Shader | SocketType::Geometry, _) => {
            bail!("Geometry inputs take links, not values")
        }
    })
}

/// Editing helpers shared by the op vocabulary and the node dock.
impl GeometryGraph {
    /// The node `reference` names: its name, or `#<id>`.
    pub fn find_node(&self, reference: &str) -> Result<u32> {
        let reference = reference.trim();
        if let Some(id) = reference
            .strip_prefix('#')
            .and_then(|s| s.parse::<u32>().ok())
        {
            ensure!(self.node(id).is_some(), "No node has id {id}");
            return Ok(id);
        }
        if let Some(node) = self.nodes.iter().find(|n| n.name == reference) {
            return Ok(node.id);
        }
        let by_label: Vec<&GeoNode> = self
            .nodes
            .iter()
            .filter(|n| n.name.is_empty() && n.kind.label().eq_ignore_ascii_case(reference))
            .collect();
        match by_label.as_slice() {
            [node] => Ok(node.id),
            [] => {
                let names: Vec<&str> = self.nodes.iter().map(display_name).collect();
                bail!(
                    "No node is named '{reference}' (nodes: {})",
                    names.join(", ")
                )
            }
            _ => bail!("Several nodes match '{reference}'; use a node name or #id"),
        }
    }

    /// The Group Input node, if any.
    pub fn group_input(&self) -> Option<u32> {
        self.nodes
            .iter()
            .find(|n| n.kind == GeoNodeKind::GroupInput)
            .map(|n| n.id)
    }

    /// The Group Output node, if any.
    pub fn group_output(&self) -> Option<u32> {
        self.nodes
            .iter()
            .find(|n| n.kind == GeoNodeKind::GroupOutput)
            .map(|n| n.id)
    }

    /// Add a node named `name` (or after its type, made unique) at
    /// `position` (or right of the rightmost node). Returns its id.
    pub fn add_named_node(
        &mut self,
        kind: GeoNodeKind,
        name: Option<&str>,
        position: Option<[f32; 2]>,
    ) -> Result<u32> {
        ensure!(
            self.nodes.len() < MAX_NODES,
            "Graphs hold at most {MAX_NODES} nodes"
        );
        ensure!(
            !(kind.singular() && self.nodes.iter().any(|n| n.kind == kind)),
            "The graph already has a {} node",
            kind.label()
        );
        let name = match name.map(str::trim) {
            Some(name) => {
                ensure!(
                    !name.is_empty()
                        && name.len() <= MAX_INPUT_NAME
                        && !name.chars().any(char::is_control)
                        && !name.starts_with('#'),
                    "Node names must be 1 to {MAX_INPUT_NAME} printable bytes and not start with #"
                );
                ensure!(
                    !self.nodes.iter().any(|n| n.name == name),
                    "A node is already named '{name}'"
                );
                name.to_owned()
            }
            None => self.unique_node_name(kind.label()),
        };
        let position = position.unwrap_or_else(|| {
            let right = self
                .nodes
                .iter()
                .map(|n| n.position[0])
                .fold(f32::NEG_INFINITY, f32::max);
            if right.is_finite() {
                [right + 220.0, 0.0]
            } else {
                [0.0, 0.0]
            }
        });
        let id = self.add_node(kind, position);
        if let Some(node) = self.node_mut(id) {
            node.name = name;
        }
        Ok(id)
    }

    /// Set the constant of an unlinked input.
    pub fn set_input(&mut self, node: u32, input: &str, value: Value) -> Result<()> {
        let target = self.node(node).context("That node does not exist")?;
        let def = target.input_def(input).with_context(|| {
            let names: Vec<&str> = target
                .kind
                .inputs()
                .iter()
                .filter(|d| matches!(d.fallback, Fallback::Value(_)))
                .map(|d| d.name)
                .collect();
            format!(
                "{} has no input '{input}' (inputs with values: {})",
                display_name(target),
                names.join(", ")
            )
        })?;
        ensure!(
            matches!(def.fallback, Fallback::Value(_)),
            "{} '{input}' reads {} implicitly and has no value; link a field to it instead",
            display_name(target),
            def.label
        );
        let value = value_for(def.ty, value)?;
        ensure!(value.is_finite(), "Values must be finite");
        if let Some(node) = self.node_mut(node) {
            node.values.insert(input.to_owned(), value);
        }
        Ok(())
    }

    /// Link `from`'s `output` into `to`'s `input`.
    pub fn link(&mut self, from: u32, output: &str, to: u32, input: &str) -> Result<()> {
        ensure!(
            self.links.len() < MAX_LINKS,
            "Graphs hold at most {MAX_LINKS} links"
        );
        self.connect(from, output, to, input)
    }

    /// Expose `input` of `node` as a modifier field named `name`, linked
    /// from the Group Input node (added if missing). Returns the exposed
    /// input's index.
    pub fn expose_input(&mut self, node: u32, input: &str, name: Option<&str>) -> Result<usize> {
        let target = self.node(node).context("That node does not exist")?;
        let def = *target
            .input_def(input)
            .with_context(|| format!("{} has no input '{input}'", display_name(target)))?;
        ensure!(
            matches!(def.fallback, Fallback::Value(_)) && !target.kind.socketless(input),
            "{} '{input}' cannot be exposed",
            display_name(target)
        );
        let ty = match def.ty {
            SocketType::Color => SocketType::Vector,
            ty => ty,
        };
        ensure!(
            matches!(
                ty,
                SocketType::Float | SocketType::Integer | SocketType::Vector | SocketType::Boolean
            ),
            "Only number, vector and boolean inputs can be exposed"
        );
        ensure!(
            self.inputs.len() < MAX_GRAPH_INPUTS,
            "Graphs expose at most {MAX_GRAPH_INPUTS} inputs"
        );
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(def.label.trim_end_matches(" °"))
            .to_owned();
        ensure!(
            name.len() <= MAX_INPUT_NAME && !name.chars().any(char::is_control),
            "Input names must be 1 to {MAX_INPUT_NAME} printable bytes"
        );
        ensure!(
            !self.inputs.iter().any(|i| i.name == name),
            "An exposed input is already named '{name}'"
        );
        let value = target.value(input).unwrap_or(Value::Float(0.0));
        let group_input = match self.group_input() {
            Some(id) => id,
            None => {
                let left = self
                    .nodes
                    .iter()
                    .map(|n| n.position[0])
                    .fold(f32::INFINITY, f32::min);
                let x = if left.is_finite() { left - 220.0 } else { 0.0 };
                self.add_named_node(GeoNodeKind::GroupInput, None, Some([x, 0.0]))?
            }
        };
        self.inputs.push(GraphInput {
            name,
            ty,
            value,
            min: def.min,
            max: def.max,
        });
        let index = self.inputs.len() - 1;
        let slot = crate::shader_graph::INPUT_SLOTS[index];
        if let Err(error) = self.link(group_input, slot, node, input) {
            self.inputs.pop();
            return Err(error);
        }
        Ok(index)
    }

    /// The exposed input `reference` names (its name or index).
    pub fn find_input(&self, reference: &str) -> Result<usize> {
        let reference = reference.trim();
        if let Some(index) = self.inputs.iter().position(|i| i.name == reference) {
            return Ok(index);
        }
        if let Ok(index) = reference.parse::<usize>()
            && index < self.inputs.len()
        {
            return Ok(index);
        }
        let names: Vec<&str> = self.inputs.iter().map(|i| i.name.as_str()).collect();
        bail!(
            "No exposed input is named '{reference}' (exposed: {})",
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            }
        )
    }

    /// Set an exposed input's value, clamped to its range.
    pub fn set_group_input(&mut self, index: usize, value: Value) -> Result<()> {
        let input = self
            .inputs
            .get(index)
            .context("That exposed input does not exist")?;
        let value = input.clamped(value_for(input.ty, value)?);
        self.inputs[index].value = value;
        Ok(())
    }

    /// Remove an exposed input and the links from its Group Input socket;
    /// later inputs move up one slot.
    pub fn remove_group_input(&mut self, index: usize) -> Result<()> {
        ensure!(
            index < self.inputs.len(),
            "That exposed input does not exist"
        );
        let group_inputs: Vec<u32> = self
            .nodes
            .iter()
            .filter(|n| n.kind == GeoNodeKind::GroupInput)
            .map(|n| n.id)
            .collect();
        self.inputs.remove(index);
        self.links.retain_mut(|link| {
            if !group_inputs.contains(&link.from) {
                return true;
            }
            match input_slot(&link.output) {
                Some(slot) if slot == index => false,
                Some(slot) if slot > index => {
                    link.output = crate::shader_graph::INPUT_SLOTS[slot - 1].to_owned();
                    true
                }
                _ => true,
            }
        });
        Ok(())
    }
}
