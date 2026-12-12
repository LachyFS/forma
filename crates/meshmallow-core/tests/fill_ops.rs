//! Grid fill, make face and fill holes: topology, winding, positions,
//! attributes, options and atomic failure.
use meshmallow_core::{
    FillHolesOptions, GridFillOptions, Mat4, Mesh, MeshElement, MeshSelection, Primitive,
    SelectNonManifoldOptions, Vec2, Vec3,
};
use std::collections::{BTreeMap, BTreeSet};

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

fn assert_consistent(mesh: &Mesh) {
    mesh.validate().unwrap();
    for (edge, uses) in edge_uses(mesh) {
        assert!(uses.len() <= 2, "non-manifold edge {edge:?}");
        if uses.len() == 2 {
            assert_eq!(uses[0], [uses[1][1], uses[1][0]], "winding at {edge:?}");
        }
    }
}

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

fn boundary(mesh: &Mesh) -> MeshSelection {
    let options = SelectNonManifoldOptions::default();
    mesh.select_non_manifold(&options).unwrap()
}

fn delete_faces(mesh: &mut Mesh, faces: &[usize]) {
    mesh.delete_elements(&faces.iter().map(|&f| MeshElement::Face(f)).collect())
        .unwrap();
}

/// A 4 x 4 grid without its centre 2 x 2 faces; vertex 12 is left unused.
fn holed_grid() -> (Mesh, MeshSelection) {
    let mut mesh = grid(4, 4);
    delete_faces(&mut mesh, &[5, 6, 9, 10]);
    let hole = MeshSelection::from_edges([
        [6, 7],
        [7, 8],
        [8, 13],
        [13, 18],
        [17, 18],
        [16, 17],
        [11, 16],
        [6, 11],
    ]);
    (mesh, hole)
}

#[test]
fn grid_fill_restores_a_flat_grid_exactly() {
    let (mut mesh, hole) = holed_grid();
    let filled = mesh.grid_fill(&hole, &GridFillOptions::default()).unwrap();
    assert_eq!(filled.faces, (12..16).collect());
    assert_eq!(mesh.faces.len(), 16);
    assert_eq!(mesh.positions.len(), 26);
    // The one interior vertex lands where the removed centre vertex was.
    assert!(mesh.positions[25].distance(Vec3::new(2.0, 0.0, -2.0)) < 1e-6);
    assert_consistent(&mesh);
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);
    assert_eq!(boundary(&mesh).edges.len(), 16);
    for &f in &filled.faces {
        assert!(mesh.face_normal(f).y > 0.999);
    }
}

#[test]
fn grid_fill_span_and_offset() {
    // A 4 x 2 hole in a 6 x 4 grid: 12 boundary edges.
    let mut base = grid(6, 4);
    delete_faces(&mut base, &[7, 8, 9, 10, 13, 14, 15, 16]);
    let hole = MeshSelection::from_edges([
        [8, 9],
        [9, 10],
        [10, 11],
        [11, 12],
        [12, 19],
        [19, 26],
        [25, 26],
        [24, 25],
        [23, 24],
        [22, 23],
        [15, 22],
        [8, 15],
    ]);
    // Automatic span finds the rectangle's corners.
    let mut mesh = base.clone();
    let filled = mesh.grid_fill(&hole, &GridFillOptions::default()).unwrap();
    assert_eq!(filled.faces.len(), 8);
    assert_eq!(mesh.positions.len(), 35 + 3);
    for v in 35..38 {
        let p = mesh.positions[v];
        assert!((p.z + 2.0).abs() < 1e-6 && (p.x - p.x.round()).abs() < 1e-6);
    }
    assert_consistent(&mesh);
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);
    // Every span and offset either fills validly or fails atomically; the
    // four that start at a rectangle corner with the right span reproduce
    // the grid exactly, whichever way the loop runs.
    let mut exact = 0;
    for span in 1..=5u32 {
        for offset in 0..12 {
            let mut mesh = base.clone();
            let options = GridFillOptions { span, offset };
            match mesh.grid_fill(&hole, &options) {
                Ok(filled) => {
                    let (a, b) = (span as usize, 6 - span as usize);
                    assert_eq!(filled.faces.len(), a * b);
                    assert_eq!(mesh.positions.len(), 35 + (a - 1) * (b - 1));
                    assert_consistent(&mesh);
                    assert_linear_uvs(&mesh);
                    assert_linear_weights(&mesh);
                    let on_grid = mesh.positions[35..]
                        .iter()
                        .all(|p| (p.z + 2.0).abs() < 1e-5 && (p.x - p.x.round()).abs() < 1e-5);
                    if mesh.positions.len() == 38 && on_grid {
                        exact += 1;
                    }
                    // A negative offset counts back from the same corner.
                    let mut again = base.clone();
                    let back = GridFillOptions {
                        span,
                        offset: offset - 12,
                    };
                    again.grid_fill(&hole, &back).unwrap();
                    assert_eq!(again, mesh);
                }
                Err(_) => assert_eq!(mesh, base),
            }
        }
    }
    assert!(exact >= 4, "exact fills: {exact}");
    // Span must leave at least one edge on each side.
    for span in [6, 7, 100] {
        let mut mesh = base.clone();
        let options = GridFillOptions { span, offset: 0 };
        assert!(mesh.grid_fill(&hole, &options).is_err());
        assert_eq!(mesh, base);
    }
}

