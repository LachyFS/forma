//! Fast viewport denoiser: the passes of `gpu_denoise.wgsl` over a Rendered
//! film. Prepare demodulates irradiance by albedo and packs the guides,
//! variance estimates its noise, five a-trous levels filter it under normal,
//! albedo and luminance edge stopping, and finish remodulates and displays
//! it. The film's estimator is
//! never changed, so sampling continues underneath; only the displayed frame
//! is filtered. Works wherever the path tracer does, browsers included.
use crate::{
    gpu_timer::GpuTimer,
    portable::{buffer_layout, storage_texture_layout},
};

/// The shader source appended to the render module.
pub(crate) const SOURCE: &str = include_str!("gpu_denoise.wgsl");
/// A-trous levels: 1, 2, 4, 8 and 16 pixel spacing, a 125 pixel footprint.
const LEVELS: u32 = 5;
/// Compute passes the denoiser records: prepare, variance, the levels and
/// finish.
pub(crate) const PASSES: u32 = LEVELS + 3;

pub(crate) struct GpuDenoiser {
    film_layout: wgpu::BindGroupLayout,
    scratch_layout: wgpu::BindGroupLayout,
    /// Prepare, variance, the a-trous levels and finish, in order.
    steps: Vec<wgpu::ComputePipeline>,
    /// Ping-pong bind groups over two scratch images and the packed guides,
    /// and their pixel count.
    scratch: Option<(u64, [wgpu::BindGroup; 2])>,
}

/// The film a denoising pass reads and the display it writes.
pub(crate) struct FilmBindings<'a> {
    pub uniforms: wgpu::BufferBinding<'a>,
    pub accumulation: &'a wgpu::Buffer,
    pub guides: &'a wgpu::Buffer,
    pub display: &'a wgpu::TextureView,
    pub width: u32,
    pub height: u32,
}

impl GpuDenoiser {
    /// Pipelines from the render module, which includes `SOURCE`.
    pub fn new(device: &wgpu::Device, module: &wgpu::ShaderModule) -> Self {
        let storage = |binding, read_only| {
            buffer_layout(binding, wgpu::BufferBindingType::Storage { read_only })
        };
        // The bindings of the render layout these passes use, nothing more:
        // the scratch images must fit beside them in eight storage buffers.
        let film_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Supersolid denoiser film"),
            entries: &[
                buffer_layout(0, wgpu::BufferBindingType::Uniform),
                storage(4, false),
                storage_texture_layout(5, wgpu::TextureFormat::Rgba8Unorm),
                storage(9, false),
            ],
        });
        let scratch_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Supersolid denoiser scratch"),
            entries: &[storage(0, true), storage(1, false), storage(2, false)],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Supersolid denoiser layout"),
            bind_group_layouts: &[Some(&film_layout), None, Some(&scratch_layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str, step: Option<u32>| {
            let constants = step.map(|step| [("DENOISE_STEP", f64::from(step))]);
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: constants.as_ref().map_or(&[], |c| c.as_slice()),
                    ..Default::default()
                },
                cache: None,
            })
        };
        let mut steps = vec![
            pipeline("denoise_prepare", None),
            pipeline("denoise_variance", None),
        ];
        steps.extend((0..LEVELS).map(|level| pipeline("denoise_atrous", Some(1 << level))));
        steps.push(pipeline("denoise_finish", None));
        Self {
            steps,
            film_layout,
            scratch_layout,
            scratch: None,
        }
    }

    /// Record the denoiser into `encoder` after the film's last sample, one
    /// compute pass per step. It overwrites the film's display texture.
    /// With a timer, step `i` is timed as pass `first_pass + i`.
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        film: FilmBindings<'_>,
        timer: Option<(&GpuTimer, u32)>,
    ) {
        let pixels = u64::from(film.width) * u64::from(film.height);
        if self
            .scratch
            .as_ref()
            .is_none_or(|(size, _)| *size != pixels)
        {
            let image = |label, bytes| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: pixels * bytes,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                })
            };
            let images = [
                image("Supersolid denoiser ping", 16),
                image("Supersolid denoiser pong", 16),
            ];
            let features = image("Supersolid denoiser guides", 8);
            let group = |input: &wgpu::Buffer, output: &wgpu::Buffer| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("Supersolid denoiser scratch"),
                    layout: &self.scratch_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: input.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: output.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: features.as_entire_binding(),
                        },
                    ],
                })
            };
            // [0] reads ping and writes pong; [1] the reverse.
            let groups = [group(&images[0], &images[1]), group(&images[1], &images[0])];
            self.scratch = Some((pixels, groups));
        }
        let Some((_, scratch)) = &self.scratch else {
            return;
        };
        let film_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Supersolid denoiser film"),
            layout: &self.film_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(film.uniforms),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: film.accumulation.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(film.display),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: film.guides.as_entire_binding(),
                },
            ],
        });
        let groups = (film.width.div_ceil(8), film.height.div_ceil(8));
        // Each step reads what the one before it wrote: prepare writes ping,
        // the next step reads ping and writes pong, and so on.
        for (index, pipeline) in (0..).zip(&self.steps) {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Supersolid viewport denoiser"),
                timestamp_writes: timer.map(|(timer, first)| timer.writes(first + index)),
            });
            pass.set_bind_group(0, &film_group, &[]);
            pass.set_bind_group(2, &scratch[(index as usize + 1) % 2], &[]);
            pass.set_pipeline(pipeline);
            pass.dispatch_workgroups(groups.0, groups.1, 1);
        }
    }
}
