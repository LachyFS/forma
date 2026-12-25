//! What a document knows beyond its objects: units, parameters and the
//! section view, how formulas drive the model, and older files.
use glam::{DVec2, Vec2, Vec3};
use supersolid_core::params::Parameters;
use supersolid_core::{
    ConstraintKind, DimensionKind, Expression, ExtrudeExtent, ExtrudeFeature, Feature,
    FeatureField, FeatureKind, FeatureOperation, FieldKey, FixedTarget, FormulaSource, History,
    HoleExtent, HoleFeature, HolePositions, HoleStyle, LengthUnit, Mesh, ObjectData, PartData,
    PatternAxis, PatternFeature, PatternLayout, Placement, PointRef, Primitive, PrimitiveFeature,
    PrimitiveShape, RepeatTarget, Scene, SectionView, Sketch, SketchConstraint, SketchCurve,
    SketchDimension, SketchPlane, Units, decode_normal, encode_normal, fields,
};

/// Saved by the last build that wrote version 4 (commit 137cc06): three
/// parts, of which one was evaluated, one had a failed feature and one was
/// still to be regenerated, with a mesh, a sketch, a light and a camera.
const VERSION_4: &[u8] = include_bytes!("data/version-4.supersolid");

const MM: Units = Units::new(LengthUnit::Millimetre);

fn json(bytes: &[u8]) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn version_4_documents_load_and_save_unchanged_but_for_the_version() {
    let scene = Scene::from_bytes(VERSION_4).unwrap();
    assert_eq!(scene.units, Units::legacy());
    assert!(scene.parameters.is_empty() && scene.section.is_none());
    let mut before = json(VERSION_4);
    assert_eq!(before["version"], 4);
    let saved = scene.to_bytes().unwrap();
    let after = json(&saved);
    assert_eq!(after["version"], 5);
    before["version"] = 5.into();
    // Values, not text: key order depends on which crates are built together.
    assert_eq!(before, after);
    assert_eq!(Scene::from_bytes(&saved).unwrap(), scene);
}

#[test]
fn version_4_parts_keep_their_stamps_and_only_failures_run_again() {
    let scene = Scene::from_bytes(VERSION_4).unwrap();
    let recorded: Vec<u64> = json(VERSION_4)["scene"]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| part["stamp"].as_u64().unwrap())
        .collect();
    let stamps: Vec<u64> = scene.parts.iter().map(PartData::content_hash).collect();
    assert_eq!(stamps, recorded);
    let states: Vec<(bool, bool)> = scene
        .parts
        .iter()
        .map(|part| {
            let had_issues = part
                .evaluated
                .as_ref()
                .is_some_and(|e| !e.issues.is_empty());
            (had_issues, part.is_pending())
        })
        .collect();
    assert_eq!(states, [(false, false), (true, true), (false, true)]);

    // The retry succeeds, and then the part is settled for good.
    let mut scene = scene;
    let (id, stamp) = (scene.parts[1].id, scene.parts[1].stamp);
    let mesh = tessellation();
    assert!(
        scene
            .set_part_tessellation(id, stamp, Some(mesh), Vec::new())
            .unwrap()
    );
    let reopened = Scene::from_bytes(&scene.to_bytes().unwrap()).unwrap();
    assert!(reopened.parts[1].is_evaluated());
    assert_eq!(reopened, scene);
}

#[test]
fn versions_this_build_does_not_know_are_refused() {
    for version in [0, 6, 99] {
        let mut document = json(VERSION_4);
        document["version"] = version.into();
        let error = Scene::from_bytes(&serde_json::to_vec(&document).unwrap()).unwrap_err();
        assert!(error.to_string().contains("newer Supersolid"), "{error:#}");
    }
}

fn tessellation() -> Mesh {
    let mut mesh = Mesh::primitive(Primitive::Plane);
    mesh.clear_attributes();
    mesh.faces = vec![vec![0, 1, 2], vec![0, 2, 3]];
    mesh.groups = vec![0, 0];
    mesh
}

