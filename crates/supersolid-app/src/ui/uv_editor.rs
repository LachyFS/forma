//! The UV editor split (UX-AUDIT C9): in Edit mode the viewport area
//! splits 42/58 with the UV canvas on the left. It draws the active UV map's
//! islands on an 8 x 8 checker in the unit square, labels the square's 0 and
//! 1 bounds, tints each island, draws UV edges and vertices with the
//! selection in the accent, marks seams in the danger colour and keeps
//! selection in sync with the 3D view; the face under the pointer outlines
//! in the 3D view too. The header holds only UV work: unwrap and pack, the
//! canvas tools (select, move, rotate, scale), island actions, seams, and the
//! layout's statistics. The select-mode control is the 3D view's own, shared
//! by both. ⌥-drag rotates and ⌘-drag scales whatever the tool. Wheel pans,
//! ⌘ or pinch zooms, and the tile fits the pane on opening, on resizing and
//! from the Fit button.
use super::assets::Icon;
use super::components::*;
use super::tokens::*;
use super::uv_layout::{UvCache, UvDrawing, UvPaths, UvView};
use crate::app::{Command, EditMode, Studio};
use crate::edit_tools::{ModelCommand, elements_from_vertices};
use crate::sketch::overlay::ink;
use crate::theme::Colors;
use glam::Vec2;
use gpui::{
    App, Bounds, Context, CursorStyle, DispatchPhase, Div, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Path, Pixels, Point, Rgba, ScrollEvent, SharedString, Stateful,
    TextAlign, TextRun, Window, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use supersolid_core::{Mesh, Scene};

/// The default share of the split given to the UV canvas.
pub(crate) const DEFAULT_SPLIT: f32 = 0.42;
const TOOLBAR_H: f32 = 36.;
const TOOLS_H: f32 = 34.;
const STATS_H: f32 = 26.;
/// Room the canvas keeps clear around the unit square: V labels on the
/// left, U labels below, a margin elsewhere.
const ROOM_LEFT: f32 = 30.;
const ROOM_TOP: f32 = 14.;
const ROOM_RIGHT: f32 = 14.;
const ROOM_BOTTOM: f32 = 24.;
/// Above this many UV corners only selected vertices get dots.
const DOT_LIMIT: usize = 4000;
/// Island tints: blue, amber, cyan, lime, pink, orange. None is the accent
/// or the seam red, so selection and seams always read over them.
const ISLAND_COLORS: [u32; 6] = [0x6aa8ff, 0xe9b45f, 0x56c8e6, 0xb5d86a, 0xe58fb8, 0xf09a5c];

/// How a UV drag changes the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UvGesture {
    Move,
    Rotate,
    Scale,
}

pub(crate) struct UvDrag {
    pub gesture: UvGesture,
    pub start: Vec2,
    pub pivot: Vec2,
    pub faces: BTreeSet<usize>,
    pub object: u64,
    pub before: Box<Scene>,
    pub moved: bool,
}

impl UvDrag {
    /// Write the dragged faces' UVs to `scene`, each `place`d from where it
    /// was at the press. Returns false and writes nothing when the scene no
    /// longer has those faces: UVs of another shape would make it invalid.
    fn write(&self, scene: &mut Scene, place: impl Fn(Vec2) -> Vec2) -> bool {
        let Some(before) = self.before.object_mesh(self.object) else {
            return false;
        };
        let index = before.attributes.active_uv_map;
        let Some(from) = before.attributes.uv_maps.get(index) else {
            return false;
        };
        let Some(mesh) = scene.object_mesh_mut(self.object) else {
            return false;
        };
        let same = |face: &usize| {
            let corners = mesh.faces.get(*face);
            corners.is_some() && corners == before.faces.get(*face)
        };
        if !self.faces.iter().all(same) {
            return false;
        }
        let Some(map) = mesh.attributes.uv_maps.get_mut(index) else {
            return false;
        };
        for &face in &self.faces {
            if let (Some(uvs), Some(from)) = (map.uvs.get_mut(face), from.uvs.get(face)) {
                *uvs = from.iter().map(|uv| place(*uv)).collect();
            }
        }
        true
    }
}

/// The UV canvas's tools. Select picks faces and drags what it picked;
/// Move, Rotate and Scale drag the selection from anywhere in the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UvTool {
    #[default]
    Select,
    Move,
    Rotate,
    Scale,
}

/// UV editor state. Session only: never saved or undone.
pub(crate) struct UvState {
    pub open: bool,
    pub checker: bool,
    /// Paint the checker on the mesh in the 3D view as well. A hook for the
    /// viewport's material preview, read through `Studio::uv_checker_on_mesh`.
    pub checker_on_mesh: bool,
    pub sync: bool,
    pub tool: UvTool,
    /// Share of the split for the UV canvas.
    pub split: f32,
    pub zoom: f32,
    pub pan: Vec2,
    /// Canvas bounds at the last layout.
    pub bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Width shared by the UV pane and the viewport at the last layout.
    pub total: Rc<Cell<f32>>,
    pub drag: Option<UvDrag>,
    /// Divider drag: pointer x and split at the press.
    pub divider: Option<(f32, f32)>,
    /// The face under the pointer in the canvas, outlined in the 3D view.
    pub hover: Option<usize>,
    /// What the canvas draws, kept between repaints.
    pub(super) cache: UvCache,
}

impl Default for UvState {
    fn default() -> Self {
        Self {
            open: false,
            checker: true,
            checker_on_mesh: false,
            sync: true,
            tool: UvTool::Select,
            split: DEFAULT_SPLIT,
            zoom: 1.,
            pan: Vec2::ZERO,
            bounds: Default::default(),
            total: Default::default(),
            drag: None,
            divider: None,
            hover: None,
            cache: Default::default(),
        }
    }
}

impl UvState {
    /// Fit the tile (and any islands outside it, `extent`) to the pane.
    pub(crate) fn fit(&mut self, extent: Option<(Vec2, Vec2)>) {
        let (zoom, pan) = fit_view(self.bounds.get(), extent);
        self.zoom = zoom;
        self.pan = pan;
    }
}

/// Zoom and pan that fit the unit square, grown to cover `extent` (the UV
/// bounds of every island), into the canvas `bounds`.
pub(crate) fn fit_view(bounds: Bounds<Pixels>, extent: Option<(Vec2, Vec2)>) -> (f32, Vec2) {
    let (min, max) = match extent {
        Some((min, max)) if min.is_finite() && max.is_finite() => {
            (min.min(Vec2::ZERO), max.max(Vec2::ONE))
        }
        _ => (Vec2::ZERO, Vec2::ONE),
    };
    let size = (max - min).max(Vec2::splat(1.0e-3));
    // The square's side at zoom 1 (see `frame`).
    let (_, base) = frame(bounds, 1., Vec2::ZERO);
    let w = f32::from(bounds.size.width) - ROOM_LEFT - ROOM_RIGHT;
    let h = f32::from(bounds.size.height) - ROOM_TOP - ROOM_BOTTOM;
    let zoom = (w / (size.x * base))
        .min(h / (size.y * base))
        .clamp(0.2, 20.);
    // `frame` centres the square on the canvas; pan the extent's centre
    // there instead (screen y runs down, v up).
    let side = base * zoom;
    let center = (min + max) * 0.5;
    (
        zoom,
        Vec2::new(side * (0.5 - center.x), side * (center.y - 0.5)),
    )
}

