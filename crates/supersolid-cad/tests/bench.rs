//! Regeneration timings (no thresholds). Run:
//! cargo test --release -p supersolid-cad --test bench -- --ignored --nocapture
use glam::{Vec2, Vec3};
use std::time::Instant;
use supersolid_cad::{RegenCache, RegenRequest, regenerate};
use supersolid_core::*;

fn primitive(shape: PrimitiveShape, operation: FeatureOperation) -> FeatureKind {
    FeatureKind::Primitive(PrimitiveFeature {
        shape,
        placement: Placement::default(),
        operation,
    })
}

fn regen(label: &str, part: &PartData, cache: &mut RegenCache) {
    let request = RegenRequest {
        part_id: part.id,
        part: part.clone(),
        skip: Vec::new(),
    };
    let result = regenerate(&request, cache, &mut |_| {});
    assert!(result.issues.is_empty(), "{label}: {:?}", result.issues);
    println!(
        "{label:<44} total {:>7.1} ms · evaluate {:>7.1} · tessellate {:>6.1} · reused {} · faces {:>3} · triangles {:>6}",
        result.stats.total_ms,
        result.stats.evaluate_ms,
        result.stats.tessellate_ms,
        result.stats.reused_features,
        result.stats.brep_faces,
        result.stats.triangles
    );
}

#[test]
#[ignore = "timing report"]
fn regeneration_timings() {
    let mut cache = RegenCache::default();
    let mut part = PartData::new(1, "Box");
    part.push_feature(
        "Box",
        primitive(
            PrimitiveShape::Box {
                size: Vec3::splat(2.0),
            },
            FeatureOperation::Join,
        ),
    );
    regen("box", &part, &mut cache);

    let mut plate = PartData::new(2, "Plate");
    plate.push_feature(
        "Plate",
        primitive(
            PrimitiveShape::Box {
                size: Vec3::new(10.0, 1.0, 6.0),
            },
            FeatureOperation::Join,
        ),
    );
    let mut sketch = Sketch::new(SketchPlane {
        origin: Vec3::new(0.0, 0.6, 0.0),
        ..SketchPlane::ground()
    });
    for i in 0..4 {
        for j in 0..3 {
            sketch.entities.push(
                SketchCurve::Circle {
                    center: Vec2::new(-3.75 + 2.5 * i as f32, -2.0 + 2.0 * j as f32),
                    radius: 0.4,
                }
                .into(),
            );
        }
    }
    plate.push_feature(
        "12 holes",
        FeatureKind::Extrude(ExtrudeFeature {
            sketch,
            profiles: Vec::new(),
            distance: 2.0,
            extent: ExtrudeExtent::OneSide,
            flip: true,
            operation: FeatureOperation::Cut,
            on: None,
        }),
    );
    regen(
        "plate 10x1x6 minus 12 holes (one feature)",
        &plate,
        &mut cache,
    );
    let pull = plate.push_feature(
        "Pull",
        FeatureKind::PushPull(PushPullFeature {
            face: FaceRef {
                point: Vec3::new(4.9, 0.5, 2.9),
                normal: Vec3::Y,
            },
            distance: 0.5,
        }),
    );
    regen("+ push/pull top face (prefix cached)", &plate, &mut cache);
    plate.edit_feature(pull, |feature| {
        if let FeatureKind::PushPull(p) = &mut feature.kind {
            p.distance = 0.75;
        }
    });
    regen(
        "edit push/pull distance (prefix cached)",
        &plate,
        &mut cache,
    );
    plate.quality = TessellationQuality::Fine;
    plate.restamp();
    regen(
        "same plate, fine tessellation",
        &plate,
        &mut RegenCache::default(),
    );

    let mut cylinder = PartData::new(3, "Cylinder");
    cylinder.push_feature(
        "Cylinder",
        primitive(
            PrimitiveShape::Cylinder {
                radius: 1.0,
                height: 2.0,
            },
            FeatureOperation::Join,
        ),
    );
    regen("cylinder (medium)", &cylinder, &mut cache);

    let mut mesh = Mesh::primitive(Primitive::Cube);
    mesh.subdivide();
    mesh.subdivide();
    mesh.subdivide();
    let converted = supersolid_cad::part_from_mesh("Subdivided cube", &mesh, None);
    regen(
        &format!("mesh to part ({} non-planar quads)", mesh.faces.len()),
        &converted,
        &mut cache,
    );

    let started = Instant::now();
    let text = supersolid_cad::export_step(&[supersolid_cad::StepPart {
        name: "Plate".into(),
        part: plate.clone(),
        transform: Mat4::IDENTITY,
    }])
    .unwrap();
    println!(
        "{:<44} {:>7.1} ms ({} KiB)",
        "STEP export of the plate",
        started.elapsed().as_secs_f64() * 1e3,
        text.len() / 1024
    );
    let started = Instant::now();
    let imported = supersolid_cad::import_step("Plate", &text).unwrap();
    println!(
        "{:<44} {:>7.1} ms",
        "STEP parse and check",
        started.elapsed().as_secs_f64() * 1e3
    );
    regen("imported STEP body", &imported, &mut cache);
}

