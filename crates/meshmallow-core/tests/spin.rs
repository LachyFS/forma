//! Spin, Screw and the Screw modifier sweep.
use meshmallow_core::{Mesh, MeshSelection, Primitive, ScrewOptions, SpinOptions, Vec2, Vec3};
use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// A unit square in the XY plane (normal +Z) at x = 2..3, off the Y axis,
/// with reset UVs and a weight layer `w = x`.
fn square() -> Mesh {
    let mut mesh = Mesh::new(
        vec![
            Vec3::new(2.0, -0.5, 0.0),
            Vec3::new(3.0, -0.5, 0.0),
            Vec3::new(3.0, 0.5, 0.0),
            Vec3::new(2.0, 0.5, 0.0),
        ],
        vec![vec![0, 1, 2, 3]],
    );
    mesh.add_uv_map("UVMap").unwrap();
    mesh.add_weight_layer("w", 0.0).unwrap();
    let weights = mesh.positions.iter().map(|p| p.x).collect();
    mesh.weight_layer_mut("w").unwrap().weights = weights;
    mesh
}

/// A vertical strip of four quads in the XY plane (normal +Z) whose outer
/// side follows a curve: vertex `2i` is inner, `2i + 1` outer.
fn strip() -> Mesh {
    let mut positions = Vec::new();
    for i in 0..5 {
        let y = i as f32 * 0.5 - 1.0;
        let outer = 1.0 + 0.3 * y * y;
        positions.push(Vec3::new(outer - 0.2, y, 0.0));
        positions.push(Vec3::new(outer, y, 0.0));
    }
    let faces = (0..4u32)
        .map(|i| vec![2 * i, 2 * i + 1, 2 * i + 3, 2 * i + 2])
        .collect();
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    mesh.validate().unwrap();
    mesh
}

fn outer_edges() -> BTreeSet<[u32; 2]> {
    (0..4u32).map(|i| [2 * i + 1, 2 * i + 3]).collect()
}

