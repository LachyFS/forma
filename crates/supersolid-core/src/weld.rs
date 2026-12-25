//! Vertex welding: merge vertices into others, compact unused vertices and
//! merge by distance. Corners keep their own attributes when their vertex is
//! merged, so UVs on either side of a weld stay where they were.
use crate::{Mesh, attributes::edge_key, topology::FxHashMap};
use anyhow::{Result, ensure};
use glam::Vec3;
use std::collections::BTreeSet;

/// How a weld renumbered the mesh.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WeldMap {
    /// New index of each old vertex; `u32::MAX` for removed vertices.
    /// Merged vertices map to their target's new index.
    pub vertices: Vec<u32>,
    /// For each new face, the old face it came from.
    pub face_origins: Vec<usize>,
}

impl WeldMap {
    /// The new index of `vertex`, if it survived.
    pub fn vertex(&self, vertex: u32) -> Option<u32> {
        self.vertices
            .get(vertex as usize)
            .copied()
            .filter(|&v| v != u32::MAX)
    }

    /// New faces that came from any of `faces`.
    pub fn faces_from(&self, faces: &BTreeSet<usize>) -> BTreeSet<usize> {
        self.face_origins
            .iter()
            .enumerate()
            .filter(|(_, origin)| faces.contains(origin))
            .map(|(face, _)| face)
            .collect()
    }
}

