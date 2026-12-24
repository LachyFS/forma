//! Pointer and keyboard input through the whole window, as platforms send it.
use super::EditMode;
use crate::app::{Command, Field, Studio, Tool};
use crate::edit_tools::tool::ToolKind;
use crate::testing::{CTRL, NONE, TestStudio};
use crate::ui::{Anchor, InspectorTab, MenuKind, PanelSection};
use glam::{Vec2, Vec3};
use gpui::{Modifiers, MouseButton};
use std::collections::BTreeSet;
use supersolid_core::modifiers::SubdivisionModifier;
use supersolid_core::{MeshElement, Modifier, ModifierKind, Primitive, Scene};

const LEFT: Option<MouseButton> = Some(MouseButton::Left);

/// One cube at the origin, selected.
fn cube() -> (TestStudio, u64) {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    let mut test = TestStudio::open(scene);
    test.update(|s, _, cx| {
        s.select_objects([id].into(), Some(id));
        s.invalidate(false, cx);
    });
    (test, id)
}

/// Two cubes side by side, clear of each other on screen.
fn pair() -> (TestStudio, u64, u64) {
    let mut scene = Scene::empty();
    let a = scene.add(Primitive::Cube);
    let b = scene.add(Primitive::Cube);
    scene.object_mut(a).unwrap().transform.translation = Vec3::new(-2., 0., 0.);
    scene.object_mut(b).unwrap().transform.translation = Vec3::new(2., 0., 0.);
    (TestStudio::open(scene), a, b)
}

fn location(test: &mut TestStudio, id: u64) -> Vec3 {
    test.update(|s, _, _| s.scene.object(id).unwrap().transform.translation)
}

fn dragging(test: &mut TestStudio) -> bool {
    test.update(|s, _, _| s.transform_drag.is_some())
}

/// Turn on the move gizmo and return a point on its X arrow.
fn move_handle(test: &mut TestStudio) -> Vec2 {
    test.update(|s, _, cx| {
        s.tool = Tool::Move;
        cx.notify();
    });
    let along = test.update(|s, _, _| {
        let center = s.selection_center().unwrap();
        let depth = -s.scene.camera.view_matrix().transform_point3(center).z;
        center + Vec3::X * depth * 0.105 * 0.7
    });
    test.at(along)
}

/// The face of a cube whose outward normal is `normal`.
fn cube_face(s: &Studio, id: u64, normal: Vec3) -> usize {
    let mesh = s.scene.cage_instance(id).unwrap().mesh;
    (0..mesh.faces.len())
        .find(|face| mesh.face_normal(*face).dot(normal) > 0.99)
        .unwrap()
}

fn faces(indices: impl IntoIterator<Item = usize>) -> BTreeSet<MeshElement> {
    indices.into_iter().map(MeshElement::Face).collect()
}

/// GPUI on macOS sends Ctrl and the left button as a right button without
/// Ctrl; a real right button arrives with it.
#[test]
fn a_ctrl_click_confirms_a_move_and_a_right_click_still_cancels() {
    let (mut test, id) = cube();
    let center = test.at(Vec3::ZERO);
    test.drag(center, None, NONE);
    test.keys("g");
    test.hold(CTRL);
    test.drag(center + Vec2::new(90., 10.), None, CTRL);
    test.press(center + Vec2::new(90., 10.), MouseButton::Right, NONE);
    assert!(!dragging(&mut test));
    assert_eq!(test.status(), "Move applied");
    let moved = location(&mut test, id);
    assert_ne!(moved, Vec3::ZERO);
    assert_eq!(moved, moved.round(), "Ctrl snaps to whole metres");

    test.keys("g");
    test.drag(center, None, CTRL);
    test.press(center, MouseButton::Right, CTRL);
    assert_eq!(test.status(), "Operation cancelled");
    assert_eq!(location(&mut test, id), moved);
}

