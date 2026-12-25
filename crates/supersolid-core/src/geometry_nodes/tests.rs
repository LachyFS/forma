use super::kinds::{
    CompareOp, CompareType, DeleteDomain, DistributeMethod, FillType, LineMode, MergeMode,
    RandomType,
};
use super::*;
use crate::modifiers::{ModifierKind, modifiers_fingerprint};
use crate::shader_graph::{MapRangeMode, MathOp};
use crate::{Modifier, ObjectResolver};
use glam::{Mat4, Vec3};

fn context() -> ModifierContext<'static> {
    ModifierContext::default()
}

fn cube_mesh() -> Mesh {
    Mesh::primitive(crate::Primitive::Cube)
}

/// Signed volume; positive when faces wind outward.
fn volume(mesh: &Mesh) -> f32 {
    mesh.triangles()
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|v| mesh.positions[v as usize]);
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

fn counts(mesh: &Mesh) -> (usize, usize) {
    (mesh.positions.len(), mesh.faces.len())
}

/// A graph whose output is `kind` with `values`, for primitive tests.
fn single_node_graph(kind: GeoNodeKind, values: &[(&str, Value)]) -> GeometryGraph {
    let mut graph = GeometryGraph::default();
    let node = graph.add_named_node(kind, Some("Node"), None).unwrap();
    for (input, value) in values {
        graph.set_input(node, input, *value).unwrap();
    }
    let output = graph
        .add_named_node(GeoNodeKind::GroupOutput, None, None)
        .unwrap();
    let socket = graph
        .outputs_of(graph.node(node).unwrap())
        .iter()
        .find(|d| d.ty == crate::shader_graph::SocketType::Geometry)
        .unwrap()
        .name;
    graph.link(node, socket, output, "geometry").unwrap();
    graph
}

#[test]
fn primitive_counts_match_blender() {
    let uv = primitives::uv_sphere(32, 16, 1.0).unwrap();
    assert_eq!(counts(&uv), (482, 512));
    assert_eq!(counts(&primitives::uv_sphere(3, 2, 1.0).unwrap()), (5, 6));
    for (level, expected) in [
        (1, (12, 20)),
        (2, (42, 80)),
        (3, (162, 320)),
        (4, (642, 1280)),
    ] {
        assert_eq!(
            counts(&primitives::ico_sphere(1.0, level).unwrap()),
            expected
        );
    }
    let cylinder = |fill, rows, fills| primitives::cone(32, rows, fills, 1.0, 1.0, 2.0, fill);
    assert_eq!(counts(&cylinder(FillType::NGon, 1, 1).unwrap()), (64, 34));
    assert_eq!(
        counts(&cylinder(FillType::TriangleFan, 1, 1).unwrap()),
        (66, 96)
    );
    assert_eq!(counts(&cylinder(FillType::None, 1, 1).unwrap()), (64, 32));
    assert_eq!(counts(&cylinder(FillType::NGon, 3, 2).unwrap()), (192, 162));
    let cone = primitives::cone(32, 1, 1, 0.0, 1.0, 2.0, FillType::NGon).unwrap();
    assert_eq!(counts(&cone), (33, 33));
    assert_eq!(counts(&primitives::grid(1.0, 1.0, 3, 3).unwrap()), (9, 4));
    assert_eq!(counts(&primitives::grid(1.0, 1.0, 1, 5).unwrap()), (5, 0));
    assert_eq!(
        counts(&primitives::cube(Vec3::ONE, [2, 2, 2]).unwrap()),
        (8, 6)
    );
    assert_eq!(
        counts(&primitives::cube(Vec3::ONE, [3, 3, 3]).unwrap()),
        (26, 24)
    );
    assert_eq!(
        counts(&primitives::cube(Vec3::ONE, [2, 3, 4]).unwrap()),
        (24, 22)
    );
    let line = primitives::line(10, Vec3::ZERO, Vec3::Y, Vec3::ZERO, LineMode::Offset).unwrap();
    assert_eq!(counts(&line), (10, 0));
    assert_eq!(line.positions[9], Vec3::new(0.0, 9.0, 0.0));
    let ends =
        primitives::line(5, Vec3::ZERO, Vec3::Y, Vec3::X * 4.0, LineMode::EndPoints).unwrap();
    assert_eq!(ends.positions[4], Vec3::X * 4.0);
}

