//! Exact mesh booleans: all three operations on overlapping, nested,
//! coplanar, touching and disjoint operands, closed manifold output with
//! consistent winding, analytic volumes, attribute transfer, invalid input
//! and option serialization.
use std::collections::BTreeMap;
use supersolid_core::{
    BooleanOperation, BooleanOptions, EmptyResult, Mat4, Mesh, Primitive, Vec2, Vec3,
};

const OPERATIONS: [BooleanOperation; 3] = [
    BooleanOperation::Union,
    BooleanOperation::Intersect,
    BooleanOperation::Difference,
];

/// Every edge is used exactly twice, once in each direction (so the winding
/// is consistent), and every vertex has a single fan of faces.
fn assert_closed_manifold(mesh: &Mesh) {
    let mut directed: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for face in &mesh.faces {
        for k in 0..face.len() {
            *directed
                .entry((face[k], face[(k + 1) % face.len()]))
                .or_default() += 1;
        }
    }
    for (&(a, b), &count) in &directed {
        assert_eq!(count, 1, "edge {a}-{b} used {count} times in one direction");
        assert_eq!(directed.get(&(b, a)), Some(&1), "edge {a}-{b} is open");
    }
    let mut fans: BTreeMap<u32, BTreeMap<u32, u32>> = BTreeMap::new();
    for face in &mesh.faces {
        let n = face.len();
        for k in 0..n {
            let previous = fans
                .entry(face[k])
                .or_default()
                .insert(face[(k + n - 1) % n], face[(k + 1) % n]);
            assert!(previous.is_none(), "vertex {} repeats a wedge", face[k]);
        }
    }
    for (vertex, next) in fans {
        let start = *next.keys().next().unwrap();
        let mut current = start;
        let mut steps = 0;
        loop {
            current = next[&current];
            steps += 1;
            if current == start || steps > next.len() {
                break;
            }
        }
        assert_eq!(steps, next.len(), "vertex {vertex} is non-manifold");
    }
    let used: std::collections::BTreeSet<u32> = mesh.faces.iter().flatten().copied().collect();
    assert_eq!(used.len(), mesh.positions.len(), "unused vertices");
}

fn signed_volume(mesh: &Mesh) -> f64 {
    mesh.triangles()
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|v| mesh.positions[v as usize].as_dvec3());
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

/// Number of connected components (by shared vertices).
fn components(mesh: &Mesh) -> usize {
    let mut parent: Vec<usize> = (0..mesh.positions.len()).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for face in &mesh.faces {
        for w in face.windows(2) {
            let (a, b) = (
                find(&mut parent, w[0] as usize),
                find(&mut parent, w[1] as usize),
            );
            parent[a] = b;
        }
    }
    (0..parent.len())
        .filter(|&v| find(&mut parent, v) == v)
        .count()
}

/// Area of a flat face.
fn face_area(mesh: &Mesh, face: usize) -> f32 {
    let points: Vec<Vec3> = mesh.faces[face]
        .iter()
        .map(|&v| mesh.positions[v as usize])
        .collect();
    let mut area = Vec3::ZERO;
    for pair in points[1..].windows(2) {
        area += (pair[0] - points[0]).cross(pair[1] - points[0]);
    }
    area.length() * 0.5
}

fn placed(mesh: &Mesh, transform: Mat4) -> Mesh {
    let mut out = Mesh::default();
    out.append(mesh, transform).unwrap();
    out
}

/// The cube primitive spans [-1, 1] on every axis.
fn cube_at(min: Vec3, max: Vec3) -> Mesh {
    let centre = (min + max) * 0.5;
    let half = (max - min) * 0.5;
    placed(
        &Mesh::primitive(Primitive::Cube),
        Mat4::from_translation(centre) * Mat4::from_scale(half),
    )
}

