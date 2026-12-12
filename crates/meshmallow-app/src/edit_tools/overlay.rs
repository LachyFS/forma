//! What the modelling tools draw over the viewport: the modifier cage, seams
//! and sharp edges, the loop cut and knife previews, the proportional
//! editing radius and the pointer pill with the tool's primary value.
use super::cage::CageWire;
use super::tool::{Phase, ToolKind};
use crate::app::Studio;
use crate::sketch::overlay::{Projector, ink, label, stroke_dashed, stroke_runs};
use crate::theme::Colors;
use glam::{Mat4, Vec2, Vec3};
use gpui::{App, Bounds, Pixels, Point, Window, point, px};
use std::rc::Rc;

/// Everything to paint, gathered while the view is borrowed.
#[derive(Default)]
pub(crate) struct ModelOverlay {
    pub colors: Option<Colors>,
    pub cage: Option<Rc<CageWire>>,
    pub seams: Vec<[Vec3; 2]>,
    pub sharp: Vec<[Vec3; 2]>,
    /// Loop cut preview lines and the stubs where a loop stops.
    pub loops: Vec<Vec<Vec3>>,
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
            overlay.cage = self.cage_wire();
            any |= overlay.cage.is_some();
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
            }
        }
        if let Some(tool) = self.model.tool.as_ref() {
            any = true;
            if let Some(preview) = &tool.preview
                && tool.phase == Phase::Hover
            {
                overlay.loops = preview.lines.clone();
                overlay.stops = preview.stops.clone();
            }
            if tool.kind == ToolKind::Knife {
                overlay.knife = tool.points.clone();
                overlay.knife_next = tool.next_point;
            }
            overlay.pill = self
                .pill_text()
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
    fn pill_text(&self) -> Option<(String, bool)> {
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

/// Paint what sits under the selection highlight: the cage wire.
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
        if let Some(cage) = &overlay.cage {
            let hidden: Vec<Vec<Point<Pixels>>> = cage
                .hidden
                .iter()
                .flat_map(|run| projector.polyline(run))
                .collect();
            stroke_runs(window, &hidden, 1., ink(t.text, 0.12));
            let runs: Vec<Vec<Point<Pixels>>> = cage
                .runs
                .iter()
                .flat_map(|run| projector.polyline(run))
                .collect();
            // Dark halo, then the wire: legible on light and dark surfaces.
            stroke_runs(
                window,
                &runs,
                2.5,
                ink(0x000000, if t.dark { 0.35 } else { 0.12 }),
            );
            stroke_runs(
                window,
                &runs,
                1.,
                ink(t.text, if t.dark { 0.8 } else { 0.7 }),
            );
            for p in cage.vertices.iter().filter_map(|p| projector.point(*p)) {
                window.paint_quad(gpui::fill(
                    Bounds::new(p - point(px(2.5), px(2.5)), gpui::size(px(5.), px(5.))),
                    ink(t.text, 0.9),
                ));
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
        // Loop cut: dashed accent loops; amber stubs where a loop stops.
        for line in &overlay.loops {
            for run in projector.polyline(line) {
                stroke_dashed(window, &run, 1.5, ink(t.accent, 1.), [6., 4.]);
            }
        }
        for [a, b] in &overlay.stops {
            for run in projector.polyline(&[*a, *b]) {
                stroke_dashed(window, &run, 2., ink(t.warning, 1.), [4., 3.]);
            }
        }
        // Knife: placed segments solid, the next one dashed.
        if !overlay.knife.is_empty() {
            let runs = projector.polyline(&overlay.knife);
            stroke_runs(window, &runs, 1.5, ink(t.accent, 1.));
            if let (Some(last), Some(next)) = (overlay.knife.last(), overlay.knife_next) {
                for run in projector.polyline(&[*last, next]) {
                    stroke_dashed(window, &run, 1.5, ink(t.accent, 0.9), [5., 4.]);
                }
            }
            for p in overlay.knife.iter().filter_map(|p| projector.point(*p)) {
                window.paint_quad(
                    gpui::fill(
                        Bounds::new(p - point(px(3.5), px(3.5)), gpui::size(px(7.), px(7.))),
                        ink(t.surface, 1.),
                    )
                    .border_widths(px(1.5))
                    .border_color(gpui::Hsla::from(ink(t.accent, 1.))),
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
                ink(t.accent, 1.),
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
