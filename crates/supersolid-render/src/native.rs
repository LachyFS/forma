#[cfg(test)]
#[path = "preview_acceleration_tests.rs"]
mod acceleration_tests;

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::Path,
    time::Instant,
};

use anyhow::{Context, Result, anyhow, ensure};
use bytemuck::Pod;
use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::CFDictionary,
    number::CFNumber,
    string::CFString,
};
use core_video::{
    metal_texture::{CVMetalTexture, CVMetalTextureGetTexture, CVMetalTextureKeys},
    metal_texture_cache::CVMetalTextureCache,
    pixel_buffer::{
        CVPixelBuffer, CVPixelBufferKeys, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    },
    pixel_buffer_pool::CVPixelBufferPool,
};
use foreign_types::ForeignTypeRef;
use metal::*;
use supersolid_core::{Scene, ShaderLanguage};

use crate::{
    RenderMode, RenderSettings,
    bvh::Geometry,
    material::{
        MaterialResources, custom_cache_key, custom_sources, shader_source, validate_language,
    },
    preview::{EnvironmentKey, PreviewResources},
    render_data::{Uniforms, geometry_hash},
};

#[derive(Clone)]
pub struct Frame {
    pub surface: CVPixelBuffer,
    pub samples: u32,
    pub elapsed_ms: f64,
    pub shader_error: Option<String>,
    /// The last picture again: nothing it shows had changed.
    pub reused: bool,
}

// SAFETY: A published pixel buffer is immutable, GPU writes have completed, and
// CoreVideo retain/release are thread-safe. The renderer NEVER overwrites a
// published buffer. CVPixelBufferPool recycles storage only after all owners,
// including GPUI's Metal texture cache, have released their references.
unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

struct Film {
    width: u32,
    height: u32,
    rgba: Texture,
    accumulation: Buffer,
    albedo: Buffer,
    normal: Buffer,
    has_guides: bool,
    pool: CVPixelBufferPool,
}

struct GpuGeometry {
    triangles: Buffer,
    nodes: Buffer,
    lights: Buffer,
    materials: Buffer,
    texture_pixels: Buffer,
    texture_levels: Buffer,
    counts: [u32; 3],
    opaque_preview: bool,
    plain_preview: bool,
    triangle_objects: Vec<u32>,
    preview_acceleration: Option<AccelerationStructure>,
    preview_selection_acceleration: Option<(u32, AccelerationStructure)>,
}

/// Create and use on one worker thread. GPU completion is synchronous, while the
/// application can keep its event loop responsive independently of render cost.
pub struct Renderer {
    device: Device,
    queue: CommandQueue,
    render_pipeline: ComputePipelineState,
    solid_pipeline: ComputePipelineState,
    preview_pipeline: ComputePipelineState,
    opaque_preview_pipeline: ComputePipelineState,
    plain_preview_pipeline: ComputePipelineState,
    custom_pipelines: Option<(ComputePipelineState, ComputePipelineState)>,
    compiled_codes: Vec<(ShaderLanguage, String)>,
    shader_error: Option<String>,
    accelerated_preview: bool,
    preview_resources: PreviewResources,
    convert_pipeline: ComputePipelineState,
    texture_cache: CVMetalTextureCache,
    geometry: Option<GpuGeometry>,
    geometry_hash: Option<u64>,
    checked_revision: Option<u64>,
    film: Option<Film>,
    accumulation_key: Option<u64>,
    overlay_selection: Option<f32>,
    samples: u32,
    frame: Option<Frame>,
}

/// Compile the exact preview/render entry points before committing an editor
/// draft. Call on a background executor; errors retain Metal's line diagnostics.
pub fn validate_custom_shaders(scene: &Scene) -> Result<()> {
    scene.validate()?;
    validate_language(scene, ShaderLanguage::Metal)?;
    objc::rc::autoreleasepool(|| {
        let device = Device::system_default().context("No Metal GPU is available")?;
        let codes = custom_sources(scene);
        compile_surface_pipelines(&device, &codes, device.supports_raytracing())?;
        Ok(())
    })
}

