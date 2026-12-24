use std::{collections::HashMap, sync::Arc};

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use supersolid_core::{Material, Mesh, MeshInstance, Pass, Scene, SharedMesh};

use crate::edge_table::{EdgeTable, NO_EDGE, polygon_sides};

/// Explicit float4 alignment mirrors Metal; no implicit host padding.
#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
pub(crate) struct Triangle {
    /// Corner positions; `w` is the corner's U of the active UV map.
    pub v0: [f32; 4],
    pub v1: [f32; 4],
    pub v2: [f32; 4],
    /// Corner normals; `w` is the corner's V of the active UV map.
    pub n0: [f32; 4],
    pub n1: [f32; 4],
    pub n2: [f32; 4],
    /// `w` is the per-corner sculpt mask (`pack_mask`).
    pub base_color: [f32; 4],
    pub emission: [f32; 4],
    pub params: [f32; 4],
    pub generated0: [f32; 4],
    pub generated1: [f32; 4],
    /// `w` is 1 when the corners carry UVs (see `Triangle::set_uvs`).
    pub generated2: [f32; 4],
}

impl Triangle {
    /// Store the active UV map's corner coordinates in the spare lanes, as
    /// `mesh_corner_uvs` in shader.wgsl reads them. Native Metal ignores them.
    pub fn set_uvs(&mut self, uvs: [glam::Vec2; 3]) {
        for (corner, uv) in uvs.into_iter().enumerate() {
            [&mut self.v0, &mut self.v1, &mut self.v2][corner][3] = uv.x;
            [&mut self.n0, &mut self.n1, &mut self.n2][corner][3] = uv.y;
        }
        self.generated2[3] = 1.0;
    }

    /// The corner UVs, when the triangle has them.
    #[cfg(test)]
    pub fn uvs(&self) -> Option<[glam::Vec2; 3]> {
        (self.generated2[3] > 0.5).then(|| {
            [(self.v0, self.n0), (self.v1, self.n1), (self.v2, self.n2)]
                .map(|(v, n)| glam::Vec2::new(v[3], n[3]))
        })
    }
}

