//! Numerical transport checks shared by native Metal and every wgpu backend.
use glam::Vec3;
use supersolid_core::{Primitive, Scene};
use supersolid_render::{RenderMode, RenderSettings, Renderer};

fn mean_linear(renderer: &Renderer) -> Vec3 {
    let pixels = renderer.read_linear_pixels().unwrap();
    assert!(pixels.iter().flatten().all(|v| v.is_finite()));
    pixels.iter().map(|p| Vec3::from_slice(p)).sum::<Vec3>() / pixels.len() as f32
}

#[test]
fn white_furnace_preserves_diffuse_energy_and_linear_world_scaling() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Plane);
    let plane = scene.object_mut(id).unwrap();
    plane.transform.scale = Vec3::splat(100.0);
    let material = scene.object_material_mut(id).unwrap();
    material.base_color = Vec3::splat(0.5);
    material.specular_roughness = 1.0;
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 2.0;
    scene.camera.pitch = 1.3;
    scene.world.color = Vec3::ONE;
    scene.world.strength = 1.0;
    let settings = RenderSettings {
        width: 32,
        height: 32,
        mode: RenderMode::Rendered,
        max_samples: 48,
        max_bounces: 1,
        show_grid: false,
        ..Default::default()
    };
    for _ in 0..settings.max_samples {
        renderer.render(&scene, &settings, 1).unwrap();
    }
    let mean = mean_linear(&renderer);
    // A 50% diffuse dielectric has ~48% diffuse + a few percent single-
    // scattering specular energy. This catches MIS double counting and
    // terminal-bounce loss without requiring a particular noise realization.
    assert!(
        (0.46..0.54).contains(&mean.x),
        "Unexpected furnace energy: {mean:?}"
    );
    scene.world.strength = 2.0;
    for _ in 0..settings.max_samples {
        renderer.render(&scene, &settings, 1).unwrap();
    }
    let doubled = mean_linear(&renderer);
    assert!(
        (doubled - mean * 2.0).abs().max_element() < 0.002,
        "Radiance must scale linearly: {mean:?}, {doubled:?}"
    );
}

