use std::collections::{BTreeMap, BTreeSet};
use supersolid_core::modifiers::*;
use supersolid_core::*;

// ---------------------------------------------------------------- helpers

/// Every directed edge used once and its reverse once: closed, manifold
/// and consistently wound.
fn assert_closed(mesh: &Mesh) {
    mesh.validate().expect("valid mesh");
    let mut directed: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for face in &mesh.faces {
        for k in 0..face.len() {
            *directed
                .entry((face[k], face[(k + 1) % face.len()]))
                .or_default() += 1;
        }
    }
    for (&(a, b), &count) in &directed {
        assert_eq!(count, 1, "directed edge {a}->{b} used {count} times");
        assert_eq!(
            directed.get(&(b, a)),
            Some(&1),
            "edge {a}->{b} has no opposite: open or inconsistent"
        );
    }
}

/// Signed volume; positive for outward-facing closed meshes.
fn volume(mesh: &Mesh) -> f32 {
    mesh.triangles()
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|v| mesh.positions[v as usize]);
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

fn assert_attributes_aligned(mesh: &Mesh) {
    for map in &mesh.attributes.uv_maps {
        assert_eq!(map.uvs.len(), mesh.faces.len(), "UV map {}", map.name);
        for (face, uvs) in mesh.faces.iter().zip(&map.uvs) {
            assert_eq!(face.len(), uvs.len());
            assert!(uvs.iter().all(|uv| uv.is_finite()));
        }
    }
    for layer in &mesh.attributes.weights {
        assert_eq!(layer.weights.len(), mesh.positions.len());
    }
}

fn bounds(mesh: &Mesh) -> (Vec3, Vec3) {
    mesh.positions.iter().fold(
        (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
        |(min, max), &p| (min.min(p), max.max(p)),
    )
}

fn modifier(kind: ModifierKind) -> Modifier {
    Modifier::new(kind)
}

fn cube() -> Mesh {
    Mesh::primitive(Primitive::Cube)
}

/// A cube spanning x in [0, 2] with its x = 0 side removed.
fn half_box() -> Mesh {
    let mut mesh = cube();
    for p in &mut mesh.positions {
        p.x += 1.0;
    }
    let removed = mesh
        .faces
        .iter()
        .position(|face| face.iter().all(|&v| mesh.positions[v as usize].x == 0.0))
        .unwrap();
    mesh.delete_elements(&BTreeSet::from([MeshElement::Face(removed)]))
        .unwrap();
    mesh
}

/// A flat n x n quad grid in the XZ plane over [0, 1]^2 whose UVs equal
/// (x, z) and with a weight layer "mask" equal to x.
fn uv_grid(n: u32) -> Mesh {
    let mut positions = Vec::new();
    for j in 0..=n {
        for i in 0..=n {
            positions.push(Vec3::new(i as f32 / n as f32, 0.0, j as f32 / n as f32));
        }
    }
    let row = n + 1;
    let mut faces = Vec::new();
    for j in 0..n {
        for i in 0..n {
            let a = j * row + i;
            faces.push(vec![a, a + row, a + row + 1, a + 1]);
        }
    }
    let mut mesh = Mesh::new(positions, faces);
    mesh.add_uv_map("UVMap").unwrap();
    let uvs: Vec<Vec<Vec2>> = mesh
        .faces
        .iter()
        .map(|face| {
            face.iter()
                .map(|&v| {
                    let p = mesh.positions[v as usize];
                    Vec2::new(p.x, p.z)
                })
                .collect()
        })
        .collect();
    mesh.attributes.uv_maps[0].uvs = uvs;
    mesh.add_weight_layer("mask", 0.0).unwrap();
    let weights: Vec<f32> = mesh.positions.iter().map(|p| p.x).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
    mesh.validate().unwrap();
    mesh
}

/// UVs that are a linear function of position stay exact.
fn assert_linear_uvs(mesh: &Mesh) {
    let map = &mesh.attributes.uv_maps[0];
    for (face, uvs) in mesh.faces.iter().zip(&map.uvs) {
        for (&v, uv) in face.iter().zip(uvs) {
            let p = mesh.positions[v as usize];
            assert!(
                (uv.x - p.x).abs() < 1.0e-4 && (uv.y - p.z).abs() < 1.0e-4,
                "uv {uv:?} at {p:?}"
            );
        }
    }
}

// ---------------------------------------------------------------- stack

#[test]
fn empty_and_inactive_stacks_return_the_base_mesh() {
    let base = cube();
    assert_eq!(evaluate_modifiers(&base, &[]).unwrap(), base);
    let mut hidden = modifier(ModifierKind::Subdivision(SubdivisionModifier::default()));
    hidden.show_in_viewport = false;
    let mut disabled = hidden.clone();
    disabled.show_in_viewport = true;
    disabled.enabled = false;
    assert_eq!(
        evaluate_modifiers(&base, &[hidden.clone(), disabled]).unwrap(),
        base
    );
    // Hidden in the viewport but shown in renders.
    let render =
        evaluate_modifiers_with(&base, &[hidden], &ModifierContext::new(EvalMode::Render)).unwrap();
    assert_eq!(render.faces.len(), 6 * 16);
}

#[test]
fn strict_evaluation_names_the_failing_modifier_and_lenient_skips_it() {
    let base = cube();
    let failing = Modifier {
        name: "Needs a group".into(),
        ..modifier(ModifierKind::Solidify(SolidifyModifier {
            vertex_group: Some("nope".into()),
            ..SolidifyModifier::default()
        }))
    };
    let subdivide = modifier(ModifierKind::Subdivision(SubdivisionModifier::default()));
    let error = evaluate_modifiers(&base, &[failing.clone(), subdivide.clone()]).unwrap_err();
    assert!(format!("{error:#}").contains("Needs a group"), "{error:#}");
    let lenient =
        evaluate_modifier_stack(&base, &[failing, subdivide], &ModifierContext::default());
    assert_eq!(lenient.issues.len(), 1);
    assert_eq!(lenient.issues[0].index, 0);
    assert!(
        lenient.issues[0].message.contains("nope"),
        "{:?}",
        lenient.issues
    );
    assert_eq!(lenient.mesh.faces.len(), 24, "the subdivision still ran");
}

#[test]
fn modifiers_that_need_a_scene_fail_clearly_without_one() {
    let mirror = modifier(ModifierKind::Mirror(MirrorModifier {
        mirror_object: Some(42),
        ..MirrorModifier::default()
    }));
    let error = evaluate_modifiers(&cube(), &[mirror]).unwrap_err();
    assert!(format!("{error:#}").contains("needs a scene"), "{error:#}");
}

#[test]
fn invalid_settings_are_rejected() {
    let cases = [
        ModifierKind::Array(ArrayModifier {
            count: 0,
            ..ArrayModifier::default()
        }),
        ModifierKind::Subdivision(SubdivisionModifier {
            levels: 7,
            ..SubdivisionModifier::default()
        }),
        ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.0,
            ..SolidifyModifier::default()
        }),
        ModifierKind::Solidify(SolidifyModifier {
            offset: f32::NAN,
            ..SolidifyModifier::default()
        }),
        ModifierKind::Weld(WeldModifier {
            merge_distance: -1.0,
            ..WeldModifier::default()
        }),
        ModifierKind::Displace(DisplaceModifier {
            texture: Some(NoiseTexture {
                octaves: 0,
                ..NoiseTexture::default()
            }),
            ..DisplaceModifier::default()
        }),
        ModifierKind::Triangulate(TriangulateModifier {
            min_vertices: 3,
            ..TriangulateModifier::default()
        }),
        ModifierKind::Wireframe(WireframeModifier {
            thickness: f32::INFINITY,
            ..WireframeModifier::default()
        }),
        ModifierKind::Mirror(MirrorModifier {
            merge_distance: -0.1,
            ..MirrorModifier::default()
        }),
    ];
    for kind in cases {
        let modifier = modifier(kind);
        assert!(modifier.validate().is_err(), "{modifier:?}");
        assert!(evaluate_modifiers(&cube(), &[modifier]).is_err());
    }
    let mut unnamed = modifier(ModifierKind::Weld(WeldModifier::default()));
    unnamed.name = String::new();
    assert!(unnamed.validate().is_err());
}