#[test]
fn closed_primitives_are_valid_and_face_outward() {
    let meshes = [
        primitives::cube(Vec3::new(1.0, 2.0, 3.0), [3, 4, 5]).unwrap(),
        primitives::uv_sphere(12, 6, 1.0).unwrap(),
        primitives::ico_sphere(1.0, 3).unwrap(),
        primitives::cone(16, 2, 1, 1.0, 1.0, 2.0, FillType::NGon).unwrap(),
        primitives::cone(16, 1, 3, 0.5, 1.0, 2.0, FillType::TriangleFan).unwrap(),
        primitives::cone(16, 3, 2, 0.0, 1.0, 2.0, FillType::NGon).unwrap(),
        primitives::cone(16, 1, 1, 1.0, 0.0, 2.0, FillType::TriangleFan).unwrap(),
    ];
    for mesh in &meshes {
        mesh.validate().unwrap();
        assert!(volume(mesh) > 0.0, "inward faces: {:?}", counts(mesh));
    }
    // A grid faces +Y.
    let grid = primitives::grid(2.0, 2.0, 4, 4).unwrap();
    assert!(grid.face_normal(0).y > 0.0);
    // Sizes are honoured.
    let cube = primitives::cube(Vec3::new(1.0, 2.0, 3.0), [2, 2, 2]).unwrap();
    let max = cube.positions.iter().fold(Vec3::ZERO, |m, p| m.max(*p));
    assert_eq!(max, Vec3::new(0.5, 1.0, 1.5));
}

#[test]
fn primitive_nodes_evaluate_through_the_graph() {
    let graph = single_node_graph(
        GeoNodeKind::UvSphere,
        &[
            ("segments", Value::Float(8.0)),
            ("rings", Value::Float(4.0)),
        ],
    );
    let mesh = evaluate(&graph, &cube_mesh(), &context()).unwrap();
    assert_eq!(counts(&mesh), (26, 32));
    // Out-of-range counts clamp to the socket range instead of failing.
    let graph = single_node_graph(GeoNodeKind::UvSphere, &[("segments", Value::Float(1.0))]);
    let mesh = evaluate(&graph, &cube_mesh(), &context()).unwrap();
    assert_eq!(mesh.faces.len(), 3 * 16);
}

#[test]
fn constant_fields_fold_and_inputs_evaluate_per_element() {
    let sum = Field::math(
        MathOp::Add,
        false,
        Field::scalar(2.0),
        Field::scalar(3.0),
        Field::scalar(0.0),
    );
    assert_eq!(sum.constant_scalar(), Some(5.0));
    let clamped = Field::math(
        MathOp::Multiply,
        true,
        Field::scalar(2.0),
        Field::scalar(3.0),
        Field::scalar(0.0),
    );
    assert_eq!(clamped.constant_scalar(), Some(1.0));
    let mesh = cube_mesh();
    let context = FieldContext::new(field::Domain::MeshVertices(&mesh));
    let y = Field::input(FieldInput::Position).component(1);
    assert!(!y.is_constant());
    assert_eq!(y.first_input(), Some(FieldInput::Position));
    let above = Field::compare(
        CompareOp::GreaterThan,
        CompareType::Float,
        y.clone(),
        Field::scalar(0.0),
        Field::scalar(0.0),
    );
    let flags = context.booleans(&above);
    assert_eq!(flags.iter().filter(|f| **f).count(), 4);
    let index = context.scalars(&Field::input(FieldInput::Index));
    assert_eq!(index, (0..8).map(|i| i as f32).collect::<Vec<_>>());
    // Vectors average into scalars, scalars repeat into vectors.
    let mean = Field::vector(Vec3::new(1.0, 2.0, 6.0)).to_scalar();
    assert_eq!(mean.constant_scalar(), Some(3.0));
    let splat = Field::scalar(2.0).to_vector();
    assert_eq!(splat.constant_vector(), Some(Vec3::splat(2.0)));
    let mapped = Field::map_range(
        MapRangeMode::Linear,
        true,
        [5.0, 0.0, 10.0, 0.0, 1.0, 4.0].map(Field::scalar),
    );
    assert_eq!(mapped.constant_scalar(), Some(0.5));
    // Normals point away from the cube's centre.
    let normals = context.vectors(&Field::input(FieldInput::Normal));
    for (p, n) in mesh.positions.iter().zip(&normals) {
        assert!(p.dot(*n) > 0.0);
    }
}

