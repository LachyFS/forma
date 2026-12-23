//! Compressed 8-wide BVH for the WGSL traversal in `traverse_wide.wgsl`.
//!
//! The layout follows Ylitie, Karras and Laine, "Efficient Incoherent Ray
//! Traversal on GPUs Through Compressed Wide BVHs" (HPG 2017), as tinybvh
//! encodes it: an 80-byte node holds eight child boxes quantized to 8 bits
//! per plane against the node's origin and power-of-two scale, so one fetch
//! tests eight boxes. Leaf children hold up to three triangles; a node's
//! triangles and its interior children are each stored contiguously, so the
//! node addresses them with two base indices and per-child byte offsets.
//!
//! Triangles are stored after the nodes as three vec4 each: the first vertex
//! with the object ID in w, and the two edges from it with the degeneracy
//! threshold of `triangle_hit` in the first edge's w. The renderer reorders
//! its shading triangles to the same order, so a hit's index addresses both.
//!
//! The binary tree under it is a binned SAH build with SAH leaf termination;
//! the collapse to eight children repeatedly opens the largest-area child.
use glam::Vec3;

use crate::bvh::Triangle;

/// Words (vec4<u32>) per node and per triangle.
pub(crate) const NODE_WORDS: usize = 5;
pub(crate) const TRIANGLE_WORDS: usize = 3;
/// Largest leaf of the binary build; a CWBVH leaf child holds at most 3.
const MAX_LEAF: usize = 3;
/// SAH bins per axis.
const BINS: usize = 32;
/// SAH costs of a node visit and a triangle test, relative to each other.
const NODE_COST: f32 = 1.0;
const TRIANGLE_COST: f32 = 1.0;
/// Below this binary depth splits are SAH-guided; deeper ones split at the
/// object median, so the depth (and the traversal stack) stays bounded.
const SAH_DEPTH: u32 = 40;

pub(crate) struct WideBvh {
    /// Nodes (`NODE_WORDS` each, root first) and then triangles
    /// (`TRIANGLE_WORDS` each).
    pub words: Vec<[u32; 4]>,
    pub node_count: u32,
    /// Stored triangle `i` is input triangle `order[i]`.
    pub order: Vec<u32>,
    /// Levels of the wide tree, which bounds the traversal stack.
    #[cfg_attr(not(test), allow(dead_code))]
    pub depth: u32,
}

#[derive(Clone, Copy)]
struct Bounds {
    min: Vec3,
    max: Vec3,
}

impl Bounds {
    const EMPTY: Self = Self {
        min: Vec3::splat(f32::INFINITY),
        max: Vec3::splat(f32::NEG_INFINITY),
    };
    fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
    fn grow(self, p: Vec3) -> Self {
        Self {
            min: self.min.min(p),
            max: self.max.max(p),
        }
    }
    fn area(self) -> f32 {
        let d = (self.max - self.min).max(Vec3::ZERO);
        2.0 * (d.x * d.y + d.y * d.z + d.z * d.x)
    }
    fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }
}

#[derive(Clone, Copy)]
struct Item {
    bounds: Bounds,
    center: Vec3,
    index: u32,
}

/// Binary tree node: a leaf of `items[first..first + count]` when `count`
/// is positive, otherwise an interior node over `left` and `right`.
#[derive(Clone, Copy)]
struct BinaryNode {
    bounds: Bounds,
    first: u32,
    count: u32,
    left: u32,
    right: u32,
}

impl BinaryNode {
    fn is_leaf(&self) -> bool {
        self.count > 0
    }
}

/// Bounds a hit can never fall outside of: a few ulps beyond the vertices,
/// and at least the binary BVH's absolute 1e-5, so rounding in the slab test
/// never culls a triangle `triangle_hit` would report.
fn padded(min: Vec3, max: Vec3) -> Bounds {
    let magnitude = min.abs().max(max.abs()).max_element();
    let pad = Vec3::splat(1e-5 + magnitude * 4.0 * f32::EPSILON);
    Bounds {
        min: min - pad,
        max: max + pad,
    }
}

pub(crate) fn build(triangles: &[Triangle]) -> WideBvh {
    let mut items: Vec<Item> = triangles
        .iter()
        .enumerate()
        .map(|(index, t)| {
            let [a, b, c] = [t.v0, t.v1, t.v2].map(|v| Vec3::from_slice(&v));
            let bounds = padded(a.min(b).min(c), a.max(b).max(c));
            Item {
                bounds,
                center: bounds.center(),
                index: index as u32,
            }
        })
        .collect();
    if items.is_empty() {
        return WideBvh {
            words: Vec::new(),
            node_count: 0,
            order: Vec::new(),
            depth: 0,
        };
    }
    let nodes = build_binary(&mut items);
    encode(&nodes, &items, triangles)
}

