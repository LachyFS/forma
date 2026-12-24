//! Automation of the open Studio, for agents: the browser's WebMCP tools
//! drive it through [`StudioHandle`], and every call can be recorded in the
//! session's [`AgentLog`] for an "Agent log" panel to show.
//!
//! Edits go through the same path as the editor's own commands: a scene
//! edit is one undo checkpoint, marks the document dirty, regenerates stale
//! CAD parts and redraws. Scene edits use the shared op vocabulary of
//! `supersolid_core::ops`, so an agent's `add` or `material` behaves exactly
//! as in `solid exec`.
use super::{Command, EditMode, Studio, with_notes};
use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{App, AsyncApp, Context, Global, Window, WindowHandle};
use std::collections::{BTreeSet, VecDeque};
use supersolid_core::ops::{self, Op, Outcome};
use supersolid_core::{History, Scene};
use supersolid_render::RenderMode;

/// One tool call by an agent, as an agent log shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentCall {
    /// Position in the session's log, from 1. Set by [`AgentLog::record`].
    pub sequence: u64,
    /// The tool's name, such as `add` or `render_viewport_png`.
    pub tool: String,
    /// A short, single-line summary of the arguments.
    pub args: String,
    /// A short summary of the result, or the error the agent saw.
    pub result: Result<String, String>,
    /// Whether the call changed the scene.
    pub mutated: bool,
}

impl AgentCall {
    pub fn new(
        tool: impl Into<String>,
        args: impl Into<String>,
        result: Result<String, String>,
        mutated: bool,
    ) -> Self {
        Self {
            sequence: 0,
            tool: tool.into(),
            args: args.into(),
            result,
            mutated,
        }
    }
}

/// The agent calls of this session, newest last, plus live subscribers. It
/// is a GPUI global: read it with `cx.try_global::<AgentLog>()`, or follow it
/// with [`StudioHandle::subscribe_agent_calls`].
#[derive(Default)]
pub struct AgentLog {
    calls: VecDeque<AgentCall>,
    recorded: u64,
    subscribers: Vec<async_channel::Sender<AgentCall>>,
}

impl Global for AgentLog {}

impl AgentLog {
    /// Calls kept for display; older ones are dropped.
    pub const CAPACITY: usize = 200;

    /// The kept calls, oldest first.
    pub fn calls(&self) -> impl DoubleEndedIterator<Item = &AgentCall> {
        self.calls.iter()
    }

    /// Calls recorded this session, including dropped ones.
    pub fn recorded(&self) -> u64 {
        self.recorded
    }

    /// Append a call, numbering it, and send it to every subscriber.
    pub fn record(&mut self, mut call: AgentCall) -> u64 {
        self.recorded += 1;
        call.sequence = self.recorded;
        self.subscribers
            .retain(|subscriber| subscriber.try_send(call.clone()).is_ok());
        if self.calls.len() == Self::CAPACITY {
            self.calls.pop_front();
        }
        self.calls.push_back(call);
        self.recorded
    }

    /// Every call recorded from now on.
    pub fn subscribe(&mut self) -> async_channel::Receiver<AgentCall> {
        let (sender, receiver) = async_channel::unbounded();
        self.subscribers.push(sender);
        receiver
    }
}

impl Studio {
    /// Record an agent's tool call in this session's [`AgentLog`] and redraw,
    /// so a log panel shows it.
    pub fn record_agent_call(&mut self, call: AgentCall, cx: &mut Context<Self>) -> u64 {
        let sequence = cx.default_global::<AgentLog>().record(call);
        cx.notify();
        sequence
    }
}

/// Object mode, or one of the component (edit) modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractionMode {
    Object,
    Face,
    Edge,
    Vertex,
}

