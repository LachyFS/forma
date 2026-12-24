//! OBJ `usemtl` groups import as material slots (with MTL values beside the
//! file) and export as `usemtl` runs.
use std::collections::BTreeSet;
use std::fs;
use supersolid_core::modifiers::BooleanModifier;
use supersolid_core::{Material, Mesh, Modifier, ModifierKind, Primitive, Scene, Vec3};

const GROUPED: &str = "\
mtllib paints.mtl
v 0 0 0
v 1 0 0
v 1 1 0
v 0 1 0
v 2 0 0
v 2 1 0
v 3 0 0
v 3 1 0
f 1 2 3 4
usemtl Red Paint
f 2 5 6 3
usemtl Blue
f 5 7 8 6
usemtl Red Paint
f 1 3 4
";

const PAINTS: &str = "\
# paints
newmtl Red Paint
Kd 0.8 0.1 0.1
Ks 0.5 0.5 0.5
Ns 250
d 0.75

newmtl Blue
Kd 0.1 0.2 0.9
Ks 0 0 0
Ns 1000
Tr 0.5
Ka 1 1 1
map_Kd blue.png
";

fn slot_names(scene: &Scene, object: u64) -> Vec<String> {
    scene
        .material_slots(object)
        .iter()
        .map(|&id| scene.material(id).unwrap().name.clone())
        .collect()
}

#[test]
fn usemtl_groups_become_slots_in_first_use_order() {
    let mut scene = Scene::empty();
    let id = scene
        .import_obj_bytes("panels.obj", GROUPED.as_bytes())
        .unwrap();
    assert_eq!(slot_names(&scene, id), ["Material", "Red Paint", "Blue"]);
    let mesh = scene.object_mesh(id).unwrap();
    assert_eq!(mesh.attributes.material_indices, vec![0, 1, 2, 1]);
    assert_eq!(scene.slot_face_counts(id), vec![1, 2, 1]);
    // Bytes carry no library: defaults, and no leftover placeholder material.
    assert_eq!(
        scene.slot_material(id, 1).unwrap().base_color,
        Material::default().base_color
    );
    assert_eq!(scene.materials.len(), 3);
    scene.validate().unwrap();
}

#[test]
fn files_without_usemtl_import_exactly_as_before() {
    let mut scene = Scene::empty();
    let id = scene
        .import_obj_bytes("quad.obj", b"v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 3\n")
        .unwrap();
    assert_eq!(scene.material_slots(id).len(), 1);
    assert!(!scene.object_mesh(id).unwrap().has_material_indices());
    // A usemtl before every face gives one named slot.
    let id = scene
        .import_obj_bytes(
            "named.obj",
            b"v 0 0 0\nv 1 0 0\nv 1 1 0\nusemtl Steel\nf 1 2 3\n",
        )
        .unwrap();
    assert_eq!(slot_names(&scene, id), ["Steel"]);
    assert!(!scene.object_mesh(id).unwrap().has_material_indices());
}

#[test]
fn mtl_beside_the_file_sets_basic_openpbr_fields() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("panels.obj");
    fs::write(&path, GROUPED).unwrap();
    fs::write(directory.path().join("paints.mtl"), PAINTS).unwrap();
    let mut scene = Scene::empty();
    let id = scene.import_obj(&path).unwrap();
    assert_eq!(slot_names(&scene, id), ["Material", "Red Paint", "Blue"]);
    let red = scene.slot_material(id, 1).unwrap();
    assert_eq!(red.base_color, Vec3::new(0.8, 0.1, 0.1));
    assert_eq!(red.specular_weight, 1.0, "Ks 0.5 is OpenPBR's default");
    assert_eq!(red.specular_color, Vec3::ONE);
    assert!(
        (red.specular_roughness - 0.5).abs() < 1.0e-6,
        "1 - sqrt(250/1000)"
    );
    assert_eq!(red.geometry_opacity, 0.75);
    let blue = scene.slot_material(id, 2).unwrap();
    assert_eq!(blue.base_color, Vec3::new(0.1, 0.2, 0.9));
    assert_eq!(blue.specular_weight, 0.0);
    assert_eq!(blue.specular_roughness, 0.0);
    assert_eq!(blue.geometry_opacity, 0.5, "Tr is 1 - d");
    // The default slot keeps default values.
    assert_eq!(
        scene.slot_material(id, 0).unwrap().base_color,
        Material::default().base_color
    );
}

#[test]
fn libraries_outside_the_folder_are_not_read() {
    let directory = tempfile::tempdir().unwrap();
    let inner = directory.path().join("inner");
    fs::create_dir(&inner).unwrap();
    fs::write(directory.path().join("paints.mtl"), PAINTS).unwrap();
    let path = inner.join("panels.obj");
    fs::write(
        &path,
        GROUPED.replace("mtllib paints.mtl", "mtllib ../paints.mtl"),
    )
    .unwrap();
    let mut scene = Scene::empty();
    let id = scene.import_obj(&path).unwrap();
    assert_eq!(
        scene.slot_material(id, 1).unwrap().base_color,
        Material::default().base_color
    );
}