/// A half disc in the XY plane with its diameter on the Y axis.
fn half_disc() -> Mesh {
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let mut mesh = Mesh::new(
        vec![
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::new(s, -s, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(s, s, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ],
        vec![vec![0, 1, 2, 3, 4]],
    );
    mesh.add_uv_map("UVMap").unwrap();
    mesh
}

fn spin(angle: f32, steps: u32) -> SpinOptions {
    SpinOptions {
        angle,
        steps,
        ..Default::default()
    }
}

fn directed_uses(mesh: &Mesh) -> BTreeMap<(u32, u32), usize> {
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

fn assert_closed_manifold(mesh: &Mesh) {
    let uses = directed_uses(mesh);
    for (&(a, b), &count) in &uses {
        assert_eq!(count, 1, "directed edge {a}-{b} used {count} times");
        assert!(uses.contains_key(&(b, a)), "edge {a}-{b} is open");
    }
}

fn assert_consistent(mesh: &Mesh) {
    for (edge, count) in directed_uses(mesh) {
        assert_eq!(count, 1, "directed edge {edge:?} used {count} times");
    }
}

fn euler(mesh: &Mesh) -> i64 {
    mesh.positions.len() as i64 - mesh.edges().len() as i64 + mesh.faces.len() as i64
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

fn min_vertex_distance(mesh: &Mesh) -> f32 {
    let mut best = f32::INFINITY;
    for i in 0..mesh.positions.len() {
        for j in i + 1..mesh.positions.len() {
            best = best.min(mesh.positions[i].distance(mesh.positions[j]));
        }
    }
    best
}

fn uv_area(uvs: &[Vec2]) -> f32 {
    (0..uvs.len())
        .map(|i| uvs[i].perp_dot(uvs[(i + 1) % uvs.len()]))
        .sum::<f32>()
        * 0.5
}

/// Wall UVs lie in the unit square, are unmirrored, and every corner's u is
/// a step fraction.
fn assert_wall_uvs(mesh: &Mesh, walls: impl Iterator<Item = usize>, steps: u32) {
    let map = mesh.active_uv_map().unwrap();
    for face in walls {
        let uvs = &map.uvs[face];
        assert!(uv_area(uvs) > 0.0, "wall {face} UVs are mirrored: {uvs:?}");
        for uv in uvs {
            assert!((-1e-6..=1.0 + 1e-6).contains(&uv.x) && (-1e-6..=1.0 + 1e-6).contains(&uv.y));
            let step = uv.x * steps as f32 * 2.0;
            assert!((step - step.round()).abs() < 1e-3, "{uv:?}");
        }
    }
}

#[test]
fn full_merged_spin_of_an_offset_square_is_a_closed_torus() {
    let mut mesh = square();
    let selection = mesh
        .spin(&MeshSelection::from_faces([0]), &spin(TAU, 16))
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 64);
    assert_eq!(mesh.faces.len(), 64);
    assert_eq!(euler(&mesh), 0, "a torus");
    assert!(volume(&mesh) > 0.0, "faces point outwards");
    assert!(
        min_vertex_distance(&mesh) > 0.1,
        "no duplicate seam vertices"
    );
    assert_eq!(selection.faces.len(), 64);
    assert_wall_uvs(&mesh, 0..64, 16);
    // Weights follow the rotated copies of each profile vertex.
    let weights = &mesh.weight_layer("w").unwrap().weights;
    for (p, w) in mesh.positions.iter().zip(weights) {
        assert!((Vec2::new(p.x, p.z).length() - w).abs() < 1e-4);
    }
}

#[test]
fn partial_spin_keeps_start_and_end_caps_and_selects_the_end() {
    let base = square();
    let mut mesh = base.clone();
    let selection = mesh
        .spin(&MeshSelection::from_faces([0]), &spin(FRAC_PI_2, 4))
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 4 * 5);
    assert_eq!(mesh.faces.len(), 2 + 16);
    assert_eq!(euler(&mesh), 2);
    assert!(volume(&mesh) > 0.0);
    // Positive angles turn +X towards -Z about +Y.
    assert_eq!(selection.faces.len(), 1);
    let end = *selection.faces.first().unwrap();
    let centre = mesh.faces[end]
        .iter()
        .map(|&v| mesh.positions[v as usize])
        .sum::<Vec3>()
        / 4.0;
    assert!(
        centre.distance(Vec3::new(0.0, 0.0, -2.5)) < 1e-5,
        "{centre:?}"
    );
    // Caps keep the source UVs (up to the start cap's reversal).
    let source: BTreeSet<[i32; 2]> = base.active_uv_map().unwrap().uvs[0]
        .iter()
        .map(|uv| [(uv.x * 100.0) as i32, (uv.y * 100.0) as i32])
        .collect();
    for cap in [0, end] {
        let uvs: BTreeSet<[i32; 2]> = mesh.active_uv_map().unwrap().uvs[cap]
            .iter()
            .map(|uv| [(uv.x * 100.0) as i32, (uv.y * 100.0) as i32])
            .collect();
        assert_eq!(uvs, source);
    }
    assert_wall_uvs(&mesh, 2..18, 4);
    // A negative angle mirrors the sweep and still faces outwards.
    let mut mesh = base.clone();
    mesh.spin(&MeshSelection::from_faces([0]), &spin(-PI, 6))
        .unwrap();
    assert_closed_manifold(&mesh);
    assert!(volume(&mesh) > 0.0);
    // Without merging, a full turn leaves the seam unwelded.
    let mut mesh = base.clone();
    let options = SpinOptions {
        merge_ends: false,
        ..spin(TAU, 16)
    };
    mesh.spin(&MeshSelection::from_faces([0]), &options)
        .unwrap();
    assert_eq!(mesh.positions.len(), 4 * 17);
    assert_eq!(mesh.faces.len(), 64 + 2);
}

#[test]
fn spinning_a_profile_on_the_axis_shares_its_axis_vertices() {
    let mut mesh = half_disc();
    mesh.spin(&MeshSelection::from_faces([0]), &spin(TAU, 16))
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 2 + 3 * 16);
    assert_eq!(mesh.faces.len(), 64);
    assert_eq!(mesh.faces.iter().filter(|f| f.len() == 3).count(), 32);
    assert_eq!(euler(&mesh), 2, "a sphere");
    let v = volume(&mesh);
    assert!(v > 3.4 && v < 4.0 * PI / 3.0, "{v}");
    assert_wall_uvs(&mesh, 0..64, 16);
    // A half turn keeps both caps, which share the axis edge.
    let mut mesh = half_disc();
    mesh.spin(&MeshSelection::from_faces([0]), &spin(PI, 8))
        .unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 2 + 3 * 9);
    assert!(volume(&mesh) > 0.0);
}

