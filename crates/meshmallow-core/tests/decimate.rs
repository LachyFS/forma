//! Quadric decimation: element counts, manifold closed output, attributes,
//! symmetry, borders, seams, vertex groups and option validation.
use meshmallow_core::{DecimateAxis, DecimateOptions, Mesh, Primitive, Vec2, Vec3};
use std::collections::{BTreeMap, BTreeSet};

fn triangle_count(mesh: &Mesh) -> usize {
    mesh.faces.iter().map(|f| f.len() - 2).sum()
}

/// Every edge is used exactly twice, once in each direction.
fn assert_closed_manifold(mesh: &Mesh) {
    let mut directed: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for face in &mesh.faces {
        for k in 0..face.len() {
            *directed
                .entry((face[k], face[(k + 1) % face.len()]))
                .or_default() += 1;
        }
    }
    for (&(a, b), &count) in &directed {
        assert_eq!(count, 1, "edge {a}-{b} used {count} times in one direction");
        assert_eq!(
            directed.get(&(b, a)),
            Some(&1),
            "edge {a}-{b} has no opposite use"
        );
    }
    // Manifold vertices: each vertex's faces form a single fan.
    let mut corners: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
    for face in &mesh.faces {
        for k in 0..face.len() {
            let n = face.len();
            corners
                .entry(face[k])
                .or_default()
                .push((face[(k + n - 1) % n], face[(k + 1) % n]));
        }
    }
    for (vertex, fan) in corners {
        // Walk prev -> next links; a single cycle must cover every corner.
        let next: BTreeMap<u32, u32> = fan.iter().map(|&(p, n)| (p, n)).collect();
        assert_eq!(
            next.len(),
            fan.len(),
            "vertex {vertex} has a repeated wedge"
        );
        let start = fan[0].0;
        let mut current = start;
        let mut steps = 0;
        loop {
            current = next[&current];
            steps += 1;
            if current == start {
                break;
            }
            assert!(steps <= fan.len(), "vertex {vertex} fan is broken");
        }
        assert_eq!(steps, fan.len(), "vertex {vertex} is non-manifold");
    }
}

fn signed_volume(mesh: &Mesh) -> f64 {
    let mut volume = 0.0;
    for triangle in mesh.triangles() {
        let [a, b, c] = triangle.map(|v| mesh.positions[v as usize].as_dvec3());
        volume += a.dot(b.cross(c)) / 6.0;
    }
    volume
}

fn sphere(subdivisions: usize) -> Mesh {
    let mut mesh = Mesh::primitive(Primitive::Sphere);
    for _ in 0..subdivisions {
        mesh.subdivide_checked().unwrap();
    }
    mesh
}

