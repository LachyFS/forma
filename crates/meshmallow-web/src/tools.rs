//! The tools Meshmallow offers to in-browser agents through WebMCP, as plain
//! JSON in and JSON out. Nothing here touches the browser, so the tool
//! surface is tested natively; [`crate::webmcp`] registers these with
//! `document.modelContext`.
//!
//! The set is deliberately small for now. It will mirror the command-line
//! exec ops once they exist (`meshmallow-core/src/ops.rs`): each op becomes
//! one [`Tool`], and [`call`] dispatches to the op instead of a hand-written
//! handler. See `docs/WEBMCP.md`.
use meshmallow_core::Scene;
use serde_json::{Value, json};

/// One tool as agents see it.
#[derive(Clone, Copy, Debug)]
pub struct Tool {
    /// Unique, 1 to 128 characters of `[A-Za-z0-9_.-]` (WebMCP's rule).
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// The tool only reads state (WebMCP's `readOnlyHint`).
    pub read_only: bool,
    input_schema: fn() -> Value,
    output_schema: fn() -> Value,
}

impl Tool {
    /// JSON Schema for the tool's input object.
    pub fn input_schema(&self) -> Value {
        (self.input_schema)()
    }

    /// JSON Schema for the tool's result object.
    pub fn output_schema(&self) -> Value {
        (self.output_schema)()
    }

    /// The descriptor fields WebMCP's `registerTool` takes, without
    /// `execute` (which the browser layer adds).
    pub fn descriptor(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": self.input_schema(),
            "outputSchema": self.output_schema(),
            "annotations": { "readOnlyHint": self.read_only },
        })
    }
}

/// Every tool, in registration order.
pub const TOOLS: &[Tool] = &[
    Tool {
        name: "ping",
        title: "Ping Meshmallow",
        description: "Check that the Meshmallow page is running and answering tool calls. \
                      Echoes an optional message back.",
        read_only: true,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "message": {
                        "type": "string",
                        "description": "Text to echo back.",
                        "maxLength": 1000
                    }
                },
                "additionalProperties": false
            })
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "reply": { "type": "string" },
                    "echo": { "type": ["string", "null"] },
                    "app": { "type": "string" },
                    "version": { "type": "string" }
                },
                "required": ["ok", "reply", "app", "version"]
            })
        },
    },
    Tool {
        name: "get_scene_info",
        title: "Get scene information",
        description: "Describe the open Meshmallow scene: object, mesh, material and CAD \
                      part counts, and each object's id, name, kind and visibility. \
                      Parts report their feature count and whether their geometry is \
                      up to date. Coordinates are metres, right handed, +Y up.",
        read_only: true,
        input_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "include_objects": {
                        "type": "boolean",
                        "description": "List each object (default true).",
                        "default": true
                    }
                },
                "additionalProperties": false
            })
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "counts": { "type": "object" },
                    "objects": { "type": "array" },
                    "parts": { "type": "array" },
                    "bounds": { "type": ["object", "null"] }
                },
                "required": ["counts", "parts"]
            })
        },
    },
];

/// What tools can see of the running editor.
pub struct ToolContext<'a> {
    pub scene: &'a Scene,
}

/// A failed tool call, phrased for the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolError(pub String);

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

/// Run tool `name` on `input` (a JSON object, or null for none).
pub fn call(name: &str, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
    let input = match input {
        Value::Null => &Value::Object(Default::default()),
        Value::Object(_) => input,
        _ => return Err(ToolError("The tool input must be a JSON object".into())),
    };
    match name {
        "ping" => ping(input),
        "get_scene_info" => scene_info(input, context.scene),
        _ => Err(ToolError(format!("Unknown tool {name}"))),
    }
}

