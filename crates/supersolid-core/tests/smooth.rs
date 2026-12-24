//! Smooth Vertices, Laplacian Smooth and the smoothing modifiers.
use std::collections::BTreeSet;
use supersolid_core::{LaplacianSmoothOptions, Mesh, Primitive, SmoothVerticesOptions, Vec2, Vec3};

/// An `n` x `n` grid of unit quads on XZ with a UV map and weight layer.
fn grid(n: u32) -> Mesh {
    let mut positions = Vec::new();
    for z in 0..=n {
        for x in 0..=n {
            positions.push(Vec3::new(x as f32, 0.0, -(z as f32)));
        }
    }
    let row = n + 1;
    let mut faces = Vec::new();
    for z in 0..n {
        for x in 0..n {
            let i = z * row + x;
            faces.push(vec![i, i + 1, i + row + 1, i + row]);
        }
    }
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    mesh.add_weight_layer("mask", 0.0).unwrap();
    let weights = mesh.positions.iter().map(|p| p.x / n as f32).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
    mesh.set_seams([[0, 1]], true).unwrap();
    mesh
}

/// A 4 x 4 grid whose centre vertex (12) is lifted to y = 1.
fn bump() -> Mesh {
    let mut mesh = grid(4);
    mesh.positions[12].y = 1.0;
    mesh
}

const CENTRE: u32 = 12;

fn set(vertices: &[u32]) -> BTreeSet<u32> {
    vertices.iter().copied().collect()
}

fn all(mesh: &Mesh) -> BTreeSet<u32> {
    (0..mesh.positions.len() as u32).collect()
}

fn assert_only_positions_changed(before: &Mesh, after: &Mesh) {
    assert_eq!(before.faces, after.faces);
    assert_eq!(before.attributes, after.attributes);
    assert_eq!(before.positions.len(), after.positions.len());
    after.validate().unwrap();
}

