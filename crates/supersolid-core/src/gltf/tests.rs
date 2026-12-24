//! Round trips through glTF and imports of hand-written files.
use super::materials::{encode_png, linear_to_srgb};
use crate::animation::{KeyOptions, insert_key};
use crate::{
    CameraData, CameraProjection, GltfExportOptions, Interpolation, Light, LightKind, Mesh, Object,
    Primitive, Scene, TextureImage, TextureSlot, Vec3,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::f32::consts::{FRAC_PI_2, PI};

fn by_name<'a>(scene: &'a Scene, name: &str) -> &'a Object {
    scene
        .objects
        .iter()
        .find(|object| object.name == name)
        .unwrap_or_else(|| panic!("no object named {name}"))
}

fn set_transform(scene: &mut Scene, id: u64, t: [f32; 3], r: [f32; 3], s: [f32; 3]) {
    let object = scene.object_mut(id).unwrap();
    object.transform.translation = Vec3::from_array(t);
    object.transform.rotation = Vec3::from_array(r);
    object.transform.scale = Vec3::from_array(s);
}

fn linear() -> KeyOptions {
    KeyOptions {
        interpolation: Some(Interpolation::Linear),
        ..KeyOptions::default()
    }
}

/// Parented meshes with UVs and rich materials, three kinds of light (one
/// with a mesh child), two cameras and keyframes.
fn sample_scene() -> Scene {
    let mut scene = Scene::empty();
    let rig = scene.add_empty("Rig").unwrap();
    set_transform(
        &mut scene,
        rig,
        [1.0, 2.0, 3.0],
        [0.3, -0.2, 0.5],
        [2.0, 2.0, 2.0],
    );

    let cube = scene.add(Primitive::Cube);
    set_transform(
        &mut scene,
        cube,
        [0.5, 0.0, -1.0],
        [0.0, 0.7, 0.0],
        [1.0, 0.5, 2.0],
    );
    scene.set_parent(cube, Some(rig), false).unwrap();
    let m = scene.object_material_mut(cube).unwrap();
    m.base_color = Vec3::new(0.8, 0.2, 0.1);
    m.base_metalness = 0.3;
    m.specular_roughness = 0.4;
    m.specular_ior = 1.45;
    m.transmission_weight = 0.5;
    m.coat_weight = 0.25;
    m.coat_roughness = 0.1;
    m.fuzz_weight = 0.2;
    m.fuzz_color = Vec3::new(1.0, 0.8, 0.6);
    m.fuzz_roughness = 0.5;
    m.thin_film_weight = 1.0;
    m.thin_film_thickness = 0.4;
    m.thin_film_ior = 1.3;
    m.set_emission(Vec3::new(2.0, 1.0, 0.5));

    let sphere = scene.add(Primitive::Sphere);
    set_transform(&mut scene, sphere, [-2.0, 1.0, 0.0], [0.0; 3], [1.0; 3]);
    let m = scene.object_material_mut(sphere).unwrap();
    m.base_color = Vec3::new(0.1, 0.3, 0.9);
    m.specular_roughness = 0.2;
    m.base_metalness = 1.0;

    let lamp = scene
        .add_light(
            "Lamp",
            Light {
                kind: LightKind::Point,
                energy: 1000.0,
                color: Vec3::new(1.0, 0.9, 0.8),
                ..Light::default()
            },
        )
        .unwrap();
    set_transform(&mut scene, lamp, [0.0, 4.0, 0.0], [0.2, 0.0, 0.1], [1.0; 3]);
    // Parented keeping its world transform, so its parent inverse is not
    // the identity and the exporter has to fold it in.
    let shade = scene.add(Primitive::Cylinder);
    set_transform(
        &mut scene,
        shade,
        [0.0, 3.5, 0.2],
        [0.1, 0.2, 0.3],
        [0.5; 3],
    );
    scene.set_parent(shade, Some(lamp), true).unwrap();

    let spot = scene
        .add_light(
            "Spot",
            Light {
                kind: LightKind::Spot,
                energy: 500.0,
                spot_angle: 0.8,
                spot_blend: 0.25,
                ..Light::default()
            },
        )
        .unwrap();
    set_transform(
        &mut scene,
        spot,
        [0.0, 3.0, 2.0],
        [-0.6, 0.0, 0.0],
        [1.0; 3],
    );
    scene.set_parent(spot, Some(rig), false).unwrap();
    let sun = scene
        .add_light(
            "Sun",
            Light {
                kind: LightKind::Sun,
                energy: 3.0,
                ..Light::default()
            },
        )
        .unwrap();
    set_transform(
        &mut scene,
        sun,
        [0.0, 10.0, 0.0],
        [-0.8, 0.3, 0.0],
        [1.0; 3],
    );
    let softbox = scene
        .add_light(
            "Softbox",
            Light {
                kind: LightKind::Area,
                energy: 300.0,
                shape: crate::AreaShape::Disk,
                width: 2.0,
                height: 1.0,
                radius: 0.5,
                ..Light::default()
            },
        )
        .unwrap();
    set_transform(
        &mut scene,
        softbox,
        [-2.0, 5.0, 2.0],
        [0.1, 0.0, 0.2],
        [1.5, 1.0, 0.5],
    );

    let camera = scene
        .add_camera(
            "Camera",
            CameraData {
                focal_length_mm: 35.0,
                ..CameraData::default()
            },
        )
        .unwrap();
    set_transform(
        &mut scene,
        camera,
        [7.0, 5.0, 7.0],
        [-0.5, 0.8, 0.0],
        [1.0; 3],
    );
    let top = scene
        .add_camera(
            "Top",
            CameraData {
                projection: CameraProjection::Orthographic,
                orthographic_scale: 6.0,
                ..CameraData::default()
            },
        )
        .unwrap();
    set_transform(
        &mut scene,
        top,
        [0.0, 10.0, 0.0],
        [-FRAC_PI_2, 0.0, 0.0],
        [1.0; 3],
    );

    // Linear translation and single-axis rotation keys (exact in glTF) and
    // automatic Bezier scale keys (exported as a spline or sampled).
    for (path, frame, value) in [
        ("transform.translation.x", 1.0, 0.5),
        ("transform.translation.x", 25.0, 2.5),
        ("transform.translation.y", 1.0, 0.0),
        ("transform.translation.y", 25.0, 1.0),
        ("transform.rotation.y", 1.0, 0.7),
        ("transform.rotation.y", 25.0, 1.7),
    ] {
        insert_key(&mut scene, cube, path, frame, value, linear()).unwrap();
    }
    for (frame, value) in [(1.0, 2.0), (13.0, 3.0), (25.0, 2.0)] {
        insert_key(
            &mut scene,
            cube,
            "transform.scale.z",
            frame,
            value,
            KeyOptions::default(),
        )
        .unwrap();
    }
    scene.validate().unwrap();
    scene
}

fn close(a: f32, b: f32, tolerance: f32, what: &str) {
    assert!(
        (a - b).abs() <= tolerance,
        "{what}: {a} differs from {b} by more than {tolerance}"
    );
}

fn close3(a: Vec3, b: Vec3, tolerance: f32, what: &str) {
    assert!(
        a.abs_diff_eq(b, tolerance),
        "{what}: {a} differs from {b} by more than {tolerance}"
    );
}

