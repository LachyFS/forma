//! UV unwrapping, projections, islands, seams and packing.
use std::collections::BTreeSet;
use supersolid_core::{
    ChartSolver, CubeProjectOptions, Mesh, MeshTopology, PackOptions, Primitive, ProjectionAxis,
    SmartProjectOptions, UnwrapMethod, UnwrapOptions, UnwrapReport, Vec2, Vec3, WrapProjectOptions,
};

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

/// A cube projection big enough that small test meshes stay in one tile.
fn one_tile_cube() -> CubeProjectOptions {
    CubeProjectOptions {
        cube_size: 8.0,
        ..CubeProjectOptions::default()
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

fn torus(segments: u32, sides: u32) -> Mesh {
    let mut positions = Vec::new();
    for s in 0..segments {
        let phi = std::f32::consts::TAU * s as f32 / segments as f32;
        for t in 0..sides {
            let theta = std::f32::consts::TAU * t as f32 / sides as f32;
            let radial = 1.0 + 0.35 * theta.cos();
            positions.push(Vec3::new(
                radial * phi.cos(),
                0.35 * theta.sin(),
                radial * phi.sin(),
            ));
        }
    }
    let mut faces = Vec::new();
    for s in 0..segments {
        for t in 0..sides {
            let (ns, nt) = ((s + 1) % segments, (t + 1) % sides);
            faces.push(vec![
                s * sides + t,
                s * sides + nt,
                ns * sides + nt,
                ns * sides + t,
            ]);
        }
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    mesh
}

/// A grid of `n` x `n` quads with the middle `hole` x `hole` quads removed.
fn grid_with_hole(n: u32, hole: u32) -> Mesh {
    let mut mesh = grid(n, n, 1.0, 1.0);
    let start = (n - hole) / 2;
    let mut index = 0;
    mesh.faces.retain(|_| {
        let (x, z) = (index % n, index / n);
        index += 1;
        !((start..start + hole).contains(&x) && (start..start + hole).contains(&z))
    });
    mesh.validate().unwrap();
    mesh
}

/// Separate quads (no shared vertices), each with its own UV rectangle.
fn separate_quads(uv_rects: &[(Vec2, Vec2, f32)]) -> Mesh {
    let mut positions = Vec::new();
    let mut faces = Vec::new();
    for (i, _) in uv_rects.iter().enumerate() {
        let base = positions.len() as u32;
        let x = i as f32 * 3.0;
        positions.extend([
            Vec3::new(x, 0.0, 0.0),
            Vec3::new(x + 1.0, 0.0, 0.0),
            Vec3::new(x + 1.0, 0.0, -1.0),
            Vec3::new(x, 0.0, -1.0),
        ]);
        faces.push(vec![base, base + 1, base + 2, base + 3]);
    }
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    let uvs = uv_rects
        .iter()
        .map(|&(origin, size, angle)| {
            let rotation = Vec2::from_angle(angle);
            [
                Vec2::ZERO,
                Vec2::new(size.x, 0.0),
                size,
                Vec2::new(0.0, size.y),
            ]
            .iter()
            .map(|&corner| origin + rotation.rotate(corner))
            .collect()
        })
        .collect();
    mesh.uv_map_mut("UVMap").unwrap().uvs = uvs;
    mesh.validate().unwrap();
    mesh
}

fn add_mask(mesh: &mut Mesh) {
    mesh.add_weight_layer("mask", 0.0).unwrap();
    let weights: Vec<f32> = mesh.positions.iter().map(|p| p.x * 0.5 + 0.1).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
}

/// Island bounding boxes are inside the unit square, disjoint, and at least
/// `margin` apart.
fn assert_packed(mesh: &Mesh, islands: &[Vec<usize>], margin: f32) {
    let boxes: Vec<(Vec2, Vec2)> = islands.iter().map(|i| uv_bounds(mesh, i)).collect();
    for (i, &(low, high)) in boxes.iter().enumerate() {
        assert!(
            low.cmpge(Vec2::splat(-1e-5)).all() && high.cmple(Vec2::splat(1.0 + 1e-5)).all(),
            "island {i} at {low:?}..{high:?} leaves the unit square"
        );
        for (j, &(other_low, other_high)) in boxes.iter().enumerate().skip(i + 1) {
            let gap = (other_low - high).max(low - other_high).max_element();
            assert!(
                gap >= margin - 1e-5,
                "islands {i} and {j} are {gap} apart (margin {margin})"
            );
        }
    }
}

#[test]
fn closed_sphere_without_seams_is_cut_into_one_island() {
    for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
        let mut mesh = sphere(32, 16);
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
        // Cut along a pole-to-pole meridian (15 ring gaps plus 2 pole edges).
        assert_eq!(chart.cut_edges, 16, "{method:?}");
        assert_eq!(chart.flipped, 0);
        assert!(chart.angle_distortion_mean < 0.15);
        assert_unflipped(&mesh, 0..mesh.faces.len());
        assert_inside_unit(&mesh, 0..mesh.faces.len());
        assert_eq!(island_count(&mesh), 1);
        // The cut is not stored as seams.
        assert!(mesh.attributes.seams.is_empty());
    }
}

#[test]
fn closed_meshes_with_a_cut_of_one_edge_open_up() {
    let tetrahedron = Mesh::new(
        vec![
            Vec3::new(1.0, 1.0, 1.0),
            Vec3::new(-1.0, -1.0, 1.0),
            Vec3::new(-1.0, 1.0, -1.0),
            Vec3::new(1.0, -1.0, -1.0),
        ],
        vec![vec![0, 1, 3], vec![0, 2, 1], vec![0, 3, 2], vec![1, 2, 3]],
    );
    let one_seam = |mut mesh: Mesh| {
        let edge = mesh.edges()[0];
        mesh.attributes.seams.insert(edge);
        mesh
    };
    let two_seams = |mut mesh: Mesh| {
        let edges = mesh.edges();
        let first = edges[0];
        let apart = edges
            .iter()
            .find(|edge| edge.iter().all(|v| !first.contains(v)))
            .unwrap();
        mesh.attributes.seams.extend([first, *apart]);
        mesh
    };
    let cube = || Mesh::primitive(Primitive::Cube);
    for (name, base) in [
        ("tetrahedron", tetrahedron.clone()),
        ("tetrahedron with a seam", one_seam(tetrahedron)),
        ("cube with a seam", one_seam(cube())),
        ("cube with two seams", two_seams(cube())),
        ("sphere with a seam", one_seam(sphere(16, 8))),
    ] {
        for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
            let mut mesh = base.clone();
            let options = UnwrapOptions {
                method,
                ..UnwrapOptions::default()
            };
            let report = mesh.unwrap(&all(), &options).unwrap();
            assert_map_aligned(&mesh);
            assert_eq!(report.charts.len(), 1, "{name}");
            assert_eq!(report.flipped(), 0, "{name} {method:?}");
            assert_unflipped(&mesh, 0..mesh.faces.len());
            assert_inside_unit(&mesh, 0..mesh.faces.len());
            // Both directions of the square are used, not one line of it.
            let faces: Vec<usize> = (0..mesh.faces.len()).collect();
            let (low, high) = uv_bounds(&mesh, &faces);
            assert!(
                (high - low).min_element() > 0.2,
                "{name} {method:?}: {low} to {high}"
            );
            // The extra cut is not stored as a seam.
            assert_eq!(mesh.attributes.seams, base.attributes.seams);
        }
    }
}

#[test]
fn torus_without_seams_is_cut_into_a_disc() {
    for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
        let mut mesh = torus(24, 12);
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
        let chart = &report.charts[0];
        assert_eq!(report.charts.len(), 1);
        // One loop around the ring and one around the tube.
        assert_eq!(chart.cut_edges, 24 + 12, "{method:?}");
        assert_eq!(chart.flipped, 0);
        assert_unflipped(&mesh, 0..mesh.faces.len());
        assert_eq!(island_count(&mesh), 1);
    }
}

