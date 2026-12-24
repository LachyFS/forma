//! Loop cut and bridge edge loops: topology, winding, positions,
//! attributes, options and atomic failure.
use std::collections::{BTreeMap, BTreeSet};
use supersolid_core::{
    BridgeConnect, BridgeOptions, LoopCutOptions, Mat4, Mesh, MeshElement, MeshSelection,
    MeshTopology, Primitive, SelectNonManifoldOptions, Vec2, Vec3,
};

/// An `nx` by `nz` grid of unit quads on XZ facing +Y with UV = (x, -z) and
/// a weight layer `mask` = x / 2. Vertex (x, z) is `z * (nx + 1) + x`.
fn grid(nx: u32, nz: u32) -> Mesh {
    let w = nx + 1;
    let mut positions = Vec::new();
    for z in 0..=nz {
        for x in 0..=nx {
            positions.push(Vec3::new(x as f32, 0.0, -(z as f32)));
        }
    }
    let mut faces = Vec::new();
    for z in 0..nz {
        for x in 0..nx {
            let i = z * w + x;
            faces.push(vec![i, i + 1, i + w + 1, i + w]);
        }
    }
    let mut mesh = Mesh::new(positions, faces);
    add_linear_attributes(&mut mesh);
    mesh
}

fn add_linear_attributes(mesh: &mut Mesh) {
    mesh.remove_uv_map("UVMap");
    mesh.remove_weight_layer("mask");
    mesh.add_uv_map("UVMap").unwrap();
    let uvs: Vec<Vec<Vec2>> = mesh
        .faces
        .iter()
        .map(|f| {
            f.iter()
                .map(|&v| {
                    let p = mesh.positions[v as usize];
                    Vec2::new(p.x, -p.z)
                })
                .collect()
        })
        .collect();
    mesh.uv_map_mut("UVMap").unwrap().uvs = uvs;
    mesh.add_weight_layer("mask", 0.0).unwrap();
    let weights: Vec<f32> = mesh.positions.iter().map(|p| p.x * 0.5).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
    mesh.validate().unwrap();
}

fn assert_linear_uvs(mesh: &Mesh) {
    let map = mesh.uv_map("UVMap").expect("UV map kept");
    assert_eq!(map.uvs.len(), mesh.faces.len());
    for (face, vertices) in mesh.faces.iter().enumerate() {
        assert_eq!(map.uvs[face].len(), vertices.len());
        for (k, &v) in vertices.iter().enumerate() {
            let p = mesh.positions[v as usize];
            let expected = Vec2::new(p.x, -p.z);
            assert!(
                map.uvs[face][k].distance(expected) < 1e-5,
                "face {face} corner {k}: {:?} != {expected:?}",
                map.uvs[face][k]
            );
        }
    }
}

fn assert_linear_weights(mesh: &Mesh) {
    let layer = mesh.weight_layer("mask").expect("weights kept");
    assert_eq!(layer.weights.len(), mesh.positions.len());
    for (v, p) in mesh.positions.iter().enumerate() {
        assert!((layer.weights[v] - p.x * 0.5).abs() < 1e-5, "vertex {v}");
    }
}

fn edge_uses(mesh: &Mesh) -> BTreeMap<[u32; 2], Vec<[u32; 2]>> {
    let mut uses: BTreeMap<[u32; 2], Vec<[u32; 2]>> = BTreeMap::new();
    for face in &mesh.faces {
        for (k, &a) in face.iter().enumerate() {
            let b = face[(k + 1) % face.len()];
            uses.entry([a.min(b), a.max(b)]).or_default().push([a, b]);
        }
    }
    uses
}

/// Every edge has at most two uses, in opposite directions when two.
fn assert_consistent(mesh: &Mesh) {
    mesh.validate().unwrap();
    for (edge, uses) in edge_uses(mesh) {
        assert!(uses.len() <= 2, "non-manifold edge {edge:?}");
        if uses.len() == 2 {
            assert_eq!(uses[0], [uses[1][1], uses[1][0]], "winding at {edge:?}");
        }
    }
}

/// Closed, manifold and consistently wound.
fn assert_closed(mesh: &Mesh) {
    assert_consistent(mesh);
    for (edge, uses) in edge_uses(mesh) {
        assert_eq!(uses.len(), 2, "open edge {edge:?}");
    }
}

fn volume(mesh: &Mesh) -> f64 {
    mesh.triangles()
        .into_iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| mesh.positions[i as usize].as_dvec3());
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

fn assert_uvs_finite(mesh: &Mesh) {
    for map in &mesh.attributes.uv_maps {
        assert_eq!(map.uvs.len(), mesh.faces.len());
        for (uvs, face) in map.uvs.iter().zip(&mesh.faces) {
            assert_eq!(uvs.len(), face.len());
            assert!(uvs.iter().all(|uv| uv.is_finite()));
        }
    }
}