impl InteractionMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Face => "face",
            Self::Edge => "edge",
            Self::Vertex => "vertex",
        }
    }

    fn of(mode: EditMode) -> Self {
        match mode {
            EditMode::Object => Self::Object,
            EditMode::Face => Self::Face,
            EditMode::Edge => Self::Edge,
            EditMode::Vertex => Self::Vertex,
        }
    }

    fn edit_mode(self) -> EditMode {
        match self {
            Self::Object => EditMode::Object,
            Self::Face => EditMode::Face,
            Self::Edge => EditMode::Edge,
            Self::Vertex => EditMode::Vertex,
        }
    }
}

/// The viewport's fixed views, as the view gizmo and numpad keys offer them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamedView {
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
    Perspective,
}

impl NamedView {
    fn command(self) -> Command {
        match self {
            Self::Front => Command::ViewFront,
            Self::Back => Command::ViewBack,
            Self::Left => Command::ViewLeft,
            Self::Right => Command::ViewRight,
            Self::Top => Command::ViewTop,
            Self::Bottom => Command::ViewBottom,
            Self::Perspective => Command::ViewPerspective,
        }
    }
}

/// What is selected.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectionInfo {
    /// The active object, which the inspector shows.
    pub active: Option<u64>,
    /// Every selected object, active included.
    pub objects: Vec<u64>,
    pub mode: InteractionMode,
    /// Selected faces, edges or vertices of the active mesh in an edit mode.
    pub components: usize,
}

/// The viewport's progress towards a finished image.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewportStatus {
    pub mode: RenderMode,
    /// Samples in the displayed frame for the current view (0 while the
    /// current view has not been drawn yet).
    pub samples: u32,
    /// Samples Rendered mode accumulates before it stops.
    pub target_samples: u32,
    /// The displayed frame shows the current scene and view, and it is
    /// final: one frame in Solid, Wireframe and Material Preview, every
    /// target sample in Rendered.
    pub settled: bool,
    /// CAD parts are regenerating.
    pub cad_busy: bool,
    pub width: u32,
    pub height: u32,
    /// Time the renderer took for the latest frame, in milliseconds.
    pub render_ms: f64,
    pub device: String,
    pub error: Option<String>,
}

/// A PNG of the viewport's current frame.
#[derive(Clone, Debug)]
pub struct ViewportPng {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Size of the full frame before scaling down.
    pub source_width: u32,
    pub source_height: u32,
    pub samples: u32,
    pub mode: RenderMode,
}

/// A handle to the open Studio window that automation can hold and use from
/// any later task on the UI thread.
#[derive(Clone, Copy)]
pub struct StudioHandle {
    window: WindowHandle<Studio>,
}

impl StudioHandle {
    pub(crate) fn new(window: WindowHandle<Studio>) -> Self {
        Self { window }
    }

