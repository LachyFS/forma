use super::*;
use crate::{Light, Primitive, Scene};
use serde_json::json;

/// Curves sampled from Blender 5.0.1 by `blender_fcurves.py`.
const BLENDER: &str = include_str!("blender_fcurves.json");

fn blender_case(case: &Value) -> FCurve {
    let mut curve = FCurve::new("transform.translation.x");
    let interpolation = match case["interp"].as_str() {
        None => Interpolation::Bezier,
        Some(name) => serde_json::from_value(json!(name.to_lowercase())).unwrap(),
    };
    let easing = match case["easing"].as_str() {
        None | Some("AUTO") => Easing::Auto,
        Some("EASE_IN") => Easing::In,
        Some("EASE_OUT") => Easing::Out,
        Some("EASE_IN_OUT") => Easing::InOut,
        Some(other) => panic!("unknown easing {other}"),
    };
    let handles = match case["handle"].as_str() {
        None | Some("AUTO_CLAMPED") => HandleType::AutoClamped,
        Some("AUTO") => HandleType::Auto,
        Some("VECTOR") => HandleType::Vector,
        Some(other) => panic!("unknown handle {other}"),
    };
    curve.smoothing = match case["smoothing"].as_str() {
        Some("NONE") => Smoothing::None,
        _ => Smoothing::ContinuousAcceleration,
    };
    curve.extrapolation = match case["extrapolation"].as_str() {
        Some("LINEAR") => Extrapolation::Linear,
        _ => Extrapolation::Constant,
    };
    for key in case["keys"].as_array().unwrap() {
        let frame = key[0].as_f64().unwrap() as f32;
        let value = key[1].as_f64().unwrap() as f32;
        let mut keyframe = Keyframe::new(frame, value);
        keyframe.interpolation = interpolation;
        keyframe.easing = easing;
        keyframe.set_handles(handles);
        curve.keys.push(keyframe);
    }
    curve.recalc_handles();
    curve
}

#[test]
fn handles_match_blender() {
    let cases: Value = serde_json::from_str(BLENDER).unwrap();
    let mut checked = 0;
    for (name, case) in cases.as_object().unwrap() {
        // Easing presets do not use handles.
        if case["interp"].as_str().is_some_and(|i| i != "BEZIER") {
            continue;
        }
        let curve = blender_case(case);
        for (key, expected) in curve.keys.iter().zip(case["handles"].as_array().unwrap()) {
            let point = |i: usize| {
                [
                    expected[i][0].as_f64().unwrap() as f32,
                    expected[i][1].as_f64().unwrap() as f32,
                ]
            };
            let (left, right) = (point(0), point(1));
            for (ours, theirs, side) in [
                ([key.left.frame, key.left.value], left, "left"),
                ([key.right.frame, key.right.value], right, "right"),
            ] {
                assert!(
                    (ours[0] - theirs[0]).abs() < 1.0e-3 && (ours[1] - theirs[1]).abs() < 1.0e-3,
                    "{name}: key {} {side} handle {ours:?}, Blender {theirs:?}",
                    key.frame
                );
            }
        }
        checked += 1;
    }
    assert!(checked >= 10, "only {checked} handle cases");
}

#[test]
fn evaluation_matches_blender() {
    let cases: Value = serde_json::from_str(BLENDER).unwrap();
    let mut samples = 0;
    for (name, case) in cases.as_object().unwrap() {
        let curve = blender_case(case);
        for sample in case["samples"].as_array().unwrap() {
            let frame = sample[0].as_f64().unwrap() as f32;
            let expected = sample[1].as_f64().unwrap() as f32;
            let value = curve.evaluate(frame);
            assert!(
                (value - expected).abs() < 2.0e-4,
                "{name} at frame {frame}: {value}, Blender {expected}"
            );
            samples += 1;
        }
    }
    assert!(samples > 2000, "only {samples} samples");
}

