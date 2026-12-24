//! Vertex smoothing (Blender's Smooth Vertices and Laplacian Smooth) and the
//! pure variants behind the Smooth and Laplacian Smooth modifiers.
//!
//! - [`Mesh::smooth_vertices`] / [`Mesh::smoothed`]: uniform Laplacian
//!   smoothing, explicit steps towards the average of each vertex's
//!   neighbours, as Blender's Smooth Vertices tool and Smooth modifier.
//! - [`Mesh::laplacian_smooth`] / [`Mesh::laplacian_smoothed`]: Blender's
//!   Laplacian Smooth: cotangent (or uniform) weights, implicit (backward
//!   Euler) integration solved with conjugate gradients, so large `lambda`
//!   values stay stable, and optional volume preservation by rescaling the
//!   moved vertices about their centroid.
//!
//! Positions change; UV maps, weights and edge flags are untouched, and so is
//! the topology unless a polygon folds over itself, which splits it into
//! triangles. Every function is transactional: the result is checked (finite,
//! in range, and a valid mesh, so no face collapses) before it replaces
//! anything. Iterations are capped at [`MAX_SMOOTH_ITERATIONS`], and the whole
//! Laplacian solve at [`MAX_SOLVER_WORK`].
use crate::{
    Mesh, MeshBuilder, MeshSelection, MeshTopology, SelectMode, mesh::Triangulation,
    topology::FxHashMap,
};
use anyhow::{Result, ensure};
use glam::{BVec3, DVec3, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Most smoothing iterations one call may run.
pub const MAX_SMOOTH_ITERATIONS: u32 = 1000;
/// Most conjugate gradient iterations per implicit Laplacian step.
const MAX_SOLVER_ITERATIONS: usize = 500;
/// Conjugate gradients stop when the residual is this small next to the mesh,
/// which leaves errors near `f32` precision.
const SOLVER_TOLERANCE: f64 = 1.0e-7;
/// Most neighbour visits one Laplacian smooth may spend, about two seconds:
/// modifiers run while the window waits. Iterations, strength and mesh size
/// multiply, so none of their own limits keeps a saved file from hanging the
/// app.
const MAX_SOLVER_WORK: u64 = 1_000_000_000;
/// Solver passes that take as long as setting up one step does.
const STEP_SETUP: u64 = 3;
/// Cotangent weights are clamped to this range so obtuse and degenerate
/// triangles cannot make the system indefinite.
const COTANGENT_RANGE: (f64, f64) = (1.0e-4, 1.0e4);

/// Options for [`Mesh::smooth_vertices`] and [`Mesh::smoothed`] (Blender's
/// Smooth Vertices tool and Smooth modifier).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmoothVerticesOptions {
    /// Fraction of the way each vertex moves towards the average of its
    /// neighbours per iteration, -10 to 10. Negative values inflate.
    pub factor: f32,
    /// Number of smoothing passes (0 to [`MAX_SMOOTH_ITERATIONS`]).
    pub iterations: u32,
    /// Which of the X, Y and Z coordinates may change.
    pub axes: [bool; 3],
    /// Keep vertices on open boundaries (and non-manifold edges) in place.
    /// Blender's tool has no such option and lets boundaries shrink (off).
    pub preserve_boundary: bool,
}

impl Default for SmoothVerticesOptions {
    fn default() -> Self {
        Self {
            factor: 0.5,
            iterations: 1,
            axes: [true; 3],
            preserve_boundary: false,
        }
    }
}

impl SmoothVerticesOptions {
    fn check(&self) -> Result<()> {
        ensure!(
            self.factor.is_finite() && (-10.0..=10.0).contains(&self.factor),
            "Smoothing factor must be between -10 and 10"
        );
        ensure!(
            self.iterations <= MAX_SMOOTH_ITERATIONS,
            "Smoothing can repeat at most {MAX_SMOOTH_ITERATIONS} times"
        );
        Ok(())
    }
}

