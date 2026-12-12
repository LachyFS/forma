//! General bevel: topology, geometry, profiles, clamping and attributes.
use meshmallow_core::{
    BevelAffect, BevelMiter, BevelOptions, BevelWidthMode, Mesh, MeshSelection, Primitive, Vec2,
    Vec3,
};
use std::collections::{BTreeMap, BTreeSet};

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

/// Every face is planar within `tolerance` of its first vertex's plane.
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

fn face_sizes(mesh: &Mesh) -> BTreeMap<usize, usize> {
    let mut sizes = BTreeMap::new();
    for face in &mesh.faces {
        *sizes.entry(face.len()).or_insert(0) += 1;
    }
    sizes
}

fn cube_edge(a: Vec3, b: Vec3) -> [u32; 2] {
    let mesh = cube();
    let find = |p: Vec3| {
        mesh.positions
            .iter()
            .position(|q| q.distance(p) < 1e-6)
            .unwrap() as u32
    };
    let (a, b) = (find(a), find(b));
    [a.min(b), a.max(b)]
}

/// Distance from `p` to the infinite line through `a` and `b`.
fn line_distance(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let d = (b - a).normalize();
    let v = p - a;
    (v - d * v.dot(d)).length()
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
