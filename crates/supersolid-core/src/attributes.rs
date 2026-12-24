//! Mesh attributes: named per-face-corner UV maps, named per-vertex weight
//! layers, per-edge flags (UV seams and sharp edges), per-face material slot
//! indices, and the exact normals of a CAD part's tessellation.
//!
//! Attributes live in [`Mesh::attributes`] and follow the mesh's topology:
//! UV map `m` stores `uvs[face][corner]` for `faces[face][corner]`, and a
//! weight layer stores one value per position. Every topology tool keeps them
//! in step, usually through [`crate::MeshBuilder`], which interpolates new
//! corners and vertices from the source geometry they were made from.
//! [`Mesh::validate`] rejects attributes that do not match the topology.
//!
//! Files written before attributes existed deserialize with none, and a mesh
//! without attributes serializes exactly as it did before.
use crate::Mesh;
use anyhow::{Result, ensure};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Most UV maps one mesh may carry (Blender's limit).
pub const MAX_UV_MAPS: usize = 8;
/// Most per-vertex weight layers one mesh may carry.
pub const MAX_WEIGHT_LAYERS: usize = 64;
/// Longest attribute name, in bytes.
pub const MAX_ATTRIBUTE_NAME: usize = 64;
/// Largest finite UV coordinate magnitude accepted by validation.
pub const MAX_UV_COORDINATE: f32 = 1.0e6;
/// Most material slots one object may have, so the largest face material
/// index is `MAX_MATERIAL_SLOTS - 1`.
pub const MAX_MATERIAL_SLOTS: usize = 256;

/// All optional per-element data of a [`Mesh`]. Empty by default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MeshAttributes {
    /// Named UV maps, each with one coordinate per face corner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uv_maps: Vec<UvMap>,
    /// Index of the UV map that editing and texturing use by default.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub active_uv_map: usize,
    /// Named per-vertex weights (vertex groups), for example a sculpt mask or
    /// a proportional-editing influence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<WeightLayer>,
    /// Edges marked as UV seams, as sorted `[low, high]` vertex pairs.
    /// Unwrapping cuts UV islands along them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub seams: BTreeSet<[u32; 2]>,
    /// Edges marked sharp, as sorted `[low, high]` vertex pairs. Smooth
    /// shading and auto-smooth stop at them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub sharp_edges: BTreeSet<[u32; 2]>,
    /// Material slot of each face (Blender's `material_index`), either empty
    /// (every face uses slot 0) or one entry per face. The index addresses
    /// the material slots of the object that draws the mesh; an index past
    /// its last slot draws with the last slot. Files written before slots
    /// existed load with none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub material_indices: Vec<u32>,
    /// Exact surface normals, one per face corner in the order the faces list
    /// their corners, or empty to work normals out from the polygons. Packed
    /// by [`encode_normal`].
    ///
    /// Like [`Mesh::groups`], only the tessellation of a CAD part has them:
    /// its faces are split where surfaces meet, and only the kernel knows that
    /// both sides of a fillet's edge face the same way. They describe a shape
    /// that must not change, so tools that build a mesh leave them out, and a
    /// part's mesh drops them on becoming editable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corner_normals: Vec<[i16; 2]>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// A named UV map: `uvs[face][corner]` is the texture coordinate of
/// `faces[face][corner]`. Corners (not vertices) carry UVs, so a vertex on a
/// seam has a different coordinate in each face around it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UvMap {
    pub name: String,
    pub uvs: Vec<Vec<Vec2>>,
}

/// A named per-vertex scalar layer: `weights[vertex]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightLayer {
    pub name: String,
    pub weights: Vec<f32>,
}

/// A sorted edge key: `[min(a, b), max(a, b)]`.
#[inline]
pub fn edge_key(a: u32, b: u32) -> [u32; 2] {
    if a < b { [a, b] } else { [b, a] }
}

impl MeshAttributes {
    /// True when the mesh carries no attribute data at all.
    pub fn is_empty(&self) -> bool {
        self.uv_maps.is_empty()
            && self.weights.is_empty()
            && self.seams.is_empty()
            && self.sharp_edges.is_empty()
            && self.material_indices.is_empty()
            && self.corner_normals.is_empty()
            && self.active_uv_map == 0
    }

