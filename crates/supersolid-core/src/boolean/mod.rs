//! Exact mesh booleans: union, difference and intersection of two meshes,
//! the equivalent of Blender's Boolean modifier with the Exact solver.
//!
//! The pipeline:
//!
//! 1. Vertices of the second operand within a few `f32` units in the last
//!    place of a vertex (or a coordinate value) of the first are snapped onto
//!    it, so faces meant to coincide (say after a 90 degree rotation, which
//!    leaves rounding noise) coincide exactly. Both operands are then
//!    triangulated and vertices at exactly the same position are merged, so
//!    touching operands share their points.
//! 2. A bounding volume hierarchy finds candidate triangle pairs; each pair is
//!    intersected with exact predicates (Shewchuk's adaptive `orient3d` and
//!    `orient2d`). New points are named symbolically (an edge through a
//!    face, or two crossing edges), so every triangle meeting a point agrees
//!    on it; only their coordinates are rounded, in `f64`. Coplanar pairs
//!    exchange the outline of their overlap.
//! 3. Each triangle touched by a cut is re-triangulated in its own plane with
//!    a constrained Delaunay triangulation that keeps every cut segment.
//! 4. Pieces joined by edges that are not cuts form patches. Each patch is
//!    classified once: on a coplanar face of the other operand (same or
//!    opposite orientation), or inside or outside it by an exact ray-cast
//!    winding number (or the generalized winding number when the other
//!    operand is open or the hole tolerant option is on).
//! 5. Patches are selected per operation, the second operand's patches are
//!    flipped for a difference, and the result is assembled with shared
//!    vertices along the cut curves, so closed manifold inputs give a closed
//!    manifold result. Untouched faces keep their original polygons; faces
//!    crossed by a cut come out as triangles.
//! 6. Points are rounded to `f32`. Slivers that rounding flattens are removed
//!    by local edge collapses (under the link condition), edge flips and
//!    vertex insertions that keep the surface manifold; anything left that
//!    would fail [`Mesh::validate`] is reported as an error.
//!
//! UV maps and weight layers are merged by name like [`Mesh::append`], with
//! values on new points interpolated barycentrically from their source
//! triangle. Seam and sharp flags follow the pieces of their source edges.
pub(crate) mod bvh;
mod classify;
mod intersect;
mod output;
pub(crate) mod predicates;
mod repair;
mod triangulate;

use crate::Mesh;
use anyhow::{Result, anyhow, bail, ensure};
use classify::{Classifier, FxHashSet, Piece, Status};
use glam::{DVec2, DVec3, IVec3, Vec3};
use intersect::{Arrangement, dominant_axis, pack, project, unpack};
use serde::{Deserialize, Serialize};

/// Largest number of triangles per operand, after triangulating polygons.
const MAX_TRIANGLES: usize = 200_000;
/// Largest number of candidate triangle pairs whose boxes overlap.
const MAX_PAIRS: usize = 4_000_000;
/// Largest number of points, input vertices included.
const MAX_POINTS: usize = 4_000_000;
/// Largest number of triangle or boundary edge visits for classification by
/// the generalized winding number.
const MAX_WINDING_WORK: usize = 400_000_000;

/// Which boolean to compute, as in Blender's Boolean modifier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BooleanOperation {
    /// Everything inside either mesh.
    Union,
    /// The first mesh with the second one carved away (Blender's default).
    #[default]
    Difference,
    /// Only what is inside both meshes.
    Intersect,
}

/// Options for [`Mesh::boolean`], matching the Exact solver of Blender's
/// Boolean modifier.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BooleanOptions {
    /// Decide inside and outside with the generalized winding number instead
    /// of an exact ray-cast winding number. Slower (it visits every triangle
    /// of the other operand once per patch) but gives sensible results for
    /// operands with small holes. Blender: "Hole Tolerant". Default off.
    pub hole_tolerant: bool,
}

/// The error of a boolean that leaves nothing: a valid answer no mesh can
/// hold. Tell it from real failures with `error.is::<EmptyResult>()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmptyResult;

impl std::fmt::Display for EmptyResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("The boolean result is empty")
    }
}

impl std::error::Error for EmptyResult {}