fn compile_surface_pipelines(
    device: &DeviceRef,
    codes: &[&str],
    accelerated: bool,
) -> Result<(ComputePipelineState, ComputePipelineState)> {
    let source = shader_source(codes, accelerated);
    let options = CompileOptions::new();
    options.set_fast_math_enabled(false);
    let library = device
        .new_library_with_source(&source, &options)
        .map_err(|e| anyhow!("{e}"))?;
    let pipeline = |name| -> Result<ComputePipelineState> {
        let function = library
            .get_function(name, None)
            .map_err(|e| anyhow!("{e}"))?;
        device
            .new_compute_pipeline_state_with_function(&function)
            .map_err(|e| anyhow!("{e}"))
    };
    Ok((pipeline("render_main")?, pipeline("preview_main")?))
}

impl Renderer {
    pub fn new() -> Result<Self> {
        Self::with_preview_acceleration(true)
    }

    fn with_preview_acceleration(enable: bool) -> Result<Self> {
        objc::rc::autoreleasepool(|| {
            let device = Device::system_default().context("No Metal GPU is available")?;
            let accelerated_preview = enable && device.supports_raytracing();
            let source = shader_source(&[], accelerated_preview);
            let options = CompileOptions::new();
            // Preserve finite/NaN and reciprocal semantics in ray intersection.
            options.set_fast_math_enabled(false);
            let library = device
                .new_library_with_source(&source, &options)
                .map_err(|error| anyhow!("Metal shader compilation failed: {error}"))?;
            let render_function = library
                .get_function("render_main", None)
                .map_err(|error| anyhow!(error))?;
            let convert_function = library
                .get_function("rgba_to_nv12", None)
                .map_err(|error| anyhow!(error))?;
            let preview_function = library
                .get_function("preview_main", None)
                .map_err(|e| anyhow!(e))?;
            let preview_pipeline = device
                .new_compute_pipeline_state_with_function(&preview_function)
                .map_err(|e| anyhow!(e))?;
            let specialized_preview = |defines: &str| -> Result<ComputePipelineState> {
                let source = format!("{defines}\n{source}");
                let library = device
                    .new_library_with_source(&source, &options)
                    .map_err(|e| anyhow!(e))?;
                let function = library
                    .get_function("preview_main", None)
                    .map_err(|e| anyhow!(e))?;
                device
                    .new_compute_pipeline_state_with_function(&function)
                    .map_err(|e| anyhow!(e))
            };
            let opaque_preview_pipeline =
                specialized_preview("#define SUPERSOLID_PREVIEW_OPAQUE 1")?;
            let plain_preview_pipeline = specialized_preview(
                "#define SUPERSOLID_PREVIEW_OPAQUE 1\n#define SUPERSOLID_PREVIEW_PLAIN 1",
            )?;
            let preview_resources = PreviewResources::new(&device, &library)?;
            let solid_function = library
                .get_function("solid_main", None)
                .map_err(|e| anyhow!(e))?;
            let solid_pipeline = device
                .new_compute_pipeline_state_with_function(&solid_function)
                .map_err(|e| anyhow!(e))?;
            let render_pipeline = device
                .new_compute_pipeline_state_with_function(&render_function)
                .map_err(|error| anyhow!(error))?;
            let convert_pipeline = device
                .new_compute_pipeline_state_with_function(&convert_function)
                .map_err(|error| anyhow!(error))?;
            let texture_cache =
                CVMetalTextureCache::new(None, device.clone(), None).map_err(|status| {
                    anyhow!("CoreVideo Metal texture cache creation failed: {status}")
                })?;
            let queue = device.new_command_queue();
            Ok(Self {
                device,
                queue,
                render_pipeline,
                solid_pipeline,
                preview_pipeline,
                opaque_preview_pipeline,
                plain_preview_pipeline,
                custom_pipelines: None,
                compiled_codes: Vec::new(),
                shader_error: None,
                accelerated_preview,
                preview_resources,
                convert_pipeline,
                texture_cache,
                geometry: None,
                geometry_hash: None,
                checked_revision: None,
                film: None,
                accumulation_key: None,
                overlay_selection: None,
                samples: 0,
                frame: None,
            })
        })
    }

    pub fn device_name(&self) -> String {
        self.device.name().to_string()
    }

    /// One sample per call. Camera, world and settings invalidate the film
    /// automatically; callers increment revision after geometry/material edits.
    /// Odd dimensions round up for NV12's 2x2 chroma planes.
    pub fn render(
        &mut self,
        scene: &Scene,
        settings: &RenderSettings,
        revision: u64,
    ) -> Result<Frame> {
        objc::rc::autoreleasepool(|| self.render_inner(scene, settings, revision))
    }

