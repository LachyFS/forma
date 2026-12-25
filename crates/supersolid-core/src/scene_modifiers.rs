//! Scene integration of modifier stacks: editing stacks, lazy cached
//! evaluation, evaluated and cage mesh instances, and applying modifiers.
use crate::{
    EvalMode, FxHasher, Hit, Mesh, MeshInstance, Modifier, ModifierContext, ModifierIssue,
    ObjectData, ObjectResolver, Ray, Scene, SharedMesh, StackEvaluation,
    modifiers::{
        MAX_MODIFIER_NAME, MAX_MODIFIERS, MAX_REFERENCE_DEPTH, evaluate_modifiers_with,
        evaluate_stack_from, modifiers_fingerprint,
    },
    scene::{intersect_triangle, ray_intersects_mesh_bounds},
};
use anyhow::{Context, Result, bail, ensure};
use glam::{Mat4, Vec3};
use std::{cell::RefCell, hash::Hasher};

/// What evaluating an object produced.
enum Evaluated<'a> {
    /// No active modifiers: the base mesh itself.
    Base(&'a SharedMesh),
    /// A cached stack evaluation.
    Stack(&'a StackEvaluation),
}

impl<'a> Evaluated<'a> {
    fn mesh(&self) -> &'a SharedMesh {
        match self {
            Self::Base(mesh) => mesh,
            Self::Stack(evaluation) => &evaluation.mesh,
        }
    }
}

/// Resolves objects referenced by an object's modifiers during evaluation.
struct SceneObjects<'s, 'c> {
    scene: &'s Scene,
    owner: u64,
    mode: EvalMode,
    /// Objects being evaluated further up the call stack (cycle guard).
    chain: &'c RefCell<Vec<u64>>,
}

impl ObjectResolver for SceneObjects<'_, '_> {
    fn relative_transform(&self, object: u64) -> Result<Mat4> {
        self.scene
            .relative_transform(self.owner, object)
            .context("The referenced object does not exist")
    }

    fn evaluated_mesh(&self, object: u64) -> Result<&Mesh> {
        {
            let chain = self.chain.borrow();
            ensure!(
                object != self.owner && !chain.contains(&object),
                "The referenced object depends on this one (dependency cycle)"
            );
            ensure!(
                chain.len() < MAX_REFERENCE_DEPTH,
                "Objects reference each other more than {MAX_REFERENCE_DEPTH} levels deep"
            );
        }
        let evaluated = self
            .scene
            .evaluate(object, self.mode, self.chain)
            .context("The referenced object does not exist or has no mesh")?;
        Ok(evaluated.mesh())
    }

    fn material_slots(&self) -> &[u64] {
        self.scene.material_slots(self.owner)
    }
}

impl Scene {
    /// The modifier stack of a mesh object.
    pub fn object_modifiers(&self, object: u64) -> Option<&[Modifier]> {
        match &self.object(object)?.data {
            ObjectData::Mesh { modifiers, .. } => Some(modifiers),
            _ => None,
        }
    }

    /// Mutable access to a mesh object's modifier stack. Prefer the
    /// validating helpers ([`Scene::add_modifier`], [`Scene::set_modifier`],
    /// ...); `Scene::validate` rejects invalid settings on save.
    pub fn object_modifiers_mut(&mut self, object: u64) -> Option<&mut Vec<Modifier>> {
        match &mut self.object_mut(object)?.data {
            ObjectData::Mesh { modifiers, .. } => Some(modifiers),
            _ => None,
        }
    }

    /// Append a modifier to a mesh object's stack, renaming it if needed so
    /// names stay unique ("Mirror", "Mirror.001", ...). Returns its index.
    pub fn add_modifier(&mut self, object: u64, mut modifier: Modifier) -> Result<usize> {
        modifier.validate()?;
        self.check_references(object, &modifier)?;
        let modifiers = self
            .object_modifiers(object)
            .context("Modifiers can only be added to mesh objects")?;
        ensure!(
            modifiers.len() < MAX_MODIFIERS,
            "An object may have at most {MAX_MODIFIERS} modifiers"
        );
        modifier.name = unique_modifier_name(&modifier.name, modifiers, None);
        let modifiers = self
            .object_modifiers_mut(object)
            .context("Modifiers can only be added to mesh objects")?;
        modifiers.push(modifier);
        Ok(modifiers.len() - 1)
    }

