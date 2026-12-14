//! Geometry sets: what flows along geometry sockets.
//!
//! A [`GeometrySet`] holds up to one mesh, one point cloud and one list of
//! instances, like Blender's. Components are shared (`Arc`) so passing a
//! set through nodes that do not touch it costs nothing. Instances place
//! other geometry sets with a transform each; [`GeometrySet::realize`]
//! turns them into real vertices and faces.
use crate::{Mesh, MeshAttributes, UvMap, WeightLayer};
use anyhow::{Result, bail, ensure};
use glam::{Mat4, Vec2, Vec3};
use std::sync::Arc;

/// Most vertices or faces a realized geometry may hold (the mesh limit).
pub const MAX_REALIZED_ELEMENTS: usize = crate::modifiers::MAX_EVALUATED_VERTICES;
/// Most instances one geometry may hold.
pub const MAX_INSTANCES: usize = 1_000_000;
/// Most points one geometry may hold.
pub const MAX_POINTS: usize = 1_000_000;
/// Deepest nesting of instances inside instances.
pub const MAX_INSTANCE_DEPTH: usize = 8;

/// Loose points, as Distribute Points on Faces makes them. `normals`,
/// `rotations` (XYZ Euler, degrees) and `ids` are empty or one per point.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointCloud {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub rotations: Vec<Vec3>,
    pub ids: Vec<u32>,
}

impl PointCloud {
    pub fn len(&self) -> usize {
        self.positions.len()
    }
    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    /// Keep the points with `keep[i]`.
    pub fn retain(&self, keep: &[bool]) -> Self {
        let pick = |values: &[Vec3]| -> Vec<Vec3> {
            if values.len() != keep.len() {
                return Vec::new();
            }
            values
                .iter()
                .zip(keep)
                .filter(|(_, k)| **k)
                .map(|(v, _)| *v)
                .collect()
        };
        Self {
            positions: pick(&self.positions),
            normals: pick(&self.normals),
            rotations: pick(&self.rotations),
            ids: if self.ids.len() == keep.len() {
                self.ids
                    .iter()
                    .zip(keep)
                    .filter(|(_, k)| **k)
                    .map(|(v, _)| *v)
                    .collect()
            } else {
                Vec::new()
            },
        }
    }

    fn transformed(&self, transform: Mat4) -> Self {
        let normal = transform.inverse().transpose();
        Self {
            positions: self
                .positions
                .iter()
                .map(|&p| transform.transform_point3(p))
                .collect(),
            normals: self
                .normals
                .iter()
                .map(|&n| normal.transform_vector3(n).normalize_or_zero())
                .collect(),
            rotations: self.rotations.clone(),
            ids: self.ids.clone(),
        }
    }

    fn append(&mut self, other: &Self) {
        let before = self.positions.len();
        let fill = |own: &mut Vec<Vec3>, theirs: &[Vec3], default: Vec3, count: usize| {
            if own.is_empty() && theirs.is_empty() {
                return;
            }
            own.resize(before, default);
            if theirs.len() == count {
                own.extend_from_slice(theirs);
            } else {
                own.extend(std::iter::repeat_n(default, count));
            }
        };
        let count = other.positions.len();
        fill(&mut self.normals, &other.normals, Vec3::Y, count);
        fill(&mut self.rotations, &other.rotations, Vec3::ZERO, count);
        if !self.ids.is_empty() || !other.ids.is_empty() {
            let own: Vec<u32> = (0..before as u32).collect();
            if self.ids.len() != before {
                self.ids = own;
            }
            if other.ids.len() == count {
                self.ids.extend_from_slice(&other.ids);
            } else {
                self.ids.extend(0..count as u32);
            }
        }
        self.positions.extend_from_slice(&other.positions);
    }
}

/// One placed copy of a referenced geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Instance {
    pub transform: Mat4,
    /// Index into [`Instances::references`].
    pub reference: u32,
    pub id: u32,
}

/// Instances and the geometry they place.
#[derive(Clone, Debug, Default)]
pub struct Instances {
    pub instances: Vec<Instance>,
    pub references: Vec<GeometrySet>,
}

impl Instances {
    pub fn len(&self) -> usize {
        self.instances.len()
    }
    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }
}

/// A mesh, points and instances flowing along a geometry socket.
#[derive(Clone, Debug, Default)]
pub struct GeometrySet {
    pub mesh: Option<Arc<Mesh>>,
    pub points: Option<Arc<PointCloud>>,
    pub instances: Option<Arc<Instances>>,
}

