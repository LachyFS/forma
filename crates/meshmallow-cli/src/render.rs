//! Headless rendering through `meshmallow-render`.
//!
//! Two things the editor does not need are done here, on a render-only copy
//! of the scene that is never saved:
//!
//! * `--camera NAME` turns a camera object into the scene's view camera,
//!   the only camera the renderer reads.
//! * Light objects become emissive proxy geometry, because the path tracer
//!   samples mesh emission only. A point light becomes a sphere of its
//!   radius, an area light a disk with a black backing (so it emits from
//!   its front only, like Blender's), and a sun a distant disk of its
//!   angular diameter. Spot lights are skipped. Radiance follows Blender's
//!   definitions, so the Blender bridge's native lights match: see
//!   `docs/CLI.md`.
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use glam::{Quat, Vec3};
use meshmallow_core::{Camera, LightKind, Material, Mesh, ObjectData, Primitive, Scene, ops};
use meshmallow_render::{
    Backend, Denoiser, PreviewSettings, RenderMode, RenderSettings, Renderer, StudioLight,
};
use serde::{Deserialize, Serialize};
use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Highest emission the core material validator accepts.
const MAX_RADIANCE: f32 = 1.0e6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Progressive path tracing (the reference mode).
    #[default]
    Rendered,
    /// Material Preview: one-frame image-based lighting.
    Preview,
    Solid,
    Wireframe,
}

