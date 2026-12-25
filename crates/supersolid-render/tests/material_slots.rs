//! Per-face material slots: a cube whose top face is in a red slot and
//! whose other faces are in a blue slot renders red on top and blue on the
//! sides in every shaded mode and with every ray traversal.
use supersolid_core::{Material, Primitive, Scene, Vec2, Vec3};
use supersolid_render::{Backend, RenderMode, RenderSettings, Renderer, Traversal};

const SIZE: u32 = 72;

fn two_slot_cube() -> Scene {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    let color = |rgb: Vec3| Material {
        base_color: rgb,
        specular_roughness: 0.6,
        ..Material::default()
    };
    let blue = scene
        .create_material_data("Blue", color(Vec3::new(0.04, 0.06, 0.8)))
        .unwrap();
    let red = scene
        .create_material_data("Red", color(Vec3::new(0.8, 0.04, 0.04)))
        .unwrap();
    scene.assign_material(cube, 0, blue).unwrap();
    assert_eq!(scene.push_material_slot(cube, red).unwrap(), 1);
    let top: Vec<usize> = {
        let mesh = scene.object_mesh(cube).unwrap();
        (0..mesh.faces.len())
            .filter(|&f| mesh.face_normal(f).y > 0.99)
            .collect()
    };
    scene.assign_faces_to_slot(cube, top, 1).unwrap();
    scene.camera.target = Vec3::ZERO;
    scene.camera.yaw = 0.6;
    scene.camera.pitch = 0.55;
    scene.camera.distance = 6.0;
    scene.world.color = Vec3::ONE;
    scene.world.strength = 1.0;
    scene
}

/// Pixels whose ray hits the cube well inside the top face (`true`) or a
/// side face (`false`), found with the scene's own CPU picking.
fn classified_pixels(scene: &Scene) -> Vec<(usize, bool)> {
    let mut out = Vec::new();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let uv = Vec2::new(
                (x as f32 + 0.5) / SIZE as f32,
                (y as f32 + 0.5) / SIZE as f32,
            );
            let Some(hit) = scene.pick(scene.camera.ray(uv, 1.0)) else {
                continue;
            };
            let p = hit.position;
            // Keep away from edges, where ink and filtering mix the faces.
            let inside = |a: f32, b: f32| a.abs() < 0.7 && b.abs() < 0.7;
            if p.y > 0.999 && inside(p.x, p.z) {
                out.push(((y * SIZE + x) as usize, true));
            } else if p.y.abs() < 0.7
                && ((p.x.abs() > 0.999 && p.z.abs() < 0.7)
                    || (p.z.abs() > 0.999 && p.x.abs() < 0.7))
            {
                out.push(((y * SIZE + x) as usize, false));
            }
        }
    }
    out
}

fn film(traversal: Traversal, scene: &Scene, settings: &RenderSettings) -> Option<Vec<[f32; 4]>> {
    let mut renderer = match Renderer::with_traversal(Backend::Wgpu, traversal) {
        Ok(renderer) => renderer,
        Err(error) if traversal == Traversal::Hardware => {
            println!("Skipping hardware traversal: {error:#}");
            return None;
        }
        Err(error) => panic!("{error:#}"),
    };
    while renderer.render(scene, settings, 1).unwrap().samples < settings.max_samples {}
    Some(renderer.read_linear_pixels().unwrap())
}

