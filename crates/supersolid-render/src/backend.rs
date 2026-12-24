use std::{fmt, path::Path, str::FromStr, sync::Arc};

use anyhow::{Context, Result, bail};
use supersolid_core::{Scene, ShaderLanguage};

use crate::{DenoiseInput, RenderMode, RenderSettings, Traversal};
#[cfg(not(target_family = "wasm"))]
use crate::{DenoiseQuality, Denoiser};

/// Renderer selection. `Auto` is wgpu on every platform: Metal on macOS,
/// DirectX 12 on Windows, Vulkan on Linux and WebGPU in the browser. WGSL is
/// the single renderer source that receives new features. Explicit choices
/// never fall back to a different graphics API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    #[default]
    Auto,
    Wgpu,
    /// Legacy native Metal renderer (macOS). It keeps its existing transport
    /// and Material Preview but receives no new rendering features; select it
    /// explicitly with `--renderer native-metal`.
    NativeMetal,
    Metal,
    Dx12,
    Vulkan,
    /// The browser's WebGPU implementation (wasm32 builds only).
    WebGpu,
}

impl Backend {
    /// Read the optional process-wide default without changing the environment.
    pub fn from_env() -> Result<Self> {
        match std::env::var("SUPERSOLID_RENDERER") {
            Ok(value) => value.parse().context("Invalid SUPERSOLID_RENDERER"),
            Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Err(error) => Err(error).context("Invalid SUPERSOLID_RENDERER"),
        }
    }

    pub fn shader_language(self) -> ShaderLanguage {
        if self == Self::NativeMetal {
            ShaderLanguage::Metal
        } else {
            ShaderLanguage::Wgsl
        }
    }

    /// Compile both surface entry points on the selected graphics API.
    #[cfg(not(target_family = "wasm"))]
    pub fn validate_custom_shaders(self, scene: &Scene) -> Result<()> {
        pollster::block_on(self.validate_custom_shaders_async(scene))
    }

    /// `validate_custom_shaders` for callers that cannot block.
    pub async fn validate_custom_shaders_async(self, scene: &Scene) -> Result<()> {
        scene.validate()?;
        crate::material::validate_language(scene, self.shader_language())?;
        #[cfg(target_os = "macos")]
        if self.shader_language() == ShaderLanguage::Metal {
            return crate::native::validate_custom_shaders(scene);
        }
        let renderer = Renderer::with_backend_async(self).await?;
        match &renderer.implementation {
            Implementation::Portable(renderer) => renderer.validate_custom_shaders(scene),
            #[cfg(target_os = "macos")]
            Implementation::Native(_) => unreachable!(),
        }
    }

    fn platform_wgpu() -> Result<Self> {
        if cfg!(target_family = "wasm") {
            Ok(Self::WebGpu)
        } else if cfg!(target_os = "macos") {
            Ok(Self::Metal)
        } else if cfg!(target_os = "windows") {
            Ok(Self::Dx12)
        } else if cfg!(target_os = "linux") {
            Ok(Self::Vulkan)
        } else {
            bail!("Supersolid supports macOS, Windows, Linux and WebGPU browsers")
        }
    }

    /// The wgpu instance backends for an explicit wgpu selection, or an error
    /// when this platform cannot provide that API.
    fn wgpu_backends(self) -> Result<wgpu::Backends> {
        Ok(match self {
            Self::Metal if cfg!(target_os = "macos") => wgpu::Backends::METAL,
            Self::Dx12 if cfg!(target_os = "windows") => wgpu::Backends::DX12,
            Self::Vulkan if cfg!(any(target_os = "linux", target_os = "windows")) => {
                wgpu::Backends::VULKAN
            }
            Self::WebGpu if cfg!(target_family = "wasm") => wgpu::Backends::BROWSER_WEBGPU,
            _ => bail!(
                "Renderer {self} is unavailable on {}",
                if cfg!(target_family = "wasm") {
                    "the web"
                } else {
                    std::env::consts::OS
                }
            ),
        })
    }
}

