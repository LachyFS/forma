//! Voxel remesh: Blender's Remesh modifier in Voxel mode.
//!
//! [`Mesh::remeshed_voxel`] rebuilds a mesh as an even quad surface:
//!
//! 1. **Inside test.** Grid vertices sit at integer multiples of the voxel
//!    size. Along every grid line of each of the three axes, a scanline
//!    finds where the line crosses each triangle, using exact orientation
//!    predicates with a symbolic perturbation of the line, so a line through
//!    a shared edge or vertex is counted exactly once. Sweeping the sorted
//!    crossings gives each grid vertex a winding number per axis. A line
//!    whose crossings do not cancel out (it passed through a hole, or met
//!    inconsistently wound faces) falls back to crossing parity when its
//!    crossing count is even and abstains when it is odd. Each vertex is
//!    inside when more axes vote inside than outside, so small holes,
//!    flipped faces and overlapping parts (unioned by the non-zero rule) are
//!    handled gracefully.
//! 2. **Surface nets.** Every cell whose corners disagree gets one vertex
//!    per separate sheet of surface inside it, at the mean of the sheet's
//!    edge crossings (the exact scanline crossing points, so flat faces stay
//!    flat). Every grid edge with a sign change emits one quad joining the
//!    vertices of its four cells, wound so its normal points outwards.
//!
//! **Manifold output.** A cube face whose four corners alternate inside and
//! outside is resolved by keeping the inside corners apart (the outside is
//! connected across the face). Both cells sharing the face see the same
//! rule, and a cell with several sheets duplicates its vertex per sheet, so
//! every edge joins exactly two quads and every vertex has a single fan: the
//! output is a closed, consistently outward-wound 2-manifold for any input.
//! A rare quad that is too twisted to pass mesh validation is split into two
//! triangles.
//!
//! **Attributes.** UVs and edge flags are not carried, because the new
//! surface has no correspondence to the old layout. Weight layers are
//! copied from the nearest input vertex when [`VoxelRemeshOptions::transfer_weights`]
//! is on.
use crate::{Mesh, WeightLayer, boolean::predicates::orient2d};
use anyhow::{Context, Result, bail, ensure};
use glam::{DVec2, DVec3, Vec3};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

/// Most vertices and faces a mesh may have.
const ELEMENT_LIMIT: usize = 2_000_000;
/// The largest voxel budget an option may request.
const VOXEL_BUDGET_LIMIT: u64 = 1 << 27;
/// Most scanline crossings one axis may record.
const CROSSING_LIMIT: usize = 64_000_000;
/// Grid vertices added outside the bounds on each side.
const PADDING: i64 = 2;
/// Cell vertices are pulled this fraction towards the cell centre so quads
/// never degenerate on cell faces.
const SHRINK: f64 = 1.0e-3;

/// Options for [`Mesh::remeshed_voxel`] (Blender's Remesh modifier, Voxel).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoxelRemeshOptions {
    /// Edge length of a voxel in object units (Blender's Voxel Size).
    pub voxel_size: f32,
    /// Simplify flat regions afterwards (Blender's Adaptivity): 0 keeps the
    /// even quad mesh; above 0, edges collapse (producing triangles) while
    /// the surface moves less than `adaptivity` times the voxel size.
    pub adaptivity: f32,
    /// Most grid points the remesh may sample, up to 2^27. Remeshing fails
    /// with a suggested voxel size when the bounds need more.
    pub max_voxels: u64,
    /// Copy weight layers to the new vertices from the nearest old vertex.
    pub transfer_weights: bool,
}

impl Default for VoxelRemeshOptions {
    fn default() -> Self {
        Self {
            voxel_size: 0.1,
            adaptivity: 0.0,
            max_voxels: 16_777_216,
            transfer_weights: true,
        }
    }
}

