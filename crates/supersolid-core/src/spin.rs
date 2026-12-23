//! Spin, Screw and the Screw modifier's sweep (Blender's Spin and Screw
//! tools and Screw modifier).
//!
//! A *profile* is swept in `steps` copies around an axis, optionally moving
//! along the axis as it turns. Two kinds of profile are supported:
//!
//! - **Faces** (a solid sweep): the selected faces sweep into a solid. Walls
//!   are built on the selection's boundary edges. A selection that is not
//!   joined to unselected faces keeps its original faces as the start cap and
//!   gets a copy as the end cap, wound so the solid faces outwards. A
//!   selection joined to the rest of the mesh is swept out of it, like a
//!   repeated region extrusion: the original faces are replaced by the walls
//!   and the end cap.
//! - **Open boundary edges** (a surface sweep): when no faces are selected,
//!   the selected boundary edges (or boundary edges between selected vertex
//!   pairs) sweep into a surface attached to them, wound consistently with
//!   their faces. Supersolid meshes store faces only, so loose (wire) edges,
//!   Blender's usual Spin profile, do not exist.
//!
//! With `merge_ends` a sweep that ends exactly where it started (one full
//! turn with no axial offset) welds its last copy onto the original instead
//! of creating coincident vertices: a solid profile becomes a closed
//! manifold solid (its caps would coincide, so neither is kept) and a surface
//! profile closes into a surface of revolution without seam duplicates.
//! Profile vertices on the axis are shared by every step (no axial offset),
//! so walls touching the axis become triangles and a profile edge lying on
//! the axis produces no wall.
//!
//! UVs: walls get u = step / steps along the sweep and v = normalized arc
//! length along each chain of profile edges (wound so wall UVs are not
//! mirrored); caps and Spin Duplicate copies keep the source UVs. Weights and
//! edge flags follow the copied vertices.
use crate::{
    Mesh, MeshBuilder, MeshSelection, MeshTopology, SelectMode,
    extrude_ops::{
        COORDINATE_LIMIT, boundary_edges_between, check_faces, check_position, ensure_budget,
    },
    topology::FxHashMap,
};
use anyhow::{Result, bail, ensure};
use glam::{Quat, Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::f32::consts::{FRAC_PI_2, TAU};

/// Most steps per turn of a spin or screw.
pub const MAX_SPIN_STEPS: u32 = 100_000;
/// Most turns of a screw.
pub const MAX_SCREW_TURNS: u32 = 10_000;
/// Most steps of one sweep in total (`steps * turns`).
pub const MAX_SWEEP_STEPS: u32 = 1_000_000;

/// Options for [`Mesh::spin`] (Blender's Spin tool).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpinOptions {
    /// A point on the spin axis, in object space.
    pub axis_origin: Vec3,
    /// Direction of the spin axis (normalized internally). Positive angles
    /// turn counter-clockwise looking down the axis towards the origin.
    pub axis: Vec3,
    /// Total angle in radians, at most one full turn (`2 * PI`); negative
    /// spins the other way.
    pub angle: f32,
    /// Number of copies along the sweep (1 to [`MAX_SPIN_STEPS`]).
    pub steps: u32,
    /// Make disconnected copies of the selected faces instead of sweeping
    /// them (Blender's "Spin Duplicate"). Needs selected faces.
    pub duplicate: bool,
    /// Weld the last copy onto the original when the spin is a full turn
    /// (Blender's "Auto Merge"). Has no effect on partial turns.
    pub merge_ends: bool,
}

impl Default for SpinOptions {
    fn default() -> Self {
        Self {
            axis_origin: Vec3::ZERO,
            // Supersolid is +Y up, where Blender spins about +Z (up).
            axis: Vec3::Y,
            angle: FRAC_PI_2,
            steps: 12,
            duplicate: false,
            merge_ends: true,
        }
    }
}

