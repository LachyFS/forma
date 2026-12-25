//! Sculpt brushes, symmetry, masking and per-stroke undo.
use glam::Mat3;
use supersolid_core::sculpt::{
    Brush, BrushFalloff, BrushSettings, Dab, MASK_LAYER, MaskEdit, SculptMesh,
    faces_for_voxel_size, voxel_size_for_faces,
};
use supersolid_core::{History, Mesh, Primitive, Restored, Scene, Vec3};

/// A flat quad grid on the XZ plane spanning -1..1, facing +Y.
fn grid(cells: u32) -> Mesh {
    let side = cells + 1;
    let mut positions = Vec::new();
    for row in 0..side {
        for column in 0..side {
            positions.push(Vec3::new(
                -1.0 + 2.0 * column as f32 / cells as f32,
                0.0,
                -1.0 + 2.0 * row as f32 / cells as f32,
            ));
        }
    }
    let mut faces = Vec::new();
    for row in 0..cells {
        for column in 0..cells {
            let a = row * side + column;
            faces.push(vec![a, a + side, a + side + 1, a + 1]);
        }
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    mesh
}

fn sphere() -> Mesh {
    let mut mesh = Mesh::primitive(Primitive::Sphere);
    mesh.subdivide_checked().unwrap();
    mesh
}

fn settings(brush: Brush) -> BrushSettings {
    BrushSettings {
        symmetry: [false; 3],
        ..BrushSettings::for_brush(brush)
    }
}

fn down_dab(center: Vec3, radius: f32) -> Dab {
    Dab::new(center, radius, Vec3::Y, Vec3::Y)
}

/// The vertex nearest `point`.
fn nearest(mesh: &SculptMesh, point: Vec3) -> usize {
    (0..mesh.vertex_count())
        .min_by(|&a, &b| {
            mesh.positions()[a]
                .distance_squared(point)
                .total_cmp(&mesh.positions()[b].distance_squared(point))
        })
        .unwrap()
}

/// Dabs along X through `z`, from `from` to `to`, at the settings' spacing.
fn stroke_x(mesh: &mut SculptMesh, settings: &BrushSettings, from: f32, to: f32, radius: f32) {
    let step = settings.spacing * radius;
    let mut x = from;
    while x <= to + 1e-6 {
        let center = Vec3::new(x, 0.0, 0.0);
        let hit = mesh
            .raycast(center + Vec3::Y * 5.0, -Vec3::Y)
            .map_or(center, |hit| hit.position);
        let mut dab = down_dab(hit, radius);
        dab.tangent = Vec3::X;
        mesh.apply_dab(settings, &dab);
        x += step;
    }
}

#[test]
fn draw_raises_under_the_brush_and_nowhere_else() {
    let mut mesh = SculptMesh::new(&grid(40));
    let before = mesh.positions().to_vec();
    let moved = mesh.apply_dab(&settings(Brush::Draw), &down_dab(Vec3::ZERO, 0.3));
    assert!(moved > 0);
    let center = nearest(&mesh, Vec3::ZERO);
    let side = nearest(&mesh, Vec3::new(0.2, 0.0, 0.0));
    let rise = mesh.positions()[center].y;
    assert!(rise > 0.0, "the centre rises");
    assert!(mesh.positions()[side].y < rise, "the falloff tapers");
    for (index, (old, new)) in before.iter().zip(mesh.positions()).enumerate() {
        if old.distance(Vec3::ZERO) > 0.3 {
            assert_eq!(old, new, "vertex {index} outside the radius moved");
        }
        assert!((new.x - old.x).abs() < 1e-6 && (new.z - old.z).abs() < 1e-6);
    }
    // The normal of a raised vertex off-centre now tilts away from the centre.
    assert!(mesh.normals()[side].x > 0.0);

    let mut lowered = SculptMesh::new(&grid(40));
    let subtract = BrushSettings {
        subtract: true,
        ..settings(Brush::Draw)
    };
    lowered.apply_dab(&subtract, &down_dab(Vec3::ZERO, 0.3));
    assert!((lowered.positions()[center].y + rise).abs() < 1e-6);
}

#[test]
fn a_full_strength_stroke_raises_about_half_the_radius() {
    for falloff in BrushFalloff::ALL {
        let mut mesh = SculptMesh::new(&grid(80));
        let brush = BrushSettings {
            strength: 1.0,
            falloff,
            front_faces_only: false,
            ..settings(Brush::Draw)
        };
        stroke_x(&mut mesh, &brush, -0.6, 0.6, 0.2);
        let height = mesh.positions()[nearest(&mesh, Vec3::ZERO)].y;
        assert!(
            (0.06..0.16).contains(&height),
            "{falloff:?} stroke raised {height}, expected about 0.1"
        );
    }
}

#[test]
fn inflate_pushes_along_each_vertex_normal() {
    let mut mesh = SculptMesh::new(&sphere());
    let normals = mesh.normals().to_vec();
    let before = mesh.positions().to_vec();
    let brush = BrushSettings {
        strength: 1.0,
        ..settings(Brush::Inflate)
    };
    let top = Vec3::Y;
    mesh.apply_dab(&brush, &down_dab(top, 0.6));
    let mut moved = 0;
    for ((old, new), normal) in before.iter().zip(mesh.positions()).zip(&normals) {
        let delta = *new - *old;
        if delta.length() > 1e-7 {
            moved += 1;
            assert!(
                delta.normalize().dot(*normal) > 0.999,
                "moves along its normal"
            );
            assert!(new.length() > old.length(), "the sphere swells");
        }
    }
    assert!(moved > 10);
}

#[test]
fn smooth_relaxes_noise() {
    let mut source = grid(40);
    for (index, p) in source.positions.iter_mut().enumerate() {
        p.y = if index % 2 == 0 { 0.02 } else { -0.02 };
    }
    let roughness = |mesh: &SculptMesh, radius: f32| {
        let points: Vec<f32> = mesh
            .positions()
            .iter()
            .filter(|p| Vec3::new(p.x, 0.0, p.z).length() < radius)
            .map(|p| p.y.abs())
            .collect();
        points.iter().sum::<f32>() / points.len() as f32
    };
    let mut mesh = SculptMesh::new(&source);
    let before = roughness(&mesh, 0.1);
    for _ in 0..4 {
        mesh.apply_dab(&settings(Brush::Smooth), &down_dab(Vec3::ZERO, 0.4));
    }
    assert!(roughness(&mesh, 0.1) < before * 0.5);
    // Far vertices keep their noise.
    let corner = nearest(&mesh, Vec3::new(0.9, 0.0, 0.9));
    assert_eq!(mesh.positions()[corner].y.abs(), 0.02);

    // Inverted, it sharpens.
    let mut sharpened = SculptMesh::new(&source);
    let enhance = BrushSettings {
        subtract: true,
        ..settings(Brush::Smooth)
    };
    sharpened.apply_dab(&enhance, &down_dab(Vec3::ZERO, 0.4));
    assert!(roughness(&sharpened, 0.1) > before);
}

#[test]
fn grab_drags_the_region_and_returns_exactly() {
    let mut mesh = SculptMesh::new(&grid(40));
    let before = mesh.positions().to_vec();
    let brush = settings(Brush::Grab);
    mesh.begin_stroke();
    let held = mesh.begin_grab(&brush, &down_dab(Vec3::ZERO, 0.3));
    assert!(held > 0);
    let offset = Vec3::new(0.0, 0.25, 0.1);
    mesh.grab_to(offset);
    let center = nearest(&mesh, Vec3::new(0.0, 0.25, 0.1));
    assert!(mesh.positions()[center].distance(before[center] + offset) < 1e-6);
    for (old, new) in before.iter().zip(mesh.positions()) {
        if old.length() > 0.3 {
            assert_eq!(old, new);
        }
    }
    mesh.grab_to(Vec3::ZERO);
    assert_eq!(mesh.positions(), &before[..]);
    assert!(mesh.end_stroke(1).is_some());
}

#[test]
fn flatten_levels_a_bump() {
    let mut source = grid(40);
    for p in &mut source.positions {
        p.y = 0.2 * (-(p.x * p.x + p.z * p.z) / 0.05).exp();
    }
    let mut mesh = SculptMesh::new(&source);
    let top = nearest(&mesh, Vec3::new(0.0, 0.2, 0.0));
    let height = mesh.positions()[top].y;
    let brush = settings(Brush::Flatten);
    for _ in 0..10 {
        let hit = mesh.raycast(Vec3::Y * 5.0, -Vec3::Y).unwrap();
        mesh.apply_dab(&brush, &down_dab(hit.position, 0.5));
    }
    assert!(mesh.positions()[top].y < height * 0.6);
}

#[test]
fn clay_strips_fill_a_square_footprint() {
    let mut mesh = SculptMesh::new(&grid(60));
    let brush = settings(Brush::ClayStrips);
    let mut dab = down_dab(Vec3::ZERO, 0.25);
    dab.tangent = Vec3::X;
    for _ in 0..3 {
        mesh.apply_dab(&brush, &dab);
    }
    let center = nearest(&mesh, Vec3::ZERO);
    // (0.15, 0.15) is outside the circle of radius 0.2 but inside the square.
    let corner = nearest(&mesh, Vec3::new(0.15, 0.0, 0.15));
    assert!(mesh.positions()[center].y > 0.0);
    assert!(mesh.positions()[corner].y > 0.0, "square corners fill too");
    assert!(
        mesh.positions().iter().all(|p| p.y <= 0.25 * 0.18 + 1e-6),
        "clay builds up to its plane, never beyond it"
    );
}

#[test]
fn pinch_pulls_towards_the_centre() {
    let mut mesh = SculptMesh::new(&grid(40));
    let probe = nearest(&mesh, Vec3::new(0.1, 0.0, 0.0));
    let before = mesh.positions()[probe];
    mesh.apply_dab(&settings(Brush::Pinch), &down_dab(Vec3::ZERO, 0.3));
    let after = mesh.positions()[probe];
    assert!(after.x < before.x && after.x > 0.0);
    assert!(after.y.abs() < 1e-6, "pinch slides along the surface");

    let mut magnified = SculptMesh::new(&grid(40));
    let magnify = BrushSettings {
        subtract: true,
        ..settings(Brush::Pinch)
    };
    magnified.apply_dab(&magnify, &down_dab(Vec3::ZERO, 0.3));
    assert!(magnified.positions()[probe].x > before.x);
}

#[test]
fn crease_cuts_a_groove_and_closes_its_sides() {
    let mut mesh = SculptMesh::new(&grid(40));
    let probe = nearest(&mesh, Vec3::new(0.1, 0.0, 0.0));
    let center = nearest(&mesh, Vec3::ZERO);
    mesh.apply_dab(&settings(Brush::Crease), &down_dab(Vec3::ZERO, 0.3));
    assert!(mesh.positions()[center].y < 0.0, "the default cuts in");
    assert!(mesh.positions()[probe].x < 0.1, "the sides pinch together");
}

#[test]
fn masked_vertices_do_not_move() {
    let mut mesh = SculptMesh::new(&grid(40));
    let mask = BrushSettings {
        strength: 1.0,
        falloff: BrushFalloff::Constant,
        ..settings(Brush::Mask)
    };
    mesh.apply_dab(&mask, &down_dab(Vec3::new(-0.2, 0.0, 0.0), 0.25));
    assert!(mesh.has_mask());
    let masked: Vec<usize> = (0..mesh.vertex_count())
        .filter(|&v| mesh.mask()[v] == 1.0)
        .collect();
    assert!(!masked.is_empty());
    let before = mesh.positions().to_vec();
    for brush in [Brush::Draw, Brush::Inflate, Brush::Smooth, Brush::Pinch] {
        mesh.apply_dab(&settings(brush), &down_dab(Vec3::ZERO, 0.5));
    }
    for &v in &masked {
        assert_eq!(mesh.positions()[v], before[v], "masked vertex {v} moved");
    }
    let free = nearest(&mesh, Vec3::new(0.2, 0.0, 0.0));
    assert_ne!(mesh.positions()[free], before[free]);

    // Grab respects the mask too.
    mesh.begin_stroke();
    mesh.begin_grab(&settings(Brush::Grab), &down_dab(Vec3::ZERO, 0.5));
    mesh.grab_to(Vec3::Y);
    for &v in &masked {
        assert_eq!(mesh.positions()[v], before[v]);
    }
    mesh.end_stroke(1);

    // Erasing, inverting and clearing.
    mesh.edit_mask(MaskEdit::Invert);
    assert!(masked.iter().all(|&v| mesh.mask()[v] == 0.0));
    mesh.edit_mask(MaskEdit::Clear);
    assert!(!mesh.has_mask());
    mesh.end_stroke(1);
    let mut fresh = SculptMesh::new(&grid(40));
    fresh.edit_mask(MaskEdit::Fill);
    let erase = BrushSettings {
        subtract: true,
        ..mask
    };
    fresh.apply_dab(&erase, &down_dab(Vec3::ZERO, 0.25));
    assert_eq!(fresh.mask()[nearest(&fresh, Vec3::ZERO)], 0.0);
    assert_eq!(fresh.mask()[nearest(&fresh, Vec3::new(0.9, 0.0, 0.9))], 1.0);
    fresh.end_stroke(1);
}

#[test]
fn x_symmetry_mirrors_every_brush() {
    for brush in [
        Brush::Draw,
        Brush::ClayStrips,
        Brush::Inflate,
        Brush::Crease,
        Brush::Pinch,
        Brush::Flatten,
    ] {
        let mut source = grid(40);
        // A gentle slope gives Flatten something to level.
        for p in &mut source.positions {
            p.y = 0.1 * p.z;
        }
        let mut mesh = SculptMesh::new(&source);
        let brush_settings = BrushSettings {
            symmetry: [true, false, false],
            ..BrushSettings::for_brush(brush)
        };
        let mut dab = down_dab(Vec3::new(0.5, 0.0, 0.0), 0.3);
        dab.tangent = Vec3::Z;
        mesh.apply_dab(&brush_settings, &dab);
        let mut checked = 0;
        for (v, p) in mesh.positions().iter().enumerate() {
            let original = source.positions[v];
            if original.x <= 0.0 {
                continue;
            }
            let mirror = nearest(
                &SculptMesh::new(&source),
                original * Vec3::new(-1.0, 1.0, 1.0),
            );
            let q = mesh.positions()[mirror];
            assert!(
                (p.y - q.y).abs() < 1e-5 && (p.x + q.x).abs() < 1e-5 && (p.z - q.z).abs() < 1e-5,
                "{brush:?}: {p} and its mirror {q} differ"
            );
            if *p != original {
                checked += 1;
            }
            if checked > 20 {
                break;
            }
        }
        assert!(checked > 0, "{brush:?} moved nothing");
    }
}

#[test]
fn overlapping_mirrored_passes_stay_even_and_do_not_add_up() {
    let source = {
        // Bumps that are the same on both sides of X, so every brush has
        // something to work on and only the brush can break the symmetry.
        let mut mesh = grid(40);
        for p in &mut mesh.positions {
            p.y = 0.05 * (9.0 * p.x * p.x).cos() + 0.03 * p.z;
        }
        // The same diagonals on both sides too: triangles instead of quads.
        let half = mesh.faces.len();
        for index in 0..half {
            let [a, b, c, d] = mesh.faces[index][..] else {
                unreachable!()
            };
            let left = mesh.positions[a as usize].x + mesh.positions[c as usize].x < 0.0;
            let (first, second) = if left {
                (vec![a, b, c], vec![a, c, d])
            } else {
                (vec![a, b, d], vec![b, c, d])
            };
            mesh.faces[index] = first;
            mesh.faces.push(second);
        }
        mesh.validate().unwrap();
        mesh
    };
    let mirror: Vec<usize> = {
        let mesh = SculptMesh::new(&source);
        (0..source.positions.len())
            .map(|v| nearest(&mesh, source.positions[v] * Vec3::new(-1.0, 1.0, 1.0)))
            .collect()
    };
    let grab = |mesh: &mut SculptMesh, brush: &BrushSettings, dab: &Dab| {
        mesh.begin_grab(brush, dab);
        mesh.grab_to(Vec3::new(0.05, 0.2, 0.1));
    };
    for brush in [
        Brush::Draw,
        Brush::ClayStrips,
        Brush::Inflate,
        Brush::Crease,
        Brush::Pinch,
        Brush::Flatten,
        Brush::Smooth,
        Brush::Grab,
        Brush::Mask,
    ] {
        for auto_smooth in [0.0, 0.5] {
            let both = BrushSettings {
                symmetry: [true, false, false],
                strength: 0.5,
                auto_smooth,
                ..BrushSettings::for_brush(brush)
            };
            // Close enough to the plane for the passes to overlap.
            let mut mesh = SculptMesh::new(&source);
            for step in 0..6 {
                let z = 0.05 * step as f32;
                let mut dab = down_dab(Vec3::new(0.05, 0.0, z), 0.35);
                dab.tangent = Vec3::Z;
                if brush == Brush::Grab {
                    grab(&mut mesh, &both, &dab);
                    break;
                }
                mesh.apply_dab(&both, &dab);
            }
            let mut changed = 0;
            for (v, p) in mesh.positions().iter().enumerate() {
                let q = mesh.positions()[mirror[v]] * Vec3::new(-1.0, 1.0, 1.0);
                assert!(p.distance(q) < 2e-5, "{brush:?}: {p} and {q}");
                let (m, n) = (mesh.mask()[v], mesh.mask()[mirror[v]]);
                assert!((m - n).abs() < 1e-5, "{brush:?}: mask {m} and {n}");
                changed += usize::from(*p != source.positions[v] || m != 0.0);
            }
            assert!(changed > 50, "{brush:?} changed {changed}");

            // On the plane both passes are the same one, so nothing doubles.
            let one = BrushSettings {
                symmetry: [false; 3],
                ..both.clone()
            };
            let mut dab = down_dab(Vec3::ZERO, 0.35);
            dab.tangent = Vec3::Z;
            let [mirrored, single] = [&both, &one].map(|brush_settings| {
                let mut mesh = SculptMesh::new(&source);
                if brush == Brush::Grab {
                    mesh.begin_grab(brush_settings, &dab);
                    mesh.grab_to(Vec3::new(0.0, 0.2, 0.1));
                } else {
                    mesh.apply_dab(brush_settings, &dab);
                }
                mesh
            });
            for (p, q) in mirrored.positions().iter().zip(single.positions()) {
                assert!(p.distance(*q) < 2e-5, "{brush:?}: {p} instead of {q}");
            }
            for (m, n) in mirrored.mask().iter().zip(single.mask()) {
                assert!((m - n).abs() < 1e-6, "{brush:?}: mask {m} instead of {n}");
            }
        }
    }
}

#[test]
fn front_faces_only_spares_the_far_side() {
    let mut mesh = SculptMesh::new(&sphere());
    let before = mesh.positions().to_vec();
    let brush = BrushSettings {
        falloff: BrushFalloff::Constant,
        ..settings(Brush::Inflate)
    };
    mesh.apply_dab(&brush, &down_dab(Vec3::Y, 3.0));
    for (old, new) in before.iter().zip(mesh.positions()) {
        if old.y < -0.2 {
            assert_eq!(old, new, "a vertex facing away moved");
        }
    }
    let mut both = SculptMesh::new(&sphere());
    let all_sides = BrushSettings {
        front_faces_only: false,
        ..brush
    };
    both.apply_dab(&all_sides, &down_dab(Vec3::Y, 3.0));
    let bottom = nearest(&both, -Vec3::Y);
    assert!(both.positions()[bottom].y < -1.0);
}

#[test]
fn stroke_undo_restores_positions_and_mask_exactly() {
    let mut scene = Scene::empty();
    let object = scene.add(Primitive::Plane);
    *scene.object_mesh_mut(object).unwrap() = grid(30);
    let original = scene.clone();
    let mut history = History::default();
    let mut mesh = SculptMesh::new(scene.object_mesh(object).unwrap());

    // A shaping stroke.
    mesh.begin_stroke();
    stroke_x(&mut mesh, &settings(Brush::Draw), -0.5, 0.5, 0.2);
    let delta = mesh
        .end_stroke(object)
        .expect("the stroke changed something");
    assert!(delta.mask.is_none());
    assert!(
        delta.indices.len() < mesh.vertex_count(),
        "only touched vertices"
    );
    mesh.write_to(scene.object_mesh_mut(object).unwrap(), &delta.indices)
        .unwrap();
    history.checkpoint_vertices(delta);
    let drawn = scene.clone();
    assert_ne!(drawn, original);

    // A mask stroke.
    mesh.begin_stroke();
    mesh.apply_dab(&settings(Brush::Mask), &down_dab(Vec3::ZERO, 0.3));
    let delta = mesh.end_stroke(object).unwrap();
    assert!(delta.mask.is_some());
    mesh.write_to(scene.object_mesh_mut(object).unwrap(), &delta.indices)
        .unwrap();
    history.checkpoint_vertices(delta);
    let masked = scene.clone();
    assert!(
        masked
            .object_mesh(object)
            .unwrap()
            .weight_layer(MASK_LAYER)
            .is_some()
    );

    // Undo both, one at a time.
    let Some(Restored::Vertices {
        object: id,
        indices,
    }) = history.undo_step(&mut scene)
    else {
        panic!("expected a vertex step");
    };
    assert_eq!(id, object);
    mesh.sync_from(scene.object_mesh(object).unwrap(), &indices)
        .unwrap();
    assert!(!mesh.has_mask());
    let layer = scene
        .object_mesh(object)
        .unwrap()
        .weight_layer(MASK_LAYER)
        .unwrap();
    assert!(layer.weights.iter().all(|&w| w == 0.0));
    assert_eq!(
        scene.object_mesh(object).unwrap().positions,
        drawn.object_mesh(object).unwrap().positions
    );
    assert!(history.undo(&mut scene));
    assert_eq!(
        scene.object_mesh(object).unwrap().positions,
        original.object_mesh(object).unwrap().positions,
        "undo restores every position bit for bit"
    );

    // Redo both.
    assert!(history.redo(&mut scene));
    assert!(history.redo(&mut scene));
    assert_eq!(scene, masked);
    let all: Vec<u32> = (0..mesh.vertex_count() as u32).collect();
    mesh.sync_from(scene.object_mesh(object).unwrap(), &all)
        .unwrap();
    assert_eq!(
        mesh.positions(),
        &masked.object_mesh(object).unwrap().positions[..]
    );
    assert!(mesh.has_mask());
}

#[test]
fn whole_mask_edits_undo_as_one_step() {
    let mut scene = Scene::empty();
    let object = scene.add(Primitive::Plane);
    *scene.object_mesh_mut(object).unwrap() = grid(10);
    let mut mesh = SculptMesh::new(scene.object_mesh(object).unwrap());
    let mut history = History::default();
    mesh.edit_mask(MaskEdit::Fill);
    let delta = mesh.end_stroke(object).unwrap();
    assert_eq!(delta.indices.len(), mesh.vertex_count());
    mesh.write_to(scene.object_mesh_mut(object).unwrap(), &delta.indices)
        .unwrap();
    history.checkpoint_vertices(delta);
    let layer = |scene: &Scene| {
        scene
            .object_mesh(object)
            .unwrap()
            .weight_layer(MASK_LAYER)
            .unwrap()
            .weights
            .clone()
    };
    assert!(layer(&scene).iter().all(|&w| w == 1.0));
    assert!(history.undo(&mut scene));
    assert!(layer(&scene).iter().all(|&w| w == 0.0));
    // Nothing changed: no step.
    mesh.edit_mask(MaskEdit::Fill);
    mesh.end_stroke(object);
    mesh.edit_mask(MaskEdit::Fill);
    assert!(mesh.end_stroke(object).is_none());
}

#[test]
fn raycasts_match_brute_force() {
    let mut mesh = SculptMesh::new(&sphere());
    // Make it lumpy so boxes must refit.
    mesh.apply_dab(&settings(Brush::Draw), &down_dab(Vec3::Y, 0.5));
    let mut seed = 7u32;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    };
    for _ in 0..300 {
        let origin = Vec3::new(random(), random(), random()).normalize() * 3.0;
        let target = Vec3::new(random(), random(), random()) * 0.8;
        let direction = target - origin;
        let fast = mesh.raycast(origin, direction).map(|hit| hit.distance);
        let mut slow: Option<f32> = None;
        for t in mesh.triangles() {
            let [a, b, c] = t.map(|v| mesh.positions()[v as usize]);
            if let Some(d) = ray_triangle(origin, direction, a, b, c) {
                slow = Some(slow.map_or(d, |s: f32| s.min(d)));
            }
        }
        match (fast, slow) {
            (Some(f), Some(s)) => assert!((f - s).abs() < 1e-4, "{f} vs {s}"),
            (None, None) => {}
            other => panic!("tree and brute force disagree: {other:?}"),
        }
    }
}

