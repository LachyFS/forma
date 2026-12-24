use crate::modifiers::{MAX_MODIFIERS, Modifier, ModifierCache};
use crate::{
    Camera, Material, Mesh, Parameters, PartData, PartEvaluation, Primitive, Ray, RenderOutput,
    SectionView, SharedMesh, Sketch, Units, ViewTransform, WorldSource,
};
use anyhow::{Context, Result, ensure};
use glam::{EulerRot, Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
    path::Path,
};
// Path-based I/O needs a filesystem; the browser has none (see the crate docs).
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A named, reusable material data block. Objects refer to this by ID instead
/// of embedding a private material, so linked duplicates and future material
/// slots do not duplicate data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaterialData {
    pub id: u64,
    pub name: String,
    pub material: Material,
}

/// A named, reusable editable mesh data block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeshData {
    pub id: u64,
    pub name: String,
    /// Shared with every copy of the scene until one of them writes to it.
    pub mesh: SharedMesh,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Vec3,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation: Vec3::ZERO,
            scale: Vec3::ONE,
        }
    }
}

impl Transform {
    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            self.scale,
            Quat::from_euler(
                EulerRot::XYZ,
                self.rotation.x,
                self.rotation.y,
                self.rotation.z,
            ),
            self.translation,
        )
    }

    /// Decompose an affine matrix back into Supersolid's local transform format.
    /// This is primarily useful when re-parenting while retaining world space.
    pub fn from_matrix(matrix: Mat4) -> Option<Self> {
        if !matrix.is_finite() || matrix.determinant().abs() < 1.0e-12 {
            return None;
        }
        let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
        let (x, y, z) = rotation.to_euler(EulerRot::XYZ);
        let transform = Self {
            translation,
            rotation: Vec3::new(x, y, z),
            scale,
        };
        (transform.translation.is_finite()
            && transform.rotation.is_finite()
            && transform.scale.is_finite())
        .then_some(transform)
    }
}

/// The payload of a scene object. Transform, visibility and hierarchy are
/// deliberately stored on `Object`; type-specific data lives here or in a
/// referenced data block. Adding a new object type does not change mesh code.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ObjectData {
    Mesh {
        mesh: u64,
        #[serde(default)]
        materials: Vec<u64>,
        /// Non-destructive modifier stack, evaluated in order over `mesh`
        /// (see [`crate::modifiers`]). The mesh data block itself is the
        /// unmodified base that edit tools change.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<Modifier>,
    },
    Empty {
        display_size: f32,
    },
    Light {
        light: Light,
    },
    Camera {
        camera: CameraData,
    },
    /// A planar drawing. Its plane is in the object's local space, so moving
    /// the object moves the sketch. Sketches are drawn as viewport overlays and
    /// supply profiles to CAD features; they have no renderable surface.
    Sketch {
        sketch: Sketch,
    },
    /// A parametric CAD part. `part` is a [`PartData`] block holding the
    /// feature history; `mesh` is the cached tessellation of its last
    /// regeneration (absent until the first one), which renders, picks and
    /// exports like any mesh. The cache is replaced by regeneration, never
    /// edited with mesh tools.
    Part {
        part: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mesh: Option<u64>,
        #[serde(default)]
        materials: Vec<u64>,
    },
    /// A durable extension point for object kinds Supersolid does not understand
    /// yet. Core graph operations preserve these properties losslessly.
    Custom {
        kind: String,
        #[serde(default)]
        properties: BTreeMap<String, serde_json::Value>,
    },
}

impl ObjectData {
    pub fn kind(&self) -> &str {
        match self {
            Self::Mesh { .. } => "mesh",
            Self::Empty { .. } => "empty",
            Self::Light { .. } => "light",
            Self::Camera { .. } => "camera",
            Self::Sketch { .. } => "sketch",
            Self::Part { .. } => "part",
            Self::Custom { kind, .. } => kind,
        }
    }

    /// The mesh data block this object renders: an editable mesh, or a
    /// part's cached tessellation.
    pub fn mesh_id(&self) -> Option<u64> {
        match self {
            Self::Mesh { mesh, .. } => Some(*mesh),
            Self::Part { mesh, .. } => *mesh,
            _ => None,
        }
    }

    pub fn material_ids(&self) -> &[u64] {
        match self {
            Self::Mesh { materials, .. } | Self::Part { materials, .. } => materials,
            _ => &[],
        }
    }

    pub(crate) fn material_ids_mut(&mut self) -> Option<&mut Vec<u64>> {
        match self {
            Self::Mesh { materials, .. } | Self::Part { materials, .. } => Some(materials),
            _ => None,
        }
    }

    /// The part data block of a CAD part object.
    pub fn part_id(&self) -> Option<u64> {
        match self {
            Self::Part { part, .. } => Some(*part),
            _ => None,
        }
    }