/// Options for [`Mesh::screw`] and [`Mesh::screwed`] (Blender's Screw tool
/// and Screw modifier): a spin repeated `turns` times while moving along the
/// axis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrewOptions {
    /// A point on the screw axis, in object space.
    pub axis_origin: Vec3,
    /// Direction of the screw axis (normalized internally).
    pub axis: Vec3,
    /// Angle of one turn in radians, at most `2 * PI` (a full revolution,
    /// the default); negative turns the other way.
    pub angle: f32,
    /// Copies per turn (1 to [`MAX_SPIN_STEPS`]).
    pub steps: u32,
    /// Make disconnected copies instead of sweeping (as Spin Duplicate).
    pub duplicate: bool,
    /// Weld the last copy onto the original when the sweep ends where it
    /// started (one full turn without offset).
    pub merge_ends: bool,
    /// Translation along the axis per turn (per `angle`, a full revolution
    /// by default), in mesh units. Blender's "Screw" offset.
    pub offset_per_turn: f32,
    /// Number of turns (1 to [`MAX_SCREW_TURNS`]; Blender's "Iterations").
    pub turns: u32,
}

impl Default for ScrewOptions {
    fn default() -> Self {
        Self {
            axis_origin: Vec3::ZERO,
            axis: Vec3::Y,
            angle: TAU,
            steps: 16,
            duplicate: false,
            merge_ends: true,
            offset_per_turn: 0.0,
            turns: 1,
        }
    }
}

impl ScrewOptions {
    fn sweep(&self) -> Result<Sweep> {
        Sweep::new(
            self.axis_origin,
            self.axis,
            self.angle,
            self.steps,
            self.turns,
            self.offset_per_turn,
        )
    }
}

impl Mesh {
    /// Spin the selection around an axis (Blender's Spin).
    ///
    /// Selected faces sweep into a solid: walls on the selection's boundary
    /// edges, and for a selection not joined to unselected faces the original
    /// faces stay as the start cap and a copy becomes the end cap, wound so
    /// the solid faces outwards. A selection joined to the rest of the mesh is
    /// swept out of it like a repeated region extrusion (no start cap).
    /// Without selected faces, the selected open boundary edges (or boundary
    /// edges between selected vertex pairs) sweep into a surface attached to
    /// them; meshes store faces only, so Blender's loose-edge profiles do not
    /// exist. With `merge_ends`, a full turn welds its last step onto the
    /// original: solids close into manifolds (the coinciding caps are
    /// dropped) and surfaces of revolution have no seam duplicates. Profile
    /// vertices on the axis are shared by every step (walls there become
    /// triangles). Walls get UVs u = step / steps and v = arc length along
    /// the profile; caps and duplicates keep the source UVs.
    ///
    /// Returns the end of the sweep (the end cap faces, the last ring of
    /// edges, or the last duplicate), or every new wall when `merge_ends`
    /// closed a full turn. Fails without changing the mesh on an empty or
    /// invalid selection, interior (non-boundary) edges without faces,
    /// invalid options, a merged full turn of faces joined to the rest of the
    /// mesh (it would overlap itself), selected faces that form a closed
    /// surface, profile faces that lie along the spin direction, or a result
    /// over the two million vertex/face limit.
    pub fn spin(
        &mut self,
        selection: &MeshSelection,
        options: &SpinOptions,
    ) -> Result<MeshSelection> {
        let sweep = Sweep::new(
            options.axis_origin,
            options.axis,
            options.angle,
            options.steps,
            1,
            0.0,
        )?;
        self.validate()?;
        let profile = self.resolve_profile(selection)?;
        let (mesh, selection) =
            self.sweep_profile(&profile, &sweep, options.duplicate, options.merge_ends)?;
        *self = mesh;
        Ok(selection)
    }