    /// True when tools must track provenance to keep attributes consistent.
    pub(crate) fn needs_transfer(&self) -> bool {
        !(self.uv_maps.is_empty()
            && self.weights.is_empty()
            && self.seams.is_empty()
            && self.sharp_edges.is_empty())
    }
}

/// Packs a direction into four bytes, within 0.005° (octahedral
/// mapping: the sphere is flattened onto the eight sides of an octahedron, and
/// the lower four are folded over the upper ones). Zero packs as +Z.
pub fn encode_normal(normal: Vec3) -> [i16; 2] {
    let size = normal.abs().element_sum();
    if !size.is_finite() || size <= 0.0 {
        return [0, 0];
    }
    let n = normal / size;
    let flat = if n.z >= 0.0 {
        Vec2::new(n.x, n.y)
    } else {
        fold(Vec2::new(n.x, n.y))
    };
    [flat.x, flat.y].map(|v| (v * f32::from(i16::MAX)).round() as i16)
}

/// The unit direction [`encode_normal`] packed. Every pair of numbers is one.
pub fn decode_normal(packed: [i16; 2]) -> Vec3 {
    let [x, y] = packed.map(|v| (f32::from(v) / f32::from(i16::MAX)).max(-1.0));
    let z = 1.0 - x.abs() - y.abs();
    let flat = if z >= 0.0 {
        Vec2::new(x, y)
    } else {
        fold(Vec2::new(x, y))
    };
    flat.extend(z).normalize()
}

fn fold(p: Vec2) -> Vec2 {
    let sign = |v: f32| if v < 0.0 { -1.0 } else { 1.0 };
    Vec2::new((1.0 - p.y.abs()) * sign(p.x), (1.0 - p.x.abs()) * sign(p.y))
}

fn valid_attribute_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= MAX_ATTRIBUTE_NAME
        && !name.chars().any(char::is_control)
}

impl Mesh {
    /// Check that every attribute matches the topology. Called by
    /// [`Mesh::validate`].
    pub(crate) fn validate_attributes(&self) -> Result<()> {
        let attributes = &self.attributes;
        ensure!(
            attributes.uv_maps.len() <= MAX_UV_MAPS,
            "Mesh exceeds {MAX_UV_MAPS} UV maps"
        );
        ensure!(
            (attributes.uv_maps.is_empty() && attributes.active_uv_map == 0)
                || attributes.active_uv_map < attributes.uv_maps.len(),
            "Active UV map does not exist"
        );
        let mut names = BTreeSet::new();
        for map in &attributes.uv_maps {
            ensure!(valid_attribute_name(&map.name), "Invalid UV map name");
            ensure!(
                names.insert(map.name.as_str()),
                "Duplicate UV map name '{}'",
                map.name
            );
            ensure!(
                map.uvs.len() == self.faces.len(),
                "UV map '{}' has {} faces; the mesh has {}",
                map.name,
                map.uvs.len(),
                self.faces.len()
            );
            for (index, (uvs, face)) in map.uvs.iter().zip(&self.faces).enumerate() {
                ensure!(
                    uvs.len() == face.len(),
                    "UV map '{}' face {index} has {} corners; the face has {}",
                    map.name,
                    uvs.len(),
                    face.len()
                );
                ensure!(
                    uvs.iter()
                        .all(|uv| uv.is_finite() && uv.abs().max_element() <= MAX_UV_COORDINATE),
                    "UV map '{}' has a non-finite or out-of-range coordinate",
                    map.name
                );
            }
        }
        ensure!(
            attributes.weights.len() <= MAX_WEIGHT_LAYERS,
            "Mesh exceeds {MAX_WEIGHT_LAYERS} weight layers"
        );
        let mut names = BTreeSet::new();
        for layer in &attributes.weights {
            ensure!(
                valid_attribute_name(&layer.name),
                "Invalid weight layer name"
            );
            ensure!(
                names.insert(layer.name.as_str()),
                "Duplicate weight layer name '{}'",
                layer.name
            );
            ensure!(
                layer.weights.len() == self.positions.len(),
                "Weight layer '{}' has {} values; the mesh has {} vertices",
                layer.name,
                layer.weights.len(),
                self.positions.len()
            );
            ensure!(
                layer.weights.iter().all(|w| w.is_finite()),
                "Weight layer '{}' has a non-finite value",
                layer.name
            );
        }
        let count = self.positions.len() as u32;
        for (label, edges) in [
            ("seam", &attributes.seams),
            ("sharp edge", &attributes.sharp_edges),
        ] {
            ensure!(
                edges.iter().all(|&[a, b]| a < b && b < count),
                "Mesh has an invalid {label} flag"
            );
        }
        let indices = &attributes.material_indices;
        ensure!(
            indices.is_empty() || indices.len() == self.faces.len(),
            "Mesh has {} face material indices; the mesh has {} faces",
            indices.len(),
            self.faces.len()
        );
        ensure!(
            indices
                .iter()
                .all(|&slot| (slot as usize) < MAX_MATERIAL_SLOTS),
            "A face material index exceeds the {MAX_MATERIAL_SLOTS} slot limit"
        );
        let normals = attributes.corner_normals.len();
        if normals > 0 {
            let corners: usize = self.faces.iter().map(Vec::len).sum();
            ensure!(
                normals == corners,
                "Mesh has {normals} corner normals; its faces have {corners} corners"
            );
        }
        Ok(())
    }

