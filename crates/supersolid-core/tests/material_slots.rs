//! Per-face material slots: face indices survive every edit tool and
//! modifier, slot edits renumber faces, joins merge slots, and old files
//! load with one slot.
use std::collections::BTreeSet;
use supersolid_core::modifiers::*;
use supersolid_core::*;

/// The top (+Y) face of a cube in slot 1, every other face in slot 0.
fn two_slot_cube() -> Mesh {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    let top = top_faces(&mesh);
    assert_eq!(top.len(), 1);
    mesh.assign_material(top, 1).unwrap();
    mesh
}

fn top_faces(mesh: &Mesh) -> Vec<usize> {
    (0..mesh.faces.len())
        .filter(|&f| mesh.face_normal(f).y > 0.99)
        .collect()
}

fn centroid(mesh: &Mesh, face: usize) -> Vec3 {
    let vertices = &mesh.faces[face];
    vertices
        .iter()
        .map(|&v| mesh.positions[v as usize])
        .sum::<Vec3>()
        / vertices.len() as f32
}

/// Every face whose centre lies in the cube's top pyramid (y dominant and
/// positive) is in slot 1, every other face in slot 0: true for any tool
/// that only splits or offsets faces within their own region.
fn assert_top_region_is_slot_one(mesh: &Mesh) {
    mesh.validate().unwrap();
    assert_eq!(
        mesh.attributes.material_indices.len(),
        mesh.faces.len(),
        "indices must stay aligned with faces"
    );
    for face in 0..mesh.faces.len() {
        let c = centroid(mesh, face);
        let top = c.y > c.x.abs() + 1.0e-4 && c.y > c.z.abs() + 1.0e-4;
        assert_eq!(
            mesh.face_material(face),
            u32::from(top),
            "face {face} at {c:?} has the wrong slot"
        );
    }
}

fn slot_counts(mesh: &Mesh) -> [usize; 3] {
    let mut counts = [0; 3];
    for face in 0..mesh.faces.len() {
        counts[mesh.face_material(face) as usize] += 1;
    }
    counts
}

// ---------------------------------------------------------------- data

#[test]
fn assign_select_and_compact_material_indices() {
    let mut mesh = Mesh::primitive(Primitive::Cube);
    assert!(!mesh.has_material_indices());
    assert_eq!(mesh.assign_material([0, 1], 0).unwrap(), 0);
    assert!(
        !mesh.has_material_indices(),
        "slot 0 everywhere stays empty"
    );
    assert_eq!(mesh.assign_material([2, 3], 2).unwrap(), 2);
    assert_eq!(mesh.faces_with_material(2), vec![2, 3]);
    assert_eq!(mesh.material_slot_count(), 3);
    assert!(mesh.assign_material([99], 1).is_err());
    assert!(
        mesh.assign_material([0], MAX_MATERIAL_SLOTS as u32)
            .is_err()
    );
    mesh.assign_material([2, 3], 0).unwrap();
    assert!(!mesh.has_material_indices(), "all zero compacts away");
    // Validation rejects misaligned or out-of-range indices.
    let mut bad = Mesh::primitive(Primitive::Cube);
    bad.attributes.material_indices = vec![1; 3];
    assert!(bad.validate().is_err());
    bad.attributes.material_indices = vec![MAX_MATERIAL_SLOTS as u32; 6];
    assert!(bad.validate().is_err());
}

#[test]
fn material_indices_round_trip_and_old_meshes_load_without_them() {
    let mesh = two_slot_cube();
    let json = serde_json::to_value(&mesh).unwrap();
    assert!(json["attributes"]["material_indices"].is_array());
    let back: Mesh = serde_json::from_value(json).unwrap();
    assert_eq!(back, mesh);
    // A plain mesh serializes exactly as before slots existed.
    let plain = serde_json::to_value(Mesh::primitive(Primitive::Cube)).unwrap();
    assert!(
        plain
            .get("attributes")
            .is_none_or(|a| a.get("material_indices").is_none())
    );
}

#[test]
fn old_scene_files_load_with_one_slot_and_slot_zero_faces() {
    let mut scene = Scene::empty();
    let mesh = scene
        .create_mesh_data("Cube", Mesh::primitive(Primitive::Cube))
        .unwrap();
    let material = scene
        .create_material_data("Paint", Material::default())
        .unwrap();
    let object = scene
        .instantiate_mesh("Cube", mesh, vec![material])
        .unwrap();
    let bytes = scene.to_bytes().unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(!text.contains("material_indices"));
    let loaded = Scene::from_bytes(&bytes).unwrap();
    assert_eq!(loaded.material_slots(object), &[material]);
    assert_eq!(loaded.slot_face_counts(object), vec![6]);
    assert_eq!(
        loaded.slot_material(object, 5).map(|m| m.base_color),
        Some(Material::default().base_color),
        "indices past the last slot draw with the last slot"
    );
}

