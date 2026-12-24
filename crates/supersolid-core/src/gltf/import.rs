//! Build Supersolid objects from a parsed glTF document.
use super::animation::{Interp, Track, rotation_keys, vec3_keys};
use super::document::{self, Accessors, Node, PrimitiveDef, Root};
use super::materials::{self, TextureSource};
use super::{GltfImport, LIGHT_CORRECTION, LIGHT_EXTRAS, LUMENS_PER_WATT};
use crate::animation::MAX_KEYS_PER_CURVE;
use crate::{
    CameraData, CameraProjection, Light, LightKind, Material, Mesh, MeshAttributes, Object,
    ObjectData, Scene, TextureImage, Transform, UvMap,
};
use anyhow::{Context, Result, bail, ensure};
use glam::{Mat4, Quat, Vec2, Vec3};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

/// Extensions the importer understands (or safely ignores).
const SUPPORTED: &[&str] = &[
    "KHR_lights_punctual",
    "KHR_mesh_quantization",
    "KHR_texture_transform",
    "KHR_materials_emissive_strength",
    "KHR_materials_ior",
    "KHR_materials_specular",
    "KHR_materials_transmission",
    "KHR_materials_volume",
    "KHR_materials_clearcoat",
    "KHR_materials_sheen",
    "KHR_materials_iridescence",
    "KHR_materials_dispersion",
    "KHR_materials_unlit",
];

/// Most UV maps a mesh carries (Supersolid's limit).
const MAX_UV_MAPS: usize = 8;

/// Most vertices or indices one primitive can use: a mesh holds two million
/// faces, and a file without shared vertices stores three for each.
const MAX_CORNERS: usize = 6_000_000;

/// Triangle corners read from the whole file before the rest is skipped,
/// twice what a scene holds. Primitives may repeat the same data, so the
/// size of the file does not bound the work.
const MAX_CORNERS_READ: usize = 30_000_000;

/// The same for positions and texture coordinates.
const MAX_VERTICES_READ: usize = 500_000_000;

/// Most vertices of one attribute kept decoded for the primitives after it:
/// files split one large vertex buffer among many primitives, and among
/// meshes too.
const MAX_VERTICES_KEPT: usize = 2 * MAX_CORNERS;

/// Most keys read from the whole file, over every channel and axis, refused
/// tracks included: small files can point thousands of channels at one long
/// track.
const MAX_KEYS_READ: usize = 20_000_000;

/// Deepest node hierarchy imported. Every object's world transform walks
/// its whole chain of parents.
const MAX_DEPTH: usize = 1000;

/// The glTF material of each material slot, in slot order (`None` for
/// primitives without a material).
type SlotMaterials = Vec<Option<usize>>;

/// The object a node became and whether that is a light.
type NodeObject = (u64, bool);

/// One primitive's local positions, UV sets and triangles.
type PrimitiveData = (Rc<Vec<Vec3>>, Vec<Rc<Vec<Vec2>>>, Vec<[u32; 3]>);

/// One kind of vertex attribute by accessor, decoded. The oldest go first
/// when it holds more than [`MAX_VERTICES_KEPT`].
struct Decoded<T> {
    kept: HashMap<usize, Rc<Vec<T>>>,
    order: VecDeque<usize>,
    vertices: usize,
}

impl<T> Default for Decoded<T> {
    fn default() -> Self {
        Self {
            kept: HashMap::new(),
            order: VecDeque::new(),
            vertices: 0,
        }
    }
}

impl<T> Decoded<T> {
    fn get(&self, accessor: usize) -> Option<Rc<Vec<T>>> {
        self.kept.get(&accessor).cloned()
    }

    fn keep(&mut self, accessor: usize, values: Vec<T>) -> Rc<Vec<T>> {
        let values = Rc::new(values);
        self.vertices += values.len();
        self.kept.insert(accessor, values.clone());
        self.order.push_back(accessor);
        while self.vertices > MAX_VERTICES_KEPT
            && let Some(oldest) = self.order.pop_front()
        {
            self.vertices -= self.kept.remove(&oldest).map_or(0, |old| old.len());
        }
        values
    }
}

