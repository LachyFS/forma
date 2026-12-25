//! Material previews: a ball rendered by the real renderer in Material
//! Preview mode, with its own renderer, cached by the material it shows.
//! Natively the renderer runs on its own thread; in the browser it is an
//! async task on the page's event loop, on GPUI's WebGPU device, like the
//! viewport's (`render_worker_web.rs`). The Material page asks for an image
//! every frame; a cached one returns at once, otherwise the request is
//! queued and the last ball stays on screen until the new one arrives. The
//! UI thread never waits.
use crate::app::Studio;
use gpui::{Context, RenderImage};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Condvar, Mutex};
use supersolid_core::Material;
use supersolid_render::Backend;
#[cfg(not(target_family = "wasm"))]
use supersolid_render::Renderer;
use {
    glam::Vec3,
    supersolid_core::{Camera, Primitive, Scene},
    supersolid_render::{Frame, PreviewSettings, RenderMode, RenderSettings, ViewTransform},
};

/// What a preview is for, which sets its pixel size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PreviewSize {
    /// The page's large preview, shown at 2x.
    Ball,
    /// A preset gallery tile.
    Tile,
}

impl PreviewSize {
    fn pixels(self) -> (u32, u32) {
        match self {
            PreviewSize::Ball => (544, 288),
            PreviewSize::Tile => (88, 88),
        }
    }
}

/// Cache key of a preview: everything that shapes the image. Textures count
/// by identity, so a changed image makes a new key without hashing pixels.
pub(crate) fn preview_key(material: &Material, size: PreviewSize) -> u64 {
    let mut plain = material.clone();
    let textures = std::mem::take(&mut plain.textures);
    let mut hasher = DefaultHasher::new();
    // Debug output is exact for floats and covers every field, so equal
    // materials and only equal materials share it.
    format!("{plain:?}").hash(&mut hasher);
    for texture in &textures {
        texture
            .as_ref()
            .map(|image| Arc::as_ptr(image) as usize)
            .hash(&mut hasher);
    }
    size.hash(&mut hasher);
    hasher.finish()
}

struct Job {
    key: u64,
    size: PreviewSize,
    material: Material,
}

#[derive(Default)]
struct Queue {
    /// Only the newest large preview matters; it replaces any waiting one.
    ball: Option<Job>,
    tiles: VecDeque<Job>,
    stop: bool,
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

struct Worker {
    queue: Shared,
    /// Wakes the browser's render task when a job arrives.
    #[cfg(target_family = "wasm")]
    wake: async_channel::Sender<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let (lock, wake) = &*self.queue;
        lock.lock().unwrap().stop = true;
        wake.notify_all();
        #[cfg(target_family = "wasm")]
        let _ = self.wake.try_send(());
    }
}

enum Outcome {
    Image(u64, PreviewSize, Arc<RenderImage>),
    Failed(u64),
    /// The preview renderer could not start; previews stay off.
    Unavailable,
}

const CAPACITY: usize = 64;

#[derive(Default)]
struct State {
    images: HashMap<u64, Arc<RenderImage>>,
    order: VecDeque<u64>,
    pending: HashSet<u64>,
    failed: HashSet<u64>,
    unavailable: bool,
    worker: Option<Worker>,
    last_ball: Option<Arc<RenderImage>>,
}

/// The page's preview images, owned by the inspector state.
#[derive(Default)]
pub(crate) struct MaterialPreviews {
    state: RefCell<State>,
}

impl MaterialPreviews {
    /// The preview of `material`. A cached image returns at once; otherwise
    /// one is queued and the last large preview (or nothing) shows meanwhile.
    pub(crate) fn get(
        &self,
        material: &Material,
        size: PreviewSize,
        backend: Backend,
        cx: &mut Context<Studio>,
    ) -> Option<Arc<RenderImage>> {
        let key = preview_key(material, size);
        let mut state = self.state.borrow_mut();
        if let Some(image) = state.images.get(&key).cloned() {
            if size == PreviewSize::Ball {
                state.last_ball = Some(image.clone());
            }
            return Some(image);
        }
        if !state.unavailable && !state.failed.contains(&key) && state.pending.insert(key) {
            if state.worker.is_none() {
                state.worker = Some(Worker::start(backend, cx));
            }
            let job = Job {
                key,
                size,
                material: material.clone(),
            };
            let replaced = state.worker.as_ref().unwrap().push(job);
            if let Some(replaced) = replaced {
                state.pending.remove(&replaced);
            }
        }
        match size {
            PreviewSize::Ball => state.last_ball.clone(),
            PreviewSize::Tile => None,
        }
    }