    fn update<R>(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut Studio, &mut Window, &mut Context<Studio>) -> R,
    ) -> Result<R> {
        self.window
            .update(cx, f)
            .map_err(|_| anyhow!("Supersolid's window is closed"))
    }

    /// Read the scene as it is now.
    pub fn read_scene<R>(&self, cx: &mut App, f: impl FnOnce(&Scene) -> R) -> Result<R> {
        self.update(cx, |studio, _, _| f(&studio.scene))
    }

    /// Apply ops in order as one transaction and one undo step. Nothing
    /// changes unless every op succeeds; the error names the failing op
    /// (`op 2 (set): ...`).
    pub fn apply(&self, cx: &mut App, ops: &[Op]) -> Result<Vec<Outcome>> {
        self.update(cx, |studio, _, cx| studio.agent_apply(ops, cx))?
    }

    /// Check ops against a copy of the scene without changing anything.
    pub fn dry_run(&self, cx: &mut App, ops: &[Op]) -> Result<Vec<Outcome>> {
        self.read_scene(cx, |scene| {
            let mut staged = scene.clone();
            ops::apply_batch(&mut staged, ops).map_err(anyhow::Error::from)
        })?
    }

    pub fn selection(&self, cx: &mut App) -> Result<SelectionInfo> {
        self.update(cx, |studio, _, _| SelectionInfo {
            active: studio.selected,
            objects: studio.selected_ids().into_iter().collect(),
            mode: InteractionMode::of(studio.edit_mode),
            components: studio.component_elements().len(),
        })
    }

    /// Select objects (an empty list clears the selection). `active` must be
    /// one of them; by default it is the last.
    pub fn select(&self, cx: &mut App, ids: &[u64], active: Option<u64>) -> Result<SelectionInfo> {
        self.update(cx, |studio, _, cx| studio.agent_select(ids, active, cx))??;
        self.selection(cx)
    }

    /// Switch between Object mode and the face, edge and vertex edit modes.
    pub fn set_mode(&self, cx: &mut App, mode: InteractionMode) -> Result<SelectionInfo> {
        self.update(cx, |studio, window, cx| {
            if mode != InteractionMode::Object {
                let editable = studio
                    .selected
                    .and_then(|id| studio.scene.object(id))
                    .is_some_and(|object| object.data.is_editable_mesh());
                if !editable {
                    bail!("Edit modes need an editable mesh selected; select one first");
                }
            }
            studio.agent_command(Command::SetEditMode(mode.edit_mode()), window, cx)
        })??;
        self.selection(cx)
    }

    /// Faces of the current edit-mode selection of `object`, ascending. In
    /// edge and vertex modes a face counts when all its corners are
    /// selected. Empty unless `object` is the active object in an edit mode.
    pub fn selected_faces(&self, cx: &mut App, object: u64) -> Result<Vec<usize>> {
        self.update(cx, |studio, _, _| {
            if studio.edit_mode.is_component() && studio.selected == Some(object) {
                studio.selected_faces().into_iter().collect()
            } else {
                Vec::new()
            }
        })
    }

    /// Make `object` the only selected object, enter face edit mode and
    /// select exactly `faces` (an empty list clears the face selection).
    pub fn select_faces(
        &self,
        cx: &mut App,
        object: u64,
        faces: &[usize],
    ) -> Result<SelectionInfo> {
        self.update(cx, |studio, window, cx| {
            studio.ensure_idle_for_agent()?;
            let target = studio
                .scene
                .object(object)
                .with_context(|| format!("There is no object #{object}"))?;
            if !target.data.is_editable_mesh() {
                bail!(
                    "{} (#{object}) is not an editable mesh; faces can only be selected on meshes",
                    target.name
                );
            }
            let count = studio
                .scene
                .object_mesh(object)
                .map_or(0, |m| m.faces.len());
            if let Some(face) = faces.iter().find(|&&face| face >= count) {
                bail!("Face {face} is out of range: the mesh has {count} faces");
            }
            studio.agent_select(&[object], Some(object), cx)?;
            if studio.edit_mode != EditMode::Face {
                studio.agent_command(Command::SetEditMode(EditMode::Face), window, cx)?;
            }
            studio.set_components(
                faces
                    .iter()
                    .map(|&face| supersolid_core::MeshElement::Face(face))
                    .collect(),
            );
            studio.status = match faces.len() {
                1 => "Selected 1 face".into(),
                n => format!("Selected {n} faces"),
            };
            studio.invalidate(false, cx);
            Ok(())
        })??;
        self.selection(cx)
    }

    /// Undo the last edit. Returns whether anything changed.
    pub fn undo(&self, cx: &mut App) -> Result<bool> {
        self.history_step(cx, Command::Undo)
    }

    /// Redo the last undone edit. Returns whether anything changed.
    pub fn redo(&self, cx: &mut App) -> Result<bool> {
        self.history_step(cx, Command::Redo)
    }

    fn history_step(&self, cx: &mut App, command: Command) -> Result<bool> {
        self.update(cx, |studio, window, cx| {
            // Not the scene revision: undoing a sculpt stroke moves vertices
            // in place and leaves that alone.
            let before = studio.history_version();
            studio.agent_command(command, window, cx)?;
            Ok(studio.history_version() != before)
        })?
    }

    /// Fit the view to every visible object.
    pub fn frame_all(&self, cx: &mut App) -> Result<()> {
        self.update(cx, |studio, window, cx| {
            studio.agent_command(Command::FrameAll, window, cx)
        })?
    }

    /// Change the view: a fixed view, the projection and the viewport
    /// shading mode, each optional.
    pub fn set_view(
        &self,
        cx: &mut App,
        view: Option<NamedView>,
        orthographic: Option<bool>,
        shading: Option<RenderMode>,
    ) -> Result<()> {
        self.update(cx, |studio, window, cx| {
            if let Some(view) = view {
                studio.agent_command(view.command(), window, cx)?;
            }
            if let Some(orthographic) = orthographic
                && studio.scene.camera.orthographic != orthographic
            {
                studio.agent_command(Command::ToggleProjection, window, cx)?;
            }
            if let Some(mode) = shading {
                studio.agent_command(Command::SetMode(mode), window, cx)?;
            }
            Ok(())
        })?
    }

    /// Replace the scene with the startup studio scene, or an empty one, as
    /// one undo step. The project becomes Untitled.
    pub fn new_scene(&self, cx: &mut App, empty: bool) -> Result<()> {
        let scene = if empty {
            Scene::empty()
        } else {
            crate::startup::studio_scene()
        };
        self.update(cx, |studio, _, cx| {
            studio.agent_replace_scene(scene, "Untitled", "New scene", cx)
        })?
    }

    /// Replace the scene with a `.supersolid` document (its JSON bytes), as one
    /// undo step. Returns what had to be repaired in it, which the status line
    /// says too.
    pub fn load_scene(
        &self,
        cx: &mut App,
        bytes: &[u8],
        name: Option<&str>,
    ) -> Result<Vec<String>> {
        let (scene, notes) = Scene::from_bytes_with_notes(bytes)?;
        let status = with_notes("Scene loaded".into(), &notes);
        self.update(cx, |studio, _, cx| {
            studio.agent_replace_scene(scene, name.unwrap_or("Untitled"), &status, cx)
        })??;
        Ok(notes)
    }

    /// Replace the scene with an edited copy of it, such as one a file was
    /// imported into, as one undo step: the project keeps its name and file,
    /// `selected` becomes the selection and `status` the status line.
    pub fn commit_scene(
        &self,
        cx: &mut App,
        scene: Scene,
        selected: &[u64],
        status: &str,
    ) -> Result<()> {
        self.update(cx, |studio, _, cx| {
            studio.agent_commit_scene(scene, selected, status, cx)
        })?
    }

    /// The scene as a `.supersolid` document (JSON bytes), as Save writes it.
    pub fn save_scene(&self, cx: &mut App) -> Result<Vec<u8>> {
        self.read_scene(cx, Scene::to_bytes)?
    }

    /// The project name shown in the title bar.
    pub fn project_name(&self, cx: &mut App) -> Result<String> {
        self.update(cx, |studio, _, _| studio.project_name.clone())
    }

    /// The status line.
    pub fn status(&self, cx: &mut App) -> Result<String> {
        self.update(cx, |studio, _, _| studio.status.clone())
    }

    pub fn can_undo(&self, cx: &mut App) -> Result<(bool, bool)> {
        self.update(cx, |studio, _, _| {
            (studio.history.can_undo(), studio.history.can_redo())
        })
    }

    pub fn viewport_status(&self, cx: &mut App) -> Result<ViewportStatus> {
        self.update(cx, |studio, _, _| {
            let mode = studio.settings.mode;
            let samples = studio.samples;
            // A moving view is drawn smaller first, and again at full size
            // when it rests.
            let drawn = samples > 0
                && studio.frame.is_some()
                && !studio.needs_render
                && !studio.pacing.reduced();
            ViewportStatus {
                mode,
                samples,
                target_samples: studio.settings.max_samples,
                settled: drawn && (!mode.progressive() || samples >= studio.settings.max_samples),
                cad_busy: !studio.cad_idle(),
                width: studio.frame.as_ref().map_or(0, |frame| frame.width()),
                height: studio.frame.as_ref().map_or(0, |frame| frame.height()),
                render_ms: studio.render_ms,
                device: studio.device_name.clone(),
                error: studio.render_error.clone(),
            }
        })
    }

    /// The displayed viewport frame as a PNG, scaled down to fit
    /// `max_size` pixels on its longer side. `None` before the first frame.
    /// A frame presented in place (the browser) is read back from the GPU.
    pub async fn viewport_png(&self, app: &AsyncApp, max_size: u32) -> Result<Option<ViewportPng>> {
        let frame = app.update(|cx| {
            self.update(cx, |studio, _, _| {
                studio
                    .frame
                    .clone()
                    .map(|frame| (frame, studio.samples, studio.settings.mode))
            })
        })?;
        let Some((frame, samples, mode)) = frame else {
            return Ok(None);
        };
        let rgba = frame.read_rgba_async().await?;
        let (width, height) = (frame.width(), frame.height());
        let mut image = image::RgbaImage::from_raw(width, height, rgba)
            .context("The viewport frame has the wrong size")?;
        let max_size = max_size.max(16);
        if width.max(height) > max_size {
            let scale = max_size as f32 / width.max(height) as f32;
            image = image::imageops::resize(
                &image,
                ((width as f32 * scale).round() as u32).max(1),
                ((height as f32 * scale).round() as u32).max(1),
                image::imageops::FilterType::Triangle,
            );
        }
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image.clone())
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
        Ok(Some(ViewportPng {
            png,
            width: image.width(),
            height: image.height(),
            source_width: width,
            source_height: height,
            samples,
            mode,
        }))
    }

    /// Record a tool call in the session's [`AgentLog`].
    pub fn record_agent_call(&self, cx: &mut App, call: AgentCall) -> Result<u64> {
        self.update(cx, |studio, _, cx| studio.record_agent_call(call, cx))
    }

    /// Every agent call recorded from now on.
    pub fn subscribe_agent_calls(&self, cx: &mut App) -> async_channel::Receiver<AgentCall> {
        cx.default_global::<AgentLog>().subscribe()
    }
}