/// Triangles, distinct vertices, positions and UVs survive.
fn assert_same_mesh(original: &Mesh, copy: &Mesh, name: &str) {
    let triangles = original.triangles_with_faces();
    assert_eq!(copy.faces.len(), triangles.len(), "{name} triangle count");
    let distinct: HashSet<[u32; 3]> = original
        .positions
        .iter()
        .map(|p| p.to_array().map(f32::to_bits))
        .collect();
    assert_eq!(copy.positions.len(), distinct.len(), "{name} vertex count");
    let attributes = &original.attributes;
    let uvs = &attributes.uv_maps[attributes.active_uv_map];
    let copied_uvs = &copy.attributes.uv_maps[0];
    for (k, (triangle, face)) in triangles.iter().enumerate() {
        let polygon = &original.faces[*face];
        for (j, &vertex) in triangle.iter().enumerate() {
            let other = copy.faces[k][j] as usize;
            assert_eq!(
                copy.positions[other], original.positions[vertex as usize],
                "{name} position"
            );
            let corner = polygon.iter().position(|&v| v == vertex).unwrap();
            let expected = uvs.uvs[*face][corner];
            let actual = copied_uvs.uvs[k][j];
            assert!(
                expected.abs_diff_eq(actual, 1.0e-6),
                "{name} UV {expected} became {actual}"
            );
        }
    }
}

fn round_trip(binary: bool) {
    let scene = sample_scene();
    let export = scene
        .export_gltf_bytes(&GltfExportOptions {
            binary,
            ..GltfExportOptions::default()
        })
        .unwrap();
    assert_eq!(export.bytes.starts_with(b"glTF"), binary);
    assert_eq!(export.objects.len(), scene.objects.len());

    let mut copy = Scene::empty();
    let file = if binary { "scene.glb" } else { "scene.gltf" };
    let report = copy.import_gltf_bytes(file, &export.bytes).unwrap();
    assert_eq!(
        report.objects.len(),
        scene.objects.len(),
        "{:?}",
        report.notes
    );
    assert_eq!(
        (
            report.meshes,
            report.lights,
            report.cameras,
            report.animated
        ),
        (3, 4, 2, 1)
    );
    assert_eq!(
        report.roots.len(),
        7,
        "Rig, Sphere, Lamp, Sun, Softbox and both cameras"
    );

    for original in &scene.objects {
        let other = by_name(&copy, &original.name);
        assert_eq!(other.kind(), original.kind(), "{}", original.name);
        let parent_name = |scene: &Scene, object: &Object| {
            object
                .parent
                .and_then(|id| scene.object(id))
                .map(|parent| parent.name.clone())
        };
        assert_eq!(
            parent_name(&copy, other),
            parent_name(&scene, original),
            "{} parent",
            original.name
        );
        let a = scene.world_transform(original.id).unwrap();
        let b = copy.world_transform(other.id).unwrap();
        assert!(
            a.abs_diff_eq(b, 1.0e-5),
            "{} world transform\n{a}\nbecame\n{b}",
            original.name
        );
    }

    for name in ["Cube", "Sphere", "Cylinder"] {
        let a = scene.object_mesh(by_name(&scene, name).id).unwrap();
        let b = copy.object_mesh(by_name(&copy, name).id).unwrap();
        assert_same_mesh(a, b, name);
    }

    let material = |scene: &Scene, name: &str| {
        scene
            .object_material(by_name(scene, name).id)
            .unwrap()
            .clone()
    };
    let (a, b) = (material(&scene, "Cube"), material(&copy, "Cube"));
    close3(b.base_color, a.base_color, 1.0e-6, "base color");
    for (what, x, y) in [
        ("metalness", a.base_metalness, b.base_metalness),
        ("roughness", a.specular_roughness, b.specular_roughness),
        ("ior", a.specular_ior, b.specular_ior),
        ("transmission", a.transmission_weight, b.transmission_weight),
        ("coat", a.coat_weight, b.coat_weight),
        ("coat roughness", a.coat_roughness, b.coat_roughness),
        ("fuzz", a.fuzz_weight, b.fuzz_weight),
        ("fuzz roughness", a.fuzz_roughness, b.fuzz_roughness),
        ("thin film", a.thin_film_weight, b.thin_film_weight),
        (
            "film thickness",
            a.thin_film_thickness,
            b.thin_film_thickness,
        ),
        ("film ior", a.thin_film_ior, b.thin_film_ior),
        ("emission", a.emission_luminance, b.emission_luminance),
    ] {
        close(y, x, 1.0e-5, what);
    }
    close3(b.fuzz_color, a.fuzz_color, 1.0e-6, "fuzz color");
    close3(b.emission_color, a.emission_color, 1.0e-6, "emission color");
    let (a, b) = (material(&scene, "Sphere"), material(&copy, "Sphere"));
    close3(b.base_color, a.base_color, 1.0e-6, "sphere color");
    close(b.base_metalness, 1.0, 0.0, "sphere metalness");
    close(b.specular_roughness, 0.2, 1.0e-6, "sphere roughness");

    let light = |scene: &Scene, name: &str| match &by_name(scene, name).data {
        crate::ObjectData::Light { light } => light.clone(),
        _ => panic!("{name} is not a light"),
    };
    for name in ["Lamp", "Spot", "Sun"] {
        let (a, b) = (light(&scene, name), light(&copy, name));
        assert_eq!(a.kind, b.kind, "{name}");
        close(b.energy, a.energy, a.energy * 1.0e-5, name);
        close3(b.color, a.color, 1.0e-6, name);
    }
    let (a, b) = (light(&scene, "Spot"), light(&copy, "Spot"));
    close(b.spot_angle, a.spot_angle, 1.0e-5, "spot angle");
    close(b.spot_blend, a.spot_blend, 1.0e-5, "spot blend");
    // Area lights and the values glTF lacks come back through extras.
    assert_eq!(light(&copy, "Softbox"), light(&scene, "Softbox"));
    close(
        light(&copy, "Lamp").radius,
        light(&scene, "Lamp").radius,
        0.0,
        "radius",
    );

    let camera = |scene: &Scene, name: &str| match &by_name(scene, name).data {
        crate::ObjectData::Camera { camera } => camera.clone(),
        _ => panic!("{name} is not a camera"),
    };
    let (a, b) = (camera(&scene, "Camera"), camera(&copy, "Camera"));
    assert_eq!(b.projection, CameraProjection::Perspective);
    close(b.focal_length_mm, a.focal_length_mm, 1.0e-3, "focal length");
    let (a, b) = (camera(&scene, "Top"), camera(&copy, "Top"));
    assert_eq!(b.projection, CameraProjection::Orthographic);
    close(
        b.orthographic_scale,
        a.orthographic_scale,
        1.0e-4,
        "ortho scale",
    );

    let cube = by_name(&copy, "Cube").id;
    let keys = |path: &str| -> Vec<(f32, f32)> {
        copy.animation
            .curve(cube, path)
            .unwrap_or_else(|| panic!("no {path} curve"))
            .keys
            .iter()
            .map(|key| (key.frame, key.value))
            .collect()
    };
    let expect = |path: &str, wanted: &[(f32, f32)]| {
        let got = keys(path);
        assert_eq!(got.len(), wanted.len(), "{path}: {got:?}");
        for ((f, v), (wf, wv)) in got.iter().zip(wanted) {
            close(*f, *wf, 1.0e-4, path);
            close(*v, *wv, 1.0e-5, path);
        }
    };
    expect("transform.translation.x", &[(1.0, 0.5), (25.0, 2.5)]);
    expect("transform.translation.y", &[(1.0, 0.0), (25.0, 1.0)]);
    expect("transform.rotation.y", &[(1.0, 0.7), (25.0, 1.7)]);
    let original = by_name(&scene, "Cube").id;
    let scale = scene
        .animation
        .curve(original, "transform.scale.z")
        .unwrap();
    let copied = copy.animation.curve(cube, "transform.scale.z").unwrap();
    for frame in 1..=25 {
        let frame = frame as f32;
        close(
            copied.evaluate(frame),
            scale.evaluate(frame),
            1.0e-4,
            "Bezier scale",
        );
    }
}

