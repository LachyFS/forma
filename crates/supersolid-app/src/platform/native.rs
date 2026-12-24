//! Native implementations: exactly what the Studio called before the browser
//! build existed.
use anyhow::Result;
use futures::channel::oneshot;
use gpui::{App, PathPromptOptions, Task};
use std::path::{Path, PathBuf};
use supersolid_core::Scene;
use supersolid_render::Backend;

pub(crate) use std::time::Instant;

/// The native smoke harness changes a few startup defaults.
pub(crate) fn smoke_session() -> bool {
    std::env::args().any(|arg| arg == "--smoke-test")
}

pub(crate) fn process_id() -> u32 {
    std::process::id()
}

pub(crate) fn prompt_for_paths(
    cx: &mut App,
    options: PathPromptOptions,
) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
    cx.prompt_for_paths(options)
}

pub(crate) fn prompt_for_new_path(
    cx: &mut App,
    directory: &Path,
    suggested_name: Option<&str>,
) -> oneshot::Receiver<Result<Option<PathBuf>>> {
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
    cx.background_executor().spawn(async move {
        #[cfg(not(test))]
        let result = backend.validate_custom_shaders(&scene);
        #[cfg(test)]
        let result = check_code(&scene, backend);
        result
    })
}

/// Unit tests must not open a GPU device: there the parser alone decides.
#[cfg(test)]
fn check_code(scene: &Scene, _: Backend) -> Result<()> {
    scene.validate()?;
    for data in &scene.materials {
        if data.material.shader == supersolid_core::ShaderKind::Custom {
            let problems = supersolid_render::check_custom_wgsl(&data.material.custom_code);
            if let Some(problem) = problems.into_iter().find(|problem| problem.error) {
                anyhow::bail!("{}", problem.message);
            }
        }
    }
    Ok(())
}
