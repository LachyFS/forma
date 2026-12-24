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
//! base mesh contents, the modifier list, the evaluation mode and any
//! referenced objects), so a stale node is never returned, only kept until
//! the next prune.
use super::StackEvaluation;
use std::{
    fmt,
    sync::{Arc, OnceLock},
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
        *self = Self::from_entries(recent);
    }

    fn from_entries(entries: Vec<(u64, Arc<StackEvaluation>)>) -> Self {
        let mut head = OnceLock::new();
        for (key, value) in entries.into_iter().rev() {
            let next = std::mem::take(&mut head);
            let _ = head.set(Box::new(CacheNode { key, value, next }));
        }
        Self { head }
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
        Self::from_entries(
            self.nodes()
                .last()
                .map(|node| (node.key, Arc::clone(&node.value)))
                .into_iter()
                .collect(),
        )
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
    fn long_chains_drop_without_recursion() {
        let cache = ModifierCache::default();
        for key in 0..5_000 {
            cache.get_or_insert_with(key, StackEvaluation::default);
        }
        drop(cache);
    }
}
