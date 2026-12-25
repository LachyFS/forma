//! glTF 2.0 import and export, both `.gltf` (JSON) and `.glb` (binary).
//!
//! glTF and Supersolid agree on units and axes (metres, right handed, +Y
//! up), so positions and transforms carry over unchanged. Two things differ
//! and are converted both ways:
//!
//! - Lights shine down their local -Z in glTF and down -Y in Supersolid.
//!   A light node's rotation gains a quarter turn about X
//!   ([`LIGHT_CORRECTION`]) and its children a matching parent inverse, so
//!   every world transform stays the same.
//! - UV V runs down in glTF and up in Supersolid (and Blender): `v' = 1 - v`.
//!
//! Animation time 0 is frame 0 both ways, as in Blender's add-on, so keys
//! land on the same frames in either app.
//!
//! What maps to what:
//!
//! | glTF | Supersolid |
//! | --- | --- |
//! | node with a mesh | one mesh object; each distinct primitive material becomes a material slot and the primitive's faces use it. Export writes one primitive per material slot the faces use |
//! | node without mesh, camera or light | empty |
//! | `pbrMetallicRoughness` and `KHR_materials_*` | OpenPBR material (see `materials.rs`) |
//! | base color, metallic-roughness, normal and emissive textures | image texture nodes in the material's shader graph |
//! | perspective and orthographic cameras | camera objects |
//! | `KHR_lights_punctual` | point, spot and sun lights at Blender's 683 lm/W; area lights are written as hemisphere spots and restored from `extras` |
//! | translation, rotation and scale animation | F-curves (STEP and LINEAR exactly, CUBICSPLINE as Bezier keys) |
//!
//! Anything else (skins, morph targets, occlusion maps, compressed meshes
//! and images) is skipped with a note in the result, never an error, so one
//! unsupported feature does not lose the rest of the file.
//!
//! The core works on bytes and builds for the browser. A `.gltf` file that
//! references external `.bin` or image files needs a resolver from the
//! caller; [`Scene::import_gltf`] reads them next to the file on native
//! targets. Data URIs and `.glb` files need nothing else.

mod animation;
mod document;
mod export;
mod import;
mod materials;
#[cfg(test)]
mod tests;

pub(crate) use materials::linear_to_srgb;

use crate::Scene;
use anyhow::Result;
use glam::Quat;
use serde::Serialize;
use std::collections::BTreeSet;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::path::Path;

/// Rotation from a glTF light's frame (shining down -Z) to a Supersolid
/// light's (shining down -Y): a quarter turn about +X.
pub(crate) const LIGHT_CORRECTION: Quat = Quat::from_xyzw(
    std::f32::consts::FRAC_1_SQRT_2,
    0.0,
    0.0,
    std::f32::consts::FRAC_1_SQRT_2,
);

/// Luminous efficacy Blender's glTF add-on uses between watts and lumens.
pub(crate) const LUMENS_PER_WATT: f32 = 683.0;

/// Key in a light's `extras` holding the full Supersolid light: area
/// lights (written as hemisphere spots), soft shadow radius and sun angle
/// survive a round trip through it.
pub(crate) const LIGHT_EXTRAS: &str = "supersolid_light";

/// What a glTF import added to the scene.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct GltfImport {
    /// Every object created, in file order.
    pub objects: Vec<u64>,
    /// The created objects without an imported parent: select these to
    /// select the whole import.
    pub roots: Vec<u64>,
    /// Mesh objects created.
    pub meshes: usize,
    /// Lights created.
    pub lights: usize,
    /// Cameras created.
    pub cameras: usize,
    /// Objects that received keyframes.
    pub animated: usize,
    /// Texture images imported.
    pub textures: usize,
    /// Texture references that were not imported.
    pub textures_skipped: usize,
    /// Everything that was skipped or approximated, one line each.
    pub notes: Vec<String>,
}

