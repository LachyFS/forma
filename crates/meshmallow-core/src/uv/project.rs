//! Smart UV Project and the cube, cylinder and sphere projections.
use super::{
    ChartReport, ChartSolver, CubeProjectOptions, PackOptions, ProjectionAxis, SmartProjectOptions,
    UnionFind, UnwrapReport, UvWork, WrapProjectOptions, chart::CornerTriangulator, check_aspect,
    check_margin, collect_groups, edge_seams, glue_partners, metrics::measure, pack::pack_islands,
    target_faces,
};
use crate::{Mesh, MeshTopology, mesh::polygon_normal};
use anyhow::{Result, ensure};
use glam::{DVec2, DVec3, Vec2};
use std::{collections::BTreeSet, f64::consts::TAU};

/// Most projection directions Smart UV Project creates; faces left over
/// after this use the closest existing direction.
const MAX_DIRECTIONS: usize = 4_096;

/// Tangent and bitangent of a projection plane with normal `normal`, so
/// `(tangent, bitangent, normal)` is right handed: a face whose normal is
/// close to `normal` projects counter-clockwise (unmirrored). "Up" is +Y,
/// or -Z for directions along Y.
fn projection_frame(normal: DVec3) -> (DVec3, DVec3) {
    let up = if normal.y.abs() > 0.9 {
        -DVec3::Z * normal.y.signum()
    } else {
        DVec3::Y
    };
    let bitangent = (up - normal * up.dot(normal)).normalize_or_zero();
    (bitangent.cross(normal), bitangent)
}

fn face_normal(mesh: &Mesh, face: usize) -> DVec3 {
    polygon_normal(&mesh.positions, &mesh.faces[face]).as_dvec3()
}

/// Bounding box center of the target faces' vertices.
fn target_center(mesh: &Mesh, targets: &[usize]) -> DVec3 {
    let (low, high) = targets
        .iter()
        .flat_map(|&face| mesh.faces[face].iter())
        .map(|&v| mesh.positions[v as usize].as_dvec3())
        .fold(
            (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(low, high), p| (low.min(p), high.max(p)),
        );
    if low.is_finite() && high.is_finite() {
        (low + high) * 0.5
    } else {
        DVec3::ZERO
    }
}

/// Aspect correction, then stretching or clipping to the unit square, of
/// the target faces of a projection.
fn finish_projection(
    uvs: &mut [Vec<Vec2>],
    targets: &[usize],
    correct_aspect: bool,
    aspect_ratio: f32,
    clip_to_bounds: bool,
    scale_to_bounds: bool,
) {
    if correct_aspect && aspect_ratio != 1.0 {
        for &face in targets {
            for uv in &mut uvs[face] {
                if aspect_ratio > 1.0 {
                    uv.x = (uv.x - 0.5) / aspect_ratio + 0.5;
                } else {
                    uv.y = (uv.y - 0.5) * aspect_ratio + 0.5;
                }
            }
        }
    }
    if scale_to_bounds {
        stretch_to_unit(uvs, targets);
    } else if clip_to_bounds {
        for &face in targets {
            for uv in &mut uvs[face] {
                *uv = uv.clamp(Vec2::ZERO, Vec2::ONE);
            }
        }
    }
}

/// Stretch the target faces' UVs so their bounding box is the unit square
/// (axes with no extent are centered instead).
fn stretch_to_unit(uvs: &mut [Vec<Vec2>], targets: &[usize]) {
    let (low, high) = targets.iter().flat_map(|&f| uvs[f].iter()).fold(
        (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)),
        |(low, high), uv| (low.min(uv.as_dvec2()), high.max(uv.as_dvec2())),
    );
    if !low.is_finite() || !high.is_finite() {
        return;
    }
    let size = high - low;
    for &face in targets {
        for uv in &mut uvs[face] {
            let p = uv.as_dvec2() - low;
            let x = if size.x > 1.0e-30 { p.x / size.x } else { 0.5 };
            let y = if size.y > 1.0e-30 { p.y / size.y } else { 0.5 };
            *uv = DVec2::new(x, y).as_vec2();
        }
    }
}