    fn render_inner(
        &mut self,
        scene: &Scene,
        settings: &RenderSettings,
        revision: u64,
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
        // Prepare before changing the film or geometry: a rejected HDR load
        // leaves the last published and exportable frame intact.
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
        let width = (settings.width + 1) & !1;
        let height = (settings.height + 1) & !1;
        if self.checked_revision != Some(revision) {
            scene.validate().context("Cannot render invalid scene")?;
            let codes = custom_sources(scene);
            let cache_key = custom_cache_key(scene);
            if cache_key != self.compiled_codes {
                // Commit both pipelines together. A bad shader loaded from disk
                // uses the built-in PBR fallback and reports its compiler log.
                match validate_language(scene, ShaderLanguage::Metal).and_then(|()| {
                    compile_surface_pipelines(&self.device, &codes, self.accelerated_preview)
                }) {
                    Ok(pipelines) => {
                        self.custom_pipelines = Some(pipelines);
                        self.shader_error = None;
                    }
                    Err(error) => {
                        self.custom_pipelines = None;
                        self.shader_error =
                            Some(format!("Custom shader: {error:#} · Using PBR fallback"));
                    }
                }
                self.compiled_codes = cache_key;
            }
            let hash = geometry_hash(scene, settings.mode.pass());
            if self.geometry_hash != Some(hash) {
                let geometry = Geometry::from_scene_for(scene, settings.mode.pass());
                let materials = MaterialResources::from_scene(scene);
                self.geometry = Some(GpuGeometry {
                    triangles: upload(&self.device, &geometry.triangles),
                    nodes: upload(&self.device, &geometry.nodes),
                    lights: upload(&self.device, &geometry.lights),
                    materials: upload(&self.device, &materials.materials),
                    texture_pixels: upload(&self.device, &materials.pixels),
                    texture_levels: upload(&self.device, &materials.levels),
                    counts: [
                        geometry.triangles.len() as u32,
                        geometry.nodes.len() as u32,
                        geometry.lights.len() as u32,
                    ],
                    plain_preview: scene.materials.iter().all(|m| {
                        crate::material::legacy_kind(&m.material)
                            == supersolid_core::ShaderKind::Pbr
                            && m.material.textures.iter().all(Option::is_none)
                    }),
                    opaque_preview: scene.materials.iter().all(|m| {
                        crate::material::legacy_kind(&m.material)
                            == supersolid_core::ShaderKind::Pbr
                    }),
                    preview_acceleration: None,
                    triangle_objects: geometry
                        .triangles
                        .iter()
                        .map(|t| t.params[2] as u32)
                        .collect(),
                    preview_selection_acceleration: None,
                });
                self.geometry_hash = Some(hash);
            }
            self.checked_revision = Some(revision);
        }
        if !self.film.as_ref().is_some_and(|film| {
            film.width == width
                && film.height == height
                && film.has_guides == settings.mode.progressive()
        }) {
            self.film = Some(Film::new(
                &self.device,
                width,
                height,
                settings.mode.progressive(),
            )?);
            self.accumulation_key = None;
            self.texture_cache.flush(0);
        }
        let geometry = self.geometry.as_mut().context("Missing GPU geometry")?;
        let accelerated_viewport = self.accelerated_preview
            && matches!(
                settings.mode,
                RenderMode::Solid | RenderMode::MaterialPreview
            );
        if accelerated_viewport {
            geometry.prepare_preview_acceleration(&self.device, &self.queue)?;
        }
        let mut uniforms = Uniforms::new(
            scene,
            settings,
            width,
            height,
            self.samples,
            geometry.counts,
        );
        if accelerated_viewport && uniforms.settings[2] > 0.0 {
            geometry.prepare_preview_selection(
                &self.device,
                &self.queue,
                uniforms.settings[2] as u32,
            )?;
        }
        let mut hasher = DefaultHasher::new();
        // Sample count and stopping target don't change the estimator. Increasing
        // max_samples therefore resumes the existing film without throwing it away.
        let mut key_uniforms = uniforms;
        key_uniforms.image[2] = 0;
        if settings.mode == crate::RenderMode::Rendered {
            // Editor-only state has no effect on the rendered film.
            key_uniforms.settings[1] = 0.0;
            key_uniforms.settings[2] = 0.0;
        }
        bytemuck::bytes_of(&key_uniforms).hash(&mut hasher);
        self.geometry_hash.hash(&mut hasher);
        if settings.mode == crate::RenderMode::Rendered {
            // Preserve the path tracer's explicit revision invalidation contract.
            revision.hash(&mut hasher);
        }
        environment_key.hash(&mut hasher);
        let key = hasher.finish();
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
        uniforms.image[2] = self.samples;
        let film = self.film.as_ref().context("Missing GPU film")?;
        let surface = film
            .pool
            .create_pixel_buffer()
            .map_err(|status| anyhow!("CoreVideo pixel buffer allocation failed: {status}"))?;
        let texture_attributes = CFDictionary::from_CFType_pairs(&[(
            CVMetalTextureKeys::Usage.into(),
            CFNumber::from(
                (MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite).bits() as i64,
            )
            .as_CFType(),
        )]);
        let y = self
            .texture_cache
            .create_texture_from_image(
                surface.as_concrete_TypeRef(),
                Some(&texture_attributes),
                MTLPixelFormat::R8Unorm,
                width as usize,
                height as usize,
                0,
            )
            .map_err(|status| anyhow!("CoreVideo luma texture failed: {status}"))?;
        let uv = self
            .texture_cache
            .create_texture_from_image(
                surface.as_concrete_TypeRef(),
                Some(&texture_attributes),
                MTLPixelFormat::RG8Unorm,
                width as usize / 2,
                height as usize / 2,
                1,
            )
            .map_err(|status| anyhow!("CoreVideo chroma texture failed: {status}"))?;
        let command = self.queue.new_command_buffer();
        command.set_label("Supersolid viewport sample and surface conversion");
        {
            let encoder = command.new_compute_command_encoder();
            let pipeline = if settings.mode == RenderMode::MaterialPreview {
                if geometry.plain_preview {
                    &self.plain_preview_pipeline
                } else if geometry.opaque_preview {
                    &self.opaque_preview_pipeline
                } else {
                    self.custom_pipelines
                        .as_ref()
                        .map(|p| &p.1)
                        .unwrap_or(&self.preview_pipeline)
                }
            } else if settings.mode == RenderMode::Solid && accelerated_viewport {
                &self.solid_pipeline
            } else if settings.mode == RenderMode::Rendered {
                self.custom_pipelines
                    .as_ref()
                    .map(|p| &p.0)
                    .unwrap_or(&self.render_pipeline)
            } else {
                &self.render_pipeline
            };
            encoder.set_compute_pipeline_state(pipeline);
            encoder.set_buffer(0, Some(&geometry.triangles), 0);
            encoder.set_buffer(1, Some(&geometry.nodes), 0);
            encoder.set_bytes(
                2,
                std::mem::size_of::<Uniforms>() as u64,
                (&uniforms as *const Uniforms).cast(),
            );
            encoder.set_buffer(3, Some(&film.accumulation), 0);
            encoder.set_buffer(4, Some(&geometry.lights), 0);
            encoder.set_buffer(6, Some(&geometry.materials), 0);
            encoder.set_buffer(7, Some(&geometry.texture_pixels), 0);
            encoder.set_buffer(8, Some(&geometry.texture_levels), 0);
            if settings.mode.progressive() {
                encoder.set_buffer(9, Some(&film.albedo), 0);
                encoder.set_buffer(10, Some(&film.normal), 0);
            }
            encoder.set_texture(0, Some(&film.rgba));
            if accelerated_viewport {
                encoder.set_acceleration_structure(5, geometry.preview_acceleration.as_deref());
                // Bind a valid structure even with no selection; the shader
                // skips these rays when the selected object index is zero.
                let selected = geometry
                    .preview_selection_acceleration
                    .as_ref()
                    .map(|(_, acceleration)| acceleration.as_ref())
                    .or(geometry.preview_acceleration.as_deref());
                encoder.set_acceleration_structure(11, selected);
            }
            if let Some(key) = &environment_key {
                let env = self
                    .preview_resources
                    .get(key)
                    .context("Missing prepared preview environment")?;
                encoder.set_texture(1, Some(&env.radiance));
                encoder.set_texture(2, Some(&env.diffuse));
                encoder.set_texture(3, Some(&env.specular));
                encoder.set_texture(4, self.preview_resources.brdf.as_deref());
            }
            dispatch(encoder, pipeline, width, height);
            encoder.end_encoding();
        }
        {
            let encoder = command.new_compute_command_encoder();
            encoder.set_compute_pipeline_state(&self.convert_pipeline);
            encoder.set_texture(0, Some(&film.rgba));
            encoder.set_texture(1, Some(texture_ref(&y)?));
            encoder.set_texture(2, Some(texture_ref(&uv)?));
            dispatch(encoder, &self.convert_pipeline, width / 2, height / 2);
            encoder.end_encoding();
        }
        command.commit();
        command.wait_until_completed();
        ensure!(
            command.status() == MTLCommandBufferStatus::Completed,
            "Metal render command failed ({:?})",
            command.status()
        );
        // Keep CVMetalTexture wrappers alive until completion, retaining their
        // underlying IOSurface ownership across both command encoders.
        drop((y, uv));
        if !refresh {
            self.samples += 1;
        }
        self.overlay_selection = Some(uniforms.settings[2]);
        let frame = Frame {
            shader_error: self.shader_error.clone(),
            surface,
            samples: self.samples,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            reused: false,
        };
        self.frame = Some(frame.clone());
        Ok(frame)
    }

