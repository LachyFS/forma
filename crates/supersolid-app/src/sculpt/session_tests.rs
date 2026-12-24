//! Sculpt sessions in a whole Studio: what the pointer, the keys and changes
//! from elsewhere do to the mesh, the session and the undo history.
use super::{Rebuild, SculptCommand};
use crate::anim::AnimCommand;
use crate::app::Command;
use crate::testing::{COMMAND, NONE, TestStudio};
use gpui::{KeyDownEvent, Keystroke, Modifiers, MouseButton};
use std::sync::atomic::Ordering;
use supersolid_core::modifiers::BooleanModifier;
use supersolid_core::{
    Camera, Mesh, Modifier, ModifierKind, Primitive, Scene, Transform, Vec3, VoxelRemeshOptions,
};

/// A flat grid of `cells` squares a side on the XZ plane, spanning -1..1 and
/// facing +Y.
fn grid(cells: u32) -> Mesh {
    let side = cells + 1;
    let at = |i: u32| -1.0 + 2.0 * i as f32 / cells as f32;
    let positions = (0..side * side)
        .map(|i| Vec3::new(at(i % side), 0.0, at(i / side)))
        .collect();
    let faces = (0..cells * cells)
        .map(|i| {
            let a = i / cells * side + i % cells;
            vec![a, a + side, a + side + 1, a + 1]
        })
        .collect();
    Mesh::new(positions, faces)
}

/// A Studio sculpting a grid drawn with `scale`, seen from above.
fn sculpting(scale: Vec3) -> (TestStudio, u64) {
    sculpting_placed(|scene, id| scene.object_mut(id).unwrap().transform.scale = scale)
}

/// [`sculpting`] a grid that `place` puts into the scene.
fn sculpting_placed(place: impl FnOnce(&mut Scene, u64)) -> (TestStudio, u64) {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Plane);
    *scene.object_mesh_mut(id).unwrap() = grid(60);
    scene.object_mut(id).unwrap().transform = Transform::default();
    place(&mut scene, id);
    scene.camera = Camera {
        target: Vec3::ZERO,
        yaw: 0.0,
        pitch: 1.5,
        distance: 6.0,
        ..Camera::default()
    };
    let mut studio = TestStudio::open(scene);
    studio.update(|s, _, _| {
        s.select_objects([id].into_iter().collect(), Some(id));
        s.sculpt.symmetry = [false; 3];
    });
    studio.keys("ctrl-tab");
    studio.update(|s, _, _| assert_eq!(s.sculpt_object(), Some(id), "{}", s.status));
    (studio, id)
}

fn positions(studio: &mut TestStudio, id: u64) -> Vec<Vec3> {
    studio.update(|s, _, _| s.scene.object_mesh(id).unwrap().positions.clone())
}

/// Press the brush on the world point `at`, holding `modifiers`.
fn press(studio: &mut TestStudio, at: Vec3, modifiers: Modifiers) {
    let at = studio.at(at);
    studio.press(at, MouseButton::Left, modifiers);
}

/// [`press`] and release: one stroke of one dab.
fn dab(studio: &mut TestStudio, at: Vec3, modifiers: Modifiers) {
    press(studio, at, modifiers);
    let at = studio.at(at);
    studio.release(at, MouseButton::Left, modifiers);
}

/// A repeat of `key`, as a held key sends.
fn repeat(studio: &mut TestStudio, key: &'static str) {
    studio.event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
}

/// How far from the middle a dab of world `radius` there moves the surface
/// along X and Z, and how high it raises it, all in world units.
fn reach_of_a_dab(studio: &mut TestStudio, id: u64, radius: f32) -> Vec3 {
    let before = positions(studio, id);
    let world = studio.update(|s, _, _| {
        s.sculpt.radius_px = radius / s.world_per_pixel(Vec3::ZERO);
        s.sculpt.brush_mut().falloff = supersolid_core::sculpt::BrushFalloff::Constant;
        s.scene.world_transform(id).unwrap()
    });
    dab(studio, Vec3::ZERO, NONE);
    before
        .iter()
        .zip(&positions(studio, id))
        .filter(|(a, b)| a != b)
        .fold(Vec3::ZERO, |reach, (a, b)| {
            let [a, b] = [a, b].map(|p| world.transform_point3(*p));
            reach.max(Vec3::new(a.x, b.y - a.y, a.z).abs())
        })
}