/// A planar `n` x `n` grid of unit quads on XZ with u = x, v = -z and a
/// weight equal to x / n.
fn grid(n: u32) -> Mesh {
    let mut positions = Vec::new();
    for z in 0..=n {
        for x in 0..=n {
            positions.push(Vec3::new(x as f32, 0.0, -(z as f32)));
        }
    }
    let mut faces = Vec::new();
    for z in 0..n {
        for x in 0..n {
            let i = z * (n + 1) + x;
            faces.push(vec![i, i + 1, i + n + 2, i + n + 1]);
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
    let weights = mesh.positions.iter().map(|p| p.x / n as f32).collect();
    mesh.weight_layer_mut("mask").unwrap().weights = weights;
    mesh.validate().unwrap();
    mesh
}

fn options(ratio: f32) -> DecimateOptions {
    DecimateOptions {
        ratio,
        triangulate_result: true,
        ..DecimateOptions::default()
    }
}

#[test]
fn sphere_halves_and_stays_closed_manifold() {
    let mesh = sphere(1);
    let before = triangle_count(&mesh);
    let volume = signed_volume(&mesh);
    let out = mesh.decimated(&options(0.5)).unwrap();
    out.validate().unwrap();
    assert!(out.faces.iter().all(|f| f.len() == 3));
    let after = out.faces.len();
    let target = before / 2;
    assert!(
        after <= target + 2 && after + 2 >= target,
        "{after} triangles for target {target}"
    );
    assert_closed_manifold(&out);
    let ratio = signed_volume(&out) / volume;
    assert!((ratio - 1.0).abs() < 0.01, "volume ratio {ratio}");
    // Vertices stay near the unit sphere.
    for p in &out.positions {
        assert!((p.length() - 1.0).abs() < 0.02, "{p:?}");
    }
    // UVs and weights stay aligned and finite.
    let map = out.active_uv_map().unwrap();
    assert_eq!(map.uvs.len(), out.faces.len());
    assert!(map.uvs.iter().flatten().all(|uv| uv.is_finite()));
}

#[test]
fn heavy_decimation_keeps_a_valid_closed_surface() {
    let mesh = sphere(1);
    for ratio in [0.1, 0.02, 0.0] {
        let out = mesh.decimated(&options(ratio)).unwrap();
        out.validate().unwrap();
        assert_closed_manifold(&out);
        assert!(signed_volume(&out) > 0.0);
        if ratio == 0.1 {
            let target = (triangle_count(&mesh) as f32 * 0.1).round() as usize;
            assert!(out.faces.len() <= target + 2, "{}", out.faces.len());
            let ratio = signed_volume(&out) / signed_volume(&mesh);
            assert!((ratio - 1.0).abs() < 0.08, "volume ratio {ratio}");
        }
    }
    // A cube reduces to at least a tetrahedron, never to nothing.
    let cube = Mesh::primitive(Primitive::Cube);
    let out = cube.decimated(&options(0.0)).unwrap();
    out.validate().unwrap();
    assert_closed_manifold(&out);
    assert!(out.faces.len() >= 4);
}

#[test]
fn flat_grid_keeps_linear_uvs_weights_and_its_border() {
    let mesh = grid(16);
    let out = mesh.decimated(&options(0.2)).unwrap();
    out.validate().unwrap();
    let target = (triangle_count(&mesh) as f32 * 0.2).round() as usize;
    assert!(out.faces.len() <= target + 1, "{}", out.faces.len());
    // Still covers the full square: total area is unchanged.
    let area: f32 = out
        .triangles()
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|v| out.positions[v as usize]);
            (b - a).cross(c - a).length() * 0.5
        })
        .sum();
    assert!((area - 256.0).abs() < 1e-2, "area {area}");
    // Border vertices stay on the border; all stay in the plane.
    for p in &out.positions {
        assert!(p.y.abs() < 1e-5);
        assert!(p.x > -1e-4 && p.x < 16.0 + 1e-4 && p.z < 1e-4 && p.z > -16.0 - 1e-4);
    }
    // The four corners survive exactly.
    for corner in [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(16.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, -16.0),
        Vec3::new(16.0, 0.0, -16.0),
    ] {
        assert!(
            out.positions.iter().any(|p| p.distance(corner) < 1e-4),
            "corner {corner:?} moved"
        );
    }
    // Linear UVs and weights are reproduced exactly.
    let map = out.uv_map("UVMap").unwrap();
    for (face, vertices) in out.faces.iter().enumerate() {
        for (k, &v) in vertices.iter().enumerate() {
            let p = out.positions[v as usize];
            let expected = Vec2::new(p.x, -p.z);
            assert!(
                map.uvs[face][k].distance(expected) < 1e-3,
                "{:?} != {expected:?}",
                map.uvs[face][k]
            );
        }
    }
    let weights = &out.weight_layer("mask").unwrap().weights;
    for (p, w) in out.positions.iter().zip(weights) {
        assert!((w - p.x / 16.0).abs() < 1e-4, "{w} at {p:?}");
    }
    // Consistent winding: every triangle still faces +Y like the input.
    for t in out.triangles() {
        let [a, b, c] = t.map(|v| out.positions[v as usize]);
        assert!((b - a).cross(c - a).y > 0.0);
    }
}

#[test]
fn ratio_one_keeps_the_mesh_and_untriangulated_output_rejoins_quads() {
    let mesh = sphere(0);
    let out = mesh
        .decimated(&DecimateOptions {
            ratio: 1.0,
            ..DecimateOptions::default()
        })
        .unwrap();
    assert_eq!(out, mesh);
    // With triangulation off, untouched quads come back as quads.
    let out = mesh
        .decimated(&DecimateOptions {
            ratio: 0.9,
            triangulate_result: false,
            ..DecimateOptions::default()
        })
        .unwrap();
    out.validate().unwrap();
    assert_closed_manifold(&out);
    let quads = out.faces.iter().filter(|f| f.len() == 4).count();
    assert!(quads > 100, "only {quads} quads rejoined");
    let target = (triangle_count(&mesh) as f32 * 0.9).round() as usize;
    assert!(triangle_count(&out) <= target + 2);
    // Ratio one with triangulation only triangulates.
    let out = mesh.decimated(&options(1.0)).unwrap();
    assert_eq!(out.faces.len(), triangle_count(&mesh));
}

