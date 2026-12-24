//! CPU preparation benchmark and byte-for-byte oracle for mesh-space preparation.
//! Run: cargo test -p supersolid-render --release geometry_preparation_benchmark -- --ignored --nocapture
//! SUPERSOLID_GEOMETRY_BENCH selects baseline, optimized, or both (the default).
use super::*;
use std::{collections::HashSet, hint::black_box, path::Path, time::Instant};
use supersolid_core::{Material, Mesh, Primitive};

fn linked_scene(count: usize) -> Scene {
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Sphere);
    let object = scene.object(id).unwrap();
    let mesh = object.data.mesh_id().unwrap();
    let materials = object.data.material_ids().to_vec();
    for i in 1..count {
        let id = scene
            .instantiate_mesh(format!("Sphere {i}"), mesh, materials.clone())
            .unwrap();
        scene.object_mut(id).unwrap().transform.translation =
            Vec3::new((i % 16) as f32 * 2.5, (i / 16) as f32 * 2.5, 0.0);
    }
    scene
}

fn dense_scene(size: u32) -> Scene {
    let mut scene = Scene::default();
    scene.objects.clear();
    let mut mesh = Mesh {
        positions: Vec::new(),
        faces: Vec::new(),
        groups: Vec::new(),
        ..Default::default()
    };
    for y in 0..=size {
        for x in 0..=size {
            let x = x as f32 / size as f32;
            let y = y as f32 / size as f32;
            mesh.positions
                .push(Vec3::new(x, y, (x * 12.0).sin() * (y * 8.0).cos() * 0.05));
        }
    }
    for y in 0..size {
        for x in 0..size {
            let a = y * (size + 1) + x;
            mesh.faces.push(vec![a, a + 1, a + size + 2, a + size + 1]);
        }
    }
    let mesh = scene.create_mesh_data("Dense grid", mesh).unwrap();
    let material = scene
        .create_material_data("Grid", Material::default())
        .unwrap();
    scene
        .instantiate_mesh("Dense grid", mesh, vec![material])
        .unwrap();
    scene
}

/// A mesh as the kernel makes them: a group for every face of the solid, each
/// with vertices of its own, meeting its neighbours only by position.
fn solid_scene() -> Scene {
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Cylinder);
    let mesh = scene.object_mesh_mut(id).unwrap();
    mesh.subdivide();
    let sides = |n: Vec3| [n.x > 0.5, n.y > 0.5, n.y < -0.5, n.z > 0.5].map(u32::from);
    mesh.groups = (0..mesh.faces.len())
        .map(|face| {
            sides(mesh.face_normal(face))
                .iter()
                .fold(0, |all, side| all * 2 + side)
        })
        .collect();
    let mut own = HashMap::new();
    let mut positions = Vec::new();
    for (face, group) in mesh.faces.iter_mut().zip(&mesh.groups) {
        for vertex in face {
            *vertex = *own.entry((*group, *vertex)).or_insert_with(|| {
                positions.push(mesh.positions[*vertex as usize]);
                positions.len() as u32 - 1
            });
        }
    }
    mesh.positions = positions;
    scene
}

fn bundled_v8() -> Scene {
    Scene::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/scenes/v8-engine.supersolid"),
    )
    .unwrap()
}

fn assert_geometry_matches(scene: &Scene) {
    let expected = reference_geometry(scene);
    let actual = Geometry::from_scene(scene);
    assert_eq!(actual.triangles.len(), expected.triangles.len());
    assert_eq!(
        bytemuck::cast_slice::<Triangle, u8>(&actual.triangles),
        bytemuck::cast_slice::<Triangle, u8>(&expected.triangles),
        "triangle attributes/order changed"
    );
    assert_eq!(
        bytemuck::cast_slice::<Node, u8>(&actual.nodes),
        bytemuck::cast_slice::<Node, u8>(&expected.nodes),
        "BVH nodes changed"
    );
    assert_eq!(actual.lights, expected.lights);
}

#[test]
fn mesh_preparation_matches_reference_scenes() {
    let mut grouped = dense_scene(8);
    let id = grouped.objects[0].id;
    let mesh = grouped.object_mesh_mut(id).unwrap();
    mesh.groups = (0..mesh.faces.len() as u32).map(|face| face / 5).collect();
    for scene in [
        Scene::default(),
        bundled_v8(),
        linked_scene(6),
        dense_scene(16),
        grouped,
        solid_scene(),
    ] {
        assert_geometry_matches(&scene);
    }
}