#[test]
fn chart_with_a_hole_unwraps_without_flips() {
    for fill_holes in [true, false] {
        for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
            let mut mesh = grid_with_hole(8, 2);
            let report = mesh
                .unwrap(
                    &all(),
                    &UnwrapOptions {
                        method,
                        fill_holes,
                        ..UnwrapOptions::default()
                    },
                )
                .unwrap();
            assert_map_aligned(&mesh);
            let chart = &report.charts[0];
            assert_eq!(report.charts.len(), 1);
            assert_eq!(chart.holes_filled, usize::from(fill_holes));
            assert_eq!(chart.flipped, 0);
            assert_eq!(chart.cut_edges, 0);
            // Planar input flattens without distortion either way.
            assert!(chart.angle_distortion_max < 1e-3, "{chart:?}");
            assert_unflipped(&mesh, 0..mesh.faces.len());
        }
    }
    // A curved chart with a hole: a sphere band with both poles removed and
    // a seam along one meridian.
    let mut band = sphere(24, 12);
    let polar: Vec<usize> = (0..band.faces.len())
        .filter(|&f| band.faces[f].len() == 3)
        .collect();
    let keep: BTreeSet<usize> = (0..band.faces.len())
        .filter(|f| !polar.contains(f))
        .collect();
    let report = band.unwrap(&keep, &UnwrapOptions::default()).unwrap();
    assert_eq!(report.charts.len(), 1);
    let chart = &report.charts[0];
    assert_eq!(chart.cut_edges, 0, "an annulus is a disc with a hole");
    assert_eq!(chart.holes_filled, 1);
    assert_eq!(chart.flipped, 0);
    assert_unflipped(&band, keep.iter().copied());
}

#[test]
fn ngons_keep_one_uv_per_corner() {
    // The cylinder primitive: 32 quads and two 32-gon caps, closed, no seams.
    let mut mesh = Mesh::primitive(Primitive::Cylinder);
    let report = mesh.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    assert_map_aligned(&mesh);
    assert_eq!(report.charts.len(), 1);
    assert!(report.charts[0].cut_edges > 0);
    assert_eq!(report.charts[0].triangles, 32 * 2 + 2 * 30);
    assert_eq!(report.flipped(), 0);
    assert_unflipped(&mesh, 0..mesh.faces.len());
    // A single n-gon flattens to its exact shape.
    let mut cap = Mesh::primitive(Primitive::Cylinder);
    let report = cap
        .unwrap(&BTreeSet::from([32]), &UnwrapOptions::default())
        .unwrap();
    assert_eq!(report.charts[0].faces, vec![32]);
    assert!(report.charts[0].angle_distortion_max < 1e-3);
    let uvs = &cap.active_uv_map().unwrap().uvs[32];
    let sides: Vec<f32> = (0..32)
        .map(|k| uvs[k].distance(uvs[(k + 1) % 32]))
        .collect();
    assert!(sides.iter().all(|s| (s - sides[0]).abs() < 1e-3 * sides[0]));
    assert!(uv_area(uvs) > 0.0);
}

