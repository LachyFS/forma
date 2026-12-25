//! Shared compute renderer for Vulkan, Metal, Direct3D 12 and WebGPU.
//!
//! Published frames own immutable RGBA pixels. GPUI can upload them on any of
//! its platforms; the scene-linear accumulation stays on the rendering device.
//! A renderer on a device it shares with its compositor (the browser build)
//! instead presents in place: frames stay in the film texture, which the
//! compositor samples, and nothing is read back.
use std::{
    collections::hash_map::DefaultHasher,
    future::Future,
    hash::{Hash, Hasher},
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context as TaskContext, Poll, Waker},
};

use anyhow::{Context, Result, anyhow, ensure};
use bytemuck::Pod;
use supersolid_core::{Scene, ShaderLanguage};
use wgpu::util::DeviceExt;

use crate::{
    Backend, Instant, RenderMode, RenderSettings, Traversal,
    accel::SceneAccel,
    bvh::Geometry,
    environment::EnvironmentKey,
    gpu_denoise::{self, FilmBindings, GpuDenoiser},
    gpu_timer::{GpuTimer, TIMER_BYTES},
    hardware_scene::HardwareScene,
    lights::{EmissiveGeometry, EnvironmentLight, light_table},
    live::{LiveMesh, Patch, Tracking, screen_region},
    live_gpu::Patcher,
    material::{
        MaterialResources, ShaderFeatures, custom_cache_key, custom_sources,
        specialized_wgsl_source, validate_language,
    },
    portable_preview::PreviewResources,
    render_data::{MaterialKey, Uniforms, geometry_hash_with},
};

#[derive(Clone)]
pub(crate) struct Frame {
    pub width: u32,
    pub height: u32,
    /// Empty when the frame is presented in place (`texture`).
    pub rgba: Arc<[u8]>,
    pub texture: Option<FrameTexture>,
    /// The frame as a surface the macOS compositor samples (`surface.rs`).
    #[cfg(target_os = "macos")]
    pub surface: Option<crate::surface::Surface>,
    pub samples: u32,
    pub elapsed_ms: f64,
    /// GPU time of the frame's sample passes, where timestamps are supported.
    pub gpu_ms: Option<f64>,
    /// The fast viewport denoiser filtered the display.
    pub gpu_denoised: bool,
    /// GPU time of the fast viewport denoiser, when it ran and is measured.
    pub denoise_ms: Option<f64>,
    pub shader_error: Option<String>,
    /// The last picture again: nothing it shows had changed.
    pub reused: bool,
}

/// The film texture of a frame presented in place, with what reading it
/// back needs. Later frames of the same renderer draw into it too.
#[derive(Clone)]
pub(crate) struct FrameTexture {
    pub texture: wgpu::Texture,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl FrameTexture {
    /// Tightly packed RGBA8 pixels of the texture as it is now.
    pub async fn read_rgba(&self) -> Result<Vec<u8>> {
        let (width, height) = (self.texture.width(), self.texture.height());
        let stride = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Supersolid presented frame readback"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        copy_film(&mut encoder, &self.texture, &readback, stride);
        self.queue.submit([encoder.finish()]);
        let padded = read_buffer_async(&self.device, &readback).await?;
        Ok(unpad_rows(&padded, stride, width))
    }
}

struct Film {
    width: u32,
    height: u32,
    rgba: wgpu::Texture,
    view: wgpu::TextureView,
    accumulation: wgpu::Buffer,
    guides: wgpu::Buffer,
    has_guides: bool,
    /// The frame's padded image rows (none when it is presented in place),
    /// then the pass timestamps.
    readback: wgpu::Buffer,
    stride: u32,
    present_in_place: bool,
}

/// The built-in kernels for one ray traversal: the module, the scene
/// bindings (binding 2 is the traversal's structure) and their pipelines.
struct Kernels {
    traversal: Traversal,
    module: wgpu::ShaderModule,
    bindings: wgpu::BindGroupLayout,
    render: wgpu::ComputePipeline,
    preview: wgpu::ComputePipeline,
}

struct GpuGeometry {
    triangles: wgpu::Buffer,
    accel: SceneAccel,
    emissive: EmissiveGeometry,
    counts: [u32; 3],
}

/// The scene's materials, uploaded only when one of them changes.
struct GpuMaterials {
    key: u64,
    materials: wgpu::Buffer,
    texture_pixels: wgpu::Buffer,
    texture_levels: wgpu::Buffer,
}

pub(crate) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    /// The device's traversal (`Auto` resolved) and its kernels, which leave
    /// out the path tracer features a scene may add (`ShaderFeatures`).
    kernels: Kernels,
    /// Binary BVH kernels, which see live mesh patches, built the first
    /// time a live mesh is attached on a device that traces otherwise.
    live_kernels: Option<Kernels>,
    /// The scene's module when it has custom surfaces or uses features the
    /// kernels leave out, and its key.
    custom_pipelines: Option<CustomPipelines>,
    compiled_key: (Vec<(ShaderLanguage, String)>, ShaderFeatures),
    shader_error: Option<String>,
    /// `MAX_BATCH` uniform slots, one per sample of a batch.
    uniforms: wgpu::Buffer,
    /// Byte stride of the uniform slots.
    uniform_slot: u64,
    preview_resources: PreviewResources,
    /// Directional albedo tables of the OpenPBR lobes, baked once.
    bsdf_tables: wgpu::TextureView,
    /// Stand-in for the Rendered environment when none is used.
    no_environment: wgpu::TextureView,
    /// Light table of the last frame and its key.
    light_table: Option<(u64, wgpu::Buffer)>,
    timer: Option<GpuTimer>,
    denoiser: GpuDenoiser,
    geometry: Option<GpuGeometry>,
    material_key: MaterialKey,
    materials: Option<GpuMaterials>,
    geometry_hash: Option<u64>,
    checked_revision: Option<u64>,
    film: Option<Film>,
    accumulation_key: Option<u64>,
    overlay_selection: Option<f32>,
    samples: u32,
    frame: Option<Frame>,
    /// A sculpt in progress: its vertices are drawn from here.
    live: Option<Arc<LiveMesh>>,
    tracking: Option<Tracking>,
    patcher: Option<Patcher>,
    live_vertices: Vec<u32>,
    /// Accumulation key of the last frame without its live mesh epoch.
    partial_base: Option<u64>,
    /// The film holds a frame redrawn only around a live patch, whose
    /// contact shading further out may be stale.
    partial_dirty: bool,
    /// Keep frames in the film texture for a compositor on this device.
    present_in_place: bool,
    /// Copy each frame into a surface for the macOS compositor.
    #[cfg(target_os = "macos")]
    surfaces: Option<crate::surface::Surfaces>,
}

