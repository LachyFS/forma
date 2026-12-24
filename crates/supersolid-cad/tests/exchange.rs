//! Parts written to STEP and read back.
mod common;
use common::*;
use glam::{Mat4, Vec3};
use std::f32::consts::FRAC_PI_2;
use std::f64::consts::PI;
use std::time::Duration;
use supersolid_core::FeatureOperation::{Cut, Join};
use supersolid_core::{CombineFeature, Feature, FeatureKind, PartData, PrimitiveShape, ToolBody};

/// The part as read back must be closed and hold `expected` cubic millimetres.
#[track_caller]
fn reads_back(name: &str, part: &PartData, transform: Mat4, expected: f64) {
    let back = round_trip(part, transform).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_closed(name, &clean(&back), expected, 6.0e-3);
}

/// A plate with a bore beside its middle, and its volume.
fn drilled() -> (Vec<FeatureKind>, f64) {
    let features = vec![
        placed(block(60.0, 10.0, 40.0), Vec3::ZERO, Vec3::ZERO, Join),
        placed(
            cylinder(8.0, 30.0),
            Vec3::new(5.0, 0.0, 3.0),
            Vec3::ZERO,
            Cut,
        ),
    ];
    (features, 24_000.0 - PI * 640.0)
}

/// Transforms and what they multiply volumes by. Circles become ellipses in
/// the last three.
fn placements() -> [(&'static str, Mat4, f64); 6] {
    let turn = Mat4::from_rotation_translation(
        glam::Quat::from_euler(glam::EulerRot::XYZ, 0.7, -0.4, 2.1),
        Vec3::new(0.13, -0.045, 0.012),
    );
    let scale = |x, y, z| Mat4::from_scale(Vec3::new(x, y, z));
    let slant = Mat4::from_cols(
        glam::Vec4::X,
        glam::Vec4::new(0.3, 1.0, 0.0, 0.0),
        glam::Vec4::Z,
        glam::Vec4::W,
    );
    [
        ("mirrored", scale(-1.0, 1.0, 1.0), 1.0),
        ("mirrored and turned", turn * scale(1.0, 1.0, -1.0), 1.0),
        ("half as large", turn * scale(0.5, 0.5, 0.5), 0.125),
        ("stretched", scale(2.0, 1.0, 1.0), 2.0),
        ("squeezed and mirrored", turn * scale(2.0, -1.0, 0.5), 1.0),
        ("slanted", slant, 1.0),
    ]
}

#[test]
fn round_faces_survive_every_placement() {
    let cone = PrimitiveShape::Cone {
        bottom_radius: 10.0 * MM,
        top_radius: 5.0 * MM,
        height: 12.0 * MM,
    };
    let ground = plane(Vec3::ZERO, Vec3::ZERO, 0.0);
    let (plate, plate_volume) = drilled();
    let shapes = [
        (
            "rounded plate",
            vec![extrude(ground, rounded(60.0, 40.0, 10.0), 8.0, Join)],
            (2000.0 + PI * 100.0) * 8.0,
        ),
        (
            "cone",
            vec![placed(cone, Vec3::ZERO, Vec3::ZERO, Join)],
            PI * 4.0 * 175.0,
        ),
        ("drilled plate", plate, plate_volume),
    ];
    for (name, features, volume) in shapes {
        for (how, transform, factor) in placements() {
            let name = format!("{name}, {how}");
            reads_back(
                &name,
                &part(&name, features.clone()),
                transform,
                volume * factor,
            );
        }
    }
}

#[test]
fn combined_tools_export_however_they_are_scaled() {
    for (how, transform, factor) in placements() {
        let (features, volume) = drilled();
        let features = features
            .into_iter()
            .zip(90..)
            .map(|(kind, id)| Feature::new(id, "Tool", kind))
            .collect();
        let tool = ToolBody {
            name: "Tool".into(),
            transform,
            features,
        };
        let far = Vec3::new(500.0, 0.0, 0.0);
        let mut whole = part(
            how,
            vec![
                placed(block(10.0, 10.0, 10.0), far, Vec3::ZERO, Join),
                FeatureKind::Combine(CombineFeature {
                    operation: Join,
                    tools: vec![tool],
                }),
            ],
        );
        whole.next_feature_id = 200;
        let expected = volume * factor + 1000.0;
        assert_closed(how, &clean(&whole), expected, 6.0e-3);
        reads_back(how, &whole, Mat4::IDENTITY, expected);
    }
}

#[test]
fn crossed_bores_of_one_size_export_in_time() {
    // Dividing their edges could go on for ever, about once in twenty times.
    for (size, times) in [(0.02_f32, 40), (0.1, 15), (1.0, 15), (20.0, 15)] {
        let bore = |turn| placed(cylinder(10.0 * size, 80.0 * size), Vec3::ZERO, turn, Cut);
        let cube = block(60.0 * size, 60.0 * size, 60.0 * size);
        let crossed = part(
            "Crossed bores",
            vec![
                placed(cube, Vec3::ZERO, Vec3::ZERO, Join),
                bore(Vec3::ZERO),
                bore(Vec3::X * FRAC_PI_2),
            ],
        );
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..times {
                let written = round_trip(&crossed, Mat4::IDENTITY).map(|_| ());
                if done.send(written).is_err() {
                    return;
                }
            }
        });
        for _ in 0..times {
            finished
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| panic!("the export hangs at {size}"))
                .unwrap_or_else(|error| panic!("{size}: {error}"));
        }
    }
}
