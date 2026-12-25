//! Keying, playback and the timeline strip in the real Studio, driven with
//! the events a platform sends: hover, hit testing and key routing behave as
//! they do for a user.
use super::{AnimCommand, RangeProp};
use crate::app::{Command, Field, Studio};
use crate::props::Prop;
use crate::testing::{CTRL, NONE, TestStudio};
use glam::{Vec2, Vec3};
use gpui::{MouseButton, Pixels, Point};
use std::time::Duration;
use supersolid_core::animation::{self, KeyOptions};
use supersolid_core::{Primitive, Scene};

const LOCATION: &str = "transform.translation";
const ROTATION: &str = "transform.rotation";
const SCALE: &str = "transform.scale";
const AXES: [&str; 3] = ["x", "y", "z"];

fn key(scene: &mut Scene, id: u64, group: &str, frame: f32, values: [f32; 3]) {
    for (axis, value) in AXES.iter().zip(values) {
        let path = format!("{group}.{axis}");
        animation::insert_key(scene, id, &path, frame, value, KeyOptions::default()).unwrap();
    }
}

/// A Studio at frame 24 of a cube, selected, that moves from X 0.1 on frame 1
/// to X 2.4 on frame 24. Its keys bring the timeline up.
fn animated_cube() -> (TestStudio, u64) {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    for frame in [1., 24.] {
        key(&mut scene, id, LOCATION, frame, [frame / 10., 0., 0.]);
    }
    let mut test = TestStudio::open(scene);
    test.update(|s, _, cx| {
        s.select_objects([id].into(), Some(id));
        s.go_to_frame(24., cx);
    });
    (test, id)
}

/// Frames keyed on the first axis of `group`.
fn frames(s: &Studio, id: u64, group: &str) -> Vec<f32> {
    s.scene
        .animation
        .curve(id, &format!("{group}.x"))
        .map(|curve| curve.keys.iter().map(|key| key.frame).collect())
        .unwrap_or_default()
}

/// The keyed values of `group` at `frame`, in degrees for rotations.
fn keyed_at(s: &Studio, id: u64, group: &str, frame: f32) -> Option<Vec3> {
    let mut values = Vec3::ZERO;
    for (index, axis) in AXES.iter().enumerate() {
        let curve = s.scene.animation.curve(id, &format!("{group}.{axis}"))?;
        values[index] = curve.keys[curve.key_at(frame)?].value;
    }
    Some(if group == ROTATION {
        values * 180. / std::f32::consts::PI
    } else {
        values
    })
}

fn is_near(found: Option<Vec3>, expected: Vec3) -> bool {
    found.is_some_and(|found| found.abs_diff_eq(expected, 1.0e-2))
}

fn at(position: Point<Pixels>) -> Vec2 {
    Vec2::new(position.x.into(), position.y.into())
}

fn hover(test: &mut TestStudio, position: Vec2) {
    test.drag(position, None, NONE);
}

fn drag(test: &mut TestStudio, from: Vec2, path: impl IntoIterator<Item = Vec2>) {
    hover(test, from);
    test.press(from, MouseButton::Left, NONE);
    let mut last = from;
    for position in path {
        test.drag(position, Some(MouseButton::Left), NONE);
        last = position;
    }
    test.release(last, MouseButton::Left, NONE);
}

/// Even steps from `from` to `to`.
fn steps(from: Vec2, to: Vec2, count: u32) -> impl Iterator<Item = Vec2> {
    (1..=count).map(move |step| from.lerp(to, step as f32 / count as f32))
}

/// Type into a field and press Return.
fn type_field(test: &mut TestStudio, field: Field, text: &str) {
    test.update(|s, w, cx| s.begin_field(field, w, cx));
    let keys: Vec<String> = text.chars().map(String::from).collect();
    test.keys(&format!("{} enter", keys.join(" ")));
}

/// The bounds of an inspector field, which it reports while it is edited.
fn field_bounds(test: &mut TestStudio, field: Field) -> gpui::Bounds<Pixels> {
    test.update(|s, w, cx| s.begin_field(field, w, cx));
    test.update(|s, _, cx| {
        let layout = s.panels.active_field_bounds.get().unwrap();
        assert_eq!(layout.field, field);
        s.active_field = None;
        cx.notify();
        layout.bounds
    })
}