#[test]
fn mesh_preparation_preserves_linked_materials_transforms_and_rebuilds() {
    let mut scene = linked_scene(4);
    let ids: Vec<_> = scene.objects.iter().map(|object| object.id).collect();
    let emissive = scene
        .create_material_data(
            "Instance material",
            Material {
                base_color: Vec3::new(0.8, 0.1, 0.3),
                emission_luminance: 3.0,
                emission_color: Vec3::new(1.0 / 3.0, 2.0 / 3.0, 1.0),
                base_metalness: 0.9,
                specular_roughness: 0.06,
                ..Material::default()
            },
        )
        .unwrap();
    if let supersolid_core::ObjectData::Mesh { materials, .. } =
        &mut scene.object_mut(ids[1]).unwrap().data
    {
        materials[0] = emissive;
    }
    scene.object_mut(ids[0]).unwrap().transform.scale = Vec3::new(-1.0, 0.1, 2.0);
    scene.object_mut(ids[1]).unwrap().transform.rotation = Vec3::new(0.2, 1.1, -0.6);
    scene.object_mut(ids[2]).unwrap().visible = false;
    let parent = scene.add_empty("Parent").unwrap();
    scene.object_mut(parent).unwrap().transform.rotation = Vec3::new(0.1, 0.3, 0.8);
    scene.object_mut(parent).unwrap().transform.scale = Vec3::new(0.7, 2.0, 0.2);
    scene.set_parent(ids[3], Some(parent), false).unwrap();
    assert_geometry_matches(&scene);

    // Prepared mesh data belongs to one build: edits must affect every instance
    // on the next build, even when mesh IDs and object transforms do not change.
    scene.object_mesh_mut(ids[0]).unwrap().positions[0] += Vec3::new(0.02, 0.03, 0.01);
    scene
        .object_material_mut(ids[1])
        .unwrap()
        .set_emission(Vec3::ZERO);
    scene.object_material_mut(ids[1]).unwrap().shader = supersolid_core::ShaderKind::Custom;
    scene.object_mut(ids[2]).unwrap().visible = true;
    assert_geometry_matches(&scene);
}

#[test]
fn triangles_take_their_faces_slot_material_per_linked_object() {
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Cube);
    let color = |rgb: Vec3| Material {
        base_color: rgb,
        specular_roughness: 0.3,
        ..Material::default()
    };
    let blue = scene
        .create_material_data("Blue", color(Vec3::new(0.05, 0.1, 0.9)))
        .unwrap();
    let red = scene
        .create_material_data("Red", color(Vec3::new(0.9, 0.05, 0.05)))
        .unwrap();
    let green = scene
        .create_material_data(
            "Green",
            Material {
                emission_luminance: 2.0,
                ..color(Vec3::new(0.1, 0.8, 0.1))
            },
        )
        .unwrap();
    scene.assign_material(id, 0, blue).unwrap();
    scene.push_material_slot(id, red).unwrap();
    let mesh = scene.object(id).unwrap().mesh_id().unwrap();
    let top = {
        let mesh = scene.object_mesh(id).unwrap();
        (0..mesh.faces.len())
            .find(|&f| mesh.face_normal(f).y > 0.99)
            .unwrap()
    };
    scene.assign_faces_to_slot(id, [top], 1).unwrap();
    // A linked copy whose slot 1 is green (and emissive): same mesh data,
    // its own slot materials.
    let linked = scene
        .instantiate_mesh("Linked", mesh, vec![blue, green])
        .unwrap();
    scene.object_mut(linked).unwrap().transform.translation = Vec3::new(3.0, 0.0, 0.0);
    assert_geometry_matches(&scene);

    let index = |id: u64| scene.materials.iter().position(|m| m.id == id).unwrap() as f32;
    let triangles = Geometry::collect(&scene);
    assert_eq!(triangles.len(), 24);
    let is_top = |t: &Triangle| [t.v0, t.v1, t.v2].iter().all(|v| v[1] > 0.99);
    for t in &triangles {
        let second = t.v0[0] > 1.5;
        let (material, rgb) = match (is_top(t), second) {
            (true, false) => (index(red), Vec3::new(0.9, 0.05, 0.05)),
            (true, true) => (index(green), Vec3::new(0.1, 0.8, 0.1)),
            (false, _) => (index(blue), Vec3::new(0.05, 0.1, 0.9)),
        };
        assert_eq!(t.generated0[3], material);
        assert!((Vec3::from_slice(&t.base_color) - rgb).abs().max_element() < 1.0e-6);
        assert_eq!(t.params[1], 0.3);
    }
    // Only the linked object's top (green, emissive) is a light.
    let geometry = Geometry::from_scene(&scene);
    assert_eq!(geometry.lights.len(), 2);
    assert!(geometry.lights.iter().all(|&i| {
        let t = &geometry.triangles[i as usize];
        is_top(t) && t.v0[0] > 1.5
    }));
    // Removing slot 1 from either linked object moves the top to slot 0.
    let blue_index = index(blue);
    scene.remove_material_slot(linked, 1).unwrap();
    assert_eq!(scene.material_slots(id), &[blue]);
    assert!(
        Geometry::collect(&scene)
            .iter()
            .all(|t| t.generated0[3] == blue_index)
    );
}

