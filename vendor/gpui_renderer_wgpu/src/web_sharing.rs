//! Meshmallow patch: share the browser's WebGPU device with the application.
//!
//! A WebGPU texture belongs to the device that created it, so an application
//! that renders its own content (Meshmallow's viewport) would otherwise have
//! to read every frame back to the CPU and hand it to GPUI as image bytes,
//! which GPUI then uploads again. Instead the application renders on GPUI's
//! own device ([`shared_device`]) and registers the texture it renders into
//! for a [`gpui::RenderImage`] it paints ([`register_external_image`]). The
//! atlas then binds that texture for the image's sprite and never uploads
//! the image's bytes, so a frame goes from the application's compute pass to
//! the screen without leaving the GPU. Both run on one queue, so the sprite
//! always samples the newest completed frame.
//!
//! Everything here is a no-op unless an application opts in, and the browser
//! build is single-threaded, so the state is thread-local.
use std::cell::RefCell;

use gpui::ImageId;
use gpui_util::collections::FxHashMap;

use crate::WgpuContext;

/// GPUI's WebGPU device, its queue and its adapter, for applications that
/// render into textures GPUI draws.
#[derive(Clone)]
pub struct SharedWebDevice {
    pub adapter_info: wgpu::AdapterInfo,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

/// A texture an application renders into, shown for a registered image.
#[derive(Clone)]
pub(crate) struct ExternalImage {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

#[derive(Default)]
struct State {
    device: Option<SharedWebDevice>,
    images: FxHashMap<ImageId, ExternalImage>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// The device of the window's WebGPU context, once GPUI has created it.
/// `None` before the first window opens and under WebGL2.
pub fn shared_device() -> Option<SharedWebDevice> {
    STATE.with(|state| state.borrow().device.clone())
}

/// Show `texture` wherever the image `id` is painted, at the texture's own
/// size, instead of uploading the image's pixels. Register before the image
/// is first painted; the atlas reads the registration once, when it first
/// meets the image. The texture needs `TEXTURE_BINDING` usage, a filterable
/// float format and must come from [`shared_device`]. Drop the image (or
/// call [`unregister_external_image`]) when the texture is replaced.
pub fn register_external_image(id: ImageId, texture: &wgpu::Texture) {
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    STATE.with(|state| {
        state.borrow_mut().images.insert(
            id,
            ExternalImage {
                texture: texture.clone(),
                view,
            },
        )
    });
}

/// Forget a registration made with [`register_external_image`].
pub fn unregister_external_image(id: ImageId) {
    STATE.with(|state| state.borrow_mut().images.remove(&id));
}

pub(crate) fn external_image(id: ImageId) -> Option<ExternalImage> {
    STATE.with(|state| state.borrow().images.get(&id).cloned())
}

pub(crate) fn publish(context: &WgpuContext) {
    let device = SharedWebDevice {
        adapter_info: context.adapter.get_info(),
        device: (*context.device).clone(),
        queue: (*context.queue).clone(),
    };
    STATE.with(|state| state.borrow_mut().device = Some(device));
}

/// WebGPU's default limits, with the adapter's texture sizes, alignments and
/// storage buffer sizes: what a compute renderer sharing the device needs.
pub(crate) fn shared_limits(adapter: wgpu::Limits) -> wgpu::Limits {
    wgpu::Limits {
        max_storage_buffer_binding_size: adapter.max_storage_buffer_binding_size,
        max_buffer_size: adapter.max_buffer_size,
        ..wgpu::Limits::default()
            .using_resolution(adapter.clone())
            .using_alignment(adapter)
    }
}