/// Let `ms` pass with a display refreshing about 60 times a second. The test
/// window has none, so this delivers the frames.
fn play_for(test: &mut TestStudio, ms: u64) {
    for _ in 0..ms / 16 {
        std::thread::sleep(Duration::from_millis(16));
        test.update(|_, w, cx| {
            w.defer(cx, |w, cx| {
                w.simulate_next_frame(cx);
            });
        });
    }
}

fn play(test: &mut TestStudio) {
    test.update(|s, w, cx| s.execute(Command::Anim(AnimCommand::TogglePlay), w, cx));
    play_for(test, 130);
    assert!(test.update(|s, _, _| s.is_playing()));
}

fn record(test: &mut TestStudio) {
    test.update(|s, w, cx| s.execute(Command::Anim(AnimCommand::ToggleAutokey), w, cx));
}

#[test]
fn keying_one_value_leaves_other_unkeyed_edits() {
    let (mut test, id) = animated_cube();
    test.update(|s, _, cx| {
        let other = s.scene.add(Primitive::Cube);
        for frame in [1., 24.] {
            key(&mut s.scene, id, ROTATION, frame, [0.; 3]);
            key(&mut s.scene, other, LOCATION, frame, [0.; 3]);
        }
        let pose = &mut s.scene.object_mut(id).unwrap().transform;
        pose.translation.x = 7.;
        pose.rotation.y = 0.5;
        s.scene.object_mut(other).unwrap().transform.translation.y = 3.;

        s.key_field(Field::Translation(0), cx);
        let pose = |s: &Studio, id| s.scene.object(id).unwrap().transform;
        assert!(is_near(
            keyed_at(s, id, LOCATION, 24.),
            Vec3::new(7., 0., 0.)
        ));
        assert_eq!(pose(s, id).rotation.y, 0.5);
        assert_eq!(pose(s, other).translation.y, 3.);
        s.unkey_field(Field::Translation(0), cx);
        assert_eq!(pose(s, id).rotation.y, 0.5);
        assert_eq!(pose(s, other).translation.y, 3.);
        // The next frame takes them back to their curves, as documented.
        s.go_to_frame(23., cx);
        assert_eq!(pose(s, id).rotation.y, 0.);
        assert_eq!(pose(s, other).translation.y, 0.);
    });
}

#[test]
fn typed_angles_are_keyed_as_typed() {
    for recording in [false, true] {
        for (typed, expected) in [("360", 360.), ("180", 180.), ("270", 270.), ("-90", -90.)] {
            let (mut test, id) = animated_cube();
            test.update(|s, _, cx| {
                s.go_to_frame(1., cx);
                s.key_field(Field::Rotation(1), cx);
                s.go_to_frame(24., cx);
            });
            if recording {
                record(&mut test);
            }
            type_field(&mut test, Field::Rotation(1), typed);
            test.update(|s, _, cx| {
                if !recording {
                    assert!(s.status.starts_with("Change not keyed"), "{}", s.status);
                    s.key_field(Field::Rotation(1), cx);
                }
                let keyed = keyed_at(s, id, ROTATION, 24.);
                assert!(is_near(keyed, Vec3::Y * expected), "{typed}: {keyed:?}");
            });
        }
    }
}

#[test]
fn a_viewport_turn_is_keyed_about_its_axis_alone() {
    // Negative scales mirror the object.
    for (typed, expected, scale) in [
        ("1 2 0", 120., Vec3::new(1., -1., 1.)),
        ("1 2 0", 120., Vec3::new(1., 1., -1.)),
        ("2 7 0", 270., Vec3::new(-1., -1., -1.)),
        ("1 2 0", 120., Vec3::ONE),
        ("2 7 0", 270., Vec3::ONE),
        ("3 6 0", 360., Vec3::ONE),
    ] {
        let (mut test, id) = animated_cube();
        test.update(|s, _, cx| {
            s.go_to_frame(1., cx);
            s.scene.object_mut(id).unwrap().transform.scale = scale;
            s.key_selection(cx);
            s.go_to_frame(24., cx);
        });
        let cube = test.at(Vec3::ZERO);
        hover(&mut test, cube);
        test.keys(&format!("r y {typed} enter i"));
        test.update(|s, _, _| {
            let keyed = keyed_at(s, id, ROTATION, 24.);
            assert!(
                is_near(keyed, Vec3::Y * expected),
                "{typed} at {scale}: {keyed:?}"
            );
            assert_eq!(keyed_at(s, id, SCALE, 24.), Some(scale));
        });
    }
}

