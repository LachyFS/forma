//! Knife cut and Bisect.
use std::collections::{BTreeMap, BTreeSet};
use supersolid_core::{
    BisectOptions, KnifeOptions, Mat4, Mesh, MeshSelection, Primitive, Vec2, Vec3,
};

// ----------------------------------------------------------------- helpers

/// The UV every corner should carry: a linear function of its position.
fn linear_uv(p: Vec3) -> Vec2 {
    Vec2::new(p.x + 0.5 * p.y, p.z - 0.25 * p.y)
}

/// The weight every vertex should carry: a linear function of its position.
fn linear_weight(p: Vec3) -> f32 {
    0.5 * p.x + 0.25 * p.y + 0.125 * p.z
}

/// Replace a mesh's attributes with one linear UV map and one linear weight
/// layer, so any correct interpolation reproduces them exactly.
fn with_linear_attributes(mut mesh: Mesh) -> Mesh {
    mesh.clear_attributes();
    mesh.add_uv_map("UVMap").unwrap();
    let uvs = mesh
        .faces
        .iter()
        .map(|f| {
            f.iter()
                .map(|&v| linear_uv(mesh.positions[v as usize]))
                .collect()
        })
        .collect();
    mesh.uv_map_mut("UVMap").unwrap().uvs = uvs;
    mesh.add_weight_layer("w", 0.0).unwrap();
    let weights = mesh.positions.iter().map(|&p| linear_weight(p)).collect();
    mesh.weight_layer_mut("w").unwrap().weights = weights;
    mesh.validate().unwrap();
    mesh
}

/// Every corner outside `skip` has the linear UV, every vertex the linear
/// weight.
fn assert_linear(mesh: &Mesh, skip: &BTreeSet<usize>) {
    let map = mesh.uv_map("UVMap").unwrap();
    assert_eq!(map.uvs.len(), mesh.faces.len());
    for (f, (uvs, face)) in map.uvs.iter().zip(&mesh.faces).enumerate() {
        assert_eq!(uvs.len(), face.len());
        if skip.contains(&f) {
            continue;
        }
        for (uv, &v) in uvs.iter().zip(face) {
            let p = mesh.positions[v as usize];
            assert!(
                uv.distance(linear_uv(p)) < 1e-4,
                "face {f}: {uv:?} at {p:?}"
            );
        }
    }
    let weights = &mesh.weight_layer("w").unwrap().weights;
    assert_eq!(weights.len(), mesh.positions.len());
    for (w, &p) in weights.iter().zip(&mesh.positions) {
        assert!((w - linear_weight(p)).abs() < 1e-4, "{w} at {p:?}");
    }
}

/// A planar grid on XZ (y = 0) of `nx` by `nz` unit quads facing +Y.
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

/// The L outline (x, y), counter-clockwise seen from +Z.
const L_OUTLINE: [(f32, f32); 6] = [
    (0.0, 0.0),
    (2.0, 0.0),
    (2.0, 1.0),
    (1.0, 1.0),
    (1.0, 2.0),
    (0.0, 2.0),
];

/// The L outline extruded from z = 0 to z = 1: a closed concave prism with
/// hexagonal ends.
fn l_prism() -> Mesh {
    let mut positions = Vec::new();
    for z in [0.0, 1.0] {
        positions.extend(L_OUTLINE.iter().map(|&(x, y)| Vec3::new(x, y, z)));
    }
    let mut faces = vec![(0..6).rev().collect::<Vec<u32>>(), (6..12).collect()];
    for k in 0..6 {
        let next = (k + 1) % 6;
        faces.push(vec![k, next, next + 6, k + 6]);
    }
    let mesh = with_linear_attributes(Mesh::new(positions, faces));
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
        assert_eq!(count, 1, "edge {a}->{b} used {count} times");
        assert_eq!(uses.get(&(b, a)), Some(&1), "edge {a}-{b} is open");
    }
}

/// No directed edge is used twice, and every face has area.
fn assert_consistent(mesh: &Mesh) {
    mesh.validate().unwrap();
    let mut seen = BTreeSet::new();
    for face in &mesh.faces {
        for (k, &a) in face.iter().enumerate() {
            assert!(seen.insert((a, face[(k + 1) % face.len()])));
        }
    }
}

fn signed_volume(mesh: &Mesh) -> f32 {
    let mut volume = 0.0;
    for face in &mesh.faces {
        let p0 = mesh.positions[face[0] as usize];
        for k in 1..face.len() - 1 {
            let p1 = mesh.positions[face[k] as usize];
            let p2 = mesh.positions[face[k + 1] as usize];
            volume += p0.dot(p1.cross(p2)) / 6.0;
        }
    }
    volume
}

