//! Light gizmos over the viewport: a small icon at each light, a line along
//! the direction it shines, an area light's outline and a spot light's cone.
//! Icons are picked in screen space before surfaces, so clicking one selects
//! its light, which then moves and rotates with the usual transform tools.
use crate::theme::Colors;
use crate::viewport::project;
use glam::{Mat4, Vec2, Vec3};
use gpui::{Bounds, PathBuilder, Pixels, Point, Rgba, Window, point, px, rgb};
use meshmallow_core::{AreaShape, Camera, LightKind, ObjectData, Scene};
use std::collections::BTreeSet;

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
/// How far an area or spot light's direction line runs: down to the ground
/// plane it points at, as Blender draws it, so the aim reads even when the
/// light itself is out of frame. `None` when it points level or up.
fn aim_reach(position: Vec3, direction: Vec3) -> Option<f32> {
    if position.y <= 0. || direction.y > -0.05 {
        return None;
    }
    Some((position.y / -direction.y).min(100.))
}

fn depth(camera: &Camera, view: Mat4, point: Vec3) -> f32 {
    if camera.orthographic {
        camera.distance
    } else {
        -view.transform_point3(point).z
    }
}

/// The light whose icon is under `mouse`, nearest first.
pub(crate) fn pick(
    scene: &Scene,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    mouse: Vec2,
) -> Option<u64> {
    let screen = glyphs(scene, &BTreeSet::new())
        .into_iter()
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

/// Where Frame selected looks for a light: its position, and a radius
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

/// Paint every light gizmo. Selected lights draw in the accent.
pub(crate) fn paint(
    glyphs: &[LightGlyph],
    camera: &Camera,
    view: Mat4,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    t: Colors,
    window: &mut Window,
) {
    for glyph in glyphs {
        let Some(at) = project(glyph.position, matrix, bounds) else {
            continue;
        };
        let length = depth(camera, view, glyph.position).max(0.001) * SCREEN_LENGTH;
        let color = if glyph.selected {
            ink(t.accent, 1.)
        } else {
            ink(INK, 0.9)
        };
        let projected = |points: &[Vec3]| -> Option<Vec<Point<Pixels>>> {
            points.iter().map(|p| project(*p, matrix, bounds)).collect()
        };
        if !glyph.outline.is_empty()
            && let Some(outline) = projected(&glyph.outline)
        {
            haloed(window, &outline, color, 1.25);
        }
        if let Some((angle, blend)) = glyph.spot {
            let reach = length * 1.25;
            let center = glyph.position + glyph.direction * reach;
            let ring = |radius: f32| -> Vec<Vec3> {
                (0..=32)
                    .map(|step| {
                        let a = step as f32 / 32. * std::f32::consts::TAU;
                        center + (glyph.across[0] * a.cos() + glyph.across[1] * a.sin()) * radius
                    })
                    .collect()
            };
            let radius = reach * (angle * 0.5).tan();
            if let Some(rim) = projected(&ring(radius)) {
                haloed(window, &rim, color, 1.);
                for quarter in [0, 8, 16, 24] {
                    haloed(window, &[at, rim[quarter]], ink(INK, 0.55), 1.);
                }
            }
            if blend > 0.01
                && let Some(inner) = projected(&ring(radius * (1. - blend)))
            {
                stroke(window, &inner, ink(INK, 0.45), 1.);
            }
        }
        if glyph.kind != LightKind::Point {
            let reach = if glyph.kind == LightKind::Sun {
                length * 1.6
            } else {
                aim_reach(glyph.position, glyph.direction).unwrap_or(length)
            };
            if let Some(end) = project(glyph.position + glyph.direction * reach, matrix, bounds) {
                // Start at the ring, so the line never crosses the icon.
                let a = Vec2::new(at.x.into(), at.y.into());
                let b = Vec2::new(end.x.into(), end.y.into());
                let span = b - a;
                if span.length() > ICON_RADIUS + 2. {
                    let start = a + span.normalize() * (ICON_RADIUS + 1.5);
                    haloed(window, &[point(px(start.x), px(start.y)), end], color, 1.);
                }
            }
        }
        // The icon: a ring around a dot of the light's colour; a sun adds
        // short rays.
        stroke(
            window,
            &circle(at, ICON_RADIUS, 20),
            ink(0x000000, 0.35),
            3.,
        );
        stroke(
            window,
            &circle(at, ICON_RADIUS, 20),
            color,
            if glyph.selected { 1.75 } else { 1.25 },
        );
        if glyph.kind == LightKind::Sun {
            for ray in 0..8 {
                let angle = ray as f32 / 8. * std::f32::consts::TAU;
                let direction = point(px(angle.cos()), px(angle.sin()));
                let inner = at + direction * (ICON_RADIUS + 2.5);
                let outer = at + direction * (ICON_RADIUS + 5.5);
                haloed(window, &[inner, outer], color, 1.);
            }
        }
        disc(window, at, 2.75, ink(0x000000, 0.35));
        disc(window, at, 2.25, rgb(glyph.color));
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
                select_named(s, meshmallow_core::studio::KEY_LIGHT);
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
    fn aimed_lines_reach_the_ground_they_point_at() {
        use glam::Vec3;
        let reach = super::aim_reach(Vec3::new(3., 6., 4.), Vec3::new(0., -1., 0.));
        assert_eq!(reach, Some(6.));
        assert_eq!(super::aim_reach(Vec3::new(0., 2., 0.), Vec3::X), None);
        assert_eq!(super::aim_reach(Vec3::new(0., -1., 0.), Vec3::NEG_Y), None);
    }

    use super::{frame, glyphs, nearest, pick};
    use glam::{Mat4, Vec2, Vec3};
    use gpui::{Bounds, point, px, size};
    use meshmallow_core::{AreaShape, Light, LightKind, Scene};
    use std::collections::BTreeSet;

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
        if let meshmallow_core::ObjectData::Light { light } =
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
        assert_eq!(
            pick(&scene, matrix, bounds, at + Vec2::new(6., -5.)),
            Some(id)
        );
        assert_eq!(pick(&scene, matrix, bounds, at + Vec2::new(30., 0.)), None);
        scene.object_mut(id).unwrap().visible = false;
        assert_eq!(pick(&scene, matrix, bounds, at), None);
        scene.object_mut(id).unwrap().visible = true;
        scene.object_mut(id).unwrap().selectable = false;
        assert_eq!(pick(&scene, matrix, bounds, at), None);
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
