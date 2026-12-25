use std::sync::atomic::{AtomicUsize, Ordering};

use glam::{Vec2, Vec3};
use supersolid_core::{Primitive, Scene};
use supersolid_render::{RenderMode, RenderSettings, Renderer};

fn surface_bytes(frame: &supersolid_render::Frame) -> Vec<u8> {
    if let Some(rgba) = frame.rgba() {
        return rgba.to_vec();
    }
    #[cfg(target_os = "macos")]
    {
        use core_video::pixel_buffer::kCVPixelBufferLock_ReadOnly;
        let surface = frame.native_surface().unwrap();
        assert_eq!(surface.lock_base_address(kCVPixelBufferLock_ReadOnly), 0);
        let mut bytes = Vec::new();
        for plane in 0..2 {
            let stride = surface.get_bytes_per_row_of_plane(plane);
            let width = surface.get_width_of_plane(plane) * if plane == 0 { 1 } else { 2 };
            let height = surface.get_height_of_plane(plane);
            // SAFETY: completed Frame, read-only CoreVideo lock, plane-sized slice.
            let source = unsafe {
                std::slice::from_raw_parts(
                    surface.get_base_address_of_plane(plane).cast::<u8>(),
                    stride * height,
                )
            };
            for row in source.chunks_exact(stride) {
                bytes.extend_from_slice(&row[..width]);
            }
        }
        assert_eq!(surface.unlock_base_address(kCVPixelBufferLock_ReadOnly), 0);
        bytes
    }
    #[cfg(not(target_os = "macos"))]
    unreachable!("Portable frames contain RGBA pixels")
}

fn pixels(renderer: &mut Renderer) -> Vec<u8> {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let file = std::env::temp_dir().join(format!(
        "supersolid-render-test-{}-{}.png",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    renderer.export_png(&file).unwrap();
    let pixels = image::open(&file).unwrap().into_rgb8().into_raw();
    std::fs::remove_file(file).unwrap();
    pixels
}

#[test]
fn progressive_film_caps_resumes_and_invalidates() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    let mut settings = RenderSettings {
        width: 64,
        height: 48,
        mode: RenderMode::Rendered,
        max_samples: 2,
        ..Default::default()
    };
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 1);
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 2);
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 2);
    settings.max_samples = 3;
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 3);
    settings.selected = scene.objects.first().map(|object| object.id);
    settings.show_grid = !settings.show_grid;
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 3);
    scene.camera.orbit(Vec2::new(0.1, 0.0));
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 1);
    settings.exposure = 1.0;
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 1);
    assert_eq!(renderer.render(&scene, &settings, 2).unwrap().samples, 1);
}

#[test]
fn rendered_world_has_no_fabricated_light_or_viewport_grid() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    scene.world.color = Vec3::ZERO;
    scene.world.strength = 0.0;
    scene.add(Primitive::Sphere);
    let settings = RenderSettings {
        width: 48,
        height: 48,
        mode: RenderMode::Rendered,
        max_samples: 1,
        show_grid: true,
        ..Default::default()
    };
    renderer.render(&scene, &settings, 1).unwrap();
    assert!(
        pixels(&mut renderer).iter().all(|value| *value == 0),
        "A black world without emitters must stay black, including the grid"
    );
    scene.world.color = Vec3::ONE;
    scene.world.strength = 1.0;
    renderer.render(&scene, &settings, 1).unwrap();
    assert!(
        pixels(&mut renderer).iter().any(|value| *value > 128),
        "World radiance must reach the film"
    );
}

#[test]
fn viewport_modes_are_distinct_and_preview_is_independent_of_scene_world() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    let mut settings = RenderSettings {
        width: 64,
        height: 48,
        max_samples: 1,
        ..Default::default()
    };
    settings.mode = RenderMode::Wireframe;
    renderer.render(&scene, &settings, 1).unwrap();
    let wire = pixels(&mut renderer);
    settings.mode = RenderMode::Solid;
    renderer.render(&scene, &settings, 1).unwrap();
    let solid = pixels(&mut renderer);
    assert_ne!(wire, solid);
    settings.mode = RenderMode::MaterialPreview;
    renderer.render(&scene, &settings, 1).unwrap();
    let preview = pixels(&mut renderer);
    assert_ne!(solid, preview);
    scene.world.strength = 0.0;
    scene.world.color = Vec3::ZERO;
    renderer.render(&scene, &settings, 1).unwrap();
    assert_eq!(preview, pixels(&mut renderer));
}

