//! Ray queries against the scene's surfaces: visibility tests for overlays and
//! picking under the pointer.
//!
//! Every mesh keeps one triangle tree in its own space ([`MeshTree`], cached
//! by [`crate::SharedMesh`]). A query arranges the objects that use them in a
//! small tree of world boxes, so after an edit only the meshes it changed are
//! indexed again: moving one object of a large scene costs microseconds.
//!
//! Trees decide only which triangles to look at. Hits are computed from the
//! same world-space vertices the scene is drawn with.
use crate::{Mesh, MeshInstance, Ray, Scene, SharedMesh, Vec3};
use glam::{BVec3A, DMat4, DVec3, Mat4, Vec3A};

/// Triangles (or objects) in a leaf.
const LEAF: usize = 8;
/// Subtrees with at least this many triangles build on their own thread.
#[cfg(not(target_family = "wasm"))]
const PARALLEL: usize = 32_768;

/// A box over `count` items from `first` (a leaf), or over the node after it
/// and the node at `first` (`count` is 0).
#[derive(Clone, Copy, Default)]
struct Node {
    low: Vec3,
    high: Vec3,
    first: u32,
    count: u32,
}

/// Something with a box, on its way into a tree.
#[derive(Clone, Copy)]
struct Item {
    low: Vec3,
    high: Vec3,
    index: u32,
}

/// Nodes in a median-split tree over `n` items, and over `n + 1`.
fn node_counts(n: usize) -> (usize, usize) {
    if n < LEAF {
        return (1, 1);
    }
    let (half, more) = node_counts(n / 2);
    let next = if n.is_multiple_of(2) {
        1 + half + more
    } else {
        1 + 2 * more
    };
    let this = match n {
        LEAF => 1,
        _ if n.is_multiple_of(2) => 1 + 2 * half,
        _ => 1 + half + more,
    };
    (this, next)
}

/// Splits `items` at the median of their longest axis, down to leaves. The
/// order of `items` afterwards is the order leaves refer to.
fn build_nodes(items: &mut [Item]) -> Vec<Node> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut nodes = vec![Node::default(); node_counts(items.len()).0];
    build(items, &mut nodes, 0, 0);
    nodes
}

/// Fills `nodes`, which start at `node` in the whole tree, for `items`, which
/// start at `item`.
fn build(items: &mut [Item], nodes: &mut [Node], node: usize, item: usize) {
    let (mut low, mut high) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for one in items.iter() {
        low = low.min(one.low);
        high = high.max(one.high);
    }
    if items.len() <= LEAF {
        nodes[0] = Node {
            low,
            high,
            first: item as u32,
            count: items.len() as u32,
        };
        return;
    }
    let extent = high - low;
    let axis = if extent.x >= extent.y && extent.x >= extent.z {
        0
    } else if extent.y >= extent.z {
        1
    } else {
        2
    };
    let middle = items.len() / 2;
    items.select_nth_unstable_by(middle, |a, b| {
        (a.low[axis] + a.high[axis]).total_cmp(&(b.low[axis] + b.high[axis]))
    });
    let left = node_counts(middle).0;
    nodes[0] = Node {
        low,
        high,
        first: (node + 1 + left) as u32,
        count: 0,
    };
    #[cfg(not(target_family = "wasm"))]
    let parallel = items.len() >= PARALLEL;
    let (a, b) = items.split_at_mut(middle);
    let (a_nodes, b_nodes) = nodes[1..].split_at_mut(left);
    #[cfg(not(target_family = "wasm"))]
    if parallel {
        std::thread::scope(|scope| {
            scope.spawn(|| build(a, a_nodes, node + 1, item));
            build(b, b_nodes, node + 1 + left, item + middle);
        });
        return;
    }
    build(a, a_nodes, node + 1, item);
    build(b, b_nodes, node + 1 + left, item + middle);
}

/// A mesh's triangles in a tree of boxes, in the mesh's own space.
pub struct MeshTree {
    nodes: Vec<Node>,
    /// Vertex indices of each triangle and the polygon it is part of, in
    /// leaf order.
    triangles: Vec<([u32; 3], u32)>,
}

impl MeshTree {
    pub(crate) fn new(mesh: &Mesh) -> Self {
        let source = mesh.triangles_with_faces();
        let mut items: Vec<Item> = source
            .iter()
            .enumerate()
            .filter_map(|(index, (triangle, _))| {
                let [a, b, c] = triangle.map(|i| mesh.positions[i as usize]);
                (a.is_finite() && b.is_finite() && c.is_finite()).then(|| Item {
                    low: a.min(b).min(c),
                    high: a.max(b).max(c),
                    index: index as u32,
                })
            })
            .collect();
        let nodes = build_nodes(&mut items);
        let triangles = items
            .iter()
            .map(|item| {
                let (triangle, face) = source[item.index as usize];
                (triangle, face as u32)
            })
            .collect();
        Self { nodes, triangles }
    }

    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }
}

