//! Texture decoding, mip preparation and custom source assembly are CPU-only and
//! testable without a GPU. Both renderers compile custom code transactionally.
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    path::Path,
};
use supersolid_core::{
    MAX_TEXTURE_PIXELS, Material, Scene, ShaderKind, ShaderLanguage, TextureImage, TextureSlot,
};

pub fn load_texture(path: &Path) -> Result<TextureImage> {
    const MAX_BYTES: u64 = 32 * 1024 * 1024;
    let file = std::fs::File::open(path).context("Cannot open texture image")?;
    ensure!(
        file.metadata()?.len() <= MAX_BYTES,
        "Image file exceeds 32 MiB"
    );
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "Image file exceeds 32 MiB");
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    ensure!(
        matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg)),
        "Choose a PNG or JPEG texture"
    );
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().context("Cannot decode texture")?;
    let (width, height) = decoder.dimensions();
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_TEXTURE_PIXELS as u64,
        "Texture exceeds four megapixels"
    );
    let orientation = decoder.orientation()?;
    let mut decoded = image::DynamicImage::from_decoder(decoder)?;
    decoded.apply_orientation(orientation);
    let rgba = decoded.into_rgba8();
    let texture = TextureImage {
        name: path
            .file_name()
            .context("Image has no filename")?
            .to_string_lossy()
            .into_owned(),
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    };
    texture.validate()?;
    Ok(texture)
}

#[repr(C)]
/// The legacy native Metal material record. Native Metal has no OpenPBR
/// lobes: it sees base color, metalness, roughness, IOR and emission, and
/// treats a mostly transmissive material as its Glass shader.
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct GpuMaterial {
    pub color: [f32; 4],
    pub emission: [f32; 4],
    pub params: [f32; 4],   // metallic, roughness, IOR, normal strength
    pub mapping: [f32; 4],  // scale.xy, offset.xy
    pub info: [u32; 4],     // shader kind, projection, custom function index, reserved
    pub textures: [u32; 8], // descriptor indices, NO_TEXTURE = u32::MAX
}

/// The complete OpenPBR Surface 1.1 record read by the WGSL renderers. The
/// first 112 bytes keep the legacy layout. Legacy Glass is resolved to full
/// transmission tinted by base_color, so the shaders see one material model.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct GpuOpenPbr {
    /// base_color.rgb, base_weight
    pub base: [f32; 4],
    /// emitted radiance.rgb, geometry_opacity
    pub emission: [f32; 4],
    /// base_metalness, specular_roughness, specular_ior, normal strength
    pub params: [f32; 4],
    /// texture scale.xy, offset.xy
    pub mapping: [f32; 4],
    /// legacy shader kind (0 PBR, 1 mostly transmissive, 2 custom), projection,
    /// custom function index, flags (bit 0: thin walled)
    pub info: [u32; 4],
    pub textures: [u32; 8],
    /// specular_color.rgb, specular_weight
    pub specular: [f32; 4],
    /// specular_roughness_anisotropy, geometry_tangent_rotation,
    /// base_diffuse_roughness, fuzz_roughness
    pub specular_extra: [f32; 4],
    /// transmission_color.rgb, transmission_weight
    pub transmission: [f32; 4],
    /// transmission_scatter.rgb, transmission_depth
    pub transmission_medium: [f32; 4],
    /// transmission_scatter_anisotropy, dispersion scale, Abbe number, unused
    pub transmission_extra: [f32; 4],
    /// subsurface_color.rgb, subsurface_weight
    pub subsurface: [f32; 4],
    /// subsurface_radius * subsurface_radius_scale, scatter anisotropy
    pub subsurface_radius: [f32; 4],
    /// coat_color.rgb, coat_weight
    pub coat: [f32; 4],
    /// coat_roughness, coat_roughness_anisotropy, coat_ior, coat_darkening
    pub coat_params: [f32; 4],
    /// fuzz_color.rgb, fuzz_weight
    pub fuzz: [f32; 4],
    /// thin_film_weight, thin_film_thickness (micrometres), thin_film_ior, unused
    pub thin_film: [f32; 4],
    /// emission_color.rgb, emission_luminance: the two factors of `emission`,
    /// for node graphs that link only one of them.
    pub emission_source: [f32; 4],
    /// subsurface_radius_scale.rgb, subsurface_radius.
    pub subsurface_source: [f32; 4],
    /// The WGSL custom code's `@ui` parameter values (`input.params`).
    pub custom: [[f32; 4]; 4],
}

