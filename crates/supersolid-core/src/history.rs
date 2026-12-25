use crate::Scene;
use glam::Vec3;
use std::collections::VecDeque;

/// New positions (and optionally sculpt mask values) for some vertices of
/// one mesh object: a cheap undo step for a sculpt stroke, which stores only
/// the vertices it touched instead of a copy of the scene.
///
/// Applying a delta swaps its values with the mesh's, so afterwards the
/// delta holds what it replaced and applying it again reverts the change.
#[derive(Clone, Debug, PartialEq)]
pub struct VertexDelta {
    pub object: u64,
    pub indices: Vec<u32>,
    pub positions: Vec<Vec3>,
    /// Values of the [`crate::sculpt::MASK_LAYER`] weight layer, one per
    /// index, or `None` when the stroke left the mask alone.
    pub mask: Option<Vec<f32>>,
}

impl VertexDelta {
    /// Swap the delta's values with the object's mesh. Fails, changing
    /// nothing, when the object has no editable mesh or an index is out of
    /// range.
    pub fn swap(&mut self, scene: &mut Scene) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.indices.len() == self.positions.len()
                && self
                    .mask
                    .as_ref()
                    .is_none_or(|mask| mask.len() == self.indices.len()),
            "Vertex delta lengths disagree"
        );
        let mesh = scene
            .object_mesh_mut(self.object)
            .ok_or_else(|| anyhow::anyhow!("The sculpted object no longer has a mesh"))?;
        let count = mesh.positions.len();
        anyhow::ensure!(
            self.indices.iter().all(|&index| (index as usize) < count),
            "The sculpted mesh changed its vertex count"
        );
        if let Some(mask) = &mut self.mask {
            if mesh.weight_layer(crate::sculpt::MASK_LAYER).is_none() {
                mesh.add_weight_layer(crate::sculpt::MASK_LAYER, 0.0)?;
            }
            let layer = mesh
                .weight_layer_mut(crate::sculpt::MASK_LAYER)
                .expect("mask layer exists");
            layer.weights.resize(count, 0.0);
            for (&index, value) in self.indices.iter().zip(mask.iter_mut()) {
                std::mem::swap(&mut layer.weights[index as usize], value);
            }
        }
        for (&index, position) in self.indices.iter().zip(&mut self.positions) {
            std::mem::swap(&mut mesh.positions[index as usize], position);
        }
        Ok(())
    }

    fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.indices.len() * std::mem::size_of::<u32>()
            + self.positions.len() * std::mem::size_of::<Vec3>()
            + self.mask.as_ref().map_or(0, |mask| mask.len() * 4)
    }
}

/// What an undo or redo restored.
#[derive(Clone, Debug, PartialEq)]
pub enum Restored {
    /// A whole scene: anything may have changed.
    Scene,
    /// Only these vertices of one mesh object moved or changed mask.
    Vertices { object: u64, indices: Vec<u32> },
}

/// One undo step.
enum Step {
    Scene(Box<Scene>),
    /// A whole document, which another one took the place of.
    Document(Box<Scene>),
    Vertices(VertexDelta),
}

impl Step {
    fn bytes(&self) -> usize {
        match self {
            Self::Scene(scene) | Self::Document(scene) => scene_bytes(scene),
            Self::Vertices(delta) => delta.bytes(),
        }
    }
}

/// Whole-scene transactions plus cheap per-stroke vertex steps. Call
/// `checkpoint` immediately before an edit, once per drag or command. Both
/// step count and estimated memory are bounded so a large imported model
/// does not retain dozens of copies. At least the latest transaction is
/// retained, even if that one scene exceeds the budget.
pub struct History {
    undo: VecDeque<Step>,
    redo: VecDeque<Step>,
    limit: usize,
    byte_limit: usize,
    /// Bumped by every checkpoint, undo and redo (see [`History::version`]).
    version: u64,
}

impl Default for History {
    fn default() -> Self {
        Self {
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            limit: 64,
            byte_limit: 256 * 1024 * 1024,
            version: 0,
        }
    }
}

impl History {
    pub fn checkpoint(&mut self, scene: &Scene) {
        self.checkpoint_owned(scene.clone());
    }