    /// Screw the selection around an axis (Blender's Screw tool): a spin of
    /// `turns` turns of `angle` each, moving `offset_per_turn` along the
    /// axis per turn, with `steps` copies per turn. Profiles, caps, merging
    /// and the returned selection are as for [`Mesh::spin`]; merging only
    /// applies to a single full turn without offset.
    pub fn screw(
        &mut self,
        selection: &MeshSelection,
        options: &ScrewOptions,
    ) -> Result<MeshSelection> {
        let sweep = options.sweep()?;
        self.validate()?;
        let profile = self.resolve_profile(selection)?;
        let (mesh, selection) =
            self.sweep_profile(&profile, &sweep, options.duplicate, options.merge_ends)?;
        *self = mesh;
        Ok(selection)
    }

    /// The Screw modifier's result, leaving `self` unchanged: the whole mesh
    /// is the profile. Its open boundary edges sweep into walls (a surface of
    /// revolution, or a helix with `offset_per_turn`), and its faces are kept
    /// as the start cap and copied as the end cap so every component becomes
    /// a closed solid facing outwards. When the sweep is one merged full turn
    /// the caps coincide and neither is kept, so the result is the closed
    /// surface of revolution. With `duplicate` the result is the mesh plus
    /// rotated copies instead. Every component must have an open boundary
    /// (a closed mesh has nothing to sweep).
    pub fn screwed(&self, options: &ScrewOptions) -> Result<Mesh> {
        let sweep = options.sweep()?;
        self.validate()?;
        let faces: BTreeSet<usize> = (0..self.faces.len()).collect();
        let (mesh, _) = self.sweep_profile(
            &Profile::Faces(faces),
            &sweep,
            options.duplicate,
            options.merge_ends,
        )?;
        Ok(mesh)
    }

    fn resolve_profile(&self, selection: &MeshSelection) -> Result<Profile> {
        if !selection.faces.is_empty() {
            check_faces(self, &selection.faces)?;
            return Ok(Profile::Faces(selection.faces.clone()));
        }
        let topology = MeshTopology::new(self);
        let edges = if !selection.edges.is_empty() {
            selection.edges.clone()
        } else if !selection.vertices.is_empty() {
            ensure!(
                selection
                    .vertices
                    .iter()
                    .all(|&v| (v as usize) < self.positions.len()),
                "Selection contains a vertex that is not part of the mesh"
            );
            boundary_edges_between(&topology, &selection.vertices)?
        } else {
            bail!("Select faces, or open boundary edges, to spin");
        };
        let mut oriented = Vec::with_capacity(edges.len());
        for &[a, b] in &edges {
            let edge = topology.find_edge(a, b).filter(|_| a != b).ok_or_else(|| {
                anyhow::anyhow!("Selection contains an edge that is not part of the mesh")
            })?;
            ensure!(
                topology.is_boundary_edge(edge),
                "Edge {a}-{b} is not on an open boundary. Spin faces to sweep a solid, or open \
                 boundary edges to sweep a surface (meshes cannot store loose edges)"
            );
            let corner = topology.edge_corners(edge)[0] as usize;
            oriented.push(ProfileEdge {
                from: topology.corner_vertex(corner),
                to: topology.corner_vertex(topology.next_corner(corner)),
                face: topology.corner_face(corner),
            });
        }
        Ok(Profile::Edges(oriented))
    }

    fn sweep_profile(
        &self,
        profile: &Profile,
        sweep: &Sweep,
        duplicate: bool,
        merge: bool,
    ) -> Result<(Mesh, MeshSelection)> {
        let closing = merge && sweep.closes();
        if closing && !duplicate {
            ensure!(
                sweep.total_steps() >= 3,
                "A merged full turn needs at least three steps"
            );
        }
        match profile {
            Profile::Faces(faces) if duplicate => self.sweep_duplicate(faces, sweep, closing),
            Profile::Faces(faces) => self.sweep_faces(faces, sweep, closing),
            Profile::Edges(_) if duplicate => {
                bail!("Spin Duplicate copies faces; select faces (meshes cannot store loose edges)")
            }
            Profile::Edges(edges) => self.sweep_edges(edges, sweep, closing),
        }
    }

