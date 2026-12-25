//! Parts at the size people print them: features of a few millimetres and
//! less, stored in metres like every document.
use glam::{Vec2, Vec3};
use std::collections::HashMap;
use supersolid_cad::{RegenCache, RegenRequest, RegenResult, check_closed_manifold, regenerate};
use supersolid_core::{
    ChamferFeature, EdgeRef, ExtrudeExtent, ExtrudeFeature, FeatureKind, FeatureOperation, Mesh,
    PartData, Placement, PrimitiveFeature, PrimitiveShape, Sketch, SketchCurve, SketchEntity,
    SketchPlane,
};

const MM: f32 = 0.001;

fn at(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y) * MM
}

fn line(a: Vec2, b: Vec2) -> SketchEntity {
    SketchCurve::Line { start: a, end: b }.into()
}

fn circle(center: Vec2, radius: f32) -> SketchEntity {
    SketchCurve::Circle {
        center,
        radius: radius * MM,
    }
    .into()
}

fn arc(center: Vec2, radius: f32, start_angle: f32, sweep: f32) -> SketchEntity {
    SketchCurve::Arc {
        center,
        radius: radius * MM,
        start_angle,
        sweep,
    }
    .into()
}

fn ground(height: f32) -> SketchPlane {
    SketchPlane {
        origin: Vec3::Y * (height * MM),
        ..SketchPlane::ground()
    }
}

fn extrude(
    plane: SketchPlane,
    entities: Vec<SketchEntity>,
    distance: f32,
    operation: FeatureOperation,
) -> FeatureKind {
    let mut sketch = Sketch::new(plane);
    sketch.entities = entities;
    FeatureKind::Extrude(ExtrudeFeature {
        sketch,
        profiles: Vec::new(),
        distance: distance * MM,
        extent: ExtrudeExtent::OneSide,
        flip: operation == FeatureOperation::Cut,
        operation,
        on: None,
    })
}

fn primitive(shape: PrimitiveShape) -> FeatureKind {
    FeatureKind::Primitive(PrimitiveFeature {
        shape,
        placement: Placement::default(),
        operation: FeatureOperation::Join,
    })
}

fn regen(part: &PartData) -> RegenResult {
    let result = regenerate(
        &RegenRequest {
            part_id: 1,
            part: part.clone(),
            skip: Vec::new(),
        },
        &mut RegenCache::default(),
        &mut |_| {},
    );
    assert!(
        result.issues.is_empty(),
        "{}: {:?}",
        part.name,
        result.issues
    );
    result
}

/// The display mesh with vertices at the same position joined, which is how
/// an exported STL is read.
fn closed(result: &RegenResult) -> Mesh {
    let mesh = result.mesh.as_ref().expect("a display mesh");
    mesh.validate().unwrap();
    let mut index: HashMap<[u32; 3], u32> = HashMap::new();
    let mut positions = Vec::new();
    let faces = mesh
        .faces
        .iter()
        .map(|face| {
            face.iter()
                .map(|&v| {
                    let p = mesh.positions[v as usize];
                    *index
                        .entry(p.to_array().map(|c| (c + 0.0).to_bits()))
                        .or_insert_with(|| {
                            positions.push(p);
                            positions.len() as u32 - 1
                        })
                })
                .collect()
        })
        .collect();
    let joined = Mesh::new(positions, faces);
    check_closed_manifold(&joined).unwrap_or_else(|error| panic!("display mesh: {error}"));
    joined
}

/// Volume in cubic millimetres.
fn volume(mesh: &Mesh) -> f64 {
    mesh.triangles()
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| mesh.positions[i as usize].as_dvec3() * 1000.0);
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

fn assert_volume(label: &str, mesh: &Mesh, expected: f64) {
    let volume = volume(mesh);
    assert!(
        (volume - expected).abs() <= expected * 1.0e-3,
        "{label}: volume {volume} mm³, expected {expected}"
    );
}

#[test]
fn plates_take_holes_down_to_a_third_of_a_millimetre() {
    for radius in [2.0, 1.0, 0.5, 0.3, 0.15] {
        let mut part = PartData::new(1, format!("Plate with r {radius} mm holes"));
        part.push_feature(
            "Plate",
            primitive(PrimitiveShape::Box {
                size: Vec3::new(40.0, 5.0, 30.0) * MM,
            }),
        );
        let holes = [(-15.0, -10.0), (15.0, -10.0), (-15.0, 10.0), (15.0, 10.0)]
            .map(|(x, y)| circle(at(x, y), radius))
            .to_vec();
        part.push_feature(
            "Holes",
            extrude(ground(2.5), holes, 5.0, FeatureOperation::Cut),
        );
        let result = regen(&part);
        assert_eq!(result.faces.len(), 10, "{}", part.name);
        let r = f64::from(radius);
        assert_volume(
            &part.name,
            &closed(&result),
            6000.0 - 4.0 * std::f64::consts::PI * r * r * 5.0,
        );
    }
}

