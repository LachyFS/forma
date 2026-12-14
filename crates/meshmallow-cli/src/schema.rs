//! `mallow schema`: machine-readable descriptions generated from the code.
//! The op schema is derived from the serde types with schemars; material,
//! light and the other field lists are read from the types' serialized
//! defaults (`ops::describe_fields`), so new fields appear automatically.
use crate::exec::ExecOp;
use anyhow::Result;
use clap::ValueEnum;
use meshmallow_core::ops::{self, AddKind, OP_NAMES, describe_fields};
use meshmallow_core::{Camera, CameraData, Light, Material, RenderPreferences, Transform, World};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Topic {
    All,
    Ops,
    Material,
    Light,
    Camera,
    Transform,
    World,
    Render,
    View,
    Presets,
}

pub fn schema(topic: Topic) -> Result<Value> {
    let ops = || -> Result<Value> {
        let mut schema = serde_json::to_value(schemars::schema_for!(Vec<ExecOp>))?;
        if let Some(map) = schema.as_object_mut() {
            map.insert(
                "description".into(),
                json!(
                    "A mallow exec script: ops applied in order as one transaction. \
                       Scene ops (add, set, remove, duplicate, rename, parent, material, view, \
                       insert_keyframe, delete_keyframe, set_frame, set_frame_range, \
                       set_interpolation, the geometry node ops and the material slot ops \
                       add_material_slot, remove_material_slot, move_material_slot, \
                       set_slot_material, assign_material_slot, select_material_slot) are shared \
                       with the WebMCP tools; import, export and render are CLI-only. A render \
                       sees the scene at the current frame."
                ),
            );
        }
        Ok(schema)
    };
    let set_keys = || {
        json!({
            "object": {
                "name": "string (unique)",
                "visible": "boolean",
                "render_visible": "boolean; false leaves the object out of Rendered and image renders (the viewport still draws it)",
                "selectable": "boolean",
                "transform.*": "see `transform`; transform.rotation is radians, transform.rotation_deg takes degrees",
                "material.*": "the object's first material slot, see `material` (the material op's `slot` edits others)",
                "light.*": "light objects, see `light`",
                "camera.*": "camera objects, see `camera`",
                "empty.display_size": "number",
                "part.*": "a part's feature history (serialized PartData); edits restamp the part"
            },
            (ops::SCENE_TARGET): {
                "world.*": "see `world`",
                "render.*": "see `render`",
                "view.*": "the view camera, see `view`"
            },
            "values": "JSON, or plain text: `#rrggbb` (sRGB) for colors, `x,y,z` for vectors, one number fills a vector, `.x/.y/.z` or `.0/.1/.2` address components"
        })
    };
    Ok(match topic {
        Topic::All => json!({
            "ops": ops()?,
            "op_names": OP_NAMES.iter().chain(["import", "export", "render"].iter()).collect::<Vec<_>>(),
            "add_kinds": AddKind::ALL.map(AddKind::name),
            "set_keys": set_keys(),
            "material": describe_fields::<Material>(),
            "light": describe_fields::<Light>(),
            "camera": describe_fields::<CameraData>(),
            "transform": describe_fields::<Transform>(),
            "world": describe_fields::<World>(),
            "render": describe_fields::<RenderPreferences>(),
            "view": describe_fields::<Camera>(),
            "presets": serde_json::to_value(ops::material_presets())?,
        }),
        Topic::Ops => ops()?,
        Topic::Material => json!(describe_fields::<Material>()),
        Topic::Light => json!(describe_fields::<Light>()),
        Topic::Camera => json!(describe_fields::<CameraData>()),
        Topic::Transform => json!(describe_fields::<Transform>()),
        Topic::World => json!(describe_fields::<World>()),
        Topic::Render => json!(describe_fields::<RenderPreferences>()),
        Topic::View => json!(describe_fields::<Camera>()),
        Topic::Presets => serde_json::to_value(ops::material_presets())?,
    })
}