    fn sweep_faces(
        &self,
        faces: &BTreeSet<usize>,
        sweep: &Sweep,
        closing: bool,
    ) -> Result<(Mesh, MeshSelection)> {
        let (region, boundary) = self.region_boundary(faces)?;
        let topology = MeshTopology::new(self);
        let steps = sweep.total_steps() as usize;

        // Connected components of the selection, each swept on its own terms.
        let mut component: FxHashMap<usize, usize> = FxHashMap::default();
        let mut count = 0;
        for &seed in faces {
            if component.contains_key(&seed) {
                continue;
            }
            component.insert(seed, count);
            let mut stack = vec![seed];
            while let Some(face) = stack.pop() {
                for neighbor in topology.face_neighbors(face) {
                    if faces.contains(&neighbor) && !component.contains_key(&neighbor) {
                        component.insert(neighbor, count);
                        stack.push(neighbor);
                    }
                }
            }
            count += 1;
        }
        let mut attached = vec![false; count];
        let mut open = vec![false; count];
        for &([a, b], face) in &boundary {
            let c = component[&face];
            open[c] = true;
            if topology
                .find_edge(a, b)
                .is_some_and(|edge| topology.edge_face_count(edge) >= 2)
            {
                attached[c] = true;
            }
        }
        ensure!(
            open.iter().all(|&o| o),
            "The selected faces form a closed surface with no boundary edges to sweep"
        );
        ensure!(
            !closing || !attached.iter().any(|&a| a),
            "A merged full turn of faces joined to the rest of the mesh would overlap itself; \
             spin an isolated profile or turn off Merge Ends"
        );
        // How much of each component's area faces along the sweep. Walls face
        // away from the solid: an isolated profile facing along the sweep
        // becomes the end cap's direction ("forward"); an attached one always
        // continues the faces it replaces.
        let mut flux = vec![0.0f64; count];
        let mut crossing = vec![0.0f64; count];
        let mut scale = vec![0.0f64; count];
        for &face in faces {
            let c = component[&face];
            let polygon = &self.faces[face];
            let area = crate::mesh::polygon_normal(&self.positions, polygon);
            let centroid = polygon
                .iter()
                .map(|&v| self.positions[v as usize])
                .sum::<Vec3>()
                / polygon.len() as f32;
            let motion = sweep.transform(1, centroid) - centroid;
            let through = f64::from(area.dot(motion));
            flux[c] += through;
            crossing[c] += through.abs();
            scale[c] += f64::from(area.length() * motion.length());
        }
        let mut forward = vec![true; count];
        for c in 0..count {
            ensure!(
                scale[c] > 0.0 && crossing[c] > 1.0e-4 * scale[c],
                "The profile faces lie along the spin direction, so the sweep would have no \
                 volume; spin faces that face around the axis"
            );
            if !attached[c] {
                ensure!(
                    flux[c].abs() > 1.0e-4 * scale[c],
                    "The profile faces point both ways along the spin, so the sweep has no \
                     clear outside; spin a profile that faces one way around the axis"
                );
                forward[c] = flux[c] > 0.0;
            }
        }

        let rim: BTreeSet<u32> = boundary.iter().flat_map(|&([a, b], _)| [a, b]).collect();
        let interior: Vec<u32> = region.difference(&rim).copied().collect();
        let ring_vertices = rim
            .len()
            .saturating_mul(if closing { steps - 1 } else { steps });
        ensure_budget(
            self.positions
                .len()
                .saturating_add(ring_vertices)
                .saturating_add(if closing { 0 } else { interior.len() }),
            self.faces
                .len()
                .saturating_add(boundary.len().saturating_mul(steps))
                .saturating_add(faces.len()),
        )?;
        let tolerance = sweep.axis_tolerance(region.iter().map(|&v| self.positions[v as usize]));
        let mut builder = MeshBuilder::with_source_vertices(self);
        let rings = self.build_rings(&mut builder, &rim, sweep, closing, tolerance)?;

        for (index, face) in self.faces.iter().enumerate() {
            if !faces.contains(&index) {
                builder.add_face(face.clone(), Some(index));
                continue;
            }
            let c = component[&index];
            if attached[c] || closing {
                continue;
            }
            let start = builder.add_face(face.clone(), Some(index));
            if forward[c] {
                builder.reverse_face(start);
            }
        }
        let mut end_caps = Vec::new();
        if !closing {
            let mut end: FxHashMap<u32, u32> = rim.iter().map(|&v| (v, rings[&v][steps])).collect();
            for &vertex in &interior {
                let point = self.positions[vertex as usize];
                let index = if sweep.on_axis(point, tolerance) {
                    vertex
                } else {
                    let position = sweep.transform(steps as u32, point);
                    check_position(position)?;
                    builder.add_vertex(position, &[(vertex, 1.0)])
                };
                end.insert(vertex, index);
            }
            for &face in faces {
                let cap = self.faces[face].iter().map(|v| end[v]).collect();
                let index = builder.add_face(cap, Some(face));
                if !forward[component[&face]] {
                    builder.reverse_face(index);
                }
                end_caps.push(index);
            }
        }
        let edges: Vec<(u32, u32)> = boundary.iter().map(|&([a, b], _)| (a, b)).collect();
        let parameters = profile_parameters(&self.positions, &edges);
        let mut walls = Vec::new();
        let mut wall_uvs = Vec::new();
        for (&([a, b], face), &(va, vb)) in boundary.iter().zip(&parameters) {
            let (ra, rb) = (&rings[&a], &rings[&b]);
            let fw = forward[component[&face]];
            for k in 0..steps {
                let corners = if fw {
                    [
                        (ra[k], k, 1.0 - va),
                        (rb[k], k, 1.0 - vb),
                        (rb[k + 1], k + 1, 1.0 - vb),
                        (ra[k + 1], k + 1, 1.0 - va),
                    ]
                } else {
                    [
                        (rb[k], k, vb),
                        (ra[k], k, va),
                        (ra[k + 1], k + 1, va),
                        (rb[k + 1], k + 1, vb),
                    ]
                };
                if let Some((vertices, uvs)) = wall_polygon(corners, steps) {
                    let index = builder.add_face(vertices, Some(face));
                    walls.push(index);
                    wall_uvs.push((index, uvs));
                }
            }
        }
        let mut mesh = builder.finish_unchecked();
        set_face_uvs(&mut mesh, &wall_uvs);
        mesh.remove_unused_vertices();
        mesh.validate()?;
        let selected = if closing { walls } else { end_caps };
        let selection = MeshSelection::from_faces(selected).flush_down(&mesh);
        Ok((mesh, selection))
    }