#[test]
fn spinning_open_boundary_edges_makes_a_surface_without_seam_duplicates() {
    let base = strip();
    let mut mesh = base.clone();
    let selection = mesh
        .spin(&MeshSelection::from_edges(outer_edges()), &spin(TAU, 12))
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.positions.len(), 10 + 5 * 11);
    assert_eq!(mesh.faces.len(), 4 + 4 * 12);
    assert!(min_vertex_distance(&mesh) > 0.05);
    assert_eq!(selection.faces.len(), 48);
    // Only the seam (the profile edges, shared with the strip) is used twice
    // in one direction; the surface itself is consistently wound.
    let repeated: Vec<_> = directed_uses(&mesh)
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .collect();
    assert_eq!(repeated.len(), 4);
    assert_wall_uvs(&mesh, 4..52, 12);
    // v runs along the profile's arc length.
    let map = mesh.active_uv_map().unwrap();
    let mut vs: Vec<f32> = (4..52)
        .flat_map(|f| map.uvs[f].iter().map(|uv| uv.y))
        .collect();
    vs.sort_by(f32::total_cmp);
    assert!(vs[0].abs() < 1e-6 && (vs[vs.len() - 1] - 1.0).abs() < 1e-6);

    // A partial spin continues the strip consistently and selects the end.
    let mut mesh = base.clone();
    let selection = mesh
        .spin(
            &MeshSelection::from_edges(outer_edges()),
            &spin(FRAC_PI_2, 3),
        )
        .unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 10 + 15);
    assert_eq!(selection.edges.len(), 4);
    assert_eq!(selection.vertices.len(), 5);
    assert!(selection.faces.is_empty());
    for &v in &selection.vertices {
        assert!(
            mesh.positions[v as usize].x.abs() < 1e-5,
            "ends a quarter turn away"
        );
    }
    // Selecting the vertices of the outer side picks the same edges.
    let mut by_vertices = base.clone();
    let vertices = MeshSelection::from_vertices((0..5u32).map(|i| 2 * i + 1));
    by_vertices.spin(&vertices, &spin(FRAC_PI_2, 3)).unwrap();
    assert_eq!(by_vertices, mesh);
}

#[test]
fn spinning_faces_joined_to_a_mesh_sweeps_them_out_of_it() {
    // Hinge the cube's top face up about its back edge (y = 1, z = -1).
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let options = SpinOptions {
        axis_origin: Vec3::new(0.0, 1.0, -1.0),
        axis: Vec3::X,
        angle: -FRAC_PI_2,
        steps: 4,
        ..Default::default()
    };
    let selection = mesh
        .spin(&MeshSelection::from_faces([3]), &options)
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 8 + 8);
    assert_eq!(mesh.faces.len(), 5 + 12 + 1);
    assert!(volume(&mesh) > 8.0 + 5.0, "{}", volume(&mesh));
    let end = *selection.faces.first().unwrap();
    assert!(mesh.face_normal(end).z < -0.99, "the end cap faces back");
    // A merged full turn of an attached region would overlap itself.
    let before = Mesh::primitive(Primitive::Cube);
    let mut mesh = before.clone();
    let options = SpinOptions {
        angle: TAU,
        ..options
    };
    assert!(
        mesh.spin(&MeshSelection::from_faces([3]), &options)
            .is_err()
    );
    assert_eq!(mesh, before);
}