#[test]
fn slot_indices_round_trip_through_scene_files() {
    let (mut scene, object, [_, second]) = two_slot_scene();
    scene.assign_faces_to_slot(object, [0, 1], 1).unwrap();
    let loaded = Scene::from_bytes(&scene.to_bytes().unwrap()).unwrap();
    assert_eq!(loaded.material_slots(object)[1], second);
    assert_eq!(loaded.faces_in_slot(object, 1).unwrap(), vec![0, 1]);
}

// ---------------------------------------------------------------- slots

fn two_slot_scene() -> (Scene, u64, [u64; 2]) {
    let mut scene = Scene::empty();
    let mesh = scene
        .create_mesh_data("Cube", Mesh::primitive(Primitive::Cube))
        .unwrap();
    let red = scene
        .create_material_data(
            "Red",
            Material {
                base_color: Vec3::new(0.8, 0.05, 0.05),
                ..Material::default()
            },
        )
        .unwrap();
    let blue = scene
        .create_material_data(
            "Blue",
            Material {
                base_color: Vec3::new(0.05, 0.05, 0.8),
                ..Material::default()
            },
        )
        .unwrap();
    let object = scene.instantiate_mesh("Cube", mesh, vec![red]).unwrap();
    assert_eq!(scene.push_material_slot(object, blue).unwrap(), 1);
    (scene, object, [red, blue])
}

#[test]
fn remove_slot_moves_faces_to_the_slot_above_like_blender() {
    let (mut scene, object, [red, blue]) = two_slot_scene();
    let green = scene
        .create_material_data("Green", Material::default())
        .unwrap();
    scene.push_material_slot(object, green).unwrap();
    scene.assign_faces_to_slot(object, [1], 1).unwrap();
    scene.assign_faces_to_slot(object, [2, 3], 2).unwrap();
    assert_eq!(scene.slot_face_counts(object), vec![3, 1, 2]);
    scene.remove_material_slot(object, 1).unwrap();
    assert_eq!(scene.material_slots(object), &[red, green]);
    // Slot 1's face falls back to slot 0; slot 2's faces become slot 1.
    assert_eq!(scene.faces_in_slot(object, 0).unwrap(), vec![0, 1, 4, 5]);
    assert_eq!(scene.faces_in_slot(object, 1).unwrap(), vec![2, 3]);
    // Removing slot 0 moves its faces to the new slot 0.
    scene.remove_material_slot(object, 0).unwrap();
    assert_eq!(scene.material_slots(object), &[green]);
    assert_eq!(scene.slot_face_counts(object), vec![6]);
    assert!(
        scene.remove_material_slot(object, 0).is_err(),
        "one slot stays"
    );
    assert!(scene.material(blue).is_some(), "material data is kept");
}

#[test]
fn move_slot_reorders_and_faces_keep_their_material() {
    let (mut scene, object, [red, blue]) = two_slot_scene();
    let green = scene
        .create_material_data("Green", Material::default())
        .unwrap();
    scene.push_material_slot(object, green).unwrap();
    scene.assign_faces_to_slot(object, [1], 1).unwrap();
    scene.assign_faces_to_slot(object, [2], 2).unwrap();
    let material_of = |scene: &Scene, face: usize| {
        let mesh = scene.object_mesh(object).unwrap();
        scene.material_slots(object)[mesh.face_material(face) as usize]
    };
    scene.move_material_slot(object, 2, 0).unwrap();
    assert_eq!(scene.material_slots(object), &[green, red, blue]);
    assert_eq!(material_of(&scene, 0), red);
    assert_eq!(material_of(&scene, 1), blue);
    assert_eq!(material_of(&scene, 2), green);
    scene.move_material_slot(object, 0, 2).unwrap();
    assert_eq!(scene.material_slots(object), &[red, blue, green]);
    assert_eq!(material_of(&scene, 2), green);
    assert!(scene.move_material_slot(object, 0, 3).is_err());

    // Faces without an index are in slot 0 and move with it.
    let faces = scene.object_mesh(object).unwrap().faces.len();
    scene.assign_faces_to_slot(object, 0..faces, 0).unwrap();
    assert!(!scene.object_mesh(object).unwrap().has_material_indices());
    scene.move_material_slot(object, 0, 1).unwrap();
    assert!((0..faces).all(|face| material_of(&scene, face) == red));
}

