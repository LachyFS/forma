//! The tools Supersolid offers to in-browser agents through WebMCP, as plain
//! JSON in and JSON out. Nothing here touches the browser or GPUI: the
//! Studio is reached through [`ToolHost`], so the whole surface is tested
//! natively against a plain scene, and [`crate::webmcp`] registers the same
//! table with `document.modelContext`.
//!
//! There are four groups:
//!
//! - **Scene ops**, one tool per op of `supersolid_core::ops` (`add`, `set`,
//!   `remove`, `duplicate`, `rename`, `parent`, `material`, `view`). The
//!   input is the op's JSON without its `op` tag, exactly as in
//!   `solid exec`, and the input schema is generated from the op's type.
//!   Keyframe ops (`insert_keyframe`, `set_frame`...), geometry node ops (`add_geometry_nodes`, `add_node`, `link_nodes`...)
//!   and material slot ops (`add_material_slot`, `assign_material_slot`...)
//!   follow the same rule; `assign_material_slot` without faces uses the
//!   Edit mode face selection and `select_material_slot` selects faces.
//! - **Reads**: `get_scene_info`, `get_object`, `list_materials`,
//!   `get_selection`, `get_node_graph`, `list_node_kinds` and
//!   `render_viewport_png` (answered by the browser layer, because it waits
//!   for the GPU).
//! - **Actions**: `select`, `set_mode`, `undo`, `redo`, `frame_all`,
//!   `set_view`, `run_batch`, `new_scene`, `load_scene_json`,
//!   `save_scene_json`, and `import_gltf` and `export_gltf`, which carry
//!   glTF 2.0 files as base64.
//! - `ping`, to check the page answers.
//!
//! Every edit is one undo step in the Studio and redraws the viewport.
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use supersolid_core::ops::{
    self, AddGeometryNodesOp, AddMaterialSlotOp, AddNodeOp, AddOp, AssignMaterialSlotOp,
    DeleteKeyframeOp, DuplicateOp, ExposeInputOp, InsertKeyframeOp, LinkNodesOp, MaterialOp,
    MoveMaterialSlotOp, Op, Outcome, ParentOp, RemoveMaterialSlotOp, RemoveNodeOp, RemoveOp,
    RenameOp, SelectMaterialSlotOp, SetFrameOp, SetFrameRangeOp, SetInterpolationOp,
    SetModifierInputOp, SetNodeOp, SetOp, SetSlotMaterialOp, UnlinkNodesOp, ViewOp,
};
use supersolid_core::{GltfExportOptions, Scene};

/// How a tool affects the Studio, which sets its WebMCP annotations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Reads state only (`readOnlyHint`).
    Read,
    /// Changes the scene or the editor's state, undoably.
    Edit,
    /// Replaces the whole document (`consequentialHint`); still one undo step.
    Replace,
}

/// One tool as agents see it.
#[derive(Clone, Copy, Debug)]
pub struct Tool {
    /// Unique, 1 to 128 characters of `[A-Za-z0-9_.-]` (WebMCP's rule).
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub effect: Effect,
    /// The result carries text from the scene, such as object names or the
    /// status line, which may come from an imported file
    /// (`untrustedContentHint`).
    pub untrusted_output: bool,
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

    pub fn read_only(&self) -> bool {
        self.effect == Effect::Read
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
            "annotations": {
                "readOnlyHint": self.read_only(),
                "consequentialHint": self.effect == Effect::Replace,
                "untrustedContentHint": self.untrusted_output,
            },
        })
    }
}

/// Find a tool by name.
pub fn tool(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.name == name)
}

// ------------------------------------------------------------- schemas

/// A schemars schema made self-contained: every `$ref` into `$defs` is
/// replaced by the definition, and `$schema`/`$defs` are dropped, so agents
/// that do not resolve references still see every field.
fn inline_schema(mut schema: Value) -> Value {
    let defs = schema
        .as_object_mut()
        .and_then(|map| map.remove("$defs"))
        .unwrap_or(Value::Null);
    if let Some(map) = schema.as_object_mut() {
        map.remove("$schema");
    }
    fn resolve(value: &mut Value, defs: &Value, depth: usize) {
        match value {
            Value::Object(map) => {
                if let Some(Value::String(reference)) = map.get("$ref").cloned()
                    && let Some(name) = reference.strip_prefix("#/$defs/")
                    && let Some(Value::Object(definition)) = defs.get(name)
                    && depth < 16
                {
                    map.remove("$ref");
                    for (key, value) in definition {
                        map.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
                for child in map.values_mut() {
                    resolve(child, defs, depth + 1);
                }
            }
            Value::Array(items) => {
                for item in items {
                    resolve(item, defs, depth + 1);
                }
            }
            _ => {}
        }
    }
    resolve(&mut schema, &defs, 0);
    schema
}

fn schema_of<T: schemars::JsonSchema>() -> Value {
    let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap_or_default();
    let mut schema = inline_schema(schema);
    if let Some(map) = schema.as_object_mut() {
        // The tool's own description says this better; titles are type names.
        map.remove("title");
    }
    schema
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn empty_input() -> Value {
    object(json!({}), &[])
}

fn outcome_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "op": { "type": "string" },
            "id": { "type": "integer", "description": "The object created or edited." },
            "name": { "type": "string" },
            "changed": { "type": "array", "items": { "type": "string" } },
            "notes": { "type": "array", "items": { "type": "string" } },
            "slot": { "type": "integer", "description": "The material slot a slot op used." },
            "faces": { "type": "array", "items": { "type": "integer" },
                "description": "Faces a slot op assigned or selected." }
        },
        "required": ["op"]
    })
}

fn slot_selection_output() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" },
            "object": { "type": "string" },
            "slot": { "type": "integer" },
            "faces": { "type": "array", "items": { "type": "integer" } },
            "notes": { "type": "array", "items": { "type": "string" } },
            "selection": selection_schema(),
        },
        "required": ["ok", "faces"]
    })
}

fn op_output() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" },
            "outcome": outcome_schema(),
            "selection": selection_schema(),
        },
        "required": ["ok", "outcome"]
    })
}

fn selection_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "active": { "type": ["object", "null"], "properties": {
                "id": { "type": "integer" }, "name": { "type": "string" }, "kind": { "type": "string" } } },
            "objects": { "type": "array", "items": { "type": "object" } },
            "mode": { "enum": ["object", "face", "edge", "vertex"] },
            "components": { "type": "integer", "description": "Selected faces, edges or vertices in an edit mode." }
        },
        "required": ["objects", "mode"]
    })
}

fn ok_output() -> Value {
    json!({
        "type": "object",
        "properties": { "ok": { "type": "boolean" }, "status": { "type": "string" } },
        "required": ["ok"]
    })
}

const TARGET: &str = "An object's exact name, or its id as `#12`.";

// --------------------------------------------------------------- table