#[test]
fn default_bezier_between_two_keys_is_a_smoothstep() {
    // With Blender's defaults two keys ease in and out along 3t^2 - 2t^3.
    let mut curve = FCurve::new("visible");
    curve.insert(1.0, 0.0, None);
    curve.insert(11.0, 1.0, None);
    for (frame, expected) in [
        (1.0, 0.0),
        (3.5, 0.15625),
        (6.0, 0.5),
        (8.5, 0.84375),
        (11.0, 1.0),
    ] {
        assert!(
            (curve.evaluate(frame) - expected).abs() < 1.0e-5,
            "frame {frame}"
        );
    }
    // Held before the first key and after the last.
    assert_eq!(curve.evaluate(-50.0), 0.0);
    assert_eq!(curve.evaluate(500.0), 1.0);
}

#[test]
fn inserting_replaces_keys_on_the_same_frame_and_keeps_order() {
    let mut curve = FCurve::new("light.energy");
    curve.insert(24.0, 2.0, None);
    curve.insert(1.0, 0.0, None);
    curve.insert(48.0, 0.0, None);
    curve.insert(24.004, 3.0, None);
    assert_eq!(curve.keys.len(), 3);
    assert_eq!(
        curve.keys.iter().map(|k| k.frame).collect::<Vec<_>>(),
        [1.0, 24.0, 48.0]
    );
    assert_eq!(curve.evaluate(24.0), 3.0);
    assert!(curve.remove(24.0));
    assert!(!curve.remove(24.0));
    assert_eq!(curve.keys.len(), 2);
}

#[test]
fn ease_presets_start_and_end_on_their_keys() {
    for preset in EasePreset::ALL {
        assert!(preset.sample(0.0).abs() < 1.0e-5, "{preset:?}");
        assert!((preset.sample(1.0) - 1.0).abs() < 1.0e-5, "{preset:?}");
    }
    assert!(EasePreset::EaseIn.sample(0.25) < 0.1);
    assert!(EasePreset::EaseOut.sample(0.25) > 0.5);
    assert!(EasePreset::Back.sample(0.8) > 1.0);
    assert_eq!(EasePreset::Constant.sample(0.99), 0.0);
    let key = Keyframe {
        interpolation: Interpolation::Bounce,
        ..Keyframe::new(0.0, 0.0)
    };
    assert_eq!(EasePreset::of(&key), Some(EasePreset::Bounce));
    assert_eq!(
        EasePreset::of(&Keyframe::new(0.0, 0.0)),
        Some(EasePreset::Smooth)
    );
}

fn keyed_cube() -> (Scene, u64) {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    for (frame, x, rotation) in [(1.0, 0.0, 0.0), (24.0, 2.0, 1.5), (48.0, 0.0, 3.0)] {
        scene.object_mut(cube).unwrap().transform.translation.x = x;
        scene.object_mut(cube).unwrap().transform.rotation.y = rotation;
        key_values(
            &mut scene,
            cube,
            &["location".into(), "rotation".into()],
            frame,
            KeyOptions::default(),
        )
        .unwrap();
    }
    (scene, cube)
}

#[test]
fn evaluation_writes_transforms_at_the_frame() {
    let (mut scene, cube) = keyed_cube();
    assert_eq!(scene.animation.action(cube).unwrap().curves.len(), 6);
    set_frame(&mut scene, 24.0);
    let t = scene.object(cube).unwrap().transform;
    assert_eq!((t.translation.x, t.rotation.y), (2.0, 1.5));
    set_frame(&mut scene, 12.5);
    let t = scene.object(cube).unwrap().transform;
    assert!(t.translation.x > 0.5 && t.translation.x < 1.5);
    // Rotation keys rise monotonically, so the curve passes through.
    assert!(t.rotation.y > 0.0 && t.rotation.y < 1.5);
    let copy = evaluate(&scene, 48.0);
    assert_eq!(copy.object(cube).unwrap().transform.translation.x, 0.0);
    assert_eq!(scene.animation.frame, 12.5);
}

