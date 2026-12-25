use super::super::{
    ChamferFeature, EdgeRef, ExtrudeExtent, ExtrudeFeature, FaceRef, FeatureKind, FeatureOperation,
    PartData, Placement, PrimitiveFeature, PrimitiveShape, PushPullFeature,
};
use crate::{Sketch, SketchCurve, SketchEntity, SketchPlane};
use glam::{Vec2, Vec3};

fn line(a: Vec2, b: Vec2) -> SketchEntity {
    SketchEntity::new(SketchCurve::Line { start: a, end: b })
}

fn rectangle(low: (f32, f32), high: (f32, f32)) -> Vec<SketchEntity> {
    let corner = |x, y| Vec2::new(x, y);
    let corners = [
        corner(low.0, low.1),
        corner(high.0, low.1),
        corner(high.0, high.1),
        corner(low.0, high.1),
    ];
    (0..4)
        .map(|i| line(corners[i], corners[(i + 1) % 4]))
        .collect()
}

/// A plane that looks up, at this height. Sketch y runs against world z.
fn level(height: f32) -> SketchPlane {
    SketchPlane {
        origin: Vec3::new(0.0, height, 0.0),
        ..SketchPlane::ground()
    }
}

fn extrude(
    plane: SketchPlane,
    entities: Vec<SketchEntity>,
    distance: f32,
    operation: FeatureOperation,
) -> FeatureKind {
    FeatureKind::Extrude(ExtrudeFeature {
        sketch: Sketch::with_entities(plane, entities),
        profiles: Vec::new(),
        distance,
        extent: ExtrudeExtent::OneSide,
        flip: false,
        operation,
        on: None,
    })
}

fn set_distance(part: &mut PartData, id: u64, value: f32) {
    assert!(part.edit_feature(id, |feature| match &mut feature.kind {
        FeatureKind::Extrude(extrude) => extrude.distance = value,
        FeatureKind::PushPull(push) => push.distance = value,
        _ => panic!("no distance"),
    }));
}

fn plane(part: &PartData, id: u64) -> SketchPlane {
    part.feature(id).unwrap().kind.sketch().unwrap().plane
}

fn edges(part: &PartData, id: u64) -> Vec<EdgeRef> {
    match &part.feature(id).unwrap().kind {
        FeatureKind::Chamfer(chamfer) => chamfer.edges.clone(),
        _ => panic!("no edges"),
    }
}

const JOIN: FeatureOperation = FeatureOperation::Join;
const CUT: FeatureOperation = FeatureOperation::Cut;

/// A plate 1.2 x 0.8 x 0.3 with a pocket in its top, a hole in the pocket's
/// floor and a chamfer on a top edge and an upright one.
fn plate() -> (PartData, [u64; 4]) {
    let mut part = PartData::new(1, "Plate");
    let block = part.push_feature(
        "Block",
        extrude(
            level(0.0),
            rectangle((0.0, 0.0), (1.2, 0.8)),
            0.3,
            FeatureOperation::NewBody,
        ),
    );
    let pocket = part.push_feature(
        "Pocket",
        extrude(level(0.3), rectangle((0.1, 0.1), (0.5, 0.7)), -0.1, CUT),
    );
    let floor = 0.3_f32 - 0.1;
    let hole = part.push_feature(
        "Hole",
        extrude(
            level(floor),
            vec![SketchEntity::new(SketchCurve::Circle {
                center: Vec2::new(0.3, 0.4),
                radius: 0.05,
            })],
            -0.3,
            CUT,
        ),
    );
    let chamfer = part.push_feature(
        "Chamfer",
        FeatureKind::Chamfer(ChamferFeature {
            edges: vec![
                EdgeRef::line(Vec3::new(0.0, 0.3, 0.0), Vec3::new(1.2, 0.3, 0.0)),
                EdgeRef::line(Vec3::new(1.2, 0.0, -0.8), Vec3::new(1.2, 0.3, -0.8)),
                EdgeRef::line(Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.2, 0.0, 0.0)),
            ],
            distance: 0.02,
            second_distance: None,
            tangent_chain: false,
        }),
    );
    (part, [block, pocket, hole, chamfer])
}

