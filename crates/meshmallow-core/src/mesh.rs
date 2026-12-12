use crate::{MeshAttributes, MeshBuilder, MeshTopology, UvMap};
use anyhow::{Result, ensure};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primitive {
    Cube,
    Sphere,
    Cylinder,
    Torus,
    Plane,
}

impl Primitive {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cube => "Cube",
            Self::Sphere => "Sphere",
            Self::Cylinder => "Cylinder",
            Self::Torus => "Torus",
            Self::Plane => "Plane",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Mesh {
    pub positions: Vec<Vec3>,
    pub faces: Vec<Vec<u32>>,
    /// Optional face group per polygon, either empty or one entry per face.
    /// CAD parts tessellate each B-rep face into a group of polygons: picking
    /// maps a polygon back to its B-rep face, and wireframe/selection overlays
    /// draw only the edges between groups ([`Mesh::display_edges`]), never the
    /// tessellation diagonals inside a curved face. Ordinary editable meshes
    /// leave this empty; older files deserialize without it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<u32>,
    /// UV maps, vertex weight layers and edge flags. Optional: files written
    /// before attributes existed load with none, and a mesh without any
    /// serializes exactly as before. See [`crate::attributes`].
    #[serde(default, skip_serializing_if = "MeshAttributes::is_empty")]
    pub attributes: MeshAttributes,
}

/// Reuse face-sized scratch storage across a mesh pass. Rendering, picking and
/// validation visit every face, so allocating these buffers per face is costly.
#[derive(Default)]
pub(crate) struct Triangulation {
    points: Vec<Vec2>,
    remaining: Vec<usize>,
    triangles: Vec<[u32; 3]>,
}

impl Mesh {
    pub fn primitive(primitive: Primitive) -> Self {
        match primitive {
            Primitive::Cube => Self::cube(),
            Primitive::Sphere => Self::sphere(32, 16),
            Primitive::Cylinder => Self::cylinder(32),
            Primitive::Torus => Self::torus(48, 16),
            Primitive::Plane => {
                let mut plane = Self::new(
                    vec![
                        Vec3::new(-1., 0., -1.),
                        Vec3::new(-1., 0., 1.),
                        Vec3::new(1., 0., 1.),
                        Vec3::new(1., 0., -1.),
                    ],
                    vec![vec![0, 1, 2, 3]],
                );
                plane.set_uv_map(
                    "UVMap",
                    vec![vec![
                        Vec2::new(0., 1.),
                        Vec2::new(0., 0.),
                        Vec2::new(1., 0.),
                        Vec2::new(1., 1.),
                    ]],
                );
                plane
            }
        }
    }

    /// A mesh without face groups or attributes.
    pub fn new(positions: Vec<Vec3>, faces: Vec<Vec<u32>>) -> Self {
        Self {
            positions,
            faces,
            groups: Vec::new(),
            attributes: MeshAttributes::default(),
        }
    }

    /// Replace or add the UV map `name` and make it active. Used by
    /// generators; `uvs` must hold one coordinate per face corner.
    fn set_uv_map(&mut self, name: &str, uvs: Vec<Vec<Vec2>>) {
        let map = UvMap {
            name: name.into(),
            uvs,
        };
        match self.attributes.uv_maps.iter().position(|m| m.name == name) {
            Some(index) => {
                self.attributes.uv_maps[index] = map;
                self.attributes.active_uv_map = index;
            }
            None => {
                self.attributes.uv_maps.push(map);
                self.attributes.active_uv_map = self.attributes.uv_maps.len() - 1;
            }
        }
    }

    /// Whether `groups` assigns a group to every face.
    pub fn has_groups(&self) -> bool {
        !self.groups.is_empty() && self.groups.len() == self.faces.len()
    }

    /// The group of `face`, or the face index itself for ungrouped meshes.
    pub fn face_group(&self, face: usize) -> Option<u32> {
        if self.has_groups() {
            self.groups.get(face).copied()
        } else {
            (face < self.faces.len()).then_some(face as u32)
        }
    }

