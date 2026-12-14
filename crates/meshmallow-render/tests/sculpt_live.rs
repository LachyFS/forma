//! Live sculpt meshes: GPU patches must draw what a full rebuild draws.
use glam::Vec3;
use meshmallow_core::sculpt::{Brush, BrushSettings, Dab, SculptMesh};
use meshmallow_core::{Primitive, Scene};
use meshmallow_render::{LiveMesh, Matcap, RenderMode, RenderSettings, Renderer};

fn settings() -> RenderSettings {
    RenderSettings {
        width: 96,
        height: 96,
        mode: RenderMode::Solid,
        show_grid: false,
        show_edges: false,
        ..Default::default()
    }
}

fn render(
    renderer: &mut Renderer,
    scene: &Scene,
    settings: &RenderSettings,
    revision: u64,
) -> Vec<u8> {
    let frame = renderer.render(scene, settings, revision).unwrap();
    frame.rgba().expect("portable frames carry pixels").to_vec()
}

/// Mean absolute channel difference, and the share of pixels that differ
/// by more than a tenth of the range.
fn compare(a: &[u8], b: &[u8]) -> (f64, f64) {
    assert_eq!(a.len(), b.len());
    let mean = a
        .iter()
        .zip(b)
        .map(|(x, y)| f64::from(x.abs_diff(*y)))
        .sum::<f64>()
        / a.len() as f64;
    let pixels = a.len() / 4;
    let differing = a
        .chunks(4)
        .zip(b.chunks(4))
        .filter(|(p, q)| p.iter().zip(*q).take(3).any(|(x, y)| x.abs_diff(*y) > 25))
        .count();
    (mean, differing as f64 / pixels as f64)
}

fn sculpted() -> (Scene, u64, SculptMesh, Vec<u32>) {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    let mesh = scene.object_mesh_mut(id).unwrap();
    mesh.subdivide_checked().unwrap();
    mesh.subdivide_checked().unwrap();
    let mut sculpt = SculptMesh::new(scene.object_mesh(id).unwrap());
    let brush = BrushSettings {
        strength: 1.0,
        ..BrushSettings::for_brush(Brush::Inflate)
    };
    let toward = (scene.camera.position() - Vec3::ZERO).normalize();
    for _ in 0..30 {
        let hit = sculpt.raycast(toward * 5.0, -toward).unwrap();
        sculpt.apply_dab(&brush, &Dab::new(hit.position, 0.9, hit.normal, toward));
    }
    let mut changed = Vec::new();
    sculpt.take_changed(&mut changed);
    (scene, id, sculpt, changed)
}

