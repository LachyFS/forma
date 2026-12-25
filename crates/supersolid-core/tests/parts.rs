//! CAD part data blocks: scene integration, file migration and validation.
use glam::{Vec2, Vec3};
use std::fs;
use supersolid_core::{
    ChamferFeature, DimensionKind, EdgeRef, EdgeShape, Expression, ExtrudeExtent, ExtrudeFeature,
    FaceSupport, FeatureIssue, FeatureKind, FeatureOperation, History, LengthUnit, Mesh,
    ObjectData, PartData, Placement, Primitive, PrimitiveFeature, PrimitiveShape, Projection,
    ProjectionSource, Scene, Sketch, SketchCurve, SketchDimension, SketchPlane, SketchPoint,
};

fn box_part() -> PartData {
    let mut part = PartData::new(0, "Bracket");
    part.push_feature(
        "Box",
        FeatureKind::Primitive(PrimitiveFeature {
            shape: PrimitiveShape::Box {
                size: Vec3::splat(2.0),
            },
            placement: Placement::default(),
            operation: FeatureOperation::Join,
        }),
    );
    part
}

fn grouped_quad() -> Mesh {
    // Tessellations carry no attributes; the faces are rebuilt below.
    let mut mesh = Mesh::primitive(Primitive::Plane);
    mesh.clear_attributes();
    mesh.faces = vec![vec![0, 1, 2], vec![0, 2, 3]];
    mesh.groups = vec![0, 0];
    mesh
}

#[test]
fn parts_render_only_after_a_current_tessellation_arrives() {
    let mut scene = Scene::empty();
    let id = scene.add_part("Bracket", box_part()).unwrap();
    scene.validate().unwrap();
    let object = scene.object(id).unwrap();
    assert_eq!(object.kind(), "part");
    assert!(
        object.mesh_id().is_none(),
        "no cache before the first regeneration"
    );
    assert!(scene.mesh_instance(id).is_none());
    let part = scene.object_part(id).unwrap();
    let (part_id, stamp) = (part.id, part.stamp);
    assert!(!part.is_evaluated());

    // A result for an older stamp is dropped.
    assert!(
        !scene
            .set_part_tessellation(part_id, stamp ^ 1, Some(grouped_quad()), Vec::new())
            .unwrap()
    );
    assert!(scene.object(id).unwrap().mesh_id().is_none());
    let issue = FeatureIssue {
        feature: 1,
        message: "test".into(),
        suggestion: String::new(),
        warning: false,
    };
    assert!(
        scene
            .set_part_tessellation(part_id, stamp, Some(grouped_quad()), vec![issue.clone()])
            .unwrap()
    );
    let instance = scene
        .mesh_instance(id)
        .expect("parts render through MeshInstance");
    assert_eq!(instance.mesh.groups, vec![0, 0]);
    assert!(scene.object_part(id).unwrap().is_evaluated());
    assert_eq!(scene.object_part(id).unwrap().issues(), &[issue]);
    // Polygon tools cannot reach a part's cached tessellation.
    assert!(scene.object_mesh_mut(id).is_none());
    assert!(scene.object_mesh(id).is_some());
    // A new result reuses the same mesh block.
    let mesh_id = scene.object(id).unwrap().mesh_id().unwrap();
    scene
        .set_part_tessellation(part_id, stamp, Some(grouped_quad()), Vec::new())
        .unwrap();
    assert_eq!(scene.object(id).unwrap().mesh_id(), Some(mesh_id));
    assert_eq!(scene.meshes.len(), 1);
    scene.validate().unwrap();
}

#[test]
fn duplicates_own_their_history_and_linked_duplicates_share_it() {
    let mut scene = Scene::empty();
    let id = scene.add_part("Bracket", box_part()).unwrap();
    let part_id = scene.object(id).unwrap().part_id().unwrap();
    let stamp = scene.part(part_id).unwrap().stamp;
    scene
        .set_part_tessellation(part_id, stamp, Some(grouped_quad()), Vec::new())
        .unwrap();
    let copy = scene.duplicate(id).unwrap();
    let linked = scene.duplicate_linked(id).unwrap();
    scene.validate().unwrap();
    let copy_part = scene.object(copy).unwrap().part_id().unwrap();
    assert_ne!(copy_part, part_id);
    assert_ne!(
        scene.object(copy).unwrap().mesh_id(),
        scene.object(id).unwrap().mesh_id()
    );
    assert_ne!(
        scene.object(copy).unwrap().data.material_ids(),
        scene.object(id).unwrap().data.material_ids()
    );
    assert_eq!(scene.object(linked).unwrap().part_id(), Some(part_id));
    assert_eq!(scene.part_users(part_id), 2);
    // Regeneration updates every object of the part.
    let mut mesh = grouped_quad();
    mesh.positions[0].y = 0.5;
    scene
        .set_part_tessellation(part_id, stamp, Some(mesh), Vec::new())
        .unwrap();
    assert_eq!(scene.object_mesh(linked).unwrap().positions[0].y, 0.5);
    assert_eq!(scene.object_mesh(copy).unwrap().positions[0].y, 0.0);
    scene.remove(copy);
    scene.purge_orphans();
    assert!(scene.part(copy_part).is_none());
    scene.validate().unwrap();
}

