//! Write a scene as glTF 2.0: one node per exported object with the
//! hierarchy kept, evaluated meshes (modifiers applied, parts as their
//! tessellation) with normals and UVs, one primitive per used material
//! slot, materials, cameras, lights and keyframe animation.
use super::animation::{
    ChannelOut, Interp, TransformCurves, rotation_channel, sample_frames, vec3_channel,
};
use super::document::{
    ARRAY_BUFFER, AnimationDef, AnimationSampler, Asset, BinWriter, Buffer, CameraDef, Channel,
    ChannelTarget, ImageDef, MeshDef, Node, Orthographic, Perspective, PrimitiveDef, Root,
    SamplerDef, SceneDef, TextureDef, to_data_uri, write_glb,
};
use super::materials::{ImageSink, encode_png, export_material};
use super::{GltfExport, GltfExportOptions, LIGHT_CORRECTION, LIGHT_EXTRAS, LUMENS_PER_WATT};
use crate::{CameraProjection, EvalMode, LightKind, Mesh, Object, ObjectData, Scene, TextureImage};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Quat, Vec3};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Corner normals smooth across edges flatter than this, as in the
/// renderer (`supersolid-render`'s BVH builder).
const SMOOTH_COS: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// The widest spot cone glTF allows, pi / 2, rounded down: the nearest f32
/// lies just above it and fails validation.
const MAX_CONE: f32 = std::f32::consts::FRAC_PI_2.next_down();

fn correction(object: &Object) -> Quat {
    if matches!(object.data, ObjectData::Light { .. }) {
        LIGHT_CORRECTION
    } else {
        Quat::IDENTITY
    }
}

/// Images collected while writing materials, deduplicated by content.
#[derive(Default)]
struct Images {
    by_content: HashMap<u64, usize>,
    png: Vec<(String, Vec<u8>)>,
}

impl ImageSink for Images {
    fn texture(&mut self, image: &Arc<TextureImage>) -> Result<usize> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        image.width.hash(&mut hasher);
        image.height.hash(&mut hasher);
        image.rgba.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(&index) = self.by_content.get(&key) {
            return Ok(index);
        }
        let bytes = encode_png(image)?;
        self.png.push((image.name.clone(), bytes));
        let index = self.png.len() - 1;
        self.by_content.insert(key, index);
        Ok(index)
    }
}

/// A triangle mesh ready for glTF: one vertex per distinct corner.
struct Primitive {
    positions: Vec<f32>,
    normals: Vec<f32>,
    uvs: Vec<Vec<f32>>,
    indices: Vec<u32>,
}

