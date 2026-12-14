//! OBJ `usemtl` groups import as material slots (with MTL values beside the
//! file) and export as `usemtl` runs.
use meshmallow_core::{Material, Mesh, Primitive, Scene, Vec3};
use std::fs;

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