#[test]
fn two_slot_cube_renders_its_top_red_and_sides_blue() {
    let scene = two_slot_cube();
    let pixels = classified_pixels(&scene);
    let tops = pixels.iter().filter(|(_, top)| *top).count();
    let sides = pixels.len() - tops;
    assert!(tops > 40 && sides > 40, "camera sees both: {tops} {sides}");
    for traversal in [Traversal::Binary, Traversal::Wide, Traversal::Hardware] {
        for mode in [
            RenderMode::Solid,
            RenderMode::MaterialPreview,
            RenderMode::Rendered,
        ] {
            let settings = RenderSettings {
                width: SIZE,
                height: SIZE,
                mode,
                max_samples: if mode == RenderMode::Rendered { 16 } else { 1 },
                show_grid: false,
                show_edges: false,
                ..Default::default()
            };
            let Some(film) = film(traversal, &scene, &settings) else {
                continue;
            };
            let mut wrong = Vec::new();
            for &(index, top) in &pixels {
                let [r, _, b, _] = film[index];
                // Solid keeps only a trace of each material's hue, so the
                // test compares red against blue rather than magnitudes.
                let red = r > b * 1.05;
                let blue = b > r * 1.05;
                if (top && !red) || (!top && !blue) {
                    wrong.push((index, top, film[index]));
                }
            }
            assert!(
                wrong.is_empty(),
                "{traversal:?} {mode:?}: {} of {} face pixels have the other slot's colour, e.g. {:?}",
                wrong.len(),
                pixels.len(),
                &wrong[..wrong.len().min(4)]
            );
            if mode != RenderMode::Solid {
                // Away from Solid's clay, the colours are strongly separated.
                let mean = |want: bool| {
                    let picked: Vec<_> = pixels.iter().filter(|(_, top)| *top == want).collect();
                    picked
                        .iter()
                        .map(|(i, _)| Vec3::from_slice(&film[*i][..3]))
                        .sum::<Vec3>()
                        / picked.len() as f32
                };
                let (top, side) = (mean(true), mean(false));
                assert!(top.x > 4.0 * top.z, "{traversal:?} {mode:?}: top {top:?}");
                assert!(
                    side.z > 4.0 * side.x,
                    "{traversal:?} {mode:?}: side {side:?}"
                );
            }
        }
    }
}

#[test]
fn reassigning_faces_changes_the_render() {
    let mut scene = two_slot_cube();
    let settings = RenderSettings {
        width: SIZE,
        height: SIZE,
        mode: RenderMode::MaterialPreview,
        show_grid: false,
        ..Default::default()
    };
    let mut renderer = Renderer::new().unwrap();
    renderer.render(&scene, &settings, 1).unwrap();
    let before = renderer.read_linear_pixels().unwrap();
    // Every face to the red slot. Positions and faces are unchanged, so the
    // new revision re-uploads only because the geometry fingerprint covers
    // face material indices.
    let id = scene.objects[0].id;
    let faces = scene.object_mesh(id).unwrap().faces.len();
    scene.assign_faces_to_slot(id, 0..faces, 1).unwrap();
    renderer.render(&scene, &settings, 2).unwrap();
    let after = renderer.read_linear_pixels().unwrap();
    let side = classified_pixels(&scene)
        .into_iter()
        .find(|(_, top)| !top)
        .unwrap()
        .0;
    assert!(before[side][2] > before[side][0]);
    assert!(after[side][0] > after[side][2], "the side turned red");
}

#[test]
fn custom_code_runs_only_on_its_slots_faces() {
    let mut scene = two_slot_cube();
    let id = scene.objects[0].id;
    // Slot 1 (the top) becomes a custom WGSL surface painting green; the
    // blue sides keep the plain OpenPBR material.
    let red = scene.material_slots(id)[1];
    let material = &mut scene.material_mut(red).unwrap().material;
    material.shader = supersolid_core::ShaderKind::Custom;
    material.custom_language = supersolid_core::ShaderLanguage::Wgsl;
    material.custom_code = "surface.color = vec3(0.05, 0.8, 0.05);".into();
    let pixels = classified_pixels(&scene);
    for mode in [RenderMode::MaterialPreview, RenderMode::Rendered] {
        let settings = RenderSettings {
            width: SIZE,
            height: SIZE,
            mode,
            max_samples: if mode == RenderMode::Rendered { 8 } else { 1 },
            show_grid: false,
            ..Default::default()
        };
        let film = film(Traversal::Wide, &scene, &settings).unwrap();
        for &(index, top) in &pixels {
            let [r, g, b, _] = film[index];
            if top {
                assert!(
                    g > 2.0 * r && g > 2.0 * b,
                    "{mode:?}: top {:?}",
                    film[index]
                );
            } else {
                assert!(
                    b > 2.0 * r && b > 2.0 * g,
                    "{mode:?}: side {:?}",
                    film[index]
                );
            }
        }
    }
}