/// Cap faces point along `normal` and carry finite UVs in the unit square.
fn assert_caps(mesh: &Mesh, caps: &BTreeSet<usize>, normal: Vec3) {
    let map = mesh.uv_map("UVMap").unwrap();
    for &f in caps {
        assert!(
            mesh.face_normal(f).dot(normal) > 0.99,
            "cap {f} faces inward"
        );
        for uv in &map.uvs[f] {
            assert!(uv.is_finite() && uv.min_element() >= -1e-6 && uv.max_element() <= 1.0 + 1e-6);
        }
    }
}

fn sizes(mesh: &Mesh, faces: &BTreeSet<usize>) -> Vec<usize> {
    let mut sizes: Vec<usize> = faces.iter().map(|&f| mesh.faces[f].len()).collect();
    sizes.sort_unstable();
    sizes
}

fn down() -> Vec3 {
    -Vec3::Y
}

fn knife(mesh: &mut Mesh, points: &[(f32, f32)]) -> MeshSelection {
    let path: Vec<Vec3> = points.iter().map(|&(x, z)| Vec3::new(x, 1.0, z)).collect();
    mesh.knife_cut(
        &MeshSelection::default(),
        &path,
        down(),
        &KnifeOptions::default(),
    )
    .unwrap()
}

// ------------------------------------------------------------------- knife

#[test]
fn knife_line_across_a_grid_splits_each_quad() {
    let mut mesh = grid(3, 1);
    let selection = knife(&mut mesh, &[(-0.5, -0.5), (3.5, -0.5)]);
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 12);
    assert_eq!(mesh.faces.len(), 6);
    assert!(mesh.faces.iter().all(|f| f.len() == 4));
    for p in &mesh.positions[8..] {
        assert!((p.z + 0.5).abs() < 1e-6 && p.y == 0.0);
    }
    assert_linear(&mesh, &BTreeSet::new());
    let expected: BTreeSet<[u32; 2]> = [[8, 9], [9, 10], [10, 11]].into();
    assert_eq!(selection.edges, expected);
    assert_eq!(selection.vertices, (8..12).collect());
    assert!(selection.faces.is_empty());
}

#[test]
fn knife_bend_inside_a_face_adds_an_interpolated_vertex() {
    let mut mesh = grid(2, 1);
    let selection = knife(&mut mesh, &[(-0.5, -0.2), (0.5, -0.8), (2.5, -0.2)]);
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 10);
    assert_eq!(mesh.faces.len(), 4);
    let bend = mesh
        .positions
        .iter()
        .position(|p| p.distance(Vec3::new(0.5, 0.0, -0.8)) < 1e-5)
        .unwrap() as u32;
    assert!(selection.vertices.contains(&bend));
    assert_eq!(selection.edges.len(), 3);
    assert_eq!(
        selection.edges.iter().filter(|e| e.contains(&bend)).count(),
        2
    );
    assert_linear(&mesh, &BTreeSet::new());
}

#[test]
fn knife_joins_snapped_corners_through_any_transform() {
    // Points snapped to vertices come back from world space with rounding
    // noise. A cut from corner to corner must work wherever the object is.
    let base = Mesh::primitive(Primitive::Cube);
    let corner = |x: f32, z: f32| Vec3::new(x, 1.0, z);
    let mut state = 7u32;
    let mut random = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as f32 / (1 << 24) as f32
    };
    for _ in 0..200 {
        let world = Mat4::from_translation(Vec3::new(random(), random(), random()) * 5.0)
            * Mat4::from_rotation_y(random() * 6.0)
            * Mat4::from_rotation_x(random() * 6.0)
            * Mat4::from_scale(Vec3::new(random(), random(), random()) * 3.0 + 0.1);
        let inverse = world.inverse();
        let seen = |p: Vec3| inverse.transform_point3(world.transform_point3(p));
        let mut mesh = base.clone();
        let path = [seen(corner(-1.0, -1.0)), seen(corner(1.0, 1.0))];
        let cut = mesh
            .knife_cut(
                &MeshSelection::default(),
                &path,
                down(),
                &KnifeOptions::default(),
            )
            .unwrap_or_else(|error| panic!("{world:?}: {error}"));
        assert_eq!((mesh.positions.len(), mesh.faces.len()), (8, 7));
        assert_eq!(cut.edges.len(), 1);
        // A vertex in the middle of the path is passed through, not doubled.
        let mut grid = with_linear_attributes(grid(2, 2));
        for p in &mut grid.positions {
            p.y = 1.0;
        }
        let path = [
            seen(corner(0.0, 0.0)),
            seen(corner(1.0, -1.0)),
            seen(corner(2.0, -2.0)),
        ];
        grid.knife_cut(
            &MeshSelection::default(),
            &path,
            down(),
            &KnifeOptions::default(),
        )
        .unwrap_or_else(|error| panic!("{world:?}: {error}"));
        assert_eq!((grid.positions.len(), grid.faces.len()), (9, 6));
    }
}