pub(crate) const THIN_WALLED_FLAG: u32 = 1;

/// The shader kind the legacy BSDFs evaluate: Glass for the Glass shader and
/// for materials whose transmission weight is at least one half.
pub(crate) fn legacy_kind(m: &Material) -> ShaderKind {
    match m.shader {
        ShaderKind::Pbr if m.resolved_transmission().0 >= 0.5 => ShaderKind::Glass,
        kind => kind,
    }
}

/// Every surface parameter, packed without texture or custom-code indices.
pub(crate) fn openpbr_parameters(m: &Material) -> GpuOpenPbr {
    let (transmission_weight, transmission_color) = m.resolved_transmission();
    let v4 = |v: glam::Vec3, w: f32| [v.x, v.y, v.z, w];
    GpuOpenPbr {
        base: v4(m.base_color, m.base_weight),
        emission: v4(m.emission(), m.geometry_opacity),
        params: [
            m.resolved_metalness(),
            m.specular_roughness,
            m.specular_ior,
            m.normal_strength,
        ],
        mapping: [
            m.texture_scale.x,
            m.texture_scale.y,
            m.texture_offset.x,
            m.texture_offset.y,
        ],
        info: [
            legacy_kind(m) as u32,
            m.mapping as u32,
            0,
            if m.geometry_thin_walled {
                THIN_WALLED_FLAG
            } else {
                0
            },
        ],
        textures: [u32::MAX; 8],
        specular: v4(m.specular_color, m.specular_weight),
        specular_extra: [
            m.specular_roughness_anisotropy,
            m.geometry_tangent_rotation,
            m.base_diffuse_roughness,
            m.fuzz_roughness,
        ],
        transmission: v4(transmission_color, transmission_weight),
        transmission_medium: v4(m.transmission_scatter, m.transmission_depth),
        transmission_extra: [
            m.transmission_scatter_anisotropy,
            m.transmission_dispersion_scale,
            m.transmission_dispersion_abbe_number,
            0.0,
        ],
        subsurface: v4(m.subsurface_color, m.subsurface_weight),
        subsurface_radius: v4(
            m.subsurface_radius_scale * m.subsurface_radius,
            m.subsurface_scatter_anisotropy,
        ),
        coat: v4(m.coat_color, m.coat_weight),
        coat_params: [
            m.coat_roughness,
            m.coat_roughness_anisotropy,
            m.coat_ior,
            m.coat_darkening,
        ],
        fuzz: v4(m.fuzz_color, m.fuzz_weight),
        thin_film: [
            m.thin_film_weight,
            m.thin_film_thickness,
            m.thin_film_ior,
            0.0,
        ],
        emission_source: v4(m.emission_color, m.emission_luminance),
        subsurface_source: v4(m.subsurface_radius_scale, m.subsurface_radius),
        custom: if m.shader == ShaderKind::Custom && m.custom_language == ShaderLanguage::Wgsl {
            supersolid_core::shader_code::param_lanes(&m.custom_code, &m.custom_params)
        } else {
            [[0.0; 4]; 4]
        },
    }
}