/// A capped cylinder like the primitive, with optional caps.
fn tube(segments: u32, y0: f32, y1: f32, bottom: bool, top: bool) -> Mesh {
    let mut positions = Vec::new();
    for y in [y0, y1] {
        for s in 0..segments {
            let phi = std::f32::consts::TAU * s as f32 / segments as f32;
            positions.push(Vec3::new(phi.cos(), y, phi.sin()));
        }
    }
    let mut faces = Vec::new();
    for s in 0..segments {
        let n = (s + 1) % segments;
        faces.push(vec![s, s + segments, n + segments, n]);
    }
    if bottom {
        faces.push((0..segments).collect());
    }
    if top {
        faces.push((segments..2 * segments).rev().collect());
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    mesh
}

fn cut(cuts: u32, slide: f32) -> LoopCutOptions {
    LoopCutOptions {
        cuts,
        slide,
        ..LoopCutOptions::default()
    }
}

#[test]
fn loop_cut_around_a_cube_makes_a_closed_loop() {
    let mut cube = Mesh::primitive(Primitive::Cube);
    let loops = cube.loop_cut([0, 1], &LoopCutOptions::default()).unwrap();
    assert_eq!(cube.positions.len(), 12);
    assert_eq!(cube.faces.len(), 10);
    assert_closed(&cube);
    assert!((volume(&cube) - 8.0).abs() < 1e-4);
    assert_uvs_finite(&cube);
    assert_eq!(loops.edges.len(), 4);
    assert_eq!(loops.vertices, (8..12).collect());
    assert!(loops.faces.is_empty());
    for &v in &loops.vertices {
        assert!(cube.positions[v as usize].x.abs() < 1e-6);
    }
    // The new loop's edges form one closed cycle.
    let mut degree = BTreeMap::new();
    for &[a, b] in &loops.edges {
        *degree.entry(a).or_insert(0) += 1;
        *degree.entry(b).or_insert(0) += 1;
    }
    assert!(degree.values().all(|&d| d == 2));

    let mut cube = Mesh::primitive(Primitive::Cube);
    let loops = cube.loop_cut([0, 1], &cut(3, 0.0)).unwrap();
    assert_eq!(cube.positions.len(), 20);
    assert_eq!(cube.faces.len(), 18);
    assert_eq!(loops.edges.len(), 12);
    assert_closed(&cube);
    let xs: BTreeSet<i32> = loops
        .vertices
        .iter()
        .map(|&v| (cube.positions[v as usize].x * 100.0).round() as i32)
        .collect();
    assert_eq!(xs, [-50, 0, 50].into_iter().collect());
}

#[test]
fn loop_cut_slide_has_one_orientation_along_the_ring() {
    for (edge, slide, expected) in [
        ([0, 1], 0.5, 0.5),
        ([0, 1], -0.5, -0.5),
        ([1, 0], 0.5, -0.5),
        ([0, 1], 0.9, 0.9),
    ] {
        let mut cube = Mesh::primitive(Primitive::Cube);
        let loops = cube.loop_cut(edge, &cut(1, slide)).unwrap();
        assert_closed(&cube);
        for &v in &loops.vertices {
            let x = cube.positions[v as usize].x;
            assert!((x - expected).abs() < 1e-5, "{edge:?} {slide}: x = {x}");
        }
    }
    // Several cuts slide together, keeping their spacing.
    let mut cube = Mesh::primitive(Primitive::Cube);
    let loops = cube.loop_cut([0, 1], &cut(2, 0.3)).unwrap();
    let mut xs: Vec<f32> = loops
        .vertices
        .iter()
        .map(|&v| cube.positions[v as usize].x)
        .collect();
    xs.sort_by(f32::total_cmp);
    xs.dedup_by(|a, b| (*a - *b).abs() < 1e-5);
    let expected = [1.3, 2.3].map(|j| -1.0 + 2.0 * j / 3.0);
    assert_eq!(xs.len(), 2);
    for (x, e) in xs.iter().zip(expected) {
        assert!((x - e).abs() < 1e-5);
    }
}

#[test]
fn loop_cut_on_cylinder_side_and_across_caps() {
    let mut cylinder = Mesh::primitive(Primitive::Cylinder);
    // Vertical side edge: the ring runs all the way round the side.
    let loops = cylinder
        .loop_cut([0, 32], &LoopCutOptions::default())
        .unwrap();
    assert_eq!(cylinder.positions.len(), 96);
    assert_eq!(cylinder.faces.len(), 66);
    assert_eq!(loops.edges.len(), 32);
    assert_eq!(cylinder.faces[32].len(), 32);
    assert_eq!(cylinder.faces[33].len(), 32);
    assert_closed(&cylinder);
    assert!(
        loops
            .vertices
            .iter()
            .all(|&v| cylinder.positions[v as usize].y.abs() < 1e-6)
    );
    assert_uvs_finite(&cylinder);

    // Bottom rim edge: one side quad, and both caps gain the new vertex.
    let mut cylinder = Mesh::primitive(Primitive::Cylinder);
    let loops = cylinder
        .loop_cut([0, 1], &LoopCutOptions::default())
        .unwrap();
    assert_eq!(cylinder.positions.len(), 66);
    assert_eq!(cylinder.faces.len(), 35);
    assert_eq!(loops.edges.len(), 1);
    assert_eq!(cylinder.faces[32].len(), 33);
    assert_eq!(cylinder.faces[33].len(), 33);
    assert_closed(&cylinder);
}

#[test]
fn loop_cut_on_torus_closes_both_ways() {
    for (edge, count) in [([0, 1], 48), ([0, 16], 16)] {
        let mut torus = Mesh::primitive(Primitive::Torus);
        let before = volume(&torus);
        let loops = torus.loop_cut(edge, &LoopCutOptions::default()).unwrap();
        assert_eq!(loops.edges.len(), count);
        assert_eq!(torus.positions.len(), 768 + count);
        assert_eq!(torus.faces.len(), 768 + count);
        assert_closed(&torus);
        // Flat cuts sit on the old faces: the volume does not change.
        assert!((volume(&torus) - before).abs() < 1e-4);
        assert_uvs_finite(&torus);
    }
}

#[test]
fn loop_cut_on_grid_keeps_linear_uvs_and_weights() {
    for (cuts, slide) in [(1, 0.0), (3, 0.4), (2, -0.7)] {
        let mut mesh = grid(4, 4);
        let loops = mesh.loop_cut([11, 12], &cut(cuts, slide)).unwrap();
        let cuts = cuts as usize;
        assert_eq!(mesh.positions.len(), 25 + 5 * cuts);
        assert_eq!(mesh.faces.len(), 16 + 4 * cuts);
        assert_eq!(loops.edges.len(), 4 * cuts);
        assert_consistent(&mesh);
        assert_linear_uvs(&mesh);
        assert_linear_weights(&mesh);
        // Each new vertex lies on its column edge between x = 1 and x = 2.
        for &v in &loops.vertices {
            let p = mesh.positions[v as usize];
            assert!(p.x > 1.0 && p.x < 2.0);
            assert!((p.z - p.z.round()).abs() < 1e-6);
        }
        // Boundary stays a single loop of the original length plus splits.
        let options = SelectNonManifoldOptions::default();
        let boundary = mesh.select_non_manifold(&options).unwrap();
        assert_eq!(boundary.edges.len(), 16 + 2 * cuts);
    }
}

#[test]
fn loop_cut_ends_on_triangles_and_ngons() {
    let mut positions = Vec::new();
    for x in 0..4 {
        positions.push(Vec3::new(x as f32, 0.0, 0.0));
        positions.push(Vec3::new(x as f32, 0.0, -1.0));
    }
    positions.push(Vec3::new(-1.0, 0.0, -0.5));
    positions.push(Vec3::new(4.0, 0.0, -0.5));
    let mut mesh = Mesh::new(
        positions,
        vec![
            vec![0, 2, 3, 1],
            vec![2, 4, 5, 3],
            vec![4, 6, 7, 5],
            vec![8, 0, 1],
            vec![6, 9, 7],
        ],
    );
    add_linear_attributes(&mut mesh);
    let loops = mesh.loop_cut([3, 2], &cut(2, 0.0)).unwrap();
    assert_eq!(mesh.positions.len(), 18);
    assert_eq!(mesh.faces.len(), 11);
    assert_eq!(mesh.faces[3].len(), 5);
    assert_eq!(mesh.faces[4].len(), 5);
    assert_eq!(loops.edges.len(), 6);
    assert_consistent(&mesh);
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);
}

