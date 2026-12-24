//! The project's life cycle: what counts as unsaved work, asking before it
//! goes, ending the tools before another document takes this one's place,
//! and landing an import in the scene as it is by then.
use super::*;

/// What waits for the running save.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum AfterSave {
    Close,
    Run(Command),
}

/// A save asked for while another one runs.
pub(super) enum NextSave {
    /// Save: into the file of the save before it. A running Save As makes
    /// that the project's file, so the one before must not be written again.
    SameFile,
    /// Save As.
    To(PathBuf),
}

/// What an import's copy of the scene held before the import.
pub(super) struct ImportBase {
    next_id: u64,
    camera: supersolid_core::Camera,
    frame_end: i32,
}

impl ImportBase {
    pub(super) fn of(scene: &Scene) -> Self {
        Self {
            next_id: scene.next_id,
            camera: scene.camera,
            frame_end: scene.animation.frame_end,
        }
    }
}

impl Studio {
    /// Note a change to the document. Every edit goes through here, so work
    /// that takes time (a save, an open) can tell a changed document from
    /// one that was only redrawn.
    pub(crate) fn mark_edited(&mut self) {
        self.dirty = true;
        self.edits += 1;
    }

    /// Whether an export is running. Quitting would end it with no file.
    pub(super) fn exports_running(&self) -> bool {
        self.exporting
            || self.exporting_obj
            || self.exporting_stl
            || self.exporting_gltf
            || self.cad.exporting()
    }

    /// Whether replacing the document now could lose something: edits, code
    /// typed in the Code tab, or a save that may still fail.
    fn holds_unsaved_work(&self, cx: &App) -> bool {
        self.dirty || self.saving || self.holds_earlier_scene() || self.has_unapplied_code(cx)
    }