/// What picking `faces` in the UV canvas selects on the mesh: the canvas
/// has no select mode of its own and follows the viewport's, so faces stay
/// faces, while vertex and edge modes take the faces' corners and edges.
pub(crate) fn uv_pick(
    mesh: &Mesh,
    faces: &BTreeSet<usize>,
    mode: EditMode,
) -> BTreeSet<supersolid_core::MeshElement> {
    if mode == EditMode::Face {
        return faces
            .iter()
            .filter(|f| **f < mesh.faces.len())
            .map(|f| supersolid_core::MeshElement::Face(*f))
            .collect();
    }
    let vertices: BTreeSet<u32> = faces
        .iter()
        .filter_map(|f| mesh.faces.get(*f))
        .flatten()
        .copied()
        .collect();
    elements_from_vertices(mesh, &vertices, mode)
}

/// The unit square's placement in the canvas: bottom-left corner and
/// pixels per UV unit.
pub(crate) fn frame(bounds: Bounds<Pixels>, zoom: f32, pan: Vec2) -> (Vec2, f32) {
    let w = f32::from(bounds.size.width) - ROOM_LEFT - ROOM_RIGHT;
    let h = f32::from(bounds.size.height) - ROOM_TOP - ROOM_BOTTOM;
    let side = w.min(h).max(32.) * zoom;
    let center = Vec2::new(
        f32::from(bounds.origin.x) + ROOM_LEFT + w * 0.5,
        f32::from(bounds.origin.y) + ROOM_TOP + h * 0.5,
    ) + pan;
    (center + Vec2::new(-side * 0.5, side * 0.5), side)
}

pub(super) fn to_screen(uv: Vec2, origin: Vec2, scale: f32) -> Point<Pixels> {
    point(px(origin.x + uv.x * scale), px(origin.y - uv.y * scale))
}

fn to_uv(screen: Vec2, origin: Vec2, scale: f32) -> Vec2 {
    Vec2::new((screen.x - origin.x) / scale, (origin.y - screen.y) / scale)
}

/// Twice the signed area of a polygon.
pub(super) fn area2(points: &[Vec2]) -> f32 {
    (0..points.len())
        .map(|i| {
            let a = points[i];
            let b = points[(i + 1) % points.len()];
            a.perp_dot(b)
        })
        .sum()
}

/// Area of a planar or nearly planar polygon face.
pub(super) fn face_area(mesh: &Mesh, face: &[u32]) -> f32 {
    let p = |i: u32| mesh.positions.get(i as usize).copied().unwrap_or_default();
    let Some(&first) = face.first() else {
        return 0.;
    };
    let a = p(first);
    face.windows(2)
        .skip(1)
        .map(|w| (p(w[0]) - a).cross(p(w[1]) - a))
        .sum::<glam::Vec3>()
        .length()
        * 0.5
}

/// Center of the bounds of `points`: the pivot rotate and scale turn about.
fn bounds_center(points: &[Vec2]) -> Vec2 {
    let min = points.iter().fold(Vec2::MAX, |a, b| a.min(*b));
    let max = points.iter().fold(Vec2::MIN, |a, b| a.max(*b));
    (min + max) * 0.5
}