/// Most Rendered samples one submission carries (`render_batch_async`).
pub(crate) const MAX_BATCH: u32 = 32;

/// World distance around patched triangles redrawn with them. Contact
/// shading reaches further (`SOLID_AO_RADIUS`), but changes there are small
/// and the next full frame settles them.
const PARTIAL_MARGIN: f32 = 0.15;
/// Pixels around the patched region: antialiasing and line probes.
const PARTIAL_PIXELS: f32 = 4.0;

/// The module of the scene's custom surface code. Each entry point's
/// pipeline compiles the first time a mode draws with it: an offline
/// Rendered image never waits for Material Preview's.
struct CustomPipelines {
    module: wgpu::ShaderModule,
    render: Option<wgpu::ComputePipeline>,
    preview: Option<wgpu::ComputePipeline>,
}

impl Renderer {
    /// Adapter and device requests are asynchronous on every platform; the
    /// browser cannot block on them, so this is the only constructor there.
    pub(crate) async fn new_async(backends: wgpu::Backends, traversal: Traversal) -> Result<Self> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .with_context(|| format!("No compatible GPU adapter is available for {backends:?}"))?;
        let adapter_info = adapter.get_info();
        let traversal = traversal.resolve(&adapter)?;
        let supported = adapter.limits();
        let limits = traversal.limits(
            wgpu::Limits {
                max_storage_buffer_binding_size: supported.max_storage_buffer_binding_size,
                max_buffer_size: supported.max_buffer_size,
                ..wgpu::Limits::default().using_resolution(supported.clone())
            },
            &supported,
        );
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Supersolid portable rendering device"),
                required_features: GpuTimer::feature(&adapter) | traversal.features(),
                required_limits: limits,
                experimental_features: traversal.experimental(),
                ..Default::default()
            })
            .await
            .with_context(|| {
                format!(
                    "Could not initialize {:?} GPU {}",
                    adapter_info.backend, adapter_info.name
                )
            })?;
        Self::with_device_traversal(device, queue, adapter_info, false, traversal)
    }

    /// Render on a device created elsewhere. With `present_in_place`, frames
    /// stay in the film texture (`Frame::texture`) for a compositor on the
    /// same device to sample, and are never read back; the device then needs
    /// WebGPU's default binding limits. Passes are timed when the device has
    /// `TIMESTAMP_QUERY`. The traversal follows `SUPERSOLID_TRAVERSAL` and
    /// the device's features.
    pub(crate) fn with_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_info: wgpu::AdapterInfo,
        present_in_place: bool,
    ) -> Result<Self> {
        let traversal =
            Traversal::from_env()?.resolve_features(device.features(), &adapter_info.name)?;
        Self::with_device_traversal(device, queue, adapter_info, present_in_place, traversal)
    }

    fn with_device_traversal(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_info: wgpu::AdapterInfo,
        present_in_place: bool,
        traversal: Traversal,
    ) -> Result<Self> {
        let preview_resources = checked_gpu(&device, "Initialize Supersolid shaders", || {
            PreviewResources::new(&device)
        })?;
        let kernels = Kernels::new(&device, traversal, &preview_resources)?;
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Supersolid camera and render settings"),
            size: uniform_slot(&device) * u64::from(MAX_BATCH),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (bsdf_tables, no_environment) =
            checked_gpu(&device, "Bake OpenPBR albedo tables", || {
                Ok(bake_bsdf_tables(&device, &queue, &kernels.module))
            })?;
        let timer = GpuTimer::new(&device, &queue);
        let denoiser = checked_gpu(&device, "Initialize the viewport denoiser", || {
            Ok(GpuDenoiser::new(&device, &kernels.module))
        })?;
        let uniform_slot = uniform_slot(&device);
        Ok(Self {
            device,
            queue,
            adapter_info,
            kernels,
            live_kernels: None,
            custom_pipelines: None,
            compiled_key: Default::default(),
            shader_error: None,
            uniform_slot,
            uniforms,
            preview_resources,
            bsdf_tables,
            no_environment,
            light_table: None,
            timer,
            denoiser,
            geometry: None,
            material_key: MaterialKey::default(),
            materials: None,
            geometry_hash: None,
            checked_revision: None,
            film: None,
            accumulation_key: None,
            overlay_selection: None,
            samples: 0,
            frame: None,
            live: None,
            tracking: None,
            patcher: None,
            live_vertices: Vec::new(),
            partial_base: None,
            partial_dirty: false,
            present_in_place,
            #[cfg(target_os = "macos")]
            surfaces: None,
        })
    }

    /// From the next frame on, frames are surfaces for the macOS compositor
    /// (`Frame::surface`) and are no longer read back.
    #[cfg(target_os = "macos")]
    pub fn present_to_surfaces(&mut self) -> Result<()> {
        let surfaces = checked_gpu(&self.device, "Initialize presentation", || {
            crate::surface::Surfaces::new(&self.device)
        })?;
        if surfaces.is_some() {
            self.surfaces = surfaces;
            self.present_in_place = true;
            self.film = None;
            self.frame = None;
        }
        Ok(())
    }

    /// Draw `live`'s vertices for its object instead of the scene's, patching
    /// the GPU arrays as it changes. Attaching a new live mesh rebuilds the
    /// geometry once, to learn where the object's triangles go.
    ///
    /// Patches reach the binary BVH, so frames trace that while a live mesh
    /// is attached: hardware structures cannot be refitted through wgpu, and
    /// the wide BVH's compressed nodes would need re-encoding up every
    /// patched path. The binary kernels compile on the first attach.
    pub fn set_live_mesh(&mut self, live: Option<Arc<LiveMesh>>) {
        let same = match (&self.live, &live) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let traversal = self.active_traversal();
        // Attaching learns where the object's triangles go; detaching drops
        // the patched data. Both rebuild from the scene.
        self.live = live;
        self.tracking = None;
        self.geometry_hash = None;
        self.checked_revision = None;
        if self.active_traversal() != traversal {
            // The scene's module compiles against the traversal it traces.
            self.custom_pipelines = None;
            self.compiled_key = Default::default();
        }
    }

    /// The traversal frames trace now: the binary BVH while a live mesh is
    /// attached (`set_live_mesh`), else the device's.
    fn active_traversal(&self) -> Traversal {
        if self.live.is_some() {
            Traversal::Binary
        } else {
            self.kernels.traversal
        }
    }

    /// The kernels of `active_traversal` (built by `prepare_kernels`).
    fn kernels(&self) -> &Kernels {
        match &self.live_kernels {
            Some(kernels) if kernels.traversal == self.active_traversal() => kernels,
            _ => &self.kernels,
        }
    }

    /// Build the binary kernels the first time a live mesh needs them.
    fn prepare_kernels(&mut self) -> Result<()> {
        let traversal = self.active_traversal();
        if self.kernels.traversal != traversal && self.live_kernels.is_none() {
            self.live_kernels = Some(Kernels::new(
                &self.device,
                traversal,
                &self.preview_resources,
            )?);
        }
        Ok(())
    }

    /// The patch that brings the GPU arrays up to the live mesh, if any.
    fn live_patch(&mut self) -> Option<Patch> {
        let (live, tracking) = (self.live.as_ref()?, self.tracking.as_mut()?);
        let state = live.lock();
        if !tracking.matches(live, &state) {
            return None;
        }
        self.live_vertices.clear();
        if !state.changes_since(tracking.epoch, &mut self.live_vertices) {
            self.live_vertices.clear();
            self.live_vertices.extend(0..state.positions.len() as u32);
        }
        if self.live_vertices.is_empty() {
            return None;
        }
        Some(tracking.patch(&self.live_vertices, &state))
    }

    /// The scene's module, with its custom surfaces `codes` and the path
    /// tracer `features`, for the traversal frames trace now.
    fn scene_module(
        &self,
        label: &str,
        codes: &[&str],
        features: ShaderFeatures,
    ) -> Result<wgpu::ShaderModule> {
        checked_gpu(&self.device, label, || {
            Ok(self
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(label),
                    source: portable_source(
                        &self.device,
                        specialized_wgsl_source(codes, self.active_traversal(), features),
                    )?,
                }))
        })
    }

    fn compile_custom(
        &self,
        scene: &Scene,
        features: ShaderFeatures,
    ) -> Result<wgpu::ShaderModule> {
        validate_language(scene, ShaderLanguage::Wgsl)?;
        self.scene_module(
            "Compile custom WGSL surfaces",
            &custom_sources(scene),
            features,
        )
    }

    /// The custom module's pipeline for Rendered (`preview` false) or
    /// Material Preview.
    fn custom_pipeline(
        &self,
        module: &wgpu::ShaderModule,
        preview: bool,
    ) -> Result<wgpu::ComputePipeline> {
        checked_gpu(&self.device, "Compile custom WGSL surfaces", || {
            let bindings = &self.kernels().bindings;
            let groups: &[Option<&wgpu::BindGroupLayout>] = if preview {
                &[Some(bindings), Some(&self.preview_resources.bindings)]
            } else {
                &[Some(bindings)]
            };
            let layout = self
                .device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("Custom surface layout"),
                    bind_group_layouts: groups,
                    immediate_size: 0,
                });
            let entry = if preview {
                "preview_main"
            } else {
                "render_main"
            };
            Ok(pipeline(&self.device, module, &layout, entry))
        })
    }

    pub fn validate_custom_shaders(&self, scene: &Scene) -> Result<()> {
        let module = self.compile_custom(scene, ShaderFeatures::of(scene))?;
        for preview in [false, true] {
            self.custom_pipeline(&module, preview)?;
        }
        Ok(())
    }

    pub fn device_name(&self) -> String {
        self.adapter_info.name.clone()
    }

    /// The traversal this device runs (`Auto` resolved). Frames trace the
    /// binary BVH while a live mesh is attached.
    pub fn traversal(&self) -> Traversal {
        self.kernels.traversal
    }

    pub fn backend(&self) -> Backend {
        match self.adapter_info.backend {
            wgpu::Backend::Metal => Backend::Metal,
            wgpu::Backend::Dx12 => Backend::Dx12,
            wgpu::Backend::Vulkan => Backend::Vulkan,
            wgpu::Backend::BrowserWebGpu => Backend::WebGpu,
            _ => Backend::Wgpu,
        }
    }

    /// Progressive samples: up to `batch` Rendered samples in one submission,
    /// read back once, so offline rendering keeps the GPU busy instead of
    /// waiting on a readback per sample. A batch stops at the sample target
    /// and, with adaptive sampling, at the next power-of-two checkpoint.
    /// Other modes draw one frame. The stopping target can be increased
    /// without discarding the existing estimator, just as with native Metal.
    /// The future resolves once the display film has been read back.
    pub async fn render_batch_async(
        &mut self,
        scene: &Scene,
        settings: &RenderSettings,
        revision: u64,
        batch: u32,
    ) -> Result<Frame> {
        ensure!(
            settings.width > 0
                && settings.height > 0
                && settings.width <= 8192
                && settings.height <= 8192,
            "Render dimensions must be between 1 and 8192 pixels"
        );
        ensure!(settings.exposure.is_finite(), "Exposure must be finite");
        let started = Instant::now();
        let width = (settings.width + 1) & !1;
        let height = (settings.height + 1) & !1;
        let limits = self.device.limits();
        ensure!(
            width <= limits.max_texture_dimension_2d && height <= limits.max_texture_dimension_2d,
            "Render dimensions exceed this GPU's {} pixel texture limit",
            limits.max_texture_dimension_2d
        );
        check_storage_size(
            &self.device,
            u64::from(width) * u64::from(height) * 16,
            "Render film",
        )?;

        if settings.mode.progressive() {
            check_storage_size(
                &self.device,
                u64::from(width) * u64::from(height) * 32,
                "Denoising guides",
            )?;
        }
        // Decode/bake before modifying the exportable film. Rejected HDRIs
        // leave both the last published frame and its linear values intact.
        let environment_key = if settings.mode == RenderMode::MaterialPreview {
            let p = &settings.preview;
            ensure!(
                p.rotation.is_finite()
                    && p.strength.is_finite()
                    && p.world_opacity.is_finite()
                    && p.background_blur.is_finite(),
                "Material Preview settings must be finite"
            );
            ensure!(
                (0.0..=1000.0).contains(&p.strength)
                    && (0.0..=1.0).contains(&p.world_opacity)
                    && (0.0..=1.0).contains(&p.background_blur),
                "Preview strength must be 0–1000; background opacity and blur must be 0–1"
            );
            let key = if p.use_scene_world {
                EnvironmentKey::Builtin(crate::StudioLight::Studio)
            } else {
                EnvironmentKey::new(p.studio, p.hdri_path.as_deref())?
            };
            self.preview_resources
                .prepare(&key, &self.device, &self.queue)?;
            Some(key)
        } else {
            None
        };
        let render_environment = match (&settings.path_tracing.environment, settings.mode) {
            (Some(environment), RenderMode::Rendered) => {
                ensure!(
                    environment.rotation.is_finite()
                        && environment.strength.is_finite()
                        && (0.0..=1000.0).contains(&environment.strength),
                    "Render environment rotation must be finite and strength 0–1000"
                );
                let key =
                    EnvironmentKey::new(environment.studio, environment.hdri_path.as_deref())?;
                self.preview_resources
                    .prepare(&key, &self.device, &self.queue)?;
                Some(key)
            }
            _ => None,
        };
        ensure!(
            settings.path_tracing.indirect_clamp.is_finite()
                && settings.path_tracing.indirect_clamp >= 0.0,
            "Indirect clamp must be finite and nonnegative"
        );

        self.prepare_kernels()?;
        if self.checked_revision != Some(revision) {
            scene.validate().context("Cannot render invalid scene")?;
            let key = (custom_cache_key(scene), ShaderFeatures::of(scene));
            if key != self.compiled_key {
                // Pipelines compile on first use (`render_batch_async`).
                let pipelines = |module| CustomPipelines {
                    module,
                    render: None,
                    preview: None,
                };
                self.custom_pipelines = None;
                self.shader_error = None;
                if !key.0.is_empty() {
                    match self.compile_custom(scene, key.1) {
                        Ok(module) => self.custom_pipelines = Some(pipelines(module)),
                        Err(error) => {
                            self.shader_error =
                                Some(format!("Custom shader: {error:#} · Using PBR fallback"));
                        }
                    }
                }
                if self.custom_pipelines.is_none() && key.1 != ShaderFeatures::default() {
                    let module = self.scene_module("Specialize the path tracer", &[], key.1)?;
                    self.custom_pipelines = Some(pipelines(module));
                }
                self.compiled_key = key;
            }
            let pass = settings.mode.pass();
            let key = self.material_key.update(scene);
            if self.materials.as_ref().map(|m| m.key) != Some(key) {
                let materials = MaterialResources::from_scene(scene);
                self.materials = Some(checked_gpu(&self.device, "Upload materials", || {
                    Ok(GpuMaterials {
                        key,
                        materials: upload(
                            &self.device,
                            &materials.openpbr,
                            "Supersolid materials",
                        )?,
                        texture_pixels: upload(
                            &self.device,
                            &materials.pixels,
                            "Supersolid texture pixels",
                        )?,
                        texture_levels: upload(
                            &self.device,
                            &materials.levels,
                            "Supersolid texture levels",
                        )?,
                    })
                })?);
            }
            let hash = geometry_hash_with(scene, pass, key);
            let traversal = self.active_traversal();
            if self.geometry_hash != Some(hash) && traversal == Traversal::Hardware {
                self.tracking = None;
                // It changes in place: after an error nothing is left of it.
                self.geometry_hash = None;
                let mut hardware = match self.geometry.take().map(|geometry| geometry.accel) {
                    Some(SceneAccel::Hardware(scene)) => scene,
                    _ => Box::new(HardwareScene::new(&self.device)?),
                };
                let updated = checked_gpu(&self.device, "Upload scene geometry", || {
                    hardware.update(&self.device, &self.queue, scene, pass)
                })?;
                self.geometry = Some(GpuGeometry {
                    triangles: hardware.triangles().clone(),
                    accel: SceneAccel::Hardware(hardware),
                    emissive: updated.emissive,
                    counts: [
                        updated.triangles,
                        u32::from(updated.triangles > 0),
                        updated.lights,
                    ],
                });
                self.geometry_hash = Some(hash);
            } else if self.geometry_hash != Some(hash) {
                self.tracking = None;
                let (geometry, wide) = match &self.live {
                    // The live object's triangles, tracked for patching.
                    Some(live) => {
                        let (mut geometry, tracked) =
                            Geometry::from_scene_tracking(scene, Some(live.object()), pass);
                        if let Some(tracked) = tracked {
                            let mut tracking = Tracking::new(&geometry, tracked, live.session());
                            let state = live.lock();
                            if tracking.matches(live, &state) {
                                tracking.apply_all(&mut geometry, &state);
                                drop(state);
                                self.tracking = Some(tracking);
                            }
                        }
                        (geometry, None)
                    }
                    None => traversal.prepare(scene, pass),
                };
                let replacement = checked_gpu(&self.device, "Upload scene geometry", || {
                    let (accel, nodes) =
                        SceneAccel::new(&geometry, wide.as_ref(), |words, label| {
                            upload(&self.device, words, label)
                        })?;
                    Ok(GpuGeometry {
                        triangles: upload(
                            &self.device,
                            &geometry.triangles,
                            "Supersolid triangles",
                        )?,
                        accel,
                        emissive: EmissiveGeometry::new(&geometry.triangles),
                        counts: [
                            geometry.triangles.len() as u32,
                            nodes,
                            geometry.lights.len() as u32,
                        ],
                    })
                })?;
                self.geometry = Some(replacement);
                self.geometry_hash = Some(hash);
            }
            self.checked_revision = Some(revision);
        }
        if !self.film.as_ref().is_some_and(|film| {
            film.width == width
                && film.height == height
                && film.has_guides == settings.mode.progressive()
        }) {
            self.film = Some(checked_gpu(&self.device, "Allocate render film", || {
                Ok(Film::new(
                    &self.device,
                    width,
                    height,
                    settings.mode.progressive(),
                    self.present_in_place,
                ))
            })?);
            self.accumulation_key = None;
        }
        // The light table follows every scene edit (lights are not geometry)
        // and the Rendered environment and clamp settings.
        let light_key = {
            let mut hasher = DefaultHasher::new();
            revision.hash(&mut hasher);
            self.geometry_hash.hash(&mut hasher);
            render_environment.hash(&mut hasher);
            if let Some(environment) = &settings.path_tracing.environment {
                environment.rotation.to_bits().hash(&mut hasher);
                environment.strength.to_bits().hash(&mut hasher);
            }
            settings
                .path_tracing
                .indirect_clamp
                .to_bits()
                .hash(&mut hasher);
            hasher.finish()
        };
        if self.light_table.as_ref().map(|(key, _)| *key) != Some(light_key) {
            let geometry = self.geometry.as_ref().context("Missing GPU geometry")?;
            let environment = match (&render_environment, &settings.path_tracing.environment) {
                (Some(key), Some(options)) => {
                    let prepared = self
                        .preview_resources
                        .get(key)
                        .context("Missing prepared render environment")?;
                    Some(EnvironmentLight {
                        map: &prepared.map,
                        rotation: options.rotation,
                        strength: options.strength,
                    })
                }
                _ => None,
            };
            let table = light_table(
                scene,
                &geometry.emissive,
                environment,
                settings.path_tracing.indirect_clamp,
                settings.mode.pass(),
            );
            let buffer = checked_gpu(&self.device, "Upload light table", || {
                upload(&self.device, &table, "Supersolid light table")
            })?;
            self.light_table = Some((light_key, buffer));
        }
        let live_patch = self.live_patch();
        if live_patch.is_some() && self.patcher.is_none() {
            self.patcher = Some(Patcher::new(&self.device)?);
        }
        let geometry = self.geometry.as_ref().context("Missing GPU geometry")?;
        let mut uniforms = Uniforms::new(
            scene,
            settings,
            width,
            height,
            self.samples,
            geometry.counts,
        );
        let mut hasher = DefaultHasher::new();
        let mut key_uniforms = uniforms;
        key_uniforms.image[2] = 0;
        if settings.mode == RenderMode::Rendered {
            key_uniforms.settings[1] = 0.0;
            key_uniforms.settings[2] = 0.0;
        }
        bytemuck::bytes_of(&key_uniforms).hash(&mut hasher);
        self.geometry_hash.hash(&mut hasher);
        if settings.mode == RenderMode::Rendered {
            revision.hash(&mut hasher);
        }
        environment_key.hash(&mut hasher);
        // Material Preview redraws when a light it shows changes.
        if settings.mode == RenderMode::Rendered
            || (settings.mode == RenderMode::MaterialPreview && settings.preview.scene_lights)
        {
            light_key.hash(&mut hasher);
        }
        let base_key = hasher.finish();
        let key = {
            let mut hasher = DefaultHasher::new();
            base_key.hash(&mut hasher);
            self.tracking
                .as_ref()
                .map(|tracking| (tracking.session, tracking.epoch))
                .hash(&mut hasher);
            hasher.finish()
        };
        // A live patch on an unchanged Solid or Wireframe view redraws only
        // the pixels around it; the film keeps the rest.
        let partial_region = match &live_patch {
            Some(patch)
                if matches!(settings.mode, RenderMode::Solid | RenderMode::Wireframe)
                    && self.partial_base == Some(base_key)
                    && self.samples > 0 =>
            {
                patch.bounds.and_then(|(min, max)| {
                    screen_region(&uniforms, min, max, PARTIAL_MARGIN, PARTIAL_PIXELS)
                })
            }
            _ => None,
        };
        if live_patch.is_none() && self.partial_dirty {
            // The stroke paused: settle the whole view.
            self.samples = 0;
            self.frame = None;
        }
        if self.accumulation_key != Some(key) {
            self.samples = 0;
            self.frame = None;
            self.accumulation_key = Some(key);
        }
        let limit = if settings.mode.progressive() {
            settings.max_samples.clamp(1, 1_000_000)
        } else {
            1
        };
        // The overlay is composited over the tone mapped film rather than into
        // it, so a film at its sample cap still redraws when the selection
        // changes. That display pass costs no sample and keeps the estimator.
        let refresh = self.samples >= limit;
        if refresh {
            if self.overlay_selection == Some(uniforms.settings[2]) {
                let mut frame = self.frame.clone().context("Missing completed frame")?;
                frame.reused = true;
                return Ok(frame);
            }
            uniforms.settings[3] = 1.0;
        }
        if let Some(region) = partial_region {
            uniforms.region = region;
        }
        self.partial_dirty = partial_region.is_some();
        self.partial_base = Some(base_key);
        let mut count = 1;
        if settings.mode == RenderMode::Rendered && !refresh {
            count = batch.clamp(1, MAX_BATCH).min(limit - self.samples);
            if settings.path_tracing.noise_threshold > 0.0 {
                // Adaptive sampling reads the film at powers of two.
                count = count.min((self.samples + 1).next_power_of_two() - self.samples);
            }
        }
        // The fast viewport denoiser filters what Rendered displays, not the
        // film, and yields to edit overlays as Open Image Denoise does.
        let denoise = settings.mode == RenderMode::Rendered
            && settings.gpu_denoise
            && !settings.edit_wireframe
            && !settings.edit_vertices;
        // The custom pipeline this mode draws with, compiled on first use.
        let custom_preview = if environment_key.is_some() {
            Some(true)
        } else {
            (settings.mode == RenderMode::Rendered).then_some(false)
        };
        if let (Some(preview), Some(custom)) = (custom_preview, &self.custom_pipelines)
            && (if preview {
                custom.preview.is_none()
            } else {
                custom.render.is_none()
            })
        {
            match self.custom_pipeline(&custom.module, preview) {
                Ok(pipeline) => {
                    if let Some(custom) = &mut self.custom_pipelines {
                        *if preview {
                            &mut custom.preview
                        } else {
                            &mut custom.render
                        } = Some(pipeline);
                    }
                }
                Err(error) => {
                    self.custom_pipelines = None;
                    self.shader_error =
                        Some(format!("Custom shader: {error:#} · Using PBR fallback"));
                }
            }
        }
        let materials = self.materials.as_ref().context("Missing materials")?;
        let film = self.film.as_ref().context("Missing GPU film")?;
        let light_buffer = &self.light_table.as_ref().context("Missing light table")?.1;
        let environment_view = match &render_environment {
            Some(key) => {
                &self
                    .preview_resources
                    .get(key)
                    .context("Missing prepared render environment")?
                    .radiance
            }
            None => &self.no_environment,
        };
        let mut patcher = self.patcher.take();
        #[cfg(target_os = "macos")]
        let surface = match &mut self.surfaces {
            Some(surfaces) => Some(surfaces.acquire(&self.device, width, height)?),
            None => None,
        };
        // Handles to the active kernels; the denoiser borrows `self` mutably.
        let (bindings, render_pipeline, preview_pipeline) = {
            let kernels = self.kernels();
            (
                kernels.bindings.clone(),
                kernels.render.clone(),
                kernels.preview.clone(),
            )
        };
        checked_gpu(&self.device, "Render viewport sample", || {
            let mut commands = Vec::with_capacity(count as usize + 1);
            // Live patches land before the samples that read the arrays.
            if let (Some(patch), Some(patcher), Some(nodes)) =
                (&live_patch, patcher.as_mut(), geometry.accel.nodes())
            {
                let mut encoder =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("Supersolid live mesh patch"),
                        });
                patcher.encode(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    &geometry.triangles,
                    nodes,
                    patch,
                );
                commands.push(encoder.finish());
            }
            for sample in 0..count {
                let last = sample + 1 == count;
                let offset = u64::from(sample) * self.uniform_slot;
                uniforms.image[2] = self.samples + sample;
                self.queue
                    .write_buffer(&self.uniforms, offset, bytemuck::bytes_of(&uniforms));
                let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("Supersolid scene and film"),
                    layout: &bindings,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: &self.uniforms,
                                offset,
                                size: wgpu::BufferSize::new(std::mem::size_of::<Uniforms>() as u64),
                            }),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: geometry.triangles.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: geometry.accel.resource(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: light_buffer.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: film.accumulation.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::TextureView(&film.view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 6,
                            resource: materials.materials.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 7,
                            resource: materials.texture_pixels.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 8,
                            resource: materials.texture_levels.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 9,
                            resource: film.guides.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 10,
                            resource: wgpu::BindingResource::TextureView(&self.bsdf_tables),
                        },
                        wgpu::BindGroupEntry {
                            binding: 11,
                            resource: wgpu::BindingResource::TextureView(environment_view),
                        },
                    ],
                });
                let mut encoder =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("Supersolid viewport sample and frame readback"),
                        });
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("Supersolid viewport sample"),
                        timestamp_writes: self.timer.as_ref().map(|timer| timer.writes(sample)),
                    });
                    let custom = self.custom_pipelines.as_ref();
                    pass.set_pipeline(if environment_key.is_some() {
                        custom
                            .and_then(|custom| custom.preview.as_ref())
                            .unwrap_or(&preview_pipeline)
                    } else if settings.mode == RenderMode::Rendered {
                        custom
                            .and_then(|custom| custom.render.as_ref())
                            .unwrap_or(&render_pipeline)
                    } else {
                        &render_pipeline
                    });
                    pass.set_bind_group(0, &group, &[]);
                    if let Some(key) = &environment_key {
                        let environment = self
                            .preview_resources
                            .get(key)
                            .context("Missing prepared preview environment")?;
                        pass.set_bind_group(1, &environment.group, &[]);
                    }
                    pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
                }
                // Every pass ends its command buffer: Apple GPUs drop the
                // timestamps of a compute pass that a copy follows in the
                // same one.
                commands.push(encoder.finish());
                if !last {
                    continue;
                }
                let encoder = |label| {
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some(label),
                        })
                };
                if denoise {
                    let mut encoder = encoder("Supersolid viewport denoiser");
                    self.denoiser.encode(
                        &self.device,
                        &mut encoder,
                        FilmBindings {
                            uniforms: wgpu::BufferBinding {
                                buffer: &self.uniforms,
                                offset,
                                size: wgpu::BufferSize::new(std::mem::size_of::<Uniforms>() as u64),
                            },
                            accumulation: &film.accumulation,
                            guides: &film.guides,
                            display: &film.view,
                            width,
                            height,
                        },
                        self.timer.as_ref().map(|timer| (timer, count)),
                    );
                    commands.push(encoder.finish());
                }
                #[cfg(target_os = "macos")]
                if let (Some(surfaces), Some((_, target))) = (&self.surfaces, &surface) {
                    let mut encoder = encoder("Supersolid presentation");
                    surfaces.encode(&self.device, &mut encoder, &film.view, target);
                    commands.push(encoder.finish());
                }
                let mut encoder = encoder("Supersolid frame readback");
                if !film.present_in_place {
                    copy_film(&mut encoder, &film.rgba, &film.readback, film.stride);
                }
                if let Some(timer) = &self.timer {
                    timer.resolve(
                        &mut encoder,
                        &film.readback,
                        film.image_bytes(),
                        count + if denoise { gpu_denoise::PASSES } else { 0 },
                    );
                }
                commands.push(encoder.finish());
            }
            // One command buffer per sample keeps each well under GPU watchdogs.
            self.queue.submit(commands);
            Ok(())
        })?;
        self.patcher = patcher;
        // Presented in place without a timer, nothing is read back: the frame
        // is done when the queue is. Otherwise the readback (the image rows,
        // then the timestamps) says so.
        let padded = if film.present_in_place && self.timer.is_none() {
            submitted_work_done(&self.queue).await;
            Vec::new()
        } else {
            read_buffer_async(&self.device, &film.readback).await?
        };
        let (image, stamps) = padded.split_at(film.image_bytes().min(padded.len() as u64) as usize);
        let gpu_ms = self
            .timer
            .as_ref()
            .and_then(|timer| timer.repeated_milliseconds(stamps, 0..count));
        let denoise_ms = self
            .timer
            .as_ref()
            .filter(|_| denoise)
            .and_then(|timer| timer.milliseconds(stamps, count..count + gpu_denoise::PASSES));
        let (pixels, texture) = if film.present_in_place {
            let texture = FrameTexture {
                texture: film.rgba.clone(),
                device: self.device.clone(),
                queue: self.queue.clone(),
            };
            (Vec::new(), Some(texture))
        } else {
            (unpad_rows(image, film.stride, width), None)
        };
        if !refresh {
            self.samples += count;
        }
        self.overlay_selection = Some(uniforms.settings[2]);
        let frame = Frame {
            width,
            height,
            rgba: pixels.into(),
            texture,
            #[cfg(target_os = "macos")]
            surface: surface.map(|(surface, _)| surface),
            samples: self.samples,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            gpu_ms,
            gpu_denoised: denoise,
            denoise_ms,
            shader_error: self.shader_error.clone(),
            reused: false,
        };
        self.frame = Some(frame.clone());
        Ok(frame)
    }

    pub fn read_rgba8(&mut self) -> Result<(Vec<u8>, u32, u32)> {
        let frame = self
            .frame
            .as_ref()
            .filter(|frame| frame.texture.is_none())
            .context("Render an image before exporting")?;
        Ok((frame.rgba.to_vec(), frame.width, frame.height))
    }

    pub fn export_png(&mut self, path: &Path) -> Result<()> {
        let frame = self
            .frame
            .as_ref()
            .filter(|frame| frame.texture.is_none())
            .context("Render an image before exporting")?;
        image::save_buffer_with_format(
            path,
            &frame.rgba,
            frame.width,
            frame.height,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .with_context(|| format!("Could not export {}", path.display()))
    }

    /// Normalized scene-linear RGBA before exposure/tonemapping, with alpha 1.
    pub async fn read_linear_pixels_async(&self) -> Result<Vec<[f32; 4]>> {
        let film = self
            .film
            .as_ref()
            .filter(|_| self.frame.is_some())
            .context("Render an image before reading pixels")?;
        Ok(self
            .read_float_buffer(&film.accumulation)
            .await?
            .iter()
            .map(|value| crate::denoise::normalized(*value, value[3]))
            .collect())
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn read_denoise_guides(&self) -> Result<crate::denoise::GuidePixels> {
        pollster::block_on(self.read_denoise_guides_async())
    }

    pub async fn read_denoise_guides_async(&self) -> Result<crate::denoise::GuidePixels> {
        let film = self
            .film
            .as_ref()
            .filter(|f| f.has_guides && self.frame.is_some())
            .context("Render a path-traced image before reading denoising guides")?;
        let values = self.read_float_buffer(&film.guides).await?;
        let (albedo, normal) = values
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| crate::denoise::normalized_guides(pair[0], pair[1]))
            .unzip();
        Ok((albedo, normal))
    }

    async fn read_float_buffer(&self, source: &wgpu::Buffer) -> Result<Vec<[f32; 4]>> {
        let readback = checked_gpu(&self.device, "Read scene-linear film", || {
            let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Supersolid scene-linear readback"),
                size: source.size(),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.copy_buffer_to_buffer(source, 0, &readback, 0, readback.size());
            self.queue.submit([encoder.finish()]);
            Ok(readback)
        })?;
        let bytes = read_buffer_async(&self.device, &readback).await?;
        // Read POD values without assuming Vec<u8> has float alignment. Sums
        // stay unnormalized: only the caller knows which weight applies.
        Ok(bytes
            .as_chunks::<16>()
            .0
            .iter()
            .map(|bytes| bytemuck::pod_read_unaligned::<[f32; 4]>(bytes))
            .collect())
    }
}

