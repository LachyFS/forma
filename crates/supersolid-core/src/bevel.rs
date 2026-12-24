//! General bevel: Blender's Bevel operator (and the core of its Bevel
//! modifier) for polygon meshes.
//!
//! [`Mesh::bevel`] replaces selected edges, or selected vertices, with new
//! faces whose cross-section follows a superellipse profile. It handles any
//! subset of edges (one edge, chains, loops, every edge), convex and concave
//! (reflex) edges, boundary edges of open meshes, triangles and n-gons.
//!
//! # Construction
//!
//! Around every vertex touched by the bevel the faces and edges are ordered
//! into a fan. New boundary vertices (Blender's BoundVerts) replace the
//! vertex:
//!
//! - between two beveled edges of one face, where their offset lines meet;
//! - between beveled edges separated by one unbeveled edge, on that edge
//!   (Loop Slide), or where the offset lines come closest otherwise;
//! - beside the only beveled edge at a vertex, sliding along its two
//!   neighbouring edges, while any further edges slide by the width;
//! - diagonals inside a flat face (as in triangulated meshes) do not count
//!   as neighbours, so the bevel is as even as on the whole face;
//! - at a boundary vertex, sliding along the boundary edges, with further
//!   edges (and the open side of a beveled boundary edge) kept at the
//!   original vertex so the open boundary keeps its shape.
//!
//! Each beveled edge becomes a strip of `segments` quads between its two
//! end profiles. Where two strips meet they share one averaged profile;
//! where a strip ends at a vertex with three edges, the face opposite it
//! takes the profile; where three or more beveled edges meet, a corner patch
//! (Blender's vertex mesh in "patch" style) fills the hole, with a polygon or
//! triangle fan for irregular holes. Faces around a beveled vertex stay one
//! polygon and gain the new vertices.
//!
//! # Attributes
//!
//! Modified faces re-interpolate their UVs at the new corner positions
//! (mean value coordinates in the original face), so textures stay in
//! place. Strip corners interpolate the face on their side of the strip
//! (Blender's choice: the middle face of an odd strip takes each half from
//! its own side, or both halves from one side across a UV seam). Patch
//! corners interpolate the face around their quadrant's boundary vertex.
//! Weights follow each vertex's position along edges, inside faces and
//! across profiles. Seam and sharp flags stay on the remaining parts of
//! unbeveled edges and on the open side of a beveled boundary edge (which
//! is the original edge); a beveled edge's own flags are dropped, so they
//! never spread across the strip.
//!
//! # Limits
//!
//! Only sharp miters are built. A beveled vertex must have one manifold,
//! consistently oriented fan of faces. Widths that make offsets collide are
//! clamped (Clamp Overlap, stopping 1% short of the collision) or rejected.
//! A face turning over counts as a collision. A clamped result that still
//! folds over (possible where the width dwarfs the faces) is retried at half
//! the width, up to six times; anything still invalid is rejected. A
//! vertex bevel with several segments and a shape near 1 squeezes its corner
//! faces flat and fails with advice to lower the shape. Corner patches are
//! exact superellipsoid octants where three beveled edges share one profile
//! centre (a cube corner); other corners use a Coons patch. Output is
//! limited to two million vertices and faces.
use crate::{FxHashMap, Mesh, MeshSelection, MeshTopology};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod assemble;
mod fan;
mod layout;
mod patch;
mod profile;

/// Most profile segments a bevel may use.
pub const MAX_BEVEL_SEGMENTS: u32 = 64;

const GEOMETRY_LIMIT: usize = 2_000_000;
/// Widths within this fraction of a collision count as colliding.
const COLLISION_TOLERANCE: f64 = 1.0e-4;
/// Clamp Overlap stops this fraction short of the collision, so collapsing
/// faces keep a visible size instead of becoming degenerate.
const CLAMP_MARGIN: f64 = 0.01;
/// How many times Clamp Overlap halves the width when the clamped result
/// still folds over before giving up.
const CLAMP_RETRIES: u32 = 6;

/// What a bevel replaces (Blender's "Affect").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BevelAffect {
    /// Bevel the selected edges.
    #[default]
    Edges,
    /// Bevel the selected vertices: each corner is cut off (rounded with
    /// more segments) at the width along every edge.
    Vertices,
}

