//! Extrude variants (region along normals, individual faces, edges,
//! vertices) and Inset Faces with options.
use std::collections::{BTreeMap, BTreeSet};
use supersolid_core::{
    ExtrudeAlongNormalsOptions, InsetOptions, Mesh, MeshSelection, Primitive, Vec2, Vec3,
};

/// An `nx` x `nz` grid of unit quads on XZ facing +Y, with a UV map that is
/// a linear function of position (u = x, v = -z) and a weight layer
/// `mask = 0.5 * x`, so any correct interpolation reproduces both exactly.
fn grid(nx: u32, nz: u32) -> Mesh {
    let mut positions = Vec::new();
    for z in 0..=nz {
        for x in 0..=nx {
            positions.push(Vec3::new(x as f32, 0.0, -(z as f32)));
        }
    }
    let row = nx + 1;
    let mut faces = Vec::new();
    for z in 0..nz {
        for x in 0..nx {
            let i = z * row + x;
            faces.push(vec![i, i + 1, i + row + 1, i + row]);
        }
    }
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    let uvs = linear_uvs(&mesh);
    mesh.uv_map_mut("UVMap").unwrap().uvs = uvs;
    mesh.add_weight_layer("mask", 0.0).unwrap();
    let weights = mesh.positions.iter().map(|p| p.x * 0.5).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
    mesh.validate().unwrap();
    mesh
}

fn linear_uvs(mesh: &Mesh) -> Vec<Vec<Vec2>> {
    mesh.faces
        .iter()
        .map(|f| {
            f.iter()
                .map(|&v| {
                    let p = mesh.positions[v as usize];
                    Vec2::new(p.x, -p.z)
                })
                .collect()
        })
        .collect()
}

fn assert_linear_uvs(mesh: &Mesh) {
    let map = mesh.uv_map("UVMap").expect("UV map kept");
    assert_eq!(map.uvs.len(), mesh.faces.len());
    let expected = linear_uvs(mesh);
    for (face, (got, want)) in map.uvs.iter().zip(&expected).enumerate() {
        assert_eq!(got.len(), want.len());
        for (k, (g, w)) in got.iter().zip(want).enumerate() {
            assert!(
                g.distance(*w) < 1e-4,
                "face {face} corner {k}: {g:?} != {w:?}"
            );
        }
    }
}

fn assert_finite_uvs(mesh: &Mesh) {
    for map in &mesh.attributes.uv_maps {
        assert_eq!(map.uvs.len(), mesh.faces.len());
        for (uvs, face) in map.uvs.iter().zip(&mesh.faces) {
            assert_eq!(uvs.len(), face.len());
            assert!(uvs.iter().all(|uv| uv.is_finite()));
        }
    }
}

/// Directed edge uses: each (a, b) of every face.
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

/// No directed edge is used twice (consistent winding).
fn assert_consistent(mesh: &Mesh) {
    for (edge, count) in directed_uses(mesh) {
        assert_eq!(count, 1, "directed edge {edge:?} used {count} times");
    }
}

/// Every edge is used exactly once in each direction.
fn assert_closed_manifold(mesh: &Mesh) {
    let uses = directed_uses(mesh);
    for (&(a, b), &count) in &uses {
        assert_eq!(count, 1, "directed edge {a}-{b} used {count} times");
        assert!(uses.contains_key(&(b, a)), "edge {a}-{b} is open");
    }
}

fn faces(list: &[usize]) -> BTreeSet<usize> {
    list.iter().copied().collect()
}

fn weight(mesh: &Mesh, vertex: u32) -> f32 {
    mesh.weight_layer("mask").unwrap().weights[vertex as usize]
}

/// The cube's top face (+Y) and front face (+Z).
const TOP: usize = 3;
const FRONT: usize = 1;