    /// Ear clipping preserves the winding of simple concave polygons. Quads
    /// and larger faces stay polygons in the editable mesh.
    pub fn triangles(&self) -> Vec<[u32; 3]> {
        let mut scratch = Triangulation::default();
        let mut triangles = Vec::with_capacity(self.triangle_capacity());
        for face in &self.faces {
            triangles.extend_from_slice(self.triangulate_face(face, &mut scratch));
        }
        triangles
    }

    /// Triangles with their original polygon index, for face picking.
    pub fn triangles_with_faces(&self) -> Vec<([u32; 3], usize)> {
        let mut scratch = Triangulation::default();
        let mut triangles = Vec::with_capacity(self.triangle_capacity());
        for (index, face) in self.faces.iter().enumerate() {
            triangles.extend(
                self.triangulate_face(face, &mut scratch)
                    .iter()
                    .map(|&triangle| (triangle, index)),
            );
        }
        triangles
    }

    fn triangle_capacity(&self) -> usize {
        self.faces
            .iter()
            .map(|face| face.len().saturating_sub(2))
            .sum()
    }

    pub fn edges(&self) -> Vec<[u32; 2]> {
        let mut edges = BTreeSet::new();
        for face in &self.faces {
            for (&a, &b) in face
                .iter()
                .zip(face.iter().cycle().skip(1))
                .take(face.len())
            {
                if a != b {
                    edges.insert(edge_key(a, b));
                }
            }
        }
        edges.into_iter().map(|(a, b)| [a, b]).collect()
    }

    /// Edges to draw in wireframe and selection overlays. Without face groups
    /// these are exactly [`Mesh::edges`]. With groups, an edge shared only by
    /// polygons of one group is interior to that group (a tessellation
    /// diagonal or a smooth seam) and is omitted.
    pub fn display_edges(&self) -> Vec<[u32; 2]> {
        if !self.has_groups() {
            return self.edges();
        }
        // (group of the first polygon, uses, every use in that group)
        let mut uses: BTreeMap<(u32, u32), (u32, u32, bool)> = BTreeMap::new();
        for (face, group) in self.faces.iter().zip(&self.groups) {
            for (&a, &b) in face
                .iter()
                .zip(face.iter().cycle().skip(1))
                .take(face.len())
            {
                if a == b {
                    continue;
                }
                uses.entry(edge_key(a, b))
                    .and_modify(|(first, count, same)| {
                        *count += 1;
                        *same &= *first == *group;
                    })
                    .or_insert((*group, 1, true));
            }
        }
        uses.into_iter()
            .filter(|(_, (_, count, same))| *count < 2 || !same)
            .map(|((a, b), _)| [a, b])
            .collect()
    }

    pub fn face_normal(&self, face: usize) -> Vec3 {
        self.faces
            .get(face)
            .map(|face| polygon_normal(&self.positions, face).normalize_or_zero())
            .unwrap_or(Vec3::ZERO)
    }

    /// Catmull–Clark subdivision, including the cubic boundary rule for open
    /// meshes. A non-manifold edge is held at its midpoint. On invalid input or
    /// exhausted geometry budget, leaves the mesh unchanged; interactive tools
    /// should use `subdivide_checked` to present the error to the user.
    pub fn subdivide(&mut self) {
        let _ = self.subdivide_checked();
    }