/// The axes of a viewer at `eye` looking at the origin: right, up, forward.
fn viewer(eye: Vec3) -> [Vec3; 3] {
    let forward = -eye.normalize();
    let right = forward.cross(Vec3::Y).normalize();
    [right, right.cross(forward), forward]
}

/// `p` as drawn by that viewer.
fn drawn(eye: Vec3, p: Vec3) -> Vec2 {
    let [right, up, forward] = viewer(eye);
    let d = p - eye;
    Vec2::new(d.dot(right), d.dot(up)) / d.dot(forward)
}

#[test]
fn knife_follows_the_drawn_line_in_perspective() {
    let eye = Vec3::new(3.2, 2.6, 4.5);
    let options = KnifeOptions {
        eye: Some(eye),
        ..KnifeOptions::default()
    };
    // A line drawn from a point on the front face to one on the top face, and
    // some way past both.
    let (a, b) = (
        drawn(eye, Vec3::new(-0.8, -0.6, 1.0)),
        drawn(eye, Vec3::new(0.6, 1.0, -0.7)),
    );
    let [right, up, forward] = viewer(eye);
    let clicked = |t: f32| {
        let at = a.lerp(b, t);
        eye + (forward + right * at.x + up * at.y) * 4.0
    };
    let (start, end) = (clicked(-1.0), clicked(2.0));
    let mut mesh = with_linear_attributes(Mesh::primitive(Primitive::Cube));
    let cut = mesh
        .knife_cut(&MeshSelection::default(), &[start, end], -eye, &options)
        .unwrap();
    assert_consistent(&mesh);
    assert_linear(&mesh, &BTreeSet::new());
    assert!(cut.edges.len() >= 2, "{cut:?}");
    for &v in &cut.vertices {
        let q = drawn(eye, mesh.positions[v as usize]);
        let off = (q - a).perp_dot((b - a).normalize());
        assert!(off.abs() < 1.0e-5, "vertex {v} is {off} off the line");
    }
    assert!(
        cut.vertices.iter().any(|&v| {
            let p = mesh.positions[v as usize];
            p.y == 1.0 && p.z == 1.0 && (p.x - 0.896).abs() < 1.0e-3
        }),
        "the cut crosses the top front edge where the line does"
    );
}

#[test]
fn knife_cuts_sides_that_only_perspective_shows() {
    // Looking along -Z from the left of a cube: its -X side is visible, though
    // edge-on to the view direction.
    let eye = Vec3::new(-4.0, 0.0, 5.0);
    let path = [Vec3::new(-1.5, 0.2, -1.0), Vec3::new(1.5, 0.2, 1.0)];
    let run = |eye: Option<Vec3>| {
        let mut mesh = Mesh::primitive(Primitive::Cube);
        let options = KnifeOptions {
            eye,
            ..KnifeOptions::default()
        };
        mesh.knife_cut(&MeshSelection::default(), &path, -Vec3::Z, &options)
            .unwrap();
        assert_consistent(&mesh);
        mesh
    };
    assert_eq!(run(None).faces.len(), 7);
    let mesh = run(Some(eye));
    assert_eq!(mesh.faces.len(), 8);
    // The cut runs around the left side, not only across the front.
    assert!(
        mesh.positions[8..]
            .iter()
            .any(|p| (p.x + 1.0).abs() < 1.0e-6 && (p.z + 1.0).abs() < 1.0e-6)
    );
    // Behind the viewer there is nothing to draw on.
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let options = KnifeOptions {
        eye: Some(eye),
        ..KnifeOptions::default()
    };
    let behind = [path[0], Vec3::new(0.0, 0.0, 6.0)];
    assert!(
        mesh.knife_cut(&MeshSelection::default(), &behind, -Vec3::Z, &options)
            .is_err()
    );
    assert_eq!(mesh, Mesh::primitive(Primitive::Cube));
}