#[test]
fn slot_structure_follows_linked_duplicates_but_materials_are_per_object() {
    let (mut scene, object, [red, blue]) = two_slot_scene();
    let mesh = scene.object(object).unwrap().mesh_id().unwrap();
    let linked = scene
        .instantiate_mesh("Linked", mesh, vec![red, blue])
        .unwrap();
    let green = scene
        .create_material_data("Green", Material::default())
        .unwrap();
    scene.push_material_slot(object, green).unwrap();
    assert_eq!(scene.material_slots(linked), &[red, blue, green]);
    scene.assign_material(linked, 2, red).unwrap();
    assert_eq!(scene.material_slots(object)[2], green);
    scene.remove_material_slot(linked, 0).unwrap();
    assert_eq!(scene.material_slots(object), &[blue, green]);
    assert_eq!(scene.material_slots(linked), &[blue, red]);
}

#[test]
fn join_maps_slots_by_material_and_renumbers_faces() {
    let (mut scene, target, [red, blue]) = two_slot_scene();
    scene.assign_faces_to_slot(target, [0], 1).unwrap();
    let green = scene
        .create_material_data("Green", Material::default())
        .unwrap();
    let other_mesh = scene
        .create_mesh_data("Other", Mesh::primitive(Primitive::Cube))
        .unwrap();
    // The other object's slot 0 is blue (target slot 1), slot 1 is green (new).
    let other = scene
        .instantiate_mesh("Other", other_mesh, vec![blue, green])
        .unwrap();
    scene.object_mut(other).unwrap().transform.translation = Vec3::new(4.0, 0.0, 0.0);
    scene.assign_faces_to_slot(other, [0, 1, 2], 1).unwrap();
    scene.join_meshes(target, &[other]).unwrap();
    assert_eq!(scene.material_slots(target), &[red, blue, green]);
    let mesh = scene.object_mesh(target).unwrap();
    assert_eq!(mesh.faces.len(), 12);
    let materials: Vec<u32> = (0..12).map(|f| mesh.face_material(f)).collect();
    assert_eq!(materials, vec![1, 0, 0, 0, 0, 0, 2, 2, 2, 1, 1, 1]);
}

#[test]
fn separate_keeps_slots_and_face_indices() {
    let (mut scene, object, slots) = two_slot_scene();
    scene.assign_faces_to_slot(object, [0, 1], 1).unwrap();
    let part = scene
        .separate_selected(object, &BTreeSet::from([1, 2]))
        .unwrap();
    assert_eq!(scene.material_slots(part), &slots);
    let separated = scene.object_mesh(part).unwrap();
    assert_eq!(
        (0..2)
            .map(|f| separated.face_material(f))
            .collect::<Vec<_>>(),
        vec![1, 0]
    );
    assert_eq!(scene.slot_face_counts(object), vec![3, 1]);
}

// ---------------------------------------------------------------- edit tools

#[test]
fn extrude_keeps_the_slot_on_cap_and_walls() {
    let mut mesh = two_slot_cube();
    let top: BTreeSet<usize> = top_faces(&mesh).into_iter().collect();
    mesh.extrude_region(&top, Vec3::new(0.0, 0.5, 0.0)).unwrap();
    assert_top_region_is_slot_one(&mesh);
    assert_eq!(slot_counts(&mesh), [5, 5, 0]);
}

#[test]
fn inset_keeps_the_slot_on_inner_and_ring_faces() {
    let mut mesh = two_slot_cube();
    let top: BTreeSet<usize> = top_faces(&mesh).into_iter().collect();
    mesh.inset_faces(
        &top,
        &InsetOptions {
            thickness: 0.2,
            ..InsetOptions::default()
        },
    )
    .unwrap();
    assert_top_region_is_slot_one(&mesh);
    assert_eq!(slot_counts(&mesh), [5, 5, 0]);
}

#[test]
fn loop_cut_splits_faces_into_halves_with_the_same_slot() {
    let mut mesh = two_slot_cube();
    // An edge of the top face along X: the loop runs over top, sides and bottom.
    let top = top_faces(&mesh)[0];
    let face = mesh.faces[top].clone();
    let edge = [face[0], face[1]];
    mesh.loop_cut(edge, &LoopCutOptions::default()).unwrap();
    assert_eq!(mesh.faces.len(), 10);
    assert_top_region_is_slot_one(&mesh);
    assert_eq!(slot_counts(&mesh)[1], 2);
}

