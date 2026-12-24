//! Scene files and templates.
use crate::output::Output;
use anyhow::{Context, Result};
use std::path::Path;
use supersolid_core::{Material, Primitive, Scene, Vec3};

/// Open a scene file. What had to be repaired in it goes to the notes, as the
/// command may be about to save the repair.
pub fn load(path: &Path, out: &mut Output) -> Result<Scene> {
    if !path.exists() {
        anyhow::bail!(
            "{} does not exist · create it with `solid new {}`",
            path.display(),
            path.display()
        );
    }
    let (scene, notes) = Scene::load_with_notes(path)
        .with_context(|| format!("Could not open {}", path.display()))?;
    for note in &notes {
        out.note(note);
    }
    Ok(scene)
}

/// Validate and write atomically; a failed save leaves the old file intact.
pub fn save(scene: &Scene, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        anyhow::ensure!(
            parent.is_dir(),
            "Folder {} does not exist",
            parent.display()
        );
    }
    scene.save(path)
}

/// An empty stage: a graphite plinth under a warm area light in a neutral
/// world, matching the editor's startup studio without its sample objects.
pub fn studio() -> Scene {
    let mut scene = Scene::empty();
    let plinth = scene.add(Primitive::Cube);
    if let Some(object) = scene.object_mut(plinth) {
        object.name = "Studio plinth".into();
        object.transform.translation = Vec3::new(0.0, -0.15, 0.0);
        object.transform.scale = Vec3::new(3.25, 0.15, 2.3);
    }
    if let Some(material) = scene.object_material_mut(plinth) {
        material.base_color = Vec3::new(0.17, 0.173, 0.18);
        material.specular_roughness = 0.6;
    }
    let light = scene.add(Primitive::Plane);
    if let Some(object) = scene.object_mut(light) {
        object.name = "Key light".into();
        object.transform.translation = Vec3::new(-2.0, 5.0, 2.0);
        object.transform.rotation.x = std::f32::consts::PI;
        object.transform.scale = Vec3::new(1.6, 1.0, 1.25);
    }
    if let Some(material) = scene.object_material_mut(light) {
        *material = Material {
            base_color: Vec3::ONE,
            emission_luminance: 12.0,
            emission_color: Vec3::new(1.0, 0.875, 0.75),
            ..Material::default()
        };
    }
    for (id, name) in [(plinth, "Plinth"), (light, "Key light")] {
        let block = scene
            .object(id)
            .and_then(|object| object.data.material_ids().first().copied());
        if let Some(data) = scene
            .materials
            .iter_mut()
            .find(|data| Some(data.id) == block)
        {
            data.name = name.into();
        }
    }
    scene.world.color = Vec3::new(0.6, 0.61, 0.63);
    scene.world.strength = 0.4;
    scene.camera.target = Vec3::new(0.0, 0.4, 0.2);
    scene.camera.distance = 8.1;
    scene
}
