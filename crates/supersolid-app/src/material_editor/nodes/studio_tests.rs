//! Editing graphs in a whole Studio: which material an edit reaches, when
//! its code follows, and what undo takes back.
use super::{Hit, NodeKind, ValueTarget, hit_test, layout};
use crate::app::{Command, Studio};
use crate::material_editor::ColorTarget;
use crate::material_editor::arrange::GRID;
use crate::test_studio::{Fixture, matches_graph};
use gpui::{Modifiers, MouseButton, Pixels, Point, TestAppContext, point, px};
use supersolid_core::shader_graph::{self as sg, ShaderGraph, Value};
use supersolid_core::{DenoiseQuality, Material, Primitive, ShaderKind, Vec3};

fn scale(node: u32) -> ValueTarget {
    ValueTarget::Input {
        node,
        input: "scale",
        component: None,
    }
}

fn scale_of(material: &Material, node: u32) -> f32 {
    let graph = material.graph.as_ref().unwrap();
    graph.node(node).unwrap().value("scale").unwrap().float()
}

/// The middle of where the canvas has `wanted`, in the window.
fn find(s: &Studio, wanted: impl Fn(Hit) -> bool) -> Point<Pixels> {
    let view = &s.material_editor.nodes;
    let graph = s.authoring_graph().unwrap();
    let size = view.bounds.get().size;
    let mut found = Vec::new();
    for y in (0..f32::from(size.height) as usize).step_by(4) {
        for x in (0..f32::from(size.width) as usize).step_by(4) {
            let local = [x as f32, y as f32];
            if wanted(hit_test(view, graph, local)) {
                found.push(local);
            }
        }
    }
    view.window(found[found.len() / 2])
}

fn click(f: &mut Fixture, position: Point<Pixels>) {
    f.cx.simulate_click(position, Modifiers::default());
}

fn drag(f: &mut Fixture, from: Point<Pixels>, stops: &[Point<Pixels>]) {
    f.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    for stop in stops {
        f.cx.simulate_mouse_move(*stop, MouseButton::Left, Modifiers::default());
    }
    f.cx.simulate_mouse_up(
        *stops.last().unwrap(),
        MouseButton::Left,
        Modifiers::default(),
    );
}

fn keys(f: &mut Fixture, keys: &str) {
    let command = crate::platform_shortcut("cmd", "ctrl");
    f.cx.simulate_keystrokes(&keys.replace("cmd", command));
}

/// Detach as the Material tab does: the OpenPBR values drive again.
fn detach(f: &mut Fixture, material: u64) {
    f.update(|s, _, _| {
        s.scene.material_mut(material).unwrap().material.shader = ShaderKind::Pbr;
    });
}

#[gpui::test]
fn a_graph_edit_compiles_for_its_material_after_the_selection_moves_on(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let [a, b] = f.materials;
    let noise = f.add_graph(a);
    f.add_graph(b);
    detach(&mut f, b);
    f.show("nodes");
    f.set_scale(a, noise, 12.);
    assert!(!matches_graph(&f.material(a)), "code waits for a pause");
    let other = f.objects[1];
    f.select(other);
    f.wait(300);
    assert!(matches_graph(&f.material(a)));
    assert_eq!(f.material(b).shader, ShaderKind::Pbr, "b was not edited");

    // Editing the second graph at once does not drop the first one's code.
    f.set_scale(a, noise, 14.);
    f.set_scale(b, noise, 3.);
    assert!(matches_graph(&f.material(a)));
    f.wait(300);
    assert!(matches_graph(&f.material(b)));
}

#[gpui::test]
fn undo_and_redo_within_the_pause_keep_code_and_graph_together(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    f.set_scale(a, noise, 12.);
    f.run(Command::Undo);
    assert_eq!(scale_of(&f.material(a), noise), 5.);
    f.run(Command::Redo);
    assert_eq!(scale_of(&f.material(a), noise), 12.);
    f.wait(300);
    assert!(matches_graph(&f.material(a)));

    // Undoing the edit that took a detached material back detaches it.
    f.run(Command::Undo);
    detach(&mut f, a);
    f.set_scale(a, noise, 20.);
    f.run(Command::Undo);
    f.wait(300);
    assert_eq!(f.material(a).shader, ShaderKind::Pbr);
}