#[test]
fn knife_keeps_the_slot_on_both_sides_of_the_cut() {
    let mut mesh = two_slot_cube();
    let path = [Vec3::new(-2.0, 3.0, 0.1), Vec3::new(2.0, 3.0, -0.1)];
    mesh.knife_cut(
        &MeshSelection::default(),
        &path,
        Vec3::NEG_Y,
        &KnifeOptions::default(),
    )
    .unwrap();
    assert_top_region_is_slot_one(&mesh);
    assert_eq!(slot_counts(&mesh)[1], 2, "the top face was cut in two");
}

#[test]
fn bevel_keeps_original_faces_slots() {
    let mut mesh = two_slot_cube();
    let top = top_faces(&mesh)[0];
    let face = mesh.faces[top].clone();
    let edges: Vec<[u32; 2]> = (0..4).map(|k| [face[k], face[(k + 1) % 4]]).collect();
    mesh.bevel(
        &MeshSelection::from_edges(edges),
        &BevelOptions {
            width: 0.2,
            segments: 2,
            ..BevelOptions::default()
        },
    )
    .unwrap();
    mesh.validate().unwrap();
    // Faces lying in the original top plane keep slot 1, faces in the side
    // and bottom planes keep slot 0; the new rounded faces take a neighbour's.
    for face in 0..mesh.faces.len() {
        let normal = mesh.face_normal(face);
        if normal.y > 0.999 {
            assert_eq!(mesh.face_material(face), 1);
        } else if normal.y.abs() < 1.0e-3 || normal.y < -0.999 {
            assert_eq!(mesh.face_material(face), 0, "face {face} {normal:?}");
        }
    }
    assert!(slot_counts(&mesh)[1] >= 1);
}

#[test]
fn subdivide_keeps_each_quad_in_its_source_faces_slot() {
    let mut mesh = two_slot_cube();
    mesh.subdivide_checked().unwrap();
    assert_eq!(mesh.faces.len(), 24);
    assert_top_region_is_slot_one(&mesh);
    assert_eq!(slot_counts(&mesh), [20, 4, 0]);
}

#[test]
fn merge_and_delete_keep_indices_aligned() {
    let mut merged = two_slot_cube();
    // Merge the two bottom vertices of the +X side at their centre.
    let bottom_x: Vec<u32> = (0..merged.positions.len() as u32)
        .filter(|&v| {
            let p = merged.positions[v as usize];
            p.x > 0.5 && p.y < -0.5
        })
        .collect();
    assert_eq!(bottom_x.len(), 2);
    merged
        .merge_vertices(&MeshSelection::from_vertices(bottom_x), MergeMode::Center)
        .unwrap();
    assert_top_region_is_slot_one(&merged);
    assert_eq!(slot_counts(&merged)[1], 1);

    let mut deleted = two_slot_cube();
    let side = (0..6).find(|&f| deleted.face_normal(f).x > 0.99).unwrap();
    deleted
        .delete_elements(&BTreeSet::from([MeshElement::Face(side)]))
        .unwrap();
    assert_eq!(deleted.faces.len(), 5);
    assert_top_region_is_slot_one(&deleted);
}

#[test]
fn boolean_keeps_each_operands_slots() {
    let base = two_slot_cube();
    let mut cutter = Mesh::primitive(Primitive::Cube);
    for p in &mut cutter.positions {
        *p = *p * 0.5 + Vec3::new(1.0, 1.0, 0.0);
    }
    cutter.assign_material(0..6, 2).unwrap();
    let result = base
        .boolean(
            &cutter,
            BooleanOperation::Difference,
            &BooleanOptions::default(),
        )
        .unwrap();
    result.validate().unwrap();
    let counts = slot_counts(&result);
    assert!(
        counts[2] >= 2,
        "the cut's walls come from the cutter: {counts:?}"
    );
    for face in 0..result.faces.len() {
        let c = centroid(&result, face);
        let inside_cutter = (c - Vec3::new(1.0, 1.0, 0.0)).abs().max_element() < 0.5 + 1.0e-4
            && c.x < 1.0 - 1.0e-4
            && c.y < 1.0 - 1.0e-4;
        if inside_cutter {
            assert_eq!(result.face_material(face), 2, "cut wall {face} {c:?}");
        }
    }
}

// ---------------------------------------------------------------- modifiers