#[test]
fn export_writes_usemtl_runs_and_reimports_the_same_slots() {
    let mut scene = Scene::empty();
    let mut cube = Mesh::primitive(Primitive::Cube);
    let top: Vec<usize> = (0..6).filter(|&f| cube.face_normal(f).y > 0.99).collect();
    cube.assign_material(top, 1).unwrap();
    let mesh = scene.create_mesh_data("Cube", cube).unwrap();
    let red = scene
        .create_material_data("Red Paint", Material::default())
        .unwrap();
    let blue = scene
        .create_material_data("Blue", Material::default())
        .unwrap();
    let id = scene
        .instantiate_mesh("Cube", mesh, vec![red, blue])
        .unwrap();
    let text = String::from_utf8(scene.export_obj_bytes().unwrap()).unwrap();
    let usemtl: Vec<&str> = text.lines().filter(|l| l.starts_with("usemtl")).collect();
    // One line per run of faces with the same material.
    let slots: Vec<u32> = {
        let mesh = scene.object_mesh(id).unwrap();
        (0..6).map(|f| mesh.face_material(f)).collect()
    };
    let runs = 1 + slots.windows(2).filter(|pair| pair[0] != pair[1]).count();
    assert_eq!(usemtl.len(), runs, "{text}");
    assert!(usemtl.contains(&"usemtl Red_Paint"));
    assert!(usemtl.contains(&"usemtl Blue"));

    let mut copy = Scene::empty();
    let back = copy.import_obj_bytes("cube.obj", text.as_bytes()).unwrap();
    assert_eq!(slot_names(&copy, back), ["Red_Paint", "Blue"]);
    assert_eq!(copy.slot_face_counts(back), vec![5, 1]);
    let mesh = copy.object_mesh(back).unwrap();
    for face in 0..6 {
        assert_eq!(
            mesh.face_material(face),
            u32::from(mesh.face_normal(face).y > 0.99)
        );
    }
    assert_eq!(scene.slot_face_counts(id), vec![5, 1]);
}

#[test]
fn library_names_may_hold_spaces_or_list_several_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("panels.obj");
    let (red, blue) = PAINTS.split_once("newmtl Blue").unwrap();
    fs::write(directory.path().join("My  Model.mtl"), PAINTS).unwrap();
    fs::write(directory.path().join("red.mtl"), red).unwrap();
    fs::write(
        directory.path().join("blue.mtl"),
        format!("newmtl Blue{blue}"),
    )
    .unwrap();
    for (line, notes) in [
        // As Blender writes "My  Model.obj", both spaces kept.
        ("mtllib My  Model.mtl", vec![]),
        ("mtllib red.mtl blue.mtl", vec![]),
        ("mtllib red.mtl\nmtllib blue.mtl", vec![]),
        ("mtllib red.mtl gone.mtl blue.mtl", vec!["gone.mtl"]),
    ] {
        fs::write(&path, GROUPED.replace("mtllib paints.mtl", line)).unwrap();
        let mut scene = Scene::empty();
        let (id, found) = scene.import_obj_with_notes(&path).unwrap();
        let color = |slot| scene.slot_material(id, slot).unwrap().base_color;
        assert_eq!(color(1), Vec3::new(0.8, 0.1, 0.1), "{line}");
        assert_eq!(color(2), Vec3::new(0.1, 0.2, 0.9), "{line}");
        assert_eq!(found.len(), notes.len(), "{line}: {found:?}");
        for (note, name) in found.iter().zip(notes) {
            assert!(note.contains(name), "{note}");
        }
    }
}

#[test]
fn a_missing_library_is_reported() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("panels.obj");
    let source = GROUPED.replace("mtllib paints.mtl", "mtllib My Model.mtl");
    fs::write(&path, &source).unwrap();
    let (_, notes) = Scene::empty().import_obj_with_notes(&path).unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("material file My Model.mtl;"),
        "{notes:?}"
    );
    // The browser never sees the files beside the one that was picked.
    let (_, notes) = Scene::empty()
        .import_obj_bytes_with_notes("panels.obj", source.as_bytes())
        .unwrap();
    assert!(notes[0].contains("My Model.mtl"), "{notes:?}");
}

