use supersolid_core::{Mesh, Vec3};

#[test]
fn mixed_faces_preserve_diagonals_winding_and_polygon_indices() {
    let mut mesh = Mesh {
        positions: vec![
            Vec3::new(0., 0., 0.),
            Vec3::new(1., 0., 0.),
            Vec3::new(1., 1., 0.),
            Vec3::new(0.5, 0.25, 0.),
            Vec3::new(0., 1., 0.),
        ],
        faces: vec![
            vec![0, 1, 2, 3, 4], // Concave polygon.
            vec![0, 1, 2],
            vec![0, 1, 2, 4],
            vec![4, 3, 2, 1, 0], // Reversed winding after smaller faces.
        ],
        groups: Vec::new(),
        ..Default::default()
    };
    let expected = vec![
        ([1, 2, 3], 0),
        ([0, 1, 3], 0),
        ([0, 3, 4], 0),
        ([0, 1, 2], 1),
        ([4, 0, 1], 2),
        ([1, 2, 4], 2),
        ([0, 4, 3], 3),
        ([3, 2, 1], 3),
        ([3, 1, 0], 3),
    ];
    let original = mesh.positions.clone();
    for axis in 0..3 {
        // Exercise all projection axes, including translation away from origin.
        mesh.positions = original
            .iter()
            .map(|p| {
                let p = match axis {
                    0 => Vec3::new(0., p.x, p.y),
                    1 => Vec3::new(p.y, 0., p.x),
                    _ => *p,
                };
                p + Vec3::splat(10_000.)
            })
            .collect();
        mesh.validate().unwrap();
        assert_eq!(mesh.triangles_with_faces(), expected);
        assert_eq!(
            mesh.triangles(),
            expected
                .iter()
                .map(|&(triangle, _)| triangle)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn failed_faces_do_not_publish_partial_or_previous_triangles() {
    let mesh = Mesh {
        positions: vec![
            Vec3::new(0., 0., 0.),
            Vec3::new(2., 0., 0.),
            Vec3::new(2., 2., 0.),
            Vec3::new(0., 2., 0.),
            Vec3::new(0., 0., 0.),
        ],
        faces: vec![
            vec![0, 1, 2, 3],
            vec![],
            vec![0, 1],
            vec![0, 1, 99],
            vec![0, 1, 99, 3],
            vec![0, 1, 2, 3, 4], // Clips an ear, then fails at the repeated point.
            vec![0, 0, 0, 0],    // Zero projected area.
            vec![0, 2, 3],
        ],
        groups: Vec::new(),
        ..Default::default()
    };
    assert_eq!(
        mesh.triangles_with_faces(),
        vec![([3, 0, 1], 0), ([1, 2, 3], 0), ([0, 2, 3], 7)]
    );
    assert_eq!(mesh.triangles(), vec![[3, 0, 1], [1, 2, 3], [0, 2, 3]]);
}

#[test]
fn validation_checks_each_face_after_reusing_larger_buffers() {
    let mut mesh = Mesh {
        positions: vec![
            Vec3::new(0., 0., 0.),
            Vec3::new(2., 0., 0.),
            Vec3::new(2., 2., 0.),
            Vec3::new(0., 2., 0.),
        ],
        faces: vec![vec![0, 1, 2, 3], vec![0, 1, 2]],
        groups: Vec::new(),
        ..Default::default()
    };
    mesh.validate().unwrap();
    for (face, message) in [
        (vec![0, 1, 0], "repeats a vertex"),
        (vec![0, 1, 99], "references a missing vertex"),
        (vec![0, 2, 1, 3], "zero area"),
    ] {
        mesh.faces[1] = face;
        let error = mesh.validate().unwrap_err().to_string();
        assert!(
            error.contains("Face 1") && error.contains(message),
            "{error}"
        );
    }
}

#[test]
fn small_faces_are_judged_by_their_own_size() {
    let polygon = |points: &[Vec3]| {
        Mesh::new(
            points.to_vec(),
            vec![(0..points.len() as u32).collect::<Vec<_>>()],
        )
    };
    // A facet of a 0.2 mm fillet, and a square a tenth of a millimetre wide.
    let facet = polygon(&[
        Vec3::ZERO,
        Vec3::new(2.0e-5, 0.0, 0.0),
        Vec3::new(0.0, 2.6e-5, 1.0e-6),
    ]);
    facet.validate().unwrap();
    assert_eq!(facet.triangles().len(), 1);
    let square = polygon(&[
        Vec3::ZERO,
        Vec3::new(1.0e-4, 0.0, 0.0),
        Vec3::new(1.0e-4, 1.0e-4, 0.0),
        Vec3::new(0.0, 1.0e-4, 0.0),
    ]);
    square.validate().unwrap();
    assert_eq!(square.triangles().len(), 2);
    // Needles that older versions stored keep loading.
    polygon(&[
        Vec3::ZERO,
        Vec3::new(100.0, 0.0, 0.0),
        Vec3::new(50.0, 1.0e-5, 0.0),
    ])
    .validate()
    .unwrap();
    // Corners on one line are refused at any size.
    for size in [1.0e-4, 1.0] {
        let error = polygon(&[
            Vec3::ZERO,
            Vec3::X * size,
            Vec3::new(size * 0.5, size * 1.0e-11, 0.0),
        ])
        .validate()
        .unwrap_err();
        assert!(error.to_string().contains("zero area"), "{error}");
    }
}