#[gpui::test]
fn an_undo_step_another_tool_recorded_within_the_pause_gets_its_code(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let [a, b] = f.materials;
    let noise = f.add_graph(a);
    f.add_graph(b);
    detach(&mut f, b);
    f.set_scale(a, noise, 12.);
    let object = f.objects[1];
    f.update(|s, _, _| {
        s.history.checkpoint(&s.scene);
        s.scene.object_mut(object).unwrap().transform.translation.x = 4.;
    });
    f.wait(300);
    f.run(Command::Undo);
    assert_eq!(scale_of(&f.material(a), noise), 12.);
    assert!(matches_graph(&f.material(a)));
    assert_eq!(f.material(b).shader, ShaderKind::Pbr);
}

#[gpui::test]
fn undoing_another_tools_step_keeps_a_material_its_graph_took_back(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    let object = f.objects[1];
    // Detached, and driven by typed code instead of its graph.
    let other_shaders: [fn(&mut Material); 2] = [
        |material| material.shader = ShaderKind::Pbr,
        |material| material.custom_code = "surface.roughness = 0.2;".into(),
    ];
    for (round, set) in other_shaders.into_iter().enumerate() {
        f.update(|s, _, _| set(&mut s.scene.material_mut(a).unwrap().material));
        let scale = 12. + round as f32;
        f.set_scale(a, noise, scale);
        f.update(|s, _, _| {
            s.history.checkpoint(&s.scene);
            s.scene.object_mut(object).unwrap().transform.translation.x = 4.;
        });
        f.wait(300);
        f.run(Command::Undo);
        let after = f.material(a);
        assert_eq!(after.shader, ShaderKind::Custom);
        assert_eq!(scale_of(&after, noise), scale);
        assert!(matches_graph(&after));
    }
}

#[gpui::test]
fn undo_generates_code_only_for_graphs_that_were_edited(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let [a, b] = f.materials;
    let noise = f.add_graph(a);
    f.add_graph(b);
    // A mark that generating b's code again would wipe.
    f.update(|s, _, _| {
        let material = &mut s.scene.material_mut(b).unwrap().material;
        material.custom_code.push_str("// not touched\n");
    });
    f.set_scale(a, noise, 12.);
    f.set_scale(a, noise, 14.);
    f.run(Command::Undo);
    f.run(Command::Undo);
    f.run(Command::Redo);
    assert_eq!(scale_of(&f.material(a), noise), 12.);
    assert!(matches_graph(&f.material(a)));
    assert!(f.material(b).custom_code.ends_with("// not touched\n"));
}

#[gpui::test]
fn moving_or_collapsing_a_node_leaves_a_detached_material_detached(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    detach(&mut f, a);
    f.show("nodes");
    f.update(|s, _, cx| {
        s.toggle_collapse::<NodeKind>(vec![noise], cx);
        s.toggle_preview::<NodeKind>(noise, cx);
        s.arrange_graph(true, cx);
    });
    f.wait(300);
    let after = f.material(a);
    assert!(after.graph.as_ref().unwrap().node(noise).unwrap().collapsed);
    assert_eq!(after.shader, ShaderKind::Pbr);
    assert!(f.read(|s| s.dirty && s.history.can_undo()));
    // A value is part of the surface, so changing one drives it again.
    f.set_scale(a, noise, 12.);
    f.wait(300);
    assert_eq!(f.material(a).shader, ShaderKind::Custom);
}