fn ping(input: &Value) -> Result<Value, ToolError> {
    let echo = match input.get("message") {
        None | Some(Value::Null) => None,
        Some(Value::String(message)) if message.chars().count() <= 1000 => Some(message.clone()),
        Some(Value::String(_)) => return Err(ToolError("message exceeds 1000 characters".into())),
        Some(_) => return Err(ToolError("message must be a string".into())),
    };
    Ok(json!({
        "ok": true,
        "reply": "pong",
        "echo": echo,
        "app": "meshmallow",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

fn scene_info(input: &Value, scene: &Scene) -> Result<Value, ToolError> {
    let include_objects = match input.get("include_objects") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(include)) => *include,
        Some(_) => return Err(ToolError("include_objects must be a boolean".into())),
    };
    let mut info = json!({
        "counts": {
            "objects": scene.objects.len(),
            "meshes": scene.meshes.len(),
            "materials": scene.materials.len(),
            "parts": scene.parts.len(),
            "collections": scene.collections.len(),
            "vertices": scene.meshes.iter().map(|data| data.mesh.positions.len()).sum::<usize>(),
            "faces": scene.meshes.iter().map(|data| data.mesh.faces.len()).sum::<usize>(),
        },
        "parts": scene.parts.iter().map(|part| {
            let evaluated = part.evaluated.as_ref().filter(|e| e.stamp == part.stamp);
            json!({
                "id": part.id,
                "name": part.name,
                "features": meshmallow_core::all_features(&part.features).count(),
                "up_to_date": evaluated.is_some(),
                "issues": evaluated.map(|e| e.issues.iter().map(|issue| {
                    json!({ "feature": issue.feature, "message": issue.message, "warning": issue.warning })
                }).collect::<Vec<_>>()).unwrap_or_default(),
            })
        }).collect::<Vec<_>>(),
        "bounds": bounds(scene),
    });
    if include_objects {
        info["objects"] = scene
            .objects
            .iter()
            .map(|object| {
                json!({
                    "id": object.id,
                    "name": object.name,
                    "kind": object.kind(),
                    "visible": object.visible,
                    "parent": object.parent,
                    "translation": object.transform.translation.to_array(),
                })
            })
            .collect();
    }
    Ok(info)
}

/// World-space bounds of the visible mesh geometry, parts included once
/// they are tessellated.
fn bounds(scene: &Scene) -> Value {
    let mut min = glam::Vec3::splat(f32::INFINITY);
    let mut max = glam::Vec3::splat(f32::NEG_INFINITY);
    for instance in scene.mesh_instances() {
        if !scene.is_effectively_visible(instance.id) {
            continue;
        }
        for &point in &instance.mesh.positions {
            let point = instance.world_transform.transform_point3(point);
            min = min.min(point);
            max = max.max(point);
        }
    }
    if min.cmple(max).all() {
        json!({ "min": min.to_array(), "max": max.to_array() })
    } else {
        Value::Null
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::studio;

    #[test]
    fn tool_names_follow_the_webmcp_rule_and_are_unique() {
        let mut names = std::collections::BTreeSet::new();
        for tool in TOOLS {
            assert!((1..=128).contains(&tool.name.len()));
            assert!(
                tool.name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
            );
            assert!(names.insert(tool.name), "{} is registered twice", tool.name);
            assert!(!tool.description.is_empty());
            let descriptor = tool.descriptor();
            assert_eq!(descriptor["inputSchema"]["type"], "object");
            assert_eq!(descriptor["annotations"]["readOnlyHint"], true);
        }
    }

    #[test]
    fn ping_echoes() {
        let scene = Scene::empty();
        let context = ToolContext { scene: &scene };
        let reply = call("ping", &json!({ "message": "hi" }), &context).unwrap();
        assert_eq!(reply["reply"], "pong");
        assert_eq!(reply["echo"], "hi");
        assert_eq!(
            call("ping", &Value::Null, &context).unwrap()["echo"],
            Value::Null
        );
        assert!(call("ping", &json!({ "message": 3 }), &context).is_err());
        assert!(call("ping", &json!([1]), &context).is_err());
        assert!(call("nope", &Value::Null, &context).is_err());
    }

    #[test]
    fn scene_info_describes_the_studio() {
        let scene = studio::studio_scene();
        let context = ToolContext { scene: &scene };
        let info = call("get_scene_info", &json!({}), &context).unwrap();
        assert_eq!(info["counts"]["objects"], scene.objects.len());
        assert_eq!(info["counts"]["parts"], 1);
        let part = &info["parts"][0];
        assert_eq!(part["name"], studio::HERO_PART);
        assert_eq!(part["up_to_date"], false, "no tessellation yet");
        assert!(part["features"].as_u64().unwrap() >= 5);
        let objects = info["objects"].as_array().unwrap();
        assert!(objects.iter().any(|o| o["kind"] == "part"));
        assert!(info["bounds"]["min"].is_array());
        let brief = call(
            "get_scene_info",
            &json!({ "include_objects": false }),
            &context,
        )
        .unwrap();
        assert!(brief.get("objects").is_none());
    }
}
