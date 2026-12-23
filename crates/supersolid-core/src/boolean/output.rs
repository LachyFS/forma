//! Assembling the selected pieces into the result mesh, with merged and
//! interpolated attributes.
use super::Split;
use super::intersect::{Arrangement, Tri, dominant_axis, project};
use crate::attributes::{MAX_UV_MAPS, MAX_WEIGHT_LAYERS, UvMap, WeightLayer, edge_key};
use crate::{Mesh, topology::FxHashMap};
use anyhow::{Result, anyhow, bail, ensure};
use glam::{Vec2, Vec3};

const MAX_ELEMENTS: usize = 2_000_000;

/// Where a corner's attributes come from.
#[derive(Clone, Copy)]
pub(super) enum Corner {
    /// Corner `index` of the source polygon.
    Polygon(u32),
    /// Point `point` inside arrangement triangle `tri`.
    Piece { tri: u32, point: u32 },
}

/// Where a vertex's weights come from, per operand.
#[derive(Clone, Copy)]
enum Source {
    Vertex(u32),
    Point { tri: u32, point: u32 },
}

/// One output face and where it comes from.
pub(super) struct Face {
    pub mesh: u8,
    /// Source polygon in its operand.
    pub face: u32,
    /// Arrangement triangle the face lies in (for a whole polygon, its
    /// first triangle).
    pub tri: u32,
    pub vertices: Vec<u32>,
    pub corners: Vec<Corner>,
}