#[test]
fn visibility_keys_hold_their_value() {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    key_values(
        &mut scene,
        cube,
        &["visible".into()],
        1.0,
        KeyOptions::default(),
    )
    .unwrap();
    scene.object_mut(cube).unwrap().visible = false;
    key_values(
        &mut scene,
        cube,
        &["visibility".into()],
        10.0,
        KeyOptions::default(),
    )
    .unwrap();
    let curve = scene.animation.curve(cube, "visible").unwrap();
    assert_eq!(curve.keys[0].interpolation, Interpolation::Constant);
    set_frame(&mut scene, 9.9);
    assert!(scene.object(cube).unwrap().visible);
    set_frame(&mut scene, 10.0);
    assert!(!scene.object(cube).unwrap().visible);
}

#[test]
fn material_light_and_camera_fields_animate_through_serde() {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    let lamp = scene
        .add_light(
            "Lamp",
            Light {
                kind: crate::LightKind::Spot,
                ..Light::default()
            },
        )
        .unwrap();
    let camera = scene
        .add_camera("Cam", crate::CameraData::default())
        .unwrap();
    // OpenPBR names, classic aliases and colors all resolve.
    assert_eq!(
        resolve_channels(&scene, cube, "material.roughness").unwrap(),
        ["material.specular_roughness"]
    );
    assert_eq!(
        resolve_channels(&scene, cube, "material.base_color").unwrap(),
        [
            "material.base_color.r",
            "material.base_color.g",
            "material.base_color.b"
        ]
    );
    assert_eq!(
        resolve_channels(&scene, cube, "material.base_color.1").unwrap(),
        ["material.base_color.g"]
    );
    assert_eq!(
        resolve_channels(&scene, cube, "transform.rotation_deg.z").unwrap(),
        ["transform.rotation.z"]
    );
    // A field added to Material later resolves the same way: every numeric
    // leaf of the serialized default is animatable.
    let json = serde_json::to_value(Material::default()).unwrap();
    for (field, value) in json.as_object().unwrap() {
        if value.is_number()
            || value
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_number))
        {
            let path = format!("material.{field}");
            assert!(
                !resolve_channels(&scene, cube, &path).unwrap().is_empty(),
                "{path}"
            );
        }
    }
    assert!(resolve_channels(&scene, cube, "material.shader").is_err());
    assert!(resolve_channels(&scene, cube, "light.energy").is_err());
    assert!(resolve_channels(&scene, cube, "transform.nope").is_err());

    let options = KeyOptions::default();
    insert_key(&mut scene, cube, "material.coat_weight", 1.0, 0.0, options).unwrap();
    insert_key(&mut scene, cube, "material.coat_weight", 11.0, 1.0, options).unwrap();
    insert_key(
        &mut scene,
        cube,
        "material.base_color.g",
        11.0,
        0.9,
        options,
    )
    .unwrap();
    insert_key(&mut scene, lamp, "light.energy", 1.0, 100.0, options).unwrap();
    insert_key(&mut scene, lamp, "light.energy", 11.0, 900.0, options).unwrap();
    insert_key(&mut scene, lamp, "light.color.b", 11.0, 0.25, options).unwrap();
    insert_key(&mut scene, lamp, "light.spot_angle", 11.0, 0.5, options).unwrap();
    insert_key(
        &mut scene,
        camera,
        "camera.focal_length_mm",
        1.0,
        35.0,
        options,
    )
    .unwrap();
    insert_key(
        &mut scene,
        camera,
        "camera.focal_length_mm",
        11.0,
        85.0,
        options,
    )
    .unwrap();
    let report = set_frame(&mut scene, 6.0);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let material = scene.object_material(cube).unwrap();
    assert!((material.coat_weight - 0.5).abs() < 1.0e-5);
    assert!((material.base_color.y - 0.9).abs() < 1.0e-5);
    let ObjectData::Light { light } = &scene.object(lamp).unwrap().data else {
        unreachable!()
    };
    assert!((light.energy - 500.0).abs() < 1.0e-3);
    assert!((light.color.z - 0.25).abs() < 1.0e-6);
    assert!((light.spot_angle - 0.5).abs() < 1.0e-6);
    let ObjectData::Camera { camera: data } = &scene.object(camera).unwrap().data else {
        unreachable!()
    };
    assert!((data.focal_length_mm - 60.0).abs() < 1.0e-3);
    scene.validate().unwrap();
}