    pub fn subdivide_checked(&mut self) -> Result<()> {
        self.validate()?;
        let output_faces: usize = self.faces.iter().map(Vec::len).sum();
        ensure!(
            output_faces <= 2_000_000,
            "Subdivision would exceed the two million face limit"
        );
        let topology = MeshTopology::new(self);
        let edge_count = topology.edge_count();
        ensure!(
            self.positions.len() + edge_count + self.faces.len() <= 2_000_000,
            "Subdivision would exceed the two million vertex limit"
        );
        let face_points: Vec<Vec3> = self
            .faces
            .iter()
            .map(|face| {
                face.iter()
                    .map(|&i| self.positions[i as usize])
                    .sum::<Vec3>()
                    / face.len() as f32
            })
            .collect();
        let mut builder = MeshBuilder::new(self);
        for (index, &point) in self.positions.iter().enumerate() {
            let vertex = index as u32;
            let edges = topology.vertex_edges(vertex);
            let mut boundary = [0u32; 2];
            let mut boundary_count = 0;
            let mut manifold = true;
            for &edge in edges {
                match topology.edge_face_count(edge as usize) {
                    1 => {
                        if boundary_count < 2 {
                            boundary[boundary_count] = topology.other_vertex(edge as usize, vertex);
                        }
                        boundary_count += 1;
                    }
                    2 => {}
                    _ => manifold = false,
                }
            }
            let position = if edges.is_empty() {
                point
            } else if boundary_count == 2 {
                (point * 6.0
                    + self.positions[boundary[0] as usize]
                    + self.positions[boundary[1] as usize])
                    / 8.0
            } else if boundary_count == 0
                && manifold
                && topology.vertex_corners(vertex).len() == edges.len()
            {
                let n = edges.len() as f32;
                let f = topology
                    .vertex_faces(vertex)
                    .map(|face| face_points[face])
                    .sum::<Vec3>()
                    / n;
                let r = topology
                    .vertex_neighbors(vertex)
                    .map(|other| (point + self.positions[other as usize]) * 0.5)
                    .sum::<Vec3>()
                    / n;
                (f + 2.0 * r + (n - 3.0) * point) / n
            } else {
                point
            };
            builder.add_vertex(position, &[(vertex, 1.0)]);
        }
        // Number edge points in sorted edge order so output is deterministic
        // regardless of face order.
        let mut order: Vec<usize> = (0..edge_count).collect();
        order.sort_unstable_by_key(|&edge| topology.edge(edge));
        let mut edge_vertex = vec![0u32; edge_count];
        for edge in order {
            let [a, b] = topology.edge(edge);
            let midpoint = self.positions[a as usize] + self.positions[b as usize];
            let point = if topology.edge_face_count(edge) == 2 {
                let mut faces = topology.edge_faces(edge);
                let (first, second) = (faces.next().unwrap(), faces.next().unwrap());
                (midpoint + face_points[first] + face_points[second]) * 0.25
            } else {
                midpoint * 0.5
            };
            edge_vertex[edge] = builder.add_vertex(point, &[(a, 0.5), (b, 0.5)]);
        }
        let face_offset = builder.vertex_count() as u32;
        let mut mix = Vec::new();
        for (index, face) in self.faces.iter().enumerate() {
            mix.clear();
            if builder.tracking() {
                let weight = 1.0 / face.len() as f32;
                mix.extend(face.iter().map(|&v| (v, weight)));
            }
            builder.add_vertex(face_points[index], &mix);
        }
        for (index, face) in self.faces.iter().enumerate() {
            let edges = topology.face_edges(index);
            let n = face.len();
            for corner in 0..n {
                builder.add_face(
                    vec![
                        face[corner],
                        edge_vertex[edges[corner] as usize],
                        face_offset + index as u32,
                        edge_vertex[edges[(corner + n - 1) % n] as usize],
                    ],
                    Some(index),
                );
            }
        }
        let output = builder.finish()?;
        *self = output;
        Ok(())
    }

