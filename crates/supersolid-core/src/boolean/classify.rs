//! Patches of the split surfaces and their position relative to the other
//! operand.
//!
//! Pieces of one operand that share an edge which is not part of a cut
//! curve form a patch; a patch lies entirely inside, outside or on the
//! surface of the other operand. One representative point per patch (the
//! incentre of its roundest piece) decides for the whole patch:
//!
//! - if it lies on a coplanar triangle of the other operand, the patch is
//!   shared surface, with the same or the opposite orientation;
//! - otherwise a ray from it counts signed crossings of the other operand
//!   (the winding number), using exact `orient3d` tests and a new direction
//!   whenever a ray grazes an edge, a vertex or a plane;
//! - against an open surface such a ray says nothing: whether it leaves
//!   through the opening depends on its direction. The generalized winding
//!   number (the summed solid angle of the other operand's triangles, over
//!   4 pi) decides instead. It is found from one ray and the open boundary
//!   alone: closing the surface with triangles from the boundary to a point
//!   makes the ray count exact again, and their solid angle is taken off.
//! - with the hole tolerant option, every triangle's solid angle is summed,
//!   which also degrades gracefully where a surface is not manifold.
use super::bvh::Bvh;
use super::intersect::{Arrangement, dominant_axis, pack, project, unpack};
use super::predicates::{orient2d, orient3d};
use crate::topology::FxHashMap;
use anyhow::{Result, bail};
use glam::DVec3;
use std::collections::HashSet;
use std::hash::BuildHasherDefault;

pub(crate) type FxHashSet<T> = HashSet<T, BuildHasherDefault<crate::topology::FxHasher>>;

/// Ray directions tried per representative point.
const RAY_ATTEMPTS: usize = 24;
/// Representative pieces tried per patch.
const CANDIDATES: usize = 4;

/// One triangle of the split arrangement.
pub(crate) struct Piece {
    /// Source triangle in the arrangement.
    pub tri: u32,
    /// Point ids, wound like the source triangle.
    pub v: [u32; 3],
}

/// Where a patch lies relative to the other operand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Status {
    Outside,
    Inside,
    /// On the other surface, facing the same way.
    Same,
    /// On the other surface, facing the opposite way.
    Opposite,
}

/// Group pieces into patches. Returns the patch of every piece and the
/// number of patches.
pub(crate) fn patches(
    arrangement: &Arrangement,
    pieces: &[Piece],
    cut: &FxHashSet<u64>,
) -> (Vec<u32>, usize) {
    let mut parent: Vec<u32> = (0..pieces.len() as u32).collect();
    let mut first: [FxHashMap<u64, u32>; 2] = [FxHashMap::default(), FxHashMap::default()];
    for (index, piece) in pieces.iter().enumerate() {
        let mesh = usize::from(arrangement.tris[piece.tri as usize].mesh);
        for k in 0..3 {
            let key = pack(piece.v[k], piece.v[(k + 1) % 3]);
            if cut.contains(&key) {
                continue;
            }
            match first[mesh].get(&key) {
                Some(&other) => union(&mut parent, index as u32, other),
                None => {
                    first[mesh].insert(key, index as u32);
                }
            }
        }
    }
    let mut ids = vec![u32::MAX; pieces.len()];
    let mut patch = Vec::with_capacity(pieces.len());
    let mut count = 0;
    for index in 0..pieces.len() as u32 {
        let root = find(&mut parent, index) as usize;
        if ids[root] == u32::MAX {
            ids[root] = count;
            count += 1;
        }
        patch.push(ids[root]);
    }
    (patch, count as usize)
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let up = parent[parent[x as usize] as usize];
        parent[x as usize] = up;
        x = up;
    }
    x
}

fn union(parent: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        parent[ra.max(rb) as usize] = ra.min(rb);
    }
}

/// Decides the status of patches against the other operand.
pub(crate) struct Classifier<'a> {
    arrangement: &'a Arrangement,
    trees: [Bvh; 2],
    centre: DVec3,
    radius: f64,
    hole_tolerant: bool,
    /// Per operand, the directed edges no opposite edge cancels: its open
    /// boundary. None for a closed surface.
    boundary: [Vec<[u32; 2]>; 2],
}

/// The directed edges of the triangles `range` that are left when opposite
/// uses of an edge cancel, repeated as often as they are left.
fn open_boundary(arrangement: &Arrangement, range: std::ops::Range<usize>) -> Vec<[u32; 2]> {
    let mut balance: FxHashMap<u64, i32> = FxHashMap::default();
    for tri in &arrangement.tris[range] {
        for k in 0..3 {
            let (a, b) = (tri.v[k], tri.v[(k + 1) % 3]);
            *balance.entry(pack(a, b)).or_default() += if a < b { 1 } else { -1 };
        }
    }
    let mut edges: Vec<[u32; 2]> = balance
        .into_iter()
        .flat_map(|(key, count)| {
            let (a, b) = unpack(key);
            let edge = if count > 0 { [a, b] } else { [b, a] };
            std::iter::repeat_n(edge, count.unsigned_abs() as usize)
        })
        .collect();
    edges.sort_unstable();
    edges
}