/// Every tool, in registration order.
pub const TOOLS: &[Tool] = &[
    // Scene ops, shared with `solid exec`.
    Tool {
        name: "add",
        title: "Add an object",
        description: "Add a mesh primitive, CAD part, light, camera or empty to the open scene. \
            kind: cube, sphere, cylinder, torus, plane, cone, part-box, part-cylinder, \
            part-sphere, light, camera, empty. `at` is a world position in metres (+Y up), \
            `rotate` XYZ degrees, `size` the bounding size in metres (one number fits the \
            largest side), `preset` a material preset (see list_materials), `look_at` aims \
            lights and cameras, and `values` sets dotted fields afterwards like the set tool. \
            The new object becomes the selection. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<AddOp>,
        output_schema: op_output,
    },
    Tool {
        name: "set",
        title: "Set fields",
        description: "Write dotted fields on an object, or on `@scene` for world.*, render.* \
            and view.*. Object sections: name, visible, render_visible (false leaves the object \
            out of Rendered and image renders while the viewport still draws it), selectable, \
            transform (rotation_deg takes degrees), material (the first material), light, \
            camera, empty, part. render.output.* holds the image folder, file_name, format \
            (png8, png16, jpeg) and jpeg_quality. Colors \
            are linear RGB arrays or `#rrggbb` sRGB strings. Unknown fields are rejected with \
            the list of known ones. Example: {\"target\": \"Torus\", \"values\": \
            {\"transform.translation.y\": 1.2, \"material.roughness\": 0.2}}. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SetOp>,
        output_schema: op_output,
    },
    Tool {
        name: "remove",
        title: "Remove an object",
        description: "Delete an object. Children keep their world placement unless `children` \
            is true. Unused mesh, material and part data are purged. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<RemoveOp>,
        output_schema: op_output,
    },
    Tool {
        name: "duplicate",
        title: "Duplicate an object",
        description: "Copy an object. A normal copy owns its mesh, material and part data; \
            `linked` shares them. `at` sets the copy's local translation (default: offset by \
            0.4 m in X and Z). The copy becomes the selection. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<DuplicateOp>,
        output_schema: op_output,
    },
    Tool {
        name: "rename",
        title: "Rename an object",
        description: "Give an object a new, unique name. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<RenameOp>,
        output_schema: op_output,
    },
    Tool {
        name: "parent",
        title: "Parent an object",
        description: "Parent `target` under `parent`, or clear its parent with null. The world \
            placement is kept unless keep_transform is false. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<ParentOp>,
        output_schema: op_output,
    },
    Tool {
        name: "material",
        title: "Edit a material",
        description: "Edit an object's material (slot 0, or `slot`): apply a preset (gold, \
            copper, steel, glass, plastic and more; see list_materials), then `values` with keys \
            relative to the material such as roughness, metallic, base_color, emission or the \
            OpenPBR fields. A shared material changes for every user unless single_user is \
            true. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<MaterialOp>,
        output_schema: op_output,
    },
    Tool {
        name: "view",
        title: "Move the view camera",
        description: "Move the viewport camera: fov (degrees), orthographic, from/to (world \
            points), yaw/pitch (degrees around the target), then frame to fit visible geometry \
            or `objects`. The camera is part of the document, so this is one undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<ViewOp>,
        output_schema: op_output,
    },
    // Animation ops, shared with `solid key` and `solid exec`.
    Tool {
        name: "insert_keyframe",
        title: "Insert keyframes",
        description: "Key an object at `frame` (the current frame by default). `paths` keys \
            the values it has now (location, rotation, scale, transform, visible, \
            transform.rotation.z, material.base_color, light.energy, \
            camera.focal_length_mm); `values` first sets values like the set tool, then keys \
            them. With neither, location, rotation and scale are keyed. Keys are smooth \
            unless `ease` (smooth, linear, constant, ease-in, ease-out, ease-in-out, back, \
            bounce, elastic) or `interpolation`, `easing` and `handles` say otherwise. \
            One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<InsertKeyframeOp>,
        output_schema: op_output,
    },
    Tool {
        name: "delete_keyframe",
        title: "Delete keyframes",
        description: "Delete an object's keys at `frame` (the current frame by default), or \
            every key on its channels with `all`. `paths` limits the channels. Values stay \
            where they are. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<DeleteKeyframeOp>,
        output_schema: op_output,
    },
    Tool {
        name: "set_frame",
        title: "Go to a frame",
        description: "Move the playhead to `frame`. Every animated value is evaluated there, \
            so reads, edits and renders see the scene at that frame. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SetFrameOp>,
        output_schema: op_output,
    },
    Tool {
        name: "set_frame_range",
        title: "Set the frame range",
        description: "Set the playback `start` and `end` frames and the frame rate `fps` \
            (defaults 1 to 120 at 24 fps). One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SetFrameRangeOp>,
        output_schema: op_output,
    },
    Tool {
        name: "set_interpolation",
        title: "Change key interpolation",
        description: "Change how an object's existing keys interpolate: give `ease`, or any \
            of `interpolation`, `easing` and `handles`. `paths` limits the channels and \
            `frames` the keys (all by default). One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SetInterpolationOp>,
        output_schema: op_output,
    },
    // Geometry node ops, shared with `solid nodes` and `solid exec`.
    Tool {
        name: "add_geometry_nodes",
        title: "Add geometry nodes",
        description: "Add a Geometry Nodes modifier to a mesh object. `preset`: passthrough \
            (Group Input to Group Output, the default) or scatter_on_surface (small ico spheres \
            scattered over the surface with random size and rotation, exposing Density, Seed \
            and Size). The outcome notes list exposed inputs and the evaluated size. Then build \
            the graph with add_node, link_nodes and set_node, and inspect it with \
            get_node_graph. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<AddGeometryNodesOp>,
        output_schema: op_output,
    },
    Tool {
        name: "add_node",
        title: "Add a geometry node",
        description: "Add a node to an object's Geometry Nodes modifier (the last one unless \
            `modifier` names it). `kind` is a type id from list_node_kinds: uv_sphere, \
            ico_sphere, mesh_cube, grid, transform_geometry, join_geometry, set_position, \
            distribute_points_on_faces, instance_on_points, realize_instances, math, \
            random_value, noise_texture, object_info, set_material and more. `settings` pick \
            options ({\"operation\": \"multiply\"}, {\"object\": \"Rock\"}, {\"material\": \"Red\"}, \
            which adds a slot for Red when the object has none); `values` set unlinked inputs \
            by socket name ({\"radius\": 0.2}, vectors as [x, y, z]). Rotations are XYZ degrees \
            and +Y is up. The node gets a unique name to address it by. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<AddNodeOp>,
        output_schema: op_output,
    },
    Tool {
        name: "remove_node",
        title: "Remove a geometry node",
        description: "Remove a node (by name or `#id`) and its links from a Geometry Nodes \
            modifier. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<RemoveNodeOp>,
        output_schema: op_output,
    },
    Tool {
        name: "link_nodes",
        title: "Link geometry nodes",
        description: "Link an output of node `from` to an input of node `to`. Without `output` \
            the first output that fits is used, without `input` the first free input that \
            accepts it. Geometry links only to geometry; numbers, vectors and booleans convert \
            freely. A link replaces the input's old link, except Join Geometry's `geometry`, \
            which takes many. The outcome notes report the evaluated result or the node that \
            failed. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<LinkNodesOp>,
        output_schema: op_output,
    },
    Tool {
        name: "unlink_nodes",
        title: "Unlink geometry nodes",
        description: "Remove the links into `input` of node `to`, or only the one from node \
            `from`. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<UnlinkNodesOp>,
        output_schema: op_output,
    },
    Tool {
        name: "set_node",
        title: "Set geometry node inputs",
        description: "Change a node: `values` set unlinked inputs by socket name, `settings` \
            change options (setting keys are also accepted in values), `name` renames it and \
            `at` moves it on the canvas. Field inputs such as Position read their implicit \
            value and take links instead of values. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SetNodeOp>,
        output_schema: op_output,
    },
    Tool {
        name: "expose_input",
        title: "Expose a node input",
        description: "Expose a node input as a field on the modifier (a group input): \
            it is linked from the Group Input node, shown on the modifier row in the editor and \
            set with set_modifier_input. `name` defaults to the input's label. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<ExposeInputOp>,
        output_schema: op_output,
    },
    Tool {
        name: "set_modifier_input",
        title: "Set modifier inputs",
        description: "Set a Geometry Nodes modifier's exposed inputs by name, for example \
            {\"values\": {\"Density\": 25, \"Seed\": 3}}. Values are clamped to each input's \
            range. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SetModifierInputOp>,
        output_schema: op_output,
    },
    // Material slot ops, shared with `solid slot` and `solid exec`.
    Tool {
        name: "add_material_slot",
        title: "Add a material slot",
        description: "Add a material slot after the object's last one. `material` reuses an \
            existing material by name; otherwise a new material is made from `preset` (see \
            list_materials) or the default, named `name`. Faces keep their slots; assign some \
            with assign_material_slot. Objects sharing the mesh get the slot too. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<AddMaterialSlotOp>,
        output_schema: op_output,
    },
    Tool {
        name: "remove_material_slot",
        title: "Remove a material slot",
        description: "Remove slot `slot` (numbered from 0). Its faces fall back to the slot \
            above and later slots move up one, as in Blender. An object keeps at least one \
            slot; the material stays in the scene. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<RemoveMaterialSlotOp>,
        output_schema: op_output,
    },
    Tool {
        name: "move_material_slot",
        title: "Move a material slot",
        description: "Move slot `slot` to position `to`. Faces keep their materials. One undo \
            step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<MoveMaterialSlotOp>,
        output_schema: op_output,
    },
    Tool {
        name: "set_slot_material",
        title: "Set a slot's material",
        description: "Put an existing material (`material`, by name) or a new one from \
            `preset` in slot `slot` of this object. Edit the material's fields with the \
            material tool and its `slot`. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SetSlotMaterialOp>,
        output_schema: op_output,
    },
    Tool {
        name: "assign_material_slot",
        title: "Assign faces to a slot",
        description: "Assign faces of a mesh object to slot `slot`: `faces` (indices), `all`, \
            or with neither the faces selected in Edit mode (see select_material_slot and \
            get_selection). The viewport shows each face with its slot's material. One undo \
            step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<AssignMaterialSlotOp>,
        output_schema: op_output,
    },
    Tool {
        name: "select_material_slot",
        title: "Select a slot's faces",
        description: "Select the faces that use slot `slot`: the object enters face Edit mode \
            with exactly those faces selected, and the result lists them. The scene does not \
            change.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: schema_of::<SelectMaterialSlotOp>,
        output_schema: slot_selection_output,
    },
    // Reads.
    Tool {
        name: "get_scene_info",
        title: "Get scene information",
        description: "Describe the open scene as `solid info --json` does: statistics, \
            bounds, the view camera, world and render settings, the object hierarchy, every \
            object (id, name, kind, transform, world position, materials, light, camera, CAD \
            part features and issues) and every material. Also the project name, undo and \
            redo availability, the selection and the viewport's state. Coordinates are \
            metres, right handed, +Y up.",
        effect: Effect::Read,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({
                    "include_objects": {
                        "type": "boolean",
                        "description": "Include objects, hierarchy and materials (default true).",
                        "default": true
                    }
                }),
                &[],
            )
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "object" },
                    "stats": { "type": "object" },
                    "bounds": { "type": ["object", "null"] },
                    "view": { "type": "object" },
                    "world": { "type": "object" },
                    "render": { "type": "object" },
                    "hierarchy": { "type": "array" },
                    "objects": { "type": "array" },
                    "materials": { "type": "array" },
                    "selection": selection_schema(),
                    "viewport": { "type": "object" }
                },
                "required": ["stats", "view", "project"]
            })
        },
    },
    Tool {
        name: "get_object",
        title: "Get an object",
        description: "Everything about one object: its info as in get_scene_info, its full \
            transform, its materials' fields, its light or camera data and, for a CAD part, \
            the feature history.",
        effect: Effect::Read,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({ "target": { "type": "string", "description": TARGET } }),
                &["target"],
            )
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "info": { "type": "object" },
                    "transform": { "type": "object" },
                    "materials": { "type": "array" },
                    "data": { "type": "object" }
                },
                "required": ["info"]
            })
        },
    },
    Tool {
        name: "list_materials",
        title: "List materials and presets",
        description: "The scene's materials (id, name, the objects using them, every field) \
            and the built-in presets the add and material tools accept.",
        effect: Effect::Read,
        untrusted_output: true,
        input_schema: empty_input,
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "materials": { "type": "array" },
                    "presets": { "type": "array" }
                },
                "required": ["materials", "presets"]
            })
        },
    },
    Tool {
        name: "get_selection",
        title: "Get the selection",
        description: "The selected objects (ids, names, kinds), the active one, and whether \
            the editor is in Object mode or a face, edge or vertex edit mode.",
        effect: Effect::Read,
        untrusted_output: true,
        input_schema: empty_input,
        output_schema: selection_schema,
    },
    Tool {
        name: "get_node_graph",
        title: "Get a geometry node graph",
        description: "An object's Geometry Nodes modifier (the last one unless `modifier` \
            names it): exposed inputs, every node with its settings, inputs (values, implicit \
            fields and links) and outputs, the links as `From:output -> To:input`, and the \
            evaluation result or the error naming the node that failed.",
        effect: Effect::Read,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({
                    "target": { "type": "string", "description": TARGET },
                    "modifier": { "type": "string", "description": "Modifier name (default: the last Geometry Nodes modifier)." }
                }),
                &["target"],
            )
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "object": { "type": "string" },
                    "modifier": { "type": "string" },
                    "enabled": { "type": "boolean" },
                    "inputs": { "type": "array" },
                    "nodes": { "type": "array" },
                    "links": { "type": "array", "items": { "type": "string" } },
                    "error": { "type": "string" },
                    "result": { "type": "object" }
                },
                "required": ["object", "modifier", "nodes", "links"]
            })
        },
    },
    Tool {
        name: "list_node_kinds",
        title: "List geometry node types",
        description: "Every geometry node type add_node accepts: id, label, category, settings \
            with their choices, inputs (snake_case names, types, defaults, implicit fields) and \
            outputs. `kind` limits the answer to one type.",
        effect: Effect::Read,
        untrusted_output: false,
        input_schema: || {
            object(
                json!({ "kind": { "type": "string", "description": "One node type id, e.g. instance_on_points." } }),
                &[],
            )
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": { "kinds": { "type": "array" } },
                "required": ["kinds"]
            })
        },
    },
    Tool {
        name: "render_viewport_png",
        title: "Capture the viewport",
        description: "A PNG of the viewport as a data URL (data:image/png;base64,...), scaled \
            to at most max_size pixels on its longer side. Waits until the current view is \
            drawn; in Rendered mode, until `samples` samples have accumulated (at most the \
            scene's sample target) or timeout_ms passes. Switch shading with set_view first. \
            Look at the image before saying an edit looks right.",
        effect: Effect::Read,
        untrusted_output: false,
        input_schema: || {
            object(
                json!({
                    "max_size": {
                        "type": "integer", "minimum": 64, "maximum": MAX_IMAGE_SIZE,
                        "default": DEFAULT_IMAGE_SIZE,
                        "description": "Longest side of the returned image, in pixels."
                    },
                    "samples": {
                        "type": "integer", "minimum": 1, "maximum": 4096,
                        "description": "Rendered mode: wait for this many samples (default: the scene's target)."
                    },
                    "timeout_ms": {
                        "type": "integer", "minimum": 0, "maximum": 120000,
                        "default": DEFAULT_TIMEOUT_MS,
                        "description": "Give up waiting after this long and return what is drawn."
                    }
                }),
                &[],
            )
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "image": { "type": "string", "description": "data:image/png;base64,..." },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "mode": { "type": "string" },
                    "samples": { "type": "integer" },
                    "settled": { "type": "boolean", "description": "The view finished drawing before the timeout." },
                    "bytes": { "type": "integer" }
                },
                "required": ["image", "width", "height", "mode", "settled"]
            })
        },
    },
    // Editor actions.
    Tool {
        name: "select",
        title: "Select objects",
        description: "Select objects by name or `#id` (an empty list clears the selection). \
            `active` picks which one the inspector shows; by default the last. Selection is \
            not an undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({
                    "targets": { "type": "array", "items": { "type": "string" }, "description": TARGET },
                    "active": { "type": "string", "description": TARGET }
                }),
                &["targets"],
            )
        },
        output_schema: selection_schema,
    },
    Tool {
        name: "set_mode",
        title: "Set the editing mode",
        description: "Switch between Object mode and Edit mode (face, edge or vertex \
            selection on the active mesh). `edit` means face mode. Edit modes need an \
            editable mesh selected; CAD parts are edited through their features.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({ "mode": { "enum": ["object", "edit", "face", "edge", "vertex"] } }),
                &["mode"],
            )
        },
        output_schema: selection_schema,
    },
    Tool {
        name: "undo",
        title: "Undo",
        description: "Undo the last edit, the user's or an agent's.",
        effect: Effect::Edit,
        untrusted_output: false,
        input_schema: empty_input,
        output_schema: history_output,
    },
    Tool {
        name: "redo",
        title: "Redo",
        description: "Redo the last undone edit.",
        effect: Effect::Edit,
        untrusted_output: false,
        input_schema: empty_input,
        output_schema: history_output,
    },
    Tool {
        name: "frame_all",
        title: "Frame all",
        description: "Fit the viewport to every visible object, keeping the view direction.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: empty_input,
        output_schema: ok_output,
    },
    Tool {
        name: "set_view",
        title: "Set the view and shading",
        description: "Change how the viewport looks: a fixed view (front, back, left, right, \
            top, bottom, or perspective for the default orbit), the projection, and the \
            shading mode: wireframe, solid, material_preview (image-based lighting) or \
            rendered (progressive path tracing on the GPU). Shading is session state, not an \
            undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({
                    "view": { "enum": ["front", "back", "left", "right", "top", "bottom", "perspective"] },
                    "projection": { "enum": ["perspective", "orthographic"] },
                    "shading": { "enum": ["wireframe", "solid", "material_preview", "rendered"] }
                }),
                &[],
            )
        },
        output_schema: ok_output,
    },
    Tool {
        name: "run_batch",
        title: "Run a batch of ops",
        description: "Apply a list of scene ops in order as one transaction and one undo step, \
            exactly like `solid exec`: every op must succeed or nothing changes, and the \
            error names the failing op (op_index). Each op is {\"op\": NAME, ...the fields of \
            the tool NAME}. NAME is add, set, remove, duplicate, rename, parent, material, view, \
            insert_keyframe, delete_keyframe, set_frame, set_frame_range, set_interpolation, \
            add_geometry_nodes, add_node, remove_node, link_nodes, unlink_nodes, set_node, \
            expose_input, set_modifier_input, add_material_slot, remove_material_slot, \
            move_material_slot, set_slot_material, assign_material_slot or \
            select_material_slot. With dry_run the ops are checked against a copy and nothing \
            changes.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: || {
            let mut op = schema_of::<Op>();
            if let Some(map) = op.as_object_mut() {
                map.remove("description");
            }
            object(
                json!({
                    "ops": { "type": "array", "items": op, "minItems": 1, "maxItems": MAX_BATCH },
                    "dry_run": { "type": "boolean", "default": false }
                }),
                &["ops"],
            )
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "dry_run": { "type": "boolean" },
                    "outcomes": { "type": "array", "items": outcome_schema() },
                    "selection": selection_schema()
                },
                "required": ["ok", "outcomes"]
            })
        },
    },
    Tool {
        name: "new_scene",
        title: "New scene",
        description: "Replace the open scene with the startup studio scene (default) or an \
            empty one. The project becomes Untitled. One undo step, so undo brings the \
            previous scene back.",
        effect: Effect::Replace,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({ "template": { "enum": ["studio", "empty"], "default": "studio" } }),
                &[],
            )
        },
        output_schema: ok_output,
    },
    Tool {
        name: "load_scene_json",
        title: "Load a scene document",
        description: "Replace the open scene with a .supersolid document: the JSON object that \
            save_scene_json returns or a .supersolid file contains (or that JSON as a string). It \
            is validated first; an invalid document changes nothing. Notes list what had to be \
            removed to make it valid. One undo step.",
        effect: Effect::Replace,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({
                    "scene": {
                        "type": ["object", "string"],
                        "description": "A .supersolid document: {\"format\": \"supersolid\", \"version\": N, \"scene\": {...}}."
                    },
                    "name": { "type": "string", "description": "Project name to show (default Untitled)." }
                }),
                &["scene"],
            )
        },
        output_schema: || {
            let mut schema = ok_output();
            schema["properties"]["notes"] =
                json!({ "type": "array", "items": { "type": "string" } });
            schema
        },
    },
    Tool {
        name: "save_scene_json",
        title: "Save the scene as JSON",
        description: "The open scene as a .supersolid document (JSON), as Save writes it, \
            including mesh data and CAD part caches. Nothing is written to disk.",
        effect: Effect::Read,
        untrusted_output: true,
        input_schema: empty_input,
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "bytes": { "type": "integer" },
                    "scene": { "type": "object" }
                },
                "required": ["name", "bytes", "scene"]
            })
        },
    },
    Tool {
        name: "import_gltf",
        title: "Import a glTF file",
        description: "Add a glTF 2.0 file to the open scene, as File > Import glTF does: \
            objects with their hierarchy, meshes, PBR materials and textures, cameras, lights \
            and transform animation. Pass the file as base64 in data (a .glb, or a .gltf whose \
            buffers and images are data: URIs; a data: URL works too) or a .gltf document as \
            gltf. Unsupported features are skipped and listed in notes; files the document \
            references by URI cannot be read here. The new objects are selected and the view \
            is framed on them. One undo step.",
        effect: Effect::Edit,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({
                    "data": {
                        "type": "string",
                        "description": "The .glb or .gltf file as base64, or as a base64 data: URL."
                    },
                    "gltf": {
                        "type": ["object", "string"],
                        "description": "A .gltf JSON document (or its text) with embedded data, instead of data."
                    },
                    "name": {
                        "type": "string",
                        "description": "The file name, which names the import when the file has no names (default model.glb or model.gltf)."
                    }
                }),
                &[],
            )
        },
        output_schema: || {
            let count = json!({ "type": "integer", "minimum": 0 });
            let ids = json!({ "type": "array", "items": { "type": "integer" } });
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "objects": ids,
                    "roots": ids,
                    "meshes": count,
                    "lights": count,
                    "cameras": count,
                    "animated": count,
                    "textures": count,
                    "textures_skipped": count,
                    "notes": { "type": "array", "items": { "type": "string" } },
                    "selection": selection_schema(),
                    "status": { "type": "string" }
                },
                "required": ["ok", "objects", "roots", "notes"]
            })
        },
    },
    Tool {
        name: "export_gltf",
        title: "Export glTF",
        description: "The visible scene as a glTF 2.0 file, as File > Export glTF writes it: \
            meshes with modifiers applied, CAD parts as their tessellation, the hierarchy, \
            materials as metallic-roughness PBR with KHR extensions, cameras, lights and \
            keyframe animation. A binary .glb by default, or a .gltf with embedded data. The \
            file comes back as base64 in data; nothing is written to disk.",
        effect: Effect::Read,
        untrusted_output: true,
        input_schema: || {
            object(
                json!({
                    "format": { "enum": ["glb", "gltf"], "default": "glb" },
                    "ids": {
                        "type": "array",
                        "items": { "type": "integer", "minimum": 0 },
                        "description": "Export only these objects (default: every visible object)."
                    },
                    "animation": {
                        "type": "boolean",
                        "default": true,
                        "description": "Include keyframe animation."
                    }
                }),
                &[],
            )
        },
        output_schema: || {
            json!({
                "type": "object",
                "properties": {
                    "format": { "enum": ["glb", "gltf"] },
                    "mime_type": { "type": "string" },
                    "bytes": { "type": "integer" },
                    "data": { "type": "string", "description": "The file as base64." },
                    "objects": { "type": "array", "items": { "type": "string" } },
                    "notes": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["format", "mime_type", "bytes", "data", "objects", "notes"]
            })
        },
    },
    Tool {
        name: "ping",
        title: "Ping Supersolid",
        description: "Check that the Supersolid page is running and answering tool calls. \
            Echoes an optional message back.",
        effect: Effect::Read,
        untrusted_output: false,
        input_schema: || {
            object(
                json!({
                    "message": { "type": "string", "description": "Text to echo back.", "maxLength": 1000 }
                }),
                &[],
            )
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
];

fn history_output() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" },
            "changed": { "type": "boolean", "description": "Something was undone or redone." },
            "can_undo": { "type": "boolean" },
            "can_redo": { "type": "boolean" }
        },
        "required": ["ok", "changed"]
    })
}