/// One object of an [`InstanceTree`].
struct Placed {
    object: u64,
    mesh: SharedMesh,
    matrix: Mat4,
    /// World to mesh space, in double precision: origins far from a small
    /// object keep their aim.
    inverse: DMat4,
    /// What to widen mesh-space boxes by, to cover the rounding of world
    /// vertices.
    pad: DVec3,
}

/// A triangle found by a ray.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TreeHit {
    pub object: u64,
    /// Polygon index in the object's evaluated mesh.
    pub face: usize,
    pub distance: f32,
}

/// Objects of a scene arranged for ray queries.
pub struct InstanceTree {
    nodes: Vec<Node>,
    placed: Vec<Placed>,
}

/// A ray in the space of one mesh. Its direction is not normalized, so
/// distances along it are world distances.
struct LocalRay {
    origin: DVec3,
    direction: DVec3,
    pad: DVec3,
}

impl LocalRay {
    fn enters(&self, node: &Node, distance: f64) -> Option<f64> {
        let low = node.low.as_dvec3() - self.pad;
        let high = node.high.as_dvec3() + self.pad;
        let (mut near, mut far) = (0.0_f64, distance);
        for axis in 0..3 {
            let (o, d) = (self.origin[axis], self.direction[axis]);
            if d == 0.0 {
                if o < low[axis] || o > high[axis] {
                    return None;
                }
                continue;
            }
            let a = (low[axis] - o) / d;
            let b = (high[axis] - o) / d;
            near = near.max(a.min(b));
            far = far.min(a.max(b));
        }
        (near <= far).then_some(near)
    }
}

