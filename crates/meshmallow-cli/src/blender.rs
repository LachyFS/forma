//! `mallow blender`: a self-contained Blender 5 Python script that rebuilds
//! a scene for Cycles, the render-quality reference for Meshmallow.
//!
//! * Meshes: every visible mesh instance as world-space triangles with the
//!   per-corner normals Meshmallow's renderer computes (angle-weighted,
//!   45 degree crease, inverse-transpose transformed), stored as custom split
//!   normals, so shading normals match exactly rather than approximately.
//! * Materials: each OpenPBR field mapped to Principled BSDF v2 inputs
//!   ([`principled`]), plus node setups where Principled has no input:
//!   volumes for transmission depth and scatter, three-wavelength glass for
//!   dispersion, a slab for thin-walled transmission, a mix for partial
//!   thin-film weight.
//! * Lights: native Blender lights with the same units and shapes (see
//!   `docs/CLI.md`).
//! * Camera: the scene view camera or a camera object.
//! * World: the constant world, a procedural environment or an HDRI, with
//!   the same rotation and strength as `mallow render --world`.
//!
//! Coordinates convert from Meshmallow's +Y up to Blender's +Z up with
//! (x, y, z) -> (x, -z, y).
use crate::render::DEFAULT_INDIRECT_CLAMP;
use crate::world::{World, WorldOptions};
use anyhow::{Context, Result, ensure};
use base64::Engine;
use clap::{Args, ValueEnum};
use flate2::{Compression, write::ZlibEncoder};
use glam::{Mat4, Vec3, Vec4};
use meshmallow_core::{
    AreaShape, CameraProjection, LightKind, Material, Mesh, ObjectData, Pass, Scene, ShaderKind,
    ops,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = include_str!("blender_scene.py");

/// Meshmallow bounds the specular roughness at this value.
const ROUGHNESS_MIN: f64 = 0.025;
/// Meshmallow's smallest GGX alpha (coat and anisotropic lobes).
const ALPHA_MIN: f64 = 2.0e-4;
/// Meshmallow's smallest fuzz roughness.
const FUZZ_ROUGHNESS_MIN: f64 = 0.05;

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
    #[command(flatten)]
    pub world: WorldOptions,
    /// Clamp Indirect, as `mallow render --indirect-clamp`; 0 disables it.
    #[arg(long, default_value_t = DEFAULT_INDIRECT_CLAMP)]
    pub indirect_clamp: f32,
    /// `meshmallow` follows the scene's view transform; `agx`, `aces` or
    /// `standard` pin one as `mallow render --view-transform` does; any
    /// other value is a Blender view name such as "ACES 1.3".
    #[arg(long, default_value = "meshmallow")]
    pub view_transform: String,
    /// Default to the OpenImageDenoise denoiser.
    #[arg(long)]
    pub denoise: bool,
    #[arg(long, value_enum, default_value_t = Device::Auto)]
    pub device: Device,
    /// Make lights visible to camera rays. Off by default, as in Blender
    /// and in Meshmallow's renderer.
    #[arg(long)]
    pub show_lights: bool,
    /// A Python file embedded in the script and run after the scene is
    /// built, before rendering, with `bpy`, `SCENE` and `MATERIALS` (name to
    /// material) in scope. Use it for node setups the bridge cannot derive,
    /// such as approximations of custom shader code.
    #[arg(long)]
    pub post: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            render_out: None,
            samples: None,
            width: 1280,
            height: 720,
            camera: "view".into(),
            world: WorldOptions::default(),
            indirect_clamp: DEFAULT_INDIRECT_CLAMP,
            view_transform: "meshmallow".into(),
            denoise: false,
            device: Device::Auto,
            show_lights: false,
            post: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub script: PathBuf,
    pub bytes: usize,
    pub meshes: usize,
    pub triangles: usize,
    pub lights: usize,
    pub materials: usize,
    pub world: String,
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
    ensure!(
        options.indirect_clamp.is_finite() && options.indirect_clamp >= 0.0,
        "--indirect-clamp must be 0 (off) or more"
    );
    options.world.validate()?;
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure!(
            parent.is_dir(),
            "Folder {} does not exist",
            parent.display()
        );
    }
    let post = match &options.post {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .with_context(|| format!("Could not read {}", path.display()))?,
        ),
        None => None,
    };
    let mut notes = Vec::new();
    let aspect = options.width as f32 / options.height as f32;

    // Materials, by data-block id.
    let mut material_index = BTreeMap::new();
    let mut materials = Vec::new();
    for data in &scene.materials {
        let mapping = principled(&data.material);
        for note in &mapping.notes {
            push_unique(&mut notes, format!("Material `{}`: {note}", data.name));
        }
        material_index.insert(data.id, materials.len());
        materials.push(mapping.to_json(&data.name));
    }

    // Meshes.
    let mut meshes = Vec::new();
    let mut blobs = Vec::new();
    let mut triangles = 0;
    let c = axes();
    for object in &scene.objects {
        if !scene.is_drawn(object.id, Pass::Render) {
            continue;
        }
        let Some(instance) = scene.mesh_instance(object.id) else {
            continue;
        };
        let (indices, normals, polygons) = corner_normals(instance.mesh);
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
        // One Blender material slot per object slot; with several, one byte
        // per triangle names its slot (past the last slot draws the last).
        let slots = object.data.material_ids();
        let slotted = slots.len() > 1 && instance.mesh.has_material_indices();
        if slotted {
            let last = slots.len() - 1;
            bytes.extend(
                polygons.iter().map(|&polygon| {
                    (instance.mesh.face_material(polygon) as usize).min(last) as u8
                }),
            );
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&bytes)?;
        blobs.push(base64::engine::general_purpose::STANDARD.encode(encoder.finish()?));
        triangles += indices.len();
        meshes.push(json!({
            "name": object.name,
            "vertices": instance.mesh.positions.len(),
            "triangles": indices.len(),
            "materials": slots
                .iter()
                .map(|id| material_index.get(id))
                .collect::<Vec<_>>(),
            "slotted": slotted,
        }));
    }

    let lights = lights(scene, &mut notes)?;
    let camera = camera(scene, options, aspect, &mut notes)?;
    let world = options.world.resolved(World::Constant);
    let world_json = match &world {
        World::Constant => json!({
            "kind": "constant",
            "color": scene.world.color.to_array(),
            "strength": scene.world.strength,
        }),
        World::Builtin { name } => json!({
            "kind": "builtin",
            "name": name.name(),
            "rotation": options.world.world_rotation.to_radians(),
            "strength": options.world.world_strength,
        }),
        World::Hdri { path } => json!({
            "kind": "hdri",
            "path": absolute(path),
            "rotation": options.world.world_rotation.to_radians(),
            "strength": options.world.world_strength,
        }),
    };
    if matches!(world, World::Hdri { .. }) {
        notes.push(
            "World: Meshmallow resamples HDRIs to 512 x 256 for Rendered; Cycles uses the full image"
                .into(),
        );
    }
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
            "view_transform": bridge_view(&options.view_transform, scene.render.view_transform),
            "show_lights": options.show_lights,
        },
        "render": {
            "exposure": scene.render.exposure,
            "max_bounces": scene.render.max_bounces,
            "indirect_clamp": options.indirect_clamp,
        },
        "materials": materials,
        "meshes": meshes,
        "lights": lights,
        "camera": camera,
        "world": world_json,
    });
    let scene_json = serde_json::to_string(&serde_json::to_string(&document)?)?;
    let mut blob_list = String::from("[\n");
    for blob in &blobs {
        blob_list.push_str("    \"");
        blob_list.push_str(blob);
        blob_list.push_str("\",\n");
    }
    blob_list.push(']');
    let post_json = serde_json::to_string(&post.unwrap_or_default())?;
    let script = TEMPLATE
        .replacen("__SCENE_JSON__", &scene_json, 1)
        .replacen("__MESH_BLOBS__", &blob_list, 1)
        .replacen("__POST_SCRIPT__", &post_json, 1);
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
        world: world.label(),
        command,
        notes,
    })
}

