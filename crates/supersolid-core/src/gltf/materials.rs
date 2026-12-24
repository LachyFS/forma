//! OpenPBR Surface 1.1 to glTF `pbrMetallicRoughness` plus the KHR material
//! extensions, both ways, and the textures that go with them.
//!
//! The mapping follows the OpenPBR specification's glTF appendix:
//!
//! | glTF | OpenPBR |
//! |---|---|
//! | `baseColorFactor.rgb` | `base_color` (times `base_weight` on export) |
//! | `baseColorFactor.a`, `alphaMode` | `geometry_opacity` |
//! | `metallicFactor`, `roughnessFactor` | `base_metalness`, `specular_roughness` |
//! | `emissiveFactor` x `KHR_materials_emissive_strength` | `emission_color` x `emission_luminance` |
//! | `KHR_materials_ior` | `specular_ior` |
//! | `KHR_materials_specular` | `specular_weight`, `specular_color` |
//! | `KHR_materials_transmission` | `transmission_weight` |
//! | `KHR_materials_volume` | `geometry_thin_walled` (thickness 0), `transmission_color` / `transmission_depth` (attenuation) |
//! | `KHR_materials_clearcoat` | `coat_weight`, `coat_roughness` (coat IOR 1.5) |
//! | `KHR_materials_sheen` | `fuzz_weight` x `fuzz_color`, `fuzz_roughness` |
//! | `KHR_materials_iridescence` | `thin_film_weight`, `thin_film_ior`, `thin_film_thickness` (nm vs um) |
//! | `KHR_materials_dispersion` | `transmission_dispersion_scale` / `transmission_dispersion_abbe_number` |
//!
//! Textures land in the material's image slots and are wired through Image
//! texture nodes ([`ShaderGraph::from_material`]). glTF factors multiply
//! textures; Supersolid's roughness and metalness images replace the value
//! and its color nodes would add a constant per material, so factors are
//! baked into the pixels on import and the material keeps factor 1.
use super::document::{MaterialDef, PbrDef, TextureInfo};
use crate::shader_graph::ShaderGraph;
use crate::{Material, ShaderKind, TextureImage, TextureMapping, TextureSlot};
use anyhow::{Context, Result, ensure};
use glam::Vec3;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Extensions whose material values the importer reads.
pub(super) const MATERIAL_EXTENSIONS: &[&str] = &[
    "KHR_materials_emissive_strength",
    "KHR_materials_ior",
    "KHR_materials_specular",
    "KHR_materials_transmission",
    "KHR_materials_volume",
    "KHR_materials_clearcoat",
    "KHR_materials_sheen",
    "KHR_materials_iridescence",
    "KHR_materials_dispersion",
    "KHR_materials_unlit",
];

/// glTF's fixed clearcoat index of refraction.
const CLEARCOAT_IOR: f32 = 1.5;
/// Thickness written for solid (not thin-walled) transmissive materials. It
/// is only a rasterizer hint (path tracers use the real geometry); glTF
/// reads a zero thickness as thin-walled.
const SOLID_THICKNESS: f32 = 1.0;

pub(super) fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn color(values: &[f32]) -> Vec3 {
    Vec3::new(
        unit(values.first().copied().unwrap_or(1.0)),
        unit(values.get(1).copied().unwrap_or(1.0)),
        unit(values.get(2).copied().unwrap_or(1.0)),
    )
}

fn number(object: &Value, key: &str, default: f32) -> f32 {
    object
        .get(key)
        .and_then(Value::as_f64)
        .map_or(default, |v| v as f32)
}

fn triple(object: &Value, key: &str, default: [f32; 3]) -> [f32; 3] {
    object
        .get(key)
        .and_then(Value::as_array)
        .filter(|values| values.len() == 3)
        .map_or(default, |values| {
            std::array::from_fn(|i| values[i].as_f64().unwrap_or(f64::from(default[i])) as f32)
        })
}