    fn sweep_edges(
        &self,
        edges: &[ProfileEdge],
        sweep: &Sweep,
        closing: bool,
    ) -> Result<(Mesh, MeshSelection)> {
        let steps = sweep.total_steps() as usize;
        let vertices: BTreeSet<u32> = edges.iter().flat_map(|e| [e.from, e.to]).collect();
        ensure_budget(
            self.positions
                .len()
                .saturating_add(vertices.len().saturating_mul(if closing {
                    steps - 1
                } else {
                    steps
                })),
            self.faces
                .len()
                .saturating_add(edges.len().saturating_mul(steps)),
        )?;
        let tolerance = sweep.axis_tolerance(vertices.iter().map(|&v| self.positions[v as usize]));
        let mut builder = MeshBuilder::from_source(self);
        let rings = self.build_rings(&mut builder, &vertices, sweep, closing, tolerance)?;
        let pairs: Vec<(u32, u32)> = edges.iter().map(|e| (e.from, e.to)).collect();
        let parameters = profile_parameters(&self.positions, &pairs);
        let mut walls = Vec::new();
        let mut wall_uvs = Vec::new();
        for (edge, &(va, vb)) in edges.iter().zip(&parameters) {
            let (ra, rb) = (&rings[&edge.from], &rings[&edge.to]);
            for k in 0..steps {
                // Opposite to the face's use of the edge, so the surface
                // continues the face with consistent winding.
                let corners = [
                    (rb[k], k, vb),
                    (ra[k], k, va),
                    (ra[k + 1], k + 1, va),
                    (rb[k + 1], k + 1, vb),
                ];
                if let Some((polygon, uvs)) = wall_polygon(corners, steps) {
                    let index = builder.add_face(polygon, Some(edge.face));
                    walls.push(index);
                    wall_uvs.push((index, uvs));
                }
            }
        }
        ensure!(
            !walls.is_empty(),
            "The profile lies on the spin axis, so there is nothing to sweep"
        );
        let mut mesh = builder.finish_unchecked();
        set_face_uvs(&mut mesh, &wall_uvs);
        mesh.validate()?;
        let selection = if closing {
            MeshSelection::from_faces(walls).flush_down(&mesh)
        } else {
            MeshSelection::from_edges(
                edges
                    .iter()
                    .map(|e| [rings[&e.from][steps], rings[&e.to][steps]]),
            )
            .flush(&mesh, SelectMode::Edge)
        };
        Ok((mesh, selection))
    }