#[test]
fn glb_round_trip_preserves_the_scene() {
    round_trip(true);
}

#[test]
fn gltf_round_trip_preserves_the_scene() {
    round_trip(false);
}

#[test]
fn export_converts_lights_like_blender() {
    let scene = sample_scene();
    let export = scene
        .export_gltf_bytes(&GltfExportOptions {
            binary: false,
            ..GltfExportOptions::default()
        })
        .unwrap();
    let json: Value = serde_json::from_slice(&export.bytes).unwrap();
    let lights = json["extensions"]["KHR_lights_punctual"]["lights"]
        .as_array()
        .unwrap();
    let find = |name: &str| lights.iter().find(|l| l["name"] == name).unwrap();
    let intensity = |name: &str| find(name)["intensity"].as_f64().unwrap() as f32;
    close(
        intensity("Lamp"),
        1000.0 / (4.0 * PI) * 683.0,
        0.05,
        "point candela",
    );
    close(intensity("Sun"), 3.0 * 683.0, 0.01, "sun lux");
    // The area light's stand-in: a hemisphere spot with its on-axis
    // intensity, P / pi.
    close(
        intensity("Softbox"),
        300.0 / PI * 683.0,
        0.05,
        "area candela",
    );
    let outer = find("Softbox")["spot"]["outerConeAngle"].as_f64().unwrap();
    close(outer as f32, FRAC_PI_2, 1.0e-6, "area cone");
    assert!(export.notes.iter().any(|n| n.contains("Softbox")));
    let spot = find("Spot");
    assert_eq!(spot["type"], "spot");
    close(
        spot["spot"]["outerConeAngle"].as_f64().unwrap() as f32,
        0.4,
        1.0e-6,
        "outer cone",
    );
    close(
        spot["spot"]["innerConeAngle"].as_f64().unwrap() as f32,
        0.3,
        1.0e-6,
        "inner cone",
    );
    let used: Vec<&str> = json["extensionsUsed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for extension in [
        "KHR_lights_punctual",
        "KHR_materials_emissive_strength",
        "KHR_materials_transmission",
        "KHR_materials_clearcoat",
        "KHR_materials_sheen",
        "KHR_materials_iridescence",
        "KHR_materials_ior",
    ] {
        assert!(used.contains(&extension), "{extension} in {used:?}");
    }
    assert!(
        json["asset"]["generator"]
            .as_str()
            .unwrap()
            .starts_with("Supersolid")
    );
    // Frame 1 is at 1/24 s: glTF time 0 is frame 0, as in Blender.
    let input = json["animations"][0]["samplers"][0]["input"]
        .as_u64()
        .unwrap() as usize;
    let first = json["accessors"][input]["min"][0].as_f64().unwrap() as f32;
    close(first, 1.0 / 24.0, 1.0e-7, "first key time");
}

#[test]
fn selection_folds_left_out_ancestors_into_children() {
    let scene = sample_scene();
    let cube = by_name(&scene, "Cube").id;
    let spot = by_name(&scene, "Spot").id;
    let export = scene
        .export_gltf_bytes(&GltfExportOptions {
            selection: Some(BTreeSet::from([cube, spot])),
            ..GltfExportOptions::default()
        })
        .unwrap();
    assert_eq!(export.objects, ["Cube", "Spot"]);
    assert!(
        export.notes.iter().any(|n| n.contains("sampled")),
        "{:?}",
        export.notes
    );
    let mut copy = Scene::empty();
    let report = copy.import_gltf_bytes("part.glb", &export.bytes).unwrap();
    assert_eq!(report.roots.len(), 2);
    for (id, name) in [(cube, "Cube"), (spot, "Spot")] {
        let a = scene.world_transform(id).unwrap();
        let b = copy.world_transform(by_name(&copy, name).id).unwrap();
        assert!(a.abs_diff_eq(b, 1.0e-5), "{name}\n{a}\nbecame\n{b}");
    }
}

#[test]
fn hidden_and_unsupported_objects_are_left_out_with_a_note() {
    let mut scene = sample_scene();
    let sphere = by_name(&scene, "Sphere").id;
    scene.object_mut(sphere).unwrap().visible = false;
    let export = scene
        .export_gltf_bytes(&GltfExportOptions::default())
        .unwrap();
    assert!(export.notes.iter().any(|n| n == "1 hidden object left out"));
    assert!(!export.objects.iter().any(|name| name == "Sphere"));
    scene.object_mut(sphere).unwrap().visible = true;
    let selection = Some(BTreeSet::from([u64::MAX]));
    let error = scene
        .export_gltf_bytes(&GltfExportOptions {
            selection,
            ..GltfExportOptions::default()
        })
        .unwrap_err();
    assert!(error.to_string().contains("missing object"));
}

/// A hand-built glTF buffer: views and accessors over one data URI.
#[derive(Default)]
struct Buffer {
    data: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Buffer {
    fn push(&mut self, bytes: &[u8], accessor: Value) -> usize {
        while !self.data.len().is_multiple_of(4) {
            self.data.push(0);
        }
        self.views.push(json!({
            "buffer": 0, "byteOffset": self.data.len(), "byteLength": bytes.len()
        }));
        self.data.extend_from_slice(bytes);
        let mut accessor = accessor;
        accessor["bufferView"] = json!(self.views.len() - 1);
        self.accessors.push(accessor);
        self.accessors.len() - 1
    }

    fn floats(&mut self, values: &[f32], kind: &str, width: usize) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.push(
            &bytes,
            json!({ "componentType": 5126, "count": values.len() / width, "type": kind }),
        )
    }

    fn indices(&mut self, values: &[u16]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.push(
            &bytes,
            json!({ "componentType": 5123, "count": values.len(), "type": "SCALAR" }),
        )
    }

    /// A unit quad at `x` with UVs: positions, uvs, indices accessors.
    fn quad(&mut self, x: f32) -> (usize, usize, usize) {
        let positions = [
            x,
            0.0,
            0.0,
            x + 1.0,
            0.0,
            0.0,
            x + 1.0,
            1.0,
            0.0,
            x,
            1.0,
            0.0,
        ];
        let uvs = [0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0];
        (
            self.floats(&positions, "VEC3", 3),
            self.floats(&uvs, "VEC2", 2),
            self.indices(&[0, 1, 2, 0, 2, 3]),
        )
    }

    /// Finish `document` with this buffer, embedded or as `uri`.
    fn finish(self, mut document: Value, uri: Option<&str>) -> Vec<u8> {
        let uri = uri.map_or_else(
            || {
                format!(
                    "data:application/octet-stream;base64,{}",
                    STANDARD.encode(&self.data)
                )
            },
            str::to_owned,
        );
        document["buffers"] = json!([{ "uri": uri, "byteLength": self.data.len() }]);
        document["bufferViews"] = json!(self.views);
        document["accessors"] = json!(self.accessors);
        serde_json::to_vec(&document).unwrap()
    }
}

