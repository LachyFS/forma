//! Wavefront OBJ import and export.
//!
//! Import reads polygon geometry into one editable object. `usemtl` groups
//! become material slots in the order they first appear (faces before the
//! first `usemtl` use a default "Material" slot), and each face carries its
//! group's slot. Path-based import also reads the `mtllib` files beside the
//! OBJ and maps the basic MTL fields onto OpenPBR, as Blender's OBJ importer
//! does: `Kd` is the base color, `Ks` the specular weight (its mean times
//! two, so the common 0.5 is OpenPBR's default 1) and tint, `Ns` the
//! roughness (`1 - sqrt(Ns / 1000)`), and `d` (or `1 - Tr`) the geometry
//! opacity. Byte-based import (the browser) has no neighbouring files, so
//! its materials are named after `usemtl` with default values.
//!
//! Export writes world-space geometry with a `usemtl` line wherever the
//! material changes between faces; no `.mtl` is written.
use crate::scene::MAX_FILE_BYTES;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use crate::scene::{atomic_write, read_limited};
use crate::{MAX_MATERIAL_SLOTS, Material, Mesh, Scene};
use anyhow::{Context, Result, bail, ensure};
use glam::Vec3;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

/// A parsed OBJ file.
pub(crate) struct ObjFile {
    /// Geometry with face material indices into `materials`.
    pub mesh: Mesh,
    /// The `usemtl` name of each material slot (`None` for faces before the
    /// first `usemtl`). Empty when the file names no material.
    pub materials: Vec<Option<String>>,
    /// Files named by `mtllib`, in order.
    pub libraries: Vec<String>,
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn read(path: &Path) -> Result<ObjFile> {
    parse(&read_limited(path)?)
}

/// Import the OBJ at `path`, reading its `mtllib` files from the same
/// folder. Library names must be plain relative paths inside that folder.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn import_path(scene: &mut Scene, path: &Path) -> Result<u64> {
    use std::path::Component;
    let file = read(path)?;
    let folder = path.parent().unwrap_or(Path::new("")).to_path_buf();
    import(scene, path, file, &mut |name| {
        let relative = Path::new(name);
        let inside = !name.contains(':')
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if !inside {
            return None;
        }
        let bytes = read_limited(&folder.join(relative)).ok()?;
        String::from_utf8(bytes).ok()
    })
}

/// State that `usemtl` and `mtllib` lines change while parsing.
#[derive(Default)]
struct Groups {
    materials: Vec<Option<String>>,
    libraries: Vec<String>,
    current: Option<usize>,
    /// One slot per face, in face order.
    indices: Vec<u32>,
}

/// Parse OBJ text from memory, with the same limits as a file.
pub(crate) fn parse(bytes: &[u8]) -> Result<ObjFile> {
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "File exceeds the 256 MiB limit"
    );
    let text = std::str::from_utf8(bytes).context("OBJ must be UTF-8 text")?;
    let mut mesh = Mesh::default();
    let mut groups = Groups::default();
    let mut texture_count = 0_usize;
    let mut normal_count = 0_usize;
    let mut continuation = String::new();
    for (line_index, raw) in text.lines().enumerate() {
        let line_number = line_index + 1;
        let raw = raw.split('#').next().unwrap_or("").trim();
        if let Some(prefix) = raw.strip_suffix('\\') {
            continuation.push_str(prefix);
            continuation.push(' ');
            ensure!(
                continuation.len() <= 1_000_000,
                "OBJ line {line_number} is too long"
            );
            continue;
        }
        continuation.push_str(raw);
        let line = continuation.trim();
        let fields: Vec<_> = line.split_whitespace().collect();
        let result = parse_line(
            &fields,
            &mut mesh,
            &mut groups,
            &mut texture_count,
            &mut normal_count,
        );
        result.with_context(|| format!("OBJ line {line_number}"))?;
        continuation.clear();
        ensure!(
            mesh.positions.len() <= 2_000_000 && mesh.faces.len() <= 2_000_000,
            "OBJ exceeds the two million vertex/face limit"
        );
    }
    ensure!(
        continuation.is_empty(),
        "OBJ ends with an unfinished continuation"
    );
    if !groups.materials.is_empty() {
        mesh.attributes.material_indices = groups.indices;
        mesh.compact_material_indices();
    }
    mesh.validate().context("Invalid OBJ geometry")?;
    Ok(ObjFile {
        mesh,
        materials: groups.materials,
        libraries: groups.libraries,
    })
}

