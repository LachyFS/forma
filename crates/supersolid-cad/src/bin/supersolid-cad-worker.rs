//! Standalone CAD worker, speaking the same protocol as `supersolid --cad-worker`.
//! Used by the crash-isolation tests and for kernel debugging.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn main() {
    supersolid_cad::worker::serve_stdio()
}

/// The browser has no processes; it runs CAD in process instead.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
fn main() {}