fn white_png() -> String {
    let png = encode_png(&TextureImage {
        name: "white".into(),
        width: 2,
        height: 2,
        rgba: vec![255; 16],
    })
    .unwrap();
    format!("data:image/png;base64,{}", STANDARD.encode(png))
}

#[test]
fn imports_textures_and_multi_material_meshes_as_slots() {
    let mut buffer = Buffer::default();
    let (p0, uv0, i0) = buffer.quad(0.0);
    let (p1, uv1, i1) = buffer.quad(2.0);
    let document = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "name": "Quad", "mesh": 0, "translation": [0.0, 1.0, 0.0] }],
        "meshes": [{ "name": "QuadMesh", "primitives": [
            { "attributes": { "POSITION": p0, "TEXCOORD_0": uv0 }, "indices": i0, "material": 0 },
            { "attributes": { "POSITION": p1, "TEXCOORD_0": uv1 }, "indices": i1, "material": 1 },
        ]}],
        "materials": [
            {
                "name": "Painted",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [1.0, 0.5, 0.5, 1.0],
                    "baseColorTexture": { "index": 0 },
                    "metallicFactor": 0.0
                },
                "occlusionTexture": { "index": 0 }
            },
            {
                "name": "Steel",
                "pbrMetallicRoughness": { "metallicFactor": 1.0, "roughnessFactor": 0.25 },
                "extensions": { "VENDOR_materials_glitter": {} }
            }
        ],
        "textures": [{ "source": 0 }],
        "images": [{ "uri": white_png() }],
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("quad.gltf", &bytes).unwrap();
    assert_eq!(report.objects.len(), 1, "{:?}", report.notes);
    assert_eq!(
        (report.meshes, report.textures, report.textures_skipped),
        (1, 1, 1)
    );
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.starts_with("1 texture skipped")),
        "{:?}",
        report.notes
    );
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("VENDOR_materials_glitter")),
        "{:?}",
        report.notes
    );
    // One object, one slot per primitive material, faces tagged by slot.
    let quad = by_name(&scene, "Quad");
    assert_eq!(quad.kind(), "mesh");
    assert_eq!(report.roots, [quad.id]);
    let slots = scene.material_slots(quad.id);
    assert_eq!(slots.len(), 2);
    let names: Vec<&str> = slots
        .iter()
        .map(|&id| scene.material(id).unwrap().name.as_str())
        .collect();
    assert_eq!(names, ["Painted", "Steel"]);
    assert_eq!(scene.slot_face_counts(quad.id), vec![2, 2]);
    let material = scene.slot_material(quad.id, 0).unwrap();
    let texture = material.textures[TextureSlot::BaseColor as usize]
        .as_ref()
        .expect("base color texture");
    // The factor is baked into the image; the green channel of white
    // becomes 0.5 linear.
    assert_eq!(material.base_color, Vec3::ONE);
    let green = f32::from(texture.rgba[1]) / 255.0;
    close(green, linear_to_srgb(0.5), 1.0 / 255.0, "baked factor");
    assert!(
        material.graph.is_some(),
        "textures are wired as image nodes"
    );
    let mesh = scene.object_mesh(quad.id).unwrap();
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (8, 4));
    assert_eq!(mesh.attributes.material_indices, vec![0, 0, 1, 1]);
    // V flips from glTF's top-down to Supersolid's bottom-up.
    assert_eq!(
        mesh.attributes.uv_maps[0].uvs[0][0],
        crate::Vec2::new(0.0, 0.0)
    );
    let steel = scene.slot_material(quad.id, 1).unwrap();
    assert_eq!(
        (steel.base_metalness, steel.specular_roughness),
        (1.0, 0.25)
    );
    close(
        scene.world_transform(quad.id).unwrap().w_axis.y,
        1.0,
        0.0,
        "placement",
    );
}

#[test]
fn external_buffers_need_a_resolver() {
    let mut buffer = Buffer::default();
    let (p, uv, i) = buffer.quad(0.0);
    let data = buffer.data.clone();
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Quad", "mesh": 0 }],
        "meshes": [{ "primitives": [
            { "attributes": { "POSITION": p, "TEXCOORD_0": uv }, "indices": i }
        ]}],
    });
    let bytes = buffer.finish(document, Some("quad%20data.bin"));

    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("quad.gltf", &bytes).unwrap();
    assert_eq!(report.meshes, 0);
    assert!(
        report.notes.iter().any(|n| n.contains("Buffer 0")),
        "{:?}",
        report.notes
    );

    let mut scene = Scene::empty();
    let mut asked = Vec::new();
    let report = scene
        .import_gltf_bytes_with("quad.gltf", &bytes, &mut |uri| {
            asked.push(uri.to_owned());
            Ok(data.clone())
        })
        .unwrap();
    assert_eq!(asked, ["quad data.bin"]);
    assert_eq!(report.meshes, 1, "{:?}", report.notes);
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[test]
fn native_resolver_stays_in_the_files_folder() {
    for bad in [
        "../secret.bin",
        "/etc/passwd",
        "C:\\x.bin",
        "https://example.com/a.bin",
    ] {
        assert!(super::relative_uri(bad).is_err(), "{bad}");
    }
    assert!(super::relative_uri("textures/wood.png").is_ok());
    assert!(super::relative_uri("./mesh.bin").is_ok());
}

#[test]
fn broken_files_fail_without_touching_the_scene() {
    let mut scene = sample_scene();
    let before = scene.objects.len();
    for bytes in [
        b"not a gltf".as_slice(),
        br#"{"asset":{"version":"1.0"}}"#.as_slice(),
        b"glTF\x02\x00\x00\x00\xff\xff\x00\x00".as_slice(),
        br#"{"asset":{"version":"2.0"},"nodes":[]}"#.as_slice(),
    ] {
        assert!(scene.import_gltf_bytes("bad.gltf", bytes).is_err());
        assert_eq!(scene.objects.len(), before);
    }
}