#[gpui::test]
fn a_clicked_value_is_replaced_by_typing_and_kept_by_clicking_away(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    for exact in [1e-5_f32, 0.529_166_64] {
        f.update(|s, _, _| {
            let material = &mut s.scene.material_mut(a).unwrap().material;
            let graph = material.graph.as_mut().unwrap();
            graph.set_value(noise, "scale", Value::Float(exact));
            material.sync_graph().unwrap();
        });
        f.show("nodes");
        let field = f.read(|s| find(s, |hit| hit == Hit::Value(scale(noise))));
        let empty = f.read(|s| find(s, |hit| hit == Hit::Empty));
        click(&mut f, field);
        assert!(f.read(|s| s.material_editor.nodes.typing.is_some()));
        click(&mut f, empty);
        assert!(f.read(|s| s.material_editor.nodes.typing.is_none()));
        assert_eq!(scale_of(&f.material(a), noise), exact);
        assert!(f.read(|s| !s.dirty && !s.history.can_undo()));
    }
    let field = f.read(|s| find(s, |hit| hit == Hit::Value(scale(noise))));
    for (typed, value) in [
        ("5 enter", 5.),
        ("0 . 8 enter", 0.8),
        ("2 5 backspace enter", 2.),
        ("9 cmd-a 7 enter", 7.),
        ("6 e - 1 enter", 0.6),
        ("( 1 + 2 ) / 4 enter", 0.75),
        ("9 escape", 0.75),
    ] {
        click(&mut f, field);
        keys(&mut f, typed);
        assert_eq!(scale_of(&f.material(a), noise), value, "{typed}");
    }
    f.cx.write_to_clipboard(gpui::ClipboardItem::new_string("3.5".into()));
    click(&mut f, field);
    keys(&mut f, "cmd-v enter");
    assert_eq!(scale_of(&f.material(a), noise), 3.5);
}

#[gpui::test]
fn text_that_is_no_number_keeps_the_field_open_and_says_so(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    f.show("nodes");
    let field = f.read(|s| find(s, |hit| hit == Hit::Value(scale(noise))));
    let empty = f.read(|s| find(s, |hit| hit == Hit::Empty));
    click(&mut f, field);
    keys(&mut f, "0 . 5 0 . 8 enter");
    let open = |f: &Fixture| {
        f.read(|s| {
            let typing = s.material_editor.nodes.typing.as_ref();
            typing.map(|typing| typing.text.clone())
        })
    };
    assert_eq!(open(&f).as_deref(), Some("0.50.8"));
    assert!(f.read(|s| s.status.starts_with("Enter a number")));
    click(&mut f, empty);
    assert_eq!(open(&f).as_deref(), Some("0.50.8"));
    keys(&mut f, "backspace backspace enter");
    assert_eq!(open(&f), None);
    assert_eq!(scale_of(&f.material(a), noise), 0.5);
}

#[gpui::test]
fn an_angle_takes_the_degree_sign_it_shows(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    f.show("nodes");
    let mapping = f.update(|s, _, cx| {
        let kind = NodeKind::Mapping {
            mode: Default::default(),
        };
        s.add_node(kind, [0., 300.], None, cx).unwrap()
    });
    let angle = ValueTarget::Input {
        node: mapping,
        input: "rotation",
        component: Some(1),
    };
    let rotation = |f: &Fixture| {
        let graph = f.material(a).graph.unwrap();
        graph.node(mapping).unwrap().value("rotation").unwrap()
    };
    for (typed, value) in [
        ("4 5 ° enter", 45.),
        ("3 0 enter", 30.),
        ("6 0 d e g enter", 60.),
        ("( 9 0 + 4 5 ) / 2 ° enter", 67.5),
    ] {
        f.update(|s, _, _| s.start_typing::<NodeKind>(angle));
        keys(&mut f, typed);
        assert!(f.read(|s| s.material_editor.nodes.typing.is_none()));
        assert_eq!(rotation(&f), Value::Vec3([0., value, 0.]), "{typed}");
    }
    // A plain number is no angle.
    f.update(|s, _, _| s.start_typing::<NodeKind>(scale(noise)));
    keys(&mut f, "4 5 ° enter");
    assert!(f.read(|s| s.material_editor.nodes.typing.is_some()));
    assert_eq!(scale_of(&f.material(a), noise), 5.);
}

