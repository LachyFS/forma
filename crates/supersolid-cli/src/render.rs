//! Headless rendering through `supersolid-render`.
//!
//! The renderer lights scenes from light objects (point, spot, sun, rect and
//! disk area lights, in Blender's units), emissive meshes and the world, so
//! the scene is rendered as saved. The only render-time change is
//! `--camera NAME`, which turns a camera object into the scene's view
//! camera, the one camera the renderer reads, on a copy that is never saved.
use crate::world::{Builtin, World, WorldOptions};
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Args, ValueEnum};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use supersolid_core::{Camera, ImageFormat, ObjectData, RenderOutput, Scene, ops};
use supersolid_render::{
    Backend, Denoiser, PathTracingSettings, RenderMode, RenderSettings, Renderer,
};

/// Cycles' and Supersolid's default Clamp Indirect.
pub const DEFAULT_INDIRECT_CLAMP: f32 = 10.0;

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

/// The pre-`--world` Material Preview rig flag, kept as an alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Environment {
    Studio,
    Courtyard,
    Sunset,
}

/// Display transform from scene-linear light to the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum View {
    /// Soft highlights: bright colors fade gently to white.
    Agx,
    /// The punchier filmic curve of earlier Supersolid versions.
    Aces,
    /// Plain sRGB; bright light clips.
    Standard,
}

impl From<View> for supersolid_core::ViewTransform {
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
    /// Samples per pixel (default: the scene's render.max_samples, or no
    /// limit with --time-limit).
    #[arg(long)]
    pub samples: Option<u32>,
    /// Stop sampling after this many seconds of sampling (rendered mode).
    #[arg(long)]
    pub time_limit: Option<f64>,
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
    /// Largest contribution of light that bounced at least once, per
    /// sample and channel (Clamp Indirect); 0 disables it.
    #[arg(long, default_value_t = DEFAULT_INDIRECT_CLAMP)]
    pub indirect_clamp: f32,
    #[command(flatten)]
    pub world: WorldOptions,
    /// Draw the ground grid (preview, solid and wireframe).
    #[arg(long)]
    pub grid: bool,
    /// Outline part edges and mesh creases (solid and preview).
    #[arg(long)]
    pub edges: bool,
    /// Alias of --world for Material Preview (older scripts).
    #[arg(long, value_enum, hide = true)]
    pub environment: Option<Environment>,
    /// View transform (default: the scene's render.view_transform).
    #[arg(long, value_enum)]
    pub view_transform: Option<View>,
    /// Stop sampling once the image's noise is below this (default: the
    /// scene's render.noise_threshold); 0 always takes every sample.
    #[arg(long)]
    pub noise_threshold: Option<f32>,
    /// Image format (default: from the output's extension, else the
    /// scene's render.output.format).
    #[arg(long, value_enum)]
    pub format: Option<Format>,
    /// JPEG quality, 1 to 100 (default: the scene's render.output.jpeg_quality).
    #[arg(long)]
    pub jpeg_quality: Option<u8>,
}

/// Image file formats `solid render` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// 8 bits per channel PNG.
    Png8,
    /// 16 bits per channel PNG from the linear film.
    Png16,
    /// JPEG at --jpeg-quality.
    Jpeg,
}

impl From<Format> for ImageFormat {
    fn from(format: Format) -> Self {
        match format {
            Format::Png8 => Self::Png8,
            Format::Png16 => Self::Png16,
            Format::Jpeg => Self::Jpeg,
        }
    }
}

impl Options {
    /// The format and JPEG quality to write `output` with: `--format`, else
    /// what its extension names (a PNG keeps the scene's bit depth), else
    /// the scene's own output format.
    pub fn encoding(&self, scene: &RenderOutput, output: &Path) -> Result<(ImageFormat, u8)> {
        let quality = self.jpeg_quality.unwrap_or(scene.jpeg_quality);
        ensure!(
            (1..=100).contains(&quality),
            "--jpeg-quality must be 1 to 100"
        );
        let format = match (self.format, ImageFormat::from_path(output)) {
            (Some(format), _) => format.into(),
            (None, Some(ImageFormat::Png8)) if scene.format == ImageFormat::Png16 => {
                ImageFormat::Png16
            }
            (None, Some(format)) => format,
            (None, None) => scene.format,
        };
        Ok((format, quality))
    }
}

