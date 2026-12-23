//! Mesh attributes: UV maps, weight layers and edge flags survive every
//! topology tool, validate against the topology and round-trip through serde.
use std::collections::BTreeSet;
use supersolid_core::{
    Mat4, Mesh, MeshBuilder, MeshElement, MeshSelection, MeshTopology, Primitive, Scene,
    SelectMode, Vec2, Vec3,
};

/// Signed area of a face's UV polygon.
fn uv_area(uvs: &[Vec2]) -> f32 {
    (0..uvs.len())
        .map(|i| uvs[i].perp_dot(uvs[(i + 1) % uvs.len()]))
        .sum::<f32>()
        * 0.5
}

/// The UV at `vertex` in every face corner that uses it.
fn corner_uvs(mesh: &Mesh, vertex: u32) -> Vec<Vec2> {
    let map = mesh.active_uv_map().unwrap();
    let mut out = Vec::new();
    for (face, vertices) in mesh.faces.iter().enumerate() {
        for (k, &v) in vertices.iter().enumerate() {
            if v == vertex {
                out.push(map.uvs[face][k]);
            }
        }
    }
    out
}

/// Every face corner's UV matches a planar function of its position,
/// within `tolerance`, on faces where the function applies.
fn plane_with_linear_uvs() -> Mesh {
    // A 2 x 2 grid of quads on XZ with u = x, v = -z.
    let mut positions = Vec::new();
    for z in 0..3 {
        for x in 0..3 {
            positions.push(Vec3::new(x as f32, 0.0, -(z as f32)));
        }
    }
    let mut faces = Vec::new();
    for z in 0..2u32 {
        for x in 0..2u32 {
            let i = z * 3 + x;
            faces.push(vec![i, i + 1, i + 4, i + 3]);
        }
    }
    let mut mesh = Mesh::new(positions, faces);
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
    mesh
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
        assert!((layer.weights[v] - p.x * 0.5).abs() < 1e-5);
    }
}

#[test]
fn primitives_carry_valid_unmirrored_uv_maps() {
    for primitive in [
        Primitive::Cube,
        Primitive::Sphere,
        Primitive::Cylinder,
        Primitive::Torus,
        Primitive::Plane,
    ] {
        let mesh = Mesh::primitive(primitive);
        mesh.validate().unwrap();
        let map = mesh.active_uv_map().expect("primitive has a UV map");
        assert_eq!(map.name, "UVMap");
        for (face, uvs) in map.uvs.iter().enumerate() {
            assert!(
                uv_area(uvs) > 0.0,
                "{primitive:?} face {face} is mirrored or degenerate in UV space"
            );
            assert!(
                uvs.iter().all(|uv| (-1e-6..=1.0 + 1e-6).contains(&uv.x)
                    && (-1e-6..=1.0 + 1e-6).contains(&uv.y))
            );
        }
    }
}

#[test]
fn subdivision_interpolates_uvs_and_weights_exactly_on_flat_grids() {
    let mut mesh = plane_with_linear_uvs();
    // Subdivision moves boundary vertices; UVs follow the provenance, which
    // is linear in the original positions. Check against original layout.
    let original = mesh.clone();
    mesh.subdivide_checked().unwrap();
    let map = mesh.uv_map("UVMap").unwrap();
    assert_eq!(map.uvs.len(), 16);
    // New face corners: original corner, edge midpoint, face centre, edge
    // midpoint, each in the original face's UV space.
    let source = original.uv_map("UVMap").unwrap();
    for face in 0..4 {
        for corner in 0..4 {
            let out = &map.uvs[face * 4 + corner];
            let src = &source.uvs[face];
            let mid_next = (src[corner] + src[(corner + 1) % 4]) * 0.5;
            let mid_prev = (src[corner] + src[(corner + 3) % 4]) * 0.5;
            let centre = src.iter().copied().sum::<Vec2>() / 4.0;
            assert!(out[0].distance(src[corner]) < 1e-6);
            assert!(out[1].distance(mid_next) < 1e-6);
            assert!(out[2].distance(centre) < 1e-6);
            assert!(out[3].distance(mid_prev) < 1e-6);
        }
    }
    let weights = &mesh.weight_layer("mask").unwrap().weights;
    assert_eq!(weights.len(), mesh.positions.len());
    assert!(weights.iter().all(|w| (0.0..=1.0).contains(w)));
    mesh.validate().unwrap();
}