impl Film {
    /// Bytes of padded image rows at the start of the readback buffer.
    fn image_bytes(&self) -> u64 {
        if self.present_in_place {
            0
        } else {
            u64::from(self.stride) * u64::from(self.height)
        }
    }

    fn new(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        has_guides: bool,
        present_in_place: bool,
    ) -> Self {
        let rgba = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Supersolid RGBA film"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: if present_in_place {
                wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::TEXTURE_BINDING
            } else {
                wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC
            },
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = rgba.create_view(&wgpu::TextureViewDescriptor::default());
        let accumulation = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Supersolid scene-linear accumulation"),
            size: u64::from(width) * u64::from(height) * 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let guide = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: if has_guides {
                    u64::from(width) * u64::from(height) * 32
                } else {
                    32
                },
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            })
        };
        let guides = guide("Supersolid denoising albedo and normals");
        let stride = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Supersolid RGBA frame readback"),
            // The pass timestamps follow the image rows.
            size: if present_in_place {
                TIMER_BYTES
            } else {
                u64::from(stride) * u64::from(height) + TIMER_BYTES
            },
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            width,
            height,
            rgba,
            view,
            accumulation,
            guides,
            has_guides,
            readback,
            stride,
            present_in_place,
        }
    }
}

impl Kernels {
    fn new(
        device: &wgpu::Device,
        traversal: Traversal,
        preview_resources: &PreviewResources,
    ) -> Result<Self> {
        checked_gpu(device, "Initialize Supersolid shaders", || {
            // The built-in module also carries the fast viewport denoiser. It
            // leaves out every optional path tracer feature (`ShaderFeatures`).
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Supersolid viewport and path tracer"),
                source: portable_source(
                    device,
                    format!(
                        "{}\n{}",
                        specialized_wgsl_source(&[], traversal, ShaderFeatures::default()),
                        gpu_denoise::SOURCE
                    ),
                )?,
            });
            let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Supersolid scene and film bindings"),
                entries: &[
                    buffer_layout(0, wgpu::BufferBindingType::Uniform),
                    buffer_layout(1, wgpu::BufferBindingType::Storage { read_only: true }),
                    traversal.binding(),
                    buffer_layout(3, wgpu::BufferBindingType::Storage { read_only: true }),
                    buffer_layout(4, wgpu::BufferBindingType::Storage { read_only: false }),
                    storage_texture_layout(5, wgpu::TextureFormat::Rgba8Unorm),
                    buffer_layout(6, wgpu::BufferBindingType::Storage { read_only: true }),
                    buffer_layout(7, wgpu::BufferBindingType::Storage { read_only: true }),
                    buffer_layout(8, wgpu::BufferBindingType::Storage { read_only: true }),
                    buffer_layout(9, wgpu::BufferBindingType::Storage { read_only: false }),
                    texture_layout(10, wgpu::TextureViewDimension::D2Array),
                    texture_layout(11, wgpu::TextureViewDimension::D2),
                ],
            });
            let render_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Supersolid render layout"),
                bind_group_layouts: &[Some(&bindings)],
                immediate_size: 0,
            });
            let preview_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Supersolid Material Preview layout"),
                bind_group_layouts: &[Some(&bindings), Some(&preview_resources.bindings)],
                immediate_size: 0,
            });
            // Metal takes seconds for the expanded kernels the first time, so
            // they compile side by side there.
            let parallel = device.adapter_info().backend == wgpu::Backend::Metal;
            let compile = |layout, entry| {
                checked_gpu(device, "Initialize Supersolid shaders", || {
                    Ok(pipeline(device, &module, layout, entry))
                })
            };
            let (render, preview) = both(
                parallel,
                || compile(&render_layout, "render_main"),
                || compile(&preview_layout, "preview_main"),
            );
            Ok(Self {
                traversal,
                render: render?,
                preview: preview?,
                module,
                bindings,
            })
        })
    }
}