#[test]
fn ctrl_snaps_a_move_whose_pointer_is_already_still() {
    // Command snaps too, whichever of the two the platform's shortcuts use.
    let command = Modifiers {
        control: false,
        platform: true,
        ..CTRL
    };
    for snap in [CTRL, command] {
        let (mut test, id) = cube();
        let center = test.at(Vec3::ZERO);
        test.drag(center, None, NONE);
        test.keys("g");
        let end = center + Vec2::new(83., 0.);
        test.drag(end, None, NONE);
        let free = location(&mut test, id);
        assert_ne!(free, free.round());
        test.hold(snap);
        let snapped = location(&mut test, id);
        assert_eq!(snapped, snapped.round(), "{snap:?}");
        test.hold(NONE);
        assert_eq!(location(&mut test, id), free, "{snap:?}");
        // The click commits what is on screen.
        test.hold(snap);
        test.press(end, MouseButton::Left, snap);
        test.release(end, MouseButton::Left, snap);
        assert!(test.update(|s, _, _| s.transform_drag.is_none()));
        assert_eq!(location(&mut test, id), snapped, "{snap:?}");
    }
}

#[test]
fn ctrl_drag_subtracts_from_a_box_selection() {
    let (mut test, a, b) = pair();
    test.keys("a");
    assert_eq!(test.update(|s, _, _| s.selected_ids()), [a, b].into());
    let corner = test.at(Vec3::new(-2., 0., 0.)) - Vec2::splat(20.);
    test.keys("b");
    test.hold(CTRL);
    test.drag(corner, None, CTRL);
    test.press(corner, MouseButton::Right, NONE);
    test.drag(corner + Vec2::splat(40.), LEFT, CTRL);
    test.release(corner + Vec2::splat(40.), MouseButton::Right, NONE);
    assert_eq!(test.update(|s, _, _| s.selected_ids()), [b].into());
    assert_eq!(test.status(), "1 object selected");
}

#[test]
fn a_ctrl_stroke_sculpts() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    let mut test = TestStudio::open(scene);
    test.update(|s, w, cx| {
        s.select_objects([id].into(), Some(id));
        s.execute(Command::Sculpt(crate::sculpt::SculptCommand::Toggle), w, cx);
    });
    let center = test.at(Vec3::ZERO);
    test.hold(CTRL);
    test.drag(center, None, CTRL);
    test.press(center, MouseButton::Right, NONE);
    let stroking = |s: &mut Studio| s.sculpt.session.as_ref().unwrap().stroke.is_some();
    assert!(test.update(|s, _, _| stroking(s)));
    test.release(center, MouseButton::Right, NONE);
    assert!(!test.update(|s, _, _| stroking(s)));
}

#[test]
fn a_gizmo_drag_ends_with_its_button_whatever_is_held() {
    let (mut test, id) = cube();
    let start = move_handle(&mut test);
    let end = start + Vec2::new(70., 0.);
    // Ctrl went down during the drag, so macOS renames only the release.
    test.press(start, MouseButton::Left, NONE);
    test.drag(end, LEFT, NONE);
    let free = location(&mut test, id);
    assert_ne!(free, free.round());
    test.hold(CTRL);
    // The pointer is still, and macOS repeats its last motion as it was.
    test.drag(end, LEFT, NONE);
    let placed = location(&mut test, id);
    assert_ne!(placed, Vec3::ZERO);
    assert_eq!(placed, placed.round(), "the snap stays");
    test.release(end, MouseButton::Right, NONE);
    assert!(!dragging(&mut test));
    assert_eq!(location(&mut test, id), placed);
    test.hold(NONE);
    test.drag(start, None, NONE);
    assert_eq!(location(&mut test, id), placed);

    // A key pressed during the drag turns hovering off until the next motion.
    let start = move_handle(&mut test);
    test.press(start, MouseButton::Left, NONE);
    test.drag(start + Vec2::new(40., 0.), LEFT, NONE);
    test.keys("x");
    test.release(start + Vec2::new(40., 0.), MouseButton::Left, NONE);
    assert!(!dragging(&mut test));

    // Outside the window.
    let start = move_handle(&mut test);
    test.press(start, MouseButton::Left, NONE);
    test.drag(start + Vec2::new(40., 0.), LEFT, NONE);
    test.release(Vec2::splat(-30.), MouseButton::Left, NONE);
    assert!(!dragging(&mut test));
}

