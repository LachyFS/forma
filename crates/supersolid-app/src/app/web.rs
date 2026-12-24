//! The Studio's browser-only behaviour: restoring the autosave when the page
//! opens, keeping it current while the user works, and reporting file
//! writes that fail in the status bar.
//!
//! The scene is stored in IndexedDB (see `crate::platform`) about a second
//! after the last change, whatever caused it: edits, undo, camera moves,
//! agent tool calls. Reloading the page restores it in place of the startup
//! scene. Session state (selection, viewport mode, undo history) is not kept.
use super::Studio;
use futures::channel::oneshot;
use gpui::Context;
use std::time::Duration;
use supersolid_core::Scene;

/// How often the Studio is checked for changes. A save waits for one quiet
/// interval, so dragging or orbiting does not serialize every step.
const AUTOSAVE_INTERVAL: Duration = Duration::from_millis(1000);

impl Studio {
    /// Restore the previous session's autosave, then keep saving. The
    /// returned receiver completes once the restore has been tried. Also
    /// show saves and exports that fail after the Studio handed them to the
    /// browser (see `platform::write_problems`) in the status bar.
    pub(crate) fn start_autosave(&mut self, cx: &mut Context<Self>) -> oneshot::Receiver<()> {
        let problems = crate::platform::write_problems();
        cx.spawn(async move |this, cx| {
            while let Ok(problem) = problems.recv().await {
                let updated = this.update(cx, |s, cx| {
                    s.status = problem;
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();
        let (restored, restore_tried) = oneshot::channel();
        cx.spawn(async move |this, cx| {
            match crate::platform::autosave_load().await {
                Ok(Some((name, bytes))) => match Scene::from_bytes_with_notes(&bytes) {
                    Ok((scene, notes)) => {
                        let _ = this.update(cx, |s, cx| {
                            s.adopt_restored_scene(scene, &name, &notes, cx);
                        });
                    }
                    Err(error) => {
                        let _ = this.update(cx, |s, cx| {
                            s.status = format!("The autosave could not be restored: {error:#}");
                            cx.notify();
                        });
                    }
                },
                Ok(None) => {}
                Err(error) => web_sys::console::warn_1(
                    &format!("Supersolid could not read its autosave: {error:#}").into(),
                ),
            }
            let _ = restored.send(());
            // The generation counts every change that redraws. Save when it
            // has stopped moving and differs from what was saved.
            let Ok(mut saved) = this.update(cx, |s, _| s.generation) else {
                return;
            };
            let mut seen = saved;
            loop {
                cx.background_executor().timer(AUTOSAVE_INTERVAL).await;
                let Ok(current) = this.update(cx, |s, _| s.generation) else {
                    return;
                };
                if current != seen {
                    seen = current;
                    continue;
                }
                if current == saved {
                    continue;
                }
                let Ok(snapshot) =
                    this.update(cx, |s, _| (s.project_name.clone(), s.scene.to_bytes()))
                else {
                    return;
                };
                match snapshot {
                    (name, Ok(bytes)) => {
                        if let Err(error) = crate::platform::autosave_store(&name, &bytes).await {
                            let message = format!("Could not autosave: {error:#}");
                            web_sys::console::warn_1(&message.as_str().into());
                            let _ = this.update(cx, |s, cx| {
                                s.status = message;
                                cx.notify();
                            });
                        }
                    }
                    // An invalid scene is never saved; the next valid one is.
                    (_, Err(_)) => {}
                }
                saved = current;
            }
        })
        .detach();
        restore_tried
    }
}