#[test]
fn random_values_are_deterministic_and_in_range() {
    let mesh = primitives::grid(1.0, 1.0, 20, 20).unwrap();
    let context = FieldContext::new(field::Domain::MeshVertices(&mesh));
    let random = |seed: f32| {
        Field::random(
            RandomType::Float,
            Field::scalar(2.0),
            Field::scalar(5.0),
            Field::scalar(0.5),
            Field::input(FieldInput::Id),
            Field::scalar(seed),
        )
    };
    let a = context.scalars(&random(0.0));
    assert_eq!(a, context.scalars(&random(0.0)));
    assert_ne!(a, context.scalars(&random(1.0)));
    assert!(a.iter().all(|v| (2.0..5.0).contains(v)));
    let mean = a.iter().sum::<f32>() / a.len() as f32;
    assert!((mean - 3.5).abs() < 0.2, "mean {mean}");
    let integers = context.scalars(&Field::random(
        RandomType::Integer,
        Field::scalar(1.0),
        Field::scalar(3.0),
        Field::scalar(0.5),
        Field::input(FieldInput::Id),
        Field::scalar(0.0),
    ));
    assert!(integers.iter().all(|v| [1.0, 2.0, 3.0].contains(v)));
    for k in [1.0, 2.0, 3.0] {
        assert!(integers.contains(&k));
    }
    let noise = context.scalars(&Field::noise(
        field::noise_texture(5.0, 2.0, 0.5, 2.0),
        Field::input(FieldInput::Position),
        false,
    ));
    assert!(noise.iter().all(|v| (0.0..=1.0).contains(v)));
    assert!(noise.iter().any(|v| (v - noise[0]).abs() > 1.0e-3));
}

#[test]
fn passthrough_returns_the_input_mesh() {
    let modifier = GeometryNodesModifier::default();
    modifier.validate().unwrap();
    let mesh = cube_mesh();
    let out = modifier.apply(&mesh, &context()).unwrap();
    assert_eq!(out, mesh);
}

#[test]
fn scatter_preset_scatters_deterministically() {
    let mut modifier = GeometryNodesModifier::from_preset(GeometryPreset::ScatterOnSurface);
    modifier.validate().unwrap();
    assert_eq!(
        modifier
            .graph
            .inputs
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>(),
        ["Density", "Seed", "Size"]
    );
    let base = cube_mesh();
    let a = modifier.apply(&base, &context()).unwrap();
    let b = modifier.apply(&base, &context()).unwrap();
    assert_eq!(a, b);
    // The cube (24 square units) at density 10 gets about 240 pebbles of
    // 80 faces each, plus its own 6 faces.
    let pebbles = (a.faces.len() - 6) / 80;
    assert_eq!((a.faces.len() - 6) % 80, 0);
    assert!((180..300).contains(&pebbles), "{pebbles} pebbles");
    a.validate().unwrap();
    // A new seed moves the points; density zero leaves just the surface.
    let seed = modifier.graph.find_input("Seed").unwrap();
    modifier
        .graph
        .set_group_input(seed, Value::Float(7.0))
        .unwrap();
    assert_ne!(modifier.apply(&base, &context()).unwrap(), a);
    let density = modifier.graph.find_input("Density").unwrap();
    modifier
        .graph
        .set_group_input(density, Value::Float(0.0))
        .unwrap();
    assert_eq!(modifier.apply(&base, &context()).unwrap(), base);
}

