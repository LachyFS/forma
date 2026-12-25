//! Material authoring in the bottom dock: the node graph (`nodes`) and the
//! WGSL code (`code`) tabs. Both edit the selected object's material; the
//! node tab also edits geometry nodes modifiers (see `nodes::Domain`).
//!
//! Graph edits change `Material::graph` at once, as one undo step each, and
//! regenerate the material's custom code after a short pause, so dragging a
//! value does not recompile the renderer on every frame.
use crate::app::{Command, Studio};
use crate::theme::Colors;
use crate::ui::components::*;
use crate::ui::dock::DockCommand;
use crate::ui::tokens::*;
use gpui::{prelude::*, *};
use nodes::{Domain, GraphKey};
use std::{cell::Cell, collections::BTreeSet, rc::Rc, sync::Arc, time::Duration};
use supersolid_core::geometry_nodes::{GeometryGraph, GeometryPreset};
use supersolid_core::shader_graph::{self as sg, NodeKind, ShaderGraph, Value};
use supersolid_core::{EvalMode, Material, ModifierKind, Scene, ShaderKind, ShaderLanguage};

pub(crate) mod arrange;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod capture;
pub(crate) mod code;
pub(crate) mod nodes;
pub(crate) mod wires;

/// Edits settle this long before generated code recompiles.
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(300);
/// Node previews follow edits after this pause.
const PREVIEW_DELAY: Duration = Duration::from_millis(90);
/// The most different custom shaders `Scene::validate` lets a project hold.
const MAX_CUSTOM_SHADERS: usize = 32;

pub(crate) struct MaterialEditor {
    pub(crate) nodes: nodes::NodeView,
    pub(crate) code: code::CodeState,
    pub(crate) color: Option<ColorEdit>,
    sync_request: u64,
    /// The material whose graph changed and whose code has not been generated
    /// yet.
    pub(crate) sync_pending: Option<u64>,
    /// Every material whose code has waited like that. Only their undo steps
    /// can hold code older than the graph; see `refresh_graph_code`.
    synced_late: BTreeSet<u64>,
    /// The material whose last code generation failed, and why; it keeps its
    /// last code.
    pub(crate) sync_error: Option<(u64, String)>,
    /// What the tabs last showed; see `close_stale_editors`.
    shown: Shown,
}

/// What an open value field, popover or menu of the tabs belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Shown {
    graph: Option<GraphKey>,
    material: Option<u64>,
    nodes_tab: bool,
    code_tab: bool,
}

impl MaterialEditor {
    pub(crate) fn new(cx: &mut Context<Studio>) -> Self {
        Self {
            nodes: nodes::NodeView::new(cx),
            code: code::CodeState::default(),
            color: None,
            sync_request: 0,
            sync_pending: None,
            synced_late: BTreeSet::new(),
            sync_error: None,
            shown: Shown::default(),
        }
    }
}

/// What sets a material's surface in place of its own OpenPBR values. The
/// inspector shows those values read-only while one does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SurfaceDriver {
    /// Code generated from the material's node graph.
    Graph,
    /// Hand-written shader code.
    Code,
}

/// Whether a node graph or shader code drives `material`. A detached
/// material (OpenPBR again, its graph and code kept) is driven by neither.
pub(crate) fn surface_driver(material: &Material) -> Option<SurfaceDriver> {
    (material.shader == ShaderKind::Custom).then(|| {
        if material.code_from_graph() {
            SurfaceDriver::Graph
        } else {
            SurfaceDriver::Code
        }
    })
}

/// What a color popover edits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColorTarget {
    /// An unlinked color input of a node.
    Input {
        node: u32,
        input: &'static str,
    },
    /// An unlinked OpenPBR input: the material's own field.
    Material(&'static str),
    RampStop {
        node: u32,
        stop: usize,
    },
    /// The `@ui color` parameter at this position in the code.
    Param(usize),
}