#[test]
fn recording_a_scale_keys_the_scale_alone() {
    let turned = Vec3::new(0., 120f32.to_radians(), 0.);
    for (rotation, typed, scale) in [
        (turned, "s 2", Vec3::splat(2.)),
        (Vec3::ZERO, "s y - 1", Vec3::new(1., -1., 1.)),
    ] {
        let (mut test, id) = animated_cube();
        test.update(|s, _, cx| {
            s.go_to_frame(12., cx);
            s.scene.object_mut(id).unwrap().transform.rotation = rotation;
        });
        record(&mut test);
        let cube = test.at(Vec3::ZERO);
        hover(&mut test, cube);
        test.keys(&format!("{typed} enter"));
        assert_eq!(test.status(), "Recorded 3 keys at frame 12");
        test.update(|s, _, _| {
            assert_eq!(keyed_at(s, id, SCALE, 12.), Some(scale));
            assert!(frames(s, id, ROTATION).is_empty());
            let pose = s.scene.object(id).unwrap().transform;
            assert_eq!((pose.rotation, pose.scale), (rotation, scale));
        });
    }
}

#[test]
fn recording_a_move_keys_the_location_alone() {
    let (mut test, id) = animated_cube();
    let turned = Vec3::new(0., 120f32.to_radians(), 0.);
    let scale = Vec3::new(1.1, 0.7, 1.3);
    test.update(|s, _, cx| {
        let pose = &mut s.scene.object_mut(id).unwrap().transform;
        pose.rotation = turned;
        pose.scale = scale;
        s.go_to_frame(12., cx);
    });
    record(&mut test);
    let cube = test.at(Vec3::ZERO);
    hover(&mut test, cube);
    test.keys("g x");
    test.hold(CTRL);
    test.drag(cube + Vec2::new(150., 0.), None, CTRL);
    test.hold(NONE);
    test.keys("enter");
    assert_eq!(test.status(), "Recorded 3 keys at frame 12");
    test.update(|s, _, _| {
        assert_eq!(frames(s, id, LOCATION), [1., 12., 24.]);
        assert!(frames(s, id, ROTATION).is_empty());
        assert!(frames(s, id, SCALE).is_empty());
        let pose = s.scene.object(id).unwrap().transform;
        assert_eq!((pose.rotation, pose.scale), (turned, scale));
    });
}

#[test]
fn recording_a_move_leaves_what_else_changed_meanwhile() {
    let (mut test, id) = animated_cube();
    let other = test.update(|s, _, cx| {
        let other = s.scene.add(Primitive::Cube);
        for frame in [1., 24.] {
            key(&mut s.scene, other, LOCATION, frame, [0.; 3]);
        }
        s.go_to_frame(12., cx);
        other
    });
    record(&mut test);
    let cube = test.at(Vec3::ZERO);
    hover(&mut test, cube);
    test.keys("g x 2");
    test.update(|s, _, _| {
        s.scene.object_mut(other).unwrap().transform.translation.y = 3.;
    });
    test.keys("enter");
    test.update(|s, _, _| {
        assert_eq!(frames(s, id, LOCATION), [1., 12., 24.]);
        assert_eq!(frames(s, other, LOCATION), [1., 24.]);
    });
}

#[test]
fn a_value_dragged_during_playback_stays_as_dragged() {
    for recording in [false, true] {
        let (mut test, id) = animated_cube();
        let field = |test: &mut TestStudio, field| at(field_bounds(test, field).center());
        let location = field(&mut test, Field::Translation(0));
        let scale = field(&mut test, Field::Scale(0));
        test.update(|s, _, cx| s.go_to_frame(1., cx));
        if recording {
            record(&mut test);
        }
        play(&mut test);
        if !recording {
            // Nothing animates the scale, so there is nothing to pause for.
            drag(&mut test, scale, steps(scale, scale + Vec2::X * 20., 4));
            test.update(|s, _, _| assert!(s.is_playing()));
        }
        hover(&mut test, location);
        test.press(location, MouseButton::Left, NONE);
        let x = |s: &Studio| s.scene.object(id).unwrap().transform.translation.x;
        let start = test.update(|s, _, _| x(s));
        for step in 1..=10 {
            let to = location + Vec2::X * (10. * step as f32);
            test.drag(to, Some(MouseButton::Left), NONE);
            play_for(&mut test, 32);
        }
        let dragged = test.update(|s, _, _| x(s));
        test.release(location + Vec2::X * 100., MouseButton::Left, NONE);
        play_for(&mut test, 100);
        test.update(|s, _, _| {
            assert!(!s.is_playing());
            let frame = s.scene.animation.frame;
            assert!(frame < 24.);
            // A hundred pixels are a metre.
            assert!(
                (dragged - start - 1.).abs() < 1.0e-2,
                "{start} went to {dragged}"
            );
            assert_eq!(x(s), dragged);
            let keyed = keyed_at(s, id, LOCATION, frame).map(|keyed| keyed.x);
            assert_eq!(keyed, recording.then_some(dragged));
            assert_eq!(frames(s, id, LOCATION).len(), 2 + usize::from(recording));
        });
    }
}