#[test]
fn loop_cut_continues_seams_and_sharp_edges_across_split_edges() {
    let mut mesh = grid(4, 4);
    mesh.set_seams([[6, 7], [1, 6]], true).unwrap();
    mesh.set_sharp_edges([[16, 17]], true).unwrap();
    let loops = mesh.loop_cut([11, 12], &LoopCutOptions::default()).unwrap();
    // The ring edge 6-7 was split at x = 1.5, z = 1.
    let split = (0..mesh.positions.len() as u32)
        .find(|&v| mesh.positions[v as usize].distance(Vec3::new(1.5, 0.0, -1.0)) < 1e-6)
        .unwrap();
    assert!(mesh.is_seam(6, split) && mesh.is_seam(split, 7));
    assert!(!mesh.is_seam(6, 7));
    assert!(mesh.is_seam(1, 6), "untouched seams stay");
    let sharp = (0..mesh.positions.len() as u32)
        .find(|&v| mesh.positions[v as usize].distance(Vec3::new(1.5, 0.0, -3.0)) < 1e-6)
        .unwrap();
    assert!(mesh.is_sharp(16, sharp) && mesh.is_sharp(sharp, 17));
    // The new loop itself is neither.
    for &[a, b] in &loops.edges {
        assert!(!mesh.is_seam(a, b) && !mesh.is_sharp(a, b));
    }
}