/// The open color popover. Colors are edited as display-referred HSV.
pub(crate) struct ColorEdit {
    /// The material the color is on.
    pub(crate) material: u64,
    pub(crate) target: ColorTarget,
    pub(crate) anchor: Point<Pixels>,
    pub(crate) hsv: [f32; 3],
    pub(crate) drag: Option<usize>,
    pub(crate) bars: Rc<Cell<[Bounds<Pixels>; 3]>>,
    /// The current drag has recorded its undo step.
    pub(crate) recorded: bool,
}

impl Studio {
    /// The material both tabs edit: the selected object's active slot.
    pub(crate) fn authoring_material(&self) -> Option<u64> {
        self.active_material_id()
    }

    pub(crate) fn authoring(&self) -> Option<&Material> {
        self.scene
            .material(self.authoring_material()?)
            .map(|data| &data.material)
    }

    pub(crate) fn authoring_graph(&self) -> Option<&ShaderGraph> {
        self.authoring()?.graph.as_ref()
    }

    /// The geometry nodes modifier the node tab edits, as (object, index):
    /// on the selected mesh, the one last opened from its row, else the
    /// first in its stack.
    pub(crate) fn geometry_target(&self) -> Option<(u64, usize)> {
        let object = self.modifier_target()?;
        let stack = self.scene.object_modifiers(object)?;
        let is_nodes = |index: usize| {
            stack
                .get(index)
                .is_some_and(|m| matches!(m.kind, ModifierKind::Nodes(_)))
        };
        match self.material_editor.nodes.geometry {
            Some((o, index)) if o == object && is_nodes(index) => Some((object, index)),
            _ => (0..stack.len()).find(|i| is_nodes(*i)).map(|i| (object, i)),
        }
    }

    pub(crate) fn geometry_graph(&self) -> Option<&GeometryGraph> {
        let (object, index) = self.geometry_target()?;
        match &self.scene.object_modifiers(object)?.get(index)?.kind {
            ModifierKind::Nodes(nodes) => Some(&nodes.graph),
            _ => None,
        }
    }

    /// Why the edited geometry nodes modifier failed, when it did.
    pub(crate) fn geometry_issue(&self) -> Option<String> {
        let (object, index) = self.geometry_target()?;
        self.scene
            .modifier_issues(object, EvalMode::Viewport)
            .into_iter()
            .find(|issue| issue.index == index)
            .map(|issue| issue.message)
    }

    /// The graph on the node tab's canvas.
    pub(crate) fn node_target(&self) -> Option<GraphKey> {
        match self.material_editor.nodes.domain {
            Domain::Shader => self.authoring_material().map(GraphKey::Material),
            Domain::Geometry => self
                .geometry_target()
                .map(|(object, index)| GraphKey::Modifier(object, index)),
        }
    }

    /// Whether the node tab has a graph to show, not a page that offers one.
    pub(crate) fn node_graph_shown(&self) -> bool {
        match self.material_editor.nodes.domain {
            Domain::Shader => self.authoring_graph().is_some(),
            Domain::Geometry => self.geometry_graph().is_some(),
        }
    }

