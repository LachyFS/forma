//! A hardware-traced scene that stays on the GPU between edits.
//!
//! Every mesh has one bottom-level structure in its own space, named by
//! [`supersolid_core::SharedMesh::id`], so moving an object builds nothing
//! but the small structure over all objects. Shading data is in world space,
//! which keeps the shaders the same for every traversal: each object has a
//! block of the triangle buffer, written again only when something its
//! triangles are made from changed.
//!
//! An instance carries the start of its object's block as its custom data,
//! and a hit's triangle is that plus the primitive index.
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use supersolid_core::{MeshInstance, Pass, Scene};
use wgpu::util::DeviceExt;

use crate::bvh::{MeshGeometry, ObjectTriangles, Triangle, slot_materials};
use crate::lights::{EmissiveGeometry, EmissivePart};

/// Instance custom data has 24 bits.
const MOST_TRIANGLES: u64 = 1 << 24;
/// Updates a mesh's prepared triangles are kept for after their last use, so
/// a drag prepares them once.
const KEEP_PREPARED: u64 = 8;
/// Blocks of at least this many triangles are made on several threads.
const PARALLEL: usize = 32_768;

/// A mesh's structure: the mesh, and for an object scaled flat (which no
/// instance transform can describe) a hash of its transform.
type ShapeKey = (u64, u64);

struct Shape {
    blas: wgpu::Blas,
    triangles: u32,
    /// The mesh's triangles, for objects whose block has to be written.
    prepared: Option<MeshGeometry>,
    used: u64,
    prepared_used: u64,
}

/// Where one object's triangles are, and what they were made from.
struct Block {
    made_from: u64,
    shape: ShapeKey,
    first: u32,
    count: u32,
    room: u32,
    lights: EmissivePart,
}

pub(crate) struct HardwareScene {
    triangles: wgpu::Buffer,
    /// Triangles the buffer has room for, and the start of its free end.
    room: u32,
    end: u32,
    blocks: HashMap<u64, Block>,
    shapes: HashMap<ShapeKey, Shape>,
    tlas: wgpu::Tlas,
    updates: u64,
}

/// What an update found.
pub(crate) struct Updated {
    pub triangles: u32,
    pub lights: u32,
    pub emissive: EmissiveGeometry,
}

struct Drawn<'a> {
    index: usize,
    instance: MeshInstance<'a>,
    shape: ShapeKey,
    made_from: u64,
}