pub(crate) struct MaterialResources {
    /// Legacy records for native Metal.
    pub materials: Vec<GpuMaterial>,
    /// Full OpenPBR records for wgpu, in the same order.
    pub openpbr: Vec<GpuOpenPbr>,
    pub pixels: Vec<[f32; 4]>,
    pub levels: Vec<[u32; 4]>, // offset, width, height, number of levels remaining
}
impl MaterialResources {
    pub fn from_scene(scene: &Scene) -> Self {
        let codes = custom_sources(scene);
        let mut result = Self {
            materials: Vec::new(),
            openpbr: Vec::new(),
            pixels: Vec::new(),
            levels: Vec::new(),
        };
        // Deduplicate by image content and color interpretation, including linked
        // duplicates and the same image used in several scalar slots.
        let mut images = HashMap::new();
        for data in &scene.materials {
            let m = &data.material;
            let mut textures = [u32::MAX; 8];
            for slot in TextureSlot::ALL {
                if let Some(image) = &m.textures[slot as usize] {
                    let srgb = matches!(slot, TextureSlot::BaseColor | TextureSlot::Emission);
                    let index = *images
                        .entry((image.width, image.height, image.rgba.as_slice(), srgb))
                        .or_insert_with(|| result.add_image(image, srgb));
                    textures[slot as usize] = index;
                }
            }
            let custom = codes
                .iter()
                .position(|code| *code == m.custom_code)
                .unwrap_or(0) as u32;
            let mut openpbr = openpbr_parameters(m);
            openpbr.info[2] = custom;
            openpbr.textures = textures;
            let kind = legacy_kind(m);
            let (_, tint) = m.resolved_transmission();
            result.materials.push(GpuMaterial {
                color: if kind == ShaderKind::Glass {
                    tint.extend(0.0).to_array()
                } else {
                    m.base_color.extend(0.0).to_array()
                },
                emission: m.emission().extend(0.0).to_array(),
                params: [
                    m.resolved_metalness(),
                    m.specular_roughness,
                    m.specular_ior,
                    m.normal_strength,
                ],
                mapping: openpbr.mapping,
                info: [kind as u32, m.mapping as u32, custom, 0],
                textures,
            });
            result.openpbr.push(openpbr);
        }
        result
    }
    fn add_image(&mut self, image: &TextureImage, srgb: bool) -> u32 {
        let first = self.levels.len() as u32;
        let (mut width, mut height) = (image.width, image.height);
        let mut pixels: Vec<[f32; 4]> = image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                std::array::from_fn(|i| {
                    let v = p[i] as f32 / 255.0;
                    if srgb && i < 3 { srgb_to_linear(v) } else { v }
                })
            })
            .collect();
        loop {
            self.levels
                .push([self.pixels.len() as u32, width, height, 0]);
            self.pixels.extend_from_slice(&pixels);
            if width == 1 && height == 1 {
                break;
            }
            let (w, h) = ((width / 2).max(1), (height / 2).max(1));
            let mut next = Vec::with_capacity((w * h) as usize);
            for y in 0..h {
                for x in 0..w {
                    let mut sum = [0.0; 4];
                    let x0 = x as f32 * width as f32 / w as f32;
                    let x1 = (x + 1) as f32 * width as f32 / w as f32;
                    let y0 = y as f32 * height as f32 / h as f32;
                    let y1 = (y + 1) as f32 * height as f32 / h as f32;
                    // Area filtering preserves the mean even for odd dimensions.
                    for sy in y0.floor() as u32..(y1.ceil() as u32).min(height) {
                        for sx in x0.floor() as u32..(x1.ceil() as u32).min(width) {
                            let weight = (x1.min((sx + 1) as f32) - x0.max(sx as f32))
                                * (y1.min((sy + 1) as f32) - y0.max(sy as f32));
                            for (i, value) in sum.iter_mut().enumerate() {
                                *value += pixels[(sy * width + sx) as usize][i] * weight;
                            }
                        }
                    }
                    next.push(sum.map(|v| v / ((x1 - x0) * (y1 - y0))));
                }
            }
            pixels = next;
            width = w;
            height = h;
        }
        let end = self.levels.len();
        for (i, level) in self.levels.iter_mut().enumerate().skip(first as usize) {
            level[3] = (end - i) as u32;
        }
        first
    }
}
fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn custom_sources(scene: &Scene) -> Vec<&str> {
    let mut codes: Vec<_> = scene
        .materials
        .iter()
        .filter(|m| m.material.shader == ShaderKind::Custom)
        .map(|m| m.material.custom_code.as_str())
        .collect();
    codes.sort_unstable();
    codes.dedup();
    codes
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn shader_source(codes: &[&str], accelerated: bool) -> String {
    let mut functions = String::new();
    for (index, code) in codes.iter().enumerate() {
        functions.push_str(&format!("void supersolid_custom_{index}(thread Surface &surface, ShaderInput input) {{\n#line 1 \"custom_{index}.metal\"\n{code}\n}}\n#line 1 \"supersolid_material.metal\"\n"));
    }
    functions.push_str("void supersolid_custom(uint index, thread Surface &surface, ShaderInput input) {\nswitch (index) {\n");
    for index in 0..codes.len() {
        functions.push_str(&format!(
            "case {index}u: supersolid_custom_{index}(surface, input); break;\n"
        ));
    }
    functions.push_str("default: break;\n}\n}\n");
    format!(
        "#define SUPERSOLID_PREVIEW_ACCELERATED {}\n{}\n{}\n{}\n{}",
        u32::from(accelerated),
        include_str!("shader.metal").replace(
            "// SUPERSOLID_MATERIAL_SYSTEM",
            &include_str!("material.metal").replace("// SUPERSOLID_CUSTOM_FUNCTIONS", &functions)
        ),
        include_str!("ibl.metal"),
        include_str!("preview.metal"),
        include_str!("conversion.metal")
    )
}

/// The same source ordering must be used by CPU dispatch indices and pipelines.
pub(crate) fn validate_language(scene: &Scene, language: ShaderLanguage) -> Result<()> {
    if let Some(data) = scene.materials.iter().find(|data| {
        data.material.shader == ShaderKind::Custom && data.material.custom_language != language
    }) {
        anyhow::bail!(
            "Material '{}' contains {} code; this renderer requires {}. Select a compatible renderer or edit the material's custom code.",
            data.name,
            data.material.custom_language.label(),
            language.label()
        );
    }
    Ok(())
}

/// One custom WGSL function. The body starts on the line after the returned
/// header (see `custom_check`); `@ui` parameters bind on the header's line.
pub(crate) fn wgsl_custom_function(index: usize, code: &str) -> (String, String) {
    let params = supersolid_core::shader_code::parse_params(code).0;
    let prelude = supersolid_core::shader_code::param_prelude(&params);
    (
        format!(
            "// custom_{index}.wgsl\nfn supersolid_custom_{index}(initial: Surface, input: ShaderInput) -> Surface {{\nvar surface = initial; {prelude}\n"
        ),
        "\nreturn surface;\n}\n".to_string(),
    )
}

/// The complete portable renderer module with `codes` as its custom
/// surface functions, in dispatch order, and every path tracer feature.
pub fn wgsl_source(codes: &[&str]) -> String {
    wgsl_kernels(codes, crate::Traversal::Wide)
}

/// The portable module with the given custom surfaces and ray traversal.
pub fn wgsl_kernels(codes: &[&str], traversal: crate::Traversal) -> String {
    // The ss_ library only serves custom surfaces; the plain module skips it.
    let mut functions = String::new();
    if !codes.is_empty() {
        functions.push_str(supersolid_core::shader_code::WGSL_LIBRARY);
        functions.push('\n');
    }
    for (index, code) in codes.iter().enumerate() {
        let (header, footer) = wgsl_custom_function(index, code);
        functions.push_str(&header);
        functions.push_str(code);
        functions.push_str(&footer);
    }
    functions.push_str("fn supersolid_custom(index: u32, surface: Surface, input: ShaderInput) -> Surface {\nswitch index {\n");
    for index in 0..codes.len() {
        functions.push_str(&format!(
            "case {index}u: {{ return supersolid_custom_{index}(surface, input); }}\n"
        ));
    }
    functions.push_str("default: { return surface; }\n}\n}\n");
    format!(
        "{}{}\n{}\n{}\n{}",
        traversal.prefix(),
        include_str!("shader.wgsl").replace(
            "fn supersolid_custom(index: u32, surface: Surface, input: ShaderInput) -> Surface { return surface; }",
            &functions
        ),
        include_str!("pathtrace.wgsl"),
        include_str!("preview.wgsl"),
        traversal.source()
    )
}

/// wgsl_kernels with only the path tracer features in `features`.
pub(crate) fn specialized_wgsl_source(
    codes: &[&str],
    traversal: crate::Traversal,
    features: ShaderFeatures,
) -> String {
    let mut source = wgsl_kernels(codes, traversal);
    for (name, on) in features.flags() {
        if !on {
            let line = format!("const {name}: bool = true;");
            debug_assert!(source.contains(&line), "{name} is not in pathtrace.wgsl");
            source = source.replacen(&line, &format!("const {name}: bool = false;"), 1);
        }
    }
    source
}

/// Path tracer features a scene uses: the feature constants of pathtrace.wgsl
/// (SS_MEDIA and the rest). Code for a feature the scene lacks compiles
/// away. A custom surface may change the fields it assigns, and any field
/// when it uses `surface` otherwise; the rest keep the material's values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShaderFeatures {
    pub media: bool,
    pub thin_walls: bool,
    pub subsurface: bool,
    pub thin_film: bool,
}