#[test]
fn modifiers_round_trip_through_json_with_defaults_and_unknown_types() {
    let stack = vec![
        modifier(ModifierKind::Mirror(MirrorModifier {
            axes: [true, true, false],
            mirror_u: true,
            ..MirrorModifier::default()
        })),
        modifier(ModifierKind::Array(ArrayModifier {
            count: 5,
            constant_offset: Vec3::new(0.0, 2.0, 0.0),
            use_constant_offset: true,
            ..ArrayModifier::default()
        })),
        modifier(ModifierKind::Subdivision(SubdivisionModifier {
            subdivision_type: SubdivisionType::Simple,
            ..SubdivisionModifier::default()
        })),
        modifier(ModifierKind::Solidify(SolidifyModifier {
            vertex_group: Some("mask".into()),
            ..SolidifyModifier::default()
        })),
        modifier(ModifierKind::Weld(WeldModifier {
            mode: WeldMode::Connected,
            ..WeldModifier::default()
        })),
        modifier(ModifierKind::Displace(DisplaceModifier {
            direction: DisplaceDirection::Z,
            texture: Some(NoiseTexture {
                kind: NoiseKind::Ridged,
                seed: 9,
                ..NoiseTexture::default()
            }),
            ..DisplaceModifier::default()
        })),
        modifier(ModifierKind::Triangulate(TriangulateModifier {
            quad_method: QuadMethod::Beauty,
            ngon_method: NgonMethod::Clip,
            min_vertices: 5,
        })),
        modifier(ModifierKind::Wireframe(WireframeModifier::default())),
        modifier(ModifierKind::Bevel(BevelModifier {
            segments: 3,
            limit_method: BevelLimitMethod::VertexGroup,
            vertex_group: Some("mask".into()),
            ..BevelModifier::default()
        })),
        modifier(ModifierKind::Smooth(SmoothModifier::default())),
        modifier(ModifierKind::LaplacianSmooth(
            LaplacianSmoothModifier::default(),
        )),
        modifier(ModifierKind::Screw(ScrewModifier {
            axis_object: Some(3),
            ..ScrewModifier::default()
        })),
        modifier(ModifierKind::Decimate(DecimateModifier {
            ratio: 0.3,
            symmetry: Some(DecimateAxis::Z),
            vertex_group: Some("mask".into()),
            ..DecimateModifier::default()
        })),
        modifier(ModifierKind::Remesh(RemeshModifier::default())),
        modifier(ModifierKind::Boolean(BooleanModifier {
            operation: BooleanOperation::Union,
            object: Some(4),
            hole_tolerant: true,
        })),
    ];
    let json = serde_json::to_string(&stack).unwrap();
    let back: Vec<Modifier> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, stack);

    let minimal: Modifier =
        serde_json::from_str(r#"{"name": "M", "kind": {"type": "mirror"}}"#).unwrap();
    assert!(minimal.enabled && minimal.show_in_viewport && minimal.show_in_render);
    assert_eq!(
        minimal.kind,
        ModifierKind::Mirror(MirrorModifier::default())
    );

    let future: Modifier =
        serde_json::from_str(r#"{"name": "F", "kind": {"type": "ocean", "depth": 3}}"#).unwrap();
    // Saved again, a modifier this version does not know keeps its settings.
    let kept = serde_json::json!({"type": "ocean", "depth": 3});
    assert_eq!(future.kind, ModifierKind::Unsupported(kept.clone()));
    assert_eq!(serde_json::to_value(&future).unwrap()["kind"], kept);
    let lenient = evaluate_modifier_stack(&cube(), &[future], &ModifierContext::default());
    assert_eq!(lenient.mesh, cube());
    assert!(lenient.issues[0].message.contains("newer version"));
}

// ---------------------------------------------------------------- mirror

#[test]
fn mirror_merges_a_half_box_into_a_closed_box() {
    let half = half_box();
    let result = evaluate_modifiers(
        &half,
        &[modifier(ModifierKind::Mirror(MirrorModifier::default()))],
    )
    .unwrap();
    assert_closed(&result);
    assert_eq!(result.positions.len(), 12);
    assert_eq!(result.faces.len(), 10);
    let (min, max) = bounds(&result);
    assert_eq!(min, Vec3::new(-2.0, -1.0, -1.0));
    assert_eq!(max, Vec3::new(2.0, 1.0, 1.0));
    assert!((volume(&result) - 16.0).abs() < 1.0e-4);
    assert_attributes_aligned(&result);

    // Without merging the halves stay separate along the plane.
    let open = evaluate_modifiers(
        &half,
        &[modifier(ModifierKind::Mirror(MirrorModifier {
            merge: false,
            ..MirrorModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(open.positions.len(), 16);
}

#[test]
fn mirror_copies_and_flips_uvs_and_keeps_weights() {
    let grid = uv_grid(2);
    let result = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Mirror(MirrorModifier {
            mirror_u: true,
            ..MirrorModifier::default()
        }))],
    )
    .unwrap();
    assert_attributes_aligned(&result);
    let map = &result.attributes.uv_maps[0];
    let mask = &result.weight_layer("mask").unwrap().weights;
    for (face, uvs) in result.faces.iter().zip(&map.uvs) {
        for (&v, uv) in face.iter().zip(uvs) {
            let p = result.positions[v as usize];
            // Mirrored faces sit at x <= 0; their u is flipped around 0.5.
            let expected_u = if face.iter().any(|&w| result.positions[w as usize].x < 0.0) {
                1.0 - (-p.x)
            } else {
                p.x
            };
            assert!((uv.x - expected_u).abs() < 1.0e-5, "{uv:?} at {p:?}");
            assert!((uv.y - p.z).abs() < 1.0e-5);
            assert!((mask[v as usize] - p.x.abs()).abs() < 1.0e-5);
        }
    }
    // The seam along x = 0 was welded: 3 + 3 + 3 + 3 + 3 columns minus 3 shared.
    assert_eq!(result.positions.len(), 15);
}

#[test]
fn mirroring_two_axes_makes_four_outward_copies() {
    let mut shifted = cube();
    for p in &mut shifted.positions {
        *p += Vec3::new(2.0, 0.0, 2.0);
    }
    let result = evaluate_modifiers(
        &shifted,
        &[modifier(ModifierKind::Mirror(MirrorModifier {
            axes: [true, false, true],
            ..MirrorModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(result.faces.len(), 24);
    assert!((volume(&result) - 32.0).abs() < 1.0e-3);
    for part in 0..4 {
        assert_closed(&Mesh::new(
            result.positions.clone(),
            result.faces[part * 6..part * 6 + 6].to_vec(),
        ));
    }
}

#[test]
fn mirror_clipping_keeps_vertices_on_and_behind_the_plane() {
    let mirror = MirrorModifier {
        clipping: true,
        ..MirrorModifier::default()
    };
    let before = [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(1.0, 1.0, 0.0),
    ];
    let mut after = [
        Vec3::new(0.3, 0.5, 0.0),
        Vec3::new(-0.5, 0.0, 0.0),
        Vec3::new(2.0, 1.0, 0.0),
    ];
    mirror.clip_positions(&before, &mut after, Mat4::IDENTITY);
    assert_eq!(after[0], Vec3::new(0.0, 0.5, 0.0), "stays on the plane");
    assert_eq!(after[1], Vec3::new(0.0, 0.0, 0.0), "cannot cross");
    assert_eq!(after[2], Vec3::new(2.0, 1.0, 0.0), "free elsewhere");
    let mut unclipped = after;
    MirrorModifier::default().clip_positions(&before, &mut unclipped, Mat4::IDENTITY);
    assert_eq!(unclipped, after);
}

// ---------------------------------------------------------------- array

#[test]
fn array_repeats_with_relative_and_constant_offsets() {
    let base = cube();
    let relative = evaluate_modifiers(
        &base,
        &[modifier(ModifierKind::Array(ArrayModifier {
            count: 3,
            ..ArrayModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(relative.positions.len(), 24);
    assert_eq!(relative.faces.len(), 18);
    assert_eq!(
        bounds(&relative),
        (Vec3::splat(-1.0), Vec3::new(5.0, 1.0, 1.0))
    );
    assert_attributes_aligned(&relative);

    let constant = evaluate_modifiers(
        &base,
        &[modifier(ModifierKind::Array(ArrayModifier {
            count: 2,
            use_relative_offset: false,
            use_constant_offset: true,
            constant_offset: Vec3::new(0.0, 0.0, 3.0),
            uv_offset: [1.0, 0.0],
            ..ArrayModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(bounds(&constant).1, Vec3::new(1.0, 1.0, 4.0));
    let map = &constant.attributes.uv_maps[0];
    let source = &base.attributes.uv_maps[0];
    for face in 0..6 {
        for (copy, original) in map.uvs[face + 6].iter().zip(&source.uvs[face]) {
            assert_eq!(*copy, *original + Vec2::new(1.0, 0.0));
        }
    }
}

#[test]
fn array_merge_fuses_touching_copies_into_one_closed_bar() {
    let merged = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Array(ArrayModifier {
            count: 3,
            merge: true,
            ..ArrayModifier::default()
        }))],
    )
    .unwrap();
    assert_closed(&merged);
    assert_eq!(merged.positions.len(), 16);
    assert_eq!(merged.faces.len(), 14);
    assert!((volume(&merged) - 24.0).abs() < 1.0e-3);
}

#[test]
fn array_is_bounded_by_the_geometry_limit() {
    let error = evaluate_modifiers(
        &Mesh::primitive(Primitive::Sphere),
        &[modifier(ModifierKind::Array(ArrayModifier {
            count: 100_000,
            ..ArrayModifier::default()
        }))],
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("two million"), "{error:#}");
}

// ---------------------------------------------------------------- subdivision

#[test]
fn subdivision_levels_follow_the_evaluation_mode() {
    let stack = [modifier(ModifierKind::Subdivision(SubdivisionModifier {
        levels: 1,
        render_levels: 3,
        ..SubdivisionModifier::default()
    }))];
    let viewport = evaluate_modifiers(&cube(), &stack).unwrap();
    let render =
        evaluate_modifiers_with(&cube(), &stack, &ModifierContext::new(EvalMode::Render)).unwrap();
    assert_eq!(viewport.faces.len(), 24);
    assert_eq!(render.faces.len(), 6 * 64);
    for mesh in [&viewport, &render] {
        assert_closed(mesh);
        assert_attributes_aligned(mesh);
        assert!(volume(mesh) > 0.0);
    }
    // Level one matches the destructive Subdivide tool exactly.
    let mut destructive = cube();
    destructive.subdivide_checked().unwrap();
    assert_eq!(viewport, destructive);
    // Zero levels is a no-op.
    let none = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 0,
            ..SubdivisionModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(none, cube());
}

#[test]
fn simple_subdivision_keeps_the_shape_and_linear_uvs() {
    let grid = uv_grid(2);
    let result = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            subdivision_type: SubdivisionType::Simple,
            ..SubdivisionModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(result.faces.len(), 4 * 16);
    assert_linear_uvs(&result);
    let mask = &result.weight_layer("mask").unwrap().weights;
    for (p, w) in result.positions.iter().zip(mask) {
        assert!((p.x - w).abs() < 1.0e-5);
    }
    let cube_simple = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            subdivision_type: SubdivisionType::Simple,
            ..SubdivisionModifier::default()
        }))],
    )
    .unwrap();
    assert!(
        cube_simple
            .positions
            .iter()
            .all(|p| (p.abs().max_element() - 1.0).abs() < 1.0e-6)
    );
}

#[test]
fn keep_corners_pins_open_corners() {
    let plane = Mesh::primitive(Primitive::Plane);
    let corners: Vec<Vec3> = plane.positions.clone();
    let smooth = evaluate_modifiers(
        &plane,
        &[modifier(ModifierKind::Subdivision(
            SubdivisionModifier::default(),
        ))],
    )
    .unwrap();
    let kept = evaluate_modifiers(
        &plane,
        &[modifier(ModifierKind::Subdivision(SubdivisionModifier {
            keep_corners: true,
            ..SubdivisionModifier::default()
        }))],
    )
    .unwrap();
    for (index, corner) in corners.iter().enumerate() {
        assert_eq!(kept.positions[index], *corner);
        assert_ne!(smooth.positions[index], *corner);
    }
}

#[test]
fn subdivision_estimates_its_size_before_working() {
    let error = evaluate_modifiers(
        &Mesh::primitive(Primitive::Sphere),
        &[modifier(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 6,
            ..SubdivisionModifier::default()
        }))],
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("two million"), "{error:#}");
}

// ---------------------------------------------------------------- solidify

#[test]
fn solidify_turns_an_open_plane_into_a_closed_slab() {
    let plane = Mesh::primitive(Primitive::Plane);
    let result = evaluate_modifiers(
        &plane,
        &[modifier(ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.2,
            ..SolidifyModifier::default()
        }))],
    )
    .unwrap();
    assert_closed(&result);
    assert_eq!(result.faces.len(), 6);
    assert_eq!(result.positions.len(), 8);
    let (min, max) = bounds(&result);
    let normal = plane.face_normal(0);
    let extent = (max - min).dot(normal.abs());
    assert!((extent - 0.2).abs() < 1.0e-5);
    assert!(volume(&result) > 0.0, "outward facing");
    assert_attributes_aligned(&result);

    // Offset 1 grows outwards along the normal instead.
    let outward = evaluate_modifiers(
        &plane,
        &[modifier(ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.2,
            offset: 1.0,
            ..SolidifyModifier::default()
        }))],
    )
    .unwrap();
    let base_height = plane.positions[0].dot(normal);
    let heights: Vec<f32> = outward
        .positions
        .iter()
        .map(|p| p.dot(normal) - base_height)
        .collect();
    assert!(
        heights
            .iter()
            .all(|h| h.abs() < 1.0e-5 || (h - 0.2).abs() < 1.0e-5)
    );

    // Negative thickness flips sides but stays outward facing.
    let negative = evaluate_modifiers(
        &plane,
        &[modifier(ModifierKind::Solidify(SolidifyModifier {
            thickness: -0.2,
            ..SolidifyModifier::default()
        }))],
    )
    .unwrap();
    assert_closed(&negative);
    assert!(volume(&negative) > 0.0);

    // Rim only.
    let rim = evaluate_modifiers(
        &plane,
        &[modifier(ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.2,
            rim_only: true,
            ..SolidifyModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(rim.faces.len(), 4);
}

#[test]
fn solidify_even_thickness_offsets_cube_faces_exactly() {
    let shell = |even| {
        evaluate_modifiers(
            &cube(),
            &[modifier(ModifierKind::Solidify(SolidifyModifier {
                thickness: 0.1,
                even_thickness: even,
                ..SolidifyModifier::default()
            }))],
        )
        .unwrap()
    };
    let even = shell(true);
    // Two closed shells, the inner one reversed.
    assert_eq!(even.faces.len(), 12);
    assert_closed(&even);
    assert!((volume(&even) - (8.0 - 1.8_f32.powi(3))).abs() < 1.0e-3);
    for p in &even.positions[8..] {
        assert!((p.abs().max_element() - 0.9).abs() < 1.0e-5, "{p:?}");
    }
    let plain = shell(false);
    for p in &plain.positions[8..] {
        assert!(p.abs().max_element() > 0.9 + 1.0e-3, "{p:?}");
    }
}

#[test]
fn solidify_scales_thickness_by_vertex_group() {
    let grid = uv_grid(2);
    let result = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.1,
            vertex_group: Some("mask".into()),
            vertex_group_factor: 0.5,
            ..SolidifyModifier::default()
        }))],
    )
    .unwrap();
    let n = grid.positions.len();
    for (v, p) in grid.positions.iter().enumerate() {
        let inner = result.positions[n + v];
        let depth = (p.y - inner.y).abs();
        assert!(
            (depth - 0.1 * (0.5 + 0.5 * p.x)).abs() < 1.0e-5,
            "{depth} at {p:?}"
        );
    }
    assert_closed(&result);
    // Zero weight with zero factor collapses the slab there: the rim along
    // x = 0 disappears and the shells weld, leaving a valid wedge.
    let wedge = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.1,
            vertex_group: Some("mask".into()),
            ..SolidifyModifier::default()
        }))],
    )
    .unwrap();
    assert_closed(&wedge);
    assert_eq!(wedge.positions.len(), 2 * n - 3);
    assert!(volume(&wedge) > 0.0);
    let missing = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Solidify(SolidifyModifier {
            vertex_group: Some("nope".into()),
            ..SolidifyModifier::default()
        }))],
    )
    .unwrap_err();
    assert!(format!("{missing:#}").contains("nope"));
}

