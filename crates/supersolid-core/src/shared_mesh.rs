//! A mesh shared between scenes, threads and undo steps without copying it.
//!
//! The editor hands the renderer a snapshot of the scene on every edit, keeps
//! undo steps, and lets tools hold the scene a drag started from. All of them
//! hold the same [`SharedMesh`]; the first write through one of them makes its
//! own copy. Moving an object in a scene with a million triangles therefore
//! copies no vertices.
//!
//! What is expensive to derive from a mesh is kept beside it and shared the
//! same way: that it is valid, its content hash and the triangle tree that
//! picking and visibility tests walk. Any write drops them.
//!
//! [`SharedMesh::id`] names the content. Two meshes with the same id are the
//! same, so a renderer that has uploaded an id never has to look at the
//! vertices again.
use crate::Mesh;
use crate::surface_query::MeshTree;
use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// A copy-on-write [`Mesh`]. It reads and writes like one: `&mut` access
/// copies the mesh first when something else still holds it.
#[derive(Clone, Default)]
pub struct SharedMesh(Arc<Shared>);

#[derive(Default)]
struct Shared {
    mesh: Mesh,
    derived: Derived,
}

/// Data computed from the mesh on first use.
#[derive(Default)]
struct Derived {
    id: OnceLock<u64>,
    fingerprint: OnceLock<u64>,
    valid: OnceLock<()>,
    tree: OnceLock<Box<MeshTree>>,
}

impl Clone for Shared {
    /// Only `Arc::make_mut` clones: the copy is about to change.
    fn clone(&self) -> Self {
        Self {
            mesh: self.mesh.clone(),
            derived: Derived::default(),
        }
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl SharedMesh {
    pub fn new(mesh: Mesh) -> Self {
        Self(Arc::new(Shared {
            mesh,
            derived: Derived::default(),
        }))
    }

    /// A mesh nobody needs to check again: one derived from a valid mesh for
    /// display, where a degenerate face does no harm.
    pub fn assume_valid(mesh: Mesh) -> Self {
        let shared = Self::new(mesh);
        let _ = shared.0.derived.valid.set(());
        shared
    }

    /// Names this content within the process: clones share it, a write
    /// replaces it, and it is never reused. Meshes with equal content that
    /// were built separately have different ids.
    pub fn id(&self) -> u64 {
        *self
            .0
            .derived
            .id
            .get_or_init(|| NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// A hash of the content, for caches that must survive a rebuild of an
    /// equal mesh.
    pub fn fingerprint(&self) -> u64 {
        *self
            .0
            .derived
            .fingerprint
            .get_or_init(|| crate::modifiers::mesh_fingerprint(&self.0.mesh))
    }

    /// [`Mesh::validate`], checked once per content.
    pub fn validate(&self) -> Result<()> {
        if self.0.derived.valid.get().is_none() {
            self.0.mesh.validate()?;
            let _ = self.0.derived.valid.set(());
        }
        Ok(())
    }

    /// The triangle tree for ray queries, built on first use. Large meshes
    /// take tens of milliseconds: call this from a background thread first
    /// (see [`SharedMesh::has_tree`]) where a frame would wait for it.
    pub fn tree(&self) -> &MeshTree {
        self.0
            .derived
            .tree
            .get_or_init(|| Box::new(MeshTree::new(&self.0.mesh)))
    }

    /// Whether [`SharedMesh::tree`] returns at once.
    pub fn has_tree(&self) -> bool {
        self.0.derived.tree.get().is_some()
    }

    /// Whether both are the same allocation, and so certainly equal.
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// The mesh itself, copied only when something else still holds it.
    pub fn into_mesh(self) -> Mesh {
        match Arc::try_unwrap(self.0) {
            Ok(shared) => shared.mesh,
            Err(shared) => shared.mesh.clone(),
        }
    }
}

impl Deref for SharedMesh {
    type Target = Mesh;

    fn deref(&self) -> &Mesh {
        &self.0.mesh
    }
}

impl DerefMut for SharedMesh {
    fn deref_mut(&mut self) -> &mut Mesh {
        let shared = Arc::make_mut(&mut self.0);
        shared.derived = Derived::default();
        &mut shared.mesh
    }
}

impl From<Mesh> for SharedMesh {
    fn from(mesh: Mesh) -> Self {
        Self::new(mesh)
    }
}

impl PartialEq for SharedMesh {
    fn eq(&self, other: &Self) -> bool {
        self.same(other) || self.0.mesh == other.0.mesh
    }
}

impl PartialEq<Mesh> for SharedMesh {
    fn eq(&self, other: &Mesh) -> bool {
        self.0.mesh == *other
    }
}

impl fmt::Debug for SharedMesh {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.mesh.fmt(formatter)
    }
}

impl Serialize for SharedMesh {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.mesh.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SharedMesh {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Mesh::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Primitive, Scene, Vec3};

    #[test]
    fn clones_share_until_one_is_written() {
        let mut a = SharedMesh::new(Mesh::primitive(Primitive::Cube));
        let b = a.clone();
        assert!(a.same(&b) && a.id() == b.id());
        a.positions[0].x += 1.0;
        assert!(!a.same(&b));
        assert_ne!(a.id(), b.id());
        assert_ne!(a, b);
        assert_eq!(b, Mesh::primitive(Primitive::Cube));
        // Writing it back makes them equal again, though not the same.
        a.positions[0].x -= 1.0;
        assert_eq!(a, b);
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_ne!(a.id(), b.id());
        // The exact normals of a part are content too.
        a.attributes.corner_normals = vec![[0, 0]; 24];
        a.validate().unwrap();
        assert_ne!(a, b);
        let flat = a.fingerprint();
        assert_ne!(flat, b.fingerprint());
        a.attributes.corner_normals[5] = [0, 1];
        assert_ne!(a.fingerprint(), flat);
    }

    #[test]
    fn a_write_in_place_also_renews_what_was_derived() {
        let mut mesh = SharedMesh::new(Mesh::primitive(Primitive::Cube));
        let (id, fingerprint) = (mesh.id(), mesh.fingerprint());
        mesh.validate().unwrap();
        mesh.tree();
        mesh.positions[0] = Vec3::splat(f32::NAN);
        assert!(!mesh.has_tree());
        assert_ne!(mesh.id(), id);
        assert_ne!(mesh.fingerprint(), fingerprint);
        assert!(mesh.validate().is_err());
    }

    #[test]
    fn scene_copies_share_meshes_and_files_do_not_change() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Sphere);
        let copy = scene.clone();
        assert!(scene.meshes[0].mesh.same(&copy.meshes[0].mesh));
        // Moving the object leaves the mesh shared; editing it does not.
        scene.object_mut(id).unwrap().transform.translation.x = 3.0;
        assert!(scene.meshes[0].mesh.same(&copy.meshes[0].mesh));
        scene.object_mesh_mut(id).unwrap().positions[0].x += 0.5;
        assert!(!scene.meshes[0].mesh.same(&copy.meshes[0].mesh));
        let mesh = Mesh::primitive(Primitive::Torus);
        assert_eq!(
            serde_json::to_string(&SharedMesh::new(mesh.clone())).unwrap(),
            serde_json::to_string(&mesh).unwrap()
        );
    }
}
