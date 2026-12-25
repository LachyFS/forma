//! Proportional editing: falloff curves, weights and blended transforms.
use std::collections::BTreeSet;
use supersolid_core::{Mat4, Mesh, ProportionalFalloff, Vec3};

const DETERMINISTIC: [ProportionalFalloff; 7] = [
    ProportionalFalloff::Smooth,
    ProportionalFalloff::Sphere,
    ProportionalFalloff::Root,
    ProportionalFalloff::InverseSquare,
    ProportionalFalloff::Sharp,
    ProportionalFalloff::Linear,
    ProportionalFalloff::Constant,
];

/// An `n` x `n` grid of unit quads on XZ, starting at the origin and running
/// along +X and -Z, raised to height `y`.
fn grid_at(n: u32, y: f32) -> (Vec<Vec3>, Vec<Vec<u32>>) {
    let mut positions = Vec::new();
    for z in 0..=n {
        for x in 0..=n {
            positions.push(Vec3::new(x as f32, y, -(z as f32)));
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
    (positions, faces)
}

fn grid(n: u32) -> Mesh {
    let (positions, faces) = grid_at(n, 0.0);
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    mesh.add_weight_layer("mask", 0.25).unwrap();
    mesh
}

/// Two disjoint 4 x 4 grids, the second hovering 0.5 above the first.
fn two_parts() -> Mesh {
    let (mut positions, mut faces) = grid_at(4, 0.0);
    let (upper, upper_faces) = grid_at(4, 0.5);
    let offset = positions.len() as u32;
    positions.extend(upper);
    faces.extend(
        upper_faces
            .into_iter()
            .map(|face| face.into_iter().map(|v| v + offset).collect()),
    );
    Mesh::new(positions, faces)
}

fn set(vertices: &[u32]) -> BTreeSet<u32> {
    vertices.iter().copied().collect()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1.0e-5
}

#[test]
fn falloff_curves_match_blender_endpoints_midpoints_and_monotonicity() {
    let s = 0.5_f32;
    let expected_midpoints = [
        3.0 * s * s - 2.0 * s * s * s,
        (2.0 * s - s * s).sqrt(),
        s.sqrt(),
        s * (2.0 - s),
        s * s,
        s,
        1.0,
    ];
    for (falloff, midpoint) in DETERMINISTIC.into_iter().zip(expected_midpoints) {
        assert_eq!(falloff.evaluate(0.0), 1.0, "{falloff:?} at 0");
        let end = if falloff == ProportionalFalloff::Constant {
            1.0
        } else {
            0.0
        };
        assert!(close(falloff.evaluate(1.0), end), "{falloff:?} at 1");
        assert!(close(falloff.evaluate(0.5), midpoint), "{falloff:?} at 0.5");
        assert_eq!(falloff.evaluate(1.0001), 0.0, "{falloff:?} beyond 1");
        assert_eq!(falloff.evaluate(f32::INFINITY), 0.0);
        assert_eq!(falloff.evaluate(f32::NAN), 0.0);
        assert_eq!(falloff.evaluate(-3.0), 1.0, "{falloff:?} below 0");
        let mut previous = f32::INFINITY;
        for step in 0..=1000 {
            let value = falloff.evaluate(step as f32 / 1000.0);
            assert!((0.0..=1.0).contains(&value), "{falloff:?} out of range");
            assert!(value <= previous + 1.0e-6, "{falloff:?} increases");
            previous = value;
        }
        // Per-vertex evaluation matches for every deterministic curve.
        assert_eq!(falloff.evaluate_at(0.3, 17), falloff.evaluate(0.3));
    }
    // Relative shapes near the selection (t = 0.25): Sphere is fullest, then
    // Inverse Square, Root, Smooth and Linear, with Sharp lowest.
    let at = |f: ProportionalFalloff| f.evaluate(0.25);
    assert!(at(ProportionalFalloff::Sphere) > at(ProportionalFalloff::InverseSquare));
    assert!(at(ProportionalFalloff::InverseSquare) > at(ProportionalFalloff::Root));
    assert!(at(ProportionalFalloff::Root) > at(ProportionalFalloff::Smooth));
    assert!(at(ProportionalFalloff::Smooth) > at(ProportionalFalloff::Linear));
    assert!(at(ProportionalFalloff::Linear) > at(ProportionalFalloff::Sharp));
    assert_eq!(ProportionalFalloff::default(), ProportionalFalloff::Smooth);
}

#[test]
fn random_falloff_is_deterministic_bounded_and_varies_per_vertex() {
    let random = ProportionalFalloff::Random(7);
    let values: Vec<f32> = (0..64).map(|v| random.evaluate_at(0.25, v)).collect();
    for &value in &values {
        assert!(
            (0.0..=0.75).contains(&value),
            "{value} exceeds the linear cap"
        );
    }
    let distinct: BTreeSet<u32> = values.iter().map(|v| v.to_bits()).collect();
    assert!(distinct.len() > 60, "noise should differ between vertices");
    let again: Vec<f32> = (0..64).map(|v| random.evaluate_at(0.25, v)).collect();
    assert_eq!(values, again);
    let other: Vec<f32> = (0..64)
        .map(|v| ProportionalFalloff::Random(8).evaluate_at(0.25, v))
        .collect();
    assert_ne!(values, other, "the seed changes the noise");
    assert_eq!(random.evaluate_at(1.5, 3), 0.0);
    assert_eq!(random.evaluate_at(1.0, 3), 0.0);
    assert_eq!(random.evaluate(f32::NAN), 0.0);
    let mean = values.iter().sum::<f32>() / values.len() as f32 / 0.75;
    assert!((0.3..0.7).contains(&mean), "noise mean {mean}");
}

#[test]
fn weights_follow_straight_line_distance_up_to_the_radius() {
    let mesh = grid(8);
    let radius = 3.5;
    let weights = mesh
        .proportional_weights(&set(&[0]), radius, ProportionalFalloff::Linear, false, None)
        .unwrap();
    assert_eq!(weights.len(), mesh.positions.len());
    assert_eq!(weights[0], 1.0);
    let mut affected = 0;
    for (vertex, (&weight, position)) in weights.iter().zip(&mesh.positions).enumerate() {
        let distance = position.length();
        let expected = if distance <= radius {
            1.0 - distance / radius
        } else {
            0.0
        };
        assert!(
            close(weight, expected),
            "vertex {vertex}: {weight} vs {expected}"
        );
        affected += usize::from(weight > 0.0);
    }
    // Lattice points strictly inside a quarter circle of radius 3.5.
    assert_eq!(affected, 13);

    // A selection's own vertices are always fully weighted and the nearest
    // selected vertex wins.
    let weights = mesh
        .proportional_weights(&set(&[0, 8]), 2.0, ProportionalFalloff::Smooth, false, None)
        .unwrap();
    assert_eq!((weights[0], weights[8]), (1.0, 1.0));
    assert!(close(weights[1], ProportionalFalloff::Smooth.evaluate(0.5)));
    assert!(close(weights[7], ProportionalFalloff::Smooth.evaluate(0.5)));
    assert_eq!(weights[4], 0.0);
}

#[test]
fn connected_only_ignores_disjoint_parts_and_measures_along_edges() {
    let mesh = two_parts();
    let upper = 25;
    let radius = 5.0;
    let free = mesh
        .proportional_weights(&set(&[0]), radius, ProportionalFalloff::Linear, false, None)
        .unwrap();
    let connected = mesh
        .proportional_weights(&set(&[0]), radius, ProportionalFalloff::Linear, true, None)
        .unwrap();
    // The hovering part is within reach in space but not along edges.
    assert!(close(free[upper], 0.9));
    assert!(free[upper..].iter().filter(|&&w| w > 0.0).count() > 10);
    assert!(connected[upper..].iter().all(|&w| w == 0.0));
    // Along edges the diagonal vertex (2, 0, -2) is 4 away, not 2.83.
    let diagonal = 2 * 5 + 2;
    assert!(close(free[diagonal], 1.0 - 8.0_f32.sqrt() / radius));
    assert!(close(connected[diagonal], 1.0 - 4.0 / radius));
    // Anything farther than the radius along edges is cut off.
    let far = 3 * 5 + 3;
    assert!(free[far] > 0.0);
    assert_eq!(connected[far], 0.0);
    // Selecting in both parts reaches both.
    let both = mesh
        .proportional_weights(
            &set(&[0, upper as u32]),
            1.5,
            ProportionalFalloff::Linear,
            true,
            None,
        )
        .unwrap();
    assert!(close(both[1], 1.0 - 1.0 / 1.5));
    assert!(close(both[upper + 1], 1.0 - 1.0 / 1.5));
}

#[test]
fn projected_distances_ignore_depth_along_the_view() {
    let mesh = grid(4);
    // Looking along -Z, the column above vertex 0 projects onto it.
    let view = Some(Vec3::new(0.0, 0.0, -2.0));
    for connected in [false, true] {
        let weights = mesh
            .proportional_weights(
                &set(&[0]),
                2.0,
                ProportionalFalloff::Linear,
                connected,
                view,
            )
            .unwrap();
        for z in 0..5 {
            assert_eq!(weights[z * 5], 1.0, "column vertex {}", z * 5);
            assert!(close(weights[z * 5 + 1], 0.5));
            assert_eq!(weights[z * 5 + 2], 0.0);
        }
    }
    // Without projection the column falls off.
    let plain = mesh
        .proportional_weights(&set(&[0]), 2.0, ProportionalFalloff::Linear, false, None)
        .unwrap();
    assert!(close(plain[5], 0.5));
    assert_eq!(plain[10], 0.0);
}

#[test]
fn many_selected_vertices_match_a_brute_force_search() {
    // A jittered grid with a scattered selection exercises the spatial tree.
    let mut mesh = grid(30);
    for (i, position) in mesh.positions.iter_mut().enumerate() {
        let hash = (i as u32).wrapping_mul(2_654_435_761);
        position.y = (hash >> 16) as f32 / 65_536.0 - 0.5;
        position.x += ((hash & 0xff) as f32 / 255.0 - 0.5) * 0.3;
    }
    let selected: BTreeSet<u32> = (0..mesh.positions.len() as u32)
        .filter(|v| v % 37 == 0 || v % 53 == 0)
        .collect();
    let radius = 1.7;
    let weights = mesh
        .proportional_weights(&selected, radius, ProportionalFalloff::Sharp, false, None)
        .unwrap();
    for (vertex, &weight) in weights.iter().enumerate() {
        let nearest = selected
            .iter()
            .map(|&s| mesh.positions[s as usize].distance(mesh.positions[vertex]))
            .fold(f32::INFINITY, f32::min);
        let expected = if selected.contains(&(vertex as u32)) {
            1.0
        } else {
            ProportionalFalloff::Sharp.evaluate(nearest / radius)
        };
        assert!(
            close(weight, expected),
            "vertex {vertex}: {weight} vs {expected}"
        );
    }
}

#[test]
fn large_meshes_stay_fast_with_a_small_radius() {
    let mesh = grid(300);
    let centre = 150 * 301 + 150;
    for connected in [false, true] {
        let weights = mesh
            .proportional_weights(
                &set(&[centre]),
                2.5,
                ProportionalFalloff::Smooth,
                connected,
                None,
            )
            .unwrap();
        let affected = weights.iter().filter(|&&w| w > 0.0).count();
        // Euclidean: lattice points within 2.5 (21); along edges, the
        // Manhattan diamond of radius 2 (13).
        assert_eq!(affected, if connected { 13 } else { 21 });
    }
}

#[test]
fn transform_blends_each_vertex_by_its_weight() {
    let mut mesh = grid(4);
    let before = mesh.clone();
    let weights = mesh
        .proportional_weights(&set(&[12]), 2.0, ProportionalFalloff::Linear, false, None)
        .unwrap();
    mesh.apply_proportional_transform(&weights, Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0)))
        .unwrap();
    for (vertex, (after, original)) in mesh.positions.iter().zip(&before.positions).enumerate() {
        assert!(close(after.y, 2.0 * weights[vertex]), "vertex {vertex}");
        assert_eq!((after.x, after.z), (original.x, original.z));
    }
    assert_eq!(mesh.positions[12].y, 2.0);
    assert_eq!(mesh.positions[0], before.positions[0]);
    assert_eq!(mesh.faces, before.faces);
    assert_eq!(mesh.attributes, before.attributes);
    mesh.validate().unwrap();

    // Rotation about a pivot: weight 1 rotates fully, weight 0 stays, and a
    // fractional weight lands on the chord between the two.
    let mut mesh = grid(4);
    let pivot = Vec3::new(2.0, 0.0, -2.0);
    let rotation = Mat4::from_translation(pivot)
        * Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2)
        * Mat4::from_translation(-pivot);
    let mut weights = vec![0.0; mesh.positions.len()];
    weights[0] = 1.0;
    weights[4] = 0.5;
    weights[24] = -1.0;
    mesh.apply_proportional_transform(&weights, rotation)
        .unwrap();
    let full = rotation.transform_point3(before.positions[0]);
    assert!(mesh.positions[0].distance(full) < 1.0e-5);
    let half = (before.positions[4] + rotation.transform_point3(before.positions[4])) * 0.5;
    assert!(mesh.positions[4].distance(half) < 1.0e-5);
    let back = before.positions[24] * 2.0 - rotation.transform_point3(before.positions[24]);
    assert!(mesh.positions[24].distance(back) < 1.0e-5);
    assert_eq!(mesh.positions[12], before.positions[12]);
}

