//! Tests that drive a real `Studio` the way the app does (commands, keys and
//! pointer events) on GPUI's windowless test platform. Nothing is drawn and
//! no GPU is used.
use super::{Domain, MergeKind, ModelCommand, ModelField, ToolKind, ToolParam, menus::EditMenu};
use crate::app::{Command, EditMode, Field, Studio, Tool};
use crate::ui::modifiers::ModParam;
use glam::{Vec2, Vec3};
use gpui::{
    Bounds, Context, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, TestAppContext, VisualTestContext, Window, WindowHandle, point, px, size,
};
use supersolid_core::{Mesh, MeshElement, ModifierKind, Primitive, Scene};
use supersolid_render::Backend;

const WIDTH: f32 = 1000.;
const HEIGHT: f32 = 800.;

/// A Studio with an empty scene and a viewport of `WIDTH` by `HEIGHT` at the
/// window's origin.
fn studio(cx: &mut TestAppContext) -> WindowHandle<Studio> {
    // The render thread wakes the app from outside the test's own scheduler,
    // which GPUI otherwise reports as a test failure.
    cx.executor().allow_parking();
    cx.skip_drawing();
    // Asking for an API this platform lacks keeps the render thread off the GPU.
    let backend = if cfg!(windows) {
        Backend::Metal
    } else {
        Backend::Dx12
    };
    let window = cx.add_window(|w, cx| Studio::new(backend, None, w, cx));
    // Their reports would replace a status line some test is looking at.
    with(window, cx, |s, _, _| {
        s.shutdown_renderer();
        s.shutdown_cad();
    });
    cx.run_until_parked();
    with(window, cx, |s, _, cx| {
        s.scene = Scene::empty();
        s.scene.camera.target = Vec3::ZERO;
        s.scene.camera.distance = 10.;
        s.select_objects(Default::default(), None);
        s.bounds.set(Bounds::new(
            point(px(0.), px(0.)),
            size(px(WIDTH), px(HEIGHT)),
        ));
        s.invalidate(true, cx);
    });
    window
}

fn with<R>(
    window: WindowHandle<Studio>,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut Studio, &mut Window, &mut Context<Studio>) -> R,
) -> R {
    window.update(cx, f).unwrap()
}

/// Add `mesh` as the only selected object and enter `mode`.
fn edit(
    s: &mut Studio,
    mesh: Mesh,
    mode: EditMode,
    w: &mut Window,
    cx: &mut Context<Studio>,
) -> u64 {
    s.execute(Command::Add(Primitive::Cube), w, cx);
    let id = s.selected.unwrap();
    *s.scene.object_mesh_mut(id).unwrap() = mesh;
    s.history = Default::default();
    if mode != EditMode::Object {
        s.execute(Command::SetEditMode(mode), w, cx);
    }
    s.invalidate(true, cx);
    id
}

fn cube() -> Mesh {
    Mesh::primitive(Primitive::Cube)
}

/// `n` by `n` unit quads in the XZ plane, centred on the origin.
fn grid(n: u32) -> Mesh {
    let half = n as f32 * 0.5;
    let positions = (0..=n)
        .flat_map(|z| (0..=n).map(move |x| Vec3::new(x as f32 - half, 0., z as f32 - half)))
        .collect();
    let faces = (0..n)
        .flat_map(|z| {
            (0..n).map(move |x| {
                let i = z * (n + 1) + x;
                vec![i, i + n + 1, i + n + 2, i + 1]
            })
        })
        .collect();
    Mesh::new(positions, faces)
}

fn front_view(s: &mut Studio) {
    s.scene.camera.yaw = 0.;
    s.scene.camera.pitch = 0.;
}

fn mesh(s: &Studio, id: u64) -> &Mesh {
    s.scene.object_mesh(id).unwrap()
}

fn face_towards(mesh: &Mesh, direction: Vec3) -> usize {
    (0..mesh.faces.len())
        .max_by(|&a, &b| {
            mesh.face_normal(a)
                .dot(direction)
                .total_cmp(&mesh.face_normal(b).dot(direction))
        })
        .unwrap()
}

fn model(s: &mut Studio, command: ModelCommand, w: &mut Window, cx: &mut Context<Studio>) {
    s.execute(Command::Model(command), w, cx);
}

fn press(at: Vec2, modifiers: Modifiers) -> MouseDownEvent {
    MouseDownEvent {
        button: MouseButton::Left,
        position: point(px(at.x), px(at.y)),
        modifiers,
        click_count: 1,
        first_mouse: false,
    }
}

fn moved(at: Vec2) -> MouseMoveEvent {
    MouseMoveEvent {
        position: point(px(at.x), px(at.y)),
        pressed_button: None,
        modifiers: Modifiers::default(),
    }
}

fn key(name: &'static str) -> KeyDownEvent {
    let mut keystroke = Keystroke::parse(name).unwrap();
    if name.chars().count() == 1 {
        keystroke.key_char = Some(name.into());
    }
    KeyDownEvent {
        keystroke,
        is_held: false,
        prefer_character_input: false,
    }
}

/// Type `text` into the field being edited and apply it.
fn type_value(s: &mut Studio, text: &str, cx: &mut Context<Studio>) {
    s.insert_field_text(text, cx);
    s.commit_field(cx);
}

/// Click `vertex` in the viewport.
fn click_vertex(
    s: &mut Studio,
    vertex: u32,
    modifiers: Modifiers,
    w: &mut Window,
    cx: &mut Context<Studio>,
) {
    let id = s.selected.unwrap();
    let world = s.scene.world_transform(id).unwrap();
    let at = s
        .world_to_screen(world.transform_point3(mesh(s, id).positions[vertex as usize]))
        .unwrap();
    s.mouse_down(&press(at, modifiers), w, cx);
}

fn select(s: &mut Studio, elements: impl IntoIterator<Item = MeshElement>) {
    s.set_components(elements.into_iter().collect());
}

fn tool(s: &Studio) -> &super::tool::ActiveTool {
    s.model.tool.as_ref().expect("the tool is running")
}

/// Scale, rotate or move by a typed value along `axis`.
fn typed_transform(
    s: &mut Studio,
    tool: Tool,
    axis: Option<usize>,
    text: &str,
    cx: &mut Context<Studio>,
) {
    s.start_transform(tool, axis, true, cx);
    s.transform_drag.as_mut().unwrap().numeric = text.into();
    s.update_transform(s.last_mouse, false, false, cx);
    s.finish_transform(false, cx);
}

#[gpui::test]
fn a_median_that_would_break_the_mesh_is_refused(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Face, w, cx);
        let top = face_towards(mesh(s, id), Vec3::Y);
        select(s, [MeshElement::Face(top)]);
        let before = s.scene.clone();
        // Level with the bottom face: every side face would have no area.
        s.move_selection_median(1, -1., cx);
        assert!(s.scene == before, "an invalid mesh was kept");
        assert!(!s.history.can_undo(), "a refused value is an undo step");
        s.move_selection_median(1, 0.5, cx);
        s.scene.validate().unwrap();
        assert!((s.selection_center().unwrap().y - 0.5).abs() < 1e-5);
    });
}