impl Mesh {
    /// A voxel remesh of this mesh (Blender's Remesh modifier in Voxel
    /// mode): a closed, manifold, outward-wound quad surface sampled at
    /// `voxel_size`, as described in the module documentation.
    ///
    /// The input should enclose a volume; small holes, flipped faces,
    /// overlapping parts and non-manifold geometry are tolerated. Fails when
    /// the mesh encloses nothing at this voxel size (for example an open
    /// plane), when the grid would exceed `max_voxels`, or when the result
    /// would exceed two million vertices or faces.
    pub fn remeshed_voxel(&self, options: &VoxelRemeshOptions) -> Result<Mesh> {
        self.remeshed_voxel_cancellable(options, &AtomicBool::new(false))
    }

    /// [`Mesh::remeshed_voxel`], which fails soon after another thread sets
    /// `cancelled`. A fine grid takes many seconds and most of a core, which
    /// is wasted once nobody wants the result.
    pub fn remeshed_voxel_cancellable(
        &self,
        options: &VoxelRemeshOptions,
        cancelled: &AtomicBool,
    ) -> Result<Mesh> {
        ensure!(
            options.voxel_size.is_finite() && options.voxel_size > 0.0,
            "Voxel size must be a positive number"
        );
        ensure!(
            options.adaptivity.is_finite() && (0.0..=1.0).contains(&options.adaptivity),
            "Adaptivity must be between 0 and 1"
        );
        ensure!(
            (1..=VOXEL_BUDGET_LIMIT).contains(&options.max_voxels),
            "The voxel budget must be between 1 and {VOXEL_BUDGET_LIMIT}"
        );
        self.validate()?;
        let triangles: Vec<[DVec3; 3]> = self
            .triangles()
            .iter()
            .map(|t| t.map(|v| self.positions[v as usize].as_dvec3()))
            .collect();
        let h = f64::from(options.voxel_size);
        let grid = Grid::new(self, h, options.max_voxels, cancelled)?;
        let (inside, crossings) = grid.classify(&triangles)?;
        let mut mesh = grid.surface(&inside, &crossings)?;
        if options.adaptivity > 0.0 {
            mesh = mesh
                .decimated_to_distance(f64::from(options.adaptivity) * grid.h)
                .context("Adaptive simplification failed")?;
        }
        if options.transfer_weights && !self.attributes.weights.is_empty() {
            transfer_weights(self, &mut mesh);
        }
        mesh.validate()?;
        Ok(mesh)
    }
}

struct Grid<'a> {
    h: f64,
    /// Integer coordinate of the first grid vertex on each axis.
    low: [i64; 3],
    /// Grid vertex count per axis.
    n: [usize; 3],
    cancelled: &'a AtomicBool,
}

/// Sorted crossing coordinates of every grid line along one axis.
struct Crossings {
    offsets: Vec<u32>,
    values: Vec<f64>,
}