pub(super) fn import(
    scene: &mut Scene,
    file_name: &str,
    bytes: &[u8],
    resolve: &mut dyn FnMut(&str) -> Result<Vec<u8>>,
) -> Result<GltfImport> {
    ensure!(
        bytes.len() as u64 <= crate::scene::MAX_FILE_BYTES,
        "File exceeds the 256 MiB limit"
    );
    scene
        .validate()
        .context("Cannot import into an invalid scene")?;
    let document::Parsed { root, bin } = document::parse(bytes)?;
    let major = root.asset.version.split('.').next().unwrap_or("");
    ensure!(
        major == "2",
        "glTF version `{}` is not supported; Supersolid reads glTF 2.0",
        root.asset.version
    );
    if let Some(min) = &root.asset.min_version {
        ensure!(
            min.as_str() <= "2.0",
            "This file needs glTF {min}; Supersolid reads glTF 2.0"
        );
    }
    let mut notes = Vec::new();
    for extension in &root.extensions_required {
        if !SUPPORTED.contains(&extension.as_str()) {
            notes.push(format!(
                "The file requires {extension}, which Supersolid does not support; data that needs it is skipped"
            ));
        }
    }
    let mut bin = bin;
    let mut buffers = Vec::with_capacity(root.buffers.len());
    for (index, buffer) in root.buffers.iter().enumerate() {
        let loaded = match &buffer.uri {
            None if index == 0 => bin.take().context("The GLB has no binary chunk"),
            None => Err(anyhow::anyhow!("buffer has no data")),
            Some(uri) => match document::data_uri(uri) {
                Some(data) => data,
                None => resolve(&document::decode_uri(uri)),
            },
        };
        match loaded.and_then(|data| {
            ensure!(
                data.len() >= buffer.byte_length,
                "it holds {} bytes, not {}",
                data.len(),
                buffer.byte_length
            );
            Ok(data)
        }) {
            Ok(data) => buffers.push(Some(data)),
            Err(error) => {
                notes.push(format!(
                    "Buffer {index} could not be loaded ({error:#}); geometry that uses it is skipped"
                ));
                buffers.push(None);
            }
        }
    }
    let stem = std::path::Path::new(file_name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.chars().filter(|c| !c.is_control()).take(100).collect())
        .filter(|stem: &String| !stem.trim().is_empty())
        .unwrap_or_else(|| "glTF".to_owned());
    let staged = scene.clone();
    let budget = crate::MAX_SCENE_TEXTURE_BYTES.saturating_sub(
        staged
            .materials
            .iter()
            .flat_map(|data| data.material.textures.iter().flatten())
            .map(|image| image.rgba.len())
            .sum(),
    );
    let mut importer = Importer {
        root: &root,
        accessors: Accessors {
            root: &root,
            buffers: &buffers,
        },
        images: Images {
            root: &root,
            buffers: &buffers,
            resolve,
            cache: HashMap::new(),
            budget,
            imported: BTreeSet::new(),
            skipped: 0,
            reasons: BTreeSet::new(),
            notes: Vec::new(),
        },
        scene: staged,
        stem,
        notes,
        once: BTreeSet::new(),
        materials: HashMap::new(),
        meshes: HashMap::new(),
        node_objects: HashMap::new(),
        visited: HashSet::new(),
        positions: Decoded::default(),
        uvs: Decoded::default(),
        vertices_read: 0,
        corners_read: 0,
        report: GltfImport::default(),
    };
    importer.nodes()?;
    importer.animations();
    let Importer {
        scene: staged,
        mut notes,
        images,
        report: mut result,
        ..
    } = importer;
    notes.extend(images.notes);
    result.textures = images.imported.len();
    result.textures_skipped = images.skipped;
    if images.skipped > 0 {
        let reasons: Vec<_> = images.reasons.into_iter().collect();
        notes.push(format!(
            "{} texture{} skipped: {}",
            images.skipped,
            if images.skipped == 1 { "" } else { "s" },
            reasons.join("; ")
        ));
    }
    ensure!(
        !result.objects.is_empty(),
        "The glTF file has no nodes to import"
    );
    staged
        .validate()
        .context("The imported glTF produced an invalid scene")?;
    result.notes = notes;
    *scene = staged;
    Ok(result)
}

/// Decoded texture images, shared by every material that uses them.
struct Images<'a> {
    root: &'a Root,
    buffers: &'a [Option<Vec<u8>>],
    resolve: &'a mut dyn FnMut(&str) -> Result<Vec<u8>>,
    /// By glTF image, which several textures may share. An image is decoded
    /// only while the budget has room for it, and then takes that room, so
    /// this never holds more than the budget.
    cache: HashMap<usize, Option<Arc<TextureImage>>>,
    budget: usize,
    imported: BTreeSet<usize>,
    skipped: usize,
    reasons: BTreeSet<String>,
    notes: Vec<String>,
}

impl Images<'_> {
    /// The glTF image that texture `index` shows.
    fn source(&self, texture: usize) -> Result<usize> {
        let def = self
            .root
            .textures
            .get(texture)
            .with_context(|| format!("texture {texture} does not exist"))?;
        def.source.with_context(|| {
            let formats: Vec<_> = def.extensions.keys().cloned().collect();
            if formats.is_empty() {
                "texture has no image".to_owned()
            } else {
                format!("{} images are not supported", formats.join(", "))
            }
        })
    }

    fn load(&mut self, source: usize) -> Result<Arc<TextureImage>> {
        let image = self
            .root
            .images
            .get(source)
            .with_context(|| format!("image {source} does not exist"))?;
        let bytes: Cow<[u8]> = match (&image.buffer_view, &image.uri) {
            (Some(view), _) => Accessors {
                root: self.root,
                buffers: self.buffers,
            }
            .view_bytes(*view)?
            .into(),
            (None, Some(uri)) => match document::data_uri(uri) {
                Some(data) => data?,
                None => (self.resolve)(&document::decode_uri(uri))?,
            }
            .into(),
            (None, None) => bail!("image {source} has no data"),
        };
        let name = image
            .name
            .clone()
            .or_else(|| {
                image
                    .uri
                    .as_ref()
                    .filter(|uri| !uri.starts_with("data:"))
                    .map(|uri| document::decode_uri(uri))
            })
            .unwrap_or_else(|| format!("Image {source}"));
        ensure!(
            materials::decoded_size(&bytes)? <= self.budget,
            materials::BUDGET_FULL
        );
        let (decoded, scaled) = materials::decode_image(&bytes, &name)?;
        if scaled {
            self.notes.push(format!(
                "Texture `{name}` was scaled down to {}x{} to fit four megapixels",
                decoded.width, decoded.height
            ));
        }
        Ok(Arc::new(decoded))
    }
}

impl TextureSource for Images<'_> {
    fn image(&mut self, index: usize) -> Option<Arc<TextureImage>> {
        let loaded = match self.source(index) {
            Ok(source) => match self.cache.get(&source) {
                Some(cached) => cached.clone(),
                None => {
                    let loaded = self.load(source);
                    if let Err(error) = &loaded {
                        self.reasons.insert(format!("{error:#}"));
                    }
                    let loaded = loaded.ok();
                    self.cache.insert(source, loaded.clone());
                    loaded
                }
            },
            Err(error) => {
                self.reasons.insert(format!("{error:#}"));
                None
            }
        };
        if loaded.is_some() {
            self.imported.insert(index);
        } else {
            self.skipped += 1;
        }
        loaded
    }

    fn skip(&mut self, count: usize, why: &str) {
        self.skipped += count;
        self.reasons.insert(why.to_owned());
    }

    fn reserve(&mut self, bytes: usize) -> bool {
        if bytes <= self.budget {
            self.budget -= bytes;
            true
        } else {
            false
        }
    }
}

