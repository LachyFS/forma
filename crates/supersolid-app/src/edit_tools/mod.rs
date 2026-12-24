//! Polygon modelling in Edit mode: the modifier cage, interactive edit tools
//! (loop cut, knife, bevel, bridge, inset, extrude individual, spin, screw),
//! selection tools, the merge / delete / UV menus, proportional editing and
//! the modifier stack's commands.
//!
//! Everything here edits the *cage*: the object's base mesh before its
//! modifiers (`Scene::cage_instance`). Component indices in the selection,
//! picking and every operator refer to it, while the viewport keeps drawing
//! the evaluated mesh with the cage's wire laid over it.
//!
//! Hooks other code calls (each a one-line call from a shared file):
//! - `Studio::model_key` from `Studio::on_key`, before box select and
//!   transforms;
//! - `Studio::model_before_command` from `Studio::execute`;
//! - `Studio::model_mouse_down|move|up`, `model_scroll` from the viewport and
//!   the window's mouse-up handler;
//! - `Studio::model_overlay` / `overlay::paint` from the viewport canvas;
//! - `Studio::model_tool_hud` / `model_adjust_panel` from `ui::slots`;
//! - `Studio::edit_chips` from `ui::hud::viewport_area`;
//! - `floating` from `ui::render` (menus and popovers);
//! - `Studio::model_hints` from the status bar;
//! - `palette_commands`, `command_info`, `command_icon`, `command_group`,
//!   `command_keywords` from the command list;
//! - `ModelField` through `Field::Model` (value, commit, scrub, Tab order).
pub(crate) mod cage;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod capture;
pub(crate) mod hud;
pub(crate) mod menus;
mod ops;
pub(crate) mod overlay;
pub(crate) mod select;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod smoke;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
pub(crate) mod tool;

pub(crate) use hud::floating;
pub(crate) use tool::{ToolKind, ToolParam};

use crate::app::{Command, EditMode, Field, Studio};
use crate::ui::assets::Icon;
use crate::ui::commands::CommandInfo;
use crate::ui::modifiers::{ModChoice, ModParam, ModToggle, ModifierType};
use crate::{command_modifier, platform_shortcut};
use glam::Vec2;
use gpui::{Context, KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, ScrollEvent, Window};
use std::collections::BTreeSet;
use supersolid_core::{MeshElement, ModifierKind};

/// Everything the modelling tools keep between frames, in one `Studio` field.
#[derive(Default)]
pub(crate) struct ModelState {
    /// The running interactive tool, if any.
    pub tool: Option<tool::ActiveTool>,
    /// The last finished tool, for the adjust-last-operation panel.
    pub last: Option<tool::LastOp>,
    /// Tool values, remembered between uses.
    pub params: tool::Params,
    pub proportional: Proportional,
    /// The open edit menu or popover.
    pub menu: Option<menus::MenuState>,
    /// Modifier stack panel state (expanded rows, drag reorder).
    pub modifiers: crate::ui::modifiers::ModifierUi,
    /// The UV editor split.
    pub uv: crate::ui::uv_editor::UvState,
    /// An Alt-press that becomes a loop select if released without moving.
    pub pending: Option<PendingClick>,
    /// The selected components in the order they were clicked, oldest first.
    /// `None` stands for any selected before the first click. Cleared with
    /// the component selection.
    pub clicks: Vec<Option<MeshElement>>,
    /// Set while an unwrap runs in the background; the flag calls it off.
    pub unwrapping: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Wheel travel not yet turned into a step.
    pub scroll: f32,
    /// The cage wire, cached per revision, camera and viewport.
    pub cage: cage::CageCache,
    /// The inspector's Edit mesh block shows its less used tools.
    pub more_tools: bool,
}

/// Proportional editing settings (Blender's `O`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Proportional {
    pub enabled: bool,
    pub falloff: Falloff,
    /// World-space radius in metres.
    pub radius: f32,
    /// Measure along edges, so unconnected parts stay put.
    pub connected: bool,
}

impl Default for Proportional {
    fn default() -> Self {
        Self {
            enabled: false,
            falloff: Falloff::Smooth,
            radius: 1.0,
            connected: false,
        }
    }
}

/// Proportional falloff curves, in the order the picker lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Falloff {
    Smooth,
    Sphere,
    Root,
    InverseSquare,
    Sharp,
    Linear,
    Constant,
    Random,
}

impl Falloff {
    pub(crate) const ALL: [Self; 8] = [
        Self::Smooth,
        Self::Sphere,
        Self::Root,
        Self::InverseSquare,
        Self::Sharp,
        Self::Linear,
        Self::Constant,
        Self::Random,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Smooth => "Smooth",
            Self::Sphere => "Sphere",
            Self::Root => "Root",
            Self::InverseSquare => "Inverse square",
            Self::Sharp => "Sharp",
            Self::Linear => "Linear",
            Self::Constant => "Constant",
            Self::Random => "Random",
        }
    }

    pub(crate) fn core(self) -> supersolid_core::ProportionalFalloff {
        use supersolid_core::ProportionalFalloff as P;
        match self {
            Self::Smooth => P::Smooth,
            Self::Sphere => P::Sphere,
            Self::Root => P::Root,
            Self::InverseSquare => P::InverseSquare,
            Self::Sharp => P::Sharp,
            Self::Linear => P::Linear,
            Self::Constant => P::Constant,
            Self::Random => P::Random(7),
        }
    }

    /// The curve's weight at `t` (0 at the selection, 1 at the radius), for
    /// the picker's thumbnails.
    pub(crate) fn sample(self, t: f32) -> f32 {
        self.core().evaluate(t)
    }
}

/// A press that may still become a click.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingClick {
    pub position: Vec2,
    pub camera: supersolid_core::Camera,
    pub ring: bool,
    pub extend: bool,
}

/// Mesh components to delete or dissolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    Vertices,
    Edges,
    Faces,
}

impl Domain {
    pub(crate) fn of(mode: EditMode) -> Self {
        match mode {
            EditMode::Vertex => Self::Vertices,
            EditMode::Edge => Self::Edges,
            _ => Self::Faces,
        }
    }
}

/// How Merge (M) joins the selected vertices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeKind {
    Center,
    Collapse,
    First,
    Last,
    Distance,
}

/// UV projections offered beside Unwrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Projection {
    Smart,
    Cube,
    Cylinder,
    Sphere,
}

/// On/off options of the running tool and the last operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolToggle {
    Even,
    Flip,
    Clamp,
    Vertices,
    CutThrough,
    AngleSnap,
    Snap,
    Individual,
    Outset,
    Merge,
    Reverse,
}

