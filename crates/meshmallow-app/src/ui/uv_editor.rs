//! The UV editor split (UX-AUDIT C9): in Edit mode the viewport area
//! splits 45/55 with the UV canvas on the left. It draws the active UV map's
//! islands on an 8 x 8 checker in the unit square, tints each island, marks
//! seams in the danger colour and keeps selection in sync with the 3D view.
//! Drag moves the selected faces' UVs; ⌥-drag rotates and ⌘-drag scales
//! them about their center. Wheel pans, ⌘ or pinch zooms.
use super::assets::{Icon, icon};
use super::components::*;
use super::tokens::*;
use crate::app::{Command, EditMode, Studio};
use crate::edit_tools::{ModelCommand, elements_from_vertices};
use crate::sketch::overlay::ink;
use crate::theme::Colors;
use glam::Vec2;
use gpui::{
    Bounds, Context, CursorStyle, DispatchPhase, Div, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, SharedString, canvas, div, fill, point, prelude::*,
    px, rgb, size,
};
use meshmallow_core::{Mesh, Scene};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;

/// The default share of the split given to the UV canvas.
pub(crate) const DEFAULT_SPLIT: f32 = 0.45;
const TOOLBAR_H: f32 = 32.;
const FOOTER_H: f32 = 24.;
/// Island tints: mint, blue, amber, coral, green, cyan.
const ISLAND_COLORS: [u32; 6] = [0x5fd4b0, 0x5f9ff5, 0xf0b44c, 0xf2757a, 0x7ccf6a, 0x4cc9e0];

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

/// UV editor state. Session only: never saved or undone.
pub(crate) struct UvState {
    pub open: bool,
    pub checker: bool,
    pub sync: bool,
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
}

impl Default for UvState {
    fn default() -> Self {
        Self {
            open: false,
            checker: true,
            sync: true,
            split: DEFAULT_SPLIT,
            zoom: 1.,
            pan: Vec2::ZERO,
            bounds: Default::default(),
            total: Default::default(),
            drag: None,
            divider: None,
        }
    }
}

/// The unit square's placement in the canvas: bottom-left corner and
/// pixels per UV unit.
pub(crate) fn frame(bounds: Bounds<Pixels>, zoom: f32, pan: Vec2) -> (Vec2, f32) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let side = ((w.min(h) - 48.).max(32.)) * zoom;
    let center = Vec2::new(
        f32::from(bounds.origin.x) + w * 0.5,
        f32::from(bounds.origin.y) + h * 0.5,
    ) + pan;
    (center + Vec2::new(-side * 0.5, side * 0.5), side)
}

fn to_screen(uv: Vec2, origin: Vec2, scale: f32) -> Point<Pixels> {
    point(px(origin.x + uv.x * scale), px(origin.y - uv.y * scale))
}

fn to_uv(screen: Vec2, origin: Vec2, scale: f32) -> Vec2 {
    Vec2::new((screen.x - origin.x) / scale, (origin.y - screen.y) / scale)
}

/// Twice the signed area of a polygon.
fn area2(points: &[Vec2]) -> f32 {
    (0..points.len())
        .map(|i| {
            let a = points[i];
            let b = points[(i + 1) % points.len()];
            a.perp_dot(b)
        })
        .sum()
}