    /// Replace the modifier at `index` (for example after editing its
    /// settings in a panel), keeping names unique.
    pub fn set_modifier(
        &mut self,
        object: u64,
        index: usize,
        mut modifier: Modifier,
    ) -> Result<()> {
        modifier.validate()?;
        self.check_references(object, &modifier)?;
        let modifiers = self
            .object_modifiers(object)
            .context("Object has no modifier stack")?;
        ensure!(index < modifiers.len(), "Modifier does not exist");
        modifier.name = unique_modifier_name(&modifier.name, modifiers, Some(index));
        let modifiers = self
            .object_modifiers_mut(object)
            .context("Object has no modifier stack")?;
        modifiers[index] = modifier;
        Ok(())
    }

    /// Remove and return the modifier at `index`.
    pub fn remove_modifier(&mut self, object: u64, index: usize) -> Result<Modifier> {
        let modifiers = self
            .object_modifiers_mut(object)
            .context("Object has no modifier stack")?;
        ensure!(index < modifiers.len(), "Modifier does not exist");
        Ok(modifiers.remove(index))
    }

    /// Move the modifier at `from` to position `to` (Blender's move up/down
    /// and drag reordering).
    pub fn move_modifier(&mut self, object: u64, from: usize, to: usize) -> Result<()> {
        let modifiers = self
            .object_modifiers_mut(object)
            .context("Object has no modifier stack")?;
        ensure!(
            from < modifiers.len() && to < modifiers.len(),
            "Modifier does not exist"
        );
        let modifier = modifiers.remove(from);
        modifiers.insert(to, modifier);
        Ok(())
    }

    /// The object's mesh after its modifier stack in `mode` (the base mesh
    /// when no modifier is active). Evaluated lazily and cached until the
    /// object, its mesh or a referenced object changes.
    pub fn evaluated_mesh(&self, object: u64, mode: EvalMode) -> Option<&Mesh> {
        self.evaluated_shared(object, mode).map(|mesh| &**mesh)
    }

    /// [`Scene::evaluated_mesh`] with its identity and cached triangle tree.
    pub fn evaluated_shared(&self, object: u64, mode: EvalMode) -> Option<&SharedMesh> {
        Some(self.evaluate(object, mode, &RefCell::default())?.mesh())
    }

    /// Modifiers that failed when evaluating `object` in `mode` (they were
    /// skipped). Empty when everything succeeded.
    pub fn modifier_issues(&self, object: u64, mode: EvalMode) -> Vec<ModifierIssue> {
        let mut issues = match self.evaluate(object, mode, &RefCell::default()) {
            Some(Evaluated::Stack(evaluation)) => evaluation.issues.clone(),
            _ => Vec::new(),
        };
        // Renaming a modifier does not evaluate it again.
        let modifiers = self.object_modifiers(object).unwrap_or_default();
        for issue in issues.iter_mut().filter(|issue| !issue.name.is_empty()) {
            if let Some(modifier) = modifiers.get(issue.index) {
                issue.name.clone_from(&modifier.name);
            }
        }
        issues
    }

