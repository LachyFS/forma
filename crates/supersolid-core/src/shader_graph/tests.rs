use super::eval::{self, Coords, Evaluator};
use super::*;
use crate::{Material, ShaderKind, ShaderLanguage, TextureImage};
use std::sync::Arc;

/// Noise -> Color ramp -> base color, as in the U3 capture.
fn noise_ramp() -> (ShaderGraph, u32, u32) {
    let mut g = ShaderGraph::new_default();
    let surface = g.surface_node().unwrap();
    let noise = g.add_node(NodeKind::Noise, [-500.0, 0.0]);
    g.set_value(noise, "scale", Value::Float(8.0));
    let ramp = g.add_node(
        NodeKind::ColorRamp {
            interpolation: RampInterpolation::Linear,
            stops: vec![
                RampStop {
                    position: 0.3,
                    color: [0.05, 0.2, 0.1, 1.0],
                },
                RampStop {
                    position: 0.7,
                    color: [0.5, 0.8, 0.55, 1.0],
                },
            ],
        },
        [-250.0, 0.0],
    );
    g.connect(noise, "fac", ramp, "fac").unwrap();
    g.connect(ramp, "color", surface, "base_color").unwrap();
    (g, noise, ramp)
}

#[test]
fn default_graph_is_valid_and_inactive() {
    let g = ShaderGraph::new_default();
    assert!(g.issues().is_empty());
    assert!(!g.is_active());
    let code = g.generate_wgsl().unwrap();
    assert!(code.starts_with(GENERATED_MARKER));
    assert!(!code.contains("surface."), "{code}");
}

#[test]
fn noise_ramp_generates_ordered_bindings_and_one_assignment() {
    let (g, noise, ramp) = noise_ramp();
    assert!(g.is_active());
    let code = g.generate_wgsl().unwrap();
    let noise_at = code
        .find(&format!(
            "let n{noise}_fac = ss_noise(input.generated, n{noise}_in_scale,"
        ))
        .expect(&code);
    assert!(
        code.contains(&format!("let n{noise}_in_scale = 8.0;")),
        "{code}"
    );
    // Each node's comment heads its own bindings.
    assert!(
        code.find(&format!("// Noise texture {noise}")).unwrap()
            < code.find(&format!("// Color ramp {ramp}")).unwrap()
    );
    let ramp_at = code
        .find(&format!("let n{ramp}_t = clamp(n{noise}_fac"))
        .expect(&code);
    let assign = code
        .find(&format!("surface.color = n{ramp}_color;"))
        .expect(&code);
    assert!(noise_at < ramp_at && ramp_at < assign);
    assert_eq!(code.matches("surface.").count(), 1, "{code}");
}

#[test]
fn conversions_follow_socket_types() {
    let mut g = ShaderGraph::new_default();
    let surface = g.surface_node().unwrap();
    let checker = g.add_node(NodeKind::Checker, [0.0; 2]);
    let value = g.add_node(NodeKind::Value, [0.0; 2]);
    let coords = g.add_node(NodeKind::TextureCoordinate, [0.0; 2]);
    g.connect(checker, "color", surface, "specular_roughness")
        .unwrap();
    g.connect(value, "value", surface, "coat_color").unwrap();
    g.connect(coords, "object", surface, "base_metalness")
        .unwrap();
    let code = g.generate_wgsl().unwrap();
    assert!(code.contains(&format!(
        "surface.roughness = ss_luminance(n{checker}_color);"
    )));
    assert!(code.contains(&format!("surface.coat_color = vec3<f32>(n{value}_value);")));
    assert!(code.contains(&format!(
        "surface.metallic = dot(n{coords}_object, vec3<f32>(1.0 / 3.0));"
    )));
}