    fn finish(&self, outcome: Outcome) {
        let mut state = self.state.borrow_mut();
        match outcome {
            Outcome::Image(key, size, image) => {
                state.pending.remove(&key);
                if size == PreviewSize::Ball {
                    state.last_ball = Some(image.clone());
                }
                if state.images.insert(key, image).is_none() {
                    state.order.push_back(key);
                }
                while state.order.len() > CAPACITY {
                    if let Some(old) = state.order.pop_front() {
                        state.images.remove(&old);
                    }
                }
            }
            Outcome::Failed(key) => {
                state.pending.remove(&key);
                state.failed.insert(key);
            }
            Outcome::Unavailable => {
                state.unavailable = true;
                state.pending.clear();
                state.worker = None;
            }
        }
    }
}

impl Worker {
    fn start(backend: Backend, cx: &mut Context<Studio>) -> Self {
        let queue: Shared = Arc::default();
        let (sender, receiver) = async_channel::unbounded::<Outcome>();
        let thread_queue = queue.clone();
        #[cfg(not(target_family = "wasm"))]
        let started = std::thread::Builder::new()
            .name("supersolid-material-preview".into())
            .spawn(move || run(backend, &thread_queue, &sender))
            .map(drop);
        // The browser has no threads: the renderer is a task on the page's
        // event loop and yields while the GPU works.
        #[cfg(target_family = "wasm")]
        let (started, wake) = {
            let (wake, woken) = async_channel::bounded(1);
            wasm_bindgen_futures::spawn_local(run_web(backend, thread_queue, sender, woken));
            (Ok::<(), ()>(()), wake)
        };
        if started.is_err() {
            queue.0.lock().unwrap().stop = true;
        }
        cx.spawn(async move |this, cx| {
            while let Ok(outcome) = receiver.recv().await {
                let delivered = this.update(cx, |s, cx| {
                    s.panels.props.material.previews.finish(outcome);
                    cx.notify();
                });
                if delivered.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            queue,
            #[cfg(target_family = "wasm")]
            wake,
        }
    }

    /// Queue a job, returning the key of a large preview it replaced.
    fn push(&self, job: Job) -> Option<u64> {
        let (lock, wake) = &*self.queue;
        let mut queue = lock.lock().unwrap();
        let replaced = match job.size {
            PreviewSize::Ball => queue.ball.replace(job).map(|old| old.key),
            PreviewSize::Tile => {
                queue.tiles.push_back(job);
                None
            }
        };
        wake.notify_one();
        drop(queue);
        #[cfg(target_family = "wasm")]
        let _ = self.wake.try_send(());
        replaced
    }
}

/// Take the next job: the newest large preview first, then tiles in order.
/// `None` once the worker stops.
fn next_job(queue: &mut Queue) -> Option<Option<Job>> {
    if queue.stop {
        return None;
    }
    Some(queue.ball.take().or_else(|| queue.tiles.pop_front()))
}

#[cfg(target_family = "wasm")]
async fn run_web(
    backend: Backend,
    queue: Shared,
    results: async_channel::Sender<Outcome>,
    woken: async_channel::Receiver<()>,
) {
    let mut renderer = match crate::render_worker::page_renderer(backend, false).await {
        Ok(renderer) => renderer,
        Err(_) => {
            let _ = results.send(Outcome::Unavailable).await;
            return;
        }
    };
    let (mut scene, object) = preview_scene();
    let mut revision = 0;
    loop {
        let next = next_job(&mut queue.0.lock().unwrap());
        let job = match next {
            None => return,
            Some(Some(job)) => job,
            Some(None) => {
                if woken.recv().await.is_err() {
                    return;
                }
                continue;
            }
        };
        revision += 1;
        if let Some(material) = scene.object_material_mut(object) {
            *material = job.material;
        }
        let outcome = match renderer
            .render_async(&scene, &settings(job.size), revision)
            .await
            .and_then(|frame| image(&frame))
        {
            Ok(image) => Outcome::Image(job.key, job.size, image),
            Err(_) => Outcome::Failed(job.key),
        };
        if results.send(outcome).await.is_err() {
            return;
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn run(backend: Backend, queue: &Shared, results: &async_channel::Sender<Outcome>) {
    let mut renderer = match Renderer::with_backend(backend) {
        Ok(renderer) => renderer,
        Err(_) => {
            let _ = results.send_blocking(Outcome::Unavailable);
            return;
        }
    };
    let (mut scene, object) = preview_scene();
    let mut revision = 0;
    loop {
        let job = {
            let (lock, wake) = &**queue;
            let mut waiting = lock.lock().unwrap();
            loop {
                match next_job(&mut waiting) {
                    None => return,
                    Some(Some(job)) => break job,
                    Some(None) => waiting = wake.wait(waiting).unwrap(),
                }
            }
        };
        revision += 1;
        if let Some(material) = scene.object_material_mut(object) {
            *material = job.material;
        }
        let outcome = render(&mut renderer, &scene, job.size, revision)
            .map(|image| Outcome::Image(job.key, job.size, image))
            .unwrap_or(Outcome::Failed(job.key));
        if results.send_blocking(outcome).is_err() {
            return;
        }
    }
}

/// A smooth ball, framed to fill a preview with a little air around it.
fn preview_scene() -> (Scene, u64) {
    let mut scene = Scene::empty();
    let object = scene.add(Primitive::Sphere);
    for data in &mut scene.meshes {
        data.mesh.subdivide();
    }
    let fov_y: f32 = 0.42;
    scene.camera = Camera {
        target: Vec3::ZERO,
        yaw: 0.55,
        pitch: 0.28,
        // The ball's silhouette spans about 76% of the frame height.
        distance: 1.32 / (fov_y * 0.5).sin(),
        fov_y,
        orthographic: false,
    };
    (scene, object)
}

fn settings(size: PreviewSize) -> RenderSettings {
    let (width, height) = size.pixels();
    RenderSettings {
        mode: RenderMode::MaterialPreview,
        width,
        height,
        show_grid: false,
        show_edges: false,
        selected: None,
        preview: PreviewSettings {
            // The studio itself, softly blurred, reads as the backdrop.
            world_opacity: 1.,
            background_blur: 0.75,
            ..PreviewSettings::default()
        },
        view_transform: ViewTransform::Agx,
        ..RenderSettings::default()
    }
}

#[cfg(not(target_family = "wasm"))]
fn render(
    renderer: &mut Renderer,
    scene: &Scene,
    size: PreviewSize,
    revision: u64,
) -> anyhow::Result<Arc<RenderImage>> {
    image(&renderer.render(scene, &settings(size), revision)?)
}

fn image(frame: &Frame) -> anyhow::Result<Arc<RenderImage>> {
    let rgba = frame
        .rgba()
        .ok_or_else(|| anyhow::anyhow!("the preview renderer returned no pixels"))?;
    crate::render_worker::presentation_image(frame.width(), frame.height(), rgba)
}

#[cfg(test)]
mod tests {
    use super::{PreviewSize, preview_key};
    use supersolid_core::{Material, MaterialPreset};

    #[test]
    fn previews_are_keyed_by_material_and_size() {
        let gold = MaterialPreset::Gold.material();
        let key = preview_key(&gold, PreviewSize::Ball);
        assert_eq!(key, preview_key(&gold.clone(), PreviewSize::Ball));
        assert_ne!(key, preview_key(&gold, PreviewSize::Tile));
        let mut rougher = gold.clone();
        rougher.specular_roughness += 0.001;
        assert_ne!(key, preview_key(&rougher, PreviewSize::Ball));
        assert_ne!(key, preview_key(&Material::default(), PreviewSize::Ball));
    }
}