fn volume(mesh: &Mesh) -> f32 {
    mesh.triangles()
        .iter()
        .map(|&[a, b, c]| {
            let [a, b, c] = [a, b, c].map(|i| mesh.positions[i as usize]);
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

/// A UV sphere with deterministic radial noise.
fn noisy_sphere() -> Mesh {
    let mut mesh = Mesh::primitive(Primitive::Sphere);
    for (i, p) in mesh.positions.iter_mut().enumerate() {
        let noise = ((i as f32 * 12.9898).sin() * 43758.547).fract() * 0.03;
        *p *= 1.0 + noise;
    }
    mesh.validate().unwrap();
    mesh
}

/// Local radial noise: mean difference between each vertex's distance from
/// the centre and the mean distance of its neighbours.
fn roughness(mesh: &Mesh) -> f32 {
    let radii: Vec<f32> = mesh.positions.iter().map(|p| p.length()).collect();
    let mut sums = vec![(0.0f32, 0u32); radii.len()];
    for [a, b] in mesh.edges() {
        sums[a as usize].0 += radii[b as usize];
        sums[a as usize].1 += 1;
        sums[b as usize].0 += radii[a as usize];
        sums[b as usize].1 += 1;
    }
    radii
        .iter()
        .zip(&sums)
        .map(|(r, (sum, count))| (r - sum / *count as f32).abs())
        .sum::<f32>()
        / radii.len() as f32
}

#[test]
fn smooth_vertices_moves_towards_the_neighbour_average() {
    let base = bump();
    let mut mesh = base.clone();
    let selection = mesh
        .smooth_vertices(&set(&[CENTRE]), &SmoothVerticesOptions::default())
        .unwrap();
    assert_only_positions_changed(&base, &mesh);
    assert!(mesh.positions[CENTRE as usize].distance(Vec3::new(2.0, 0.5, -2.0)) < 1e-6);
    for v in 0..25 {
        if v != CENTRE as usize {
            assert_eq!(mesh.positions[v], base.positions[v]);
        }
    }
    assert_eq!(selection.vertices, set(&[CENTRE]));
    assert!(selection.edges.is_empty() && selection.faces.is_empty());
    // A negative factor inflates.
    let mut mesh = base.clone();
    let options = SmoothVerticesOptions {
        factor: -0.5,
        ..Default::default()
    };
    mesh.smooth_vertices(&set(&[CENTRE]), &options).unwrap();
    assert!((mesh.positions[CENTRE as usize].y - 1.5).abs() < 1e-6);
}

#[test]
fn smooth_vertices_respects_axes_iterations_and_boundaries() {
    let mut base = bump();
    base.positions[CENTRE as usize].x = 2.3;
    let mut mesh = base.clone();
    let options = SmoothVerticesOptions {
        axes: [false, true, false],
        ..Default::default()
    };
    mesh.smooth_vertices(&set(&[CENTRE]), &options).unwrap();
    let p = mesh.positions[CENTRE as usize];
    assert!((p.x - 2.3).abs() < 1e-6 && (p.y - 0.5).abs() < 1e-6);
    let mut mesh = base.clone();
    mesh.smooth_vertices(&set(&[CENTRE]), &SmoothVerticesOptions::default())
        .unwrap();
    assert!((mesh.positions[CENTRE as usize].x - 2.15).abs() < 1e-6);

    // More iterations flatten the bump further, monotonically.
    let interior: BTreeSet<u32> = (0..25)
        .filter(|v| (1..4).contains(&(v % 5)) && (1..4).contains(&(v / 5)))
        .collect();
    let mut previous = f32::INFINITY;
    for iterations in [1, 2, 5, 20] {
        let mut mesh = bump();
        let options = SmoothVerticesOptions {
            iterations,
            ..Default::default()
        };
        mesh.smooth_vertices(&interior, &options).unwrap();
        let height = mesh.positions.iter().map(|p| p.y).fold(0.0, f32::max);
        assert!(height < previous, "{iterations}: {height}");
        previous = height;
    }

    // Open boundaries shrink unless preserved.
    let mut lifted = grid(4);
    lifted.positions[0].y = 1.0;
    for preserve in [false, true] {
        let mut mesh = lifted.clone();
        let options = SmoothVerticesOptions {
            preserve_boundary: preserve,
            ..Default::default()
        };
        mesh.smooth_vertices(&all(&lifted), &options).unwrap();
        assert_eq!(mesh.positions[0] == lifted.positions[0], preserve);
        assert_only_positions_changed(&lifted, &mesh);
    }
}

#[test]
fn laplacian_smooth_is_implicit_and_stable() {
    let base = bump();
    for cotangent_weights in [false, true] {
        let mut mesh = base.clone();
        let options = LaplacianSmoothOptions {
            cotangent_weights,
            ..Default::default()
        };
        mesh.laplacian_smooth(&set(&[CENTRE]), &options).unwrap();
        assert_only_positions_changed(&base, &mesh);
        let p = mesh.positions[CENTRE as usize];
        if !cotangent_weights {
            // (1 + lambda) x = p + lambda * mean(neighbours) with lambda = 1.
            assert!(p.distance(Vec3::new(2.0, 0.5, -2.0)) < 1e-5, "{p:?}");
        }
        assert!(p.y > 0.0 && p.y < 1.0);
        // A huge lambda does not overshoot.
        let mut mesh = base.clone();
        let options = LaplacianSmoothOptions {
            lambda: 1000.0,
            cotangent_weights,
            ..Default::default()
        };
        mesh.laplacian_smooth(&all(&base), &options).unwrap();
        assert!(
            mesh.positions.iter().all(|p| (-1e-3..=0.2).contains(&p.y)),
            "{:?}",
            mesh.positions
        );
    }
}

#[test]
fn laplacian_smooth_keeps_flat_regions_flat_and_regular_grids_still() {
    let mut jittered = grid(6);
    for (i, p) in jittered.positions.iter_mut().enumerate() {
        let x = i % 7;
        let z = i / 7;
        if (1..6).contains(&x) && (1..6).contains(&z) {
            p.x += ((i as f32 * 1.7).sin()) * 0.2;
            p.z += ((i as f32 * 2.3).cos()) * 0.2;
        }
    }
    for cotangent_weights in [false, true] {
        let options = LaplacianSmoothOptions {
            cotangent_weights,
            iterations: 3,
            ..Default::default()
        };
        let mut mesh = jittered.clone();
        mesh.laplacian_smooth(&all(&jittered), &options).unwrap();
        assert!(mesh.positions.iter().all(|p| p.y.abs() < 1e-6));
        // A regular grid is already smooth: nothing moves.
        let regular = grid(6);
        let mut mesh = regular.clone();
        mesh.laplacian_smooth(&all(&regular), &options).unwrap();
        for (a, b) in mesh.positions.iter().zip(&regular.positions) {
            assert!(a.distance(*b) < 1e-3, "{a:?} {b:?}");
        }
    }
}

#[test]
fn laplacian_smooth_preserves_volume_of_closed_meshes() {
    let cube = Mesh::primitive(Primitive::Cube);
    for cotangent_weights in [false, true] {
        let mut kept = cube.clone();
        let options = LaplacianSmoothOptions {
            cotangent_weights,
            iterations: 3,
            ..Default::default()
        };
        kept.laplacian_smooth(&all(&cube), &options).unwrap();
        assert!((volume(&kept) - 8.0).abs() < 1e-3, "{}", volume(&kept));
        let mut shrunk = cube.clone();
        let options = LaplacianSmoothOptions {
            preserve_volume: false,
            ..options
        };
        shrunk.laplacian_smooth(&all(&cube), &options).unwrap();
        assert!(volume(&shrunk) < 7.0, "{}", volume(&shrunk));
    }
    // A noisy sphere gets smoother while keeping its volume.
    let noisy = noisy_sphere();
    let mut mesh = noisy.clone();
    let options = LaplacianSmoothOptions {
        iterations: 2,
        ..Default::default()
    };
    mesh.laplacian_smooth(&all(&noisy), &options).unwrap();
    assert!(
        roughness(&mesh) < roughness(&noisy) * 0.6,
        "{} {}",
        roughness(&mesh),
        roughness(&noisy)
    );
    let (before, after) = (volume(&noisy), volume(&mesh));
    assert!((after - before).abs() < before * 1e-3, "{before} {after}");
    assert_only_positions_changed(&noisy, &mesh);
    // Uniform smoothing also smooths the sphere.
    let mut mesh = noisy.clone();
    mesh.smooth_vertices(&all(&noisy), &SmoothVerticesOptions::default())
        .unwrap();
    assert!(roughness(&mesh) < roughness(&noisy));
}

#[test]
fn modifier_variants_scale_by_weights_and_leave_the_source_alone() {
    let base = bump();
    let options = SmoothVerticesOptions::default();
    let full = base.smoothed(None, &options).unwrap();
    let mut edited = base.clone();
    edited.smooth_vertices(&all(&base), &options).unwrap();
    assert_eq!(full, edited);
    assert_eq!(base, bump());
    let half = base.smoothed(Some(&[0.5; 25]), &options).unwrap();
    for v in 0..25 {
        let expected = base.positions[v].lerp(full.positions[v], 0.5);
        assert!(half.positions[v].distance(expected) < 1e-6);
    }
    let none = base.smoothed(Some(&[0.0; 25]), &options).unwrap();
    assert_eq!(none, base);
    // A weight layer drives the influence (here 0 at x = 0, 1 at x = 4).
    let layer = base.weight_layer("mask").unwrap().weights.clone();
    let masked = base.smoothed(Some(&layer), &options).unwrap();
    assert_eq!(masked.positions[10], base.positions[10]);
    assert_only_positions_changed(&base, &masked);

    let laplacian = LaplacianSmoothOptions::default();
    let smoothed = base.laplacian_smoothed(None, &laplacian).unwrap();
    assert!(smoothed.positions[CENTRE as usize].y < 1.0);
    let still = base
        .laplacian_smoothed(Some(&[0.0; 25]), &laplacian)
        .unwrap();
    assert_eq!(still, base);
    let mut half_weights = vec![0.0; 25];
    half_weights[CENTRE as usize] = 0.5;
    let partial = base
        .laplacian_smoothed(Some(&half_weights), &laplacian)
        .unwrap();
    let y = partial.positions[CENTRE as usize].y;
    assert!(y > 0.5 && y < 1.0, "{y}");
}

#[test]
fn smoothing_rejects_bad_input_atomically() {
    let base = bump();
    let good = SmoothVerticesOptions::default();
    let cases = [
        (set(&[]), good.clone()),
        (set(&[25]), good.clone()),
        (
            set(&[CENTRE]),
            SmoothVerticesOptions {
                factor: f32::NAN,
                ..good.clone()
            },
        ),
        (
            set(&[CENTRE]),
            SmoothVerticesOptions {
                factor: 11.0,
                ..good.clone()
            },
        ),
        (
            set(&[CENTRE]),
            SmoothVerticesOptions {
                iterations: 1001,
                ..good.clone()
            },
        ),
    ];
    for (vertices, options) in cases {
        let mut mesh = base.clone();
        assert!(mesh.smooth_vertices(&vertices, &options).is_err());
        assert_eq!(mesh, base);
    }
    for lambda in [-1.0, f32::NAN, 1001.0] {
        let mut mesh = base.clone();
        let options = LaplacianSmoothOptions {
            lambda,
            ..Default::default()
        };
        assert!(mesh.laplacian_smooth(&set(&[CENTRE]), &options).is_err());
        assert_eq!(mesh, base);
    }
    assert!(base.smoothed(Some(&[1.0; 3]), &good).is_err());
    assert!(base.smoothed(Some(&[f32::NAN; 25]), &good).is_err());
    assert!(
        base.laplacian_smoothed(Some(&[1.0; 3]), &Default::default())
            .is_err()
    );
    // Smoothing a lone triangle by 2/3 collapses it onto its centroid.
    let triangle = Mesh::new(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(3.0, 0.0, 0.0),
            Vec3::new(0.0, 3.0, 0.0),
        ],
        vec![vec![0, 1, 2]],
    );
    let mut mesh = triangle.clone();
    let options = SmoothVerticesOptions {
        factor: 2.0 / 3.0,
        ..Default::default()
    };
    let error = mesh
        .smooth_vertices(&all(&triangle), &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid mesh"), "{error}");
    assert_eq!(mesh, triangle);
}

#[test]
fn smoothing_options_round_trip_through_serde() {
    let options = SmoothVerticesOptions {
        factor: -0.25,
        iterations: 7,
        axes: [true, false, true],
        preserve_boundary: true,
    };
    let json = serde_json::to_string(&options).unwrap();
    assert_eq!(
        serde_json::from_str::<SmoothVerticesOptions>(&json).unwrap(),
        options
    );
    let options = LaplacianSmoothOptions {
        lambda: 3.5,
        iterations: 4,
        preserve_volume: false,
        cotangent_weights: false,
        preserve_boundary: false,
        axes: [false, true, true],
    };
    let json = serde_json::to_string(&options).unwrap();
    assert_eq!(
        serde_json::from_str::<LaplacianSmoothOptions>(&json).unwrap(),
        options
    );
    assert_eq!(
        serde_json::from_str::<LaplacianSmoothOptions>("{}").unwrap(),
        LaplacianSmoothOptions::default()
    );
    let _ = Vec2::ZERO;
}

#[test]
fn too_much_smoothing_is_refused_at_once() {
    // 321 x 321 vertices with rough heights, and settings the panel accepts.
    let n = 321u32;
    let mut state = 7u32;
    let positions = (0..n * n)
        .map(|i| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let height = (state >> 8) as f32 / (1 << 24) as f32;
            Vec3::new((i % n) as f32, height, (i / n) as f32) * 0.01
        })
        .collect();
    let faces = (0..(n - 1) * (n - 1))
        .map(|i| {
            let corner = i % (n - 1) + i / (n - 1) * n;
            vec![corner, corner + n, corner + n + 1, corner + 1]
        })
        .collect();
    let mesh = Mesh::new(positions, faces);
    let options = |lambda: f32, iterations: u32| LaplacianSmoothOptions {
        lambda,
        iterations,
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let error = mesh
        .laplacian_smoothed(None, &options(1000.0, 200))
        .unwrap_err()
        .to_string();
    let seconds = start.elapsed().as_secs_f64();
    println!("refused after {seconds:.3} s");
    assert!(error.contains("take too long"), "{error}");
    // Working until the budget runs out took 12 s here.
    assert!(seconds < 4.0, "{seconds} s");
    // One pass at full strength is still fine.
    mesh.laplacian_smoothed(None, &options(1000.0, 1)).unwrap();
}