/// How to write a glTF file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GltfExportOptions {
    /// `.glb` (one binary file) when true, `.gltf` JSON with embedded data
    /// URIs when false.
    pub binary: bool,
    /// Export only these objects (and only the visible ones among them).
    /// Hierarchy is kept between exported objects; the transforms of
    /// objects left out are folded into their exported children.
    pub selection: Option<BTreeSet<u64>>,
    /// Write keyframe animation.
    pub animation: bool,
}

impl Default for GltfExportOptions {
    fn default() -> Self {
        Self {
            binary: true,
            selection: None,
            animation: true,
        }
    }
}

impl GltfExportOptions {
    /// Default options in the container `path`'s extension names: JSON for
    /// `.gltf`, binary otherwise.
    pub fn for_file_name(path: &str) -> Self {
        Self {
            binary: !path.to_ascii_lowercase().ends_with(".gltf"),
            ..Self::default()
        }
    }
}

/// A written glTF file.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfExport {
    pub bytes: Vec<u8>,
    /// Names of the exported objects, in node order.
    pub objects: Vec<String>,
    /// Everything that was left out or approximated, one line each.
    pub notes: Vec<String>,
}

impl Scene {
    /// Import a `.glb` or `.gltf` file held in memory. `file_name` names the
    /// import the way a path would. `resolve` returns the bytes of an
    /// external file the document references by relative URI (a `.bin`
    /// buffer or an image); return an error to skip it. The scene is
    /// unchanged when the import fails.
    pub fn import_gltf_bytes_with(
        &mut self,
        file_name: &str,
        bytes: &[u8],
        resolve: &mut dyn FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<GltfImport> {
        import::import(self, file_name, bytes, resolve)
    }

    /// [`Scene::import_gltf_bytes_with`] for self-contained files: `.glb`
    /// and `.gltf` with data URIs. External references are skipped with a
    /// note.
    pub fn import_gltf_bytes(&mut self, file_name: &str, bytes: &[u8]) -> Result<GltfImport> {
        import::import(self, file_name, bytes, &mut |uri| {
            anyhow::bail!("external file `{uri}` is not available here")
        })
    }

    /// Import a `.glb` or `.gltf` file, reading external buffers and images
    /// from beside it. URIs must stay inside the file's folder.
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn import_gltf(&mut self, path: &Path) -> Result<GltfImport> {
        let bytes = crate::scene::read_limited(path)?;
        let folder = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("glTF");
        contain_panics(|| {
            import::import(self, file_name, &bytes, &mut |uri| {
                crate::scene::read_limited(&folder.join(relative_uri(uri)?))
            })
        })
    }

    /// Write the scene's visible objects as glTF.
    pub fn export_gltf_bytes(&self, options: &GltfExportOptions) -> Result<GltfExport> {
        export::export(self, options)
    }

    /// Write the scene's visible objects to a `.glb` or `.gltf` file.
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn export_gltf(&self, path: &Path, options: &GltfExportOptions) -> Result<GltfExport> {
        let export = export::export(self, options)?;
        crate::scene::atomic_write(path, &export.bytes)?;
        Ok(export)
    }
}

/// Turn a panic while reading a file into an error. The importer checks what
/// it reads, but image decoders and future mistakes also see untrusted bytes,
/// and a panic on the desktop's background queue ends the app with unsaved
/// work. The import runs on a copy of the scene, so nothing is left half
/// changed. (The browser build aborts on panics and gains nothing here.)
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn contain_panics<T>(import: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(import)).unwrap_or_else(|_| {
        Err(anyhow::anyhow!(
            "This file could not be read; it may be damaged"
        ))
    })
}

/// A referenced file as a path relative to the document's folder. Absolute
/// paths, URL schemes and `..` are refused so a file cannot read outside
/// its folder.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn relative_uri(uri: &str) -> Result<std::path::PathBuf> {
    use std::path::Component;
    anyhow::ensure!(
        !uri.contains(':') && !uri.starts_with('/') && !uri.starts_with('\\'),
        "`{uri}` is not a relative path"
    );
    let path = Path::new(uri);
    anyhow::ensure!(
        path.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "`{uri}` points outside the file's folder"
    );
    Ok(path.to_path_buf())
}
