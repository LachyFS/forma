//! End-to-end: run the `solid` binary on a temporary scene.
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};
use supersolid_core::geometry_nodes::kinds::TransformSpace;
use supersolid_core::geometry_nodes::{GeoNodeKind, GeometryNodesModifier};
use supersolid_core::modifiers::{ArrayModifier, BooleanModifier, SubdivisionModifier};
use supersolid_core::{Material, Mesh, Modifier, ModifierKind, Primitive, Scene, Vec3};

fn solid(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_solid"))
        .args(args)
        .output()
        .expect("solid runs")
}

/// Run with `--json`, require success and return the parsed result.
fn json(args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let output = solid(&full);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "solid {args:?} failed: {text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_str(&text).expect("one JSON object");
    assert_eq!(value["ok"], Value::Bool(true), "{value}");
    value
}

/// Run with `--json`, require failure and return the error object.
fn failure(args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let output = solid(&full);
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "solid {args:?}: {text}");
    let value: Value = serde_json::from_str(&text).expect("one JSON object");
    assert_eq!(value["ok"], Value::Bool(false), "{value}");
    value
}

fn path(dir: &Path, name: &str) -> String {
    dir.join(name).to_string_lossy().into_owned()
}

#[test]
fn new_add_set_info_and_export_obj() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");

    json(&["new", &scene]);
    let added = json(&["add", &scene, "sphere", "--name", "Ball", "--at", "0,1,0"]);
    assert_eq!(added["outcome"]["name"], "Ball");
    json(&[
        "set",
        &scene,
        "Ball",
        "material.base_color=[1,0.5,0]",
        "material.roughness=0.2",
        "transform.scale=2",
    ]);
    json(&["add", &scene, "light", "--name", "Lamp", "--at", "2,4,2"]);

    let info = json(&["info", &scene]);
    assert_eq!(info["stats"]["objects"], 2);
    let ball = info["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|object| object["name"] == "Ball")
        .expect("Ball is listed");
    assert_eq!(ball["kind"], "mesh");
    let material = info["materials"]
        .as_array()
        .unwrap()
        .iter()
        .find(|material| material["users"][0] == "Ball")
        .expect("Ball's material is listed");
    assert_eq!(
        material["material"]["base_color"],
        serde_json::json!([1.0, 0.5, 0.0])
    );
    // `roughness` is an input alias; the saved field is OpenPBR's.
    assert_eq!(material["material"]["specular_roughness"], 0.2);
    assert!(material["material"].get("roughness").is_none());
    assert_eq!(info["lights"].as_array().unwrap().len(), 1);
    // The text listing reads the same fields.
    let listing = String::from_utf8(solid(&["info", &scene]).stdout).unwrap();
    assert!(
        listing.contains("color [1, 0.5, 0] metallic 0 roughness 0.2"),
        "{listing}"
    );

    let obj = path(dir.path(), "out.obj");
    json(&["export", &scene, &obj]);
    let text = std::fs::read_to_string(&obj).unwrap();
    let vertices = text.lines().filter(|line| line.starts_with("v ")).count();
    let faces = text.lines().filter(|line| line.starts_with("f ")).count();
    assert!(
        vertices > 100 && faces > 100,
        "{vertices} vertices, {faces} faces"
    );
    // The sphere was scaled by 2 about y = 1: its top is near y = 3.
    let top = text
        .lines()
        .filter_map(|line| line.strip_prefix("v "))
        .filter_map(|rest| rest.split_whitespace().nth(1)?.parse::<f32>().ok())
        .fold(f32::MIN, f32::max);
    assert!((top - 3.0).abs() < 0.05, "top {top}");
}

#[test]
fn failures_exit_non_zero_and_leave_the_file_alone() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    let before = std::fs::read(&scene).unwrap();

    let output = solid(&["--json", "set", &scene, "Nope", "visible=false"]);
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["ok"], false);
    assert!(error["error"].as_str().unwrap().contains("Nope"));

    // A batch whose second op fails saves nothing.
    let script = path(dir.path(), "ops.json");
    std::fs::write(
        &script,
        r#"[{"op": "add", "kind": "cube", "name": "A"},
            {"op": "set", "target": "A", "values": {"material.roughness": 9}}]"#,
    )
    .unwrap();
    let output = solid(&["--json", "exec", &scene, &script]);
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["op_index"], 1);
    assert_eq!(std::fs::read(&scene).unwrap(), before);

    // Usage errors are JSON too, with exit code 2.
    let output = solid(&["--json", "add", &scene, "dodecahedron"]);
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["usage"], true);
}