/// Commands of the modelling tools, the edit menus and the modifier stack.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModelCommand {
    /// Start an interactive edit tool.
    Tool(ToolKind),
    ToolDone,
    ToolCancel,
    Toggle(ToolToggle),
    /// Open (or close) an edit menu at the pointer.
    Menu(menus::EditMenu),
    Merge(MergeKind),
    Delete(Domain),
    Dissolve(Domain),
    /// Delete in the current select mode (Delete).
    /// Dissolve in the current select mode (Shift Delete).
    DissolveInMode,
    SelectMore,
    SelectLess,
    /// Loop or ring through the active edge.
    SelectLoop,
    SelectRing,
    SelectShortestPath,
    Seam(bool),
    Sharp(bool),
    ToggleProportional,
    ToggleConnected,
    SetFalloff(Falloff),
    /// Unwrap with angle based (false) or conformal (true) flattening.
    Unwrap(bool),
    Project(Projection),
    PackIslands,
    /// Turn the selected faces' UVs a quarter turn about their center.
    RotateUvs,
    /// Mirror the selected faces' UVs left to right about their center.
    MirrorUvs,
    AverageIslandScale,
    SeamsFromIslands,
    ToggleUvEditor,
    ToggleUvChecker,
    ToggleUvSync,
    /// Modifier stack.
    AddModifier(ModifierType),
    /// ⌘B in Object mode: a Bevel modifier, then its width drag.
    AddBevelModifier,
    ModifierToggle(u8, ModToggle),
    ModifierChoice(u8, ModChoice),
    ExpandModifier(u8),
    CollapseModifiers,
    ApplyModifier(u8),
    ApplyAllModifiers,
    RemoveModifier(u8),
    DuplicateModifier(u8),
    MoveModifier(u8, u8),
    CopyModifiersToSelected,
    /// Open geometry nodes modifier `i`'s graph in the Nodes tab.
    EditNodeGraph(u8),
    /// Flip boolean exposed input `input` of geometry nodes modifier `i`.
    NodeInputToggle(u8, u8),
}

impl ModelCommand {
    /// Commands of the running tool itself, and those that only change what
    /// is shown or how the next edit behaves. The rest edit the document.
    fn keeps_tool(self) -> bool {
        matches!(
            self,
            // Starting a tool ends the running one itself.
            Self::Tool(_)
                | Self::ToolDone
                | Self::ToolCancel
                | Self::Toggle(_)
                | Self::Menu(_)
                | Self::SelectShortestPath
                | Self::ToggleProportional
                | Self::ToggleConnected
                | Self::SetFalloff(_)
                | Self::ToggleUvEditor
                | Self::ToggleUvChecker
                | Self::ToggleUvSync
                | Self::ExpandModifier(_)
                | Self::CollapseModifiers
                | Self::EditNodeGraph(_)
        )
    }
}

/// Numeric values the modelling UI edits through the shared field machinery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelField {
    Tool(ToolParam),
    Modifier(u8, ModParam),
    /// One component of an exposed input of a geometry nodes modifier.
    NodeInput {
        modifier: u8,
        input: u8,
        component: u8,
        integer: bool,
    },
    Radius,
    /// One axis of the median of the selected vertices, in world space.
    Median(u8),
}

impl ModelField {
    /// Display units per pointer pixel when scrubbing, and decimals typed.
    pub(crate) fn scrub_step(self) -> (f32, usize) {
        match self {
            Self::Tool(param) => param.scrub_step(),
            Self::Modifier(_, param) => param.scrub_step(),
            Self::NodeInput { integer: true, .. } => (0.1, 0),
            Self::NodeInput { .. } => (0.01, 3),
            Self::Radius | Self::Median(_) => (0.01, 2),
        }
    }

    /// The next field in Tab order (within one tool or one modifier).
    pub(crate) fn next(self, backwards: bool) -> Self {
        let step = |group: &[Self]| -> Self {
            let Some(index) = group.iter().position(|f| *f == self) else {
                return self;
            };
            let len = group.len();
            group[if backwards {
                (index + len - 1) % len
            } else {
                (index + 1) % len
            }]
        };
        match self {
            Self::Tool(param) => {
                let group: Vec<Self> = param.group().iter().map(|p| Self::Tool(*p)).collect();
                step(&group)
            }
            Self::Modifier(index, param) => {
                let group: Vec<Self> = param
                    .group()
                    .iter()
                    .map(|p| Self::Modifier(index, *p))
                    .collect();
                step(&group)
            }
            Self::NodeInput { .. } | Self::Radius => self,
            Self::Median(axis) => Self::Median(if backwards {
                (axis + 2) % 3
            } else {
                (axis + 1) % 3
            }),
        }
    }
}

/// Whether a scrub of `field` keeps its own undo step (tool values amend the
/// running tool or the last operation, never the document history).
pub(crate) fn owns_undo(field: Field) -> bool {
    matches!(
        field,
        Field::Model(ModelField::Tool(_) | ModelField::Radius)
    )
}

impl EditMode {
    /// The core's select mode for this mode's components.
    pub(crate) fn select_mode(self) -> supersolid_core::SelectMode {
        match self {
            Self::Vertex => supersolid_core::SelectMode::Vertex,
            Self::Edge => supersolid_core::SelectMode::Edge,
            _ => supersolid_core::SelectMode::Face,
        }
    }
}

impl Studio {
    /// Component editing on an editable mesh (not a CAD part).
    pub(crate) fn mesh_editing(&self) -> bool {
        self.edit_mode.is_component()
            && self.part_editing().is_none()
            && self
                .selected
                .and_then(|id| self.scene.object(id))
                .is_some_and(|object| object.data.is_editable_mesh())
    }