/// Why a texture that no longer fits is left out.
pub(super) const BUDGET_FULL: &str = "the scene's 64 MiB texture budget is full";

/// Texture images the importer can decode, by glTF texture index.
pub(super) trait TextureSource {
    /// The decoded RGBA image of texture `index`, or `None` (with the reason
    /// recorded) when it cannot be used.
    fn image(&mut self, index: usize) -> Option<Arc<TextureImage>>;
    /// Count textures that are left out without trying to decode them.
    fn skip(&mut self, count: usize, why: &str);
    /// Whether `bytes` more texture memory fits the scene budget.
    fn reserve(&mut self, bytes: usize) -> bool;
}

/// The material a glTF material describes, with its images in their slots.
pub(super) fn import_material(
    def: &MaterialDef,
    name: &str,
    textures: &mut dyn TextureSource,
    notes: &mut Vec<String>,
) -> Material {
    let mut m = Material::default();
    let default_pbr = PbrDef::default();
    let pbr = def.pbr_metallic_roughness.as_ref().unwrap_or(&default_pbr);
    let base = pbr.base_color_factor.unwrap_or([1.0; 4]);
    m.base_color = color(&base[..3]);
    m.base_metalness = unit(pbr.metallic_factor.unwrap_or(1.0));
    m.specular_roughness = unit(pbr.roughness_factor.unwrap_or(1.0));
    m.geometry_opacity = match def.alpha_mode.as_deref() {
        Some("BLEND") => unit(base[3]),
        Some("MASK") => {
            if base[3] >= def.alpha_cutoff.unwrap_or(0.5) {
                1.0
            } else {
                0.0
            }
        }
        _ => 1.0,
    };
    let ext = |key: &str| def.extensions.get(key);
    let strength = ext("KHR_materials_emissive_strength")
        .map_or(1.0, |e| number(e, "emissiveStrength", 1.0))
        .max(0.0);
    let emissive = Vec3::from_array(def.emissive_factor.unwrap_or([0.0; 3])).max(Vec3::ZERO);
    m.set_emission((emissive * strength).min(Vec3::splat(crate::MAX_EMISSION_LUMINANCE)));
    if let Some(e) = ext("KHR_materials_ior") {
        m.specular_ior = number(e, "ior", 1.5).clamp(1.01, 3.0);
    }
    if let Some(e) = ext("KHR_materials_specular") {
        m.specular_weight = unit(number(e, "specularFactor", 1.0));
        m.specular_color = color(&triple(e, "specularColorFactor", [1.0; 3]));
    }
    if let Some(e) = ext("KHR_materials_transmission") {
        m.transmission_weight = unit(number(e, "transmissionFactor", 0.0));
    }
    if let Some(e) = ext("KHR_materials_volume") {
        m.geometry_thin_walled = number(e, "thicknessFactor", 0.0) <= 0.0;
        let distance = e
            .get("attenuationDistance")
            .and_then(Value::as_f64)
            .map(|d| d as f32);
        if let Some(distance) = distance.filter(|d| d.is_finite() && *d > 0.0) {
            m.transmission_depth = distance.min(1.0e6);
            m.transmission_color = color(&triple(e, "attenuationColor", [1.0; 3]));
        }
    }
    if let Some(e) = ext("KHR_materials_clearcoat") {
        m.coat_weight = unit(number(e, "clearcoatFactor", 0.0));
        m.coat_roughness = unit(number(e, "clearcoatRoughnessFactor", 0.0));
        m.coat_ior = CLEARCOAT_IOR;
    }
    if let Some(e) = ext("KHR_materials_sheen") {
        let sheen =
            Vec3::from_array(triple(e, "sheenColorFactor", [0.0; 3])).clamp(Vec3::ZERO, Vec3::ONE);
        let weight = sheen.max_element();
        if weight > 0.0 {
            m.fuzz_weight = weight;
            m.fuzz_color = (sheen / weight).min(Vec3::ONE);
        }
        m.fuzz_roughness = unit(number(e, "sheenRoughnessFactor", 0.0));
    }
    if let Some(e) = ext("KHR_materials_iridescence") {
        m.thin_film_weight = unit(number(e, "iridescenceFactor", 0.0));
        m.thin_film_ior = number(e, "iridescenceIor", 1.3).clamp(1.0, 3.0);
        m.thin_film_thickness =
            (number(e, "iridescenceThicknessMaximum", 400.0) / 1000.0).clamp(0.0, 5.0);
    }
    if let Some(e) = ext("KHR_materials_dispersion") {
        let dispersion = number(e, "dispersion", 0.0);
        if dispersion > 0.0 {
            m.transmission_dispersion_scale = 1.0;
            m.transmission_dispersion_abbe_number = (20.0 / dispersion).clamp(1.0, 1000.0);
        }
    }
    if ext("KHR_materials_unlit").is_some() {
        m.set_emission(m.base_color);
        m.base_weight = 0.0;
        m.specular_weight = 0.0;
        notes.push(format!(
            "Material `{name}` is unlit; imported as emission of its base color"
        ));
    }
    let unknown: Vec<&str> = def
        .extensions
        .keys()
        .map(String::as_str)
        .filter(|key| !MATERIAL_EXTENSIONS.contains(key))
        .collect();
    if !unknown.is_empty() {
        notes.push(format!(
            "Material `{name}`: {} not supported, its other values imported",
            unknown.join(", ")
        ));
    }
    import_textures(def, pbr, name, &mut m, textures, notes);
    m
}

