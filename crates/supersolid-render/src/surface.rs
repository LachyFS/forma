//! Frames the macOS compositor shows without them ever leaving the GPU.
//!
//! The finished film is drawn once more into a pixel buffer whose memory
//! GPUI's own Metal renderer can sample (`Window::paint_surface`). Reading the
//! film back instead, swizzling it and uploading it to GPUI's atlas moves
//! every pixel through the CPU five times: several milliseconds a frame at
//! full size, some of them on the UI thread.
use anyhow::{Context, Result, anyhow, ensure};
use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::CFDictionary,
    number::CFNumber,
    string::CFString,
};
use core_video::{
    pixel_buffer::{CVPixelBuffer, CVPixelBufferKeys, CVPixelBufferRef, kCVPixelFormatType_32BGRA},
    pixel_buffer_pool::CVPixelBufferPool,
};
use objc2::{
    encode::{Encoding, RefEncode},
    msg_send,
    rc::Retained,
    runtime::ProtocolObject,
};
use objc2_metal::{
    MTLPixelFormat, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureType,
    MTLTextureUsage,
};

use crate::portable::portable_source;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// One triangle over the whole target, taking each pixel from the film.
const COPY: &str = "@group(0) @binding(0) var film: texture_2d<f32>;
@vertex fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn copy(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4(textureLoad(film, vec2<i32>(at.xy), 0).rgb, 1.0);
}";

/// A finished frame's pixels, sRGB-encoded BGRA.
#[derive(Clone)]
pub(crate) struct Surface(pub CVPixelBuffer);

// SAFETY: a published pixel buffer is immutable: the GPU has finished writing
// it, and the pool reuses its memory only once every holder, GPUI's texture
// cache included, has let go. CoreVideo's reference counts are thread safe.
unsafe impl Send for Surface {}
unsafe impl Sync for Surface {}

/// Pixel buffers of one size, and the pass that fills them.
pub(crate) struct Surfaces {
    pool: Option<(u32, u32, CVPixelBufferPool)>,
    bindings: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

// SAFETY: the pool is only used through `&mut self`, and CoreVideo pools may
// be used from any one thread at a time.
unsafe impl Send for Surfaces {}
unsafe impl Sync for Surfaces {}

/// CoreVideo's opaque IOSurface, for the Metal call that takes one.
#[repr(C)]
struct IoSurface {
    _opaque: [u8; 0],
}

// SAFETY: this is the type encoding of `IOSurfaceRef`.
unsafe impl RefEncode for IoSurface {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__IOSurface", &[]));
}

unsafe extern "C" {
    /// Borrowed from the pixel buffer; null when it has no IOSurface.
    fn CVPixelBufferGetIOSurface(buffer: CVPixelBufferRef) -> *mut IoSurface;
}

impl Surfaces {
    /// `None` on a device that is not Metal.
    pub fn new(device: &wgpu::Device) -> Result<Option<Self>> {
        // SAFETY: only asks which API the device uses.
        if unsafe { device.as_hal::<wgpu::hal::api::Metal>() }.is_none() {
            return Ok(None);
        }
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Supersolid presentation"),
            source: portable_source(device, COPY.into())?,
        });
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Supersolid presentation"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Supersolid presentation"),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Supersolid presentation"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("corner"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("copy"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Ok(Some(Self {
            pool: None,
            bindings,
            pipeline,
        }))
    }

    /// A pixel buffer nothing else holds, and a view to draw into it.
    pub fn acquire(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> Result<(Surface, wgpu::TextureView)> {
        if !matches!(&self.pool, Some((w, h, _)) if (*w, *h) == (width, height)) {
            self.pool = Some((width, height, pool(width, height)?));
        }
        let (_, _, pool) = self.pool.as_ref().context("Missing surface pool")?;
        let buffer = pool
            .create_pixel_buffer()
            .map_err(|status| anyhow!("CoreVideo pixel buffer allocation failed: {status}"))?;
        let texture = texture(device, &buffer, width, height)?;
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok((Surface(buffer), view))
    }

    /// Draws `film` into `target`.
    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        film: &wgpu::TextureView,
        target: &wgpu::TextureView,
    ) {
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Supersolid presentation"),
            layout: &self.bindings,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(film),
            }],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Supersolid presentation"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn pool(width: u32, height: u32) -> Result<CVPixelBufferPool> {
    let empty = CFDictionary::<CFString, CFType>::from_CFType_pairs(&[]);
    let attributes = CFDictionary::from_CFType_pairs(&[
        (
            CVPixelBufferKeys::PixelFormatType.into(),
            CFNumber::from(kCVPixelFormatType_32BGRA as i64).as_CFType(),
        ),
        (
            CVPixelBufferKeys::Width.into(),
            CFNumber::from(i64::from(width)).as_CFType(),
        ),
        (
            CVPixelBufferKeys::Height.into(),
            CFNumber::from(i64::from(height)).as_CFType(),
        ),
        (
            CVPixelBufferKeys::MetalCompatibility.into(),
            CFBoolean::true_value().as_CFType(),
        ),
        (
            CVPixelBufferKeys::IOSurfaceProperties.into(),
            empty.as_CFType(),
        ),
    ]);
    CVPixelBufferPool::new(None, Some(&attributes))
        .map_err(|status| anyhow!("CoreVideo surface pool creation failed: {status}"))
}