/// Split the mesh's corners into glTF vertices, one primitive per used
/// material slot (`slots` slots; a face index past the last slot uses the
/// last one, as it renders), in slot order. Normals are angle-weighted and
/// smooth only across edges flatter than 45 degrees, which is how the
/// renderer shades the same mesh, also across slot borders. UV maps follow,
/// the active one first, with V flipped to glTF's top-down convention.
fn primitives(mesh: &Mesh, slots: usize) -> Vec<(usize, Primitive)> {
    let triangles = mesh.triangles_with_faces();
    if triangles.is_empty() {
        return Vec::new();
    }
    let last = slots.max(1) - 1;
    let slot_of = |face: usize| (mesh.face_material(face) as usize).min(last);
    let p = &mesh.positions;
    let mut incident: Vec<Vec<(Vec3, f32)>> = vec![Vec::new(); p.len()];
    let geometric: Vec<Vec3> = triangles
        .iter()
        .map(|(t, _)| {
            let [a, b, c] = t.map(|i| p[i as usize]);
            let n = (b - a).cross(c - a).normalize_or_zero();
            for corner in 0..3 {
                let at = p[t[corner] as usize];
                let e0 = (p[t[(corner + 1) % 3] as usize] - at).normalize_or_zero();
                let e1 = (p[t[(corner + 2) % 3] as usize] - at).normalize_or_zero();
                let angle = e0.dot(e1).clamp(-1.0, 1.0).acos();
                incident[t[corner] as usize].push((n, angle));
            }
            n
        })
        .collect();
    let mut maps: Vec<&crate::UvMap> = Vec::new();
    let attributes = &mesh.attributes;
    if let Some(active) = attributes.uv_maps.get(attributes.active_uv_map) {
        maps.push(active);
    }
    maps.extend(
        attributes
            .uv_maps
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != attributes.active_uv_map)
            .map(|(_, map)| map),
    );
    // Per used slot: the primitive and its glTF vertex per distinct
    // (vertex, normal bits, UV bits per map).
    type Corner = (u32, [u32; 3], Vec<[u32; 2]>);
    let mut outputs: BTreeMap<usize, (Primitive, HashMap<Corner, u32>)> = BTreeMap::new();
    for ((triangle, face), n) in triangles.iter().zip(&geometric) {
        let (out, vertices) = outputs.entry(slot_of(*face)).or_insert_with(|| {
            (
                Primitive {
                    positions: Vec::new(),
                    normals: Vec::new(),
                    uvs: vec![Vec::new(); maps.len()],
                    indices: Vec::new(),
                },
                HashMap::new(),
            )
        });
        let polygon = &mesh.faces[*face];
        for &vertex in triangle {
            let mut normal = incident[vertex as usize]
                .iter()
                .filter(|(other, _)| other.dot(*n) > SMOOTH_COS)
                .map(|(other, angle)| *other * *angle)
                .sum::<Vec3>()
                .normalize_or_zero();
            if normal == Vec3::ZERO {
                normal = mesh.face_normal(*face).try_normalize().unwrap_or(Vec3::Y);
            }
            let corner = polygon.iter().position(|&v| v == vertex).unwrap_or(0);
            let uvs: Vec<[f32; 2]> = maps
                .iter()
                .map(|map| {
                    let uv = map
                        .uvs
                        .get(*face)
                        .and_then(|corners| corners.get(corner))
                        .copied()
                        .unwrap_or_default();
                    [uv.x, 1.0 - uv.y]
                })
                .collect();
            let key = (
                vertex,
                normal.to_array().map(f32::to_bits),
                uvs.iter().map(|uv| uv.map(f32::to_bits)).collect(),
            );
            let next = out.positions.len() as u32 / 3;
            let index = *vertices.entry(key).or_insert_with(|| {
                out.positions
                    .extend_from_slice(&p[vertex as usize].to_array());
                out.normals.extend_from_slice(&normal.to_array());
                for (set, uv) in uvs.iter().enumerate() {
                    out.uvs[set].extend_from_slice(uv);
                }
                next
            });
            out.indices.push(index);
        }
    }
    outputs
        .into_iter()
        .map(|(slot, (primitive, _))| (slot, primitive))
        .collect()
}

struct Writer<'a> {
    scene: &'a Scene,
    binary: bool,
    root: Root,
    bin: BinWriter,
    images: Images,
    notes: Vec<String>,
    used: BTreeSet<String>,
    /// (material id, textured) to glTF material.
    materials: HashMap<(u64, bool), usize>,
    /// (mesh id, slot materials) to glTF mesh, for unmodified shared meshes.
    meshes: HashMap<(u64, Vec<u64>), usize>,
    lights: Vec<Value>,
}