impl ShaderFeatures {
    pub(crate) fn of(scene: &Scene) -> Self {
        let mut features = Self::default();
        for data in &scene.materials {
            let m = &data.material;
            let custom = (m.shader == ShaderKind::Custom).then(|| match m.custom_language {
                ShaderLanguage::Wgsl => assigned_surface_fields(&m.custom_code),
                _ => None,
            });
            let sets = |field: &str| match &custom {
                None => false,
                Some(None) => true,
                Some(Some(fields)) => fields.contains(&field),
            };
            let transmits = m.resolved_transmission().0 > 0.0 || sets("transmission_weight");
            features.media |= transmits && m.transmission_depth > 0.0;
            features.thin_walls |= transmits && (m.geometry_thin_walled || sets("thin_walled"));
            features.subsurface |= m.subsurface_weight > 0.0 || sets("subsurface_weight");
            features.thin_film |= m.thin_film_weight > 0.0 || sets("thin_film_weight");
        }
        features
    }

    fn flags(self) -> [(&'static str, bool); 4] {
        [
            ("SS_MEDIA", self.media),
            ("SS_THIN_WALLS", self.thin_walls),
            ("SS_SUBSURFACE", self.subsurface),
            ("SS_THIN_FILM", self.thin_film),
        ]
    }
}

/// The Surface fields custom WGSL names as `surface.<field>`, or None when
/// it uses `surface` any other way (passes, points to or replaces it), so
/// any field may change. Line comments are skipped.
fn assigned_surface_fields(code: &str) -> Option<Vec<&str>> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut fields = Vec::new();
    for line in code.lines() {
        let line = line.split("//").next().unwrap_or_default();
        let mut start = 0;
        while let Some(found) = line[start..].find("surface") {
            let at = start + found;
            start = at + "surface".len();
            let after = &line[start..];
            if line[..at].ends_with(word) || after.starts_with(word) {
                continue;
            }
            let member = after.trim_start().strip_prefix('.')?.trim_start();
            fields.push(&member[..member.find(|c: char| !word(c)).unwrap_or(member.len())]);
        }
    }
    Some(fields)
}

