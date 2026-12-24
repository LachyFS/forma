//! Constrained Delaunay triangulation of one split triangle, in the plane
//! of that triangle.
//!
//! Points go into a large enclosing triangle one at a time (Lawson's
//! incremental insertion with edge flips), then every constraint is
//! recovered by flipping away the edges that cross it (Sloan's method) and
//! Delaunay flips restore quality around it. Finally the triangles outside
//! the boundary polygon are removed by a flood fill that stops at boundary
//! constraints. All decisions use the exact `orient2d` and `incircle`
//! predicates on the given coordinates, so the triangulation is always
//! valid for them; inconsistent input (crossing constraints, a constraint
//! leaving the polygon) is reported as an error instead.
use super::predicates::{incircle, orient2d};
use anyhow::{Result, bail, ensure};
use glam::DVec2;
use std::collections::VecDeque;

const NONE: u32 = u32::MAX;
const BOUNDARY: u8 = 1;
const INTERIOR: u8 = 2;
const STEP_LIMIT: usize = 1_000_000;

/// Triangles (counter-clockwise, local point indices) and the interior
/// constraint edges after splitting at collinear points.
pub(crate) struct Triangulation {
    pub triangles: Vec<[u32; 3]>,
    pub interior_edges: Vec<[u32; 2]>,
}

/// Triangulate the counter-clockwise polygon `boundary` (local indices into
/// `points`) together with every other point and the `segments`.
/// `on_boundary[i]` marks points of the polygon.
pub(crate) fn triangulate(
    points: &[DVec2],
    boundary: &[u32],
    segments: &[[u32; 2]],
    on_boundary: &[bool],
) -> Result<Triangulation> {
    ensure!(boundary.len() >= 3, "Boolean split a triangle without area");
    let mut cdt = Cdt::new(points);
    for &v in boundary {
        cdt.insert_point(v)?;
    }
    for v in 0..points.len() as u32 {
        if !on_boundary[v as usize] {
            cdt.insert_point(v)?;
        }
    }
    for k in 0..boundary.len() {
        let (a, b) = (boundary[k], boundary[(k + 1) % boundary.len()]);
        cdt.insert_constraint(a, b, BOUNDARY, on_boundary)?;
    }
    for &[a, b] in segments {
        cdt.insert_constraint(a, b, INTERIOR, on_boundary)?;
    }
    cdt.finish(boundary)
}

enum Location {
    Inside(u32),
    OnEdge(u32, usize),
    OnVertex,
}

enum Crossing {
    Vertex(u32),
    Edges(Vec<(u32, u32)>),
}

struct Cdt {
    points: Vec<DVec2>,
    real: usize,
    tris: Vec<[u32; 3]>,
    /// Neighbour across the edge opposite each corner.
    adj: Vec<[u32; 3]>,
    /// Constraint flags of the edge opposite each corner.
    fixed: Vec<[u8; 3]>,
    vert_tri: Vec<u32>,
    last: u32,
    seed: u32,
}