impl FromStr for Backend {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "wgpu" => Ok(Self::Wgpu),
            "native-metal" => Ok(Self::NativeMetal),
            "metal" => Ok(Self::Metal),
            "dx12" | "directx12" | "d3d12" => Ok(Self::Dx12),
            "vulkan" => Ok(Self::Vulkan),
            "webgpu" => Ok(Self::WebGpu),
            _ => bail!(
                "Unknown renderer {value:?}; choose auto, wgpu, native-metal, metal, dx12, vulkan, or webgpu"
            ),
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::Wgpu => "wgpu",
            Self::NativeMetal => "native-metal",
            Self::Metal => "metal",
            Self::Dx12 => "dx12",
            Self::Vulkan => "vulkan",
            Self::WebGpu => "webgpu",
        })
    }
}

#[derive(Clone)]
enum FrameStorage {
    #[cfg(target_os = "macos")]
    Native(crate::native::Frame),
    Rgba(crate::portable::Frame),
}

/// A completed immutable frame that can be retained across worker handoff,
/// resize, subsequent renders, and renderer destruction.
#[derive(Clone)]
pub struct Frame {
    storage: FrameStorage,
    pub samples: u32,
    pub elapsed_ms: f64,
    /// GPU time of the frame's sample passes, where the adapter supports
    /// timestamp queries (wgpu only).
    pub gpu_ms: Option<f64>,
    pub shader_error: Option<String>,
    pub denoised: bool,
    pub denoise_device: Option<String>,
    /// Adaptive sampling found the film's noise below
    /// `PathTracingSettings::noise_threshold`: more samples are not needed.
    pub converged: bool,
    /// The renderer's last picture again: nothing it shows had changed since.
    pub reused: bool,
}

impl Frame {
    /// A finished frame of pixels that no renderer holds: `width` by `height`,
    /// laid out as [`Frame::rgba`] returns them.
    pub fn from_rgba(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        samples: u32,
        elapsed_ms: f64,
    ) -> Self {
        Self {
            storage: FrameStorage::Rgba(crate::portable::Frame {
                width,
                height,
                rgba: rgba.into(),
                texture: None,
                #[cfg(target_os = "macos")]
                surface: None,
                samples,
                elapsed_ms,
                gpu_ms: None,
                gpu_denoised: false,
                denoise_ms: None,
                shader_error: None,
                reused: false,
            }),
            samples,
            elapsed_ms,
            gpu_ms: None,
            shader_error: None,
            denoised: false,
            denoise_device: None,
            converged: false,
            reused: false,
        }
    }

    pub(crate) fn from_denoised(
        input: &DenoiseInput,
        rgba: Vec<u8>,
        device: String,
        elapsed_ms: f64,
    ) -> Self {
        Self {
            shader_error: input.shader_error.clone(),
            denoised: true,
            denoise_device: Some(device),
            ..Self::from_rgba(input.width, input.height, rgba, input.samples, elapsed_ms)
        }
    }

    /// The fast viewport denoiser (`RenderSettings::gpu_denoise`) filtered
    /// this frame's display.
    pub fn gpu_denoised(&self) -> bool {
        match &self.storage {
            FrameStorage::Rgba(frame) => frame.gpu_denoised,
            #[cfg(target_os = "macos")]
            FrameStorage::Native(_) => false,
        }
    }

    /// GPU time of the fast viewport denoiser on this frame, when
    /// `RenderSettings::gpu_denoise` ran it and the adapter has timestamps.
    pub fn gpu_denoise_ms(&self) -> Option<f64> {
        match &self.storage {
            FrameStorage::Rgba(frame) => frame.denoise_ms,
            #[cfg(target_os = "macos")]
            FrameStorage::Native(_) => None,
        }
    }