// ---------------------------------------------------------------- weld

#[test]
fn weld_joins_coincident_parts_and_connected_mode_collapses_short_edges() {
    // Two cubes touching at x = 1 without merging.
    let touching = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Array(ArrayModifier::default()))],
    )
    .unwrap();
    assert_eq!(touching.positions.len(), 16);
    let welded = evaluate_modifiers(
        &touching,
        &[modifier(ModifierKind::Weld(WeldModifier::default()))],
    )
    .unwrap();
    assert_closed(&welded);
    assert_eq!(welded.positions.len(), 12);
    assert_eq!(welded.faces.len(), 10);
    // Connected mode only merges along edges, so separate parts stay apart.
    let connected = evaluate_modifiers(
        &touching,
        &[modifier(ModifierKind::Weld(WeldModifier {
            mode: WeldMode::Connected,
            ..WeldModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(connected.positions.len(), 16);
    // A short edge collapses in connected mode.
    let mut grid = uv_grid(2);
    grid.positions[4].x = 0.999 * grid.positions[5].x + 0.001 * grid.positions[4].x;
    grid.positions[4].x = grid.positions[5].x - 0.0005;
    let collapsed = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Weld(WeldModifier {
            mode: WeldMode::Connected,
            ..WeldModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(collapsed.positions.len(), grid.positions.len() - 1);
    assert_attributes_aligned(&collapsed);
}

#[test]
fn weld_vertex_group_limits_which_vertices_merge() {
    let touching = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Array(ArrayModifier::default()))],
    )
    .unwrap();
    let mut masked = touching.clone();
    masked.add_weight_layer("none", 0.0).unwrap();
    let result = evaluate_modifiers(
        &masked,
        &[modifier(ModifierKind::Weld(WeldModifier {
            vertex_group: Some("none".into()),
            ..WeldModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(result.positions.len(), 16);
}

// ---------------------------------------------------------------- displace

#[test]
fn displace_without_texture_shifts_uniformly() {
    let sphere = Mesh::primitive(Primitive::Sphere);
    let result = evaluate_modifiers(
        &sphere,
        &[modifier(ModifierKind::Displace(DisplaceModifier {
            strength: 0.5,
            texture: None,
            ..DisplaceModifier::default()
        }))],
    )
    .unwrap();
    for p in &result.positions {
        assert!((p.length() - 1.25).abs() < 1.0e-4, "{}", p.length());
    }
    let along_z = evaluate_modifiers(
        &sphere,
        &[modifier(ModifierKind::Displace(DisplaceModifier {
            strength: 2.0,
            midlevel: 0.0,
            direction: DisplaceDirection::Z,
            texture: None,
            ..DisplaceModifier::default()
        }))],
    )
    .unwrap();
    for (a, b) in sphere.positions.iter().zip(&along_z.positions) {
        assert!((*b - *a - Vec3::new(0.0, 0.0, 2.0)).length() < 1.0e-5);
    }
    assert_eq!(along_z.faces, sphere.faces);
    assert_eq!(along_z.attributes, sphere.attributes);
}

#[test]
fn displace_noise_is_deterministic_and_weighted() {
    let grid = uv_grid(8);
    let displace = |group: Option<&str>, seed| {
        evaluate_modifiers(
            &grid,
            &[modifier(ModifierKind::Displace(DisplaceModifier {
                strength: 0.05,
                texture: Some(NoiseTexture {
                    size: 0.3,
                    seed,
                    ..NoiseTexture::default()
                }),
                vertex_group: group.map(Into::into),
                ..DisplaceModifier::default()
            }))],
        )
        .unwrap()
    };
    let a = displace(None, 1);
    assert_eq!(a, displace(None, 1));
    assert_ne!(a.positions, displace(None, 2).positions);
    let heights: Vec<f32> = a.positions.iter().map(|p| p.y).collect();
    assert!(heights.iter().any(|h| h.abs() > 1.0e-4));
    let weighted = displace(Some("mask"), 1);
    for ((p, w), full) in weighted
        .positions
        .iter()
        .zip(&grid.positions)
        .zip(&a.positions)
    {
        let expected = full.y * w.x;
        assert!((p.y - expected).abs() < 1.0e-5);
    }
    let uv = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Displace(DisplaceModifier {
            strength: 0.05,
            texture_coordinates: TextureCoordinates::Uv,
            ..DisplaceModifier::default()
        }))],
    )
    .unwrap();
    // UVs equal (x, z) here, so UV coordinates sample (x, z, 0).
    let sampler_texture = NoiseTexture::default();
    for (p, base) in uv.positions.iter().zip(&grid.positions) {
        let value = sampler_texture.sample(Vec3::new(base.x, base.z, 0.0));
        assert!((p.y - (value - 0.5) * 0.05).abs() < 1.0e-5);
    }
}

// ---------------------------------------------------------------- triangulate

#[test]
fn triangulate_splits_quads_by_method_and_keeps_corner_uvs() {
    let base = cube();
    let result = evaluate_modifiers(
        &base,
        &[modifier(ModifierKind::Triangulate(
            TriangulateModifier::default(),
        ))],
    )
    .unwrap();
    assert_eq!(result.faces.len(), 12);
    assert_closed(&result);
    assert!((volume(&result) - 8.0).abs() < 1.0e-4);
    // Each triangle corner keeps the UV of the source corner at that vertex.
    let source = &base.attributes.uv_maps[0];
    let map = &result.attributes.uv_maps[0];
    for (t, (face, uvs)) in result.faces.iter().zip(&map.uvs).enumerate() {
        let origin = t / 2;
        for (&v, uv) in face.iter().zip(uvs) {
            let corner = base.faces[origin].iter().position(|&w| w == v).unwrap();
            assert_eq!(*uv, source.uvs[origin][corner]);
        }
    }
    let diagonal = |method| {
        let quad = Mesh::new(
            vec![
                Vec3::ZERO,
                Vec3::new(2.0, 0.0, 0.0),
                Vec3::new(2.0, 1.0, 0.0),
                Vec3::new(0.0, 1.0, 0.0),
            ],
            vec![vec![0, 1, 2, 3]],
        );
        let result = evaluate_modifiers(
            &quad,
            &[modifier(ModifierKind::Triangulate(TriangulateModifier {
                quad_method: method,
                ..TriangulateModifier::default()
            }))],
        )
        .unwrap();
        result.faces[0].contains(&0) && result.faces[0].contains(&2) && result.faces[1].contains(&0)
    };
    assert!(diagonal(QuadMethod::Fixed));
    assert!(!diagonal(QuadMethod::FixedAlternate));
    // A non-convex quad must use its one valid diagonal whatever the method.
    let dart = Mesh::new(
        vec![
            Vec3::ZERO,
            Vec3::new(2.0, 1.0, 0.0),
            Vec3::new(0.0, 2.0, 0.0),
            Vec3::new(0.5, 1.0, 0.0),
        ],
        vec![vec![0, 1, 2, 3]],
    );
    for method in [
        QuadMethod::Beauty,
        QuadMethod::Fixed,
        QuadMethod::FixedAlternate,
        QuadMethod::ShortestDiagonal,
        QuadMethod::LongestDiagonal,
    ] {
        let result = evaluate_modifiers(
            &dart,
            &[modifier(ModifierKind::Triangulate(TriangulateModifier {
                quad_method: method,
                ..TriangulateModifier::default()
            }))],
        )
        .unwrap();
        assert!(
            result
                .faces
                .iter()
                .all(|t| t.contains(&1) && t.contains(&3))
        );
    }
}

#[test]
fn triangulate_handles_ngons_and_respects_min_vertices() {
    let circle = Mesh::new(
        (0..12)
            .map(|i| {
                let a = i as f32 / 12.0 * std::f32::consts::TAU;
                Vec3::new(a.cos(), a.sin(), 0.0)
            })
            .collect(),
        vec![(0..12).collect()],
    );
    for method in [NgonMethod::Beauty, NgonMethod::Clip] {
        let result = evaluate_modifiers(
            &circle,
            &[modifier(ModifierKind::Triangulate(TriangulateModifier {
                ngon_method: method,
                ..TriangulateModifier::default()
            }))],
        )
        .unwrap();
        assert_eq!(result.faces.len(), 10);
        let area: f32 = result
            .triangles()
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|v| result.positions[v as usize]);
                (b - a).cross(c - a).z * 0.5
            })
            .sum();
        assert!((area - 3.0).abs() < 1.0e-4, "{area}");
    }
    let kept = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Triangulate(TriangulateModifier {
            min_vertices: 5,
            ..TriangulateModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(kept, {
        let mut c = cube();
        c.groups.clear();
        c
    });
}

// ---------------------------------------------------------------- wireframe

#[test]
fn wireframe_turns_a_cube_into_closed_beams() {
    let result = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Wireframe(WireframeModifier {
            thickness: 0.1,
            ..WireframeModifier::default()
        }))],
    )
    .unwrap();
    assert_closed(&result);
    assert_eq!(result.faces.len(), 3 * 24);
    assert_eq!(result.positions.len(), 2 * 8 + 2 * 24);
    assert!(volume(&result) > 0.0);
    assert_attributes_aligned(&result);
    // Beams sit inside the original cube with offset -1.
    let (min, max) = bounds(&result);
    assert!(
        min.cmpge(Vec3::splat(-1.0 - 1.0e-5)).all() && max.cmple(Vec3::splat(1.0 + 1.0e-5)).all()
    );

    let kept = evaluate_modifiers(
        &cube(),
        &[modifier(ModifierKind::Wireframe(WireframeModifier {
            replace_original: false,
            ..WireframeModifier::default()
        }))],
    )
    .unwrap();
    assert_eq!(kept.faces.len(), 3 * 24 + 6);
}

#[test]
fn wireframe_boundary_option_closes_open_edges() {
    let grid = uv_grid(2);
    let closed = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Wireframe(WireframeModifier {
            thickness: 0.05,
            use_boundary: true,
            ..WireframeModifier::default()
        }))],
    )
    .unwrap();
    assert_closed(&closed);
    // Top-shell inset corners interpolate the face's linear UVs.
    let map = &closed.attributes.uv_maps[0];
    let n = grid.positions.len();
    for (face, uvs) in closed.faces.iter().zip(&map.uvs) {
        for (&v, uv) in face.iter().zip(uvs) {
            let p = closed.positions[v as usize];
            if v as usize >= 2 * n || (v as usize) < n {
                // Top shell vertices sit at y = 0 like the grid.
                if p.y.abs() < 1.0e-6 {
                    assert!((uv.x - p.x).abs() < 1.0e-4 && (uv.y - p.z).abs() < 1.0e-4);
                }
            }
        }
    }
    let open = evaluate_modifiers(
        &grid,
        &[modifier(ModifierKind::Wireframe(
            WireframeModifier::default(),
        ))],
    )
    .unwrap();
    assert!(open.faces.len() < closed.faces.len());
}

