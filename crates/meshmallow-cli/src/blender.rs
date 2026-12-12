//! `mallow blender`: a self-contained Blender 5 Python script that rebuilds
//! a scene for Cycles, the render-quality reference for Meshmallow.
//!
//! * Meshes: every visible mesh instance as world-space triangles with the
//!   per-corner normals Meshmallow's renderer computes (angle-weighted,
//!   45 degree crease, inverse-transpose transformed), stored as custom split
//!   normals, so shading normals match exactly rather than approximately.
//! * Materials: Principled BSDF inputs mapped from the material's serialized
//!   JSON ([`principled`]), including OpenPBR Surface fields when present.
//! * Lights: native Blender lights with Blender's units (see `docs/CLI.md`).
//! * Camera: the scene view camera or a camera object.
//! * World: the constant world, or the procedural Studio rig.
//!
//! Coordinates convert from Meshmallow's +Y up to Blender's +Z up with
//! (x, y, z) -> (x, -z, y).
use anyhow::{Context, Result, ensure};
use base64::Engine;
use clap::{Args, ValueEnum};
use flate2::{Compression, write::ZlibEncoder};
use glam::{Mat4, Vec3, Vec4};
use meshmallow_core::{CameraProjection, LightKind, Mesh, ObjectData, Scene, ops};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = include_str!("blender_scene.py");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldKind {
    /// The scene's constant world color and strength (what Rendered uses).
    #[default]
    Scene,
    /// Meshmallow's procedural Studio environment from Material Preview.
    Studio,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Device {
    #[default]
    Auto,
    Gpu,
    Cpu,
}

#[derive(Args, Clone, Debug)]
pub struct Options {
    /// Default PNG the script renders to (`--out` after `--` overrides).
    #[arg(long)]
    pub render_out: Option<PathBuf>,
    /// Cycles samples (default: the scene's render.max_samples).
    #[arg(long)]
    pub samples: Option<u32>,
    #[arg(long, default_value_t = 1280)]
    pub width: u32,
    #[arg(long, default_value_t = 720)]
    pub height: u32,
    /// `view` for the scene's view camera, or a camera object's name.
    #[arg(long, default_value = "view")]
    pub camera: String,
    #[arg(long, value_enum, default_value_t = WorldKind::Scene)]
    pub world: WorldKind,
    /// `meshmallow` applies Meshmallow's tone curve to a linear render;
    /// otherwise a Blender view transform name such as "ACES 1.3" or AgX.
    #[arg(long, default_value = "meshmallow")]
    pub view_transform: String,
    /// Default to the OpenImageDenoise denoiser.
    #[arg(long)]
    pub denoise: bool,
    #[arg(long, value_enum, default_value_t = Device::Auto)]
    pub device: Device,
    /// Make lights visible to camera rays, as the emissive stand-ins that
    /// `mallow render` draws for light objects are. Off by default, which
    /// is Blender's behaviour.
    #[arg(long)]
    pub show_lights: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub script: PathBuf,
    pub bytes: usize,
    pub meshes: usize,
    pub triangles: usize,
    pub lights: usize,
    pub materials: usize,
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Meshmallow +Y up to Blender +Z up.
fn axes() -> Mat4 {
    Mat4::from_cols(
        Vec4::new(1.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 0.0, 1.0, 0.0),
        Vec4::new(0.0, -1.0, 0.0, 0.0),
        Vec4::W,
    )
}

fn row_major(matrix: Mat4) -> Vec<f32> {
    matrix.transpose().to_cols_array().to_vec()
}

/// The Blender executable for the printed command.
pub fn blender_command() -> String {
    let mac = "/Applications/Blender.app/Contents/MacOS/Blender";
    if cfg!(target_os = "macos") && Path::new(mac).exists() {
        mac.into()
    } else {
        "blender".into()
    }
}

pub fn write(scene: &Scene, out: &Path, options: &Options) -> Result<Report> {
    ensure!(
        (1..=16384).contains(&options.width) && (1..=16384).contains(&options.height),
        "Width and height must be 1 to 16384 pixels"
    );
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure!(
            parent.is_dir(),
            "Folder {} does not exist",
            parent.display()
        );
    }
    let mut notes = Vec::new();
    let aspect = options.width as f32 / options.height as f32;

    // Materials, by data-block id.
    let mut material_index = BTreeMap::new();
    let mut materials = Vec::new();
    for data in &scene.materials {
        let value = serde_json::to_value(&data.material)?;
        let mapping = principled(&value);
        for note in mapping.notes {
            push_unique(&mut notes, format!("Material `{}`: {note}", data.name));
        }
        material_index.insert(data.id, materials.len());
        materials.push(json!({
            "name": data.name,
            "inputs": mapping.inputs,
            "volume": mapping.volume,
            "emissive": mapping.emissive,
            "distribution": "GGX",
        }));
    }

    // Meshes.
    let mut meshes = Vec::new();
    let mut blobs = Vec::new();
    let mut triangles = 0;
    let c = axes();
    for object in &scene.objects {
        if !scene.is_effectively_visible(object.id) {
            continue;
        }
        let Some(instance) = scene.mesh_instance(object.id) else {
            continue;
        };
        let (indices, normals) = corner_normals(instance.mesh);
        if indices.is_empty() {
            continue;
        }
        let world = c * instance.world_transform;
        let normal_matrix = c * instance.world_transform.inverse().transpose();
        let mirrored = instance.world_transform.determinant() < 0.0;
        let mut bytes = Vec::with_capacity(
            instance.mesh.positions.len() * 12 + indices.len() * 12 + indices.len() * 18,
        );
        for p in &instance.mesh.positions {
            for v in world.transform_point3(*p).to_array() {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        let order: [usize; 3] = if mirrored { [0, 2, 1] } else { [0, 1, 2] };
        for triangle in &indices {
            for corner in order {
                bytes.extend_from_slice(&triangle[corner].to_le_bytes());
            }
        }
        for corners in &normals {
            for corner in order {
                let n = normal_matrix
                    .transform_vector3(corners[corner])
                    .normalize_or_zero();
                for v in n.to_array() {
                    let q = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    bytes.extend_from_slice(&q.to_le_bytes());
                }
            }
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&bytes)?;
        blobs.push(base64::engine::general_purpose::STANDARD.encode(encoder.finish()?));
        triangles += indices.len();
        meshes.push(json!({
            "name": object.name,
            "vertices": instance.mesh.positions.len(),
            "triangles": indices.len(),
            "material": object
                .data
                .material_ids()
                .first()
                .and_then(|id| material_index.get(id)),
        }));
    }

    // Lights.
    let mut lights = Vec::new();
    for object in &scene.objects {
        let ObjectData::Light { light } = &object.data else {
            continue;
        };
        if !scene.is_effectively_visible(object.id) {
            continue;
        }
        let world = scene
            .world_transform(object.id)
            .context("Invalid light hierarchy")?;
        let (_, rotation, translation) = world.to_scale_rotation_translation();
        let rigid = Mat4::from_rotation_translation(rotation, translation);
        let matrix = c * rigid * c.inverse();
        let kind = match light.kind {
            LightKind::Point => "POINT",
            LightKind::Spot => "SPOT",
            LightKind::Area => "AREA",
            LightKind::Sun => "SUN",
            _ => {
                notes.push(format!("Light `{}` has an unsupported type", object.name));
                continue;
            }
        };
        lights.push(json!({
            "name": object.name,
            "type": kind,
            "color": light.color.to_array(),
            "energy": light.energy,
            "radius": light.radius,
            "size": light.radius * 2.0,
            "angle": light.radius,
            "spot_size": light.spot_angle,
            "matrix": row_major(matrix),
        }));
    }

    let camera = camera(scene, options, aspect, &mut notes)?;
    let world = match options.world {
        WorldKind::Scene => json!({
            "kind": "constant",
            "color": scene.world.color.to_array(),
            "strength": scene.world.strength,
        }),
        WorldKind::Studio => {
            notes.push(
                "World: Meshmallow's Studio environment; `mallow render` uses it only in --mode preview"
                    .into(),
            );
            json!({"kind": "studio"})
        }
    };
    let samples = options.samples.unwrap_or(scene.render.max_samples);
    let document = json!({
        "defaults": {
            "out": options.render_out.as_ref().map(|path| absolute(path)),
            "samples": samples,
            "width": options.width,
            "height": options.height,
            "denoise": options.denoise,
            "device": match options.device {
                Device::Auto => "auto",
                Device::Gpu => "gpu",
                Device::Cpu => "cpu",
            },
            "view_transform": options.view_transform,
            "show_lights": options.show_lights,
        },
        "render": {
            "exposure": scene.render.exposure,
            "max_bounces": scene.render.max_bounces,
        },
        "materials": materials,
        "meshes": meshes,
        "lights": lights,
        "camera": camera,
        "world": world,
    });
    let scene_json = serde_json::to_string(&serde_json::to_string(&document)?)?;
    let mut blob_list = String::from("[\n");
    for blob in &blobs {
        blob_list.push_str("    \"");
        blob_list.push_str(blob);
        blob_list.push_str("\",\n");
    }
    blob_list.push(']');
    let script = TEMPLATE
        .replacen("__SCENE_JSON__", &scene_json, 1)
        .replacen("__MESH_BLOBS__", &blob_list, 1);
    crate::exchange::write_atomic(out, script.as_bytes())?;
    let mut command = format!("{} -b -P {} --", blender_command(), out.display());
    match &options.render_out {
        Some(path) => command.push_str(&format!(" --out {}", path.display())),
        None => command.push_str(" --out ref.png"),
    }
    command.push_str(&format!(" --samples {samples}"));
    Ok(Report {
        script: out.to_path_buf(),
        bytes: script.len(),
        meshes: meshes.len(),
        triangles,
        lights: lights.len(),
        materials: materials.len(),
        command,
        notes,
    })
}

fn absolute(path: &Path) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn push_unique(notes: &mut Vec<String>, note: String) {
    if !notes.contains(&note) {
        notes.push(note);
    }
}

/// Blender camera settings for the view camera or a camera object.
fn camera(scene: &Scene, options: &Options, aspect: f32, notes: &mut Vec<String>) -> Result<Value> {
    let c = axes();
    if options.camera == "view" {
        let view = scene.camera;
        let basis = view.view_matrix().inverse();
        let sensor = 24.0;
        let lens = sensor * 0.5 / (view.fov_y * 0.5).tan();
        let ortho_scale = 2.0 * view.distance * (view.fov_y * 0.5).tan();
        return Ok(json!({
            "name": "View",
            "matrix": row_major(c * basis),
            "orthographic": view.orthographic,
            "sensor_fit": "VERTICAL",
            "sensor_width": sensor,
            "sensor_height": sensor,
            "lens": lens,
            "ortho_scale": ortho_scale,
            "clip_start": (view.distance * 1.0e-4).clamp(1.0e-5, 0.01),
            "clip_end": (view.distance * 1.0e4).max(1.0e4),
        }));
    }
    let id = ops::resolve(scene, &options.camera)?;
    let object = scene.object(id).context("Object does not exist")?;
    let ObjectData::Camera { camera } = &object.data else {
        anyhow::bail!("`{}` is not a camera", object.name);
    };
    let world = scene
        .world_transform(id)
        .context("Invalid camera hierarchy")?;
    let (_, rotation, translation) = world.to_scale_rotation_translation();
    let rigid = Mat4::from_rotation_translation(rotation, translation);
    let (_, camera_notes) = crate::render::camera_view(scene, id, aspect)?;
    notes.extend(camera_notes);
    Ok(json!({
        "name": object.name,
        "matrix": row_major(c * rigid),
        "orthographic": camera.projection == CameraProjection::Orthographic,
        "sensor_fit": "AUTO",
        "sensor_width": camera.sensor_width_mm,
        "sensor_height": camera.sensor_width_mm,
        "lens": camera.focal_length_mm,
        "ortho_scale": camera.orthographic_scale,
        "clip_start": camera.near,
        "clip_end": camera.far,
    }))
}

/// Triangles and per-corner shading normals in mesh space, computed exactly
/// like `meshmallow-render`'s geometry preparation: angle-weighted face
/// normals of incident triangles within 45 degrees of the triangle's own
/// normal. Degenerate triangles are dropped, as the renderer drops them.
pub fn corner_normals(mesh: &Mesh) -> (Vec<[u32; 3]>, Vec<[Vec3; 3]>) {
    let indices = mesh.triangles();
    let mut offsets = vec![0usize; mesh.positions.len() + 1];
    for face in &indices {
        for &vertex in face {
            offsets[vertex as usize + 1] += 1;
        }
    }
    for i in 1..offsets.len() {
        offsets[i] += offsets[i - 1];
    }
    let mut next = offsets[..mesh.positions.len()].to_vec();
    let mut adjacent = vec![(Vec3::ZERO, 0.0_f32); indices.len() * 3];
    let face_normals: Vec<Vec3> = indices
        .iter()
        .map(|face| {
            let [a, b, c] = face.map(|index| mesh.positions[index as usize]);
            let n = (b - a).cross(c - a).normalize_or_zero();
            for corner in 0..3 {
                let p = mesh.positions[face[corner] as usize];
                let e0 = (mesh.positions[face[(corner + 1) % 3] as usize] - p).normalize_or_zero();
                let e1 = (mesh.positions[face[(corner + 2) % 3] as usize] - p).normalize_or_zero();
                let angle = e0.dot(e1).clamp(-1.0, 1.0).acos();
                let slot = &mut next[face[corner] as usize];
                adjacent[*slot] = (n, angle);
                *slot += 1;
            }
            n
        })
        .collect();
    let mut triangles = Vec::with_capacity(indices.len());
    let mut normals = Vec::with_capacity(indices.len());
    for (face, geometric) in indices.into_iter().zip(face_normals) {
        if geometric.length_squared() < 0.5 {
            continue;
        }
        normals.push(face.map(|index| {
            let index = index as usize;
            adjacent[offsets[index]..offsets[index + 1]]
                .iter()
                .filter(|(normal, _)| normal.dot(geometric) > std::f32::consts::FRAC_1_SQRT_2)
                .map(|(normal, angle)| *normal * *angle)
                .sum::<Vec3>()
                .normalize_or_zero()
        }));
        triangles.push(face);
    }
    (triangles, normals)
}

/// Principled BSDF inputs for one material.
#[derive(Debug, Default)]
pub struct Principled {
    pub inputs: Map<String, Value>,
    /// Beer-Lambert absorption for OpenPBR transmission depth.
    pub volume: Option<Value>,
    pub emissive: bool,
    pub notes: Vec<String>,
}

/// Map a material's serialized fields to Principled BSDF v2 inputs.
///
/// Works over JSON so it follows the material model as it grows: the
/// classic fields (`base_color`, `metallic`, `roughness`, `ior`,
/// `emission`, `shader`) and the OpenPBR Surface 1.1 names (`base_*`,
/// `specular_*`, `transmission_*`, `subsurface_*`, `coat_*`, `fuzz_*`,
/// `thin_film_*`, `emission_*`, `geometry_opacity`) each map when present
/// and are ignored when absent.
pub fn principled(material: &Value) -> Principled {
    let num = |keys: &[&str]| keys.iter().find_map(|key| material.get(*key)?.as_f64());
    let vec3 = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            let items = material.get(*key)?.as_array()?;
            (items.len() >= 3).then(|| [0, 1, 2].map(|i| items[i].as_f64().unwrap_or(0.0)))
        })
    };
    let mut out = Principled::default();
    let mut set = |name: &str, value: Value| {
        out.inputs.insert(name.into(), value);
    };
    let shader = material
        .get("shader")
        .and_then(Value::as_str)
        .unwrap_or("pbr");
    let base_weight = num(&["base_weight"]).unwrap_or(1.0);
    let mut base = vec3(&["base_color"])
        .unwrap_or([0.8, 0.8, 0.8])
        .map(|c| c * base_weight);
    let metallic = num(&["base_metalness", "metallic"]).unwrap_or(0.0);
    // Meshmallow bounds very smooth surfaces at 0.025 to avoid a delta BSDF.
    let roughness = num(&["specular_roughness", "roughness"])
        .unwrap_or(0.5)
        .clamp(0.025, 1.0);
    set("Metallic", json!(metallic));
    set("Roughness", json!(roughness));
    if let Some(ior) = num(&["specular_ior", "ior"]) {
        set("IOR", json!(ior));
    }
    if let Some(value) = num(&["base_diffuse_roughness"]) {
        set("Diffuse Roughness", json!(value));
    }
    if let Some(weight) = num(&["specular_weight"]) {
        // OpenPBR's neutral weight is 1; Blender's neutral level is 0.5.
        set("Specular IOR Level", json!(weight * 0.5));
    }
    if let Some(color) = vec3(&["specular_color"]) {
        set("Specular Tint", json!(color));
    }
    if let Some(value) = num(&["specular_roughness_anisotropy", "specular_anisotropy"]) {
        set("Anisotropic", json!(value));
    }
    if let Some(value) = num(&["specular_rotation", "specular_anisotropy_rotation"]) {
        set("Anisotropic Rotation", json!(value));
    }

    // Transmission: Meshmallow's Glass shader, or OpenPBR transmission.
    let transmission =
        num(&["transmission_weight"]).unwrap_or(if shader == "glass" { 1.0 } else { 0.0 });
    if transmission > 0.0 {
        set("Transmission Weight", json!(transmission));
        if shader == "glass" {
            set("Metallic", json!(0.0));
        }
        let tint = vec3(&["transmission_color"]);
        let depth = num(&["transmission_depth"]).unwrap_or(0.0);
        match (tint, depth > 0.0) {
            (Some(color), true) => {
                // OpenPBR: transmittance equals the color after `depth`.
                // Cycles absorption is density * (1 - color) per channel.
                let mu = color.map(|c| -(c.clamp(1.0e-4, 1.0)).ln() / depth);
                let density = mu.iter().copied().fold(0.0, f64::max);
                if density > 0.0 {
                    out.volume = Some(json!({
                        "color": mu.map(|m| 1.0 - m / density),
                        "density": density,
                    }));
                }
            }
            (Some(color), false) => {
                // Principled tints transmission with the base color.
                base = lerp3(base, color, transmission);
            }
            (None, _) => {}
        }
        if num(&["transmission_scatter_anisotropy"]).is_some_and(|v| v != 0.0)
            || vec3(&["transmission_scatter"]).is_some_and(|c| c.iter().any(|v| *v > 0.0))
        {
            out.notes
                .push("transmission scattering is not mapped (absorption only)".into());
        }
        if num(&["transmission_dispersion_scale"]).is_some_and(|v| v > 0.0) {
            out.notes
                .push("dispersion is not mapped: Principled BSDF has no dispersion input".into());
        }
    }

    // Subsurface: Principled scatters with the base color.
    if let Some(weight) = num(&["subsurface_weight"]).filter(|w| *w > 0.0) {
        set("Subsurface Weight", json!(weight));
        if let Some(color) = vec3(&["subsurface_color"]) {
            base = lerp3(base, color, weight);
        }
        if let Some(radius) = num(&["subsurface_radius"]) {
            set("Subsurface Scale", json!(radius));
        }
        if let Some(scale) = vec3(&["subsurface_radius_scale"]) {
            set("Subsurface Radius", json!(scale));
        }
        if let Some(value) = num(&["subsurface_scatter_anisotropy"]) {
            set("Subsurface Anisotropy", json!(value));
        }
    }

    // Coat.
    if let Some(weight) = num(&["coat_weight"]).filter(|w| *w > 0.0) {
        set("Coat Weight", json!(weight));
        if let Some(color) = vec3(&["coat_color"]) {
            set("Coat Tint", json!(color));
        }
        if let Some(value) = num(&["coat_roughness"]) {
            set("Coat Roughness", json!(value));
        }
        if let Some(value) = num(&["coat_ior"]) {
            set("Coat IOR", json!(value));
        }
        if num(&["coat_roughness_anisotropy"]).is_some_and(|v| v > 0.0) {
            out.notes
                .push("coat anisotropy is not mapped: Blender's coat is isotropic".into());
        }
    }

    // Fuzz is Principled sheen.
    if let Some(weight) = num(&["fuzz_weight"]).filter(|w| *w > 0.0) {
        set("Sheen Weight", json!(weight));
        if let Some(color) = vec3(&["fuzz_color"]) {
            set("Sheen Tint", json!(color));
        }
        if let Some(value) = num(&["fuzz_roughness"]) {
            set("Sheen Roughness", json!(value));
        }
    }

    // Thin film: OpenPBR thickness is micrometres, Blender's nanometres.
    if let Some(weight) = num(&["thin_film_weight"]).filter(|w| *w > 0.0) {
        let microns = num(&["thin_film_thickness"]).unwrap_or(0.5);
        set("Thin Film Thickness", json!(microns * 1000.0));
        if let Some(value) = num(&["thin_film_ior"]) {
            set("Thin Film IOR", json!(value));
        }
        if weight < 1.0 {
            out.notes.push(format!(
                "thin_film_weight {weight} is applied as 1: Principled has no film weight"
            ));
        }
    }

    // Emission is linear radiance: color times strength.
    let emission = match (vec3(&["emission"]), vec3(&["emission_color"])) {
        (Some(radiance), _) => Some(radiance),
        (None, Some(color)) => {
            let luminance = num(&["emission_luminance"]).unwrap_or(0.0);
            Some(color.map(|c| c * luminance))
        }
        (None, None) => None,
    };
    if let Some(radiance) = emission {
        let strength = radiance.iter().copied().fold(0.0, f64::max);
        if strength > 0.0 {
            set("Emission Color", json!(radiance.map(|c| c / strength)));
            set("Emission Strength", json!(strength));
            out.emissive = true;
        }
    }
    if let Some(opacity) = num(&["geometry_opacity"]).filter(|o| *o < 1.0) {
        set("Alpha", json!(opacity));
    }
    if material
        .get("geometry_thin_walled")
        .and_then(Value::as_bool)
        == Some(true)
    {
        out.notes
            .push("thin-walled is not mapped: rendered as a solid interface".into());
    }
    if shader == "custom" {
        out.notes
            .push("custom shader code cannot run in Cycles; its PBR factors are used".into());
    }
    if material
        .get("textures")
        .and_then(Value::as_array)
        .is_some_and(|textures| textures.iter().any(|t| !t.is_null()))
    {
        out.notes
            .push("embedded textures are not exported; flat factors are used".into());
    }
    out.inputs
        .insert("Base Color".into(), json!(base.map(|c| c.clamp(0.0, 1.0))));
    out
}