/// Options for [`Mesh::laplacian_smooth`] and [`Mesh::laplacian_smoothed`]
/// (Blender's Laplacian Smooth tool and modifier).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaplacianSmoothOptions {
    /// Smoothing strength of each implicit step (0 to 1000). 1 moves a
    /// vertex about halfway to its weighted neighbour average; larger values
    /// smooth more per step and stay stable.
    pub lambda: f32,
    /// Number of implicit steps (0 to [`MAX_SMOOTH_ITERATIONS`]).
    pub iterations: u32,
    /// Rescale the moved vertices about their centroid after each step so a
    /// closed mesh keeps its volume. Ignored on open meshes.
    pub preserve_volume: bool,
    /// Weight neighbours by the cotangent formula (shape aware, keeps flat
    /// regions flat and evenly spaced) instead of uniformly.
    pub cotangent_weights: bool,
    /// Keep vertices on open boundaries (and non-manifold edges) in place
    /// (Blender's tiny default border lambda).
    pub preserve_boundary: bool,
    /// Which of the X, Y and Z coordinates may change.
    pub axes: [bool; 3],
}

impl Default for LaplacianSmoothOptions {
    fn default() -> Self {
        Self {
            lambda: 1.0,
            iterations: 1,
            preserve_volume: true,
            cotangent_weights: true,
            preserve_boundary: true,
            axes: [true; 3],
        }
    }
}

impl LaplacianSmoothOptions {
    fn check(&self) -> Result<()> {
        ensure!(
            self.lambda.is_finite() && (0.0..=1000.0).contains(&self.lambda),
            "Laplacian smoothing lambda must be between 0 and 1000"
        );
        ensure!(
            self.iterations <= MAX_SMOOTH_ITERATIONS,
            "Smoothing can repeat at most {MAX_SMOOTH_ITERATIONS} times"
        );
        Ok(())
    }
}

impl Mesh {
    /// Smooth the selected vertices towards the average of their neighbours
    /// (Blender's Smooth Vertices, a uniform Laplacian with explicit steps).
    /// Unselected vertices stay put but still pull on their selected
    /// neighbours. Returns the vertex selection, flushed.
    ///
    /// Fails without changing the mesh on an empty or invalid selection,
    /// invalid options, or a result that collapses a face.
    pub fn smooth_vertices(
        &mut self,
        vertices: &BTreeSet<u32>,
        options: &SmoothVerticesOptions,
    ) -> Result<MeshSelection> {
        self.validate()?;
        let influence = selected_influence(self, vertices)?;
        let positions = uniform_smooth(self, &influence, options)?;
        self.commit_positions(positions)?;
        Ok(MeshSelection::from_vertices(vertices.iter().copied()).flush(self, SelectMode::Vertex))
    }

    /// Smooth the selected vertices with Blender's Laplacian Smooth:
    /// implicit steps of a cotangent (or uniform) Laplacian, with optional
    /// volume preservation on closed meshes. Returns the vertex selection,
    /// flushed.
    ///
    /// Fails without changing the mesh on an empty or invalid selection,
    /// invalid options, or a result that collapses a face.
    pub fn laplacian_smooth(
        &mut self,
        vertices: &BTreeSet<u32>,
        options: &LaplacianSmoothOptions,
    ) -> Result<MeshSelection> {
        self.validate()?;
        let influence = selected_influence(self, vertices)?;
        let positions = laplacian(self, &influence, options, MAX_SOLVER_WORK)?;
        self.commit_positions(positions)?;
        Ok(MeshSelection::from_vertices(vertices.iter().copied()).flush(self, SelectMode::Vertex))
    }