/// Key the object as it is at frame 1 and as `change` leaves it at frame 40,
/// then sculpt it at frame 1.
fn animate(studio: &mut TestStudio, id: u64, change: impl FnOnce(&mut Transform)) {
    studio.keys("ctrl-tab");
    studio.update(|s, w, cx| {
        s.go_to_frame(1.0, cx);
        s.execute(Command::Anim(AnimCommand::InsertKey), w, cx);
        s.go_to_frame(40.0, cx);
        change(&mut s.scene.object_mut(id).unwrap().transform);
        s.execute(Command::Anim(AnimCommand::InsertKey), w, cx);
        s.go_to_frame(1.0, cx);
        s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
        assert_eq!(s.sculpt_object(), Some(id), "{}", s.status);
    });
}

/// Step through the frames after the first, and return at how many of them
/// the working copy changed.
fn rebuilds_while_scrubbing(studio: &mut TestStudio) -> usize {
    let revision = |studio: &mut TestStudio| {
        studio.update(|s, _, _| s.sculpt.session.as_ref().unwrap().revision)
    };
    (2..=40)
        .filter(|frame| {
            let before = revision(studio);
            studio.update(|s, _, cx| s.go_to_frame(*frame as f32, cx));
            revision(studio) != before
        })
        .count()
}

#[test]
fn the_brush_is_as_wide_as_its_ring_on_unevenly_scaled_objects() {
    let reach_of_a_dab = |scale| {
        let (mut studio, id) = sculpting(scale);
        reach_of_a_dab(&mut studio, id, 0.5)
    };
    let even = reach_of_a_dab(Vec3::ONE);
    // Within one grid cell of the ring's radius.
    assert!((even.x - 0.5).abs() < 0.05, "reach along X: {even}");
    assert!((even.z - 0.5).abs() < 0.05, "reach along Z: {even}");
    let uneven = reach_of_a_dab(Vec3::new(4.0, 0.2, 1.0));
    assert!((uneven.x - 0.5).abs() < 0.14, "reach along X: {uneven}");
    assert!((uneven.z - 0.5).abs() < 0.05, "reach along Z: {uneven}");
    assert!(
        (uneven.y - even.y).abs() < even.y * 0.05,
        "height: {uneven}, {even} without scale"
    );
}

#[test]
fn the_brush_matches_its_ring_under_an_unevenly_scaled_parent() {
    let (mut studio, id) = sculpting_placed(|scene, id| {
        let parent = scene.add_empty("Parent").unwrap();
        scene.object_mut(parent).unwrap().transform.scale = Vec3::new(4.0, 1.0, 0.25);
        let child = scene.object_mut(id).unwrap();
        child.parent = Some(parent);
        child.transform.rotation.y = std::f32::consts::FRAC_PI_4;
    });
    let reach = reach_of_a_dab(&mut studio, id, 0.2);
    assert!((reach.x - 0.2).abs() < 0.05, "reach along X: {reach}");
    assert!((reach.z - 0.2).abs() < 0.05, "reach along Z: {reach}");
}

#[test]
fn turning_an_unevenly_scaled_object_never_rebuilds_the_working_copy() {
    let (mut studio, id) = sculpting(Vec3::new(4.0, 0.2, 1.0));
    animate(&mut studio, id, |t| t.rotation = Vec3::new(0.4, 1.9, -0.3));
    assert_eq!(rebuilds_while_scrubbing(&mut studio), 0);
}

#[test]
fn an_object_the_timeline_stretches_gets_a_round_brush_when_a_stroke_starts() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    animate(&mut studio, id, |t| t.scale = Vec3::new(4.0, 0.2, 1.0));
    assert_eq!(rebuilds_while_scrubbing(&mut studio), 0);
    let before = positions(&mut studio, id);
    let reach = reach_of_a_dab(&mut studio, id, 0.5);
    assert!((reach.x - 0.5).abs() < 0.14, "reach along X: {reach}");
    assert!((reach.z - 0.5).abs() < 0.05, "reach along Z: {reach}");
    // The live view gets the mesh itself, without the stretch.
    studio.update(|s, _, _| {
        let mesh = s.scene.object_mesh(id).unwrap();
        let session = s.sculpt.session.as_ref().unwrap();
        let (shown, _) = session.unstretched.as_ref().unwrap();
        for (shown, own) in shown.iter().zip(&mesh.positions) {
            assert!(shown.distance(*own) < 1.0e-5, "{shown}, {own}");
        }
    });
    studio.keys("secondary-z");
    assert!(positions(&mut studio, id) == before);
}

