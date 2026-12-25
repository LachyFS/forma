//! Mesh primitives with Blender's topology (vertex and face counts match
//! Blender's primitive nodes), built +Y up with outward faces and without
//! UV maps.
use super::kinds::{FillType, LineMode};
use crate::Mesh;
use anyhow::{Result, ensure};
use glam::Vec3;
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};

fn budget(vertices: u128, faces: u128) -> Result<()> {
    let limit = super::geometry::MAX_REALIZED_ELEMENTS as u128;
    ensure!(
        vertices <= limit && faces <= limit,
        "This primitive would have {vertices} vertices and {faces} faces, over the limit of {limit}"
    );
    Ok(())
}

/// Blender's Cube: a box of `size` with `counts` vertices along each axis
/// (at least 2).
pub fn cube(size: Vec3, counts: [u32; 3]) -> Result<Mesh> {
    let [nx, ny, nz] = counts.map(|c| c.max(2) as u128);
    let inner = (nx - 2) * (ny - 2) * (nz - 2);
    let vertices = nx * ny * nz - inner;
    let faces = 2 * ((nx - 1) * (ny - 1) + (ny - 1) * (nz - 1) + (nx - 1) * (nz - 1));
    budget(vertices, faces)?;
    let n = [nx as u32, ny as u32, nz as u32];
    let mut positions = Vec::with_capacity(vertices as usize);
    let mut index: HashMap<[u32; 3], u32> = HashMap::with_capacity(vertices as usize);
    let mut vertex = |cell: [u32; 3], positions: &mut Vec<Vec3>| -> u32 {
        *index.entry(cell).or_insert_with(|| {
            let p = Vec3::from_array(std::array::from_fn(|k| {
                (cell[k] as f32 / (n[k] - 1) as f32 - 0.5) * size[k]
            }));
            positions.push(p);
            positions.len() as u32 - 1
        })
    };
    let mut out_faces = Vec::with_capacity(faces as usize);
    for axis in 0..3 {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        for side in [0, n[axis] - 1] {
            let outward = if side == 0 { -1.0 } else { 1.0 };
            for i in 0..n[u] - 1 {
                for j in 0..n[v] - 1 {
                    let cell = |a: u32, b: u32| {
                        let mut c = [0; 3];
                        c[axis] = side;
                        c[u] = a;
                        c[v] = b;
                        c
                    };
                    let mut face = vec![
                        vertex(cell(i, j), &mut positions),
                        vertex(cell(i + 1, j), &mut positions),
                        vertex(cell(i + 1, j + 1), &mut positions),
                        vertex(cell(i, j + 1), &mut positions),
                    ];
                    // (u, v, axis) is a right-handed cycle, so this order
                    // faces +axis.
                    if outward < 0.0 {
                        face.reverse();
                    }
                    out_faces.push(face);
                }
            }
        }
    }
    Ok(Mesh::new(positions, out_faces))
}

/// Blender's UV Sphere: `segments` around, `rings` from pole to pole.
pub fn uv_sphere(segments: u32, rings: u32, radius: f32) -> Result<Mesh> {
    let (s, r) = (segments.max(3), rings.max(2));
    budget(s as u128 * (r as u128 - 1) + 2, s as u128 * r as u128)?;
    let mut positions = vec![Vec3::new(0.0, radius, 0.0)];
    for ring in 1..r {
        let phi = PI * ring as f32 / r as f32;
        let (y, around) = (radius * phi.cos(), radius * phi.sin());
        for segment in 0..s {
            let theta = TAU * segment as f32 / s as f32;
            positions.push(Vec3::new(around * theta.cos(), y, around * theta.sin()));
        }
    }
    positions.push(Vec3::new(0.0, -radius, 0.0));
    let bottom = positions.len() as u32 - 1;
    let at = |ring: u32, segment: u32| 1 + (ring - 1) * s + segment % s;
    let mut faces = Vec::with_capacity((s * r) as usize);
    for j in 0..s {
        faces.push(vec![0, at(1, j + 1), at(1, j)]);
    }
    for ring in 1..r - 1 {
        for j in 0..s {
            faces.push(vec![
                at(ring, j),
                at(ring, j + 1),
                at(ring + 1, j + 1),
                at(ring + 1, j),
            ]);
        }
    }
    for j in 0..s {
        faces.push(vec![bottom, at(r - 1, j), at(r - 1, j + 1)]);
    }
    Ok(Mesh::new(positions, faces))
}