#[test]
fn parts_round_trip_and_stale_stamps_are_recomputed_on_load() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("part.supersolid");
    let mut scene = Scene::default();
    let id = scene.add_part("Bracket", box_part()).unwrap();
    let part_id = scene.object(id).unwrap().part_id().unwrap();
    let stamp = scene.part(part_id).unwrap().stamp;
    scene
        .set_part_tessellation(part_id, stamp, Some(grouped_quad()), Vec::new())
        .unwrap();
    scene.save(&path).unwrap();
    let loaded = Scene::load(&path).unwrap();
    assert_eq!(loaded, scene);
    assert!(loaded.part(part_id).unwrap().is_evaluated());

    // Editing the history in the file without restamping must not reuse the cache.
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["version"], 5);
    let size = &mut json["scene"]["parts"][0]["features"][0]["kind"]["shape"]["size"];
    *size = serde_json::json!([3.0, 3.0, 3.0]);
    fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let edited = Scene::load(&path).unwrap();
    assert!(!edited.part(part_id).unwrap().is_evaluated());
}

#[test]
fn version_three_scenes_migrate_without_parts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.supersolid");
    let scene = Scene::default();
    scene.save(&path).unwrap();
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    json["version"] = 3.into();
    json["scene"].as_object_mut().unwrap().remove("parts");
    fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let loaded = Scene::load(&path).unwrap();
    assert!(loaded.parts.is_empty());
    assert_eq!(loaded.objects, scene.objects);
    // A future version is refused with a clear message.
    json["version"] = 6.into();
    fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let error = Scene::load(&path).unwrap_err().to_string();
    assert!(error.contains("newer Supersolid"), "{error}");
}

#[test]
fn validation_rejects_dangling_part_references_and_bad_features() {
    let mut scene = Scene::empty();
    let id = scene.add_part("Bracket", box_part()).unwrap();
    let mut missing = scene.clone();
    missing.parts.clear();
    assert!(missing.validate().is_err());
    let mut bad_mesh = scene.clone();
    if let ObjectData::Part { mesh, .. } = &mut bad_mesh.object_mut(id).unwrap().data {
        *mesh = Some(999_999);
    }
    assert!(bad_mesh.validate().is_err());
    let mut bad_feature = scene.clone();
    bad_feature.parts[0].features[0].kind = FeatureKind::Primitive(PrimitiveFeature {
        shape: PrimitiveShape::Sphere { radius: -1.0 },
        placement: Placement::default(),
        operation: FeatureOperation::Join,
    });
    assert!(bad_feature.validate().is_err());
    // Mismatched face groups make a mesh invalid.
    let mut mesh = grouped_quad();
    mesh.groups.push(3);
    assert!(mesh.validate().is_err());
}

#[test]
fn transform_baking_refuses_parts_and_undo_restores_them() {
    let mut scene = Scene::empty();
    let id = scene.add_part("Bracket", box_part()).unwrap();
    let part_id = scene.object(id).unwrap().part_id().unwrap();
    let stamp = scene.part(part_id).unwrap().stamp;
    scene
        .set_part_tessellation(part_id, stamp, Some(grouped_quad()), Vec::new())
        .unwrap();
    scene.object_mut(id).unwrap().transform.scale = Vec3::splat(2.0);
    let ids = [id].into_iter().collect();
    let error = scene
        .apply_object_transforms(&ids, supersolid_core::ApplyTransform::Scale)
        .unwrap_err();
    assert!(error.to_string().contains("CAD part"), "{error}");
    let mut history = History::default();
    history.checkpoint(&scene);
    scene
        .part_mut(part_id)
        .unwrap()
        .edit_feature(1, |feature| feature.suppressed = true);
    assert!(!scene.part(part_id).unwrap().is_evaluated());
    assert!(history.undo(&mut scene));
    assert!(scene.part(part_id).unwrap().is_evaluated());
}