    /// Change the edited geometry nodes graph through the scene, so the
    /// modifier is validated and re-evaluated. `record` starts an undo step.
    /// Moving nodes changes only the layout, which never re-evaluates.
    /// Returns whether the graph changed: an edit that changes nothing, or
    /// that the scene rejects, records no undo step.
    pub(crate) fn edit_geometry_graph(
        &mut self,
        (object, index): (u64, usize),
        record: bool,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut GeometryGraph),
    ) -> bool {
        if record {
            self.end_live_tool(cx);
        }
        let Some(mut modifier) = self
            .scene
            .object_modifiers(object)
            .and_then(|stack| stack.get(index))
            .cloned()
        else {
            return false;
        };
        let ModifierKind::Nodes(nodes) = &mut modifier.kind else {
            return false;
        };
        let before = nodes.clone();
        edit(&mut nodes.graph);
        cx.notify();
        if *nodes == before {
            return false;
        }
        let layout_only = nodes.without_layout() == before.without_layout();
        let snapshot = record.then(|| self.scene.clone());
        match self.scene.set_modifier(object, index, modifier) {
            Ok(()) => {
                if let Some(snapshot) = snapshot {
                    self.history.checkpoint(&snapshot);
                }
                self.mark_edited();
                if !layout_only {
                    self.invalidate(true, cx);
                }
                true
            }
            Err(error) => {
                self.status = format!("{error:#}");
                false
            }
        }
    }

    /// Show the Shader or Geometry graph on the node tab.
    pub(crate) fn set_node_domain(
        &mut self,
        domain: Domain,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.material_editor.nodes.domain != domain {
            self.close_graph_editors(cx);
            let view = &mut self.material_editor.nodes;
            view.domain = domain;
            view.materials = None;
            // The page that goes with the graph: the material's fields, or
            // the modifier stack with the graph's exposed inputs.
            if self.panels.dock.shows("nodes") {
                self.set_inspector_tab(
                    match domain {
                        Domain::Shader => crate::ui::InspectorTab::Material,
                        Domain::Geometry => crate::ui::InspectorTab::Object,
                    },
                    cx,
                );
            }
        }
        window.focus(&self.material_editor.nodes.focus, cx);
        cx.notify();
    }

    /// Open modifier `index` of the selected mesh in the node tab.
    pub(crate) fn open_geometry_nodes(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(object) = self.modifier_target() else {
            return;
        };
        self.material_editor.nodes.geometry = Some((object, index));
        self.set_node_domain(Domain::Geometry, window, cx);
        if !self.panels.dock.shows("nodes") {
            self.execute(Command::Dock(DockCommand::Show("nodes")), window, cx);
        }
    }

    /// Add a geometry nodes modifier to the selected mesh and open it.
    pub(crate) fn add_geometry_nodes(
        &mut self,
        preset: GeometryPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = match preset {
            GeometryPreset::Passthrough => crate::ui::modifiers::ModifierType::GeometryNodes,
            GeometryPreset::ScatterOnSurface => {
                crate::ui::modifiers::ModifierType::ScatterOnSurface
            }
        };
        if let Some(index) = self.add_modifier(kind, cx) {
            self.open_geometry_nodes(index, window, cx);
        }
    }

    /// Change a material's graph (and, for unlinked OpenPBR inputs, the
    /// material). `record` starts a new undo step; a drag passes it only on
    /// its first change. Returns whether anything changed: an edit that
    /// changes nothing records no undo step.
    pub(crate) fn edit_graph(
        &mut self,
        id: u64,
        record: bool,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut ShaderGraph, &mut Material),
    ) -> bool {
        if record {
            // Undo steps always hold code that matches their graph, and
            // nothing a running tool or drag only shows.
            self.end_live_tool(cx);
            self.sync_graph_now(cx);
        }
        let Some(data) = self.scene.material(id) else {
            return false;
        };
        let before = data.material.clone();
        let mut material = before.clone();
        let mut graph = material
            .graph
            .take()
            .unwrap_or_else(ShaderGraph::new_default);
        edit(&mut graph, &mut material);
        cx.notify();
        let surface_changed = {
            let mut own = before.clone();
            own.graph = None;
            own != material
        };
        // Moving, collapsing or previewing a node leaves the surface alone,
        // so it does not take a detached material back.
        let graph_changed = before
            .graph
            .as_ref()
            .is_none_or(|before| surface_graph(before) != surface_graph(&graph));
        material.graph = Some(graph);
        if material == before {
            return false;
        }
        if graph_changed && !room_for_shader(&self.scene, Some(id), None) {
            self.status = no_room_for_shader();
            return false;
        }
        // A graph that did not drive the material takes over at once. If it
        // waited for the pause too, an undo step another tool records until
        // then would hold the new graph with the old shader.
        let taken_over = graph_changed
            && surface_driver(&material) != Some(SurfaceDriver::Graph)
            && material.sync_graph().is_ok();
        if record {
            self.history.checkpoint(&self.scene);
        }
        let keyed = self.is_playing().then(|| self.keyed_material_values(id));
        if let Some(data) = self.scene.material_mut(id) {
            data.material = material;
        }
        // Playback would write a keyed value back at its next frame.
        if keyed.is_some_and(|keyed| keyed != self.keyed_material_values(id)) {
            self.stop_playback();
        }
        self.mark_edited();
        if surface_changed || taken_over {
            self.invalidate(true, cx);
        }
        if graph_changed {
            self.schedule_graph_sync(id, cx);
        }
        true
    }

    fn schedule_graph_sync(&mut self, id: u64, cx: &mut Context<Self>) {
        if self
            .material_editor
            .sync_pending
            .is_some_and(|pending| pending != id)
        {
            self.sync_graph_now(cx);
        }
        let editor = &mut self.material_editor;
        editor.sync_request += 1;
        editor.sync_pending = Some(id);
        editor.synced_late.insert(id);
        let request = editor.sync_request;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |s, cx| {
                if s.material_editor.sync_request == request {
                    s.sync_graph_now(cx);
                }
            });
        })
        .detach();
    }

    /// Generate the code of the material whose graph changed last, when that
    /// is still waiting. The selection may have moved on since.
    pub(crate) fn sync_graph_now(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.material_editor.sync_pending.take() else {
            return;
        };
        let Some(data) = self.scene.material_mut(id) else {
            return;
        };
        let material = &mut data.material;
        if material.graph.is_none() {
            return;
        }
        let before = (
            material.custom_code.clone(),
            material.shader,
            material.custom_language,
        );
        match material.sync_graph() {
            Ok(()) => {
                self.material_editor
                    .sync_error
                    .take_if(|(failed, _)| *failed == id);
                if before
                    != (
                        material.custom_code.clone(),
                        material.shader,
                        material.custom_language,
                    )
                {
                    self.invalidate(true, cx);
                }
            }
            Err(error) => self.material_editor.sync_error = Some((id, format!("{error:#}"))),
        }
        cx.notify();
    }

    /// After undo or redo: a step another tool recorded while code was still
    /// waiting holds the new graph with the old code. Generate it here, since
    /// no graph edit follows that would.
    pub(crate) fn refresh_graph_code(&mut self) {
        for id in &self.material_editor.synced_late {
            if let Some(data) = self.scene.material_mut(*id)
                && data.material.code_from_graph()
                && let Some(graph) = &data.material.graph
                && let Ok(code) = graph.generate_wgsl()
            {
                data.material.custom_code = code;
            }
        }
    }

    /// Forget everything the tabs hold about the project's materials. Ids
    /// start over in every project, so a draft or a pending result would
    /// land on whichever material of the next one has the same id.
    /// `synced_late` stays: undo can lead back from an agent's new scene.
    pub(crate) fn reset_material_editor(&mut self) {
        self.reset_code_tab();
        let editor = &mut self.material_editor;
        editor.color = None;
        editor.sync_pending = None;
        editor.sync_request += 1;
        editor.sync_error = None;
        editor.shown = Shown::default();
        editor.nodes.forget_project();
    }

    /// Close the tabs' popovers. Returns whether one was open.
    pub(crate) fn close_material_popovers(&mut self, cx: &mut Context<Self>) -> bool {
        let color = self.material_editor.color.take().is_some();
        let presets = self.material_editor.code.presets.take().is_some();
        if color || presets {
            cx.notify();
        }
        color || presets
    }

    /// Finish what is open on the graph canvas: a typed value is stored in
    /// the graph it was typed for, the rest closes.
    fn close_graph_editors(&mut self, cx: &mut Context<Self>) {
        if !self.commit_node_typing(cx) {
            self.status = "The typed text was not a number, so the value stays as it was".into();
        }
        self.material_editor.color = None;
        let view = &mut self.material_editor.nodes;
        view.typing = None;
        view.search = None;
        view.menu = None;
        view.drag = None;
        view.selected_wire = None;
        view.hover_wire = None;
    }

    /// Close fields and popovers whose material, graph or tab is no longer
    /// shown, so they never edit the thing that took its place.
    fn close_stale_editors(&mut self, cx: &mut Context<Self>) {
        let now = Shown {
            graph: self.node_target().filter(|_| self.node_graph_shown()),
            material: self.authoring_material(),
            nodes_tab: self.panels.dock.shows("nodes"),
            code_tab: self.panels.dock.shows("code"),
        };
        let was = std::mem::replace(&mut self.material_editor.shown, now);
        if was.graph != now.graph {
            self.close_graph_editors(cx);
        }
        if was != now {
            self.material_editor.color = None;
            self.material_editor.code.presets = None;
        }
    }

    /// Per-frame upkeep: follow the selection, refresh previews and keep the
    /// Code tab on the selected material.
    pub(crate) fn sync_material_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_stale_editors(cx);
        let target = self.node_target();
        let nodes_visible = self.panels.dock.shows("nodes");
        if nodes_visible {
            let view = &mut self.material_editor.nodes;
            if view.framed_for != target {
                view.framed_for = target;
                view.needs_frame = true;
                view.selected.clear();
                view.previews.clear();
                view.previewed = None;
            }
            if view.needs_frame && f32::from(view.bounds.get().size.width) > 1. {
                view.needs_frame = false;
                self.frame_graph(cx);
            }
            if self.material_editor.nodes.domain == Domain::Shader {
                self.schedule_previews(cx);
            }
        }
        if self.panels.dock.shows("code") {
            self.sync_code_tab(window, cx);
        }
    }

    fn schedule_previews(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.authoring_material() else {
            return;
        };
        let Some(material) = self.authoring() else {
            return;
        };
        let Some(graph) = material.graph.as_ref() else {
            return;
        };
        let revision = self.scene_revision;
        let graph = layout_free(graph);
        let view = &self.material_editor.nodes;
        // Cheap test first: material edits always bump the scene revision.
        if let Some(previewed) = &view.previewed
            && previewed.material == id
            && previewed.graph == graph
        {
            if previewed.revision == revision {
                return;
            }
            let key = material_key(material);
            if previewed.surface == key {
                // Only the generated code changed.
                self.material_editor
                    .nodes
                    .previewed
                    .as_mut()
                    .unwrap()
                    .revision = revision;
                return;
            }
        }
        let material = material_key(material);
        let view = &mut self.material_editor.nodes;
        view.previewed = Some(nodes::Previewed {
            material: id,
            revision,
            graph: graph.clone(),
            surface: material.clone(),
        });
        view.preview_request += 1;
        let request = view.preview_request;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DELAY).await;
            let current = this
                .update(cx, |s, _| {
                    s.material_editor.nodes.preview_request == request
                })
                .unwrap_or(false);
            if !current {
                return;
            }
            let images = cx
                .background_executor()
                .spawn(async move { nodes::render_previews(&graph, &material) })
                .await;
            let _ = this.update(cx, |s, cx| {
                let view = &mut s.material_editor.nodes;
                if view.preview_request == request {
                    view.previews = images.into_iter().collect();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The display color a popover edits, as linear RGB.
    pub(crate) fn color_of(&self, target: ColorTarget) -> Option<[f32; 3]> {
        let material = self.authoring()?;
        match target {
            ColorTarget::Input { node, input } => {
                let graph = material.graph.as_ref()?;
                Some(graph.node(node)?.value(input)?.vec3())
            }
            ColorTarget::Material(name) => Some(sg::material_value(material, name)?.vec3()),
            ColorTarget::RampStop { node, stop } => {
                let graph = material.graph.as_ref()?;
                match &graph.node(node)?.kind {
                    NodeKind::ColorRamp { stops, .. } => {
                        let c = stops.get(stop)?.color;
                        Some([c[0], c[1], c[2]])
                    }
                    _ => None,
                }
            }
            ColorTarget::Param(index) => {
                let (params, _) = supersolid_core::shader_code::parse_params(&material.custom_code);
                let param = params.get(index)?;
                let value = param.value(&material.custom_params);
                (value.len() >= 3).then(|| [value[0], value[1], value[2]])
            }
        }
    }

    /// Write a linear color to `target` of material `id`; `record` starts an
    /// undo step. Returns whether the color changed.
    pub(crate) fn set_color(
        &mut self,
        id: u64,
        target: ColorTarget,
        color: [f32; 3],
        record: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        match target {
            ColorTarget::Input { node, input } => self.edit_graph(id, record, cx, |graph, _| {
                graph.set_value(node, input, Value::Vec3(color))
            }),
            ColorTarget::Material(name) => self.edit_graph(id, record, cx, |_, material| {
                sg::set_material_value(material, name, Value::Vec3(color))
            }),
            ColorTarget::RampStop { node, stop } => self.edit_graph(id, record, cx, |graph, _| {
                if let Some(NodeKind::ColorRamp { stops, .. }) =
                    graph.node_mut(node).map(|n| &mut n.kind)
                    && let Some(s) = stops.get_mut(stop)
                {
                    s.color = [color[0], color[1], color[2], s.color[3]];
                }
            }),
            // The parameters are those of the code on screen.
            ColorTarget::Param(index) => {
                self.authoring_material() == Some(id)
                    && self.set_param(index, color.to_vec(), record, cx)
            }
        }
    }

    pub(crate) fn open_color(
        &mut self,
        target: ColorTarget,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(material) = self.authoring_material() else {
            return;
        };
        let linear = self.color_of(target).unwrap_or([0.8; 3]);
        self.material_editor.color = Some(ColorEdit {
            material,
            target,
            anchor,
            hsv: rgb_to_hsv(linear_to_display(linear)),
            drag: None,
            bars: Rc::new(Cell::new([Bounds::default(); 3])),
            recorded: false,
        });
        cx.notify();
    }

    fn color_drag(&mut self, position: Point<Pixels>, record: bool, cx: &mut Context<Self>) {
        let Some(edit) = self.material_editor.color.as_mut() else {
            return;
        };
        let Some(channel) = edit.drag else {
            return;
        };
        let bar = edit.bars.get()[channel];
        let width = f32::from(bar.size.width).max(1.);
        let t = (f32::from(position.x - bar.left()) / width).clamp(0., 1.);
        edit.hsv[channel] = t;
        let (material, target) = (edit.material, edit.target);
        let color = display_to_linear(hsv_to_rgb(edit.hsv));
        let record = record && !edit.recorded;
        let changed = self.set_color(material, target, color, record, cx);
        if let Some(edit) = self.material_editor.color.as_mut() {
            edit.recorded |= changed;
        }
        cx.notify();
    }
}

/// The graph without canvas layout, which previews do not depend on.
fn layout_free(graph: &ShaderGraph) -> ShaderGraph {
    let mut graph = graph.clone();
    for node in &mut graph.nodes {
        node.position = [0.; 2];
    }
    graph.reroutes.clear();
    graph
}

/// The parts of the graph its generated code depends on.
fn surface_graph(graph: &ShaderGraph) -> ShaderGraph {
    let mut graph = layout_free(graph);
    for node in &mut graph.nodes {
        node.collapsed = false;
        node.preview = false;
    }
    graph
}

/// Whether material `id`, or a new one, can drive a shader of its own without
/// the project passing the number of different shaders it can be saved with.
/// `code` is that shader when it is known: one other materials use takes no
/// room.
fn room_for_shader(scene: &Scene, id: Option<u64>, code: Option<&String>) -> bool {
    if scene.materials.len() + usize::from(id.is_none()) <= MAX_CUSTOM_SHADERS {
        return true;
    }
    let others: BTreeSet<_> = scene
        .materials
        .iter()
        .filter(|data| Some(data.id) != id && data.material.shader == ShaderKind::Custom)
        .map(|data| (data.material.custom_language, &data.material.custom_code))
        .collect();
    others.len() < MAX_CUSTOM_SHADERS
        || code.is_some_and(|code| others.contains(&(ShaderLanguage::Wgsl, code)))
}

fn no_room_for_shader() -> String {
    format!(
        "A project holds at most {MAX_CUSTOM_SHADERS} different shaders. Delete a material, or give two the same shader, then try again"
    )
}

/// The material without its generated code.
fn material_key(material: &Material) -> Material {
    let mut material = material.clone();
    material.graph = None;
    material.custom_code.clear();
    material.shader = ShaderKind::Pbr;
    material
}

pub(crate) fn linear_to_display(c: [f32; 3]) -> [f32; 3] {
    c.map(|v| {
        let v = v.clamp(0., 1.);
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    })
}

pub(crate) fn display_to_linear(c: [f32; 3]) -> [f32; 3] {
    c.map(|v| {
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// Display color as a `0xRRGGBB` swatch.
pub(crate) fn swatch(linear: [f32; 3]) -> u32 {
    let [r, g, b] = linear_to_display(linear).map(|v| (v * 255.).round() as u32);
    (r << 16) | (g << 8) | b
}

pub(crate) fn rgb_to_hsv(c: [f32; 3]) -> [f32; 3] {
    let max = c[0].max(c[1]).max(c[2]);
    let min = c[0].min(c[1]).min(c[2]);
    let d = max - min;
    let h = if d <= 1e-6 {
        0.
    } else if max == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.) / 6.
    } else if max == c[1] {
        ((c[2] - c[0]) / d + 2.) / 6.
    } else {
        ((c[0] - c[1]) / d + 4.) / 6.
    };
    let s = if max <= 1e-6 { 0. } else { d / max };
    [h, s, max]
}

pub(crate) fn hsv_to_rgb(hsv: [f32; 3]) -> [f32; 3] {
    let [h, s, v] = hsv;
    let h = (h.rem_euclid(1.)) * 6.;
    let c = v * s;
    let x = c * (1. - (h % 2. - 1.).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.),
        1 => (x, c, 0.),
        2 => (0., c, x),
        3 => (0., x, c),
        4 => (x, 0., c),
        _ => (c, 0., x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

fn color_moved(s: &mut Studio, position: Point<Pixels>, _: Modifiers, cx: &mut Context<Studio>) {
    s.color_drag(position, true, cx);
}

fn color_released(
    s: &mut Studio,
    _: Point<Pixels>,
    _: Modifiers,
    _: &mut Window,
    cx: &mut Context<Studio>,
) {
    if let Some(edit) = s.material_editor.color.as_mut() {
        edit.drag = None;
        edit.recorded = false;
    }
    cx.notify();
}

/// The HSV popover for the open color edit, drawn above everything.
pub(crate) fn color_popover(
    t: Colors,
    s: &Studio,
    window: &Window,
    cx: &mut Context<Studio>,
) -> Option<AnyElement> {
    let edit = s.material_editor.color.as_ref()?;
    let linear = display_to_linear(hsv_to_rgb(edit.hsv));
    let hsv = edit.hsv;
    let labels = ["Hue", "Saturation", "Value"];
    let mut card = popover(t)
        .id("color-popover")
        .w(px(236.))
        .p(px(SP_3))
        .gap(px(SP_2))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            row()
                .gap(px(SP_2))
                .child(
                    div()
                        .w(px(44.))
                        .h(px(28.))
                        .rounded(px(R_SM))
                        .border_1()
                        .border_color(rgb(t.border_strong))
                        .bg(rgb(swatch(linear))),
                )
                .child(
                    col()
                        .child(
                            div()
                                .text_size(px(TEXT_MD))
                                .text_color(rgb(t.text))
                                .tabular()
                                .child(format!("#{:06X}", swatch(linear))),
                        )
                        .child(
                            div()
                                .text_size(px(TEXT_SM))
                                .text_color(rgb(t.text_faint))
                                .tabular()
                                .child(format!(
                                    "Linear {:.3}, {:.3}, {:.3}",
                                    linear[0], linear[1], linear[2]
                                )),
                        ),
                ),
        );
    for channel in 0..3 {
        let bars = edit.bars.clone();
        card = card.child(
            col()
                .gap(px(3.))
                .child(
                    row()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_muted))
                        .child(labels[channel])
                        .child(spacer())
                        .child(
                            div()
                                .tabular()
                                .text_color(rgb(t.text))
                                .child(format!("{:.2}", hsv[channel])),
                        ),
                )
                .child(
                    div()
                        .id(("color-bar", channel))
                        .h(px(14.))
                        .w_full()
                        .rounded(px(R_XS))
                        .overflow_hidden()
                        .cursor_pointer()
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    let mut all = bars.get();
                                    all[channel] = bounds;
                                    bars.set(all);
                                },
                                move |bounds, _, window, _| {
                                    paint_bar(window, bounds, hsv, channel);
                                },
                            )
                            .size_full(),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some(edit) = s.material_editor.color.as_mut() {
                                    edit.drag = Some(channel);
                                    edit.recorded = false;
                                }
                                s.color_drag(event.position, true, cx);
                            }),
                        ),
                ),
        );
    }
    if edit.drag.is_some() {
        card = card.child(crate::ui::dock::pointer_capture(
            cx,
            color_moved,
            color_released,
        ));
    }
    let size = window.viewport_size();
    Some(
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                // A press anywhere else closes the popover.
                div()
                    .id("color-dismiss")
                    .w(size.width)
                    .h(size.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, _, cx| {
                            cx.stop_propagation();
                            s.material_editor.color = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        anchored()
                            .position(edit.anchor)
                            .snap_to_window_with_margin(px(8.))
                            .child(card),
                    ),
            ),
        )
        .with_priority(2)
        .into_any_element(),
    )
}