fn import_textures(
    def: &MaterialDef,
    pbr: &PbrDef,
    name: &str,
    m: &mut Material,
    textures: &mut dyn TextureSource,
    notes: &mut Vec<String>,
) {
    // An unlit surface shows its base color as it is; the extension has
    // every other texture ignored.
    let unlit = def.extensions.contains_key("KHR_materials_unlit");
    // Textures in extensions (clearcoat, sheen, transmission ...) and
    // occlusion have no Supersolid slot.
    let extension_textures: usize = def
        .extensions
        .values()
        .filter_map(Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter(|(key, value)| key.ends_with("Texture") && value.get("index").is_some())
                .count()
        })
        .sum();
    let skipped_slots = extension_textures + usize::from(def.occlusion_texture.is_some());
    if skipped_slots > 0 && !unlit {
        textures.skip(
            skipped_slots,
            "occlusion and extension textures have no Supersolid slot",
        );
    }
    let mut check = |info: &TextureInfo| -> Option<usize> {
        if info.tex_coord != 0 {
            textures.skip(1, "only TEXCOORD_0 textures are supported");
            return None;
        }
        if info.extensions.contains_key("KHR_texture_transform") {
            notes.push(format!("Material `{name}`: KHR_texture_transform ignored"));
        }
        Some(info.index)
    };
    let base_index = pbr.base_color_texture.as_ref().and_then(&mut check);
    if unlit {
        if let Some(index) = base_index
            && let Some(image) = textures.image(index)
        {
            let image = scale_srgb(&image, m.base_color, "emission");
            if place(m, TextureSlot::Emission, image, textures) {
                m.set_emission(Vec3::ONE);
            }
        }
        wire_textures(m);
        return;
    }
    let mr_index = pbr.metallic_roughness_texture.as_ref().and_then(&mut check);
    let normal = def
        .normal_texture
        .as_ref()
        .and_then(|info| check(info).map(|i| (i, info.scale)));
    let emissive_index = def.emissive_texture.as_ref().and_then(&mut check);

    if let Some(index) = base_index
        && let Some(image) = textures.image(index)
    {
        let factor = m.base_color;
        let image = scale_srgb(&image, factor, "base color");
        if place(m, TextureSlot::BaseColor, image, textures) {
            m.base_color = Vec3::ONE;
        }
    }
    if let Some(index) = mr_index
        && let Some(image) = textures.image(index)
    {
        // glTF packs roughness in green and metalness in blue.
        let roughness = channel(&image, 1, m.specular_roughness, "roughness");
        let metallic = channel(&image, 2, m.base_metalness, "metallic");
        place(m, TextureSlot::Roughness, roughness, textures);
        place(m, TextureSlot::Metallic, metallic, textures);
    }
    if let Some((index, scale)) = normal
        && let Some(image) = textures.image(index)
    {
        m.normal_strength = scale.unwrap_or(1.0).clamp(0.0, 4.0);
        place(m, TextureSlot::Normal, (*image).clone(), textures);
    }
    if m.emission_luminance > 0.0
        && let Some(index) = emissive_index
        && let Some(image) = textures.image(index)
    {
        let tint = m.emission_color;
        let image = scale_srgb(&image, tint, "emission");
        if place(m, TextureSlot::Emission, image, textures) {
            m.emission_color = Vec3::ONE;
        }
    }
    wire_textures(m);
}