pub(super) fn export(scene: &Scene, options: &GltfExportOptions) -> Result<GltfExport> {
    scene.validate().context("Cannot export an invalid scene")?;
    if let Some(selection) = &options.selection {
        ensure!(
            selection.iter().all(|&id| scene.object(id).is_some()),
            "The export selection contains a missing object"
        );
    }
    let mut notes = Vec::new();
    let mut hidden = 0;
    let mut unsupported = BTreeMap::<&str, usize>::new();
    let included: BTreeSet<u64> = scene
        .objects
        .iter()
        .filter(|object| {
            options
                .selection
                .as_ref()
                .is_none_or(|selection| selection.contains(&object.id))
        })
        .filter(|object| {
            let visible = scene.is_effectively_visible(object.id);
            hidden += usize::from(!visible);
            let supported = matches!(
                object.data,
                ObjectData::Mesh { .. }
                    | ObjectData::Part { .. }
                    | ObjectData::Light { .. }
                    | ObjectData::Camera { .. }
                    | ObjectData::Empty { .. }
            );
            if visible && !supported {
                *unsupported.entry(object.kind()).or_default() += 1;
            }
            visible && supported
        })
        .map(|object| object.id)
        .collect();
    if hidden > 0 {
        notes.push(format!(
            "{hidden} hidden object{} left out",
            if hidden == 1 { "" } else { "s" }
        ));
    }
    for (kind, count) in unsupported {
        notes.push(format!(
            "{count} {kind} object{} left out (glTF has no equivalent)",
            if count == 1 { "" } else { "s" }
        ));
    }
    ensure!(
        !included.is_empty(),
        "Nothing to export · no visible objects{}",
        if options.selection.is_some() {
            " among the selected ones"
        } else {
            ""
        }
    );
    let mut writer = Writer {
        scene,
        binary: options.binary,
        root: Root {
            asset: Asset {
                version: "2.0".into(),
                generator: Some(format!("Supersolid {}", env!("CARGO_PKG_VERSION"))),
                min_version: None,
            },
            ..Root::default()
        },
        bin: BinWriter::default(),
        images: Images::default(),
        notes,
        used: BTreeSet::new(),
        materials: HashMap::new(),
        meshes: HashMap::new(),
        lights: Vec::new(),
    };
    let order: Vec<&Object> = scene
        .objects
        .iter()
        .filter(|object| included.contains(&object.id))
        .collect();
    let node_of: HashMap<u64, usize> = order
        .iter()
        .enumerate()
        .map(|(index, object)| (object.id, index))
        .collect();
    // The nearest exported ancestor of each object and the objects between.
    let mut placements = Vec::with_capacity(order.len());
    for object in &order {
        let mut chain = vec![*object];
        let mut parent = None;
        let mut current = object.parent;
        let mut guard = 0;
        while let Some(id) = current {
            guard += 1;
            ensure!(guard <= 10_000, "The object hierarchy has a cycle");
            if included.contains(&id) {
                parent = scene.object(id);
                break;
            }
            let Some(ancestor) = scene.object(id) else {
                break;
            };
            chain.push(ancestor);
            current = ancestor.parent;
        }
        chain.reverse();
        placements.push((parent, chain));
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); order.len()];
    let mut roots = Vec::new();
    for (index, (parent, _)) in placements.iter().enumerate() {
        match parent {
            Some(parent) => children[node_of[&parent.id]].push(index),
            None => roots.push(index),
        }
    }
    let mut sheared = Vec::new();
    for (index, object) in order.iter().enumerate() {
        let (parent, chain) = &placements[index];
        let mut node = writer.node(object)?;
        let (t, r, s, exact) = local_trs(*parent, chain, None);
        if !exact {
            sheared.push(object.name.clone());
        }
        if t != Vec3::ZERO {
            node.translation = Some(t.to_array());
        }
        if !r.abs_diff_eq(Quat::IDENTITY, 0.0) {
            node.rotation = Some(r.to_array());
        }
        if s != Vec3::ONE {
            node.scale = Some(s.to_array());
        }
        node.children = std::mem::take(&mut children[index]);
        writer.root.nodes.push(node);
    }
    if !sheared.is_empty() {
        writer.notes.push(format!(
            "Sheared transforms of {} were written as their nearest rotation and scale",
            sheared.join(", ")
        ));
    }
    writer.root.scenes.push(SceneDef {
        name: Some("Scene".into()),
        nodes: roots,
    });
    writer.root.scene = Some(0);
    if options.animation {
        writer.animation(&order, &placements)?;
    }
    writer.finish(order.iter().map(|object| object.name.clone()).collect())
}