impl Studio {
    /// Run an editor command on behalf of an agent. Any command ends the
    /// user's running gesture, even one that only changes the view or takes
    /// an edit back, so it waits like the edits do.
    fn agent_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.ensure_idle_for_agent()?;
        self.execute(command, window, cx);
        Ok(())
    }

    fn ensure_idle_for_agent(&self) -> Result<()> {
        if let Some(doing) = self.unfinished_edit() {
            bail!("The user is {doing}; try again when they finish");
        }
        if self.updates.restart_pending {
            bail!("Supersolid is restarting to install an update");
        }
        Ok(())
    }

    /// What the user is in the middle of. Each of these remembers the scene
    /// from before it, to put back on Esc or to record as the undo step at
    /// the end, so a change made meanwhile would be lost.
    pub(crate) fn unfinished_edit(&self) -> Option<&'static str> {
        let sculpting = self.sculpt.session.as_ref();
        let drawing = self.sketch.session.as_ref();
        [
            (self.transform_drag.is_some(), "transforming objects"),
            (self.model.tool.is_some(), "using a mesh tool"),
            (
                self.model.modifiers.width_drag.is_some(),
                "setting a bevel width",
            ),
            (self.model.uv.drag.is_some(), "moving UVs"),
            (
                self.cad_tool.feature.drag.is_some(),
                "dragging a part feature",
            ),
            (
                self.panels.timeline.marker.is_some(),
                "moving the history marker",
            ),
            (self.panels.holds_scrub(), "changing a value"),
            (self.panels.props.color.dragging(), "choosing a color"),
            (
                self.anim.dock.holds_earlier_scene(),
                "dragging in the timeline",
            ),
            (
                self.material_editor.nodes.drag.is_some(),
                "dragging in the node editor",
            ),
            (drawing.is_some_and(|s| s.drag.is_some()), "moving curves"),
            (
                sculpting.is_some_and(|s| s.stroke.is_some() || s.busy.is_some()),
                "sculpting",
            ),
        ]
        .into_iter()
        .find_map(|(active, doing)| active.then_some(doing))
    }

    /// Whether `edited` changes the object being sculpted, which Sculpt mode
    /// works on in a copy of its own.
    fn sculpt_outdated_by(&self, edited: &Scene) -> bool {
        self.sculpt_object().is_some_and(|id| {
            edited.object_mesh(id) != self.scene.object_mesh(id)
                || edited.world_transform(id) != self.scene.world_transform(id)
        })
    }

    pub(crate) fn agent_apply(
        &mut self,
        ops: &[Op],
        cx: &mut Context<Self>,
    ) -> Result<Vec<Outcome>> {
        self.ensure_idle_for_agent()?;
        let mut staged = self.scene.clone();
        let outcomes = ops::apply_batch(&mut staged, ops).map_err(anyhow::Error::from)?;
        if staged == self.scene {
            return Ok(outcomes);
        }
        self.history.checkpoint(&self.scene);
        if staged.camera != self.scene.camera {
            self.edit_views.push([self.scene.camera, staged.camera]);
        }
        let render_changed = staged.render != self.scene.render;
        let resculpt = self.sculpt_outdated_by(&staged);
        self.scene = staged;
        if render_changed {
            self.restore_render_preferences();
        }
        // Like the editor's Add: the newest created object becomes the selection.
        let created = outcomes
            .iter()
            .zip(ops)
            .filter(|(_, op)| matches!(op, Op::Add(_) | Op::Duplicate(_)))
            .filter_map(|(outcome, _)| outcome.id)
            .next_back()
            // A value being typed goes to the object it was typed for.
            .filter(|_| self.active_field.is_none());
        if let Some(id) = created {
            self.select_objects([id].into_iter().collect(), Some(id));
        } else {
            self.drop_missing_selection();
        }
        self.mark_edited();
        self.status = format!(
            "Agent · {}",
            ops.iter().map(Op::name).collect::<Vec<_>>().join(", ")
        );
        self.invalidate(true, cx);
        if resculpt {
            self.restart_sculpt_session(cx);
        }
        Ok(outcomes)
    }

    fn drop_missing_selection(&mut self) {
        let ids: BTreeSet<u64> = self
            .objects_selected
            .iter()
            .copied()
            .filter(|id| self.scene.object(*id).is_some())
            .collect();
        let active = self.selected.filter(|id| self.scene.object(*id).is_some());
        if ids != self.objects_selected || active != self.selected {
            self.select_objects(ids, active);
        }
    }

    fn agent_select(
        &mut self,
        ids: &[u64],
        active: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.ensure_idle_for_agent()?;
        if self.active_field.is_some() {
            bail!("The user is typing a value for the selection; try again when they finish");
        }
        for id in ids.iter().chain(active.iter()) {
            let object = self
                .scene
                .object(*id)
                .with_context(|| format!("There is no object #{id}"))?;
            if !object.selectable {
                bail!("{} (#{id}) is not selectable", object.name);
            }
        }
        if let Some(active) = active
            && !ids.contains(&active)
        {
            bail!("The active object #{active} must be one of the selected ids");
        }
        if self.edit_mode.is_component() && ids.len() != 1 {
            self.edit_mode = EditMode::Object;
        }
        self.select_objects(ids.iter().copied().collect(), active);
        self.status = match ids.len() {
            0 => "Selection cleared".into(),
            1 => format!(
                "Selected {}",
                self.scene.object(ids[0]).map_or("", |o| o.name.as_str())
            ),
            count => format!("{count} objects selected"),
        };
        self.invalidate(false, cx);
        Ok(())
    }

    /// Replace the whole scene as one undo step.
    fn agent_replace_scene(
        &mut self,
        scene: Scene,
        name: &str,
        status: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.ensure_idle_for_agent()?;
        if self.saving {
            bail!("The project is being saved; try again in a moment");
        }
        if self.has_unapplied_code(cx) {
            // Undo would not bring it back.
            bail!(
                "The Code tab has shader code that is not applied; try again when the user has applied or undone it"
            );
        }
        scene.validate()?;
        // Ending the tools first leaves the undo step as they leave the scene.
        // Finishing Draw also takes out a sketch that is still empty.
        self.finish_draw(cx);
        self.leave_all_modes(cx);
        self.history.checkpoint_document(&self.scene);
        // The history goes on, and so do the views its steps set.
        let mut views = std::mem::take(&mut self.edit_views);
        views.push([self.scene.camera, scene.camera]);
        self.replace_document(scene, cx);
        self.edit_views = views;
        self.selected = crate::startup::hero(&self.scene)
            .or_else(|| self.scene.objects.first().map(|object| object.id));
        self.path = None;
        self.project_name = name.into();
        self.mark_edited();
        self.status = status.into();
        self.invalidate(true, cx);
        Ok(())
    }

    /// Swap in an edited copy of the scene as one undo step, keeping the
    /// document's name and file.
    fn agent_commit_scene(
        &mut self,
        scene: Scene,
        selected: &[u64],
        status: &str,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.ensure_idle_for_agent()?;
        scene.validate()?;
        if scene == self.scene {
            return Ok(());
        }
        self.history.checkpoint(&self.scene);
        let render_changed = scene.render != self.scene.render;
        let resculpt = self.sculpt_outdated_by(&scene);
        self.scene = scene;
        if render_changed {
            self.restore_render_preferences();
        }
        if self.edit_mode.is_component() && selected.len() != 1 {
            self.edit_mode = EditMode::Object;
        }
        let selected: Vec<u64> = selected
            .iter()
            .copied()
            .filter(|id| self.scene.object(*id).is_some())
            .collect();
        if self.active_field.is_some() {
            self.drop_missing_selection();
        } else {
            self.select_objects(
                selected.iter().copied().collect(),
                selected.first().copied(),
            );
        }
        self.mark_edited();
        self.status = status.into();
        self.invalidate(true, cx);
        if resculpt {
            self.restart_sculpt_session(cx);
        }
        Ok(())
    }

    /// Whether this is still the scene the page started with, so a restored
    /// session may take its place.
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    pub(crate) fn is_untouched(&self) -> bool {
        !self.dirty
            && self.project_epoch == 0
            && self.history.version() == 0
            && self.unfinished_edit().is_none()
    }

    /// Adopt a scene restored from storage as a fresh document: no undo
    /// history and no file. `unsaved` says that no file has all of it, so
    /// New and Open ask first. Used by the browser's autosave.
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    pub(crate) fn adopt_restored_scene(
        &mut self,
        scene: Scene,
        name: &str,
        notes: &[String],
        unsaved: bool,
        cx: &mut Context<Self>,
    ) {
        self.replace_document(scene, cx);
        self.history = History::default();
        self.selected = crate::startup::hero(&self.scene)
            .or_else(|| self.scene.objects.first().map(|object| object.id));
        self.path = None;
        self.project_name = name.into();
        self.dirty = unsaved;
        self.status = with_notes("Restored your last session from this browser".into(), notes);
        self.invalidate(true, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_studio::{Fixture, matches_graph, two_cubes};
    use gpui::TestAppContext;
    use supersolid_core::shader_graph::Value;
    use supersolid_core::{Primitive, ShaderKind};

    fn handle(f: &mut Fixture) -> StudioHandle {
        let window = f.cx.update(|window, _| window.window_handle());
        StudioHandle::new(window.downcast().unwrap())
    }

    fn write(f: &mut Fixture, text: &str) {
        f.update(|s, _, cx| {
            let editor = s.shader_editor.clone().unwrap();
            editor.update(cx, |editor, cx| editor.set_text(text, cx));
        });
    }

    #[gpui::test]
    fn a_draft_never_reaches_the_scene_an_agent_opens(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        let studio = handle(&mut f);
        for load in [true, false] {
            f.show("code");
            let applied = f.update(|s, _, cx| {
                let editor = s.shader_editor.as_ref().unwrap();
                editor.read(cx).text.clone()
            });
            write(&mut f, "surface.roughness = ;");
            let epoch = f.read(|s| s.project_epoch);
            let bytes = two_cubes().0.to_bytes().unwrap();
            let replace = |f: &mut Fixture| {
                f.cx.cx.update(|cx| match load {
                    true => studio.load_scene(cx, &bytes, Some("Other")).map(drop),
                    false => studio.new_scene(cx, true),
                })
            };
            // Undo would not bring the draft back, so it is not dropped.
            let refused = replace(&mut f).unwrap_err().to_string();
            assert!(refused.contains("not applied"), "{refused}");
            f.update(|s, _, cx| {
                assert!(s.code_draft_pending(cx));
                assert_eq!(s.project_epoch, epoch);
            });
            // The user takes it back, and the agent tries again.
            write(&mut f, &applied);
            replace(&mut f).unwrap();
            if !load {
                f.update(|s, _, cx| {
                    let cube = s.scene.add(Primitive::Cube);
                    s.select_objects([cube].into_iter().collect(), Some(cube));
                    cx.notify();
                });
            }
            f.cx.run_until_parked();
            f.update(|s, _, cx| {
                assert!(!s.code_draft_pending(cx));
                let text = &s.shader_editor.as_ref().unwrap().read(cx).text;
                assert!(!text.starts_with("surface.roughness"));
                assert_eq!(s.authoring().unwrap().shader, ShaderKind::Pbr);
                // What still runs for the old project, such as a save, must
                // not reach this one either.
                assert_ne!(s.project_epoch, epoch);
            });
        }
    }

    #[gpui::test]
    fn code_compiling_for_the_old_project_misses_the_scene_an_agent_loads(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        let studio = handle(&mut f);
        let a = f.materials[0];
        let (mut scene, _) = two_cubes();
        scene.material_mut(a).unwrap().material.base_color = glam::Vec3::X;
        let expected = scene.material(a).unwrap().material.clone();
        let bytes = scene.to_bytes().unwrap();
        f.show("code");
        // The template as it stands, so no draft holds the agent up.
        f.start(|s, _, cx| {
            s.apply_code(false, cx);
            assert!(s.shader_compiling);
        });
        f.cx.cx
            .update(|cx| studio.load_scene(cx, &bytes, None))
            .unwrap();
        f.wait(400);
        assert_eq!(f.material(a), expected);
        assert!(!f.read(|s| s.shader_compiling));
    }

    #[gpui::test]
    fn undo_leads_back_to_a_graph_whose_code_was_still_waiting(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        let studio = handle(&mut f);
        let a = f.materials[0];
        let noise = f.add_graph(a);
        f.set_scale(a, noise, 12.);
        assert!(!matches_graph(&f.material(a)));
        f.cx.cx.update(|cx| studio.new_scene(cx, true)).unwrap();
        f.run(Command::Undo);
        let material = f.material(a);
        let node = material.graph.as_ref().unwrap().node(noise).unwrap();
        assert_eq!(node.value("scale"), Some(Value::Float(12.)));
        assert!(matches_graph(&material));
    }

    #[test]
    fn the_agent_log_numbers_keeps_and_broadcasts_calls() {
        let mut log = AgentLog::default();
        let receiver = log.subscribe();
        for index in 0..AgentLog::CAPACITY + 5 {
            log.record(AgentCall::new(
                "add",
                format!("kind=sphere #{index}"),
                Ok("Sphere".into()),
                true,
            ));
        }
        assert_eq!(log.recorded(), AgentLog::CAPACITY as u64 + 5);
        assert_eq!(log.calls().count(), AgentLog::CAPACITY);
        assert_eq!(log.calls().next().unwrap().sequence, 6);
        assert_eq!(receiver.len(), AgentLog::CAPACITY + 5);
        assert_eq!(receiver.try_recv().unwrap().sequence, 1);
        drop(receiver);
        log.record(AgentCall::new("undo", "", Err("nothing".into()), false));
        assert!(log.subscribers.is_empty());
    }
}
