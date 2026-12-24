//! Voxel remesh: closed manifold quad output, volume and distance accuracy,
//! robustness to holes, flips, overlaps and touching parts, budgets and
//! option validation.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use supersolid_core::{Mat4, Mesh, Primitive, Vec3, VoxelRemeshOptions};

/// Every edge is used exactly twice, once in each direction, and every
/// vertex has a single fan of faces.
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
        assert_eq!(directed.get(&(b, a)), Some(&1), "edge {a}-{b} is open");
    }
    let mut fans: BTreeMap<u32, BTreeMap<u32, u32>> = BTreeMap::new();
    for face in &mesh.faces {
        let n = face.len();
        for k in 0..n {
            let previous = fans
                .entry(face[k])
                .or_default()
                .insert(face[(k + n - 1) % n], face[(k + 1) % n]);
            assert!(previous.is_none(), "vertex {} repeats a wedge", face[k]);
        }
    }
    for (vertex, next) in fans {
        let start = *next.keys().next().unwrap();
        let mut current = start;
        let mut steps = 0;
        loop {
            current = next[&current];
            steps += 1;
            if current == start || steps > next.len() {
                break;
            }
        }
        assert_eq!(steps, next.len(), "vertex {vertex} is non-manifold");
    }
}

fn signed_volume(mesh: &Mesh) -> f64 {
    mesh.triangles()
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|v| mesh.positions[v as usize].as_dvec3());
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

fn point_triangle_distance(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> f32 {
    // Ericson, Real-Time Collision Detection, closest point on triangle.
    let (ab, ac, ap) = (b - a, c - a, p - a);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return p.distance(a);
    }
    let bp = p - b;
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return p.distance(b);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return p.distance(a + ab * (d1 / (d1 - d3)));
    }
    let cp = p - c;
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return p.distance(c);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return p.distance(a + ac * (d2 / (d2 - d6)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return p.distance(b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6))));
    }
    let denominator = 1.0 / (va + vb + vc);
    p.distance(a + ab * (vb * denominator) + ac * (vc * denominator))
}

fn max_distance_to(source: &Mesh, mesh: &Mesh) -> f32 {
    let triangles = source.triangles();
    mesh.positions
        .iter()
        .map(|&p| {
            triangles
                .iter()
                .map(|t| {
                    let [a, b, c] = t.map(|v| source.positions[v as usize]);
                    point_triangle_distance(p, a, b, c)
                })
                .fold(f32::INFINITY, f32::min)
        })
        .fold(0.0, f32::max)
}

fn remesh(mesh: &Mesh, voxel_size: f32) -> Mesh {
    let out = mesh
        .remeshed_voxel(&VoxelRemeshOptions {
            voxel_size,
            ..VoxelRemeshOptions::default()
        })
        .unwrap();
    out.validate().unwrap();
    assert_closed_manifold(&out);
    out
}

fn quad_fraction(mesh: &Mesh) -> f32 {
    mesh.faces.iter().filter(|f| f.len() == 4).count() as f32 / mesh.faces.len() as f32
}

#[test]
fn cube_remeshes_to_a_closed_quad_box() {
    let cube = Mesh::primitive(Primitive::Cube);
    for voxel in [0.1, 0.13, 0.3] {
        let out = remesh(&cube, voxel);
        assert!(quad_fraction(&out) > 0.99, "{}", quad_fraction(&out));
        let volume = signed_volume(&out);
        assert!(
            (volume / 8.0 - 1.0).abs() < 0.05,
            "voxel {voxel}: volume {volume}"
        );
        let distance = max_distance_to(&cube, &out);
        assert!(
            distance <= voxel,
            "voxel {voxel}: vertex {distance} from the surface"
        );
        // No UVs on a voxel surface.
        assert!(out.attributes.uv_maps.is_empty());
    }
}

#[test]
fn sphere_remesh_keeps_volume_and_surface() {
    let mut sphere = Mesh::primitive(Primitive::Sphere);
    sphere.subdivide_checked().unwrap();
    let source_volume = signed_volume(&sphere);
    let out = remesh(&sphere, 0.1);
    assert!(quad_fraction(&out) > 0.99);
    let ratio = signed_volume(&out) / source_volume;
    assert!((ratio - 1.0).abs() < 0.03, "volume ratio {ratio}");
    assert!(max_distance_to(&sphere, &out) <= 0.1);
    let out = remesh(&sphere, 0.04);
    let ratio = signed_volume(&out) / source_volume;
    assert!((ratio - 1.0).abs() < 0.015, "volume ratio {ratio}");
}