/// Element totals of a geometry once realized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RealizedCounts {
    pub vertices: u128,
    pub faces: u128,
    pub points: u128,
}

impl GeometrySet {
    /// A set holding `mesh`, or nothing when it has no vertices.
    pub fn from_mesh(mesh: Mesh) -> Self {
        Self {
            mesh: (!mesh.positions.is_empty()).then(|| Arc::new(mesh)),
            ..Self::default()
        }
    }
    pub fn from_points(points: PointCloud) -> Self {
        Self {
            points: (!points.is_empty()).then(|| Arc::new(points)),
            ..Self::default()
        }
    }
    pub fn from_instances(instances: Instances) -> Self {
        Self {
            instances: (!instances.is_empty()).then(|| Arc::new(instances)),
            ..Self::default()
        }
    }

    pub fn mesh(&self) -> Option<&Mesh> {
        self.mesh.as_deref()
    }
    pub fn points(&self) -> Option<&PointCloud> {
        self.points.as_deref()
    }
    pub fn instances(&self) -> Option<&Instances> {
        self.instances.as_deref()
    }

    pub fn is_empty(&self) -> bool {
        self.mesh.is_none() && self.points.is_none() && self.instances.is_none()
    }

    /// Replace the mesh (dropping it when it has no vertices).
    pub fn set_mesh(&mut self, mesh: Mesh) {
        self.mesh = (!mesh.positions.is_empty()).then(|| Arc::new(mesh));
    }
    pub fn set_points(&mut self, points: PointCloud) {
        self.points = (!points.is_empty()).then(|| Arc::new(points));
    }
    pub fn set_instances(&mut self, instances: Instances) {
        self.instances = (!instances.is_empty()).then(|| Arc::new(instances));
    }

    /// Move every component by `transform`.
    pub fn transform(&mut self, transform: Mat4) {
        if transform == Mat4::IDENTITY {
            return;
        }
        if let Some(mesh) = &self.mesh {
            let mut moved = Mesh::clone(mesh);
            for p in &mut moved.positions {
                *p = transform.transform_point3(*p);
            }
            if transform.determinant() < 0.0 {
                for face in 0..moved.faces.len() {
                    moved.reverse_face(face);
                }
            }
            self.mesh = Some(Arc::new(moved));
        }
        if let Some(points) = &self.points {
            self.points = Some(Arc::new(points.transformed(transform)));
        }
        if let Some(instances) = &self.instances {
            let mut moved = Instances::clone(instances);
            for instance in &mut moved.instances {
                instance.transform = transform * instance.transform;
            }
            self.instances = Some(Arc::new(moved));
        }
    }

    /// Blender's Join Geometry: meshes merge into one mesh, points into one
    /// cloud, instances into one list.
    pub fn join(sets: &[GeometrySet]) -> Result<GeometrySet> {
        let meshes: Vec<(&Mesh, Mat4)> = sets
            .iter()
            .filter_map(|s| s.mesh())
            .map(|m| (m, Mat4::IDENTITY))
            .collect();
        let mut joined = GeometrySet::default();
        match meshes.len() {
            0 => {}
            1 => joined.mesh = sets.iter().find_map(|s| s.mesh.clone()),
            _ => joined.set_mesh(concat_meshes(&meshes, MAX_REALIZED_ELEMENTS)?),
        }
        let clouds: Vec<&Arc<PointCloud>> = sets.iter().filter_map(|s| s.points.as_ref()).collect();
        match clouds.len() {
            0 => {}
            1 => joined.points = Some(clouds[0].clone()),
            _ => {
                let total: usize = clouds.iter().map(|c| c.len()).sum();
                ensure!(
                    total <= MAX_POINTS,
                    "Joining would make {total} points, over the limit of {MAX_POINTS}"
                );
                let mut cloud = PointCloud::default();
                for c in clouds {
                    cloud.append(c);
                }
                joined.set_points(cloud);
            }
        }
        let lists: Vec<&Arc<Instances>> =
            sets.iter().filter_map(|s| s.instances.as_ref()).collect();
        match lists.len() {
            0 => {}
            1 => joined.instances = Some(lists[0].clone()),
            _ => {
                let total: usize = lists.iter().map(|l| l.len()).sum();
                ensure!(
                    total <= MAX_INSTANCES,
                    "Joining would make {total} instances, over the limit of {MAX_INSTANCES}"
                );
                let mut all = Instances::default();
                for list in lists {
                    let offset = all.references.len() as u32;
                    all.references.extend(list.references.iter().cloned());
                    all.instances
                        .extend(list.instances.iter().map(|i| Instance {
                            reference: i.reference + offset,
                            ..*i
                        }));
                }
                joined.set_instances(all);
            }
        }
        Ok(joined)
    }

