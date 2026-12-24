//! Dissolve vertices, edges and faces, and Limited Dissolve.
use std::collections::{BTreeMap, BTreeSet};
use supersolid_core::{
    DissolveEdgesOptions, DissolveFacesOptions, DissolveVerticesOptions, LimitedDissolveOptions,
    Mat4, Mesh, MeshSelection, Primitive, Vec2, Vec3,
};

/// A planar grid on XZ (y = 0) of `nx` by `nz` unit quads, wound to face +Y,
/// with UVs u = x, v = -z and a weight layer w = x / 2.
fn grid(nx: u32, nz: u32) -> Mesh {
    let mut positions = Vec::new();
    for z in 0..=nz {
        for x in 0..=nx {
            positions.push(Vec3::new(x as f32, 0.0, -(z as f32)));
        }
    }
    let mut faces = Vec::new();
    for z in 0..nz {
        for x in 0..nx {
            let i = z * (nx + 1) + x;
            faces.push(vec![i, i + 1, i + nx + 2, i + nx + 1]);
        }
    }
    with_linear_attributes(Mesh::new(positions, faces))
}

fn with_linear_attributes(mut mesh: Mesh) -> Mesh {
    mesh.add_uv_map("UVMap").unwrap();
    let uvs = mesh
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
    mesh.add_weight_layer("w", 0.0).unwrap();
    let weights = mesh.positions.iter().map(|p| p.x * 0.5).collect();
    mesh.weight_layer_mut("w").unwrap().weights = weights;
    mesh.validate().unwrap();
    mesh
}

/// Index of the grid vertex at (x, z) in a grid `nx` wide.
fn at(nx: u32, x: u32, z: u32) -> u32 {
    z * (nx + 1) + x
}

fn assert_linear_uvs_and_weights(mesh: &Mesh) {
    let map = mesh.uv_map("UVMap").unwrap();
    assert_eq!(map.uvs.len(), mesh.faces.len());
    for (uvs, face) in map.uvs.iter().zip(&mesh.faces) {
        assert_eq!(uvs.len(), face.len());
        for (uv, &v) in uvs.iter().zip(face) {
            let p = mesh.positions[v as usize];
            assert!(uv.distance(Vec2::new(p.x, -p.z)) < 1e-5, "{uv:?} at {p:?}");
        }
    }
    let weights = &mesh.weight_layer("w").unwrap().weights;
    assert_eq!(weights.len(), mesh.positions.len());
    for (w, p) in weights.iter().zip(&mesh.positions) {
        assert!((w - p.x * 0.5).abs() < 1e-5);
    }
}

