//! An agent's tools and a restored session, in a whole Studio that the user
//! is working in.
use super::agent::{InteractionMode, NamedView, StudioHandle};
use super::{Command, EditMode};
use crate::sculpt::SculptCommand;
use crate::testing::{NONE, TestStudio};
use anyhow::Result;
use glam::{Vec2, Vec3};
use gpui::{App, MouseButton};
use supersolid_core::{LengthUnit, Primitive, Scene, SectionView, Units};

const LEFT: MouseButton = MouseButton::Left;

/// A Studio with one selected sphere in view, and where its middle is drawn.
fn studio() -> (TestStudio, u64, Vec2) {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    let mut studio = TestStudio::open(scene);
    let middle = studio.update(|s, w, cx| {
        s.select_objects([id].into_iter().collect(), Some(id));
        s.execute(Command::FrameSelected, w, cx);
        let transform = s.scene.world_transform(id).unwrap();
        transform.transform_point3(Vec3::ZERO)
    });
    let middle = studio.at(middle);
    (studio, id, middle)
}

fn toggle_sculpt(studio: &mut TestStudio) {
    studio.update(|s, w, cx| s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx));
}

fn positions(studio: &mut TestStudio, id: u64) -> Vec<Vec3> {
    studio.update(|s, _, _| s.scene.object_mesh(id).unwrap().positions.clone())
}

/// Press at `at` and draw to the right, keeping the button down.
fn press_and_drag(studio: &mut TestStudio, at: Vec2) {
    studio.press(at, LEFT, NONE);
    for step in 1..=8 {
        studio.drag(at + Vec2::X * 5. * step as f32, Some(LEFT), NONE);
    }
}

/// Call an agent's tool as the page does, between two updates of the Studio.
fn agent<R: 'static>(
    studio: &mut TestStudio,
    call: impl FnOnce(StudioHandle, &mut App) -> R + 'static,
) -> R {
    let (sender, receiver) = std::sync::mpsc::channel();
    studio.update(|_, window, cx| {
        let handle = StudioHandle::new(window.window_handle().downcast().unwrap());
        cx.defer(move |cx| sender.send(call(handle, cx)).unwrap());
    });
    receiver.recv().unwrap()
}

/// Try everything an agent can do that ends a gesture, and see each refused.
fn refuses_all(studio: &mut TestStudio, doing: &str) {
    type Tool = fn(StudioHandle, &mut App) -> Result<()>;
    let tools: [(&str, Tool); 5] = [
        ("undo", |s, cx| s.undo(cx).map(drop)),
        ("redo", |s, cx| s.redo(cx).map(drop)),
        ("set_mode", |s, cx| {
            s.set_mode(cx, InteractionMode::Object).map(drop)
        }),
        ("frame_all", |s, cx| s.frame_all(cx)),
        ("set_view", |s, cx| {
            s.set_view(cx, Some(NamedView::Top), None, None)
        }),
    ];
    for (name, tool) in tools {
        let error = agent(studio, tool).err().map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some(format!("The user is {doing}; try again when they finish").as_str()),
            "{name}"
        );
    }
}

#[test]
fn an_agents_undo_leaves_the_stroke_in_progress_alone() {
    let (mut studio, id, middle) = studio();
    toggle_sculpt(&mut studio);
    let round = positions(&mut studio, id);
    press_and_drag(&mut studio, middle);
    studio.release(middle, LEFT, NONE);
    let first = positions(&mut studio, id);
    assert_ne!(first, round);

    press_and_drag(&mut studio, middle);
    refuses_all(&mut studio, "sculpting");
    studio.release(middle, LEFT, NONE);
    assert_ne!(
        positions(&mut studio, id),
        first,
        "the second stroke is gone"
    );

    assert!(agent(&mut studio, |s, cx| s.undo(cx)).unwrap());
    assert!(positions(&mut studio, id) == first);
}

#[test]
fn an_agents_undo_leaves_a_move_in_progress_alone() {
    let (mut studio, id, middle) = studio();
    let at = |studio: &mut TestStudio| {
        studio.update(|s, _, _| s.scene.object(id).unwrap().transform.translation)
    };
    let start = at(&mut studio);
    studio.drag(middle, None, NONE);
    studio.keys("g");
    studio.drag(middle + Vec2::X * 80., None, NONE);
    refuses_all(&mut studio, "transforming objects");
    studio.click(middle + Vec2::X * 80.);
    studio.update(|s, _, _| assert!(s.transform_drag.is_none()));
    assert_ne!(at(&mut studio), start);
    assert!(agent(&mut studio, |s, cx| s.undo(cx)).unwrap());
    assert_eq!(at(&mut studio), start);
}