/// How the bevel width is measured (Blender's "Width Type").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BevelWidthMode {
    /// Distance from the original edge to each new edge, measured in each
    /// face. Vertex bevels: distance along each edge.
    #[default]
    Offset,
    /// Distance between the two new edges of a strip (its chord). Vertex
    /// bevels and boundary edges: as Offset.
    Width,
    /// Perpendicular distance from the original edge to the strip's chord.
    /// Vertex bevels and boundary edges: as Offset.
    Depth,
    /// Percentage (0 to 100) of the neighbouring edges' lengths at which the
    /// new vertices sit. Vertex bevels: percentage of each edge's length.
    Percent,
}

/// Shape of a miter where beveled edges meet at a reflex angle (Blender's
/// "Outer Miter" / "Inner Miter").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BevelMiter {
    /// Offset lines meet in a sharp point. The only supported style.
    #[default]
    Sharp,
    /// Blender's patch miter. Not supported yet: rejected.
    Patch,
    /// Blender's arc miter. Not supported yet: rejected.
    Arc,
}

/// Options for [`Mesh::bevel`] and [`Mesh::beveled`]. Defaults match
/// Blender's Bevel modifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BevelOptions {
    /// Bevel edges or vertices.
    pub affect: BevelAffect,
    /// Bevel size, in mesh units (a percentage for
    /// [`BevelWidthMode::Percent`]). Must be positive.
    pub width: f32,
    /// How `width` is measured.
    pub width_mode: BevelWidthMode,
    /// Number of faces across each strip, `1..=64`.
    pub segments: u32,
    /// Profile shape in `[0, 1]` (Blender's "Shape"): 0.5 is a circular arc
    /// on right-angled edges, 0.25 a straight chamfer, values above bulge
    /// out towards the original edge (1 rebuilds it), values below curve in.
    pub profile: f32,
    /// Shrink the width (uniformly, like Blender) so offsets never pass a
    /// neighbouring vertex or each other, stopping 1% short of the first
    /// collision. Without it such widths fail with an error.
    pub clamp_overlap: bool,
    /// Keep new vertices on the unbeveled edge between two beveled edges
    /// (Blender's "Loop Slide") instead of offsetting them evenly.
    pub loop_slide: bool,
    /// Miter on the outside of reflex corners. Only `Sharp` is supported.
    pub miter_outer: BevelMiter,
    /// Miter on the inside of reflex corners. Only `Sharp` is supported.
    pub miter_inner: BevelMiter,
}

impl Default for BevelOptions {
    fn default() -> Self {
        Self {
            affect: BevelAffect::Edges,
            width: 0.1,
            width_mode: BevelWidthMode::Offset,
            segments: 1,
            profile: 0.5,
            clamp_overlap: true,
            loop_slide: true,
            miter_outer: BevelMiter::Sharp,
            miter_inner: BevelMiter::Sharp,
        }
    }
}

impl BevelOptions {
    pub(crate) fn check(&self) -> Result<()> {
        ensure!(
            self.width.is_finite() && self.width > 0.0,
            "Bevel width must be a positive number"
        );
        ensure!(
            self.width_mode != BevelWidthMode::Percent || self.width <= 100.0,
            "Bevel percentage must be at most 100"
        );
        ensure!(
            (1..=MAX_BEVEL_SEGMENTS).contains(&self.segments),
            "Bevel segments must be between 1 and {MAX_BEVEL_SEGMENTS}"
        );
        ensure!(
            self.profile.is_finite() && (0.0..=1.0).contains(&self.profile),
            "Bevel profile shape must be between 0 and 1"
        );
        ensure!(
            self.miter_outer == BevelMiter::Sharp && self.miter_inner == BevelMiter::Sharp,
            "Only sharp bevel miters are supported"
        );
        Ok(())
    }
}

/// What to bevel, resolved against the mesh.
enum Target {
    /// Topology edge indices.
    Edges(Vec<usize>),
    Vertices(Vec<u32>),
}

