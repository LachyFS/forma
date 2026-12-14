//! Evaluating a geometry node graph.
//!
//! Evaluation pulls from the Group Output node: only nodes that reach it
//! run, each at most once. Geometry sockets carry [`GeometrySet`]s and the
//! others carry [`Field`]s, evaluated by the geometry nodes that consume
//! them. A failing node stops evaluation with a message that names it.
use super::field::{
    Domain, Field, FieldContext, FieldInput, euler_degrees, noise_texture, rotation_from_degrees,
};
use super::geometry::{GeometrySet, Instance, Instances, MAX_INSTANCES, MAX_REALIZED_ELEMENTS};
use super::kinds::{
    CompareType, DeleteDomain, DistributeMethod, GeoNodeKind, MergeMode, RandomType, TransformSpace,
};
use super::{GeoNode, GeometryGraph, distribute, primitives};
use crate::modifiers::{EvalMode, ModifierContext, SubdivisionModifier};
use crate::shader_graph::{Coord, Fallback, GraphKind, SocketDef, SocketType, Value};
use crate::{ExtrudeAlongNormalsOptions, Mesh};
use anyhow::{Result, anyhow, bail};
use glam::{Mat4, Quat, Vec3};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;

/// What flows along one socket.
#[derive(Clone, Debug)]
pub enum Socket {
    Geometry(GeometrySet),
    Field(Field),
}

/// A node that failed, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeError {
    pub node: u32,
    /// The node's name, or its type label when unnamed.
    pub name: String,
    pub message: String,
}

impl fmt::Display for NodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Node '{}': {}", self.name, self.message)
    }
}

impl std::error::Error for NodeError {}

fn fail(node: &GeoNode, message: impl fmt::Display) -> NodeError {
    NodeError {
        node: node.id,
        name: display_name(node).to_owned(),
        message: message.to_string(),
    }
}

/// The name a node is shown and addressed by.
pub fn display_name(node: &GeoNode) -> &str {
    if node.name.is_empty() {
        node.kind.label()
    } else {
        &node.name
    }
}

/// Evaluate `graph` with `input` as the Group Input geometry and return the
/// realized Group Output mesh.
pub fn evaluate(graph: &GeometryGraph, input: &Mesh, context: &ModifierContext) -> Result<Mesh> {
    let geometry = evaluate_geometry(graph, GeometrySet::from_mesh(input.clone()), context)?;
    geometry.into_output_mesh()
}

/// Evaluate `graph` and return the Group Output geometry unrealized.
pub fn evaluate_geometry(
    graph: &GeometryGraph,
    input: GeometrySet,
    context: &ModifierContext,
) -> Result<GeometrySet> {
    if let Some(issue) = graph.structure_issues().into_iter().next() {
        bail!("{}", issue.message);
    }
    let outputs: Vec<&GeoNode> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == GeoNodeKind::GroupOutput)
        .collect();
    let output = match outputs.as_slice() {
        [] => bail!("The graph has no Group output node"),
        [output] => *output,
        _ => bail!("The graph has more than one Group output node"),
    };
    let mut evaluator = Evaluator {
        graph,
        context,
        input,
        cache: HashMap::new(),
    };
    Ok(evaluator.geometry(output, "geometry")?)
}

struct Evaluator<'a, 'c> {
    graph: &'a GeometryGraph,
    context: &'a ModifierContext<'c>,
    input: GeometrySet,
    cache: HashMap<u32, Rc<Vec<Socket>>>,
}

impl Evaluator<'_, '_> {
    fn outputs(&mut self, id: u32) -> Result<Rc<Vec<Socket>>, NodeError> {
        if let Some(outputs) = self.cache.get(&id) {
            return Ok(outputs.clone());
        }
        let graph = self.graph;
        let node = graph.node(id).ok_or_else(|| NodeError {
            node: id,
            name: format!("#{id}"),
            message: "A link points at a missing node".into(),
        })?;
        let outputs = Rc::new(self.compute(node)?);
        self.cache.insert(id, outputs.clone());
        Ok(outputs)
    }

