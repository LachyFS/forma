//! UV unwrapping: islands and seams, conformal (LSCM) and angle based (ABF++)
//! unwrapping, Smart UV Project, cube, cylinder and sphere projections, and
//! island packing.
//!
//! Every operator here writes into the mesh's active UV map, creating one
//! named "UVMap" when the mesh has none. Operators only change the corners of
//! their target faces (an empty face set targets every face); other faces keep
//! their UVs, and positions, topology, weights and edge flags are never
//! touched (except [`Mesh::seams_from_islands`], which adds seams). Operators
//! are transactional: on any error the mesh is unchanged.
//!
//! Unwrapping works per *chart*: faces connected through manifold,
//! consistently wound edges that are not marked as seams
//! ([`Mesh::seam_charts`]). Each chart is made a topological disc (closed
//! charts and charts with handles are cut automatically), n-gons are
//! triangulated internally for the solve, and the solved UVs are stored per
//! original face corner. A chart never folds over itself: when the requested
//! solver leaves flipped triangles the chart falls back to LSCM and finally to
//! a convex (Tutte) embedding, which is injective for discs.
//!
//! Islands are faces connected through edges whose UVs match on both sides
//! ([`Mesh::uv_islands`]). Packing moves, rotates and scales islands into the
//! unit square.
use crate::{
    Mesh, MeshTopology,
    attributes::{MAX_UV_COORDINATE, reset_face_uvs},
};
use anyhow::{Result, ensure};
use glam::Vec2;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod abf;
mod chart;
mod islands;
mod lscm;
mod metrics;
mod pack;
mod project;
mod sparse;
mod unwrap;

/// Two corner UVs closer than this (per component) count as connected.
pub(crate) const UV_CONNECT_LIMIT: f32 = 1.0e-5;
/// Largest vertex or face count an operator may produce or process.
pub(crate) const GEOMETRY_LIMIT: usize = 2_000_000;

/// The flattening algorithm used by [`Mesh::unwrap`] (Blender: Unwrap >
/// Method).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnwrapMethod {
    /// Angle Based Flattening (ABF++): solves for the planar triangle angles
    /// closest to the 3D angles with a bounded Newton iteration, then lays
    /// the triangles out from those angles with a least squares step. Lower
    /// angle and area distortion than LSCM on curved charts. Falls back to
    /// LSCM when the Newton iteration does not converge. Blender's default.
    #[default]
    AngleBased,
    /// Least Squares Conformal Maps: minimizes the conformal (angle)
    /// distortion of every triangle with two vertices pinned. Faster than
    /// ABF and exact for developable charts.
    Conformal,
}

/// Options for [`Mesh::unwrap`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnwrapOptions {
    /// Flattening algorithm.
    pub method: UnwrapMethod,
    /// Virtually fill holes in a chart for the solve so their outline keeps
    /// its shape (Blender: Fill Holes). The fill is never stored.
    pub fill_holes: bool,
    /// Compensate for a non-square texture: U is divided by
    /// [`Self::aspect_ratio`] so texels stay square (Blender: Correct Aspect).
    pub correct_aspect: bool,
    /// Texture width divided by height, used when `correct_aspect` is set.
    pub aspect_ratio: f32,
    /// Space between packed islands, as a fraction of the unit square
    /// (Blender: Margin).
    pub margin: f32,
    /// Pack the charts into the unit square after unwrapping, rotating them
    /// to their tightest fit. Without packing every chart is still rotated to
    /// its minimum-area bounding rectangle and placed with its lower left
    /// corner at the origin (charts overlap), keeping their relative texel
    /// density, scaled so the largest chart fits the unit square.
    pub pack: bool,
    /// Most Newton iterations of the angle based solver (1 to 1000).
    pub iterations: u32,
}

impl Default for UnwrapOptions {
    fn default() -> Self {
        Self {
            method: UnwrapMethod::AngleBased,
            fill_holes: true,
            correct_aspect: true,
            aspect_ratio: 1.0,
            margin: 0.001,
            pack: true,
            iterations: 20,
        }
    }
}