fn parse_line(
    fields: &[&str],
    mesh: &mut Mesh,
    groups: &mut Groups,
    textures: &mut usize,
    normals: &mut usize,
) -> Result<()> {
    let Some(kind) = fields.first().copied() else {
        return Ok(());
    };
    match kind {
        "v" => {
            ensure!(
                [4, 5, 7, 8].contains(&fields.len()),
                "Vertex needs x y z, optional w or RGB"
            );
            let mut point = Vec3::new(number(fields[1])?, number(fields[2])?, number(fields[3])?);
            if fields.len() == 5 {
                let w = number(fields[4])?;
                ensure!(w.abs() > 1.0e-12, "Homogeneous vertex weight is zero");
                point /= w;
            }
            for value in &fields[4..] {
                number(value)?;
            }
            ensure!(point.is_finite(), "Vertex is not finite");
            mesh.positions.push(point);
        }
        "vt" => {
            ensure!(
                (2..=4).contains(&fields.len()),
                "Texture coordinate needs 1–3 components"
            );
            for value in &fields[1..] {
                number(value)?;
            }
            *textures += 1;
        }
        "vn" => {
            ensure!(fields.len() == 4, "Normal needs three components");
            for value in &fields[1..] {
                number(value)?;
            }
            *normals += 1;
        }
        "f" => {
            ensure!(
                (4..=4097).contains(&fields.len()),
                "Face needs 3–4096 vertices"
            );
            let mut face = Vec::with_capacity(fields.len() - 1);
            for vertex in &fields[1..] {
                let parts: Vec<_> = vertex.split('/').collect();
                ensure!(
                    (1..=3).contains(&parts.len()) && !parts[0].is_empty(),
                    "Malformed face vertex {vertex}"
                );
                face.push(index(parts[0], mesh.positions.len(), "vertex")?);
                if parts.len() >= 2 && !parts[1].is_empty() {
                    index(parts[1], *textures, "texture")?;
                }
                if parts.len() == 3 && !parts[2].is_empty() {
                    index(parts[2], *normals, "normal")?;
                }
                ensure!(
                    parts.len() == 1 || parts.last().is_some_and(|part| !part.is_empty()),
                    "Incomplete face vertex {vertex}"
                );
            }
            mesh.faces.push(face);
            // Faces before the first usemtl use slot 0 (see `usemtl`).
            groups.indices.push(groups.current.unwrap_or(0) as u32);
        }
        "usemtl" => {
            let name = fields[1..].join(" ");
            ensure!(!name.is_empty(), "usemtl needs a material name");
            if groups.materials.is_empty() && !groups.indices.is_empty() {
                // Earlier faces had no material: they keep the first slot.
                groups.materials.push(None);
            }
            groups.current = Some(slot_of(groups, Some(name))?);
        }
        "mtllib" => groups
            .libraries
            .extend(fields[1..].iter().map(|name| (*name).to_owned())),
        // Polygon groups and shading declarations do not change connectivity.
        // OBJ normals are intentionally recomputed from editable geometry.
        "o" | "g" | "s" | "vp" | "l" | "p" => {}
        _ => bail!("Unsupported OBJ directive {kind}; polygon meshes are supported"),
    }
    Ok(())
}