#[test]
fn small_chamfers_and_pins_work() {
    for distance in [0.3, 0.2] {
        let mut part = PartData::new(1, format!("Block with a {distance} mm chamfer"));
        part.push_feature(
            "Block",
            primitive(PrimitiveShape::Box {
                size: Vec3::new(20.0, 10.0, 8.0) * MM,
            }),
        );
        part.push_feature(
            "Chamfer",
            FeatureKind::Chamfer(ChamferFeature {
                edges: vec![EdgeRef::line(
                    Vec3::new(-10.0, 5.0, 4.0) * MM,
                    Vec3::new(10.0, 5.0, 4.0) * MM,
                )],
                distance: distance * MM,
                second_distance: None,
                tangent_chain: false,
            }),
        );
        let result = regen(&part);
        assert_eq!(result.faces.len(), 7);
        let d = f64::from(distance);
        assert_volume(&part.name, &closed(&result), 1600.0 - d * d * 0.5 * 20.0);
    }
    for radius in [0.3, 0.15, 0.05] {
        let mut part = PartData::new(1, format!("Pin of r {radius} mm"));
        part.push_feature(
            "Pin",
            primitive(PrimitiveShape::Cylinder {
                radius: radius * MM,
                height: 4.0 * MM,
            }),
        );
        let result = regen(&part);
        assert_eq!(result.faces.len(), 3);
        // The facets of a circle lose a little area; compare against them.
        let mesh = closed(&result);
        let ring = mesh.positions.iter().filter(|p| p.y > 0.0).count() as f64;
        let r = f64::from(radius);
        let facets = 0.5 * ring * r * r * (std::f64::consts::TAU / ring).sin();
        assert_volume(&part.name, &mesh, facets * 4.0);
    }
}

/// A rounded rectangle, counter clockwise.
fn rounded(width: f32, height: f32, r: f32) -> Vec<SketchEntity> {
    let (x, y) = (width * 0.5, height * 0.5);
    let q = std::f32::consts::FRAC_PI_2;
    vec![
        line(at(r - x, -y), at(x - r, -y)),
        arc(at(x - r, r - y), r, -q, q),
        line(at(x, r - y), at(x, y - r)),
        arc(at(x - r, y - r), r, 0.0, q),
        line(at(x - r, y), at(r - x, y)),
        arc(at(r - x, y - r), r, q, q),
        line(at(-x, y - r), at(-x, r - y)),
        arc(at(r - x, r - y), r, 2.0 * q, q),
    ]
}

/// The body of a desk dial: a two-step rounded case with a recess, wells,
/// counterbored screw holes and a slot in its back.
fn dial_body() -> PartData {
    use FeatureOperation::{Cut, Join};
    let mut part = PartData::new(1, "Dial body");
    let dial = at(-22.0, 0.0);
    part.push_feature(
        "Case",
        extrude(ground(2.0), rounded(112.0, 72.0, 10.0), 14.0, Join),
    );
    part.push_feature(
        "Foot",
        extrude(ground(0.0), rounded(104.0, 64.0, 6.0), 5.0, Join),
    );
    part.push_feature(
        "Recess",
        extrude(ground(16.0), vec![circle(dial, 23.5)], 2.0, Cut),
    );
    part.push_feature(
        "Shaft",
        extrude(ground(16.0), vec![circle(dial, 3.6)], 9.0, Cut),
    );
    let mut wells = Vec::new();
    for y in [17.0, 0.0, -17.0] {
        for x in [21.0, 38.0] {
            wells.push(circle(at(x, y), 7.1));
        }
    }
    part.push_feature("Key wells", extrude(ground(16.0), wells, 4.0, Cut));
    let corners = [(-49.0, -29.0), (49.0, -29.0), (49.0, 29.0), (-49.0, 29.0)];
    let holes = |r: f32| corners.map(|(x, y)| circle(at(x, y), r)).to_vec();
    part.push_feature("Counterbores", extrude(ground(16.0), holes(3.1), 3.2, Cut));
    part.push_feature("Screws", extrude(ground(16.0), holes(1.6), 20.0, Cut));
    let half = std::f32::consts::PI;
    let (h, r) = (2.9, 1.7);
    let back = SketchPlane {
        origin: Vec3::new(0.0, 10.0, -36.0) * MM,
        x_axis: Vec3::NEG_X,
        y_axis: Vec3::Y,
    };
    let slot = vec![
        line(at(-h, -r), at(h, -r)),
        arc(at(h, 0.0), r, -half * 0.5, half),
        line(at(h, r), at(-h, r)),
        arc(at(-h, 0.0), r, half * 0.5, half),
    ];
    part.push_feature("Slot", extrude(back, slot, 8.0, Cut));
    part
}