    /// Whether any face carries a material index (even if all are zero).
    pub fn has_material_indices(&self) -> bool {
        !self.attributes.material_indices.is_empty()
    }

    /// The material slot of `face` (0 for meshes without indices).
    #[inline]
    pub fn face_material(&self, face: usize) -> u32 {
        self.attributes
            .material_indices
            .get(face)
            .copied()
            .unwrap_or(0)
    }

    /// The largest face material index plus one: how many slots the faces
    /// address (1 for meshes without indices).
    pub fn material_slot_count(&self) -> usize {
        self.attributes
            .material_indices
            .iter()
            .max()
            .map_or(1, |&max| max as usize + 1)
    }

    /// Faces assigned to material slot `slot`, ascending.
    pub fn faces_with_material(&self, slot: u32) -> Vec<usize> {
        (0..self.faces.len())
            .filter(|&face| self.face_material(face) == slot)
            .collect()
    }

    /// Assign `faces` to material slot `slot` (Blender's Assign). Missing
    /// faces and out-of-range slots are rejected without changing the mesh.
    /// Returns how many faces changed slot.
    pub fn assign_material(
        &mut self,
        faces: impl IntoIterator<Item = usize>,
        slot: u32,
    ) -> Result<usize> {
        ensure!(
            (slot as usize) < MAX_MATERIAL_SLOTS,
            "Material slot {slot} exceeds the {MAX_MATERIAL_SLOTS} slot limit"
        );
        let faces: Vec<usize> = faces.into_iter().collect();
        ensure!(
            faces.iter().all(|&face| face < self.faces.len()),
            "Selection contains a face that is not part of the mesh"
        );
        if slot == 0 && self.attributes.material_indices.is_empty() {
            return Ok(0);
        }
        if self.attributes.material_indices.is_empty() {
            self.attributes.material_indices = vec![0; self.faces.len()];
        }
        let mut changed = 0;
        for face in faces {
            let index = &mut self.attributes.material_indices[face];
            if *index != slot {
                *index = slot;
                changed += 1;
            }
        }
        self.compact_material_indices();
        Ok(changed)
    }

    /// Rewrite every face material index through `remap` (old slot to new
    /// slot), as removing or reordering an object's slots needs. Faces
    /// without an index are in slot 0 and move too.
    pub fn remap_material_indices(&mut self, remap: impl Fn(u32) -> u32) {
        if self.attributes.material_indices.is_empty() {
            if remap(0) == 0 {
                return;
            }
            self.attributes.material_indices = vec![0; self.faces.len()];
        }
        for index in &mut self.attributes.material_indices {
            *index = remap(*index).min(MAX_MATERIAL_SLOTS as u32 - 1);
        }
        self.compact_material_indices();
    }

    /// Drop the index list when every face uses slot 0, so meshes that never
    /// had slots stay byte-identical when saved.
    pub fn compact_material_indices(&mut self) {
        if self
            .attributes
            .material_indices
            .iter()
            .all(|&slot| slot == 0)
        {
            self.attributes.material_indices = Vec::new();
        }
    }

    /// The UV map named `name`.
    pub fn uv_map(&self, name: &str) -> Option<&UvMap> {
        self.attributes.uv_maps.iter().find(|map| map.name == name)
    }

