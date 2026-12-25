//! Native implementations: exactly what the Studio called before the browser
//! build existed.
use anyhow::Result;
use futures::channel::oneshot;
use gpui::{App, PathPromptOptions, Task};
use std::path::{Path, PathBuf};
use supersolid_core::Scene;
use supersolid_render::Backend;

pub(crate) use std::time::Instant;

/// The native smoke harness changes a few startup defaults, and so do a driven
/// run and unit tests: none of them looks for updates.
pub(crate) fn smoke_session() -> bool {
    cfg!(test) || std::env::args().any(|arg| arg == "--smoke-test" || arg == "--drive")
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

pub(crate) fn file_exists(path: &Path) -> bool {
    path.exists()
}

pub(crate) fn file_len(path: &Path) -> std::io::Result<u64> {
    Ok(std::fs::metadata(path)?.len())
}

pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    supersolid_core::atomic_write(path, bytes)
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

#[cfg(all(test, unix))]
mod tests {
    use super::write_file;
    use std::io::Read as _;

    #[test]
    fn writing_replaces_the_old_file_only_once_the_new_one_is_complete() {
        let folder = std::env::temp_dir().join(format!("supersolid-write-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("part.step");
        write_file(&path, b"first").unwrap();
        // The old file must never be truncated: whoever has it open, like
        // whoever finds it after a failed write, still reads all of it.
        let mut old = std::fs::File::open(&path).unwrap();
        write_file(&path, b"second").unwrap();
        let mut text = String::new();
        old.read_to_string(&mut text).unwrap();
        assert_eq!(text, "first");
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        // No temporary file stays behind.
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
