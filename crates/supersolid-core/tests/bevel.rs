//! General bevel: topology, geometry, profiles, clamping and attributes.
use std::collections::{BTreeMap, BTreeSet};
use supersolid_core::{
    BevelAffect, BevelMiter, BevelOptions, BevelWidthMode, Mesh, MeshSelection, Primitive, Vec2,
    Vec3, edge_key,
};

// ---------------------------------------------------------------- helpers

fn options(width: f32, segments: u32) -> BevelOptions {
    BevelOptions {
        width,
        segments,
        ..BevelOptions::default()
    }
}

fn cube() -> Mesh {
    Mesh::primitive(Primitive::Cube)
}

fn all_edges(mesh: &Mesh) -> MeshSelection {
    MeshSelection::from_edges(mesh.edges())
}

/// Directed edge use counts.
fn directed(mesh: &Mesh) -> BTreeMap<(u32, u32), usize> {
    let mut uses = BTreeMap::new();
    for face in &mesh.faces {
        for k in 0..face.len() {
            *uses
                .entry((face[k], face[(k + 1) % face.len()]))
                .or_insert(0) += 1;
        }
    }
    uses
}

/// Every directed edge is used at most once (consistent winding, no
/// non-manifold edges) and every vertex is used by a face.
fn assert_consistent(mesh: &Mesh) {
    mesh.validate().unwrap();
    for (edge, count) in directed(mesh) {
        assert_eq!(count, 1, "directed edge {edge:?} used {count} times");
    }
    let used: BTreeSet<u32> = mesh.faces.iter().flatten().copied().collect();
    assert_eq!(used.len(), mesh.positions.len(), "unused vertices");
}

/// Closed, manifold and consistently wound: every edge has exactly two
/// faces, one in each direction.
fn assert_closed(mesh: &Mesh) {
    assert_consistent(mesh);
    let uses = directed(mesh);
    for &(a, b) in uses.keys() {
        assert!(uses.contains_key(&(b, a)), "boundary edge {a}-{b}");
    }
}

/// Boundary edges (used by one face) as sorted pairs.
fn boundary(mesh: &Mesh) -> BTreeSet<[u32; 2]> {
    let uses = directed(mesh);
    uses.keys()
        .filter(|&&(a, b)| !uses.contains_key(&(b, a)))
        .map(|&(a, b)| edge_key(a, b))
        .collect()
}

/// Signed volume of a closed mesh (positive when outward).
fn volume(mesh: &Mesh) -> f32 {
    let mut total = 0.0;
    for face in &mesh.faces {
        let a = mesh.positions[face[0] as usize];
        for k in 1..face.len() - 1 {
            let b = mesh.positions[face[k] as usize];
            let c = mesh.positions[face[k + 1] as usize];
            total += a.dot(b.cross(c));
        }
    }
    total / 6.0
}

