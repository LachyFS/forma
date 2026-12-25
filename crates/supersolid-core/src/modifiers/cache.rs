//! A per-object cache of evaluated modifier stacks.
//!
//! Evaluation happens behind `&Scene` (render, picking and export borrow the
//! scene immutably), yet must hand out `&Mesh` references that live as long
//! as that borrow. The cache is therefore an append-only chain of
//! [`OnceLock`] nodes: shared access can only add nodes, never move or drop
//! them, so references stay valid without any `unsafe`. Stale nodes are
//! dropped only through `&mut` access ([`ModifierCache::prune`] and
//! [`ModifierCache::clear`]), which the scene does whenever an object or its
//! mesh is mutably borrowed.
//!
//! Each node is keyed by a hash of everything the result depends on (the
//! base mesh contents, the active modifiers, the evaluation mode and any
//! referenced objects), so a stale node is never returned, only kept until
//! the next prune.
//!
//! The mesh entering the modifier that was edited last is kept as well, so
//! scrubbing its settings does not rerun the ones before it. The base mesh
//! keeps its own hash ([`crate::SharedMesh::fingerprint`]).
use super::{EvalMode, StackEvaluation};
use std::{
    fmt,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

/// Most nodes kept by [`ModifierCache::prune`]: one per evaluation mode.
const KEEP_AFTER_PRUNE: usize = 2;

struct CacheNode {
    key: u64,
    value: Arc<StackEvaluation>,
    next: OnceLock<Box<CacheNode>>,
}

/// Evaluated modifier results of one object. Cloning keeps only the most
/// recent result (shared, not copied); comparing two caches always succeeds
/// because a cache never changes what an object means.
#[derive(Default)]
pub struct ModifierCache {
    head: OnceLock<Box<CacheNode>>,
    /// What the latest evaluation left behind, per [`EvalMode`].
    progress: Mutex<[Progress; 2]>,
}

/// Where the latest evaluation of a stack can be picked up again.
#[derive(Clone, Default)]
struct Progress {
    /// The key of the base mesh, then of the result of each active modifier.
    keys: Vec<u64>,
    /// The result entering the modifier edited last, under its key.
    stage: Option<(u64, Arc<StackEvaluation>)>,
}

/// How to evaluate a stack without repeating what is known.
#[derive(Default)]
pub(crate) struct Plan {
    /// A known result, and how many active modifiers it covers.
    pub start: Option<(usize, Arc<StackEvaluation>)>,
    /// How many active modifiers come before the edited one: their result is
    /// worth keeping.
    pub keep: Option<usize>,
}

impl ModifierCache {
    /// The cached evaluation for `key`, computing and appending it with
    /// `evaluate` on a miss. Concurrent misses may both compute; one result
    /// is kept.
    pub(crate) fn get_or_insert_with(
        &self,
        key: u64,
        evaluate: impl FnOnce() -> StackEvaluation,
    ) -> &StackEvaluation {
        let mut slot = &self.head;
        while let Some(node) = slot.get() {
            if node.key == key {
                return &node.value;
            }
            slot = &node.next;
        }
        let mut pending = Some(Box::new(CacheNode {
            key,
            value: Arc::new(evaluate()),
            next: OnceLock::new(),
        }));
        loop {
            let node = slot.get_or_init(|| match pending.take() {
                Some(node) => node,
                // Unreachable: the closure runs at most once per slot and we
                // return as soon as our node is in place.
                None => Box::new(CacheNode {
                    key: !key,
                    value: Arc::new(StackEvaluation::default()),
                    next: OnceLock::new(),
                }),
            });
            if node.key == key {
                return &node.value;
            }
            slot = &node.next;
        }
    }

    /// How to evaluate the stack with these `keys` (see [`Progress::keys`]),
    /// given what the previous evaluation in `mode` left.
    pub(crate) fn plan(&self, mode: EvalMode, keys: &[u64]) -> Plan {
        let progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        let progress = &progress[mode as usize];
        // The first key covers no modifier.
        let same = keys
            .iter()
            .zip(&progress.keys)
            .take_while(|(a, b)| a == b)
            .count()
            .saturating_sub(1);
        let keep = (same > 0 && same + 1 < keys.len()).then_some(same);
        let start = (1..keys.len() - 1).rev().find_map(|done| {
            let key = keys[done];
            let stage = progress.stage.as_ref().filter(|(known, _)| *known == key);
            let known = stage.map(|(_, stage)| stage).or_else(|| {
                // An earlier, shorter stack may have ended right here.
                self.nodes()
                    .find(|node| node.key == key)
                    .map(|node| &node.value)
            })?;
            Some((done, Arc::clone(known)))
        });
        Plan { start, keep }
    }

    /// Remember an evaluation for the next [`ModifierCache::plan`]: `stage` is
    /// the result of as many modifiers as the plan said to keep.
    pub(crate) fn record(
        &self,
        mode: EvalMode,
        keys: Vec<u64>,
        plan: Plan,
        kept: Option<StackEvaluation>,
    ) {
        let stage = plan.keep.and_then(|count| {
            let stage = match kept {
                Some(kept) => Arc::new(kept),
                None => plan.start.filter(|(done, _)| *done == count)?.1,
            };
            Some((keys[count], stage))
        });
        let mut progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        progress[mode as usize] = Progress { keys, stage };
    }

    /// Number of cached evaluations.
    pub fn len(&self) -> usize {
        self.nodes().count()
    }

    pub fn is_empty(&self) -> bool {
        self.head.get().is_none()
    }

    /// Drop every cached evaluation.
    pub fn clear(&mut self) {
        // Unlink iteratively so a long chain cannot overflow the stack.
        let mut next = self.head.take();
        while let Some(mut node) = next {
            next = node.next.take();
        }
        self.progress = Mutex::default();
    }

    /// Keep only the most recent evaluations.
    pub fn prune(&mut self) {
        let count = self.len();
        if count <= KEEP_AFTER_PRUNE {
            return;
        }
        let recent: Vec<(u64, Arc<StackEvaluation>)> = self
            .nodes()
            .skip(count - KEEP_AFTER_PRUNE)
            .map(|node| (node.key, Arc::clone(&node.value)))
            .collect();
        let progress = std::mem::take(&mut self.progress);
        *self = Self::from_entries(recent);
        self.progress = progress;
    }

    fn from_entries(entries: Vec<(u64, Arc<StackEvaluation>)>) -> Self {
        let mut head = OnceLock::new();
        for (key, value) in entries.into_iter().rev() {
            let next = std::mem::take(&mut head);
            let _ = head.set(Box::new(CacheNode { key, value, next }));
        }
        Self {
            head,
            progress: Mutex::default(),
        }
    }

    fn nodes(&self) -> impl Iterator<Item = &CacheNode> {
        std::iter::successors(self.head.get().map(|node| &**node), |node| {
            node.next.get().map(|next| &**next)
        })
    }
}

impl Drop for ModifierCache {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Clone for ModifierCache {
    fn clone(&self) -> Self {
        let mut clone = Self::from_entries(
            self.nodes()
                .last()
                .map(|node| (node.key, Arc::clone(&node.value)))
                .into_iter()
                .collect(),
        );
        let progress = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        clone.progress = Mutex::new(progress.clone());
        clone
    }
}

impl PartialEq for ModifierCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl fmt::Debug for ModifierCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "ModifierCache({} entries)", self.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Mesh, Primitive};

    fn evaluation(primitive: Primitive) -> StackEvaluation {
        StackEvaluation {
            mesh: Mesh::primitive(primitive).into(),
            issues: Vec::new(),
        }
    }

    #[test]
    fn caches_by_key_and_prunes_to_recent_entries() {
        let mut cache = ModifierCache::default();
        let first = cache.get_or_insert_with(1, || evaluation(Primitive::Cube)) as *const _;
        let again = cache.get_or_insert_with(1, || panic!("must hit")) as *const _;
        assert_eq!(first, again);
        for key in 2..10 {
            cache.get_or_insert_with(key, || evaluation(Primitive::Plane));
        }
        assert_eq!(cache.len(), 9);
        let clone = cache.clone();
        assert_eq!(clone.len(), 1);
        assert_eq!(clone.nodes().next().unwrap().key, 9);
        cache.prune();
        assert_eq!(cache.len(), KEEP_AFTER_PRUNE);
        assert_eq!(cache.nodes().map(|n| n.key).collect::<Vec<_>>(), vec![8, 9]);
        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn edits_go_on_from_the_modifier_they_change() {
        let mode = EvalMode::Viewport;
        let cache = ModifierCache::default();
        // Keys: the base mesh, then each of three modifiers. The mesh of a
        // kept stage tells which one it is.
        let run = |cache: &ModifierCache, keys: [u64; 4], kept: Option<Primitive>| {
            let plan = cache.plan(mode, &keys);
            let start = plan.start.as_ref().map(|(done, _)| *done);
            let known = plan.start.as_ref().map(|(_, stage)| stage.mesh.clone());
            let keep = plan.keep;
            cache.record(mode, keys.to_vec(), plan, kept.map(evaluation));
            (start, keep, known)
        };
        // Nothing is known at first.
        assert_eq!(run(&cache, [1, 2, 3, 4], None), (None, None, None));
        // The last modifier changed: everything runs once more, and what
        // enters it is kept.
        let first = run(&cache, [1, 2, 3, 5], Some(Primitive::Plane));
        assert_eq!(first, (None, Some(2), None));
        // From then on only the last one runs.
        for key in 6..9 {
            let (start, keep, known) = run(&cache, [1, 2, 3, key], None);
            assert_eq!((start, keep), (Some(2), Some(2)));
            assert_eq!(known, Some(Mesh::primitive(Primitive::Plane).into()));
        }
        // It survives pruning and cloning, but not a different base mesh.
        let mut copy = cache.clone();
        copy.prune();
        assert_eq!(copy.plan(mode, &[1, 2, 3, 9]).start.unwrap().0, 2);
        assert!(copy.plan(mode, &[70, 20, 30, 90]).start.is_none());
        assert!(copy.plan(EvalMode::Render, &[1, 2, 3, 9]).start.is_none());
        // A change before it starts over from the base mesh.
        let earlier = run(&cache, [1, 10, 11, 12], None);
        assert_eq!(earlier, (None, None, None));
        // A modifier added at the end goes on from the finished stack.
        cache.get_or_insert_with(12, || evaluation(Primitive::Cube));
        let plan = cache.plan(mode, &[1, 10, 11, 12, 13]);
        let (done, stage) = plan.start.unwrap();
        assert_eq!((done, plan.keep), (3, Some(3)));
        assert_eq!(stage.mesh, Mesh::primitive(Primitive::Cube));
    }

    #[test]
    fn long_chains_drop_without_recursion() {
        let cache = ModifierCache::default();
        for key in 0..5_000 {
            cache.get_or_insert_with(key, StackEvaluation::default);
        }
        drop(cache);
    }
}