fn modified(mesh: Mesh, kind: ModifierKind) -> Mesh {
    evaluate_modifiers(&mesh, &[Modifier::new(kind)]).unwrap()
}

#[test]
fn subdivision_modifier_propagates_slots() {
    let result = modified(
        two_slot_cube(),
        ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            ..SubdivisionModifier::default()
        }),
    );
    assert_eq!(result.faces.len(), 96);
    assert_top_region_is_slot_one(&result);
    assert_eq!(slot_counts(&result)[1], 16);
}

#[test]
fn mirror_and_array_copy_slots_with_the_geometry() {
    let mirrored = modified(
        two_slot_cube(),
        ModifierKind::Mirror(MirrorModifier {
            axes: [true, false, false],
            merge: false,
            ..MirrorModifier::default()
        }),
    );
    // The default mirror plane is the object origin: the copy overlaps, so
    // count rather than test regions.
    assert_eq!(slot_counts(&mirrored), [10, 2, 0]);
    let array = modified(
        two_slot_cube(),
        ModifierKind::Array(ArrayModifier {
            count: 3,
            merge: false,
            ..ArrayModifier::default()
        }),
    );
    assert_eq!(slot_counts(&array), [15, 3, 0]);
    for face in 0..array.faces.len() {
        assert_eq!(
            array.face_material(face),
            u32::from(array.face_normal(face).y > 0.99)
        );
    }
}

#[test]
fn solidify_gives_shells_and_rims_their_source_slots() {
    // An open box (no bottom) whose top is slot 1.
    let mut mesh = two_slot_cube();
    let bottom = (0..6).find(|&f| mesh.face_normal(f).y < -0.99).unwrap();
    mesh.delete_elements(&BTreeSet::from([MeshElement::Face(bottom)]))
        .unwrap();
    let result = modified(
        mesh,
        ModifierKind::Solidify(SolidifyModifier {
            thickness: 0.1,
            ..SolidifyModifier::default()
        }),
    );
    result.validate().unwrap();
    let counts = slot_counts(&result);
    // Outer and inner copies of the top, plus no rim (the top is not on the
    // boundary).
    assert_eq!(counts[1], 2, "{counts:?}");
    assert_eq!(counts[0] + counts[1], result.faces.len());
    for face in 0..result.faces.len() {
        if result.face_normal(face).y.abs() > 0.99 && centroid(&result, face).y > 0.5 {
            assert_eq!(result.face_material(face), 1);
        }
    }
}

#[test]
fn bevel_modifier_keeps_flat_faces_slots() {
    let result = modified(
        two_slot_cube(),
        ModifierKind::Bevel(BevelModifier {
            width: 0.1,
            segments: 1,
            ..BevelModifier::default()
        }),
    );
    for face in 0..result.faces.len() {
        let normal = result.face_normal(face);
        if normal.y > 0.999 {
            assert_eq!(result.face_material(face), 1);
        } else if normal.abs().max_element() > 0.999 {
            assert_eq!(result.face_material(face), 0);
        }
    }
    assert!(slot_counts(&result)[1] >= 1);
}

#[test]
fn weld_modifier_keeps_slots_of_surviving_faces() {
    // Split the cube into six separate faces, then weld them back.
    let source = two_slot_cube();
    let mut positions = Vec::new();
    let mut faces = Vec::new();
    for face in &source.faces {
        let first = positions.len() as u32;
        positions.extend(face.iter().map(|&v| source.positions[v as usize]));
        faces.push((first..first + face.len() as u32).collect());
    }
    let mut split = Mesh::new(positions, faces);
    split.attributes.material_indices = source.attributes.material_indices.clone();
    let result = modified(
        split,
        ModifierKind::Weld(WeldModifier {
            merge_distance: 1.0e-3,
            ..WeldModifier::default()
        }),
    );
    assert_eq!(result.positions.len(), 8);
    assert_top_region_is_slot_one(&result);
}