/// Place the images by the mesh's UV map, as glTF does, and wire them into
/// the material's graph.
fn wire_textures(m: &mut Material) {
    if m.textures.iter().any(Option::is_some) {
        m.mapping = TextureMapping::Uv;
        m.graph = Some(ShaderGraph::from_material(m));
        if m.sync_graph().is_err() {
            m.graph = None;
            m.shader = ShaderKind::Pbr;
        }
    }
}

/// Put an image in a slot if it fits the scene's texture budget.
fn place(
    m: &mut Material,
    slot: TextureSlot,
    image: TextureImage,
    textures: &mut dyn TextureSource,
) -> bool {
    if image.validate().is_ok() && textures.reserve(image.rgba.len()) {
        m.textures[slot as usize] = Some(Arc::new(image));
        true
    } else {
        textures.skip(1, BUDGET_FULL);
        false
    }
}

/// An sRGB image multiplied by a linear factor.
fn scale_srgb(image: &TextureImage, factor: Vec3, what: &str) -> TextureImage {
    let mut rgba = image.rgba.clone();
    if factor != Vec3::ONE {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            for (channel, value) in pixel[..3].iter_mut().enumerate() {
                let linear = srgb_to_linear(f32::from(*value) / 255.0) * factor[channel];
                *value = (linear_to_srgb(linear) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    TextureImage {
        name: format!("{} {what}", image.name),
        width: image.width,
        height: image.height,
        rgba,
    }
}

/// One channel of a linear image as a gray image, times `factor`.
fn channel(image: &TextureImage, channel: usize, factor: f32, what: &str) -> TextureImage {
    let mut rgba = Vec::with_capacity(image.rgba.len());
    for pixel in image.rgba.as_chunks::<4>().0 {
        let value = (f32::from(pixel[channel]) * factor)
            .round()
            .clamp(0.0, 255.0) as u8;
        rgba.extend_from_slice(&[value, value, value, 255]);
    }
    TextureImage {
        name: format!("{} {what}", image.name),
        width: image.width,
        height: image.height,
        rgba,
    }
}

/// A reader for a PNG or JPEG file, the formats glTF allows.
fn image_reader(bytes: &[u8]) -> Result<image::ImageReader<std::io::Cursor<&[u8]>>> {
    use image::{ImageFormat, ImageReader, Limits};
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .context("Unreadable image")?;
    ensure!(
        matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg)),
        "only PNG and JPEG images are supported"
    );
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader)
}