impl HardwareScene {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            triangles: triangle_buffer(device, 1),
            room: 1,
            end: 0,
            blocks: HashMap::new(),
            shapes: HashMap::new(),
            tlas: top_level(device, 16),
            updates: 0,
        }
    }

    pub fn triangles(&self) -> &wgpu::Buffer {
        &self.triangles
    }

    pub fn tlas(&self) -> &wgpu::Tlas {
        &self.tlas
    }

    /// Brings the GPU up to `scene`. After an error the scene is unusable.
    pub fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        pass: Pass,
    ) -> Result<Updated> {
        self.updates += 1;
        let drawn = drawn(scene, pass);
        let mut builds = Vec::new();
        for object in &drawn {
            self.prepare_shape(device, object, &mut builds);
        }
        self.make_room(device, scene, &drawn)?;
        for object in &drawn {
            self.write_block(queue, scene, object);
        }

        let mut instances = Vec::with_capacity(drawn.len());
        for object in &drawn {
            let shape = &self.shapes[&object.shape];
            if shape.triangles > 0 {
                let place = if object.shape.1 == 0 {
                    object.instance.world_transform
                } else {
                    Mat4::IDENTITY
                };
                let first = self.blocks[&object.instance.object.id].first;
                instances.push(instance(&shape.blas, place, first));
            }
        }
        if instances.is_empty() {
            // A structure needs geometry; an empty scene never traces.
            let blas = bottom_level(device, vec![[0.0; 4]; 3], &mut builds);
            instances.push(instance(&blas, Mat4::IDENTITY, 0));
        }
        if instances.len() > self.tlas.get().len() {
            self.tlas = top_level(device, instances.len().next_power_of_two() as u32);
        }
        let slots = self.tlas.get().len();
        let mut instances = instances.into_iter();
        for slot in 0..slots {
            self.tlas[slot] = instances.next();
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Supersolid acceleration structure build"),
        });
        let builds: Vec<_> = builds.iter().map(Build::entry).collect();
        encoder.build_acceleration_structures(&builds, [&self.tlas]);
        queue.submit([encoder.finish()]);

        // Structures of meshes that are gone, and preparation not needed
        // lately, go. Blocks of hidden objects stay: they may come back.
        let updates = self.updates;
        self.shapes.retain(|_, shape| {
            if updates - shape.prepared_used >= KEEP_PREPARED {
                shape.prepared = None;
            }
            shape.used == updates
        });
        let blocks = drawn.iter().map(|object| {
            let block = &self.blocks[&object.instance.object.id];
            (block.first, &block.lights)
        });
        let emissive = EmissiveGeometry::join(blocks.clone());
        Ok(Updated {
            triangles: drawn
                .iter()
                .map(|object| self.shapes[&object.shape].triangles)
                .sum(),
            lights: blocks.map(|(_, part)| part.candidates).sum(),
            emissive,
        })
    }

    fn prepare_shape(&mut self, device: &wgpu::Device, object: &Drawn, builds: &mut Vec<Build>) {
        if let Some(shape) = self.shapes.get_mut(&object.shape) {
            shape.used = self.updates;
            return;
        }
        let mesh = object.instance.mesh;
        // A drag changes one mesh again and again; most of the preparation
        // stays as it was.
        let before = self
            .blocks
            .get(&object.instance.object.id)
            .and_then(|block| self.shapes.get(&block.shape))
            .and_then(|shape| shape.prepared.as_ref());
        let prepared = MeshGeometry::after(object.instance.shared, before);
        let place = |vertex: u32| {
            let p = mesh.positions[vertex as usize];
            let p = if object.shape.1 == 0 {
                p
            } else {
                object.instance.world_transform.transform_point3(p)
            };
            p.extend(0.0).to_array()
        };
        let vertices: Vec<[f32; 4]> = prepared
            .corners()
            .flat_map(|corners| corners.map(place))
            .collect();
        let triangles = (vertices.len() / 3) as u32;
        let blas = if triangles == 0 {
            bottom_level(device, vec![[0.0; 4]; 3], builds)
        } else {
            bottom_level(device, vertices, builds)
        };
        self.shapes.insert(
            object.shape,
            Shape {
                blas,
                triangles,
                prepared: Some(prepared),
                used: self.updates,
                prepared_used: self.updates,
            },
        );
    }

    /// Finds a place for every block that needs one, in a larger buffer when
    /// this one is full.
    fn make_room(&mut self, device: &wgpu::Device, scene: &Scene, drawn: &[Drawn]) -> Result<()> {
        self.blocks.retain(|id, _| scene.object(*id).is_some());
        let mut end = u64::from(self.end);
        let mut moves = Vec::new();
        for object in drawn {
            let id = object.instance.object.id;
            let count = self.shapes[&object.shape].triangles;
            let room = match self.blocks.get(&id) {
                Some(block) if count <= block.room => continue,
                // It grew once and may again.
                Some(_) => count + count / 4 + 64,
                None => count,
            };
            moves.push((id, end, room));
            end += u64::from(room);
        }
        if end > u64::from(self.room) {
            // Everything moves, without the gaps.
            self.blocks.clear();
            moves.clear();
            end = 0;
            for object in drawn {
                let count = self.shapes[&object.shape].triangles;
                moves.push((object.instance.object.id, end, count));
                end += u64::from(count);
            }
            ensure!(
                end < MOST_TRIANGLES,
                "The scene has {end} triangles, more than hardware ray tracing can address"
            );
            let limit = device
                .limits()
                .max_storage_buffer_binding_size
                .min(device.limits().max_buffer_size);
            let size = std::mem::size_of::<Triangle>() as u64;
            ensure!(
                end * size <= limit,
                "Supersolid triangles requires {} bytes, exceeding this GPU's {limit} byte \
                 storage-buffer limit",
                end * size
            );
            let spare = end / 4 + 4096;
            self.room = (end + spare)
                .min(limit / size)
                .min(MOST_TRIANGLES - 1)
                .max(1) as u32;
            self.triangles = triangle_buffer(device, self.room);
        }
        for (id, first, room) in moves {
            self.blocks.insert(
                id,
                Block {
                    // Nothing is there yet.
                    made_from: 0,
                    shape: (0, 0),
                    first: first as u32,
                    count: 0,
                    room,
                    lights: EmissivePart::default(),
                },
            );
        }
        self.end = end as u32;
        Ok(())
    }

    fn write_block(&mut self, queue: &wgpu::Queue, scene: &Scene, object: &Drawn) {
        let block = self.blocks.get_mut(&object.instance.object.id).unwrap();
        if block.made_from == object.made_from {
            return;
        }
        let shape = self.shapes.get_mut(&object.shape).unwrap();
        shape.prepared_used = self.updates;
        let prepared = shape
            .prepared
            .get_or_insert_with(|| MeshGeometry::after(object.instance.shared, None));
        let source = ObjectTriangles::new(scene, object.index, &object.instance, prepared);
        let (triangles, lights) = make(&source);
        if !triangles.is_empty() {
            let offset = u64::from(block.first) * std::mem::size_of::<Triangle>() as u64;
            queue.write_buffer(&self.triangles, offset, bytemuck::cast_slice(&triangles));
        }
        block.made_from = object.made_from;
        block.shape = object.shape;
        block.count = triangles.len() as u32;
        block.lights = lights;
        debug_assert!(block.count <= block.room);
    }
}