/// The Blender view for `--view-transform`. The default, `meshmallow`,
/// follows the scene, and Meshmallow's own names (`agx`, `aces`,
/// `standard`) pin a transform: AgX and Standard use Blender's own views
/// (Meshmallow's match them), and ACES gets Meshmallow's exact curve in
/// NumPy. Anything else is passed to Blender as a view name.
fn bridge_view(requested: &str, scene: meshmallow_core::ViewTransform) -> String {
    let view = if requested == "meshmallow" {
        scene
    } else if let Ok(view) = crate::render::View::from_str(requested, false) {
        view.into()
    } else {
        return requested.to_owned();
    };
    match view {
        meshmallow_core::ViewTransform::Agx => "AgX",
        meshmallow_core::ViewTransform::Standard => "Standard",
        meshmallow_core::ViewTransform::Aces => "meshmallow",
    }
    .to_owned()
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

/// Blender lights for every visible light object. Meshmallow lights shine
/// along local -Y and Blender's along local -Z; the axis change maps one to
/// the other, local X stays X and local Z becomes Blender's -Y, so an area
/// light's width is Blender's `size` and its height `size_y`. Object scale
/// stretches area lights in Meshmallow, so it is folded into the sizes and
/// dropped from the matrix.
fn lights(scene: &Scene, notes: &mut Vec<String>) -> Result<Vec<Value>> {
    let c = axes();
    let mut lights = Vec::new();
    for object in &scene.objects {
        let ObjectData::Light { light } = &object.data else {
            continue;
        };
        if !scene.is_drawn(object.id, Pass::Render) {
            continue;
        }
        let world = scene
            .world_transform(object.id)
            .context("Invalid light hierarchy")?;
        let (_, rotation, translation) = world.to_scale_rotation_translation();
        let rigid = Mat4::from_rotation_translation(rotation, translation);
        let matrix = c * rigid * c.inverse();
        let mut spec = Map::new();
        spec.insert("name".into(), json!(object.name));
        spec.insert("color".into(), json!(light.color.to_array()));
        spec.insert("energy".into(), json!(light.energy));
        spec.insert("matrix".into(), json!(row_major(matrix)));
        match light.kind {
            LightKind::Point => {
                spec.insert("type".into(), json!("POINT"));
                spec.insert("radius".into(), json!(light.radius));
            }
            LightKind::Spot => {
                spec.insert("type".into(), json!("SPOT"));
                spec.insert("radius".into(), json!(light.radius));
                spec.insert("spot_size".into(), json!(light.spot_angle));
                spec.insert("spot_blend".into(), json!(light.spot_blend));
            }
            LightKind::Sun => {
                spec.insert("type".into(), json!("SUN"));
                spec.insert("angle".into(), json!(light.sun_angle));
            }
            LightKind::Area => {
                let width = light.width * world.transform_vector3(Vec3::X).length();
                let height = light.height * world.transform_vector3(Vec3::Z).length();
                let square = (width - height).abs() <= 1.0e-6 * width.max(height);
                let shape = match (light.shape, square) {
                    (AreaShape::Rectangle, true) => "SQUARE",
                    (AreaShape::Rectangle, false) => "RECTANGLE",
                    (AreaShape::Disk, true) => "DISK",
                    (AreaShape::Disk, false) => "ELLIPSE",
                };
                spec.insert("type".into(), json!("AREA"));
                spec.insert("shape".into(), json!(shape));
                spec.insert("size".into(), json!(width));
                spec.insert("size_y".into(), json!(height));
            }
            _ => {
                notes.push(format!("Light `{}` has an unsupported type", object.name));
                continue;
            }
        }
        lights.push(Value::Object(spec));
    }
    Ok(lights)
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
/// The third list is each kept triangle's polygon.
pub fn corner_normals(mesh: &Mesh) -> (Vec<[u32; 3]>, Vec<[Vec3; 3]>, Vec<usize>) {
    let (indices, polygons): (Vec<[u32; 3]>, Vec<usize>) =
        mesh.triangles_with_faces().into_iter().unzip();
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
    let mut kept = Vec::with_capacity(indices.len());
    for ((face, geometric), polygon) in indices.into_iter().zip(face_normals).zip(polygons) {
        if geometric.length_squared() < 0.5 {
            continue;
        }
        kept.push(polygon);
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
    (triangles, normals, kept)
}

/// One material for Cycles: Principled BSDF inputs and the node setups the
/// script adds around it.
#[derive(Debug, Default)]
pub struct Principled {
    pub inputs: Map<String, Value>,
    /// Interior medium: Volume Absorption and Volume Scatter.
    pub volume: Option<Value>,
    /// Two-sided emission sampling.
    pub emissive: bool,
    /// Connect a radial tangent (Blender's default) so anisotropy applies.
    pub tangent: bool,
    /// Thin-film weight below 1: mix with a film-free copy.
    pub film_weight: Option<f64>,
    /// Thin-walled transmission: a reflecting Principled plus a transparent
    /// slab instead of refraction.
    pub thin_walled: Option<Value>,
    /// Dispersion: three glass lobes at the channels' mean wavelengths.
    pub dispersion: Option<Value>,
    pub notes: Vec<String>,
}

impl Principled {
    fn to_json(&self, name: &str) -> Value {
        json!({
            "name": name,
            "inputs": self.inputs,
            "volume": self.volume,
            "emissive": self.emissive,
            "tangent": self.tangent,
            "film_weight": self.film_weight,
            "thin_walled": self.thin_walled,
            "dispersion": self.dispersion,
            // Meshmallow compensates multiple scattering on metals and
            // normalizes rough transmission, so it keeps the energy that
            // single-scatter GGX loses at high roughness.
            "distribution": "MULTI_GGX",
            "subsurface_method": "RANDOM_WALK",
        })
    }
}

fn f(v: f32) -> f64 {
    f64::from(v)
}

fn rgb(v: Vec3) -> [f64; 3] {
    v.to_array().map(f)
}

fn lerp3(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0))
}

/// OpenPBR roughness and anisotropy as GGX alphas along the tangent and
/// bitangent, as Meshmallow computes them.
fn openpbr_alphas(roughness: f64, anisotropy: f64) -> (f64, f64) {
    let r = roughness.clamp(0.0, 1.0);
    let a = anisotropy.clamp(0.0, 1.0);
    let at = r * r * (2.0 / (1.0 + (1.0 - a) * (1.0 - a))).sqrt();
    (at.max(ALPHA_MIN), ((1.0 - a) * at).max(ALPHA_MIN))
}

/// Principled roughness and anisotropy giving Meshmallow's alphas. Cycles
/// uses alpha_x = r^2 / s and alpha_y = r^2 s with s = sqrt(1 - 0.9 a), so
/// a = (1 - ratio) / 0.9 and r^2 = sqrt(alpha_x alpha_y). Ratios below 0.1
/// cannot be reached; those keep the tangent alpha.
fn principled_anisotropy(roughness: f64, anisotropy: f64) -> (f64, f64, bool) {
    let (at, ab) = openpbr_alphas(roughness, anisotropy);
    let ratio = ab / at;
    if ratio >= 0.1 {
        ((at * ab).sqrt().sqrt(), (1.0 - ratio) / 0.9, false)
    } else {
        ((at * 0.1_f64.sqrt()).sqrt(), 1.0, true)
    }
}

/// An IOR whose F0 is `weight` times that of `ior`, as Meshmallow's
/// specular weight.
fn weighted_ior(ior: f64, weight: f64) -> f64 {
    if weight >= 1.0 {
        return ior;
    }
    let f0 = ((ior - 1.0) / (ior + 1.0)).powi(2);
    let r = (f0 * weight.max(0.0)).min(0.9999).sqrt();
    (1.0 + r) / (1.0 - r)
}

/// Principled Subsurface Radius (to be multiplied by Subsurface Scale =
/// `subsurface_radius`) giving Meshmallow's random-walk mean free path.
/// Meshmallow walks with extinction 1 / (r s(a)), s(a) = 1.9 - a +
/// 3.5 (a - 0.8)^2 per channel of the subsurface color (Chiang et al. 2016);
/// Cycles' Random Walk scales the radius by 1 / (4 pi) and uses it as the
/// mean free path. So each channel's radius is 4 pi s(a) times its scale.
fn subsurface_radius(radius_scale: [f64; 3], color: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| {
        let a = color[i].clamp(0.0, 1.0);
        let s = 1.9 - a + 3.5 * (a - 0.8) * (a - 0.8);
        4.0 * std::f64::consts::PI * s * radius_scale[i].max(0.0)
    })
}