#[test]
fn seams_and_sharp_edges_follow_the_profile_copies() {
    let mut mesh = square();
    mesh.set_seams([[0, 1]], true).unwrap();
    mesh.set_sharp_edges([[1, 2]], true).unwrap();
    mesh.spin(&MeshSelection::from_faces([0]), &spin(FRAC_PI_2, 4))
        .unwrap();
    mesh.validate().unwrap();
    // Every step's copy of the flagged profile edge keeps the flag.
    assert_eq!(mesh.attributes.seams.len(), 5);
    assert_eq!(mesh.attributes.sharp_edges.len(), 5);
    for &[a, b] in &mesh.attributes.seams {
        let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
        assert!((pa.y + 0.5).abs() < 1e-5 && (pb.y + 0.5).abs() < 1e-5);
    }
}

#[test]
fn spin_duplicate_makes_rotated_copies() {
    let base = square();
    let mut mesh = base.clone();
    let options = SpinOptions {
        duplicate: true,
        ..spin(FRAC_PI_2, 3)
    };
    let selection = mesh
        .spin(&MeshSelection::from_faces([0]), &options)
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (16, 4));
    assert_eq!(selection.faces, [3].into_iter().collect());
    let map = mesh.active_uv_map().unwrap();
    for face in 1..4 {
        assert_eq!(map.uvs[face], base.active_uv_map().unwrap().uvs[0]);
    }
    // A merged full turn skips the copy that would land on the original.
    let mut mesh = base.clone();
    let options = SpinOptions {
        duplicate: true,
        ..spin(TAU, 4)
    };
    mesh.spin(&MeshSelection::from_faces([0]), &options)
        .unwrap();
    assert_eq!(mesh.faces.len(), 4);
    assert!(min_vertex_distance(&mesh) > 0.5);
    // Edges cannot be duplicated without faces.
    let before = strip();
    let mut mesh = before.clone();
    assert!(
        mesh.spin(&MeshSelection::from_edges(outer_edges()), &options)
            .is_err()
    );
    assert_eq!(mesh, before);
}

#[test]
fn screw_moves_along_the_axis_each_turn() {
    let mut mesh = square();
    let options = ScrewOptions {
        steps: 8,
        turns: 2,
        offset_per_turn: 2.0,
        ..Default::default()
    };
    let selection = mesh
        .screw(&MeshSelection::from_faces([0]), &options)
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 4 * 17);
    assert_eq!(mesh.faces.len(), 4 * 16 + 2);
    assert!(volume(&mesh) > 0.0);
    let end = *selection.faces.first().unwrap();
    let centre = mesh.faces[end]
        .iter()
        .map(|&v| mesh.positions[v as usize])
        .sum::<Vec3>()
        / 4.0;
    assert!(
        centre.distance(Vec3::new(2.5, 4.0, 0.0)) < 1e-4,
        "{centre:?}"
    );
}