#[test]
fn units_parameters_and_the_section_round_trip() {
    let mut scene = Scene::new_document();
    assert_eq!(scene.units, MM);
    assert_eq!(Scene::empty().units, Units::legacy());
    scene.parameters.add("wall", "3", MM).unwrap();
    scene.parameters.add("lip", "wall * 2", MM).unwrap();
    scene.section = SectionView::new(Vec3::new(0.0, 0.01, 0.0), Vec3::X);
    let saved = scene.to_bytes().unwrap();
    let text = json(&saved);
    assert_eq!(text["scene"]["units"]["length"], "mm");
    assert_eq!(text["scene"]["parameters"][1]["name"], "lip");
    assert_eq!(text["scene"]["section"]["hatch"], true);
    assert_eq!(Scene::from_bytes(&saved).unwrap(), scene);

    // Nothing is written for a document that has none of it.
    let plain = json(&Scene::empty().to_bytes().unwrap());
    for key in ["units", "parameters", "section"] {
        assert!(plain["scene"].get(key).is_none(), "{key}");
    }

    let mut bad = scene.clone();
    bad.section.as_mut().unwrap().normal = Vec3::NAN;
    assert!(bad.to_bytes().is_err());
    let mut twice = text;
    twice["scene"]["parameters"][1]["name"] = "Wall".into();
    let error = Scene::from_bytes(&serde_json::to_vec(&twice).unwrap()).unwrap_err();
    assert!(format!("{error:#}").contains("Two parameters"), "{error:#}");
}

#[test]
fn typed_fractions_come_back_from_a_file_exactly() {
    let mut scene = Scene::new_document();
    for i in 1..=400 {
        scene
            .parameters
            .add(&format!("p{i}"), &format!("{i}/58"), MM)
            .unwrap();
    }
    // One that a reader taking the nearest fast answer gets wrong.
    let value = scene.parameters.by_name("p95").unwrap().value;
    assert_eq!(value, 0.001_637_931_034_482_758_7);
    let mut sketch = corner();
    for (index, dimension) in sketch.dimensions.iter_mut().enumerate() {
        dimension.value = value * (index + 1) as f64;
    }
    for i in 1..40 {
        let id = sketch.allocate_id();
        let point = PointRef::End {
            id: sketch.entities[1].id,
        };
        sketch.constraints.push(SketchConstraint {
            id,
            kind: ConstraintKind::Fixed {
                target: FixedTarget::Point {
                    point,
                    at: DVec2::new(value * f64::from(i), value / f64::from(i)),
                },
            },
            auto: false,
        });
    }
    scene.add_sketch("Corner", sketch).unwrap();
    let saved = scene.to_bytes().unwrap();
    let back = Scene::from_bytes(&saved).unwrap();
    assert_eq!(back.parameters, scene.parameters);
    assert_eq!(back, scene);
    assert_eq!(back.to_bytes().unwrap(), saved);
}

#[test]
fn undo_leaves_the_section_where_it_is() {
    let mut history = History::default();
    let mut scene = Scene::new_document();
    history.checkpoint(&scene);
    scene.units = Units::new(LengthUnit::Inch);
    let cut = SectionView::new(Vec3::ZERO, Vec3::Z);
    scene.section = cut;
    assert!(history.undo(&mut scene));
    assert_eq!((scene.units, scene.section), (MM, cut));
    scene.section = None;
    assert!(history.redo(&mut scene));
    assert_eq!(scene.units.length, LengthUnit::Inch);
    assert_eq!(scene.section, None);
}

