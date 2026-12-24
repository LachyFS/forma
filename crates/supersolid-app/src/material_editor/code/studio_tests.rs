//! The Code tab in a whole Studio: which material a draft belongs to, what
//! applying it changes, and what happens to the `@ui` values.
use crate::app::Command;
use crate::material_editor::ColorTarget;
use crate::test_studio::{Fixture, two_cubes};
use gpui::{Bounds, Modifiers, MouseButton, Pixels, TestAppContext, point, px};
use supersolid_core::ShaderKind;
use supersolid_core::shader_code::PRESETS;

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
    f.update(|s, _, cx| s.adopt_restored_scene(scene, "Other", cx));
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
fn a_new_project_can_apply_code_when_the_old_one_was_compiling(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.show("code");
    write(&mut f, GLOSS);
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
    f.run(Command::Dock(crate::ui::dock::DockCommand::Toggle));
    f.run(Command::Undo);
    assert_eq!(f.material(a).custom_code, GLOSS);
    assert_eq!(f.material(a).custom_params["gloss"], [0.9]);
}

#[gpui::test]
fn live_apply_tries_again_when_the_shader_changed_under_it(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.show("code");
    write(&mut f, GLOSS);
    f.update(|s, _, cx| {
        s.apply_code(true, cx);
        let material = &mut s.scene.material_mut(a).unwrap().material;
        material.custom_code = "surface.roughness = 0.25;".into();
        material.shader = ShaderKind::Custom;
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