/// The knob: a grip with round flutes, a cap with a dish and a pointer.
fn dial_knob() -> PartData {
    use FeatureOperation::{Cut, Join};
    let (flutes, outer, ring, r) = (30, 22.0_f32, 22.6_f32, 1.5_f32);
    let step = std::f32::consts::TAU / flutes as f32;
    let half = ((outer * outer + ring * ring - r * r) / (2.0 * outer * ring)).acos();
    let polar = |radius: f32, angle: f32| at(radius * angle.cos(), radius * angle.sin());
    let mut grip = Vec::new();
    for i in 0..flutes {
        let a = i as f32 * step;
        let flute = SketchCurve::arc_through(
            polar(outer, a - half),
            polar(ring - r, a),
            polar(outer, a + half),
        );
        grip.push(flute.unwrap().into());
        grip.push(arc(Vec2::ZERO, outer, a + half, step - 2.0 * half));
    }
    let mut part = PartData::new(1, "Dial knob");
    let round = |r: f32| vec![circle(Vec2::ZERO, r)];
    part.push_feature("Grip", extrude(ground(0.0), grip, 11.0, Join));
    part.push_feature("Cap", extrude(ground(9.0), round(20.0), 6.0, Join));
    part.push_feature("Dish", extrude(ground(15.0), round(17.5), 1.0, Cut));
    let pointer = vec![circle(at(0.0, 13.2), 1.4)];
    part.push_feature("Pointer", extrude(ground(14.0), pointer, 1.5, Cut));
    part
}

#[test]
fn a_desk_dial_regenerates_at_its_real_size() {
    for (part, faces) in [(dial_body(), 52), (dial_knob(), 68)] {
        let result = regen(&part);
        println!(
            "{}: {} B-rep faces, {} triangles, {:.0} ms",
            part.name, result.stats.brep_faces, result.stats.triangles, result.stats.total_ms
        );
        assert_eq!(result.faces.len(), faces, "{}", part.name);
        closed(&result);
    }
}

/// Making a plate thicker keeps the pocket open, the hole through and the
/// edges chamfered: all of them go with the top face.
#[test]
fn features_go_with_the_plate_they_are_on() {
    let outline = |x0, y0, x1, y1| {
        let c = [at(x0, y0), at(x1, y0), at(x1, y1), at(x0, y1)];
        (0..4)
            .map(|i| line(c[i], c[(i + 1) % 4]))
            .collect::<Vec<_>>()
    };
    let mut part = PartData::new(1, "Plate");
    let plate = part.push_feature(
        "Plate",
        extrude(
            ground(0.0),
            outline(0.0, 0.0, 60.0, 40.0),
            5.0,
            FeatureOperation::NewBody,
        ),
    );
    part.push_feature(
        "Pocket",
        extrude(
            ground(5.0),
            outline(10.0, 10.0, 30.0, 20.0),
            2.0,
            FeatureOperation::Cut,
        ),
    );
    part.push_feature(
        "Hole",
        extrude(
            ground(5.0),
            vec![circle(at(45.0, 20.0), 3.0)],
            100.0,
            FeatureOperation::Cut,
        ),
    );
    part.push_feature(
        "Chamfer",
        FeatureKind::Chamfer(ChamferFeature {
            edges: vec![EdgeRef::line(
                Vec3::new(0.0, 5.0, 0.0) * MM,
                Vec3::new(60.0, 5.0, 0.0) * MM,
            )],
            distance: MM,
            second_distance: None,
            tangent_chain: false,
        }),
    );
    let hole = std::f64::consts::PI * 9.0;
    for height in [5.0_f64, 8.0, 50.0, 3.0, 5.0] {
        part.edit_feature(plate, |feature| {
            if let FeatureKind::Extrude(extrude) = &mut feature.kind {
                extrude.distance = height as f32 * MM;
            }
        });
        let expected = (60.0 * 40.0 - hole) * height - 20.0 * 10.0 * 2.0 - 60.0 * 0.5;
        assert_volume(&format!("{height} mm"), &closed(&regen(&part)), expected);
    }
}