#[test]
fn a_document_that_was_replaced_comes_back_with_its_own_section() {
    let mut history = History::default();
    let mut scene = Scene::new_document();
    let [first, second] = [Vec3::X, Vec3::Y].map(|normal| SectionView::new(Vec3::ZERO, normal));
    scene.section = first;
    history.checkpoint_document(&scene);
    scene = Scene::empty();
    scene.section = second;
    for _ in 0..2 {
        assert!(history.undo(&mut scene));
        assert_eq!((scene.units, scene.section), (MM, first));
        assert!(history.redo(&mut scene));
        assert_eq!((scene.units, scene.section), (Units::legacy(), second));
    }
}

fn key(field: FeatureField) -> FieldKey {
    FieldKey::new(field).unwrap()
}

fn formula(feature: &mut Feature, field: FeatureField, text: &str) {
    feature
        .expressions
        .insert(key(field), Expression::new(text, MM));
}

fn cylinder(radius: f32, height: f32) -> FeatureKind {
    FeatureKind::Primitive(PrimitiveFeature {
        shape: PrimitiveShape::Cylinder { radius, height },
        placement: Placement::default(),
        operation: FeatureOperation::Join,
    })
}

fn hole() -> FeatureKind {
    FeatureKind::Hole(HoleFeature {
        on: None,
        positions: HolePositions::Sketch {
            sketch: Sketch::new(SketchPlane::ground()),
            points: vec![Vec2::ZERO],
        },
        diameter: 0.004,
        style: HoleStyle::Counterbore {
            diameter: 0.008,
            depth: 0.004,
        },
        extent: HoleExtent::Through,
        flip: false,
    })
}

/// A document with sizes, two parts that use them and one that does not.
fn driven() -> (Scene, u64, u64, u64) {
    let mut scene = Scene::new_document();
    for (name, text) in [
        ("wall", "3"),
        ("bolt", "4"),
        ("lean", "30deg"),
        ("copies", "floor(bolt / wall) + 3"),
    ] {
        scene.parameters.add(name, text, MM).unwrap();
    }
    let mut pin = PartData::new(0, "Pin");
    pin.push_feature("Pin", cylinder(0.003, 0.02));
    pin.push_feature("Hole", hole());
    pin.push_feature(
        "Copies",
        FeatureKind::Pattern(PatternFeature {
            target: RepeatTarget::Features { ids: vec![2] },
            layout: PatternLayout::Linear {
                first: PatternAxis {
                    direction: Vec3::X,
                    spacing: 0.01,
                    count: 4,
                },
                second: None,
            },
            skipped: Vec::new(),
        }),
    );
    formula(&mut pin.features[0], FeatureField::Radius, "wall");
    formula(&mut pin.features[0], FeatureField::Rotation(2), "lean");
    formula(&mut pin.features[1], FeatureField::Diameter, "bolt");
    formula(&mut pin.features[1], FeatureField::HeadDiameter, "bolt * 2");
    formula(&mut pin.features[2], FeatureField::Count(0), "copies");
    // The spacing of a second direction this pattern does not have.
    formula(&mut pin.features[2], FeatureField::Spacing(1), "wall");
    let mut cap = PartData::new(0, "Cap");
    cap.push_feature("Cap", cylinder(0.006, 0.003));
    formula(&mut cap.features[0], FeatureField::Height, "wall");
    let mut loose = PartData::new(0, "Loose");
    loose.push_feature("Loose", cylinder(0.001, 0.001));
    let mut add = |name: &str, part| {
        let object = scene.add_part(name, part).unwrap();
        scene.object(object).unwrap().part_id().unwrap()
    };
    let ids = (add("Pin", pin), add("Cap", cap), add("Loose", loose));
    // The rotation starts at zero.
    let first = scene.evaluate_parameters();
    assert!(first.issues.is_empty(), "{:?}", first.issues);
    assert_eq!(first.parts, [ids.0]);
    (scene, ids.0, ids.1, ids.2)
}

fn number(scene: &Scene, part: u64, feature: usize, field: FeatureField) -> f32 {
    fields::value(&scene.part(part).unwrap().features[feature], field).unwrap()
}

fn set(scene: &mut Scene, name: &str, text: &str) {
    let id = scene.parameters.by_name(name).unwrap().id;
    scene.parameters.set_expression(id, text, MM).unwrap();
}