/// Area of a planar or nearly planar polygon face.
fn face_area(mesh: &Mesh, face: &[u32]) -> f32 {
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

fn point_in_polygon(p: Vec2, polygon: &[Vec2]) -> bool {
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

/// What the canvas draws, computed once per frame.
#[derive(Default)]
pub(crate) struct UvPicture {
    /// (face, island, selected, uv polygon)
    pub faces: Vec<(usize, usize, bool, Vec<Vec2>)>,
    pub seams: Vec<[Vec2; 2]>,
    pub islands: usize,
    pub coverage: f32,
    pub stretch: f32,
    pub density: f32,
    pub has_uvs: bool,
}

/// The UV layout of `faces` (every face when empty) of `mesh`.
pub(crate) fn picture(
    mesh: &Mesh,
    shown: &BTreeSet<usize>,
    selected: &BTreeSet<usize>,
) -> UvPicture {
    let Some(map) = mesh.active_uv_map() else {
        return UvPicture::default();
    };
    let islands = mesh.uv_islands(shown, mesh.attributes.active_uv_map);
    let mut island_of = vec![usize::MAX; mesh.faces.len()];
    for (index, island) in islands.iter().enumerate() {
        for face in island {
            if let Some(slot) = island_of.get_mut(*face) {
                *slot = index;
            }
        }
    }
    let mut picture = UvPicture {
        islands: islands.len(),
        has_uvs: true,
        ..Default::default()
    };
    let (mut uv_total, mut world_total) = (0f32, 0f32);
    let mut ratios = Vec::new();
    for (face, vertices) in mesh.faces.iter().enumerate() {
        if !shown.is_empty() && !shown.contains(&face) {
            continue;
        }
        let Some(uvs) = map.uvs.get(face).filter(|uvs| uvs.len() == vertices.len()) else {
            continue;
        };
        for (k, uv) in uvs.iter().enumerate() {
            let next = (k + 1) % vertices.len();
            if mesh.is_seam(vertices[k], vertices[next]) {
                picture.seams.push([*uv, uvs[next]]);
            }
        }
        let uv_area = area2(uvs).abs() * 0.5;
        let world_area = face_area(mesh, vertices);
        uv_total += uv_area;
        world_total += world_area;
        if world_area > 1.0e-12 {
            ratios.push((uv_area / world_area, world_area));
        }
        picture.faces.push((
            face,
            island_of.get(face).copied().unwrap_or(0),
            selected.contains(&face),
            uvs.clone(),
        ));
    }
    picture.coverage = uv_total;
    if world_total > 1.0e-12 && uv_total > 1.0e-12 {
        let mean = uv_total / world_total;
        picture.stretch = ratios
            .iter()
            .map(|(ratio, area)| (ratio / mean).max(1.0e-6).ln().abs() * area)
            .sum::<f32>()
            / world_total;
        picture.density = mean.sqrt() * 1024.;
    }
    picture
}

impl Studio {
    /// Whether the UV pane is on screen.
    pub(crate) fn uv_editor_visible(&self) -> bool {
        self.model.uv.open && self.mesh_editing()
    }

    /// Faces the UV canvas shows: every face with sync on, otherwise the
    /// selected ones.
    fn uv_shown_faces(&self) -> BTreeSet<usize> {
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

    fn uv_face_at(&self, pointer: Vec2) -> Option<usize> {
        let mesh = self.selected_cage()?.mesh;
        let (origin, scale) = frame(
            self.model.uv.bounds.get(),
            self.model.uv.zoom,
            self.model.uv.pan,
        );
        let uv = to_uv(pointer, origin, scale);
        let shown = self.uv_shown_faces();
        let map = mesh.active_uv_map()?;
        (0..mesh.faces.len())
            .rev()
            .filter(|face| shown.is_empty() || shown.contains(face))
            .find(|face| {
                map.uvs
                    .get(*face)
                    .is_some_and(|uvs| point_in_polygon(uv, uvs))
            })
    }

    fn uv_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let pointer = crate::viewport::mouse_point(event.position);
        let Some(id) = self.selected else {
            return;
        };
        let face = self.uv_face_at(pointer);
        let mut selected = self.selected_faces();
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
        let pivot = points.iter().sum::<Vec2>() / points.len() as f32;
        let gesture = if event.modifiers.alt {
            UvGesture::Rotate
        } else if event.modifiers.platform || event.modifiers.control {
            UvGesture::Scale
        } else {
            UvGesture::Move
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
        let elements = if self.edit_mode == EditMode::Face {
            faces
                .iter()
                .map(|f| meshmallow_core::MeshElement::Face(*f))
                .collect()
        } else {
            let vertices: BTreeSet<u32> = faces
                .iter()
                .filter_map(|f| mesh.faces.get(*f))
                .flatten()
                .copied()
                .collect();
            elements_from_vertices(&mesh, &vertices, self.edit_mode)
        };
        self.set_components(elements);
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
        let Some(before) = drag.before.object_mesh(drag.object) else {
            return;
        };
        let map_index = before.attributes.active_uv_map;
        let Some(before_map) = before.attributes.uv_maps.get(map_index) else {
            return;
        };
        let faces = drag.faces.clone();
        let moved: Vec<(usize, Vec<Vec2>)> = faces
            .iter()
            .filter_map(|f| {
                before_map
                    .uvs
                    .get(*f)
                    .map(|uvs| (*f, uvs.iter().map(|uv| transform(*uv)).collect()))
            })
            .collect();
        let object = drag.object;
        let gesture = drag.gesture;
        if let Some(mesh) = self.scene.object_mesh_mut(object)
            && let Some(map) = mesh.attributes.uv_maps.get_mut(map_index)
        {
            for (face, uvs) in moved {
                if let Some(slot) = map.uvs.get_mut(face) {
                    *slot = uvs;
                }
            }
        }
        self.status = match gesture {
            UvGesture::Move => "Moving UVs · release to apply",
            UvGesture::Rotate => "Rotating UVs · release to apply",
            UvGesture::Scale => "Scaling UVs · release to apply",
        }
        .into();
        cx.notify();
    }

    fn finish_uv_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.model.uv.drag.take()
            && drag.moved
            && *drag.before != self.scene
        {
            self.history.checkpoint(&drag.before);
            self.dirty = true;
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
            self.invalidate(true, cx);
        }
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
    let cage = s.selected_cage()?;
    let selected = s.selected_faces();
    let shown = s.uv_shown_faces();
    let picture = Rc::new(picture(cage.mesh, &shown, &selected));
    let uv = &s.model.uv;
    let toggle = |id: &'static str,
                  label: &'static str,
                  on: bool,
                  command: ModelCommand,
                  detail: &'static str,
                  cx: &mut Context<Studio>| {
        on_command(
            segment(t, id, on, H_SM)
                .px(px(SP_2))
                .text_size(px(TEXT_SM))
                .child(label)
                .tooltip(tip_detail(t, label, detail, None)),
            Command::Model(command),
            cx,
        )
    };
    let toolbar = row()
        .h(px(TOOLBAR_H))
        .flex_shrink_0()
        .px(px(SP_2))
        .gap(px(SP_1))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(
            div()
                .pl(px(SP_1))
                .pr(px(SP_1_5))
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(t.text))
                .child("UV"),
        )
        .child(
            on_command(
                button(t, "uv-unwrap", "Unwrap", None, Tone::Ghost),
                Command::Model(ModelCommand::Unwrap(false)),
                cx,
            )
            .child(keycaps(t, "U"))
            .tooltip(command_tip(t, Command::Model(ModelCommand::Unwrap(false)))),
        )
        .child(
            on_command(
                button(t, "uv-pack", "Pack", None, Tone::Ghost),
                Command::Model(ModelCommand::PackIslands),
                cx,
            )
            .tooltip(command_tip(t, Command::Model(ModelCommand::PackIslands))),
        )
        .child(vrule(t, 16.))
        .child(
            segmented(t)
                .child(toggle(
                    "uv-checker",
                    "Checker",
                    uv.checker,
                    ModelCommand::ToggleUvChecker,
                    "An 8 x 8 grid shows stretching",
                    cx,
                ))
                .child(toggle(
                    "uv-sync",
                    "Sync",
                    uv.sync,
                    ModelCommand::ToggleUvSync,
                    "Show every face and select in both views",
                    cx,
                )),
        )
        .child(spacer())
        .child(command_icon(
            t,
            "uv-close",
            Icon::Close,
            Command::Model(ModelCommand::ToggleUvEditor),
            false,
            H_SM,
            cx,
        ));
    let bounds_cell = uv.bounds.clone();
    let (zoom, pan, checker) = (uv.zoom, uv.pan, uv.checker);
    let painted = picture.clone();
    let canvas_el = canvas(
        move |bounds, _, _| bounds_cell.set(bounds),
        move |bounds, _, window, _| {
            paint_canvas(t, &painted, bounds, zoom, pan, checker, window);
        },
    )
    .size_full();
    let stats = if picture.has_uvs {
        format!(
            "{} · {}% coverage · stretch {:.2} · {} px/m",
            if picture.islands == 1 {
                "1 island".to_owned()
            } else {
                format!("{} islands", picture.islands)
            },
            (picture.coverage * 100.).round() as i64,
            picture.stretch,
            picture.density.round() as i64
        )
    } else {
        "No UV map".to_owned()
    };
    let empty = (!picture.has_uvs).then(|| {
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
                .on_scroll(cx.listener(|s, event: &ScrollEvent, _, cx| {
                    cx.stop_propagation();
                    s.uv_scroll(event, cx);
                })),
        )
        .child(
            row()
                .h(px(FOOTER_H))
                .flex_shrink_0()
                .px(px(SP_3))
                .gap(px(SP_2))
                .border_t_1()
                .border_color(rgb(t.hairline))
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_muted))
                .tabular()
                .child(icon(Icon::Grid, ICON_SM, t.text_faint))
                .child(div().flex_1().min_w(px(0.)).truncate().child(stats))
                .when(!picture.seams.is_empty(), |d| {
                    // The key for the red edges, so they read as seams and
                    // never as errors.
                    d.child(
                        row()
                            .flex_shrink_0()
                            .gap(px(SP_1_5))
                            .child(div().w(px(12.)).h(px(2.)).rounded_full().bg(rgb(t.danger)))
                            .child("Seam"),
                    )
                }),
        )
        .child(
            // The divider: a hairline with a wider grip.
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(-1.))
                .w(px(1.))
                .bg(rgb(t.hairline))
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

fn paint_canvas(
    t: Colors,
    picture: &UvPicture,
    bounds: Bounds<Pixels>,
    zoom: f32,
    pan: Vec2,
    checker: bool,
    window: &mut gpui::Window,
) {
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        let (origin, scale) = frame(bounds, zoom, pan);
        let square = Bounds::new(
            point(px(origin.x), px(origin.y - scale)),
            size(px(scale), px(scale)),
        );
        window.paint_quad(fill(square, ink(t.surface, 1.)));
        if checker {
            let cell = scale / 8.;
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
                        ink(t.text, if t.dark { 0.07 } else { 0.06 }),
                    ));
                }
            }
        }
        // Grid: hairlines every 0.1, stronger lines at 0.5, the square's edge.
        let mut fine = Vec::new();
        let mut strong = Vec::new();
        for i in 1..10 {
            let f = i as f32 / 10.;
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
            if i == 5 {
                strong.extend(lines);
            } else {
                fine.extend(lines);
            }
        }
        crate::sketch::overlay::stroke_runs(window, &fine, 1., ink(t.hairline, 1.));
        crate::sketch::overlay::stroke_runs(window, &strong, 1., ink(t.border, 1.));
        let edge: Vec<Point<Pixels>> = [[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.]]
            .into_iter()
            .map(|[u, v]| to_screen(Vec2::new(u, v), origin, scale))
            .collect();
        crate::sketch::overlay::stroke_runs(window, &[edge], 1., ink(t.border_strong, 1.));
        // Island tints, then the selection on top.
        let polygon = |uvs: &[Vec2]| -> Vec<Point<Pixels>> {
            uvs.iter().map(|uv| to_screen(*uv, origin, scale)).collect()
        };
        for (index, color) in ISLAND_COLORS.iter().enumerate() {
            let fills: Vec<Vec<Point<Pixels>>> = picture
                .faces
                .iter()
                .filter(|(_, island, selected, _)| {
                    island % ISLAND_COLORS.len() == index && !selected
                })
                .map(|(_, _, _, uvs)| polygon(uvs))
                .collect();
            crate::sketch::overlay::fill_polygons(window, &fills, ink(*color, 0.16));
        }
        let selected: Vec<Vec<Point<Pixels>>> = picture
            .faces
            .iter()
            .filter(|(_, _, selected, _)| *selected)
            .map(|(_, _, _, uvs)| polygon(uvs))
            .collect();
        crate::sketch::overlay::fill_polygons(window, &selected, ink(t.accent, 0.28));
        let outline = |uvs: &[Vec2]| {
            let mut run = polygon(uvs);
            if let Some(first) = run.first().copied() {
                run.push(first);
            }
            run
        };
        let edges: Vec<Vec<Point<Pixels>>> = picture
            .faces
            .iter()
            .filter(|(_, _, selected, _)| !selected)
            .map(|(_, _, _, uvs)| outline(uvs))
            .collect();
        crate::sketch::overlay::stroke_runs(window, &edges, 1.5, ink(t.text_muted, 0.9));
        let selected_edges: Vec<Vec<Point<Pixels>>> = picture
            .faces
            .iter()
            .filter(|(_, _, selected, _)| *selected)
            .map(|(_, _, _, uvs)| outline(uvs))
            .collect();
        crate::sketch::overlay::stroke_runs(window, &selected_edges, 2., ink(t.accent, 1.));
        let seams: Vec<Vec<Point<Pixels>>> = picture
            .seams
            .iter()
            .map(|[a, b]| vec![to_screen(*a, origin, scale), to_screen(*b, origin, scale)])
            .collect();
        crate::sketch::overlay::stroke_runs(window, &seams, 2., ink(t.danger, 1.));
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