    /// The Smooth modifier: a copy of the mesh smoothed as
    /// [`Mesh::smooth_vertices`] over every vertex, each vertex's step scaled
    /// by `weights` (for example a weight layer, clamped to 0..1; `None`
    /// smooths everything fully).
    pub fn smoothed(
        &self,
        weights: Option<&[f32]>,
        options: &SmoothVerticesOptions,
    ) -> Result<Mesh> {
        self.validate()?;
        let influence = weight_influence(self, weights)?;
        let positions = uniform_smooth(self, &influence, options)?;
        let mut mesh = self.clone();
        mesh.commit_positions(positions)?;
        Ok(mesh)
    }

    /// The Laplacian Smooth modifier: a copy of the mesh smoothed as
    /// [`Mesh::laplacian_smooth`] over every vertex, each vertex's movement
    /// scaled by `weights` (clamped to 0..1; `None` smooths fully).
    pub fn laplacian_smoothed(
        &self,
        weights: Option<&[f32]>,
        options: &LaplacianSmoothOptions,
    ) -> Result<Mesh> {
        self.validate()?;
        let influence = weight_influence(self, weights)?;
        let positions = laplacian(self, &influence, options, MAX_SOLVER_WORK)?;
        let mut mesh = self.clone();
        mesh.commit_positions(positions)?;
        Ok(mesh)
    }

    /// Replace the positions if the result is a valid mesh.
    fn commit_positions(&mut self, positions: Vec<Vec3>) -> Result<()> {
        *self = self.with_positions(positions).map_err(|error| {
            anyhow::anyhow!("Smoothing would leave an invalid mesh ({error}); use less smoothing")
        })?;
        Ok(())
    }

    /// The mesh with its vertices moved to `positions`. A polygon that folds
    /// over itself there is split into triangles, which cannot, so one steep
    /// quad does not spoil the rest. Fails when the result is still invalid.
    pub(crate) fn with_positions(&self, positions: Vec<Vec3>) -> Result<Mesh> {
        let mut moved = self.clone();
        moved.positions = positions;
        let Err(error) = moved.validate() else {
            return Ok(moved);
        };
        if moved.positions.iter().any(|p| !p.is_finite()) {
            return Err(error);
        }
        let mut scratch = Triangulation::default();
        let mut builder = MeshBuilder::from_source(&moved);
        for (index, face) in self.faces.iter().enumerate() {
            if face.len() == 3 || moved.face_shape_is_valid(face, &mut scratch) {
                continue;
            }
            let mut splits = vec![self.triangulate_face(face, &mut scratch).to_vec()];
            if let &[a, b, c, d] = face.as_slice() {
                splits.extend([vec![[a, b, c], [a, c, d]], vec![[a, b, d], [b, c, d]]]);
            }
            let triangles = splits.into_iter().find(|triangles| {
                triangles.len() == face.len() - 2
                    && triangles
                        .iter()
                        .all(|triangle| moved.face_shape_is_valid(triangle, &mut scratch))
            });
            for (k, triangle) in triangles.into_iter().flatten().enumerate() {
                if k == 0 {
                    builder.set_face(index, triangle.to_vec(), Some(index));
                } else {
                    builder.add_face(triangle.to_vec(), Some(index));
                }
            }
        }
        builder.finish()
    }
}

fn selected_influence(mesh: &Mesh, vertices: &BTreeSet<u32>) -> Result<Vec<f32>> {
    ensure!(!vertices.is_empty(), "Select vertices to smooth");
    let mut influence = vec![0.0; mesh.positions.len()];
    for &vertex in vertices {
        let slot = influence.get_mut(vertex as usize).ok_or_else(|| {
            anyhow::anyhow!("Selection contains a vertex that is not part of the mesh")
        })?;
        *slot = 1.0;
    }
    Ok(influence)
}

fn weight_influence(mesh: &Mesh, weights: Option<&[f32]>) -> Result<Vec<f32>> {
    match weights {
        None => Ok(vec![1.0; mesh.positions.len()]),
        Some(weights) => {
            ensure!(
                weights.len() == mesh.positions.len(),
                "Smoothing weights must have one value per vertex"
            );
            ensure!(
                weights.iter().all(|w| w.is_finite()),
                "Smoothing weights must be finite"
            );
            Ok(weights.iter().map(|w| w.clamp(0.0, 1.0)).collect())
        }
    }
}

