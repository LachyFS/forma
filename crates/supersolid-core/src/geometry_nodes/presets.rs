//! Starter graphs.
use super::GeometryGraph;
use super::kinds::{DistributeMethod, GeoNodeKind, RandomType};
use crate::shader_graph::Value;

/// Group Input straight into Group Output: the modifier changes nothing
/// until nodes go between them.
pub fn passthrough() -> GeometryGraph {
    let mut graph = GeometryGraph::default();
    let input = graph.add_node(GeoNodeKind::GroupInput, [0.0, 0.0]);
    let output = graph.add_node(GeoNodeKind::GroupOutput, [320.0, 0.0]);
    name_after_kinds(&mut graph);
    // Both nodes exist and the sockets match, so linking cannot fail.
    let _ = graph.connect(input, "geometry", output, "geometry");
    graph
}

/// Small ico spheres scattered over the incoming surface with random
/// rotation and size, joined with the surface itself.
pub fn scatter_on_surface() -> GeometryGraph {
    build_scatter().unwrap_or_else(|_| passthrough())
}

fn build_scatter() -> anyhow::Result<GeometryGraph> {
    let mut g = GeometryGraph::default();
    let input = g.add_named_node(GeoNodeKind::GroupInput, None, Some([-860.0, 0.0]))?;
    let distribute = g.add_named_node(
        GeoNodeKind::DistributePointsOnFaces {
            method: DistributeMethod::Random,
        },
        Some("Distribute"),
        Some([-620.0, -40.0]),
    )?;
    let pebble = g.add_named_node(
        GeoNodeKind::IcoSphere,
        Some("Pebble"),
        Some([-620.0, -170.0]),
    )?;
    let rotation = g.add_named_node(
        GeoNodeKind::RandomValue {
            data_type: RandomType::Vector,
        },
        Some("Random rotation"),
        Some([-620.0, 200.0]),
    )?;
    let scale = g.add_named_node(
        GeoNodeKind::RandomValue {
            data_type: RandomType::Float,
        },
        Some("Random scale"),
        Some([-360.0, 250.0]),
    )?;
    let instance = g.add_named_node(
        GeoNodeKind::InstanceOnPoints,
        Some("Instance"),
        Some([-100.0, 0.0]),
    )?;
    let join = g.add_named_node(
        GeoNodeKind::JoinGeometry,
        Some("Join"),
        Some([180.0, 200.0]),
    )?;
    let output = g.add_named_node(GeoNodeKind::GroupOutput, None, Some([400.0, 200.0]))?;

    g.set_input(pebble, "subdivisions", Value::Float(2.0))?;
    g.set_input(rotation, "max_vector", Value::Vec3([360.0; 3]))?;
    g.set_input(scale, "min", Value::Float(0.5))?;
    g.set_input(scale, "max", Value::Float(1.5))?;
    g.set_input(scale, "seed", Value::Float(1.0))?;

    g.link(input, "geometry", distribute, "mesh")?;
    g.link(distribute, "points", instance, "points")?;
    g.link(pebble, "mesh", instance, "instance")?;
    g.link(rotation, "vector", instance, "rotation")?;
    g.link(scale, "value", instance, "scale")?;
    g.link(input, "geometry", join, "geometry")?;
    g.link(instance, "instances", join, "geometry")?;
    g.link(join, "geometry", output, "geometry")?;

    g.set_input(pebble, "radius", Value::Float(0.06))?;
    g.expose_input(distribute, "density", Some("Density"))?;
    g.expose_input(distribute, "seed", Some("Seed"))?;
    g.expose_input(pebble, "radius", Some("Size"))?;
    Ok(g)
}

fn name_after_kinds(graph: &mut GeometryGraph) {
    use crate::shader_graph::GraphKind;
    for index in 0..graph.nodes.len() {
        let name = graph.unique_node_name(graph.nodes[index].kind.label());
        graph.nodes[index].name = name;
    }
}
