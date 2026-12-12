//! Meshmallow in the browser.
//!
//! The wasm build exports one entry point, [`start`], which the page's
//! loader calls after instantiating the module. It boots GPUI 0.3's
//! single-threaded web platform and opens the real Meshmallow Studio
//! (`meshmallow::run_studio_with`), with its viewport drawn by
//! meshmallow-render on WebGPU, then registers the WebMCP tools of
//! [`tools`] for in-browser agents.
//!
//! [`tools`] is plain Rust that builds and tests natively.
pub mod tools;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod host;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod webmcp;

/// Boot GPUI and open Meshmallow. `index.html` calls this once.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn start() {
    gpui_platform::web_init();
    gpui_platform::single_threaded_web()
        .with_assets(meshmallow::Assets)
        .run(|cx| {
            meshmallow::run_studio_with(cx, Default::default(), |studio, cx| {
                host::install(studio, cx);
            });
            cx.activate(true);
        });
}