#[test]
fn loop_cut_smoothness_follows_curvature() {
    // Sphere vertex 1 + (ring - 1) * 32 + segment; edge 1-33 joins rings 1, 2.
    let mut flat = Mesh::primitive(Primitive::Sphere);
    let loops = flat.loop_cut([1, 33], &LoopCutOptions::default()).unwrap();
    assert_eq!(loops.edges.len(), 32);
    let mut smooth = Mesh::primitive(Primitive::Sphere);
    let options = LoopCutOptions {
        smoothness: 1.0,
        ..LoopCutOptions::default()
    };
    let smooth_loops = smooth.loop_cut([1, 33], &options).unwrap();
    assert_eq!(smooth_loops, loops);
    assert_closed(&smooth);
    for &v in &loops.vertices {
        let flat_radius = flat.positions[v as usize].length();
        let smooth_radius = smooth.positions[v as usize].length();
        assert!(flat_radius < 0.999);
        assert!(smooth_radius > flat_radius);
        assert!((smooth_radius - 1.0).abs() < (flat_radius - 1.0).abs() / 4.0);
    }
    // On a flat grid smoothing changes nothing.
    let mut mesh = grid(3, 3);
    mesh.loop_cut([5, 6], &options).unwrap();
    assert_linear_uvs(&mesh);
    assert!(mesh.positions.iter().all(|p| p.y.abs() < 1e-6));
}

/// A strip of two quads whose three ring edges are 1, 2 and 4 long, all
/// starting on the X axis.
fn tapered_strip() -> Mesh {
    let mut positions = Vec::new();
    for (x, length) in [(0.0, 1.0), (1.0, 2.0), (2.0, 4.0)] {
        positions.push(Vec3::new(x, 0.0, 0.0));
        positions.push(Vec3::new(x, 0.0, -length));
    }
    let mut mesh = Mesh::new(positions, vec![vec![0, 2, 3, 1], vec![2, 4, 5, 3]]);
    add_linear_attributes(&mut mesh);
    mesh
}

#[test]
fn an_even_loop_keeps_its_distance_from_one_side() {
    let lengths = [1.0_f32, 2.0, 4.0];
    for flipped in [false, true] {
        for slide in [-0.5_f32, 0.0, 0.5, 0.9] {
            let mut mesh = tapered_strip();
            let options = LoopCutOptions {
                slide,
                even: true,
                flipped,
                ..LoopCutOptions::default()
            };
            mesh.loop_cut([0, 1], &options).unwrap();
            let expected = 0.5 * if flipped { 1.0 + slide } else { 1.0 - slide };
            let mut new = mesh.positions[6..].to_vec();
            new.sort_by(|a, b| a.x.total_cmp(&b.x));
            for (p, length) in new.iter().zip(lengths) {
                let gap = if flipped { -p.z } else { length + p.z };
                assert!((gap - expected).abs() < 1e-5, "{flipped} {slide} {gap}");
            }
            // The corners get the UVs and weights of where they really are.
            assert_linear_uvs(&mesh);
            assert_linear_weights(&mesh);
        }
    }
}

#[test]
fn an_even_loop_on_equal_edges_is_the_plain_slide() {
    let cut_with = |even, flipped| {
        let mut mesh = grid(3, 3);
        let options = LoopCutOptions {
            slide: 0.4,
            even,
            flipped,
            ..LoopCutOptions::default()
        };
        mesh.loop_cut([5, 6], &options).unwrap();
        mesh.positions
    };
    for flipped in [false, true] {
        for (p, q) in cut_with(true, flipped).iter().zip(cut_with(false, false)) {
            assert!(p.distance(q) < 1e-6);
        }
    }
}

#[test]
fn a_loop_cut_preview_shows_the_cut() {
    let round = |p: Vec3| (p * 1.0e4).round().as_ivec3().to_array();
    let sorted = |a: Vec3, b: Vec3| {
        let (a, b) = (round(a), round(b));
        if a <= b { [a, b] } else { [b, a] }
    };
    let options = LoopCutOptions {
        cuts: 3,
        slide: 0.3,
        smoothness: 0.5,
        ..LoopCutOptions::default()
    };
    for mesh in [
        Mesh::primitive(Primitive::Torus),
        Mesh::primitive(Primitive::Cube),
        Mesh::primitive(Primitive::Sphere),
        grid(4, 3),
        moebius_strip(),
    ] {
        let topology = MeshTopology::new(&mesh);
        for &edge in topology.edges().iter().step_by(7) {
            let mut cut = mesh.clone();
            let done = cut.loop_cut(edge, &options);
            let preview = mesh.loop_cut_preview(&topology, edge, &options);
            let Ok(done) = done else {
                continue;
            };
            let preview = preview.unwrap();
            let expected: BTreeSet<_> = done
                .edges
                .iter()
                .map(|&[a, b]| sorted(cut.positions[a as usize], cut.positions[b as usize]))
                .collect();
            let shown: BTreeSet<_> = preview.loops.iter().map(|&[a, b]| sorted(a, b)).collect();
            assert_eq!(shown, expected);
            let ring: BTreeSet<_> = preview.ring.iter().copied().collect();
            assert_eq!(ring, mesh.select_edge_ring(edge).unwrap().edges);
        }
    }
    // The ring stops at the triangles around a pole.
    let options = LoopCutOptions::default();
    let sphere = Mesh::primitive(Primitive::Sphere);
    let topology = MeshTopology::new(&sphere);
    let triangle = sphere.faces.iter().position(|f| f.len() == 3).unwrap();
    let stop = topology
        .face_edges(triangle)
        .iter()
        .map(|&e| topology.edge(e as usize))
        .find(|&e| sphere.clone().loop_cut(e, &options).is_ok())
        .unwrap();
    let preview = sphere.loop_cut_preview(&topology, stop, &options).unwrap();
    assert!(preview.stops.contains(&(stop, 3)));
}