#[test]
fn faces_without_a_usable_shape_are_left_out() {
    let source = "\
v 0 0 0
v 1 0 0
v 1 1 0
v 0 1 0
v 2 0 0
vn nan nan nan
vt -nan(ind) 0
usemtl Red
f 1 2 5
f 1 2 3 4
usemtl Blue
f 1//1 2//1 2//1 3//1
f 1 3 2 4
f 1 2 1 3
f 2 2 3
usemtl Red
f 2 5 3 2
";
    let mut scene = Scene::empty();
    let (id, notes) = scene
        .import_obj_bytes_with_notes("scan.obj", source.as_bytes())
        .unwrap();
    let mesh = scene.object_mesh(id).unwrap();
    // The two with a corner repeated in a row are repaired.
    assert_eq!(
        mesh.faces,
        vec![vec![0, 1, 2, 3], vec![0, 1, 2], vec![1, 4, 2]]
    );
    // Slots follow their faces.
    assert_eq!(mesh.attributes.material_indices, vec![0, 1, 0]);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("Left out 4 faces"), "{notes:?}");
    scene.validate().unwrap();
    // A file with nothing usable is an error, and changes nothing.
    let before = scene.clone();
    let error = scene
        .import_obj_bytes("flat.obj", b"v 0 0 0\nv 1 0 0\nv 2 0 0\nf 1 2 3\n")
        .unwrap_err();
    assert!(error.to_string().contains("covers any area"), "{error}");
    assert_eq!(scene, before);
}

#[test]
fn points_and_lines_written_as_faces_are_left_out() {
    let vertices = "v 0 0 0\nv 1 0 0\nv 0 1 0\n";
    let source = format!("{vertices}usemtl Red\nf 1 2\nf 1 2 3\nf 1\nf\n");
    let mut scene = Scene::empty();
    let (id, notes) = scene
        .import_obj_bytes_with_notes("lines.obj", source.as_bytes())
        .unwrap();
    assert_eq!(scene.object_mesh(id).unwrap().faces, [[0, 1, 2]]);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("Left out 3 faces"), "{notes:?}");
    // Nothing usable, and a corner that is not one, are still errors.
    for (faces, reason) in [("f 1 2\n", "covers any area"), ("f 1 x\n", "OBJ line 4")] {
        let error = scene
            .import_obj_bytes("bad.obj", format!("{vertices}{faces}").as_bytes())
            .unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
}

#[test]
fn many_material_libraries_are_read_in_one_pass() {
    // Comparing each name with all before it took minutes for this many.
    let count = 300_000;
    let mut source = String::from("v 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl Red\nf 1 2 3\n");
    for i in 0..2 * count {
        source.push_str(&format!("mtllib {}.mtl\n", i % count));
    }
    let mut scene = Scene::empty();
    let start = std::time::Instant::now();
    let (_, notes) = scene
        .import_obj_bytes_with_notes("many.obj", source.as_bytes())
        .unwrap();
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    // Repeated names count once.
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("300000 material files, 0.mtl first"),
        "{notes:?}"
    );
}

/// Names of the objects in the OBJ text of `scene`.
fn exported(scene: &Scene) -> Vec<String> {
    let text = String::from_utf8(scene.export_obj_bytes().unwrap()).unwrap();
    text.lines()
        .filter_map(|line| line.strip_prefix("o "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn export_leaves_hidden_objects_out() {
    let mut scene = Scene::empty();
    let cube = scene.add(Primitive::Cube);
    let sphere = scene.add(Primitive::Sphere);
    let group = scene.add_empty("Group").unwrap();
    let plane = scene.add(Primitive::Plane);
    scene.set_parent(plane, Some(group), true).unwrap();
    assert_eq!(exported(&scene), ["Cube", "Sphere", "Plane"]);
    scene.object_mut(sphere).unwrap().visible = false;
    scene.object_mut(group).unwrap().visible = false;
    assert_eq!(exported(&scene), ["Cube"]);
    scene.object_mut(cube).unwrap().visible = false;
    let error = scene.export_obj_bytes().unwrap_err();
    assert!(error.to_string().contains("No visible mesh"), "{error}");
}

#[test]
fn a_hidden_cutter_still_cuts_the_exported_mesh() {
    let mut scene = Scene::empty();
    let block = scene.add(Primitive::Cube);
    let cutter = scene.add(Primitive::Cube);
    let object = scene.object_mut(cutter).unwrap();
    object.transform.scale = Vec3::new(0.5, 0.5, 2.0);
    object.visible = false;
    scene
        .add_modifier(
            block,
            Modifier::new(ModifierKind::Boolean(BooleanModifier {
                object: Some(cutter),
                ..BooleanModifier::default()
            })),
        )
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("block.obj");
    scene
        .export_obj_selected(&path, &BTreeSet::from([block]))
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().filter(|l| l.starts_with("o ")).count(), 1);
    let vertices = text.lines().filter(|l| l.starts_with("v ")).count();
    assert!(vertices >= 16, "a hole adds corners: {vertices}\n{text}");
    assert!(
        scene
            .export_obj_selected(&path, &BTreeSet::from([u64::MAX]))
            .is_err()
    );
}