    /// What arrives at `input` of `node` through its links (several for a
    /// multi-input socket), oldest link first.
    fn linked(&mut self, node: &GeoNode, input: &str) -> Result<Vec<Socket>, NodeError> {
        let graph = self.graph;
        let mut sockets = Vec::new();
        for link in graph
            .links
            .iter()
            .filter(|l| l.to == node.id && l.input == input)
        {
            let from = graph
                .node(link.from)
                .ok_or_else(|| fail(node, "A link points at a missing node"))?;
            let index = graph
                .outputs_of(from)
                .iter()
                .position(|d| d.name == link.output)
                .ok_or_else(|| {
                    fail(
                        node,
                        format!("{} has no output '{}'", display_name(from), link.output),
                    )
                })?;
            let outputs = self.outputs(link.from)?;
            sockets.push(outputs[index].clone());
        }
        Ok(sockets)
    }

    fn def(node: &GeoNode, input: &str) -> Result<&'static SocketDef, NodeError> {
        node.input_def(input)
            .ok_or_else(|| fail(node, format!("Unknown input '{input}'")))
    }

    fn geometry(&mut self, node: &GeoNode, input: &str) -> Result<GeometrySet, NodeError> {
        Ok(self
            .geometries(node, input)?
            .into_iter()
            .last()
            .unwrap_or_default())
    }

    fn geometries(&mut self, node: &GeoNode, input: &str) -> Result<Vec<GeometrySet>, NodeError> {
        self.linked(node, input)?
            .into_iter()
            .map(|socket| match socket {
                Socket::Geometry(set) => Ok(set),
                Socket::Field(_) => Err(fail(node, format!("Input '{input}' needs geometry"))),
            })
            .collect()
    }

    /// The field at `input`: linked, the stored constant, or the implicit
    /// input (Position, Normal, ID) of an unlinked field socket.
    fn field(&mut self, node: &GeoNode, input: &str) -> Result<Field, NodeError> {
        let def = Self::def(node, input)?;
        let field = match self.linked(node, input)?.pop() {
            Some(Socket::Field(field)) => field,
            Some(Socket::Geometry(_)) => {
                return Err(fail(node, format!("{} cannot take geometry", def.label)));
            }
            None => match def.fallback {
                Fallback::Value(_) => {
                    let value = node.value(input).unwrap_or(Value::Float(0.0));
                    match value {
                        Value::Vec3(v) => Field::vector(Vec3::from_array(v)),
                        Value::Float(v) => Field::scalar(v),
                    }
                }
                Fallback::Coord(Coord::Normal) => Field::input(FieldInput::Normal),
                Fallback::Coord(Coord::Id) => Field::input(FieldInput::Id),
                Fallback::Coord(_) => Field::input(FieldInput::Position),
                _ => Field::scalar(0.0),
            },
        };
        Ok(match def.ty {
            SocketType::Vector | SocketType::Color => field.to_vector(),
            _ => field.to_scalar(),
        })
    }

    /// A single value at `input`, clamped to the socket's range. Fields
    /// that vary per element are refused.
    fn single(&mut self, node: &GeoNode, input: &str) -> Result<f32, NodeError> {
        let def = Self::def(node, input)?;
        let field = self.field(node, input)?;
        let value = field
            .constant_scalar()
            .ok_or_else(|| varying(node, def, &field))?;
        let value = if value.is_finite() { value } else { 0.0 };
        let value = value.clamp(def.min.min(def.max), def.max.max(def.min));
        Ok(match def.ty {
            SocketType::Integer => value.trunc(),
            SocketType::Boolean => f32::from(value > 0.0),
            _ => value,
        })
    }

    fn count(&mut self, node: &GeoNode, input: &str) -> Result<u32, NodeError> {
        Ok(self.single(node, input)?.max(0.0) as u32)
    }

    fn flag(&mut self, node: &GeoNode, input: &str) -> Result<bool, NodeError> {
        Ok(self.single(node, input)? > 0.0)
    }

    fn single_vector(&mut self, node: &GeoNode, input: &str) -> Result<Vec3, NodeError> {
        let def = Self::def(node, input)?;
        let field = self.field(node, input)?;
        let value = field
            .constant_vector()
            .ok_or_else(|| varying(node, def, &field))?;
        let (lo, hi) = (def.min.min(def.max), def.max.max(def.min));
        Ok(Vec3::from_array(value.to_array().map(|v| {
            if v.is_finite() { v.clamp(lo, hi) } else { 0.0 }
        })))
    }

    fn compute(&mut self, node: &GeoNode) -> Result<Vec<Socket>, NodeError> {
        let field = |f: Field| Socket::Field(f);
        let geometry = |g: GeometrySet| Socket::Geometry(g);
        let mesh = |result: Result<Mesh>| -> Result<Vec<Socket>, NodeError> {
            result
                .map(|m| vec![Socket::Geometry(GeometrySet::from_mesh(m))])
                .map_err(|e| fail(node, format!("{e:#}")))
        };
        let graph = self.graph;
        Ok(match &node.kind {
            GeoNodeKind::GroupInput => {
                let mut outputs = vec![geometry(self.input.clone())];
                outputs.extend(graph.inputs.iter().map(|input| {
                    field(match input.clamped(input.value) {
                        Value::Vec3(v) => Field::vector(Vec3::from_array(v)),
                        Value::Float(v) => Field::scalar(v),
                    })
                }));
                outputs
            }
            GeoNodeKind::GroupOutput => Vec::new(),
            GeoNodeKind::Value => vec![field(Field::scalar(self.single(node, "value")?))],
            GeoNodeKind::Integer => vec![field(Field::scalar(self.single(node, "integer")?))],
            GeoNodeKind::Boolean => vec![field(Field::scalar(self.single(node, "boolean")?))],
            GeoNodeKind::Vector => {
                vec![field(Field::vector(self.single_vector(node, "vector")?))]
            }
            GeoNodeKind::Math { operation, clamp } => {
                let (a, b, c) = (
                    self.field(node, "a")?,
                    self.field(node, "b")?,
                    self.field(node, "c")?,
                );
                vec![field(Field::math(*operation, *clamp, a, b, c))]
            }
            GeoNodeKind::VectorMath { operation } => {
                let (a, b, s) = (
                    self.field(node, "a")?,
                    self.field(node, "b")?,
                    self.field(node, "scale")?,
                );
                vec![
                    field(Field::vector_math(
                        *operation,
                        false,
                        a.clone(),
                        b.clone(),
                        s.clone(),
                    )),
                    field(Field::vector_math(*operation, true, a, b, s)),
                ]
            }
            GeoNodeKind::Compare {
                operation,
                data_type,
            } => {
                let (a, b) = if *data_type == CompareType::Vector {
                    (self.field(node, "a_vector")?, self.field(node, "b_vector")?)
                } else {
                    (self.field(node, "a")?, self.field(node, "b")?)
                };
                let epsilon = self.field(node, "epsilon")?;
                vec![field(Field::compare(*operation, *data_type, a, b, epsilon))]
            }
            GeoNodeKind::RandomValue { .. } => {
                let probability = self.field(node, "probability")?;
                let id = self.field(node, "id")?;
                let seed = self.field(node, "seed")?;
                let mut outputs = Vec::new();
                for (ty, min, max) in [
                    (RandomType::Float, "min", "max"),
                    (RandomType::Vector, "min_vector", "max_vector"),
                    (RandomType::Integer, "min_integer", "max_integer"),
                    (RandomType::Boolean, "min", "max"),
                ] {
                    let (min, max) = (self.field(node, min)?, self.field(node, max)?);
                    outputs.push(field(Field::random(
                        ty,
                        min,
                        max,
                        probability.clone(),
                        id.clone(),
                        seed.clone(),
                    )));
                }
                outputs
            }
            GeoNodeKind::NoiseTexture => {
                let texture = noise_texture(
                    self.single(node, "scale")?,
                    self.single(node, "detail")?,
                    self.single(node, "roughness")?,
                    self.single(node, "lacunarity")?,
                );
                let vector = self.field(node, "vector")?;
                vec![
                    field(Field::noise(texture.clone(), vector.clone(), false)),
                    field(Field::noise(texture, vector, true)),
                ]
            }
            GeoNodeKind::CombineXyz => {
                let (x, y, z) = (
                    self.field(node, "x")?,
                    self.field(node, "y")?,
                    self.field(node, "z")?,
                );
                vec![field(Field::combine(x, y, z))]
            }
            GeoNodeKind::SeparateXyz => {
                let v = self.field(node, "vector")?;
                (0..3)
                    .map(|axis| field(v.clone().component(axis)))
                    .collect()
            }
            GeoNodeKind::MapRange { mode, clamp } => {
                let mut args = Vec::with_capacity(6);
                for name in ["value", "from_min", "from_max", "to_min", "to_max", "steps"] {
                    args.push(self.field(node, name)?);
                }
                let args: [Field; 6] = args
                    .try_into()
                    .map_err(|_| fail(node, "Map range needs six inputs"))?;
                vec![field(Field::map_range(*mode, *clamp, args))]
            }
            GeoNodeKind::Position => vec![field(Field::input(FieldInput::Position))],
            GeoNodeKind::Normal => vec![field(Field::input(FieldInput::Normal))],
            GeoNodeKind::Index => vec![field(Field::input(FieldInput::Index))],
            GeoNodeKind::Id => vec![field(Field::input(FieldInput::Id))],
            GeoNodeKind::MeshCube => {
                let size = self.single_vector(node, "size")?;
                let counts = [
                    self.count(node, "vertices_x")?,
                    self.count(node, "vertices_y")?,
                    self.count(node, "vertices_z")?,
                ];
                mesh(primitives::cube(size, counts))?
            }
            GeoNodeKind::UvSphere => {
                let segments = self.count(node, "segments")?;
                let rings = self.count(node, "rings")?;
                let radius = self.single(node, "radius")?;
                mesh(primitives::uv_sphere(segments, rings, radius))?
            }
            GeoNodeKind::IcoSphere => {
                let radius = self.single(node, "radius")?;
                let subdivisions = self.count(node, "subdivisions")?;
                mesh(primitives::ico_sphere(radius, subdivisions))?
            }
            GeoNodeKind::Cylinder { fill } => {
                let vertices = self.count(node, "vertices")?;
                let rows = self.count(node, "side_segments")?;
                let fills = self.count(node, "fill_segments")?;
                let radius = self.single(node, "radius")?;
                let depth = self.single(node, "depth")?;
                mesh(primitives::cone(
                    vertices, rows, fills, radius, radius, depth, *fill,
                ))?
            }
            GeoNodeKind::Cone { fill } => {
                let vertices = self.count(node, "vertices")?;
                let rows = self.count(node, "side_segments")?;
                let fills = self.count(node, "fill_segments")?;
                let top = self.single(node, "radius_top")?;
                let bottom = self.single(node, "radius_bottom")?;
                let depth = self.single(node, "depth")?;
                mesh(primitives::cone(
                    vertices, rows, fills, top, bottom, depth, *fill,
                ))?
            }
            GeoNodeKind::Grid => {
                let size_x = self.single(node, "size_x")?;
                let size_y = self.single(node, "size_y")?;
                let count_x = self.count(node, "vertices_x")?;
                let count_y = self.count(node, "vertices_y")?;
                mesh(primitives::grid(size_x, size_y, count_x, count_y))?
            }
            GeoNodeKind::MeshLine { mode } => {
                let count = self.count(node, "count")?;
                let start = self.single_vector(node, "start")?;
                let offset = self.single_vector(node, "offset")?;
                let end = self.single_vector(node, "end")?;
                mesh(primitives::line(count, start, offset, end, *mode))?
            }
            GeoNodeKind::TransformGeometry => {
                let mut set = self.geometry(node, "geometry")?;
                let translation = self.single_vector(node, "translation")?;
                let rotation = self.single_vector(node, "rotation")?;
                let scale = self.single_vector(node, "scale")?;
                set.transform(Mat4::from_scale_rotation_translation(
                    scale,
                    rotation_from_degrees(rotation),
                    translation,
                ));
                vec![geometry(set)]
            }
            GeoNodeKind::JoinGeometry => {
                let sets = self.geometries(node, "geometry")?;
                vec![geometry(
                    GeometrySet::join(&sets).map_err(|e| fail(node, format!("{e:#}")))?,
                )]
            }
            GeoNodeKind::SetPosition => vec![geometry(self.set_position(node)?)],
            GeoNodeKind::DeleteGeometry { domain } => {
                vec![geometry(self.delete(node, *domain)?)]
            }
            GeoNodeKind::SetMaterial { material } => {
                vec![geometry(self.set_material(node, *material)?)]
            }
            GeoNodeKind::MergeByDistance { mode } => vec![geometry(self.merge(node, *mode)?)],
            GeoNodeKind::SubdivisionSurface => {
                let set = self.geometry(node, "mesh")?;
                let level = self.count(node, "level")?;
                let modifier = SubdivisionModifier {
                    levels: level,
                    render_levels: level,
                    ..SubdivisionModifier::default()
                };
                let result = set.map_meshes(&mut |mesh| {
                    if mesh.faces.is_empty() || level == 0 {
                        return Ok(mesh.clone());
                    }
                    mesh.validate()
                        .map_err(|e| anyhow!("The input mesh is not valid: {e:#}"))?;
                    modifier.apply(mesh, EvalMode::Viewport)
                });
                vec![geometry(result.map_err(|e| fail(node, format!("{e:#}")))?)]
            }
            GeoNodeKind::ExtrudeMesh => vec![geometry(self.extrude(node)?)],
            GeoNodeKind::DistributePointsOnFaces { method } => {
                let points = self.distribute(node, *method)?;
                vec![
                    geometry(points),
                    field(Field::input(FieldInput::Normal)),
                    field(Field::input(FieldInput::Rotation)),
                ]
            }
            GeoNodeKind::InstanceOnPoints => vec![geometry(self.instance_on_points(node)?)],
            GeoNodeKind::RealizeInstances => {
                let set = self.geometry(node, "geometry")?;
                vec![geometry(
                    set.realize(MAX_REALIZED_ELEMENTS)
                        .map_err(|e| fail(node, format!("{e:#}")))?,
                )]
            }
            GeoNodeKind::ObjectInfo { object, space } => self.object_info(node, *object, *space)?,
        })
    }

    fn set_position(&mut self, node: &GeoNode) -> Result<GeometrySet, NodeError> {
        let mut set = self.geometry(node, "geometry")?;
        let selection = self.field(node, "selection")?;
        let position_linked = !self.linked(node, "position")?.is_empty();
        let position = self.field(node, "position")?;
        let offset = self.field(node, "offset")?;
        if !position_linked && offset.constant_vector() == Some(Vec3::ZERO) {
            return Ok(set);
        }
        let moved = |context: &FieldContext, old: &[Vec3]| -> Vec<Vec3> {
            let select = context.booleans(&selection);
            let target = context.vectors(&position);
            let shift = context.vectors(&offset);
            old.iter()
                .enumerate()
                .map(|(i, &p)| if select[i] { target[i] + shift[i] } else { p })
                .collect()
        };
        if let Some(mesh) = set.mesh() {
            let positions = moved(
                &FieldContext::new(Domain::MeshVertices(mesh)),
                &mesh.positions,
            );
            let mut mesh = mesh.clone();
            mesh.positions = positions;
            set.set_mesh(mesh);
        }
        if let Some(points) = set.points() {
            let positions = moved(
                &FieldContext::new(Domain::Points(points)),
                &points.positions,
            );
            let mut points = points.clone();
            points.positions = positions;
            set.set_points(points);
        }
        if let Some(instances) = set.instances() {
            let old: Vec<Vec3> = instances
                .instances
                .iter()
                .map(|i| i.transform.w_axis.truncate())
                .collect();
            let positions = moved(&FieldContext::new(Domain::Instances(instances)), &old);
            let mut instances = instances.clone();
            for (instance, p) in instances.instances.iter_mut().zip(positions) {
                instance.transform.w_axis = p.extend(1.0);
            }
            set.set_instances(instances);
        }
        Ok(set)
    }

    fn delete(&mut self, node: &GeoNode, domain: DeleteDomain) -> Result<GeometrySet, NodeError> {
        let mut set = self.geometry(node, "geometry")?;
        let selection = self.field(node, "selection")?;
        if selection.constant_scalar().is_some_and(|v| v <= 0.0) {
            return Ok(set);
        }
        match domain {
            DeleteDomain::Point => {
                if let Some(mesh) = set.mesh() {
                    let doomed = FieldContext::new(Domain::MeshVertices(mesh)).booleans(&selection);
                    let keep_faces: Vec<bool> = mesh
                        .faces
                        .iter()
                        .map(|f| f.iter().all(|&v| !doomed[v as usize]))
                        .collect();
                    let keep_vertices: Vec<bool> = doomed.iter().map(|d| !d).collect();
                    set.set_mesh(retain(mesh, &keep_faces, Some(&keep_vertices)));
                }
                if let Some(points) = set.points() {
                    let doomed = FieldContext::new(Domain::Points(points)).booleans(&selection);
                    let keep: Vec<bool> = doomed.iter().map(|d| !d).collect();
                    set.set_points(points.retain(&keep));
                }
            }
            DeleteDomain::Face => {
                if let Some(mesh) = set.mesh() {
                    let doomed = FieldContext::new(Domain::MeshFaces(mesh)).booleans(&selection);
                    let keep: Vec<bool> = doomed.iter().map(|d| !d).collect();
                    set.set_mesh(retain(mesh, &keep, None));
                }
            }
            DeleteDomain::Instance => {
                if let Some(instances) = set.instances() {
                    let doomed =
                        FieldContext::new(Domain::Instances(instances)).booleans(&selection);
                    let mut kept = instances.clone();
                    let mut index = 0;
                    kept.instances.retain(|_| {
                        index += 1;
                        !doomed[index - 1]
                    });
                    set.set_instances(kept);
                }
            }
        }
        Ok(set)
    }

    /// Move the selected faces of the mesh to the slot holding `material`.
    /// Points and instances have no faces and pass through.
    fn set_material(
        &mut self,
        node: &GeoNode,
        material: Option<u64>,
    ) -> Result<GeometrySet, NodeError> {
        let mut set = self.geometry(node, "geometry")?;
        let selection = self.field(node, "selection")?;
        let material = material.ok_or_else(|| fail(node, "Choose a material"))?;
        let slot = self
            .context
            .material_slot(material)
            .map_err(|e| fail(node, format!("{e:#}")))?;
        let Some(mesh) = set.mesh() else {
            return Ok(set);
        };
        if mesh.faces.is_empty() || selection.constant_scalar().is_some_and(|v| v <= 0.0) {
            return Ok(set);
        }
        let select = FieldContext::new(Domain::MeshFaces(mesh)).booleans(&selection);
        let faces = select
            .iter()
            .enumerate()
            .filter_map(|(face, &chosen)| chosen.then_some(face));
        let mut mesh = mesh.clone();
        mesh.assign_material(faces, slot)
            .map_err(|e| fail(node, format!("{e:#}")))?;
        set.set_mesh(mesh);
        Ok(set)
    }

    fn merge(&mut self, node: &GeoNode, mode: MergeMode) -> Result<GeometrySet, NodeError> {
        let mut set = self.geometry(node, "geometry")?;
        let selection = self.field(node, "selection")?;
        let distance = self.single(node, "distance")?;
        let err = |e: anyhow::Error| fail(node, format!("{e:#}"));
        if let Some(mesh) = set.mesh() {
            let select = FieldContext::new(Domain::MeshVertices(mesh)).booleans(&selection);
            let chosen: Option<BTreeSet<u32>> = (!select.iter().all(|s| *s)).then(|| {
                (0..mesh.positions.len() as u32)
                    .filter(|&v| select[v as usize])
                    .collect()
            });
            let mut merged = mesh.clone();
            if mesh.faces.is_empty() {
                let target = crate::weld::merge_targets(&mesh.positions, chosen.as_ref(), distance);
                let keep: Vec<bool> = target
                    .iter()
                    .enumerate()
                    .map(|(v, &t)| t as usize == v)
                    .collect();
                merged.compact_vertices(&keep);
            } else {
                mesh.validate()
                    .map_err(|e| fail(node, format!("The input mesh is not valid: {e:#}")))?;
                match mode {
                    MergeMode::All => {
                        merged
                            .merge_by_distance(chosen.as_ref(), distance)
                            .map_err(err)?;
                    }
                    MergeMode::Connected => {
                        let target = connected_targets(mesh, &select, distance);
                        if target.iter().enumerate().any(|(v, &t)| t as usize != v) {
                            merged.weld_vertices(&target).map_err(err)?;
                        }
                    }
                }
            }
            set.set_mesh(merged);
        }
        if let Some(points) = set.points()
            && mode == MergeMode::All
        {
            let select = FieldContext::new(Domain::Points(points)).booleans(&selection);
            let chosen: BTreeSet<u32> = (0..points.len() as u32)
                .filter(|&v| select[v as usize])
                .collect();
            let target = crate::weld::merge_targets(&points.positions, Some(&chosen), distance);
            let keep: Vec<bool> = target
                .iter()
                .enumerate()
                .map(|(v, &t)| t as usize == v)
                .collect();
            set.set_points(points.retain(&keep));
        }
        Ok(set)
    }

    fn extrude(&mut self, node: &GeoNode) -> Result<GeometrySet, NodeError> {
        let mut set = self.geometry(node, "mesh")?;
        let selection = self.field(node, "selection")?;
        if !self.linked(node, "offset")?.is_empty() {
            return Err(fail(
                node,
                "A custom Offset is not supported yet; leave it unlinked to extrude along \
                 face normals and set the distance with Offset scale",
            ));
        }
        let distance = self.single(node, "offset_scale")?;
        let individual = self.flag(node, "individual")?;
        let Some(mesh) = set.mesh() else {
            return Ok(set);
        };
        if mesh.faces.is_empty() || distance.abs() <= 1.0e-6 {
            return Ok(set);
        }
        let select = FieldContext::new(Domain::MeshFaces(mesh)).booleans(&selection);
        let faces: BTreeSet<usize> = (0..mesh.faces.len()).filter(|&f| select[f]).collect();
        if faces.is_empty() {
            return Ok(set);
        }
        let mut extruded = mesh.clone();
        let result = if individual {
            extruded.extrude_individual_faces(&faces, distance)
        } else {
            extruded.extrude_region_along_normals(
                &faces,
                distance,
                &ExtrudeAlongNormalsOptions::default(),
            )
        };
        result.map_err(|e| fail(node, format!("{e:#}")))?;
        set.set_mesh(extruded);
        Ok(set)
    }

    fn distribute(
        &mut self,
        node: &GeoNode,
        method: DistributeMethod,
    ) -> Result<GeometrySet, NodeError> {
        let set = self.geometry(node, "mesh")?;
        let selection = self.field(node, "selection")?;
        let seed = self.single(node, "seed")? as i64 as u32;
        let Some(mesh) = set.mesh() else {
            return Ok(GeometrySet::default());
        };
        let context = FieldContext::new(Domain::MeshFaces(mesh));
        let select = context.booleans(&selection);
        let cloud = match method {
            DistributeMethod::Random => {
                let density = self.field(node, "density")?;
                distribute::random(mesh, &select, &context.scalars(&density), seed)
            }
            DistributeMethod::Poisson => {
                let distance_min = self.single(node, "distance_min")?;
                let density_max = self.single(node, "density_max")?;
                let factor = self.field(node, "density_factor")?;
                distribute::poisson(
                    mesh,
                    &select,
                    distance_min,
                    density_max,
                    &context.scalars(&factor),
                    seed,
                )
            }
        };
        Ok(GeometrySet::from_points(
            cloud.map_err(|e| fail(node, format!("{e:#}")))?,
        ))
    }

    fn instance_on_points(&mut self, node: &GeoNode) -> Result<GeometrySet, NodeError> {
        let points = self.geometry(node, "points")?;
        let instance = self.geometry(node, "instance")?;
        let selection = self.field(node, "selection")?;
        let rotation = self.field(node, "rotation")?;
        let scale = self.field(node, "scale")?;
        let align = self.flag(node, "align_to_normal")?;
        if instance.is_empty() {
            return Ok(GeometrySet::default());
        }
        let normal = Field::input(FieldInput::Normal);
        let id = Field::input(FieldInput::Id);
        let mut placed = Vec::new();
        let mut place = |context: FieldContext, positions: &[Vec3]| -> Result<(), NodeError> {
            let select = context.booleans(&selection);
            let selected = select.iter().filter(|s| **s).count();
            if placed.len() + selected > MAX_INSTANCES {
                return Err(fail(
                    node,
                    format!(
                        "This would make {} instances, over the limit of {MAX_INSTANCES}; \
                         lower the point count",
                        placed.len() + selected
                    ),
                ));
            }
            let rotations = context.vectors(&rotation);
            let scales = context.vectors(&scale);
            let ids = context.scalars(&id);
            let normals = if align {
                context.vectors(&normal)
            } else {
                Vec::new()
            };
            for i in (0..positions.len()).filter(|&i| select[i]) {
                let mut turn = rotation_from_degrees(rotations[i]);
                if align {
                    let n = normals[i].normalize_or_zero();
                    if n != Vec3::ZERO {
                        turn = Quat::from_rotation_arc(Vec3::Y, n) * turn;
                    }
                }
                placed.push(Instance {
                    transform: Mat4::from_scale_rotation_translation(scales[i], turn, positions[i]),
                    reference: 0,
                    id: ids[i] as i64 as u32,
                });
            }
            Ok(())
        };
        if let Some(mesh) = points.mesh() {
            place(
                FieldContext::new(Domain::MeshVertices(mesh)),
                &mesh.positions,
            )?;
        }
        if let Some(cloud) = points.points() {
            place(FieldContext::new(Domain::Points(cloud)), &cloud.positions)?;
        }
        Ok(GeometrySet::from_instances(Instances {
            instances: placed,
            references: vec![instance],
        }))
    }

    fn object_info(
        &mut self,
        node: &GeoNode,
        object: Option<u64>,
        space: TransformSpace,
    ) -> Result<Vec<Socket>, NodeError> {
        let object = object.ok_or_else(|| fail(node, "Choose an object to read"))?;
        let transform = self
            .context
            .relative_transform(object)
            .map_err(|e| fail(node, format!("{e:#}")))?;
        let mesh = self
            .context
            .evaluated_mesh(object)
            .map_err(|e| fail(node, format!("{e:#}")))?;
        let mut set = GeometrySet::from_mesh(mesh.clone());
        if space == TransformSpace::Relative {
            set.transform(transform);
        }
        let (scale, rotation, location) = transform.to_scale_rotation_translation();
        Ok(vec![
            Socket::Field(Field::vector(location)),
            Socket::Field(Field::vector(euler_degrees(rotation))),
            Socket::Field(Field::vector(scale)),
            Socket::Geometry(set),
        ])
    }
}

