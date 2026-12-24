//! A bounding volume hierarchy over a sculpt mesh's triangles, in the spirit
//! of Blender's PBVH: leaves own a contiguous run of triangles and the
//! vertices first used by those triangles, so a brush visits only the leaves
//! its sphere touches, and a stroke refits only the leaves it moved.
use glam::Vec3;

/// Triangles per leaf. Small leaves cull brush spheres tightly; the tree
/// stays shallow (about 13 levels for a million triangles).
const LEAF_TRIANGLES: usize = 128;
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Node {
    pub min: Vec3,
    pub max: Vec3,
    /// Interior: the children. Leaf: `left` is the first triangle in
    /// `Pbvh::triangles` and `right` the count, with `leaf` set.
    pub left: u32,
    pub right: u32,
    pub leaf: bool,
    /// Leaf: owned vertices in `Pbvh::vertices`.
    pub vertex_start: u32,
    pub vertex_count: u32,
    pub parent: u32,
}

impl Node {
    fn empty_bounds(&mut self) {
        self.min = Vec3::splat(f32::INFINITY);
        self.max = Vec3::splat(f32::NEG_INFINITY);
    }

    /// Whether the box comes within `radius` of `center`.
    #[inline]
    pub fn touches_sphere(&self, center: Vec3, radius: f32) -> bool {
        let nearest = center.clamp(self.min, self.max);
        nearest.distance_squared(center) <= radius * radius
    }

    /// Entry distance of the ray into the box, if it hits within `limit`.
    #[inline]
    fn ray_entry(&self, origin: Vec3, inverse: Vec3, limit: f32) -> Option<f32> {
        let a = (self.min - origin) * inverse;
        let b = (self.max - origin) * inverse;
        // 0 * inf: the ray runs along a face of the box, so that axis does
        // not limit it. Front views look at symmetric meshes this way, down
        // the plane where the boxes meet.
        let along = a.is_nan_mask() | b.is_nan_mask();
        let near = Vec3::select(along, Vec3::NEG_INFINITY, a.min(b));
        let far = Vec3::select(along, Vec3::INFINITY, a.max(b));
        let near = near.max_element().max(0.0);
        (near <= far.min_element().min(limit)).then_some(near)
    }
}

pub(crate) struct Pbvh {
    pub nodes: Vec<Node>,
    /// Triangle indices in leaf order.
    pub triangles: Vec<u32>,
    /// Owned vertex indices in leaf order.
    pub vertices: Vec<u32>,
    /// The leaf node holding each triangle.
    pub triangle_leaf: Vec<u32>,
    /// Scratch marks for refits: the refit number that last touched a node.
    marks: Vec<u32>,
    pass: u32,
    stack: Vec<u32>,
}

impl Pbvh {
    /// Build over `triangles`. `first_triangle[v]` is a triangle using vertex
    /// `v` (or `u32::MAX`): that triangle's leaf owns the vertex.
    pub fn build(positions: &[Vec3], triangles: &[[u32; 3]], first_triangle: &[u32]) -> Self {
        let centers: Vec<Vec3> = triangles
            .iter()
            .map(|t| {
                (positions[t[0] as usize] + positions[t[1] as usize] + positions[t[2] as usize])
                    / 3.0
            })
            .collect();
        let mut order: Vec<u32> = (0..triangles.len() as u32).collect();
        let mut nodes = Vec::with_capacity(2 * triangles.len() / LEAF_TRIANGLES + 1);
        if !order.is_empty() {
            split(&mut nodes, &mut order, 0, &centers, NONE);
        }
        let mut triangle_leaf = vec![NONE; triangles.len()];
        for (index, node) in nodes.iter().enumerate() {
            if node.leaf {
                for &t in &order[node.left as usize..(node.left + node.right) as usize] {
                    triangle_leaf[t as usize] = index as u32;
                }
            }
        }
        // Bucket each vertex into the leaf of its first triangle.
        let mut counts = vec![0u32; nodes.len() + 1];
        for &t in first_triangle {
            if t != NONE {
                counts[triangle_leaf[t as usize] as usize + 1] += 1;
            }
        }
        let mut total = 0;
        for count in &mut counts {
            total += *count;
            *count = total;
        }
        let mut next = counts.clone();
        let mut vertices = vec![0u32; counts[nodes.len()] as usize];
        for (v, &t) in first_triangle.iter().enumerate() {
            if t != NONE {
                let leaf = triangle_leaf[t as usize] as usize;
                vertices[next[leaf] as usize] = v as u32;
                next[leaf] += 1;
            }
        }
        for (index, node) in nodes.iter_mut().enumerate() {
            if node.leaf {
                node.vertex_start = counts[index];
                node.vertex_count = counts[index + 1] - counts[index];
            }
        }
        let mut tree = Self {
            marks: vec![0; nodes.len()],
            nodes,
            triangles: order,
            vertices,
            triangle_leaf,
            pass: 0,
            stack: Vec::new(),
        };
        tree.refit_all(positions, triangles);
        tree
    }

