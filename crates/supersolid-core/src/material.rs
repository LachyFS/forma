//! Portable surface definitions. Image pixels are embedded, so a saved project
//! never depends on the source file still existing on the author's machine.
use anyhow::{Result, ensure};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const MAX_SHADER_BYTES: usize = 64 * 1024;
pub const MAX_TEXTURE_PIXELS: usize = 4 * 1024 * 1024;
pub const MAX_SCENE_TEXTURE_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_SHADER_CODE: &str = "// Metal surface function body. Colors are scene-linear.\n// input: uv, generated, position, normal, view_direction\n// Textures have already been applied to surface.\nfloat bands = 0.5f + 0.5f * sin(input.uv.x * 30.0f);\nsurface.color = mix(float3(0.04f, 0.12f, 0.3f),\n                    float3(0.6f, 0.3f, 0.08f), bands);\nsurface.roughness = 0.28f;\n";

/// The language is persisted so changing renderers cannot silently reinterpret code.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ShaderLanguage {
    #[default]
    Metal,
    Wgsl,
}
impl ShaderLanguage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Metal => "Metal",
            Self::Wgsl => "WGSL",
        }
    }
    pub fn default_code(self) -> &'static str {
        match self {
            Self::Metal => DEFAULT_SHADER_CODE,
            Self::Wgsl => DEFAULT_WGSL_CODE,
        }
    }
}
pub const DEFAULT_WGSL_CODE: &str = "// WGSL surface function body. Colors are scene-linear.\n// input: uv, generated, position, normal, view_direction\n// Textures have already been applied to surface.\nlet bands = 0.5 + 0.5 * sin(input.uv.x * 30.0);\nsurface.color = mix(vec3(0.04, 0.12, 0.3),\n                    vec3(0.6, 0.3, 0.08), bands);\nsurface.roughness = 0.28;\n";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum ShaderKind {
    #[default]
    Pbr = 0,
    Glass = 1,
    Custom = 2,
}
impl ShaderKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pbr => "PBR",
            Self::Glass => "Glass",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum TextureMapping {
    #[default]
    Box = 0,
    Sphere = 1,
    Plane = 2,
    /// The mesh's active UV map. Meshes without one fall back to Box.
    Uv = 3,
}
impl TextureMapping {
    pub const ALL: [Self; 4] = [Self::Box, Self::Sphere, Self::Plane, Self::Uv];

    pub fn label(self) -> &'static str {
        match self {
            Self::Box => "Box",
            Self::Sphere => "Sphere",
            Self::Plane => "Plane XZ",
            Self::Uv => "UV",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum TextureSlot {
    BaseColor,
    Roughness,
    Metallic,
    Normal,
    Emission,
}
impl TextureSlot {
    pub const ALL: [Self; 5] = [
        Self::BaseColor,
        Self::Roughness,
        Self::Metallic,
        Self::Normal,
        Self::Emission,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::BaseColor => "Base color",
            Self::Roughness => "Roughness",
            Self::Metallic => "Metallic",
            Self::Normal => "Normal",
            Self::Emission => "Emission",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextureImage {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Top-to-bottom RGBA8; color space is selected by the texture slot.
    #[serde(with = "pixel_bytes")]
    pub rgba: Vec<u8>,
}
impl TextureImage {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.is_empty()
                && self.name.len() <= 256
                && !self.name.chars().any(char::is_control),
            "Invalid texture name"
        );
        ensure!(
            self.width > 0 && self.height > 0 && self.width <= 8192 && self.height <= 8192,
            "Texture dimensions must be 1–8192"
        );
        let pixels = u64::from(self.width) * u64::from(self.height);
        ensure!(
            pixels <= MAX_TEXTURE_PIXELS as u64,
            "Texture exceeds four megapixels"
        );
        ensure!(
            pixels * 4 == self.rgba.len() as u64,
            "Texture pixel data does not match its dimensions"
        );
        Ok(())
    }
}
mod pixel_bytes {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        if text.len() > (super::MAX_TEXTURE_PIXELS * 4).div_ceil(3) * 4 {
            return Err(D::Error::custom("Texture exceeds four megapixels"));
        }
        STANDARD.decode(text).map_err(D::Error::custom)
    }
}

/// An OpenPBR Surface 1.1 material plus Supersolid's texture, mapping and custom
/// shader controls. Field names follow the OpenPBR specification. Colors are
/// linear RGB in 0..1, weights and roughnesses are 0..1, lengths are in scene
/// units (metres) and the thin-film thickness is in micrometres.
///
/// Projects written before OpenPBR load unchanged: `metallic`, `roughness` and
/// `ior` are read as `base_metalness`, `specular_roughness` and `specular_ior`,
/// and an RGB `emission` radiance becomes `emission_luminance` (its largest
/// component) times `emission_color`. `ShaderKind::Glass` remains valid and is
/// evaluated as `transmission_weight` 1 with `base_color` as the tint; see
/// [`Material::resolved_transmission`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self", default)]
pub struct Material {
    // Base: diffuse or metallic substrate.
    pub base_weight: f32,
    pub base_color: Vec3,
    #[serde(alias = "metallic")]
    pub base_metalness: f32,
    /// Oren-Nayar roughness of the diffuse base; 0 is Lambertian.
    pub base_diffuse_roughness: f32,