fn ray_triangle(origin: Vec3, direction: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    let ab = b - a;
    let ac = c - a;
    let p = direction.cross(ac);
    let determinant = ab.dot(p);
    if determinant.abs() < 1e-20 {
        return None;
    }
    let s = origin - a;
    let u = s.dot(p) / determinant;
    let q = s.cross(ab);
    let v = direction.dot(q) / determinant;
    if !(0.0..=1.0).contains(&u) || v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = ac.dot(q) / determinant;
    (t > 0.0).then_some(t)
}

#[test]
fn changed_vertices_are_handed_over_once() {
    let mut mesh = SculptMesh::new(&grid(20));
    let mut changed = Vec::new();
    mesh.take_changed(&mut changed);
    assert!(changed.is_empty());
    mesh.apply_dab(&settings(Brush::Draw), &down_dab(Vec3::ZERO, 0.3));
    mesh.take_changed(&mut changed);
    assert!(!changed.is_empty());
    let mut sorted = changed.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), changed.len(), "no duplicates");
    // Moved vertices and their neighbours (whose normals changed) are listed.
    let center = nearest(&mesh, Vec3::ZERO) as u32;
    assert!(changed.contains(&center));
    let mut again = Vec::new();
    mesh.take_changed(&mut again);
    assert!(again.is_empty());
}

