//! Live meshes: vertex data that changes faster than the scene.
//!
//! A sculpt stroke moves thousands of vertices of a mesh that may have a
//! million triangles, many times a second. Rebuilding the scene geometry for
//! that is far too slow, so the editor shares a [`LiveMesh`] with the render
//! worker instead. The renderer remembers where the object's triangles went
//! in its GPU arrays ([`Tracking`]) and, for each frame, rewrites only the
//! triangles around changed vertices and refits the BVH nodes above them.
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use glam::{Mat4, Vec3};

use crate::{
    bvh::{Geometry, Node, TrackedObject, Triangle},
    render_data::Uniforms,
};

static SESSIONS: AtomicU64 = AtomicU64::new(1);

/// Changed vertex indices kept for renderers that fall behind. Older
/// changes make a renderer patch the whole object.
const LOG_LIMIT: usize = 1 << 22;

/// The positions, normals and mask of one mesh object's vertices, in its
/// local space, shared between the editor and the renderer. The renderer
/// draws these instead of the scene's copy of the mesh.
pub struct LiveMesh {
    object: u64,
    session: u64,
    state: Mutex<LiveState>,
}

pub(crate) struct LiveState {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub mask: Vec<f32>,
    pub epoch: u64,
    log: VecDeque<(u64, Vec<u32>)>,
    logged: usize,
}

impl LiveMesh {
    /// A live copy of mesh object `object`'s vertices.
    pub fn new(object: u64, positions: &[Vec3], normals: &[Vec3], mask: &[f32]) -> Arc<Self> {
        let count = positions.len();
        Arc::new(Self {
            object,
            session: SESSIONS.fetch_add(1, Ordering::Relaxed),
            state: Mutex::new(LiveState {
                positions: positions.to_vec(),
                normals: resized(normals, count, Vec3::Y),
                mask: resized(mask, count, 0.0),
                epoch: 0,
                log: VecDeque::new(),
                logged: 0,
            }),
        })
    }

    pub fn object(&self) -> u64 {
        self.object
    }

    pub fn vertex_count(&self) -> usize {
        self.lock().positions.len()
    }

    /// Copy `vertices` from full-length `positions`, `normals` and `mask`
    /// arrays (indices out of range are ignored).
    pub fn update(&self, vertices: &[u32], positions: &[Vec3], normals: &[Vec3], mask: &[f32]) {
        if vertices.is_empty() {
            return;
        }
        let mut state = self.lock();
        let count = state.positions.len();
        let mut changed = Vec::with_capacity(vertices.len());
        for &v in vertices {
            let i = v as usize;
            if i >= count {
                continue;
            }
            if let Some(&p) = positions.get(i) {
                state.positions[i] = p;
            }
            if let Some(&n) = normals.get(i) {
                state.normals[i] = n;
            }
            if let Some(&m) = mask.get(i) {
                state.mask[i] = m;
            }
            changed.push(v);
        }
        state.epoch += 1;
        let epoch = state.epoch;
        state.logged += changed.len();
        state.log.push_back((epoch, changed));
        while state.logged > LOG_LIMIT && state.log.len() > 1 {
            let (_, dropped) = state.log.pop_front().expect("non-empty");
            state.logged -= dropped.len();
        }
    }