#[test]
fn subdivided_sphere_keeps_its_seam_split_uvs() {
    let mut mesh = Mesh::primitive(Primitive::Sphere);
    mesh.subdivide_checked().unwrap();
    mesh.validate().unwrap();
    // Every face stays unmirrored after subdivision.
    for uvs in &mesh.active_uv_map().unwrap().uvs {
        assert!(uv_area(uvs) > 0.0);
    }
    // A vertex on the seam keeps two different u values (0 and 1).
    let seam_vertex = 1; // ring 1, segment 0 of the source sphere
    let us: BTreeSet<i32> = corner_uvs(&mesh, seam_vertex)
        .iter()
        .map(|uv| (uv.x * 1000.0).round() as i32)
        .collect();
    assert!(us.contains(&0) && us.contains(&1000), "{us:?}");
}

#[test]
fn extrude_inset_duplicate_and_triangulate_preserve_corner_uvs() {
    let base = plane_with_linear_uvs();
    let faces: BTreeSet<usize> = [0, 1].into_iter().collect();

    let mut mesh = base.clone();
    mesh.inset_region(&faces, 0.2).unwrap();
    // Inset caps keep planar positions, so the linear UV rule holds exactly.
    assert_linear_uvs(&mesh);

    let mut mesh = base.clone();
    mesh.triangulate_faces(&faces).unwrap();
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);

    let mut mesh = base.clone();
    mesh.duplicate_faces(&faces).unwrap();
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);

    let mut mesh = base.clone();
    mesh.extrude_region(&faces, Vec3::Y).unwrap();
    mesh.validate().unwrap();
    // The cap kept its UVs even though it moved.
    let map = mesh.uv_map("UVMap").unwrap();
    for &face in &faces {
        assert_eq!(map.uvs[face], base.uv_map("UVMap").unwrap().uvs[face]);
    }
    assert_eq!(
        mesh.weight_layer("mask").unwrap().weights.len(),
        mesh.positions.len()
    );

    let mut mesh = base.clone();
    mesh.extrude_face(3, 0.5).unwrap();
    mesh.validate().unwrap();
    assert_eq!(
        mesh.uv_map("UVMap").unwrap().uvs[3],
        base.uv_map("UVMap").unwrap().uvs[3]
    );
}

#[test]
fn flip_and_recalculate_normals_reverse_corner_uvs_with_winding() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let before = mesh.clone();
    mesh.flip_faces(&[0].into_iter().collect()).unwrap();
    for (k, &v) in mesh.faces[0].iter().enumerate() {
        let source = before.faces[0].iter().position(|&u| u == v).unwrap();
        assert_eq!(
            mesh.active_uv_map().unwrap().uvs[0][k],
            before.active_uv_map().unwrap().uvs[0][source]
        );
    }
    mesh.recalculate_normals().unwrap();
    assert_eq!(mesh, before, "recalculating restores winding and UVs");
}

#[test]
fn delete_keeps_attributes_aligned_with_remaining_faces_and_vertices() {
    let base = plane_with_linear_uvs();
    let mut mesh = base.clone();
    mesh.delete_elements(&[MeshElement::Vertex(0)].into_iter().collect())
        .unwrap();
    assert_eq!(mesh.faces.len(), 3);
    assert_linear_uvs(&mesh);
    assert_linear_weights(&mesh);
    mesh.validate().unwrap();
}

#[test]
fn seams_follow_split_edges_but_not_new_cross_edges() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.set_seams([[0, 1]], true).unwrap();
    mesh.set_sharp_edges([[0, 3]], true).unwrap();
    assert!(mesh.set_seams([[0, 6]], true).is_err(), "not an edge");
    mesh.subdivide_checked().unwrap();
    mesh.validate().unwrap();
    // Edge 0-1 is split in two halves, both seams; nothing else is.
    assert_eq!(mesh.attributes.seams.len(), 2);
    assert_eq!(mesh.attributes.sharp_edges.len(), 2);
    for &[a, b] in &mesh.attributes.seams {
        let (pa, pb) = (mesh.positions[a as usize], mesh.positions[b as usize]);
        // Both halves lie on the cube's bottom-back edge (y = z = min).
        assert!(pa.y < -0.5 && pb.y < -0.5 && pa.z < -0.5 && pb.z < -0.5);
    }
}