#[test]
fn unsupported_features_become_notes() {
    let mut buffer = Buffer::default();
    let (p, _, i) = buffer.quad(0.0);
    let document = json!({
        "asset": { "version": "2.0" },
        "extensionsRequired": ["KHR_draco_mesh_compression"],
        "extensionsUsed": ["KHR_draco_mesh_compression", "KHR_lights_punctual"],
        "extensions": { "KHR_lights_punctual": { "lights": [{ "type": "area" }] } },
        "nodes": [
            { "name": "Skinned", "mesh": 0, "skin": 0 },
            { "name": "Compressed", "mesh": 1 },
            { "name": "Fisheye", "camera": 0 },
            { "name": "Panel", "extensions": { "KHR_lights_punctual": { "light": 0 } } }
        ],
        "skins": [{ "joints": [0] }],
        "meshes": [
            { "primitives": [{ "attributes": { "POSITION": p }, "indices": i }] },
            { "primitives": [{ "attributes": {}, "extensions": { "KHR_draco_mesh_compression": {} } }] }
        ],
        "cameras": [{ "type": "fisheye" }],
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("odd.gltf", &bytes).unwrap();
    assert_eq!(report.objects.len(), 4);
    assert_eq!(report.meshes, 1);
    for expected in [
        "requires KHR_draco_mesh_compression",
        "Skins",
        "Draco",
        "fisheye",
        "area",
    ] {
        assert!(
            report.notes.iter().any(|n| n.contains(expected)),
            "{expected} in {:?}",
            report.notes
        );
    }
}

#[test]
fn spline_step_and_linear_channels_import_exactly() {
    let mut buffer = Buffer::default();
    let times = buffer.floats(&[0.0, 1.0], "SCALAR", 1);
    let spline = buffer.floats(
        &[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 3.0, 0.0, 0.0, // in, value, out of key 0
            0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 0.0, 0.0, 0.0, // key 1
        ],
        "VEC3",
        3,
    );
    let step_times = buffer.floats(&[0.0, 0.5], "SCALAR", 1);
    let step = buffer.floats(&[1.0, 1.0, 1.0, 2.0, 2.0, 2.0], "VEC3", 3);
    let turn_times = buffer.floats(&[0.0, 1.0, 2.0], "SCALAR", 1);
    let h = std::f32::consts::FRAC_1_SQRT_2;
    let turns = buffer.floats(
        &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, h, h, 0.0, 0.0, 1.0, 0.0],
        "VEC4",
        4,
    );
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Mover" }],
        "animations": [{
            "channels": [
                { "sampler": 0, "target": { "node": 0, "path": "translation" } },
                { "sampler": 1, "target": { "node": 0, "path": "scale" } },
                { "sampler": 2, "target": { "node": 0, "path": "rotation" } }
            ],
            "samplers": [
                { "input": times, "output": spline, "interpolation": "CUBICSPLINE" },
                { "input": step_times, "output": step, "interpolation": "STEP" },
                { "input": turn_times, "output": turns }
            ]
        }]
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("moves.gltf", &bytes).unwrap();
    assert_eq!(report.animated, 1);
    let mover = by_name(&scene, "Mover").id;
    let curve = |path: &str| scene.animation.curve(mover, path).unwrap().clone();
    // glTF time 0 is frame 0. Hermite at t = 0.5 s (frame 12): 0.125 * 3 + 0.5 * 1.
    close(
        curve("transform.translation.x").evaluate(12.0),
        0.875,
        1.0e-4,
        "spline x",
    );
    close(
        curve("transform.translation.z").evaluate(24.0),
        3.0,
        1.0e-6,
        "spline z",
    );
    let scale = curve("transform.scale.y");
    close(scale.evaluate(11.9), 1.0, 0.0, "step before");
    close(scale.evaluate(12.0), 2.0, 0.0, "step at key");
    let z: Vec<f32> = curve("transform.rotation.z")
        .keys
        .iter()
        .map(|k| k.value)
        .collect();
    assert_eq!(z.len(), 3, "{z:?}");
    for (value, expected) in z.iter().zip([0.0, FRAC_PI_2, PI]) {
        close(*value, expected, 1.0e-5, "quarter turns");
    }
    assert_eq!(scene.animation.frame_end, 120);

    // Exported again, the spline and the steps stay exact.
    let export = scene
        .export_gltf_bytes(&GltfExportOptions {
            binary: false,
            ..GltfExportOptions::default()
        })
        .unwrap();
    let json: Value = serde_json::from_slice(&export.bytes).unwrap();
    let kinds: Vec<&str> = json["animations"][0]["samplers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["interpolation"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["CUBICSPLINE", "LINEAR", "STEP"],
        "{:?}",
        export.notes
    );
}

#[test]
fn fine_linear_rotation_keys_stay_one_to_one() {
    // An eased quarter-ish turn about Y, keyed every frame like Blender's
    // sampled export. Tiny steps must not read as off the slerp path.
    let mut buffer = Buffer::default();
    let times: Vec<f32> = (0..24).map(|i| i as f32 / 24.0).collect();
    let mut values = Vec::new();
    for i in 0..24 {
        let s = i as f32 / 23.0;
        let angle = 1.5 * s * s * (3.0 - 2.0 * s);
        let q = glam::Quat::from_rotation_y(angle);
        values.extend_from_slice(&q.to_array());
    }
    let input = buffer.floats(&times, "SCALAR", 1);
    let output = buffer.floats(&values, "VEC4", 4);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Spinner" }],
        "animations": [{
            "channels": [{ "sampler": 0, "target": { "node": 0, "path": "rotation" } }],
            "samplers": [{ "input": input, "output": output }]
        }]
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    scene.import_gltf_bytes("spin.gltf", &bytes).unwrap();
    let spinner = by_name(&scene, "Spinner").id;
    let curve = scene
        .animation
        .curve(spinner, "transform.rotation.y")
        .unwrap();
    assert_eq!(curve.keys.len(), 24);
    let export = scene
        .export_gltf_bytes(&GltfExportOptions {
            binary: false,
            ..GltfExportOptions::default()
        })
        .unwrap();
    assert!(export.notes.is_empty(), "{:?}", export.notes);
    let json: Value = serde_json::from_slice(&export.bytes).unwrap();
    let sampler = &json["animations"][0]["samplers"][0];
    assert_eq!(sampler["interpolation"], "LINEAR");
    let count = json["accessors"][sampler["input"].as_u64().unwrap() as usize]["count"].clone();
    assert_eq!(count, 24);
}

/// A cube whose top face uses a second material slot.
fn two_slot_cube_scene() -> (Scene, u64) {
    let mut scene = Scene::empty();
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let top: Vec<usize> = (0..mesh.faces.len())
        .filter(|&f| mesh.face_normal(f).y > 0.99)
        .collect();
    mesh.assign_material(top, 1).unwrap();
    let mesh = scene.create_mesh_data("Cube", mesh).unwrap();
    let paint = |color: [f32; 3]| crate::Material {
        base_color: Vec3::from_array(color),
        ..crate::Material::default()
    };
    let red = scene
        .create_material_data("Red", paint([0.8, 0.1, 0.1]))
        .unwrap();
    let blue = scene
        .create_material_data("Blue", paint([0.1, 0.1, 0.8]))
        .unwrap();
    let cube = scene
        .instantiate_mesh("Cube", mesh, vec![red, blue])
        .unwrap();
    (scene, cube)
}

#[test]
fn export_writes_one_primitive_per_used_slot_and_reimports_the_slots() {
    let (mut scene, cube) = two_slot_cube_scene();
    // An unused third slot is not written.
    let green = scene
        .create_material_data("Green", crate::Material::default())
        .unwrap();
    scene.push_material_slot(cube, green).unwrap();
    for binary in [true, false] {
        let export = scene
            .export_gltf_bytes(&GltfExportOptions {
                binary,
                ..GltfExportOptions::default()
            })
            .unwrap();
        let json: Value = if binary {
            let length = u32::from_le_bytes(export.bytes[12..16].try_into().unwrap()) as usize;
            serde_json::from_slice(&export.bytes[20..20 + length]).unwrap()
        } else {
            serde_json::from_slice(&export.bytes).unwrap()
        };
        let primitives = json["meshes"][0]["primitives"].as_array().unwrap();
        assert_eq!(primitives.len(), 2, "one primitive per used slot");
        let material_names: Vec<&str> = primitives
            .iter()
            .map(|p| {
                json["materials"][p["material"].as_u64().unwrap() as usize]["name"]
                    .as_str()
                    .unwrap()
            })
            .collect();
        assert_eq!(material_names, ["Red", "Blue"]);

        let mut copy = Scene::empty();
        let report = copy
            .import_gltf_bytes(if binary { "cube.glb" } else { "cube.gltf" }, &export.bytes)
            .unwrap();
        assert_eq!(report.objects.len(), 1, "{:?}", report.notes);
        let id = report.objects[0];
        let names: Vec<&str> = copy
            .material_slots(id)
            .iter()
            .map(|&m| copy.material(m).unwrap().name.as_str())
            .collect();
        assert_eq!(names, ["Red", "Blue"]);
        // Each quad exports as two triangles.
        assert_eq!(copy.slot_face_counts(id), vec![10, 2]);
        let mesh = copy.object_mesh(id).unwrap();
        for face in 0..mesh.faces.len() {
            let top = mesh.face_normal(face).y > 0.99;
            assert_eq!(mesh.face_material(face), u32::from(top));
        }
        assert_eq!(mesh.positions.len(), 8, "slots share welded corners");
        close3(
            copy.slot_material(id, 1).unwrap().base_color,
            Vec3::new(0.1, 0.1, 0.8),
            1.0e-6,
            "slot material",
        );
    }
}

#[test]
fn linked_meshes_with_different_slot_materials_export_separately() {
    let (mut scene, cube) = two_slot_cube_scene();
    let mesh = scene.object(cube).unwrap().mesh_id().unwrap();
    let slots = scene.material_slots(cube).to_vec();
    let same = scene.instantiate_mesh("Same", mesh, slots.clone()).unwrap();
    let swapped = scene
        .instantiate_mesh("Swapped", mesh, vec![slots[1], slots[0]])
        .unwrap();
    scene.object_mut(same).unwrap().transform.translation = Vec3::X * 3.0;
    scene.object_mut(swapped).unwrap().transform.translation = Vec3::X * 6.0;
    let export = scene
        .export_gltf_bytes(&GltfExportOptions {
            binary: false,
            ..GltfExportOptions::default()
        })
        .unwrap();
    let json: Value = serde_json::from_slice(&export.bytes).unwrap();
    assert_eq!(json["meshes"].as_array().unwrap().len(), 2);
    let mut copy = Scene::empty();
    copy.import_gltf_bytes("cubes.gltf", &export.bytes).unwrap();
    let names = |object: &Object| -> Vec<String> {
        copy.material_slots(object.id)
            .iter()
            .map(|&m| copy.material(m).unwrap().name.clone())
            .collect()
    };
    assert_eq!(names(by_name(&copy, "Same")), ["Red", "Blue"]);
    assert_eq!(names(by_name(&copy, "Swapped")), ["Blue", "Red"]);
    assert_eq!(
        copy.slot_face_counts(by_name(&copy, "Swapped").id),
        vec![10, 2]
    );
}

#[test]
fn percent_signs_that_encode_nothing_are_kept() {
    for (uri, path) in [
        // Unencoded names from exporters that skip the encoding.
        ("Rabatt 50% Öl.png", "Rabatt 50% Öl.png"),
        ("50%€.png", "50%€.png"),
        ("100%", "100%"),
        ("a%2", "a%2"),
        ("a%+5.png", "a%+5.png"),
        ("wood%20grain.png", "wood grain.png"),
        ("%C3%96l.png", "Öl.png"),
    ] {
        assert_eq!(super::document::decode_uri(uri), path, "{uri}");
    }
}

/// A document with one mesh node whose single primitive has positions from
/// accessor 0, over a buffer of `length` zero bytes.
fn one_primitive(accessor: Value, views: Value, length: usize) -> Vec<u8> {
    let data = STANDARD.encode(vec![0_u8; length]);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Node", "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }],
        "accessors": [accessor],
        "bufferViews": views,
        "buffers": [{
            "uri": format!("data:application/octet-stream;base64,{data}"),
            "byteLength": length
        }],
    });
    serde_json::to_vec(&document).unwrap()
}