#[test]
fn holes_flips_and_overlaps_are_tolerated() {
    let mut sphere = Mesh::primitive(Primitive::Sphere);
    sphere.subdivide_checked().unwrap();
    let volume = signed_volume(&sphere);
    // A few missing faces leave small holes.
    let mut holed = sphere.clone();
    for face in [700, 300, 100] {
        holed.faces.remove(face);
        for map in &mut holed.attributes.uv_maps {
            map.uvs.remove(face);
        }
    }
    holed.validate().unwrap();
    let out = remesh(&holed, 0.1);
    let ratio = signed_volume(&out) / volume;
    assert!((ratio - 1.0).abs() < 0.04, "holed volume ratio {ratio}");
    // Some faces wound the wrong way.
    let mut flipped = sphere.clone();
    for face in (0..flipped.faces.len()).step_by(7) {
        flipped.reverse_face(face);
    }
    let out = remesh(&flipped, 0.1);
    let ratio = signed_volume(&out) / volume;
    assert!((ratio - 1.0).abs() < 0.04, "flipped volume ratio {ratio}");
    // Two overlapping cubes are unioned.
    let mut pair = Mesh::primitive(Primitive::Cube);
    pair.append(
        &Mesh::primitive(Primitive::Cube),
        Mat4::from_translation(Vec3::new(1.0, 1.0, 0.0)),
    )
    .unwrap();
    let out = remesh(&pair, 0.1);
    let union = 8.0 + 8.0 - 2.0;
    let volume = signed_volume(&out);
    assert!((volume / union - 1.0).abs() < 0.05, "union volume {volume}");
    // An inside-out cube still remeshes outwards.
    let mut inverted = Mesh::primitive(Primitive::Cube);
    for face in 0..inverted.faces.len() {
        inverted.reverse_face(face);
    }
    let out = remesh(&inverted, 0.2);
    assert!(signed_volume(&out) > 7.0);
}

#[test]
fn touching_parts_stay_manifold() {
    // Cubes meeting along one edge and at one corner create ambiguous cells.
    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.append(
        &Mesh::primitive(Primitive::Cube),
        Mat4::from_translation(Vec3::new(2.0, 2.0, 0.0)),
    )
    .unwrap();
    mesh.append(
        &Mesh::primitive(Primitive::Cube),
        Mat4::from_translation(Vec3::new(-2.0, -2.0, -2.0)),
    )
    .unwrap();
    for voxel in [0.25, 0.5, 0.3] {
        let out = remesh(&mesh, voxel);
        // Coarse voxels chamfer edges; every part must survive.
        assert!(
            signed_volume(&out) > 18.0,
            "voxel {voxel}: {}",
            signed_volume(&out)
        );
    }
    // Many small overlapping blobs at a coarse resolution.
    let mut blobs = Mesh::primitive(Primitive::Sphere);
    for i in 1..12 {
        let t = i as f32;
        blobs
            .append(
                &Mesh::primitive(Primitive::Sphere),
                Mat4::from_translation(Vec3::new(
                    (t * 2.3).sin() * 1.2,
                    (t * 1.1).cos() * 1.2,
                    (t * 0.7).sin(),
                )) * Mat4::from_scale(Vec3::splat(0.3 + 0.07 * (t * 1.7).sin().abs())),
            )
            .unwrap();
    }
    for voxel in [0.15, 0.21, 0.33] {
        remesh(&blobs, voxel);
    }
}

#[test]
fn adaptivity_simplifies_flat_regions() {
    let cube = Mesh::primitive(Primitive::Cube);
    let even = remesh(&cube, 0.1);
    let adaptive = cube
        .remeshed_voxel(&VoxelRemeshOptions {
            voxel_size: 0.1,
            adaptivity: 0.5,
            ..VoxelRemeshOptions::default()
        })
        .unwrap();
    adaptive.validate().unwrap();
    assert_closed_manifold(&adaptive);
    assert!(
        adaptive.faces.len() * 4 < even.faces.len(),
        "{} vs {}",
        adaptive.faces.len(),
        even.faces.len()
    );
    let volume = signed_volume(&adaptive);
    assert!((volume / 8.0 - 1.0).abs() < 0.06, "volume {volume}");
}