    pub(crate) fn session(&self) -> u64 {
        self.session
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, LiveState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl LiveState {
    /// Append the vertices changed after `epoch` to `out`. Returns false
    /// when the log no longer reaches back that far.
    pub(crate) fn changes_since(&self, epoch: u64, out: &mut Vec<u32>) -> bool {
        if epoch >= self.epoch {
            return true;
        }
        if self.log.front().is_none_or(|(first, _)| *first > epoch + 1) {
            return false;
        }
        for (entry, vertices) in &self.log {
            if *entry > epoch {
                out.extend_from_slice(vertices);
            }
        }
        true
    }
}

fn resized<T: Copy>(values: &[T], count: usize, fill: T) -> Vec<T> {
    let mut values = values.to_vec();
    values.resize(count, fill);
    values
}

/// Triangle and node updates for the GPU arrays, applied by a scatter pass.
#[derive(Default)]
pub(crate) struct Patch {
    pub triangle_slots: Vec<u32>,
    /// Six vectors per patched triangle: v0, v1, v2, n0, n1, n2.
    pub triangle_data: Vec<[f32; 4]>,
    pub node_slots: Vec<u32>,
    /// Two vectors per patched node: min and max.
    pub node_data: Vec<[f32; 4]>,
    /// World bounds of the patched triangles, before and after.
    pub bounds: Option<(Vec3, Vec3)>,
}

impl Patch {
    pub fn is_empty(&self) -> bool {
        self.triangle_slots.is_empty() && self.node_slots.is_empty()
    }
}

const NONE: u32 = u32::MAX;
/// Node boxes are padded like `bvh::build_node`'s.
const PAD: f32 = 1e-5;

/// Where a live object's triangles sit in the renderer's arrays, and a CPU
/// copy of the BVH for refitting.
pub(crate) struct Tracking {
    pub session: u64,
    pub object: u64,
    /// The live epoch the GPU arrays show.
    pub epoch: u64,
    transform: Mat4,
    normal_transform: Mat4,
    vertex_count: usize,
    slots: Vec<u32>,
    corners: Vec<[u32; 3]>,
    /// Vertex to tracked triangle lists.
    offsets: Vec<u32>,
    items: Vec<u32>,
    /// The leaf node of each tracked triangle.
    leaf: Vec<u32>,
    parents: Vec<u32>,
    nodes: Vec<Node>,
    /// World-space corners of every GPU triangle, for refitting leaves.
    positions: Vec<[Vec3; 3]>,
    triangle_marks: Vec<u32>,
    node_marks: Vec<u32>,
    pass: u32,
}

impl Tracking {
    pub fn new(geometry: &Geometry, tracked: TrackedObject, session: u64) -> Self {
        let count = tracked.vertex_count;
        let mut offsets = vec![0u32; count + 1];
        for corners in &tracked.corners {
            for &v in corners {
                offsets[v as usize + 1] += 1;
            }
        }
        let mut total = 0;
        for offset in &mut offsets {
            total += *offset;
            *offset = total;
        }
        let mut next = offsets.clone();
        let mut items = vec![0u32; total as usize];
        for (index, corners) in tracked.corners.iter().enumerate() {
            for &v in corners {
                items[next[v as usize] as usize] = index as u32;
                next[v as usize] += 1;
            }
        }
        let mut parents = vec![NONE; geometry.nodes.len()];
        let mut slot_leaf = vec![NONE; geometry.triangles.len()];
        for (index, node) in geometry.nodes.iter().enumerate() {
            if node.data[2] == 0 {
                for child in [node.data[0], node.data[1]] {
                    if let Some(parent) = parents.get_mut(child as usize) {
                        *parent = index as u32;
                    }
                }
            } else {
                let end = (node.data[0] + node.data[1]).min(slot_leaf.len() as u32);
                for slot in node.data[0]..end {
                    slot_leaf[slot as usize] = index as u32;
                }
            }
        }
        let leaf = tracked
            .slots
            .iter()
            .map(|&slot| slot_leaf[slot as usize])
            .collect();
        let positions = geometry
            .triangles
            .iter()
            .map(|t| [t.v0, t.v1, t.v2].map(|v| Vec3::from_slice(&v)))
            .collect();
        Self {
            session,
            object: tracked.object,
            epoch: 0,
            normal_transform: tracked.transform.inverse().transpose(),
            transform: tracked.transform,
            vertex_count: count,
            triangle_marks: vec![0; tracked.slots.len()],
            slots: tracked.slots,
            corners: tracked.corners,
            offsets,
            items,
            leaf,
            parents,
            node_marks: vec![0; geometry.nodes.len()],
            nodes: geometry.nodes.clone(),
            positions,
            pass: 0,
        }
    }

    /// Whether `live` can drive this object's triangles.
    pub fn matches(&self, live: &LiveMesh, state: &LiveState) -> bool {
        live.object == self.object && state.positions.len() == self.vertex_count
    }

    fn corner_data(&self, corners: [u32; 3], state: &LiveState) -> [[f32; 4]; 6] {
        let world = corners.map(|v| self.transform.transform_point3(state.positions[v as usize]));
        let normals = corners.map(|v| {
            self.normal_transform
                .transform_vector3(state.normals[v as usize])
                .normalize_or_zero()
                .extend(state.mask[v as usize].clamp(0.0, 1.0))
                .to_array()
        });
        [
            world[0].extend(0.0).to_array(),
            world[1].extend(0.0).to_array(),
            world[2].extend(0.0).to_array(),
            normals[0],
            normals[1],
            normals[2],
        ]
    }

    /// Write every tracked triangle from `state` into CPU geometry about to
    /// be uploaded, and refit its whole BVH.
    pub fn apply_all(&mut self, geometry: &mut Geometry, state: &LiveState) {
        for index in 0..self.slots.len() {
            let slot = self.slots[index] as usize;
            let data = self.corner_data(self.corners[index], state);
            write_triangle(&mut geometry.triangles[slot], &data);
            self.positions[slot] = [data[0], data[1], data[2]].map(|v| Vec3::from_slice(&v));
        }
        for index in (0..self.nodes.len()).rev() {
            self.fit(index);
        }
        geometry.nodes.clone_from(&self.nodes);
        self.epoch = state.epoch;
    }

    /// The triangle and node updates for `vertices` (changed in `state`).
    pub fn patch(&mut self, vertices: &[u32], state: &LiveState) -> Patch {
        let mut patch = Patch::default();
        self.pass = self.pass.wrapping_add(1);
        if self.pass == 0 {
            self.triangle_marks.fill(0);
            self.node_marks.fill(0);
            self.pass = 1;
        }
        let pass = self.pass;
        let mut leaves = Vec::new();
        for &v in vertices {
            let v = v as usize;
            if v >= self.vertex_count {
                continue;
            }
            for &triangle in &self.items[self.offsets[v] as usize..self.offsets[v + 1] as usize] {
                let t = triangle as usize;
                if self.triangle_marks[t] == pass {
                    continue;
                }
                self.triangle_marks[t] = pass;
                let slot = self.slots[t];
                let data = self.corner_data(self.corners[t], state);
                let new = [data[0], data[1], data[2]].map(|v| Vec3::from_slice(&v));
                let old = std::mem::replace(&mut self.positions[slot as usize], new);
                let (mut min, mut max) = patch
                    .bounds
                    .unwrap_or((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)));
                for p in old.into_iter().chain(new) {
                    min = min.min(p);
                    max = max.max(p);
                }
                patch.bounds = Some((min, max));
                patch.triangle_slots.push(slot);
                patch.triangle_data.extend_from_slice(&data);
                let leaf = self.leaf[t];
                if leaf != NONE && self.node_marks[leaf as usize] != pass {
                    self.node_marks[leaf as usize] = pass;
                    leaves.push(leaf);
                }
            }
        }
        // Refit the changed leaves and every ancestor of a leaf whose box
        // changed. Children follow their parents in the node array, so
        // fitting from the highest index down sees each child first.
        let mut dirty = Vec::new();
        for &leaf in &leaves {
            if !self.fit(leaf as usize) {
                continue;
            }
            let mut node = self.parents[leaf as usize];
            while node != NONE && self.node_marks[node as usize] != pass {
                self.node_marks[node as usize] = pass;
                dirty.push(node);
                node = self.parents[node as usize];
            }
            dirty.push(leaf);
        }
        dirty.sort_unstable_by(|a, b| b.cmp(a));
        let mut changed = Vec::with_capacity(dirty.len());
        for &node in &dirty {
            // Leaves were fitted above; refit only interior nodes.
            if self.nodes[node as usize].data[2] != 0 || self.fit(node as usize) {
                changed.push(node);
            }
        }
        for &node in &changed {
            let node_box = &self.nodes[node as usize];
            patch.node_slots.push(node);
            patch.node_data.push(node_box.min);
            patch.node_data.push(node_box.max);
        }
        self.epoch = state.epoch;
        patch
    }

    /// Recompute a node's box from its triangles or children. Returns
    /// whether it changed.
    fn fit(&mut self, index: usize) -> bool {
        let node = self.nodes[index];
        let (min, max) = if node.data[2] != 0 {
            let end = (node.data[0] + node.data[1]).min(self.positions.len() as u32);
            let (mut min, mut max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            for slot in node.data[0]..end {
                for p in self.positions[slot as usize] {
                    min = min.min(p);
                    max = max.max(p);
                }
            }
            (min - Vec3::splat(PAD), max + Vec3::splat(PAD))
        } else {
            let (a, b) = (
                &self.nodes[node.data[0] as usize],
                &self.nodes[node.data[1] as usize],
            );
            (
                Vec3::from_slice(&a.min).min(Vec3::from_slice(&b.min)),
                Vec3::from_slice(&a.max).max(Vec3::from_slice(&b.max)),
            )
        };
        let (min, max) = (min.extend(0.0).to_array(), max.extend(0.0).to_array());
        let node = &mut self.nodes[index];
        if node.min == min && node.max == max {
            return false;
        }
        node.min = min;
        node.max = max;
        true
    }
}

/// The pixels (x0, y0, x1, y1, end exclusive) that a change inside the
/// world box `min`..`max` can affect in a Solid frame, or `None` when the box
/// reaches behind the camera. `margin` widens the box for contact shading
/// and `pixels` adds a border for antialiasing and line probes.
pub(crate) fn screen_region(
    uniforms: &Uniforms,
    min: Vec3,
    max: Vec3,
    margin: f32,
    pixels: f32,
) -> Option<[u32; 4]> {
    let origin = Vec3::from_slice(&uniforms.cam_origin[..3]);
    let right = Vec3::from_slice(&uniforms.cam_right[..3]);
    let up = Vec3::from_slice(&uniforms.cam_up[..3]);
    let forward = Vec3::from_slice(&uniforms.cam_forward[..3]);
    let [tan, aspect, ortho_half_height, ortho] = uniforms.camera;
    let (width, height) = (uniforms.image[0] as f32, uniforms.image[1] as f32);
    let (min, max) = (min - Vec3::splat(margin), max + Vec3::splat(margin));
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    let (mut x0, mut y0) = (f32::INFINITY, f32::INFINITY);
    let (mut x1, mut y1) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for corner in 0..8 {
        let p = Vec3::new(
            if corner & 1 == 0 { min.x } else { max.x },
            if corner & 2 == 0 { min.y } else { max.y },
            if corner & 4 == 0 { min.z } else { max.z },
        );
        let delta = p - origin;
        let half_height = if ortho > 0.5 {
            ortho_half_height
        } else {
            let depth = delta.dot(forward);
            if depth <= 1e-4 {
                return None;
            }
            tan * depth
        };
        let x = width * 0.5 + width * 0.5 * delta.dot(right) / (aspect * half_height);
        let y = height * 0.5 - height * 0.5 * delta.dot(up) / half_height;
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let clamp = |v: f32, limit: f32| v.clamp(0.0, limit) as u32;
    let region = [
        clamp((x0 - pixels).floor(), width),
        clamp((y0 - pixels).floor(), height),
        clamp((x1 + pixels).ceil(), width),
        clamp((y1 + pixels).ceil(), height),
    ];
    Some(region)
}

fn write_triangle(triangle: &mut Triangle, data: &[[f32; 4]; 6]) {
    triangle.v0 = data[0];
    triangle.v1 = data[1];
    triangle.v2 = data[2];
    triangle.n0 = data[3];
    triangle.n1 = data[4];
    triangle.n2 = data[5];
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::{Primitive, Scene};

    fn sphere_scene() -> (Scene, u64) {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Sphere);
        (scene, id)
    }

    fn live_for(scene: &Scene, id: u64) -> Arc<LiveMesh> {
        let mesh = scene.object_mesh(id).unwrap();
        let normals: Vec<Vec3> = mesh.positions.iter().map(|p| p.normalize()).collect();
        LiveMesh::new(id, &mesh.positions, &normals, &[])
    }

    /// Every leaf box encloses its triangles and every parent its children.
    fn assert_bounds(geometry_nodes: &[Node], triangles: &[Triangle]) {
        for node in geometry_nodes {
            let (min, max) = (Vec3::from_slice(&node.min), Vec3::from_slice(&node.max));
            if node.data[2] != 0 {
                for t in &triangles[node.data[0] as usize..(node.data[0] + node.data[1]) as usize] {
                    for v in [t.v0, t.v1, t.v2] {
                        let p = Vec3::from_slice(&v);
                        assert!(p.cmpge(min).all() && p.cmple(max).all());
                    }
                }
            } else {
                for child in [node.data[0], node.data[1]] {
                    let c = &geometry_nodes[child as usize];
                    assert!(Vec3::from_slice(&c.min).cmpge(min).all());
                    assert!(Vec3::from_slice(&c.max).cmple(max).all());
                }
            }
        }
    }

    #[test]
    fn patches_match_a_full_rebuild() {
        let (mut scene, id) = sphere_scene();
        scene.object_mut(id).unwrap().transform.translation = Vec3::new(1.0, 2.0, 3.0);
        let (mut geometry, tracked) = Geometry::from_scene_tracking(&scene, Some(id));
        let tracked = tracked.expect("the sphere is tracked");
        assert_eq!(tracked.slots.len(), geometry.triangles.len());
        let live = live_for(&scene, id);
        let mut tracking = Tracking::new(&geometry, tracked, live.session());

        // Pull the top cap out and tell the renderer.
        let mesh = scene.object_mesh(id).unwrap().clone();
        let mut moved = mesh.positions.clone();
        let changed: Vec<u32> = (0..moved.len() as u32)
            .filter(|&v| moved[v as usize].y > 0.8)
            .collect();
        for &v in &changed {
            moved[v as usize] *= 1.5;
        }
        let normals: Vec<Vec3> = moved.iter().map(|p| p.normalize()).collect();
        live.update(&changed, &moved, &normals, &vec![1.0; moved.len()]);

        let state = live.lock();
        let mut vertices = Vec::new();
        assert!(state.changes_since(tracking.epoch, &mut vertices));
        assert_eq!(vertices, changed);
        let patch = tracking.patch(&vertices, &state);
        assert!(!patch.triangle_slots.is_empty());
        assert!(!patch.node_slots.is_empty(), "the root grows");
        for (index, &slot) in patch.triangle_slots.iter().enumerate() {
            let data = &patch.triangle_data[index * 6..index * 6 + 6];
            let triangle = &mut geometry.triangles[slot as usize];
            write_triangle(triangle, data.try_into().unwrap());
        }
        for (index, &node) in patch.node_slots.iter().enumerate() {
            geometry.nodes[node as usize].min = patch.node_data[index * 2];
            geometry.nodes[node as usize].max = patch.node_data[index * 2 + 1];
        }
        assert_bounds(&geometry.nodes, &geometry.triangles);
        // Patched positions are the moved, translated ones.
        let top = moved
            .iter()
            .map(|p| *p + Vec3::new(1.0, 2.0, 3.0))
            .fold(f32::NEG_INFINITY, |m, p| m.max(p.y));
        let drawn = geometry
            .triangles
            .iter()
            .flat_map(|t| [t.v0[1], t.v1[1], t.v2[1]])
            .fold(f32::NEG_INFINITY, f32::max);
        assert!((top - drawn).abs() < 1e-5);
        // The mask reaches the spare normal lanes of patched triangles.
        let slot = patch.triangle_slots[0] as usize;
        assert_eq!(geometry.triangles[slot].n0[3], 1.0);

        // A full application agrees with the patch.
        let (mut fresh, tracked) = Geometry::from_scene_tracking(&scene, Some(id));
        let mut full = Tracking::new(&fresh, tracked.unwrap(), live.session());
        full.apply_all(&mut fresh, &state);
        assert_bounds(&fresh.nodes, &fresh.triangles);
        for (a, b) in fresh.triangles.iter().zip(&geometry.triangles) {
            assert_eq!([a.v0, a.v1, a.v2], [b.v0, b.v1, b.v2]);
            assert_eq!([a.n0[3], a.n1[3], a.n2[3]], [b.n0[3], b.n1[3], b.n2[3]]);
        }
    }

    #[test]
    fn the_change_log_falls_back_to_a_full_patch() {
        let (scene, id) = sphere_scene();
        let live = live_for(&scene, id);
        let positions = scene.object_mesh(id).unwrap().positions.clone();
        live.update(&[0, 1], &positions, &[], &[]);
        live.update(&[2], &positions, &[], &[]);
        let state = live.lock();
        let mut out = Vec::new();
        assert!(state.changes_since(1, &mut out));
        assert_eq!(out, vec![2]);
        out.clear();
        assert!(state.changes_since(0, &mut out));
        assert_eq!(out, vec![0, 1, 2]);
        out.clear();
        assert!(state.changes_since(2, &mut out));
        assert!(out.is_empty());
        drop(state);
        // Exceed the log: early epochs can no longer be patched.
        let many: Vec<u32> = (0..positions.len() as u32)
            .cycle()
            .take(LOG_LIMIT + 8)
            .collect();
        live.update(&many, &positions, &[], &[]);
        live.update(&[3], &positions, &[], &[]);
        let state = live.lock();
        assert!(!state.changes_since(0, &mut out));
    }
}