#[test]
fn ranges_that_overflow_are_refused() {
    let view = json!({ "buffer": 0, "byteLength": 12 });
    let strided = json!({ "buffer": 0, "byteLength": 12, "byteStride": 1_u64 << 63 });
    let sparse = |indices: u64, values: u64| {
        json!({
            "componentType": 5126, "count": 3, "type": "VEC3",
            "sparse": {
                "count": 1,
                "indices": { "bufferView": 0, "byteOffset": indices, "componentType": 5123 },
                "values": { "bufferView": 0, "byteOffset": values }
            }
        })
    };
    for (accessor, view) in [
        (
            json!({ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }),
            strided,
        ),
        (sparse(u64::MAX - 1, 0), view.clone()),
        (sparse(0, u64::MAX - 11), view),
    ] {
        let bytes = one_primitive(accessor, json!([view]), 12);
        let mut scene = Scene::empty();
        let report = scene.import_gltf_bytes("crafted.gltf", &bytes).unwrap();
        assert_eq!(report.meshes, 0);
        assert!(
            report.notes.iter().any(|n| n.contains("runs past")),
            "{:?}",
            report.notes
        );
    }
}

#[test]
fn stated_counts_are_held_against_what_a_mesh_can_use() {
    // Without a buffer view an accessor is all zeros, so a file of a few
    // hundred bytes can ask for gigabytes.
    let accessor = json!({ "componentType": 5126, "count": 50_000_000, "type": "VEC3" });
    let bytes = one_primitive(accessor, json!([]), 4);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("huge.gltf", &bytes).unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("50000000 values, more than")),
        "{:?}",
        report.notes
    );

    // Repeating one large primitive stops too, instead of running for hours.
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": vec![json!({ "attributes": { "POSITION": 0 } }); 500] }],
        "accessors": [{ "componentType": 5126, "count": 6_000_000, "type": "VEC3" }],
    });
    let bytes = serde_json::to_vec(&document).unwrap();
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("repeated.gltf", &bytes).unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("more geometry than Supersolid imports")),
        "{:?}",
        report.notes.first()
    );
}

#[test]
fn primitives_that_share_a_vertex_buffer_read_it_once() {
    // Some exporters write one vertex buffer for the whole model and split
    // its triangles by material or by part.
    let vertices = 2_500_000;
    let parts = 110_u16;
    let mut buffer = Buffer::default();
    let triangles: Vec<usize> = (0..parts)
        .map(|k| buffer.indices(&[3 * k, 3 * k + 1, 3 * k + 2]))
        .collect();
    let corners: Vec<f32> = (0..parts)
        .flat_map(|k| {
            let x = f32::from(k) * 2.0;
            [x, 0.0, 0.0, x + 1.0, 0.0, 0.0, x, 1.0, 0.0]
        })
        .collect();
    let corners = buffer.floats(&corners, "VEC3", 3);
    let places = buffer.indices(&(0..3 * parts).collect::<Vec<_>>());
    // Zeros but for the corners used, so the file stays small. Each of
    // these accessors has the view of the same number.
    buffer.accessors.push(json!({
        "componentType": 5126, "count": vertices, "type": "VEC3",
        "sparse": {
            "count": 3 * parts,
            "indices": { "bufferView": places, "componentType": 5123 },
            "values": { "bufferView": corners }
        }
    }));
    let positions = buffer.accessors.len() - 1;
    buffer
        .accessors
        .push(json!({ "componentType": 5126, "count": vertices, "type": "VEC2" }));
    let uvs = buffer.accessors.len() - 1;
    let primitive = |k: &usize| {
        json!({
            "attributes": { "POSITION": positions, "TEXCOORD_0": uvs }, "indices": k
        })
    };
    // Half of the parts in a mesh of their own.
    let (first, second) = triangles.split_at(usize::from(parts) / 2);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "First", "mesh": 0 }, { "name": "Second", "mesh": 1 }],
        "meshes": [
            { "primitives": first.iter().map(primitive).collect::<Vec<_>>() },
            { "primitives": second.iter().map(primitive).collect::<Vec<_>>() }
        ],
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("shared.gltf", &bytes).unwrap();
    let faces = |name| {
        let id = by_name(&scene, name).id;
        scene.object_mesh(id).unwrap().faces.len()
    };
    assert_eq!(
        faces("First") + faces("Second"),
        usize::from(parts),
        "{:?}",
        report.notes
    );
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