/// Copy the whole film into a `MAP_READ` buffer with `stride` bytes per row.
fn copy_film(
    encoder: &mut wgpu::CommandEncoder,
    film: &wgpu::Texture,
    readback: &wgpu::Buffer,
    stride: u32,
) {
    encoder.copy_texture_to_buffer(
        film.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(film.height()),
            },
        },
        film.size(),
    );
}

/// Drop the row padding of a texture readback.
fn unpad_rows(padded: &[u8], stride: u32, width: u32) -> Vec<u8> {
    let row = width as usize * 4;
    let mut pixels = Vec::with_capacity(padded.len() / stride as usize * row);
    for padded_row in padded.chunks(stride as usize) {
        pixels.extend_from_slice(&padded_row[..row]);
    }
    pixels
}

/// Resolve once the GPU has finished everything submitted so far.
async fn submitted_work_done(queue: &wgpu::Queue) {
    let state = Arc::new(Mutex::new(MapState::default()));
    let callback_state = state.clone();
    queue.on_submitted_work_done(move || {
        let mut state = callback_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.result = Some(Ok(()));
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    });
    let _ = MapFuture(state).await;
}

/// Uniform slot stride: the uniforms rounded up to the offset alignment.
fn uniform_slot(device: &wgpu::Device) -> u64 {
    let align = u64::from(device.limits().min_uniform_buffer_offset_alignment);
    (std::mem::size_of::<Uniforms>() as u64).div_ceil(align) * align
}

