//! Supersolid patch: drawing for a window that a script works and nobody sees.
//!
//! macOS stops the display link of a hidden window, hands its layer no
//! drawables in time and never reports a presentation. While a window is
//! driven, finished scenes are therefore rendered into textures of our own,
//! by the same code and at the size of the layer, and the time the GPU
//! finished each one is kept. What was painted is kept as well, with the text
//! behind every glyph, so that a script can be told what a person would read.
//!
//! All of it stays off, at the cost of one atomic load per call, until
//! [`begin`] is called.

use super::*;
use gpui::{AtlasKey, AtlasTile, FontId, GlyphId, Hsla, LineLayout, RenderGlyphParams};
use gpui_util::collections::FxHashMap;
use objc2_metal::{MTLBlitCommandEncoder, MTLOrigin, MTLRegion, MTLSize};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};

/// As many as a Metal layer has drawables, so that the app can be as far
/// ahead of the GPU as it could be on a screen, and no further.
const TARGETS: usize = 3;

/// About half a minute of frames at 120 per second.
const REMEMBERED_FRAMES: usize = 4096;

static ON: AtomicBool = AtomicBool::new(false);
static NUMBER: AtomicU64 = AtomicU64::new(0);
static FRAMES: Mutex<VecDeque<Frame>> = Mutex::new(VecDeque::new());
static LEGEND: Mutex<Option<Legend>> = Mutex::new(None);

/// One frame the window drew.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub number: u64,
    /// When the window handed the finished scene over.
    pub drawn: Instant,
    /// When the GPU was done with it, `None` until it is.
    pub finished: Option<Instant>,
    /// Equal for two frames that paint the same things in the same places.
    /// The pixels inside a surface are not part of it.
    pub picture: u64,
    /// Changes when a surface shows another buffer of pixels.
    pub surfaces: u64,
}

/// What one glyph or icon stands for.
#[derive(Clone, Debug, PartialEq)]
pub enum Meaning {
    Text {
        /// The characters this glyph was shaped from.
        text: String,
        /// Where the pen stood, in pixels of the picture.
        baseline: [f32; 2],
        /// How far the pen moved on, in pixels of the picture.
        advance: f32,
        /// The size of the font, in pixels of the picture.
        size: f32,
    },
    Icon {
        /// The path the icon was loaded from.
        path: String,
    },
}

/// Something painted in one colour through a mask: a glyph or an icon.
#[derive(Clone, Debug)]
pub struct Ink {
    pub order: u32,
    pub meaning: Meaning,
    /// Left, top, right and bottom, in pixels of the picture.
    pub bounds: [f32; 4],
    pub clip: [f32; 4],
    pub color: Hsla,
}

/// A filled or bordered box.
#[derive(Clone, Debug)]
pub struct Fill {
    pub order: u32,
    pub bounds: [f32; 4],
    pub clip: [f32; 4],
    /// `None` for a gradient or a pattern.
    pub color: Option<Hsla>,
    pub border: Hsla,
    pub bordered: bool,
}

/// A picture: an image, or the surface another renderer drew.
#[derive(Clone, Debug)]
pub struct Picture {
    pub order: u32,
    pub bounds: [f32; 4],
    pub clip: [f32; 4],
    pub surface: bool,
}

/// Everything the last frame painted that has a meaning of its own.
#[derive(Clone, Debug, Default)]
pub struct Painted {
    pub frame: u64,
    pub width: usize,
    pub height: usize,
    pub ink: Vec<Ink>,
    pub fills: Vec<Fill>,
    pub pictures: Vec<Picture>,
}

