//! Proportional editing (Blender's `O`): falloff curves, per-vertex
//! influence weights around a selection, and transforms blended by them.
//!
//! [`Mesh::proportional_weights`] gives every selected vertex weight 1 and
//! every other vertex the falloff of its distance to the nearest selected
//! vertex, normalized by the proportional size (radius): straight-line
//! distance, distance along edges ("Connected Only"), or distance measured in
//! the view plane ("Projected from View"). Searches are bounded by the
//! radius: a k-d tree over the selection for straight-line distances and a
//! radius-pruned Dijkstra along edges. [`Mesh::apply_proportional_transform`]
//! then moves each vertex part of the way to its transformed position.
use crate::{Mat4, Mesh, MeshTopology, Vec3, extrude_ops::COORDINATE_LIMIT};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};

/// Proportional editing falloff curves, as Blender's. Each maps the
/// normalized distance `t` (distance / radius) to an influence, with
/// `s = 1 - t`:
///
/// | Curve | Influence |
/// |---|---|
/// | `Smooth` | `3s^2 - 2s^3` |
/// | `Sphere` | `sqrt(2s - s^2)` |
/// | `Root` | `sqrt(s)` |
/// | `InverseSquare` | `s(2 - s)` |
/// | `Sharp` | `s^2` |
/// | `Linear` | `s` |
/// | `Constant` | `1` |
/// | `Random(seed)` | `noise * s`, noise in 0..1 from the seed |
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProportionalFalloff {
    /// Smoothstep (Blender's default).
    #[default]
    Smooth,
    /// A spherical dome.
    Sphere,
    /// Square root: strong close to the selection.
    Root,
    /// Inverse square: between Sphere and Smooth.
    InverseSquare,
    /// Quadratic: a sharp peak at the selection.
    Sharp,
    /// Linear.
    Linear,
    /// Full influence everywhere inside the radius.
    Constant,
    /// Linear falloff scaled by deterministic per-vertex noise from a seed.
    Random(u32),
}

impl ProportionalFalloff {
    /// Influence at normalized distance `t` (distance / radius): 1 at `t = 0`
    /// (below 1 for `Random`), falling to 0 at `t = 1` (except `Constant`,
    /// which is 1 up to and including `t = 1`), and 0 beyond 1 or for NaN.
    /// Negative `t` counts as 0. `Random` uses `t` itself as its noise key;
    /// see [`ProportionalFalloff::evaluate_at`] for per-vertex noise.
    pub fn evaluate(self, t: f32) -> f32 {
        self.evaluate_keyed(t, t.to_bits())
    }

    /// As [`ProportionalFalloff::evaluate`], with `Random` noise keyed by
    /// `vertex` so neighbouring vertices at equal distances differ (as
    /// Blender's random falloff). Other curves ignore `vertex`.
    pub fn evaluate_at(self, t: f32, vertex: u32) -> f32 {
        self.evaluate_keyed(t, vertex)
    }

    fn evaluate_keyed(self, t: f32, key: u32) -> f32 {
        if t.is_nan() || t > 1.0 {
            return 0.0;
        }
        let s = 1.0 - t.max(0.0);
        match self {
            Self::Smooth => s * s * (3.0 - 2.0 * s),
            Self::Sphere => (2.0 * s - s * s).max(0.0).sqrt(),
            Self::Root => s.sqrt(),
            Self::InverseSquare => s * (2.0 - s),
            Self::Sharp => s * s,
            Self::Linear => s,
            Self::Constant => 1.0,
            Self::Random(seed) => noise(seed, key) * s,
        }
    }
}

/// Deterministic noise in 0..1 (SplitMix64 of the seed and key).
fn noise(seed: u32, key: u32) -> f32 {
    let mut z = ((u64::from(seed) << 32) | u64::from(key)).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 40) as f32 / (1u64 << 24) as f32
}

impl Mesh {
    /// Proportional editing weights (Blender's `O`), one per vertex: 1 for
    /// `selected` vertices, and for the rest `falloff` of the distance to the
    /// nearest selected vertex divided by `radius` (0 beyond the radius).
    ///
    /// - Default: straight-line distance in object space.
    /// - `connected_only`: shortest distance along edges, so parts not
    ///   connected to the selection get 0 (Blender's "Connected Only").
    /// - `projected`: a view direction in object space; distances are
    ///   measured after projecting onto the plane perpendicular to it
    ///   (Blender's "Projected from View"). Combined with `connected_only`,
    ///   edge lengths are projected.
    ///
    /// Searches only reach `radius`, so the cost follows the affected region.
    /// Fails on an empty selection, a vertex that is not part of the mesh, a
    /// radius that is not finite and positive, a zero or non-finite view
    /// direction, or non-finite positions.
    pub fn proportional_weights(
        &self,
        selected: &BTreeSet<u32>,
        radius: f32,
        falloff: ProportionalFalloff,
        connected_only: bool,
        projected: Option<Vec3>,
    ) -> Result<Vec<f32>> {
        ensure!(!selected.is_empty(), "Select vertices to transform");
        let count = self.positions.len();
        ensure!(
            selected.iter().all(|&v| (v as usize) < count),
            "Selection contains a vertex that is not part of the mesh"
        );
        ensure!(
            radius.is_finite() && radius > 0.0,
            "Proportional size must be finite and positive"
        );
        let view = match projected {
            Some(direction) => {
                ensure!(
                    direction.is_finite() && direction.length() > 1.0e-12,
                    "The view direction must be finite and nonzero"
                );
                Some(direction.normalize())
            }
            None => None,
        };
        ensure!(
            self.positions.iter().all(|p| p.is_finite()),
            "Mesh contains a non-finite position"
        );
        let points: Vec<Vec3> = match view {
            Some(d) => self.positions.iter().map(|&p| p - d * p.dot(d)).collect(),
            None => self.positions.clone(),
        };
        let distances = if connected_only {
            ensure!(
                self.faces.iter().flatten().all(|&v| (v as usize) < count),
                "A face refers to a vertex that is not part of the mesh"
            );
            edge_distances(self, &points, selected, radius)
        } else {
            let tree = KdTree::new(selected.iter().map(|&v| points[v as usize]).collect());
            points
                .iter()
                .map(|&p| tree.nearest_within(p, radius).unwrap_or(f32::INFINITY))
                .collect()
        };
        Ok(distances
            .iter()
            .enumerate()
            .map(|(vertex, &distance)| {
                if selected.contains(&(vertex as u32)) {
                    1.0
                } else if distance > radius {
                    0.0
                } else {
                    falloff.evaluate_at(distance / radius, vertex as u32)
                }
            })
            .collect())
    }