#[test]
fn knife_cuts_a_floor_that_passes_under_the_viewer() {
    let mut floor = grid(1, 1);
    for p in &mut floor.positions {
        *p = Vec3::new((p.x - 0.5) * 20.0, 0.0, (p.z + 0.5) * 20.0);
    }
    let eye = Vec3::new(0.0, 2.0, 0.0);
    let options = KnifeOptions {
        eye: Some(eye),
        ..KnifeOptions::default()
    };
    // Straight across, 6 units ahead of the viewer.
    let path = [Vec3::new(-12.0, 0.0, -6.0), Vec3::new(12.0, 0.0, -6.0)];
    let looking = Vec3::new(0.0, -0.3, -1.0);
    floor
        .knife_cut(&MeshSelection::default(), &path, looking, &options)
        .unwrap();
    assert_consistent(&floor);
    assert_eq!(floor.faces.len(), 2);
    for p in &floor.positions[4..] {
        assert!(
            p.distance(Vec3::new(p.x.signum() * 10.0, 0.0, -6.0)) < 1.0e-4,
            "{p}"
        );
    }
}

#[test]
fn knife_closed_loop_rings_a_vertex() {
    let mut mesh = grid(2, 2);
    let square = [
        (0.5, -0.5),
        (1.5, -0.5),
        (1.5, -1.5),
        (0.5, -1.5),
        (0.5, -0.5),
    ];
    let selection = knife(&mut mesh, &square);
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 9 + 4 + 4);
    assert_eq!(mesh.faces.len(), 8);
    assert_eq!(selection.edges.len(), 8);
    assert_eq!(selection.vertices.len(), 8);
    // Every new vertex has two new edges: the cut is one closed loop.
    for &v in &selection.vertices {
        assert_eq!(selection.edges.iter().filter(|e| e.contains(&v)).count(), 2);
    }
    assert_linear(&mesh, &BTreeSet::new());
}

#[test]
fn knife_through_vertices_snaps_to_them() {
    let mut mesh = grid(2, 2);
    let selection = knife(&mut mesh, &[(-0.5, 0.5), (2.5, -2.5)]);
    assert_consistent(&mesh);
    assert_eq!(mesh.positions.len(), 9);
    assert_eq!(mesh.faces.len(), 6);
    let expected: BTreeSet<[u32; 2]> = [[0, 4], [4, 8]].into();
    assert_eq!(selection.edges, expected);
    assert_linear(&mesh, &BTreeSet::new());
}

#[test]
fn knife_drops_ends_inside_faces() {
    let mut mesh = grid(2, 1);
    // Starts inside the first quad, so only the second one is cut through.
    knife(&mut mesh, &[(0.5, -0.5), (2.5, -0.5)]);
    assert_consistent(&mesh);
    assert_eq!(mesh.faces.len(), 3);
    assert_eq!(mesh.positions.len(), 8);
    // The first quad shares the new vertex on its edge.
    assert_eq!(mesh.faces[0].len(), 5);
    assert_linear(&mesh, &BTreeSet::new());
}

#[test]
fn knife_splits_a_concave_face_into_three() {
    let positions = L_OUTLINE
        .iter()
        .map(|&(x, y)| Vec3::new(x, 0.0, -y))
        .collect();
    let mut mesh = with_linear_attributes(Mesh::new(positions, vec![(0..6).collect()]));
    assert!(mesh.face_normal(0).y > 0.0);
    // The line x + y = 2.5 crosses both arms of the L.
    let selection = knife(&mut mesh, &[(0.0, -2.5), (2.5, 0.0)]);
    assert_consistent(&mesh);
    assert_eq!(mesh.faces.len(), 3);
    assert_eq!(mesh.positions.len(), 10);
    assert_eq!(selection.edges.len(), 2);
    let mut sizes: Vec<usize> = mesh.faces.iter().map(Vec::len).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [3, 3, 8]);
    assert_linear(&mesh, &BTreeSet::new());
}

