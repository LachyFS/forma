use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use supersolid_core::ShaderLanguage;
use supersolid_core::{
    Material, Primitive, Scene, ShaderKind, TextureImage, TextureMapping, TextureSlot, Vec3,
};
use supersolid_render::{Backend, RenderMode, RenderSettings, Renderer, validate_custom_shaders};

fn language() -> ShaderLanguage {
    Backend::from_env().unwrap().shader_language()
}
fn code(metal: &str, wgsl: &str) -> String {
    match language() {
        ShaderLanguage::Metal => metal,
        ShaderLanguage::Wgsl => wgsl,
    }
    .into()
}
fn scene() -> (Scene, u64) {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 4.0;
    scene.world.color = Vec3::ONE;
    scene.world.strength = 1.0;
    scene.object_material_mut(id).unwrap().base_color = Vec3::ONE;
    (scene, id)
}
fn settings(mode: RenderMode) -> RenderSettings {
    RenderSettings {
        width: 48,
        height: 48,
        mode,
        max_samples: 8,
        show_grid: false,
        ..Default::default()
    }
}
fn pixels(renderer: &mut Renderer) -> Vec<u8> {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "supersolid-material-{}-{}.png",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    renderer.export_png(&path).unwrap();
    let pixels = image::open(&path).unwrap().into_rgb8().into_raw();
    std::fs::remove_file(path).unwrap();
    pixels
}
#[test]
fn textures_custom_code_and_glass_change_both_render_modes() {
    for mode in [RenderMode::MaterialPreview, RenderMode::Rendered] {
        let (mut scene, id) = scene();
        let settings = settings(mode);
        let mut renderer = Renderer::new().unwrap();
        renderer.render(&scene, &settings, 1).unwrap();
        let original = pixels(&mut renderer);
        scene.object_material_mut(id).unwrap().textures[TextureSlot::BaseColor as usize] =
            Some(Arc::new(TextureImage {
                name: "red.png".into(),
                width: 1,
                height: 1,
                rgba: vec![255, 0, 0, 255],
            }));
        assert_eq!(renderer.render(&scene, &settings, 2).unwrap().samples, 1);
        let textured = pixels(&mut renderer);
        assert_ne!(original, textured);
        *scene.object_material_mut(id).unwrap() = Material::glass();
        renderer.render(&scene, &settings, 3).unwrap();
        assert_ne!(textured, pixels(&mut renderer));
        let m = scene.object_material_mut(id).unwrap();
        m.shader = ShaderKind::Custom;
        m.custom_language = language();
        m.custom_code = code(
            "surface.color = float3(0); surface.emission = float3(0, 3, 0);",
            "surface.color = vec3(0.0); surface.emission = vec3(0.0, 3.0, 0.0);",
        );
        validate_custom_shaders(&scene).unwrap();
        let frame = renderer.render(&scene, &settings, 4).unwrap();
        assert!(frame.shader_error.is_none());
        let custom = pixels(&mut renderer);
        let center = (24 * 48 + 24) * 3;
        assert!(custom[center + 1] > custom[center] + 50);
    }
}

/// Meshes keep their ray tracing structures between edits. Metal takes them out
/// of GPU memory while a shader compiles, and an edit after that must ask for
/// them again or every object is gone.
#[test]
fn objects_survive_an_edit_after_a_long_compile() {
    let (mut scene, id) = scene();
    let settings = settings(RenderMode::Solid);
    let mut renderer = Renderer::new().unwrap();
    renderer.render(&scene, &settings, 1).unwrap();
    let before = pixels(&mut renderer);
    // A shader that no earlier run compiled.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_micros();
    let mut shaded = scene.clone();
    let material = shaded.object_material_mut(id).unwrap();
    material.shader = ShaderKind::Custom;
    material.custom_language = language();
    material.custom_code = code(
        &format!("surface.emission = float3(0, 0, {unique});"),
        &format!("surface.emission = vec3(0.0, 0.0, {unique}.0);"),
    );
    validate_custom_shaders(&shaded).unwrap();
    scene.object_mut(id).unwrap().transform.translation.x += 1.0e-4;
    renderer.render(&scene, &settings, 2).unwrap();
    let after = pixels(&mut renderer);
    let center = (24 * 48 + 24) * 3;
    for (a, b) in before[center..center + 3].iter().zip(&after[center..]) {
        assert!(a.abs_diff(*b) < 8, "{a} before, {b} after");
    }
}