    /// Recompute every box from the current positions.
    pub fn refit_all(&mut self, positions: &[Vec3], triangles: &[[u32; 3]]) {
        // Children always follow their parent, so a reverse sweep sees each
        // child before its parent.
        for index in (0..self.nodes.len()).rev() {
            self.fit_node(index, positions, triangles);
        }
    }

    fn fit_node(&mut self, index: usize, positions: &[Vec3], triangles: &[[u32; 3]]) {
        let node = self.nodes[index];
        let (mut min, mut max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        if node.leaf {
            for &t in &self.triangles[node.left as usize..(node.left + node.right) as usize] {
                for &v in &triangles[t as usize] {
                    let p = positions[v as usize];
                    min = min.min(p);
                    max = max.max(p);
                }
            }
        } else {
            let (a, b) = (
                self.nodes[node.left as usize],
                self.nodes[node.right as usize],
            );
            min = a.min.min(b.min);
            max = a.max.max(b.max);
        }
        let node = &mut self.nodes[index];
        node.min = min;
        node.max = max;
    }

    /// Refit the leaves holding `moved_triangles`, then their ancestors.
    /// Returns the number of leaves refitted.
    pub fn refit(
        &mut self,
        moved_triangles: &[u32],
        positions: &[Vec3],
        triangles: &[[u32; 3]],
    ) -> usize {
        self.pass = self.pass.wrapping_add(1);
        if self.pass == 0 {
            self.marks.fill(0);
            self.pass = 1;
        }
        let mut leaves = std::mem::take(&mut self.stack);
        leaves.clear();
        for &t in moved_triangles {
            let leaf = self.triangle_leaf[t as usize];
            if leaf != NONE && self.marks[leaf as usize] != self.pass {
                self.marks[leaf as usize] = self.pass;
                leaves.push(leaf);
            }
        }
        for &leaf in &leaves {
            self.fit_node(leaf as usize, positions, triangles);
        }
        // Walk up from every refitted leaf; a parent whose box did not change
        // leaves its ancestors as they were.
        for &leaf in &leaves {
            let mut node = self.nodes[leaf as usize].parent;
            while node != NONE {
                let before = (self.nodes[node as usize].min, self.nodes[node as usize].max);
                self.fit_node(node as usize, positions, triangles);
                let after = &self.nodes[node as usize];
                if before == (after.min, after.max) {
                    break;
                }
                node = after.parent;
            }
        }
        let count = leaves.len();
        self.stack = leaves;
        count
    }

    /// Calls `visit` with each leaf whose box comes within `radius` of
    /// `center`.
    pub fn leaves_in_sphere(&self, center: Vec3, radius: f32, mut visit: impl FnMut(&Node)) {
        if self.nodes.is_empty() || radius.is_nan() || radius < 0.0 {
            return;
        }
        let mut stack = [0u32; 64];
        let mut depth = 1;
        while depth > 0 {
            depth -= 1;
            let node = &self.nodes[stack[depth] as usize];
            if !node.touches_sphere(center, radius) {
                continue;
            }
            if node.leaf {
                visit(node);
            } else if depth + 2 <= stack.len() {
                stack[depth] = node.left;
                stack[depth + 1] = node.right;
                depth += 2;
            }
        }
    }

    /// The nearest triangle hit by the ray, as (distance, triangle, u, v)
    /// with barycentric `u`, `v` for corners 1 and 2. `direction` need not
    /// be normalized; distances are in its units.
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        positions: &[Vec3],
        triangles: &[[u32; 3]],
    ) -> Option<(f32, u32, f32, f32)> {
        if self.nodes.is_empty() || !origin.is_finite() || !direction.is_finite() {
            return None;
        }
        let inverse = direction.recip();
        let mut best: Option<(f32, u32, f32, f32)> = None;
        let mut stack = [0u32; 64];
        let mut depth = 1;
        while depth > 0 {
            depth -= 1;
            let node = &self.nodes[stack[depth] as usize];
            let limit = best.map_or(f32::INFINITY, |b| b.0);
            if node.ray_entry(origin, inverse, limit).is_none() {
                continue;
            }
            if node.leaf {
                for &t in &self.triangles[node.left as usize..(node.left + node.right) as usize] {
                    let [a, b, c] = triangles[t as usize].map(|v| positions[v as usize]);
                    if let Some((distance, u, v)) = ray_triangle(origin, direction, a, b, c)
                        && best.is_none_or(|b| distance < b.0)
                    {
                        best = Some((distance, t, u, v));
                    }
                }
            } else if depth + 2 <= stack.len() {
                // Visit the nearer child first so the far one is often culled.
                let (left, right) = (
                    &self.nodes[node.left as usize],
                    &self.nodes[node.right as usize],
                );
                let dl = left.ray_entry(origin, inverse, limit);
                let dr = right.ray_entry(origin, inverse, limit);
                let (first, second) = match (dl, dr) {
                    (Some(a), Some(b)) if b < a => (node.right, node.left),
                    _ => (node.left, node.right),
                };
                stack[depth] = second;
                stack[depth + 1] = first;
                depth += 2;
            }
        }
        best
    }
}