/// The pixel buffer's memory as a render target of `device`.
fn texture(
    device: &wgpu::Device,
    buffer: &CVPixelBuffer,
    width: u32,
    height: u32,
) -> Result<wgpu::Texture> {
    // SAFETY: `buffer` is a live pixel buffer.
    let surface = unsafe { CVPixelBufferGetIOSurface(buffer.as_concrete_TypeRef()) };
    ensure!(!surface.is_null(), "The pixel buffer has no IOSurface");
    let descriptor = MTLTextureDescriptor::new();
    descriptor.setTextureType(MTLTextureType::Type2D);
    descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    // SAFETY: plain sizes, those the pixel buffer was made with.
    unsafe {
        descriptor.setWidth(width as usize);
        descriptor.setHeight(height as usize);
    }
    descriptor.setStorageMode(MTLStorageMode::Shared);
    descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    // SAFETY: the device outlives this call, and the message matches
    // `-[MTLDevice newTextureWithDescriptor:iosurface:plane:]`, which returns
    // an owned texture that keeps the surface alive.
    let raw: Option<Retained<ProtocolObject<dyn MTLTexture>>> = unsafe {
        let hal = device
            .as_hal::<wgpu::hal::api::Metal>()
            .context("Surfaces need a Metal device")?;
        let device = &**hal.raw_device();
        msg_send![device, newTextureWithDescriptor: &*descriptor, iosurface: surface, plane: 0usize]
    };
    let raw = raw.context("Metal could not use the pixel buffer")?;
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    // SAFETY: `raw` is a texture of this device with exactly this description.
    // The pass that draws into it clears it first.
    Ok(unsafe {
        let hal = wgpu::hal::metal::Device::texture_from_raw(
            raw,
            FORMAT,
            MTLTextureType::Type2D,
            1,
            1,
            wgpu::hal::CopyExtent {
                width,
                height,
                depth: 1,
            },
            None,
        );
        device.create_texture_from_hal::<wgpu::hal::api::Metal>(
            hal,
            &wgpu::TextureDescriptor {
                label: Some("Supersolid presented frame"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
            wgpu::wgt::TextureUses::UNINITIALIZED,
            true,
        )
    })
}

#[cfg(test)]
mod tests {
    /// Metal gets this shader through the expansion like every other one.
    #[test]
    fn the_copy_expands_to_the_same_two_stages() {
        let module = crate::inlined_module(super::COPY).unwrap();
        let stages: Vec<_> = module
            .entry_points
            .iter()
            .map(|entry| (entry.name.as_str(), entry.stage))
            .collect();
        assert_eq!(
            stages,
            [
                ("corner", naga::ShaderStage::Vertex),
                ("copy", naga::ShaderStage::Fragment)
            ]
        );
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
    }
}