/// A band of eight quads that turns over once.
fn moebius_strip() -> Mesh {
    let n = 8;
    let point = |u: f32, v: f32| {
        let r = 2.0 + 0.5 * v * (u / 2.0).cos();
        Vec3::new(r * u.cos(), r * u.sin(), 0.5 * v * (u / 2.0).sin())
    };
    let mut positions = Vec::new();
    for i in 0..n {
        let u = std::f32::consts::TAU * i as f32 / n as f32;
        positions.push(point(u, 1.0));
        positions.push(point(u, -1.0));
    }
    let mut faces = Vec::new();
    for i in 0..n - 1 {
        let (t, b) = (2 * i, 2 * i + 1);
        faces.push(vec![t, b, b + 2, t + 2]);
    }
    faces.push(vec![2 * n - 2, 2 * n - 1, 0, 1]);
    let strip = Mesh::new(positions, faces);
    strip.validate().unwrap();
    strip
}

#[test]
fn loop_cut_joins_up_a_moebius_ring() {
    let mut strip = moebius_strip();
    let loops = strip.loop_cut([0, 1], &LoopCutOptions::default()).unwrap();
    assert_eq!(strip.positions.len(), 24);
    assert_eq!(strip.faces.len(), 16);
    assert_eq!(loops.edges.len(), 8);
    for uses in edge_uses(&strip).values() {
        assert!(uses.len() <= 2);
    }
    let mut degree = BTreeMap::new();
    for &[a, b] in &loops.edges {
        *degree.entry(a).or_insert(0) += 1;
        *degree.entry(b).or_insert(0) += 1;
    }
    assert!(degree.values().all(|&d| d == 2));
}

#[test]
fn loop_cut_rejects_bad_input_without_changing_the_mesh() {
    let original = grid(2, 2);
    for (edge, options) in [
        ([0, 1], cut(0, 0.0)),
        ([0, 1], cut(65, 0.0)),
        ([0, 1], cut(1, 1.0)),
        ([0, 1], cut(1, -1.0)),
        ([0, 1], cut(1, f32::NAN)),
        (
            [0, 1],
            LoopCutOptions {
                smoothness: f32::INFINITY,
                ..LoopCutOptions::default()
            },
        ),
        ([0, 4], LoopCutOptions::default()),
        ([0, 99], LoopCutOptions::default()),
        ([3, 3], LoopCutOptions::default()),
    ] {
        let mut mesh = original.clone();
        assert!(
            mesh.loop_cut(edge, &options).is_err(),
            "{edge:?} {options:?}"
        );
        assert_eq!(mesh, original);
    }
    // A triangle-only mesh has no ring.
    let mut tetra = Mesh::new(
        vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z],
        vec![vec![0, 2, 1], vec![0, 1, 3], vec![1, 2, 3], vec![0, 3, 2]],
    );
    let before = tetra.clone();
    assert!(tetra.loop_cut([0, 1], &LoopCutOptions::default()).is_err());
    assert_eq!(tetra, before);
}

fn two_cubes() -> Mesh {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.append(
        &Mesh::primitive(Primitive::Cube),
        Mat4::from_translation(Vec3::new(4.0, 0.0, 0.0)),
    )
    .unwrap();
    mesh.add_weight_layer("mask", 0.0).unwrap();
    let weights: Vec<f32> = mesh.positions.iter().map(|p| p.x * 0.5).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
    mesh
}

#[test]
fn bridge_two_holes_of_a_closed_mesh_by_face_region() {
    let mut mesh = two_cubes();
    // Face 5 is the first cube's +X side, face 10 the second's -X side.
    let bridge = mesh
        .bridge_edge_loops(
            &MeshSelection::from_faces([5, 10]),
            &BridgeOptions::default(),
        )
        .unwrap();
    assert_eq!(mesh.positions.len(), 16);
    assert_eq!(mesh.faces.len(), 14);
    assert_closed(&mesh);
    assert!((volume(&mesh) - 24.0).abs() < 1e-4);
    assert_eq!(bridge.faces, (10..14).collect());
    assert_eq!(bridge.edges.len(), 12);
    assert_uvs_finite(&mesh);
    // Each bridge corner copies a corner UV of a neighbouring face.
    let map = mesh.active_uv_map().unwrap();
    for &face in &bridge.faces {
        for (k, &v) in mesh.faces[face].iter().enumerate() {
            let found = (0..10).any(|f| {
                mesh.faces[f]
                    .iter()
                    .position(|&u| u == v)
                    .is_some_and(|j| map.uvs[f][j] == map.uvs[face][k])
            });
            assert!(found, "bridge face {face} corner {k}");
        }
    }
}