#[test]
fn shader_sockets_only_link_to_shaders() {
    let mut g = ShaderGraph::new_default();
    let surface = g.surface_node().unwrap();
    let output = g.output_node().unwrap();
    let noise = g.add_node(NodeKind::Noise, [0.0; 2]);
    assert!(g.connect(noise, "fac", output, "surface").is_err());
    assert!(g.connect(surface, "surface", noise, "scale").is_err());
    // A hand-written link of the wrong type is reported, not compiled.
    g.links.push(Link {
        from: noise,
        output: "fac".into(),
        to: output,
        input: "surface".into(),
    });
    assert!(
        g.issues()
            .iter()
            .any(|i| i.message.contains("cannot drive"))
    );
    assert!(g.generate_wgsl().is_err());
}

#[test]
fn cycles_are_refused_and_detected() {
    let mut g = ShaderGraph::new_default();
    let a = g.add_node(
        NodeKind::Math {
            op: MathOp::Add,
            clamp: false,
        },
        [0.0; 2],
    );
    let b = g.add_node(
        NodeKind::Math {
            op: MathOp::Add,
            clamp: false,
        },
        [0.0; 2],
    );
    g.connect(a, "value", b, "a").unwrap();
    let error = g.connect(b, "value", a, "a").unwrap_err();
    assert!(error.to_string().contains("loop"));
    assert!(g.connect(a, "value", a, "b").is_err());
    g.links.push(Link {
        from: b,
        output: "value".into(),
        to: a,
        input: "a".into(),
    });
    assert!(g.issues().iter().any(|i| i.message.contains("loop")));
}

#[test]
fn limits_and_structure_are_validated() {
    let mut g = ShaderGraph::new_default();
    for i in 0..MAX_NODES {
        g.add_node(NodeKind::Value, [i as f32, 0.0]);
    }
    assert!(g.issues().iter().any(|i| i.message.contains("at most")));

    let mut g = ShaderGraph::new_default();
    g.add_node(NodeKind::MaterialOutput, [0.0; 2]);
    assert!(g.validate().is_err());

    let mut g = ShaderGraph::new_default();
    g.add_node(NodeKind::OpenPbrSurface, [0.0; 2]);
    assert!(g.validate().is_err());

    let mut g = ShaderGraph::new_default();
    let ramp = g.add_node(
        NodeKind::ColorRamp {
            interpolation: RampInterpolation::Linear,
            stops: vec![
                RampStop {
                    position: 0.8,
                    color: [0.0; 4],
                },
                RampStop {
                    position: 0.2,
                    color: [1.0; 4],
                },
            ],
        },
        [0.0; 2],
    );
    assert!(g.issues().iter().any(|i| i.node == Some(ramp)));

    let mut g = ShaderGraph::new_default();
    let v = g.add_node(NodeKind::Value, [0.0; 2]);
    g.node_mut(v)
        .unwrap()
        .values
        .insert("value".into(), Value::Float(f32::NAN));
    assert!(g.validate().is_err());
}

#[test]
fn every_node_kind_generates_code() {
    // Feed every node into the surface through a math chain so each one
    // is emitted at least once.
    let mut g = ShaderGraph::new_default();
    let surface = g.surface_node().unwrap();
    let mut last: Option<u32> = None;
    for kind in NodeKind::catalog() {
        if matches!(kind, NodeKind::OpenPbrSurface | NodeKind::MaterialOutput) {
            continue;
        }
        let output = kind.outputs()[0].name;
        let id = g.add_node(kind, [0.0; 2]);
        let add = g.add_node(
            NodeKind::Math {
                op: MathOp::Add,
                clamp: false,
            },
            [0.0; 2],
        );
        g.connect(id, output, add, "a").unwrap();
        if let Some(previous) = last {
            g.connect(previous, "value", add, "b").unwrap();
        }
        last = Some(add);
    }
    g.connect(last.unwrap(), "value", surface, "base_weight")
        .unwrap();
    let code = g.generate_wgsl().unwrap();
    for name in [
        "ss_noise(",
        "ss_voronoi(",
        "ss_wave(",
        "ss_checker(",
        "ss_gradient(",
        "ss_brick(",
        "ss_ridged(",
        "ss_image(input, 0u",
        "ss_blend(",
        "ss_rotate_euler(",
        "ss_bump(",
        "ss_normal_map(",
        "ss_fresnel_dielectric(",
    ] {
        assert!(code.contains(name), "missing {name}");
    }
    assert!(code.len() < crate::MAX_SHADER_BYTES);
}