#[test]
fn one_parameter_changes_every_part_that_uses_it() {
    let (mut scene, pin, cap, loose) = driven();
    assert_eq!(scene.evaluate_parameters(), Default::default());
    let before = scene.clone();
    let stamp = |scene: &Scene, id| scene.part(id).unwrap().stamp;

    set(&mut scene, "wall", "2.4");
    let report = scene.evaluate_parameters();
    assert!(report.issues.is_empty() && report.sketches.is_empty());
    assert_eq!(report.parts, [pin, cap]);
    assert_eq!(number(&scene, pin, 0, FeatureField::Radius), 0.0024);
    assert_eq!(number(&scene, cap, 0, FeatureField::Height), 0.0024);
    for id in [pin, cap] {
        assert_ne!(stamp(&scene, id), stamp(&before, id));
        let part = scene.part(id).unwrap();
        assert_eq!(part.stamp, part.content_hash());
    }
    assert_eq!(stamp(&scene, loose), stamp(&before, loose));
    scene.validate().unwrap();

    // The number a formula leaves is the number typing it would leave, so
    // both give one stamp.
    let mut typed = before.part(cap).unwrap().clone();
    typed.edit_feature(1, |feature| {
        fields::set(feature, FeatureField::Height, 0.0024).unwrap();
        feature.expressions.clear();
    });
    assert_eq!(typed.stamp, stamp(&scene, cap));

    set(&mut scene, "wall", "3");
    scene.evaluate_parameters();
    assert_eq!(scene, before);
}

#[test]
fn values_that_limit_each_other_change_together() {
    let (mut scene, pin, ..) = driven();
    // The hole outgrows its old head, and then the head shrinks below the old
    // hole.
    for (text, bolt, copies) in [("10", 0.01_f32, 6.0), ("2", 0.002, 3.0)] {
        set(&mut scene, "bolt", text);
        let report = scene.evaluate_parameters();
        assert!(report.issues.is_empty(), "{:?}", report.issues);
        assert_eq!(report.parts, [pin]);
        assert_eq!(number(&scene, pin, 1, FeatureField::Diameter), bolt);
        assert_eq!(
            number(&scene, pin, 1, FeatureField::HeadDiameter),
            bolt * 2.0
        );
        assert_eq!(number(&scene, pin, 2, FeatureField::Count(0)), copies);
        scene.validate().unwrap();
    }
}

#[test]
fn formulas_that_fail_keep_the_model_and_say_why() {
    let (mut scene, pin, cap, _) = driven();
    let before = scene.clone();
    // As in a document whose parameter was deleted by hand.
    scene.parameters = Parameters::default();
    scene.parameters.add("wall", "-3", MM).unwrap();
    scene
        .parameters
        .add("copies", "2.5 * wall / wall", MM)
        .unwrap();
    let report = scene.evaluate_parameters();
    assert!(report.parts.is_empty());
    assert_eq!(scene.parts, before.parts);
    let at = |part, feature, field| FormulaSource::Feature {
        part,
        feature,
        field: key(field),
    };
    let found: Vec<(FormulaSource, &str)> = report
        .issues
        .iter()
        .map(|issue| (issue.source, issue.message.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (
                at(pin, 1, FeatureField::Radius),
                "Radius kept at 3 mm. Radius must be between 0.001 mm and 1000 km."
            ),
            (
                at(pin, 1, FeatureField::Rotation(2)),
                "Rotation Z uses lean, which no longer exists. Kept at 30°."
            ),
            (
                at(pin, 2, FeatureField::Diameter),
                "Diameter uses bolt, which no longer exists. Kept at 4 mm."
            ),
            (
                at(pin, 2, FeatureField::HeadDiameter),
                "Head diameter uses bolt, which no longer exists. Kept at 8 mm."
            ),
            (
                at(pin, 3, FeatureField::Count(0)),
                "Count kept at 4. Counts must be whole numbers between 1 and 1000."
            ),
            (
                at(cap, 1, FeatureField::Height),
                "Height kept at 3 mm. Height must be between 0.001 mm and 1000 km."
            ),
        ]
    );
}

