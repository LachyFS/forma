//! Picking faces under the pointer through a bounding volume hierarchy.
//!
//! `Scene::pick` tests every triangle of every mesh, which is fine for a
//! click but not for hover on every pointer move over a million-triangle
//! part. The tools build this index once per scene revision (for one object
//! when only that object matters) and query it per move. It is cheap to
//! build again: each mesh keeps its own triangle tree
//! ([`supersolid_core::InstanceTree`]).
use supersolid_core::{InstanceTree, Ray, Scene, Vec3};

/// A pick result: the object, its polygon index and the world hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PickHit {
    pub object: u64,
    pub face: usize,
    pub distance: f32,
    pub position: Vec3,
}

pub(crate) struct PickIndex {
    surfaces: InstanceTree,
}

impl PickIndex {
    /// Selectable, visible meshes of `scene` (only `object`, when given), as
    /// `Scene::pick` sees them.
    pub(crate) fn new(scene: &Scene, object: Option<u64>) -> Self {
        Self {
            surfaces: InstanceTree::new(scene, |instance| {
                instance.selectable && object.is_none_or(|object| object == instance.id)
            }),
        }
    }

    /// The same meshes before their modifiers, as `Scene::pick_cage` sees
    /// them.
    pub(crate) fn cages(scene: &Scene) -> Self {
        Self {
            surfaces: InstanceTree::cages(scene, |instance| instance.selectable),
        }
    }

    /// The nearest triangle hit by `ray`.
    pub(crate) fn pick(&self, ray: Ray) -> Option<PickHit> {
        let hit = self.surfaces.nearest(ray)?;
        Some(PickHit {
            object: hit.object,
            face: hit.face,
            distance: hit.distance,
            position: ray.origin + ray.direction.normalize_or_zero() * hit.distance,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::Primitive;

    /// The index agrees with `Scene::pick` (object, polygon and distance)
    /// on random rays through a scene of several transformed meshes.
    #[test]
    fn picks_match_the_scene_on_random_rays() {
        let mut scene = Scene::empty();
        for (k, primitive) in [
            Primitive::Cube,
            Primitive::Sphere,
            Primitive::Torus,
            Primitive::Cylinder,
        ]
        .into_iter()
        .enumerate()
        {
            let id = scene.add(primitive);
            let object = scene.object_mut(id).unwrap();
            object.transform.translation = Vec3::new(k as f32 * 2.5 - 3.0, 0.3 * k as f32, 0.0);
            object.transform.rotation = Vec3::new(0.3, 0.5 * k as f32, 0.1);
            object.transform.scale = Vec3::new(1.0, 0.8 + 0.1 * k as f32, 1.2);
        }
        let index = PickIndex::new(&scene, None);
        let cages = PickIndex::cages(&scene);
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
        };
        let mut hits = 0;
        for _ in 0..3000 {
            let origin = Vec3::new(random() * 6.0, random() * 4.0 + 1.0, 8.0);
            let target = Vec3::new(random() * 5.0, random() * 1.5, random());
            let ray = Ray {
                origin,
                direction: (target - origin).normalize(),
            };
            let expected = scene.pick(ray);
            let actual = index.pick(ray);
            // No modifiers here, so the cages are the same meshes.
            assert_eq!(cages.pick(ray), actual);
            match (expected, actual) {
                (None, None) => {}
                (Some(e), Some(a)) => {
                    hits += 1;
                    assert_eq!((e.object_id, e.face), (a.object, a.face));
                    assert!((e.distance - a.distance).abs() < 1.0e-3);
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(hits > 500, "too few hits to be meaningful: {hits}");
        // Restricting to one object ignores the others.
        let first = scene.objects[0].id;
        let only = PickIndex::new(&scene, Some(first));
        let through = Ray {
            origin: Vec3::new(-3.0, 0.0, 9.0),
            direction: Vec3::NEG_Z,
        };
        assert_eq!(only.pick(through).map(|h| h.object), Some(first));
    }
}