#[test]
fn graphs_round_trip_through_json() {
    let modifier = Modifier::new(ModifierKind::Nodes(GeometryNodesModifier::from_preset(
        GeometryPreset::ScatterOnSurface,
    )));
    let json = serde_json::to_string(&modifier).unwrap();
    assert!(json.contains("\"type\":\"nodes\""));
    assert!(json.contains("\"type\":\"distribute_points_on_faces\""));
    let back: Modifier = serde_json::from_str(&json).unwrap();
    assert_eq!(back, modifier);
    // Missing graphs take the starter graph; unknown node types fail
    // loudly rather than silently dropping nodes.
    let bare: Modifier = serde_json::from_str(r#"{"name":"GN","kind":{"type":"nodes"}}"#).unwrap();
    assert_eq!(
        bare.kind,
        ModifierKind::Nodes(GeometryNodesModifier::default())
    );
    assert!(
        serde_json::from_str::<Modifier>(
            r#"{"name":"GN","kind":{"type":"nodes","graph":{"nodes":[{"id":1,"kind":{"type":"warp_drive"},"position":[0,0]}],"links":[]}}}"#
        )
        .is_err()
    );
}

#[test]
fn layout_changes_keep_the_fingerprint() {
    let mut modifier = GeometryNodesModifier::from_preset(GeometryPreset::ScatterOnSurface);
    let before = modifiers_fingerprint(&[Modifier::new(ModifierKind::Nodes(modifier.clone()))]);
    for node in &mut modifier.graph.nodes {
        node.position[0] += 40.0;
        node.collapsed = true;
    }
    let moved = modifiers_fingerprint(&[Modifier::new(ModifierKind::Nodes(modifier.clone()))]);
    assert_eq!(before, moved);
    modifier
        .graph
        .set_group_input(0, Value::Float(3.0))
        .unwrap();
    let edited = modifiers_fingerprint(&[Modifier::new(ModifierKind::Nodes(modifier))]);
    assert_ne!(before, edited);
}

#[test]
fn errors_name_the_failing_node() {
    // No group output.
    let mut graph = GeometryGraph::default();
    graph
        .add_named_node(GeoNodeKind::GroupInput, None, None)
        .unwrap();
    let error = evaluate(&graph, &cube_mesh(), &context()).unwrap_err();
    assert!(error.to_string().contains("no Group output"), "{error}");
    // Nothing linked to the output.
    let mut graph = GeometryGraph::default();
    graph
        .add_named_node(GeoNodeKind::GroupOutput, None, None)
        .unwrap();
    let error = evaluate(&graph, &cube_mesh(), &context()).unwrap_err();
    assert!(error.to_string().contains("Nothing reaches"), "{error}");
    // A per-element field into a single-value input.
    let mut graph = single_node_graph(GeoNodeKind::UvSphere, &[]);
    let position = graph
        .add_named_node(GeoNodeKind::Position, None, None)
        .unwrap();
    let sphere = graph.find_node("Node").unwrap();
    graph.link(position, "position", sphere, "radius").unwrap();
    let error = evaluate(&graph, &cube_mesh(), &context()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Node 'Node': Radius must be a single value, but it is linked to a field that varies \
         (Position per element)"
    );
    // Object Info without an object.
    let graph = single_node_graph(
        GeoNodeKind::ObjectInfo {
            object: None,
            space: kinds::TransformSpace::Original,
        },
        &[],
    );
    let error = evaluate(&graph, &cube_mesh(), &context()).unwrap_err();
    assert_eq!(error.to_string(), "Node 'Node': Choose an object to read");
    // Points alone cannot be shown.
    let mut graph = GeometryGraph::default();
    let input = graph
        .add_named_node(GeoNodeKind::GroupInput, None, None)
        .unwrap();
    let scatter = graph
        .add_named_node(
            GeoNodeKind::DistributePointsOnFaces {
                method: DistributeMethod::Random,
            },
            None,
            None,
        )
        .unwrap();
    let output = graph
        .add_named_node(GeoNodeKind::GroupOutput, None, None)
        .unwrap();
    graph.link(input, "geometry", scatter, "mesh").unwrap();
    graph.link(scatter, "points", output, "geometry").unwrap();
    let error = evaluate(&graph, &cube_mesh(), &context()).unwrap_err();
    assert!(error.to_string().contains("only points"), "{error}");
    // Too many points fails before allocating them.
    graph
        .set_input(scatter, "density", Value::Float(1.0e6))
        .unwrap();
    let error = evaluate(&graph, &cube_mesh(), &context()).unwrap_err();
    assert!(
        error
            .to_string()
            .starts_with("Node 'Distribute points on faces': This would scatter about"),
        "{error}"
    );
}

#[test]
fn link_and_input_checks_explain_themselves() {
    let mut graph = GeometryNodesModifier::default().graph;
    let sphere = graph
        .add_named_node(GeoNodeKind::UvSphere, None, None)
        .unwrap();
    let value = graph
        .add_named_node(GeoNodeKind::Value, None, None)
        .unwrap();
    let output = graph.group_output().unwrap();
    // Geometry cannot drive a number and numbers cannot drive geometry.
    assert!(graph.link(sphere, "mesh", value, "value").is_err());
    assert!(graph.link(value, "value", output, "geometry").is_err());
    assert!(
        graph
            .set_input(sphere, "radius", Value::Vec3([1.0; 3]))
            .is_err()
    );
    assert!(graph.set_input(sphere, "nope", Value::Float(1.0)).is_err());
    assert!(
        graph
            .add_named_node(GeoNodeKind::GroupOutput, None, None)
            .is_err()
    );
    assert_eq!(graph.find_node("UV sphere").unwrap(), sphere);
    assert_eq!(graph.find_node(&format!("#{value}")).unwrap(), value);
    assert!(graph.find_node("Missing").is_err());
    // Exposing an input links it from the group input.
    let index = graph.expose_input(sphere, "radius", None).unwrap();
    assert_eq!(graph.inputs[index].name, "Radius");
    assert!(graph.link_into(sphere, "radius").is_some());
    graph.remove_group_input(index).unwrap();
    assert!(graph.link_into(sphere, "radius").is_none());
}

#[test]
fn geometry_nodes_transform_join_and_merge() {
    let mut graph = GeometryGraph::default();
    let input = graph
        .add_named_node(GeoNodeKind::GroupInput, None, None)
        .unwrap();
    let transform = graph
        .add_named_node(GeoNodeKind::TransformGeometry, None, None)
        .unwrap();
    let join = graph
        .add_named_node(GeoNodeKind::JoinGeometry, None, None)
        .unwrap();
    let merge = graph
        .add_named_node(
            GeoNodeKind::MergeByDistance {
                mode: MergeMode::All,
            },
            None,
            None,
        )
        .unwrap();
    let output = graph
        .add_named_node(GeoNodeKind::GroupOutput, None, None)
        .unwrap();
    graph
        .set_input(transform, "translation", Value::Vec3([2.0, 0.0, 0.0]))
        .unwrap();
    graph
        .link(input, "geometry", transform, "geometry")
        .unwrap();
    graph.link(input, "geometry", join, "geometry").unwrap();
    graph.link(transform, "geometry", join, "geometry").unwrap();
    graph.link(join, "geometry", merge, "geometry").unwrap();
    graph.link(merge, "geometry", output, "geometry").unwrap();
    // Two cubes side by side share a face: 12 vertices once merged, and
    // the two walls between them cancel out.
    let out = evaluate(&graph, &cube_mesh(), &context()).unwrap();
    assert_eq!(counts(&out), (12, 10));
    // A 90 degree turn about Y keeps the cube on its centre.
    graph
        .set_input(transform, "translation", Value::Vec3([0.0; 3]))
        .unwrap();
    graph
        .set_input(transform, "rotation", Value::Vec3([0.0, 90.0, 0.0]))
        .unwrap();
    let out = evaluate(&graph, &cube_mesh(), &context()).unwrap();
    assert_eq!(counts(&out), (8, 6));
}

#[test]
fn set_position_and_delete_use_fields() {
    let mut graph = GeometryGraph::default();
    let grid = graph.add_named_node(GeoNodeKind::Grid, None, None).unwrap();
    let position = graph
        .add_named_node(GeoNodeKind::Position, None, None)
        .unwrap();
    let separate = graph
        .add_named_node(GeoNodeKind::SeparateXyz, None, None)
        .unwrap();
    let compare = graph
        .add_named_node(
            GeoNodeKind::Compare {
                operation: CompareOp::GreaterThan,
                data_type: CompareType::Float,
            },
            None,
            None,
        )
        .unwrap();
    let set = graph
        .add_named_node(GeoNodeKind::SetPosition, None, None)
        .unwrap();
    let delete = graph
        .add_named_node(
            GeoNodeKind::DeleteGeometry {
                domain: DeleteDomain::Face,
            },
            None,
            None,
        )
        .unwrap();
    let output = graph
        .add_named_node(GeoNodeKind::GroupOutput, None, None)
        .unwrap();
    graph
        .set_input(grid, "vertices_x", Value::Float(5.0))
        .unwrap();
    graph
        .set_input(grid, "vertices_y", Value::Float(5.0))
        .unwrap();
    graph
        .set_input(set, "offset", Value::Vec3([0.0, 1.0, 0.0]))
        .unwrap();
    graph.link(grid, "mesh", set, "geometry").unwrap();
    graph
        .link(position, "position", separate, "vector")
        .unwrap();
    graph.link(separate, "x", compare, "a").unwrap();
    graph.link(set, "geometry", delete, "geometry").unwrap();
    graph.link(compare, "result", delete, "selection").unwrap();
    graph.link(delete, "geometry", output, "geometry").unwrap();
    let out = evaluate(&graph, &cube_mesh(), &context()).unwrap();
    // Faces with centres at x > 0 go: two of four columns stay.
    assert_eq!(out.faces.len(), 8);
    assert_eq!(out.positions.len(), 15);
    assert!(out.positions.iter().all(|p| p.y == 1.0 && p.x <= 0.0));
    out.validate().unwrap();
}

#[test]
fn instances_realize_with_counts_and_caps() {
    let points =
        primitives::line(5, Vec3::ZERO, Vec3::X * 3.0, Vec3::ZERO, LineMode::Offset).unwrap();
    let cube = primitives::cube(Vec3::ONE, [2, 2, 2]).unwrap();
    let instances = Instances {
        instances: points
            .positions
            .iter()
            .enumerate()
            .map(|(i, p)| Instance {
                transform: Mat4::from_translation(*p),
                reference: 0,
                id: i as u32,
            })
            .collect(),
        references: vec![GeometrySet::from_mesh(cube.clone())],
    };
    let set = GeometrySet::from_instances(instances);
    assert_eq!(set.realized_counts().faces, 30);
    let realized = set.realize(MAX_REALIZED_ELEMENTS).unwrap();
    let mesh = realized.mesh().unwrap();
    assert_eq!(counts(mesh), (40, 30));
    mesh.validate().unwrap();
    let error = set.realize(20).unwrap_err();
    assert!(
        error.to_string().contains("over the limit of 20"),
        "{error}"
    );
    // Mirrored instances keep outward faces.
    let mut mirrored = set.clone();
    mirrored.transform(Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)));
    let mesh = mirrored.into_output_mesh().unwrap();
    assert!(volume(&mesh) > 0.0);
}