impl Triangle {
    fn bounds(&self) -> Bounds {
        let a = Vec3::from_slice(&self.v0);
        let b = Vec3::from_slice(&self.v1);
        let c = Vec3::from_slice(&self.v2);
        Bounds {
            min: a.min(b).min(c),
            max: a.max(b).max(c),
        }
    }
    fn center(&self) -> Vec3 {
        (Vec3::from_slice(&self.v0) + Vec3::from_slice(&self.v1) + Vec3::from_slice(&self.v2)) / 3.0
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
pub(crate) struct Node {
    pub min: [f32; 4],
    pub max: [f32; 4],
    /// Interior: left, right, 0. Leaf: first triangle, count, 1.
    pub data: [u32; 4],
}

#[derive(Clone, Copy)]
struct Bounds {
    min: Vec3,
    max: Vec3,
}
impl Bounds {
    fn empty() -> Self {
        Self {
            min: Vec3::splat(f32::INFINITY),
            max: Vec3::splat(f32::NEG_INFINITY),
        }
    }
    fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
    fn area(self) -> f32 {
        let d = (self.max - self.min).max(Vec3::ZERO);
        2.0 * (d.x * d.y + d.y * d.z + d.z * d.x)
    }
}

/// Split input for one triangle, indexing back into the unsorted triangle array.
#[derive(Clone, Copy)]
struct Item {
    bounds: Bounds,
    center: Vec3,
    index: u32,
}

pub(crate) struct Geometry {
    pub triangles: Vec<Triangle>,
    pub nodes: Vec<Node>,
    pub lights: Vec<u32>,
}

/// Where one object's triangles landed in a built [`Geometry`], so a live
/// mesh (a sculpt in progress) can patch them in place.
pub(crate) struct TrackedObject {
    pub object: u64,
    pub transform: glam::Mat4,
    pub vertex_count: usize,
    /// The GPU triangle index of each tracked triangle.
    pub slots: Vec<u32>,
    /// The mesh vertices at each tracked triangle's corners.
    pub corners: Vec<[u32; 3]>,
}

fn vec4(v: Vec3) -> [f32; 4] {
    [v.x, v.y, v.z, 0.0]
}

/// Attributes that depend only on mesh coordinates, shared by linked objects.
#[derive(Debug, PartialEq)]
struct MeshTriangle {
    vertices: [u32; 3],
    normals: [Vec3; 3],
    edge_bits: u32,
    /// Edges drawn as lines in shaded object mode: B-rep edges of parts, and
    /// creases and open boundaries of meshes. Same corner convention as
    /// `edge_bits`.
    feature_bits: u32,
    /// Corner coordinates in the active UV map, if the mesh has one.
    uvs: Option<[glam::Vec2; 3]>,
    /// The polygon's material slot (`Mesh::face_material`); each object
    /// maps it to its own material, since linked objects share this data.
    slot: u32,
}

/// UVs of the triangulated corners `triangle` of polygon `polygon`.
fn corner_uvs(
    mesh: &Mesh,
    map: &supersolid_core::UvMap,
    polygon: usize,
    triangle: [u32; 3],
) -> Option<[glam::Vec2; 3]> {
    let vertices = mesh.faces.get(polygon)?;
    let corners = map.uvs.get(polygon)?;
    if corners.len() != vertices.len() {
        return None;
    }
    let mut uvs = [glam::Vec2::ZERO; 3];
    for (uv, vertex) in uvs.iter_mut().zip(triangle) {
        *uv = corners[vertices.iter().position(|&v| v == vertex)?];
    }
    uvs.iter().all(|uv| uv.is_finite()).then_some(uvs)
}

/// Dihedral angle above which a mesh edge reads as a crease, as in CAD views.
const FEATURE_CREASE_COS: f32 = 0.82; // about 35 degrees

/// Cosine above which two faces across an edge are one plane: booleans can
/// leave a flat face split in two, and that seam carries no shape.
const COPLANAR_COS: f32 = 0.99995;

/// B-rep edges of a part, minus seams between coplanar faces and T-junctions. Tangent
/// boundaries (fillets, cylinder seams) keep their lines, since tessellated
/// neighbours across them still differ by the chord angle.
fn brep_feature_edges(mesh: &Mesh, topology: &Topology) -> Vec<bool> {
    let Topology {
        table,
        sides,
        displayed,
        ..
    } = topology;
    // Part tessellations keep each B-rep face's vertices apart (so edges
    // shade sharp), so count edge uses by position, not by index: a real
    // B-rep edge is met by two faces at an angle, a seam between coplanar
    // faces by two at the same angle, and a T-junction inside a face (a
    // dotted crack) by only one.
    let (min, max) = mesh.positions.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
    );
    let step = ((max - min).length() * 1.0e-5).max(1.0e-9);
    let cell = |index: u32| {
        let p = mesh.positions[index as usize] / step;
        (p.x.round() as i64, p.y.round() as i64, p.z.round() as i64)
    };
    // Displayed edges at the same place are one line of the solid.
    type Cell = (i64, i64, i64);
    let mut lines: HashMap<(Cell, Cell), usize> = HashMap::new();
    let mut line_of = vec![usize::MAX; table.len()];
    for (edge, (a, b)) in table.iter() {
        if displayed[edge] {
            let (a, b) = (cell(a), cell(b));
            let count = lines.len();
            line_of[edge] = *lines
                .entry(if a <= b { (a, b) } else { (b, a) })
                .or_insert(count);
        }
    }
    // (first side's normal, uses, bent)
    let mut met = vec![(Vec3::ZERO, 0u32, false); lines.len()];
    for (face, edge) in polygon_sides(mesh, sides) {
        let line = line_of.get(edge as usize).copied().unwrap_or(usize::MAX);
        if let Some((first, uses, bent)) = met.get_mut(line) {
            let normal = mesh.face_normal(face);
            if *uses == 0 {
                *first = normal;
            }
            *uses += 1;
            *bent |= first.dot(normal) < COPLANAR_COS;
        }
    }
    line_of
        .into_iter()
        .map(|line| {
            met.get(line)
                .is_some_and(|(_, uses, bent)| *uses > 1 && *bent)
        })
        .collect()
}

/// Edges a shaded CAD view outlines. Parts (grouped meshes) outline every
/// B-rep edge, including tangent fillet boundaries. Meshes outline creases and
/// open boundaries, so a smooth sphere shows no wire while a cube shows its 12
/// edges.
fn feature_edges(mesh: &Mesh, topology: &Topology) -> Vec<bool> {
    if mesh.has_groups() {
        return brep_feature_edges(mesh, topology);
    }
    let mut met = vec![(Vec3::ZERO, 0u32, false); topology.table.len()];
    let mut current = (usize::MAX, Vec3::ZERO);
    for (face, edge) in polygon_sides(mesh, &topology.sides) {
        if current.0 != face {
            current = (face, mesh.face_normal(face));
        }
        let normal = current.1;
        if let Some((first, uses, crease)) = met.get_mut(edge as usize) {
            if *uses == 0 {
                *first = normal;
            } else {
                *crease |= first.dot(normal) < FEATURE_CREASE_COS;
            }
            *uses += 1;
        }
    }
    met.into_iter()
        .map(|(_, uses, crease)| uses == 1 || crease)
        .collect()
}

/// A mesh's polygons cut into triangles, as [`Mesh::triangles_with_faces`]
/// returns them.
type Cut = Vec<([u32; 3], usize)>;

/// What follows from which vertices the polygons join, wherever those are. A
/// drag that bends a mesh, or moves some of its vertices, keeps all of it.
struct Topology {
    /// The mesh this describes, kept to recognise another with the same
    /// polygons.
    source: Option<SharedMesh>,
    vertices: usize,
    triangles: Vec<[u32; 3]>,
    /// The polygon each triangle is part of.
    polygons: Vec<usize>,
    table: EdgeTable,
    /// [`EdgeTable::sides`] and [`EdgeTable::displayed`].
    sides: Vec<u32>,
    displayed: Vec<bool>,
    /// The edge opposite each corner of the triangles.
    opposite: Vec<[u32; 3]>,
    /// Where each vertex's triangle corners start among all of them, and each
    /// corner's place there: in the order of the triangles.
    corners: Vec<usize>,
    places: Vec<[u32; 3]>,
}

impl Topology {
    fn new(mesh: &Mesh, triangles: Cut, source: Option<SharedMesh>) -> Self {
        let (triangles, polygons): (Vec<[u32; 3]>, Vec<usize>) = triangles.into_iter().unzip();
        let table = EdgeTable::new(mesh);
        let sides = table.sides(mesh);
        let displayed = table.displayed(mesh, &sides);
        // A diagonal of a triangulated polygon is no edge at all.
        let edge = |a, b| table.find(a, b).map_or(NO_EDGE, |edge| edge as u32);
        let opposite = triangles
            .iter()
            .map(|&[a, b, c]| [edge(b, c), edge(c, a), edge(a, b)])
            .collect();
        let vertices = mesh.positions.len();
        let mut corners = vec![0usize; vertices + 1];
        for &vertex in triangles.iter().flatten() {
            corners[vertex as usize + 1] += 1;
        }
        for i in 1..corners.len() {
            corners[i] += corners[i - 1];
        }
        let mut next = corners.clone();
        let places = triangles
            .iter()
            .map(|triangle| {
                triangle.map(|vertex| {
                    let place = &mut next[vertex as usize];
                    *place += 1;
                    *place as u32 - 1
                })
            })
            .collect();
        Self {
            source,
            vertices,
            triangles,
            polygons,
            table,
            sides,
            displayed,
            opposite,
            corners,
            places,
        }
    }