#[gpui::test]
fn a_typed_value_goes_to_the_graph_it_was_typed_for(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let [a, b] = f.materials;
    let noise = f.add_graph(a);
    f.add_graph(b);
    f.show("nodes");
    let field = f.read(|s| find(s, |hit| hit == Hit::Value(scale(noise))));
    click(&mut f, field);
    keys(&mut f, "9");
    f.update(|s, _, cx| s.open_node_search([0.; 2], String::new(), None, cx));
    let other = f.objects[1];
    f.select(other);
    assert_eq!(scale_of(&f.material(a), noise), 9.);
    assert_eq!(scale_of(&f.material(b), noise), 5.);
    f.read(|s| {
        let view = &s.material_editor.nodes;
        assert!(view.typing.is_none() && view.search.is_none());
    });
    f.run(Command::Undo);
    assert_eq!(scale_of(&f.material(a), noise), 5.);
}

#[gpui::test]
fn the_color_popover_closes_with_its_material_and_never_colors_another(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let [a, b] = f.materials;
    f.add_graph(a);
    f.add_graph(b);
    let before = f.material(b);
    let other = f.objects[1];
    let target = ColorTarget::Material("coat_color");
    for tab in ["nodes", "code"] {
        f.show(tab);
        let first = f.objects[0];
        f.select(first);
        f.update(|s, _, cx| s.open_color(target, point(px(300.), px(300.)), cx));
        // A drag that is still going when the selection changes.
        f.update(|s, _, cx| {
            s.select_objects([other].into_iter().collect(), Some(other));
            s.set_color(a, target, [0.25, 0.5, 0.75], true, cx);
        });
        assert!(f.read(|s| s.material_editor.color.is_none()), "{tab}");
        assert_eq!(f.material(b), before);
        assert_eq!(f.material(a).coat_color, Vec3::new(0.25, 0.5, 0.75));
        f.run(Command::Undo);
    }
}

#[gpui::test]
fn the_color_popover_closes_on_escape_a_click_elsewhere_and_another_tab(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.add_graph(a);
    let is_open = |f: &Fixture| f.read(|s| s.material_editor.color.is_some());
    for tab in ["nodes", "code"] {
        f.show(tab);
        let open = |f: &mut Fixture| {
            f.update(|s, _, cx| {
                let target = ColorTarget::Material("coat_color");
                s.open_color(target, point(px(300.), px(300.)), cx)
            });
            assert!(is_open(f), "{tab}");
        };
        // From the tab's own keyboard focus, then from the viewport's.
        open(&mut f);
        keys(&mut f, "escape");
        assert!(!is_open(&f), "{tab}");
        open(&mut f);
        f.update(|s, window, cx| window.focus(&s.focus, cx));
        keys(&mut f, "escape");
        assert!(!is_open(&f), "{tab}");
        open(&mut f);
        click(&mut f, point(px(20.), px(200.)));
        assert!(!is_open(&f), "{tab}");
        open(&mut f);
        f.show(if tab == "nodes" { "code" } else { "nodes" });
        assert!(!is_open(&f), "{tab}");
    }
}