/// A closed UV sphere of `segments` x `rings` (quads and two triangle fans).
fn sphere(segments: u32, rings: u32, radius: f32, centre: Vec3) -> Mesh {
    let mut positions = vec![centre + Vec3::Y * radius];
    for ring in 1..rings {
        let theta = std::f32::consts::PI * ring as f32 / rings as f32;
        for segment in 0..segments {
            let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
            positions.push(
                centre
                    + radius
                        * Vec3::new(
                            theta.sin() * phi.cos(),
                            theta.cos(),
                            theta.sin() * phi.sin(),
                        ),
            );
        }
    }
    let south = positions.len() as u32;
    positions.push(centre - Vec3::Y * radius);
    let mut faces = Vec::new();
    for s in 0..segments {
        let n = (s + 1) % segments;
        faces.push(vec![0, 1 + n, 1 + s]);
        for r in 0..rings - 2 {
            let row = 1 + r * segments;
            faces.push(vec![
                row + s,
                row + n,
                row + segments + n,
                row + segments + s,
            ]);
        }
        let last = 1 + (rings - 2) * segments;
        faces.push(vec![south, last + s, last + n]);
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    mesh
}

fn run(a: &Mesh, b: &Mesh, operation: BooleanOperation) -> Mesh {
    let result = a
        .boolean(b, operation, &BooleanOptions::default())
        .unwrap_or_else(|e| panic!("{operation:?} failed: {e:#}"));
    result.validate().unwrap();
    assert_closed_manifold(&result);
    result
}

/// Within 1e-4 of `expected`, relative to it, or to `floor` when that is
/// larger (for results much smaller than the operands).
fn assert_close_to(actual: f64, expected: f64, floor: f64, what: &str) {
    let tolerance = 1.0e-4 * expected.abs().max(floor).max(1.0e-6);
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: volume {actual}, expected {expected}"
    );
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    assert_close_to(actual, expected, 0.0, what);
}

/// Union, intersection and difference volumes against `intersection`,
/// the analytic (or reference) volume of the overlap.
fn check_volumes(a: &Mesh, b: &Mesh, intersection: f64) -> [Mesh; 3] {
    let (va, vb) = (signed_volume(a), signed_volume(b));
    let union = run(a, b, BooleanOperation::Union);
    let intersect = run(a, b, BooleanOperation::Intersect);
    let difference = run(a, b, BooleanOperation::Difference);
    let floor = 0.01 * (va + vb);
    let union_volume = signed_volume(&union);
    assert_close_to(union_volume, va + vb - intersection, floor, "union");
    assert_close_to(signed_volume(&intersect), intersection, floor, "intersect");
    let difference_volume = signed_volume(&difference);
    assert_close_to(difference_volume, va - intersection, floor, "difference");
    [union, intersect, difference]
}

#[test]
fn overlapping_cubes() {
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    let b = cube_at(Vec3::new(0.0, -0.5, -0.75), Vec3::new(2.0, 1.5, 1.25));
    let [union, intersect, difference] = check_volumes(&a, &b, 1.0 * 1.5 * 1.75);
    for mesh in [&union, &intersect, &difference] {
        assert_eq!(components(mesh), 1);
    }
    // Faces no cut crosses keep their quads.
    assert!(union.faces.iter().any(|f| f.len() == 4));
    // The other order gives the same volumes.
    let reversed = run(&b, &a, BooleanOperation::Difference);
    assert_close(signed_volume(&reversed), 8.0 - 2.625, "reversed difference");
}

#[test]
fn rotated_cubes_satisfy_inclusion_exclusion() {
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    let b = placed(
        &Mesh::primitive(Primitive::Cube),
        Mat4::from_translation(Vec3::new(0.9, 0.7, 0.4))
            * Mat4::from_axis_angle(Vec3::new(1.0, 2.0, 0.5).normalize(), 0.6)
            * Mat4::from_scale(Vec3::splat(0.8)),
    );
    let intersect = run(&a, &b, BooleanOperation::Intersect);
    let reference = signed_volume(&intersect);
    assert!(reference > 0.1);
    check_volumes(&a, &b, reference);
}