impl<'a> Grid<'a> {
    fn new(mesh: &Mesh, h: f64, budget: u64, cancelled: &'a AtomicBool) -> Result<Self> {
        let (min, max) = mesh.positions.iter().fold(
            (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(lo, hi), p| (lo.min(p.as_dvec3()), hi.max(p.as_dvec3())),
        );
        let mut dims = [0.0f64; 3];
        for axis in 0..3 {
            dims[axis] = ((max[axis] - min[axis]) / h).ceil() + 2.0 * PADDING as f64 + 2.0;
        }
        let total = dims[0] * dims[1] * dims[2];
        if !(total.is_finite() && total <= budget as f64) {
            let suggestion = h * (total / budget as f64).cbrt() * 1.05;
            bail!(
                "Voxel size {h} needs about {total:.0} voxels, more than the limit of {budget}; \
                 use a voxel size of at least {suggestion:.3e}"
            );
        }
        let mut low = [0i64; 3];
        let mut n = [0usize; 3];
        for axis in 0..3 {
            let first = (min[axis] / h).floor();
            let last = (max[axis] / h).ceil();
            ensure!(
                first.abs() < 1.0e15 && last.abs() < 1.0e15,
                "Voxel size is too small for the mesh's distance from the origin"
            );
            low[axis] = first as i64 - PADDING;
            n[axis] = (last as i64 + PADDING - low[axis] + 1) as usize;
        }
        Ok(Self {
            h,
            low,
            n,
            cancelled,
        })
    }

    /// Fails once the remesh is no longer wanted. Each loop over triangles,
    /// grid lines or layers asks as it goes.
    #[inline]
    fn wanted(&self) -> Result<()> {
        ensure!(!self.cancelled.load(Ordering::Relaxed), "Remesh cancelled");
        Ok(())
    }

    /// Coordinate of grid index `i` on `axis`, rounded to `f32` so the exact
    /// predicates see the same value as the output.
    #[inline]
    fn coord(&self, axis: usize, i: usize) -> f64 {
        (((self.low[axis] + i as i64) as f64) * self.h) as f32 as f64
    }

    #[inline]
    fn index(&self, x: usize, y: usize, z: usize) -> usize {
        x + self.n[0] * (y + self.n[1] * z)
    }

    /// Inside flags of every grid vertex, and the crossings of each axis.
    fn classify(&self, triangles: &[[DVec3; 3]]) -> Result<(Vec<bool>, [Crossings; 3])> {
        let count = self.n[0] * self.n[1] * self.n[2];
        // Low two bits count inside votes, the next two outside votes.
        let mut votes = vec![0u8; count];
        let mut all = Vec::with_capacity(3);
        let mut entries: Vec<(u32, f64, i8)> = Vec::new();
        for a in 0..3 {
            let (b, c) = ((a + 1) % 3, (a + 2) % 3);
            entries.clear();
            for triangle in triangles {
                self.wanted()?;
                let p = triangle.map(|v| DVec2::new(v[b], v[c]));
                let area = orient2d(p[0], p[1], p[2]);
                if area == 0.0 {
                    continue;
                }
                let sign = area.signum();
                let range = |axis: usize, lo: f64, hi: f64| {
                    let first = ((lo / self.h).floor() as i64 - self.low[axis] - 1).max(0);
                    let last = ((hi / self.h).ceil() as i64 - self.low[axis] + 1)
                        .min(self.n[axis] as i64 - 1);
                    first..=last.max(first - 1)
                };
                let (lo, hi) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
                let along = |weights: [f64; 3]| {
                    let x = weights[0] * triangle[0][a]
                        + weights[1] * triangle[1][a]
                        + weights[2] * triangle[2][a];
                    let (min, max) = triangle
                        .iter()
                        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                            (lo.min(v[a]), hi.max(v[a]))
                        });
                    x.clamp(min, max)
                };
                for k in range(c, lo.y, hi.y) {
                    for j in range(b, lo.x, hi.x) {
                        let q = DVec2::new(self.coord(b, j as usize), self.coord(c, k as usize));
                        let inside = (0..3).all(|i| orient_sos(p[i], p[(i + 1) % 3], q) == sign);
                        if !inside {
                            continue;
                        }
                        let weights = [
                            cross(p[1], p[2], q) / area,
                            cross(p[2], p[0], q) / area,
                            cross(p[0], p[1], q) / area,
                        ];
                        let line = j as usize + self.n[b] * k as usize;
                        entries.push((line as u32, along(weights), -(sign as i8)));
                    }
                }
                ensure!(
                    entries.len() <= CROSSING_LIMIT,
                    "Remesh would sample more than {CROSSING_LIMIT} surface crossings; \
                     use a larger voxel size"
                );
            }
            entries.sort_unstable_by(|x, y| x.0.cmp(&y.0).then(x.1.total_cmp(&y.1)));
            let lines = self.n[b] * self.n[c];
            let mut offsets = vec![0u32; lines + 1];
            for &(line, _, _) in &entries {
                offsets[line as usize + 1] += 1;
            }
            for i in 0..lines {
                offsets[i + 1] += offsets[i];
            }
            for line in 0..lines {
                self.wanted()?;
                let slice = &entries[offsets[line] as usize..offsets[line + 1] as usize];
                let total: i32 = slice.iter().map(|e| i32::from(e.2)).sum();
                let parity = if total == 0 {
                    false
                } else if slice.len().is_multiple_of(2) {
                    true
                } else {
                    continue; // An odd crossing count cannot vote.
                };
                let (j, k) = (line % self.n[b], line / self.n[b]);
                let mut index = [0usize; 3];
                index[b] = j;
                index[c] = k;
                let mut cursor = 0;
                let mut winding = 0i32;
                for i in 0..self.n[a] {
                    let at = self.coord(a, i);
                    while cursor < slice.len() && slice[cursor].1 < at {
                        winding += i32::from(slice[cursor].2);
                        cursor += 1;
                    }
                    let inside = if parity {
                        cursor % 2 == 1
                    } else {
                        winding != 0
                    };
                    index[a] = i;
                    let g = self.index(index[0], index[1], index[2]);
                    votes[g] += if inside { 1 } else { 4 };
                }
            }
            all.push(Crossings {
                offsets,
                values: entries.iter().map(|e| e.1).collect(),
            });
        }
        let inside = votes.iter().map(|&v| (v & 3) > (v >> 2)).collect();
        let mut all = all.into_iter();
        let (Some(x), Some(y), Some(z)) = (all.next(), all.next(), all.next()) else {
            bail!("Remesh lost a crossing table");
        };
        Ok((inside, [x, y, z]))
    }

    /// The surface crossing on the grid edge from vertex `at` along `axis`.
    fn edge_point(&self, crossings: &[Crossings; 3], axis: usize, at: [usize; 3]) -> DVec3 {
        let (b, c) = ((axis + 1) % 3, (axis + 2) % 3);
        let line = at[b] + self.n[b] * at[c];
        let table = &crossings[axis];
        let slice = &table.values[table.offsets[line] as usize..table.offsets[line + 1] as usize];
        let lo = self.coord(axis, at[axis]);
        let hi = self.coord(axis, at[axis] + 1);
        let start = slice.partition_point(|&x| x < lo);
        let end = slice.partition_point(|&x| x <= hi);
        let t = if start < end {
            slice[start..end].iter().sum::<f64>() / (end - start) as f64
        } else {
            0.5 * (lo + hi)
        };
        let mut point = DVec3::ZERO;
        point[axis] = t;
        point[b] = self.coord(b, at[b]);
        point[c] = self.coord(c, at[c]);
        point
    }

    /// Dual-contour the inside flags into a quad mesh.
    fn surface(&self, inside: &[bool], crossings: &[Crossings; 3]) -> Result<Mesh> {
        let table = component_table();
        let [nx, ny, nz] = self.n;
        let cell_id = |x: usize, y: usize, z: usize| (x + (nx - 1) * (y + (ny - 1) * z)) as u64;
        let mut cells: Vec<(u64, [u32; 12])> = Vec::new();
        let mut positions: Vec<Vec3> = Vec::new();
        for z in 0..nz - 1 {
            self.wanted()?;
            for y in 0..ny - 1 {
                for x in 0..nx - 1 {
                    let mut mask = 0usize;
                    for corner in 0..8 {
                        let g = self.index(
                            x + (corner & 1),
                            y + ((corner >> 1) & 1),
                            z + ((corner >> 2) & 1),
                        );
                        if inside[g] {
                            mask |= 1 << corner;
                        }
                    }
                    if mask == 0 || mask == 255 {
                        continue;
                    }
                    let mut slots = [u32::MAX; 12];
                    let centre = DVec3::new(
                        0.5 * (self.coord(0, x) + self.coord(0, x + 1)),
                        0.5 * (self.coord(1, y) + self.coord(1, y + 1)),
                        0.5 * (self.coord(2, z) + self.coord(2, z + 1)),
                    );
                    for &component in &table[mask] {
                        let mut sum = DVec3::ZERO;
                        let mut count = 0.0;
                        for edge in 0..12 {
                            if component & (1 << edge) == 0 {
                                continue;
                            }
                            let (corner, _) = edge_corners(edge);
                            let at = [
                                x + (corner & 1),
                                y + ((corner >> 1) & 1),
                                z + ((corner >> 2) & 1),
                            ];
                            sum += self.edge_point(crossings, edge / 4, at);
                            count += 1.0;
                        }
                        let mean = sum / count;
                        let point = centre + (mean - centre) * (1.0 - SHRINK);
                        ensure!(
                            positions.len() < ELEMENT_LIMIT,
                            "Remesh would exceed two million vertices; use a larger voxel size"
                        );
                        let vertex = positions.len() as u32;
                        positions.push(point.as_vec3());
                        for (edge, slot) in slots.iter_mut().enumerate() {
                            if component & (1 << edge) != 0 {
                                *slot = vertex;
                            }
                        }
                    }
                    cells.push((cell_id(x, y, z), slots));
                }
            }
        }
        if positions.is_empty() {
            bail!(
                "Remesh found no enclosed volume: the mesh must be closed and thicker than \
                 the voxel size"
            );
        }
        let lookup = |x: usize, y: usize, z: usize, edge: usize| -> Option<u32> {
            let id = cell_id(x, y, z);
            let found = cells.binary_search_by_key(&id, |c| c.0).ok()?;
            let vertex = cells[found].1[edge];
            (vertex != u32::MAX).then_some(vertex)
        };
        let mut faces: Vec<Vec<u32>> = Vec::new();
        for axis in 0..3 {
            for z in 1..nz - 1 {
                self.wanted()?;
                for y in 1..ny - 1 {
                    for x in 1..nx - 1 {
                        let mut next = [x, y, z];
                        next[axis] += 1;
                        if next[axis] >= self.n[axis] {
                            continue;
                        }
                        let here = inside[self.index(x, y, z)];
                        if here == inside[self.index(next[0], next[1], next[2])] {
                            continue;
                        }
                        let ring = match axis {
                            0 => [
                                lookup(x, y - 1, z - 1, 3),
                                lookup(x, y, z - 1, 2),
                                lookup(x, y, z, 0),
                                lookup(x, y - 1, z, 1),
                            ],
                            1 => [
                                lookup(x - 1, y, z - 1, 7),
                                lookup(x - 1, y, z, 5),
                                lookup(x, y, z, 4),
                                lookup(x, y, z - 1, 6),
                            ],
                            _ => [
                                lookup(x - 1, y - 1, z, 11),
                                lookup(x, y - 1, z, 10),
                                lookup(x, y, z, 8),
                                lookup(x - 1, y, z, 9),
                            ],
                        };
                        let (Some(a), Some(b), Some(c), Some(d)) =
                            (ring[0], ring[1], ring[2], ring[3])
                        else {
                            bail!("Remesh lost a surface cell");
                        };
                        let quad = if here { [a, b, c, d] } else { [d, c, b, a] };
                        ensure!(
                            faces.len() + 2 <= ELEMENT_LIMIT,
                            "Remesh would exceed two million faces; use a larger voxel size"
                        );
                        push_quad(&positions, &mut faces, quad)?;
                    }
                }
            }
        }
        Ok(Mesh::new(positions, faces))
    }
}