fn dielectric_fresnel_average(eta: f64) -> f64 {
    (eta - 1.0) / (4.08567 + 1.00071 * eta)
}

/// Cauchy IOR through n_d at 587.56 nm with Abbe number `abbe`, as
/// Meshmallow's dispersion.
fn cauchy_ior(nd: f64, abbe: f64, wavelength_nm: f64) -> f64 {
    let b = (nd - 1.0) / (abbe * (1.0 / (0.48613 * 0.48613) - 1.0 / (0.65627 * 0.65627)));
    let a = nd - b / (0.58756 * 0.58756);
    let l = wavelength_nm * 1e-3;
    (a + b / (l * l)).max(1.01)
}

/// Meshmallow's wavelength to linear sRGB weights (Wyman et al. 2013 CIE
/// fit), used to find each channel's response-weighted IOR.
fn wavelength_rgb(l: f64) -> [f64; 3] {
    let lobe = |mu: f64, s1: f64, s2: f64| {
        let t = (l - mu) / if l < mu { s1 } else { s2 };
        (-0.5 * t * t).exp()
    };
    let x = 1.056 * lobe(599.8, 37.9, 31.0) + 0.362 * lobe(442.0, 16.0, 26.7)
        - 0.065 * lobe(501.1, 20.4, 26.2);
    let y = 0.821 * lobe(568.8, 46.9, 40.5) + 0.286 * lobe(530.9, 16.3, 31.1);
    let z = 1.217 * lobe(437.0, 11.8, 36.0) + 0.681 * lobe(459.0, 26.0, 13.8);
    [
        3.2404542 * x - 1.5371385 * y - 0.4985314 * z,
        -0.9692660 * x + 1.8760108 * y + 0.0415560 * z,
        0.0556434 * x - 0.2040259 * y + 1.0572252 * z,
    ]
}

