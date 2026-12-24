//! Common GPU layout and scene fingerprint shared by Metal and wgpu.
use crate::{RenderMode, RenderSettings, ViewTransform};
use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    sync::Arc,
};
use supersolid_core::{MaterialData, Pass, Scene, TextureImage};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Uniforms {
    pub cam_origin: [f32; 4],
    pub cam_right: [f32; 4],
    pub cam_up: [f32; 4],
    pub cam_forward: [f32; 4],
    pub world: [f32; 4],
    pub camera: [f32; 4],
    pub image: [u32; 4],
    pub scene: [u32; 4],
    pub settings: [f32; 4],
    pub preview_lighting: [f32; 4],
    pub preview_display: [f32; 4],
    /// Custom surfaces: time in seconds, frame number.
    pub shader: [f32; 4],
    /// Pixels to draw, x0, y0, x1, y1 (end exclusive). The rest of the film
    /// keeps the last frame: a sculpt stroke redraws only around the brush.
    pub region: [u32; 4],
}

impl Uniforms {
    pub fn new(
        scene: &Scene,
        settings: &RenderSettings,
        width: u32,
        height: u32,
        sample: u32,
        counts: [u32; 3],
    ) -> Self {
        let camera = scene.camera;
        let view_inverse = camera.view_matrix().inverse();
        let vector = |v: Vec3| {
            let v = view_inverse.transform_vector3(v).normalize();
            [v.x, v.y, v.z, 0.0]
        };
        let position = camera.position();
        Self {
            // The spare camera-origin lane carries component overlay mode.
            cam_origin: [
                position.x,
                position.y,
                position.z,
                if settings.edit_vertices {
                    2.0
                } else {
                    u32::from(settings.edit_wireframe) as f32
                },
            ],
            // Spare lanes: feature edge opacity, and the light backdrop flag.
            // Sculpting reads form from the matcap alone, so ink is off.
            cam_right: with_w(
                vector(Vec3::X),
                if settings.show_edges
                    && !settings.sculpt_matcap
                    && matches!(
                        settings.mode,
                        RenderMode::Solid | RenderMode::MaterialPreview
                    )
                {
                    0.9
                } else {
                    0.0
                },
            ),
            // Display flags: 1 light backdrop, 2 ghosted scene while drawing,
            // bits 2-3 the view transform, 16 scene lights in Material Preview,
            // 32 the sculpt matcap in Solid, 64 the sculpt mask, 128 the UV
            // checker in Material Preview, bits 8-9 which matcap.
            cam_up: with_w(
                vector(Vec3::Y),
                (u32::from(settings.light_viewport)
                    | u32::from(settings.ghost_scene) << 1
                    | view_transform_code(settings) << 2
                    | u32::from(
                        settings.mode == RenderMode::MaterialPreview
                            && settings.preview.scene_lights,
                    ) << 4
                    | u32::from(settings.sculpt_matcap && settings.mode == RenderMode::Solid) << 5
                    | u32::from(settings.show_mask) << 6
                    | u32::from(
                        settings.mode == RenderMode::MaterialPreview && settings.uv_checker,
                    ) << 7
                    | (settings.matcap as u32 & 3) << 8) as f32,
            ),
            // 24-bit RGB is exact in an f32 lane.
            cam_forward: with_w(
                vector(Vec3::NEG_Z),
                (settings.selection_rgb & 0x00ff_ffff) as f32,
            ),
            world: if settings.mode == RenderMode::MaterialPreview
                && !settings.preview.use_scene_world
            {
                [0.0; 4]
            } else {
                [
                    scene.world.color.x,
                    scene.world.color.y,
                    scene.world.color.z,
                    scene.world.strength,
                ]
            },
            camera: [
                (camera.fov_y * 0.5).tan(),
                width as f32 / height as f32,
                camera.distance * (camera.fov_y * 0.5).tan(),
                u32::from(camera.orthographic) as f32,
            ],
            image: [width, height, sample, settings.mode as u32],
            scene: [
                counts[0],
                counts[1],
                counts[2],
                if settings.mode == RenderMode::Rendered {
                    settings.max_bounces.clamp(1, 32)
                } else {
                    1
                },
            ],
            settings: [
                settings.exposure,
                u32::from(settings.show_grid) as f32,
                settings
                    .selected
                    .and_then(|id| scene.objects.iter().position(|object| object.id == id))
                    .map_or(0.0, |index| (index + 1) as f32),
                // Display refresh flag, set by the renderer itself when only the
                // selection overlay of a finished film has to be redrawn.
                0.0,
            ],
            preview_lighting: if settings.mode == RenderMode::MaterialPreview {
                if settings.preview.use_scene_world {
                    [1.0, 0.0, 1.0, 1.0]
                } else {
                    [
                        settings.preview.rotation.cos(),
                        settings.preview.rotation.sin(),
                        settings.preview.strength,
                        0.0,
                    ]
                }
            } else {
                [0.0; 4]
            },
            preview_display: if settings.mode == RenderMode::MaterialPreview {
                [
                    settings.preview.world_opacity,
                    if settings.preview.use_scene_world {
                        0.0
                    } else {
                        settings.preview.background_blur
                    },
                    u32::from(settings.preview.ambient_occlusion) as f32,
                    0.5,
                ]
            } else {
                [0.0; 4]
            },
            shader: [settings.shader_time, settings.shader_frame as f32, 0.0, 0.0],
            region: [0, 0, width, height],
        }
    }
}

