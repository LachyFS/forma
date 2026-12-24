//! A latest-request mailbox keeps input responsive when rendering is slower than input.
use crate::frame_pacing::Flight;
use crate::part_preview::Snapshot;
use gpui::RenderImage;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use supersolid_core::{Camera, Scene, World};
use supersolid_render::{
    Backend, DenoiseInput, DenoiseQuality, Denoiser, Frame, RenderMode, RenderSettings, Renderer,
};

/// GPU drivers tear down their own threads at process exit. A render thread
/// still inside the driver at that point can corrupt the heap (observed with
/// NVIDIA Vulkan), so workers are stopped and joined before the app exits.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);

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

#[derive(Default)]
struct Inbox {
    request: Option<Request>,
    stop: bool,
}

/// A finished frame: the generation it shows, and its image where GPUI
/// cannot composite the frame itself.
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

/// The output itself is a latest-frame mailbox. A bounded wakeup only signals that
/// it changed, so a busy UI never accumulates a queue of obsolete frames.
#[derive(Clone)]
struct OutputMailbox {
    value: Arc<Mutex<Output>>,
    wake: async_channel::Sender<()>,
    /// Signalled with every publication, for a draw that waits for a frame.
    published: Arc<Condvar>,
    schedule: Arc<Mutex<Schedule>>,
}

/// What the viewport thread is rendering and how long that should take.
#[derive(Default)]
struct Schedule {
    flight: Flight,
    /// The last frame's kind (mode and size) and the time it took. A kind
    /// not rendered yet is expected to be quick: the wait is short anyway.
    typical: Option<((RenderMode, u32, u32), Duration)>,
}

impl Schedule {
    fn expected(&self, kind: (RenderMode, u32, u32)) -> Duration {
        match self.typical {
            Some((last, took)) if last == kind => took,
            _ => Duration::ZERO,
        }
    }
}

fn kind(settings: &RenderSettings) -> (RenderMode, u32, u32) {
    (settings.mode, settings.width, settings.height)
}

impl OutputMailbox {
    fn new() -> (Self, async_channel::Receiver<()>) {
        let (wake, receiver) = async_channel::bounded(1);
        (
            Self {
                value: Arc::new(Mutex::new(Output::default())),
                wake,
                published: Default::default(),
                schedule: Default::default(),
            },
            receiver,
        )
    }

    fn publish(&self, update: impl FnOnce(&mut Output)) {
        update(&mut self.value.lock().unwrap());
        self.published.notify_all();
        // Never block the render thread on presentation. A full channel already
        // guarantees the UI will drain the latest output; a closed one means quit.
        let _ = self.wake.try_send(());
    }

    fn take(&self) -> Output {
        std::mem::take(&mut *self.value.lock().unwrap())
    }

    /// The UI asked for a frame.
    fn requested(&self, generation: u64, settings: &RenderSettings) {
        let mut schedule = self.schedule.lock().unwrap();
        let now = Instant::now();
        let free = match schedule.flight.running {
            Some((_, done)) => done.max(now),
            None => now,
        };
        let done = free + schedule.expected(kind(settings));
        schedule.flight.waiting = Some((generation, done));
    }

    /// The worker began a frame.
    fn started(&self, generation: u64, settings: &RenderSettings) {
        let mut schedule = self.schedule.lock().unwrap();
        let done = Instant::now() + schedule.expected(kind(settings));
        schedule.flight.running = Some((generation, done));
        if schedule
            .flight
            .waiting
            .is_some_and(|(waiting, _)| waiting <= generation)
        {
            schedule.flight.waiting = None;
        }
    }

    /// The worker finished it, successfully or not, in `took`.
    fn finished(&self, settings: &RenderSettings, took: Duration) {
        let mut schedule = self.schedule.lock().unwrap();
        schedule.flight.running = None;
        schedule.typical = Some((kind(settings), took));
    }