#[test]
fn a_thicker_plate_takes_its_features_along() {
    let (mut part, [block, pocket, hole, chamfer]) = plate();
    set_distance(&mut part, block, 0.45);
    assert_eq!(plane(&part, pocket).origin.y, 0.45);
    assert!((plane(&part, hole).origin.y - 0.35).abs() < 1.0e-6);
    let picked = edges(&part, chamfer);
    assert_eq!(picked[0].start, Vec3::new(0.0, 0.45, 0.0));
    assert_eq!(picked[0].end, Vec3::new(1.2, 0.45, 0.0));
    // Only the upper end of the upright edge moves, and the lower edge stays.
    assert_eq!(picked[1].start, Vec3::new(1.2, 0.0, -0.8));
    assert_eq!(picked[1].end, Vec3::new(1.2, 0.45, -0.8));
    assert_eq!(picked[2].end, Vec3::new(1.2, 0.0, 0.0));
    part.validate().unwrap();

    // A drag there and back in many steps ends where it began.
    for step in 0..500 {
        set_distance(&mut part, block, 0.45 + (step as f32 * 0.7).sin() * 0.2);
    }
    set_distance(&mut part, block, 0.3);
    assert_eq!(plane(&part, pocket).origin.y, 0.3);
    assert!((plane(&part, hole).origin.y - 0.2).abs() < 1.0e-6);
    assert_eq!(edges(&part, chamfer), edges(&plate().0, chamfer));
    assert_eq!(part.features[1], plate().0.features[1]);
}

#[test]
fn a_deeper_pocket_moves_what_is_on_its_floor_only() {
    let (mut part, [_, pocket, hole, chamfer]) = plate();
    set_distance(&mut part, pocket, -0.15);
    assert_eq!(plane(&part, pocket).origin.y, 0.3);
    assert!((plane(&part, hole).origin.y - 0.15).abs() < 1.0e-6);
    assert_eq!(edges(&part, chamfer), edges(&plate().0, chamfer));
}

#[test]
fn a_wider_outline_moves_the_corners_and_what_is_on_its_sides() {
    let (mut part, [_, pocket, _, chamfer]) = plate();
    // A boss on the side at x 1.2, which looks along +x.
    let side = SketchPlane {
        origin: Vec3::new(1.2, 0.0, 0.0),
        ..SketchPlane::right()
    };
    let boss = part.push_feature(
        "Boss",
        extrude(side, rectangle((0.3, 0.1), (0.5, 0.2)), 0.1, JOIN),
    );
    let before = part.clone();
    let FeatureKind::Extrude(extrude) = &mut part.features[0].kind else {
        unreachable!()
    };
    extrude.sketch.entities = rectangle((0.0, 0.0), (1.5, 0.8));
    part.follow_moved_faces(&before);
    part.restamp();
    assert_eq!(plane(&part, pocket), plane(&before, pocket));
    assert!((plane(&part, boss).origin - Vec3::new(1.5, 0.0, 0.0)).length() < 1.0e-6);
    let picked = edges(&part, chamfer);
    assert!((picked[0].end - Vec3::new(1.5, 0.3, 0.0)).length() < 1.0e-6);
    assert!((picked[0].start - Vec3::new(0.0, 0.3, 0.0)).length() < 1.0e-6);
    assert!((picked[1].start - Vec3::new(1.5, 0.0, -0.8)).length() < 1.0e-6);
}

#[test]
fn a_leaning_wall_keeps_its_edge() {
    // A triangle whose long side leans. Its end moves up along the sweep, so
    // the corners stay on the walls.
    let mut part = PartData::new(1, "Wedge");
    let corners = [Vec2::ZERO, Vec2::new(1.0, 0.0), Vec2::new(0.0, 0.6)];
    let outline = (0..3)
        .map(|i| line(corners[i], corners[(i + 1) % 3]))
        .collect();
    let wedge = part.push_feature("Wedge", extrude(level(0.0), outline, 0.2, JOIN));
    let chamfer = part.push_feature(
        "Chamfer",
        FeatureKind::Chamfer(ChamferFeature {
            edges: vec![EdgeRef::line(
                Vec3::new(1.0, 0.2, 0.0),
                Vec3::new(0.0, 0.2, -0.6),
            )],
            distance: 0.02,
            second_distance: None,
            tangent_chain: false,
        }),
    );
    set_distance(&mut part, wedge, 0.5);
    let picked = edges(&part, chamfer)[0];
    assert!((picked.start - Vec3::new(1.0, 0.5, 0.0)).length() < 1.0e-6);
    assert!((picked.end - Vec3::new(0.0, 0.5, -0.6)).length() < 1.0e-6);
}