#[test]
fn a_restored_session_ends_the_open_mode() {
    for mode in ["sculpt", "d", "tab"] {
        let (mut studio, id, middle) = studio();
        match mode {
            "sculpt" => toggle_sculpt(&mut studio),
            key => studio.keys(key),
        }
        studio.update(|s, _, cx| {
            let open = s.is_sculpting() || s.is_drawing() || s.edit_mode.is_component();
            assert!(open, "{mode} opened nothing: {}", s.status);
            // Looking around in a mode is not work that a restore would lose.
            assert!(s.is_untouched());
            // The same id is another object here.
            let mut stored = Scene::empty();
            assert_eq!(stored.add(Primitive::Cube), id);
            stored.camera = s.scene.camera;
            s.adopt_restored_scene(stored, "bracket", &[], true, cx);
            assert!(!s.is_sculpting() && !s.is_drawing(), "{mode} is still open");
            assert_eq!(s.edit_mode, EditMode::Object);
        });
        let cube = positions(&mut studio, id);
        press_and_drag(&mut studio, middle);
        studio.release(middle, LEFT, NONE);
        assert!(positions(&mut studio, id) == cube, "{mode}");
    }
}

#[test]
fn a_session_is_not_restored_over_what_the_user_has_begun() {
    let (mut studio, _, middle) = studio();
    toggle_sculpt(&mut studio);
    press_and_drag(&mut studio, middle);
    assert!(!studio.update(|s, _, _| s.is_untouched()));
}

#[test]
fn undoing_an_opened_scene_brings_back_units_sizes_and_the_section() {
    let own = |studio: &mut TestStudio| {
        studio.update(|s, _, _| (s.scene.units, s.scene.parameters.clone(), s.scene.section))
    };
    let (mut studio, _, _) = studio();
    let inches = Units::new(LengthUnit::Inch);
    studio.update(|s, _, _| {
        s.scene.units = inches;
        s.scene.parameters.add("wall", "1/8", inches).unwrap();
        s.scene.section = SectionView::new(Vec3::ZERO, Vec3::X);
    });
    let mine = own(&mut studio);
    let mut other = Scene::new_document();
    other.parameters.add("lip", "3", other.units).unwrap();
    other.section = SectionView::new(Vec3::ONE, Vec3::Y);
    let theirs = (other.units, other.parameters.clone(), other.section);
    let bytes = other.to_bytes().unwrap();
    agent(&mut studio, move |handle, cx| {
        handle.load_scene(cx, &bytes, None).unwrap()
    });
    assert!(own(&mut studio) == theirs);
    // Orbiting is no edit, so the camera stays while the rest goes back.
    let yaw = studio.update(|s, _, _| {
        s.scene.camera.yaw += 0.5;
        s.scene.camera.yaw
    });
    studio.keys("secondary-z");
    assert!(own(&mut studio) == mine);
    assert_eq!(studio.update(|s, _, _| s.scene.camera.yaw), yaw);
    studio.keys("secondary-shift-z");
    assert!(own(&mut studio) == theirs);
}

/// An agent takes its picture when the view has settled. A frame drawn
/// smaller while the view moves is not the one it waits for.
#[test]
fn a_smaller_frame_of_a_moving_view_has_not_settled() {
    use supersolid_render::Frame;
    let (mut studio, _, _) = studio();
    let shown = |studio: &mut TestStudio, slow: bool| {
        studio.update(|s, _, cx| {
            let (width, height) = (s.settings.width, s.settings.height);
            if slow {
                let pixels = u64::from(width) * u64::from(height);
                s.pacing.measured(s.settings.mode, pixels, 40.);
                for frame in [2., 3.] {
                    s.go_to_frame(frame, cx);
                }
            }
            s.submit_render();
            let request = s.request();
            let (width, height) = (request.settings.width, request.settings.height);
            let rgba = vec![0; width as usize * height as usize * 4];
            let frame = Frame::from_rgba(width, height, rgba, 1, 1.);
            s.accept_frame((request.generation, frame, None), cx);
        });
        agent(studio, |s, cx| s.viewport_status(cx)).unwrap()
    };
    let full = shown(&mut studio, false);
    assert!(full.settled, "{full:?}");
    let moving = shown(&mut studio, true);
    assert!(moving.width < full.width && moving.samples > 0);
    assert!(!moving.settled, "{moving:?}");
}

#[test]
fn an_open_question_keeps_the_keyboard_when_an_agent_acts() {
    let new = crate::startup::studio_scene().objects.len();
    for (keys, objects) in [("escape", 2), ("tab enter", new)] {
        let (mut studio, _, _) = studio();
        studio.update(|s, w, cx| {
            crate::ui::ask_in_window(cx);
            s.execute(Command::Add(Primitive::Cube), w, cx);
            s.execute(Command::New, w, cx);
            assert!(w.has_active_prompt());
        });
        agent(&mut studio, |s, cx| s.frame_all(cx)).unwrap();
        studio.keys(keys);
        studio.update(|s, w, _| {
            assert!(!w.has_active_prompt(), "{keys} did not answer the question");
            assert_eq!(s.edit_mode, EditMode::Object, "{keys} reached the Studio");
            assert_eq!(s.scene.objects.len(), objects, "{keys}");
        });
    }
}
