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
//!   4 pi) decides instead. Triangles that fill the open boundary make the
//!   ray count exact again, and their solid angle is taken off (see
//!   [`Closure`]).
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
/// Closing triangles whose distance is this many times their extent count as
/// one flat patch.
const FAR: f64 = 4.0;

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
    /// Per operand, what closes its open boundary. None for a closed surface.
    closures: [Option<Closure>; 2],
}

/// Triangles that fill the boundary loops of an open surface.
///
/// A loop is filled by cutting off every second corner, over and over. That
/// leaves small triangles near the boundary and few large ones, so seen from
/// any point most of them are far away for their size and can be taken
/// together: the work per point hardly grows with the length of the boundary
/// or the number of loose pieces.
struct Closure {
    triangles: Vec<[DVec3; 3]>,
    tree: Bvh,
    /// What the triangles of each node of `tree` look like from afar.
    summaries: Vec<Summary>,
}

/// Some triangles as one flat patch.
struct Summary {
    /// The sum of their area vectors.
    area: DVec3,
    /// Their centre, weighted by unsigned area.
    centre: DVec3,
    weight: f64,
    /// No corner is further than this from the centre.
    radius: f64,
}

impl Summary {
    fn of(corners: &[DVec3; 3]) -> Self {
        let [a, b, c] = *corners;
        let area = (b - a).cross(c - a) * 0.5;
        let centre = (a + b + c) / 3.0;
        Self {
            area,
            centre,
            weight: area.length(),
            radius: corners
                .iter()
                .map(|p| p.distance(centre))
                .fold(0.0, f64::max),
        }
    }

    fn join(&self, other: &Self) -> Self {
        let weight = self.weight + other.weight;
        let share = if weight > 0.0 {
            other.weight / weight
        } else {
            0.5
        };
        let centre = self.centre.lerp(other.centre, share);
        Self {
            area: self.area + other.area,
            centre,
            weight,
            radius: (self.radius + self.centre.distance(centre))
                .max(other.radius + other.centre.distance(centre)),
        }
    }
}

impl Closure {
    /// Fills the boundary of the triangles `range`, or `None` if they are
    /// closed.
    fn new(arrangement: &Arrangement, range: std::ops::Range<usize>) -> Option<Self> {
        let edges = open_boundary(arrangement, range);
        if edges.is_empty() {
            return None;
        }
        let mut triangles = Vec::with_capacity(edges.len());
        // As many boundary edges leave a vertex as arrive, so following unused
        // ones always leads back to the start.
        let mut unused: FxHashMap<u32, usize> = FxHashMap::default();
        for &[start, _] in &edges {
            let mut corners = Vec::new();
            let mut at = start;
            loop {
                let next = unused
                    .entry(at)
                    .or_insert_with(|| edges.partition_point(|edge| edge[0] < at));
                match edges.get(*next) {
                    Some(&[from, to]) if from == at => {
                        *next += 1;
                        corners.push(arrangement.points[from as usize]);
                        at = to;
                    }
                    _ => break,
                }
                if at == start {
                    break;
                }
            }
            while corners.len() > 2 {
                let count = corners.len();
                for k in (0..count - 1).step_by(2) {
                    // Against the surface's own edges, to continue it.
                    triangles.push([corners[(k + 2) % count], corners[k + 1], corners[k]]);
                }
                corners = corners.into_iter().step_by(2).collect();
            }
        }
        let boxes: Vec<(DVec3, DVec3)> = triangles
            .iter()
            .map(|&[a, b, c]| (a.min(b).min(c), a.max(b).max(c)))
            .collect();
        let tree = Bvh::new(&boxes, (0..triangles.len() as u32).collect());
        let summaries = tree.summarize(
            |ids| {
                ids.iter()
                    .map(|&id| Summary::of(&triangles[id as usize]))
                    .reduce(|a, b| a.join(&b))
                    .expect("a leaf holds a triangle")
            },
            Summary::join,
        );
        Some(Self {
            triangles,
            tree,
            summaries,
        })
    }

    /// Signed crossings of the segment with the triangles, or `None` when it
    /// touches one degenerately. An origin in a triangle's plane counts as
    /// behind it, as it does for [`Closure::solid_angle`].
    fn crossings(&self, origin: DVec3, far: DVec3, pad: f64) -> Option<i64> {
        let mut hits = Vec::new();
        self.tree.query_segment(origin, far, pad, &mut hits);
        let mut count = 0;
        for &id in &hits {
            count += crossing(origin, far, self.triangles[id as usize], true)?;
        }
        Some(count)
    }