/// Which solver produced a chart's UVs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartSolver {
    /// Angle based flattening (ABF++) followed by the least squares layout.
    AngleBased,
    /// Least squares conformal map from the 3D angles.
    Conformal,
    /// Convex (Tutte) embedding with mean value weights and the boundary on a
    /// circle: the fallback when the other solvers fold the chart.
    Convex,
    /// Planar projection (Smart UV Project).
    Projection,
}

/// Quality figures for one chart (one UV island) of an unwrap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartReport {
    /// Mesh faces in the chart, ascending.
    pub faces: Vec<usize>,
    /// Solver that produced the stored UVs.
    pub solver: ChartSolver,
    /// Triangles used for the solve (n-gons are triangulated internally).
    pub triangles: usize,
    /// Triangles whose UV winding is reversed (folded over).
    pub flipped: usize,
    /// Holes filled virtually for the solve.
    pub holes_filled: usize,
    /// Edges cut automatically to turn a closed chart, or a chart with
    /// handles, into a disc.
    pub cut_edges: usize,
    /// Iterations of the final solver (Newton steps for angle based, conjugate
    /// gradient steps otherwise; 0 for projections).
    pub iterations: usize,
    /// Mean absolute difference between UV and 3D triangle angles, radians.
    pub angle_distortion_mean: f32,
    /// Largest absolute difference between UV and 3D triangle angles, radians.
    pub angle_distortion_max: f32,
    /// Area-weighted mean of each triangle's relative area stretch
    /// `max(r, 1/r)`, where `r` compares its share of the chart's UV area with
    /// its share of the chart's 3D area. 1 means no area distortion.
    pub area_distortion_mean: f32,
    /// Largest relative area stretch `max(r, 1/r)` of any triangle.
    pub area_distortion_max: f32,
}

/// Result of [`Mesh::unwrap`] and [`Mesh::smart_uv_project`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnwrapReport {
    /// One entry per chart, ordered by smallest face index.
    pub charts: Vec<ChartReport>,
}

impl UnwrapReport {
    /// Total flipped triangles over all charts.
    pub fn flipped(&self) -> usize {
        self.charts.iter().map(|chart| chart.flipped).sum()
    }
}

/// Options for [`Mesh::smart_uv_project`] (Blender: Smart UV Project).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartProjectOptions {
    /// Faces whose normals differ by less than this angle (radians) share a
    /// projection direction. 1 to 89 degrees; Blender's default is 66.
    pub angle_limit: f32,
    /// Space between packed islands, as a fraction of the unit square.
    pub island_margin: f32,
    /// How much face area (0) versus face count (1) steers the projection
    /// directions, 0 to 1 (Blender: Area Weight).
    pub area_weight: f32,
    /// Divide U by [`Self::aspect_ratio`] so texels stay square.
    pub correct_aspect: bool,
    /// Texture width divided by height, used when `correct_aspect` is set.
    pub aspect_ratio: f32,
    /// Stretch the packed result to fill the unit square in both directions.
    pub scale_to_bounds: bool,
}

impl Default for SmartProjectOptions {
    fn default() -> Self {
        Self {
            angle_limit: 66f32.to_radians(),
            island_margin: 0.0,
            area_weight: 0.0,
            correct_aspect: true,
            aspect_ratio: 1.0,
            scale_to_bounds: false,
        }
    }
}

/// Options for [`Mesh::pack_uv_islands`] (Blender: Pack Islands).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PackOptions {
    /// Space between islands, as a fraction of the unit square. Islands also
    /// keep half this distance from the square's border.
    pub margin: f32,
    /// Rotate each island to its minimum-area bounding rectangle (lying
    /// landscape) before packing.
    pub rotate: bool,
    /// Scale all islands by one common factor so they fill the unit square,
    /// keeping their relative texel density. Without scaling islands keep
    /// their size and may extend past the square.
    pub scale: bool,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            margin: 0.001,
            rotate: true,
            scale: true,
        }
    }
}

/// An object-space axis, used as the polar axis of cylinder and sphere
/// projections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionAxis {
    /// The object's X axis.
    X,
    /// The object's Y axis: up in Supersolid's +Y-up coordinates (Blender's
    /// Z-up projections correspond to this).
    #[default]
    Y,
    /// The object's Z axis.
    Z,
}