#[test]
fn invalid_input_is_rejected_without_changing_the_mesh() {
    let mesh = grid(2);
    let linear = ProportionalFalloff::Linear;
    let weights = |selected: &[u32], radius: f32, view: Option<Vec3>| {
        mesh.proportional_weights(&set(selected), radius, linear, false, view)
    };
    assert!(weights(&[], 1.0, None).is_err());
    assert!(weights(&[9], 1.0, None).is_err());
    for radius in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert!(weights(&[0], radius, None).is_err(), "radius {radius}");
    }
    assert!(weights(&[0], 1.0, Some(Vec3::ZERO)).is_err());
    assert!(weights(&[0], 1.0, Some(Vec3::new(f32::NAN, 0.0, 1.0))).is_err());

    let mut broken = mesh.clone();
    broken.positions[3].x = f32::NAN;
    assert!(
        broken
            .proportional_weights(&set(&[0]), 1.0, linear, false, None)
            .is_err()
    );
    let mut dangling = mesh.clone();
    dangling.faces.push(vec![0, 1, 40]);
    assert!(
        dangling
            .proportional_weights(&set(&[0]), 1.0, linear, true, None)
            .is_err()
    );

    let mut target = mesh.clone();
    let ones = vec![1.0; target.positions.len()];
    let shift = Mat4::from_translation(Vec3::X);
    assert!(
        target
            .apply_proportional_transform(&ones[1..], shift)
            .is_err()
    );
    let mut nan = ones.clone();
    nan[4] = f32::NAN;
    assert!(target.apply_proportional_transform(&nan, shift).is_err());
    let infinite = Mat4::from_translation(Vec3::new(f32::INFINITY, 0.0, 0.0));
    assert!(
        target
            .apply_proportional_transform(&ones, infinite)
            .is_err()
    );
    // Only the last vertex leaves the coordinate range; nothing moves.
    let mut huge = vec![0.0; target.positions.len()];
    huge[0] = 1.0;
    huge[8] = 2.0e8;
    assert!(target.apply_proportional_transform(&huge, shift).is_err());
    assert_eq!(target, mesh);
}

#[test]
fn falloff_round_trips_through_serde() {
    let all = DETERMINISTIC
        .into_iter()
        .chain([ProportionalFalloff::Random(42)])
        .collect::<Vec<_>>();
    for falloff in &all {
        let json = serde_json::to_string(falloff).unwrap();
        assert_eq!(
            serde_json::from_str::<ProportionalFalloff>(&json).unwrap(),
            *falloff
        );
    }
    assert_eq!(
        serde_json::to_string(&ProportionalFalloff::InverseSquare).unwrap(),
        "\"inverse_square\""
    );
    assert_eq!(
        serde_json::to_string(&ProportionalFalloff::Random(3)).unwrap(),
        "{\"random\":3}"
    );
}