#[test]
fn region_along_normals_extrudes_a_cube_face_into_a_closed_solid() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let before = mesh.clone();
    let selection = mesh
        .extrude_region_along_normals(&faces(&[TOP]), 1.0, &Default::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 12);
    assert_eq!(mesh.faces.len(), 10);
    assert_eq!(selection.faces, faces(&[TOP]));
    assert_eq!(selection.edges.len(), 4);
    assert_eq!(selection.vertices.len(), 4);
    for &v in &mesh.faces[TOP] {
        assert!((mesh.positions[v as usize].y - 2.0).abs() < 1e-6);
    }
    // The cap keeps its corner UVs.
    assert_eq!(
        mesh.active_uv_map().unwrap().uvs[TOP],
        before.active_uv_map().unwrap().uvs[TOP]
    );
    // Untouched faces keep their geometry and UVs.
    for face in [0, 1, 2, 4, 5] {
        assert_eq!(mesh.faces[face], before.faces[face]);
    }
}

#[test]
fn region_along_normals_even_thickness_keeps_faces_parallel() {
    for even in [false, true] {
        let mut mesh = Mesh::primitive(Primitive::Cube);
        let options = ExtrudeAlongNormalsOptions {
            even_thickness: even,
            ..Default::default()
        };
        mesh.extrude_region_along_normals(&faces(&[TOP, FRONT]), 0.5, &options)
            .unwrap();
        mesh.validate().unwrap();
        assert_closed_manifold(&mesh);
        // Two adjacent faces share two cap vertices: 8 + 6 vertices.
        assert_eq!(mesh.positions.len(), 14);
        let top: Vec<f32> = mesh.faces[TOP]
            .iter()
            .map(|&v| mesh.positions[v as usize].y)
            .collect();
        let front: Vec<f32> = mesh.faces[FRONT]
            .iter()
            .map(|&v| mesh.positions[v as usize].z)
            .collect();
        if even {
            // Both caps stay planar at exactly the extrusion distance.
            assert!(top.iter().all(|y| (y - 1.5).abs() < 1e-5), "{top:?}");
            assert!(front.iter().all(|z| (z - 1.5).abs() < 1e-5), "{front:?}");
        } else {
            // Shared vertices move along the 45 degree normal by 0.5 only.
            let shared = 1.0 + 0.5 / 2f32.sqrt();
            assert!(top.iter().any(|y| (y - shared).abs() < 1e-5), "{top:?}");
            assert!(top.iter().any(|y| (y - 1.5).abs() < 1e-5), "{top:?}");
        }
    }
}

#[test]
fn region_along_normals_moves_interior_vertices_and_keeps_attributes() {
    let base = grid(2, 2);
    let mut mesh = base.clone();
    let selection = mesh
        .extrude_region_along_normals(&faces(&[0, 1, 2, 3]), 0.25, &Default::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    // The centre vertex moves in place; the 8 rim vertices are duplicated.
    assert_eq!(mesh.positions.len(), 17);
    assert_eq!(mesh.faces.len(), 4 + 8);
    assert_eq!(selection.faces, faces(&[0, 1, 2, 3]));
    assert_eq!(selection.vertices.len(), 9);
    assert!((mesh.positions[4].y - 0.25).abs() < 1e-6);
    let map = mesh.uv_map("UVMap").unwrap();
    for face in 0..4 {
        assert_eq!(map.uvs[face], base.uv_map("UVMap").unwrap().uvs[face]);
        for (k, &v) in mesh.faces[face].iter().enumerate() {
            let source = base.faces[face][k];
            assert!((mesh.positions[v as usize].y - 0.25).abs() < 1e-6);
            assert_eq!(weight(&mesh, v), weight(&base, source));
        }
    }
    assert_finite_uvs(&mesh);
}

#[test]
fn region_along_normals_keep_original_closes_a_lone_quad_and_supports_inward() {
    let mut mesh = Mesh::primitive(Primitive::Plane);
    let options = ExtrudeAlongNormalsOptions {
        keep_original: true,
        ..Default::default()
    };
    let selection = mesh
        .extrude_region_along_normals(&faces(&[0]), 1.0, &options)
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (8, 6));
    assert_eq!(selection.faces, faces(&[1]));
    assert!(mesh.face_normal(0).y < -0.99, "kept original faces down");
    assert!(mesh.face_normal(1).y > 0.99, "cap faces up");

    // Pushing a face of a closed mesh inward keeps it closed and consistent.
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.extrude_region_along_normals(&faces(&[TOP]), -0.5, &Default::default())
        .unwrap();
    assert_closed_manifold(&mesh);
    assert!((mesh.positions[mesh.faces[TOP][0] as usize].y - 0.5).abs() < 1e-6);
}