/// The slot of material `name`, adding it after the existing ones.
fn slot_of(groups: &mut Groups, name: Option<String>) -> Result<usize> {
    if let Some(slot) = groups.materials.iter().position(|m| *m == name) {
        return Ok(slot);
    }
    ensure!(
        groups.materials.len() < MAX_MATERIAL_SLOTS,
        "OBJ uses more than {MAX_MATERIAL_SLOTS} materials"
    );
    groups.materials.push(name);
    Ok(groups.materials.len() - 1)
}

/// Materials of an MTL library by `newmtl` name, mapped onto OpenPBR (see
/// the module docs). Unknown statements and malformed values are ignored:
/// a library only adds detail to geometry that already imported.
pub(crate) fn parse_mtl(text: &str) -> HashMap<String, Material> {
    let mut materials = HashMap::new();
    let mut current: Option<(String, Material)> = None;
    let numbers = |fields: &[&str]| -> Option<Vec<f32>> {
        fields[1..]
            .iter()
            .map(|f| f.parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect()
    };
    let mut opacity_set = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(&kind) = fields.first() else {
            continue;
        };
        if kind == "newmtl" {
            if let Some((name, material)) = current.take() {
                materials.insert(name, material);
            }
            let name = fields[1..].join(" ");
            if !name.is_empty() {
                current = Some((name, Material::default()));
                opacity_set = false;
            }
            continue;
        }
        let Some((_, material)) = current.as_mut() else {
            continue;
        };
        let Some(values) = numbers(&fields) else {
            continue;
        };
        let color = |values: &[f32]| match values {
            [r, g, b, ..] => Some(Vec3::new(*r, *g, *b).clamp(Vec3::ZERO, Vec3::ONE)),
            [v] => Some(Vec3::splat(v.clamp(0.0, 1.0))),
            _ => None,
        };
        match kind {
            "Kd" => {
                if let Some(color) = color(&values) {
                    material.base_color = color;
                }
            }
            "Ks" => {
                if let Some(color) = color(&values) {
                    let mean = (color.x + color.y + color.z) / 3.0;
                    material.specular_weight = (mean * 2.0).clamp(0.0, 1.0);
                    let peak = color.max_element();
                    if peak > 0.0 {
                        material.specular_color = color / peak;
                    }
                }
            }
            "Ns" => {
                if let Some(&ns) = values.first() {
                    material.specular_roughness =
                        (1.0 - (ns.clamp(0.0, 1000.0) / 1000.0).sqrt()).clamp(0.0, 1.0);
                }
            }
            "d" => {
                if let Some(&d) = values.first() {
                    material.geometry_opacity = d.clamp(0.0, 1.0);
                    opacity_set = true;
                }
            }
            "Tr" if !opacity_set => {
                if let Some(&tr) = values.first() {
                    material.geometry_opacity = (1.0 - tr).clamp(0.0, 1.0);
                }
            }
            _ => {}
        }
    }
    if let Some((name, material)) = current {
        materials.insert(name, material);
    }
    materials.retain(|_, material| material.validate().is_ok());
    materials
}