/// Where `solid render FILE` writes without `-o`: the scene's render
/// output, its folder created when missing.
pub fn default_output(scene: &Scene, file: &Path) -> Result<PathBuf> {
    let path = scene.render.output.path(Some(file));
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not create the folder {}", parent.display()))?;
    }
    Ok(path)
}

impl Default for Options {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            samples: None,
            time_limit: None,
            mode: Mode::Rendered,
            camera: "view".into(),
            backend: "auto".into(),
            denoise: false,
            exposure: None,
            bounces: None,
            indirect_clamp: DEFAULT_INDIRECT_CLAMP,
            world: WorldOptions::default(),
            grid: false,
            edges: false,
            environment: None,
            view_transform: None,
            noise_threshold: None,
            format: None,
            jpeg_quality: None,
        }
    }
}

impl Options {
    /// The world this render uses: `--world`, else the rendered default
    /// (the constant world) or the preview default (Studio).
    pub fn world(&self) -> World {
        let fallback = match (self.mode, self.environment) {
            (_, Some(environment)) => World::Builtin {
                name: match environment {
                    Environment::Studio => Builtin::Studio,
                    Environment::Courtyard => Builtin::Courtyard,
                    Environment::Sunset => Builtin::Sunset,
                },
            },
            (Mode::Preview, None) => World::Builtin {
                name: Builtin::Studio,
            },
            _ => World::Constant,
        };
        self.world.resolved(fallback)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub output: PathBuf,
    pub width: u32,
    pub height: u32,
    pub mode: &'static str,
    /// The image format written, such as `PNG 8-bit`.
    pub format: &'static str,
    pub samples: u32,
    /// Wall time of the sampling loop.
    pub seconds: f64,
    /// Renderer start-up, scene upload and PNG writing.
    pub setup_seconds: f64,
    pub gpu_ms_per_sample: f64,
    /// GPU time of the sampling passes alone per sample, from timestamp
    /// queries, where the adapter supports them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_ms_per_sample: Option<f64>,
    pub backend: String,
    /// The wgpu renderer's ray traversal: hardware, wide or binary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traversal: Option<&'static str>,
    pub device: String,
    pub camera: String,
    pub world: String,
    pub indirect_clamp: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_limit: Option<f64>,
    pub denoised: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

pub fn render(scene: Scene, output: &Path, options: &Options) -> Result<Report> {
    let started = Instant::now();
    check(&scene, output, options)?;
    let mut denoiser = denoiser(options)?;
    let mut renderer = renderer(options)?;
    let startup = started.elapsed().as_secs_f64();
    let mut report = render_with(&mut renderer, denoiser.as_mut(), 1, scene, output, options)?;
    report.setup_seconds = round(report.setup_seconds + startup);
    Ok(report)
}

/// The renderer `options.backend` names.
pub fn renderer(options: &Options) -> Result<Renderer> {
    let backend: Backend = options.backend.parse()?;
    Renderer::with_backend(backend)
}

/// The denoiser `--denoise` asks for. Start it before sampling: a machine
/// without the runtime should not learn that from a finished render.
pub fn denoiser(options: &Options) -> Result<Option<Denoiser>> {
    options
        .denoise
        .then(|| {
            Denoiser::new().context(
                "Open Image Denoise is unavailable · run scripts/setup-denoiser.py or render without --denoise",
            )
        })
        .transpose()
}

/// Check sizes, sample count, time limit, camera, world, format and the
/// output folder before any GPU work.
pub fn check(scene: &Scene, output: &Path, options: &Options) -> Result<()> {
    ensure!(
        (1..=8192).contains(&options.width) && (1..=8192).contains(&options.height),
        "Width and height must be 1 to 8192 pixels"
    );
    crate::exchange::check_folder(output)?;
    options.encoding(&scene.render.output, output)?;
    options.backend.parse::<Backend>()?;
    if options.camera != "view" {
        let id = ops::resolve(scene, &options.camera)?;
        camera_view(scene, id, options.width as f32 / options.height as f32)?;
    }
    ensure!(
        !options.denoise || options.mode == Mode::Rendered,
        "Denoising applies to --mode rendered"
    );
    time_limit(options)?;
    ensure!(
        (1..=65_536).contains(&sample_count(scene, options)),
        "Samples must be 1 to 65536"
    );
    ensure!(
        options.indirect_clamp.is_finite() && options.indirect_clamp >= 0.0,
        "--indirect-clamp must be 0 (off) or more"
    );
    ensure!(
        options
            .noise_threshold
            .is_none_or(|threshold| (0.0..=1.0).contains(&threshold)),
        "--noise-threshold must be 0 (off) to 1"
    );
    options.world.validate()
}

/// `--time-limit` as a duration, when given.
fn time_limit(options: &Options) -> Result<Option<Duration>> {
    match options.time_limit {
        Some(seconds) => {
            ensure!(
                seconds.is_finite() && seconds > 0.0,
                "--time-limit must be a positive number of seconds"
            );
            let limit = Duration::try_from_secs_f64(seconds)
                .map_err(|_| anyhow!("--time-limit {seconds} is too long; leave it out instead"))?;
            Ok(Some(limit))
        }
        None => Ok(None),
    }
}

/// `--samples`, else no practical limit under a time limit, else the
/// scene's render.max_samples.
fn sample_count(scene: &Scene, options: &Options) -> u32 {
    options.samples.unwrap_or(if options.time_limit.is_some() {
        65_536
    } else {
        scene.render.max_samples
    })
}

/// Render with an existing renderer and [`denoiser`], so frame sequences
/// start them once. A new `revision` restarts sampling.
pub fn render_with(
    renderer: &mut Renderer,
    denoiser: Option<&mut Denoiser>,
    revision: u64,
    scene: Scene,
    output: &Path,
    options: &Options,
) -> Result<Report> {
    check(&scene, output, options)?;
    let (format, jpeg_quality) = options.encoding(&scene.render.output, output)?;
    let Sampled {
        frame,
        mut notes,
        world,
        setup,
        seconds,
        gpu_ms,
        kernel_ms_per_sample,
    } = sample(renderer, revision, scene, options)?;
    let mode = options.mode.render_mode();
    let writing = Instant::now();
    renderer.export_image(output, format, jpeg_quality, denoiser)?;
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
        format: format.label(),
        samples: frame.samples,
        seconds: round(seconds),
        setup_seconds: round(setup + writing.elapsed().as_secs_f64()),
        gpu_ms_per_sample: round(gpu_ms / f64::from(frame.samples.max(1))),
        kernel_ms_per_sample: kernel_ms_per_sample.map(round),
        backend: renderer.backend().to_string(),
        traversal: renderer.traversal().map(|traversal| traversal.label()),
        device: renderer.device_name(),
        camera: options.camera.clone(),
        world: world.label(),
        indirect_clamp: options.indirect_clamp,
        time_limit: options.time_limit,
        denoised: options.denoise,
        notes,
    })
}