    /// Whether `mesh`, cut into `triangles`, is the source in another shape.
    /// A polygon of four or more sides can be cut another way once it bends.
    fn describes(&self, mesh: &Mesh, triangles: &Cut) -> bool {
        self.source.as_ref().is_some_and(|source| {
            self.vertices == mesh.positions.len()
                && self
                    .triangles
                    .iter()
                    .eq(triangles.iter().map(|(corners, _)| corners))
                && source.groups == mesh.groups
                && source.faces == mesh.faces
        })
    }
}

pub(crate) struct MeshGeometry {
    generated: Vec<Vec3>,
    triangles: Vec<MeshTriangle>,
    topology: Arc<Topology>,
}

impl MeshGeometry {
    /// The mesh vertices at each triangle's corners.
    pub fn corners(&self) -> impl Iterator<Item = [u32; 3]> + '_ {
        self.triangles.iter().map(|triangle| triangle.vertices)
    }

    pub fn new(mesh: &Mesh) -> Self {
        let topology = Topology::new(mesh, mesh.triangles_with_faces(), None);
        Self::with(mesh, Arc::new(topology))
    }

    /// The same as [`MeshGeometry::new`], sooner when `mesh` is a changed
    /// version of the one `before` was made from.
    pub fn after(mesh: &SharedMesh, before: Option<&Self>) -> Self {
        let triangles = mesh.triangles_with_faces();
        let topology = before
            .map(|before| &before.topology)
            .filter(|topology| topology.describes(mesh, &triangles))
            .cloned();
        let topology = topology
            .unwrap_or_else(|| Arc::new(Topology::new(mesh, triangles, Some(mesh.clone()))));
        Self::with(mesh, topology)
    }

    fn with(mesh: &Mesh, topology: Arc<Topology>) -> Self {
        let min = mesh
            .positions
            .iter()
            .copied()
            .fold(Vec3::splat(f32::INFINITY), Vec3::min);
        let max = mesh
            .positions
            .iter()
            .copied()
            .fold(Vec3::splat(f32::NEG_INFINITY), Vec3::max);
        let span = (max - min).max(Vec3::splat(1e-6));
        let generated = mesh.positions.iter().map(|p| (*p - min) / span).collect();
        let uv_map = mesh.active_uv_map();
        let features = feature_edges(mesh, &topology);
        // Corners on a feature line, so a triangle that touches a line only at
        // a vertex still inks the join and curved lines do not bead.
        let mut feature_vertices = vec![false; mesh.positions.len()];
        for (_, (a, b)) in topology.table.iter().filter(|(edge, _)| features[*edge]) {
            feature_vertices[a as usize] = true;
            feature_vertices[b as usize] = true;
        }
        // Classify creases and angle-weight in mesh space. Nonuniform object
        // scaling must not change smoothing groups or create sphere seams.
        // Incident corners are contiguous, in the original triangle order, so
        // the normal sums retain exactly the same floating-point arithmetic.
        let mut adjacent = vec![(Vec3::ZERO, 0.0); topology.triangles.len() * 3];
        let face_normals: Vec<_> = topology
            .triangles
            .iter()
            .zip(&topology.places)
            .map(|(face, places)| {
                let [a, b, c] = face.map(|index| mesh.positions[index as usize]);
                let n = (b - a).cross(c - a).normalize_or_zero();
                for corner in 0..3 {
                    let p = mesh.positions[face[corner] as usize];
                    let e0 =
                        (mesh.positions[face[(corner + 1) % 3] as usize] - p).normalize_or_zero();
                    let e1 =
                        (mesh.positions[face[(corner + 2) % 3] as usize] - p).normalize_or_zero();
                    let angle = e0.dot(e1).clamp(-1.0, 1.0).acos();
                    adjacent[places[corner] as usize] = (n, angle);
                }
                n
            })
            .collect();
        let mut triangles = Vec::with_capacity(topology.triangles.len());
        for (index, geometric) in face_normals.into_iter().enumerate() {
            if geometric.length_squared() < 0.5 {
                continue;
            }
            let (face, polygon) = (topology.triangles[index], topology.polygons[index]);
            let normals = face.map(|index| {
                let index = index as usize;
                adjacent[topology.corners[index]..topology.corners[index + 1]]
                    .iter()
                    .filter(|(normal, _)| normal.dot(geometric) > std::f32::consts::FRAC_1_SQRT_2)
                    .map(|(normal, angle)| *normal * *angle)
                    .sum::<Vec3>()
                    .normalize_or_zero()
            });
            let mut edge_bits = 0u32;
            let mut feature_bits = 0u32;
            for corner in 0..3 {
                let edge = topology.opposite[index][corner];
                if edge != NO_EDGE {
                    edge_bits |= u32::from(topology.displayed[edge as usize]) << corner;
                    feature_bits |= u32::from(features[edge as usize]) << corner;
                }
                if feature_vertices[face[corner] as usize] {
                    feature_bits |= 8 << corner;
                }
            }
            triangles.push(MeshTriangle {
                vertices: face,
                normals,
                edge_bits,
                feature_bits,
                uvs: uv_map.and_then(|map| corner_uvs(mesh, map, polygon, face)),
                slot: mesh.face_material(polygon),
            });
        }
        Self {
            generated,
            triangles,
            topology,
        }
    }
}