/// Binned SAH build over `items`, which it partitions in place so every
/// leaf addresses a contiguous range.
fn build_binary(items: &mut [Item]) -> Vec<BinaryNode> {
    let mut nodes = Vec::with_capacity(items.len() / 2 + 1);
    let bounds = items
        .iter()
        .fold(Bounds::EMPTY, |b, item| b.union(item.bounds));
    nodes.push(BinaryNode {
        bounds,
        first: 0,
        count: items.len() as u32,
        left: 0,
        right: 0,
    });
    // (node, depth)
    let mut work = vec![(0usize, 0u32)];
    while let Some((id, depth)) = work.pop() {
        let node = nodes[id];
        let range = node.first as usize..(node.first + node.count) as usize;
        let Some(middle) = split(&mut items[range.clone()], node.bounds, depth) else {
            continue;
        };
        let (left_items, right_items) = items[range].split_at(middle);
        let child = |part: &[Item], first: u32| BinaryNode {
            bounds: part.iter().fold(Bounds::EMPTY, |b, i| b.union(i.bounds)),
            first,
            count: part.len() as u32,
            left: 0,
            right: 0,
        };
        let left = child(left_items, node.first);
        let right = child(right_items, node.first + middle as u32);
        let left_id = nodes.len();
        nodes.push(left);
        nodes.push(right);
        nodes[id] = BinaryNode {
            count: 0,
            left: left_id as u32,
            right: left_id as u32 + 1,
            ..node
        };
        work.push((left_id, depth + 1));
        work.push((left_id + 1, depth + 1));
    }
    nodes
}

/// Partition `items` for a split and return the size of the left part, or
/// `None` to keep them as one leaf.
fn split(items: &mut [Item], bounds: Bounds, depth: u32) -> Option<usize> {
    let n = items.len();
    if n <= 1 {
        return None;
    }
    let centroids = items
        .iter()
        .fold(Bounds::EMPTY, |b, item| b.grow(item.center));
    let extent = centroids.max - centroids.min;
    if depth >= SAH_DEPTH || extent.max_element() <= 0.0 {
        if n <= MAX_LEAF {
            return None;
        }
        let axis = extent.max_position();
        let middle = n / 2;
        items.select_nth_unstable_by(middle, |a, b| a.center[axis].total_cmp(&b.center[axis]));
        return Some(middle);
    }
    // Best split over the binned planes of all three axes.
    let mut best = (f32::INFINITY, 0usize, 0usize);
    for axis in 0..3 {
        if extent[axis] <= 0.0 {
            continue;
        }
        let scale = BINS as f32 / extent[axis];
        let mut bins = [(Bounds::EMPTY, 0usize); BINS];
        for item in items.iter() {
            let bin = (((item.center[axis] - centroids.min[axis]) * scale) as usize).min(BINS - 1);
            bins[bin].0 = bins[bin].0.union(item.bounds);
            bins[bin].1 += 1;
        }
        let mut right_area = [0.0f32; BINS];
        let mut right_count = [0usize; BINS];
        let mut right = (Bounds::EMPTY, 0usize);
        for plane in (1..BINS).rev() {
            right.0 = right.0.union(bins[plane].0);
            right.1 += bins[plane].1;
            right_area[plane] = right.0.area();
            right_count[plane] = right.1;
        }
        let mut left = (Bounds::EMPTY, 0usize);
        for plane in 1..BINS {
            left.0 = left.0.union(bins[plane - 1].0);
            left.1 += bins[plane - 1].1;
            if left.1 == 0 || right_count[plane] == 0 {
                continue;
            }
            let cost =
                left.0.area() * left.1 as f32 + right_area[plane] * right_count[plane] as f32;
            if cost < best.0 {
                best = (cost, axis, plane);
            }
        }
    }
    let area = bounds.area().max(f32::MIN_POSITIVE);
    let split_cost = NODE_COST + TRIANGLE_COST * best.0 / area;
    let leaf_cost = TRIANGLE_COST * n as f32;
    if n <= MAX_LEAF && (split_cost >= leaf_cost || split_cost.is_nan()) {
        return None;
    }
    if !best.0.is_finite() {
        // Every centroid in one bin of every axis: split at the median.
        let axis = extent.max_position();
        let middle = n / 2;
        items.select_nth_unstable_by(middle, |a, b| a.center[axis].total_cmp(&b.center[axis]));
        return Some(middle);
    }
    let (_, axis, plane) = best;
    let scale = BINS as f32 / extent[axis];
    let mut left = 0;
    for i in 0..n {
        let bin = (((items[i].center[axis] - centroids.min[axis]) * scale) as usize).min(BINS - 1);
        if bin < plane {
            items.swap(left, i);
            left += 1;
        }
    }
    (left > 0 && left < n).then_some(left).or(Some(n / 2))
}