    /// The selected object's editable cage, for Edit-mode tools.
    pub(crate) fn selected_cage(&self) -> Option<supersolid_core::MeshInstance<'_>> {
        self.selected.and_then(|id| self.scene.cage_instance(id))
    }

    pub(crate) fn select_mode(&self) -> supersolid_core::SelectMode {
        self.edit_mode.select_mode()
    }

    /// Replace the component selection with `selection` in the current mode.
    pub(crate) fn set_mesh_selection(&mut self, selection: &supersolid_core::MeshSelection) {
        let elements = selection.to_elements(self.select_mode());
        self.set_components(elements);
    }

    /// Note where the pointer is before something starts to follow it: the
    /// viewport does not see it move over the palette or a panel.
    pub(crate) fn find_pointer(&mut self, window: &Window) {
        self.last_mouse = crate::viewport::mouse_point(window.mouse_position());
    }

    /// End a running tool, or keep the ⌘B modifier being dragged, before
    /// something else edits the document. The edit then starts from the real
    /// scene instead of a preview, and undo steps stay in order.
    pub(crate) fn end_live_tool(&mut self, cx: &mut Context<Self>) {
        self.cancel_model_tool(cx);
        self.finish_width_drag(false, cx);
        self.end_uv_drag(false, cx);
    }

    /// [`Self::end_live_tool`] before `field` changes, unless it belongs to
    /// what is running.
    pub(crate) fn end_live_tool_for(&mut self, field: Field, cx: &mut Context<Self>) {
        let own = match field {
            Field::Model(ModelField::Modifier(index, _)) => self.drags_width_of(index as usize),
            _ => owns_undo(field),
        };
        if !own {
            self.end_live_tool(cx);
        }
    }

    /// Run `command` if it belongs to the modelling tools; otherwise end a
    /// running tool before a command that changes the document.
    pub(crate) fn model_before_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if matches!(
            command,
            Command::Extrude
                | Command::Inset
                | Command::Bevel
                | Command::Duplicate
                | Command::Model(ModelCommand::Tool(_))
        ) {
            self.find_pointer(window);
        }
        if let Command::Model(command) = command {
            self.model.menu = None;
            if !command.keeps_tool() {
                self.end_live_tool(cx);
            }
            self.model_command(command, window, cx);
            return true;
        }
        if matches!(command, Command::Undo | Command::Redo)
            && (self.model.tool.is_some() || self.model.modifiers.width_drag.is_some())
        {
            // Undo while a tool runs is about the tool, never the edit before
            // it: the knife gives back its last point, the others cancel.
            if command == Command::Redo {
                self.status = "Finish or cancel the tool first, then redo".into();
            } else if !self.remove_knife_point(cx) {
                self.cancel_model_tool(cx);
                self.finish_width_drag(true, cx);
            }
            return true;
        }
        if !keeps_tool(command) {
            self.end_live_tool(cx);
        }
        self.model.menu = None;
        false
    }

    pub(crate) fn model_command(
        &mut self,
        command: ModelCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ModelCommand as M;
        match command {
            M::Tool(kind) => self.start_model_tool(kind, window, cx),
            M::ToolDone if self.model.modifiers.width_drag.is_some() => {
                self.finish_width_drag(false, cx)
            }
            M::ToolCancel if self.model.modifiers.width_drag.is_some() => {
                self.finish_width_drag(true, cx)
            }
            M::ToolDone => self.finish_model_tool(cx),
            M::ToolCancel => self.cancel_model_tool(cx),
            M::Toggle(toggle) => self.toggle_tool_option(toggle, cx),
            M::Menu(menu) => self.open_edit_menu(menu, window, cx),
            M::Merge(kind) => self.merge_selection(kind, cx),
            M::Delete(domain) => self.delete_domain(domain, cx),
            M::Dissolve(domain) => self.dissolve_domain(domain, cx),
            M::DissolveInMode => self.dissolve_domain(Domain::of(self.edit_mode), cx),
            M::SelectMore => self.grow_selection(true, cx),
            M::SelectLess => self.grow_selection(false, cx),
            M::SelectLoop => self.select_through_active(false, cx),
            M::SelectRing => self.select_through_active(true, cx),
            M::SelectShortestPath => {
                self.status = platform_shortcut(
                    "⌘-click a second element to select the shortest path",
                    "Ctrl-click a second element to select the shortest path",
                )
                .into();
                cx.notify();
            }
            M::Seam(mark) => self.mark_edges(true, mark, cx),
            M::Sharp(mark) => self.mark_edges(false, mark, cx),
            M::ToggleProportional => {
                self.model.proportional.enabled = !self.model.proportional.enabled;
                self.status = if self.model.proportional.enabled {
                    format!(
                        "Proportional editing on · {} · {} · scroll while moving to resize",
                        self.model.proportional.falloff.label(),
                        crate::sketch::overlay::format_length(self.model.proportional.radius)
                    )
                } else {
                    "Proportional editing off".into()
                };
                self.refresh_transform(cx);
            }
            M::ToggleConnected => {
                let p = &mut self.model.proportional;
                p.connected = !p.connected;
                p.enabled = true;
                self.status = if p.connected {
                    "Proportional editing · Connected only".into()
                } else {
                    "Proportional editing · All vertices in range".into()
                };
                self.refresh_transform(cx);
            }
            M::SetFalloff(falloff) => {
                self.model.proportional.falloff = falloff;
                self.model.proportional.enabled = true;
                self.status = format!("Proportional falloff · {}", falloff.label());
                self.refresh_transform(cx);
            }
            M::Unwrap(conformal) => self.uv_unwrap(conformal, cx),
            M::Project(projection) => self.uv_project(projection, cx),
            M::PackIslands => self.uv_pack(cx),
            M::RotateUvs => self.uv_turn(true, cx),
            M::MirrorUvs => self.uv_turn(false, cx),
            M::AverageIslandScale => self.uv_average_scale(cx),
            M::SeamsFromIslands => self.uv_seams_from_islands(cx),
            M::ToggleUvEditor => {
                let open = !self.uv_editor_visible();
                // The pane shows the faces Edit mode works on.
                if open && !self.mesh_editing() {
                    if self.modifier_target().is_none() {
                        self.status = "Edit a mesh first · Tab enters Edit mode".into();
                        cx.notify();
                        return;
                    }
                    self.execute(Command::SetEditMode(self.last_edit_mode), window, cx);
                    if !self.mesh_editing() {
                        return;
                    }
                }
                self.model.uv.open = open;
                // Every opening starts with the tile fitted to the pane.
                self.model.uv.zoom = 1.;
                self.model.uv.pan = glam::Vec2::ZERO;
                self.model.uv.hover = None;
                self.status = if self.model.uv.open {
                    "UV editor · Islands of the selected faces · ⌥U closes".into()
                } else {
                    "UV editor closed".into()
                };
                self.invalidate(false, cx);
            }
            M::ToggleUvChecker => {
                self.model.uv.checker = !self.model.uv.checker;
                // Material Preview shows the checker on the mesh too.
                self.invalidate(false, cx);
            }
            M::ToggleUvSync => {
                self.model.uv.sync = !self.model.uv.sync;
                cx.notify();
            }
            M::AddModifier(kind) => {
                if let Some(index) = self.add_modifier(kind, cx) {
                    self.reveal_modifier(index, window, cx);
                    if kind.is_nodes() {
                        self.open_geometry_nodes(index, window, cx);
                    }
                }
            }
            M::AddBevelModifier => self.add_bevel_modifier(window, cx),
            M::ModifierToggle(index, toggle) => self.toggle_modifier(index as usize, toggle, cx),
            M::ModifierChoice(index, choice) => self.choose_modifier(index as usize, choice, cx),
            M::ExpandModifier(index) => {
                if self.expand_modifier(index as usize, cx) {
                    self.reveal_modifier(index as usize, window, cx);
                    // The node tab follows the geometry nodes row last opened.
                    let nodes = self.modifier_target().filter(|id| {
                        self.scene
                            .object_modifiers(*id)
                            .and_then(|stack| stack.get(index as usize))
                            .is_some_and(|m| matches!(m.kind, ModifierKind::Nodes(_)))
                    });
                    if let Some(id) = nodes {
                        self.material_editor.nodes.geometry = Some((id, index as usize));
                    }
                }
            }
            M::CollapseModifiers => {
                self.model.modifiers.expanded.clear();
                cx.notify();
            }
            M::ApplyModifier(index) => self.apply_modifier(index as usize, cx),
            M::ApplyAllModifiers => self.apply_all_modifiers(cx),
            M::RemoveModifier(index) => self.remove_modifier(index as usize, cx),
            M::DuplicateModifier(index) => self.duplicate_modifier(index as usize, cx),
            M::MoveModifier(from, to) => self.move_modifier(from as usize, to as usize, cx),
            M::CopyModifiersToSelected => self.copy_modifiers_to_selected(cx),
            M::EditNodeGraph(index) => self.open_geometry_nodes(index as usize, window, cx),
            M::NodeInputToggle(index, input) => {
                self.toggle_node_input(index as usize, input as usize, cx)
            }
        }
        cx.notify();
    }

    /// Re-run a live transform after a proportional setting changed.
    fn refresh_transform(&mut self, cx: &mut Context<Self>) {
        if self.transform_drag.is_some() {
            self.update_transform(self.last_mouse, false, false, cx);
        } else {
            cx.notify();
        }
    }

    /// Keyboard for the open menu, a running tool, proportional editing
    /// during transforms and the Edit-mode shortcuts. Returns whether it used
    /// the key.
    pub(crate) fn model_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.model.menu.is_some() {
            return self.menu_key(event, window, cx);
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" && self.model.uv.drag.is_some() {
            self.end_uv_drag(true, cx);
            return true;
        }
        let mods = event.keystroke.modifiers;
        let plain = !mods.platform && !mods.control && !mods.alt;
        if self.model.modifiers.width_drag.is_some() && self.active_field.is_none() {
            match key {
                "enter" => self.finish_width_drag(false, cx),
                "escape" => self.finish_width_drag(true, cx),
                _ if mods.platform || mods.control => return false,
                _ => {}
            }
            return true;
        }
        if self.transform_drag.is_some() {
            if !self.edit_mode.is_component() {
                return false;
            }
            match key {
                "o" if plain && !mods.shift => {
                    self.model_command(ModelCommand::ToggleProportional, window, cx);
                    true
                }
                "[" | "]" if plain && self.model.proportional.enabled => {
                    self.scale_radius(if key == "]" { 1.15 } else { 1. / 1.15 }, cx);
                    true
                }
                "pageup" | "pagedown" if self.model.proportional.enabled => {
                    self.scale_radius(if key == "pageup" { 1.15 } else { 1. / 1.15 }, cx);
                    true
                }
                _ => false,
            }
        } else if self.box_select.is_some() {
            false
        } else if self.model.tool.is_some() {
            self.model_tool_key(event, window, cx)
        } else if key == "escape" && self.cancel_unwrap(cx) {
            true
        } else {
            self.edit_shortcut(event, window, cx)
        }
    }

    /// Edit-mode shortcuts that start tools or open menus.
    fn edit_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use ModelCommand as M;
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let editing = self.mesh_editing();
        let command = if command_modifier(mods) {
            match key {
                "r" if editing && !mods.shift && !mods.alt => Some(M::Tool(ToolKind::LoopCut)),
                "b" if editing && !mods.alt => Some(M::Tool(ToolKind::Bevel)),
                "b" if !self.edit_mode.is_component() && self.selected_mesh_object() => {
                    Some(M::AddBevelModifier)
                }
                "e" if editing && !mods.alt => Some(M::Seam(!mods.shift)),
                "=" | "+" if editing => Some(M::SelectMore),
                "-" if editing => Some(M::SelectLess),
                _ => None,
            }
        } else if mods.platform || mods.control || mods.function {
            None
        } else if editing && !event.is_held {
            match key {
                "k" if !mods.alt && !mods.shift => Some(M::Tool(ToolKind::Knife)),
                "m" if !mods.alt && !mods.shift => Some(M::Menu(menus::EditMenu::Merge)),
                "x" if !mods.alt && !mods.shift => Some(M::Menu(menus::EditMenu::Delete)),
                "backspace" | "delete" if mods.shift => Some(M::DissolveInMode),
                "o" if mods.alt => Some(M::ToggleConnected),
                "o" if !mods.shift => Some(M::ToggleProportional),
                "u" if mods.alt => Some(M::ToggleUvEditor),
                "u" if !mods.shift => Some(M::Menu(menus::EditMenu::Uv)),
                _ => None,
            }
        } else {
            None
        };
        let Some(command) = command else {
            return false;
        };
        self.execute(Command::Model(command), window, cx);
        true
    }

    /// Whether the active object is a mesh that can hold modifiers.
    pub(crate) fn selected_mesh_object(&self) -> bool {
        self.selected
            .and_then(|id| self.scene.object_modifiers(id))
            .is_some()
            && self
                .selected
                .and_then(|id| self.scene.object(id))
                .is_some_and(|object| object.data.is_editable_mesh())
    }

    fn scale_radius(&mut self, factor: f32, cx: &mut Context<Self>) {
        let p = &mut self.model.proportional;
        p.radius = (p.radius * factor).clamp(0.001, 1000.);
        self.status = format!(
            "Proportional radius {}",
            crate::sketch::overlay::format_length(p.radius)
        );
        self.refresh_transform(cx);
    }

    /// Wheel input for the running tool, or the proportional radius during a
    /// transform. Returns whether it used the event.
    pub(crate) fn model_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) -> bool {
        let wants = self
            .model
            .tool
            .as_ref()
            .is_some_and(|tool| tool.wheel_param().is_some())
            || self.model.modifiers.width_drag.is_some()
            || (self.transform_drag.is_some()
                && self.edit_mode.is_component()
                && self.model.proportional.enabled);
        if !wants {
            return false;
        }
        let delta = event.delta.pixel_delta(gpui::px(18.));
        let dy = f32::from(delta.y);
        if !dy.is_finite() {
            return true;
        }
        self.model.scroll += dy;
        let mut steps = 0;
        while self.model.scroll >= 18. {
            self.model.scroll -= 18.;
            steps += 1;
        }
        while self.model.scroll <= -18. {
            self.model.scroll += 18.;
            steps -= 1;
        }
        if steps == 0 {
            return true;
        }
        if self.model.modifiers.width_drag.is_some() {
            self.width_drag_segments(-steps, cx);
        } else if self.transform_drag.is_some() {
            self.scale_radius(1.1_f32.powi(-steps), cx);
        } else {
            self.step_wheel_param(-steps, cx);
        }
        true
    }

    /// Viewport presses for the running tool and the selection extras
    /// (Alt-click loop, Ctrl-click path, double-click loop). Returns whether
    /// it used the press.
    pub(crate) fn model_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.model.menu.take().is_some() {
            cx.notify();
            return true;
        }
        if self.model.modifiers.width_drag.is_some() {
            match event.button {
                MouseButton::Left => self.finish_width_drag(false, cx),
                MouseButton::Right => self.finish_width_drag(true, cx),
                _ => return false,
            }
            return true;
        }
        let position = crate::viewport::mouse_point(event.position);
        if self.model.tool.is_some() {
            // Middle and Alt drags still navigate while a tool runs.
            if event.button == MouseButton::Middle
                || (event.button == MouseButton::Left && event.modifiers.alt)
            {
                return false;
            }
            return self.tool_mouse_down(event.button, position, event.click_count, window, cx);
        }
        if event.button != MouseButton::Left || !self.mesh_editing() {
            return false;
        }
        let mods = event.modifiers;
        if mods.alt {
            // Alt-drag orbits; a release without travel selects a loop.
            self.model.pending = Some(PendingClick {
                position,
                camera: self.scene.camera,
                ring: mods.control || mods.platform,
                extend: mods.shift,
            });
            return false;
        }
        if (mods.control || mods.platform) && !self.box_select.is_some() {
            self.select_path_to(position, cx);
            return true;
        }
        if event.click_count == 2 && self.edit_mode != EditMode::Vertex {
            self.select_loop_at(position, false, mods.shift, cx);
            return true;
        }
        false
    }

    /// Pointer motion for the running tool. Never swallows navigation.
    pub(crate) fn model_mouse_move(&mut self, position: Vec2, cx: &mut Context<Self>) {
        if let Some(pending) = self.model.pending
            && pending.position.distance(position) > 4.
        {
            self.model.pending = None;
        }
        if self.model.modifiers.width_drag.is_some() {
            self.width_drag_moved(position, cx);
            return;
        }
        if self.model.tool.is_some() && self.navigation.is_none() {
            self.tool_pointer(position, cx);
        }
    }

    /// Window-wide release: finish an Alt-click loop select or a modifier
    /// drag.
    pub(crate) fn model_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if let Some(pending) = self.model.pending.take() {
            let position = crate::viewport::mouse_point(event.position);
            if pending.position.distance(position) <= 4. {
                // Undo the few pixels of orbit the press began.
                if self.scene.camera != pending.camera {
                    self.scene.camera = pending.camera;
                    self.invalidate(false, cx);
                }
                self.select_loop_at(pending.position, pending.ring, pending.extend, cx);
            }
        }
        if self.model.modifiers.dragging() {
            self.finish_modifier_drag(cx);
        }
        let _ = cx;
    }

    /// Status bar hints for the running tool or menu.
    pub(crate) fn model_hints(&self) -> Option<Vec<(&'static str, &'static str)>> {
        if self.model.menu.is_some() {
            return Some(vec![("↑ ↓", "Choose"), ("Return", "Run"), ("Esc", "Close")]);
        }
        if self.model.modifiers.width_drag.is_some() {
            return Some(vec![
                ("Move", "Width"),
                ("Wheel", "Segments"),
                ("Click", "Apply"),
                ("Esc", "Cancel"),
            ]);
        }
        if let Some(tool) = self.model.tool.as_ref() {
            return Some(tool.hints());
        }
        // The keys for a drag come first while there is one.
        (self.model.unwrapping.is_some() && self.transform_drag.is_none())
            .then(|| vec![("Esc", "Cancel unwrap")])
    }

    /// The value shown in a model field.
    pub(crate) fn model_field_value(&self, field: ModelField) -> Option<f32> {
        match field {
            ModelField::Tool(param) => self.tool_param_value(param),
            ModelField::Modifier(index, param) => self.modifier_param_value(index as usize, param),
            ModelField::NodeInput {
                modifier,
                input,
                component,
                ..
            } => self.node_input_value(modifier as usize, input as usize, component as usize),
            ModelField::Radius => Some(self.model.proportional.radius),
            ModelField::Median(axis) => self
                .mesh_editing()
                .then(|| self.shown_center())
                .flatten()
                .map(|center| center[axis.min(2) as usize]),
        }
    }

    /// The text shown in a model field at rest.
    pub(crate) fn model_field_text(&self, field: ModelField) -> Option<String> {
        let value = self.model_field_value(field)?;
        Some(match field {
            ModelField::Tool(param) => param.format(value),
            ModelField::Modifier(_, param) => param.format(value),
            ModelField::NodeInput { integer: true, .. } => format!("{}", value.round() as i64),
            ModelField::NodeInput { .. } => {
                let text = format!("{value:.3}");
                let text = text.trim_end_matches('0').trim_end_matches('.');
                if text == "-0" {
                    "0".into()
                } else {
                    text.to_owned()
                }
            }
            ModelField::Radius => crate::sketch::overlay::format_length(value),
            ModelField::Median(_) => crate::transform::format_precision_value(value),
        })
    }

    /// Apply typed or scrubbed text to a model field.
    pub(crate) fn commit_model_field(
        &mut self,
        field: ModelField,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let unit = match field {
            ModelField::Tool(param) => param.unit(),
            ModelField::Modifier(_, param) => param.unit(),
            ModelField::NodeInput { integer: true, .. } => Unit::Count,
            ModelField::NodeInput { .. } => Unit::Plain,
            ModelField::Radius | ModelField::Median(_) => Unit::Length,
        };
        let parsed = match unit {
            Unit::Length => crate::transform::distance_value(text),
            Unit::Angle => crate::transform::angle_value(text).map(f32::to_degrees),
            Unit::Plain | Unit::Count => crate::props::parse_with_units(text, &["×"]),
        };
        let Some(mut value) = parsed.filter(|v| v.is_finite()) else {
            self.status = match unit {
                Unit::Length => "Enter a distance, e.g. 0.05, 5cm or 2mm",
                Unit::Angle => "Enter an angle in degrees, e.g. 30 or 45deg",
                _ => "Enter a number, e.g. 3 or (2+1)",
            }
            .into();
            cx.notify();
            return;
        };
        if unit == Unit::Count {
            value = value.round();
        }
        self.active_field = None;
        match field {
            ModelField::Tool(param) => self.set_tool_param(param, value, cx),
            ModelField::Modifier(index, param) => {
                self.set_modifier_param(index as usize, param, value, cx)
            }
            ModelField::NodeInput {
                modifier,
                input,
                component,
                ..
            } => self.set_node_input(
                modifier as usize,
                input as usize,
                component as usize,
                value,
                cx,
            ),
            ModelField::Radius => {
                self.model.proportional.radius = value.clamp(0.001, 1000.);
                self.refresh_transform(cx);
            }
            ModelField::Median(axis) => self.move_selection_median(axis.min(2) as usize, value, cx),
        }
    }

    /// Move the selected vertices so their median sits at `value` on
    /// `axis` (world space). One undo step, or part of a scrub's.
    pub(crate) fn move_selection_median(
        &mut self,
        axis: usize,
        value: f32,
        cx: &mut Context<Self>,
    ) {
        let (Some(id), Some(center)) = (self.selected, self.selection_center()) else {
            self.status = "Select vertices, edges or faces to move".into();
            cx.notify();
            return;
        };
        if !self.mesh_editing() {
            return;
        }
        let mut delta = glam::Vec3::ZERO;
        delta[axis] = value - center[axis];
        if delta.length_squared() < 1e-14 {
            self.status = "Value unchanged".into();
            cx.notify();
            return;
        }
        let vertices = self.component_vertices();
        let Some(world) = self.scene.world_transform(id) else {
            return;
        };
        // A scrub records its own undo step when it ends.
        let before = (!self.panels.is_scrubbing()).then(|| self.scene.clone());
        let Some(mesh) = self.scene.object_mesh_mut(id) else {
            return;
        };
        let operation = glam::Mat4::from_translation(delta);
        if let Err(error) = mesh.try_transform_vertices(&vertices, world, operation) {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        if let Some(before) = before {
            self.history.checkpoint_owned(before);
        }
        self.mark_edited();
        self.status = format!(
            "Moved {} · median {} {} m",
            crate::ui::format::plural(vertices.len(), "vertex", "vertices"),
            ["X", "Y", "Z"][axis],
            crate::transform::format_precision_value(value)
        );
        self.invalidate(true, cx);
    }
}

