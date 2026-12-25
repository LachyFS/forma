//! An axis-aligned bounding box tree over triangles, built by median splits
//! on the longest axis of the centroid bounds.
use glam::DVec3;

const LEAF_SIZE: usize = 4;

struct Node {
    min: DVec3,
    max: DVec3,
    /// Leaf: range into `items`. Internal: `count == 0` and children.
    start: u32,
    count: u32,
    left: u32,
    right: u32,
}

pub(crate) struct Bvh {
    nodes: Vec<Node>,
    items: Vec<u32>,
}

impl Bvh {
    /// A tree over `boxes`, identified by the given `ids`.
    pub(crate) fn new(boxes: &[(DVec3, DVec3)], ids: Vec<u32>) -> Self {
        let mut tree = Self {
            nodes: Vec::with_capacity(ids.len() / 2 + 1),
            items: ids,
        };
        if !tree.items.is_empty() {
            let count = tree.items.len();
            tree.build(boxes, 0, count);
        }
        tree
    }

    fn build(&mut self, boxes: &[(DVec3, DVec3)], start: usize, end: usize) -> u32 {
        let index = self.nodes.len() as u32;
        let (mut min, mut max) = (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY));
        let (mut cmin, mut cmax) = (min, max);
        for &item in &self.items[start..end] {
            let (lo, hi) = boxes[item as usize];
            min = min.min(lo);
            max = max.max(hi);
            let centre = (lo + hi) * 0.5;
            cmin = cmin.min(centre);
            cmax = cmax.max(centre);
        }
        self.nodes.push(Node {
            min,
            max,
            start: start as u32,
            count: (end - start) as u32,
            left: 0,
            right: 0,
        });
        if end - start <= LEAF_SIZE {
            return index;
        }
        let extent = cmax - cmin;
        let axis = if extent.x >= extent.y && extent.x >= extent.z {
            0
        } else if extent.y >= extent.z {
            1
        } else {
            2
        };
        let mid = (start + end) / 2;
        self.items[start..end].select_nth_unstable_by(mid - start, |a, b| {
            let ca = boxes[*a as usize].0[axis] + boxes[*a as usize].1[axis];
            let cb = boxes[*b as usize].0[axis] + boxes[*b as usize].1[axis];
            ca.total_cmp(&cb)
        });
        let left = self.build(boxes, start, mid);
        let right = self.build(boxes, mid, end);
        let node = &mut self.nodes[index as usize];
        node.count = 0;
        node.left = left;
        node.right = right;
        index
    }

    /// One value per node: `leaf` of its ids, or `join` of its two children's.
    pub(crate) fn summarize<T>(
        &self,
        leaf: impl Fn(&[u32]) -> T,
        join: impl Fn(&T, &T) -> T,
    ) -> Vec<T> {
        // Children come after their parent, so fill in from the back.
        let mut reversed: Vec<T> = Vec::with_capacity(self.nodes.len());
        for node in self.nodes.iter().rev() {
            let at = |index: u32| &reversed[self.nodes.len() - 1 - index as usize];
            let value = if node.count > 0 {
                leaf(self.leaf_items(node))
            } else {
                join(at(node.left), at(node.right))
            };
            reversed.push(value);
        }
        reversed.reverse();
        reversed
    }

    /// Walk down from the root. `enter` gets a node's index, to look up its
    /// summary, and says whether to go on below it; `leaf` gets the ids of
    /// each leaf entered.
    pub(crate) fn descend(
        &self,
        mut enter: impl FnMut(usize) -> bool,
        mut leaf: impl FnMut(&[u32]),
    ) {
        let mut stack: Vec<u32> = (!self.nodes.is_empty()).then_some(0).into_iter().collect();
        while let Some(index) = stack.pop() {
            if !enter(index as usize) {
                continue;
            }
            let node = &self.nodes[index as usize];
            if node.count > 0 {
                leaf(self.leaf_items(node));
            } else {
                stack.push(node.left);
                stack.push(node.right);
            }
        }
    }

    fn leaf_items(&self, node: &Node) -> &[u32] {
        &self.items[node.start as usize..(node.start + node.count) as usize]
    }

    /// Ids whose boxes overlap the closed box `min..max`.
    pub(crate) fn query_box(&self, min: DVec3, max: DVec3, out: &mut Vec<u32>) {
        out.clear();
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = vec![0u32];
        while let Some(index) = stack.pop() {
            let node = &self.nodes[index as usize];
            if node.min.cmpgt(max).any() || node.max.cmplt(min).any() {
                continue;
            }
            if node.count > 0 {
                out.extend_from_slice(self.leaf_items(node));
            } else {
                stack.push(node.left);
                stack.push(node.right);
            }
        }
    }

    /// Ids whose boxes (padded by `pad`) the segment `a`-`b` may touch.
    pub(crate) fn query_segment(&self, a: DVec3, b: DVec3, pad: f64, out: &mut Vec<u32>) {
        out.clear();
        if self.nodes.is_empty() {
            return;
        }
        let direction = b - a;
        let mut stack = vec![0u32];
        while let Some(index) = stack.pop() {
            let node = &self.nodes[index as usize];
            if !segment_hits_box(a, direction, node.min - pad, node.max + pad) {
                continue;
            }
            if node.count > 0 {
                out.extend_from_slice(self.leaf_items(node));
            } else {
                stack.push(node.left);
                stack.push(node.right);
            }
        }
    }
}

fn segment_hits_box(origin: DVec3, direction: DVec3, min: DVec3, max: DVec3) -> bool {
    let (mut low, mut high) = (0.0f64, 1.0f64);
    for axis in 0..3 {
        let d = direction[axis];
        let o = origin[axis];
        if d.abs() < 1.0e-300 {
            if o < min[axis] || o > max[axis] {
                return false;
            }
            continue;
        }
        let (t1, t2) = ((min[axis] - o) / d, (max[axis] - o) / d);
        low = low.max(t1.min(t2));
        high = high.min(t1.max(t2));
        if low > high {
            return false;
        }
    }
    true
}