    pub fn width(&self) -> u32 {
        match &self.storage {
            #[cfg(target_os = "macos")]
            FrameStorage::Native(frame) => frame.surface.get_width() as u32,
            FrameStorage::Rgba(frame) => frame.width,
        }
    }

    pub fn height(&self) -> u32 {
        match &self.storage {
            #[cfg(target_os = "macos")]
            FrameStorage::Native(frame) => frame.surface.get_height() as u32,
            FrameStorage::Rgba(frame) => frame.height,
        }
    }

    /// Tightly packed, top-to-bottom, sRGB-encoded RGBA8 pixels for portable
    /// presentation. Native Metal frames instead expose `native_surface`, and
    /// frames presented in place `texture`.
    pub fn rgba(&self) -> Option<&Arc<[u8]>> {
        match &self.storage {
            #[cfg(target_os = "macos")]
            FrameStorage::Native(_) => None,
            FrameStorage::Rgba(frame) if frame.texture.is_some() => None,
            FrameStorage::Rgba(frame) => Some(&frame.rgba),
        }
    }

    /// The film texture of a frame presented in place (see
    /// [`Renderer::with_device`]): RGBA8 holding sRGB-encoded values,
    /// with `TEXTURE_BINDING` usage. The renderer draws its later frames into
    /// the same texture.
    pub fn texture(&self) -> Option<&wgpu::Texture> {
        match &self.storage {
            #[cfg(target_os = "macos")]
            FrameStorage::Native(_) => None,
            FrameStorage::Rgba(frame) => frame.texture.as_ref().map(|texture| &texture.texture),
        }
    }

    /// The frame's pixels as `rgba` lays them out, read back from the GPU
    /// for a frame presented in place. Such a frame's texture holds the
    /// renderer's newest frame, which may be later than this one.
    pub async fn read_rgba_async(&self) -> Result<Vec<u8>> {
        match &self.storage {
            #[cfg(target_os = "macos")]
            FrameStorage::Native(_) => bail!("Native Metal frames are read through their surface"),
            FrameStorage::Rgba(frame) => match &frame.texture {
                Some(texture) => texture.read_rgba().await,
                None => Ok(frame.rgba.to_vec()),
            },
        }
    }

    /// The frame as a pixel buffer GPUI can composite without a copy: always
    /// from native Metal, from wgpu after [`Renderer::present_to_surfaces`].
    #[cfg(target_os = "macos")]
    pub fn native_surface(&self) -> Option<&core_video::pixel_buffer::CVPixelBuffer> {
        match &self.storage {
            FrameStorage::Native(frame) => Some(&frame.surface),
            FrameStorage::Rgba(frame) => frame.surface.as_ref().map(|surface| &surface.0),
        }
    }

    /// Identity of the completed display allocation, without comparing pixels.
    pub fn same_surface(&self, other: &Self) -> bool {
        match (&self.storage, &other.storage) {
            #[cfg(target_os = "macos")]
            (FrameStorage::Native(a), FrameStorage::Native(b)) => a.surface == b.surface,
            #[cfg(target_os = "macos")]
            (FrameStorage::Rgba(a), FrameStorage::Rgba(b))
                if a.surface.is_some() || b.surface.is_some() =>
            {
                matches!((&a.surface, &b.surface), (Some(a), Some(b)) if a.0 == b.0)
            }
            (FrameStorage::Rgba(a), FrameStorage::Rgba(b)) => match (&a.texture, &b.texture) {
                (Some(a), Some(b)) => a.texture == b.texture,
                (None, None) => Arc::ptr_eq(&a.rgba, &b.rgba),
                _ => false,
            },
            #[cfg(target_os = "macos")]
            _ => false,
        }
    }
}

enum Implementation {
    #[cfg(target_os = "macos")]
    Native(Box<crate::native::Renderer>),
    Portable(Box<crate::portable::Renderer>),
}

