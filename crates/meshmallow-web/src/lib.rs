//! Meshmallow in the browser.
//!
//! The wasm build exports one entry point, [`start`], which the page's
//! loader calls after instantiating the module. It boots GPUI 0.3's
//! single-threaded web platform (WebGPU, falling back to WebGL2) and mounts
//! the proof window from `app::mount`: the shared studio scene from
//! `meshmallow_core::studio`, its CAD part regenerated in WebAssembly, and
//! the WebMCP tools in [`tools`]. Once `meshmallow-app` is on GPUI 0.3 the
//! integrator replaces `app::mount(cx)` with `meshmallow::run_studio(cx)`.
//!
//! [`tools`] and [`preview`] are plain Rust that build and test natively.
pub mod preview;
pub mod tools;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod app;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod fonts;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod webmcp;

/// Boot GPUI and open Meshmallow. `index.html` calls this once.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn start() {
    gpui_platform::web_init();
    gpui_platform::single_threaded_web().run(|cx| {
        // The integration seam: `meshmallow::run_studio(cx)` replaces this
        // once the app crate is on GPUI 0.3.
        app::mount(cx);
        cx.activate(true);
    });
}
