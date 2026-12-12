//! UV unwrapping, projections, islands, seams and packing.
use meshmallow_core::{
    ChartSolver, CubeProjectOptions, Mesh, MeshTopology, PackOptions, Primitive, ProjectionAxis,
    SmartProjectOptions, UnwrapMethod, UnwrapOptions, UnwrapReport, Vec2, Vec3, WrapProjectOptions,
};
use std::collections::BTreeSet;

// ---------------------------------------------------------------- helpers

fn all() -> BTreeSet<usize> {
    BTreeSet::new()
}

fn uv_area(uvs: &[Vec2]) -> f32 {
    (0..uvs.len())
        .map(|i| uvs[i].perp_dot(uvs[(i + 1) % uvs.len()]))
        .sum::<f32>()
        * 0.5
}

/// A planar grid of `nx` x `nz` quads on XZ (facing +Y), spacing `dx`, `dz`.
fn grid(nx: u32, nz: u32, dx: f32, dz: f32) -> Mesh {
    let mut positions = Vec::new();
    for z in 0..=nz {
        for x in 0..=nx {
            positions.push(Vec3::new(x as f32 * dx, 0.0, -(z as f32) * dz));
        }
    }
    let mut faces = Vec::new();
    let row = nx + 1;
    for z in 0..nz {
        for x in 0..nx {
            let i = z * row + x;
            faces.push(vec![i, i + 1, i + 1 + row, i + row]);
        }
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    mesh
}

/// A UV sphere of `segments` x `rings` with quads and pole triangles.
fn sphere(segments: u32, rings: u32) -> Mesh {
    let mut positions = vec![Vec3::Y];
    for ring in 1..rings {
        let theta = std::f32::consts::PI * ring as f32 / rings as f32;
        for segment in 0..segments {
            let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
            positions.push(Vec3::new(
                theta.sin() * phi.cos(),
                theta.cos(),
                theta.sin() * phi.sin(),
            ));
        }
    }
    let south = positions.len() as u32;
    positions.push(-Vec3::Y);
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

/// Seam edges along the meridian at segment 0 of [`sphere`].
fn meridian(segments: u32, rings: u32) -> Vec<[u32; 2]> {
    let mut edges = vec![[0, 1]];
    for r in 1..rings - 1 {
        edges.push([1 + (r - 1) * segments, 1 + r * segments]);
    }
    edges.push([1 + (rings - 2) * segments, 1 + (rings - 1) * segments]);
    edges
}

fn cube() -> Mesh {
    Mesh::primitive(Primitive::Cube)
}

/// The seams of a cross-shaped cube net centered on the +Z face.
fn cross_seams() -> Vec<[u32; 2]> {
    vec![[0, 1], [1, 2], [0, 3], [0, 4], [1, 5], [2, 6], [3, 7]]
}

/// Every corner's UV is finite and the map matches the faces.
fn assert_map_aligned(mesh: &Mesh) {
    mesh.validate().unwrap();
    let map = mesh.active_uv_map().expect("active UV map");
    assert_eq!(map.uvs.len(), mesh.faces.len());
    for (uvs, face) in map.uvs.iter().zip(&mesh.faces) {
        assert_eq!(uvs.len(), face.len());
        assert!(uvs.iter().all(|uv| uv.is_finite()));
    }
}

/// Every target face has positive (unmirrored, unflipped) UV area.
fn assert_unflipped(mesh: &Mesh, faces: impl IntoIterator<Item = usize>) {
    let map = mesh.active_uv_map().unwrap();
    for face in faces {
        assert!(
            uv_area(&map.uvs[face]) > 0.0,
            "face {face} is flipped: {:?}",
            map.uvs[face]
        );
    }
}

fn assert_inside_unit(mesh: &Mesh, faces: impl IntoIterator<Item = usize>) {
    let map = mesh.active_uv_map().unwrap();
    for face in faces {
        for uv in &map.uvs[face] {
            assert!(
                (-1e-5..=1.0 + 1e-5).contains(&uv.x) && (-1e-5..=1.0 + 1e-5).contains(&uv.y),
                "face {face} UV {uv:?} outside the unit square"
            );
        }
    }
}

/// UV bounding box of a set of faces.
fn uv_bounds(mesh: &Mesh, faces: &[usize]) -> (Vec2, Vec2) {
    let map = mesh.active_uv_map().unwrap();
    faces.iter().flat_map(|&f| map.uvs[f].iter()).fold(
        (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
        |(l, h), uv| (l.min(*uv), h.max(*uv)),
    )
}

fn island_count(mesh: &Mesh) -> usize {
    mesh.uv_islands(&all(), mesh.attributes.active_uv_map).len()
}

fn conformal() -> UnwrapOptions {
    UnwrapOptions {
        method: UnwrapMethod::Conformal,
        ..UnwrapOptions::default()
    }
}

/// Positions, faces, weights and seams are untouched by UV operators.
fn assert_geometry_unchanged(before: &Mesh, after: &Mesh) {
    assert_eq!(before.positions, after.positions);
    assert_eq!(before.faces, after.faces);
    assert_eq!(before.attributes.weights, after.attributes.weights);
    assert_eq!(before.attributes.seams, after.attributes.seams);
    assert_eq!(before.attributes.sharp_edges, after.attributes.sharp_edges);
}

// ---------------------------------------------------------------- unwrap

#[test]
fn lscm_reproduces_a_planar_grid_up_to_similarity() {
    for method in [UnwrapMethod::Conformal, UnwrapMethod::AngleBased] {
        let mut mesh = grid(6, 4, 0.5, 0.75);
        let report = mesh
            .unwrap(
                &all(),
                &UnwrapOptions {
                    method,
                    ..UnwrapOptions::default()
                },
            )
            .unwrap();
        assert_map_aligned(&mesh);
        assert_eq!(report.charts.len(), 1);
        assert_eq!(report.flipped(), 0);
        let map = mesh.active_uv_map().unwrap();
        // Compare every edge length ratio against the first edge.
        let mut ratio = None;
        for (face, vertices) in mesh.faces.iter().enumerate() {
            for k in 0..4 {
                let (a, b) = (vertices[k] as usize, vertices[(k + 1) % 4] as usize);
                let length_3d = mesh.positions[a].distance(mesh.positions[b]);
                let length_uv = map.uvs[face][k].distance(map.uvs[face][(k + 1) % 4]);
                let r = length_uv / length_3d;
                let first = *ratio.get_or_insert(r);
                assert!(
                    ((r - first) / first).abs() < 1e-3,
                    "{method:?}: edge ratio {r} differs from {first}"
                );
            }
        }
        assert_unflipped(&mesh, 0..mesh.faces.len());
        assert_inside_unit(&mesh, 0..mesh.faces.len());
        let chart = &report.charts[0];
        assert!(chart.angle_distortion_max < 1e-3, "{chart:?}");
        assert!(chart.area_distortion_max < 1.001, "{chart:?}");
    }
}

#[test]
fn cube_with_cross_seams_unwraps_to_one_flat_island() {
    for method in [UnwrapMethod::Conformal, UnwrapMethod::AngleBased] {
        let mut mesh = cube();
        mesh.set_seams(cross_seams(), true).unwrap();
        let before = mesh.clone();
        let report = mesh
            .unwrap(
                &all(),
                &UnwrapOptions {
                    method,
                    ..UnwrapOptions::default()
                },
            )
            .unwrap();
        assert_map_aligned(&mesh);
        assert_geometry_unchanged(&before, &mesh);
        assert_eq!(report.charts.len(), 1);
        assert_eq!(report.flipped(), 0);
        assert_eq!(island_count(&mesh), 1);
        assert_unflipped(&mesh, 0..6);
        // Developable: every face is a square of the same size.
        let map = mesh.active_uv_map().unwrap();
        let side = map.uvs[0][0].distance(map.uvs[0][1]);
        for uvs in &map.uvs {
            for k in 0..4 {
                let d = uvs[k].distance(uvs[(k + 1) % 4]);
                assert!(
                    (d - side).abs() < 1e-3 * side,
                    "{method:?}: side {d} != {side}"
                );
            }
            assert!((uv_area(uvs) - side * side).abs() < 2e-3 * side * side);
        }
    }
}

#[test]
fn cube_with_every_edge_a_seam_unwraps_to_six_islands() {
    let mut mesh = cube();
    let edges = mesh.edges();
    mesh.set_seams(edges, true).unwrap();
    let report = mesh.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    assert_map_aligned(&mesh);
    assert_eq!(report.charts.len(), 6);
    assert_eq!(report.flipped(), 0);
    assert_eq!(island_count(&mesh), 6);
    assert_unflipped(&mesh, 0..6);
    assert_inside_unit(&mesh, 0..6);
}

#[test]
fn uv_sphere_with_a_meridian_seam_unwraps_without_flips() {
    for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
        let mut mesh = sphere(32, 16);
        mesh.set_seams(meridian(32, 16), true).unwrap();
        let report = mesh
            .unwrap(
                &all(),
                &UnwrapOptions {
                    method,
                    ..UnwrapOptions::default()
                },
            )
            .unwrap();
        assert_map_aligned(&mesh);
        assert_eq!(report.charts.len(), 1);
        let chart = &report.charts[0];
        eprintln!("{method:?}: {chart:?}");
        assert_eq!(chart.flipped, 0);
        assert_eq!(chart.cut_edges, 0);
        assert_unflipped(&mesh, 0..mesh.faces.len());
        assert_eq!(island_count(&mesh), 1);
        assert!(chart.angle_distortion_mean < 0.15, "{chart:?}");
        assert!(chart.angle_distortion_max < 1.2, "{chart:?}");
    }
}

#[test]
fn cylinder_side_with_one_seam_unwraps_to_a_rectangle() {
    let mut mesh = Mesh::primitive(Primitive::Cylinder);
    mesh.set_seams([[0, 32]], true).unwrap();
    let side: BTreeSet<usize> = (0..32).collect();
    let caps_before: Vec<Vec<Vec2>> = mesh.active_uv_map().unwrap().uvs[32..].to_vec();
    let report = mesh
        .unwrap(
            &side,
            &UnwrapOptions {
                pack: false,
                ..UnwrapOptions::default()
            },
        )
        .unwrap();
    assert_map_aligned(&mesh);
    assert_eq!(report.charts.len(), 1);
    assert_eq!(report.flipped(), 0);
    // Only the target faces changed.
    assert_eq!(&mesh.active_uv_map().unwrap().uvs[32..], &caps_before[..]);
    let faces: Vec<usize> = (0..32).collect();
    let (low, high) = uv_bounds(&mesh, &faces);
    let size = high - low;
    let (long, short) = (size.max_element(), size.min_element());
    let perimeter = 64.0 * (std::f32::consts::PI / 32.0).sin();
    assert!(
        (long / short - perimeter / 2.0).abs() < 1e-3 * perimeter,
        "aspect {} != {}",
        long / short,
        perimeter / 2.0
    );
    let area: f32 = faces
        .iter()
        .map(|&f| uv_area(&mesh.active_uv_map().unwrap().uvs[f]))
        .sum();
    assert!(
        (area / (long * short) - 1.0).abs() < 1e-3,
        "not a rectangle"
    );
}

#[test]
fn report_serializes() {
    let mut mesh = cube();
    mesh.set_seams(cross_seams(), true).unwrap();
    let report = mesh.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    let json = serde_json::to_string(&report).unwrap();
    let back: UnwrapReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back, report);
    assert_eq!(report.charts[0].solver, ChartSolver::AngleBased);
}

#[test]
fn options_round_trip_through_serde() {
    let unwrap = UnwrapOptions {
        method: UnwrapMethod::Conformal,
        fill_holes: false,
        correct_aspect: false,
        aspect_ratio: 2.0,
        margin: 0.02,
        pack: false,
        iterations: 7,
    };
    let json = serde_json::to_string(&unwrap).unwrap();
    assert!(json.contains("\"conformal\""));
    assert_eq!(
        serde_json::from_str::<UnwrapOptions>(&json).unwrap(),
        unwrap
    );
    assert_eq!(
        serde_json::from_str::<UnwrapOptions>("{}").unwrap(),
        UnwrapOptions::default()
    );
    let smart = SmartProjectOptions {
        angle_limit: 0.5,
        island_margin: 0.01,
        area_weight: 0.5,
        correct_aspect: false,
        aspect_ratio: 0.5,
        scale_to_bounds: true,
    };
    let json = serde_json::to_string(&smart).unwrap();
    assert_eq!(
        serde_json::from_str::<SmartProjectOptions>(&json).unwrap(),
        smart
    );
    assert_eq!(
        serde_json::from_str::<SmartProjectOptions>("{}").unwrap(),
        SmartProjectOptions::default()
    );
    let pack = PackOptions {
        margin: 0.05,
        rotate: false,
        scale: false,
    };
    let json = serde_json::to_string(&pack).unwrap();
    assert_eq!(serde_json::from_str::<PackOptions>(&json).unwrap(), pack);
    assert_eq!(
        serde_json::from_str::<PackOptions>("{}").unwrap(),
        PackOptions::default()
    );
    let cube = CubeProjectOptions {
        cube_size: 3.0,
        correct_aspect: false,
        aspect_ratio: 2.0,
        clip_to_bounds: true,
        scale_to_bounds: true,
    };
    let json = serde_json::to_string(&cube).unwrap();
    assert_eq!(
        serde_json::from_str::<CubeProjectOptions>(&json).unwrap(),
        cube
    );
    assert_eq!(
        serde_json::from_str::<CubeProjectOptions>("{}").unwrap(),
        CubeProjectOptions::default()
    );
    let wrap = WrapProjectOptions {
        axis: ProjectionAxis::Z,
        radius: 2.0,
        correct_aspect: false,
        aspect_ratio: 1.5,
        clip_to_bounds: true,
        scale_to_bounds: false,
    };
    let json = serde_json::to_string(&wrap).unwrap();
    assert!(json.contains("\"z\""));
    assert_eq!(
        serde_json::from_str::<WrapProjectOptions>(&json).unwrap(),
        wrap
    );
    assert_eq!(
        serde_json::from_str::<WrapProjectOptions>("{}").unwrap(),
        WrapProjectOptions::default()
    );
    // Blender's defaults.
    let defaults = UnwrapOptions::default();
    assert_eq!(defaults.method, UnwrapMethod::AngleBased);
    assert!(defaults.fill_holes && defaults.correct_aspect && defaults.pack);
    assert_eq!(defaults.margin, 0.001);
    assert!((SmartProjectOptions::default().angle_limit.to_degrees() - 66.0).abs() < 1e-4);
    let _ = MeshTopology::new(&grid(1, 1, 1.0, 1.0));
}