    /// Explicit normalized scene-linear readback for numerical validation.
    pub fn read_linear_pixels(&self) -> Result<Vec<[f32; 4]>> {
        let film = self
            .film
            .as_ref()
            .filter(|_| self.frame.is_some())
            .context("Render an image before reading the linear film")?;
        Ok(self
            .read_float_buffer(&film.accumulation)?
            .iter()
            .map(|value| crate::denoise::normalized(*value, value[3]))
            .collect())
    }

    pub fn read_denoise_guides(&self) -> Result<crate::denoise::GuidePixels> {
        let film = self
            .film
            .as_ref()
            .filter(|f| f.has_guides && self.frame.is_some())
            .context("Render a path-traced image before reading denoising guides")?;
        Ok(self
            .read_float_buffer(&film.albedo)?
            .iter()
            .zip(self.read_float_buffer(&film.normal)?)
            .map(|(albedo, normal)| crate::denoise::normalized_guides(*albedo, normal))
            .unzip())
    }

    fn read_float_buffer(&self, source: &BufferRef) -> Result<Vec<[f32; 4]>> {
        objc::rc::autoreleasepool(|| {
            let size = source.length();
            let buffer = self
                .device
                .new_buffer(size, MTLResourceOptions::StorageModeShared);
            let command = self.queue.new_command_buffer();
            let encoder = command.new_blit_command_encoder();
            encoder.copy_from_buffer(source, 0, &buffer, 0, size);
            encoder.end_encoding();
            command.commit();
            command.wait_until_completed();
            ensure!(
                command.status() == MTLCommandBufferStatus::Completed,
                "Metal linear film readback failed"
            );
            // SAFETY: GPU copy has completed; the aligned buffer remains alive.
            let values = unsafe {
                std::slice::from_raw_parts(
                    buffer.contents().cast::<[f32; 4]>(),
                    (size / 16) as usize,
                )
            };
            // Sums stay unnormalized: only the caller knows which weight applies.
            Ok(values.to_vec())
        })
    }