#[test]
fn mesh_preparation_preserves_creases_concavity_and_degenerate_faces() {
    let mut scene = Scene::default();
    scene.objects.clear();
    let id = scene.add(Primitive::Cube);
    let mesh = scene.object_mesh_mut(id).unwrap();
    mesh.positions = vec![Vec3::ZERO, Vec3::X];
    mesh.faces.clear();
    for angle in [0.0_f32, 44.999, 45.0, 45.001, 90.0, 180.0] {
        let angle = angle.to_radians();
        mesh.positions
            .push(Vec3::new(0.0, angle.cos(), angle.sin()));
        mesh.faces.push(vec![0, 1, mesh.positions.len() as u32 - 1]);
    }
    let start = mesh.positions.len() as u32;
    mesh.positions.extend([
        Vec3::new(3.0, 0.0, 0.0),
        Vec3::new(5.0, 0.0, 0.0),
        Vec3::new(5.0, 2.0, 0.0),
        Vec3::new(4.0, 0.4, 0.0),
        Vec3::new(3.0, 2.0, 0.0),
    ]);
    mesh.faces.push((start..start + 5).collect());
    mesh.faces.push(vec![0, 0, 1]);
    mesh.faces.push(vec![0, 1]);
    mesh.faces.push(Vec::new());
    mesh.positions.push(Vec3::new(30.0, 0.0, 0.0));
    assert_geometry_matches(&scene);

    let mesh = scene.object_mesh_mut(id).unwrap();
    mesh.positions.clear();
    mesh.faces.clear();
    assert_geometry_matches(&scene);
}

