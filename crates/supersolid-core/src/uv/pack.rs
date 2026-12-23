//! Island packing (Blender: Pack Islands) and Average Islands Scale.
//!
//! Each island is optionally rotated to its minimum-area bounding rectangle
//! (rotating calipers over its convex hull) and laid landscape. The padded
//! rectangles are sorted by height and packed bottom-left on a skyline
//! (shelves for very many islands), trying several strip widths and keeping
//! the most square result, which is then scaled uniformly into the unit
//! square. The padding is found by a short fixed-point iteration so the
//! margin holds after scaling.
use super::{PackOptions, UvWork, check_margin, islands::islands_of, target_faces};
use crate::{Mesh, MeshTopology, mesh::polygon_normal};
use anyhow::{Result, ensure};
use glam::{DVec2, Vec2};
use std::collections::BTreeSet;

/// Islands above this count use shelf packing instead of the skyline.
const SKYLINE_LIMIT: usize = 2_048;

/// Convex hull (counter-clockwise, no collinear points) by monotone chain.
pub(crate) fn convex_hull(points: &[DVec2]) -> Vec<DVec2> {
    let mut sorted: Vec<DVec2> = points.iter().copied().filter(|p| p.is_finite()).collect();
    sorted.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    sorted.dedup();
    if sorted.len() < 3 {
        return sorted;
    }
    let cross = |o: DVec2, a: DVec2, b: DVec2| (a - o).perp_dot(b - o);
    let mut hull: Vec<DVec2> = Vec::with_capacity(sorted.len() + 1);
    for &p in &sorted {
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    let lower = hull.len() + 1;
    for &p in sorted.iter().rev().skip(1) {
        while hull.len() >= lower && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop();
    hull
}

/// Direction (radians) of the minimum-area bounding rectangle of a convex
/// hull, by rotating calipers: rotating points by minus this angle makes the
/// rectangle axis aligned.
pub(crate) fn min_area_rect_angle(hull: &[DVec2]) -> f64 {
    let n = hull.len();
    if n < 2 {
        return 0.0;
    }
    if n == 2 {
        let d = hull[1] - hull[0];
        return d.y.atan2(d.x);
    }
    let direction = |i: usize| (hull[(i + 1) % n] - hull[i]).normalize_or_zero();
    let u0 = direction(0);
    let v0 = u0.perp();
    let argbest = |key: &dyn Fn(DVec2) -> f64| {
        (0..n)
            .max_by(|&a, &b| key(hull[a]).total_cmp(&key(hull[b])))
            .unwrap_or(0)
    };
    let mut right = argbest(&|p| p.dot(u0));
    let mut top = argbest(&|p| p.dot(v0));
    let mut left = argbest(&|p| -p.dot(u0));
    let mut best = (f64::INFINITY, 0.0);
    for i in 0..n {
        let u = direction(i);
        if u == DVec2::ZERO {
            continue;
        }
        let v = u.perp();
        for (pointer, key) in [
            (&mut right, &(|p: DVec2| p.dot(u)) as &dyn Fn(DVec2) -> f64),
            (&mut top, &(|p: DVec2| p.dot(v))),
            (&mut left, &(|p: DVec2| -p.dot(u))),
        ] {
            for _ in 0..n {
                let next = (*pointer + 1) % n;
                if key(hull[next]) > key(hull[*pointer]) {
                    *pointer = next;
                } else {
                    break;
                }
            }
        }
        let width = hull[right].dot(u) - hull[left].dot(u);
        let height = hull[top].dot(v) - hull[i].dot(v);
        let area = width * height;
        if area < best.0 {
            best = (area, u.y.atan2(u.x));
        }
    }
    best.1
}

/// A placed rectangle: lower left corner.
type Placement = DVec2;

/// Bottom-left skyline packing of `sizes` (in the given order) into a strip
/// of `width`. Returns placements and the used width and height.
fn skyline(sizes: &[DVec2], order: &[usize], width: f64) -> (Vec<Placement>, DVec2) {
    let epsilon = width * 1.0e-12;
    // Segments (x, y, w), sorted by x, covering [0, width).
    let mut segments: Vec<(f64, f64, f64)> = vec![(0.0, 0.0, width)];
    let mut placements = vec![DVec2::ZERO; sizes.len()];
    let mut used = DVec2::ZERO;
    for &index in order {
        let size = sizes[index];
        let mut best: Option<(f64, f64, usize)> = None;
        for i in 0..segments.len() {
            let x = segments[i].0;
            if x + size.x > width + epsilon {
                break;
            }
            let mut y = 0.0f64;
            let mut j = i;
            while j < segments.len() && segments[j].0 < x + size.x - epsilon {
                y = y.max(segments[j].1);
                j += 1;
            }
            if best.is_none_or(|(by, bx, _)| y < by - epsilon || (y <= by + epsilon && x < bx)) {
                best = Some((y, x, i));
            }
        }
        let (y, x, first) = best.unwrap_or((used.y, 0.0, 0));
        placements[index] = DVec2::new(x, y);
        used = used.max(DVec2::new(x + size.x, y + size.y));
        // Replace the covered span with the new top.
        let end = x + size.x;
        while first < segments.len() && segments[first].0 < end - epsilon {
            let (sx, sy, sw) = segments[first];
            if sx + sw > end + epsilon {
                segments[first] = (end, sy, sx + sw - end);
                break;
            }
            segments.remove(first);
        }
        segments.insert(first.min(segments.len()), (x, y + size.y, size.x));
        // Merge neighbours of equal height.
        let mut merged: Vec<(f64, f64, f64)> = Vec::with_capacity(segments.len());
        for segment in segments.drain(..) {
            match merged.last_mut() {
                Some(last) if (last.1 - segment.1).abs() <= epsilon => last.2 += segment.2,
                _ => merged.push(segment),
            }
        }
        segments = merged;
    }
    (placements, used)
}

/// Shelf packing: rows left to right, a new row when the strip is full.
fn shelves(sizes: &[DVec2], order: &[usize], width: f64) -> (Vec<Placement>, DVec2) {
    let mut placements = vec![DVec2::ZERO; sizes.len()];
    let (mut x, mut y, mut row) = (0.0f64, 0.0f64, 0.0f64);
    let mut used = DVec2::ZERO;
    for &index in order {
        let size = sizes[index];
        if x > 0.0 && x + size.x > width {
            y += row;
            x = 0.0;
            row = 0.0;
        }
        placements[index] = DVec2::new(x, y);
        x += size.x;
        row = row.max(size.y);
        used = used.max(DVec2::new(x, y + row));
    }
    (placements, used)
}

/// Pack rectangles into a strip of `fixed_width`, or (without one) as
/// squarely as possible in a texture `aspect` times wider than tall.
/// Returns placements and the texture height that holds them.
fn pack_square(sizes: &[DVec2], fixed_width: Option<f64>, aspect: f64) -> (Vec<Placement>, f64) {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by(|&a, &b| {
        sizes[b]
            .y
            .total_cmp(&sizes[a].y)
            .then(sizes[b].x.total_cmp(&sizes[a].x))
            .then(a.cmp(&b))
    });
    let widest = sizes.iter().fold(0.0f64, |m, s| m.max(s.x));
    let area: f64 = sizes.iter().map(|s| s.x * s.y).sum();
    let pack = |width: f64| {
        if sizes.len() > SKYLINE_LIMIT {
            shelves(sizes, &order, width)
        } else {
            skyline(sizes, &order, width)
        }
    };
    if let Some(width) = fixed_width {
        let (placements, used) = pack(width.max(widest));
        return (placements, used.max_element());
    }
    let candidates: Vec<f64> = if sizes.len() > SKYLINE_LIMIT {
        vec![1.0, 1.1, 1.25]
    } else {
        vec![0.85, 0.95, 1.0, 1.05, 1.15, 1.3, 1.5, 2.0]
    };
    let mut best: Option<(Vec<Placement>, f64)> = None;
    for width in candidates
        .into_iter()
        .map(|f| ((area * aspect).sqrt() * f).max(widest))
        .chain([widest])
    {
        let (placements, used) = pack(width);
        let side = (used.x / aspect).max(used.y);
        if best.as_ref().is_none_or(|(_, b)| side < *b) {
            best = Some((placements, side));
        }
    }
    best.unwrap_or_default()
}

/// Rotation (radians) that turns an island's points to their minimum-area
/// bounding rectangle lying landscape (or 0 without `rotate`), with the
/// rotated bounds.
fn island_frame(points: &[DVec2], rotate: bool) -> (f64, DVec2, DVec2) {
    let mut angle = 0.0;
    if rotate {
        angle = -min_area_rect_angle(&convex_hull(points));
    }
    let bounds = |angle: f64| {
        let rotation = DVec2::from_angle(angle);
        points.iter().fold(
            (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)),
            |(low, high), &p| {
                let q = rotation.rotate(p);
                (low.min(q), high.max(q))
            },
        )
    };
    let (mut low, mut high) = bounds(angle);
    if rotate && high.y - low.y > high.x - low.x {
        angle -= std::f64::consts::FRAC_PI_2;
        (low, high) = bounds(angle);
    }
    if !low.is_finite() || !high.is_finite() {
        (low, high) = (DVec2::ZERO, DVec2::ZERO);
    }
    (angle, low, high)
}

fn island_points(uvs: &[Vec<Vec2>], island: &[usize]) -> Vec<DVec2> {
    island
        .iter()
        .flat_map(|&face| uvs[face].iter().map(|uv| uv.as_dvec2()))
        .collect()
}

/// Rotate each island to its minimum-area bounding rectangle (landscape)
/// with its lower left corner at the origin. Returns the largest width and
/// the largest height.
pub(crate) fn align_islands(uvs: &mut [Vec<Vec2>], islands: &[Vec<usize>]) -> DVec2 {
    let mut largest = DVec2::ZERO;
    for island in islands {
        let (angle, low, high) = island_frame(&island_points(uvs, island), true);
        largest = largest.max(high - low);
        let rotation = DVec2::from_angle(angle);
        for &face in island {
            for uv in &mut uvs[face] {
                *uv = (rotation.rotate(uv.as_dvec2()) - low).as_vec2();
            }
        }
    }
    largest
}

/// Pack `islands` (lists of faces whose corners in `uvs` move together).
/// `aspect` is the texture's width over height: islands keep their shape in
/// texels and U is divided by it at the end (1 for square textures).
pub(crate) fn pack_islands(
    uvs: &mut [Vec<Vec2>],
    islands: &[Vec<usize>],
    options: &PackOptions,
    aspect: f64,
) -> Result<()> {
    check_margin(options.margin)?;
    ensure!(
        aspect.is_finite() && aspect > 0.0,
        "Aspect ratio must be positive"
    );
    if islands.is_empty() {
        return Ok(());
    }
    // Rotation and rotated bounds per island.
    let mut frames = Vec::with_capacity(islands.len());
    let mut sizes = Vec::with_capacity(islands.len());
    let mut largest = 0.0f64;
    for island in islands {
        let (angle, low, high) = island_frame(&island_points(uvs, island), options.rotate);
        largest = largest.max((high - low).max_element());
        frames.push((angle, low));
        sizes.push(high - low);
    }
    let floor = (largest * 1.0e-9).max(1.0e-12);
    for size in &mut sizes {
        *size = size.max(DVec2::splat(floor));
    }
    let margin = f64::from(options.margin);
    // The margin must also hold along U, which is divided by the aspect.
    let stretch = aspect.max(1.0);
    let (placements, padding, scale) = if options.scale {
        let mut padding = 0.0;
        let mut solved = None;
        for _ in 0..40 {
            let padded: Vec<DVec2> = sizes.iter().map(|s| *s + padding).collect();
            let (placements, side) = pack_square(&padded, None, aspect);
            if padding >= margin * side * stretch * (1.0 - 1.0e-9) {
                solved = Some((placements, padding, 1.0 / side.max(1.0e-30)));
                break;
            }
            padding = margin * side * stretch * 1.0001;
        }
        solved.ok_or_else(|| {
            anyhow::anyhow!("Island margin is too large to pack this many islands")
        })?
    } else {
        let padding = margin * stretch;
        let padded: Vec<DVec2> = sizes.iter().map(|s| *s + padding).collect();
        let (placements, _) = pack_square(&padded, Some(aspect), aspect);
        (placements, padding, 1.0)
    };
    let squeeze = DVec2::new(scale / aspect, scale);
    for (index, island) in islands.iter().enumerate() {
        let (angle, low) = frames[index];
        let rotation = DVec2::from_angle(angle);
        let offset = placements[index] + DVec2::splat(padding * 0.5) - low;
        for &face in island {
            for uv in &mut uvs[face] {
                let q = (rotation.rotate(uv.as_dvec2()) + offset) * squeeze;
                *uv = q.as_vec2();
            }
        }
    }
    Ok(())
}

/// 3D area of a face.
fn face_area(mesh: &Mesh, face: usize) -> f64 {
    f64::from(polygon_normal(&mesh.positions, &mesh.faces[face]).length()) * 0.5
}

/// Unsigned area of a face's UV polygon.
fn uv_area(uvs: &[Vec2]) -> f64 {
    let n = uvs.len();
    ((0..n)
        .map(|i| uvs[i].as_dvec2().perp_dot(uvs[(i + 1) % n].as_dvec2()))
        .sum::<f64>()
        * 0.5)
        .abs()
}

impl Mesh {
    /// Pack the UV islands of `faces` (empty means every face) in the active
    /// UV map into the unit square: each island is optionally rotated to its
    /// minimum-area bounding rectangle, islands are sorted by height and
    /// packed bottom-left on a skyline, then scaled by one common factor
    /// (relative texel density is kept) with at least `margin` between
    /// island bounding boxes and half of it to the border. Islands are
    /// computed from the target faces only, so corners shared with other
    /// faces are separated from them.
    ///
    /// Blender: UV > Pack Islands (shape method: bounding box). Packing is
    /// bounding-box based, so concave islands do not nest.
    pub fn pack_uv_islands(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &PackOptions,
    ) -> Result<()> {
        check_margin(options.margin)?;
        self.validate()?;
        let targets = target_faces(self, faces)?;
        let mut mask = vec![false; self.faces.len()];
        for &face in &targets {
            mask[face] = true;
        }
        let mut work = UvWork::new(self);
        let topology = MeshTopology::new(self);
        let islands = islands_of(&topology, &mask, &work.uvs);
        pack_islands(&mut work.uvs, &islands, options, 1.0)?;
        work.commit(self)
    }

    /// Scale each UV island of `faces` (empty means every face) about its
    /// bounding box center so all islands get the same UV area per unit of 3D
    /// area (the average over the islands), giving a uniform texel density.
    /// Islands with no UV or 3D area are left alone.
    ///
    /// Blender: UV > Average Islands Scale.
    pub fn average_island_scale(&mut self, faces: &BTreeSet<usize>) -> Result<()> {
        self.validate()?;
        let targets = target_faces(self, faces)?;
        let mut mask = vec![false; self.faces.len()];
        for &face in &targets {
            mask[face] = true;
        }
        let mut work = UvWork::new(self);
        let topology = MeshTopology::new(self);
        let islands = islands_of(&topology, &mask, &work.uvs);
        let areas: Vec<(f64, f64)> = islands
            .iter()
            .map(|island| {
                island.iter().fold((0.0, 0.0), |(a3, auv), &face| {
                    (a3 + face_area(self, face), auv + uv_area(&work.uvs[face]))
                })
            })
            .collect();
        let total_3d: f64 = areas.iter().map(|a| a.0).sum();
        let total_uv: f64 = areas.iter().map(|a| a.1).sum();
        ensure!(
            total_3d.is_finite() && total_uv.is_finite(),
            "Invalid UV area"
        );
        if total_3d <= 0.0 || total_uv <= 0.0 {
            return work.commit(self);
        }
        let density = total_uv / total_3d;
        for (island, &(area_3d, area_uv)) in islands.iter().zip(&areas) {
            if area_3d <= 0.0 || area_uv <= 1.0e-30 {
                continue;
            }
            let scale = (density * area_3d / area_uv).sqrt();
            let (low, high) = island.iter().flat_map(|&f| work.uvs[f].iter()).fold(
                (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)),
                |(low, high), uv| (low.min(uv.as_dvec2()), high.max(uv.as_dvec2())),
            );
            let center = (low + high) * 0.5;
            for &face in island {
                for uv in &mut work.uvs[face] {
                    *uv = ((uv.as_dvec2() - center) * scale + center).as_vec2();
                }
            }
        }
        work.commit(self)
    }
}
