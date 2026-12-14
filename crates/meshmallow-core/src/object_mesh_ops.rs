//! Object-level Separate and Join for mesh objects, as in Blender's
//! Mesh > Separate (P) and Object > Join (Ctrl J).
//!
//! Separation creates new mesh objects that copy the source object's
//! transform, parent, collections, visibility and material slots, so the
//! separated geometry stays exactly where it was. Joining appends the other
//! objects' meshes to the target in the target's local space, then removes
//! the other objects. Every operator works on a cloned scene and replaces
//! the scene only after the result validates, so a failure changes nothing.
//! CAD parts are refused: their mesh is a regenerated cache.
use crate::material_slots::{apply_slot_table, merge_slots};
use crate::{Mesh, Object, Scene};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;

impl Scene {
    /// Blender's Separate > By Loose Parts: split an editable mesh object
    /// into one object per connected component (see [`Mesh::loose_parts`]).
    /// The object keeps the first part (the one containing its lowest face),
    /// on private mesh data if the data was shared; each other part becomes a
    /// new object with the same transform, parent, collections and
    /// materials. Returns the new object IDs, empty when the mesh has a
    /// single part (nothing changes then).
    ///
    /// Fails without changing the scene for a missing object, a non-mesh
    /// object or a CAD part, or when the scene would exceed its limits.
    pub fn separate_loose_parts(&mut self, object: u64) -> Result<Vec<u64>> {
        let mesh = editable_mesh(self, object)?;
        let parts = mesh.loose_parts();
        if parts.len() <= 1 {
            return Ok(Vec::new());
        }
        ensure!(
            self.objects.len() + parts.len() - 1 <= 10_000,
            "Separating would exceed the scene's 10,000 object limit"
        );
        let mut candidate = self.clone();
        candidate.make_mesh_single_user(object)?;
        let mut parts = parts.into_iter();
        let first = parts.next().context("Mesh has no parts")?;
        *candidate
            .object_mesh_mut(object)
            .context("Object is not an editable mesh")? = first;
        let mut created = Vec::new();
        for part in parts {
            created.push(spawn_like(&mut candidate, object, part)?);
        }
        candidate
            .validate()
            .context("Separated objects exceed the scene's limits")?;
        *self = candidate;
        Ok(created)
    }

    /// Blender's Separate > Selection: move the given faces of an editable
    /// mesh object into a new object with the same transform, parent,
    /// collections and materials (see [`Mesh::separate_faces`]). The source
    /// object's mesh data is made single-user first. Returns the new
    /// object's ID.
    ///
    /// Fails without changing the scene for a missing object, a non-mesh
    /// object or a CAD part, an empty or invalid face set, or when every face
    /// is selected.
    pub fn separate_selected(&mut self, object: u64, faces: &BTreeSet<usize>) -> Result<u64> {
        editable_mesh(self, object)?;
        let mut candidate = self.clone();
        candidate.make_mesh_single_user(object)?;
        let part = candidate
            .object_mesh_mut(object)
            .context("Object is not an editable mesh")?
            .separate_faces(faces)?;
        let id = spawn_like(&mut candidate, object, part)?;
        candidate
            .validate()
            .context("Separated objects exceed the scene's limits")?;
        *self = candidate;
        Ok(id)
    }

