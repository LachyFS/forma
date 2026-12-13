//! Geometry nodes benchmark; run with `cargo run --release -p meshmallow-core
//! --bin geometry-nodes-bench`. Timings are observations, not pass/fail
//! thresholds.
use glam::Quat;
use meshmallow_core::geometry_nodes::{
    GeometryNodesModifier, GeometryPreset, GeometrySet, Instance, Instances, distribute, primitives,
};
use meshmallow_core::shader_graph::Value;
use meshmallow_core::{Mat4, Mesh, ModifierContext, Vec3};
use std::{hint::black_box, time::Instant};

fn main() {
    let samples = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(9);

    // 10,000 instances of a UV sphere with 528 triangles (288 faces).
    let sphere = primitives::uv_sphere(24, 12, 0.05).unwrap();
    let triangles = sphere.triangles().len();
    let set = instances_on_grid(&sphere, 100);
    let counts = set.realized_counts();
    println!(
        "realize 10k instances: instance vertices={} faces={} triangles={triangles}; \
         output vertices={} faces={} triangles={}",
        sphere.positions.len(),
        sphere.faces.len(),
        counts.vertices,
        counts.faces,
        triangles * 10_000
    );
    measure("realize 10k x 528-triangle instances", samples, || {
        set.realize(usize::MAX).unwrap()
    });

    // The scatter preset end to end at about 10k points on a 10 x 10 grid.
    let grid = primitives::grid(10.0, 10.0, 41, 41).unwrap();
    let mut modifier = GeometryNodesModifier::from_preset(GeometryPreset::ScatterOnSurface);
    let density = modifier.graph.find_input("Density").unwrap();
    modifier
        .graph
        .set_group_input(density, Value::Float(100.0))
        .unwrap();
    let context = ModifierContext::default();
    let mut faces = 0;
    measure(
        "scatter preset, ~10k pebbles (80 faces each)",
        samples,
        || {
            let mesh = modifier.apply(black_box(&grid), &context).unwrap();
            faces = mesh.faces.len();
            mesh
        },
    );
    println!("    output faces={faces} (pebbles={})", (faces - 1600) / 80);

    let selection = vec![true; grid.faces.len()];
    let density = vec![1000.0; grid.faces.len()];
    let mut points = 0;
    measure("distribute 100k random points", samples, || {
        let cloud = distribute::random(&grid, &selection, &density, 0).unwrap();
        points = cloud.len();
        cloud
    });
    println!("    points={points}");
    let factor = vec![1.0; grid.faces.len()];
    measure(
        "distribute Poisson (min 0.05, max 2000/unit2)",
        samples,
        || {
            let cloud = distribute::poisson(&grid, &selection, 0.05, 2000.0, &factor, 0).unwrap();
            points = cloud.len();
            cloud
        },
    );
    println!("    points={points}");
}

fn instances_on_grid(mesh: &Mesh, side: u32) -> GeometrySet {
    let instances = (0..side * side)
        .map(|i| Instance {
            transform: Mat4::from_scale_rotation_translation(
                Vec3::splat(1.0 + (i % 7) as f32 * 0.1),
                Quat::from_rotation_y(i as f32 * 0.37),
                Vec3::new((i % side) as f32 * 0.2, 0.0, (i / side) as f32 * 0.2),
            ),
            reference: 0,
            id: i,
        })
        .collect();
    GeometrySet::from_instances(Instances {
        instances,
        references: vec![GeometrySet::from_mesh(mesh.clone())],
    })
}

/// Time `operation`; its result is dropped after the clock stops.
fn measure<T>(name: &str, samples: usize, mut operation: impl FnMut() -> T) {
    drop(operation());
    let mut timings: Vec<f64> = (0..samples.max(1))
        .map(|_| {
            let start = Instant::now();
            let result = black_box(operation());
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            drop(result);
            elapsed
        })
        .collect();
    timings.sort_by(f64::total_cmp);
    println!(
        "{name}: median {:.2} ms, min {:.2} ms, max {:.2} ms",
        timings[timings.len() / 2],
        timings[0],
        timings[timings.len() - 1]
    );
}