/// The size an image of `width` by `height` is imported at: its own, or the
/// largest within Supersolid's texture limits.
fn fitted_size(width: u32, height: u32) -> (u32, u32) {
    let pixels = u64::from(width) * u64::from(height);
    let limit = crate::MAX_TEXTURE_PIXELS as u64;
    if pixels <= limit && width <= 8192 && height <= 8192 {
        return (width, height);
    }
    let factor = ((limit as f64 / pixels as f64).sqrt())
        .min(8192.0 / f64::from(width))
        .min(8192.0 / f64::from(height));
    let fit = |side: u32| ((f64::from(side) * factor).floor() as u32).max(1);
    (fit(width), fit(height))
}

/// Bytes [`decode_image`] would return for this file, from its header alone.
pub(super) fn decoded_size(bytes: &[u8]) -> Result<usize> {
    let (width, height) = image_reader(bytes)?
        .into_dimensions()
        .context("Could not read the image's size")?;
    let (width, height) = fitted_size(width, height);
    Ok(width as usize * height as usize * 4)
}

/// Decode a PNG or JPEG into an RGBA texture no larger than Supersolid's
/// four-megapixel limit (larger images are scaled down).
pub(super) fn decode_image(bytes: &[u8], name: &str) -> Result<(TextureImage, bool)> {
    let decoded = image_reader(bytes)?
        .decode()
        .context("Could not decode the image")?;
    let mut rgba = decoded.into_rgba8();
    let (width, height) = fitted_size(rgba.width(), rgba.height());
    let scaled = (width, height) != rgba.dimensions();
    if scaled {
        rgba = image::imageops::resize(&rgba, width, height, image::imageops::FilterType::Triangle);
    }
    let texture = TextureImage {
        name: name
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect::<String>(),
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    };
    let texture = if texture.name.is_empty() {
        TextureImage {
            name: "Texture".into(),
            ..texture
        }
    } else {
        texture
    };
    texture.validate()?;
    Ok((texture, scaled))
}

/// PNG bytes of an RGBA texture.
pub(super) fn encode_png(image: &TextureImage) -> Result<Vec<u8>> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    let opaque = image.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    if opaque {
        let rgb: Vec<u8> = image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        encoder.write_image(
            &rgb,
            image.width,
            image.height,
            image::ExtendedColorType::Rgb8,
        )?;
    } else {
        encoder.write_image(
            &image.rgba,
            image.width,
            image.height,
            image::ExtendedColorType::Rgba8,
        )?;
    }
    Ok(out)
}

/// Images an export writes, deduplicated, and the textures that use them.
pub(super) trait ImageSink {
    /// The glTF texture index for an image, adding it on first use.
    fn texture(&mut self, image: &Arc<TextureImage>) -> Result<usize>;
}