/// Children of a wide node: binary node IDs, opened largest-area first
/// until there are eight or only leaves remain.
fn wide_children(nodes: &[BinaryNode], id: u32) -> Vec<u32> {
    let node = nodes[id as usize];
    let mut children = vec![node.left, node.right];
    while children.len() < 8 {
        let Some((position, _)) = children
            .iter()
            .enumerate()
            .filter(|(_, c)| !nodes[**c as usize].is_leaf())
            .map(|(i, &c)| (i, nodes[c as usize].bounds.area()))
            .max_by(|a, b| a.1.total_cmp(&b.1))
        else {
            break;
        };
        let opened = nodes[children[position] as usize];
        children[position] = opened.left;
        children.push(opened.right);
    }
    children
}

fn pack_bytes(bytes: &[u8; 8]) -> [u32; 2] {
    [
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
    ]
}

/// Power-of-two exponent so 255 steps span `extent`.
fn exponent(extent: f32) -> i32 {
    if extent <= 0.0 || !extent.is_finite() {
        return -100;
    }
    let mut e = (f64::from(extent) / 255.0).log2().ceil() as i32;
    while f64::from(extent) / 2f64.powi(e) > 255.0 {
        e += 1;
    }
    e.clamp(-100, 100)
}

fn encode(nodes: &[BinaryNode], items: &[Item], triangles: &[Triangle]) -> WideBvh {
    let root = nodes[0];
    let mut node_words: Vec<[u32; 4]> = Vec::new();
    let mut order: Vec<u32> = Vec::with_capacity(items.len());
    let mut depth = 1;
    // A single leaf root becomes a node with one leaf child.
    let root_children = if root.is_leaf() {
        vec![0]
    } else {
        wide_children(nodes, 0)
    };
    node_words.resize(NODE_WORDS, [0; 4]);
    // (wide node index, its children as binary IDs, level)
    let mut pending = vec![(0usize, root_children, 1u32)];
    while let Some((wide, children, level)) = pending.pop() {
        depth = depth.max(level);
        let parent = children
            .iter()
            .fold(Bounds::EMPTY, |b, &c| b.union(nodes[c as usize].bounds));
        let slots = assign_slots(nodes, &children, parent);
        let origin = parent.min;
        let extent = parent.max - parent.min;
        let e = [0, 1, 2].map(|axis| exponent(extent[axis]));
        let mut q = [[0u8; 8]; 6]; // lo x, y, z, hi x, y, z
        let mut meta = [0u8; 8];
        let mut imask = 0u8;
        let mut child_base = 0u32;
        let mut triangle_base = 0u32;
        let mut interior = 0;
        let mut leaf_triangles = 0u32;
        for (slot, child) in slots.iter().enumerate() {
            let Some(child) = *child else {
                continue;
            };
            let node = nodes[child as usize];
            for axis in 0..3 {
                let step = 2f64.powi(e[axis]);
                let lo = ((f64::from(node.bounds.min[axis]) - f64::from(origin[axis])) / step)
                    .floor()
                    .clamp(0.0, 255.0);
                let hi = ((f64::from(node.bounds.max[axis]) - f64::from(origin[axis])) / step)
                    .ceil()
                    .clamp(0.0, 255.0);
                q[axis][slot] = lo as u8;
                q[axis + 3][slot] = hi as u8;
            }
            if node.is_leaf() {
                debug_assert!(node.count as usize <= MAX_LEAF);
                if leaf_triangles == 0 {
                    triangle_base = order.len() as u32;
                }
                let unary = (1u8 << node.count) - 1;
                meta[slot] = (unary << 5) | leaf_triangles as u8;
                leaf_triangles += node.count;
                order.extend(
                    items[node.first as usize..(node.first + node.count) as usize]
                        .iter()
                        .map(|item| item.index),
                );
            } else {
                let index = (node_words.len() / NODE_WORDS) as u32;
                if interior == 0 {
                    child_base = index;
                }
                interior += 1;
                imask |= 1 << slot;
                meta[slot] = (1 << 5) | (24 + slot as u8);
                node_words.resize(node_words.len() + NODE_WORDS, [0; 4]);
                pending.push((index as usize, wide_children(nodes, child), level + 1));
            }
        }
        debug_assert!(leaf_triangles <= 24);
        let exponents = (e[0] as i8 as u8 as u32)
            | (e[1] as i8 as u8 as u32) << 8
            | (e[2] as i8 as u8 as u32) << 16
            | u32::from(imask) << 24;
        let [m0, m1] = pack_bytes(&meta);
        let packed = q.map(|axis| pack_bytes(&axis));
        let base = wide * NODE_WORDS;
        node_words[base] = [
            origin.x.to_bits(),
            origin.y.to_bits(),
            origin.z.to_bits(),
            exponents,
        ];
        node_words[base + 1] = [child_base, triangle_base, m0, m1];
        node_words[base + 2] = [packed[0][0], packed[0][1], packed[1][0], packed[1][1]];
        node_words[base + 3] = [packed[2][0], packed[2][1], packed[3][0], packed[3][1]];
        node_words[base + 4] = [packed[4][0], packed[4][1], packed[5][0], packed[5][1]];
    }
    let node_count = (node_words.len() / NODE_WORDS) as u32;
    let mut words = node_words;
    words.reserve(order.len() * TRIANGLE_WORDS);
    for &index in &order {
        let t = &triangles[index as usize];
        let v0 = Vec3::from_slice(&t.v0);
        let e1 = Vec3::from_slice(&t.v1) - v0;
        let e2 = Vec3::from_slice(&t.v2) - v0;
        // triangle_hit's degeneracy threshold.
        let scale = (e1.dot(e1) * e2.dot(e2)).sqrt();
        let threshold = (scale * 1e-8).max(1e-30);
        words.push([
            v0.x.to_bits(),
            v0.y.to_bits(),
            v0.z.to_bits(),
            t.params[2].to_bits(),
        ]);
        words.push([
            e1.x.to_bits(),
            e1.y.to_bits(),
            e1.z.to_bits(),
            threshold.to_bits(),
        ]);
        words.push([e2.x.to_bits(), e2.y.to_bits(), e2.z.to_bits(), 0]);
    }
    WideBvh {
        words,
        node_count,
        order,
        depth,
    }
}