#[test]
fn repairs_to_a_damaged_file_are_reported() {
    use supersolid_core::{Scene, Sketch, SketchCurve, SketchPlane, Vec2};
    let dir = tempfile::tempdir().unwrap();
    let file = path(dir.path(), "scene.supersolid");
    let mut sketch = Sketch::new(SketchPlane::ground());
    for (start, end) in [(Vec2::ZERO, Vec2::X), (Vec2::X, Vec2::ONE)] {
        sketch
            .entities
            .push(SketchCurve::Line { start, end }.into());
    }
    sketch.adopt();
    let mut scene = Scene::empty();
    scene.add_sketch("Plate", sketch).unwrap();
    let text = String::from_utf8(scene.to_bytes().unwrap()).unwrap();
    // Point the corner at the centre of a line, which has none.
    let damaged = text.replace(r#""type": "start""#, r#""type": "center""#);
    assert_ne!(damaged, text);
    std::fs::write(&file, damaged).unwrap();
    let note = "Plate: removed 1 sketch constraint or dimension that referred to missing curves";
    // Looking changes nothing, and saving says what is now gone for good.
    for args in [
        &["info", &file][..],
        &["set", &file, "Plate", "visible=false"],
    ] {
        assert_eq!(json(args)["notes"], serde_json::json!([note]), "{args:?}");
    }
    assert!(json(&["info", &file]).get("notes").is_none());
}

#[test]
fn failed_step_exports_name_lengths_in_the_document_unit() {
    use supersolid_core::{FaceRef, FeatureKind, PartData, PushPullFeature, Scene, Vec3};
    let mut part = PartData::new(0, "Pin");
    // There is nothing to push, so the part has no body to export.
    // The kernel repeats the name of a feature that fails, so a length written
    // the kernel's way in the name comes back as one in the message.
    part.push_feature(
        "Pull {len:0.0123}",
        FeatureKind::PushPull(PushPullFeature {
            face: FaceRef {
                point: Vec3::ONE,
                normal: Vec3::X,
            },
            distance: 0.01,
        }),
    );
    let mut scene = Scene::new_document();
    scene.add_part("Pin", part).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = path(dir.path(), "scene.supersolid");
    scene.save(Path::new(&file)).unwrap();
    let output = solid(&["export", &file, &path(dir.path(), "pin.step")]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{error}");
    let start = "error: Could not export part `Pin`: Pull 12.3 mm: ";
    assert!(error.starts_with(start), "{error}");
}

#[test]
fn dry_run_reports_without_saving() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene, "--template", "studio"]);
    let before = std::fs::read(&scene).unwrap();
    let script = path(dir.path(), "ops.json");
    std::fs::write(
        &script,
        r#"{"ops": [{"op": "add", "kind": "part-box", "name": "Bracket", "size": 1},
                    {"op": "material", "target": "Bracket", "preset": "aluminium"}]}"#,
    )
    .unwrap();
    let result = json(&["exec", &scene, &script, "--dry-run"]);
    assert_eq!(result["dry_run"], true);
    assert_eq!(result["saved"], false);
    assert_eq!(std::fs::read(&scene).unwrap(), before);
    let result = json(&["exec", &scene, &script]);
    assert_eq!(result["saved"], true);
    let info = json(&["info", &scene]);
    let bracket = info["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|object| object["name"] == "Bracket")
        .unwrap();
    assert_eq!(bracket["kind"], "part");
}

#[test]
fn blender_script_embeds_the_scene() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene, "--template", "studio"]);
    json(&["add", &scene, "light", "--name", "Sun"]);
    json(&["set", &scene, "Sun", "light.kind=sun", "light.energy=3"]);
    let script = path(dir.path(), "scene.py");
    let result = json(&["blender", &scene, "-o", &script]);
    assert_eq!(result["blender"]["meshes"], 2);
    assert_eq!(result["blender"]["lights"], 1);
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(text.contains("import bpy"));
    assert!(
        !text.contains("__SCENE_JSON__")
            && !text.contains("__MESH_BLOBS__")
            && !text.contains("__POST_SCRIPT__")
    );
    assert_eq!(result["blender"]["world"], "constant");

    // Worlds and a post-build hook carry into the script.
    let post = path(dir.path(), "post.py");
    std::fs::write(&post, "print('post hook ran')\n").unwrap();
    let result = json(&[
        "blender",
        &scene,
        "-o",
        &script,
        "--world",
        "sunset",
        "--world-rotation",
        "-30",
        "--post",
        &post,
    ]);
    assert_eq!(result["blender"]["world"], "sunset");
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(text.contains("post hook ran") && text.contains("sunset"));
}

