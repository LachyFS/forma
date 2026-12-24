//! End-to-end: run the `solid` binary on a temporary scene.
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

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
    assert!(error.starts_with("error: Pull 12.3 mm: "), "{error}");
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
