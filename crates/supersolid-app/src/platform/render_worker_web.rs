//! The browser's render worker: `crate::render_worker` on wasm, with the same
//! API as the native threaded worker in `src/render_worker.rs`.
//!
//! A page cannot block and the single-threaded build has no worker threads,
//! so the viewport renderer is an async task on the page's event loop
//! (`spawn_local`). It keeps the native design: one pending request slot,
//! a latest-frame output mailbox and a bounded wakeup for GPUI.
//!
//! The renderer runs on GPUI's own WebGPU device
//! (`gpui_renderer_wgpu::shared_device`, a Supersolid patch) and presents in
//! place: each frame stays in the renderer's film texture, which is
//! registered as the texture of a 1 x 1 stand-in `RenderImage`
//! (`register_external_image`). GPUI draws that image by sampling the film,
//! so no frame is read back, converted or uploaded again; a frame is done
//! when the GPU says so. Without the shared device (GPUI on WebGL2) the
//! renderer makes its own WebGPU device and frames are read back as before.
//!
//! Open Image Denoise does not exist in the browser; the raw path-traced
//! film is shown. [`denoise`] is where a WebGPU denoiser plugs in.
use crate::part_preview::Snapshot;
use gpui::RenderImage;
use gpui_renderer_wgpu::wgpu;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};
use supersolid_core::{Camera, Scene, World};
use supersolid_render::{Backend, Frame, RenderSettings, Renderer};

/// The renderer for a page: on GPUI's WebGPU device when there is one, so
/// frames can be presented in place, otherwise on a device of its own.
pub(crate) async fn page_renderer(
    backend: Backend,
    present_in_place: bool,
) -> anyhow::Result<Renderer> {
    match gpui_renderer_wgpu::shared_device() {
        Some(shared) if matches!(backend, Backend::Auto | Backend::Wgpu | Backend::WebGpu) => {
            Renderer::with_device(
                shared.device,
                shared.queue,
                shared.adapter_info,
                present_in_place,
            )
        }
        _ => Renderer::with_backend_async(backend).await,
    }
}

/// The stand-in image GPUI paints for frames presented in place, and the
/// film texture registered for it. A new film (after a resize) gets a new
/// image; the Studio drops the old one from GPUI's atlas when it replaces
/// its frame image.
#[derive(Default)]
struct Presentation {
    current: Option<(wgpu::Texture, Arc<RenderImage>)>,
}

impl Presentation {
    fn image(&mut self, texture: &wgpu::Texture) -> anyhow::Result<Arc<RenderImage>> {
        if let Some((current, image)) = &self.current
            && current == texture
        {
            return Ok(image.clone());
        }
        if let Some((_, old)) = self.current.take() {
            gpui_renderer_wgpu::unregister_external_image(old.id);
        }
        let pixel = image::RgbaImage::new(1, 1);
        let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
            pixel
        )]));
        gpui_renderer_wgpu::register_external_image(image.id, texture);
        self.current = Some((texture.clone(), image.clone()));
        Ok(image)
    }
}

#[derive(Clone)]
pub struct Request {
    pub scene: Arc<Snapshot>,
    pub camera: Camera,
    pub world: World,
    pub settings: RenderSettings,
    pub generation: u64,
    /// The mesh being sculpted, drawn in place of the scene's copy.
    pub live: Option<Arc<supersolid_render::LiveMesh>>,
}

/// A finished frame: the generation it shows, and its image.
pub type PresentedFrame = (u64, Frame, Option<Arc<RenderImage>>);

#[derive(Default)]
pub struct Output {
    pub frame: Option<PresentedFrame>,
    pub device: Option<String>,
    pub denoised: Option<(u64, Frame, Arc<RenderImage>)>,
    pub denoise_error: Option<(u64, String)>,
    pub messages: VecDeque<Result<String, String>>,
    pub render_error: Option<(u64, String)>,
    pub export_finished: bool,
}

#[derive(Clone)]
struct OutputMailbox {
    value: Rc<RefCell<Output>>,
    wake: async_channel::Sender<()>,
}