#[test]
fn weights_transfer_from_the_nearest_vertex() {
    let mut sphere = Mesh::primitive(Primitive::Sphere);
    sphere.subdivide_checked().unwrap();
    sphere.add_weight_layer("height", 0.0).unwrap();
    let weights = sphere.positions.iter().map(|p| p.y).collect();
    sphere.weight_layer_mut("height").unwrap().weights = weights;
    let out = remesh(&sphere, 0.1);
    let layer = out.weight_layer("height").unwrap();
    assert_eq!(layer.weights.len(), out.positions.len());
    for (p, w) in out.positions.iter().zip(&layer.weights) {
        assert!((p.y - w).abs() < 0.15, "{w} at {p:?}");
    }
    let plain = sphere
        .remeshed_voxel(&VoxelRemeshOptions {
            voxel_size: 0.1,
            transfer_weights: false,
            ..VoxelRemeshOptions::default()
        })
        .unwrap();
    assert!(plain.attributes.weights.is_empty());
}

#[test]
fn budgets_open_surfaces_and_bad_options_are_rejected() {
    let cube = Mesh::primitive(Primitive::Cube);
    let error = cube
        .remeshed_voxel(&VoxelRemeshOptions {
            voxel_size: 0.001,
            ..VoxelRemeshOptions::default()
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("voxel size of at least"), "{error}");
    let error = cube
        .remeshed_voxel(&VoxelRemeshOptions {
            voxel_size: 0.1,
            max_voxels: 1000,
            ..VoxelRemeshOptions::default()
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("limit of 1000"), "{error}");
    let plane = Mesh::primitive(Primitive::Plane);
    let error = plane
        .remeshed_voxel(&VoxelRemeshOptions::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("no enclosed volume"), "{error}");
    for options in [
        VoxelRemeshOptions {
            voxel_size: 0.0,
            ..VoxelRemeshOptions::default()
        },
        VoxelRemeshOptions {
            voxel_size: f32::NAN,
            ..VoxelRemeshOptions::default()
        },
        VoxelRemeshOptions {
            adaptivity: 1.5,
            ..VoxelRemeshOptions::default()
        },
        VoxelRemeshOptions {
            max_voxels: 0,
            ..VoxelRemeshOptions::default()
        },
        VoxelRemeshOptions {
            max_voxels: u64::MAX,
            ..VoxelRemeshOptions::default()
        },
    ] {
        assert!(cube.remeshed_voxel(&options).is_err(), "{options:?}");
    }
    assert!(
        Mesh::default()
            .remeshed_voxel(&VoxelRemeshOptions::default())
            .is_err()
    );
    // A voxel larger than the object finds nothing inside: the cube spans
    // 0.15 to 0.35 and the grid samples integers.
    let mut small = Mesh::new(Vec::new(), Vec::new());
    small
        .append(
            &Mesh::primitive(Primitive::Cube),
            Mat4::from_translation(Vec3::splat(0.25)) * Mat4::from_scale(Vec3::splat(0.1)),
        )
        .unwrap();
    let error = small
        .remeshed_voxel(&VoxelRemeshOptions {
            voxel_size: 1.0,
            ..VoxelRemeshOptions::default()
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("no enclosed volume"), "{error}");
}

#[test]
fn a_cancelled_remesh_stops_without_a_mesh() {
    let options = VoxelRemeshOptions::default();
    let mesh = Mesh::primitive(Primitive::Sphere);
    let cancelled = AtomicBool::new(false);
    assert_eq!(
        mesh.remeshed_voxel_cancellable(&options, &cancelled)
            .unwrap(),
        mesh.remeshed_voxel(&options).unwrap()
    );
    cancelled.store(true, Ordering::Relaxed);
    let error = mesh
        .remeshed_voxel_cancellable(&options, &cancelled)
        .unwrap_err();
    assert_eq!(error.to_string(), "Remesh cancelled");
}

#[test]
fn options_round_trip_through_serde() {
    let options = VoxelRemeshOptions {
        voxel_size: 0.05,
        adaptivity: 0.25,
        max_voxels: 1_000_000,
        transfer_weights: false,
    };
    let json = serde_json::to_string(&options).unwrap();
    let back: VoxelRemeshOptions = serde_json::from_str(&json).unwrap();
    assert_eq!(back, options);
    let defaults: VoxelRemeshOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(defaults, VoxelRemeshOptions::default());
}