#[test]
fn what_is_not_on_the_moved_face_stays() {
    let (mut part, [block, ..]) = plate();
    // Drawn on the ground, although the ground is where the block ends below.
    let ground = part.push_feature(
        "Slot",
        extrude(level(0.0), rectangle((0.6, 0.2), (0.7, 0.3)), 0.6, CUT),
    );
    // Another block of the same height beside the first, with a boss on top.
    let other = part.push_feature(
        "Other",
        extrude(level(0.0), rectangle((2.0, 0.0), (2.5, 0.8)), 0.3, JOIN),
    );
    let boss = part.push_feature(
        "Boss",
        extrude(level(0.3), rectangle((2.1, 0.1), (2.2, 0.2)), 0.1, JOIN),
    );
    let before = part.clone();
    part.edit_feature(block, |feature| {
        if let FeatureKind::Extrude(extrude) = &mut feature.kind {
            extrude.extent = ExtrudeExtent::Symmetric;
        }
    });
    for id in [ground, other, boss] {
        assert_eq!(plane(&part, id), plane(&before, id));
    }
    // And the boss goes with its own block.
    set_distance(&mut part, other, 0.5);
    assert_eq!(plane(&part, boss).origin.y, 0.5);
}

#[test]
fn boxes_and_pushed_faces_carry_too() {
    let mut part = PartData::new(1, "Box");
    let block = part.push_feature(
        "Box",
        FeatureKind::Primitive(PrimitiveFeature {
            shape: PrimitiveShape::Box {
                size: Vec3::new(1.0, 0.4, 1.0),
            },
            placement: Placement::default(),
            operation: JOIN,
        }),
    );
    let top = FaceRef {
        point: Vec3::new(0.1, 0.2, 0.1),
        normal: Vec3::Y,
    };
    let push = part.push_feature(
        "Push",
        FeatureKind::PushPull(PushPullFeature {
            face: top,
            distance: 0.1,
        }),
    );
    let boss = part.push_feature(
        "Boss",
        extrude(level(0.3), rectangle((0.1, 0.1), (0.2, 0.2)), 0.1, JOIN),
    );
    part.edit_feature(block, |feature| {
        if let FeatureKind::Primitive(primitive) = &mut feature.kind {
            primitive.shape = PrimitiveShape::Box {
                size: Vec3::new(1.0, 0.6, 1.0),
            };
        }
    });
    let FeatureKind::PushPull(pushed) = &part.feature(push).unwrap().kind else {
        unreachable!()
    };
    assert!((pushed.face.point.y - 0.3).abs() < 1.0e-6);
    assert!((plane(&part, boss).origin.y - 0.4).abs() < 1.0e-6);
    set_distance(&mut part, push, 0.25);
    assert!((plane(&part, boss).origin.y - 0.55).abs() < 1.0e-6);

    // Moving and turning the whole box takes everything on it along.
    part.edit_feature(block, |feature| {
        if let FeatureKind::Primitive(primitive) = &mut feature.kind {
            primitive.placement.origin = Vec3::new(2.0, 0.0, 0.0);
            primitive.placement.rotation = Vec3::new(0.0, 0.0, std::f32::consts::FRAC_PI_2);
        }
    });
    let moved = plane(&part, boss);
    assert!((moved.normal() - Vec3::NEG_X).length() < 1.0e-5);
    assert!((moved.origin.x - (2.0 - 0.55)).abs() < 1.0e-5);
    part.validate().unwrap();
}

#[test]
fn turning_a_boss_into_a_cut_moves_nothing() {
    let (mut part, [_, pocket, hole, _]) = plate();
    let before = part.clone();
    part.edit_feature(pocket, |feature| {
        if let FeatureKind::Extrude(extrude) = &mut feature.kind {
            extrude.operation = JOIN;
            extrude.distance = 0.1;
        }
    });
    assert_eq!(plane(&part, hole), plane(&before, hole));
}
