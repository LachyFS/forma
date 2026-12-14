//! Material slots: an object's ordered list of materials, addressed by the
//! per-face material index its mesh carries (Blender's material slots with
//! the slot list on the object and `material_index` on the faces).
//!
//! An object's slots are [`crate::ObjectData::material_ids`]: slot `i` draws
//! with material `material_ids()[i]`, and a face draws with the slot of
//! [`Mesh::face_material`] (an index past the last slot draws with the last
//! one). Objects keep one to [`MAX_MATERIAL_SLOTS`] slots.
//!
//! Face indices live in the mesh data, so adding, removing and moving slots
//! changes every object that shares the mesh (linked duplicates), keeping
//! their indices meaningful, as Blender does for slots linked to the mesh.
//! Choosing a slot's material changes only the object given. Every method
//! here works on a staged copy and changes nothing when it fails.
use crate::{MAX_MATERIAL_SLOTS, Material, Mesh, ObjectData, Scene};
use anyhow::{Context, Result, ensure};

impl Scene {
    /// The material slots of an object (empty for objects without any).
    pub fn material_slots(&self, object: u64) -> &[u64] {
        self.object(object)
            .map_or(&[], |object| object.data.material_ids())
    }

    /// The material drawn by slot `slot` of `object`, clamped to its last
    /// slot as rendering does.
    pub fn slot_material(&self, object: u64, slot: u32) -> Option<&Material> {
        let slots = self.material_slots(object);
        let id = *slots.get((slot as usize).min(slots.len().checked_sub(1)?))?;
        self.material(id).map(|data| &data.material)
    }

    /// How many faces of the object's editable mesh use each slot. Indices
    /// past the last slot count towards the last one, as they draw.
    pub fn slot_face_counts(&self, object: u64) -> Vec<usize> {
        let slots = self.material_slots(object).len();
        let mut counts = vec![0; slots];
        let Some(mesh) = self.object_mesh(object) else {
            return counts;
        };
        if slots == 0 {
            return counts;
        }
        for face in 0..mesh.faces.len() {
            counts[(mesh.face_material(face) as usize).min(slots - 1)] += 1;
        }
        counts
    }

    /// Objects whose slot lists follow `object`'s: itself and, for mesh
    /// objects, every mesh object sharing its mesh data.
    fn slot_peers(&self, object: u64) -> Result<Vec<u64>> {
        let data = self.object(object).context("Object does not exist")?;
        ensure!(
            data.data.material_ids_len() > 0,
            "'{}' has no material slots",
            data.name
        );
        Ok(match &data.data {
            ObjectData::Mesh { mesh, .. } => self
                .objects
                .iter()
                .filter(
                    |other| matches!(&other.data, ObjectData::Mesh { mesh: m, .. } if m == mesh),
                )
                .map(|other| other.id)
                .collect(),
            _ => vec![object],
        })
    }

    /// Add a slot holding `material` after the last slot of `object` (and of
    /// every object sharing its mesh). Returns the new slot's index.
    pub fn push_material_slot(&mut self, object: u64, material: u64) -> Result<usize> {
        ensure!(
            self.material(material).is_some(),
            "Material data does not exist"
        );
        let peers = self.slot_peers(object)?;
        let mut staged = self.clone();
        let mut index = 0;
        for peer in peers {
            let slots = slots_mut(&mut staged, peer)?;
            ensure!(
                slots.len() < MAX_MATERIAL_SLOTS,
                "An object can have at most {MAX_MATERIAL_SLOTS} material slots"
            );
            slots.push(material);
            if peer == object {
                index = slots.len() - 1;
            }
        }
        *self = staged;
        Ok(index)
    }

    /// Remove slot `slot`. Faces that used it fall back to the slot above
    /// (slot 0's faces move to the new slot 0), and later slots move up one,
    /// as in Blender. An object keeps at least one slot. The material data
    /// itself stays in the scene.
    pub fn remove_material_slot(&mut self, object: u64, slot: usize) -> Result<()> {
        let peers = self.slot_peers(object)?;
        let count = self.material_slots(object).len();
        ensure!(slot < count, "Material slot {slot} does not exist");
        ensure!(count > 1, "An object needs at least one material slot");
        let mut staged = self.clone();
        for peer in &peers {
            let slots = slots_mut(&mut staged, *peer)?;
            if slot < slots.len() && slots.len() > 1 {
                slots.remove(slot);
            }
        }
        let removed = slot as u32;
        if let Some(mesh) = staged.object_mesh_mut(object) {
            mesh.remap_material_indices(|index| {
                if index > 0 && index >= removed {
                    index - 1
                } else {
                    index
                }
            });
        }
        staged.validate()?;
        *self = staged;
        Ok(())
    }

