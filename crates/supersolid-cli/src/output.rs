//! One result per command: a JSON object on stdout with `--json`, readable
//! text otherwise. Errors go to stderr as text, or to stdout as
//! `{"ok": false, "error": ...}` with `--json`.
use crate::cad::PartReport;
use serde_json::{Map, Value, json};
use std::path::Path;
use supersolid_core::ops::{Outcome, SceneInfo};

pub struct Output {
    json: bool,
    fields: Map<String, Value>,
    lines: Vec<String>,
    notes: Vec<String>,
    raw: Option<Value>,
    /// Parts were regenerated here, so "needs regeneration" notes are stale.
    regenerated: bool,
}

impl Output {
    pub fn new(json: bool) -> Self {
        Self {
            json,
            fields: Map::new(),
            lines: Vec::new(),
            notes: Vec::new(),
            raw: None,
            regenerated: false,
        }
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.fields.insert(key.into(), value);
    }

    pub fn line(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
    }

    pub fn note(&mut self, note: &str) {
        if !self.notes.iter().any(|existing| existing == note) {
            self.notes.push(note.into());
        }
    }

    /// Print `value` exactly, in both modes.
    pub fn raw(&mut self, value: Value) {
        self.raw = Some(value);
    }

    pub fn outcome(&mut self, outcome: &Outcome) {
        let object = match (&outcome.name, outcome.id) {
            (Some(name), Some(id)) => format!(" `{name}` (id {id})"),
            _ => String::new(),
        };
        let verb = match outcome.op.as_str() {
            "add" => "Added",
            "set" => "Set",
            "remove" => "Removed",
            "duplicate" => "Created copy",
            "rename" => "Renamed to",
            "parent" => "Parented",
            "material" => "Updated material of",
            "view" => "Moved the view",
            "insert_keyframe" => "Keyed",
            "delete_keyframe" => "Deleted keys of",
            "set_interpolation" => "Changed interpolation of",
            "set_frame" => "Moved the playhead",
            "set_frame_range" => "Set the playback range",
            "add_material_slot" => "Added a material slot to",
            "remove_material_slot" => "Removed a material slot from",
            "move_material_slot" => "Moved a material slot of",
            "set_slot_material" => "Set a slot material of",
            "assign_material_slot" => "Assigned faces of",
            "select_material_slot" => "Faces in a slot of",
            other => other,
        };
        let changed =
            if outcome.changed.is_empty() || matches!(outcome.op.as_str(), "view" | "set_frame") {
                String::new()
            } else {
                format!(": {}", outcome.changed.join(", "))
            };
        self.line(format!("{verb}{object}{changed}"));
        for note in &outcome.notes {
            self.note(note);
        }
        self.set(
            "outcome",
            serde_json::to_value(outcome).unwrap_or(Value::Null),
        );
    }

    pub fn parts(&mut self, parts: &[PartReport]) {
        // Called after regeneration: no part is left pending.
        self.regenerated = true;
        if parts.is_empty() {
            return;
        }
        for part in parts {
            if !part.failed {
                self.line(format!(
                    "Regenerated part `{}` ({} triangles, {:.0} ms)",
                    part.name, part.triangles, part.milliseconds
                ));
            }
            for issue in &part.issues {
                self.note(&format!("Part `{}`: {issue}", part.name));
            }
            if part.failed {
                self.note(&format!("Part `{}` produced no geometry", part.name));
            }
        }
        let mut list = self
            .fields
            .get("regenerated")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        list.extend(parts.iter().map(|part| json!(part)));
        self.set("regenerated", Value::Array(list));
    }

    pub fn info(&mut self, file: &Path, info: &SceneInfo) {
        if self.json {
            self.set("file", json!(file));
            if let Ok(Value::Object(map)) = serde_json::to_value(info) {
                self.fields.extend(map);
            }
            return;
        }
        let s = &info.stats;
        self.line(format!("{}", file.display()));
        let kinds: Vec<String> = s.kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
        self.line(format!(
            "  {} objects ({}), {} materials, {} parts · {} vertices, {} faces, {} triangles visible",
            s.objects,
            kinds.join(", "),
            s.materials,
            s.parts,
            s.vertices,
            s.faces,
            s.triangles
        ));
        if let Some(bounds) = &info.bounds {
            self.line(format!(
                "  bounds {} to {} (size {})",
                vec3(bounds.min),
                vec3(bounds.max),
                vec3(bounds.size)
            ));
        }
        let v = &info.view;
        self.line(format!(
            "  view: target {} yaw {:.1}° pitch {:.1}° distance {:.3} fov {:.1}°{}",
            vec3(v.target),
            v.yaw_deg,
            v.pitch_deg,
            v.distance,
            v.fov_deg,
            if v.orthographic { " ortho" } else { "" }
        ));
        self.line(format!(
            "  world: color {} strength {} · exposure {} · {} samples",
            short(&info.world["color"]),
            short(&info.world["strength"]),
            short(&info.render["exposure"]),
            info.render["max_samples"]
        ));
        self.line("objects:".to_owned());
        fn walk(
            nodes: &[supersolid_core::ops::HierarchyNode],
            depth: usize,
            info: &SceneInfo,
            lines: &mut Vec<String>,
        ) {
            for node in nodes {
                let object = info.objects.iter().find(|object| object.id == node.id);
                let mut detail = String::new();
                if let Some(object) = object {
                    detail.push_str(&format!(" at {}", vec3(object.world_position)));
                    if let Some(material) = object.materials.first() {
                        detail.push_str(&format!(" · {material}"));
                    }
                    if object.emissive {
                        detail.push_str(" · emissive");
                    }
                    if let Some(light) = &object.light {
                        detail.push_str(&format!(
                            " · {} {} W",
                            light["kind"].as_str().unwrap_or("light"),
                            short(&light["energy"])
                        ));
                    }
                    if let Some(part) = &object.part
                        && part.pending
                    {
                        detail.push_str(" · needs regeneration");
                    }
                    if !object.effectively_visible {
                        detail.push_str(" · hidden");
                    }
                }
                lines.push(format!(
                    "  {}{} [{}]{detail}",
                    "  ".repeat(depth),
                    node.name,
                    node.kind
                ));
                walk(&node.children, depth + 1, info, lines);
            }
        }
        let mut lines = Vec::new();
        walk(&info.hierarchy, 0, info, &mut lines);
        self.lines.extend(lines);
        self.line("materials:".to_owned());
        for material in &info.materials {
            let m = &material.material;
            self.line(format!(
                "  {} · {} color {} metallic {} roughness {}{} · used by {}",
                material.name,
                m["shader"].as_str().unwrap_or("pbr"),
                short(&m["base_color"]),
                short(&m["base_metalness"]),
                short(&m["specular_roughness"]),
                if m["emission_luminance"].as_f64().unwrap_or(0.0) > 0.0 {
                    format!(
                        " emission {} {}",
                        short(&m["emission_luminance"]),
                        short(&m["emission_color"])
                    )
                } else {
                    String::new()
                },
                if material.users.is_empty() {
                    "nothing".to_owned()
                } else {
                    material.users.join(", ")
                }
            ));
        }
    }