    fn sweep_duplicate(
        &self,
        faces: &BTreeSet<usize>,
        sweep: &Sweep,
        closing: bool,
    ) -> Result<(Mesh, MeshSelection)> {
        let steps = sweep.total_steps() as usize;
        let copies = if closing { steps - 1 } else { steps };
        ensure!(
            copies >= 1,
            "Spin Duplicate of a full turn needs at least two steps"
        );
        let vertices: BTreeSet<u32> = faces
            .iter()
            .flat_map(|&f| self.faces[f].iter().copied())
            .collect();
        ensure_budget(
            self.positions
                .len()
                .saturating_add(vertices.len().saturating_mul(copies)),
            self.faces
                .len()
                .saturating_add(faces.len().saturating_mul(copies)),
        )?;
        let mut builder = MeshBuilder::from_source(self);
        let mut last = Vec::with_capacity(faces.len());
        let mut copy: FxHashMap<u32, u32> = FxHashMap::default();
        for k in 1..=copies {
            copy.clear();
            for &vertex in &vertices {
                let position = sweep.transform(k as u32, self.positions[vertex as usize]);
                check_position(position)?;
                copy.insert(vertex, builder.add_vertex(position, &[(vertex, 1.0)]));
            }
            for &face in faces {
                let polygon = self.faces[face].iter().map(|v| copy[v]).collect();
                let index = builder.add_face(polygon, Some(face));
                if k == copies {
                    last.push(index);
                }
            }
        }
        let mesh = builder.finish()?;
        let selection = MeshSelection::from_faces(last).flush_down(&mesh);
        Ok((mesh, selection))
    }

    /// For each profile vertex, its output vertex at every step `0..=steps`.
    /// Step 0 is the vertex itself; axis vertices are shared by every step
    /// and a closing sweep reuses step 0 as its last step.
    fn build_rings(
        &self,
        builder: &mut MeshBuilder,
        vertices: &BTreeSet<u32>,
        sweep: &Sweep,
        closing: bool,
        tolerance: f32,
    ) -> Result<FxHashMap<u32, Vec<u32>>> {
        let steps = sweep.total_steps() as usize;
        let mut rings: FxHashMap<u32, Vec<u32>> = vertices
            .iter()
            .map(|&v| {
                let mut ring = Vec::with_capacity(steps + 1);
                ring.push(v);
                (v, ring)
            })
            .collect();
        let shared: BTreeSet<u32> = vertices
            .iter()
            .copied()
            .filter(|&v| sweep.on_axis(self.positions[v as usize], tolerance))
            .collect();
        for k in 1..=steps {
            for &vertex in vertices {
                let index = if (k == steps && closing) || shared.contains(&vertex) {
                    vertex
                } else {
                    let position = sweep.transform(k as u32, self.positions[vertex as usize]);
                    check_position(position)?;
                    builder.add_vertex(position, &[(vertex, 1.0)])
                };
                if let Some(ring) = rings.get_mut(&vertex) {
                    ring.push(index);
                }
            }
        }
        Ok(rings)
    }
}