fn lerp3(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::{Material, Primitive};

    #[test]
    fn classic_materials_map_to_principled() {
        let gold = principled(&json!({
            "base_color": [1.0, 0.766, 0.336], "metallic": 1.0, "roughness": 0.0,
            "ior": 1.5, "emission": [0, 0, 0], "shader": "pbr"
        }));
        assert_eq!(gold.inputs["Metallic"], json!(1.0));
        assert_eq!(gold.inputs["Roughness"], json!(0.025));
        assert!(!gold.emissive);
        let glass = principled(&serde_json::to_value(Material::glass()).unwrap());
        assert_eq!(glass.inputs["Transmission Weight"], json!(1.0));
        let lamp = principled(&json!({"base_color": [1, 1, 1], "emission": [12.0, 10.5, 9.0]}));
        assert_eq!(lamp.inputs["Emission Strength"], json!(12.0));
        assert!(lamp.emissive);
    }

    #[test]
    fn openpbr_fields_map_when_present() {
        let material = json!({
            "base_color": [0.8, 0.2, 0.1], "base_weight": 0.5, "base_metalness": 0.25,
            "specular_roughness": 0.4, "specular_ior": 1.45, "specular_weight": 1.0,
            "specular_roughness_anisotropy": 0.6,
            "coat_weight": 1.0, "coat_roughness": 0.1, "coat_ior": 1.6, "coat_color": [1, 0.9, 0.8],
            "fuzz_weight": 0.5, "fuzz_color": [1, 1, 1], "fuzz_roughness": 0.3,
            "thin_film_weight": 1.0, "thin_film_thickness": 0.45, "thin_film_ior": 1.4,
            "subsurface_weight": 0.0,
            "transmission_weight": 1.0, "transmission_color": [0.5, 0.9, 1.0], "transmission_depth": 0.1,
            "emission_color": [1, 1, 1], "emission_luminance": 0.0
        });
        let mapped = principled(&material);
        let inputs = &mapped.inputs;
        assert_eq!(inputs["Base Color"], json!([0.4, 0.1, 0.05]));
        assert_eq!(inputs["Metallic"], json!(0.25));
        assert_eq!(inputs["Specular IOR Level"], json!(0.5));
        assert_eq!(inputs["Anisotropic"], json!(0.6));
        assert_eq!(inputs["Coat Weight"], json!(1.0));
        assert_eq!(inputs["Coat IOR"], json!(1.6));
        assert_eq!(inputs["Sheen Weight"], json!(0.5));
        assert_eq!(inputs["Thin Film Thickness"], json!(450.0));
        assert_eq!(inputs["Transmission Weight"], json!(1.0));
        assert!(!inputs.contains_key("Subsurface Weight"));
        assert!(!mapped.emissive);
        let volume = mapped.volume.unwrap();
        assert!(volume["density"].as_f64().unwrap() > 6.0);
    }

    #[test]
    fn corner_normals_keep_cube_creases_and_smooth_spheres() {
        let (triangles, normals) = corner_normals(&Mesh::primitive(Primitive::Cube));
        assert_eq!(triangles.len(), 12);
        for (triangle, corners) in triangles.iter().zip(&normals) {
            let mesh = Mesh::primitive(Primitive::Cube);
            let [a, b, c] = triangle.map(|i| mesh.positions[i as usize]);
            let face = (b - a).cross(c - a).normalize();
            assert!(corners.iter().all(|n| n.abs_diff_eq(face, 1e-5)));
        }
        let sphere = Mesh::primitive(Primitive::Sphere);
        let (triangles, normals) = corner_normals(&sphere);
        for (triangle, corners) in triangles.iter().zip(&normals) {
            for (index, normal) in triangle.iter().zip(corners) {
                let radial = sphere.positions[*index as usize].normalize();
                assert!(normal.dot(radial) > 0.99);
            }
        }
    }

    #[test]
    fn axis_conversion_maps_y_up_to_z_up() {
        let c = axes();
        assert!(c.transform_vector3(Vec3::Y).abs_diff_eq(Vec3::Z, 1e-6));
        assert!(c.transform_vector3(Vec3::Z).abs_diff_eq(Vec3::NEG_Y, 1e-6));
        assert!(c.transform_vector3(Vec3::X).abs_diff_eq(Vec3::X, 1e-6));
    }
}
