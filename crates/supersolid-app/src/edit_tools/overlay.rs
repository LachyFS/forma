//! What the modelling tools draw over the viewport: the modifier cage, seams
//! and sharp edges, the loop cut and knife previews, the proportional
//! editing radius and the pointer pill with the tool's primary value.
use super::cage::CageWire;
use super::tool::{Phase, ToolKind};
use crate::app::{EditMode, Studio};
use crate::sketch::overlay::{Projector, dot, ink, label, stroke_dashed, stroke_runs};
use crate::theme::Colors;
use glam::{Mat4, Vec2, Vec3};
use gpui::{App, Bounds, Pixels, Point, Window, point, px};
use std::rc::Rc;

/// Everything to paint, gathered while the view is borrowed.
#[derive(Default)]
pub(crate) struct ModelOverlay {
    pub colors: Option<Colors>,
    pub mode: Option<EditMode>,
    pub cage: Option<Rc<CageWire>>,
    /// Selected vertices and faces, so their dots draw in the accent.
    pub selected_vertices: std::collections::BTreeSet<u32>,
    pub selected_faces: std::collections::BTreeSet<usize>,
    pub seams: Vec<[Vec3; 2]>,
    pub sharp: Vec<[Vec3; 2]>,
    /// The face under the pointer in the UV editor, as a closed world
    /// polygon, so the canvas and the mesh point at the same face.
    pub uv_hover: Option<Vec<Vec3>>,
    /// Loop cut preview: the new loops (in view, and behind the surface),
    /// the ring of edges they cross, the hovered edge and the stubs where a
    /// loop stops.
    pub loops: Vec<Vec<Vec3>>,
    pub loops_hidden: Vec<Vec<Vec3>>,
    pub ring: Vec<[Vec3; 2]>,
    pub hovered: Option<[Vec3; 2]>,
    pub stops: Vec<[Vec3; 2]>,
    /// Knife points placed so far and the point the next click adds.
    pub knife: Vec<Vec3>,
    pub knife_next: Option<Vec3>,
    /// Proportional editing: center (world) and radius in pixels.
    pub radius: Option<(Vec3, f32, String)>,
    /// The pointer pill: position, text and whether it warns.
    pub pill: Option<(Vec2, String, bool)>,
}

impl Studio {
    /// The overlay for the viewport canvas, if Edit mode or a tool has one.
    pub(crate) fn model_overlay(&self) -> Option<Rc<ModelOverlay>> {
        let mut overlay = ModelOverlay {
            colors: Some(self.theme_colors()),
            ..Default::default()
        };
        let mut any = false;
        if self.mesh_editing() {
            overlay.mode = Some(self.edit_mode);
            overlay.cage = self.cage_wire();
            any |= overlay.cage.is_some();
            for element in &self.shown_components().elements {
                match *element {
                    supersolid_core::MeshElement::Vertex(i) => {
                        overlay.selected_vertices.insert(i);
                    }
                    supersolid_core::MeshElement::Edge([a, b]) => {
                        overlay.selected_vertices.extend([a, b]);
                    }
                    supersolid_core::MeshElement::Face(f) => {
                        overlay.selected_faces.insert(f);
                    }
                }
            }
            if let Some(cage) = self.selected_cage() {
                let world = |i: u32| {
                    cage.world_transform
                        .transform_point3(cage.mesh.positions[i as usize])
                };
                let query = self.visibility_query();
                let camera = self.scene.camera;
                let visible = |a: Vec3, b: Vec3| {
                    crate::viewport::visible_in_query(camera, query, a.lerp(b, 0.5))
                };
                let count = cage.mesh.positions.len() as u32;
                for [a, b] in &cage.mesh.attributes.seams {
                    if *a < count && *b < count {
                        let (pa, pb) = (world(*a), world(*b));
                        if visible(pa, pb) {
                            overlay.seams.push([pa, pb]);
                        }
                    }
                }
                for [a, b] in &cage.mesh.attributes.sharp_edges {
                    if *a < count && *b < count {
                        let (pa, pb) = (world(*a), world(*b));
                        if visible(pa, pb) {
                            overlay.sharp.push([pa, pb]);
                        }
                    }
                }
                any |= !overlay.seams.is_empty() || !overlay.sharp.is_empty();
                if let Some(face) = self
                    .model
                    .uv
                    .hover
                    .filter(|_| self.uv_editor_visible())
                    .and_then(|face| cage.mesh.faces.get(face))
                    .filter(|face| face.iter().all(|i| *i < count))
                {
                    let mut ring: Vec<Vec3> = face.iter().map(|i| world(*i)).collect();
                    ring.push(ring[0]);
                    overlay.uv_hover = Some(ring);
                    any = true;
                }
            }
        }
        if let Some(tool) = self.model.tool.as_ref() {
            any = true;
            if let Some(preview) = &tool.preview
                && tool.phase == Phase::Hover
            {
                // The loops are clipped like the cage wire, so the part
                // behind the surface reads as behind it.
                let query = self.visibility_query();
                for line in &preview.lines {
                    for pair in line.windows(2) {
                        super::cage::clip_edge(
                            &self.scene,
                            query,
                            pair[0],
                            pair[1],
                            &mut overlay.loops,
                            &mut overlay.loops_hidden,
                        );
                    }
                }
                overlay.ring = preview.ring.clone();
                overlay.hovered = Some(preview.hovered);
                overlay.stops = preview.stops.clone();
            }
            if tool.kind == ToolKind::Knife {
                overlay.knife = tool.points.clone();
                overlay.knife_next = tool.next_point;
            }
            // The floating tool bar already shows loop cut's Cuts and Slide;
            // the pointer keeps only guidance and warnings, so the number is
            // never drawn over the edge being picked.
            overlay.pill = self
                .pill_text()
                .filter(|(text, warn)| {
                    *warn
                        || tool.kind != ToolKind::LoopCut
                        || !(text.starts_with(char::is_numeric) || text.starts_with("Slide"))
                })
                .map(|(text, warn)| (tool.pointer, text, warn));
        } else if let Some(drag) = self.model.modifiers.width_drag.as_ref() {
            any = true;
            overlay.pill = Some((
                self.last_mouse,
                crate::sketch::overlay::format_length(drag.width),
                false,
            ));
        }
        if let Some(drag) = self.transform_drag.as_ref()
            && self.edit_mode.is_component()
            && self.model.proportional.enabled
        {
            let radius = self.model.proportional.radius;
            let pixels = radius / self.world_per_pixel(drag.pivot).max(1.0e-9);
            overlay.radius = Some((
                drag.pivot,
                pixels,
                format!(
                    "{} · {}",
                    crate::sketch::overlay::format_length(radius),
                    self.model.proportional.falloff.label()
                ),
            ));
            any = true;
        }
        any.then(|| Rc::new(overlay))
    }

