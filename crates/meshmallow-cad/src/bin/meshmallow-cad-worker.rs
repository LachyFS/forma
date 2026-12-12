//! Standalone CAD worker, speaking the same protocol as `meshmallow --cad-worker`.
//! Used by the crash-isolation tests and for kernel debugging.
fn main() {
    meshmallow_cad::worker::serve_stdio()
}
