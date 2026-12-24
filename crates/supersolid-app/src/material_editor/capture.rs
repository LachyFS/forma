//! `--ui-capture` states for the node and code tabs of the dock.
use crate::app::{Command, Studio};
use crate::capture::{Scenario, resize, restore_size};
use crate::ui::dock::{DockCommand, tabs};
use gpui::{Context, Window};
use supersolid_core::geometry_nodes::{GeometryNodesModifier, GeometryPreset};
use supersolid_core::shader_graph::{NodeKind, RampInterpolation, RampStop, ShaderGraph, Value};
use supersolid_core::{
    Material, Modifier, ModifierKind, Primitive, Scene, ShaderKind, ShaderLanguage, Vec3,
    shader_code,
};
use supersolid_render::RenderMode;

thread_local! {
    static SAVED: std::cell::RefCell<Option<(Scene, Option<u64>)>> = const {
        std::cell::RefCell::new(None)
    };
}

/// A sphere on a dark floor, selected, in Material Preview.
fn sphere_scene(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) -> u64 {
    SAVED.with(|saved| *saved.borrow_mut() = Some((s.scene.clone(), s.selected)));
    let mut scene = Scene::empty();
    let floor = scene.add(Primitive::Plane);
    if let Some(object) = scene.object_mut(floor) {
        object.name = "Floor".into();
        object.transform.scale = Vec3::splat(8.);
    }
    if let Some(material) = scene.object_material_mut(floor) {
        material.base_color = Vec3::splat(0.05);
        material.specular_roughness = 0.6;
    }
    let sphere = scene.add(Primitive::Sphere);
    if let Some(object) = scene.object_mut(sphere) {
        object.transform.translation = Vec3::new(0., 1., 0.);
    }
    scene.camera.target = Vec3::new(0., 0.95, 0.);
    scene.camera.yaw = 0.55;
    scene.camera.pitch = 0.2;
    scene.camera.distance = 4.2;
    s.scene = scene;
    s.select_objects([sphere].into_iter().collect(), Some(sphere));
    s.execute(Command::SetMode(RenderMode::MaterialPreview), w, cx);
    s.invalidate(true, cx);
    sphere
}

/// Noise through a color ramp into base color, with the noise also bumping
/// the normal, under a 0.4 coat.
pub(crate) fn showcase_graph() -> ShaderGraph {
    let mut graph = ShaderGraph::new_default();
    let surface = graph.surface_node().unwrap_or(1);
    let output = graph.output_node().unwrap_or(2);
    if let Some(node) = graph.node_mut(surface) {
        node.position = [-40., -150.];
    }
    if let Some(node) = graph.node_mut(output) {
        node.position = [230., -150.];
    }
    let coords = graph.add_node(NodeKind::TextureCoordinate, [-1010., -150.]);
    let mapping = graph.add_node(
        NodeKind::Mapping {
            mode: Default::default(),
        },
        [-800., -150.],
    );
    graph.set_value(mapping, "scale", Value::Vec3([1., 2.4, 1.]));
    let noise = graph.add_node(NodeKind::Noise, [-560., -150.]);
    graph.set_value(noise, "scale", Value::Float(4.5));
    graph.set_value(noise, "detail", Value::Float(7.));
    graph.set_value(noise, "roughness", Value::Float(0.58));
    graph.set_value(noise, "distortion", Value::Float(0.9));
    let ramp = graph.add_node(
        NodeKind::ColorRamp {
            interpolation: RampInterpolation::Ease,
            stops: vec![
                RampStop {
                    position: 0.36,
                    color: [0.012, 0.045, 0.07, 1.],
                },
                RampStop {
                    position: 0.52,
                    color: [0.6, 0.16, 0.035, 1.],
                },
                RampStop {
                    position: 0.66,
                    color: [0.86, 0.7, 0.45, 1.],
                },
            ],
        },
        [-310., -150.],
    );
    let bump = graph.add_node(NodeKind::Bump { invert: false }, [-310., 175.]);
    graph.set_value(bump, "strength", Value::Float(0.3));
    graph.set_value(bump, "distance", Value::Float(0.15));
    let links = [
        (coords, "generated", mapping, "vector"),
        (mapping, "vector", noise, "vector"),
        (noise, "fac", ramp, "fac"),
        (ramp, "color", surface, "base_color"),
        (noise, "fac", bump, "height"),
        (bump, "normal", surface, "normal"),
    ];
    for (from, out, to, input) in links {
        let _ = graph.connect(from, out, to, input);
    }
    graph
}