#[test]
fn bridge_makes_a_straight_tube_between_planes_facing_the_same_way() {
    for flipped in [false, true] {
        let mut mesh = Mesh::primitive(Primitive::Plane);
        if flipped {
            mesh.faces[0].reverse();
            mesh.attributes.uv_maps[0].uvs[0].reverse();
        }
        let lower = mesh.clone();
        mesh.append(&lower, Mat4::from_translation(Vec3::new(0.3, 2.0, 0.0)))
            .unwrap();
        let bridge = mesh
            .bridge_edge_loops(
                &MeshSelection::from_edges(mesh.edges()),
                &BridgeOptions::default(),
            )
            .unwrap();
        mesh.validate().unwrap();
        assert_eq!(bridge.faces.len(), 4);
        // Every wall joins an edge to the one right above it.
        for &face in &bridge.faces {
            let [low, high] = [-1.0, 1.0].map(|side: f32| {
                let ends: Vec<Vec3> = mesh.faces[face]
                    .iter()
                    .map(|&v| mesh.positions[v as usize])
                    .filter(|p| (p.y - 1.0) * side > 0.0)
                    .collect();
                assert_eq!(ends.len(), 2);
                (ends[0] + ends[1]) * 0.5
            });
            assert!((high - low).distance(Vec3::new(0.3, 2.0, 0.0)) < 1e-5);
        }
    }
}

#[test]
fn bridge_boundary_loops_with_segments_interpolates_rows() {
    let mut mesh = two_cubes();
    mesh.delete_elements(
        &[MeshElement::Face(5), MeshElement::Face(10)]
            .into_iter()
            .collect(),
    )
    .unwrap();
    let boundary = mesh
        .select_non_manifold(&SelectNonManifoldOptions::default())
        .unwrap();
    assert_eq!(boundary.edges.len(), 8);
    let options = BridgeOptions {
        segments: 3,
        ..BridgeOptions::default()
    };
    let bridge = mesh
        .bridge_edge_loops(&MeshSelection::from_edges(boundary.edges), &options)
        .unwrap();
    assert_eq!(mesh.positions.len(), 24);
    assert_eq!(mesh.faces.len(), 22);
    assert_eq!(bridge.faces.len(), 12);
    assert_closed(&mesh);
    assert!((volume(&mesh) - 24.0).abs() < 1e-4);
    let xs: BTreeSet<i32> = mesh.positions[16..]
        .iter()
        .map(|p| (p.x * 3.0).round() as i32)
        .collect();
    assert_eq!(xs, [5, 7].into_iter().collect());
    // Weights interpolate along the bridge.
    let layer = mesh.weight_layer("mask").unwrap();
    for (v, p) in mesh.positions.iter().enumerate() {
        assert!((layer.weights[v] - p.x * 0.5).abs() < 1e-5);
    }
}

#[test]
fn bridge_makes_a_tunnel_through_inset_faces() {
    let mut cube = Mesh::primitive(Primitive::Cube);
    cube.inset_region(&[3].into_iter().collect(), 0.5).unwrap();
    cube.inset_region(&[2].into_iter().collect(), 0.5).unwrap();
    assert_closed(&cube);
    let bridge = cube
        .bridge_edge_loops(
            &MeshSelection::from_faces([2, 3]),
            &BridgeOptions::default(),
        )
        .unwrap();
    assert_eq!(bridge.faces.len(), 4);
    assert_eq!(cube.positions.len(), 16);
    assert_eq!(cube.faces.len(), 16);
    assert_closed(&cube);
    assert!((volume(&cube) - 6.0).abs() < 1e-4);
    // Euler characteristic 0: a torus.
    let topology = MeshTopology::new(&cube);
    assert_eq!(
        cube.positions.len() as i64 - topology.edge_count() as i64 + cube.faces.len() as i64,
        0
    );
}

#[test]
fn bridge_loops_with_different_vertex_counts() {
    // An 8-sided cup below a 12-sided cup, open ends facing.
    let mut mesh = tube(8, 0.0, 1.0, true, false);
    mesh.append(&tube(12, 2.0, 3.0, false, true), Mat4::IDENTITY)
        .unwrap();
    let selection = MeshSelection::from_edges(
        (0..8u32)
            .map(|s| [8 + s, 8 + (s + 1) % 8])
            .chain((0..12u32).map(|s| [16 + s, 16 + (s + 1) % 12])),
    );
    let bridge = mesh
        .bridge_edge_loops(&selection, &BridgeOptions::default())
        .unwrap();
    assert_eq!(bridge.faces.len(), 12);
    let sizes: Vec<usize> = bridge.faces.iter().map(|&f| mesh.faces[f].len()).collect();
    assert_eq!(sizes.iter().filter(|&&s| s == 4).count(), 8);
    assert_eq!(sizes.iter().filter(|&&s| s == 3).count(), 4);
    assert_closed(&mesh);
    assert!(volume(&mesh) > 0.0);

    // With segments the triangles become fans of quads ending in a triangle.
    let mut mesh = tube(8, 0.0, 1.0, true, false);
    mesh.append(&tube(12, 2.0, 3.0, false, true), Mat4::IDENTITY)
        .unwrap();
    let options = BridgeOptions {
        segments: 2,
        ..BridgeOptions::default()
    };
    let bridge = mesh.bridge_edge_loops(&selection, &options).unwrap();
    assert_eq!(bridge.faces.len(), 24);
    assert_closed(&mesh);
}

