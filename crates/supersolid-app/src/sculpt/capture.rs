//! `--ui-capture` states for Sculpt mode (docs/design/SHOTS-UI.md, U7): a
//! head roughed out from a sphere with real brush strokes and a mask, and
//! the brush cursor over it.
use super::SculptCommand;
use crate::app::{Command, Studio};
use crate::capture::{Scenario, select_hero};
use gpui::{Context, Window};
use std::cell::RefCell;
use supersolid_core::sculpt::{Brush, BrushFalloff, Dab};
use supersolid_core::{Camera, Primitive, Scene, Vec3, VoxelRemeshOptions};

thread_local! {
    static SAVED: RefCell<Option<Scene>> = const { RefCell::new(None) };
}

/// One brush stroke along `path`, given as directions from the head's
/// centre: each point lands on the surface that way, seen from outside.
struct Pass {
    brush: Brush,
    path: &'static [[f32; 3]],
    radius: f32,
    strength: f32,
    subtract: bool,
}

const fn pass(brush: Brush, path: &'static [[f32; 3]], radius: f32, strength: f32) -> Pass {
    Pass {
        brush,
        path,
        radius,
        strength,
        subtract: false,
    }
}

const fn carve(brush: Brush, path: &'static [[f32; 3]], radius: f32, strength: f32) -> Pass {
    Pass {
        brush,
        path,
        radius,
        strength,
        subtract: true,
    }
}

/// A face roughed out the way a sculptor blocks one in: jaw and brow
/// first, then sockets, nose, cheeks, mouth and ears. X symmetry mirrors
/// every stroke. The face looks down +Z.
const HEAD: &[Pass] = &[
    // Jaw and chin, then a narrower lower face.
    pass(
        Brush::Draw,
        &[[0.0, -0.62, 0.78], [0.18, -0.66, 0.7]],
        0.36,
        0.45,
    ),
    pass(Brush::Draw, &[[0.0, -0.7, 0.72]], 0.22, 0.35),
    pass(
        Brush::Flatten,
        &[[0.62, -0.42, 0.45], [0.7, -0.2, 0.4]],
        0.32,
        0.7,
    ),
    // The back of the skull, rounder and fuller.
    pass(
        Brush::Inflate,
        &[[0.0, 0.45, -0.85], [0.45, 0.4, -0.75]],
        0.5,
        0.5,
    ),
    // A flatter face plane, then the brow ridge.
    pass(
        Brush::Flatten,
        &[[0.0, 0.1, 1.0], [0.0, -0.3, 1.0]],
        0.42,
        0.35,
    ),
    pass(
        Brush::ClayStrips,
        &[[0.0, 0.3, 1.0], [0.22, 0.31, 0.96], [0.46, 0.27, 0.84]],
        0.16,
        0.4,
    ),
    pass(
        Brush::Smooth,
        &[[0.0, 0.3, 1.0], [0.46, 0.27, 0.84]],
        0.16,
        0.5,
    ),
    // Eye sockets, then the eyeballs inside them.
    carve(
        Brush::Draw,
        &[[0.2, 0.12, 0.97], [0.42, 0.12, 0.9]],
        0.16,
        0.9,
    ),
    carve(Brush::Draw, &[[0.3, 0.11, 0.95]], 0.13, 0.8),
    pass(Brush::Inflate, &[[0.3, 0.1, 0.95]], 0.08, 1.0),
    pass(Brush::Draw, &[[0.3, 0.1, 0.95]], 0.07, 0.7),
    // Nose: bridge to tip, with a rounded tip and nostril wings.
    pass(
        Brush::Draw,
        &[[0.0, 0.2, 1.0], [0.0, 0.02, 1.0], [0.0, -0.17, 1.0]],
        0.1,
        0.75,
    ),
    pass(
        Brush::Draw,
        &[[0.0, 0.04, 1.0], [0.0, -0.17, 1.0]],
        0.1,
        0.6,
    ),
    pass(
        Brush::Pinch,
        &[[0.0, 0.16, 1.0], [0.0, -0.06, 1.0]],
        0.12,
        0.25,
    ),
    pass(Brush::Draw, &[[0.0, -0.17, 1.0]], 0.08, 0.7),
    pass(Brush::Inflate, &[[0.065, -0.2, 0.99]], 0.06, 0.8),
    carve(Brush::Draw, &[[0.05, -0.235, 0.99]], 0.035, 0.8),
    // Cheekbones and the folds beside the mouth.
    pass(
        Brush::Inflate,
        &[[0.38, -0.06, 0.88], [0.56, -0.02, 0.74]],
        0.22,
        0.35,
    ),
    carve(
        Brush::Crease,
        &[[0.14, -0.22, 0.98], [0.21, -0.36, 0.94]],
        0.06,
        0.4,
    ),
    // Lips, parted by a crease.
    pass(
        Brush::Draw,
        &[[0.0, -0.37, 0.98], [0.17, -0.38, 0.93]],
        0.08,
        0.8,
    ),
    pass(
        Brush::Draw,
        &[[0.0, -0.47, 0.96], [0.13, -0.47, 0.92]],
        0.08,
        0.7,
    ),
    carve(
        Brush::Crease,
        &[[0.0, -0.42, 0.98], [0.21, -0.41, 0.92]],
        0.06,
        0.9,
    ),
    // Ears.
    pass(
        Brush::Draw,
        &[
            [0.98, 0.16, -0.12],
            [0.98, 0.02, -0.1],
            [0.98, -0.14, -0.05],
        ],
        0.13,
        1.0,
    ),
    pass(
        Brush::Draw,
        &[[0.98, 0.12, -0.12], [0.98, -0.1, -0.06]],
        0.1,
        0.9,
    ),
    pass(
        Brush::Pinch,
        &[[0.98, 0.14, -0.1], [0.98, -0.12, -0.06]],
        0.12,
        0.7,
    ),
    carve(Brush::Draw, &[[0.99, 0.02, -0.06]], 0.05, 0.8),
    // Settle the strokes into each other.
    pass(
        Brush::Smooth,
        &[[0.3, 0.26, 0.92], [0.48, 0.02, 0.84], [0.24, -0.3, 0.92]],
        0.2,
        0.3,
    ),
];