    /// The UV map named `name`, mutably. Keep one entry per face corner.
    pub fn uv_map_mut(&mut self, name: &str) -> Option<&mut UvMap> {
        self.attributes
            .uv_maps
            .iter_mut()
            .find(|map| map.name == name)
    }

    /// The active UV map, if the mesh has any.
    pub fn active_uv_map(&self) -> Option<&UvMap> {
        self.attributes.uv_maps.get(self.attributes.active_uv_map)
    }

    /// Add a UV map and return its index. It starts as a copy of the active
    /// map, or with each face filling the unit square (Blender's "Reset")
    /// when the mesh has none. Names must be unique.
    pub fn add_uv_map(&mut self, name: impl Into<String>) -> Result<usize> {
        let name = name.into();
        ensure!(valid_attribute_name(&name), "Invalid UV map name");
        ensure!(
            self.uv_map(&name).is_none(),
            "A UV map named '{name}' already exists"
        );
        ensure!(
            self.attributes.uv_maps.len() < MAX_UV_MAPS,
            "A mesh can have at most {MAX_UV_MAPS} UV maps"
        );
        let uvs = match self.active_uv_map() {
            Some(active) => active.uvs.clone(),
            None => self
                .faces
                .iter()
                .map(|face| reset_face_uvs(face.len()))
                .collect(),
        };
        self.attributes.uv_maps.push(UvMap { name, uvs });
        Ok(self.attributes.uv_maps.len() - 1)
    }

    /// Remove the UV map named `name`. Returns whether it existed.
    pub fn remove_uv_map(&mut self, name: &str) -> bool {
        let Some(index) = self
            .attributes
            .uv_maps
            .iter()
            .position(|map| map.name == name)
        else {
            return false;
        };
        self.attributes.uv_maps.remove(index);
        let active = &mut self.attributes.active_uv_map;
        if *active > index || *active >= self.attributes.uv_maps.len() {
            *active = active.saturating_sub(1);
        }
        true
    }

    /// Make the UV map named `name` active.
    pub fn set_active_uv_map(&mut self, name: &str) -> Result<()> {
        let index = self
            .attributes
            .uv_maps
            .iter()
            .position(|map| map.name == name)
            .ok_or_else(|| anyhow::anyhow!("No UV map named '{name}'"))?;
        self.attributes.active_uv_map = index;
        Ok(())
    }

    /// Add a per-vertex weight layer filled with `value` and return its index.
    pub fn add_weight_layer(&mut self, name: impl Into<String>, value: f32) -> Result<usize> {
        let name = name.into();
        ensure!(valid_attribute_name(&name), "Invalid weight layer name");
        ensure!(value.is_finite(), "Weight must be finite");
        ensure!(
            self.weight_layer(&name).is_none(),
            "A weight layer named '{name}' already exists"
        );
        ensure!(
            self.attributes.weights.len() < MAX_WEIGHT_LAYERS,
            "A mesh can have at most {MAX_WEIGHT_LAYERS} weight layers"
        );
        self.attributes.weights.push(WeightLayer {
            name,
            weights: vec![value; self.positions.len()],
        });
        Ok(self.attributes.weights.len() - 1)
    }

    /// The weight layer named `name`.
    pub fn weight_layer(&self, name: &str) -> Option<&WeightLayer> {
        self.attributes
            .weights
            .iter()
            .find(|layer| layer.name == name)
    }

    /// The weight layer named `name`, mutably. Keep one value per vertex.
    pub fn weight_layer_mut(&mut self, name: &str) -> Option<&mut WeightLayer> {
        self.attributes
            .weights
            .iter_mut()
            .find(|layer| layer.name == name)
    }

    /// Remove the weight layer named `name`. Returns whether it existed.
    pub fn remove_weight_layer(&mut self, name: &str) -> bool {
        let before = self.attributes.weights.len();
        self.attributes.weights.retain(|layer| layer.name != name);
        before != self.attributes.weights.len()
    }

