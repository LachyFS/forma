//! The glTF 2.0 JSON schema subset Supersolid reads and writes, the GLB
//! container, data URIs and accessor decoding. Unknown properties are
//! ignored on read; extensions stay as raw JSON so the importer can report
//! the ones it does not understand instead of failing.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub(super) const GLB_MAGIC: u32 = 0x4654_6C67;
pub(super) const CHUNK_JSON: u32 = 0x4E4F_534A;
pub(super) const CHUNK_BIN: u32 = 0x004E_4942;

pub(super) const FLOAT: u32 = 5126;
pub(super) const UNSIGNED_SHORT: u32 = 5123;
pub(super) const UNSIGNED_INT: u32 = 5125;
pub(super) const ARRAY_BUFFER: u32 = 34962;
pub(super) const ELEMENT_ARRAY_BUFFER: u32 = 34963;

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Root {
    pub asset: Asset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<SceneDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meshes: Vec<MeshDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub materials: Vec<MaterialDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub textures: Vec<TextureDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samplers: Vec<SamplerDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<CameraDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub animations: Vec<AnimationDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accessors: Vec<Accessor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buffer_views: Vec<BufferView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buffers: Vec<Buffer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skins: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions_used: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions_required: Vec<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Asset {
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct SceneDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<usize>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Node {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix: Option<[f32; 16]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct MeshDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub primitives: Vec<PrimitiveDef>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct PrimitiveDef {
    #[serde(default)]
    pub attributes: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indices: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TextureInfo {
    pub index: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tex_coord: usize,
    /// Normal texture scale (`normalTexture` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PbrDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color_factor: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color_texture: Option<TextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metallic_factor: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roughness_factor: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metallic_roughness_texture: Option<TextureInfo>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MaterialDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pbr_metallic_roughness: Option<PbrDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_texture: Option<TextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occlusion_texture: Option<TextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emissive_texture: Option<TextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emissive_factor: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpha_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpha_cutoff: Option<f32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub double_sided: bool,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct TextureDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampler: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<usize>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ImageDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_view: Option<usize>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SamplerDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mag_filter: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_filter: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_t: Option<u32>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct CameraDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perspective: Option<Perspective>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orthographic: Option<Orthographic>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Perspective {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<f32>,
    pub yfov: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zfar: Option<f32>,
    pub znear: f32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Orthographic {
    pub xmag: f32,
    pub ymag: f32,
    pub zfar: f32,
    pub znear: f32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct AnimationDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub channels: Vec<Channel>,
    #[serde(default)]
    pub samplers: Vec<AnimationSampler>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Channel {
    pub sampler: usize,
    pub target: ChannelTarget,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct ChannelTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<usize>,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct AnimationSampler {
    pub input: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpolation: Option<String>,
    pub output: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Accessor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_view: Option<usize>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub byte_offset: usize,
    pub component_type: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub normalized: bool,
    pub count: usize,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sparse: Option<Sparse>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Sparse {
    pub count: usize,
    pub indices: SparseIndices,
    pub values: SparseValues,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SparseIndices {
    pub buffer_view: usize,
    #[serde(default)]
    pub byte_offset: usize,
    pub component_type: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SparseValues {
    pub buffer_view: usize,
    #[serde(default)]
    pub byte_offset: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BufferView {
    pub buffer: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub byte_offset: usize,
    pub byte_length: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_stride: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<u32>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Buffer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    pub byte_length: usize,
}

/// A parsed file: the JSON document and, for GLB, its binary chunk.
pub(super) struct Parsed {
    pub root: Root,
    pub bin: Option<Vec<u8>>,
}

/// Read a `.glb` container or `.gltf` JSON, detected from the bytes.
pub(super) fn parse(bytes: &[u8]) -> Result<Parsed> {
    if bytes.len() >= 12 && u32_at(bytes, 0) == GLB_MAGIC {
        return parse_glb(bytes);
    }
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let root: Root = serde_json::from_slice(text).context("This is not glTF 2.0 JSON or GLB")?;
    Ok(Parsed { root, bin: None })
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn parse_glb(bytes: &[u8]) -> Result<Parsed> {
    let version = u32_at(bytes, 4);
    ensure!(version == 2, "GLB version {version} is not supported");
    let length = u32_at(bytes, 8) as usize;
    ensure!(
        length <= bytes.len() && length >= 20,
        "GLB is truncated: its header claims {length} bytes"
    );
    let mut offset = 12;
    let mut json = None;
    let mut bin = None;
    while offset + 8 <= length {
        let chunk_length = u32_at(bytes, offset) as usize;
        let kind = u32_at(bytes, offset + 4);
        let start = offset + 8;
        let end = start
            .checked_add(chunk_length)
            .filter(|end| *end <= length)
            .context("GLB chunk runs past the end of the file")?;
        match kind {
            CHUNK_JSON if json.is_none() => json = Some(&bytes[start..end]),
            CHUNK_BIN if bin.is_none() && json.is_some() => bin = Some(bytes[start..end].to_vec()),
            _ => {}
        }
        offset = end.next_multiple_of(4);
    }
    let json = json.context("GLB has no JSON chunk")?;
    let root: Root = serde_json::from_slice(json).context("GLB JSON chunk is not valid glTF")?;
    Ok(Parsed { root, bin })
}

/// The payload of a base64 `data:` URI, if `uri` is one.
pub(super) fn data_uri(uri: &str) -> Option<Result<Vec<u8>>> {
    let rest = uri.strip_prefix("data:")?;
    Some((|| {
        let (header, payload) = rest.split_once(',').context("Malformed data URI")?;
        if !header.ends_with(";base64") {
            bail!("Only base64 data URIs are supported");
        }
        STANDARD
            .decode(payload.trim())
            .context("Invalid base64 in a data URI")
    })())
}

/// Percent-decode a relative URI into the file path it names. A percent
/// sign without two hex digits after it stands for itself: many exporters
/// write file names unencoded.
pub(super) fn decode_uri(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let hex = |at: usize| (*bytes.get(at)? as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (hex(i + 1), hex(i + 2))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Number of components of an accessor type.
pub(super) fn components(kind: &str) -> Option<usize> {
    Some(match kind {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        _ => return None,
    })
}

fn component_size(component_type: u32) -> Option<usize> {
    Some(match component_type {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => return None,
    })
}

fn read_component(bytes: &[u8], component_type: u32, normalized: bool) -> f64 {
    match component_type {
        5120 => {
            let v = f64::from(bytes[0] as i8);
            if normalized { (v / 127.0).max(-1.0) } else { v }
        }
        5121 => {
            let v = f64::from(bytes[0]);
            if normalized { v / 255.0 } else { v }
        }
        5122 => {
            let v = f64::from(i16::from_le_bytes([bytes[0], bytes[1]]));
            if normalized {
                (v / 32767.0).max(-1.0)
            } else {
                v
            }
        }
        5123 => {
            let v = f64::from(u16::from_le_bytes([bytes[0], bytes[1]]));
            if normalized { v / 65535.0 } else { v }
        }
        5125 => f64::from(u32::from_le_bytes(bytes[..4].try_into().unwrap())),
        _ => f64::from(f32::from_le_bytes(bytes[..4].try_into().unwrap())),
    }
}

/// Bytes from the start of a view to the end of the last of `count`
/// elements, or `None` when a crafted file makes the sum overflow.
fn end_of(offset: usize, count: usize, stride: usize, element: usize) -> Option<usize> {
    let Some(last) = count.checked_sub(1) else {
        return Some(0);
    };
    last.checked_mul(stride)?
        .checked_add(element)?
        .checked_add(offset)
}

/// Decodes accessors against the file's resolved buffers.
pub(super) struct Accessors<'a> {
    pub root: &'a Root,
    /// One entry per buffer; `None` where the buffer could not be loaded.
    pub buffers: &'a [Option<Vec<u8>>],
}

impl<'a> Accessors<'a> {
    fn view(&self, index: usize) -> Result<(&'a [u8], Option<usize>)> {
        let view = self
            .root
            .buffer_views
            .get(index)
            .with_context(|| format!("Buffer view {index} does not exist"))?;
        ensure!(
            view.extensions.is_empty() || !view.extensions.contains_key("EXT_meshopt_compression"),
            "Buffer view {index} is meshopt-compressed (EXT_meshopt_compression is not supported)"
        );
        let buffer = self
            .buffers
            .get(view.buffer)
            .with_context(|| format!("Buffer {} does not exist", view.buffer))?
            .as_ref()
            .with_context(|| format!("Buffer {} could not be loaded", view.buffer))?;
        let end = view
            .byte_offset
            .checked_add(view.byte_length)
            .filter(|end| *end <= buffer.len())
            .with_context(|| format!("Buffer view {index} runs past the end of its buffer"))?;
        Ok((&buffer[view.byte_offset..end], view.byte_stride))
    }

    /// How many elements a [`Accessors::read`] of accessor `index` decodes:
    /// its stated count, or none when that is over `limit` and refused.
    pub fn cost(&self, index: usize, limit: usize) -> usize {
        let count = self.root.accessors.get(index).map_or(0, |a| a.count);
        if count <= limit { count } else { 0 }
    }

    /// Every element of accessor `index` as `count * components` numbers,
    /// with normalized integers mapped to their float values. `allowed`
    /// lists the accepted accessor types and `limit` is the most elements
    /// the caller can use: a file states counts freely, and an accessor
    /// without a buffer view (all zeros) has no data to hold them against.
    pub fn read(&self, index: usize, allowed: &[&str], limit: usize) -> Result<(usize, Vec<f64>)> {
        let accessor = self
            .root
            .accessors
            .get(index)
            .with_context(|| format!("Accessor {index} does not exist"))?;
        ensure!(
            allowed.contains(&accessor.kind.as_str()),
            "Accessor {index} is {}, expected {}",
            accessor.kind,
            allowed.join(" or ")
        );
        let width = components(&accessor.kind).context("Unknown accessor type")?;
        let size = component_size(accessor.component_type)
            .with_context(|| format!("Accessor {index} has an unknown component type"))?;
        ensure!(
            accessor.count <= limit,
            "Accessor {index} holds {} values, more than the {limit} Supersolid can use",
            accessor.count
        );
        let element = size * width;
        // Every range is checked before anything of the stated size is
        // allocated.
        let dense = match accessor.buffer_view {
            Some(view) => {
                let (data, stride) = self.view(view)?;
                let stride = stride.unwrap_or(element).max(element);
                ensure!(
                    end_of(accessor.byte_offset, accessor.count, stride, element)
                        .is_some_and(|end| end <= data.len()),
                    "Accessor {index} runs past the end of its buffer view"
                );
                Some((data, stride))
            }
            None => None,
        };
        let mut values = vec![0.0; accessor.count * width];
        if let Some((data, stride)) = dense {
            for (item, chunk) in values.chunks_mut(width).enumerate() {
                let base = accessor.byte_offset + item * stride;
                for (component, value) in chunk.iter_mut().enumerate() {
                    let at = base + component * size;
                    *value = read_component(
                        &data[at..at + size],
                        accessor.component_type,
                        accessor.normalized,
                    );
                }
            }
        }
        if let Some(sparse) = &accessor.sparse {
            ensure!(
                sparse.count <= accessor.count,
                "Accessor {index} has too many sparse values"
            );
            let (indices, _) = self.view(sparse.indices.buffer_view)?;
            let (overrides, _) = self.view(sparse.values.buffer_view)?;
            let index_size = component_size(sparse.indices.component_type)
                .filter(|_| matches!(sparse.indices.component_type, 5121 | 5123 | 5125))
                .context("Sparse indices must be unsigned integers")?;
            let fits = |offset: usize, size: usize, data: &[u8]| {
                end_of(offset, sparse.count, size, size).is_some_and(|end| end <= data.len())
            };
            ensure!(
                fits(sparse.indices.byte_offset, index_size, indices)
                    && fits(sparse.values.byte_offset, element, overrides),
                "Sparse accessor {index} runs past its buffer views"
            );
            for item in 0..sparse.count {
                let at = sparse.indices.byte_offset + item * index_size;
                let target = read_component(
                    &indices[at..at + index_size],
                    sparse.indices.component_type,
                    false,
                ) as usize;
                ensure!(
                    target < accessor.count,
                    "Sparse accessor {index} overrides a missing element"
                );
                for component in 0..width {
                    let at = sparse.values.byte_offset + item * element + component * size;
                    values[target * width + component] = read_component(
                        &overrides[at..at + size],
                        accessor.component_type,
                        accessor.normalized,
                    );
                }
            }
        }
        ensure!(
            values.iter().all(|value| value.is_finite()),
            "Accessor {index} holds a non-finite number"
        );
        Ok((accessor.count, values))
    }

    /// An index accessor as at most `limit` unsigned integers.
    pub fn indices(&self, index: usize, limit: usize) -> Result<Vec<u32>> {
        let accessor = self
            .root
            .accessors
            .get(index)
            .with_context(|| format!("Accessor {index} does not exist"))?;
        ensure!(
            matches!(accessor.component_type, 5121 | 5123 | 5125) && !accessor.normalized,
            "Index accessor {index} must hold unsigned integers"
        );
        let (_, values) = self.read(index, &["SCALAR"], limit)?;
        Ok(values.into_iter().map(|value| value as u32).collect())
    }

    /// The bytes of a buffer view (image data in GLB files).
    pub fn view_bytes(&self, index: usize) -> Result<&'a [u8]> {
        self.view(index).map(|(data, _)| data)
    }
}

/// Accumulates the binary payload of an export: 4-byte aligned views.
#[derive(Default)]
pub(super) struct BinWriter {
    pub data: Vec<u8>,
    pub views: Vec<BufferView>,
    pub accessors: Vec<Accessor>,
}

impl BinWriter {
    fn align(&mut self) {
        while !self.data.len().is_multiple_of(4) {
            self.data.push(0);
        }
    }

    pub fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        self.align();
        let offset = self.data.len();
        self.data.extend_from_slice(bytes);
        self.views.push(BufferView {
            buffer: 0,
            byte_offset: offset,
            byte_length: bytes.len(),
            byte_stride: None,
            target,
            extensions: Map::new(),
        });
        self.views.len() - 1
    }

    /// A float accessor (`kind` VEC2/VEC3/VEC4/SCALAR). `bounds` adds min
    /// and max, which glTF requires for positions and animation inputs.
    pub fn floats(
        &mut self,
        values: &[f32],
        kind: &str,
        target: Option<u32>,
        bounds: bool,
    ) -> usize {
        let width = components(kind).unwrap_or(1);
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes, target);
        let (min, max) = if bounds && !values.is_empty() {
            let mut min = vec![f32::INFINITY; width];
            let mut max = vec![f32::NEG_INFINITY; width];
            for chunk in values.chunks(width) {
                for (component, value) in chunk.iter().enumerate() {
                    min[component] = min[component].min(*value);
                    max[component] = max[component].max(*value);
                }
            }
            (Some(min), Some(max))
        } else {
            (None, None)
        };
        self.accessors.push(Accessor {
            buffer_view: Some(view),
            byte_offset: 0,
            component_type: FLOAT,
            normalized: false,
            count: values.len() / width,
            kind: kind.into(),
            max,
            min,
            sparse: None,
        });
        self.accessors.len() - 1
    }

    /// Triangle indices, as 16-bit integers when they fit.
    pub fn indices(&mut self, indices: &[u32], vertex_count: usize) -> usize {
        let (bytes, component_type): (Vec<u8>, u32) = if vertex_count <= usize::from(u16::MAX) {
            (
                indices
                    .iter()
                    .flat_map(|&i| (i as u16).to_le_bytes())
                    .collect(),
                UNSIGNED_SHORT,
            )
        } else {
            (
                indices.iter().flat_map(|i| i.to_le_bytes()).collect(),
                UNSIGNED_INT,
            )
        };
        let view = self.view(&bytes, Some(ELEMENT_ARRAY_BUFFER));
        self.accessors.push(Accessor {
            buffer_view: Some(view),
            byte_offset: 0,
            component_type,
            normalized: false,
            count: indices.len(),
            kind: "SCALAR".into(),
            max: None,
            min: None,
            sparse: None,
        });
        self.accessors.len() - 1
    }
}

/// Wrap a JSON document and binary payload in a GLB container.
pub(super) fn write_glb(json: &[u8], bin: &[u8]) -> Vec<u8> {
    let json_padded = json.len().next_multiple_of(4);
    let bin_padded = bin.len().next_multiple_of(4);
    let total = 12 + 8 + json_padded + if bin.is_empty() { 0 } else { 8 + bin_padded };
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json_padded as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(json);
    out.resize(out.len() + json_padded - json.len(), b' ');
    if !bin.is_empty() {
        out.extend_from_slice(&(bin_padded as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        out.extend_from_slice(bin);
        out.resize(out.len() + bin_padded - bin.len(), 0);
    }
    out
}

/// A base64 data URI.
pub(super) fn to_data_uri(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}