/// A finished sampling run, before the image is written.
struct Sampled {
    frame: supersolid_render::Frame,
    notes: Vec<String>,
    world: World,
    /// Scene preparation.
    setup: f64,
    /// Wall time of the sampling loop.
    seconds: f64,
    gpu_ms: f64,
    /// GPU time of a sampling pass, averaged over the frames with
    /// timestamps.
    kernel_ms_per_sample: Option<f64>,
}

/// Prepare the scene and sample it to the sample count or time limit.
fn sample(
    renderer: &mut Renderer,
    revision: u64,
    scene: Scene,
    options: &Options,
) -> Result<Sampled> {
    let started = Instant::now();
    let time_limit = time_limit(options)?;
    let samples = sample_count(&scene, options);
    let world = options.world();
    let aspect = options.width as f32 / options.height as f32;
    let (scene, mut notes) = prepare(scene, options, aspect)?;
    let mode = options.mode.render_mode();
    if renderer.backend() == Backend::NativeMetal && mode == RenderMode::Rendered {
        notes.push(
            "Native Metal ignores light objects, environments and OpenPBR lobes; use wgpu".into(),
        );
    }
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
        preview: options.world.preview(&world),
        denoise: scene.render.denoise,
        view_transform: options
            .view_transform
            .map_or(scene.render.view_transform, Into::into),
        path_tracing: PathTracingSettings {
            environment: options.world.environment(&world),
            indirect_clamp: options.indirect_clamp,
            noise_threshold: options
                .noise_threshold
                .unwrap_or(scene.render.noise_threshold),
        },
        ..RenderSettings::default()
    };
    let target = if mode.progressive() { samples } else { 1 };
    let setup = started.elapsed().as_secs_f64();
    let sampling = Instant::now();
    let mut gpu_ms = 0.0;
    // Timestamped GPU milliseconds and the samples they cover.
    let mut kernel = (0.0, 0);
    let mut batch = 1;
    let mut taken = 0;
    let frame = loop {
        let frame = renderer.render_samples(&scene, &settings, revision, batch)?;
        gpu_ms += frame.elapsed_ms;
        let sampled = frame.samples.saturating_sub(taken).max(1);
        taken = frame.samples;
        batch = next_batch(
            frame.elapsed_ms / f64::from(sampled),
            time_limit.map(|limit| limit.saturating_sub(sampling.elapsed())),
        );
        if let Some(ms) = frame.gpu_ms {
            kernel = (kernel.0 + ms, kernel.1 + sampled);
        }
        if frame.samples >= target
            || frame.converged
            || time_limit.is_some_and(|limit| sampling.elapsed() >= limit)
        {
            break frame;
        }
    };
    let seconds = sampling.elapsed().as_secs_f64();
    if let Some(error) = &frame.shader_error {
        notes.push(format!("Custom shader fell back to PBR: {error}"));
    }
    Ok(Sampled {
        frame,
        notes,
        world,
        setup,
        seconds,
        gpu_ms,
        kernel_ms_per_sample: (kernel.1 > 0).then(|| kernel.0 / f64::from(kernel.1)),
    })
}