/// A plate in millimetres with a grid of 4 mm through holes, one sketch.
fn drilled_plate(size: Vec3, centers: &[Vec2], scale: f32) -> PartData {
    let mut part = PartData::new(1, "Plate");
    part.push_feature(
        "Plate",
        FeatureKind::Primitive(PrimitiveFeature {
            shape: PrimitiveShape::Box { size: size * scale },
            placement: Placement {
                origin: Vec3::Y * (size.y * 0.5 * scale),
                rotation: Vec3::ZERO,
            },
            operation: FeatureOperation::Join,
        }),
    );
    let mut sketch = Sketch::new(SketchPlane::ground());
    sketch.plane.origin = Vec3::Y * (size.y * scale);
    sketch.entities = centers
        .iter()
        .map(|&center| {
            SketchCurve::Circle {
                center: center * scale,
                radius: 2.0 * scale,
            }
            .into()
        })
        .collect();
    part.push_feature(
        "Holes",
        FeatureKind::Extrude(ExtrudeFeature {
            sketch,
            profiles: Vec::new(),
            distance: size.y * scale,
            extent: ExtrudeExtent::OneSide,
            flip: true,
            operation: FeatureOperation::Cut,
            on: None,
        }),
    );
    part
}

/// Regeneration of ordinary parts from scratch, best of three runs. Set
/// `SCALE` to metres per plate unit (0.001 makes millimetre plates) and `ONLY`
/// to part of a name to run those parts alone, once.
#[test]
#[ignore = "timing report"]
fn everyday_part_timings() {
    let scale = std::env::var("SCALE")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1.0e-3_f32);
    let four: Vec<Vec2> = [(-15.0, -10.0), (15.0, -10.0), (-15.0, 10.0), (15.0, 10.0)]
        .map(|(x, y)| Vec2::new(x, y))
        .to_vec();
    let thirty: Vec<Vec2> = (0..30)
        .map(|i| Vec2::new(-45.0 + 10.0 * (i / 3) as f32, -12.0 + 12.0 * (i % 3) as f32))
        .collect();
    let only = std::env::var("ONLY").ok();
    let mut bracket = studio::bracket();
    bracket.id = 3;
    for (label, part, runs) in [
        (
            "plate 40x5x30, 4 holes",
            drilled_plate(Vec3::new(40.0, 5.0, 30.0), &four, scale),
            3,
        ),
        ("bracket", bracket, 3),
        (
            "plate 100x5x40, 30 holes",
            drilled_plate(Vec3::new(100.0, 5.0, 40.0), &thirty, scale),
            1,
        ),
    ] {
        let runs = match &only {
            Some(only) if !label.contains(only.as_str()) => continue,
            Some(_) => 1,
            None => runs,
        };
        let best = (0..runs)
            .map(|_| {
                regenerate(
                    &RegenRequest {
                        part_id: 1,
                        part: part.clone(),
                        skip: Vec::new(),
                    },
                    &mut RegenCache::default(),
                    &mut |_| {},
                )
            })
            .min_by(|a, b| a.stats.total_ms.total_cmp(&b.stats.total_ms))
            .unwrap();
        println!(
            "{label:<26} total {:>8.1} ms, evaluate {:>8.1}, tessellate {:>7.1}, faces {:>3}, groups {:>3}, triangles {:>6}, issues {:?}",
            best.stats.total_ms,
            best.stats.evaluate_ms,
            best.stats.tessellate_ms,
            best.stats.brep_faces,
            best.faces.len(),
            best.stats.triangles,
            best.issues
                .iter()
                .map(|issue| (
                    issue.warning,
                    issue.message.chars().take(90).collect::<String>()
                ))
                .collect::<Vec<_>>()
        );
    }
}