/// While a button is held, GPUI on macOS sends the last motion again every
/// 16 ms with the modifiers it had then, whatever happened to the keys since.
#[test]
fn a_repeated_motion_does_not_change_which_keys_are_held() {
    // Ctrl let go of during a drag: a right click after it is a right click.
    let (mut test, id) = cube();
    let start = move_handle(&mut test);
    let end = start + Vec2::new(70., 0.);
    test.press(start, MouseButton::Left, NONE);
    test.hold(CTRL);
    test.drag(end, LEFT, CTRL);
    let snapped = location(&mut test, id);
    assert_eq!(snapped, snapped.round());
    test.hold(NONE);
    test.drag(end, LEFT, CTRL);
    let free = location(&mut test, id);
    assert_ne!(free, free.round());
    test.release(end, MouseButton::Left, NONE);
    test.press(end, MouseButton::Right, NONE);
    assert!(!dragging(&mut test));
    assert!(test.update(|s, _, _| matches!(s.navigation, Some((MouseButton::Right, _)))));

    // A sculpt stroke ends with its button though Ctrl went down after it.
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    let mut test = TestStudio::open(scene);
    test.update(|s, w, cx| {
        s.select_objects([id].into(), Some(id));
        s.execute(Command::Sculpt(crate::sculpt::SculptCommand::Toggle), w, cx);
    });
    let end = test.at(Vec3::ZERO) + Vec2::splat(12.);
    let stroking = |s: &mut Studio| s.sculpt.session.as_ref().unwrap().stroke.is_some();
    test.press(end - 12., MouseButton::Left, NONE);
    test.drag(end, LEFT, NONE);
    test.hold(CTRL);
    test.drag(end, LEFT, NONE);
    assert!(test.update(|s, _, _| stroking(s)));
    test.release(end, MouseButton::Right, NONE);
    assert!(!test.update(|s, _, _| stroking(s)));
}

/// The same while a line is drawn by dragging: Ctrl places its end freely.
#[test]
fn ctrl_frees_the_end_of_a_line_being_dragged() {
    use crate::sketch::DrawCommand;
    let (mut test, _) = cube();
    test.update(|s, w, cx| {
        s.execute(Command::Draw(DrawCommand::NewGroundSketch), w, cx);
        s.complete_camera_animation(cx);
    });
    let start = test.update(|s, _, _| super::mouse_point(s.bounds.get().center())) + 60.;
    // Nearly level with the start, which draws the end into line with it.
    let end = start + Vec2::new(150., 2.);
    let offset = |s: &mut Studio| {
        let pointer = s.sketch.session.as_ref().unwrap().pointer.as_ref().unwrap();
        pointer.snap.point.distance(pointer.raw)
    };
    test.press(start, MouseButton::Left, NONE);
    test.drag(end, LEFT, NONE);
    assert!(test.update(|s, _, _| offset(s)) > 0.);
    test.hold(CTRL);
    assert_eq!(test.update(|s, _, _| offset(s)), 0.);
    test.drag(end, LEFT, NONE);
    assert_eq!(test.update(|s, _, _| offset(s)), 0.);
}

#[test]
fn a_drag_whose_release_never_arrived_ends_on_the_next_motion() {
    let (mut test, id) = cube();
    let start = move_handle(&mut test);
    test.press(start, MouseButton::Left, NONE);
    test.drag(start + Vec2::new(60., 0.), LEFT, NONE);
    let placed = location(&mut test, id);
    test.drag(start + Vec2::new(200., 80.), None, NONE);
    assert!(!dragging(&mut test));
    assert_eq!(location(&mut test, id), placed);

    let corner = test.at(placed) - Vec2::splat(60.);
    test.keys("alt-a b");
    test.press(corner, MouseButton::Left, NONE);
    test.drag(corner + Vec2::splat(120.), LEFT, NONE);
    test.drag(corner, None, NONE);
    test.update(|s, _, _| {
        assert!(s.box_select.is_none());
        assert_eq!(s.selected_ids(), [id].into());
    });
}

