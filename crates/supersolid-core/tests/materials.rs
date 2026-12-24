use std::sync::Arc;
use supersolid_core::{
    History, MAX_SHADER_BYTES, Material, MaterialPreset, Primitive, Scene, ShaderKind,
    ShaderLanguage, TextureImage, TextureMapping, TextureSlot, Vec2, Vec3,
    shader_graph::ShaderGraph,
};

fn image() -> Arc<TextureImage> {
    Arc::new(TextureImage {
        name: "albedo.png".into(),
        width: 2,
        height: 1,
        rgba: vec![255, 0, 0, 255, 0, 128, 255, 255],
    })
}

#[test]
fn materials_textures_and_code_are_portable_and_undoable() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    let before = scene.clone();
    let mut history = History::default();
    history.checkpoint(&scene);
    let m = scene.object_material_mut(id).unwrap();
    *m = Material::glass();
    m.shader = ShaderKind::Custom;
    m.custom_code = "surface.glass = true;\nsurface.ior = 1.45f;".into();
    m.mapping = TextureMapping::Sphere;
    m.texture_scale = Vec2::new(2.0, 3.0);
    m.texture_offset = Vec2::new(-0.5, 0.25);
    m.textures[TextureSlot::BaseColor as usize] = Some(image());
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("textured.supersolid");
    scene.save(&file).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["version"], 5);
    assert!(saved["scene"]["materials"][0]["material"]["textures"][0]["rgba"].is_string());
    assert_eq!(Scene::load(&file).unwrap(), scene);
    let edited = scene.clone();
    assert!(history.undo(&mut scene));
    assert_eq!(scene, before);
    assert!(history.redo(&mut scene));
    assert_eq!(scene, edited);
    let m = scene.object_material_mut(id).unwrap();
    m.custom_language = ShaderLanguage::Wgsl;
    m.custom_code = ShaderLanguage::Wgsl.default_code().into();
    scene.save(&file).unwrap();
    assert_eq!(Scene::load(&file).unwrap(), scene);
}

#[test]
fn version_two_opaque_materials_receive_shader_defaults() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    scene.object_material_mut(id).unwrap().base_color = Vec3::new(0.1, 0.2, 0.3);
    let mut value = serde_json::to_value(&scene).unwrap();
    let material = value["materials"][0]["material"].as_object_mut().unwrap();
    material.retain(|key, _| {
        ["base_color", "metallic", "roughness", "emission"].contains(&key.as_str())
    });
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("legacy.supersolid");
    std::fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({"format":"supersolid", "version":2, "scene":value}))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(Scene::load(&file).unwrap(), scene);
}

#[test]
fn malformed_texture_pixels_and_shader_values_are_rejected() {
    let mut m = Material {
        specular_ior: f32::NAN,
        ..Material::default()
    };
    assert!(m.validate().is_err());
    m.specular_ior = 0.0;
    assert!(m.validate().is_err());
    m.specular_ior = 1.5;
    m.normal_strength = f32::INFINITY;
    assert!(m.validate().is_err());
    m.normal_strength = 1.0;
    m.texture_scale.x = 0.0;
    assert!(m.validate().is_err());
    m.texture_scale = Vec2::ONE;
    m.custom_code = "x".repeat(MAX_SHADER_BYTES + 1);
    assert!(m.validate().is_err());
    m.custom_code.clear();
    m.shader = ShaderKind::Custom;
    assert!(m.validate().is_err());
    m.custom_code = "surface.color = float3(1);".into();
    let mut bad = (*image()).clone();
    bad.rgba.pop();
    m.textures[0] = Some(Arc::new(bad));
    assert!(m.validate().is_err());
    let mut bad = (*image()).clone();
    bad.width = u32::MAX;
    assert!(bad.validate().is_err());
    let mut value = serde_json::to_value(image()).unwrap();
    value["rgba"] = "not base64!".into();
    assert!(serde_json::from_value::<TextureImage>(value).is_err());
}