/// The objects `pass` draws, in scene order.
fn drawn(scene: &Scene, pass: Pass) -> Vec<Drawn<'_>> {
    let mut drawn = Vec::new();
    for (index, object) in scene.objects.iter().enumerate() {
        if object.data.mesh_id().is_none() || !scene.is_drawn(object.id, pass) {
            continue;
        }
        let Some(instance) = scene.mesh_instance(object.id) else {
            continue;
        };
        let transform = instance.world_transform;
        let mut hasher = DefaultHasher::new();
        for n in transform.to_cols_array() {
            n.to_bits().hash(&mut hasher);
        }
        let flat = if is_flat(transform) {
            hasher.finish() | 1
        } else {
            0
        };
        // Everything `ObjectTriangles` reads.
        instance.shared.id().hash(&mut hasher);
        index.hash(&mut hasher);
        for (slot, material) in slot_materials(scene, &instance) {
            slot.hash(&mut hasher);
            (material.shader == supersolid_core::ShaderKind::Custom).hash(&mut hasher);
            for n in [
                material.base_color.to_array(),
                material.emission().to_array(),
                [
                    material.resolved_metalness(),
                    material.specular_roughness,
                    0.0,
                ],
            ]
            .concat()
            {
                n.to_bits().hash(&mut hasher);
            }
        }
        drawn.push(Drawn {
            index,
            shape: (instance.shared.id(), flat),
            instance,
            made_from: hasher.finish() | 1,
        });
    }
    drawn
}

/// Whether the transform loses a dimension, so that no ray can be taken back
/// through it.
fn is_flat(transform: Mat4) -> bool {
    let axes = [transform.x_axis, transform.y_axis, transform.z_axis].map(|a| a.truncate());
    let volume = axes[0].dot(axes[1].cross(axes[2])).abs();
    let lengths = axes.map(Vec3::length);
    let longest = lengths.into_iter().fold(0.0, f32::max);
    !(volume > lengths.iter().product::<f32>() * 1.0e-5
        && lengths.iter().all(|length| *length > longest * 1.0e-5))
}

/// An object's triangles and the lights among them.
fn make(object: &ObjectTriangles) -> (Vec<Triangle>, EmissivePart) {
    let count = object.len();
    if count < PARALLEL {
        let triangles: Vec<Triangle> = (0..count).map(|index| object.get(index)).collect();
        let lights = EmissivePart::new(&triangles);
        return (triangles, lights);
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let chunk = count.div_ceil(threads);
    let mut triangles = vec![Triangle::default(); count];
    let mut lights = EmissivePart::default();
    std::thread::scope(|scope| {
        let parts: Vec<_> = triangles
            .chunks_mut(chunk)
            .enumerate()
            .map(|(part, out)| {
                scope.spawn(move || {
                    let first = part * chunk;
                    for (offset, triangle) in out.iter_mut().enumerate() {
                        *triangle = object.get(first + offset);
                    }
                    (first as u32, EmissivePart::new(out))
                })
            })
            .collect();
        for part in parts {
            let (first, part) = part.join().expect("a triangle thread panicked");
            lights.append(first, &part);
        }
    });
    (triangles, lights)
}

fn triangle_buffer(device: &wgpu::Device, room: u32) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Supersolid triangles"),
        size: u64::from(room) * std::mem::size_of::<Triangle>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn top_level(device: &wgpu::Device, max_instances: u32) -> wgpu::Tlas {
    device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("Supersolid scene"),
        max_instances,
        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    })
}

fn instance(blas: &wgpu::Blas, transform: Mat4, first: u32) -> wgpu::TlasInstance {
    let rows = transform.transpose().to_cols_array();
    wgpu::TlasInstance::new(
        blas,
        std::array::from_fn(|k| rows[k]),
        first,
        0xff,
        0,
        wgpu::AccelerationStructureInstanceFlags::empty(),
    )
}