fn varying(node: &GeoNode, def: &SocketDef, field: &Field) -> NodeError {
    let source = field
        .first_input()
        .map_or("a per-element value".to_owned(), |i| {
            format!("{} per element", i.label())
        });
    fail(
        node,
        format!(
            "{} must be a single value, but it is linked to a field that varies ({source})",
            def.label.trim_end_matches(" °")
        ),
    )
}

/// Keep faces with `keep_faces[f]`. Vertices go when `keep_vertices` says so
/// or when only removed faces used them (loose vertices stay).
fn retain(mesh: &Mesh, keep_faces: &[bool], keep_vertices: Option<&[bool]>) -> Mesh {
    let mut out = mesh.clone();
    let mut used_before = vec![false; mesh.positions.len()];
    for face in &mesh.faces {
        for &v in face {
            used_before[v as usize] = true;
        }
    }
    if keep_faces.iter().any(|k| !k) {
        let mut index = 0;
        out.faces.retain(|_| {
            index += 1;
            keep_faces[index - 1]
        });
        if out.groups.len() == keep_faces.len() {
            let mut index = 0;
            out.groups.retain(|_| {
                index += 1;
                keep_faces[index - 1]
            });
        }
        out.retain_face_attributes(keep_faces);
    }
    let mut used_after = vec![false; mesh.positions.len()];
    for face in &out.faces {
        for &v in face {
            used_after[v as usize] = true;
        }
    }
    let keep: Vec<bool> = (0..mesh.positions.len())
        .map(|v| {
            let wanted = keep_vertices.is_none_or(|k| k[v]);
            wanted && (used_after[v] || !used_before[v])
        })
        .collect();
    out.compact_vertices(&keep);
    out
}