    // Specular: the dielectric (or metal F82) microfacet interface.
    pub specular_weight: f32,
    /// Dielectric Fresnel tint, and the F82 tint of metals.
    pub specular_color: Vec3,
    #[serde(alias = "roughness")]
    pub specular_roughness: f32,
    pub specular_roughness_anisotropy: f32,
    #[serde(alias = "ior")]
    pub specular_ior: f32,

    // Transmission through the dielectric base.
    pub transmission_weight: f32,
    pub transmission_color: Vec3,
    /// Distance at which light has the transmission color; 0 tints at the
    /// interface instead of absorbing in the volume.
    pub transmission_depth: f32,
    pub transmission_scatter: Vec3,
    pub transmission_scatter_anisotropy: f32,
    pub transmission_dispersion_scale: f32,
    pub transmission_dispersion_abbe_number: f32,

    // Subsurface scattering in the dielectric base.
    pub subsurface_weight: f32,
    pub subsurface_color: Vec3,
    pub subsurface_radius: f32,
    pub subsurface_radius_scale: Vec3,
    pub subsurface_scatter_anisotropy: f32,

    // Coat: a dielectric clear layer over everything below it.
    pub coat_weight: f32,
    pub coat_color: Vec3,
    pub coat_roughness: f32,
    pub coat_roughness_anisotropy: f32,
    pub coat_ior: f32,
    pub coat_darkening: f32,

    // Fuzz: a sheen layer on top of the coat.
    pub fuzz_weight: f32,
    pub fuzz_color: Vec3,
    pub fuzz_roughness: f32,

    // Thin film on the specular interface.
    pub thin_film_weight: f32,
    /// Film thickness in micrometres.
    pub thin_film_thickness: f32,
    pub thin_film_ior: f32,

    // Emission. Radiance is `emission_luminance * emission_color` in the
    // renderer's scene-linear units (1 matches Blender's Emission strength 1),
    // not photometric nits.
    pub emission_luminance: f32,
    pub emission_color: Vec3,

    // Geometry.
    pub geometry_opacity: f32,
    pub geometry_thin_walled: bool,
    /// Rotation in radians of the anisotropy tangent about the shading normal.
    /// The unrotated tangent is up x normal, radial about the world up axis
    /// in the spirit of Blender's default radial tangent, with a fixed
    /// fallback on faces that point straight up or down.
    pub geometry_tangent_rotation: f32,

