//! Extrude variants (Blender's E menu) and Inset Faces with Blender's options.
//!
//! - [`Mesh::extrude_region_along_normals`]: Extrude Region and Shrink/Fatten
//!   ("Extrude Faces Along Normals"), with Blender's even-thickness option.
//! - [`Mesh::extrude_individual_faces`]: Extrude Individual Faces.
//! - [`Mesh::extrude_edges`]: Extrude Edges.
//! - [`Mesh::extrude_vertices`]: Extrude Vertices. Supersolid meshes store faces
//!   only (no loose edges or wire vertices), so a vertex extrusion is only
//!   representable for pairs of selected vertices along an open boundary; it
//!   extrudes those boundary edges.
//! - [`Mesh::inset_faces`]: Inset Faces with thickness, depth, individual,
//!   even and relative offsets, boundary and outset options.
//!
//! The older [`Mesh::extrude_region`] (fixed offset vector) is unchanged.
//!
//! Every operator is transactional: it validates its input, builds the result
//! with [`MeshBuilder`] and only then replaces the mesh, so on error the mesh
//! is unchanged. UV maps, weight layers, seams and sharp edges follow the new
//! geometry. Each operator returns the selection of the geometry it produced,
//! flushed so that it is meaningful in every select mode.
use crate::{
    CornerSource, Mesh, MeshBuilder, MeshSelection, MeshTopology, SelectMode, mean_value_weights,
    topology::FxHashMap,
};
use anyhow::{Result, ensure};
use glam::{DVec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Most vertices or faces an operator may produce (the mesh limit).
pub(crate) const GEOMETRY_LIMIT: usize = 2_000_000;
/// Largest coordinate magnitude a mesh may hold (matches [`Mesh::validate`]).
pub(crate) const COORDINATE_LIMIT: f32 = 1.0e8;
/// Largest scale the even-thickness correction applies at sharp corners.
pub const MAX_EVEN_OFFSET_SCALE: f32 = 4.0;

/// Options for [`Mesh::extrude_region_along_normals`] (Blender's "Extrude
/// Region and Shrink/Fatten").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtrudeAlongNormalsOptions {
    /// Scale each vertex offset by 1 / cos of the angle between the vertex
    /// normal and its adjacent selected face normals, so flat faces stay
    /// exactly `distance` apart (Blender's "Offset Even"). The scale is
    /// clamped to [`MAX_EVEN_OFFSET_SCALE`] at very sharp corners.
    pub even_thickness: bool,
    /// Keep the original faces (Blender's "Keep Original"). They stay in
    /// place with reversed winding, which closes an isolated region (such as
    /// a lone plane) into a solid. On a region of a larger surface this leaves
    /// non-manifold edges, as in Blender.
    pub keep_original: bool,
}

/// Options for [`Mesh::inset_faces`] (Blender's Inset Faces, `I`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InsetOptions {
    /// Distance the new boundary moves into the region, in mesh units. Must
    /// not be negative (use `outset` to grow the other way). Blender's
    /// interactive tool starts at 0; a zero thickness is only accepted with a
    /// nonzero `depth`, because zero-width rim faces have no area.
    pub thickness: f32,
    /// Distance the inner faces move along their normals (negative moves
    /// them inward).
    pub depth: f32,
    /// Inset each selected face on its own instead of the whole region
    /// (Blender's "Individual").
    pub individual: bool,
    /// Scale the offset at corners so every rim keeps the same width
    /// (Blender's "Offset Even").
    pub even_offset: bool,
    /// Scale the offset at each vertex by the mean length of its two rim
    /// edges (Blender's "Offset Relative"). Also scales `depth`.
    pub relative_offset: bool,
    /// Also inset edges on the mesh's open boundary (Blender's "Boundary").
    /// When off, region vertices on an open boundary slide along it instead.
    pub use_boundary: bool,
    /// Grow the rim outside the selection instead of inside it (Blender's
    /// "Outset"): the unselected faces around the selection are inset as a
    /// region, with `use_boundary` off. Region mode only; ignored by
    /// `individual`.
    pub outset: bool,
}

impl Default for InsetOptions {
    fn default() -> Self {
        Self {
            thickness: 0.1,
            depth: 0.0,
            individual: false,
            even_offset: true,
            relative_offset: false,
            use_boundary: true,
            outset: false,
        }
    }
}

impl InsetOptions {
    fn check(&self) -> Result<()> {
        ensure!(
            self.thickness.is_finite() && self.thickness >= 0.0 && self.thickness <= 1.0e7,
            "Inset thickness must be finite and not negative; use Outset to grow the other way"
        );
        ensure!(
            self.depth.is_finite() && self.depth.abs() <= 1.0e7,
            "Inset depth must be finite"
        );
        ensure!(
            self.thickness > 1.0e-7 || self.depth.abs() > 1.0e-7,
            "Set an inset thickness or depth"
        );
        Ok(())
    }
}