#[test]
fn display_edges_hide_edges_inside_groups() {
    let mesh = grouped_quad();
    let edges = mesh.display_edges();
    assert_eq!(edges.len(), 4, "the shared diagonal is interior: {edges:?}");
    assert!(!edges.contains(&[0, 2]));
    let mut split = mesh.clone();
    split.groups = vec![0, 1];
    assert_eq!(split.display_edges().len(), 5);
    let mut plain = mesh;
    plain.groups.clear();
    assert_eq!(plain.display_edges(), plain.edges());
}

#[test]
fn failed_regenerations_keep_the_cache_and_are_retried_after_reload() {
    // Review case: a failed regeneration was saved as "evaluated" over the
    // old mesh, so it was never retried and exports disagreed with it.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("failed.supersolid");
    let mut scene = Scene::empty();
    let id = scene.add_part("Bracket", box_part()).unwrap();
    let part_id = scene.object(id).unwrap().part_id().unwrap();
    let stamp = scene.part(part_id).unwrap().stamp;
    scene
        .set_part_tessellation(part_id, stamp, Some(grouped_quad()), Vec::new())
        .unwrap();
    // An edit, then a regeneration that produced nothing.
    scene
        .part_mut(part_id)
        .unwrap()
        .edit_feature(1, |feature| feature.suppressed = true);
    let edited = scene.part(part_id).unwrap().stamp;
    assert!(scene.part(part_id).unwrap().is_pending());
    let issue = FeatureIssue {
        feature: 0,
        message: "worker crashed".into(),
        suggestion: String::new(),
        warning: false,
    };
    assert!(
        !scene.mark_part_failed(part_id, stamp, vec![issue.clone()]),
        "stale stamp"
    );
    assert!(scene.mark_part_failed(part_id, edited, vec![issue.clone()]));
    let part = scene.part(part_id).unwrap();
    assert!(part.regeneration_failed() && !part.is_pending() && !part.is_evaluated());
    assert_eq!(part.issues(), &[issue]);
    assert_eq!(
        part.evaluated.as_ref().unwrap().stamp,
        stamp,
        "older evaluation kept"
    );
    assert_eq!(
        scene.object_mesh(id).unwrap().groups,
        vec![0, 0],
        "cache kept"
    );
    // The failure is not saved: reopening retries the regeneration.
    scene.save(&path).unwrap();
    let loaded = Scene::load(&path).unwrap();
    let part = loaded.part(part_id).unwrap();
    assert!(part.is_pending() && !part.regeneration_failed());
    // A later success clears it.
    assert!(
        scene
            .set_part_tessellation(part_id, edited, None, Vec::new())
            .unwrap()
    );
    assert!(scene.part(part_id).unwrap().failed.is_none());
}

#[test]
fn part_caches_cannot_be_shared_with_editable_meshes_or_other_parts() {
    let mut scene = Scene::empty();
    let id = scene.add_part("Bracket", box_part()).unwrap();
    let part_id = scene.object(id).unwrap().part_id().unwrap();
    let stamp = scene.part(part_id).unwrap().stamp;
    scene
        .set_part_tessellation(part_id, stamp, Some(grouped_quad()), Vec::new())
        .unwrap();
    let cache = scene.object(id).unwrap().mesh_id().unwrap();
    scene.validate().unwrap();
    // A hand-crafted file pointing an editable mesh object at the cache.
    let mesh_object = scene.add(Primitive::Cube);
    let mut shared = scene.clone();
    if let ObjectData::Mesh { mesh, .. } = &mut shared.object_mut(mesh_object).unwrap().data {
        *mesh = cache;
    }
    let error = shared.validate().unwrap_err().to_string();
    assert!(error.contains("cached tessellation"), "{error}");
    // Or a second part pointing at it.
    let other = scene.add_part("Other", box_part()).unwrap();
    if let ObjectData::Part { mesh, .. } = &mut scene.object_mut(other).unwrap().data {
        *mesh = Some(cache);
    }
    assert!(scene.validate().is_err());
}