#[gpui::test]
fn scrubbing_a_median_stops_at_the_last_valid_position(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Face, w, cx);
        let top = face_towards(mesh(s, id), Vec3::Y);
        select(s, [MeshElement::Face(top)]);
        let before = s.scene.clone();
        let drag = |x: f32| MouseMoveEvent {
            pressed_button: Some(MouseButton::Left),
            ..moved(Vec2::new(x, 300.))
        };
        let field = Field::Model(ModelField::Median(1));
        s.begin_scrub(
            field,
            &press(Vec2::new(500., 300.), Modifiers::default()),
            w,
            cx,
        );
        s.move_sidebar_resize(&drag(450.), w, cx);
        s.move_sidebar_resize(&drag(300.), w, cx);
        assert!((s.selection_center().unwrap().y - 0.5).abs() < 1e-5);
        s.finish_panel_drag(cx);
        s.scene.validate().unwrap();
        s.execute(Command::Undo, w, cx);
        assert!(s.scene == before, "the scrub is one undo step");
    });
}

#[gpui::test]
fn transforming_a_hidden_or_locked_object_says_why(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Object, w, cx);
        for lock in [false, true] {
            if lock {
                s.toggle_selectable(id, cx);
            } else {
                s.execute(Command::ToggleVisible(id), w, cx);
            }
            for tool in [Tool::Move, Tool::Rotate, Tool::Scale] {
                s.start_transform(tool, None, true, cx);
                assert!(s.transform_drag.is_none());
                assert_eq!(s.status, "Show or unlock the object first");
            }
            s.execute(Command::Undo, w, cx);
        }
    });
}

#[gpui::test]
fn a_command_ends_the_running_tool_before_it_edits(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Edge, w, cx);
        let original = mesh(s, id).clone();
        select(s, [MeshElement::Edge([0, 1])]);
        model(s, ModelCommand::Tool(ToolKind::Bevel), w, cx);
        assert_ne!(mesh(s, id), &original, "the bevel previews");
        model(s, ModelCommand::Seam(true), w, cx);
        assert!(s.model.tool.is_none());
        assert_eq!(mesh(s, id).positions, original.positions);
        assert_eq!(
            mesh(s, id).attributes.seams.iter().collect::<Vec<_>>(),
            [&[0, 1]]
        );
        s.execute(Command::Undo, w, cx);
        assert_eq!(mesh(s, id), &original);
        assert!(!s.history.can_undo(), "the preview became an undo step");
    });
}

/// A command that adds an object records its own undo step. The previewed mesh
/// must not be in it.
#[gpui::test]
fn adding_an_object_ends_the_running_tool_first(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Edge, w, cx);
        let before = s.scene.clone();
        select(s, [MeshElement::Edge([0, 1])]);
        model(s, ModelCommand::Tool(ToolKind::Bevel), w, cx);
        assert!(s.scene != before, "the bevel previews");
        s.execute(Command::Add(Primitive::Cube), w, cx);
        assert!(s.model.tool.is_none());
        assert_eq!(s.scene.objects.len(), 2, "{}", s.status);
        assert_eq!(mesh(s, id), before.object_mesh(id).unwrap());
        s.execute(Command::Undo, w, cx);
        assert!(s.scene == before, "the preview became an undo step");
        assert!(!s.history.can_undo());
    });
}

#[gpui::test]
fn values_and_toggles_outside_the_tool_end_it_first(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Edge, w, cx);
        let original = s.scene.clone();
        for edit in 0..3 {
            select(s, [MeshElement::Edge([0, 1])]);
            model(s, ModelCommand::Tool(ToolKind::Bevel), w, cx);
            assert!(s.scene != original, "the bevel previews");
            match edit {
                0 => {
                    s.begin_field(Field::Translation(0), w, cx);
                    type_value(s, "2", cx);
                    assert_eq!(s.scene.object(id).unwrap().transform.translation.x, 2.);
                }
                1 => s.toggle_render_visible(id, cx),
                _ => s.toggle_selectable(id, cx),
            }
            assert!(s.model.tool.is_none(), "edit {edit} left the tool running");
            s.execute(Command::Undo, w, cx);
            assert!(s.scene == original, "edit {edit} kept the preview");
            assert!(!s.history.can_undo());
        }
    });
}

#[gpui::test]
fn the_new_bevel_modifiers_own_width_is_part_of_adding_it(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Object, w, cx);
        let width = |s: &Studio| match &s.scene.object_modifiers(id).unwrap()[0].kind {
            ModifierKind::Bevel(bevel) => bevel.width,
            other => panic!("{other:?}"),
        };
        let start = Vec2::new(700., 400.);
        s.last_mouse = start;
        model(s, ModelCommand::AddBevelModifier, w, cx);
        s.model_mouse_move(start, cx);
        s.model_mouse_move(start + Vec2::new(100., 0.), cx);
        s.begin_field(
            Field::Model(ModelField::Modifier(0, ModParam::BevelWidth)),
            w,
            cx,
        );
        // The pointer is on its way to the field, or resting beside it.
        s.model_mouse_move(start + Vec2::new(140., 0.), cx);
        type_value(s, "0.3", cx);
        assert_eq!(width(s), 0.3);
        assert!(s.model.modifiers.width_drag.is_some());
        s.model_mouse_move(start + Vec2::new(141., 0.), cx);
        assert!((width(s) - 0.3).abs() < 0.03, "jumped to {}", width(s));
        // An orbit in between does not count as pointer travel either.
        s.scene.camera.yaw += 0.8;
        s.model_mouse_move(start + Vec2::new(300., 0.), cx);
        assert!((width(s) - 0.3).abs() < 0.03, "jumped to {}", width(s));
        model(s, ModelCommand::ToolDone, w, cx);
        s.execute(Command::Undo, w, cx);
        assert!(s.scene.object_modifiers(id).unwrap().is_empty());
        assert!(!s.history.can_undo());
    });
}

/// Rest the window's pointer at `at`, which may be outside the viewport.
fn rest_pointer(window: WindowHandle<Studio>, at: Vec2, cx: &mut TestAppContext) {
    VisualTestContext::from_window(window.into(), cx).simulate_mouse_move(
        point(px(at.x), px(at.y)),
        None,
        Modifiers::default(),
    );
}

#[gpui::test]
fn a_new_bevel_does_not_shrink_on_the_way_in(cx: &mut TestAppContext) {
    let window = studio(cx);
    let width = |s: &Studio, id| match &s.scene.object_modifiers(id).unwrap()[0].kind {
        ModifierKind::Bevel(bevel) => bevel.width,
        other => panic!("{other:?}"),
    };
    // From the tool rail, from a row of the palette, and from a panel.
    for path in [
        vec![(30., 300.), (60., 310.), (200., 340.), (420., 390.)],
        vec![(500., 200.), (500., 230.)],
        vec![(1200., 250.), (990., 260.), (700., 380.)],
    ] {
        let path: Vec<Vec2> = path.into_iter().map(Vec2::from).collect();
        rest_pointer(window, path[0], cx);
        with(window, cx, |s, w, cx| {
            front_view(s);
            let id = edit(s, cube(), EditMode::Object, w, cx);
            model(s, ModelCommand::AddBevelModifier, w, cx);
            let start = width(s, id);
            for at in &path[1..] {
                s.mouse_move(&moved(*at), w, cx);
                assert_eq!(width(s, id), start, "at {at}");
            }
            // Out again widens it, and then it follows both ways.
            let inmost = *path.last().unwrap();
            let out = (inmost - Vec2::new(500., 400.)).normalize();
            s.mouse_move(&moved(inmost + out * 60.), w, cx);
            let wide = width(s, id);
            assert!(wide > start + 0.1, "{wide}");
            s.mouse_move(&moved(inmost + out * 30.), w, cx);
            let narrower = width(s, id);
            assert!(start < narrower && narrower < wide, "{narrower}");
            s.mouse_down(&press(inmost, Modifiers::default()), w, cx);
            assert!(s.model.modifiers.width_drag.is_none());
            assert_eq!(width(s, id), narrower, "the click keeps what is shown");
        });
    }
}