#[test]
fn bump_evaluates_height_at_offset_coordinates() {
    let mut g = ShaderGraph::new_default();
    let surface = g.surface_node().unwrap();
    let noise = g.add_node(NodeKind::Noise, [0.0; 2]);
    let bump = g.add_node(NodeKind::Bump { invert: false }, [0.0; 2]);
    g.connect(noise, "fac", bump, "height").unwrap();
    g.connect(bump, "normal", surface, "normal").unwrap();
    let code = g.generate_wgsl().unwrap();
    assert_eq!(code.matches("= ss_noise(").count(), 3, "{code}");
    assert!(code.contains(&format!("var bump{bump}_t = input;")));
    assert!(code.contains(&format!("ss_noise(bump{bump}_t.generated")));
    assert!(code.contains(&format!("surface.normal = n{bump}_normal;")));
}

#[test]
fn emission_and_subsurface_products_keep_the_unlinked_half() {
    let mut g = ShaderGraph::new_default();
    let surface = g.surface_node().unwrap();
    let rgb = g.add_node(NodeKind::Rgb, [0.0; 2]);
    let value = g.add_node(NodeKind::Value, [0.0; 2]);
    g.connect(rgb, "color", surface, "emission_color").unwrap();
    g.connect(value, "value", surface, "subsurface_radius")
        .unwrap();
    let code = g.generate_wgsl().unwrap();
    assert!(code.contains(&format!(
        "surface.emission = (n{rgb}_color) * (ss_material_emission(input).w);"
    )));
    assert!(code.contains(&format!(
        "surface.subsurface_radius = (ss_material_subsurface(input).xyz) * (n{value}_value);"
    )));
    assert_eq!(code.matches("surface.emission").count(), 1);
}

#[test]
fn material_sync_round_trips_through_json() {
    let (g, _, _) = noise_ramp();
    let mut m = Material {
        coat_weight: 0.4,
        graph: Some(g),
        ..Material::default()
    };
    m.sync_graph().unwrap();
    assert_eq!(m.shader, ShaderKind::Custom);
    assert_eq!(m.custom_language, ShaderLanguage::Wgsl);
    assert!(m.code_from_graph());
    m.validate().unwrap();
    let json = serde_json::to_string(&m).unwrap();
    assert!(json.contains("\"graph\""));
    assert!(json.contains("\"type\":\"noise\""));
    let back: Material = serde_json::from_str(&json).unwrap();
    assert_eq!(back, m);
    // Older generator output is replaced on load.
    let stale = json.replace("ss_noise(", "ss_noise_old(");
    let fresh: Material = serde_json::from_str(&stale).unwrap();
    assert_eq!(fresh.custom_code, m.custom_code);
    // Materials without a graph serialize as before.
    let plain = serde_json::to_string(&Material::default()).unwrap();
    assert!(!plain.contains("graph") && !plain.contains("custom_params"));
}

#[test]
fn presets_keep_graph_and_parameters() {
    let (g, _, _) = noise_ramp();
    let mut m = Material {
        graph: Some(g.clone()),
        ..Material::default()
    };
    m.custom_params.insert("scale".into(), vec![3.0]);
    m.apply_preset(crate::MaterialPreset::Gold);
    assert_eq!(m.graph, Some(g));
    assert_eq!(m.custom_params["scale"], vec![3.0]);
}