impl Cdt {
    fn new(input: &[DVec2]) -> Self {
        let (min, max) = input.iter().fold(
            (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)),
            |(lo, hi), &p| (lo.min(p), hi.max(p)),
        );
        let centre = (min + max) * 0.5;
        let size = (max - min).max_element().max(1.0e-30);
        let mut points = input.to_vec();
        let real = points.len();
        points.push(centre + DVec2::new(-40.0, -30.0) * size);
        points.push(centre + DVec2::new(40.0, -30.0) * size);
        points.push(centre + DVec2::new(0.0, 50.0) * size);
        let mut vert_tri = vec![NONE; real + 3];
        for slot in &mut vert_tri[real..] {
            *slot = 0;
        }
        let r = real as u32;
        Self {
            points,
            real,
            tris: vec![[r, r + 1, r + 2]],
            adj: vec![[NONE; 3]],
            fixed: vec![[0; 3]],
            vert_tri,
            last: 0,
            seed: 0x9e37_79b9,
        }
    }

    #[inline]
    fn p(&self, v: u32) -> DVec2 {
        self.points[v as usize]
    }

    fn touch(&mut self, t: u32) {
        for v in self.tris[t as usize] {
            self.vert_tri[v as usize] = t;
        }
    }

    fn replace_adj(&mut self, t: u32, old: u32, new: u32) {
        if t == NONE {
            return;
        }
        for slot in &mut self.adj[t as usize] {
            if *slot == old {
                *slot = new;
                return;
            }
        }
    }

    fn locate(&mut self, q: DVec2) -> Result<Location> {
        let mut t = self.last;
        let limit = self.tris.len() * 3 + 64;
        for _ in 0..limit {
            let v = self.tris[t as usize];
            let o = [
                orient2d(self.p(v[1]), self.p(v[2]), q),
                orient2d(self.p(v[2]), self.p(v[0]), q),
                orient2d(self.p(v[0]), self.p(v[1]), q),
            ];
            self.seed = self
                .seed
                .wrapping_mul(1_664_525)
                .wrapping_add(1_013_904_223);
            let start = (self.seed >> 16) as usize % 3;
            let step = (0..3).map(|r| (start + r) % 3).find(|&k| o[k] < 0.0);
            if let Some(k) = step {
                let next = self.adj[t as usize][k];
                ensure!(next != NONE, "Boolean placed a point outside its triangle");
                t = next;
                continue;
            }
            return Ok(classify(t, o));
        }
        // The walk cycled; fall back to a scan.
        for t in 0..self.tris.len() as u32 {
            let v = self.tris[t as usize];
            let o = [
                orient2d(self.p(v[1]), self.p(v[2]), q),
                orient2d(self.p(v[2]), self.p(v[0]), q),
                orient2d(self.p(v[0]), self.p(v[1]), q),
            ];
            if o.iter().all(|&x| x >= 0.0) {
                return Ok(classify(t, o));
            }
        }
        bail!("Boolean could not place a point in its triangle")
    }

    fn insert_point(&mut self, v: u32) -> Result<()> {
        match self.locate(self.p(v))? {
            Location::Inside(t) => self.split_triangle(t, v),
            Location::OnEdge(t, k) => self.split_edge(t, k, v)?,
            Location::OnVertex => {
                bail!("Boolean met two intersection points at one position")
            }
        }
        Ok(())
    }

    fn split_triangle(&mut self, t: u32, p: u32) {
        let [a, b, c] = self.tris[t as usize];
        let [na, nb, nc] = self.adj[t as usize];
        let [fa, fb, fc] = self.fixed[t as usize];
        let t1 = self.tris.len() as u32;
        let t2 = t1 + 1;
        self.tris[t as usize] = [p, b, c];
        self.adj[t as usize] = [na, t1, t2];
        self.fixed[t as usize] = [fa, 0, 0];
        self.tris.push([p, c, a]);
        self.adj.push([nb, t2, t]);
        self.fixed.push([fb, 0, 0]);
        self.tris.push([p, a, b]);
        self.adj.push([nc, t, t1]);
        self.fixed.push([fc, 0, 0]);
        self.replace_adj(nb, t, t1);
        self.replace_adj(nc, t, t2);
        for x in [t, t1, t2] {
            self.touch(x);
        }
        self.last = t;
        self.legalize(vec![(t, 0), (t1, 0), (t2, 0)]);
    }

    fn split_edge(&mut self, t: u32, k: usize, p: u32) -> Result<()> {
        let tri = self.tris[t as usize];
        let (a, b, c) = (tri[k], tri[(k + 1) % 3], tri[(k + 2) % 3]);
        let n = self.adj[t as usize][k];
        ensure!(
            n != NONE,
            "Boolean placed a point on the enclosing triangle"
        );
        let edge_flag = self.fixed[t as usize][k];
        let (tb, ftb) = (
            self.adj[t as usize][(k + 1) % 3],
            self.fixed[t as usize][(k + 1) % 3],
        );
        let (tc, ftc) = (
            self.adj[t as usize][(k + 2) % 3],
            self.fixed[t as usize][(k + 2) % 3],
        );
        let ntri = self.tris[n as usize];
        let j = (0..3)
            .find(|&j| ntri[j] != b && ntri[j] != c)
            .ok_or_else(|| anyhow::anyhow!("Boolean triangulation lost an edge"))?;
        let d = ntri[j];
        let (nc, fnc) = (
            self.adj[n as usize][(j + 1) % 3],
            self.fixed[n as usize][(j + 1) % 3],
        );
        let (nb, fnb) = (
            self.adj[n as usize][(j + 2) % 3],
            self.fixed[n as usize][(j + 2) % 3],
        );
        let t1 = self.tris.len() as u32;
        let n1 = t1 + 1;
        self.tris[t as usize] = [a, b, p];
        self.adj[t as usize] = [n1, t1, tc];
        self.fixed[t as usize] = [edge_flag, 0, ftc];
        self.tris.push([a, p, c]);
        self.adj.push([n, tb, t]);
        self.fixed.push([edge_flag, ftb, 0]);
        self.tris[n as usize] = [d, c, p];
        self.adj[n as usize] = [t1, n1, nb];
        self.fixed[n as usize] = [edge_flag, 0, fnb];
        self.tris.push([d, p, b]);
        self.adj.push([t, nc, n]);
        self.fixed.push([edge_flag, fnc, 0]);
        self.replace_adj(tb, t, t1);
        self.replace_adj(nc, n, n1);
        for x in [t, t1, n, n1] {
            self.touch(x);
        }
        self.last = t;
        self.legalize(vec![(t, 2), (t1, 1), (n, 2), (n1, 1)]);
        Ok(())
    }

    /// Flip the edge opposite corner `i` of `t`. Returns the neighbour.
    /// Afterwards `t` is `(a, b, d)` and the neighbour `(a, d, c)`.
    fn flip(&mut self, t: u32, i: usize) -> u32 {
        let tri = self.tris[t as usize];
        let (a, b, c) = (tri[i], tri[(i + 1) % 3], tri[(i + 2) % 3]);
        let n = self.adj[t as usize][i];
        let ntri = self.tris[n as usize];
        let j = (0..3).find(|&j| ntri[j] != b && ntri[j] != c).unwrap_or(0);
        let d = ntri[j];
        let (t_ab, f_ab) = (
            self.adj[t as usize][(i + 2) % 3],
            self.fixed[t as usize][(i + 2) % 3],
        );
        let (t_ca, f_ca) = (
            self.adj[t as usize][(i + 1) % 3],
            self.fixed[t as usize][(i + 1) % 3],
        );
        let (n_bd, f_bd) = (
            self.adj[n as usize][(j + 1) % 3],
            self.fixed[n as usize][(j + 1) % 3],
        );
        let (n_dc, f_dc) = (
            self.adj[n as usize][(j + 2) % 3],
            self.fixed[n as usize][(j + 2) % 3],
        );
        self.tris[t as usize] = [a, b, d];
        self.adj[t as usize] = [n_bd, n, t_ab];
        self.fixed[t as usize] = [f_bd, 0, f_ab];
        self.tris[n as usize] = [a, d, c];
        self.adj[n as usize] = [n_dc, t_ca, t];
        self.fixed[n as usize] = [f_dc, f_ca, 0];
        self.replace_adj(n_bd, n, t);
        self.replace_adj(t_ca, t, n);
        self.touch(t);
        self.touch(n);
        n
    }

    /// Lawson flips after inserting a point at corner `k` of each entry.
    fn legalize(&mut self, mut stack: Vec<(u32, usize)>) {
        let mut guard = 0;
        while let Some((t, k)) = stack.pop() {
            guard += 1;
            if guard > STEP_LIMIT {
                return;
            }
            let n = self.adj[t as usize][k];
            if n == NONE || self.fixed[t as usize][k] != 0 {
                continue;
            }
            let tri = self.tris[t as usize];
            let (p, b, c) = (tri[k], tri[(k + 1) % 3], tri[(k + 2) % 3]);
            let ntri = self.tris[n as usize];
            let Some(j) = (0..3).find(|&j| ntri[j] != b && ntri[j] != c) else {
                continue;
            };
            let d = ntri[j];
            if incircle(self.p(p), self.p(b), self.p(c), self.p(d)) > 0.0 {
                // After the flip the new point is corner 0 of both triangles.
                let other = self.flip(t, k);
                stack.push((t, 0));
                stack.push((other, 0));
            }
        }
    }

    /// Triangles around `v`.
    fn around(&self, v: u32) -> Vec<u32> {
        let start = self.vert_tri[v as usize];
        let mut out = Vec::new();
        if start == NONE {
            return out;
        }
        // Rotate one way; if the fan is open (hull), rotate the other way too.
        let mut t = start;
        loop {
            out.push(t);
            let tri = self.tris[t as usize];
            let Some(i) = tri.iter().position(|&x| x == v) else {
                return out;
            };
            let next = self.adj[t as usize][(i + 2) % 3];
            if next == NONE {
                break;
            }
            if next == start || out.len() > self.tris.len() {
                return out;
            }
            t = next;
        }
        let mut t = start;
        loop {
            let tri = self.tris[t as usize];
            let Some(i) = tri.iter().position(|&x| x == v) else {
                return out;
            };
            let next = self.adj[t as usize][(i + 1) % 3];
            if next == NONE || out.contains(&next) || out.len() > self.tris.len() {
                return out;
            }
            out.push(next);
            t = next;
        }
    }

    /// The triangle holding edge `u`-`w` and the corner opposite it.
    fn find_edge(&self, u: u32, w: u32) -> Option<(u32, usize)> {
        for t in self.around(u) {
            let tri = self.tris[t as usize];
            let i = tri.iter().position(|&x| x == u)?;
            if tri[(i + 1) % 3] == w {
                return Some((t, (i + 2) % 3));
            }
            if tri[(i + 2) % 3] == w {
                return Some((t, (i + 1) % 3));
            }
        }
        None
    }

    fn set_fixed(&mut self, t: u32, k: usize, kind: u8) {
        self.fixed[t as usize][k] |= kind;
        let tri = self.tris[t as usize];
        let (b, c) = (tri[(k + 1) % 3], tri[(k + 2) % 3]);
        let n = self.adj[t as usize][k];
        if n != NONE {
            let ntri = self.tris[n as usize];
            if let Some(j) = (0..3).find(|&j| ntri[j] != b && ntri[j] != c) {
                self.fixed[n as usize][j] |= kind;
            }
        }
    }

    fn insert_constraint(&mut self, a: u32, b: u32, kind: u8, on_boundary: &[bool]) -> Result<()> {
        let mut stack = vec![(a, b)];
        let mut guard = 0;
        while let Some((a, b)) = stack.pop() {
            guard += 1;
            ensure!(
                guard <= STEP_LIMIT,
                "Boolean constraint recovery did not finish"
            );
            if a == b {
                continue;
            }
            if let Some((t, k)) = self.find_edge(a, b) {
                self.set_fixed(t, k, kind);
                continue;
            }
            match self.crossed(a, b)? {
                Crossing::Vertex(c) => {
                    ensure!(
                        kind != BOUNDARY || on_boundary.get(c as usize).copied().unwrap_or(true),
                        "Boolean met an intersection point on a triangle edge it does not \
                         belong to (nearly degenerate input)"
                    );
                    stack.push((c, b));
                    stack.push((a, c));
                }
                Crossing::Edges(edges) => {
                    for &(u, w) in &edges {
                        if let Some((t, k)) = self.find_edge(u, w)
                            && self.fixed[t as usize][k] != 0
                        {
                            bail!(
                                "Boolean cut curves cross each other; an operand may intersect \
                                 itself"
                            );
                        }
                    }
                    self.flip_out(a, b, edges)?;
                    let (t, k) = self
                        .find_edge(a, b)
                        .ok_or_else(|| anyhow::anyhow!("Boolean could not recover a cut edge"))?;
                    self.set_fixed(t, k, kind);
                }
            }
        }
        Ok(())
    }

    /// The edges crossed by segment `a`-`b`, or the first vertex on it.
    fn crossed(&self, a: u32, b: u32) -> Result<Crossing> {
        let (pa, pb) = (self.p(a), self.p(b));
        let fan = self.around(a);
        for &t in &fan {
            let tri = self.tris[t as usize];
            let i = tri.iter().position(|&x| x == a).unwrap_or(0);
            for v in [tri[(i + 1) % 3], tri[(i + 2) % 3]] {
                if orient2d(pa, pb, self.p(v)) == 0.0 && (self.p(v) - pa).dot(pb - pa) > 0.0 {
                    return Ok(Crossing::Vertex(v));
                }
            }
        }
        for &t in &fan {
            let tri = self.tris[t as usize];
            let i = tri.iter().position(|&x| x == a).unwrap_or(0);
            let (mut u, mut w) = (tri[(i + 1) % 3], tri[(i + 2) % 3]);
            if !(orient2d(pa, pb, self.p(u)) < 0.0 && orient2d(pa, pb, self.p(w)) > 0.0) {
                continue;
            }
            let mut edges = vec![(u, w)];
            let mut current = t;
            for _ in 0..self.tris.len() + 1 {
                let tri = self.tris[current as usize];
                let k = (0..3)
                    .find(|&k| tri[k] != u && tri[k] != w)
                    .ok_or_else(|| anyhow::anyhow!("Boolean triangulation lost an edge"))?;
                let next = self.adj[current as usize][k];
                ensure!(next != NONE, "Boolean cut left the triangulation");
                let ntri = self.tris[next as usize];
                let j = (0..3)
                    .find(|&j| ntri[j] != u && ntri[j] != w)
                    .ok_or_else(|| anyhow::anyhow!("Boolean triangulation lost an edge"))?;
                let d = ntri[j];
                if d == b {
                    return Ok(Crossing::Edges(edges));
                }
                let side = orient2d(pa, pb, self.p(d));
                if side == 0.0 {
                    return Ok(Crossing::Vertex(d));
                }
                if side < 0.0 {
                    u = d;
                } else {
                    w = d;
                }
                edges.push((u, w));
                current = next;
            }
            bail!("Boolean cut walk did not finish");
        }
        bail!("Boolean could not start a cut edge")
    }

    /// Sloan's constraint recovery: flip crossing edges until `a`-`b` exists,
    /// then restore the Delaunay property around it.
    fn flip_out(&mut self, a: u32, b: u32, edges: Vec<(u32, u32)>) -> Result<()> {
        let (pa, pb) = (self.p(a), self.p(b));
        let mut queue: VecDeque<(u32, u32)> = edges.into();
        let mut created = Vec::new();
        let mut guard = 0;
        while let Some((u, w)) = queue.pop_front() {
            guard += 1;
            ensure!(
                guard <= STEP_LIMIT,
                "Boolean constraint recovery did not finish"
            );
            let (t, k) = self
                .find_edge(u, w)
                .ok_or_else(|| anyhow::anyhow!("Boolean triangulation lost an edge"))?;
            let x = self.tris[t as usize][k];
            let n = self.adj[t as usize][k];
            ensure!(n != NONE, "Boolean cut left the triangulation");
            let ntri = self.tris[n as usize];
            let y = ntri
                .into_iter()
                .find(|&y| y != u && y != w)
                .ok_or_else(|| anyhow::anyhow!("Boolean triangulation lost an edge"))?;
            let (px, py) = (self.p(x), self.p(y));
            let convex = orient2d(px, py, self.p(u)) * orient2d(px, py, self.p(w)) < 0.0;
            if convex {
                self.flip(t, k);
                let crosses = orient2d(pa, pb, px) * orient2d(pa, pb, py) < 0.0
                    && orient2d(px, py, pa) * orient2d(px, py, pb) < 0.0;
                if crosses {
                    queue.push_back((x, y));
                } else {
                    created.push((x, y));
                }
            } else {
                queue.push_back((u, w));
            }
        }
        for _ in 0..64 {
            let mut changed = false;
            for edge in &mut created {
                let (u, w) = *edge;
                if (u == a && w == b) || (u == b && w == a) {
                    continue;
                }
                let Some((t, k)) = self.find_edge(u, w) else {
                    continue;
                };
                if self.fixed[t as usize][k] != 0 {
                    continue;
                }
                let n = self.adj[t as usize][k];
                if n == NONE {
                    continue;
                }
                let tri = self.tris[t as usize];
                let x = tri[k];
                let Some(y) = self.tris[n as usize]
                    .into_iter()
                    .find(|&y| y != u && y != w)
                else {
                    continue;
                };
                let (px, py) = (self.p(x), self.p(y));
                let convex = orient2d(px, py, self.p(u)) * orient2d(px, py, self.p(w)) < 0.0;
                if convex
                    && incircle(self.p(tri[0]), self.p(tri[1]), self.p(tri[2]), self.p(y)) > 0.0
                {
                    self.flip(t, k);
                    *edge = (x, y);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        Ok(())
    }

    /// Remove triangles outside the boundary and return the rest.
    fn finish(self, boundary: &[u32]) -> Result<Triangulation> {
        let count = self.tris.len();
        let mut outside = vec![false; count];
        let mut stack: Vec<u32> = Vec::new();
        for (t, tri) in self.tris.iter().enumerate() {
            if tri.iter().any(|&v| v as usize >= self.real) {
                outside[t] = true;
                stack.push(t as u32);
            }
        }
        while let Some(t) = stack.pop() {
            for k in 0..3 {
                if self.fixed[t as usize][k] & BOUNDARY != 0 {
                    continue;
                }
                let n = self.adj[t as usize][k];
                if n != NONE && !outside[n as usize] {
                    outside[n as usize] = true;
                    stack.push(n);
                }
            }
        }
        let mut triangles = Vec::new();
        let mut interior_edges = Vec::new();
        let mut area = 0.0;
        for ((&tri, flags), &out) in self.tris.iter().zip(&self.fixed).zip(&outside) {
            if out {
                // A cut edge between two outside triangles left the polygon.
                if flags.contains(&INTERIOR) {
                    bail!("Boolean cut runs outside its triangle (nearly degenerate input)");
                }
                continue;
            }
            let [a, b, c] = tri.map(|v| self.p(v));
            area += (b - a).perp_dot(c - a) * 0.5;
            triangles.push(tri);
            for (k, &flag) in flags.iter().enumerate() {
                if flag & INTERIOR != 0 {
                    let (u, w) = (tri[(k + 1) % 3], tri[(k + 2) % 3]);
                    interior_edges.push([u.min(w), u.max(w)]);
                }
            }
        }
        // Measured from one corner: far from the origin the products of whole
        // coordinates round by more than a small triangle's area.
        let origin = self.p(boundary[0]);
        let mut extent = 0.0f64;
        let polygon: f64 = (0..boundary.len())
            .map(|k| {
                let a = self.p(boundary[k]) - origin;
                let b = self.p(boundary[(k + 1) % boundary.len()]) - origin;
                extent = extent.max(a.length_squared());
                a.perp_dot(b) * 0.5
            })
            .sum();
        // Slivers are flat next to their extent, whose rounding remains.
        let tolerance = (1.0e-9 * polygon.abs()).max(1.0e-14 * extent);
        ensure!(
            polygon > 0.0 && (area - polygon).abs() <= tolerance,
            "Boolean could not triangulate a split triangle"
        );
        interior_edges.sort_unstable();
        interior_edges.dedup();
        Ok(Triangulation {
            triangles,
            interior_edges,
        })
    }
}

fn classify(t: u32, o: [f64; 3]) -> Location {
    let zeros: Vec<usize> = (0..3).filter(|&k| o[k] == 0.0).collect();
    match zeros.len() {
        0 => Location::Inside(t),
        1 => Location::OnEdge(t, zeros[0]),
        _ => Location::OnVertex,
    }
}