#[test]
fn published_surface_survives_new_frames_and_worker_handoff() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    let settings = RenderSettings {
        width: 33,
        height: 25,
        mode: RenderMode::Rendered,
        max_samples: 1,
        ..Default::default()
    };
    let retained = renderer.render(&scene, &settings, 1).unwrap();
    assert_eq!(retained.width(), 34);
    assert_eq!(retained.height(), 26);
    let original = surface_bytes(&retained);
    for index in 0..8 {
        scene.world.color = Vec3::splat(index as f32 * 0.1);
        renderer.render(&scene, &settings, 1).unwrap();
    }
    let handed_off = std::thread::spawn(move || surface_bytes(&retained))
        .join()
        .unwrap();
    assert_eq!(
        original, handed_off,
        "A published surface must remain immutable while retained by another thread"
    );
}

#[test]
fn invalid_requests_leave_the_last_frame_exportable() {
    let mut renderer = Renderer::new().unwrap();
    let scene = Scene::default();
    let mut settings = RenderSettings {
        width: 32,
        height: 24,
        ..Default::default()
    };
    renderer.render(&scene, &settings, 1).unwrap();
    let valid = pixels(&mut renderer);
    for dimensions in [(0, 24), (32, 0), (8193, 24), (32, u32::MAX)] {
        settings.width = dimensions.0;
        settings.height = dimensions.1;
        assert!(renderer.render(&scene, &settings, 1).is_err());
        assert_eq!(pixels(&mut renderer), valid);
    }
    settings.width = 32;
    settings.height = 24;
    settings.exposure = f32::NAN;
    assert!(renderer.render(&scene, &settings, 1).is_err());
    assert_eq!(pixels(&mut renderer), valid);
}

#[test]
fn portable_frames_survive_resize_and_renderer_destruction() {
    let mut renderer = Renderer::with_backend(supersolid_render::Backend::Wgpu).unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    let mut settings = RenderSettings {
        width: 17,
        height: 9,
        mode: RenderMode::Rendered,
        max_samples: 0,
        ..Default::default()
    };
    let frame = renderer.render(&scene, &settings, 1).unwrap();
    assert_eq!((frame.width(), frame.height()), (18, 10));
    assert_eq!(frame.samples, 1);
    assert_eq!(frame.rgba().unwrap().len(), 18 * 10 * 4);
    assert!(
        frame
            .rgba()
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[3] == 255)
    );
    assert!(frame.same_surface(&renderer.render(&scene, &settings, 1).unwrap()));
    let expected = frame.rgba().unwrap().to_vec();
    settings.width = 64;
    settings.height = 48;
    renderer.render(&scene, &settings, 1).unwrap();
    drop(renderer);
    assert_eq!(
        std::thread::spawn(move || frame.rgba().unwrap().to_vec())
            .join()
            .unwrap(),
        expected
    );
}

/// The outline is a display overlay: it reaches Rendered mode and the denoised
/// image without entering the film, and redrawing it costs no path traced sample.
#[test]
fn selection_outline_overlays_a_rendered_film_without_disturbing_it() {
    let mut renderer = Renderer::new().unwrap();
    let scene = Scene::default();
    let mut settings = RenderSettings {
        width: 64,
        height: 48,
        mode: RenderMode::Rendered,
        max_samples: 2,
        ..Default::default()
    };
    for samples in 1..=2 {
        assert_eq!(
            renderer.render(&scene, &settings, 1).unwrap().samples,
            samples
        );
    }
    let plain = pixels(&mut renderer);
    let film = renderer.read_linear_pixels().unwrap();
    assert!(renderer.read_denoise_input().unwrap().selection.is_empty());

    settings.selected = scene.objects.first().map(|object| object.id);
    let outlined = renderer.render(&scene, &settings, 1).unwrap();
    assert_eq!(
        outlined.samples, 2,
        "Redrawing the overlay must not add a sample"
    );
    assert_ne!(
        plain,
        pixels(&mut renderer),
        "Rendered mode must show the outline"
    );
    assert_eq!(film, renderer.read_linear_pixels().unwrap());
    let coverage = renderer.read_denoise_input().unwrap().selection;
    assert!(
        coverage.iter().any(|value| *value > 0.5),
        "Denoising has to composite the same overlay back"
    );
    assert!(coverage.iter().all(|value| (0.0..=1.0).contains(value)));

    settings.selected = None;
    assert_eq!(renderer.render(&scene, &settings, 1).unwrap().samples, 2);
    assert_eq!(
        plain,
        pixels(&mut renderer),
        "Deselecting must restore the film"
    );
    assert!(renderer.read_denoise_input().unwrap().selection.is_empty());
}