#[test]
fn invalid_animated_values_keep_the_scene_valid() {
    let mut scene = Scene::empty();
    let lamp = scene.add_light("Lamp", Light::default()).unwrap();
    let cube = scene.add(Primitive::Cube);
    let options = KeyOptions::default();
    // Lights accept colors up to 1; scale may not reach zero.
    insert_key(&mut scene, lamp, "light.color.r", 1.0, 3.0, options).unwrap();
    insert_key(&mut scene, cube, "transform.scale.x", 1.0, 0.0, options).unwrap();
    let report = set_frame(&mut scene, 1.0);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(scene.object(cube).unwrap().transform.scale.x > 0.0);
    scene.validate().unwrap();
}

#[test]
fn removing_and_duplicating_objects_carries_their_actions() {
    let (mut scene, cube) = keyed_cube();
    let copy = scene.duplicate(cube).unwrap();
    assert_eq!(
        scene.animation.action(copy).unwrap().curves,
        scene.animation.action(cube).unwrap().curves
    );
    scene.remove(cube);
    assert!(scene.animation.action(cube).is_none());
    assert!(scene.animation.action(copy).is_some());
    scene.validate().unwrap();
}

#[test]
fn delete_and_interpolation_edits_select_by_path_and_frame() {
    let (mut scene, cube) = keyed_cube();
    let x = vec!["transform.translation.x".to_owned()];
    let changed = set_interpolation(
        &mut scene,
        cube,
        &x,
        &[24.0],
        KeyOptions {
            interpolation: Some(Interpolation::Linear),
            ..KeyOptions::default()
        },
    );
    assert_eq!(changed, 1);
    let curve = scene
        .animation
        .curve(cube, "transform.translation.x")
        .unwrap();
    assert_eq!(curve.keys[1].interpolation, Interpolation::Linear);
    assert_eq!(curve.keys[0].interpolation, Interpolation::Bezier);
    assert_eq!(
        delete_keys(&mut scene, cube, &["location".into()], Some(24.0)),
        3
    );
    assert_eq!(delete_keys(&mut scene, cube, &[], Some(24.0)), 3);
    assert_eq!(delete_keys(&mut scene, cube, &[], None), 12);
    assert!(scene.animation.action(cube).is_none());
}

#[test]
fn scenes_without_animation_serialize_as_before() {
    let scene = Scene::empty();
    let json = serde_json::to_value(&scene).unwrap();
    assert!(json.get("animation").is_none());
    // Older files have no `animation` key at all.
    let back: Scene = serde_json::from_value(json).unwrap();
    assert!(back.animation.is_default());
}

#[test]
fn animation_round_trips_through_scene_files() {
    let (mut scene, cube) = keyed_cube();
    scene.animation.fps = 30.0;
    scene.animation.frame_end = 48;
    set_frame(&mut scene, 30.0);
    let bytes = scene.to_bytes().unwrap();
    let back = Scene::from_bytes(&bytes).unwrap();
    assert_eq!(back.animation, scene.animation);
    assert_eq!(back, scene);
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    let animation = &json["scene"]["animation"];
    assert_eq!(animation["fps"], json!(30.0));
    let key = &animation["actions"][0]["curves"][0]["keys"][0];
    // Defaults stay out of the file; the shape is plain and stable.
    assert_eq!(key["interpolation"], json!("bezier"));
    assert_eq!(key["left"]["type"], json!("auto_clamped"));
    assert!(key.get("easing").is_none() && key.get("back").is_none());
    let _ = cube;
}