impl InstanceTree {
    /// The visible mesh objects `keep` accepts. Meshes that have no triangle
    /// tree yet get one now.
    pub fn new(scene: &Scene, keep: impl Fn(&MeshInstance<'_>) -> bool) -> Self {
        Self::of(scene, scene.mesh_instances(), keep)
    }

    /// [`InstanceTree::new`] for the meshes before their modifiers, which edit
    /// modes show and [`Scene::pick_cage`] picks.
    pub fn cages(scene: &Scene, keep: impl Fn(&MeshInstance<'_>) -> bool) -> Self {
        let cages = scene
            .objects
            .iter()
            .filter_map(|object| scene.cage_instance(object.id));
        Self::of(scene, cages, keep)
    }

    fn of<'a>(
        scene: &'a Scene,
        instances: impl Iterator<Item = MeshInstance<'a>>,
        keep: impl Fn(&MeshInstance<'_>) -> bool,
    ) -> Self {
        let mut placed = Vec::new();
        let mut items = Vec::new();
        for instance in instances {
            if !scene.is_effectively_visible(instance.id) || !keep(&instance) {
                continue;
            }
            let matrix = instance.world_transform;
            let inverse = matrix.as_dmat4().inverse();
            let Some(root) = instance.shared.tree().nodes.first() else {
                continue;
            };
            if !inverse.is_finite() {
                continue;
            }
            // World vertices are rounded to single precision: this much, at
            // most, from where the mesh-space box says they are.
            let reach = root.low.abs().max(root.high.abs()).as_dvec3();
            let columns = [matrix.x_axis, matrix.y_axis, matrix.z_axis, matrix.w_axis]
                .map(|c| c.truncate().abs().as_dvec3());
            let world = columns[0] * reach.x + columns[1] * reach.y + columns[2] * reach.z;
            let error = (world + columns[3]) * f64::from(f32::EPSILON) * 8.0;
            let rows = [inverse.x_axis, inverse.y_axis, inverse.z_axis].map(|c| c.truncate().abs());
            let pad = rows[0] * error.x + rows[1] * error.y + rows[2] * error.z;
            let (mut low, mut high) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            for corner in 0..8 {
                let pick = |bit: u32, axis: usize| {
                    if corner >> bit & 1 == 0 {
                        root.low[axis]
                    } else {
                        root.high[axis]
                    }
                };
                let point = matrix.transform_point3(Vec3::new(pick(0, 0), pick(1, 1), pick(2, 2)));
                low = low.min(point);
                high = high.max(point);
            }
            if !low.is_finite() || !high.is_finite() {
                continue;
            }
            let error = error.as_vec3();
            items.push(Item {
                low: low - error,
                high: high + error,
                index: placed.len() as u32,
            });
            placed.push(Some(Placed {
                object: instance.id,
                mesh: instance.shared.clone(),
                matrix,
                inverse,
                pad,
            }));
        }
        let nodes = build_nodes(&mut items);
        Self {
            nodes,
            placed: items
                .iter()
                .filter_map(|item| placed[item.index as usize].take())
                .collect(),
        }
    }

    /// Whether any triangle lies on `ray` nearer than `distance`.
    pub fn occludes(&self, ray: Ray, distance: f32) -> bool {
        if distance.is_nan() || distance <= 0. {
            return false;
        }
        let mut occluded = false;
        self.visit(ray, distance, |_, _, t, limit| {
            if t < distance {
                occluded = true;
                *limit = -1.0;
            }
        });
        occluded
    }

    /// The nearest triangle on `ray`.
    pub fn nearest(&self, ray: Ray) -> Option<TreeHit> {
        let mut best: Option<TreeHit> = None;
        self.visit(ray, f32::INFINITY, |object, face, distance, limit| {
            if best.is_none_or(|hit| distance < hit.distance) {
                best = Some(TreeHit {
                    object,
                    face: face as usize,
                    distance,
                });
                *limit = distance;
            }
        });
        best
    }

    /// Calls `found` with the object, polygon and distance of triangles on
    /// `ray`, and the distance to keep looking within, which it may shorten.
    fn visit(&self, ray: Ray, distance: f32, mut found: impl FnMut(u64, u32, f32, &mut f32)) {
        if self.nodes.is_empty() || !ray.origin.is_finite() || !ray.direction.is_finite() {
            return;
        }
        let ray = Ray {
            origin: ray.origin,
            direction: ray.direction.normalize_or_zero(),
        };
        if ray.direction == Vec3::ZERO {
            return;
        }
        let world = QueryRay::new(ray);
        let mut limit = distance;
        // Median splits halve the items at every level: 32 levels hold more
        // items than an index can name.
        let mut stack = [0u32; 40];
        let mut depth = 1;
        while depth > 0 {
            depth -= 1;
            let index = stack[depth];
            let node = &self.nodes[index as usize];
            if !world.intersects(node.low, node.high, limit) {
                continue;
            }
            if node.count == 0 {
                stack[depth] = node.first;
                stack[depth + 1] = index + 1;
                depth += 2;
                continue;
            }
            for placed in &self.placed[node.first as usize..(node.first + node.count) as usize] {
                placed.visit(&ray, &mut limit, &mut found);
                if limit < 0.0 {
                    return;
                }
            }
        }
    }
}

impl Placed {
    fn visit(&self, ray: &Ray, limit: &mut f32, found: &mut impl FnMut(u64, u32, f32, &mut f32)) {
        let tree = self.mesh.tree();
        let local = LocalRay {
            origin: self.inverse.transform_point3(ray.origin.as_dvec3()),
            direction: self.inverse.transform_vector3(ray.direction.as_dvec3()),
            pad: self.pad,
        };
        // The nearer child is visited first, so a near hit prunes the rest.
        let mut stack = [(0u32, 0.0_f64); 40];
        let mut depth = 0;
        if let Some(near) = local.enters(&tree.nodes[0], f64::from(*limit)) {
            stack[0] = (0, near);
            depth = 1;
        }
        while depth > 0 {
            depth -= 1;
            let (index, near) = stack[depth];
            if near > f64::from(*limit) {
                continue;
            }
            let node = &tree.nodes[index as usize];
            if node.count == 0 {
                let children = [index + 1, node.first];
                let [a, b] = children
                    .map(|child| local.enters(&tree.nodes[child as usize], f64::from(*limit)));
                let mut push = |child: u32, near: Option<f64>| {
                    if let Some(near) = near {
                        stack[depth] = (child, near);
                        depth += 1;
                    }
                };
                if a.unwrap_or(f64::INFINITY) <= b.unwrap_or(f64::INFINITY) {
                    push(children[1], b);
                    push(children[0], a);
                } else {
                    push(children[0], a);
                    push(children[1], b);
                }
                continue;
            }
            for (triangle, face) in
                &tree.triangles[node.first as usize..(node.first + node.count) as usize]
            {
                let [a, b, c] = triangle.map(|i| {
                    self.matrix
                        .transform_point3(self.mesh.positions[i as usize])
                });
                if let Some(t) =
                    crate::scene::intersect_triangle(ray.origin, ray.direction, a, b, c)
                {
                    found(self.object, *face, t, limit);
                    if *limit < 0.0 {
                        return;
                    }
                }
            }
        }
    }
}

struct QueryRay {
    origin: Vec3A,
    direction: Vec3A,
    parallel: BVec3A,
}
impl QueryRay {
    fn new(ray: Ray) -> Self {
        let direction = Vec3A::from(ray.direction);
        Self {
            origin: Vec3A::from(ray.origin),
            direction,
            parallel: direction.abs().cmplt(Vec3A::splat(1e-12)),
        }
    }

    #[inline]
    fn intersects(&self, low: Vec3, high: Vec3, distance: f32) -> bool {
        let low = Vec3A::from(low);
        let high = Vec3A::from(high);
        if ((self.origin.cmplt(low) | self.origin.cmpgt(high)) & self.parallel).any() {
            return false;
        }
        // Keep division rather than reciprocal multiplication: rounding a
        // grazing interval inward can incorrectly reject an occluding surface.
        // SIMD performs the same divisions together. Parallel axes are masked
        // out explicitly, including the 0/0 produced on a slab boundary.
        let a = (low - self.origin) / self.direction;
        let b = (high - self.origin) / self.direction;
        let near = Vec3A::select(self.parallel, Vec3A::splat(f32::NEG_INFINITY), a.min(b))
            .max_element()
            .max(0.);
        let far = Vec3A::select(self.parallel, Vec3A::splat(f32::INFINITY), a.max(b))
            .min_element()
            .min(distance);
        near <= far
    }
}

/// The scene's visible surfaces, for batches of visibility tests. Reuse it
/// while scene geometry and visibility are unchanged; building one again
/// costs little unless meshes changed.
pub struct SurfaceQuery {
    surfaces: InstanceTree,
}

impl SurfaceQuery {
    pub fn new(scene: &Scene) -> Self {
        Self {
            surfaces: InstanceTree::new(scene, |_| true),
        }
    }

    /// Whether a surface crosses `ray` nearer than `distance`.
    pub fn occludes(&self, ray: Ray, distance: f32) -> bool {
        self.surfaces.occludes(ray, distance)
    }

    /// The nearest surface on `ray`, as [`Scene::pick_surface`] finds it.
    pub fn nearest(&self, ray: Ray) -> Option<TreeHit> {
        self.surfaces.nearest(ray)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Keep the pre-SIMD slab test as an independent numerical reference. In
    // particular, reciprocal multiplication is not interchangeable with division
    // for rays grazing tiny boxes at large distances.
    fn scalar_intersects(ray: Ray, low: Vec3, high: Vec3, distance: f32) -> bool {
        let mut near: f32 = 0.;
        let mut far = distance;
        for axis in 0..3 {
            if ray.direction[axis].abs() < 1e-12 {
                if ray.origin[axis] < low[axis] || ray.origin[axis] > high[axis] {
                    return false;
                }
            } else {
                let a = (low[axis] - ray.origin[axis]) / ray.direction[axis];
                let b = (high[axis] - ray.origin[axis]) / ray.direction[axis];
                near = near.max(a.min(b));
                far = far.min(a.max(b));
                if near > far {
                    return false;
                }
            }
        }
        true
    }

    #[test]
    fn vector_slabs_match_scalar_at_parallel_cutoff_boundaries_and_overflow() {
        let cutoff = 1.0e-12_f32;
        for component in [
            0.,
            -0.,
            cutoff.next_down(),
            cutoff,
            cutoff.next_up(),
            -cutoff.next_down(),
            -cutoff,
            -cutoff.next_up(),
        ] {
            for origin in [
                Vec3::ZERO,
                Vec3::ONE,
                -Vec3::ONE,
                Vec3::splat(1.0e30),
                Vec3::splat(-1.0e30),
                Vec3::splat(f32::MAX),
                Vec3::splat(-f32::MAX),
            ] {
                for (low, high) in [
                    (-Vec3::ONE, Vec3::ONE),
                    (-Vec3::splat(1e-30), Vec3::splat(1e-30)),
                    (-Vec3::splat(f32::MAX), Vec3::splat(f32::MAX)),
                    (origin, origin),
                ] {
                    for direction in [
                        Vec3::new(component, 0., 1.),
                        Vec3::new(0., -1., component),
                        Vec3::new(-1., component, 0.),
                    ] {
                        let ray = Ray { origin, direction };
                        for distance in [1e-30, 1., 1e30, f32::MAX, f32::INFINITY, f32::NAN] {
                            assert_eq!(
                                QueryRay::new(ray).intersects(low, high, distance),
                                scalar_intersects(ray, low, high, distance),
                                "ray={ray:?}, low={low}, high={high}, distance={distance}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn vector_slabs_match_scalar_for_varied_finite_boxes_and_rays() {
        let mut state = 0x4d595df4d0f33173_u64;
        let mut value = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            // Clear an exponent bit to exclude NaN and infinity while retaining
            // subnormal, tiny, ordinary and extreme finite values of either sign.
            f32::from_bits((state >> 32) as u32 & 0xfeff_ffff)
        };
        for _ in 0..20_000 {
            let a = Vec3::new(value(), value(), value());
            let b = Vec3::new(value(), value(), value());
            let low = a.min(b);
            let high = a.max(b);
            let origin = Vec3::new(value(), value(), value());
            let direction = Vec3::new(value(), value(), value()).normalize_or_zero();
            if direction == Vec3::ZERO {
                continue;
            }
            let ray = Ray { origin, direction };
            let distance = value().abs();
            assert_eq!(
                QueryRay::new(ray).intersects(low, high, distance),
                scalar_intersects(ray, low, high, distance),
                "ray={ray:?}, low={low}, high={high}, distance={distance}"
            );
        }
    }

    #[test]
    fn batch_visibility_matches_surface_picking_including_locked_objects() {
        let mut scene = Scene::empty();
        let id = scene.add(crate::Primitive::Sphere);
        scene.object_mut(id).unwrap().selectable = false;
        let query = SurfaceQuery::new(&scene);
        for y in 0..15 {
            for x in 0..15 {
                let ray = scene
                    .camera
                    .ray(crate::Vec2::new(x as f32 / 14., y as f32 / 14.), 1.);
                let hit = scene.pick_surface(ray);
                for distance in [1., 5., 10., 100.] {
                    assert_eq!(
                        query.occludes(ray, distance),
                        hit.is_some_and(|h| h.distance < distance)
                    );
                }
            }
        }
        scene.object_mut(id).unwrap().visible = false;
        let ray = Ray {
            origin: Vec3::Z * 4.,
            direction: -Vec3::Z,
        };
        assert!(!SurfaceQuery::new(&scene).occludes(ray, 10.));
    }

    #[test]
    fn node_counts_match_the_trees_they_size() {
        fn count(n: usize) -> usize {
            if n <= LEAF {
                1
            } else {
                1 + count(n / 2) + count(n - n / 2)
            }
        }
        for n in 1..2000 {
            assert_eq!(node_counts(n), (count(n), count(n + 1)), "{n}");
        }
    }

    #[test]
    fn nearest_hits_match_the_scenes_exhaustive_pick() {
        let mut scene = Scene::default();
        for index in 0..40 {
            let id = scene.add(crate::Primitive::Torus);
            let object = scene.object_mut(id).unwrap();
            object.transform.translation =
                Vec3::new((index % 8) as f32 - 4., (index / 8) as f32 * 0.7, -2.);
            object.transform.rotation = Vec3::new(index as f32, 0.4, 0.1);
            object.transform.scale = Vec3::new(0.3, 0.4, 0.2);
        }
        let tree = InstanceTree::new(&scene, |instance| instance.selectable);
        let mut hits = 0;
        for y in 0..40 {
            for x in 0..40 {
                let ray = scene
                    .camera
                    .ray(crate::Vec2::new(x as f32 / 39., y as f32 / 39.), 1.4);
                let (ours, reference) = (tree.nearest(ray), scene.pick(ray));
                match (ours, reference) {
                    (Some(a), Some(b)) => {
                        assert!((a.distance - b.distance).abs() < 1.0e-4 * b.distance);
                        hits += 1;
                    }
                    (None, None) => {}
                    other => panic!("{ray:?}: {other:?}"),
                }
            }
        }
        assert!(hits > 200, "{hits}");
    }

    #[test]
    fn moving_an_object_reuses_every_triangle_tree() {
        let mut scene = Scene::empty();
        let id = scene.add(crate::Primitive::Sphere);
        let ray = Ray {
            origin: Vec3::Z * 9.,
            direction: -Vec3::Z,
        };
        assert!(SurfaceQuery::new(&scene).occludes(ray, 20.));
        let tree = std::ptr::from_ref(scene.meshes[0].mesh.tree());
        scene.object_mut(id).unwrap().transform.translation.x = 5.;
        assert!(!SurfaceQuery::new(&scene).occludes(ray, 20.));
        assert_eq!(tree, std::ptr::from_ref(scene.meshes[0].mesh.tree()));
    }
}
