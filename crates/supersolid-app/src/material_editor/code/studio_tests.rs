//! The Code tab in a whole Studio: which material a draft belongs to, what
//! applying it changes, and what happens to the `@ui` values.
use crate::app::Command;
use crate::material_editor::ColorTarget;
use crate::test_studio::{Fixture, two_cubes};
use crate::ui::dock::DockCommand;
use gpui::{Bounds, Modifiers, MouseButton, Pixels, TestAppContext, point, px};
use supersolid_core::ShaderKind;
use supersolid_core::shader_code::PRESETS;
use supersolid_core::shader_graph::Value;

const GLOSS: &str = "// @ui float gloss 0..1 = 0.5\nsurface.roughness = gloss;\n";
const COATED: &str =
    "// @ui float gloss 0..1 = 0.5\nsurface.roughness = gloss;\nsurface.coat_weight = 1.0;\n";
const BANDS: &str = "// @ui int bands 2..6 = 3\nsurface.roughness = 1.0 / f32(bands);\n";
/// Longer than the pause before a check.
const PAUSE: u64 = 400;

/// Replace the editor's text, as typing or pasting over it does.
fn write(f: &mut Fixture, text: &str) {
    f.update(|s, _, cx| {
        let editor = s.shader_editor.clone().unwrap();
        editor.update(cx, |editor, cx| editor.set_text(text, cx));
    });
}

fn text(f: &mut Fixture) -> String {
    f.update(|s, _, cx| s.shader_editor.as_ref().unwrap().read(cx).text.clone())
}

fn param(f: &Fixture, material: u64, name: &str) -> Option<Vec<f32>> {
    f.material(material).custom_params.get(name).cloned()
}

fn pending(f: &mut Fixture) -> bool {
    f.update(|s, _, cx| s.code_draft_pending(cx))
}

/// GLOSS applied live, `after` milliseconds ago, and COATED compiling over it
/// with no check left to run.
fn compile_over_gloss(f: &mut Fixture, after: u64) {
    f.show("code");
    write(f, GLOSS);
    f.wait(PAUSE);
    assert_eq!(f.material(f.materials[0]).custom_code, GLOSS);
    f.wait(after);
    write(f, COATED);
    f.start(|s, _, cx| {
        s.material_editor.code.check_request += 1;
        s.apply_code(true, cx);
        assert!(s.shader_compiling);
    });
}

/// A command from the viewport, while what runs in the background still does.
fn run_from_viewport(f: &mut Fixture, command: Command) {
    f.start(|s, window, cx| {
        window.focus(&s.focus, cx);
        s.execute(command, window, cx);
    });
}

#[gpui::test]
fn a_draft_never_reaches_another_projects_material(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let [a, b] = f.materials;
    f.show("code");
    let [first, second] = f.objects;
    // One draft in the editor, one kept from the material shown before.
    write(&mut f, "surface.roughness = ;");
    f.select(second);
    write(&mut f, "surface.roughness = 0.75;");
    let (scene, _) = two_cubes();
    let expected = [a, b].map(|id| scene.material(id).unwrap().material.clone());
    f.update(|s, _, cx| s.adopt_restored_scene(scene, "Other", &[], false, cx));
    let template = text(&mut f);
    assert!(!template.starts_with("surface.roughness"));
    f.wait(PAUSE);
    for object in [second, first] {
        f.select(object);
        assert_eq!(text(&mut f), template);
        f.wait(PAUSE);
    }
    assert_eq!([a, b].map(|id| f.material(id)), expected);
}

#[gpui::test]
fn a_new_project_has_no_draft_while_the_code_tab_is_closed(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.show("code");
    f.wait(PAUSE);
    f.run(Command::Dock(DockCommand::Toggle));
    assert!(!pending(&mut f));
    f.run(Command::New);
    f.wait(PAUSE);
    assert!(!pending(&mut f));
}