impl Mode {
    fn render_mode(self) -> RenderMode {
        match self {
            Self::Rendered => RenderMode::Rendered,
            Self::Preview => RenderMode::MaterialPreview,
            Self::Solid => RenderMode::Solid,
            Self::Wireframe => RenderMode::Wireframe,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    #[default]
    Studio,
    Courtyard,
    Sunset,
}

/// Display transform from scene-linear light to the PNG.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum View {
    /// Blender's default filmic look: bright colours fade softly to white.
    Agx,
    /// The punchier filmic curve of earlier Meshmallow versions.
    Aces,
    /// Plain sRGB; bright light clips.
    Standard,
}

impl From<View> for meshmallow_core::ViewTransform {
    fn from(view: View) -> Self {
        match view {
            View::Agx => Self::Agx,
            View::Aces => Self::Aces,
            View::Standard => Self::Standard,
        }
    }
}

#[derive(Args, Clone, Debug)]
pub struct Options {
    #[arg(long, default_value_t = 1280)]
    pub width: u32,
    #[arg(long, default_value_t = 720)]
    pub height: u32,
    /// Samples per pixel (default: the scene's render.max_samples).
    #[arg(long)]
    pub samples: Option<u32>,
    #[arg(long, value_enum, default_value_t = Mode::Rendered)]
    pub mode: Mode,
    /// `view` for the scene's view camera, or a camera object's name.
    #[arg(long, default_value = "view")]
    pub camera: String,
    /// auto, wgpu, native-metal, metal, dx12 or vulkan.
    #[arg(long, default_value = "auto")]
    pub backend: String,
    /// Denoise with Open Image Denoise (needs the OIDN runtime).
    #[arg(long)]
    pub denoise: bool,
    /// Exposure in stops (default: the scene's render.exposure).
    #[arg(long, allow_hyphen_values = true)]
    pub exposure: Option<f32>,
    /// Path length limit (default: the scene's render.max_bounces).
    #[arg(long)]
    pub bounces: Option<u32>,
    /// Ignore light objects instead of rendering emissive proxies.
    #[arg(long)]
    pub no_light_proxies: bool,
    /// Draw the ground grid (preview, solid and wireframe).
    #[arg(long)]
    pub grid: bool,
    /// Outline part edges and mesh creases (solid and preview).
    #[arg(long)]
    pub edges: bool,
    /// Material Preview lighting.
    #[arg(long, value_enum, default_value_t = Environment::Studio)]
    pub environment: Environment,
    /// View transform (default: the scene's render.view_transform).
    #[arg(long, value_enum)]
    pub view_transform: Option<View>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            samples: None,
            mode: Mode::Rendered,
            camera: "view".into(),
            backend: "auto".into(),
            denoise: false,
            exposure: None,
            bounces: None,
            no_light_proxies: false,
            grid: false,
            edges: false,
            environment: Environment::Studio,
            view_transform: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub output: PathBuf,
    pub width: u32,
    pub height: u32,
    pub mode: &'static str,
    pub samples: u32,
    /// Wall time of the sampling loop.
    pub seconds: f64,
    /// Renderer start-up, scene upload and PNG writing.
    pub setup_seconds: f64,
    pub gpu_ms_per_sample: f64,
    pub backend: String,
    pub device: String,
    pub camera: String,
    pub denoised: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

pub fn render(scene: Scene, output: &Path, options: &Options) -> Result<Report> {
    let started = Instant::now();
    ensure!(
        (1..=8192).contains(&options.width) && (1..=8192).contains(&options.height),
        "Width and height must be 1 to 8192 pixels"
    );
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure!(
            parent.is_dir(),
            "Folder {} does not exist",
            parent.display()
        );
    }
    let samples = options.samples.unwrap_or(scene.render.max_samples);
    ensure!(
        (1..=65_536).contains(&samples),
        "Samples must be 1 to 65536"
    );
    let aspect = options.width as f32 / options.height as f32;
    let (scene, mut notes) = prepare(scene, options, aspect)?;
    let backend: Backend = options.backend.parse()?;
    let mut renderer = Renderer::with_backend(backend)?;
    let mode = options.mode.render_mode();
    let settings = RenderSettings {
        mode,
        width: options.width,
        height: options.height,
        max_samples: samples,
        max_bounces: options
            .bounces
            .unwrap_or(scene.render.max_bounces)
            .clamp(1, 32),
        exposure: options.exposure.unwrap_or(scene.render.exposure),
        show_grid: options.grid,
        selected: None,
        show_edges: options.edges,
        preview: PreviewSettings {
            studio: match options.environment {
                Environment::Studio => StudioLight::Studio,
                Environment::Courtyard => StudioLight::Courtyard,
                Environment::Sunset => StudioLight::Sunset,
            },
            ..PreviewSettings::default()
        },
        denoise: scene.render.denoise,
        view_transform: options
            .view_transform
            .map_or(scene.render.view_transform, Into::into),
        path_tracing: meshmallow_render::PathTracingSettings {
            indirect_clamp: scene.render.indirect_clamp,
            noise_threshold: scene.render.noise_threshold,
            ..Default::default()
        },
        ..RenderSettings::default()
    };
    let target = if mode.progressive() { samples } else { 1 };
    let setup = started.elapsed().as_secs_f64();
    let sampling = Instant::now();
    let mut gpu_ms = 0.0;
    let frame = loop {
        let frame = renderer.render(&scene, &settings, 1)?;
        gpu_ms += frame.elapsed_ms;
        if frame.samples >= target || frame.converged {
            break frame;
        }
    };
    let seconds = sampling.elapsed().as_secs_f64();
    if let Some(error) = &frame.shader_error {
        notes.push(format!("Custom shader fell back to PBR: {error}"));
    }
    let writing = Instant::now();
    if options.denoise {
        ensure!(
            mode == RenderMode::Rendered,
            "Denoising applies to --mode rendered"
        );
        let mut denoiser = Denoiser::new().context(
            "Open Image Denoise is unavailable · run scripts/setup-denoiser.py or render without --denoise",
        )?;
        renderer.export_denoised_png(output, &mut denoiser)?;
    } else {
        renderer.export_png(output)?;
    }
    if frame.width() != options.width || frame.height() != options.height {
        notes.push(format!(
            "The renderer rounded the image to {}x{}",
            frame.width(),
            frame.height()
        ));
    }
    Ok(Report {
        output: output.to_path_buf(),
        width: frame.width(),
        height: frame.height(),
        mode: mode.label(),
        samples: frame.samples,
        seconds: round(seconds),
        setup_seconds: round(setup + writing.elapsed().as_secs_f64()),
        gpu_ms_per_sample: round(gpu_ms / f64::from(frame.samples.max(1))),
        backend: renderer.backend().to_string(),
        device: renderer.device_name(),
        camera: options.camera.clone(),
        denoised: options.denoise,
        notes,
    })
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// The render-only scene: the chosen camera, and light proxies in
/// Rendered mode.
pub fn prepare(mut scene: Scene, options: &Options, aspect: f32) -> Result<(Scene, Vec<String>)> {
    let mut notes = Vec::new();
    if options.camera != "view" {
        let id = ops::resolve(&scene, &options.camera)?;
        let (camera, mut camera_notes) = camera_view(&scene, id, aspect)?;
        scene.camera = camera;
        notes.append(&mut camera_notes);
    }
    if options.mode == Mode::Rendered && !options.no_light_proxies {
        notes.extend(add_light_proxies(&mut scene)?);
    }
    scene.validate().context("The render scene is invalid")?;
    Ok((scene, notes))
}

/// The orbit view matching a camera object. The view camera has no roll,
/// so a rolled camera renders level; the note says so.
pub fn camera_view(scene: &Scene, id: u64, aspect: f32) -> Result<(Camera, Vec<String>)> {
    let object = scene.object(id).context("Object does not exist")?;
    let ObjectData::Camera { camera } = &object.data else {
        bail!(
            "`{}` is not a camera · use --camera view or a camera object",
            object.name
        );
    };
    let world = scene
        .world_transform(id)
        .context("Invalid camera hierarchy")?;
    let (_, rotation, position) = world.to_scale_rotation_translation();
    let forward = (rotation * Vec3::NEG_Z).normalize();
    let back = -forward;
    let pitch = back.y.clamp(-1.0, 1.0).asin().clamp(-1.5533, 1.5533);
    let yaw = back.x.atan2(back.z).rem_euclid(std::f32::consts::TAU);
    let mut notes = Vec::new();
    let level = Camera {
        yaw,
        pitch,
        ..Camera::default()
    };
    let up = level.view_matrix().inverse().transform_vector3(Vec3::Y);
    if (rotation * Vec3::Y).angle_between(up) > 0.5_f32.to_radians() {
        notes.push(format!(
            "Camera `{}` is rolled; Meshmallow's view camera renders it level",
            object.name
        ));
    }
    let fov_y = vertical_fov(camera.focal_length_mm, camera.sensor_width_mm, aspect);
    let orthographic = camera.projection == meshmallow_core::CameraProjection::Orthographic;
    let (distance, fov_y) = if orthographic {
        // Blender's orthographic scale spans the larger image dimension.
        let half_height = camera.orthographic_scale * 0.5 / aspect.max(1.0);
        let distance = half_height.max(1.0);
        (distance, 2.0 * (half_height / distance).atan())
    } else {
        (1.0, fov_y)
    };
    Ok((
        Camera {
            target: position + forward * distance,
            yaw,
            pitch,
            distance,
            fov_y,
            orthographic,
        },
        notes,
    ))
}

/// Vertical field of view for a sensor fitted like Blender's `AUTO`: the
/// sensor width spans the larger image dimension.
pub fn vertical_fov(focal_length_mm: f32, sensor_mm: f32, aspect: f32) -> f32 {
    let half = sensor_mm * 0.5 / focal_length_mm;
    if aspect >= 1.0 {
        2.0 * (half / aspect).atan()
    } else {
        2.0 * half.atan()
    }
}

/// Emitted radiance of a light proxy, enlarging the emitter when the
/// radiance would exceed what a material may store.
struct Emitter {
    radius: f32,
    radiance: Vec3,
    enlarged: bool,
}

/// `radiance_per_unit(r)` gives the radiance of a white emitter of size r.
fn emitter(color: Vec3, radius: f32, radiance_per_unit: impl Fn(f32) -> f32) -> Emitter {
    let mut radius = radius.max(1.0e-4);
    let mut enlarged = false;
    for _ in 0..64 {
        if (color * radiance_per_unit(radius)).max_element() <= MAX_RADIANCE {
            break;
        }
        radius *= 1.25;
        enlarged = true;
    }
    Emitter {
        radius,
        radiance: color * radiance_per_unit(radius),
        enlarged,
    }
}

fn disk(radius: f32, y: f32, segments: u32) -> Mesh {
    let positions = (0..segments)
        .map(|i| {
            let phi = std::f32::consts::TAU * i as f32 / segments as f32;
            Vec3::new(radius * phi.cos(), y, radius * phi.sin())
        })
        .collect();
    // Wound to face -Y, the emitting side of lights.
    Mesh::new(positions, vec![(0..segments).collect()])
}

fn add_proxy(
    scene: &mut Scene,
    name: &str,
    mesh: Mesh,
    emission: Vec3,
    translation: Vec3,
    rotation: Quat,
) -> Result<()> {
    let mesh_id = scene.create_mesh_data(name, mesh)?;
    // Black and fully rough: like a Blender light, the proxy reflects nothing.
    let material = scene.create_material_data(
        name,
        Material {
            base_color: Vec3::ZERO,
            base_metalness: 0.0,
            specular_roughness: 1.0,
            emission_luminance: 1.0,
            emission_color: emission,
            ..Material::default()
        },
    )?;
    let id = scene.instantiate_mesh(name, mesh_id, vec![material])?;
    let object = scene.object_mut(id).context("Proxy object is missing")?;
    object.transform.translation = translation;
    let (x, y, z) = rotation.to_euler(glam::EulerRot::XYZ);
    object.transform.rotation = Vec3::new(x, y, z);
    object.selectable = false;
    Ok(())
}

/// Replace visible light objects by emissive geometry. See the module docs.
pub fn add_light_proxies(scene: &mut Scene) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    let lights: Vec<(u64, String, meshmallow_core::Light)> = scene
        .objects
        .iter()
        .filter(|object| scene.is_effectively_visible(object.id))
        .filter_map(|object| match &object.data {
            ObjectData::Light { light } => Some((object.id, object.name.clone(), light.clone())),
            _ => None,
        })
        .collect();
    if lights.is_empty() {
        return Ok(notes);
    }
    let visible: Vec<u64> = scene
        .objects
        .iter()
        .filter(|object| scene.is_effectively_visible(object.id))
        .map(|object| object.id)
        .collect();
    let (center, extent) = ops::world_bounds(scene, &visible)
        .map(|(min, max)| ((min + max) * 0.5, ((max - min) * 0.5).length()))
        .unwrap_or((Vec3::ZERO, 1.0));
    for (id, name, light) in lights {
        let world = scene
            .world_transform(id)
            .context("Invalid light hierarchy")?;
        let (_, rotation, position) = world.to_scale_rotation_translation();
        let proxy = format!("{name} (light proxy)");
        let color = light.color;
        match light.kind {
            LightKind::Point => {
                // A sphere light of power P: L = P / (4 pi^2 r^2).
                let e = emitter(color, light.radius, |r| {
                    light.energy / (4.0 * PI * PI * r * r)
                });
                let mut mesh = Mesh::primitive(Primitive::Sphere);
                for p in &mut mesh.positions {
                    *p *= e.radius;
                }
                add_proxy(scene, &proxy, mesh, e.radiance, position, Quat::IDENTITY)?;
                if e.enlarged {
                    notes.push(format!(
                        "Light `{name}` renders with radius {:.4} m to keep its radiance storable",
                        e.radius
                    ));
                }
            }
            LightKind::Area => {
                // A one-sided disk of power P: L = P / (pi A).
                let e = emitter(color, light.radius, |r| light.energy / (PI * PI * r * r));
                add_proxy(
                    scene,
                    &proxy,
                    disk(e.radius, 0.0, 48),
                    e.radiance,
                    position,
                    rotation,
                )?;
                // A black backing just behind absorbs the back-face emission.
                add_proxy(
                    scene,
                    &format!("{name} (light backing)"),
                    disk(e.radius * 1.001, e.radius * 0.002 + 1.0e-4, 48),
                    Vec3::ZERO,
                    position,
                    rotation,
                )?;
                if e.enlarged {
                    notes.push(format!(
                        "Light `{name}` renders with radius {:.4} m to keep its radiance storable",
                        e.radius
                    ));
                }
            }
            LightKind::Sun => {
                // A distant disk of angular radius a gives irradiance
                // E = L pi sin^2(a) at normal incidence.
                let direction = (rotation * Vec3::NEG_Y).normalize();
                let distance = (extent * 50.0).max(100.0);
                let angular = (light.radius * 0.5).clamp(1.0e-4, 0.5);
                let e = emitter(color, angular, |a| light.energy / (PI * a.sin().powi(2)));
                let radius = distance * e.radius.tan();
                add_proxy(
                    scene,
                    &proxy,
                    disk(radius, 0.0, 48),
                    e.radiance,
                    center - direction * distance,
                    rotation,
                )?;
                if e.enlarged {
                    notes.push(format!(
                        "Sun `{name}` renders {:.2} degrees wide to keep its radiance storable",
                        (2.0 * e.radius).to_degrees()
                    ));
                }
            }
            LightKind::Spot => notes.push(format!(
                "Spot light `{name}` is not rendered: the path tracer has no spot lights yet"
            )),
            _ => notes.push(format!("Light `{name}` has an unsupported type")),
        }
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::ops::{AddKind, AddOp, LightType, Op, apply};

    #[test]
    fn proxies_carry_blender_radiance() {
        let mut scene = Scene::empty();
        for (name, light) in [
            ("P", LightType::Point),
            ("A", LightType::Area),
            ("S", LightType::Sun),
        ] {
            apply(
                &mut scene,
                &Op::Add(AddOp {
                    kind: AddKind::Light,
                    name: Some(name.into()),
                    light: Some(light),
                    at: Some([0.0, 3.0, 0.0]),
                    ..AddOp::default()
                }),
            )
            .unwrap();
        }
        let notes = add_light_proxies(&mut scene).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        scene.validate().unwrap();
        let emission = |name: &str| {
            let id = ops::resolve(&scene, name).unwrap();
            scene.object_material(id).unwrap().emission().x
        };
        // 1000 W point light of radius 0.1 m.
        let point = 1000.0 / (4.0 * PI * PI * 0.01);
        assert!((emission("P (light proxy)") - point).abs() < point * 1e-5);
        // 500 W disk of radius 0.5 m.
        let area = 500.0 / (PI * PI * 0.25);
        assert!((emission("A (light proxy)") - area).abs() < area * 1e-5);
        assert_eq!(emission("A (light backing)"), 0.0);
        // The sun disk sits far above, opposite its direction (down).
        let sun = ops::resolve(&scene, "S (light proxy)").unwrap();
        assert!(scene.object(sun).unwrap().transform.translation.y > 99.0);
    }

    #[test]
    fn camera_objects_become_the_view() {
        let mut scene = Scene::empty();
        let id = apply(
            &mut scene,
            &Op::Add(AddOp {
                kind: AddKind::Camera,
                at: Some([0.0, 2.0, 6.0]),
                look_at: Some([0.0, 1.0, 0.0]),
                ..AddOp::default()
            }),
        )
        .unwrap()
        .id
        .unwrap();
        let (camera, notes) = camera_view(&scene, id, 16.0 / 9.0).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert!(
            camera
                .position()
                .abs_diff_eq(Vec3::new(0.0, 2.0, 6.0), 1e-4)
        );
        let forward = (camera.target - camera.position()).normalize();
        assert!(forward.abs_diff_eq(Vec3::new(0.0, -1.0, -6.0).normalize(), 1e-4));
        // 50 mm on a 36 mm sensor: 39.6 degrees across a 16:9 frame.
        let horizontal = 2.0 * ((camera.fov_y * 0.5).tan() * 16.0 / 9.0).atan();
        assert!((horizontal.to_degrees() - 39.598).abs() < 0.01);
    }
}