#[test]
fn knife_cuts_only_visible_faces_unless_cutting_through() {
    let mut two = grid(1, 1);
    two.append(
        &grid(1, 1),
        Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
    )
    .unwrap();
    let two = with_linear_attributes(two);
    let path = [Vec3::new(-0.5, 5.0, -0.5), Vec3::new(1.5, 5.0, -0.5)];
    let mut visible = two.clone();
    visible
        .knife_cut(
            &MeshSelection::default(),
            &path,
            down(),
            &KnifeOptions::default(),
        )
        .unwrap();
    assert_consistent(&visible);
    assert_eq!(visible.faces.len(), 3);
    assert_eq!(visible.faces[0].len(), 4);
    assert!(visible.positions[8..].iter().all(|p| p.y == 1.0));
    let mut through = two.clone();
    let options = KnifeOptions {
        cut_through: true,
        ..KnifeOptions::default()
    };
    through
        .knife_cut(&MeshSelection::default(), &path, down(), &options)
        .unwrap();
    assert_eq!(through.faces.len(), 4);
    assert_linear(&through, &BTreeSet::new());

    // A cube seen along -Z: only the front face is cut, the sides are edge-on
    // and get the new vertices on their edges, so the cube stays closed.
    let cube = with_linear_attributes(Mesh::primitive(Primitive::Cube));
    assert!(signed_volume(&cube) > 0.0);
    let line = [Vec3::new(-2.0, 0.3, 5.0), Vec3::new(2.0, 0.3, 5.0)];
    let mut front = cube.clone();
    let selection = front
        .knife_cut(
            &MeshSelection::default(),
            &line,
            -Vec3::Z,
            &KnifeOptions::default(),
        )
        .unwrap();
    assert_consistent(&front);
    assert_closed_manifold(&front);
    assert_eq!((front.positions.len(), front.faces.len()), (10, 7));
    assert_eq!(selection.edges.len(), 1);
    assert_linear(&front, &BTreeSet::new());
    let mut both = cube.clone();
    let selection = both
        .knife_cut(&MeshSelection::default(), &line, -Vec3::Z, &options)
        .unwrap();
    assert_closed_manifold(&both);
    assert_consistent(&both);
    assert_eq!((both.positions.len(), both.faces.len()), (12, 8));
    assert_eq!(selection.edges.len(), 2);
    assert!((signed_volume(&both) - 8.0).abs() < 1e-4);
}

#[test]
fn knife_only_selected_cuts_the_selection() {
    let mut mesh = grid(3, 1);
    let path = [Vec3::new(-0.5, 1.0, -0.5), Vec3::new(3.5, 1.0, -0.5)];
    let options = KnifeOptions {
        only_selected: true,
        ..KnifeOptions::default()
    };
    let selection = mesh
        .knife_cut(&MeshSelection::from_faces([1]), &path, down(), &options)
        .unwrap();
    assert_consistent(&mesh);
    assert_eq!(mesh.faces.len(), 4);
    assert_eq!(mesh.positions.len(), 10);
    assert_eq!((mesh.faces[0].len(), mesh.faces[2].len()), (5, 5));
    assert_eq!(selection.edges.len(), 1);
    assert_linear(&mesh, &BTreeSet::new());
}

#[test]
fn knife_rejects_bad_input_atomically() {
    let mut mesh = grid(2, 1);
    let before = mesh.clone();
    let none = MeshSelection::default();
    let line = [Vec3::new(-0.5, 1.0, -0.5), Vec3::new(2.5, 1.0, -0.5)];
    let default = KnifeOptions::default();
    let selected = KnifeOptions {
        only_selected: true,
        ..default.clone()
    };
    let cases: Vec<(Vec<Vec3>, Vec3, &KnifeOptions, MeshSelection)> = vec![
        (vec![line[0]], down(), &default, none.clone()),
        (vec![line[0], Vec3::NAN], down(), &default, none.clone()),
        (
            vec![line[0], Vec3::splat(1e9)],
            down(),
            &default,
            none.clone(),
        ),
        (line.to_vec(), Vec3::ZERO, &default, none.clone()),
        (line.to_vec(), Vec3::INFINITY, &default, none.clone()),
        // Seen along X the path has no length.
        (line.to_vec(), Vec3::X, &default, none.clone()),
        // Misses the mesh.
        (
            vec![Vec3::new(5.0, 0.0, 5.0), Vec3::new(6.0, 0.0, 5.0)],
            down(),
            &default,
            none.clone(),
        ),
        // Inside one face only.
        (
            vec![Vec3::new(0.2, 0.0, -0.5), Vec3::new(0.8, 0.0, -0.5)],
            down(),
            &default,
            none.clone(),
        ),
        // Seen from below, every face is a back face.
        (line.to_vec(), Vec3::Y, &default, none.clone()),
        (line.to_vec(), down(), &selected, none.clone()),
        (
            line.to_vec(),
            down(),
            &default,
            MeshSelection::from_faces([7]),
        ),
    ];
    for (path, view, options, selection) in cases {
        assert!(
            mesh.knife_cut(&selection, &path, view, options).is_err(),
            "{path:?} {view:?}"
        );
        assert_eq!(mesh, before);
    }
    // A path that crosses itself inside a face.
    let zigzag = [(-0.5, -0.2), (0.8, -0.8), (0.8, -0.2), (-0.5, -0.8)];
    let path: Vec<Vec3> = zigzag.iter().map(|&(x, z)| Vec3::new(x, 1.0, z)).collect();
    assert!(mesh.knife_cut(&none, &path, down(), &default).is_err());
    assert_eq!(mesh, before);
}