#[test]
fn bridge_twist_rotates_the_pairing() {
    let build = || {
        let mut mesh = tube(16, 0.0, 1.0, true, false);
        mesh.append(&tube(16, 2.0, 3.0, false, true), Mat4::IDENTITY)
            .unwrap();
        mesh
    };
    let selection = MeshSelection::from_edges(
        (0..16u32)
            .map(|s| [16 + s, 16 + (s + 1) % 16])
            .chain((0..16u32).map(|s| [32 + s, 32 + (s + 1) % 16])),
    );
    let angle = |p: Vec3| p.z.atan2(p.x);
    for twist in [0, 1, -2] {
        let mut mesh = build();
        let options = BridgeOptions {
            twist,
            ..BridgeOptions::default()
        };
        mesh.bridge_edge_loops(&selection, &options).unwrap();
        assert_closed(&mesh);
        let steps: BTreeSet<i32> = edge_uses(&mesh)
            .keys()
            .filter(|&&[a, b]| a < 32 && (16..32).contains(&a) && b >= 32)
            .map(|&[a, b]| {
                let delta = angle(mesh.positions[b as usize]) - angle(mesh.positions[a as usize]);
                let delta = (delta + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                    - std::f32::consts::PI;
                (delta / (std::f32::consts::TAU / 16.0)).round() as i32
            })
            .collect();
        assert_eq!(steps.len(), 1, "twist {twist}: {steps:?}");
        assert_eq!(steps.into_iter().next().unwrap().abs(), twist.abs());
    }
}

#[test]
fn bridge_open_chains_and_merge() {
    // Two 2 x 2 grids with a gap between x = 2 and x = 3.
    let build = || {
        let mut mesh = grid(2, 2);
        mesh.append(
            &grid(2, 2),
            Mat4::from_translation(Vec3::new(3.0, 0.0, 0.0)),
        )
        .unwrap();
        add_linear_attributes(&mut mesh);
        mesh
    };
    let rails = MeshSelection::from_edges([[2, 5], [5, 8], [9, 12], [12, 15]]);
    let mut mesh = build();
    let bridge = mesh
        .bridge_edge_loops(&rails, &BridgeOptions::default())
        .unwrap();
    assert_eq!(bridge.faces.len(), 2);
    assert_eq!(mesh.faces.len(), 10);
    assert_consistent(&mesh);
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);
    // Every bridge face faces up like its neighbours.
    for &f in &bridge.faces {
        assert!(mesh.face_normal(f).y > 0.99);
    }

    let mut mesh = build();
    let options = BridgeOptions {
        merge: true,
        ..BridgeOptions::default()
    };
    let merged = mesh.bridge_edge_loops(&rails, &options).unwrap();
    assert_eq!(mesh.positions.len(), 15);
    assert_eq!(mesh.faces.len(), 8);
    assert_consistent(&mesh);
    assert_eq!(merged.vertices.len(), 3);
    for &v in &merged.vertices {
        assert!((mesh.positions[v as usize].x - 2.5).abs() < 1e-6);
    }
    let boundary = mesh
        .select_non_manifold(&SelectNonManifoldOptions::default())
        .unwrap();
    assert_eq!(boundary.edges.len(), 12);
    assert_linear_weights(&mesh);
}

#[test]
fn bridge_sorts_many_loops_and_bridges_pairs() {
    // Cup, open sleeve, cup along +Y: four rims.
    let mut mesh = tube(8, 4.0, 5.0, false, true);
    mesh.append(&tube(8, 2.0, 3.0, false, false), Mat4::IDENTITY)
        .unwrap();
    mesh.append(&tube(8, 0.0, 1.0, true, false), Mat4::IDENTITY)
        .unwrap();
    let rims = mesh
        .select_non_manifold(&SelectNonManifoldOptions::default())
        .unwrap();
    assert_eq!(rims.edges.len(), 32);
    let options = BridgeOptions {
        connect: BridgeConnect::Pairs,
        ..BridgeOptions::default()
    };
    let mut paired = mesh.clone();
    let bridge = paired
        .bridge_edge_loops(&MeshSelection::from_edges(rims.edges.clone()), &options)
        .unwrap();
    assert_eq!(bridge.faces.len(), 16);
    assert_closed(&paired);
    assert!(volume(&paired) > 0.0);
    // Bridges only join neighbouring rims (one unit apart).
    for &f in &bridge.faces {
        for (k, &a) in paired.faces[f].iter().enumerate() {
            let b = paired.faces[f][(k + 1) % paired.faces[f].len()];
            assert!(paired.positions[a as usize].distance(paired.positions[b as usize]) < 1.01);
        }
    }
    // Pairs needs an even count.
    let mut odd = mesh.clone();
    let three: BTreeSet<[u32; 2]> = rims.edges.iter().copied().filter(|e| e[0] >= 8).collect();
    assert!(
        odd.bridge_edge_loops(&MeshSelection::from_edges(three), &options)
            .is_err()
    );
    assert_eq!(odd, mesh);
}