#[test]
fn grid_fill_closes_a_sphere() {
    let mut sphere = Mesh::primitive(Primitive::Sphere);
    sphere
        .delete_elements(&[MeshElement::Vertex(0)].into_iter().collect())
        .unwrap();
    // The first ring (now vertices 0..32) outlines the hole.
    let hole = MeshSelection::from_edges((0..32u32).map(|s| [s, (s + 1) % 32]));
    let filled = sphere
        .grid_fill(&hole, &GridFillOptions::default())
        .unwrap();
    assert_eq!(filled.faces.len(), 64);
    assert_eq!(sphere.positions.len(), 481 + 49);
    assert_closed(&sphere);
    assert!(volume(&sphere) > 3.5);
    let map = sphere.active_uv_map().unwrap();
    assert!(map.uvs.iter().flatten().all(|uv| uv.is_finite()));
}

#[test]
fn grid_fill_rejects_bad_loops_without_changing_the_mesh() {
    let (base, hole) = holed_grid();
    let cases: Vec<(Mesh, MeshSelection)> = vec![
        // Open chain.
        (
            base.clone(),
            MeshSelection::from_edges([[6, 7], [7, 8], [8, 13]]),
        ),
        // Interior edges.
        (
            grid(4, 4),
            MeshSelection::from_edges([[6, 7], [7, 12], [12, 11], [11, 6]]),
        ),
        // Nothing selected.
        (base.clone(), MeshSelection::new()),
        // Two loops.
        (
            base.clone(),
            MeshSelection::from_edges(hole.edges.iter().copied().chain([
                [0, 1],
                [1, 2],
                [2, 3],
                [3, 4],
            ])),
        ),
        // Missing edge.
        (base.clone(), MeshSelection::from_edges([[0, 24]])),
    ];
    for (original, selection) in cases {
        let mut mesh = original.clone();
        assert!(
            mesh.grid_fill(&selection, &GridFillOptions::default())
                .is_err()
        );
        assert_eq!(mesh, original);
    }
    // An odd loop: the open base of a three-sided cone.
    let mut cone = Mesh::new(
        vec![
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(-0.5, 0.0, 0.87),
            Vec3::new(-0.5, 0.0, -0.87),
            Vec3::new(0.0, 1.0, 0.0),
        ],
        vec![vec![0, 3, 1], vec![1, 3, 2], vec![2, 3, 0]],
    );
    let before = cone.clone();
    let triangle = MeshSelection::from_edges([[0, 1], [1, 2], [2, 0]]);
    assert!(
        cone.grid_fill(&triangle, &GridFillOptions::default())
            .is_err()
    );
    assert_eq!(cone, before);
}