    /// What closing or replacing the project would throw away, for a prompt.
    fn unsaved_work(&self, cx: &App) -> Vec<&'static str> {
        let mut lost = Vec::new();
        if self.saving {
            lost.push("The project is still being saved.");
        } else if self.dirty || self.holds_earlier_scene() {
            // A move or a tool that still runs has not marked its edit yet.
            lost.push("This project has unsaved changes. Save it first to keep your work.");
        }
        // Saving does not keep this: it is not part of the project yet.
        if self.has_unapplied_code(cx) {
            lost.push(
                "The Code tab has shader code that is not applied. Apply it, then save, to keep it.",
            );
        }
        lost
    }

    /// Whether the window may close now. When something would be lost, this
    /// asks, or waits for the running save, and closes the window later.
    pub(crate) fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.updates.restart_pending || self.prompt_open {
            return false;
        }
        // A typed value is work too: it becomes an edit, which then asks.
        self.close_field(cx);
        if self.saving && self.after_save.is_none() {
            self.after_save = Some(AfterSave::Close);
            self.status = "Closing when the project is saved…".into();
            cx.notify();
            return false;
        }
        let mut lost = self.unsaved_work(cx);
        let go_ahead = if self.saving {
            "Quit without waiting"
        } else if lost.is_empty() {
            "Stop export and quit"
        } else {
            "Discard changes"
        };
        if self.exports_running() {
            lost.push("An export is still running. Quitting stops it before the file is written.");
        }
        if lost.is_empty() {
            return true;
        }
        self.prompt_open = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            "Close this project?",
            Some(&lost.join("\n\n")),
            &["Cancel", go_ahead],
            cx,
        );
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let discard = answer.await.ok() == Some(1);
            let _ = this.update(cx, |s, cx| {
                s.prompt_open = false;
                if !discard && s.after_save == Some(AfterSave::Close) {
                    // The window would still close once the save is done.
                    s.after_save = None;
                    s.status = "Saving project…".into();
                    cx.notify();
                }
            });
            if discard {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
        false
    }

    /// New and Open: ask before they replace work that is not saved. Returns
    /// whether the command may run now.
    pub(super) fn may_replace_project(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.holds_unsaved_work(cx) {
            return true;
        }
        if self.prompt_open {
            return false;
        }
        if self.saving {
            self.after_save = Some(AfterSave::Run(command));
            self.status = "Waiting for the project to be saved…".into();
            return false;
        }
        self.prompt_open = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            "Replace this project?",
            Some(&self.unsaved_work(cx).join("\n\n")),
            &["Cancel", "Discard changes"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let discard = answer.await.ok() == Some(1);
            let _ = this.update(cx, |s, cx| {
                s.prompt_open = false;
                if discard {
                    if command == Command::New {
                        s.new_scene(cx);
                    } else {
                        s.choose_open(false, cx);
                    }
                }
            });
        })
        .detach();
        false
    }

    /// Save while a save runs. The last save that waits writes the scene as
    /// it is by then, so one is enough.
    pub(super) fn save_again(&mut self) {
        if self.save_next.is_empty() {
            self.save_next.push_back(NextSave::SameFile);
        }
    }

    /// Start the save that waited for the one that wrote `file`, if any.
    pub(super) fn run_next_save(&mut self, file: Option<PathBuf>, cx: &mut Context<Self>) -> bool {
        let path = match self.save_next.pop_front() {
            None => return false,
            Some(NextSave::SameFile) => file,
            Some(NextSave::To(path)) => Some(path),
        };
        match path {
            Some(path) => self.save_to(path, cx),
            None => self.choose_save(Command::SaveAs, cx),
        }
        true
    }

    /// Carry out what waited for a save that has succeeded. Edits made while
    /// it ran are asked about as always.
    pub(super) fn resume_after_save(
        &mut self,
        action: AfterSave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            AfterSave::Close => {
                if self.should_close(window, cx) {
                    window.remove_window();
                }
            }
            AfterSave::Run(command) => self.execute(command, window, cx),
        }
    }

    /// Whether a file chosen in a dialog may still be used. The dialogs leave
    /// the window live, so the project they were opened for can be gone.
    pub(super) fn accepts_document_result(&self, epoch: u64) -> bool {
        !self.updates.restart_pending && self.project_epoch == epoch
    }

    /// [`accepts_document_result`](Self::accepts_document_result), telling
    /// the user when the answer is no: a file they chose never just vanishes.
    pub(crate) fn accepts_choice(&mut self, epoch: u64, what: &str) -> bool {
        if self.accepts_document_result(epoch) {
            return true;
        }
        self.status = if self.updates.restart_pending {
            format!("{what} cancelled · Supersolid is restarting")
        } else {
            format!("{what} cancelled · Another project is open now")
        };
        false
    }

    /// Finish what is being dragged or typed, so a file never holds a state
    /// between two edits. What cannot be finished is put back.
    pub(super) fn settle_live_edits(&mut self, cx: &mut Context<Self>) {
        self.close_field(cx);
        self.finish_transform(false, cx);
        self.finish_transform(true, cx);
        self.finish_panel_drag(cx);
        self.finish_dock_drag(cx);
        self.finish_width_drag(false, cx);
        self.cancel_model_tool(cx);
        self.feature_drag_cancel(cx);
        if self.is_sculpting() {
            self.finish_sculpt_stroke(cx);
        }
    }

    /// End every tool, mode and drag. They hold objects, meshes and undo
    /// states of this document by id, and ids are small numbers that the
    /// next document uses again.
    pub(crate) fn leave_all_modes(&mut self, cx: &mut Context<Self>) {
        self.active_field = None;
        self.finish_transform(true, cx);
        self.finish_panel_drag(cx);
        self.finish_width_drag(true, cx);
        self.feature_drag_cancel(cx);
        self.cancel_cad_tool(cx);
        self.cancel_model_tool(cx);
        if self.is_sculpting() {
            self.exit_sculpt(cx);
        }
        self.abandon_draw();
        self.stop_playback();
        self.box_select = None;
        self.navigation = None;
        self.model.menu = None;
        self.model.last = None;
        self.model.pending = None;
        self.model.uv.drag = None;
        self.edit_mode = EditMode::Object;
        self.clear_components();
    }

    /// Put `scene` in this document's place. The caller sets the history, the
    /// selection and the project's name.
    pub(super) fn replace_document(&mut self, scene: Scene, cx: &mut Context<Self>) {
        self.leave_all_modes(cx);
        self.project_epoch += 1;
        self.reset_cad_tools();
        self.cad.forget_document();
        self.panels.timeline.forget_document();
        self.panels.props.color.forget_document();
        self.panels.props.slots.forget_document();
        self.anim.forget_document();
        self.forget_material_drafts(cx);
        self.scene = scene;
        self.save_next.clear();
        self.edit_views.clear();
        self.restore_render_preferences();
        self.objects_selected.clear();
    }

    /// Open a project dropped on the window. Unlike a command, a drop has not
    /// ended the running tool, and an unsaved project is not asked about.
    pub(super) fn open_dropped_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.close_field(cx);
        if !self.dirty && !self.saving && !self.has_unapplied_code(cx) {
            // Leaving Draw removes a sketch that is still empty: an edit.
            self.finish_draw(cx);
            self.leave_all_modes(cx);
        }
        self.status = if self.saving {
            "Wait for the save to finish, then drop the project again"
        } else if self.dirty {
            "Save or discard your changes, then drop the project again"
        } else if self.has_unapplied_code(cx) {
            "Apply or undo the shader code in the Code tab, then drop the project again"
        } else {
            return self.open_from(path, false, cx);
        }
        .into();
        cx.notify();
    }

    /// Move one step through the undo history. The view stays where the user
    /// has it, though it is saved with the scene. A step that set the view
    /// itself takes it back unless the user has moved it since.
    pub(crate) fn step_history(&mut self, redo: bool) -> Option<supersolid_core::Restored> {
        let view = self.scene.camera;
        let restored = if redo {
            self.history.redo_step(&mut self.scene)
        } else {
            self.history.undo_step(&mut self.scene)
        }?;
        let restored_view = self.scene.camera;
        let set_view = self.edit_views.iter().any(|[from, to]| {
            let (from, to) = if redo { (from, to) } else { (to, from) };
            *from == view && *to == restored_view
        });
        if !set_view {
            self.scene.camera = view;
        }
        Some(restored)
    }

    /// What tells whether a step left the edited mesh with the same faces,
    /// so that the selected ones are still those the user chose. `None` with
    /// nothing selected, and for a part, whose faces the kernel makes anew.
    fn edited_faces(&self) -> Option<(u64, usize, u64)> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        if self.components.is_empty() && self.selected_element().is_none() {
            return None;
        }
        let object = self.scene.object(self.selected?)?;
        if object.is_part() {
            return None;
        }
        let mesh = self.selected_object()?.mesh;
        let mut faces = DefaultHasher::new();
        mesh.faces.hash(&mut faces);
        Some((object.id, mesh.positions.len(), faces.finish()))
    }

    pub(super) fn undo_or_redo(&mut self, redo: bool, cx: &mut Context<Self>) {
        let is_part = |s: &Self| {
            let object = s.selected.and_then(|id| s.scene.object(id));
            object.map(|object| object.is_part())
        };
        let kind = is_part(self);
        let faces = self.edited_faces();
        let before: BTreeSet<u64> = self.scene.objects.iter().map(|o| o.id).collect();
        if self.step_history(redo).is_none() {
            self.status = if redo {
                "Nothing to redo"
            } else {
                "Nothing to undo"
            }
            .into();
            return;
        }
        self.restore_render_preferences();
        if faces.is_none() || self.edited_faces() != faces {
            self.clear_components();
        }
        if self.edit_mode.is_component() && is_part(self) != kind {
            // What was being edited is gone, or no longer the kind of thing
            // these tools edit.
            self.edit_mode = EditMode::Object;
            self.cad_tool.edit = Default::default();
        }
        if self.edit_mode == EditMode::Object && !self.is_drawing() {
            // Objects this step brought back are what the user is about to
            // work on. Otherwise keep what is left of the selection, never
            // falling back to an object nobody chose.
            let returned: BTreeSet<u64> = self
                .scene
                .objects
                .iter()
                .map(|object| object.id)
                .filter(|id| !before.contains(id))
                .collect();
            let kept = self.listed_ids();
            let active = self.selected;
            if !returned.is_empty() {
                self.select_objects(returned, None);
            } else if active.is_some_and(|id| !kept.contains(&id)) {
                self.select_objects(kept, None);
            } else {
                self.objects_selected = kept;
            }
        } else {
            self.selected = self.selected.filter(|id| self.scene.object(*id).is_some());
            self.objects_selected.clear();
        }
        self.mark_edited();
        self.status = if redo { "Redone" } else { "Undone" }.into();
        self.invalidate(true, cx);
    }

    /// Whether something in progress would put back, or record for undo, the
    /// whole scene as it was when it began. An import waits for it to end.
    pub(crate) fn holds_earlier_scene(&self) -> bool {
        self.transform_drag.is_some()
            || self.panels.dragging()
            || self.model.modifiers.width_drag.is_some()
            || self.model.tool.is_some()
            || self.model.uv.drag.is_some()
            || self.cad_tool.feature.drag.is_some()
            || self.panels.timeline.marker.is_some()
            || self.anim.dock.holds_earlier_scene()
    }

    /// Whether the user is working on what is selected: typing a value for
    /// it, or in a mode or tool that edits it. Objects that arrive meanwhile
    /// must not take the selection, or the work would go into them.
    pub(crate) fn selection_in_use(&self) -> bool {
        self.active_field.is_some()
            || self.edit_mode.is_component()
            || self.is_sculpting()
            || self.is_drawing()
            || self.cad_tool_active()
    }

    /// Add what an import brought in to the scene, as one undo step. `None`
    /// when the scene handed out ids meanwhile: the import's would collide,
    /// so it has to run again on the scene as it is now.
    pub(super) fn land_import(
        &mut self,
        base: &ImportBase,
        imported: Scene,
        selected: Vec<u64>,
        cx: &mut Context<Self>,
    ) -> Option<anyhow::Result<()>> {
        if self.scene.next_id != base.next_id {
            return None;
        }
        let before = self.scene.clone();
        let camera = imported.camera;
        merge_import(&mut self.scene, base, imported);
        // Limits count the whole scene, which may have grown meanwhile.
        if let Err(error) = self.scene.validate() {
            self.scene = before;
            return Some(Err(error));
        }
        self.history.checkpoint_owned(before);
        self.mark_edited();
        // Someone working meanwhile keeps their selection and their view.
        if !self.selection_in_use() {
            self.reset_cad_tools();
            self.navigation = None;
            let active = selected.first().copied();
            self.select_objects(selected.into_iter().collect(), active);
            if self.scene.camera == base.camera && camera != base.camera {
                self.edit_views.push([base.camera, camera]);
                self.scene.camera = camera;
            }
        }
        self.invalidate(true, cx);
        Some(Ok(()))
    }
}