    /// Move a polygon along its outward normal and connect its old boundary to
    /// the new cap. The original polygon is replaced, never left inside a solid.
    /// Corner attributes of the cap are kept; the walls interpolate them.
    pub fn extrude_face(&mut self, face: usize, distance: f32) -> Result<()> {
        ensure!(
            distance.is_finite() && distance.abs() > 1.0e-6,
            "Extrusion distance must be finite and nonzero"
        );
        self.validate()?;
        let source = self
            .faces
            .get(face)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Face does not exist"))?;
        let normal = polygon_normal(&self.positions, &source).normalize_or_zero();
        ensure!(normal != Vec3::ZERO, "Cannot extrude a degenerate face");
        ensure!(
            self.positions.len() + source.len() <= 2_000_000
                && self.faces.len() + source.len() <= 2_000_000,
            "Mesh vertex/face limit exceeded"
        );
        let new_positions: Vec<_> = source
            .iter()
            .map(|&index| self.positions[index as usize] + normal * distance)
            .collect();
        ensure!(
            new_positions
                .iter()
                .zip(&source)
                .all(|(&point, &index)| point.is_finite()
                    && point.abs().max_element() <= 1.0e8
                    && point != self.positions[index as usize]),
            "Extrusion exceeds mesh coordinate range or precision"
        );
        let mut builder = MeshBuilder::from_source(self);
        let cap: Vec<u32> = source
            .iter()
            .zip(new_positions)
            .map(|(&index, point)| builder.add_vertex(point, &[(index, 1.0)]))
            .collect();
        builder.set_face(face, cap.clone(), Some(face));
        for (i, &a) in source.iter().enumerate() {
            let j = (i + 1) % source.len();
            builder.add_face(vec![a, source[j], cap[j], cap[i]], Some(face));
        }
        let mut output = builder.finish_unchecked();
        // Adding faces invalidates per-face groups; editable meshes have none.
        output.groups.clear();
        *self = output;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(!self.positions.is_empty(), "Mesh has no vertices");
        ensure!(!self.faces.is_empty(), "Mesh has no faces");
        ensure!(
            self.positions.len() <= 2_000_000 && self.faces.len() <= 2_000_000,
            "Mesh exceeds the two million vertex/face limit"
        );
        ensure!(
            self.positions
                .iter()
                .all(|p| p.is_finite() && p.abs().max_element() <= 1.0e8),
            "Mesh contains a non-finite or out-of-range position"
        );
        ensure!(
            self.groups.is_empty() || self.groups.len() == self.faces.len(),
            "Mesh face groups must be empty or one per face"
        );
        let mut unique = Vec::new();
        let mut scratch = Triangulation::default();
        for (index, face) in self.faces.iter().enumerate() {
            ensure!(
                (3..=4096).contains(&face.len()),
                "Face {index} must have 3–4096 vertices"
            );
            ensure!(
                face.iter().all(|&i| (i as usize) < self.positions.len()),
                "Face {index} references a missing vertex"
            );
            unique.clear();
            unique.extend_from_slice(face);
            unique.sort_unstable();
            ensure!(
                unique.windows(2).all(|pair| pair[0] != pair[1]),
                "Face {index} repeats a vertex"
            );
            let normal = polygon_normal(&self.positions, face);
            ensure!(
                normal.length_squared() > 1.0e-20,
                "Face {index} has zero area"
            );
            self.project_face(face, normal, &mut scratch.points);
            ensure!(
                simple_polygon(&scratch.points),
                "Face {index} has overlapping or intersecting edges"
            );
            scratch.triangulate(face);
            ensure!(
                scratch.triangles.len() == face.len() - 2,
                "Face {index} is self-intersecting or cannot be triangulated"
            );
        }
        self.validate_attributes()
    }