/// Blender's Ico Sphere: an icosahedron split `subdivisions - 1` times.
pub fn ico_sphere(radius: f32, subdivisions: u32) -> Result<Mesh> {
    let level = subdivisions.clamp(1, 8);
    let faces_count = 20u128 << (2 * (level - 1));
    budget(faces_count / 2 + 2, faces_count)?;
    let t = (1.0 + 5.0f32.sqrt()) / 2.0;
    let mut positions: Vec<Vec3> = [
        (-1.0, t, 0.0),
        (1.0, t, 0.0),
        (-1.0, -t, 0.0),
        (1.0, -t, 0.0),
        (0.0, -1.0, t),
        (0.0, 1.0, t),
        (0.0, -1.0, -t),
        (0.0, 1.0, -t),
        (t, 0.0, -1.0),
        (t, 0.0, 1.0),
        (-t, 0.0, -1.0),
        (-t, 0.0, 1.0),
    ]
    .iter()
    .map(|&(x, y, z)| Vec3::new(x, y, z).normalize())
    .collect();
    let mut triangles: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    for tri in &mut triangles {
        let [a, b, c] = tri.map(|i| positions[i as usize]);
        if (b - a).cross(c - a).dot(a + b + c) < 0.0 {
            tri.swap(1, 2);
        }
    }
    for _ in 1..level {
        let mut midpoints: HashMap<(u32, u32), u32> = HashMap::new();
        let mut midpoint = |a: u32, b: u32, positions: &mut Vec<Vec3>| -> u32 {
            *midpoints.entry((a.min(b), a.max(b))).or_insert_with(|| {
                let p = (positions[a as usize] + positions[b as usize]).normalize();
                positions.push(p);
                positions.len() as u32 - 1
            })
        };
        let mut next = Vec::with_capacity(triangles.len() * 4);
        for [a, b, c] in triangles {
            let ab = midpoint(a, b, &mut positions);
            let bc = midpoint(b, c, &mut positions);
            let ca = midpoint(c, a, &mut positions);
            next.extend([[a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca]]);
        }
        triangles = next;
    }
    for p in &mut positions {
        *p *= radius;
    }
    Ok(Mesh::new(
        positions,
        triangles.into_iter().map(|t| t.to_vec()).collect(),
    ))
}