/// `(b - a) x (q - a)` in plain floating point, for barycentric weights.
#[inline]
fn cross(a: DVec2, b: DVec2, q: DVec2) -> f64 {
    (b - a).perp_dot(q - a)
}

/// The sign of `orient2d(a, b, q)` with `q` symbolically perturbed by
/// `(e, e^2)` for an infinitesimal `e`, so it is never zero for `a != b`.
fn orient_sos(a: DVec2, b: DVec2, q: DVec2) -> f64 {
    let value = orient2d(a, b, q);
    if value != 0.0 {
        value.signum()
    } else if a.y != b.y {
        (a.y - b.y).signum()
    } else {
        (b.x - a.x).signum()
    }
}

/// Corner indices `(low, high)` of a cube edge. Corner `c` has offsets
/// `(c & 1, c >> 1 & 1, c >> 2 & 1)`; edges 0-3 run along x, 4-7 along y and
/// 8-11 along z.
fn edge_corners(edge: usize) -> (usize, usize) {
    let (low, high) = (edge & 1, (edge >> 1) & 1);
    match edge / 4 {
        0 => {
            let corner = (low << 1) | (high << 2);
            (corner, corner | 1)
        }
        1 => {
            let corner = low | (high << 2);
            (corner, corner | 2)
        }
        _ => {
            let corner = low | (high << 1);
            (corner, corner | 4)
        }
    }
}