#[gpui::test]
fn a_new_project_can_apply_code_when_the_old_one_was_compiling(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.show("code");
    // The template as it stands: New asks first when there is a draft.
    f.update(|s, window, cx| {
        s.dirty = false;
        s.apply_code(false, cx);
        assert!(s.shader_compiling);
        s.execute(Command::New, window, cx);
        assert!(!s.shader_compiling);
    });
    // Pick a mesh of the new scene; its startup part shows the tab too.
    f.show("code");
    write(&mut f, GLOSS);
    f.run(Command::ApplyShader);
    f.read(|s| {
        assert!(!s.shader_compiling);
        assert_eq!(s.authoring().unwrap().custom_code, GLOSS);
    });
}

#[gpui::test]
fn live_apply_keeps_a_value_changed_while_it_compiled(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.show("code");
    write(&mut f, GLOSS);
    f.wait(PAUSE);
    assert_eq!(f.material(a).custom_code, GLOSS);
    write(&mut f, COATED);
    f.update(|s, _, cx| {
        s.apply_code(true, cx);
        assert!(s.shader_compiling);
        assert!(s.set_param(0, vec![0.9], true, cx));
        s.scene.material_mut(a).unwrap().material.coat_roughness = 0.25;
    });
    let after = f.material(a);
    assert_eq!(after.custom_code, COATED);
    assert_eq!(after.custom_params["gloss"], [0.9]);
    assert_eq!(after.coat_roughness, 0.25);
    // The code came after the value, so it is undone first.
    f.run(Command::Dock(DockCommand::Toggle));
    f.run(Command::Undo);
    assert_eq!(f.material(a).custom_code, GLOSS);
    assert_eq!(f.material(a).custom_params["gloss"], [0.9]);
}

#[gpui::test]
fn undo_while_live_apply_compiles_is_not_taken_back(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    // Within the time live applies share a step, and after it.
    for after in [0, 3000] {
        compile_over_gloss(&mut f, after);
        run_from_viewport(&mut f, Command::Undo);
        f.wait(PAUSE);
        assert_eq!(f.material(a).shader, ShaderKind::Pbr);
        f.read(|s| assert!(!s.history.can_undo() && s.history.can_redo()));
        // The code is still there, for Apply or the next edit.
        assert_eq!(text(&mut f), COATED);
        assert!(pending(&mut f));
        f.run(Command::Redo);
        assert_eq!(f.material(a).custom_code, GLOSS);
        f.run(Command::ApplyShader);
        assert_eq!(f.material(a).custom_code, COATED);
        run_from_viewport(&mut f, Command::Undo);
        assert_eq!(f.material(a).custom_code, GLOSS);
        run_from_viewport(&mut f, Command::Undo);
        assert_eq!(f.material(a).shader, ShaderKind::Pbr);
        f.update(|s, _, _| s.history = Default::default());
    }
}

#[gpui::test]
fn undo_right_after_typing_is_not_taken_back(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.show("code");
    write(&mut f, GLOSS);
    f.wait(PAUSE);
    write(&mut f, COATED);
    run_from_viewport(&mut f, Command::Undo);
    f.wait(PAUSE);
    assert_eq!(f.material(a).shader, ShaderKind::Pbr);
    // Coming back to the tab or to the object is no reason to apply it.
    f.show("code");
    f.wait(PAUSE);
    let [first, second] = f.objects;
    f.select(second);
    f.wait(PAUSE);
    f.select(first);
    f.wait(PAUSE);
    assert_eq!(text(&mut f), COATED);
    assert_eq!(f.material(a).shader, ShaderKind::Pbr);
    // Typing on is, and it is a step of its own.
    write(&mut f, &format!("{COATED}// note\n"));
    f.wait(PAUSE);
    assert!(f.material(a).custom_code.ends_with("// note\n"));
    run_from_viewport(&mut f, Command::Undo);
    assert_eq!(f.material(a).shader, ShaderKind::Pbr);
}