/// Add a parsed OBJ to `scene` as one object named after `path`, with one
/// material slot per `usemtl` group. `library` returns the text of an
/// `mtllib` file (or `None` when it cannot be read). The scene is unchanged
/// when the import fails.
pub(crate) fn import(
    scene: &mut Scene,
    path: &Path,
    file: ObjFile,
    library: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<u64> {
    if file.materials.is_empty() {
        return scene.insert_imported_mesh(path, file.mesh);
    }
    ensure!(
        scene.materials.len() + file.materials.len() <= 100_000,
        "Import would exceed the 100,000 material limit"
    );
    let mut known: HashMap<String, Material> = HashMap::new();
    for name in &file.libraries {
        if let Some(text) = library(name) {
            for (material, value) in parse_mtl(&text) {
                known.entry(material).or_insert(value);
            }
        }
    }
    let mut staged = scene.clone();
    let id = staged.insert_imported_mesh(path, file.mesh)?;
    // Drop the default material the object was made with so its name is
    // free for the slots.
    let placeholder = staged.material_slots(id).to_vec();
    staged
        .materials
        .retain(|data| !placeholder.contains(&data.id));
    let mut slots = Vec::with_capacity(file.materials.len());
    for name in &file.materials {
        let label = name.as_deref().unwrap_or("Material");
        let label: String = label
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        let label = if label.trim().is_empty() {
            "Material".to_owned()
        } else {
            label
        };
        let material = name
            .as_ref()
            .and_then(|name| known.get(name))
            .cloned()
            .unwrap_or_default();
        slots.push(staged.create_material_data(label, material)?);
    }
    let object = staged
        .object_mut(id)
        .context("Imported object is missing")?;
    *object
        .data
        .material_ids_mut()
        .context("Imported object has no material slots")? = slots;
    staged
        .validate()
        .context("The imported OBJ produced an invalid scene")?;
    *scene = staged;
    Ok(id)
}

fn number(text: &str) -> Result<f32> {
    let value: f32 = text
        .parse()
        .with_context(|| format!("Invalid number {text}"))?;
    ensure!(value.is_finite(), "Non-finite number {text}");
    Ok(value)
}

fn index(text: &str, count: usize, kind: &str) -> Result<u32> {
    let parsed: i64 = text
        .parse()
        .with_context(|| format!("Invalid {kind} index {text}"))?;
    ensure!(parsed != 0, "OBJ {kind} indices cannot be zero");
    let resolved = if parsed > 0 {
        parsed - 1
    } else {
        count as i64 + parsed
    };
    ensure!(
        resolved >= 0 && resolved < count as i64,
        "{kind} index {text} is out of range"
    );
    Ok(resolved as u32)
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn write(scene: &Scene, path: &Path) -> Result<()> {
    let output = encode(scene)?;
    atomic_write(path, output.as_bytes())
        .with_context(|| format!("Could not export {}", path.display()))
}

/// A name as one OBJ token: whitespace and `#` become underscores.
fn token(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_whitespace() || ch == '#' {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

/// The world-space OBJ text of every mesh instance, with a `usemtl` line
/// wherever the material changes between faces.
pub(crate) fn encode(scene: &Scene) -> Result<String> {
    scene.validate().context("Cannot export invalid scene")?;
    let mut output =
        String::from("# Meshmallow — world-space polygon geometry, right handed +Y up\n");
    let mut offset = 1_u32;
    for instance in scene.mesh_instances() {
        let name = token(&instance.name);
        writeln!(output, "\no {name}")?;
        let slot_names: Vec<String> = instance
            .data
            .material_ids()
            .iter()
            .map(|&id| {
                scene
                    .material(id)
                    .map_or_else(|| "Material".into(), |m| token(&m.name))
            })
            .collect();
        let mut current: Option<&str> = None;
        let matrix = instance.world_transform;
        for &point in &instance.mesh.positions {
            let p = matrix.transform_point3(point);
            writeln!(output, "v {} {} {}", p.x, p.y, p.z)?;
        }
        let mirrored = matrix.determinant() < 0.0;
        for (index, face) in instance.mesh.faces.iter().enumerate() {
            if let Some(last) = slot_names.len().checked_sub(1) {
                let slot = (instance.mesh.face_material(index) as usize).min(last);
                let material = slot_names[slot].as_str();
                if current != Some(material) {
                    writeln!(output, "usemtl {material}")?;
                    current = Some(material);
                }
            }
            output.push('f');
            // Baking a reflection reverses the geometric winding. Preserve
            // outward faces in the exported mesh by reversing polygon order.
            if mirrored {
                for &index in face.iter().rev() {
                    write!(output, " {}", offset + index)?;
                }
            } else {
                for &index in face {
                    write!(output, " {}", offset + index)?;
                }
            }
            output.push('\n');
        }
        offset += instance.mesh.positions.len() as u32;
        ensure!(
            output.len() as u64 <= MAX_FILE_BYTES,
            "Export exceeds the 256 MiB limit"
        );
    }
    Ok(output)
}