#[test]
fn make_face_closes_a_hole_with_matching_winding() {
    let mut cube = Mesh::primitive(Primitive::Cube);
    delete_faces(&mut cube, &[3]);
    let rim = boundary(&cube);
    assert_eq!(rim.edges.len(), 4);
    let mut filled = cube.clone();
    let face = filled
        .make_face(&MeshSelection::from_edges(rim.edges.clone()))
        .unwrap();
    assert_eq!(face.faces, [5].into_iter().collect());
    assert_closed(&filled);
    assert!((volume(&filled) - 8.0).abs() < 1e-5);
    // Corners copy the neighbouring sides' corner UVs.
    let map = filled.active_uv_map().unwrap();
    for (k, &v) in filled.faces[5].iter().enumerate() {
        let uv = map.uvs[5][k];
        assert!((0..5).any(|f| {
            filled.faces[f]
                .iter()
                .position(|&u| u == v)
                .is_some_and(|j| map.uvs[f][j] == uv)
        }));
    }
    // Three of the four rim edges: the open chain is closed by a new edge.
    let mut chain = cube.clone();
    let three: Vec<[u32; 2]> = rim.edges.iter().copied().take(3).collect();
    chain.make_face(&MeshSelection::from_edges(three)).unwrap();
    assert_closed(&chain);
    // The rim's vertices alone (no edges) also work.
    let mut by_vertices = cube.clone();
    by_vertices
        .make_face(&MeshSelection::from_vertices(rim.vertices.clone()))
        .unwrap();
    assert_closed(&by_vertices);
}

#[test]
fn make_face_between_two_separate_edges_and_loose_vertices() {
    // Two unit quads with a gap: the facing edges 1-3 and 4-6.
    let mut mesh = grid(1, 1);
    mesh.append(
        &grid(1, 1),
        Mat4::from_translation(Vec3::new(2.0, 0.0, 0.0)),
    )
    .unwrap();
    add_linear_attributes(&mut mesh);
    let face = mesh
        .make_face(&MeshSelection::from_edges([[1, 3], [4, 6]]))
        .unwrap();
    assert_eq!(face.faces, [2].into_iter().collect());
    assert_eq!(mesh.faces[2].len(), 4);
    assert!(mesh.face_normal(2).y > 0.999);
    assert_consistent(&mesh);
    assert_linear_uvs(&mesh);

    // Four loose vertices far from the mesh: one quad facing away from it.
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let first = mesh.positions.len() as u32;
    mesh.positions.extend([
        Vec3::new(-1.0, 5.0, -1.0),
        Vec3::new(1.0, 5.0, 1.0),
        Vec3::new(1.0, 5.0, -1.0),
        Vec3::new(-1.0, 5.0, 1.0),
    ]);
    let face = mesh
        .make_face(&MeshSelection::from_vertices(first..first + 4))
        .unwrap();
    let f = *face.faces.first().unwrap();
    assert_eq!(mesh.faces[f].len(), 4);
    assert!(mesh.face_normal(f).y > 0.999);
    mesh.validate().unwrap();
    // Three loose vertices: a triangle.
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.positions.extend([
        Vec3::new(0.0, 0.0, 5.0),
        Vec3::new(1.0, 0.0, 5.0),
        Vec3::new(0.0, 1.0, 5.0),
    ]);
    let face = mesh
        .make_face(&MeshSelection::from_vertices([8, 9, 10]))
        .unwrap();
    let f = *face.faces.first().unwrap();
    assert_eq!(mesh.faces[f].len(), 3);
    assert!(mesh.face_normal(f).z > 0.999);
}

#[test]
fn make_face_rejects_bad_selections_without_changing_the_mesh() {
    let mut base = grid(2, 2);
    base.positions.extend([
        Vec3::new(0.0, 3.0, 0.0),
        Vec3::new(1.0, 3.0, 0.0),
        Vec3::new(2.0, 3.0, 0.0),
    ]);
    add_linear_attributes(&mut base);
    let cases = [
        // An existing face.
        MeshSelection::from_edges([[0, 1], [1, 4], [4, 3], [3, 0]]),
        // Collinear loose vertices.
        MeshSelection::from_vertices([9, 10, 11]),
        // Branching edges.
        MeshSelection::from_edges([[0, 1], [1, 2], [1, 4]]),
        // Too few vertices.
        MeshSelection::from_edges([[0, 1]]),
        MeshSelection::new(),
        // Five loose vertices.
        MeshSelection::from_vertices([0, 2, 6, 8, 9]),
        // A closed loop plus another chain.
        MeshSelection::from_edges([[0, 1], [1, 4], [4, 3], [3, 0], [7, 8]]),
        // Missing vertex.
        MeshSelection::from_vertices([0, 1, 99]),
    ];
    for selection in cases {
        let mut mesh = base.clone();
        assert!(mesh.make_face(&selection).is_err(), "{selection:?}");
        assert_eq!(mesh, base);
    }
}