#[test]
fn cube_and_sphere() {
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    // Radius 1.3 leaves the cube's edges outside the sphere (a frame); 1.55
    // swallows the edges and leaves only the eight corners.
    for (radius, pieces) in [(1.3, 1), (1.55, 8)] {
        let b = placed(
            &Mesh::primitive(Primitive::Sphere),
            Mat4::from_scale(Vec3::splat(radius)),
        );
        let intersect = run(&a, &b, BooleanOperation::Intersect);
        let reference = signed_volume(&intersect);
        // The overlap is smaller than both, larger than the inscribed sphere.
        assert!(reference < 8.0 && reference < signed_volume(&b));
        assert!(reference > 4.0 / 3.0 * std::f64::consts::PI);
        let [union, _, difference] = check_volumes(&a, &b, reference);
        assert_eq!(components(&difference), pieces);
        assert_eq!(components(&union), 1);
    }
}

#[test]
fn spheres_and_a_cylinder_with_ngon_caps() {
    let a = sphere(24, 12, 1.0, Vec3::ZERO);
    let b = sphere(20, 10, 0.8, Vec3::new(0.7, 0.31, 0.23));
    let reference = signed_volume(&run(&a, &b, BooleanOperation::Intersect));
    check_volumes(&a, &b, reference);
    let cylinder = placed(
        &Mesh::primitive(Primitive::Cylinder),
        Mat4::from_translation(Vec3::new(0.1, 0.2, 0.05))
            * Mat4::from_scale(Vec3::new(0.5, 1.5, 0.5)),
    );
    assert!(cylinder.faces.iter().any(|f| f.len() > 4));
    let reference = signed_volume(&run(&a, &cylinder, BooleanOperation::Intersect));
    let [_, _, difference] = check_volumes(&a, &cylinder, reference);
    // A cylinder through the whole sphere drills a tunnel: one component.
    assert_eq!(components(&difference), 1);
}

#[test]
fn nested_cubes() {
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    let b = cube_at(Vec3::splat(-0.5), Vec3::splat(0.5));
    let [union, intersect, difference] = check_volumes(&a, &b, 1.0);
    assert_eq!(union.faces.len(), 6);
    assert_eq!(intersect.faces.len(), 6);
    // The difference is a box with a closed cavity.
    assert_eq!(difference.faces.len(), 12);
    assert_eq!(components(&difference), 2);
    // Swapped: carving the big cube out of the small one leaves nothing.
    let error = b
        .boolean(&a, BooleanOperation::Difference, &BooleanOptions::default())
        .unwrap_err();
    assert!(format!("{error:#}").contains("empty"), "{error:#}");
    assert!(error.is::<EmptyResult>());
}

#[test]
fn cubes_sharing_face_planes() {
    // B shares A's four side planes in y and z and overlaps half of A.
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    let b = cube_at(Vec3::new(0.0, -1.0, -1.0), Vec3::new(2.0, 1.0, 1.0));
    let [union, intersect, difference] = check_volumes(&a, &b, 4.0);
    for mesh in [&union, &intersect, &difference] {
        assert_eq!(components(mesh), 1);
        // Coplanar overlaps are kept once: every face is axis aligned and
        // the box has exactly the expected extent.
        let (min, max) = mesh.positions.iter().fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(lo, hi), &p| (lo.min(p), hi.max(p)),
        );
        assert_eq!((min.y, min.z, max.y, max.z), (-1.0, -1.0, 1.0, 1.0));
    }
    // Identical operands: union and intersection give the cube back, the
    // difference is empty.
    let same = run(&a, &a, BooleanOperation::Union);
    assert_close(signed_volume(&same), 8.0, "self union");
    assert_close(
        signed_volume(&run(&a, &a, BooleanOperation::Intersect)),
        8.0,
        "self intersect",
    );
    assert!(
        a.boolean(&a, BooleanOperation::Difference, &BooleanOptions::default())
            .is_err()
    );
    // Partially overlapping coplanar faces in all three axes.
    let c = cube_at(Vec3::new(0.0, 0.0, -1.0), Vec3::new(2.0, 2.0, 1.0));
    check_volumes(&a, &c, 2.0);
}