#[test]
fn hand_written_keys_get_handles_on_load() {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    let mut json = serde_json::to_value(&scene).unwrap();
    json["animation"] = json!({
        "frame": 6,
        "actions": [{
            "object": cube,
            "curves": [{
                "path": "transform.translation.y",
                "keys": [{"frame": 11, "value": 1}, {"frame": 1, "value": 0}]
            }]
        }]
    });
    let file = json!({"format": "supersolid", "version": 4, "scene": json});
    let mut loaded = Scene::from_bytes(&serde_json::to_vec(&file).unwrap()).unwrap();
    let curve = loaded
        .animation
        .curve(cube, "transform.translation.y")
        .unwrap();
    assert_eq!(curve.keys[0].frame, 1.0);
    assert!((curve.evaluate(3.5) - 0.15625).abs() < 1.0e-5);
    assert_eq!(loaded.animation.fps, 24.0);
    apply(&mut loaded);
    assert!((loaded.object(cube).unwrap().transform.translation.y - 0.5).abs() < 1.0e-5);
}

#[test]
fn invalid_animation_is_rejected() {
    let (scene, cube) = keyed_cube();
    let mut bad = scene.clone();
    bad.animation.fps = 0.0;
    assert!(bad.validate().is_err());
    let mut bad = scene.clone();
    bad.animation.frame_start = 50;
    bad.animation.frame_end = 10;
    assert!(bad.validate().is_err());
    let mut bad = scene.clone();
    bad.animation.action_mut(cube).unwrap().curves[0].keys[0].value = f32::NAN;
    assert!(bad.validate().is_err());
    let mut bad = scene;
    let curve = bad.animation.action(cube).unwrap().curves[0].clone();
    bad.animation.action_mut(cube).unwrap().curves.push(curve);
    assert!(bad.validate().is_err());
}

#[test]
fn channels_list_in_blender_order() {
    let mut paths = vec![
        "material.base_color.g",
        "transform.scale.x",
        "visible",
        "transform.rotation.z",
        "transform.translation.y",
        "transform.translation.x",
        "light.energy",
    ];
    paths.sort_by_key(|path| channel_order(path));
    assert_eq!(
        paths,
        [
            "transform.translation.x",
            "transform.translation.y",
            "transform.rotation.z",
            "transform.scale.x",
            "visible",
            "light.energy",
            "material.base_color.g",
        ]
    );
}

/// The listing names channels exactly as keys do, or an edit found through
/// it would be keyed on a curve nothing reads.
#[test]
fn section_values_are_the_channels_keys_can_name() {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    let lamp = scene.add_light("Lamp", Light::default()).unwrap();
    scene.object_material_mut(cube).unwrap().base_color = crate::Vec3::new(0.1, 0.2, 0.3);
    for (object, section, some) in [
        (cube, "material", "material.base_color.g"),
        (cube, "material", "material.geometry_thin_walled"),
        (cube, "transform", "transform.scale.z"),
        (lamp, "light", "light.color.b"),
    ] {
        let values = section_values(&scene, object, section);
        assert!(values.iter().any(|(path, _)| path == some), "{some}");
        for (path, value) in values {
            let resolved = resolve_channels(&scene, object, &path).unwrap();
            assert_eq!(resolved, std::slice::from_ref(&path));
            assert_eq!(
                channel_value(&scene, object, &path).unwrap(),
                value,
                "{path}"
            );
        }
    }
    assert!(section_values(&scene, cube, "light").is_empty());
}