/// The IOR of each RGB channel: the dispersive IOR averaged over
/// 380 to 720 nm, weighted by that channel's positive response.
fn channel_iors(nd: f64, abbe: f64) -> [f64; 3] {
    let mut sum = [0.0; 3];
    let mut weight = [0.0; 3];
    for step in 0..341 {
        let l = 380.0 + f64::from(step);
        let n = cauchy_ior(nd, abbe, l);
        let w = wavelength_rgb(l);
        for c in 0..3 {
            let w = w[c].max(0.0);
            sum[c] += n * w;
            weight[c] += w;
        }
    }
    [0, 1, 2].map(|c| sum[c] / weight[c].max(1e-12))
}

/// Map an OpenPBR material to Principled BSDF v2 inputs and node setups.
/// Legacy materials (classic `metallic`, `roughness`, `ior`, `emission`, the
/// Glass shader) arrive already converted by `Material`'s loader.
pub fn principled(material: &Material) -> Principled {
    let mut out = Principled::default();
    let set = |out: &mut Principled, name: &str, value: Value| {
        out.inputs.insert(name.into(), value);
    };
    let m = material;
    let metallic = f(m.resolved_metalness());
    let (transmission, transmission_color) = m.resolved_transmission();
    let transmission = f(transmission);
    let base = rgb(m.base_color * m.base_weight);
    let mut base_color = base;

    // Specular roughness, roughened by the coat as OpenPBR prescribes
    // (Cycles' coat does not roughen the base).
    let mut roughness = f(m.specular_roughness).max(ROUGHNESS_MIN);
    let coat = f(m.coat_weight);
    if coat > 0.0 {
        let rc = f(m.coat_roughness);
        let coated = (roughness.powi(4) + 2.0 * rc.powi(4)).powf(0.25).min(1.0);
        roughness += (coated - roughness) * coat;
    }
    let anisotropy = f(m.specular_roughness_anisotropy);
    if anisotropy > 0.0 {
        let (r, a, clamped) = principled_anisotropy(roughness, anisotropy);
        set(&mut out, "Roughness", json!(r));
        set(&mut out, "Anisotropic", json!(a));
        let turns = f(m.geometry_tangent_rotation) / std::f64::consts::TAU;
        set(
            &mut out,
            "Anisotropic Rotation",
            json!(turns.rem_euclid(1.0)),
        );
        out.tangent = true;
        if clamped {
            out.notes.push(format!(
                "anisotropy {anisotropy} exceeds Principled's range; its bitangent roughness is higher in Cycles"
            ));
        }
    } else {
        set(&mut out, "Roughness", json!(roughness));
    }
    set(&mut out, "Metallic", json!(metallic));
    // Specular weight scales F0 below 1 (Meshmallow ignores more), folded
    // into the IOR as Meshmallow does so transmission sees it too. Under a
    // coat the base reflects against the coat, not air: Meshmallow uses the
    // relative IOR there, Cycles would keep the air IOR.
    let eta = weighted_ior(f(m.specular_ior), f(m.specular_weight));
    let opaque_eta = if coat > 0.0 {
        let coat_eta = f(m.coat_ior).max(1.01);
        let relative = if eta >= coat_eta {
            eta / coat_eta
        } else {
            coat_eta / eta
        };
        eta + (relative - eta) * coat.min(1.0)
    } else {
        eta
    };
    set(
        &mut out,
        "IOR",
        json!(if transmission > 0.0 { eta } else { opaque_eta }),
    );
    set(&mut out, "Specular IOR Level", json!(0.5));
    set(
        &mut out,
        "Diffuse Roughness",
        json!(f(m.base_diffuse_roughness)),
    );
    set(&mut out, "Specular Tint", json!(rgb(m.specular_color)));

    // Transmission. Principled tints refraction with the base color; with
    // a depth the color is absorbed inside instead of at the interface.
    if transmission > 0.0 {
        let depth = f(m.transmission_depth);
        let interface_tint = if depth > 0.0 {
            [1.0; 3]
        } else {
            rgb(transmission_color)
        };
        // Transmission applies to the dielectric part only.
        let dielectric_weight = transmission * (1.0 - metallic);
        if m.geometry_thin_walled {
            // A thin slab: no refraction and no interior. The script adds a
            // transparent lobe for (1 - F) / (1 + F) beside Principled's
            // reflection, with the Fresnel IOR kept on back faces so both
            // sides behave alike.
            out.thin_walled = Some(json!({
                "ior": eta,
                "tint": interface_tint,
                "weight": dielectric_weight,
            }));
            base_color = base.map(|c| c * (1.0 - transmission));
            set(&mut out, "Transmission Weight", json!(0.0));
        } else if m.transmission_dispersion_scale > 0.0 {
            // Principled has no dispersion: the script mixes in three glass
            // lobes, one per RGB channel at that channel's mean IOR.
            let abbe = f(m.transmission_dispersion_abbe_number / m.transmission_dispersion_scale);
            out.dispersion = Some(json!({
                "iors": channel_iors(f(m.specular_ior), abbe),
                "tint": interface_tint,
                "weight": dielectric_weight,
                "roughness": f(m.specular_roughness).max(ROUGHNESS_MIN),
            }));
            out.notes.push(format!(
                "dispersion (Abbe {abbe:.1}) is three glass lobes at the RGB channels' mean IOR; Meshmallow samples a continuous spectrum"
            ));
            set(&mut out, "Transmission Weight", json!(0.0));
        } else {
            set(&mut out, "Transmission Weight", json!(transmission));
            // Meshmallow tints each crossing; Principled tints each crossing
            // by the square root of the base color.
            base_color = lerp3(base, interface_tint.map(|c| c * c), transmission);
        }
        if !m.geometry_thin_walled {
            if depth > 0.0 {
                out.volume = medium(m);
            } else if m.transmission_scatter.max_element() > 0.0 {
                out.notes.push(
                    "transmission_scatter needs transmission_depth above 0; ignored as in Meshmallow"
                        .into(),
                );
            }
        }
    }

    // Subsurface: Principled scatters with the base color.
    let subsurface = f(m.subsurface_weight);
    if subsurface > 0.0 {
        set(&mut out, "Subsurface Weight", json!(subsurface));
        base_color = lerp3(base_color, rgb(m.subsurface_color), subsurface);
        set(&mut out, "Subsurface Scale", json!(f(m.subsurface_radius)));
        set(
            &mut out,
            "Subsurface Radius",
            json!(subsurface_radius(
                rgb(m.subsurface_radius_scale),
                rgb(m.subsurface_color)
            )),
        );
        let anisotropy = f(m.subsurface_scatter_anisotropy);
        set(&mut out, "Subsurface Anisotropy", json!(anisotropy));
        if anisotropy < 0.0 {
            out.notes.push(format!(
                "subsurface_scatter_anisotropy {anisotropy} is clamped to 0 by Cycles"
            ));
        }
        if m.geometry_thin_walled {
            out.notes.push(
                "thin-walled subsurface is diffuse transmission in Meshmallow; Cycles scatters inside"
                    .into(),
            );
        }
    }

    // Coat. Cycles layers it by albedo and tints, but does not darken the
    // base by internal reflection; fold OpenPBR's darkening into the base
    // color, which is exact for the diffuse part and close for metals.
    if coat > 0.0 {
        set(&mut out, "Coat Weight", json!(coat));
        set(&mut out, "Coat Tint", json!(rgb(m.coat_color)));
        set(
            &mut out,
            "Coat Roughness",
            json!(f(m.coat_roughness).max(ALPHA_MIN.sqrt())),
        );
        set(&mut out, "Coat IOR", json!(f(m.coat_ior)));
        let darkening = f(m.coat_darkening);
        if darkening > 0.0 {
            let eta = f(m.coat_ior).max(1.01);
            let k = 1.0 - (1.0 - dielectric_fresnel_average(eta)) / (eta * eta);
            base_color = [0, 1, 2].map(|i| {
                let delta = (1.0 - k) / (1.0 - k * base[i].clamp(0.0, 1.0));
                base_color[i] * (1.0 + (delta - 1.0) * darkening * coat.min(1.0))
            });
        }
        if m.coat_roughness_anisotropy > 0.0 {
            out.notes
                .push("coat anisotropy is not mapped: Blender's coat is isotropic".into());
        }
    }

    // Fuzz is Principled sheen; both use the Zeltner 2022 microfiber model.
    let fuzz = f(m.fuzz_weight);
    if fuzz > 0.0 {
        set(&mut out, "Sheen Weight", json!(fuzz));
        set(&mut out, "Sheen Tint", json!(rgb(m.fuzz_color)));
        set(
            &mut out,
            "Sheen Roughness",
            json!(f(m.fuzz_roughness).max(FUZZ_ROUGHNESS_MIN)),
        );
    }

    // Thin film: OpenPBR thickness is micrometres, Blender's nanometres.
    let film = f(m.thin_film_weight);
    if film > 0.0 {
        set(
            &mut out,
            "Thin Film Thickness",
            json!(f(m.thin_film_thickness) * 1000.0),
        );
        set(&mut out, "Thin Film IOR", json!(f(m.thin_film_ior)));
        if film < 1.0 {
            out.film_weight = Some(film);
        }
    }

    // Emission is linear radiance: color times strength.
    let radiance = rgb(m.emission());
    let strength = radiance.iter().copied().fold(0.0, f64::max);
    if strength > 0.0 {
        set(
            &mut out,
            "Emission Color",
            json!(radiance.map(|c| c / strength)),
        );
        set(&mut out, "Emission Strength", json!(strength));
        out.emissive = true;
    }
    if m.geometry_opacity < 1.0 {
        set(&mut out, "Alpha", json!(f(m.geometry_opacity)));
    }
    if m.shader == ShaderKind::Custom {
        out.notes.push(
            "custom shader code cannot run in Cycles; its OpenPBR values are used (see --post)"
                .into(),
        );
    }
    if m.textures.iter().any(Option::is_some) {
        out.notes
            .push("embedded textures are not exported; flat factors are used".into());
    }
    out.inputs.insert(
        "Base Color".into(),
        json!(base_color.map(|c| c.clamp(0.0, 1.0))),
    );
    out
}