#[test]
fn preview_furnace_preserves_linear_energy_and_emission() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Plane);
    scene.object_mut(id).unwrap().transform.scale = Vec3::splat(100.0);
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 2.0;
    scene.camera.pitch = 1.55;
    scene.world.color = Vec3::ONE;
    scene.world.strength = 1.0;
    let mut settings = RenderSettings {
        width: 16,
        height: 16,
        mode: RenderMode::MaterialPreview,
        show_grid: false,
        preview: supersolid_render::PreviewSettings {
            use_scene_world: true,
            ambient_occlusion: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let material = scene.object_material_mut(id).unwrap();
    material.base_color = Vec3::splat(0.5);
    material.specular_roughness = 1.0;
    renderer.render(&scene, &settings, 1).unwrap();
    let diffuse = mean_linear(&renderer);
    assert!(
        (0.48..0.53).contains(&diffuse.x),
        "Diffuse furnace energy: {diffuse:?}"
    );
    let material = scene.object_material_mut(id).unwrap();
    material.base_color = Vec3::new(0.7, 0.4, 0.2);
    material.specular_roughness = 0.025;
    material.base_metalness = 1.0;
    renderer.render(&scene, &settings, 2).unwrap();
    let mirror = mean_linear(&renderer);
    assert!(
        (mirror - Vec3::new(0.7, 0.4, 0.2)).abs().max_element() < 0.012,
        "Metal furnace energy: {mirror:?}"
    );
    scene.world.strength = 2.0;
    renderer.render(&scene, &settings, 2).unwrap();
    assert!((mean_linear(&renderer) - mirror * 2.0).abs().max_element() < 0.002);
    scene.world.strength = 0.0;
    scene
        .object_material_mut(id)
        .unwrap()
        .set_emission(Vec3::new(3.0, 1.5, 0.5));
    renderer.render(&scene, &settings, 3).unwrap();
    assert!(
        (mean_linear(&renderer) - Vec3::new(3.0, 1.5, 0.5))
            .abs()
            .max_element()
            < 0.002,
        "Emission is visible radiance independent of world energy"
    );
    settings.preview.use_scene_world = false;
    settings.preview.strength = 0.0;
    renderer.render(&scene, &settings, 3).unwrap();
    assert!(
        (mean_linear(&renderer) - Vec3::new(3.0, 1.5, 0.5))
            .abs()
            .max_element()
            < 0.002
    );
    // The baked texture route must retain the same linear radiometry as
    // an analytic constant world, including HDR values above one.
    let path = std::env::temp_dir().join(format!(
        "supersolid-preview-furnace-{}.hdr",
        std::process::id()
    ));
    let pixels = vec![image::Rgb([2.0_f32, 1.0, 0.5]); 16 * 8];
    image::codecs::hdr::HdrEncoder::new(std::fs::File::create(&path).unwrap())
        .encode(&pixels, 16, 8)
        .unwrap();
    settings.preview.hdri_path = Some(path.clone());
    settings.preview.strength = 1.0;
    scene
        .object_material_mut(id)
        .unwrap()
        .set_emission(Vec3::ZERO);
    renderer.render(&scene, &settings, 4).unwrap();
    let baked = mean_linear(&renderer);
    assert!(
        (baked - mirror * Vec3::new(2.0, 1.0, 0.5))
            .abs()
            .max_element()
            < 0.003,
        "Constant HDR must survive irradiance, GGX and BRDF baking: {baked:?}"
    );
    settings.preview.strength = 2.0;
    renderer.render(&scene, &settings, 4).unwrap();
    assert!((mean_linear(&renderer) - baked * 2.0).abs().max_element() < 0.003);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn preview_layers_keep_a_white_furnace_bounded() {
    use supersolid_core::Material;
    use supersolid_render::Backend;
    // Material Preview approximates coat, fuzz, anisotropy and thin film. In
    // a uniform white world a white material under any of them must neither
    // glow nor go dark: the layering scales the base by what the top keeps.
    let mut renderer = Renderer::with_backend(Backend::Wgpu).unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Plane);
    scene.object_mut(id).unwrap().transform.scale = Vec3::splat(100.0);
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 2.0;
    scene.camera.pitch = 1.0;
    scene.world.color = Vec3::ONE;
    scene.world.strength = 1.0;
    let settings = RenderSettings {
        width: 16,
        height: 16,
        mode: RenderMode::MaterialPreview,
        show_grid: false,
        preview: supersolid_render::PreviewSettings {
            use_scene_world: true,
            ambient_occlusion: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let white = Material {
        base_color: Vec3::ONE,
        specular_roughness: 0.4,
        coat_color: Vec3::ONE,
        coat_darkening: 0.0,
        fuzz_color: Vec3::ONE,
        ..Material::default()
    };
    let cases = [
        ("base", white.clone()),
        (
            "coat",
            Material {
                coat_weight: 1.0,
                coat_roughness: 0.1,
                ..white.clone()
            },
        ),
        (
            "fuzz",
            Material {
                fuzz_weight: 1.0,
                ..white.clone()
            },
        ),
        (
            "anisotropic metal",
            Material {
                base_metalness: 1.0,
                specular_roughness_anisotropy: 0.8,
                ..white.clone()
            },
        ),
        (
            "thin film",
            Material {
                thin_film_weight: 1.0,
                ..white.clone()
            },
        ),
    ];
    let mut revision = 0;
    for (name, material) in cases {
        revision += 1;
        *scene.object_material_mut(id).unwrap() = material;
        renderer.render(&scene, &settings, revision).unwrap();
        let mean = mean_linear(&renderer);
        println!("preview furnace {name:20} {mean:.4}");
        assert!(
            (mean - Vec3::ONE).abs().max_element() < 0.02,
            "{name}: {mean:?}"
        );
    }
    // Coat tint absorbs and a darker coat darkens the base below it.
    *scene.object_material_mut(id).unwrap() = Material {
        coat_weight: 1.0,
        coat_color: Vec3::new(1.0, 0.5, 0.2),
        ..white
    };
    renderer.render(&scene, &settings, revision + 1).unwrap();
    let tinted = mean_linear(&renderer);
    assert!(tinted.x > tinted.y && tinted.y > tinted.z, "{tinted:?}");
}

/// Irradiance at a point below one corner of an a x b Lambertian rectangle
/// at height h, divided by its radiance (pi times the form factor).
fn rectangle_corner(a: f32, b: f32, h: f32) -> f32 {
    let (x, y) = (a / h, b / h);
    let (sx, sy) = ((1.0 + x * x).sqrt(), (1.0 + y * y).sqrt());
    0.5 * (x / sx * (y / sx).atan() + y / sy * (x / sy).atan())
}

#[test]
fn rendered_lights_match_closed_form_irradiance() {
    use std::f32::consts::PI;
    use supersolid_core::{AreaShape, Light, LightKind};
    use supersolid_render::Backend;

    // A Lambertian floor seen through a narrow camera below every emitter:
    // its radiance is albedo * E / pi for the irradiance E at the origin.
    // Lights use Blender units: watts, or W/m^2 for the sun. The WGSL path
    // tracer is the renderer that implements these lights.
    const ALBEDO: f32 = 0.8;
    let mut renderer = Renderer::with_backend(Backend::Wgpu).unwrap();
    let settings = RenderSettings {
        width: 16,
        height: 16,
        mode: RenderMode::Rendered,
        max_samples: 256,
        max_bounces: 1,
        show_grid: false,
        ..Default::default()
    };
    let base = || {
        let mut scene = Scene::empty();
        scene.world.strength = 0.0;
        let id = scene.add(Primitive::Plane);
        scene.object_mut(id).unwrap().transform.scale = Vec3::splat(50.0);
        let material = scene.object_material_mut(id).unwrap();
        material.base_color = Vec3::splat(ALBEDO);
        material.specular_weight = 0.0;
        scene.camera.target = Vec3::ZERO;
        scene.camera.distance = 0.5;
        scene.camera.pitch = 0.6;
        scene.camera.fov_y = 0.02;
        scene
    };
    let with_light = |light: Light| {
        let mut scene = base();
        let id = scene.add_light("Light", light).unwrap();
        scene.object_mut(id).unwrap().transform.translation = Vec3::Y;
        scene
    };
    let side = 0.5_f32;
    let rect_radiance = 50.0 / (PI * side * side);
    let disk_radiance = 50.0 / (PI * 0.25 * PI * side * side);
    let mut emissive = base();
    let id = emissive.add(Primitive::Plane);
    let object = emissive.object_mut(id).unwrap();
    object.transform.translation = Vec3::Y;
    object.transform.scale = Vec3::splat(0.5 * side);
    emissive
        .object_material_mut(id)
        .unwrap()
        .set_emission(Vec3::splat(rect_radiance));
    let rect_irradiance = rect_radiance * 4.0 * rectangle_corner(0.5 * side, 0.5 * side, 1.0);
    let r2 = 0.25 * side * side;
    let point = |kind: LightKind, radius: f32| Light {
        kind,
        energy: 100.0,
        radius,
        ..Default::default()
    };
    let area = |shape: AreaShape| Light {
        kind: LightKind::Area,
        shape,
        energy: 50.0,
        width: side,
        height: side,
        ..Default::default()
    };
    let sun = Light {
        kind: LightKind::Sun,
        energy: 3.0,
        ..Default::default()
    };
    let cases = [
        (
            "point, radius 0",
            with_light(point(LightKind::Point, 0.0)),
            100.0 / (4.0 * PI),
        ),
        (
            "point, radius 0.1",
            with_light(point(LightKind::Point, 0.1)),
            100.0 / (4.0 * PI),
        ),
        (
            "spot, inside the cone",
            with_light(point(LightKind::Spot, 0.05)),
            100.0 / (4.0 * PI),
        ),
        ("sun, 3 W/m^2", with_light(sun), 3.0),
        (
            "rectangle 0.5 x 0.5, 50 W",
            with_light(area(AreaShape::Rectangle)),
            rect_irradiance,
        ),
        (
            "disk 0.5, 50 W",
            with_light(area(AreaShape::Disk)),
            PI * disk_radiance * r2 / (1.0 + r2),
        ),
        (
            "emissive mesh matching the rectangle",
            emissive,
            rect_irradiance,
        ),
    ];
    let mut revision = 0;
    for (name, scene, irradiance) in cases {
        revision += 1;
        for _ in 0..settings.max_samples {
            renderer.render(&scene, &settings, revision).unwrap();
        }
        let mean = mean_linear(&renderer);
        let expected = ALBEDO * irradiance / PI;
        let error = (mean.x / expected - 1.0).abs();
        println!(
            "{name:40} {:.4} expected {expected:.4} error {:.2}%",
            mean.x,
            100.0 * error
        );
        assert!(error < 0.02, "{name}: {mean:?} expected {expected}");
    }

    // An importance-sampled HDRI: radiance 3 above the horizon and 0.25
    // below. The upward floor sees only the sky, so it reflects albedo * 3
    // times the strength.
    let (width, height) = (128_usize, 64_usize);
    let pixels: Vec<_> = (0..width * height)
        .map(|i| {
            let v = if i / width < height / 2 { 3.0 } else { 0.25 };
            image::Rgb([v, v, v])
        })
        .collect();
    let path = std::env::temp_dir().join(format!(
        "supersolid-rendered-sky-{}.hdr",
        std::process::id()
    ));
    image::codecs::hdr::HdrEncoder::new(std::fs::File::create(&path).unwrap())
        .encode(&pixels, width, height)
        .unwrap();
    let mut sky = settings.clone();
    sky.path_tracing.environment = Some(supersolid_render::RenderEnvironment {
        hdri_path: Some(path.clone()),
        strength: 0.5,
        ..Default::default()
    });
    let scene = base();
    for _ in 0..sky.max_samples {
        renderer.render(&scene, &sky, revision + 1).unwrap();
    }
    let mean = mean_linear(&renderer);
    let expected = ALBEDO * 3.0 * 0.5;
    println!(
        "{:40} {:.4} expected {expected:.4}",
        "HDRI sky, strength 0.5", mean.x
    );
    assert!(
        (mean.x / expected - 1.0).abs() < 0.02,
        "{mean:?} expected {expected}"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn preview_scene_lights_match_closed_form_irradiance() {
    use std::f32::consts::PI;
    use supersolid_core::{AreaShape, Light, LightKind};
    use supersolid_render::{Backend, PreviewSettings};

    // Material Preview adds the analytic lights to its image-based lighting
    // when asked to. With a black world, a Lambertian floor below each light
    // shows the same albedo * E / pi as Rendered's direct light.
    const ALBEDO: f32 = 0.8;
    let mut renderer = Renderer::with_backend(Backend::Wgpu).unwrap();
    let mut settings = RenderSettings {
        width: 16,
        height: 16,
        mode: RenderMode::MaterialPreview,
        show_grid: false,
        preview: PreviewSettings {
            use_scene_world: true,
            ambient_occlusion: false,
            scene_lights: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let with_light = |light: Light| {
        let mut scene = Scene::empty();
        scene.world.strength = 0.0;
        let floor = scene.add(Primitive::Plane);
        scene.object_mut(floor).unwrap().transform.scale = Vec3::splat(50.0);
        let material = scene.object_material_mut(floor).unwrap();
        material.base_color = Vec3::splat(ALBEDO);
        material.specular_weight = 0.0;
        scene.camera.target = Vec3::ZERO;
        scene.camera.distance = 0.5;
        scene.camera.pitch = 0.6;
        scene.camera.fov_y = 0.02;
        let id = scene.add_light("Light", light).unwrap();
        scene.object_mut(id).unwrap().transform.translation = Vec3::Y;
        scene
    };
    let side = 0.5_f32;
    let rect_radiance = 50.0 / (PI * side * side);
    let cases = [
        (
            "point, radius 0",
            with_light(Light {
                kind: LightKind::Point,
                energy: 100.0,
                radius: 0.0,
                ..Default::default()
            }),
            100.0 / (4.0 * PI),
        ),
        (
            "sun, 3 W/m^2",
            with_light(Light {
                kind: LightKind::Sun,
                energy: 3.0,
                ..Default::default()
            }),
            3.0,
        ),
        (
            "rectangle 0.5 x 0.5, 50 W",
            with_light(Light {
                kind: LightKind::Area,
                shape: AreaShape::Rectangle,
                energy: 50.0,
                width: side,
                height: side,
                ..Default::default()
            }),
            rect_radiance * 4.0 * rectangle_corner(0.5 * side, 0.5 * side, 1.0),
        ),
    ];
    let mut revision = 0;
    for (name, scene, irradiance) in &cases {
        revision += 1;
        renderer.render(scene, &settings, revision).unwrap();
        let mean = mean_linear(&renderer);
        let expected = ALBEDO * irradiance / PI;
        let error = (mean.x / expected - 1.0).abs();
        println!(
            "{name:40} {:.4} expected {expected:.4} error {:.2}%",
            mean.x,
            100.0 * error
        );
        assert!(error < 0.03, "{name}: {mean:?} expected {expected}");
    }
    // Without the flag the preview keeps to its image-based lighting.
    settings.preview.scene_lights = false;
    renderer
        .render(&cases[0].1, &settings, revision + 1)
        .unwrap();
    assert!(mean_linear(&renderer).max_element() < 1e-4);
}

#[test]
fn point_and_spot_lights_in_fog_match_single_scattering() {
    use std::f32::consts::PI;
    use supersolid_core::{Light, LightKind};
    use supersolid_render::{Backend, PathTracingSettings};

    // A camera ray along -z through the 2 m fog cube centred on the origin
    // passes 0.5 m below a light inside it. With two bounces (in through the
    // cube, then one scattering) its radiance is the single-scattering
    // integral of sigma_s / (4 pi) * I / d^2 * exp(-sigma_t (t + d)) over
    // the 2 m inside, divided by IOR^2 as the radiance leaves through the
    // cube's surface (Cycles leaves that factor out of its BTDF, which only
    // shows with lights inside). Scattering differs per channel and the fog
    // absorbs, which exercises spectral free flights, equi-angular sampling,
    // its MIS with phase sampling and the medium's transmittance on shadow
    // rays. A spot pointing down lights only the middle of the ray, where
    // equi-angular sampling is restricted to its cone.
    const POWER: f32 = 100.0;
    const IOR: f32 = 1.01;
    let scatter = Vec3::new(0.6, 0.3, 0.1);
    let sigma_a = -0.8_f32.ln();
    let mut renderer = Renderer::with_backend(Backend::Wgpu).unwrap();
    let settings = RenderSettings {
        width: 8,
        height: 8,
        mode: RenderMode::Rendered,
        max_samples: 256,
        max_bounces: 2,
        show_grid: false,
        path_tracing: PathTracingSettings {
            environment: None,
            indirect_clamp: 0.0,
            noise_threshold: 0.0,
        },
        ..Default::default()
    };
    // Spot: 90 degrees wide with a 0.2 blend, as lights.rs attenuates it.
    let spot_angle = 0.5 * PI;
    let spot_blend = 0.2;
    let cos_half = (0.5 * spot_angle).cos();
    let spot_scale = 1.0 / ((1.0 - cos_half) * spot_blend);
    let expected_for = |spot: bool| {
        let mut sum = Vec3::ZERO;
        let steps = 2000;
        for i in 0..steps {
            let t = 2.0 * (i as f32 + 0.5) / steps as f32;
            let d2 = (1.0 - t) * (1.0 - t) + 0.25;
            let sigma_t = scatter + Vec3::splat(sigma_a);
            let tr = (-sigma_t * (t + d2.sqrt())).exp();
            let mut falloff = 1.0;
            if spot {
                let x = ((0.5 / d2.sqrt() - cos_half) * spot_scale).clamp(0.0, 1.0);
                falloff = x * x * (3.0 - 2.0 * x);
            }
            sum += scatter / (4.0 * PI) * POWER * falloff / (4.0 * PI * d2)
                * tr
                * (2.0 / steps as f32);
        }
        sum / (IOR * IOR)
    };
    for (revision, (name, kind, radius)) in [
        ("point, radius 0", LightKind::Point, 0.0),
        ("point, radius 0.02", LightKind::Point, 0.02),
        ("spot, radius 0", LightKind::Spot, 0.0),
    ]
    .into_iter()
    .enumerate()
    {
        let expected = expected_for(kind == LightKind::Spot);
        let mut scene = Scene::empty();
        scene.world.strength = 0.0;
        let id = scene.add(Primitive::Cube);
        let material = scene.object_material_mut(id).unwrap();
        material.transmission_weight = 1.0;
        material.specular_roughness = 0.0;
        material.specular_ior = IOR;
        material.transmission_color = Vec3::splat(0.8);
        material.transmission_depth = 1.0;
        material.transmission_scatter = scatter;
        let light = scene
            .add_light(
                "Light",
                Light {
                    kind,
                    energy: POWER,
                    radius,
                    spot_angle,
                    spot_blend,
                    ..Default::default()
                },
            )
            .unwrap();
        scene.object_mut(light).unwrap().transform.translation = Vec3::new(0.0, 0.5, 0.0);
        scene.camera.target = Vec3::ZERO;
        scene.camera.distance = 4.0;
        scene.camera.pitch = 0.0;
        scene.camera.yaw = 0.0;
        scene.camera.fov_y = 0.01;
        for _ in 0..settings.max_samples {
            renderer
                .render(&scene, &settings, revision as u64 + 1)
                .unwrap();
        }
        let mean = mean_linear(&renderer);
        let error = (mean / expected - Vec3::ONE).abs().max_element();
        println!(
            "{name:24} {mean:.4} expected {expected:.4} error {:.2}%",
            100.0 * error
        );
        assert!(error < 0.02, "{name}: {mean} expected {expected}");
    }
}

#[test]
fn a_sphere_light_seen_through_fog_has_no_dark_centre_under_the_clamp() {
    use supersolid_core::{Light, LightKind};
    use supersolid_render::{Backend, PathTracingSettings};

    // The camera looks through fog at the middle 8 cm of a 0.3 m spot light
    // pointing down, from the side as S04 sees its lamp, so the cone hides
    // the light's surface and only the fog shows it. The fog inside the
    // sphere lights every pixel alike (the chord is 0.4% shorter at the
    // corners), so the middle must not be darker. Equi-angular distances
    // gathered at the light's centre once put nearly every sample there for
    // the middle pixels, and the indirect clamp then cut their
    // in-scattering by 29% here (7% on S04's lamp).
    let mut renderer = Renderer::with_backend(Backend::Wgpu).unwrap();
    let size = 16;
    let settings = RenderSettings {
        width: size,
        height: size,
        mode: RenderMode::Rendered,
        max_samples: 1024,
        max_bounces: 2,
        show_grid: false,
        path_tracing: PathTracingSettings {
            environment: None,
            indirect_clamp: 10.0,
            noise_threshold: 0.0,
        },
        ..Default::default()
    };
    let mut scene = Scene::empty();
    scene.world.strength = 0.0;
    let id = scene.add(Primitive::Cube);
    let material = scene.object_material_mut(id).unwrap();
    material.transmission_weight = 1.0;
    material.specular_roughness = 0.0;
    material.specular_ior = 1.01;
    material.transmission_color = Vec3::splat(0.95);
    material.transmission_depth = 1.0;
    material.transmission_scatter = Vec3::splat(0.25);
    scene
        .add_light(
            "Lamp",
            Light {
                kind: LightKind::Spot,
                energy: 4000.0,
                radius: 0.3,
                spot_angle: 0.698,
                spot_blend: 0.2,
                ..Default::default()
            },
        )
        .unwrap();
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 4.0;
    scene.camera.pitch = 0.0;
    scene.camera.yaw = 0.0;
    scene.camera.fov_y = 0.02;
    for _ in 0..settings.max_samples {
        renderer.render(&scene, &settings, 1).unwrap();
    }
    let pixels = renderer.read_linear_pixels().unwrap();
    assert!(pixels.iter().flatten().all(|v| v.is_finite()));
    let grey =
        |x: u32, y: u32| Vec3::from_slice(&pixels[(y * size + x) as usize]).element_sum() / 3.0;
    let half = size / 2;
    let middle = (half - 1..=half)
        .flat_map(|y| (half - 1..=half).map(move |x| (x, y)))
        .map(|(x, y)| grey(x, y))
        .sum::<f32>()
        / 4.0;
    let border = (0..size)
        .flat_map(|y| (0..size).map(move |x| (x, y)))
        .filter(|&(x, y)| x == 0 || y == 0 || x == size - 1 || y == size - 1)
        .map(|(x, y)| grey(x, y))
        .collect::<Vec<_>>();
    let border = border.iter().sum::<f32>() / border.len() as f32;
    println!(
        "middle {middle:.4} border {border:.4} ratio {:.4}",
        middle / border
    );
    assert!(
        (0.97..1.05).contains(&(middle / border)),
        "middle {middle} against border {border}"
    );
}
