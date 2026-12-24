//! Native implementations: exactly what the Studio called before the browser
//! build existed.
use anyhow::Result;
use futures::channel::oneshot;
use gpui::{App, PathPromptOptions, Task};
use std::path::{Path, PathBuf};
use supersolid_core::Scene;
use supersolid_render::Backend;

pub(crate) use std::time::Instant;

/// The native smoke harness and a driven run look for no updates.
pub(crate) fn smoke_session() -> bool {
    std::env::args().any(|arg| arg == "--smoke-test" || arg == "--drive")
}

pub(crate) fn process_id() -> u32 {
    std::process::id()
}

pub(crate) fn prompt_for_paths(
    cx: &mut App,
    options: PathPromptOptions,
) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
    #[cfg(target_os = "macos")]
    if let Some(answer) = crate::drive::dialogs::choose(&options) {
        return answer;
    }
    cx.prompt_for_paths(options)
}

pub(crate) fn prompt_for_new_path(
    cx: &mut App,
    directory: &Path,
    suggested_name: Option<&str>,
) -> oneshot::Receiver<Result<Option<PathBuf>>> {
    #[cfg(target_os = "macos")]
    if let Some(answer) = crate::drive::dialogs::save(directory, suggested_name) {
        return answer;
    }
    cx.prompt_for_new_path(directory, suggested_name)
}

pub(crate) fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    std::fs::read(path)
}

pub(crate) fn file_len(path: &Path) -> std::io::Result<u64> {
    Ok(std::fs::metadata(path)?.len())
}

pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// Compile a scene's custom shaders off the UI thread.
pub(crate) fn validate_custom_shaders(
    cx: &mut App,
    backend: Backend,
    scene: Scene,
) -> Task<Result<()>> {
    cx.background_executor()
        .spawn(async move { backend.validate_custom_shaders(&scene) })
}