/// What a numeric value measures, for parsing and display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Length,
    /// Degrees.
    Angle,
    Plain,
    Count,
}

/// Commands that leave a running tool alone: navigation, shading and help.
fn keeps_tool(command: Command) -> bool {
    matches!(
        command,
        Command::FrameSelected
            | Command::FrameAll
            | Command::ViewFront
            | Command::ViewBack
            | Command::ViewRight
            | Command::ViewLeft
            | Command::ViewTop
            | Command::ViewBottom
            | Command::ViewPerspective
            | Command::ToggleProjection
            | Command::SetMode(_)
            | Command::ToggleGrid
            | Command::ToggleMeasurements
            | Command::TogglePalette
            | Command::ToggleHelp
    )
}

/// Palette rows for the modelling commands: label, shortcut, command.
pub(crate) fn palette_commands() -> Vec<(&'static str, &'static str, Command)> {
    use ModelCommand as M;
    let mut rows: Vec<(&'static str, &'static str, Command)> = Vec::new();
    let mut push = |command: M| {
        let info = command_info(command);
        rows.push((
            info.palette.unwrap_or(info.label),
            info.shortcut.unwrap_or(""),
            Command::Model(command),
        ));
    };
    for kind in ToolKind::ALL {
        push(M::Tool(kind));
    }
    for command in [
        M::Menu(menus::EditMenu::Merge),
        M::Merge(MergeKind::Center),
        M::Merge(MergeKind::Collapse),
        M::Merge(MergeKind::Distance),
        M::Menu(menus::EditMenu::Delete),
        M::DissolveInMode,
        M::Dissolve(Domain::Vertices),
        M::Dissolve(Domain::Edges),
        M::Dissolve(Domain::Faces),
        M::SelectLoop,
        M::SelectRing,
        M::SelectMore,
        M::SelectLess,
        M::SelectShortestPath,
        M::Seam(true),
        M::Seam(false),
        M::Sharp(true),
        M::Sharp(false),
        M::ToggleProportional,
        M::ToggleConnected,
        M::Menu(menus::EditMenu::Uv),
        M::Unwrap(false),
        M::Unwrap(true),
        M::Project(Projection::Smart),
        M::Project(Projection::Cube),
        M::Project(Projection::Cylinder),
        M::Project(Projection::Sphere),
        M::PackIslands,
        M::RotateUvs,
        M::MirrorUvs,
        M::AverageIslandScale,
        M::SeamsFromIslands,
        M::ToggleUvEditor,
        M::AddBevelModifier,
        M::Menu(menus::EditMenu::AddModifier),
        M::ApplyAllModifiers,
    ] {
        push(command);
    }
    for kind in ModifierType::ALL {
        push(M::AddModifier(kind));
    }
    rows
}

