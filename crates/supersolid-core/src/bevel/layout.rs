//! Boundary vertices (Blender's BoundVerts) around each beveled vertex, the
//! loop they form, and how the hole inside that loop is filled.
//!
//! Every displacement is linear in the bevel width, so the clamp limit can be
//! computed once at full width and applied as a single scale factor.
use super::fan::Fan;
use super::{BevelAffect, BevelOptions, BevelWidthMode};
use crate::{FxHashMap, Mesh, MeshTopology};
use anyhow::{Result, ensure};
use glam::DVec3;

/// Cosine of 2 degrees: edges closer than this to a straight line are
/// treated as collinear when offset lines meet (Blender's `BEVEL_EPSILON_ANG`).
const STRAIGHT_COS: f64 = 0.999_390_827;

/// Smallest sine between an edge and the offset line a vertex slides along it
/// to; anything flatter counts as parallel.
const MIN_SLIDE: f64 = 1.0e-3;

/// How a boundary vertex is attached to the original geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BvKind {
    /// At the original vertex (it is reused).
    Anchor,
    /// On fan edge `k`.
    OnEdge(usize),
    /// Anywhere else (where offset lines meet).
    Free,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BoundVert {
    /// Displacement from the vertex at full width.
    pub disp: DVec3,
    /// Fan face whose attributes the vertex interpolates.
    pub home: usize,
    pub kind: BvKind,
}

/// One piece of the loop of boundary vertices around a beveled vertex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Segment {
    /// The end of the strip of beveled fan edge `k` (edge mode).
    Profile(usize),
    /// The rounded-off corner of fan face `f` (vertex mode).
    FaceProfile(usize),
    /// A straight piece of fan face `f`'s new boundary.
    Straight(usize),
    /// Across the open side of a boundary vertex.
    Open,
}

impl Segment {
    pub fn is_profile(self) -> bool {
        matches!(self, Self::Profile(_) | Self::FaceProfile(_))
    }
}

/// How the hole inside a vertex's boundary loop is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fill {
    /// Nothing to fill (or the hole is part of the mesh boundary).
    None,
    /// Two strip ends meet: they share one averaged profile.
    Weld,
    /// Two face profiles coincide (vertex mode, two edges): one is shared.
    Shared,
    /// A face takes the profile of loop segment `profile` instead of its
    /// own straight segment `face` (the face opposite a terminal edge).
    Absorb { profile: usize, face: usize },
    /// A grid patch over a loop made only of profiles (a polygon for one
    /// segment).
    Patch,
    /// A fan of triangles from the boundary vertex opposite the single
    /// profile in loop segment `profile`.
    TriFan { profile: usize },
    /// One polygon through every loop point.
    Poly,
}

/// The bevel layout around one vertex.
#[derive(Clone, Debug)]
pub(super) struct Layout {
    pub fan: Fan,
    /// Per fan edge: whether it is beveled (edge mode).
    pub beveled: Vec<bool>,
    /// Number of beveled fan edges.
    pub selcount: usize,
    pub bvs: Vec<BoundVert>,
    /// Per fan edge: the boundary vertex on its clockwise and
    /// counter-clockwise side (equal for unbeveled edges).
    pub edge_bv: Vec<[usize; 2]>,
    /// The loop in counter-clockwise order: `(start boundary vertex,
    /// segment to the next entry's start)`.
    pub segments: Vec<(usize, Segment)>,
    pub fill: Fill,
}

impl Layout {
    /// Boundary vertex at the end of loop segment `i`.
    pub fn segment_end(&self, i: usize) -> usize {
        self.segments[(i + 1) % self.segments.len()].0
    }

    /// Loop index of the strip end of fan edge `k`.
    pub fn profile_segment(&self, k: usize) -> Option<usize> {
        self.segments
            .iter()
            .position(|&(_, s)| s == Segment::Profile(k))
    }

    /// Loop index of fan face `f`'s own segment, if it has one.
    pub fn face_segment(&self, f: usize) -> Option<usize> {
        self.segments
            .iter()
            .position(|&(_, s)| s == Segment::Straight(f) || s == Segment::FaceProfile(f))
    }
}