#[test]
fn region_along_normals_carries_seams_to_the_cap() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.set_seams([[3, 7]], true).unwrap();
    mesh.extrude_region_along_normals(&faces(&[TOP]), 1.0, &Default::default())
        .unwrap();
    // The original edge (now the wall's base) and its cap copy are seams.
    assert_eq!(mesh.attributes.seams.len(), 2);
    for &[a, b] in &mesh.attributes.seams {
        let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
        assert!((pa.x + 1.0).abs() < 1e-6 && (pb.x + 1.0).abs() < 1e-6);
        assert!((pa.y - pb.y).abs() < 1e-6);
    }
}

#[test]
fn region_along_normals_rejects_bad_input_atomically() {
    let original = Mesh::primitive(Primitive::Cube);
    let options = ExtrudeAlongNormalsOptions::default();
    for (selected, distance) in [
        (faces(&[]), 1.0),
        (faces(&[6]), 1.0),
        (faces(&[TOP]), 0.0),
        (faces(&[TOP]), f32::NAN),
        (faces(&[TOP]), f32::INFINITY),
        (faces(&[TOP]), 1.0e9),
    ] {
        let mut mesh = original.clone();
        assert!(
            mesh.extrude_region_along_normals(&selected, distance, &options)
                .is_err()
        );
        assert_eq!(mesh, original);
    }
    // Inconsistent winding inside the region is rejected.
    let mut mesh = grid(2, 1);
    mesh.reverse_face(1);
    let before = mesh.clone();
    assert!(
        mesh.extrude_region_along_normals(&faces(&[0, 1]), 1.0, &options)
            .is_err()
    );
    assert_eq!(mesh, before);
}

#[test]
fn individual_faces_get_their_own_walls_and_stay_closed() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let before = mesh.clone();
    let selection = mesh
        .extrude_individual_faces(&faces(&[TOP, FRONT]), 0.5)
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.positions.len(), 16);
    assert_eq!(mesh.faces.len(), 6 + 8);
    assert_eq!(selection.faces, faces(&[TOP, FRONT]));
    assert_eq!(selection.vertices.len(), 8);
    for &v in &mesh.faces[TOP] {
        assert!((mesh.positions[v as usize].y - 1.5).abs() < 1e-6);
    }
    for &v in &mesh.faces[FRONT] {
        assert!((mesh.positions[v as usize].z - 1.5).abs() < 1e-6);
    }
    let map = mesh.active_uv_map().unwrap();
    assert_eq!(map.uvs[TOP], before.active_uv_map().unwrap().uvs[TOP]);
    assert_finite_uvs(&mesh);
}

#[test]
fn individual_faces_on_an_open_grid_keep_weights_and_reject_bad_input() {
    let base = grid(2, 1);
    let mut mesh = base.clone();
    mesh.extrude_individual_faces(&faces(&[0, 1]), -1.0)
        .unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 6 + 8);
    for face in 0..2 {
        for (k, &v) in mesh.faces[face].iter().enumerate() {
            assert!((mesh.positions[v as usize].y + 1.0).abs() < 1e-6);
            assert_eq!(weight(&mesh, v), weight(&base, base.faces[face][k]));
        }
    }
    for (selected, distance) in [(faces(&[]), 1.0), (faces(&[2]), 1.0), (faces(&[0]), 0.0)] {
        let mut mesh = base.clone();
        assert!(mesh.extrude_individual_faces(&selected, distance).is_err());
        assert_eq!(mesh, base);
    }
}