/// A protected cap over the scalp, from the hairline back, so work on the
/// face cannot spill onto it.
const MASK: &[Pass] = &[
    pass(
        Brush::Mask,
        &[[0.0, 0.66, 0.75], [0.0, 1.0, 0.0], [0.0, 0.6, -0.8]],
        0.4,
        1.0,
    ),
    pass(
        Brush::Mask,
        &[[0.45, 0.78, 0.42], [0.72, 0.68, -0.1], [0.5, 0.55, -0.66]],
        0.38,
        1.0,
    ),
];

/// Replace the scene with a head-sized, densely remeshed oval and open
/// Sculpt mode on it.
fn head_scene(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) -> Option<u64> {
    SAVED.with(|saved| *saved.borrow_mut() = Some(s.scene.clone()));
    let ids: Vec<u64> = s.scene.objects.iter().map(|o| o.id).collect();
    s.select_objects(Default::default(), None);
    for id in ids {
        s.scene.remove(id);
    }
    let id = s.scene.add(Primitive::Sphere);
    if let Some(object) = s.scene.object_mut(id) {
        object.name = "Head".into();
    }
    let mesh = s.scene.object_mesh_mut(id)?;
    let shape = Vec3::new(0.8, 1.0, 0.9);
    for p in &mut mesh.positions {
        *p *= shape;
    }
    let mut dense = mesh
        .remeshed_voxel(&VoxelRemeshOptions {
            voxel_size: 0.011,
            ..VoxelRemeshOptions::default()
        })
        .ok()?;
    // The primitive's flat facets survive a remesh: put every vertex back
    // on the smooth oval they approximate.
    for p in &mut dense.positions {
        *p = (*p / shape).normalize_or_zero() * shape;
    }
    *mesh = dense;
    s.scene.camera = Camera {
        target: Vec3::new(0.0, 0.05, 0.0),
        yaw: 0.48,
        pitch: 0.26,
        distance: 4.6,
        ..Camera::default()
    };
    s.select_objects([id].into_iter().collect(), Some(id));
    s.history = Default::default();
    s.invalidate(true, cx);
    s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
    s.is_sculpting().then_some(id)
}