#[test]
fn a_loop_among_parameters_is_reported_once_for_each() {
    let mut document = json(&driven().0.to_bytes().unwrap());
    document["scene"]["parameters"][0]["expression"]["text"] = "bolt".into();
    document["scene"]["parameters"][1]["expression"]["text"] = "wall".into();
    let mut scene = Scene::from_bytes(&serde_json::to_vec(&document).unwrap()).unwrap();
    let report = scene.evaluate_parameters();
    assert!(report.parts.is_empty());
    let ids: Vec<u64> = scene.parameters.iter().map(|p| p.id).collect();
    let found: Vec<(FormulaSource, &str)> = report
        .issues
        .iter()
        .map(|issue| (issue.source, issue.message.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (
                FormulaSource::Parameter { id: ids[0] },
                "wall uses bolt, and bolt uses wall. Change one of them."
            ),
            (
                FormulaSource::Parameter { id: ids[1] },
                "bolt uses wall, and wall uses bolt. Change one of them."
            ),
        ]
    );
}

#[test]
fn a_loop_through_every_dimension_of_a_full_sketch_is_quick_to_report() {
    let count = supersolid_core::MAX_SKETCH_DIMENSIONS;
    let mut sketch = Sketch::new(SketchPlane::ground());
    let line = SketchCurve::Line {
        start: Vec2::ZERO,
        end: Vec2::new(0.04, 0.0),
    };
    sketch.entities.push(line.into());
    sketch.adopt();
    let line = sketch.entities[0].id;
    for i in 0..count {
        let id = sketch.allocate_id();
        sketch.dimensions.push(SketchDimension {
            id,
            name: format!("d{i}"),
            kind: DimensionKind::Length { line },
            value: 0.04,
            expression: Some(Expression::new(&format!("d{}", (i + 1) % count), MM)),
            driven: false,
            label: Vec2::ZERO,
        });
    }
    let mut scene = Scene::new_document();
    scene.add_sketch("Ring", sketch).unwrap();
    let started = std::time::Instant::now();
    let report = scene.evaluate_parameters();
    let took = started.elapsed();
    assert_eq!(report.issues.len(), count);
    // Each message starts from the dimension it is about.
    assert_eq!(
        report.issues[count - 2].message,
        "d9998 kept at 40 mm. d9998 uses d9999, d9999 uses d0, d0 uses d1, \
         and so on back to d9998. Change one of them."
    );
    // It takes milliseconds. Searching and listing the whole loop again for
    // each dimension took most of a minute.
    assert!(took.as_secs() < 5, "{took:?}");
}

#[test]
fn a_number_put_in_place_of_a_formula_stays() {
    let (mut scene, pin, ..) = driven();
    scene.evaluate_parameters();
    let before = scene.clone();
    let radius = key(FeatureField::Radius);
    let part = scene.part_mut(pin).unwrap();
    part.edit_feature(1, |feature| {
        assert!(fields::set(feature, FeatureField::Radius, -1.0).is_err());
        assert!(
            feature.expressions.contains_key(&radius),
            "refused values change nothing"
        );
        fields::set(feature, FeatureField::Radius, 0.0042).unwrap();
        assert!(!feature.expressions.contains_key(&radius));
    });
    assert_eq!(
        scene.part(pin).unwrap().features[0].expressions.len(),
        before.part(pin).unwrap().features[0].expressions.len() - 1,
        "the other formulas stay"
    );
    let report = scene.evaluate_parameters();
    assert_eq!(report, Default::default());
    assert_eq!(number(&scene, pin, 0, FeatureField::Radius), 0.0042);
    // A parameter still drives what is left.
    set(&mut scene, "lean", "10deg");
    assert_eq!(scene.evaluate_parameters().parts, [pin]);
    assert_eq!(number(&scene, pin, 0, FeatureField::Radius), 0.0042);
}