impl<'a> Classifier<'a> {
    pub(crate) fn new(
        arrangement: &'a Arrangement,
        boxes: &[(DVec3, DVec3)],
        hole_tolerant: bool,
        patches: [usize; 2],
    ) -> Self {
        let split = arrangement.split as u32;
        let count = arrangement.tris.len() as u32;
        let trees = [
            Bvh::new(boxes, (0..split).collect()),
            Bvh::new(boxes, (split..count).collect()),
        ];
        let (min, max) = boxes.iter().fold(
            (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(lo, hi), &(a, b)| (lo.min(a), hi.max(b)),
        );
        let mut this = Self {
            arrangement,
            trees,
            centre: (min + max) * 0.5,
            radius: (max - min).length().max(f64::MIN_POSITIVE),
            hole_tolerant,
            boundary: [
                open_boundary(arrangement, 0..arrangement.split),
                open_boundary(arrangement, arrangement.split..arrangement.tris.len()),
            ],
        };
        for (operand, others) in [(0, patches[1]), (1, patches[0])] {
            // Loose triangles by the thousand on both sides: a plain ray per
            // patch may be wrong, but it finishes.
            if this.boundary[operand].len().saturating_mul(others) > super::MAX_WINDING_WORK {
                this.boundary[operand].clear();
            }
        }
        this
    }

    /// The status of the patch made of `members` (piece indices).
    pub(crate) fn classify(&self, pieces: &[Piece], members: &[u32]) -> Result<Status> {
        let mut ranked: Vec<(f64, u32)> = members
            .iter()
            .map(|&p| (self.inradius(&pieces[p as usize]), p))
            .collect();
        ranked.sort_by(|x, y| y.0.total_cmp(&x.0));
        for &(_, index) in ranked.iter().take(CANDIDATES) {
            let piece = &pieces[index as usize];
            let point = self.incentre(piece);
            if !point.is_finite() {
                continue;
            }
            if let Some(status) = self.coplanar(piece.tri as usize, point) {
                return Ok(status);
            }
            let other = 1 - usize::from(self.arrangement.tris[piece.tri as usize].mesh);
            if self.hole_tolerant {
                let winding = self.generalized_winding(point, other);
                return Ok(if winding > 0.5 {
                    Status::Inside
                } else {
                    Status::Outside
                });
            }
            if !self.boundary[other].is_empty() {
                for attempt in 0..RAY_ATTEMPTS {
                    if let Some(winding) = self.open_winding(point, attempt, other) {
                        return Ok(if winding > 0.5 {
                            Status::Inside
                        } else {
                            Status::Outside
                        });
                    }
                }
                continue;
            }
            for attempt in 0..RAY_ATTEMPTS {
                if let Some(winding) = self.ray_winding(point, direction(attempt), other) {
                    return Ok(if winding > 0 {
                        Status::Inside
                    } else {
                        Status::Outside
                    });
                }
            }
        }
        bail!(
            "Boolean could not decide which side a part of the surface lies on (degenerate input)"
        )
    }

    fn corners(&self, piece: &Piece) -> [DVec3; 3] {
        piece.v.map(|v| self.arrangement.points[v as usize])
    }

    fn inradius(&self, piece: &Piece) -> f64 {
        let [a, b, c] = self.corners(piece);
        let area = (b - a).cross(c - a).length();
        let perimeter = (b - a).length() + (c - b).length() + (a - c).length();
        if perimeter > 0.0 {
            area / perimeter
        } else {
            0.0
        }
    }

    fn incentre(&self, piece: &Piece) -> DVec3 {
        let [a, b, c] = self.corners(piece);
        let (la, lb, lc) = ((b - c).length(), (c - a).length(), (a - b).length());
        let total = la + lb + lc;
        if total > 0.0 {
            (a * la + b * lb + c * lc) / total
        } else {
            a
        }
    }

    /// Same or Opposite when `point` lies on a coplanar triangle of the other
    /// operand (boundary included).
    fn coplanar(&self, tri: usize, point: DVec3) -> Option<Status> {
        let cuts = self.arrangement.cuts.get(&(tri as u32))?;
        let own = self.arrangement.tris[tri].normal;
        // A large face can carry thousands of coplanar triangles, and be split
        // into as many pieces: only look at the ones around the point.
        let mut near = Vec::new();
        if !cuts.coplanar.is_empty() {
            let mesh = 1 - usize::from(self.arrangement.tris[tri].mesh);
            let pad = self.radius * 1.0e-9;
            self.trees[mesh].query_box(point - pad, point + pad, &mut near);
            near.retain(|other| cuts.coplanar.binary_search(other).is_ok());
            near.sort_unstable();
        }
        for &other in &near {
            let target = &self.arrangement.tris[other as usize];
            let axis = dominant_axis(target.normal);
            let p = target
                .v
                .map(|v| project(self.arrangement.points[v as usize], axis));
            let q = project(point, axis);
            let area = orient2d(p[0], p[1], p[2]).signum();
            let inside = (0..3).all(|k| orient2d(p[k], p[(k + 1) % 3], q) * area >= 0.0);
            if inside {
                return Some(if own.dot(target.normal) > 0.0 {
                    Status::Same
                } else {
                    Status::Opposite
                });
            }
        }
        None
    }

    /// Signed crossings of a ray from `origin` with operand `mesh`, or `None`
    /// when the ray touches an edge, a vertex or a plane degenerately.
    fn ray_winding(&self, origin: DVec3, direction: DVec3, mesh: usize) -> Option<i64> {
        let far = self.beyond(origin, direction);
        let mut hits = Vec::new();
        self.trees[mesh].query_segment(origin, far, self.radius * 1.0e-9, &mut hits);
        let mut winding = 0;
        for &id in &hits {
            let triangle = self.arrangement.tris[id as usize]
                .v
                .map(|v| self.arrangement.points[v as usize]);
            winding += crossing(origin, far, triangle)?;
        }
        Some(winding)
    }

    /// A point past both operands from `origin`.
    fn beyond(&self, origin: DVec3, direction: DVec3) -> DVec3 {
        origin + direction * (4.0 * (self.radius + (origin - self.centre).length()) + 1.0)
    }

    /// The generalized winding number of the open operand `mesh` at `origin`,
    /// or `None` when the ray of this `attempt` is degenerate.
    fn open_winding(&self, origin: DVec3, attempt: usize, mesh: usize) -> Option<f64> {
        let direction_out = direction(attempt);
        let mut winding = self.ray_winding(origin, direction_out, mesh)?;
        let far = self.beyond(origin, direction_out);
        // Any apex closes the surface; a different one per attempt keeps the
        // closing triangles off the origin.
        let apex = self.centre + direction(attempt + RAY_ATTEMPTS) * self.radius;
        let mut closing = 0.0;
        for edge in &self.boundary[mesh] {
            let [a, b] = edge.map(|v| self.arrangement.points[v as usize]);
            let triangle = [b, a, apex];
            winding += crossing(origin, far, triangle)?;
            closing += solid_angle(origin, triangle);
        }
        Some(winding as f64 - closing / (4.0 * std::f64::consts::PI))
    }

    /// Summed solid angle of operand `mesh` seen from `point`, over 4 pi.
    fn generalized_winding(&self, point: DVec3, mesh: usize) -> f64 {
        let range = if mesh == 0 {
            0..self.arrangement.split
        } else {
            self.arrangement.split..self.arrangement.tris.len()
        };
        let mut total = 0.0;
        for tri in &self.arrangement.tris[range] {
            total += solid_angle(point, tri.v.map(|v| self.arrangement.points[v as usize]));
        }
        total / (4.0 * std::f64::consts::PI)
    }
}

/// How the segment from `origin` to `far` crosses a triangle: +1 out through
/// its front, -1 in, 0 not at all, or `None` when it touches the triangle's
/// outline or an end lies in its plane.
fn crossing(origin: DVec3, far: DVec3, [p0, p1, p2]: [DVec3; 3]) -> Option<i64> {
    let s0 = orient3d(p0, p1, p2, origin);
    let s1 = orient3d(p0, p1, p2, far);
    if (s0 > 0.0 && s1 > 0.0) || (s0 < 0.0 && s1 < 0.0) {
        return Some(0);
    }
    let e = [
        orient3d(origin, far, p0, p1),
        orient3d(origin, far, p1, p2),
        orient3d(origin, far, p2, p0),
    ];
    let positive = e.iter().any(|&x| x > 0.0);
    let negative = e.iter().any(|&x| x < 0.0);
    if positive && negative {
        return Some(0);
    }
    if s0 == 0.0 || s1 == 0.0 || e.contains(&0.0) {
        return None;
    }
    // Leaving through the front of a face counts +1: an origin behind the
    // face (positive orient3d) is on its inner side.
    Some(if s0 > 0.0 { 1 } else { -1 })
}

/// Signed solid angle of a triangle seen from `point`, positive from behind.
fn solid_angle(point: DVec3, triangle: [DVec3; 3]) -> f64 {
    let [a, b, c] = triangle.map(|p| p - point);
    let (la, lb, lc) = (a.length(), b.length(), c.length());
    let det = a.dot(b.cross(c));
    let denominator = la * lb * lc + a.dot(b) * lc + a.dot(c) * lb + b.dot(c) * la;
    2.0 * det.atan2(denominator)
}

/// A deterministic, well spread unit direction per attempt, never along an
/// axis or a diagonal.
fn direction(attempt: usize) -> DVec3 {
    let mut state = 0x2545_f491_4f6c_dd1du64 ^ (attempt as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    };
    for _ in 0..64 {
        let candidate = DVec3::new(next(), next(), next());
        let length = candidate.length();
        if length > 0.25 && length <= 1.0 {
            return candidate / length;
        }
    }
    DVec3::new(0.539_1, 0.701_3, 0.466_9).normalize()
}