/// A closed box whose six sides are each an `n` by `n` grid of quads.
fn box_grid(n: u32) -> Mesh {
    let sides = [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (-Vec3::X, Vec3::Z, Vec3::Y),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (-Vec3::Y, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (-Vec3::Z, Vec3::Y, Vec3::X),
    ];
    let mut mesh = Mesh::default();
    for (normal, u, v) in sides {
        let first = mesh.positions.len() as u32;
        for j in 0..=n {
            for i in 0..=n {
                let s = -1.0 + 2.0 * i as f32 / n as f32;
                let t = -1.0 + 2.0 * j as f32 / n as f32;
                mesh.positions.push(normal + u * s + v * t);
            }
        }
        for j in 0..n {
            for i in 0..n {
                let a = first + j * (n + 1) + i;
                mesh.faces.push(vec![a, a + 1, a + n + 2, a + n + 1]);
            }
        }
    }
    mesh.merge_by_distance(None, 1e-5).unwrap();
    mesh.add_uv_map("UVMap").unwrap();
    assert_closed_manifold(&mesh);
    mesh
}

/// Every edge is used by exactly two faces, once in each direction.
fn assert_closed_manifold(mesh: &Mesh) {
    let mut uses: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for face in &mesh.faces {
        for (k, &a) in face.iter().enumerate() {
            *uses.entry((a, face[(k + 1) % face.len()])).or_default() += 1;
        }
    }
    for (&(a, b), &count) in &uses {
        assert_eq!(
            count, 1,
            "edge {a}->{b} used {count} times in one direction"
        );
        assert_eq!(uses.get(&(b, a)), Some(&1), "edge {a}-{b} is open");
    }
}

/// No directed edge is used twice.
fn assert_consistent_winding(mesh: &Mesh) {
    let mut seen = BTreeSet::new();
    for face in &mesh.faces {
        for (k, &a) in face.iter().enumerate() {
            assert!(
                seen.insert((a, face[(k + 1) % face.len()])),
                "edge {a} repeated"
            );
        }
    }
}

fn face_sizes(mesh: &Mesh) -> Vec<usize> {
    let mut sizes: Vec<usize> = mesh.faces.iter().map(Vec::len).collect();
    sizes.sort_unstable();
    sizes
}

// ---------------------------------------------------------------- vertices

#[test]
fn dissolving_an_interior_vertex_merges_its_fan_into_one_polygon() {
    let mut mesh = grid(2, 2);
    let report = mesh
        .dissolve_vertices(
            &MeshSelection::from_vertices([at(2, 1, 1)]),
            &DissolveVerticesOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 1);
    assert_eq!(mesh.faces[0].len(), 8);
    assert_eq!(mesh.positions.len(), 8);
    assert_eq!(report.faces_removed, 3);
    assert_eq!(report.vertices_removed, 1);
    assert_eq!(report.skipped, 0);
    assert_eq!(report.selection.faces, [0].into_iter().collect());
    assert_eq!(report.selection.vertices.len(), 8);
    assert!(mesh.face_normal(0).y > 0.99);
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn face_split_keeps_the_corners_of_the_surrounding_faces() {
    let mut mesh = grid(2, 2);
    let report = mesh
        .dissolve_vertices(
            &MeshSelection::from_vertices([at(2, 1, 1)]),
            &DissolveVerticesOptions { face_split: true },
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(face_sizes(&mesh), vec![3, 3, 3, 3, 4]);
    assert_eq!(report.selection.faces.len(), 5);
    assert_consistent_winding(&mesh);
    for f in 0..mesh.faces.len() {
        assert!(mesh.face_normal(f).y > 0.99);
    }
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn dissolving_two_edge_and_boundary_vertices() {
    // A corner of a single quad: the quad loses that corner.
    let mut mesh = grid(1, 1);
    mesh.dissolve_vertices(
        &MeshSelection::from_vertices([0]),
        &DissolveVerticesOptions::default(),
    )
    .unwrap();
    assert_eq!(mesh.faces, vec![vec![0, 2, 1]]);
    assert_linear_uvs_and_weights(&mesh);

    // A boundary vertex with three edges: its two quads merge and it goes.
    let mut mesh = grid(2, 1);
    let report = mesh
        .dissolve_vertices(
            &MeshSelection::from_vertices([1]),
            &DissolveVerticesOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(face_sizes(&mesh), vec![5]);
    assert_eq!(report.vertices_removed, 1);
    assert_linear_uvs_and_weights(&mesh);

    // A two-edge vertex in the middle of an edge shared by two faces.
    let positions = vec![
        Vec3::new(0., 0., 0.),
        Vec3::new(1., 0., 0.),
        Vec3::new(1., 0., -0.5),
        Vec3::new(1., 0., -1.),
        Vec3::new(0., 0., -1.),
        Vec3::new(2., 0., 0.),
        Vec3::new(2., 0., -1.),
    ];
    let faces = vec![vec![0, 1, 2, 3, 4], vec![1, 5, 6, 3, 2]];
    let mut mesh = with_linear_attributes(Mesh::new(positions, faces));
    let report = mesh
        .dissolve_vertices(
            &MeshSelection::from_vertices([2]),
            &DissolveVerticesOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(face_sizes(&mesh), vec![4, 4]);
    assert_eq!(report.selection.faces.len(), 2);
    assert_consistent_winding(&mesh);
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn dissolving_a_box_face_centre_keeps_the_box_closed() {
    let mut mesh = box_grid(2);
    // The centre of the +X side.
    let centre = mesh
        .positions
        .iter()
        .position(|p| p.distance(Vec3::X) < 1e-6)
        .unwrap() as u32;
    let before = mesh.faces.len();
    mesh.dissolve_vertices(
        &MeshSelection::from_vertices([centre]),
        &DissolveVerticesOptions::default(),
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), before - 3);
    assert_closed_manifold(&mesh);
    assert_eq!(face_sizes(&mesh).last(), Some(&8));
}

#[test]
fn dissolving_a_sphere_pole_makes_a_closed_cap() {
    let mut mesh = Mesh::primitive(Primitive::Sphere);
    mesh.dissolve_vertices(
        &MeshSelection::from_vertices([0]),
        &DissolveVerticesOptions::default(),
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(face_sizes(&mesh).last(), Some(&32));
    let map = mesh.active_uv_map().unwrap();
    assert!(map.uvs.iter().flatten().all(|uv| uv.is_finite()));
}

#[test]
fn vertex_dissolve_skips_what_it_cannot_do_and_fails_atomically() {
    // A triangle cannot lose a corner.
    let triangle = Mesh::new(vec![Vec3::ZERO, Vec3::X, Vec3::Z], vec![vec![0, 1, 2]]);
    let mut mesh = triangle.clone();
    assert!(
        mesh.dissolve_vertices(
            &MeshSelection::from_vertices([0]),
            &DissolveVerticesOptions::default()
        )
        .is_err()
    );
    assert_eq!(mesh, triangle);

    // Three faces on one edge: its vertices are skipped.
    let fin = Mesh::new(
        vec![
            Vec3::new(0., 0., 0.),
            Vec3::new(0., 1., 0.),
            Vec3::new(1., 0., 0.),
            Vec3::new(-1., 0., 0.),
            Vec3::new(0., 0., 1.),
        ],
        vec![vec![0, 1, 2], vec![1, 0, 3], vec![0, 1, 4]],
    );
    let mut mesh = fin.clone();
    assert!(
        mesh.dissolve_vertices(
            &MeshSelection::from_vertices([0, 1]),
            &DissolveVerticesOptions::default()
        )
        .is_err()
    );
    assert_eq!(mesh, fin);

    // A cube corner would merge three sides into a folded hexagon that is
    // not a valid polygon: the corner is skipped and nothing changes.
    let cube = Mesh::primitive(Primitive::Cube);
    let mut mesh = cube.clone();
    assert!(
        mesh.dissolve_vertices(
            &MeshSelection::from_vertices([6]),
            &DissolveVerticesOptions::default()
        )
        .is_err()
    );
    assert_eq!(mesh, cube);

    // A good vertex and a skipped one (a triangle corner): the good one
    // dissolves and the other is reported.
    let mut mesh = grid(2, 2);
    mesh.positions.push(Vec3::new(3.0, 0.0, 0.0));
    mesh.faces.push(vec![2, 9, 5]);
    for map in &mut mesh.attributes.uv_maps {
        map.uvs.push(vec![
            Vec2::new(2.0, 0.0),
            Vec2::new(3.0, 0.0),
            Vec2::new(2.0, 1.0),
        ]);
    }
    for layer in &mut mesh.attributes.weights {
        layer.weights.push(1.5);
    }
    mesh.validate().unwrap();
    let report = mesh
        .dissolve_vertices(
            &MeshSelection::from_vertices([at(2, 1, 1), 9]),
            &DissolveVerticesOptions::default(),
        )
        .unwrap();
    assert_eq!(report.skipped, 1);
    assert_eq!(face_sizes(&mesh), vec![3, 8]);
    assert_linear_uvs_and_weights(&mesh);

    let original = grid(2, 2);
    for selection in [
        MeshSelection::new(),
        MeshSelection::from_vertices([100]),
        MeshSelection::from_faces([9]),
    ] {
        let mut mesh = original.clone();
        assert!(
            mesh.dissolve_vertices(&selection, &DissolveVerticesOptions::default())
                .is_err()
        );
        assert_eq!(mesh, original);
    }
}

#[test]
fn loose_selected_vertices_are_deleted_and_unselected_ones_kept() {
    let mut mesh = grid(2, 2);
    mesh.positions.push(Vec3::new(5., 0., 0.));
    mesh.positions.push(Vec3::new(6., 0., 0.));
    for layer in &mut mesh.attributes.weights {
        layer.weights.extend([2.5, 3.0]);
    }
    mesh.validate().unwrap();
    mesh.dissolve_vertices(
        &MeshSelection::from_vertices([at(2, 1, 1), 9]),
        &DissolveVerticesOptions::default(),
    )
    .unwrap();
    mesh.validate().unwrap();
    // Nine grid vertices minus the centre, the selected loose vertex gone,
    // the unselected loose vertex kept.
    assert_eq!(mesh.positions.len(), 9);
    assert!(mesh.positions.contains(&Vec3::new(6., 0., 0.)));
    assert!(!mesh.positions.contains(&Vec3::new(5., 0., 0.)));
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn removing_a_vertex_between_two_seams_keeps_the_joined_seam() {
    let mut mesh = grid(2, 1);
    // Bottom boundary 0-1-2 marked as seam; vertex 1 is removed.
    mesh.set_seams([[0, 1], [1, 2]], true).unwrap();
    mesh.set_sharp_edges([[1, 4]], true).unwrap();
    mesh.dissolve_vertices(
        &MeshSelection::from_vertices([1]),
        &DissolveVerticesOptions::default(),
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.attributes.seams.len(), 1);
    let [a, b] = *mesh.attributes.seams.first().unwrap();
    let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
    assert!(pa.z.abs() < 1e-6 && pb.z.abs() < 1e-6 && (pa.x - pb.x).abs() > 1.5);
    // The dissolved sharp edge is gone.
    assert!(mesh.attributes.sharp_edges.is_empty());
}

// ------------------------------------------------------------------- edges

#[test]
fn dissolving_the_middle_edge_merges_two_quads() {
    let base = grid(2, 1);
    let mut mesh = base.clone();
    let report = mesh
        .dissolve_edges(
            &MeshSelection::from_edges([[1, 4]]),
            &DissolveEdgesOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 1);
    assert_eq!(
        mesh.faces[0].len(),
        4,
        "the two-edge ends are dissolved too"
    );
    assert_eq!(report.vertices_removed, 2);
    assert_eq!(report.faces_removed, 1);
    assert_linear_uvs_and_weights(&mesh);

    let mut mesh = base.clone();
    mesh.dissolve_edges(
        &MeshSelection::from_edges([[1, 4]]),
        &DissolveEdgesOptions {
            dissolve_vertices: false,
        },
    )
    .unwrap();
    assert_eq!(face_sizes(&mesh), vec![6]);
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn dissolving_the_inner_edges_of_a_box_side_keeps_it_closed() {
    let mut mesh = box_grid(2);
    let on_side = |p: Vec3| (p.x - 1.0).abs() < 1e-6;
    let edges: Vec<[u32; 2]> = mesh
        .edges()
        .into_iter()
        .filter(|&[a, b]| {
            let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
            on_side(pa)
                && on_side(pb)
                && (pa.y.abs() < 1e-6 || pa.z.abs() < 1e-6)
                && (pb.y.abs() < 1e-6 || pb.z.abs() < 1e-6)
                && (pa + pb).length() > 0.0
                && ((pa.y.abs() < 1e-6 && pb.y.abs() < 1e-6)
                    || (pa.z.abs() < 1e-6 && pb.z.abs() < 1e-6))
        })
        .collect();
    assert_eq!(edges.len(), 4);
    let report = mesh
        .dissolve_edges(
            &MeshSelection::from_edges(edges),
            &DissolveEdgesOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.faces.len(), 24 - 3);
    assert_eq!(report.selection.faces.len(), 1);
    assert_eq!(report.vertices_removed, 1, "the side centre vanishes");
}

#[test]
fn edges_around_a_hole_leave_one_edge_and_report_it() {
    let mut mesh = grid(3, 3);
    // The edges between consecutive faces of the ring around the centre.
    let centre = 4;
    let ring: Vec<usize> = (0..9).filter(|&f| f != centre).collect();
    let mut edges = Vec::new();
    for &f in &ring {
        for &g in &ring {
            let shared: Vec<u32> = mesh.faces[f]
                .iter()
                .copied()
                .filter(|v| mesh.faces[g].contains(v))
                .collect();
            if f < g && shared.len() == 2 {
                edges.push([shared[0], shared[1]]);
            }
        }
    }
    assert_eq!(edges.len(), 8);
    let report = mesh
        .dissolve_edges(
            &MeshSelection::from_edges(edges),
            &DissolveEdgesOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert!(report.skipped >= 1);
    assert!(mesh.faces.len() < 9);
    assert_consistent_winding(&mesh);
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn edge_dissolve_rejects_boundary_only_and_bad_selections() {
    let original = grid(2, 1);
    for selection in [
        MeshSelection::new(),
        MeshSelection::from_edges([[0, 1]]),
        MeshSelection::from_edges([[0, 4]]),
        MeshSelection::from_edges([[0, 99]]),
    ] {
        let mut mesh = original.clone();
        assert!(
            mesh.dissolve_edges(&selection, &DissolveEdgesOptions::default())
                .is_err()
        );
        assert_eq!(mesh, original);
    }
    // Inconsistent winding across the edge: nothing can be dissolved.
    let mut flipped = original.clone();
    flipped.reverse_face(1);
    let before = flipped.clone();
    assert!(
        flipped
            .dissolve_edges(
                &MeshSelection::from_edges([[1, 4]]),
                &DissolveEdgesOptions::default()
            )
            .is_err()
    );
    assert_eq!(flipped, before);
}

#[test]
fn dissolving_an_edge_removes_its_seam() {
    let mut mesh = grid(2, 1);
    mesh.set_seams([[1, 4], [0, 1]], true).unwrap();
    mesh.dissolve_edges(
        &MeshSelection::from_edges([[1, 4]]),
        &DissolveEdgesOptions {
            dissolve_vertices: false,
        },
    )
    .unwrap();
    assert_eq!(mesh.attributes.seams.len(), 1);
    let [a, b] = *mesh.attributes.seams.first().unwrap();
    assert_eq!(
        mesh.positions[a as usize].x + mesh.positions[b as usize].x,
        1.0
    );
}

// ------------------------------------------------------------------- faces

#[test]
fn dissolving_a_face_region_makes_one_polygon() {
    let base = grid(2, 2);
    let all = MeshSelection::from_faces(0..4);
    let mut mesh = base.clone();
    let report = mesh
        .dissolve_faces(&all, &DissolveFacesOptions::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(face_sizes(&mesh), vec![8]);
    assert_eq!(report.faces_removed, 3);
    assert_eq!(report.skipped, 0);
    assert_linear_uvs_and_weights(&mesh);

    let mut mesh = base.clone();
    mesh.dissolve_faces(
        &all,
        &DissolveFacesOptions {
            dissolve_vertices: true,
        },
    )
    .unwrap();
    assert_eq!(face_sizes(&mesh), vec![4]);
    assert_linear_uvs_and_weights(&mesh);

    // Two separate regions in one call.
    let mut mesh = grid(5, 1);
    let report = mesh
        .dissolve_faces(
            &MeshSelection::from_faces([0, 1, 3, 4]),
            &DissolveFacesOptions::default(),
        )
        .unwrap();
    assert_eq!(face_sizes(&mesh), vec![4, 6, 6]);
    assert_eq!(report.selection.faces.len(), 2);
    assert_consistent_winding(&mesh);
}

#[test]
fn face_regions_with_holes_or_pinches_are_rejected() {
    // The ring of eight faces around the centre of a 3 x 3 grid.
    let original = grid(3, 3);
    let mut mesh = original.clone();
    let ring = MeshSelection::from_faces((0..9).filter(|&f| f != 4));
    assert!(
        mesh.dissolve_faces(&ring, &DissolveFacesOptions::default())
            .is_err()
    );
    assert_eq!(mesh, original);

    // A region in a 4 x 4 grid that touches itself at one vertex.
    let original = grid(4, 4);
    let face = |x: usize, z: usize| z * 4 + x;
    let pinched = MeshSelection::from_faces([
        face(1, 1),
        face(0, 1),
        face(0, 2),
        face(0, 3),
        face(1, 3),
        face(2, 3),
        face(2, 2),
    ]);
    let mut mesh = original.clone();
    assert!(
        mesh.dissolve_faces(&pinched, &DissolveFacesOptions::default())
            .is_err()
    );
    assert_eq!(mesh, original);

    // A rejected region next to a good one: the good one merges.
    let mut mesh = grid(3, 3);
    let mut selection = ring.clone();
    selection.faces.insert(4);
    selection.faces.remove(&0);
    // Now an L of faces 1..8 without 0 is simple; add a pinched pair too.
    let report = mesh
        .dissolve_faces(&selection, &DissolveFacesOptions::default())
        .unwrap();
    assert_eq!(report.skipped, 0);
    mesh.validate().unwrap();

    // Faces touching only at a vertex are not adjacent.
    let original = grid(2, 2);
    let mut mesh = original.clone();
    assert!(
        mesh.dissolve_faces(
            &MeshSelection::from_faces([0, 3]),
            &DissolveFacesOptions::default()
        )
        .is_err()
    );
    assert_eq!(mesh, original);
}

#[test]
fn dissolving_every_face_of_a_closed_cube_is_rejected() {
    let original = Mesh::primitive(Primitive::Cube);
    let mut mesh = original.clone();
    assert!(
        mesh.dissolve_faces(
            &MeshSelection::from_faces(0..6),
            &DissolveFacesOptions::default()
        )
        .is_err()
    );
    assert_eq!(mesh, original);
}

#[test]
fn dissolving_a_box_side_keeps_it_closed() {
    let mut mesh = box_grid(3);
    let side: Vec<usize> = (0..mesh.faces.len())
        .filter(|&f| mesh.face_normal(f).y > 0.99)
        .collect();
    assert_eq!(side.len(), 9);
    mesh.dissolve_faces(
        &MeshSelection::from_faces(side),
        &DissolveFacesOptions::default(),
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.faces.len(), 54 - 8);
    assert_eq!(face_sizes(&mesh).last(), Some(&12));
}

// ----------------------------------------------------------------- limited

#[test]
fn limited_dissolve_reduces_a_flat_grid_to_one_quad() {
    let mut mesh = grid(4, 3);
    let report = mesh
        .limited_dissolve(&MeshSelection::new(), &LimitedDissolveOptions::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 1);
    assert_eq!(mesh.faces[0].len(), 4);
    assert_eq!(mesh.positions.len(), 4);
    assert_eq!(report.faces_removed, 11);
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn limited_dissolve_turns_a_subdivided_box_into_a_cube() {
    let mut mesh = box_grid(3);
    mesh.limited_dissolve(&MeshSelection::new(), &LimitedDissolveOptions::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 6);
    assert_eq!(mesh.positions.len(), 8);
    assert!(mesh.faces.iter().all(|f| f.len() == 4));
    assert_closed_manifold(&mesh);
    // Rotated, it behaves the same.
    let mut rotated = box_grid(2);
    let m = Mat4::from_rotation_y(0.7) * Mat4::from_rotation_x(0.3);
    for p in &mut rotated.positions {
        *p = m.transform_point3(*p);
    }
    rotated
        .limited_dissolve(&MeshSelection::new(), &LimitedDissolveOptions::default())
        .unwrap();
    assert_eq!(rotated.faces.len(), 6);
    assert_closed_manifold(&rotated);
}

#[test]
fn limited_dissolve_leaves_curved_surfaces_below_the_limit_alone() {
    // 32 sides: 11.25 degrees between neighbours, over the 5 degree limit.
    let original = Mesh::primitive(Primitive::Cylinder);
    let mut mesh = original.clone();
    let report = mesh
        .limited_dissolve(&MeshSelection::new(), &LimitedDissolveOptions::default())
        .unwrap();
    assert_eq!(report, Default::default());
    assert_eq!(mesh, original);

    // Near its poles a UV sphere's faces are within five degrees of each
    // other and merge; the sphere stays closed and valid.
    let original = Mesh::primitive(Primitive::Sphere);
    let mut mesh = original.clone();
    let report = mesh
        .limited_dissolve(&MeshSelection::new(), &LimitedDissolveOptions::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert!(report.faces_removed > 0);
    // The equator band (11.25 degrees apart) is untouched.
    assert!(mesh.faces.iter().filter(|f| f.len() == 4).count() >= 32 * 8);

    // A wide limit merges patches but keeps the sphere closed and valid.
    let mut mesh = original.clone();
    mesh.limited_dissolve(
        &MeshSelection::new(),
        &LimitedDissolveOptions {
            angle_limit: 30f32.to_radians(),
            ..Default::default()
        },
    )
    .unwrap();
    mesh.validate().unwrap();
    assert!(mesh.faces.len() < original.faces.len());
    assert_closed_manifold(&mesh);
}

#[test]
fn limited_dissolve_respects_delimits_and_selection() {
    // A seam down the middle of a 2 x 2 grid keeps two faces.
    let mut mesh = grid(2, 2);
    mesh.set_seams([[1, 4], [4, 7]], true).unwrap();
    mesh.limited_dissolve(
        &MeshSelection::new(),
        &LimitedDissolveOptions {
            delimit_seams: true,
            ..Default::default()
        },
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(face_sizes(&mesh), vec![4, 4]);
    assert_eq!(
        mesh.attributes.seams.len(),
        1,
        "the joined seam edge survives"
    );

    // A UV island border has the same effect with UV delimit.
    let mut mesh = grid(2, 1);
    for uv in &mut mesh.attributes.uv_maps[0].uvs[1] {
        uv.x += 5.0;
    }
    let mut free = mesh.clone();
    mesh.limited_dissolve(
        &MeshSelection::new(),
        &LimitedDissolveOptions {
            delimit_uvs: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(mesh.faces.len(), 2);
    free.limited_dissolve(&MeshSelection::new(), &LimitedDissolveOptions::default())
        .unwrap();
    assert_eq!(free.faces.len(), 1);

    // Selected faces merge only among themselves.
    let mut mesh = grid(4, 1);
    let report = mesh
        .limited_dissolve(
            &MeshSelection::from_faces([0, 1]).flush_down(&grid(4, 1)),
            &LimitedDissolveOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(face_sizes(&mesh), vec![4, 4, 4]);
    assert_eq!(report.selection.faces.len(), 1);
    assert_linear_uvs_and_weights(&mesh);

    // An edge selection dissolves just that edge; its ends are selected and
    // left straight with two edges, so they go too.
    let mut mesh = grid(4, 1);
    mesh.limited_dissolve(
        &MeshSelection::from_edges([[2, 7]]),
        &LimitedDissolveOptions::default(),
    )
    .unwrap();
    assert_eq!(face_sizes(&mesh), vec![4, 4, 4]);
    assert_eq!(mesh.positions.len(), 8);
    assert_linear_uvs_and_weights(&mesh);

    let original = grid(2, 2);
    for options in [
        LimitedDissolveOptions {
            angle_limit: -0.1,
            ..Default::default()
        },
        LimitedDissolveOptions {
            angle_limit: f32::NAN,
            ..Default::default()
        },
        LimitedDissolveOptions {
            angle_limit: 4.0,
            ..Default::default()
        },
    ] {
        let mut mesh = original.clone();
        assert!(
            mesh.limited_dissolve(&MeshSelection::new(), &options)
                .is_err()
        );
        assert_eq!(mesh, original);
    }
}

#[test]
fn dissolve_options_round_trip_through_serde() {
    let vertices = DissolveVerticesOptions { face_split: true };
    let json = serde_json::to_string(&vertices).unwrap();
    assert_eq!(
        serde_json::from_str::<DissolveVerticesOptions>(&json).unwrap(),
        vertices
    );
    let edges = DissolveEdgesOptions {
        dissolve_vertices: false,
    };
    let json = serde_json::to_string(&edges).unwrap();
    assert_eq!(
        serde_json::from_str::<DissolveEdgesOptions>(&json).unwrap(),
        edges
    );
    let faces = DissolveFacesOptions {
        dissolve_vertices: true,
    };
    let json = serde_json::to_string(&faces).unwrap();
    assert_eq!(
        serde_json::from_str::<DissolveFacesOptions>(&json).unwrap(),
        faces
    );
    let limited = LimitedDissolveOptions {
        angle_limit: 0.5,
        delimit_seams: true,
        delimit_sharp: true,
        delimit_uvs: true,
    };
    let json = serde_json::to_string(&limited).unwrap();
    assert_eq!(
        serde_json::from_str::<LimitedDissolveOptions>(&json).unwrap(),
        limited
    );
    // Missing fields take Blender's defaults.
    assert!(
        serde_json::from_str::<DissolveEdgesOptions>("{}")
            .unwrap()
            .dissolve_vertices
    );
    let limited: LimitedDissolveOptions = serde_json::from_str("{}").unwrap();
    assert!((limited.angle_limit - 5f32.to_radians()).abs() < 1e-6);
}

#[test]
fn limited_dissolve_keeps_a_seam_that_ends_inside_a_flat_area() {
    // One seam edge from the centre of a 2 x 2 grid to its border, and three
    // in a row ending in the middle of a 6 x 6 grid.
    for (n, seam) in [
        (2, vec![[at(2, 1, 1), at(2, 2, 1)]]),
        (
            6,
            (3..6)
                .map(|x| [at(6, x, 3), at(6, x + 1, 3)])
                .collect::<Vec<_>>(),
        ),
    ] {
        let mut mesh = grid(n, n);
        mesh.set_seams(seam.iter().copied(), true).unwrap();
        let options = LimitedDissolveOptions {
            delimit_seams: true,
            ..Default::default()
        };
        let mut free = mesh.clone();
        mesh.limited_dissolve(&MeshSelection::new(), &options)
            .unwrap();
        mesh.validate().unwrap();
        assert_eq!(mesh.faces.len(), 2);
        // Straight pieces of the seam join up; its ends stay where they were.
        let length: f32 = mesh
            .attributes
            .seams
            .iter()
            .map(|&[a, b]| mesh.positions[a as usize].distance(mesh.positions[b as usize]))
            .sum();
        assert_eq!(length, seam.len() as f32);
        assert_linear_uvs_and_weights(&mesh);
        free.limited_dissolve(&MeshSelection::new(), &LimitedDissolveOptions::default())
            .unwrap();
        assert_eq!(free.faces.len(), 1);
    }
}

/// A closed UV sphere, or a torus with `tube` set.
fn round(segments: u32, rings: u32, tube: Option<f32>) -> Mesh {
    use std::f32::consts::{PI, TAU};
    let mut positions = Vec::new();
    let mut faces = Vec::new();
    let quad = |a: u32, b: u32, c: u32, d: u32| vec![a, b, c, d];
    if let Some(tube) = tube {
        for s in 0..segments {
            let (sin, cos) = (TAU * s as f32 / segments as f32).sin_cos();
            for r in 0..rings {
                let (up, out) = (TAU * r as f32 / rings as f32).sin_cos();
                let radius = 1.0 + tube * out;
                positions.push(Vec3::new(radius * cos, tube * up, -radius * sin));
            }
        }
        for s in 0..segments {
            for r in 0..rings {
                let (n, q) = ((s + 1) % segments, (r + 1) % rings);
                faces.push(quad(
                    s * rings + r,
                    n * rings + r,
                    n * rings + q,
                    s * rings + q,
                ));
            }
        }
        return Mesh::new(positions, faces);
    }
    positions.push(Vec3::Y);
    for r in 1..rings {
        let (sin, cos) = (PI * r as f32 / rings as f32).sin_cos();
        for s in 0..segments {
            let (z, x) = (TAU * s as f32 / segments as f32).sin_cos();
            positions.push(Vec3::new(sin * x, cos, -sin * z));
        }
    }
    let south = positions.len() as u32;
    positions.push(-Vec3::Y);
    for s in 0..segments {
        let n = (s + 1) % segments;
        faces.push(vec![0, 1 + s, 1 + n]);
        for r in 0..rings - 2 {
            let row = 1 + r * segments;
            faces.push(quad(
                row + s,
                row + segments + s,
                row + segments + n,
                row + n,
            ));
        }
        let last = 1 + (rings - 2) * segments;
        faces.push(vec![south, last + n, last + s]);
    }
    Mesh::new(positions, faces)
}

#[test]
fn limited_dissolve_finds_a_result_at_every_angle() {
    for (name, base) in [
        ("24 x 12 sphere", round(24, 12, None)),
        ("32 x 16 sphere", round(32, 16, None)),
        ("64 x 32 sphere", round(64, 32, None)),
        ("48 x 16 torus", round(48, 16, Some(0.4))),
    ] {
        base.validate().unwrap();
        assert_closed_manifold(&base);
        let mut at_thirty = usize::MAX;
        for degrees in (5..=180).step_by(5) {
            let mut mesh = base.clone();
            let options = LimitedDissolveOptions {
                angle_limit: (degrees as f32).to_radians(),
                ..Default::default()
            };
            mesh.limited_dissolve(&MeshSelection::new(), &options)
                .unwrap_or_else(|error| panic!("{name} at {degrees}: {error}"));
            mesh.validate().unwrap();
            println!("{name} at {degrees}: {} faces", mesh.faces.len());
            if degrees == 30 {
                at_thirty = mesh.faces.len();
            }
            // A wider limit does not bring the merged faces back.
            if degrees > 30 {
                assert!(
                    mesh.faces.len() <= at_thirty,
                    "{name} at {degrees}: {} faces, {at_thirty} at 30",
                    mesh.faces.len()
                );
            }
        }
    }
}