#[test]
fn changed_keys_leave_unkeyed_edits_alone() {
    let mut scene = bench_scene(2);
    let (first, second) = (scene.objects[0].id, scene.objects[1].id);
    set_frame(&mut scene, 24.0);
    // Pose both objects without keying anything.
    scene.object_mut(first).unwrap().transform.rotation.y = 9.0;
    scene.object_mut(second).unwrap().transform.translation.x = 9.0;
    let before = scene.animation.clone();
    insert_key(
        &mut scene,
        first,
        "transform.translation.x",
        20.0,
        5.0,
        KeyOptions::default(),
    )
    .unwrap();
    let report = apply_changed(&mut scene, &before);
    assert_eq!(report.channels, 1);
    let curve = scene
        .animation
        .curve(first, "transform.translation.x")
        .unwrap();
    assert_eq!(
        scene.object(first).unwrap().transform.translation.x,
        curve.evaluate(24.0)
    );
    assert_eq!(scene.object(first).unwrap().transform.rotation.y, 9.0);
    assert_eq!(scene.object(second).unwrap().transform.translation.x, 9.0);
    // A frame change drops them, as documented.
    set_frame(&mut scene, 25.0);
    assert_ne!(scene.object(first).unwrap().transform.rotation.y, 9.0);
    assert_ne!(scene.object(second).unwrap().transform.translation.x, 9.0);
}

/// 1000 cubes with location, rotation and scale keys: one evaluation must
/// stay well inside a frame. Debug builds of core are optimized (see the
/// workspace manifest), so the bound holds in `cargo test` too; the bench
/// `animation` measures it precisely.
#[test]
fn a_thousand_animated_objects_evaluate_quickly() {
    let scene = crate::animation::bench_scene(1000);
    let mut scene = scene;
    let mut best = f64::MAX;
    for i in 0..20 {
        let start = std::time::Instant::now();
        let report = set_frame(&mut scene, 1.0 + i as f32 * 2.37);
        best = best.min(start.elapsed().as_secs_f64());
        assert_eq!(report.channels, 9000);
    }
    assert!(best < 0.010, "best evaluation took {:.3} ms", best * 1000.0);
}

#[test]
fn dashed_names_read_as_their_snake_case_forms() {
    for (dashed, preset) in [
        ("ease-in", EasePreset::EaseIn),
        ("ease-out", EasePreset::EaseOut),
        ("ease-in-out", EasePreset::EaseInOut),
        ("ease_in_out", EasePreset::EaseInOut),
    ] {
        assert_eq!(
            serde_json::from_value::<EasePreset>(json!(dashed)).unwrap(),
            preset
        );
    }
    assert_eq!(json!(EasePreset::EaseInOut), json!("ease_in_out"));
    assert_eq!(
        serde_json::from_value::<HandleType>(json!("auto-clamped")).unwrap(),
        HandleType::AutoClamped
    );
    assert_eq!(
        serde_json::from_value::<Easing>(json!("in-out")).unwrap(),
        Easing::InOut
    );
}

#[test]
fn pasted_keys_keep_their_hand_shaped_handles() {
    let mut curve = FCurve::new("transform.translation.x");
    curve.insert(1.0, 0.0, None);
    curve.insert(11.0, 2.0, None);
    curve.insert(31.0, 0.0, None);
    let key = &mut curve.keys[1];
    key.set_handles(HandleType::Aligned);
    (key.left.frame, key.left.value) = (7.0, 0.5);
    (key.right.frame, key.right.value) = (15.0, 3.5);
    key.back = 3.0;
    curve.recalc_handles();
    let copied = curve.keys[1];
    let offsets = |key: &Keyframe| {
        [
            key.left.frame - key.frame,
            key.left.value - key.value,
            key.right.frame - key.frame,
            key.right.value - key.value,
        ]
    };
    assert_eq!(offsets(&copied), [-4.0, -1.5, 4.0, 1.5]);
    // Onto an empty frame, and over a key that has handles of its own.
    let index = curve.paste(21.0, copied);
    assert_eq!(offsets(&curve.keys[index]), offsets(&copied));
    let index = curve.paste(31.0, copied);
    assert_eq!(curve.keys.len(), 4);
    assert_eq!(offsets(&curve.keys[index]), offsets(&copied));
    assert_eq!(curve.keys[index].left.kind, HandleType::Aligned);
    assert_eq!(
        (curve.keys[index].value, curve.keys[index].back),
        (2.0, 3.0)
    );
}