#[test]
fn right_angle_rotations_and_float_noise_keep_faces_coincident() {
    // Rotating by 90 degrees leaves rounding noise in the corners; faces that
    // are meant to be coplanar must still be treated as coplanar.
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    for (axis, turns, offset, overlap) in [
        (Vec3::Z, 1.0, Vec3::new(1.0, 0.0, 0.0), 4.0),
        (Vec3::X, 3.0, Vec3::new(0.0, 1.0, 1.0), 2.0),
        (Vec3::Y, 2.0, Vec3::new(0.5, 0.0, 0.0), 6.0),
    ] {
        let mut b = placed(
            &Mesh::primitive(Primitive::Cube),
            Mat4::from_translation(offset)
                * Mat4::from_axis_angle(axis, std::f32::consts::FRAC_PI_2 * turns),
        );
        // Make sure of the noise: move coordinates by one or two units in
        // the last place.
        for (i, p) in b.positions.iter_mut().enumerate() {
            for (k, c) in p.as_mut().iter_mut().enumerate() {
                if *c != 0.0 && (i + k) % 3 != 0 {
                    *c = f32::from_bits(c.to_bits() + 1 + ((i + k) % 2) as u32);
                }
            }
        }
        check_volumes(&a, &b, overlap);
    }
    // A copy nudged by float noise merges back into the original.
    let nudged = placed(&a, Mat4::from_translation(Vec3::splat(1.0e-7)));
    assert_close(
        signed_volume(&run(&a, &nudged, BooleanOperation::Union)),
        8.0,
        "nudged union",
    );
    // Nearly coincident spheres (not snapped) still give valid, closed
    // results with consistent volumes.
    let ball = sphere(24, 12, 1.0, Vec3::ZERO);
    for transform in [
        Mat4::from_translation(Vec3::new(1.0e-5, 0.7e-5, 0.3e-5)),
        Mat4::from_axis_angle(Vec3::new(0.3, 1.0, 0.2).normalize(), 3.0e-4),
    ] {
        let other = placed(&ball, transform);
        let reference = signed_volume(&run(&ball, &other, BooleanOperation::Intersect));
        check_volumes(&ball, &other, reference);
    }
}

#[test]
fn random_placements_stay_closed_and_consistent() {
    let shapes = [
        Mesh::primitive(Primitive::Cube),
        sphere(16, 8, 1.0, Vec3::ZERO),
        Mesh::primitive(Primitive::Cylinder),
        Mesh::primitive(Primitive::Torus),
    ];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32
    };
    for n in 0..24 {
        let a = &shapes[n % 4];
        let axis = Vec3::new(random() - 0.5, random() - 0.5, random() - 0.5).normalize();
        let transform =
            Mat4::from_translation(Vec3::new(random(), random(), random()) * 2.0 - Vec3::ONE)
                * Mat4::from_axis_angle(axis, random() * 6.0)
                * Mat4::from_scale(Vec3::splat(0.5 + random()));
        let b = placed(&shapes[(n / 4) % 4], transform);
        let (va, vb) = (signed_volume(a), signed_volume(&b));
        let mut volumes = [0.0; 3];
        for (slot, operation) in volumes.iter_mut().zip(OPERATIONS) {
            match a.boolean(&b, operation, &BooleanOptions::default()) {
                Ok(result) => {
                    result.validate().unwrap();
                    assert_closed_manifold(&result);
                    *slot = signed_volume(&result);
                }
                Err(error) => {
                    assert!(
                        format!("{error:#}").contains("empty"),
                        "#{n} {operation:?}: {error:#}"
                    );
                }
            }
        }
        let [union, intersect, difference] = volumes;
        let tolerance = 1.0e-4 * (va + vb);
        assert!(
            (union + intersect - va - vb).abs() < tolerance,
            "#{n}: {volumes:?}"
        );
        assert!(
            (difference - (va - intersect)).abs() < tolerance,
            "#{n}: {volumes:?}"
        );
    }
}