/// Samples to submit together next. Batches spare the GPU a readback wait
/// per sample; they are capped near a second of work, and under a time
/// limit to the samples that still fit.
fn next_batch(ms_per_sample: f64, remaining: Option<Duration>) -> u32 {
    const MAX_BATCH_MS: f64 = 1000.0;
    let ms = ms_per_sample.max(0.01);
    let mut samples = MAX_BATCH_MS / ms;
    if let Some(remaining) = remaining {
        samples = samples.min(remaining.as_secs_f64() * 1000.0 / ms);
    }
    samples.clamp(1.0, 32.0) as u32
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// The render-only scene: the chosen camera as the view camera.
pub fn prepare(mut scene: Scene, options: &Options, aspect: f32) -> Result<(Scene, Vec<String>)> {
    let mut notes = Vec::new();
    if options.camera != "view" {
        let id = ops::resolve(&scene, &options.camera)?;
        let (camera, mut camera_notes) = camera_view(&scene, id, aspect)?;
        scene.camera = camera;
        notes.append(&mut camera_notes);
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
            "Camera `{}` is rolled; Supersolid's view camera renders it level",
            object.name
        ));
    }
    let fov_y = vertical_fov(camera.focal_length_mm, camera.sensor_width_mm, aspect);
    let orthographic = camera.projection == supersolid_core::CameraProjection::Orthographic;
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

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::ops::{AddKind, AddOp, LightType, Op, apply};

    #[test]
    fn lights_render_as_saved_without_stand_ins() {
        let mut scene = Scene::empty();
        for (name, light) in [
            ("P", LightType::Point),
            ("A", LightType::Area),
            ("S", LightType::Sun),
            ("Spot", LightType::Spot),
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
        let before = scene.objects.len();
        let (prepared, notes) = prepare(scene, &Options::default(), 16.0 / 9.0).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(prepared.objects.len(), before, "no proxy geometry");
        assert!(prepared.meshes.is_empty());
    }

    /// One 100 W, 1 m square area light 2 m above a grey Lambertian floor:
    /// the floor under it must have exactly the radiance the light alone
    /// gives, rho * L * F with L = P / (pi A) and F the point-to-square form
    /// factor. An emissive stand-in would add its own light on top.
    #[test]
    fn one_area_light_renders_its_native_energy() {
        if let Err(error) = Renderer::with_backend(Backend::Auto) {
            eprintln!("skipped: no GPU renderer ({error})");
            return;
        }
        let mut scene = Scene::empty();
        scene.world.strength = 0.0;
        let floor = apply(
            &mut scene,
            &Op::Add(AddOp {
                kind: AddKind::Cube,
                at: Some([0.0, -0.05, 0.0]),
                size: Some(ops::Extent::Axes([6.0, 0.1, 6.0])),
                ..AddOp::default()
            }),
        )
        .unwrap()
        .id
        .unwrap();
        apply(
            &mut scene,
            &Op::Material(ops::MaterialOp {
                target: format!("#{floor}"),
                values: serde_json::json!({
                    "base_color": [0.5, 0.5, 0.5], "specular_weight": 0.0,
                    "base_diffuse_roughness": 0.0
                })
                .as_object()
                .unwrap()
                .clone(),
                ..ops::MaterialOp::default()
            }),
        )
        .unwrap();
        apply(
            &mut scene,
            &Op::Add(AddOp {
                kind: AddKind::Light,
                light: Some(LightType::Area),
                at: Some([0.0, 2.0, 0.0]),
                look_at: Some([0.0, 0.0, 0.0]),
                values: serde_json::json!({"light.energy": 100.0, "light.width": 1.0,
                                           "light.height": 1.0})
                .as_object()
                .unwrap()
                .clone(),
                ..AddOp::default()
            }),
        )
        .unwrap();
        apply(
            &mut scene,
            &Op::View(ops::ViewOp {
                from: Some([0.0, 3.0, 3.0]),
                to: Some([0.0, 0.0, 0.0]),
                ..ops::ViewOp::default()
            }),
        )
        .unwrap();
        let options = Options {
            width: 32,
            height: 18,
            samples: Some(256),
            indirect_clamp: 0.0,
            ..Options::default()
        };
        let mut renderer = renderer(&options).unwrap();
        let sampled = sample(&mut renderer, 1, scene, &options).unwrap();
        let pixels = renderer.read_linear_pixels().unwrap();
        let width = sampled.frame.width() as usize;
        let height = sampled.frame.height() as usize;
        let mut sum = 0.0;
        for row in height / 2 - 1..=height / 2 {
            for column in width / 2 - 1..=width / 2 {
                sum += f64::from(pixels[row * width + column][1]);
            }
        }
        let measured = sum / 4.0;
        let corner = |a: f64, b: f64| {
            let (sa, sb) = ((1.0 + a * a).sqrt(), (1.0 + b * b).sqrt());
            ((a / sa) * (b / sa).atan() + (b / sb) * (a / sb).atan()) / std::f64::consts::TAU
        };
        let form_factor = 4.0 * corner(0.25, 0.25);
        let radiance = 100.0 / std::f64::consts::PI;
        let expected = 0.5 * radiance * form_factor;
        assert!(
            (measured / expected - 1.0).abs() < 0.05,
            "floor radiance {measured}, the light alone gives {expected}"
        );
    }

    /// What a render is refused for before the GPU starts.
    #[test]
    fn settings_are_checked_before_rendering() {
        let mut scene = Scene::empty();
        scene.add(supersolid_core::Primitive::Cube);
        let refused = |options: Options| {
            let error = check(&scene, Path::new("out.png"), &options).unwrap_err();
            format!("{error:#}")
        };
        let defaults = Options::default;
        for (options, reason) in [
            (
                Options {
                    denoise: true,
                    mode: Mode::Solid,
                    ..defaults()
                },
                "Denoising",
            ),
            (
                Options {
                    time_limit: Some(1.0e20),
                    ..defaults()
                },
                "--time-limit",
            ),
            (
                Options {
                    time_limit: Some(f64::NAN),
                    ..defaults()
                },
                "--time-limit",
            ),
            (
                Options {
                    camera: "Nobody".into(),
                    ..defaults()
                },
                "Nobody",
            ),
            (
                Options {
                    camera: "Cube".into(),
                    ..defaults()
                },
                "not a camera",
            ),
            (
                Options {
                    backend: "abacus".into(),
                    ..defaults()
                },
                "abacus",
            ),
            (
                Options {
                    jpeg_quality: Some(0),
                    ..defaults()
                },
                "--jpeg-quality",
            ),
        ] {
            let error = refused(options);
            assert!(error.contains(reason), "{error}");
        }
        check(&scene, Path::new("out.png"), &defaults()).unwrap();
    }

    #[test]
    fn worlds_default_by_mode() {
        let rendered = Options::default();
        assert_eq!(rendered.world(), World::Constant);
        let preview = Options {
            mode: Mode::Preview,
            ..Options::default()
        };
        assert_eq!(
            preview.world(),
            World::Builtin {
                name: Builtin::Studio
            }
        );
        let legacy = Options {
            mode: Mode::Preview,
            environment: Some(Environment::Sunset),
            ..Options::default()
        };
        assert_eq!(
            legacy.world(),
            World::Builtin {
                name: Builtin::Sunset
            }
        );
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