    pub(crate) fn triangulate_face<'a>(
        &self,
        face: &[u32],
        scratch: &'a mut Triangulation,
    ) -> &'a [[u32; 3]] {
        scratch.triangles.clear();
        if face.len() < 3 || face.iter().any(|&i| i as usize >= self.positions.len()) {
            return &scratch.triangles;
        }
        if face.len() == 3 {
            scratch.triangles.push([face[0], face[1], face[2]]);
        } else {
            self.project_face(
                face,
                polygon_normal(&self.positions, face),
                &mut scratch.points,
            );
            scratch.triangulate(face);
        }
        &scratch.triangles
    }

    fn project_face(&self, face: &[u32], normal: Vec3, points: &mut Vec<Vec2>) {
        let normal = normal.abs();
        let axis = if normal.x >= normal.y && normal.x >= normal.z {
            0
        } else if normal.y >= normal.z {
            1
        } else {
            2
        };
        let origin = self.positions[face[0] as usize];
        points.clear();
        points.extend(face.iter().map(|&index| {
            let p = self.positions[index as usize] - origin;
            match axis {
                0 => Vec2::new(p.y, p.z),
                1 => Vec2::new(p.z, p.x),
                _ => Vec2::new(p.x, p.y),
            }
        }));
    }

    fn cube() -> Self {
        let mut cube = Self::new(
            vec![
                Vec3::new(-1., -1., -1.),
                Vec3::new(1., -1., -1.),
                Vec3::new(1., 1., -1.),
                Vec3::new(-1., 1., -1.),
                Vec3::new(-1., -1., 1.),
                Vec3::new(1., -1., 1.),
                Vec3::new(1., 1., 1.),
                Vec3::new(-1., 1., 1.),
            ],
            vec![
                vec![0, 3, 2, 1],
                vec![4, 5, 6, 7],
                vec![0, 1, 5, 4],
                vec![3, 7, 6, 2],
                vec![0, 4, 7, 3],
                vec![1, 2, 6, 5],
            ],
        );
        // Each side fills one cell of a 3 x 2 grid, unmirrored.
        let uvs = (0..cube.faces.len())
            .map(|face| {
                let cell = Vec2::new((face % 3) as f32 / 3.0, (face / 3) as f32 / 2.0);
                planar_uvs(&cube.positions, &cube.faces[face])
                    .into_iter()
                    .map(|uv| cell + uv * Vec2::new(1.0 / 3.0, 0.5))
                    .collect()
            })
            .collect();
        cube.set_uv_map("UVMap", uvs);
        cube
    }

    /// A UV sphere with an equirectangular UV map (u around, v up).
    fn sphere(segments: u32, rings: u32) -> Self {
        let mut positions = vec![Vec3::Y];
        for ring in 1..rings {
            let theta = std::f32::consts::PI * ring as f32 / rings as f32;
            for segment in 0..segments {
                let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
                positions.push(Vec3::new(
                    theta.sin() * phi.cos(),
                    theta.cos(),
                    theta.sin() * phi.sin(),
                ));
            }
        }
        let south = positions.len() as u32;
        positions.push(-Vec3::Y);
        let mut faces = Vec::new();
        let mut uvs = Vec::new();
        let (segs, rings_f) = (segments as f32, rings as f32);
        // Angle increases towards -u so textures read unmirrored from outside.
        let uv = |segment: f32, ring: f32| Vec2::new(1.0 - segment / segs, 1.0 - ring / rings_f);
        for s in 0..segments {
            let n = (s + 1) % segments;
            let (sf, nf) = (s as f32, s as f32 + 1.0);
            faces.push(vec![0, 1 + n, 1 + s]);
            uvs.push(vec![uv(sf + 0.5, 0.0), uv(nf, 1.0), uv(sf, 1.0)]);
            for r in 0..rings - 2 {
                let row = 1 + r * segments;
                faces.push(vec![
                    row + s,
                    row + n,
                    row + segments + n,
                    row + segments + s,
                ]);
                let (top, bottom) = (r as f32 + 1.0, r as f32 + 2.0);
                uvs.push(vec![
                    uv(sf, top),
                    uv(nf, top),
                    uv(nf, bottom),
                    uv(sf, bottom),
                ]);
            }
            let last = 1 + (rings - 2) * segments;
            faces.push(vec![south, last + s, last + n]);
            let ring = rings_f - 1.0;
            uvs.push(vec![uv(sf + 0.5, rings_f), uv(sf, ring), uv(nf, ring)]);
        }
        let mut sphere = Self::new(positions, faces);
        sphere.set_uv_map("UVMap", uvs);
        sphere
    }

    /// A capped cylinder. The side wraps the top half of UV space; the caps
    /// are discs in the lower half.
    fn cylinder(segments: u32) -> Self {
        let mut positions = Vec::new();
        for y in [-1.0, 1.0] {
            for segment in 0..segments {
                let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
                positions.push(Vec3::new(phi.cos(), y, phi.sin()));
            }
        }
        let mut faces = Vec::new();
        let mut uvs = Vec::new();
        let segs = segments as f32;
        for s in 0..segments {
            let n = (s + 1) % segments;
            faces.push(vec![s, s + segments, n + segments, n]);
            let (u0, u1) = (1.0 - s as f32 / segs, 1.0 - (s as f32 + 1.0) / segs);
            uvs.push(vec![
                Vec2::new(u0, 0.5),
                Vec2::new(u0, 1.0),
                Vec2::new(u1, 1.0),
                Vec2::new(u1, 0.5),
            ]);
        }
        let mut cylinder = Self::new(positions, faces);
        for (cap, offset) in [
            ((0..segments).collect::<Vec<u32>>(), Vec2::new(0.0, 0.0)),
            (
                (segments..segments * 2).rev().collect(),
                Vec2::new(0.5, 0.0),
            ),
        ] {
            uvs.push(
                planar_uvs(&cylinder.positions, &cap)
                    .into_iter()
                    .map(|uv| offset + uv * 0.5)
                    .collect(),
            );
            cylinder.faces.push(cap);
        }
        cylinder.set_uv_map("UVMap", uvs);
        cylinder
    }

    /// A torus with u around the ring and v around the tube.
    fn torus(segments: u32, sides: u32) -> Self {
        let mut positions = Vec::new();
        for segment in 0..segments {
            let phi = std::f32::consts::TAU * segment as f32 / segments as f32;
            for side in 0..sides {
                let theta = std::f32::consts::TAU * side as f32 / sides as f32;
                let radial = 0.85 + 0.28 * theta.cos();
                positions.push(Vec3::new(
                    radial * phi.cos(),
                    0.28 * theta.sin(),
                    radial * phi.sin(),
                ));
            }
        }
        let mut faces = Vec::new();
        let mut uvs = Vec::new();
        let (segs, sides_f) = (segments as f32, sides as f32);
        for s in 0..segments {
            for t in 0..sides {
                let next_s = (s + 1) % segments;
                let next_t = (t + 1) % sides;
                faces.push(vec![
                    s * sides + t,
                    s * sides + next_t,
                    next_s * sides + next_t,
                    next_s * sides + t,
                ]);
                let (u0, u1) = (1.0 - s as f32 / segs, 1.0 - (s as f32 + 1.0) / segs);
                let (v0, v1) = (t as f32 / sides_f, (t as f32 + 1.0) / sides_f);
                uvs.push(vec![
                    Vec2::new(u0, v0),
                    Vec2::new(u0, v1),
                    Vec2::new(u1, v1),
                    Vec2::new(u1, v0),
                ]);
            }
        }
        let mut torus = Self::new(positions, faces);
        torus.set_uv_map("UVMap", uvs);
        torus
    }
}

