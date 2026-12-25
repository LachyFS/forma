use glam::Vec3;
use supersolid_core::{Primitive, Scene};
use supersolid_render::{DenoiseQuality, RenderMode, RenderSettings, Renderer};

#[test]
fn path_guides_match_surface_colors_normals_and_reset_with_the_film() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Plane);
    scene.object_mut(id).unwrap().transform.scale = Vec3::splat(100.0);
    scene.object_material_mut(id).unwrap().base_color = Vec3::new(0.2, 0.4, 0.8);
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 2.0;
    scene.camera.pitch = 1.3;
    let mut settings = RenderSettings {
        mode: RenderMode::Rendered,
        width: 32,
        height: 24,
        max_samples: 8,
        ..Default::default()
    };
    for _ in 0..8 {
        renderer.render(&scene, &settings, 1).unwrap();
    }
    let input = renderer.read_denoise_input().unwrap();
    assert_eq!((input.width, input.height, input.samples), (32, 24, 8));
    assert_eq!(input.color, renderer.read_linear_pixels().unwrap());
    for (albedo, normal) in input.albedo.iter().zip(&input.normal) {
        assert!((Vec3::from_slice(albedo) - Vec3::new(0.2, 0.4, 0.8)).length() < 1e-5);
        assert!((Vec3::from_slice(normal) - Vec3::Y).length() < 1e-5);
    }
    // These are presentation preferences: compare toggles at the cap for an exact film.
    settings.denoise.viewport = false;
    settings.denoise.quality = DenoiseQuality::High;
    settings.denoise.start_sample = 32;
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 8);
    assert_eq!(renderer.read_denoise_input().unwrap().color, input.color);
    settings.max_samples = 9;
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 9);
    scene.object_material_mut(id).unwrap().base_color = Vec3::new(0.8, 0.1, 0.3);
    assert_eq!(renderer.render(&scene, &settings, 2).unwrap().samples, 1);
    let changed = renderer.read_denoise_input().unwrap();
    assert!((Vec3::from_slice(&changed.albedo[0]) - Vec3::new(0.8, 0.1, 0.3)).length() < 1e-5);
    settings.mode = RenderMode::Solid;
    renderer.render(&scene, &settings, 2).unwrap();
    assert!(renderer.read_denoise_input().is_err());
    settings.mode = RenderMode::Rendered;
    settings.width = 48;
    renderer.render(&scene, &settings, 2).unwrap();
    let resized = renderer.read_denoise_input().unwrap();
    assert_eq!(resized.normal.len(), 48 * 24);
    assert_eq!(resized.samples, 1);
}

#[test]
fn guides_follow_textures_custom_shaders_and_glass() {
    use std::sync::Arc;
    use supersolid_core::{Material, ShaderKind, TextureImage, TextureSlot};
    use supersolid_render::Backend;

    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Plane);
    scene.object_mut(id).unwrap().transform.scale = Vec3::splat(100.0);
    scene.camera.target = Vec3::ZERO;
    scene.camera.distance = 2.0;
    scene.camera.pitch = 1.3;
    let settings = RenderSettings {
        mode: RenderMode::Rendered,
        width: 24,
        height: 24,
        max_samples: 1,
        ..Default::default()
    };
    let mut renderer = Renderer::new().unwrap();
    let material = scene.object_material_mut(id).unwrap();
    material.base_color = Vec3::ONE;
    material.textures[TextureSlot::BaseColor as usize] = Some(Arc::new(TextureImage {
        name: "guide-red.png".into(),
        width: 1,
        height: 1,
        rgba: vec![255, 0, 0, 255],
    }));
    renderer.render(&scene, &settings, 1).unwrap();
    let textured = renderer.read_denoise_input().unwrap();
    assert!(
        textured
            .albedo
            .iter()
            .all(|p| (Vec3::from_slice(p) - Vec3::X).length() < 1e-5)
    );
    let material = scene.object_material_mut(id).unwrap();
    material.shader = ShaderKind::Custom;
    material.custom_language = Backend::from_env().unwrap().shader_language();
    material.custom_code = if material.custom_language == supersolid_core::ShaderLanguage::Metal {
        "surface.color = float3(0.1, 0.8, 0.2); surface.normal = normalize(float3(0.2, 1.0, 0.0));"
    } else {
        "surface.color = vec3(0.1, 0.8, 0.2); surface.normal = normalize(vec3(0.2, 1.0, 0.0));"
    }
    .into();
    let frame = renderer.render(&scene, &settings, 2).unwrap();
    assert!(frame.shader_error.is_none(), "{:?}", frame.shader_error);
    let custom = renderer.read_denoise_input().unwrap();
    assert!(
        custom
            .albedo
            .iter()
            .all(|p| (Vec3::from_slice(p) - Vec3::new(0.1, 0.8, 0.2)).length() < 1e-5)
    );
    assert!(
        custom
            .normal
            .iter()
            .all(|p| (Vec3::from_slice(p) - Vec3::new(0.2, 1.0, 0.0).normalize()).length() < 1e-5)
    );
    scene.object_material_mut(id).unwrap().custom_code = "invalid shader code".into();
    let frame = renderer.render(&scene, &settings, 3).unwrap();
    assert!(frame.shader_error.is_some());
    assert_eq!(
        renderer.read_denoise_input().unwrap().shader_error,
        frame.shader_error
    );
    *scene.object_material_mut(id).unwrap() = Material::glass();
    scene.object_material_mut(id).unwrap().base_color = Vec3::new(0.1, 0.8, 0.2);
    renderer.render(&scene, &settings, 4).unwrap();
    let glass = renderer.read_denoise_input().unwrap();
    assert!(
        glass
            .albedo
            .iter()
            .all(|p| (Vec3::from_slice(p) - Vec3::ONE).length() < 1e-5)
    );
}

