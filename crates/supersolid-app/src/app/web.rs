//! The Studio's browser-only behaviour: restoring the autosave when the page
//! opens, keeping it current while the user works, and reporting file
//! writes that fail in the status bar.
//!
//! The session is stored in IndexedDB (see `crate::platform`) about a second
//! after the last change, whatever caused it: edits, undo, camera moves,
//! agent tool calls. A camera move stores only the view. Reloading the page
//! restores the session in place of the startup scene, with the unsaved
//! mark it had. Session state (selection, viewport mode, undo history) is
//! not kept.
//!
//! A stored session is never written over before it has been restored or set
//! aside: it can be the only copy of the user's work. With two tabs open the
//! one edited last is stored, and the other's unsaved work is kept apart and
//! offered as a file once that tab is closed.
use super::Studio;
use super::autosave::{Activity, Pace, same_document};
use anyhow::Result;
use futures::channel::oneshot;
use gpui::{AsyncWindowContext, Context, PromptLevel, WeakEntity, Window};
use std::path::PathBuf;
use std::time::Duration;
use supersolid_core::Scene;

/// How often the Studio is checked for changes. A save waits for one quiet
/// interval, so dragging or orbiting does not store every step.
const AUTOSAVE_INTERVAL: Duration = Duration::from_millis(1000);

/// Reading the stored session is tried this often before the page goes on
/// without it, with this long between two tries.
const READ_TRIES: usize = 3;
const READ_RETRY: Duration = Duration::from_millis(300);

/// What one save has to write.
enum Snapshot {
    /// A document with nothing but the view in it.
    View(Vec<u8>),
    Document(Vec<u8>, Box<Scene>),
}