    pub fn render(&mut self, report: &crate::render::Report) {
        self.line(format!(
            "Rendered {} ({}x{}, {} {}, {} samples) in {:.2} s on {} ({})",
            report.output.display(),
            report.width,
            report.height,
            report.mode,
            if report.denoised { "denoised" } else { "raw" },
            report.samples,
            report.seconds,
            report.device,
            report.backend
        ));
        for note in &report.notes {
            self.note(note);
        }
        self.set(
            "render",
            serde_json::to_value(report).unwrap_or(Value::Null),
        );
    }

    pub fn blender(&mut self, script: &Path, report: &crate::blender::Report) {
        self.line(format!(
            "Wrote {} ({} meshes, {} triangles, {} lights)",
            script.display(),
            report.meshes,
            report.triangles,
            report.lights
        ));
        self.line(format!("Run: {}", report.command));
        for note in &report.notes {
            self.note(note);
        }
        self.set(
            "blender",
            serde_json::to_value(report).unwrap_or(Value::Null),
        );
    }

    pub fn finish(mut self) {
        if self.regenerated {
            self.notes.retain(|note| !stale(note));
            for value in self.fields.values_mut() {
                drop_stale_notes(value);
            }
        }
        if let Some(raw) = self.raw {
            println!(
                "{}",
                serde_json::to_string_pretty(&tidy(raw)).unwrap_or_default()
            );
            return;
        }
        if self.json {
            let mut map = Map::new();
            map.insert("ok".into(), Value::Bool(true));
            map.extend(self.fields);
            if !self.notes.is_empty() {
                map.insert("notes".into(), json!(self.notes));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&tidy(Value::Object(map))).unwrap_or_default()
            );
        } else {
            for line in &self.lines {
                println!("{line}");
            }
            for note in &self.notes {
                println!("note: {note}");
            }
        }
    }

    pub fn fail(self, error: &anyhow::Error) {
        let step = error.downcast_ref::<crate::exec::StepError>();
        if self.json {
            let mut map = Map::new();
            map.insert("ok".into(), Value::Bool(false));
            map.insert("error".into(), json!(format!("{error:#}")));
            if let Some(step) = step {
                map.insert("op_index".into(), json!(step.index));
                map.insert("op".into(), json!(step.op));
                map.insert("saved".into(), json!(step.saved));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_default()
            );
        } else {
            eprintln!("error: {error:#}");
        }
    }
}

/// Core ops note that new parts need regeneration; `solid` regenerates
/// them before saving, so the note no longer applies.
fn stale(note: &str) -> bool {
    note.contains("Part needs regeneration")
}

fn drop_stale_notes(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Array(notes)) = map.get_mut("notes") {
                notes.retain(|note| !note.as_str().is_some_and(stale));
                if notes.is_empty() {
                    map.remove("notes");
                }
            }
            map.values_mut().for_each(drop_stale_notes);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_stale_notes),
        _ => {}
    }
}

/// Scene values are f32; widening them to f64 prints float noise such as
/// 0.47999998927116394. Print the shortest f32 form instead.
fn tidy(value: Value) -> Value {
    match value {
        Value::Number(n) if n.is_f64() => {
            let v = n.as_f64().unwrap_or(0.0);
            let short = (v as f32).to_string().parse::<f64>().unwrap_or(v);
            serde_json::Number::from_f64(short).map_or(Value::Number(n), Value::Number)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(tidy).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, tidy(v))).collect()),
        other => other,
    }
}

fn vec3(v: [f32; 3]) -> String {
    format!(
        "({}, {}, {})",
        round(v[0] as f64),
        round(v[1] as f64),
        round(v[2] as f64)
    )
}

/// Round for display: f32 values serialize with float noise.
fn round(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// A JSON number or array of numbers, rounded for display.
fn short(value: &Value) -> String {
    match value {
        Value::Number(n) => n.as_f64().map(round).unwrap_or_else(|| n.to_string()),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(short).collect();
            format!("[{}]", items.join(", "))
        }
        other => other.to_string(),
    }
}