#[test]
fn convert_material_wires_texture_slots_like_the_renderer() {
    let image = Arc::new(TextureImage {
        name: "t.png".into(),
        width: 1,
        height: 1,
        rgba: vec![128, 128, 255, 255],
    });
    let mut m = Material {
        base_color: Vec3::new(0.5, 0.25, 1.0),
        normal_strength: 0.7,
        ..Material::default()
    };
    m.textures[0] = Some(image.clone());
    m.textures[1] = Some(image.clone());
    m.textures[3] = Some(image);
    let g = ShaderGraph::from_material(&m);
    assert!(g.issues().is_empty(), "{:?}", g.issues());
    let surface = g.surface_node().unwrap();
    for input in ["base_color", "specular_roughness", "normal"] {
        assert!(g.link_into(surface, input).is_some(), "{input}");
    }
    let code = g.generate_wgsl().unwrap();
    assert!(code.contains("ss_image(input, 0u"));
    assert!(code.contains("ss_blend(2u, "), "{code}");
    assert!(code.contains(" = vec3<f32>(0.5, 0.25, 1.0);"), "{code}");
    assert!(code.contains("ss_normal_map(input.smooth_normal"));
    assert!(code.contains(" = 0.7;"), "{code}");
    // Untextured materials convert to the two default nodes.
    let plain = ShaderGraph::from_material(&Material::default());
    assert_eq!(plain.nodes.len(), 2);
}

#[test]
fn duplicate_copies_internal_links_only() {
    let (mut g, noise, ramp) = noise_ramp();
    let copies = g
        .duplicate(&[noise, ramp, g.surface_node().unwrap()], [10.0, 10.0])
        .unwrap();
    assert_eq!(copies.len(), 2);
    assert!(
        g.link_into(copies[1], "fac")
            .is_some_and(|l| l.from == copies[0])
    );
    assert_eq!(g.nodes.len(), 6);
    g.remove_nodes(&copies);
    assert_eq!(g.nodes.len(), 4);
    assert_eq!(g.links.len(), 3);
}

#[test]
fn material_values_round_trip_through_openpbr_inputs() {
    let mut m = Material::default();
    for def in OPENPBR_INPUTS {
        if def.fallback != Fallback::Material {
            continue;
        }
        let value = material_value(&m, def.name).unwrap_or_else(|| panic!("{}", def.name));
        set_material_value(&mut m, def.name, value);
    }
    assert_eq!(m, Material::default());
    set_material_value(&mut m, "coat_weight", Value::Float(0.4));
    set_material_value(&mut m, "specular_ior", Value::Float(9.0));
    assert_eq!(m.coat_weight, 0.4);
    assert_eq!(m.specular_ior, 3.0);
    m.validate().unwrap();
}

#[test]
fn cpu_library_matches_expected_ranges() {
    let mut low: f32 = 1.0;
    let mut high: f32 = 0.0;
    for i in 0..400 {
        let p = Vec3::new(i as f32 * 0.173, i as f32 * 0.071, 0.3);
        let n = eval::noise(p, 3.0, 4.0, 0.5, 0.0);
        low = low.min(n);
        high = high.max(n);
        assert!((0.0..=1.0).contains(&n));
        let (d, c, _) = eval::voronoi(p, 4.0, 1.0, false);
        assert!((0.0..1.8).contains(&d) && c.max_element() <= 1.0);
        assert!(eval::voronoi_edge(p, 4.0, 1.0) >= -1e-4);
    }
    assert!(high - low > 0.3, "noise has contrast: {low}..{high}");
    // Perlin noise is zero on the lattice.
    assert_eq!(eval::perlin(Vec3::new(3.0, -2.0, 5.0)), 0.0);
    assert_eq!(eval::checker(Vec3::new(0.05, 0.05, 0.0), 5.0), 1.0);
    assert_eq!(eval::checker(Vec3::new(0.25, 0.05, 0.0), 5.0), 0.0);
    let hsv = eval::rgb_to_hsv(Vec3::new(0.2, 0.6, 0.4));
    assert!(
        (eval::hsv_to_rgb(hsv) - Vec3::new(0.2, 0.6, 0.4))
            .abs()
            .max_element()
            < 1e-5
    );
    assert_eq!(eval::hash_u32(0), 0);
    assert_ne!(eval::hash_u32(1), eval::hash_u32(2));
}