    /// Waits until `deadline` at most for a frame newer than `shown`, and
    /// only for one that should be done by then. Takes it.
    fn wait_frame(&self, shown: u64, deadline: Instant) -> Option<PresentedFrame> {
        let wanted = self
            .schedule
            .lock()
            .unwrap()
            .flight
            .worth_waiting_for(shown, deadline);
        let mut output = self.value.lock().unwrap();
        while let Some(wanted) = wanted
            && output
                .frame
                .as_ref()
                .is_none_or(|(done, ..)| *done < wanted)
            && output.render_error.is_none()
        {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            output = self.published.wait_timeout(output, left).unwrap().0;
        }
        output.frame.take_if(|(done, ..)| *done > shown)
    }
}

pub struct RenderWorker {
    input: Arc<(Mutex<Inbox>, Condvar)>,
    output: OutputMailbox,
    backend: Backend,
    denoise: DenoiseQueue,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl RenderWorker {
    pub fn new(backend: Backend) -> (Self, async_channel::Receiver<()>) {
        let input = Arc::new((Mutex::new(Inbox::default()), Condvar::new()));
        let (output, notifications) = OutputMailbox::new();
        let denoise = DenoiseQueue::new(output.clone());
        let worker_denoise = denoise.clone();
        let worker_input = input.clone();
        let worker_output = output.clone();
        let viewport = thread::Builder::new()
            .name("supersolid-viewport".into())
            .spawn(move || {
                let mut renderer = match Renderer::with_backend(backend) {
                    Ok(renderer) => renderer,
                    Err(error) => {
                        worker_output.publish(|output| {
                            output.render_error = Some((0, format!("GPU renderer: {error:#}")));
                        });
                        return;
                    }
                };
                // GPUI composites the renderer's own memory. Without that a
                // frame is read back and uploaded again, which still works.
                #[cfg(target_os = "macos")]
                if let Err(error) = renderer.present_to_surfaces() {
                    eprintln!("Presenting through the CPU: {error:#}");
                }
                worker_output.publish(|output| {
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
                let mut last_denoise_sample = 0;
                loop {
                    let (lock, wake) = &*worker_input;
                    let mut inbox = lock.lock().unwrap();
                    while complete && inbox.request.is_none() && !inbox.stop {
                        inbox = wake.wait(inbox).unwrap();
                    }
                    if inbox.stop {
                        break;
                    }
                    let request = inbox.request.take();
                    drop(inbox);
                    if let Some(request) = request {
                        last_denoise_sample = 0;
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
                    // The fast GPU denoiser previews until an Open Image
                    // Denoise pass of this view is on screen, or for good
                    // when that never comes (no runtime).
                    let mut settings = request.settings.clone();
                    settings.gpu_denoise = settings.denoise.viewport
                        && settings.denoise.fast_preview
                        && worker_denoise.delivered.load(Ordering::Acquire) != request.generation;
                    worker_output.started(request.generation, &settings);
                    let started = Instant::now();
                    let rendered = renderer
                        .render(scene.as_ref().unwrap(), &settings, request.scene.revision)
                        .and_then(|frame| {
                            // GPUI's portable image path uses BGRA. Prepare it on the
                            // worker so megapixel channel conversion never blocks input.
                            let image = frame
                                .rgba()
                                .map(|rgba| presentation_image(frame.width(), frame.height(), rgba))
                                .transpose()?;
                            Ok((frame, image))
                        });
                    worker_output.finished(&settings, started.elapsed());
                    match rendered {
                        Ok((frame, image)) => {
                            complete = !request.settings.mode.progressive()
                                || frame.samples >= request.settings.max_samples
                                || frame.converged;
                            let samples = frame.samples;
                            worker_output.publish(|output| {
                                output.frame = Some((request.generation, frame, image));
                                output.render_error = None;
                            });
                            if request.settings.mode.progressive()
                                // Component overlays are composed after the clean film. Keep the
                                // interactive display until returning to Object mode.
                                && !request.settings.edit_wireframe
                                && request.settings.denoise.viewport
                                && denoise_due(
                                    samples,
                                    request.settings.max_samples,
                                    request.settings.denoise.start_sample,
                                    last_denoise_sample,
                                )
                                && (complete || worker_denoise.idle())
                                && worker_denoise.current.load(Ordering::Acquire)
                                    == request.generation
                            {
                                match renderer.read_denoise_input() {
                                    Ok(input) => {
                                        last_denoise_sample = samples;
                                        worker_denoise.submit(DenoiseJob {
                                            generation: request.generation,
                                            input,
                                            quality: request.settings.denoise.quality,
                                            exposure: request.settings.exposure,
                                        });
                                    }
                                    Err(error) => {
                                        last_denoise_sample = samples;
                                        worker_output.publish(|output| {
                                            output.denoise_error =
                                                Some((request.generation, format!("{error:#}")))
                                        });
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            complete = true;
                            worker_output.publish(|output| {
                                output.render_error =
                                    Some((request.generation, format!("Render failed: {error:#}")));
                            });
                        }
                    }
                }
            })
            .expect("could not start render worker");
        let threads = Mutex::new(vec![viewport, denoise.take_thread()]);
        (
            Self {
                input,
                output,
                backend,
                denoise,
                threads,
            },
            notifications,
        )
    }

    pub fn take_output(&self) -> Output {
        self.output.take()
    }

    /// A frame newer than generation `shown`, if there is one or there should
    /// be by `deadline`; waits for it no longer than that.
    pub fn wait_frame(&self, shown: u64, deadline: Instant) -> Option<PresentedFrame> {
        self.output.wait_frame(shown, deadline)
    }

    pub fn request(&self, request: Request) {
        self.output.requested(request.generation, &request.settings);
        self.denoise.set_generation(request.generation);
        let (lock, wake) = &*self.input;
        lock.lock().unwrap().request = Some(request);
        wake.notify_one();
    }

    /// Exports use a separate renderer and immutable scene snapshot. Editing
    /// can continue. `format` and `jpeg_quality` choose the encoding.
    pub fn export(
        &self,
        mut request: Request,
        path: PathBuf,
        format: supersolid_core::ImageFormat,
        jpeg_quality: u8,
    ) {
        request.settings.selected = None;
        request.settings.edit_wireframe = false;
        request.settings.edit_vertices = false;
        request.settings.show_grid = false;
        let output = self.output.clone();
        let backend = self.backend;
        let export = thread::Builder::new()
            .name("supersolid-image-export".into())
            .spawn(move || {
                let result = (|| -> anyhow::Result<()> {
                    let mut scene = request.scene.drawn();
                    scene.camera = request.camera;
                    scene.world = request.world.clone();
                    let mut renderer = Renderer::with_backend(backend)?;
                    loop {
                        let frame =
                            renderer.render(&scene, &request.settings, request.scene.revision)?;
                        if !request.settings.mode.progressive()
                            || frame.samples >= request.settings.max_samples
                            || frame.converged
                        {
                            break;
                        }
                    }
                    let denoise =
                        request.settings.mode.progressive() && request.settings.denoise.render;
                    let mut denoiser = if denoise {
                        output.publish(|output| {
                            output
                                .messages
                                .push_back(Ok("Denoising image · High quality".into()))
                        });
                        Some(Denoiser::new()?)
                    } else {
                        None
                    };
                    renderer.export_image(&path, format, jpeg_quality, denoiser.as_mut())
                })();
                output.publish(|output| {
                    output.messages.push_back(Ok(match result {
                        Ok(()) => format!("Image saved · {}", path.display()),
                        Err(error) => format!("Image export failed: {error:#}"),
                    }));
                    output.export_finished = true;
                });
            })
            .expect("could not start image export");
        let mut threads = self.threads.lock().unwrap();
        threads.retain(|thread| !thread.is_finished());
        threads.push(export);
    }

    /// Stops the render and denoise threads and waits briefly for every worker,
    /// including running image exports, to leave the GPU driver. Idempotent.
    pub fn shutdown(&self) {
        self.denoise.stop();
        let (lock, wake) = &*self.input;
        if let Ok(mut inbox) = lock.lock() {
            inbox.stop = true;
            inbox.request = None;
        }
        wake.notify_one();
        let threads = std::mem::take(&mut *self.threads.lock().unwrap_or_else(|e| e.into_inner()));
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        for thread in threads {
            while !thread.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

/// Geometric cadence amortizes inference and readback. The final sample always
/// gets a pass, even when the target is below Start Sample or is not a power of 2.
fn denoise_due(samples: u32, target: u32, start: u32, last: u32) -> bool {
    samples > last
        && (samples >= target.max(1)
            || (samples >= start.max(1) && (last == 0 || samples >= last.saturating_mul(2))))
}

struct DenoiseJob {
    generation: u64,
    input: DenoiseInput,
    quality: DenoiseQuality,
    exposure: f32,
}

#[derive(Default)]
struct DenoiseInbox {
    pending: Option<DenoiseJob>,
    running: bool,
    stop: bool,
}

#[derive(Clone)]
struct DenoiseQueue {
    inbox: Arc<(Mutex<DenoiseInbox>, Condvar)>,
    current: Arc<AtomicU64>,
    /// The generation of the last denoised frame published.
    delivered: Arc<AtomicU64>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl DenoiseQueue {
    fn new(output: OutputMailbox) -> Self {
        let queue = Self {
            inbox: Arc::new((Mutex::new(DenoiseInbox::default()), Condvar::new())),
            current: Arc::new(AtomicU64::new(0)),
            delivered: Arc::new(AtomicU64::new(u64::MAX)),
            thread: Arc::new(Mutex::new(None)),
        };
        let worker = queue.clone();
        let thread = thread::Builder::new()
            .name("supersolid-viewport-denoise".into())
            .spawn(move || {
                // Initialize lazily, once, on this thread. Native handles never cross
                // threads. A missing runtime is reported without stopping the tracer.
                let mut denoiser: Option<Result<Denoiser, String>> = None;
                loop {
                    let (lock, wake) = &*worker.inbox;
                    let mut inbox = lock.lock().unwrap();
                    while inbox.pending.is_none() && !inbox.stop {
                        inbox = wake.wait(inbox).unwrap();
                    }
                    if inbox.stop {
                        break;
                    }
                    let job = inbox.pending.take().unwrap();
                    inbox.running = true;
                    drop(inbox);
                    if worker.current.load(Ordering::Acquire) == job.generation {
                        let result = match denoiser
                            .get_or_insert_with(|| Denoiser::new().map_err(|e| format!("{e:#}")))
                        {
                            Ok(denoiser) => denoiser
                                .denoise_frame(&job.input, job.quality, false, job.exposure)
                                .and_then(|frame| {
                                    let image = presentation_image(
                                        frame.width(),
                                        frame.height(),
                                        frame.rgba().unwrap(),
                                    )?;
                                    Ok((frame, image))
                                })
                                .map_err(|e| format!("{e:#}")),
                            Err(error) => Err(error.clone()),
                        };
                        if worker.current.load(Ordering::Acquire) == job.generation {
                            output.publish(|output| match result {
                                Ok((frame, image)) => {
                                    worker.delivered.store(job.generation, Ordering::Release);
                                    output.denoised = Some((job.generation, frame, image))
                                }
                                Err(error) => output.denoise_error = Some((job.generation, error)),
                            });
                        }
                    }
                    lock.lock().unwrap().running = false;
                }
            })
            .expect("could not start denoising worker");
        *queue.thread.lock().unwrap() = Some(thread);
        queue
    }

    fn take_thread(&self) -> JoinHandle<()> {
        self.thread
            .lock()
            .unwrap()
            .take()
            .expect("denoising worker thread is taken once")
    }

    fn set_generation(&self, generation: u64) {
        self.current.store(generation, Ordering::Release);
        let mut inbox = self.inbox.0.lock().unwrap();
        if inbox
            .pending
            .as_ref()
            .is_some_and(|job| job.generation != generation)
        {
            inbox.pending = None;
        }
    }

    fn idle(&self) -> bool {
        let inbox = self.inbox.0.lock().unwrap();
        !inbox.running && inbox.pending.is_none()
    }

    fn submit(&self, job: DenoiseJob) {
        let (lock, wake) = &*self.inbox;
        let mut inbox = lock.lock().unwrap();
        if !inbox.stop && self.current.load(Ordering::Acquire) == job.generation {
            inbox.pending = Some(job); // bounded: one inference + one latest snapshot
            wake.notify_one();
        }
    }

    fn stop(&self) {
        self.current.store(u64::MAX, Ordering::Release);
        let (lock, wake) = &*self.inbox;
        let mut inbox = lock.lock().unwrap();
        inbox.stop = true;
        inbox.pending = None;
        wake.notify_one();
    }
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

impl Drop for RenderWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoising_cadence_always_finishes_and_handles_resumed_targets() {
        let mut last = 0;
        let scheduled: Vec<_> = (1..=37)
            .filter(|&sample| {
                if denoise_due(sample, 37, 8, last) {
                    last = sample;
                    true
                } else {
                    false
                }
            })
            .collect();
        assert_eq!(scheduled, [8, 16, 32, 37]);
        assert!(!denoise_due(37, 37, 8, last));
        assert!(denoise_due(4, 4, 8, 0));
        assert!(denoise_due(38, 38, 8, last));
        assert!(!denoise_due(1, 128, 8, 0));
    }

    #[test]
    fn denoise_mailbox_discards_old_generations_and_bounds_pending_work() {
        let queue = DenoiseQueue {
            inbox: Arc::new((Mutex::new(DenoiseInbox::default()), Condvar::new())),
            current: Arc::new(AtomicU64::new(1)),
            delivered: Arc::new(AtomicU64::new(u64::MAX)),
            thread: Arc::new(Mutex::new(None)),
        };
        let job = |generation, samples| DenoiseJob {
            generation,
            quality: DenoiseQuality::Balanced,
            exposure: 0.0,
            input: DenoiseInput {
                width: 1,
                height: 1,
                samples,
                shader_error: None,
                color: vec![],
                albedo: vec![],
                normal: vec![],
                selection: vec![],
                outline_rgb: 0,
                view_transform: supersolid_render::ViewTransform::Aces,
            },
        };
        queue.submit(job(1, 8));
        queue.submit(job(1, 16));
        assert_eq!(
            queue
                .inbox
                .0
                .lock()
                .unwrap()
                .pending
                .as_ref()
                .unwrap()
                .input
                .samples,
            16
        );
        queue.set_generation(2);
        assert!(queue.idle());
        queue.submit(job(1, 32));
        assert!(queue.idle());
        queue.submit(job(2, 8));
        assert!(!queue.idle());
        queue.stop();
        queue.submit(job(2, 16));
        assert!(queue.inbox.0.lock().unwrap().pending.is_none());
    }

    #[test]
    fn portable_presentation_keeps_dimensions_alpha_and_bgra_channel_order() {
        let rgba = [255, 80, 10, 255, 12, 34, 56, 128];
        let image = presentation_image(2, 1, &rgba).unwrap();
        assert_eq!(image.size(0), gpui::size(2.into(), 1.into()));
        assert_eq!(
            image.as_bytes(0).unwrap(),
            &[10, 80, 255, 255, 56, 34, 12, 128]
        );
        assert_eq!(rgba[0], 255);
        assert!(presentation_image(3, 1, &rgba).is_err());
        assert!(presentation_image(0, 0, &[]).is_err());
    }

    #[test]
    fn output_notifications_coalesce_without_losing_latest_state_or_messages() {
        let (mailbox, notifications) = OutputMailbox::new();
        assert!(notifications.try_recv().is_err());
        for generation in 1..=100 {
            mailbox.publish(|output| {
                output.render_error = Some((generation, "latest".into()));
                output.messages.push_back(Ok(generation.to_string()));
            });
        }
        assert_eq!(notifications.len(), 1);
        notifications.try_recv().unwrap();
        let output = mailbox.take();
        assert_eq!(output.render_error.unwrap().0, 100);
        assert_eq!(output.messages.len(), 100);
        assert!(mailbox.take().messages.is_empty());

        mailbox.publish(|output| output.export_finished = true);
        notifications.try_recv().unwrap();
        assert!(mailbox.take().export_finished);
        assert!(notifications.try_recv().is_err());
    }
}