/// Longest side `render_viewport_png` returns, and its default.
pub const MAX_IMAGE_SIZE: u32 = 2048;
pub const DEFAULT_IMAGE_SIZE: u32 = 1024;
pub const DEFAULT_TIMEOUT_MS: u32 = 20_000;
/// Ops in one `run_batch`.
pub const MAX_BATCH: usize = 1000;
/// Largest scene `load_scene_json` takes, as JSON text.
pub const MAX_SCENE_BYTES: usize = 64 * 1024 * 1024;
/// Largest glTF file `import_gltf` takes and `export_gltf` returns, before
/// base64.
pub const MAX_GLTF_BYTES: usize = 64 * 1024 * 1024;

// ----------------------------------------------------------------- host

/// The selection, as the host reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    pub active: Option<u64>,
    pub objects: Vec<u64>,
    /// object, face, edge or vertex.
    pub mode: &'static str,
    pub components: usize,
}

/// The editor's mode for `set_mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Object,
    Face,
    Edge,
    Vertex,
}

/// A fixed view for `set_view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
    Perspective,
}

/// A viewport shading mode for `set_view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shading {
    Wireframe,
    Solid,
    MaterialPreview,
    Rendered,
}

/// What the tools need from the running editor. The browser implements it
/// over the real Studio; tests over a plain scene.
pub trait ToolHost {
    fn read_scene(&mut self, read: &mut dyn FnMut(&Scene)) -> Result<(), String>;
    /// Apply ops as one transaction and one undo step.
    fn apply(&mut self, ops: &[Op]) -> Result<Vec<Outcome>, String>;
    /// Check ops against a copy of the scene.
    fn dry_run(&mut self, ops: &[Op]) -> Result<Vec<Outcome>, String>;
    fn selection(&mut self) -> Result<Selection, String>;
    fn select(&mut self, ids: &[u64], active: Option<u64>) -> Result<Selection, String>;
    fn set_mode(&mut self, mode: Mode) -> Result<Selection, String>;
    /// Faces of `object` selected in Edit mode (empty when it is not the
    /// object being edited).
    fn selected_faces(&mut self, _object: u64) -> Result<Vec<usize>, String> {
        Err("This host has no Edit mode selection".into())
    }
    /// Make `object` active, enter face Edit mode and select exactly `faces`.
    fn select_faces(&mut self, _object: u64, _faces: &[usize]) -> Result<Selection, String> {
        Err("This host cannot select faces".into())
    }
    /// Whether anything changed.
    fn undo(&mut self) -> Result<bool, String>;
    fn redo(&mut self) -> Result<bool, String>;
    /// (can undo, can redo).
    fn history(&mut self) -> Result<(bool, bool), String>;
    fn frame_all(&mut self) -> Result<(), String>;
    fn set_view(
        &mut self,
        view: Option<View>,
        orthographic: Option<bool>,
        shading: Option<Shading>,
    ) -> Result<(), String>;
    fn new_scene(&mut self, empty: bool) -> Result<(), String>;
    /// Returns what had to be repaired in the document.
    fn load_scene(&mut self, bytes: &[u8], name: Option<&str>) -> Result<Vec<String>, String>;
    /// Replace the scene with an edited copy of it (one a file was imported
    /// into) as one undo step, select `selected` and show `status`. The
    /// project keeps its name.
    fn commit(&mut self, scene: Scene, selected: &[u64], status: &str) -> Result<(), String>;
    /// The project name and the scene as a `.supersolid` document.
    fn save_scene(&mut self) -> Result<(String, Vec<u8>), String>;
    fn project_name(&mut self) -> Result<String, String>;
    /// The status line.
    fn status(&mut self) -> Result<String, String>;
    /// The viewport's state for `get_scene_info` (mode, samples, device).
    fn viewport(&mut self) -> Result<Value, String>;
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

impl From<String> for ToolError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

type Answer = Result<Value, ToolError>;

/// The input as an object (null for none).
fn input_object(input: &Value) -> Result<Map<String, Value>, ToolError> {
    match input {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map.clone()),
        _ => Err(ToolError("The tool input must be a JSON object".into())),
    }
}