#[test]
fn boundary_edges_extrude_in_plane_with_exact_uvs_and_shared_vertices() {
    let base = grid(2, 2);
    let mut mesh = base.clone();
    // The two edges along z = 0, extruded outwards (+Z) in the grid's plane.
    let edges: BTreeSet<[u32; 2]> = [[0, 1], [1, 2]].into_iter().collect();
    let selection = mesh
        .extrude_edges(&edges, Vec3::new(0.0, 0.0, 1.0))
        .unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 9 + 3);
    assert_eq!(mesh.faces.len(), 4 + 2);
    // The strip continues the grid's winding and its linear UV layout.
    for face in 4..6 {
        assert!(mesh.face_normal(face).y > 0.99);
    }
    assert_linear_uvs(&mesh);
    for v in 9..12 {
        assert!((weight(&mesh, v) - mesh.positions[v as usize].x * 0.5).abs() < 1e-6);
    }
    assert_eq!(selection.edges.len(), 2);
    assert_eq!(selection.vertices, (9..12).collect());
    assert!(selection.faces.is_empty());
}

#[test]
fn edge_extrusion_out_of_plane_and_interior_fins() {
    let base = grid(2, 2);
    let mut mesh = base.clone();
    let edges: BTreeSet<[u32; 2]> = [[0, 3], [3, 6]].into_iter().collect();
    mesh.extrude_edges(&edges, Vec3::Y).unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_finite_uvs(&mesh);

    // An interior edge chain becomes a fin wound consistently along it.
    let mut mesh = base.clone();
    let edges: BTreeSet<[u32; 2]> = [[1, 4], [4, 7]].into_iter().collect();
    let selection = mesh.extrude_edges(&edges, Vec3::Y).unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.faces.len(), 6);
    assert_eq!(selection.edges.len(), 2);
    let uses = directed_uses(&mesh);
    let (a, b) = (mesh.faces[4].clone(), mesh.faces[5].clone());
    // The two fins share their middle vertical edge in opposite directions.
    let shared: Vec<u32> = a.iter().copied().filter(|v| b.contains(v)).collect();
    assert_eq!(shared.len(), 2);
    assert_eq!(uses[&(shared[0], shared[1])], 1);
    assert_eq!(uses[&(shared[1], shared[0])], 1);
    assert_finite_uvs(&mesh);
}

#[test]
fn edge_extrusion_rejects_bad_input_atomically() {
    let base = grid(2, 2);
    let along_x: BTreeSet<[u32; 2]> = [[0, 1]].into_iter().collect();
    let cases: Vec<(BTreeSet<[u32; 2]>, Vec3)> = vec![
        (BTreeSet::new(), Vec3::Y),
        (along_x.clone(), Vec3::X),
        (along_x.clone(), Vec3::ZERO),
        (along_x.clone(), Vec3::NAN),
        ([[0, 4]].into_iter().collect(), Vec3::Y),
        ([[0, 99]].into_iter().collect(), Vec3::Y),
        ([[0, 0]].into_iter().collect(), Vec3::Y),
    ];
    for (edges, offset) in cases {
        let mut mesh = base.clone();
        assert!(mesh.extrude_edges(&edges, offset).is_err(), "{edges:?}");
        assert_eq!(mesh, base);
    }
}

#[test]
fn vertex_extrusion_extrudes_selected_boundary_pairs_and_rejects_lone_vertices() {
    let base = grid(2, 2);
    let mut by_vertices = base.clone();
    let selection = by_vertices
        .extrude_vertices(&[0, 1, 2].into_iter().collect(), Vec3::new(0.0, 0.0, 1.0))
        .unwrap();
    let mut by_edges = base.clone();
    by_edges
        .extrude_edges(
            &[[0, 1], [1, 2]].into_iter().collect(),
            Vec3::new(0.0, 0.0, 1.0),
        )
        .unwrap();
    assert_eq!(by_vertices, by_edges);
    assert_eq!(selection.vertices.len(), 3);
    for lone in [vec![0], vec![4], vec![0, 4], vec![0, 2], vec![99], vec![]] {
        let mut mesh = base.clone();
        let error = mesh
            .extrude_vertices(&lone.iter().copied().collect(), Vec3::Y)
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(mesh, base);
    }
    let mut mesh = base.clone();
    let error = mesh
        .extrude_vertices(&[4].into_iter().collect(), Vec3::Y)
        .unwrap_err()
        .to_string();
    assert!(error.contains("loose edges"), "{error}");
}