fn upload<T: Pod>(device: &wgpu::Device, values: &[T], label: &str) -> Result<wgpu::Buffer> {
    let size = std::mem::size_of_val(values)
        .max(std::mem::size_of::<T>())
        .max(16) as u64;
    check_storage_size(device, size, label)?;
    if values.is_empty() {
        return Ok(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        }));
    }
    Ok(
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(values),
            usage: wgpu::BufferUsages::STORAGE,
        }),
    )
}

fn check_storage_size(device: &wgpu::Device, size: u64, label: &str) -> Result<()> {
    let limit = device
        .limits()
        .max_storage_buffer_binding_size
        .min(device.limits().max_buffer_size);
    ensure!(
        size <= limit,
        "{label} requires {size} bytes, exceeding this GPU's {limit} byte storage-buffer limit"
    );
    Ok(())
}

/// Completion state shared between a `map_async` callback and its future.
#[derive(Default)]
struct MapState {
    result: Option<std::result::Result<(), wgpu::BufferAsyncError>>,
    waker: Option<Waker>,
}

struct MapFuture(Arc<Mutex<MapState>>);

impl Future for MapFuture {
    type Output = std::result::Result<(), wgpu::BufferAsyncError>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state.result.take() {
            Some(result) => Poll::Ready(result),
            None => {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// Map a `MAP_READ` buffer and copy its bytes. Natively this blocks in
/// `Device::poll` until the GPU finishes, so the future is already complete
/// when awaited. In the browser the event loop resolves it later.
pub(crate) async fn read_buffer_async(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
) -> Result<Vec<u8>> {
    let state = Arc::new(Mutex::new(MapState::default()));
    let callback_state = state.clone();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let mut state = callback_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.result = Some(result);
            if let Some(waker) = state.waker.take() {
                waker.wake();
            }
        });
    #[cfg(not(target_family = "wasm"))]
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .context("GPU command completion failed")?;
    #[cfg(target_family = "wasm")]
    let _ = device;
    MapFuture(state)
        .await
        .context("Could not map GPU readback")?;
    let bytes = buffer
        .slice(..)
        .get_mapped_range()
        .map_err(|error| anyhow!("{error}"))?
        .to_vec();
    buffer.unmap();
    Ok(bytes)
}

/// wgpu reports validation/allocation failures asynchronously. Capture every
/// scope even on early returns so malformed resources produce usable errors.
/// The browser cannot block on the scopes; WebGPU reports uncaptured errors to
/// the console there, and the action's own result is returned.
pub(super) fn checked_gpu<T>(
    device: &wgpu::Device,
    label: &str,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    #[cfg(not(target_family = "wasm"))]
    {
        let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let result = action();
        // Scopes pop innermost first; each pop takes effect immediately.
        let pending = [validation.pop(), internal.pop(), out_of_memory.pop()];
        let errors: Vec<String> = pending
            .into_iter()
            .filter_map(pollster::block_on)
            .map(|error| error.to_string())
            .collect();
        if !errors.is_empty() {
            return Err(anyhow!("{label}: {}", errors.join("; ")));
        }
        result.with_context(|| label.to_string())
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = device;
        action().with_context(|| label.to_string())
    }
}

/// Runs both: `parallel` on two threads, else in turn.
#[cfg(not(target_family = "wasm"))]
fn both<T: Send>(
    parallel: bool,
    first: impl FnOnce() -> T,
    second: impl FnOnce() -> T + Send,
) -> (T, T) {
    if !parallel {
        return (first(), second());
    }
    std::thread::scope(|scope| {
        let second = scope.spawn(second);
        let first = first();
        match second.join() {
            Ok(second) => (first, second),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}
/// Runs both in turn: browsers keep the device on one thread.
#[cfg(target_family = "wasm")]
fn both<T>(_: bool, first: impl FnOnce() -> T, second: impl FnOnce() -> T) -> (T, T) {
    (first(), second())
}

/// WGSL as `device` should compile it; every shader module goes through here.
#[cfg(not(target_family = "wasm"))]
pub(super) use crate::inline::portable_source;
#[cfg(target_family = "wasm")]
pub(super) fn portable_source(
    _: &wgpu::Device,
    source: String,
) -> Result<wgpu::ShaderSource<'static>> {
    Ok(wgpu::ShaderSource::Wgsl(source.into()))
}

pub(super) fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    entry: &str,
) -> wgpu::ComputePipeline {
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry),
        layout: Some(layout),
        module,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    })
}