    /// How many vertices, faces and points realizing this set would make.
    pub fn realized_counts(&self) -> RealizedCounts {
        self.counts_at(0)
    }

    fn counts_at(&self, depth: usize) -> RealizedCounts {
        let mut counts = RealizedCounts {
            vertices: self.mesh().map_or(0, |m| m.positions.len() as u128),
            faces: self.mesh().map_or(0, |m| m.faces.len() as u128),
            points: self.points().map_or(0, |p| p.len() as u128),
        };
        if depth >= MAX_INSTANCE_DEPTH {
            return counts;
        }
        if let Some(instances) = self.instances() {
            let per: Vec<RealizedCounts> = instances
                .references
                .iter()
                .map(|r| r.counts_at(depth + 1))
                .collect();
            for instance in &instances.instances {
                if let Some(c) = per.get(instance.reference as usize) {
                    counts.vertices += c.vertices;
                    counts.faces += c.faces;
                    counts.points += c.points;
                }
            }
        }
        counts
    }

    /// Blender's Realize Instances: every instance becomes real geometry
    /// in this set's mesh and points. Fails before allocating when the
    /// result would exceed `limit` vertices or faces.
    pub fn realize(&self, limit: usize) -> Result<GeometrySet> {
        if self.instances.is_none() {
            return Ok(self.clone());
        }
        let counts = self.realized_counts();
        ensure!(
            counts.vertices <= limit as u128 && counts.faces <= limit as u128,
            "Realizing the instances would make {} vertices and {} faces, over the limit of {} \
             (lower the point density or use a simpler instance mesh)",
            counts.vertices,
            counts.faces,
            limit
        );
        ensure!(
            counts.points <= MAX_POINTS as u128,
            "Realizing the instances would make {} points, over the limit of {MAX_POINTS}",
            counts.points
        );
        let mut meshes = Vec::new();
        let mut clouds = Vec::new();
        self.collect(Mat4::IDENTITY, 0, &mut meshes, &mut clouds);
        let mut realized = GeometrySet::default();
        if !meshes.is_empty() {
            realized.set_mesh(concat_meshes(&meshes, limit)?);
        }
        if !clouds.is_empty() {
            let mut cloud = PointCloud::default();
            for (points, transform) in clouds {
                if transform == Mat4::IDENTITY {
                    cloud.append(points);
                } else {
                    cloud.append(&points.transformed(transform));
                }
            }
            realized.set_points(cloud);
        }
        Ok(realized)
    }