#[test]
fn untextured_materials_match_identity_textures_in_every_mapping() {
    let white = Arc::new(TextureImage {
        name: "identity.png".into(),
        width: 1,
        height: 1,
        rgba: vec![255; 4],
    });
    let mut renderer = Renderer::new().unwrap();
    let mut revision = 0;
    for mode in [RenderMode::MaterialPreview, RenderMode::Rendered] {
        for mapping in TextureMapping::ALL {
            for glass in [false, true] {
                let (mut scene, id) = scene();
                let material = scene.object_material_mut(id).unwrap();
                if glass {
                    *material = Material::glass();
                }
                material.mapping = mapping;
                material.base_color = Vec3::new(0.23, 0.47, 0.71);
                material.set_emission(Vec3::new(0.02, 0.01, 0.03));
                material.specular_roughness = 0.005;
                revision += 1;
                renderer.render(&scene, &settings(mode), revision).unwrap();
                let plain = renderer.read_linear_pixels().unwrap();
                let material = scene.object_material_mut(id).unwrap();
                material.textures[TextureSlot::BaseColor as usize] = Some(white.clone());
                material.textures[TextureSlot::Emission as usize] = Some(white.clone());
                revision += 1;
                renderer.render(&scene, &settings(mode), revision).unwrap();
                let textured = renderer.read_linear_pixels().unwrap();
                for (a, b) in plain.iter().flatten().zip(textured.iter().flatten()) {
                    assert!(a.is_finite() && b.is_finite());
                    assert!(
                        (a - b).abs() <= 1e-5 * a.abs().max(1.0),
                        "{mode:?} {mapping:?} glass={glass}: {a} != {b}"
                    );
                }
            }
        }
    }
}

/// A 2 x 2 checker: `[top-left, top-right]` rows of RGBA texels.
fn checker(name: &str, top: [[u8; 3]; 2]) -> Arc<TextureImage> {
    let rgba = [top[0], top[1], top[1], top[0]]
        .into_iter()
        .flat_map(|[r, g, b]| [r, g, b, 255])
        .collect();
    Arc::new(TextureImage {
        name: name.into(),
        width: 2,
        height: 2,
        rgba,
    })
}

/// A plane seen from above with a 2 x 2 checker as base color and emission.
fn checker_plane(mapping: TextureMapping, texture: Arc<TextureImage>) -> (Scene, u64) {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Plane);
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 4.0;
    scene.camera.pitch = 1.3;
    scene.world.color = Vec3::ONE;
    scene.world.strength = 0.5;
    let material = scene.object_material_mut(id).unwrap();
    material.mapping = mapping;
    material.textures[TextureSlot::BaseColor as usize] = Some(texture.clone());
    material.textures[TextureSlot::Emission as usize] = Some(texture);
    material.set_emission(Vec3::splat(0.5));
    (scene, id)
}

fn mean_difference(a: &[[f32; 4]], b: &[[f32; 4]]) -> f32 {
    let total: f32 = a
        .iter()
        .flatten()
        .zip(b.iter().flatten())
        .map(|(x, y)| (x - y).abs())
        .sum();
    total / (a.len() * 4) as f32
}