impl Mesh {
    /// The boolean `operation` of this mesh with `other`, both in the same
    /// space. This is Blender's Boolean modifier with the Exact solver.
    ///
    /// Intersections are found with exact predicates and the result shares
    /// its vertices along the cut curves, so two closed, consistently wound
    /// (outward) operands give a closed, consistently wound result. Touching
    /// and coplanar faces are handled: shared surface with the same
    /// orientation is kept once for a union or an intersection and removed
    /// for a difference. Faces that no cut crosses keep their polygons; faces
    /// crossed by a cut are triangulated. UV maps and weight layers are merged
    /// by name like [`Mesh::append`] and interpolated on new points; seam and
    /// sharp flags and face groups (when both operands have them) carry over.
    ///
    /// Limits: at most 200,000 triangles per operand (after triangulating
    /// polygons), four million candidate triangle pairs and four million
    /// points. Operands must not intersect themselves (Blender's "Self
    /// Intersection" option is not supported). An open operand encloses what
    /// its surface covers more than half of all around, so a cutter leaves a
    /// clean hole in a plane; set `hole_tolerant` for damaged ones. Where the operands touch along a line or at a
    /// single point, the exact result itself is non-manifold there (as in
    /// Blender). The second operand may move by up to about 16 `f32` units in
    /// the last place where it nearly coincides with the first (see the
    /// module documentation).
    ///
    /// # Errors
    ///
    /// Fails, leaving both meshes untouched, when an operand is invalid or too
    /// large, when the result would be empty ([`EmptyResult`]), or when the
    /// input is so nearly
    /// degenerate that a valid result cannot be guaranteed (for example
    /// intersection points closer together than `f32` can tell apart that
    /// local repair cannot merge).
    pub fn boolean(
        &self,
        other: &Mesh,
        operation: BooleanOperation,
        options: &BooleanOptions,
    ) -> Result<Mesh> {
        self.validate()
            .map_err(|error| anyhow!("The first boolean operand is invalid: {error}"))?;
        other
            .validate()
            .map_err(|error| anyhow!("The second boolean operand is invalid: {error}"))?;
        let snapped = snap_to(self, other);
        let other = snapped.as_ref().unwrap_or(other);
        let mut arrangement = Arrangement::new(self, other, MAX_TRIANGLES, MAX_POINTS)?;
        let boxes: Vec<(DVec3, DVec3)> = arrangement
            .tris
            .iter()
            .map(|tri| {
                let [a, b, c] = tri.v.map(|v| arrangement.points[v as usize]);
                (a.min(b).min(c), a.max(b).max(c))
            })
            .collect();
        intersect_all(&mut arrangement, &boxes)?;
        arrangement.finalize();
        let split = split_triangles(&arrangement)?;
        let (patch_of, patch_count) = classify::patches(&arrangement, &split.pieces, &split.cut);
        let mut members: Vec<Vec<u32>> = vec![Vec::new(); patch_count];
        for (index, &patch) in patch_of.iter().enumerate() {
            members[patch as usize].push(index as u32);
        }
        if options.hole_tolerant {
            // Each patch visits every triangle of the other operand.
            let total = arrangement.tris.len();
            let work: usize = members
                .iter()
                .map(|list| {
                    match arrangement.tris[split.pieces[list[0] as usize].tri as usize].mesh {
                        0 => total - arrangement.split,
                        _ => arrangement.split,
                    }
                })
                .sum();
            ensure!(
                work <= MAX_WINDING_WORK,
                "Hole tolerant mode would take too long for these operands ({} parts \
                 against up to {} triangles); turn it off or simplify the meshes",
                members.len(),
                total
            );
        }
        let mut patches = [0; 2];
        for list in &members {
            patches[usize::from(
                arrangement.tris[split.pieces[list[0] as usize].tri as usize].mesh,
            )] += 1;
        }
        let classifier = Classifier::new(&arrangement, &boxes, options.hole_tolerant, patches);
        let mut keep = Vec::with_capacity(patch_count);
        for list in &members {
            let first = &split.pieces[list[0] as usize];
            let mesh = arrangement.tris[first.tri as usize].mesh;
            let status = classifier.classify(&split.pieces, list)?;
            keep.push(select(operation, mesh, status));
        }
        output::build([self, other], &arrangement, &split, &patch_of, &keep)
    }
}

/// Coordinates of `b` closer than this fraction of the largest coordinate
/// to a coordinate value of `a` are snapped onto it (about 16 units in the
/// last place of an `f32`).
const SNAP_FRACTION: f32 = 1.0 / (1 << 20) as f32;

