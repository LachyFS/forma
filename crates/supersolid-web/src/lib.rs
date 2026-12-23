//! Supersolid in the browser.
//!
//! The wasm build exports its entry point, [`start`], which the page's
//! loader calls after instantiating the module. It registers the WebMCP
//! tools of [`tools`] for in-browser agents, then boots GPUI 0.3's
//! single-threaded web platform and opens the real Supersolid Studio
//! (`supersolid::run_studio_with`), with its viewport drawn by
//! supersolid-render on WebGPU. Tool calls wait until the Studio is up.
//!
//! [`tools`] is plain Rust that builds and tests natively.
pub mod tools;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod host;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod webmcp;

/// Register the WebMCP tools, boot GPUI and open Supersolid. `index.html`
/// calls this once. Tool calls made before the Studio is up wait for it.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn start() {
    host::register();
    gpui_platform::web_init();
    gpui_platform::single_threaded_web()
        .with_assets(supersolid::Assets)
        .run(|cx| {
            supersolid::run_studio_with(cx, Default::default(), host::ready);
            cx.activate(true);
        });
}

/// The page gave up on starting Supersolid (it shows why): tool calls that
/// wait for the Studio fail instead of waiting forever.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn stopped() {
    host::stopped();
}