pub(crate) fn custom_cache_key(scene: &Scene) -> Vec<(ShaderLanguage, String)> {
    let mut result: Vec<_> = scene
        .materials
        .iter()
        .filter(|m| m.material.shader == ShaderKind::Custom)
        .map(|m| (m.material.custom_language, m.material.custom_code.clone()))
        .collect();
    result.sort_unstable();
    result.dedup();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use supersolid_core::{Material, Primitive};

    #[test]
    fn scenes_without_media_or_thin_walls_compile_without_that_code() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        assert_eq!(ShaderFeatures::of(&scene), ShaderFeatures::default());
        let lean = specialized_wgsl_source(&[], crate::Traversal::Wide, ShaderFeatures::default());
        assert!(lean.contains("const SS_MEDIA: bool = false;"));
        assert!(lean.contains("const SS_THIN_WALLS: bool = false;"));
        assert!(lean.contains("const SS_SUBSURFACE: bool = false;"));
        assert!(lean.contains("const SS_THIN_FILM: bool = false;"));
        let m = scene.object_material_mut(id).unwrap();
        m.transmission_weight = 1.0;
        m.transmission_depth = 0.5;
        let features = ShaderFeatures::of(&scene);
        assert!(features.media && !features.thin_walls);
        let m = scene.object_material_mut(id).unwrap();
        m.geometry_thin_walled = true;
        m.subsurface_weight = 0.5;
        m.thin_film_weight = 1.0;
        assert!(ShaderFeatures::of(&scene).thin_walls);
        let full = specialized_wgsl_source(&[], crate::Traversal::Wide, ShaderFeatures::of(&scene));
        assert_eq!(full, wgsl_source(&[]));
    }

    #[test]
    fn custom_surfaces_use_the_features_of_the_fields_they_assign() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let features_for = |scene: &mut Scene, code: &str| {
            let m = scene.object_material_mut(id).unwrap();
            m.shader = ShaderKind::Custom;
            m.custom_language = ShaderLanguage::Wgsl;
            m.custom_code = code.into();
            ShaderFeatures::of(scene)
        };
        // Comments and longer names that contain `surface` do not count.
        let plain = "// surface: marble\nlet surface_tint = 0.5;\nsurface.color = vec3<f32>(surface_tint);\nsurface . roughness = 0.1;";
        assert_eq!(features_for(&mut scene, plain), ShaderFeatures::default());
        let film = "surface.thin_film_weight = 1.0;\nsurface.subsurface_weight = 0.5;";
        let features = features_for(&mut scene, film);
        assert!(features.thin_film && features.subsurface && !features.thin_walls);
        let wall = "surface.transmission_weight = 1.0;\nsurface.thin_walled = true;";
        assert!(features_for(&mut scene, wall).thin_walls);
        // A surface passed or replaced whole may change any field.
        let whole = "surface = ss_tint(surface, input);";
        let features = features_for(&mut scene, whole);
        assert!(features.thin_walls && features.subsurface && features.thin_film);
        // Media need the material's depth, which custom code cannot change.
        assert!(!features.media);
        scene.object_material_mut(id).unwrap().transmission_depth = 1.0;
        assert!(features_for(&mut scene, wall).media);
    }

    #[test]
    fn texture_mips_decode_color_before_filtering_and_keep_data_linear() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let image = Arc::new(TextureImage {
            name: "map.png".into(),
            width: 2,
            height: 1,
            rgba: vec![128, 128, 128, 255, 255, 255, 255, 255],
        });
        let m = scene.object_material_mut(id).unwrap();
        m.textures[0] = Some(image.clone());
        m.textures[1] = Some(image.clone());
        m.textures[2] = Some(image.clone());
        m.textures[4] = Some(image);
        let resources = MaterialResources::from_scene(&scene);
        let m = resources.materials[0];
        assert_eq!(m.textures[0], m.textures[4]);
        assert_eq!(m.textures[1], m.textures[2]);
        assert_ne!(m.textures[0], m.textures[1]);
        assert!((resources.pixels[0][0] - 0.21586).abs() < 0.0001);
        let last = resources.levels[m.textures[0] as usize + 1];
        assert_eq!(&last[1..], &[1, 1, 1]);
        assert!((resources.pixels[last[0] as usize][0] - 0.60793).abs() < 0.0001);
        let data = resources.levels[m.textures[1] as usize];
        assert!((resources.pixels[data[0] as usize][0] - 128.0 / 255.0).abs() < 0.0001);
        assert_eq!(std::mem::size_of::<GpuMaterial>(), 7 * 16);
        assert_eq!(std::mem::size_of::<GpuOpenPbr>(), 24 * 16);
    }
    #[test]
    fn non_power_of_two_mips_include_last_row_and_column() {
        let mut resources = MaterialResources {
            materials: Vec::new(),
            openpbr: Vec::new(),
            pixels: Vec::new(),
            levels: Vec::new(),
        };
        resources.add_image(
            &TextureImage {
                name: "odd.png".into(),
                width: 3,
                height: 1,
                rgba: vec![0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255],
            },
            false,
        );
        assert_eq!(
            resources.levels.iter().map(|d| d[1]).collect::<Vec<_>>(),
            [3, 1]
        );
        assert!((resources.pixels[3][0] - 1.0 / 3.0).abs() < 1e-6);
    }
    #[test]
    fn sources_are_deduplicated_and_material_dispatch_is_stable() {
        let mut scene = Scene::empty();
        for code in [
            "surface.roughness = 0.5f;",
            "surface.color = float3(1);",
            "surface.roughness = 0.5f;",
        ] {
            scene
                .create_material_data(
                    "Custom",
                    Material {
                        shader: ShaderKind::Custom,
                        custom_code: code.into(),
                        ..Material::default()
                    },
                )
                .unwrap();
        }
        let codes = custom_sources(&scene);
        assert_eq!(codes.len(), 2);
        let resources = MaterialResources::from_scene(&scene);
        assert_eq!(
            resources.materials[0].info[2],
            resources.materials[2].info[2]
        );
        let source = shader_source(&codes, true);
        assert!(source.contains("#define SUPERSOLID_PREVIEW_ACCELERATED 1"));
        assert!(source.contains("#line 1 \"custom_0.metal\""));
        assert!(!source.contains("// SUPERSOLID_CUSTOM_FUNCTIONS"));
        assert!(!source.contains("// SUPERSOLID_MATERIAL_SYSTEM"));
        assert!(source.contains("kernel void preview_main"));
        assert!(source.contains("kernel void render_main"));
    }
    #[test]
    fn imported_images_are_embedded_and_bad_files_do_not_decode() {
        let directory =
            std::env::temp_dir().join(format!("supersolid-texture-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        for extension in ["png", "jpg"] {
            let path = directory.join(format!("test.{extension}"));
            image::RgbImage::from_pixel(2, 2, image::Rgb([128, 64, 32]))
                .save(&path)
                .unwrap();
            let loaded = load_texture(&path).unwrap();
            assert_eq!((loaded.width, loaded.height, loaded.rgba.len()), (2, 2, 16));
            std::fs::remove_file(path).unwrap();
            loaded.validate().unwrap();
        }
        let path = directory.join("bad.png");
        std::fs::write(&path, b"not an image").unwrap();
        assert!(load_texture(&path).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