impl Mesh {
    /// Bevel the selected edges (`selection.edges`, in
    /// [`BevelAffect::Edges`] mode; edges of selected faces are not implied)
    /// or the selected vertices (`selection.vertices`, in
    /// [`BevelAffect::Vertices`] mode). Blender's Bevel operator (Ctrl+B,
    /// Ctrl+Shift+B), with sharp miters. Selected loose vertices (in no
    /// face) are skipped, and loose vertices elsewhere are kept.
    ///
    /// Returns the new faces, plus all new vertices and the edges between
    /// them, flushed down so the selection works in every select mode. On
    /// error the mesh is unchanged: empty or invalid selections, invalid
    /// options, non-manifold or inconsistently wound faces around a beveled
    /// vertex, widths whose offsets overlap without `clamp_overlap`, results
    /// that would be invalid, and output past two million vertices or faces.
    pub fn bevel(
        &mut self,
        selection: &MeshSelection,
        options: &BevelOptions,
    ) -> Result<MeshSelection> {
        options.check()?;
        let target = match options.affect {
            BevelAffect::Edges => {
                ensure!(!selection.edges.is_empty(), "Select edges to bevel");
                Target::Edges(resolve_edges(self, &selection.edges)?)
            }
            BevelAffect::Vertices => {
                ensure!(!selection.vertices.is_empty(), "Select vertices to bevel");
                let count = self.positions.len() as u32;
                ensure!(
                    selection.vertices.iter().all(|&v| v < count),
                    "Selection contains a vertex that is not part of the mesh"
                );
                // Loose vertices have no edges to bevel along: skip them.
                let mut on_faces = vec![false; self.positions.len()];
                for &v in self.faces.iter().flatten() {
                    if let Some(slot) = on_faces.get_mut(v as usize) {
                        *slot = true;
                    }
                }
                let vertices: Vec<u32> = selection
                    .vertices
                    .iter()
                    .copied()
                    .filter(|&v| on_faces[v as usize])
                    .collect();
                ensure!(!vertices.is_empty(), "Select vertices of faces to bevel");
                Target::Vertices(vertices)
            }
        };
        let output = run(self, &target, options)?;
        *self = output.mesh;
        Ok(output.selection)
    }

    /// The mesh with `edges` beveled (or, in [`BevelAffect::Vertices`] mode,
    /// their endpoints), for the Bevel modifier. An empty edge set returns
    /// an unchanged copy. Fails like [`Mesh::bevel`].
    pub fn beveled(&self, edges: &BTreeSet<[u32; 2]>, options: &BevelOptions) -> Result<Mesh> {
        options.check()?;
        self.validate()?;
        if edges.is_empty() {
            return Ok(self.clone());
        }
        let resolved = resolve_edges(self, edges)?;
        let target = match options.affect {
            BevelAffect::Edges => Target::Edges(resolved),
            BevelAffect::Vertices => Target::Vertices(
                edges
                    .iter()
                    .flatten()
                    .copied()
                    .collect::<BTreeSet<u32>>()
                    .into_iter()
                    .collect(),
            ),
        };
        Ok(run(self, &target, options)?.mesh)
    }

    /// Manifold edges whose faces meet at more than `angle_limit_radians`
    /// (the angle between their normals; 0 for flat), sorted. Blender's
    /// Bevel modifier "Angle" limit method. Boundary and non-manifold edges
    /// are never included.
    pub fn edges_above_angle(&self, angle_limit_radians: f32) -> BTreeSet<[u32; 2]> {
        let topology = MeshTopology::new(self);
        let normals: Vec<glam::DVec3> = (0..self.faces.len())
            .map(|face| fan::face_normal(self, face))
            .collect();
        let limit = f64::from(angle_limit_radians);
        let mut edges = BTreeSet::new();
        for edge in 0..topology.edge_count() {
            if !topology.is_manifold_edge(edge) {
                continue;
            }
            let uses = topology.edge_corners(edge);
            let (c0, c1) = (uses[0] as usize, uses[1] as usize);
            let n0 = normals[topology.corner_face(c0)];
            let mut n1 = normals[topology.corner_face(c1)];
            if n0 == glam::DVec3::ZERO || n1 == glam::DVec3::ZERO {
                continue;
            }
            if topology.corner_vertex(c0) == topology.corner_vertex(c1) {
                // Inconsistent winding: compare as if consistently oriented.
                n1 = -n1;
            }
            let angle = n0.dot(n1).clamp(-1.0, 1.0).acos();
            if angle > limit {
                edges.insert(topology.edge(edge));
            }
        }
        edges
    }
}

/// Topology edge indices of `edges`, rejecting pairs that are not edges.
fn resolve_edges(mesh: &Mesh, edges: &BTreeSet<[u32; 2]>) -> Result<Vec<usize>> {
    let topology = MeshTopology::new(mesh);
    let count = mesh.positions.len() as u32;
    let mut resolved = Vec::with_capacity(edges.len());
    for &[a, b] in edges {
        let edge = (a != b && a < count && b < count)
            .then(|| topology.find_edge(a, b))
            .flatten();
        let Some(edge) = edge else {
            bail!("Selection contains an edge that is not part of the mesh");
        };
        resolved.push(edge);
    }
    resolved.sort_unstable();
    resolved.dedup();
    Ok(resolved)
}