    /// The solid angle of the triangles seen from `point`, positive from
    /// behind.
    fn solid_angle(&self, point: DVec3) -> f64 {
        let (mut near, mut far) = (0.0, 0.0);
        self.tree.descend(
            |node| {
                let summary = &self.summaries[node];
                let away = summary.centre - point;
                let distance = away.length();
                if distance <= FAR * summary.radius || distance == 0.0 {
                    return true;
                }
                far += summary.area.dot(away) / distance.powi(3);
                false
            },
            |ids| {
                for &id in ids {
                    let [a, b, c] = self.triangles[id as usize];
                    // Rounding could put a point close to the triangle on the
                    // wrong side, a full turn off.
                    let turn = solid_angle(point, [a, b, c]).abs();
                    near += if orient3d(a, b, c, point) >= 0.0 {
                        turn
                    } else {
                        -turn
                    };
                }
            },
        );
        near + far
    }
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
        Self {
            arrangement,
            trees,
            centre: (min + max) * 0.5,
            radius: (max - min).length().max(f64::MIN_POSITIVE),
            hole_tolerant,
            closures: [
                Closure::new(arrangement, 0..arrangement.split),
                Closure::new(arrangement, arrangement.split..arrangement.tris.len()),
            ],
        }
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
            if let Some(closure) = &self.closures[other] {
                for attempt in 0..RAY_ATTEMPTS {
                    let point = self.beside_incentre(piece, point, attempt);
                    let ray = direction(attempt);
                    if let Some(winding) = self.open_winding(point, ray, other, closure) {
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

    /// Another point inside the piece. An incentre tends to lie on lines of
    /// symmetry, and so do edges of closing triangles, where neither says on
    /// which side it is.
    fn beside_incentre(&self, piece: &Piece, incentre: DVec3, attempt: usize) -> DVec3 {
        let corners = self.corners(piece);
        let [a, b] = [attempt % 3, (attempt + 1) % 3].map(|k| corners[k] - incentre);
        incentre + (a * 0.0617 + b * 0.0283) / (1 + attempt / 3) as f64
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
            winding += crossing(origin, far, triangle, false)?;
        }
        Some(winding)
    }

    /// A point past both operands from `origin`.
    fn beyond(&self, origin: DVec3, direction: DVec3) -> DVec3 {
        origin + direction * (4.0 * (self.radius + (origin - self.centre).length()) + 1.0)
    }

    /// The generalized winding number of the operand `mesh`, open but for its
    /// `closure`, at `origin`, or `None` when the ray is degenerate.
    fn open_winding(
        &self,
        origin: DVec3,
        direction: DVec3,
        mesh: usize,
        closure: &Closure,
    ) -> Option<f64> {
        let far = self.beyond(origin, direction);
        let winding = self.ray_winding(origin, direction, mesh)?
            + closure.crossings(origin, far, self.radius * 1.0e-9)?;
        Some(winding as f64 - closure.solid_angle(origin) / (4.0 * std::f64::consts::PI))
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
/// outline or an end lies in its plane. With `behind`, an origin in the plane
/// but off the outline counts as behind the triangle instead.
fn crossing(origin: DVec3, far: DVec3, [p0, p1, p2]: [DVec3; 3], behind: bool) -> Option<i64> {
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
    if (s0 == 0.0 && !behind) || s1 == 0.0 || e.contains(&0.0) {
        return None;
    }
    // Leaving through the front of a face counts +1: an origin behind the
    // face (positive orient3d) is on its inner side.
    Some(match (s0 >= 0.0, s1 > 0.0) {
        (true, true) => 0,
        (true, false) => 1,
        (false, _) => -1,
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mesh;
    use glam::Vec3;

    /// Points with deterministic, uneven coordinates in 0..1.
    fn scattered(count: usize) -> Vec<DVec3> {
        (0..count)
            .map(|i| {
                let i = i as f64 + 1.0;
                DVec3::new(i * 0.754_877, i * 0.569_840, i * 0.430_159).fract()
            })
            .collect()
    }

    #[test]
    fn closures_give_the_generalized_winding_number() {
        // A bumpy sheet with holes, and loose triangles all over the place.
        let n = 40u32;
        let height = |x: u32, z: u32| 0.1 * ((x * 7 + z * 13) % 11) as f32 / 11.0;
        let mut sheet = Mesh::new(
            (0..=n)
                .flat_map(|z| (0..=n).map(move |x| (x, z)))
                .map(|(x, z)| {
                    Vec3::new(x as f32 / n as f32, 0.5 + height(x, z), z as f32 / n as f32)
                })
                .collect(),
            (0..n * n)
                .filter(|i| i % 7 != 3)
                .map(|i| {
                    let corner = i % n + i / n * (n + 1);
                    vec![corner, corner + n + 1, corner + n + 2, corner + 1]
                })
                .collect(),
        );
        sheet.remove_unused_vertices();
        let corners = scattered(3000);
        let loose = Mesh::new(
            corners
                .iter()
                .enumerate()
                .map(|(i, p)| (corners[i / 3 * 3] + *p * 0.03).as_vec3())
                .collect(),
            (0..1000)
                .map(|i| vec![3 * i, 3 * i + 1, 3 * i + 2])
                .collect(),
        );
        for (name, open) in [("sheet", &sheet), ("loose triangles", &loose)] {
            let other = Mesh::primitive(crate::Primitive::Cube);
            let arrangement = Arrangement::new(open, &other, 100_000, 100_000).unwrap();
            let boxes: Vec<(DVec3, DVec3)> = arrangement
                .tris
                .iter()
                .map(|tri| {
                    let [a, b, c] = tri.v.map(|v| arrangement.points[v as usize]);
                    (a.min(b).min(c), a.max(b).max(c))
                })
                .collect();
            let classifier = Classifier::new(&arrangement, &boxes, false);
            assert!(classifier.closures[1].is_none(), "the cube is closed");
            let closure = classifier.closures[0].as_ref().unwrap();
            let mut visits = 0;
            for point in scattered(500) {
                let exact = classifier.generalized_winding(point, 0);
                let found: Vec<f64> = (0..4)
                    .filter_map(|k| classifier.open_winding(point, direction(k), 0, closure))
                    .collect();
                assert!(!found.is_empty());
                for winding in found {
                    assert!(
                        (winding - exact).abs() < 0.01,
                        "{name} at {point}: {winding} against {exact}"
                    );
                }
                closure.tree.descend(
                    |node| {
                        let summary = &closure.summaries[node];
                        summary.centre.distance(point) <= FAR * summary.radius
                    },
                    |ids| visits += ids.len(),
                );
            }
            // Only a fraction of the triangles is looked at one by one.
            assert!(
                visits < 500 * closure.triangles.len() / 3,
                "{name}: {visits} of {}",
                500 * closure.triangles.len()
            );
        }
    }

    #[test]
    fn a_point_in_the_plane_of_an_opening_has_a_side() {
        // A box without its lid, tested from points level with the rim.
        let mut open = Mesh::primitive(crate::Primitive::Cube);
        let lid = (0..6).find(|&f| open.face_normal(f).y > 0.9).unwrap();
        open.faces.remove(lid);
        open.clear_attributes();
        open.groups.clear();
        let far_off = Mesh::new(
            vec![
                Vec3::splat(5.0),
                Vec3::new(6.0, 5.0, 5.0),
                Vec3::new(5.0, 6.0, 5.0),
            ],
            vec![vec![0, 1, 2]],
        );
        let arrangement = Arrangement::new(&open, &far_off, 100, 100).unwrap();
        let boxes = vec![(DVec3::splat(-1.0), DVec3::splat(6.0)); arrangement.tris.len()];
        let classifier = Classifier::new(&arrangement, &boxes, false);
        let closure = classifier.closures[0].as_ref().unwrap();
        for (x, z, expected) in [(0.21, 0.4, 0.5), (-0.83, 0.1, 0.5), (1.5, 0.2, 0.0)] {
            let point = DVec3::new(x, 1.0, z);
            let exact = classifier.generalized_winding(point, 0);
            for k in 0..RAY_ATTEMPTS {
                let Some(winding) = classifier.open_winding(point, direction(k), 0, closure) else {
                    continue;
                };
                assert!(
                    (winding - exact).abs() < 1.0e-9,
                    "{point}: {winding}, {exact}"
                );
            }
            assert!((exact - expected).abs() < 1.0e-9, "{point}: {exact}");
        }
    }
}
