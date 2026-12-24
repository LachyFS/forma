//! The few things the Studio does differently in a native process and in a
//! browser tab, behind one set of names so the UI code does not branch.
//!
//! - Time: `std::time::Instant` panics in the browser; [`Instant`] is
//!   `web_time::Instant` there.
//! - File dialogs: [`prompt_for_paths`] and [`prompt_for_new_path`] have
//!   GPUI's signatures. Natively they are GPUI's dialogs. In the browser the
//!   open picker reads the chosen file into memory under its name, and the
//!   save picker names the file that [`write_file`] later saves (with the File
//!   System Access API where the browser has it, otherwise as a download).
//! - Files: [`read_file`] and [`write_file`]; in the browser, scene I/O goes
//!   through the same in-memory files with the byte APIs of
//!   `supersolid-core` ([`SceneFiles`]).
//! - Preferences: the color theme lives in `localStorage` in the browser.
//! - Shortcuts: [`mac_shortcuts`] follows the host OS GPUI reports, which in
//!   the browser is the visitor's OS rather than the compile target.
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(not(target_family = "wasm"))]
pub(crate) use native::*;

#[cfg(target_os = "macos")]
pub(crate) mod terminate;

#[cfg(target_family = "wasm")]
mod web;
#[cfg(target_family = "wasm")]
pub(crate) use web::*;

static MAC_SHORTCUTS: AtomicBool = AtomicBool::new(cfg!(target_os = "macos"));

/// Command shortcuts use ⌘ (true) or Ctrl (false). Natively this is fixed by
/// the target OS; in the browser [`init`] sets it from the visitor's OS.
pub(crate) fn mac_shortcuts() -> bool {
    MAC_SHORTCUTS.load(Ordering::Relaxed)
}

/// `path` as messages show it. The browser hides which folder a file is in,
/// so a folder in the path is only what tells it from another file.
pub(crate) fn shown_path(path: &Path) -> std::path::Display<'_> {
    match path.file_name() {
        Some(name) if cfg!(target_family = "wasm") => Path::new(name).display(),
        _ => path.display(),
    }
}

/// Read what the platform reports once the application has launched.
pub(crate) fn init(cx: &gpui::App) {
    if cfg!(target_family = "wasm") {
        MAC_SHORTCUTS.store(
            cx.platform_info().os == gpui::OperatingSystem::Mac,
            Ordering::Relaxed,
        );
    }
    #[cfg(target_family = "wasm")]
    web::tune_text();
}
