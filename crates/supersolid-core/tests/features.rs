//! The features beyond the first seven: how they save, what they accept, what
//! moves their stamp, and how references survive new ids.
use glam::{Vec2, Vec3};
use std::collections::BTreeMap;
use supersolid_core::{
    CapEnd, ChamferFeature, CombineFeature, EdgeRef, Expression, ExtrudeExtent, ExtrudeFeature,
    FaceRef, Feature, FeatureField, FeatureGeometry, FeatureIssue, FeatureKind, FeatureOperation,
    FieldKey, FilletFeature, HoleExtent, HoleFeature, HolePositions, HoleStyle, HoleTip,
    KERNEL_VERSION, MISSING_FEATURE, Mat4, MirrorFeature, PartData, PartEvaluation, PatternAxis,
    PatternFeature, PatternLayout, Placement, PlaneDef, PlaneFeature, PlaneRef, PrimitiveFeature,
    PrimitiveShape, RepeatTarget, RevolveFeature, ShellFeature, Sketch, SketchCurve,
    SketchDimension, SketchId, SketchPlane, SketchPoint, ToolBody, Units, fields,
    remap_feature_ids, renumber_features,
};

fn face() -> FaceRef {
    FaceRef {
        point: Vec3::new(0.01, 0.005, 0.0),
        normal: Vec3::Y,
    }
}

fn edge() -> EdgeRef {
    EdgeRef::line(Vec3::ZERO, Vec3::new(0.04, 0.0, 0.0))
}

fn drawing() -> Sketch {
    let mut sketch = Sketch::new(SketchPlane::ground());
    for x in [0.0, 0.02] {
        sketch.entities.push(
            SketchCurve::Circle {
                center: Vec2::new(x, 0.0),
                radius: 0.002,
            }
            .into(),
        );
    }
    sketch.entities.push(
        SketchCurve::Line {
            start: Vec2::new(-0.01, 0.0),
            end: Vec2::new(0.03, 0.0),
        }
        .into(),
    );
    sketch.adopt();
    let id = sketch.allocate_id();
    sketch.points.push(SketchPoint {
        id,
        at: Vec2::new(0.01, 0.008),
    });
    sketch
}

fn fillet() -> FilletFeature {
    FilletFeature {
        edges: vec![edge()],
        radius: 0.005,
        tangent_chain: true,
    }
}

fn hole() -> HoleFeature {
    HoleFeature {
        on: None,
        positions: HolePositions::Face {
            face: face(),
            centers: vec![Vec3::new(0.01, 0.005, 0.0)],
        },
        diameter: 0.0045,
        style: HoleStyle::Simple,
        extent: HoleExtent::Through,
        flip: false,
    }
}

fn drawn_hole() -> HoleFeature {
    HoleFeature {
        on: Some(PlaneRef::Plane { feature: 9 }),
        positions: HolePositions::Sketch {
            sketch: drawing(),
            points: Vec::new(),
        },
        style: HoleStyle::Counterbore {
            diameter: 0.008,
            depth: 0.0044,
        },
        extent: HoleExtent::Depth {
            depth: 0.012,
            tip: HoleTip::Drill {
                angle: 118.0_f32.to_radians(),
            },
        },
        flip: true,
        ..hole()
    }
}

fn row(count: u32, spacing: f32) -> PatternAxis {
    PatternAxis {
        direction: Vec3::X,
        spacing,
        count,
    }
}

fn grid() -> PatternFeature {
    PatternFeature {
        target: RepeatTarget::Features { ids: vec![3, 4] },
        layout: PatternLayout::Linear {
            first: row(4, 0.01),
            second: Some(PatternAxis {
                direction: Vec3::Z,
                ..row(3, -0.02)
            }),
        },
        skipped: vec![5, 7],
    }
}

fn ring() -> PatternFeature {
    PatternFeature {
        target: RepeatTarget::Body,
        layout: PatternLayout::Circular {
            origin: Vec3::ZERO,
            axis: Vec3::Y,
            count: 6,
            angle: std::f32::consts::TAU,
        },
        skipped: Vec::new(),
    }
}

fn mirror() -> MirrorFeature {
    MirrorFeature {
        target: RepeatTarget::Features { ids: vec![3] },
        point: Vec3::ZERO,
        normal: Vec3::X,
        keep_original: true,
    }
}

fn plane(def: PlaneDef) -> FeatureKind {
    FeatureKind::Plane(PlaneFeature { def })
}

fn extrude(extent: ExtrudeExtent, on: Option<PlaneRef>) -> FeatureKind {
    FeatureKind::Extrude(ExtrudeFeature {
        sketch: drawing(),
        profiles: Vec::new(),
        distance: 0.005,
        extent,
        flip: false,
        operation: FeatureOperation::Join,
        on,
    })
}

fn part(kinds: impl IntoIterator<Item = FeatureKind>) -> PartData {
    let mut part = PartData::new(1, "Part");
    for kind in kinds {
        let label = kind.label();
        part.push_feature(label, kind);
    }
    part
}

fn check(kind: FeatureKind) -> Result<(), String> {
    part([kind])
        .validate()
        .map_err(|error| format!("{error:#}"))
}