/// Parts saved by the last build before sketches gained ids and constraints
/// (commit 137cc06), with the content stamp that build gave each one. Together
/// they cover every feature kind and every sketch curve, region picks, both
/// flip states, suppression, nesting and rollback.
///
/// These numbers must never change. A part whose stamp moves regenerates when
/// its file is opened, and every kernel cache key moves with it.
const GOLDEN_PARTS: &[(&str, u64, &str)] = &[
    (
        "primitives",
        0xca01_ebd9_7c8b_ba62,
        r#"{"id":3,"name":"Primitives","features":[{"id":1,"name":"Box","kind":{"type":"primitive","shape":{"kind":"box","size":[0.04,0.005,0.03]},"placement":{"origin":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]},"operation":"join"}},{"id":2,"name":"Cylinder","kind":{"type":"primitive","shape":{"kind":"cylinder","radius":0.01,"height":0.02},"placement":{"origin":[0.01,-0.02,0.003],"rotation":[0.0,0.7853982,0.1]},"operation":"cut"}},{"id":3,"name":"Sphere","kind":{"type":"primitive","shape":{"kind":"sphere","radius":0.0125},"placement":{"origin":[0.01,-0.02,0.003],"rotation":[0.0,0.7853982,0.1]},"operation":"intersect"}},{"id":4,"name":"Cone","kind":{"type":"primitive","shape":{"kind":"cone","bottom_radius":0.01,"top_radius":0.0,"height":0.02},"placement":{"origin":[0.01,-0.02,0.003],"rotation":[0.0,0.7853982,0.1]},"operation":"new_body"}},{"id":5,"name":"Torus","kind":{"type":"primitive","shape":{"kind":"torus","major_radius":0.02,"minor_radius":0.003},"placement":{"origin":[0.01,-0.02,0.003],"rotation":[0.0,0.7853982,0.1]},"operation":"join"}}],"quality":"medium","next_feature_id":6,"stamp":14556174789968116322}"#,
    ),
    (
        "extrudes",
        0xabec_fd22_ee2c_6736,
        r#"{"id":4,"name":"Extrudes","features":[{"id":1,"name":"Plain","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[1.0,0.0,0.0],"y_axis":[0.0,0.0,-1.0]},"entities":[{"curve":{"type":"line","start":[0.0,0.0],"end":[0.04,0.0]},"construction":false},{"curve":{"type":"arc","center":[0.04,0.0125],"radius":0.0125,"start_angle":-1.5707964,"sweep":3.1415925},"construction":false},{"curve":{"type":"line","start":[0.04,0.025],"end":[0.0,0.025]},"construction":false},{"curve":{"type":"line","start":[0.0,0.025],"end":[0.0,0.0]},"construction":false},{"curve":{"type":"circle","center":[0.015,0.0125],"radius":0.004},"construction":false},{"curve":{"type":"line","start":[-0.05,0.01],"end":[0.07,0.01]},"construction":true}]},"distance":0.005,"extent":{"mode":"one_side"},"operation":"join"}},{"id":2,"name":"Picked","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[1.0,0.0,0.0],"y_axis":[0.0,1.0,0.0]},"entities":[{"curve":{"type":"line","start":[0.0,0.0],"end":[0.04,0.0]},"construction":false},{"curve":{"type":"arc","center":[0.04,0.0125],"radius":0.0125,"start_angle":-1.5707964,"sweep":3.1415925},"construction":false},{"curve":{"type":"line","start":[0.04,0.025],"end":[0.0,0.025]},"construction":false},{"curve":{"type":"line","start":[0.0,0.025],"end":[0.0,0.0]},"construction":false},{"curve":{"type":"circle","center":[0.015,0.0125],"radius":0.004},"construction":false},{"curve":{"type":"line","start":[-0.05,0.01],"end":[0.07,0.01]},"construction":true}]},"profiles":[[0.03,0.01],[0.015,0.0125]],"distance":-0.0123,"extent":{"mode":"two_sides","back_distance":0.002},"flip":true,"operation":"cut"}},{"id":3,"name":"Both ways","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,0.125],"x_axis":[0.0,0.0,-1.0],"y_axis":[0.0,1.0,0.0]},"entities":[{"curve":{"type":"line","start":[0.0,0.0],"end":[0.04,0.0]},"construction":false},{"curve":{"type":"arc","center":[0.04,0.0125],"radius":0.0125,"start_angle":-1.5707964,"sweep":3.1415925},"construction":false},{"curve":{"type":"line","start":[0.04,0.025],"end":[0.0,0.025]},"construction":false},{"curve":{"type":"line","start":[0.0,0.025],"end":[0.0,0.0]},"construction":false},{"curve":{"type":"circle","center":[0.015,0.0125],"radius":0.004},"construction":false},{"curve":{"type":"line","start":[-0.05,0.01],"end":[0.07,0.01]},"construction":true}]},"profiles":[[0.03,0.01]],"distance":0.02,"extent":{"mode":"symmetric"},"operation":"intersect"}},{"id":4,"name":"Empty sketch","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[1.0,0.0,0.0],"y_axis":[0.0,0.0,-1.0]},"entities":[]},"distance":0.001,"extent":{"mode":"one_side"},"operation":"new_body"}}],"quality":"medium","next_feature_id":5,"stamp":12388555001455994678}"#,
    ),
    (
        "revolves",
        0x81b1_7ed7_c64b_c472,
        r#"{"id":5,"name":"Revolves","features":[{"id":1,"name":"Turn","kind":{"type":"revolve","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[1.0,0.0,0.0],"y_axis":[0.0,1.0,0.0]},"entities":[{"curve":{"type":"line","start":[0.0,0.0],"end":[0.04,0.0]},"construction":false},{"curve":{"type":"arc","center":[0.04,0.0125],"radius":0.0125,"start_angle":-1.5707964,"sweep":3.1415925},"construction":false},{"curve":{"type":"line","start":[0.04,0.025],"end":[0.0,0.025]},"construction":false},{"curve":{"type":"line","start":[0.0,0.025],"end":[0.0,0.0]},"construction":false},{"curve":{"type":"circle","center":[0.015,0.0125],"radius":0.004},"construction":false},{"curve":{"type":"line","start":[-0.05,0.01],"end":[0.07,0.01]},"construction":true}]},"axis_origin":[-0.01,0.0],"axis_direction":[0.0,1.0],"angle":6.2831855,"operation":"join"}},{"id":2,"name":"Part turn","kind":{"type":"revolve","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[0.0,0.0,-1.0],"y_axis":[0.0,1.0,0.0]},"entities":[{"curve":{"type":"line","start":[0.0,0.0],"end":[0.04,0.0]},"construction":false},{"curve":{"type":"arc","center":[0.04,0.0125],"radius":0.0125,"start_angle":-1.5707964,"sweep":3.1415925},"construction":false},{"curve":{"type":"line","start":[0.04,0.025],"end":[0.0,0.025]},"construction":false},{"curve":{"type":"line","start":[0.0,0.025],"end":[0.0,0.0]},"construction":false},{"curve":{"type":"circle","center":[0.015,0.0125],"radius":0.004},"construction":false},{"curve":{"type":"line","start":[-0.05,0.01],"end":[0.07,0.01]},"construction":true}]},"profiles":[[0.03,0.01]],"axis_origin":[0.0,0.0],"axis_direction":[0.6,0.8],"angle":-1.2,"operation":"cut"}}],"quality":"medium","next_feature_id":3,"stamp":9345390166980412530}"#,
    ),
    (
        "push/pull and chamfer",
        0x5588_5aca_b31b_aeda,
        r#"{"id":6,"name":"Edits","features":[{"id":1,"name":"Box","kind":{"type":"primitive","shape":{"kind":"box","size":[0.04,0.005,0.03]},"placement":{"origin":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]},"operation":"join"}},{"id":2,"name":"Push/pull","kind":{"type":"push_pull","face":{"point":[0.001,0.0025,0.002],"normal":[0.0,1.0,0.0]},"distance":0.0015}},{"id":3,"name":"Chamfer","kind":{"type":"chamfer","edges":[{"start":[-0.02,0.004,0.015],"end":[0.02,0.004,0.015]},{"start":[0.02,-0.0025,0.015],"end":[0.02,0.004,0.015]}],"distance":0.001}}],"quality":"medium","next_feature_id":4,"stamp":6163275916691353306}"#,
    ),
    (
        "mesh and STEP bodies",
        0x2ad0_1027_27c9_5d89,
        r#"{"id":7,"name":"Bodies","features":[{"id":1,"name":"Mesh","kind":{"type":"base_body","body":{"format":"mesh","mesh":{"positions":[[0.0,0.0,0.0],[0.01,0.0,0.0],[0.0,0.01,0.0],[0.0,0.0,0.01]],"faces":[[0,2,1],[0,1,3],[1,2,3],[0,3,2]],"groups":[0,1,2,3]}},"operation":"join"}},{"id":2,"name":"STEP","kind":{"type":"base_body","body":{"format":"step","text":"ISO-10303-21;\nEND-ISO-10303-21;\n"},"operation":"new_body"}}],"quality":"medium","next_feature_id":3,"stamp":3084983505106066825}"#,
    ),
    (
        "nested combine",
        0xc007_28d3_dca3_765e,
        r#"{"id":8,"name":"Nested","features":[{"id":1,"name":"Box","kind":{"type":"primitive","shape":{"kind":"box","size":[0.04,0.005,0.03]},"placement":{"origin":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]},"operation":"join"}},{"id":10,"name":"Cut tools","kind":{"type":"combine","operation":"cut","tools":[{"name":"Knob","transform":[1.0,0.0,0.0,0.0,-0.0,2.0,0.0,0.0,0.0,-0.0,0.5,0.0,0.01,0.0,-0.02,1.0],"features":[{"id":11,"name":"Drawn","source":41,"kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[1.0,0.0,0.0],"y_axis":[0.0,0.0,-1.0]},"entities":[{"curve":{"type":"line","start":[0.0,0.0],"end":[0.04,0.0]},"construction":false},{"curve":{"type":"arc","center":[0.04,0.0125],"radius":0.0125,"start_angle":-1.5707964,"sweep":3.1415925},"construction":false},{"curve":{"type":"line","start":[0.04,0.025],"end":[0.0,0.025]},"construction":false},{"curve":{"type":"line","start":[0.0,0.025],"end":[0.0,0.0]},"construction":false},{"curve":{"type":"circle","center":[0.015,0.0125],"radius":0.004},"construction":false},{"curve":{"type":"line","start":[-0.05,0.01],"end":[0.07,0.01]},"construction":true}]},"profiles":[[0.03,0.01]],"distance":0.004,"extent":{"mode":"one_side"},"flip":true,"operation":"join"}},{"id":12,"name":"Hidden","suppressed":true,"kind":{"type":"primitive","shape":{"kind":"box","size":[0.04,0.005,0.03]},"placement":{"origin":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]},"operation":"join"}},{"id":13,"name":"Join pin","kind":{"type":"combine","operation":"join","tools":[{"name":"Pin","transform":[1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.01,0.0,1.0],"features":[{"id":20,"name":"Pin","kind":{"type":"primitive","shape":{"kind":"cylinder","radius":0.002,"height":0.03},"placement":{"origin":[0.01,-0.02,0.003],"rotation":[0.0,0.7853982,0.1]},"operation":"join"}}]}]}}]},{"name":"Peg","transform":[1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0],"features":[{"id":30,"name":"Peg","kind":{"type":"primitive","shape":{"kind":"box","size":[0.04,0.005,0.03]},"placement":{"origin":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]},"operation":"join"}}]}]}},{"id":31,"name":"After","kind":{"type":"primitive","shape":{"kind":"box","size":[0.04,0.005,0.03]},"placement":{"origin":[0.0,0.0,0.0],"rotation":[0.0,0.0,0.0]},"operation":"join"}}],"rollback":2,"quality":"fine","next_feature_id":40,"stamp":13837073270524048990}"#,
    ),
    (
        "studio bracket",
        0x0ac0_9d5e_e9e1_9a0f,
        r#"{"id":0,"name":"Bracket","features":[{"id":1,"name":"Profile","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[0.0,0.0,-1.0],"y_axis":[0.0,1.0,0.0]},"entities":[{"curve":{"type":"line","start":[-0.75,0.0],"end":[0.75,0.0]},"construction":false},{"curve":{"type":"line","start":[0.75,0.0],"end":[0.75,1.15]},"construction":false},{"curve":{"type":"line","start":[0.75,1.15],"end":[0.53,1.15]},"construction":false},{"curve":{"type":"line","start":[0.53,1.15],"end":[0.53,0.22]},"construction":false},{"curve":{"type":"line","start":[0.53,0.22],"end":[-0.75,0.22]},"construction":false},{"curve":{"type":"line","start":[-0.75,0.22],"end":[-0.75,0.0]},"construction":false}]},"distance":1.9,"extent":{"mode":"symmetric"},"operation":"join"}},{"id":2,"name":"Gusset","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,0.0],"x_axis":[0.0,0.0,-1.0],"y_axis":[0.0,1.0,0.0]},"entities":[{"curve":{"type":"line","start":[0.6,0.15],"end":[0.6,0.8]},"construction":false},{"curve":{"type":"line","start":[0.6,0.8],"end":[-0.05,0.15]},"construction":false},{"curve":{"type":"line","start":[-0.05,0.15],"end":[0.6,0.15]},"construction":false}]},"distance":0.16,"extent":{"mode":"symmetric"},"operation":"join"}},{"id":3,"name":"Base holes","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.22,0.0],"x_axis":[1.0,0.0,0.0],"y_axis":[0.0,0.0,-1.0]},"entities":[{"curve":{"type":"circle","center":[-0.58,-0.3],"radius":0.11},"construction":false},{"curve":{"type":"circle","center":[0.58,-0.3],"radius":0.11},"construction":false}]},"distance":0.5,"extent":{"mode":"one_side"},"flip":true,"operation":"cut"}},{"id":4,"name":"Upright holes","kind":{"type":"extrude","sketch":{"plane":{"origin":[0.0,0.0,-0.53],"x_axis":[1.0,0.0,0.0],"y_axis":[0.0,1.0,0.0]},"entities":[{"curve":{"type":"circle","center":[-0.58,0.74],"radius":0.11},"construction":false},{"curve":{"type":"circle","center":[0.58,0.74],"radius":0.11},"construction":false}]},"distance":0.3,"extent":{"mode":"one_side"},"flip":true,"operation":"cut"}},{"id":5,"name":"Chamfer","kind":{"type":"chamfer","edges":[{"start":[-0.95,0.0,0.75],"end":[-0.95,0.22,0.75]},{"start":[-0.95,1.15,-0.75],"end":[-0.95,1.15,-0.53]},{"start":[0.95,0.0,0.75],"end":[0.95,0.22,0.75]},{"start":[0.95,1.15,-0.75],"end":[0.95,1.15,-0.53]}],"distance":0.14}}],"quality":"medium","next_feature_id":6,"stamp":774792166884088335}"#,
    ),
];