    pub shader: ShaderKind,
    pub normal_strength: f32,
    pub mapping: TextureMapping,
    pub texture_scale: Vec2,
    pub texture_offset: Vec2,
    pub textures: [Option<Arc<TextureImage>>; 5],
    /// Function body retained when switching away from Custom.
    pub custom_code: String,
    pub custom_language: ShaderLanguage,
    /// Values of the custom code's `// @ui` parameters, by name. Missing
    /// names use the annotation's default; see `shader_code::parse_params`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_params: BTreeMap<String, Vec<f32>>,
    /// Optional node graph. When present, `sync_graph` writes its generated
    /// WGSL into `custom_code`; see `shader_graph`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<crate::shader_graph::ShaderGraph>,
}

impl Serialize for Material {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // The `remote = "Self"` derive above generates this inherent function.
        Material::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for Material {
    /// Reads current and pre-OpenPBR materials. The legacy RGB `emission` key
    /// is split into luminance and color unless the file already has either
    /// OpenPBR emission key.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut value = serde_json::Value::deserialize(deserializer)?;
        let legacy_emission = value.as_object_mut().and_then(|fields| {
            let legacy = fields.remove("emission");
            let current =
                fields.contains_key("emission_luminance") || fields.contains_key("emission_color");
            legacy.filter(|_| !current)
        });
        let mut material = Material::deserialize(value).map_err(D::Error::custom)?;
        if let Some(emission) = legacy_emission {
            let radiance: Vec3 = serde_json::from_value(emission).map_err(D::Error::custom)?;
            material.set_emission(radiance);
        }
        // Graph-owned code follows the current generator; an invalid graph
        // keeps its stored code and is reported by `validate`.
        if material.code_from_graph() {
            let _ = material.sync_graph();
        }
        Ok(material)
    }
}

impl Default for Material {
    fn default() -> Self {
        Self {
            base_weight: 1.0,
            base_color: Vec3::new(0.48, 0.53, 0.59),
            base_metalness: 0.0,
            base_diffuse_roughness: 0.0,
            specular_weight: 1.0,
            specular_color: Vec3::ONE,
            specular_roughness: 0.36,
            specular_roughness_anisotropy: 0.0,
            specular_ior: 1.5,
            transmission_weight: 0.0,
            transmission_color: Vec3::ONE,
            transmission_depth: 0.0,
            transmission_scatter: Vec3::ZERO,
            transmission_scatter_anisotropy: 0.0,
            transmission_dispersion_scale: 0.0,
            transmission_dispersion_abbe_number: 20.0,
            subsurface_weight: 0.0,
            subsurface_color: Vec3::splat(0.8),
            subsurface_radius: 1.0,
            subsurface_radius_scale: Vec3::new(1.0, 0.5, 0.25),
            subsurface_scatter_anisotropy: 0.0,
            coat_weight: 0.0,
            coat_color: Vec3::ONE,
            coat_roughness: 0.0,
            coat_roughness_anisotropy: 0.0,
            coat_ior: 1.6,
            coat_darkening: 1.0,
            fuzz_weight: 0.0,
            fuzz_color: Vec3::ONE,
            fuzz_roughness: 0.5,
            thin_film_weight: 0.0,
            thin_film_thickness: 0.5,
            thin_film_ior: 1.4,
            emission_luminance: 0.0,
            emission_color: Vec3::ONE,
            geometry_opacity: 1.0,
            geometry_thin_walled: false,
            geometry_tangent_rotation: 0.0,
            shader: ShaderKind::Pbr,
            normal_strength: 1.0,
            mapping: TextureMapping::Box,
            texture_scale: Vec2::ONE,
            texture_offset: Vec2::ZERO,
            textures: Default::default(),
            custom_code: DEFAULT_SHADER_CODE.into(),
            custom_language: ShaderLanguage::Metal,
            custom_params: BTreeMap::new(),
            graph: None,
        }
    }
}

/// Largest accepted emission luminance (scene-linear radiance scale).
pub const MAX_EMISSION_LUMINANCE: f32 = 1.0e6;

impl Material {
    /// The legacy Glass shader: transmissive, white tint, nearly smooth.
    pub fn glass() -> Self {
        Self {
            shader: ShaderKind::Glass,
            base_color: Vec3::ONE,
            specular_roughness: 0.06,
            ..Self::default()
        }
    }

    /// Emitted radiance: `emission_luminance * emission_color`.
    pub fn emission(&self) -> Vec3 {
        self.emission_color * self.emission_luminance
    }

    /// Store an RGB radiance as luminance (its largest component) and a color
    /// normalized to that luminance. The product is exact.
    pub fn set_emission(&mut self, radiance: Vec3) {
        let radiance = radiance.max(Vec3::ZERO);
        let luminance = radiance.max_element();
        if luminance > 0.0 && luminance.is_finite() {
            self.emission_luminance = luminance;
            self.emission_color = (radiance / luminance).min(Vec3::ONE);
        } else {
            self.emission_luminance = 0.0;
            self.emission_color = Vec3::ONE;
        }
    }

    /// Transmission weight and color the renderer evaluates. The legacy Glass
    /// shader is fully transmissive and uses `base_color` as its tint.
    pub fn resolved_transmission(&self) -> (f32, Vec3) {
        if self.shader == ShaderKind::Glass {
            (1.0, self.transmission_color * self.base_color)
        } else {
            (self.transmission_weight, self.transmission_color)
        }
    }

    /// Metalness the renderer evaluates; Glass is always dielectric.
    pub fn resolved_metalness(&self) -> f32 {
        if self.shader == ShaderKind::Glass {
            0.0
        } else {
            self.base_metalness
        }
    }