/// Smart UV Project's projection directions: starting from the largest
/// face, gather the faces within half the angle limit, average their normals
/// (weighted by `area_weight`), then seed the next direction from the face
/// farthest from every direction so far, until every face is within the
/// angle limit of a direction.
fn projection_directions(
    normals: &[DVec3],
    areas: &[f64],
    order: &[usize],
    angle_limit: f64,
    area_weight: f64,
) -> Vec<DVec3> {
    let n = order.len();
    if n == 0 {
        return Vec::new();
    }
    let (cos_limit, cos_half) = (angle_limit.cos(), (angle_limit * 0.5).cos());
    let mut tagged = vec![false; n];
    let mut closest = vec![-1.0f64; n];
    let mut directions = Vec::new();
    let mut project = normals[order[0]];
    let mut group: Vec<usize> = Vec::new();
    loop {
        for i in 0..n {
            if !tagged[i] && normals[order[i]].dot(project) > cos_half {
                tagged[i] = true;
                group.push(i);
            }
        }
        let average: DVec3 = group
            .iter()
            .map(|&i| {
                let area = areas[order[i]];
                let weight = if area_weight <= 0.0 {
                    1.0
                } else if area_weight >= 1.0 {
                    area
                } else {
                    area * area_weight + (1.0 - area_weight)
                };
                normals[order[i]] * weight
            })
            .sum();
        if let Some(direction) = average.try_normalize() {
            directions.push(direction);
            for i in 0..n {
                if !tagged[i] {
                    closest[i] = closest[i].max(normals[order[i]].dot(direction));
                }
            }
        }
        if directions.len() >= MAX_DIRECTIONS {
            break;
        }
        let mut seed = None;
        let mut best = 1.0;
        for i in 0..n {
            if !tagged[i] && closest[i] < best {
                best = closest[i];
                seed = Some(i);
            }
        }
        match seed {
            Some(i) if best < cos_limit => {
                project = normals[order[i]];
                tagged[i] = true;
                group.clear();
                group.push(i);
            }
            _ => break,
        }
    }
    if directions.is_empty() {
        directions.push(normals[order[0]]);
    }
    directions
}

/// Quality report of islands whose UVs are stored per corner.
fn island_reports(
    mesh: &Mesh,
    uvs: &[Vec<Vec2>],
    islands: &[Vec<usize>],
    solver: ChartSolver,
) -> Vec<ChartReport> {
    let mut clipper = CornerTriangulator::default();
    islands
        .iter()
        .map(|island| {
            let mut samples = Vec::new();
            for &face in island {
                let vertices = &mesh.faces[face];
                for triangle in clipper.triangulate(mesh, face) {
                    let corners = triangle.map(|k| k as usize);
                    samples.push((
                        corners.map(|k| mesh.positions[vertices[k] as usize].as_dvec3()),
                        corners.map(|k| uvs[face][k].as_dvec2()),
                    ));
                }
            }
            let quality = measure(&samples);
            ChartReport {
                faces: island.clone(),
                solver,
                triangles: samples.len(),
                flipped: quality.flipped,
                holes_filled: 0,
                cut_edges: 0,
                iterations: 0,
                angle_distortion_mean: quality.angle_mean as f32,
                angle_distortion_max: quality.angle_max as f32,
                area_distortion_mean: quality.area_mean as f32,
                area_distortion_max: quality.area_max as f32,
            }
        })
        .collect()
}