/// Label, palette label, shortcut and explanation of a modelling command.
pub(crate) struct ModelInfo {
    pub label: &'static str,
    /// A longer label for the command palette, where context is missing.
    pub palette: Option<&'static str>,
    pub shortcut: Option<&'static str>,
    pub detail: Option<&'static str>,
}

const fn model_info(label: &'static str) -> ModelInfo {
    ModelInfo {
        label,
        palette: None,
        shortcut: None,
        detail: None,
    }
}

impl ModelInfo {
    const fn key(mut self, shortcut: &'static str) -> Self {
        self.shortcut = Some(shortcut);
        self
    }
    const fn detail(mut self, detail: &'static str) -> Self {
        self.detail = Some(detail);
        self
    }
    const fn palette(mut self, label: &'static str) -> Self {
        self.palette = Some(label);
        self
    }
}

pub(crate) fn command_info(command: ModelCommand) -> ModelInfo {
    use crate::platform_shortcut as keys;
    use ModelCommand as M;
    match command {
        M::Tool(kind) => kind.info(),
        M::ToolDone => model_info("Done").key("Return"),
        M::ToolCancel => model_info("Cancel").key("Esc"),
        M::Toggle(ToolToggle::Even) => model_info("Even")
            .key("E")
            .detail("Keep the cut parallel to one side"),
        M::Toggle(ToolToggle::Flip) => model_info("Flip")
            .key("F")
            .detail("Measure the slide from the other side"),
        M::Toggle(ToolToggle::Clamp) => model_info("Clamp overlap")
            .key("C")
            .detail("Shrink the width where bevels would overlap"),
        M::Toggle(ToolToggle::Vertices) => model_info("Vertices")
            .key("V")
            .detail("Bevel the selected vertices instead of edges"),
        M::Toggle(ToolToggle::CutThrough) => model_info("Cut through")
            .key("X")
            .detail("Cut hidden faces behind the line too"),
        M::Toggle(ToolToggle::AngleSnap) => model_info("Angle snap")
            .key("C")
            .detail("Snap segments to 45° steps on screen"),
        M::Toggle(ToolToggle::Snap) => model_info("Snap")
            .key("S")
            .detail("Snap points to vertices"),
        M::Toggle(ToolToggle::Individual) => model_info("Individual")
            .key("I")
            .detail("Inset each face on its own"),
        M::Toggle(ToolToggle::Outset) => model_info("Outset")
            .key("O")
            .detail("Grow outward instead of inward"),
        M::Toggle(ToolToggle::Merge) => model_info("Merge")
            .key("M")
            .detail("Merge the loops instead of bridging"),
        M::Toggle(ToolToggle::Reverse) => model_info("Reverse")
            .key("R")
            .detail("Run the second loop the other way"),
        M::Menu(menus::EditMenu::Merge) => model_info("Merge…").key("M").palette("Merge vertices…"),
        M::Menu(menus::EditMenu::Delete) => model_info("Delete or dissolve…").key("X"),
        M::Menu(menus::EditMenu::Uv) => model_info("UV…").key("U").palette("UV mapping…"),
        M::Menu(menus::EditMenu::Falloff) => model_info("Proportional falloff…"),
        M::Menu(menus::EditMenu::AddModifier) => {
            model_info("Add modifier…").palette("Add modifier…")
        }
        M::Menu(menus::EditMenu::Stack) => model_info("Stack actions"),
        M::Menu(menus::EditMenu::ModifierRow(_)) => model_info("Modifier actions"),
        M::Merge(MergeKind::Center) => model_info("At center").palette("Merge at center"),
        M::Merge(MergeKind::Collapse) => model_info("Collapse")
            .palette("Merge collapse")
            .detail("Each connected group becomes one vertex"),
        M::Merge(MergeKind::First) => model_info("At first").palette("Merge at first selected"),
        M::Merge(MergeKind::Last) => model_info("At last").palette("Merge at last selected"),
        M::Merge(MergeKind::Distance) => model_info("By distance")
            .palette("Merge by distance")
            .detail("Weld selected vertices closer than 1 mm"),
        M::Delete(Domain::Vertices) => model_info("Vertices").palette("Delete vertices"),
        M::Delete(Domain::Edges) => model_info("Edges").palette("Delete edges"),
        M::Delete(Domain::Faces) => model_info("Faces").palette("Delete faces"),
        M::Dissolve(Domain::Vertices) => {
            model_info("Dissolve vertices").detail("Remove vertices, keeping the surface")
        }
        M::Dissolve(Domain::Edges) => {
            model_info("Dissolve edges").detail("Join the faces on both sides")
        }
        M::Dissolve(Domain::Faces) => model_info("Dissolve faces").detail("Join faces into one"),
        M::DissolveInMode => model_info("Dissolve")
            .key("⇧ Delete")
            .palette("Dissolve selection"),
        M::SelectMore => model_info("Select more").key(keys("⌘ +", "Ctrl++")),
        M::SelectLess => model_info("Select less").key(keys("⌘ -", "Ctrl+-")),
        M::SelectLoop => model_info("Select edge loop").key(keys("⌥ click", "Alt+click")),
        M::SelectRing => model_info("Select edge ring").key(keys("⌥ ⌘ click", "Ctrl+Alt+click")),
        M::SelectShortestPath => {
            model_info("Select shortest path").key(keys("⌘ click", "Ctrl+click"))
        }
        M::Seam(true) => model_info("Mark seam").key(keys("⌘ E", "Ctrl+E")),
        M::Seam(false) => model_info("Clear seam").key(keys("⇧ ⌘ E", "Ctrl+Shift+E")),
        M::Sharp(true) => model_info("Mark sharp"),
        M::Sharp(false) => model_info("Clear sharp"),
        M::ToggleProportional => model_info("Proportional editing")
            .key("O")
            .detail("Transforms pull nearby vertices along"),
        M::ToggleConnected => model_info("Proportional connected only").key(keys("⌥ O", "Alt+O")),
        M::SetFalloff(falloff) => model_info(falloff.label()),
        M::Unwrap(false) => model_info("Unwrap")
            .key("U then 1")
            .palette("Unwrap (angle based)")
            .detail("Flatten along seams with low stretch"),
        M::Unwrap(true) => model_info("Unwrap conformal").palette("Unwrap (conformal, LSCM)"),
        M::Project(Projection::Smart) => {
            model_info("Smart UV project").detail("Group faces by direction, then pack")
        }
        M::Project(Projection::Cube) => model_info("Cube projection"),
        M::Project(Projection::Cylinder) => model_info("Cylinder projection"),
        M::Project(Projection::Sphere) => model_info("Sphere projection"),
        M::PackIslands => {
            model_info("Pack islands").detail("Fit every island into the unit square")
        }
        M::RotateUvs => model_info("Rotate UVs 90°")
            .detail("Turn the selected faces' UVs a quarter turn about their center"),
        M::MirrorUvs => {
            model_info("Mirror UVs").detail("Flip the selected faces' UVs left to right")
        }
        M::AverageIslandScale => {
            model_info("Average island scale").detail("Give every island the same texel density")
        }
        M::SeamsFromIslands => model_info("Seams from islands"),
        M::ToggleUvEditor => model_info("UV editor")
            .key(keys("⌥ U", "Alt+U"))
            .palette("Show UV editor"),
        M::ToggleUvChecker => model_info("Checker backdrop"),
        M::ToggleUvSync => {
            model_info("Sync selection").detail("Select in the UV editor and the viewport together")
        }
        M::AddModifier(kind) => ModelInfo {
            label: kind.label(),
            palette: Some(kind.palette_label()),
            shortcut: None,
            detail: Some(kind.description()),
        },
        M::AddBevelModifier => model_info("Bevel modifier")
            .key(keys("⌘ B", "Ctrl+B"))
            .palette("Add bevel modifier")
            .detail("Round every sharp edge without changing the mesh"),
        M::ModifierToggle(_, toggle) => model_info(toggle.label()),
        M::ModifierChoice(_, choice) => model_info(choice.label()),
        M::ExpandModifier(_) => model_info("Show settings"),
        M::CollapseModifiers => model_info("Collapse all"),
        M::ApplyModifier(_) => model_info("Apply").detail("Bake this modifier into the mesh"),
        M::ApplyAllModifiers => model_info("Apply all")
            .palette("Apply all modifiers")
            .detail("Bake the whole stack into the mesh"),
        M::RemoveModifier(_) => model_info("Remove"),
        M::DuplicateModifier(_) => model_info("Duplicate"),
        M::MoveModifier(_, _) => model_info("Move"),
        M::CopyModifiersToSelected => model_info("Copy stack to selected"),
        M::EditNodeGraph(_) => {
            model_info("Edit graph").detail("Open the node graph in the Nodes tab")
        }
        M::NodeInputToggle(..) => model_info("Toggle input"),
    }
}