#[gpui::test]
fn an_edit_tools_width_does_not_shrink_on_the_way_in(cx: &mut TestAppContext) {
    let window = studio(cx);
    for (kind, param) in [
        (ToolKind::Bevel, ToolParam::Width),
        (ToolKind::Inset, ToolParam::Thickness),
    ] {
        for start in [Vec2::new(30., 300.), Vec2::new(1200., 250.)] {
            rest_pointer(window, start, cx);
            with(window, cx, |s, w, cx| {
                front_view(s);
                let id = edit(s, cube(), EditMode::Face, w, cx);
                let front = face_towards(mesh(s, id), Vec3::Z);
                select(s, [MeshElement::Face(front)]);
                model(s, ModelCommand::Tool(kind), w, cx);
                let value = |s: &Studio| tool(s).params.get(param);
                let first = value(s);
                assert!(first > 0.);
                let edge = Vec2::new(start.x.min(990.), 300.);
                let near = edge.lerp(Vec2::new(500., 400.), 0.8);
                for at in [edge, edge.lerp(near, 0.5), near] {
                    s.mouse_move(&moved(at), w, cx);
                    assert_eq!(value(s), first, "{kind:?} from {start} at {at}");
                }
                s.mouse_move(&moved(near.lerp(edge, 0.2)), w, cx);
                assert!(value(s) > first, "{kind:?} does not follow");
                // A value typed in the panel holds on the way back from it.
                s.set_tool_param(param, 0.3, cx);
                s.mouse_move(&moved(edge), w, cx);
                s.mouse_move(&moved(near), w, cx);
                assert_eq!(value(s), 0.3);
                model(s, ModelCommand::ToolCancel, w, cx);
            });
        }
    }
}

/// Start a bevel on one edge of a new cube, showing its preview. Returns the
/// object and the scene before it.
fn live_bevel(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) -> (u64, Scene) {
    let id = edit(s, cube(), EditMode::Edge, w, cx);
    let before = s.scene.clone();
    select(s, [MeshElement::Edge([0, 1])]);
    model(s, ModelCommand::Tool(ToolKind::Bevel), w, cx);
    s.set_tool_param(ToolParam::Width, 0.2, cx);
    assert!(s.scene != before, "the bevel previews");
    (id, before)
}

#[gpui::test]
fn sculpt_draw_and_cad_tools_end_the_running_tool(cx: &mut TestAppContext) {
    use crate::{cad_tools::ToolCommand, sculpt::SculptCommand, sketch::DrawCommand};
    type Entry = fn(&mut Studio, &mut Window, &mut Context<Studio>);
    let entries: [(&str, Entry); 4] = [
        ("Sculpt", |s, w, cx| {
            s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
            assert!(s.is_sculpting());
        }),
        ("Ctrl Tab", |s, w, cx| {
            assert!(s.sculpt_key(&key("ctrl-tab"), w, cx));
            assert!(s.is_sculpting());
        }),
        ("Draw", |s, w, cx| {
            s.execute(Command::Draw(DrawCommand::NewGroundSketch), w, cx);
            assert!(s.is_drawing());
        }),
        ("Push/Pull", |s, w, cx| {
            s.execute(Command::CadTool(ToolCommand::PushPull), w, cx);
            assert!(s.cad_tool.active());
        }),
    ];
    for (name, enter) in entries {
        let window = studio(cx);
        with(window, cx, |s, w, cx| {
            let (id, before) = live_bevel(s, w, cx);
            enter(s, w, cx);
            assert!(s.model.tool.is_none(), "{name} left the tool running");
            assert_eq!(mesh(s, id), before.object_mesh(id).unwrap(), "{name}");
            let mode = s.edit_mode;
            s.mouse_move(&moved(Vec2::new(480., 390.)), w, cx);
            assert_eq!(mesh(s, id), before.object_mesh(id).unwrap(), "{name}");
            assert_eq!(s.edit_mode, mode, "{name}");
            assert!(!s.history.can_undo(), "{name} kept the preview");
        });
        // The modifier ⌘B just added stays, as its own undo step.
        let window = studio(cx);
        with(window, cx, |s, w, cx| {
            let id = edit(s, cube(), EditMode::Object, w, cx);
            model(s, ModelCommand::AddBevelModifier, w, cx);
            enter(s, w, cx);
            assert!(s.model.modifiers.width_drag.is_none(), "{name}");
            assert_eq!(s.scene.object_modifiers(id).unwrap().len(), 1);
            assert!(s.history.can_undo(), "{name}");
        });
    }
}

#[gpui::test]
fn edits_in_other_panels_end_the_running_tool(cx: &mut TestAppContext) {
    type Edit = fn(&mut Studio, &mut Context<Studio>);
    let edits: [(&str, Edit); 8] = [
        ("shader graph", |s, cx| {
            let id = s.active_material_id().unwrap();
            s.edit_graph(id, true, cx, |_, material| material.base_metalness = 0.7);
        }),
        ("setting", |s, cx| {
            s.edit_scene(
                |scene| {
                    scene.render.max_bounces += 1;
                    Ok("Changed".into())
                },
                cx,
            )
        }),
        ("key", |s, cx| {
            assert!(s.key_field(Field::Scale(0), cx));
        }),
        ("key removal", |s, cx| {
            assert!(s.unkey_field(Field::Translation(0), cx));
        }),
        ("timeline key deletion", |s, cx| {
            assert!(s.dock_key("a", Modifiers::default(), cx));
            assert!(s.dock_key("delete", Modifiers::default(), cx));
        }),
        ("timeline paste", |s, cx| {
            assert!(s.dock_key("a", Modifiers::default(), cx));
            assert!(s.dock_clipboard_key("c", cx));
            assert!(s.dock_clipboard_key("v", cx));
        }),
        ("new material", |s, cx| s.new_slot_material(false, cx)),
        ("shader parameter reset", |s, cx| s.reset_params(cx)),
    ];
    let window = studio(cx);
    for (name, change) in edits {
        with(window, cx, |s, w, cx| {
            let id = edit(s, cube(), EditMode::Object, w, cx);
            // Two keys, so pasting both at the playhead adds a third.
            for _ in 0..2 {
                s.scene.animation.frame += 5.;
                assert!(s.key_field(Field::Translation(0), cx));
            }
            // A shader parameter away from its default, for the reset.
            let material = s.active_material_id().unwrap();
            let material = &mut s.scene.material_mut(material).unwrap().material;
            material.custom_params.insert("gain".into(), vec![0.5]);
            s.execute(Command::SetEditMode(EditMode::Edge), w, cx);
            select(s, [MeshElement::Edge([0, 1])]);
            s.history = Default::default();
            let before = s.scene.clone();
            model(s, ModelCommand::Tool(ToolKind::Bevel), w, cx);
            change(s, cx);
            assert!(s.model.tool.is_none(), "{name} left the tool running");
            assert_eq!(mesh(s, id), before.object_mesh(id).unwrap(), "{name}");
            assert!(s.scene != before, "{name} changed nothing");
            s.execute(Command::Undo, w, cx);
            assert!(s.scene == before, "{name}: one undo step");
            assert!(!s.history.can_undo(), "{name}: the preview is a step");
            s.execute(Command::Redo, w, cx);
            assert_eq!(mesh(s, id), before.object_mesh(id).unwrap(), "{name}");
        });
    }
}