impl Mesh {
    /// Extrude the selected faces as a region and move each new cap vertex
    /// along the average normal of its adjacent selected faces (Blender's
    /// "Extrude Region and Shrink/Fatten", Alt+E "Extrude Faces Along
    /// Normals"). Normals are angle weighted, as Blender's vertex normals.
    ///
    /// Shared cap vertices stay shared; walls are built only on the region's
    /// boundary edges and keep the winding of the faces they replace, so a
    /// closed mesh stays closed and consistently wound. Interior cap vertices
    /// move in place; vertices on the region boundary (or shared with
    /// unselected faces) are duplicated. With `even_thickness` the offset is
    /// scaled so flat faces stay `distance` apart. A negative `distance`
    /// extrudes inward.
    ///
    /// Returns the cap faces, flushed. Fails without changing the mesh on an
    /// empty or invalid selection, a non-manifold or inconsistently wound
    /// region, a zero or non-finite distance, faces whose normals cancel at a
    /// vertex, or a result over the two million vertex/face limit.
    pub fn extrude_region_along_normals(
        &mut self,
        faces: &BTreeSet<usize>,
        distance: f32,
        options: &ExtrudeAlongNormalsOptions,
    ) -> Result<MeshSelection> {
        ensure!(
            distance.is_finite() && distance.abs() > 1.0e-6 && distance.abs() <= 1.0e7,
            "Extrusion distance must be finite and nonzero"
        );
        self.validate()?;
        check_faces(self, faces)?;
        let (region, boundary) = self.region_boundary(faces)?;
        ensure_budget(
            self.positions.len() + region.len(),
            self.faces.len()
                + boundary.len()
                + if options.keep_original {
                    faces.len()
                } else {
                    0
                },
        )?;
        let topology = MeshTopology::new(self);

        // Angle-weighted vertex normals over the selected faces only.
        let mut sums: FxHashMap<u32, Vec3> = FxHashMap::default();
        let mut corners: Vec<(u32, Vec3, f32)> = Vec::new();
        for &face in faces {
            let normal = self.face_normal(face);
            for (vertex, angle) in face_corner_angles(&self.positions, &self.faces[face]) {
                *sums.entry(vertex).or_default() += normal * angle;
                corners.push((vertex, normal, angle));
            }
        }
        let mut shell: FxHashMap<u32, (f32, f32)> = FxHashMap::default();
        if options.even_thickness {
            for &(vertex, normal, angle) in &corners {
                let vertex_normal = sums[&vertex].normalize_or_zero();
                let cos = vertex_normal.dot(normal).max(1.0 / MAX_EVEN_OFFSET_SCALE);
                let entry = shell.entry(vertex).or_default();
                entry.0 += angle / cos;
                entry.1 += angle;
            }
        }
        let rim: BTreeSet<u32> = boundary.iter().flat_map(|&([a, b], _)| [a, b]).collect();
        let mut builder = MeshBuilder::from_source(self);
        let mut cap: FxHashMap<u32, u32> = FxHashMap::default();
        for &vertex in &region {
            let normal = sums
                .get(&vertex)
                .copied()
                .unwrap_or_default()
                .normalize_or_zero();
            ensure!(
                normal != Vec3::ZERO,
                "Selected faces fold back onto each other at vertex {vertex}, so it has no extrusion direction"
            );
            let scale = match shell.get(&vertex) {
                Some(&(weighted, total)) if total > 0.0 => weighted / total,
                _ => 1.0,
            };
            let position = self.positions[vertex as usize] + normal * (distance * scale);
            check_position(position)?;
            let shared = options.keep_original
                || rim.contains(&vertex)
                || topology
                    .vertex_faces(vertex)
                    .any(|face| !faces.contains(&face));
            let index = if shared {
                builder.add_vertex(position, &[(vertex, 1.0)])
            } else {
                builder.set_position(vertex, position);
                vertex
            };
            cap.insert(vertex, index);
        }
        let mut caps = BTreeSet::new();
        for &face in faces {
            let vertices: Vec<u32> = self.faces[face].iter().map(|v| cap[v]).collect();
            if options.keep_original {
                builder.reverse_face(face);
                caps.insert(builder.add_face(vertices, Some(face)));
            } else {
                builder.set_face(face, vertices, Some(face));
                caps.insert(face);
            }
        }
        for &([a, b], face) in &boundary {
            builder.add_face(vec![a, b, cap[&b], cap[&a]], Some(face));
        }
        let mesh = builder.finish()?;
        let selection = MeshSelection::from_faces(caps).flush_down(&mesh);
        *self = mesh;
        Ok(selection)
    }

    /// Extrude each selected face on its own along its own normal, with its
    /// own walls (Blender's "Extrude Individual Faces"). The original faces
    /// become the caps; neighbouring selected faces get back-to-back walls,
    /// so a closed mesh stays closed and consistently wound. A negative
    /// `distance` extrudes inward.
    ///
    /// Returns the cap faces, flushed. Fails without changing the mesh on an
    /// empty or invalid selection, a zero or non-finite distance, or a result
    /// over the two million vertex/face limit.
    pub fn extrude_individual_faces(
        &mut self,
        faces: &BTreeSet<usize>,
        distance: f32,
    ) -> Result<MeshSelection> {
        ensure!(
            distance.is_finite() && distance.abs() > 1.0e-6 && distance.abs() <= 1.0e7,
            "Extrusion distance must be finite and nonzero"
        );
        self.validate()?;
        check_faces(self, faces)?;
        let corners: usize = faces.iter().map(|&f| self.faces[f].len()).sum();
        ensure_budget(self.positions.len() + corners, self.faces.len() + corners)?;
        let mut builder = MeshBuilder::from_source(self);
        for &face in faces {
            let normal = self.face_normal(face);
            let source = &self.faces[face];
            let mut cap = Vec::with_capacity(source.len());
            for &vertex in source {
                let position = self.positions[vertex as usize] + normal * distance;
                check_position(position)?;
                cap.push(builder.add_vertex(position, &[(vertex, 1.0)]));
            }
            builder.set_face(face, cap.clone(), Some(face));
            for k in 0..source.len() {
                let next = (k + 1) % source.len();
                builder.add_face(vec![source[k], source[next], cap[next], cap[k]], Some(face));
            }
        }
        let mesh = builder.finish()?;
        let selection = MeshSelection::from_faces(faces.iter().copied()).flush_down(&mesh);
        *self = mesh;
        Ok(selection)
    }