#[test]
fn gltf_export_and_import_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    json(&["add", &scene, "cube", "--name", "Box", "--at", "0,1,0"]);
    json(&["add", &scene, "light", "--name", "Lamp", "--at", "2,4,2"]);
    json(&["parent", &scene, "Box", "Lamp"]);

    for name in ["out.glb", "out.gltf"] {
        let file = path(dir.path(), name);
        let exported = json(&["export", &scene, &file]);
        assert_eq!(exported["exported"]["format"], &name[4..]);
        let names = exported["exported"]["objects"].as_array().unwrap();
        assert_eq!(names.len(), 2, "{exported}");
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(bytes.starts_with(b"glTF"), name.ends_with(".glb"));

        let target = path(dir.path(), &format!("{name}.supersolid"));
        json(&["new", &target]);
        let imported = json(&["import", &target, &file]);
        assert_eq!(imported["imported"]["name"], "Lamp", "{imported}");
        assert_eq!(imported["imported"]["objects"].as_array().unwrap().len(), 2);
        let info = json(&["info", &target]);
        assert_eq!(info["stats"]["objects"], 2);
        assert_eq!(info["lights"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn parts_and_meshes_export_as_3mf_for_printing() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    json(&[
        "add",
        &scene,
        "part-cylinder",
        "--name",
        "Boss",
        "--scale",
        "0.01",
    ]);
    json(&["add", &scene, "cube", "--name", "Block", "--scale", "0.01"]);
    json(&["add", &scene, "plane", "--name", "Ground"]);
    let file = path(dir.path(), "Desk kit.3mf");
    let exported = json(&["export", &scene, &file]);
    let report = &exported["exported"];
    assert_eq!(report["format"], "3mf");
    assert_eq!(report["objects"], serde_json::json!(["Boss", "Block"]));
    // A note about open edges would mean the part's faces did not join.
    assert_eq!(
        report["notes"],
        serde_json::json!(["Ground is flat, so there is nothing to print. It was left out."])
    );
    let bytes = std::fs::read(&file).unwrap();
    assert!(bytes.starts_with(b"PK\x03\x04"));
    let again = path(dir.path(), "again/Desk kit.3mf");
    std::fs::create_dir(dir.path().join("again")).unwrap();
    json(&["export", &scene, &again, "--selected", "Boss,Block"]);
    assert_eq!(bytes, std::fs::read(&again).unwrap(), "repeatable");

    let import = solid(&["import", &scene, &file]);
    assert!(!import.status.success());
    assert!(String::from_utf8_lossy(&import.stderr).contains("3MF files can only be written"));
}

#[test]
fn nodes_build_a_scatter_graph_step_by_step() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    json(&["add", &scene, "plane", "--name", "Ground", "--size", "4"]);
    json(&["nodes", "modifier", &scene, "Ground"]);
    json(&[
        "nodes",
        "add",
        &scene,
        "Ground",
        "distribute_points_on_faces",
        "--name",
        "Scatter",
        "density=3",
        "seed=2",
    ]);
    json(&[
        "nodes",
        "add",
        &scene,
        "Ground",
        "cone",
        "--name",
        "Tree",
        "radius_bottom=0.1",
        "depth=0.4",
    ]);
    json(&[
        "nodes",
        "add",
        &scene,
        "Ground",
        "instance_on_points",
        "--name",
        "Plant",
    ]);
    json(&[
        "nodes",
        "add",
        &scene,
        "Ground",
        "join_geometry",
        "--name",
        "Join",
    ]);
    json(&[
        "nodes",
        "link",
        &scene,
        "Ground",
        "Group input:geometry",
        "Scatter",
    ]);
    json(&[
        "nodes",
        "link",
        &scene,
        "Ground",
        "Scatter:points",
        "Plant:points",
    ]);
    json(&["nodes", "link", &scene, "Ground", "Tree", "Plant:instance"]);
    json(&[
        "nodes",
        "link",
        &scene,
        "Ground",
        "Group input:geometry",
        "Join",
    ]);
    json(&["nodes", "link", &scene, "Ground", "Plant", "Join"]);
    let linked = json(&["nodes", "link", &scene, "Ground", "Join", "Group output"]);
    let notes = linked["notes"].to_string() + &linked["outcome"]["notes"].to_string();
    assert!(notes.contains("Result:"), "{linked}");
    json(&[
        "nodes",
        "expose",
        &scene,
        "Ground",
        "Scatter:density",
        "--name",
        "Density",
    ]);
    json(&["nodes", "input", &scene, "Ground", "Density=0"]);
    let shown = json(&["nodes", "show", &scene, "Ground"]);
    // Density 0 leaves the plane alone.
    assert_eq!(shown["graph"]["result"]["faces"], 1, "{shown}");
    assert_eq!(shown["graph"]["inputs"][0]["name"], "Density");
    let kinds = json(&["nodes", "kinds", "uv_sphere"]);
    assert_eq!(kinds["kinds"][0]["inputs"][0]["name"], "segments");
    // A typo names the node list.
    let output = solid(&["--json", "nodes", "remove", &scene, "Ground", "Nope"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Scatter"));
}

/// A block with a hidden cutter through it, and a row of three posts made by
/// an Array modifier.
fn modified_scene() -> Scene {
    let mut scene = Scene::empty();
    let block = scene.add(Primitive::Cube);
    scene.object_mut(block).unwrap().name = "Block".into();
    let cutter = scene.add(Primitive::Cube);
    let object = scene.object_mut(cutter).unwrap();
    object.name = "Cutter".into();
    object.transform.scale = Vec3::new(0.5, 0.5, 2.0);
    object.visible = false;
    let post = scene.add(Primitive::Cube);
    let object = scene.object_mut(post).unwrap();
    object.name = "Posts".into();
    object.transform.translation = Vec3::new(10.0, 0.0, 0.0);
    for (id, kind) in [
        (
            block,
            ModifierKind::Boolean(BooleanModifier {
                object: Some(cutter),
                ..BooleanModifier::default()
            }),
        ),
        (
            post,
            ModifierKind::Array(ArrayModifier {
                count: 3,
                use_relative_offset: true,
                relative_offset: Vec3::new(0.0, 2.0, 0.0),
                ..ArrayModifier::default()
            }),
        ),
    ] {
        scene.add_modifier(id, Modifier::new(kind)).unwrap();
    }
    scene
}

#[test]
fn every_format_exports_modified_meshes() {
    let dir = tempfile::tempdir().unwrap();
    let file = path(dir.path(), "scene.supersolid");
    modified_scene().save(Path::new(&file)).unwrap();

    // Hidden or not selected, the cutter still cuts.
    for selected in [&[][..], &["--selected", "Block"][..]] {
        let obj = path(dir.path(), "out.obj");
        let mut args = vec!["export", &file, &obj];
        args.extend_from_slice(selected);
        let exported = json(&args);
        assert!(exported.get("notes").is_none(), "{exported}");
        let text = std::fs::read_to_string(&obj).unwrap();
        let block = text.split("\no ").find(|o| o.starts_with("Block")).unwrap();
        let corners = block.lines().filter(|l| l.starts_with("v ")).count();
        assert!(corners >= 16, "the hole adds corners, not {corners}");
        assert!(!text.contains("o Cutter"));
    }

    let step = path(dir.path(), "out.step");
    let exported = json(&["export", &file, &step, "--selected", "Posts"]);
    // Three posts are three solids of one object.
    assert_eq!(
        exported["exported"]["objects"],
        serde_json::json!(["Posts"])
    );
    let text = std::fs::read_to_string(&step).unwrap();
    assert_eq!(text.matches("MANIFOLD_SOLID_BREP(").count(), 3);
    let back = path(dir.path(), "back.supersolid");
    json(&["new", &back]);
    json(&["import", &back, &step]);
    let info = json(&["info", &back]);
    let height = info["objects"][0]["bounds"]["size"][1].as_f64().unwrap();
    assert!(
        (height - 10.0).abs() < 1.0e-3,
        "three posts are {height} high"
    );
}

/// Two boxes that share one corner: every edge has two faces, and no kernel
/// can make the shared corner part of a solid.
fn touching_boxes() -> Mesh {
    let cube = Mesh::primitive(Primitive::Cube);
    let corner = (0..8)
        .find(|&i| cube.positions[i as usize].min_element() > 0.0)
        .unwrap();
    let mut positions = cube.positions.clone();
    let mut faces = cube.faces.clone();
    // The opposite corner of the second box is `corner` of the first.
    let shift = cube.positions[corner as usize] * 2.0;
    let at = |v: u32| {
        if cube.positions[v as usize].max_element() < 0.0 {
            corner
        } else {
            v + 8
        }
    };
    positions.extend(cube.positions.iter().map(|p| *p + shift));
    faces.extend(
        cube.faces
            .iter()
            .map(|face| face.iter().map(|&v| at(v)).collect::<Vec<_>>()),
    );
    Mesh::new(positions, faces)
}

#[test]
fn a_mesh_the_kernel_refuses_does_not_cost_the_step_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = path(dir.path(), "scene.supersolid");
    let step = path(dir.path(), "out.step");
    let mut scene = Scene::empty();
    let mesh = scene.create_mesh_data("Boxes", touching_boxes()).unwrap();
    let material = scene
        .create_material_data("Boxes", Material::default())
        .unwrap();
    scene
        .instantiate_mesh("Touching boxes", mesh, vec![material])
        .unwrap();
    scene.save(Path::new(&file)).unwrap();
    json(&["add", &file, "cube", "--name", "Block", "--at", "9,0,0"]);
    json(&["add", &file, "part-box", "--name", "Bracket"]);
    let exported = json(&["export", &file, &step]);
    assert_eq!(
        exported["exported"]["objects"],
        serde_json::json!(["Block", "Bracket"])
    );
    let notes = exported["exported"]["notes"].to_string();
    assert!(notes.contains("Skipped mesh `Touching boxes`"), "{notes}");
    let text = std::fs::read_to_string(&step).unwrap();
    assert_eq!(text.matches("MANIFOLD_SOLID_BREP(").count(), 2);

    // Alone it leaves nothing to write. A batch finds that before it saves.
    std::fs::remove_file(&step).unwrap();
    let error = failure(&["export", &file, &step, "--selected", "Touching boxes"]);
    let message = error["error"].as_str().unwrap();
    assert!(message.contains("Touching boxes"), "{message}");
    let before = std::fs::read(&file).unwrap();
    let script = path(dir.path(), "ops.json");
    let ops = serde_json::json!([
        {"op": "add", "kind": "cube"},
        {"op": "export", "path": step.replace('\\', "/"), "selected": ["Touching boxes"]}
    ]);
    std::fs::write(&script, ops.to_string()).unwrap();
    for dry_run in [&[][..], &["--dry-run"][..]] {
        let mut args = vec!["exec", &file, &script];
        args.extend_from_slice(dry_run);
        let error = failure(&args);
        assert_eq!(
            (&error["op_index"], &error["saved"]),
            (&1.into(), &false.into()),
            "{error}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }
    assert!(!Path::new(&step).exists());
}

#[test]
fn a_finely_subdivided_mesh_does_not_cost_the_step_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = path(dir.path(), "scene.supersolid");
    let mut scene = Scene::empty();
    let sphere = scene.add(Primitive::Sphere);
    scene.object_mut(sphere).unwrap().name = "Ball".into();
    let subdivision = ModifierKind::Subdivision(SubdivisionModifier {
        levels: 3,
        ..SubdivisionModifier::default()
    });
    scene
        .add_modifier(sphere, Modifier::new(subdivision))
        .unwrap();
    scene.save(Path::new(&file)).unwrap();
    json(&["add", &file, "part-box", "--name", "Bracket"]);
    let step = path(dir.path(), "out.step");
    let exported = json(&["export", &file, &step]);
    // The ball is in the file, or a note says why it is not.
    let objects = exported["exported"]["objects"].to_string();
    let notes = exported["exported"]["notes"].to_string();
    assert!(objects.contains("Bracket"), "{exported}");
    assert!(
        objects.contains("Ball") != notes.contains("Skipped mesh `Ball`"),
        "{exported}"
    );
    let text = std::fs::read_to_string(&step).unwrap();
    assert!(text.contains("MANIFOLD_SOLID_BREP("));
}

#[test]
fn an_export_names_the_modifiers_it_lacks() {
    let dir = tempfile::tempdir().unwrap();
    let file = path(dir.path(), "scene.supersolid");
    let mut scene = modified_scene();
    let block = scene.objects.iter().find(|o| o.name == "Block").unwrap().id;
    // A node graph that reads an object without naming one cannot run.
    let mut nodes = GeometryNodesModifier::default();
    let info = nodes.graph.add_node(
        GeoNodeKind::ObjectInfo {
            object: None,
            space: TransformSpace::Original,
        },
        [0.0, 0.0],
    );
    let output = nodes
        .graph
        .nodes
        .iter()
        .find(|node| node.kind == GeoNodeKind::GroupOutput)
        .unwrap()
        .id;
    nodes
        .graph
        .connect(info, "geometry", output, "geometry")
        .unwrap();
    let mut modifier = Modifier::new(ModifierKind::Nodes(nodes));
    modifier.name = "Pebbles".into();
    scene.add_modifier(block, modifier).unwrap();
    scene.save(Path::new(&file)).unwrap();
    for name in ["out.obj", "out.stl", "out.glb", "out.step", "out.3mf"] {
        let exported = json(&["export", &file, &path(dir.path(), name)]);
        let notes = exported["exported"]["notes"].to_string();
        assert!(
            notes.contains("`Block` is exported without its Pebbles modifier"),
            "{name}: {notes}"
        );
    }
}

#[test]
fn an_object_its_boolean_removes_is_not_exported() {
    let dir = tempfile::tempdir().unwrap();
    let file = path(dir.path(), "scene.supersolid");
    let mut scene = modified_scene();
    let cutter = scene.objects.iter().find(|o| o.name == "Cutter").unwrap();
    let cutter = cutter.id;
    scene.object_mut(cutter).unwrap().transform.scale = Vec3::splat(3.0);
    scene.save(Path::new(&file)).unwrap();
    for name in ["out.obj", "out.stl", "out.step", "out.glb", "out.3mf"] {
        let out = path(dir.path(), name);
        let exported = json(&["export", &file, &out]);
        let notes = exported["exported"]["notes"].to_string();
        assert!(
            notes.contains(
                "`Block` has no shape in the file: its Boolean modifier leaves nothing of it"
            ),
            "{name}: {notes}"
        );
        assert!(!notes.contains("without its"), "{name}: {notes}");
        assert_eq!(
            notes.contains("Block has no shape left, so it was left out."),
            name == "out.3mf",
            "{name}: {notes}"
        );
        // glTF keeps the object, which may carry others, as an empty node.
        let objects = exported["exported"]["objects"].to_string();
        assert_eq!(
            objects.contains("Block"),
            name == "out.glb",
            "{name}: {objects}"
        );
        if name != "out.glb" {
            let output = solid(&["export", &file, &out, "--selected", "Block"]);
            assert!(!output.status.success(), "{name}");
            let error = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(error.contains("Nothing to export"), "{name}: {error}");
        }
    }
    let obj = std::fs::read_to_string(path(dir.path(), "out.obj")).unwrap();
    assert!(!obj.contains("o Block"));
}

#[test]
fn exec_checks_exports_and_renders_before_saving() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    let before = std::fs::read(&scene).unwrap();
    let script = path(dir.path(), "ops.json");
    let out = |name: &str| path(dir.path(), name).replace('\\', "/");
    for (step, reason) in [
        (
            serde_json::json!({"op": "export", "path": out("a.xyz")}),
            "extension",
        ),
        (
            serde_json::json!({"op": "export", "path": out("a.obj"), "selected": ["Nobody"]}),
            "Nobody",
        ),
        (
            serde_json::json!({"op": "export", "path": out("gone/a.obj")}),
            "Folder",
        ),
        (
            serde_json::json!({"op": "render", "out": out("a.png"), "width": 0}),
            "Width",
        ),
        (
            serde_json::json!({"op": "render", "out": out("a.png"), "camera": "Nobody"}),
            "Nobody",
        ),
    ] {
        let ops = serde_json::json!([{"op": "add", "kind": "cube"}, step]);
        std::fs::write(&script, ops.to_string()).unwrap();
        for dry_run in [&[][..], &["--dry-run"][..]] {
            let mut args = vec!["exec", &scene, &script];
            args.extend_from_slice(dry_run);
            let error = failure(&args);
            assert!(error["error"].as_str().unwrap().contains(reason), "{error}");
            assert_eq!(error["op_index"], 1, "{error}");
            assert_eq!(error["saved"], false, "{error}");
            assert_eq!(std::fs::read(&scene).unwrap(), before);
        }
    }

    // Only writing the file shows that its name belongs to a folder: the
    // scene is saved by then, and the error says so.
    std::fs::create_dir(dir.path().join("taken.obj")).unwrap();
    let ops = serde_json::json!([
        {"op": "add", "kind": "cube"},
        {"op": "export", "path": out("taken.obj")}
    ]);
    std::fs::write(&script, ops.to_string()).unwrap();
    let error = failure(&["exec", &scene, &script]);
    assert_eq!(
        (&error["op_index"], &error["op"]),
        (&1.into(), &"export".into())
    );
    assert_eq!(error["saved"], true, "{error}");
    assert_eq!(json(&["info", &scene])["stats"]["objects"], 1);
}

#[test]
fn names_are_text_even_when_they_look_like_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    json(&["add", &scene, "cube", "--name", "Cube"]);
    for (before, after) in [("Cube", "2024"), ("2024", "2024.10"), ("2024.10", "true")] {
        let set = json(&["set", &scene, before, &format!("name={after}")]);
        assert_eq!(set["outcome"]["name"], after);
    }
    json(&["set", &scene, "true", "name=\"In quotes\""]);
    json(&["set", &scene, "@scene", "render.output.file_name=2024"]);
    let info = json(&["info", &scene]);
    assert_eq!(info["objects"][0]["name"], "In quotes");
    assert_eq!(info["render"]["output"]["file_name"], "2024");
    // A colour that is not one is an error, not a crash.
    let error = failure(&["material", &scene, "In quotes", "base_color=#12\u{20ac}4"]);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("Invalid hex color")
    );
}