fn parse<T: DeserializeOwned>(tool: &str, input: &Value) -> Result<T, ToolError> {
    let input = Value::Object(input_object(input)?);
    serde_json::from_value(input)
        .map_err(|error| ToolError(format!("Invalid {tool} input: {error}")))
}

/// Run tool `name` on `input` (a JSON object, or null for none).
/// `render_viewport_png` waits for the GPU, so the browser layer answers it.
pub fn call(host: &mut dyn ToolHost, name: &str, input: &Value) -> Answer {
    match name {
        "add" => op(host, Op::Add(parse(name, input)?)),
        "set" => op(host, Op::Set(parse(name, input)?)),
        "remove" => op(host, Op::Remove(parse(name, input)?)),
        "duplicate" => op(host, Op::Duplicate(parse(name, input)?)),
        "rename" => op(host, Op::Rename(parse(name, input)?)),
        "parent" => op(host, Op::Parent(parse(name, input)?)),
        "material" => op(host, Op::Material(parse(name, input)?)),
        "view" => op(host, Op::View(parse(name, input)?)),
        "insert_keyframe" => op(host, Op::InsertKeyframe(parse(name, input)?)),
        "delete_keyframe" => op(host, Op::DeleteKeyframe(parse(name, input)?)),
        "set_frame" => op(host, Op::SetFrame(parse(name, input)?)),
        "set_frame_range" => op(host, Op::SetFrameRange(parse(name, input)?)),
        "set_interpolation" => op(host, Op::SetInterpolation(parse(name, input)?)),
        "add_geometry_nodes" => op(host, Op::AddGeometryNodes(parse(name, input)?)),
        "add_node" => op(host, Op::AddNode(parse(name, input)?)),
        "remove_node" => op(host, Op::RemoveNode(parse(name, input)?)),
        "link_nodes" => op(host, Op::LinkNodes(parse(name, input)?)),
        "unlink_nodes" => op(host, Op::UnlinkNodes(parse(name, input)?)),
        "set_node" => op(host, Op::SetNode(parse(name, input)?)),
        "expose_input" => op(host, Op::ExposeInput(parse(name, input)?)),
        "set_modifier_input" => op(host, Op::SetModifierInput(parse(name, input)?)),
        "add_material_slot" => op(host, Op::AddMaterialSlot(parse(name, input)?)),
        "remove_material_slot" => op(host, Op::RemoveMaterialSlot(parse(name, input)?)),
        "move_material_slot" => op(host, Op::MoveMaterialSlot(parse(name, input)?)),
        "set_slot_material" => op(host, Op::SetSlotMaterial(parse(name, input)?)),
        "assign_material_slot" => assign_material_slot(host, input),
        "select_material_slot" => select_material_slot(host, input),
        "get_node_graph" => get_node_graph(host, input),
        "list_node_kinds" => list_node_kinds(input),
        "get_scene_info" => scene_info(host, input),
        "get_object" => get_object(host, input),
        "list_materials" => list_materials(host, input),
        "get_selection" => {
            input_object(input)?;
            selection_json(host)
        }
        "select" => select(host, input),
        "set_mode" => set_mode(host, input),
        "undo" | "redo" => {
            input_object(input)?;
            let changed = if name == "undo" {
                host.undo()?
            } else {
                host.redo()?
            };
            let (can_undo, can_redo) = host.history()?;
            Ok(
                json!({ "ok": true, "changed": changed, "can_undo": can_undo, "can_redo": can_redo }),
            )
        }
        "frame_all" => {
            input_object(input)?;
            host.frame_all()?;
            Ok(json!({ "ok": true, "status": host.status()? }))
        }
        "set_view" => set_view(host, input),
        "run_batch" => run_batch(host, input),
        "new_scene" => new_scene(host, input),
        "load_scene_json" => load_scene_json(host, input),
        "save_scene_json" => save_scene_json(host, input),
        "import_gltf" => import_gltf(host, input),
        "export_gltf" => export_gltf(host, input),
        "ping" => ping(input),
        "render_viewport_png" => Err(ToolError(
            "render_viewport_png is answered by the browser layer".into(),
        )),
        _ => Err(ToolError(format!("Unknown tool {name}"))),
    }
}

fn op(host: &mut dyn ToolHost, op: Op) -> Answer {
    let mut outcomes = host.apply(std::slice::from_ref(&op))?;
    let outcome = outcomes.pop().unwrap_or_default();
    Ok(json!({
        "ok": true,
        "outcome": outcome,
        "selection": selection_json(host)?,
    }))
}

/// `assign_material_slot`: without `faces` or `all`, the Edit mode face
/// selection of the target.
fn assign_material_slot(host: &mut dyn ToolHost, input: &Value) -> Answer {
    let mut assign: AssignMaterialSlotOp = parse("assign_material_slot", input)?;
    if assign.faces.is_empty() && !assign.all {
        let id = with_scene(host, |scene| {
            ops::resolve(scene, &assign.target).map_err(|error| ToolError(format!("{error:#}")))
        })??;
        assign.faces = host.selected_faces(id)?;
        if assign.faces.is_empty() {
            return Err(ToolError(format!(
                "No faces of `{}` are selected · give `faces`, `all`, or select faces in \
                 Edit mode first (select_material_slot or set_mode)",
                assign.target
            )));
        }
    }
    op(host, Op::AssignMaterialSlot(assign))
}

/// `select_material_slot`: list the slot's faces, then select them.
fn select_material_slot(host: &mut dyn ToolHost, input: &Value) -> Answer {
    let wanted: SelectMaterialSlotOp = parse("select_material_slot", input)?;
    let mut outcomes = host.dry_run(&[Op::SelectMaterialSlot(wanted)])?;
    let outcome = outcomes.pop().unwrap_or_default();
    let id = outcome
        .id
        .ok_or_else(|| ToolError("The slot's object was not found".into()))?;
    host.select_faces(id, &outcome.faces)?;
    Ok(json!({
        "ok": true,
        "object": outcome.name,
        "slot": outcome.slot,
        "faces": outcome.faces,
        "notes": outcome.notes,
        "selection": selection_json(host)?,
    }))
}

fn run_batch(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Batch {
        ops: Vec<Op>,
        #[serde(default)]
        dry_run: bool,
    }
    let batch: Batch = parse("run_batch", input)?;
    if batch.ops.is_empty() {
        return Err(ToolError("ops is empty".into()));
    }
    if batch.ops.len() > MAX_BATCH {
        return Err(ToolError(format!("A batch takes at most {MAX_BATCH} ops")));
    }
    let outcomes = if batch.dry_run {
        host.dry_run(&batch.ops)?
    } else {
        host.apply(&batch.ops)?
    };
    Ok(json!({
        "ok": true,
        "dry_run": batch.dry_run,
        "outcomes": outcomes,
        "selection": selection_json(host)?,
    }))
}

fn with_scene<R>(host: &mut dyn ToolHost, read: impl FnOnce(&Scene) -> R) -> Result<R, ToolError> {
    let mut read = Some(read);
    let mut result = None;
    host.read_scene(&mut |scene| {
        if let Some(read) = read.take() {
            result = Some(read(scene));
        }
    })?;
    result.ok_or_else(|| ToolError("The scene could not be read".into()))
}

fn scene_info(host: &mut dyn ToolHost, input: &Value) -> Answer {
    let input = input_object(input)?;
    let include_objects = match input.get("include_objects") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(include)) => *include,
        Some(_) => return Err(ToolError("include_objects must be a boolean".into())),
    };
    if let Some(key) = input.keys().find(|key| *key != "include_objects") {
        return Err(ToolError(format!("Unknown field `{key}`")));
    }
    let mut info = with_scene(host, |scene| {
        serde_json::to_value(ops::info(scene)).unwrap_or_default()
    })?;
    if let Some(map) = info.as_object_mut() {
        if !include_objects {
            map.remove("objects");
            map.remove("hierarchy");
            map.remove("materials");
        }
        let (can_undo, can_redo) = host.history()?;
        map.insert(
            "project".into(),
            json!({
                "name": host.project_name()?,
                "can_undo": can_undo,
                "can_redo": can_redo,
                "status": host.status()?,
            }),
        );
        map.insert("selection".into(), selection_json(host)?);
        map.insert("viewport".into(), host.viewport()?);
    }
    Ok(info)
}