    /// Move every vertex part of the way to where `transform` (an affine
    /// object-space matrix that already includes its pivot, for example
    /// `T(pivot) * R * T(-pivot)`) would put it: `p + w * (transform(p) - p)`
    /// for its weight `w` (usually from [`Mesh::proportional_weights`]).
    /// Positions are blended linearly, so a fractional weight on a large
    /// rotation follows the chord rather than the arc. Like the other
    /// component transforms it changes positions only and does not
    /// re-validate face shapes.
    ///
    /// Fails without changing the mesh if `weights` does not hold one finite
    /// value per vertex, the transform is not finite, or a result leaves the
    /// mesh coordinate range.
    pub fn apply_proportional_transform(&mut self, weights: &[f32], transform: Mat4) -> Result<()> {
        ensure!(
            weights.len() == self.positions.len(),
            "Proportional weights must have one value per vertex"
        );
        ensure!(
            weights.iter().all(|w| w.is_finite()),
            "Proportional weights must be finite"
        );
        ensure!(transform.is_finite(), "The transform must be finite");
        let mut positions = self.positions.clone();
        for (point, &weight) in positions.iter_mut().zip(weights) {
            if weight == 0.0 {
                continue;
            }
            let moved = *point + (transform.transform_point3(*point) - *point) * weight;
            ensure!(
                moved.is_finite() && moved.abs().max_element() <= COORDINATE_LIMIT,
                "The transform moves vertices out of the mesh coordinate range"
            );
            *point = moved;
        }
        self.positions = positions;
        Ok(())
    }
}

/// Shortest distance along edges from the nearest selected vertex, up to
/// `radius` (infinite beyond it or when unreachable).
fn edge_distances(mesh: &Mesh, points: &[Vec3], selected: &BTreeSet<u32>, radius: f32) -> Vec<f32> {
    let topology = MeshTopology::new(mesh);
    let mut distances = vec![f32::INFINITY; points.len()];
    // Non-negative finite floats order like their bit patterns.
    let mut heap = BinaryHeap::new();
    for &vertex in selected {
        distances[vertex as usize] = 0.0;
        heap.push(Reverse((0u32, vertex)));
    }
    while let Some(Reverse((bits, vertex))) = heap.pop() {
        let distance = f32::from_bits(bits);
        if distance > distances[vertex as usize] {
            continue;
        }
        for other in topology.vertex_neighbors(vertex) {
            let next = distance + points[vertex as usize].distance(points[other as usize]);
            if next <= radius && next < distances[other as usize] {
                distances[other as usize] = next;
                heap.push(Reverse((next.to_bits(), other)));
            }
        }
    }
    distances
}

/// A static k-d tree over points (implicit, median split, axis by depth).
struct KdTree {
    points: Vec<Vec3>,
}

impl KdTree {
    fn new(mut points: Vec<Vec3>) -> Self {
        build(&mut points, 0);
        Self { points }
    }

    /// Distance to the nearest point no farther than `radius`.
    fn nearest_within(&self, query: Vec3, radius: f32) -> Option<f32> {
        let mut best = radius * radius;
        let mut found = false;
        search(&self.points, 0, query, &mut best, &mut found);
        found.then(|| best.sqrt())
    }
}

fn build(points: &mut [Vec3], depth: usize) {
    if points.len() <= 1 {
        return;
    }
    let axis = depth % 3;
    let middle = points.len() / 2;
    points.select_nth_unstable_by(middle, |a, b| a[axis].total_cmp(&b[axis]));
    let (low, high) = points.split_at_mut(middle);
    build(low, depth + 1);
    build(&mut high[1..], depth + 1);
}

fn search(points: &[Vec3], depth: usize, query: Vec3, best: &mut f32, found: &mut bool) {
    if points.is_empty() {
        return;
    }
    let axis = depth % 3;
    let middle = points.len() / 2;
    let point = points[middle];
    let distance = point.distance_squared(query);
    if distance <= *best {
        *best = distance;
        *found = true;
    }
    let offset = query[axis] - point[axis];
    let (near, far) = if offset < 0.0 {
        (&points[..middle], &points[middle + 1..])
    } else {
        (&points[middle + 1..], &points[..middle])
    };
    search(near, depth + 1, query, best, found);
    if offset * offset <= *best {
        search(far, depth + 1, query, best, found);
    }
}