#[test]
fn text_fields_keep_what_was_typed() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    let set = |target: &str, values: &[&str]| {
        let mut args = vec!["set", &scene, target];
        args.extend_from_slice(values);
        json(&args);
    };
    let info = || json(&["info", &scene]);
    for typed in ["2024.10", "1e3", "007", "1.0", "0x1F", "-0", "true"] {
        set(
            "@scene",
            &[
                &format!("render.output.file_name={typed}"),
                "render.exposure=1e0",
            ],
        );
        assert_eq!(info()["render"]["output"]["file_name"], typed);
        assert_eq!(info()["render"]["exposure"], 1.0);
    }
    set("@scene", &["render.output.file_name=\"2024.10\""]);
    assert_eq!(info()["render"]["output"]["file_name"], "2024.10");

    // The same goes for the values of a new object.
    json(&[
        "add",
        &scene,
        "part-box",
        "--name",
        "Box",
        "part.features.0.name=2.50",
        "material.roughness=2.50e-1",
    ]);
    let info = info();
    assert_eq!(info["objects"][0]["part"]["features"][0]["name"], "2.50");
    assert_eq!(info["materials"][0]["material"]["specular_roughness"], 0.25);
}

#[test]
fn import_names_the_object_it_made() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    // The import below gets id 7, which is also the first cube's name.
    json(&["add", &scene, "cube", "--name", "7"]);
    let obj = path(dir.path(), "tri.obj");
    std::fs::write(
        &obj,
        "mtllib gone.mtl\nusemtl Red\nv 0 0 0\nv 1 0 0\nv 0 1 0\nv 2 0 0\nf 1 2 3\nf 1 2 4\n",
    )
    .unwrap();
    let imported = json(&["import", &scene, &obj, "--name", "Triangle"]);
    let id = imported["imported"]["id"].as_u64().unwrap();
    assert_eq!(imported["imported"]["name"], "Triangle");
    let notes = imported["notes"].to_string();
    assert!(notes.contains("Left out 1 face "), "{notes}");
    assert!(notes.contains("gone.mtl"), "{notes}");
    let info = json(&["info", &scene]);
    let names: Vec<_> = info["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["id"].as_u64().unwrap(), o["name"].as_str().unwrap()))
        .collect();
    assert_eq!(names, [(4, "7"), (id, "Triangle")]);
    assert_eq!(id, 7, "the case this test is about");
}
