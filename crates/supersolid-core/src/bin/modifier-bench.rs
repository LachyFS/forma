//! Modifier benchmark; run with `cargo run --release -p supersolid-core --bin
//! modifier-bench` (the dev profile also optimizes this crate at level 2).
//! Timings are observations, not pass/fail thresholds.
use std::{hint::black_box, time::Instant};
use supersolid_core::modifiers::{SubdivisionModifier, SubdivisionType};
use supersolid_core::{
    Mesh, Modifier, ModifierKind, Primitive, Scene, Vec2, Vec3, evaluate_modifiers,
};

fn main() {
    let samples = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(9);
    let torus = uv_torus(100, 100);
    let mut plain = torus.clone();
    plain.clear_attributes();
    println!(
        "torus vertices={} faces={} samples={samples}",
        torus.positions.len(),
        torus.faces.len()
    );
    for (label, mesh) in [("with UVs", &torus), ("no attributes", &plain)] {
        for levels in 1..=3 {
            let stack = [Modifier::new(ModifierKind::Subdivision(
                SubdivisionModifier {
                    levels,
                    subdivision_type: SubdivisionType::CatmullClark,
                    ..SubdivisionModifier::default()
                },
            ))];
            let mut faces = 0;
            measure(
                &format!("subdivision level {levels} ({label})"),
                samples,
                || {
                    let output = evaluate_modifiers(black_box(mesh), &stack).unwrap();
                    faces = output.faces.len();
                    black_box(output);
                },
            );
            println!("    output faces={faces}");
        }
    }
    let start = Instant::now();
    torus.validate().unwrap();
    println!(
        "validate 10k-face input: {:.3} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
    // Reading a finished evaluation, as every inspector field and picking ray
    // does. The dev profile checks the kept hash each time; release does not.
    let mut scene = Scene::empty();
    let object = scene.add(Primitive::Cube);
    *scene.object_mesh_mut(object).unwrap() = uv_torus(700, 700);
    let mirror = Modifier::new(ModifierKind::Mirror(Default::default()));
    scene.add_modifier(object, mirror).unwrap();
    measure("16 cached reads, 490k-face base mesh", samples, || {
        for _ in 0..16 {
            black_box(scene.mesh_instance(object).unwrap());
        }
    });
}

fn measure(name: &str, samples: usize, mut operation: impl FnMut()) {
    operation();
    let mut timings: Vec<f64> = (0..samples.max(1))
        .map(|_| {
            let start = Instant::now();
            operation();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    timings.sort_by(f64::total_cmp);
    println!(
        "  {name}: median_ms={:.1} min_ms={:.1} max_ms={:.1}",
        timings[timings.len() / 2],
        timings[0],
        timings[timings.len() - 1]
    );
}

/// A `rings` x `segments` quad torus with a seam-split UV map.
fn uv_torus(rings: u32, segments: u32) -> Mesh {
    let (major, minor) = (1.0_f32, 0.35_f32);
    let mut positions = Vec::new();
    for i in 0..rings {
        let u = i as f32 / rings as f32 * std::f32::consts::TAU;
        for j in 0..segments {
            let v = j as f32 / segments as f32 * std::f32::consts::TAU;
            let r = major + minor * v.cos();
            positions.push(Vec3::new(r * u.cos(), minor * v.sin(), r * u.sin()));
        }
    }
    let index = |i: u32, j: u32| (i % rings) * segments + (j % segments);
    let mut faces = Vec::new();
    let mut uvs = Vec::new();
    for i in 0..rings {
        for j in 0..segments {
            faces.push(vec![
                index(i, j),
                index(i, j + 1),
                index(i + 1, j + 1),
                index(i + 1, j),
            ]);
            let uv =
                |a: u32, b: u32| Vec2::new(a as f32 / rings as f32, b as f32 / segments as f32);
            uvs.push(vec![uv(i, j), uv(i, j + 1), uv(i + 1, j + 1), uv(i + 1, j)]);
        }
    }
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    mesh.attributes.uv_maps[0].uvs = uvs;
    // Keep whichever winding faces outward.
    let volume: f32 = mesh
        .triangles()
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|v| mesh.positions[v as usize]);
            a.dot(b.cross(c))
        })
        .sum();
    if volume < 0.0 {
        for face in 0..mesh.faces.len() {
            mesh.reverse_face(face);
        }
    }
    mesh.validate().unwrap();
    mesh
}