impl Mesh {
    /// Merge each vertex `v` into `target[v]` (`target[v] == v` keeps it).
    /// Chains are followed to their end; cycles are rejected. The surviving
    /// vertex keeps its position (move it first to merge elsewhere) and takes
    /// the average weight of the vertices merged into it.
    ///
    /// Repeated corners collapse, faces that come to visit a vertex twice
    /// are split there, faces with fewer than three corners or no area are
    /// removed, an exact duplicate face is kept once, and a pair of opposite
    /// duplicates (an internal wall) is removed. Unused vertices are removed.
    /// Fails without changing the mesh if the result is invalid or empty.
    pub fn weld_vertices(&mut self, target: &[u32]) -> Result<WeldMap> {
        ensure!(
            target.len() == self.positions.len(),
            "Weld target must list one vertex per vertex"
        );
        let count = self.positions.len();
        ensure!(
            target.iter().all(|&t| (t as usize) < count),
            "Weld target references a missing vertex"
        );
        // Every vertex on a chain learns its end at once: a merged array has
        // chains as long as its copy count.
        let mut root = vec![u32::MAX; count];
        let mut chain = Vec::new();
        for start in 0..count as u32 {
            let mut current = start;
            chain.clear();
            while root[current as usize] == u32::MAX && target[current as usize] != current {
                chain.push(current);
                ensure!(chain.len() <= count, "Weld targets form a cycle");
                current = target[current as usize];
            }
            let end = match root[current as usize] {
                u32::MAX => current,
                known => known,
            };
            root[current as usize] = end;
            for &vertex in &chain {
                root[vertex as usize] = end;
            }
        }

        let mut faces = Vec::with_capacity(self.faces.len());
        let mut origins = Vec::with_capacity(self.faces.len());
        let mut uvs: Vec<Vec<Vec<glam::Vec2>>> = vec![Vec::new(); self.attributes.uv_maps.len()];
        let mut pending: Vec<(Vec<u32>, Vec<usize>)> = Vec::new();
        for (index, face) in self.faces.iter().enumerate() {
            // Corners as (vertex, original corner index), repeats collapsed.
            let mut corners: Vec<(u32, usize)> = Vec::with_capacity(face.len());
            for (k, &v) in face.iter().enumerate() {
                let v = root[v as usize];
                if corners.last().is_some_and(|&(last, _)| last == v) {
                    continue;
                }
                corners.push((v, k));
            }
            while corners.len() > 1 && corners.first().map(|c| c.0) == corners.last().map(|c| c.0) {
                corners.pop();
            }
            pending.clear();
            split_loop(corners, &mut pending);
            for (vertices, sources) in pending.drain(..) {
                if vertices.len() < 3 {
                    continue;
                }
                for (map, out) in self.attributes.uv_maps.iter().zip(&mut uvs) {
                    out.push(sources.iter().map(|&k| map.uvs[index][k]).collect());
                }
                faces.push(vertices);
                origins.push(index);
            }
        }

        // Duplicate faces: keep one copy of identical loops, drop opposite pairs.
        let mut keep = vec![true; faces.len()];
        let mut seen: FxHashMap<Vec<u32>, usize> = FxHashMap::default();
        for (index, face) in faces.iter().enumerate() {
            let forward = canonical_loop(face.iter().copied());
            let backward = canonical_loop(face.iter().rev().copied());
            if let Some(&other) = seen.get(&forward)
                && keep[other]
            {
                keep[index] = false;
                continue;
            }
            if let Some(&other) = seen.get(&backward)
                && keep[other]
                && forward != backward
            {
                keep[other] = false;
                keep[index] = false;
                continue;
            }
            seen.insert(forward, index);
        }
        // Zero-area faces left by the weld.
        for (index, face) in faces.iter().enumerate() {
            if keep[index]
                && !crate::mesh::spans_area(
                    &self.positions,
                    face,
                    crate::mesh::polygon_normal(&self.positions, face),
                )
            {
                keep[index] = false;
            }
        }

        let mut edited = self.clone();
        edited.groups = if self.has_groups() {
            origins
                .iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|(&o, _)| self.groups[o])
                .collect()
        } else {
            Vec::new()
        };
        let mut kept_origins = Vec::new();
        edited.faces = faces
            .into_iter()
            .zip(&keep)
            .zip(&origins)
            .filter(|((_, k), _)| **k)
            .map(|((face, _), &origin)| {
                kept_origins.push(origin);
                face
            })
            .collect();
        if self.has_material_indices() {
            edited.attributes.material_indices = kept_origins
                .iter()
                .map(|&origin| self.face_material(origin))
                .collect();
            edited.compact_material_indices();
        }
        for (map, data) in edited.attributes.uv_maps.iter_mut().zip(uvs) {
            map.uvs = data
                .into_iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|(uvs, _)| uvs)
                .collect();
        }
        // Average weights into each surviving root.
        if !edited.attributes.weights.is_empty() {
            let mut members = vec![0u32; count];
            for &r in &root {
                members[r as usize] += 1;
            }
            for layer in &mut edited.attributes.weights {
                let mut sums = vec![0.0f32; count];
                for (v, &r) in root.iter().enumerate() {
                    sums[r as usize] += layer.weights[v];
                }
                for (v, sum) in sums.into_iter().enumerate() {
                    if members[v] > 0 {
                        layer.weights[v] = sum / members[v] as f32;
                    }
                }
            }
        }
        for flags in [
            &mut edited.attributes.seams,
            &mut edited.attributes.sharp_edges,
        ] {
            *flags = flags
                .iter()
                .map(|&[a, b]| edge_key(root[a as usize], root[b as usize]))
                .filter(|[a, b]| a != b)
                .collect();
        }
        let compact = edited.remove_unused_vertices();
        ensure!(!edited.faces.is_empty(), "Welding would remove every face");
        edited.validate()?;
        *self = edited;
        Ok(WeldMap {
            vertices: root.iter().map(|&r| compact[r as usize]).collect(),
            face_origins: kept_origins,
        })
    }

    /// Remove vertices no face uses, renumbering faces, weights and edge
    /// flags. Returns the new index of each old vertex (`u32::MAX` if removed).
    pub fn remove_unused_vertices(&mut self) -> Vec<u32> {
        let mut used = vec![false; self.positions.len()];
        for face in &self.faces {
            for &v in face {
                if let Some(slot) = used.get_mut(v as usize) {
                    *slot = true;
                }
            }
        }
        self.compact_vertices(&used)
    }

    /// Keep only vertices with `keep[v]`, renumbering faces, weights and edge
    /// flags. Faces must not reference removed vertices. Returns the new
    /// index of each old vertex (`u32::MAX` if removed).
    pub(crate) fn compact_vertices(&mut self, keep: &[bool]) -> Vec<u32> {
        let mut remap = vec![u32::MAX; self.positions.len()];
        let mut next = 0u32;
        for (v, &k) in keep.iter().enumerate() {
            if k {
                remap[v] = next;
                next += 1;
            }
        }
        if next as usize == self.positions.len() {
            self.prune_edge_flags();
            return remap;
        }
        let mut write = 0;
        #[allow(clippy::needless_range_loop)] // moves several parallel arrays
        for read in 0..self.positions.len() {
            if keep[read] {
                self.positions[write] = self.positions[read];
                for layer in &mut self.attributes.weights {
                    layer.weights[write] = layer.weights[read];
                }
                write += 1;
            }
        }
        self.positions.truncate(write);
        for layer in &mut self.attributes.weights {
            layer.weights.truncate(write);
        }
        for face in &mut self.faces {
            for v in face {
                *v = remap[*v as usize];
            }
        }
        for flags in [&mut self.attributes.seams, &mut self.attributes.sharp_edges] {
            *flags = flags
                .iter()
                .filter_map(|&[a, b]| {
                    let (a, b) = (remap[a as usize], remap[b as usize]);
                    (a != u32::MAX && b != u32::MAX).then(|| edge_key(a, b))
                })
                .collect();
        }
        self.prune_edge_flags();
        remap
    }

    /// Merge vertices closer than `distance` (Blender's Merge by Distance).
    /// Only `vertices` are considered when given. Each cluster merges into its
    /// lowest-index vertex, which keeps its position. Returns how many
    /// vertices were removed and the renumbering. Leaves the mesh unchanged
    /// on error or when nothing merges.
    pub fn merge_by_distance(
        &mut self,
        vertices: Option<&BTreeSet<u32>>,
        distance: f32,
    ) -> Result<(usize, WeldMap)> {
        ensure!(
            distance.is_finite() && distance >= 0.0,
            "Merge distance must be finite and not negative"
        );
        self.validate()?;
        let target = merge_targets(&self.positions, vertices, distance);
        let merged = target
            .iter()
            .enumerate()
            .filter(|(v, t)| **t as usize != *v)
            .count();
        if merged == 0 {
            return Ok((
                0,
                WeldMap {
                    vertices: (0..self.positions.len() as u32).collect(),
                    face_origins: (0..self.faces.len()).collect(),
                },
            ));
        }
        let before = self.positions.len();
        let map = self.weld_vertices(&target)?;
        Ok((before - self.positions.len(), map))
    }
}