#[test]
fn bridge_rejects_bad_input_without_changing_the_mesh() {
    let mut base = grid(2, 2);
    base.append(
        &grid(2, 2),
        Mat4::from_translation(Vec3::new(3.0, 0.0, 0.0)),
    )
    .unwrap();
    let rails = MeshSelection::from_edges([[2, 5], [5, 8], [9, 12], [12, 15]]);
    let cases: Vec<(MeshSelection, BridgeOptions)> = vec![
        (
            MeshSelection::from_edges([[2, 5], [5, 8]]),
            BridgeOptions::default(),
        ),
        (MeshSelection::new(), BridgeOptions::default()),
        (
            MeshSelection::from_edges([[2, 5], [5, 8], [4, 5], [9, 12]]),
            BridgeOptions::default(),
        ),
        (
            rails.clone(),
            BridgeOptions {
                segments: 0,
                ..BridgeOptions::default()
            },
        ),
        (
            rails.clone(),
            BridgeOptions {
                segments: 65,
                ..BridgeOptions::default()
            },
        ),
        (
            rails.clone(),
            BridgeOptions {
                merge: true,
                merge_factor: 2.0,
                ..BridgeOptions::default()
            },
        ),
        (
            MeshSelection::from_edges([[2, 5], [5, 8], [9, 12]]),
            BridgeOptions {
                merge: true,
                ..BridgeOptions::default()
            },
        ),
        // Reversing the second rail crosses the bridge over itself.
        (
            rails.clone(),
            BridgeOptions {
                reverse: true,
                ..BridgeOptions::default()
            },
        ),
        (
            MeshSelection::from_edges([[2, 9]]),
            BridgeOptions::default(),
        ),
        (MeshSelection::from_faces([99]), BridgeOptions::default()),
    ];
    for (selection, options) in cases {
        let mut mesh = base.clone();
        assert!(
            mesh.bridge_edge_loops(&selection, &options).is_err(),
            "{selection:?} {options:?}"
        );
        assert_eq!(mesh, base);
    }
    // A closed loop cannot bridge an open chain.
    let mut mixed = tube(4, 0.0, 1.0, true, false);
    mixed
        .append(
            &grid(1, 1),
            Mat4::from_translation(Vec3::new(0.0, 3.0, 0.0)),
        )
        .unwrap();
    let before = mixed.clone();
    let selection = MeshSelection::from_edges([[4, 5], [5, 6], [6, 7], [7, 4], [8, 9]]);
    assert!(
        mixed
            .bridge_edge_loops(&selection, &BridgeOptions::default())
            .is_err()
    );
    assert_eq!(mixed, before);
}

#[test]
fn loop_options_round_trip_through_serde() {
    let cut = LoopCutOptions {
        cuts: 4,
        slide: -0.25,
        smoothness: 0.5,
        even: true,
        flipped: true,
    };
    let text = serde_json::to_string(&cut).unwrap();
    assert_eq!(serde_json::from_str::<LoopCutOptions>(&text).unwrap(), cut);
    assert_eq!(
        serde_json::from_str::<LoopCutOptions>("{}").unwrap(),
        LoopCutOptions::default()
    );
    let bridge = BridgeOptions {
        connect: BridgeConnect::Closed,
        segments: 3,
        twist: -2,
        reverse: true,
        merge: true,
        merge_factor: 0.25,
    };
    let text = serde_json::to_string(&bridge).unwrap();
    assert!(text.contains("\"closed\""));
    assert_eq!(
        serde_json::from_str::<BridgeOptions>(&text).unwrap(),
        bridge
    );
    assert_eq!(
        serde_json::from_str::<BridgeOptions>("{}").unwrap(),
        BridgeOptions::default()
    );
}

#[test]
fn loop_cut_stops_at_a_non_manifold_edge() {
    // Three quads share edge 0-1; the ring from 2-3 ends there.
    let mut fin = Mesh::new(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(-1.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 1.0, 1.0),
        ],
        vec![vec![0, 2, 3, 1], vec![0, 1, 5, 4], vec![0, 6, 7, 1]],
    );
    let loops = fin.loop_cut([2, 3], &LoopCutOptions::default()).unwrap();
    assert_eq!(loops.edges.len(), 1);
    assert_eq!(fin.positions.len(), 10);
    assert_eq!(fin.faces.len(), 4);
    // Both other faces on the shared edge gain its new vertex.
    assert_eq!(fin.faces[1].len(), 5);
    assert_eq!(fin.faces[2].len(), 5);
    fin.validate().unwrap();
    let uses = edge_uses(&fin);
    assert!(uses.values().all(|u| u.len() <= 3));
}

#[test]
fn bridge_merge_welds_face_region_outlines() {
    let mut mesh = two_cubes();
    let options = BridgeOptions {
        merge: true,
        ..BridgeOptions::default()
    };
    let merged = mesh
        .bridge_edge_loops(&MeshSelection::from_faces([5, 10]), &options)
        .unwrap();
    assert_eq!(mesh.positions.len(), 12);
    assert_eq!(mesh.faces.len(), 10);
    assert_closed(&mesh);
    assert!((volume(&mesh) - 24.0).abs() < 1e-4);
    assert_eq!(merged.vertices.len(), 4);
    for &v in &merged.vertices {
        assert!((mesh.positions[v as usize].x - 2.0).abs() < 1e-6);
    }
    assert_uvs_finite(&mesh);
}