    /// Blender's Join: append the meshes of `others` to `target`, mapping
    /// each through `target_world.inverse() * other_world` so the geometry
    /// stays where it was in the world (reflected objects keep outward
    /// faces), then remove the other objects. The target gets single-user
    /// mesh data and keeps its material slots; each other object's slots map
    /// to the target's slot with the same material, or are appended, and its
    /// faces are renumbered so they keep their materials. Mesh data blocks
    /// left without users by the join are removed. Children of removed
    /// objects keep their world transforms.
    ///
    /// Fails without changing the scene when `others` is empty, repeats an
    /// object or contains the target, when any object is missing, not a
    /// mesh, or a CAD part, when the target's transform is not invertible,
    /// or when the joined mesh would be invalid or exceed the limits.
    pub fn join_meshes(&mut self, target: u64, others: &[u64]) -> Result<()> {
        ensure!(
            !others.is_empty(),
            "Select at least one other mesh object to join"
        );
        editable_mesh(self, target)?;
        let mut seen = BTreeSet::new();
        for &other in others {
            ensure!(other != target, "Cannot join an object to itself");
            ensure!(seen.insert(other), "An object is listed twice");
            editable_mesh(self, other)?;
        }
        let target_world = self
            .world_transform(target)
            .context("Target object has an invalid hierarchy")?;
        let determinant = target_world.as_dmat4().determinant();
        ensure!(
            target_world.is_finite() && determinant.is_finite() && determinant.abs() > 1.0e-12,
            "Target object's transform cannot be inverted"
        );
        let inverse = target_world.inverse();
        let mut joined = editable_mesh(self, target)?.clone();
        let mut slots = self.material_slots(target).to_vec();
        let mut old_meshes = BTreeSet::new();
        for &other in others {
            let world = self
                .world_transform(other)
                .context("Object has an invalid hierarchy")?;
            let transform = inverse * world;
            ensure!(
                transform.is_finite(),
                "Object transform cannot be expressed in the target's space"
            );
            let table = merge_slots(&mut slots, self.material_slots(other))?;
            let source = editable_mesh(self, other)?;
            if table.iter().enumerate().all(|(i, &s)| i as u32 == s)
                && source.material_slot_count() <= table.len().max(1)
            {
                joined.append(source, transform)?;
            } else {
                let mut remapped = source.clone();
                apply_slot_table(&mut remapped, &table);
                joined.append(&remapped, transform)?;
            }
            if let Some(mesh) = self.object(other).and_then(Object::mesh_id) {
                old_meshes.insert(mesh);
            }
        }
        joined
            .validate()
            .context("Joined mesh is invalid or out of range")?;
        let mut candidate = self.clone();
        candidate.make_mesh_single_user(target)?;
        *candidate
            .object_mesh_mut(target)
            .context("Object is not an editable mesh")? = joined;
        if let Some(target_slots) = candidate
            .object_mut(target)
            .and_then(|object| object.data.material_ids_mut())
        {
            *target_slots = slots;
        }
        for &other in others {
            candidate.remove(other);
        }
        let orphaned: BTreeSet<u64> = old_meshes
            .into_iter()
            .filter(|&mesh| candidate.mesh_users(mesh) == 0)
            .collect();
        candidate.meshes.retain(|data| !orphaned.contains(&data.id));
        candidate
            .validate()
            .context("Joined object exceeds the scene's limits")?;
        *self = candidate;
        Ok(())
    }
}

/// The editable mesh of `object`, with a clear error for anything else.
fn editable_mesh(scene: &Scene, object: u64) -> Result<&Mesh> {
    let data = scene
        .object(object)
        .with_context(|| format!("Object {object} does not exist"))?;
    ensure!(
        !data.is_part(),
        "'{}' is a CAD part; convert it to a mesh first",
        data.name
    );
    ensure!(
        data.data.is_editable_mesh(),
        "'{}' is not a mesh object",
        data.name
    );
    scene
        .object_mesh(object)
        .with_context(|| format!("'{}' has no mesh data", data.name))
}

/// Add a mesh object holding `mesh` that copies `source`'s transform,
/// parent, collections, visibility and materials. Returns its ID.
fn spawn_like(scene: &mut Scene, source: u64, mesh: Mesh) -> Result<u64> {
    let original = scene
        .object(source)
        .context("Object does not exist")?
        .clone();
    let mesh_name = original
        .mesh_id()
        .and_then(|id| scene.mesh(id))
        .map_or_else(|| original.name.clone(), |data| data.name.clone());
    let mesh_id = scene.create_mesh_data(mesh_name, mesh)?;
    let id = scene.instantiate_mesh(
        original.name.clone(),
        mesh_id,
        original.data.material_ids().to_vec(),
    )?;
    let object = scene.object_mut(id).context("New object does not exist")?;
    object.transform = original.transform;
    object.parent = original.parent;
    object.parent_inverse = original.parent_inverse;
    object.visible = original.visible;
    object.selectable = original.selectable;
    object.collections = original.collections.clone();
    Ok(id)
}