// ------------------------------------------------------------------ bisect

fn bisect(
    mesh: &mut Mesh,
    point: Vec3,
    normal: Vec3,
    clear_inner: bool,
    clear_outer: bool,
    fill: bool,
) -> MeshSelection {
    let options = BisectOptions {
        clear_inner,
        clear_outer,
        fill,
        ..BisectOptions::default()
    };
    mesh.bisect(&MeshSelection::default(), point, normal, &options)
        .unwrap()
}

#[test]
fn bisect_cube_without_clearing_splits_the_sides() {
    let mut mesh = with_linear_attributes(Mesh::primitive(Primitive::Cube));
    let selection = bisect(
        &mut mesh,
        Vec3::new(0.25, 0.0, 0.0),
        Vec3::X,
        false,
        false,
        false,
    );
    assert_consistent(&mesh);
    assert_closed_manifold(&mesh);
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (12, 10));
    assert!(
        mesh.positions[8..]
            .iter()
            .all(|p| (p.x - 0.25).abs() < 1e-6)
    );
    assert_eq!(selection.edges.len(), 4);
    assert_eq!(selection.vertices, (8..12).collect());
    assert!(selection.faces.is_empty());
    assert_linear(&mesh, &BTreeSet::new());
    assert!((signed_volume(&mesh) - 8.0).abs() < 1e-4);
}

#[test]
fn bisect_cube_clear_and_fill_closes_each_half() {
    let cube = with_linear_attributes(Mesh::primitive(Primitive::Cube));
    for (inner, outer, volume, normal) in [
        (false, true, 2.0 * 2.0 * 1.25, Vec3::X),
        (true, false, 2.0 * 2.0 * 0.75, -Vec3::X),
    ] {
        let mut mesh = cube.clone();
        let selection = bisect(
            &mut mesh,
            Vec3::new(0.25, 0.0, 0.0),
            Vec3::X,
            inner,
            outer,
            true,
        );
        assert_consistent(&mesh);
        assert_closed_manifold(&mesh);
        assert_eq!((mesh.positions.len(), mesh.faces.len()), (8, 6));
        assert!((signed_volume(&mesh) - volume).abs() < 1e-4);
        assert_eq!(selection.faces.len(), 1);
        assert_eq!(sizes(&mesh, &selection.faces), [4]);
        assert_eq!(selection.edges.len(), 4);
        assert_caps(&mesh, &selection.faces, normal);
        assert_linear(&mesh, &selection.faces);
    }
}

#[test]
fn bisect_sphere_caps_on_and_between_vertex_rings() {
    let sphere = with_linear_attributes(Mesh::primitive(Primitive::Sphere));
    for height in [0.0, 0.3] {
        let mut mesh = sphere.clone();
        let selection = bisect(
            &mut mesh,
            Vec3::new(0.0, height, 0.0),
            Vec3::Y,
            false,
            true,
            true,
        );
        assert_consistent(&mesh);
        assert_closed_manifold(&mesh);
        assert_eq!(sizes(&mesh, &selection.faces), [32]);
        assert_caps(&mesh, &selection.faces, Vec3::Y);
        assert!(mesh.positions.iter().all(|p| p.y <= height + 1e-4));
        assert!(signed_volume(&mesh) > 0.0);
        assert_linear(&mesh, &selection.faces);
    }
}

#[test]
fn bisect_torus_through_its_axis_caps_two_loops() {
    let torus = with_linear_attributes(Mesh::primitive(Primitive::Torus));
    // On the plane x = 0 lie two rings of 16 vertices. At x = 0.1 the cut
    // also crosses two edges around each tube, giving 18-gons.
    for (offset, cap) in [(0.0, 16), (0.1, 18)] {
        let mut mesh = torus.clone();
        let selection = bisect(
            &mut mesh,
            Vec3::new(offset, 0.0, 0.0),
            Vec3::X,
            false,
            true,
            true,
        );
        assert_consistent(&mesh);
        assert_closed_manifold(&mesh);
        assert_eq!(sizes(&mesh, &selection.faces), [cap, cap]);
        assert_caps(&mesh, &selection.faces, Vec3::X);
        assert!(signed_volume(&mesh) > 0.0);
        assert_linear(&mesh, &selection.faces);
    }
}