fn get_object(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        target: String,
    }
    let Input { target } = parse("get_object", input)?;
    with_scene(host, |scene| -> Answer {
        let id = ops::resolve(scene, &target).map_err(|error| ToolError(format!("{error:#}")))?;
        let object = scene.object(id).expect("resolved");
        let info = ops::info(scene)
            .objects
            .into_iter()
            .find(|info| info.id == id)
            .map(|info| serde_json::to_value(info).unwrap_or_default())
            .unwrap_or_default();
        let materials: Vec<Value> = object
            .data
            .material_ids()
            .iter()
            .filter_map(|material| scene.material(*material))
            .map(|data| {
                json!({
                    "id": data.id,
                    "name": data.name,
                    "users": scene.material_users(data.id),
                    "material": ops::material_summary(&data.material),
                })
            })
            .collect();
        let data = match scene.object_part(id) {
            Some(part) => json!({ "part": serde_json::to_value(part).unwrap_or_default() }),
            None => {
                let mut data = serde_json::to_value(&object.data).unwrap_or_default();
                // Mesh payloads are references; geometry is summarized in info.
                if let Some(map) = data.as_object_mut() {
                    map.remove("mesh");
                }
                data
            }
        };
        Ok(json!({
            "info": info,
            "transform": serde_json::to_value(object.transform).unwrap_or_default(),
            "materials": materials,
            "data": data,
        }))
    })?
}

fn get_node_graph(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        target: String,
        #[serde(default)]
        modifier: Option<String>,
    }
    let Input { target, modifier } = parse("get_node_graph", input)?;
    with_scene(host, |scene| -> Answer {
        let graph = ops::node_graph(scene, &target, modifier.as_deref())
            .map_err(|error| ToolError(format!("{error:#}")))?;
        Ok(serde_json::to_value(graph).unwrap_or_default())
    })?
}

fn list_node_kinds(input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        kind: Option<String>,
    }
    let Input { kind } = parse("list_node_kinds", input)?;
    let kinds: Vec<_> = ops::node_kinds()
        .into_iter()
        .filter(|k| kind.as_deref().is_none_or(|id| k.id == id))
        .collect();
    if kinds.is_empty() {
        return Err(ToolError(format!(
            "Unknown node kind `{}`",
            kind.unwrap_or_default()
        )));
    }
    Ok(json!({ "kinds": kinds }))
}

fn list_materials(host: &mut dyn ToolHost, input: &Value) -> Answer {
    input_object(input)?;
    let materials = with_scene(host, |scene| ops::info(scene).materials)?;
    Ok(json!({
        "materials": materials,
        "presets": ops::material_presets(),
    }))
}

fn selection_json(host: &mut dyn ToolHost) -> Answer {
    let selection = host.selection()?;
    with_scene(host, |scene| {
        let describe = |id: u64| {
            scene
                .object(id)
                .map(|object| json!({ "id": id, "name": object.name, "kind": object.kind() }))
        };
        json!({
            "active": selection.active.and_then(describe),
            "objects": selection.objects.iter().filter_map(|id| describe(*id)).collect::<Vec<_>>(),
            "mode": selection.mode,
            "components": selection.components,
        })
    })
}

fn select(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        targets: Vec<String>,
        #[serde(default)]
        active: Option<String>,
    }
    let Input { targets, active } = parse("select", input)?;
    let (ids, active) = with_scene(host, |scene| -> Result<_, ToolError> {
        let resolve = |target: &String| {
            ops::resolve(scene, target).map_err(|error| ToolError(format!("{error:#}")))
        };
        let ids = targets.iter().map(resolve).collect::<Result<Vec<_>, _>>()?;
        let active = active.as_ref().map(resolve).transpose()?;
        Ok((ids, active))
    })??;
    host.select(&ids, active)?;
    selection_json(host)
}

fn set_mode(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        mode: String,
    }
    let Input { mode } = parse("set_mode", input)?;
    let mode = match mode.as_str() {
        "object" => Mode::Object,
        "edit" | "face" => Mode::Face,
        "edge" => Mode::Edge,
        "vertex" => Mode::Vertex,
        other => {
            return Err(ToolError(format!(
                "Unknown mode `{other}` · use object, edit, face, edge or vertex"
            )));
        }
    };
    host.set_mode(mode)?;
    selection_json(host)
}

fn set_view(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        view: Option<String>,
        #[serde(default)]
        projection: Option<String>,
        #[serde(default)]
        shading: Option<String>,
    }
    let input: Input = parse("set_view", input)?;
    let view = input
        .view
        .as_deref()
        .map(|view| {
            Ok(match view {
                "front" => View::Front,
                "back" => View::Back,
                "left" => View::Left,
                "right" => View::Right,
                "top" => View::Top,
                "bottom" => View::Bottom,
                "perspective" => View::Perspective,
                other => {
                    return Err(ToolError(format!(
                        "Unknown view `{other}` · use front, back, left, right, top, bottom or perspective"
                    )));
                }
            })
        })
        .transpose()?;
    let orthographic = input
        .projection
        .as_deref()
        .map(|projection| match projection {
            "perspective" => Ok(false),
            "orthographic" => Ok(true),
            other => Err(ToolError(format!(
                "Unknown projection `{other}` · use perspective or orthographic"
            ))),
        })
        .transpose()?;
    let shading = input
        .shading
        .as_deref()
        .map(|shading| {
            Ok(match shading {
                "wireframe" => Shading::Wireframe,
                "solid" => Shading::Solid,
                "material_preview" | "preview" | "material" => Shading::MaterialPreview,
                "rendered" => Shading::Rendered,
                other => {
                    return Err(ToolError(format!(
                        "Unknown shading `{other}` · use wireframe, solid, material_preview or rendered"
                    )));
                }
            })
        })
        .transpose()?;
    if view.is_none() && orthographic.is_none() && shading.is_none() {
        return Err(ToolError(
            "Give at least one of view, projection or shading".into(),
        ));
    }
    host.set_view(view, orthographic, shading)?;
    Ok(json!({ "ok": true, "status": host.status()? }))
}

fn new_scene(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        template: Option<String>,
    }
    let Input { template } = parse("new_scene", input)?;
    let empty = match template.as_deref() {
        None | Some("studio") => false,
        Some("empty") => true,
        Some(other) => {
            return Err(ToolError(format!(
                "Unknown template `{other}` · use studio or empty"
            )));
        }
    };
    host.new_scene(empty)?;
    Ok(json!({ "ok": true, "status": host.status()? }))
}

fn load_scene_json(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        scene: Value,
        #[serde(default)]
        name: Option<String>,
    }
    let Input { scene, name } = parse("load_scene_json", input)?;
    let bytes = match scene {
        Value::String(text) => text.into_bytes(),
        Value::Object(_) => serde_json::to_vec(&scene).unwrap_or_default(),
        _ => {
            return Err(ToolError(
                "scene must be a .supersolid document object or its JSON text".into(),
            ));
        }
    };
    if bytes.len() > MAX_SCENE_BYTES {
        return Err(ToolError(format!(
            "The scene is larger than {} MiB",
            MAX_SCENE_BYTES / (1024 * 1024)
        )));
    }
    let notes = host.load_scene(&bytes, name.as_deref())?;
    let mut answer = json!({ "ok": true, "status": host.status()? });
    if !notes.is_empty() {
        answer["notes"] = json!(notes);
    }
    Ok(answer)
}

fn save_scene_json(host: &mut dyn ToolHost, input: &Value) -> Answer {
    input_object(input)?;
    let (name, bytes) = host.save_scene()?;
    let scene: Value = serde_json::from_slice(&bytes)
        .map_err(|error| ToolError(format!("The scene did not serialize: {error}")))?;
    Ok(json!({ "name": name, "bytes": bytes.len(), "scene": scene }))
}

fn import_gltf(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        data: Option<String>,
        #[serde(default)]
        gltf: Option<Value>,
        #[serde(default)]
        name: Option<String>,
    }
    let Input { data, gltf, name } = parse("import_gltf", input)?;
    let bytes = match (data, gltf) {
        (Some(data), None) => decode_base64(&data)?,
        (None, Some(Value::String(text))) => text.into_bytes(),
        (None, Some(document @ Value::Object(_))) => {
            serde_json::to_vec(&document).unwrap_or_default()
        }
        (None, Some(_)) => {
            return Err(ToolError(
                "gltf must be a .gltf document object or its JSON text".into(),
            ));
        }
        (Some(_), Some(_)) => {
            return Err(ToolError(
                "Pass the file in data or in gltf, not both".into(),
            ));
        }
        (None, None) => {
            return Err(ToolError(
                "Pass the file as base64 in data, or a .gltf document in gltf".into(),
            ));
        }
    };
    if bytes.len() > MAX_GLTF_BYTES {
        return Err(too_large("The file"));
    }
    let name = name.unwrap_or_else(|| {
        if bytes.starts_with(b"glTF") {
            "model.glb".into()
        } else {
            "model.gltf".into()
        }
    });
    let mut current = None;
    host.read_scene(&mut |scene| current = Some(scene.clone()))?;
    let mut scene = current.ok_or_else(|| ToolError("The scene is not available".into()))?;
    let report = scene
        .import_gltf_bytes(&name, &bytes)
        .map_err(|error| ToolError(format!("Could not import {name}: {error:#}")))?;
    if let Some((center, radius)) = scene.bounds_of(&report.objects) {
        scene.camera.frame(center, radius);
    }
    host.commit(scene, &report.roots, &format!("Agent · imported {name}"))?;
    let mut output = serde_json::to_value(&report).unwrap_or_default();
    output["ok"] = json!(true);
    output["selection"] = selection_json(host)?;
    output["status"] = json!(host.status()?);
    Ok(output)
}

fn export_gltf(host: &mut dyn ToolHost, input: &Value) -> Answer {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        format: Option<String>,
        #[serde(default)]
        ids: Option<Vec<u64>>,
        #[serde(default)]
        animation: Option<bool>,
    }
    let Input {
        format,
        ids,
        animation,
    } = parse("export_gltf", input)?;
    let binary = match format.as_deref() {
        None | Some("glb") => true,
        Some("gltf") => false,
        Some(other) => {
            return Err(ToolError(format!(
                "Unknown format `{other}` · use glb or gltf"
            )));
        }
    };
    let options = GltfExportOptions {
        binary,
        selection: ids.map(|ids| ids.into_iter().collect()),
        animation: animation.unwrap_or(true),
    };
    let mut result = None;
    host.read_scene(&mut |scene| {
        let missing = options
            .selection
            .iter()
            .flatten()
            .find(|id| scene.object(**id).is_none());
        result = Some(match missing {
            Some(id) => Err(ToolError(format!("There is no object #{id}"))),
            None => scene
                .export_gltf_bytes(&options)
                .map_err(|error| ToolError(format!("{error:#}"))),
        });
    })?;
    let export = result.ok_or_else(|| ToolError("The scene is not available".into()))??;
    if export.bytes.len() > MAX_GLTF_BYTES {
        return Err(too_large("The glTF file"));
    }
    let (format, mime_type) = if binary {
        ("glb", "model/gltf-binary")
    } else {
        ("gltf", "model/gltf+json")
    };
    Ok(json!({
        "format": format,
        "mime_type": mime_type,
        "bytes": export.bytes.len(),
        "data": BASE64.encode(&export.bytes),
        "objects": export.objects,
        "notes": export.notes,
    }))
}