// ---------------------------------------------------------------- attributes through a stack

#[test]
fn a_full_stack_keeps_attributes_aligned_and_seams_flagged() {
    let mut grid = uv_grid(2);
    grid.set_seams([[1u32, 4]], true).unwrap();
    let stack = vec![
        modifier(ModifierKind::Mirror(MirrorModifier::default())),
        modifier(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            ..SubdivisionModifier::default()
        })),
        modifier(ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.05,
            ..SolidifyModifier::default()
        })),
        modifier(ModifierKind::Displace(DisplaceModifier {
            strength: 0.01,
            ..DisplaceModifier::default()
        })),
        modifier(ModifierKind::Triangulate(TriangulateModifier::default())),
    ];
    let result = evaluate_modifiers(&grid, &stack).unwrap();
    assert_closed(&result);
    assert_attributes_aligned(&result);
    assert!(
        !result.attributes.seams.is_empty(),
        "seams survive the stack"
    );
    assert!(result.weight_layer("mask").is_some());
    // The input mesh was not modified.
    assert_eq!(grid.faces.len(), 4);
}

// ---------------------------------------------------------------- scene

fn scene_with(mesh: Mesh) -> (Scene, u64) {
    let mut scene = Scene::empty();
    let mesh_id = scene.create_mesh_data("Mesh", mesh).unwrap();
    let material = scene
        .create_material_data("Material", Material::default())
        .unwrap();
    let object = scene
        .instantiate_mesh("Object", mesh_id, vec![material])
        .unwrap();
    (scene, object)
}

#[test]
fn mesh_instances_expose_the_evaluated_mesh_and_the_cage() {
    let (mut scene, object) = scene_with(cube());
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Subdivision(SubdivisionModifier::default())),
        )
        .unwrap();
    let instance = scene.mesh_instance(object).unwrap();
    assert_eq!(instance.mesh.faces.len(), 24);
    assert_eq!(instance.base_mesh.faces.len(), 6);
    assert_eq!(scene.cage_instance(object).unwrap().mesh.faces.len(), 6);
    assert_eq!(scene.mesh_instances().next().unwrap().mesh.faces.len(), 24);
    // Cached: the same evaluated mesh is returned until something changes.
    let first = scene.mesh_instance(object).unwrap().mesh as *const Mesh;
    let second = scene.mesh_instance(object).unwrap().mesh as *const Mesh;
    assert_eq!(first, second);
    // Render mode uses render levels.
    let render = scene.mesh_instance_for(object, EvalMode::Render).unwrap();
    assert_eq!(render.mesh.faces.len(), 96);
    // Editing the base mesh re-evaluates.
    scene
        .object_mesh_mut(object)
        .unwrap()
        .subdivide_checked()
        .unwrap();
    assert_eq!(scene.mesh_instance(object).unwrap().mesh.faces.len(), 96);
    // Bounds and picking see the evaluated surface.
    let (_, radius) = scene.bounds(object).unwrap();
    assert!(radius < 3.0_f32.sqrt());
    let ray = Ray {
        origin: Vec3::new(0.0, 0.0, 5.0),
        direction: Vec3::NEG_Z,
    };
    let hit = scene.pick(ray).unwrap();
    let cage = scene.pick_cage(ray).unwrap();
    assert!(
        hit.distance > cage.distance,
        "the smoothed surface is inside the cage"
    );
    assert!(cage.face < scene.object_mesh(object).unwrap().faces.len());
}

#[test]
fn objects_without_modifiers_share_the_base_mesh() {
    let (scene, object) = scene_with(cube());
    let instance = scene.mesh_instance(object).unwrap();
    assert!(std::ptr::eq(instance.mesh, instance.base_mesh));
    assert!(scene.modifier_issues(object, EvalMode::Viewport).is_empty());
}

#[test]
fn failing_modifiers_are_reported_and_skipped_in_the_scene() {
    let (mut scene, object) = scene_with(cube());
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Solidify(SolidifyModifier {
                vertex_group: Some("missing".into()),
                ..SolidifyModifier::default()
            })),
        )
        .unwrap();
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Triangulate(TriangulateModifier::default())),
        )
        .unwrap();
    let issues = scene.modifier_issues(object, EvalMode::Viewport);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].index, 0);
    assert_eq!(issues[0].name, "Solidify");
    assert!(issues[0].message.contains("missing"));
    assert_eq!(scene.mesh_instance(object).unwrap().mesh.faces.len(), 12);
}

#[test]
fn stack_editing_keeps_names_unique_and_validates() {
    let (mut scene, object) = scene_with(cube());
    let mirror = modifier(ModifierKind::Mirror(MirrorModifier::default()));
    assert_eq!(scene.add_modifier(object, mirror.clone()).unwrap(), 0);
    assert_eq!(scene.add_modifier(object, mirror.clone()).unwrap(), 1);
    assert_eq!(scene.add_modifier(object, mirror.clone()).unwrap(), 2);
    let names: Vec<_> = scene
        .object_modifiers(object)
        .unwrap()
        .iter()
        .map(|m| m.name.clone())
        .collect();
    assert_eq!(names, ["Mirror", "Mirror.001", "Mirror.002"]);
    scene.move_modifier(object, 2, 0).unwrap();
    assert_eq!(
        scene.object_modifiers(object).unwrap()[0].name,
        "Mirror.002"
    );
    let removed = scene.remove_modifier(object, 0).unwrap();
    assert_eq!(removed.name, "Mirror.002");
    assert!(scene.remove_modifier(object, 5).is_err());
    assert!(scene.move_modifier(object, 0, 5).is_err());
    let mut renamed = mirror.clone();
    renamed.name = "Mirror.001".into();
    scene.set_modifier(object, 0, renamed).unwrap();
    assert_eq!(
        scene.object_modifiers(object).unwrap()[0].name,
        "Mirror.002"
    );
    let invalid = modifier(ModifierKind::Array(ArrayModifier {
        count: 0,
        ..ArrayModifier::default()
    }));
    assert!(scene.add_modifier(object, invalid).is_err());
    let self_reference = modifier(ModifierKind::Mirror(MirrorModifier {
        mirror_object: Some(object),
        ..MirrorModifier::default()
    }));
    assert!(scene.add_modifier(object, self_reference).is_err());
    let empty = scene.add_empty("Empty").unwrap();
    assert!(
        scene.add_modifier(empty, mirror).is_err(),
        "only mesh objects"
    );
    for _ in 2..64 {
        scene
            .add_modifier(
                object,
                modifier(ModifierKind::Weld(WeldModifier::default())),
            )
            .unwrap();
    }
    assert!(
        scene
            .add_modifier(
                object,
                modifier(ModifierKind::Weld(WeldModifier::default()))
            )
            .is_err(),
        "at most 64 modifiers"
    );
    scene.validate().unwrap();
}

#[test]
fn mirror_and_array_follow_referenced_objects() {
    let (mut scene, object) = scene_with(cube());
    let pivot = scene.add_empty("Pivot").unwrap();
    scene.object_mut(pivot).unwrap().transform.translation = Vec3::new(3.0, 0.0, 0.0);
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Mirror(MirrorModifier {
                mirror_object: Some(pivot),
                ..MirrorModifier::default()
            })),
        )
        .unwrap();
    let mesh = scene.mesh_instance(object).unwrap().mesh;
    assert_eq!(bounds(mesh), (Vec3::splat(-1.0), Vec3::new(7.0, 1.0, 1.0)));
    // Moving the referenced object re-evaluates.
    scene.object_mut(pivot).unwrap().transform.translation = Vec3::new(2.0, 0.0, 0.0);
    let mesh = scene.mesh_instance(object).unwrap().mesh;
    assert_eq!(bounds(mesh).1.x, 5.0);
    // Moving the modified object itself also changes the relative frame.
    scene.object_mut(object).unwrap().transform.translation = Vec3::new(1.0, 0.0, 0.0);
    let mesh = scene.mesh_instance(object).unwrap().mesh;
    assert!((bounds(mesh).1.x - 3.0).abs() < 1.0e-5);
    // Deleting the referenced object clears the reference.
    scene.remove(pivot);
    let ModifierKind::Mirror(mirror) = &scene.object_modifiers(object).unwrap()[0].kind else {
        panic!()
    };
    assert_eq!(mirror.mirror_object, None);
    scene.validate().unwrap();

    // A circular array around an empty rotated by a quarter turn.
    let (mut scene, object) = scene_with(cube());
    for p in &mut scene.object_mesh_mut(object).unwrap().positions {
        p.x += 3.0;
    }
    let pivot = scene.add_empty("Pivot").unwrap();
    scene.object_mut(pivot).unwrap().transform.rotation.y = std::f32::consts::FRAC_PI_2;
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Array(ArrayModifier {
                count: 4,
                use_relative_offset: false,
                use_object_offset: true,
                offset_object: Some(pivot),
                ..ArrayModifier::default()
            })),
        )
        .unwrap();
    let mesh = scene.mesh_instance(object).unwrap().mesh;
    assert_eq!(mesh.faces.len(), 24);
    let (min, max) = bounds(mesh);
    assert!(
        (min + Vec3::new(4.0, 1.0, 4.0)).length() < 1.0e-4,
        "{min:?}"
    );
    assert!(
        (max - Vec3::new(4.0, 1.0, 4.0)).length() < 1.0e-4,
        "{max:?}"
    );
}