/// UVs of a planar polygon projected onto its own plane and scaled into the
/// unit square, oriented so a counter-clockwise face (seen from its front)
/// stays counter-clockwise in UV space. "Up" is +Y, or -Z for faces that
/// point along Y.
pub(crate) fn planar_uvs(positions: &[Vec3], face: &[u32]) -> Vec<Vec2> {
    let normal = polygon_normal(positions, face).normalize_or_zero();
    let up = if normal.y.abs() > 0.9 {
        -Vec3::Z * normal.y.signum()
    } else {
        Vec3::Y
    };
    let bitangent = (up - normal * up.dot(normal)).normalize_or_zero();
    let tangent = bitangent.cross(normal);
    let points: Vec<Vec2> = face
        .iter()
        .map(|&i| {
            let p = positions[i as usize];
            Vec2::new(p.dot(tangent), p.dot(bitangent))
        })
        .collect();
    let low = points
        .iter()
        .copied()
        .fold(Vec2::splat(f32::INFINITY), Vec2::min);
    let high = points
        .iter()
        .copied()
        .fold(Vec2::splat(f32::NEG_INFINITY), Vec2::max);
    let size = (high - low).max(Vec2::splat(1.0e-12));
    points.into_iter().map(|p| (p - low) / size).collect()
}