/// The cube edge joining two corners that differ along one axis.
fn edge_between(a: usize, b: usize) -> usize {
    let low = a & b;
    match a ^ b {
        1 => ((low >> 1) & 1) + 2 * ((low >> 2) & 1),
        2 => 4 + (low & 1) + 2 * ((low >> 2) & 1),
        _ => 8 + (low & 1) + 2 * ((low >> 1) & 1),
    }
}

/// For each of the 256 inside-corner masks, the separate surface sheets in
/// a cell as bit sets of the cube edges they cross.
fn component_table() -> Vec<Vec<u16>> {
    let mut faces = Vec::with_capacity(6);
    for axis in 0..3 {
        let (p, q) = ((axis + 1) % 3, (axis + 2) % 3);
        for side in 0..2 {
            let corners = [(0, 0), (1, 0), (1, 1), (0, 1)]
                .map(|(dp, dq)| (side << axis) | (dp << p) | (dq << q));
            let edges = [0, 1, 2, 3].map(|k| edge_between(corners[k], corners[(k + 1) % 4]));
            faces.push((corners, edges));
        }
    }
    (0..256usize)
        .map(|mask| {
            let inside = |corner: usize| mask & (1 << corner) != 0;
            let changes: Vec<bool> = (0..12)
                .map(|edge| {
                    let (a, b) = edge_corners(edge);
                    inside(a) != inside(b)
                })
                .collect();
            let mut parent: Vec<usize> = (0..12).collect();
            fn root(parent: &mut [usize], mut x: usize) -> usize {
                while parent[x] != x {
                    x = parent[x];
                }
                x
            }
            let mut join = |a: usize, b: usize| {
                let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
                parent[ra] = rb;
            };
            for (corners, edges) in &faces {
                let crossing: Vec<usize> = (0..4).filter(|&k| changes[edges[k]]).collect();
                match crossing.len() {
                    2 => join(edges[crossing[0]], edges[crossing[1]]),
                    4 => {
                        // Keep the two inside corners apart.
                        if inside(corners[0]) {
                            join(edges[3], edges[0]);
                            join(edges[1], edges[2]);
                        } else {
                            join(edges[0], edges[1]);
                            join(edges[2], edges[3]);
                        }
                    }
                    _ => {}
                }
            }
            let mut components: Vec<(usize, u16)> = Vec::new();
            for edge in (0..12).filter(|&e| changes[e]) {
                let r = root(&mut parent, edge);
                match components.iter_mut().find(|(root, _)| *root == r) {
                    Some((_, bits)) => *bits |= 1 << edge,
                    None => components.push((r, 1 << edge)),
                }
            }
            components.into_iter().map(|(_, bits)| bits).collect()
        })
        .collect()
}