    /// Like [`Scene::mesh_instance`] with an explicit evaluation mode. Final
    /// renders should use [`EvalMode::Render`].
    pub fn mesh_instance_for(&self, id: u64, mode: EvalMode) -> Option<MeshInstance<'_>> {
        let object = self.object(id)?;
        let base_mesh = self.object_mesh(id)?;
        let shared = self.evaluated_shared(id, mode)?;
        Some(MeshInstance {
            object,
            mesh: shared,
            base_mesh,
            shared,
            material: self.object_material(id)?,
            world_transform: self.world_transform(id)?,
        })
    }

    /// Every mesh instance evaluated in `mode`.
    pub fn mesh_instances_for(
        &self,
        mode: EvalMode,
    ) -> impl Iterator<Item = MeshInstance<'_>> + '_ {
        self.objects
            .iter()
            .filter_map(move |object| self.mesh_instance_for(object.id, mode))
    }

    /// The object's unmodified base mesh as an instance (`mesh` and
    /// `base_mesh` both point at it), for edit-mode drawing and element
    /// picking.
    pub fn cage_instance(&self, id: u64) -> Option<MeshInstance<'_>> {
        let object = self.object(id)?;
        let shared = self.object_shared_mesh(id)?;
        Some(MeshInstance {
            object,
            mesh: shared,
            base_mesh: shared,
            shared,
            material: self.object_material(id)?,
            world_transform: self.world_transform(id)?,
        })
    }

    /// Like [`Scene::pick`] against base meshes instead of evaluated ones,
    /// so `Hit::face` indexes the editable mesh. Use it for edit-mode
    /// element picking on objects with modifiers.
    pub fn pick_cage(&self, ray: Ray) -> Option<Hit> {
        if !ray.origin.is_finite() || !ray.direction.is_finite() {
            return None;
        }
        let direction = ray.direction.normalize_or_zero();
        if direction == Vec3::ZERO {
            return None;
        }
        let mut closest: Option<Hit> = None;
        for object in &self.objects {
            if !object.selectable || !self.is_effectively_visible(object.id) {
                continue;
            }
            let Some(instance) = self.cage_instance(object.id) else {
                continue;
            };
            let matrix = instance.world_transform;
            if !matrix.is_finite() || matrix.determinant() == 0.0 {
                continue;
            }
            let inverse = matrix.inverse();
            if !inverse.is_finite() {
                continue;
            }
            let origin = inverse.transform_point3(ray.origin);
            let local_direction = inverse.transform_vector3(direction);
            if !ray_intersects_mesh_bounds(origin, local_direction, instance.mesh) {
                continue;
            }
            for (triangle, face) in instance.mesh.triangles_with_faces() {
                let [a, b, c] = triangle.map(|v| instance.mesh.positions[v as usize]);
                if let Some(distance) = intersect_triangle(origin, local_direction, a, b, c)
                    && closest.is_none_or(|hit| distance < hit.distance)
                {
                    closest = Some(Hit {
                        object_id: object.id,
                        face,
                        distance,
                        position: ray.origin + direction * distance,
                    });
                }
            }
        }
        closest
    }

    /// Apply one modifier to the base mesh and remove it from the stack
    /// (Blender's Apply). It is evaluated on the base mesh as if it were
    /// first in the stack, with viewport settings. Linked mesh data is made
    /// single-user first. Fails without changing anything if the modifier
    /// is disabled or fails.
    pub fn apply_modifier(&mut self, object: u64, index: usize) -> Result<()> {
        let modifier = self
            .object_modifiers(object)
            .context("Object has no modifier stack")?
            .get(index)
            .context("Modifier does not exist")?
            .clone();
        ensure!(
            modifier.enabled,
            "Modifier '{}' is disabled; enable it before applying",
            modifier.name
        );
        let result = {
            let base = self.object_mesh(object).context("Object has no mesh")?;
            let chain = RefCell::new(vec![object]);
            let resolver = SceneObjects {
                scene: self,
                owner: object,
                mode: EvalMode::Viewport,
                chain: &chain,
            };
            let context = ModifierContext::with_objects(EvalMode::Viewport, &resolver);
            modifier
                .apply(base, &context)
                .with_context(|| format!("Cannot apply modifier '{}'", modifier.name))?
        };
        self.replace_base_mesh(object, result)?;
        if let Some(modifiers) = self.object_modifiers_mut(object) {
            modifiers.remove(index);
        }
        Ok(())
    }

    /// Apply the whole stack in viewport mode and clear it (Blender's Apply
    /// All / Convert to Mesh). Fails without changing anything if any active
    /// modifier fails.
    pub fn apply_modifiers(&mut self, object: u64) -> Result<()> {
        let modifiers = self
            .object_modifiers(object)
            .context("Object has no modifier stack")?;
        if modifiers.is_empty() {
            return Ok(());
        }
        let result = {
            let base = self.object_mesh(object).context("Object has no mesh")?;
            let chain = RefCell::new(vec![object]);
            let resolver = SceneObjects {
                scene: self,
                owner: object,
                mode: EvalMode::Viewport,
                chain: &chain,
            };
            let context = ModifierContext::with_objects(EvalMode::Viewport, &resolver);
            evaluate_modifiers_with(base, modifiers, &context)?
        };
        self.replace_base_mesh(object, result)?;
        if let Some(modifiers) = self.object_modifiers_mut(object) {
            modifiers.clear();
        }
        Ok(())
    }

    /// Drop all but the most recent cached evaluations of every object.
    /// Called automatically by mutable accessors.
    pub fn prune_modifier_caches(&mut self) {
        for object in &mut self.objects {
            object.modifier_cache.prune();
        }
    }

    /// Drop every cached evaluation (for example before storing an undo
    /// snapshot).
    pub fn clear_modifier_caches(&mut self) {
        for object in &mut self.objects {
            object.modifier_cache.clear();
        }
    }

    /// Clear references to a removed object from every modifier.
    pub(crate) fn forget_modifier_references(&mut self, removed: u64) {
        for object in &mut self.objects {
            if let ObjectData::Mesh { modifiers, .. } = &mut object.data {
                for modifier in modifiers {
                    modifier.kind.forget_object(removed);
                }
            }
        }
    }

    fn replace_base_mesh(&mut self, object: u64, mesh: Mesh) -> Result<()> {
        mesh.validate()?;
        self.make_mesh_single_user(object)?;
        *self
            .object_mesh_mut(object)
            .context("Object has no editable mesh")? = mesh;
        Ok(())
    }

    /// Reject references to missing objects, to the object itself, and mesh
    /// references that would form a dependency cycle.
    fn check_references(&self, object: u64, modifier: &Modifier) -> Result<()> {
        for referenced in modifier.referenced_objects() {
            ensure!(
                referenced != object,
                "A modifier cannot reference its own object"
            );
            ensure!(
                self.object(referenced).is_some(),
                "The referenced object does not exist"
            );
        }
        for referenced in modifier.referenced_meshes() {
            ensure!(
                self.object_mesh(referenced).is_some(),
                "The referenced object has no mesh"
            );
            if self.mesh_depends_on(referenced, object, 0) {
                bail!("The referenced object already depends on this one (dependency cycle)");
            }
        }
        Ok(())
    }

    /// Whether `object`'s evaluated mesh reads `target`'s mesh.
    fn mesh_depends_on(&self, object: u64, target: u64, depth: usize) -> bool {
        if object == target {
            return true;
        }
        if depth >= MAX_REFERENCE_DEPTH {
            return true;
        }
        self.object_modifiers(object).is_some_and(|modifiers| {
            modifiers.iter().any(|modifier| {
                modifier
                    .referenced_meshes()
                    .into_iter()
                    .any(|next| self.mesh_depends_on(next, target, depth + 1))
            })
        })
    }

    /// `owner_world.inverse() * object_world`.
    fn relative_transform(&self, owner: u64, object: u64) -> Option<Mat4> {
        let owner = self.world_transform(owner)?;
        let object = self.world_transform(object)?;
        let matrix = owner.inverse() * object;
        matrix.is_finite().then_some(matrix)
    }

    /// Evaluate `object` in `mode`, using and filling its cache.
    fn evaluate<'a>(
        &'a self,
        object: u64,
        mode: EvalMode,
        chain: &RefCell<Vec<u64>>,
    ) -> Option<Evaluated<'a>> {
        let base = self.object_shared_mesh(object)?;
        let entry = self.object(object)?;
        let modifiers = match &entry.data {
            ObjectData::Mesh { modifiers, .. } if modifiers.iter().any(|m| m.is_active(mode)) => {
                modifiers
            }
            _ => return Some(Evaluated::Base(base)),
        };
        let keys = self.evaluation_keys(object, mode, &mut chain.borrow().clone())?;
        let cache = &entry.modifier_cache;
        let evaluation = cache.get_or_insert_with(*keys.last()?, || {
            chain.borrow_mut().push(object);
            let resolver = SceneObjects {
                scene: self,
                owner: object,
                mode,
                chain,
            };
            let context = ModifierContext::with_objects(mode, &resolver);
            let plan = cache.plan(mode, &keys);
            let start = plan
                .start
                .as_ref()
                .map(|(done, evaluation)| (*done, &**evaluation));
            let (result, kept) = evaluate_stack_from(base, modifiers, &context, start, plan.keep);
            cache.record(mode, keys.clone(), plan, kept);
            chain.borrow_mut().pop();
            result
        });
        Some(Evaluated::Stack(evaluation))
    }

    /// Hashes of everything `object`'s evaluation in `mode` depends on: for
    /// the base mesh alone, then with each active modifier added. The last one
    /// stands for the whole stack.
    fn evaluation_keys(
        &self,
        object: u64,
        mode: EvalMode,
        chain: &mut Vec<u64>,
    ) -> Option<Vec<u64>> {
        let base = self.object_shared_mesh(object)?;
        let modifiers = self.object_modifiers(object).unwrap_or_default();
        let mut hasher = FxHasher::default();
        hasher.write_u64(base.fingerprint());
        hasher.write_u32(mode as u32);
        // Set Material nodes resolve materials to this object's slots.
        for &material in self.material_slots(object) {
            hasher.write_u64(material);
        }
        let mut keys = vec![hasher.finish()];
        chain.push(object);
        for (index, modifier) in modifiers.iter().enumerate() {
            if !modifier.is_active(mode) {
                continue;
            }
            // Issues name the row they belong to.
            hasher.write_usize(index);
            hasher.write_u64(modifiers_fingerprint(std::slice::from_ref(modifier)));
            for referenced in modifier.referenced_objects() {
                hasher.write_u64(referenced);
                match self.relative_transform(object, referenced) {
                    Some(matrix) => {
                        for value in matrix.to_cols_array() {
                            hasher.write_u32(value.to_bits());
                        }
                    }
                    None => hasher.write_u64(u64::MAX),
                }
            }
            for referenced in modifier.referenced_meshes() {
                if chain.contains(&referenced) || chain.len() >= MAX_REFERENCE_DEPTH {
                    hasher.write_u64(u64::MAX - 1);
                    continue;
                }
                let key = self
                    .evaluation_keys(referenced, mode, chain)
                    .and_then(|keys| keys.last().copied());
                hasher.write_u64(key.unwrap_or(u64::MAX - 2));
            }
            keys.push(hasher.finish());
        }
        chain.pop();
        Some(keys)
    }
}

/// `name`, or `name.001`, `name.002`, ... so it differs from every other
/// modifier in the stack (ignoring the one at `skip`).
fn unique_modifier_name(name: &str, modifiers: &[Modifier], skip: Option<usize>) -> String {
    let taken = |candidate: &str| {
        modifiers
            .iter()
            .enumerate()
            .any(|(index, modifier)| Some(index) != skip && modifier.name == candidate)
    };
    if !taken(name) {
        return name.to_owned();
    }
    let stem = match name.rsplit_once('.') {
        Some((stem, suffix)) if suffix.len() == 3 && suffix.bytes().all(|b| b.is_ascii_digit()) => {
            stem
        }
        _ => name,
    };
    for number in 1..1000 {
        let suffix = format!(".{number:03}");
        let mut candidate = stem.to_owned();
        while candidate.len() + suffix.len() > MAX_MODIFIER_NAME {
            candidate.pop();
        }
        candidate.push_str(&suffix);
        if !taken(&candidate) {
            return candidate;
        }
    }
    name.to_owned()
}