/// Largest distance of a face vertex from its face's plane.
fn max_nonplanarity(mesh: &Mesh) -> f32 {
    let mut worst = 0.0f32;
    for (index, face) in mesh.faces.iter().enumerate() {
        let normal = mesh.face_normal(index);
        let origin = mesh.positions[face[0] as usize];
        for &v in face {
            worst = worst.max((mesh.positions[v as usize] - origin).dot(normal).abs());
        }
    }
    worst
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

fn face_sizes(mesh: &Mesh) -> BTreeMap<usize, usize> {
    let mut sizes = BTreeMap::new();
    for face in &mesh.faces {
        *sizes.entry(face.len()).or_insert(0) += 1;
    }
    sizes
}

/// Index of the vertex at `p`.
fn find(mesh: &Mesh, p: Vec3) -> u32 {
    let found: Vec<usize> = (0..mesh.positions.len())
        .filter(|&i| mesh.positions[i].distance(p) < 1e-4)
        .collect();
    assert_eq!(found.len(), 1, "vertices at {p:?}: {found:?}");
    found[0] as u32
}

fn edge_at(mesh: &Mesh, a: Vec3, b: Vec3) -> [u32; 2] {
    edge_key(find(mesh, a), find(mesh, b))
}

/// Cube edge from (-1, -1, -1) to (1, -1, -1), between the z = -1 and
/// y = -1 faces.
fn bottom_front_edge(mesh: &Mesh) -> [u32; 2] {
    edge_at(mesh, Vec3::new(-1., -1., -1.), Vec3::new(1., -1., -1.))
}

/// An `n` x `n` grid of unit quads in the y = 0 plane facing +y, with a UV
/// map and a weight layer that are linear in position.
fn grid(n: u32) -> Mesh {
    let index = |i: u32, j: u32| j * (n + 1) + i;
    let mut positions = Vec::new();
    for j in 0..=n {
        for i in 0..=n {
            positions.push(Vec3::new(i as f32, 0.0, j as f32));
        }
    }
    let mut faces = Vec::new();
    for j in 0..n {
        for i in 0..n {
            faces.push(vec![
                index(i, j),
                index(i, j + 1),
                index(i + 1, j + 1),
                index(i + 1, j),
            ]);
        }
    }
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    let uvs: Vec<Vec<Vec2>> = mesh
        .faces
        .iter()
        .map(|face| {
            face.iter()
                .map(|&v| linear_uv(mesh.positions[v as usize], n))
                .collect()
        })
        .collect();
    mesh.uv_map_mut("UVMap").unwrap().uvs = uvs;
    mesh.add_weight_layer("w", 0.0).unwrap();
    let weights: Vec<f32> = mesh.positions.iter().map(|&p| linear_weight(p)).collect();
    mesh.weight_layer_mut("w").unwrap().weights = weights;
    mesh.validate().unwrap();
    mesh
}

fn linear_uv(p: Vec3, n: u32) -> Vec2 {
    Vec2::new(p.x / n as f32, 0.25 + 0.5 * p.z / n as f32)
}

fn linear_weight(p: Vec3) -> f32 {
    0.1 * p.x + 0.05 * p.z
}

/// Every UV corner and weight of a planar grid still follows the linear
/// functions of position it started with.
fn assert_linear_attributes(mesh: &Mesh, n: u32) {
    let map = mesh.uv_map("UVMap").unwrap();
    for (face, uvs) in mesh.faces.iter().zip(&map.uvs) {
        for (&v, &uv) in face.iter().zip(uvs) {
            let expected = linear_uv(mesh.positions[v as usize], n);
            assert!(
                uv.distance(expected) < 1e-4,
                "uv {uv:?} at {:?}, expected {expected:?}",
                mesh.positions[v as usize]
            );
        }
    }
    let layer = mesh.weight_layer("w").unwrap();
    for (p, &w) in mesh.positions.iter().zip(&layer.weights) {
        assert!((w - linear_weight(*p)).abs() < 1e-4, "weight {w} at {p:?}");
    }
}

/// An L-shaped prism (volume 3) with one concave vertical edge from
/// (1, 1, 0) to (1, 1, 1).
fn l_prism() -> Mesh {
    let outline = [
        (0.0, 0.0),
        (2.0, 0.0),
        (2.0, 1.0),
        (1.0, 1.0),
        (1.0, 2.0),
        (0.0, 2.0),
    ];
    let mut positions = Vec::new();
    for z in [0.0, 1.0] {
        for &(x, y) in &outline {
            positions.push(Vec3::new(x, y, z));
        }
    }
    let n = outline.len() as u32;
    let mut faces = vec![(0..n).rev().collect::<Vec<u32>>(), (n..2 * n).collect()];
    for i in 0..n {
        let j = (i + 1) % n;
        faces.push(vec![i, j, j + n, i + n]);
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    mesh
}

// ---------------------------------------------------------------- cube

#[test]
fn cube_all_edges_one_segment_matches_blender_counts_and_offsets() {
    let mut mesh = cube();
    let selection = all_edges(&mesh);
    let result = mesh.bevel(&selection, &options(0.2, 1)).unwrap();
    assert_closed(&mesh);
    assert_eq!(mesh.faces.len(), 26);
    assert_eq!(mesh.positions.len(), 24);
    assert_eq!(face_sizes(&mesh), BTreeMap::from([(3, 8), (4, 18)]));
    assert!(volume(&mesh) > 0.0);
    assert!(max_nonplanarity(&mesh) < 1e-5);
    // Every vertex sits 0.2 inside two of the cube's faces and on the third.
    for p in &mesh.positions {
        let mut coords: Vec<f32> = p.abs().to_array().to_vec();
        coords.sort_by(f32::total_cmp);
        assert!((coords[0] - 0.8).abs() < 1e-5, "{p:?}");
        assert!((coords[1] - 0.8).abs() < 1e-5, "{p:?}");
        assert!((coords[2] - 1.0).abs() < 1e-5, "{p:?}");
    }
    // The new faces (12 strips and 8 corners) are selected.
    assert_eq!(result.faces.len(), 20);
    assert!(result.faces.iter().all(|&f| f >= 6));
    assert_eq!(result.vertices.len(), 24);
}

#[test]
fn cube_all_edges_with_two_and_three_segments_is_closed() {
    for (segments, faces, vertices) in [(2, 54, 56), (3, 98, 96)] {
        let mut mesh = cube();
        let selection = all_edges(&mesh);
        mesh.bevel(&selection, &options(0.25, segments)).unwrap();
        assert_closed(&mesh);
        assert_eq!(mesh.faces.len(), faces, "{segments} segments");
        assert_eq!(mesh.positions.len(), vertices, "{segments} segments");
        assert!(volume(&mesh) > 0.0);
        // Rounding removes material, but never more than the chamfer.
        let v = volume(&mesh);
        assert!(v < 8.0 && v > 7.5, "volume {v}");
        // Original faces stay flat squares inset by the width.
        for face in 0..6 {
            assert_eq!(mesh.faces[face].len(), 4);
            for &v in &mesh.faces[face] {
                let p = mesh.positions[v as usize];
                let mut coords: Vec<f32> = p.abs().to_array().to_vec();
                coords.sort_by(f32::total_cmp);
                assert!((coords[0] - 0.75).abs() < 1e-5 && (coords[1] - 0.75).abs() < 1e-5);
            }
        }
    }
}

#[test]
fn cube_corner_patch_lies_on_the_rolling_sphere_for_circular_profiles() {
    let width = 0.3;
    let mut mesh = cube();
    let selection = all_edges(&mesh);
    mesh.bevel(&selection, &options(width, 4)).unwrap();
    assert_closed(&mesh);
    // Every new vertex near the (1, 1, 1) corner region lies on the sphere
    // of radius `width` around (1 - width)^3, or on a cylinder of an edge.
    let center = Vec3::splat(1.0 - width);
    let mut checked = 0;
    for p in &mesh.positions {
        if p.x > center.x + 1e-4 && p.y > center.y + 1e-4 && p.z > center.z + 1e-4 {
            checked += 1;
            assert!(
                (p.distance(center) - width).abs() < 1e-4,
                "{p:?} is {} from the corner centre",
                p.distance(center)
            );
        }
    }
    // Four segments: per corner 3 quadrant interiors, 3 spoke points and
    // the centre lie strictly inside the octant (profiles lie on its faces).
    assert_eq!(checked, 7);
}

#[test]
fn single_cube_edge_matches_blender_counts_and_rounds_on_a_circle() {
    for segments in 1..=3u32 {
        let mut mesh = cube();
        let edge = bottom_front_edge(&mesh);
        let result = mesh
            .bevel(&MeshSelection::from_edges([edge]), &options(0.2, segments))
            .unwrap();
        assert_closed(&mesh);
        let s = segments as usize;
        assert_eq!(mesh.faces.len(), 6 + s, "{segments} segments");
        assert_eq!(mesh.positions.len(), 8 + 2 * s, "{segments} segments");
        // The two end faces take the profile; the side faces stay quads.
        assert_eq!(
            face_sizes(&mesh),
            if s == 1 {
                BTreeMap::from([(4, 5), (5, 2)])
            } else {
                BTreeMap::from([(4, 4 + s), (4 + s, 2)])
            }
        );
        assert!(max_nonplanarity(&mesh) < 1e-5);
        // New vertices lie on the quarter circle of radius 0.2 around the
        // line y = z = -0.8 at both ends.
        let new: Vec<Vec3> = result
            .vertices
            .iter()
            .map(|&v| mesh.positions[v as usize])
            .collect();
        assert_eq!(new.len(), 2 * (s + 1));
        for p in &new {
            assert!((p.x.abs() - 1.0).abs() < 1e-6, "{p:?}");
            let r = Vec2::new(p.y + 0.8, p.z + 0.8).length();
            assert!((r - 0.2).abs() < 1e-5, "{p:?} at {r}");
            assert!(p.y <= -0.8 + 1e-6 && p.z <= -0.8 + 1e-6, "{p:?}");
        }
        assert_eq!(result.faces.len(), s);
        assert!(result.faces.iter().all(|&f| f >= 6));
        let v = volume(&mesh);
        let removed = 2.0 * 0.04 * (1.0 - std::f32::consts::FRAC_PI_4);
        assert!(
            v < 8.0 - removed + 1e-4 && v > 8.0 - 0.04 - 1e-4,
            "volume {v}"
        );
    }
}

#[test]
fn two_beveled_edges_at_a_corner_share_one_profile() {
    for segments in 1..=3u32 {
        let mut mesh = cube();
        let a = bottom_front_edge(&mesh);
        let b = edge_at(&mesh, Vec3::new(-1., -1., -1.), Vec3::new(-1., 1., -1.));
        mesh.bevel(&MeshSelection::from_edges([a, b]), &options(0.2, segments))
            .unwrap();
        assert_closed(&mesh);
        let s = segments as usize;
        assert_eq!(mesh.faces.len(), 6 + 2 * s, "{segments} segments");
        assert_eq!(mesh.positions.len(), 8 + 3 * s, "{segments} segments");
        // The corner's new vertices: the meet point in the z = -1 face and
        // the point slid up the third edge.
        let meet = find(&mesh, Vec3::new(-0.8, -0.8, -1.0));
        let slid = find(&mesh, Vec3::new(-1.0, -1.0, -0.8));
        if s == 1 {
            assert!(max_nonplanarity(&mesh) < 1e-5);
        }
        // Between them both strips share one profile, averaged from the two
        // edges' profiles (Blender's weld), so it is symmetric about x = y.
        let shared: Vec<Vec3> = mesh
            .positions
            .iter()
            .enumerate()
            .filter(|&(i, p)| i as u32 != meet && i as u32 != slid && p.max_element() < -0.5)
            .map(|(_, p)| *p)
            .collect();
        assert_eq!(shared.len(), s - 1);
        for p in shared {
            assert!(
                (p.x - p.y).abs() < 1e-5 && p.z < -0.8 && p.x < -0.8,
                "{p:?}"
            );
        }
    }
}

#[test]
fn three_beveled_edges_at_a_corner_get_a_patch() {
    for (segments, corner_faces, vertices) in [(1u32, 1usize, 13usize), (2, 3, 20), (3, 7, 28)] {
        let mut mesh = cube();
        let corner = Vec3::splat(-1.0);
        let edges = [
            edge_at(&mesh, corner, Vec3::new(1., -1., -1.)),
            edge_at(&mesh, corner, Vec3::new(-1., 1., -1.)),
            edge_at(&mesh, corner, Vec3::new(-1., -1., 1.)),
        ];
        mesh.bevel(&MeshSelection::from_edges(edges), &options(0.2, segments))
            .unwrap();
        assert_closed(&mesh);
        let s = segments as usize;
        assert_eq!(
            mesh.faces.len(),
            6 + 3 * s + corner_faces,
            "{segments} segments"
        );
        assert_eq!(mesh.positions.len(), vertices, "{segments} segments");
        // Circular profiles meeting at a cube corner round it to a sphere.
        let center = Vec3::splat(-0.8);
        for p in &mesh.positions {
            if p.x < -0.8 && p.y < -0.8 && p.z < -0.8 {
                assert!((p.distance(center) - 0.2).abs() < 1e-4, "{p:?}");
            }
        }
    }
}

#[test]
fn width_modes_measure_like_blender() {
    // Vertex positions for every width mode on a right-angled edge.
    let cases = [
        (BevelWidthMode::Offset, 0.2, 0.2),
        // Width: the chord between the offsets is 0.2.
        (BevelWidthMode::Width, 0.2, 0.2 / 2f32.sqrt()),
        // Depth: the chord is 0.2 from the original edge.
        (BevelWidthMode::Depth, 0.2, 0.2 * 2f32.sqrt()),
        // Percent: 10% of the 2-unit neighbouring edges.
        (BevelWidthMode::Percent, 10.0, 0.2),
    ];
    for (mode, width, offset) in cases {
        let mut mesh = cube();
        let edge = bottom_front_edge(&mesh);
        let options = BevelOptions {
            width,
            width_mode: mode,
            ..BevelOptions::default()
        };
        mesh.bevel(&MeshSelection::from_edges([edge]), &options)
            .unwrap();
        assert_closed(&mesh);
        for x in [-1.0, 1.0] {
            find(&mesh, Vec3::new(x, -1.0 + offset, -1.0));
            find(&mesh, Vec3::new(x, -1.0, -1.0 + offset));
        }
    }
}

// ---------------------------------------------------------------- profiles

/// Profile points of a 4-segment bevel of the bottom front cube edge, in
/// the x = -1 end face, as (y, z).
fn end_profile(profile: f32, segments: u32) -> Vec<Vec2> {
    let mut mesh = cube();
    let edge = bottom_front_edge(&mesh);
    let options = BevelOptions {
        width: 0.2,
        segments,
        profile,
        ..BevelOptions::default()
    };
    let result = mesh
        .bevel(&MeshSelection::from_edges([edge]), &options)
        .unwrap();
    assert_closed(&mesh);
    let mut points: Vec<Vec2> = result
        .vertices
        .iter()
        .map(|&v| mesh.positions[v as usize])
        .filter(|p| p.x < 0.0)
        .map(|p| Vec2::new(p.y, p.z))
        .collect();
    points.sort_by(|a, b| a.x.total_cmp(&b.x));
    assert_eq!(points.len(), segments as usize + 1);
    points
}

#[test]
fn profile_shapes_follow_blenders_superellipse() {
    // 0.5: a circular arc around the offset corner (-0.8, -0.8), evenly
    // spaced.
    let circle = end_profile(0.5, 4);
    let center = Vec2::splat(-0.8);
    for p in &circle {
        assert!((p.distance(center) - 0.2).abs() < 1e-5, "{p:?}");
    }
    let steps: Vec<f32> = circle.windows(2).map(|w| w[0].distance(w[1])).collect();
    for step in &steps {
        assert!((step - steps[0]).abs() < 1e-4, "{steps:?}");
    }
    // 0.25: a straight chamfer between (-1, -0.8) and (-0.8, -1).
    for p in end_profile(0.25, 4) {
        assert!((p.x + p.y + 1.8).abs() < 1e-5, "{p:?}");
    }
    // 1: a square profile through the original edge.
    let square = end_profile(1.0, 2);
    assert!(square[1].distance(Vec2::splat(-1.0)) < 1e-5, "{square:?}");
    // Below 0.25 the profile curves in, past the chamfer towards the arc
    // centre; above 0.5 it bulges out past the circle.
    for p in &end_profile(0.1, 4)[1..4] {
        assert!(p.x + p.y > -1.8 + 1e-3, "{p:?}");
    }
    for p in &end_profile(0.8, 4)[1..4] {
        assert!(p.distance(center) > 0.2 + 1e-3, "{p:?}");
    }
}

// ---------------------------------------------------------------- shapes

#[test]
fn slanted_ends_keep_a_circular_cross_section() {
    // A parallelepiped whose beveled edge runs along x between the
    // perpendicular z = 0 and y = 0 faces, with slanted end faces.
    let (a, b, c) = (
        Vec3::new(2.0, 0.0, 0.0),
        Vec3::new(0.5, 1.0, 0.0),
        Vec3::new(0.3, 0.0, 1.0),
    );
    let mut positions = Vec::new();
    for k in 0..2 {
        for j in 0..2 {
            for i in 0..2 {
                positions.push(a * i as f32 + b * j as f32 + c * k as f32);
            }
        }
    }
    let at = |i: u32, j: u32, k: u32| i + 2 * j + 4 * k;
    let faces = vec![
        vec![at(0, 0, 0), at(0, 1, 0), at(1, 1, 0), at(1, 0, 0)],
        vec![at(0, 0, 1), at(1, 0, 1), at(1, 1, 1), at(0, 1, 1)],
        vec![at(0, 0, 0), at(1, 0, 0), at(1, 0, 1), at(0, 0, 1)],
        vec![at(0, 1, 0), at(0, 1, 1), at(1, 1, 1), at(1, 1, 0)],
        vec![at(0, 0, 0), at(0, 0, 1), at(0, 1, 1), at(0, 1, 0)],
        vec![at(1, 0, 0), at(1, 1, 0), at(1, 1, 1), at(1, 0, 1)],
    ];
    let mut mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    assert!(volume(&mesh) > 0.0);
    let width = 0.2;
    let result = mesh
        .bevel(&MeshSelection::from_edges([[0, 1]]), &options(width, 5))
        .unwrap();
    assert_closed(&mesh);
    assert!(max_nonplanarity(&mesh) < 1e-5);
    // Every profile is the circular cross-section seen along the edge.
    assert_eq!(result.vertices.len(), 12);
    for &v in &result.vertices {
        let p = mesh.positions[v as usize];
        let r = Vec2::new(p.y - width, p.z - width).length();
        assert!((r - width).abs() < 1e-5, "{p:?}");
    }
}

#[test]
fn concave_edge_fillet_adds_material() {
    let mut mesh = l_prism();
    let edge = edge_at(&mesh, Vec3::new(1., 1., 0.), Vec3::new(1., 1., 1.));
    mesh.bevel(&MeshSelection::from_edges([edge]), &options(0.2, 4))
        .unwrap();
    assert_closed(&mesh);
    // A 4-segment fillet of radius 0.2 adds the square minus the polygonal
    // quarter disc around (1.2, 1.2) along the unit-high edge.
    let added = 0.04 * (1.0 - 2.0 * (std::f32::consts::PI / 8.0).sin());
    assert!(
        (volume(&mesh) - (3.0 + added)).abs() < 1e-4,
        "{}",
        volume(&mesh)
    );
    for p in &mesh.positions {
        if p.x > 1.0 + 1e-6 && p.y > 1.0 + 1e-6 {
            assert!(
                (Vec2::new(p.x, p.y).distance(Vec2::splat(1.2)) - 0.2).abs() < 1e-5,
                "{p:?}"
            );
        }
    }
    let mut all = l_prism();
    let selection = all_edges(&all);
    all.bevel(&selection, &options(0.1, 3)).unwrap();
    assert_closed(&all);
    assert!(volume(&all) < 3.0 && volume(&all) > 2.8);
}

#[test]
fn cylinder_rim_loop_keeps_the_cap_polygon() {
    for segments in [1u32, 3] {
        let mut mesh = Mesh::primitive(Primitive::Cylinder);
        let rim: Vec<[u32; 2]> = (0..32)
            .map(|s| edge_key(32 + s, 32 + (s + 1) % 32))
            .collect();
        let result = mesh
            .bevel(&MeshSelection::from_edges(rim), &options(0.1, segments))
            .unwrap();
        assert_closed(&mesh);
        let s = segments as usize;
        assert_eq!(mesh.faces.len(), 34 + 32 * s);
        assert_eq!(mesh.positions.len(), 64 + 32 * s);
        assert_eq!(result.faces.len(), 32 * s);
        let caps: Vec<&Vec<u32>> = mesh.faces.iter().filter(|f| f.len() == 32).collect();
        assert_eq!(caps.len(), 2);
        // The top cap shrinks by the width measured across its edges; the
        // side wall's new vertices slide down the vertical edges.
        let inset = 1.0 - 0.1 / (std::f32::consts::PI / 32.0).cos();
        let top = caps
            .iter()
            .find(|f| mesh.positions[f[0] as usize].y > 0.0)
            .unwrap();
        for &v in top.iter() {
            let p = mesh.positions[v as usize];
            assert!((p.y - 1.0).abs() < 1e-6);
            assert!((Vec2::new(p.x, p.z).length() - inset).abs() < 1e-5, "{p:?}");
        }
        let wall = mesh
            .positions
            .iter()
            .filter(|p| (p.y - 0.9).abs() < 1e-5)
            .count();
        assert_eq!(wall, 32);
    }
}

#[test]
fn plane_boundary_edge_keeps_the_outline_and_linear_uvs() {
    for segments in [1u32, 3] {
        let mut mesh = Mesh::primitive(Primitive::Plane);
        let edge = edge_at(&mesh, Vec3::new(-1., 0., -1.), Vec3::new(-1., 0., 1.));
        mesh.bevel(&MeshSelection::from_edges([edge]), &options(0.2, segments))
            .unwrap();
        assert_consistent(&mesh);
        let s = segments as usize;
        assert_eq!(mesh.faces.len(), 1 + s);
        assert_eq!(mesh.positions.len(), 4 + 2 * s);
        // The outline is still the 2 x 2 square.
        let mut length = 0.0;
        for [a, b] in boundary(&mesh) {
            let (p, q) = (mesh.positions[a as usize], mesh.positions[b as usize]);
            length += p.distance(q);
            for r in [p, q] {
                assert!(r.y.abs() < 1e-6);
                assert!((r.x.abs() - 1.0).abs() < 1e-6 || (r.z.abs() - 1.0).abs() < 1e-6);
            }
        }
        assert!((length - 8.0).abs() < 1e-5);
        find(&mesh, Vec3::new(-0.8, 0.0, -1.0));
        find(&mesh, Vec3::new(-0.8, 0.0, 1.0));
        // The plane's UVs are linear in position: u = (x + 1) / 2,
        // v = (1 - z) / 2, and stay so on every corner.
        let map = mesh.active_uv_map().unwrap();
        for (face, uvs) in mesh.faces.iter().zip(&map.uvs) {
            for (&v, uv) in face.iter().zip(uvs) {
                let p = mesh.positions[v as usize];
                let expected = Vec2::new((p.x + 1.0) / 2.0, (1.0 - p.z) / 2.0);
                assert!(uv.distance(expected) < 1e-5, "{uv:?} at {p:?}");
            }
        }
    }
}

#[test]
fn ngon_neighbours_gain_the_profile_vertices() {
    let mut mesh = Mesh::primitive(Primitive::Cylinder);
    // A vertical side edge: each cap is the face opposite one end.
    mesh.bevel(&MeshSelection::from_edges([[0, 32]]), &options(0.05, 3))
        .unwrap();
    assert_closed(&mesh);
    let mut caps: Vec<usize> = mesh.faces.iter().map(Vec::len).filter(|&n| n > 4).collect();
    caps.sort_unstable();
    assert_eq!(caps, [35, 35]);
    assert_eq!(mesh.faces.len(), 34 + 3);
    assert!(max_nonplanarity(&mesh) < 1e-5);
}

#[test]
fn valence_two_vertices_in_an_edge_chain() {
    // The cube with its bottom front edge split at (0, -1, -1).
    let mut base = cube();
    let mid = base.positions.len() as u32;
    base.positions.push(Vec3::new(0.0, -1.0, -1.0));
    let (a, b) = (
        find(&base, Vec3::new(-1., -1., -1.)),
        find(&base, Vec3::new(1., -1., -1.)),
    );
    for face in &mut base.faces {
        let n = face.len();
        if let Some(k) = (0..n).find(|&k| {
            let (p, q) = (face[k], face[(k + 1) % n]);
            (p == a && q == b) || (p == b && q == a)
        }) {
            face.insert(k + 1, mid);
        }
    }
    base.attributes.uv_maps.clear();
    base.validate().unwrap();
    // Both halves: the chain vertex passes the strip straight through.
    let mut both = base.clone();
    both.bevel(
        &MeshSelection::from_edges([edge_key(a, mid), edge_key(mid, b)]),
        &options(0.2, 2),
    )
    .unwrap();
    assert_closed(&both);
    assert_eq!(both.faces.len(), 6 + 4);
    find(&both, Vec3::new(0.0, -0.8, -1.0));
    find(&both, Vec3::new(0.0, -1.0, -0.8));
    // One half: the chain vertex ends the strip with a tip on the other half.
    let mut half = base.clone();
    half.bevel(
        &MeshSelection::from_edges([edge_key(a, mid)]),
        &options(0.2, 2),
    )
    .unwrap();
    assert_closed(&half);
    find(&half, Vec3::new(0.0, -0.8, -1.0));
    find(&half, Vec3::new(0.0, -1.0, -0.8));
    find(&half, Vec3::new(0.2, -1.0, -1.0));
}

#[test]
fn sphere_and_torus_all_edges_stay_closed() {
    for (primitive, width, segments) in [(Primitive::Sphere, 0.02, 2), (Primitive::Torus, 0.01, 3)]
    {
        let mut mesh = Mesh::primitive(primitive);
        let before = volume(&mesh);
        let selection = all_edges(&mesh);
        mesh.bevel(&selection, &options(width, segments)).unwrap();
        assert_closed(&mesh);
        let after = volume(&mesh);
        assert!(
            after < before && after > 0.95 * before,
            "{before} -> {after}"
        );
    }
    // Scattered edges with a width far larger than the faces still clamp to
    // valid geometry.
    let mut torus = Mesh::primitive(Primitive::Torus);
    let edges: Vec<[u32; 2]> = torus.edges().into_iter().step_by(3).collect();
    torus
        .bevel(&MeshSelection::from_edges(edges), &options(0.3, 1))
        .unwrap();
    assert_consistent(&torus);
}

// ---------------------------------------------------------------- vertices

#[test]
fn vertex_bevel_cuts_a_cube_corner() {
    let mut mesh = cube();
    let corner = find(&mesh, Vec3::splat(-1.0));
    let vertex_options = |segments| BevelOptions {
        affect: BevelAffect::Vertices,
        ..options(0.2, segments)
    };
    let result = mesh
        .bevel(&MeshSelection::from_vertices([corner]), &vertex_options(1))
        .unwrap();
    assert_closed(&mesh);
    assert_eq!(mesh.faces.len(), 7);
    assert_eq!(mesh.positions.len(), 10);
    assert_eq!(face_sizes(&mesh), BTreeMap::from([(3, 1), (4, 3), (5, 3)]));
    assert_eq!(result.faces.len(), 1);
    for p in [
        Vec3::new(-0.8, -1., -1.),
        Vec3::new(-1., -0.8, -1.),
        Vec3::new(-1., -1., -0.8),
    ] {
        find(&mesh, p);
    }
    // More segments round the corner with a patch.
    let mut round = cube();
    round
        .bevel(&MeshSelection::from_vertices([corner]), &vertex_options(3))
        .unwrap();
    assert_closed(&round);
    assert!(volume(&round) < 8.0 && volume(&round) > 8.0 - 0.2f32.powi(3) / 6.0);
    // A near-square shape folds the corner flat: rejected with advice.
    let mut square = cube();
    let error = square
        .bevel(
            &MeshSelection::from_vertices([corner]),
            &BevelOptions {
                profile: 1.0,
                ..vertex_options(2)
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("lower the shape"), "{error}");
    assert_eq!(square, cube());
}

#[test]
fn vertex_bevel_rounds_a_plane_corner() {
    let vertex_options = |segments| BevelOptions {
        affect: BevelAffect::Vertices,
        ..options(0.5, segments)
    };
    let mut mesh = Mesh::primitive(Primitive::Plane);
    let corner = find(&mesh, Vec3::new(-1., 0., -1.));
    mesh.bevel(&MeshSelection::from_vertices([corner]), &vertex_options(1))
        .unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.faces.len(), 1);
    assert_eq!(mesh.faces[0].len(), 5);
    find(&mesh, Vec3::new(-0.5, 0., -1.));
    find(&mesh, Vec3::new(-1., 0., -0.5));

    let mut round = Mesh::primitive(Primitive::Plane);
    round
        .bevel(&MeshSelection::from_vertices([corner]), &vertex_options(4))
        .unwrap();
    assert_consistent(&round);
    assert_eq!(round.faces.len(), 1);
    assert_eq!(round.faces[0].len(), 8);
    // The arc is centred where the offsets cross, (-0.5, 0, -0.5).
    let center = Vec3::new(-0.5, 0.0, -0.5);
    let arc: Vec<Vec3> = round
        .positions
        .iter()
        .copied()
        .filter(|p| p.x < -0.5 + 1e-6 && p.z < -0.5 + 1e-6)
        .collect();
    assert_eq!(arc.len(), 5);
    for p in arc {
        assert!((p.distance(center) - 0.5).abs() < 1e-5, "{p:?}");
    }
}

#[test]
fn loose_vertices_are_kept_and_skipped() {
    let mut base = cube();
    let loose = base.positions.len() as u32;
    base.positions.push(Vec3::new(5.0, 5.0, 5.0));
    base.validate().unwrap();
    let mut edges = base.clone();
    let edge = bottom_front_edge(&edges);
    edges
        .bevel(&MeshSelection::from_edges([edge]), &options(0.2, 2))
        .unwrap();
    find(&edges, Vec3::splat(5.0));
    assert_eq!(edges.positions.len(), 8 + 4 + 1);

    let corner = find(&base, Vec3::splat(-1.0));
    let vertex_options = BevelOptions {
        affect: BevelAffect::Vertices,
        ..options(0.2, 1)
    };
    let mut vertices = base.clone();
    vertices
        .bevel(
            &MeshSelection::from_vertices([corner, loose]),
            &vertex_options,
        )
        .unwrap();
    find(&vertices, Vec3::splat(5.0));
    assert_eq!(vertices.faces.len(), 7);
    let mut only_loose = base.clone();
    let error = only_loose
        .bevel(&MeshSelection::from_vertices([loose]), &vertex_options)
        .unwrap_err();
    assert!(error.to_string().contains("Select vertices"), "{error}");
    assert_eq!(only_loose, base);
}

// ---------------------------------------------------------------- clamping

#[test]
fn clamp_overlap_limits_the_width_and_unclamped_overlap_fails() {
    let mut clamped = cube();
    let selection = all_edges(&clamped);
    clamped.bevel(&selection, &options(1.5, 2)).unwrap();
    assert_closed(&clamped);
    // Offsets from opposite edges of a face meet at width 1: clamping
    // stops just short of that.
    let inset = clamped
        .positions
        .iter()
        .map(|p| {
            let mut c = p.abs().to_array();
            c.sort_by(f32::total_cmp);
            c[0]
        })
        .fold(f32::MAX, f32::min);
    assert!(inset > 0.0 && inset < 0.05, "{inset}");

    let mut unclamped = cube();
    let error = unclamped
        .bevel(
            &selection,
            &BevelOptions {
                clamp_overlap: false,
                ..options(1.5, 2)
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    assert_eq!(unclamped, cube());
    // Widths that fit are left alone either way.
    let mut fits = cube();
    fits.bevel(
        &selection,
        &BevelOptions {
            clamp_overlap: false,
            ..options(0.9, 1)
        },
    )
    .unwrap();
    find(&fits, Vec3::new(0.1, 0.1, 1.0));
}

// ---------------------------------------------------------------- attributes

#[test]
fn planar_grid_bevels_keep_uvs_and_weights_linear() {
    for segments in 1..=3u32 {
        // One interior edge.
        let mut mesh = grid(4);
        let edge = edge_at(&mesh, Vec3::new(2., 0., 1.), Vec3::new(2., 0., 2.));
        mesh.bevel(&MeshSelection::from_edges([edge]), &options(0.25, segments))
            .unwrap();
        assert_consistent(&mesh);
        assert_eq!(boundary(&mesh).len(), 16);
        assert!(max_nonplanarity(&mesh) < 1e-6);
        assert_linear_attributes(&mesh, 4);

        // A loop across the grid, through interior vertices.
        let mut loop_mesh = grid(4);
        let edges: Vec<[u32; 2]> = (0..4)
            .map(|j| {
                edge_at(
                    &loop_mesh,
                    Vec3::new(2., 0., j as f32),
                    Vec3::new(2., 0., j as f32 + 1.0),
                )
            })
            .collect();
        loop_mesh
            .bevel(&MeshSelection::from_edges(edges), &options(0.25, segments))
            .unwrap();
        assert_consistent(&loop_mesh);
        assert_linear_attributes(&loop_mesh, 4);
        // Loop Slide keeps the new vertices on the crossing grid lines.
        for j in 1..4 {
            for x in [1.75, 2.25] {
                find(&loop_mesh, Vec3::new(x, 0.0, j as f32));
            }
        }
    }
}

#[test]
fn seams_and_sharp_flags_stay_off_the_strip() {
    let mut mesh = cube();
    let edge = bottom_front_edge(&mesh);
    let side = edge_at(&mesh, Vec3::new(-1., -1., -1.), Vec3::new(-1., 1., -1.));
    mesh.set_seams([edge, side], true).unwrap();
    mesh.set_sharp_edges([edge], true).unwrap();
    mesh.bevel(&MeshSelection::from_edges([edge]), &options(0.2, 2))
        .unwrap();
    assert_closed(&mesh);
    // The unbeveled seam keeps its remaining part; the beveled edge's
    // flags do not spread onto the strip.
    let remaining = edge_at(&mesh, Vec3::new(-1., -0.8, -1.), Vec3::new(-1., 1., -1.));
    assert_eq!(mesh.attributes.seams, BTreeSet::from([remaining]));
    assert!(mesh.attributes.sharp_edges.is_empty());
}

// ---------------------------------------------------------------- failures

#[test]
fn failures_leave_the_mesh_unchanged() {
    let original = cube();
    let edge = bottom_front_edge(&original);
    let fail = |mesh: &mut Mesh, selection: &MeshSelection, options: &BevelOptions| {
        let error = mesh.bevel(selection, options).unwrap_err().to_string();
        assert!(!error.is_empty());
        error
    };
    let mut mesh = original.clone();
    let one = MeshSelection::from_edges([edge]);
    // Empty selections.
    assert!(fail(&mut mesh, &MeshSelection::new(), &options(0.1, 1)).contains("Select edges"));
    let vertices = BevelOptions {
        affect: BevelAffect::Vertices,
        ..options(0.1, 1)
    };
    assert!(fail(&mut mesh, &one, &vertices).contains("Select vertices"));
    // Selections that are not part of the mesh.
    let diagonal = edge_at(&original, Vec3::splat(-1.0), Vec3::splat(1.0));
    fail(
        &mut mesh,
        &MeshSelection::from_edges([diagonal]),
        &options(0.1, 1),
    );
    fail(
        &mut mesh,
        &MeshSelection::from_edges([[0, 99]]),
        &options(0.1, 1),
    );
    fail(&mut mesh, &MeshSelection::from_vertices([99]), &vertices);
    // Invalid options.
    for bad in [
        options(0.0, 1),
        options(-1.0, 1),
        options(f32::NAN, 1),
        options(f32::INFINITY, 1),
        options(0.1, 0),
        options(0.1, 65),
        BevelOptions {
            profile: 1.5,
            ..options(0.1, 1)
        },
        BevelOptions {
            profile: f32::NAN,
            ..options(0.1, 1)
        },
        BevelOptions {
            width_mode: BevelWidthMode::Percent,
            ..options(150.0, 1)
        },
        BevelOptions {
            miter_outer: BevelMiter::Patch,
            ..options(0.1, 1)
        },
        BevelOptions {
            miter_inner: BevelMiter::Arc,
            ..options(0.1, 1)
        },
    ] {
        fail(&mut mesh, &one, &bad);
    }
    assert_eq!(mesh, original);

    // A non-manifold edge: a third face on the bottom front edge.
    let mut fin = cube();
    let tip = fin.positions.len() as u32;
    fin.positions.push(Vec3::new(0.0, -2.0, -2.0));
    let [a, b] = bottom_front_edge(&fin);
    fin.faces.push(vec![a, b, tip]);
    fin.attributes.uv_maps.clear();
    let fin_before = fin.clone();
    let error = fail(
        &mut fin,
        &MeshSelection::from_edges([[a, b]]),
        &options(0.1, 1),
    );
    assert!(error.contains("non-manifold"), "{error}");
    assert_eq!(fin, fin_before);

    // Faces around a beveled vertex must be consistently wound.
    let mut flipped = cube();
    flipped.attributes.uv_maps.clear();
    let [a, b] = bottom_front_edge(&flipped);
    let face = flipped
        .faces
        .iter()
        .position(|f| f.contains(&a) && !f.contains(&b))
        .unwrap();
    flipped.reverse_face(face);
    let flipped_before = flipped.clone();
    let error = fail(
        &mut flipped,
        &MeshSelection::from_edges([[a, b]]),
        &options(0.1, 1),
    );
    assert!(error.contains("orient"), "{error}");
    assert_eq!(flipped, flipped_before);

    // Output past the size limit is refused before anything is built.
    let mut torus = Mesh::primitive(Primitive::Torus);
    let torus_before = torus.clone();
    let selection = all_edges(&torus);
    let error = fail(&mut torus, &selection, &options(0.001, 64));
    assert!(error.contains("two million"), "{error}");
    assert_eq!(torus, torus_before);
}

// ---------------------------------------------------------------- API

#[test]
fn options_round_trip_through_serde_with_blender_defaults() {
    let defaults = BevelOptions::default();
    assert_eq!(defaults.width, 0.1);
    assert_eq!(defaults.segments, 1);
    assert_eq!(defaults.profile, 0.5);
    assert!(defaults.clamp_overlap && defaults.loop_slide);
    let parsed: BevelOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(parsed, defaults);

    let custom = BevelOptions {
        affect: BevelAffect::Vertices,
        width: 12.5,
        width_mode: BevelWidthMode::Percent,
        segments: 7,
        profile: 0.7,
        clamp_overlap: false,
        loop_slide: false,
        miter_outer: BevelMiter::Sharp,
        miter_inner: BevelMiter::Sharp,
    };
    let json = serde_json::to_string(&custom).unwrap();
    assert!(json.contains("\"affect\":\"vertices\""), "{json}");
    assert!(json.contains("\"width_mode\":\"percent\""), "{json}");
    assert!(json.contains("\"miter_outer\":\"sharp\""), "{json}");
    assert_eq!(serde_json::from_str::<BevelOptions>(&json).unwrap(), custom);
    let partial: BevelOptions =
        serde_json::from_str(r#"{"segments": 3, "miter_inner": "arc"}"#).unwrap();
    assert_eq!(partial.segments, 3);
    assert_eq!(partial.miter_inner, BevelMiter::Arc);
    assert_eq!(partial.width, 0.1);
}

#[test]
fn edges_above_angle_finds_creases_only() {
    let cube = cube();
    assert_eq!(cube.edges_above_angle(30f32.to_radians()).len(), 12);
    assert!(cube.edges_above_angle(95f32.to_radians()).is_empty());
    assert!(grid(3).edges_above_angle(1e-3).is_empty());
    let cylinder = Mesh::primitive(Primitive::Cylinder);
    let rims = cylinder.edges_above_angle(30f32.to_radians());
    assert_eq!(rims.len(), 64);
    assert!(rims.iter().all(|&[a, b]| (a < 32) == (b < 32)));
    // Every side edge bends by 360 / 32 degrees.
    assert_eq!(cylinder.edges_above_angle(10f32.to_radians()).len(), 96);
    // Open boundaries never count.
    assert!(
        Mesh::primitive(Primitive::Plane)
            .edges_above_angle(0.0)
            .is_empty()
    );
}

#[test]
fn beveled_matches_bevel_and_leaves_the_source_alone() {
    let source = cube();
    let edges: BTreeSet<[u32; 2]> = source.edges_above_angle(30f32.to_radians());
    let options = options(0.15, 2);
    let modified = source.beveled(&edges, &options).unwrap();
    let mut edited = source.clone();
    edited
        .bevel(&MeshSelection::from_edges(edges.iter().copied()), &options)
        .unwrap();
    assert_eq!(modified, edited);
    assert_eq!(source, cube());
    assert_eq!(source.beveled(&BTreeSet::new(), &options).unwrap(), source);
    // Vertex mode bevels the edges' endpoints.
    let vertex_options = BevelOptions {
        affect: BevelAffect::Vertices,
        ..options.clone()
    };
    let edge = bottom_front_edge(&source);
    let corners = source
        .beveled(&BTreeSet::from([edge]), &vertex_options)
        .unwrap();
    let mut expected = source.clone();
    expected
        .bevel(&MeshSelection::from_vertices(edge), &vertex_options)
        .unwrap();
    assert_eq!(corners, expected);
    assert!(
        source
            .beveled(&BTreeSet::from([[0, 99]]), &options)
            .is_err()
    );
}

// ------------------------------------------------------- flat triangulations

/// A box of the given half extents, every face split into two triangles along
/// one of its diagonals.
fn triangulated_box(half: Vec3) -> Mesh {
    let mut mesh = cube();
    for p in &mut mesh.positions {
        *p *= half;
    }
    mesh.clear_attributes();
    mesh.faces = mesh
        .faces
        .iter()
        .flat_map(|f| [vec![f[0], f[1], f[2]], vec![f[0], f[2], f[3]]])
        .collect();
    mesh.validate().unwrap();
    mesh
}

/// Every new vertex on the outer planes of a box keeps `width` from both of
/// the edges it moved in from.
fn assert_even_offsets(mesh: &Mesh, half: Vec3, width: f32, what: &str) {
    for p in &mesh.positions {
        let inset = half - p.abs();
        let mut offsets = inset.to_array();
        offsets.sort_by(f32::total_cmp);
        assert!(
            offsets[0].abs() < 1e-5
                && (offsets[1] - width).abs() < 1e-5
                && (offsets[2] - width).abs() < 1e-5,
            "{what}: {p} is inset by {inset}"
        );
    }
}

#[test]
fn flat_diagonals_do_not_skew_a_bevel() {
    for half in [
        Vec3::ONE,
        Vec3::new(2.0, 1.0, 1.0),
        Vec3::new(10.0, 1.0, 1.0),
        Vec3::new(1.0, 0.2, 5.0),
    ] {
        let width = 0.1 * half.min_element();
        let base = triangulated_box(half);
        let creases = base.edges_above_angle(0.5);
        assert_eq!(creases.len(), 12);
        let mut mesh = base.clone();
        mesh.bevel(&MeshSelection::from_edges(creases), &options(width, 1))
            .unwrap();
        assert_closed(&mesh);
        assert_even_offsets(&mesh, half, width, &format!("{half}"));
        assert!(max_nonplanarity(&mesh) < 1e-5);
    }
}

#[test]
fn a_single_bevel_ends_square_on_a_triangulated_box() {
    let half = Vec3::new(4.0, 1.0, 2.0);
    let whole = {
        let mut mesh = cube();
        for p in &mut mesh.positions {
            *p *= half;
        }
        mesh.clear_attributes();
        mesh
    };
    let split = triangulated_box(half);
    for edge in whole.edges() {
        for segments in [1, 4] {
            let [a, b] = [&whole, &split].map(|base| {
                let mut mesh = base.clone();
                mesh.bevel(&MeshSelection::from_edges([edge]), &options(0.2, segments))
                    .unwrap();
                assert_closed(&mesh);
                mesh
            });
            // The same solid, however its faces are divided.
            assert!((volume(&a) - volume(&b)).abs() < 1e-4, "{edge:?}");
            for p in &a.positions {
                assert!(
                    b.positions.iter().any(|q| q.distance(*p) < 1e-5),
                    "{edge:?} with {segments} segments: {p} is missing"
                );
            }
            assert!(max_nonplanarity(&b) < 1e-5);
        }
    }
}

#[test]
fn clamp_overlap_stops_before_a_nearby_hole() {
    // A 40 x 40 plate with a square hole 3 from its edge. Two bevels of width
    // 2 do not fit into the 3 between them.
    let block = |low: Vec3, high: Vec3| {
        let mut mesh = cube();
        for p in &mut mesh.positions {
            *p = (low + high) * 0.5 + *p * (high - low) * 0.5;
        }
        mesh.clear_attributes();
        mesh
    };
    let plate = block(Vec3::ZERO, Vec3::new(40.0, 10.0, 40.0))
        .boolean(
            &block(Vec3::new(10.0, -1.0, 3.0), Vec3::new(30.0, 11.0, 20.0)),
            supersolid_core::BooleanOperation::Difference,
            &Default::default(),
        )
        .unwrap();
    let creases = MeshSelection::from_edges(plate.edges_above_angle(0.5));
    let mut mesh = plate.clone();
    mesh.bevel(&creases, &options(2.0, 1)).unwrap();
    assert_closed(&mesh);
    // The outer bevel stops just short of the hole's, not at half the width.
    let inset = mesh
        .positions
        .iter()
        .filter(|p| p.y > 9.999 && p.z < 3.0)
        .map(|p| p.z)
        .fold(f32::MAX, f32::min);
    assert!((1.4..1.5).contains(&inset), "{inset}");
    // Nothing overlaps: the flat top covers the outline less the hole.
    let top: f32 = (0..mesh.faces.len())
        .filter(|&f| mesh.face_normal(f).y > 0.999)
        .map(|f| face_area(&mesh, f))
        .sum();
    let expected = (40.0 - 2.0 * inset).powi(2) - (20.0 + 2.0 * inset) * (17.0 + 2.0 * inset);
    assert!((top - expected).abs() < 0.05, "{top} against {expected}");
    // Without the clamp it is refused, not folded.
    let mut unclamped = plate.clone();
    let error = unclamped
        .bevel(
            &creases,
            &BevelOptions {
                clamp_overlap: false,
                ..options(2.0, 1)
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("overlap"), "{error}");
    assert_eq!(unclamped, plate);
}