/// What a spin sweeps.
enum Profile {
    Faces(BTreeSet<usize>),
    Edges(Vec<ProfileEdge>),
}

/// An open boundary edge as its face uses it (`from` to `to`).
struct ProfileEdge {
    from: u32,
    to: u32,
    face: usize,
}

/// A validated sweep: `steps * turns` steps of `angle / steps` radians and
/// `offset_per_turn / steps` along the axis each.
struct Sweep {
    origin: Vec3,
    axis: Vec3,
    angle: f32,
    steps: u32,
    turns: u32,
    offset_per_turn: f32,
}

impl Sweep {
    fn new(
        origin: Vec3,
        axis: Vec3,
        angle: f32,
        steps: u32,
        turns: u32,
        offset_per_turn: f32,
    ) -> Result<Self> {
        ensure!(
            origin.is_finite() && origin.abs().max_element() <= COORDINATE_LIMIT,
            "The spin axis origin must be finite"
        );
        ensure!(
            axis.is_finite() && axis.length() > 1.0e-6,
            "The spin axis must be a finite, nonzero direction"
        );
        ensure!(
            angle.is_finite() && angle.abs() > 1.0e-6 && angle.abs() <= TAU + 1.0e-4,
            "The spin angle must be nonzero and at most one full turn"
        );
        ensure!(
            (1..=MAX_SPIN_STEPS).contains(&steps),
            "Spin steps must be between 1 and {MAX_SPIN_STEPS}"
        );
        ensure!(
            (1..=MAX_SCREW_TURNS).contains(&turns),
            "Screw turns must be between 1 and {MAX_SCREW_TURNS}"
        );
        ensure!(
            u64::from(steps) * u64::from(turns) <= u64::from(MAX_SWEEP_STEPS),
            "A sweep can have at most {MAX_SWEEP_STEPS} steps in total"
        );
        ensure!(
            offset_per_turn.is_finite() && offset_per_turn.abs() <= 1.0e7,
            "The screw offset must be finite"
        );
        Ok(Self {
            origin,
            axis: axis.normalize(),
            angle,
            steps,
            turns,
            offset_per_turn,
        })
    }

    fn total_steps(&self) -> u32 {
        self.steps * self.turns
    }

    /// Whether the last step lands exactly on the start.
    fn closes(&self) -> bool {
        self.turns == 1 && self.offset_per_turn == 0.0 && (self.angle.abs() - TAU).abs() <= 1.0e-4
    }

    /// `point` moved to sweep step `step`.
    fn transform(&self, step: u32, point: Vec3) -> Vec3 {
        let turns = f64::from(step) / f64::from(self.steps);
        let theta = (f64::from(self.angle) * turns).rem_euclid(std::f64::consts::TAU);
        let rotation = Quat::from_axis_angle(self.axis, theta as f32);
        let lift = (f64::from(self.offset_per_turn) * turns) as f32;
        self.origin + rotation * (point - self.origin) + self.axis * lift
    }

    /// Distance from the axis under which a profile vertex counts as lying on
    /// it, relative to the profile's size.
    fn axis_tolerance(&self, points: impl Iterator<Item = Vec3>) -> f32 {
        let size = points
            .map(|p| (p - self.origin).length())
            .fold(1.0f32, f32::max);
        size * 1.0e-5
    }

    /// Whether `point` stays put at every step (on the axis, no offset).
    fn on_axis(&self, point: Vec3, tolerance: f32) -> bool {
        if self.offset_per_turn != 0.0 {
            return false;
        }
        let d = point - self.origin;
        (d - self.axis * d.dot(self.axis)).length() <= tolerance
    }
}