#[gpui::test]
fn a_press_in_the_uv_editor_ends_the_running_tool(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let (_, before) = live_bevel(s, w, cx);
        s.uv_mouse_down(&press(Vec2::new(10., 10.), Modifiers::default()), cx);
        assert!(s.model.tool.is_none());
        assert!(s.scene == before && !s.history.can_undo());
    });
}

#[gpui::test]
fn agents_wait_for_the_running_tool(cx: &mut TestAppContext) {
    use supersolid_core::ops::{Op, RemoveOp, RenameOp};
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let (id, before) = live_bevel(s, w, cx);
        let remove = Op::Remove(RemoveOp {
            target: format!("#{id}"),
            children: false,
        });
        let rename = Op::Rename(RenameOp {
            target: format!("#{id}"),
            name: "Renamed".into(),
        });
        for op in [&remove, &rename] {
            let error = s.agent_apply(std::slice::from_ref(op), cx).unwrap_err();
            assert!(error.to_string().contains("try again"), "{error}");
        }
        s.mouse_move(&moved(Vec2::new(480., 390.)), w, cx);
        s.mouse_move(&moved(Vec2::new(300., 300.)), w, cx);
        model(s, ModelCommand::ToolDone, w, cx);
        let bevelled = s.scene.clone();
        s.agent_apply(std::slice::from_ref(&rename), cx).unwrap();
        s.execute(Command::Undo, w, cx);
        assert!(s.scene == bevelled, "undo takes back the agent's edit");
        s.execute(Command::Undo, w, cx);
        assert!(s.scene == before, "then the bevel");

        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        model(s, ModelCommand::AddBevelModifier, w, cx);
        s.agent_apply(std::slice::from_ref(&rename), cx)
            .unwrap_err();
        model(s, ModelCommand::ToolCancel, w, cx);
        s.agent_apply(std::slice::from_ref(&remove), cx).unwrap();
        assert!(s.scene.object(id).is_none());
    });
}

#[gpui::test]
fn a_tool_ends_with_its_object(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let (id, _) = live_bevel(s, w, cx);
        s.scene.remove(id);
        s.model_mouse_move(Vec2::new(480., 390.), cx);
        s.model_mouse_move(Vec2::new(200., 300.), cx);
        assert!(s.model.tool.is_none());
        assert!(s.scene.object(id).is_none());
    });
}

#[gpui::test]
fn undo_while_a_tool_runs_takes_back_only_the_tool(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Face, w, cx);
        let original = s.scene.clone();
        select(s, [MeshElement::Face(0)]);
        let center = s.selection_center().unwrap();
        s.move_selection_median(1, center.y + 0.25, cx);
        let edited = s.scene.clone();
        for kind in [ToolKind::LoopCut, ToolKind::Inset] {
            select(s, [MeshElement::Face(0)]);
            model(s, ModelCommand::Tool(kind), w, cx);
            s.execute(Command::Undo, w, cx);
            assert!(s.model.tool.is_none());
            assert!(s.scene == edited, "{kind:?}: the edit before it was undone");
        }
        model(s, ModelCommand::Tool(ToolKind::Knife), w, cx);
        let points = [Vec3::X, Vec3::Y, Vec3::Z];
        s.model.tool.as_mut().unwrap().points.extend(points);
        for left in (0..3).rev() {
            s.execute(Command::Undo, w, cx);
            assert_eq!(tool(s).points, points[..left]);
        }
        s.execute(Command::Undo, w, cx);
        assert!(s.model.tool.is_none());
        assert!(s.scene == edited);
        model(s, ModelCommand::AddBevelModifier, w, cx);
        s.execute(Command::Undo, w, cx);
        assert!(s.scene.object_modifiers(id).unwrap().is_empty());
        assert!(s.scene == edited);
        s.execute(Command::Undo, w, cx);
        assert!(s.scene == original);
    });
}

#[gpui::test]
fn a_tool_continues_from_a_typed_value_and_ignores_orbiting(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        edit(s, cube(), EditMode::Edge, w, cx);
        select(s, [MeshElement::Edge([0, 1])]);
        let center = s.world_to_screen(s.selection_center().unwrap()).unwrap();
        let out = |px: f32| center + Vec2::new(px, 0.);
        model(s, ModelCommand::Tool(ToolKind::Bevel), w, cx);
        s.model_mouse_move(out(100.), cx);
        s.model_mouse_move(out(200.), cx);
        s.set_tool_param(ToolParam::Width, 0.5, cx);
        s.model_mouse_move(out(201.), cx);
        s.model_mouse_move(out(202.), cx);
        let width = tool(s).params.width;
        assert!((width - 0.5).abs() < 0.03, "jumped to {width}");
        s.scene.camera.yaw += 0.8;
        s.scene.camera.distance *= 2.;
        s.model_mouse_move(out(350.), cx);
        assert_eq!(tool(s).params.width, width, "the orbit changed the width");
        s.model_mouse_move(out(360.), cx);
        assert!(tool(s).params.width > width, "the pointer lost the width");
    });
}

/// A loop cut on the cube's front right edge, clicked and sliding. Returns
/// where it was clicked.
fn sliding_loop_cut(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) -> Vec2 {
    front_view(s);
    edit(s, cube(), EditMode::Edge, w, cx);
    let at = s.world_to_screen(Vec3::new(1., 0., 1.)).unwrap();
    s.last_mouse = at;
    model(s, ModelCommand::Tool(ToolKind::LoopCut), w, cx);
    s.tool_pointer(at, cx);
    s.tool_mouse_down(MouseButton::Left, at, 1, w, cx);
    at
}

#[gpui::test]
fn a_loop_slid_past_the_end_stays_there(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let at = sliding_loop_cut(s, w, cx);
        let id = s.selected.unwrap();
        s.tool_pointer(at + Vec2::new(0., 390.), cx);
        assert_eq!(tool(s).error, None);
        assert_eq!(mesh(s, id).positions.len(), 12);
        s.tool_mouse_down(MouseButton::Left, at, 1, w, cx);
        assert!(s.model.tool.is_none());
        for p in &mesh(s, id).positions[8..] {
            assert!(p.y.abs() > 0.99, "the loop was applied at {p}");
        }
    });
}

#[gpui::test]
fn typing_while_a_loop_slides_sets_the_slide(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let at = sliding_loop_cut(s, w, cx);
        s.tool_pointer(at + Vec2::new(0., 40.), cx);
        s.model_tool_key(&key("0"), w, cx);
        let field = Field::Model(ModelField::Tool(ToolParam::Slide));
        assert_eq!(s.active_field.as_ref().map(|(f, _)| *f), Some(field));
        // The pointer may still move while the value is typed.
        let slide = tool(s).params.slide;
        s.tool_pointer(at + Vec2::new(0., 60.), cx);
        assert_eq!(tool(s).params.slide, slide);
        type_value(s, ".3", cx);
        assert_eq!((tool(s).params.slide, tool(s).params.cuts), (0.3, 1));
        s.tool_pointer(at + Vec2::new(0., 61.), cx);
        let slide = tool(s).params.slide;
        assert!((slide - 0.3).abs() < 0.03, "jumped to {slide}");
    });
}

#[gpui::test]
fn an_extrude_follows_the_pointer_in_perspective(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        front_view(s);
        let id = edit(s, cube(), EditMode::Face, w, cx);
        s.scene.object_mut(id).unwrap().transform.translation.z = 4.;
        s.invalidate(true, cx);
        let top = face_towards(mesh(s, id), Vec3::Y);
        select(s, [MeshElement::Face(top)]);
        let screen = |s: &Studio| s.world_to_screen(s.selection_center().unwrap()).unwrap();
        let before = screen(s);
        s.last_mouse = Vec2::new(500., 400.);
        s.start_mesh_tool(crate::modelling::MeshTool::Extrude, cx);
        s.update_transform(Vec2::new(500., 340.), false, false, cx);
        let travel = before.y - screen(s).y;
        assert!(
            (travel - 60.).abs() < 1.,
            "moved {travel} px for 60 px of pointer"
        );
    });
}