#[test]
fn ramp_and_previews_evaluate_the_graph() {
    let (g, noise, ramp) = noise_ramp();
    let m = Material::default();
    let stops = match &g.node(ramp).unwrap().kind {
        NodeKind::ColorRamp { stops, .. } => stops.clone(),
        _ => unreachable!(),
    };
    let mid = eval::ramp(RampInterpolation::Linear, &stops, 0.5);
    assert!((mid.x - 0.275).abs() < 1e-5);
    assert_eq!(
        eval::ramp(RampInterpolation::Constant, &stops, 0.69).x,
        0.05
    );
    let preview = eval::preview(&g, &m, ramp, 24, 16).unwrap();
    assert_eq!(preview.rgba.len(), 24 * 16 * 4);
    let distinct: HashSet<_> = preview.rgba.chunks(4).map(|p| p[1]).collect();
    assert!(distinct.len() > 4, "ramp preview varies");
    let sphere = eval::preview(&g, &m, g.surface_node().unwrap(), 32, 32).unwrap();
    assert_eq!(sphere.rgba[3], 0, "corners are transparent");
    assert_eq!(sphere.rgba[(16 * 32 + 16) * 4 + 3], 255);
    // The noise preview agrees with direct evaluation.
    let node = g.node(noise).unwrap();
    let at = Coords::flat(0.25, 0.5);
    let fac = Evaluator::new(&g, &m).outputs(node, &at)[0].x;
    assert_eq!(fac, eval::noise(at.generated, 8.0, 2.0, 0.5, 0.0));
}

#[test]
fn reroutes_are_layout_that_follows_their_links() {
    let (mut g, noise, ramp) = noise_ramp();
    let code = g.generate_wgsl().unwrap();
    let link = g.link_into(ramp, "fac").unwrap().clone();
    g.set_reroute_points(&link, vec![[-300.0, 80.0], [-280.0, 60.0]]);
    assert_eq!(g.reroute_points(&link).len(), 2);
    // Code never reads them, and they round-trip through project files.
    assert_eq!(g.generate_wgsl().unwrap(), code);
    let back: ShaderGraph = serde_json::from_str(&serde_json::to_string(&g).unwrap()).unwrap();
    assert_eq!(back.reroute_points(&link), g.reroute_points(&link));
    // Graphs without reroutes serialize as before.
    let plain = serde_json::to_string(&noise_ramp().0).unwrap();
    assert!(!plain.contains("reroutes"), "{plain}");
    // A wire that is replaced or removed drops its bend points.
    g.connect(noise, "color", ramp, "fac").unwrap();
    assert!(g.reroutes.is_empty());
    g.disconnect(ramp, "fac");
    // Points on missing links are not stored, and bad points are issues.
    g.set_reroute_points(&link, vec![[0.0, 0.0]]);
    assert!(g.reroutes.is_empty());
    g.connect(noise, "fac", ramp, "fac").unwrap();
    g.reroutes.push(Reroute {
        link: link.clone(),
        points: vec![[f32::NAN, 0.0]],
    });
    assert!(g.issues().iter().any(|i| i.message.contains("reroute")));
    g.remove_nodes(&[noise]);
    assert!(g.reroutes.is_empty());
}

#[test]
fn duplicating_past_the_limits_changes_nothing() {
    let mut g = ShaderGraph::new_default();
    let ids: Vec<u32> = (0..70)
        .map(|_| g.add_node(NodeKind::Value, [0.0, 0.0]))
        .collect();
    let before = g.clone();
    let error = g.duplicate(&ids, [10.0, 10.0]).unwrap_err().to_string();
    assert!(error.contains("at most 128 nodes"), "{error}");
    assert_eq!(g, before);
    // As many as fit are fine, and the graph stays one that can be saved.
    let fitting = MAX_NODES - g.nodes.len();
    assert_eq!(
        g.duplicate(&ids[..fitting], [10.0, 10.0]).unwrap().len(),
        fitting
    );
    assert_eq!(g.nodes.len(), MAX_NODES);
    g.validate().unwrap();
}