/// Move what an import appended to its copy of the scene into `scene`. New
/// data has ids from `base.next_id` up; the rest stays as it is here.
fn merge_import(scene: &mut Scene, base: &ImportBase, imported: Scene) {
    let new = |id: u64| id >= base.next_id;
    scene
        .meshes
        .extend(imported.meshes.into_iter().filter(|data| new(data.id)));
    scene
        .materials
        .extend(imported.materials.into_iter().filter(|data| new(data.id)));
    scene
        .parts
        .extend(imported.parts.into_iter().filter(|data| new(data.id)));
    scene
        .collections
        .extend(imported.collections.into_iter().filter(|c| new(c.id)));
    scene
        .objects
        .extend(imported.objects.into_iter().filter(|o| new(o.id)));
    let playhead = scene.animation.frame;
    let actions = imported.animation.actions;
    scene
        .animation
        .actions
        .extend(actions.into_iter().filter(|action| new(action.object)));
    // An animation that plays past the end of the range moved the end.
    if imported.animation.frame_end > base.frame_end {
        let end = &mut scene.animation.frame_end;
        *end = imported.animation.frame_end.max(*end);
    }
    scene.next_id = imported.next_id;
    if playhead != imported.animation.frame {
        supersolid_core::animation::apply(scene);
    }
}