/// The text each kind saves as. Files keep these names for good.
#[test]
fn every_new_kind_saves_under_fixed_names_and_reads_back() {
    let cap = PlaneRef::Cap {
        feature: 2,
        end: CapEnd::End,
    };
    let side = PlaneRef::Side {
        feature: 2,
        entity: SketchId(4),
    };
    let saved: Vec<(FeatureKind, &str, &str)> = vec![
        (
            FeatureKind::Fillet(fillet()),
            "Fillet",
            r#"{"type":"fillet","edges":[{"start":[0.0,0.0,0.0],"end":[0.04,0.0,0.0]}],"radius":0.005}"#,
        ),
        (
            FeatureKind::Fillet(FilletFeature {
                tangent_chain: false,
                ..fillet()
            }),
            "Fillet",
            r#"{"type":"fillet","edges":[{"start":[0.0,0.0,0.0],"end":[0.04,0.0,0.0]}],"radius":0.005,"tangent_chain":false}"#,
        ),
        (
            FeatureKind::Chamfer(ChamferFeature {
                edges: vec![edge()],
                distance: 0.001,
                second_distance: Some(0.002),
                tangent_chain: true,
            }),
            "Chamfer",
            r#"{"type":"chamfer","edges":[{"start":[0.0,0.0,0.0],"end":[0.04,0.0,0.0]}],"distance":0.001,"second_distance":0.002,"tangent_chain":true}"#,
        ),
        (
            FeatureKind::Shell(ShellFeature {
                open: vec![face()],
                thickness: 0.002,
                outward: true,
            }),
            "Shell",
            r#"{"type":"shell","open":[{"point":[0.01,0.005,0.0],"normal":[0.0,1.0,0.0]}],"thickness":0.002,"outward":true}"#,
        ),
        (
            FeatureKind::Hole(hole()),
            "Hole",
            r#"{"type":"hole","positions":{"source":"face","face":{"point":[0.01,0.005,0.0],"normal":[0.0,1.0,0.0]},"centers":[[0.01,0.005,0.0]]},"diameter":0.0045,"style":{"style":"simple"},"extent":{"extent":"through"}}"#,
        ),
        (
            FeatureKind::Pattern(grid()),
            "Linear pattern",
            r#"{"type":"pattern","target":{"target":"features","ids":[3,4]},"layout":{"layout":"linear","first":{"direction":[1.0,0.0,0.0],"spacing":0.01,"count":4},"second":{"direction":[0.0,0.0,1.0],"spacing":-0.02,"count":3}},"skipped":[5,7]}"#,
        ),
        (
            FeatureKind::Pattern(ring()),
            "Circular pattern",
            r#"{"type":"pattern","target":{"target":"body"},"layout":{"layout":"circular","origin":[0.0,0.0,0.0],"axis":[0.0,1.0,0.0],"count":6,"angle":6.2831855}}"#,
        ),
        (
            FeatureKind::Mirror(MirrorFeature {
                keep_original: false,
                ..mirror()
            }),
            "Mirror",
            r#"{"type":"mirror","target":{"target":"features","ids":[3]},"point":[0.0,0.0,0.0],"normal":[1.0,0.0,0.0],"keep_original":false}"#,
        ),
        (
            plane(PlaneDef::Offset {
                from: cap,
                distance: -0.01,
            }),
            "Offset plane",
            r#"{"type":"plane","def":{"plane":"offset","from":{"on":"cap","feature":2,"end":"end"},"distance":-0.01}}"#,
        ),
        (
            plane(PlaneDef::Midplane {
                a: side,
                b: PlaneRef::Face { face: face() },
            }),
            "Midplane",
            r#"{"type":"plane","def":{"plane":"midplane","a":{"on":"side","feature":2,"entity":4},"b":{"on":"face","face":{"point":[0.01,0.005,0.0],"normal":[0.0,1.0,0.0]}}}}"#,
        ),
    ];
    for (kind, label, text) in saved {
        assert_eq!(kind.label(), label);
        assert_eq!(kind.operation(), FeatureOperation::Join);
        assert_eq!(serde_json::to_string(&kind).unwrap(), text);
        assert_eq!(serde_json::from_str::<FeatureKind>(text).unwrap(), kind);
        check(kind).unwrap();
    }

    // The ones with a sketch are long, so only their own keys are spelled out.
    for (kind, keys) in [
        (
            FeatureKind::Hole(drawn_hole()),
            &[
                r#""on":{"on":"plane","feature":9}"#,
                r#""positions":{"source":"sketch","sketch":{"#,
                r#""style":{"style":"counterbore","diameter":0.008,"depth":0.0044}"#,
                r#""extent":{"extent":"depth","depth":0.012,"tip":{"tip":"drill","angle":2.0594885}}"#,
                r#""flip":true"#,
            ][..],
        ),
        (
            extrude(ExtrudeExtent::ThroughAll, Some(cap)),
            &[
                r#""extent":{"mode":"through_all"}"#,
                r#""on":{"on":"cap","feature":2,"end":"end"}"#,
            ],
        ),
        (
            extrude(ExtrudeExtent::ToPlane { target: side }, None),
            &[r#""extent":{"mode":"to_plane","target":{"on":"side","feature":2,"entity":4}}"#],
        ),
    ] {
        let text = serde_json::to_string(&kind).unwrap();
        for key in keys {
            assert!(text.contains(key), "{key} in {text}");
        }
        assert_eq!(serde_json::from_str::<FeatureKind>(&text).unwrap(), kind);
        check(kind).unwrap();
    }
}

#[test]
fn whole_parts_with_every_kind_round_trip_with_their_stamp() {
    let mut part = part([
        FeatureKind::Fillet(fillet()),
        FeatureKind::Shell(ShellFeature {
            open: Vec::new(),
            thickness: 0.002,
            outward: false,
        }),
        FeatureKind::Hole(drawn_hole()),
        FeatureKind::Hole(hole()),
        FeatureKind::Pattern(grid()),
        FeatureKind::Mirror(mirror()),
        plane(PlaneDef::Offset {
            from: PlaneRef::Plane { feature: 40 },
            distance: 0.0,
        }),
    ]);
    let radius = FieldKey::new(FeatureField::Radius).unwrap();
    part.features[0]
        .expressions
        .insert(radius, Expression::new("wall * 2", Units::new_document()));
    part.evaluated = Some(PartEvaluation::new(part.stamp, Vec::new()));
    // References at features 9 and 40, which are not there, are for the
    // kernel to report.
    part.validate().unwrap();
    let text = serde_json::to_string(&part).unwrap();
    assert!(text.contains(r#""expressions":{"radius":{"text":"wall * 2","unit":"mm"}}"#));
    assert!(text.contains(r#""kernel":1"#));
    let back: PartData = serde_json::from_str(&text).unwrap();
    assert_eq!(back, part);
    assert_eq!(back.content_hash(), part.stamp);
}

#[test]
fn values_no_shape_can_have_are_refused() {
    type Damage<T> = fn(&mut T);
    fn refused<T: Clone>(good: &T, kind: fn(T) -> FeatureKind, damage: &[(Damage<T>, &str)]) {
        check(kind(good.clone())).unwrap();
        for (index, (damage, message)) in damage.iter().enumerate() {
            let mut bad = good.clone();
            damage(&mut bad);
            let error = check(kind(bad)).expect_err(&format!("{message} ({index})"));
            assert!(error.contains(message), "{index}: {error}");
        }
    }

    refused(
        &fillet(),
        FeatureKind::Fillet,
        &[
            (|f| f.radius = 0.0, "Fillet radius"),
            (|f| f.radius = -0.001, "Fillet radius"),
            (|f| f.radius = f32::NAN, "Fillet radius"),
            (|f| f.radius = f32::INFINITY, "Fillet radius"),
            (|f| f.edges.clear(), "one to 4096 edges"),
            (|f| f.edges = vec![edge(); 4097], "one to 4096 edges"),
            (|f| f.edges[0].start.x = f32::NAN, "fillet edge reference"),
        ],
    );
    refused(
        &ChamferFeature {
            edges: vec![edge()],
            distance: 0.001,
            second_distance: Some(0.002),
            tangent_chain: false,
        },
        FeatureKind::Chamfer,
        &[
            (|f| f.second_distance = Some(0.0), "Chamfer distance"),
            (|f| f.second_distance = Some(f32::NAN), "Chamfer distance"),
        ],
    );
    refused(
        &ShellFeature {
            open: vec![face()],
            thickness: 0.002,
            outward: false,
        },
        FeatureKind::Shell,
        &[
            (|f| f.thickness = 0.0, "Shell thickness"),
            (|f| f.thickness = f32::NAN, "Shell thickness"),
            (|f| f.open = vec![face(); 4097], "at most 4096 faces"),
            (|f| f.open[0].normal = Vec3::ZERO, "shell face reference"),
        ],
    );
    refused(
        &drawn_hole(),
        FeatureKind::Hole,
        &[
            (|f| f.diameter = 0.0, "Hole diameter"),
            (|f| f.diameter = f32::NAN, "Hole diameter"),
            (|f| f.diameter = 0.008, "wider than the hole"),
            (
                |f| f.on = Some(PlaneRef::Plane { feature: 0 }),
                "hole plane",
            ),
            (
                |f| {
                    f.style = HoleStyle::Counterbore {
                        diameter: 0.008,
                        depth: 0.0,
                    }
                },
                "Counterbore depth",
            ),
            (
                |f| {
                    f.style = HoleStyle::Countersink {
                        diameter: 0.008,
                        angle: 3.1,
                    }
                },
                "Countersink angle",
            ),
            (
                |f| {
                    f.style = HoleStyle::Countersink {
                        diameter: f32::NAN,
                        angle: 1.5,
                    }
                },
                "wider than the hole",
            ),
            (
                |f| {
                    f.extent = HoleExtent::Depth {
                        depth: -0.01,
                        tip: HoleTip::Flat,
                    }
                },
                "Hole depth",
            ),
            (
                |f| {
                    f.extent = HoleExtent::Depth {
                        depth: 0.01,
                        tip: HoleTip::Drill { angle: f32::NAN },
                    }
                },
                "Drill point angle",
            ),
            (
                |f| {
                    f.positions = HolePositions::Face {
                        face: face(),
                        centers: Vec::new(),
                    }
                },
                "one to 4096 centres",
            ),
            (
                |f| {
                    f.positions = HolePositions::Face {
                        face: face(),
                        centers: vec![Vec3::NAN],
                    }
                },
                "hole centre",
            ),
            (
                |f| {
                    f.positions = HolePositions::Sketch {
                        sketch: drawing(),
                        points: vec![Vec2::ZERO; 4097],
                    }
                },
                "hole centre",
            ),
        ],
    );
    refused(
        &grid(),
        FeatureKind::Pattern,
        &[
            (
                |f| f.target = RepeatTarget::Features { ids: Vec::new() },
                "one to 256 features",
            ),
            (
                |f| {
                    f.target = RepeatTarget::Features {
                        ids: (1..=257).collect(),
                    }
                },
                "one to 256 features",
            ),
            (
                |f| f.target = RepeatTarget::Features { ids: vec![3, 3] },
                "nonzero and unique",
            ),
            (
                |f| f.target = RepeatTarget::Features { ids: vec![0] },
                "nonzero and unique",
            ),
            (|f| f.skipped = vec![0], "skipped copies"),
            (|f| f.skipped = vec![1; 2001], "skipped copies"),
            (|f| axis(f).count = 0, "between 1 and 1000"),
            (|f| axis(f).count = 1001, "between 1 and 1000"),
            (|f| axis(f).count = 1000, "between 2 and 2000 copies"),
            (|f| axis(f).spacing = 0.0, "Pattern spacing"),
            (|f| axis(f).spacing = f32::NAN, "Pattern spacing"),
            (|f| axis(f).direction = Vec3::ZERO, "pattern direction"),
            (
                |f| {
                    f.layout = PatternLayout::Linear {
                        first: row(1, 0.01),
                        second: None,
                    }
                },
                "between 2 and 2000 copies",
            ),
        ],
    );
    refused(
        &ring(),
        FeatureKind::Pattern,
        &[
            (|f| turn(f, |_, count, _| *count = 1), "between 2 and 2000"),
            (|f| turn(f, |_, count, _| *count = 0), "between 2 and 2000"),
            (|f| turn(f, |_, count, _| *count = 1001), "and 1000"),
            (|f| turn(f, |_, _, angle| *angle = 0.0), "Pattern angle"),
            (|f| turn(f, |_, _, angle| *angle = 7.0), "Pattern angle"),
            (|f| turn(f, |axis, _, _| *axis = Vec3::ONE), "pattern axis"),
        ],
    );
    refused(
        &mirror(),
        FeatureKind::Mirror,
        &[
            (|f| f.normal = Vec3::ZERO, "mirror plane"),
            (|f| f.point.y = f32::NAN, "mirror plane"),
        ],
    );
    for (def, message) in [
        (
            PlaneDef::Offset {
                from: PlaneRef::Face { face: face() },
                distance: f32::NAN,
            },
            "Plane offset",
        ),
        (
            PlaneDef::Offset {
                from: PlaneRef::Cap {
                    feature: 0,
                    end: CapEnd::Start,
                },
                distance: 0.01,
            },
            "plane reference",
        ),
        (
            PlaneDef::Midplane {
                a: PlaneRef::Plane { feature: 1 },
                b: PlaneRef::Side {
                    feature: 1,
                    entity: SketchId::NONE,
                },
            },
            "plane reference",
        ),
    ] {
        let error = check(plane(def)).unwrap_err();
        assert!(error.contains(message), "{error}");
    }
    let nowhere = PlaneRef::Plane { feature: 0 };
    let error = check(extrude(ExtrudeExtent::ToPlane { target: nowhere }, None)).unwrap_err();
    assert!(error.contains("extrude target"), "{error}");
    let error = check(extrude(ExtrudeExtent::OneSide, Some(nowhere))).unwrap_err();
    assert!(error.contains("sketch plane"), "{error}");

    let mut formulas = part([FeatureKind::Fillet(fillet())]);
    let radius = FieldKey::new(FeatureField::Radius).unwrap();
    for bad in [" ".to_owned(), "1".repeat(257)] {
        formulas.features[0].expressions.insert(
            radius,
            Expression {
                text: bad,
                unit: Units::new_document().length,
            },
        );
        assert!(formulas.validate().is_err());
    }
}

fn axis(pattern: &mut PatternFeature) -> &mut PatternAxis {
    match &mut pattern.layout {
        PatternLayout::Linear { first, .. } => first,
        PatternLayout::Circular { .. } => unreachable!(),
    }
}

fn turn(pattern: &mut PatternFeature, edit: fn(&mut Vec3, &mut u32, &mut f32)) {
    match &mut pattern.layout {
        PatternLayout::Circular {
            axis, count, angle, ..
        } => edit(axis, count, angle),
        PatternLayout::Linear { .. } => unreachable!(),
    }
}

/// A hole can sit on any free point of its sketch, so points count for holes.
/// What only explains the drawing never does.
#[test]
fn a_holes_stamp_follows_its_points_and_nothing_that_explains_them() {
    let stamp = |edit: &dyn Fn(&mut Sketch)| {
        let mut hole = drawn_hole();
        let HolePositions::Sketch { sketch, .. } = &mut hole.positions else {
            unreachable!()
        };
        edit(sketch);
        let part = part([FeatureKind::Hole(hole)]);
        part.validate().unwrap();
        part.stamp
    };
    let plain = stamp(&|_| {});
    assert_eq!(
        stamp(&|sketch| {
            sketch.points[0].id = sketch.allocate_id();
            let id = sketch.allocate_id();
            sketch.dimensions.push(SketchDimension {
                id,
                name: "d1".into(),
                kind: supersolid_core::DimensionKind::Diameter {
                    curve: sketch.entities[0].id,
                },
                value: 0.004,
                expression: Some(Expression::new("bolt", Units::new_document())),
                driven: false,
                label: Vec2::ONE,
            });
        }),
        plain
    );
    assert_ne!(stamp(&|sketch| sketch.points[0].at.x += 0.001), plain);
    assert_ne!(stamp(&|sketch| sketch.points.clear()), plain);
    assert_ne!(stamp(&|sketch| sketch.plane.origin.y = 0.01), plain);

    // An extrude makes nothing from a free point.
    let mut solid = part([extrude(ExtrudeExtent::OneSide, None)]);
    let before = solid.content_hash();
    let sketch = solid.features[0].kind.sketch_mut().unwrap();
    sketch.points.clear();
    assert_eq!(solid.content_hash(), before);
}

#[test]
fn planes_count_toward_the_stamp_and_formulas_and_axis_lines_do_not() {
    let revolve = |on, axis_entity| {
        FeatureKind::Revolve(RevolveFeature {
            sketch: drawing(),
            profiles: Vec::new(),
            axis_origin: Vec2::ZERO,
            axis_direction: Vec2::X,
            angle: 1.0,
            operation: FeatureOperation::Join,
            on,
            axis_entity,
        })
    };
    let on = Some(PlaneRef::Face { face: face() });
    let plain = part([revolve(None, None)]);
    assert_ne!(part([revolve(on, None)]).stamp, plain.stamp);
    assert_eq!(part([revolve(None, Some(SketchId(3)))]).stamp, plain.stamp);
    assert!(check(revolve(None, Some(SketchId::NONE))).is_err());
    assert_ne!(
        part([extrude(ExtrudeExtent::OneSide, on)]).stamp,
        part([extrude(ExtrudeExtent::OneSide, None)]).stamp
    );

    let mut driven = plain.clone();
    driven.features[0].expressions.insert(
        FieldKey::new(FeatureField::Angle).unwrap(),
        Expression::new("lean", Units::new_document()),
    );
    assert_eq!(driven.content_hash(), plain.stamp);
}

/// Drag previews compare features without stamping them, and have to agree.
#[test]
fn features_compare_equal_exactly_when_they_stamp_alike() {
    type Edit = fn(&mut FeatureKind);
    fn revolve(kind: &mut FeatureKind) -> &mut RevolveFeature {
        let FeatureKind::Revolve(revolve) = kind else {
            unreachable!()
        };
        revolve
    }
    fn extruded(kind: &mut FeatureKind) -> &mut ExtrudeFeature {
        let FeatureKind::Extrude(extrude) = kind else {
            unreachable!()
        };
        extrude
    }
    fn drilled(kind: &mut FeatureKind) -> &mut HoleFeature {
        let FeatureKind::Hole(hole) = kind else {
            unreachable!()
        };
        hole
    }
    // What any sketch can change: an id, a point, a curve, its plane.
    let sketched: [Edit; 6] = [
        |_| {},
        |kind| {
            let sketch = kind.sketch_mut().unwrap();
            sketch.entities[0].id = sketch.allocate_id();
        },
        |kind| kind.sketch_mut().unwrap().points[0].at.x += 0.001,
        |kind| kind.sketch_mut().unwrap().entities[1].construction = true,
        |kind| kind.sketch_mut().unwrap().entities.truncate(2),
        |kind| kind.sketch_mut().unwrap().plane.origin.y = 0.01,
    ];
    let turned = FeatureKind::Revolve(RevolveFeature {
        sketch: drawing(),
        profiles: Vec::new(),
        axis_origin: Vec2::ZERO,
        axis_direction: Vec2::X,
        angle: 1.0,
        operation: FeatureOperation::Join,
        on: None,
        axis_entity: None,
    });
    let cases: [(FeatureKind, Vec<Edit>); 4] = [
        (
            extrude(ExtrudeExtent::OneSide, None),
            vec![
                |kind| extruded(kind).profiles.push(Vec2::ZERO),
                |kind| extruded(kind).distance = 0.006,
                |kind| extruded(kind).extent = ExtrudeExtent::Symmetric,
                |kind| extruded(kind).flip = true,
                |kind| extruded(kind).operation = FeatureOperation::Cut,
                |kind| extruded(kind).on = Some(PlaneRef::Face { face: face() }),
            ],
        ),
        (
            turned,
            vec![
                |kind| revolve(kind).profiles.push(Vec2::ZERO),
                |kind| revolve(kind).axis_origin.y = 0.01,
                |kind| revolve(kind).axis_direction = Vec2::Y,
                |kind| revolve(kind).angle = 2.0,
                |kind| revolve(kind).operation = FeatureOperation::Cut,
                |kind| revolve(kind).on = Some(PlaneRef::Face { face: face() }),
                |kind| revolve(kind).axis_entity = Some(SketchId(3)),
            ],
        ),
        (
            FeatureKind::Hole(drawn_hole()),
            vec![
                |kind| drilled(kind).on = Some(PlaneRef::Face { face: face() }),
                |kind| drilled(kind).positions = hole().positions,
                |kind| drilled(kind).diameter = 0.003,
                |kind| drilled(kind).style = HoleStyle::Simple,
                |kind| drilled(kind).extent = HoleExtent::Through,
                |kind| drilled(kind).flip = !drilled(kind).flip,
            ],
        ),
        (FeatureKind::Fillet(fillet()), Vec::new()),
    ];
    let mut alike = 0;
    for (kind, edits) in cases {
        let mut versions = vec![kind.clone()];
        let sketch_edits = if kind.sketch().is_some() {
            &sketched[..]
        } else {
            &sketched[..1]
        };
        for edit in sketch_edits.iter().chain(&edits) {
            let mut kind = kind.clone();
            edit(&mut kind);
            versions.push(kind);
        }
        for a in &versions {
            for b in &versions {
                // On their own, and inside the tool of a combine.
                let nested = |kind: &FeatureKind| {
                    FeatureKind::Combine(CombineFeature {
                        operation: FeatureOperation::Join,
                        tools: vec![ToolBody {
                            name: "Tool".into(),
                            transform: Mat4::IDENTITY,
                            features: vec![Feature::new(1, "Step", kind.clone())],
                        }],
                    })
                };
                for (a, b) in [(a.clone(), b.clone()), (nested(a), nested(b))] {
                    let same = part([a.clone()]).stamp == part([b.clone()]).stamp;
                    let (a, b) = (Feature::new(1, "One", a), Feature::new(1, "Two", b));
                    assert_eq!(
                        FeatureGeometry(&a) == FeatureGeometry(&b),
                        same,
                        "{a:?}\n{b:?}"
                    );
                    alike += usize::from(same && a.kind != b.kind);
                }
            }
        }
    }
    assert!(alike > 0, "some differ only in what stamps leave out");
}

/// Failures of an old kernel are tried again. Results without problems are
/// not, or every old file would regenerate when it is opened.
#[test]
fn an_older_kernels_failures_are_pending_and_its_results_are_not() {
    let issue = FeatureIssue {
        feature: 1,
        message: "could not intersect these bodies".into(),
        suggestion: String::new(),
        warning: false,
    };
    let mut part = part([FeatureKind::Fillet(fillet())]);
    let evaluated = |kernel, issues: &[FeatureIssue]| {
        Some(PartEvaluation {
            stamp: part.stamp,
            kernel,
            issues: issues.to_vec(),
        })
    };
    let (old_good, old_bad, new_bad, newer_bad) = (
        evaluated(0, &[]),
        evaluated(0, std::slice::from_ref(&issue)),
        evaluated(KERNEL_VERSION, std::slice::from_ref(&issue)),
        evaluated(KERNEL_VERSION + 1, std::slice::from_ref(&issue)),
    );
    part.evaluated = old_good;
    assert!(part.is_evaluated() && !part.is_pending());
    part.evaluated = old_bad;
    assert!(!part.is_evaluated() && part.is_pending());
    assert!(
        part.issues().is_empty(),
        "nothing is known until it has run"
    );
    // The retry can end without a result. Then it is not tried for ever.
    part.failed = Some(PartEvaluation::new(part.stamp, vec![issue.clone()]));
    assert!(!part.is_pending() && part.regeneration_failed());
    assert_eq!(part.issues(), std::slice::from_ref(&issue));
    part.failed = None;
    for current in [new_bad, newer_bad] {
        part.evaluated = current;
        assert!(part.is_evaluated() && !part.is_pending());
        assert_eq!(part.issues(), std::slice::from_ref(&issue));
    }
}

fn box_kind() -> FeatureKind {
    FeatureKind::Primitive(PrimitiveFeature {
        shape: PrimitiveShape::Box { size: Vec3::ONE },
        placement: Placement::default(),
        operation: FeatureOperation::Join,
    })
}

/// A history that names its own features in every way there is, with one
/// reference (77) at a feature that was deleted.
fn cross_referenced() -> Vec<Feature> {
    let cap = |feature| PlaneRef::Cap {
        feature,
        end: CapEnd::End,
    };
    let side = PlaneRef::Side {
        feature: 2,
        entity: SketchId(1),
    };
    let nested = vec![
        Feature::new(11, "Base", box_kind()),
        Feature::new(
            12,
            "Copies",
            FeatureKind::Pattern(PatternFeature {
                target: RepeatTarget::Features { ids: vec![11] },
                ..ring()
            }),
        ),
    ];
    vec![
        Feature::new(1, "Box", box_kind()),
        Feature::new(2, "Boss", extrude(ExtrudeExtent::OneSide, Some(cap(1)))),
        Feature::new(
            3,
            "Plane",
            plane(PlaneDef::Midplane {
                a: side,
                b: PlaneRef::Face { face: face() },
            }),
        ),
        Feature::new(
            4,
            "Up to",
            extrude(
                ExtrudeExtent::ToPlane {
                    target: PlaneRef::Plane { feature: 3 },
                },
                Some(PlaneRef::Plane { feature: 77 }),
            ),
        ),
        Feature::new(
            5,
            "Hole",
            FeatureKind::Hole(HoleFeature {
                on: Some(cap(4)),
                ..drawn_hole()
            }),
        ),
        Feature::new(
            6,
            "Pattern",
            FeatureKind::Pattern(PatternFeature {
                target: RepeatTarget::Features {
                    ids: vec![5, 77, 2, 78],
                },
                ..ring()
            }),
        ),
        Feature::new(7, "Mirror", FeatureKind::Mirror(mirror())),
        Feature::new(
            8,
            "Offset",
            plane(PlaneDef::Offset {
                from: PlaneRef::Plane { feature: 3 },
                distance: 0.01,
            }),
        ),
        Feature::new(
            10,
            "Join",
            FeatureKind::Combine(CombineFeature {
                operation: FeatureOperation::Join,
                tools: vec![ToolBody {
                    name: "Tool".into(),
                    transform: Mat4::IDENTITY,
                    features: nested,
                }],
            }),
        ),
    ]
}

/// Every feature id a history refers to, in order.
fn references(features: &[Feature]) -> Vec<u64> {
    let mut found = Vec::new();
    for feature in supersolid_core::all_features(features) {
        let target = |target: &RepeatTarget| match target {
            RepeatTarget::Body => Vec::new(),
            RepeatTarget::Features { ids } => ids.clone(),
        };
        let mut planes = Vec::new();
        match &feature.kind {
            FeatureKind::Extrude(extrude) => {
                planes.extend(extrude.on);
                if let ExtrudeExtent::ToPlane { target } = extrude.extent {
                    planes.push(target);
                }
            }
            FeatureKind::Hole(hole) => planes.extend(hole.on),
            FeatureKind::Plane(plane) => match plane.def {
                PlaneDef::Offset { from, .. } => planes.push(from),
                PlaneDef::Midplane { a, b } => planes.extend([a, b]),
            },
            FeatureKind::Pattern(pattern) => found.extend(target(&pattern.target)),
            FeatureKind::Mirror(mirror) => found.extend(target(&mirror.target)),
            _ => {}
        }
        found.extend(planes.iter().filter_map(PlaneRef::feature));
    }
    found
}

#[test]
fn references_follow_new_ids_and_broken_ones_stay_broken() {
    let original = cross_referenced();
    assert_eq!(
        references(&original),
        [1, 2, 77, 3, 4, 5, 77, 2, 78, 3, 3, 11]
    );

    // Only what is asked for changes, and only references do.
    let mut moved = original.clone();
    remap_feature_ids(&mut moved, &BTreeMap::from([(2, 200), (11, 110), (3, 2)]));
    assert_eq!(
        references(&moved),
        [1, 200, 77, 2, 4, 5, 77, 200, 78, 2, 2, 110]
    );
    let ids = |features: &[Feature]| -> Vec<u64> {
        supersolid_core::all_features(features)
            .map(|feature| feature.id)
            .collect()
    };
    assert_eq!(ids(&moved), ids(&original));

    // Taken into a part whose next id is 70. The deleted 77 would come to
    // mean the sixth feature here if it kept its number.
    let mut taken = original.clone();
    let mut next = 69;
    renumber_features(&mut taken, &mut || {
        next += 1;
        next
    });
    assert_eq!(ids(&taken), (70..=80).collect::<Vec<_>>());
    assert_eq!(
        references(&taken),
        [
            70,
            71,
            MISSING_FEATURE,
            72,
            73,
            74,
            // Two missing features are one missing feature.
            MISSING_FEATURE,
            71,
            72,
            72,
            79
        ]
    );
    let mut part = PartData::new(1, "Whole");
    part.features = taken;
    part.next_feature_id = 81;
    part.restamp();
    part.validate().unwrap();
}

#[test]
fn fields_have_one_name_each_and_only_numbers_have_one() {
    let mut seen = std::collections::BTreeSet::new();
    for key in FieldKey::all() {
        let text = key.to_string();
        assert!(seen.insert(text.clone()), "{text}");
        assert_eq!(text.parse::<FieldKey>().unwrap(), key);
        assert_eq!(FieldKey::new(key.field()), Some(key));
        assert!(key.field().quantity().is_some());
        assert_eq!(
            serde_json::from_str::<FieldKey>(&serde_json::to_string(&key).unwrap()).unwrap(),
            key
        );
    }
    for name in [
        "size.x",
        "radius",
        "distance",
        "thickness",
        "diameter",
        "spacing.0",
        "count.0",
        "angle",
        "origin.y",
        "rotation.z",
        "back_distance",
    ] {
        assert!(seen.contains(name), "{name}");
    }
    assert_eq!(FieldKey::new(FeatureField::Name), None);
    assert_eq!(FieldKey::new(FeatureField::Size(3)), None);
    assert!("name".parse::<FieldKey>().is_err());
    assert!(serde_json::from_str::<FieldKey>(r#""size.w""#).is_err());
}

fn feature(kind: FeatureKind) -> Feature {
    Feature::new(1, "Feature", kind)
}

#[test]
fn every_value_of_the_new_kinds_reads_writes_and_checks() {
    use FeatureField as F;
    let countersunk = HoleFeature {
        style: HoleStyle::Countersink {
            diameter: 0.009,
            angle: 90.0_f32.to_radians(),
        },
        ..hole()
    };
    // A field, its value now, a good new value and a bad one.
    type Try = (F, f32, f32, f32);
    let cases: Vec<(FeatureKind, Vec<Try>)> = vec![
        (
            FeatureKind::Fillet(fillet()),
            vec![(F::Radius, 0.005, 0.002, 0.0)],
        ),
        (
            FeatureKind::Chamfer(ChamferFeature {
                edges: vec![edge()],
                distance: 0.001,
                second_distance: Some(0.002),
                tangent_chain: false,
            }),
            vec![
                (F::Distance, 0.001, 0.003, -0.001),
                (F::SecondDistance, 0.002, 0.004, 0.0),
            ],
        ),
        (
            FeatureKind::Shell(ShellFeature {
                open: Vec::new(),
                thickness: 0.002,
                outward: false,
            }),
            vec![(F::Thickness, 0.002, 0.0012, -1.0)],
        ),
        (
            FeatureKind::Hole(drawn_hole()),
            vec![
                (F::Diameter, 0.0045, 0.005, 0.008),
                (F::HeadDiameter, 0.008, 0.01, 0.004),
                (F::HeadDepth, 0.0044, 0.005, 0.0),
                (F::Depth, 0.012, 0.01, 0.0),
                (F::TipAngle, 118.0, 135.0, 175.0),
            ],
        ),
        (
            FeatureKind::Hole(countersunk),
            vec![(F::HeadAngle, 90.0, 82.0, 5.0)],
        ),
        (
            FeatureKind::Pattern(grid()),
            vec![
                (F::Spacing(0), 0.01, -0.015, 0.0),
                (F::Spacing(1), -0.02, 0.02, 0.0),
                (F::Count(0), 4.0, 9.0, 2.5),
                (F::Count(1), 3.0, 1.0, 1001.0),
            ],
        ),
        (
            FeatureKind::Pattern(ring()),
            vec![
                (F::Count(0), 6.0, 8.0, 1.0),
                (F::Angle, 360.0, -90.0, 361.0),
            ],
        ),
        (
            plane(PlaneDef::Offset {
                from: PlaneRef::Face { face: face() },
                distance: 0.01,
            }),
            vec![(F::Distance, 0.01, 0.0, 2.0e6)],
        ),
        (FeatureKind::Mirror(mirror()), Vec::new()),
    ];
    for (kind, values) in cases {
        let original = feature(kind);
        let fields: Vec<F> = FieldKey::all()
            .map(FieldKey::field)
            .filter(|&field| fields::value(&original, field).is_some())
            .collect();
        assert_eq!(
            fields.len(),
            values.len() + usize::from(values.iter().any(|v| v.0 == F::HeadAngle)) * 2,
            "{fields:?}"
        );
        for (field, now, good, bad) in values {
            let mut edited = original.clone();
            let value = |feature: &Feature| fields::value(feature, field).unwrap();
            assert!((value(&edited) - now).abs() <= now.abs() * 1.0e-6);
            assert!(fields::set(&mut edited, field, bad).is_err(), "{field:?}");
            assert!(fields::set(&mut edited, field, f32::NAN).is_err());
            assert_eq!(edited, original, "a refused value changes nothing");
            fields::set(&mut edited, field, good).unwrap();
            assert!((value(&edited) - good).abs() <= good.abs() * 1.0e-6);
            let mut part = part([edited.kind.clone()]);
            part.validate().unwrap();
            fields::set(&mut part.features[0], field, good).unwrap();
            part.validate().unwrap();
        }
    }

    // One count at a time can be within reason while the product is not.
    let mut large = feature(FeatureKind::Pattern(grid()));
    fields::set(&mut large, F::Count(0), 600.0).unwrap();
    let error = fields::set(&mut large, F::Count(1), 4.0).unwrap_err();
    assert_eq!(error, "A pattern makes between 2 and 2000 copies");
    assert_eq!(fields::value(&large, F::Count(1)), Some(3.0));
    // An extrude up to something has no length of its own.
    let mut through = feature(extrude(ExtrudeExtent::ThroughAll, None));
    assert_eq!(fields::value(&through, F::Distance), None);
    assert!(fields::set(&mut through, F::Distance, 0.1).is_err());
}

#[test]
fn undo_budgets_count_what_the_new_kinds_hold() {
    let size = |kind| part([kind]).approximate_bytes();
    let many = |count| {
        FeatureKind::Fillet(FilletFeature {
            edges: vec![edge(); count],
            ..fillet()
        })
    };
    assert_eq!(
        size(many(1001)) - size(many(1)),
        1000 * std::mem::size_of::<EdgeRef>()
    );
    let mut sketched = drawn_hole();
    let small = size(FeatureKind::Hole(sketched.clone()));
    if let HolePositions::Sketch { sketch, points } = &mut sketched.positions {
        sketch.entities.extend_from_within(..);
        points.extend([Vec2::ZERO; 100]);
    }
    assert!(size(FeatureKind::Hole(sketched)) >= small + 800);

    let mut driven = part([many(1)]);
    let before = driven.approximate_bytes();
    driven.features[0].expressions.insert(
        FieldKey::new(FeatureField::Radius).unwrap(),
        Expression::new(&"1+".repeat(100), Units::new_document()),
    );
    assert!(driven.approximate_bytes() >= before + 199);
}