/// A value the transform refuses has nothing holding it once the button is
/// up, so it must not follow the pointer until the next click.
#[test]
fn a_refused_gizmo_drag_is_cancelled_when_its_button_comes_up() {
    let (mut test, id) = cube();
    let start = move_handle(&mut test);
    test.press(start, MouseButton::Left, NONE);
    test.drag(start + Vec2::new(60., 0.), LEFT, NONE);
    test.keys("2 (");
    test.release(start + Vec2::new(60., 0.), MouseButton::Left, NONE);
    assert!(!dragging(&mut test));
    assert_eq!(location(&mut test, id), Vec3::ZERO);
    let status = test.status();
    assert!(
        status.starts_with("Cancelled · Enter a distance"),
        "{status}"
    );
}

#[test]
fn drags_follow_the_pointer_out_of_the_viewport() {
    let (mut test, id) = cube();
    let (yaw, right) =
        test.update(|s, _, _| (s.scene.camera.yaw, f32::from(s.bounds.get().right())));
    let start = test.at(Vec3::ZERO);
    let middle = Some(MouseButton::Middle);
    test.press(start, MouseButton::Middle, NONE);
    let mut at = start;
    // Over the inspector, back, and out again: every pixel counts once.
    for x in [
        right - 10.,
        right + 60.,
        right + 200.,
        right + 80.,
        right + 120.,
    ] {
        at = Vec2::new(x, start.y);
        test.drag(at, middle, NONE);
        let mut expected = supersolid_core::Camera {
            yaw,
            ..Default::default()
        };
        expected.orbit(at - start);
        let turned = test.update(|s, _, _| s.scene.camera.yaw);
        let expected = expected.yaw;
        assert!(
            (turned - expected).abs() < 1e-3,
            "{turned} not {expected} at {x}"
        );
    }
    test.release(at, MouseButton::Middle, NONE);
    assert!(test.update(|s, _, _| s.navigation.is_none()));

    let start = move_handle(&mut test);
    test.press(start, MouseButton::Left, NONE);
    test.drag(Vec2::new(right + 40., start.y), LEFT, NONE);
    let near = location(&mut test, id);
    test.drag(Vec2::new(right + 140., start.y), LEFT, NONE);
    let far = location(&mut test, id);
    assert!((far - near).length() > 0.1, "{near} {far}");
    test.release(Vec2::new(right + 140., start.y), MouseButton::Left, NONE);
    assert!(!dragging(&mut test));
}

#[test]
fn a_typed_value_is_applied_by_whatever_the_user_does_next() {
    let (mut test, id) = cube();
    let entry = |test: &mut TestStudio, axis: usize, text: &str| {
        test.update(|s, w, cx| {
            // A cube moved away from a click is deselected by it.
            s.select_objects([id].into(), Some(id));
            s.begin_field(Field::Translation(axis), w, cx);
        });
        test.keys(text);
    };
    let center = test.at(Vec3::ZERO);

    entry(&mut test, 0, "2 . 5");
    test.click(center);
    assert_eq!(location(&mut test, id), Vec3::new(2.5, 0., 0.));

    entry(&mut test, 1, "3");
    test.update(|s, w, cx| s.execute(Command::ToggleGrid, w, cx));
    assert_eq!(location(&mut test, id).y, 3.);

    entry(&mut test, 2, "4");
    test.update(|s, _, cx| s.set_inspector_tab(InspectorTab::Render, cx));
    assert_eq!(location(&mut test, id).z, 4.);

    entry(&mut test, 0, "5");
    test.update(|s, _, cx| s.toggle_section(PanelSection::Transform, cx));
    assert_eq!(location(&mut test, id).x, 5.);

    entry(&mut test, 0, "6");
    test.update(|s, _, cx| s.open_menu(MenuKind::Add, Anchor::ToolRail, cx));
    assert_eq!(location(&mut test, id).x, 6.);
    test.keys("escape");

    // Undo takes back the value just typed, not the edit before it.
    entry(&mut test, 0, "7");
    test.update(|s, w, cx| s.execute(Command::Undo, w, cx));
    assert_eq!(location(&mut test, id).x, 6.);

    // Only Esc drops a value.
    entry(&mut test, 0, "8 escape");
    test.click(center);
    assert_eq!(location(&mut test, id).x, 6.);

    // Text that is no value does not stay open.
    entry(&mut test, 0, "9 . .");
    test.click(center);
    assert_eq!(location(&mut test, id).x, 6.);
    test.update(|s, _, _| assert!(s.active_field.is_none()));
}

