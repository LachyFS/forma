//! Ray traversal of the wgpu renderer: which acceleration structure a device
//! uses, its WGSL, its binding (2) and its GPU resources.
//!
//! Every traversal reports the same closest hit as the reference binary BVH
//! up to ties, so the estimator and its random sequence do not change; the
//! hardware path's intersection test differs from `triangle_hit` only by
//! rounding.
use anyhow::{Context, Result, bail};
use meshmallow_core::{Pass, Scene};
use wgpu::util::DeviceExt;

use crate::{
    Traversal,
    bvh::{Geometry, Triangle},
    wide_bvh::{self, WideBvh},
};

impl Traversal {
    /// `MESHMALLOW_TRAVERSAL`, defaulting to `Auto`.
    pub fn from_env() -> Result<Self> {
        match std::env::var("MESHMALLOW_TRAVERSAL") {
            Ok(value) => value.parse().context("Invalid MESHMALLOW_TRAVERSAL"),
            Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Err(error) => Err(error).context("Invalid MESHMALLOW_TRAVERSAL"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hardware => "hardware",
            Self::Wide => "wide",
            Self::Binary => "binary",
        }
    }

    /// The traversal this adapter runs for the request: `Auto` takes
    /// hardware ray queries where the adapter has them, else the wide BVH.
    /// An explicit hardware request on an adapter without them is an error.
    pub(crate) fn resolve(self, adapter: &wgpu::Adapter) -> Result<Self> {
        self.resolve_features(adapter.features(), &adapter.get_info().name)
    }

    /// `resolve` for a device or adapter with `features`, named `name`.
    pub(crate) fn resolve_features(self, features: wgpu::Features, name: &str) -> Result<Self> {
        let hardware = cfg!(not(target_family = "wasm"))
            && features.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY);
        Ok(match self {
            Self::Auto if hardware => Self::Hardware,
            Self::Auto => Self::Wide,
            Self::Hardware if !hardware => {
                bail!("{name} has no hardware ray queries; use the wide or binary traversal")
            }
            explicit => explicit,
        })
    }

    pub(crate) fn features(self) -> wgpu::Features {
        match self {
            Self::Hardware => wgpu::Features::EXPERIMENTAL_RAY_QUERY,
            _ => wgpu::Features::empty(),
        }
    }

    pub(crate) fn experimental(self) -> wgpu::ExperimentalFeatures {
        match self {
            // SAFETY: wgpu's ray queries are experimental. The renderer uses
            // only the documented subset: one opaque triangle BLAS, one
            // instance, and queries initialized and proceeded before reading.
            Self::Hardware => unsafe { wgpu::ExperimentalFeatures::enabled() },
            _ => wgpu::ExperimentalFeatures::disabled(),
        }
    }

    pub(crate) fn limits(self, limits: wgpu::Limits, supported: &wgpu::Limits) -> wgpu::Limits {
        match self {
            Self::Hardware => limits.using_acceleration_structure_values(supported.clone()),
            _ => limits,
        }
    }

    /// Text that must open the module (WGSL enable directives).
    pub(crate) fn prefix(self) -> &'static str {
        match self {
            Self::Hardware => "enable wgpu_ray_query;\n",
            _ => "",
        }
    }

    /// The WGSL defining binding 2 and `trace_scene`.
    pub(crate) fn source(self) -> &'static str {
        match self {
            Self::Hardware => include_str!("traverse_hardware.wgsl"),
            Self::Binary => include_str!("traverse_binary.wgsl"),
            Self::Auto | Self::Wide => include_str!("traverse_wide.wgsl"),
        }
    }

    pub(crate) fn binding(self) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: match self {
                Self::Hardware => wgpu::BindingType::AccelerationStructure {
                    vertex_return: false,
                },
                _ => wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            },
            count: None,
        }
    }

    /// The scene's triangles in this traversal's order, and the wide BVH
    /// when it uses one. Binary keeps `bvh.rs`'s build, which native Metal
    /// shares.
    pub(crate) fn prepare(self, scene: &Scene, pass: Pass) -> (Geometry, Option<WideBvh>) {
        match self {
            Self::Binary => (Geometry::from_scene_for(scene, pass), None),
            Self::Hardware => (Geometry::unsorted(Geometry::collect_for(scene, pass)), None),
            Self::Auto | Self::Wide => {
                let triangles = Geometry::collect_for(scene, pass);
                let wide = wide_bvh::build(&triangles);
                let ordered = wide
                    .order
                    .iter()
                    .map(|&index| triangles[index as usize])
                    .collect();
                (Geometry::unsorted(ordered), Some(wide))
            }
        }
    }
}