#[test]
fn bisect_torus_across_its_hole_triangulates_an_annulus() {
    let mut mesh = with_linear_attributes(Mesh::primitive(Primitive::Torus));
    let selection = bisect(&mut mesh, Vec3::ZERO, Vec3::Y, false, true, true);
    assert_consistent(&mesh);
    assert_closed_manifold(&mesh);
    // 48 outer and 48 inner ring vertices joined by one bridge.
    assert_eq!(selection.faces.len(), 96);
    assert!(sizes(&mesh, &selection.faces).iter().all(|&n| n == 3));
    assert_caps(&mesh, &selection.faces, Vec3::Y);
    assert!(signed_volume(&mesh) > 0.0);
    assert_linear(&mesh, &selection.faces);
}

#[test]
fn bisect_concave_prism_crossed_twice() {
    let point = Vec3::new(1.25, 1.25, 0.0);
    let normal = Vec3::new(1.0, 1.0, 0.0);
    let mut split = l_prism();
    bisect(&mut split, point, normal, false, false, false);
    assert_consistent(&split);
    assert_closed_manifold(&split);
    // Each hexagonal end splits into three pieces; four sides split in two.
    assert_eq!(split.faces.len(), 8 + 2 * 2 + 4);
    assert_linear(&split, &BTreeSet::new());

    let mut mesh = l_prism();
    let selection = bisect(&mut mesh, point, normal, false, true, true);
    assert_consistent(&mesh);
    assert_closed_manifold(&mesh);
    assert_eq!(sizes(&mesh, &selection.faces), [4, 4]);
    assert_caps(&mesh, &selection.faces, normal.normalize());
    assert!((signed_volume(&mesh) - 2.75).abs() < 1e-4);
    assert_linear(&mesh, &selection.faces);
}

#[test]
fn bisect_selection_limits_the_cut() {
    let mut mesh = grid(3, 1);
    let options = BisectOptions {
        clear_outer: true,
        ..BisectOptions::default()
    };
    let selection = mesh
        .bisect(
            &MeshSelection::from_faces([0, 1]),
            Vec3::new(0.5, 0.0, 0.0),
            Vec3::X,
            &options,
        )
        .unwrap();
    mesh.validate().unwrap();
    // Faces 0 and 1 lose their parts beyond x = 0.5; face 2 stays.
    assert_eq!(mesh.faces.len(), 2);
    assert!(
        mesh.faces
            .iter()
            .any(|f| f.len() == 4 && f.iter().all(|&v| mesh.positions[v as usize].x >= 2.0))
    );
    assert_eq!(selection.edges.len(), 1);
    assert_linear(&mesh, &BTreeSet::new());

    let mut mesh = grid(3, 1);
    let before = mesh.clone();
    let result = mesh.bisect(
        &MeshSelection::from_faces([0]),
        Vec3::new(1.5, 0.0, 0.0),
        Vec3::X,
        &BisectOptions::default(),
    );
    assert!(result.is_err());
    assert_eq!(mesh, before);
}

#[test]
fn bisect_threshold_treats_near_vertices_as_on_the_plane() {
    let mut mesh = grid(2, 1);
    let options = BisectOptions {
        threshold: 0.01,
        ..BisectOptions::default()
    };
    let selection = mesh
        .bisect(
            &MeshSelection::default(),
            Vec3::new(1.005, 0.0, 0.0),
            Vec3::X,
            &options,
        )
        .unwrap();
    // The middle edge counts as the cut: nothing is split.
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (6, 2));
    assert_eq!(selection.edges, [[1, 4]].into());
    let mut tight = grid(2, 1);
    tight
        .bisect(
            &MeshSelection::default(),
            Vec3::new(1.005, 0.0, 0.0),
            Vec3::X,
            &BisectOptions::default(),
        )
        .unwrap();
    assert_eq!((tight.positions.len(), tight.faces.len()), (8, 3));
}