/// Every viewport mode draws a selection band wider than a single pixel.
#[test]
fn selection_outline_is_several_pixels_wide_in_every_mode() {
    let mut renderer = Renderer::new().unwrap();
    let scene = Scene::default();
    let mut settings = RenderSettings {
        width: 240,
        height: 180,
        max_samples: 1,
        show_grid: false,
        selected: scene.objects.first().map(|object| object.id),
        ..Default::default()
    };
    for mode in [
        RenderMode::Wireframe,
        RenderMode::Solid,
        RenderMode::MaterialPreview,
        RenderMode::Rendered,
    ] {
        settings.mode = mode;
        renderer.render(&scene, &settings, 1).unwrap();
        let image = pixels(&mut renderer);
        let outline = |x: usize, y: usize| {
            let pixel = &image[(y * settings.width as usize + x) * 3..][..3];
            // The tone mapped outline is a light blue no surface in the default
            // scene reaches: far more blue than red, and bright.
            pixel[2] > 180 && pixel[2] as i32 - pixel[0] as i32 > 100
        };
        let widest = (0..settings.width as usize)
            .map(|x| {
                let mut run = 0;
                let mut widest = 0;
                for y in 0..settings.height as usize {
                    run = if outline(x, y) { run + 1 } else { 0 };
                    widest = widest.max(run);
                }
                widest
            })
            .max()
            .unwrap();
        assert!(widest >= 2, "{mode:?} outline is only {widest} pixels wide");
    }
}

#[test]
fn rendered_outline_is_stable_across_samples_and_normal_guides_keep_their_weights() {
    let mut renderer = Renderer::new().unwrap();
    let scene = Scene::default();
    let settings = RenderSettings {
        width: 64,
        height: 48,
        mode: RenderMode::Rendered,
        max_samples: 3,
        selected: scene.objects.first().map(|object| object.id),
        ..Default::default()
    };
    renderer.render(&scene, &settings, 1).unwrap();
    let coverage = renderer.read_denoise_input().unwrap().selection;
    for _ in 0..2 {
        renderer.render(&scene, &settings, 1).unwrap();
        let input = renderer.read_denoise_input().unwrap();
        assert_eq!(
            coverage, input.selection,
            "Outline must not jitter between samples"
        );
        assert!(
            input
                .normal
                .iter()
                .all(|normal| normal[..3].iter().all(|v| (-1.0..=1.0).contains(v)))
        );
    }
    let mut unselected = settings.clone();
    unselected.selected = None;
    let mut reference = Renderer::new().unwrap();
    for _ in 0..3 {
        reference.render(&scene, &unselected, 1).unwrap();
    }
    assert_eq!(
        renderer.read_denoise_input().unwrap().normal,
        reference.read_denoise_input().unwrap().normal
    );
}