#[test]
fn a_value_typed_during_playback_stays_as_typed() {
    let (mut test, id) = animated_cube();
    test.update(|s, _, cx| s.go_to_frame(1., cx));
    play(&mut test);
    type_field(&mut test, Field::Translation(0), "5");
    play_for(&mut test, 100);
    test.update(|s, _, _| {
        assert!(!s.is_playing());
        assert_eq!(s.scene.object(id).unwrap().transform.translation.x, 5.);
    });
}

#[test]
fn recording_a_move_made_during_playback_keys_where_it_was_put() {
    let (mut test, id) = animated_cube();
    let other = test.update(|s, _, _| {
        let other = s.scene.add(Primitive::Cube);
        for frame in [1., 24.] {
            key(&mut s.scene, other, LOCATION, frame, [frame; 3]);
        }
        s.scene.animation.frame_end = 24;
        other
    });
    record(&mut test);
    play(&mut test);
    test.keys("g x");
    play_for(&mut test, 100);
    test.keys("2");
    let placed = test.update(|s, _, _| s.scene.object(id).unwrap().transform.translation);
    play_for(&mut test, 100);
    test.keys("enter");
    test.update(|s, _, _| {
        assert!(!s.is_playing());
        let keyed = keyed_at(s, id, LOCATION, s.scene.animation.frame);
        assert!(is_near(keyed, placed), "{keyed:?} is not {placed}");
        assert_eq!(frames(s, other, LOCATION), [1., 24.]);
    });
}