/// UV mapping samples image textures at the mesh's UV map: mirroring the
/// map's U renders exactly as Box mapping of the mirrored image, and the
/// plane's own UVs (which equal its Box projection) render as Box mapping.
#[test]
fn uv_mapped_checker_renders_where_the_uvs_say() {
    if Backend::from_env().unwrap() == Backend::NativeMetal {
        return; // Native Metal keeps generated coordinates.
    }
    let (red, blue) = ([230, 20, 20], [20, 20, 230]);
    let original = checker("checker.png", [red, blue]);
    let mirrored = checker("mirrored.png", [blue, red]);
    let mut renderer = Renderer::new().unwrap();
    let mut revision = 0;
    let mut render = |scene: &Scene, mode| {
        revision += 1;
        renderer.render(scene, &settings(mode), revision).unwrap();
        renderer.read_linear_pixels().unwrap()
    };
    for mode in [RenderMode::MaterialPreview, RenderMode::Rendered] {
        let boxed = render(
            &checker_plane(TextureMapping::Box, original.clone()).0,
            mode,
        );
        let boxed_mirror = render(
            &checker_plane(TextureMapping::Box, mirrored.clone()).0,
            mode,
        );
        assert!(mean_difference(&boxed, &boxed_mirror) > 0.02, "{mode:?}");
        let (mut scene, id) = checker_plane(TextureMapping::Uv, original.clone());
        let same = render(&scene, mode);
        assert!(mean_difference(&same, &boxed) < 1e-3, "{mode:?}");
        let mesh = scene.object_mesh_mut(id).unwrap();
        let map = &mut mesh.attributes.uv_maps[mesh.attributes.active_uv_map];
        for uv in map.uvs.iter_mut().flatten() {
            uv.x = 1.0 - uv.x;
        }
        let flipped = render(&scene, mode);
        assert!(mean_difference(&flipped, &boxed_mirror) < 1e-3, "{mode:?}");
        assert!(mean_difference(&flipped, &boxed) > 0.02, "{mode:?}");
        // Without a UV map, UV mapping falls back to Box.
        scene
            .object_mesh_mut(id)
            .unwrap()
            .attributes
            .uv_maps
            .clear();
        let fallback = render(&scene, mode);
        assert!(mean_difference(&fallback, &boxed) < 1e-3, "{mode:?}");
    }
}

/// The UV editor's checker shows on the selected object in Material Preview
/// and follows its UV map.
#[test]
fn uv_checker_paints_the_selected_mesh_in_material_preview() {
    if Backend::from_env().unwrap() == Backend::NativeMetal {
        return;
    }
    let (mut scene, id) = checker_plane(TextureMapping::Box, checker("c.png", [[200; 3]; 2]));
    let mut renderer = Renderer::new().unwrap();
    let mut settings = settings(RenderMode::MaterialPreview);
    settings.selected = Some(id);
    renderer.render(&scene, &settings, 1).unwrap();
    let plain = renderer.read_linear_pixels().unwrap();
    settings.uv_checker = true;
    renderer.render(&scene, &settings, 1).unwrap();
    let checked = renderer.read_linear_pixels().unwrap();
    assert!(mean_difference(&plain, &checked) > 0.02);
    // Mirroring U moves every cell to one of the other parity.
    let mesh = scene.object_mesh_mut(id).unwrap();
    for uv in mesh.attributes.uv_maps[0].uvs.iter_mut().flatten() {
        uv.x = 1.0 - uv.x;
    }
    renderer.render(&scene, &settings, 2).unwrap();
    let mirrored = renderer.read_linear_pixels().unwrap();
    assert!(mean_difference(&checked, &mirrored) > 0.02);
    // Rendered mode never shows it: a first sample matches one without it.
    settings.mode = RenderMode::Rendered;
    let first_sample = |settings: &RenderSettings| {
        let mut renderer = Renderer::new().unwrap();
        renderer.render(&scene, settings, 1).unwrap();
        renderer.read_linear_pixels().unwrap()
    };
    let rendered = first_sample(&settings);
    settings.uv_checker = false;
    assert_eq!(rendered, first_sample(&settings));
}

