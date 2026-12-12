//! Merge operators: at centre, cursor, first, last, collapse and merge by
//! distance within a selection.
use meshmallow_core::{MergeMode, Mesh, MeshSelection, MeshTopology, Primitive, Vec2, Vec3};
use std::collections::{BTreeMap, BTreeSet};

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
    let mut mesh = Mesh::new(positions, faces);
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

/// No directed edge is used twice (consistent winding, no non-manifold edge).
fn assert_consistent_winding(mesh: &Mesh) {
    let mut seen = BTreeSet::new();
    for face in &mesh.faces {
        for (k, &a) in face.iter().enumerate() {
            assert!(seen.insert((a, face[(k + 1) % face.len()])));
        }
    }
}

fn cube() -> Mesh {
    Mesh::primitive(Primitive::Cube)
}

#[test]
fn merge_at_center_collapses_a_cube_top_into_a_closed_pyramid() {
    let mut mesh = cube();
    let top = 3; // [3, 7, 6, 2], y = 1
    assert!(
        mesh.faces[top]
            .iter()
            .all(|&v| mesh.positions[v as usize].y > 0.5)
    );
    let selection = MeshSelection::from_faces([top]);
    let result = mesh.merge_vertices(&selection, MergeMode::Center).unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.positions.len(), 5);
    assert_eq!(mesh.faces.len(), 5);
    assert_eq!(mesh.faces.iter().filter(|f| f.len() == 3).count(), 4);
    assert_closed_manifold(&mesh);
    assert_eq!(result.vertices.len(), 1);
    let apex = *result.vertices.first().unwrap();
    assert!(mesh.positions[apex as usize].distance(Vec3::Y) < 1e-6);
    assert!(result.faces.is_empty() && result.edges.is_empty());
    // UV maps stay aligned with the faces.
    let map = mesh.active_uv_map().unwrap();
    assert_eq!(map.uvs.len(), mesh.faces.len());
    for (uvs, face) in map.uvs.iter().zip(&mesh.faces) {
        assert_eq!(uvs.len(), face.len());
        assert!(uvs.iter().all(|uv| uv.is_finite()));
    }
}

#[test]
fn merge_at_cursor_moves_the_merged_vertex_and_a_single_vertex() {
    let mut mesh = grid(2, 1);
    let cursor = Vec3::new(1.0, 0.0, -0.5);
    let result = mesh
        .merge_vertices(
            &MeshSelection::from_vertices([1, 4]),
            MergeMode::Cursor(cursor),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.positions.len(), 5);
    assert_eq!(mesh.faces.len(), 2);
    assert!(mesh.faces.iter().all(|f| f.len() == 3));
    let v = *result.vertices.first().unwrap();
    assert_eq!(mesh.positions[v as usize], cursor);
    assert_consistent_winding(&mesh);

    let mut mesh = grid(1, 1);
    let target = Vec3::new(0.25, 0.0, 0.25);
    mesh.merge_vertices(
        &MeshSelection::from_vertices([0]),
        MergeMode::Cursor(target),
    )
    .unwrap();
    assert_eq!(mesh.positions[0], target);
    assert_eq!(mesh.faces.len(), 1);
}

#[test]
fn merge_at_first_and_last_keep_the_target_position_and_corner_uvs() {
    let base = grid(2, 1);
    for (mode, kept) in [(MergeMode::First(1), 1u32), (MergeMode::Last(4), 4u32)] {
        let mut mesh = base.clone();
        let result = mesh
            .merge_vertices(&MeshSelection::from_edges([[1, 4]]), mode)
            .unwrap();
        mesh.validate().unwrap();
        let v = *result.vertices.first().unwrap();
        assert_eq!(mesh.positions[v as usize], base.positions[kept as usize]);
        // Each face keeps the UV its own corner had at the kept vertex, and
        // every other corner keeps its UV.
        let map = mesh.uv_map("UVMap").unwrap();
        for (uvs, face) in map.uvs.iter().zip(&mesh.faces) {
            for (uv, &vertex) in uvs.iter().zip(face) {
                if vertex != v {
                    let p = mesh.positions[vertex as usize];
                    assert!(uv.distance(Vec2::new(p.x, -p.z)) < 1e-6);
                }
            }
        }
        // Weights average: x = 1 for both, so 0.5.
        let w = &mesh.weight_layer("w").unwrap().weights;
        assert!((w[v as usize] - 0.5).abs() < 1e-6);
        assert_eq!(w.len(), mesh.positions.len());
    }
}

#[test]
fn merge_averages_weights_of_vertices_with_different_values() {
    let mut mesh = grid(2, 1);
    let result = mesh
        .merge_vertices(&MeshSelection::from_vertices([0, 1]), MergeMode::Center)
        .unwrap();
    let v = *result.vertices.first().unwrap();
    // x = 0 and x = 1: weights 0 and 0.5 average to 0.25; position is x = 0.5.
    assert!((mesh.weight_layer("w").unwrap().weights[v as usize] - 0.25).abs() < 1e-6);
    assert!(mesh.positions[v as usize].distance(Vec3::new(0.5, 0.0, 0.0)) < 1e-6);
    mesh.validate().unwrap();
}