pub(super) fn buffer_layout(
    binding: u32,
    ty: wgpu::BufferBindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(super) fn texture_layout(
    binding: u32,
    dimension: wgpu::TextureViewDimension,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: dimension,
            multisampled: false,
        },
        count: None,
    }
}

pub(super) fn storage_texture_layout(
    binding: u32,
    format: wgpu::TextureFormat,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format,
            view_dimension: wgpu::TextureViewDimension::D2,
        },
        count: None,
    }
}

/// Bake the directional albedo tables of pathtrace.wgsl once per device:
/// 32 x 32 texels in 18 layers, written by the `bake_bsdf_tables` kernel.
/// Also returns a 1 x 1 black environment for frames without one.
fn bake_bsdf_tables(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    module: &wgpu::ShaderModule,
) -> (wgpu::TextureView, wgpu::TextureView) {
    let texture = |label, width, height, layers, storage: bool| {
        let mut usage = wgpu::TextureUsages::TEXTURE_BINDING;
        if storage {
            usage |= wgpu::TextureUsages::STORAGE_BINDING;
        }
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    };
    let tables = texture("Supersolid OpenPBR albedo tables", 32, 32, 18, true);
    let view = tables.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    let empty = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Supersolid empty table bake bindings"),
        entries: &[],
    });
    let output = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Supersolid albedo table output"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format: wgpu::TextureFormat::Rgba32Float,
                view_dimension: wgpu::TextureViewDimension::D2Array,
            },
            count: None,
        }],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("Supersolid albedo table bake layout"),
        bind_group_layouts: &[Some(&empty), Some(&empty), Some(&empty), Some(&output)],
        immediate_size: 0,
    });
    let bake = pipeline(device, module, &layout, "bake_bsdf_tables");
    let empty_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Supersolid empty table bake group"),
        layout: &empty,
        entries: &[],
    });
    let output_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Supersolid albedo table output"),
        layout: &output,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("Supersolid albedo table bake"),
    });
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Supersolid albedo table bake"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&bake);
        for group in 0..3 {
            pass.set_bind_group(group, &empty_group, &[]);
        }
        pass.set_bind_group(3, &output_group, &[]);
        pass.dispatch_workgroups(4, 4, 18);
    }
    queue.submit([encoder.finish()]);
    let black = texture("Supersolid absent environment", 1, 1, 1, false);
    let black_view = black.create_view(&wgpu::TextureViewDescriptor::default());
    (view, black_view)
}
