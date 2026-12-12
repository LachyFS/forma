//! Quadric decimation benchmark; run with
//! `cargo run --release -p meshmallow-core --bin decimate-bench`.
//! Pass `--quick` for a small smoke run. Timings are observations, not
//! pass/fail thresholds.
use meshmallow_core::{DecimateOptions, Mesh, Vec2, Vec3};
use std::{hint::black_box, time::Instant};

fn main() {
    let quick = std::env::args().any(|arg| arg == "--quick");
    let sizes: &[(&str, u32)] = if quick {
        &[("2k", 22)]
    } else {
        // A sphere with r rings has 4 r^2 triangles.
        &[("10k", 50), ("100k", 158)]
    };
    let samples = if quick { 3 } else { 9 };
    println!("samples={samples}; meshes carry one UV map and one weight layer");
    for &(name, rings) in sizes {
        let mesh = sphere(rings * 2, rings);
        mesh.validate().unwrap();
        println!(
            "sphere-{name} vertices={} triangles={}",
            mesh.positions.len(),
            mesh.faces.len()
        );
        for ratio in [0.5f32, 0.1] {
            let options = DecimateOptions {
                ratio,
                triangulate_result: true,
                ..DecimateOptions::default()
            };
            let mut faces = 0;
            let mut timings = Vec::with_capacity(samples);
            for _ in 0..samples {
                let start = Instant::now();
                let out = black_box(&mesh).decimated(&options).unwrap();
                timings.push(start.elapsed().as_secs_f64() * 1000.0);
                faces = out.faces.len();
                black_box(out);
            }
            timings.sort_by(f64::total_cmp);
            println!(
                "  ratio={ratio} output_triangles={faces} median_ms={:.2} min_ms={:.2}",
                timings[samples / 2],
                timings[0]
            );
        }
    }
}

/// A triangulated UV sphere with `segments` x `rings` cells.
fn sphere(segments: u32, rings: u32) -> Mesh {
    let mut positions = vec![Vec3::Y];
    for ring in 1..rings {
        let theta = std::f32::consts::PI * ring as f32 / rings as f32;
        for segment in 0..segments {
            let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
            positions.push(Vec3::new(
                theta.sin() * phi.cos(),
                theta.cos(),
                theta.sin() * phi.sin(),
            ));
        }
    }
    let south = positions.len() as u32;
    positions.push(-Vec3::Y);
    let mut faces = Vec::new();
    for s in 0..segments {
        let n = (s + 1) % segments;
        faces.push(vec![0, 1 + n, 1 + s]);
        for r in 0..rings - 2 {
            let row = 1 + r * segments;
            faces.push(vec![row + s, row + n, row + segments + n]);
            faces.push(vec![row + s, row + segments + n, row + segments + s]);
        }
        let last = 1 + (rings - 2) * segments;
        faces.push(vec![south, last + s, last + n]);
    }
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    let uvs = mesh
        .faces
        .iter()
        .map(|face| {
            face.iter()
                .map(|&v| {
                    let p = mesh.positions[v as usize];
                    Vec2::new(p.x * 0.5 + 0.5, p.y * 0.5 + 0.5)
                })
                .collect()
        })
        .collect();
    mesh.uv_map_mut("UVMap").unwrap().uvs = uvs;
    mesh.add_weight_layer("mask", 0.0).unwrap();
    let weights = mesh.positions.iter().map(|p| p.y * 0.5 + 0.5).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
    mesh
}