#[test]
fn live_patches_draw_what_a_rebuild_draws() {
    let mut renderer = Renderer::new().unwrap();
    if !renderer.supports_live_mesh() {
        return;
    }
    let settings = settings();
    let (scene, id, sculpt, changed) = sculpted();
    assert!(!changed.is_empty());

    // The reference: the sculpted mesh in the scene, rebuilt.
    let mut edited = scene.clone();
    edited.object_mesh_mut(id).unwrap().positions = sculpt.positions().to_vec();
    let reference = render(&mut renderer, &edited, &settings, 1);
    let original = render(&mut renderer, &scene, &settings, 2);
    let (mean, _) = compare(&reference, &original);
    assert!(mean > 1.0, "the sculpt is visible ({mean})");

    // Attach a live copy of the unsculpted mesh: the first frame rebuilds.
    let mesh = scene.object_mesh(id).unwrap();
    let start = SculptMesh::new(mesh);
    let live = LiveMesh::new(id, mesh.positions.as_slice(), start.normals(), &[]);
    renderer.set_live_mesh(Some(live.clone()));
    let attached = render(&mut renderer, &scene, &settings, 2);
    let (mean, share) = compare(&attached, &original);
    assert!(
        mean < 1.5 && share < 0.02,
        "attaching changes nothing ({mean}, {share})"
    );

    // Stream the stroke's changes: only patched triangles are rewritten.
    live.update(
        &changed,
        sculpt.positions(),
        sculpt.normals(),
        sculpt.mask(),
    );
    let patched = render(&mut renderer, &scene, &settings, 2);
    let (mean, share) = compare(&patched, &reference);
    assert!(
        mean < 1.5 && share < 0.02,
        "patched frame matches the rebuilt one ({mean}, {share})"
    );

    // That frame redrew only around the patch; the next one settles the
    // whole view, and both match the rebuild.
    let settled = render(&mut renderer, &scene, &settings, 2);
    let (mean, share) = compare(&settled, &reference);
    assert!(mean < 1.5 && share < 0.02, "settled ({mean}, {share})");

    // Masked vertices darken when the mask is shown (hatched, so every
    // masked pixel is at least a quarter darker, most far more).
    let masked = vec![1.0; sculpt.vertex_count()];
    let all: Vec<u32> = (0..sculpt.vertex_count() as u32).collect();
    live.update(&all, sculpt.positions(), sculpt.normals(), &masked);
    let shown = RenderSettings {
        show_mask: true,
        ..settings.clone()
    };
    let dark = render(&mut renderer, &scene, &shown, 2);
    let sum = |pixel: &[u8]| pixel.iter().take(3).map(|&v| u32::from(v)).sum::<u32>();
    let darker = dark
        .chunks(4)
        .zip(patched.chunks(4))
        .filter(|(d, p)| sum(d) * 4 < sum(p) * 3)
        .count();
    assert!(
        darker * 30 > dark.len() / 4,
        "the masked sphere is drawn darker ({darker} pixels)"
    );

    // Detaching rebuilds from the scene again.
    renderer.set_live_mesh(None);
    let detached = render(&mut renderer, &scene, &settings, 3);
    let (mean, share) = compare(&detached, &original);
    assert!(mean < 0.5 && share < 0.01, "({mean}, {share})");
}

#[test]
fn sculpt_matcap_changes_only_solid_shading() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::empty();
    scene.add(Primitive::Sphere);
    let plain = render(&mut renderer, &scene, &settings(), 1);
    let matcap_settings = RenderSettings {
        sculpt_matcap: true,
        ..settings()
    };
    let matcap = render(&mut renderer, &scene, &matcap_settings, 1);
    let (mean, _) = compare(&plain, &matcap);
    assert!(mean > 0.5, "the matcap shades differently ({mean})");
    // The background is untouched.
    assert_eq!(&plain[..16], &matcap[..16]);
}

#[test]
fn each_matcap_shades_its_own_way() {
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::empty();
    scene.add(Primitive::Sphere);
    let frames: Vec<Vec<u8>> = Matcap::ALL
        .into_iter()
        .map(|matcap| {
            let settings = RenderSettings {
                sculpt_matcap: true,
                matcap,
                ..settings()
            };
            render(&mut renderer, &scene, &settings, 1)
        })
        .collect();
    for (i, a) in frames.iter().enumerate() {
        for (j, b) in frames.iter().enumerate().skip(i + 1) {
            let (mean, _) = compare(a, b);
            assert!(
                mean > 0.5,
                "{:?} and {:?} look alike ({mean})",
                Matcap::ALL[i],
                Matcap::ALL[j]
            );
        }
        // Only the surface changes; the background stays.
        assert_eq!(&a[..16], &frames[0][..16]);
    }
}