/// Apply `passes` through the session, one undo step each, as strokes from
/// the pointer would.
fn sculpt(s: &mut Studio, passes: &[Pass], cx: &mut Context<Studio>) {
    for pass in passes {
        let mut settings = s.sculpt.settings(pass.brush);
        settings.strength = pass.strength;
        settings.subtract = pass.subtract;
        if pass.brush == Brush::Pinch {
            settings.falloff = BrushFalloff::Smooth;
        }
        let Some(session) = s.sculpt.session.as_mut() else {
            return;
        };
        let points: Vec<Vec3> = pass
            .path
            .iter()
            .map(|p| Vec3::from_array(*p).normalize())
            .collect();
        let mut previous: Option<Vec3> = None;
        let mut dab_at = |direction: Vec3| {
            let Some(hit) = session.mesh.raycast(direction * 4.0, -direction) else {
                return;
            };
            let mut dab = Dab::new(hit.position, pass.radius, hit.normal, direction);
            if let Some(last) = previous {
                dab.tangent = (hit.position - last).normalize_or_zero();
            }
            previous = Some(hit.position);
            session.mesh.apply_dab(&settings, &dab);
        };
        let step = settings.spacing * pass.radius;
        dab_at(points[0]);
        for pair in points.windows(2) {
            let count = ((pair[1] - pair[0]).length() / step).ceil().max(1.0) as usize;
            for i in 1..=count {
                dab_at(pair[0].lerp(pair[1], i as f32 / count as f32).normalize());
            }
        }
        if points.len() == 1 {
            // A dot: a few dabs in place, as a held click would leave.
            for _ in 0..6 {
                dab_at(points[0]);
            }
        }
        s.finish_sculpt_stroke(cx);
    }
}

/// Hover the brush over the surface point seen from the head's centre
/// along `direction`, as the pointer would.
fn hover(s: &mut Studio, direction: Vec3) {
    let point = s.sculpt.session.as_ref().and_then(|session| {
        let direction = direction.normalize();
        let hit = session.mesh.raycast(direction * 4.0, -direction)?;
        Some(session.transform.transform_point3(hit.position))
    });
    if let Some(screen) = point.and_then(|p| s.world_to_screen(p)) {
        s.last_mouse = screen;
        s.update_sculpt_hover(screen, gpui::Modifiers::default());
    }
}

fn u7(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    if head_scene(s, w, cx).is_none() {
        return;
    }
    sculpt(s, HEAD, cx);
    sculpt(s, MASK, cx);
    s.execute(
        Command::Sculpt(SculptCommand::Brush(Brush::ClayStrips)),
        w,
        cx,
    );
    s.sculpt.radius_px = 54.0;
    // Mid stroke on the cheekbone, below the protected scalp.
    hover(s, Vec3::new(0.5, -0.02, 0.8));
    s.status.clear();
    cx.notify();
}

fn brush_cursor(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    if head_scene(s, w, cx).is_none() {
        return;
    }
    sculpt(s, HEAD, cx);
    s.execute(Command::Sculpt(SculptCommand::Brush(Brush::Draw)), w, cx);
    s.sculpt.radius_px = 70.0;
    // Hover the left cheek, a little off centre.
    hover(s, Vec3::new(0.42, -0.12, 0.86));
    s.status.clear();
    cx.notify();
}

/// The brush rail with names, and the matcap list open.
fn sculpt_menus(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    if head_scene(s, w, cx).is_none() {
        return;
    }
    sculpt(s, HEAD, cx);
    s.sculpt.rail_labels = true;
    s.execute(
        Command::Sculpt(SculptCommand::SetMatcap(supersolid_render::Matcap::Wax)),
        w,
        cx,
    );
    s.execute(Command::Sculpt(SculptCommand::MatcapMenu), w, cx);
    s.status.clear();
    cx.notify();
}

fn leave(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    s.execute(Command::Sculpt(SculptCommand::Exit), w, cx);
    s.sculpt = Default::default();
    if let Some(scene) = SAVED.with(|saved| saved.borrow_mut().take()) {
        s.scene = scene;
        s.dirty = false;
        s.history = Default::default();
    }
    s.status.clear();
    select_hero(s, cx);
    s.invalidate(true, cx);
}

pub(crate) fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "shot-u7-sculpt",
            enter: u7,
            leave,
        },
        Scenario {
            name: "sculpt-brush",
            enter: brush_cursor,
            leave,
        },
        Scenario {
            name: "sculpt-menus",
            enter: sculpt_menus,
            leave,
        },
    ]
}