#[test]
#[ignore = "release-mode CPU measurement; no timing thresholds"]
fn geometry_preparation_benchmark() {
    let selected = std::env::var("SUPERSOLID_GEOMETRY_BENCH").unwrap_or_else(|_| "both".into());
    let samples = std::env::var("SUPERSOLID_GEOMETRY_SAMPLES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(31)
        .max(1);
    println!(
        "geometry preparation: samples={samples} warmup=5; includes BVH construction and output destruction"
    );
    for (name, scene) in [
        ("default", Scene::default()),
        ("v8", bundled_v8()),
        ("linked-128", linked_scene(128)),
        ("dense-128", dense_scene(128)),
    ] {
        assert_geometry_matches(&scene);
        println!(
            "{name} objects={} triangles={}",
            scene.objects.len(),
            Geometry::from_scene(&scene).triangles.len()
        );
        let operations: Vec<_> = [
            ("baseline", reference_geometry as fn(&Scene) -> Geometry),
            ("optimized", Geometry::from_scene),
        ]
        .into_iter()
        .filter(|(label, _)| selected == "both" || selected == *label)
        .collect();
        assert!(
            !operations.is_empty(),
            "SUPERSOLID_GEOMETRY_BENCH must be baseline, optimized, or both"
        );
        let mut timings = vec![Vec::with_capacity(samples); operations.len()];
        for _ in 0..5 {
            for (_, operation) in &operations {
                black_box(operation(black_box(&scene)));
            }
        }
        // Alternate order within each paired sample to reduce allocator and CPU
        // frequency drift when comparing implementations in the same process.
        for sample in 0..samples {
            for step in 0..operations.len() {
                let index = (sample + step) % operations.len();
                let start = Instant::now();
                black_box(operations[index].1(black_box(&scene)));
                timings[index].push(start.elapsed().as_secs_f64() * 1000.0);
            }
        }
        for ((label, _), mut timings) in operations.into_iter().zip(timings) {
            timings.sort_by(f64::total_cmp);
            println!(
                "  {label} median_ms={:.3} p95_ms={:.3}",
                timings[samples / 2],
                timings[(samples * 95 / 100).min(samples - 1)]
            );
        }
    }
}

// Preserve the original per-object implementation as an independent correctness
// oracle and benchmark baseline. It intentionally does not share preparation helpers.
fn reference_geometry(scene: &Scene) -> Geometry {
    let mut triangles = Vec::new();
    for (object_index, object) in scene.objects.iter().enumerate() {
        if !scene.is_effectively_visible(object.id) {
            continue;
        }
        let Some(instance) = scene.mesh_instance(object.id) else {
            continue;
        };
        let transform = instance.world_transform;
        let normal_transform = transform.inverse().transpose();
        let mesh = instance.mesh;
        let min = mesh
            .positions
            .iter()
            .copied()
            .fold(Vec3::splat(f32::INFINITY), Vec3::min);
        let max = mesh
            .positions
            .iter()
            .copied()
            .fold(Vec3::splat(f32::NEG_INFINITY), Vec3::max);
        let span = (max - min).max(Vec3::splat(1e-6));
        let generated: Vec<_> = mesh.positions.iter().map(|p| (*p - min) / span).collect();
        // Each face draws with its slot's material, clamped to the last slot.
        let slot_material = |polygon: usize| {
            let slots = object.data.material_ids();
            let slot = (mesh.face_material(polygon) as usize).min(slots.len().saturating_sub(1));
            let index = slots
                .get(slot)
                .and_then(|id| scene.materials.iter().position(|m| m.id == *id))
                .unwrap_or(0);
            (index, &scene.materials[index].material)
        };
        let indices = mesh.triangles();
        let polygons = mesh
            .triangles_with_faces()
            .into_iter()
            .map(|(_, polygon)| polygon);
        let positions: Vec<_> = mesh
            .positions
            .iter()
            .map(|p| transform.transform_point3(*p))
            .collect();
        let edges: HashSet<_> = mesh
            .display_edges()
            .into_iter()
            .map(|[a, b]| edge_key(a, b))
            .collect();
        let features = reference_features(mesh, &edges);
        // Corners on a feature line, so a triangle that touches a line only at
        // a vertex still inks the join and curved lines do not bead.
        let feature_vertices: HashSet<u32> = features.iter().flat_map(|&(a, b)| [a, b]).collect();
        // Classify creases and angle-weight in mesh space, then transform
        // normals with the inverse transpose. Nonuniform object scaling must
        // not change smoothing groups or create seams on a flattened sphere.
        let mut adjacent = vec![Vec::<(Vec3, f32)>::new(); positions.len()];
        let face_normals: Vec<_> = indices
            .iter()
            .map(|face| {
                let [a, b, c] = face.map(|index| mesh.positions[index as usize]);
                let n = (b - a).cross(c - a).normalize_or_zero();
                for corner in 0..3 {
                    let p = mesh.positions[face[corner] as usize];
                    let e0 =
                        (mesh.positions[face[(corner + 1) % 3] as usize] - p).normalize_or_zero();
                    let e1 =
                        (mesh.positions[face[(corner + 2) % 3] as usize] - p).normalize_or_zero();
                    let angle = e0.dot(e1).clamp(-1.0, 1.0).acos();
                    adjacent[face[corner] as usize].push((n, angle));
                }
                n
            })
            .collect();
        for ((face, geometric), polygon) in indices.iter().zip(face_normals).zip(polygons) {
            if geometric.length_squared() < 0.5 {
                continue;
            }
            let normals = face.map(|index| {
                let normal = adjacent[index as usize]
                    .iter()
                    .filter(|(normal, _)| normal.dot(geometric) > std::f32::consts::FRAC_1_SQRT_2)
                    .map(|(normal, angle)| *normal * *angle)
                    .sum::<Vec3>()
                    .normalize_or_zero();
                normal_transform
                    .transform_vector3(normal)
                    .normalize_or_zero()
            });
            let mut edge_bits = 0u32;
            let mut feature_bits = 0u32;
            for corner in 0..3 {
                let key = edge_key(face[(corner + 1) % 3], face[(corner + 2) % 3]);
                if edges.contains(&key) {
                    edge_bits |= 1 << corner;
                }
                if features.contains(&key) {
                    feature_bits |= 1 << corner;
                }
                if feature_vertices.contains(&face[corner]) {
                    feature_bits |= 8 << corner;
                }
            }
            let (material_index, material) = slot_material(polygon);
            let mut triangle = Triangle {
                generated0: generated[face[0] as usize]
                    .extend(material_index as f32)
                    .to_array(),
                generated1: generated[face[1] as usize]
                    .extend(feature_bits as f32)
                    .to_array(),
                generated2: vec4(generated[face[2] as usize]),
                v0: vec4(positions[face[0] as usize]),
                v1: vec4(positions[face[1] as usize]),
                v2: vec4(positions[face[2] as usize]),
                n0: vec4(normals[0]),
                n1: vec4(normals[1]),
                n2: vec4(normals[2]),
                base_color: vec4(material.base_color.clamp(Vec3::ZERO, Vec3::ONE)),
                emission: material
                    .emission()
                    .max(Vec3::ZERO)
                    .extend(f32::from(
                        material.shader == supersolid_core::ShaderKind::Custom,
                    ))
                    .to_array(),
                params: [
                    material.resolved_metalness().clamp(0.0, 1.0),
                    material.specular_roughness.clamp(0.02, 1.0),
                    (object_index + 1) as f32,
                    edge_bits as f32,
                ],
            };
            if let Some(uvs) = mesh
                .active_uv_map()
                .and_then(|map| super::corner_uvs(mesh, map, polygon, *face))
            {
                triangle.set_uvs(uvs);
            }
            triangles.push(triangle);
        }
    }
    Geometry::build(triangles)
}

fn edge_key(a: u32, b: u32) -> (u32, u32) {
    (a.min(b), a.max(b))
}

fn reference_brep_features(mesh: &Mesh, edges: &HashSet<(u32, u32)>) -> HashSet<(u32, u32)> {
    // Part tessellations keep each B-rep face's vertices apart (so edges
    // shade sharp), so count edge uses by position, not by index: a real
    // B-rep edge is met by two faces at an angle, a seam between coplanar
    // faces by two at the same angle, and a T-junction inside a face (a
    // dotted crack) by only one.
    let (min, max) = mesh.positions.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
    );
    let step = ((max - min).length() * 1.0e-5).max(1.0e-9);
    let cell = |index: u32| {
        let p = mesh.positions[index as usize] / step;
        (p.x.round() as i64, p.y.round() as i64, p.z.round() as i64)
    };
    let at = |(a, b): (u32, u32)| {
        let (a, b) = (cell(a), cell(b));
        if a <= b { (a, b) } else { (b, a) }
    };
    // position key -> (first side's normal, uses, bent)
    type Cell = (i64, i64, i64);
    let mut sides: HashMap<(Cell, Cell), (Vec3, u32, bool)> = HashMap::with_capacity(edges.len());
    for (index, face) in mesh.faces.iter().enumerate() {
        let mut normal = None;
        for (&a, &b) in face
            .iter()
            .zip(face.iter().cycle().skip(1))
            .take(face.len())
        {
            let key = edge_key(a, b);
            if a == b || !edges.contains(&key) {
                continue;
            }
            let n = *normal.get_or_insert_with(|| mesh.face_normal(index));
            sides
                .entry(at(key))
                .and_modify(|(first, uses, bent)| {
                    *uses += 1;
                    *bent |= first.dot(n) < COPLANAR_COS;
                })
                .or_insert((n, 1, false));
        }
    }
    edges
        .iter()
        .copied()
        .filter(|key| {
            sides
                .get(&at(*key))
                .is_some_and(|(_, uses, bent)| *uses > 1 && *bent)
        })
        .collect()
}

fn reference_features(mesh: &Mesh, edges: &HashSet<(u32, u32)>) -> HashSet<(u32, u32)> {
    if mesh.has_groups() {
        return reference_brep_features(mesh, edges);
    }
    let mut normals: HashMap<(u32, u32), (Vec3, u32, bool)> = HashMap::with_capacity(edges.len());
    for (index, face) in mesh.faces.iter().enumerate() {
        let normal = mesh.face_normal(index);
        for (&a, &b) in face
            .iter()
            .zip(face.iter().cycle().skip(1))
            .take(face.len())
        {
            if a == b {
                continue;
            }
            normals
                .entry(edge_key(a, b))
                .and_modify(|(first, uses, crease)| {
                    *uses += 1;
                    *crease |= first.dot(normal) < FEATURE_CREASE_COS;
                })
                .or_insert((normal, 1, false));
        }
    }
    normals
        .into_iter()
        .filter(|(_, (_, uses, crease))| *uses == 1 || *crease)
        .map(|(key, _)| key)
        .collect()
}
