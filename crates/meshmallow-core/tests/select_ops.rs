//! Selection operators: loops, rings, grow/shrink, linked, boundary,
//! non-manifold, similar and shortest path.
use meshmallow_core::{
    Mat4, Mesh, MeshElement, MeshSelection, MeshTopology, PathMetric, Primitive,
    SelectLinkedOptions, SelectMode, SelectNonManifoldOptions, SelectSimilarOptions,
    ShortestPathOptions, SimilarCompare, SimilarKind, Vec3,
};
use std::collections::BTreeSet;

/// An `nx` by `nz` grid of unit quads on XZ facing +Y; vertex (x, z) is
/// `z * (nx + 1) + x` at (x, 0, -z * dz).
fn grid_scaled(nx: u32, nz: u32, dz: f32) -> Mesh {
    let w = nx + 1;
    let mut positions = Vec::new();
    for z in 0..=nz {
        for x in 0..=nx {
            positions.push(Vec3::new(x as f32, 0.0, -(z as f32) * dz));
        }
    }
    let mut faces = Vec::new();
    for z in 0..nz {
        for x in 0..nx {
            let i = z * w + x;
            faces.push(vec![i, i + 1, i + w + 1, i + w]);
        }
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    mesh
}

fn grid(nx: u32, nz: u32) -> Mesh {
    grid_scaled(nx, nz, 1.0)
}

fn edges(list: &[[u32; 2]]) -> BTreeSet<[u32; 2]> {
    list.iter().map(|&[a, b]| [a.min(b), a.max(b)]).collect()
}

fn joined(a: &Mesh, b: &Mesh, offset: Vec3) -> Mesh {
    let mut mesh = a.clone();
    mesh.append(b, Mat4::from_translation(offset)).unwrap();
    mesh
}

#[test]
fn edge_loop_closes_around_torus_in_both_directions() {
    let torus = Mesh::primitive(Primitive::Torus);
    // Torus vertex (segment s, side t) is s * 16 + t.
    let tube = torus.select_edge_loop([0, 1]).unwrap();
    assert_eq!(tube.edges.len(), 16);
    assert_eq!(tube.vertices.len(), 16);
    assert!(tube.faces.is_empty());
    assert!(tube.vertices.iter().all(|v| v / 16 == 0));
    let ring = torus.select_edge_loop([0, 16]).unwrap();
    assert_eq!(ring.edges.len(), 48);
    assert!(ring.vertices.iter().all(|v| v % 16 == 0));
}

#[test]
fn edge_loop_on_grid_stops_at_boundary_poles_and_follows_boundaries() {
    let mesh = grid(4, 4);
    let interior = mesh.select_edge_loop([11, 12]).unwrap();
    assert_eq!(
        interior.edges,
        edges(&[[10, 11], [11, 12], [12, 13], [13, 14]])
    );
    assert_eq!(interior.vertices, (10..=14).collect());
    // A boundary edge follows the whole outline, around the corners.
    let boundary = mesh.select_edge_loop([1, 2]).unwrap();
    assert_eq!(boundary.edges.len(), 16);
    let topology = MeshTopology::new(&mesh);
    for &[a, b] in &boundary.edges {
        assert!(topology.is_boundary_edge(topology.find_edge(a, b).unwrap()));
    }
    // Picking the edge reversed gives the same loop.
    assert_eq!(mesh.select_edge_loop([12, 11]).unwrap(), interior);
}

#[test]
fn edge_loop_on_subdivided_cube_stops_at_valence_three_corners() {
    let mut cube = Mesh::primitive(Primitive::Cube);
    cube.subdivide_checked().unwrap();
    let topology = MeshTopology::new(&cube);
    let valence = |v: u32| topology.vertex_edges(v).len();
    let pole_edge = topology
        .edges()
        .iter()
        .copied()
        .find(|&[a, b]| valence(a) == 3 && valence(b) == 4)
        .unwrap();
    let short = cube.select_edge_loop(pole_edge).unwrap();
    // Corner, edge midpoint, corner: the walk stops at both poles.
    assert_eq!(short.edges.len(), 2);
    assert!(short.vertices.iter().filter(|&&v| valence(v) == 3).count() == 2);
    // Face centre to edge midpoint: a closed belt of 8 edges around the cube.
    let face_centres: BTreeSet<u32> = (0..cube.positions.len() as u32)
        .filter(|&v| valence(v) == 4 && topology.vertex_neighbors(v).all(|u| valence(u) == 4))
        .collect();
    assert_eq!(face_centres.len(), 6);
    let centre = *face_centres.first().unwrap();
    let neighbour = topology.vertex_neighbors(centre).next().unwrap();
    let belt = cube.select_edge_loop([centre, neighbour]).unwrap();
    assert_eq!(belt.edges.len(), 8);
    assert_eq!(belt.vertices.len(), 8);
}

#[test]
fn edge_ring_and_face_loop_cross_quads_until_the_boundary() {
    let mesh = grid(4, 4);
    let ring = mesh.select_edge_ring([11, 12]).unwrap();
    assert_eq!(
        ring.edges,
        edges(&[[1, 2], [6, 7], [11, 12], [16, 17], [21, 22]])
    );
    let faces = mesh.select_face_loop([11, 12]).unwrap();
    assert_eq!(faces.faces, [1, 5, 9, 13].into_iter().collect());
    // Face loop flushes down to the strip's edges and vertices.
    assert_eq!(faces.vertices.len(), 10);
    assert_eq!(faces.edges.len(), 13);
    // A cube ring closes after four edges and four faces.
    let cube = Mesh::primitive(Primitive::Cube);
    let ring = cube.select_edge_ring([0, 1]).unwrap();
    assert_eq!(ring.edges.len(), 4);
    let strip = cube.select_face_loop([0, 1]).unwrap();
    assert_eq!(strip.faces.len(), 4);
}

#[test]
fn edge_ring_stops_at_triangles_and_ngons() {
    // Quads 0..3 in a row, closed off by a triangle on each end.
    let mut positions = Vec::new();
    for x in 0..4 {
        positions.push(Vec3::new(x as f32, 0.0, 0.0));
        positions.push(Vec3::new(x as f32, 0.0, -1.0));
    }
    positions.push(Vec3::new(-1.0, 0.0, -0.5)); // 8
    positions.push(Vec3::new(4.0, 0.0, -0.5)); // 9
    let faces = vec![
        vec![0, 2, 3, 1],
        vec![2, 4, 5, 3],
        vec![4, 6, 7, 5],
        vec![8, 0, 1],
        vec![6, 9, 7],
    ];
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    let ring = mesh.select_edge_ring([2, 3]).unwrap();
    assert_eq!(ring.edges, edges(&[[0, 1], [2, 3], [4, 5], [6, 7]]));
    assert_eq!(
        mesh.select_face_loop([2, 3]).unwrap().faces,
        [0, 1, 2].into_iter().collect()
    );
    // An edge whose only face is a triangle has a ring of itself.
    let lone = mesh.select_edge_ring([8, 0]).unwrap();
    assert_eq!(lone.edges, edges(&[[0, 8]]));
    assert!(mesh.select_face_loop([8, 0]).unwrap().faces.is_empty());
}

#[test]
fn loop_and_ring_reject_missing_edges() {
    let mesh = grid(2, 2);
    for edge in [[0, 4], [0, 0], [0, 99]] {
        assert!(mesh.select_edge_loop(edge).is_err());
        assert!(mesh.select_edge_ring(edge).is_err());
        assert!(mesh.select_face_loop(edge).is_err());
    }
    let broken = Mesh::new(vec![Vec3::ZERO; 3], vec![vec![0, 1, 7]]);
    assert!(broken.select_edge_loop([0, 1]).is_err());
}

#[test]
fn select_more_and_less_in_every_mode() {
    let mesh = grid(4, 4);
    // Vertex mode around the centre vertex 12.
    let centre = MeshSelection::from_vertices([12]);
    let more = mesh
        .select_more(&centre, SelectMode::Vertex, false)
        .unwrap();
    assert_eq!(more.vertices, [7, 11, 12, 13, 17].into_iter().collect());
    assert_eq!(more.edges.len(), 4);
    assert!(more.faces.is_empty());
    let step = mesh.select_more(&centre, SelectMode::Vertex, true).unwrap();
    assert_eq!(step.vertices.len(), 9);
    assert_eq!(step.faces, [5, 6, 9, 10].into_iter().collect());
    let less = mesh.select_less(&step, SelectMode::Vertex, false).unwrap();
    assert_eq!(less.vertices, [12].into_iter().collect());
    let less = mesh.select_less(&step, SelectMode::Vertex, true).unwrap();
    assert_eq!(less.vertices, [12].into_iter().collect());

    // Face mode around face 5 (x = 1, z = 1).
    let face = MeshSelection::from_faces([5]);
    let more = mesh.select_more(&face, SelectMode::Face, false).unwrap();
    assert_eq!(more.faces, [1, 4, 5, 6, 9].into_iter().collect());
    let more = mesh.select_more(&face, SelectMode::Face, true).unwrap();
    assert_eq!(
        more.faces,
        [0, 1, 2, 4, 5, 6, 8, 9, 10].into_iter().collect()
    );
    // The block touches the mesh boundary, which does not count as
    // unselected (Blender), so the corner faces stay.
    let less = mesh.select_less(&more, SelectMode::Face, false).unwrap();
    assert_eq!(less.faces, [0, 1, 4, 5].into_iter().collect());
    assert_eq!(less.vertices.len(), 9);
    let less = mesh.select_less(&more, SelectMode::Face, true).unwrap();
    assert_eq!(less.faces, [0, 1, 4, 5].into_iter().collect());
    let inner = MeshSelection::from_faces([5, 6, 9, 10]);
    let ring = mesh.select_more(&inner, SelectMode::Face, true).unwrap();
    assert_eq!(ring.faces.len(), 16);
    let back = mesh.select_less(&ring, SelectMode::Face, true).unwrap();
    assert_eq!(back.faces.len(), 16);
    let back = mesh
        .select_less(
            &mesh.select_more(&inner, SelectMode::Face, false).unwrap(),
            SelectMode::Face,
            false,
        )
        .unwrap();
    assert_eq!(back.faces, inner.faces);

    // Edge mode around edge 12-13.
    let edge = MeshSelection::from_edges([[12, 13]]);
    let more = mesh.select_more(&edge, SelectMode::Edge, false).unwrap();
    assert_eq!(more.edges.len(), 7);
    let step = mesh.select_more(&edge, SelectMode::Edge, true).unwrap();
    // Every edge of the six faces around both vertices.
    assert_eq!(step.edges.len(), 17);
    // Vertex 14 lies on the boundary with all its edges selected, so the
    // edge 13-14 survives too.
    let less = mesh.select_less(&step, SelectMode::Edge, false).unwrap();
    assert_eq!(less.edges, edges(&[[12, 13], [13, 14]]));
    let less = mesh.select_less(&more, SelectMode::Edge, false).unwrap();
    assert_eq!(less.edges, edges(&[[12, 13]]));

    // A fully selected mesh stays selected; an empty one stays empty.
    let all = mesh.select_all();
    for mode in [SelectMode::Vertex, SelectMode::Edge, SelectMode::Face] {
        assert_eq!(mesh.select_less(&all, mode, false).unwrap(), all);
        assert_eq!(mesh.select_more(&all, mode, true).unwrap(), all);
        assert!(
            mesh.select_more(&MeshSelection::new(), mode, false)
                .unwrap()
                .is_empty()
        );
    }
    assert!(
        mesh.select_more(&MeshSelection::from_faces([99]), SelectMode::Face, false)
            .is_err()
    );
    assert!(
        mesh.select_less(
            &MeshSelection::from_edges([[0, 6]]),
            SelectMode::Edge,
            false
        )
        .is_err()
    );
}

#[test]
fn select_all_none_and_invert() {
    let mesh = grid(2, 2);
    let all = mesh.select_all();
    assert_eq!(all.vertices.len(), 9);
    assert_eq!(all.edges.len(), 12);
    assert_eq!(all.faces.len(), 4);
    assert!(mesh.select_none().is_empty());
    let inverted = mesh
        .select_invert(&MeshSelection::from_faces([0]), SelectMode::Face)
        .unwrap();
    assert_eq!(inverted.faces, [1, 2, 3].into_iter().collect());
    let inverted = mesh
        .select_invert(&MeshSelection::from_vertices([4]), SelectMode::Vertex)
        .unwrap();
    assert_eq!(inverted.vertices.len(), 8);
    assert_eq!(inverted.edges.len(), 8);
    assert!(inverted.faces.is_empty());
    let inverted = mesh
        .select_invert(&MeshSelection::new(), SelectMode::Edge)
        .unwrap();
    assert_eq!(inverted, all);
    assert!(
        mesh.select_invert(&MeshSelection::from_vertices([9]), SelectMode::Vertex)
            .is_err()
    );
}

#[test]
fn select_linked_follows_connectivity_and_delimiters() {
    let base = grid(4, 4);
    let mut mesh = joined(&base, &base, Vec3::new(10.0, 0.0, 0.0));
    let none = SelectLinkedOptions {
        delimit_seam: false,
        ..SelectLinkedOptions::default()
    };
    let linked = mesh
        .select_linked(&MeshSelection::from_faces([0]), SelectMode::Face, &none)
        .unwrap();
    assert_eq!(linked.faces, (0..16).collect());
    let linked = mesh
        .select_linked(
            &MeshSelection::from_vertices([30]),
            SelectMode::Vertex,
            &none,
        )
        .unwrap();
    assert_eq!(linked.vertices, (25..50).collect());
    assert_eq!(linked.faces, (16..32).collect());

    // A seam down x = 2 splits the first grid in half.
    let seam = edges(&[[2, 7], [7, 12], [12, 17], [17, 22]]);
    mesh.set_seams(seam.iter().copied(), true).unwrap();
    let options = SelectLinkedOptions::default();
    let half = mesh
        .select_linked(&MeshSelection::from_faces([0]), SelectMode::Face, &options)
        .unwrap();
    assert_eq!(half.faces, [0, 1, 4, 5, 8, 9, 12, 13].into_iter().collect());
    let half = mesh
        .select_linked(
            &MeshSelection::from_edges([[0, 1]]),
            SelectMode::Edge,
            &options,
        )
        .unwrap();
    assert_eq!(half.faces.len(), 8);
    assert!(half.edges.contains(&[0, 1]));
    // Sharp edges delimit only when asked.
    mesh.set_seams(seam.iter().copied(), false).unwrap();
    mesh.set_sharp_edges(seam.iter().copied(), true).unwrap();
    let sharp = SelectLinkedOptions {
        delimit_seam: false,
        delimit_sharp: true,
        ..SelectLinkedOptions::default()
    };
    let half = mesh
        .select_linked(&MeshSelection::from_faces([3]), SelectMode::Face, &sharp)
        .unwrap();
    assert_eq!(
        half.faces,
        [2, 3, 6, 7, 10, 11, 14, 15].into_iter().collect()
    );
    let full = mesh
        .select_linked(&MeshSelection::from_faces([3]), SelectMode::Face, &options)
        .unwrap();
    assert_eq!(full.faces.len(), 16);

    // Normal delimit on a cube: 30 degrees isolates one side, 100 links all.
    let cube = Mesh::primitive(Primitive::Cube);
    let mut normal = SelectLinkedOptions {
        delimit_seam: false,
        delimit_normal: true,
        normal_angle: 30f32.to_radians(),
        ..SelectLinkedOptions::default()
    };
    let one = cube
        .select_linked(&MeshSelection::from_faces([0]), SelectMode::Face, &normal)
        .unwrap();
    assert_eq!(one.faces, [0].into_iter().collect());
    normal.normal_angle = 100f32.to_radians();
    let all = cube
        .select_linked(&MeshSelection::from_faces([0]), SelectMode::Face, &normal)
        .unwrap();
    assert_eq!(all.faces.len(), 6);
    normal.normal_angle = f32::NAN;
    assert!(
        cube.select_linked(&MeshSelection::from_faces([0]), SelectMode::Face, &normal)
            .is_err()
    );
    assert!(
        cube.select_linked(&MeshSelection::new(), SelectMode::Face, &options)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn boundary_loop_outlines_a_face_region() {
    let mesh = grid(4, 4);
    let region = MeshSelection::from_faces([5, 6, 9, 10]);
    let outline = mesh.select_boundary_loop(&region).unwrap();
    assert_eq!(outline.edges.len(), 8);
    assert!(outline.faces.is_empty());
    assert_eq!(outline.vertices.len(), 8);
    assert!(!outline.vertices.contains(&12));
    // A region on the mesh boundary includes the boundary edges.
    let corner = mesh
        .select_boundary_loop(&MeshSelection::from_faces([0]))
        .unwrap();
    assert_eq!(corner.edges.len(), 4);
    // A whole closed shell has no outline.
    let cube = Mesh::primitive(Primitive::Cube);
    assert!(
        cube.select_boundary_loop(&MeshSelection::from_faces(0..6))
            .unwrap()
            .edges
            .is_empty()
    );
    assert!(mesh.select_boundary_loop(&MeshSelection::new()).is_err());
}

#[test]
fn non_manifold_selection_finds_each_kind() {
    let options = SelectNonManifoldOptions::default();
    let cube = Mesh::primitive(Primitive::Cube);
    assert!(cube.select_non_manifold(&options).unwrap().is_empty());
    let mesh = grid(2, 2);
    let open = mesh.select_non_manifold(&options).unwrap();
    assert_eq!(open.edges.len(), 8);
    assert!(!open.vertices.contains(&4));

    // Bow tie: two triangles sharing only vertex 0, plus a loose vertex 5.
    let bow = Mesh::new(
        vec![
            Vec3::ZERO,
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(1.0, 0.0, -1.0),
            Vec3::new(-1.0, 0.0, -1.0),
            Vec3::new(-1.0, 0.0, 1.0),
            Vec3::new(5.0, 5.0, 5.0),
        ],
        vec![vec![0, 1, 2], vec![0, 3, 4]],
    );
    let only_vertices = SelectNonManifoldOptions {
        wire: false,
        boundaries: false,
        multi_face: false,
        non_contiguous: false,
        vertices: true,
    };
    let found = bow.select_non_manifold(&only_vertices).unwrap();
    assert_eq!(found.vertices, [0].into_iter().collect());
    assert!(found.edges.is_empty());
    let wire = SelectNonManifoldOptions {
        wire: true,
        vertices: false,
        ..only_vertices.clone()
    };
    assert_eq!(
        bow.select_non_manifold(&wire).unwrap().vertices,
        [5].into_iter().collect()
    );

    // Three quads on one edge, and two quads with opposite winding.
    let fin = Mesh::new(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(-1.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(0.0, 1.0, 1.0),
        ],
        vec![vec![0, 2, 3, 1], vec![0, 1, 5, 4], vec![0, 6, 7, 1]],
    );
    let multi = SelectNonManifoldOptions {
        multi_face: true,
        vertices: false,
        ..only_vertices.clone()
    };
    assert_eq!(
        fin.select_non_manifold(&multi).unwrap().edges,
        edges(&[[0, 1]])
    );
    let flipped = Mesh::new(
        grid(2, 1).positions,
        vec![vec![0, 1, 4, 3], vec![1, 4, 5, 2]],
    );
    let contiguity = SelectNonManifoldOptions {
        non_contiguous: true,
        vertices: false,
        ..only_vertices
    };
    assert_eq!(
        flipped.select_non_manifold(&contiguity).unwrap().edges,
        edges(&[[1, 4]])
    );
}

#[test]
fn select_similar_face_properties() {
    // Quads of area 1, 1 and 4, a triangle of area 0.5.
    let mut mesh = grid(2, 1);
    let big = Mesh::new(
        vec![
            Vec3::ZERO,
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(2.0, 0.0, -2.0),
            Vec3::new(0.0, 0.0, -2.0),
        ],
        vec![vec![0, 1, 2, 3]],
    );
    mesh.append(&big, Mat4::from_translation(Vec3::new(5.0, 0.0, 0.0)))
        .unwrap();
    let tri = Mesh::new(
        vec![
            Vec3::ZERO,
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, -1.0),
        ],
        vec![vec![0, 1, 2]],
    );
    mesh.append(&tri, Mat4::from_translation(Vec3::new(9.0, 0.0, 0.0)))
        .unwrap();
    let pick = MeshSelection::from_faces([0]);
    let mut options = SelectSimilarOptions::default();
    assert_eq!(options.kind, SimilarKind::FaceArea);
    let same = mesh.select_similar(&pick, &options).unwrap();
    assert_eq!(same.faces, [0, 1].into_iter().collect());
    options.compare = SimilarCompare::Greater;
    assert_eq!(
        mesh.select_similar(&pick, &options).unwrap().faces,
        [0, 1, 2].into_iter().collect()
    );
    options.compare = SimilarCompare::Less;
    assert_eq!(
        mesh.select_similar(&pick, &options).unwrap().faces,
        [0, 1, 3].into_iter().collect()
    );
    options.compare = SimilarCompare::Equal;
    options.threshold = 3.5;
    assert_eq!(mesh.select_similar(&pick, &options).unwrap().faces.len(), 4);
    let sides = SelectSimilarOptions {
        kind: SimilarKind::FaceSides,
        ..SelectSimilarOptions::default()
    };
    assert_eq!(
        mesh.select_similar(&MeshSelection::from_faces([3]), &sides)
            .unwrap()
            .faces,
        [3].into_iter().collect()
    );
    assert_eq!(
        mesh.select_similar(&pick, &sides).unwrap().faces,
        [0, 1, 2].into_iter().collect()
    );
    let perimeter = SelectSimilarOptions {
        kind: SimilarKind::FacePerimeter,
        ..SelectSimilarOptions::default()
    };
    assert_eq!(
        mesh.select_similar(&MeshSelection::from_faces([2]), &perimeter)
            .unwrap()
            .faces,
        [2].into_iter().collect()
    );

    // Normals on a cube: exact match, then within just over 90 degrees.
    let cube = Mesh::primitive(Primitive::Cube);
    let mut normal = SelectSimilarOptions {
        kind: SimilarKind::FaceNormal,
        ..SelectSimilarOptions::default()
    };
    assert_eq!(
        cube.select_similar(&MeshSelection::from_faces([0]), &normal)
            .unwrap()
            .faces,
        [0].into_iter().collect()
    );
    normal.threshold = 1.6;
    assert_eq!(
        cube.select_similar(&MeshSelection::from_faces([0]), &normal)
            .unwrap()
            .faces
            .len(),
        5
    );
    // Coplanar: two parallel grids, only the picked one's plane.
    let layers = joined(&grid(2, 2), &grid(2, 2), Vec3::new(0.0, 1.0, 0.0));
    let coplanar = SelectSimilarOptions {
        kind: SimilarKind::FaceCoplanar,
        ..SelectSimilarOptions::default()
    };
    let found = layers
        .select_similar(&MeshSelection::from_faces([5]), &coplanar)
        .unwrap();
    assert_eq!(found.faces, (4..8).collect());
    assert!(
        layers
            .select_similar(&MeshSelection::new(), &coplanar)
            .is_err()
    );
}

#[test]
fn select_similar_edge_and_vertex_properties() {
    // Edges along x have length 1, along z length 2.
    let mut mesh = grid_scaled(4, 4, 2.0);
    let along_x = MeshSelection::from_edges([[0, 1]]);
    for kind in [SimilarKind::EdgeLength, SimilarKind::EdgeDirection] {
        let options = SelectSimilarOptions {
            kind,
            ..SelectSimilarOptions::default()
        };
        let found = mesh.select_similar(&along_x, &options).unwrap();
        assert_eq!(found.edges.len(), 20, "{kind:?}");
        assert!(found.edges.iter().all(|&[a, b]| b == a + 1));
    }
    let faces = SelectSimilarOptions {
        kind: SimilarKind::EdgeFaceCount,
        ..SelectSimilarOptions::default()
    };
    assert_eq!(
        mesh.select_similar(&along_x, &faces).unwrap().edges.len(),
        16
    );
    assert_eq!(
        mesh.select_similar(&MeshSelection::from_edges([[6, 7]]), &faces)
            .unwrap()
            .edges
            .len(),
        24
    );
    mesh.set_seams([[6, 7], [17, 18]], true).unwrap();
    mesh.set_sharp_edges([[0, 1]], true).unwrap();
    let seam = SelectSimilarOptions {
        kind: SimilarKind::EdgeSeam,
        ..SelectSimilarOptions::default()
    };
    assert_eq!(
        mesh.select_similar(&MeshSelection::from_edges([[6, 7]]), &seam)
            .unwrap()
            .edges,
        edges(&[[6, 7], [17, 18]])
    );
    let sharp = SelectSimilarOptions {
        kind: SimilarKind::EdgeSharp,
        ..SelectSimilarOptions::default()
    };
    assert_eq!(
        mesh.select_similar(&along_x, &sharp).unwrap().edges,
        edges(&[[0, 1]])
    );

    let corner = MeshSelection::from_vertices([0]);
    for kind in [SimilarKind::VertexEdgeCount, SimilarKind::VertexFaceCount] {
        let options = SelectSimilarOptions {
            kind,
            ..SelectSimilarOptions::default()
        };
        let found = mesh.select_similar(&corner, &options).unwrap();
        assert_eq!(found.vertices, [0, 4, 20, 24].into_iter().collect());
        let greater = SelectSimilarOptions {
            compare: SimilarCompare::Greater,
            ..options
        };
        assert_eq!(
            mesh.select_similar(&corner, &greater)
                .unwrap()
                .vertices
                .len(),
            25
        );
    }
    let cube = Mesh::primitive(Primitive::Cube);
    let normal = SelectSimilarOptions {
        kind: SimilarKind::VertexNormal,
        ..SelectSimilarOptions::default()
    };
    assert_eq!(
        cube.select_similar(&MeshSelection::from_vertices([0]), &normal)
            .unwrap()
            .vertices,
        [0].into_iter().collect()
    );
    let bad = SelectSimilarOptions {
        threshold: -1.0,
        ..normal
    };
    assert!(
        cube.select_similar(&MeshSelection::from_vertices([0]), &bad)
            .is_err()
    );
}

#[test]
fn shortest_path_between_vertices_edges_and_faces() {
    let mesh = grid(4, 4);
    let options = ShortestPathOptions::default();
    let path = mesh
        .shortest_path(MeshElement::Vertex(0), MeshElement::Vertex(24), &options)
        .unwrap();
    assert_eq!(path.vertices.len(), 9);
    assert_eq!(path.edges.len(), 8);
    assert!(path.vertices.contains(&0) && path.vertices.contains(&24));
    // The path is a connected chain of mesh edges.
    let all: BTreeSet<_> = mesh.edges().into_iter().collect();
    assert!(path.edges.iter().all(|e| all.contains(e)));
    // Deterministic, and the topological metric agrees on a regular grid.
    for _ in 0..3 {
        assert_eq!(
            mesh.shortest_path(MeshElement::Vertex(0), MeshElement::Vertex(24), &options)
                .unwrap(),
            path
        );
    }
    let topology = ShortestPathOptions {
        metric: PathMetric::Topology,
    };
    let steps = mesh
        .shortest_path(MeshElement::Vertex(0), MeshElement::Vertex(24), &topology)
        .unwrap();
    assert_eq!(steps.vertices.len(), 9);
    // A straight run along the bottom row.
    let row = mesh
        .shortest_path(MeshElement::Vertex(0), MeshElement::Vertex(4), &options)
        .unwrap();
    assert_eq!(row.vertices, (0..5).collect());

    let edge_path = mesh
        .shortest_path(
            MeshElement::Edge([0, 1]),
            MeshElement::Edge([3, 4]),
            &options,
        )
        .unwrap();
    assert_eq!(edge_path.edges, edges(&[[0, 1], [1, 2], [2, 3], [3, 4]]));
    let face_path = mesh
        .shortest_path(MeshElement::Face(0), MeshElement::Face(15), &options)
        .unwrap();
    assert_eq!(face_path.faces.len(), 7);
    let same = mesh
        .shortest_path(MeshElement::Face(5), MeshElement::Face(5), &options)
        .unwrap();
    assert_eq!(same.faces, [5].into_iter().collect());

    let two = joined(&grid(1, 1), &grid(1, 1), Vec3::new(5.0, 0.0, 0.0));
    assert!(
        two.shortest_path(MeshElement::Vertex(0), MeshElement::Vertex(5), &options)
            .is_err()
    );
    assert!(
        mesh.shortest_path(MeshElement::Vertex(0), MeshElement::Face(1), &options)
            .is_err()
    );
    assert!(
        mesh.shortest_path(MeshElement::Vertex(0), MeshElement::Vertex(99), &options)
            .is_err()
    );
    assert!(
        mesh.shortest_path(
            MeshElement::Edge([0, 6]),
            MeshElement::Edge([0, 1]),
            &options
        )
        .is_err()
    );
}

#[test]
fn selection_options_round_trip_through_serde() {
    let similar = SelectSimilarOptions {
        kind: SimilarKind::EdgeDirection,
        compare: SimilarCompare::Less,
        threshold: 0.25,
    };
    let text = serde_json::to_string(&similar).unwrap();
    assert!(text.contains("edge_direction") && text.contains("less"));
    assert_eq!(
        serde_json::from_str::<SelectSimilarOptions>(&text).unwrap(),
        similar
    );
    assert_eq!(
        serde_json::from_str::<SelectSimilarOptions>("{}").unwrap(),
        SelectSimilarOptions::default()
    );
    let linked = SelectLinkedOptions {
        delimit_seam: false,
        delimit_sharp: true,
        delimit_normal: true,
        normal_angle: 0.5,
    };
    let text = serde_json::to_string(&linked).unwrap();
    assert_eq!(
        serde_json::from_str::<SelectLinkedOptions>(&text).unwrap(),
        linked
    );
    assert!(SelectLinkedOptions::default().delimit_seam);
    let manifold = SelectNonManifoldOptions {
        wire: false,
        ..SelectNonManifoldOptions::default()
    };
    let text = serde_json::to_string(&manifold).unwrap();
    assert_eq!(
        serde_json::from_str::<SelectNonManifoldOptions>(&text).unwrap(),
        manifold
    );
    let path = ShortestPathOptions {
        metric: PathMetric::Topology,
    };
    let text = serde_json::to_string(&path).unwrap();
    assert!(text.contains("topology"));
    assert_eq!(
        serde_json::from_str::<ShortestPathOptions>(&text).unwrap(),
        path
    );
    assert_eq!(SimilarKind::VertexNormal.mode(), SelectMode::Vertex);
}

#[test]
fn edge_loop_runs_pole_to_pole_on_a_sphere() {
    let sphere = Mesh::primitive(Primitive::Sphere);
    // A meridian from the north pole (valence 32) to the south pole.
    let meridian = sphere.select_edge_loop([0, 1]).unwrap();
    assert_eq!(meridian.edges.len(), 16);
    assert!(meridian.vertices.contains(&0));
    assert!(
        meridian
            .vertices
            .contains(&(sphere.positions.len() as u32 - 1))
    );
    // A latitude ring closes.
    let ring = sphere.select_edge_loop([1, 2]).unwrap();
    assert_eq!(ring.edges.len(), 32);
    // Delimited select linked in vertex mode walks faces.
    let mut mesh = grid(4, 4);
    mesh.set_seams([[2, 7], [7, 12], [12, 17], [17, 22]], true)
        .unwrap();
    let half = mesh
        .select_linked(
            &MeshSelection::from_vertices([0]),
            SelectMode::Vertex,
            &SelectLinkedOptions::default(),
        )
        .unwrap();
    assert_eq!(half.faces.len(), 8);
    assert_eq!(half.vertices.len(), 15);
}