/// `view_display`'s code in shader.wgsl. Solid and Wireframe keep the ACES
/// fit whatever the scene's view transform.
fn view_transform_code(settings: &RenderSettings) -> u32 {
    if !matches!(
        settings.mode,
        RenderMode::MaterialPreview | RenderMode::Rendered
    ) {
        return 0;
    }
    match settings.view_transform {
        ViewTransform::Aces => 0,
        ViewTransform::Standard => 1,
        ViewTransform::Agx => 2,
    }
}

fn with_w(mut v: [f32; 4], w: f32) -> [f32; 4] {
    v[3] = w;
    v
}

type Textures = [Option<Arc<TextureImage>>; 5];

/// Numbers the scene's materials: the same number means they are the same as
/// before. Texture pixels are compared by allocation, which the copies held
/// here keep from being used again, so an edit elsewhere reads no pixels.
#[derive(Default)]
pub(crate) struct MaterialKey {
    number: u64,
    seen: Vec<(u64, Textures)>,
}

impl MaterialKey {
    pub fn update(&mut self, scene: &Scene) -> u64 {
        let now = || {
            scene.materials.iter().map(|data| {
                let mut hasher = DefaultHasher::new();
                hash_parameters(data, &mut hasher);
                (hasher.finish(), &data.material.textures)
            })
        };
        let same = |a: &Textures, b: &Textures| {
            a.iter().zip(b).all(|pair| match pair {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            })
        };
        if self.number == 0
            || self.seen.len() != scene.materials.len()
            || !(self.seen.iter())
                .zip(now())
                .all(|((old, a), (new, b))| *old == new && same(a, b))
        {
            self.number += 1;
            self.seen = now().map(|(hash, t)| (hash, t.clone())).collect();
        }
        self.number
    }
}

fn hash_parameters(data: &MaterialData, hasher: &mut DefaultHasher) {
    let m = &data.material;
    data.id.hash(hasher);
    m.shader.hash(hasher);
    m.mapping.hash(hasher);
    m.custom_code.hash(hasher);
    m.custom_language.hash(hasher);
    // Every uploaded scalar and color, including all OpenPBR lobes.
    bytemuck::bytes_of(&crate::material::openpbr_parameters(m)).hash(hasher);
}

/// Names what the scene's geometry and materials look like. Only native Metal
/// needs the materials by content: see [`MaterialKey`].
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn geometry_hash(scene: &Scene, pass: Pass) -> u64 {
    let mut hasher = DefaultHasher::new();
    for data in &scene.materials {
        hash_parameters(data, &mut hasher);
        data.material.textures.hash(&mut hasher);
    }
    geometry_hash_with(scene, pass, hasher.finish())
}

/// [`geometry_hash`] for materials that are already named by `materials`.
pub(crate) fn geometry_hash_with(scene: &Scene, pass: Pass, materials: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    materials.hash(&mut hasher);
    scene.collections.len().hash(&mut hasher);
    for collection in &scene.collections {
        collection.id.hash(&mut hasher);
        collection.parent.hash(&mut hasher);
        collection.visible.hash(&mut hasher);
    }
    scene.objects.len().hash(&mut hasher);
    for object in &scene.objects {
        object.id.hash(&mut hasher);
        object.visible.hash(&mut hasher);
        object.data.material_ids().hash(&mut hasher);
        object.parent.hash(&mut hasher);
        object.collections.hash(&mut hasher);
        let drawn = scene.is_drawn(object.id, pass);
        drawn.hash(&mut hasher);
        if !drawn {
            continue;
        }
        let Some(instance) = scene.mesh_instance(object.id) else {
            continue;
        };
        // The mesh by identity rather than content: its vertices, faces, UVs
        // and slots cannot change without a new id, so an edit elsewhere in
        // a large scene hashes no vertices.
        instance.shared.id().hash(&mut hasher);
        for n in instance.world_transform.to_cols_array() {
            n.to_bits().hash(&mut hasher);
        }
    }
    hasher.finish()
}