/// The pixels of a frame, four bytes each: blue, green, red and alpha.
pub struct Pixels {
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

/// What is needed to read a sprite back: the glyph or icon in each tile of
/// the atlas, and the characters each glyph was shaped from.
#[derive(Default)]
struct Legend {
    tiles: FxHashMap<(AtlasTextureId, u32), AtlasKey>,
    glyphs: FxHashMap<(FontId, GlyphId), String>,
    rasters: FxHashMap<RenderGlyphParams, Raster>,
}

#[derive(Clone, Copy)]
struct Raster {
    /// From the pen to the corner of the glyph's tile, in pixels.
    origin: [f32; 2],
    advance: f32,
}

/// Turns this on for the rest of the process. Call it before the first window
/// opens, or the text drawn until then has no meaning.
pub fn begin() {
    *LEGEND.lock() = Some(Legend::default());
    ON.store(true, Ordering::Release);
}

pub(crate) fn is_on() -> bool {
    ON.load(Ordering::Acquire)
}

/// The number of the last frame drawn, 0 before the first.
pub fn last_frame() -> u64 {
    NUMBER.load(Ordering::Acquire)
}

/// The frames drawn after the one with this number, oldest first.
pub fn frames_after(number: u64) -> Vec<Frame> {
    FRAMES
        .lock()
        .iter()
        .filter(|frame| frame.number > number)
        .copied()
        .collect()
}

pub(crate) fn tile_added(key: AtlasKey, tile: &AtlasTile) {
    if let Some(legend) = LEGEND.lock().as_mut() {
        legend.tiles.insert((tile.texture_id, tile.tile_id.0), key);
    }
}

pub(crate) fn line_shaped(text: &str, line: &LineLayout) {
    let mut starts: Vec<usize> = line
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
        .collect();
    starts.sort_unstable();
    starts.dedup();
    let mut legend = LEGEND.lock();
    let Some(legend) = legend.as_mut() else {
        return;
    };
    for run in &line.runs {
        for glyph in run.glyphs.iter() {
            let next = starts.partition_point(|start| *start <= glyph.index);
            let end = starts.get(next).copied().unwrap_or(text.len());
            if let Some(characters) = text.get(glyph.index..end) {
                legend
                    .glyphs
                    .insert((run.font_id, glyph.id), characters.to_owned());
            }
        }
    }
}

pub(crate) fn glyph_rasterized(
    params: &RenderGlyphParams,
    raster: Bounds<DevicePixels>,
    advance_per_em: f32,
) {
    if let Some(legend) = LEGEND.lock().as_mut() {
        legend.rasters.insert(
            params.clone(),
            Raster {
                origin: [raster.origin.x.0 as f32, raster.origin.y.0 as f32],
                advance: advance_per_em * f32::from(params.font_size) * params.scale_factor,
            },
        );
    }
}

/// What a renderer keeps while its window is driven.
#[derive(Default)]
pub(super) struct Driven {
    targets: Vec<Target>,
    next: usize,
    /// The primitives of the last frame, as the scene had them.
    ink: Vec<gpui::MonochromeSprite>,
    fills: Vec<gpui::Quad>,
    images: Vec<gpui::PolychromeSprite>,
    surfaces: Vec<SurfaceBoundsInOrder>,
}

struct SurfaceBoundsInOrder {
    order: u32,
    bounds: Bounds<ScaledPixels>,
    clip: Bounds<ScaledPixels>,
}

struct Target {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    commands: Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
}

thread_local! {
    /// The window that drew last. Windows live on the main thread, and only
    /// that thread asks for what they drew.
    static LAST: std::cell::RefCell<Option<Driven>> = const { std::cell::RefCell::new(None) };
}

impl MetalRenderer {
    /// Renders `scene` where a presented frame would have gone.
    pub(super) fn draw_driven(&mut self, scene: &Scene) {
        let Some(size) = self.layer.as_ref().map(|layer| layer.drawableSize()) else {
            return;
        };
        let (width, height) = (size.width as usize, size.height as usize);
        if width == 0 || height == 0 {
            return;
        }
        LAST.with_borrow_mut(|last| {
            let driven = last.get_or_insert_with(Driven::default);
            if let Err(error) =
                objc2::rc::autoreleasepool(|_| driven.draw(self, scene, width, height))
            {
                log::error!("failed to render: {error:#}");
            }
        });
    }
}

impl Driven {
    fn draw(
        &mut self,
        renderer: &mut MetalRenderer,
        scene: &Scene,
        width: usize,
        height: usize,
    ) -> Result<()> {
        let drawn = Instant::now();
        if self.targets.first().is_some_and(|target| {
            target.texture.width() != width || target.texture.height() != height
        }) {
            self.targets.clear();
        }
        self.next = (self.next + 1) % TARGETS;
        if self.targets.len() < TARGETS {
            self.next = self.targets.len();
            self.targets.push(Target {
                texture: new_target(renderer, width, height)?,
                commands: None,
            });
        }
        let target = &mut self.targets[self.next];
        if let Some(commands) = target.commands.take() {
            commands.waitUntilCompleted();
        }

        let viewport_size: Size<DevicePixels> = size((width as i32).into(), (height as i32).into());
        let commands = renderer.render_frame(scene, &target.texture, viewport_size)?;
        if !renderer.is_apple_gpu {
            // The processor reads its own copy of a managed texture.
            let blit = commands
                .blitCommandEncoder()
                .context("creating blit command encoder")?;
            blit.synchronizeResource(ProtocolObject::from_ref(&*target.texture));
            blit.endEncoding();
        }

        let number = NUMBER.load(Ordering::Acquire) + 1;
        let finished = RcBlock::new(
            move |_: ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                let finished = Instant::now();
                let mut frames = FRAMES.lock();
                if let Some(frame) = frames.iter_mut().rev().find(|frame| frame.number == number) {
                    frame.finished = Some(finished);
                }
            },
        );
        // SAFETY: Metal copies the live block and invokes it once after this
        // frame completes. It captures a number and locks a static.
        unsafe {
            commands.addCompletedHandler(RcBlock::as_ptr(&finished));
        }