/// Every range in the table is exactly what the field's validator accepts, so
/// limiting a channel always makes it valid and never cuts it short.
#[test]
fn channel_ranges_match_the_validators() {
    fn check<T: serde::Serialize + serde::de::DeserializeOwned>(
        section: &str,
        value: T,
        validate: impl Fn(&T) -> anyhow::Result<()>,
    ) {
        let json = serde_json::to_value(&value).unwrap();
        for (field, leaf) in json.as_object().unwrap() {
            let path = match leaf {
                Value::Number(_) => field.clone(),
                Value::Array(items) if items.iter().all(Value::is_number) => {
                    format!("{field}.0")
                }
                _ => continue,
            };
            // Camera clip planes only limit each other.
            if section == "camera" && ["near", "far"].contains(&field.as_str()) {
                continue;
            }
            let (low, high) = field_range(section, field)
                .unwrap_or_else(|| panic!("{section}.{field} has no range"));
            let accepts = |number: f32| {
                let mut value: T = serde_json::from_value(json.clone()).unwrap();
                patch_all(&mut value, &[(path.as_str(), number)], &validate).is_ok()
            };
            for number in [low, high, limit_channel(section, &path, 0.0)] {
                assert!(accepts(number), "{section}.{path} rejects {number}");
            }
            let step = (high - low) * 1.0e-3;
            for number in [low - step, high + step] {
                assert!(!accepts(number), "{section}.{path} accepts {number}");
            }
        }
    }
    check("material", Material::default(), Material::validate);
    let light = Light {
        temperature: Some(6500.0),
        ..Light::default()
    };
    check("light", light, crate::scene::validate_light);
    check(
        "camera",
        crate::CameraData::default(),
        crate::scene::validate_camera_data,
    );
}

#[test]
fn overshooting_eases_do_not_freeze_the_material() {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    let back = KeyOptions {
        interpolation: Some(Interpolation::Back),
        easing: Some(Easing::Out),
        ..KeyOptions::default()
    };
    let linear = KeyOptions {
        interpolation: Some(Interpolation::Linear),
        ..KeyOptions::default()
    };
    for (frame, value) in [(1.0, 0.0), (24.0, 1.0)] {
        let path = "material.base_metalness";
        insert_key(&mut scene, cube, path, frame, value, back).unwrap();
        let path = "material.base_color.r";
        insert_key(&mut scene, cube, path, frame, value, linear).unwrap();
    }
    // Straight from the first key into the overshoot, past any valid value.
    set_frame(&mut scene, 1.0);
    let report = set_frame(&mut scene, 15.0);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let material = scene.object_material(cube).unwrap();
    assert_eq!(material.base_metalness, 1.0);
    assert!((material.base_color.x - 14.0 / 23.0).abs() < 1.0e-5);
    scene.validate().unwrap();
}

#[test]
fn a_channel_that_cannot_be_written_leaves_the_others_moving() {
    let mut scene = Scene::empty();
    let camera = scene
        .add_camera("Cam", crate::CameraData::default())
        .unwrap();
    let options = KeyOptions::default();
    // The far plane may not pass the near one.
    insert_key(&mut scene, camera, "camera.far", 1.0, 0.001, options).unwrap();
    let path = "camera.focal_length_mm";
    insert_key(&mut scene, camera, path, 1.0, 85.0, options).unwrap();
    let report = set_frame(&mut scene, 1.0);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(report.warnings[0].contains("far"), "{:?}", report.warnings);
    let ObjectData::Camera { camera: data } = &scene.object(camera).unwrap().data else {
        unreachable!()
    };
    assert_eq!((data.focal_length_mm, data.far), (85.0, 10_000.0));
    scene.validate().unwrap();
}