/// `command_info` in the shell's command list shape.
pub(crate) fn shell_info(command: ModelCommand) -> CommandInfo {
    let info = command_info(command);
    CommandInfo {
        label: info.label,
        shortcut: info.shortcut,
        detail: info.detail,
    }
}

pub(crate) fn command_icon(command: ModelCommand) -> Option<Icon> {
    use ModelCommand as M;
    Some(match command {
        M::Tool(kind) => kind.icon(),
        M::ToolDone => Icon::Check,
        M::ToolCancel => Icon::Close,
        M::Merge(_) | M::Menu(menus::EditMenu::Merge) => Icon::Join,
        M::Delete(_) | M::Menu(menus::EditMenu::Delete) => Icon::Delete,
        M::Dissolve(_) | M::DissolveInMode => Icon::Minus,
        M::SelectLoop | M::SelectRing | M::SelectMore | M::SelectLess | M::SelectShortestPath => {
            Icon::Select
        }
        M::Seam(_) => Icon::DrawConstruction,
        M::Sharp(_) => Icon::DrawLine,
        M::ToggleProportional | M::ToggleConnected | M::SetFalloff(_) => Icon::Settings,
        M::Unwrap(_)
        | M::Project(_)
        | M::PackIslands
        | M::SeamsFromIslands
        | M::Menu(menus::EditMenu::Uv) => Icon::Grid,
        M::ToggleUvEditor => Icon::Image,
        M::RotateUvs => Icon::RotateQuarter,
        M::MirrorUvs => Icon::FlipDirection,
        M::AverageIslandScale => Icon::AverageScale,
        M::AddModifier(kind) => kind.icon(),
        M::AddBevelModifier => Icon::Bevel,
        M::Menu(menus::EditMenu::AddModifier) => Icon::Plus,
        M::ApplyAllModifiers | M::ApplyModifier(_) => Icon::Check,
        _ => return None,
    })
}