#[test]
fn screw_modifier_sweeps_without_changing_the_source() {
    let base = square();
    let lathe = base.screwed(&ScrewOptions::default()).unwrap();
    assert_closed_manifold(&lathe);
    assert_eq!(lathe.positions.len(), 4 * 16);
    assert_eq!(euler(&lathe), 0);
    assert_eq!(base, square());
    let helix = base
        .screwed(&ScrewOptions {
            offset_per_turn: 1.5,
            ..Default::default()
        })
        .unwrap();
    assert_closed_manifold(&helix);
    assert_eq!(helix.faces.len(), 4 * 16 + 2);
    // A strip profile with an axis-touching side becomes a closed solid.
    let mut profile = strip();
    for i in 0..5 {
        profile.positions[2 * i].x = 0.0;
    }
    let solid = profile.screwed(&ScrewOptions::default()).unwrap();
    solid.validate().unwrap();
    assert_closed_manifold(&solid);
    assert!(volume(&solid) > 0.0);
    // Closed meshes have nothing to sweep.
    let cube = Mesh::primitive(Primitive::Cube);
    assert!(cube.screwed(&ScrewOptions::default()).is_err());
    let copies = cube
        .screwed(&ScrewOptions {
            duplicate: true,
            axis_origin: Vec3::new(5.0, 0.0, 0.0),
            steps: 4,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(copies.faces.len(), 6 * 4);
}

#[test]
fn spin_rejects_bad_input_atomically() {
    let base = strip();
    let faces = MeshSelection::from_faces([0]);
    let cases: Vec<(MeshSelection, SpinOptions)> = vec![
        (MeshSelection::new(), spin(1.0, 4)),
        (MeshSelection::from_faces([9]), spin(1.0, 4)),
        (MeshSelection::from_edges([[0, 3]]), spin(1.0, 4)),
        (MeshSelection::from_edges([[2, 3]]), spin(1.0, 4)),
        (MeshSelection::from_vertices([1]), spin(1.0, 4)),
        (MeshSelection::from_vertices([99]), spin(1.0, 4)),
        (faces.clone(), spin(0.0, 4)),
        (faces.clone(), spin(f32::NAN, 4)),
        (faces.clone(), spin(7.0, 4)),
        (faces.clone(), spin(1.0, 0)),
        (faces.clone(), spin(1.0, 200_000)),
        (faces.clone(), spin(TAU, 2)),
        (
            faces.clone(),
            SpinOptions {
                axis: Vec3::ZERO,
                ..spin(1.0, 4)
            },
        ),
        (
            faces.clone(),
            SpinOptions {
                axis_origin: Vec3::splat(f32::INFINITY),
                ..spin(1.0, 4)
            },
        ),
        // Spinning about an axis in the faces' own plane direction.
        (
            faces.clone(),
            SpinOptions {
                axis: Vec3::Z,
                axis_origin: Vec3::new(0.0, 5.0, 0.0),
                ..spin(1.0, 4)
            },
        ),
    ];
    for (selection, options) in cases {
        let mut mesh = base.clone();
        assert!(
            mesh.spin(&selection, &options).is_err(),
            "{selection:?} {options:?}"
        );
        assert_eq!(mesh, base);
    }
    // A closed selection has no boundary to sweep.
    let cube = Mesh::primitive(Primitive::Cube);
    let mut mesh = cube.clone();
    assert!(
        mesh.spin(&MeshSelection::from_faces(0..6), &spin(1.0, 4))
            .is_err()
    );
    assert_eq!(mesh, cube);
    // Output limits are checked before anything is built.
    let mut mesh = square();
    let huge = ScrewOptions {
        steps: 10_000,
        turns: 100,
        offset_per_turn: 1.0,
        ..Default::default()
    };
    let error = mesh
        .screw(&MeshSelection::from_faces([0]), &huge)
        .unwrap_err()
        .to_string();
    assert!(error.contains("two million"), "{error}");
    let too_many = ScrewOptions {
        turns: 1_000,
        ..huge
    };
    assert!(
        mesh.screw(&MeshSelection::from_faces([0]), &too_many)
            .is_err()
    );
    assert_eq!(mesh, square());
}

#[test]
fn spin_and_screw_options_round_trip_through_serde() {
    let options = SpinOptions {
        axis_origin: Vec3::new(1.0, 2.0, 3.0),
        axis: Vec3::Z,
        angle: 1.25,
        steps: 7,
        duplicate: true,
        merge_ends: false,
    };
    let json = serde_json::to_string(&options).unwrap();
    assert_eq!(serde_json::from_str::<SpinOptions>(&json).unwrap(), options);
    let options = ScrewOptions {
        axis_origin: Vec3::new(1.0, 0.0, 0.0),
        axis: Vec3::X,
        angle: 3.0,
        steps: 5,
        duplicate: true,
        merge_ends: false,
        offset_per_turn: 0.75,
        turns: 3,
    };
    let json = serde_json::to_string(&options).unwrap();
    assert_eq!(
        serde_json::from_str::<ScrewOptions>(&json).unwrap(),
        options
    );
    assert_eq!(
        serde_json::from_str::<SpinOptions>("{}").unwrap(),
        SpinOptions::default()
    );
    let defaults = ScrewOptions::default();
    assert_eq!((defaults.steps, defaults.turns), (16, 1));
    assert!((defaults.angle - TAU).abs() < 1e-6);
}