fn paint_bar(window: &mut Window, bounds: Bounds<Pixels>, hsv: [f32; 3], channel: usize) {
    let steps = 48;
    let width = bounds.size.width / steps as f32;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let mut c = hsv;
        c[channel] = t;
        if channel == 0 {
            c[1] = c[1].max(0.6);
            c[2] = c[2].max(0.8);
        }
        let [r, g, b] = hsv_to_rgb(c).map(|v| (v.clamp(0., 1.) * 255.).round() as u32);
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + width * i as f32, bounds.top()),
                size(width + px(0.5), bounds.size.height),
            ),
            rgb((r << 16) | (g << 8) | b),
        ));
    }
    let x = bounds.left() + bounds.size.width * hsv[channel];
    window.paint_quad(
        fill(
            Bounds::new(
                point(x - px(2.), bounds.top()),
                size(px(4.), bounds.size.height),
            ),
            rgb(0xffffff),
        )
        .border_widths(px(1.))
        .border_color(rgb(0x000000)),
    );
}

/// Images for every node preview: (node id, image) pairs.
pub(crate) fn preview_image(preview: &sg::eval::Preview) -> Option<Arc<RenderImage>> {
    let mut bgra = preview.rgba.clone();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let image = image::RgbaImage::from_raw(preview.width, preview.height, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(image)
    ])))
}

