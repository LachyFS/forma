//! Rendered-mode reference images for the OpenPBR path tracer: every material
//! preset under an area light and a studio environment, and a light-type
//! study. Prints sample timing and finite/negative pixel counts.
//! cargo run -p supersolid-render --bin material-gallery -- <dir> [samples] [width] [height]
#![cfg_attr(target_family = "wasm", allow(unused))]
use std::path::PathBuf;

use anyhow::{Context, Result};
use glam::Vec3;
use supersolid_core::{
    AreaShape, Light, LightKind, Material, MaterialPreset, Mesh, Primitive, Scene,
};
use supersolid_render::{
    PathTracingSettings, RenderEnvironment, RenderMode, RenderSettings, Renderer, StudioLight,
};

#[cfg(target_family = "wasm")]
fn main() {}

/// Smooth UV sphere of unit radius; the built-in primitive is coarser.
fn uv_sphere(segments: u32, rings: u32) -> Mesh {
    let mut positions = vec![Vec3::Y];
    for ring in 1..rings {
        let theta = std::f32::consts::PI * ring as f32 / rings as f32;
        for segment in 0..segments {
            let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
            positions.push(Vec3::new(
                theta.sin() * phi.cos(),
                theta.cos(),
                -theta.sin() * phi.sin(),
            ));
        }
    }
    positions.push(Vec3::NEG_Y);
    let bottom = positions.len() as u32 - 1;
    let at = |ring: u32, segment: u32| 1 + (ring - 1) * segments + segment % segments;
    let mut faces = Vec::new();
    for segment in 0..segments {
        faces.push(vec![0, at(1, segment), at(1, segment + 1)]);
    }
    for ring in 1..rings - 1 {
        for segment in 0..segments {
            faces.push(vec![
                at(ring, segment),
                at(ring + 1, segment),
                at(ring + 1, segment + 1),
                at(ring, segment + 1),
            ]);
        }
    }
    for segment in 0..segments {
        faces.push(vec![
            at(rings - 1, segment + 1),
            at(rings - 1, segment),
            bottom,
        ]);
    }
    Mesh {
        positions,
        faces,
        groups: Vec::new(),
        attributes: Default::default(),
    }
}

fn add_sphere(scene: &mut Scene, position: Vec3, radius: f32, material: Material) -> Result<u64> {
    let id = scene.add(Primitive::Sphere);
    let mesh = scene
        .object(id)
        .and_then(|o| o.mesh_id())
        .context("sphere mesh")?;
    scene.mesh_mut(mesh).context("sphere mesh")?.mesh = uv_sphere(96, 48).into();
    let object = scene.object_mut(id).context("sphere")?;
    object.transform.translation = position;
    object.transform.scale = Vec3::splat(radius);
    *scene.object_material_mut(id).context("material")? = material;
    Ok(id)
}

fn add_ground(scene: &mut Scene) -> Result<()> {
    let id = scene.add(Primitive::Plane);
    scene.object_mut(id).context("ground")?.transform.scale = Vec3::splat(40.0);
    let ground = scene.object_material_mut(id).context("ground material")?;
    ground.base_color = Vec3::splat(0.4);
    ground.specular_roughness = 0.6;
    Ok(())
}

fn gallery() -> Result<Scene> {
    let mut scene = Scene::empty();
    add_ground(&mut scene)?;
    let mut presets: Vec<(String, Material)> = MaterialPreset::ALL
        .iter()
        .map(|p| (p.label().to_string(), p.material()))
        .collect();
    presets.push(("Default".into(), Material::default()));
    for (index, (_, material)) in presets.into_iter().enumerate() {
        let (col, row) = ((index % 5) as f32, (index / 5) as f32);
        let position = Vec3::new((col - 2.0) * 1.15, 0.5, (row - 1.0) * 1.25);
        add_sphere(&mut scene, position, 0.5, material)?;
    }
    let key = scene.add_light(
        "Key",
        Light {
            kind: LightKind::Area,
            energy: 900.0,
            width: 3.0,
            height: 2.0,
            ..Default::default()
        },
    )?;
    let transform = &mut scene.object_mut(key).context("key")?.transform;
    transform.translation = Vec3::new(-2.6, 4.2, 2.8);
    transform.rotation = Vec3::new(0.55, 0.0, 0.49);
    scene.camera.target = Vec3::new(0.0, 0.45, 0.0);
    scene.camera.yaw = 0.0;
    scene.camera.pitch = 0.42;
    scene.camera.distance = 8.2;
    scene.camera.fov_y = 38.0_f32.to_radians();
    Ok(scene)
}