#[test]
fn applying_modifiers_bakes_them_into_the_base_mesh() {
    let (mut scene, object) = scene_with(cube());
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Subdivision(SubdivisionModifier::default())),
        )
        .unwrap();
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Triangulate(TriangulateModifier::default())),
        )
        .unwrap();
    // A linked duplicate shares the mesh data.
    let linked = scene.duplicate_linked(object).unwrap();
    scene.apply_modifier(object, 0).unwrap();
    assert_eq!(scene.object_mesh(object).unwrap().faces.len(), 24);
    assert_eq!(scene.object_modifiers(object).unwrap().len(), 1);
    assert_eq!(
        scene.object_mesh(linked).unwrap().faces.len(),
        6,
        "made single-user"
    );
    assert_eq!(scene.mesh_instance(object).unwrap().mesh.faces.len(), 48);
    scene.apply_modifiers(object).unwrap();
    assert_eq!(scene.object_mesh(object).unwrap().faces.len(), 48);
    assert!(scene.object_modifiers(object).unwrap().is_empty());

    // Disabled and failing modifiers cannot be applied and change nothing.
    let mut disabled = modifier(ModifierKind::Subdivision(SubdivisionModifier::default()));
    disabled.enabled = false;
    scene.object_modifiers_mut(linked).unwrap().clear();
    let disabled = scene.add_modifier(linked, disabled).unwrap();
    let before = scene.clone();
    assert!(scene.apply_modifier(linked, disabled).is_err());
    let failing = scene
        .add_modifier(
            linked,
            modifier(ModifierKind::Solidify(SolidifyModifier {
                vertex_group: Some("missing".into()),
                ..SolidifyModifier::default()
            })),
        )
        .unwrap();
    let before_failure = scene.clone();
    assert!(scene.apply_modifier(linked, failing).is_err());
    assert!(scene.apply_modifiers(linked).is_err());
    assert_eq!(scene, before_failure);
    assert_ne!(scene, before);
}

#[test]
fn modifier_stacks_round_trip_through_scene_files() {
    let (mut scene, object) = scene_with(cube());
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Mirror(MirrorModifier {
                axes: [false, true, false],
                ..MirrorModifier::default()
            })),
        )
        .unwrap();
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Displace(DisplaceModifier::default())),
        )
        .unwrap();
    let evaluated = scene.mesh_instance(object).unwrap().mesh.clone();
    let dir = std::env::temp_dir().join(format!("supersolid-modifiers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("stack.supersolid");
    scene.save(&path).unwrap();
    let loaded = Scene::load(&path).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded, scene);
    assert_eq!(loaded.object_modifiers(object).unwrap().len(), 2);
    assert_eq!(*loaded.mesh_instance(object).unwrap().mesh, evaluated);

    // Objects without modifiers serialize exactly as before.
    let (plain, _) = scene_with(cube());
    let json = serde_json::to_string(&plain).unwrap();
    assert!(!json.contains("modifiers"));
    assert!(!json.contains("modifier_cache"));
}

#[test]
fn scene_validation_rejects_invalid_modifier_settings() {
    let (mut scene, object) = scene_with(cube());
    scene
        .object_modifiers_mut(object)
        .unwrap()
        .push(modifier(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 99,
            ..SubdivisionModifier::default()
        })));
    let error = scene.validate().unwrap_err();
    assert!(format!("{error:#}").contains("modifiers"), "{error:#}");
}

#[test]
fn caches_are_pruned_on_edits_and_stripped_from_history() {
    let (mut scene, object) = scene_with(cube());
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Subdivision(SubdivisionModifier::default())),
        )
        .unwrap();
    for step in 0..20 {
        scene.object_mesh_mut(object).unwrap().positions[0].x = -1.0 - step as f32 * 0.01;
        let _ = scene.mesh_instance(object).unwrap();
        let _ = scene.mesh_instance_for(object, EvalMode::Render).unwrap();
    }
    // Each mutable access prunes to the two latest results, then the
    // viewport and render evaluations add one each.
    let cached = format!("{:?}", scene.object(object).unwrap());
    assert!(cached.contains("ModifierCache(4 entries)"), "{cached}");
    scene.prune_modifier_caches();
    assert!(format!("{:?}", scene.object(object).unwrap()).contains("ModifierCache(2 entries)"));
    // A clone keeps the latest result; history snapshots keep none.
    let clone = scene.clone();
    assert!(format!("{:?}", clone.object(object).unwrap()).contains("ModifierCache(1 entries)"));
    let mut history = History::default();
    history.checkpoint(&scene);
    let mut current = scene.clone();
    assert!(history.undo(&mut current));
    assert!(format!("{:?}", current.object(object).unwrap()).contains("ModifierCache(0 entries)"));
    assert_eq!(current.mesh_instance(object).unwrap().mesh.faces.len(), 24);
}

#[test]
fn exports_use_evaluated_meshes() {
    let (mut scene, object) = scene_with(cube());
    scene
        .add_modifier(
            object,
            modifier(ModifierKind::Triangulate(TriangulateModifier::default())),
        )
        .unwrap();
    let dir = std::env::temp_dir().join(format!(
        "supersolid-modifiers-export-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("out.obj");
    scene.export_obj(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    let faces = text.lines().filter(|line| line.starts_with("f ")).count();
    assert_eq!(faces, 12);
}

// ---------------------------------------------------------------- robustness

/// Every modifier over every primitive with ordinary and extreme settings:
/// never panics, and every success is a valid mesh with aligned attributes.
#[test]
fn modifiers_never_panic_and_only_return_valid_meshes() {
    let mut meshes: Vec<Mesh> = [
        Primitive::Cube,
        Primitive::Plane,
        Primitive::Sphere,
        Primitive::Cylinder,
        Primitive::Torus,
    ]
    .into_iter()
    .map(Mesh::primitive)
    .collect();
    meshes.push(uv_grid(3));
    meshes.push(half_box());
    let kinds = [
        ModifierKind::Mirror(MirrorModifier {
            axes: [true, true, true],
            merge_distance: 5.0,
            ..MirrorModifier::default()
        }),
        ModifierKind::Mirror(MirrorModifier::default()),
        ModifierKind::Array(ArrayModifier {
            count: 7,
            merge: true,
            merge_first_last: true,
            merge_distance: 3.0,
            ..ArrayModifier::default()
        }),
        ModifierKind::Array(ArrayModifier {
            count: 3,
            relative_offset: Vec3::ZERO,
            merge: true,
            ..ArrayModifier::default()
        }),
        ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            keep_corners: true,
            ..SubdivisionModifier::default()
        }),
        ModifierKind::Solidify(SolidifyModifier {
            thickness: 50.0,
            even_thickness: true,
            ..SolidifyModifier::default()
        }),
        ModifierKind::Solidify(SolidifyModifier {
            thickness: -0.05,
            offset: 0.0,
            flip_normals: true,
            ..SolidifyModifier::default()
        }),
        ModifierKind::Weld(WeldModifier {
            merge_distance: 10.0,
            ..WeldModifier::default()
        }),
        ModifierKind::Weld(WeldModifier {
            merge_distance: 0.5,
            mode: WeldMode::Connected,
            ..WeldModifier::default()
        }),
        ModifierKind::Displace(DisplaceModifier {
            strength: 1000.0,
            ..DisplaceModifier::default()
        }),
        ModifierKind::Displace(DisplaceModifier {
            texture_coordinates: TextureCoordinates::Uv,
            direction: DisplaceDirection::X,
            ..DisplaceModifier::default()
        }),
        ModifierKind::Triangulate(TriangulateModifier {
            quad_method: QuadMethod::Beauty,
            ..TriangulateModifier::default()
        }),
        ModifierKind::Wireframe(WireframeModifier {
            thickness: 10.0,
            use_boundary: true,
            even_thickness: false,
            ..WireframeModifier::default()
        }),
        ModifierKind::Wireframe(WireframeModifier::default()),
        ModifierKind::Mirror(MirrorModifier {
            axes: [true, true, false],
            bisect: [true, true, false],
            bisect_flip: [false, true, false],
            ..MirrorModifier::default()
        }),
        ModifierKind::Bevel(BevelModifier::default()),
        ModifierKind::Bevel(BevelModifier {
            width: 50.0,
            segments: 4,
            limit_method: BevelLimitMethod::None,
            ..BevelModifier::default()
        }),
        ModifierKind::Bevel(BevelModifier {
            affect: BevelAffect::Vertices,
            width: 0.3,
            segments: 2,
            ..BevelModifier::default()
        }),
        ModifierKind::Smooth(SmoothModifier {
            factor: 2.0,
            iterations: 20,
            ..SmoothModifier::default()
        }),
        ModifierKind::LaplacianSmooth(LaplacianSmoothModifier {
            iterations: 5,
            ..LaplacianSmoothModifier::default()
        }),
        ModifierKind::Screw(ScrewModifier::default()),
        ModifierKind::Screw(ScrewModifier {
            screw_offset: 3.0,
            iterations: 3,
            axis: 2,
            ..ScrewModifier::default()
        }),
        ModifierKind::Decimate(DecimateModifier {
            ratio: 0.05,
            symmetry: Some(DecimateAxis::X),
            ..DecimateModifier::default()
        }),
        ModifierKind::Decimate(DecimateModifier {
            mode: DecimateMode::Planar,
            angle_limit: 1.0,
            ..DecimateModifier::default()
        }),
        ModifierKind::Remesh(RemeshModifier {
            voxel_size: 0.3,
            adaptivity: 0.5,
            ..RemeshModifier::default()
        }),
    ];
    let mut successes = 0;
    for mesh in &meshes {
        for kind in &kinds {
            let result = evaluate_modifiers(mesh, &[modifier(kind.clone())]);
            if let Ok(output) = result {
                output.validate().unwrap();
                assert_attributes_aligned(&output);
                successes += 1;
            }
        }
    }
    assert!(successes > meshes.len() * kinds.len() / 2, "{successes}");
}

// ---------------------------------------------------------------- smooth and screw

/// The uv grid with a deterministic bump field in y.
fn bumpy_grid() -> Mesh {
    let mut mesh = uv_grid(8);
    for (i, p) in mesh.positions.iter_mut().enumerate() {
        p.y = 0.1 * (i as f32 * 1.7).sin();
    }
    mesh
}

fn max_height(mesh: &Mesh) -> f32 {
    mesh.positions.iter().map(|p| p.y.abs()).fold(0.0, f32::max)
}

#[test]
fn smooth_modifier_relaxes_noise_and_respects_the_vertex_group() {
    let base = bumpy_grid();
    let smooth = SmoothModifier {
        factor: 0.5,
        iterations: 8,
        axes: [false, true, false],
        ..Default::default()
    };
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Smooth(smooth.clone()))]).unwrap();
    assert_eq!(out.faces, base.faces);
    assert_attributes_aligned(&out);
    assert!(max_height(&out) < 0.5 * max_height(&base));
    // Only the y axis was enabled.
    for (a, b) in out.positions.iter().zip(&base.positions) {
        assert_eq!((a.x, a.z), (b.x, b.z));
    }
    // "mask" is x, so the x = 0 column has zero weight and stays put.
    let grouped = SmoothModifier {
        vertex_group: Some("mask".into()),
        ..smooth
    };
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Smooth(grouped))]).unwrap();
    for (a, b) in out.positions.iter().zip(&base.positions) {
        if b.x == 0.0 {
            assert_eq!(a, b);
        }
    }
    assert!(out != base);
}