#[cfg(test)]
mod tests {
    use super::{SurfaceDriver, surface_driver};
    use supersolid_core::shader_graph::ShaderGraph;
    use supersolid_core::{Material, ShaderKind};

    #[test]
    fn surface_driver_tells_graphs_from_code_and_detached_materials() {
        let mut material = Material::default();
        assert_eq!(surface_driver(&material), None, "plain OpenPBR");
        material.shader = ShaderKind::Glass;
        assert_eq!(surface_driver(&material), None, "glass shortcut");

        // Hand-written code.
        material.shader = ShaderKind::Custom;
        material.custom_code = "surface.base_color = vec3f(1.0);".into();
        assert_eq!(surface_driver(&material), Some(SurfaceDriver::Code));

        // A graph whose generated code is the material's code.
        material.graph = Some(ShaderGraph::new_default());
        material.sync_graph().unwrap();
        assert_eq!(surface_driver(&material), Some(SurfaceDriver::Graph));

        // Typed over the generated code: the code drives, not the graph.
        material.custom_code = "surface.roughness = 0.2;".into();
        assert_eq!(surface_driver(&material), Some(SurfaceDriver::Code));

        // Detached: OpenPBR drives again; the graph and code are kept, and
        // the next graph sync takes over once more.
        material.sync_graph().unwrap();
        material.shader = ShaderKind::Pbr;
        assert_eq!(surface_driver(&material), None);
        assert!(material.graph.is_some() && material.code_from_graph());
        material.sync_graph().unwrap();
        assert_eq!(surface_driver(&material), Some(SurfaceDriver::Graph));
    }
}