#[test]
fn symmetric_decimation_mirrors_the_result() {
    let mesh = sphere(1);
    for axis in [DecimateAxis::X, DecimateAxis::Z] {
        let out = mesh
            .decimated(&DecimateOptions {
                ratio: 0.3,
                symmetry: Some(axis),
                triangulate_result: true,
                ..DecimateOptions::default()
            })
            .unwrap();
        out.validate().unwrap();
        assert_closed_manifold(&out);
        assert!(out.faces.len() < triangle_count(&mesh) / 2);
        let index = match axis {
            DecimateAxis::X => 0,
            DecimateAxis::Y => 1,
            DecimateAxis::Z => 2,
        };
        let mut asymmetric = 0;
        for p in &out.positions {
            let mut mirrored = *p;
            mirrored[index] = -mirrored[index];
            if !out.positions.iter().any(|q| q.distance(mirrored) < 1e-4) {
                asymmetric += 1;
            }
        }
        assert_eq!(
            asymmetric, 0,
            "{axis:?}: {asymmetric} vertices lack a mirror"
        );
    }
}

#[test]
fn preserved_seams_keep_uv_islands_apart() {
    // The UV sphere has a seam where u wraps from 1 to 0.
    let mesh = sphere(1);
    for preserve in [false, true] {
        let out = mesh
            .decimated(&DecimateOptions {
                ratio: 0.25,
                preserve_seams: preserve,
                triangulate_result: true,
                ..DecimateOptions::default()
            })
            .unwrap();
        out.validate().unwrap();
        assert_closed_manifold(&out);
        let map = out.active_uv_map().unwrap();
        let mut wrapped = 0;
        for uvs in &map.uvs {
            let low = uvs.iter().map(|uv| uv.x).fold(f32::INFINITY, f32::min);
            let high = uvs.iter().map(|uv| uv.x).fold(f32::NEG_INFINITY, f32::max);
            if high - low > 0.5 {
                wrapped += 1;
            }
            assert!(uvs.iter().all(|uv| uv.is_finite()));
        }
        assert_eq!(wrapped, 0, "a triangle stretches across the UV seam");
        if preserve {
            // The seam line (u = 0 meridian) keeps many vertices.
            let seam_vertices = out
                .positions
                .iter()
                .filter(|p| p.z.abs() < 1e-4 && p.x >= 0.0)
                .count();
            assert!(seam_vertices >= 8, "{seam_vertices}");
        }
    }
}

#[test]
fn vertex_group_protects_low_weights() {
    let mut mesh = grid(16);
    mesh.add_weight_layer("keep", 0.0).unwrap();
    let weights = mesh
        .positions
        .iter()
        .map(|p| if p.x < 8.0 { 0.0 } else { 1.0 })
        .collect();
    mesh.weight_layer_mut("keep").unwrap().weights = weights;
    // Make the grid bumpy so collapses cost something.
    for p in &mut mesh.positions {
        p.y = 0.3 * (p.x * 1.3).sin() * (p.z * 0.9).cos();
    }
    let out = mesh
        .decimated(&DecimateOptions {
            ratio: 0.4,
            vertex_group: Some("keep".into()),
            vertex_group_factor: 10.0,
            triangulate_result: true,
            ..DecimateOptions::default()
        })
        .unwrap();
    out.validate().unwrap();
    let left = out.positions.iter().filter(|p| p.x < 7.5).count();
    let right = out.positions.iter().filter(|p| p.x > 8.5).count();
    assert!(left > right * 2, "left {left} right {right}");
    // Inverting the group swaps the protected side.
    let out = mesh
        .decimated(&DecimateOptions {
            ratio: 0.4,
            vertex_group: Some("keep".into()),
            vertex_group_factor: 10.0,
            invert_vertex_group: true,
            triangulate_result: true,
            ..DecimateOptions::default()
        })
        .unwrap();
    let left = out.positions.iter().filter(|p| p.x < 7.5).count();
    let right = out.positions.iter().filter(|p| p.x > 8.5).count();
    assert!(right > left * 2, "left {left} right {right}");
}