#[test]
fn touching_cubes() {
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    // Face to face, offset so the shared face is only partly covered.
    let b = cube_at(Vec3::new(1.0, -0.5, -0.5), Vec3::new(2.0, 1.5, 0.5));
    let union = run(&a, &b, BooleanOperation::Union);
    assert_close(signed_volume(&union), 8.0 + 2.0, "touching union");
    assert_eq!(components(&union), 1);
    let difference = run(&a, &b, BooleanOperation::Difference);
    assert_close(signed_volume(&difference), 8.0, "touching difference");
    assert!(
        a.boolean(&b, BooleanOperation::Intersect, &BooleanOptions::default())
            .is_err()
    );
    // Exactly matching faces merge away completely.
    let c = cube_at(Vec3::new(1.0, -1.0, -1.0), Vec3::new(3.0, 1.0, 1.0));
    let union = run(&a, &c, BooleanOperation::Union);
    assert_close(signed_volume(&union), 16.0, "matching union");
    assert_eq!(union.faces.len(), 10);
}

#[test]
fn disjoint_cubes() {
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    let b = cube_at(Vec3::splat(2.0), Vec3::splat(3.0));
    let union = run(&a, &b, BooleanOperation::Union);
    assert_close(signed_volume(&union), 9.0, "disjoint union");
    assert_eq!(components(&union), 2);
    let difference = run(&a, &b, BooleanOperation::Difference);
    assert_eq!(difference.faces.len(), 6);
    assert_close(signed_volume(&difference), 8.0, "disjoint difference");
    let error = a
        .boolean(&b, BooleanOperation::Intersect, &BooleanOptions::default())
        .unwrap_err();
    assert!(format!("{error:#}").contains("empty"), "{error:#}");
}

#[test]
fn attributes_are_interpolated_and_merged() {
    // A carries a planar UV map, a linear weight layer and one seam along an
    // edge the cut shortens; B carries only a weight layer of its own.
    let mut a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    let planar = |p: Vec3| Vec2::new(p.x * 0.25 + 0.5, p.z * 0.25 + 0.5 + p.y * 0.125);
    let uvs = a
        .faces
        .iter()
        .map(|f| f.iter().map(|&v| planar(a.positions[v as usize])).collect())
        .collect();
    a.attributes.uv_maps = vec![supersolid_core::UvMap {
        name: "UVMap".into(),
        uvs,
    }];
    a.attributes.active_uv_map = 0;
    a.add_weight_layer("x", 0.0).unwrap();
    let weights = a.positions.iter().map(|p| p.x + 1.0).collect();
    a.weight_layer_mut("x").unwrap().weights = weights;
    let find = |p: Vec3| a.positions.iter().position(|&q| q == p).unwrap() as u32;
    let (s0, s1) = (
        find(Vec3::new(-1.0, 1.0, 1.0)),
        find(Vec3::new(1.0, 1.0, 1.0)),
    );
    a.attributes.seams.insert([s0.min(s1), s0.max(s1)]);
    a.validate().unwrap();
    let mut b = cube_at(Vec3::new(0.0, -0.5, -0.75), Vec3::new(2.0, 1.5, 1.25));
    b.attributes.uv_maps.clear();
    b.add_weight_layer("mask", 0.75).unwrap();

    for operation in OPERATIONS {
        let result = run(&a, &b, operation);
        assert_eq!(result.attributes.uv_maps.len(), 1);
        let names: Vec<&str> = result
            .attributes
            .weights
            .iter()
            .map(|l| l.name.as_str())
            .collect();
        assert_eq!(names, ["x", "mask"]);
        let map = &result.attributes.uv_maps[0];
        let x = &result.attributes.weights[0].weights;
        let mut from_a = vec![false; result.positions.len()];
        for (face, uvs) in result.faces.iter().zip(&map.uvs) {
            let is_a = uvs.iter().any(|uv| *uv != Vec2::ZERO);
            for (&v, uv) in face.iter().zip(uvs) {
                let p = result.positions[v as usize];
                if is_a {
                    from_a[v as usize] = true;
                    assert!((*uv - planar(p)).length() < 1.0e-5, "uv {uv} at {p}");
                } else {
                    assert_eq!(*uv, Vec2::ZERO);
                }
            }
        }
        for (v, p) in result.positions.iter().enumerate() {
            if from_a[v] {
                assert!(
                    (x[v] - (p.x + 1.0)).abs() < 1.0e-5,
                    "weight {} at {p}",
                    x[v]
                );
            }
        }
        for &[s, t] in &result.attributes.seams {
            for v in [s, t] {
                let p = result.positions[v as usize];
                assert!(p.y == 1.0 && p.z == 1.0, "seam vertex {p}");
            }
        }
        if operation == BooleanOperation::Difference {
            // The seam is cut at x = 0, where B starts.
            assert_eq!(result.attributes.seams.len(), 1);
            let [s, t] = *result.attributes.seams.iter().next().unwrap();
            let xs = [
                result.positions[s as usize].x,
                result.positions[t as usize].x,
            ];
            assert!(xs.contains(&-1.0) && xs.contains(&0.0), "{xs:?}");
        }
    }
}