/// `b` with its vertices pulled onto nearby features of `a`, or `None` when
/// nothing moves or moving would make a face of `b` invalid. A vertex within
/// a few `f32` units in the last place of a vertex of `a` moves onto it;
/// otherwise each coordinate within that distance of a coordinate value of
/// `a` (on the same axis) moves onto that value.
///
/// Transforms leave rounding noise: a cube rotated by 90 degrees has corners
/// a unit in the last place away from where they were meant to be, so faces
/// meant to be coplanar meet at a tiny angle and produce slivers far below
/// `f32` resolution. Snapping makes such features coincide exactly, which
/// the exact predicates then handle as touching or coplanar.
fn snap_to(a: &Mesh, b: &Mesh) -> Option<Mesh> {
    let scale = a
        .positions
        .iter()
        .chain(&b.positions)
        .map(|p| p.abs().max_element())
        .fold(0.0f32, f32::max);
    let epsilon = scale * SNAP_FRACTION;
    if epsilon <= 0.0 || !epsilon.is_finite() {
        return None;
    }
    let cell = |p: Vec3| (p / (2.0 * epsilon)).floor().as_ivec3();
    let mut grid: crate::FxHashMap<IVec3, Vec<u32>> = crate::FxHashMap::default();
    for (index, &p) in a.positions.iter().enumerate() {
        grid.entry(cell(p)).or_default().push(index as u32);
    }
    let nearest_vertex = |p: Vec3| {
        let home = cell(p);
        let mut best: Option<(f32, Vec3)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(list) = grid.get(&(home + IVec3::new(dx, dy, dz))) else {
                        continue;
                    };
                    for &i in list {
                        let q = a.positions[i as usize];
                        let distance = (q - p).abs().max_element();
                        if distance <= epsilon && best.is_none_or(|(d, _)| distance < d) {
                            best = Some((distance, q));
                        }
                    }
                }
            }
        }
        best
    };
    let axes: [Vec<f32>; 3] = std::array::from_fn(|axis| {
        let mut values: Vec<f32> = a.positions.iter().map(|p| p[axis]).collect();
        values.sort_by(f32::total_cmp);
        values.dedup();
        values
    });
    let mut changed = false;
    let positions = b
        .positions
        .iter()
        .map(|&p| {
            if let Some((distance, q)) = nearest_vertex(p) {
                changed |= distance > 0.0;
                return q;
            }
            let mut q = p;
            for (axis, values) in axes.iter().enumerate() {
                let x = p[axis];
                let i = values.partition_point(|&v| v < x);
                let nearest = [i.checked_sub(1), Some(i)]
                    .into_iter()
                    .flatten()
                    .filter_map(|j| values.get(j).copied())
                    .min_by(|u, v| (u - x).abs().total_cmp(&(v - x).abs()));
                if let Some(v) = nearest
                    && v != x
                    && (v - x).abs() <= epsilon
                {
                    q[axis] = v;
                    changed = true;
                }
            }
            q
        })
        .collect();
    if !changed {
        return None;
    }
    let mut snapped = b.clone();
    snapped.positions = positions;
    snapped.validate().is_ok().then_some(snapped)
}

/// Whether a patch of operand `mesh` with `status` is kept, and if so
/// whether it is flipped.
fn select(operation: BooleanOperation, mesh: u8, status: Status) -> Option<bool> {
    use BooleanOperation::*;
    use Status::*;
    match (operation, mesh, status) {
        (Union, 0, Outside | Same) => Some(false),
        (Intersect, 0, Inside | Same) => Some(false),
        (Difference, 0, Outside | Opposite) => Some(false),
        (Union, 1, Outside) => Some(false),
        (Intersect, 1, Inside) => Some(false),
        (Difference, 1, Inside) => Some(true),
        _ => None,
    }
}

/// Intersect every pair of triangles (one per operand) whose boxes overlap.
fn intersect_all(arrangement: &mut Arrangement, boxes: &[(DVec3, DVec3)]) -> Result<()> {
    let split = arrangement.split;
    let count = arrangement.tris.len();
    let tree = bvh::Bvh::new(boxes, (split as u32..count as u32).collect());
    let mut found = Vec::new();
    let mut pairs = 0usize;
    for (t, &(min, max)) in boxes.iter().enumerate().take(split) {
        tree.query_box(min, max, &mut found);
        pairs += found.len();
        ensure!(
            pairs <= MAX_PAIRS,
            "Boolean operands overlap in more than {MAX_PAIRS} triangle pairs; simplify them first"
        );
        found.sort_unstable();
        for &u in &found {
            arrangement.intersect(t, u as usize)?;
        }
    }
    Ok(())
}