/// Options for [`Mesh::cube_project`] (Blender: Cube Projection).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CubeProjectOptions {
    /// Size of the projection cube: a face this wide fills the unit square.
    pub cube_size: f32,
    /// Divide U by [`Self::aspect_ratio`] (about the square's center) so
    /// texels stay square.
    pub correct_aspect: bool,
    /// Texture width divided by height, used when `correct_aspect` is set.
    pub aspect_ratio: f32,
    /// Clamp the result to the unit square.
    pub clip_to_bounds: bool,
    /// Stretch the result to fill the unit square (takes precedence over
    /// clipping).
    pub scale_to_bounds: bool,
}

impl Default for CubeProjectOptions {
    fn default() -> Self {
        Self {
            cube_size: 2.0,
            correct_aspect: true,
            aspect_ratio: 1.0,
            clip_to_bounds: false,
            scale_to_bounds: false,
        }
    }
}

/// Options for [`Mesh::cylinder_project`] and [`Mesh::sphere_project`]
/// (Blender: Cylinder Projection and Sphere Projection, aligned to the
/// object).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WrapProjectOptions {
    /// Polar axis of the projection, through the center of the target
    /// faces' bounding box.
    pub axis: ProjectionAxis,
    /// Cylinder radius: V spans `-radius..radius` along the axis. Ignored by
    /// the sphere projection.
    pub radius: f32,
    /// Divide U by [`Self::aspect_ratio`] (about the square's center) so
    /// texels stay square.
    pub correct_aspect: bool,
    /// Texture width divided by height, used when `correct_aspect` is set.
    pub aspect_ratio: f32,
    /// Clamp the result to the unit square.
    pub clip_to_bounds: bool,
    /// Stretch the result to fill the unit square (takes precedence over
    /// clipping).
    pub scale_to_bounds: bool,
}

impl Default for WrapProjectOptions {
    fn default() -> Self {
        Self {
            axis: ProjectionAxis::Y,
            radius: 1.0,
            correct_aspect: true,
            aspect_ratio: 1.0,
            clip_to_bounds: false,
            scale_to_bounds: false,
        }
    }
}

/// Target faces of an operator: all faces for an empty set, else the set
/// (rejecting indices that do not exist).
pub(crate) fn target_faces(mesh: &Mesh, faces: &BTreeSet<usize>) -> Result<Vec<usize>> {
    if faces.is_empty() {
        return Ok((0..mesh.faces.len()).collect());
    }
    ensure!(
        faces.iter().all(|&face| face < mesh.faces.len()),
        "Face selection contains a face that does not exist"
    );
    Ok(faces.iter().copied().collect())
}

/// Target faces of a read-only query: all faces for an empty set, else the
/// existing faces of the set.
pub(crate) fn query_faces(mesh: &Mesh, faces: &BTreeSet<usize>) -> Vec<bool> {
    let mut mask = vec![faces.is_empty(); mesh.faces.len()];
    for &face in faces {
        if let Some(slot) = mask.get_mut(face) {
            *slot = true;
        }
    }
    mask
}

pub(crate) fn check_aspect(correct: bool, aspect: f32) -> Result<()> {
    ensure!(
        !correct || (aspect.is_finite() && (1.0e-3..=1.0e3).contains(&aspect)),
        "Aspect ratio must be between 0.001 and 1000"
    );
    Ok(())
}

pub(crate) fn check_margin(margin: f32) -> Result<()> {
    ensure!(
        margin.is_finite() && (0.0..1.0).contains(&margin),
        "Island margin must be at least 0 and less than 1"
    );
    Ok(())
}

/// A working copy of the active UV map. Operators edit it and then
/// [`UvWork::commit`] it, so a failed operator leaves the mesh untouched.
pub(crate) struct UvWork {
    pub uvs: Vec<Vec<Vec2>>,
    create: bool,
}