#[test]
fn strokes_on_unevenly_scaled_objects_undo_exactly() {
    let (mut studio, id) = sculpting(Vec3::new(3.7, 0.3, 1.1));
    let before = positions(&mut studio, id);
    dab(&mut studio, Vec3::ZERO, NONE);
    let after = positions(&mut studio, id);
    assert!(before != after, "the brush did nothing");
    studio.keys("secondary-z");
    assert!(positions(&mut studio, id) == before);
    studio.keys("secondary-shift-z");
    assert!(positions(&mut studio, id) == after);
}

#[test]
fn the_command_key_carves_and_box_selection_subtracts() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    // Platforms report the key itself before the press that carries it.
    studio.hold(COMMAND);
    dab(&mut studio, Vec3::ZERO, COMMAND);
    studio.hold(NONE);
    let heights = positions(&mut studio, id).into_iter().map(|p| p.y);
    let lowest = heights.fold(0.0, f32::min);
    assert!(lowest < -1.0e-3, "the stroke did not carve: {lowest}");
    let invert = studio.update(|s, _, _| {
        let session = s.sculpt.session.as_ref().unwrap();
        session.hover.unwrap().invert
    });
    assert!(invert, "the ring does not show the second direction");
    studio.keys("ctrl-tab b");
    press(&mut studio, Vec3::ZERO, COMMAND);
    let subtract = studio.update(|s, _, _| s.box_select.as_ref().map(|b| b.subtract));
    assert_eq!(subtract, Some(true));
}

#[test]
fn the_brush_follows_an_object_the_timeline_moves() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    studio.keys("ctrl-tab");
    let place = Vec3::new(1.5, 0.0, 0.0);
    studio.update(|s, w, cx| {
        s.go_to_frame(1.0, cx);
        s.execute(Command::Anim(AnimCommand::InsertKey), w, cx);
        s.go_to_frame(20.0, cx);
        s.scene.object_mut(id).unwrap().transform.translation = place;
        s.execute(Command::Anim(AnimCommand::InsertKey), w, cx);
        s.go_to_frame(1.0, cx);
        s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
    });
    let at = studio.at(Vec3::ZERO);
    studio.drag(at, None, NONE);
    studio.update(|s, _, cx| {
        assert!(s.sculpt.session.as_ref().unwrap().hover.is_some());
        s.go_to_frame(20.0, cx);
        let world = s.scene.world_transform(id).unwrap();
        assert_eq!(world.transform_point3(Vec3::ZERO), place);
        let session = s.sculpt.session.as_ref().unwrap();
        assert_eq!(session.transform, world);
        assert!(session.hover.is_none(), "the ring stayed behind");
    });
    // Pressing on the object where it is now works its middle.
    let before = positions(&mut studio, id);
    dab(&mut studio, place, NONE);
    let middle = before
        .iter()
        .zip(&positions(&mut studio, id))
        .filter(|(a, b)| a != b)
        .map(|(a, _)| a.length())
        .fold(f32::INFINITY, f32::min);
    assert!(middle < 0.05, "the nearest vertex moved is {middle} away");
}

#[test]
fn opening_a_project_ends_the_session_and_leaves_the_new_mesh_alone() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    // Another version of the project: the same object and vertices.
    let path = std::env::temp_dir().join(format!("sculpt-open-{}.supersolid", std::process::id()));
    let mut other = studio.update(|s, _, _| s.scene.clone());
    for p in &mut other.object_mesh_mut(id).unwrap().positions {
        *p *= 0.5;
    }
    other.save(&path).unwrap();
    // A stroke that is still in progress when the file lands is an edit, so
    // it stays and the file does not open over it.
    let before = positions(&mut studio, id);
    press(&mut studio, Vec3::ZERO, NONE);
    studio.update(|s, _, cx| s.open_from(path.clone(), false, cx));
    let status = studio.status();
    assert!(status.starts_with("Open skipped"), "{status}");
    let at = studio.at(Vec3::ZERO);
    studio.release(at, MouseButton::Left, NONE);
    assert!(studio.update(|s, _, _| s.is_sculpting() && s.dirty));
    assert!(positions(&mut studio, id) != before);
    studio.update(|s, _, cx| s.open_from(path.clone(), false, cx));
    assert_eq!(studio.status(), "Project opened");
    std::fs::remove_file(&path).unwrap();
    studio.update(|s, _, _| {
        assert!(!s.is_sculpting());
        assert!(!s.dirty && !s.history.can_undo());
        assert!(s.scene.object_mesh(id) == other.object_mesh(id));
    });
}