#[gpui::test]
fn undo_holds_back_code_that_waits_for_the_compile_before_it(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    compile_over_gloss(&mut f, 0);
    f.start(|s, _, cx| {
        let editor = s.shader_editor.clone().unwrap();
        editor.update(cx, |editor, cx| editor.set_text(BANDS, cx));
    });
    f.start(|s, _, cx| s.apply_code(true, cx));
    assert!(f.read(|s| s.shader_compiling && s.material_editor.code.reapply));
    run_from_viewport(&mut f, Command::Undo);
    f.wait(PAUSE);
    assert_eq!(f.material(a).shader, ShaderKind::Pbr);
    assert_eq!(text(&mut f), BANDS);
}

#[gpui::test]
fn detaching_while_live_apply_compiles_is_not_taken_back(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    compile_over_gloss(&mut f, 0);
    run_from_viewport(&mut f, Command::SetShader(ShaderKind::Pbr));
    f.wait(PAUSE);
    assert_eq!(f.material(a).shader, ShaderKind::Pbr);
    assert_eq!(f.material(a).custom_code, GLOSS);
    assert!(pending(&mut f));
}

#[gpui::test]
fn a_graph_edit_while_live_apply_compiles_keeps_its_graph(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    f.show("code");
    write(&mut f, GLOSS);
    f.start(|s, _, cx| {
        s.apply_code(true, cx);
        assert!(s.shader_compiling);
        s.edit_graph(a, true, cx, |graph, _| {
            graph.set_value(noise, "scale", Value::Float(12.));
        });
    });
    f.wait(PAUSE);
    assert!(crate::test_studio::matches_graph(&f.material(a)));

    // Only moving a node is no other shader: the code applies.
    write(&mut f, COATED);
    f.start(|s, _, cx| {
        s.apply_code(true, cx);
        assert!(s.shader_compiling);
        s.edit_graph(a, true, cx, |graph, _| {
            graph.node_mut(noise).unwrap().position = [40., 40.];
        });
    });
    f.wait(PAUSE);
    assert_eq!(f.material(a).custom_code, COATED);
    run_from_viewport(&mut f, Command::Undo);
    let graph = f.material(a).graph.unwrap();
    assert_eq!(graph.node(noise).unwrap().position, [40., 40.]);
}

#[gpui::test]
fn a_live_apply_never_joins_another_tools_step(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.show("code");
    write(&mut f, GLOSS);
    f.wait(PAUSE);
    let object = f.objects[1];
    f.update(|s, _, _| {
        s.history.checkpoint(&s.scene);
        s.scene.object_mut(object).unwrap().transform.translation.x = 4.;
    });
    write(&mut f, COATED);
    f.wait(PAUSE);
    assert_eq!(f.material(a).custom_code, COATED);
    run_from_viewport(&mut f, Command::Undo);
    f.read(|s| {
        let object = s.scene.object(object).unwrap();
        assert_eq!(object.transform.translation.x, 4.);
    });
    assert_eq!(f.material(a).custom_code, GLOSS);
}

#[gpui::test]
fn picking_the_applied_preset_again_resets_its_values_once(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.show("code");
    let marble = PRESETS[0].code;
    f.update(|s, window, cx| s.choose_preset(marble, window, cx));
    f.wait(PAUSE);
    assert_eq!(f.material(a).custom_code, marble);
    let tune = |f: &mut Fixture| f.update(|s, _, cx| assert!(s.set_param(0, vec![7.], true, cx)));
    tune(&mut f);
    f.update(|s, window, cx| s.choose_preset(marble, window, cx));
    assert!(f.material(a).custom_params.is_empty(), "reset at once");

    // The values set after that belong to the user again.
    tune(&mut f);
    write(&mut f, &format!("{marble}// note\n"));
    f.wait(PAUSE);
    assert!(f.material(a).custom_code.ends_with("// note\n"));
    assert_eq!(param(&f, a, "scale"), Some(vec![7.]));
}