/// Synchronous GPU work belongs on a render worker, never the UI event loop.
/// Scene revisions, film reset/resume, modes, and exports have the same contract
/// for every backend.
pub struct Renderer {
    implementation: Implementation,
    last_frame: Option<Frame>,
    last_mode: RenderMode,
    exposure: f32,
    selection_rgb: u32,
    view_transform: crate::ViewTransform,
    adaptive: Option<Checkpoint>,
}

/// Adaptive sampling's last look at the film: its linear pixels at a
/// power-of-two sample count, and whether the noise had converged there.
struct Checkpoint {
    samples: u32,
    film: Vec<[f32; 4]>,
    converged: bool,
}

/// Films are compared from this sample count on, against the film at half it.
const ADAPTIVE_MIN_SAMPLES: u32 = 16;

/// Cycles' per-pixel error estimate (Dammertz et al.): the difference between
/// the film and the film at half the samples, relative to the square root of
/// its brightness. Returns the 99th percentile, so rare fireflies do not keep
/// an otherwise converged image sampling.
fn film_noise(film: &[[f32; 4]], half: &[[f32; 4]]) -> f32 {
    let mut errors: Vec<f32> = film
        .iter()
        .zip(half)
        .map(|(i, a)| {
            let difference = (i[0] - a[0]).abs() + (i[1] - a[1]).abs() + (i[2] - a[2]).abs();
            difference / (1e-4 + (i[0] + i[1] + i[2]).max(0.0).sqrt())
        })
        .collect();
    if errors.is_empty() {
        return 0.0;
    }
    let index = (errors.len() - 1) * 99 / 100;
    *errors.select_nth_unstable_by(index, f32::total_cmp).1
}

impl Renderer {
    #[cfg(not(target_family = "wasm"))]
    pub fn new() -> Result<Self> {
        Self::with_backend(Backend::from_env()?)
    }

    /// `new` for callers that cannot block, including the browser.
    pub async fn new_async() -> Result<Self> {
        Self::with_backend_async(Backend::from_env()?).await
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn with_backend(backend: Backend) -> Result<Self> {
        pollster::block_on(Self::with_backend_async(backend))
    }

    /// Render on a device the caller already has, as the browser build
    /// renders on GPUI's own WebGPU device. With `present_in_place`, frames
    /// stay in the renderer's film texture ([`Frame::texture`]) for a
    /// compositor on the same device to sample, nothing is read back and a
    /// frame is done when the GPU is. The device needs WebGPU's default
    /// binding limits and the adapter's storage buffer sizes.
    pub fn with_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_info: wgpu::AdapterInfo,
        present_in_place: bool,
    ) -> Result<Self> {
        Ok(Self::from_implementation(Implementation::Portable(
            Box::new(crate::portable::Renderer::with_device(
                device,
                queue,
                adapter_info,
                present_in_place,
            )?),
        )))
    }

    fn from_implementation(implementation: Implementation) -> Self {
        Self {
            implementation,
            last_frame: None,
            last_mode: RenderMode::Solid,
            exposure: 0.0,
            selection_rgb: 0,
            view_transform: crate::ViewTransform::Aces,
            adaptive: None,
        }
    }

    /// Device creation is asynchronous in WebGPU. Natively the future
    /// completes without waiting on anything but the driver.
    pub async fn with_backend_async(backend: Backend) -> Result<Self> {
        Self::with_traversal_async(backend, Traversal::from_env()?).await
    }

    /// A renderer with an explicit ray traversal (wgpu backends; native
    /// Metal keeps its own).
    #[cfg(not(target_family = "wasm"))]
    pub fn with_traversal(backend: Backend, traversal: Traversal) -> Result<Self> {
        pollster::block_on(Self::with_traversal_async(backend, traversal))
    }