#[test]
fn distribution_matches_density_and_spacing() {
    let grid = primitives::grid(10.0, 10.0, 11, 11).unwrap();
    let faces = grid.faces.len();
    let cloud = distribute::random(&grid, &vec![true; faces], &vec![2.0; faces], 3).unwrap();
    assert!((170..230).contains(&cloud.len()), "{} points", cloud.len());
    assert_eq!(cloud.ids.len(), cloud.len());
    assert!(cloud.normals.iter().all(|n| (n.y - 1.0).abs() < 1.0e-5));
    let again = distribute::random(&grid, &vec![true; faces], &vec![2.0; faces], 3).unwrap();
    assert_eq!(cloud, again);
    // Poisson keeps every pair at least the minimum distance apart.
    let spaced =
        distribute::poisson(&grid, &vec![true; faces], 0.5, 20.0, &vec![1.0; faces], 1).unwrap();
    assert!(spaced.len() > 100);
    for (i, a) in spaced.positions.iter().enumerate() {
        for b in &spaced.positions[i + 1..] {
            assert!(a.distance(*b) >= 0.5 - 1.0e-5);
        }
    }
    // A selection limits the faces used.
    let mut half = vec![false; faces];
    half[..faces / 2].fill(true);
    let some = distribute::random(&grid, &half, &vec![2.0; faces], 3).unwrap();
    assert!(some.len() < cloud.len());
}