/// A glTF material for `material`. `textured` is false when a mesh using it
/// has no UV map, so texture references would be invalid. Extension names
/// used are added to `used`; values glTF cannot carry go to `notes`.
pub(super) fn export_material(
    material: &Material,
    name: &str,
    textured: bool,
    images: &mut dyn ImageSink,
    used: &mut BTreeSet<String>,
    notes: &mut Vec<String>,
) -> Result<MaterialDef> {
    let (transmission, tint) = material.resolved_transmission();
    let metalness = material.resolved_metalness();
    let base = material.base_color * material.base_weight;
    let mut pbr = PbrDef {
        base_color_factor: Some([base.x, base.y, base.z, material.geometry_opacity]),
        metallic_factor: Some(metalness),
        roughness_factor: Some(material.specular_roughness),
        ..PbrDef::default()
    };
    let mut def = MaterialDef {
        name: Some(name.to_owned()),
        double_sided: true,
        ..MaterialDef::default()
    };
    if material.geometry_opacity < 1.0 {
        def.alpha_mode = Some("BLEND".into());
    }
    let emission = material.emission();
    if emission.max_element() > 0.0 {
        if emission.max_element() <= 1.0 {
            def.emissive_factor = Some(emission.to_array());
        } else {
            def.emissive_factor = Some(material.emission_color.to_array());
            def.extensions.insert(
                "KHR_materials_emissive_strength".into(),
                json!({ "emissiveStrength": material.emission_luminance }),
            );
        }
    }
    if (material.specular_ior - 1.5).abs() > 1.0e-6 {
        def.extensions.insert(
            "KHR_materials_ior".into(),
            json!({ "ior": material.specular_ior }),
        );
    }
    if material.specular_weight != 1.0 || material.specular_color != Vec3::ONE {
        def.extensions.insert(
            "KHR_materials_specular".into(),
            json!({
                "specularFactor": material.specular_weight,
                "specularColorFactor": material.specular_color.to_array(),
            }),
        );
    }
    if transmission > 0.0 {
        def.extensions.insert(
            "KHR_materials_transmission".into(),
            json!({ "transmissionFactor": transmission }),
        );
        let mut volume = Map::new();
        if !material.geometry_thin_walled {
            volume.insert("thicknessFactor".into(), json!(SOLID_THICKNESS));
            // A volume has an inside, so the spec wants single-sided faces.
            def.double_sided = false;
        }
        if material.transmission_depth > 0.0 {
            volume.insert(
                "attenuationDistance".into(),
                json!(material.transmission_depth),
            );
            volume.insert("attenuationColor".into(), json!(tint.to_array()));
        } else if tint != Vec3::ONE && material.shader != ShaderKind::Glass {
            notes.push(format!(
                "Material `{name}`: transmission color at zero depth has no glTF equivalent"
            ));
        }
        def.extensions
            .insert("KHR_materials_volume".into(), Value::Object(volume));
        if material.transmission_dispersion_scale > 0.0 {
            def.extensions.insert(
                "KHR_materials_dispersion".into(),
                json!({
                    "dispersion": 20.0 * material.transmission_dispersion_scale
                        / material.transmission_dispersion_abbe_number
                }),
            );
        }
    }
    if material.coat_weight > 0.0 {
        def.extensions.insert(
            "KHR_materials_clearcoat".into(),
            json!({
                "clearcoatFactor": material.coat_weight,
                "clearcoatRoughnessFactor": material.coat_roughness,
            }),
        );
    }
    if material.fuzz_weight > 0.0 {
        def.extensions.insert(
            "KHR_materials_sheen".into(),
            json!({
                "sheenColorFactor": (material.fuzz_color * material.fuzz_weight).to_array(),
                "sheenRoughnessFactor": material.fuzz_roughness,
            }),
        );
    }
    if material.thin_film_weight > 0.0 {
        def.extensions.insert(
            "KHR_materials_iridescence".into(),
            json!({
                "iridescenceFactor": material.thin_film_weight,
                "iridescenceIor": material.thin_film_ior,
                "iridescenceThicknessMaximum": material.thin_film_thickness * 1000.0,
            }),
        );
    }
    let mut lost = Vec::new();
    if material.subsurface_weight > 0.0 {
        lost.push("subsurface");
    }
    if material.specular_roughness_anisotropy > 0.0 {
        lost.push("anisotropy");
    }
    if material.base_diffuse_roughness > 0.0 {
        lost.push("diffuse roughness");
    }
    if material.coat_weight > 0.0
        && (material.coat_color != Vec3::ONE || (material.coat_ior - CLEARCOAT_IOR).abs() > 1.0e-3)
    {
        lost.push("coat color and IOR");
    }
    if material.shader == ShaderKind::Custom
        && material.graph.as_ref() != Some(&ShaderGraph::from_material(material))
    {
        lost.push("custom shader code and node graph");
    }
    if !lost.is_empty() {
        notes.push(format!(
            "Material `{name}`: {} not representable in glTF",
            lost.join(", ")
        ));
    }
    if textured {
        export_textures(material, name, &mut pbr, &mut def, images, notes)?;
    } else if material.textures.iter().any(Option::is_some) {
        notes.push(format!(
            "Material `{name}`: textures left out where its mesh has no UV map"
        ));
    }
    for key in def.extensions.keys() {
        used.insert(key.clone());
    }
    def.pbr_metallic_roughness = Some(pbr);
    Ok(def)
}

