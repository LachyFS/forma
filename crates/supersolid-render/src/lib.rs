//! GPU viewport and progressive path tracer for macOS, Windows, Linux and the
//! web.
//!
//! Native Metal retains the zero-copy macOS display path. The portable wgpu
//! implementation uses Metal, DirectX 12, Vulkan or browser WebGPU behind the
//! same render API. Browser builds expose only the asynchronous entry points
//! (`Renderer::new_async`, `render_async`, `read_linear_pixels_async`).
// Denoising guides and composition helpers serve the native OIDN path only.
#![cfg_attr(target_family = "wasm", allow(dead_code))]

mod accel;
mod bvh;
mod custom_check;
pub use custom_check::{ShaderDiagnostic, check_custom_wgsl};
mod denoise;
mod edge_table;
pub use denoise::{DenoiseInput, Denoiser};
pub use supersolid_core::{DenoiseQuality, DenoiseSettings, ViewTransform};
mod environment;
mod gpu_denoise;
mod gpu_timer;
mod hardware_scene;
#[cfg(not(target_family = "wasm"))]
mod inline;
/// For shader tests: a module with its function calls expanded.
#[cfg(not(target_family = "wasm"))]
#[doc(hidden)]
pub use inline::inlined_module;
mod lights;
mod live;
pub use live::LiveMesh;
mod live_gpu;
mod material;
pub use material::load_texture;
/// For shader tests: the portable module with the given custom surfaces.
#[doc(hidden)]
pub use material::{wgsl_kernels, wgsl_source};
#[cfg(target_os = "macos")]
mod native;
mod portable;
mod portable_preview;
#[cfg(target_os = "macos")]
mod preview;
mod render_data;
#[cfg(target_os = "macos")]
mod surface;
mod view_transform;
mod wide_bvh;

mod backend;
#[cfg(not(target_family = "wasm"))]
pub use backend::validate_custom_shaders;
pub use backend::{Backend, Frame, Renderer};

pub use environment::validate_hdri;
/// `std::time::Instant` panics in the browser; `web-time` reads
/// `performance.now()` there instead.
#[cfg(not(target_family = "wasm"))]
pub(crate) use std::time::Instant;
#[cfg(target_family = "wasm")]
pub(crate) use web_time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum RenderMode {
    Wireframe = 0,
    #[default]
    Solid = 1,
    MaterialPreview = 2,
    Rendered = 3,
}

impl RenderMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wireframe => "Wireframe",
            Self::Solid => "Solid",
            Self::MaterialPreview => "Material Preview",
            Self::Rendered => "Rendered",
        }
    }

    pub fn progressive(self) -> bool {
        matches!(self, Self::Rendered)
    }

    /// The pass this mode draws: Rendered leaves out render-hidden objects,
    /// the modelling modes draw every visible one.
    pub fn pass(self) -> supersolid_core::Pass {
        if self == Self::Rendered {
            supersolid_core::Pass::Render
        } else {
            supersolid_core::Pass::Viewport
        }
    }
}

/// The studio material Sculpt mode shades Solid with. Each is lit in view
/// space, so a form reads the same from every side; they differ in colour,
/// contrast and gloss for different kinds of detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum Matcap {
    /// Mid grey clay with a soft highlight: the all-round default.
    #[default]
    Clay = 0,
    /// Warm red wax, the classic look for reading broad forms.
    Wax = 1,
    /// Polished metal reflecting a bright sky over a dark floor: the
    /// horizon line traces every change of curvature.
    Metal = 2,
    /// Dark slate with a strong rim, for silhouettes.
    Slate = 3,
}

impl Matcap {
    pub const ALL: [Self; 4] = [Self::Clay, Self::Wax, Self::Metal, Self::Slate];

    pub fn label(self) -> &'static str {
        match self {
            Self::Clay => "Clay",
            Self::Wax => "Red wax",
            Self::Metal => "Metal",
            Self::Slate => "Slate",
        }
    }

    /// Base colour (display sRGB) of a swatch showing the material.
    pub fn swatch(self) -> u32 {
        match self {
            Self::Clay => 0x9a9ca3,
            Self::Wax => 0xa8574a,
            Self::Metal => 0xb4b9c2,
            Self::Slate => 0x4a5260,
        }
    }
}

/// How the wgpu renderer finds ray hits. Every choice renders the same
/// image up to floating-point rounding; they differ in speed and in where
/// they run. `SUPERSOLID_TRAVERSAL` overrides the default (`Auto`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Traversal {
    /// Hardware ray queries where the device has them (native only), else
    /// the wide BVH.
    #[default]
    Auto,
    /// The GPU's ray tracing units through wgpu's ray queries: Apple M3 and
    /// later, and ray tracing GPUs on Vulkan and DirectX 12.
    Hardware,
    /// A compressed 8-wide BVH traversed in WGSL; every device and the web.
    Wide,
    /// The binary BVH traversal the renderer used before the wide BVH, kept
    /// as the reference the others are tested against.
    Binary,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum StudioLight {
    #[default]
    Studio = 0,
    Courtyard = 1,
    Sunset = 2,
}

impl StudioLight {
    pub fn label(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::Courtyard => "Courtyard",
            Self::Sunset => "Sunset",
        }
    }
}