#[gpui::test]
fn turning_proportional_editing_off_lets_the_neighbours_go(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, grid(4), EditMode::Vertex, w, cx);
        let original = mesh(s, id).positions.clone();
        select(s, [MeshElement::Vertex(12)]);
        s.model.proportional.enabled = true;
        s.model.proportional.radius = 2.;
        s.last_mouse = Vec2::new(500., 400.);
        s.start_transform(Tool::Move, None, true, cx);
        s.mouse_move(&moved(Vec2::new(500., 330.)), w, cx);
        assert_ne!(mesh(s, id).positions[11], original[11]);
        assert!(s.model_key(&key("o"), w, cx));
        s.finish_transform(false, cx);
        for (i, (p, q)) in mesh(s, id).positions.iter().zip(&original).enumerate() {
            assert_eq!(p != q, i == 12, "vertex {i}");
        }
    });
}

#[gpui::test]
fn a_transform_changes_only_its_own_fields(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Object, w, cx);
        let start = supersolid_core::Transform {
            translation: Vec3::new(0.5, 0., 0.),
            rotation: Vec3::new(0., 120_f32.to_radians(), 0.),
            scale: Vec3::new(1., -1., 2.),
        };
        let transform = |s: &Studio| s.scene.object(id).unwrap().transform;
        s.scene.object_mut(id).unwrap().transform = start;
        typed_transform(s, Tool::Move, Some(0), "2", cx);
        assert_eq!(transform(s).translation, Vec3::new(2.5, 0., 0.));
        assert_eq!(transform(s).rotation, start.rotation);
        assert_eq!(transform(s).scale, start.scale);

        typed_transform(s, Tool::Rotate, Some(1), "10", cx);
        let turned = transform(s);
        assert_eq!(turned.scale, start.scale);
        let degrees = turned.rotation * 180. / std::f32::consts::PI;
        assert!(
            degrees.distance(Vec3::new(0., 130., 0.)) < 1e-3,
            "{degrees}"
        );
    });
}

#[gpui::test]
fn scaling_along_a_global_axis_does_not_turn_the_object(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Object, w, cx);
        let rotation = Vec3::new(0., 45_f32.to_radians(), 0.);
        s.scene.object_mut(id).unwrap().transform.rotation = rotation;
        typed_transform(s, Tool::Scale, Some(0), "2", cx);
        let scaled = s.scene.object(id).unwrap().transform;
        assert_eq!(scaled.rotation, rotation);
        // Both local axes lie halfway between X and Z.
        let along = 2.5_f32.sqrt();
        assert!(
            scaled.scale.distance(Vec3::new(along, 1., along)) < 1e-5,
            "{}",
            scaled.scale
        );
    });
}

#[gpui::test]
fn scaling_inside_a_sheared_group_keeps_proportions(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Object, w, cx);
        let group = s.scene.add_empty("Group").unwrap();
        s.scene.object_mut(group).unwrap().transform.scale = Vec3::new(3., 1., 1.);
        let turned = s.scene.add_empty("Turned").unwrap();
        s.scene.object_mut(turned).unwrap().transform.rotation.y = 45_f32.to_radians();
        s.scene.set_parent(turned, Some(group), false).unwrap();
        s.scene.set_parent(id, Some(turned), false).unwrap();
        s.select_objects([id].into(), Some(id));
        for (angle, axis, typed, expected) in [
            (0_f32, None, "1.01", Vec3::splat(1.01)),
            (40., None, "1.01", Vec3::splat(1.01)),
            (40., None, "2", Vec3::splat(2.)),
            (40., None, "-1", Vec3::splat(-1.)),
            (0., Some(1), "1.01", Vec3::new(1., 1.01, 1.)),
            (40., Some(1), "1.01", Vec3::new(1., 1.01, 1.)),
        ] {
            let rotation = Vec3::new(0., angle.to_radians(), 0.);
            let object = s.scene.object_mut(id).unwrap();
            object.transform = supersolid_core::Transform {
                rotation,
                ..Default::default()
            };
            typed_transform(s, Tool::Scale, axis, typed, cx);
            let after = s.scene.object(id).unwrap().transform;
            assert!(
                after.scale.distance(expected) < 1e-5,
                "{typed} at {angle}: {}",
                after.scale
            );
            assert_eq!(after.rotation, rotation);
        }
    });
}

#[gpui::test]
fn a_merge_that_changes_nothing_leaves_history_alone(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        edit(s, cube(), EditMode::Face, w, cx);
        select(s, [MeshElement::Face(0)]);
        let center = s.selection_center().unwrap();
        s.move_selection_median(1, center.y + 0.25, cx);
        s.execute(Command::Undo, w, cx);
        assert!(s.history.can_redo());
        s.dirty = false;
        s.execute(Command::SetEditMode(EditMode::Edge), w, cx);
        select(s, [MeshElement::Edge([0, 1])]);
        model(s, ModelCommand::Merge(MergeKind::Distance), w, cx);
        assert!(s.status.starts_with("Nothing to merge"), "{}", s.status);
        assert_eq!(s.edit_mode, EditMode::Edge);
        assert_eq!(s.component_elements(), [MeshElement::Edge([0, 1])].into());
        model(s, ModelCommand::Seam(false), w, cx);
        assert!(s.history.can_redo(), "redo was erased");
        assert!(!s.dirty, "the file was marked as changed");
    });
}

#[gpui::test]
fn merge_at_first_and_last_follow_the_clicks(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        front_view(s);
        let id = edit(s, cube(), EditMode::Vertex, w, cx);
        let corner = |s: &Studio, v: usize| mesh(s, id).positions[v];
        // Two front corners, the higher index first.
        let (first, last) = (corner(s, 7), corner(s, 6));
        for (kind, kept, gone) in [
            (MergeKind::First, first, last),
            (MergeKind::Last, last, first),
        ] {
            s.select_objects([id].into(), Some(id));
            click_vertex(s, 7, Modifiers::default(), w, cx);
            click_vertex(s, 6, Modifiers::shift(), w, cx);
            assert_eq!(s.selected_vertex, Some(6), "the clicked vertex is active");
            model(s, ModelCommand::Merge(kind), w, cx);
            let positions = &mesh(s, id).positions;
            assert!(positions.contains(&kept), "{kind:?}");
            assert!(!positions.contains(&gone), "{kind:?}");
            s.execute(Command::Undo, w, cx);
        }
    });
}