#[gpui::test]
fn choosing_what_is_already_set_records_nothing(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    f.show("nodes");
    let mix = f.update(|s, _, cx| {
        let kind = NodeKind::Mix {
            blend: Default::default(),
            clamp: false,
        };
        let mix = s.add_node(kind, [0., 300.], None, cx).unwrap();
        s.arrange_graph(true, cx);
        mix
    });
    f.set_scale(a, noise, 12.);
    f.run(Command::Undo);
    f.update(|s, _, _| s.dirty = false);
    f.update(|s, _, cx| {
        s.set_node_option::<NodeKind>(mix, 0, 0, cx);
        s.arrange_graph(true, cx);
    });
    let quality = f.read(|s| s.settings.denoise.quality);
    f.run(Command::SetDenoiseQuality(quality));
    f.read(|s| assert!(s.history.can_redo() && !s.dirty));
    let other = match quality {
        DenoiseQuality::High => DenoiseQuality::Balanced,
        _ => DenoiseQuality::High,
    };
    f.run(Command::SetDenoiseQuality(other));
    f.read(|s| assert!(!s.history.can_redo() && s.dirty));
}

#[gpui::test]
fn a_drag_records_its_step_with_the_first_change(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    f.show("nodes");
    let position = |f: &Fixture| {
        let material = f.material(a);
        material.graph.unwrap().node(noise).unwrap().position
    };
    let start = position(&f);
    f.set_scale(a, noise, 12.);
    let zoom = f.read(|s| s.material_editor.nodes.zoom);
    // The first move snaps the node back to where it was.
    let header = f.read(|s| find(s, |hit| hit == Hit::Header(noise)));
    let nudge = px(GRID * 0.4 * zoom);
    let far = px(GRID * 3. * zoom);
    drag(
        &mut f,
        header,
        &[header + point(nudge, px(0.)), header + point(far, px(0.))],
    );
    assert_ne!(position(&f), start);
    f.run(Command::Undo);
    assert_eq!(position(&f), start);
    assert_eq!(scale_of(&f.material(a), noise), 12., "only the move");

    // The same for a value that starts at the end of its range.
    f.set_scale(a, noise, 100.);
    let field = f.read(|s| find(s, |hit| hit == Hit::Value(scale(noise))));
    drag(
        &mut f,
        field,
        &[
            field + point(px(20.), px(0.)),
            field + point(px(-20.), px(0.)),
        ],
    );
    assert!(scale_of(&f.material(a), noise) < 100.);
    f.run(Command::Undo);
    assert_eq!(scale_of(&f.material(a), noise), 100.);
    f.run(Command::Undo);
    assert_eq!(scale_of(&f.material(a), noise), 12.);
}

#[gpui::test]
fn duplicating_stops_at_the_size_a_project_can_be_saved_with(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    f.add_graph(a);
    f.show("nodes");
    let count = |f: &Fixture| f.material(a).graph.unwrap().nodes.len();
    for _ in 0..10 {
        keys(&mut f, "cmd-a cmd-d");
    }
    assert!(count(&f) > sg::MAX_NODES / 2 && count(&f) <= sg::MAX_NODES);
    f.wait(300);
    f.read(|s| {
        assert!(s.status.contains("at most 128 nodes"), "{}", s.status);
        s.scene.validate().unwrap();
        // The nodes that were to be copied stay selected.
        let graph = s.authoring_graph().unwrap();
        let selected = &s.material_editor.nodes.selected;
        assert_eq!(selected.len(), graph.nodes.len());
        assert!(selected.iter().all(|id| graph.node(*id).is_some()));
    });
}