/// For each vertex, the lowest-index vertex within `distance` that is itself
/// kept (greedy clustering in index order on a uniform grid).
pub(crate) fn merge_targets(
    positions: &[Vec3],
    vertices: Option<&BTreeSet<u32>>,
    distance: f32,
) -> Vec<u32> {
    let mut target: Vec<u32> = (0..positions.len() as u32).collect();
    let cell = distance.max(1.0e-12);
    let key = |p: Vec3| -> (i64, i64, i64) {
        let q = (p / cell).floor();
        (q.x as i64, q.y as i64, q.z as i64)
    };
    let mut grid: FxHashMap<(i64, i64, i64), Vec<u32>> = FxHashMap::default();
    let limit = distance * distance;
    for v in 0..positions.len() as u32 {
        if vertices.is_some_and(|set| !set.contains(&v)) {
            continue;
        }
        let p = positions[v as usize];
        let (x, y, z) = key(p);
        let mut found: Option<u32> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let Some(roots) = grid.get(&(x + dx, y + dy, z + dz)) else {
                        continue;
                    };
                    for &r in roots {
                        if positions[r as usize].distance_squared(p) <= limit
                            && found.is_none_or(|f| r < f)
                        {
                            found = Some(r);
                        }
                    }
                }
            }
        }
        match found {
            Some(r) => target[v as usize] = r,
            None => grid.entry((x, y, z)).or_default().push(v),
        }
    }
    target
}

/// Split a corner loop wherever it revisits a vertex.
fn split_loop(corners: Vec<(u32, usize)>, out: &mut Vec<(Vec<u32>, Vec<usize>)>) {
    let mut stack = vec![corners];
    while let Some(corners) = stack.pop() {
        let mut repeat = None;
        'find: for i in 0..corners.len() {
            for j in i + 1..corners.len() {
                if corners[i].0 == corners[j].0 {
                    repeat = Some((i, j));
                    break 'find;
                }
            }
        }
        match repeat {
            None => out.push(corners.into_iter().unzip()),
            Some((i, j)) => {
                let inner: Vec<_> = corners[i..j].to_vec();
                let outer: Vec<_> = corners[j..].iter().chain(&corners[..i]).copied().collect();
                for part in [inner, outer] {
                    if part.len() >= 3 {
                        stack.push(part);
                    }
                }
            }
        }
    }
}

/// A rotation-invariant key for a vertex loop: rotated to start at its
/// smallest vertex.
fn canonical_loop(vertices: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut loop_: Vec<u32> = vertices.collect();
    if let Some(start) = loop_
        .iter()
        .enumerate()
        .min_by_key(|(_, v)| **v)
        .map(|(i, _)| i)
    {
        loop_.rotate_left(start);
    }
    loop_
}