/// Vertices on an edge that is not shared by exactly two faces.
fn boundary_vertices(topology: &MeshTopology, count: usize) -> Vec<bool> {
    let mut boundary = vec![false; count];
    for edge in 0..topology.edge_count() {
        if topology.edge_face_count(edge) != 2 {
            for vertex in topology.edge(edge) {
                if let Some(slot) = boundary.get_mut(vertex as usize) {
                    *slot = true;
                }
            }
        }
    }
    boundary
}

fn uniform_smooth(
    mesh: &Mesh,
    influence: &[f32],
    options: &SmoothVerticesOptions,
) -> Result<Vec<Vec3>> {
    options.check()?;
    let count = mesh.positions.len();
    let topology = MeshTopology::new(mesh);
    let pinned = if options.preserve_boundary {
        boundary_vertices(&topology, count)
    } else {
        vec![false; count]
    };
    let active: Vec<u32> = (0..count as u32)
        .filter(|&v| {
            influence[v as usize] > 0.0
                && !pinned[v as usize]
                && !topology.vertex_edges(v).is_empty()
        })
        .collect();
    let mask = BVec3::new(options.axes[0], options.axes[1], options.axes[2]);
    let mut current = mesh.positions.clone();
    let mut next = vec![Vec3::ZERO; active.len()];
    for _ in 0..options.iterations {
        for (slot, &vertex) in next.iter_mut().zip(&active) {
            let mut sum = Vec3::ZERO;
            let mut neighbours = 0;
            for other in topology.vertex_neighbors(vertex) {
                sum += current[other as usize];
                neighbours += 1;
            }
            let point = current[vertex as usize];
            let step =
                (sum / neighbours as f32 - point) * (options.factor * influence[vertex as usize]);
            *slot = point + Vec3::select(mask, step, Vec3::ZERO);
        }
        for (&vertex, &point) in active.iter().zip(&next) {
            current[vertex as usize] = point;
        }
    }
    Ok(current)
}