#[test]
fn fill_holes_closes_open_shells() {
    // Cube without its top: one quad.
    let mut cube = Mesh::primitive(Primitive::Cube);
    delete_faces(&mut cube, &[3]);
    let filled = cube
        .fill_holes(&boundary(&cube), &FillHolesOptions::default())
        .unwrap();
    assert_eq!(filled.faces.len(), 1);
    assert_closed(&cube);
    assert!((volume(&cube) - 8.0).abs() < 1e-5);

    // Cylinder without caps: two 32-gons, or 60 triangles.
    let mut tube = Mesh::primitive(Primitive::Cylinder);
    delete_faces(&mut tube, &[32, 33]);
    let reference = Mesh::primitive(Primitive::Cylinder);
    let mut ngons = tube.clone();
    let filled = ngons
        .fill_holes(&ngons.select_all(), &FillHolesOptions::default())
        .unwrap();
    assert_eq!(filled.faces.len(), 2);
    assert!(filled.faces.iter().all(|&f| ngons.faces[f].len() == 32));
    assert_closed(&ngons);
    assert!((volume(&ngons) - volume(&reference)).abs() < 1e-4);
    let mut triangles = tube.clone();
    let options = FillHolesOptions {
        triangulate: true,
        ..FillHolesOptions::default()
    };
    let filled = triangles
        .fill_holes(&triangles.select_all(), &options)
        .unwrap();
    assert_eq!(filled.faces.len(), 60);
    assert!(filled.faces.iter().all(|&f| triangles.faces[f].len() == 3));
    assert_closed(&triangles);
    assert!((volume(&triangles) - volume(&reference)).abs() < 1e-4);
    assert!(
        triangles
            .active_uv_map()
            .unwrap()
            .uvs
            .iter()
            .flatten()
            .all(|uv| uv.is_finite())
    );

    // Sides limits which holes are filled.
    let mut limited = tube.clone();
    let options = FillHolesOptions {
        sides: 4,
        ..FillHolesOptions::default()
    };
    assert!(limited.fill_holes(&limited.select_all(), &options).is_err());
    assert_eq!(limited, tube);
    let options = FillHolesOptions {
        sides: 32,
        ..FillHolesOptions::default()
    };
    assert_eq!(
        limited
            .fill_holes(&limited.select_all(), &options)
            .unwrap()
            .faces
            .len(),
        2
    );
}

#[test]
fn fill_holes_keeps_concave_outlines_and_linear_uvs() {
    // An L-shaped hole in a 4 x 4 grid.
    let mut mesh = grid(4, 4);
    delete_faces(&mut mesh, &[5, 9, 10]);
    let options = FillHolesOptions::default();
    let selection = MeshSelection::from_vertices(boundary(&mesh).vertices.clone());
    let filled = mesh.fill_holes(&selection, &options).unwrap();
    // Only the L hole is a hole: the outer border is filled too, so pick it out.
    assert_eq!(filled.faces.len(), 2);
    let ell = filled
        .faces
        .iter()
        .copied()
        .find(|&f| mesh.faces[f].len() == 8)
        .expect("L-shaped polygon");
    assert!(mesh.face_normal(ell).y > 0.999);
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);

    // Selecting only the L's edges fills just the L.
    let mut mesh = grid(4, 4);
    delete_faces(&mut mesh, &[5, 9, 10]);
    let ell_edges = MeshSelection::from_edges([
        [6, 7],
        [7, 12],
        [12, 13],
        [13, 18],
        [17, 18],
        [16, 17],
        [11, 16],
        [6, 11],
    ]);
    let filled = mesh.fill_holes(&ell_edges, &options).unwrap();
    assert_eq!(filled.faces.len(), 1);
    assert_consistent(&mesh);
    assert_linear_uvs(&mesh);
    assert_eq!(boundary(&mesh).edges.len(), 16);
    // Triangulated, the L gives six triangles with the same winding.
    let mut mesh = grid(4, 4);
    delete_faces(&mut mesh, &[5, 9, 10]);
    let options = FillHolesOptions {
        triangulate: true,
        ..FillHolesOptions::default()
    };
    let filled = mesh.fill_holes(&ell_edges, &options).unwrap();
    assert_eq!(filled.faces.len(), 6);
    assert_consistent(&mesh);
    assert_linear_uvs(&mesh);
    for &f in &filled.faces {
        assert!(mesh.face_normal(f).y > 0.999);
    }
}