pub(crate) fn command_group(command: ModelCommand) -> &'static str {
    use ModelCommand as M;
    match command {
        M::SelectLoop | M::SelectRing | M::SelectMore | M::SelectLess | M::SelectShortestPath => {
            "Select"
        }
        M::AddModifier(_)
        | M::AddBevelModifier
        | M::ApplyAllModifiers
        | M::Menu(menus::EditMenu::AddModifier) => "Object",
        M::ToggleUvEditor => "View",
        _ => "Mesh",
    }
}

pub(crate) fn command_keywords(command: ModelCommand) -> &'static str {
    use ModelCommand as M;
    match command {
        M::Tool(ToolKind::LoopCut) => "edge loop cut slide ring",
        M::Tool(ToolKind::Knife) => "cut slice line",
        M::Tool(ToolKind::Bevel) => "chamfer round fillet",
        M::Tool(ToolKind::Bridge) => "loops connect tube",
        M::Menu(menus::EditMenu::Delete) | M::Delete(_) => "remove erase",
        M::Dissolve(_) | M::DissolveInMode => "remove keep surface",
        M::Merge(_) | M::Menu(menus::EditMenu::Merge) => "weld join collapse",
        M::Unwrap(_) | M::Project(_) | M::PackIslands | M::Menu(menus::EditMenu::Uv) => {
            "uv texture coordinates unwrap"
        }
        M::RotateUvs | M::MirrorUvs | M::AverageIslandScale => "uv island texture coordinates",
        M::ToggleProportional | M::ToggleConnected => "soft selection falloff",
        M::AddModifier(_) | M::Menu(menus::EditMenu::AddModifier) => {
            "modifier stack generate deform"
        }
        M::AddBevelModifier => "modifier chamfer round",
        _ => "",
    }
}