fn too_large(what: &str) -> ToolError {
    ToolError(format!(
        "{what} is larger than {} MiB; use File > Import or Export glTF for big files",
        MAX_GLTF_BYTES / (1024 * 1024)
    ))
}

/// Bytes from base64 text or a base64 `data:` URL, ignoring whitespace.
fn decode_base64(data: &str) -> Result<Vec<u8>, ToolError> {
    let data = data.trim();
    let encoded = match data.strip_prefix("data:") {
        Some(url) => match url.split_once(',') {
            Some((header, encoded)) if header.ends_with(";base64") => encoded,
            _ => return Err(ToolError("data: URLs must be base64 encoded".into())),
        },
        None => data,
    };
    if encoded.len() / 4 * 3 > MAX_GLTF_BYTES + 3 {
        return Err(too_large("The file"));
    }
    let compact: Vec<u8> = encoded
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    BASE64
        .decode(compact)
        .map_err(|error| ToolError(format!("data is not valid base64: {error}")))
}

fn ping(input: &Value) -> Answer {
    let echo = match input_object(input)?.get("message") {
        None | Some(Value::Null) => None,
        Some(Value::String(message)) if message.chars().count() <= 1000 => Some(message.clone()),
        Some(Value::String(_)) => return Err(ToolError("message exceeds 1000 characters".into())),
        Some(_) => return Err(ToolError("message must be a string".into())),
    };
    Ok(json!({
        "ok": true,
        "reply": "pong",
        "echo": echo,
        "app": "supersolid",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// `render_viewport_png`'s input, checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderRequest {
    pub max_size: u32,
    pub samples: Option<u32>,
    pub timeout_ms: u32,
}

pub fn render_request(input: &Value) -> Result<RenderRequest, ToolError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(default)]
        max_size: Option<u32>,
        #[serde(default)]
        samples: Option<u32>,
        #[serde(default)]
        timeout_ms: Option<u32>,
    }
    let input: Input = parse("render_viewport_png", input)?;
    Ok(RenderRequest {
        max_size: input
            .max_size
            .unwrap_or(DEFAULT_IMAGE_SIZE)
            .clamp(64, MAX_IMAGE_SIZE),
        samples: input.samples.map(|samples| samples.clamp(1, 4096)),
        timeout_ms: input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).min(120_000),
    })
}

// ------------------------------------------------------------- the log

/// One line for an agent log: the input without bulky values.
pub fn summarize_input(input: &Value) -> String {
    fn shrink(value: &Value, depth: usize) -> Value {
        match value {
            Value::String(text) if text.len() > 48 => {
                Value::String(format!("{}… ({} chars)", truncate(text, 40), text.len()))
            }
            Value::Array(items) if depth > 2 || items.len() > 8 => {
                Value::String(format!("[{} items]", items.len()))
            }
            Value::Array(items) => {
                Value::Array(items.iter().map(|v| shrink(v, depth + 1)).collect())
            }
            Value::Object(map) if depth > 2 => Value::String(format!("{{{} fields}}", map.len())),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), shrink(value, depth + 1)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    match input {
        Value::Null => String::new(),
        Value::Object(map) if map.is_empty() => String::new(),
        _ => truncate(&shrink(input, 0).to_string(), 240),
    }
}

/// One line for an agent log: what a result said.
pub fn summarize_output(tool: &str, output: &Value) -> String {
    let text = match tool {
        "render_viewport_png" => format!(
            "{}×{} PNG, {} · {} samples",
            output["width"],
            output["height"],
            output["mode"].as_str().unwrap_or("?"),
            output["samples"]
        ),
        "save_scene_json" => format!("{} bytes", output["bytes"]),
        "import_gltf" => format!(
            "{} objects{}",
            output["objects"].as_array().map_or(0, Vec::len),
            match output["notes"].as_array().map_or(0, Vec::len) {
                0 => String::new(),
                1 => " · 1 note".into(),
                notes => format!(" · {notes} notes"),
            }
        ),
        "export_gltf" => format!(
            "{} bytes of {}",
            output["bytes"],
            output["format"].as_str().unwrap_or("glTF")
        ),
        "get_scene_info" => format!("{} objects", output["stats"]["objects"]),
        "run_batch" => format!(
            "{} ops{}",
            output["outcomes"].as_array().map_or(0, Vec::len),
            if output["dry_run"] == true {
                " (dry run)"
            } else {
                ""
            }
        ),
        _ => match output.get("outcome") {
            Some(outcome) => {
                let name = outcome["name"].as_str().unwrap_or_default();
                match outcome["id"].as_u64() {
                    Some(id) => format!("{} {name} #{id}", outcome["op"].as_str().unwrap_or(tool)),
                    None => outcome["op"].as_str().unwrap_or(tool).to_owned(),
                }
            }
            None => output
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| summarize_input(output)),
        },
    };
    truncate(&text, 240)
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        let mut cut: String = text.chars().take(limit).collect();
        cut.push('…');
        cut
    }
}