#[test]
fn bisect_rejects_bad_input_atomically() {
    let mut mesh = with_linear_attributes(Mesh::primitive(Primitive::Cube));
    let before = mesh.clone();
    let all = MeshSelection::default();
    let default = BisectOptions::default();
    let with = |f: fn(&mut BisectOptions)| {
        let mut options = BisectOptions::default();
        f(&mut options);
        options
    };
    let cases = [
        (Vec3::ZERO, Vec3::ZERO, default.clone(), all.clone()),
        (Vec3::ZERO, Vec3::NAN, default.clone(), all.clone()),
        (Vec3::NAN, Vec3::X, default.clone(), all.clone()),
        (Vec3::splat(1e9), Vec3::X, default.clone(), all.clone()),
        (
            Vec3::ZERO,
            Vec3::X,
            with(|o| o.threshold = -1.0),
            all.clone(),
        ),
        (
            Vec3::ZERO,
            Vec3::X,
            with(|o| o.threshold = f32::NAN),
            all.clone(),
        ),
        (Vec3::ZERO, Vec3::X, with(|o| o.fill = true), all.clone()),
        (
            Vec3::ZERO,
            Vec3::X,
            with(|o| {
                o.fill = true;
                o.clear_inner = true;
                o.clear_outer = true;
            }),
            all.clone(),
        ),
        // Misses the cube.
        (
            Vec3::new(5.0, 0.0, 0.0),
            Vec3::X,
            default.clone(),
            all.clone(),
        ),
        // Would remove everything.
        (
            Vec3::new(-5.0, 0.0, 0.0),
            Vec3::X,
            with(|o| o.clear_outer = true),
            all.clone(),
        ),
        // Vertices only, and a missing face.
        (
            Vec3::ZERO,
            Vec3::X,
            default.clone(),
            MeshSelection::from_vertices([0]),
        ),
        (
            Vec3::ZERO,
            Vec3::X,
            default.clone(),
            MeshSelection::from_faces([6]),
        ),
    ];
    for (point, normal, options, selection) in cases {
        assert!(
            mesh.bisect(&selection, point, normal, &options).is_err(),
            "{point:?} {normal:?} {options:?}"
        );
        assert_eq!(mesh, before);
    }
}

#[test]
fn options_round_trip_through_serde() {
    let knife = KnifeOptions {
        cut_through: true,
        only_selected: true,
        eye: Some(Vec3::new(1.0, 2.0, 3.0)),
    };
    let text = serde_json::to_string(&knife).unwrap();
    assert_eq!(serde_json::from_str::<KnifeOptions>(&text).unwrap(), knife);
    assert_eq!(
        serde_json::from_str::<KnifeOptions>("{}").unwrap(),
        KnifeOptions::default()
    );
    let bisect = BisectOptions {
        clear_inner: true,
        clear_outer: false,
        fill: true,
        threshold: 0.5,
    };
    let text = serde_json::to_string(&bisect).unwrap();
    assert_eq!(
        serde_json::from_str::<BisectOptions>(&text).unwrap(),
        bisect
    );
    let defaults: BisectOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(defaults, BisectOptions::default());
    assert_eq!(defaults.threshold, 1.0e-4);
    assert!(!defaults.fill && !defaults.clear_inner && !defaults.clear_outer);
}

#[test]
fn bisect_through_vertices_and_along_edges_keeps_seams() {
    // The diagonal plane x + y = 0 holds two vertical cube edges, so the
    // top and bottom are split corner to corner without new vertices.
    let mut mesh = with_linear_attributes(Mesh::primitive(Primitive::Cube));
    let normal = Vec3::new(1.0, 1.0, 0.0);
    let selection = bisect(&mut mesh, Vec3::ZERO, normal, false, true, true);
    assert_consistent(&mesh);
    assert_closed_manifold(&mesh);
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (6, 5));
    assert_eq!(sizes(&mesh, &selection.faces), [4]);
    assert_caps(&mesh, &selection.faces, normal.normalize());
    assert!((signed_volume(&mesh) - 4.0).abs() < 1e-4);
    assert_linear(&mesh, &selection.faces);

    // A seam on a split edge stays on both halves; the cut itself is not a
    // seam.
    let mut mesh = with_linear_attributes(Mesh::primitive(Primitive::Cube));
    let crossing = mesh
        .edges()
        .into_iter()
        .find(|&[a, b]| mesh.positions[a as usize].x != mesh.positions[b as usize].x)
        .unwrap();
    mesh.set_seams([crossing], true).unwrap();
    bisect(&mut mesh, Vec3::ZERO, Vec3::X, false, false, false);
    let [a, b] = crossing.map(|v| mesh.positions[v as usize]);
    let middle = (8..mesh.positions.len() as u32)
        .find(|&v| mesh.positions[v as usize].distance((a + b) * 0.5) < 1e-6)
        .unwrap();
    let expected: BTreeSet<[u32; 2]> = [
        [crossing[0].min(middle), crossing[0].max(middle)],
        [crossing[1].min(middle), crossing[1].max(middle)],
    ]
    .into();
    assert_eq!(mesh.attributes.seams, expected);
}

#[test]
fn bisect_fill_leaves_open_outlines_open() {
    let mut mesh = grid(2, 1);
    let selection = bisect(
        &mut mesh,
        Vec3::new(0.5, 0.0, 0.0),
        Vec3::X,
        false,
        true,
        true,
    );
    mesh.validate().unwrap();
    assert!(selection.faces.is_empty());
    assert_eq!((mesh.positions.len(), mesh.faces.len()), (4, 1));
    assert_linear(&mesh, &BTreeSet::new());
}
