mod cosmic_text_system;
#[cfg(all(not(target_family = "wasm"), any(test, feature = "test-support")))]
mod frame_capture;
mod text_tuning;
#[cfg(target_family = "wasm")]
mod web_sharing;
mod wgpu_atlas;
mod wgpu_context;
mod wgpu_renderer;

pub use cosmic_text_system::*;
#[cfg(all(not(target_family = "wasm"), any(test, feature = "test-support")))]
pub use frame_capture::capture_next_frame;
pub use text_tuning::{TextTuning, set_text_tuning};
#[cfg(target_family = "wasm")]
pub use web_sharing::{
    SharedWebDevice, register_external_image, shared_device, unregister_external_image,
};
pub use wgpu;
pub use wgpu_atlas::*;
pub use wgpu_context::*;
#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
pub use wgpu_renderer::WgpuHeadlessRenderer;
pub use wgpu_renderer::{GpuContext, WgpuRenderer, WgpuSurfaceConfig};