pub(super) fn point_in_polygon(p: Vec2, polygon: &[Vec2]) -> bool {
    let mut inside = false;
    let mut j = polygon.len().wrapping_sub(1);
    for i in 0..polygon.len() {
        let (a, b) = (polygon[i], polygon[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

impl Studio {
    /// Whether the UV pane is on screen.
    pub(crate) fn uv_editor_visible(&self) -> bool {
        self.model.uv.open && self.mesh_editing()
    }

    /// The 3D view's face selection: wash opacity and outline width. Over
    /// the UV checker both grow, so selected faces never sink into it.
    pub(crate) fn face_selection_style(&self) -> (f32, f32) {
        if self.settings.uv_checker
            && self.settings.mode == supersolid_render::RenderMode::MaterialPreview
        {
            (0.5, 2.5)
        } else {
            (0.26, 1.5)
        }
    }

    /// Whether the 3D view should paint the UV checker on the edited mesh.
    /// Nothing sets `checker_on_mesh` until the viewport can draw it.
    #[allow(dead_code)]
    pub(crate) fn uv_checker_on_mesh(&self) -> bool {
        self.uv_editor_visible() && self.model.uv.checker && self.model.uv.checker_on_mesh
    }

    /// Faces the UV canvas shows: every face with sync on, otherwise the
    /// selected ones.
    pub(super) fn uv_shown_faces(&self) -> BTreeSet<usize> {
        if self.model.uv.sync {
            BTreeSet::new()
        } else {
            let selected = self.selected_faces();
            if selected.is_empty() {
                // Nothing selected and sync off: show nothing rather than
                // everything, as Blender does.
                return [usize::MAX].into_iter().collect();
            }
            selected
        }
    }

    /// The UV bounds of the faces the canvas shows, for Fit.
    fn uv_extent(&self) -> Option<(Vec2, Vec2)> {
        let mesh = self.selected_cage()?.mesh;
        let map = mesh.active_uv_map()?;
        let shown = self.uv_shown_faces();
        let mut points = map
            .uvs
            .iter()
            .enumerate()
            .filter(|(face, _)| shown.is_empty() || shown.contains(face))
            .flat_map(|(_, uvs)| uvs.iter().copied())
            .peekable();
        points.peek()?;
        Some(points.fold((Vec2::MAX, Vec2::MIN), |(lo, hi), p| (lo.min(p), hi.max(p))))
    }

    fn uv_face_at(&self, pointer: Vec2) -> Option<usize> {
        let (origin, scale) = frame(
            self.model.uv.bounds.get(),
            self.model.uv.zoom,
            self.model.uv.pan,
        );
        self.uv_layout()?.face_at(to_uv(pointer, origin, scale))
    }

    pub(crate) fn uv_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let pointer = crate::viewport::mouse_point(event.position);
        // A median being typed belongs to the faces selected now.
        if !self.settle_field(cx) {
            return;
        }
        let Some(id) = self.selected else {
            return;
        };
        self.end_live_tool(cx);
        let tool = self.model.uv.tool;
        let face = self.uv_face_at(pointer);
        let mut selected = self.selected_faces();
        // Move, rotate and scale drag the selection from anywhere; select
        // picks first, then drags what it picked.
        let anywhere = tool != UvTool::Select && !selected.is_empty() && !event.modifiers.shift;
        if !anywhere {
            match face {
                Some(face) if !selected.contains(&face) || event.modifiers.shift => {
                    if !event.modifiers.shift {
                        selected.clear();
                    }
                    if !selected.insert(face) {
                        selected.remove(&face);
                    }
                    self.select_uv_faces(&selected);
                }
                Some(_) => {}
                None => {
                    if !event.modifiers.shift {
                        self.select_uv_faces(&BTreeSet::new());
                    }
                    cx.notify();
                    return;
                }
            }
        }
        let selected = self.selected_faces();
        let Some(mesh) = self.selected_cage().map(|c| c.mesh) else {
            return;
        };
        let Some(map) = mesh.active_uv_map() else {
            cx.notify();
            return;
        };
        let points: Vec<Vec2> = selected
            .iter()
            .filter_map(|f| map.uvs.get(*f))
            .flatten()
            .copied()
            .collect();
        if points.is_empty() {
            cx.notify();
            return;
        }
        let pivot = bounds_center(&points);
        let gesture = if event.modifiers.alt {
            UvGesture::Rotate
        } else if event.modifiers.platform || event.modifiers.control {
            UvGesture::Scale
        } else {
            match tool {
                UvTool::Rotate => UvGesture::Rotate,
                UvTool::Scale => UvGesture::Scale,
                UvTool::Select | UvTool::Move => UvGesture::Move,
            }
        };
        self.model.uv.drag = Some(UvDrag {
            gesture,
            start: pointer,
            pivot,
            faces: selected,
            object: id,
            before: Box::new(self.scene.clone()),
            moved: false,
        });
        cx.notify();
    }

    /// Select `faces` in the current select mode (sync selection).
    fn select_uv_faces(&mut self, faces: &BTreeSet<usize>) {
        let Some(mesh) = self.selected_cage().map(|c| c.mesh.clone()) else {
            return;
        };
        self.set_components(uv_pick(&mesh, faces, self.edit_mode));
        self.status = self.component_summary();
    }

    fn uv_drag_moved(&mut self, pointer: Vec2, cx: &mut Context<Self>) {
        let (origin, scale) = frame(
            self.model.uv.bounds.get(),
            self.model.uv.zoom,
            self.model.uv.pan,
        );
        let Some(drag) = self.model.uv.drag.as_mut() else {
            return;
        };
        if !drag.moved && drag.start.distance(pointer) < 3. {
            return;
        }
        drag.moved = true;
        let pivot_screen = Vec2::new(
            origin.x + drag.pivot.x * scale,
            origin.y - drag.pivot.y * scale,
        );
        let transform: Box<dyn Fn(Vec2) -> Vec2> = match drag.gesture {
            UvGesture::Move => {
                let delta = (pointer - drag.start) / scale * Vec2::new(1., -1.);
                Box::new(move |uv| uv + delta)
            }
            UvGesture::Rotate => {
                let a = (drag.start - pivot_screen).to_angle();
                let b = (pointer - pivot_screen).to_angle();
                // Screen y points down, UV v points up.
                let rotation = Vec2::from_angle(a - b);
                let pivot = drag.pivot;
                Box::new(move |uv| pivot + rotation.rotate(uv - pivot))
            }
            UvGesture::Scale => {
                let factor = (pointer.distance(pivot_screen)
                    / drag.start.distance(pivot_screen).max(4.))
                .clamp(0.001, 1000.);
                let pivot = drag.pivot;
                Box::new(move |uv| pivot + (uv - pivot) * factor)
            }
        };
        if !drag.write(&mut self.scene, transform) {
            self.model.uv.drag = None;
            self.status = "UV drag ended because the mesh changed".into();
            cx.notify();
            return;
        }
        self.status = match drag.gesture {
            UvGesture::Move => "Moving UVs · release to apply",
            UvGesture::Rotate => "Rotating UVs · release to apply",
            UvGesture::Scale => "Scaling UVs · release to apply",
        }
        .into();
        // The mesh wears its textures and checker by these UVs. Its surface
        // stays where it was, so what picking and the cage over it worked out
        // is kept: making it again would cost more than the move.
        let revision = self.scene_revision;
        self.invalidate_look(cx);
        self.model.cage.keep(revision, self.scene_revision);
    }

    /// End the UV drag in progress: keep it as one undo step, or with
    /// `cancel` put the UVs back. Returns whether it had moved anything.
    /// Whatever else records the scene calls this first, most of it through
    /// [`Self::end_live_tool`], so undo steps stay in order. Imports and
    /// kernel results wait for the drag to end instead.
    pub(crate) fn end_uv_drag(&mut self, cancel: bool, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.model.uv.drag.take() else {
            return false;
        };
        cx.notify();
        if !drag.moved {
            return false;
        }
        if cancel {
            drag.write(&mut self.scene, |uv| uv);
            self.status = "UV drag cancelled".into();
        } else if *drag.before != self.scene {
            self.mark_edited();
            self.status = format!(
                "{} {} · ⌘Z to undo",
                match drag.gesture {
                    UvGesture::Move => "Moved UVs of",
                    UvGesture::Rotate => "Rotated UVs of",
                    UvGesture::Scale => "Scaled UVs of",
                },
                if drag.faces.len() == 1 {
                    "1 face".to_owned()
                } else {
                    format!("{} faces", drag.faces.len())
                }
            );
            self.history.checkpoint_owned(*drag.before);
        }
        self.invalidate(true, cx);
        true
    }

    /// End the UV drag before `command` runs. Undo takes back the drag, not
    /// the step before it, and is then done: returns true.
    pub(crate) fn uv_drag_before_command(
        &mut self,
        command: Command,
        cx: &mut Context<Self>,
    ) -> bool {
        let undo = command == Command::Undo;
        self.end_uv_drag(undo, cx) && undo
    }

    /// The button came up, on the canvas or outside the window.
    fn finish_uv_drag(&mut self, cx: &mut Context<Self>) {
        self.end_uv_drag(false, cx);
        self.model.uv.divider = None;
        cx.notify();
    }

    fn uv_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(18.));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let uv = &mut self.model.uv;
        if event.modifiers.platform || event.modifiers.control {
            let pointer = crate::viewport::mouse_point(event.position);
            let (origin, scale) = frame(uv.bounds.get(), uv.zoom, uv.pan);
            let anchor = to_uv(pointer, origin, scale);
            uv.zoom = (uv.zoom * (1. + dy * 0.01)).clamp(0.2, 20.);
            // Keep the UV under the pointer in place.
            let (origin, scale) = frame(uv.bounds.get(), uv.zoom, uv.pan);
            let moved = Vec2::new(origin.x + anchor.x * scale, origin.y - anchor.y * scale);
            uv.pan += pointer - moved;
        } else {
            uv.pan += Vec2::new(dx, dy);
        }
        cx.notify();
    }
}

/// The UV pane, or `None` when it is closed or nothing is being edited.
pub(crate) fn uv_editor(
    t: Colors,
    s: &Studio,
    width: f32,
    cx: &mut Context<Studio>,
) -> Option<Div> {
    if !s.uv_editor_visible() {
        return None;
    }
    let drawing = s.uv_drawing()?;
    let layout = drawing.layout.clone();
    let uv = &s.model.uv;
    // On/off switches as icon toggles: filled while on, and the tooltip
    // says which.
    let switch = |id: &'static str,
                  glyph: Icon,
                  on: bool,
                  command: ModelCommand,
                  label: &'static str,
                  detail: &'static str,
                  cx: &mut Context<Studio>| {
        on_command(
            icon_button(t, id, glyph, on, H_SM).tooltip(tip_detail(
                t,
                format!("{label} · {}", if on { "on" } else { "off" }),
                detail,
                None,
            )),
            Command::Model(command),
            cx,
        )
    };
    let toolbar = row()
        .h(px(TOOLBAR_H))
        .flex_shrink_0()
        .px(px(SP_2))
        .gap(px(SP_1_5))
        .child(
            div()
                .pl(px(SP_1))
                .pr(px(SP_1))
                .text_size(px(TEXT_LG))
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(t.text))
                .whitespace_nowrap()
                .child("UV editor"),
        )
        .child(vrule(t, 16.))
        .child(
            on_command(
                button(t, "uv-unwrap", "Unwrap", None, Tone::Secondary),
                Command::Model(ModelCommand::Unwrap(false)),
                cx,
            )
            .child(keycaps(t, "U"))
            .tooltip(command_tip(t, Command::Model(ModelCommand::Unwrap(false)))),
        )
        .child(
            on_command(
                button(t, "uv-pack", "Pack", None, Tone::Secondary),
                Command::Model(ModelCommand::PackIslands),
                cx,
            )
            .tooltip(command_tip(t, Command::Model(ModelCommand::PackIslands))),
        )
        .child(spacer())
        .child(
            icon_button(t, "uv-fit", Icon::FrameAll, false, H_SM)
                .tooltip(tip_detail(
                    t,
                    "Fit",
                    "Fit the tile and every island to the pane",
                    None,
                ))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    let extent = s.uv_extent();
                    s.model.uv.fit(extent);
                    cx.notify();
                })),
        )
        .child(switch(
            "uv-checker",
            Icon::Checker,
            uv.checker,
            ModelCommand::ToggleUvChecker,
            "Checker",
            "An 8 x 8 grid behind the islands and on the mesh shows stretching",
            cx,
        ))
        .child(switch(
            "uv-sync",
            Icon::Link,
            uv.sync,
            ModelCommand::ToggleUvSync,
            "Sync selection",
            "Show every face and select in both views",
            cx,
        ))
        .child(vrule(t, 16.))
        .child(command_icon(
            t,
            "uv-close",
            Icon::Close,
            Command::Model(ModelCommand::ToggleUvEditor),
            false,
            H_SM,
            cx,
        ));
    // The canvas tools, then one-shot island actions and seams: UV work
    // only. Selection mode is the 3D view's control, shared by both.
    let tool = uv.tool;
    let tools = segmented(t).children(
        [
            (
                UvTool::Select,
                Icon::Select,
                "Select",
                "Click a face, ⇧-click adds; drag the selection to move it",
            ),
            (
                UvTool::Move,
                Icon::Move,
                "Move",
                "Drag anywhere to move the selection",
            ),
            (
                UvTool::Rotate,
                Icon::Rotate,
                "Rotate",
                "Drag anywhere to turn the selection about its center",
            ),
            (
                UvTool::Scale,
                Icon::Scale,
                "Scale",
                "Drag anywhere to scale the selection about its center",
            ),
        ]
        .into_iter()
        .map(|(kind, glyph, label, detail)| {
            let on = tool == kind;
            segment(t, SharedString::from(format!("uv-tool-{label}")), on, 22.)
                .px(px(SP_1_5))
                .child(super::assets::icon(
                    glyph,
                    ICON_SM,
                    if on { t.accent_text } else { t.text_muted },
                ))
                .when(on, |d| d.child(label))
                .tooltip(tip_detail(t, label, detail, None))
                .on_click(cx.listener(move |s, _, _, cx| {
                    cx.stop_propagation();
                    s.model.uv.tool = kind;
                    cx.notify();
                }))
        }),
    );
    let action =
        |id: &'static str, glyph: Icon, command: ModelCommand, cx: &mut Context<Studio>| {
            command_icon(t, id, glyph, Command::Model(command), false, H_SM, cx)
        };
    let labelled = |id: &'static str,
                    glyph: Icon,
                    label: &'static str,
                    command: ModelCommand,
                    cx: &mut Context<Studio>| {
        on_command(
            button(t, id, label, Some(glyph), Tone::Ghost)
                .h(px(H_SM))
                .tooltip(command_tip(t, Command::Model(command))),
            Command::Model(command),
            cx,
        )
    };
    let tool_row = row()
        .h(px(TOOLS_H))
        .flex_shrink_0()
        .px(px(SP_2))
        .gap(px(SP_1_5))
        .border_t_1()
        .border_color(rgb(t.hairline))
        .child(tools)
        .child(vrule(t, 16.))
        .child(action(
            "uv-rotate-90",
            Icon::RotateQuarter,
            ModelCommand::RotateUvs,
            cx,
        ))
        .child(action(
            "uv-mirror",
            Icon::FlipDirection,
            ModelCommand::MirrorUvs,
            cx,
        ))
        .child(action(
            "uv-average-scale",
            Icon::AverageScale,
            ModelCommand::AverageIslandScale,
            cx,
        ))
        .child(vrule(t, 16.))
        .child(labelled(
            "uv-seam-mark",
            Icon::DrawTrim,
            "Mark seam",
            ModelCommand::Seam(true),
            cx,
        ))
        .when(width >= 470., |d| {
            d.child(labelled(
                "uv-seam-clear",
                Icon::Close,
                "Clear",
                ModelCommand::Seam(false),
                cx,
            ))
        });
    let bounds_cell = uv.bounds.clone();
    let (zoom, pan, checker, hover) = (uv.zoom, uv.pan, uv.checker, uv.hover);
    let paths = uv.cache.paths.clone();
    let canvas_el = canvas(
        move |bounds, _, _| bounds_cell.set(bounds),
        move |bounds, _, window, cx| {
            let view = CanvasView {
                zoom,
                pan,
                checker,
                tool,
                hover,
            };
            paint_canvas(t, &drawing, &paths, bounds, view, window, cx);
        },
    )
    .size_full();
    let stat = |label: &'static str, value: String, detail: &'static str| {
        row()
            .id(label)
            .flex_shrink_0()
            .gap(px(SP_1))
            .child(div().text_color(rgb(t.text_muted)).child(label))
            .child(
                div()
                    .font_weight(WEIGHT_MEDIUM)
                    .text_color(rgb(t.text))
                    .tabular()
                    .child(value),
            )
            .tooltip(tip(t, detail, None))
    };
    let stats: Vec<Stateful<Div>> = if layout.has_uvs {
        vec![
            stat(
                "Islands",
                layout.islands.to_string(),
                "Separate pieces of the layout",
            ),
            stat(
                "Coverage",
                format!("{}%", (layout.coverage * 100.).round() as i64),
                "Share of the tile the islands fill",
            ),
            stat(
                "Stretch",
                format!("{:.2}", layout.stretch),
                "How unevenly faces are scaled in UV space; 0 is even",
            ),
            stat(
                "Density",
                format!("{} px/m", layout.density.round() as i64),
                "Texture pixels per metre on a 1024 pixel map",
            ),
        ]
    } else {
        vec![stat("UV map", "none".to_owned(), "This mesh has no UV map")]
    };
    // The key to the canvas colours, so red edges read as seams and never
    // as errors.
    let swatch = |color: u32, label: &'static str, line: bool| {
        row()
            .flex_shrink_0()
            .gap(px(SP_1_5))
            .text_color(rgb(t.text_muted))
            .child(if line {
                div().w(px(14.)).h(px(2.5)).rounded_full().bg(rgb(color))
            } else {
                div()
                    .size(px(10.))
                    .rounded(px(2.))
                    .bg(tint(color, 0.45))
                    .border_1()
                    .border_color(rgb(color))
            })
            .child(label)
    };
    let stats_row = row()
        .h(px(STATS_H))
        .flex_shrink_0()
        .px(px(SP_3))
        .gap(px(SP_4))
        .overflow_hidden()
        .border_t_1()
        .border_color(rgb(t.hairline))
        .bg(rgb(t.raised))
        .text_size(px(TEXT_SM + 0.5))
        .children(stats)
        .child(spacer())
        .when(!layout.seams.is_empty() && width >= 440., |d| {
            d.child(swatch(t.danger, "Seam edges", true))
        })
        .when(width >= 540., |d| {
            d.child(swatch(t.accent, "Selected", false))
        });
    let empty = (!layout.has_uvs).then(|| {
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                popover(t)
                    .w(px(240.))
                    .p(px(SP_3))
                    .gap(px(SP_2))
                    .child(
                        div()
                            .font_weight(WEIGHT_SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child("No UVs yet"),
                    )
                    .child(caption(t, "Mark seams with ⌘E, or unwrap now."))
                    .child(command_button(
                        t,
                        "uv-empty-unwrap",
                        "Unwrap",
                        None,
                        Command::Model(ModelCommand::Unwrap(false)),
                        Tone::Primary,
                        cx,
                    )),
            )
    });
    let dragging = uv.drag.is_some() || uv.divider.is_some();
    let total = uv.total.clone();
    let pane = col()
        .relative()
        .w(px(width))
        .h_full()
        .flex_shrink_0()
        .bg(rgb(t.surface))
        .child(toolbar)
        .child(tool_row)
        .child(stats_row)
        .child(
            div()
                .id("uv-canvas")
                .relative()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .bg(rgb(t.sunken))
                .cursor(CursorStyle::Arrow)
                .child(canvas_el)
                .children(empty)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, event: &MouseDownEvent, w, cx| {
                        cx.stop_propagation();
                        w.focus(&s.focus, cx);
                        s.uv_mouse_down(event, cx);
                    }),
                )
                .on_mouse_move(cx.listener(|s, event: &MouseMoveEvent, _, cx| {
                    if s.model.uv.drag.is_some() {
                        // The pointer holds on to the face it pressed.
                        return;
                    }
                    let pointer = crate::viewport::mouse_point(event.position);
                    let hover = s.uv_face_at(pointer);
                    if s.model.uv.hover != hover {
                        s.model.uv.hover = hover;
                        cx.notify();
                    }
                }))
                .on_hover(cx.listener(|s, hovered: &bool, _, cx| {
                    if !*hovered && s.model.uv.hover.take().is_some() {
                        cx.notify();
                    }
                }))
                .on_scroll(cx.listener(|s, event: &ScrollEvent, _, cx| {
                    cx.stop_propagation();
                    s.uv_scroll(event, cx);
                })),
        )
        .child(
            // The divider: a border line with a wider grip.
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(-1.))
                .w(px(1.))
                .bg(rgb(t.border))
                .child(
                    div()
                        .id("uv-divider")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(-3.))
                        .w(px(7.))
                        .cursor(CursorStyle::ResizeLeftRight)
                        .hover(move |d| d.bg(ink(t.accent_border, 0.6)))
                        .tooltip(tip(
                            t,
                            "Drag to resize the UV editor",
                            Some("double-click resets"),
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if event.click_count == 2 {
                                    s.model.uv.split = DEFAULT_SPLIT;
                                    s.model.uv.divider = None;
                                } else {
                                    s.model.uv.divider =
                                        Some((f32::from(event.position.x), s.model.uv.split));
                                }
                                cx.notify();
                            }),
                        ),
                ),
        )
        .when(dragging, |d| d.child(drag_capture(total, cx)));
    Some(pane)
}