fn inset(thickness: f32) -> InsetOptions {
    InsetOptions {
        thickness,
        ..Default::default()
    }
}

#[test]
fn inset_of_a_cube_face_has_even_width_and_stays_closed() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let selection = mesh.inset_faces(&faces(&[TOP]), &inset(0.25)).unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (12, 10));
    assert_eq!(selection.faces, faces(&[TOP]));
    for &v in &mesh.faces[TOP] {
        let p = mesh.positions[v as usize];
        assert!((p.x.abs() - 0.75).abs() < 1e-6 && (p.z.abs() - 0.75).abs() < 1e-6);
        assert!((p.y - 1.0).abs() < 1e-6);
    }
    assert_finite_uvs(&mesh);
}

#[test]
fn region_inset_of_a_grid_keeps_linear_uvs_and_copies_weights() {
    let base = grid(2, 2);
    let mut mesh = base.clone();
    mesh.inset_faces(&faces(&[0, 1, 2, 3]), &inset(0.2))
        .unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 9 + 8);
    assert_eq!(mesh.faces.len(), 4 + 8);
    assert_linear_uvs(&mesh);
    // The centre vertex stays; boundary copies sit 0.2 inside.
    assert_eq!(mesh.positions[4], base.positions[4]);
    for v in 9..17u32 {
        let p = mesh.positions[v as usize];
        assert!((0.2 - 1e-5..=1.8 + 1e-5).contains(&p.x));
        assert!((-1.8 - 1e-5..=-0.2 + 1e-5).contains(&p.z));
    }
    // New vertices carry the weight of the vertex they were inset from.
    for (face, source) in mesh.faces[..4].iter().zip(&base.faces[..4]) {
        for (&v, &s) in face.iter().zip(source) {
            assert_eq!(weight(&mesh, v), weight(&base, s));
        }
    }
}

#[test]
fn inset_without_boundary_slides_along_open_edges() {
    let base = grid(2, 2);
    let mut mesh = base.clone();
    let options = InsetOptions {
        thickness: 0.25,
        use_boundary: false,
        ..Default::default()
    };
    // The left column: only its edges shared with the right column inset.
    mesh.inset_faces(&faces(&[0, 2]), &options).unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 9 + 3);
    assert_eq!(mesh.faces.len(), 4 + 2);
    for v in 9..12 {
        let p = mesh.positions[v as usize];
        assert!((p.x - 0.75).abs() < 1e-6, "{p:?}");
        assert!(p.y.abs() < 1e-6);
    }
    assert_linear_uvs(&mesh);
    // Selecting everything leaves nothing to inset.
    let mut mesh = base.clone();
    let error = mesh
        .inset_faces(&faces(&[0, 1, 2, 3]), &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("Boundary"), "{error}");
    assert_eq!(mesh, base);
}

#[test]
fn individual_inset_uses_each_face_and_relative_offset_scales_by_edges() {
    let base = grid(2, 1);
    let mut mesh = base.clone();
    let options = InsetOptions {
        thickness: 0.1,
        individual: true,
        ..Default::default()
    };
    let selection = mesh.inset_faces(&faces(&[0, 1]), &options).unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 6 + 8);
    assert_eq!(mesh.faces.len(), 2 + 8);
    assert_eq!(selection.faces, faces(&[0, 1]));
    assert_linear_uvs(&mesh);

    // A 2 x 1 rectangle: relative offset scales by the mean edge length 1.5.
    let mut rect = Mesh::new(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(2.0, 0.0, -1.0),
            Vec3::new(0.0, 0.0, -1.0),
        ],
        vec![vec![0, 1, 2, 3]],
    );
    let options = InsetOptions {
        thickness: 0.1,
        individual: true,
        relative_offset: true,
        ..Default::default()
    };
    rect.inset_faces(&faces(&[0]), &options).unwrap();
    let inner = rect.positions[rect.faces[0][0] as usize];
    assert!(
        inner.distance(Vec3::new(0.15, 0.0, -0.15)) < 1e-6,
        "{inner:?}"
    );
}