#[test]
fn features_inside_combine_tools_follow_too() {
    let mut scene = Scene::new_document();
    scene.parameters.add("peg", "5", MM).unwrap();
    let mut peg = Feature::new(10, "Peg", cylinder(0.001, 0.02));
    formula(&mut peg, FeatureField::Radius, "peg / 2");
    let mut part = PartData::new(0, "Block");
    part.push_feature("Block", cylinder(0.01, 0.01));
    part.push_feature(
        "Cut",
        FeatureKind::Combine(supersolid_core::CombineFeature {
            operation: FeatureOperation::Cut,
            tools: vec![supersolid_core::ToolBody {
                name: "Peg".into(),
                transform: supersolid_core::Mat4::IDENTITY,
                features: vec![peg],
            }],
        }),
    );
    part.next_feature_id = 11;
    scene.add_part("Block", part).unwrap();
    let report = scene.evaluate_parameters();
    assert_eq!(report.parts.len(), 1);
    let peg = supersolid_core::all_features(&scene.parts[0].features)
        .find(|feature| feature.id == 10)
        .unwrap();
    assert_eq!(fields::value(peg, FeatureField::Radius), Some(0.0025));
    scene.validate().unwrap();
}

/// A 40 by 20 mm corner with both sides dimensioned.
fn corner() -> Sketch {
    let mut sketch = Sketch::new(SketchPlane::ground());
    for (start, end) in [
        (Vec2::ZERO, Vec2::new(0.04, 0.0)),
        (Vec2::new(0.04, 0.0), Vec2::new(0.04, 0.02)),
    ] {
        sketch
            .entities
            .push(SketchCurve::Line { start, end }.into());
    }
    sketch.adopt();
    assert!(matches!(
        sketch.constraints[0].kind,
        ConstraintKind::Coincident { .. }
    ));
    for (index, (name, value, text, driven)) in [
        ("width", 0.04, Some("size"), false),
        ("depth", 0.02, Some("width / 2"), false),
        ("across", 0.0447, Some("size * 9"), true),
        ("plain", 0.01, None, false),
    ]
    .into_iter()
    .enumerate()
    {
        let line = sketch.entities[index.min(1)].id;
        let id = sketch.allocate_id();
        sketch.dimensions.push(SketchDimension {
            id,
            name: name.into(),
            kind: match index {
                0 | 1 => DimensionKind::Length { line },
                _ => DimensionKind::Distance {
                    a: PointRef::Origin,
                    b: PointRef::End { id: line },
                },
            },
            value,
            expression: text.map(|text| Expression::new(text, MM)),
            driven,
            label: Vec2::ZERO,
        });
    }
    sketch.validate().unwrap();
    sketch
}