    /// Move slot `from` to position `to`, shifting the slots between, and
    /// renumber face indices so every face keeps its material.
    pub fn move_material_slot(&mut self, object: u64, from: usize, to: usize) -> Result<()> {
        let peers = self.slot_peers(object)?;
        let count = self.material_slots(object).len();
        ensure!(from < count, "Material slot {from} does not exist");
        ensure!(to < count, "Material slot {to} does not exist");
        if from == to {
            return Ok(());
        }
        let mut staged = self.clone();
        for peer in &peers {
            let slots = slots_mut(&mut staged, *peer)?;
            if from < slots.len() && to < slots.len() {
                let moved = slots.remove(from);
                slots.insert(to, moved);
            }
        }
        let remap = move_remap(count, from, to);
        if let Some(mesh) = staged.object_mesh_mut(object) {
            mesh.remap_material_indices(|index| {
                remap.get(index as usize).copied().unwrap_or(index)
            });
        }
        *self = staged;
        Ok(())
    }

    /// Assign `faces` of the object's editable mesh to `slot` (Blender's
    /// Assign in Edit mode). Returns how many faces changed slot.
    pub fn assign_faces_to_slot(
        &mut self,
        object: u64,
        faces: impl IntoIterator<Item = usize>,
        slot: usize,
    ) -> Result<usize> {
        let count = self.material_slots(object).len();
        ensure!(slot < count, "Material slot {slot} does not exist");
        let name = self
            .object(object)
            .map(|data| data.name.clone())
            .unwrap_or_default();
        let mesh = self
            .object_mesh_mut(object)
            .with_context(|| format!("'{name}' has no editable mesh"))?;
        let mut staged = mesh.clone();
        let changed = staged.assign_material(faces, slot as u32)?;
        *mesh = staged;
        Ok(changed)
    }

    /// Faces of the object's editable mesh that draw with `slot` (Blender's
    /// Select in Edit mode). Indices past the last slot count as the last.
    pub fn faces_in_slot(&self, object: u64, slot: usize) -> Result<Vec<usize>> {
        let count = self.material_slots(object).len();
        ensure!(slot < count, "Material slot {slot} does not exist");
        let mesh = self.object_mesh(object).context("The object has no mesh")?;
        Ok((0..mesh.faces.len())
            .filter(|&face| (mesh.face_material(face) as usize).min(count - 1) == slot)
            .collect())
    }
}

impl ObjectData {
    fn material_ids_len(&self) -> usize {
        self.material_ids().len()
    }
}

fn slots_mut(scene: &mut Scene, object: u64) -> Result<&mut Vec<u64>> {
    scene
        .object_mut(object)
        .context("Object does not exist")?
        .data
        .material_ids_mut()
        .context("Object has no material slots")
}

/// New position of each old slot after moving `from` to `to`.
fn move_remap(count: usize, from: usize, to: usize) -> Vec<u32> {
    let mut order: Vec<usize> = (0..count).collect();
    let moved = order.remove(from);
    order.insert(to, moved);
    let mut remap = vec![0u32; count];
    for (new, &old) in order.iter().enumerate() {
        remap[old] = new as u32;
    }
    remap
}

/// Merge `theirs` (another object's slots) into `slots` for a join: each
/// of their slots maps to the first slot with the same material, or to a
/// new slot appended to `slots`. Returns the old-to-new slot table to pass
/// to [`apply_slot_table`].
pub(crate) fn merge_slots(slots: &mut Vec<u64>, theirs: &[u64]) -> Result<Vec<u32>> {
    let mut table = Vec::with_capacity(theirs.len());
    for &material in theirs {
        let index = match slots.iter().position(|&id| id == material) {
            Some(index) => index,
            None => {
                ensure!(
                    slots.len() < MAX_MATERIAL_SLOTS,
                    "The joined object would exceed {MAX_MATERIAL_SLOTS} material slots"
                );
                slots.push(material);
                slots.len() - 1
            }
        };
        table.push(index as u32);
    }
    Ok(table)
}

/// Rewrite `mesh`'s face indices through a slot table from
/// [`merge_slots`]; indices past the table use its last entry, as they drew.
pub(crate) fn apply_slot_table(mesh: &mut Mesh, table: &[u32]) {
    let Some(last) = table.len().checked_sub(1) else {
        return;
    };
    let map = |index: u32| table[(index as usize).min(last)];
    if mesh.attributes.material_indices.is_empty() {
        if map(0) == 0 {
            return;
        }
        mesh.attributes.material_indices = vec![0; mesh.faces.len()];
    }
    mesh.remap_material_indices(map);
}