/// One object's triangles in world space, as the shaders read them.
pub(crate) struct ObjectTriangles<'a> {
    prepared: &'a MeshGeometry,
    positions: Vec<Vec3>,
    normal_transform: glam::Mat4,
    /// Each slot's scene material index and material.
    slots: Vec<(usize, &'a Material)>,
    /// The sculpt mask rides in base_color.w, a byte per corner.
    mask: Option<&'a [f32]>,
    /// The object's place in the scene, from one.
    number: f32,
}

/// Each slot's scene material index and material. Faces past the last slot
/// draw with the last one. `mesh_instance` resolved the first slot, so the
/// list is never empty.
pub(crate) fn slot_materials<'a>(
    scene: &'a Scene,
    instance: &MeshInstance<'a>,
) -> Vec<(usize, &'a Material)> {
    let mut slots: Vec<(usize, &Material)> = instance
        .object
        .data
        .material_ids()
        .iter()
        .map(|id| {
            scene
                .materials
                .iter()
                .position(|m| m.id == *id)
                .map_or((0, instance.material), |index| {
                    (index, &scene.materials[index].material)
                })
        })
        .collect();
    if slots.is_empty() {
        slots.push((0, instance.material));
    }
    slots
}

impl<'a> ObjectTriangles<'a> {
    pub fn new(
        scene: &'a Scene,
        object_index: usize,
        instance: &MeshInstance<'a>,
        prepared: &'a MeshGeometry,
    ) -> Self {
        let transform = instance.world_transform;
        Self {
            prepared,
            positions: instance
                .mesh
                .positions
                .iter()
                .map(|p| transform.transform_point3(*p))
                .collect(),
            normal_transform: transform.inverse().transpose(),
            slots: slot_materials(scene, instance),
            mask: instance
                .mesh
                .weight_layer(supersolid_core::sculpt::MASK_LAYER)
                .map(|layer| layer.weights.as_slice())
                .filter(|weights| weights.len() == instance.mesh.positions.len()),
            number: (object_index + 1) as f32,
        }
    }

    pub fn len(&self) -> usize {
        self.prepared.triangles.len()
    }

    pub fn get(&self, index: usize) -> Triangle {
        let triangle = &self.prepared.triangles[index];
        let generated = &self.prepared.generated;
        let face = triangle.vertices;
        let normals = triangle.normals.map(|normal| {
            self.normal_transform
                .transform_vector3(normal)
                .normalize_or_zero()
        });
        let mask_at = |vertex: u32| {
            self.mask
                .map_or(0.0, |m| m[vertex as usize].clamp(0.0, 1.0))
        };
        let (material_index, material) =
            self.slots[(triangle.slot as usize).min(self.slots.len() - 1)];
        let mut gpu = Triangle {
            generated0: generated[face[0] as usize]
                .extend(material_index as f32)
                .to_array(),
            // The spare lane carries the feature edge mask.
            generated1: generated[face[1] as usize]
                .extend(triangle.feature_bits as f32)
                .to_array(),
            generated2: vec4(generated[face[2] as usize]),
            v0: vec4(self.positions[face[0] as usize]),
            v1: vec4(self.positions[face[1] as usize]),
            v2: vec4(self.positions[face[2] as usize]),
            n0: vec4(normals[0]),
            n1: vec4(normals[1]),
            n2: vec4(normals[2]),
            base_color: material
                .base_color
                .clamp(Vec3::ZERO, Vec3::ONE)
                .extend(pack_mask(face.map(mask_at)))
                .to_array(),
            emission: material
                .emission()
                .max(Vec3::ZERO)
                .extend(f32::from(
                    material.shader == supersolid_core::ShaderKind::Custom,
                ))
                .to_array(),
            params: [
                material.resolved_metalness().clamp(0.0, 1.0),
                material.specular_roughness.clamp(0.02, 1.0),
                self.number,
                triangle.edge_bits as f32,
            ],
        };
        if let Some(uvs) = triangle.uvs {
            gpu.set_uvs(uvs);
        }
        gpu
    }
}

impl Geometry {
    #[cfg(test)]
    pub fn from_scene(scene: &Scene) -> Self {
        Self::from_scene_for(scene, Pass::Viewport)
    }

    /// The triangles `pass` draws: the render pass leaves out objects
    /// whose `render_visible` is off.
    pub fn from_scene_for(scene: &Scene, pass: Pass) -> Self {
        Self::from_scene_tracking(scene, None, pass).0
    }