#[test]
fn folded_quads_are_split_into_triangles() {
    let mut source = grid(4);
    let mut mesh = SculptMesh::new(&source);
    // Drag one corner of a quad over two of its edges, into a bow tie.
    let corner = nearest(&mesh, Vec3::new(0.0, 0.0, 0.0));
    let target = Vec3::new(0.75, 0.0, 0.25);
    mesh.begin_stroke();
    let brush = BrushSettings {
        falloff: BrushFalloff::Constant,
        ..settings(Brush::Grab)
    };
    mesh.begin_grab(&brush, &down_dab(source.positions[corner], 0.05));
    mesh.grab_to(target - source.positions[corner]);
    let delta = mesh.end_stroke(1).unwrap();
    mesh.write_to(&mut source, &delta.indices).unwrap();
    assert!(source.validate().is_err(), "the fold breaks a quad");
    let invalid = mesh.invalid_faces(&source, &delta.indices);
    assert!(!invalid.is_empty());
    let faces = source.faces.len();
    mesh.split_faces(&mut source, &invalid).unwrap();
    source.validate().unwrap();
    assert_eq!(source.faces.len(), faces + invalid.len());
}

#[test]
fn voxel_size_suggestions_round_trip() {
    let area = 12.0;
    let size = voxel_size_for_faces(area, 120_000);
    assert!((size - 0.01).abs() < 1e-6);
    assert_eq!(faces_for_voxel_size(area, size), 120_000);
    assert_eq!(faces_for_voxel_size(area, 0.0), 0);
    let mesh = SculptMesh::new(&Mesh::primitive(Primitive::Cube));
    assert!((mesh.surface_area() - 24.0).abs() < 1e-4);
    assert!(mesh.is_coarse());
}