#[gpui::test]
fn edit_menus_act_on_what_is_selected(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        // The eight faces around the middle one touch all of its corners.
        let id = edit(s, grid(3), EditMode::Face, w, cx);
        select(s, (0..9).filter(|f| *f != 4).map(MeshElement::Face));
        model(s, ModelCommand::Delete(Domain::Faces), w, cx);
        assert_eq!(mesh(s, id).faces.len(), 1, "{}", s.status);

        // An edge ring touches the edges between its rungs.
        let id = edit(s, grid(3), EditMode::Edge, w, cx);
        let ring = super::select::loop_elements(mesh(s, id), [5, 6], true, EditMode::Edge).unwrap();
        select(s, ring.clone());
        model(s, ModelCommand::Seam(true), w, cx);
        assert_eq!(mesh(s, id).attributes.seams.len(), ring.len());

        // Two opposite faces touch every corner of a cube.
        let id = edit(s, cube(), EditMode::Face, w, cx);
        let caps = [Vec3::Y, Vec3::NEG_Y].map(|d| face_towards(mesh(s, id), d));
        select(s, caps.map(MeshElement::Face));
        s.execute(Command::SetEditMode(EditMode::Edge), w, cx);
        assert_eq!(s.component_elements().len(), 8);
        s.execute(Command::SetEditMode(EditMode::Face), w, cx);
        assert_eq!(s.component_elements(), caps.map(MeshElement::Face).into());
        model(s, ModelCommand::Delete(Domain::Faces), w, cx);
        assert_eq!(mesh(s, id).faces.len(), 4, "{}", s.status);
    });
}

#[gpui::test]
fn dissolving_two_new_loops_gives_the_cube_back(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Edge, w, cx);
        let loops = s
            .scene
            .object_mesh_mut(id)
            .unwrap()
            .loop_cut(
                [0, 1],
                &supersolid_core::LoopCutOptions {
                    cuts: 2,
                    ..Default::default()
                },
            )
            .unwrap();
        s.set_mesh_selection(&loops);
        model(s, ModelCommand::DissolveInMode, w, cx);
        assert_eq!(mesh(s, id).faces.len(), 6, "{}", s.status);
    });
}

#[gpui::test]
fn a_tool_started_away_from_the_viewport_does_not_jump(cx: &mut TestAppContext) {
    let window = studio(cx);
    let height = |s: &Studio| {
        s.selected_object()
            .unwrap()
            .mesh
            .positions
            .iter()
            .fold(f32::MIN, |m, p| m.max(p.y))
    };
    // From the palette, over the viewport, and from a panel beside it.
    for (pointer, entry) in [
        (Vec2::new(600., 250.), Vec2::new(600., 249.)),
        (Vec2::new(1200., 250.), Vec2::new(990., 350.)),
    ] {
        for tool in [
            Command::Extrude,
            Command::Duplicate,
            Command::Model(ModelCommand::Tool(ToolKind::ExtrudeIndividual)),
        ] {
            with(window, cx, |s, w, cx| {
                front_view(s);
                let id = edit(s, cube(), EditMode::Face, w, cx);
                let top = face_towards(mesh(s, id), Vec3::Y);
                select(s, [MeshElement::Face(top)]);
                s.mouse_move(&moved(Vec2::new(500., 700.)), w, cx);
            });
            VisualTestContext::from_window(window.into(), cx).simulate_mouse_move(
                point(px(pointer.x), px(pointer.y)),
                None,
                Modifiers::default(),
            );
            with(window, cx, |s, w, cx| {
                s.execute(tool, w, cx);
                let start = height(s);
                s.mouse_move(&moved(entry), w, cx);
                let jump = height(s) - start;
                assert!(jump.abs() < 0.05, "{tool:?} from {pointer} jumped {jump}");
                // Extrude individual measures the distance from the selection.
                let travel = if matches!(tool, Command::Model(_)) {
                    Vec2::new(60., 0.)
                } else {
                    Vec2::new(0., -50.)
                };
                s.mouse_move(&moved(entry + travel), w, cx);
                assert!((height(s) - start) > 0.2, "{tool:?} does not follow");
                s.execute(Command::Model(ModelCommand::ToolCancel), w, cx);
                s.finish_transform(true, cx);
            });
        }
    }
}

#[gpui::test]
fn the_merge_menu_offers_the_ends_only_when_clicked(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        front_view(s);
        edit(s, cube(), EditMode::Vertex, w, cx);
        let offered = |s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>| {
            model(s, ModelCommand::Menu(EditMenu::Merge), w, cx);
            let menu = s.model.menu.take().unwrap();
            let rows: Vec<_> = super::menus::items(s, &menu)
                .iter()
                .filter_map(|item| item.command())
                .collect();
            [MergeKind::First, MergeKind::Last]
                .map(|kind| rows.contains(&ModelCommand::Merge(kind)))
        };
        click_vertex(s, 7, Modifiers::default(), w, cx);
        click_vertex(s, 6, Modifiers::shift(), w, cx);
        assert_eq!(offered(s, w, cx), [true, true]);
        // Clicking a selected vertex takes it out again.
        click_vertex(s, 6, Modifiers::shift(), w, cx);
        assert_eq!(s.clicked_ends(), [Some(7), Some(7)]);
        // As a box selection leaves it, and then one more click.
        select(s, [4, 5].map(MeshElement::Vertex));
        assert_eq!(offered(s, w, cx), [false, false]);
        click_vertex(s, 6, Modifiers::shift(), w, cx);
        assert_eq!(offered(s, w, cx), [false, true]);
        s.execute(Command::DeselectAll, w, cx);
        assert_eq!(offered(s, w, cx), [false, false]);
    });
}

#[gpui::test]
fn picking_near_the_pointer_finds_what_a_full_search_finds(cx: &mut TestAppContext) {
    use crate::viewport::visible_in_query;
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, Mesh::primitive(Primitive::Torus), EditMode::Edge, w, cx);
        s.scene.object_mut(id).unwrap().transform.rotation.x = 0.9;
        s.bounds.set(Bounds::new(
            point(px(130.), px(45.)),
            size(px(WIDTH), px(HEIGHT)),
        ));
        s.scene.camera.distance = 4.;
        let (mut edges, mut vertices) = (0, 0);
        for orthographic in [false, true] {
            s.scene.camera.orthographic = orthographic;
            s.invalidate(true, cx);
            let world = s.scene.world_transform(id).unwrap();
            let mesh = mesh(s, id);
            let place = |i: u32| world.transform_point3(mesh.positions[i as usize]);
            let seen = |p: Vec3| visible_in_query(s.scene.camera, s.visibility_query(), p);
            for step in 0..400_u32 {
                let pointer = Vec2::new(
                    140. + (step * 137 % 980) as f32,
                    50. + (step * 211 % 780) as f32,
                );
                let vertex = (0..mesh.positions.len() as u32)
                    .filter_map(|i| Some((s.world_to_screen(place(i))?.distance(pointer), i)))
                    .filter(|(distance, i)| {
                        *distance <= super::cage::PICK_PIXELS && seen(place(*i))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                assert_eq!(s.pick_cage_vertex(pointer), vertex.map(|(_, i)| i));
                vertices += usize::from(vertex.is_some());
                // The nearest edge whose closest point on screen is in view.
                let w = |p: Vec3| (s.view_projection() * p.extend(1.)).w;
                let edge = mesh
                    .edges()
                    .into_iter()
                    .filter_map(|edge| {
                        let ends = edge.map(place);
                        let [a, b] = ends.map(|p| s.world_to_screen(p));
                        let (a, b) = (a?, b?);
                        let t = (pointer - a).dot(b - a) / (b - a).length_squared();
                        let t = t.clamp(0., 1.);
                        let along = t * w(ends[0]) / ((1. - t) * w(ends[1]) + t * w(ends[0]));
                        let distance = pointer.distance(a.lerp(b, t));
                        (distance <= super::cage::PICK_PIXELS && seen(ends[0].lerp(ends[1], along)))
                            .then_some((distance, edge))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                let picked = s.pick_cage_edge(pointer);
                assert_eq!(picked.is_some(), edge.is_some(), "at {pointer}");
                if let (Some((picked, t)), Some((distance, _))) = (picked, edge) {
                    edges += 1;
                    // Two edges can be equally near where they meet.
                    let at = place(picked[0]).lerp(place(picked[1]), t);
                    let found = s.world_to_screen(at).unwrap().distance(pointer);
                    assert!((found - distance).abs() < 0.01, "{found} {distance}");
                }
            }
        }
        assert!(edges > 100 && vertices > 50, "{edges} {vertices}");
    });
}

#[gpui::test]
fn a_drag_keeps_the_dots_that_were_in_view(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        let id = edit(s, cube(), EditMode::Vertex, w, cx);
        let shown = |s: &Studio| -> Vec<u32> {
            let wire = s.cage_wire().unwrap();
            wire.vertices.iter().map(|(i, _)| *i).collect()
        };
        let before = shown(s);
        assert_eq!(before.len(), 7);
        select(s, before.iter().take(1).copied().map(MeshElement::Vertex));
        s.last_mouse = Vec2::new(500., 400.);
        s.start_transform(Tool::Move, None, true, cx);
        s.mouse_move(&moved(Vec2::new(530., 380.)), w, cx);
        assert_eq!(shown(s), before);
        assert!(
            s.surface_query.get().is_none(),
            "a pointer move rebuilt the ray query"
        );
        let moved_to = mesh(s, id).positions[before[0] as usize];
        assert_eq!(s.cage_wire().unwrap().vertices[0].1, moved_to);
        // The end of the drag looks again.
        s.finish_transform(false, cx);
        shown(s);
        assert!(s.surface_query.get().is_some());
        // Without dots to test, an edit costs no ray query.
        edit(s, grid(150), EditMode::Edge, w, cx);
        assert!(s.cage_wire().unwrap().vertices.is_empty());
        assert!(s.surface_query.get().is_none());
        // Repaints with nothing changed reuse everything.
        let (first, second) = (s.cage_wire().unwrap(), s.cage_wire().unwrap());
        assert!(std::rc::Rc::ptr_eq(&first, &second));
    });
}