#[test]
fn linked_materials_share_images_and_independent_duplicates_can_replace_them() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    scene.object_material_mut(id).unwrap().textures[0] = Some(image());
    let duplicate = scene.duplicate(id).unwrap();
    let a = scene.object_material(id).unwrap().textures[0]
        .as_ref()
        .unwrap();
    let b = scene.object_material(duplicate).unwrap().textures[0]
        .as_ref()
        .unwrap();
    assert!(Arc::ptr_eq(a, b));
    scene.object_material_mut(duplicate).unwrap().textures[0] = None;
    assert!(scene.object_material(id).unwrap().textures[0].is_some());
    scene.validate().unwrap();
}

#[test]
fn custom_shader_count_is_bounded_and_identical_code_is_shared() {
    let mut scene = Scene::empty();
    for i in 0..32 {
        scene
            .create_material_data(
                format!("Shader {i}"),
                Material {
                    shader: ShaderKind::Custom,
                    custom_code: format!("surface.roughness = {}f;", i as f32 / 33.0),
                    ..Material::default()
                },
            )
            .unwrap();
    }
    assert!(
        scene
            .create_material_data(
                "One too many",
                Material {
                    shader: ShaderKind::Custom,
                    custom_code: "surface.color = float3(0);".into(),
                    ..Material::default()
                }
            )
            .is_err()
    );
    scene.validate().unwrap();
    let code = scene.materials[0].material.custom_code.clone();
    for data in &mut scene.materials {
        data.material.custom_code = code.clone();
    }
    scene.validate().unwrap();
}

/// A material as projects stored it before OpenPBR: legacy names and an RGB
/// emission radiance.
fn legacy_scene_json(material: serde_json::Value) -> serde_json::Value {
    let mut scene = Scene::empty();
    scene.add(Primitive::Sphere);
    let mut value = serde_json::to_value(&scene).unwrap();
    value["materials"][0]["material"] = material;
    serde_json::json!({"format": "supersolid", "version": 4, "scene": value})
}

fn load_json(value: &serde_json::Value) -> Scene {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("legacy.supersolid");
    std::fs::write(&file, serde_json::to_vec(value).unwrap()).unwrap();
    Scene::load(&file).unwrap()
}

#[test]
fn projects_from_before_the_renames_open_with_working_shaders() {
    let mut scene = Scene::empty();
    let typed = scene.add(Primitive::Sphere);
    let graphed = scene.add(Primitive::Cube);
    let m = scene.object_material_mut(typed).unwrap();
    m.shader = ShaderKind::Custom;
    m.custom_language = ShaderLanguage::Wgsl;
    m.custom_code =
        "let n = ss_noise(input.generated, 4.0, 3.0, 0.5, 0.0);\nsurface.color = vec3(n);".into();
    let m = scene.object_material_mut(graphed).unwrap();
    m.graph = Some(ShaderGraph::new_default());
    m.sync_graph().unwrap();
    assert!(m.code_from_graph());

    let current = String::from_utf8(scene.to_bytes().unwrap()).unwrap();
    assert!(current.contains("\"supersolid\"") && current.contains("ss_noise("));
    // Forma had no shader library; Meshmallow's functions were `mm_`.
    let forma = current.replace("\"supersolid\"", "\"forma\"");
    let meshmallow = current
        .replace("\"supersolid\"", "\"meshmallow\"")
        .replace("the Supersolid node graph", "the Meshmallow node graph")
        .replace("ss_noise(", "mm_noise(");
    assert!(meshmallow.contains("Meshmallow node graph"));
    for old in [forma, meshmallow] {
        let opened = Scene::from_bytes(old.as_bytes()).unwrap();
        assert_eq!(opened, scene);
        // Saving writes the current format.
        assert_eq!(opened.to_bytes().unwrap(), current.as_bytes());
    }
}