#[test]
fn unwrap_changes_only_target_faces() {
    let mut mesh = Mesh::primitive(Primitive::Sphere);
    add_mask(&mut mesh);
    mesh.set_sharp_edges([[0, 1]], true).unwrap();
    let before = mesh.clone();
    let targets: BTreeSet<usize> = (0..mesh.faces.len()).filter(|f| f % 3 != 0).collect();
    mesh.unwrap(&targets, &UnwrapOptions::default()).unwrap();
    assert_map_aligned(&mesh);
    assert_geometry_unchanged(&before, &mesh);
    let (old, new) = (
        before.active_uv_map().unwrap(),
        mesh.active_uv_map().unwrap(),
    );
    assert_eq!(new.name, "UVMap");
    for face in 0..mesh.faces.len() {
        if targets.contains(&face) {
            assert!(uv_area(&new.uvs[face]) > 0.0);
        } else {
            assert_eq!(old.uvs[face], new.uvs[face], "face {face} changed");
        }
    }
    assert_inside_unit(&mesh, targets.iter().copied());
}

#[test]
fn unwrap_creates_a_uv_map_when_missing_and_uses_the_active_one() {
    let mut mesh = grid(3, 3, 1.0, 1.0);
    assert!(mesh.active_uv_map().is_none());
    mesh.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    assert_map_aligned(&mesh);
    assert_eq!(mesh.attributes.uv_maps.len(), 1);
    assert_eq!(mesh.active_uv_map().unwrap().name, "UVMap");
    // With two maps only the active one changes.
    mesh.add_uv_map("Second").unwrap();
    mesh.set_active_uv_map("Second").unwrap();
    let first = mesh.uv_map("UVMap").unwrap().clone();
    mesh.smart_uv_project(&all(), &SmartProjectOptions::default())
        .unwrap();
    assert_eq!(mesh.uv_map("UVMap").unwrap(), &first);
    assert_eq!(mesh.attributes.uv_maps.len(), 2);
}

#[test]
fn unwrap_failures_leave_the_mesh_unchanged() {
    let mut mesh = sphere(8, 6);
    mesh.add_uv_map("UVMap").unwrap();
    let before = mesh.clone();
    let bad_face = BTreeSet::from([mesh.faces.len()]);
    assert!(mesh.unwrap(&bad_face, &UnwrapOptions::default()).is_err());
    for options in [
        UnwrapOptions {
            margin: f32::NAN,
            ..UnwrapOptions::default()
        },
        UnwrapOptions {
            margin: -0.1,
            ..UnwrapOptions::default()
        },
        UnwrapOptions {
            margin: 1.0,
            ..UnwrapOptions::default()
        },
        UnwrapOptions {
            iterations: 0,
            ..UnwrapOptions::default()
        },
        UnwrapOptions {
            iterations: 5000,
            ..UnwrapOptions::default()
        },
        UnwrapOptions {
            aspect_ratio: 0.0,
            ..UnwrapOptions::default()
        },
        UnwrapOptions {
            aspect_ratio: f32::INFINITY,
            ..UnwrapOptions::default()
        },
    ] {
        assert!(mesh.unwrap(&all(), &options).is_err(), "{options:?}");
        assert_eq!(mesh, before);
    }
    // A margin too large for the island count fails while packing.
    let mut many = cube();
    let edges = many.edges();
    many.set_seams(edges, true).unwrap();
    let many_before = many.clone();
    let options = UnwrapOptions {
        margin: 0.9,
        ..UnwrapOptions::default()
    };
    assert!(many.unwrap(&all(), &options).is_err());
    assert_eq!(many, many_before);
    // Called off from another thread: an error, and nothing changes. The
    // solvers' own tests check that they stop.
    for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
        let options = UnwrapOptions {
            method,
            ..UnwrapOptions::default()
        };
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let result = many.unwrap_cancellable(&all(), &options, &cancel);
        assert_eq!(result.unwrap_err().to_string(), "Unwrap cancelled");
        assert_eq!(many, many_before);
    }
    // An invalid mesh is rejected, and no UV map is created.
    let mut broken = Mesh::new(vec![Vec3::ZERO, Vec3::X, Vec3::Z], vec![vec![0, 1, 5]]);
    let broken_before = broken.clone();
    assert!(broken.unwrap(&all(), &UnwrapOptions::default()).is_err());
    assert!(
        broken
            .smart_uv_project(&all(), &SmartProjectOptions::default())
            .is_err()
    );
    assert!(
        broken
            .pack_uv_islands(&all(), &PackOptions::default())
            .is_err()
    );
    assert_eq!(broken, broken_before);
}

#[test]
fn unwrap_is_deterministic() {
    let run = || {
        let mut mesh = torus(16, 8);
        mesh.set_seams([[0, 1], [1, 2]], true).unwrap();
        let report = mesh.unwrap(&all(), &UnwrapOptions::default()).unwrap();
        (mesh, report)
    };
    let (a, report_a) = run();
    let (b, report_b) = run();
    assert_eq!(a, b);
    assert_eq!(report_a, report_b);
}

#[test]
fn non_manifold_edges_and_inconsistent_winding_split_charts() {
    // Three quads share the edge 0-1 (a fin); a fourth quad is wound against
    // its neighbour.
    let positions = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, -1.0),
        Vec3::new(0.0, 0.0, -1.0),
        Vec3::new(1.0, 0.0, 1.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(2.0, 0.0, -1.0),
        Vec3::new(2.0, 0.0, 0.0),
    ];
    let faces = vec![
        vec![0, 1, 2, 3],
        vec![1, 0, 5, 4],
        vec![0, 1, 6, 7],
        vec![2, 8, 9, 1], // runs 1 -> 2 like face 0: inconsistent winding
    ];
    let mut mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    assert_eq!(mesh.seam_charts(&all()).len(), 4);
    let report = mesh.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    assert_map_aligned(&mesh);
    assert_eq!(report.charts.len(), 4);
    assert_eq!(report.flipped(), 0);
    // Each face is unflipped relative to its own winding.
    assert_unflipped(&mesh, 0..4);
    assert_eq!(island_count(&mesh), 4);
}