#[test]
fn every_other_modifier_keeps_indices_aligned_with_faces() {
    let base = modified(
        two_slot_cube(),
        ModifierKind::Subdivision(SubdivisionModifier {
            levels: 1,
            ..SubdivisionModifier::default()
        }),
    );
    // Modifiers that only move vertices keep every face's slot.
    for kind in [
        ModifierKind::Displace(DisplaceModifier::default()),
        ModifierKind::Smooth(SmoothModifier::default()),
        ModifierKind::LaplacianSmooth(LaplacianSmoothModifier::default()),
    ] {
        let result = modified(base.clone(), kind);
        assert_eq!(
            result.attributes.material_indices,
            base.attributes.material_indices
        );
    }
    let triangulated = modified(
        base.clone(),
        ModifierKind::Triangulate(TriangulateModifier::default()),
    );
    assert_eq!(triangulated.faces.len(), base.faces.len() * 2);
    assert_top_region_is_slot_one(&triangulated);
    // Modifiers that rebuild the surface keep both slots and valid indices.
    for kind in [
        ModifierKind::Wireframe(WireframeModifier::default()),
        ModifierKind::Decimate(DecimateModifier {
            ratio: 0.5,
            ..DecimateModifier::default()
        }),
        ModifierKind::Remesh(RemeshModifier::default()),
    ] {
        let name = format!("{kind:?}");
        let result = modified(base.clone(), kind);
        result.validate().unwrap();
        let counts = slot_counts(&result);
        assert!(counts[0] > 0, "{name}: {counts:?}");
        if !name.starts_with("Remesh") {
            assert!(counts[1] > 0, "{name}: {counts:?}");
        }
    }
}

#[test]
fn triangulate_and_dissolve_tools_keep_slots() {
    let mut mesh = two_slot_cube();
    let all: BTreeSet<usize> = (0..mesh.faces.len()).collect();
    mesh.triangulate_faces(&all).unwrap();
    assert_eq!(mesh.faces.len(), 12);
    assert_top_region_is_slot_one(&mesh);

    // A 4 x 4 grid whose left half (8 faces) is slot 1, dissolved to one face.
    let mut mesh = modified(
        Mesh::primitive(Primitive::Plane),
        ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            ..SubdivisionModifier::default()
        }),
    );
    assert_eq!(mesh.faces.len(), 16);
    let left: BTreeSet<usize> = (0..16).filter(|&f| centroid(&mesh, f).x < 0.0).collect();
    assert_eq!(left.len(), 8);
    mesh.assign_material(left.iter().copied(), 1).unwrap();
    let selection = MeshSelection {
        faces: left,
        ..MeshSelection::default()
    };
    mesh.dissolve_faces(&selection, &DissolveFacesOptions::default())
        .unwrap();
    mesh.validate().unwrap();
    assert_eq!(
        slot_counts(&mesh),
        [8, 1, 0],
        "the left half is one slot 1 face"
    );
}

#[test]
fn boolean_modifier_uses_index_based_slots_of_the_operand() {
    let mut scene = Scene::empty();
    let red = scene
        .create_material_data("Red", Material::default())
        .unwrap();
    let blue = scene
        .create_material_data("Blue", Material::default())
        .unwrap();
    let base = scene.create_mesh_data("Base", two_slot_cube()).unwrap();
    let object = scene
        .instantiate_mesh("Base", base, vec![red, blue])
        .unwrap();
    let mut cutter_mesh = Mesh::primitive(Primitive::Cube);
    cutter_mesh.assign_material(0..6, 1).unwrap();
    let cutter_data = scene.create_mesh_data("Cutter", cutter_mesh).unwrap();
    let cutter = scene
        .instantiate_mesh("Cutter", cutter_data, vec![red, blue])
        .unwrap();
    scene.object_mut(cutter).unwrap().transform.translation = Vec3::new(1.0, 0.0, 0.0);
    scene.object_mut(cutter).unwrap().visible = false;
    scene
        .add_modifier(
            object,
            Modifier::new(ModifierKind::Boolean(BooleanModifier {
                operation: BooleanOperation::Difference,
                object: Some(cutter),
                ..BooleanModifier::default()
            })),
        )
        .unwrap();
    let mesh = scene.mesh_instance(object).unwrap().mesh;
    mesh.validate().unwrap();
    // The cut face at x = 0 comes from the cutter, whose faces are slot 1.
    let cut: Vec<usize> = (0..mesh.faces.len())
        .filter(|&f| mesh.face_normal(f).x > 0.99 && centroid(mesh, f).x.abs() < 1.0e-4)
        .collect();
    assert!(!cut.is_empty());
    assert!(cut.iter().all(|&f| mesh.face_material(f) == 1));
    // The remaining top half keeps slot 1, the bottom slot 0.
    for face in 0..mesh.faces.len() {
        let normal = mesh.face_normal(face);
        if normal.y > 0.99 {
            assert_eq!(mesh.face_material(face), 1);
        }
        if normal.y < -0.99 {
            assert_eq!(mesh.face_material(face), 0);
        }
    }
}

// ---------------------------------------------------------------- ops