#[test]
fn pre_openpbr_projects_load_with_the_same_parameters() {
    let scene = load_json(&legacy_scene_json(serde_json::json!({
        "base_color": [0.2, 0.4, 0.6],
        "metallic": 0.7,
        "roughness": 0.3,
        "ior": 1.45,
        "emission": [6.0, 3.0, 1.5],
        "shader": "pbr",
    })));
    let m = &scene.materials[0].material;
    assert_eq!(m.base_color, Vec3::new(0.2, 0.4, 0.6));
    assert_eq!(m.base_metalness, 0.7);
    assert_eq!(m.specular_roughness, 0.3);
    assert_eq!(m.specular_ior, 1.45);
    assert_eq!(m.emission_luminance, 6.0);
    assert_eq!(m.emission_color, Vec3::new(1.0, 0.5, 0.25));
    assert_eq!(m.emission(), Vec3::new(6.0, 3.0, 1.5));
    // Every lobe added by OpenPBR is off, so the old look is unchanged.
    assert_eq!(
        (m.coat_weight, m.fuzz_weight, m.transmission_weight),
        (0.0, 0.0, 0.0)
    );
    assert_eq!(
        (m.subsurface_weight, m.thin_film_weight, m.specular_weight),
        (0.0, 0.0, 1.0)
    );
    assert_eq!(m.specular_color, Vec3::ONE);
    m.validate().unwrap();

    // Legacy glass keeps its shader kind and is evaluated as full transmission
    // tinted by base_color.
    let scene = load_json(&legacy_scene_json(serde_json::json!({
        "base_color": [0.9, 0.95, 1.0],
        "metallic": 0.4,
        "roughness": 0.06,
        "ior": 1.52,
        "emission": [0.0, 0.0, 0.0],
        "shader": "glass",
    })));
    let m = &scene.materials[0].material;
    assert_eq!(m.shader, ShaderKind::Glass);
    assert_eq!(m.specular_ior, 1.52);
    assert_eq!(m.resolved_transmission(), (1.0, Vec3::new(0.9, 0.95, 1.0)));
    assert_eq!(m.resolved_metalness(), 0.0);
    assert_eq!((m.emission_luminance, m.emission_color), (0.0, Vec3::ONE));
}

#[test]
fn openpbr_materials_round_trip_and_emission_keys_take_precedence() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    let m = scene.object_material_mut(id).unwrap();
    m.apply_preset(MaterialPreset::CarPaint);
    m.thin_film_weight = 0.5;
    m.geometry_thin_walled = true;
    m.geometry_tangent_rotation = 1.0;
    m.set_emission(Vec3::new(0.0, 2.0, 1.0));
    let saved = serde_json::to_value(&scene).unwrap();
    let material = &saved["materials"][0]["material"];
    for key in ["metallic", "roughness", "ior", "emission"] {
        assert!(material.get(key).is_none(), "{key} must not be written");
    }
    assert_eq!(material["coat_weight"], 1.0);
    let loaded: Scene = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(loaded, scene);

    // A file carrying both spellings uses the OpenPBR emission fields.
    let mut both = saved;
    both["materials"][0]["material"]["emission"] = serde_json::json!([9.0, 9.0, 9.0]);
    let loaded: Scene = serde_json::from_value(both).unwrap();
    assert_eq!(
        loaded.materials[0].material.emission(),
        Vec3::new(0.0, 2.0, 1.0)
    );
}