#[test]
fn thin_and_mixed_faces_unwrap_to_finite_uvs() {
    // A fan of very thin triangles around a quad.
    let mut positions = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, -1.0),
        Vec3::new(0.0, 0.0, -1.0),
    ];
    positions.push(Vec3::new(0.5, 1.0e-4, 0.0));
    positions.push(Vec3::new(2.0, 0.0, -0.5));
    let faces = vec![vec![0, 4, 1, 2, 3], vec![1, 5, 2], vec![0, 3, 4]];
    let mut mesh = Mesh::new(positions, faces);
    if mesh.validate().is_err() {
        mesh.faces.pop();
    }
    mesh.validate().unwrap();
    for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
        let mut copy = mesh.clone();
        let report = copy
            .unwrap(
                &all(),
                &UnwrapOptions {
                    method,
                    ..UnwrapOptions::default()
                },
            )
            .unwrap();
        assert_map_aligned(&copy);
        assert_eq!(report.flipped(), 0);
    }
}

#[test]
fn correct_aspect_divides_u_by_the_aspect_ratio() {
    let unwrap = |aspect_ratio: f32| {
        let mut mesh = grid(4, 2, 1.0, 1.0);
        mesh.unwrap(
            &all(),
            &UnwrapOptions {
                aspect_ratio,
                pack: false,
                ..UnwrapOptions::default()
            },
        )
        .unwrap();
        let faces: Vec<usize> = (0..mesh.faces.len()).collect();
        let (low, high) = uv_bounds(&mesh, &faces);
        assert_inside_unit(&mesh, faces);
        (high - low).x / (high - low).y
    };
    let (square, wide) = (unwrap(1.0), unwrap(2.0));
    assert!((square - 2.0).abs() < 1e-3, "{square}");
    assert!((wide - 1.0).abs() < 1e-3, "{wide}");
    // Packed charts stay square in texels: U spans half of V on a 2:1 texture.
    for aspect_ratio in [2.0, 0.5] {
        let mut mesh = cube();
        let edges = mesh.edges();
        mesh.set_seams(edges, true).unwrap();
        mesh.unwrap(
            &all(),
            &UnwrapOptions {
                aspect_ratio,
                margin: 0.01,
                ..UnwrapOptions::default()
            },
        )
        .unwrap();
        assert_inside_unit(&mesh, 0..6);
        for face in 0..6 {
            let (low, high) = uv_bounds(&mesh, &[face]);
            let size = high - low;
            assert!(
                (size.x * aspect_ratio / size.y - 1.0).abs() < 1e-3,
                "{aspect_ratio}: {size:?}"
            );
        }
        let islands = mesh.uv_islands(&all(), 0);
        let boxes: Vec<(Vec2, Vec2)> = islands.iter().map(|i| uv_bounds(&mesh, i)).collect();
        for (i, a) in boxes.iter().enumerate() {
            for b in &boxes[i + 1..] {
                let gap = (b.0 - a.1).max(a.0 - b.1).max_element();
                assert!(gap >= 0.01 - 1e-5, "{aspect_ratio}: gap {gap}");
            }
        }
    }
}

#[test]
fn unwrap_of_a_10k_triangle_sphere_is_fast() {
    let mut mesh = sphere(72, 70);
    assert_eq!(mesh.triangles().len(), 9936);
    let start = std::time::Instant::now();
    let report = mesh.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    let elapsed = start.elapsed();
    eprintln!("10k-triangle sphere unwrap (debug build): {elapsed:?}");
    assert_eq!(report.flipped(), 0);
    assert_eq!(report.charts[0].solver, ChartSolver::AngleBased);
    // Generous bound for unoptimized builds; see the ignored release bench.
    assert!(elapsed.as_secs_f32() < 20.0);
}

/// `cargo test -p supersolid-core --release --test uv -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_unwrap_10k_triangle_sphere() {
    for (segments, rings, label) in [(72, 70, "10k"), (144, 140, "40k")] {
        for seams in [true, false] {
            for method in [UnwrapMethod::AngleBased, UnwrapMethod::Conformal] {
                let mut best = f32::MAX;
                let mut iterations = 0;
                for _ in 0..3 {
                    let mut mesh = sphere(segments, rings);
                    if seams {
                        mesh.set_seams(meridian(segments, rings), true).unwrap();
                    }
                    let start = std::time::Instant::now();
                    let report = mesh
                        .unwrap(
                            &all(),
                            &UnwrapOptions {
                                method,
                                ..UnwrapOptions::default()
                            },
                        )
                        .unwrap();
                    best = best.min(start.elapsed().as_secs_f32());
                    iterations = report.charts[0].iterations;
                    assert_eq!(report.flipped(), 0);
                }
                eprintln!(
                    "{method:?}, {label}-triangle sphere, seam {seams}: {:.1} ms ({iterations} iterations)",
                    best * 1e3
                );
                if label == "10k" {
                    assert!(best < 1.0);
                }
            }
        }
    }
    let mut mesh = sphere(72, 70);
    let start = std::time::Instant::now();
    mesh.smart_uv_project(&all(), &SmartProjectOptions::default())
        .unwrap();
    eprintln!(
        "Smart UV Project, 10k-triangle sphere: {:.1} ms",
        start.elapsed().as_secs_f32() * 1e3
    );
}

// ---------------------------------------------------------------- islands and seams