impl OutputMailbox {
    fn publish(&self, update: impl FnOnce(&mut Output)) {
        update(&mut self.value.borrow_mut());
        let _ = self.wake.try_send(());
    }
}

#[derive(Default)]
struct Inbox {
    request: Option<Request>,
    stop: bool,
}

pub struct RenderWorker {
    inbox: Rc<RefCell<Inbox>>,
    /// Wakes the render task when a request arrives while it is idle.
    wake: async_channel::Sender<()>,
    output: OutputMailbox,
    backend: Backend,
    exports: Rc<Cell<u32>>,
}

impl RenderWorker {
    pub fn new(backend: Backend) -> (Self, async_channel::Receiver<()>) {
        let (notify, notifications) = async_channel::bounded(1);
        let output = OutputMailbox {
            value: Rc::new(RefCell::new(Output::default())),
            wake: notify,
        };
        let inbox = Rc::new(RefCell::new(Inbox::default()));
        let (wake, woken) = async_channel::bounded::<()>(1);
        wasm_bindgen_futures::spawn_local(run(backend, inbox.clone(), woken, output.clone()));
        (
            Self {
                inbox,
                wake,
                output,
                backend,
                exports: Rc::new(Cell::new(0)),
            },
            notifications,
        )
    }

    pub fn take_output(&self) -> Output {
        std::mem::take(&mut *self.output.value.borrow_mut())
    }

    /// A page cannot block: only a frame that has already finished.
    pub fn wait_frame(
        &self,
        shown: u64,
        _deadline: crate::platform::Instant,
    ) -> Option<PresentedFrame> {
        let mut output = self.output.value.borrow_mut();
        output.frame.take_if(|(done, ..)| *done > shown)
    }

    pub fn request(&self, request: Request) {
        self.inbox.borrow_mut().request = Some(request);
        let _ = self.wake.try_send(());
    }

    /// Render an image with a separate renderer and save it as a PNG, through
    /// the browser's save picker or a download. The browser build writes
    /// 8-bit PNG whatever the scene's output format says.
    pub fn export(
        &self,
        mut request: Request,
        path: PathBuf,
        _format: supersolid_core::ImageFormat,
        _jpeg_quality: u8,
    ) {
        request.settings.selected = None;
        request.settings.edit_wireframe = false;
        request.settings.edit_vertices = false;
        request.settings.show_grid = false;
        let output = self.output.clone();
        let backend = self.backend;
        let exports = self.exports.clone();
        exports.set(exports.get() + 1);
        wasm_bindgen_futures::spawn_local(async move {
            let result = async {
                let mut scene = request.scene.drawn();
                scene.camera = request.camera;
                scene.world = request.world.clone();
                let mut renderer = Renderer::with_backend_async(backend).await?;
                let frame = loop {
                    let frame = renderer
                        .render_async(&scene, &request.settings, request.scene.revision)
                        .await?;
                    if !request.settings.mode.progressive()
                        || frame.samples >= request.settings.max_samples
                    {
                        break frame;
                    }
                };
                let png = encode_png(&frame)?;
                crate::platform::write_file(&path, &png)?;
                anyhow::Ok(())
            }
            .await;
            exports.set(exports.get().saturating_sub(1));
            output.publish(|output| {
                output.messages.push_back(Ok(match result {
                    Ok(()) => {
                        format!("Image saved · {}", crate::platform::shown_path(&path))
                    }
                    Err(error) => format!("Image export failed: {error:#}"),
                }));
                output.export_finished = true;
            });
        });
    }

    /// Stop the render task. The browser tears down the GPU device with the
    /// page, so there is nothing to wait for.
    pub fn shutdown(&self) {
        let mut inbox = self.inbox.borrow_mut();
        inbox.stop = true;
        inbox.request = None;
        drop(inbox);
        let _ = self.wake.try_send(());
    }
}