#[test]
fn weld_and_merge_by_distance_keep_corner_uvs_and_average_weights() {
    // Two separate quads sharing a coincident edge.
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
    mesh.add_weight_layer("w", 0.0).unwrap();
    mesh.weight_layer_mut("w").unwrap().weights = vec![0., 0., 0., 0., 1., 1., 1., 1.];
    let uvs_before = mesh.active_uv_map().unwrap().uvs.clone();
    let (removed, map) = mesh.merge_by_distance(None, 1e-4).unwrap();
    assert_eq!(removed, 2);
    assert_eq!(mesh.positions.len(), 6);
    assert_eq!(map.vertex(4), map.vertex(1));
    assert_eq!(map.vertex(7), map.vertex(2));
    // Corner UVs are per face: both faces keep their own.
    assert_eq!(mesh.active_uv_map().unwrap().uvs, uvs_before);
    let w = &mesh.weight_layer("w").unwrap().weights;
    assert!((w[map.vertex(1).unwrap() as usize] - 0.5).abs() < 1e-6);
    let topology = MeshTopology::new(&mesh);
    assert_eq!(topology.edge_count(), 7);
    mesh.validate().unwrap();
}

#[test]
fn welding_a_face_edge_collapses_corners_and_drops_degenerate_faces() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    // Merge vertex 1 into vertex 0: the two faces with edge 0-1 become
    // triangles, and their corner UVs follow the remaining corners.
    let mut target: Vec<u32> = (0..8).collect();
    target[1] = 0;
    mesh.weld_vertices(&target).unwrap();
    mesh.validate().unwrap();
    assert_eq!(mesh.positions.len(), 7);
    assert_eq!(mesh.faces.iter().filter(|f| f.len() == 3).count(), 2);
    assert!(mesh.weld_vertices(&[0; 3]).is_err());
}

#[test]
fn append_matches_layers_by_name_and_reverses_reflected_faces() {
    let mut a = Mesh::primitive(Primitive::Cube);
    let mut b = Mesh::primitive(Primitive::Plane);
    b.add_uv_map("Second").unwrap();
    b.add_weight_layer("w", 1.0).unwrap();
    a.set_seams([[0, 1]], true).unwrap();
    b.set_seams([[0, 1]], true).unwrap();
    a.append(&b, Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)))
        .unwrap();
    a.validate().unwrap();
    assert_eq!(a.attributes.uv_maps.len(), 2);
    assert_eq!(a.weight_layer("w").unwrap().weights[..8], [0.0; 8]);
    assert_eq!(a.weight_layer("w").unwrap().weights[8..], [1.0; 4]);
    assert!(a.attributes.seams.contains(&[8, 9]));
    // The reflected plane still faces +Y.
    assert!(a.face_normal(6).y > 0.99);
}

#[test]
fn invalid_attributes_are_rejected_by_validation() {
    let mut mesh = Mesh::primitive(Primitive::Plane);
    mesh.attributes.uv_maps[0].uvs[0].pop();
    assert!(mesh.validate().is_err());
    let mut mesh = Mesh::primitive(Primitive::Plane);
    mesh.attributes.uv_maps[0].uvs[0][0] = Vec2::NAN;
    assert!(mesh.validate().is_err());
    let mut mesh = Mesh::primitive(Primitive::Plane);
    mesh.add_weight_layer("w", 0.0).unwrap();
    mesh.attributes.weights[0].weights.push(1.0);
    assert!(mesh.validate().is_err());
    let mut mesh = Mesh::primitive(Primitive::Plane);
    mesh.attributes.seams.insert([0, 9]);
    assert!(mesh.validate().is_err());
    let mut mesh = Mesh::primitive(Primitive::Plane);
    mesh.attributes.active_uv_map = 3;
    assert!(mesh.validate().is_err());
    let mut mesh = Mesh::primitive(Primitive::Plane);
    assert!(mesh.add_uv_map("UVMap").is_err(), "duplicate name");
    for i in 1..8 {
        mesh.add_uv_map(format!("Map {i}")).unwrap();
    }
    assert!(mesh.add_uv_map("Ninth").is_err());
}