#[test]
fn falloff_curves_run_from_one_to_zero() {
    for falloff in BrushFalloff::ALL {
        assert_eq!(falloff.weight(0.0), 1.0, "{falloff:?}");
        assert_eq!(falloff.weight(1.5), 0.0, "{falloff:?}");
        let mut previous = 1.0;
        for step in 1..=10 {
            let weight = falloff.weight(step as f32 / 10.0);
            assert!(weight <= previous + 1e-6, "{falloff:?} rises");
            previous = weight;
        }
    }
}

/// Timings on a million-triangle sphere. Run with
/// `cargo test -p supersolid-core --test sculpt -- --ignored --nocapture`.
#[test]
#[ignore = "benchmark"]
fn bench_million_triangle_strokes() {
    use std::time::Instant;
    let mut source = Mesh::primitive(Primitive::Sphere);
    for _ in 0..5 {
        source.subdivide_checked().unwrap();
    }
    let start = Instant::now();
    let mut mesh = SculptMesh::new(&source);
    println!(
        "prepare {} triangles, {} vertices: {:.1} ms",
        mesh.triangle_count(),
        mesh.vertex_count(),
        start.elapsed().as_secs_f64() * 1e3
    );
    let mut changed = Vec::new();
    for (brush, radius, symmetry) in [
        (Brush::Draw, 0.16, false),
        (Brush::Draw, 0.16, true),
        (Brush::Draw, 0.4, true),
        (Brush::ClayStrips, 0.16, true),
        (Brush::Smooth, 0.16, true),
        (Brush::Inflate, 0.16, true),
        (Brush::Crease, 0.16, true),
        (Brush::Mask, 0.16, true),
    ] {
        let settings = BrushSettings {
            symmetry: [symmetry, false, false],
            auto_smooth: 0.0,
            ..BrushSettings::for_brush(brush)
        };
        mesh.begin_stroke();
        let dabs = 200;
        let mut vertices = 0;
        let mut raycast = 0.0;
        let start = Instant::now();
        for step in 0..dabs {
            let angle = step as f32 / dabs as f32 * 1.5;
            let origin = Vec3::new(angle.sin() * 0.6 + 0.2, 0.5, 3.0);
            let ray = Instant::now();
            let Some(hit) = mesh.raycast(origin, -Vec3::Z) else {
                continue;
            };
            raycast += ray.elapsed().as_secs_f64();
            let mut dab = Dab::new(hit.position, radius, hit.normal, Vec3::Z);
            dab.tangent = Vec3::X;
            vertices += mesh.apply_dab(&settings, &dab);
            changed.clear();
            mesh.take_changed(&mut changed);
        }
        let elapsed = start.elapsed().as_secs_f64();
        let delta = mesh.end_stroke(1).unwrap();
        println!(
            "{:<11} r {radius} symmetry {symmetry:<5}: {:.3} ms per dab ({:.3} ms raycast), {} vertices per dab, undo step {} vertices",
            brush.label(),
            elapsed * 1e3 / dabs as f64,
            raycast * 1e3 / dabs as f64,
            vertices / dabs,
            delta.indices.len(),
        );
    }
    // Grab: every pointer move re-poses the whole grabbed region.
    let settings = BrushSettings::for_brush(Brush::Grab);
    mesh.begin_stroke();
    let hit = mesh.raycast(Vec3::new(0.0, 0.0, 3.0), -Vec3::Z).unwrap();
    let held = mesh.begin_grab(&settings, &Dab::new(hit.position, 0.4, hit.normal, Vec3::Z));
    let start = Instant::now();
    for step in 0..100 {
        mesh.grab_to(Vec3::new(0.0, step as f32 * 0.002, 0.0));
        changed.clear();
        mesh.take_changed(&mut changed);
    }
    println!(
        "Grab r 0.4: {:.3} ms per move, {held} vertices",
        start.elapsed().as_secs_f64() * 1e3 / 100.0
    );
    mesh.end_stroke(1);
}