#[test]
fn uv_islands_follow_matching_corner_uvs() {
    let cube = cube();
    assert_eq!(cube.uv_islands(&all(), 0).len(), 6);
    assert_eq!(
        cube.uv_islands(&BTreeSet::from([1, 3]), 0),
        vec![vec![1], vec![3]]
    );
    assert!(cube.uv_islands(&all(), 1).is_empty(), "missing map");
    // Out-of-range faces are ignored by queries.
    assert_eq!(cube.uv_islands(&BTreeSet::from([2, 99]), 0), vec![vec![2]]);
    // The plane primitive's UVs connect its single face.
    let plane = Mesh::primitive(Primitive::Plane);
    assert_eq!(plane.uv_islands(&all(), 0), vec![vec![0]]);
    // A grid with continuous UVs is one island (a cube projection large
    // enough that no face is shifted to another tile); splitting the UVs of
    // one face's corner separates nothing else.
    let mut mesh = grid(3, 2, 1.0, 1.0);
    mesh.cube_project(&all(), &one_tile_cube()).unwrap();
    assert_eq!(mesh.uv_islands(&all(), 0), vec![(0..6).collect::<Vec<_>>()]);
    // Moving the outer corner of face 5 keeps its shared edges intact.
    mesh.uv_map_mut("UVMap").unwrap().uvs[5][2] += Vec2::new(0.5, 0.0);
    assert_eq!(mesh.uv_islands(&all(), 0).len(), 1);
    // Moving its inner corner splits both edges it shares.
    mesh.uv_map_mut("UVMap").unwrap().uvs[5][0] += Vec2::new(0.5, 0.0);
    let islands = mesh.uv_islands(&all(), 0);
    assert_eq!(islands, vec![(0..5).collect::<Vec<_>>(), vec![5]]);
}

#[test]
fn seam_charts_split_at_seams_and_the_face_set_border() {
    let mut mesh = cube();
    assert_eq!(mesh.seam_charts(&all()), vec![(0..6).collect::<Vec<_>>()]);
    mesh.set_seams(cross_seams(), true).unwrap();
    assert_eq!(mesh.seam_charts(&all()).len(), 1);
    // Cutting the four edges around the +Z face isolates it.
    mesh.set_seams([[4, 5], [5, 6], [6, 7], [4, 7]], true)
        .unwrap();
    // Only the back-top edge (2-3) stays glued.
    let charts = mesh.seam_charts(&all());
    assert_eq!(charts, vec![vec![0, 3], vec![1], vec![2], vec![4], vec![5]]);
    // Only the requested faces take part.
    assert_eq!(
        mesh.seam_charts(&BTreeSet::from([0, 2])),
        vec![vec![0], vec![2]]
    );
}

#[test]
fn seams_from_islands_marks_island_boundaries() {
    let mut cube = cube();
    add_mask(&mut cube);
    let before = cube.clone();
    assert_eq!(cube.seams_from_islands().unwrap(), 12);
    assert_eq!(cube.attributes.seams.len(), 12);
    assert_eq!(cube.seams_from_islands().unwrap(), 0, "already marked");
    assert_eq!(cube.positions, before.positions);
    assert_eq!(cube.attributes.uv_maps, before.attributes.uv_maps);
    // The sphere primitive: the meridian at U = 0/1 plus every pole edge.
    let mut sphere = Mesh::primitive(Primitive::Sphere);
    assert_eq!(sphere.seams_from_islands().unwrap(), 32 + 32 + 14);
    // Unwrapping along those seams keeps one island per chart.
    sphere.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    let charts = sphere.seam_charts(&all()).len();
    assert_eq!(island_count(&sphere), charts);
    // Without a UV map there are no islands to read.
    let mut plain = grid(2, 2, 1.0, 1.0);
    let plain_before = plain.clone();
    assert!(plain.seams_from_islands().is_err());
    assert_eq!(plain, plain_before);
    // Seams from islands after an unwrap reproduce the cut layout.
    let mut cut = Mesh::primitive(Primitive::Cube);
    cut.attributes.uv_maps.clear();
    cut.attributes.active_uv_map = 0;
    cut.set_seams(cross_seams(), true).unwrap();
    cut.unwrap(&all(), &UnwrapOptions::default()).unwrap();
    let seams = cut.attributes.seams.clone();
    cut.attributes.seams.clear();
    assert_eq!(cut.seams_from_islands().unwrap(), seams.len());
    assert_eq!(cut.attributes.seams, seams);
}

// ---------------------------------------------------------------- packing

fn varied_islands() -> Mesh {
    let rects: Vec<(Vec2, Vec2, f32)> = (0..23)
        .map(|i| {
            let f = i as f32;
            (
                Vec2::new(f * 0.37 - 3.0, (f * 1.7).sin() * 2.0),
                Vec2::new(
                    0.2 + (f * 0.9).sin().abs() * 1.3,
                    0.1 + (f * 0.4).cos().abs(),
                ),
                f * 0.61,
            )
        })
        .collect();
    separate_quads(&rects)
}

#[test]
fn packing_keeps_islands_inside_the_unit_square_with_margin() {
    for rotate in [true, false] {
        for margin in [0.0, 0.01, 0.05] {
            let mut mesh = varied_islands();
            add_mask(&mut mesh);
            let before = mesh.clone();
            let islands = mesh.uv_islands(&all(), 0);
            assert_eq!(islands.len(), 23);
            let areas: Vec<f32> = (0..23)
                .map(|f| uv_area(&mesh.active_uv_map().unwrap().uvs[f]))
                .collect();
            mesh.pack_uv_islands(
                &all(),
                &PackOptions {
                    margin,
                    rotate,
                    scale: true,
                },
            )
            .unwrap();
            assert_map_aligned(&mesh);
            assert_geometry_unchanged(&before, &mesh);
            assert_eq!(mesh.uv_islands(&all(), 0), islands);
            assert_packed(&mesh, &islands, margin);
            assert_unflipped(&mesh, 0..23);
            // One common scale factor: relative areas are kept.
            let scale = uv_area(&mesh.active_uv_map().unwrap().uvs[0]) / areas[0];
            for (f, area) in areas.iter().enumerate() {
                let ratio = uv_area(&mesh.active_uv_map().unwrap().uvs[f]) / area;
                assert!(
                    (ratio / scale - 1.0).abs() < 1e-3,
                    "rotate {rotate}: {ratio} vs {scale}"
                );
            }
            // The packing uses the square reasonably well.
            let used: f32 = (0..23)
                .map(|f| uv_area(&mesh.active_uv_map().unwrap().uvs[f]))
                .sum();
            assert!(
                used > 0.2,
                "rotate {rotate} margin {margin}: only {used} used"
            );
        }
    }
}