struct Importer<'a> {
    root: &'a Root,
    accessors: Accessors<'a>,
    images: Images<'a>,
    scene: Scene,
    stem: String,
    notes: Vec<String>,
    /// Notes that should appear only once.
    once: BTreeSet<&'static str>,
    /// glTF material index (None for primitives without one) to material id.
    materials: HashMap<Option<usize>, u64>,
    /// glTF mesh index to its mesh data id and the glTF material of each
    /// material slot, in slot order (`None` when nothing usable remained).
    meshes: HashMap<usize, Option<(u64, SlotMaterials)>>,
    /// The object of each glTF node.
    node_objects: HashMap<usize, NodeObject>,
    visited: HashSet<usize>,
    positions: Decoded<Vec3>,
    uvs: Decoded<Vec2>,
    /// What decoding cost so far (see [`MAX_VERTICES_READ`]).
    vertices_read: usize,
    corners_read: usize,
    report: GltfImport,
}

/// A glTF node's local translation, rotation and scale.
#[derive(Clone, Copy)]
struct Trs {
    translation: Vec3,
    rotation: Quat,
    scale: Vec3,
}

impl Trs {
    const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    fn is_finite(&self) -> bool {
        self.translation.is_finite() && self.rotation.is_finite() && self.scale.is_finite()
    }
}

/// The object a node becomes before it is added to the scene.
enum Payload {
    /// Mesh data and the material of each slot.
    Mesh(u64, Vec<u64>),
    Camera(CameraData),
    Light(Light),
    Empty,
}