#[test]
fn every_openpbr_parameter_is_validated() {
    let ok = Material::default();
    ok.validate().unwrap();
    type Edit = fn(&mut Material);
    let invalid: &[(&str, Edit)] = &[
        ("base_weight", |m| m.base_weight = 1.5),
        ("base_color", |m| m.base_color = Vec3::new(0.5, -0.1, 0.5)),
        ("base_metalness", |m| m.base_metalness = f32::NAN),
        ("base_diffuse_roughness", |m| m.base_diffuse_roughness = 2.0),
        ("specular_weight", |m| m.specular_weight = -0.1),
        ("specular_color", |m| m.specular_color = Vec3::splat(1.1)),
        ("specular_roughness", |m| {
            m.specular_roughness = f32::INFINITY
        }),
        ("specular_roughness_anisotropy", |m| {
            m.specular_roughness_anisotropy = 1.1
        }),
        ("specular_ior", |m| m.specular_ior = 1.0),
        ("transmission_weight", |m| m.transmission_weight = 2.0),
        ("transmission_color", |m| {
            m.transmission_color = Vec3::splat(f32::NAN)
        }),
        ("transmission_depth", |m| m.transmission_depth = -1.0),
        ("transmission_scatter", |m| {
            m.transmission_scatter = Vec3::splat(2.0)
        }),
        ("transmission_scatter_anisotropy", |m| {
            m.transmission_scatter_anisotropy = -1.5
        }),
        ("transmission_dispersion_scale", |m| {
            m.transmission_dispersion_scale = 1.5
        }),
        ("transmission_dispersion_abbe_number", |m| {
            m.transmission_dispersion_abbe_number = 0.0
        }),
        ("subsurface_weight", |m| m.subsurface_weight = 1.01),
        ("subsurface_color", |m| {
            m.subsurface_color = Vec3::splat(-0.5)
        }),
        ("subsurface_radius", |m| m.subsurface_radius = -0.1),
        ("subsurface_radius_scale", |m| {
            m.subsurface_radius_scale = Vec3::splat(3.0)
        }),
        ("subsurface_scatter_anisotropy", |m| {
            m.subsurface_scatter_anisotropy = 1.5
        }),
        ("coat_weight", |m| m.coat_weight = 1.5),
        ("coat_color", |m| m.coat_color = Vec3::splat(1.5)),
        ("coat_roughness", |m| m.coat_roughness = -1.0),
        ("coat_roughness_anisotropy", |m| {
            m.coat_roughness_anisotropy = 2.0
        }),
        ("coat_ior", |m| m.coat_ior = 0.5),
        ("coat_darkening", |m| m.coat_darkening = 1.5),
        ("fuzz_weight", |m| m.fuzz_weight = f32::NAN),
        ("fuzz_color", |m| m.fuzz_color = Vec3::splat(2.0)),
        ("fuzz_roughness", |m| m.fuzz_roughness = 1.5),
        ("thin_film_weight", |m| m.thin_film_weight = 1.5),
        ("thin_film_thickness", |m| m.thin_film_thickness = -0.1),
        ("thin_film_ior", |m| m.thin_film_ior = 0.9),
        ("emission_luminance", |m| m.emission_luminance = 2.0e6),
        ("emission_color", |m| m.emission_color = Vec3::splat(1.5)),
        ("geometry_opacity", |m| m.geometry_opacity = 1.5),
        ("geometry_tangent_rotation", |m| {
            m.geometry_tangent_rotation = f32::NAN
        }),
    ];
    for (name, edit) in invalid {
        let mut m = ok.clone();
        edit(&mut m);
        let error = m.validate().expect_err(name).to_string();
        assert!(error.contains(name), "{name}: {error}");
    }
}

#[test]
fn presets_are_valid_and_keep_textures_and_custom_code() {
    for preset in MaterialPreset::ALL {
        preset.material().validate().unwrap();
        assert!(!preset.label().is_empty());
    }
    let mut m = Material {
        shader: ShaderKind::Custom,
        custom_code: "surface.roughness = 0.2;".into(),
        custom_language: ShaderLanguage::Wgsl,
        mapping: TextureMapping::Sphere,
        ..Material::default()
    };
    m.textures[TextureSlot::Roughness as usize] = Some(image());
    m.apply_preset(MaterialPreset::BrushedAluminum);
    assert_eq!(m.shader, ShaderKind::Custom);
    assert_eq!(m.custom_code, "surface.roughness = 0.2;");
    assert_eq!(m.mapping, TextureMapping::Sphere);
    assert!(m.textures[TextureSlot::Roughness as usize].is_some());
    assert_eq!(m.base_metalness, 1.0);
    assert!(m.specular_roughness_anisotropy > 0.5);
    let mut plain = Material::glass();
    plain.apply_preset(MaterialPreset::Velvet);
    assert_eq!(plain.shader, ShaderKind::Pbr);
    assert_eq!(plain.fuzz_weight, 1.0);
}