#[test]
fn sketch_dimensions_follow_and_name_the_sketches_to_solve() {
    let mut scene = Scene::new_document();
    scene.parameters.add("size", "40", MM).unwrap();
    // One dimension may use another, and its name wins over a parameter's.
    scene.parameters.add("width", "999", MM).unwrap();
    let drawing = scene.add_sketch("Corner", corner()).unwrap();
    let still = scene.add_sketch("Still", corner().scaled(1.0)).unwrap();
    if let ObjectData::Sketch { sketch } = &mut scene.object_mut(still).unwrap().data {
        sketch
            .dimensions
            .iter_mut()
            .for_each(|d| d.expression = None);
    }
    // A feature's copy follows its sketch object, never the parameter.
    let mut part = PartData::new(0, "Plate");
    let id = part.push_feature(
        "Extrude",
        FeatureKind::Extrude(ExtrudeFeature {
            sketch: corner(),
            profiles: Vec::new(),
            distance: 0.005,
            extent: ExtrudeExtent::OneSide,
            flip: false,
            operation: FeatureOperation::Join,
            on: None,
        }),
    );
    part.edit_feature(id, |feature| feature.source = Some(drawing));
    scene.add_part("Plate", part).unwrap();
    assert_eq!(scene.evaluate_parameters(), Default::default());

    let before = scene.clone();
    set(&mut scene, "size", "60");
    let report = scene.evaluate_parameters();
    assert_eq!(report.sketches, [drawing]);
    assert!(report.issues.is_empty() && report.parts.is_empty());
    let values = |scene: &Scene, object| -> Vec<f64> {
        scene
            .object_sketch(object)
            .unwrap()
            .dimensions
            .iter()
            .map(|dimension| dimension.value)
            .collect()
    };
    // The driven one measures the drawing, whatever formula it was left with.
    assert_eq!(values(&scene, drawing), [0.06, 0.03, 0.0447, 0.01]);
    assert_eq!(values(&scene, still), values(&before, still));
    assert_eq!(scene.parts, before.parts);
    scene.validate().unwrap();

    // Nothing can be zero long, and what uses it goes by the size it kept.
    set(&mut scene, "size", "0");
    let report = scene.evaluate_parameters();
    assert!(report.sketches.is_empty());
    assert_eq!(values(&scene, drawing), [0.06, 0.03, 0.0447, 0.01]);
    let sketch = scene.object_sketch(drawing).unwrap();
    assert_eq!(report.issues.len(), 1);
    assert_eq!(
        report.issues[0].source,
        FormulaSource::Dimension {
            object: drawing,
            dimension: sketch.dimensions[0].id
        }
    );
    assert_eq!(
        report.issues[0].message,
        "width kept at 60 mm. A size must be more than zero and stay on the drawing."
    );
}

#[test]
fn exact_normals_pack_into_four_bytes_and_match_the_corners() {
    let mut worst = 0.0_f32;
    for i in -40..=40 {
        for j in 0..160 {
            let (up, around) = (i as f32 / 40.0, j as f32 * 0.0393);
            let flat = (1.0 - up * up).max(0.0).sqrt();
            let normal = Vec3::new(flat * around.cos(), up, flat * around.sin());
            let back = decode_normal(encode_normal(normal));
            assert!((back.length() - 1.0).abs() < 1.0e-6);
            worst = worst.max(back.distance(normal));
        }
    }
    assert!(worst.to_degrees() < 0.005, "{}", worst.to_degrees());
    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        assert_eq!(decode_normal(encode_normal(axis)), axis);
        assert_eq!(decode_normal(encode_normal(-axis)), -axis);
    }
    // Whatever a file holds is a direction, and so is a normal that is not.
    for packed in [[i16::MIN; 2], [i16::MAX; 2], [0, i16::MIN], [0, 0]] {
        assert!((decode_normal(packed).length() - 1.0).abs() < 1.0e-6);
    }
    assert_eq!(decode_normal(encode_normal(Vec3::NAN)), Vec3::Z);

    let mut mesh = tessellation();
    let plain = serde_json::to_string(&mesh).unwrap();
    assert!(!plain.contains("corner_normals"));
    mesh.attributes.corner_normals = vec![encode_normal(Vec3::Y); 6];
    mesh.validate().unwrap();
    let text = serde_json::to_string(&mesh).unwrap();
    assert_eq!(serde_json::from_str::<Mesh>(&text).unwrap(), mesh);
    // Tools that change the faces leave them behind.
    let mut joined = mesh.clone();
    joined
        .append(&mesh, supersolid_core::Mat4::IDENTITY)
        .unwrap();
    assert!(joined.attributes.corner_normals.is_empty());
    joined.validate().unwrap();
    let mut pulled = mesh.clone();
    pulled.extrude_face(0, 0.1).unwrap();
    assert!(pulled.attributes.corner_normals.is_empty());
    mesh.attributes.corner_normals.pop();
    assert!(mesh.validate().is_err());
}