#[test]
fn laplacian_smooth_modifier_keeps_volume_when_asked() {
    let mut base = cube();
    base.subdivide_checked().unwrap();
    base.subdivide_checked().unwrap();
    let before = volume(&base);
    let run = |preserve_volume| {
        let kind = ModifierKind::LaplacianSmooth(LaplacianSmoothModifier {
            lambda: 1.0,
            iterations: 4,
            preserve_volume,
            ..Default::default()
        });
        evaluate_modifiers(&base, &[modifier(kind)]).unwrap()
    };
    let kept = run(true);
    let shrunk = run(false);
    assert_closed(&kept);
    assert!(
        volume(&shrunk) < 0.98 * before,
        "{} vs {before}",
        volume(&shrunk)
    );
    assert!(
        (volume(&kept) - before).abs() < 0.02 * before,
        "{} vs {before}",
        volume(&kept)
    );
}

/// A unit square in the XY plane at x in [2, 3]: a ring when lathed about Y.
fn profile_square() -> Mesh {
    Mesh::new(
        vec![
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(3.0, 0.0, 0.0),
            Vec3::new(3.0, 1.0, 0.0),
            Vec3::new(2.0, 1.0, 0.0),
        ],
        vec![vec![0, 1, 2, 3]],
    )
}

#[test]
fn screw_modifier_lathes_a_profile_with_mode_specific_steps() {
    let base = profile_square();
    let screw = ScrewModifier {
        steps: 12,
        render_steps: 24,
        ..Default::default()
    };
    let stack = [modifier(ModifierKind::Screw(screw.clone()))];
    let viewport = evaluate_modifiers(&base, &stack).unwrap();
    assert_closed(&viewport);
    assert_eq!(viewport.positions.len(), 4 * 12);
    assert!(volume(&viewport) > 0.0);
    let render =
        evaluate_modifiers_with(&base, &stack, &ModifierContext::new(EvalMode::Render)).unwrap();
    assert_closed(&render);
    assert_eq!(render.positions.len(), 4 * 24);
    // The revolved ring has outer radius 3 around Y.
    let (min, max) = bounds(&render);
    assert!((max.x - 3.0).abs() < 1e-4 && (min.z + 3.0).abs() < 1e-4);
    assert!((max.y - 1.0).abs() < 1e-6);

    // Two turns of a helix rising 2 per turn, capped at both ends.
    let helix = ScrewModifier {
        screw_offset: 2.0,
        iterations: 2,
        ..screw.clone()
    };
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Screw(helix))]).unwrap();
    assert_closed(&out);
    assert!((bounds(&out).1.y - 5.0).abs() < 1e-4, "{:?}", bounds(&out));

    // Closed meshes have no profile; an axis object needs a scene.
    assert!(evaluate_modifiers(&cube(), &stack).is_err());
    let with_object = ScrewModifier {
        axis_object: Some(7),
        ..screw
    };
    let axis_modifier = modifier(ModifierKind::Screw(with_object));
    assert_eq!(axis_modifier.referenced_objects(), vec![7]);
    assert!(evaluate_modifiers(&base, &[axis_modifier]).is_err());
}

#[test]
fn mirror_bisect_cuts_away_the_far_side_before_mirroring() {
    // A cube over x in [-0.5, 1.5] crosses the mirror plane.
    let mut base = cube();
    for p in &mut base.positions {
        p.x += 0.5;
    }
    let mirror = |flip: bool| {
        modifier(ModifierKind::Mirror(MirrorModifier {
            bisect: [true, false, false],
            bisect_flip: [flip, false, false],
            ..Default::default()
        }))
    };
    let kept = evaluate_modifiers(&base, &[mirror(false)]).unwrap();
    assert_closed(&kept);
    let (min, max) = bounds(&kept);
    assert!((min.x + 1.5).abs() < 1e-5 && (max.x - 1.5).abs() < 1e-5);
    assert!((volume(&kept) - 12.0).abs() < 1e-3, "{}", volume(&kept));
    // The welded seam leaves no faces on the plane.
    assert_eq!(kept.positions.len(), 12);

    let flipped = evaluate_modifiers(&base, &[mirror(true)]).unwrap();
    assert_closed(&flipped);
    let (min, max) = bounds(&flipped);
    assert!((min.x + 0.5).abs() < 1e-5 && (max.x - 0.5).abs() < 1e-5);
    assert!((volume(&flipped) - 4.0).abs() < 1e-3);

    // Wholly on the kept side: a plain mirror. Wholly on the far side: an
    // error, since meshes cannot be empty.
    let mut right = cube();
    for p in &mut right.positions {
        p.x += 2.0;
    }
    let out = evaluate_modifiers(&right, &[mirror(false)]).unwrap();
    assert_eq!(out.faces.len(), 12);
    let error = evaluate_modifiers(&right, &[mirror(true)]).unwrap_err();
    assert!(format!("{error:#}").contains("whole mesh"), "{error:#}");
}

// ---------------------------------------------------------------- bevel

#[test]
fn bevel_modifier_rounds_edges_above_the_angle_limit() {
    let base = cube();
    let bevel = BevelModifier::default();
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Bevel(bevel.clone()))]).unwrap();
    assert_closed(&out);
    assert_eq!((out.positions.len(), out.faces.len()), (24, 26));
    assert!(volume(&out) < volume(&base));

    let round = BevelModifier {
        segments: 3,
        width: 0.25,
        ..bevel.clone()
    };
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Bevel(round))]).unwrap();
    assert_closed(&out);
    assert_eq!((out.positions.len(), out.faces.len()), (96, 98));

    // A flat grid has no edges above 30 degrees: unchanged.
    let grid = uv_grid(3);
    let out = evaluate_modifiers(&grid, &[modifier(ModifierKind::Bevel(bevel.clone()))]).unwrap();
    assert_eq!(out, grid);

    // Corners only.
    let corners = BevelModifier {
        affect: BevelAffect::Vertices,
        ..bevel
    };
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Bevel(corners))]).unwrap();
    assert_closed(&out);
    assert_eq!((out.positions.len(), out.faces.len()), (24, 14));
}

#[test]
fn bevel_modifier_limits_by_vertex_group() {
    let mut base = cube();
    base.add_weight_layer("front", 0.0).unwrap();
    let weights: Vec<f32> = base
        .positions
        .iter()
        .map(|p| if p.x > 0.0 { 1.0 } else { 0.0 })
        .collect();
    base.weight_layer_mut("front").unwrap().weights = weights;
    let bevel = BevelModifier {
        limit_method: BevelLimitMethod::VertexGroup,
        vertex_group: Some("front".into()),
        ..Default::default()
    };
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Bevel(bevel.clone()))]).unwrap();
    assert_closed(&out);
    assert_attributes_aligned(&out);
    // Only the four edges of the +x face are rounded: the -x corners stay.
    let back: Vec<Vec3> = base
        .positions
        .iter()
        .copied()
        .filter(|p| p.x < 0.0)
        .collect();
    for p in &back {
        assert!(out.positions.contains(p), "{p:?} moved");
    }
    assert!(out.faces.len() > 6 && out.positions.len() > 8);

    // Inverted, the back face's edges are beveled instead.
    let inverted = BevelModifier {
        invert_vertex_group: true,
        ..bevel.clone()
    };
    let out = evaluate_modifiers(&base, &[modifier(ModifierKind::Bevel(inverted))]).unwrap();
    assert_closed(&out);
    assert!(!out.positions.contains(&back[0]));

    // A group limit needs a group, and the group must exist.
    let unnamed = BevelModifier {
        vertex_group: None,
        ..bevel.clone()
    };
    assert!(unnamed.validate().is_err());
    let missing = BevelModifier {
        vertex_group: Some("nope".into()),
        ..bevel
    };
    assert!(evaluate_modifiers(&base, &[modifier(ModifierKind::Bevel(missing))]).is_err());
}

// ---------------------------------------------------------------- decimate and remesh

#[test]
fn decimate_modifier_collapses_to_a_ratio_or_dissolves_flat_regions() {
    let sphere = Mesh::primitive(Primitive::Sphere);
    let before = sphere.triangles().len();
    let collapse = DecimateModifier {
        ratio: 0.5,
        ..Default::default()
    };
    let out = evaluate_modifiers(
        &sphere,
        &[modifier(ModifierKind::Decimate(collapse.clone()))],
    )
    .unwrap();
    assert_closed(&out);
    assert_attributes_aligned(&out);
    let after = out.triangles().len();
    assert!(
        after <= before * 6 / 10 && after >= before * 4 / 10,
        "{before} -> {after}"
    );
    let triangles = DecimateModifier {
        triangulate: true,
        ..collapse
    };
    let out = evaluate_modifiers(&sphere, &[modifier(ModifierKind::Decimate(triangles))]).unwrap();
    assert!(out.faces.iter().all(|face| face.len() == 3));
    // Ratio 1 keeps the mesh.
    let keep = DecimateModifier::default();
    let out = evaluate_modifiers(&sphere, &[modifier(ModifierKind::Decimate(keep))]).unwrap();
    assert_eq!(out, sphere);

    // Planar: a twice subdivided cube dissolves back to six faces.
    let mut boxy = cube();
    let subdivide = modifier(ModifierKind::Subdivision(SubdivisionModifier {
        levels: 2,
        subdivision_type: SubdivisionType::Simple,
        ..Default::default()
    }));
    boxy = evaluate_modifiers(&boxy, std::slice::from_ref(&subdivide)).unwrap();
    assert_eq!(boxy.faces.len(), 96);
    let planar = modifier(ModifierKind::Decimate(DecimateModifier {
        mode: DecimateMode::Planar,
        ..Default::default()
    }));
    let out = evaluate_modifiers(&boxy, std::slice::from_ref(&planar)).unwrap();
    assert_closed(&out);
    assert_eq!((out.positions.len(), out.faces.len()), (8, 6));
    // The same as one stack.
    let stacked = evaluate_modifiers(&cube(), &[subdivide, planar]).unwrap();
    assert_eq!(stacked.faces.len(), 6);
}

#[test]
fn remesh_modifier_rebuilds_a_closed_quad_surface_within_its_budget() {
    let remesh = RemeshModifier {
        voxel_size: 0.25,
        ..Default::default()
    };
    let out =
        evaluate_modifiers(&cube(), &[modifier(ModifierKind::Remesh(remesh.clone()))]).unwrap();
    assert_closed(&out);
    assert!(out.faces.iter().all(|face| face.len() == 4));
    let (min, max) = bounds(&out);
    assert!((min + Vec3::ONE).abs().max_element() < 0.1, "{min:?}");
    assert!((max - Vec3::ONE).abs().max_element() < 0.1, "{max:?}");
    assert!((volume(&out) - 8.0).abs() < 0.8, "{}", volume(&out));

    // Too fine for the budget, or nothing enclosed: clear errors.
    let fine = RemeshModifier {
        voxel_size: 0.001,
        max_voxels: 1000,
        ..remesh.clone()
    };
    assert!(evaluate_modifiers(&cube(), &[modifier(ModifierKind::Remesh(fine))]).is_err());
    let plane = Mesh::primitive(Primitive::Plane);
    assert!(evaluate_modifiers(&plane, &[modifier(ModifierKind::Remesh(remesh))]).is_err());
    let invalid = RemeshModifier {
        voxel_size: 0.0,
        ..Default::default()
    };
    assert!(invalid.validate().is_err());
}