#[test]
fn golden_parts_keep_their_stamps_and_their_saved_text() {
    for &(name, stamp, saved) in GOLDEN_PARTS {
        let part: PartData = serde_json::from_str(saved).unwrap();
        part.validate().unwrap();
        assert_eq!(part.stamp, stamp, "{name}: the recorded text and stamp");
        assert_eq!(part.content_hash(), stamp, "{name}: the content stamp");
        assert_eq!(
            serde_json::to_string(&part).unwrap(),
            saved,
            "{name}: saving an untouched part must write the same text"
        );
    }
}

/// What a sketch knows beyond its curves explains the drawing and never moves
/// a stamp, so naming a curve, constraining it or dragging a label does not
/// rebuild the part. Moving, adding or guiding with a curve does.
#[test]
fn only_a_sketchs_plane_and_curves_reach_the_stamp() {
    let (_, stamp, saved) = GOLDEN_PARTS
        .iter()
        .find(|(name, ..)| *name == "nested combine")
        .unwrap();
    let golden: PartData = serde_json::from_str(saved).unwrap();
    let edited = |edit: &dyn Fn(&mut Sketch)| {
        let mut part = golden.clone();
        let FeatureKind::Combine(combine) = &mut part.features[1].kind else {
            unreachable!()
        };
        let FeatureKind::Extrude(extrude) = &mut combine.tools[0].features[0].kind else {
            unreachable!()
        };
        edit(&mut extrude.sketch);
        part.validate().unwrap();
        part.content_hash()
    };
    let annotated = |sketch: &mut Sketch| {
        assert!(sketch.adopt());
        assert!(!sketch.constraints.is_empty());
        let id = sketch.allocate_id();
        sketch.dimensions.push(SketchDimension {
            id,
            name: "width".into(),
            kind: DimensionKind::Length {
                line: sketch.entities[0].id,
            },
            value: 0.04,
            expression: Some(Expression {
                text: "wall * 2".into(),
                unit: LengthUnit::Millimetre,
            }),
            driven: false,
            label: Vec2::new(0.0, -0.01),
        });
        let id = sketch.allocate_id();
        sketch.points.push(SketchPoint {
            id,
            at: Vec2::new(0.01, 0.01),
        });
        sketch.projections.push(Projection {
            entity: sketch.entities[0].id,
            source: ProjectionSource {
                object: 3,
                edge: EdgeRef::line(Vec3::ZERO, Vec3::X),
            },
        });
        sketch.support = Some(FaceSupport {
            object: 3,
            point: Vec3::ZERO,
            normal: Vec3::Y,
        });
    };
    assert_eq!(edited(&annotated), *stamp);
    assert_eq!(
        edited(&|sketch| {
            annotated(sketch);
            sketch.dimensions[0].label = Vec2::new(0.5, 0.5);
        }),
        *stamp
    );
    let nudge = |sketch: &mut Sketch| sketch.plane.origin.y += 0.001;
    let guide = |sketch: &mut Sketch| sketch.entities[4].construction = true;
    let grow = |sketch: &mut Sketch| {
        let hole = sketch.entities[4].curve.scaled(1.01);
        sketch.entities[4].curve = hole;
    };
    let stamps = [edited(&nudge), edited(&guide), edited(&grow)];
    for (index, moved) in stamps.iter().enumerate() {
        assert_ne!(moved, stamp);
        assert!(!stamps[..index].contains(moved));
    }
}