    /// Turn a Glass material into a PBR one that looks the same, by storing
    /// what the Glass shader evaluates in the material's own values.
    pub fn resolve_glass(&mut self) {
        if self.shader == ShaderKind::Glass {
            (self.transmission_weight, self.transmission_color) = self.resolved_transmission();
            self.base_metalness = self.resolved_metalness();
            self.shader = ShaderKind::Pbr;
        }
    }

    /// Replace the surface response with a preset's, keeping image textures,
    /// mapping, normal strength and custom code. Custom materials stay custom.
    pub fn apply_preset(&mut self, preset: MaterialPreset) {
        let preset = preset.material();
        *self = Self {
            shader: if self.shader == ShaderKind::Custom {
                ShaderKind::Custom
            } else {
                preset.shader
            },
            normal_strength: self.normal_strength,
            mapping: self.mapping,
            texture_scale: self.texture_scale,
            texture_offset: self.texture_offset,
            textures: std::mem::take(&mut self.textures),
            custom_code: std::mem::take(&mut self.custom_code),
            custom_language: self.custom_language,
            custom_params: std::mem::take(&mut self.custom_params),
            graph: self.graph.take(),
            ..preset
        };
    }

    pub fn validate(&self) -> Result<()> {
        let unit = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
        let signed_unit = |v: f32| v.is_finite() && (-1.0..=1.0).contains(&v);
        let color = |v: Vec3| v.is_finite() && v.min_element() >= 0.0 && v.max_element() <= 1.0;
        let range = |v: f32, lo: f32, hi: f32| v.is_finite() && (lo..=hi).contains(&v);
        for (name, ok) in [
            ("base_weight", unit(self.base_weight)),
            ("base_color", color(self.base_color)),
            ("base_metalness", unit(self.base_metalness)),
            ("base_diffuse_roughness", unit(self.base_diffuse_roughness)),
            ("specular_weight", unit(self.specular_weight)),
            ("specular_color", color(self.specular_color)),
            ("specular_roughness", unit(self.specular_roughness)),
            (
                "specular_roughness_anisotropy",
                unit(self.specular_roughness_anisotropy),
            ),
            ("specular_ior", range(self.specular_ior, 1.01, 3.0)),
            ("transmission_weight", unit(self.transmission_weight)),
            ("transmission_color", color(self.transmission_color)),
            (
                "transmission_depth",
                range(self.transmission_depth, 0.0, 1.0e6),
            ),
            ("transmission_scatter", color(self.transmission_scatter)),
            (
                "transmission_scatter_anisotropy",
                signed_unit(self.transmission_scatter_anisotropy),
            ),
            (
                "transmission_dispersion_scale",
                unit(self.transmission_dispersion_scale),
            ),
            (
                "transmission_dispersion_abbe_number",
                range(self.transmission_dispersion_abbe_number, 1.0, 1000.0),
            ),
            ("subsurface_weight", unit(self.subsurface_weight)),
            ("subsurface_color", color(self.subsurface_color)),
            (
                "subsurface_radius",
                range(self.subsurface_radius, 0.0, 1.0e6),
            ),
            (
                "subsurface_radius_scale",
                color(self.subsurface_radius_scale),
            ),
            (
                "subsurface_scatter_anisotropy",
                signed_unit(self.subsurface_scatter_anisotropy),
            ),
            ("coat_weight", unit(self.coat_weight)),
            ("coat_color", color(self.coat_color)),
            ("coat_roughness", unit(self.coat_roughness)),
            (
                "coat_roughness_anisotropy",
                unit(self.coat_roughness_anisotropy),
            ),
            ("coat_ior", range(self.coat_ior, 1.01, 3.0)),
            ("coat_darkening", unit(self.coat_darkening)),
            ("fuzz_weight", unit(self.fuzz_weight)),
            ("fuzz_color", color(self.fuzz_color)),
            ("fuzz_roughness", unit(self.fuzz_roughness)),
            ("thin_film_weight", unit(self.thin_film_weight)),
            (
                "thin_film_thickness",
                range(self.thin_film_thickness, 0.0, 5.0),
            ),
            ("thin_film_ior", range(self.thin_film_ior, 1.0, 3.0)),
            (
                "emission_luminance",
                range(self.emission_luminance, 0.0, MAX_EMISSION_LUMINANCE),
            ),
            ("emission_color", color(self.emission_color)),
            ("geometry_opacity", unit(self.geometry_opacity)),
            (
                "geometry_tangent_rotation",
                range(
                    self.geometry_tangent_rotation,
                    -std::f32::consts::TAU,
                    std::f32::consts::TAU,
                ),
            ),
            ("normal_strength", range(self.normal_strength, 0.0, 4.0)),
        ] {
            ensure!(ok, "Invalid material values: {name} is out of range");
        }
        ensure!(
            self.texture_scale.is_finite()
                && self.texture_scale.abs().min_element() >= 0.001
                && self.texture_scale.abs().max_element() <= 1000.0
                && self.texture_offset.is_finite()
                && self.texture_offset.abs().max_element() <= 1000.0,
            "Invalid texture mapping"
        );
        ensure!(
            self.custom_code.len() <= MAX_SHADER_BYTES && !self.custom_code.contains('\0'),
            "Shader source must be at most 64 KiB without NUL bytes"
        );
        if self.shader == ShaderKind::Custom {
            ensure!(
                !self.custom_code.trim().is_empty(),
                "Custom shader source is empty"
            );
        }
        for image in self.textures.iter().flatten() {
            image.validate()?;
        }
        ensure!(
            self.custom_params.len() <= crate::shader_code::MAX_PARAM_VALUES
                && self.custom_params.iter().all(|(name, values)| {
                    !name.is_empty()
                        && name.len() <= 64
                        && (1..=4).contains(&values.len())
                        && values.iter().all(|v| v.is_finite())
                }),
            "Invalid custom shader parameters"
        );
        if let Some(graph) = &self.graph {
            graph.validate()?;
        }
        Ok(())
    }
}

/// Starting points for common real-world surfaces. Metal colors are F0 and
/// F82-tint values computed from measured complex indices of refraction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaterialPreset {
    Gold,
    Copper,
    BrushedAluminum,
    CarPaint,
    ClearGlass,
    DispersiveCrystal,
    Jade,
    Wax,
    Skin,
    Velvet,
    SoapBubble,
    OilSlick,
    Rubber,
    Ceramic,
}