    /// The running tool's primary value for the pointer pill, and whether it
    /// is a warning.
    pub(crate) fn pill_text(&self) -> Option<(String, bool)> {
        let tool = self.model.tool.as_ref()?;
        if let Some(error) = &tool.error {
            return Some((error.clone(), true));
        }
        let p = &tool.params;
        Some(match (tool.kind, tool.phase) {
            (ToolKind::LoopCut, Phase::Hover) => match &tool.preview {
                Some(preview) if preview.note.is_some() => {
                    (preview.note.unwrap_or_default().to_owned(), true)
                }
                Some(_) => (
                    if p.cuts == 1 {
                        "1 cut".to_owned()
                    } else {
                        format!("{} cuts", p.cuts)
                    },
                    false,
                ),
                None => ("Point at an edge".to_owned(), false),
            },
            (ToolKind::LoopCut, _) => (format!("Slide {:.2}", p.slide), false),
            (ToolKind::Knife, _) => {
                let (Some(last), Some(next)) = (tool.points.last(), tool.next_point) else {
                    return None;
                };
                (
                    crate::sketch::overlay::format_length(last.distance(next)),
                    false,
                )
            }
            (ToolKind::Bevel, _) => (
                format!(
                    "{} · {} seg",
                    crate::sketch::overlay::format_length(p.width),
                    p.segments
                ),
                false,
            ),
            (ToolKind::Inset, _) => (crate::sketch::overlay::format_length(p.thickness), false),
            (ToolKind::ExtrudeIndividual, _) => {
                (crate::sketch::overlay::format_length(p.distance), false)
            }
            (ToolKind::Spin, _) => (
                format!("{}° · {} steps", p.spin_angle.round(), p.spin_steps),
                false,
            ),
            (ToolKind::Screw, _) => (format!("{} turns", p.screw_turns), false),
            (ToolKind::Bridge, _) => return None,
        })
    }
}

fn circle(center: Point<Pixels>, radius: f32) -> Vec<Point<Pixels>> {
    (0..=72)
        .map(|i| {
            let a = i as f32 / 72. * std::f32::consts::TAU;
            center + point(px(radius * a.cos()), px(radius * a.sin()))
        })
        .collect()
}

/// The typical distance between `points` on screen: the side of the square
/// each would get if they shared their bounding box evenly.
fn screen_spacing(points: impl Iterator<Item = Point<Pixels>>) -> f32 {
    let (mut low, mut high, mut count) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN), 0usize);
    for p in points {
        let p = crate::sketch::overlay::to_vec(p);
        low = low.min(p);
        high = high.max(p);
        count += 1;
    }
    if count < 2 {
        return f32::MAX;
    }
    let extent = (high - low).max(Vec2::ONE);
    (extent.x * extent.y / count as f32).sqrt()
}