impl Drop for RenderWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn run(
    backend: Backend,
    inbox: Rc<RefCell<Inbox>>,
    woken: async_channel::Receiver<()>,
    output: OutputMailbox,
) {
    let mut renderer = match page_renderer(backend, true).await {
        Ok(renderer) => renderer,
        Err(error) => {
            output.publish(|output| {
                output.render_error = Some((0, format!("GPU renderer: {error:#}")));
            });
            return;
        }
    };
    output.publish(|output| {
        output.device = Some(format!(
            "{} · {}",
            renderer.backend(),
            renderer.device_name()
        ));
    });
    let mut active: Option<Request> = None;
    let mut active_snapshot: Option<Arc<Snapshot>> = None;
    let mut scene: Option<Scene> = None;
    let mut complete = true;
    let mut denoise_reported = None;
    let mut presentation = Presentation::default();
    loop {
        // Sleep until a request arrives, unless a progressive film still
        // needs samples.
        while complete && inbox.borrow().request.is_none() && !inbox.borrow().stop {
            if woken.recv().await.is_err() {
                return;
            }
        }
        let request = {
            let mut inbox = inbox.borrow_mut();
            if inbox.stop {
                return;
            }
            inbox.request.take()
        };
        if let Some(request) = request {
            if active_snapshot
                .as_ref()
                .is_none_or(|old| !Arc::ptr_eq(old, &request.scene))
            {
                scene = Some(request.scene.drawn());
                active_snapshot = Some(request.scene.clone());
            }
            if let Some(scene) = &mut scene {
                scene.camera = request.camera;
                scene.world = request.world.clone();
            }
            active = Some(request);
        }
        let Some(request) = &active else {
            continue;
        };
        renderer.set_live_mesh(request.live.clone());
        let started = web_time::Instant::now();
        // Without Open Image Denoise, the fast GPU denoiser is the browser's
        // viewport denoising.
        let mut settings = request.settings.clone();
        settings.gpu_denoise = settings.denoise.viewport && settings.denoise.fast_preview;
        let rendered = renderer
            .render_async(scene.as_ref().unwrap(), &settings, request.scene.revision)
            .await;
        let gpu_ms = started.elapsed().as_secs_f64() * 1000.;
        let rendered = rendered.and_then(|frame| {
            let image = match frame.texture() {
                Some(texture) => Some(presentation.image(texture)?),
                None => frame
                    .rgba()
                    .map(|rgba| presentation_image(frame.width(), frame.height(), rgba))
                    .transpose()?,
            };
            Ok((frame, image))
        });
        match rendered {
            Ok((frame, image)) => {
                record_frame(
                    started.elapsed().as_secs_f64() * 1000.,
                    gpu_ms,
                    &frame,
                    request.settings.mode.label(),
                );
                complete = !request.settings.mode.progressive()
                    || frame.samples >= request.settings.max_samples;
                let generation = request.generation;
                let denoise_wanted = request.settings.mode.progressive()
                    && !request.settings.edit_wireframe
                    && request.settings.denoise.viewport
                    && denoise_reported != Some(generation);
                output.publish(|output| {
                    output.frame = Some((generation, frame, image));
                    output.render_error = None;
                });
                if denoise_wanted {
                    denoise_reported = Some(generation);
                    let denoised = denoise(&mut renderer, &request.settings).await;
                    output.publish(|output| match denoised {
                        Ok((frame, image)) => output.denoised = Some((generation, frame, image)),
                        Err(error) => output.denoise_error = Some((generation, error)),
                    });
                }
            }
            Err(error) => {
                complete = true;
                let generation = request.generation;
                output.publish(|output| {
                    output.render_error = Some((generation, format!("Render failed: {error:#}")));
                });
            }
        }
        // Give input and painting a turn between progressive samples even
        // when the GPU answers immediately.
        yield_to_event_loop().await;
    }
}

/// The browser's denoising hook, called once per generation on its first
/// progressive frame. Open Image Denoise is native-only, so for now it
/// reports that denoising is unavailable, which the Render tab shows.
///
/// To wire a WebGPU denoiser from supersolid-render: run it here on the
/// renderer's film and guides (on the shared device, so nothing needs a
/// readback), return the denoised frame with its presentation image, and
/// call this on the native cadence (`denoise_due` in `src/render_worker.rs`)
/// instead of once. `run` publishes the result as `output.denoised`, which
/// the Studio already shows in place of the raw film, as it does natively.
async fn denoise(
    _renderer: &mut Renderer,
    _settings: &RenderSettings,
) -> Result<(Frame, Arc<RenderImage>), String> {
    Err("AI denoising is not available in the browser".into())
}