fn node_graph(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    resize(w, 1600., 1000.);
    let sphere = sphere_scene(s, w, cx);
    if let Some(material) = s.scene.object_material_mut(sphere) {
        *material = Material {
            coat_weight: 0.4,
            coat_roughness: 0.04,
            specular_roughness: 0.32,
            graph: Some(showcase_graph()),
            ..Material::default()
        };
        let _ = material.sync_graph();
    }
    s.invalidate(true, cx);
    // The default 40/60 split between preview and graph.
    s.panels.dock.sized = false;
    s.execute(Command::Dock(DockCommand::Show("nodes")), w, cx);
    let ramp = s.authoring_graph().and_then(|graph| {
        graph
            .nodes
            .iter()
            .find(|node| matches!(node.kind, NodeKind::ColorRamp { .. }))
            .map(|node| node.id)
    });
    let surface = s.authoring_graph().and_then(|graph| graph.surface_node());
    // Claim the graph now so the first frame keeps what is set up below.
    s.sync_material_editor(w, cx);
    let view = &mut s.material_editor.nodes;
    // Coat open (its weight is 0.4); Base closed, its linked color shown on
    // the group row.
    view.toggled_groups.extend(
        surface
            .into_iter()
            .flat_map(|id| [(id, "Coat"), (id, "Base")]),
    );
    view.selected = ramp.into_iter().collect();
    view.ramp_stop.extend(ramp.map(|id| (id, 1)));
    // The ramp's preview folded away from its header switch, so the noise
    // preview carries the look; then laid out by Arrange, not by hand.
    if let Some(material) = s.scene.object_material_mut(sphere)
        && let Some(node) = material
            .graph
            .as_mut()
            .and_then(|graph| ramp.and_then(|id| graph.node_mut(id)))
    {
        node.preview = false;
    }
    s.arrange_graph(false, cx);
    s.material_editor.nodes.needs_frame = true;
    s.status.clear();
    s.dirty = false;
    s.scene.camera.distance = 3.9;
}

/// The same graph at full size: three nodes selected with the noise active,
/// the pointer over the ramp's wire, which bends through a reroute point,
/// and the minimap showing because the graph no longer fits.
fn node_selection(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    node_graph(s, w, cx);
    let Some(graph) = s.authoring_graph() else {
        return;
    };
    let find = |matches: fn(&NodeKind) -> bool| {
        graph
            .nodes
            .iter()
            .find(|node| matches(&node.kind))
            .map(|node| (node.id, node.position))
    };
    let (Some(noise), Some(bump), Some(ramp), Some(surface)) = (
        find(|kind| matches!(kind, NodeKind::Noise)),
        find(|kind| matches!(kind, NodeKind::Bump { .. })),
        find(|kind| matches!(kind, NodeKind::ColorRamp { .. })),
        find(|kind| matches!(kind, NodeKind::OpenPbrSurface)),
    ) else {
        return;
    };
    let hovered = graph
        .links
        .iter()
        .find(|link| link.from == ramp.0 && link.input == "base_color")
        .cloned();
    // A bend in the gap before the surface, lifted above the ramp.
    let bend = [
        super::arrange::snap(surface.1[0] - 40.),
        super::arrange::snap(ramp.1[1] - 40.),
    ];
    if let (Some(link), Some(id)) = (hovered.clone(), s.authoring_material()) {
        s.edit_graph(id, false, cx, |graph, _| {
            graph.set_reroute_points(&link, vec![bend]);
        });
    }
    let view = &mut s.material_editor.nodes;
    view.selected = vec![bump.0, ramp.0, noise.0];
    view.hover_wire = hovered;
    view.needs_frame = false;
    view.zoom = 1.;
    // The bend near the top of the 1295 x 520 canvas, the noise left of
    // centre.
    view.pan = [420. - noise.1[0], 40. - bend[1]];
}

