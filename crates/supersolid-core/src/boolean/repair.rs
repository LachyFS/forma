//! Local repair of triangles that rounding to `f32` made degenerate.
//!
//! The arrangement is exact in `f64`, but a mesh stores `f32` positions, so
//! a sliver thinner than `f32` resolution can round to zero area. Such
//! triangles are removed without changing the topology of the surface:
//!
//! - a triangle with a very short edge has that edge collapsed, when the
//!   link condition holds (so the surface stays manifold) and no remaining
//!   face flips or becomes invalid;
//! - a triangle whose apex lies on its longest edge has that edge flipped
//!   with the neighbouring triangle, which covers the same area.
//!
//! Every step removes a degenerate triangle, so the work is bounded by
//! their number. Whatever cannot be repaired is reported by validation.
use super::intersect::Arrangement;
use super::output::{Corner, Face};
use crate::mesh::polygon_normal;
use crate::remesh::face_is_valid;
use glam::Vec3;

const PASSES: usize = 16;
/// Edges shorter than this fraction of the result's size may collapse.
const COLLAPSE_FRACTION: f32 = 1.0e-5;

/// Repair degenerate triangles in place. Returns, per vertex, the vertex it
/// was merged into (itself when it survives).
pub(super) fn repair(
    arrangement: &Arrangement,
    faces: &mut Vec<Face>,
    positions: &[Vec3],
    points: &[u32],
) -> Vec<u32> {
    let mut redirect: Vec<u32> = (0..positions.len() as u32).collect();
    if faces
        .iter()
        .all(|face| face_is_valid(positions, &face.vertices))
    {
        return redirect;
    }
    let (min, max) = positions.iter().fold(
        (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
        |(lo, hi), &p| (lo.min(p), hi.max(p)),
    );
    let tolerance = (max - min).length() * COLLAPSE_FRACTION;
    let mut incidence: Vec<Vec<u32>> = vec![Vec::new(); positions.len()];
    for (index, face) in faces.iter().enumerate() {
        for &v in &face.vertices {
            incidence[v as usize].push(index as u32);
        }
    }
    let mut state = State {
        alive: vec![true; faces.len()],
        faces,
        positions,
        points,
        arrangement,
        incidence,
        redirect: &mut redirect,
    };
    for _ in 0..PASSES {
        let bad: Vec<usize> = (0..state.faces.len())
            .filter(|&f| state.alive[f] && !state.valid(&state.faces[f].vertices))
            .collect();
        if bad.is_empty() {
            break;
        }
        let mut progress = false;
        for f in bad {
            if state.alive[f] && !state.valid(&state.faces[f].vertices) && state.fix(f, tolerance) {
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    let alive = std::mem::take(&mut state.alive);
    let mut index = 0;
    faces.retain(|_| {
        index += 1;
        alive[index - 1]
    });
    for v in 0..redirect.len() {
        let mut target = redirect[v];
        for _ in 0..redirect.len() {
            let next = redirect[target as usize];
            if next == target {
                break;
            }
            target = next;
        }
        redirect[v] = target;
    }
    redirect
}

struct State<'a> {
    faces: &'a mut Vec<Face>,
    positions: &'a [Vec3],
    points: &'a [u32],
    arrangement: &'a Arrangement,
    alive: Vec<bool>,
    /// Faces around each vertex; may hold stale entries, filtered on use.
    incidence: Vec<Vec<u32>>,
    redirect: &'a mut Vec<u32>,
}

impl State<'_> {
    fn valid(&self, vertices: &[u32]) -> bool {
        face_is_valid(self.positions, vertices)
    }

    fn normal(&self, vertices: &[u32]) -> Vec3 {
        polygon_normal(self.positions, vertices)
    }

    fn faces_of(&self, v: u32) -> Vec<usize> {
        let mut out: Vec<usize> = self.incidence[v as usize]
            .iter()
            .map(|&f| f as usize)
            .filter(|&f| self.alive[f] && self.faces[f].vertices.contains(&v))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    fn neighbours(&self, v: u32) -> Vec<u32> {
        let mut out = Vec::new();
        for f in self.faces_of(v) {
            let vertices = &self.faces[f].vertices;
            let n = vertices.len();
            for k in 0..n {
                if vertices[k] == v {
                    out.push(vertices[(k + n - 1) % n]);
                    out.push(vertices[(k + 1) % n]);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn fix(&mut self, f: usize, tolerance: f32) -> bool {
        let vertices = self.faces[f].vertices.clone();
        if vertices.len() != 3 {
            return false;
        }
        let p = [0, 1, 2].map(|k| self.positions[vertices[k] as usize]);
        let lengths = [0, 1, 2].map(|k| p[k].distance(p[(k + 1) % 3]));
        let mut order = [0usize, 1, 2];
        order.sort_by(|&x, &y| lengths[x].total_cmp(&lengths[y]));
        for &edge in &order {
            if lengths[edge] <= tolerance {
                let (a, b) = (vertices[edge], vertices[(edge + 1) % 3]);
                if self.collapse(a, b) || self.collapse(b, a) {
                    return true;
                }
            }
        }
        // A cap: its apex lies on the longest edge; otherwise try the others.
        order.reverse();
        order.iter().any(|&edge| {
            let (a, b) = (vertices[edge], vertices[(edge + 1) % 3]);
            self.flip(f, a, b) || self.insert(f, a, b)
        })
    }

    /// Merge vertex `u` into `v`.
    fn collapse(&mut self, u: u32, v: u32) -> bool {
        let around = self.faces_of(u);
        let shared: Vec<usize> = around
            .iter()
            .copied()
            .filter(|&g| self.faces[g].vertices.contains(&v))
            .collect();
        if shared.len() != 2 || shared.iter().any(|&g| self.faces[g].vertices.len() != 3) {
            return false;
        }
        let mut opposite: Vec<u32> = shared
            .iter()
            .filter_map(|&g| {
                self.faces[g]
                    .vertices
                    .iter()
                    .copied()
                    .find(|&x| x != u && x != v)
            })
            .collect();
        opposite.sort_unstable();
        opposite.dedup();
        if opposite.len() != 2 {
            return false;
        }
        let nv = self.neighbours(v);
        let common: Vec<u32> = self
            .neighbours(u)
            .into_iter()
            .filter(|x| nv.binary_search(x).is_ok())
            .collect();
        if common != opposite {
            return false;
        }
        let others: Vec<usize> = around
            .iter()
            .copied()
            .filter(|g| !shared.contains(g))
            .collect();
        for &g in &others {
            let old = &self.faces[g].vertices;
            let new: Vec<u32> = old.iter().map(|&x| if x == u { v } else { x }).collect();
            let (was, is) = (self.valid(old), self.valid(&new));
            if was && (!is || self.normal(old).dot(self.normal(&new)) <= 0.0) {
                return false;
            }
        }
        for &g in &shared {
            self.alive[g] = false;
        }
        let point = self.points[v as usize];
        for &g in &others {
            let face = &mut self.faces[g];
            for k in 0..face.vertices.len() {
                if face.vertices[k] == u {
                    face.vertices[k] = v;
                    if let Corner::Piece { tri, .. } = face.corners[k] {
                        face.corners[k] = Corner::Piece { tri, point };
                    }
                }
            }
            self.incidence[v as usize].push(g as u32);
        }
        self.incidence[u as usize].clear();
        self.redirect[u as usize] = v;
        true
    }

    /// Flip the edge `a`-`b` of degenerate triangle `f` with its neighbour.
    fn flip(&mut self, f: usize, a: u32, b: u32) -> bool {
        let shared: Vec<usize> = self
            .faces_of(a)
            .into_iter()
            .filter(|&g| self.faces[g].vertices.contains(&b))
            .collect();
        if shared.len() != 2 {
            return false;
        }
        let g = if shared[0] == f { shared[1] } else { shared[0] };
        let other = &self.faces[g].vertices;
        if other.len() != 3 || !(0..3).any(|k| other[k] == b && other[(k + 1) % 3] == a) {
            return false;
        }
        let third = |vertices: &[u32]| vertices.iter().copied().find(|&x| x != a && x != b);
        let (Some(c), Some(d)) = (third(&self.faces[f].vertices), third(other)) else {
            return false;
        };
        if c == d || self.neighbours(c).contains(&d) {
            return false;
        }
        let (first, second) = ([a, d, c], [d, b, c]);
        if !self.valid(&first) || !self.valid(&second) {
            return false;
        }
        let reference = if self.valid(other) {
            self.normal(other)
        } else {
            self.normal(&first) + self.normal(&second)
        };
        if self.normal(&first).dot(reference) <= 0.0 || self.normal(&second).dot(reference) <= 0.0 {
            return false;
        }
        let (mesh, face, tri) = (self.faces[g].mesh, self.faces[g].face, self.faces[g].tri);
        for (index, vertices) in [(f, first), (g, second)] {
            self.faces[index] = Face {
                mesh,
                face,
                tri,
                vertices: vertices.to_vec(),
                corners: vertices
                    .iter()
                    .map(|&x| Corner::Piece {
                        tri,
                        point: self.points[x as usize],
                    })
                    .collect(),
            };
        }
        self.incidence[d as usize].push(f as u32);
        self.incidence[c as usize].push(g as u32);
        true
    }

    /// Remove degenerate triangle `f` by inserting its apex into the edge
    /// `a`-`b` of the neighbouring face, which may be a polygon.
    fn insert(&mut self, f: usize, a: u32, b: u32) -> bool {
        let shared: Vec<usize> = self
            .faces_of(a)
            .into_iter()
            .filter(|&g| self.faces[g].vertices.contains(&b))
            .collect();
        if shared.len() != 2 {
            return false;
        }
        let g = if shared[0] == f { shared[1] } else { shared[0] };
        let Some(c) = self.faces[f]
            .vertices
            .iter()
            .copied()
            .find(|&x| x != a && x != b)
        else {
            return false;
        };
        let other = &self.faces[g].vertices;
        let n = other.len();
        let Some(k) = (0..n).find(|&k| other[k] == b && other[(k + 1) % n] == a) else {
            return false;
        };
        if other.contains(&c) {
            return false;
        }
        let mut vertices = other.clone();
        vertices.insert(k + 1, c);
        if !self.valid(&vertices) || self.normal(&vertices).dot(self.normal(other)) <= 0.0 {
            return false;
        }
        // The apex lies on the edge, so it takes attributes from the source
        // triangle of the neighbour that holds that edge.
        let (mesh, face, start) = (self.faces[g].mesh, self.faces[g].face, self.faces[g].tri);
        let (pa, pb) = (self.points[a as usize], self.points[b as usize]);
        let tris = &self.arrangement.tris;
        let tri = (start as usize..tris.len())
            .take_while(|&t| tris[t].mesh == mesh && tris[t].face == face)
            .find(|&t| tris[t].v.contains(&pa) && tris[t].v.contains(&pb))
            .unwrap_or(start as usize) as u32;
        let point = self.points[c as usize];
        let target = &mut self.faces[g];
        target.vertices = vertices;
        target.corners.insert(k + 1, Corner::Piece { tri, point });
        self.alive[f] = false;
        self.incidence[c as usize].push(g as u32);
        true
    }
}