#[gpui::test]
fn a_preset_taken_back_before_it_applies_resets_nothing(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.show("code");
    let marble = PRESETS[0].code;
    f.update(|s, window, cx| s.choose_preset(marble, window, cx));
    f.wait(PAUSE);
    f.update(|s, _, cx| assert!(s.set_param(0, vec![7.], true, cx)));
    f.update(|s, window, cx| {
        s.choose_preset(PRESETS[1].code, window, cx);
        let editor = s.shader_editor.clone().unwrap();
        editor.update(cx, |editor, cx| editor.undo(false, cx));
    });
    assert_eq!(text(&mut f), marble);
    write(&mut f, &format!("{marble}// note\n"));
    f.wait(PAUSE);
    assert!(f.material(a).custom_code.ends_with("// note\n"));
    assert_eq!(param(&f, a, "scale"), Some(vec![7.]));
    // Applied, a preset does start from its own values.
    f.update(|s, window, cx| s.choose_preset(PRESETS[1].code, window, cx));
    f.wait(PAUSE);
    assert_eq!(f.material(a).custom_code, PRESETS[1].code);
    assert!(f.material(a).custom_params.is_empty());
}

#[gpui::test]
fn dragging_a_whole_number_from_where_it_is_can_be_undone(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.show("code");
    write(&mut f, BANDS);
    f.wait(PAUSE);
    let slider: Bounds<Pixels> =
        f.read(|s| *s.material_editor.code.sliders.borrow().get(&0).unwrap());
    let at = |share: f32| point(slider.left() + slider.size.width * share, slider.center().y);
    let none = Modifiers::default();
    // Pressed where it reads 3, dragged to 6.
    f.cx.simulate_mouse_down(at(0.25), MouseButton::Left, none);
    assert_eq!(param(&f, a, "bands"), None);
    f.cx.simulate_mouse_move(at(0.6), MouseButton::Left, none);
    f.cx.simulate_mouse_move(at(1.), MouseButton::Left, none);
    f.cx.simulate_mouse_up(at(1.), MouseButton::Left, none);
    assert_eq!(param(&f, a, "bands"), Some(vec![6.]));
    f.update(|s, window, cx| {
        window.focus(&s.focus, cx);
        s.execute(Command::Undo, window, cx);
    });
    assert_eq!(param(&f, a, "bands"), None, "back to 3");
    assert_eq!(f.material(a).custom_code, BANDS, "the code stays");
}

#[gpui::test]
fn escape_closes_a_popover_before_it_leaves_the_editor(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.show("code");
    let focused = |f: &mut Fixture| f.update(|s, window, cx| s.code_editor_focused(window, cx));
    f.update(|s, _, cx| {
        s.open_color(ColorTarget::Param(0), point(px(200.), px(200.)), cx);
        s.material_editor.code.presets = Some(point(px(200.), px(200.)));
    });
    assert!(focused(&mut f));
    f.cx.simulate_keystrokes("escape");
    f.read(|s| {
        assert!(s.material_editor.color.is_none());
        assert!(s.material_editor.code.presets.is_none());
    });
    assert!(focused(&mut f));
    f.cx.simulate_keystrokes("escape");
    assert!(!focused(&mut f));
}

/// Without a selected material the tab shows no editor to type in.
#[gpui::test]
fn the_studio_has_the_keyboard_when_the_tab_has_no_code(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let palette = crate::platform_shortcut("cmd-k", "ctrl-k");
    // The editor goes away while it has the keyboard, then never comes.
    for shown_first in [true, false] {
        if shown_first {
            f.show("code");
        }
        f.update(|s, _, cx| {
            s.select_objects(Default::default(), None);
            s.invalidate(false, cx);
        });
        if !shown_first {
            f.show("code");
        }
        f.cx.simulate_keystrokes(palette);
        assert!(f.read(|s| s.palette_open), "shown first: {shown_first}");
        f.cx.simulate_keystrokes("escape");
        assert!(!f.read(|s| s.palette_open));
        f.show("nodes");
    }
}