/// The polar frame of a cylinder or sphere projection: `(axis, first,
/// second)` coordinate indices with `first x second = -axis`, so the angle
/// runs clockwise seen from +axis and U (which decreases with the angle)
/// reads unmirrored from outside.
fn polar_frame(axis: ProjectionAxis) -> (usize, usize, usize) {
    let k = match axis {
        ProjectionAxis::X => 0,
        ProjectionAxis::Y => 1,
        ProjectionAxis::Z => 2,
    };
    (k, (k + 2) % 3, (k + 1) % 3)
}

impl WrapProjectOptions {
    fn check(&self, radius_used: bool) -> Result<()> {
        check_aspect(self.correct_aspect, self.aspect_ratio)?;
        ensure!(
            !radius_used || (self.radius.is_finite() && self.radius > 1.0e-6),
            "Projection radius must be positive"
        );
        Ok(())
    }
}

impl Mesh {
    /// Smart UV Project `faces` (empty means every face) into the active UV
    /// map. Projection directions come from clustering face normals within
    /// `angle_limit` (greedy, starting at the largest face and weighted by
    /// `area_weight`, as in Blender); every face is planar-projected along
    /// the direction closest to its normal. Faces sharing a direction and an
    /// edge form one island (islands also split at seams, unlike Blender),
    /// and the islands are packed into the unit square with `island_margin`,
    /// keeping 3D scale (uniform texel density). Faces within the angle limit
    /// of their direction cannot flip. Only the target faces change; fails
    /// without changing the mesh on invalid input.
    ///
    /// Blender: UV > Smart UV Project.
    pub fn smart_uv_project(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &SmartProjectOptions,
    ) -> Result<UnwrapReport> {
        let limit = f64::from(options.angle_limit);
        ensure!(
            limit.is_finite() && (1f64.to_radians()..=89f64.to_radians() + 1.0e-6).contains(&limit),
            "Angle limit must be between 1 and 89 degrees"
        );
        check_margin(options.island_margin)?;
        ensure!(
            options.area_weight.is_finite() && (0.0..=1.0).contains(&options.area_weight),
            "Area weight must be between 0 and 1"
        );
        check_aspect(options.correct_aspect, options.aspect_ratio)?;
        self.validate()?;
        let targets = target_faces(self, faces)?;
        let mut mask = vec![false; self.faces.len()];
        let mut normals = vec![DVec3::ZERO; self.faces.len()];
        let mut areas = vec![0.0; self.faces.len()];
        for &face in &targets {
            mask[face] = true;
            let normal = face_normal(self, face);
            areas[face] = normal.length() * 0.5;
            normals[face] = normal.normalize_or_zero();
        }
        let mut order = targets.clone();
        order.sort_by(|&a, &b| areas[b].total_cmp(&areas[a]).then(a.cmp(&b)));
        let directions = projection_directions(
            &normals,
            &areas,
            &order,
            limit,
            f64::from(options.area_weight),
        );
        let mut group = vec![0u32; self.faces.len()];
        for &face in &targets {
            let mut best = (f64::NEG_INFINITY, 0);
            for (index, direction) in directions.iter().enumerate() {
                let d = normals[face].dot(*direction);
                if d > best.0 {
                    best = (d, index);
                }
            }
            group[face] = best.1 as u32;
        }
        let topology = MeshTopology::new(self);
        let seams = edge_seams(self, &topology);
        let partners = glue_partners(&topology, &mask, &seams);
        let mut sets = UnionFind::new(self.faces.len());
        for &[a, b] in &partners {
            if a == u32::MAX {
                continue;
            }
            let (fa, fb) = (
                topology.corner_face(a as usize),
                topology.corner_face(b as usize),
            );
            if group[fa] == group[fb] {
                sets.union(fa, fb);
            }
        }
        let islands = collect_groups(&mut sets, &mask);
        let mut work = UvWork::new(self);
        for island in &islands {
            let (tangent, bitangent) = projection_frame(directions[group[island[0]] as usize]);
            let projected: Vec<Vec<DVec2>> = island
                .iter()
                .map(|&face| {
                    self.faces[face]
                        .iter()
                        .map(|&v| {
                            let p = self.positions[v as usize].as_dvec3();
                            DVec2::new(p.dot(tangent), p.dot(bitangent))
                        })
                        .collect()
                })
                .collect();
            let low = projected
                .iter()
                .flatten()
                .fold(DVec2::splat(f64::INFINITY), |low, &p| low.min(p));
            for (&face, uvs) in island.iter().zip(projected) {
                work.uvs[face] = uvs.into_iter().map(|p| (p - low).as_vec2()).collect();
            }
        }
        if options.correct_aspect && options.aspect_ratio != 1.0 {
            for &face in &targets {
                for uv in &mut work.uvs[face] {
                    uv.x /= options.aspect_ratio;
                }
            }
        }
        pack_islands(
            &mut work.uvs,
            &islands,
            &PackOptions {
                margin: options.island_margin,
                rotate: true,
                scale: true,
            },
        )?;
        if options.scale_to_bounds {
            stretch_to_unit(&mut work.uvs, &targets);
        }
        let report = UnwrapReport {
            charts: island_reports(self, &work.uvs, &islands, ChartSolver::Projection),
        };
        work.commit(self)?;
        Ok(report)
    }