#[test]
fn straight_edges_save_as_before_and_curved_ones_round_trip() {
    let straight = EdgeRef::line(Vec3::ZERO, Vec3::X);
    assert_eq!(
        serde_json::to_string(&straight).unwrap(),
        r#"{"start":[0.0,0.0,0.0],"end":[1.0,0.0,0.0]}"#
    );
    let curved = |shape| EdgeRef { shape, ..straight };
    let mid = Vec3::new(0.5, 0.5, 0.0);
    let rim = EdgeRef {
        start: Vec3::X,
        end: Vec3::X,
        shape: EdgeShape::Circle {
            center: Vec3::ZERO,
            axis: Vec3::Z,
            radius: 1.0,
        },
    };
    let chamfered = |edge: EdgeRef| {
        let mut part = box_part();
        part.push_feature(
            "Chamfer",
            FeatureKind::Chamfer(ChamferFeature {
                edges: vec![edge],
                distance: 0.1,
                second_distance: None,
                tangent_chain: false,
            }),
        );
        part
    };
    let mut stamps = vec![chamfered(straight).content_hash()];
    for edge in [
        curved(EdgeShape::Arc { mid }),
        curved(EdgeShape::Curve { mid }),
        rim,
    ] {
        let text = serde_json::to_string(&edge).unwrap();
        assert_eq!(serde_json::from_str::<EdgeRef>(&text).unwrap(), edge);
        let part = chamfered(edge);
        part.validate().unwrap();
        assert!(!stamps.contains(&part.content_hash()));
        stamps.push(part.content_hash());
    }
    for bad in [
        EdgeRef::line(Vec3::X, Vec3::X),
        curved(EdgeShape::Arc { mid: Vec3::ZERO }),
        curved(EdgeShape::Curve { mid: Vec3::NAN }),
        EdgeRef {
            shape: EdgeShape::Circle {
                center: Vec3::ZERO,
                axis: Vec3::Z,
                radius: 0.0,
            },
            ..rim
        },
        EdgeRef {
            shape: EdgeShape::Circle {
                center: Vec3::ZERO,
                axis: Vec3::splat(1.0),
                radius: 1.0,
            },
            ..rim
        },
    ] {
        assert!(chamfered(bad).validate().is_err(), "{bad:?}");
    }
}