/// The interior medium of a transmissive material with a depth: Beer-Lambert
/// absorption so transmittance equals `transmission_color` after
/// `transmission_depth`, plus Henyey-Greenstein scattering of coefficient
/// `transmission_scatter / transmission_depth`, as Meshmallow's medium.
/// Cycles' absorption is density * (1 - color) and its scattering density *
/// color per channel.
fn medium(m: &Material) -> Option<Value> {
    let depth = f(m.transmission_depth).max(1e-6);
    let (_, color) = m.resolved_transmission();
    let sigma_a = rgb(color).map(|c| -(c.max(1e-4)).ln() / depth);
    let sigma_s = rgb(m.transmission_scatter).map(|s| s.max(0.0) / depth);
    let mut volume = Map::new();
    let absorption = sigma_a.iter().copied().fold(0.0, f64::max);
    if absorption > 0.0 {
        volume.insert(
            "absorption".into(),
            json!({
                "color": sigma_a.map(|s| 1.0 - s / absorption),
                "density": absorption,
            }),
        );
    }
    let scattering = sigma_s.iter().copied().fold(0.0, f64::max);
    if scattering > 0.0 {
        volume.insert(
            "scatter".into(),
            json!({
                "color": sigma_s.map(|s| s / scattering),
                "density": scattering,
                "anisotropy": f(m.transmission_scatter_anisotropy).clamp(-0.9, 0.9),
            }),
        );
    }
    (!volume.is_empty()).then_some(Value::Object(volume))
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::{MaterialPreset, Primitive};

    fn material(json: Value) -> Material {
        serde_json::from_value(json).expect("a material")
    }

    #[test]
    fn view_transform_follows_the_scene_or_a_pinned_name() {
        use meshmallow_core::ViewTransform;
        // `meshmallow` follows the scene; ACES is the exact NumPy curve.
        assert_eq!(bridge_view("meshmallow", ViewTransform::Agx), "AgX");
        assert_eq!(bridge_view("meshmallow", ViewTransform::Aces), "meshmallow");
        // Meshmallow's own names pin a transform whatever the scene says.
        assert_eq!(bridge_view("aces", ViewTransform::Agx), "meshmallow");
        assert_eq!(bridge_view("agx", ViewTransform::Aces), "AgX");
        assert_eq!(bridge_view("standard", ViewTransform::Agx), "Standard");
        // Anything else is a Blender view name.
        assert_eq!(bridge_view("ACES 1.3", ViewTransform::Agx), "ACES 1.3");
    }

    #[test]
    fn classic_materials_map_to_principled() {
        // A pre-OpenPBR material loads through the classic names.
        let gold = principled(&material(json!({
            "base_color": [1.0, 0.766, 0.336], "metallic": 1.0, "roughness": 0.0,
            "ior": 1.5, "emission": [0, 0, 0], "shader": "pbr"
        })));
        assert_eq!(gold.inputs["Metallic"], json!(1.0));
        assert_eq!(gold.inputs["Roughness"], json!(ROUGHNESS_MIN));
        assert!(!gold.emissive);
        let glass = principled(&Material::glass());
        assert_eq!(glass.inputs["Transmission Weight"], json!(1.0));
        assert_eq!(glass.inputs["Metallic"], json!(0.0));
        let lamp = principled(&material(
            json!({"base_color": [1, 1, 1], "emission": [12.0, 10.5, 9.0]}),
        ));
        assert_eq!(lamp.inputs["Emission Strength"], json!(12.0));
        assert!(lamp.emissive);
    }

    #[test]
    fn openpbr_fields_map() {
        let m = Material {
            base_color: Vec3::new(0.8, 0.2, 0.1),
            base_weight: 0.5,
            base_metalness: 0.25,
            specular_roughness: 0.4,
            specular_ior: 1.45,
            fuzz_weight: 0.5,
            fuzz_roughness: 0.3,
            thin_film_weight: 1.0,
            thin_film_thickness: 0.45,
            ..Material::default()
        };
        let mapped = principled(&m);
        let inputs = &mapped.inputs;
        let base = inputs["Base Color"].as_array().unwrap();
        assert!((base[0].as_f64().unwrap() - 0.4).abs() < 1e-6);
        assert_eq!(inputs["Metallic"], json!(f(0.25)));
        assert_eq!(inputs["Specular IOR Level"], json!(0.5));
        assert_eq!(inputs["Sheen Weight"], json!(0.5));
        assert!((inputs["Thin Film Thickness"].as_f64().unwrap() - 450.0).abs() < 1e-3);
        assert!(mapped.film_weight.is_none());
        assert!(!inputs.contains_key("Subsurface Weight"));
        assert!(!inputs.contains_key("Coat Weight"));
        assert!(!mapped.emissive);
    }

    #[test]
    fn subsurface_radius_keeps_meshmallows_mean_free_path() {
        let m = Material {
            subsurface_weight: 1.0,
            subsurface_color: Vec3::new(0.8, 0.2, 1.0),
            subsurface_radius: 0.1,
            subsurface_radius_scale: Vec3::new(1.0, 0.5, 0.25),
            ..Material::default()
        };
        let inputs = principled(&m).inputs;
        let radius: Vec<f64> = serde_json::from_value(inputs["Subsurface Radius"].clone()).unwrap();
        let scale = inputs["Subsurface Scale"].as_f64().unwrap();
        // Meshmallow's mean free path: r * scale * s(a).
        let s = |a: f64| 1.9 - a + 3.5 * (a - 0.8) * (a - 0.8);
        let meshmallow = [0.1 * s(0.8), 0.05 * s(0.2), 0.025 * s(1.0)];
        for (channel, (radius, expected)) in radius.iter().zip(meshmallow).enumerate() {
            // Cycles' Random Walk uses radius * scale / (4 pi).
            let cycles = radius * scale / (4.0 * std::f64::consts::PI);
            assert!(
                (cycles - expected).abs() < 1e-6,
                "channel {channel}: {cycles}"
            );
        }
    }

    #[test]
    fn every_preset_maps_with_its_lobes() {
        for preset in MaterialPreset::ALL {
            let mapped = principled(&preset.material());
            let base = mapped.inputs["Base Color"].as_array().unwrap();
            assert!(
                base.iter()
                    .all(|c| (0.0..=1.0).contains(&c.as_f64().unwrap()))
            );
            match preset {
                MaterialPreset::CarPaint | MaterialPreset::Ceramic => {
                    assert_eq!(mapped.inputs["Coat Weight"], json!(1.0))
                }
                MaterialPreset::Velvet => assert_eq!(mapped.inputs["Sheen Weight"], json!(1.0)),
                MaterialPreset::Jade | MaterialPreset::Wax | MaterialPreset::Skin => {
                    assert_eq!(mapped.inputs["Subsurface Weight"], json!(1.0))
                }
                MaterialPreset::BrushedAluminum => assert!(mapped.tangent),
                MaterialPreset::SoapBubble => assert!(mapped.thin_walled.is_some()),
                MaterialPreset::DispersiveCrystal => {
                    let iors = mapped.dispersion.unwrap()["iors"].clone();
                    let iors: Vec<f64> = serde_json::from_value(iors).unwrap();
                    // Blue bends more than red, around n_d = 1.75.
                    assert!(iors[2] > iors[1] && iors[1] > iors[0]);
                    assert!((iors[1] - 1.75).abs() < 0.02, "{iors:?}");
                }
                MaterialPreset::OilSlick => {
                    assert!(mapped.inputs["Thin Film Thickness"].as_f64().unwrap() > 400.0)
                }
                _ => {}
            }
        }
    }

    #[test]
    fn anisotropy_keeps_meshmallows_alphas() {
        for (r, a) in [(0.35, 0.85), (0.5, 0.3), (0.2, 0.6)] {
            let (at, ab) = openpbr_alphas(r, a);
            let (rb, ab_blender, clamped) = principled_anisotropy(r, a);
            assert!(!clamped);
            let aspect = (1.0 - 0.9 * ab_blender).sqrt();
            let (ax, ay) = (rb * rb / aspect, rb * rb * aspect);
            assert!((ax - at).abs() < 1e-9 && (ay - ab).abs() < 1e-9);
        }
        assert!(principled_anisotropy(0.4, 0.95).2);
    }

    #[test]
    fn media_follow_transmission_depth_and_scatter() {
        let fog = Material {
            transmission_weight: 1.0,
            transmission_color: Vec3::splat(0.5),
            transmission_depth: 2.0,
            transmission_scatter: Vec3::new(0.4, 0.4, 0.2),
            transmission_scatter_anisotropy: 0.3,
            specular_ior: 1.01,
            ..Material::default()
        };
        let volume = principled(&fog).volume.unwrap();
        let absorption = volume["absorption"]["density"].as_f64().unwrap();
        assert!((absorption - 0.5_f64.ln().abs() / 2.0).abs() < 1e-6);
        assert!((volume["scatter"]["density"].as_f64().unwrap() - 0.2).abs() < 1e-6);
        let color: Vec<f64> = serde_json::from_value(volume["scatter"]["color"].clone()).unwrap();
        assert!((color[2] - 0.5).abs() < 1e-6);
        assert!((volume["scatter"]["anisotropy"].as_f64().unwrap() - 0.3).abs() < 1e-6);
    }

    #[test]
    fn corner_normals_keep_cube_creases_and_smooth_spheres() {
        let (triangles, normals, _) = corner_normals(&Mesh::primitive(Primitive::Cube));
        assert_eq!(triangles.len(), 12);
        for (triangle, corners) in triangles.iter().zip(&normals) {
            let mesh = Mesh::primitive(Primitive::Cube);
            let [a, b, c] = triangle.map(|i| mesh.positions[i as usize]);
            let face = (b - a).cross(c - a).normalize();
            assert!(corners.iter().all(|n| n.abs_diff_eq(face, 1e-5)));
        }
        let sphere = Mesh::primitive(Primitive::Sphere);
        let (triangles, normals, _) = corner_normals(&sphere);
        for (triangle, corners) in triangles.iter().zip(&normals) {
            for (index, normal) in triangle.iter().zip(corners) {
                let radial = sphere.positions[*index as usize].normalize();
                assert!(normal.dot(radial) > 0.99);
            }
        }
    }

    #[test]
    fn lights_keep_shape_size_and_cone() {
        use meshmallow_core::ops::{AddKind, AddOp, LightType, Op, apply};
        let mut scene = Scene::empty();
        for (name, light, values) in [
            (
                "Soft",
                LightType::Area,
                json!({"light.width": 2.0, "light.height": 0.5, "light.shape": "disk",
                       "transform.scale": [2, 1, 1]}),
            ),
            (
                "Cone",
                LightType::Spot,
                json!({"light.spot_blend": 0.4, "light.spot_angle": 0.6}),
            ),
            ("Sun", LightType::Sun, json!({"light.sun_angle": 0.05})),
        ] {
            apply(
                &mut scene,
                &Op::Add(AddOp {
                    kind: AddKind::Light,
                    name: Some(name.into()),
                    light: Some(light),
                    at: Some([0.0, 3.0, 0.0]),
                    look_at: Some([0.0, 0.0, 0.0]),
                    values: values.as_object().unwrap().clone(),
                    ..AddOp::default()
                }),
            )
            .unwrap();
        }
        let mut notes = Vec::new();
        let lights = lights(&scene, &mut notes).unwrap();
        assert!(notes.is_empty());
        let soft = &lights[0];
        assert_eq!(soft["shape"], "ELLIPSE");
        assert!((soft["size"].as_f64().unwrap() - 4.0).abs() < 1e-5);
        assert!((soft["size_y"].as_f64().unwrap() - 0.5).abs() < 1e-5);
        assert_eq!(lights[1]["spot_blend"], json!(f(0.4)));
        assert_eq!(lights[2]["angle"], json!(f(0.05)));
        // Aimed straight down: Blender's local -Z is world -Z (Meshmallow -Y).
        let m: Vec<f64> = serde_json::from_value(lights[2]["matrix"].clone()).unwrap();
        let minus_z = [-m[2], -m[6], -m[10]];
        assert!((minus_z[2] + 1.0).abs() < 1e-5, "{minus_z:?}");
    }

    #[test]
    fn axis_conversion_maps_y_up_to_z_up() {
        let c = axes();
        assert!(c.transform_vector3(Vec3::Y).abs_diff_eq(Vec3::Z, 1e-6));
        assert!(c.transform_vector3(Vec3::Z).abs_diff_eq(Vec3::NEG_Y, 1e-6));
        assert!(c.transform_vector3(Vec3::X).abs_diff_eq(Vec3::X, 1e-6));
    }
}