    /// Whether the mesh data may be edited with polygon tools. A part's mesh
    /// is a regenerated cache, so it is not.
    pub fn is_editable_mesh(&self) -> bool {
        matches!(self, Self::Mesh { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LightKind {
    Point,
    Sun,
    Spot,
    Area,
}

/// Outline of an area light. A disk with different width and height is an
/// ellipse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AreaShape {
    #[default]
    Rectangle,
    Disk,
}

/// A light object, with Blender's units. Point, spot and area `energy` is
/// radiant power in watts (a point light's intensity is energy / 4 pi W/sr);
/// sun `energy` is irradiance in W/m^2. Spot, sun and area lights shine along
/// the object's local -Y axis. Point and spot lights are spheres of `radius`.
/// Area lights span `width` along local X and `height` along local Z, scaled
/// by the object's scale, and emit from their -Y face only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Light {
    pub kind: LightKind,
    pub color: Vec3,
    pub energy: f32,
    pub radius: f32,
    /// Full cone angle of a spot light, in radians.
    pub spot_angle: f32,
    /// Fraction of the spot cone over which the edge fades, 0..1.
    #[serde(default = "default_spot_blend")]
    pub spot_blend: f32,
    #[serde(default)]
    pub shape: AreaShape,
    #[serde(default = "default_area_size")]
    pub width: f32,
    #[serde(default = "default_area_size")]
    pub height: f32,
    /// Angular diameter of the sun disk, in radians.
    #[serde(default = "default_sun_angle")]
    pub sun_angle: f32,
    /// Black-body temperature in kelvin when the color was chosen as one.
    /// `color` always holds the resulting RGB, which is what renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

fn default_spot_blend() -> f32 {
    0.15
}

fn default_area_size() -> f32 {
    1.0
}

fn default_sun_angle() -> f32 {
    // Blender's default, close to the real sun's 0.53 degrees.
    0.526_f32.to_radians()
}

impl Default for Light {
    fn default() -> Self {
        Self {
            kind: LightKind::Point,
            color: Vec3::ONE,
            energy: 1000.0,
            radius: 0.25,
            spot_angle: std::f32::consts::FRAC_PI_4,
            spot_blend: default_spot_blend(),
            shape: AreaShape::Rectangle,
            width: default_area_size(),
            height: default_area_size(),
            sun_angle: default_sun_angle(),
            temperature: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraData {
    pub projection: CameraProjection,
    pub focal_length_mm: f32,
    pub sensor_width_mm: f32,
    pub orthographic_scale: f32,
    pub near: f32,
    pub far: f32,
}

impl Default for CameraData {
    fn default() -> Self {
        Self {
            projection: CameraProjection::Perspective,
            focal_length_mm: 50.0,
            sensor_width_mm: 36.0,
            orthographic_scale: 10.0,
            near: 0.01,
            far: 10_000.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CameraProjection {
    Perspective,
    Orthographic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Object {
    pub id: u64,
    pub name: String,
    pub transform: Transform,
    #[serde(default)]
    pub parent: Option<u64>,
    /// Compensates a parent's world transform when parenting with "keep
    /// transform". Keeping this matrix avoids losing shear under non-uniform
    /// parent scale while the user-facing local transform remains decomposed.
    #[serde(default = "identity_matrix")]
    pub parent_inverse: Mat4,
    pub data: ObjectData,
    pub visible: bool,
    #[serde(default = "default_true")]
    pub selectable: bool,
    /// Whether Rendered, image renders and `solid render` include the
    /// object. Solid and Material Preview draw it either way, so a helper
    /// mesh or a reference board stays visible while modelling. Saved only
    /// when off, so files without render-hidden objects are unchanged.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub render_visible: bool,
    /// An object may be linked into more than one collection, as in Blender.
    pub collections: Vec<u64>,
    /// Evaluated modifier results; never saved.
    #[serde(skip)]
    pub(crate) modifier_cache: ModifierCache,
}

impl Object {
    pub fn kind(&self) -> &str {
        self.data.kind()
    }

    pub fn mesh_id(&self) -> Option<u64> {
        self.data.mesh_id()
    }

    pub fn part_id(&self) -> Option<u64> {
        self.data.part_id()
    }

    pub fn is_part(&self) -> bool {
        self.data.part_id().is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    pub id: u64,
    pub name: String,
    pub parent: Option<u64>,
    pub visible: bool,
}

/// What an image is drawn for. The viewport's Solid and Material Preview
/// modes draw every visible object; Rendered, image renders and
/// `solid render` also leave out objects whose `render_visible` is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pass {
    Viewport,
    Render,
}

/// A resolved render/edit view over a mesh object and its linked data blocks.
/// Consumers no longer need to know how the scene stores reusable data.
#[derive(Clone, Copy, Debug)]
pub struct MeshInstance<'a> {
    pub object: &'a Object,
    /// The mesh to draw, pick and export: the base mesh with the object's
    /// modifiers applied (identical to `base_mesh` without modifiers).
    pub mesh: &'a Mesh,
    /// The editable mesh data block before modifiers (Blender's cage).
    /// Edit-mode tools and element picking must use this one so vertex and
    /// face indices match the data they change.
    pub base_mesh: &'a Mesh,
    /// `mesh` again, with its identity and cached triangle tree.
    pub shared: &'a SharedMesh,
    pub material: &'a Material,
    pub world_transform: Mat4,
}

impl Deref for MeshInstance<'_> {
    type Target = Object;

    fn deref(&self) -> &Self::Target {
        self.object
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct World {
    pub color: Vec3,
    pub strength: f32,
    /// Where Rendered takes the world's light from: the constant `color`,
    /// a built-in studio, or the `hdri` panorama, each scaled by `strength`.
    #[serde(default)]
    pub source: WorldSource,
    /// Radiance `.hdr` panorama for [`WorldSource::Hdri`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdri: Option<std::path::PathBuf>,
    /// Rotation of an environment about +Y, in radians.
    #[serde(default)]
    pub rotation: f32,
}

impl Default for World {
    fn default() -> Self {
        Self {
            color: Vec3::new(0.48, 0.58, 0.72),
            strength: 0.35,
            source: WorldSource::Color,
            hdri: None,
            rotation: 0.0,
        }
    }
}

/// Document-owned render quality and display exposure. These settings travel
/// with a scene through saving, reopening, and undo/redo transactions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderPreferences {
    pub exposure: f32,
    pub max_samples: u32,
    pub max_bounces: u32,
    #[serde(default)]
    pub denoise: DenoiseSettings,
    /// Adaptive sampling: pixels stop once their estimated noise falls
    /// below this, as Cycles' noise threshold. 0 renders every sample.
    #[serde(default)]
    pub noise_threshold: f32,
    /// Largest contribution of bounced light per sample, as Cycles' Clamp
    /// Indirect. 0 disables clamping.
    #[serde(default = "crate::render_settings::default_indirect_clamp")]
    pub indirect_clamp: f32,
    #[serde(default = "ViewTransform::legacy")]
    pub view_transform: ViewTransform,
    /// Image render size in pixels.
    #[serde(default = "crate::render_settings::default_output_width")]
    pub output_width: u32,
    #[serde(default = "crate::render_settings::default_output_height")]
    pub output_height: u32,
    /// Where Render image and `solid render` (without `-o`) write, and in
    /// which format.
    #[serde(default)]
    pub output: RenderOutput,
}

impl Default for RenderPreferences {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            max_samples: 128,
            max_bounces: 8,
            denoise: DenoiseSettings::default(),
            noise_threshold: 0.03,
            indirect_clamp: crate::render_settings::default_indirect_clamp(),
            view_transform: ViewTransform::default(),
            output_width: crate::render_settings::default_output_width(),
            output_height: crate::render_settings::default_output_height(),
            output: RenderOutput::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseQuality {
    Fast,
    #[default]
    Balanced,
    High,
}

impl DenoiseQuality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast",
            Self::Balanced => "Balanced",
            Self::High => "High",
        }
    }
}

/// Denoising changes the displayed image, never the Monte Carlo estimator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DenoiseSettings {
    pub viewport: bool,
    pub render: bool,
    pub start_sample: u32,
    pub quality: DenoiseQuality,
    /// With `viewport`, filter progressive frames with the fast GPU
    /// denoiser until an Open Image Denoise pass is on screen. Browsers,
    /// without Open Image Denoise, show it alone.
    pub fast_preview: bool,
}

impl Default for DenoiseSettings {
    fn default() -> Self {
        Self {
            viewport: true,
            render: true,
            start_sample: 8,
            quality: DenoiseQuality::Balanced,
            fast_preview: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub objects: Vec<Object>,
    pub meshes: Vec<MeshData>,
    pub materials: Vec<MaterialData>,
    /// Parametric CAD part data blocks (file version 4 and later).
    #[serde(default)]
    pub parts: Vec<PartData>,
    pub collections: Vec<Collection>,
    pub root_collection: u64,
    pub camera: Camera,
    pub world: World,
    #[serde(default)]
    pub render: RenderPreferences,
    /// Playback settings and keyframe actions. Omitted from files that have
    /// none, so scenes without animation save exactly as before.
    #[serde(
        default,
        skip_serializing_if = "crate::animation::Animation::is_default"
    )]
    pub animation: crate::animation::Animation,
    /// What lengths are typed and shown in. Everything stored stays in
    /// metres. Files without it have always meant metres.
    #[serde(default = "Units::legacy", skip_serializing_if = "Units::is_legacy")]
    pub units: Units,
    /// Named sizes that formulas can use.
    #[serde(default, skip_serializing_if = "Parameters::is_empty")]
    pub parameters: Parameters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<SectionView>,
    pub next_id: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub object_id: u64,
    pub face: usize,
    /// World-space distance, independent of the incoming ray's length.
    pub distance: f32,
    pub position: Vec3,
}

#[derive(Serialize, Deserialize)]
struct SceneFile {
    format: String,
    version: u32,
    scene: serde_json::Value,
}

#[derive(Deserialize)]
struct LegacyScene {
    objects: Vec<LegacyObject>,
    camera: Camera,
    world: World,
    #[serde(default)]
    render: RenderPreferences,
    next_id: u64,
}

#[derive(Deserialize)]
struct LegacyObject {
    id: u64,
    name: String,
    mesh: Mesh,
    transform: Transform,
    material: Material,
    visible: bool,
}

/// Version 4 added CAD parts (`Scene::parts` and `ObjectData::Part`). Version
/// 5 added what a build that only knows 4 would drop without a word when it
/// saved: sketch constraints and dimensions, formulas, parameters, units, the
/// section view, and features after the first seven.
const FILE_VERSION: u32 = 5;
/// Most CAD part data blocks in one scene.
pub const MAX_SCENE_PARTS: usize = 10_000;

impl Default for Scene {
    fn default() -> Self {
        let mut scene = Self::empty();
        let torus = scene.add(Primitive::Torus);
        {
            let object = scene.object_mut(torus).unwrap();
            object.name = "Torus".into();
            object.transform.translation = Vec3::new(-0.75, 1.12, 0.0);
            object.transform.rotation = Vec3::new(1.22, 0.0, -0.23);
        }
        *scene.object_material_mut(torus).unwrap() = Material {
            base_color: Vec3::new(0.035, 0.46, 0.38),
            base_metalness: 0.45,
            specular_roughness: 0.24,
            ..Material::default()
        };

        let sphere = scene.add(Primitive::Sphere);
        {
            let object = scene.object_mut(sphere).unwrap();
            object.transform.translation = Vec3::new(1.05, 0.61, 0.6);
            object.transform.scale = Vec3::splat(0.6);
        }
        *scene.object_material_mut(sphere).unwrap() = Material {
            base_color: Vec3::new(0.72, 0.50, 0.30),
            base_metalness: 0.72,
            specular_roughness: 0.19,
            ..Material::default()
        };

        let cube = scene.add(Primitive::Cube);
        scene.object_mesh_mut(cube).unwrap().subdivide();
        scene.object_mesh_mut(cube).unwrap().subdivide();
        {
            let object = scene.object_mut(cube).unwrap();
            object.name = "Rounded cube".into();
            object.transform.translation = Vec3::new(1.0, 0.59, -1.0);
            object.transform.scale = Vec3::splat(0.8);
            object.transform.rotation.y = 0.22;
        }
        let material = scene.object_material_mut(cube).unwrap();
        material.base_color = Vec3::new(0.61, 0.65, 0.71);
        material.specular_roughness = 0.28;

        let platform = scene.add(Primitive::Cube);
        {
            let object = scene.object_mut(platform).unwrap();
            object.name = "Studio plinth".into();
            object.transform.translation = Vec3::new(0.0, -0.15, 0.0);
            object.transform.scale = Vec3::new(3.4, 0.15, 2.6);
        }
        let material = scene.object_material_mut(platform).unwrap();
        material.base_color = Vec3::new(0.16, 0.18, 0.22);
        material.specular_roughness = 0.55;

        let light = scene.add(Primitive::Plane);
        {
            let object = scene.object_mut(light).unwrap();
            object.name = "Key · area light".into();
            object.transform.translation = Vec3::new(-2.0, 5.0, 2.0);
            object.transform.rotation.x = std::f32::consts::PI;
            object.transform.scale = Vec3::new(1.6, 1.0, 1.25);
        }
        let material = scene.object_material_mut(light).unwrap();
        material.base_color = Vec3::ONE;
        material.set_emission(Vec3::new(12.0, 10.5, 9.0));
        scene
    }
}

impl Scene {
    /// A valid scene with an empty root collection and no objects or data.
    pub fn empty() -> Self {
        Self {
            objects: Vec::new(),
            meshes: Vec::new(),
            materials: Vec::new(),
            parts: Vec::new(),
            collections: vec![Collection {
                id: 1,
                name: "Scene Collection".into(),
                parent: None,
                visible: true,
            }],
            root_collection: 1,
            camera: Camera::default(),
            world: World::default(),
            render: RenderPreferences::default(),
            animation: Default::default(),
            units: Units::legacy(),
            parameters: Parameters::default(),
            section: None,
            next_id: 2,
        }
    }

    /// An empty scene in the units new documents start with.
    pub fn new_document() -> Self {
        Self {
            units: Units::new_document(),
            ..Self::empty()
        }
    }

    pub fn add(&mut self, primitive: Primitive) -> u64 {
        self.add_mesh_object(primitive.label(), Mesh::primitive(primitive))
    }

    fn add_mesh_object(&mut self, name: impl Into<String>, mesh: Mesh) -> u64 {
        let name = name.into();
        let mesh_id = self.allocate_id();
        let material_id = self.allocate_id();
        let id = self.allocate_id();
        self.meshes.push(MeshData {
            id: mesh_id,
            name: self.unique_mesh_name(&name),
            mesh: mesh.into(),
        });
        self.materials.push(MaterialData {
            id: material_id,
            name: self.unique_material_name("Material"),
            material: Material::default(),
        });
        self.objects.push(Object {
            id,
            name: self.unique_object_name(&name),
            transform: Transform::default(),
            parent: None,
            parent_inverse: Mat4::IDENTITY,
            data: ObjectData::Mesh {
                mesh: mesh_id,
                materials: vec![material_id],
                modifiers: Vec::new(),
            },
            visible: true,
            selectable: true,
            render_visible: true,
            collections: vec![self.root_collection],
            modifier_cache: ModifierCache::default(),
        });
        id
    }

    /// Add mesh data without creating an object. This is the low-level path for
    /// importers, generators and procedural tools that want to instance it later.
    pub fn create_mesh_data(
        &mut self,
        name: impl Into<String>,
        mesh: impl Into<SharedMesh>,
    ) -> Result<u64> {
        let mesh = mesh.into();
        mesh.validate().context("Invalid mesh data")?;
        ensure!(self.meshes.len() < 10_000, "Scene exceeds 10,000 meshes");
        let vertices: usize = self
            .meshes
            .iter()
            .map(|data| data.mesh.positions.len())
            .sum();
        let faces: usize = self.meshes.iter().map(|data| data.mesh.faces.len()).sum();
        ensure!(
            vertices + mesh.positions.len() <= 5_000_000 && faces + mesh.faces.len() <= 5_000_000,
            "Scene exceeds five million vertices or faces"
        );
        let name = name.into();
        ensure!(valid_name(&name), "Invalid mesh data-block name");
        let id = self.allocate_id();
        self.meshes.push(MeshData {
            id,
            name: self.unique_mesh_name(&name),
            mesh,
        });
        Ok(id)
    }

    /// Add material data without assigning it to an object.
    pub fn create_material_data(
        &mut self,
        name: impl Into<String>,
        material: Material,
    ) -> Result<u64> {
        validate_material(&material)?;
        let texture_bytes: usize = self
            .materials
            .iter()
            .map(|data| &data.material)
            .chain(std::iter::once(&material))
            .flat_map(|material| material.textures.iter().flatten())
            .map(|image| image.rgba.len())
            .sum();
        ensure!(
            texture_bytes <= crate::MAX_SCENE_TEXTURE_BYTES,
            "Scene textures exceed 64 MiB"
        );
        let codes: BTreeSet<_> = self
            .materials
            .iter()
            .map(|data| &data.material)
            .chain(std::iter::once(&material))
            .filter(|material| material.shader == crate::ShaderKind::Custom)
            .map(|material| (material.custom_language, &material.custom_code))
            .collect();
        ensure!(codes.len() <= 32, "Scene exceeds 32 unique custom shaders");
        ensure!(
            self.materials.len() < 100_000,
            "Scene exceeds 100,000 materials"
        );
        let name = name.into();
        ensure!(valid_name(&name), "Invalid material data-block name");
        let id = self.allocate_id();
        self.materials.push(MaterialData {
            id,
            name: self.unique_material_name(&name),
            material,
        });
        Ok(id)
    }

    /// Create an object that instances existing mesh and material data blocks.
    pub fn instantiate_mesh(
        &mut self,
        name: impl Into<String>,
        mesh: u64,
        materials: Vec<u64>,
    ) -> Result<u64> {
        ensure!(self.mesh(mesh).is_some(), "Mesh data does not exist");
        ensure!(
            !materials.is_empty() && materials.iter().all(|id| self.material(*id).is_some()),
            "At least one valid material is required"
        );
        ensure!(self.objects.len() < 10_000, "Scene exceeds 10,000 objects");
        self.add_object(
            name,
            ObjectData::Mesh {
                mesh,
                materials,
                modifiers: Vec::new(),
            },
        )
    }

    pub fn add_empty(&mut self, name: impl Into<String>) -> Result<u64> {
        self.add_object(name, ObjectData::Empty { display_size: 1.0 })
    }

    pub fn add_light(&mut self, name: impl Into<String>, light: Light) -> Result<u64> {
        self.add_object(name, ObjectData::Light { light })
    }

    pub fn add_camera(&mut self, name: impl Into<String>, camera: CameraData) -> Result<u64> {
        self.add_object(name, ObjectData::Camera { camera })
    }

    pub fn add_sketch(&mut self, name: impl Into<String>, sketch: Sketch) -> Result<u64> {
        self.add_object(name, ObjectData::Sketch { sketch })
    }

    pub fn object_sketch(&self, object_id: u64) -> Option<&Sketch> {
        match &self.object(object_id)?.data {
            ObjectData::Sketch { sketch } => Some(sketch),
            _ => None,
        }
    }

    pub fn object_sketch_mut(&mut self, object_id: u64) -> Option<&mut Sketch> {
        match &mut self.object_mut(object_id)?.data {
            ObjectData::Sketch { sketch } => Some(sketch),
            _ => None,
        }
    }

    pub fn add_object(&mut self, name: impl Into<String>, data: ObjectData) -> Result<u64> {
        let name = name.into();
        ensure!(self.objects.len() < 10_000, "Scene exceeds 10,000 objects");
        ensure!(valid_name(&name), "Invalid object name");
        match &data {
            ObjectData::Mesh {
                mesh,
                materials,
                modifiers,
            } => {
                ensure!(self.mesh(*mesh).is_some(), "Mesh data does not exist");
                ensure!(
                    !materials.is_empty()
                        && materials.len() <= 256
                        && materials.iter().all(|id| self.material(*id).is_some()),
                    "One to 256 valid materials are required"
                );
                validate_modifiers(modifiers)?;
            }
            ObjectData::Empty { display_size } => ensure!(
                display_size.is_finite() && (0.0001..=1.0e6).contains(display_size),
                "Invalid empty display size"
            ),
            ObjectData::Light { light } => validate_light(light)?,
            ObjectData::Camera { camera } => validate_camera_data(camera)?,
            ObjectData::Sketch { sketch } => sketch.validate()?,
            ObjectData::Part {
                part,
                mesh,
                materials,
            } => {
                ensure!(self.part(*part).is_some(), "Part data does not exist");
                ensure!(
                    mesh.is_none_or(|mesh| self.mesh(mesh).is_some()),
                    "Mesh data does not exist"
                );
                ensure!(
                    !materials.is_empty()
                        && materials.len() <= 256
                        && materials.iter().all(|id| self.material(*id).is_some()),
                    "One to 256 valid materials are required"
                );
            }
            ObjectData::Custom { kind, properties } => {
                ensure!(valid_name(kind), "Invalid custom object type");
                ensure!(
                    properties.len() <= 1024,
                    "Custom object has too many properties"
                );
            }
        }
        let id = self.allocate_id();
        self.objects.push(Object {
            id,
            name: self.unique_object_name(&name),
            transform: Transform::default(),
            parent: None,
            parent_inverse: Mat4::IDENTITY,
            data,
            visible: true,
            selectable: true,
            render_visible: true,
            collections: vec![self.root_collection],
            modifier_cache: ModifierCache::default(),
        });
        Ok(id)
    }

    pub fn object(&self, id: u64) -> Option<&Object> {
        let index = id_index(&self.objects, id, |object| object.id)?;
        self.objects.get(index)
    }
    pub fn object_mut(&mut self, id: u64) -> Option<&mut Object> {
        let index = id_index(&self.objects, id, |object| object.id)?;
        self.prune_modifier_caches();
        self.objects.get_mut(index)
    }

    pub fn mesh(&self, id: u64) -> Option<&MeshData> {
        let index = id_index(&self.meshes, id, |mesh| mesh.id)?;
        self.meshes.get(index)
    }

    pub fn mesh_mut(&mut self, id: u64) -> Option<&mut MeshData> {
        let index = id_index(&self.meshes, id, |mesh| mesh.id)?;
        self.prune_modifier_caches();
        self.meshes.get_mut(index)
    }

    pub fn material(&self, id: u64) -> Option<&MaterialData> {
        let index = id_index(&self.materials, id, |material| material.id)?;
        self.materials.get(index)
    }

    pub fn material_mut(&mut self, id: u64) -> Option<&mut MaterialData> {
        let index = id_index(&self.materials, id, |material| material.id)?;
        self.materials.get_mut(index)
    }

    pub fn collection(&self, id: u64) -> Option<&Collection> {
        let index = id_index(&self.collections, id, |collection| collection.id)?;
        self.collections.get(index)
    }

    pub fn collection_mut(&mut self, id: u64) -> Option<&mut Collection> {
        let index = id_index(&self.collections, id, |collection| collection.id)?;
        self.collections.get_mut(index)
    }

    pub fn object_mesh(&self, object_id: u64) -> Option<&Mesh> {
        self.object_shared_mesh(object_id).map(|mesh| &**mesh)
    }

    /// [`Scene::object_mesh`] with its identity and cached derived data.
    pub fn object_shared_mesh(&self, object_id: u64) -> Option<&SharedMesh> {
        let mesh_id = self.object(object_id)?.mesh_id()?;
        Some(&self.mesh(mesh_id)?.mesh)
    }

    /// Editable mesh data of a mesh object. CAD parts return `None`: their
    /// mesh is a regenerated cache that polygon tools must not change.
    pub fn object_mesh_mut(&mut self, object_id: u64) -> Option<&mut Mesh> {
        let object = self.object(object_id)?;
        if !object.data.is_editable_mesh() {
            return None;
        }
        let mesh_id = object.mesh_id()?;
        Some(&mut self.mesh_mut(mesh_id)?.mesh)
    }

    pub fn part(&self, id: u64) -> Option<&PartData> {
        let index = id_index(&self.parts, id, |part| part.id)?;
        self.parts.get(index)
    }

    pub fn part_mut(&mut self, id: u64) -> Option<&mut PartData> {
        let index = id_index(&self.parts, id, |part| part.id)?;
        self.parts.get_mut(index)
    }

    /// The part data of a CAD part object.
    pub fn object_part(&self, object_id: u64) -> Option<&PartData> {
        self.part(self.object(object_id)?.part_id()?)
    }

    pub fn object_part_mut(&mut self, object_id: u64) -> Option<&mut PartData> {
        let part = self.object(object_id)?.part_id()?;
        self.part_mut(part)
    }

    pub fn part_users(&self, part_id: u64) -> usize {
        self.objects
            .iter()
            .filter(|object| object.part_id() == Some(part_id))
            .count()
    }

    /// Add a part data block without an object. The block's id and name are
    /// assigned here; its stamp is refreshed.
    pub fn create_part_data(&mut self, mut part: PartData) -> Result<u64> {
        ensure!(
            self.parts.len() < MAX_SCENE_PARTS,
            "Scene exceeds {MAX_SCENE_PARTS} parts"
        );
        part.restamp();
        part.validate()?;
        let id = self.allocate_id();
        part.id = id;
        part.name = unique_name(&part.name, self.parts.iter().map(|p| p.name.as_str()));
        self.parts.push(part);
        Ok(id)
    }

    /// Add a CAD part object with a new material. Its tessellation arrives
    /// later through [`Scene::set_part_tessellation`]; until then the object
    /// has no mesh and does not render.
    pub fn add_part(&mut self, name: impl Into<String>, part: PartData) -> Result<u64> {
        let name = name.into();
        ensure!(valid_name(&name), "Invalid object name");
        ensure!(self.objects.len() < 10_000, "Scene exceeds 10,000 objects");
        let mut candidate = self.clone();
        let part = candidate.create_part_data(PartData {
            name: name.clone(),
            ..part
        })?;
        let material = candidate.create_material_data("Material", Material::default())?;
        let id = candidate.add_object(
            name,
            ObjectData::Part {
                part,
                mesh: None,
                materials: vec![material],
            },
        )?;
        *self = candidate;
        Ok(id)
    }

    /// Record that regenerating content `stamp` of `part_id` produced no
    /// usable result. The cached tessellation and its evaluation are kept;
    /// the failure is session state (`PartData::failed`), so it stops
    /// resubmission now and is retried after reopening. Returns false for
    /// stale stamps.
    pub fn mark_part_failed(
        &mut self,
        part_id: u64,
        stamp: u64,
        issues: Vec<crate::FeatureIssue>,
    ) -> bool {
        match self.part_mut(part_id) {
            Some(part) if part.stamp == stamp => {
                part.failed = Some(PartEvaluation::new(stamp, issues));
                true
            }
            _ => false,
        }
    }

    /// Install a regenerated tessellation for every object of `part_id`, if
    /// the part still has content `stamp`. `None` means the history produced
    /// no body, and the objects stop rendering. Returns `Ok(false)` for stale
    /// results, which callers drop. The cache is not an undoable edit; undo
    /// restores whichever cache the earlier scene held and the stamp check
    /// then requests a fresh regeneration if needed.
    pub fn set_part_tessellation(
        &mut self,
        part_id: u64,
        stamp: u64,
        mesh: Option<Mesh>,
        issues: Vec<crate::FeatureIssue>,
    ) -> Result<bool> {
        self.set_shared_part_tessellation(part_id, stamp, mesh.map(SharedMesh::new), issues)
    }

    /// [`Scene::set_part_tessellation`] for a mesh that was validated and
    /// indexed before it reached the thread that edits the scene.
    pub fn set_shared_part_tessellation(
        &mut self,
        part_id: u64,
        stamp: u64,
        mesh: Option<SharedMesh>,
        issues: Vec<crate::FeatureIssue>,
    ) -> Result<bool> {
        let Some(part) = self.part(part_id) else {
            return Ok(false);
        };
        if part.stamp != stamp {
            return Ok(false);
        }
        let users: Vec<u64> = self
            .objects
            .iter()
            .filter(|object| object.part_id() == Some(part_id))
            .map(|object| object.id)
            .collect();
        if mesh.is_none() {
            // The history produced no body: show nothing.
            for id in &users {
                if let Some(ObjectData::Part { mesh, .. }) =
                    self.object_mut(*id).map(|object| &mut object.data)
                {
                    *mesh = None;
                }
            }
        }
        if let Some(mesh) = mesh {
            mesh.validate().context("Invalid part tessellation")?;
            let mut existing: Vec<u64> = users
                .iter()
                .filter_map(|id| self.object(*id).and_then(Object::mesh_id))
                .collect();
            existing.sort_unstable();
            existing.dedup();
            let vertices: usize = self
                .meshes
                .iter()
                .filter(|data| !existing.contains(&data.id))
                .map(|data| data.mesh.positions.len())
                .sum();
            let faces: usize = self
                .meshes
                .iter()
                .filter(|data| !existing.contains(&data.id))
                .map(|data| data.mesh.faces.len())
                .sum();
            ensure!(
                vertices + mesh.positions.len() <= 5_000_000
                    && faces + mesh.faces.len() <= 5_000_000,
                "Part tessellation would exceed five million scene vertices or faces"
            );
            let target = match existing.first() {
                Some(&id) => {
                    self.mesh_mut(id).unwrap().mesh = mesh;
                    id
                }
                None => {
                    let name = self.part(part_id).unwrap().name.clone();
                    self.create_mesh_data(name, mesh)?
                }
            };
            for id in users {
                if let Some(ObjectData::Part { mesh, .. }) =
                    self.object_mut(id).map(|object| &mut object.data)
                {
                    *mesh = Some(target);
                }
            }
        }
        let part = self.part_mut(part_id).unwrap();
        part.evaluated = Some(PartEvaluation::new(stamp, issues));
        part.failed = None;
        Ok(true)
    }

    pub fn object_material(&self, object_id: u64) -> Option<&Material> {
        let material_id = self.object(object_id)?.data.material_ids().first()?;
        Some(&self.material(*material_id)?.material)
    }

    pub fn object_material_mut(&mut self, object_id: u64) -> Option<&mut Material> {
        let material_id = *self.object(object_id)?.data.material_ids().first()?;
        Some(&mut self.material_mut(material_id)?.material)
    }

    pub fn mesh_users(&self, mesh_id: u64) -> usize {
        self.objects
            .iter()
            .filter(|object| object.mesh_id() == Some(mesh_id))
            .count()
    }

    pub fn material_users(&self, material_id: u64) -> usize {
        self.objects
            .iter()
            .filter(|object| object.data.material_ids().contains(&material_id))
            .count()
    }

    pub fn assign_mesh_data(&mut self, object_id: u64, mesh_id: u64) -> Result<()> {
        ensure!(self.mesh(mesh_id).is_some(), "Mesh data does not exist");
        let object = self
            .object_mut(object_id)
            .context("Object does not exist")?;
        let ObjectData::Mesh { mesh, .. } = &mut object.data else {
            anyhow::bail!("Object is not a mesh");
        };
        *mesh = mesh_id;
        Ok(())
    }

    pub fn assign_material(&mut self, object_id: u64, slot: usize, material_id: u64) -> Result<()> {
        ensure!(
            self.material(material_id).is_some(),
            "Material data does not exist"
        );
        let object = self
            .object_mut(object_id)
            .context("Object does not exist")?;
        let Some(materials) = object.data.material_ids_mut() else {
            anyhow::bail!("Object has no material slots");
        };
        let target = materials
            .get_mut(slot)
            .context("Material slot does not exist")?;
        *target = material_id;
        Ok(())
    }

    pub fn add_material_slot(&mut self, object_id: u64, material_id: u64) -> Result<usize> {
        ensure!(
            self.material(material_id).is_some(),
            "Material data does not exist"
        );
        let object = self
            .object_mut(object_id)
            .context("Object does not exist")?;
        let Some(materials) = object.data.material_ids_mut() else {
            anyhow::bail!("Object has no material slots");
        };
        ensure!(materials.len() < 256, "Object exceeds 256 material slots");
        materials.push(material_id);
        Ok(materials.len() - 1)
    }

    /// Give one object a private copy of linked mesh data before a local edit.
    pub fn make_mesh_single_user(&mut self, object_id: u64) -> Result<u64> {
        let mesh_id = self
            .object(object_id)
            .and_then(Object::mesh_id)
            .context("Object is not a mesh")?;
        if self.mesh_users(mesh_id) <= 1 {
            return Ok(mesh_id);
        }
        let source = self.mesh(mesh_id).unwrap().clone();
        let new_id = self.create_mesh_data(source.name, source.mesh)?;
        let object = self.object_mut(object_id).unwrap();
        if let ObjectData::Mesh { mesh, .. } = &mut object.data {
            *mesh = new_id;
        }
        Ok(new_id)
    }

    /// Give one object's material slot a private copy before a local edit.
    pub fn make_material_single_user(&mut self, object_id: u64, slot: usize) -> Result<u64> {
        let material_id = *self
            .object(object_id)
            .context("Object does not exist")?
            .data
            .material_ids()
            .get(slot)
            .context("Material slot does not exist")?;
        if self.material_users(material_id) <= 1 {
            return Ok(material_id);
        }
        let source = self.material(material_id).unwrap().clone();
        let new_id = self.create_material_data(source.name, source.material)?;
        let object = self.object_mut(object_id).unwrap();
        if let Some(materials) = object.data.material_ids_mut() {
            materials[slot] = new_id;
        }
        // Set Material nodes follow the slot unless another slot still
        // holds the shared material.
        let shared = object.data.material_ids().contains(&material_id);
        if let ObjectData::Mesh { modifiers, .. } = &mut object.data
            && !shared
        {
            for modifier in modifiers.iter_mut() {
                modifier.kind.replace_material(material_id, new_id);
            }
        }
        Ok(new_id)
    }

    /// The object's resolved mesh, material and world transform, with its
    /// modifier stack evaluated for the viewport (see
    /// [`Scene::mesh_instance_for`] for render evaluation and
    /// [`Scene::cage_instance`] for edit tools).
    pub fn mesh_instance(&self, id: u64) -> Option<MeshInstance<'_>> {
        self.mesh_instance_for(id, crate::EvalMode::Viewport)
    }

    pub fn mesh_instances(&self) -> impl Iterator<Item = MeshInstance<'_>> + '_ {
        self.objects
            .iter()
            .filter_map(|object| self.mesh_instance(object.id))
    }

    pub fn world_transform(&self, id: u64) -> Option<Mat4> {
        let mut current = Some(id);
        let mut matrix = Mat4::IDENTITY;
        let mut visited = BTreeSet::new();
        while let Some(object_id) = current {
            if !visited.insert(object_id) {
                return None;
            }
            let object = self.object(object_id)?;
            let local = object.parent_inverse * object.transform.matrix();
            matrix = local * matrix;
            current = object.parent;
        }
        Some(matrix)
    }

    pub fn is_effectively_visible(&self, id: u64) -> bool {
        let Some(object) = self.object(id) else {
            return false;
        };
        let mut current = Some(id);
        let mut visited = BTreeSet::new();
        while let Some(object_id) = current {
            let Some(object) = self.object(object_id) else {
                return false;
            };
            if !visited.insert(object_id) || !object.visible {
                return false;
            }
            current = object.parent;
        }
        object.collections.iter().any(|&collection_id| {
            let mut current = Some(collection_id);
            let mut visited = BTreeSet::new();
            while let Some(id) = current {
                let Some(collection) = self.collection(id) else {
                    return false;
                };
                if !visited.insert(id) || !collection.visible {
                    return false;
                }
                current = collection.parent;
            }
            true
        })
    }

    /// Whether `pass` draws object `id`: visible in the viewport, and for
    /// the render pass also switched on for rendering.
    pub fn is_drawn(&self, id: u64, pass: Pass) -> bool {
        self.is_effectively_visible(id)
            && (pass == Pass::Viewport
                || self.object(id).is_some_and(|object| object.render_visible))
    }

    /// Whether any object is hidden from renders while shown in the viewport.
    pub fn has_render_hidden(&self) -> bool {
        self.objects.iter().any(|object| !object.render_visible)
    }

    pub fn set_parent(&mut self, child: u64, parent: Option<u64>, keep_world: bool) -> Result<()> {
        ensure!(self.object(child).is_some(), "Child object does not exist");
        if let Some(parent) = parent {
            ensure!(
                self.object(parent).is_some(),
                "Parent object does not exist"
            );
            ensure!(parent != child, "An object cannot parent itself");
            let mut current = Some(parent);
            while let Some(id) = current {
                ensure!(id != child, "Parenting would create a cycle");
                current = self.object(id).and_then(|object| object.parent);
            }
        }
        let (local, parent_inverse) = if keep_world {
            let child_world = self
                .world_transform(child)
                .context("Invalid child hierarchy")?;
            let parent_world = parent
                .map(|parent| {
                    self.world_transform(parent)
                        .context("Invalid parent hierarchy")
                })
                .transpose()?
                .unwrap_or(Mat4::IDENTITY);
            let local = self.object(child).unwrap().transform;
            (
                local,
                parent_world.inverse() * child_world * local.matrix().inverse(),
            )
        } else {
            (self.object(child).unwrap().transform, Mat4::IDENTITY)
        };
        ensure!(
            parent_inverse.is_finite() && parent_inverse.determinant().abs() >= 1.0e-12,
            "Could not preserve an invertible parent transform"
        );
        let object = self.object_mut(child).unwrap();
        object.parent = parent;
        object.transform = local;
        object.parent_inverse = parent_inverse;
        Ok(())
    }

    pub fn add_collection(&mut self, name: impl Into<String>, parent: Option<u64>) -> Result<u64> {
        let parent = parent.unwrap_or(self.root_collection);
        ensure!(
            self.collection(parent).is_some(),
            "Parent collection does not exist"
        );
        let name = name.into();
        let id = self.allocate_id();
        self.collections.push(Collection {
            id,
            name: self.unique_collection_name(&name),
            parent: Some(parent),
            visible: true,
        });
        Ok(id)
    }

    pub fn set_collection_parent(&mut self, child: u64, parent: u64) -> Result<()> {
        ensure!(
            child != self.root_collection,
            "Root collection cannot be parented"
        );
        ensure!(child != parent, "A collection cannot parent itself");
        ensure!(
            self.collection(child).is_some(),
            "Collection does not exist"
        );
        ensure!(
            self.collection(parent).is_some(),
            "Parent collection does not exist"
        );
        let mut current = Some(parent);
        while let Some(id) = current {
            ensure!(id != child, "Parenting would create a collection cycle");
            current = self.collection(id).and_then(|collection| collection.parent);
        }
        self.collection_mut(child).unwrap().parent = Some(parent);
        Ok(())
    }

    /// Remove a non-root collection while preserving its objects and children
    /// by linking them to the removed collection's parent.
    pub fn remove_collection(&mut self, id: u64) -> Result<()> {
        ensure!(
            id != self.root_collection,
            "Root collection cannot be removed"
        );
        let parent = self
            .collection(id)
            .context("Collection does not exist")?
            .parent
            .unwrap_or(self.root_collection);
        for object in &mut self.objects {
            if object.collections.contains(&id) {
                object.collections.retain(|collection| *collection != id);
                if !object.collections.contains(&parent) {
                    object.collections.push(parent);
                }
            }
        }
        for collection in &mut self.collections {
            if collection.parent == Some(id) {
                collection.parent = Some(parent);
            }
        }
        self.collections.retain(|collection| collection.id != id);
        Ok(())
    }

    pub fn link_object(&mut self, object_id: u64, collection_id: u64) -> Result<()> {
        ensure!(
            self.collection(collection_id).is_some(),
            "Collection does not exist"
        );
        let object = self
            .object_mut(object_id)
            .context("Object does not exist")?;
        if !object.collections.contains(&collection_id) {
            object.collections.push(collection_id);
        }
        Ok(())
    }

    pub fn unlink_object(&mut self, object_id: u64, collection_id: u64) -> Result<()> {
        let root = self.root_collection;
        let object = self
            .object_mut(object_id)
            .context("Object does not exist")?;
        object.collections.retain(|&id| id != collection_id);
        if object.collections.is_empty() {
            object.collections.push(root);
        }
        Ok(())
    }
    pub fn remove(&mut self, id: u64) {
        let children: Vec<_> = self
            .objects
            .iter()
            .filter(|object| object.parent == Some(id))
            .filter_map(|object| {
                self.world_transform(object.id)
                    .map(|world| (object.id, world))
            })
            .collect();
        self.objects.retain(|o| o.id != id);
        self.forget_modifier_references(id);
        self.animation.forget_object(id);
        for (child, world) in children {
            if let Some(object) = self.object_mut(child) {
                object.parent = None;
                object.parent_inverse = world * object.transform.matrix().inverse();
            }
        }
    }

    pub fn duplicate(&mut self, id: u64) -> Option<u64> {
        self.duplicate_impl(id, false)
    }

    /// Duplicate only the object, sharing its data blocks like Blender's
    /// linked duplicate. Editing the mesh or material updates every instance.
    pub fn duplicate_linked(&mut self, id: u64) -> Option<u64> {
        self.duplicate_impl(id, true)
    }

    fn duplicate_impl(&mut self, id: u64, linked: bool) -> Option<u64> {
        let mut object = self.object(id)?.clone();
        if !linked {
            if let ObjectData::Part { part, .. } = &mut object.data {
                // A full duplicate owns its feature history.
                let mut source = self.part(*part)?.clone();
                let part_id = self.allocate_id();
                source.id = part_id;
                source.name = unique_name(&source.name, self.parts.iter().map(|p| p.name.as_str()));
                self.parts.push(source);
                *part = part_id;
            }
            let mesh = match &mut object.data {
                ObjectData::Mesh { mesh, .. } => Some(mesh),
                ObjectData::Part { mesh, .. } => mesh.as_mut(),
                _ => None,
            };
            if let Some(mesh) = mesh {
                let source_mesh = self.mesh(*mesh)?.clone();
                let mesh_id = self.allocate_id();
                self.meshes.push(MeshData {
                    id: mesh_id,
                    name: self.unique_mesh_name(&source_mesh.name),
                    mesh: source_mesh.mesh,
                });
                *mesh = mesh_id;
            }
            let source_materials: Vec<_> = object
                .data
                .material_ids()
                .iter()
                .filter_map(|id| self.material(*id).cloned())
                .collect();
            let mut copies = Vec::new();
            if let Some(materials) = object.data.material_ids_mut() {
                materials.clear();
                for source in source_materials {
                    let material_id = self.allocate_id();
                    copies.push((source.id, material_id));
                    self.materials.push(MaterialData {
                        id: material_id,
                        name: self.unique_material_name(&source.name),
                        material: source.material,
                    });
                    materials.push(material_id);
                }
            }
            // Set Material nodes follow their slots to the copies.
            if let ObjectData::Mesh { modifiers, .. } = &mut object.data {
                for (from, to) in copies {
                    for modifier in modifiers.iter_mut() {
                        modifier.kind.replace_material(from, to);
                    }
                }
            }
        }
        let new_id = self.allocate_id();
        object.id = new_id;
        object.name = self.unique_object_name(&object.name);
        object.transform.translation += Vec3::new(0.4, 0.0, 0.4);
        self.objects.push(object);
        self.animation.copy_object(id, new_id);
        Some(new_id)
    }

    /// Remove mesh and material blocks that no object references, and part
    /// blocks without objects. Returns the removed mesh and material counts.
    pub fn purge_orphans(&mut self) -> (usize, usize) {
        let parts: BTreeSet<_> = self.objects.iter().filter_map(Object::part_id).collect();
        self.parts.retain(|part| parts.contains(&part.id));
        let meshes: BTreeSet<_> = self.objects.iter().filter_map(Object::mesh_id).collect();
        let materials: BTreeSet<_> = self
            .objects
            .iter()
            .flat_map(|object| object.data.material_ids().iter().copied())
            .collect();
        let before_meshes = self.meshes.len();
        let before_materials = self.materials.len();
        self.meshes.retain(|mesh| meshes.contains(&mesh.id));
        self.materials
            .retain(|material| materials.contains(&material.id));
        (
            before_meshes - self.meshes.len(),
            before_materials - self.materials.len(),
        )
    }

    pub fn pick(&self, ray: Ray) -> Option<Hit> {
        self.pick_filtered(ray, true)
    }

    /// Closest visible surface, including objects locked against selection.
    pub fn pick_surface(&self, ray: Ray) -> Option<Hit> {
        self.pick_filtered(ray, false)
    }

    fn pick_filtered(&self, ray: Ray, selectable_only: bool) -> Option<Hit> {
        if !ray.origin.is_finite() || !ray.direction.is_finite() {
            return None;
        }
        let direction = ray.direction.normalize_or_zero();
        if direction == Vec3::ZERO {
            return None;
        }
        let mut closest: Option<Hit> = None;
        for instance in self.mesh_instances().filter(|instance| {
            (!selectable_only || instance.selectable) && self.is_effectively_visible(instance.id)
        }) {
            let object = instance.object;
            let matrix = instance.world_transform;
            if !matrix.is_finite() || matrix.determinant() == 0.0 {
                continue;
            }
            let inverse = matrix.inverse();
            if !inverse.is_finite() {
                continue;
            }
            let origin = inverse.transform_point3(ray.origin);
            // Keep this direction unnormalized: t remains world-space distance
            // under non-uniform object scaling.
            let local_direction = inverse.transform_vector3(direction);
            if !ray_intersects_mesh_bounds(origin, local_direction, instance.mesh) {
                continue;
            }
            for (triangle, face) in instance.mesh.triangles_with_faces() {
                let a = instance.mesh.positions[triangle[0] as usize];
                let b = instance.mesh.positions[triangle[1] as usize];
                let c = instance.mesh.positions[triangle[2] as usize];
                if let Some(distance) = intersect_triangle(origin, local_direction, a, b, c)
                    && closest.is_none_or(|hit| distance < hit.distance)
                {
                    closest = Some(Hit {
                        object_id: object.id,
                        face,
                        distance,
                        position: ray.origin + direction * distance,
                    });
                }
            }
        }
        closest
    }

    pub fn bounds(&self, id: u64) -> Option<(Vec3, f32)> {
        let instance = self.mesh_instance(id)?;
        if instance.mesh.positions.is_empty() {
            return None;
        }
        let matrix = instance.world_transform;
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for point in &instance.mesh.positions {
            let point = matrix.transform_point3(*point);
            min = min.min(point);
            max = max.max(point);
        }
        let center = (min + max) * 0.5;
        let radius = instance
            .mesh
            .positions
            .iter()
            .map(|p| matrix.transform_point3(*p).distance(center))
            .fold(0.0_f32, f32::max);
        Some((center, radius.max(0.001)))
    }

    /// A sphere around the [`Scene::bounds`] of every object in `ids` that
    /// has geometry, for framing a group such as an import.
    pub fn bounds_of(&self, ids: &[u64]) -> Option<(Vec3, f32)> {
        let spheres: Vec<(Vec3, f32)> = ids.iter().filter_map(|id| self.bounds(*id)).collect();
        if let [only] = spheres[..] {
            return Some(only);
        }
        let min = spheres
            .iter()
            .map(|(c, r)| *c - Vec3::splat(*r))
            .reduce(Vec3::min)?;
        let max = spheres
            .iter()
            .map(|(c, r)| *c + Vec3::splat(*r))
            .reduce(Vec3::max)?;
        let center = (min + max) * 0.5;
        let radius = spheres
            .iter()
            .map(|(c, r)| c.distance(center) + r)
            .fold(0.0_f32, f32::max);
        Some((center, radius))
    }

    /// Encode the scene as a `.supersolid` document (versioned JSON) in memory.
    /// [`Scene::save`] writes exactly these bytes; this is the browser's
    /// save path, where there is no filesystem.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.validate().context("Cannot save an invalid scene")?;
        let document = SceneFile {
            format: "supersolid".into(),
            version: FILE_VERSION,
            scene: serde_json::to_value(self).context("Could not serialize scene")?,
        };
        let bytes = serde_json::to_vec_pretty(&document).context("Could not serialize scene")?;
        ensure!(
            bytes.len() as u64 <= MAX_FILE_BYTES,
            "Scene exceeds the 256 MiB file limit"
        );
        Ok(bytes)
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn save(&self, path: &Path) -> Result<()> {
        let bytes = self.to_bytes()?;
        atomic_write(path, &bytes).with_context(|| format!("Could not save {}", path.display()))
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_with_notes(path).map(|(scene, _)| scene)
    }

    /// [`Scene::load`], with the notes of [`Scene::from_bytes_with_notes`].
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn load_with_notes(path: &Path) -> Result<(Self, Vec<String>)> {
        Self::from_bytes_with_notes(&read_limited(path)?)
    }

    /// Decode a `.supersolid` document from memory, with the same size limit,
    /// version migrations and validation as [`Scene::load`]. For a document
    /// someone will go on editing, use [`Scene::from_bytes_with_notes`]:
    /// saving makes whatever was repaired permanent.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        Self::from_bytes_with_notes(bytes).map(|(scene, _)| scene)
    }

    /// [`Scene::from_bytes`], with a line to show for each repair the
    /// document needed.
    pub fn from_bytes_with_notes(bytes: &[u8]) -> Result<(Self, Vec<String>)> {
        ensure!(
            bytes.len() as u64 <= MAX_FILE_BYTES,
            "File exceeds the 256 MiB limit"
        );
        let document: SceneFile =
            serde_json::from_slice(bytes).context("Invalid Supersolid scene JSON")?;
        ensure!(
            // "forma" marks projects saved by Forma, the app's name until
            // 0.2.3, and "meshmallow" those from development builds after it.
            matches!(
                document.format.as_str(),
                "supersolid" | "forma" | "meshmallow"
            ),
            "This is not a Supersolid scene"
        );
        let scene = match document.version {
            1 => Self::from_legacy(
                serde_json::from_value(document.scene).context("Invalid version 1 scene")?,
            )?,
            2 | 3 => serde_json::from_value(migrate_v3_to_v4(document.scene))
                .context("Invalid scene data")?,
            // Everything version 5 added is absent from version 4 files, which
            // reads as its default.
            4 | FILE_VERSION => {
                serde_json::from_value(document.scene).context("Invalid scene data")?
            }
            version => anyhow::bail!(
                "Unsupported Supersolid scene version {version} · This file needs a newer Supersolid"
            ),
        };
        let mut scene: Self = scene;
        if document.format == "meshmallow" {
            for data in &mut scene.materials {
                let material = &mut data.material;
                material.custom_code =
                    crate::shader_code::migrate_meshmallow_code(&material.custom_code);
                // As on any load, graph-owned code follows the generator.
                if material.code_from_graph() {
                    let _ = material.sync_graph();
                }
            }
        }
        // Stamps are derived data. Recompute them so a hand-edited or
        // foreign file can never pass off a stale tessellation as current.
        for part in &mut scene.parts {
            part.restamp();
        }
        // Automatic handles are derived from the keys; hand-written files
        // may leave them out.
        scene.animation.refresh();
        let notes = drop_dangling_references(&mut scene);
        scene.validate().context("Invalid scene data")?;
        Ok((scene, notes))
    }

    /// Import an OBJ file as one editable object. `usemtl` groups become
    /// material slots, with values from the `mtllib` files beside it.
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn import_obj(&mut self, path: &Path) -> Result<u64> {
        self.check_import_capacity()?;
        crate::obj::import_path(self, path)
    }

    /// Import OBJ text held in memory (a browser `File`, a download) as one
    /// editable object. `file_name` names the object the way a path would:
    /// `"bracket.obj"` becomes "bracket". `usemtl` groups become material
    /// slots with default values (no `.mtl` is available here).
    pub fn import_obj_bytes(&mut self, file_name: &str, bytes: &[u8]) -> Result<u64> {
        self.check_import_capacity()?;
        let file = crate::obj::parse(bytes)?;
        crate::obj::import(self, Path::new(file_name), file, &mut |_| None)
    }

    /// Import ASCII or binary STL, converting its unitless coordinates to
    /// metres. For example, millimetres use `metres_per_unit = 0.001`.
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn import_stl(&mut self, path: &Path, metres_per_unit: f32) -> Result<u64> {
        self.check_import_capacity()?;
        let mesh = crate::stl::read(path, metres_per_unit)?;
        self.insert_imported_mesh(path, mesh)
    }

    /// [`Scene::import_stl`] from memory; `file_name` names the object as in
    /// [`Scene::import_obj_bytes`].
    pub fn import_stl_bytes(
        &mut self,
        file_name: &str,
        bytes: &[u8],
        metres_per_unit: f32,
    ) -> Result<u64> {
        self.check_import_capacity()?;
        let mesh = crate::stl::parse(bytes, metres_per_unit)?;
        self.insert_imported_mesh(Path::new(file_name), mesh)
    }

    fn check_import_capacity(&self) -> Result<()> {
        ensure!(
            self.objects.len() < 10_000,
            "Import would exceed the 10,000 object limit"
        );
        ensure!(
            self.meshes.len() < 10_000,
            "Import would exceed the 10,000 mesh limit"
        );
        ensure!(
            self.materials.len() < 100_000,
            "Import would exceed the 100,000 material limit"
        );
        ensure!(
            self.next_id < u64::MAX - 3,
            "Scene has exhausted object IDs"
        );
        self.validate()
            .context("Cannot import into an invalid scene")
    }

    /// All checks precede allocation of the three data-block IDs. Both file
    /// importers therefore leave names, IDs, and scene contents intact on error.
    pub(crate) fn insert_imported_mesh(&mut self, path: &Path, mesh: Mesh) -> Result<u64> {
        let vertices: usize = self
            .meshes
            .iter()
            .map(|data| data.mesh.positions.len())
            .sum();
        let faces: usize = self.meshes.iter().map(|data| data.mesh.faces.len()).sum();
        ensure!(
            vertices + mesh.positions.len() <= 5_000_000 && faces + mesh.faces.len() <= 5_000_000,
            "Import would exceed the five million scene vertex/face limit"
        );
        let label = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Imported mesh");
        let label: String = label
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        let label = if label.trim().is_empty() {
            "Imported mesh"
        } else {
            &label
        };
        Ok(self.add_mesh_object(label, mesh))
    }

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn export_obj(&self, path: &Path) -> Result<()> {
        crate::obj::write(self, path)
    }

    /// The OBJ text [`Scene::export_obj`] writes, in memory.
    pub fn export_obj_bytes(&self) -> Result<Vec<u8>> {
        crate::obj::encode(self).map(String::into_bytes)
    }

    /// Export visible mesh geometry as binary STL, baking world transforms.
    /// Coordinates are divided by `metres_per_unit`; STL itself has no units.
    /// An optional object selection further restricts the visible geometry.
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    pub fn export_stl(
        &self,
        path: &Path,
        metres_per_unit: f32,
        selection: Option<&BTreeSet<u64>>,
    ) -> Result<()> {
        crate::stl::write(self, path, metres_per_unit, selection)
    }

    /// The binary STL [`Scene::export_stl`] writes, in memory.
    pub fn export_stl_bytes(
        &self,
        metres_per_unit: f32,
        selection: Option<&BTreeSet<u64>>,
    ) -> Result<Vec<u8>> {
        crate::stl::encode(self, metres_per_unit, selection)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.objects.len() <= 10_000, "Scene exceeds 10,000 objects");
        ensure!(self.meshes.len() <= 10_000, "Scene exceeds 10,000 meshes");
        ensure!(
            self.materials.len() <= 100_000,
            "Scene exceeds 100,000 materials"
        );
        ensure!(
            !self.collections.is_empty() && self.collections.len() <= 10_000,
            "Scene must contain 1–10,000 collections"
        );
        ensure!(
            self.parts.len() <= MAX_SCENE_PARTS,
            "Scene exceeds {MAX_SCENE_PARTS} parts"
        );
        let mut ids = BTreeSet::new();
        let mut total_vertices = 0_usize;
        let mut total_faces = 0_usize;
        for collection in &self.collections {
            ensure!(
                collection.id > 0 && ids.insert(collection.id),
                "Data-block IDs must be nonzero and globally unique"
            );
            ensure!(valid_name(&collection.name), "Invalid collection name");
            if let Some(parent) = collection.parent {
                ensure!(
                    self.collection(parent).is_some(),
                    "Collection {} has a missing parent",
                    collection.name
                );
            }
            if collection.id != self.root_collection {
                ensure!(
                    collection.parent.is_some(),
                    "Only the root collection may have no parent"
                );
            }
        }
        let root = self
            .collection(self.root_collection)
            .context("Root collection does not exist")?;
        ensure!(
            root.parent.is_none(),
            "Root collection cannot have a parent"
        );
        for collection in &self.collections {
            self.validate_collection_chain(collection.id)?;
        }
        for data in &self.meshes {
            ensure!(
                data.id > 0 && ids.insert(data.id),
                "Data-block IDs must be nonzero and globally unique"
            );
            ensure!(valid_name(&data.name), "Invalid mesh data-block name");
            data.mesh
                .validate()
                .with_context(|| format!("Invalid mesh data in {}", data.name))?;
            total_vertices += data.mesh.positions.len();
            total_faces += data.mesh.faces.len();
            ensure!(
                total_vertices <= 5_000_000 && total_faces <= 5_000_000,
                "Scene exceeds five million vertices or faces"
            );
        }
        let mut texture_bytes = 0usize;
        let mut custom_shaders = BTreeSet::new();
        for data in &self.materials {
            texture_bytes += data
                .material
                .textures
                .iter()
                .flatten()
                .map(|image| image.rgba.len())
                .sum::<usize>();
            ensure!(
                texture_bytes <= crate::MAX_SCENE_TEXTURE_BYTES,
                "Scene textures exceed 64 MiB"
            );
            if data.material.shader == crate::ShaderKind::Custom {
                custom_shaders.insert((data.material.custom_language, &data.material.custom_code));
            }
            ensure!(
                custom_shaders.len() <= 32,
                "Scene exceeds 32 unique custom shaders"
            );
            ensure!(
                data.id > 0 && ids.insert(data.id),
                "Data-block IDs must be nonzero and globally unique"
            );
            ensure!(valid_name(&data.name), "Invalid material data-block name");
            validate_material(&data.material)
                .with_context(|| format!("Invalid material in {}", data.name))?;
        }
        for part in &self.parts {
            ensure!(
                part.id > 0 && ids.insert(part.id),
                "Data-block IDs must be nonzero and globally unique"
            );
            part.validate()?;
        }
        for object in &self.objects {
            ensure!(
                object.id > 0 && ids.insert(object.id),
                "Data-block IDs must be nonzero and globally unique"
            );
            ensure!(valid_name(&object.name), "Invalid object name");
            let t = object.transform;
            ensure!(
                t.translation.is_finite() && t.rotation.is_finite() && t.scale.is_finite(),
                "Non-finite transform in {}",
                object.name
            );
            ensure!(
                object.parent_inverse.is_finite()
                    && object.parent_inverse.determinant().abs() >= 1.0e-12,
                "Invalid parent inverse in {}",
                object.name
            );
            ensure!(
                t.translation.abs().max_element() <= 1.0e8
                    && t.scale.abs().max_element() <= 1.0e6
                    && t.scale.abs().min_element() >= 1.0e-5,
                "Transform out of range in {}",
                object.name
            );
            ensure!(
                !object.collections.is_empty()
                    && object
                        .collections
                        .iter()
                        .all(|id| self.collection(*id).is_some()),
                "Object {} is not linked to a valid collection",
                object.name
            );
            ensure!(
                object
                    .collections
                    .iter()
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .len()
                    == object.collections.len(),
                "Object {} repeats a collection link",
                object.name
            );
            if let Some(parent) = object.parent {
                ensure!(
                    self.object(parent).is_some(),
                    "Object {} has a missing parent",
                    object.name
                );
            }
            match &object.data {
                ObjectData::Mesh {
                    mesh,
                    materials,
                    modifiers,
                } => {
                    ensure!(
                        self.mesh(*mesh).is_some(),
                        "Object {} has a missing mesh",
                        object.name
                    );
                    validate_modifiers(modifiers)
                        .with_context(|| format!("Invalid modifiers in {}", object.name))?;
                    ensure!(
                        !materials.is_empty()
                            && materials.len() <= 256
                            && materials.iter().all(|id| self.material(*id).is_some()),
                        "Object {} has missing material data",
                        object.name
                    );
                }
                ObjectData::Empty { display_size } => ensure!(
                    display_size.is_finite() && (0.0001..=1.0e6).contains(display_size),
                    "Invalid empty display size in {}",
                    object.name
                ),
                ObjectData::Light { light } => validate_light(light)
                    .with_context(|| format!("Invalid light in {}", object.name))?,
                ObjectData::Camera { camera } => validate_camera_data(camera)
                    .with_context(|| format!("Invalid camera data in {}", object.name))?,
                ObjectData::Sketch { sketch } => sketch
                    .validate()
                    .with_context(|| format!("Invalid sketch in {}", object.name))?,
                ObjectData::Part {
                    part,
                    mesh,
                    materials,
                } => {
                    ensure!(
                        self.part(*part).is_some(),
                        "Object {} has missing part data",
                        object.name
                    );
                    ensure!(
                        mesh.is_none_or(|mesh| self.mesh(mesh).is_some()),
                        "Object {} has a missing mesh",
                        object.name
                    );
                    ensure!(
                        !materials.is_empty()
                            && materials.len() <= 256
                            && materials.iter().all(|id| self.material(*id).is_some()),
                        "Object {} has missing material data",
                        object.name
                    );
                }
                ObjectData::Custom { kind, properties } => {
                    ensure!(valid_name(kind), "Invalid custom object type");
                    ensure!(
                        properties.len() <= 1024,
                        "Custom object has too many properties"
                    );
                }
            }
        }
        for object in &self.objects {
            self.validate_object_chain(object.id)?;
        }
        // A part's mesh block is a regenerated cache: editing it as a mesh,
        // or sharing it with another part, would corrupt one or the other.
        let mut cache_owner: BTreeMap<u64, u64> = BTreeMap::new();
        for object in &self.objects {
            if let ObjectData::Part {
                part,
                mesh: Some(mesh),
                ..
            } = &object.data
            {
                let owner = *cache_owner.entry(*mesh).or_insert(*part);
                ensure!(
                    owner == *part,
                    "Mesh data {mesh} is the cache of two different parts"
                );
            }
        }
        for object in &self.objects {
            if let ObjectData::Mesh { mesh, .. } = &object.data {
                ensure!(
                    !cache_owner.contains_key(mesh),
                    "Object {} edits mesh data that is a part's cached tessellation",
                    object.name
                );
            }
        }
        ensure!(
            self.next_id > ids.last().copied().unwrap_or(0) && self.next_id < u64::MAX,
            "Next object ID must exceed existing IDs"
        );
        self.animation
            .validate()
            .context("Invalid animation data")?;
        self.parameters.validate()?;
        if let Some(section) = &self.section {
            section.validate()?;
        }
        ensure!(
            valid_color(self.world.color, 1.0e6)
                && self.world.strength.is_finite()
                && (0.0..=1.0e6).contains(&self.world.strength),
            "Invalid world illumination"
        );
        let c = self.camera;
        ensure!(
            c.target.is_finite()
                && c.target.abs().max_element() <= 1.0e8
                && c.yaw.is_finite()
                && c.pitch.is_finite()
                && c.pitch.abs() <= std::f32::consts::FRAC_PI_2
                && c.distance.is_finite()
                && (0.001..=1.0e6).contains(&c.distance)
                && c.fov_y.is_finite()
                && (0.01..3.13).contains(&c.fov_y),
            "Invalid camera"
        );
        let render = &self.render;
        render.output.validate()?;
        ensure!(
            render.exposure.is_finite()
                && (-10.0..=10.0).contains(&render.exposure)
                && (1..=4096).contains(&render.max_samples)
                && (1..=32).contains(&render.max_bounces)
                && (1..=4096).contains(&render.denoise.start_sample)
                && render.noise_threshold.is_finite()
                && (0.0..=1.0).contains(&render.noise_threshold)
                && render.indirect_clamp.is_finite()
                && (0.0..=1.0e6).contains(&render.indirect_clamp)
                && (16..=8192).contains(&render.output_width)
                && (16..=8192).contains(&render.output_height),
            "Invalid render preferences"
        );
        ensure!(
            self.world.rotation.is_finite()
                && self.world.rotation.abs() <= 4.0 * std::f32::consts::PI,
            "Invalid world rotation"
        );
        Ok(())
    }

    fn allocate_id(&mut self) -> u64 {
        let highest = self
            .objects
            .iter()
            .map(|entry| entry.id)
            .chain(self.meshes.iter().map(|entry| entry.id))
            .chain(self.materials.iter().map(|entry| entry.id))
            .chain(self.parts.iter().map(|entry| entry.id))
            .chain(self.collections.iter().map(|entry| entry.id))
            .max()
            .unwrap_or(0);
        let id = self.next_id.max(highest.saturating_add(1)).max(1);
        // Validated documents reserve the final ID; exhausting u64 IDs is not
        // possible through normal editor use.
        self.next_id = id.saturating_add(1);
        id
    }

    fn unique_object_name(&self, stem: &str) -> String {
        unique_name(stem, self.objects.iter().map(|entry| entry.name.as_str()))
    }

    fn unique_mesh_name(&self, stem: &str) -> String {
        unique_name(stem, self.meshes.iter().map(|entry| entry.name.as_str()))
    }

    fn unique_material_name(&self, stem: &str) -> String {
        unique_name(stem, self.materials.iter().map(|entry| entry.name.as_str()))
    }

    fn unique_collection_name(&self, stem: &str) -> String {
        unique_name(
            stem,
            self.collections.iter().map(|entry| entry.name.as_str()),
        )
    }

    fn validate_object_chain(&self, id: u64) -> Result<()> {
        let mut current = Some(id);
        let mut visited = BTreeSet::new();
        while let Some(id) = current {
            ensure!(visited.insert(id), "Object hierarchy contains a cycle");
            current = self
                .object(id)
                .context("Object hierarchy is broken")?
                .parent;
        }
        Ok(())
    }

    fn validate_collection_chain(&self, id: u64) -> Result<()> {
        let mut current = Some(id);
        let mut visited = BTreeSet::new();
        while let Some(id) = current {
            ensure!(visited.insert(id), "Collection hierarchy contains a cycle");
            current = self
                .collection(id)
                .context("Collection hierarchy is broken")?
                .parent;
        }
        Ok(())
    }

    fn from_legacy(legacy: LegacyScene) -> Result<Self> {
        let highest = legacy
            .objects
            .iter()
            .map(|object| object.id)
            .max()
            .unwrap_or(0);
        let mut scene = Self {
            objects: Vec::new(),
            meshes: Vec::new(),
            materials: Vec::new(),
            parts: Vec::new(),
            collections: Vec::new(),
            root_collection: 0,
            camera: legacy.camera,
            world: legacy.world,
            render: legacy.render,
            animation: Default::default(),
            units: Units::legacy(),
            parameters: Parameters::default(),
            section: None,
            next_id: legacy.next_id.max(highest.saturating_add(1)).max(1),
        };
        let root = scene.allocate_id();
        scene.root_collection = root;
        scene.collections.push(Collection {
            id: root,
            name: "Scene Collection".into(),
            parent: None,
            visible: true,
        });
        for object in legacy.objects {
            let mesh_id = scene.allocate_id();
            let material_id = scene.allocate_id();
            scene.meshes.push(MeshData {
                id: mesh_id,
                name: scene.unique_mesh_name(&object.name),
                mesh: object.mesh.into(),
            });
            scene.materials.push(MaterialData {
                id: material_id,
                name: scene.unique_material_name("Material"),
                material: object.material,
            });
            scene.objects.push(Object {
                id: object.id,
                name: object.name,
                transform: object.transform,
                parent: None,
                parent_inverse: Mat4::IDENTITY,
                data: ObjectData::Mesh {
                    mesh: mesh_id,
                    materials: vec![material_id],
                    modifiers: Vec::new(),
                },
                visible: object.visible,
                selectable: true,
                render_visible: true,
                collections: vec![root],
                modifier_cache: ModifierCache::default(),
            });
        }
        Ok(scene)
    }
}

/// Removes sketch constraints and dimensions that name missing geometry, so
/// one bad line in a file costs a constraint and not the whole document.
fn drop_dangling_references(scene: &mut Scene) -> Vec<String> {
    let mut notes = Vec::new();
    let mut note = |name: &str, dropped: usize| {
        if dropped > 0 {
            notes.push(format!(
                "{name}: removed {dropped} sketch constraint{plural} or dimension{plural} \
                 that referred to missing curves",
                plural = if dropped == 1 { "" } else { "s" }
            ));
        }
    };
    for object in &mut scene.objects {
        if let ObjectData::Sketch { sketch } = &mut object.data {
            note(&object.name, sketch.drop_dangling());
        }
    }
    for part in &mut scene.parts {
        let mut dropped = 0;
        crate::part::edit_sketches(&mut part.features, &mut |sketch| {
            dropped += sketch.drop_dangling();
        });
        note(&part.name, dropped);
    }
    notes
}

/// Version 3 scenes predate CAD parts; give them an explicit empty part list.
fn migrate_v3_to_v4(mut scene: serde_json::Value) -> serde_json::Value {
    if let Some(object) = scene.as_object_mut() {
        object
            .entry("parts")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    }
    scene
}

fn unique_name<'a>(stem: &str, existing: impl Iterator<Item = &'a str>) -> String {
    let existing: BTreeSet<_> = existing.collect();
    if !existing.contains(stem) {
        return stem.to_owned();
    }
    for suffix in 1.. {
        let candidate = format!("{stem}.{suffix:03}");
        if !existing.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Allocated data normally remains ID-sorted, making lookups logarithmic. The
/// fallback keeps APIs useful while an editor is explicitly reordering vectors
/// or diagnosing an invalid third-party document.
fn id_index<T>(values: &[T], id: u64, key: impl Fn(&T) -> u64) -> Option<usize> {
    values
        .binary_search_by_key(&id, &key)
        .ok()
        .or_else(|| values.iter().position(|value| key(value) == id))
}

fn is_true(value: &bool) -> bool {
    *value
}

fn default_true() -> bool {
    true
}

fn identity_matrix() -> Mat4 {
    Mat4::IDENTITY
}

fn validate_modifiers(modifiers: &[Modifier]) -> Result<()> {
    ensure!(
        modifiers.len() <= MAX_MODIFIERS,
        "An object may have at most {MAX_MODIFIERS} modifiers"
    );
    for modifier in modifiers {
        modifier.validate()?;
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)
}

fn validate_material(material: &Material) -> Result<()> {
    material.validate()
}

pub(crate) fn validate_light(light: &Light) -> Result<()> {
    ensure!(
        valid_color(light.color, 1.0)
            && light.energy.is_finite()
            && (0.0..=1.0e9).contains(&light.energy)
            && light.radius.is_finite()
            && (0.0..=1.0e6).contains(&light.radius)
            && light.spot_angle.is_finite()
            && (0.001..=std::f32::consts::PI).contains(&light.spot_angle),
        "Invalid light values"
    );
    ensure!(
        light.spot_blend.is_finite()
            && (0.0..=1.0).contains(&light.spot_blend)
            && light.width.is_finite()
            && (0.0..=1.0e6).contains(&light.width)
            && light.height.is_finite()
            && (0.0..=1.0e6).contains(&light.height)
            && light.sun_angle.is_finite()
            && (0.0..=std::f32::consts::PI).contains(&light.sun_angle),
        "Invalid light shape values"
    );
    ensure!(
        light
            .temperature
            .is_none_or(|k| k.is_finite() && (100.0..=1.0e5).contains(&k)),
        "Invalid light temperature"
    );
    Ok(())
}

pub(crate) fn validate_camera_data(camera: &CameraData) -> Result<()> {
    ensure!(
        camera.focal_length_mm.is_finite()
            && (1.0..=10_000.0).contains(&camera.focal_length_mm)
            && camera.sensor_width_mm.is_finite()
            && (1.0..=1_000.0).contains(&camera.sensor_width_mm)
            && camera.orthographic_scale.is_finite()
            && (0.0001..=1.0e8).contains(&camera.orthographic_scale)
            && camera.near.is_finite()
            && camera.far.is_finite()
            && camera.near > 0.0
            && camera.far > camera.near,
        "Invalid camera values"
    );
    Ok(())
}

fn valid_color(value: Vec3, max: f32) -> bool {
    value.is_finite() && value.min_element() >= 0.0 && value.max_element() <= max
}

/// A conservative broad phase before allocating and testing every triangle.
/// Recompute the bounds because meshes are publicly mutable, including linked
/// instances; a persistent cache could otherwise hide edited geometry.
pub(crate) fn ray_intersects_mesh_bounds(origin: Vec3, direction: Vec3, mesh: &Mesh) -> bool {
    if !origin.is_finite() || !direction.is_finite() {
        return true;
    }
    if mesh.positions.is_empty() {
        return false;
    }
    // Loose vertices can far outnumber the faces used by picking. Do not scan
    // more positions than the triangle path would visit face corners. Three
    // corners per valid face gives a cheap lower bound for ordinary meshes.
    if mesh.positions.len() > mesh.faces.len().saturating_mul(3)
        && mesh.positions.len() > mesh.faces.iter().map(Vec::len).sum::<usize>()
    {
        return true;
    }
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = Vec3::splat(f32::NEG_INFINITY);
    for &point in &mesh.positions {
        // Invalid data should reach the existing triangle checks, rather than
        // allowing a NaN to shrink the bounds around otherwise finite faces.
        if !point.is_finite() {
            return true;
        }
        low = low.min(point);
        high = high.max(point);
    }
    let origin = origin.as_dvec3();
    let direction = direction.as_dvec3();
    let low = low.as_dvec3();
    let high = high.as_dvec3();
    // Leave several float ulps of room at edges/corners and for distant ray
    // origins. Double precision avoids overflow and preserves tiny nonzero
    // directions under large/nonuniform object scales.
    let padding = low.abs().max(high.abs()).max(origin.abs()) * (8.0 * f32::EPSILON as f64);
    let low = low - padding;
    let high = high + padding;
    let mut near = 0.0_f64;
    let mut far = f64::INFINITY;
    for axis in 0..3 {
        if direction[axis] == 0.0 {
            if origin[axis] < low[axis] || origin[axis] > high[axis] {
                return false;
            }
        } else {
            let a = (low[axis] - origin[axis]) / direction[axis];
            let b = (high[axis] - origin[axis]) / direction[axis];
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return false;
            }
        }
    }
    true
}

pub(crate) fn intersect_triangle(
    origin: Vec3,
    direction: Vec3,
    a: Vec3,
    b: Vec3,
    c: Vec3,
) -> Option<f32> {
    // Double precision and a scale-relative parallel threshold keep selection
    // reliable for very small imported parts and very large object transforms.
    let (origin, direction, a, b, c) = (
        origin.as_dvec3(),
        direction.as_dvec3(),
        a.as_dvec3(),
        b.as_dvec3(),
        c.as_dvec3(),
    );
    let ab = b - a;
    let ac = c - a;
    let p = direction.cross(ac);
    let determinant = ab.dot(p);
    if determinant.abs() <= 1.0e-12 * ab.length() * ac.length() * direction.length() {
        return None;
    }
    let inv = determinant.recip();
    let t = origin - a;
    let u = t.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = t.cross(ab);
    let v = direction.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let distance = ac.dot(q) * inv;
    (distance > 0.0 && distance.is_finite() && distance < f32::MAX as f64)
        .then_some(distance as f32)
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn read_limited(path: &Path) -> Result<Vec<u8>> {
    let file =
        fs::File::open(path).with_context(|| format!("Could not open {}", path.display()))?;
    ensure!(
        file.metadata()?.len() <= MAX_FILE_BYTES,
        "File exceeds the 256 MiB limit"
    );
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "File exceeds the 256 MiB limit"
    );
    Ok(bytes)
}

/// A same-directory temporary file followed by rename prevents a failed save
/// from truncating the user's existing document.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path.file_name().context("A file name is required")?;
    let mut temporary_name = name.to_os_string();
    temporary_name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = parent.join(temporary_name);
    let mut created = false;
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        created = true;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        // Best effort directory sync (unsupported by some platforms). The data
        // itself has already been synced and atomically installed.
        if let Ok(directory) = fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() && created {
        let _ = fs::remove_file(&temporary);
    }
    result
}