#[test]
fn dangling_sketch_references_cost_a_constraint_and_not_the_file() {
    let mut sketch = Sketch::new(SketchPlane::ground());
    for (start, end) in [(Vec2::ZERO, Vec2::X), (Vec2::X, Vec2::ONE)] {
        sketch
            .entities
            .push(SketchCurve::Line { start, end }.into());
    }
    sketch.adopt();
    assert_eq!(sketch.constraints.len(), 1);
    let mut scene = Scene::default();
    scene.add_sketch("Plate", sketch.clone()).unwrap();
    let mut part = PartData::new(0, "Lid");
    part.push_feature(
        "Extrude",
        FeatureKind::Extrude(ExtrudeFeature {
            sketch,
            profiles: Vec::new(),
            distance: 0.1,
            extent: ExtrudeExtent::OneSide,
            flip: false,
            operation: FeatureOperation::Join,
            on: None,
        }),
    );
    scene.add_part("Lid", part).unwrap();
    let bytes = scene.to_bytes().unwrap();
    let (loaded, notes) = Scene::from_bytes_with_notes(&bytes).unwrap();
    assert_eq!(loaded, scene);
    assert!(notes.is_empty());

    // Point both corners at a curve that is not there.
    let text = String::from_utf8(bytes).unwrap();
    let broken = text.replace(r#""type": "start""#, r#""type": "center""#);
    assert_ne!(broken, text);
    let (repaired, notes) = Scene::from_bytes_with_notes(broken.as_bytes()).unwrap();
    assert_eq!(
        notes,
        [
            "Plate: removed 1 sketch constraint or dimension that referred to missing curves",
            "Lid: removed 1 sketch constraint or dimension that referred to missing curves",
        ]
    );
    repaired.validate().unwrap();
    assert_eq!(repaired.parts[0].stamp, scene.parts[0].stamp);
}

#[test]
fn the_studio_bracket_keeps_its_golden_stamp() {
    // Built through the constructors rather than read back, so a constructor
    // that fills a new field with something other than its default shows up.
    let (_, stamp, saved) = GOLDEN_PARTS
        .iter()
        .find(|(name, ..)| *name == "studio bracket")
        .unwrap();
    let bracket = supersolid_core::studio::bracket();
    assert_eq!(bracket.content_hash(), *stamp);
    assert_eq!(serde_json::to_string(&bracket).unwrap(), *saved);
}