/// The click or command that follows has a message of its own. Without the
/// reason beside it the typed text would vanish unexplained.
#[test]
fn text_that_is_no_value_is_explained_when_it_goes_away() {
    let (mut test, _) = cube();
    let refused = "Value not applied · Enter a distance expression, e.g. 25mm, 1/8in or 1m+2cm";
    let mistype = |test: &mut TestStudio| {
        test.update(|s, w, cx| s.begin_field(Field::Translation(0), w, cx));
        test.keys("9 . .");
    };
    let center = test.at(Vec3::ZERO);

    mistype(&mut test);
    test.click(center);
    assert_eq!(test.status(), format!("{refused} · 1 object selected"));
    test.update(|s, _, _| assert!(s.active_field.is_none()));

    mistype(&mut test);
    test.update(|s, w, cx| s.execute(Command::Duplicate, w, cx));
    assert_eq!(
        test.status(),
        format!(
            "{refused} · {}",
            crate::apply_hint!("Duplicate · Move the copy")
        )
    );
    test.keys("escape");

    // Nothing else to say, and said once.
    mistype(&mut test);
    test.update(|s, _, cx| s.set_inspector_tab(InspectorTab::Render, cx));
    assert_eq!(test.status(), refused);
    test.update(|s, w, cx| s.execute(Command::ToggleMeasurements, w, cx));
    let status = test.status();
    assert!(!status.contains("not applied"), "{status}");
}

/// An import that finishes, or an agent, can select another object while a
/// value is being typed for this one.
#[test]
fn a_value_typed_for_one_object_never_reaches_another() {
    let (mut test, a, b) = pair();
    let select = |test: &mut TestStudio, id: u64| {
        test.update(|s, _, _| s.select_objects([id].into(), Some(id)));
    };
    let open = |test: &mut TestStudio, field: Field| {
        test.update(|s, w, cx| s.begin_field(field, w, cx));
    };
    select(&mut test, a);
    open(&mut test, Field::Translation(1));
    test.keys("5");
    select(&mut test, b);
    test.keys("enter");
    assert_eq!(location(&mut test, a).y, 0.);
    assert_eq!(location(&mut test, b).y, 0.);
    let status = test.status();
    assert!(
        status.starts_with("Value not applied · The selection changed"),
        "{status}"
    );

    // Opening the same field again starts from the new object's value.
    select(&mut test, a);
    open(&mut test, Field::Translation(0));
    test.keys("5");
    select(&mut test, b);
    open(&mut test, Field::Translation(0));
    test.update(|s, _, _| assert_eq!(s.active_field.as_ref().unwrap().1, "2"));
    test.keys("escape");

    // A value of the scene has no object to miss.
    open(&mut test, Field::WorldStrength);
    test.keys("3");
    select(&mut test, a);
    test.keys("enter");
    assert_eq!(test.update(|s, _, _| s.scene.world.strength), 3.);

    // Another project counts its objects from the same number.
    open(&mut test, Field::Translation(1));
    test.keys("5");
    test.update(|s, _, cx| {
        let mut scene = Scene::empty();
        assert_eq!(scene.add(Primitive::Cube), a);
        s.adopt_restored_scene(scene, "Restored", &[], false, cx);
        assert_eq!(s.selected, Some(a));
    });
    test.keys("enter");
    assert_eq!(location(&mut test, a).y, 0.);
}