    /// Cube-project `faces` (empty means every face) into the active UV map:
    /// each face is projected onto the cube side its normal points at most
    /// (about the target faces' bounding box center), so a face `cube_size`
    /// wide fills the unit square. Sides are oriented so faces read
    /// unmirrored from outside, and each face is shifted by whole UV tiles so
    /// its center lies in the unit square. Only the target faces change.
    ///
    /// Blender: UV > Cube Projection.
    pub fn cube_project(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &CubeProjectOptions,
    ) -> Result<()> {
        ensure!(
            options.cube_size.is_finite() && options.cube_size > 1.0e-6,
            "Cube size must be positive"
        );
        check_aspect(options.correct_aspect, options.aspect_ratio)?;
        self.validate()?;
        let targets = target_faces(self, faces)?;
        let center = target_center(self, &targets);
        let size = f64::from(options.cube_size);
        let mut work = UvWork::new(self);
        for &face in &targets {
            let normal = face_normal(self, face);
            let magnitude = normal.abs();
            let (tangent, bitangent) = if magnitude.x >= magnitude.y && magnitude.x >= magnitude.z {
                if normal.x >= 0.0 {
                    (-DVec3::Z, DVec3::Y)
                } else {
                    (DVec3::Z, DVec3::Y)
                }
            } else if magnitude.y >= magnitude.z {
                if normal.y >= 0.0 {
                    (DVec3::X, -DVec3::Z)
                } else {
                    (DVec3::X, DVec3::Z)
                }
            } else if normal.z >= 0.0 {
                (DVec3::X, DVec3::Y)
            } else {
                (-DVec3::X, DVec3::Y)
            };
            let uvs: Vec<DVec2> = self.faces[face]
                .iter()
                .map(|&v| {
                    let p = self.positions[v as usize].as_dvec3() - center;
                    DVec2::splat(0.5) + DVec2::new(p.dot(tangent), p.dot(bitangent)) / size
                })
                .collect();
            let mean = uvs.iter().sum::<DVec2>() / uvs.len() as f64;
            let tile = mean.floor();
            work.uvs[face] = uvs.into_iter().map(|uv| (uv - tile).as_vec2()).collect();
        }
        finish_projection(
            &mut work.uvs,
            &targets,
            options.correct_aspect,
            options.aspect_ratio,
            options.clip_to_bounds,
            options.scale_to_bounds,
        );
        work.commit(self)
    }