#[test]
fn hole_tolerant_handles_an_open_operand() {
    let mut open = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    open.faces.pop();
    open.attributes.uv_maps[0].uvs.pop();
    open.validate().unwrap();
    let inner = cube_at(Vec3::splat(-0.5), Vec3::splat(0.5));
    let options = BooleanOptions {
        hole_tolerant: true,
    };
    let result = inner
        .boolean(&open, BooleanOperation::Intersect, &options)
        .unwrap();
    result.validate().unwrap();
    assert_closed_manifold(&result);
    assert_close(signed_volume(&result), 1.0, "hole tolerant intersect");
}

#[test]
fn open_operands_do_not_depend_on_where_the_test_ray_goes() {
    // A cutter through a plane leaves a clean hole whatever its depth.
    let plane = Mesh::primitive(Primitive::Plane);
    let cylinder = Mesh::primitive(Primitive::Cylinder);
    for depth in [0.05, 0.3, 1.0, 4.0, 40.0] {
        let cutter = placed(&cylinder, Mat4::from_scale(Vec3::new(0.3, depth, 0.3)));
        for flipped in [false, true] {
            let mut plane = plane.clone();
            if flipped {
                plane.faces[0].reverse();
            }
            let result = plane
                .boolean(
                    &cutter,
                    BooleanOperation::Difference,
                    &BooleanOptions::default(),
                )
                .unwrap();
            assert!(
                result.positions.iter().all(|p| p.y == 0.0),
                "depth {depth}: something hangs off the plane"
            );
            let area: f32 = (0..result.faces.len()).map(|f| face_area(&result, f)).sum();
            assert!((3.7..3.75).contains(&area), "depth {depth}: {area}");
        }
    }
    // A box with one triangle missing still tells inside from outside.
    let mut open = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    open.triangulate_faces(&(0..6).collect()).unwrap();
    open.faces.pop();
    open.attributes.uv_maps[0].uvs.pop();
    let inner = cube_at(Vec3::splat(-0.5), Vec3::splat(0.5));
    let result = run(&inner, &open, BooleanOperation::Intersect);
    assert_closed_manifold(&result);
    assert_close(signed_volume(&result), 1.0, "inside a damaged box");
    let outer = cube_at(Vec3::splat(2.0), Vec3::splat(3.0));
    let result = run(&outer, &open, BooleanOperation::Difference);
    assert_close(signed_volume(&result), 1.0, "outside a damaged box");
    // Two holes facing each other: neither ray count could be trusted.
    let bar = cube_at(Vec3::new(-3.0, -0.2, -0.2), Vec3::new(3.0, 0.2, 0.2));
    let result = open
        .boolean(
            &bar,
            BooleanOperation::Difference,
            &BooleanOptions::default(),
        )
        .unwrap();
    assert!(
        result.positions.iter().all(|p| p.x.abs() <= 1.0),
        "the bar is only kept inside the box"
    );
}