/// Blender's Cone (Cylinder when both radii match): `vertices` around,
/// `side_segments` rows along +Y, caps filled with `fill_segments` rings.
/// A zero radius collapses that end to one vertex without a cap.
pub fn cone(
    vertices: u32,
    side_segments: u32,
    fill_segments: u32,
    radius_top: f32,
    radius_bottom: f32,
    depth: f32,
    fill: FillType,
) -> Result<Mesh> {
    let n = vertices.max(3);
    let rows = side_segments.max(1);
    let fills = fill_segments.max(1);
    let (top_point, bottom_point) = (radius_top <= 0.0, radius_bottom <= 0.0);
    let ring_count = rows as u128 + 1;
    budget(
        ring_count * n as u128 + 2 * (fills as u128 + 1) * n as u128 + 2,
        n as u128 * (rows as u128 + 2 * fills as u128),
    )?;
    let half = depth / 2.0;
    if top_point && bottom_point {
        // Blender makes a line; there is nothing to fill.
        let positions = (0..=rows)
            .map(|i| Vec3::new(0.0, half - depth * i as f32 / rows as f32, 0.0))
            .collect();
        return Ok(Mesh::new(positions, Vec::new()));
    }
    let mut positions = Vec::new();
    let circle = |radius: f32, y: f32, positions: &mut Vec<Vec3>| -> Vec<u32> {
        let start = positions.len() as u32;
        for j in 0..n {
            let theta = TAU * j as f32 / n as f32;
            positions.push(Vec3::new(radius * theta.cos(), y, radius * theta.sin()));
        }
        (start..start + n).collect()
    };
    // Side rings, top first; a collapsed end is a single repeated vertex.
    let mut rings: Vec<Vec<u32>> = Vec::with_capacity(rows as usize + 1);
    for i in 0..=rows {
        let t = i as f32 / rows as f32;
        let radius = radius_top + (radius_bottom - radius_top) * t;
        let y = half - depth * t;
        if (i == 0 && top_point) || (i == rows && bottom_point) {
            positions.push(Vec3::new(0.0, y, 0.0));
            rings.push(vec![positions.len() as u32 - 1; n as usize]);
        } else {
            rings.push(circle(radius, y, &mut positions));
        }
    }
    let mut faces = Vec::new();
    let next = |j: u32| ((j + 1) % n) as usize;
    for i in 0..rows as usize {
        let (upper, lower) = (&rings[i], &rings[i + 1]);
        for j in 0..n {
            let mut face = vec![
                upper[j as usize],
                upper[next(j)],
                lower[next(j)],
                lower[j as usize],
            ];
            face.dedup();
            if face.first() == face.last() {
                face.pop();
            }
            faces.push(face);
        }
    }
    for (top, outer, radius, y) in [
        (true, &rings[0], radius_top, half),
        (false, &rings[rows as usize], radius_bottom, -half),
    ] {
        if fill == FillType::None || radius <= 0.0 {
            continue;
        }
        // Concentric rings from the side ring inward.
        let mut current = outer.clone();
        for k in 1..fills {
            let inner = circle(
                radius * (fills - k) as f32 / fills as f32,
                y,
                &mut positions,
            );
            for j in 0..n {
                let (a, b) = (j as usize, next(j));
                faces.push(if top {
                    vec![current[b], current[a], inner[a], inner[b]]
                } else {
                    vec![current[a], current[b], inner[b], inner[a]]
                });
            }
            current = inner;
        }
        match fill {
            FillType::NGon => {
                let mut face = current.clone();
                if top {
                    face.reverse();
                }
                faces.push(face);
            }
            FillType::TriangleFan => {
                positions.push(Vec3::new(0.0, y, 0.0));
                let center = positions.len() as u32 - 1;
                for j in 0..n {
                    let (a, b) = (current[j as usize], current[next(j)]);
                    faces.push(if top {
                        vec![center, b, a]
                    } else {
                        vec![center, a, b]
                    });
                }
            }
            FillType::None => {}
        }
    }
    Ok(Mesh::new(positions, faces))
}

/// Blender's Grid in the XZ plane facing +Y: `count_x` by `count_y`
/// vertices over `size_x` by `size_y`.
pub fn grid(size_x: f32, size_y: f32, count_x: u32, count_y: u32) -> Result<Mesh> {
    let (cx, cy) = (count_x.max(1), count_y.max(1));
    budget(cx as u128 * cy as u128, (cx as u128 - 1) * (cy as u128 - 1))?;
    let coordinate = |i: u32, count: u32, size: f32| {
        if count > 1 {
            (i as f32 / (count - 1) as f32 - 0.5) * size
        } else {
            0.0
        }
    };
    let mut positions = Vec::with_capacity((cx * cy) as usize);
    for i in 0..cx {
        for j in 0..cy {
            positions.push(Vec3::new(
                coordinate(i, cx, size_x),
                0.0,
                coordinate(j, cy, size_y),
            ));
        }
    }
    let at = |i: u32, j: u32| i * cy + j;
    let mut faces = Vec::new();
    for i in 0..cx.saturating_sub(1) {
        for j in 0..cy.saturating_sub(1) {
            faces.push(vec![at(i, j), at(i, j + 1), at(i + 1, j + 1), at(i + 1, j)]);
        }
    }
    Ok(Mesh::new(positions, faces))
}

/// Blender's Mesh Line: `count` vertices (loose; meshes have no edges).
pub fn line(count: u32, start: Vec3, offset: Vec3, end: Vec3, mode: LineMode) -> Result<Mesh> {
    let count = count.max(1);
    budget(count as u128, 0)?;
    let step = match mode {
        LineMode::Offset => offset,
        LineMode::EndPoints if count > 1 => (end - start) / (count - 1) as f32,
        LineMode::EndPoints => Vec3::ZERO,
    };
    Ok(Mesh::new(
        (0..count).map(|i| start + step * i as f32).collect(),
        Vec::new(),
    ))
}