fn export_textures(
    material: &Material,
    name: &str,
    pbr: &mut PbrDef,
    def: &mut MaterialDef,
    images: &mut dyn ImageSink,
    notes: &mut Vec<String>,
) -> Result<()> {
    let slot = |slot: TextureSlot| material.textures[slot as usize].as_ref();
    let info = |index| TextureInfo {
        index,
        ..TextureInfo::default()
    };
    if let Some(image) = slot(TextureSlot::BaseColor) {
        pbr.base_color_texture = Some(info(images.texture(image)?));
    }
    let roughness = slot(TextureSlot::Roughness);
    let metallic = slot(TextureSlot::Metallic).filter(|_| material.shader != ShaderKind::Glass);
    if roughness.is_some() || metallic.is_some() {
        // Supersolid's images replace the factors; glTF multiplies them.
        let packed = pack_metallic_roughness(
            roughness.map(Arc::as_ref),
            metallic.map(Arc::as_ref),
            material.specular_roughness,
            material.resolved_metalness(),
        );
        pbr.metallic_roughness_texture = Some(info(images.texture(&Arc::new(packed))?));
        pbr.metallic_factor = Some(1.0);
        pbr.roughness_factor = Some(1.0);
    }
    if let Some(image) = slot(TextureSlot::Normal) {
        def.normal_texture = Some(TextureInfo {
            scale: Some(material.normal_strength),
            ..info(images.texture(image)?)
        });
    }
    if let Some(image) = slot(TextureSlot::Emission) {
        if def.emissive_factor.is_none() {
            notes.push(format!(
                "Material `{name}`: emission texture left out because emission is off"
            ));
        } else {
            def.emissive_texture = Some(info(images.texture(image)?));
        }
    }
    let written = pbr.base_color_texture.is_some()
        || pbr.metallic_roughness_texture.is_some()
        || def.normal_texture.is_some()
        || def.emissive_texture.is_some();
    if !written {
        return Ok(());
    }
    // glTF places every texture by the mesh's UV map.
    if material.mapping != TextureMapping::Uv {
        notes.push(format!(
            "Material `{name}`: {} texture mapping is not exported; other apps place its textures by the mesh's UV map",
            material.mapping.label()
        ));
    }
    if material.texture_scale != glam::Vec2::ONE || material.texture_offset != glam::Vec2::ZERO {
        notes.push(format!(
            "Material `{name}`: texture scale and offset are not exported"
        ));
    }
    Ok(())
}

/// glTF's metallic-roughness image: roughness in green, metalness in blue.
/// A missing image contributes its constant value.
fn pack_metallic_roughness(
    roughness: Option<&TextureImage>,
    metallic: Option<&TextureImage>,
    roughness_value: f32,
    metallic_value: f32,
) -> TextureImage {
    let (width, height) = [roughness, metallic]
        .into_iter()
        .flatten()
        .fold((1, 1), |(w, h), image| {
            (w.max(image.width), h.max(image.height))
        });
    let sample = |image: Option<&TextureImage>, x: u32, y: u32, constant: f32| -> u8 {
        match image {
            Some(image) => {
                let sx = (u64::from(x) * u64::from(image.width) / u64::from(width)) as usize;
                let sy = (u64::from(y) * u64::from(image.height) / u64::from(height)) as usize;
                image.rgba[(sy * image.width as usize + sx) * 4]
            }
            None => (constant.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    };
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&[
                255,
                sample(roughness, x, y, roughness_value),
                sample(metallic, x, y, metallic_value),
                255,
            ]);
        }
    }
    TextureImage {
        name: "metallic roughness".into(),
        width,
        height,
        rgba,
    }
}