impl Importer<'_> {
    fn note_once(&mut self, key: &'static str, text: impl FnOnce() -> String) {
        if self.once.insert(key) {
            self.notes.push(text());
        }
    }

    fn nodes(&mut self) -> Result<()> {
        let root = self.root;
        let roots: Vec<usize> = match root.scene.or((!root.scenes.is_empty()).then_some(0)) {
            Some(index) => {
                let scene = root
                    .scenes
                    .get(index)
                    .with_context(|| format!("The default scene {index} does not exist"))?;
                if root.scenes.len() > 1 {
                    self.notes.push(format!(
                        "The file has {} scenes; imported scene {index}",
                        root.scenes.len()
                    ));
                }
                scene.nodes.clone()
            }
            None => {
                let children: HashSet<usize> = root
                    .nodes
                    .iter()
                    .flat_map(|node| node.children.iter().copied())
                    .collect();
                (0..root.nodes.len())
                    .filter(|index| !children.contains(index))
                    .collect()
            }
        };
        // Depth first in file order. A file chooses how deep its nodes nest,
        // so the walk keeps its own stack instead of recursing.
        let mut pending: Vec<(usize, Option<NodeObject>, usize)> = roots
            .into_iter()
            .rev()
            .map(|root| (root, None, 1))
            .collect();
        while let Some((index, parent, depth)) = pending.pop() {
            let Some((id, light)) = self.visit(index, parent)? else {
                continue;
            };
            if parent.is_none() {
                self.report.roots.push(id);
            }
            let children = &root.nodes[index].children;
            if depth == MAX_DEPTH && !children.is_empty() {
                self.note_once("depth", || {
                    format!("Nodes nested more than {MAX_DEPTH} levels deep are skipped")
                });
                continue;
            }
            pending.extend(
                children
                    .iter()
                    .rev()
                    .map(|&child| (child, Some((id, light)), depth + 1)),
            );
        }
        Ok(())
    }

    /// Create the object of node `index` under the object of its parent node.
    fn visit(&mut self, index: usize, parent: Option<NodeObject>) -> Result<Option<NodeObject>> {
        let root = self.root;
        let Some(node) = root.nodes.get(index) else {
            self.notes
                .push(format!("Node {index} does not exist; skipped"));
            return Ok(None);
        };
        if !self.visited.insert(index) {
            self.note_once("cycle", || {
                "A node is listed under more than one parent; its later uses are skipped".into()
            });
            return Ok(None);
        }
        if self.scene.objects.len() >= 10_000 {
            self.note_once("capacity", || {
                "The scene reached 10,000 objects; the remaining nodes are skipped".into()
            });
            return Ok(None);
        }
        let name = self.node_name(index, node);
        if node.skin.is_some() {
            self.note_once("skin", || {
                "Skins are not supported; skinned meshes import in their bind pose".into()
            });
        }
        let mut payloads = Vec::new();
        if let Some(mesh) = node.mesh
            && let Some((mesh, slots)) = self.mesh_slots(mesh)
        {
            payloads.push(Payload::Mesh(mesh, slots));
        }
        if let Some(camera) = node.camera {
            match self.camera(camera) {
                Ok(camera) => payloads.push(Payload::Camera(camera)),
                Err(error) => self
                    .notes
                    .push(format!("Camera of node `{name}` skipped: {error:#}")),
            }
        }
        if let Some(light) = node
            .extensions
            .get("KHR_lights_punctual")
            .and_then(|e| e.get("light"))
            .and_then(Value::as_u64)
        {
            match self.light(light as usize) {
                Ok(light) => payloads.push(Payload::Light(light)),
                Err(error) => self
                    .notes
                    .push(format!("Light of node `{name}` skipped: {error:#}")),
            }
        }
        let mut payloads = payloads.into_iter();
        let primary = payloads.next().unwrap_or(Payload::Empty);
        let is_light = matches!(primary, Payload::Light(_));
        let id = self.add(&name, primary)?;
        let local = self.local_transform(node, &name);
        self.place(id, local, is_light, parent, &name);
        self.node_objects.insert(index, (id, is_light));
        // A camera or light on a mesh node becomes a child at the node.
        for payload in payloads {
            let light = matches!(payload, Payload::Light(_));
            let child = self.add(&name, payload)?;
            self.place(child, Trs::IDENTITY, light, Some((id, is_light)), &name);
        }
        Ok(Some((id, is_light)))
    }

    fn node_name(&self, index: usize, node: &Node) -> String {
        let name = node
            .name
            .clone()
            .or_else(|| {
                node.mesh
                    .and_then(|mesh| self.root.meshes.get(mesh))
                    .and_then(|mesh| mesh.name.clone())
            })
            .unwrap_or_else(|| {
                if index == 0 {
                    self.stem.clone()
                } else {
                    format!("{} {index}", self.stem)
                }
            });
        clean_name(&name, "Node")
    }

    fn add(&mut self, name: &str, payload: Payload) -> Result<u64> {
        let id = match payload {
            Payload::Mesh(mesh, materials) => {
                self.report.meshes += 1;
                self.scene.instantiate_mesh(name, mesh, materials)?
            }
            Payload::Camera(camera) => {
                self.report.cameras += 1;
                self.scene.add_camera(name, camera)?
            }
            Payload::Light(light) => {
                self.report.lights += 1;
                self.scene.add_light(name, light)?
            }
            Payload::Empty => self
                .scene
                .add_object(name, ObjectData::Empty { display_size: 1.0 })?,
        };
        self.report.objects.push(id);
        Ok(id)
    }

    /// Give object `id` its local transform under `parent`. A light's local
    /// frame is turned so it shines along -Y (glTF lights shine along -Z):
    /// its rotation gains [`LIGHT_CORRECTION`] on the right, which swaps its
    /// local Y and Z scale, and its children undo the turn with their parent
    /// inverse.
    fn place(&mut self, id: u64, local: Trs, light: bool, parent: Option<NodeObject>, name: &str) {
        let (rotation, scale) = if light {
            (
                (local.rotation * LIGHT_CORRECTION).normalize(),
                Vec3::new(local.scale.x, local.scale.z, local.scale.y),
            )
        } else {
            (local.rotation, local.scale)
        };
        let transform = Transform {
            translation: local.translation,
            rotation: super::animation::euler(rotation),
            scale,
        };
        let transform = self.clamp(transform, name);
        let object: &mut Object = self.scene.object_mut(id).expect("object was just added");
        object.transform = transform;
        if let Some((parent, parent_light)) = parent {
            object.parent = Some(parent);
            object.parent_inverse = if parent_light {
                Mat4::from_quat(LIGHT_CORRECTION.inverse())
            } else {
                Mat4::IDENTITY
            };
        }
    }

    fn clamp(&mut self, mut transform: Transform, name: &str) -> Transform {
        let mut clamped = false;
        for axis in 0..3 {
            let s = transform.scale[axis];
            if s.abs() < 1.0e-5 {
                transform.scale[axis] = if s < 0.0 { -1.0e-5 } else { 1.0e-5 };
                clamped = true;
            } else if s.abs() > 1.0e6 {
                transform.scale[axis] = s.signum() * 1.0e6;
                clamped = true;
            }
        }
        transform.translation = transform
            .translation
            .clamp(Vec3::splat(-1.0e8), Vec3::splat(1.0e8));
        if clamped {
            self.notes.push(format!(
                "Node `{name}` has a zero or extreme scale; clamped to Supersolid's range"
            ));
        }
        transform
    }

    fn local_transform(&mut self, node: &Node, name: &str) -> Trs {
        if let Some(matrix) = node.matrix {
            let matrix = Mat4::from_cols_array(&matrix);
            let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
            let trs = Trs {
                translation,
                rotation: rotation.normalize(),
                scale,
            };
            if !(matrix.is_finite() && trs.is_finite()) {
                self.notes
                    .push(format!("Node `{name}` has an invalid matrix; reset"));
                return Trs::IDENTITY;
            }
            let rebuilt = Mat4::from_scale_rotation_translation(scale, trs.rotation, translation);
            let size = matrix
                .to_cols_array()
                .iter()
                .fold(1.0_f32, |a, b| a.max(b.abs()));
            if !rebuilt.abs_diff_eq(matrix, 1.0e-4 * size) {
                self.notes.push(format!(
                    "Node `{name}` has a sheared matrix; imported its nearest rotation and scale"
                ));
            }
            return trs;
        }
        let trs = Trs {
            translation: Vec3::from_array(node.translation.unwrap_or([0.0; 3])),
            rotation: node
                .rotation
                .map(Quat::from_array)
                .filter(|q| q.is_finite() && q.length_squared() > 1.0e-12)
                .map_or(Quat::IDENTITY, Quat::normalize),
            scale: Vec3::from_array(node.scale.unwrap_or([1.0; 3])),
        };
        if !trs.is_finite() {
            self.notes
                .push(format!("Node `{name}` has a non-finite transform; reset"));
            return Trs::IDENTITY;
        }
        trs
    }

    fn camera(&self, index: usize) -> Result<CameraData> {
        let def = self
            .root
            .cameras
            .get(index)
            .with_context(|| format!("camera {index} does not exist"))?;
        let mut camera = CameraData::default();
        match def.kind.as_str() {
            "perspective" => {
                let p = def.perspective.as_ref().context("missing perspective")?;
                ensure!(
                    p.yfov.is_finite() && p.yfov > 0.0 && p.yfov < std::f32::consts::PI,
                    "invalid field of view"
                );
                let render = &self.scene.render;
                let aspect = p
                    .aspect_ratio
                    .filter(|a| a.is_finite() && *a > 0.0)
                    .unwrap_or(render.output_width as f32 / render.output_height.max(1) as f32);
                let half = (p.yfov * 0.5).tan() * aspect.max(1.0);
                camera.focal_length_mm = (camera.sensor_width_mm * 0.5 / half).clamp(1.0, 10_000.0);
                camera.near = p.znear.max(1.0e-4);
                camera.far = p.zfar.filter(|f| f.is_finite()).unwrap_or(camera.far);
            }
            "orthographic" => {
                let o = def.orthographic.as_ref().context("missing orthographic")?;
                camera.projection = CameraProjection::Orthographic;
                camera.orthographic_scale =
                    (2.0 * o.xmag.abs().max(o.ymag.abs())).clamp(1.0e-4, 1.0e8);
                camera.near = o.znear.max(1.0e-4);
                camera.far = o.zfar;
            }
            other => bail!("unknown camera type `{other}`"),
        }
        if !(camera.far.is_finite() && camera.far > camera.near) {
            camera.far = camera.near * 1.0e6;
        }
        crate::scene::validate_camera_data(&camera)?;
        Ok(camera)
    }

    fn light(&self, index: usize) -> Result<Light> {
        let def = self
            .root
            .extensions
            .get("KHR_lights_punctual")
            .and_then(|e| e.get("lights"))
            .and_then(|lights| lights.get(index))
            .with_context(|| format!("light {index} does not exist"))?;
        let number = |key: &str, default: f64| {
            def.get(key).and_then(Value::as_f64).unwrap_or(default) as f32
        };
        let intensity = number("intensity", 1.0).max(0.0);
        let mut light = Light::default();
        let color = def
            .get("color")
            .and_then(Value::as_array)
            .filter(|c| c.len() == 3)
            .map_or(Vec3::ONE, |c| {
                Vec3::new(
                    c[0].as_f64().unwrap_or(1.0) as f32,
                    c[1].as_f64().unwrap_or(1.0) as f32,
                    c[2].as_f64().unwrap_or(1.0) as f32,
                )
            });
        light.color = color.clamp(Vec3::ZERO, Vec3::ONE);
        // Blender's importer: lux to W/m^2 for suns, candela to watts for
        // point and spot lights, at 683 lm/W.
        let point_watts = intensity * 4.0 * std::f32::consts::PI / LUMENS_PER_WATT;
        match def.get("type").and_then(Value::as_str) {
            Some("directional") => {
                light.kind = LightKind::Sun;
                light.energy = intensity / LUMENS_PER_WATT;
            }
            Some("point") => {
                light.kind = LightKind::Point;
                light.energy = point_watts;
            }
            Some("spot") => {
                light.kind = LightKind::Spot;
                light.energy = point_watts;
                let spot = def.get("spot");
                let cone = |key: &str, default: f64| {
                    spot.and_then(|s| s.get(key))
                        .and_then(Value::as_f64)
                        .unwrap_or(default) as f32
                };
                let outer = cone("outerConeAngle", std::f64::consts::FRAC_PI_4)
                    .clamp(0.0005, std::f32::consts::FRAC_PI_2);
                let inner = cone("innerConeAngle", 0.0).clamp(0.0, outer);
                light.spot_angle = 2.0 * outer;
                light.spot_blend = (1.0 - inner / outer).clamp(0.0, 1.0);
            }
            other => bail!("unknown light type {other:?}"),
        }
        light.energy = light.energy.min(1.0e9);
        // A light Supersolid wrote carries itself in extras: an area light
        // comes back whole (its glTF form is a stand-in spot), others get
        // back what glTF has no field for.
        let saved = def
            .get("extras")
            .and_then(|extras| extras.get(LIGHT_EXTRAS))
            .and_then(|saved| serde_json::from_value::<Light>(saved.clone()).ok())
            .filter(|saved| crate::scene::validate_light(saved).is_ok());
        if let Some(saved) = saved {
            if saved.kind == LightKind::Area && light.kind == LightKind::Spot {
                light = saved;
            } else if saved.kind == light.kind {
                light.radius = saved.radius;
                light.sun_angle = saved.sun_angle;
                if saved.color.abs_diff_eq(light.color, 1.0e-4) {
                    light.temperature = saved.temperature;
                }
            }
        }
        crate::scene::validate_light(&light)?;
        Ok(light)
    }

    /// The material id for glTF material `index`, created on first use.
    fn material(&mut self, index: Option<usize>) -> u64 {
        if let Some(&id) = self.materials.get(&index) {
            return id;
        }
        let root = self.root;
        let (name, mut material) = match index.and_then(|i| root.materials.get(i).map(|m| (i, m))) {
            Some((i, def)) => {
                let name = clean_name(def.name.as_deref().unwrap_or(""), &format!("Material {i}"));
                let material =
                    materials::import_material(def, &name, &mut self.images, &mut self.notes);
                (name, material)
            }
            None => ("Material".to_owned(), Material::default()),
        };
        if material.shader == crate::ShaderKind::Custom && !self.custom_shader_fits(&material) {
            material.graph = None;
            material.shader = crate::ShaderKind::Pbr;
            self.note_once("shaders", || {
                "The scene reached 32 custom shaders; later textured materials keep their images without Image texture nodes".into()
            });
        }
        let id = match self.scene.create_material_data(&name, material) {
            Ok(id) => id,
            Err(error) => {
                self.notes.push(format!(
                    "Material `{name}` could not be imported ({error:#}); a default material is used"
                ));
                self.scene
                    .create_material_data(&name, Material::default())
                    .expect("the default material is valid")
            }
        };
        self.materials.insert(index, id);
        id
    }

    fn custom_shader_fits(&self, material: &Material) -> bool {
        let mut codes: BTreeSet<_> = self
            .scene
            .materials
            .iter()
            .map(|data| &data.material)
            .filter(|m| m.shader == crate::ShaderKind::Custom)
            .map(|m| (m.custom_language, m.custom_code.as_str()))
            .collect();
        codes.insert((material.custom_language, material.custom_code.as_str()));
        codes.len() <= 32
    }

    /// The mesh data id of glTF mesh `index` and the material of each of
    /// its slots. Every primitive's faces go into one mesh, tagged with the
    /// slot of the primitive's material; primitives that share a material
    /// share a slot. Slots follow the order materials first appear in.
    fn mesh_slots(&mut self, index: usize) -> Option<(u64, Vec<u64>)> {
        let built = match self.meshes.get(&index) {
            Some(built) => built.clone(),
            None => {
                let built = self.build_mesh_data(index);
                self.meshes.insert(index, built.clone());
                built
            }
        };
        let (mesh, slots) = built?;
        Some((
            mesh,
            slots
                .into_iter()
                .map(|material| self.material(material))
                .collect(),
        ))
    }

    fn build_mesh_data(&mut self, index: usize) -> Option<(u64, SlotMaterials)> {
        let root = self.root;
        let Some(def) = root.meshes.get(index) else {
            self.notes.push(format!(
                "Mesh {index} does not exist; its node imports as an empty"
            ));
            return None;
        };
        let label = clean_name(def.name.as_deref().unwrap_or(""), &format!("Mesh {index}"));
        let primitives: Vec<&PrimitiveDef> = def.primitives.iter().collect();
        match self.build_mesh(&label, &primitives) {
            Ok(Some((mesh, slots))) => match self.scene.create_mesh_data(&label, mesh) {
                Ok(id) => Some((id, slots)),
                Err(error) => {
                    self.notes
                        .push(format!("Mesh `{label}` skipped: {error:#}"));
                    None
                }
            },
            Ok(None) => None,
            Err(error) => {
                self.notes
                    .push(format!("Mesh `{label}` skipped: {error:#}"));
                None
            }
        }
    }

    /// Weld the triangles of `primitives` into one editable mesh whose faces
    /// carry the material slot of their primitive. Returns the mesh and the
    /// glTF material of each slot, or `None` when nothing usable remains
    /// (points, lines, compressed data). A primitive that cannot be read is
    /// skipped with a note; the others still import.
    fn build_mesh(
        &mut self,
        label: &str,
        primitives: &[&PrimitiveDef],
    ) -> Result<Option<(Mesh, SlotMaterials)>> {
        let mut positions: Vec<Vec3> = Vec::new();
        let mut weld: HashMap<[u32; 3], u32> = HashMap::new();
        let mut faces: Vec<Vec<u32>> = Vec::new();
        let mut uv_maps: Vec<Vec<Vec<Vec2>>> = Vec::new();
        let mut material_indices: Vec<u32> = Vec::new();
        let mut slots: SlotMaterials = Vec::new();
        let mut degenerate = 0_usize;
        for primitive in primitives {
            if primitive
                .extensions
                .contains_key("KHR_draco_mesh_compression")
            {
                self.notes.push(format!(
                    "Mesh `{label}`: a Draco-compressed primitive was skipped (KHR_draco_mesh_compression is not supported)"
                ));
                continue;
            }
            let mode = primitive.mode.unwrap_or(4);
            if mode < 4 {
                self.note_once("lines", || {
                    "Point and line primitives are skipped; Supersolid imports surfaces".into()
                });
                continue;
            }
            if !primitive.targets.is_empty() {
                self.note_once("morph", || {
                    "Morph targets are not supported; meshes import in their base shape".into()
                });
            }
            let (local, sets, triangles) = match self.read_primitive(primitive, mode) {
                Ok(read) => read,
                Err(error) => {
                    if primitives.len() == 1 {
                        return Err(error);
                    }
                    self.notes.push(format!(
                        "Mesh `{label}`: a primitive was skipped: {error:#}"
                    ));
                    continue;
                }
            };
            let slot = match slots.iter().position(|&m| m == primitive.material) {
                Some(slot) => slot,
                None if slots.len() < crate::MAX_MATERIAL_SLOTS => {
                    slots.push(primitive.material);
                    slots.len() - 1
                }
                None => {
                    self.note_once("slots", || {
                        format!(
                            "A mesh uses more than {} materials; the extra primitives use the last slot",
                            crate::MAX_MATERIAL_SLOTS
                        )
                    });
                    slots.len() - 1
                }
            };
            let faces_before = faces.len();
            while uv_maps.len() < sets.len() {
                uv_maps.push(
                    faces
                        .iter()
                        .map(|face| vec![Vec2::ZERO; face.len()])
                        .collect(),
                );
            }
            for triangle in triangles {
                let welded = triangle.map(|i| {
                    let p = local[i as usize];
                    let key = [p.x, p.y, p.z].map(|c| if c == 0.0 { 0.0_f32 } else { c }.to_bits());
                    *weld.entry(key).or_insert_with(|| {
                        positions.push(p);
                        positions.len() as u32 - 1
                    })
                });
                if welded[0] == welded[1]
                    || welded[1] == welded[2]
                    || welded[0] == welded[2]
                    || !crate::mesh::spans_area(
                        &positions,
                        &welded,
                        crate::mesh::polygon_normal(&positions, &welded),
                    )
                {
                    degenerate += 1;
                    continue;
                }
                faces.push(welded.to_vec());
                material_indices.push(slot as u32);
                for (set, map) in uv_maps.iter_mut().enumerate() {
                    map.push(match sets.get(set) {
                        Some(uvs) => triangle.iter().map(|&i| uvs[i as usize]).collect(),
                        None => vec![Vec2::ZERO; 3],
                    });
                }
            }
            ensure!(
                positions.len() <= 2_000_000 && faces.len() <= 2_000_000,
                "it exceeds Supersolid's two million vertex or face limit"
            );
            if faces.len() == faces_before && slot + 1 == slots.len() {
                // Nothing of this primitive survived: drop a slot it opened.
                if !material_indices.contains(&(slot as u32)) {
                    slots.pop();
                }
            }
        }
        if degenerate > 0 {
            self.notes.push(format!(
                "Mesh `{label}`: {degenerate} degenerate triangle{} removed",
                if degenerate == 1 { "" } else { "s" }
            ));
        }
        if faces.is_empty() {
            return Ok(None);
        }
        // Positions no face uses after welding stay; they are harmless.
        let mut mesh = Mesh::new(positions, faces);
        mesh.attributes = MeshAttributes {
            uv_maps: uv_maps
                .into_iter()
                .enumerate()
                .map(|(set, uvs)| UvMap {
                    name: if set == 0 {
                        "UVMap".into()
                    } else {
                        format!("UVMap.{set:03}")
                    },
                    uvs,
                })
                .collect(),
            material_indices,
            ..MeshAttributes::default()
        };
        mesh.compact_material_indices();
        mesh.validate()?;
        Ok(Some((mesh, slots)))
    }

    /// The local positions, UV sets and triangles of one surface primitive.
    fn read_primitive(&mut self, primitive: &PrimitiveDef, mode: u32) -> Result<PrimitiveData> {
        ensure!(
            self.vertices_read < MAX_VERTICES_READ && self.corners_read < MAX_CORNERS_READ,
            "the file's meshes hold more geometry than Supersolid imports"
        );
        let position = primitive
            .attributes
            .get("POSITION")
            .context("a primitive has no POSITION attribute")?;
        let local = match self.positions.get(*position) {
            Some(known) => known,
            None => {
                self.vertices_read += self.accessors.cost(*position, MAX_CORNERS);
                let (_, values) = self.accessors.read(*position, &["VEC3"], MAX_CORNERS)?;
                let points = values
                    .chunks(3)
                    .map(|p| Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32));
                self.positions.keep(*position, points.collect())
            }
        };
        let count = local.len();
        let mut sets = Vec::new();
        for set in 0..MAX_UV_MAPS {
            let Some(&accessor) = primitive.attributes.get(&format!("TEXCOORD_{set}")) else {
                break;
            };
            let uvs = match self.uvs.get(accessor) {
                Some(known) => known,
                None => {
                    self.vertices_read += self.accessors.cost(accessor, MAX_CORNERS);
                    let (_, values) = self.accessors.read(accessor, &["VEC2"], MAX_CORNERS)?;
                    // glTF's V runs down the image; Supersolid's (Blender's)
                    // runs up.
                    let uvs = values
                        .chunks(2)
                        .map(|uv| Vec2::new(uv[0] as f32, 1.0 - uv[1] as f32));
                    self.uvs.keep(accessor, uvs.collect())
                }
            };
            ensure!(uvs.len() == count, "TEXCOORD_{set} does not match POSITION");
            sets.push(uvs);
        }
        // Counted before they are read: indices that turn out to be wrong
        // cost as much. In strips and fans almost every one adds a triangle.
        self.corners_read += primitive
            .indices
            .map_or(count, |indices| self.accessors.cost(indices, MAX_CORNERS))
            * if mode == 4 { 1 } else { 3 };
        let indices = match primitive.indices {
            Some(accessor) => self.accessors.indices(accessor, MAX_CORNERS)?,
            None => (0..count as u32).collect(),
        };
        ensure!(
            indices.iter().all(|&i| (i as usize) < count),
            "an index is out of range"
        );
        let triangles: Vec<[u32; 3]> = match mode {
            4 => indices.as_chunks::<3>().0.to_vec(),
            5 => (2..indices.len())
                .map(|i| {
                    if i % 2 == 0 {
                        [indices[i - 2], indices[i - 1], indices[i]]
                    } else {
                        [indices[i - 1], indices[i - 2], indices[i]]
                    }
                })
                .collect(),
            6 => (2..indices.len())
                .map(|i| [indices[0], indices[i - 1], indices[i]])
                .collect(),
            _ => bail!("primitive mode {mode} is not a glTF mode"),
        };
        Ok((local, sets, triangles))
    }

    fn animations(&mut self) {
        let root = self.root;
        if root.animations.is_empty() {
            return;
        }
        let fps = self.scene.animation.fps;
        // glTF time 0 is frame 0, as in Blender's importer and exporter.
        let origin = 0.0;
        let mut claimed: HashSet<(usize, String)> = HashSet::new();
        let mut animated: BTreeSet<u64> = BTreeSet::new();
        let mut last_frame = f32::NEG_INFINITY;
        let mut keys_read = 0;
        let mut baked = false;
        for (index, animation) in root.animations.iter().enumerate() {
            let name = animation
                .name
                .clone()
                .unwrap_or_else(|| format!("Animation {index}"));
            let targets: Vec<(usize, String)> = animation
                .channels
                .iter()
                .filter_map(|c| Some((c.target.node?, c.target.path.clone())))
                .collect();
            if targets.iter().any(|t| claimed.contains(t)) {
                self.notes.push(format!(
                    "Animation `{name}` skipped: it animates the same nodes as an earlier one, and Supersolid keeps one action per object"
                ));
                continue;
            }
            for channel in &animation.channels {
                let path = channel.target.path.as_str();
                let Some(node) = channel.target.node else {
                    self.note_once("pointer", || {
                        "Animation channels without a target node (KHR_animation_pointer) are skipped".into()
                    });
                    continue;
                };
                if path == "weights" {
                    self.note_once("weights", || {
                        "Morph target weight animation is skipped".into()
                    });
                    continue;
                }
                let Some(&(object, light)) = self.node_objects.get(&node) else {
                    continue;
                };
                let result = if keys_read < MAX_KEYS_READ {
                    self.channel(
                        animation,
                        channel.sampler,
                        path,
                        fps,
                        origin,
                        light,
                        &mut baked,
                        &mut keys_read,
                    )
                } else {
                    Err(anyhow::anyhow!(
                        "the file's animations hold more keys than Supersolid imports"
                    ))
                };
                match result {
                    Ok(curves) => {
                        let action = self.scene.animation.action_entry(object);
                        for (axis, keys) in curves.into_iter().enumerate() {
                            let property = format!(
                                "transform.{}.{}",
                                match path {
                                    "translation" => "translation",
                                    "rotation" => "rotation",
                                    _ => "scale",
                                },
                                ["x", "y", "z"][axis]
                            );
                            if let Some(last) = keys.last() {
                                last_frame = last_frame.max(last.frame);
                            }
                            let curve = action.curve_entry(&property);
                            curve.keys = keys;
                            curve.recalc_handles();
                        }
                        animated.insert(object);
                    }
                    Err(error) => self.notes.push(format!(
                        "Animation `{name}`, {path} channel skipped: {error:#}"
                    )),
                }
            }
            claimed.extend(targets);
        }
        if baked {
            self.notes.push(
                "Cubic spline rotations were sampled at every frame (Supersolid animates Euler angles)".into(),
            );
        }
        // Show the pose at the current frame and fit the frame range.
        let frame = self.scene.animation.frame;
        for &object in &animated {
            let Some(action) = self.scene.animation.action(object) else {
                continue;
            };
            let values: Vec<(String, f32)> = action
                .curves
                .iter()
                .map(|curve| (curve.path.clone(), curve.evaluate(frame)))
                .collect();
            if let Some(target) = self.scene.object_mut(object) {
                for (path, value) in values {
                    set_transform_channel(&mut target.transform, &path, value);
                }
            }
        }
        if last_frame.is_finite() && last_frame > self.scene.animation.frame_end as f32 {
            self.scene.animation.frame_end =
                last_frame.ceil().min(crate::animation::MAX_FRAME) as i32;
        }
        self.report.animated = animated.len();
    }

    #[allow(clippy::too_many_arguments)]
    fn channel(
        &self,
        animation: &document::AnimationDef,
        sampler: usize,
        path: &str,
        fps: f32,
        origin: f32,
        light: bool,
        baked: &mut bool,
        keys_read: &mut usize,
    ) -> Result<[Vec<crate::Keyframe>; 3]> {
        let sampler = animation
            .samplers
            .get(sampler)
            .context("its sampler does not exist")?;
        let interpolation =
            Interp::parse(sampler.interpolation.as_deref()).context("unknown interpolation")?;
        *keys_read += 3 * self.accessors.cost(sampler.input, MAX_KEYS_PER_CURVE);
        let (count, times) = self
            .accessors
            .read(sampler.input, &["SCALAR"], MAX_KEYS_PER_CURVE)?;
        let times: Vec<f32> = times.into_iter().map(|t| t as f32).collect();
        ensure!(count > 0, "it has no keys");
        ensure!(
            times.windows(2).all(|w| w[1] > w[0]) && times[0] >= 0.0,
            "its times do not increase"
        );
        ensure!(
            times
                .last()
                .is_some_and(|t| origin + t * fps <= crate::animation::MAX_FRAME),
            "it runs past Supersolid's frame range"
        );
        let width = match path {
            "translation" | "scale" => 3,
            "rotation" => 4,
            other => bail!("unknown target path `{other}`"),
        };
        let kind = if width == 4 { "VEC4" } else { "VEC3" };
        let per_key = if interpolation == Interp::CubicSpline {
            3
        } else {
            1
        };
        let (outputs, values) =
            self.accessors
                .read(sampler.output, &[kind], MAX_KEYS_PER_CURVE * per_key)?;
        ensure!(
            outputs == count * per_key,
            "its output has {outputs} values for {count} keys"
        );
        let track = Track {
            times,
            values,
            width,
            interpolation,
        };
        Ok(match path {
            "rotation" => {
                let correction = if light {
                    LIGHT_CORRECTION
                } else {
                    Quat::IDENTITY
                };
                let keys = rotation_keys(&track, fps, origin, correction, baked);
                // One key can become hundreds, and a track is refused only
                // once it has more than a curve holds.
                let made = keys
                    .as_ref()
                    .map_or(MAX_KEYS_PER_CURVE, |keys| keys[0].len());
                *keys_read += 3 * made.saturating_sub(count);
                keys?
            }
            // A light's local Y and Z swap places (see `visit`).
            "scale" if light => vec3_keys(&track, fps, origin, [0, 2, 1]),
            _ => vec3_keys(&track, fps, origin, [0, 1, 2]),
        })
    }
}

/// Write one animated value, within the limits playback keeps to
/// ([`crate::animation::apply`]): files key a scale of zero to make objects
/// pop in, which a scene does not accept.
fn set_transform_channel(transform: &mut Transform, path: &str, value: f32) {
    if !value.is_finite() {
        return;
    }
    let Some(rest) = path.strip_prefix("transform.") else {
        return;
    };
    let Some((group, axis)) = rest.split_once('.') else {
        return;
    };
    let (target, value) = match group {
        "translation" => (&mut transform.translation, value.clamp(-1.0e8, 1.0e8)),
        "rotation" => (&mut transform.rotation, value),
        "scale" => (
            &mut transform.scale,
            value.abs().clamp(1.0e-5, 1.0e6).copysign(value),
        ),
        _ => return,
    };
    match axis {
        "x" => target.x = value,
        "y" => target.y = value,
        "z" => target.z = value,
        _ => {}
    }
}

/// A valid Supersolid name from a glTF one.
fn clean_name(name: &str, fallback: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(200).collect();
    if name.trim().is_empty() {
        fallback.to_owned()
    } else {
        name
    }
}