/// A press in the UV editor selects other faces; the median being typed is
/// for the ones selected before it.
#[test]
fn a_press_in_the_uv_editor_applies_a_typed_median_first() {
    use crate::edit_tools::ModelField;
    let (mut test, id) = cube();
    test.update(|s, w, cx| {
        s.edit_mode = EditMode::Face;
        s.model.uv.open = true;
        let top = cube_face(s, id, Vec3::Z);
        s.set_components(faces([top]));
        s.begin_field(Field::Model(ModelField::Median(2)), w, cx);
    });
    test.keys("3");
    let canvas = test.update(|s, _, _| super::mouse_point(s.model.uv.bounds.get().center()));
    test.press(canvas, MouseButton::Left, NONE);
    let height = test.update(|s, _, _| {
        let mesh = s.scene.object_mesh(id).unwrap();
        mesh.positions.iter().map(|p| p.z).fold(f32::MIN, f32::max)
    });
    assert_eq!(height, 3.);
}

#[test]
fn a_click_applies_a_tool_with_the_value_just_typed() {
    let (mut test, _) = cube();
    let start = |s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>| {
        s.edit_mode = EditMode::Edge;
        let edges = s.all_components();
        s.set_components(edges);
        s.start_model_tool(ToolKind::Bevel, w, cx);
    };
    let center = test.at(Vec3::ZERO);
    test.drag(center, None, NONE);
    test.update(start);
    test.keys("0 . 2");
    test.click(center + Vec2::new(30., 0.));
    test.update(|s, _, _| {
        assert!(s.model.tool.is_none());
        assert_eq!(s.model.last.as_ref().unwrap().params.width, 0.2);
    });

    // Text that is no value keeps the tool and the field, to be corrected.
    test.update(|s, w, cx| s.execute(Command::Undo, w, cx));
    test.update(start);
    test.keys("0 . .");
    test.click(center);
    test.update(|s, w, cx| {
        assert!(s.model.tool.is_some() && s.active_field.is_some());
        s.execute(
            Command::Model(crate::edit_tools::ModelCommand::ToolDone),
            w,
            cx,
        );
        assert!(s.model.tool.is_some() && s.active_field.is_some());
    });
    // A right click still cancels it.
    test.press(center, MouseButton::Right, NONE);
    test.update(|s, _, _| assert!(s.model.tool.is_none() && s.active_field.is_none()));
}

#[test]
fn picking_another_mesh_in_edit_mode_leaves_the_first_one_behind() {
    let (mut test, a, b) = pair();
    let (at_a, at_b) = (
        test.at(Vec3::new(-2., 0., 1.)),
        test.at(Vec3::new(2., 0., 1.)),
    );
    test.click(at_a);
    assert_eq!(test.status(), "1 object selected");
    test.keys("tab");
    test.click(at_b);
    test.update(|s, _, _| {
        assert_eq!(s.selected, Some(b));
        assert_eq!(s.component_elements(), faces([cube_face(s, b, Vec3::Z)]));
    });
    test.keys("tab");
    assert_eq!(test.update(|s, _, _| s.selected_ids()), [b].into());
    test.keys("backspace");
    assert_eq!(test.status(), "1 object deleted");
    test.update(|s, _, _| {
        assert!(s.scene.object(a).is_some());
        assert!(s.scene.object(b).is_none());
    });
}