    /// [`Geometry::from_scene`], also reporting where the triangles of mesh
    /// object `track` went. Nothing is tracked when the object is hidden or
    /// drawn through modifiers (its vertices are not the mesh's).
    pub fn from_scene_tracking(
        scene: &Scene,
        track: Option<u64>,
        pass: Pass,
    ) -> (Self, Option<TrackedObject>) {
        let (triangles, tracked) = Self::collect_tracking(scene, track, pass);
        let (geometry, order) = Self::build_ordered(triangles, tracked.is_some());
        let tracked = tracked.map(|(mut tracked, start)| {
            let mut slot_of = vec![0u32; order.len()];
            for (slot, &original) in order.iter().enumerate() {
                slot_of[original as usize] = slot as u32;
            }
            tracked.slots = (0..tracked.corners.len())
                .map(|k| slot_of[start + k])
                .collect();
            tracked
        });
        (geometry, tracked)
    }

    /// Triangles in the order of `triangles` with no BVH, for traversals
    /// that build their own (`accel.rs`).
    pub fn unsorted(triangles: Vec<Triangle>) -> Self {
        Self {
            lights: emissive(&triangles),
            triangles,
            nodes: Vec::new(),
        }
    }

    /// Every visible triangle of the scene in world space, in object order.
    #[cfg(test)]
    pub fn collect(scene: &Scene) -> Vec<Triangle> {
        Self::collect_for(scene, Pass::Viewport)
    }

    /// [`Geometry::collect`] for `pass`.
    pub fn collect_for(scene: &Scene, pass: Pass) -> Vec<Triangle> {
        Self::collect_tracking(scene, None, pass).0
    }

    /// [`Geometry::collect`], also returning object `track`'s triangles (with
    /// no slots yet) and the index of its first one.
    fn collect_tracking(
        scene: &Scene,
        track: Option<u64>,
        pass: Pass,
    ) -> (Vec<Triangle>, Option<(TrackedObject, usize)>) {
        let mut tracked: Option<(TrackedObject, usize)> = None;
        let mut triangles = Vec::new();
        let mut mesh_users = HashMap::<u64, usize>::new();
        for object in &scene.objects {
            if let Some(id) = object.data.mesh_id() {
                *mesh_users.entry(id).or_default() += 1;
            }
        }
        // Cache only linked meshes, and only for this build. Unique meshes can
        // release their preparation immediately; scene edits never need explicit
        // invalidation and transforms/materials remain per instance.
        let mut shared = HashMap::new();
        for (object_index, object) in scene.objects.iter().enumerate() {
            if !scene.is_drawn(object.id, pass) {
                continue;
            }
            let Some(instance) = scene.mesh_instance(object.id) else {
                continue;
            };
            let Some(mesh_id) = object.data.mesh_id() else {
                continue;
            };
            let local;
            let prepared = if mesh_users[&mesh_id] > 1 {
                shared
                    .entry(mesh_id)
                    .or_insert_with(|| MeshGeometry::new(instance.mesh))
            } else {
                local = MeshGeometry::new(instance.mesh);
                &local
            };
            if track == Some(object.id) && std::ptr::eq(instance.mesh, instance.base_mesh) {
                tracked = Some((
                    TrackedObject {
                        object: object.id,
                        transform: instance.world_transform,
                        vertex_count: instance.mesh.positions.len(),
                        slots: Vec::new(),
                        corners: prepared.triangles.iter().map(|t| t.vertices).collect(),
                    },
                    triangles.len(),
                ));
            }
            let object = ObjectTriangles::new(scene, object_index, &instance, prepared);
            triangles.extend((0..object.len()).map(|index| object.get(index)));
        }
        // BVH construction gathers a second triangle array; release shared
        // mesh preparation before allocating that additional storage.
        drop(shared);
        (triangles, tracked)
    }

    #[cfg(test)]
    pub(crate) fn build(triangles: Vec<Triangle>) -> Self {
        Self::build_ordered(triangles, false).0
    }

    /// Build, also returning (when `keep_order`) the input index of each
    /// output triangle.
    fn build_ordered(triangles: Vec<Triangle>, keep_order: bool) -> (Self, Vec<u32>) {
        // Partition compact split inputs rather than 192-byte triangles, and
        // read each triangle's bounds and centroid once instead of at every
        // level and axis. Leaves address a contiguous range, so gathering the
        // triangles in the partitioned order at the end is equivalent.
        let mut items: Vec<Item> = triangles
            .iter()
            .enumerate()
            .map(|(index, triangle)| Item {
                bounds: triangle.bounds(),
                center: triangle.center(),
                index: index as u32,
            })
            .collect();
        let mut nodes = Vec::with_capacity(items.len().max(1));
        if !items.is_empty() {
            build_node(&mut items, 0, &mut nodes, 0);
        }
        let triangles: Vec<Triangle> = items
            .iter()
            .map(|item| triangles[item.index as usize])
            .collect();
        let lights = emissive(&triangles);
        let order = if keep_order {
            items.iter().map(|item| item.index).collect()
        } else {
            Vec::new()
        };
        (
            Self {
                triangles,
                nodes,
                lights,
            },
            order,
        )
    }
}

/// A triangle's per-corner sculpt mask (0 to 1) as `base_color.w` carries
/// it: one byte per corner, an integer exact in an f32 (`mask_at` in
/// shader.wgsl reads it).
pub(crate) fn pack_mask(mask: [f32; 3]) -> f32 {
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    (byte(mask[0]) | byte(mask[1]) << 8 | byte(mask[2]) << 16) as f32
}