/// Occluders must neither cut the selection outline nor add their own contours.
#[test]
fn selection_outline_ignores_occluders_in_every_mode() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::empty();
    let selected = scene.add(Primitive::Cube);
    scene.object_mut(selected).unwrap().transform.scale.z = 0.25;
    let occluder = scene.add(Primitive::Cube);
    scene.object_mut(occluder).unwrap().transform.translation = Vec3::new(0.3, 0.0, 1.0);
    scene.camera.target = Vec3::ZERO;
    scene.camera.yaw = 0.0;
    scene.camera.pitch = 0.0;
    scene.camera.distance = 6.0;
    scene.camera.orthographic = true;
    let mut settings = RenderSettings {
        width: 128,
        height: 96,
        max_samples: 1,
        show_grid: false,
        selected: Some(selected),
        ..Default::default()
    };
    let outline = |renderer: &mut Renderer| -> Vec<bool> {
        pixels(renderer)
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| p[2] > 180 && p[2] as i32 - p[0] as i32 > 100)
            .collect()
    };
    let mut revision = 0;
    for mode in [
        RenderMode::Wireframe,
        RenderMode::Solid,
        RenderMode::MaterialPreview,
        RenderMode::Rendered,
    ] {
        settings.mode = mode;
        scene.object_mut(occluder).unwrap().visible = false;
        revision += 1;
        renderer.render(&scene, &settings, revision).unwrap();
        let expected = outline(&mut renderer);
        assert!(expected.iter().filter(|&&covered| covered).count() > 100);
        for (label, scale) in [
            ("partly covered", Vec3::new(0.45, 1.4, 0.2)),
            ("fully covered", Vec3::new(1.6, 1.4, 0.2)),
        ] {
            let object = scene.object_mut(occluder).unwrap();
            object.visible = true;
            object.transform.scale = scale;
            revision += 1;
            renderer.render(&scene, &settings, revision).unwrap();
            let actual = outline(&mut renderer);
            let changed = expected.iter().zip(&actual).filter(|(a, b)| a != b).count();
            assert_eq!(changed, 0, "{mode:?}: {label} outline changed");
        }
    }
}

#[test]
fn occluded_selection_preserves_holes_and_respects_object_visibility() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::empty();
    // A hidden object before the selection exercises non-compacted object IDs.
    let hidden = scene.add(Primitive::Cube);
    scene.object_mut(hidden).unwrap().visible = false;
    let selected = scene.add(Primitive::Torus);
    scene.object_mut(selected).unwrap().transform.rotation.x = std::f32::consts::FRAC_PI_2;
    let occluder = scene.add(Primitive::Cube);
    let object = scene.object_mut(occluder).unwrap();
    object.transform.translation.z = 1.0;
    object.transform.scale = Vec3::new(2.0, 2.0, 0.2);
    scene.camera.target = Vec3::ZERO;
    scene.camera.yaw = 0.0;
    scene.camera.pitch = 0.0;
    scene.camera.distance = 6.0;
    let settings = RenderSettings {
        width: 128,
        height: 96,
        mode: RenderMode::Rendered,
        max_samples: 1,
        show_grid: false,
        selected: Some(selected),
        ..Default::default()
    };
    let mut revision = 0;
    for orthographic in [false, true] {
        scene.camera.orthographic = orthographic;
        scene.object_mut(selected).unwrap().visible = true;
        scene.object_mut(occluder).unwrap().visible = false;
        revision += 1;
        renderer.render(&scene, &settings, revision).unwrap();
        let expected = renderer.read_denoise_input().unwrap().selection;
        assert!(expected.iter().any(|&coverage| coverage > 0.5));
        let row = &expected[(48 * 128)..(49 * 128)];
        assert_eq!(row[64], 0.0, "The torus hole must remain empty");
        // Rising edges into the band; the soft halo inside it stays below.
        let bands = row
            .windows(2)
            .filter(|pair| pair[0] < 0.5 && pair[1] > 0.5)
            .count();
        assert_eq!(bands, 4, "Both the outer silhouette and hole need outlines");

        scene.object_mut(occluder).unwrap().visible = true;
        revision += 1;
        renderer.render(&scene, &settings, revision).unwrap();
        assert_eq!(renderer.read_denoise_input().unwrap().selection, expected);

        scene.object_mut(selected).unwrap().visible = false;
        revision += 1;
        renderer.render(&scene, &settings, revision).unwrap();
        assert!(renderer.read_denoise_input().unwrap().selection.is_empty());
    }
}