fn run(mesh: &Mesh, target: &Target, options: &BevelOptions) -> Result<assemble::Assembled> {
    mesh.validate()?;
    let topology = MeshTopology::new(mesh);
    let mut beveled = vec![false; topology.edge_count()];
    let affected: Vec<u32> = match target {
        Target::Edges(edges) => {
            let mut vertices = BTreeSet::new();
            for &edge in edges {
                ensure!(
                    edge < beveled.len(),
                    "Selection contains an edge that is not part of the mesh"
                );
                ensure!(
                    topology.edge_face_count(edge) <= 2,
                    "Cannot bevel a non-manifold edge shared by more than two faces"
                );
                beveled[edge] = true;
                let [a, b] = topology.edge(edge);
                vertices.insert(a);
                vertices.insert(b);
            }
            vertices.into_iter().collect()
        }
        Target::Vertices(vertices) => vertices.clone(),
    };
    let beveled_edges: Vec<usize> = match target {
        Target::Edges(edges) => edges.clone(),
        Target::Vertices(_) => Vec::new(),
    };
    let segments = options.segments as usize;
    // Bound the output before building anything per vertex.
    let grid = (segments / 2 + 2) * (segments / 2 + 2);
    let mut vertex_estimate = mesh.positions.len();
    let mut face_estimate = mesh.faces.len() + beveled_edges.len() * segments;
    for &vertex in &affected {
        let valence = topology.vertex_edges(vertex).len();
        vertex_estimate = vertex_estimate
            .saturating_add((valence + 1) * (segments + 1))
            .saturating_add(valence.saturating_mul(grid));
        face_estimate = face_estimate.saturating_add(valence.saturating_mul(grid) + 1);
    }
    ensure!(
        vertex_estimate <= GEOMETRY_LIMIT && face_estimate <= GEOMETRY_LIMIT,
        "Bevel would exceed the two million vertex/face limit"
    );
    let mut layouts = Vec::with_capacity(affected.len());
    let mut layout_of: FxHashMap<u32, usize> = FxHashMap::default();
    for &vertex in &affected {
        let fan = fan::Fan::build(mesh, &topology, vertex)?;
        layout_of.insert(vertex, layouts.len());
        layouts.push(layout::build(fan, &beveled, options)?);
    }
    let limit = layout::max_scale(mesh, &topology, &layouts, &layout_of, &beveled_edges);
    let scale = if limit * (1.0 - COLLISION_TOLERANCE) > 1.0 {
        1.0
    } else if options.clamp_overlap {
        let scale = limit * (1.0 - CLAMP_MARGIN);
        ensure!(
            scale > 1.0e-6,
            "Bevel cannot fit here: the neighbouring geometry is too close"
        );
        scale
    } else {
        bail!(
            "Bevel width is too large: the offsets overlap. Reduce the width or enable Clamp Overlap"
        );
    };
    let spacing = profile::Spacing::new(options.profile);
    // A vertex bevel with a near-square shape squeezes its corner faces
    // flat whatever the width, so shrinking cannot help there.
    let flat_corners =
        options.affect == BevelAffect::Vertices && segments > 1 && options.profile > 0.5;
    let mut scale = scale;
    let mut retries = 0;
    loop {
        let assembled = assemble::assemble(&assemble::Context {
            mesh,
            topology: &topology,
            layouts: &layouts,
            layout_of: &layout_of,
            beveled_edges: &beveled_edges,
            scale,
            segments,
            spacing: &spacing,
        })?;
        match assembled {
            Ok(assembled) => return Ok(assembled),
            Err(_) if options.clamp_overlap && !flat_corners && retries < CLAMP_RETRIES => {
                // Some foldovers (a corner shared by several unbeveled
                // edges) are not linear in the width: keep shrinking.
                scale *= 0.5;
                retries += 1;
            }
            Err(error) => {
                let hint = if flat_corners {
                    "lower the shape: a vertex bevel with a shape near 1 presses the new corners flat against the edges"
                } else if options.clamp_overlap {
                    "reduce the width"
                } else {
                    "reduce the width or enable Clamp Overlap"
                };
                bail!("Bevel would produce invalid geometry ({error}); {hint}");
            }
        }
    }
}
