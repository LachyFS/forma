//! Poke Faces, Separate (loose parts and selection) and Mirror geometry.
use meshmallow_core::{
    Axis, Mat4, Mesh, MeshSelection, MirrorOptions, PokeCenter, PokeOptions, Primitive, Vec2, Vec3,
};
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

/// Signed volume of a closed mesh: positive when faces point outward.
fn signed_volume(mesh: &Mesh) -> f32 {
    mesh.triangles()
        .iter()
        .map(|&[a, b, c]| {
            let [a, b, c] = [a, b, c].map(|i| mesh.positions[i as usize]);
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

// -------------------------------------------------------------------- poke

#[test]
fn poke_makes_a_fan_with_an_interpolated_centre() {
    let mut mesh = grid(2, 2);
    let selection = mesh
        .poke_faces(
            &MeshSelection::from_faces([0]),
            &PokeOptions {
                center: PokeCenter::Mean,
                ..Default::default()
            },
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 7);
    assert_eq!(mesh.positions.len(), 10);
    assert_eq!(selection.faces.len(), 4);
    assert!(selection.faces.contains(&0));
    assert_eq!(selection.vertices.len(), 5);
    assert!(mesh.positions[9].distance(Vec3::new(0.5, 0.0, -0.5)) < 1e-6);
    for &f in &selection.faces {
        assert_eq!(mesh.faces[f].len(), 3);
        assert!(mesh.face_normal(f).y > 0.99);
    }
    assert_linear_uvs_and_weights(&mesh);
}

#[test]
fn poke_offset_keeps_a_closed_cube_closed_and_outward() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.add_weight_layer("w", 1.0).unwrap();
    mesh.poke_faces(
        &MeshSelection::from_faces(0..6),
        &PokeOptions {
            offset: 0.5,
            ..Default::default()
        },
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 24);
    assert_eq!(mesh.positions.len(), 14);
    assert_closed_manifold(&mesh);
    assert!(signed_volume(&mesh) > 8.0);
    for p in &mesh.positions[8..] {
        assert!((p.length() - 1.5).abs() < 1e-5, "{p:?}");
    }
    // Interpolated weights of a constant layer stay constant.
    assert!(
        mesh.weight_layer("w")
            .unwrap()
            .weights
            .iter()
            .all(|w| (w - 1.0).abs() < 1e-5)
    );
    let map = mesh.active_uv_map().unwrap();
    assert!(map.uvs.iter().flatten().all(|uv| uv.is_finite()));

    // A relative offset scales with the face: mean corner distance is sqrt 2.
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.poke_faces(
        &MeshSelection::from_faces([1]),
        &PokeOptions {
            offset: 0.5,
            relative_offset: true,
            ..Default::default()
        },
    )
    .unwrap();
    let apex = mesh.positions[8];
    assert!((apex.length() - (1.0 + 0.5 * 2f32.sqrt())).abs() < 1e-5);
}

#[test]
fn poke_centre_modes_differ_on_uneven_polygons() {
    // A 2 x 2 square with an extra corner in the middle of its bottom edge.
    let square = with_linear_attributes(Mesh::new(
        vec![
            Vec3::new(0., 0., 0.),
            Vec3::new(1., 0., 0.),
            Vec3::new(2., 0., 0.),
            Vec3::new(2., 0., -2.),
            Vec3::new(0., 0., -2.),
        ],
        vec![vec![0, 1, 2, 3, 4]],
    ));
    for (center, expected) in [
        (PokeCenter::Mean, Vec3::new(1.0, 0.0, -0.8)),
        (PokeCenter::Bounds, Vec3::new(1.0, 0.0, -1.0)),
        (PokeCenter::Weighted, Vec3::new(1.0, 0.0, -1.0)),
    ] {
        let mut mesh = square.clone();
        mesh.poke_faces(
            &MeshSelection::from_faces([0]),
            &PokeOptions {
                center,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            mesh.positions[5].distance(expected) < 1e-5,
            "{center:?}: {:?}",
            mesh.positions[5]
        );
        assert_eq!(mesh.faces.len(), 5);
        assert_linear_uvs_and_weights(&mesh);
    }
}

#[test]
fn poke_rejects_bad_input_and_degenerate_fans_atomically() {
    // An arrowhead whose mean is its reflex corner.
    let arrow = Mesh::new(
        vec![
            Vec3::new(0., 0., 0.),
            Vec3::new(2., 0., -1.),
            Vec3::new(4., 0., 0.),
            Vec3::new(2., 0., -3.),
        ],
        vec![vec![0, 3, 2, 1]],
    );
    arrow.validate().unwrap();
    let mut mesh = arrow.clone();
    assert!(
        mesh.poke_faces(
            &MeshSelection::from_faces([0]),
            &PokeOptions {
                center: PokeCenter::Mean,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert_eq!(mesh, arrow);
    // Bounds puts the centre inside the arrow's hull, off the corner.
    mesh.poke_faces(
        &MeshSelection::from_faces([0]),
        &PokeOptions {
            center: PokeCenter::Bounds,
            ..Default::default()
        },
    )
    .unwrap();
    mesh.validate().unwrap();

    let original = grid(2, 1);
    for (selection, offset) in [
        (MeshSelection::new(), 0.0),
        (MeshSelection::from_vertices([0, 1, 3, 4]), 0.0),
        (MeshSelection::from_faces([5]), 0.0),
        (MeshSelection::from_faces([0]), f32::NAN),
        (MeshSelection::from_faces([0]), 1.0e9),
    ] {
        let mut mesh = original.clone();
        assert!(
            mesh.poke_faces(
                &selection,
                &PokeOptions {
                    offset,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert_eq!(mesh, original);
    }
}

// ---------------------------------------------------------------- separate

fn two_cubes() -> Mesh {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.add_weight_layer("w", 0.25).unwrap();
    let mut other = Mesh::primitive(Primitive::Cube);
    other.add_weight_layer("w", 0.75).unwrap();
    other.set_seams([[0, 1]], true).unwrap();
    mesh.append(&other, Mat4::from_translation(Vec3::new(5.0, 0.0, 0.0)))
        .unwrap();
    mesh.validate().unwrap();
    mesh
}

#[test]
fn loose_parts_split_components_with_attributes_renumbered() {
    let mesh = two_cubes();
    let parts = mesh.loose_parts();
    assert_eq!(parts.len(), 2);
    let cube = Mesh::primitive(Primitive::Cube);
    for (i, part) in parts.iter().enumerate() {
        part.validate().unwrap();
        assert_eq!(part.positions.len(), 8);
        assert_eq!(part.faces, cube.faces);
        assert_closed_manifold(part);
        assert_eq!(
            part.active_uv_map().unwrap().uvs,
            cube.active_uv_map().unwrap().uvs
        );
        let expected = if i == 0 { 0.25 } else { 0.75 };
        assert!(
            part.weight_layer("w")
                .unwrap()
                .weights
                .iter()
                .all(|&w| w == expected)
        );
    }
    assert!(parts[0].attributes.seams.is_empty());
    assert_eq!(
        parts[1].attributes.seams,
        [[0, 1]].into_iter().collect::<BTreeSet<_>>()
    );
    assert!(parts[1].positions.iter().all(|p| p.x > 3.0));

    // Parts touching at one vertex are one part; no faces means no parts.
    let mut bowtie = Mesh::new(
        vec![
            Vec3::ZERO,
            Vec3::X,
            Vec3::Y,
            -Vec3::X,
            -Vec3::Y,
            Vec3::new(9.0, 9.0, 9.0),
        ],
        vec![vec![0, 1, 2], vec![0, 3, 4]],
    );
    bowtie.validate().unwrap();
    let parts = bowtie.loose_parts();
    assert_eq!(parts.len(), 1);
    assert_eq!(
        parts[0].positions.len(),
        5,
        "the loose vertex is not a part"
    );
    bowtie.faces.clear();
    assert!(bowtie.loose_parts().is_empty());
}

#[test]
fn separate_faces_moves_the_selection_into_a_new_mesh() {
    let mut mesh = grid(3, 1);
    mesh.positions.push(Vec3::new(9.0, 0.0, 0.0));
    mesh.attributes.weights[0].weights.push(4.5);
    mesh.set_seams([[2, 3], [1, 2]], true).unwrap();
    let part = mesh.separate_faces(&[2].into_iter().collect()).unwrap();
    part.validate().unwrap();
    mesh.validate().unwrap();
    assert_eq!(part.faces.len(), 1);
    assert_eq!(part.positions.len(), 4);
    assert_eq!(mesh.faces.len(), 2);
    // Vertices 3 and 7 were used only by the separated face; the loose
    // vertex stays with the original.
    assert_eq!(mesh.positions.len(), 9 - 2);
    assert!(mesh.positions.contains(&Vec3::new(9.0, 0.0, 0.0)));
    assert_linear_uvs_and_weights(&part);
    assert_eq!(part.attributes.seams.len(), 1);
    assert_eq!(mesh.attributes.seams.len(), 1);

    let original = grid(2, 1);
    for faces in [vec![], vec![7], vec![0, 1]] {
        let mut mesh = original.clone();
        assert!(mesh.separate_faces(&faces.into_iter().collect()).is_err());
        assert_eq!(mesh, original);
    }
}

// ------------------------------------------------------------------ mirror

/// A unit cube's +X half (0 <= x <= 1), open at x = 0, wound outward.
fn half_cube() -> Mesh {
    let mut mesh = Mesh::new(
        vec![
            Vec3::new(0., -1., -1.),
            Vec3::new(1., -1., -1.),
            Vec3::new(1., 1., -1.),
            Vec3::new(0., 1., -1.),
            Vec3::new(0., -1., 1.),
            Vec3::new(1., -1., 1.),
            Vec3::new(1., 1., 1.),
            Vec3::new(0., 1., 1.),
        ],
        vec![
            vec![0, 3, 2, 1],
            vec![4, 5, 6, 7],
            vec![0, 1, 5, 4],
            vec![3, 7, 6, 2],
            vec![1, 2, 6, 5],
        ],
    );
    mesh.add_uv_map("UVMap").unwrap();
    mesh.add_weight_layer("w", 0.0).unwrap();
    let weights = mesh.positions.iter().map(|p| p.x).collect();
    mesh.weight_layer_mut("w").unwrap().weights = weights;
    mesh.validate().unwrap();
    mesh
}

#[test]
fn mirroring_a_half_cube_makes_a_closed_box() {
    let mut mesh = half_cube();
    let selection = mesh
        .mirror_geometry(
            &MeshSelection::from_faces(0..5),
            Axis::X,
            Vec3::ZERO,
            &MirrorOptions::default(),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 10);
    assert_eq!(mesh.positions.len(), 12);
    assert_closed_manifold(&mesh);
    assert!((signed_volume(&mesh) - 8.0).abs() < 1e-4);
    assert_eq!(selection.faces.len(), 5);
    for &f in &selection.faces {
        let centre = mesh.faces[f]
            .iter()
            .map(|&v| mesh.positions[v as usize])
            .sum::<Vec3>()
            / 4.0;
        assert!(centre.x < 0.0, "mirrored faces are on the -X side");
        assert!(
            mesh.face_normal(f).dot(centre) > 0.0,
            "mirrored faces point out"
        );
    }
    // Weights are copied to the mirror.
    let w = &mesh.weight_layer("w").unwrap().weights;
    for (p, w) in mesh.positions.iter().zip(w) {
        assert!((w - p.x.abs()).abs() < 1e-6);
    }
}

#[test]
fn mirroring_a_capped_half_removes_the_wall_on_the_plane() {
    let mut mesh = half_cube();
    mesh.faces.push(vec![0, 4, 7, 3]);
    mesh.attributes.uv_maps[0]
        .uvs
        .push(vec![Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y]);
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    mesh.mirror_geometry(
        &MeshSelection::from_faces(0..6),
        Axis::X,
        Vec3::ZERO,
        &MirrorOptions::default(),
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 10);
    assert_closed_manifold(&mesh);
}

#[test]
fn mirror_without_duplicate_moves_the_faces_and_keeps_them_outward() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    for p in &mut mesh.positions {
        p.x += 3.0;
    }
    mesh.set_seams([[0, 1]], true).unwrap();
    mesh.mirror_geometry(
        &MeshSelection::from_faces(0..6),
        Axis::X,
        Vec3::ZERO,
        &MirrorOptions {
            duplicate: false,
            ..Default::default()
        },
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 6);
    assert_eq!(mesh.positions.len(), 8);
    assert!(mesh.positions.iter().all(|p| p.x <= -2.0 + 1e-6));
    assert_closed_manifold(&mesh);
    assert!((signed_volume(&mesh) - 8.0).abs() < 1e-4);
    assert_eq!(mesh.attributes.seams.len(), 1);

    // About a pivot on another axis.
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.mirror_geometry(
        &MeshSelection::from_faces(0..6),
        Axis::Y,
        Vec3::new(0.0, 2.0, 0.0),
        &MirrorOptions::default(),
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 12);
    assert!(mesh.positions.iter().any(|p| (p.y - 5.0).abs() < 1e-6));
    assert!((signed_volume(&mesh) - 16.0).abs() < 1e-3);
}

#[test]
fn mirror_u_and_merge_distance() {
    let mut mesh = half_cube();
    // Nudge the open boundary slightly off the plane.
    for p in &mut mesh.positions {
        if p.x == 0.0 {
            p.x = 1.0e-4;
        }
    }
    let base = mesh.clone();
    let selection = mesh
        .mirror_geometry(
            &MeshSelection::from_faces(0..5),
            Axis::X,
            Vec3::ZERO,
            &MirrorOptions {
                mirror_u: true,
                ..Default::default()
            },
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert!(
        mesh.positions
            .iter()
            .all(|p| p.x.abs() < 1e-7 || p.x.abs() > 0.5)
    );
    let source = base.active_uv_map().unwrap();
    let map = mesh.active_uv_map().unwrap();
    for (i, &f) in selection.faces.iter().enumerate() {
        // Mirrored faces are reversed copies: compare as sets of U values.
        let mut ours: Vec<i32> = map.uvs[f].iter().map(|uv| (uv.x * 1e4) as i32).collect();
        let mut expected: Vec<i32> = source.uvs[i]
            .iter()
            .map(|uv| ((1.0 - uv.x) * 1e4) as i32)
            .collect();
        ours.sort_unstable();
        expected.sort_unstable();
        assert_eq!(ours, expected);
    }

    // With no merge distance the seam stays open.
    let mut mesh = base.clone();
    mesh.mirror_geometry(
        &MeshSelection::from_faces(0..5),
        Axis::X,
        Vec3::ZERO,
        &MirrorOptions {
            merge_distance: 0.0,
            ..Default::default()
        },
    )
    .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.positions.len(), 16);
}

#[test]
fn mirror_rejects_bad_input_without_changing_the_mesh() {
    let original = half_cube();
    for (selection, pivot, distance) in [
        (MeshSelection::new(), Vec3::ZERO, 0.001),
        (MeshSelection::from_vertices([0]), Vec3::ZERO, 0.001),
        (MeshSelection::from_faces([9]), Vec3::ZERO, 0.001),
        (MeshSelection::from_faces([0]), Vec3::NAN, 0.001),
        (MeshSelection::from_faces([0]), Vec3::ZERO, -1.0),
        (MeshSelection::from_faces([0]), Vec3::ZERO, f32::INFINITY),
        (MeshSelection::from_faces([0]), Vec3::splat(9.0e7), 0.001),
    ] {
        let mut mesh = original.clone();
        let options = MirrorOptions {
            merge_distance: distance,
            ..Default::default()
        };
        assert!(
            mesh.mirror_geometry(&selection, Axis::X, pivot, &options)
                .is_err()
        );
        assert_eq!(mesh, original);
    }
    // A vertex selection selects the faces whose vertices are all selected.
    let mut mesh = original.clone();
    let selection = mesh
        .mirror_geometry(
            &MeshSelection::from_vertices([1, 2, 6, 5]),
            Axis::X,
            Vec3::new(2.0, 0.0, 0.0),
            &MirrorOptions::default(),
        )
        .unwrap();
    assert_eq!(selection.faces.len(), 1);
}

#[test]
fn misc_options_round_trip_through_serde() {
    let poke = PokeOptions {
        center: PokeCenter::Bounds,
        offset: 0.3,
        relative_offset: true,
    };
    let json = serde_json::to_string(&poke).unwrap();
    assert_eq!(serde_json::from_str::<PokeOptions>(&json).unwrap(), poke);
    assert_eq!(
        serde_json::from_str::<PokeOptions>("{}").unwrap().center,
        PokeCenter::Weighted
    );
    let mirror = MirrorOptions {
        duplicate: false,
        merge_distance: 0.01,
        mirror_u: true,
    };
    let json = serde_json::to_string(&mirror).unwrap();
    assert_eq!(
        serde_json::from_str::<MirrorOptions>(&json).unwrap(),
        mirror
    );
    assert_eq!(
        serde_json::from_str::<MirrorOptions>("{}").unwrap(),
        MirrorOptions::default()
    );
    for axis in [Axis::X, Axis::Y, Axis::Z] {
        let json = serde_json::to_string(&axis).unwrap();
        assert_eq!(serde_json::from_str::<Axis>(&json).unwrap(), axis);
        assert_eq!(axis.unit()[axis.index()], 1.0);
    }
    assert_eq!(serde_json::to_string(&Axis::Y).unwrap(), "\"y\"");
}