    /// Records a snapshot taken before an edit that may fail. Take the copy
    /// first, apply the edit, and record the copy only once it succeeded, so
    /// a failed edit neither adds an undo step nor clears redo.
    pub fn checkpoint_owned(&mut self, mut before: Scene) {
        // Evaluated modifier results are derived data; do not retain them.
        before.clear_modifier_caches();
        self.push(Step::Scene(Box::new(before)));
    }

    /// Records `scene` before another document takes its place in the same
    /// history. A section belongs to the model it cuts, so unlike after an
    /// edit each document comes back with its own.
    pub fn checkpoint_document(&mut self, scene: &Scene) {
        let mut before = scene.clone();
        before.clear_modifier_caches();
        self.push(Step::Document(Box::new(before)));
    }

    /// Records an edit that was already applied to the scene, as the values
    /// it replaced: `delta` holds the old positions (and mask values) of the
    /// vertices the edit changed.
    pub fn checkpoint_vertices(&mut self, delta: VertexDelta) {
        self.push(Step::Vertices(delta));
    }

    fn push(&mut self, step: Step) {
        self.version += 1;
        self.redo.clear();
        self.undo.push_back(step);
        Self::trim(&mut self.undo, self.limit, self.byte_limit);
    }

    pub fn undo(&mut self, scene: &mut Scene) -> bool {
        self.undo_step(scene).is_some()
    }

    pub fn redo(&mut self, scene: &mut Scene) -> bool {
        self.redo_step(scene).is_some()
    }

    /// Undo one step and say what it restored.
    pub fn undo_step(&mut self, scene: &mut Scene) -> Option<Restored> {
        let restored = Self::apply(&mut self.undo, &mut self.redo, scene)?;
        self.version += 1;
        Self::trim(&mut self.redo, self.limit, self.byte_limit);
        Some(restored)
    }

    /// Redo one step and say what it restored.
    pub fn redo_step(&mut self, scene: &mut Scene) -> Option<Restored> {
        let restored = Self::apply(&mut self.redo, &mut self.undo, scene)?;
        self.version += 1;
        Self::trim(&mut self.undo, self.limit, self.byte_limit);
        Some(restored)
    }

    /// Move the newest step of `from` onto `to`, applying it. A vertex step
    /// that no longer fits its mesh (a linear history never produces one)
    /// is dropped and the step below it is tried.
    fn apply(
        from: &mut VecDeque<Step>,
        to: &mut VecDeque<Step>,
        scene: &mut Scene,
    ) -> Option<Restored> {
        loop {
            match from.pop_back()? {
                Step::Scene(other) => {
                    let current = std::mem::replace(scene, *other);
                    // Part of how the model is looked at. Undoing an edit
                    // should not also move the cut.
                    scene.section = current.section;
                    to.push_back(Step::Scene(Box::new(current)));
                    return Some(Restored::Scene);
                }
                Step::Document(other) => {
                    let current = std::mem::replace(scene, *other);
                    to.push_back(Step::Document(Box::new(current)));
                    return Some(Restored::Scene);
                }
                Step::Vertices(mut delta) => {
                    if delta.swap(scene).is_err() {
                        continue;
                    }
                    let restored = Restored::Vertices {
                        object: delta.object,
                        indices: delta.indices.clone(),
                    };
                    to.push_back(Step::Vertices(delta));
                    return Some(restored);
                }
            }
        }
    }

    /// Changes with every checkpoint, undo and redo, so callers can tell
    /// that the document moved to another undo step (unlike the stack depth,
    /// which stays put once the history is trimmed to its limit).
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn trim(stack: &mut VecDeque<Step>, limit: usize, byte_limit: usize) {
        let mut bytes: usize = stack.iter().map(Step::bytes).sum();
        while stack.len() > limit || (stack.len() > 1 && bytes > byte_limit) {
            if let Some(step) = stack.pop_front() {
                bytes = bytes.saturating_sub(step.bytes());
            }
        }
    }
}