    /// Mark or clear edges as UV seams. Edges that are not mesh edges are
    /// rejected so a stale selection cannot add dangling flags.
    pub fn set_seams(
        &mut self,
        edges: impl IntoIterator<Item = [u32; 2]>,
        seam: bool,
    ) -> Result<()> {
        let edges = self.checked_edges(edges)?;
        for edge in edges {
            if seam {
                self.attributes.seams.insert(edge);
            } else {
                self.attributes.seams.remove(&edge);
            }
        }
        Ok(())
    }

    /// Mark or clear edges as sharp.
    pub fn set_sharp_edges(
        &mut self,
        edges: impl IntoIterator<Item = [u32; 2]>,
        sharp: bool,
    ) -> Result<()> {
        let edges = self.checked_edges(edges)?;
        for edge in edges {
            if sharp {
                self.attributes.sharp_edges.insert(edge);
            } else {
                self.attributes.sharp_edges.remove(&edge);
            }
        }
        Ok(())
    }

    /// Whether the edge `a`–`b` is marked as a UV seam.
    pub fn is_seam(&self, a: u32, b: u32) -> bool {
        self.attributes.seams.contains(&edge_key(a, b))
    }

    /// Whether the edge `a`–`b` is marked sharp.
    pub fn is_sharp(&self, a: u32, b: u32) -> bool {
        self.attributes.sharp_edges.contains(&edge_key(a, b))
    }

    fn checked_edges(&self, edges: impl IntoIterator<Item = [u32; 2]>) -> Result<Vec<[u32; 2]>> {
        let existing: BTreeSet<[u32; 2]> = self.edges().into_iter().collect();
        let edges: Vec<_> = edges.into_iter().map(|[a, b]| edge_key(a, b)).collect();
        ensure!(
            edges.iter().all(|edge| existing.contains(edge)),
            "Selection contains an edge that is not part of the mesh"
        );
        Ok(edges)
    }

    /// Reverse one face's winding together with its corner attributes.
    /// Use this instead of reversing `faces[face]` directly on meshes that
    /// may carry UVs.
    pub fn reverse_face(&mut self, face: usize) {
        self.attributes.corner_normals.clear();
        if let Some(vertices) = self.faces.get_mut(face) {
            vertices.reverse();
            for map in &mut self.attributes.uv_maps {
                if let Some(uvs) = map.uvs.get_mut(face) {
                    uvs.reverse();
                }
            }
        }
    }

    /// Drop seam and sharp flags on vertex pairs that are no longer edges.
    pub fn prune_edge_flags(&mut self) {
        if self.attributes.seams.is_empty() && self.attributes.sharp_edges.is_empty() {
            return;
        }
        let existing: BTreeSet<[u32; 2]> = self.edges().into_iter().collect();
        self.attributes.seams.retain(|edge| existing.contains(edge));
        self.attributes
            .sharp_edges
            .retain(|edge| existing.contains(edge));
    }

    /// UV coordinates of one face in the active map, if any.
    pub fn face_uvs(&self, face: usize) -> Option<&[Vec2]> {
        self.active_uv_map()?.uvs.get(face).map(Vec::as_slice)
    }