/// A wall quad from `(vertex, step, v)` corners `[x_k, y_k, y_k+1, x_k+1]`,
/// collapsing corners that share an axis vertex into one (a triangle).
/// Returns the polygon and its corner UVs, or `None` if nothing is left.
fn wall_polygon(corners: [(u32, usize, f32); 4], steps: usize) -> Option<(Vec<u32>, Vec<Vec2>)> {
    let u = |k: usize| k as f32 / steps as f32;
    let uv = |c: (u32, usize, f32)| Vec2::new(u(c.1), c.2);
    let merged =
        |a: (u32, usize, f32), b: (u32, usize, f32)| Vec2::new((u(a.1) + u(b.1)) * 0.5, a.2);
    let [c0, c1, c2, c3] = corners;
    let first_pole = c0.0 == c3.0;
    let second_pole = c1.0 == c2.0;
    if first_pole && second_pole {
        return None;
    }
    let mut vertices = Vec::with_capacity(4);
    let mut uvs = Vec::with_capacity(4);
    if first_pole {
        vertices.extend([c0.0, c1.0, c2.0]);
        uvs.extend([merged(c0, c3), uv(c1), uv(c2)]);
    } else if second_pole {
        vertices.extend([c0.0, c1.0, c3.0]);
        uvs.extend([uv(c0), merged(c1, c2), uv(c3)]);
    } else {
        vertices.extend([c0.0, c1.0, c2.0, c3.0]);
        uvs.extend([uv(c0), uv(c1), uv(c2), uv(c3)]);
    }
    Some((vertices, uvs))
}

/// Overwrite the corner UVs of `faces` in every UV map.
fn set_face_uvs(mesh: &mut Mesh, faces: &[(usize, Vec<Vec2>)]) {
    for map in &mut mesh.attributes.uv_maps {
        for (face, uvs) in faces {
            if let Some(slot) = map.uvs.get_mut(*face)
                && slot.len() == uvs.len()
            {
                slot.clone_from(uvs);
            }
        }
    }
}

/// Normalized arc length along each chain of directed profile edges: for
/// edge `i` (`a` to `b`), the parameter at `a` and at `b`. Chains start at
/// vertices with no incoming edge; closed loops start at their first edge
/// and run from 0 to 1, so the loop's seam is split per corner.
fn profile_parameters(positions: &[Vec3], edges: &[(u32, u32)]) -> Vec<(f32, f32)> {
    let mut outgoing: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
    let mut has_incoming: BTreeSet<u32> = BTreeSet::new();
    for (index, &(a, b)) in edges.iter().enumerate() {
        outgoing.entry(a).or_default().push(index);
        has_incoming.insert(b);
    }
    let mut visited = vec![false; edges.len()];
    let mut parameters = vec![(0.0, 0.0); edges.len()];
    let starts: Vec<usize> = (0..edges.len())
        .filter(|&i| !has_incoming.contains(&edges[i].0))
        .chain(0..edges.len())
        .collect();
    let length = |i: usize| {
        let (a, b) = edges[i];
        positions[a as usize].distance(positions[b as usize])
    };
    for start in starts {
        if visited[start] {
            continue;
        }
        let mut chain = vec![start];
        visited[start] = true;
        let mut current = start;
        while let Some(&next) = outgoing
            .get(&edges[current].1)
            .and_then(|list| list.iter().find(|&&e| !visited[e]))
        {
            visited[next] = true;
            chain.push(next);
            current = next;
        }
        let total: f32 = chain.iter().map(|&i| length(i)).sum();
        let mut along = 0.0;
        for &i in &chain {
            let step = length(i);
            parameters[i] = if total > 0.0 {
                (along / total, (along + step) / total)
            } else {
                (0.0, 0.0)
            };
            along += step;
        }
    }
    parameters
}