/// Build the layout around `fan`'s vertex. `beveled_edges` flags topology
/// edges (edge mode).
pub(super) fn build(fan: Fan, beveled_edges: &[bool], options: &BevelOptions) -> Result<Layout> {
    let n = fan.edge_count();
    let vertex = fan.vertex;
    let vertex_mode = options.affect == BevelAffect::Vertices;
    let beveled: Vec<bool> = if vertex_mode {
        vec![false; n]
    } else {
        fan.edges.iter().map(|&e| beveled_edges[e]).collect()
    };
    let selcount = beveled.iter().filter(|&&b| b).count();
    let mut placer = Placer {
        fan: &fan,
        bvs: Vec::new(),
        edge_bv: vec![[usize::MAX; 2]; n],
        anchor: None,
    };
    if vertex_mode {
        let offsets = vertex_offsets(&fan, options);
        for (k, &offset) in offsets.iter().enumerate() {
            let home = if k < fan.face_count() { k } else { k - 1 };
            let id = placer.push(BoundVert {
                disp: fan.dirs[k] * offset,
                home,
                kind: BvKind::OnEdge(k),
            });
            placer.edge_bv[k] = [id, id];
        }
    } else {
        ensure!(selcount > 0, "Vertex {vertex} has no beveled edge");
        let offsets = edge_offsets(&fan, &beveled, options);
        let bevs: Vec<usize> = (0..n).filter(|&k| beveled[k]).collect();
        if fan.closed {
            if bevs.len() == 1 {
                placer.terminal(bevs[0], offsets[bevs[0]])?;
            } else {
                for t in 0..bevs.len() {
                    let i = bevs[t];
                    let j = bevs[(t + 1) % bevs.len()];
                    placer.gap(i, j, &offsets, options.loop_slide)?;
                }
            }
        } else {
            placer.open_fan(&bevs, &offsets, options.loop_slide)?;
        }
    }
    ensure!(
        placer.edge_bv.iter().flatten().all(|&id| id != usize::MAX),
        "Bevel could not place the new vertices around vertex {vertex}"
    );
    let Placer { bvs, edge_bv, .. } = placer;
    let segments = walk_loop(&fan, &beveled, &edge_bv, vertex_mode);
    ensure!(
        !segments.is_empty(),
        "Bevel could not place the new vertices around vertex {vertex}"
    );
    let fill = decide_fill(&segments);
    Ok(Layout {
        fan,
        beveled,
        selcount,
        bvs,
        edge_bv,
        segments,
        fill,
    })
}

/// The loop of boundary vertices in counter-clockwise order.
fn walk_loop(
    fan: &Fan,
    beveled: &[bool],
    edge_bv: &[[usize; 2]],
    vertex_mode: bool,
) -> Vec<(usize, Segment)> {
    let n = fan.edge_count();
    let mut segments = Vec::new();
    for k in 0..n {
        if beveled[k] {
            segments.push((edge_bv[k][0], Segment::Profile(k)));
        }
        if k < fan.face_count() {
            let from = edge_bv[k][1];
            let to = edge_bv[fan.next_edge(k)][0];
            if vertex_mode {
                segments.push((from, Segment::FaceProfile(k)));
            } else if from != to {
                segments.push((from, Segment::Straight(k)));
            }
        }
    }
    if !fan.closed && edge_bv[n - 1][1] != edge_bv[0][0] {
        segments.push((edge_bv[n - 1][1], Segment::Open));
    }
    segments
}

fn decide_fill(segments: &[(usize, Segment)]) -> Fill {
    let count = segments.len();
    match count {
        0 | 1 => Fill::None,
        2 => match (segments[0].1, segments[1].1) {
            (Segment::Profile(_), Segment::Profile(_)) => Fill::Weld,
            (Segment::FaceProfile(_), Segment::FaceProfile(_)) => Fill::Shared,
            (Segment::Profile(_), Segment::Straight(_)) => Fill::Absorb {
                profile: 0,
                face: 1,
            },
            (Segment::Straight(_), Segment::Profile(_)) => Fill::Absorb {
                profile: 1,
                face: 0,
            },
            _ => Fill::None,
        },
        _ => {
            let profiles: Vec<usize> = (0..count).filter(|&i| segments[i].1.is_profile()).collect();
            if profiles.len() == count {
                Fill::Patch
            } else if count == 3 && profiles.len() == 1 {
                Fill::TriFan {
                    profile: profiles[0],
                }
            } else {
                Fill::Poly
            }
        }
    }
}