/// Edit mode changes the base mesh, so a click on a subdivided cube selects
/// the cube's face under the pointer, not the one that shares an index with
/// the small face it hit.
#[test]
fn a_mesh_with_modifiers_is_picked_by_its_base_faces() {
    let (mut test, a, b) = pair();
    test.update(|s, _, cx| {
        let subdivision = Modifier::new(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 1,
            ..Default::default()
        }));
        s.scene.add_modifier(b, subdivision).unwrap();
        s.select_objects([a].into(), Some(a));
        s.edit_mode = EditMode::Face;
        // Both cubes show the same three faces, none of them edge on.
        s.scene.camera.orthographic = true;
        s.scene.camera.yaw = 0.8;
        s.scene.camera.pitch = 0.6;
        s.invalidate(true, cx);
    });
    for normal in [Vec3::X, Vec3::Y, Vec3::Z] {
        let (on_a, on_b) = (
            test.at(Vec3::new(-2., 0., 0.) + normal),
            test.at(Vec3::new(2., 0., 0.) + normal),
        );
        // The plain cube first, so the subdivided one is not active yet.
        test.click(on_a);
        test.update(|s, _, _| {
            assert_eq!(s.selected, Some(a), "{normal}");
            assert_eq!(s.component_elements(), faces([cube_face(s, a, normal)]));
        });
        test.click(on_b);
        test.update(|s, _, _| {
            assert_eq!(s.selected, Some(b), "{normal}");
            assert_eq!(s.component_elements(), faces([cube_face(s, b, normal)]));
        });
    }
    // Beside both, nothing.
    let beside = test.at(Vec3::new(0., -2.5, 0.));
    test.click(beside);
    test.update(|s, _, _| assert!(s.component_elements().is_empty()));
}

#[test]
fn framing_a_part_being_edited_centres_what_is_selected() {
    let mut test = TestStudio::open(supersolid_core::studio::studio_scene());
    let id = test.update(|s, _, _| crate::startup::hero(&s.scene).unwrap());
    test.update(|s, _, cx| s.enter_part_edit(id, EditMode::Face, cx));
    let bounds = |s: &Studio, group: Option<u32>| {
        let object = s.scene.mesh_instance(id).unwrap();
        super::WorldBounds::from_points(
            object
                .mesh
                .faces
                .iter()
                .zip(&object.mesh.groups)
                .filter(|(_, g)| group.is_none_or(|group| **g == group))
                .flat_map(|(face, _)| face)
                .map(|i| {
                    object
                        .world_transform
                        .transform_point3(object.mesh.positions[*i as usize])
                }),
        )
        .unwrap()
    };
    let centred = |s: &Studio, group| {
        let bounds = bounds(s, group);
        (s.scene.camera.target - (bounds.min + bounds.max) * 0.5).length() < 1e-3
    };
    test.keys("f");
    assert_eq!(test.status(), "Selection framed");
    let whole = test.update(|s, _, _| {
        assert!(centred(s, None));
        s.scene.camera.distance
    });
    let group = test.update(|s, _, cx| {
        let mesh = s.scene.object_mesh(id).unwrap();
        let polygon = mesh.faces.len() / 2;
        let corner = mesh.positions[mesh.faces[polygon][0] as usize];
        let face = supersolid_cad::face_ref_from_pick(mesh, polygon, corner).unwrap();
        let group = mesh.groups[polygon];
        s.cad_tool.edit.faces = vec![face];
        cx.notify();
        group
    });
    test.keys("f");
    assert_eq!(test.status(), "Selection framed");
    test.update(|s, _, _| {
        assert!(centred(s, Some(group)));
        assert!(s.scene.camera.distance < whole);
    });
}

/// A click places a sketch point under the cursor, so the preview has to be
/// there too after the view moved beneath it.
#[test]
fn the_sketch_preview_stays_under_the_pointer_while_zooming() {
    use crate::sketch::DrawCommand;
    let (mut test, _) = cube();
    test.update(|s, w, cx| {
        s.execute(Command::Draw(DrawCommand::NewGroundSketch), w, cx);
        s.complete_camera_animation(cx);
    });
    let middle = test.update(|s, _, _| super::mouse_point(s.bounds.get().center()));
    test.click(middle + Vec2::new(-120., 40.));
    let pointer = middle + Vec2::new(151., -83.);
    test.drag(pointer, None, NONE);
    let preview = |s: &mut Studio| {
        let frame = s.sketch_frame().unwrap();
        let raw = s
            .sketch
            .session
            .as_ref()
            .unwrap()
            .pointer
            .clone()
            .unwrap()
            .raw;
        s.plane_to_screen(&frame, raw).unwrap()
    };
    assert!(test.update(|s, _, _| preview(s)).distance(pointer) < 0.1);
    test.event(gpui::ScrollEvent {
        position: gpui::point(gpui::px(pointer.x), gpui::px(pointer.y)),
        delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
        ..Default::default()
    });
    let after = test.update(|s, _, _| preview(s));
    assert!(after.distance(pointer) < 0.1, "{after} not {pointer}");
}

