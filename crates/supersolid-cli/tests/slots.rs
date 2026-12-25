//! `solid slot` and the slot ops through `solid exec`, end to end.
use serde_json::Value;
use std::path::Path;
use std::process::Command;

/// Run with `--json`, require success and return the parsed result.
fn json(args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let output = Command::new(env!("CARGO_BIN_EXE_solid"))
        .args(&full)
        .output()
        .expect("solid runs");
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
fn slot_commands_add_assign_list_select_move_set_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene]);
    json(&["add", &scene, "cube", "--name", "Box"]);
    let added = json(&[
        "slot", "add", &scene, "Box", "--preset", "gold", "--name", "Trim",
    ]);
    assert_eq!(added["outcome"]["slot"], 1);
    json(&["slot", "assign", &scene, "Box", "1", "--faces", "0,2"]);
    let selected = json(&["slot", "select", &scene, "Box", "1"]);
    assert_eq!(selected["outcome"]["faces"], serde_json::json!([0, 2]));
    let listed = json(&["slot", "list", &scene, "Box"]);
    assert_eq!(listed["slots"][1]["material"], "Trim");
    assert_eq!(listed["slots"][1]["faces"], 2);
    assert_eq!(listed["slots"][0]["faces"], 4);

    json(&["slot", "move", &scene, "Box", "1", "0"]);
    let listed = json(&["slot", "list", &scene, "Box"]);
    assert_eq!(listed["slots"][0]["material"], "Trim");
    assert_eq!(listed["slots"][0]["faces"], 2);

    json(&["slot", "set", &scene, "Box", "1", "Trim"]);
    json(&["material", &scene, "Box", "--slot", "0", "roughness=0.3"]);
    json(&["slot", "remove", &scene, "Box", "1"]);
    let info = json(&["info", &scene]);
    let materials = &info["objects"][0]["materials"];
    assert_eq!(materials, &serde_json::json!(["Trim"]));

    // The same ops through exec.
    let script = path(dir.path(), "ops.json");
    std::fs::write(
        &script,
        r#"[
          {"op": "add_material_slot", "target": "Box", "preset": "copper"},
          {"op": "assign_material_slot", "target": "Box", "slot": 1, "all": true},
          {"op": "select_material_slot", "target": "Box", "slot": 1}
        ]"#,
    )
    .unwrap();
    let ran = json(&["exec", &scene, &script]);
    let text = ran.to_string();
    assert!(text.contains("6 faces to slot 1"), "{text}");
    let listed = json(&["slot", "list", &scene, "Box"]);
    assert_eq!(listed["slots"][1]["faces"], 6);
}

#[test]
fn blender_script_carries_every_slot_and_each_triangles_slot() {
    let dir = tempfile::tempdir().unwrap();
    let scene = path(dir.path(), "scene.supersolid");
    json(&["new", &scene, "--template", "empty"]);
    json(&["add", &scene, "cube", "--name", "Box"]);
    let script = path(dir.path(), "scene.py");
    json(&["blender", &scene, "-o", &script]);
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(
        text.contains(r#"\"slotted\":false"#),
        "one slot needs no indices"
    );

    json(&["slot", "add", &scene, "Box", "--preset", "gold"]);
    json(&["slot", "assign", &scene, "Box", "1", "--faces", "3"]);
    let result = json(&["blender", &scene, "-o", &script]);
    assert_eq!(result["blender"]["materials"], 2);
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(text.contains(r#"\"slotted\":true"#));
    assert!(text.contains(r#"\"materials\":[0,1]"#));
}