#[test]
fn a_ray_along_the_tree_boxes_still_hits() {
    // Straight down onto the crossing of the grid's middle lines, where the
    // tree's boxes meet.
    let mesh = SculptMesh::new(&grid(40));
    for x in [-1.0, -0.5, 0.0, 0.05, 0.5, 1.0] {
        for z in [-1.0, -0.25, 0.0, 0.5, 1.0] {
            let origin = Vec3::new(x, 5.0, z);
            let hit = mesh.raycast(origin, -Vec3::Y);
            assert!(hit.is_some_and(|hit| hit.distance == 5.0), "{x} {z}");
        }
    }
    assert!(
        mesh.raycast(Vec3::new(1.5, 5.0, 0.0), -Vec3::Y).is_none(),
        "beside the grid"
    );
}

#[test]
fn a_scaled_working_copy_sculpts_the_scaled_shape() {
    let source = sphere();
    let scale = Vec3::new(3.7, 0.3, 1.1);
    let mut stretched = source.clone();
    for p in &mut stretched.positions {
        *p *= scale;
    }
    for brush in [Brush::Draw, Brush::Inflate, Brush::Smooth, Brush::Pinch] {
        let mut mesh = SculptMesh::with_stretch(&source, Mat3::from_diagonal(scale));
        let mut expected = SculptMesh::new(&stretched);
        let hit = expected
            .raycast(Vec3::new(0.4, 5.0, 0.1), -Vec3::Y)
            .unwrap();
        let dab = Dab::new(hit.position, 0.5, hit.normal, Vec3::Y);
        assert!(expected.apply_dab(&settings(brush), &dab) > 0);
        mesh.apply_dab(&settings(brush), &dab);
        assert_eq!(mesh.positions(), expected.positions(), "{brush:?}");

        // The mesh gets the shape without the scale, and undo is exact.
        let mut written = source.clone();
        let mut delta = mesh.end_stroke(7).unwrap();
        mesh.write_stroke(&mut written, &mut delta).unwrap();
        for (v, p) in written.positions.iter().enumerate() {
            let shown = *p * scale;
            assert!(shown.distance(expected.positions()[v]) < 1.0e-5);
            let (position, normal) = mesh.mesh_vertex(v);
            assert!(position.distance(*p) < 1.0e-5);
            let world = (normal / scale).normalize();
            assert!(world.distance(expected.normals()[v]) < 1.0e-3);
        }
        for (&v, old) in delta.indices.iter().zip(&delta.positions) {
            assert_eq!(*old, source.positions[v as usize]);
        }
        mesh.sync_from(&source, &delta.indices).unwrap();
        assert_eq!(
            mesh.positions(),
            SculptMesh::with_stretch(&source, Mat3::from_diagonal(scale)).positions()
        );
    }
}