// ---------------------------------------------------------------- boolean

#[test]
fn boolean_modifier_combines_with_another_objects_evaluated_mesh() {
    let (mut scene, object) = scene_with(cube());
    let cutter_mesh = scene.create_mesh_data("Cutter", cube()).unwrap();
    let materials = scene.object(object).unwrap().data.material_ids().to_vec();
    let cutter = scene
        .instantiate_mesh("Cutter", cutter_mesh, materials)
        .unwrap();
    scene.object_mut(cutter).unwrap().transform.translation = Vec3::new(1.0, 0.0, 0.0);
    let boolean = |operation| {
        modifier(ModifierKind::Boolean(BooleanModifier {
            operation,
            object: Some(cutter),
            ..Default::default()
        }))
    };
    let index = scene
        .add_modifier(object, boolean(BooleanOperation::Difference))
        .unwrap();
    let mesh = scene.mesh_instance(object).unwrap().mesh;
    assert_closed(mesh);
    assert!((volume(mesh) - 4.0).abs() < 1.0e-4, "{}", volume(mesh));
    assert_eq!(bounds(mesh), (Vec3::splat(-1.0), Vec3::new(0.0, 1.0, 1.0)));
    assert!(scene.modifier_issues(object, EvalMode::Viewport).is_empty());

    for (operation, expected) in [
        (BooleanOperation::Union, 12.0),
        (BooleanOperation::Intersect, 4.0),
    ] {
        scene
            .set_modifier(object, index, boolean(operation))
            .unwrap();
        let mesh = scene.mesh_instance(object).unwrap().mesh;
        assert_closed(mesh);
        assert!((volume(mesh) - expected).abs() < 1.0e-4, "{operation:?}");
    }

    // The operand's own modifiers apply, and moving it re-evaluates.
    scene
        .set_modifier(object, index, boolean(BooleanOperation::Difference))
        .unwrap();
    // A bar along Y once the array runs: it crosses the whole cube.
    scene
        .add_modifier(
            cutter,
            modifier(ModifierKind::Array(ArrayModifier {
                relative_offset: Vec3::Y,
                merge: true,
                ..ArrayModifier::default()
            })),
        )
        .unwrap();
    scene.object_mut(cutter).unwrap().transform.translation = Vec3::new(1.5, -2.0, 0.0);
    let mesh = scene.mesh_instance(object).unwrap().mesh;
    assert_closed(mesh);
    assert!((volume(mesh) - 6.0).abs() < 1.0e-3, "{}", volume(mesh));

    // A reference back to this object would be a cycle.
    let cycle = modifier(ModifierKind::Boolean(BooleanModifier {
        object: Some(object),
        ..Default::default()
    }));
    assert!(scene.add_modifier(cutter, cycle).is_err());

    // Removing the operand clears the reference and the stack passes through.
    scene.remove(cutter);
    let ModifierKind::Boolean(boolean) = &scene.object_modifiers(object).unwrap()[index].kind
    else {
        panic!()
    };
    assert_eq!(boolean.object, None);
    assert_eq!(scene.mesh_instance(object).unwrap().mesh, &cube());

    // The pure API cannot resolve objects.
    let pure = modifier(ModifierKind::Boolean(BooleanModifier {
        object: Some(5),
        ..Default::default()
    }));
    assert!(evaluate_modifiers(&cube(), &[pure]).is_err());
}

// ---------------------------------------------------------------- regressions

#[test]
fn unknown_modifiers_survive_a_save() {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    let ocean = serde_json::json!({
        "type": "ocean",
        "depth": 3.5,
        "waves": [{"height": 1, "name": "swell"}],
    });
    let modifier: Modifier =
        serde_json::from_value(serde_json::json!({"name": "Ocean", "kind": ocean})).unwrap();
    scene.add_modifier(cube, modifier).unwrap();
    let mut opened = Scene::from_bytes(&scene.to_bytes().unwrap()).unwrap();
    opened.object_mut(cube).unwrap().visible = false;
    let again = Scene::from_bytes(&opened.to_bytes().unwrap()).unwrap();
    let kind = &again.object_modifiers(cube).unwrap()[0].kind;
    assert_eq!(serde_json::to_value(kind).unwrap(), ocean);
}

#[test]
fn mirror_merge_puts_the_seam_on_the_plane() {
    // The open edge sits a little off the plane, within the merge distance.
    let mut half = half_box();
    for p in &mut half.positions {
        if p.x == 0.0 {
            p.x = 0.04;
        }
    }
    for axes in [[true, false, false], [true, true, false]] {
        let mut base = half.clone();
        if axes[1] {
            // Open the bottom too, off the second plane.
            let bottom = (0..base.faces.len())
                .find(|&f| base.face_normal(f).y < -0.9)
                .unwrap();
            base.delete_elements(&BTreeSet::from([MeshElement::Face(bottom)]))
                .unwrap();
            for p in &mut base.positions {
                p.y += if p.y < 0.0 { 1.03 } else { 1.0 };
            }
        }
        let modifier = modifier(ModifierKind::Mirror(MirrorModifier {
            axes,
            merge_distance: 0.1,
            ..Default::default()
        }));
        let result = evaluate_modifiers(&base, &[modifier]).unwrap();
        assert_closed(&result);
        for axis in 0..2 {
            if !axes[axis] {
                continue;
            }
            for p in &result.positions {
                assert!(p[axis] == 0.0 || p[axis].abs() > 0.5, "{p}");
                let mut mirrored = *p;
                mirrored[axis] = -mirrored[axis];
                assert!(
                    result.positions.iter().any(|q| q.distance(mirrored) < 1e-6),
                    "{p} has no mirror image"
                );
            }
        }
    }
}

/// `profile` (x and y, anticlockwise) extruded 20 mm along z.
fn extruded(profile: &[[f32; 2]]) -> Mesh {
    let count = profile.len() as u32;
    let positions = [0.0, 0.02]
        .iter()
        .flat_map(|&z| profile.iter().map(move |&[x, y]| Vec3::new(x, y, z)))
        .collect();
    let mut faces = vec![(0..count).rev().collect(), (count..2 * count).collect()];
    faces.extend((0..count).map(|i| {
        let next = (i + 1) % count;
        vec![i, next, next + count, i + count]
    }));
    Mesh::new(positions, faces)
}

#[test]
fn mirror_merge_accepts_shallow_features_at_the_joint() {
    // Half parts, cut at x = 0, with something shallower than half the merge
    // distance in the cut face. Moved onto the plane, its corners would meet
    // or pass each other.
    let default = MirrorModifier::default().merge_distance;
    let slot = |scale: f32, depth: f32| {
        vec![
            [0.0, 0.035 * scale],
            [depth, 0.035 * scale],
            [depth, 0.03 * scale],
            [0.0, 0.03 * scale],
        ]
    };
    let teeth: Vec<[f32; 2]> = (0..6)
        .flat_map(|i| {
            let (y, depth) = (0.055 - 0.009 * i as f32, 0.0004 - 0.00006 * i as f32);
            let lean = if i % 2 == 0 { 0.002 } else { -0.002 };
            [
                [0.0, y],
                [depth, y + lean],
                [depth * 0.7, y - 0.004 - lean],
                [0.0, y - 0.004],
            ]
        })
        .collect();
    // Name, size of the half, its corners between the top and the bottom of
    // the cut face, and the merge distance.
    let cases: Vec<(&str, [f32; 2], Vec<[f32; 2]>, f32)> = vec![
        ("0.1 mm slot", [0.04, 0.06], slot(1.0, 0.0001), default),
        ("0.3 mm slot", [0.04, 0.06], slot(1.0, 0.0003), default),
        ("0.5 mm slot", [0.04, 0.06], slot(1.0, 0.0005), default),
        ("wide merge", [0.4, 0.6], slot(10.0, 0.04), 0.1),
        ("wider merge", [0.4, 0.6], slot(10.0, 0.04), 0.2),
        (
            "dovetail",
            [0.04, 0.06],
            vec![[0.0, 0.035], [0.0003, 0.037], [0.0003, 0.028], [0.0, 0.03]],
            default,
        ),
        ("leaning teeth", [0.04, 0.06], teeth, default),
        (
            "rim",
            [0.04, 0.06],
            vec![[0.0, 0.058], [0.0004, 0.058], [0.0004, 0.002], [0.0, 0.002]],
            default,
        ),
        (
            "ridge past the plane",
            [0.04, 0.06],
            slot(1.0, -0.0003),
            default,
        ),
    ];
    for (name, [width, height], joint, merge_distance) in cases {
        // The outer corners are a little off the plane too.
        for (top, bottom) in [(0.0, 0.0), (0.00005, 0.00005)] {
            let mut profile = vec![[bottom, 0.0], [width, 0.0], [width, height], [top, height]];
            profile.extend(&joint);
            let half = extruded(&profile);
            assert_closed(&half);
            let mirror = modifier(ModifierKind::Mirror(MirrorModifier {
                merge_distance,
                ..Default::default()
            }));
            let whole = evaluate_modifiers(&half, &[mirror])
                .unwrap_or_else(|error| panic!("{name}: {error:#}"));
            assert_closed(&whole);
            assert_eq!(bounds(&whole).0.x, -width, "{name}");
            // The feature closes up and nothing else changes.
            let expected = 2.0 * width * height * 0.02;
            assert!(
                (volume(&whole) / expected - 1.0).abs() < 1.0e-3,
                "{name}: {} against {expected}",
                volume(&whole)
            );
            for p in &whole.positions {
                // With many features, corners elsewhere may stay put as well.
                let outer = joint.len() <= 4 && (p.y == 0.0 || p.y == height);
                assert!(!outer || p.x.abs() == width || p.x == 0.0, "{name}: {p}");
            }
        }
    }
    // A step reaches the outer corner itself.
    for depths in [[0.0003, 0.0], [0.0004, 0.0001]] {
        let [upper, lower] = depths;
        let half = extruded(&[
            [lower, 0.0],
            [0.04, 0.0],
            [0.04, 0.06],
            [upper, 0.06],
            [upper, 0.03],
            [lower, 0.03],
        ]);
        let mirror = modifier(ModifierKind::Mirror(MirrorModifier::default()));
        let whole = evaluate_modifiers(&half, &[mirror]).unwrap();
        assert_closed(&whole);
        assert_eq!(bounds(&whole).0.x, -0.04);
        // The lower half of the seam is still straightened.
        assert!(
            whole
                .positions
                .iter()
                .all(|p| p.y != 0.0 || p.x == 0.0 || p.x.abs() == 0.04)
        );
    }
}