/// Local viewport lighting, independent of a project's scene world and render
/// settings. Angles are radians; all environment radiance remains scene-linear.
#[derive(Clone, Debug, PartialEq)]
pub struct PreviewSettings {
    pub studio: StudioLight,
    pub rotation: f32,
    pub strength: f32,
    pub world_opacity: f32,
    pub background_blur: f32,
    pub ambient_occlusion: bool,
    pub use_scene_world: bool,
    pub hdri_path: Option<std::path::PathBuf>,
    /// Add the scene's Light objects to the studio lighting, approximately,
    /// so key lights read in Material Preview as they will when rendered.
    pub scene_lights: bool,
}

impl Default for PreviewSettings {
    fn default() -> Self {
        Self {
            studio: StudioLight::Studio,
            rotation: 0.0,
            strength: 1.0,
            world_opacity: 0.0,
            background_blur: 0.35,
            ambient_occlusion: true,
            use_scene_world: false,
            hdri_path: None,
            scene_lights: false,
        }
    }
}

/// Image-based lighting for Rendered: a built-in studio or an HDRI, rotated
/// about +Y (radians, as Material Preview rotates it) and scaled by strength.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderEnvironment {
    pub studio: StudioLight,
    pub hdri_path: Option<std::path::PathBuf>,
    pub rotation: f32,
    pub strength: f32,
}

impl Default for RenderEnvironment {
    fn default() -> Self {
        Self {
            studio: StudioLight::Studio,
            hdri_path: None,
            rotation: 0.0,
            strength: 1.0,
        }
    }
}

/// Rendered-mode integrator options of the wgpu path tracer. Native Metal
/// ignores them.
#[derive(Clone, Debug, PartialEq)]
pub struct PathTracingSettings {
    /// Importance-sampled environment lighting. `None` lights the scene with
    /// the project's constant world color.
    pub environment: Option<RenderEnvironment>,
    /// Largest contribution (the mean of its channels) per sample of light
    /// that bounced at least once, as Cycles' Clamp Indirect. 0 disables
    /// clamping.
    pub indirect_clamp: f32,
    /// Adaptive sampling: stop refining once the estimated relative noise
    /// falls below this, as Cycles' Noise Threshold. 0 samples to the limit.
    pub noise_threshold: f32,
}

impl Default for PathTracingSettings {
    fn default() -> Self {
        Self {
            environment: None,
            // Cycles' default.
            indirect_clamp: 10.0,
            noise_threshold: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderSettings {
    pub mode: RenderMode,
    pub width: u32,
    pub height: u32,
    pub max_samples: u32,
    pub max_bounces: u32,
    pub exposure: f32,
    pub show_grid: bool,
    pub selected: Option<u64>,
    /// Draw visible polygon edges on every mesh while editing components.
    pub edit_wireframe: bool,
    /// Draw visible vertex markers as well as polygon edges.
    pub edit_vertices: bool,
    /// Outline B-rep edges of parts and creases of meshes in Solid and
    /// Material Preview, as CAD views do.
    pub show_edges: bool,
    /// Light viewport backdrop and grid, for light UI themes.
    pub light_viewport: bool,
    /// While drawing, Material Preview shades the scene as matte clay, so
    /// reflections never compete with the sketch drawn over it.
    pub ghost_scene: bool,
    /// Material Preview paints the UV editor's checker over the selected
    /// object's UV-mapped surfaces, or every UV-mapped surface when nothing
    /// is selected (wgpu backends).
    pub uv_checker: bool,
    /// Rendered displays each sample through the fast GPU denoiser
    /// (gpu_denoise.rs): an edge-aware a-trous filter guided by albedo and
    /// normals. The film and exports stay unfiltered (wgpu backends).
    pub gpu_denoise: bool,
    /// Selection outline as display-space 0xRRGGBB, normally the UI accent.
    /// Zero keeps the built-in blue.
    pub selection_rgb: u32,
    pub preview: PreviewSettings,
    pub denoise: DenoiseSettings,
    pub path_tracing: PathTracingSettings,
    /// Display transform from scene-linear to sRGB for Material Preview and
    /// Rendered. ACES keeps the renderer's historical look by default.
    pub view_transform: ViewTransform,
    /// Animation time in seconds and frame number seen by custom surfaces
    /// as `input.time` and `input.frame`.
    pub shader_time: f32,
    pub shader_frame: u32,
    /// Sculpt mode: shade Solid with the sculpt matcap, a studio clay that
    /// shows small forms clearly.
    pub sculpt_matcap: bool,
    /// Sculpt mode: darken surfaces by their sculpt mask.
    pub show_mask: bool,
    /// Which studio material `sculpt_matcap` shades with.
    pub matcap: Matcap,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            mode: RenderMode::Solid,
            width: 960,
            height: 640,
            max_samples: 256,
            max_bounces: 8,
            exposure: 0.0,
            show_grid: true,
            selected: None,
            edit_wireframe: false,
            edit_vertices: false,
            show_edges: true,
            light_viewport: false,
            ghost_scene: false,
            uv_checker: false,
            gpu_denoise: false,
            selection_rgb: 0,
            preview: PreviewSettings::default(),
            denoise: DenoiseSettings::default(),
            path_tracing: PathTracingSettings::default(),
            view_transform: ViewTransform::Aces,
            shader_time: 0.0,
            shader_frame: 0,
            sculpt_matcap: false,
            show_mask: false,
            matcap: Matcap::Clay,
        }
    }
}