        self.ink.clone_from(&scene.monochrome_sprites);
        self.fills.clone_from(&scene.quads);
        self.images.clone_from(&scene.polychrome_sprites);
        self.surfaces.clear();
        self.surfaces
            .extend(scene.surfaces.iter().map(|surface| SurfaceBoundsInOrder {
                order: surface.order,
                bounds: surface.bounds,
                clip: surface.content_mask.bounds,
            }));
        let picture = self.picture(scene);
        let surfaces = scene.surfaces.iter().fold(0_u64, |hash, surface| {
            let buffer: *const objc2_core_video::CVPixelBuffer = &*surface.image_buffer;
            hash.rotate_left(17) ^ buffer.addr() as u64
        });
        {
            let mut frames = FRAMES.lock();
            if frames.len() == REMEMBERED_FRAMES {
                frames.pop_front();
            }
            frames.push_back(Frame {
                number,
                drawn,
                finished: None,
                picture,
                surfaces,
            });
        }
        NUMBER.store(number, Ordering::Release);
        commands.commit();
        self.targets[self.next].commands = Some(commands);
        Ok(())
    }

    /// A number that changes when anything but the inside of a surface does.
    fn picture(&self, scene: &Scene) -> u64 {
        let (mut paints, mut curves, mut tiles) = (Vec::new(), Vec::new(), Vec::new());
        for path in &scene.paths {
            path.append_to(&mut paints, &mut curves, &mut tiles);
        }
        let mut hash = 0;
        mix(&mut hash, &self.fills);
        mix(&mut hash, &self.ink);
        mix(&mut hash, &self.images);
        mix(&mut hash, &scene.shadows);
        mix(&mut hash, &scene.underlines);
        mix(&mut hash, &paints);
        mix(&mut hash, &curves);
        mix(&mut hash, &tiles);
        for surface in &self.surfaces {
            mix(&mut hash, &[surface.bounds, surface.clip]);
        }
        hash
    }
}

fn new_target(
    renderer: &MetalRenderer,
    width: usize,
    height: usize,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
    let descriptor = MTLTextureDescriptor::new();
    // SAFETY: The dimensions are positive and this descriptor creates a 2D texture.
    unsafe {
        descriptor.setWidth(width);
        descriptor.setHeight(height);
    }
    descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    // Like the atlas, only Apple GPUs can create shared textures on macOS.
    descriptor.setStorageMode(if renderer.is_apple_gpu {
        MTLStorageMode::Shared
    } else {
        MTLStorageMode::Managed
    });
    renderer
        .device
        .newTextureWithDescriptor(&descriptor)
        .context("allocating a texture to draw the window into")
}