    /// Extrude edges (Blender's "Extrude Edges"): each selected edge gets a
    /// parallel copy moved by `offset`, joined to it by a quad. Selected
    /// edges that share a vertex share its copy, so a chain becomes a strip.
    ///
    /// On an open boundary edge the quad continues the adjacent face with
    /// consistent winding. An interior edge (used by two faces) produces a
    /// fin, which is non-manifold by nature; fins are wound consistently
    /// along each chain. New corners take UVs by extending the adjacent
    /// face's layout affinely, so an in-plane extrusion of a planar face with
    /// a linear layout continues that layout exactly.
    ///
    /// Returns the new edges and their vertices. Fails without changing the
    /// mesh on an empty selection, an edge that is not part of the mesh, an
    /// offset that is zero, non-finite or parallel to a selected edge (the
    /// quad would have no area), or a result over the vertex/face limit.
    pub fn extrude_edges(
        &mut self,
        edges: &BTreeSet<[u32; 2]>,
        offset: Vec3,
    ) -> Result<MeshSelection> {
        ensure!(
            offset.is_finite() && offset.length() > 1.0e-6 && offset.length() <= 1.0e7,
            "Move the extrusion away from its source"
        );
        self.validate()?;
        ensure!(!edges.is_empty(), "Select edges to extrude");
        let topology = MeshTopology::new(self);
        let mut list: Vec<usize> = Vec::with_capacity(edges.len());
        for &[a, b] in edges {
            let edge = topology.find_edge(a, b).filter(|_| a != b).ok_or_else(|| {
                anyhow::anyhow!("Selection contains an edge that is not part of the mesh")
            })?;
            let (pa, pb) = (self.positions[a as usize], self.positions[b as usize]);
            let along = pb - pa;
            ensure!(
                along.cross(offset).length() > 1.0e-4 * along.length() * offset.length(),
                "Edge {a}-{b} is parallel to the extrusion, so its new face would have no area"
            );
            list.push(edge);
        }
        list.sort_unstable();
        list.dedup();
        let vertices: BTreeSet<u32> = list.iter().flat_map(|&e| topology.edge(e)).collect();
        ensure_budget(
            self.positions.len() + vertices.len(),
            self.faces.len() + list.len(),
        )?;
        let oriented = orient_edge_strips(&topology, &list);
        let mut builder = MeshBuilder::from_source(self);
        let mut copy: FxHashMap<u32, u32> = FxHashMap::default();
        for &vertex in &vertices {
            let position = self.positions[vertex as usize] + offset;
            check_position(position)?;
            copy.insert(vertex, builder.add_vertex(position, &[(vertex, 1.0)]));
        }
        let mut new_edges = Vec::with_capacity(list.len());
        for (&edge, &(u, w)) in list.iter().zip(&oriented) {
            let origin = topology
                .edge_faces(edge)
                .next()
                .ok_or_else(|| anyhow::anyhow!("Edge has no face"))?;
            let quad = vec![u, w, copy[&w], copy[&u]];
            let corners = corners_in_face(&builder, &quad, origin);
            builder.add_face_with_corners(quad, Some(origin), &corners);
            new_edges.push([copy[&u], copy[&w]]);
        }
        let mesh = builder.finish()?;
        let selection = MeshSelection::from_edges(new_edges).flush(&mesh, SelectMode::Edge);
        *self = mesh;
        Ok(selection)
    }

    /// Extrude vertices (Blender's "Extrude Vertices"). Supersolid meshes
    /// store faces only, so a lone vertex cannot become a loose edge: this
    /// extrudes every open-boundary edge whose two endpoints are selected,
    /// exactly as [`Mesh::extrude_edges`], and rejects any selected vertex
    /// that is not paired that way.
    ///
    /// Returns the new edges and their vertices.
    pub fn extrude_vertices(
        &mut self,
        vertices: &BTreeSet<u32>,
        offset: Vec3,
    ) -> Result<MeshSelection> {
        self.validate()?;
        ensure!(!vertices.is_empty(), "Select vertices to extrude");
        ensure!(
            vertices
                .iter()
                .all(|&v| (v as usize) < self.positions.len()),
            "Selection contains a vertex that is not part of the mesh"
        );
        let topology = MeshTopology::new(self);
        let edges = boundary_edges_between(&topology, vertices)?;
        self.extrude_edges(&edges, offset)
    }

    /// Inset faces with Blender's options (Inset Faces, `I`).
    ///
    /// **Region mode** (default): the selection's boundary moves into the
    /// region by `options.thickness` and rim faces join the old boundary to
    /// the new one. Works on non-planar regions: each boundary vertex is
    /// offset within the average tangent plane of its adjacent region faces,
    /// where the offset lines of its two boundary edges intersect (Blender's
    /// even offset), or along their bisector without `even_offset`. Edges on
    /// the mesh's open boundary are inset only with `use_boundary`; otherwise
    /// vertices there slide along the open boundary. A vertex where the region
    /// touches itself at a corner gets one new vertex per side.
    ///
    /// **Individual mode**: each selected face is inset on its own.
    ///
    /// `depth` moves the inner faces along their (angle-weighted) normals.
    /// `outset` grows the rim into the unselected faces instead (region mode);
    /// `depth` then moves the selected faces themselves, never the rest of the
    /// mesh.
    /// Inner and rim faces take UVs interpolated at their new positions inside
    /// the faces they came from, so planar input keeps its UV layout exactly.
    ///
    /// Returns the selected (inner) faces, flushed; their indices do not
    /// change. Fails without changing the mesh on an empty or invalid
    /// selection, a selection without a boundary to inset, a non-manifold or
    /// inconsistently wound selection, a thickness so large that rims would
    /// fold over, or a result over the vertex/face limit.
    pub fn inset_faces(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &InsetOptions,
    ) -> Result<MeshSelection> {
        options.check()?;
        self.validate()?;
        check_faces(self, faces)?;
        let mesh = if options.individual {
            self.inset_individual(faces, options)?
        } else {
            self.inset_region_with_options(faces, options)?
        };
        let selection = MeshSelection::from_faces(faces.iter().copied()).flush_down(&mesh);
        *self = mesh;
        Ok(selection)
    }