/// Paint `text` at `x`, `y` (its top), shifted left by `anchor` of its width.
#[allow(clippy::too_many_arguments)]
fn paint_label(
    window: &mut Window,
    cx: &mut App,
    text: &'static str,
    x: f32,
    y: f32,
    anchor: f32,
    color: Hsla,
) {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(SharedString::from(text), px(TEXT_SM), &[run], None);
    let x = x - f32::from(line.width) * anchor;
    let _ = line.paint(
        point(px(x), px(y)),
        px(TEXT_SM + 3.),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

/// How the canvas is viewed and what it marks.
#[derive(Clone, Copy)]
struct CanvasView {
    zoom: f32,
    pan: Vec2,
    checker: bool,
    tool: UvTool,
    /// The face under the pointer.
    hover: Option<usize>,
}

fn paint_canvas(
    t: Colors,
    drawing: &UvDrawing,
    paths: &RefCell<UvPaths>,
    bounds: Bounds<Pixels>,
    view: CanvasView,
    window: &mut Window,
    cx: &mut App,
) {
    use crate::sketch::overlay::{dot, fill_polygons, ring, stroke_runs};
    let CanvasView {
        zoom,
        pan,
        checker,
        tool,
        hover,
    } = view;
    let UvDrawing { layout, marks, .. } = drawing;
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        let (origin, scale) = frame(bounds, zoom, pan);
        let square = Bounds::new(
            point(px(origin.x), px(origin.y - scale)),
            size(px(scale), px(scale)),
        );
        window.paint_quad(fill(square, ink(t.surface, 1.)));
        if checker {
            let cell = scale / 8.;
            let light = ink(t.text, if t.dark { 0.12 } else { 0.08 });
            for row in 0..8 {
                for column in 0..8 {
                    if (row + column) % 2 == 0 {
                        continue;
                    }
                    window.paint_quad(fill(
                        Bounds::new(
                            point(
                                px(origin.x + column as f32 * cell),
                                px(origin.y - scale + row as f32 * cell),
                            ),
                            size(px(cell), px(cell)),
                        ),
                        light,
                    ));
                }
            }
        }
        // Grid in eighths, on the checker's cells, with the halves stronger
        // and the square's edge strongest.
        let mut fine = Vec::new();
        let mut strong = Vec::new();
        for i in 1..8 {
            let f = i as f32 / 8.;
            let lines = [
                vec![
                    to_screen(Vec2::new(f, 0.), origin, scale),
                    to_screen(Vec2::new(f, 1.), origin, scale),
                ],
                vec![
                    to_screen(Vec2::new(0., f), origin, scale),
                    to_screen(Vec2::new(1., f), origin, scale),
                ],
            ];
            if i == 4 {
                strong.extend(lines);
            } else {
                fine.extend(lines);
            }
        }
        if !checker {
            stroke_runs(window, &fine, 1., ink(t.hairline, 1.));
        }
        stroke_runs(window, &strong, 1., ink(t.border, 1.));
        let edge: Vec<Point<Pixels>> = [[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.]]
            .into_iter()
            .map(|[u, v]| to_screen(Vec2::new(u, v), origin, scale))
            .collect();
        stroke_runs(window, &[edge], 1., ink(t.border_strong, 1.));
        // The square's 0 and 1 bounds and its middle on both axes.
        let strong_label: Hsla = ink(t.text_muted, 1.).into();
        let quiet_label: Hsla = ink(t.text_faint, 1.).into();
        let below = origin.y + 6.;
        let left = origin.x - 7.;
        paint_label(window, cx, "0", left, below, 1., strong_label);
        paint_label(
            window,
            cx,
            "0.5",
            origin.x + scale * 0.5,
            below,
            0.5,
            quiet_label,
        );
        paint_label(window, cx, "1", origin.x + scale, below, 0.5, strong_label);
        let middle = origin.y - scale * 0.5 - 7.;
        paint_label(window, cx, "0.5", left, middle, 1., quiet_label);
        paint_label(
            window,
            cx,
            "1",
            left,
            origin.y - scale - 7.,
            1.,
            strong_label,
        );
        // Island tints, then the selection on top, in the same accent wash as
        // the faces selected in the 3D view.
        let view = UvView {
            bounds,
            origin,
            scale,
        };
        let mut paths = paths.borrow_mut();
        let (still, moving) = paths.get(drawing, view, ISLAND_COLORS.len());
        let mut paint = |paths: &[Path], color: Rgba| {
            for path in paths {
                window.paint_path(path.clone(), color);
            }
        };
        for (tint, fill) in &still.fills {
            paint(std::slice::from_ref(fill), ink(ISLAND_COLORS[*tint], 0.14));
        }
        paint(moving.fill.as_slice(), ink(t.accent, 0.42));
        for edges in [&still.edges, &moving.edges] {
            paint(edges, ink(t.text_muted, 0.9));
        }
        paint(&moving.selected_edges, ink(t.accent, 1.));
        paint(&moving.seams, ink(t.danger, 1.));
        // The face under the pointer, outlined as it is in the 3D view.
        if let Some(uvs) = hover.and_then(|face| layout.face_uvs(face)) {
            let mut outline: Vec<Point<Pixels>> =
                uvs.iter().map(|uv| to_screen(*uv, origin, scale)).collect();
            outline.extend(outline.first().copied());
            fill_polygons(window, std::slice::from_ref(&outline), ink(t.text, 0.12));
            stroke_runs(
                window,
                std::slice::from_ref(&outline),
                3.5,
                ink(0x000000, 0.45),
            );
            stroke_runs(window, &[outline], 1.75, ink(t.text, 0.95));
        }
        // Vertices: small dots, the selected ones in the accent on a dark rim
        // and painted last.
        let dense = layout.points.len() > DOT_LIMIT;
        for wanted in [false, true] {
            for &corner in &layout.points {
                let on = marks.vertices[layout.vertices[corner as usize] as usize];
                if on != wanted || (!on && dense) {
                    continue;
                }
                let at = to_screen(layout.corners[corner as usize], origin, scale);
                if !bounds.dilate(px(7.)).contains(&at) {
                    continue;
                }
                if on {
                    dot(window, at, 7., ink(0x000000, 0.5));
                    dot(window, at, 5., ink(t.accent, 1.));
                } else {
                    dot(window, at, 4., ink(t.text, 0.85));
                }
            }
        }
        // Rotate and scale turn about the selection's center: mark it.
        if matches!(tool, UvTool::Rotate | UvTool::Scale) {
            let points: Vec<Vec2> = layout
                .faces
                .iter()
                .zip(&marks.faces)
                .filter(|(_, selected)| **selected)
                .flat_map(|(face, _)| layout.uvs(face).iter().copied())
                .collect();
            if !points.is_empty() {
                let at = to_screen(bounds_center(&points), origin, scale);
                ring(window, at, 7., 1.5, ink(t.accent, 1.));
                dot(window, at, 3., ink(t.accent, 1.));
            }
        }
    });
}

