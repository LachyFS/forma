//! Tests that run on every target, including the browser build. Natively
//! they are ordinary tests; on `wasm32-unknown-unknown` they run under Node
//! through wasm-bindgen-test (see `scripts/test-wasm.sh`):
//!
//! ```sh
//! CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
//!     cargo test -p supersolid-core --target wasm32-unknown-unknown --test portable
//! ```
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test as test;

use std::collections::BTreeSet;
use supersolid_core::{
    Camera, Parameters, Primitive, Ray, Scene, Sketch, SketchCurve, SketchPlane, ThreeMfOptions,
    Units, Vec2, Vec3, threemf,
};

const ASCII_TRIANGLE: &str = "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 10 0 0\nvertex 0 20 0\nendloop\nendfacet\nendsolid t\n";

#[test]
fn scene_documents_round_trip_through_bytes() {
    let scene = supersolid_core::studio::studio_scene();
    let bytes = scene.to_bytes().unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.contains("\"format\": \"supersolid\""));
    let restored = Scene::from_bytes(&bytes).unwrap();
    assert_eq!(restored.objects.len(), scene.objects.len());
    assert_eq!(restored.parts.len(), 1);
    // Encoding is deterministic, so a reload saves identical bytes.
    assert_eq!(restored.to_bytes().unwrap(), bytes);
}

#[test]
fn scene_bytes_are_checked_like_files() {
    assert!(Scene::from_bytes(b"not json").is_err());
    let error = Scene::from_bytes(br#"{"format":"other","version":4,"scene":{}}"#).unwrap_err();
    assert!(format!("{error:#}").contains("not a Supersolid scene"));
    let error =
        Scene::from_bytes(br#"{"format":"supersolid","version":99,"scene":{}}"#).unwrap_err();
    assert!(format!("{error:#}").contains("newer Supersolid"));
}

#[test]
fn obj_imports_and_exports_through_bytes() {
    let mut scene = Scene::empty();
    let id = scene
        .import_obj_bytes(
            "quad.obj",
            b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n",
        )
        .unwrap();
    assert_eq!(scene.object(id).unwrap().name, "quad");
    let text = String::from_utf8(scene.export_obj_bytes().unwrap()).unwrap();
    assert!(text.contains("\no quad\n"));
    assert!(text.contains("f 1 2 3 4"));
    // A failed import leaves the scene untouched.
    let objects = scene.objects.len();
    assert!(scene.import_obj_bytes("bad.obj", b"v 0 0\n").is_err());
    assert_eq!(scene.objects.len(), objects);
}

#[test]
fn stl_imports_and_exports_through_bytes() {
    let mut scene = Scene::empty();
    let id = scene
        .import_stl_bytes("triangle.stl", ASCII_TRIANGLE.as_bytes(), 0.001)
        .unwrap();
    assert_eq!(scene.object(id).unwrap().name, "triangle");
    let mesh = scene.object_mesh(id).unwrap();
    assert!(
        (mesh.positions[2].y - 0.02).abs() < 1e-6,
        "millimetres to metres"
    );
    let stl = scene.export_stl_bytes(0.001, None).unwrap();
    assert_eq!(stl.len(), 84 + 50);
    assert_eq!(u32::from_le_bytes(stl[80..84].try_into().unwrap()), 1);
    // Binary round trip through bytes.
    let mut again = Scene::empty();
    again.import_stl_bytes("copy.stl", &stl, 0.001).unwrap();
    // Selections and unit checks behave as in the path-based export.
    let empty = BTreeSet::new();
    assert!(scene.export_stl_bytes(0.001, Some(&empty)).is_err());
    assert!(scene.export_stl_bytes(0.0, None).is_err());
    assert!(scene.import_stl_bytes("x.stl", b"", f32::NAN).is_err());
}

#[test]
fn the_studio_scene_builds_and_picks() {
    let scene = supersolid_core::studio::studio_scene();
    scene.validate().unwrap();
    let hero = supersolid_core::studio::hero(&scene).unwrap();
    assert!(scene.object(hero).unwrap().is_part());
    // Meshes are pickable; a ray straight down onto the plinth's top hits it.
    let ray = Ray {
        origin: Vec3::new(2.9, 5.0, 2.0),
        direction: Vec3::NEG_Y,
    };
    let hit = scene.pick(ray).expect("the plinth is under the ray");
    assert_eq!(scene.object(hit.object_id).unwrap().name, "Studio plinth");
    // The startup camera frames the scene: its centre ray hits geometry.
    let camera: &Camera = &scene.camera;
    assert!(camera.position().is_finite());
    assert!(
        scene
            .pick(camera.ray(Vec2::splat(0.5), 16.0 / 9.0))
            .is_some()
    );
}

#[test]
fn mesh_and_sketch_tools_run() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    let mesh = scene.object_mesh_mut(id).unwrap();
    mesh.subdivide_checked().unwrap();
    assert_eq!(mesh.faces.len(), 24);
    let mut sketch = Sketch::new(SketchPlane::ground());
    sketch.entities.push(
        SketchCurve::Circle {
            center: Vec2::ZERO,
            radius: 1.0,
        }
        .into(),
    );
    assert_eq!(sketch.profiles(supersolid_core::SKETCH_TOLERANCE).len(), 1);
}

/// The path-based forms write exactly the bytes the byte-based forms return.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[test]
fn path_and_byte_forms_agree() {
    let directory = tempfile::tempdir().unwrap();
    let scene = supersolid_core::studio::studio_scene();
    let path = directory.path().join("studio.supersolid");
    scene.save(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), scene.to_bytes().unwrap());
    let obj = directory.path().join("studio.obj");
    scene.export_obj(&obj).unwrap();
    assert_eq!(
        std::fs::read(&obj).unwrap(),
        scene.export_obj_bytes().unwrap()
    );
    let stl = directory.path().join("studio.stl");
    scene.export_stl(&stl, 0.01, None).unwrap();
    assert_eq!(
        std::fs::read(&stl).unwrap(),
        scene.export_stl_bytes(0.01, None).unwrap()
    );
    let mut from_path = Scene::empty();
    let mut from_bytes = Scene::empty();
    from_path.import_stl(&stl, 0.01).unwrap();
    from_bytes
        .import_stl_bytes("studio.stl", &std::fs::read(&stl).unwrap(), 0.01)
        .unwrap();
    assert_eq!(from_path, from_bytes);
}

#[test]
fn scenes_are_checked_and_written_for_printing() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    scene.object_mut(id).unwrap().transform.scale = Vec3::splat(0.01);
    let reports = supersolid_core::print_check::check(&scene, &Default::default()).unwrap();
    assert_eq!(reports[0].summary(), "Closed solid, ready to print");
    let options = ThreeMfOptions {
        title: "Cube".into(),
        ..Default::default()
    };
    let written = threemf::encode(&scene, &options).unwrap();
    assert!(written.bytes.starts_with(b"PK"));
    assert_eq!(written, threemf::encode(&scene, &options).unwrap());
}

#[test]
fn formulas_evaluate_the_same_everywhere() {
    let units = Units::new_document();
    let mut parameters = Parameters::default();
    parameters.add("wall", "1/8in", units).unwrap();
    parameters.add("tilt", "30deg", units).unwrap();
    parameters
        .add("lip", "round(wall * 2 + 10 * sin(tilt), 0.5)", units)
        .unwrap();
    // Bits, so a browser and a desktop never disagree on a saved value.
    let lip = parameters.by_name("lip").unwrap().value;
    assert_eq!(lip.to_bits(), 0.0115f64.to_bits());
}