#[test]
fn inset_depth_moves_inner_faces_along_normals() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let options = InsetOptions {
        thickness: 0.2,
        depth: 0.3,
        ..Default::default()
    };
    mesh.inset_faces(&faces(&[TOP]), &options).unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    for &v in &mesh.faces[TOP] {
        assert!((mesh.positions[v as usize].y - 1.3).abs() < 1e-6);
    }
    // Depth alone (zero thickness) gives vertical rims.
    let mut mesh = grid(1, 1);
    let options = InsetOptions {
        thickness: 0.0,
        depth: -0.5,
        individual: true,
        ..Default::default()
    };
    mesh.inset_faces(&faces(&[0]), &options).unwrap();
    mesh.validate().unwrap();
    assert!((mesh.positions[mesh.faces[0][0] as usize].y + 0.5).abs() < 1e-6);
}

#[test]
fn outset_grows_the_rim_into_neighbouring_faces() {
    let base = grid(3, 3);
    let mut mesh = base.clone();
    let options = InsetOptions {
        thickness: 0.2,
        outset: true,
        ..Default::default()
    };
    let centre = 4;
    let selection = mesh.inset_faces(&faces(&[centre]), &options).unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 16 + 4);
    assert_eq!(mesh.faces.len(), 9 + 4);
    assert_eq!(selection.faces, faces(&[centre]));
    // The selected face keeps its vertices; the neighbours moved outwards.
    assert_eq!(mesh.faces[centre], base.faces[centre]);
    for v in 16..20 {
        let p = mesh.positions[v as usize];
        assert!(
            ((p.x - 1.5).abs() - 0.7).abs() < 1e-5 && ((p.z + 1.5).abs() - 0.7).abs() < 1e-5,
            "{p:?}"
        );
    }
    assert_linear_uvs(&mesh);
    // Depth raises the selected face and leaves the rest of the mesh alone.
    let mut raised = base.clone();
    let deep = InsetOptions {
        depth: 0.3,
        ..options.clone()
    };
    raised.inset_faces(&faces(&[centre]), &deep).unwrap();
    raised.validate().unwrap();
    assert_consistent(&raised);
    assert_eq!(raised.faces, mesh.faces);
    for (v, (p, q)) in raised.positions.iter().zip(&mesh.positions).enumerate() {
        let lift = if base.faces[centre].contains(&(v as u32)) {
            0.3
        } else {
            0.0
        };
        assert!(p.distance(*q + Vec3::Y * lift) < 1e-6, "{v}: {p:?} {q:?}");
    }
    assert_eq!(raised.attributes.uv_maps, mesh.attributes.uv_maps);
    // A non-manifold edge far from the selection does not matter.
    let mut fin = base.clone();
    let tip = fin.positions.len() as u32;
    fin.positions.push(Vec3::new(0.5, 1.0, 0.0));
    for layer in &mut fin.attributes.weights {
        layer.weights.push(0.0);
    }
    for map in &mut fin.attributes.uv_maps {
        map.uvs.extend([vec![Vec2::ZERO; 3], vec![Vec2::ZERO; 3]]);
    }
    fin.faces.extend([vec![0, 1, tip], vec![1, 0, tip]]);
    fin.validate().unwrap();
    fin.inset_faces(&faces(&[centre]), &options).unwrap();
    assert_eq!(fin.faces[centre], base.faces[centre]);
    // Outset with nothing around the selection fails.
    let mut mesh = grid(1, 1);
    assert!(mesh.inset_faces(&faces(&[0]), &options).is_err());
}