/// Window-wide capture during a UV or divider drag.
fn drag_capture(total: Rc<Cell<f32>>, cx: &mut Context<Studio>) -> impl IntoElement {
    let on_move = cx.listener(move |s, event: &MouseMoveEvent, _, cx| {
        if event.pressed_button != Some(MouseButton::Left) {
            s.finish_uv_drag(cx);
            return;
        }
        let pointer = crate::viewport::mouse_point(event.position);
        if let Some((x, split)) = s.model.uv.divider {
            let total = total.get().max(1.);
            s.model.uv.split = (split + (pointer.x - x) / total).clamp(0.2, 0.7);
            cx.notify();
        } else {
            s.uv_drag_moved(pointer, cx);
        }
    });
    let on_up = cx.listener(|s, _: &MouseUpEvent, _, cx| s.finish_uv_drag(cx));
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    on_move(event, window, cx);
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    on_up(event, window, cx);
                }
            });
        },
    )
    .absolute()
    .size_full()
}

/// Split `available` between the UV pane and the viewport.
pub(crate) fn split_width(s: &Studio, available: f32) -> f32 {
    if !s.uv_editor_visible() {
        return 0.;
    }
    s.model.uv.total.set(available);
    (available * s.model.uv.split)
        .round()
        .clamp(240., (available - 360.).max(240.))
}

