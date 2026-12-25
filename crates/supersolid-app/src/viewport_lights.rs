//! Light gizmos over the viewport. Every light draws a small glyph of its
//! type at its position (a rayed dot for a point, a rayed ring for a sun, a
//! lamp wedge for a spot, a panel for an area light) and an area light its
//! true outline. Only the selected light adds where it shines (a short aim
//! arrow, a spot's cone) and a name pill; in Rendered the unselected glyphs
//! step aside so the image stays clean. A selected light out of frame shows
//! as a pill at the viewport edge pointing to it, never as a stray line.
//! Glyphs are picked in screen space before surfaces, so clicking one
//! selects its light, which then moves and rotates with the usual tools.
use crate::theme::Colors;
use crate::viewport::project;
use glam::{Mat4, Vec2, Vec3};
use gpui::{
    App, Bounds, PathBuilder, Pixels, Point, Rgba, TextRun, Window, fill, point, px, rgb, size,
};
use std::collections::BTreeSet;
use supersolid_core::{AreaShape, Camera, LightKind, ObjectData, Scene};

/// Screen distance from a light's icon that still picks it.
pub(crate) const PICK_RADIUS: f32 = 12.;
/// Icon ring radius in pixels.
const ICON_RADIUS: f32 = 6.;
/// Gizmo lines scale with distance so they keep one size on screen: this
/// fraction of the camera depth is about 15% of the view height.
const SCREEN_LENGTH: f32 = 0.16;
/// Light-on-dark ink with a dark halo reads over any background.
const INK: u32 = 0xf4f4f2;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LightGlyph {
    pub id: u64,
    pub kind: LightKind,
    pub position: Vec3,
    /// World direction the light shines: its local -Y.
    pub direction: Vec3,
    /// Unit world axes across the beam (local X and Z), for the spot cone.
    pub across: [Vec3; 2],
    /// An area light's outline in world space, closed.
    pub outline: Vec<Vec3>,
    /// A spot light's full cone angle (radians) and blend.
    pub spot: Option<(f32, f32)>,
    /// The light's colour for display, 0xRRGGBB.
    pub color: u32,
    pub selected: bool,
    /// Name and power for the selected light's pill: "Key · 900 W".
    pub label: String,
}

/// Gizmos for every visible light in `scene`.
pub(crate) fn glyphs(scene: &Scene, selected: &BTreeSet<u64>) -> Vec<LightGlyph> {
    scene
        .objects
        .iter()
        .filter(|object| scene.is_effectively_visible(object.id))
        .filter_map(|object| {
            let ObjectData::Light { light } = &object.data else {
                return None;
            };
            let world = scene.world_transform(object.id)?;
            let direction = world
                .transform_vector3(Vec3::NEG_Y)
                .try_normalize()
                .unwrap_or(Vec3::NEG_Y);
            let across = [Vec3::X, Vec3::Z].map(|axis| {
                world
                    .transform_vector3(axis)
                    .try_normalize()
                    .unwrap_or(axis)
            });
            let outline = if light.kind == LightKind::Area {
                area_outline(light.shape, light.width, light.height)
                    .into_iter()
                    .map(|local| world.transform_point3(local))
                    .collect()
            } else {
                Vec::new()
            };
            Some(LightGlyph {
                id: object.id,
                kind: light.kind,
                position: world.transform_point3(Vec3::ZERO),
                direction,
                across,
                outline,
                spot: (light.kind == LightKind::Spot)
                    .then_some((light.spot_angle, light.spot_blend)),
                color: crate::ui::light_inspector::display_rgb(light),
                selected: selected.contains(&object.id),
                label: format!(
                    "{} · {}",
                    object.name,
                    supersolid_core::lighting::power_label(light)
                ),
            })
        })
        .collect()
}

/// An area light's outline in its local XZ plane, closed: a rectangle, or
/// an ellipse for a disk.
fn area_outline(shape: AreaShape, width: f32, height: f32) -> Vec<Vec3> {
    let (hx, hz) = (width * 0.5, height * 0.5);
    match shape {
        AreaShape::Rectangle => vec![
            Vec3::new(-hx, 0., -hz),
            Vec3::new(hx, 0., -hz),
            Vec3::new(hx, 0., hz),
            Vec3::new(-hx, 0., hz),
            Vec3::new(-hx, 0., -hz),
        ],
        _ => (0..=32)
            .map(|step| {
                let angle = step as f32 / 32. * std::f32::consts::TAU;
                Vec3::new(hx * angle.cos(), 0., hz * angle.sin())
            })
            .collect(),
    }
}