pub(super) fn build(
    meshes: [&Mesh; 2],
    arrangement: &Arrangement,
    split: &Split,
    patch_of: &[u32],
    keep: &[Option<bool>],
) -> Result<Mesh> {
    let mut faces: Vec<Face> = Vec::new();
    let mut positions: Vec<Vec3> = Vec::new();
    let mut vertex_of_point: FxHashMap<u32, u32> = FxHashMap::default();
    let mut point_of_vertex: Vec<u32> = Vec::new();
    let mut sources: Vec<[Option<Source>; 2]> = Vec::new();
    let ranges = [
        0..arrangement.split,
        arrangement.split..arrangement.tris.len(),
    ];
    for (m, range) in ranges.into_iter().enumerate() {
        let mesh = meshes[m];
        let mut start = range.start;
        while start < range.end {
            let face = arrangement.tris[start].face;
            let mut end = start + 1;
            while end < range.end && arrangement.tris[end].face == face {
                end += 1;
            }
            let mut emitted: Vec<(Vec<u32>, Vec<Corner>, u32)> = Vec::new();
            let first_patch = patch_of[split.ranges[start].0 as usize];
            let polygon_kept = (start..end)
                .all(|t| split.whole[t] && patch_of[split.ranges[t].0 as usize] == first_patch);
            match (polygon_kept, keep[first_patch as usize]) {
                (true, Some(flip)) => {
                    let polygon = &mesh.faces[face as usize];
                    let mut order: Vec<u32> = (0..polygon.len() as u32).collect();
                    if flip {
                        order.reverse();
                    }
                    let points = order
                        .iter()
                        .map(|&c| arrangement.ids[m][polygon[c as usize] as usize])
                        .collect();
                    emitted.push((
                        points,
                        order.into_iter().map(Corner::Polygon).collect(),
                        start as u32,
                    ));
                }
                (true, None) => {}
                (false, _) => {
                    for t in start..end {
                        let (from, to) = split.ranges[t];
                        for p in from..to {
                            let Some(flip) = keep[patch_of[p as usize] as usize] else {
                                continue;
                            };
                            let mut v = split.pieces[p as usize].v;
                            if flip {
                                v.swap(1, 2);
                            }
                            let corners = v
                                .iter()
                                .map(|&point| Corner::Piece {
                                    tri: t as u32,
                                    point,
                                })
                                .collect();
                            emitted.push((v.to_vec(), corners, t as u32));
                        }
                    }
                }
            }
            for (points, corners, tri) in emitted {
                let mut vertices = Vec::with_capacity(points.len());
                for (&point, &corner) in points.iter().zip(&corners) {
                    let vertex = *vertex_of_point.entry(point).or_insert_with(|| {
                        positions.push(arrangement.points[point as usize].as_vec3() + Vec3::ZERO);
                        point_of_vertex.push(point);
                        sources.push([None, None]);
                        (positions.len() - 1) as u32
                    });
                    let source = match corner {
                        Corner::Polygon(c) => Source::Vertex(mesh.faces[face as usize][c as usize]),
                        Corner::Piece { tri, point } => {
                            let t = &arrangement.tris[tri as usize];
                            match t.v.iter().position(|&x| x == point) {
                                Some(k) => Source::Vertex(t.orig[k]),
                                None => Source::Point { tri, point },
                            }
                        }
                    };
                    let slot = &mut sources[vertex as usize][m];
                    if slot.is_none() || matches!(source, Source::Vertex(_)) {
                        *slot = Some(source);
                    }
                    vertices.push(vertex);
                }
                faces.push(Face {
                    mesh: m as u8,
                    face,
                    tri,
                    vertices,
                    corners,
                });
            }
            start = end;
        }
    }
    ensure!(!faces.is_empty(), "The boolean result is empty");
    ensure!(
        faces.len() <= MAX_ELEMENTS && positions.len() <= MAX_ELEMENTS,
        "The boolean result would exceed the two million vertex/face limit"
    );

    // Rounding to f32 can flatten slivers; repair them, then drop the
    // vertices that edge collapses removed.
    let redirect = super::repair::repair(arrangement, &mut faces, &positions, &point_of_vertex);
    let mut compact = vec![u32::MAX; positions.len()];
    let mut kept_positions = Vec::new();
    let mut kept_sources = Vec::new();
    for face in &mut faces {
        for vertex in &mut face.vertices {
            let old = *vertex as usize;
            if compact[old] == u32::MAX {
                compact[old] = kept_positions.len() as u32;
                kept_positions.push(positions[old]);
                kept_sources.push(sources[old]);
            }
            *vertex = compact[old];
        }
    }
    let positions = kept_positions;
    let sources = kept_sources;
    for vertex in vertex_of_point.values_mut() {
        *vertex = compact[redirect[*vertex as usize] as usize];
    }
    vertex_of_point.retain(|_, vertex| *vertex != u32::MAX);
    ensure!(!faces.is_empty(), "The boolean result is empty");

    let mut result = Mesh::new(
        positions,
        faces.iter().map(|face| face.vertices.clone()).collect(),
    );
    if meshes[0].has_groups() && meshes[1].has_groups() {
        let offset = meshes[0].groups.iter().copied().max().map_or(0, |g| g + 1);
        result.groups = faces
            .iter()
            .map(|face| {
                let group = meshes[usize::from(face.mesh)].groups[face.face as usize];
                if face.mesh == 0 {
                    group
                } else {
                    group + offset
                }
            })
            .collect();
    }

    // Face material indices stay index based (Blender's default): a face
    // keeps its operand's slot number.
    if meshes.iter().any(|mesh| mesh.has_material_indices()) {
        result.attributes.material_indices = faces
            .iter()
            .map(|face| meshes[usize::from(face.mesh)].face_material(face.face as usize))
            .collect();
        result.compact_material_indices();
    }

    // UV maps, merged by name: the first operand's maps, then new names.
    let mut names: Vec<&str> = Vec::new();
    for mesh in meshes {
        for map in &mesh.attributes.uv_maps {
            if !names.contains(&map.name.as_str()) {
                names.push(&map.name);
            }
        }
    }
    ensure!(
        names.len() <= MAX_UV_MAPS,
        "The boolean result would exceed {MAX_UV_MAPS} UV maps"
    );
    let mut maps = Vec::with_capacity(names.len());
    for name in &names {
        let source = meshes.map(|mesh| mesh.uv_map(name));
        let uvs = faces
            .iter()
            .map(|face| {
                let Some(map) = source[usize::from(face.mesh)] else {
                    return vec![Vec2::ZERO; face.corners.len()];
                };
                let Some(corner_uvs) = map.uvs.get(face.face as usize) else {
                    return vec![Vec2::ZERO; face.corners.len()];
                };
                let at = |c: u32| corner_uvs.get(c as usize).copied().unwrap_or(Vec2::ZERO);
                face.corners
                    .iter()
                    .map(|&corner| match corner {
                        Corner::Polygon(c) => at(c),
                        Corner::Piece { tri, point } => {
                            let t = &arrangement.tris[tri as usize];
                            let weights = barycentric(arrangement, t, point);
                            let mut uv = glam::DVec2::ZERO;
                            for (&c, &w) in t.corners.iter().zip(&weights) {
                                uv += at(c).as_dvec2() * w;
                            }
                            uv.as_vec2()
                        }
                    })
                    .collect()
            })
            .collect();
        maps.push(UvMap {
            name: (*name).to_owned(),
            uvs,
        });
    }
    result.attributes.uv_maps = maps;
    result.attributes.active_uv_map = meshes
        .iter()
        .find_map(|mesh| mesh.active_uv_map())
        .and_then(|map| names.iter().position(|&name| name == map.name))
        .unwrap_or(0);

    // Weight layers, merged by name; the first operand's values win.
    let mut names: Vec<&str> = Vec::new();
    for mesh in meshes {
        for layer in &mesh.attributes.weights {
            if !names.contains(&layer.name.as_str()) {
                names.push(&layer.name);
            }
        }
    }
    ensure!(
        names.len() <= MAX_WEIGHT_LAYERS,
        "The boolean result would exceed {MAX_WEIGHT_LAYERS} weight layers"
    );
    let mut layers = Vec::with_capacity(names.len());
    for name in &names {
        let source = meshes.map(|mesh| mesh.weight_layer(name));
        let weights = sources
            .iter()
            .map(|origin| {
                for m in 0..2 {
                    if let (Some(layer), Some(from)) = (source[m], origin[m]) {
                        return weight(arrangement, &layer.weights, from);
                    }
                }
                0.0
            })
            .collect();
        layers.push(WeightLayer {
            name: (*name).to_owned(),
            weights,
        });
    }
    result.attributes.weights = layers;

    // Seam and sharp flags follow the pieces of their source edges.
    for (m, mesh) in meshes.iter().enumerate() {
        for (flags, target) in [
            (&mesh.attributes.seams, &mut result.attributes.seams),
            (
                &mesh.attributes.sharp_edges,
                &mut result.attributes.sharp_edges,
            ),
        ] {
            for &[a, b] in flags {
                let ids = &arrangement.ids[m];
                let (Some(&pa), Some(&pb)) = (ids.get(a as usize), ids.get(b as usize)) else {
                    continue;
                };
                let chain = arrangement.edge_chain(pa, pb);
                for pair in chain.windows(2) {
                    if let (Some(&x), Some(&y)) =
                        (vertex_of_point.get(&pair[0]), vertex_of_point.get(&pair[1]))
                        && x != y
                    {
                        target.insert(edge_key(x, y));
                    }
                }
            }
        }
    }
    result.prune_edge_flags();
    result.validate().map_err(|error| {
        anyhow!(
            "Boolean produced invalid geometry ({error}); the operands may be nearly degenerate"
        )
    })?;
    if result.faces.is_empty() {
        bail!("The boolean result is empty");
    }
    Ok(result)
}