impl Studio {
    /// Restore the previous session's autosave, then keep saving. The
    /// returned receiver completes once the restore has been tried. Also
    /// show saves and exports that fail after the Studio handed them to the
    /// browser (see `platform::write_problems`) in the status bar.
    pub(crate) fn start_autosave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<()> {
        let problems = crate::platform::write_problems();
        cx.spawn(async move |this, cx| {
            while let Ok(problem) = problems.recv().await {
                let updated = this.update(cx, |s, cx| {
                    s.status = problem.message;
                    // The save counted as done when the browser took it.
                    if problem.lost.is_some() && problem.lost == s.path {
                        s.mark_edited();
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();
        let (restored, restore_tried) = oneshot::channel();
        cx.spawn_in(window, async move |this, cx| {
            // The scene in storage, to tell camera moves from edits. `None`
            // makes the next save write everything.
            let mut stored = None;
            let mut unread = None;
            for attempt in 0..READ_TRIES {
                if attempt > 0 {
                    cx.background_executor().timer(READ_RETRY).await;
                }
                match take_last_session(&this, cx).await {
                    Ok(session) => {
                        stored = session;
                        unread = None;
                        break;
                    }
                    Err(error) => unread = Some(error),
                }
            }
            let Ok(now) = this.update(cx, |s, cx| {
                if let Some(error) = &unread {
                    s.report_autosave_problem(unread_problem(error), cx);
                }
                s.autosave_activity()
            }) else {
                return;
            };
            let _ = restored.send(());
            if unread.is_none() {
                offer_replaced_session(&this, cx).await;
            }
            let mut pace = Pace::new(now);
            loop {
                cx.background_executor().timer(AUTOSAVE_INTERVAL).await;
                let Ok((now, editing)) = this.update(cx, |s, _| {
                    (s.autosave_activity(), s.unfinished_edit().is_some())
                }) else {
                    return;
                };
                if !pace.due(&now, editing) {
                    continue;
                }
                if unread.is_some() {
                    match take_last_session(&this, cx).await {
                        Ok(session) => {
                            stored = session;
                            unread = None;
                        }
                        Err(error) => {
                            pace.failed(now);
                            let problem = unread_problem(&error);
                            unread = Some(error);
                            let _ = this.update(cx, |s, cx| s.report_autosave_problem(problem, cx));
                        }
                    }
                    continue;
                }
                let Ok(snapshot) = this.update(cx, |s, _| s.autosave_snapshot(stored.as_mut()))
                else {
                    return;
                };
                let result = match snapshot {
                    Ok(Snapshot::View(view)) => {
                        let written =
                            crate::platform::autosave_store_view(&now.name, &view, now.unsaved)
                                .await;
                        if let Ok(false) = written {
                            // Another tab has stored its session since. That
                            // is newer work than this document, which has
                            // not changed. The next edit replaces it.
                            pace.stored(now);
                            continue;
                        }
                        written.map(|_| ())
                    }
                    Ok(Snapshot::Document(bytes, scene)) => {
                        let written =
                            crate::platform::autosave_store(&now.name, &bytes, now.unsaved).await;
                        stored = written.is_ok().then_some(*scene);
                        written
                    }
                    Err(error) => Err(error),
                };
                let _ = this.update(cx, |s, cx| match &result {
                    Ok(()) if s.autosave_problem.is_some() => {
                        s.autosave_problem = None;
                        cx.notify();
                    }
                    Ok(()) => {}
                    Err(error) => s.report_autosave_problem(
                        format!(
                            "Not saved in this browser: {error:#}. \
                             Supersolid tries again after your next change."
                        ),
                        cx,
                    ),
                });
                match result {
                    Ok(()) => pace.stored(now),
                    Err(_) => pace.failed(now),
                }
            }
        })
        .detach();
        restore_tried
    }

    fn autosave_activity(&self) -> Activity {
        Activity {
            redraws: self.generation,
            edits: (self.edits, self.history.version()),
            project: self.project_epoch,
            name: self.project_name.clone(),
            unsaved: self.dirty,
        }
    }

    /// Encode what has changed since `stored` was written.
    fn autosave_snapshot(&self, stored: Option<&mut Scene>) -> Result<Snapshot> {
        if let Some(stored) = stored
            && same_document(stored, &self.scene)
        {
            stored.camera = self.scene.camera;
            let mut view = Scene::empty();
            view.camera = self.scene.camera;
            return Ok(Snapshot::View(view.to_bytes()?));
        }
        let bytes = self.scene.to_bytes()?;
        let mut scene = self.scene.clone();
        scene.clear_modifier_caches();
        Ok(Snapshot::Document(bytes, Box::new(scene)))
    }

    /// Say that this page's work is not being kept. The title bar repeats it
    /// until a save succeeds, since the next command replaces the status.
    fn report_autosave_problem(&mut self, problem: String, cx: &mut Context<Self>) {
        web_sys::console::warn_1(&problem.as_str().into());
        self.status = problem.clone();
        self.autosave_problem = Some(problem);
        cx.notify();
    }

    /// Offer a stored session that is not on screen as a file.
    fn offer_session(
        &mut self,
        title: &str,
        detail: &str,
        file: PathBuf,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt_open = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            title,
            Some(detail),
            &["Not now", "Download a copy"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let download = answer.await.ok() == Some(1);
            let _ = this.update(cx, |s, cx| {
                s.prompt_open = false;
                if download {
                    s.status = match crate::platform::write_file(&file, &bytes) {
                        Ok(()) => format!("Downloaded {}", file.display()),
                        Err(error) => format!("Could not download the session: {error:#}"),
                    };
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn unread_problem(error: &anyhow::Error) -> String {
    format!(
        "Not saved in this browser: your last session could not be read ({error:#}), and \
         saving now would replace it. Reload the page to try again."
    )
}

/// Offer unsaved work from a tab that is closed, when another tab has stored
/// its own session over it. Only one is restored, and that is the other one.
async fn offer_replaced_session(this: &WeakEntity<Studio>, cx: &mut AsyncWindowContext) {
    // One question at a time: the next page that opens asks this one.
    if this.update(cx, |s, _| s.prompt_open).unwrap_or(true) {
        return;
    }
    let session = match crate::platform::autosave_take_replaced().await {
        Ok(Some(session)) => session,
        Ok(None) => return,
        Err(error) => {
            let message = format!("Supersolid could not look for work from other tabs: {error:#}");
            web_sys::console::warn_1(&message.into());
            return;
        }
    };
    let detail = format!(
        "This browser restores the tab that changed last. “{}” was open in another one and has \
         changes that no file has.\n\nDownload a copy to keep them.",
        session.name
    );
    let file = PathBuf::from(format!("{} (other tab).supersolid", session.name));
    let _ = this.update_in(cx, |s, window, cx| {
        let title = "There is unsaved work from another tab";
        s.offer_session(title, &detail, file, session.bytes, window, cx);
    });
}

/// Put the stored session on screen and return its scene. One that does not
/// open, or that comes too late because the user has started something else,
/// is copied aside and offered as a download. After an error nothing may be
/// stored: the session is still there, unread.
async fn take_last_session(
    this: &WeakEntity<Studio>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Scene>> {
    let Some(session) = crate::platform::autosave_load().await? else {
        return Ok(None);
    };
    let name = session.name;
    let reason = match Scene::from_bytes_with_notes(&session.bytes) {
        Ok((mut scene, notes)) => {
            if let Some(view) = session.view
                && let Ok(view) = Scene::from_bytes(&view)
            {
                scene.camera = view.camera;
            }
            let restored = this.update(cx, |s, cx| {
                s.is_untouched().then(|| {
                    let stored = scene.clone();
                    s.adopt_restored_scene(scene, &name, &notes, session.unsaved, cx);
                    s.autosave_problem = None;
                    stored
                })
            })?;
            if restored.is_some() {
                return Ok(restored);
            }
            "It was read only after you had started new work.".to_owned()
        }
        Err(error) => format!("{error:#}"),
    };
    crate::platform::autosave_set_aside().await?;
    let title = "Your last session was not restored";
    let detail = format!(
        "{reason}\n\nDownload a copy to keep that work. If this page cannot open the file, a \
         newer version of Supersolid may."
    );
    let file = PathBuf::from(format!("{name} (last session).supersolid"));
    this.update_in(cx, |s, window, cx| {
        s.status = format!("{title}: {reason}");
        s.offer_session(title, &detail, file, session.bytes, window, cx)
    })?;
    Ok(None)
}