/// Whether `path` already says what kind of file it is. A project named
/// "bracket v1.2" does not, though it ends in what looks like an extension:
/// saved like that, the app would not open it again.
fn has_extension(path: &std::path::Path, extension: &str) -> bool {
    let named = extension_of(path);
    if extension == "supersolid" {
        is_project(&named)
    } else {
        !named.is_empty()
    }
}

/// The file a save dialog's answer means; `None` when nothing is to be
/// written. The dialog confirms replacing the name it returned. When that
/// name had no extension, adding it can name another file the dialog never
/// asked about, so this asks.
pub(crate) async fn confirm_path(
    answer: Result<Result<Option<PathBuf>>, futures::channel::oneshot::Canceled>,
    extension: &str,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<Option<PathBuf>> {
    let Ok(answer) = answer else {
        return Ok(None);
    };
    let Some(mut path) = answer? else {
        return Ok(None);
    };
    // The browser's picker names a file it has already opened for writing.
    if cfg!(target_family = "wasm") || has_extension(&path, extension) {
        return Ok(Some(path));
    }
    path.as_mut_os_string().push(format!(".{extension}"));
    if !crate::platform::file_exists(&path) {
        return Ok(Some(path));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let replace = window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Warning,
            &format!("Replace {name}?"),
            Some("A file with this name is already in that folder. Replacing it cannot be undone."),
            &["Cancel", "Replace"],
            cx,
        )
    })?;
    Ok((replace.await.ok() == Some(1)).then_some(path))
}