#[test]
fn many_loose_open_pieces_are_quick_and_all_cut_alike() {
    // A field of blocks, each with a loose quad through it.
    let field = |n: u32| {
        let (mut blocks, mut quads) = (Mesh::default(), Mesh::default());
        let cube = Mesh::primitive(Primitive::Cube);
        for i in 0..n * n {
            let centre = Vec3::new((i % n) as f32, 0.0, (i / n) as f32);
            let base = blocks.positions.len() as u32;
            let corners = cube.positions.iter().map(|&p| centre + p * 0.25);
            blocks.positions.extend(corners);
            for face in &cube.faces {
                blocks.faces.push(face.iter().map(|v| v + base).collect());
            }
            let base = quads.positions.len() as u32;
            for (x, z) in [(-0.41, -0.36), (-0.41, 0.43), (0.37, 0.43), (0.37, -0.36)] {
                quads.positions.push(centre + Vec3::new(x, 0.05, z));
            }
            quads.faces.push((base..base + 4).collect());
        }
        (blocks, quads)
    };
    // The best of three, as other work on the machine only adds time.
    let cut = |n: u32| {
        let (blocks, quads) = field(n);
        let options = BooleanOptions::default();
        let mut best = f64::INFINITY;
        let mut faces = 0;
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let result = blocks
                .boolean(&quads, BooleanOperation::Difference, &options)
                .unwrap();
            best = best.min(start.elapsed().as_secs_f64());
            faces = result.faces.len();
        }
        println!("{n} x {n} loose pieces: {best} s");
        (faces, best)
    };
    let (single, _) = cut(1);
    let mut times = Vec::new();
    for n in [30, 60, 90] {
        let (faces, seconds) = cut(n);
        assert_eq!(faces, (n * n) as usize * single);
        times.push(seconds);
    }
    // Four times the pieces take about four times as long. Testing every open
    // edge for every piece would take sixteen times. A comparison holds on
    // slow machines, where a limit in seconds does not.
    let growth = times[1] / times[0];
    assert!(growth < 9.0, "{growth} times as long, {times:?}");
}

#[test]
fn small_details_far_from_the_origin_can_be_cut() {
    // Print-bed coordinates in millimetres: a strip of 0.03 mm triangles near
    // (110, 110), cut lengthwise.
    let size = 0.03;
    let columns = 60u32;
    let corner = Vec3::new(110.0, 110.0, 0.0);
    let mut positions = Vec::new();
    for z in [0.0, 1.0] {
        for y in 0..3 {
            for x in 0..=columns {
                positions.push(corner + Vec3::new(x as f32 * size, y as f32 * size, z));
            }
        }
    }
    let row = columns + 1;
    let layer = 3 * row;
    let mut faces = Vec::new();
    for y in 0..2 {
        for x in 0..columns {
            let a = y * row + x;
            for [p, q, r] in [[a, a + 1, a + row + 1], [a, a + row + 1, a + row]] {
                faces.push(vec![p + layer, q + layer, r + layer]);
                faces.push(vec![r, q, p]);
            }
        }
    }
    let mut wall = |a: u32, b: u32| {
        faces.push(vec![a, b, b + layer]);
        faces.push(vec![a, b + layer, a + layer]);
    };
    for x in 0..columns {
        wall(x, x + 1);
        wall(2 * row + x + 1, 2 * row + x);
    }
    for y in 0..2 {
        wall(y * row + columns, (y + 1) * row + columns);
        wall((y + 1) * row, y * row);
    }
    let part = Mesh::new(positions, faces);
    part.validate().unwrap();
    let cutter = placed(
        &cube_at(Vec3::new(-1.0, 0.0111, 0.5), Vec3::new(3.0, 1.0, 2.0)),
        Mat4::from_translation(corner) * Mat4::from_rotation_z(0.01),
    );
    let result = run(&part, &cutter, BooleanOperation::Difference);
    assert_closed_manifold(&result);
}