#[gpui::test]
fn a_loop_cut_preview_is_clipped_once_per_view(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        front_view(s);
        edit(s, cube(), EditMode::Edge, w, cx);
        let at = s.world_to_screen(Vec3::new(1., 0., 1.)).unwrap();
        model(s, ModelCommand::Tool(ToolKind::LoopCut), w, cx);
        s.tool_pointer(at, cx);
        let clip = |s: &Studio| {
            let preview = tool(s).preview.as_ref().unwrap();
            s.clip_lines(&preview.lines, &preview.clipped)
        };
        let first = clip(s);
        // Of a loop around the cube, the front is in view.
        assert!(!first[0].is_empty() && !first[1].is_empty());
        s.tool_pointer(at + Vec2::new(0., 3.), cx);
        assert!(std::rc::Rc::ptr_eq(&first, &clip(s)));
        s.scene.camera.yaw += 0.1;
        assert!(!std::rc::Rc::ptr_eq(&first, &clip(s)));
    });
}

#[gpui::test]
fn an_even_loop_cut_lands_where_its_preview_is(cx: &mut TestAppContext) {
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        front_view(s);
        // Half as wide at the top as at the bottom.
        let mut tapered = cube();
        for p in &mut tapered.positions {
            if p.y > 0. {
                p.x *= 0.5;
            }
        }
        let id = edit(s, tapered, EditMode::Edge, w, cx);
        let at = s.world_to_screen(Vec3::new(0., -1., 1.)).unwrap();
        let lines = |s: &Studio| tool(s).preview.as_ref().unwrap().lines.clone();
        let cut_along = |s: &Studio, lines: &[[Vec3; 2]]| {
            let cut = &mesh(s, id).positions[8..];
            assert_eq!(cut.len(), 4);
            for p in cut {
                assert!(
                    lines.iter().flatten().any(|q| q.distance(*p) < 1e-4),
                    "{p} is not on the preview {lines:?}"
                );
            }
        };
        model(s, ModelCommand::Tool(ToolKind::LoopCut), w, cx);
        s.tool_pointer(at, cx);
        let centred = lines(s);
        s.model_tool_key(&key("e"), w, cx);
        let even = lines(s);
        assert_ne!(even, centred, "Even did not change the preview");
        s.model_tool_key(&key("f"), w, cx);
        let flipped = lines(s);
        assert_ne!(flipped, even, "Flip did not change the preview");
        s.model_tool_key(&key("enter"), w, cx);
        cut_along(s, &flipped);
        // Both stay on for the next tool, whose first click cuts too.
        s.execute(Command::Undo, w, cx);
        model(s, ModelCommand::Tool(ToolKind::LoopCut), w, cx);
        s.tool_pointer(at, cx);
        assert_eq!(lines(s), flipped);
        s.tool_mouse_down(MouseButton::Left, at, 1, w, cx);
        cut_along(s, &flipped);
    });
}

#[gpui::test]
fn sizing_the_brush_from_a_panel_starts_inside(cx: &mut TestAppContext) {
    use crate::sculpt::SculptCommand;
    let window = studio(cx);
    with(window, cx, |s, w, cx| {
        edit(s, cube(), EditMode::Object, w, cx);
        s.execute(Command::Sculpt(SculptCommand::Toggle), w, cx);
        s.execute(Command::FrameSelected, w, cx);
        assert_eq!(s.status, "Selection framed");
        s.sculpt.radius_px = 60.;
        s.sculpt.brush_mut().strength = 0.5;
        s.mouse_move(&moved(Vec2::new(998., 400.)), w, cx);
    });
    rest_pointer(window, Vec2::new(1250., 400.), cx);
    with(window, cx, |s, w, cx| {
        assert!(s.sculpt_key(&key("f"), w, cx));
        s.mouse_move(&moved(Vec2::new(996., 400.)), w, cx);
        assert_eq!(s.sculpt.radius_px, 60.);
        s.mouse_move(&moved(Vec2::new(976., 400.)), w, cx);
        assert!((s.sculpt.radius_px - 40.).abs() < 1e-3);
        s.sculpt_key(&key("enter"), w, cx);
    });
    rest_pointer(window, Vec2::new(1250., 400.), cx);
    with(window, cx, |s, w, cx| {
        assert!(s.sculpt_key(&key("shift-f"), w, cx));
        s.mouse_move(&moved(Vec2::new(996., 400.)), w, cx);
        assert_eq!(s.sculpt.current().strength, 0.5);
        s.mouse_move(&moved(Vec2::new(976., 400.)), w, cx);
        assert!((s.sculpt.current().strength - 0.4).abs() < 1e-3);
        s.sculpt_key(&key("escape"), w, cx);
        assert_eq!(s.sculpt.current().strength, 0.5);
    });
}