struct Placer<'a> {
    fan: &'a Fan,
    bvs: Vec<BoundVert>,
    edge_bv: Vec<[usize; 2]>,
    anchor: Option<usize>,
}

impl Placer<'_> {
    fn push(&mut self, bv: BoundVert) -> usize {
        self.bvs.push(bv);
        self.bvs.len() - 1
    }

    fn anchor(&mut self) -> usize {
        if let Some(id) = self.anchor {
            return id;
        }
        let id = self.push(BoundVert {
            disp: DVec3::ZERO,
            home: 0,
            kind: BvKind::Anchor,
        });
        self.anchor = Some(id);
        id
    }

    /// Distance along fan edge `m` to the line at `offset` from an edge whose
    /// in-face perpendicular is `perp` (in a face containing edge `m`).
    fn slide(&self, m: usize, perp: DVec3, offset: f64) -> Option<f64> {
        let den = self.fan.dirs[m].dot(perp);
        (den > MIN_SLIDE).then(|| offset / den)
    }

    /// A boundary vertex sliding along fan edge `m` away from the offset line
    /// `perp`, `offset`; falls back to the perpendicular offset when the edge
    /// does not leave that line (a reflex corner).
    fn slide_or_offset(&mut self, m: usize, perp: DVec3, offset: f64, home: usize) -> usize {
        let bv = match self.slide(m, perp, offset) {
            Some(t) => BoundVert {
                disp: self.fan.dirs[m] * t,
                home,
                kind: BvKind::OnEdge(m),
            },
            None => BoundVert {
                disp: perp * offset,
                home,
                kind: BvKind::Free,
            },
        };
        self.push(bv)
    }

    /// Where the offset lines of the two edges of fan face `f` meet, at
    /// offsets `o_out` (from its outgoing edge) and `o_in` (incoming edge).
    fn meet_in_face(&self, f: usize, o_out: f64, o_in: f64) -> Result<DVec3> {
        let fan = self.fan;
        let n = fan.normals[f];
        let k_in = fan.next_edge(f);
        let d1 = fan.in_plane(fan.dirs[f], f);
        let d2 = fan.in_plane(fan.dirs[k_in], f);
        let p1 = n.cross(d1);
        let p2 = d2.cross(n);
        let cos = d1.dot(d2);
        ensure!(
            cos < 1.0 - 1.0e-9,
            "Face {} has a zero-angle corner at vertex {}",
            fan.faces[f],
            fan.vertex
        );
        let den = d1.dot(p2);
        if cos < -STRAIGHT_COS {
            // Nearly collinear edges: use one common offset.
            let o = 0.5 * (o_out + o_in);
            if den.abs() <= 1.0e-12 {
                return Ok(p1 * o);
            }
            let a = o * (1.0 - p1.dot(p2)) / den;
            return Ok(d1 * a + p1 * o);
        }
        let a = (o_in - o_out * p1.dot(p2)) / den;
        Ok(d1 * a + p1 * o_out)
    }

    /// The boundary vertex between beveled fan edges `i` and `j` (the next
    /// beveled edge counter-clockwise), with unbeveled edges between them.
    fn gap(&mut self, i: usize, j: usize, offsets: &[[f64; 2]], loop_slide: bool) -> Result<()> {
        let fan = self.fan;
        let mut between = Vec::new();
        let mut faces = vec![i];
        let mut k = fan.next_edge(i);
        while k != j {
            between.push(k);
            faces.push(k);
            k = fan.next_edge(k);
            ensure!(
                between.len() <= fan.edge_count(),
                "Bevel could not order the edges around vertex {}",
                fan.vertex
            );
        }
        let o_i = offsets[i][1];
        let o_j = offsets[j][0];
        let id = self.gap_bound(i, j, &between, &faces, o_i, o_j, loop_slide)?;
        self.edge_bv[i][1] = id;
        self.edge_bv[j][0] = id;
        for m in between {
            self.edge_bv[m] = [id, id];
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn gap_bound(
        &mut self,
        i: usize,
        j: usize,
        between: &[usize],
        faces: &[usize],
        o_i: f64,
        o_j: f64,
        loop_slide: bool,
    ) -> Result<usize> {
        let fan = self.fan;
        let fi = faces[0];
        let fj = faces[faces.len() - 1];
        if between.is_empty() {
            let disp = self.meet_in_face(fi, o_i, o_j)?;
            return Ok(self.push(BoundVert {
                disp,
                home: fi,
                kind: BvKind::Free,
            }));
        }
        let p_i = fan.perp_into(i, fi);
        let p_j = fan.perp_into(j, fj);
        let d_i = fan.in_plane(fan.dirs[i], fi);
        let d_j = fan.in_plane(fan.dirs[j], fj);
        // Edges that only divide a flat face are no reason to leave the even
        // offset: sliding along a triangulation diagonal would skew the bevel.
        let creases: Vec<usize> = between
            .iter()
            .copied()
            .filter(|&m| !fan.is_flat(m))
            .collect();
        let candidate = match (creases.as_slice(), between) {
            ([m], _) | ([], [m]) => Some(*m),
            _ => None,
        };
        if loop_slide
            && let Some(m) = candidate
            && let (Some(t1), Some(t2)) = (self.slide(m, p_i, o_i), self.slide(m, p_j, o_j))
            // A flat edge through the point where the offset lines meet (or
            // across a straight run, where they never do) keeps its vertex.
            && (!creases.is_empty()
                || d_i.dot(d_j) < -STRAIGHT_COS
                || (t1 - t2).abs() <= 1.0e-4 * (t1 + t2))
        {
            return Ok(self.push(BoundVert {
                disp: fan.dirs[m] * (0.5 * (t1 + t2)),
                home: fan.cw_face(m).unwrap_or(fi),
                kind: BvKind::OnEdge(m),
            }));
        }
        // Several unbeveled edges between (or no loop slide): the point
        // closest to both offset lines, dropped onto a face of the gap.
        let meet = closest_midpoint(p_i * o_i, d_i, p_j * o_j, d_j);
        let mut order: Vec<usize> = faces.to_vec();
        // Prefer the middle faces of the gap.
        order.sort_by_key(|&f| {
            let index = faces.iter().position(|&g| g == f).unwrap_or(0) as isize;
            (index - faces.len() as isize / 2).abs()
        });
        for f in order {
            let n = fan.normals[f];
            let dropped = meet - n * meet.dot(n);
            if fan.in_wedge(f, dropped) {
                return Ok(self.push(BoundVert {
                    disp: dropped,
                    home: f,
                    kind: BvKind::Free,
                }));
            }
        }
        Ok(self.push(BoundVert {
            disp: meet,
            home: fi,
            kind: BvKind::Free,
        }))
    }

    /// A closed fan with a single beveled edge `k` (Blender's terminal edge).
    fn terminal(&mut self, k: usize, offsets: [f64; 2]) -> Result<()> {
        let fan = self.fan;
        let n = fan.edge_count();
        let [o_cw, o_ccw] = offsets;
        let along = 0.5 * (o_cw + o_ccw);
        let f_cw = fan.cw_face(k).unwrap_or(0);
        let f_ccw = k;
        let p_cw = fan.perp_into(k, f_cw);
        let p_ccw = fan.perp_into(k, f_ccw);
        if n == 2 {
            let other = fan.next_edge(k);
            let cw = self.push(BoundVert {
                disp: p_cw * o_cw,
                home: f_cw,
                kind: BvKind::Free,
            });
            let ccw = self.push(BoundVert {
                disp: p_ccw * o_ccw,
                home: f_ccw,
                kind: BvKind::Free,
            });
            let tip = self.push(BoundVert {
                disp: fan.dirs[other] * along,
                home: f_ccw,
                kind: BvKind::OnEdge(other),
            });
            self.edge_bv[k] = [cw, ccw];
            self.edge_bv[other] = [tip, tip];
            return Ok(());
        }
        // Steps counter-clockwise from `k` to the edges both ends slide on.
        // Diagonals of a flat face are passed over, so the strip ends square
        // on the face's own edges, unless a single crease continues `k`: both
        // ends need an edge of their own.
        let (mut first, mut last) = (1, n - 1);
        while first < n && fan.is_flat((k + first) % n) {
            first += 1;
        }
        while last > 0 && fan.is_flat((k + last) % n) {
            last -= 1;
        }
        let leaves = |step: usize, perp: DVec3| fan.dirs[(k + step) % n].dot(perp) > MIN_SLIDE;
        if first >= last || !leaves(first, p_ccw) || !leaves(last, p_cw) {
            (first, last) = (1, n - 1);
        }
        let (to_cw, to_ccw) = ((k + last) % n, (k + first) % n);
        let cw = self.slide_or_offset(to_cw, p_cw, o_cw, to_cw);
        let ccw = self.slide_or_offset(to_ccw, p_ccw, o_ccw, (k + first - 1) % n);
        self.edge_bv[k] = [cw, ccw];
        for step in 1..=first {
            self.edge_bv[(k + step) % n] = [ccw, ccw];
        }
        for step in last..n {
            self.edge_bv[(k + step) % n] = [cw, cw];
        }
        for step in first + 1..last {
            let m = (k + step) % n;
            let id = self.push(BoundVert {
                disp: fan.dirs[m] * along,
                home: m,
                kind: BvKind::OnEdge(m),
            });
            self.edge_bv[m] = [id, id];
        }
        Ok(())
    }

    /// A boundary vertex: beveled edges `bevs` (sorted) in an open fan.
    fn open_fan(&mut self, bevs: &[usize], offsets: &[[f64; 2]], loop_slide: bool) -> Result<()> {
        let fan = self.fan;
        let n = fan.edge_count();
        let first = bevs[0];
        if first == 0 {
            let anchor = self.anchor();
            self.edge_bv[0][0] = anchor;
        } else {
            let home = first - 1;
            let perp = fan.perp_into(first, home);
            // As at a closed end: over a flat face's diagonals to its edge.
            let mut p = home;
            while fan.is_flat(p) {
                p -= 1;
            }
            if fan.dirs[p].dot(perp) <= MIN_SLIDE {
                p = home;
            }
            let id = self.slide_or_offset(p, perp, offsets[first][0], p);
            self.edge_bv[p..first].fill([id, id]);
            self.edge_bv[first][0] = id;
            for m in 0..p {
                let anchor = self.anchor();
                self.edge_bv[m] = [anchor, anchor];
            }
        }
        for pair in bevs.windows(2) {
            self.gap(pair[0], pair[1], offsets, loop_slide)?;
        }
        let last = bevs[bevs.len() - 1];
        if last == n - 1 {
            let anchor = self.anchor();
            self.edge_bv[n - 1][1] = anchor;
        } else {
            let perp = fan.perp_into(last, last);
            let mut q = last + 1;
            while fan.is_flat(q) {
                q += 1;
            }
            if fan.dirs[q].dot(perp) <= MIN_SLIDE {
                q = last + 1;
            }
            let id = self.slide_or_offset(q, perp, offsets[last][1], q - 1);
            self.edge_bv[last + 1..=q].fill([id, id]);
            self.edge_bv[last][1] = id;
            for m in q + 1..n {
                let anchor = self.anchor();
                self.edge_bv[m] = [anchor, anchor];
            }
        }
        Ok(())
    }
}

/// Midpoint of the closest points of the lines `a + s da` and `b + t db`.
fn closest_midpoint(a: DVec3, da: DVec3, b: DVec3, db: DVec3) -> DVec3 {
    let r = a - b;
    let k = da.dot(db);
    let den = 1.0 - k * k;
    if den <= 1.0e-12 {
        return 0.5 * (a + b);
    }
    let d = da.dot(r);
    let e = db.dot(r);
    let s = (k * e - d) / den;
    let t = (e - k * d) / den;
    0.5 * ((a + da * s) + (b + db * t))
}

/// The point on the line `origin + t dir` closest to the line through
/// `s` and `e` (Blender's profile middle on the beveled edge).
pub(super) fn closest_on_line(origin: DVec3, dir: DVec3, s: DVec3, e: DVec3) -> DVec3 {
    let chord = e - s;
    let c = chord.length_squared();
    let midpoint = 0.5 * (s + e);
    if c <= 1.0e-24 {
        return origin + dir * dir.dot(midpoint - origin);
    }
    let b = dir.dot(chord);
    let den = c - b * b;
    if den <= 1.0e-12 * c {
        return origin + dir * dir.dot(midpoint - origin);
    }
    let w = origin - s;
    let d = dir.dot(w);
    let f = chord.dot(w);
    let t = (b * f - c * d) / den;
    origin + dir * t
}

/// Offsets `[clockwise side, counter-clockwise side]` of each beveled fan
/// edge at this end (zero on an open side).
fn edge_offsets(fan: &Fan, beveled: &[bool], options: &BevelOptions) -> Vec<[f64; 2]> {
    let width = f64::from(options.width);
    let n = fan.edge_count();
    (0..n)
        .map(|k| {
            if !beveled[k] {
                return [0.0; 2];
            }
            let cw = fan.cw_face(k);
            let ccw = fan.ccw_face(k);
            let spec = match options.width_mode {
                BevelWidthMode::Offset => width,
                BevelWidthMode::Width | BevelWidthMode::Depth => match (cw, ccw) {
                    (Some(a), Some(b)) => {
                        let pa = fan.perp_into(k, a);
                        let pb = fan.perp_into(k, b);
                        let angle = pa.angle_between(pb);
                        let z = if options.width_mode == BevelWidthMode::Width {
                            (2.0 * (angle * 0.5).sin()).abs()
                        } else {
                            (angle * 0.5).cos().abs()
                        };
                        if z < 1.0e-4 { 0.01 * width } else { width / z }
                    }
                    _ => width,
                },
                BevelWidthMode::Percent => 0.0,
            };
            let side = |face: Option<usize>, neighbor: usize| -> f64 {
                if face.is_none() {
                    return 0.0;
                }
                if options.width_mode == BevelWidthMode::Percent {
                    let sin = fan.dirs[k].cross(fan.dirs[neighbor]).length();
                    fan.lengths[neighbor] * width / 100.0 * sin
                } else {
                    spec
                }
            };
            let prev = if fan.closed {
                (k + n - 1) % n
            } else {
                k.wrapping_sub(1)
            };
            let next = fan.next_edge(k);
            [
                if prev < n { side(cw, prev) } else { 0.0 },
                if next < n { side(ccw, next) } else { 0.0 },
            ]
        })
        .collect()
}

/// Distance along each fan edge for a vertex bevel.
fn vertex_offsets(fan: &Fan, options: &BevelOptions) -> Vec<f64> {
    let width = f64::from(options.width);
    (0..fan.edge_count())
        .map(|k| match options.width_mode {
            BevelWidthMode::Percent => fan.lengths[k] * width / 100.0,
            _ => width,
        })
        .collect()
}

/// The width scale (the requested width is 1) at which offsets first
/// collide: a new vertex reaches the far end of its edge or the new vertex
/// sliding the other way, a strip's two offset points on one face meet, or a
/// face around the bevel turns over (its corners pass an edge that moves the
/// other way, as beside a nearby hole). Infinite when nothing can collide.
pub(super) fn max_scale(
    mesh: &Mesh,
    topology: &MeshTopology,
    layouts: &[Layout],
    layout_of: &FxHashMap<u32, usize>,
    beveled_edges: &[usize],
) -> f64 {
    let mut limit = f64::INFINITY;
    let mut advance: FxHashMap<usize, (f64, f64)> = FxHashMap::default();
    for layout in layouts {
        let fan = &layout.fan;
        for k in 0..fan.edge_count() {
            if layout.beveled[k] {
                continue;
            }
            let bv = layout.bvs[layout.edge_bv[k][0]];
            let along = bv.disp.dot(fan.dirs[k]).max(0.0);
            let entry = advance.entry(fan.edges[k]).or_insert((0.0, fan.lengths[k]));
            entry.0 += along;
        }
    }
    for (along, length) in advance.into_values() {
        if along > 0.0 {
            limit = limit.min(length / along);
        }
    }
    for &edge in beveled_edges {
        let [a, b] = topology.edge(edge);
        let (Some(&la), Some(&lb)) = (layout_of.get(&a), layout_of.get(&b)) else {
            continue;
        };
        let (la, lb) = (&layouts[la], &layouts[lb]);
        let (Some(ka), Some(kb)) = (
            la.fan.edges.iter().position(|&e| e == edge),
            lb.fan.edges.iter().position(|&e| e == edge),
        ) else {
            continue;
        };
        let dir = la.fan.dirs[ka];
        let length = la.fan.lengths[ka];
        for (x, y) in [
            (la.edge_bv[ka][0], lb.edge_bv[kb][1]),
            (la.edge_bv[ka][1], lb.edge_bv[kb][0]),
        ] {
            let closing = (lb.bvs[y].disp - la.bvs[x].disp).dot(dir);
            if closing < 0.0 {
                limit = limit.min(length / -closing);
            }
        }
    }
    limit.min(flip_scale(mesh, topology, layouts))
}

/// The width scale at which the first face loses its area. Corners move in
/// proportion to the scale, so a face's area is quadratic in it.
fn flip_scale(mesh: &Mesh, topology: &MeshTopology, layouts: &[Layout]) -> f64 {
    let mut chains: FxHashMap<usize, (usize, usize)> = FxHashMap::default();
    for (index, layout) in layouts.iter().enumerate() {
        for (f, &corner) in layout.fan.corners.iter().enumerate() {
            chains.insert(corner, (index, f));
        }
    }
    let mut limit = f64::INFINITY;
    let mut seen = vec![false; mesh.faces.len()];
    let mut points: Vec<(DVec3, DVec3)> = Vec::new();
    for layout in layouts {
        for (f, &face) in layout.fan.faces.iter().enumerate() {
            if std::mem::replace(&mut seen[face], true) {
                continue;
            }
            // Relative to one corner, so distance from the origin costs no
            // precision.
            let origin = layout.fan.position;
            let start = topology.corner_offset(face);
            points.clear();
            for (local, &vertex) in mesh.faces[face].iter().enumerate() {
                let at = mesh.positions[vertex as usize].as_dvec3() - origin;
                match chains.get(&(start + local)) {
                    Some(&(index, f)) => {
                        let moved = &layouts[index];
                        let from = moved.edge_bv[f][1];
                        let to = moved.edge_bv[moved.fan.next_edge(f)][0];
                        points.push((at, moved.bvs[to].disp));
                        if from != to {
                            points.push((at, moved.bvs[from].disp));
                        }
                    }
                    None => points.push((at, DVec3::ZERO)),
                }
            }
            let normal = layout.fan.normals[f];
            let (mut a, mut b, mut c) = (0.0, 0.0, 0.0);
            for (k, &(p, u)) in points.iter().enumerate() {
                let (q, v) = points[(k + 1) % points.len()];
                a += u.cross(v).dot(normal);
                b += (p.cross(v) + u.cross(q)).dot(normal);
                c += p.cross(q).dot(normal);
            }
            limit = limit.min(first_root(a, b, c));
        }
    }
    limit
}

/// The smallest positive root of `a x^2 + b x + c`, for `c > 0`.
fn first_root(a: f64, b: f64, c: f64) -> f64 {
    let discriminant = b * b - 4.0 * a * c;
    if discriminant < 0.0 {
        return f64::INFINITY;
    }
    // Avoids subtracting nearly equal numbers, and covers `a == 0`.
    let q = -0.5 * (b + discriminant.sqrt().copysign(b));
    [q / a, c / q]
        .into_iter()
        .filter(|root| root.is_finite() && *root > 0.0)
        .fold(f64::INFINITY, f64::min)
}