/// Merge targets along edges shorter than `distance` whose ends are both
/// selected: each vertex maps to the lowest vertex of its cluster.
fn connected_targets(mesh: &Mesh, select: &[bool], distance: f32) -> Vec<u32> {
    let count = mesh.positions.len();
    let mut parent: Vec<u32> = (0..count as u32).collect();
    fn root(parent: &mut [u32], mut v: u32) -> u32 {
        while parent[v as usize] != v {
            parent[v as usize] = parent[parent[v as usize] as usize];
            v = parent[v as usize];
        }
        v
    }
    let limit = distance * distance;
    for [a, b] in mesh.edges() {
        if select[a as usize]
            && select[b as usize]
            && mesh.positions[a as usize].distance_squared(mesh.positions[b as usize]) <= limit
        {
            let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
            if ra != rb {
                // Keep the lower index as the root so it is the target.
                parent[ra.max(rb) as usize] = ra.min(rb);
            }
        }
    }
    (0..count as u32).map(|v| root(&mut parent, v)).collect()
}

/// Whether evaluating a graph reads the given object (for tests and
/// dependency tracking).
pub fn reads_object(graph: &GeometryGraph, object: u64) -> bool {
    graph
        .nodes
        .iter()
        .any(|n| matches!(n.kind, GeoNodeKind::ObjectInfo { object: Some(o), .. } if o == object))
}