    /// Explicit GPU-to-CPU transfer, used only for export and image regression QA.
    pub fn export_png(&mut self, path: &Path) -> Result<()> {
        let (pixels, width, height) = self.read_rgba8()?;
        image::save_buffer_with_format(
            path,
            &pixels,
            width,
            height,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .with_context(|| format!("Could not export {}", path.display()))
    }

    pub fn read_rgba8(&mut self) -> Result<(Vec<u8>, u32, u32)> {
        objc::rc::autoreleasepool(|| {
            let film = self
                .film
                .as_ref()
                .filter(|_| self.frame.is_some())
                .context("Render an image before exporting")?;
            let stride = (film.width as usize * 4).div_ceil(256) * 256;
            let readback = self.device.new_buffer(
                (stride * film.height as usize) as u64,
                MTLResourceOptions::StorageModeShared,
            );
            let command = self.queue.new_command_buffer();
            let encoder = command.new_blit_command_encoder();
            encoder.copy_from_texture_to_buffer(
                &film.rgba,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize {
                    width: film.width as u64,
                    height: film.height as u64,
                    depth: 1,
                },
                &readback,
                0,
                stride as u64,
                (stride * film.height as usize) as u64,
                MTLBlitOption::None,
            );
            encoder.end_encoding();
            command.commit();
            command.wait_until_completed();
            ensure!(
                command.status() == MTLCommandBufferStatus::Completed,
                "Metal image readback failed"
            );
            // SAFETY: command completion makes the complete shared buffer visible
            // to the CPU; the buffer lives for the lifetime of this borrowed slice.
            let source = unsafe {
                std::slice::from_raw_parts(
                    readback.contents().cast::<u8>(),
                    stride * film.height as usize,
                )
            };
            let mut pixels = Vec::with_capacity(film.width as usize * film.height as usize * 4);
            for row in source.chunks_exact(stride) {
                pixels.extend_from_slice(&row[..film.width as usize * 4]);
            }
            Ok((pixels, film.width, film.height))
        })
    }
}

impl GpuGeometry {
    /// Reuse the world-space triangle buffer and its ordering: primitive IDs are
    /// exactly the indices used by surface_at. Camera changes never rebuild it.
    fn prepare_preview_acceleration(
        &mut self,
        device: &DeviceRef,
        queue: &CommandQueueRef,
    ) -> Result<()> {
        if self.preview_acceleration.is_some() {
            return Ok(());
        }
        self.preview_acceleration = Some(self.build_preview_acceleration(
            device,
            queue,
            0..self.counts[0],
            "Supersolid preview geometry",
        )?);
        Ok(())
    }