#[test]
fn each_texture_slot_activates_material_coordinates() {
    let (mut scene, id) = scene();
    let settings = settings(RenderMode::MaterialPreview);
    let mut renderer = Renderer::new().unwrap();
    scene
        .object_material_mut(id)
        .unwrap()
        .set_emission(Vec3::splat(0.2));
    let plain = scene.object_material(id).unwrap().clone();
    renderer.render(&scene, &settings, 1).unwrap();
    let baseline = pixels(&mut renderer);
    for (index, slot) in TextureSlot::ALL.into_iter().enumerate() {
        let material = scene.object_material_mut(id).unwrap();
        *material = plain.clone();
        material.textures[slot as usize] = Some(Arc::new(TextureImage {
            name: "slot.png".into(),
            width: 1,
            height: 1,
            rgba: if slot == TextureSlot::Normal {
                vec![200, 128, 235, 255]
            } else {
                vec![180, 70, 20, 255]
            },
        }));
        renderer
            .render(&scene, &settings, index as u64 + 2)
            .unwrap();
        assert_ne!(baseline, pixels(&mut renderer), "{slot:?} was ignored");
    }
}
#[test]
fn bad_custom_source_has_diagnostics_pbr_fallback_and_recovers() {
    let (mut scene, id) = scene();
    let mut renderer = Renderer::new().unwrap();
    let settings = settings(RenderMode::MaterialPreview);
    renderer.render(&scene, &settings, 1).unwrap();
    let pbr = pixels(&mut renderer);
    let m = scene.object_material_mut(id).unwrap();
    m.shader = ShaderKind::Custom;
    m.custom_language = language();
    m.custom_code = code("surface.color = float3(;", "surface.color = vec3(;");
    assert!(
        validate_custom_shaders(&scene)
            .unwrap_err()
            .to_string()
            .contains(match language() {
                ShaderLanguage::Metal => "custom_0.metal",
                ShaderLanguage::Wgsl => "error",
            })
    );
    let frame = renderer.render(&scene, &settings, 2).unwrap();
    assert!(frame.shader_error.is_some());
    assert_eq!(pixels(&mut renderer), pbr);
    scene.object_material_mut(id).unwrap().custom_code = code(
        "surface.color = float3(0.05f, 0.3f, 0.8f);",
        "surface.color = vec3(0.05, 0.3, 0.8);",
    );
    assert!(
        renderer
            .render(&scene, &settings, 3)
            .unwrap()
            .shader_error
            .is_none()
    );
    assert_ne!(pixels(&mut renderer), pbr);
}
#[test]
fn default_template_and_nonfinite_outputs_compile_without_poisoning_the_film() {
    let (mut scene, id) = scene();
    let m = scene.object_material_mut(id).unwrap();
    m.shader = ShaderKind::Custom;
    m.custom_language = language();
    m.custom_code = language().default_code().into();
    validate_custom_shaders(&scene).unwrap();
    scene.object_material_mut(id).unwrap().custom_code = code(
        "surface.color = float3(NAN); surface.roughness = NAN; surface.normal = float3(0);",
        "let invalid = bitcast<f32>(0x7fc00000u); surface.color = vec3(invalid); surface.roughness = invalid; surface.normal = vec3(0.0);",
    );
    validate_custom_shaders(&scene).unwrap();
    let mut renderer = Renderer::new().unwrap();
    for mode in [RenderMode::MaterialPreview, RenderMode::Rendered] {
        let frame = renderer.render(&scene, &settings(mode), 1).unwrap();
        assert!(frame.shader_error.is_none());
        assert!(pixels(&mut renderer).iter().any(|v| *v > 0));
        assert!(
            renderer
                .read_linear_pixels()
                .unwrap()
                .iter()
                .flatten()
                .all(|v| v.is_finite())
        );
    }
}