#[test]
fn collapse_merges_each_connected_island_separately() {
    let mut mesh = grid(4, 1);
    // Two islands: edge 0-1 and edge 3-4 on the bottom row; vertex 7 alone.
    let selection = MeshSelection::from_vertices([0, 1, 3, 4, 7]);
    let result = mesh
        .merge_vertices(&selection, MergeMode::Collapse)
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.positions.len(), 10 - 2);
    assert_eq!(result.vertices.len(), 3);
    let points: BTreeSet<(i32, i32)> = result
        .vertices
        .iter()
        .map(|&v| {
            let p = mesh.positions[v as usize];
            ((p.x * 10.0).round() as i32, (p.z * 10.0).round() as i32)
        })
        .collect();
    assert!(points.contains(&(5, 0)) && points.contains(&(35, 0)));
    assert!(points.contains(&(20, -10)), "the lone vertex stays put");
    assert_consistent_winding(&mesh);
}

#[test]
fn merge_rejects_bad_input_without_changing_the_mesh() {
    let original = grid(2, 2);
    let cases: Vec<(MeshSelection, MergeMode)> = vec![
        (MeshSelection::new(), MergeMode::Center),
        (MeshSelection::from_vertices([99]), MergeMode::Center),
        (MeshSelection::from_faces([42]), MergeMode::Center),
        (MeshSelection::from_edges([[0, 4]]), MergeMode::Center),
        (MeshSelection::from_vertices([0]), MergeMode::Center),
        (MeshSelection::from_vertices([0, 1]), MergeMode::First(5)),
        (MeshSelection::from_vertices([0, 1]), MergeMode::Last(8)),
        (MeshSelection::from_vertices([0, 8]), MergeMode::Collapse),
        (
            MeshSelection::from_vertices([0, 1]),
            MergeMode::Cursor(Vec3::new(f32::NAN, 0.0, 0.0)),
        ),
        (
            MeshSelection::from_vertices([0, 1]),
            MergeMode::Cursor(Vec3::splat(1.0e9)),
        ),
        // Merging every vertex leaves no face.
        (MeshSelection::from_vertices(0..9), MergeMode::Center),
    ];
    for (selection, mode) in cases {
        let mut mesh = original.clone();
        assert!(
            mesh.merge_vertices(&selection, mode).is_err(),
            "{selection:?} {mode:?} should fail"
        );
        assert_eq!(mesh, original);
    }
}

#[test]
fn merging_a_whole_cube_side_ring_keeps_the_mesh_valid() {
    // Collapse the four vertices of the bottom face of a cube: the closed
    // result is a pyramid, as for the top.
    let mut mesh = cube();
    let selection = MeshSelection::from_vertices([0, 1, 5, 4]);
    mesh.merge_vertices(&selection, MergeMode::Collapse)
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 5);
    assert_closed_manifold(&mesh);
    let topology = MeshTopology::new(&mesh);
    assert_eq!(topology.edge_count(), 8);
}

#[test]
fn merge_by_distance_in_a_selection_reports_removed_and_survivors() {
    // Two quads with two pairs of coincident vertices on the shared edge.
    let mut mesh = Mesh::new(
        vec![
            Vec3::new(0., 0., 0.),
            Vec3::new(1., 0., 0.),
            Vec3::new(1., 1., 0.),
            Vec3::new(0., 1., 0.),
            Vec3::new(1., 0., 0.),
            Vec3::new(2., 0., 0.),
            Vec3::new(2., 1., 0.),
            Vec3::new(1., 1., 0.),
        ],
        vec![vec![0, 1, 2, 3], vec![4, 5, 6, 7]],
    );
    mesh.add_uv_map("UVMap").unwrap();
    let before = mesh.clone();
    // Only the bottom pair is selected.
    let (selection, removed) = mesh
        .merge_by_distance_selected(&MeshSelection::from_vertices([1, 4]), 1e-4)
        .unwrap();
    assert_eq!(removed, 1);
    assert_eq!(mesh.positions.len(), 7);
    assert_eq!(selection.vertices.len(), 1);
    assert_eq!(
        mesh.active_uv_map().unwrap().uvs,
        before.active_uv_map().unwrap().uvs
    );
    mesh.validate().unwrap();

    // Nothing within range: zero removed, unchanged.
    let mut far = before.clone();
    let (selection, removed) = far
        .merge_by_distance_selected(&MeshSelection::from_vertices([0, 5]), 0.5)
        .unwrap();
    assert_eq!(removed, 0);
    assert_eq!(far, before);
    assert_eq!(selection.vertices, [0, 5].into_iter().collect());

    // Errors leave the mesh unchanged.
    for (selection, distance) in [
        (MeshSelection::new(), 1e-4),
        (MeshSelection::from_vertices([1, 4]), -1.0),
        (MeshSelection::from_vertices([1, 4]), f32::NAN),
        (MeshSelection::from_vertices([100]), 1e-4),
    ] {
        let mut mesh = before.clone();
        assert!(
            mesh.merge_by_distance_selected(&selection, distance)
                .is_err()
        );
        assert_eq!(mesh, before);
    }
}

#[test]
fn merge_mode_round_trips_through_serde() {
    for mode in [
        MergeMode::Center,
        MergeMode::Cursor(Vec3::new(1.0, 2.0, 3.0)),
        MergeMode::Collapse,
        MergeMode::First(3),
        MergeMode::Last(7),
    ] {
        let json = serde_json::to_string(&mode).unwrap();
        let back: MergeMode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, mode);
    }
    assert_eq!(MergeMode::default(), MergeMode::Center);
    assert_eq!(
        serde_json::to_string(&MergeMode::Center).unwrap(),
        "\"center\""
    );
}