#[test]
fn a_scaled_working_copy_measures_and_masks_the_mesh_itself() {
    let source = sphere();
    let scale = Vec3::new(3.7, 0.3, 1.1);
    let mut mesh = SculptMesh::with_stretch(&source, Mat3::from_diagonal(scale));
    let area = SculptMesh::new(&source).surface_area();
    assert!((mesh.surface_area() - area).abs() < area * 1.0e-4);
    // Masking alone leaves every position as it was, to the bit.
    mesh.edit_mask(MaskEdit::Fill);
    let mut masked = source.clone();
    let mut delta = mesh.end_stroke(7).unwrap();
    mesh.write_stroke(&mut masked, &mut delta).unwrap();
    assert_eq!(masked.positions, source.positions);
}

/// What a turn between two uneven scales leaves of the shape besides the
/// last turn: scale and shear.
const SHEAR: Mat3 = Mat3::from_cols(
    Vec3::new(2.8, 0.0, 0.0),
    Vec3::new(0.4, 0.9, 0.0),
    Vec3::new(-2.6, 0.2, 0.35),
);

#[test]
fn a_sheared_working_copy_mirrors_across_the_planes_of_the_mesh() {
    let source = grid(80);
    let settings = BrushSettings {
        symmetry: [true, false, false],
        falloff: BrushFalloff::Constant,
        front_faces_only: false,
        ..settings(Brush::Draw)
    };
    let mut mesh = SculptMesh::with_stretch(&source, SHEAR);
    let shown = mesh.positions().to_vec();
    let place = Vec3::new(0.6, 0.0, 0.25);
    let centers = [place, place * Vec3::new(-1.0, 1.0, 1.0)].map(|p| SHEAR * p);
    let normal = (SHEAR.inverse().transpose() * Vec3::Y).normalize();
    mesh.apply_dab(&settings, &Dab::new(centers[0], 0.3, normal, normal));
    let mut moved = 0;
    for (before, after) in shown.iter().zip(mesh.positions()) {
        let distance = centers.map(|c| c.distance(*before));
        let near = distance[0].min(distance[1]);
        // The rim itself may round either way.
        if (near - 0.3).abs() > 1.0e-4 {
            assert_eq!(before != after, near < 0.3, "{before} is {near} away");
        }
        moved += u32::from(before != after);
    }
    assert!(moved > 20, "{moved} vertices");

    // Grab: the other half follows the pointer's mirror image in the mesh.
    let mut mesh = SculptMesh::with_stretch(&source, SHEAR);
    mesh.begin_grab(&settings, &Dab::new(centers[0], 0.3, normal, normal));
    let offset = Vec3::new(0.1, 0.05, -0.02);
    mesh.grab_to(SHEAR * offset);
    let strength = settings.strength;
    for (side, center) in [1.0, -1.0].into_iter().zip(centers) {
        let held = (0..shown.len())
            .min_by(|&a, &b| {
                let d = |v: usize| shown[v].distance_squared(center);
                d(a).total_cmp(&d(b))
            })
            .unwrap();
        let pulled = mesh.mesh_vertex(held).0 - source.positions[held];
        let expected = offset * Vec3::new(side, 1.0, 1.0) * strength;
        assert!(pulled.distance(expected) < 1.0e-5, "{pulled}, {expected}");
    }
}