/// Add a quad, or two triangles when the quad would not pass validation.
fn push_quad(positions: &[Vec3], faces: &mut Vec<Vec<u32>>, quad: [u32; 4]) -> Result<()> {
    if face_is_valid(positions, &quad) {
        faces.push(quad.to_vec());
        return Ok(());
    }
    for [first, second] in [
        [[quad[0], quad[1], quad[2]], [quad[0], quad[2], quad[3]]],
        [[quad[0], quad[1], quad[3]], [quad[1], quad[2], quad[3]]],
    ] {
        if face_is_valid(positions, &first) && face_is_valid(positions, &second) {
            faces.push(first.to_vec());
            faces.push(second.to_vec());
            return Ok(());
        }
    }
    bail!("Remesh produced a degenerate face; try a slightly different voxel size")
}

/// Whether one face would pass [`Mesh::validate`]. A cheap convexity test
/// accepts ordinary faces; anything else is checked by the validator itself.
pub(crate) fn face_is_valid(positions: &[Vec3], face: &[u32]) -> bool {
    let normal = crate::mesh::polygon_normal(positions, face);
    if !crate::mesh::spans_area(positions, face, normal) {
        return false;
    }
    if face.len() == 3 {
        // The validator only adds a projected duplicate-point check, which a
        // non-degenerate triangle cannot fail; confirm the rare edge cases.
        let n = normal.abs();
        if n.max_element() * n.max_element() > 1.0e-18 {
            return true;
        }
    } else if convex_face(positions, face, normal) {
        return true;
    }
    let local: Vec<Vec3> = face.iter().map(|&v| positions[v as usize]).collect();
    Mesh::new(local, vec![(0..face.len() as u32).collect()])
        .validate()
        .is_ok()
}