/// Points the pointer hovers draw later ones into line with them. One the
/// moving view carries under a still pointer was not hovered.
#[test]
fn a_moving_view_does_not_count_as_hovering() {
    use crate::sketch::DrawCommand;
    let (mut test, _) = cube();
    test.update(|s, w, cx| {
        s.execute(Command::Draw(DrawCommand::NewGroundSketch), w, cx);
        s.complete_camera_animation(cx);
    });
    let corner = test.update(|s, _, _| super::mouse_point(s.bounds.get().center())) + 60.;
    test.click(corner);
    test.click(corner + Vec2::new(150., 40.));
    test.keys("escape");
    let end = test.update(|s, _, _| {
        let sketch = s.session_object().and_then(|id| s.scene.object_sketch(id));
        let start = sketch.unwrap().entities[0].curve.start();
        s.plane_to_screen(&s.sketch_frame().unwrap(), start)
            .unwrap()
    });
    test.drag(end, None, NONE);
    fn tracked(s: &mut Studio) -> &mut Vec<Vec2> {
        &mut s.sketch.session.as_mut().unwrap().memory.tracked
    }
    test.update(|s, _, cx| {
        assert!(!tracked(s).is_empty(), "the pointer rests on a line's end");
        tracked(s).clear();
        s.scene.camera.distance *= 1.001;
        cx.notify();
    });
    test.update(|s, _, _| {
        let session = s.sketch.session.as_ref().unwrap();
        assert!(session.pointer.as_ref().unwrap().snap.kind.is_point());
        assert!(tracked(s).is_empty());
    });
}

/// Dragging a value repaints every frame. Working out what the camera sees
/// again for a colour or a roughness can take a dense mesh far longer.
#[test]
fn scrubbing_a_material_value_keeps_what_was_worked_out_about_the_surface() {
    use crate::props::Prop;
    use crate::ui::material_tab::MaterialProp;
    let (mut test, id) = cube();
    let field = Field::Prop(Prop::Material(MaterialProp::Metalness));
    let at = |x: f32| gpui::point(gpui::px(x), gpui::px(0.));
    test.update(|s, w, cx| {
        s.visibility_query();
        s.begin_scrub(
            field,
            &gpui::MouseDownEvent {
                position: at(0.),
                ..Default::default()
            },
            w,
            cx,
        );
    });
    for x in [20., 60., 100.] {
        test.update(|s, w, cx| {
            s.move_sidebar_resize(
                &gpui::MouseMoveEvent {
                    position: at(x),
                    pressed_button: LEFT,
                    ..Default::default()
                },
                w,
                cx,
            );
            assert!(s.surface_query.get().is_some());
        });
    }
    test.update(|s, _, cx| {
        s.finish_panel_drag(cx);
        let metalness = |s: &Studio| s.scene.object_material(id).unwrap().base_metalness;
        assert!((metalness(s) - 0.5).abs() < 1e-4);
        assert!(s.history.undo(&mut s.scene));
        assert_eq!(metalness(s), 0.);
        assert!(!s.history.can_undo(), "one drag is one step");
    });
}

#[test]
fn a_wrong_hex_colour_is_answered_with_a_hex_colour() {
    use crate::props::Prop;
    use crate::ui::color_picker::{ColorProp, ColorTarget, MaterialColor};
    let (mut test, _) = cube();
    test.update(|s, _, cx| {
        let hex = Prop::Color(ColorProp::Hex(ColorTarget::Material(MaterialColor::Base)));
        s.commit_prop(hex, "#12345", cx);
        assert_eq!(s.status, "Enter a hex color, e.g. #3A7BD5 or #FFF");
    });
}