#[test]
fn deep_hierarchies_import_without_recursion() {
    let count = 1_500;
    let nodes: Vec<Value> = (0..count)
        .map(|i| {
            if i + 1 < count {
                json!({ "name": format!("Bone {i}"), "children": [i + 1] })
            } else {
                json!({ "name": format!("Bone {i}") })
            }
        })
        .collect();
    let document = json!({ "asset": { "version": "2.0" }, "nodes": nodes });
    let bytes = serde_json::to_vec(&document).unwrap();
    // The stack of the desktop's background threads on macOS.
    let (scene, report) = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            let mut scene = Scene::empty();
            let report = scene.import_gltf_bytes("chain.gltf", &bytes).unwrap();
            (scene, report)
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(report.objects.len(), 1_000);
    assert_eq!(report.roots.len(), 1);
    assert!(
        report.notes.iter().any(|n| n.contains("levels deep")),
        "{:?}",
        report.notes
    );
    assert_eq!(
        by_name(&scene, "Bone 999").parent,
        Some(by_name(&scene, "Bone 998").id)
    );
}

#[test]
fn nodes_import_depth_first_in_file_order() {
    let document = json!({
        "asset": { "version": "2.0" },
        "scenes": [{ "nodes": [0, 4] }],
        "nodes": [
            { "name": "A", "children": [2, 1] },
            { "name": "C" },
            { "name": "B", "children": [3] },
            { "name": "B1" },
            { "name": "D" }
        ],
    });
    let mut scene = Scene::empty();
    let report = scene
        .import_gltf_bytes("tree.gltf", &serde_json::to_vec(&document).unwrap())
        .unwrap();
    let names = |ids: &[u64]| -> Vec<String> {
        ids.iter()
            .map(|&id| scene.object(id).unwrap().name.clone())
            .collect()
    };
    assert_eq!(names(&report.objects), ["A", "B", "B1", "C", "D"]);
    assert_eq!(names(&report.roots), ["A", "D"]);
}

#[test]
fn objects_that_pop_in_from_zero_scale_import() {
    let mut buffer = Buffer::default();
    let times = buffer.floats(&[0.0, 0.5, 1.0], "SCALAR", 1);
    let scales = buffer.floats(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0], "VEC3", 3);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Badge" }],
        "animations": [{
            "channels": [{ "sampler": 0, "target": { "node": 0, "path": "scale" } }],
            "samplers": [{ "input": times, "output": scales }]
        }]
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    scene.import_gltf_bytes("pop.gltf", &bytes).unwrap();
    let badge = by_name(&scene, "Badge");
    // As small as playback makes it at this frame, and full size later.
    assert_eq!(badge.transform.scale, Vec3::splat(1.0e-5));
    let id = badge.id;
    crate::animation::set_frame(&mut scene, 24.0);
    close3(
        scene.object(id).unwrap().transform.scale,
        Vec3::ONE,
        1.0e-6,
        "scale at the last key",
    );
}

/// The times and rotations of a track with few enough keys, but whose turns
/// each become many Euler keys: more than a curve holds.
fn spinning(buffer: &mut Buffer) -> (usize, usize) {
    let count = 20_000;
    let times: Vec<f32> = (0..count).map(|k| k as f32 / 60.0).collect();
    let turns: Vec<f32> = (0..count)
        .flat_map(|k| {
            let axis = if k % 2 == 0 {
                Vec3::new(1.0, 1.0, 0.0)
            } else {
                Vec3::new(0.0, 1.0, 1.0)
            };
            glam::Quat::from_axis_angle(axis.normalize(), 2.5).to_array()
        })
        .collect();
    (
        buffer.floats(&times, "SCALAR", 1),
        buffer.floats(&turns, "VEC4", 4),
    )
}

#[test]
fn a_track_with_too_many_keys_costs_only_itself() {
    let mut buffer = Buffer::default();
    let (p, uv, i) = buffer.quad(0.0);
    let long: Vec<f32> = (0..100_001).map(|k| k as f32 / 60.0).collect();
    let times = buffer.floats(&long, "SCALAR", 1);
    let values = buffer.floats(&vec![0.0; long.len() * 3], "VEC3", 3);
    let (spin_input, spin_output) = spinning(&mut buffer);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Quad", "mesh": 0 }],
        "meshes": [{ "primitives": [
            { "attributes": { "POSITION": p, "TEXCOORD_0": uv }, "indices": i }
        ]}],
        "animations": [{
            "channels": [
                { "sampler": 0, "target": { "node": 0, "path": "translation" } },
                { "sampler": 1, "target": { "node": 0, "path": "rotation" } }
            ],
            "samplers": [
                { "input": times, "output": values },
                { "input": spin_input, "output": spin_output }
            ]
        }]
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("mocap.gltf", &bytes).unwrap();
    assert_eq!((report.meshes, report.animated), (1, 0));
    for channel in ["translation", "rotation"] {
        assert!(
            report
                .notes
                .iter()
                .any(|n| n.contains(&format!("{channel} channel skipped"))),
            "{:?}",
            report.notes
        );
    }
}

#[test]
fn tracks_that_are_refused_count_towards_the_limit() {
    // Each refusal costs as much as the longest track that fits, and a small
    // file can point thousands of nodes at one track.
    let nodes = 90;
    let mut buffer = Buffer::default();
    let (input, output) = spinning(&mut buffer);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": vec![json!({}); nodes],
        "animations": [{
            "channels": (0..nodes)
                .map(|n| json!({ "sampler": 0, "target": { "node": n, "path": "rotation" } }))
                .collect::<Vec<_>>(),
            "samplers": [{ "input": input, "output": output }]
        }]
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("spin.gltf", &bytes).unwrap();
    let noted = |text: &str| report.notes.iter().filter(|n| n.contains(text)).count();
    let tried = noted("needs more than");
    assert!((1..70).contains(&tried), "{tried} of {nodes} were tried");
    assert_eq!(
        noted("hold more keys than Supersolid imports"),
        nodes - tried
    );
}

/// Four pixels that all differ, so a flipped or misplaced image shows.
fn four_colors() -> TextureImage {
    TextureImage {
        name: "label".into(),
        width: 2,
        height: 2,
        rgba: vec![
            200, 0, 0, 255, 0, 200, 0, 255, //
            0, 0, 200, 255, 90, 90, 90, 255,
        ],
    }
}

fn png_uri(image: &TextureImage) -> String {
    format!(
        "data:image/png;base64,{}",
        STANDARD.encode(encode_png(image).unwrap())
    )
}

/// One textured quad with `material` as its glTF material.
fn textured_quad(material: Value, image: &str) -> Vec<u8> {
    let mut buffer = Buffer::default();
    let (p, uv, i) = buffer.quad(0.0);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Quad", "mesh": 0 }],
        "meshes": [{ "primitives": [
            { "attributes": { "POSITION": p, "TEXCOORD_0": uv }, "indices": i, "material": 0 }
        ]}],
        "materials": [material],
        "textures": [{ "source": 0 }],
        "images": [{ "uri": image }],
    });
    buffer.finish(document, None)
}