fn laplacian(
    mesh: &Mesh,
    influence: &[f32],
    options: &LaplacianSmoothOptions,
    mut budget: u64,
) -> Result<Vec<Vec3>> {
    options.check()?;
    let count = mesh.positions.len();
    let topology = MeshTopology::new(mesh);
    let pinned = if options.preserve_boundary {
        boundary_vertices(&topology, count)
    } else {
        vec![false; count]
    };
    let closed = (0..topology.edge_count()).all(|e| topology.edge_face_count(e) == 2);
    let triangles = mesh.triangles();

    // The Laplacian's edges: mesh edges, or the triangulation's edges for
    // cotangent weights (a quad's diagonal gets a near-zero weight).
    let mut edges: Vec<[u32; 2]> = Vec::new();
    let mut triangle_edges: Vec<[usize; 3]> = Vec::new();
    if options.cotangent_weights {
        let mut lookup: FxHashMap<[u32; 2], usize> = FxHashMap::default();
        let mut index = |a: u32, b: u32, edges: &mut Vec<[u32; 2]>| {
            let key = crate::edge_key(a, b);
            *lookup.entry(key).or_insert_with(|| {
                edges.push(key);
                edges.len() - 1
            })
        };
        for &[a, b, c] in &triangles {
            let ab = index(a, b, &mut edges);
            let bc = index(b, c, &mut edges);
            let ca = index(c, a, &mut edges);
            triangle_edges.push([ab, bc, ca]);
        }
    } else {
        edges = topology.edges().to_vec();
    }
    // Vertex adjacency: (neighbour, edge) lists.
    let mut offsets = vec![0usize; count + 1];
    for &[a, b] in &edges {
        offsets[a as usize + 1] += 1;
        offsets[b as usize + 1] += 1;
    }
    for i in 0..count {
        offsets[i + 1] += offsets[i];
    }
    let mut cursor = offsets.clone();
    let mut adjacency = vec![(0u32, 0usize); offsets[count]];
    for (edge, &[a, b]) in edges.iter().enumerate() {
        adjacency[cursor[a as usize]] = (b, edge);
        cursor[a as usize] += 1;
        adjacency[cursor[b as usize]] = (a, edge);
        cursor[b as usize] += 1;
    }
    let neighbours = |v: usize| &adjacency[offsets[v]..offsets[v + 1]];

    let free: Vec<bool> = (0..count)
        .map(|v| influence[v] > 0.0 && !pinned[v] && offsets[v + 1] > offsets[v])
        .collect();
    let rows: Vec<usize> = (0..count).filter(|&v| free[v]).collect();
    let mut row_of = vec![usize::MAX; count];
    for (row, &v) in rows.iter().enumerate() {
        row_of[v] = row;
    }
    let mask = BVec3::new(options.axes[0], options.axes[1], options.axes[2]);
    let enabled_axes = options.axes.iter().filter(|&&a| a).count();
    let lambda = f64::from(options.lambda);
    // About the mesh's own centre: how closely the solver works must follow
    // the mesh's size, not its distance from the origin.
    let centre = mesh.positions.iter().map(|p| p.as_dvec3()).sum::<DVec3>() / count as f64;
    let mut current: Vec<DVec3> = mesh
        .positions
        .iter()
        .map(|p| p.as_dvec3() - centre)
        .collect();
    if rows.is_empty() || lambda == 0.0 || enabled_axes == 0 {
        return Ok(mesh.positions.clone());
    }
    let visits = adjacency.len().max(1) as u64;
    for step in 0..options.iterations {
        let weights = if options.cotangent_weights {
            cotangent_weights(&current, &triangles, &triangle_edges, edges.len())
        } else {
            vec![1.0; edges.len()]
        };
        let volume_before =
            (options.preserve_volume && closed).then(|| signed_volume(&current, &triangles));
        // (1 + lambda) W x - lambda A x = W p, with fixed neighbours on the
        // right: symmetric and diagonally dominant, so CG converges.
        let mut diagonal = vec![0.0f64; rows.len()];
        let mut rhs = vec![DVec3::ZERO; rows.len()];
        for (row, &v) in rows.iter().enumerate() {
            let mut total = 0.0;
            let mut fixed = DVec3::ZERO;
            for &(other, edge) in neighbours(v) {
                let w = weights[edge];
                total += w;
                if !free[other as usize] {
                    fixed += current[other as usize] * w;
                }
            }
            diagonal[row] = (1.0 + lambda) * total;
            rhs[row] = current[v] * total + fixed * lambda;
        }
        let apply = |x: &[DVec3], out: &mut [DVec3]| {
            for (row, &v) in rows.iter().enumerate() {
                let mut sum = x[row] * diagonal[row];
                for &(other, edge) in neighbours(v) {
                    let column = row_of[other as usize];
                    if column != usize::MAX {
                        sum -= x[column] * (lambda * weights[edge]);
                    }
                }
                out[row] = sum;
            }
        };
        let start: Vec<DVec3> = rows.iter().map(|&v| current[v]).collect();
        let passes = (budget / visits)
            .saturating_sub(STEP_SETUP)
            .min(MAX_SOLVER_ITERATIONS as u64);
        let (solved, used) = conjugate_gradient(apply, &diagonal, &rhs, start, passes as usize);
        let work = (used as u64 + STEP_SETUP) * visits;
        budget = budget.saturating_sub(work);
        // The mesh gets smoother, so later steps need fewer passes, down to
        // about half. If even that does not fit, say so now instead of after
        // the whole wait.
        let rest = work / 2 * u64::from(options.iterations - step - 1);
        ensure!(
            (used < passes as usize || passes == MAX_SOLVER_ITERATIONS as u64) && rest <= budget,
            "This much smoothing would take too long on this mesh; lower the repeats or the lambda"
        );
        for (row, &v) in rows.iter().enumerate() {
            let step = (solved[row] - current[v]) * f64::from(influence[v]);
            let step = DVec3::select(mask, step, DVec3::ZERO);
            current[v] += step;
        }
        if let Some(target) = volume_before {
            preserve_volume(&mut current, &triangles, &rows, target, mask, enabled_axes);
        }
    }
    // Vertices that did not take part keep their exact positions.
    let positions: Vec<Vec3> = current
        .iter()
        .zip(&mesh.positions)
        .zip(&free)
        .map(|((p, &before), &free)| {
            if free {
                (*p + centre).as_vec3()
            } else {
                before
            }
        })
        .collect();
    ensure!(
        positions
            .iter()
            .all(|p| p.is_finite() && p.abs().max_element() <= 1.0e8),
        "Smoothing left the mesh coordinate range"
    );
    Ok(positions)
}