    /// Append `other` (vertices, faces and attributes) to this mesh, mapping
    /// its positions through `transform`. UV maps and weight layers are
    /// matched by name; a layer missing on one side is filled with zero UVs or
    /// zero weights so both meshes keep their data. Face material indices are
    /// kept as they are (remap `other`'s first to merge material slots). Face
    /// groups are kept only when both meshes have them. Reflecting transforms reverse the appended
    /// faces so they stay outward. This is the geometry half of Join.
    pub fn append(&mut self, other: &Mesh, transform: glam::Mat4) -> Result<()> {
        ensure!(
            self.positions.len() + other.positions.len() <= 2_000_000
                && self.faces.len() + other.faces.len() <= 2_000_000,
            "Joined mesh would exceed the two million vertex/face limit"
        );
        self.attributes.corner_normals.clear();
        let first = self.positions.len() as u32;
        let first_face = self.faces.len();
        let own_faces = self.faces.len();
        let own_vertices = self.positions.len();
        let reflect = transform.determinant() < 0.0;
        let grouped = self.has_groups() && other.has_groups();
        if grouped {
            let offset = self.groups.iter().copied().max().map_or(0, |g| g + 1);
            self.groups.extend(other.groups.iter().map(|g| g + offset));
        } else {
            self.groups.clear();
        }
        self.positions.extend(
            other
                .positions
                .iter()
                .map(|&p| transform.transform_point3(p)),
        );
        self.faces.extend(
            other
                .faces
                .iter()
                .map(|face| face.iter().map(|i| i + first).collect::<Vec<u32>>()),
        );
        // UV maps: union by name, in this mesh's order then other's new names.
        let mut names: Vec<String> = self
            .attributes
            .uv_maps
            .iter()
            .map(|m| m.name.clone())
            .collect();
        for map in &other.attributes.uv_maps {
            if !names.contains(&map.name) {
                names.push(map.name.clone());
            }
        }
        ensure!(
            names.len() <= MAX_UV_MAPS,
            "Joined mesh would exceed {MAX_UV_MAPS} UV maps"
        );
        let mut maps = Vec::with_capacity(names.len());
        for name in names {
            let mut uvs = match self.uv_map(&name) {
                Some(map) => map.uvs.clone(),
                None => self.faces[..own_faces]
                    .iter()
                    .map(|face| vec![Vec2::ZERO; face.len()])
                    .collect(),
            };
            match other.uv_map(&name) {
                Some(map) => uvs.extend(map.uvs.iter().cloned()),
                None => uvs.extend(other.faces.iter().map(|face| vec![Vec2::ZERO; face.len()])),
            }
            maps.push(UvMap { name, uvs });
        }
        self.attributes.uv_maps = maps;
        let mut names: Vec<String> = self
            .attributes
            .weights
            .iter()
            .map(|l| l.name.clone())
            .collect();
        for layer in &other.attributes.weights {
            if !names.contains(&layer.name) {
                names.push(layer.name.clone());
            }
        }
        ensure!(
            names.len() <= MAX_WEIGHT_LAYERS,
            "Joined mesh would exceed {MAX_WEIGHT_LAYERS} weight layers"
        );
        let mut layers = Vec::with_capacity(names.len());
        for name in names {
            let mut weights = self
                .weight_layer(&name)
                .map_or_else(|| vec![0.0; own_vertices], |l| l.weights.clone());
            match other.weight_layer(&name) {
                Some(layer) => weights.extend_from_slice(&layer.weights),
                None => weights.extend(std::iter::repeat_n(0.0, other.positions.len())),
            }
            layers.push(WeightLayer { name, weights });
        }
        self.attributes.weights = layers;
        if self.has_material_indices() || other.has_material_indices() {
            let indices = &mut self.attributes.material_indices;
            indices.resize(own_faces, 0);
            indices.extend((0..other.faces.len()).map(|face| other.face_material(face)));
        }
        for (target, source) in [
            (&mut self.attributes.seams, &other.attributes.seams),
            (
                &mut self.attributes.sharp_edges,
                &other.attributes.sharp_edges,
            ),
        ] {
            target.extend(source.iter().map(|&[a, b]| [a + first, b + first]));
        }
        if reflect {
            for face in first_face..self.faces.len() {
                self.reverse_face(face);
            }
        }
        Ok(())
    }

    /// Remove all attribute data.
    pub fn clear_attributes(&mut self) {
        self.attributes = MeshAttributes::default();
    }

    /// Keep only the attributes of faces for which `keep` is true, in order,
    /// matching a `faces.retain` performed by the caller with the same filter.
    pub(crate) fn retain_face_attributes(&mut self, keep: &[bool]) {
        self.attributes.corner_normals.clear();
        for map in &mut self.attributes.uv_maps {
            let mut index = 0;
            map.uvs.retain(|_| {
                let kept = keep[index];
                index += 1;
                kept
            });
        }
        let mut index = 0;
        self.attributes.material_indices.retain(|_| {
            let kept = keep[index];
            index += 1;
            kept
        });
        self.compact_material_indices();
    }
}

/// Unit-square UVs for a face with `count` corners (Blender's "Reset").
/// Quads fill the square; other polygons are inscribed in it.
pub fn reset_face_uvs(count: usize) -> Vec<Vec2> {
    if count == 4 {
        return vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(0.0, 1.0),
        ];
    }
    (0..count)
        .map(|i| {
            let angle =
                std::f32::consts::TAU * i as f32 / count as f32 - std::f32::consts::FRAC_PI_2;
            Vec2::new(0.5 + 0.5 * angle.cos(), 0.5 + 0.5 * angle.sin())
        })
        .collect()
}