#[gpui::test]
fn a_shader_too_many_is_refused_before_it_blocks_saving(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let [a, b] = f.materials;
    let noise = f.add_graph(a);
    f.add_graph(b);
    f.update(|s, _, _| {
        for index in 1..32 {
            let id = s.scene.add(Primitive::Cube);
            let material = s.scene.material_slots(id)[0];
            let material = &mut s.scene.material_mut(material).unwrap().material;
            material.shader = ShaderKind::Custom;
            material.custom_language = supersolid_core::ShaderLanguage::Wgsl;
            material.custom_code = format!("surface.roughness = {index}.0 / 32.0;");
        }
        s.scene.validate().unwrap();
        s.history = Default::default();
        s.dirty = false;
    });
    // A and b share the 32nd shader. A different one for a is one too many.
    f.set_scale(a, noise, 12.);
    f.wait(300);
    assert_eq!(scale_of(&f.material(a), noise), 5.);
    let refused = |f: &Fixture| {
        f.read(|s| {
            assert!(
                s.status.contains("at most 32 different shaders"),
                "{}",
                s.status
            );
            assert!(!s.dirty && !s.history.can_undo());
            s.scene.validate().unwrap();
        });
    };
    refused(&f);
    // Nor does deleting or cutting say it is done when it is not.
    let graph = f.material(a).graph.unwrap();
    let link = graph.links[0].clone();
    f.update(|s, _, cx| {
        s.material_editor.nodes.selected = vec![noise];
        s.status.clear();
        s.delete_selected_nodes::<NodeKind>(cx);
    });
    refused(&f);
    f.update(|s, _, cx| {
        assert_eq!(s.material_editor.nodes.selected, [noise]);
        s.material_editor.nodes.selected_wire = Some(link.clone());
        s.status.clear();
        s.cut_link::<NodeKind>(link.clone(), cx);
    });
    refused(&f);
    f.read(|s| assert_eq!(s.material_editor.nodes.selected_wire.as_ref(), Some(&link)));
    assert_eq!(f.material(a).graph.unwrap(), graph);
    // Nodes still move, and a copy of a shader in use takes no room.
    f.show("nodes");
    f.update(|s, _, cx| {
        s.toggle_collapse::<NodeKind>(vec![noise], cx);
        s.new_slot_material(true, cx);
    });
    f.read(|s| {
        assert!(s.dirty);
        s.scene.validate().unwrap();
    });
    // A new graph is another shader, which has no room.
    let materials = f.read(|s| s.scene.materials.len());
    f.update(|s, _, cx| s.new_slot_material(false, cx));
    f.read(|s| {
        assert!(s.status.contains("at most 32 different shaders"));
        assert_eq!(s.scene.materials.len(), materials);
    });
}

#[gpui::test]
fn a_new_material_past_the_last_shader_is_refused_and_records_nothing(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    f.update(|s, _, _| {
        for _ in 0..30 {
            s.scene.add(Primitive::Cube);
        }
        assert_eq!(s.scene.materials.len(), 32);
        for (index, data) in s.scene.materials.iter_mut().enumerate() {
            data.material.shader = ShaderKind::Custom;
            data.material.custom_language = supersolid_core::ShaderLanguage::Wgsl;
            data.material.custom_code = format!("surface.roughness = {index}.0 / 32.0;");
        }
        s.scene.validate().unwrap();
    });
    // Something to redo, which a step that changes nothing would lose.
    let object = f.objects[0];
    f.run(Command::ToggleVisible(object));
    f.run(Command::Undo);
    f.update(|s, _, cx| s.new_slot_material(false, cx));
    f.read(|s| {
        assert!(
            s.status.contains("at most 32 different shaders"),
            "{}",
            s.status
        );
        assert_eq!(s.scene.materials.len(), 32);
        assert!(!s.history.can_undo() && s.history.can_redo());
    });
    // A copy shares its shader, so there is room for that.
    f.update(|s, _, cx| s.new_slot_material(true, cx));
    f.read(|s| {
        assert_eq!(s.scene.materials.len(), 33);
        s.scene.validate().unwrap();
    });
    f.run(Command::Undo);
    f.read(|s| assert!(s.scene.materials.len() == 32 && !s.history.can_undo()));
}

#[gpui::test]
fn converting_glass_keeps_it_clear(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let tint = Vec3::new(0.5, 1., 0.25);
    f.update(|s, _, _| {
        s.scene.material_mut(a).unwrap().material = Material {
            base_color: tint,
            base_metalness: 1.,
            ..Material::glass()
        };
    });
    let before = f.material(a);
    f.update(|s, _, cx| s.convert_material_to_nodes(cx));
    let after = f.material(a);
    assert_eq!(after.shader, ShaderKind::Custom);
    assert!(matches_graph(&after));
    assert_eq!(
        after.resolved_transmission(),
        before.resolved_transmission()
    );
    assert_eq!(after.resolved_metalness(), before.resolved_metalness());
    f.run(Command::Undo);
    assert_eq!(f.material(a), before);
}