    fn prepare_preview_selection(
        &mut self,
        device: &DeviceRef,
        queue: &CommandQueueRef,
        selected: u32,
    ) -> Result<()> {
        if self
            .preview_selection_acceleration
            .as_ref()
            .is_some_and(|(id, _)| *id == selected)
        {
            return Ok(());
        }
        let indices = self
            .triangle_objects
            .iter()
            .enumerate()
            .filter_map(|(index, object)| (*object == selected).then_some(index as u32));
        let acceleration = self.build_preview_acceleration(
            device,
            queue,
            indices,
            "Supersolid preview selected object",
        )?;
        self.preview_selection_acceleration = Some((selected, acceleration));
        Ok(())
    }

    fn build_preview_acceleration(
        &self,
        device: &DeviceRef,
        queue: &CommandQueueRef,
        triangle_indices: impl Iterator<Item = u32>,
        label: &str,
    ) -> Result<AccelerationStructure> {
        let stride = (std::mem::size_of::<crate::bvh::Triangle>() / 16) as u32;
        let mut indices: Vec<u32> = triangle_indices
            .flat_map(|i| [i * stride, i * stride + 1, i * stride + 2])
            .collect();
        let count = indices.len() as u64 / 3;
        // A valid binding is required even when the shader skips an empty scene.
        let dummy = (count == 0).then(|| upload(device, &[[0.0f32; 4]; 3]));
        if count == 0 {
            indices.extend([0, 1, 2]);
        }
        let indices = upload(device, &indices);
        let triangles = AccelerationStructureTriangleGeometryDescriptor::descriptor();
        triangles.set_vertex_buffer(Some(dummy.as_deref().unwrap_or(&self.triangles)));
        triangles.set_vertex_stride(16);
        triangles.set_index_buffer(Some(&indices));
        triangles.set_index_type(MTLIndexType::UInt32);
        triangles.set_triangle_count(count.max(1));
        triangles.set_opaque(true);
        let descriptor = PrimitiveAccelerationStructureDescriptor::descriptor();
        descriptor.set_geometry_descriptors(Array::from_owned_slice(&[triangles.into()]));
        let sizes = device.acceleration_structure_sizes_with_descriptor(&descriptor);
        let acceleration =
            device.new_acceleration_structure_with_size(sizes.acceleration_structure_size);
        acceleration.set_label(label);
        let scratch = device.new_buffer(
            sizes.build_scratch_buffer_size.max(16),
            MTLResourceOptions::StorageModePrivate,
        );
        let command = queue.new_command_buffer();
        command.set_label("Supersolid build preview acceleration structure");
        let encoder = command.new_acceleration_structure_command_encoder();
        encoder.build_acceleration_structure(&acceleration, &descriptor, &scratch, 0);
        encoder.end_encoding();
        command.commit();
        command.wait_until_completed();
        ensure!(
            command.status() == MTLCommandBufferStatus::Completed,
            "Metal preview acceleration build failed ({:?})",
            command.status()
        );
        // Build inputs and scratch remain alive until GPU completion. The built
        // structure owns the traversal data needed by subsequent preview frames.
        Ok(acceleration)
    }
}

impl Film {
    fn new(device: &DeviceRef, width: u32, height: u32, has_guides: bool) -> Result<Self> {
        let descriptor = TextureDescriptor::new();
        descriptor.set_texture_type(MTLTextureType::D2);
        descriptor.set_pixel_format(MTLPixelFormat::RGBA8Unorm);
        descriptor.set_width(width as u64);
        descriptor.set_height(height as u64);
        descriptor.set_storage_mode(MTLStorageMode::Private);
        descriptor.set_usage(MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite);
        let rgba = device.new_texture(&descriptor);
        let accumulation = device.new_buffer(
            width as u64 * height as u64 * 16,
            MTLResourceOptions::StorageModePrivate,
        );
        let guide_size = if has_guides {
            width as u64 * height as u64 * 16
        } else {
            16
        };
        let albedo = device.new_buffer(guide_size, MTLResourceOptions::StorageModePrivate);
        let normal = device.new_buffer(guide_size, MTLResourceOptions::StorageModePrivate);
        let empty = CFDictionary::<CFString, CFType>::from_CFType_pairs(&[]);
        let attributes = CFDictionary::from_CFType_pairs(&[
            (
                CVPixelBufferKeys::PixelFormatType.into(),
                CFNumber::from(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange as i64).as_CFType(),
            ),
            (
                CVPixelBufferKeys::Width.into(),
                CFNumber::from(width as i64).as_CFType(),
            ),
            (
                CVPixelBufferKeys::Height.into(),
                CFNumber::from(height as i64).as_CFType(),
            ),
            (
                CVPixelBufferKeys::MetalCompatibility.into(),
                CFBoolean::true_value().as_CFType(),
            ),
            (
                CVPixelBufferKeys::IOSurfaceProperties.into(),
                empty.as_CFType(),
            ),
        ]);
        let pool = CVPixelBufferPool::new(None, Some(&attributes))
            .map_err(|status| anyhow!("CoreVideo surface pool creation failed: {status}"))?;
        Ok(Self {
            width,
            height,
            rgba,
            accumulation,
            albedo,
            normal,
            has_guides,
            pool,
        })
    }
}

pub(super) fn dispatch(
    encoder: &ComputeCommandEncoderRef,
    pipeline: &ComputePipelineStateRef,
    width: u32,
    height: u32,
) {
    let x = pipeline.thread_execution_width().min(16);
    let y = (pipeline.max_total_threads_per_threadgroup() / x).min(8);
    encoder.dispatch_thread_groups(
        MTLSize {
            width: (width as u64).div_ceil(x),
            height: (height as u64).div_ceil(y),
            depth: 1,
        },
        MTLSize {
            width: x,
            height: y,
            depth: 1,
        },
    );
}

fn texture_ref(texture: &CVMetalTexture) -> Result<&TextureRef> {
    // CVMetalTextureGetTexture follows the get rule. Borrow instead of taking
    // ownership via CVMetalTexture::get_texture, whose wrapper does not retain.
    let pointer = unsafe { CVMetalTextureGetTexture(texture.as_concrete_TypeRef()) };
    ensure!(
        !pointer.is_null(),
        "CoreVideo returned a null Metal texture"
    );
    Ok(unsafe { TextureRef::from_ptr(pointer) })
}

fn upload<T: Pod>(device: &DeviceRef, values: &[T]) -> Buffer {
    if values.is_empty() {
        return device.new_buffer(
            std::mem::size_of::<T>().max(16) as u64,
            MTLResourceOptions::StorageModeShared,
        );
    }
    let bytes: &[u8] = bytemuck::cast_slice(values);
    device.new_buffer_with_data(
        bytes.as_ptr().cast(),
        bytes.len() as u64,
        MTLResourceOptions::StorageModeShared,
    )
}