/// Root-mean-square difference of two RGBA8 displays, alpha ignored.
fn display_error(a: &[u8], b: &[u8]) -> f64 {
    let (a, _) = a.as_chunks::<4>();
    let (b, _) = b.as_chunks::<4>();
    let sum: f64 = a
        .iter()
        .zip(b)
        .flat_map(|(a, b)| (0..3).map(move |c| (f64::from(a[c]) - f64::from(b[c])).powi(2)))
        .sum();
    (sum / (a.len() * 3) as f64).sqrt()
}

/// Mean absolute Laplacian of an RGBA8 display: its high-frequency energy.
fn roughness(rgba: &[u8], width: usize, height: usize) -> f64 {
    let at = |x: usize, y: usize, c: usize| f64::from(rgba[(y * width + x) * 4 + c]);
    let mut sum = 0.0;
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            for c in 0..3 {
                sum += (4.0 * at(x, y, c)
                    - at(x - 1, y, c)
                    - at(x + 1, y, c)
                    - at(x, y - 1, c)
                    - at(x, y + 1, c))
                .abs();
            }
        }
    }
    sum / ((width - 2) * (height - 2) * 3) as f64
}

/// The fast GPU denoiser brings a few-sample display much closer to a
/// converged one, leaves the film itself untouched and reports its time.
#[test]
fn gpu_denoiser_smooths_the_display_and_never_the_film() {
    use supersolid_render::Backend;
    if Backend::from_env().unwrap() == Backend::NativeMetal {
        return; // The fast denoiser runs on the wgpu backends.
    }
    let mut scene = Scene::default();
    scene.world.strength = 1.0;
    let settings = |samples, gpu_denoise| RenderSettings {
        mode: RenderMode::Rendered,
        width: 96,
        height: 64,
        max_samples: samples,
        gpu_denoise,
        ..Default::default()
    };
    let render = |samples, gpu_denoise| {
        let mut renderer = Renderer::new().unwrap();
        let mut frame = None;
        while frame
            .as_ref()
            .is_none_or(|f: &supersolid_render::Frame| f.samples < samples)
        {
            frame = Some(
                renderer
                    .render_samples(&scene, &settings(samples, gpu_denoise), 1, samples)
                    .unwrap(),
            );
        }
        let frame = frame.unwrap();
        (frame.clone(), renderer.read_linear_pixels().unwrap())
    };
    let (noisy, noisy_film) = render(4, false);
    let (denoised, denoised_film) = render(4, true);
    let (reference, _) = render(512, false);
    assert_eq!(noisy_film, denoised_film, "the denoiser changed the film");
    let reference = reference.rgba().unwrap();
    let before = display_error(noisy.rgba().unwrap(), reference);
    let after = display_error(denoised.rgba().unwrap(), reference);
    println!(
        "4 spp display RMS error vs 512 spp: {before:.2} raw, {after:.2} denoised; denoiser {:?} ms",
        denoised.gpu_denoise_ms()
    );
    // Edges and fine detail keep some error at 4 samples; the noise itself
    // is the high-frequency energy beyond the reference's.
    let excess = |frame: &supersolid_render::Frame| {
        roughness(frame.rgba().unwrap(), 96, 64) - roughness(reference, 96, 64)
    };
    println!(
        "Excess high-frequency energy: {:.2} raw, {:.2} denoised",
        excess(&noisy),
        excess(&denoised)
    );
    assert!(after < before * 0.85, "{after} is not below {before}");
    assert!(excess(&denoised) < 0.35 * excess(&noisy));
    assert!(noisy.gpu_denoise_ms().is_none());
}

/// What the fast denoiser costs per displayed frame at 1280x720, next to
/// the sample it follows. Run with `--ignored --nocapture`.
#[test]
#[ignore = "timing measurement"]
fn gpu_denoiser_cost_per_frame() {
    use supersolid_render::Backend;
    if Backend::from_env().unwrap() == Backend::NativeMetal {
        return;
    }
    let mut scene = Scene::default();
    scene.world.strength = 1.0;
    let settings = RenderSettings {
        mode: RenderMode::Rendered,
        width: 1280,
        height: 720,
        max_samples: 64,
        gpu_denoise: true,
        ..Default::default()
    };
    let mut renderer = Renderer::new().unwrap();
    let mut denoise = Vec::new();
    let mut sample = Vec::new();
    for _ in 0..40 {
        let frame = renderer.render(&scene, &settings, 1).unwrap();
        denoise.extend(frame.gpu_denoise_ms());
        sample.extend(frame.gpu_ms);
    }
    let median = |values: &mut Vec<f64>| {
        values.sort_by(f64::total_cmp);
        values.get(values.len() / 2).copied()
    };
    println!(
        "1280x720: denoiser {:?} ms per frame, sample {:?} ms (medians of {} frames)",
        median(&mut denoise),
        median(&mut sample),
        denoise.len()
    );
    assert!(
        !denoise.is_empty()
            || renderer
                .render(&scene, &settings, 1)
                .unwrap()
                .gpu_ms
                .is_none()
    );
}