/// The pieces of every triangle after splitting along the cuts.
pub(crate) struct Split {
    pub pieces: Vec<Piece>,
    /// Range of `pieces` per arrangement triangle.
    pub ranges: Vec<(u32, u32)>,
    /// Triangles left whole (no point on their edges or inside).
    pub whole: Vec<bool>,
    /// Edges (packed point pairs) along cut curves.
    pub cut: FxHashSet<u64>,
}

fn split_triangles(arrangement: &Arrangement) -> Result<Split> {
    let count = arrangement.tris.len();
    let mut split = Split {
        pieces: Vec::with_capacity(count + count / 4),
        ranges: Vec::with_capacity(count),
        whole: Vec::with_capacity(count),
        cut: FxHashSet::default(),
    };
    for (index, tri) in arrangement.tris.iter().enumerate() {
        let start = split.pieces.len() as u32;
        let [v0, v1, v2] = tri.v;
        let chains = [
            arrangement.edge_chain(v0, v1),
            arrangement.edge_chain(v1, v2),
            arrangement.edge_chain(v2, v0),
        ];
        let cuts = arrangement.cuts.get(&(index as u32));
        let plain = chains.iter().all(|chain| chain.len() == 2)
            && cuts.is_none_or(|c| c.interior.is_empty() && c.segments.is_empty());
        if plain {
            split.pieces.push(Piece {
                tri: index as u32,
                v: tri.v,
            });
            split.whole.push(true);
        } else {
            retriangulate(arrangement, index, &chains, &mut split)?;
            split.whole.push(false);
        }
        split.ranges.push((start, split.pieces.len() as u32));
    }
    for &(edge, from, to) in &arrangement.edge_cuts {
        let (a, b) = unpack(edge);
        let chain = arrangement.edge_chain(a, b);
        let position = |p: u32| chain.iter().position(|&x| x == p);
        let (Some(i), Some(j)) = (position(from), position(to)) else {
            bail!("Boolean lost track of a cut along an edge (nearly degenerate input)");
        };
        for k in i.min(j)..i.max(j) {
            split.cut.insert(pack(chain[k], chain[k + 1]));
        }
    }
    Ok(split)
}

/// Constrained Delaunay triangulation of one triangle with its cut points.
fn retriangulate(
    arrangement: &Arrangement,
    index: usize,
    chains: &[Vec<u32>; 3],
    split: &mut Split,
) -> Result<()> {
    let tri = &arrangement.tris[index];
    let mut global: Vec<u32> = Vec::new();
    for chain in chains {
        global.extend_from_slice(&chain[..chain.len() - 1]);
    }
    let boundary_count = global.len();
    let mut lookup: crate::FxHashMap<u32, u32> = crate::FxHashMap::default();
    for (i, &p) in global.iter().enumerate() {
        ensure!(
            lookup.insert(p, i as u32).is_none(),
            "Boolean met a point on two edges of one triangle (nearly degenerate input)"
        );
    }
    let cuts = arrangement.cuts.get(&(index as u32));
    if let Some(cuts) = cuts {
        for &p in &cuts.interior {
            if let std::collections::hash_map::Entry::Vacant(slot) = lookup.entry(p) {
                slot.insert(global.len() as u32);
                global.push(p);
            }
        }
    }
    let local = |p: u32| lookup.get(&p).copied();
    let mut segments = Vec::new();
    if let Some(cuts) = cuts {
        for &[p, q] in &cuts.segments {
            let (Some(a), Some(b)) = (local(p), local(q)) else {
                bail!("Boolean lost track of a cut point (nearly degenerate input)");
            };
            segments.push([a, b]);
        }
    }
    let axis = dominant_axis(tri.normal);
    let corners = tri.v.map(|v| project(arrangement.points[v as usize], axis));
    let swap = predicates::orient2d(corners[0], corners[1], corners[2]) < 0.0;
    let points: Vec<DVec2> = global
        .iter()
        .map(|&p| {
            let q = project(arrangement.points[p as usize], axis);
            if swap { DVec2::new(q.y, q.x) } else { q }
        })
        .collect();
    let boundary: Vec<u32> = (0..boundary_count as u32).collect();
    let on_boundary: Vec<bool> = (0..global.len()).map(|i| i < boundary_count).collect();
    let result = triangulate::triangulate(&points, &boundary, &segments, &on_boundary)?;
    for t in result.triangles {
        split.pieces.push(Piece {
            tri: index as u32,
            v: t.map(|i| global[i as usize]),
        });
    }
    for [a, b] in result.interior_edges {
        split
            .cut
            .insert(pack(global[a as usize], global[b as usize]));
    }
    Ok(())
}