    fn collect<'a>(
        &'a self,
        transform: Mat4,
        depth: usize,
        meshes: &mut Vec<(&'a Mesh, Mat4)>,
        clouds: &mut Vec<(&'a PointCloud, Mat4)>,
    ) {
        if let Some(mesh) = self.mesh() {
            meshes.push((mesh, transform));
        }
        if let Some(points) = self.points() {
            clouds.push((points, transform));
        }
        if depth >= MAX_INSTANCE_DEPTH {
            return;
        }
        if let Some(instances) = self.instances() {
            for instance in &instances.instances {
                if let Some(reference) = instances.references.get(instance.reference as usize) {
                    reference.collect(transform * instance.transform, depth + 1, meshes, clouds);
                }
            }
        }
    }

    /// Apply `operation` to this set's mesh and to the meshes of every
    /// instanced geometry (each reference once).
    pub fn map_meshes(
        &self,
        operation: &mut dyn FnMut(&Mesh) -> Result<Mesh>,
    ) -> Result<GeometrySet> {
        self.map_meshes_at(operation, 0)
    }

    fn map_meshes_at(
        &self,
        operation: &mut dyn FnMut(&Mesh) -> Result<Mesh>,
        depth: usize,
    ) -> Result<GeometrySet> {
        let mut out = self.clone();
        if let Some(mesh) = self.mesh() {
            out.set_mesh(operation(mesh)?);
        }
        if depth < MAX_INSTANCE_DEPTH
            && let Some(instances) = self.instances()
        {
            let references = instances
                .references
                .iter()
                .map(|r| r.map_meshes_at(operation, depth + 1))
                .collect::<Result<Vec<_>>>()?;
            out.instances = Some(Arc::new(Instances {
                instances: instances.instances.clone(),
                references,
            }));
        }
        Ok(out)
    }

    /// The realized mesh this geometry leaves at a modifier's output.
    pub fn into_output_mesh(self) -> Result<Mesh> {
        let realized = self.realize(MAX_REALIZED_ELEMENTS)?;
        let Some(mesh) = realized.mesh else {
            if realized.points.is_some() {
                bail!(
                    "The group output has only points, which cannot be shown; \
                     put meshes on them with Instance on Points"
                );
            }
            bail!("Nothing reaches the group output; connect a geometry to it");
        };
        let mesh = Arc::try_unwrap(mesh).unwrap_or_else(|shared| Mesh::clone(&shared));
        ensure!(
            !mesh.faces.is_empty(),
            "The group output mesh has no faces (lines and loose vertices cannot be shown)"
        );
        check_output(&mesh)?;
        Ok(mesh)
    }
}

/// Fast checks that a node result is safe to render and edit further:
/// indices, face sizes and coordinates. Unlike [`Mesh::validate`] it allows
/// zero-area faces, which instances scaled to zero produce.
fn check_output(mesh: &Mesh) -> Result<()> {
    let count = mesh.positions.len();
    ensure!(
        count <= MAX_REALIZED_ELEMENTS && mesh.faces.len() <= MAX_REALIZED_ELEMENTS,
        "The result exceeds the two million vertex/face limit"
    );
    ensure!(
        mesh.positions
            .iter()
            .all(|p| p.is_finite() && p.abs().max_element() <= 1.0e8),
        "The result has a non-finite or out-of-range position"
    );
    for (index, face) in mesh.faces.iter().enumerate() {
        ensure!(
            (3..=4096).contains(&face.len()) && face.iter().all(|&v| (v as usize) < count),
            "Face {index} of the result is malformed"
        );
    }
    Ok(())
}

/// Concatenate meshes, each moved by its transform, into one mesh. UV maps
/// and weight layers merge by name (missing ones fill with zeros); face
/// groups are dropped unless every mesh has them. Reflecting transforms
/// reverse faces so they stay outward.
pub fn concat_meshes(meshes: &[(&Mesh, Mat4)], limit: usize) -> Result<Mesh> {
    let vertices: usize = meshes.iter().map(|(m, _)| m.positions.len()).sum();
    let faces: usize = meshes.iter().map(|(m, _)| m.faces.len()).sum();
    ensure!(
        vertices <= limit && faces <= limit,
        "The joined mesh would have {vertices} vertices and {faces} faces, over the limit of {limit}"
    );
    let mut out = Mesh::new(vec![Vec3::ZERO; vertices], Vec::new());
    out.faces.resize_with(faces, Vec::new);
    fill_parallel(meshes, &mut out.positions, &mut out.faces);
    if meshes.iter().all(|(m, _)| m.has_groups()) {
        let mut base = 0;
        for (mesh, _) in meshes {
            out.groups.extend(mesh.groups.iter().map(|g| g + base));
            base += mesh.groups.iter().copied().max().map_or(0, |g| g + 1);
        }
    }
    if meshes.iter().any(|(m, _)| !m.attributes.is_empty()) {
        out.attributes = merge_attributes(meshes);
    }
    Ok(out)
}

/// Write `meshes` into `positions` and `faces`, sized for them exactly.
fn fill(meshes: &[(&Mesh, Mat4)], first: u32, positions: &mut [Vec3], faces: &mut [Vec<u32>]) {
    let (mut vertex, mut face) = (0, 0);
    let mut offset = first;
    for (mesh, transform) in meshes {
        let count = mesh.positions.len();
        let target = &mut positions[vertex..vertex + count];
        if *transform == Mat4::IDENTITY {
            target.copy_from_slice(&mesh.positions);
        } else {
            for (out, &p) in target.iter_mut().zip(&mesh.positions) {
                *out = transform.transform_point3(p);
            }
        }
        let reflect = transform.determinant() < 0.0;
        for (out, source) in faces[face..face + mesh.faces.len()]
            .iter_mut()
            .zip(&mesh.faces)
        {
            let mut shifted = Vec::with_capacity(source.len());
            if reflect {
                shifted.extend(source.iter().rev().map(|&v| v + offset));
            } else {
                shifted.extend(source.iter().map(|&v| v + offset));
            }
            *out = shifted;
        }
        vertex += count;
        face += mesh.faces.len();
        offset += count as u32;
    }
}

/// [`fill`], split across threads for large outputs on native targets
/// (allocating millions of small faces dominates realizing instances).
/// The browser build has no threads and fills in one pass.
fn fill_parallel(meshes: &[(&Mesh, Mat4)], positions: &mut [Vec3], faces: &mut [Vec<u32>]) {
    #[cfg(not(target_family = "wasm"))]
    {
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        if threads > 1 && faces.len() >= 100_000 && meshes.len() >= threads {
            let per = faces.len().div_ceil(threads);
            std::thread::scope(|scope| {
                let (mut positions, mut faces) = (positions, faces);
                let mut start = 0;
                let mut first = 0u32;
                while start < meshes.len() {
                    let mut end = start;
                    let (mut v, mut f) = (0, 0);
                    while end < meshes.len() && (f < per || end == start) {
                        v += meshes[end].0.positions.len();
                        f += meshes[end].0.faces.len();
                        end += 1;
                    }
                    let (chunk_positions, rest_positions) =
                        std::mem::take(&mut positions).split_at_mut(v);
                    let (chunk_faces, rest_faces) = std::mem::take(&mut faces).split_at_mut(f);
                    positions = rest_positions;
                    faces = rest_faces;
                    let chunk = &meshes[start..end];
                    let base = first;
                    scope.spawn(move || fill(chunk, base, chunk_positions, chunk_faces));
                    first += v as u32;
                    start = end;
                }
            });
            return;
        }
    }
    fill(meshes, 0, positions, faces);
}

fn merge_attributes(meshes: &[(&Mesh, Mat4)]) -> MeshAttributes {
    let mut attributes = MeshAttributes::default();
    let mut uv_names: Vec<&str> = Vec::new();
    let mut weight_names: Vec<&str> = Vec::new();
    for (mesh, _) in meshes {
        for map in &mesh.attributes.uv_maps {
            if !uv_names.contains(&map.name.as_str()) {
                uv_names.push(&map.name);
            }
        }
        for layer in &mesh.attributes.weights {
            if !weight_names.contains(&layer.name.as_str()) {
                weight_names.push(&layer.name);
            }
        }
    }
    // Stay inside the attribute limits Mesh::validate enforces.
    uv_names.truncate(crate::attributes::MAX_UV_MAPS);
    weight_names.truncate(crate::attributes::MAX_WEIGHT_LAYERS);
    for name in uv_names {
        let mut uvs = Vec::new();
        for (mesh, transform) in meshes {
            let reflect = transform.determinant() < 0.0;
            match mesh.uv_map(name) {
                Some(map) if map.uvs.len() == mesh.faces.len() => {
                    uvs.extend(map.uvs.iter().map(|face| {
                        let mut corners = face.clone();
                        if reflect {
                            corners.reverse();
                        }
                        corners
                    }))
                }
                _ => uvs.extend(mesh.faces.iter().map(|f| vec![Vec2::ZERO; f.len()])),
            }
        }
        attributes.uv_maps.push(UvMap {
            name: name.to_owned(),
            uvs,
        });
    }
    for name in weight_names {
        let mut weights = Vec::new();
        for (mesh, _) in meshes {
            match mesh.weight_layer(name) {
                Some(layer) if layer.weights.len() == mesh.positions.len() => {
                    weights.extend_from_slice(&layer.weights)
                }
                _ => weights.extend(std::iter::repeat_n(0.0, mesh.positions.len())),
            }
        }
        attributes.weights.push(WeightLayer {
            name: name.to_owned(),
            weights,
        });
    }
    if meshes.iter().any(|(mesh, _)| mesh.has_material_indices()) {
        attributes.material_indices = meshes
            .iter()
            .flat_map(|(mesh, _)| (0..mesh.faces.len()).map(|face| mesh.face_material(face)))
            .collect();
        if attributes.material_indices.iter().all(|&slot| slot == 0) {
            attributes.material_indices = Vec::new();
        }
    }
    let mut offset = 0u32;
    for (mesh, _) in meshes {
        for (target, source) in [
            (&mut attributes.seams, &mesh.attributes.seams),
            (&mut attributes.sharp_edges, &mesh.attributes.sharp_edges),
        ] {
            target.extend(source.iter().map(|&[a, b]| [a + offset, b + offset]));
        }
        offset += mesh.positions.len() as u32;
    }
    attributes
}