fn scene_bytes(scene: &Scene) -> usize {
    let objects = scene
        .objects
        .iter()
        .map(|object| {
            let sketch = match &object.data {
                crate::ObjectData::Sketch { sketch } => sketch.approximate_bytes(),
                _ => 0,
            };
            std::mem::size_of_val(object) + object.name.len() + sketch
        })
        .sum::<usize>();
    let meshes = scene
        .meshes
        .iter()
        .map(|data| {
            std::mem::size_of_val(data)
                + data.name.len()
                + data.mesh.positions.len() * std::mem::size_of::<glam::Vec3>()
                + data.mesh.groups.len() * std::mem::size_of::<u32>()
                + std::mem::size_of_val(data.mesh.attributes.corner_normals.as_slice())
                + data
                    .mesh
                    .faces
                    .iter()
                    .map(|face| face.len() * 4 + 24)
                    .sum::<usize>()
        })
        .sum::<usize>();
    let materials = scene
        .materials
        .iter()
        .map(|data| {
            std::mem::size_of_val(data)
                + data.name.len()
                + data.material.custom_code.len()
                + data
                    .material
                    .textures
                    .iter()
                    .flatten()
                    .map(|image| image.rgba.len() + image.name.len())
                    .sum::<usize>()
        })
        .sum::<usize>();
    let parts = scene
        .parts
        .iter()
        .map(crate::PartData::approximate_bytes)
        .sum::<usize>();
    objects + meshes + materials + parts + scene.parameters.approximate_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Sketch, SketchCurve, SketchEntity, Vec2};

    #[test]
    fn sketch_curves_count_toward_the_history_budget() {
        let mut scene = Scene::empty();
        let id = scene.add_sketch("Sketch", Sketch::default()).unwrap();
        let empty = scene_bytes(&scene);
        let sketch = scene.object_sketch_mut(id).unwrap();
        for i in 0..1000 {
            let x = i as f32;
            sketch.entities.push(SketchEntity::from(SketchCurve::Line {
                start: Vec2::new(x, 0.0),
                end: Vec2::new(x, 1.0),
            }));
        }
        assert!(scene_bytes(&scene) >= empty + 1000 * std::mem::size_of::<SketchEntity>());
    }

    #[test]
    fn face_groups_count_toward_the_history_budget() {
        let mut scene = Scene::empty();
        let id = scene.add(crate::Primitive::Plane);
        let plain = scene_bytes(&scene);
        let mesh = scene.object_mesh_mut(id).unwrap();
        mesh.faces = vec![vec![0, 1, 2], vec![0, 2, 3]];
        mesh.groups = vec![0; 2];
        let faces_only = {
            let mut copy = scene.clone();
            copy.object_mesh_mut(id).unwrap().groups.clear();
            scene_bytes(&copy)
        };
        assert!(plain > 0);
        assert_eq!(
            scene_bytes(&scene),
            faces_only + 2 * std::mem::size_of::<u32>()
        );
    }

    #[test]
    fn parameters_and_exact_normals_count_toward_the_history_budget() {
        let mut scene = Scene::empty();
        let id = scene.add(crate::Primitive::Plane);
        let plain = scene_bytes(&scene);
        let mesh = scene.object_mesh_mut(id).unwrap();
        mesh.attributes.corner_normals = vec![[0, 0]; 4];
        assert_eq!(scene_bytes(&scene), plain + 16);
        for name in ["wall", "lip"] {
            scene.parameters.add(name, "3", scene.units).unwrap();
        }
        assert!(scene_bytes(&scene) > plain + 16 + 2 * std::mem::size_of::<crate::Parameter>());
    }

    #[test]
    fn versions_change_with_every_step_even_when_trimmed() {
        let mut history = History {
            limit: 2,
            ..History::default()
        };
        let mut scene = Scene::empty();
        let mut seen = vec![history.version()];
        for _ in 0..4 {
            history.checkpoint(&scene);
            seen.push(history.version());
        }
        assert!(history.undo(&mut scene));
        seen.push(history.version());
        assert!(history.redo(&mut scene));
        seen.push(history.version());
        let mut unique = seen.clone();
        unique.dedup();
        assert_eq!(unique, seen, "every step has its own version");
        // A failed undo or redo changes nothing.
        let mut empty = History::default();
        assert!(!empty.undo(&mut scene));
        assert_eq!(empty.version(), 0);
    }

    #[test]
    fn owned_checkpoints_undo_like_borrowed_ones() {
        let mut history = History::default();
        let mut scene = Scene::empty();
        let before = scene.clone();
        scene.add_sketch("Sketch", Sketch::default()).unwrap();
        history.checkpoint_owned(before.clone());
        assert!(history.undo(&mut scene));
        assert_eq!(scene, before);
        assert!(history.redo(&mut scene));
        assert_eq!(scene.objects.len(), 1);
    }
}
