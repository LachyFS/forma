use super::*;
use crate::updater::State;

impl Studio {
    pub(super) fn execute_update(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            Command::CheckForUpdates => {
                self.updates.open = true;
                self.updates.check(true);
            }
            Command::ToggleUpdates => self.updates.open = !self.updates.open,
            Command::DownloadUpdate => self.updates.download(),
            Command::SkipUpdate => self.updates.skip(),
            Command::ToggleUpdateChecks => {
                self.updates.preferences.automatic_checks =
                    !self.updates.preferences.automatic_checks;
                self.updates.save_preferences();
            }
            Command::ToggleUpdateDownloads => {
                self.updates.preferences.automatic_downloads =
                    !self.updates.preferences.automatic_downloads;
                self.updates.save_preferences();
                // The update already on offer counts too.
                if self.updates.preferences.automatic_downloads {
                    self.updates.download();
                }
            }
            Command::RestartUpdate => self.request_update_restart(window, cx),
            _ => unreachable!(),
        }
        if self.updates.open {
            self.navigation = None;
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn update_busy(&self) -> bool {
        self.saving
            || self.loading
            || self.exporting
            || self.exporting_obj
            || self.exporting_stl
            || self.exporting_gltf
            || self.cad.exporting()
            || self.texture_loading
            || self.preview_loading
            || self.shader_compiling
    }

    /// Say so when installing would close other open copies.
    fn update_needs_other_copies_closed(&mut self) -> bool {
        let blocked = crate::updater::other_copies_running();
        if blocked {
            self.status = "Save your work in the other Supersolid windows and close them, \
                           then restart to update"
                .into();
        }
        blocked
    }

    fn request_update_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.updates.state, State::Ready(_)) || self.prompt_open {
            return;
        }
        if self.update_busy() {
            self.status = "Finish the current save, import or export before restarting".into();
            return;
        }
        if self.transform_drag.is_some() || self.code_draft_pending(cx) {
            self.status = "Finish the current edit before restarting".into();
            return;
        }
        if self.update_needs_other_copies_closed() {
            return;
        }
        if self.active_field.is_some() {
            self.commit_field(cx);
            if self.active_field.is_some() {
                return;
            }
        }
        if !self.dirty {
            self.begin_update_install(cx);
            return;
        }
        self.prompt_open = true;
        let original = (self.project_epoch, self.generation);
        let answer = window.prompt(
            PromptLevel::Warning,
            "Restart Supersolid to update?",
            Some("Save this project before restarting to keep your work."),
            &["Cancel", "Save and restart", "Discard and restart"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let choice = answer.await.ok();
            let _ = this.update(cx, |s, cx| {
                s.prompt_open = false;
                if original != (s.project_epoch, s.generation) || s.update_busy() {
                    s.status =
                        "Project changed while confirming. Restart the update when ready.".into();
                    cx.notify();
                    return;
                }
                match choice {
                    Some(1) => s.save_for_update(cx),
                    Some(2) => s.begin_update_install(cx),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_for_update(&mut self, cx: &mut Context<Self>) {
        self.updates.restart_pending = true;
        if let Some(path) = self.path.clone() {
            self.save_to(path, cx);
            return;
        }
        let directory = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let receiver = cx.prompt_for_new_path(
            &directory,
            Some(&format!("{}.{PROJECT_EXTENSION}", self.project_name)),
        );
        let window = self.window_handle;
        let original = (self.project_epoch, self.generation);
        cx.spawn(async move |this, cx| {
            let chosen = receiver.await.ok().and_then(Result::ok).flatten();
            let path = confirm_project_path(chosen, window, cx).await;
            let _ = this.update(cx, |s, cx| {
                match path {
                    Some(path)
                        if original == (s.project_epoch, s.generation) && !s.update_busy() =>
                    {
                        s.save_to(path, cx);
                    }
                    _ => {
                        s.updates.restart_pending = false;
                        s.status = "Update restart cancelled".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn finish_update_save(
        &mut self,
        saved: bool,
        original: (u64, u64),
        cx: &mut Context<Self>,
    ) {
        if crate::updater::may_restart(
            saved,
            self.dirty,
            self.update_busy(),
            original,
            (self.project_epoch, self.generation),
        ) {
            self.begin_update_install(cx);
        } else {
            self.updates.restart_pending = false;
            if saved {
                self.status =
                    "Project changed or another operation started. Update restart cancelled."
                        .into();
            }
        }
    }

    fn begin_update_install(&mut self, cx: &mut Context<Self>) {
        // A background check that was already running can find a newer release
        // while the user answers or the project is being saved.
        if matches!(self.updates.state, State::Downloading(_)) {
            self.updates.restart_pending = false;
            self.status = "A newer update is downloading. Restart when it is ready.".into();
            return;
        }
        // Another copy may have opened while the project was being saved.
        if self.update_needs_other_copies_closed() {
            self.updates.restart_pending = false;
            return;
        }
        let mut args = vec!["--renderer".into(), self.renderer_backend.to_string()];
        if let Some(path) = &self.path {
            let path = match project_argument(path) {
                Ok(path) => path,
                Err(error) => {
                    self.updates.restart_pending = false;
                    self.status = format!("Could not prepare restart: {error:#}");
                    return;
                }
            };
            args.extend(["--open".into(), path]);
        }
        self.updates.restart_pending = true;
        self.updates.install(args);
        cx.notify();
    }
}

/// The extension projects are saved with.
pub(super) const PROJECT_EXTENSION: &str = "supersolid";

/// Whether the name marks a project file: today's extension, or one of the
/// app's earlier names (see `Scene::from_bytes`).
pub(super) fn is_project_extension(extension: &str) -> bool {
    [PROJECT_EXTENSION, "forma", "mallow"]
        .iter()
        .any(|known| known.eq_ignore_ascii_case(extension))
}

/// The file to save a project in when the save dialog returned `chosen`, or
/// `None` when nothing is to be written. The dialog has asked about replacing
/// the name it returned. With the extension added that can be another file,
/// so this asks about that one.
pub(super) async fn confirm_project_path(
    chosen: Option<PathBuf>,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Option<PathBuf> {
    let chosen = chosen?;
    let path = project_path(chosen.clone());
    if path == chosen || !path.exists() {
        return Some(path);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let answer = window
        .update(cx, |_, window, cx| {
            window.prompt(
                PromptLevel::Warning,
                &format!("Replace {name}?"),
                Some(
                    "A file with this name is already in that folder. \
                     Replacing it cannot be undone.",
                ),
                &["Cancel", "Replace"],
                cx,
            )
        })
        .ok()?;
    (answer.await.ok() == Some(1)).then_some(path)
}

/// The file to save a project in when the user chose `path`. The extension is
/// added to the whole name, since "bracket v1.2" does not end in one.
fn project_path(path: PathBuf) -> PathBuf {
    // The browser's picker names a file it has already opened for writing.
    if cfg!(target_family = "wasm")
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(is_project_extension)
    {
        return path;
    }
    let mut name = path.into_os_string();
    name.push(".");
    name.push(PROJECT_EXTENSION);
    name.into()
}

fn project_argument(path: &std::path::Path) -> Result<String> {
    // Native helpers relaunch from the installation directory, not the editor's
    // original working directory. This also preserves CLI-opened relative paths.
    let path = std::path::absolute(path)?;
    path.into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("Save to a Unicode project path before restarting"))
}

#[cfg(test)]
mod tests {
    use super::{is_project_extension, project_argument, project_path};
    use crate::app::{Command, Studio};
    use crate::testing::TestStudio;
    use crate::updater::State;
    use gpui::{TestAppContext, WindowHandle, px, size};
    use std::path::{Path, PathBuf};
    use supersolid_core::Scene;

    /// A Studio whose dialogs the test answers, and a folder with a file in
    /// it that a project called "bracket v1.2" would be written to.
    fn studio_beside_a_file(
        name: &str,
        cx: &mut TestAppContext,
    ) -> (WindowHandle<Studio>, PathBuf, PathBuf) {
        let folder = std::env::temp_dir().join(format!("supersolid-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let there = folder.join("bracket v1.2.supersolid");
        std::fs::write(&there, "work").unwrap();
        // The render thread reports from outside the test's event loop.
        cx.executor().allow_parking();
        let window = cx.open_window(size(px(1512.), px(960.)), |window, cx| {
            // No native build has the browser's backend, so the render thread
            // gives up before it touches a GPU.
            Studio::new(supersolid_render::Backend::WebGpu, None, window, cx)
        });
        while window
            .update(cx, |s, _, _| s.render_error.is_none())
            .unwrap()
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
            cx.run_until_parked();
        }
        (window, folder.join("bracket v1.2"), there)
    }

    /// Choose `path` in the open save dialog, then answer the question about
    /// the file that is there already.
    fn save_as(path: &Path, answer: &str, cx: &mut TestAppContext) {
        cx.simulate_new_path_selection(|_| Some(path.into()));
        cx.run_until_parked();
        let (question, _) = cx.pending_prompt().expect("replaced a file without asking");
        assert_eq!(question, "Replace bracket v1.2.supersolid?");
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn save_as_asks_before_it_replaces_a_file_the_dialog_did_not_name(cx: &mut TestAppContext) {
        let (window, chosen, there) = studio_beside_a_file("save-as", cx);
        for (answer, replaced) in [("Cancel", false), ("Replace", true)] {
            let _ = window.update(cx, |s, w, cx| s.execute(Command::SaveAs, w, cx));
            save_as(&chosen, answer, cx);
            assert_eq!(Scene::load(&there).is_ok(), replaced, "{answer}");
            let path = window.update(cx, |s, _, _| s.path.clone()).unwrap();
            assert_eq!(path, replaced.then(|| there.clone()));
        }
        assert!(!chosen.exists());
        // The dialog itself has asked about a name it returns in full.
        let _ = window.update(cx, |s, w, cx| s.execute(Command::SaveAs, w, cx));
        cx.simulate_new_path_selection(|_| Some(there.clone()));
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        std::fs::remove_dir_all(there.parent().unwrap()).unwrap();
    }

    #[gpui::test]
    fn save_and_restart_asks_before_it_replaces_a_file(cx: &mut TestAppContext) {
        let (window, chosen, there) = studio_beside_a_file("save-restart", cx);
        for (answer, replaced) in [("Cancel", false), ("Replace", true)] {
            let _ = window.update(cx, |s, w, cx| {
                s.dirty = true;
                s.updates.state = State::Ready("9.0.0".into());
                s.execute(Command::RestartUpdate, w, cx);
            });
            cx.simulate_prompt_answer("Save and restart");
            cx.run_until_parked();
            save_as(&chosen, answer, cx);
            assert_eq!(Scene::load(&there).is_ok(), replaced, "{answer}");
            let _ = window.update(cx, |s, _, _| {
                assert_eq!(s.dirty, !replaced);
                // The update was not installed: this copy has no installer.
                assert_eq!(matches!(s.updates.state, State::Failed(_)), replaced);
                assert!(!s.updates.restart_pending, "the editor stays locked");
            });
        }
        std::fs::remove_dir_all(there.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_restart_does_not_wait_for_a_newer_update_to_download() {
        let mut studio = TestStudio::open(Scene::empty());
        studio.update(|s, _, cx| {
            s.updates.state = State::Downloading(5);
            s.updates.restart_pending = true;
            s.finish_update_save(true, (s.project_epoch, s.generation), cx);
            assert!(!s.updates.restart_pending, "the editor stays locked");
            assert!(matches!(s.updates.state, State::Downloading(5)));
            assert!(s.status.contains("downloading"), "{}", s.status);
        });
    }

    #[test]
    fn saved_projects_always_have_an_extension_the_app_opens() {
        for (typed, saved) in [
            ("/work/bracket", "/work/bracket.supersolid"),
            ("/work/bracket v1.2", "/work/bracket v1.2.supersolid"),
            ("/work/bracket.supersolid", "/work/bracket.supersolid"),
            ("/work/bracket.SUPERSOLID", "/work/bracket.SUPERSOLID"),
            ("/work/old.forma", "/work/old.forma"),
            ("/work/old.mallow", "/work/old.mallow"),
        ] {
            let path = project_path(typed.into());
            assert_eq!(path, Path::new(saved));
            assert!(is_project_extension(
                path.extension().unwrap().to_str().unwrap()
            ));
        }
    }

    #[test]
    fn restart_preserves_relative_paths_and_spaces_across_working_directories() {
        let expected = std::env::current_dir()
            .unwrap()
            .join("project with spaces.supersolid");
        assert_eq!(
            project_argument(std::path::Path::new("project with spaces.supersolid")).unwrap(),
            expected.to_str().unwrap()
        );
        assert_eq!(
            project_argument(&expected).unwrap(),
            expected.to_str().unwrap()
        );
    }
}