/// Jacobi-preconditioned conjugate gradients for three right-hand sides at
/// once (one per coordinate), each component with its own step sizes. Returns
/// the solution and how many passes it took, at most `limit`.
fn conjugate_gradient(
    apply: impl Fn(&[DVec3], &mut [DVec3]),
    diagonal: &[f64],
    rhs: &[DVec3],
    mut x: Vec<DVec3>,
    limit: usize,
) -> (Vec<DVec3>, usize) {
    let n = rhs.len();
    let dot = |a: &[DVec3], b: &[DVec3]| a.iter().zip(b).map(|(a, b)| *a * *b).sum::<DVec3>();
    let divide = |a: DVec3, b: DVec3| {
        DVec3::new(
            if b.x != 0.0 { a.x / b.x } else { 0.0 },
            if b.y != 0.0 { a.y / b.y } else { 0.0 },
            if b.z != 0.0 { a.z / b.z } else { 0.0 },
        )
    };
    let tolerance = DVec3::splat(dot(rhs, rhs).max_element() * SOLVER_TOLERANCE * SOLVER_TOLERANCE);
    let mut product = vec![DVec3::ZERO; n];
    apply(&x, &mut product);
    let mut residual: Vec<DVec3> = rhs.iter().zip(&product).map(|(b, ax)| *b - *ax).collect();
    let precondition = |r: &[DVec3]| -> Vec<DVec3> {
        r.iter()
            .zip(diagonal)
            .map(|(r, &d)| if d > 0.0 { *r / d } else { DVec3::ZERO })
            .collect()
    };
    let mut z = precondition(&residual);
    let mut direction = z.clone();
    let mut rz = dot(&residual, &z);
    for pass in 0..limit {
        let rr = dot(&residual, &residual);
        if rr.cmple(tolerance).all() {
            return (x, pass);
        }
        apply(&direction, &mut product);
        let alpha = divide(rz, dot(&direction, &product));
        for i in 0..n {
            x[i] += alpha * direction[i];
            residual[i] -= alpha * product[i];
        }
        z = precondition(&residual);
        let next = dot(&residual, &z);
        let beta = divide(next, rz);
        rz = next;
        for i in 0..n {
            direction[i] = z[i] + beta * direction[i];
        }
    }
    (x, limit)
}

/// Cotangent weight of each edge: half the sum of the cotangents of the
/// angles opposite it, clamped to [`COTANGENT_RANGE`].
fn cotangent_weights(
    positions: &[DVec3],
    triangles: &[[u32; 3]],
    triangle_edges: &[[usize; 3]],
    count: usize,
) -> Vec<f64> {
    let mut weights = vec![0.0f64; count];
    for (&[a, b, c], &[ab, bc, ca]) in triangles.iter().zip(triangle_edges) {
        let [pa, pb, pc] = [a, b, c].map(|v| positions[v as usize]);
        for (corner, first, second, edge) in [(pc, pa, pb, ab), (pa, pb, pc, bc), (pb, pc, pa, ca)]
        {
            let u = first - corner;
            let v = second - corner;
            let cross = u.cross(v).length();
            if cross > f64::MIN_POSITIVE {
                weights[edge] += 0.5 * u.dot(v) / cross;
            }
        }
    }
    for weight in &mut weights {
        *weight = weight.clamp(COTANGENT_RANGE.0, COTANGENT_RANGE.1);
    }
    weights
}