    fn inset_individual(&self, faces: &BTreeSet<usize>, options: &InsetOptions) -> Result<Mesh> {
        let corners: usize = faces.iter().map(|&f| self.faces[f].len()).sum();
        ensure_budget(self.positions.len() + corners, self.faces.len() + corners)?;
        let mut builder = MeshBuilder::from_source(self);
        for &face in faces {
            let source = &self.faces[face];
            let normal = self.face_normal(face);
            let points: Vec<Vec3> = source.iter().map(|&v| self.positions[v as usize]).collect();
            let count = points.len();
            let mean_edge = (0..count)
                .map(|k| points[k].distance(points[(k + 1) % count]))
                .sum::<f32>()
                / count as f32;
            let depth_scale = if options.relative_offset {
                mean_edge
            } else {
                1.0
            };
            let mut inner = Vec::with_capacity(count);
            for k in 0..count {
                let previous = points[(k + count - 1) % count];
                let next = points[(k + 1) % count];
                let scale = if options.relative_offset {
                    (points[k].distance(previous) + points[k].distance(next)) * 0.5
                } else {
                    1.0
                };
                let offset = inset_offset(
                    &InsetCorner {
                        point: points[k],
                        previous,
                        next,
                        normal,
                        vertex: source[k],
                    },
                    true,
                    true,
                    options.thickness * scale,
                    options.even_offset,
                )?;
                let position = points[k] + offset + normal * (options.depth * depth_scale);
                check_position(position)?;
                inner.push(builder.add_vertex(position, &[(source[k], 1.0)]));
            }
            for k in 0..count {
                let next = (k + 1) % count;
                ensure_not_folded(
                    builder.position(inner[next]) - builder.position(inner[k]),
                    points[next] - points[k],
                )?;
            }
            let corners = corners_in_face(&builder, &inner, face);
            builder.set_face_with_corners(face, inner.clone(), Some(face), &corners);
            for k in 0..count {
                let next = (k + 1) % count;
                let rim = vec![source[k], source[next], inner[next], inner[k]];
                let corners = corners_in_face(&builder, &rim, face);
                builder.add_face_with_corners(rim, Some(face), &corners);
            }
        }
        builder.finish()
    }