/// A handle dot: a dark rim so it reads on light and dark surfaces, then
/// the fill.
fn handle(window: &mut Window, at: Point<Pixels>, diameter: f32, fill: gpui::Rgba, rim: f32) {
    dot(window, at, diameter + rim * 2., ink(0x000000, 0.55));
    dot(window, at, diameter, fill);
}

/// Paint what sits under the selection highlight: the cage wire and the
/// element dots (vertices in Vertex and Edge mode, face centers in Face
/// mode), selected ones in the accent.
pub(crate) fn paint_under(
    overlay: &ModelOverlay,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let Some(t) = overlay.colors else {
        return;
    };
    let projector = Projector { matrix, bounds };
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        let Some(cage) = &overlay.cage else {
            return;
        };
        let hidden: Vec<Vec<Point<Pixels>>> = cage
            .hidden
            .iter()
            .flat_map(|run| projector.polyline(run))
            .collect();
        stroke_runs(window, &hidden, 1., ink(t.text, 0.16));
        let runs: Vec<Vec<Point<Pixels>>> = cage
            .runs
            .iter()
            .flat_map(|run| projector.polyline(run))
            .collect();
        // Dark halo, then the wire: legible on light and dark surfaces.
        stroke_runs(
            window,
            &runs,
            3.,
            ink(0x000000, if t.dark { 0.45 } else { 0.16 }),
        );
        stroke_runs(
            window,
            &runs,
            1.25,
            ink(t.text, if t.dark { 0.9 } else { 0.75 }),
        );
        // Dots shrink, then drop out, as the mesh gets dense on screen:
        // handles a few pixels apart would read as a texture, not as
        // things to pick. Vertex mode keeps small dots, since vertices are
        // what it picks.
        let edge_mode = overlay.mode == Some(EditMode::Edge);
        let vertices: Vec<(u32, Point<Pixels>)> = cage
            .vertices
            .iter()
            .filter_map(|(i, p)| projector.point(*p).map(|at| (*i, at)))
            .collect();
        let spacing = screen_spacing(vertices.iter().map(|(_, at)| *at));
        let (size, alpha) = match (edge_mode, spacing) {
            (true, s) if s < 14. => (0., 0.),
            (true, _) => (4., 0.8),
            (false, s) if s < 10. => (3., 0.85),
            (false, _) => (6., 0.95),
        };
        if size > 0. {
            for (index, at) in vertices {
                if overlay.selected_vertices.contains(&index) {
                    handle(window, at, size + 1., ink(t.accent, 1.), 1.);
                } else {
                    handle(window, at, size, ink(t.text, alpha), 1.);
                }
            }
        }
        let faces: Vec<(usize, Point<Pixels>)> = cage
            .faces
            .iter()
            .filter_map(|(f, p)| projector.point(*p).map(|at| (*f, at)))
            .collect();
        if screen_spacing(faces.iter().map(|(_, at)| *at)) >= 18. {
            for (face, at) in faces {
                if overlay.selected_faces.contains(&face) {
                    handle(window, at, 5., ink(t.accent, 1.), 1.);
                } else {
                    handle(window, at, 4., ink(t.text, 0.8), 1.);
                }
            }
        }
    });
}