/// The local translation, rotation and scale of `chain`'s last object under
/// `parent` at `frame` (the scene's current values when `None`), and
/// whether that is exact (no shear lost).
fn local_trs(
    parent: Option<&Object>,
    chain: &[&Object],
    frame: Option<(f32, &Scene)>,
) -> (Vec3, Quat, Vec3, bool) {
    let object = chain[chain.len() - 1];
    let base = parent.map_or(Mat4::IDENTITY, |p| Mat4::from_quat(correction(p)));
    let transform = |a: &Object| match frame {
        Some((frame, scene)) => TransformCurves::of(scene, a).at(frame),
        None => a.transform,
    };
    if chain.len() == 1 && (base * object.parent_inverse).abs_diff_eq(Mat4::IDENTITY, 1.0e-6) {
        let t = transform(object);
        let k = correction(object);
        let scale = if k == Quat::IDENTITY {
            t.scale
        } else {
            Vec3::new(t.scale.x, t.scale.z, t.scale.y)
        };
        let rotation = (super::animation::quat(t.rotation) * k.inverse()).normalize();
        return (t.translation, rotation, scale, true);
    }
    let mut matrix = base;
    for a in chain {
        matrix = matrix * a.parent_inverse * transform(a).matrix();
    }
    matrix *= Mat4::from_quat(correction(object).inverse());
    let (s, r, t) = matrix.to_scale_rotation_translation();
    let rebuilt = Mat4::from_scale_rotation_translation(s, r, t);
    let size = matrix
        .to_cols_array()
        .iter()
        .fold(1.0_f32, |a, b| a.max(b.abs()));
    (
        t,
        r.normalize(),
        s,
        rebuilt.abs_diff_eq(matrix, 1.0e-4 * size),
    )
}