#[test]
fn packing_moves_islands_rigidly() {
    // A grid with UVs linear in position: after packing, every UV is a
    // similarity transform of its position.
    let mut mesh = grid(4, 3, 0.5, 0.25);
    mesh.cube_project(&all(), &one_tile_cube()).unwrap();
    assert_eq!(island_count(&mesh), 1);
    mesh.pack_uv_islands(&all(), &PackOptions::default())
        .unwrap();
    let map = mesh.active_uv_map().unwrap();
    let corners: Vec<(Vec3, Vec2)> = mesh
        .faces
        .iter()
        .zip(&map.uvs)
        .flat_map(|(face, uvs)| {
            face.iter()
                .zip(uvs)
                .map(|(&v, &uv)| (mesh.positions[v as usize], uv))
        })
        .collect();
    let (p0, q0) = corners[0];
    let (p1, q1) = corners[1];
    let scale = q0.distance(q1) / p0.distance(p1);
    for &(p, q) in &corners {
        for &(r, s) in &corners {
            let expected = p.distance(r) * scale;
            assert!((q.distance(s) - expected).abs() < 1e-4, "not rigid");
        }
    }
    assert_inside_unit(&mesh, 0..mesh.faces.len());
}

#[test]
fn pack_without_scaling_keeps_island_size() {
    let mut mesh = varied_islands();
    let areas: Vec<f32> = (0..23)
        .map(|f| uv_area(&mesh.active_uv_map().unwrap().uvs[f]))
        .collect();
    mesh.pack_uv_islands(
        &all(),
        &PackOptions {
            margin: 0.02,
            rotate: true,
            scale: false,
        },
    )
    .unwrap();
    for (f, before) in areas.iter().enumerate() {
        let area = uv_area(&mesh.active_uv_map().unwrap().uvs[f]);
        assert!((area - before).abs() < 1e-4 * before.max(1.0));
    }
    // No overlaps, and the strip is one unit wide.
    let islands = mesh.uv_islands(&all(), 0);
    let boxes: Vec<(Vec2, Vec2)> = islands.iter().map(|i| uv_bounds(&mesh, i)).collect();
    for (i, a) in boxes.iter().enumerate() {
        assert!(a.0.x >= -1e-5 && a.0.y >= -1e-5);
        for b in &boxes[i + 1..] {
            let gap = (b.0 - a.1).max(a.0 - b.1).max_element();
            assert!(gap >= 0.02 - 1e-4);
        }
    }
}

#[test]
fn pack_only_moves_target_faces_and_fails_atomically() {
    let mut mesh = varied_islands();
    let before = mesh.clone();
    let targets = BTreeSet::from([0, 4, 9]);
    mesh.pack_uv_islands(&targets, &PackOptions::default())
        .unwrap();
    for f in 0..23 {
        let same = mesh.active_uv_map().unwrap().uvs[f] == before.active_uv_map().unwrap().uvs[f];
        assert_eq!(same, !targets.contains(&f), "face {f}");
    }
    assert_inside_unit(&mesh, targets.iter().copied());
    let snapshot = mesh.clone();
    for options in [
        PackOptions {
            margin: f32::NAN,
            ..PackOptions::default()
        },
        PackOptions {
            margin: -0.5,
            ..PackOptions::default()
        },
        PackOptions {
            margin: 0.99,
            ..PackOptions::default()
        },
    ] {
        assert!(
            mesh.pack_uv_islands(&all(), &options).is_err(),
            "{options:?}"
        );
        assert_eq!(mesh, snapshot);
    }
    assert!(
        mesh.pack_uv_islands(&BTreeSet::from([23]), &PackOptions::default())
            .is_err()
    );
    assert_eq!(mesh, snapshot);
}

#[test]
fn packing_many_islands_stays_bounded() {
    // 3000 islands exercise the shelf packer.
    let rects: Vec<(Vec2, Vec2, f32)> = (0..3000)
        .map(|i| {
            let f = i as f32;
            (
                Vec2::ZERO,
                Vec2::new(0.5 + (f * 0.3).sin().abs(), 0.2 + (f * 0.7).cos().abs()),
                f,
            )
        })
        .collect();
    let mut mesh = separate_quads(&rects);
    mesh.pack_uv_islands(
        &all(),
        &PackOptions {
            margin: 0.001,
            ..PackOptions::default()
        },
    )
    .unwrap();
    let islands = mesh.uv_islands(&all(), 0);
    assert_eq!(islands.len(), 3000);
    assert_inside_unit(&mesh, 0..3000);
    // Spot-check separation of neighbours in packing order.
    let boxes: Vec<(Vec2, Vec2)> = islands.iter().map(|i| uv_bounds(&mesh, i)).collect();
    for (i, a) in boxes.iter().enumerate().take(200) {
        for b in &boxes[i + 1..] {
            let gap = (b.0 - a.1).max(a.0 - b.1).max_element();
            assert!(gap >= 0.001 - 1e-5);
        }
    }
}