#[test]
fn seams_and_sharp_flags_follow_their_edges() {
    let mut mesh = grid(8);
    // Mark the straight line x = 4 as a seam and sharp.
    let line: Vec<[u32; 2]> = (0..8u32).map(|z| [z * 9 + 4, (z + 1) * 9 + 4]).collect();
    mesh.set_seams(line.clone(), true).unwrap();
    mesh.set_sharp_edges(line, true).unwrap();
    let out = mesh
        .decimated(&DecimateOptions {
            ratio: 0.3,
            preserve_seams: true,
            triangulate_result: true,
            ..DecimateOptions::default()
        })
        .unwrap();
    out.validate().unwrap();
    assert!(!out.attributes.seams.is_empty());
    let edges: BTreeSet<[u32; 2]> = out.edges().into_iter().collect();
    let mut length = 0.0;
    for &[a, b] in &out.attributes.seams {
        assert!(edges.contains(&[a, b]));
        let (pa, pb) = (out.positions[a as usize], out.positions[b as usize]);
        assert!((pa.x - 4.0).abs() < 1e-3 && (pb.x - 4.0).abs() < 1e-3);
        length += pa.distance(pb);
    }
    assert!((length - 8.0).abs() < 1e-3, "seam length {length}");
    assert_eq!(out.attributes.seams, out.attributes.sharp_edges);
}

#[test]
fn non_manifold_and_open_input_stays_valid() {
    // Three fins share one edge: the shared vertices are locked.
    let mut positions = vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 4.0)];
    let mut faces = Vec::new();
    for fin in 0..3 {
        let angle = fin as f32 * 2.1;
        let dir = Vec3::new(angle.cos(), angle.sin(), 0.0);
        let base = positions.len() as u32;
        for z in 0..=4 {
            positions.push(dir * 1.0 + Vec3::Z * z as f32);
            positions.push(dir * 2.0 + Vec3::Z * z as f32);
        }
        for z in 0..4u32 {
            let a = base + 2 * z;
            faces.push(vec![a, a + 1, a + 3, a + 2]);
        }
        // Connect the fin to the shared spine edge 0-1 with one quad.
        faces.push(vec![0, 1, base + 8, base]);
    }
    let mesh = Mesh::new(positions, faces);
    mesh.validate().unwrap();
    let out = mesh.decimated(&options(0.3)).unwrap();
    out.validate().unwrap();
    // The spine edge still exists with its two endpoints in place.
    assert!(out.positions.iter().any(|p| p.distance(Vec3::ZERO) < 1e-6));
    assert!(
        out.positions
            .iter()
            .any(|p| p.distance(Vec3::Z * 4.0) < 1e-6)
    );
}

#[test]
fn invalid_options_are_rejected_without_side_effects() {
    let mesh = sphere(0);
    for ratio in [-0.1, 1.5, f32::NAN] {
        assert!(mesh.decimated(&options(ratio)).is_err());
    }
    let missing = DecimateOptions {
        ratio: 0.5,
        vertex_group: Some("nope".into()),
        ..DecimateOptions::default()
    };
    let error = mesh.decimated(&missing).unwrap_err().to_string();
    assert!(error.contains("nope"), "{error}");
    let bad_factor = DecimateOptions {
        ratio: 0.5,
        vertex_group_factor: -1.0,
        ..DecimateOptions::default()
    };
    assert!(mesh.decimated(&bad_factor).is_err());
    assert!(Mesh::default().decimated(&options(0.5)).is_err());
    // The source is borrowed immutably, so it cannot change; check anyway.
    assert_eq!(mesh, sphere(0));
}

#[test]
fn options_round_trip_through_serde() {
    let options = DecimateOptions {
        ratio: 0.25,
        preserve_boundary: false,
        preserve_seams: true,
        symmetry: Some(DecimateAxis::Y),
        triangulate_result: true,
        vertex_group: Some("group".into()),
        vertex_group_factor: 3.5,
        invert_vertex_group: true,
    };
    let json = serde_json::to_string(&options).unwrap();
    assert!(json.contains("\"y\""), "{json}");
    let back: DecimateOptions = serde_json::from_str(&json).unwrap();
    assert_eq!(back, options);
    let defaults: DecimateOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(defaults, DecimateOptions::default());
    assert_eq!(defaults.ratio, 1.0);
}