#[test]
fn fill_holes_rejects_partial_selections_without_changing_the_mesh() {
    let (base, hole) = holed_grid();
    for selection in [
        MeshSelection::from_edges(hole.edges.iter().copied().take(5)),
        MeshSelection::new(),
        MeshSelection::from_faces([0]),
        MeshSelection::from_edges([[0, 99]]),
    ] {
        let mut mesh = base.clone();
        assert!(
            mesh.fill_holes(&selection, &FillHolesOptions::default())
                .is_err(),
            "{selection:?}"
        );
        assert_eq!(mesh, base);
    }
    // A closed mesh has no holes.
    let mut cube = Mesh::primitive(Primitive::Cube);
    let before = cube.clone();
    assert!(
        cube.fill_holes(&cube.select_all(), &FillHolesOptions::default())
            .is_err()
    );
    assert_eq!(cube, before);
    let used: BTreeSet<u32> = base.faces.iter().flatten().copied().collect();
    assert!(!used.contains(&12));
}

#[test]
fn fill_options_round_trip_through_serde() {
    let grid = GridFillOptions {
        span: 3,
        offset: -2,
    };
    let text = serde_json::to_string(&grid).unwrap();
    assert_eq!(
        serde_json::from_str::<GridFillOptions>(&text).unwrap(),
        grid
    );
    assert_eq!(
        serde_json::from_str::<GridFillOptions>("{}").unwrap(),
        GridFillOptions::default()
    );
    let fill = FillHolesOptions {
        sides: 6,
        triangulate: true,
    };
    let text = serde_json::to_string(&fill).unwrap();
    assert_eq!(
        serde_json::from_str::<FillHolesOptions>(&text).unwrap(),
        fill
    );
    assert_eq!(
        serde_json::from_str::<FillHolesOptions>("{}").unwrap(),
        FillHolesOptions::default()
    );
}

#[test]
fn make_face_from_an_edge_and_a_vertex() {
    let mut mesh = grid(1, 1);
    mesh.positions.push(Vec3::new(0.5, 0.0, 1.0));
    add_linear_attributes(&mut mesh);
    let mut selection = MeshSelection::from_edges([[0, 1]]);
    selection.vertices.insert(4);
    let face = mesh.make_face(&selection).unwrap();
    let f = *face.faces.first().unwrap();
    assert_eq!(mesh.faces[f].len(), 3);
    assert!(mesh.face_normal(f).y > 0.999);
    assert_consistent(&mesh);
    assert_linear_weights(&mesh);
}

#[test]
fn fill_holes_closes_a_sphere_open_at_both_poles() {
    let mut sphere = Mesh::primitive(Primitive::Sphere);
    let south = sphere.positions.len() as u32 - 1;
    sphere
        .delete_elements(
            &[MeshElement::Vertex(0), MeshElement::Vertex(south)]
                .into_iter()
                .collect(),
        )
        .unwrap();
    let rims = boundary(&sphere);
    assert_eq!(rims.edges.len(), 64);
    let filled = sphere
        .fill_holes(&rims, &FillHolesOptions::default())
        .unwrap();
    assert_eq!(filled.faces.len(), 2);
    assert_closed(&sphere);
    assert!(volume(&sphere) > 3.5);
}