fn light_study() -> Result<Scene> {
    let mut scene = Scene::empty();
    scene.world.strength = 0.0;
    add_ground(&mut scene)?;
    let white = Material {
        base_color: Vec3::splat(0.8),
        ..Default::default()
    };
    for x in [-3.0, -1.0, 1.0, 3.0] {
        add_sphere(&mut scene, Vec3::new(x, 0.5, 0.0), 0.5, white.clone())?;
    }
    let mut place = |light: Light, position: Vec3, rotation: Vec3| -> Result<()> {
        let id = scene.add_light("Light", light)?;
        let transform = &mut scene.object_mut(id).context("light")?.transform;
        transform.translation = position;
        transform.rotation = rotation;
        Ok(())
    };
    place(
        Light {
            kind: LightKind::Spot,
            energy: 400.0,
            radius: 0.05,
            spot_angle: 50.0_f32.to_radians(),
            spot_blend: 0.3,
            color: Vec3::new(1.0, 0.6, 0.3),
            ..Default::default()
        },
        Vec3::new(-3.0, 3.0, 0.5),
        Vec3::ZERO,
    )?;
    place(
        Light {
            kind: LightKind::Point,
            energy: 150.0,
            radius: 0.15,
            color: Vec3::new(0.4, 0.7, 1.0),
            ..Default::default()
        },
        Vec3::new(-1.0, 1.6, 1.2),
        Vec3::ZERO,
    )?;
    place(
        Light {
            kind: LightKind::Area,
            shape: AreaShape::Disk,
            energy: 200.0,
            width: 1.2,
            height: 1.2,
            color: Vec3::new(0.5, 1.0, 0.5),
            ..Default::default()
        },
        Vec3::new(1.0, 2.2, 0.0),
        Vec3::ZERO,
    )?;
    place(
        Light {
            kind: LightKind::Sun,
            energy: 1.5,
            sun_angle: 4.0_f32.to_radians(),
            ..Default::default()
        },
        Vec3::new(3.0, 4.0, 0.0),
        Vec3::new(0.0, 0.0, -0.5),
    )?;
    scene.camera.target = Vec3::new(0.0, 0.6, 0.0);
    scene.camera.yaw = 0.0;
    scene.camera.pitch = 0.35;
    scene.camera.distance = 9.0;
    scene.camera.fov_y = 40.0_f32.to_radians();
    Ok(scene)
}

#[cfg(not(target_family = "wasm"))]
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let directory = PathBuf::from(args.next().unwrap_or_else(|| "artifacts/gallery".into()));
    let samples: u32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(256);
    let width: u32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(1280);
    let height: u32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(720);
    let only = std::env::var("SUPERSOLID_GALLERY").ok();
    std::fs::create_dir_all(&directory)?;
    let mut renderer = Renderer::new()?;
    println!("GPU: {} ({:?})", renderer.device_name(), renderer.backend());
    let studio = PathTracingSettings {
        environment: Some(RenderEnvironment {
            studio: StudioLight::Studio,
            strength: 0.6,
            ..Default::default()
        }),
        ..Default::default()
    };
    let scenes = [
        ("materials", gallery()?, studio),
        ("lights", light_study()?, PathTracingSettings::default()),
    ];
    for (revision, (name, scene, path_tracing)) in (1_u64..).zip(scenes) {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        let settings = RenderSettings {
            mode: RenderMode::Rendered,
            width,
            height,
            max_samples: samples,
            max_bounces: 12,
            show_grid: false,
            path_tracing,
            ..Default::default()
        };
        let mut total_ms = 0.0;
        for _ in 0..samples {
            total_ms += renderer.render(&scene, &settings, revision)?.elapsed_ms;
        }
        let pixels = renderer.read_linear_pixels()?;
        let nonfinite = pixels
            .iter()
            .filter(|p| p.iter().any(|v| !v.is_finite()))
            .count();
        let negative = pixels
            .iter()
            .filter(|p| p[..3].iter().any(|v| *v < 0.0))
            .count();
        let mean = pixels.iter().map(|p| Vec3::from_slice(p)).sum::<Vec3>() / pixels.len() as f32;
        let path = directory.join(format!("{name}.png"));
        renderer.export_png(&path)?;
        println!(
            "{name:10} {samples} spp {width}x{height}  {:.1} ms/sample  mean {mean:.3}  nonfinite {nonfinite}  negative {negative}  {}",
            total_ms / f64::from(samples),
            path.display()
        );
        // The same scene in Material Preview, the realtime approximation.
        let preview = RenderSettings {
            mode: RenderMode::MaterialPreview,
            show_grid: false,
            width,
            height,
            ..Default::default()
        };
        renderer.render(&scene, &preview, revision)?;
        let mut frame_ms = 0.0;
        for _ in 0..8 {
            frame_ms += renderer.render(&scene, &preview, revision)?.elapsed_ms;
        }
        let path = directory.join(format!("{name}-preview.png"));
        renderer.export_png(&path)?;
        println!(
            "{name:10} Material Preview {width}x{height}  {:.1} ms/frame  {}",
            frame_ms / 8.0,
            path.display()
        );
    }
    Ok(())
}