fn run(scene: &mut Scene, json: serde_json::Value) -> ops::Outcome {
    let op: ops::Op = serde_json::from_value(json).unwrap();
    ops::apply(scene, &op).unwrap_or_else(|error| panic!("{error:#}"))
}

fn fails(scene: &mut Scene, json: serde_json::Value) -> String {
    let op: ops::Op = serde_json::from_value(json).unwrap();
    let before = scene.clone();
    let error = format!("{:#}", ops::apply(scene, &op).unwrap_err());
    assert_eq!(*scene, before, "a failed op leaves the scene unchanged");
    error
}

#[test]
fn slot_ops_add_assign_select_move_set_and_remove() {
    use serde_json::json;
    let mut scene = Scene::empty();
    run(
        &mut scene,
        json!({"op": "add", "kind": "cube", "name": "Box"}),
    );
    let added = run(
        &mut scene,
        json!({"op": "add_material_slot", "target": "Box", "preset": "gold", "name": "Trim"}),
    );
    assert_eq!(added.slot, Some(1));
    assert_eq!(added.changed, vec!["slot 1: Trim (new)"]);
    let assigned = run(
        &mut scene,
        json!({"op": "assign_material_slot", "target": "Box", "slot": 1, "faces": [1, 2]}),
    );
    assert_eq!(assigned.changed, vec!["2 faces to slot 1"]);
    let selected = run(
        &mut scene,
        json!({"op": "select_material_slot", "target": "Box", "slot": 1}),
    );
    assert_eq!(selected.faces, vec![1, 2]);
    let info = ops::info(&scene);
    assert_eq!(info.objects[0].materials.len(), 2);
    assert_eq!(info.objects[0].slot_faces, vec![4, 2]);

    // Reuse an existing material by name in a third slot, then move it first.
    let trim = scene
        .materials
        .iter()
        .find(|m| m.name == "Trim")
        .unwrap()
        .id;
    run(
        &mut scene,
        json!({"op": "add_material_slot", "target": "Box", "material": "Trim"}),
    );
    let id = ops::resolve(&scene, "Box").unwrap();
    assert_eq!(scene.material_slots(id)[2], trim);
    run(
        &mut scene,
        json!({"op": "move_material_slot", "target": "Box", "slot": 1, "to": 0}),
    );
    assert_eq!(scene.material_slots(id)[0], trim);
    assert_eq!(scene.faces_in_slot(id, 0).unwrap(), vec![1, 2]);

    // Edit slot 1's material through the material op's slot.
    run(
        &mut scene,
        json!({"op": "material", "target": "Box", "slot": 1, "values": {"base_color": [0.1, 0.9, 0.2]}}),
    );
    let first = scene.material_slots(id)[1];
    assert_eq!(
        scene.material(first).unwrap().material.base_color,
        Vec3::new(0.1, 0.9, 0.2)
    );
    assert_eq!(scene.material_slots(id)[0], trim, "the swap is undone");

    // Set a slot's material, then remove the slot: faces fall back.
    run(
        &mut scene,
        json!({"op": "set_slot_material", "target": "Box", "slot": 2, "preset": "copper"}),
    );
    run(
        &mut scene,
        json!({"op": "assign_material_slot", "target": "Box", "slot": 2, "all": true}),
    );
    let removed = run(
        &mut scene,
        json!({"op": "remove_material_slot", "target": "Box", "slot": 2}),
    );
    assert_eq!(removed.notes, vec!["6 faces moved to slot 1"]);
    assert_eq!(scene.slot_face_counts(id), vec![0, 6]);

    // Errors name the problem and change nothing.
    assert!(
        fails(
            &mut scene,
            json!({"op": "assign_material_slot", "target": "Box", "slot": 5, "faces": [0]})
        )
        .contains("no slot 5")
    );
    assert!(
        fails(
            &mut scene,
            json!({"op": "assign_material_slot", "target": "Box", "slot": 0, "faces": [40]})
        )
        .contains("no face 40")
    );
    assert!(
        fails(
            &mut scene,
            json!({"op": "set_slot_material", "target": "Box", "slot": 0, "material": "Nope"})
        )
        .contains("No material named `Nope`")
    );
    run(
        &mut scene,
        json!({"op": "remove_material_slot", "target": "Box", "slot": 0}),
    );
    assert!(
        fails(
            &mut scene,
            json!({"op": "remove_material_slot", "target": "Box", "slot": 0})
        )
        .contains("at least one material slot")
    );
}