#[test]
fn incompatible_language_reports_error_and_recovers_when_language_changes() {
    let (mut scene, id) = scene();
    let mut renderer = Renderer::new().unwrap();
    let settings = settings(RenderMode::MaterialPreview);
    renderer.render(&scene, &settings, 1).unwrap();
    let baseline = pixels(&mut renderer);
    let m = scene.object_material_mut(id).unwrap();
    m.shader = ShaderKind::Custom;
    m.custom_language = match language() {
        ShaderLanguage::Metal => ShaderLanguage::Wgsl,
        ShaderLanguage::Wgsl => ShaderLanguage::Metal,
    };
    // The code is valid in both languages: changing only its language must
    // invalidate the failed compilation cache and compile the compatible body.
    m.custom_code = "surface.roughness = 0.8;".into();
    let frame = renderer.render(&scene, &settings, 2).unwrap();
    assert!(
        frame
            .shader_error
            .unwrap()
            .contains("this renderer requires")
    );
    assert_eq!(pixels(&mut renderer), baseline);
    scene.object_material_mut(id).unwrap().custom_language = language();
    assert!(
        renderer
            .render(&scene, &settings, 3)
            .unwrap()
            .shader_error
            .is_none()
    );
    assert_ne!(pixels(&mut renderer), baseline);
}

/// A node graph renders through the custom surface path in both modes, and
/// `@ui` parameter values and the shader time reach the code as uniforms.
#[test]
fn node_graphs_parameters_and_time_reach_the_gpu() {
    use supersolid_core::shader_graph::{NodeKind, ShaderGraph};
    if language() != ShaderLanguage::Wgsl {
        return;
    }
    let center = (24 * 48 + 24) * 3;
    for mode in [RenderMode::MaterialPreview, RenderMode::Rendered] {
        let (mut scene, id) = scene();
        let mut settings = settings(mode);
        let mut renderer = Renderer::with_backend(Backend::Wgpu).unwrap();
        // Noise into a ramp from black to green drives base color.
        let mut graph = ShaderGraph::new_default();
        let surface = graph.surface_node().unwrap();
        let noise = graph.add_node(NodeKind::Noise, [0.0; 2]);
        let mut ramp_kind = NodeKind::catalog()
            .into_iter()
            .find(|kind| kind.id() == "color_ramp")
            .unwrap();
        if let NodeKind::ColorRamp { stops, .. } = &mut ramp_kind {
            stops[0].color = [0.0, 0.0, 0.0, 1.0];
            stops.last_mut().unwrap().color = [0.0, 1.0, 0.0, 1.0];
        }
        let ramp = graph.add_node(ramp_kind, [0.0; 2]);
        graph.connect(noise, "fac", ramp, "fac").unwrap();
        graph.connect(ramp, "color", surface, "base_color").unwrap();
        let m = scene.object_material_mut(id).unwrap();
        m.graph = Some(graph);
        m.sync_graph().unwrap();
        let frame = renderer.render(&scene, &settings, 1).unwrap();
        assert!(frame.shader_error.is_none(), "{:?}", frame.shader_error);
        let shaded = pixels(&mut renderer);
        assert!(
            shaded[center + 1] > shaded[center] + 10,
            "{:?}",
            &shaded[center..center + 3]
        );

        let m = scene.object_material_mut(id).unwrap();
        m.graph = None;
        m.custom_code = "// @ui color tint = #ff0000\n\
                         surface.color = vec3(0.0);\n\
                         surface.emission = tint * 4.0 + vec3(0.0, 0.0, input.time);"
            .into();
        renderer.render(&scene, &settings, 2).unwrap();
        let red = pixels(&mut renderer);
        assert!(
            red[center] > red[center + 1] + 50,
            "{:?}",
            &red[center..center + 3]
        );
        scene
            .object_material_mut(id)
            .unwrap()
            .custom_params
            .insert("tint".into(), vec![0.0, 1.0, 0.0]);
        let frame = renderer.render(&scene, &settings, 3).unwrap();
        assert!(frame.shader_error.is_none());
        let green = pixels(&mut renderer);
        assert!(
            green[center + 1] > green[center] + 50,
            "{:?}",
            &green[center..center + 3]
        );
        settings.shader_time = 4.0;
        renderer.render(&scene, &settings, 4).unwrap();
        let blue = pixels(&mut renderer);
        assert!(
            blue[center + 2] > green[center + 2] + 50,
            "{:?}",
            &blue[center..center + 3]
        );
    }
}