impl std::str::FromStr for Traversal {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "hardware" | "rt" => Ok(Self::Hardware),
            "wide" => Ok(Self::Wide),
            "binary" => Ok(Self::Binary),
            _ => bail!("Unknown traversal {value:?}; choose auto, hardware, wide or binary"),
        }
    }
}

impl std::fmt::Display for Traversal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Binding 2's resource.
pub(crate) enum SceneAccel {
    /// The binary BVH's nodes, which live mesh patches refit.
    Binary(wgpu::Buffer),
    Wide(wgpu::Buffer),
    Hardware {
        tlas: wgpu::Tlas,
        // Kept alive with the instance that references them.
        _blas: wgpu::Blas,
        _vertices: wgpu::Buffer,
    },
}

impl SceneAccel {
    pub fn resource(&self) -> wgpu::BindingResource<'_> {
        match self {
            Self::Binary(buffer) | Self::Wide(buffer) => buffer.as_entire_binding(),
            Self::Hardware { tlas, .. } => tlas.as_binding(),
        }
    }

    /// The binary BVH nodes a live mesh patch writes, if this is one.
    pub fn nodes(&self) -> Option<&wgpu::Buffer> {
        match self {
            Self::Binary(buffer) => Some(buffer),
            _ => None,
        }
    }

    /// Upload or build the structure; returns it with the node count the
    /// shaders read from `u.scene.y` (nonzero whenever there are triangles).
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        traversal: Traversal,
        geometry: &Geometry,
        wide: Option<&WideBvh>,
        upload: impl Fn(&[[u32; 4]], &str) -> Result<wgpu::Buffer>,
    ) -> Result<(Self, u32)> {
        match (traversal, wide) {
            (Traversal::Hardware, _) => {
                let accel = hardware(device, queue, &geometry.triangles);
                Ok((accel, u32::from(!geometry.triangles.is_empty())))
            }
            (_, Some(wide)) => Ok((
                Self::Wide(upload(&wide.words, "Meshmallow wide BVH")?),
                wide.node_count,
            )),
            _ => Ok((
                Self::Binary(upload(
                    bytemuck::cast_slice(&geometry.nodes),
                    "Meshmallow BVH",
                )?),
                geometry.nodes.len() as u32,
            )),
        }
    }
}

/// One bottom-level structure of every triangle, already in world space,
/// under one identity instance; built on the GPU before the first sample.
fn hardware(device: &wgpu::Device, queue: &wgpu::Queue, triangles: &[Triangle]) -> SceneAccel {
    // A structure needs geometry; an empty scene never traces (u.scene.x is 0).
    let mut vertices: Vec<[f32; 4]> = triangles
        .iter()
        .flat_map(|t| [t.v0, t.v1, t.v2])
        .map(|v| [v[0], v[1], v[2], 0.0])
        .collect();
    if vertices.is_empty() {
        vertices = vec![[0.0; 4]; 3];
    }
    let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Meshmallow ray tracing vertices"),
        contents: bytemuck::cast_slice(&vertices),
        usage: wgpu::BufferUsages::BLAS_INPUT,
    });
    let size = wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count: vertices.len() as u32,
        index_format: None,
        index_count: None,
        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
    };
    let blas = device.create_blas(
        &wgpu::CreateBlasDescriptor {
            label: Some("Meshmallow scene triangles"),
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        },
        wgpu::BlasGeometrySizeDescriptors::Triangles {
            descriptors: vec![size.clone()],
        },
    );
    let mut tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("Meshmallow scene"),
        max_instances: 1,
        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    });
    tlas[0] = Some(wgpu::TlasInstance::new(
        &blas,
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        0,
        0xff,
        0,
        wgpu::AccelerationStructureInstanceFlags::empty(),
    ));
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("Meshmallow acceleration structure build"),
    });
    encoder.build_acceleration_structures(
        [&wgpu::BlasBuildEntry {
            blas: &blas,
            geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                size: &size,
                vertex_buffer: &vertex_buffer,
                first_vertex: 0,
                vertex_stride: 16,
                index_buffer: None,
                first_index: None,
                transform_buffer: None,
                transform_buffer_offset: None,
            }]),
        }],
        [&tlas],
    );
    queue.submit([encoder.finish()]);
    SceneAccel::Hardware {
        tlas,
        _blas: blas,
        _vertices: vertex_buffer,
    }
}