/// Adaptive sampling stops a film once its noise is under the threshold: a
/// looser threshold stops sooner, and a restarted film starts unconverged.
#[test]
fn adaptive_sampling_converges_sooner_at_looser_thresholds() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::default();
    scene.objects.clear();
    scene.add(Primitive::Sphere);
    scene.world.color = Vec3::ONE;
    scene.world.strength = 1.0;
    let mut stops = Vec::new();
    for (revision, threshold) in [(1, 0.08), (2, 0.02)] {
        let mut settings = RenderSettings {
            width: 32,
            height: 32,
            mode: RenderMode::Rendered,
            max_samples: 4096,
            max_bounces: 4,
            show_grid: false,
            ..Default::default()
        };
        settings.path_tracing.noise_threshold = threshold;
        let samples = loop {
            let frame = renderer.render(&scene, &settings, revision).unwrap();
            if frame.converged || frame.samples >= settings.max_samples {
                break frame.samples;
            }
        };
        assert!(samples < 4096, "threshold {threshold} never converged");
        stops.push(samples);
    }
    assert!(stops[0] < stops[1], "{stops:?}");
    // Without a threshold the film never reports convergence.
    let settings = RenderSettings {
        width: 32,
        height: 32,
        mode: RenderMode::Rendered,
        max_samples: 64,
        show_grid: false,
        ..Default::default()
    };
    for _ in 0..64 {
        assert!(!renderer.render(&scene, &settings, 3).unwrap().converged);
    }
}

/// Every traversal finds the reference binary BVH's closest hits, so the
/// film does not depend on it: the wide BVH matches exactly, hardware ray
/// queries up to their intersection rounding.
#[test]
fn every_traversal_renders_the_reference_film() {
    use supersolid_render::{Backend, Traversal};
    if Backend::from_env().unwrap() == Backend::NativeMetal {
        return; // Native Metal keeps its own traversal.
    }
    let mut scene = Scene::default();
    scene.world.strength = 1.0;
    // Instances that overlap and nest, so traversal order matters.
    for (index, primitive) in [
        Primitive::Sphere,
        Primitive::Torus,
        Primitive::Cylinder,
        Primitive::Plane,
    ]
    .into_iter()
    .enumerate()
    {
        let id = scene.add(primitive);
        let object = scene.object_mut(id).unwrap();
        object.transform.translation = Vec3::new(index as f32 * 0.7 - 1.0, 0.2, 0.3);
        object.transform.scale = Vec3::splat(0.6 + 0.2 * index as f32);
    }
    let settings = RenderSettings {
        width: 96,
        height: 64,
        mode: RenderMode::Rendered,
        max_samples: 4,
        ..Default::default()
    };
    let film = |traversal| {
        let mut renderer = match Renderer::with_traversal(Backend::Wgpu, traversal) {
            Ok(renderer) => renderer,
            Err(error) if traversal == Traversal::Hardware => {
                println!("Skipping hardware traversal: {error:#}");
                return None;
            }
            Err(error) => panic!("{error:#}"),
        };
        while renderer.render(&scene, &settings, 1).unwrap().samples < settings.max_samples {}
        Some(renderer.read_linear_pixels().unwrap())
    };
    let reference = film(Traversal::Binary).unwrap();
    assert!(reference.iter().any(|pixel| pixel[0] > 0.0));
    assert!(
        film(Traversal::Wide).unwrap() == reference,
        "the wide BVH changed the film"
    );
    if let Some(hardware) = film(Traversal::Hardware) {
        let differing = hardware
            .iter()
            .zip(&reference)
            .filter(|(a, b)| (0..3).any(|c| (a[c] - b[c]).abs() > 1e-3 * (1.0 + b[c].abs())))
            .count();
        println!(
            "Hardware traversal: {differing} of {} pixels differ",
            reference.len()
        );
        assert!(
            differing * 200 < reference.len(),
            "{differing} pixels differ"
        );
    }
}

/// Submitting samples in batches changes when the film is read back, not
/// what it accumulates.
#[test]
fn batched_samples_accumulate_the_same_film() {
    use supersolid_render::Backend;
    if Backend::from_env().unwrap() == Backend::NativeMetal {
        return; // Native Metal takes one sample per call.
    }
    let mut scene = Scene::default();
    scene.world.strength = 1.0;
    scene.add(Primitive::Torus);
    let settings = RenderSettings {
        width: 80,
        height: 48,
        mode: RenderMode::Rendered,
        max_samples: 11,
        ..Default::default()
    };
    let film = |batch| {
        let mut renderer = Renderer::new().unwrap();
        let mut frames = 0;
        while renderer
            .render_samples(&scene, &settings, 1, batch)
            .unwrap()
            .samples
            < settings.max_samples
        {
            frames += 1;
        }
        (frames, renderer.read_linear_pixels().unwrap())
    };
    let (single_frames, single) = film(1);
    let (batched_frames, batched) = film(4);
    assert_eq!(single_frames, 10);
    assert_eq!(batched_frames, 2, "4 + 4 + 3 samples");
    assert!(batched == single, "batching changed the film");
}