    /// `with_traversal` for callers that cannot block.
    pub async fn with_traversal_async(backend: Backend, traversal: Traversal) -> Result<Self> {
        let selected = match backend {
            Backend::Auto | Backend::Wgpu => Backend::platform_wgpu()?,
            explicit => explicit,
        };
        let implementation = match selected {
            #[cfg(target_os = "macos")]
            Backend::NativeMetal => {
                Implementation::Native(Box::new(crate::native::Renderer::new()?))
            }
            _ => Implementation::Portable(Box::new(
                crate::portable::Renderer::new_async(selected.wgpu_backends()?, traversal).await?,
            )),
        };
        Ok(Self::from_implementation(implementation))
    }

    pub fn backend(&self) -> Backend {
        match &self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(_) => Backend::NativeMetal,
            Implementation::Portable(renderer) => renderer.backend(),
        }
    }

    /// Draw `live`'s vertices for its object instead of the scene's (see
    /// [`crate::LiveMesh`]). The legacy native Metal renderer ignores it;
    /// check [`Renderer::supports_live_mesh`].
    pub fn set_live_mesh(&mut self, live: Option<Arc<crate::LiveMesh>>) {
        match &mut self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(_) => {}
            Implementation::Portable(renderer) => renderer.set_live_mesh(live),
        }
    }

    /// Hand frames to the macOS compositor as pixel buffers
    /// ([`Frame::native_surface`]) instead of reading them back. Frames then
    /// have no [`Frame::rgba`], and `export_image` cannot save them: exports
    /// use a renderer of their own.
    #[cfg(target_os = "macos")]
    pub fn present_to_surfaces(&mut self) -> Result<()> {
        match &mut self.implementation {
            Implementation::Native(_) => Ok(()),
            Implementation::Portable(renderer) => renderer.present_to_surfaces(),
        }
    }

    pub fn supports_live_mesh(&self) -> bool {
        match &self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(_) => false,
            Implementation::Portable(_) => true,
        }
    }

    pub fn device_name(&self) -> String {
        match &self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(renderer) => renderer.device_name(),
            Implementation::Portable(renderer) => renderer.device_name(),
        }
    }

    /// The ray traversal in use; `None` for native Metal's own.
    pub fn traversal(&self) -> Option<Traversal> {
        match &self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(_) => None,
            Implementation::Portable(renderer) => Some(renderer.traversal()),
        }
    }

    /// Render one sample (Rendered) or one complete frame (other modes),
    /// blocking until the GPU finishes. Call from a render worker.
    #[cfg(not(target_family = "wasm"))]
    pub fn render(
        &mut self,
        scene: &Scene,
        settings: &RenderSettings,
        revision: u64,
    ) -> Result<Frame> {
        pollster::block_on(self.render_async(scene, settings, revision))
    }

    /// `render` without blocking: the browser resolves the readback from its
    /// event loop. Native Metal completes synchronously inside the future.
    pub async fn render_async(
        &mut self,
        scene: &Scene,
        settings: &RenderSettings,
        revision: u64,
    ) -> Result<Frame> {
        self.render_samples_async(scene, settings, revision, 1)
            .await
    }

    /// Up to `batch` Rendered samples submitted together and read back once,
    /// for offline rendering: the GPU never idles on a per-sample readback.
    /// The batch ends early at the sample target and at adaptive sampling's
    /// checkpoints, so `Frame::converged` behaves as with single samples.
    /// Native Metal and the other modes take one sample or frame per call.
    #[cfg(not(target_family = "wasm"))]
    pub fn render_samples(
        &mut self,
        scene: &Scene,
        settings: &RenderSettings,
        revision: u64,
        batch: u32,
    ) -> Result<Frame> {
        pollster::block_on(self.render_samples_async(scene, settings, revision, batch))
    }

    /// `render_samples` without blocking.
    pub async fn render_samples_async(
        &mut self,
        scene: &Scene,
        settings: &RenderSettings,
        revision: u64,
        batch: u32,
    ) -> Result<Frame> {
        let storage = match &mut self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(renderer) => {
                FrameStorage::Native(renderer.render(scene, settings, revision)?)
            }
            Implementation::Portable(renderer) => FrameStorage::Rgba(
                renderer
                    .render_batch_async(scene, settings, revision, batch)
                    .await?,
            ),
        };
        let (samples, elapsed_ms, gpu_ms, shader_error, reused) = match &storage {
            #[cfg(target_os = "macos")]
            FrameStorage::Native(frame) => (
                frame.samples,
                frame.elapsed_ms,
                None,
                frame.shader_error.clone(),
                frame.reused,
            ),
            FrameStorage::Rgba(frame) => (
                frame.samples,
                frame.elapsed_ms,
                frame.gpu_ms,
                frame.shader_error.clone(),
                frame.reused,
            ),
        };
        let mut frame = Frame {
            storage,
            samples,
            elapsed_ms,
            gpu_ms,
            shader_error,
            denoised: false,
            denoise_device: None,
            converged: false,
            reused,
        };
        frame.converged = self.adaptive_sampling(settings, samples).await?;
        self.last_frame = Some(frame.clone());
        self.last_mode = settings.mode;
        self.exposure = settings.exposure;
        self.selection_rgb = settings.selection_rgb;
        self.view_transform = settings.view_transform;
        Ok(frame)
    }

    /// Adaptive sampling: at each power-of-two sample count the film is read
    /// back and compared with the film at half the count. Once the noise
    /// estimate is under the threshold the film stays converged until its
    /// accumulation restarts. The caller stops requesting samples.
    async fn adaptive_sampling(&mut self, settings: &RenderSettings, samples: u32) -> Result<bool> {
        let threshold = settings.path_tracing.noise_threshold;
        if settings.mode != RenderMode::Rendered || threshold.is_nan() || threshold <= 0.0 {
            self.adaptive = None;
            return Ok(false);
        }
        // A restarted film has fewer samples than the last checkpoint.
        if self.adaptive.as_ref().is_some_and(|c| samples < c.samples) {
            self.adaptive = None;
        }
        if let Some(checkpoint) = &self.adaptive
            && (checkpoint.converged || samples == checkpoint.samples)
        {
            return Ok(checkpoint.converged);
        }
        if !samples.is_power_of_two() || samples < ADAPTIVE_MIN_SAMPLES / 2 {
            return Ok(false);
        }
        let film = self.read_linear_pixels_async().await?;
        let converged = match &self.adaptive {
            Some(half) if half.samples * 2 == samples && half.film.len() == film.len() => {
                film_noise(&film, &half.film) <= threshold
            }
            _ => false,
        };
        self.adaptive = Some(Checkpoint {
            samples,
            film,
            converged,
        });
        Ok(converged)
    }

    pub fn export_png(&mut self, path: &Path) -> Result<()> {
        match &mut self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(renderer) => renderer.export_png(path),
            Implementation::Portable(renderer) => renderer.export_png(path),
        }
    }

    /// The last frame's display pixels as 8-bit RGBA, with its size.
    pub fn read_rgba8(&mut self) -> Result<(Vec<u8>, u32, u32)> {
        match &mut self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(renderer) => renderer.read_rgba8(),
            Implementation::Portable(renderer) => renderer.read_rgba8(),
        }
    }

    /// The view transform the last frame was displayed with. Native Metal's
    /// frozen shaders always display the ACES fit.
    fn display_transform(&self) -> crate::ViewTransform {
        match &self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(_) => crate::ViewTransform::Aces,
            Implementation::Portable(_) => self.view_transform,
        }
    }

    /// Save the last frame as `format`: 8-bit PNG as displayed, 16-bit PNG
    /// through the view transform from the linear film (Rendered; the
    /// modelling modes have no linear film and widen their 8-bit image), or
    /// JPEG at `jpeg_quality` (1 to 100). With a denoiser the film is
    /// denoised at final quality first; a failure is reported, never saved
    /// as the raw film.
    #[cfg(not(target_family = "wasm"))]
    pub fn export_image(
        &mut self,
        path: &Path,
        format: supersolid_core::ImageFormat,
        jpeg_quality: u8,
        denoiser: Option<&mut Denoiser>,
    ) -> Result<()> {
        use supersolid_core::ImageFormat;
        let saved = match (format, denoiser) {
            (ImageFormat::Png8, None) => return self.export_png(path),
            (ImageFormat::Png8, Some(denoiser)) => return self.export_denoised_png(path, denoiser),
            (ImageFormat::Png16, denoiser) => {
                let (pixels, width, height) = if self.last_mode == RenderMode::Rendered {
                    let linear = match denoiser {
                        Some(denoiser) => {
                            let input = self.read_denoise_input()?;
                            denoiser.denoise(&input, DenoiseQuality::High, true)?
                        }
                        None => self.read_linear_pixels()?,
                    };
                    let frame = self
                        .last_frame
                        .as_ref()
                        .context("Render before exporting")?;
                    let pixels = crate::denoise::display_pixels16(
                        &linear,
                        self.exposure,
                        self.display_transform(),
                    );
                    (pixels, frame.width(), frame.height())
                } else {
                    let (rgba, width, height) = self.read_rgba8()?;
                    (
                        rgba.iter().map(|&v| u16::from(v) * 257).collect(),
                        width,
                        height,
                    )
                };
                let bytes: Vec<u8> = pixels.iter().flat_map(|v| v.to_ne_bytes()).collect();
                image::save_buffer_with_format(
                    path,
                    &bytes,
                    width,
                    height,
                    image::ColorType::Rgba16,
                    image::ImageFormat::Png,
                )
            }
            (ImageFormat::Jpeg, denoiser) => {
                let (rgba, width, height) = match denoiser {
                    Some(denoiser) => {
                        let input = self.read_denoise_input()?;
                        let frame = denoiser.denoise_frame(
                            &input,
                            DenoiseQuality::High,
                            true,
                            self.exposure,
                        )?;
                        let rgba = frame.rgba().context("Denoiser returned no pixels")?;
                        (rgba.to_vec(), frame.width(), frame.height())
                    }
                    None => self.read_rgba8()?,
                };
                let rgb: Vec<u8> = rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                    .collect();
                let file = std::fs::File::create(path)
                    .with_context(|| format!("Could not create {}", path.display()))?;
                let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                    std::io::BufWriter::new(file),
                    jpeg_quality.clamp(1, 100),
                );
                encoder.encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
            }
        };
        saved.with_context(|| format!("Could not export {}", path.display()))
    }

    /// Snapshot all three linear passes without changing accumulation or display.
    #[cfg(not(target_family = "wasm"))]
    pub fn read_denoise_input(&self) -> Result<DenoiseInput> {
        anyhow::ensure!(
            self.last_mode == RenderMode::Rendered,
            "Denoising requires a path-traced image"
        );
        let frame = self
            .last_frame
            .as_ref()
            .context("Render before denoising")?;
        let color = self.read_linear_pixels()?;
        let (mut albedo, mut normal) = match &self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(renderer) => renderer.read_denoise_guides()?,
            Implementation::Portable(renderer) => renderer.read_denoise_guides()?,
        };
        // Floating-point sums can drift a few ulps beyond the guide ranges.
        for pixel in &mut albedo {
            for value in &mut pixel[..3] {
                *value = value.clamp(0.0, 1.0);
            }
        }
        // The normal guide's alpha carries the selection outline coverage of its
        // pixel: the guides themselves are normalized by the weight they share.
        let mut selection = Vec::with_capacity(normal.len());
        for pixel in &mut normal {
            for value in &mut pixel[..3] {
                *value = value.clamp(-1.0, 1.0);
            }
            selection.push(pixel[3].clamp(0.0, 1.0));
            pixel[3] = 1.0;
        }
        if selection.iter().all(|coverage| *coverage == 0.0) {
            selection.clear();
        }
        Ok(DenoiseInput {
            width: frame.width(),
            height: frame.height(),
            samples: frame.samples,
            shader_error: frame.shader_error.clone(),
            color,
            albedo,
            normal,
            selection,
            outline_rgb: self.selection_rgb,
            // Native Metal's frozen shaders always display the ACES fit.
            view_transform: match &self.implementation {
                #[cfg(target_os = "macos")]
                Implementation::Native(_) => crate::ViewTransform::Aces,
                Implementation::Portable(_) => self.view_transform,
            },
        })
    }

    /// Final-quality HDR denoising with accurate guide prefiltering. Failure is
    /// explicit: a requested denoised export is never silently saved as raw.
    #[cfg(not(target_family = "wasm"))]
    pub fn export_denoised_png(&self, path: &Path, denoiser: &mut Denoiser) -> Result<()> {
        let input = self.read_denoise_input()?;
        let frame = denoiser.denoise_frame(&input, DenoiseQuality::High, true, self.exposure)?;
        image::save_buffer_with_format(
            path,
            frame.rgba().unwrap(),
            frame.width(),
            frame.height(),
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )
        .with_context(|| format!("Could not export {}", path.display()))
    }

    /// Explicit numerical readback of the untonemapped, normalized linear film.
    #[cfg(not(target_family = "wasm"))]
    pub fn read_linear_pixels(&self) -> Result<Vec<[f32; 4]>> {
        pollster::block_on(self.read_linear_pixels_async())
    }

    /// `read_linear_pixels` without blocking, for the browser.
    pub async fn read_linear_pixels_async(&self) -> Result<Vec<[f32; 4]>> {
        match &self.implementation {
            #[cfg(target_os = "macos")]
            Implementation::Native(renderer) => renderer.read_linear_pixels(),
            Implementation::Portable(renderer) => renderer.read_linear_pixels_async().await,
        }
    }
}