#[test]
fn inset_works_on_non_planar_regions() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.inset_faces(&faces(&[TOP, FRONT]), &inset(0.2))
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    // The two shared corners each get one vertex; six boundary vertices.
    assert_eq!(mesh.positions.len(), 8 + 6);
    assert_eq!(mesh.faces.len(), 6 + 6);
    // Inner faces stay in their planes (offsets lie in the tangent plane).
    for &v in &mesh.faces[TOP] {
        let p = mesh.positions[v as usize];
        assert!(p.y <= 1.0 + 1e-5 && p.x.abs() <= 0.8 + 1e-5, "{p:?}");
    }
    assert_finite_uvs(&mesh);
    // A ridge: two faces at an angle, inset as one region.
    let mut roof = Mesh::new(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.5, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(1.0, 0.5, -1.0),
            Vec3::new(2.0, 0.0, -1.0),
        ],
        vec![vec![0, 1, 4, 3], vec![1, 2, 5, 4]],
    );
    roof.inset_faces(&faces(&[0, 1]), &inset(0.1)).unwrap();
    roof.validate().unwrap();
    assert_consistent(&roof);
    assert_eq!(roof.faces.len(), 2 + 6);
    // The ridge's boundary ends move straight along the ridge's span.
    let ridge: Vec<Vec3> = roof.faces[0]
        .iter()
        .filter(|&&v| v >= 6)
        .map(|&v| roof.positions[v as usize])
        .filter(|p| (p.x - 1.0).abs() < 1e-5)
        .collect();
    assert_eq!(ridge.len(), 2);
    for p in ridge {
        assert!((p.y - 0.5).abs() < 1e-5 && ((p.z + 0.5).abs() - 0.4).abs() < 1e-5);
    }
}

#[test]
fn inset_rejects_bad_input_atomically() {
    let cube = Mesh::primitive(Primitive::Cube);
    let all: BTreeSet<usize> = (0..6).collect();
    let cases: Vec<(BTreeSet<usize>, InsetOptions)> = vec![
        (faces(&[]), inset(0.1)),
        (faces(&[9]), inset(0.1)),
        (faces(&[TOP]), inset(-0.1)),
        (faces(&[TOP]), inset(f32::NAN)),
        (faces(&[TOP]), inset(0.0)),
        (faces(&[TOP]), inset(1.5)),
        (all, inset(0.1)),
        (
            faces(&[TOP]),
            InsetOptions {
                individual: true,
                ..inset(1.5)
            },
        ),
        (
            faces(&[TOP]),
            InsetOptions {
                depth: f32::INFINITY,
                ..inset(0.1)
            },
        ),
    ];
    for (selected, options) in cases {
        let mut mesh = cube.clone();
        assert!(
            mesh.inset_faces(&selected, &options).is_err(),
            "{selected:?} {options:?}"
        );
        assert_eq!(mesh, cube);
    }
}