#[test]
fn a_restretched_working_copy_is_a_new_one() {
    let source = sphere();
    let mut mesh = SculptMesh::new(&source);
    let hit = mesh.raycast(Vec3::new(0.2, 3.0, 0.1), -Vec3::Y).unwrap();
    let dab = Dab::new(hit.position, 0.4, hit.normal, Vec3::Y);
    mesh.apply_dab(&settings(Brush::Draw), &dab);
    assert!(mesh.restretch(&source, SHEAR).is_err(), "mid stroke");
    let mut delta = mesh.end_stroke(7).unwrap();
    let mut sculpted = source.clone();
    mesh.write_stroke(&mut sculpted, &mut delta).unwrap();
    let mut waiting = Vec::new();
    mesh.take_changed(&mut waiting);

    for stretch in [
        SHEAR,
        Mat3::from_diagonal(Vec3::new(4.0, 0.2, 1.0)),
        Mat3::IDENTITY,
    ] {
        mesh.restretch(&sculpted, stretch).unwrap();
        let fresh = SculptMesh::with_stretch(&sculpted, stretch);
        assert_eq!(mesh.positions(), fresh.positions());
        for (a, b) in mesh.normals().iter().zip(fresh.normals()) {
            assert!(a.distance(*b) < 1.0e-5, "{a}, {b}");
        }
        assert_eq!(mesh.bounds(), fresh.bounds());
        for (x, z) in [(0.0, 0.0), (0.3, 0.1), (-0.5, 0.2)] {
            let origin = stretch * Vec3::new(x, 0.0, z) + Vec3::Y * 9.0;
            let hit = |mesh: &SculptMesh| mesh.raycast(origin, -Vec3::Y).unwrap().distance;
            assert!((hit(&mesh) - hit(&fresh)).abs() < 1.0e-5, "{x} {z}");
        }
        // The mesh is as it was, so there is nothing to send to a view.
        waiting.clear();
        mesh.take_changed(&mut waiting);
        assert!(waiting.is_empty(), "{} vertices changed", waiting.len());
    }
}

#[test]
fn restretching_keeps_the_changes_a_view_waits_for() {
    let source = sphere();
    let mut mesh = SculptMesh::new(&source);
    assert!(mesh.edit_mask(MaskEdit::Fill) > 0);
    let mut masked = source.clone();
    let mut delta = mesh.end_stroke(7).unwrap();
    mesh.write_stroke(&mut masked, &mut delta).unwrap();
    mesh.restretch(&masked, SHEAR).unwrap();
    let mut changed = Vec::new();
    mesh.take_changed(&mut changed);
    assert_eq!(changed.len(), mesh.vertex_count());
    assert!(mesh.mask().iter().all(|&m| m == 1.0));
}