#[gpui::test]
fn push_pull_and_chamfer_keys_start_inside(cx: &mut TestAppContext) {
    use crate::cad_tools::{Tool as CadTool, ToolCommand};
    use supersolid_core::{
        FaceRef, FeatureKind, FeatureOperation, PartData, Placement, PrimitiveFeature,
        PrimitiveShape,
    };
    let window = studio(cx);
    let id = with(window, cx, |s, _, cx| {
        front_view(s);
        s.scene.camera.pitch = 0.4;
        let mut part = PartData::new(0, "Box");
        part.push_feature(
            "Box",
            FeatureKind::Primitive(PrimitiveFeature {
                shape: PrimitiveShape::Box {
                    size: Vec3::splat(2.),
                },
                placement: Placement::default(),
                operation: FeatureOperation::Join,
            }),
        );
        let id = s.scene.add_part("Box", part).unwrap();
        // What the kernel makes of it: one group of triangles per side.
        let mut sides = cube();
        sides.groups = (0..sides.faces.len() as u32).collect();
        let (part, stamp) = s.scene.object_part(id).map(|p| (p.id, p.stamp)).unwrap();
        assert!(
            s.scene
                .set_part_tessellation(part, stamp, Some(sides), Vec::new())
                .unwrap()
        );
        s.select_objects([id].into(), Some(id));
        s.invalidate(true, cx);
        id
    });
    let distance = |s: &Studio| match s.cad_tool.tool.as_ref().expect("the tool is running") {
        CadTool::PushPull(tool) => tool.active.as_ref().expect("the face follows").distance,
        CadTool::Chamfer(tool) => tool.distance,
        CadTool::Sketch(_) => panic!("not a sketch tool"),
    };
    type Start = fn(&mut Studio, &mut Window, &mut Context<Studio>);
    let starts: [(&str, EditMode, Start); 5] = [
        ("E", EditMode::Face, |s, w, cx| {
            assert!(s.cad_tool_key(&key("e"), w, cx));
        }),
        ("P", EditMode::Face, |s, w, cx| {
            assert!(s.cad_tool_key(&key("p"), w, cx));
        }),
        ("Push/Pull", EditMode::Face, |s, w, cx| {
            s.execute(Command::CadTool(ToolCommand::PushPull), w, cx)
        }),
        ("the chamfer key", EditMode::Edge, |s, w, cx| {
            assert!(s.cad_tool_key(&key(crate::platform_shortcut("cmd-b", "ctrl-b")), w, cx));
        }),
        ("Chamfer", EditMode::Edge, |s, w, cx| {
            s.execute(Command::CadTool(ToolCommand::Chamfer), w, cx)
        }),
    ];
    for (name, mode, start) in starts {
        // It left the viewport at one height and comes back at another.
        with(window, cx, |s, w, cx| {
            s.mouse_move(&moved(Vec2::new(990., 700.)), w, cx);
        });
        rest_pointer(window, Vec2::new(1250., 120.), cx);
        with(window, cx, |s, w, cx| {
            s.edit_mode = mode;
            s.cad_tool.edit.object = Some(id);
            s.cad_tool.edit.faces = vec![FaceRef {
                point: Vec3::Y,
                normal: Vec3::Y,
            }];
            if mode == EditMode::Edge {
                s.execute(Command::SelectAll, w, cx);
            }
            start(s, w, cx);
            let from = Vec2::new(850., 420.);
            s.mouse_move(&moved(from), w, cx);
            assert_eq!(distance(s), 0., "{name} counted the way in");
            let far = [Vec2::NEG_Y, Vec2::Y, Vec2::NEG_X, Vec2::X].map(|way| {
                s.mouse_move(&moved(from + way * 120.), w, cx);
                distance(s).abs()
            });
            assert!(
                far.iter().any(|d| *d > 0.1),
                "{name} does not follow: {far:?}"
            );
            s.cancel_cad_tool(cx);
        });
    }
}

#[gpui::test]
fn a_new_project_leaves_the_unwrap_behind(cx: &mut TestAppContext) {
    let window = studio(cx);
    let mut plain = cube();
    plain.attributes.uv_maps.clear();
    let unwrap = |s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>| {
        let id = edit(s, plain.clone(), EditMode::Face, w, cx);
        select(s, (0..6).map(MeshElement::Face));
        model(s, ModelCommand::Unwrap(false), w, cx);
        assert!(s.status.starts_with("Unwrapping"), "{}", s.status);
        id
    };
    let id = with(window, cx, |s, w, cx| {
        unwrap(s, w, cx);
        let running = s.model.unwrapping.clone().unwrap();
        s.dirty = false;
        s.execute(Command::New, w, cx);
        assert!(running.load(std::sync::atomic::Ordering::Relaxed));
        assert_ne!(s.model_hints(), Some(vec![("Esc", "Cancel unwrap")]));
        unwrap(s, w, cx)
    });
    cx.run_until_parked();
    with(window, cx, |s, w, cx| {
        assert!(mesh(s, id).active_uv_map().is_some(), "{}", s.status);
        // A scene an agent puts in its place ends it too.
        unwrap(s, w, cx);
        s.adopt_restored_scene(Scene::empty(), "Restored", &[], false, cx);
        assert!(s.model.unwrapping.is_none());
    });
}

#[gpui::test]
fn unwrapping_runs_in_the_background(cx: &mut TestAppContext) {
    let window = studio(cx);
    let id = with(window, cx, |s, w, cx| {
        let mut plain = cube();
        plain.attributes.uv_maps.clear();
        let id = edit(s, plain, EditMode::Face, w, cx);
        select(s, (0..6).map(MeshElement::Face));
        id
    });
    let mapped = |s: &Studio| mesh(s, id).active_uv_map().is_some();
    let unwrap = |cx: &mut TestAppContext| {
        with(window, cx, |s, w, cx| {
            model(s, ModelCommand::Unwrap(false), w, cx);
            assert!(!mapped(s), "it ran on the UI thread");
            assert!(s.status.starts_with("Unwrapping"), "{}", s.status);
            assert_eq!(s.model_hints(), Some(vec![("Esc", "Cancel unwrap")]));
        });
    };
    // Called off.
    unwrap(cx);
    with(window, cx, |s, w, cx| {
        assert!(s.model_key(&key("escape"), w, cx));
    });
    cx.run_until_parked();
    with(window, cx, |s, _, _| {
        assert_eq!(s.status, "Unwrap cancelled");
        assert!(!mapped(s) && !s.history.can_undo());
    });
    // The mesh changed meanwhile.
    unwrap(cx);
    with(window, cx, |s, _, cx| {
        let center = s.selection_center().unwrap();
        s.move_selection_median(0, center.x + 1., cx);
    });
    cx.run_until_parked();
    with(window, cx, |s, _, _| {
        assert!(s.status.starts_with("The mesh changed"), "{}", s.status);
        assert!(!mapped(s));
    });
    // Done, but only once the move in progress has ended.
    unwrap(cx);
    with(window, cx, |s, _, cx| {
        s.start_transform(Tool::Move, None, true, cx);
    });
    cx.run_until_parked();
    with(window, cx, |s, _, cx| {
        assert!(!mapped(s));
        s.finish_transform(true, cx);
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    cx.run_until_parked();
    with(window, cx, |s, w, cx| {
        assert!(mapped(s), "{}", s.status);
        assert!(s.model.unwrapping.is_none());
        s.execute(Command::Undo, w, cx);
        assert!(!mapped(s), "unwrapping is one undo step");
    });
}

#[test]
fn labels_name_the_keys_that_run_them() {
    use crate::ui::commands::command_info;
    // ⌘B in Object mode adds the modifier; this bakes a bevel into the mesh.
    assert_eq!(command_info(Command::Bevel).shortcut, None);
    let bevel = super::command_info(ModelCommand::AddBevelModifier);
    assert_eq!(
        bevel.shortcut,
        Some(crate::platform_shortcut("⌘ B", "Ctrl+B"))
    );
    // U opens the menu whose first row unwraps.
    let unwrap = super::command_info(ModelCommand::Unwrap(false));
    assert_eq!(unwrap.shortcut, Some("U then 1"));
}

#[test]
fn a_status_names_return_as_the_keyboard_does() {
    let key = crate::return_key();
    assert!(key == "Return" || key == "Enter");
    assert_eq!(
        crate::apply_hint!("Object name"),
        format!("Object name · {key} applies · Esc cancels")
    );
}