#[test]
fn textures_use_the_uv_map_and_the_export_warns_when_they_do_not() {
    let bytes = textured_quad(
        json!({ "name": "Label", "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }),
        &png_uri(&four_colors()),
    );
    let mut scene = Scene::empty();
    scene.import_gltf_bytes("label.gltf", &bytes).unwrap();
    let quad = by_name(&scene, "Quad").id;
    assert_eq!(
        scene.object_material(quad).unwrap().mapping,
        crate::TextureMapping::Uv
    );
    let mapping_notes = |scene: &Scene| -> Vec<String> {
        scene
            .export_gltf_bytes(&GltfExportOptions::default())
            .unwrap()
            .notes
            .into_iter()
            .filter(|n| n.contains("mapping") || n.contains("scale and offset"))
            .collect()
    };
    // What came from glTF goes back as it was.
    assert!(
        mapping_notes(&scene).is_empty(),
        "{:?}",
        mapping_notes(&scene)
    );
    // Generated coordinates do not travel, the default ones included.
    scene.object_material_mut(quad).unwrap().mapping = crate::TextureMapping::Box;
    let notes = mapping_notes(&scene);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("Box texture mapping"), "{notes:?}");
    let material = scene.object_material_mut(quad).unwrap();
    material.mapping = crate::TextureMapping::Uv;
    material.texture_scale = crate::Vec2::splat(2.0);
    let notes = mapping_notes(&scene);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("scale and offset"), "{notes:?}");
}

#[test]
fn only_written_images_bring_texture_notes() {
    let notes = |scene: &Scene| {
        scene
            .export_gltf_bytes(&GltfExportOptions::default())
            .unwrap()
            .notes
    };
    // Every primitive has a UV map, and Box is the default mapping.
    let mut scene = Scene::empty();
    scene.add(Primitive::Cube);
    let sphere = scene.add(Primitive::Sphere);
    assert_eq!(notes(&scene), Vec::<String>::new());
    let material = scene.object_material_mut(sphere).unwrap();
    material.texture_scale = crate::Vec2::splat(2.0);
    assert_eq!(notes(&scene), Vec::<String>::new());
    // The image is left out here, so how it was placed does not matter.
    let material = scene.object_material_mut(sphere).unwrap();
    material.textures[TextureSlot::Emission as usize] = Some(four_colors().into());
    let left_out = notes(&scene);
    assert_eq!(left_out.len(), 1, "{left_out:?}");
    assert!(left_out[0].contains("emission is off"), "{left_out:?}");
}

#[test]
fn unlit_textures_glow() {
    let bytes = textured_quad(
        json!({
            "name": "Scan",
            "pbrMetallicRoughness": {
                "baseColorFactor": [1.0, 0.5, 1.0, 1.0],
                "baseColorTexture": { "index": 0 },
                "metallicRoughnessTexture": { "index": 0 }
            },
            "normalTexture": { "index": 0 },
            "emissiveTexture": { "index": 0 },
            "emissiveFactor": [1.0, 1.0, 1.0],
            "extensions": { "KHR_materials_unlit": {} }
        }),
        &png_uri(&four_colors()),
    );
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("scan.gltf", &bytes).unwrap();
    assert_eq!(report.textures, 1, "{:?}", report.notes);
    let quad = by_name(&scene, "Quad").id;
    let material = scene.object_material(quad).unwrap();
    assert_eq!(material.emission(), Vec3::ONE);
    assert_eq!((material.base_weight, material.specular_weight), (0.0, 0.0));
    for slot in [
        TextureSlot::BaseColor,
        TextureSlot::Roughness,
        TextureSlot::Metallic,
        TextureSlot::Normal,
    ] {
        assert!(material.textures[slot as usize].is_none());
    }
    let image = material.textures[TextureSlot::Emission as usize]
        .as_ref()
        .expect("the base color image glows");
    // The factor is baked in: half of green in linear light, red untouched.
    assert_eq!(image.rgba[0], 200);
    let linear = super::materials::srgb_to_linear(200.0 / 255.0) * 0.5;
    close(
        f32::from(image.rgba[5]) / 255.0,
        linear_to_srgb(linear),
        1.0 / 255.0,
        "baked factor",
    );
}

#[test]
fn textures_are_decoded_once_and_only_while_they_fit() {
    // Sixteen megabytes each: four fill the budget.
    let large = png_uri(&TextureImage {
        name: "large".into(),
        width: 2048,
        height: 2048,
        rgba: vec![255; 2048 * 2048 * 4],
    });
    // A fifth has a header of the same size and nothing behind it, so
    // trying to decode it fails with another reason.
    let bytes = STANDARD
        .decode(large.strip_prefix("data:image/png;base64,").unwrap())
        .unwrap();
    let header = format!("data:image/png;base64,{}", STANDARD.encode(&bytes[..64]));
    let mut buffer = Buffer::default();
    let (p, uv, i) = buffer.quad(0.0);
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "name": "Quad", "mesh": 0 }],
        "meshes": [{ "primitives": (0..5).map(|m| json!({
            "attributes": { "POSITION": p, "TEXCOORD_0": uv }, "indices": i, "material": m
        })).collect::<Vec<_>>() }],
        "materials": (0..5).map(|t| json!({
            "pbrMetallicRoughness": { "baseColorTexture": { "index": t } }
        })).collect::<Vec<_>>(),
        "textures": (0..5).map(|s| json!({ "source": s })).collect::<Vec<_>>(),
        "images": [
            { "uri": large }, { "uri": large }, { "uri": large }, { "uri": large },
            { "uri": header }
        ],
    });
    let bytes = buffer.finish(document, None);
    let mut scene = Scene::empty();
    let report = scene.import_gltf_bytes("city.gltf", &bytes).unwrap();
    assert_eq!((report.textures, report.textures_skipped), (4, 1));
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.ends_with("1 texture skipped: the scene's 64 MiB texture budget is full")),
        "{:?}",
        report.notes
    );

    // Two textures over one image read it once.
    let mut buffer = Buffer::default();
    let (p, uv, i) = buffer.quad(0.0);
    let data = buffer.data.clone();
    let primitive = |m: usize| json!({ "attributes": { "POSITION": p, "TEXCOORD_0": uv }, "indices": i, "material": m });
    let document = json!({
        "asset": { "version": "2.0" },
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [primitive(0), primitive(1)] }],
        "materials": [
            { "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } },
            { "pbrMetallicRoughness": { "baseColorTexture": { "index": 1 } } }
        ],
        "textures": [{ "source": 0 }, { "source": 0 }],
        "images": [{ "uri": "label.png" }],
    });
    let bytes = buffer.finish(document, Some("mesh.bin"));
    let png = encode_png(&four_colors()).unwrap();
    let mut reads = 0;
    let report = Scene::empty()
        .import_gltf_bytes_with("shared.gltf", &bytes, &mut |uri| {
            if uri == "mesh.bin" {
                return Ok(data.clone());
            }
            reads += 1;
            Ok(png.clone())
        })
        .unwrap();
    assert_eq!((report.textures, reads), (2, 1), "{:?}", report.notes);
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[test]
fn a_panic_while_reading_becomes_an_error() {
    assert_eq!(super::contain_panics(|| Ok(1)).unwrap(), 1);
    let error = super::contain_panics::<()>(|| panic!("index out of range")).unwrap_err();
    assert!(error.to_string().contains("could not be read"), "{error}");
}