impl MaterialPreset {
    pub const ALL: [Self; 14] = [
        Self::Gold,
        Self::Copper,
        Self::BrushedAluminum,
        Self::CarPaint,
        Self::ClearGlass,
        Self::DispersiveCrystal,
        Self::Jade,
        Self::Wax,
        Self::Skin,
        Self::Velvet,
        Self::SoapBubble,
        Self::OilSlick,
        Self::Rubber,
        Self::Ceramic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Gold => "Gold",
            Self::Copper => "Copper",
            Self::BrushedAluminum => "Brushed aluminum",
            Self::CarPaint => "Car paint",
            Self::ClearGlass => "Clear glass",
            Self::DispersiveCrystal => "Dispersive crystal",
            Self::Jade => "Jade",
            Self::Wax => "Wax",
            Self::Skin => "Skin",
            Self::Velvet => "Velvet",
            Self::SoapBubble => "Soap bubble",
            Self::OilSlick => "Oil slick",
            Self::Rubber => "Rubber",
            Self::Ceramic => "Ceramic",
        }
    }

    pub fn material(self) -> Material {
        let base = Material::default();
        match self {
            // F0 and F82 tint from n, k = (0.143, 0.375, 1.442), (3.983, 2.386, 1.603).
            Self::Gold => Material {
                base_color: Vec3::new(0.967, 0.802, 0.324),
                base_metalness: 1.0,
                specular_color: Vec3::new(0.984, 0.998, 1.0),
                specular_roughness: 0.18,
                ..base
            },
            // n, k = (0.200, 0.924, 1.102), (3.913, 2.453, 2.142).
            Self::Copper => Material {
                base_color: Vec3::new(0.952, 0.62, 0.511),
                base_metalness: 1.0,
                specular_color: Vec3::new(0.978, 0.968, 0.983),
                specular_roughness: 0.22,
                ..base
            },
            // n, k = (1.657, 0.880, 0.521), (9.224, 6.270, 4.837).
            Self::BrushedAluminum => Material {
                base_color: Vec3::new(0.928, 0.918, 0.919),
                base_metalness: 1.0,
                specular_color: Vec3::new(0.882, 0.91, 0.941),
                specular_roughness: 0.35,
                specular_roughness_anisotropy: 0.85,
                ..base
            },
            Self::CarPaint => Material {
                base_color: Vec3::new(0.5, 0.025, 0.035),
                base_metalness: 0.75,
                specular_roughness: 0.42,
                coat_weight: 1.0,
                coat_roughness: 0.03,
                coat_ior: 1.5,
                ..base
            },
            Self::ClearGlass => Material {
                base_color: Vec3::ONE,
                specular_roughness: 0.0,
                specular_ior: 1.5,
                transmission_weight: 1.0,
                ..base
            },
            Self::DispersiveCrystal => Material {
                base_color: Vec3::ONE,
                specular_roughness: 0.0,
                specular_ior: 1.75,
                transmission_weight: 1.0,
                transmission_dispersion_scale: 1.0,
                transmission_dispersion_abbe_number: 20.0,
                ..base
            },
            Self::Jade => Material {
                base_color: Vec3::new(0.32, 0.62, 0.4),
                specular_roughness: 0.18,
                specular_ior: 1.62,
                subsurface_weight: 1.0,
                subsurface_color: Vec3::new(0.32, 0.72, 0.42),
                subsurface_radius: 0.25,
                subsurface_radius_scale: Vec3::new(0.5, 1.0, 0.6),
                ..base
            },
            // White paraffin: a cool, neutral white that scatters deep, so
            // its swatch never reads as cream.
            Self::Wax => Material {
                base_color: Vec3::new(0.82, 0.85, 0.85),
                specular_roughness: 0.38,
                specular_ior: 1.45,
                subsurface_weight: 1.0,
                subsurface_color: Vec3::new(0.86, 0.89, 0.88),
                subsurface_radius: 0.15,
                subsurface_radius_scale: Vec3::new(1.0, 0.85, 0.7),
                ..base
            },
            Self::Skin => Material {
                base_color: Vec3::new(0.8, 0.55, 0.45),
                specular_roughness: 0.42,
                specular_ior: 1.4,
                subsurface_weight: 1.0,
                subsurface_color: Vec3::new(0.85, 0.58, 0.47),
                subsurface_radius: 0.05,
                subsurface_radius_scale: Vec3::new(1.0, 0.35, 0.2),
                ..base
            },
            Self::Velvet => Material {
                base_color: Vec3::new(0.2, 0.015, 0.045),
                specular_weight: 0.2,
                specular_roughness: 0.8,
                fuzz_weight: 1.0,
                fuzz_color: Vec3::new(0.95, 0.35, 0.45),
                fuzz_roughness: 0.5,
                ..base
            },
            Self::SoapBubble => Material {
                base_color: Vec3::ONE,
                specular_roughness: 0.0,
                specular_ior: 1.33,
                transmission_weight: 1.0,
                thin_film_weight: 1.0,
                thin_film_thickness: 0.38,
                thin_film_ior: 1.33,
                geometry_thin_walled: true,
                ..base
            },
            Self::OilSlick => Material {
                base_color: Vec3::splat(0.012),
                specular_roughness: 0.05,
                specular_ior: 1.33,
                thin_film_weight: 1.0,
                thin_film_thickness: 0.42,
                thin_film_ior: 1.5,
                ..base
            },
            Self::Rubber => Material {
                base_color: Vec3::splat(0.035),
                base_diffuse_roughness: 0.5,
                specular_roughness: 0.62,
                specular_ior: 1.52,
                ..base
            },
            Self::Ceramic => Material {
                // Cool porcelain white, never cream.
                base_color: Vec3::new(0.85, 0.86, 0.88),
                base_diffuse_roughness: 0.3,
                specular_roughness: 0.5,
                coat_weight: 1.0,
                coat_roughness: 0.04,
                coat_ior: 1.5,
                ..base
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Material, ShaderKind};
    use glam::Vec3;

    #[test]
    fn resolving_glass_keeps_what_the_renderer_evaluates() {
        let mut material = Material {
            base_color: Vec3::new(0.5, 1.0, 0.25),
            transmission_color: Vec3::new(1.0, 0.5, 1.0),
            base_metalness: 1.0,
            ..Material::glass()
        };
        let before = (
            material.resolved_transmission(),
            material.resolved_metalness(),
        );
        material.resolve_glass();
        assert_eq!(material.shader, ShaderKind::Pbr);
        let after = (
            material.resolved_transmission(),
            material.resolved_metalness(),
        );
        assert_eq!(after, before);
        // Other materials are left alone.
        let mut plain = Material::default();
        plain.resolve_glass();
        assert_eq!(plain, Material::default());
    }
}