/// Timings on a million-triangle sphere. Run with
/// `cargo test -p meshmallow-render --test sculpt_live -- --ignored --nocapture`.
#[test]
#[ignore = "benchmark"]
fn bench_live_patches_on_a_million_triangles() {
    use std::time::Instant;
    let summary = |times: &mut Vec<f64>| {
        times.sort_by(f64::total_cmp);
        format!(
            "min {:.2} ms, median {:.2} ms, max {:.2} ms",
            times[0],
            times[times.len() / 2],
            times[times.len() - 1]
        )
    };
    let mut renderer = Renderer::new().unwrap();
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    let mesh = scene.object_mesh_mut(id).unwrap();
    for _ in 0..5 {
        mesh.subdivide_checked().unwrap();
    }
    let settings = RenderSettings {
        width: 1512,
        height: 900,
        sculpt_matcap: true,
        ..settings()
    };
    let start = Instant::now();
    render(&mut renderer, &scene, &settings, 1);
    println!(
        "first frame (build {} triangles): {:.1} ms",
        scene.object_mesh(id).unwrap().triangles().len(),
        start.elapsed().as_secs_f64() * 1e3
    );
    // Full Solid frames: a small orbit each time defeats the film cache.
    let mut full = Vec::new();
    for _ in 0..20 {
        scene.camera.orbit(glam::Vec2::new(0.002, 0.0));
        let start = Instant::now();
        render(&mut renderer, &scene, &settings, 1);
        full.push(start.elapsed().as_secs_f64() * 1e3);
    }
    println!("full Solid frame 1512x900: {}", summary(&mut full));

    let mut sculpt = SculptMesh::new(scene.object_mesh(id).unwrap());
    let live = LiveMesh::new(
        id,
        &scene.object_mesh(id).unwrap().positions,
        sculpt.normals(),
        sculpt.mask(),
    );
    renderer.set_live_mesh(Some(live.clone()));
    let start = Instant::now();
    render(&mut renderer, &scene, &settings, 1);
    println!(
        "attach (rebuild with tracking): {:.1} ms",
        start.elapsed().as_secs_f64() * 1e3
    );
    let brush = BrushSettings::for_brush(Brush::Draw);
    let toward = (scene.camera.position() - Vec3::ZERO).normalize();
    let mut changed = Vec::new();
    let mut frames = Vec::new();
    let mut dabs = Vec::new();
    let mut gpu = Vec::new();
    sculpt.begin_stroke();
    for step in 0..60 {
        // Six dabs per frame: a fast stroke at 60 frames a second.
        let start = Instant::now();
        for k in 0..6 {
            let angle = (step * 6 + k) as f32 * 0.01;
            let origin = toward * 5.0 + Vec3::new(angle.sin() * 0.5, angle.cos() * 0.3, 0.0);
            if let Some(hit) = sculpt.raycast(origin, -toward) {
                sculpt.apply_dab(&brush, &Dab::new(hit.position, 0.16, hit.normal, toward));
            }
        }
        changed.clear();
        sculpt.take_changed(&mut changed);
        live.update(
            &changed,
            sculpt.positions(),
            sculpt.normals(),
            sculpt.mask(),
        );
        dabs.push(start.elapsed().as_secs_f64() * 1e3);
        let start = Instant::now();
        let frame = renderer.render(&scene, &settings, 1).unwrap();
        frames.push(start.elapsed().as_secs_f64() * 1e3);
        if let Some(ms) = frame.gpu_ms {
            gpu.push(ms);
        }
    }
    let start = Instant::now();
    let delta = sculpt.end_stroke(id).unwrap();
    let mut written = scene.object_mesh(id).unwrap().clone();
    let copied = start.elapsed().as_secs_f64() * 1e3;
    sculpt.write_to(&mut written, &delta.indices).unwrap();
    println!(
        "end stroke + write {} vertices: {:.2} ms (excluding the {copied:.1} ms test copy)",
        delta.indices.len(),
        start.elapsed().as_secs_f64() * 1e3 - copied
    );
    println!(
        "sculpt frame (patch, redraw around the brush, read back): {}",
        summary(&mut frames)
    );
    println!("six dabs + live update: {}", summary(&mut dabs));
    if !gpu.is_empty() {
        println!(
            "sculpt frame sample pass alone (GPU timestamps): {}",
            summary(&mut gpu)
        );
    }
}