/// Keep viewport frame timings in `globalThis.supersolidRenderStats` for
/// test scripts: `frames` (count), `last` (the latest frame) and `recent`
/// (the last 240 as `[milliseconds, timestamp, gpu milliseconds, pass
/// milliseconds]`). The total covers rendering and handing the frame to
/// GPUI; the GPU part ends when the GPU has finished the frame (and, for a
/// frame read back, when its pixels are in WebAssembly memory). The pass is
/// the frame's sample passes alone (`frame.gpu_ms`), timed on the GPU where
/// the browser allows it (`null` otherwise). `last.denoise_ms` is the fast
/// denoiser's GPU time, on the same condition.
fn record_frame(ms: f64, gpu_ms: f64, frame: &Frame, mode: &str) {
    use js_sys::{Array, Object, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    let scope = js_sys::global();
    let key = JsValue::from_str("supersolidRenderStats");
    let stats = Reflect::get(&scope, &key)
        .ok()
        .filter(|stats| stats.is_object())
        .unwrap_or_else(|| {
            let stats: JsValue = Object::new().into();
            let _ = Reflect::set(&stats, &"recent".into(), &Array::new());
            let _ = Reflect::set(&scope, &key, &stats);
            stats
        });
    let frames = Reflect::get(&stats, &"frames".into())
        .ok()
        .and_then(|frames| frames.as_f64())
        .unwrap_or(0.);
    let _ = Reflect::set(&stats, &"frames".into(), &(frames + 1.).into());
    let now = web_sys::window()
        .and_then(|window| window.performance())
        .map_or(0., |performance| performance.now());
    let pass_ms = frame.gpu_ms.map_or(JsValue::NULL, JsValue::from);
    let last = Object::new();
    for (name, value) in [
        ("ms", JsValue::from(ms)),
        ("gpu_ms", JsValue::from(gpu_ms)),
        ("pass_ms", pass_ms.clone()),
        (
            "denoise_ms",
            frame.gpu_denoise_ms().map_or(JsValue::NULL, JsValue::from),
        ),
        ("mode", JsValue::from_str(mode)),
        ("samples", frame.samples.into()),
        ("width", frame.width().into()),
        ("height", frame.height().into()),
        ("at", now.into()),
    ] {
        let _ = Reflect::set(&last, &name.into(), &value);
    }
    let _ = Reflect::set(&stats, &"last".into(), &last);
    if let Ok(recent) = Reflect::get(&stats, &"recent".into())
        && let Ok(recent) = recent.dyn_into::<Array>()
    {
        recent.push(&Array::of4(
            &ms.into(),
            &now.into(),
            &gpu_ms.into(),
            &pass_ms,
        ));
        if recent.length() > 240 {
            recent.shift();
        }
    }
}

/// Resolve on a zero-delay timer, after the browser has handled pending
/// events.
async fn yield_to_event_loop() {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 0);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// The frame as a PNG, as native image export writes it.
pub(crate) fn encode_png(frame: &Frame) -> anyhow::Result<Vec<u8>> {
    let rgba = frame
        .rgba()
        .ok_or_else(|| anyhow::anyhow!("the frame has no pixels"))?;
    let mut png = Vec::new();
    image::write_buffer_with_format(
        &mut std::io::Cursor::new(&mut png),
        rgba,
        frame.width(),
        frame.height(),
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )?;
    Ok(png)
}

pub(crate) fn presentation_image(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> anyhow::Result<Arc<RenderImage>> {
    let expected = u64::from(width) * u64::from(height) * 4;
    anyhow::ensure!(
        width > 0 && height > 0 && expected == rgba.len() as u64,
        "GPU frame dimensions do not match its RGBA pixels"
    );
    let mut bgra = rgba.to_vec();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let pixels = image::RgbaImage::from_raw(width, height, bgra)
        .ok_or_else(|| anyhow::anyhow!("could not prepare the GPU frame for display"))?;
    Ok(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(pixels)
    ])))
}