// --------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::{History, studio};

    /// A host over a plain scene with the Studio's undo model.
    struct SceneHost {
        scene: Scene,
        history: History,
        selection: Selection,
        shading: Option<Shading>,
        name: String,
        /// Edit mode faces: (object, faces).
        faces: Option<(u64, Vec<usize>)>,
    }

    impl SceneHost {
        fn new(scene: Scene) -> Self {
            Self {
                scene,
                history: History::default(),
                selection: Selection {
                    mode: "object",
                    ..Default::default()
                },
                shading: None,
                name: "Studio study".into(),
                faces: None,
            }
        }
    }

    impl ToolHost for SceneHost {
        fn read_scene(&mut self, read: &mut dyn FnMut(&Scene)) -> Result<(), String> {
            read(&self.scene);
            Ok(())
        }
        fn apply(&mut self, ops: &[Op]) -> Result<Vec<Outcome>, String> {
            let mut staged = self.scene.clone();
            let outcomes = ops::apply_batch(&mut staged, ops).map_err(|e| e.to_string())?;
            self.history.checkpoint(&self.scene);
            self.scene = staged;
            if let Some(id) = outcomes.iter().rev().find_map(|outcome| outcome.id)
                && matches!(ops.last(), Some(Op::Add(_)))
            {
                self.selection.active = Some(id);
                self.selection.objects = vec![id];
            }
            Ok(outcomes)
        }
        fn dry_run(&mut self, ops: &[Op]) -> Result<Vec<Outcome>, String> {
            let mut staged = self.scene.clone();
            ops::apply_batch(&mut staged, ops).map_err(|e| e.to_string())
        }
        fn selection(&mut self) -> Result<Selection, String> {
            Ok(self.selection.clone())
        }
        fn selected_faces(&mut self, object: u64) -> Result<Vec<usize>, String> {
            Ok(match &self.faces {
                Some((id, faces)) if *id == object => faces.clone(),
                _ => Vec::new(),
            })
        }
        fn select_faces(&mut self, object: u64, faces: &[usize]) -> Result<Selection, String> {
            self.selection.objects = vec![object];
            self.selection.active = Some(object);
            self.selection.mode = "face";
            self.selection.components = faces.len();
            self.faces = Some((object, faces.to_vec()));
            Ok(self.selection.clone())
        }
        fn select(&mut self, ids: &[u64], active: Option<u64>) -> Result<Selection, String> {
            self.selection.objects = ids.to_vec();
            self.selection.active = active.or(ids.last().copied());
            Ok(self.selection.clone())
        }
        fn set_mode(&mut self, mode: Mode) -> Result<Selection, String> {
            self.selection.mode = match mode {
                Mode::Object => "object",
                Mode::Face => "face",
                Mode::Edge => "edge",
                Mode::Vertex => "vertex",
            };
            Ok(self.selection.clone())
        }
        fn undo(&mut self) -> Result<bool, String> {
            Ok(self.history.undo(&mut self.scene))
        }
        fn redo(&mut self) -> Result<bool, String> {
            Ok(self.history.redo(&mut self.scene))
        }
        fn history(&mut self) -> Result<(bool, bool), String> {
            Ok((self.history.can_undo(), self.history.can_redo()))
        }
        fn frame_all(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn set_view(
            &mut self,
            _: Option<View>,
            _: Option<bool>,
            shading: Option<Shading>,
        ) -> Result<(), String> {
            self.shading = shading.or(self.shading);
            Ok(())
        }
        fn new_scene(&mut self, empty: bool) -> Result<(), String> {
            self.history.checkpoint(&self.scene);
            self.scene = if empty {
                Scene::empty()
            } else {
                studio::studio_scene()
            };
            Ok(())
        }
        fn load_scene(&mut self, bytes: &[u8], name: Option<&str>) -> Result<Vec<String>, String> {
            let (scene, notes) =
                Scene::from_bytes_with_notes(bytes).map_err(|e| format!("{e:#}"))?;
            self.history.checkpoint(&self.scene);
            self.scene = scene;
            self.name = name.unwrap_or("Untitled").into();
            Ok(notes)
        }
        fn commit(&mut self, scene: Scene, selected: &[u64], _: &str) -> Result<(), String> {
            scene.validate().map_err(|e| format!("{e:#}"))?;
            self.history.checkpoint(&self.scene);
            self.scene = scene;
            self.selection.objects = selected.to_vec();
            self.selection.active = selected.first().copied();
            Ok(())
        }
        fn save_scene(&mut self) -> Result<(String, Vec<u8>), String> {
            Ok((
                self.name.clone(),
                self.scene.to_bytes().map_err(|e| e.to_string())?,
            ))
        }
        fn project_name(&mut self) -> Result<String, String> {
            Ok(self.name.clone())
        }
        fn status(&mut self) -> Result<String, String> {
            Ok("Ready".into())
        }
        fn viewport(&mut self) -> Result<Value, String> {
            Ok(json!({ "mode": "material_preview" }))
        }
    }

    fn studio_host() -> SceneHost {
        SceneHost::new(studio::studio_scene())
    }

    #[test]
    fn tools_follow_the_webmcp_rules_and_cover_every_op() {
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
            assert_eq!(descriptor["inputSchema"]["type"], "object", "{}", tool.name);
            assert_eq!(
                descriptor["outputSchema"]["type"], "object",
                "{}",
                tool.name
            );
            let text = descriptor.to_string();
            assert!(
                !text.contains("$ref"),
                "{} has an unresolved $ref",
                tool.name
            );
            assert!(!text.contains("$defs"), "{}", tool.name);
        }
        for op in ops::OP_NAMES {
            assert!(names.contains(op), "no tool for op {op}");
        }
        for name in [
            "get_scene_info",
            "get_object",
            "list_materials",
            "get_selection",
            "render_viewport_png",
            "select",
            "set_mode",
            "undo",
            "redo",
            "frame_all",
            "set_view",
            "run_batch",
            "new_scene",
            "load_scene_json",
            "save_scene_json",
            "import_gltf",
            "export_gltf",
        ] {
            assert!(names.contains(name), "{name} is missing");
        }
    }

    #[test]
    fn annotations_say_what_each_tool_does() {
        let read_only: Vec<_> = TOOLS
            .iter()
            .filter(|tool| tool.read_only())
            .map(|tool| tool.name)
            .collect();
        assert_eq!(
            read_only,
            [
                "get_scene_info",
                "get_object",
                "list_materials",
                "get_selection",
                "get_node_graph",
                "list_node_kinds",
                "render_viewport_png",
                "save_scene_json",
                "export_gltf",
                "ping"
            ]
        );
        assert_eq!(
            tool("new_scene").unwrap().descriptor()["annotations"]["consequentialHint"],
            true
        );
        assert_eq!(
            tool("add").unwrap().descriptor()["annotations"]["readOnlyHint"],
            false
        );
        // The add schema comes from the op's type: kinds are enumerated.
        let add = tool("add").unwrap().input_schema();
        assert!(add["properties"]["kind"].to_string().contains("part-box"));
        assert_eq!(add["additionalProperties"], false);
        let batch = tool("run_batch").unwrap().input_schema();
        assert!(
            batch["properties"]["ops"]["items"]
                .to_string()
                .contains("\"material\"")
        );
    }

    #[test]
    fn results_with_scene_text_are_marked_untrusted() {
        for tool in TOOLS {
            let schema = tool.output_schema();
            let fields = schema["properties"].as_object().unwrap();
            // Names, outcomes with names, and a status line that quotes them.
            let scene_text = ["selection", "outcome", "outcomes", "objects", "status"]
                .iter()
                .any(|field| fields.contains_key(*field));
            assert!(
                !scene_text || tool.untrusted_output,
                "{} returns scene text without the hint",
                tool.name
            );
        }
        for name in ["undo", "redo", "ping", "list_node_kinds"] {
            assert!(!tool(name).unwrap().untrusted_output, "{name}");
        }
    }

    #[test]
    fn the_batch_description_names_every_op() {
        let text = tool("run_batch").unwrap().description;
        let words: Vec<&str> = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .collect();
        for op in ops::OP_NAMES {
            assert!(words.contains(&op), "run_batch does not mention {op}");
        }
    }

    /// The first two columns of the tool table in `text`: the tools a row
    /// names, and what it says about them.
    fn documented_tools(text: &str) -> Vec<(&str, &str)> {
        let table = text
            .split("| Tool |")
            .nth(1)
            .expect("a table of tools")
            .split("\n\n")
            .next()
            .unwrap();
        table
            .lines()
            .skip(2)
            .flat_map(|row| {
                let mut cells = row.split('|').skip(1);
                let (names, kind) = (cells.next().unwrap(), cells.next().unwrap().trim());
                names
                    .split('`')
                    .skip(1)
                    .step_by(2)
                    .map(move |name| (name, kind))
            })
            .collect()
    }

    #[test]
    fn the_docs_list_every_tool_as_it_is() {
        let listed = |rows: &[(&str, &str)]| {
            let mut names: Vec<String> = rows.iter().map(|row| row.0.to_owned()).collect();
            names.sort();
            names
        };
        let mut names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        names.sort_unstable();

        let rows = documented_tools(include_str!("../../../docs/WEBMCP.md"));
        assert_eq!(listed(&rows), names, "docs/WEBMCP.md");
        for (name, annotations) in rows {
            let tool = tool(name).unwrap();
            let mut expected = Vec::new();
            if tool.read_only() {
                expected.push("read-only");
            }
            if tool.effect == Effect::Replace {
                expected.push("consequential");
            }
            if tool.untrusted_output {
                expected.push("untrusted");
            }
            assert_eq!(annotations, expected.join(", "), "{name} in docs/WEBMCP.md");
        }

        let rows = documented_tools(include_str!("../../../skills/supersolid-web/SKILL.md"));
        assert_eq!(listed(&rows), names, "skills/supersolid-web/SKILL.md");
        for (name, kind) in rows {
            let expected: &[&str] = match tool(name).unwrap().effect {
                Effect::Read => &["read"],
                Effect::Edit => &["edit", "action"],
                Effect::Replace => &["replace"],
            };
            assert!(
                expected.contains(&kind),
                "{name} is not `{kind}` in SKILL.md"
            );
        }
    }

    #[test]
    fn op_tools_edit_the_scene_as_one_undo_step_each() {
        let mut host = studio_host();
        let objects = host.scene.objects.len();
        let added = call(
            &mut host,
            "add",
            &json!({ "kind": "sphere", "name": "Ball", "at": [0, 1, 0], "size": 0.5, "preset": "gold" }),
        )
        .unwrap();
        assert_eq!(added["outcome"]["name"], "Ball");
        assert_eq!(added["selection"]["active"]["name"], "Ball");
        assert_eq!(host.scene.objects.len(), objects + 1);
        call(
            &mut host,
            "material",
            &json!({ "target": "Ball", "preset": "copper" }),
        )
        .unwrap();
        let info = call(&mut host, "get_object", &json!({ "target": "Ball" })).unwrap();
        assert_eq!(info["info"]["kind"], "mesh");
        assert!(
            info["materials"][0]["material"]["base_metalness"]
                .as_f64()
                .unwrap()
                > 0.5
        );
        // A bad op changes nothing.
        let error = call(
            &mut host,
            "set",
            &json!({ "target": "Ball", "values": { "material.nope": 1 } }),
        )
        .unwrap_err();
        assert!(error.0.contains("nope"), "{error}");
        assert!(call(&mut host, "add", &json!({ "kind": "sphere", "bogus": 1 })).is_err());
        // Two undo steps take the sphere away again.
        assert_eq!(
            call(&mut host, "undo", &json!({})).unwrap()["changed"],
            true
        );
        assert_eq!(
            call(&mut host, "undo", &json!({})).unwrap()["changed"],
            true
        );
        assert_eq!(host.scene.objects.len(), objects);
        assert_eq!(
            call(&mut host, "redo", &json!({})).unwrap()["can_redo"],
            true
        );
    }

    #[test]
    fn batches_are_transactions() {
        let mut host = studio_host();
        let before = host.scene.clone();
        let failed = call(
            &mut host,
            "run_batch",
            &json!({ "ops": [
                { "op": "add", "kind": "cube", "name": "A" },
                { "op": "set", "target": "Missing", "values": { "visible": false } }
            ]}),
        )
        .unwrap_err();
        assert!(failed.0.contains("op 1"), "{failed}");
        assert_eq!(host.scene, before);
        let dry = call(
            &mut host,
            "run_batch",
            &json!({ "dry_run": true, "ops": [{ "op": "add", "kind": "cube", "name": "A" }] }),
        )
        .unwrap();
        assert_eq!(dry["dry_run"], true);
        assert_eq!(host.scene, before);
        let done = call(
            &mut host,
            "run_batch",
            &json!({ "ops": [
                { "op": "add", "kind": "cube", "name": "A" },
                { "op": "add", "kind": "cone", "name": "B", "at": [1, 0, 0] },
                { "op": "view", "frame": true }
            ]}),
        )
        .unwrap();
        assert_eq!(done["outcomes"].as_array().unwrap().len(), 3);
        assert!(host.undo().unwrap());
        assert_eq!(host.scene, before, "one batch is one undo step");
    }

    #[test]
    fn reads_describe_the_scene_and_the_session() {
        let mut host = studio_host();
        let info = call(&mut host, "get_scene_info", &json!({})).unwrap();
        assert_eq!(info["stats"]["objects"], host.scene.objects.len());
        assert_eq!(info["project"]["name"], "Studio study");
        assert!(
            info["objects"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["kind"] == "part")
        );
        let brief = call(
            &mut host,
            "get_scene_info",
            &json!({ "include_objects": false }),
        )
        .unwrap();
        assert!(brief.get("objects").is_none());
        assert!(call(&mut host, "get_scene_info", &json!({ "bogus": 1 })).is_err());
        let materials = call(&mut host, "list_materials", &Value::Null).unwrap();
        assert!(!materials["materials"].as_array().unwrap().is_empty());
        assert!(materials["presets"].to_string().contains("gold"));
        let part = call(
            &mut host,
            "get_object",
            &json!({ "target": studio::HERO_PART }),
        )
        .unwrap();
        assert!(part["data"]["part"]["features"].as_array().unwrap().len() >= 5);
        assert!(call(&mut host, "get_object", &json!({ "target": "Nope" })).is_err());
    }

    #[test]
    fn selection_mode_and_view_tools_check_their_input() {
        let mut host = studio_host();
        let selected = call(
            &mut host,
            "select",
            &json!({ "targets": ["Torus", studio::HERO_PART], "active": "Torus" }),
        )
        .unwrap();
        assert_eq!(selected["active"]["name"], "Torus");
        assert_eq!(selected["objects"].as_array().unwrap().len(), 2);
        assert!(call(&mut host, "select", &json!({ "targets": ["Nope"] })).is_err());
        assert_eq!(
            call(&mut host, "set_mode", &json!({ "mode": "edit" })).unwrap()["mode"],
            "face"
        );
        assert!(call(&mut host, "set_mode", &json!({ "mode": "sculpt" })).is_err());
        call(
            &mut host,
            "set_view",
            &json!({ "shading": "rendered", "view": "front" }),
        )
        .unwrap();
        assert_eq!(host.shading, Some(Shading::Rendered));
        assert!(call(&mut host, "set_view", &json!({})).is_err());
        assert!(call(&mut host, "set_view", &json!({ "shading": "toon" })).is_err());
    }

    #[test]
    fn scenes_round_trip_through_json_and_replace_undoably() {
        let mut host = studio_host();
        let saved = call(&mut host, "save_scene_json", &json!({})).unwrap();
        assert_eq!(saved["scene"]["format"], "supersolid");
        call(&mut host, "new_scene", &json!({ "template": "empty" })).unwrap();
        assert!(host.scene.objects.is_empty());
        call(
            &mut host,
            "load_scene_json",
            &json!({ "scene": saved["scene"], "name": "Back" }),
        )
        .unwrap();
        assert_eq!(
            host.scene.objects.len(),
            studio::studio_scene().objects.len()
        );
        assert_eq!(host.name, "Back");
        assert!(
            call(
                &mut host,
                "load_scene_json",
                &json!({ "scene": { "format": "nope" } })
            )
            .is_err()
        );
        assert!(host.undo().unwrap());
        assert!(host.scene.objects.is_empty(), "load was one undo step");
    }

    #[test]
    fn loading_a_damaged_document_says_what_was_removed() {
        use supersolid_core::{Sketch, SketchCurve, SketchPlane, Vec2};
        let mut sketch = Sketch::new(SketchPlane::ground());
        for (start, end) in [(Vec2::ZERO, Vec2::X), (Vec2::X, Vec2::ONE)] {
            sketch
                .entities
                .push(SketchCurve::Line { start, end }.into());
        }
        sketch.adopt();
        let mut host = studio_host();
        host.scene.add_sketch("Plate", sketch).unwrap();
        let saved = call(&mut host, "save_scene_json", &json!({})).unwrap();
        let load = |host: &mut SceneHost, text: String| {
            call(host, "load_scene_json", &json!({ "scene": text })).unwrap()
        };
        let text = saved["scene"].to_string();
        assert!(load(&mut host, text.clone()).get("notes").is_none());
        // Point the corner at the centre of a line, which has none.
        let damaged = text.replace(r#""type":"start""#, r#""type":"center""#);
        assert_ne!(damaged, text);
        assert_eq!(
            load(&mut host, damaged)["notes"],
            json!([
                "Plate: removed 1 sketch constraint or dimension that referred to missing curves"
            ])
        );
    }

    #[test]
    fn gltf_files_round_trip_as_base64_and_import_undoably() {
        let mut host = studio_host();
        let before = host.scene.objects.len();
        let glb = call(&mut host, "export_gltf", &json!({})).unwrap();
        assert_eq!(glb["format"], "glb");
        assert_eq!(glb["mime_type"], "model/gltf-binary");
        let bytes = BASE64.decode(glb["data"].as_str().unwrap()).unwrap();
        assert!(bytes.starts_with(b"glTF"));
        assert_eq!(glb["bytes"], bytes.len());
        let exported = glb["objects"].as_array().unwrap().len();
        assert!(exported > 0);

        let imported = call(
            &mut host,
            "import_gltf",
            &json!({ "data": format!("data:model/gltf-binary;base64,{}", glb["data"].as_str().unwrap()) }),
        )
        .unwrap();
        assert_eq!(imported["ok"], true);
        let objects = imported["objects"].as_array().unwrap();
        assert_eq!(objects.len(), exported);
        assert_eq!(host.scene.objects.len(), before + exported);
        let roots: Vec<u64> = imported["roots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_u64().unwrap())
            .collect();
        assert_eq!(host.selection.objects, roots, "the import is selected");
        assert!(host.undo().unwrap());
        assert_eq!(host.scene.objects.len(), before, "import was one undo step");

        // A .gltf comes back as base64 JSON and goes in as a document.
        let gltf = call(
            &mut host,
            "export_gltf",
            &json!({ "format": "gltf", "animation": false }),
        )
        .unwrap();
        assert_eq!(gltf["mime_type"], "model/gltf+json");
        let text = BASE64.decode(gltf["data"].as_str().unwrap()).unwrap();
        let document: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(document["asset"]["version"], "2.0");
        let again = call(
            &mut host,
            "import_gltf",
            &json!({ "gltf": document, "name": "Copy.gltf" }),
        )
        .unwrap();
        assert_eq!(again["objects"].as_array().unwrap().len(), exported);
        assert!(
            summarize_output("import_gltf", &again).starts_with(&format!("{exported} objects"))
        );
        assert!(!summarize_output("export_gltf", &gltf).contains("base64"));
    }

    #[test]
    fn gltf_tools_reject_bad_input_without_changing_the_scene() {
        let mut host = studio_host();
        let before = host.scene.clone();
        for input in [
            json!({}),
            json!({ "data": "not base64!" }),
            json!({ "data": "data:model/gltf+json,{}" }),
            json!({ "data": BASE64.encode(b"glTF broken") }),
            json!({ "gltf": { "asset": { "version": "1.0" } } }),
            json!({ "gltf": 7 }),
            json!({ "data": "", "gltf": {} }),
            json!({ "path": "model.glb" }),
        ] {
            assert!(call(&mut host, "import_gltf", &input).is_err(), "{input}");
        }
        assert_eq!(host.scene, before);
        assert!(!host.history().unwrap().0);
        let missing = call(&mut host, "export_gltf", &json!({ "ids": [999_999] })).unwrap_err();
        assert!(missing.0.contains("#999999"), "{missing}");
        assert!(call(&mut host, "export_gltf", &json!({ "format": "obj" })).is_err());
        call(&mut host, "new_scene", &json!({ "template": "empty" })).unwrap();
        let empty = call(&mut host, "export_gltf", &json!({})).unwrap_err();
        assert!(empty.0.contains("Nothing to export"), "{empty}");
    }

    #[test]
    fn render_requests_are_clamped() {
        assert_eq!(
            render_request(&Value::Null).unwrap(),
            RenderRequest {
                max_size: DEFAULT_IMAGE_SIZE,
                samples: None,
                timeout_ms: DEFAULT_TIMEOUT_MS
            }
        );
        let request = render_request(&json!({ "max_size": 99999, "samples": 0 })).unwrap();
        assert_eq!(request.max_size, MAX_IMAGE_SIZE);
        assert_eq!(request.samples, Some(1));
        assert!(render_request(&json!({ "size": 3 })).is_err());
    }

    #[test]
    fn log_summaries_stay_short() {
        let long = "x".repeat(5000);
        let summary = summarize_input(&json!({ "scene": { "a": [long.clone()] }, "name": long }));
        assert!(summary.chars().count() <= 241, "{summary}");
        assert_eq!(summarize_input(&json!({})), "");
        let output = json!({ "ok": true, "outcome": { "op": "add", "id": 7, "name": "Ball" } });
        assert_eq!(summarize_output("add", &output), "add Ball #7");
    }

    #[test]
    fn geometry_node_tools_build_and_report_a_graph() {
        let mut host = SceneHost::new(Scene::empty());
        call(&mut host, "add", &json!({ "kind": "cube", "name": "Rock" })).unwrap();
        let added = call(
            &mut host,
            "add_geometry_nodes",
            &json!({ "target": "Rock", "preset": "scatter_on_surface" }),
        )
        .unwrap();
        let notes = added["outcome"]["notes"].to_string();
        assert!(notes.contains("Density, Seed, Size"), "{notes}");
        assert!(notes.contains("Result:"), "{notes}");
        call(
            &mut host,
            "set_modifier_input",
            &json!({ "target": "Rock", "values": { "Density": 2, "Seed": 4 } }),
        )
        .unwrap();
        // Swap the pebble for a cone, then break the graph on purpose.
        call(
            &mut host,
            "add_node",
            &json!({ "target": "Rock", "kind": "cone", "name": "Spike", "values": { "radius_bottom": 0.05, "depth": 0.2 } }),
        )
        .unwrap();
        call(
            &mut host,
            "link_nodes",
            &json!({ "target": "Rock", "from": "Spike", "to": "Instance", "input": "instance" }),
        )
        .unwrap();
        let graph = call(&mut host, "get_node_graph", &json!({ "target": "Rock" })).unwrap();
        assert!(graph["error"].is_null(), "{graph}");
        assert!(graph["result"]["faces"].as_u64().unwrap() > 6);
        assert!(
            graph["links"]
                .to_string()
                .contains("Spike:mesh -> Instance:instance")
        );
        call(
            &mut host,
            "add_node",
            &json!({ "target": "Rock", "kind": "position", "name": "Where" }),
        )
        .unwrap();
        let failed = call(
            &mut host,
            "link_nodes",
            &json!({ "target": "Rock", "from": "Where", "to": "Spike", "input": "depth" }),
        )
        .unwrap();
        assert!(
            failed["outcome"]["notes"]
                .to_string()
                .contains("Node 'Spike': Depth must be a single value"),
            "{failed}"
        );
        let kinds = call(&mut host, "list_node_kinds", &json!({ "kind": "math" })).unwrap();
        assert_eq!(kinds["kinds"][0]["settings"][0]["key"], "operation");
        assert!(
            call(
                &mut host,
                "add_node",
                &json!({ "target": "Rock", "kind": "warp" })
            )
            .is_err()
        );
    }

    #[test]
    fn material_slot_tools_assign_the_edit_selection_and_select_by_slot() {
        let mut host = SceneHost::new(Scene::empty());
        call(&mut host, "add", &json!({ "kind": "cube", "name": "Box" })).unwrap();
        let added = call(
            &mut host,
            "add_material_slot",
            &json!({ "target": "Box", "preset": "gold", "name": "Trim" }),
        )
        .unwrap();
        assert_eq!(added["outcome"]["slot"], 1);
        // Without faces and without a selection, assigning explains itself.
        let error = call(
            &mut host,
            "assign_material_slot",
            &json!({ "target": "Box", "slot": 1 }),
        )
        .unwrap_err();
        assert!(
            error.0.contains("No faces of `Box` are selected"),
            "{error}"
        );
        call(
            &mut host,
            "assign_material_slot",
            &json!({ "target": "Box", "slot": 1, "faces": [1, 3] }),
        )
        .unwrap();
        // Select slot 0's faces, then assign that selection to slot 1.
        let selected = call(
            &mut host,
            "select_material_slot",
            &json!({ "target": "Box", "slot": 0 }),
        )
        .unwrap();
        assert_eq!(selected["faces"], json!([0, 2, 4, 5]));
        assert_eq!(selected["selection"]["mode"], "face");
        assert_eq!(selected["selection"]["components"], 4);
        assert!(
            selected.get("outcome").is_none(),
            "selecting is not an edit"
        );
        let assigned = call(
            &mut host,
            "assign_material_slot",
            &json!({ "target": "Box", "slot": 1 }),
        )
        .unwrap();
        assert_eq!(assigned["outcome"]["faces"], json!([0, 2, 4, 5]));
        let info = call(&mut host, "get_object", &json!({ "target": "Box" })).unwrap();
        assert!(info.to_string().contains("\"slot_faces\":[0,6]"), "{info}");
        call(
            &mut host,
            "move_material_slot",
            &json!({ "target": "Box", "slot": 1, "to": 0 }),
        )
        .unwrap();
        call(
            &mut host,
            "set_slot_material",
            &json!({ "target": "Box", "slot": 1, "material": "Trim" }),
        )
        .unwrap();
        call(
            &mut host,
            "remove_material_slot",
            &json!({ "target": "Box", "slot": 1 }),
        )
        .unwrap();
        assert!(call(&mut host, "undo", &Value::Null).is_ok());
    }

    #[test]
    fn ping_echoes() {
        let mut host = SceneHost::new(Scene::empty());
        let reply = call(&mut host, "ping", &json!({ "message": "hi" })).unwrap();
        assert_eq!(reply["reply"], "pong");
        assert_eq!(reply["echo"], "hi");
        assert!(call(&mut host, "ping", &json!({ "message": 3 })).is_err());
        assert!(call(&mut host, "ping", &json!([1])).is_err());
        assert!(call(&mut host, "nope", &Value::Null).is_err());
    }
}