/// A bottom-level structure to build, with what the build reads.
struct Build {
    blas: wgpu::Blas,
    size: wgpu::BlasTriangleGeometrySizeDescriptor,
    vertices: wgpu::Buffer,
}

impl Build {
    fn entry(&self) -> wgpu::BlasBuildEntry<'_> {
        wgpu::BlasBuildEntry {
            blas: &self.blas,
            geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                size: &self.size,
                vertex_buffer: &self.vertices,
                first_vertex: 0,
                vertex_stride: 16,
                index_buffer: None,
                first_index: None,
                transform_buffer: None,
                transform_buffer_offset: None,
            }]),
        }
    }
}

/// A structure over `vertices`, three to a triangle; queued in `builds`.
fn bottom_level(
    device: &wgpu::Device,
    vertices: Vec<[f32; 4]>,
    builds: &mut Vec<Build>,
) -> wgpu::Blas {
    let size = wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count: vertices.len() as u32,
        index_format: None,
        index_count: None,
        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
    };
    let blas = device.create_blas(
        &wgpu::CreateBlasDescriptor {
            label: Some("Supersolid mesh"),
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        },
        wgpu::BlasGeometrySizeDescriptors::Triangles {
            descriptors: vec![size.clone()],
        },
    );
    builds.push(Build {
        blas: blas.clone(),
        size,
        vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Supersolid ray tracing vertices"),
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::BLAS_INPUT,
        }),
    });
    blas
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::{Primitive, ShaderKind};

    #[test]
    fn only_what_changed_is_made_again() {
        let mut scene = Scene::default();
        let id = scene.add(Primitive::Cube);
        let keys = |scene: &Scene| -> Vec<(ShapeKey, u64)> {
            drawn(scene, Pass::Viewport)
                .iter()
                .map(|object| (object.shape, object.made_from))
                .collect()
        };
        let before = keys(&scene);
        assert_eq!(before, keys(&scene.clone()));
        scene.object_mut(id).unwrap().transform.translation.x += 1.0;
        let moved = keys(&scene);
        let last = before.len() - 1;
        assert_eq!(moved[..last], before[..last]);
        assert_eq!(moved[last].0, before[last].0, "the mesh is the same");
        assert_ne!(moved[last].1, before[last].1);
        scene.object_material_mut(id).unwrap().shader = ShaderKind::Custom;
        assert_ne!(keys(&scene)[last].1, moved[last].1);
        // Pressed flat it needs a structure of its own.
        scene.object_mut(id).unwrap().transform.scale.y = 0.0;
        let flat = keys(&scene);
        assert_eq!(flat[last].0.0, before[last].0.0);
        assert_ne!(flat[last].0.1, 0);
    }

    #[test]
    fn flat_transforms_are_told_from_long_ones() {
        assert!(!is_flat(Mat4::IDENTITY));
        assert!(!is_flat(Mat4::from_scale(Vec3::new(100.0, 0.01, -1.0))));
        assert!(!is_flat(Mat4::from_scale(Vec3::splat(1.0e-6))));
        assert!(is_flat(Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0))));
        assert!(is_flat(Mat4::from_scale(Vec3::ZERO)));
        assert!(is_flat(Mat4::from_scale(Vec3::NAN)));
    }

    #[test]
    fn blocks_made_on_threads_match_the_serial_ones() {
        let mut scene = Scene::default();
        let id = scene.add(Primitive::Cube);
        scene.object_material_mut(id).unwrap().emission_luminance = 3.0;
        let instance = scene.mesh_instance(id).unwrap();
        // One cube's faces, repeated past the threshold.
        let mut mesh = supersolid_core::Mesh::clone(instance.mesh);
        while mesh.faces.len() * 2 < PARALLEL + 1000 {
            mesh.faces.extend(mesh.faces.clone());
        }
        let prepared = MeshGeometry::new(&mesh);
        let source = ObjectTriangles::new(&scene, 0, &instance, &prepared);
        assert!(source.len() >= PARALLEL);
        let (triangles, lights) = make(&source);
        let serial: Vec<Triangle> = (0..source.len()).map(|k| source.get(k)).collect();
        assert!(
            bytemuck::cast_slice::<_, u8>(&triangles) == bytemuck::cast_slice::<_, u8>(&serial)
        );
        let whole = EmissivePart::new(&serial);
        assert_eq!(lights.candidates, whole.candidates);
        assert!(lights.triangles == whole.triangles);
        assert_eq!((lights.min, lights.max), (whole.min, whole.max));
    }
}