#[test]
fn attribute_free_meshes_serialize_exactly_as_before() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.clear_attributes();
    let json = serde_json::to_value(&mesh).unwrap();
    let keys: BTreeSet<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["faces", "positions"].into_iter().collect());
    // An old document without attributes deserializes with none.
    let old = r#"{"positions":[[0,0,0],[1,0,0],[0,1,0]],"faces":[[0,1,2]]}"#;
    let mesh: Mesh = serde_json::from_str(old).unwrap();
    assert!(mesh.attributes.is_empty());
    mesh.validate().unwrap();
}

#[test]
fn attributes_round_trip_through_scene_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("uv.supersolid");
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Sphere);
    let mesh = scene.object_mesh_mut(id).unwrap();
    mesh.add_weight_layer("mask", 0.25).unwrap();
    mesh.set_seams([[0, 1]], true).unwrap();
    mesh.set_sharp_edges([[1, 2]], true).unwrap();
    scene.save(&path).unwrap();
    let loaded = Scene::load(&path).unwrap();
    assert_eq!(loaded, scene);
    let mesh = loaded.object_mesh(id).unwrap();
    assert_eq!(mesh.weight_layer("mask").unwrap().weights[0], 0.25);
    assert!(mesh.is_seam(1, 0) && mesh.is_sharp(2, 1));
}

#[test]
fn builder_without_source_attributes_tracks_nothing_and_matches_plain_construction() {
    let mut source = Mesh::primitive(Primitive::Plane);
    source.clear_attributes();
    let mut builder = MeshBuilder::new(&source);
    assert!(!builder.tracking());
    let vertices: Vec<u32> = (0..4).map(|v| builder.copy_vertex(v)).collect();
    builder.add_face(vertices, Some(0));
    assert_eq!(builder.finish().unwrap(), source);
}

#[test]
fn selection_flushes_between_modes() {
    let mesh = Mesh::primitive(Primitive::Cube);
    let selection = MeshSelection::from_vertices(mesh.faces[0].iter().copied());
    let flushed = selection.flush(&mesh, SelectMode::Vertex);
    assert_eq!(flushed.faces, [0].into_iter().collect());
    assert_eq!(flushed.edges.len(), 4);
    let faces = MeshSelection::from_faces([0, 1]).flush(&mesh, SelectMode::Face);
    assert_eq!(faces.vertices.len(), 8);
    assert_eq!(faces.edges.len(), 8);
    let edges = MeshSelection::from_edges([[1, 0]]).flush(&mesh, SelectMode::Edge);
    assert_eq!(edges.edges, [[0, 1]].into_iter().collect());
    assert!(edges.faces.is_empty());
    assert_eq!(
        MeshSelection::from_elements(&edges.to_elements(SelectMode::Edge)).edges,
        edges.edges
    );
}

#[test]
fn topology_reports_adjacency_of_a_closed_cube() {
    let mesh = Mesh::primitive(Primitive::Cube);
    let topology = MeshTopology::new(&mesh);
    assert_eq!(topology.edge_count(), 12);
    assert!((0..12).all(|e| topology.is_manifold_edge(e)));
    for v in 0..8 {
        assert_eq!(topology.vertex_edges(v).len(), 3);
        assert_eq!(topology.vertex_faces(v).count(), 3);
    }
    let edge = topology.find_edge(1, 0).unwrap();
    assert_eq!(topology.edge(edge), [0, 1]);
    let face = topology.edge_faces(edge).next().unwrap();
    let opposite = topology.opposite_quad_edge(face, edge).unwrap();
    let [a, b] = topology.edge(opposite);
    assert!(![a, b].contains(&0) && ![a, b].contains(&1));
    assert_eq!(topology.face_components().len(), 1);
}
