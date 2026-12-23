//! White furnace tests of the wgpu path tracer (pathtrace.wgsl).
//!
//! A closed sphere with every colour set to white sits in a uniform world of
//! radiance one. A material that neither absorbs nor creates energy then
//! renders as exactly one wherever the sphere covers a pixel, at every
//! viewing angle from head-on to grazing. Each lobe combination is measured
//! over the fully covered pixels; the target is within 2 percent.
//!
//! Run with `--nocapture` to print the measured table.
use glam::Vec3;
use supersolid_core::{Material, Mesh, Primitive, Scene};
use supersolid_render::{Backend, PathTracingSettings, RenderMode, RenderSettings, Renderer};

const SIZE: u32 = 64;
const SAMPLES: u32 = 256;
const TOLERANCE: f32 = 0.02;

/// A white material: every colour one, every lobe weight zero except the
/// base, so a case enables exactly the lobes it names.
fn white() -> Material {
    Material {
        base_weight: 1.0,
        base_color: Vec3::ONE,
        specular_weight: 0.0,
        specular_color: Vec3::ONE,
        specular_roughness: 0.3,
        transmission_color: Vec3::ONE,
        subsurface_color: Vec3::ONE,
        subsurface_radius: 0.2,
        subsurface_radius_scale: Vec3::ONE,
        coat_color: Vec3::ONE,
        coat_darkening: 0.0,
        fuzz_color: Vec3::ONE,
        ..Material::default()
    }
}

fn dielectric(roughness: f32) -> Material {
    Material {
        specular_weight: 1.0,
        specular_roughness: roughness,
        ..white()
    }
}

fn metal(roughness: f32) -> Material {
    Material {
        base_metalness: 1.0,
        ..dielectric(roughness)
    }
}

fn glass(roughness: f32) -> Material {
    Material {
        transmission_weight: 1.0,
        ..dielectric(roughness)
    }
}

fn cases() -> Vec<(&'static str, Material)> {
    vec![
        ("diffuse (Lambert)", white()),
        (
            "diffuse rough (EON, roughness 1)",
            Material {
                base_diffuse_roughness: 1.0,
                ..white()
            },
        ),
        ("dielectric + diffuse, roughness 0", dielectric(0.0)),
        ("dielectric + diffuse, roughness 0.3", dielectric(0.3)),
        ("dielectric + diffuse, roughness 1", dielectric(1.0)),
        ("metal, roughness 0", metal(0.0)),
        ("metal, roughness 0.3", metal(0.3)),
        ("metal, roughness 1", metal(1.0)),
        (
            "metal anisotropic 0.8, roughness 0.5",
            Material {
                specular_roughness_anisotropy: 0.8,
                ..metal(0.5)
            },
        ),
        (
            "coat over diffuse dielectric",
            Material {
                coat_weight: 1.0,
                coat_roughness: 0.1,
                ..dielectric(0.4)
            },
        ),
        (
            "coat (rough 0.6) over metal",
            Material {
                coat_weight: 1.0,
                coat_roughness: 0.6,
                ..metal(0.3)
            },
        ),
        (
            "fuzz over diffuse",
            Material {
                fuzz_weight: 1.0,
                fuzz_roughness: 0.5,
                ..white()
            },
        ),
        (
            "fuzz over dielectric",
            Material {
                fuzz_weight: 1.0,
                fuzz_roughness: 0.8,
                ..dielectric(0.3)
            },
        ),
        (
            "thin film over dielectric",
            Material {
                thin_film_weight: 1.0,
                thin_film_thickness: 0.4,
                ..dielectric(0.2)
            },
        ),
        (
            "thin film over metal",
            Material {
                thin_film_weight: 1.0,
                thin_film_thickness: 0.4,
                ..metal(0.2)
            },
        ),
        ("glass, roughness 0", glass(0.0)),
        ("glass, roughness 0.3", glass(0.3)),
        ("glass, roughness 1", glass(1.0)),
        (
            "glass with dispersion (Abbe 20)",
            Material {
                transmission_dispersion_scale: 1.0,
                ..glass(0.0)
            },
        ),
        (
            "thin-walled glass, roughness 0 (transparent)",
            Material {
                geometry_thin_walled: true,
                ..glass(0.0)
            },
        ),
        (
            "thin-walled glass with thin film",
            Material {
                geometry_thin_walled: true,
                thin_film_weight: 1.0,
                thin_film_thickness: 0.38,
                ..glass(0.0)
            },
        ),
        (
            "thin-walled glass, roughness 0.2",
            Material {
                geometry_thin_walled: true,
                ..glass(0.2)
            },
        ),
        (
            // Scattering events count toward the 32-bounce limit, as in
            // Cycles; in a denser interior enough light stays trapped by
            // total internal reflection to run out of bounces (2 percent at
            // depth 0.5).
            "glass with scattering interior",
            Material {
                transmission_depth: 1.0,
                transmission_scatter: Vec3::ONE,
                ..glass(0.0)
            },
        ),
        (
            "subsurface random walk",
            Material {
                subsurface_weight: 1.0,
                ..dielectric(0.3)
            },
        ),
        (
            "subsurface, thin-walled",
            Material {
                subsurface_weight: 1.0,
                geometry_thin_walled: true,
                ..dielectric(0.3)
            },
        ),
        (
            "everything: coat, fuzz, film, half metal, glass",
            Material {
                base_metalness: 0.3,
                transmission_weight: 0.4,
                subsurface_weight: 0.3,
                coat_weight: 0.5,
                coat_roughness: 0.2,
                fuzz_weight: 0.3,
                thin_film_weight: 0.5,
                specular_roughness_anisotropy: 0.4,
                ..dielectric(0.35)
            },
        ),
    ]
}