#[cfg(test)]
mod tests {
    use super::super::uv_layout::{UvLayout, UvMarks};
    use super::*;
    use crate::testing::{NONE, TestStudio};
    use supersolid_core::{Primitive, UnwrapOptions};

    #[test]
    fn unwrapped_cube_has_islands_coverage_and_seams() {
        let mut mesh = Mesh::primitive(Primitive::Cube);
        let edges = mesh.edges();
        for edge in edges.iter().take(7) {
            mesh.attributes.seams.insert(*edge);
        }
        mesh.unwrap(&BTreeSet::new(), &UnwrapOptions::default())
            .unwrap();
        let vertices: BTreeSet<u32> = mesh.faces[0].iter().copied().collect();
        let layout = UvLayout::new(&mesh, &BTreeSet::new(), None);
        let marks = UvMarks::new(&layout, &[0usize].into_iter().collect(), vertices);
        assert!(layout.has_uvs);
        assert!(layout.islands >= 1);
        assert_eq!(layout.faces.len(), mesh.faces.len());
        assert!(layout.coverage > 0.05 && layout.coverage <= 1.01);
        assert!(!layout.seams.is_empty());
        assert_eq!(marks.faces.iter().filter(|on| **on).count(), 1);
        // The face's corners are selected (more than four where seams
        // split them) and its four edges highlighted.
        let selected = |corner: &&u32| {
            let vertex = layout.vertices[**corner as usize];
            marks.vertices[vertex as usize]
        };
        assert!(layout.points.iter().filter(selected).count() >= 4);
        assert!(marks.edges.len() >= 4);
    }

    #[test]
    fn frame_maps_the_unit_square_into_the_canvas() {
        let bounds = Bounds::new(point(px(100.), px(50.)), size(px(400.), px(300.)));
        let (origin, scale) = frame(bounds, 1., Vec2::ZERO);
        // 300 tall less the select-mode bar above and the labels below.
        assert!((scale - (300. - ROOM_TOP - ROOM_BOTTOM)).abs() < 1e-3);
        let corner = to_uv(origin, origin, scale);
        assert!(corner.length() < 1e-5);
        assert!(point_in_polygon(
            Vec2::new(0.5, 0.5),
            &[Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y]
        ));
    }