#[gpui::test]
fn another_projects_graph_opens_with_nothing_left_over(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let noise = f.add_graph(a);
    f.show("nodes");
    f.set_scale(a, noise, 12.);
    let (mut scene, objects) = crate::test_studio::two_cubes();
    let same = scene.material_slots(objects[0])[0];
    assert_eq!(same, a, "ids start over in every project");
    let mut graph = ShaderGraph::new_default();
    let extra = graph.add_node(NodeKind::Noise, [-400., 0.]);
    assert_eq!(extra, noise);
    scene.material_mut(same).unwrap().material.graph = Some(graph);
    let expected = scene.material(same).unwrap().material.clone();
    f.update(|s, _, cx| {
        s.material_editor.nodes.selected = vec![noise];
        s.start_typing::<NodeKind>(scale(noise));
        s.material_editor.nodes.typing.as_mut().unwrap().text = "7".into();
        s.adopt_restored_scene(scene, "Other", &[], false, cx);
    });
    f.wait(300);
    assert_eq!(f.material(a), expected, "no pending code, no typed value");
    f.read(|s| {
        assert!(s.material_editor.nodes.selected.is_empty());
        assert!(s.material_editor.nodes.typing.is_none());
        let node = s.authoring_graph().unwrap().node(noise).unwrap();
        assert!(layout(&s.material_editor.nodes, s.authoring_graph().unwrap(), node).width > 0.);
    });
}

/// Undo takes away the graph a conversion made. The page left behind hands
/// every key on, and has the keyboard again when redo brings the graph back.
#[gpui::test]
fn the_keyboard_outlives_the_graph(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let a = f.materials[0];
    let path = std::env::temp_dir().join(format!("supersolid-keys-{}", std::process::id()));
    f.update(|s, _, _| s.path = Some(path.clone()));
    f.show("nodes");
    f.update(|s, _, cx| {
        s.convert_material_to_nodes(cx);
        s.open_node_search([20., 20.], String::new(), None, cx);
    });
    f.run(Command::Undo);
    assert!(f.material(a).graph.is_none());
    f.read(|s| assert!(s.material_editor.nodes.search.is_none()));

    keys(&mut f, "cmd-shift-z");
    assert!(f.material(a).graph.is_some(), "redo was not heard");
    keys(&mut f, "cmd-a");
    f.read(|s| assert!(!s.material_editor.nodes.selected.is_empty()));
    keys(&mut f, "cmd-z");
    assert!(f.material(a).graph.is_none());

    keys(&mut f, "cmd-k");
    assert!(f.read(|s| s.palette_open));
    keys(&mut f, "escape");
    assert!(!f.read(|s| s.palette_open));
    keys(&mut f, "cmd-s");
    f.cx.run_until_parked();
    let saved = std::fs::remove_file(&path);
    assert!(saved.is_ok(), "save was not heard: {saved:?}");
    keys(&mut f, "tab");
    assert!(f.read(|s| s.edit_mode.is_component()));
}

#[gpui::test]
fn the_keyboard_outlives_a_geometry_graph(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx);
    let object = f.objects[0];
    let modifiers = |f: &Fixture| f.read(|s| s.scene.object_modifiers(object).unwrap().len());
    f.show("nodes");
    f.update(|s, w, cx| {
        s.add_geometry_nodes(
            crate::material_editor::nodes::GeometryPreset::Passthrough,
            w,
            cx,
        )
    });
    assert_eq!(modifiers(&f), 1);
    keys(&mut f, "cmd-z");
    assert_eq!(modifiers(&f), 0);
    keys(&mut f, "cmd-shift-z");
    assert_eq!(modifiers(&f), 1, "redo was not heard");
}