/// Mean absolute difference per channel between two images of one size.
fn mean_difference(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(a, b)| f64::from(a.abs_diff(*b)))
        .sum::<f64>()
        / a.len() as f64
}

#[test]
fn render_hidden_objects_are_left_out_of_rendered_images_only() {
    let render = |scene: &Scene, mode: RenderMode| {
        let mut renderer = Renderer::new().unwrap();
        let settings = RenderSettings {
            width: 64,
            height: 48,
            mode,
            max_samples: 4,
            ..Default::default()
        };
        loop {
            let frame = renderer.render(scene, &settings, 1).unwrap();
            if !mode.progressive() || frame.samples >= settings.max_samples || frame.converged {
                break;
            }
        }
        pixels(&mut renderer)
    };
    let scene = Scene::default();
    let id = scene
        .objects
        .iter()
        .find(|object| object.mesh_id().is_some())
        .unwrap()
        .id;
    let mut hidden = scene.clone();
    hidden.object_mut(id).unwrap().render_visible = false;
    let mut removed = scene.clone();
    removed.object_mut(id).unwrap().visible = false;
    let shown_image = render(&scene, RenderMode::Rendered);
    let hidden_image = render(&hidden, RenderMode::Rendered);
    let removed_image = render(&removed, RenderMode::Rendered);
    // Rendered draws the scene exactly as if the object were not there.
    assert!(
        mean_difference(&hidden_image, &removed_image) < 0.5,
        "a render-hidden object still shows in Rendered"
    );
    assert!(mean_difference(&hidden_image, &shown_image) > 2.0);
    // Solid keeps drawing it, so it stays editable.
    assert_eq!(
        render(&hidden, RenderMode::Solid),
        render(&scene, RenderMode::Solid)
    );
}

#[test]
fn image_exports_write_png8_png16_and_jpeg() {
    use supersolid_core::ImageFormat;
    let mut renderer = Renderer::new().unwrap();
    let settings = RenderSettings {
        width: 64,
        height: 48,
        mode: RenderMode::Rendered,
        max_samples: 2,
        ..Default::default()
    };
    let scene = Scene::default();
    renderer.render(&scene, &settings, 1).unwrap();
    renderer.render(&scene, &settings, 1).unwrap();
    let folder = std::env::temp_dir().join(format!("supersolid-export-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let eight = folder.join("eight.png");
    renderer
        .export_image(&eight, ImageFormat::Png8, 90, None)
        .unwrap();
    let eight = image::open(&eight).unwrap();
    assert_eq!(eight.color(), image::ColorType::Rgba8);
    let sixteen = folder.join("sixteen.png");
    renderer
        .export_image(&sixteen, ImageFormat::Png16, 90, None)
        .unwrap();
    let sixteen = image::open(&sixteen).unwrap();
    assert_eq!(sixteen.color(), image::ColorType::Rgba16);
    assert_eq!((sixteen.width(), sixteen.height()), (64, 48));
    // The 16-bit image is the 8-bit one with more precision, not another look.
    let deep = sixteen.into_rgb16().into_raw();
    let shallow = eight.into_rgb8().into_raw();
    let worst = deep
        .iter()
        .zip(&shallow)
        .map(|(deep, shallow)| (f64::from(*deep) / 257.0 - f64::from(*shallow)).abs())
        .fold(0.0, f64::max);
    assert!(worst <= 2.0, "16-bit export differs by {worst} levels");
    let jpeg = folder.join("photo.jpg");
    renderer
        .export_image(&jpeg, ImageFormat::Jpeg, 80, None)
        .unwrap();
    let jpeg = image::open(&jpeg).unwrap();
    assert_eq!((jpeg.width(), jpeg.height()), (64, 48));
    std::fs::remove_dir_all(folder).unwrap();
}