/// Barycentric coordinates of `point` in triangle `tri`, clamped to it.
fn barycentric(arrangement: &Arrangement, tri: &Tri, point: u32) -> [f64; 3] {
    if let Some(k) = tri.v.iter().position(|&v| v == point) {
        let mut weights = [0.0; 3];
        weights[k] = 1.0;
        return weights;
    }
    let axis = dominant_axis(tri.normal);
    let [a, b, c] = tri.v.map(|v| project(arrangement.points[v as usize], axis));
    let q = project(arrangement.points[point as usize], axis);
    let total = (b - a).perp_dot(c - a);
    if total == 0.0 || !total.is_finite() {
        return [1.0 / 3.0; 3];
    }
    let s = ((q - a).perp_dot(c - a) / total).clamp(0.0, 1.0);
    let t = ((b - a).perp_dot(q - a) / total).clamp(0.0, 1.0);
    let r = (1.0 - s - t).max(0.0);
    let sum = r + s + t;
    [r / sum, s / sum, t / sum]
}

fn weight(arrangement: &Arrangement, weights: &[f32], source: Source) -> f32 {
    match source {
        Source::Vertex(v) => weights.get(v as usize).copied().unwrap_or(0.0),
        Source::Point { tri, point } => {
            let t = &arrangement.tris[tri as usize];
            let lambda = barycentric(arrangement, t, point);
            let mut value = 0.0f64;
            for (&vertex, &l) in t.orig.iter().zip(&lambda) {
                value += f64::from(weights.get(vertex as usize).copied().unwrap_or(0.0)) * l;
            }
            value as f32
        }
    }
}