#[test]
fn an_import_leaves_the_session_and_its_strokes_alone() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    let path = std::env::temp_dir().join(format!("sculpt-import-{}.obj", std::process::id()));
    std::fs::write(&path, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
    let before = positions(&mut studio, id);
    dab(&mut studio, Vec3::ZERO, NONE);
    let stroked = positions(&mut studio, id);
    studio.update(|s, _, cx| s.open_from(path.clone(), true, cx));
    std::fs::remove_file(&path).unwrap();
    let status = studio.status();
    assert!(status.starts_with("Imported"), "{status}");
    // The imported object lands beside the one being sculpted.
    let count = studio.update(|s, _, _| {
        assert_eq!(s.sculpt_object(), Some(id));
        s.scene.objects.len()
    });
    assert!(positions(&mut studio, id) == stroked);
    // The session still works on the mesh in the scene.
    dab(&mut studio, Vec3::new(0.5, 0.0, 0.5), NONE);
    assert!(positions(&mut studio, id) != stroked);
    studio.keys("secondary-z");
    assert!(positions(&mut studio, id) == stroked);
    // The import and the stroke are one step each.
    studio.keys("secondary-z");
    assert_eq!(studio.update(|s, _, _| s.scene.objects.len()), count - 1);
    assert!(positions(&mut studio, id) == stroked, "undo took two steps");
    studio.keys("secondary-z");
    assert!(positions(&mut studio, id) == before);
}

#[test]
fn a_new_scene_ends_the_session() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    studio.update(|s, w, cx| {
        s.mark_edited();
        s.execute(Command::New, w, cx);
        // Sculpt mode starts again while the question is still open.
        s.select_objects([id].into_iter().collect(), Some(id));
        s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
        assert!(s.is_sculpting(), "{}", s.status);
    });
    studio.answer("Discard changes");
    assert_eq!(studio.status(), "New studio scene");
    studio.update(|s, _, _| assert!(!s.is_sculpting(), "the session outlived the scene"));
}

#[test]
fn only_the_remesh_a_session_waits_for_lands() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    studio.update(|s, w, cx| {
        let before = s.scene.object_mesh(id).unwrap().clone();
        s.execute(Command::Sculpt(SculptCommand::Remesh), w, cx);
        let job = s
            .sculpt
            .session
            .as_ref()
            .unwrap()
            .busy
            .as_ref()
            .unwrap()
            .job;
        // One an earlier session asked for finishes meanwhile.
        let late = Mesh::primitive(Primitive::Sphere);
        s.finish_sculpt_rebuild(id, job - 1, Rebuild::Remesh(0.1), Ok(late), cx);
        assert!(s.scene.object_mesh(id) == Some(&before));
        let session = s.sculpt.session.as_ref().unwrap();
        assert!(session.busy.is_some(), "the session stopped waiting");
    });
}

#[test]
fn leaving_sculpt_mode_stops_its_remesh() {
    let (mut studio, _) = sculpting(Vec3::ONE);
    studio.update(|s, w, cx| {
        s.execute(Command::Sculpt(SculptCommand::Remesh), w, cx);
        let busy = s.sculpt.session.as_ref().unwrap().busy.as_ref().unwrap();
        let abandoned = busy.abandoned.clone();
        assert!(!abandoned.load(Ordering::Relaxed));
        s.execute(Command::Sculpt(SculptCommand::Exit), w, cx);
        assert!(!s.is_sculpting());
        assert!(abandoned.load(Ordering::Relaxed), "the remesh runs on");
    });
}

#[test]
fn a_remesh_from_an_earlier_session_never_lands() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    studio.keys("ctrl-tab");
    studio.update(|s, _, cx| {
        *s.scene.object_mesh_mut(id).unwrap() = Mesh::primitive(Primitive::Sphere);
        s.invalidate(true, cx);
    });
    // The background work waits until both sessions have asked for theirs.
    studio.update(|s, w, cx| {
        for voxel in [0.1, 0.25] {
            s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
            s.sculpt.voxel_size = Some(voxel);
            s.execute(Command::Sculpt(SculptCommand::Remesh), w, cx);
            if voxel == 0.1 {
                s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
            }
        }
    });
    let coarse = VoxelRemeshOptions {
        voxel_size: 0.25,
        ..Default::default()
    };
    let sphere = Mesh::primitive(Primitive::Sphere);
    let expected = sphere.remeshed_voxel(&coarse).unwrap();
    assert_eq!(positions(&mut studio, id), expected.positions);
    let busy = studio.update(|s, _, _| s.sculpt.session.as_ref().unwrap().busy.is_some());
    assert!(!busy, "the session still waits");
    // One remesh landed, so one undo goes back to the sphere.
    studio.keys("secondary-z");
    assert_eq!(positions(&mut studio, id), sphere.positions);
}