impl Writer<'_> {
    fn node(&mut self, object: &Object) -> Result<Node> {
        let mut node = Node {
            name: Some(object.name.clone()),
            ..Node::default()
        };
        match &object.data {
            ObjectData::Mesh { .. } | ObjectData::Part { .. } => {
                node.mesh = self.mesh(object)?;
            }
            ObjectData::Camera { camera } => {
                let render = &self.scene.render;
                let aspect = render.output_width as f32 / render.output_height.max(1) as f32;
                let def = match camera.projection {
                    CameraProjection::Orthographic => {
                        let square = aspect.max(1.0);
                        CameraDef {
                            name: Some(object.name.clone()),
                            kind: "orthographic".into(),
                            perspective: None,
                            orthographic: Some(Orthographic {
                                xmag: camera.orthographic_scale * 0.5 * aspect / square,
                                ymag: camera.orthographic_scale * 0.5 / square,
                                zfar: camera.far,
                                znear: camera.near,
                            }),
                        }
                    }
                    _ => {
                        // Blender's AUTO sensor fit: the sensor spans the
                        // larger image dimension.
                        let half = camera.sensor_width_mm * 0.5 / camera.focal_length_mm;
                        let yfov = 2.0 * (half / aspect.max(1.0)).atan();
                        CameraDef {
                            name: Some(object.name.clone()),
                            kind: "perspective".into(),
                            perspective: Some(Perspective {
                                aspect_ratio: Some(aspect),
                                yfov,
                                zfar: Some(camera.far),
                                znear: camera.near,
                            }),
                            orthographic: None,
                        }
                    }
                };
                self.root.cameras.push(def);
                node.camera = Some(self.root.cameras.len() - 1);
            }
            ObjectData::Light { light } => {
                let color = light.color.to_array();
                // Blender's exporter: W/m^2 to lux for suns, watts to
                // candela (W / 4 pi) for point and spot lights, at 683 lm/W.
                let point = light.energy / (4.0 * std::f32::consts::PI) * LUMENS_PER_WATT;
                let mut def = match light.kind {
                    LightKind::Point => json!({
                        "name": object.name, "type": "point", "color": color, "intensity": point,
                    }),
                    LightKind::Spot => {
                        let outer = (light.spot_angle * 0.5).min(MAX_CONE);
                        let inner = outer * (1.0 - light.spot_blend.max(1.0e-4));
                        json!({
                            "name": object.name, "type": "spot", "color": color, "intensity": point,
                            "spot": { "innerConeAngle": inner, "outerConeAngle": outer },
                        })
                    }
                    LightKind::Sun => json!({
                        "name": object.name, "type": "directional", "color": color,
                        "intensity": light.energy * LUMENS_PER_WATT,
                    }),
                    LightKind::Area => {
                        // KHR_lights_punctual has no area lights. A spot
                        // over the whole hemisphere with the same on-axis
                        // intensity (P / pi for a Lambertian emitter) stands
                        // in; the extras below restore the real light.
                        self.notes.push(format!(
                            "Area light `{}` written as a hemisphere spot light for other apps (glTF has no area lights)",
                            object.name
                        ));
                        json!({
                            "name": object.name, "type": "spot", "color": color,
                            "intensity": light.energy / std::f32::consts::PI * LUMENS_PER_WATT,
                            "spot": {
                                "innerConeAngle": 0.0,
                                "outerConeAngle": MAX_CONE,
                            },
                        })
                    }
                };
                // Values glTF cannot hold (area shape, soft shadow radius,
                // sun angle) travel in extras for a lossless round trip.
                let mut extras = Map::new();
                extras.insert(LIGHT_EXTRAS.into(), serde_json::to_value(light)?);
                def["extras"] = Value::Object(extras);
                self.lights.push(def);
                node.extensions.insert(
                    "KHR_lights_punctual".into(),
                    json!({ "light": self.lights.len() - 1 }),
                );
            }
            _ => {}
        }
        Ok(node)
    }

    /// The glTF mesh of a mesh or part object: its evaluated mesh (modifiers
    /// applied, parts as their tessellation) with one primitive per material
    /// slot its faces use, each with that slot's material.
    fn mesh(&mut self, object: &Object) -> Result<Option<usize>> {
        let Some(mesh_id) = object.mesh_id() else {
            self.notes.push(format!(
                "Part `{}` has no tessellation yet; exported as an empty node",
                object.name
            ));
            return Ok(None);
        };
        let Some(evaluated) = self.scene.evaluated_mesh(object.id, EvalMode::Viewport) else {
            return Ok(None);
        };
        let slots = object.data.material_ids().to_vec();
        let unmodified = match &object.data {
            ObjectData::Mesh { modifiers, .. } => modifiers.is_empty(),
            _ => true,
        };
        let key = (mesh_id, slots.clone());
        if unmodified && let Some(&index) = self.meshes.get(&key) {
            return Ok(Some(index));
        }
        let parts = primitives(evaluated, slots.len());
        if parts.is_empty() {
            return Ok(None);
        }
        let mut defs = Vec::with_capacity(parts.len());
        for (slot, data) in parts {
            let textured = !data.uvs.is_empty();
            let material = match slots.get(slot) {
                Some(&id) => Some(self.material(id, textured)?),
                None => None,
            };
            let vertex_count = data.positions.len() / 3;
            let mut attributes = BTreeMap::new();
            attributes.insert(
                "POSITION".into(),
                self.bin
                    .floats(&data.positions, "VEC3", Some(ARRAY_BUFFER), true),
            );
            attributes.insert(
                "NORMAL".into(),
                self.bin
                    .floats(&data.normals, "VEC3", Some(ARRAY_BUFFER), false),
            );
            for (set, uvs) in data.uvs.iter().enumerate() {
                attributes.insert(
                    format!("TEXCOORD_{set}"),
                    self.bin.floats(uvs, "VEC2", Some(ARRAY_BUFFER), false),
                );
            }
            let indices = self.bin.indices(&data.indices, vertex_count);
            defs.push(PrimitiveDef {
                attributes,
                indices: Some(indices),
                material,
                mode: None,
                targets: Vec::new(),
                extensions: Map::new(),
            });
        }
        let name = self
            .scene
            .mesh(mesh_id)
            .map_or_else(|| object.name.clone(), |data| data.name.clone());
        self.root.meshes.push(MeshDef {
            name: Some(name),
            primitives: defs,
        });
        let index = self.root.meshes.len() - 1;
        if unmodified {
            self.meshes.insert(key, index);
        }
        Ok(Some(index))
    }

    fn material(&mut self, id: u64, textured: bool) -> Result<usize> {
        if let Some(&index) = self.materials.get(&(id, textured)) {
            return Ok(index);
        }
        let data = self
            .scene
            .material(id)
            .context("An object refers to a missing material")?;
        let def = export_material(
            &data.material,
            &data.name,
            textured,
            &mut self.images,
            &mut self.used,
            &mut self.notes,
        )?;
        self.root.materials.push(def);
        let index = self.root.materials.len() - 1;
        self.materials.insert((id, textured), index);
        Ok(index)
    }

    fn animation(
        &mut self,
        order: &[&Object],
        placements: &[(Option<&Object>, Vec<&Object>)],
    ) -> Result<()> {
        let scene = self.scene;
        if !scene.animation.has_keys() {
            return Ok(());
        }
        let fps = scene.animation.fps;
        let animated = |a: &Object| TransformCurves::of(scene, a).is_animated();
        let first_key = placements
            .iter()
            .flat_map(|(_, chain)| chain.iter())
            .flat_map(|a| {
                let curves = TransformCurves::of(scene, a);
                curves.curves().map(|c| c.keys[0].frame).collect::<Vec<_>>()
            })
            .fold(f32::INFINITY, f32::min);
        // glTF time 0 is frame 0, as in Blender, so frames line up both
        // ways. glTF times cannot be negative: earlier keys shift.
        let origin = first_key.min(0.0);
        if origin < 0.0 {
            self.notes.push(format!(
                "Keys before frame 0: glTF time 0 is frame {origin}"
            ));
        }
        let mut channels = Vec::new();
        let mut sampled = Vec::new();
        let mut other = 0;
        for (index, object) in order.iter().enumerate() {
            other += scene.animation.action(object.id).map_or(0, |action| {
                action
                    .curves
                    .iter()
                    .filter(|c| !c.path.starts_with("transform.") && !c.keys.is_empty())
                    .count()
            });
            let (parent, chain) = &placements[index];
            if !chain.iter().any(|a| animated(a)) {
                continue;
            }
            let (_, _, _, exact) = local_trs(*parent, chain, None);
            let simple = chain.len() == 1
                && exact
                && (parent.map_or(Mat4::IDENTITY, |p| Mat4::from_quat(correction(p)))
                    * object.parent_inverse)
                    .abs_diff_eq(Mat4::IDENTITY, 1.0e-6);
            let mut out = Vec::new();
            if simple {
                let curves = TransformCurves::of(scene, object);
                let k = correction(object);
                let scale_axes = if k == Quat::IDENTITY {
                    [0, 1, 2]
                } else {
                    [0, 2, 1]
                };
                let rest = curves.rest;
                out.extend(vec3_channel(
                    "translation",
                    &curves.translation,
                    rest.translation,
                    [0, 1, 2],
                    fps,
                    origin,
                ));
                out.extend(rotation_channel(
                    &curves.rotation,
                    rest.rotation,
                    k.inverse(),
                    fps,
                    origin,
                ));
                out.extend(vec3_channel(
                    "scale",
                    &curves.scale,
                    rest.scale,
                    scale_axes,
                    fps,
                    origin,
                ));
            } else {
                let frames = sample_frames(
                    chain
                        .iter()
                        .flat_map(|a| TransformCurves::of(scene, a).curves().collect::<Vec<_>>()),
                );
                let times: Vec<f32> = frames.iter().map(|f| (f - origin) / fps).collect();
                let mut t = Vec::new();
                let mut r = Vec::new();
                let mut s = Vec::new();
                let mut previous = Quat::IDENTITY;
                for &frame in &frames {
                    let (translation, mut rotation, scale, _) =
                        local_trs(*parent, chain, Some((frame, scene)));
                    if rotation.dot(previous) < 0.0 {
                        rotation = -rotation;
                    }
                    previous = rotation;
                    t.extend_from_slice(&translation.to_array());
                    r.extend_from_slice(&rotation.to_array());
                    s.extend_from_slice(&scale.to_array());
                }
                for (path, values) in [("translation", t), ("rotation", r), ("scale", s)] {
                    out.push((
                        ChannelOut {
                            path,
                            interpolation: Interp::Linear,
                            times: times.clone(),
                            values,
                        },
                        true,
                    ));
                }
            }
            if out.iter().any(|(_, was_sampled)| *was_sampled) {
                sampled.push(object.name.clone());
            }
            for (channel, _) in out {
                channels.push((index, channel));
            }
        }
        if other > 0 {
            self.notes.push(format!(
                "{other} animated non-transform value{} (materials, lights, visibility) not exported",
                if other == 1 { "" } else { "s" }
            ));
        }
        if !sampled.is_empty() {
            self.notes.push(format!(
                "Animation of {} sampled at every frame (glTF has no eased curves, Euler rotation or parent offsets)",
                sampled.join(", ")
            ));
        }
        if channels.is_empty() {
            return Ok(());
        }
        let mut animation = AnimationDef {
            name: Some("Animation".into()),
            ..AnimationDef::default()
        };
        for (node, channel) in channels {
            let input = self.bin.floats(&channel.times, "SCALAR", None, true);
            let kind = if channel.path == "rotation" {
                "VEC4"
            } else {
                "VEC3"
            };
            let output = self.bin.floats(&channel.values, kind, None, false);
            animation.samplers.push(AnimationSampler {
                input,
                interpolation: Some(channel.interpolation.name().into()),
                output,
            });
            animation.channels.push(Channel {
                sampler: animation.samplers.len() - 1,
                target: ChannelTarget {
                    node: Some(node),
                    path: channel.path.into(),
                },
            });
        }
        self.root.animations.push(animation);
        Ok(())
    }

    fn finish(mut self, objects: Vec<String>) -> Result<GltfExport> {
        if !self.lights.is_empty() {
            self.root.extensions.insert(
                "KHR_lights_punctual".into(),
                json!({ "lights": std::mem::take(&mut self.lights) }),
            );
            self.used.insert("KHR_lights_punctual".into());
        }
        if !self.images.png.is_empty() {
            self.root.samplers.push(SamplerDef {
                mag_filter: Some(9729),
                min_filter: Some(9987),
                wrap_s: None,
                wrap_t: None,
            });
            for (index, (name, png)) in std::mem::take(&mut self.images.png).into_iter().enumerate()
            {
                let image = if self.binary {
                    ImageDef {
                        name: Some(name),
                        uri: None,
                        mime_type: Some("image/png".into()),
                        buffer_view: Some(self.bin.view(&png, None)),
                    }
                } else {
                    ImageDef {
                        name: Some(name),
                        uri: Some(to_data_uri("image/png", &png)),
                        mime_type: None,
                        buffer_view: None,
                    }
                };
                self.root.images.push(image);
                self.root.textures.push(TextureDef {
                    sampler: Some(0),
                    source: Some(index),
                    extensions: Map::new(),
                });
            }
        }
        self.root.extensions_used = self.used.iter().cloned().collect();
        let BinWriter {
            data,
            views,
            accessors,
        } = std::mem::take(&mut self.bin);
        self.root.buffer_views = views;
        self.root.accessors = accessors;
        if !data.is_empty() {
            self.root.buffers.push(Buffer {
                uri: (!self.binary).then(|| to_data_uri("application/octet-stream", &data)),
                byte_length: data.len(),
            });
        }
        let bytes = if self.binary {
            let json = serde_json::to_vec(&self.root).context("Could not encode glTF JSON")?;
            write_glb(&json, &data)
        } else {
            serde_json::to_vec_pretty(&self.root).context("Could not encode glTF JSON")?
        };
        ensure!(
            bytes.len() as u64 <= crate::scene::MAX_FILE_BYTES,
            "glTF export exceeds the 256 MiB limit"
        );
        Ok(GltfExport {
            bytes,
            objects,
            notes: self.notes,
        })
    }
}