#[test]
fn a_dense_face_resting_on_a_large_one_is_quick() {
    let cube = cube_at(Vec3::new(-1.0, -2.0, -1.0), Vec3::new(1.0, 0.0, 1.0));
    // A block whose underside is a fine grid, flush with the cube's top.
    let n = 96u32;
    let mut block = Mesh::default();
    let index = |x: u32, z: u32| z * (n + 1) + x;
    for y in [0.0, 1.0] {
        for z in 0..=n {
            for x in 0..=n {
                let at = |i: u32| -0.9 + 1.8 * i as f32 / n as f32;
                block.positions.push(Vec3::new(at(x), y, at(z)));
            }
        }
    }
    let layer = (n + 1) * (n + 1);
    for z in 0..n {
        for x in 0..n {
            let quad = [
                index(x, z),
                index(x + 1, z),
                index(x + 1, z + 1),
                index(x, z + 1),
            ];
            block.faces.push(quad.to_vec());
            block
                .faces
                .push(quad.iter().rev().map(|v| v + layer).collect());
        }
    }
    let mut wall = |a: u32, b: u32| block.faces.push(vec![b, a, a + layer, b + layer]);
    for i in 0..n {
        wall(index(i, 0), index(i + 1, 0));
        wall(index(i + 1, n), index(i, n));
        wall(index(n, i), index(n, i + 1));
        wall(index(0, i + 1), index(0, i));
    }
    block.validate().unwrap();
    let start = std::time::Instant::now();
    let union = run(&cube, &block, BooleanOperation::Union);
    let seconds = start.elapsed().as_secs_f64();
    println!("union in {seconds:.3} s");
    // Testing every piece against every triangle took over 2.5 s here.
    assert!(seconds < 2.0, "{seconds} s");
    assert_closed_manifold(&union);
    assert_close(signed_volume(&union), 8.0 + 1.8 * 1.8, "resting union");
    // The shared area is gone from both.
    assert!(!(0..union.faces.len()).any(|f| {
        let face = &union.faces[f];
        let centre = face
            .iter()
            .map(|&v| union.positions[v as usize])
            .sum::<Vec3>()
            / face.len() as f32;
        centre.y == 0.0 && centre.abs().max_element() < 0.89
    }));
}

#[test]
fn invalid_operands_are_rejected() {
    let a = cube_at(Vec3::splat(-1.0), Vec3::splat(1.0));
    let options = BooleanOptions::default();
    let empty = Mesh::default();
    let error = a
        .boolean(&empty, BooleanOperation::Union, &options)
        .unwrap_err();
    assert!(format!("{error:#}").contains("second"), "{error:#}");
    let error = empty
        .boolean(&a, BooleanOperation::Union, &options)
        .unwrap_err();
    assert!(format!("{error:#}").contains("first"), "{error:#}");
    let mut broken = a.clone();
    broken.faces[0][0] = 99;
    assert!(
        broken
            .boolean(&a, BooleanOperation::Union, &options)
            .is_err()
    );
    let mut nan = a.clone();
    nan.positions[0].x = f32::NAN;
    assert!(a.boolean(&nan, BooleanOperation::Union, &options).is_err());
    // Operands over the triangle limit (quads count twice) are refused.
    let dense = sphere(450, 226, 1.0, Vec3::ZERO);
    let error = a
        .boolean(&dense, BooleanOperation::Union, &options)
        .unwrap_err();
    assert!(format!("{error:#}").contains("200000"), "{error:#}");
    // The operands are never modified.
    assert_eq!(a, cube_at(Vec3::splat(-1.0), Vec3::splat(1.0)));
}

#[test]
fn options_round_trip_through_serde() {
    let options = BooleanOptions {
        hole_tolerant: true,
    };
    let json = serde_json::to_string(&options).unwrap();
    assert_eq!(
        serde_json::from_str::<BooleanOptions>(&json).unwrap(),
        options
    );
    assert_eq!(
        serde_json::from_str::<BooleanOptions>("{}").unwrap(),
        BooleanOptions::default()
    );
    assert_eq!(BooleanOperation::default(), BooleanOperation::Difference);
    for (operation, name) in
        OPERATIONS
            .into_iter()
            .zip(["\"union\"", "\"intersect\"", "\"difference\""])
    {
        assert_eq!(serde_json::to_string(&operation).unwrap(), name);
        assert_eq!(
            serde_json::from_str::<BooleanOperation>(name).unwrap(),
            operation
        );
    }
}