    fn inset_region_with_options(
        &self,
        selected: &BTreeSet<usize>,
        options: &InsetOptions,
    ) -> Result<Mesh> {
        let region: Vec<bool> = (0..self.faces.len())
            .map(|face| selected.contains(&face) != options.outset)
            .collect();
        ensure!(
            region.iter().any(|&r| r),
            "Outset needs unselected faces around the selection"
        );
        let use_boundary = options.use_boundary && !options.outset;
        let depth = if options.outset { 0.0 } else { options.depth };
        // An outset only changes the unselected faces beside the selection, so
        // a flaw elsewhere in the mesh is no reason to refuse it.
        let selected_vertices: BTreeSet<u32> = selected
            .iter()
            .flat_map(|&f| self.faces[f].iter().copied())
            .collect();
        let topology = MeshTopology::new(self);
        let mut kinds = vec![EdgeKind::Outside; topology.edge_count()];
        for (edge, kind) in kinds.iter_mut().enumerate() {
            let corners = topology.edge_corners(edge);
            let inside = corners
                .iter()
                .filter(|&&c| region[topology.corner_face(c as usize)])
                .count();
            if inside == 0 {
                continue;
            }
            let [a, b] = topology.edge(edge);
            let regular = corners.len() == 1
                || corners.len() == 2
                    && topology.corner_vertex(corners[0] as usize)
                        != topology.corner_vertex(corners[1] as usize);
            if options.outset
                && !regular
                && !selected_vertices.contains(&a)
                && !selected_vertices.contains(&b)
            {
                *kind = EdgeKind::Free;
                continue;
            }
            ensure!(
                corners.len() <= 2,
                "Inset needs a manifold selection; edge {a}-{b} is shared by more than two faces"
            );
            *kind = if corners.len() == 2 {
                ensure!(
                    topology.corner_vertex(corners[0] as usize)
                        != topology.corner_vertex(corners[1] as usize),
                    "Inset needs consistently wound faces; recalculate normals first"
                );
                if inside == 2 {
                    EdgeKind::Interior
                } else {
                    EdgeKind::Inset
                }
            } else if use_boundary {
                EdgeKind::Inset
            } else {
                EdgeKind::Free
            };
        }
        ensure!(
            kinds.contains(&EdgeKind::Inset),
            if options.outset {
                "Nothing to outset: the selection has no neighbouring faces"
            } else if use_boundary {
                "The selection has no boundary to inset"
            } else {
                "The selection has no boundary to inset; enable Boundary to inset open edges"
            }
        );

        // Group the region's corners into sectors: the corners around one
        // vertex joined through interior region edges. Each sector touching
        // an inset edge gets its own new vertex.
        let mut sets = DisjointSet::new(topology.corner_count());
        for (edge, &kind) in kinds.iter().enumerate() {
            if kind == EdgeKind::Interior {
                let corners = topology.edge_corners(edge);
                let (c0, c1) = (corners[0] as usize, corners[1] as usize);
                sets.join(c0, topology.next_corner(c1));
                sets.join(c1, topology.next_corner(c0));
            }
        }
        let mut sectors: Vec<Sector> = Vec::new();
        let mut sector_of_root: FxHashMap<usize, usize> = FxHashMap::default();
        let mut corner_sector = vec![usize::MAX; topology.corner_count()];
        for face in (0..self.faces.len()).filter(|&f| region[f]) {
            for corner in topology.corner_offset(face)..topology.corner_offset(face + 1) {
                let root = sets.root(corner);
                let next = sectors.len();
                let index = *sector_of_root.entry(root).or_insert(next);
                if index == next {
                    sectors.push(Sector {
                        vertex: topology.corner_vertex(corner),
                        corners: Vec::new(),
                        entering: Vec::new(),
                        leaving: Vec::new(),
                        inset: false,
                    });
                }
                corner_sector[corner] = index;
                let sector = &mut sectors[index];
                sector.corners.push(corner);
                let leaving = kinds[topology.corner_edge(corner)];
                if leaving != EdgeKind::Interior {
                    sector.leaving.push(corner);
                    sector.inset |= leaving == EdgeKind::Inset;
                }
                let entering = kinds[topology.corner_edge(topology.prev_corner(corner))];
                if entering != EdgeKind::Interior {
                    sector.entering.push(corner);
                    sector.inset |= entering == EdgeKind::Inset;
                }
            }
        }
        let inset_edges = kinds.iter().filter(|&&k| k == EdgeKind::Inset).count();
        ensure_budget(
            self.positions.len() + sectors.len(),
            self.faces.len() + inset_edges,
        )?;

        let face_normals: Vec<Vec3> = (0..self.faces.len())
            .map(|face| {
                if region[face] {
                    self.face_normal(face)
                } else {
                    Vec3::ZERO
                }
            })
            .collect();
        let corner_point = |corner: usize| self.positions[topology.corner_vertex(corner) as usize];
        let mut targets: Vec<Option<Vec3>> = Vec::with_capacity(sectors.len());
        for sector in &sectors {
            if !sector.inset && depth == 0.0 {
                targets.push(None);
                continue;
            }
            let point = self.positions[sector.vertex as usize];
            let mut weighted = Vec3::ZERO;
            let mut normals = Vec::with_capacity(sector.corners.len());
            for &corner in &sector.corners {
                let angle = corner_angle(
                    corner_point(topology.prev_corner(corner)),
                    point,
                    corner_point(topology.next_corner(corner)),
                );
                let normal = face_normals[topology.corner_face(corner)];
                weighted += normal * angle;
                normals.push((normal, angle));
            }
            let normal = weighted.normalize_or_zero();
            ensure!(
                normal != Vec3::ZERO,
                "Inset cannot find a surface direction at vertex {}",
                sector.vertex
            );
            let bounding: Vec<f32> = sector
                .entering
                .iter()
                .map(|&c| point.distance(corner_point(topology.prev_corner(c))))
                .chain(
                    sector
                        .leaving
                        .iter()
                        .map(|&c| point.distance(corner_point(topology.next_corner(c)))),
                )
                .collect();
            let scale = if !options.relative_offset {
                1.0
            } else if bounding.is_empty() {
                let lengths: Vec<f32> = sector
                    .corners
                    .iter()
                    .map(|&c| point.distance(corner_point(topology.next_corner(c))))
                    .collect();
                lengths.iter().sum::<f32>() / lengths.len().max(1) as f32
            } else {
                bounding.iter().sum::<f32>() / bounding.len() as f32
            };
            let mut target = point;
            if sector.inset {
                ensure!(
                    sector.entering.len() == 1 && sector.leaving.len() == 1,
                    "Inset needs a manifold selection; vertex {} joins several separate parts of it",
                    sector.vertex
                );
                let (entering, leaving) = (sector.entering[0], sector.leaving[0]);
                target += inset_offset(
                    &InsetCorner {
                        point,
                        previous: corner_point(topology.prev_corner(entering)),
                        next: corner_point(topology.next_corner(leaving)),
                        normal,
                        vertex: sector.vertex,
                    },
                    kinds[topology.corner_edge(topology.prev_corner(entering))] == EdgeKind::Inset,
                    kinds[topology.corner_edge(leaving)] == EdgeKind::Inset,
                    options.thickness * scale,
                    options.even_offset,
                )?;
            }
            if depth != 0.0 {
                let shell = if options.even_offset {
                    shell_factor(normal, &normals)
                } else {
                    1.0
                };
                target += normal * (depth * shell * scale);
            }
            check_position(target)?;
            targets.push(Some(target));
        }

        let mut builder = MeshBuilder::from_source(self);
        let mut sector_vertex = vec![u32::MAX; sectors.len()];
        let mut moved = BTreeSet::new();
        for (index, sector) in sectors.iter().enumerate() {
            sector_vertex[index] = match targets[index] {
                None => sector.vertex,
                Some(target) => {
                    let whole =
                        topology.vertex_corners(sector.vertex).len() == sector.corners.len();
                    if !sector.inset && whole {
                        builder.set_position(sector.vertex, target);
                        moved.insert(sector.vertex);
                        sector.vertex
                    } else {
                        builder.add_vertex(target, &[(sector.vertex, 1.0)])
                    }
                }
            };
        }
        // Reject insets so wide that an edge of the region turns around.
        for face in (0..self.faces.len()).filter(|&f| region[f]) {
            for corner in topology.corner_offset(face)..topology.corner_offset(face + 1) {
                let next = topology.next_corner(corner);
                let (a, b) = (topology.corner_vertex(corner), topology.corner_vertex(next));
                let (a2, b2) = (
                    sector_vertex[corner_sector[corner]],
                    sector_vertex[corner_sector[next]],
                );
                if a2 != a || b2 != b {
                    ensure_not_folded(
                        builder.position(b2) - builder.position(a2),
                        self.positions[b as usize] - self.positions[a as usize],
                    )?;
                }
            }
        }
        for face in (0..self.faces.len()).filter(|&f| region[f]) {
            let range = topology.corner_offset(face)..topology.corner_offset(face + 1);
            let vertices: Vec<u32> = range
                .clone()
                .map(|c| sector_vertex[corner_sector[c]])
                .collect();
            if vertices != self.faces[face] || vertices.iter().any(|v| moved.contains(v)) {
                let corners = corners_in_face(&builder, &vertices, face);
                builder.set_face_with_corners(face, vertices, Some(face), &corners);
            }
        }
        for face in (0..self.faces.len()).filter(|&f| region[f]) {
            for corner in topology.corner_offset(face)..topology.corner_offset(face + 1) {
                if kinds[topology.corner_edge(corner)] != EdgeKind::Inset {
                    continue;
                }
                let next = topology.next_corner(corner);
                let rim = vec![
                    topology.corner_vertex(corner),
                    topology.corner_vertex(next),
                    sector_vertex[corner_sector[next]],
                    sector_vertex[corner_sector[corner]],
                ];
                let corners = corners_in_face(&builder, &rim, face);
                builder.add_face_with_corners(rim, Some(face), &corners);
            }
        }
        if options.outset && options.depth != 0.0 {
            // Last, so the rims took their UVs where the faces really were.
            self.move_faces_by_depth(&mut builder, selected, options)?;
        }
        builder.finish()
    }