/// Adds the words of `values` to `hash`.
fn mix<T: Copy>(hash: &mut u64, values: &[T]) {
    const {
        assert!(mem::align_of::<T>() == 4 && mem::size_of::<T>().is_multiple_of(4));
    }
    // SAFETY: GPUI hands the shaders these primitives byte for byte, so they
    // are made of four byte numbers with explicit padding and nothing else.
    let words = unsafe {
        std::slice::from_raw_parts(values.as_ptr().cast::<u32>(), mem::size_of_val(values) / 4)
    };
    let mut state = *hash ^ words.len() as u64;
    for word in words {
        state = (state.rotate_left(5) ^ u64::from(*word)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    *hash = state ^ (state >> 32);
}

fn edges(bounds: Bounds<ScaledPixels>) -> [f32; 4] {
    let (left, top) = (bounds.origin.x.0, bounds.origin.y.0);
    [
        left,
        top,
        left + bounds.size.width.0,
        top + bounds.size.height.0,
    ]
}

/// What the last frame painted. `None` before the first frame, or while
/// nothing is driven.
pub fn painted() -> Option<Painted> {
    LAST.with_borrow(|last| {
        let driven = last.as_ref()?;
        let texture = &driven.targets.get(driven.next)?.texture;
        let legend = LEGEND.lock();
        let legend = legend.as_ref()?;
        Some(Painted {
            frame: last_frame(),
            width: texture.width(),
            height: texture.height(),
            ink: driven
                .ink
                .iter()
                .filter_map(|sprite| legend.read(sprite))
                .collect(),
            fills: driven
                .fills
                .iter()
                .map(|quad| Fill {
                    order: quad.order,
                    bounds: edges(quad.bounds),
                    clip: edges(quad.content_mask.bounds),
                    color: quad.background.as_solid(),
                    border: quad.border_color,
                    bordered: quad.border_widths.top.0 > 0.0
                        && quad.border_widths.left.0 > 0.0
                        && quad.border_widths.right.0 > 0.0
                        && quad.border_widths.bottom.0 > 0.0,
                })
                .collect(),
            pictures: driven
                .images
                .iter()
                .map(|image| Picture {
                    order: image.order,
                    bounds: edges(image.bounds),
                    clip: edges(image.content_mask.bounds),
                    surface: false,
                })
                .chain(driven.surfaces.iter().map(|surface| Picture {
                    order: surface.order,
                    bounds: edges(surface.bounds),
                    clip: edges(surface.clip),
                    surface: true,
                }))
                .collect(),
        })
    })
}

impl Legend {
    fn read(&self, sprite: &gpui::MonochromeSprite) -> Option<Ink> {
        let key = self
            .tiles
            .get(&(sprite.tile.texture_id, sprite.tile.tile_id.0))?;
        let bounds = edges(sprite.bounds);
        let meaning = match key {
            AtlasKey::Glyph(params) => {
                let raster = self.rasters.get(params)?;
                Meaning::Text {
                    text: self.glyphs.get(&(params.font_id, params.glyph_id))?.clone(),
                    baseline: [bounds[0] - raster.origin[0], bounds[1] - raster.origin[1]],
                    advance: raster.advance,
                    size: f32::from(params.font_size) * params.scale_factor,
                }
            }
            AtlasKey::Svg(params) => Meaning::Icon {
                path: params.path.to_string(),
            },
            AtlasKey::Image(_) => return None,
        };
        Some(Ink {
            order: sprite.order,
            meaning,
            bounds,
            clip: edges(sprite.content_mask.bounds),
            color: sprite.color,
        })
    }
}

/// Waits for the last frame to be finished and reads it. `None` before the
/// first frame, or while nothing is driven.
pub fn pixels() -> Option<Pixels> {
    LAST.with_borrow(|last| {
        let driven = last.as_ref()?;
        let target = driven.targets.get(driven.next)?;
        if let Some(commands) = &target.commands {
            commands.waitUntilCompleted();
        }
        let (width, height) = (target.texture.width(), target.texture.height());
        let mut bgra = vec![0; width * height * 4];
        // SAFETY: The buffer holds every row of the region, and the GPU is
        // done with the texture.
        unsafe {
            target.texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                ptr::NonNull::from(bgra.as_mut_slice()).cast(),
                width * 4,
                MTLRegion {
                    origin: MTLOrigin { x: 0, y: 0, z: 0 },
                    size: MTLSize {
                        width,
                        height,
                        depth: 1,
                    },
                },
                0,
            );
        }
        Some(Pixels {
            width,
            height,
            bgra,
        })
    })
}