/// Camera-space depth of `point`, or the orthographic distance.
fn depth(camera: &Camera, view: Mat4, point: Vec3) -> f32 {
    if camera.orthographic {
        camera.distance
    } else {
        -view.transform_point3(point).z
    }
}

/// Whether a light's icon is drawn. Rendered keeps the picture clean: only
/// the selected light shows there.
fn drawn(glyph: &LightGlyph, rendered: bool) -> bool {
    glyph.selected || !rendered
}

/// The light whose icon is under `mouse`, nearest first. An icon that is not
/// drawn cannot be clicked, so it never takes a click from what is behind it.
pub(crate) fn pick(
    scene: &Scene,
    selected: &BTreeSet<u64>,
    rendered: bool,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    mouse: Vec2,
) -> Option<u64> {
    let screen = glyphs(scene, selected)
        .into_iter()
        .filter(|glyph| drawn(glyph, rendered))
        .filter_map(|glyph| {
            let selectable = scene
                .object(glyph.id)
                .is_some_and(|object| object.selectable);
            let at = project(glyph.position, matrix, bounds)?;
            selectable.then_some((glyph.id, Vec2::new(at.x.into(), at.y.into())))
        });
    nearest(screen, mouse, PICK_RADIUS)
}

fn nearest(points: impl Iterator<Item = (u64, Vec2)>, mouse: Vec2, radius: f32) -> Option<u64> {
    points
        .map(|(id, at)| (id, at.distance(mouse)))
        .filter(|(_, distance)| *distance <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id)
}

/// Where Frame selection looks for a light: its position, and a radius
/// that frames its outline or a small region around it.
pub(crate) fn frame(scene: &Scene, id: u64) -> Option<(Vec3, f32)> {
    let object = scene.object(id)?;
    let ObjectData::Light { light } = &object.data else {
        return None;
    };
    let center = scene.world_transform(id)?.transform_point3(Vec3::ZERO);
    let size = match light.kind {
        LightKind::Area => light.width.max(light.height) * 0.75,
        _ => light.radius * 4.,
    };
    Some((center, size.max(0.5)))
}

fn ink(color: u32, alpha: f32) -> Rgba {
    let mut ink = rgb(color);
    ink.a = alpha;
    ink
}