struct Furnace {
    renderer: Renderer,
    scene: Scene,
    material: u64,
    settings: RenderSettings,
    revision: u64,
    mask: Vec<bool>,
}

impl Furnace {
    fn new() -> Self {
        let mut scene = Scene::empty();
        scene.world.color = Vec3::ONE;
        scene.world.strength = 1.0;
        // A Catmull-Clark refined sphere projected back onto the unit sphere.
        let mut mesh = Mesh::primitive(Primitive::Sphere);
        mesh.subdivide_checked().unwrap();
        mesh.subdivide_checked().unwrap();
        for p in &mut mesh.positions {
            *p = p.normalize();
        }
        let mesh = scene.create_mesh_data("Furnace", mesh).unwrap();
        let material = scene.create_material_data("Furnace", white()).unwrap();
        scene
            .instantiate_mesh("Furnace", mesh, vec![material])
            .unwrap();
        scene.camera.target = Vec3::ZERO;
        scene.camera.distance = 4.0;
        scene.camera.pitch = 0.3;
        scene.camera.yaw = 0.4;
        scene.camera.fov_y = 0.6;
        scene.camera.orthographic = false;
        let settings = RenderSettings {
            width: SIZE,
            height: SIZE,
            mode: RenderMode::Rendered,
            max_samples: SAMPLES,
            max_bounces: 32,
            show_grid: false,
            path_tracing: PathTracingSettings {
                environment: None,
                indirect_clamp: 0.0,
                noise_threshold: 0.0,
            },
            ..Default::default()
        };
        let mut furnace = Self {
            renderer: Renderer::with_backend(Backend::Wgpu).unwrap(),
            scene,
            material,
            settings,
            revision: 0,
            mask: Vec::new(),
        };
        // An all-black sphere marks the pixels it fully covers.
        let black = Material {
            base_weight: 0.0,
            specular_weight: 0.0,
            ..white()
        };
        let pixels = furnace.render(black, 16);
        furnace.mask = pixels.iter().map(|p| p.max_element() < 1e-4).collect();
        let covered = furnace.mask.iter().filter(|&&m| m).count();
        assert!(covered > 1000, "the sphere must cover the frame: {covered}");
        furnace
    }

    fn render(&mut self, material: Material, samples: u32) -> Vec<Vec3> {
        self.scene
            .materials
            .iter_mut()
            .find(|data| data.id == self.material)
            .unwrap()
            .material = material;
        self.revision += 1;
        for _ in 0..samples {
            self.renderer
                .render(&self.scene, &self.settings, self.revision)
                .unwrap();
        }
        let pixels = self.renderer.read_linear_pixels().unwrap();
        assert!(pixels.iter().flatten().all(|v| v.is_finite()));
        pixels.iter().map(|p| Vec3::from_slice(p)).collect()
    }

    /// Mean radiance over the covered pixels.
    fn measure(&mut self, material: Material) -> Vec3 {
        let pixels = self.render(material, SAMPLES);
        let (sum, count) = pixels
            .iter()
            .zip(&self.mask)
            .filter(|(_, m)| **m)
            .fold((Vec3::ZERO, 0), |(s, n), (p, _)| (s + *p, n + 1));
        sum / count as f32
    }
}

#[test]
fn white_furnace_conserves_energy_for_every_lobe() {
    let mut furnace = Furnace::new();
    let mut failures = Vec::new();
    println!("white furnace, {SIZE}x{SIZE}, {SAMPLES} spp, expected 1.000");
    for (name, material) in cases() {
        let mean = furnace.measure(material);
        let error = (mean - Vec3::ONE).abs().max_element();
        println!(
            "{name:48} {:.4} {:.4} {:.4}  max error {:5.2}%",
            mean.x,
            mean.y,
            mean.z,
            100.0 * error
        );
        if error > TOLERANCE {
            failures.push(format!("{name}: {mean:?}"));
        }
    }
    assert!(failures.is_empty(), "outside 2 percent: {failures:#?}");
}

#[test]
fn furnace_scales_with_albedo() {
    let mut furnace = Furnace::new();
    // A convex Lambertian sphere reflects exactly its albedo.
    let grey = furnace.measure(Material {
        base_color: Vec3::new(0.25, 0.5, 0.75),
        ..white()
    });
    assert!(
        (grey - Vec3::new(0.25, 0.5, 0.75)).abs().max_element() < 0.01,
        "{grey:?}"
    );
    // A non-scattering interior absorbs: tinted glass is darker than clear.
    let tinted = furnace.measure(Material {
        transmission_color: Vec3::new(0.2, 0.5, 0.9),
        transmission_depth: 0.5,
        ..glass(0.0)
    });
    assert!(
        tinted.x < tinted.y && tinted.y < tinted.z && tinted.z < 1.0,
        "{tinted:?}"
    );
}