    /// Move the vertices of `faces` along the faces' angle-weighted normals by
    /// the inset depth.
    fn move_faces_by_depth(
        &self,
        builder: &mut MeshBuilder,
        faces: &BTreeSet<usize>,
        options: &InsetOptions,
    ) -> Result<()> {
        #[derive(Default)]
        struct Around {
            weighted: Vec3,
            normals: Vec<(Vec3, f32)>,
            lengths: Vec<f32>,
        }
        let mut around: FxHashMap<u32, Around> = FxHashMap::default();
        for &face in faces {
            let normal = self.face_normal(face);
            let vertices = &self.faces[face];
            for (k, (vertex, angle)) in face_corner_angles(&self.positions, vertices)
                .into_iter()
                .enumerate()
            {
                let next = vertices[(k + 1) % vertices.len()];
                let entry = around.entry(vertex).or_default();
                entry.weighted += normal * angle;
                entry.normals.push((normal, angle));
                entry
                    .lengths
                    .push(self.positions[vertex as usize].distance(self.positions[next as usize]));
            }
        }
        for (vertex, around) in around {
            let normal = around.weighted.normalize_or_zero();
            ensure!(
                normal != Vec3::ZERO,
                "Inset cannot find a surface direction at vertex {vertex}"
            );
            let shell = if options.even_offset {
                shell_factor(normal, &around.normals)
            } else {
                1.0
            };
            let scale = if options.relative_offset {
                around.lengths.iter().sum::<f32>() / around.lengths.len() as f32
            } else {
                1.0
            };
            let position =
                self.positions[vertex as usize] + normal * (options.depth * shell * scale);
            check_position(position)?;
            builder.set_position(vertex, position);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeKind {
    /// Not used by the region.
    Outside,
    /// Shared by two region faces.
    Interior,
    /// On the region boundary and inset.
    Inset,
    /// On the mesh's open boundary but not inset (`use_boundary` off).
    Free,
}

/// Region corners around one vertex joined through interior region edges.
struct Sector {
    vertex: u32,
    corners: Vec<usize>,
    /// Corners whose entering edge bounds the sector.
    entering: Vec<usize>,
    /// Corners whose leaving edge bounds the sector.
    leaving: Vec<usize>,
    /// Whether an inset edge bounds the sector.
    inset: bool,
}

/// A boundary vertex with its neighbours along the boundary and the surface
/// normal its offset lies across.
struct InsetCorner {
    point: Vec3,
    previous: Vec3,
    next: Vec3,
    normal: Vec3,
    vertex: u32,
}

/// Offset of an inset boundary vertex within the tangent plane of `normal`.
/// `inset_in` / `inset_out` tell whether the edges from `previous` and to
/// `next` are inset; an edge that is not inset is a rail the vertex slides
/// along.
fn inset_offset(
    corner: &InsetCorner,
    inset_in: bool,
    inset_out: bool,
    thickness: f32,
    even: bool,
) -> Result<Vec3> {
    let InsetCorner {
        point,
        previous,
        next,
        normal,
        vertex,
    } = *corner;
    let flat = |d: Vec3| (d - normal * d.dot(normal)).normalize_or_zero();
    let d_in = flat(point - previous);
    let d_out = flat(next - point);
    ensure!(
        d_in != Vec3::ZERO && d_out != Vec3::ZERO,
        "Inset cannot find the boundary direction at vertex {vertex}"
    );
    // The face lies to the left of its edges, so N x edge points inward.
    let n_in = normal.cross(d_in);
    let n_out = normal.cross(d_out);
    let rail = |edge: Vec3, inward: Vec3| -> Result<Vec3> {
        let length = edge.length();
        ensure!(
            length > 1.0e-12,
            "Inset found a zero-length edge at vertex {vertex}"
        );
        let direction = edge / length;
        let cos = direction.dot(inward);
        ensure!(
            cos > 1.0e-3,
            "Inset cannot slide along the open boundary at vertex {vertex}; enable Boundary"
        );
        let along = if even { thickness / cos } else { thickness };
        ensure!(along < length, "Inset is too large for this region");
        Ok(direction * along)
    };
    match (inset_in, inset_out) {
        (true, true) => {
            let sum = n_in + n_out;
            let denominator = 1.0 + n_in.dot(n_out);
            ensure!(
                denominator > 1.0e-4 && sum.length_squared() > 1.0e-8,
                "Inset boundary folds back on itself at vertex {vertex}"
            );
            Ok(if even {
                sum * (thickness / denominator)
            } else {
                sum.normalize() * thickness
            })
        }
        (true, false) => rail(next - point, n_in),
        (false, true) => rail(previous - point, n_out),
        (false, false) => Ok(Vec3::ZERO),
    }
}

/// Angle-weighted mean of 1 / cos between `normal` and each face normal,
/// clamped (Blender's vertex shell factor).
fn shell_factor(normal: Vec3, faces: &[(Vec3, f32)]) -> f32 {
    let mut weighted = 0.0;
    let mut total = 0.0;
    for &(face, angle) in faces {
        weighted += angle / normal.dot(face).max(1.0 / MAX_EVEN_OFFSET_SCALE);
        total += angle;
    }
    if total > 0.0 { weighted / total } else { 1.0 }
}

fn ensure_not_folded(new: Vec3, old: Vec3) -> Result<()> {
    ensure!(
        new.dot(old) > 1.0e-6 * old.length_squared(),
        "Inset is too large for this region"
    );
    Ok(())
}

/// Orient each selected edge `(u, w)` so the quad `[u, w, w', u']` is wound
/// consistently: opposite to the adjacent face on boundary edges, and along
/// each chain of selected edges elsewhere.
fn orient_edge_strips(topology: &MeshTopology, edges: &[usize]) -> Vec<(u32, u32)> {
    let mut at_vertex: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
    for (index, &edge) in edges.iter().enumerate() {
        for vertex in topology.edge(edge) {
            at_vertex.entry(vertex).or_default().push(index);
        }
    }
    let first_use = |edge: usize| -> (u32, u32) {
        let corner = topology.edge_corners(edge)[0] as usize;
        (
            topology.corner_vertex(corner),
            topology.corner_vertex(topology.next_corner(corner)),
        )
    };
    let mut oriented: Vec<Option<(u32, u32)>> = vec![None; edges.len()];
    let mut queue = std::collections::VecDeque::new();
    for (index, &edge) in edges.iter().enumerate() {
        if topology.is_boundary_edge(edge) {
            let (a, b) = first_use(edge);
            oriented[index] = Some((b, a));
            queue.push_back(index);
        }
    }
    let mut seed = 0;
    loop {
        while let Some(index) = queue.pop_front() {
            let Some((u, w)) = oriented[index] else {
                continue;
            };
            // Continue the chain: the next edge leaves `w`, the previous one
            // enters `u`.
            for (vertex, leaving) in [(w, true), (u, false)] {
                for &other in at_vertex.get(&vertex).map_or(&[][..], Vec::as_slice) {
                    if oriented[other].is_some() {
                        continue;
                    }
                    let far = topology.other_vertex(edges[other], vertex);
                    oriented[other] = Some(if leaving {
                        (vertex, far)
                    } else {
                        (far, vertex)
                    });
                    queue.push_back(other);
                }
            }
        }
        while seed < edges.len() && oriented[seed].is_some() {
            seed += 1;
        }
        if seed == edges.len() {
            break;
        }
        let (a, b) = first_use(edges[seed]);
        oriented[seed] = Some((b, a));
        queue.push_back(seed);
    }
    oriented
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect()
}

/// Open-boundary edges whose two endpoints are both in `vertices`. Rejects
/// selected vertices that are not paired along a boundary this way.
pub(crate) fn boundary_edges_between(
    topology: &MeshTopology,
    vertices: &BTreeSet<u32>,
) -> Result<BTreeSet<[u32; 2]>> {
    let mut edges = BTreeSet::new();
    let mut covered = BTreeSet::new();
    for &vertex in vertices {
        for &edge in topology.vertex_edges(vertex) {
            let edge = edge as usize;
            let other = topology.other_vertex(edge, vertex);
            if topology.is_boundary_edge(edge) && vertices.contains(&other) {
                edges.insert(topology.edge(edge));
                covered.insert(vertex);
                covered.insert(other);
            }
        }
    }
    if let Some(lone) = vertices.iter().find(|v| !covered.contains(v)) {
        anyhow::bail!(
            "Vertex {lone} has no selected neighbour along an open boundary. Meshes store faces \
             only (no loose edges), so select pairs of boundary vertices, or extrude edges or \
             faces instead"
        );
    }
    Ok(edges)
}

pub(crate) fn ensure_budget(vertices: usize, faces: usize) -> Result<()> {
    ensure!(
        vertices <= GEOMETRY_LIMIT && faces <= GEOMETRY_LIMIT,
        "The result would exceed the two million vertex/face limit"
    );
    Ok(())
}

pub(crate) fn check_faces(mesh: &Mesh, faces: &BTreeSet<usize>) -> Result<()> {
    ensure!(!faces.is_empty(), "Select faces first");
    ensure!(
        faces.iter().all(|&f| f < mesh.faces.len()),
        "Selection contains a face that is not part of the mesh"
    );
    Ok(())
}

pub(crate) fn check_position(position: Vec3) -> Result<()> {
    ensure!(
        position.is_finite() && position.abs().max_element() <= COORDINATE_LIMIT,
        "The result exceeds the mesh coordinate range"
    );
    Ok(())
}

/// Interior angle at `point` between the directions to `previous` and `next`.
pub(crate) fn corner_angle(previous: Vec3, point: Vec3, next: Vec3) -> f32 {
    let a = (previous - point).normalize_or_zero();
    let b = (next - point).normalize_or_zero();
    a.dot(b).clamp(-1.0, 1.0).acos()
}

/// Each corner's vertex and interior angle.
pub(crate) fn face_corner_angles(positions: &[Vec3], face: &[u32]) -> Vec<(u32, f32)> {
    let count = face.len();
    (0..count)
        .map(|k| {
            let previous = positions[face[(k + count - 1) % count] as usize];
            let next = positions[face[(k + 1) % count] as usize];
            (
                face[k],
                corner_angle(previous, positions[face[k] as usize], next),
            )
        })
        .collect()
}

/// Corner sources for a face whose vertices lie in or next to source face
/// `origin`. Source vertices of `origin` that have not moved take their own
/// corner; other vertices interpolate `origin`'s corners at their current
/// position with mean value coordinates, or extend its layout affinely when
/// they lie well outside it. Linear layouts are reproduced exactly either
/// way. The builder must number source vertices as the source does
/// ([`MeshBuilder::from_source`] or [`MeshBuilder::with_source_vertices`]).
pub(crate) fn corners_in_face(
    builder: &MeshBuilder,
    vertices: &[u32],
    origin: usize,
) -> Vec<Vec<CornerSource>> {
    if !builder.tracking() {
        return Vec::new();
    }
    let source = builder.source();
    let Some(polygon) = source.faces.get(origin) else {
        return Vec::new();
    };
    let points: Vec<Vec3> = polygon
        .iter()
        .map(|&v| source.positions[v as usize])
        .collect();
    vertices
        .iter()
        .map(|&vertex| {
            let position = builder.position(vertex);
            if let Some(k) = polygon.iter().position(|&v| v == vertex)
                && points[k] == position
            {
                return vec![(origin, k, 1.0)];
            }
            let mut weights = mean_value_weights(&points, position);
            if !weights
                .iter()
                .all(|w| w.is_finite() && (-1.0..=2.0).contains(w))
            {
                weights = affine_weights(&points, position);
            }
            weights
                .into_iter()
                .enumerate()
                .filter(|(_, w)| w.abs() > 1.0e-7)
                .map(|(k, w)| (origin, k, w))
                .collect()
        })
        .collect()
}

/// The smallest weights over a polygon's corners that reproduce every affine
/// function of position in the polygon's plane at `point` (projected onto
/// that plane). Bounded and smooth everywhere, so it extends a face's UV
/// layout beyond its edges.
pub(crate) fn affine_weights(polygon: &[Vec3], point: Vec3) -> Vec<f32> {
    let count = polygon.len();
    let mut weights = vec![0.0f32; count];
    if count == 0 {
        return weights;
    }
    let normal = crate::mesh::polygon_normal(polygon, &(0..count as u32).collect::<Vec<_>>())
        .normalize_or_zero();
    let center = polygon.iter().copied().sum::<Vec3>() / count as f32;
    let (tangent, bitangent) = if normal == Vec3::ZERO {
        (Vec3::X, Vec3::Y)
    } else {
        let tangent = normal.any_orthonormal_vector();
        (tangent, normal.cross(tangent))
    };
    let project = |p: Vec3| {
        let d = p - center;
        DVec2::new(f64::from(d.dot(tangent)), f64::from(d.dot(bitangent)))
    };
    let q: Vec<DVec2> = polygon.iter().map(|&p| project(p)).collect();
    let x = project(point);
    // Centered coordinates make the 3 x 3 normal matrix block diagonal.
    let (mut sxx, mut sxy, mut syy) = (0.0f64, 0.0f64, 0.0f64);
    for v in &q {
        sxx += v.x * v.x;
        sxy += v.x * v.y;
        syy += v.y * v.y;
    }
    let determinant = sxx * syy - sxy * sxy;
    let uniform = 1.0 / count as f64;
    if determinant.abs() <= 1.0e-24 * (sxx + syy).max(1.0e-300).powi(2) {
        weights.fill(uniform as f32);
        return weights;
    }
    let y = DVec2::new(
        (syy * x.x - sxy * x.y) / determinant,
        (sxx * x.y - sxy * x.x) / determinant,
    );
    for (weight, v) in weights.iter_mut().zip(&q) {
        *weight = (v.dot(y) + uniform) as f32;
    }
    weights
}

/// Union-find over integer ids.
pub(crate) struct DisjointSet {
    parents: Vec<usize>,
}

impl DisjointSet {
    pub(crate) fn new(count: usize) -> Self {
        Self {
            parents: (0..count).collect(),
        }
    }

    pub(crate) fn root(&mut self, mut value: usize) -> usize {
        while self.parents[value] != value {
            self.parents[value] = self.parents[self.parents[value]];
            value = self.parents[value];
        }
        value
    }

    pub(crate) fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        if a != b {
            self.parents[a.max(b)] = a.min(b);
        }
    }
}