#[test]
fn options_round_trip_through_serde_and_default_like_blender() {
    let options = ExtrudeAlongNormalsOptions {
        even_thickness: true,
        keep_original: true,
    };
    let json = serde_json::to_string(&options).unwrap();
    assert_eq!(
        serde_json::from_str::<ExtrudeAlongNormalsOptions>(&json).unwrap(),
        options
    );
    let options = InsetOptions {
        thickness: 0.3,
        depth: -0.1,
        individual: true,
        even_offset: false,
        relative_offset: true,
        use_boundary: false,
        outset: true,
    };
    let json = serde_json::to_string(&options).unwrap();
    assert_eq!(
        serde_json::from_str::<InsetOptions>(&json).unwrap(),
        options
    );
    // Missing fields take the defaults.
    let partial: InsetOptions = serde_json::from_str(r#"{"thickness":0.5}"#).unwrap();
    assert_eq!(
        partial,
        InsetOptions {
            thickness: 0.5,
            ..Default::default()
        }
    );
    let defaults = InsetOptions::default();
    assert!(defaults.even_offset && defaults.use_boundary && !defaults.individual);
    assert_eq!(
        serde_json::from_str::<ExtrudeAlongNormalsOptions>("{}").unwrap(),
        ExtrudeAlongNormalsOptions::default()
    );
    let _ = MeshSelection::default();
}

#[test]
fn ngons_and_triangle_fans_extrude_and_inset_into_closed_solids() {
    // The cylinder's caps are 32-gons; the sphere's poles are triangle fans.
    let cylinder = Mesh::primitive(Primitive::Cylinder);
    let cap = cylinder.faces.len() - 1;
    let mut mesh = cylinder.clone();
    mesh.extrude_region_along_normals(&faces(&[cap]), 0.5, &Default::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_closed_manifold(&mesh);
    assert_eq!(mesh.faces.len(), cylinder.faces.len() + 32);
    let mut mesh = cylinder.clone();
    mesh.inset_faces(&faces(&[cap]), &inset(0.2)).unwrap();
    assert_closed_manifold(&mesh);
    for &v in &mesh.faces[cap] {
        let p = mesh.positions[v as usize];
        // Even offset keeps a 0.2 rim measured perpendicular to each edge.
        let apothem = (std::f32::consts::PI / 32.0).cos();
        assert!((Vec2::new(p.x, p.z).length() - (apothem - 0.2) / apothem).abs() < 1e-4);
    }
    let sphere = Mesh::primitive(Primitive::Sphere);
    let fan: BTreeSet<usize> = (0..sphere.faces.len())
        .filter(|&f| sphere.faces[f].len() == 3 && sphere.faces[f].contains(&0))
        .collect();
    assert_eq!(fan.len(), 32);
    for individual in [false, true] {
        let mut mesh = sphere.clone();
        let options = InsetOptions {
            thickness: 0.01,
            depth: 0.02,
            individual,
            ..Default::default()
        };
        mesh.inset_faces(&fan, &options).unwrap();
        mesh.validate().unwrap();
        assert_closed_manifold(&mesh);
        assert_finite_uvs(&mesh);
    }
    let mut mesh = sphere.clone();
    mesh.extrude_individual_faces(&fan, 0.1).unwrap();
    assert_closed_manifold(&mesh);
}

#[test]
fn inset_splits_a_vertex_where_the_selection_touches_itself() {
    let base = grid(2, 2);
    let mut mesh = base.clone();
    // Faces 0 and 3 meet only at the centre vertex 4.
    mesh.inset_faces(&faces(&[0, 3]), &inset(0.1)).unwrap();
    mesh.validate().unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 9 + 8);
    assert_eq!(mesh.faces.len(), 4 + 8);
    assert!(!mesh.faces[0].contains(&4) && !mesh.faces[3].contains(&4));
    assert_linear_uvs(&mesh);
}

#[test]
fn non_manifold_selections_are_rejected() {
    // Three quads sharing the edge 0-1.
    let mut mesh = Mesh::new(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(0.0, -1.0, 0.0),
        ],
        vec![vec![0, 1, 2, 3], vec![1, 0, 5, 4], vec![0, 1, 6, 7]],
    );
    mesh.validate().unwrap();
    let before = mesh.clone();
    let error = mesh
        .inset_faces(&faces(&[0]), &inset(0.1))
        .unwrap_err()
        .to_string();
    assert!(error.contains("manifold"), "{error}");
    assert!(
        mesh.extrude_region_along_normals(&faces(&[0, 1, 2]), 1.0, &Default::default())
            .is_err()
    );
    assert_eq!(mesh, before);
}

#[test]
fn extruding_a_few_faces_of_a_large_mesh_stays_quick() {
    // The tool runs this on every step of a drag. Measured against checking
    // the mesh, which each extrusion does twice, so the machine's speed
    // cancels out.
    let mut base = grid(400, 400);
    base.clear_attributes();
    let faces = BTreeSet::from([80_000, 80_001]);
    let (mut check, mut extrude) = (f64::MAX, f64::MAX);
    for _ in 0..9 {
        let start = std::time::Instant::now();
        base.validate().unwrap();
        check = check.min(start.elapsed().as_secs_f64());
        let mut mesh = base.clone();
        let start = std::time::Instant::now();
        mesh.extrude_region(&faces, Vec3::Y).unwrap();
        extrude = extrude.min(start.elapsed().as_secs_f64());
    }
    println!(
        "check {:.1} ms, extrude {:.1} ms",
        check * 1e3,
        extrude * 1e3
    );
    // Collecting the other faces' vertices in a set brought it to 5.5 times.
    assert!(extrude < 4.0 * check, "{extrude} s against {check} s");
}