#[allow(dead_code)]
fn _id(id: &'static str) -> SharedString {
    SharedString::from(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::{Primitive, UnwrapOptions};

    #[test]
    fn unwrapped_cube_has_islands_coverage_and_seams() {
        let mut mesh = Mesh::primitive(Primitive::Cube);
        let edges = mesh.edges();
        for edge in edges.iter().take(7) {
            mesh.attributes.seams.insert(*edge);
        }
        mesh.unwrap(&BTreeSet::new(), &UnwrapOptions::default())
            .unwrap();
        let picture = picture(&mesh, &BTreeSet::new(), &[0usize].into_iter().collect());
        assert!(picture.has_uvs);
        assert!(picture.islands >= 1);
        assert_eq!(picture.faces.len(), mesh.faces.len());
        assert!(picture.coverage > 0.05 && picture.coverage <= 1.01);
        assert!(!picture.seams.is_empty());
        assert_eq!(picture.faces.iter().filter(|f| f.2).count(), 1);
    }

    #[test]
    fn frame_maps_the_unit_square_into_the_canvas() {
        let bounds = Bounds::new(point(px(100.), px(50.)), size(px(400.), px(300.)));
        let (origin, scale) = frame(bounds, 1., Vec2::ZERO);
        assert!((scale - 252.).abs() < 1e-3);
        let corner = to_uv(origin, origin, scale);
        assert!(corner.length() < 1e-5);
        assert!(point_in_polygon(
            Vec2::new(0.5, 0.5),
            &[Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y]
        ));
    }
}