#[test]
fn average_island_scale_equalizes_texel_density() {
    let mut mesh = separate_quads(&[
        (Vec2::new(0.0, 0.0), Vec2::new(1.0, 1.0), 0.0),
        (Vec2::new(2.0, 0.0), Vec2::new(0.25, 0.25), 0.3),
        (Vec2::new(4.0, 0.0), Vec2::new(0.5, 0.125), 0.0),
    ]);
    let centers: Vec<Vec2> = (0..3)
        .map(|f| {
            let (low, high) = uv_bounds(&mesh, &[f]);
            (low + high) * 0.5
        })
        .collect();
    mesh.average_island_scale(&all()).unwrap();
    let areas: Vec<f32> = (0..3)
        .map(|f| uv_area(&mesh.active_uv_map().unwrap().uvs[f]))
        .collect();
    // Same 3D area, so the same UV area, equal to the mean density.
    let expected = (1.0 + 0.0625 + 0.0625) / 3.0;
    for (f, area) in areas.iter().enumerate() {
        assert!((area - expected).abs() < 1e-4, "face {f}: {area}");
        let (low, high) = uv_bounds(&mesh, &[f]);
        assert!(((low + high) * 0.5).distance(centers[f]) < 1e-4);
    }
    // Shapes are kept (uniform scale): the 4:1 rectangle stays 4:1.
    let uvs = &mesh.active_uv_map().unwrap().uvs[2];
    assert!((uvs[0].distance(uvs[1]) / uvs[1].distance(uvs[2]) - 4.0).abs() < 1e-3);
    assert!(mesh.average_island_scale(&BTreeSet::from([7])).is_err());
}

// ---------------------------------------------------------------- projections

#[test]
fn smart_project_cube_gives_six_islands_without_flips() {
    let mut mesh = cube();
    add_mask(&mut mesh);
    let before = mesh.clone();
    let report = mesh
        .smart_uv_project(&all(), &SmartProjectOptions::default())
        .unwrap();
    assert_map_aligned(&mesh);
    assert_geometry_unchanged(&before, &mesh);
    assert_eq!(report.charts.len(), 6);
    assert_eq!(report.flipped(), 0);
    assert!(
        report
            .charts
            .iter()
            .all(|c| c.solver == ChartSolver::Projection)
    );
    assert!(report.charts.iter().all(|c| c.angle_distortion_max < 1e-3));
    assert_unflipped(&mesh, 0..6);
    let islands: Vec<Vec<usize>> = report.charts.iter().map(|c| c.faces.clone()).collect();
    assert_eq!(islands, (0..6).map(|f| vec![f]).collect::<Vec<_>>());
    assert_packed(&mesh, &islands, 0.0);
    // With a margin, no two packed squares touch, so the UV islands match.
    mesh.smart_uv_project(
        &all(),
        &SmartProjectOptions {
            island_margin: 0.02,
            ..SmartProjectOptions::default()
        },
    )
    .unwrap();
    assert_eq!(island_count(&mesh), 6);
    assert_packed(&mesh, &islands, 0.02);
    // Equal squares (uniform texel density).
    let areas: Vec<f32> = (0..6)
        .map(|f| uv_area(&mesh.active_uv_map().unwrap().uvs[f]))
        .collect();
    assert!(areas.iter().all(|a| (a - areas[0]).abs() < 1e-4));
}

#[test]
fn smart_project_curved_meshes_without_flips() {
    for (mut mesh, limit) in [
        (sphere(32, 16), 66.0f32),
        (torus(24, 12), 45.0),
        (Mesh::primitive(Primitive::Cylinder), 30.0),
    ] {
        let report = mesh
            .smart_uv_project(
                &all(),
                &SmartProjectOptions {
                    angle_limit: limit.to_radians(),
                    island_margin: 0.01,
                    area_weight: 0.5,
                    ..SmartProjectOptions::default()
                },
            )
            .unwrap();
        assert_map_aligned(&mesh);
        assert_eq!(report.flipped(), 0);
        assert_unflipped(&mesh, 0..mesh.faces.len());
        let islands = mesh.uv_islands(&all(), 0);
        assert_eq!(islands.len(), report.charts.len());
        assert_packed(&mesh, &islands, 0.01);
        // Every face lies within the angle limit of its projection, so the
        // projected angles are bounded.
        assert!(report.charts.iter().all(|c| c.angle_distortion_max < 1.6));
    }
}

#[test]
fn smart_project_scale_to_bounds_and_failures() {
    let mut mesh = grid(4, 2, 1.0, 1.0);
    mesh.smart_uv_project(
        &all(),
        &SmartProjectOptions {
            scale_to_bounds: true,
            ..SmartProjectOptions::default()
        },
    )
    .unwrap();
    let faces: Vec<usize> = (0..mesh.faces.len()).collect();
    let (low, high) = uv_bounds(&mesh, &faces);
    assert!(low.abs().max_element() < 1e-5 && (high - Vec2::ONE).abs().max_element() < 1e-5);
    let before = mesh.clone();
    for options in [
        SmartProjectOptions {
            angle_limit: 0.0,
            ..SmartProjectOptions::default()
        },
        SmartProjectOptions {
            angle_limit: 1.6,
            ..SmartProjectOptions::default()
        },
        SmartProjectOptions {
            area_weight: 2.0,
            ..SmartProjectOptions::default()
        },
        SmartProjectOptions {
            island_margin: f32::NAN,
            ..SmartProjectOptions::default()
        },
    ] {
        assert!(mesh.smart_uv_project(&all(), &options).is_err());
        assert_eq!(mesh, before);
    }
    assert!(
        mesh.smart_uv_project(&BTreeSet::from([8]), &SmartProjectOptions::default())
            .is_err()
    );
    assert_eq!(mesh, before);
}