/// Strictly convex, with margin, in the validator's projection.
fn convex_face(positions: &[Vec3], face: &[u32], normal: Vec3) -> bool {
    let n = normal.abs();
    let axis = if n.x >= n.y && n.x >= n.z {
        0
    } else if n.y >= n.z {
        1
    } else {
        2
    };
    let origin = positions[face[0] as usize];
    let points: Vec<[f64; 2]> = face
        .iter()
        .map(|&v| {
            let p = positions[v as usize] - origin;
            let q = match axis {
                0 => [p.y, p.z],
                1 => [p.z, p.x],
                _ => [p.x, p.y],
            };
            [f64::from(q[0]), f64::from(q[1])]
        })
        .collect();
    let count = points.len();
    let mut sign = 0.0;
    for i in 0..count {
        let (a, b, c) = (
            points[(i + count - 1) % count],
            points[i],
            points[(i + 1) % count],
        );
        let turn = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if turn.abs() <= 1.0e-12 {
            return false;
        }
        if sign == 0.0 {
            sign = turn.signum();
        } else if turn.signum() != sign {
            return false;
        }
    }
    true
}

/// Copy weight layers from the nearest source vertex to each new vertex.
fn transfer_weights(source: &Mesh, mesh: &mut Mesh) {
    let mut order: Vec<u32> = (0..source.positions.len() as u32).collect();
    build_kd(&mut order, &source.positions, 0);
    let nearest: Vec<u32> = mesh
        .positions
        .iter()
        .map(|&q| {
            let mut best = (f32::INFINITY, 0u32);
            nearest_kd(&order, &source.positions, q, 0, &mut best);
            best.1
        })
        .collect();
    mesh.attributes.weights = source
        .attributes
        .weights
        .iter()
        .map(|layer| WeightLayer {
            name: layer.name.clone(),
            weights: nearest
                .iter()
                .map(|&v| layer.weights.get(v as usize).copied().unwrap_or(0.0))
                .collect(),
        })
        .collect();
}

/// Arrange `order` as an implicit balanced kd-tree (median split, axes in
/// turn).
fn build_kd(order: &mut [u32], points: &[Vec3], depth: usize) {
    if order.len() <= 1 {
        return;
    }
    let axis = depth % 3;
    let mid = order.len() / 2;
    order.select_nth_unstable_by(mid, |a, b| {
        points[*a as usize][axis].total_cmp(&points[*b as usize][axis])
    });
    let (left, right) = order.split_at_mut(mid);
    build_kd(left, points, depth + 1);
    build_kd(&mut right[1..], points, depth + 1);
}

fn nearest_kd(order: &[u32], points: &[Vec3], q: Vec3, depth: usize, best: &mut (f32, u32)) {
    if order.is_empty() {
        return;
    }
    let mid = order.len() / 2;
    let p = points[order[mid] as usize];
    let distance = p.distance_squared(q);
    if distance < best.0 {
        *best = (distance, order[mid]);
    }
    let axis = depth % 3;
    let offset = q[axis] - p[axis];
    let (near, far) = if offset < 0.0 {
        (&order[..mid], &order[mid + 1..])
    } else {
        (&order[mid + 1..], &order[..mid])
    };
    nearest_kd(near, points, q, depth + 1, best);
    if offset * offset < best.0 {
        nearest_kd(far, points, q, depth + 1, best);
    }
}