    /// Cylinder-project `faces` (empty means every face) into the active UV
    /// map: U runs around `axis` (through the target faces' bounding box
    /// center) and V along it, spanning `-radius..radius`. Faces that cross
    /// the U = 0/1 line are kept whole (their corners continue past 1), and
    /// corners on the axis take the mean U of their face. Only the target
    /// faces change.
    ///
    /// Blender: UV > Cylinder Projection (aligned to object).
    pub fn cylinder_project(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &WrapProjectOptions,
    ) -> Result<()> {
        options.check(true)?;
        let radius = f64::from(options.radius);
        self.wrap_project(faces, options, |height, _, _| (height / radius + 1.0) * 0.5)
    }

    /// Sphere-project `faces` (empty means every face) into the active UV
    /// map: U is the longitude around `axis` (through the target faces'
    /// bounding box center) and V the latitude, 0 at the bottom pole and 1 at
    /// the top. Faces that cross the U = 0/1 line are kept whole, and corners
    /// at a pole take the mean U of their face. Only the target faces change.
    ///
    /// Blender: UV > Sphere Projection (aligned to object).
    pub fn sphere_project(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &WrapProjectOptions,
    ) -> Result<()> {
        options.check(false)?;
        self.wrap_project(faces, options, |height, _, length| {
            if length > 0.0 {
                1.0 - (height / length).clamp(-1.0, 1.0).acos() / std::f64::consts::PI
            } else {
                0.5
            }
        })
    }

    /// Shared cylinder/sphere projection; `v_of(height, horizontal, length)`
    /// gives V from a point's coordinates relative to the center.
    fn wrap_project(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &WrapProjectOptions,
        v_of: impl Fn(f64, f64, f64) -> f64,
    ) -> Result<()> {
        self.validate()?;
        let targets = target_faces(self, faces)?;
        let center = target_center(self, &targets);
        let (axis, first, second) = polar_frame(options.axis);
        let extent = targets
            .iter()
            .flat_map(|&f| self.faces[f].iter())
            .map(|&v| (self.positions[v as usize].as_dvec3() - center).length())
            .fold(0.0f64, f64::max);
        let pole_limit = extent * 1.0e-7;
        let mut work = UvWork::new(self);
        let mut corners: Vec<(Option<f64>, f64)> = Vec::new();
        for &face in &targets {
            corners.clear();
            for &v in &self.faces[face] {
                let p = (self.positions[v as usize].as_dvec3() - center).to_array();
                let horizontal = p[first].hypot(p[second]);
                let length = DVec3::from_array(p).length();
                let u = (horizontal > pole_limit).then(|| {
                    let angle = p[second].atan2(p[first]).rem_euclid(TAU);
                    (1.0 - angle / TAU).rem_euclid(1.0)
                });
                corners.push((u, v_of(p[axis], horizontal, length)));
            }
            // Keep the face whole across the U seam: unwrap each U to within
            // half a turn of the first regular corner.
            let reference = corners.iter().find_map(|c| c.0);
            let mut regular_sum = 0.0;
            let mut regular_count = 0;
            for corner in &mut corners {
                if let (Some(u), Some(reference)) = (corner.0.as_mut(), reference) {
                    if *u - reference > 0.5 {
                        *u -= 1.0;
                    } else if reference - *u > 0.5 {
                        *u += 1.0;
                    }
                    regular_sum += *u;
                    regular_count += 1;
                }
            }
            // Keep the face's mean U in [0, 1) by whole turns.
            let shift = if regular_count > 0 {
                (regular_sum / regular_count as f64).floor()
            } else {
                0.0
            };
            let pole_u = if regular_count > 0 {
                regular_sum / regular_count as f64 - shift
            } else {
                0.5
            };
            work.uvs[face] = corners
                .iter()
                .map(|&(u, v)| {
                    let u = u.map_or(pole_u, |u| u - shift);
                    DVec2::new(u, v).as_vec2()
                })
                .collect();
        }
        finish_projection(
            &mut work.uvs,
            &targets,
            options.correct_aspect,
            options.aspect_ratio,
            options.clip_to_bounds,
            options.scale_to_bounds,
        );
        work.commit(self)
    }
}
