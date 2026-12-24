//! The scatter pass that writes a live mesh [`Patch`] into the GPU arrays.
use anyhow::Result;
use bytemuck::Pod;

use crate::{
    live::Patch,
    portable::{buffer_layout, checked_gpu, pipeline, portable_source},
};

/// Threads per row of a patch dispatch (65535 workgroups of 64).
const ROW: u32 = 65_535 * 64;

pub(crate) struct Patcher {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    counts: wgpu::Buffer,
    triangle_slots: Growable,
    triangle_data: Growable,
    node_slots: Growable,
    node_data: Growable,
}

/// A storage buffer reused across patches, grown when a patch outgrows it.
struct Growable {
    buffer: wgpu::Buffer,
    label: &'static str,
}

impl Growable {
    fn new(device: &wgpu::Device, label: &'static str) -> Self {
        Self {
            buffer: storage(device, 256, label),
            label,
        }
    }

    fn write<T: Pod>(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, values: &[T]) {
        let bytes: &[u8] = bytemuck::cast_slice(values);
        if bytes.is_empty() {
            return;
        }
        if bytes.len() as u64 > self.buffer.size() {
            let size = (bytes.len() as u64).next_power_of_two().max(256);
            self.buffer = storage(device, size, self.label);
        }
        queue.write_buffer(&self.buffer, 0, bytes);
    }
}

fn storage(device: &wgpu::Device, size: u64, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl Patcher {
    pub fn new(device: &wgpu::Device) -> Result<Self> {
        checked_gpu(device, "Prepare live mesh updates", || {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Supersolid live mesh patch"),
                source: portable_source(device, include_str!("patch.wgsl").into())?,
            });
            let read = wgpu::BufferBindingType::Storage { read_only: true };
            let write = wgpu::BufferBindingType::Storage { read_only: false };
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Supersolid live mesh patch bindings"),
                entries: &[
                    buffer_layout(0, wgpu::BufferBindingType::Uniform),
                    buffer_layout(1, write),
                    buffer_layout(2, write),
                    buffer_layout(3, read),
                    buffer_layout(4, read),
                    buffer_layout(5, read),
                    buffer_layout(6, read),
                ],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Supersolid live mesh patch layout"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
            Ok(Self {
                pipeline: pipeline(device, &module, &pipeline_layout, "patch_main"),
                layout,
                counts: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Live mesh patch counts"),
                    size: 16,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                triangle_slots: Growable::new(device, "Live triangle slots"),
                triangle_data: Growable::new(device, "Live triangle data"),
                node_slots: Growable::new(device, "Live node slots"),
                node_data: Growable::new(device, "Live node data"),
            })
        })
    }

    /// Encode `patch` into `encoder`, ahead of the passes that read the
    /// arrays.
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        triangles: &wgpu::Buffer,
        nodes: &wgpu::Buffer,
        patch: &Patch,
    ) {
        if patch.is_empty() {
            return;
        }
        let counts = [
            patch.triangle_slots.len() as u32,
            patch.node_slots.len() as u32,
            0,
            0,
        ];
        queue.write_buffer(&self.counts, 0, bytemuck::cast_slice(&counts));
        self.triangle_slots
            .write(device, queue, &patch.triangle_slots);
        self.triangle_data
            .write(device, queue, &patch.triangle_data);
        self.node_slots.write(device, queue, &patch.node_slots);
        self.node_data.write(device, queue, &patch.node_data);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Supersolid live mesh patch"),
            layout: &self.layout,
            entries: &[
                entry(0, &self.counts),
                entry(1, triangles),
                entry(2, nodes),
                entry(3, &self.triangle_slots.buffer),
                entry(4, &self.triangle_data.buffer),
                entry(5, &self.node_slots.buffer),
                entry(6, &self.node_data.buffer),
            ],
        });
        let threads = counts[0].max(counts[1]);
        let groups = threads.div_ceil(64);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Supersolid live mesh patch"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(groups.min(65_535), threads.div_ceil(ROW), 1);
    }
}

fn entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}