#[test]
fn file_commands_pause_playback() {
    let folder = std::env::temp_dir().join(format!("supersolid-playback-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let project = folder.join("played.supersolid");
    let (mut test, _) = animated_cube();
    test.update(|s, _, _| s.path = Some(project.clone()));
    play(&mut test);
    test.update(|s, w, cx| {
        s.execute(Command::Save, w, cx);
        assert!(!s.is_playing());
    });
    play_for(&mut test, 100);
    assert_eq!(test.status(), "Project saved");
    test.update(|s, _, _| assert!(!s.dirty));

    // A dropped file opens with no command to pause for.
    play(&mut test);
    test.update(|s, _, cx| {
        s.open_from(project.clone(), false, cx);
        assert!(!s.is_playing());
    });
    play_for(&mut test, 100);
    assert_eq!(test.status(), "Project opened");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_project_that_was_playing_is_saved_before_an_update() {
    let project = std::env::temp_dir().join(format!(
        "supersolid-update-{}.supersolid",
        std::process::id()
    ));
    let (mut test, _) = animated_cube();
    test.update(|s, _, _| {
        s.updates.state = crate::updater::State::Ready("9.9.9".into());
        s.path = Some(project.clone());
    });
    play(&mut test);
    test.update(|s, w, cx| s.execute(Command::RestartUpdate, w, cx));
    play_for(&mut test, 100);
    test.answer("Save and restart");
    play_for(&mut test, 100);
    test.update(|s, _, _| assert!(!s.dirty, "{}", s.status));
    assert!(Scene::load(&project).unwrap().animation.has_keys());
    std::fs::remove_file(&project).unwrap();
}

#[test]
fn an_opened_project_starts_without_recording_or_picked_keys() {
    let project = std::env::temp_dir().join(format!(
        "supersolid-opened-{}.supersolid",
        std::process::id()
    ));
    for stored in [false, true] {
        let (mut test, id) = animated_cube();
        test.update(|s, _, _| {
            s.scene.save(&project).unwrap();
            s.anim.dock.select_frame(&s.scene, id, 24.);
        });
        record(&mut test);
        play(&mut test);
        test.update(|s, _, cx| {
            if stored {
                s.adopt_restored_scene(s.scene.clone(), "Restored", &[], false, cx);
            } else {
                s.open_from(project.clone(), false, cx);
            }
        });
        play_for(&mut test, 100);
        test.update(|s, _, _| {
            assert_eq!(s.status == "Project opened", !stored, "{}", s.status);
            assert!(!s.is_playing() && !s.anim.autokey && !s.dirty);
            assert!(s.anim.dock.selection.is_empty());
        });
    }
    std::fs::remove_file(&project).unwrap();
}

#[test]
fn a_new_project_starts_without_playback_recording_or_picked_keys() {
    let (mut test, id) = animated_cube();
    test.update(|s, _, _| s.anim.dock.select_frame(&s.scene, id, 24.));
    record(&mut test);
    play(&mut test);
    test.update(|s, w, cx| {
        // Discarding the changes leads here too.
        s.dirty = false;
        s.execute(Command::New, w, cx);
    });
    play_for(&mut test, 100);
    test.update(|s, _, _| {
        assert!(!s.is_playing() && !s.anim.autokey);
        assert!(s.anim.dock.selection.is_empty());
        assert!(!s.dirty, "playback marked the new project unsaved");
    });
}

#[test]
fn shaping_keys_during_playback_leaves_the_playhead_alone() {
    let (mut test, id) = animated_cube();
    let path = format!("{LOCATION}.x");
    test.update(|s, _, cx| {
        s.scene.animation.frame_end = 24;
        s.anim.dock.show_curve(id, &path, 24.);
        s.go_to_frame(5., cx);
    });
    play(&mut test);
    // A playback tick while the button is down.
    let tick = |test: &mut TestStudio, frame| test.update(|s, _, cx| s.go_to_frame(frame, cx));
    let key = test.update(|s, _, _| at(s.curve_point(&path, 24.).unwrap()));
    let version = test.update(|s, _, _| s.history.version());
    hover(&mut test, key);
    tick(&mut test, 12.);
    test.press(key, MouseButton::Left, NONE);
    tick(&mut test, 15.);
    test.release(key, MouseButton::Left, NONE);
    test.update(|s, _, _| {
        assert_eq!(
            s.history.version(),
            version,
            "a click added an empty undo step"
        );
    });

    test.press(key, MouseButton::Left, NONE);
    tick(&mut test, 18.);
    let lifted = key - Vec2::Y * 20.;
    test.drag(lifted, Some(MouseButton::Left), NONE);
    test.update(|s, _, _| {
        assert_eq!(s.scene.animation.frame, 18.);
        assert!(s.is_playing());
    });
    test.release(lifted, MouseButton::Left, NONE);
    test.update(|s, _, _| {
        assert_eq!(s.history.version(), version + 1);
        assert!(keyed_at(s, id, LOCATION, 24.).unwrap().x > 2.5);
    });
}

/// A point over the lower part of the strip, clear of every key.
fn over_strip(test: &mut TestStudio) -> Vec2 {
    test.update(|s, _, _| at(s.dock_point(12., 5)))
}

#[test]
fn keys_over_the_strip_act_on_keys_however_many_are_pressed() {
    let command = crate::platform_shortcut("cmd", "ctrl");
    let (mut test, id) = animated_cube();
    let strip = over_strip(&mut test);
    hover(&mut test, strip);
    for keys in ["a", "c"] {
        test.keys(&format!("{command}-{keys}"));
    }
    test.keys("right right");
    test.keys(&format!("{command}-v"));
    test.update(|s, _, _| assert_eq!(frames(s, id, LOCATION), [1., 24., 26., 49.]));
    test.keys("a delete delete");
    test.update(|s, _, _| {
        assert!(s.scene.object(id).is_some(), "Delete removed the object");
        assert!(!s.scene.animation.has_keys());
    });
}

/// The strip shows while there are keys. Were it to close under the pointer
/// with the last of them, the next Delete would remove the object.
#[test]
fn the_strip_outlives_its_last_key() {
    for press in ["delete", "alt-i"] {
        let (mut test, id) = animated_cube();
        test.update(|s, _, _| {
            animation::delete_keys(&mut s.scene, id, &[], Some(1.));
            s.anim.dock.select_frame(&s.scene, id, 24.);
        });
        let strip = over_strip(&mut test);
        hover(&mut test, strip);
        test.keys(press);
        assert_eq!(test.status(), "Deleted 3 keys");
        test.keys("delete");
        test.update(|s, _, _| {
            assert!(!s.scene.animation.has_keys());
            assert!(s.timeline_visible(), "{press} closed the strip");
            assert!(s.scene.object(id).is_some(), "Delete removed the object");
        });
    }
    // The key diamond removes keys too.
    let (mut test, id) = animated_cube();
    test.update(|s, _, cx| {
        animation::delete_keys(&mut s.scene, id, &[], Some(1.));
        assert!(s.unkey_field(Field::Translation(0), cx));
        assert!(!s.scene.animation.has_keys() && s.timeline_visible());
    });
}

#[test]
fn a_new_project_has_no_strip_left_from_deleted_keys() {
    for frames in [vec![24.], vec![1., 24.]] {
        let (mut test, id) = animated_cube();
        let strip = over_strip(&mut test);
        hover(&mut test, strip);
        for frame in frames {
            test.update(|s, _, _| s.anim.dock.select_frame(&s.scene, id, frame));
            test.keys("delete");
            assert_eq!(test.status(), "Deleted 3 keys");
        }
        test.update(|s, w, cx| {
            s.dirty = false;
            s.execute(Command::New, w, cx);
            assert!(!s.scene.animation.has_keys());
            assert!(!s.timeline_visible());
        });
    }
}

#[test]
fn space_over_the_strip_plays_and_pauses() {
    let (mut test, _) = animated_cube();
    let strip = over_strip(&mut test);
    hover(&mut test, strip);
    for playing in [true, false, true] {
        test.keys("space");
        test.update(|s, _, _| {
            assert_eq!(s.is_playing(), playing);
            assert!(!s.palette_open);
        });
    }
}

#[test]
fn a_strip_hidden_under_the_pointer_gives_its_keys_back() {
    let (mut test, id) = animated_cube();
    let strip = over_strip(&mut test);
    hover(&mut test, strip);
    test.update(|s, w, cx| s.execute(Command::Anim(AnimCommand::ToggleTimeline), w, cx));
    let above = test.update(|s, _, _| at(s.bounds.get().center())) - Vec2::Y * 120.;
    hover(&mut test, above);
    test.keys("alt-t delete");
    test.update(|s, _, _| {
        assert!(s.timeline_visible());
        assert!(s.scene.object(id).is_none(), "{}", s.status);
    });
}

#[test]
fn i_over_a_value_keys_that_value_however_many_keys_came_before() {
    let (mut test, id) = animated_cube();
    let field = at(field_bounds(&mut test, Field::Scale(0)).center());
    hover(&mut test, field);
    test.keys("i right i");
    test.update(|s, _, _| {
        assert_eq!(frames(s, id, SCALE), [24., 25.]);
        assert_eq!(frames(s, id, LOCATION), [1., 24.]);
    });
    test.keys("left alt-i");
    test.update(|s, _, _| {
        assert_eq!(frames(s, id, SCALE), [25.]);
        assert_eq!(frames(s, id, LOCATION), [1., 24.]);
    });
    // Over a value without keys of its own, nothing else loses its keys.
    let samples = Field::Prop(Prop::Render(crate::ui::render_tab::RenderProp::Samples));
    let field = at(field_bounds(&mut test, samples).center());
    hover(&mut test, field);
    test.keys("alt-i");
    assert_eq!(test.status(), "That value cannot be keyed");
    test.update(|s, _, _| assert_eq!(frames(s, id, LOCATION), [1., 24.]));
    // A field that is gone does not answer for the pointer.
    test.update(|s, _, cx| {
        s.select_objects(Default::default(), None);
        cx.notify();
    });
    test.update(|s, w, _| {
        let found = s.anim.field_at(w.mouse_position());
        assert_ne!(found, Some(Field::Scale(0)));
    });
}

/// The key diamond of the location row, after its last field.
fn location_diamond(test: &mut TestStudio) -> Vec2 {
    let last = field_bounds(test, Field::Translation(2));
    at(last.center()) + Vec2::X * (f32::from(last.size.width) * 0.5 + 13.)
}

#[test]
fn the_key_diamond_keeps_the_key_recording_made_of_the_typed_value() {
    let (mut test, id) = animated_cube();
    test.update(|s, _, cx| s.go_to_frame(20., cx));
    let diamond = location_diamond(&mut test);
    record(&mut test);
    test.update(|s, w, cx| s.begin_field(Field::Translation(0), w, cx));
    test.keys("5");
    test.click(diamond);
    test.update(|s, _, _| {
        let keyed = keyed_at(s, id, LOCATION, 20.).map(|keyed| keyed.x);
        assert_eq!(keyed, Some(5.), "{}", s.status);
    });
}

#[test]
fn the_key_diamond_keys_the_value_being_typed() {
    let (mut test, id) = animated_cube();
    test.update(|s, _, cx| s.go_to_frame(20., cx));
    let diamond = location_diamond(&mut test);
    for (typed, value) in [("5", 5.), ("6", 6.)] {
        test.update(|s, w, cx| s.begin_field(Field::Translation(0), w, cx));
        test.keys(typed);
        test.click(diamond);
        test.update(|s, _, _| {
            assert_eq!(s.active_field, None);
            assert_eq!(
                keyed_at(s, id, LOCATION, 20.).map(|keyed| keyed.x),
                Some(value)
            );
        });
    }
    // Text that is no value stays open for correction and keys nothing.
    test.update(|s, w, cx| s.begin_field(Field::Translation(0), w, cx));
    test.keys("7 *");
    test.click(diamond);
    test.update(|s, _, cx| {
        assert!(s.active_field.take().is_some());
        assert_eq!(
            keyed_at(s, id, LOCATION, 20.).map(|keyed| keyed.x),
            Some(6.)
        );
        cx.notify();
    });
    test.click(diamond);
    test.update(|s, _, _| assert_eq!(frames(s, id, LOCATION), [1., 24.]));
}

#[test]
fn the_range_handle_lands_where_it_is_dropped() {
    let (mut test, _) = animated_cube();
    // The handles are at the ruler's foot, above the first row.
    let foot = |s: &Studio, frame| at(s.dock_point(frame, 0)) - Vec2::Y * 17.;
    let (from, to) = test.update(|s, _, _| (foot(s, 120.), foot(s, 60.)));
    drag(&mut test, from, steps(from, to, 20));
    test.update(|s, w, cx| {
        assert_eq!(s.scene.animation.frame_end, 60);
        s.execute(Command::Undo, w, cx);
        assert_eq!(s.scene.animation.frame_end, 120);
    });
    // Held past the edge of the track it stays with the pointer.
    let from = test.update(|s, _, _| foot(s, 120.));
    let held = (0..150).map(|step| from + Vec2::X * (70. + (step % 2) as f32));
    drag(&mut test, from, held);
    test.update(|s, _, _| {
        let end = s.scene.animation.frame_end;
        assert!((120..=140).contains(&end), "the end ran away to {end}");
        s.scene.validate().unwrap();
        s.scene.animation.frame_end = animation::MAX_FRAME as i32;
    });
    // Nor does it pass the last frame a project can have.
    let from = test.update(|s, _, _| foot(s, animation::MAX_FRAME));
    drag(&mut test, from, steps(from, from + Vec2::X * 70., 4));
    test.update(|s, _, _| {
        assert_eq!(s.scene.animation.frame_end, animation::MAX_FRAME as i32);
        s.scene.validate().unwrap();
    });
}

/// A Studio with the animated cube's keys as rows, or its Location X as a
/// curve.
fn animated_rows_or_curve(curves: bool) -> (TestStudio, u64) {
    let (mut test, id) = animated_cube();
    if curves {
        test.update(|s, _, cx| {
            s.anim.dock.show_curve(id, "transform.translation.x", 24.);
            cx.notify();
        });
    }
    (test, id)
}

/// Where the key at `frame` draws in the strip.
fn key_point(s: &Studio, frame: f32) -> Vec2 {
    at(if s.anim.dock.curves {
        s.curve_point("transform.translation.x", frame).unwrap()
    } else {
        s.dock_point(frame, 0)
    })
}

#[test]
fn dragged_keys_land_where_they_are_dropped() {
    for curves in [false, true] {
        // Held past the edge of the track.
        let (mut test, id) = animated_rows_or_curve(curves);
        let (from, edge) = test.update(|s, _, _| (key_point(s, 1.), at(s.dock_point(120., 0)).x));
        let held = (0..150).map(|step| Vec2::new(edge + 60. + (step % 2) as f32, from.y));
        drag(&mut test, from, held);
        test.update(|s, _, _| {
            let last = frames(s, id, LOCATION)[1];
            assert!((121. ..=140.).contains(&last), "the key ran away to {last}");
            s.scene.validate().unwrap();
        });

        // A key beyond the playback range, which it widens the ruler for.
        for to in [60., 110.] {
            let (mut test, id) = animated_rows_or_curve(curves);
            test.update(|s, _, cx| {
                key(&mut s.scene, id, LOCATION, 100., [2.4, 0., 0.]);
                s.scene.animation.frame_end = 48;
                s.invalidate(true, cx);
            });
            let (from, to_x) = test.update(|s, _, _| (key_point(s, 100.), at(s.dock_point(to, 0))));
            drag(&mut test, from, steps(from, Vec2::new(to_x.x, from.y), 40));
            test.update(|s, _, _| assert_eq!(frames(s, id, LOCATION), [1., 24., to]));
        }

        // At the last frame a project can have, a move stops.
        let (mut test, id) = animated_rows_or_curve(curves);
        test.update(|s, _, cx| {
            key(&mut s.scene, id, LOCATION, 900_000., [2.4, 0., 0.]);
            s.invalidate(true, cx);
        });
        let from = test.update(|s, _, _| key_point(s, 900_000.));
        drag(&mut test, from, steps(from, from + Vec2::X * 400., 4));
        test.update(|s, _, _| {
            assert_eq!(frames(s, id, LOCATION), [1., 24., animation::MAX_FRAME]);
            s.scene.validate().unwrap();
        });
    }
}

#[test]
fn a_material_edit_in_the_node_editor_pauses_what_would_undo_it() {
    use crate::material_editor::ColorTarget;
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    for (frame, value) in [(1., 0.2), (100., 0.4)] {
        let options = KeyOptions::default();
        animation::insert_key(
            &mut scene,
            id,
            "material.base_color.r",
            frame,
            value,
            options,
        )
        .unwrap();
    }
    let mut test = TestStudio::open(scene);
    let material = test.update(|s, _, _| {
        s.select_objects([id].into(), Some(id));
        s.active_material_id().unwrap()
    });
    // No curve drives the emission colour: playback goes on.
    for (value, color, playing) in [
        ("emission_color", [0., 1., 0.], true),
        ("base_color", [0.9, 0., 0.], false),
    ] {
        play(&mut test);
        test.update(|s, _, cx| {
            let target = ColorTarget::Material(value);
            assert!(s.set_color(material, target, color, true, cx), "{value}");
            assert_eq!(s.is_playing(), playing, "{value}");
        });
        play_for(&mut test, 64);
        test.update(|s, _, _| {
            let shown = &s.scene.material(material).unwrap().material;
            let shown = match value {
                "base_color" => shown.base_color,
                _ => shown.emission_color,
            };
            assert_eq!(shown.to_array(), color, "{value} was written back");
            assert_eq!(s.is_playing(), playing, "{value}");
            s.stop_playback();
        });
    }
}

#[test]
fn the_range_can_be_typed() {
    let (mut test, _) = animated_cube();
    let tab = test.update(|s, _, _| s.panels.tab);
    type_field(&mut test, Field::Prop(Prop::Range(RangeProp::End)), "480");
    type_field(&mut test, Field::Prop(Prop::Range(RangeProp::Start)), "500");
    test.update(|s, w, cx| {
        let animation = &s.scene.animation;
        assert_eq!((animation.frame_start, animation.frame_end), (1, 480));
        assert!(s.active_field.take().is_some(), "{}", s.status);
        assert!(s.panels.tab == tab, "typing the range turned the inspector");
        s.execute(Command::Undo, w, cx);
        assert_eq!(s.scene.animation.frame_end, 120);
    });
}

#[test]
fn undoing_a_key_move_picks_no_other_key() {
    // Sculpt mode has an Undo of its own.
    for sculpting in [false, true] {
        let (mut test, id) = animated_cube();
        test.update(|s, _, cx| {
            key(&mut s.scene, id, LOCATION, 12., [0.5; 3]);
            s.invalidate(true, cx);
            if sculpting {
                s.enter_sculpt(cx);
            }
        });
        let (from, to) =
            test.update(|s, _, _| (at(s.dock_point(12., 0)), at(s.dock_point(24., 0))));
        drag(&mut test, from, steps(from, to, 6));
        test.update(|s, w, cx| {
            assert_eq!(s.is_sculpting(), sculpting);
            assert_eq!(frames(s, id, LOCATION), [1., 24.]);
            assert_eq!(s.anim.dock.selection.len(), 3);
            s.execute(Command::Undo, w, cx);
            assert_eq!(frames(s, id, LOCATION), [1., 12., 24.]);
            assert!(s.anim.dock.selection.is_empty());
        });
    }
}