struct OneObject {
    mesh: Mesh,
    transform: Mat4,
}

impl ObjectResolver for OneObject {
    fn relative_transform(&self, object: u64) -> anyhow::Result<Mat4> {
        anyhow::ensure!(object == 7, "The referenced object does not exist");
        Ok(self.transform)
    }
    fn evaluated_mesh(&self, object: u64) -> anyhow::Result<&Mesh> {
        anyhow::ensure!(object == 7, "The referenced object does not exist");
        Ok(&self.mesh)
    }
}

#[test]
fn object_info_reads_other_objects() {
    let resolver = OneObject {
        mesh: primitives::ico_sphere(1.0, 1).unwrap(),
        transform: Mat4::from_translation(Vec3::new(0.0, 3.0, 0.0)),
    };
    let context = ModifierContext::with_objects(crate::EvalMode::Viewport, &resolver);
    let mut graph = GeometryGraph::default();
    let info = graph
        .add_named_node(
            GeoNodeKind::ObjectInfo {
                object: Some(7),
                space: kinds::TransformSpace::Relative,
            },
            None,
            None,
        )
        .unwrap();
    let output = graph
        .add_named_node(GeoNodeKind::GroupOutput, None, None)
        .unwrap();
    graph.link(info, "geometry", output, "geometry").unwrap();
    let mesh = evaluate(&graph, &cube_mesh(), &context).unwrap();
    assert_eq!(counts(&mesh), (12, 20));
    let centre: Vec3 = mesh.positions.iter().sum::<Vec3>() / 12.0;
    assert!((centre - Vec3::new(0.0, 3.0, 0.0)).length() < 1.0e-4);
    let modifier = GeometryNodesModifier { graph };
    assert_eq!(modifier.referenced_objects(), [7]);
    let mut forgetful = modifier.clone();
    forgetful.forget_object(7);
    assert!(forgetful.referenced_objects().is_empty());
}