/// Slot per child so that, for a ray in octant `o`, visiting slots in
/// descending `slot ^ (7 - o)` order is roughly front to back: slot `s`
/// prefers children whose centroid lies along the direction with negative
/// x, y, z where bits 2, 1, 0 of `s` are set. Greedy on the best remaining
/// (slot, child) pair, as tinybvh does.
fn assign_slots(nodes: &[BinaryNode], children: &[u32], parent: Bounds) -> [Option<u32>; 8] {
    let center = parent.center();
    let mut cost = [[f32::INFINITY; 8]; 8];
    for (s, row) in cost.iter_mut().enumerate() {
        let direction = Vec3::new(
            if s & 4 != 0 { -1.0 } else { 1.0 },
            if s & 2 != 0 { -1.0 } else { 1.0 },
            if s & 1 != 0 { -1.0 } else { 1.0 },
        );
        for (i, &child) in children.iter().enumerate() {
            row[i] = (nodes[child as usize].bounds.center() - center).dot(direction);
        }
    }
    let mut slots = [None; 8];
    let mut assigned = [false; 8];
    loop {
        let mut best = (f32::INFINITY, usize::MAX, usize::MAX);
        for (s, row) in cost.iter().enumerate() {
            if slots[s].is_some() {
                continue;
            }
            for (i, &c) in row.iter().enumerate().take(children.len()) {
                if !assigned[i] && c < best.0 {
                    best = (c, s, i);
                }
            }
        }
        if best.1 == usize::MAX {
            break;
        }
        slots[best.1] = Some(children[best.2]);
        assigned[best.2] = true;
    }
    // Children with non-finite costs (empty bounds) take any free slot.
    for (i, &child) in children.iter().enumerate() {
        if !assigned[i]
            && let Some(slot) = slots.iter_mut().find(|slot| slot.is_none())
        {
            *slot = Some(child);
        }
    }
    slots
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle(a: Vec3, b: Vec3, c: Vec3, object: f32) -> Triangle {
        let v = |p: Vec3| [p.x, p.y, p.z, 0.0];
        Triangle {
            v0: v(a),
            v1: v(b),
            v2: v(c),
            params: [0.0, 0.5, object, 7.0],
            ..Default::default()
        }
    }

    fn scatter(count: usize) -> Vec<Triangle> {
        let mut state = 0x9e37_79b9u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as f32 / u32::MAX as f32
        };
        (0..count)
            .map(|i| {
                let p = Vec3::new(next(), next(), next()) * 20.0 - 10.0;
                let size = 0.05 + next() * if i % 50 == 0 { 8.0 } else { 0.5 };
                triangle(
                    p,
                    p + Vec3::new(next(), next(), next()) * size,
                    p + Vec3::new(next(), next(), next()) * size,
                    (i % 7 + 1) as f32,
                )
            })
            .collect()
    }

    fn byte(word: u32, i: usize) -> u32 {
        (word >> (8 * i)) & 0xff
    }

    /// Every stored triangle appears once and lies inside its leaf child's
    /// dequantized box and every ancestor's.
    #[test]
    fn every_triangle_is_stored_once_inside_dequantized_boxes() {
        for count in [1, 2, 3, 4, 7, 25, 1000, 5000] {
            let triangles = scatter(count);
            let bvh = build(&triangles);
            let mut seen = bvh.order.clone();
            seen.sort_unstable();
            assert_eq!(seen, (0..count as u32).collect::<Vec<_>>());
            let mut visited = vec![0u32; count];
            // (node, enclosing box)
            let mut stack = vec![(0u32, None::<(Vec3, Vec3)>)];
            while let Some((node, _)) = stack.pop() {
                let w = &bvh.words[node as usize * NODE_WORDS..][..NODE_WORDS];
                let origin = Vec3::new(
                    f32::from_bits(w[0][0]),
                    f32::from_bits(w[0][1]),
                    f32::from_bits(w[0][2]),
                );
                let e =
                    [0, 1, 2].map(|a| 2f32.powi(((w[0][3] >> (8 * a)) & 0xff) as u8 as i8 as i32));
                let imask = w[0][3] >> 24;
                let meta = |slot: usize| byte(w[1][2 + slot / 4], slot % 4);
                let q = |row: usize, slot: usize| {
                    let (word, lane) = (2 + row / 2, (row % 2) * 2 + slot / 4);
                    byte(w[word][lane], slot % 4) as f32
                };
                let mut interior = 0;
                for slot in 0..8 {
                    let m = meta(slot);
                    if m == 0 {
                        continue;
                    }
                    let lo = Vec3::new(
                        origin.x + q(0, slot) * e[0],
                        origin.y + q(1, slot) * e[1],
                        origin.z + q(2, slot) * e[2],
                    );
                    let hi = Vec3::new(
                        origin.x + q(3, slot) * e[0],
                        origin.y + q(4, slot) * e[1],
                        origin.z + q(5, slot) * e[2],
                    );
                    if imask & (1 << slot) != 0 {
                        assert_eq!(m, (1 << 5) | (24 + slot as u32));
                        stack.push((w[1][0] + interior, Some((lo, hi))));
                        interior += 1;
                    } else {
                        let tris = (m >> 5).count_ones();
                        for k in 0..tris {
                            let stored = (w[1][1] + (m & 31) + k) as usize;
                            visited[stored] += 1;
                            let t = &triangles[bvh.order[stored] as usize];
                            for v in [t.v0, t.v1, t.v2] {
                                let v = Vec3::from_slice(&v);
                                assert!(
                                    v.cmpge(lo).all() && v.cmple(hi).all(),
                                    "{v} outside {lo} {hi}"
                                );
                            }
                        }
                    }
                }
            }
            assert!(visited.iter().all(|&n| n == 1), "{count}: {visited:?}");
            assert!(bvh.depth <= 24, "{}", bvh.depth);
        }
    }

    #[test]
    fn stored_triangles_carry_edges_and_object_ids() {
        let triangles = scatter(64);
        let bvh = build(&triangles);
        let base = bvh.node_count as usize * NODE_WORDS;
        for (stored, &input) in bvh.order.iter().enumerate() {
            let t = &triangles[input as usize];
            let w = &bvh.words[base + stored * TRIANGLE_WORDS..][..TRIANGLE_WORDS];
            assert_eq!(f32::from_bits(w[0][0]), t.v0[0]);
            assert_eq!(f32::from_bits(w[0][3]), t.params[2]);
            assert_eq!(f32::from_bits(w[1][1]), t.v1[1] - t.v0[1]);
            assert_eq!(f32::from_bits(w[2][2]), t.v2[2] - t.v0[2]);
        }
    }
}