#[test]
fn every_slot_op_has_a_name_in_the_vocabulary() {
    for name in [
        "add_material_slot",
        "remove_material_slot",
        "move_material_slot",
        "set_slot_material",
        "assign_material_slot",
        "select_material_slot",
    ] {
        assert!(ops::OP_NAMES.contains(&name), "{name}");
    }
}

#[test]
fn set_material_node_assigns_selected_faces_to_the_materials_slot() {
    use serde_json::json;
    let mut scene = Scene::empty();
    run(
        &mut scene,
        json!({"op": "add", "kind": "cube", "name": "Box"}),
    );
    let box_id = ops::resolve(&scene, "Box").unwrap();
    let red = scene
        .create_material_data("Red", Material::default())
        .unwrap();
    run(
        &mut scene,
        json!({"op": "add_geometry_nodes", "target": "Box"}),
    );
    let added = run(
        &mut scene,
        json!({"op": "add_node", "target": "Box", "kind": "set_material", "settings": {"material": "Red"}}),
    );
    assert!(
        added
            .notes
            .iter()
            .any(|n| n == "Added slot 1 for material Red"),
        "{:?}",
        added.notes
    );
    assert_eq!(scene.material_slots(box_id)[1], red);
    // Faces facing up (normal y above 0.5) take Red.
    for (kind, name) in [
        ("normal", "Normal"),
        ("separate_xyz", "Separate"),
        ("compare", "Up"),
    ] {
        run(
            &mut scene,
            json!({"op": "add_node", "target": "Box", "kind": kind, "name": name}),
        );
    }
    for (from, output, to, input) in [
        ("Group input", "geometry", "Set material", "geometry"),
        ("Set material", "geometry", "Group output", "geometry"),
        ("Normal", "normal", "Separate", "vector"),
        ("Separate", "y", "Up", "a"),
        ("Up", "result", "Set material", "selection"),
    ] {
        run(
            &mut scene,
            json!({"op": "link_nodes", "target": "Box", "from": from, "output": output, "to": to, "input": input}),
        );
    }
    run(
        &mut scene,
        json!({"op": "set_node", "target": "Box", "node": "Up", "values": {"b": 0.5}}),
    );
    assert!(scene.modifier_issues(box_id, EvalMode::Viewport).is_empty());
    let evaluated = scene.evaluated_mesh(box_id, EvalMode::Viewport).unwrap();
    assert_eq!(slot_counts(evaluated), [5, 1, 0]);
    assert_eq!(evaluated.face_material(top_faces(evaluated)[0]), 1);
    assert!(
        !scene.object_mesh(box_id).unwrap().has_material_indices(),
        "the base mesh is untouched"
    );

    // Slot order changes re-evaluate: Red now lives in slot 0.
    run(
        &mut scene,
        json!({"op": "move_material_slot", "target": "Box", "slot": 1, "to": 0}),
    );
    let evaluated = scene.evaluated_mesh(box_id, EvalMode::Viewport).unwrap();
    assert_eq!(evaluated.face_material(top_faces(evaluated)[0]), 0);
    assert_eq!(slot_counts(evaluated), [1, 5, 0]);

    // A full duplicate copies its materials and the node follows the copy.
    let copy = scene.duplicate(box_id).unwrap();
    let copy_red = scene.material_slots(copy)[0];
    assert_ne!(copy_red, red);
    assert!(scene.modifier_issues(copy, EvalMode::Viewport).is_empty());
    let evaluated = scene.evaluated_mesh(copy, EvalMode::Viewport).unwrap();
    assert_eq!(slot_counts(evaluated), [1, 5, 0]);

    // The node reads the material back by name; clearing it is an error.
    let graph = ops::node_graph(&scene, "Box", None).unwrap();
    let node = graph
        .nodes
        .iter()
        .find(|n| n.name == "Set material")
        .unwrap();
    assert_eq!(node.settings.get("material"), Some(&json!("Red")));
    run(
        &mut scene,
        json!({"op": "set_node", "target": "Box", "node": "Set material", "settings": {"material": null}}),
    );
    let issues = scene.modifier_issues(box_id, EvalMode::Viewport);
    assert!(
        issues[0].message.contains("Choose a material"),
        "{issues:?}"
    );
    assert!(fails(
        &mut scene,
        json!({"op": "set_node", "target": "Box", "node": "Set material", "settings": {"material": "Nope"}}),
    )
    .contains("Nope"));
    assert!(
        ops::node_kinds()
            .iter()
            .any(|k| k.id == "set_material" && k.settings.iter().any(|s| s.key == "material"))
    );
}