/// Elements of `mode` built from a set of vertices (all of whose vertices are
/// in the set).
pub(crate) fn elements_from_vertices(
    mesh: &supersolid_core::Mesh,
    vertices: &BTreeSet<u32>,
    mode: EditMode,
) -> BTreeSet<MeshElement> {
    match mode {
        EditMode::Vertex => vertices.iter().map(|&v| MeshElement::Vertex(v)).collect(),
        EditMode::Edge => mesh
            .edges()
            .into_iter()
            .filter(|[a, b]| vertices.contains(a) && vertices.contains(b))
            .map(MeshElement::Edge)
            .collect(),
        _ => mesh
            .faces
            .iter()
            .enumerate()
            .filter(|(_, face)| face.iter().all(|v| vertices.contains(v)))
            .map(|(i, _)| MeshElement::Face(i))
            .collect(),
    }
}

/// Proportional editing for a component transform (Blender's `O`): every
/// vertex within the radius follows `operation` by its falloff weight,
/// measured on the mesh before the transform. Returns whether it applied;
/// when off (or when the weights cannot be computed) the caller moves only
/// the selection.
pub(crate) fn proportional_transform(
    proportional: &Proportional,
    before: &supersolid_core::Scene,
    scene: &mut supersolid_core::Scene,
    object: u64,
    vertices: &[u32],
    operation: glam::Mat4,
) -> bool {
    if !proportional.enabled || vertices.is_empty() {
        return false;
    }
    let (Some(mesh), Some(world)) = (before.object_mesh(object), before.world_transform(object))
    else {
        return false;
    };
    let scale = world.determinant().abs().cbrt().max(1.0e-6);
    let selected: BTreeSet<u32> = vertices.iter().copied().collect();
    let Ok(weights) = mesh.proportional_weights(
        &selected,
        (proportional.radius / scale).max(1.0e-6),
        proportional.falloff.core(),
        proportional.connected,
        None,
    ) else {
        return false;
    };
    let mut edited = mesh.clone();
    if edited
        .apply_proportional_transform(&weights, world.inverse() * operation * world)
        .is_err()
    {
        return false;
    }
    let Some(target) = scene.object_mesh_mut(object) else {
        return false;
    };
    target.positions = edited.positions;
    true
}

#[cfg(test)]
mod proportional_tests {
    use super::{Falloff, Proportional, proportional_transform};
    use supersolid_core::{Primitive, Scene};

    #[test]
    fn proportional_moves_neighbours_by_falloff_and_off_does_nothing() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Sphere);
        let before = scene.clone();
        let mesh = before.object_mesh(id).unwrap();
        let operation = glam::Mat4::from_translation(glam::Vec3::Y);
        let off = Proportional::default();
        assert!(!proportional_transform(
            &off,
            &before,
            &mut scene,
            id,
            &[0],
            operation
        ));
        let on = Proportional {
            enabled: true,
            radius: 1.0,
            falloff: Falloff::Linear,
            connected: false,
        };
        assert!(proportional_transform(
            &on,
            &before,
            &mut scene,
            id,
            &[0],
            operation
        ));
        let moved = scene.object_mesh(id).unwrap();
        assert!((moved.positions[0].y - mesh.positions[0].y - 1.).abs() < 1.0e-4);
        let partly = (1..moved.positions.len())
            .filter(|i| {
                let dy = moved.positions[*i].y - mesh.positions[*i].y;
                dy > 1.0e-4 && dy < 1. - 1.0e-4
            })
            .count();
        assert!(partly > 0, "neighbours within the radius follow partway");
    }
}