#[test]
fn cube_project_maps_each_cube_side_to_the_unit_square() {
    let mut mesh = cube();
    mesh.attributes.uv_maps.clear();
    add_mask(&mut mesh);
    let before = mesh.clone();
    mesh.cube_project(&all(), &CubeProjectOptions::default())
        .unwrap();
    assert_map_aligned(&mesh);
    assert_geometry_unchanged(&before, &mesh);
    assert_unflipped(&mesh, 0..6);
    for uvs in &mesh.active_uv_map().unwrap().uvs {
        assert!((uv_area(uvs) - 1.0).abs() < 1e-5);
        assert!(
            uvs.iter()
                .all(|uv| uv.cmpge(Vec2::ZERO).all() && uv.cmple(Vec2::ONE).all())
        );
    }
    // A bigger cube size shrinks faces; aspect correction squeezes U.
    mesh.cube_project(
        &all(),
        &CubeProjectOptions {
            cube_size: 4.0,
            aspect_ratio: 2.0,
            ..CubeProjectOptions::default()
        },
    )
    .unwrap();
    let uvs = &mesh.active_uv_map().unwrap().uvs[1];
    let (low, high) = uvs.iter().fold((Vec2::MAX, Vec2::MIN), |(l, h), uv| {
        (l.min(*uv), h.max(*uv))
    });
    assert!(((high - low) - Vec2::new(0.25, 0.5)).abs().max_element() < 1e-5);
    // Only targets change; bad sizes fail atomically.
    let snapshot = mesh.clone();
    mesh.cube_project(&BTreeSet::from([2]), &CubeProjectOptions::default())
        .unwrap();
    for f in [0, 1, 3, 4, 5] {
        assert_eq!(
            mesh.active_uv_map().unwrap().uvs[f],
            snapshot.active_uv_map().unwrap().uvs[f]
        );
    }
    let snapshot = mesh.clone();
    assert!(
        mesh.cube_project(
            &all(),
            &CubeProjectOptions {
                cube_size: 0.0,
                ..CubeProjectOptions::default()
            }
        )
        .is_err()
    );
    assert_eq!(mesh, snapshot);
}

#[test]
fn sphere_and_cylinder_projections_keep_faces_whole_across_the_seam() {
    let mut mesh = sphere(32, 16);
    mesh.sphere_project(&all(), &WrapProjectOptions::default())
        .unwrap();
    assert_map_aligned(&mesh);
    assert_unflipped(&mesh, 0..mesh.faces.len());
    let map = mesh.active_uv_map().unwrap();
    for (face, uvs) in map.uvs.iter().enumerate() {
        let (low, high) = uvs.iter().fold((Vec2::MAX, Vec2::MIN), |(l, h), uv| {
            (l.min(*uv), h.max(*uv))
        });
        assert!(high.x - low.x < 0.1, "face {face} wraps: {uvs:?}");
        assert!(low.y >= -1e-5 && high.y <= 1.0 + 1e-5);
        let mean = uvs.iter().map(|uv| uv.x).sum::<f32>() / uvs.len() as f32;
        assert!((0.0..1.0).contains(&mean));
    }
    // Poles sit at V = 1 (top) and V = 0 (bottom), between their neighbours.
    let top = map.uvs[0][0];
    assert!((top.y - 1.0).abs() < 1e-5);
    assert!(
        top.x > map.uvs[0][1].x.min(map.uvs[0][2].x)
            && top.x < map.uvs[0][1].x.max(map.uvs[0][2].x)
    );
    // Equal-angle segments get equal U widths on the equator.
    let equator = &map.uvs[1 + 7];
    let width = (equator[0].x - equator[1].x).abs();
    assert!((width - 1.0 / 32.0).abs() < 1e-4, "{width}");

    let mut cylinder = Mesh::primitive(Primitive::Cylinder);
    let side: BTreeSet<usize> = (0..32).collect();
    cylinder
        .cylinder_project(&side, &WrapProjectOptions::default())
        .unwrap();
    assert_map_aligned(&cylinder);
    assert_unflipped(&cylinder, 0..32);
    let map = cylinder.active_uv_map().unwrap();
    for uvs in &map.uvs[..32] {
        let (low, high) = uvs.iter().fold((Vec2::MAX, Vec2::MIN), |(l, h), uv| {
            (l.min(*uv), h.max(*uv))
        });
        assert!(
            ((high - low) - Vec2::new(1.0 / 32.0, 1.0))
                .abs()
                .max_element()
                < 1e-4
        );
    }
    // Radius scales V; another axis and bounds options work.
    cylinder
        .cylinder_project(
            &side,
            &WrapProjectOptions {
                radius: 2.0,
                ..WrapProjectOptions::default()
            },
        )
        .unwrap();
    let uvs = &cylinder.active_uv_map().unwrap().uvs[0];
    assert!((uvs[1].y - uvs[0].y - 0.5).abs() < 1e-5);
    cylinder
        .sphere_project(
            &all(),
            &WrapProjectOptions {
                axis: ProjectionAxis::Z,
                scale_to_bounds: true,
                ..WrapProjectOptions::default()
            },
        )
        .unwrap();
    let faces: Vec<usize> = (0..cylinder.faces.len()).collect();
    let (low, high) = uv_bounds(&cylinder, &faces);
    assert!(low.abs().max_element() < 1e-5 && (high - Vec2::ONE).abs().max_element() < 1e-5);
    cylinder
        .cylinder_project(
            &all(),
            &WrapProjectOptions {
                axis: ProjectionAxis::X,
                clip_to_bounds: true,
                ..WrapProjectOptions::default()
            },
        )
        .unwrap();
    assert_inside_unit(&cylinder, 0..cylinder.faces.len());
    let snapshot = cylinder.clone();
    assert!(
        cylinder
            .cylinder_project(
                &all(),
                &WrapProjectOptions {
                    radius: -1.0,
                    ..WrapProjectOptions::default()
                }
            )
            .is_err()
    );
    assert!(
        cylinder
            .sphere_project(&BTreeSet::from([99]), &WrapProjectOptions::default())
            .is_err()
    );
    assert_eq!(cylinder, snapshot);
}