#[test]
fn subdivision_extrude_and_math_nodes() {
    let mut graph = GeometryGraph::default();
    let input = graph
        .add_named_node(GeoNodeKind::GroupInput, None, None)
        .unwrap();
    let extrude = graph
        .add_named_node(GeoNodeKind::ExtrudeMesh, None, None)
        .unwrap();
    let subdivide = graph
        .add_named_node(GeoNodeKind::SubdivisionSurface, None, None)
        .unwrap();
    let output = graph
        .add_named_node(GeoNodeKind::GroupOutput, None, None)
        .unwrap();
    let math = graph
        .add_named_node(
            GeoNodeKind::Math {
                operation: MathOp::Multiply,
                clamp: false,
            },
            None,
            None,
        )
        .unwrap();
    graph.set_input(math, "a", Value::Float(0.25)).unwrap();
    graph.set_input(math, "b", Value::Float(2.0)).unwrap();
    graph.link(math, "value", extrude, "offset_scale").unwrap();
    graph.link(input, "geometry", extrude, "mesh").unwrap();
    graph.link(extrude, "mesh", subdivide, "mesh").unwrap();
    graph.link(subdivide, "mesh", output, "geometry").unwrap();
    let out = evaluate(&graph, &cube_mesh(), &context()).unwrap();
    // Six individual extrusions add 4 side quads each (30 faces), then one
    // subdivision level makes four quads of every quad.
    assert_eq!(out.faces.len(), 30 * 4);
    out.validate().unwrap();
}