fn code_split(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    resize(w, 1600., 1000.);
    let sphere = sphere_scene(s, w, cx);
    let marble = shader_code::PRESETS
        .iter()
        .find(|preset| preset.name == "Marble")
        .map_or(shader_code::WGSL_TEMPLATE, |preset| preset.code);
    if let Some(material) = s.scene.object_material_mut(sphere) {
        *material = Material {
            shader: ShaderKind::Custom,
            custom_language: ShaderLanguage::Wgsl,
            custom_code: marble.to_owned(),
            ..Material::default()
        };
    }
    s.invalidate(true, cx);
    s.panels.dock.height = 450.;
    s.panels.dock.sized = true;
    s.execute(Command::Dock(DockCommand::Show("code")), w, cx);
    // Pair the code with the agent's log when that tab exists.
    s.panels.dock.split = tabs()
        .into_iter()
        .map(|tab| tab.id)
        .find(|id| *id == "agent");
    // A typo on one line: the check underlines it and lists it in Problems.
    let broken = marble.replace("let fine = ss_noise(", "let fine = ss_noize(");
    let line = broken
        .lines()
        .position(|line| line.contains("ss_noize"))
        .unwrap_or(0) as u32
        + 1;
    // Live off, so Apply is the commit; the caret sits just inside the
    // next line's `mix(` so its brackets show as a matched pair.
    s.material_editor.code.live = false;
    let next = broken.lines().nth(line as usize).unwrap_or_default();
    let column = next.find("mix(").map_or(1, |at| at + 5) as u32;
    if let Some(editor) = s.shader_editor.clone() {
        editor.update(cx, |editor, cx| {
            editor.set_text(&broken, cx);
            editor.goto(line + 1, column, cx);
        });
    }
    s.scene.camera.distance = 3.9;
}

/// A sphere wearing the Scatter on surface preset (denser and larger than
/// its defaults), selected, with its modifier at index 0.
fn scatter_scene(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) -> u64 {
    let sphere = sphere_scene(s, w, cx);
    s.set_inspector_tab(crate::ui::InspectorTab::Object, cx);
    if let Some(material) = s.scene.object_material_mut(sphere) {
        material.base_color = Vec3::new(0.32, 0.5, 0.36);
        material.specular_roughness = 0.55;
    }
    let mut nodes = GeometryNodesModifier::from_preset(GeometryPreset::ScatterOnSurface);
    let _ = nodes.graph.set_group_input(0, Value::Float(24.));
    let _ = nodes.graph.set_group_input(2, Value::Float(0.075));
    let mut modifier = Modifier::new(ModifierKind::Nodes(nodes));
    modifier.name = "Scatter".into();
    let _ = s.scene.add_modifier(sphere, modifier);
    s.invalidate(true, cx);
    sphere
}

/// The scatter graph in the node tab beside its result in the viewport.
fn geometry_graph(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    resize(w, 1600., 1000.);
    let sphere = scatter_scene(s, w, cx);
    s.model.modifiers.folded = false;
    s.model.modifiers.expanded.insert((sphere, 0));
    s.panels.dock.sized = false;
    s.execute(Command::Dock(DockCommand::Show("nodes")), w, cx);
    s.open_geometry_nodes(0, w, cx);
    // Select the instancing node so its wires stand out.
    let instance = s
        .geometry_graph()
        .and_then(|graph| graph.find_node("Instance").ok());
    s.material_editor.nodes.framed_for = s.node_target();
    s.material_editor.nodes.selected = instance.into_iter().collect();
    s.material_editor.nodes.needs_frame = true;
    s.status.clear();
    s.dirty = false;
    s.scene.camera.distance = 4.1;
}

/// The modifier row expanded: the graph's exposed inputs as fields.
fn geometry_modifier(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    resize(w, 1600., 1000.);
    let sphere = scatter_scene(s, w, cx);
    s.model.modifiers.folded = false;
    s.model.modifiers.expanded.insert((sphere, 0));
    s.status.clear();
    s.dirty = false;
    s.scene.camera.distance = 3.6;
}

fn leave(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    s.material_editor.nodes.domain = super::nodes::Domain::Shader;
    s.material_editor.nodes.geometry = None;
    s.material_editor.nodes.selected.clear();
    s.material_editor.nodes.hover_wire = None;
    s.model.modifiers.expanded.clear();
    if let Some((scene, selected)) = SAVED.with(|saved| saved.borrow_mut().take()) {
        s.scene = scene;
        s.dirty = false;
        s.select_objects(selected.into_iter().collect(), selected);
    }
    s.panels.dock.split = None;
    s.panels.dock.height = crate::ui::dock::DEFAULT_HEIGHT;
    s.panels.dock.sized = false;
    if s.panels.dock.open {
        s.execute(Command::Dock(DockCommand::Toggle), w, cx);
    }
    s.invalidate(true, cx);
    restore_size(s, w, cx);
}

pub(crate) fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "shot-u3-material-nodes",
            enter: node_graph,
            leave,
        },
        Scenario {
            name: "shot-nodes-selection",
            enter: node_selection,
            leave,
        },
        Scenario {
            name: "shot-u8-code-agent",
            enter: code_split,
            leave,
        },
        Scenario {
            name: "shot-geometry-nodes-scatter",
            enter: geometry_graph,
            leave,
        },
        Scenario {
            name: "shot-geometry-nodes-modifier",
            enter: geometry_modifier,
            leave,
        },
    ]
}