#[test]
fn duplicating_past_the_link_limit_changes_nothing() {
    // Few nodes with many wires: 60 copies fit, their 240 links do not.
    let mut g = ShaderGraph::new_default();
    let value = g.add_node(NodeKind::Value, [0.0, 0.0]);
    let mut ids = vec![value];
    for _ in 0..60 {
        let noise = g.add_node(NodeKind::Noise, [200.0, 0.0]);
        for input in ["scale", "detail", "roughness", "distortion"] {
            g.connect(value, "value", noise, input).unwrap();
        }
        ids.push(noise);
    }
    assert!(g.nodes.len() + ids.len() <= MAX_NODES);
    let before = g.clone();
    let error = g.duplicate(&ids, [10.0, 10.0]).unwrap_err().to_string();
    assert!(error.contains("at most 384 links"), "{error}");
    assert_eq!(g, before);
    // Without the node the wires come from, no link is copied.
    assert_eq!(g.duplicate(&ids[1..], [10.0, 10.0]).unwrap().len(), 60);
    assert_eq!(g.links.len(), before.links.len());
    g.validate().unwrap();
}

#[test]
fn a_node_change_that_hides_an_output_moves_its_links() {
    let mut g = ShaderGraph::new_default();
    let surface = g.surface_node().unwrap();
    let vector = g.add_node(NodeKind::VectorMath { op: VectorOp::Dot }, [-200.0, 0.0]);
    g.connect(vector, "value", surface, "specular_roughness")
        .unwrap();
    let link = g.link_into(surface, "specular_roughness").unwrap().clone();
    g.set_reroute_points(&link, vec![[-100.0, 40.0]]);
    g.set_node_kind(vector, NodeKind::VectorMath { op: VectorOp::Add });
    let moved = g.link_into(surface, "specular_roughness").unwrap().clone();
    assert_eq!((moved.from, moved.output.as_str()), (vector, "vector"));
    assert_eq!(
        g.reroute_points(&moved),
        [[-100.0, 40.0]],
        "the wire keeps its bends"
    );
    assert!(g.issues().is_empty(), "{:?}", g.issues());
    // Settings that hide nothing leave links alone.
    let before = g.links.clone();
    g.set_node_kind(
        vector,
        NodeKind::VectorMath {
            op: VectorOp::Subtract,
        },
    );
    assert_eq!(g.links, before);
}

#[test]
fn image_thumbnails_show_the_top_row_first() {
    let mut m = Material::default();
    m.textures[0] = Some(Arc::new(TextureImage {
        name: "label".into(),
        width: 1,
        height: 2,
        rgba: vec![255, 0, 0, 255, 0, 0, 255, 255],
    }));
    let g = ShaderGraph::from_material(&m);
    let image = g
        .nodes
        .iter()
        .find(|n| matches!(n.kind, NodeKind::ImageTexture { .. }))
        .unwrap()
        .id;
    let preview = eval::preview(&g, &m, image, 8, 8).unwrap();
    // Away from the borders, where the two rows blend into each other.
    let pixel = |x: usize, y: usize| &preview.rgba[(y * 8 + x) * 4..][..3];
    let (top, bottom) = (pixel(4, 2), pixel(4, 5));
    assert!(top[0] > top[2], "red on top, got {top:?}");
    assert!(bottom[2] > bottom[0], "blue below, got {bottom:?}");
}

#[test]
fn a_detached_material_stays_detached_after_loading() {
    let mut m = Material {
        base_color: crate::Vec3::new(0.8, 0.1, 0.1),
        graph: Some(noise_ramp().0),
        ..Material::default()
    };
    m.sync_graph().unwrap();
    // Detaching selects the material's own values and keeps the graph.
    m.shader = ShaderKind::Pbr;
    let back: Material = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
    assert_eq!(back, m);
    // Stale generated code is still brought up to date.
    m.custom_code = format!("{GENERATED_MARKER}\n// from an older version\n");
    let back: Material = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
    assert_eq!(back.shader, ShaderKind::Pbr);
    assert_eq!(
        back.custom_code,
        m.graph.as_ref().unwrap().generate_wgsl().unwrap()
    );
}
