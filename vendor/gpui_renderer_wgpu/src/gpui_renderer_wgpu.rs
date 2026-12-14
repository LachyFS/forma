mod cosmic_text_system;
mod wgpu_atlas;
mod wgpu_context;
mod text_tuning;
mod wgpu_renderer;
#[cfg(target_family = "wasm")]
mod web_sharing;

pub use cosmic_text_system::*;
pub use text_tuning::{TextTuning, set_text_tuning};
pub use wgpu;
pub use wgpu_atlas::*;
pub use wgpu_context::*;
#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
pub use wgpu_renderer::WgpuHeadlessRenderer;
pub use wgpu_renderer::{GpuContext, WgpuRenderer, WgpuSurfaceConfig};
#[cfg(target_family = "wasm")]
pub use web_sharing::{
    SharedWebDevice, register_external_image, shared_device, unregister_external_image,
};