/// Validate using the same default backend as `Renderer::new`.
#[cfg(not(target_family = "wasm"))]
pub fn validate_custom_shaders(scene: &Scene) -> Result<()> {
    Backend::from_env()?.validate_custom_shaders(scene)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn film_noise_is_relative_and_ignores_rare_fireflies() {
        let film = vec![[1.0, 1.0, 1.0, 1.0]; 1000];
        assert_eq!(film_noise(&film, &film), 0.0);
        // 3 percent off in every channel of a white film reads 0.052.
        let half = vec![[0.97, 0.97, 0.97, 1.0]; 1000];
        let noise = film_noise(&film, &half);
        assert!((noise - 0.09 / 3f32.sqrt()).abs() < 1e-3, "{noise}");
        // Five fireflies in a thousand pixels do not hold the film back.
        let mut sparks = film.clone();
        for pixel in sparks.iter_mut().take(5) {
            *pixel = [50.0, 50.0, 50.0, 1.0];
        }
        assert_eq!(film_noise(&sparks, &film), 0.0);
    }

    #[test]
    fn backend_names_round_trip_and_reject_typos() {
        for backend in [
            Backend::Auto,
            Backend::Wgpu,
            Backend::NativeMetal,
            Backend::Metal,
            Backend::Dx12,
            Backend::Vulkan,
            Backend::WebGpu,
        ] {
            assert_eq!(backend.to_string().parse::<Backend>().unwrap(), backend);
        }
        assert_eq!("DirectX12".parse::<Backend>().unwrap(), Backend::Dx12);
        assert!("metla".parse::<Backend>().is_err());
        assert!("".parse::<Backend>().is_err());
    }

    #[test]
    fn unsupported_api_fails_without_silent_fallback() {
        let backend = if cfg!(target_os = "macos") {
            Backend::Dx12
        } else {
            Backend::Metal
        };
        assert!(
            Renderer::with_backend(backend)
                .err()
                .unwrap()
                .to_string()
                .contains("unavailable")
        );
    }
}