fn signed_volume(positions: &[DVec3], triangles: &[[u32; 3]]) -> f64 {
    let Some(&first) = positions.first() else {
        return 0.0;
    };
    triangles
        .iter()
        .map(|&[a, b, c]| {
            let [a, b, c] = [a, b, c].map(|v| positions[v as usize] - first);
            a.dot(b.cross(c)) / 6.0
        })
        .sum()
}

/// Scale the moved vertices about their centroid until the closed mesh's
/// volume matches `target` (a few fixed-point steps; exact in one step when
/// every vertex moves).
fn preserve_volume(
    positions: &mut [DVec3],
    triangles: &[[u32; 3]],
    rows: &[usize],
    target: f64,
    mask: BVec3,
    enabled_axes: usize,
) {
    if rows.is_empty() || !target.is_finite() || target.abs() <= f64::MIN_POSITIVE {
        return;
    }
    let centroid = rows.iter().map(|&v| positions[v]).sum::<DVec3>() / rows.len() as f64;
    for _ in 0..4 {
        let volume = signed_volume(positions, triangles);
        if !volume.is_finite()
            || volume.abs() <= f64::MIN_POSITIVE
            || volume.signum() != target.signum()
        {
            return;
        }
        let ratio = target / volume;
        if (ratio - 1.0).abs() <= 1.0e-9 {
            return;
        }
        let scale = ratio.powf(1.0 / enabled_axes as f64);
        let factor = DVec3::select(mask, DVec3::splat(scale), DVec3::ONE);
        for &v in rows {
            positions[v] = centroid + (positions[v] - centroid) * factor;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Primitive;

    fn smoothed_within(mesh: &Mesh, options: &LaplacianSmoothOptions, budget: u64) -> Result<u64> {
        let influence = vec![1.0; mesh.positions.len()];
        let (mut low, mut high) = (0, budget);
        laplacian(mesh, &influence, options, budget)?;
        // The least budget that suffices is the work done.
        while high - low > 1 {
            let middle = low + (high - low) / 2;
            if laplacian(mesh, &influence, options, middle).is_ok() {
                high = middle;
            } else {
                low = middle;
            }
        }
        Ok(high)
    }

    #[test]
    fn solver_work_is_capped_and_independent_of_placement() {
        let mesh = Mesh::primitive(Primitive::Sphere);
        let options = LaplacianSmoothOptions {
            iterations: 3,
            ..Default::default()
        };
        let work = smoothed_within(&mesh, &options, MAX_SOLVER_WORK).unwrap();
        let mut far = mesh.clone();
        for p in &mut far.positions {
            *p += Vec3::new(64.0, -32.0, 16.0);
        }
        let far_work = smoothed_within(&far, &options, MAX_SOLVER_WORK).unwrap();
        assert!(far_work <= work + work / 5, "{far_work} against {work}");
        let error = laplacian(&mesh, &vec![1.0; mesh.positions.len()], &options, work / 2)
            .unwrap_err()
            .to_string();
        assert!(error.contains("take too long"), "{error}");
        // The strongest settings the panel accepts stay within a second or so
        // on an ordinary mesh.
        let strongest = LaplacianSmoothOptions {
            lambda: 1000.0,
            iterations: 1,
            ..Default::default()
        };
        assert!(smoothed_within(&mesh, &strongest, MAX_SOLVER_WORK).unwrap() < 10_000_000);
    }
}