#[test]
fn one_folded_quad_does_not_switch_displace_off() {
    let mut base = uv_grid(64);
    for p in &mut base.positions {
        *p = (*p - Vec3::new(0.5, 0.0, 0.5)) * 2.0;
    }
    base.groups = (0..base.faces.len() as u32).collect();
    let displaced = |strength: f32| {
        let modifier = modifier(ModifierKind::Displace(DisplaceModifier {
            strength,
            texture: Some(NoiseTexture {
                size: 0.1,
                ..Default::default()
            }),
            ..Default::default()
        }));
        evaluate_modifiers(&base, &[modifier]).unwrap()
    };
    assert_eq!(displaced(0.2).faces.len(), base.faces.len());
    for strength in [0.4, 1.0] {
        let result = displaced(strength);
        result.validate().unwrap();
        assert_eq!(result.positions.len(), base.positions.len());
        let split = result.faces.len() - base.faces.len();
        assert!(
            (1..1000).contains(&split),
            "{strength}: {split} faces split"
        );
        assert_attributes_aligned(&result);
        // Every triangle keeps the group and the UVs of its quad.
        let uvs = &result.active_uv_map().unwrap().uvs;
        for (index, face) in result.faces.iter().enumerate() {
            let source = &base.faces[result.groups[index] as usize];
            for (&v, uv) in face.iter().zip(&uvs[index]) {
                assert!(source.contains(&v));
                let p = base.positions[v as usize];
                assert!((uv.x - (p.x + 1.0) * 0.5).abs() < 1e-5);
                assert!((uv.y - (p.z + 1.0) * 0.5).abs() < 1e-5);
            }
        }
        let height = result.positions.iter().map(|p| p.y).fold(0.0, f32::max);
        assert!(height > 0.05, "{height}");
    }
    // Sharpening a grid folds quads too, and keeps the rest of the result.
    let bumpy = displaced(0.2);
    let sharpened = evaluate_modifiers(
        &bumpy,
        &[modifier(ModifierKind::Smooth(SmoothModifier {
            factor: -2.0,
            iterations: 1,
            ..Default::default()
        }))],
    )
    .unwrap();
    assert!(sharpened.faces.len() > bumpy.faces.len());
}

#[test]
fn array_merge_is_quick_when_the_distance_dwarfs_the_mesh() {
    // A 20 mm part with 40,401 vertices and the default 10 mm merge distance:
    // comparing every pair would take well over a second.
    let mut part = uv_grid(200);
    for p in &mut part.positions {
        *p *= 0.02;
    }
    let array = modifier(ModifierKind::Array(ArrayModifier {
        count: 3,
        merge: true,
        relative_offset: Vec3::new(1.0, 0.0, 0.0),
        ..Default::default()
    }));
    let start = std::time::Instant::now();
    // Everything within reach merges, whatever that leaves.
    let _ = evaluate_modifiers(&part, std::slice::from_ref(&array));
    assert!(start.elapsed().as_secs_f64() < 1.0, "{:?}", start.elapsed());

    // A thousand copies on top of each other are one long chain per vertex.
    let stacked = modifier(ModifierKind::Array(ArrayModifier {
        count: 1000,
        merge: true,
        merge_distance: 1.0e-4,
        use_relative_offset: false,
        ..Default::default()
    }));
    let base = uv_grid(20);
    let start = std::time::Instant::now();
    let result = evaluate_modifiers(&base, &[stacked]).unwrap();
    assert_eq!(result.positions.len(), base.positions.len());
    assert!(start.elapsed().as_secs_f64() < 5.0, "{:?}", start.elapsed());
}

#[test]
fn bevel_width_zero_is_no_bevel() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    let bevel = |width: f32| {
        modifier(ModifierKind::Bevel(BevelModifier {
            width,
            ..Default::default()
        }))
    };
    scene.add_modifier(id, bevel(0.1)).unwrap();
    scene.set_modifier(id, 0, bevel(0.0)).unwrap();
    assert!(scene.modifier_issues(id, EvalMode::Viewport).is_empty());
    assert_eq!(scene.evaluated_mesh(id, EvalMode::Viewport), Some(&cube()));
    assert!(scene.set_modifier(id, 0, bevel(-0.1)).is_err());
    // Other settings are still checked.
    let mut bad = bevel(0.0);
    if let ModifierKind::Bevel(settings) = &mut bad.kind {
        settings.segments = 0;
    }
    assert!(scene.set_modifier(id, 0, bad).is_err());
}

/// A cube at the origin with a boolean against a cube scaled to `size` at
/// `x`: the scene and both ids.
fn boolean_scene(operation: BooleanOperation, x: f32, size: f32) -> (Scene, u64, u64) {
    let mut scene = Scene::empty();
    let target = scene.add(Primitive::Cube);
    let cutter = scene.add(Primitive::Cube);
    let transform = &mut scene.object_mut(cutter).unwrap().transform;
    transform.translation.x = x;
    transform.scale = Vec3::splat(size);
    scene
        .add_modifier(
            target,
            modifier(ModifierKind::Boolean(BooleanModifier {
                operation,
                object: Some(cutter),
                hole_tolerant: false,
            })),
        )
        .unwrap();
    (scene, target, cutter)
}

#[test]
fn a_boolean_that_removes_everything_leaves_nothing() {
    for (operation, x, size) in [
        (BooleanOperation::Difference, 0.0, 2.0),
        (BooleanOperation::Intersect, 5.0, 1.0),
    ] {
        let (mut scene, target, cutter) = boolean_scene(operation, x, size);
        // A later modifier has nothing to work on and is not run.
        scene
            .add_modifier(target, modifier(ModifierKind::Array(Default::default())))
            .unwrap();
        let mesh = scene.evaluated_mesh(target, EvalMode::Viewport).unwrap();
        assert!(mesh.faces.is_empty() && mesh.positions.is_empty());
        let issues = scene.modifier_issues(target, EvalMode::Viewport);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].index, 0);
        assert!(issues[0].message.contains("Nothing is left"), "{issues:?}");
        // The rest of the scene copes with an object that shows nothing.
        assert!(scene.bounds(target).is_none());
        let down = Ray {
            origin: Vec3::Y * 9.0,
            direction: -Vec3::Y,
        };
        assert_ne!(scene.pick(down).map(|hit| hit.object_id), Some(target));
        scene.validate().unwrap();
        // Applying it is refused, and the base mesh is still there.
        let error = format!("{:#}", scene.apply_modifier(target, 0).unwrap_err());
        assert!(error.contains("empty"), "{error}");
        assert_eq!(scene.object_mesh(target), Some(&cube()));
        // Moved back, the object returns.
        scene.object_mut(cutter).unwrap().transform.translation.x = 1.0;
        scene.object_mut(cutter).unwrap().transform.scale = Vec3::ONE;
        let mesh = scene.evaluated_mesh(target, EvalMode::Viewport).unwrap();
        assert!(!mesh.faces.is_empty());
    }
}

#[test]
fn an_object_with_nothing_left_is_an_empty_boolean_operand() {
    let (mut scene, gone, _) = boolean_scene(BooleanOperation::Difference, 0.0, 2.0);
    let target = scene.add(Primitive::Cube);
    for operation in [
        BooleanOperation::Union,
        BooleanOperation::Difference,
        BooleanOperation::Intersect,
    ] {
        let boolean = modifier(ModifierKind::Boolean(BooleanModifier {
            operation,
            object: Some(gone),
            hole_tolerant: false,
        }));
        if scene.object_modifiers(target).unwrap().is_empty() {
            scene.add_modifier(target, boolean).unwrap();
        } else {
            scene.set_modifier(target, 0, boolean).unwrap();
        }
        let mesh = scene.evaluated_mesh(target, EvalMode::Viewport).unwrap();
        if operation == BooleanOperation::Intersect {
            assert!(mesh.faces.is_empty());
        } else {
            assert_eq!(mesh, &cube());
            assert!(scene.modifier_issues(target, EvalMode::Viewport).is_empty());
        }
    }
}

#[test]
fn changes_that_compute_nothing_keep_the_evaluation() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    scene
        .add_modifier(id, modifier(ModifierKind::Subdivision(Default::default())))
        .unwrap();
    // It fails, so there is an issue to keep on its row.
    scene
        .add_modifier(
            id,
            modifier(ModifierKind::Decimate(DecimateModifier {
                vertex_group: Some("missing".into()),
                ..Default::default()
            })),
        )
        .unwrap();
    scene
        .add_modifier(id, modifier(ModifierKind::Array(Default::default())))
        .unwrap();
    let evaluated =
        |scene: &Scene| scene.evaluated_mesh(id, EvalMode::Viewport).unwrap() as *const Mesh;
    let before = evaluated(&scene);
    let edit = |scene: &mut Scene, change: &dyn Fn(&mut Vec<Modifier>)| {
        change(scene.object_modifiers_mut(id).unwrap());
    };
    edit(&mut scene, &|stack| stack[1].name = "Renamed".into());
    assert_eq!(evaluated(&scene), before, "a new name");
    assert_eq!(
        scene.modifier_issues(id, EvalMode::Viewport)[0].name,
        "Renamed"
    );
    edit(&mut scene, &|stack| stack[2].show_in_render = false);
    assert_eq!(evaluated(&scene), before, "the camera switch");
    edit(&mut scene, &|stack| {
        let mut off = Modifier::new(ModifierKind::Screw(Default::default()));
        off.enabled = false;
        stack.push(off);
    });
    assert_eq!(evaluated(&scene), before, "a disabled modifier");
    // An inactive row above moves the issue's row, so it cannot be reused.
    edit(&mut scene, &|stack| {
        let mut off = Modifier::new(ModifierKind::Screw(Default::default()));
        off.enabled = false;
        stack.insert(0, off);
    });
    assert_eq!(scene.modifier_issues(id, EvalMode::Viewport)[0].index, 2);
    // Anything that matters is evaluated again.
    let faces = scene
        .evaluated_mesh(id, EvalMode::Viewport)
        .unwrap()
        .faces
        .len();
    edit(&mut scene, &|stack| {
        if let ModifierKind::Array(array) = &mut stack[3].kind {
            array.count = 3;
        }
    });
    let more = scene
        .evaluated_mesh(id, EvalMode::Viewport)
        .unwrap()
        .faces
        .len();
    assert_eq!(more * 2, faces * 3);
}

#[test]
fn edits_to_the_base_mesh_are_seen_at_once() {
    let mut scene = Scene::empty();
    let id = scene.add(Primitive::Cube);
    scene
        .add_modifier(id, modifier(ModifierKind::Triangulate(Default::default())))
        .unwrap();
    let height = |scene: &Scene| {
        let mesh = scene.evaluated_mesh(id, EvalMode::Viewport).unwrap();
        mesh.positions.iter().map(|p| p.y).fold(f32::MIN, f32::max)
    };
    assert_eq!(height(&scene), 1.0);
    for step in 2..5 {
        for p in &mut scene.object_mesh_mut(id).unwrap().positions {
            if p.y > 0.0 {
                p.y = step as f32;
            }
        }
        assert_eq!(height(&scene), step as f32);
        // A clone starts from the same evaluation and goes its own way.
        let mut copy = scene.clone();
        assert_eq!(height(&copy), step as f32);
        for p in &mut copy.object_mesh_mut(id).unwrap().positions {
            p.y -= 10.0;
        }
        assert_eq!(height(&copy), step as f32 - 10.0);
        assert_eq!(height(&scene), step as f32);
    }
    // Pointing the object at another mesh counts as a change too.
    let other = scene.add(Primitive::Sphere);
    let mesh_id = scene.object(other).unwrap().data.mesh_id().unwrap();
    if let ObjectData::Mesh { mesh, .. } = &mut scene.object_mut(id).unwrap().data {
        *mesh = mesh_id;
    }
    assert!(
        scene
            .evaluated_mesh(id, EvalMode::Viewport)
            .unwrap()
            .faces
            .len()
            > 100
    );
}