impl Triangulation {
    /// Clip the already projected polygon, retaining the original ear order.
    fn triangulate(&mut self, face: &[u32]) {
        self.triangles.clear();
        if face.len() == 3 {
            self.triangles.push([face[0], face[1], face[2]]);
            return;
        }
        let points = &self.points;
        let area: f64 = points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .take(points.len())
            .map(|(a, b)| a.x as f64 * b.y as f64 - a.y as f64 * b.x as f64)
            .sum();
        if area.abs() < 1.0e-20 {
            return;
        }
        let sign = area.signum();
        let remaining = &mut self.remaining;
        remaining.clear();
        remaining.extend(0..face.len());
        while remaining.len() > 3 {
            let mut found = false;
            for i in 0..remaining.len() {
                let a = remaining[(i + remaining.len() - 1) % remaining.len()];
                let b = remaining[i];
                let c = remaining[(i + 1) % remaining.len()];
                if cross(points[a], points[b], points[c]) * sign <= 1.0e-14 {
                    continue;
                }
                if remaining.iter().any(|&p| {
                    p != a
                        && p != b
                        && p != c
                        && in_triangle(points[p], points[a], points[b], points[c], sign)
                }) {
                    continue;
                }
                self.triangles.push([face[a], face[b], face[c]]);
                remaining.remove(i);
                found = true;
                break;
            }
            if !found {
                // A failed face must not publish a partially clipped polygon or
                // leave triangles behind for the next face using this storage.
                self.triangles.clear();
                return;
            }
        }
        if cross(
            points[remaining[0]],
            points[remaining[1]],
            points[remaining[2]],
        ) * sign
            <= 1.0e-14
        {
            self.triangles.clear();
            return;
        }
        self.triangles
            .push([face[remaining[0]], face[remaining[1]], face[remaining[2]]]);
    }
}

fn edge_key(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

pub(crate) fn polygon_normal(positions: &[Vec3], face: &[u32]) -> Vec3 {
    // Cross products relative to the first vertex reduce cancellation for meshes
    // far from the world origin (the usual Newell sum is translation sensitive).
    let Some(&first) = face.first() else {
        return Vec3::ZERO;
    };
    let Some(&origin) = positions.get(first as usize) else {
        return Vec3::ZERO;
    };
    let mut normal = Vec3::ZERO;
    for pair in face[1..].windows(2) {
        let (Some(&a), Some(&b)) = (
            positions.get(pair[0] as usize),
            positions.get(pair[1] as usize),
        ) else {
            return Vec3::ZERO;
        };
        normal += (a - origin).cross(b - origin);
    }
    normal
}

fn cross(a: Vec2, b: Vec2, c: Vec2) -> f64 {
    (b.x as f64 - a.x as f64) * (c.y as f64 - a.y as f64)
        - (b.y as f64 - a.y as f64) * (c.x as f64 - a.x as f64)
}

fn in_triangle(p: Vec2, a: Vec2, b: Vec2, c: Vec2, sign: f64) -> bool {
    cross(a, b, p) * sign >= -1.0e-14
        && cross(b, c, p) * sign >= -1.0e-14
        && cross(c, a, p) * sign >= -1.0e-14
}

fn simple_polygon(points: &[Vec2]) -> bool {
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        if a == b {
            return false;
        }
        for j in i + 1..points.len() {
            if j == i + 1 || (i == 0 && j == points.len() - 1) {
                continue;
            }
            let c = points[j];
            let d = points[(j + 1) % points.len()];
            let (ab_c, ab_d, cd_a, cd_b) = (
                cross(a, b, c),
                cross(a, b, d),
                cross(c, d, a),
                cross(c, d, b),
            );
            if (ab_c > 0.0) != (ab_d > 0.0) && (cd_a > 0.0) != (cd_b > 0.0) {
                return false;
            }
            if (ab_c == 0.0 && on_segment(a, b, c))
                || (ab_d == 0.0 && on_segment(a, b, d))
                || (cd_a == 0.0 && on_segment(c, d, a))
                || (cd_b == 0.0 && on_segment(c, d, b))
            {
                return false;
            }
        }
    }
    true
}

fn on_segment(a: Vec2, b: Vec2, p: Vec2) -> bool {
    p.cmpge(a.min(b)).all() && p.cmple(a.max(b)).all()
}