impl UvWork {
    /// The active map's UVs, or unit-square UVs per face (what a new map
    /// starts with) when the mesh has no UV map.
    pub fn new(mesh: &Mesh) -> Self {
        match mesh.active_uv_map() {
            Some(map) => Self {
                uvs: map.uvs.clone(),
                create: false,
            },
            None => Self {
                uvs: mesh
                    .faces
                    .iter()
                    .map(|face| reset_face_uvs(face.len()))
                    .collect(),
                create: true,
            },
        }
    }

    /// Store the UVs in the active map, creating "UVMap" if needed. Fails
    /// without changing the mesh when a coordinate is not finite or out of
    /// range.
    pub fn commit(self, mesh: &mut Mesh) -> Result<()> {
        ensure!(
            self.uvs.len() == mesh.faces.len()
                && self
                    .uvs
                    .iter()
                    .zip(&mesh.faces)
                    .all(|(uvs, face)| uvs.len() == face.len()),
            "UV map does not match the mesh"
        );
        ensure!(
            self.uvs
                .iter()
                .flatten()
                .all(|uv| uv.is_finite() && uv.abs().max_element() <= MAX_UV_COORDINATE),
            "UV unwrap produced a non-finite or out-of-range coordinate"
        );
        if self.create {
            mesh.add_uv_map("UVMap")?;
        }
        let index = mesh.attributes.active_uv_map;
        let map = mesh
            .attributes
            .uv_maps
            .get_mut(index)
            .ok_or_else(|| anyhow::anyhow!("Mesh has no active UV map"))?;
        map.uvs = self.uvs;
        Ok(())
    }
}

/// Per-edge seam flags of a topology.
pub(crate) fn edge_seams(mesh: &Mesh, topology: &MeshTopology) -> Vec<bool> {
    if mesh.attributes.seams.is_empty() {
        return vec![false; topology.edge_count()];
    }
    topology
        .edges()
        .iter()
        .map(|edge| mesh.attributes.seams.contains(edge))
        .collect()
}

/// For each edge, the corner on the other side when the edge joins exactly
/// two faces of `mask` with opposite winding and is not cut: the corner pair
/// that can be glued in UV space. `u32::MAX` otherwise.
pub(crate) fn glue_partners(topology: &MeshTopology, mask: &[bool], cut: &[bool]) -> Vec<[u32; 2]> {
    (0..topology.edge_count())
        .map(|edge| {
            let corners = topology.edge_corners(edge);
            if corners.len() != 2 || cut.get(edge).copied().unwrap_or(false) {
                return [u32::MAX; 2];
            }
            let (a, b) = (corners[0] as usize, corners[1] as usize);
            let (fa, fb) = (topology.corner_face(a), topology.corner_face(b));
            let opposite = topology.corner_vertex(a)
                == topology.corner_vertex(topology.next_corner(b))
                && topology.corner_vertex(b) == topology.corner_vertex(topology.next_corner(a));
            if fa == fb || !mask[fa] || !mask[fb] || !opposite {
                return [u32::MAX; 2];
            }
            [a as u32, b as u32]
        })
        .collect()
}

/// Disjoint-set forest with path halving and union by index (deterministic).
pub(crate) struct UnionFind {
    parent: Vec<u32>,
}

impl UnionFind {
    pub fn new(count: usize) -> Self {
        Self {
            parent: (0..count as u32).collect(),
        }
    }

    pub fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] as usize != x {
            let grand = self.parent[self.parent[x] as usize];
            self.parent[x] = grand;
            x = grand as usize;
        }
        x
    }

    /// Join the sets of `a` and `b`; the smaller root index wins.
    pub fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            let (low, high) = if ra < rb { (ra, rb) } else { (rb, ra) };
            self.parent[high] = low as u32;
        }
    }
}

/// Group the members of `mask` by their union-find root: groups ordered by
/// smallest member, members ascending.
pub(crate) fn collect_groups(sets: &mut UnionFind, mask: &[bool]) -> Vec<Vec<usize>> {
    let mut slot = vec![u32::MAX; mask.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, &member) in mask.iter().enumerate() {
        if !member {
            continue;
        }
        let root = sets.find(index);
        if slot[root] == u32::MAX {
            slot[root] = groups.len() as u32;
            groups.push(Vec::new());
        }
        groups[slot[root] as usize].push(index);
    }
    groups
}