#[test]
fn large_realize_matches_sequential_append() {
    // Enough faces to take the threaded path on native targets.
    let sphere = primitives::uv_sphere(24, 12, 0.1).unwrap();
    let transforms: Vec<Mat4> = (0..400)
        .map(|i| {
            let scale = if i % 5 == 0 { -1.0 } else { 1.0 };
            Mat4::from_scale_rotation_translation(
                Vec3::new(scale, 1.0, 1.0),
                glam::Quat::from_rotation_y(i as f32),
                Vec3::new(i as f32, 0.0, 0.0),
            )
        })
        .collect();
    let set = GeometrySet::from_instances(Instances {
        instances: transforms
            .iter()
            .enumerate()
            .map(|(i, t)| Instance {
                transform: *t,
                reference: 0,
                id: i as u32,
            })
            .collect(),
        references: vec![GeometrySet::from_mesh(sphere.clone())],
    });
    let realized = set.realize(MAX_REALIZED_ELEMENTS).unwrap();
    let mut expected = Mesh::default();
    for t in &transforms {
        expected.append(&sphere, *t).unwrap();
    }
    let mesh = realized.mesh().unwrap();
    assert!(mesh.faces.len() >= 100_000);
    assert_eq!(mesh.positions, expected.positions);
    // Mesh::append keeps the first corner when reversing; compare as cycles.
    for (a, b) in mesh.faces.iter().zip(&expected.faces) {
        let mut a = a.clone();
        let start = a.iter().position(|v| *v == b[0]).unwrap();
        a.rotate_left(start);
        assert_eq!(&a, b);
    }
}

#[test]
fn points_stay_put_when_other_faces_leave_the_selection() {
    let grid = primitives::grid(10.0, 10.0, 11, 11).unwrap();
    let faces = grid.faces.len();
    let all = vec![true; faces];
    let mut some = all.clone();
    some[0] = false;
    some[7] = false;
    let densities = vec![2.0; faces];
    let scatter = |selection: &[bool]| {
        [
            distribute::random(&grid, selection, &densities, 3).unwrap(),
            distribute::poisson(&grid, selection, 0.0, 2.0, &vec![0.7; faces], 3).unwrap(),
        ]
    };
    for (before, after) in scatter(&all).iter().zip(&scatter(&some)) {
        assert!(!after.is_empty() && after.len() < before.len());
        let points = |cloud: &PointCloud| -> Vec<(Vec3, u32)> {
            cloud
                .positions
                .iter()
                .copied()
                .zip(cloud.ids.iter().copied())
                .collect()
        };
        let known = points(before);
        for point in points(after) {
            assert!(known.contains(&point), "{point:?} moved or changed its id");
        }
    }
}

#[test]
fn shared_fields_are_evaluated_once() {
    // Sixty squarings and forty splits: evaluating every path would take
    // 2^60 and 3^40 steps.
    let mesh = cube_mesh();
    let zero = || Field::scalar(0.0);
    let mut square = Field::input(FieldInput::Position).component(0);
    for _ in 0..60 {
        square = Field::math(MathOp::Multiply, false, square.clone(), square, zero());
    }
    let mut vector = Field::input(FieldInput::Position);
    for _ in 0..40 {
        let axis = |k| {
            Field::math(
                MathOp::Add,
                false,
                vector.clone().component(k),
                Field::scalar(1.0),
                zero(),
            )
        };
        vector = Field::combine(axis(1), axis(2), axis(0));
    }
    let context = FieldContext::new(field::Domain::MeshVertices(&mesh));
    // The cube's corners are at one, whose square is one.
    assert_eq!(context.scalars(&square), vec![1.0; 8]);
    let expected: Vec<Vec3> = mesh
        .positions
        .iter()
        .map(|p| Vec3::new(p.y, p.z, p.x) + Vec3::splat(40.0))
        .collect();
    assert_eq!(context.vectors(&vector), expected);
    // Asking again, for a field built on the same expressions, agrees.
    let mean = context.scalars(&vector);
    assert_eq!(
        mean[0],
        (expected[0].x + expected[0].y + expected[0].z) / 3.0
    );
}

#[test]
fn changing_a_random_value_type_keeps_its_wire_visible() {
    let mut modifier = GeometryNodesModifier::from_preset(GeometryPreset::ScatterOnSurface);
    let graph = &mut modifier.graph;
    let (random, link) = graph
        .links
        .iter()
        .find_map(|link| {
            let node = graph.node(link.from)?;
            matches!(node.kind, GeoNodeKind::RandomValue { .. } if link.output == "value")
                .then(|| (node.id, link.clone()))
        })
        .expect("the preset drives the scale with a random number");
    graph.set_node_kind(
        random,
        GeoNodeKind::RandomValue {
            data_type: RandomType::Vector,
        },
    );
    let moved = graph.link_into(link.to, &link.input).unwrap();
    assert_eq!((moved.from, moved.output.as_str()), (random, "vector"));
    modifier.validate().unwrap();
}