    #[test]
    fn fit_view_frames_the_tile_and_islands_outside_it() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(500.), px(760.)));
        // Only the tile: the resting view, whatever the pane's shape.
        let (zoom, pan) = fit_view(bounds, None);
        assert!((zoom - 1.).abs() < 1e-4);
        assert!(pan.length() < 1e-3);
        let (zoom, pan) = fit_view(bounds, Some((Vec2::splat(0.1), Vec2::splat(0.9))));
        assert!((zoom - 1.).abs() < 1e-4 && pan.length() < 1e-3);
        // An island hanging off the left: zoom out and keep every corner
        // inside the canvas room.
        let extent = (Vec2::new(-0.5, 0.), Vec2::new(1., 1.2));
        let (zoom, pan) = fit_view(bounds, Some(extent));
        assert!(zoom < 1.);
        let (origin, scale) = frame(bounds, zoom, pan);
        for corner in [extent.0, extent.1, Vec2::ZERO, Vec2::ONE] {
            let p = to_screen(corner, origin, scale);
            let (x, y) = (f32::from(p.x), f32::from(p.y));
            assert!(
                (ROOM_LEFT - 0.5..=500. - ROOM_RIGHT + 0.5).contains(&x),
                "{x}"
            );
            assert!(
                (ROOM_TOP - 0.5..=760. - ROOM_BOTTOM + 0.5).contains(&y),
                "{y}"
            );
        }
        // Width bound: the extent spans the room's width exactly.
        let left = f32::from(to_screen(extent.0, origin, scale).x);
        let right = f32::from(to_screen(extent.1, origin, scale).x);
        assert!((right - left - (500. - ROOM_LEFT - ROOM_RIGHT)).abs() < 0.5);
    }

    #[test]
    fn uv_picks_follow_the_viewport_select_mode() {
        use supersolid_core::{MeshElement, Primitive};
        let mesh = Mesh::primitive(Primitive::Cube);
        let picked: BTreeSet<usize> = [0].into_iter().collect();
        let corners = mesh.faces[0].len();
        let faces = uv_pick(&mesh, &picked, EditMode::Face);
        assert_eq!(faces, [MeshElement::Face(0)].into_iter().collect());
        let vertices = uv_pick(&mesh, &picked, EditMode::Vertex);
        assert_eq!(vertices.len(), corners);
        assert!(vertices.iter().all(|e| matches!(e, MeshElement::Vertex(v)
            if mesh.faces[0].contains(v))));
        let edges = uv_pick(&mesh, &picked, EditMode::Edge);
        assert_eq!(edges.len(), corners);
        assert!(edges.iter().all(|e| matches!(e, MeshElement::Edge(_))));
        // Out-of-range picks select nothing rather than a stale face.
        let stale: BTreeSet<usize> = [99].into_iter().collect();
        assert!(uv_pick(&mesh, &stale, EditMode::Face).is_empty());
        assert!(uv_pick(&mesh, &stale, EditMode::Vertex).is_empty());
    }

    /// A Studio with the UV pane open on `mesh`, its first face selected.
    fn uv_editing(mesh: Mesh) -> (TestStudio, u64) {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        *scene.object_mesh_mut(id).unwrap() = mesh;
        let mut studio = TestStudio::open(scene);
        studio.update(|s, _, _| s.select_objects([id].into_iter().collect(), Some(id)));
        edit_first_face(&mut studio);
        studio.update(|s, w, cx| {
            s.execute(Command::Model(ModelCommand::ToggleUvEditor), w, cx);
            assert!(s.uv_editor_visible(), "{}", s.status);
        });
        (studio, id)
    }

    fn edit_first_face(studio: &mut TestStudio) {
        studio.update(|s, w, cx| {
            s.execute(Command::SetEditMode(EditMode::Face), w, cx);
            s.set_components([supersolid_core::MeshElement::Face(0)].into());
        });
    }

    fn unwrapped_cube() -> Mesh {
        let mut mesh = Mesh::primitive(Primitive::Cube);
        mesh.smart_uv_project(&BTreeSet::new(), &Default::default())
            .unwrap();
        mesh
    }

    fn uvs(studio: &mut TestStudio, id: u64) -> Vec<Vec<Vec2>> {
        studio.update(|s, _, _| {
            let mesh = s.scene.object_mesh(id).unwrap();
            mesh.active_uv_map().unwrap().uvs.clone()
        })
    }

    /// Press on the first face in the canvas and pull it sideways, keeping
    /// the button down. Returns the UVs from before and where the pointer is.
    fn pull(studio: &mut TestStudio, id: u64) -> (Vec<Vec<Vec2>>, Vec2) {
        let before = uvs(studio, id);
        let at = studio.update(|s, _, _| {
            let uv = &s.model.uv;
            let (origin, scale) = frame(uv.bounds.get(), uv.zoom, uv.pan);
            let center = to_screen(bounds_center(&before[0]), origin, scale);
            crate::viewport::mouse_point(center)
        });
        studio.press(at, MouseButton::Left, NONE);
        for step in [20., 40.] {
            let to = at + Vec2::new(step, 0.);
            studio.drag(to, Some(MouseButton::Left), NONE);
        }
        assert!(uvs(studio, id) != before, "the drag moved nothing");
        (before, at + Vec2::new(40., 0.))
    }

    fn dragging(studio: &mut TestStudio) -> bool {
        studio.update(|s, _, _| s.model.uv.drag.is_some())
    }

    #[test]
    fn the_uv_editor_opens_from_object_mode() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let mut studio = TestStudio::open(scene);
        let toggle = Command::Model(ModelCommand::ToggleUvEditor);
        studio.update(|s, w, cx| {
            // Nothing to show: it says what is missing, and nothing opens by
            // itself later.
            s.execute(toggle, w, cx);
            assert_eq!(s.status, "Edit a mesh first · Tab enters Edit mode");
            assert!(!s.model.uv.open);

            s.select_objects([id].into_iter().collect(), Some(id));
            s.execute(toggle, w, cx);
            assert!(s.uv_editor_visible(), "{}", s.status);
            assert_eq!(s.edit_mode, EditMode::Face);
            assert!(!s.history.can_undo());
            // Left open, the pane goes with Edit mode and comes back.
            s.execute(Command::SetEditMode(EditMode::Object), w, cx);
            assert!(!s.uv_editor_visible());
            s.execute(toggle, w, cx);
            assert!(s.uv_editor_visible(), "{}", s.status);
            s.execute(toggle, w, cx);
            assert!(!s.uv_editor_visible() && s.mesh_editing());
        });
    }

    #[test]
    fn a_command_ends_a_uv_drag_as_one_undo_step() {
        let (mut studio, id) = uv_editing(unwrapped_cube());
        for keys in ["tab", "alt-u", "g"] {
            let (before, _) = pull(&mut studio, id);
            let moved = uvs(&mut studio, id);
            studio.keys(keys);
            assert!(!dragging(&mut studio), "{keys} left the drag open");
            studio.update(|s, _, cx| {
                s.finish_transform(true, cx);
                assert!(s.dirty, "{keys}");
                s.dirty = false;
            });
            assert!(uvs(&mut studio, id) == moved, "{keys} lost the drag");
            studio.keys("secondary-z");
            assert!(uvs(&mut studio, id) == before, "{keys}");
            studio.update(|s, w, cx| {
                assert!(!s.history.can_undo(), "{keys} left a second step");
                if !s.model.uv.open {
                    s.execute(Command::Model(ModelCommand::ToggleUvEditor), w, cx);
                }
            });
            // Back in the pane, for the next key.
            edit_first_face(&mut studio);
        }
    }

    /// Start typing into the Position X field.
    fn type_x(studio: &mut TestStudio, keys: &str) {
        studio.update(|s, w, cx| s.begin_field(crate::app::Field::Translation(0), w, cx));
        studio.keys(keys);
    }

    /// The object's X position, and the UVs.
    fn state(studio: &mut TestStudio, id: u64) -> (f32, Vec<Vec<Vec2>>) {
        let x = studio.update(|s, _, _| s.scene.object(id).unwrap().transform.translation.x);
        (x, uvs(studio, id))
    }

    #[test]
    fn a_uv_drag_and_an_open_field_undo_in_order() {
        for key in ["enter", "tab"] {
            // Open before the drag: the press settles it, and the key has
            // nothing left to apply.
            let (mut studio, id) = uv_editing(unwrapped_cube());
            type_x(&mut studio, "2");
            let (before, at) = pull(&mut studio, id);
            let (x, moved) = state(&mut studio, id);
            studio.keys(key);
            studio.release(at, MouseButton::Left, NONE);
            assert!(!dragging(&mut studio));
            assert!(state(&mut studio, id) == (x, moved), "{key}");
            studio.keys("escape secondary-z");
            assert!(state(&mut studio, id) == (x, before), "{key}: undo");

            // Opened during the drag: applying it keeps the drag first.
            let (mut studio, id) = uv_editing(unwrapped_cube());
            let (before, at) = pull(&mut studio, id);
            let (x, moved) = state(&mut studio, id);
            type_x(&mut studio, "2");
            studio.keys(key);
            assert!(!dragging(&mut studio), "{key} left the drag open");
            studio.release(at, MouseButton::Left, NONE);
            assert!(state(&mut studio, id) == (2., moved.clone()), "{key}");
            studio.keys("escape secondary-z");
            assert!(state(&mut studio, id) == (x, moved), "{key}: first undo");
            studio.keys("secondary-z");
            assert!(state(&mut studio, id) == (x, before), "{key}: second undo");
        }
    }

    #[test]
    fn background_work_that_finishes_during_a_uv_drag_undoes_after_it() {
        let path = std::env::temp_dir().join(format!("uv-drag-{}.png", std::process::id()));
        image::RgbaImage::new(2, 2).save(&path).unwrap();
        let slot = supersolid_core::TextureSlot::BaseColor;
        let textured = |studio: &mut TestStudio, id: u64| {
            studio.update(|s, _, _| {
                let material = s.scene.object_material(id).unwrap();
                material.textures[slot as usize].is_some()
            })
        };
        let (mut studio, id) = uv_editing(unwrapped_cube());
        studio.update(|s, w, cx| s.execute(Command::LoadTexture(slot), w, cx));
        assert!(studio.update(|s, _, _| s.uv_editor_visible()));
        let (before, at) = pull(&mut studio, id);
        let moved = uvs(&mut studio, id);
        studio.choose_paths(vec![path.clone()]);
        std::fs::remove_file(&path).unwrap();
        assert!(textured(&mut studio, id), "{}", studio.status());
        assert!(!dragging(&mut studio), "the texture left the drag open");
        studio.release(at, MouseButton::Left, NONE);
        studio.keys("secondary-z");
        assert!(!textured(&mut studio, id) && uvs(&mut studio, id) == moved);
        studio.keys("secondary-z");
        assert!(uvs(&mut studio, id) == before);

        // The world image takes the way of every other choice in a dialog.
        let (before, at) = pull(&mut studio, id);
        let moved = uvs(&mut studio, id);
        studio.update(|s, _, cx| {
            let edit = |scene: &mut Scene| {
                scene.world.strength += 1.;
                Ok(String::new())
            };
            s.edit_scene(edit, cx)
        });
        assert!(!dragging(&mut studio), "the world left the drag open");
        studio.release(at, MouseButton::Left, NONE);
        studio.keys("secondary-z");
        assert!(uvs(&mut studio, id) == moved);
        studio.keys("secondary-z");
        assert!(uvs(&mut studio, id) == before);
    }

    #[test]
    fn a_node_edit_during_a_uv_drag_undoes_after_it() {
        use supersolid_core::geometry_nodes::GeoNodeKind;
        use supersolid_core::shader_graph::NodeKind;
        for geometry in [false, true] {
            let (mut studio, id) = uv_editing(unwrapped_cube());
            studio.update(|s, _, cx| {
                s.add_modifier(crate::ui::modifiers::ModifierType::GeometryNodes, cx)
                    .unwrap();
            });
            let nodes = |studio: &mut TestStudio| {
                studio.update(|s, _, _| {
                    let material = s.scene.object_material(id).unwrap();
                    let modifier = &s.scene.object_modifiers(id).unwrap()[0].kind;
                    let supersolid_core::ModifierKind::Nodes(geometry) = modifier else {
                        panic!("not geometry nodes");
                    };
                    let shader = material.graph.as_ref().map_or(0, |g| g.nodes.len());
                    (shader, geometry.graph.nodes.len())
                })
            };
            let start = nodes(&mut studio);
            let (before, at) = pull(&mut studio, id);
            let moved = uvs(&mut studio, id);
            studio.update(|s, _, cx| {
                if geometry {
                    s.edit_geometry_graph((id, 0), true, cx, |graph| {
                        graph.add_node(GeoNodeKind::JoinGeometry, [0., 0.]);
                    });
                } else {
                    let material = s.scene.material_slots(id)[0];
                    s.edit_graph(material, true, cx, |graph, _| {
                        graph.add_node(NodeKind::Noise, [0., 0.]);
                    });
                }
            });
            assert!(nodes(&mut studio) != start);
            assert!(!dragging(&mut studio), "the node edit left the drag open");
            studio.release(at, MouseButton::Left, NONE);
            studio.keys("secondary-z");
            assert!(nodes(&mut studio) == start && uvs(&mut studio, id) == moved);
            studio.keys("secondary-z");
            assert!(uvs(&mut studio, id) == before);
        }
    }

    #[test]
    fn undo_and_escape_put_a_uv_drag_back_and_nothing_else() {
        let (mut studio, id) = uv_editing(unwrapped_cube());
        studio.update(|s, w, cx| s.execute(Command::Model(ModelCommand::MirrorUvs), w, cx));
        for (keys, typing) in [
            ("secondary-z", false),
            ("escape", false),
            ("secondary-z", true),
            ("escape", true),
        ] {
            if typing {
                type_x(&mut studio, "2");
            }
            let (before, at) = pull(&mut studio, id);
            studio.keys(keys);
            assert!(!dragging(&mut studio), "{keys} left the drag open");
            assert!(uvs(&mut studio, id) == before, "{keys}");
            // The rest of the pointer's travel does nothing.
            studio.drag(at + Vec2::splat(30.), Some(MouseButton::Left), NONE);
            studio.release(at, MouseButton::Left, NONE);
            assert!(uvs(&mut studio, id) == before, "{keys}");
            studio.update(|s, _, _| {
                assert!(s.history.can_undo() && !s.history.can_redo(), "{keys}");
            });
        }
    }

    #[test]
    fn a_uv_drag_never_writes_to_another_mesh() {
        let (mut studio, id) = uv_editing(unwrapped_cube());
        let (_, at) = pull(&mut studio, id);
        studio.update(|s, _, cx| {
            let mesh = s.scene.object_mesh_mut(id).unwrap();
            mesh.triangulate_faces(&[0].into()).unwrap();
            s.invalidate(true, cx);
        });
        let before = uvs(&mut studio, id);
        studio.drag(at + Vec2::splat(30.), Some(MouseButton::Left), NONE);
        assert!(uvs(&mut studio, id) == before);
        assert!(!dragging(&mut studio));
        studio.update(|s, _, _| s.scene.validate().unwrap());
    }

    #[test]
    fn the_3d_view_follows_a_uv_drag() {
        let (mut studio, id) = uv_editing(unwrapped_cube());
        let before = studio.update(|s, _, _| s.scene_revision);
        pull(&mut studio, id);
        studio.update(|s, _, _| {
            assert!(s.model.uv.drag.is_some());
            assert!(s.scene_revision > before);
        });
    }

    /// Moving UVs moves no vertex. On a dense mesh, working the cage out again
    /// takes longer than a frame.
    #[test]
    fn a_uv_drag_keeps_what_the_viewport_worked_out_about_the_cage() {
        let (mut studio, id) = uv_editing(unwrapped_cube());
        let cage = |studio: &mut TestStudio| {
            let middle = studio.at(glam::Vec3::ZERO);
            studio.update(|s, _, _| {
                s.cage_wire().unwrap();
                s.pick_cage_edge(middle);
                s.pick_cage_face(middle).unwrap();
                s.model.cage.held().map(Option::unwrap)
            })
        };
        let before = cage(&mut studio);
        let (_, at) = pull(&mut studio, id);
        let kept = |now: &[Rc<dyn std::any::Any>; 4]| {
            before
                .iter()
                .zip(now)
                .map(|(a, b)| Rc::ptr_eq(a, b))
                .collect::<Vec<_>>()
        };
        assert_eq!(kept(&cage(&mut studio)), [true; 4]);
        studio.release(at, MouseButton::Left, NONE);
        // An edit that does move vertices leaves none of it.
        studio.update(|s, _, cx| {
            s.scene.object_mesh_mut(id).unwrap().positions[0].x -= 0.1;
            s.invalidate(true, cx);
        });
        assert_eq!(kept(&cage(&mut studio)), [false; 4]);
    }
}