#[test]
fn strokes_and_their_undo_redraw_other_objects_that_share_the_mesh() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    let revision = |studio: &mut TestStudio| studio.update(|s, _, _| s.scene_revision);
    let before = revision(&mut studio);
    dab(&mut studio, Vec3::ZERO, NONE);
    assert_eq!(revision(&mut studio), before, "one user needs no snapshot");
    studio.update(|s, _, cx| {
        s.scene.duplicate_linked(id).unwrap();
        s.invalidate(true, cx);
    });
    let redraws = |studio: &mut TestStudio, what: &str| {
        let before = revision(studio);
        dab(studio, Vec3::ZERO, NONE);
        let stroke = revision(studio);
        assert!(stroke > before, "{what}: the stroke");
        studio.keys("secondary-z");
        assert!(revision(studio) > stroke, "{what}: its undo");
    };
    redraws(&mut studio, "shared");

    // An object cut by the sculpted one does not share its mesh, but changes
    // shape with it.
    let (mut studio, id) = sculpting(Vec3::ONE);
    let cube = studio.update(|s, _, cx| {
        let cube = s.scene.add(Primitive::Cube);
        let modifier = Modifier::new(ModifierKind::Boolean(BooleanModifier {
            object: Some(id),
            ..Default::default()
        }));
        s.scene.add_modifier(cube, modifier).unwrap();
        s.invalidate(true, cx);
        cube
    });
    redraws(&mut studio, "Boolean");
    studio.update(|s, _, cx| {
        s.scene.object_modifiers_mut(cube).unwrap()[0].show_in_viewport = false;
        s.invalidate(true, cx);
    });
    let before = revision(&mut studio);
    dab(&mut studio, Vec3::ZERO, NONE);
    assert_eq!(revision(&mut studio), before, "a hidden modifier");
}

#[test]
fn a_click_that_closes_a_list_does_not_sculpt() {
    let (mut studio, id) = sculpting(Vec3::ONE);
    let before = positions(&mut studio, id);
    let open = |studio: &mut TestStudio| {
        studio.update(|s, _, _| s.sculpt.falloff_menu || s.sculpt.matcap_menu)
    };
    for menu in [SculptCommand::FalloffMenu, SculptCommand::MatcapMenu] {
        studio.update(|s, w, cx| s.execute(Command::Sculpt(menu), w, cx));
        assert!(open(&mut studio), "{menu:?}");
        let middle = studio.at(Vec3::ZERO);
        studio.click(middle);
        assert!(!open(&mut studio), "{menu:?} stayed open");
        assert!(positions(&mut studio, id) == before, "{menu:?} sculpted");
    }
}

#[test]
fn viewport_display_switches_stay_in_sculpt_mode() {
    let (mut studio, _) = sculpting(Vec3::ONE);
    for command in [Command::ToggleMeasurements, Command::ToggleFastDenoise] {
        studio.update(|s, w, cx| {
            s.execute(command, w, cx);
            assert!(s.is_sculpting(), "{command:?}");
        });
    }
    studio.keys("shift-m");
    studio.update(|s, _, _| assert!(s.is_sculpting() && !s.show_measurements));
}

#[test]
fn holding_f_starts_or_keeps_one_adjustment() {
    let (mut studio, _) = sculpting(Vec3::ONE);
    let adjusting = |studio: &mut TestStudio| {
        studio.update(|s, _, _| s.sculpt.session.as_ref().unwrap().adjust.is_some())
    };
    studio.keys("f");
    assert!(adjusting(&mut studio));
    for _ in 0..3 {
        repeat(&mut studio, "f");
        assert!(adjusting(&mut studio), "a repeat ended the adjustment");
    }
    studio.keys("f");
    assert!(!adjusting(&mut studio), "a second press keeps the size");
    for key in ["f", "enter", "space"] {
        repeat(&mut studio, key);
        assert!(!adjusting(&mut studio), "{key} started another");
        assert!(!studio.update(|s, _, _| s.palette_open), "{key}");
    }
}