/// Paint the tool previews, the proportional radius and the pointer pill.
pub(crate) fn paint_over(
    overlay: &ModelOverlay,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(t) = overlay.colors else {
        return;
    };
    let projector = Projector { matrix, bounds };
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        // Seams and sharp edges sit over the selection highlight, as marks
        // on the mesh rather than part of the selection.
        let seams: Vec<Vec<Point<Pixels>>> = overlay
            .seams
            .iter()
            .flat_map(|[a, b]| projector.polyline(&[*a, *b]))
            .collect();
        stroke_runs(window, &seams, 2., ink(t.danger, 1.));
        let sharp: Vec<Vec<Point<Pixels>>> = overlay
            .sharp
            .iter()
            .flat_map(|[a, b]| projector.polyline(&[*a, *b]))
            .collect();
        stroke_runs(window, &sharp, 2., ink(t.axis[2], 0.9));
        // The UV editor's hovered face, outlined on the mesh with a light
        // wash so it reads over the checker.
        if let Some(ring) = &overlay.uv_hover {
            let fill: Vec<Point<Pixels>> =
                ring.iter().filter_map(|p| projector.point(*p)).collect();
            if fill.len() == ring.len() {
                crate::sketch::overlay::fill_polygons(window, &[fill], ink(t.text, 0.16));
            }
            let runs = projector.polyline(ring);
            stroke_runs(window, &runs, 3.5, ink(0x000000, 0.45));
            stroke_runs(window, &runs, 1.75, ink(t.text, 0.95));
        }
        // Loop cut: the ring it crosses, tinted; the hovered edge that picks
        // it; then the new loops, solid where they are in view and faint
        // behind the surface; red stubs where a loop stops. Previews draw
        // in the preview amber, never the selection's accent.
        let ring: Vec<Vec<Point<Pixels>>> = overlay
            .ring
            .iter()
            .flat_map(|[a, b]| projector.polyline(&[*a, *b]))
            .collect();
        stroke_runs(window, &ring, 3., ink(t.text, 0.22));
        if let Some([a, b]) = overlay.hovered {
            let hovered = projector.polyline(&[a, b]);
            stroke_runs(window, &hovered, 4.5, ink(0x000000, 0.5));
            stroke_runs(window, &hovered, 2.5, ink(t.text, 1.));
        }
        let hidden: Vec<Vec<Point<Pixels>>> = overlay
            .loops_hidden
            .iter()
            .flat_map(|run| projector.polyline(run))
            .collect();
        for run in &hidden {
            stroke_dashed(window, run, 1.25, ink(t.preview, 0.55), [4., 4.]);
        }
        let loops: Vec<Vec<Point<Pixels>>> = overlay
            .loops
            .iter()
            .flat_map(|run| projector.polyline(run))
            .collect();
        stroke_runs(window, &loops, 4.5, ink(0x000000, 0.5));
        stroke_runs(window, &loops, 2.5, ink(t.preview, 1.));
        for [a, b] in &overlay.stops {
            for run in projector.polyline(&[*a, *b]) {
                stroke_dashed(window, &run, 2., ink(t.danger, 1.), [4., 3.]);
            }
        }
        // Knife: placed segments solid, the next one dashed.
        if !overlay.knife.is_empty() {
            let runs = projector.polyline(&overlay.knife);
            stroke_runs(window, &runs, 1.5, ink(t.preview, 1.));
            if let (Some(last), Some(next)) = (overlay.knife.last(), overlay.knife_next) {
                for run in projector.polyline(&[*last, next]) {
                    stroke_dashed(window, &run, 1.5, ink(t.preview, 0.9), [5., 4.]);
                }
            }
            for p in overlay.knife.iter().filter_map(|p| projector.point(*p)) {
                window.paint_quad(
                    gpui::fill(
                        Bounds::new(p - point(px(3.5), px(3.5)), gpui::size(px(7.), px(7.))),
                        ink(t.surface, 1.),
                    )
                    .border_widths(px(1.5))
                    .border_color(gpui::Hsla::from(ink(t.preview, 1.))),
                );
            }
        }
        if let Some(next) = overlay.knife_next.and_then(|p| projector.point(p)) {
            // A 16 px crosshair at the snapped point.
            let arm = 8.;
            stroke_runs(
                window,
                &[
                    vec![next - point(px(arm), px(0.)), next + point(px(arm), px(0.))],
                    vec![next - point(px(0.), px(arm)), next + point(px(0.), px(arm))],
                ],
                1.5,
                ink(t.preview, 1.),
            );
        }
        if let Some((center, radius, text)) = &overlay.radius
            && let Some(c) = projector.point(*center)
        {
            let ring = circle(c, *radius);
            stroke_runs(window, std::slice::from_ref(&ring), 3., ink(0x000000, 0.25));
            stroke_dashed(window, &ring, 1.5, ink(t.text, 0.85), [6., 4.]);
            label(
                window,
                cx,
                text,
                c + point(px(0.), px(-radius - 14.)),
                ink(t.text, 1.),
                ink(t.raised, 0.95),
                Some(ink(t.border, 1.)),
                11.,
            );
        }
    });
    if let Some((pointer, text, warn)) = &overlay.pill {
        // Where on the hovered edge the ring is picked: a dot under the
        // pointer, so the pill reads as attached to that edge.
        if let Some([a, b]) = overlay.hovered
            && let (Some(a), Some(b)) = (projector.point(a), projector.point(b))
        {
            let (a, b) = (
                crate::sketch::overlay::to_vec(a),
                crate::sketch::overlay::to_vec(b),
            );
            let along =
                ((*pointer - a).dot(b - a) / (b - a).length_squared().max(1e-6)).clamp(0., 1.);
            let at = crate::sketch::overlay::to_point(a.lerp(b, along));
            handle(window, at, 7., ink(t.preview, 1.), 1.5);
        }
        // 16 px below and right of the pointer, on the raised surface.
        let width = 12. + text.chars().count() as f32 * 6.2;
        let center = point(px(pointer.x + 16. + width * 0.5), px(pointer.y + 26.));
        label(
            window,
            cx,
            text,
            center,
            ink(if *warn { t.warning } else { t.text }, 1.),
            ink(t.raised, 0.96),
            Some(ink(if *warn { t.warning } else { t.border }, 1.)),
            11.,
        );
    }
}