/// Indices of the triangles that emit (or may, through custom code).
fn emissive(triangles: &[Triangle]) -> Vec<u32> {
    triangles
        .iter()
        .enumerate()
        .filter(|(_, tri)| {
            Vec3::from_slice(&tri.emission).max_element() > 0.0 || tri.emission[3] > 0.0
        })
        .map(|(i, _)| i as u32)
        .collect()
}

/// Binned SAH partitions reduce ray traversal cost without expensive full sorting.
/// A depth cap keeps the shader's bounded traversal stack provably sufficient.
fn build_node(items: &mut [Item], offset: usize, nodes: &mut Vec<Node>, depth: usize) -> u32 {
    let bounds = items
        .iter()
        .fold(Bounds::empty(), |bounds, item| bounds.union(item.bounds));
    let id = nodes.len() as u32;
    nodes.push(Node {
        min: vec4(bounds.min - Vec3::splat(1e-5)),
        max: vec4(bounds.max + Vec3::splat(1e-5)),
        data: [offset as u32, items.len() as u32, 1, 0],
    });
    if items.len() <= 4 || depth >= 48 {
        return id;
    }
    let centroids = items.iter().fold(Bounds::empty(), |bounds, item| {
        bounds.union(Bounds {
            min: item.center,
            max: item.center,
        })
    });
    const BINS: usize = 12;
    let mut best = (f32::INFINITY, 0, 0);
    for axis in 0..3 {
        let span = centroids.max[axis] - centroids.min[axis];
        if span <= 1e-7 {
            continue;
        }
        let scale = BINS as f32 / span;
        let mut bins = [(Bounds::empty(), 0usize); BINS];
        for item in items.iter() {
            let bin = (((item.center[axis] - centroids.min[axis]) * scale) as usize).min(BINS - 1);
            bins[bin].0 = bins[bin].0.union(item.bounds);
            bins[bin].1 += 1;
        }
        // Accumulate each side once. Rescanning every bin per split candidate
        // costs more than binning itself on the small nodes near the leaves,
        // which is where most of a build's nodes are.
        let mut suffix = [(Bounds::empty(), 0usize); BINS];
        let mut right = (Bounds::empty(), 0usize);
        for split in (1..BINS).rev() {
            right.0 = right.0.union(bins[split].0);
            right.1 += bins[split].1;
            suffix[split] = right;
        }
        let mut left = (Bounds::empty(), 0usize);
        for split in 1..BINS {
            left.0 = left.0.union(bins[split - 1].0);
            left.1 += bins[split - 1].1;
            let right = suffix[split];
            if left.1 == 0 || right.1 == 0 {
                continue;
            }
            let cost = left.0.area() * left.1 as f32 + right.0.area() * right.1 as f32;
            if cost < best.0 {
                best = (cost, axis, split);
            }
        }
    }
    let middle = if best.0.is_finite() {
        let (_, axis, split) = best;
        let split_at = centroids.min[axis]
            + (centroids.max[axis] - centroids.min[axis]) * split as f32 / BINS as f32;
        let mut left = 0;
        for i in 0..items.len() {
            if items[i].center[axis] < split_at {
                items.swap(left, i);
                left += 1;
            }
        }
        left
    } else {
        items.len() / 2
    };
    if middle == 0 || middle == items.len() {
        return id;
    }
    let (left, right) = items.split_at_mut(middle);
    let left = build_node(left, offset, nodes, depth + 1);
    let right = build_node(right, offset + middle, nodes, depth + 1);
    nodes[id as usize].data = [left, right, 0, 0];
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::Primitive;

    /// A mesh that bends keeps its topology, and must look as it would had it
    /// been prepared from nothing.
    #[test]
    fn a_changed_mesh_is_prepared_the_same_from_its_last_version() {
        let mut quads = Mesh::primitive(supersolid_core::Primitive::Cylinder);
        quads.subdivide();
        quads.groups = (0..quads.faces.len())
            .map(|face| u32::from(quads.face_normal(face).y > 0.5))
            .collect();
        quads.attributes = Default::default();
        let mut triangles = quads.clone();
        let cut = quads.triangles_with_faces();
        triangles.groups = cut.iter().map(|(_, face)| quads.groups[*face]).collect();
        triangles.faces = cut.iter().map(|(corners, _)| corners.to_vec()).collect();
        // Whether the topology was kept.
        let same = |mesh: Mesh, before: &MeshGeometry| {
            let mesh = SharedMesh::new(mesh);
            let after = MeshGeometry::after(&mesh, Some(before));
            let new = MeshGeometry::new(&mesh);
            assert!(!new.triangles.is_empty());
            assert_eq!(after.triangles, new.triangles);
            assert_eq!(after.generated, new.generated);
            Arc::ptr_eq(&after.topology, &before.topology)
        };
        let bent = |mesh: &Mesh| {
            let mut mesh = mesh.clone();
            for position in mesh.positions.iter_mut().filter(|p| p.y > 0.0) {
                *position = Vec3::new(position.x * 0.3, position.y + 2.0, position.z);
            }
            mesh
        };
        let first = MeshGeometry::after(&SharedMesh::new(triangles.clone()), None);
        assert!(same(bent(&triangles), &first));
        // Quads may be cut along the other diagonal now.
        same(
            bent(&quads),
            &MeshGeometry::after(&SharedMesh::new(quads.clone()), None),
        );
        let mut regrouped = triangles.clone();
        regrouped.groups.fill(0);
        assert!(!same(regrouped, &first));
        triangles.faces.pop();
        triangles.groups.pop();
        assert!(!same(triangles, &first));
    }

    #[test]
    fn render_hidden_objects_leave_the_render_pass_only() {
        let mut scene = Scene::empty();
        let kept = scene.add(Primitive::Cube);
        let hidden = scene.add(Primitive::Sphere);
        scene.object_mut(hidden).unwrap().transform.translation = Vec3::new(5.0, 0.0, 0.0);
        let all = Geometry::from_scene_for(&scene, Pass::Render)
            .triangles
            .len();
        scene.object_mut(hidden).unwrap().render_visible = false;
        let viewport = Geometry::from_scene_for(&scene, Pass::Viewport);
        let render = Geometry::from_scene_for(&scene, Pass::Render);
        // Solid and Material Preview still draw it; renders leave it out.
        assert_eq!(viewport.triangles.len(), all);
        let cube = {
            let mut only = scene.clone();
            only.object_mut(hidden).unwrap().visible = false;
            Geometry::from_scene(&only).triangles.len()
        };
        assert!(cube > 0 && cube < all);
        assert!(scene.is_drawn(kept, Pass::Render));
        assert_eq!(render.triangles.len(), cube);
        assert!(
            render
                .triangles
                .iter()
                .all(|triangle| triangle.center().x < 2.5),
            "no triangle of the hidden sphere reaches the render geometry"
        );
        // Every traversal builds from the same filtered triangles.
        assert_eq!(Geometry::collect_for(&scene, Pass::Render).len(), cube);
        // The geometry key changes, so a renderer rebuilds when the flag flips.
        let before = crate::render_data::geometry_hash(&scene, Pass::Render);
        scene.object_mut(hidden).unwrap().render_visible = true;
        assert_ne!(
            crate::render_data::geometry_hash(&scene, Pass::Render),
            before
        );
    }

    #[test]
    fn gpu_layout_has_no_implicit_padding() {
        assert_eq!(std::mem::size_of::<Triangle>(), 12 * 16);
        assert_eq!(std::mem::size_of::<Node>(), 3 * 16);
    }

    #[test]
    fn leaves_cover_each_triangle_once_and_enclose_vertices() {
        let mut scene = Scene::default();
        scene.add(Primitive::Sphere);
        let geometry = Geometry::from_scene(&scene);
        let mut coverage = vec![0; geometry.triangles.len()];
        for node in &geometry.nodes {
            if node.data[2] == 0 {
                continue;
            }
            for i in node.data[0]..node.data[0] + node.data[1] {
                coverage[i as usize] += 1;
                for p in [
                    geometry.triangles[i as usize].v0,
                    geometry.triangles[i as usize].v1,
                    geometry.triangles[i as usize].v2,
                ] {
                    let p = Vec3::from_slice(&p);
                    assert!(p.cmpge(Vec3::from_slice(&node.min)).all());
                    assert!(p.cmple(Vec3::from_slice(&node.max)).all());
                }
            }
        }
        assert!(coverage.iter().all(|count| *count == 1));
    }

    #[test]
    fn quad_triangulation_does_not_create_wire_diagonal() {
        let mut scene = Scene::default();
        scene.objects.clear();
        scene.add(Primitive::Plane);
        let geometry = Geometry::from_scene(&scene);
        assert_eq!(geometry.triangles.len(), 2);
        assert!(
            geometry
                .triangles
                .iter()
                .all(|tri| (tri.params[3] as u32).count_ones() == 2)
        );
    }

    #[test]
    fn part_edges_survive_split_vertices_and_coplanar_seams_do_not() {
        // A part-style cube: every face has its own four vertices (sharp
        // shading) and its own group, and the top is split into two coplanar
        // faces, as a boolean can leave it.
        // The front and back faces carry the seam's end vertex on their top
        // edge, as a B-rep shell shares the split edge with both sides.
        let faces: [&[[f32; 3]]; 7] = [
            &[
                [-1., -1., 1.],
                [1., -1., 1.],
                [1., 1., 1.],
                [0., 1., 1.],
                [-1., 1., 1.],
            ],
            &[
                [1., -1., -1.],
                [-1., -1., -1.],
                [-1., 1., -1.],
                [0., 1., -1.],
                [1., 1., -1.],
            ],
            &[
                [-1., -1., -1.],
                [-1., -1., 1.],
                [-1., 1., 1.],
                [-1., 1., -1.],
            ],
            &[[1., -1., 1.], [1., -1., -1.], [1., 1., -1.], [1., 1., 1.]],
            &[
                [-1., -1., -1.],
                [1., -1., -1.],
                [1., -1., 1.],
                [-1., -1., 1.],
            ],
            &[[-1., 1., 1.], [0., 1., 1.], [0., 1., -1.], [-1., 1., -1.]],
            &[[0., 1., 1.], [1., 1., 1.], [1., 1., -1.], [0., 1., -1.]],
        ];
        let mut mesh = Mesh {
            positions: Vec::new(),
            faces: Vec::new(),
            groups: Vec::new(),
            ..Default::default()
        };
        for (group, face) in faces.iter().enumerate() {
            let base = mesh.positions.len() as u32;
            mesh.positions
                .extend(face.iter().map(|p| Vec3::from_array(*p)));
            mesh.faces.push((base..base + face.len() as u32).collect());
            mesh.groups.push(group as u32);
        }
        let topology = Topology::new(&mesh, mesh.triangles_with_faces(), None);
        let drawn = brep_feature_edges(&mesh, &topology);
        let features: Vec<_> = topology
            .table
            .iter()
            .filter(|(edge, _)| drawn[*edge])
            .map(|(_, key)| key)
            .collect();
        let seam_x = |key: &(u32, u32)| {
            [key.0, key.1]
                .iter()
                .all(|&i| mesh.positions[i as usize].x == 0.0)
        };
        // Every cube edge draws from at least one side; the seam never does.
        assert!(
            features.iter().all(|key| !seam_x(key)),
            "coplanar seam drawn"
        );
        let drawn: std::collections::HashSet<_> = features
            .iter()
            .map(|&(a, b)| {
                let (p, q) = (mesh.positions[a as usize], mesh.positions[b as usize]);
                let key = |v: Vec3| (v * 2.0).round().as_ivec3().to_array();
                let (p, q) = (key(p), key(q));
                if p <= q { (p, q) } else { (q, p) }
            })
            .collect();
        // 12 cube edges; the two top edges split by the seam count twice.
        assert_eq!(drawn.len(), 14);
    }

    #[test]
    fn grouped_meshes_hide_edges_inside_a_group() {
        let mut scene = Scene::default();
        scene.objects.clear();
        let id = scene.add(Primitive::Plane);
        // Split the quad into two triangles of one group, plus a third
        // triangle in another group sharing an edge with them.
        let mesh = scene.object_mesh_mut(id).unwrap();
        mesh.positions.push(Vec3::new(3.0, 0.0, 0.0));
        mesh.faces = vec![vec![0, 1, 2], vec![0, 2, 3], vec![3, 2, 4]];
        mesh.groups = vec![7, 7, 9];
        let geometry = Geometry::from_scene(&scene);
        assert_eq!(geometry.triangles.len(), 3);
        let point = |v: [f32; 4]| Vec3::from_slice(&v);
        let mut wire_edges = 0;
        for triangle in &geometry.triangles {
            let mask = triangle.params[3] as u32;
            let corners = [triangle.v0, triangle.v1, triangle.v2].map(point);
            for corner in 0..3 {
                let (a, b) = (corners[(corner + 1) % 3], corners[(corner + 2) % 3]);
                let diagonal = [a, b].contains(&Vec3::new(-1.0, 0.0, -1.0))
                    && [a, b].contains(&Vec3::new(1.0, 0.0, 1.0));
                if diagonal {
                    assert_eq!(mask & (1 << corner), 0, "diagonal inside a group was drawn");
                }
                if mask & (1 << corner) != 0 {
                    wire_edges += 1;
                }
            }
        }
        // Three outer quad edges, the third triangle's two outer edges, and
        // the edge between the groups once from each side.
        assert_eq!(wire_edges, 3 + 2 + 2);
        // Without groups the same triangles draw every edge.
        scene.object_mesh_mut(id).unwrap().groups.clear();
        let ungrouped = Geometry::from_scene(&scene);
        assert!(
            ungrouped
                .triangles
                .iter()
                .all(|triangle| (triangle.params[3] as u32).count_ones() == 3)
        );
    }

    #[test]
    fn triangles_carry_the_active_uv_map_per_corner() {
        let mut scene = Scene::default();
        scene.objects.clear();
        let id = scene.add(Primitive::Plane);
        let mesh = scene.object_mesh(id).unwrap().clone();
        let map = mesh.active_uv_map().unwrap();
        let triangles = Geometry::collect(&scene);
        assert_eq!(triangles.len(), 2);
        for (triangle, (corners, polygon)) in triangles.iter().zip(mesh.triangles_with_faces()) {
            let uvs = triangle.uvs().unwrap();
            for (uv, vertex) in uvs.into_iter().zip(corners) {
                let corner = mesh.faces[polygon].iter().position(|&v| v == vertex);
                assert_eq!(uv, map.uvs[polygon][corner.unwrap()]);
            }
        }
        // A mesh without a UV map leaves the lanes empty.
        scene
            .object_mesh_mut(id)
            .unwrap()
            .attributes
            .uv_maps
            .clear();
        assert!(
            Geometry::collect(&scene)
                .iter()
                .all(|triangle| triangle.uvs().is_none())
        );
    }

    #[test]
    fn nonuniform_object_scale_preserves_smooth_vertex_normals() {
        let mut scene = Scene::default();
        scene.objects.clear();
        let id = scene.add(Primitive::Sphere);
        scene.object_mut(id).unwrap().transform.scale = Vec3::new(1.0, 0.1, 1.0);
        let geometry = Geometry::from_scene(&scene);
        let mut normals = std::collections::HashMap::<[u32; 3], Vec3>::new();
        for triangle in &geometry.triangles {
            for (position, normal) in [
                (triangle.v0, triangle.n0),
                (triangle.v1, triangle.n1),
                (triangle.v2, triangle.n2),
            ] {
                let key = [
                    position[0].to_bits(),
                    position[1].to_bits(),
                    position[2].to_bits(),
                ];
                let normal = Vec3::from_slice(&normal);
                if let Some(previous) = normals.insert(key, normal) {
                    assert!(
                        previous.dot(normal) > 0.9999,
                        "Object scaling introduced a shading crease: {previous:?} vs {normal:?}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "bvh_experiments.rs"]
mod experiments;