/// Median split on the longest axis of the triangle centres.
fn split(
    nodes: &mut Vec<Node>,
    order: &mut [u32],
    offset: usize,
    centers: &[Vec3],
    parent: u32,
) -> u32 {
    let index = nodes.len() as u32;
    let mut node = Node {
        min: Vec3::ZERO,
        max: Vec3::ZERO,
        left: offset as u32,
        right: order.len() as u32,
        leaf: true,
        vertex_start: 0,
        vertex_count: 0,
        parent,
    };
    node.empty_bounds();
    nodes.push(node);
    if order.len() <= LEAF_TRIANGLES {
        return index;
    }
    let (mut min, mut max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for &t in order.iter() {
        min = min.min(centers[t as usize]);
        max = max.max(centers[t as usize]);
    }
    let extent = max - min;
    let axis = if extent.x >= extent.y && extent.x >= extent.z {
        0
    } else if extent.y >= extent.z {
        1
    } else {
        2
    };
    let middle = order.len() / 2;
    order.select_nth_unstable_by(middle, |a, b| {
        centers[*a as usize][axis].total_cmp(&centers[*b as usize][axis])
    });
    let (low, high) = order.split_at_mut(middle);
    let left = split(nodes, low, offset, centers, index);
    let right = split(nodes, high, offset + middle, centers, index);
    let node = &mut nodes[index as usize];
    node.leaf = false;
    node.left = left;
    node.right = right;
    index
}

/// Möller–Trumbore, two-sided. Returns (distance, u, v).
#[inline]
pub(crate) fn ray_triangle(
    origin: Vec3,
    direction: Vec3,
    a: Vec3,
    b: Vec3,
    c: Vec3,
) -> Option<(f32, f32, f32)> {
    let ab = b - a;
    let ac = c - a;
    let p = direction.cross(ac);
    let determinant = ab.dot(p);
    if determinant.abs() < 1e-20 {
        return None;
    }
    let inverse = 1.0 / determinant;
    let s = origin - a;
    let u = s.dot(p) * inverse;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(ab);
    let v = direction.dot(q) * inverse;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let distance = ac.dot(q) * inverse;
    (distance > 0.0).then_some((distance, u, v))
}