fn stroke(window: &mut Window, points: &[Point<Pixels>], color: Rgba, width: f32) {
    if points.len() < 2 {
        return;
    }
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(points[0]);
    for p in &points[1..] {
        path.line_to(*p);
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// A line with a dark halo beneath it, legible over light and dark renders.
fn haloed(window: &mut Window, points: &[Point<Pixels>], color: Rgba, width: f32) {
    stroke(window, points, ink(0x000000, 0.35), width + 1.5);
    stroke(window, points, color, width);
}

fn circle(center: Point<Pixels>, radius: f32, segments: usize) -> Vec<Point<Pixels>> {
    (0..=segments)
        .map(|step| {
            let angle = step as f32 / segments as f32 * std::f32::consts::TAU;
            center + point(px(radius * angle.cos()), px(radius * angle.sin()))
        })
        .collect()
}

fn disc(window: &mut Window, center: Point<Pixels>, radius: f32, color: Rgba) {
    let ring = circle(center, radius, 16);
    let mut path = PathBuilder::fill();
    path.move_to(ring[0]);
    for p in &ring[1..] {
        path.line_to(*p);
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// A closed polygon outline through `points`.
fn polygon(points: &[Point<Pixels>]) -> Vec<Point<Pixels>> {
    let mut closed = points.to_vec();
    if let Some(first) = points.first() {
        closed.push(*first);
    }
    closed
}

fn fill_polygon(window: &mut Window, points: &[Point<Pixels>], color: Rgba) {
    if points.len() < 3 {
        return;
    }
    let mut path = PathBuilder::fill();
    path.move_to(points[0]);
    for p in &points[1..] {
        path.line_to(*p);
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn to_vec(p: Point<Pixels>) -> Vec2 {
    Vec2::new(p.x.into(), p.y.into())
}

fn to_point(v: Vec2) -> Point<Pixels> {
    point(px(v.x), px(v.y))
}

/// The glyph of one light type at `at`, in screen space: a point is a
/// bright dot with four short rays, a sun a ring with eight, a spot a lamp
/// wedge opening along `aim`, an area light a small panel. Each carries a
/// dot of the light's own colour.
fn type_glyph(
    window: &mut Window,
    glyph: &LightGlyph,
    at: Point<Pixels>,
    aim: Vec2,
    color: Rgba,
    weight: f32,
) {
    let halo = ink(0x000000, 0.4);
    let c = to_vec(at);
    match glyph.kind {
        LightKind::Sun => {
            stroke(window, &circle(at, ICON_RADIUS, 20), halo, weight + 2.);
            stroke(window, &circle(at, ICON_RADIUS, 20), color, weight);
            for ray in 0..8 {
                let angle = ray as f32 / 8. * std::f32::consts::TAU;
                let d = Vec2::new(angle.cos(), angle.sin());
                haloed(
                    window,
                    &[
                        to_point(c + d * (ICON_RADIUS + 2.5)),
                        to_point(c + d * (ICON_RADIUS + 5.)),
                    ],
                    color,
                    1.,
                );
            }
        }
        LightKind::Spot => {
            // A trapezoid lamp head opening toward where the spot aims.
            let along = if aim.length() > 0.1 {
                aim.normalize()
            } else {
                Vec2::Y
            };
            let side = along.perp();
            let back = c - along * 5.;
            let front = c + along * 6.;
            let head = [
                to_point(back - side * 3.),
                to_point(back + side * 3.),
                to_point(front + side * 7.),
                to_point(front - side * 7.),
            ];
            stroke(window, &polygon(&head), halo, weight + 2.);
            fill_polygon(window, &head, ink(0x000000, 0.25));
            stroke(window, &polygon(&head), color, weight);
        }
        LightKind::Area => {
            let half = ICON_RADIUS;
            let panel = [
                to_point(c + Vec2::new(-half, -half * 0.7)),
                to_point(c + Vec2::new(half, -half * 0.7)),
                to_point(c + Vec2::new(half, half * 0.7)),
                to_point(c + Vec2::new(-half, half * 0.7)),
            ];
            stroke(window, &polygon(&panel), halo, weight + 2.);
            fill_polygon(window, &panel, ink(0x000000, 0.25));
            stroke(window, &polygon(&panel), color, weight);
        }
        _ => {
            stroke(window, &circle(at, ICON_RADIUS - 1., 20), halo, weight + 2.);
            stroke(window, &circle(at, ICON_RADIUS - 1., 20), color, weight);
            for ray in 0..4 {
                let angle = (ray as f32 + 0.5) / 4. * std::f32::consts::TAU;
                let d = Vec2::new(angle.cos(), angle.sin());
                haloed(
                    window,
                    &[
                        to_point(c + d * (ICON_RADIUS + 1.5)),
                        to_point(c + d * (ICON_RADIUS + 4.5)),
                    ],
                    color,
                    1.,
                );
            }
        }
    }
    disc(window, at, 2.75, ink(0x000000, 0.4));
    disc(window, at, 2.25, rgb(glyph.color));
}

/// An arrow from `from` to `to` with a small head, haloed.
fn arrow(window: &mut Window, from: Vec2, to: Vec2, color: Rgba) {
    let span = to - from;
    if span.length() < 6. {
        return;
    }
    let along = span.normalize();
    let side = along.perp();
    haloed(window, &[to_point(from), to_point(to)], color, 1.25);
    let head = [
        to_point(to),
        to_point(to - along * 7. + side * 3.5),
        to_point(to - along * 7. - side * 3.5),
    ];
    stroke(window, &polygon(&head), ink(0x000000, 0.4), 2.);
    fill_polygon(window, &head, color);
}

/// A small dark pill with `text`, its left edge at `origin`. Returns its
/// bounds.
fn pill(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: Point<Pixels>,
    ink_color: u32,
) -> Bounds<Pixels> {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: rgb(ink_color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text.to_owned().into(), px(11.), &[run], None);
    let bounds = Bounds::new(origin, size(line.width + px(12.), px(20.)));
    window.paint_quad(
        fill(bounds, gpui::rgba(0x151618e6))
            .corner_radii(px(5.))
            .border_widths(px(1.))
            .border_color(gpui::rgba(0xffffff1f)),
    );
    let _ = line.paint(
        origin + point(px(6.), px(2.)),
        px(16.),
        gpui::TextAlign::Left,
        None,
        window,
        cx,
    );
    bounds
}

/// Where a selected light outside the frame is pointed to from: the edge of
/// `bounds` (inset by `margin`) along the ray from the centre toward
/// `target`, or `None` when the light is in frame.
fn edge_anchor(target: Vec2, bounds: Bounds<Pixels>, margin: f32) -> Option<(Vec2, Vec2)> {
    let min = to_vec(bounds.origin) + Vec2::splat(margin);
    let max = to_vec(bounds.bottom_right()) - Vec2::splat(margin);
    if target.cmpge(min).all() && target.cmple(max).all() {
        return None;
    }
    let center = (min + max) * 0.5;
    let half = (max - min) * 0.5;
    let toward = target - center;
    if toward.length() < 1e-3 || half.min_element() <= 0. {
        return None;
    }
    let scale = (toward.x.abs() / half.x).max(toward.y.abs() / half.y);
    Some((center + toward / scale, toward.normalize()))
}

/// Paint every light gizmo. The selected light draws in the accent with
/// its aim and name; in Rendered only the selected light shows at all.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint(
    glyphs: &[LightGlyph],
    camera: &Camera,
    view: Mat4,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    t: Colors,
    rendered: bool,
    window: &mut Window,
    cx: &mut App,
) {
    for glyph in glyphs {
        if !drawn(glyph, rendered) {
            continue;
        }
        let projected = |points: &[Vec3]| -> Option<Vec<Point<Pixels>>> {
            points.iter().map(|p| project(*p, matrix, bounds)).collect()
        };
        let color = if glyph.selected {
            ink(t.accent, 1.)
        } else {
            ink(INK, 0.85)
        };
        // The area's true size and shape, quiet unless selected.
        if !glyph.outline.is_empty()
            && let Some(outline) = projected(&glyph.outline)
        {
            if glyph.selected {
                haloed(window, &outline, color, 1.5);
            } else {
                stroke(window, &outline, ink(INK, 0.4), 1.);
            }
        }
        let Some(at) = project(glyph.position, matrix, bounds) else {
            continue;
        };
        let c = to_vec(at);
        if glyph.selected
            && let Some((anchor, toward)) = edge_anchor(c, bounds, 24.)
        {
            // Rendered keeps the frame clean: an out-of-frame light says so
            // in the outliner and inspector only.
            if rendered {
                continue;
            }
            // Out of frame: a pill at the edge, its arrow toward the light.
            let tip = anchor + toward * 10.;
            arrow(window, anchor - toward * 6., tip, color);
            let label = format!("{} out of view", glyph.label);
            let width = 12. + label.len() as f32 * 6.2;
            // Clear of the tool rail and the top bars.
            let left = to_vec(bounds.origin).x + 64.;
            let right = to_vec(bounds.bottom_right()).x - width - 8.;
            let top = to_vec(bounds.origin).y + 60.;
            let bottom = to_vec(bounds.bottom_right()).y - 28.;
            let origin = Vec2::new(
                (anchor.x - width * 0.5 - toward.x * (width * 0.5 + 14.))
                    .clamp(left, right.max(left)),
                (anchor.y - 10. - toward.y * 22.).clamp(top, bottom.max(top)),
            );
            pill(window, cx, &label, to_point(origin), t.accent_text);
            continue;
        }
        let length = depth(camera, view, glyph.position).max(0.001) * SCREEN_LENGTH;
        let aim = project(glyph.position + glyph.direction * length, matrix, bounds)
            .map(|end| to_vec(end) - c)
            .unwrap_or(Vec2::Y);
        if glyph.selected && !rendered {
            if let Some((angle, blend)) = glyph.spot {
                let reach = length * 1.25;
                let center = glyph.position + glyph.direction * reach;
                let ring = |radius: f32| -> Vec<Vec3> {
                    (0..=32)
                        .map(|step| {
                            let a = step as f32 / 32. * std::f32::consts::TAU;
                            center
                                + (glyph.across[0] * a.cos() + glyph.across[1] * a.sin()) * radius
                        })
                        .collect()
                };
                let radius = reach * (angle * 0.5).tan();
                if let Some(rim) = projected(&ring(radius)) {
                    haloed(window, &rim, color, 1.);
                    for quarter in [0, 8, 16, 24] {
                        haloed(window, &[at, rim[quarter]], ink(INK, 0.5), 1.);
                    }
                }
                if blend > 0.01
                    && let Some(inner) = projected(&ring(radius * (1. - blend)))
                {
                    stroke(window, &inner, ink(INK, 0.45), 1.);
                }
            }
            // Where it shines: a short arrow from the glyph, the same length
            // on screen at any distance. A point light shines everywhere.
            if glyph.kind != LightKind::Point && aim.length() > ICON_RADIUS + 8. {
                let along = aim.normalize();
                arrow(window, c + along * (ICON_RADIUS + 4.), c + aim, color);
            }
        }
        type_glyph(
            window,
            glyph,
            at,
            aim,
            color,
            if glyph.selected { 1.75 } else { 1.25 },
        );
        if glyph.selected {
            pill(
                window,
                cx,
                &glyph.label,
                at + point(px(ICON_RADIUS + 10.), px(-10.)),
                t.text,
            );
        }
    }
}

#[cfg(not(target_family = "wasm"))]
/// UI capture states for lights: the startup key light selected, a new spot
/// light, and a three-point rig around the hero part.
pub(crate) fn capture_scenarios() -> Vec<crate::capture::Scenario> {
    use crate::app::{Command, Studio};
    use crate::capture::{Scenario, select_hero, select_named};
    use crate::ui::light_inspector::{add_command, rig_command};
    fn undo(s: &mut Studio, w: &mut Window, cx: &mut gpui::Context<Studio>) {
        s.execute(Command::Undo, w, cx);
        select_hero(s, cx);
    }
    vec![
        Scenario {
            name: "lights-key",
            enter: |s, _, cx| {
                select_named(s, supersolid_core::studio::KEY_LIGHT);
                s.set_inspector_tab(crate::ui::InspectorTab::Object, cx);
                s.invalidate(false, cx);
            },
            leave: |s, _, cx| select_hero(s, cx),
        },
        Scenario {
            name: "lights-spot",
            enter: |s, w, cx| {
                select_hero(s, cx);
                s.execute(add_command(LightKind::Spot), w, cx);
            },
            leave: undo,
        },
        Scenario {
            name: "lights-rig",
            enter: |s, w, cx| {
                select_hero(s, cx);
                s.execute(rig_command(), w, cx);
            },
            leave: undo,
        },
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_light_out_of_frame_is_pointed_to_from_the_edge() {
        use gpui::{Bounds, point, px, size};
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
        // In frame: no edge pill.
        assert_eq!(
            super::edge_anchor(glam::Vec2::new(400., 300.), bounds, 24.),
            None
        );
        // Far above the frame: the pill sits on the top edge, pointing up.
        let (anchor, toward) =
            super::edge_anchor(glam::Vec2::new(400., -900.), bounds, 24.).unwrap();
        assert!((anchor.y - 24.).abs() < 1e-3 && (anchor.x - 400.).abs() < 1e-3);
        assert!(toward.y < -0.99);
    }

    use super::{frame, glyphs, nearest, pick};
    use glam::{Mat4, Vec2, Vec3};
    use gpui::{Bounds, point, px, size};
    use std::collections::BTreeSet;
    use supersolid_core::{AreaShape, Light, LightKind, Scene};

    fn view(scene: &Scene) -> (Mat4, Bounds<gpui::Pixels>) {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
        let camera = scene.camera;
        (
            camera.projection_matrix(800. / 600.) * camera.view_matrix(),
            bounds,
        )
    }

    #[test]
    fn area_outlines_follow_the_light_size_shape_and_transform() {
        let mut scene = Scene::default();
        let id = scene
            .add_light(
                "Panel",
                Light {
                    kind: LightKind::Area,
                    width: 2.,
                    height: 1.,
                    ..Light::default()
                },
            )
            .unwrap();
        scene.object_mut(id).unwrap().transform.translation = Vec3::new(0., 3., 0.);
        let glyph = glyphs(&scene, &BTreeSet::from([id]))
            .into_iter()
            .find(|glyph| glyph.id == id)
            .unwrap();
        assert!(glyph.selected);
        assert_eq!(glyph.position, Vec3::new(0., 3., 0.));
        assert_eq!(glyph.direction, Vec3::NEG_Y);
        assert_eq!(glyph.outline.len(), 5);
        assert_eq!(glyph.outline[0], Vec3::new(-1., 3., -0.5));
        assert_eq!(glyph.outline[2], Vec3::new(1., 3., 0.5));
        if let supersolid_core::ObjectData::Light { light } =
            &mut scene.object_mut(id).unwrap().data
        {
            light.shape = AreaShape::Disk;
        }
        let disk = glyphs(&scene, &BTreeSet::new());
        let disk = disk.iter().find(|glyph| glyph.id == id).unwrap();
        assert_eq!(disk.outline.len(), 33);
        assert!(disk.outline.iter().all(|p| {
            let local = *p - Vec3::new(0., 3., 0.);
            ((local.x / 1.).powi(2) + (local.z / 0.5).powi(2) - 1.).abs() < 1e-4
        }));
    }

    #[test]
    fn clicking_near_a_light_icon_picks_it_and_hidden_lights_are_skipped() {
        let mut scene = Scene::default();
        scene.objects.clear();
        let id = scene.add_light("Lamp", Light::default()).unwrap();
        scene.object_mut(id).unwrap().transform.translation = Vec3::new(0.5, 1., 0.);
        let (matrix, bounds) = view(&scene);
        let at = crate::viewport::project(Vec3::new(0.5, 1., 0.), matrix, bounds).unwrap();
        let at = Vec2::new(at.x.into(), at.y.into());
        let none = BTreeSet::new();
        let pick = |scene: &Scene, at| pick(scene, &none, false, matrix, bounds, at);
        assert_eq!(pick(&scene, at + Vec2::new(6., -5.)), Some(id));
        assert_eq!(pick(&scene, at + Vec2::new(30., 0.)), None);
        scene.object_mut(id).unwrap().visible = false;
        assert_eq!(pick(&scene, at), None);
        scene.object_mut(id).unwrap().visible = true;
        scene.object_mut(id).unwrap().selectable = false;
        assert_eq!(pick(&scene, at), None);
    }

    /// Rendered draws only the selected light, so only that one can be hit.
    #[test]
    fn a_light_whose_icon_rendered_hides_takes_no_clicks() {
        let mut scene = Scene::default();
        scene.objects.clear();
        let id = scene.add_light("Lamp", Light::default()).unwrap();
        let (matrix, bounds) = view(&scene);
        let at = crate::viewport::project(Vec3::ZERO, matrix, bounds).unwrap();
        let at = Vec2::new(at.x.into(), at.y.into());
        let pick = |selected: &BTreeSet<u64>, rendered| {
            pick(&scene, selected, rendered, matrix, bounds, at)
        };
        assert_eq!(pick(&BTreeSet::new(), true), None);
        assert_eq!(pick(&BTreeSet::new(), false), Some(id));
        assert_eq!(pick(&BTreeSet::from([id]), true), Some(id));
    }

    #[test]
    fn the_nearest_icon_wins_within_the_pick_radius() {
        let points = [(1, Vec2::new(10., 10.)), (2, Vec2::new(16., 10.))];
        assert_eq!(
            nearest(points.into_iter(), Vec2::new(14., 10.), 12.),
            Some(2)
        );
        assert_eq!(
            nearest(points.into_iter(), Vec2::new(11., 10.), 12.),
            Some(1)
        );
        assert_eq!(nearest(points.into_iter(), Vec2::new(40., 10.), 12.), None);
    }

    #[test]
    fn lights_frame_around_their_position() {
        let mut scene = Scene::default();
        let id = scene.add_light("Lamp", Light::default()).unwrap();
        scene.object_mut(id).unwrap().transform.translation = Vec3::new(1., 2., 3.);
        let (center, radius) = frame(&scene, id).unwrap();
        assert_eq!(center, Vec3::new(1., 2., 3.));
        assert!(radius >= 0.5);
    }
}
