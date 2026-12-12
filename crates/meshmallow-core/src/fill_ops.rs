//! Hole filling and face creation: grid fill (Blender's Grid Fill), make
//! face (Blender's F) and fill holes (Blender's Fill, Alt+F, and Fill Holes).
//!
//! All three are transactional `&mut self` operators built with
//! [`crate::MeshBuilder`]. New faces have no origin face; each corner takes
//! its attributes from the corner of the neighbouring face that shares the
//! boundary edge (interior grid vertices blend those corners), so UVs stay
//! finite and line up with the surrounding faces. New faces are wound
//! opposite to the faces they share edges with, so a filled hole leaves a
//! consistently oriented, closed surface.
use crate::{
    CornerSource, Mesh, MeshBuilder, MeshSelection, MeshTopology, SelectMode, attributes::edge_key,
    select_ops::check_selection,
};
use anyhow::{Context, Result, bail, ensure};
use glam::{DVec2, DVec3, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const GEOMETRY_LIMIT: usize = 2_000_000;
/// Longest outline fill holes triangulates.
const MAX_TRIANGULATED_HOLE: usize = 10_000;
/// Most point-in-triangle tests one ear clipping may make.
const EAR_CLIP_WORK_LIMIT: usize = 200_000_000;
/// Most polygon checks (corners times corners) one fill may make.
const FILL_WORK_LIMIT: usize = 256_000_000;
/// Most corners one polygon may have (see [`Mesh::validate`]).
const MAX_FACE_CORNERS: usize = 4096;

/// A connected run of edges: an open path or a closed cycle of vertices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chain {
    /// Vertices in order; a closed chain does not repeat its first vertex.
    pub vertices: Vec<u32>,
    pub closed: bool,
}

/// Split `edges` into connected chains. Fails when a vertex has more than
/// two of the edges (the edges branch). Chains are found in vertex order,
/// open chains first, so the result is deterministic.
pub(crate) fn edge_chains(edges: &BTreeSet<[u32; 2]>) -> Result<Vec<Chain>> {
    let mut adjacency: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for &[a, b] in edges {
        if a == b {
            continue;
        }
        adjacency.entry(a).or_default().push(b);
        adjacency.entry(b).or_default().push(a);
    }
    ensure!(
        adjacency.values().all(|n| n.len() <= 2),
        "Selected edges branch; select separate loops or chains"
    );
    let mut used: BTreeSet<[u32; 2]> = BTreeSet::new();
    let mut chains = Vec::new();
    let walk = |start: u32, used: &mut BTreeSet<[u32; 2]>| -> Chain {
        let mut vertices = vec![start];
        let mut current = start;
        let mut closed = false;
        for _ in 0..=edges.len() {
            let next = adjacency
                .get(&current)
                .into_iter()
                .flatten()
                .copied()
                .find(|&n| !used.contains(&edge_key(current, n)));
            let Some(next) = next else { break };
            used.insert(edge_key(current, next));
            if next == start {
                closed = true;
                break;
            }
            vertices.push(next);
            current = next;
        }
        Chain { vertices, closed }
    };
    let ends: Vec<u32> = adjacency
        .iter()
        .filter(|(_, n)| n.len() == 1)
        .map(|(&v, _)| v)
        .collect();
    for v in ends {
        if adjacency[&v]
            .iter()
            .all(|&n| used.contains(&edge_key(v, n)))
        {
            continue;
        }
        chains.push(walk(v, &mut used));
    }
    let starts: Vec<u32> = adjacency.keys().copied().collect();
    for v in starts {
        if adjacency[&v]
            .iter()
            .all(|&n| used.contains(&edge_key(v, n)))
        {
            continue;
        }
        chains.push(walk(v, &mut used));
    }
    Ok(chains)
}

/// The corner at `vertex` of the lowest-index face (not `skip`ped) that uses
/// the edge `vertex`-`neighbor`.
pub(crate) fn corner_on_edge(
    topology: &MeshTopology,
    vertex: u32,
    neighbor: u32,
    skip: &dyn Fn(usize) -> bool,
) -> Option<CornerSource> {
    let edge = topology.find_edge(vertex, neighbor)?;
    topology
        .edge_corners(edge)
        .iter()
        .map(|&c| {
            let c = c as usize;
            if topology.corner_vertex(c) == vertex {
                c
            } else {
                topology.next_corner(c)
            }
        })
        .filter(|&c| !skip(topology.corner_face(c)))
        .min_by_key(|&c| topology.corner_face(c))
        .map(|c| (topology.corner_face(c), topology.corner_local(c), 1.0))
}

/// The lowest-index corner of `vertex` in a face that is not `skip`ped.
pub(crate) fn any_corner(
    topology: &MeshTopology,
    vertex: u32,
    skip: &dyn Fn(usize) -> bool,
) -> Option<CornerSource> {
    topology
        .vertex_corners(vertex)
        .iter()
        .map(|&c| c as usize)
        .filter(|&c| !skip(topology.corner_face(c)))
        .min_by_key(|&c| topology.corner_face(c))
        .map(|c| (topology.corner_face(c), topology.corner_local(c), 1.0))
}

/// One corner source per vertex of a vertex run: the corner of a face
/// sharing the run's edge after the vertex, else before it, else any
/// corner of the vertex. Vertices without faces get no source.
pub(crate) fn run_corner_sources(
    topology: &MeshTopology,
    vertices: &[u32],
    closed: bool,
    skip: &dyn Fn(usize) -> bool,
) -> Vec<Vec<CornerSource>> {
    let n = vertices.len();
    (0..n)
        .map(|k| {
            let v = vertices[k];
            let next = (k + 1 < n || closed).then(|| vertices[(k + 1) % n]);
            let previous = (k > 0 || closed).then(|| vertices[(k + n - 1) % n]);
            next.and_then(|u| corner_on_edge(topology, v, u, skip))
                .or_else(|| previous.and_then(|u| corner_on_edge(topology, v, u, skip)))
                .or_else(|| any_corner(topology, v, skip))
                .into_iter()
                .collect()
        })
        .collect()
}

/// How the faces along a vertex run use its edges: +1 for each face using
/// an edge in run direction, -1 for each using it against.
pub(crate) fn winding_votes(
    topology: &MeshTopology,
    vertices: &[u32],
    closed: bool,
    skip: &dyn Fn(usize) -> bool,
) -> i64 {
    let n = vertices.len();
    let pairs = if closed { n } else { n.saturating_sub(1) };
    let mut votes = 0;
    for k in 0..pairs {
        let (a, b) = (vertices[k], vertices[(k + 1) % n]);
        let Some(edge) = topology.find_edge(a, b) else {
            continue;
        };
        for &c in topology.edge_corners(edge) {
            let c = c as usize;
            if skip(topology.corner_face(c)) {
                continue;
            }
            votes += if topology.corner_vertex(c) == a {
                1
            } else {
                -1
            };
        }
    }
    votes
}

/// Newell normal (twice the vector area) of a closed vertex run.
pub(crate) fn run_normal(positions: &[Vec3], vertices: &[u32]) -> DVec3 {
    let Some(&first) = vertices.first() else {
        return DVec3::ZERO;
    };
    let origin = positions[first as usize].as_dvec3();
    let mut normal = DVec3::ZERO;
    for pair in vertices[1..].windows(2) {
        normal += (positions[pair[0] as usize].as_dvec3() - origin)
            .cross(positions[pair[1] as usize].as_dvec3() - origin);
    }
    normal
}

/// Edges named by a selection for fill tools: the selected edges and the
/// edges of selected faces, or when there are none, the edges joining two
/// selected vertices.
fn selection_edges(mesh: &Mesh, selection: &MeshSelection) -> BTreeSet<[u32; 2]> {
    let edges = selection.touched_edges(mesh);
    if !edges.is_empty() {
        return edges;
    }
    MeshSelection::from_vertices(selection.vertices.iter().copied())
        .flush(mesh, SelectMode::Vertex)
        .edges
}

/// Ear-clip a simple polygon given in order; triangles keep its winding.
/// When no clean ear exists (a self-overlapping outline) the most convex
/// corner is clipped instead. Returns `None` when a corner cannot be clipped
/// without a degenerate triangle, or the search exceeds its work budget.
pub(crate) fn ear_clip(points: &[DVec2]) -> Option<Vec<[usize; 3]>> {
    let n = points.len();
    if n < 3 {
        return None;
    }
    let area: f64 = (0..n)
        .map(|i| points[i].perp_dot(points[(i + 1) % n]))
        .sum();
    if !area.is_finite() || area.abs() <= f64::MIN_POSITIVE {
        return None;
    }
    let sign = area.signum();
    let scale = points
        .iter()
        .fold(0.0f64, |m, p| m.max(p.abs().max_element()))
        .max(1.0e-300);
    let epsilon = scale * scale * 1.0e-14;
    let cross = |a: usize, b: usize, c: usize| -> f64 {
        (points[b] - points[a]).perp_dot(points[c] - points[a]) * sign
    };
    let inside = |p: usize, a: usize, b: usize, c: usize| -> bool {
        cross(a, b, p) >= -epsilon && cross(b, c, p) >= -epsilon && cross(c, a, p) >= -epsilon
    };
    let mut remaining: Vec<usize> = (0..n).collect();
    let mut triangles = Vec::with_capacity(n - 2);
    let mut cursor = 0;
    let corner = |remaining: &[usize], i: usize| {
        let m = remaining.len();
        (
            remaining[(i + m - 1) % m],
            remaining[i],
            remaining[(i + 1) % m],
        )
    };
    let work = std::cell::Cell::new(0usize);
    let is_ear = |remaining: &[usize], i: usize| -> bool {
        work.set(work.get() + remaining.len());
        let (a, b, c) = corner(remaining, i);
        cross(a, b, c) > epsilon
            && !remaining.iter().any(|&p| {
                p != a
                    && p != b
                    && p != c
                    && points[p] != points[a]
                    && points[p] != points[b]
                    && points[p] != points[c]
                    && inside(p, a, b, c)
            })
    };
    while remaining.len() > 3 {
        let m = remaining.len();
        // A corner whose vertices are in a line can never be an ear; clip a
        // neighbouring ear first so it cannot end up as the last, flat
        // triangle. A few candidates per step keep this linear.
        let mut ear = (0..m)
            .map(|step| (cursor + step) % m)
            .filter(|&i| {
                let (a, b, c) = corner(&remaining, i);
                cross(a, b, c).abs() <= epsilon
            })
            .take(8)
            .flat_map(|i| [(i + m - 1) % m, (i + 1) % m])
            .find(|&i| is_ear(&remaining, i));
        if ear.is_none() {
            ear = (0..m)
                .map(|step| (cursor + step) % m)
                .find(|&i| is_ear(&remaining, i));
        }
        let i = match ear {
            Some(i) => i,
            None => {
                // Self-overlapping outline: clip the most convex corner.
                let (best, value) = (0..m)
                    .map(|i| {
                        let (a, b, c) = corner(&remaining, i);
                        (i, cross(a, b, c))
                    })
                    .max_by(|x, y| x.1.total_cmp(&y.1).then(y.0.cmp(&x.0)))?;
                if value <= epsilon {
                    return None;
                }
                best
            }
        };
        if work.get() > EAR_CLIP_WORK_LIMIT {
            return None;
        }
        let (a, b, c) = corner(&remaining, i);
        triangles.push([a, b, c]);
        remaining.remove(i);
        cursor = i % remaining.len();
    }
    let (a, b, c) = (remaining[0], remaining[1], remaining[2]);
    if cross(a, b, c) <= epsilon {
        return None;
    }
    triangles.push([a, b, c]);
    Some(triangles)
}

/// Options for [`Mesh::grid_fill`] (Blender's Grid Fill). The default is
/// an automatic span from the most corner-like vertex, as Blender chooses on
/// first use.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridFillOptions {
    /// Edges along the first side of the grid (Blender's Span). 0 chooses
    /// automatically: the run of edges from the start corner to the next
    /// sharp turn of the outline, or a square grid when there is none.
    pub span: u32,
    /// Rotates the grid's start corner around the loop by this many
    /// vertices, relative to the most sharply turning vertex (Blender's
    /// Offset).
    pub offset: i32,
}

/// Options for [`Mesh::fill_holes`] (Blender's Fill, Alt+F, and Fill Holes).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FillHolesOptions {
    /// Largest hole to fill, in boundary edges; 0 fills holes of any size
    /// (Blender's Fill Holes "Sides").
    pub sides: u32,
    /// Always fill with triangles (Blender's Alt+F Fill) instead of one
    /// polygon per hole.
    pub triangulate: bool,
}

impl Mesh {
    /// Fill one closed loop of boundary edges with a grid of quads
    /// (Blender's Grid Fill). The loop must have an even number of edges,
    /// `2 * (a + b)`; the grid is `a` by `b` quads with `a = span` and starts
    /// at the corner chosen by `offset`. Interior vertices sit on a
    /// bilinearly blended Coons patch through the loop, which reproduces a
    /// flat, evenly spaced grid exactly. Faces are wound opposite to the
    /// loop's neighbours, so filling a hole in a closed mesh leaves it
    /// closed. Corners blend the neighbouring faces' corner attributes the
    /// same way positions blend. Returns the new faces, flushed. Two
    /// separate rails (Blender's two-loop mode) are not supported.
    pub fn grid_fill(
        &mut self,
        selection: &MeshSelection,
        options: &GridFillOptions,
    ) -> Result<MeshSelection> {
        self.validate()?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        let edges = selection_edges(self, selection);
        let chains = edge_chains(&edges)?;
        let [chain] = chains.as_slice() else {
            bail!("Select one closed loop of boundary edges to grid fill");
        };
        ensure!(
            chain.closed,
            "Select one closed loop of boundary edges to grid fill"
        );
        let mut ring = chain.vertices.clone();
        let n = ring.len();
        ensure!(
            ring.iter().enumerate().all(|(k, &v)| topology
                .find_edge(v, ring[(k + 1) % n])
                .is_some_and(|e| topology.is_boundary_edge(e))),
            "Grid fill needs a loop of boundary edges around a hole"
        );
        ensure!(
            n >= 4 && n % 2 == 0,
            "Grid fill needs an even number of edges (the loop has {n})"
        );
        let no_skip = |_: usize| false;
        if winding_votes(&topology, &ring, true, &no_skip) > 0 {
            ring.reverse();
        }
        let half = n / 2;
        let mut positions: Vec<DVec3> = ring
            .iter()
            .map(|&v| self.positions[v as usize].as_dvec3())
            .collect();
        let turn = |k: usize| -> f64 {
            let a = positions[k] - positions[(k + n - 1) % n];
            let b = positions[(k + 1) % n] - positions[k];
            a.angle_between(b)
        };
        let turns: Vec<f64> = (0..n)
            .map(|k| {
                let t = turn(k);
                if t.is_finite() { t } else { 0.0 }
            })
            .collect();
        let sharpest = (0..n)
            .max_by(|&x, &y| turns[x].total_cmp(&turns[y]).then(y.cmp(&x)))
            .unwrap_or(0);
        let start = (sharpest as i64 + i64::from(options.offset)).rem_euclid(n as i64) as usize;
        ring.rotate_left(start);
        positions.rotate_left(start);
        let turns: Vec<f64> = (0..n).map(|k| turns[(k + start) % n]).collect();
        let a = if options.span == 0 {
            let corner = std::f64::consts::FRAC_PI_4;
            (1..half)
                .find(|&k| turns[k] > corner)
                .unwrap_or((half / 2).max(1))
        } else {
            options.span as usize
        };
        ensure!(
            a >= 1 && a < half,
            "Span must be between 1 and {} for a loop of {n} edges",
            half - 1
        );
        let b = half - a;
        let new_vertices = (a - 1) * (b - 1);
        ensure!(
            self.positions.len() + new_vertices <= GEOMETRY_LIMIT
                && self.faces.len() + a * b <= GEOMETRY_LIMIT,
            "Grid fill would exceed the two million vertex/face limit"
        );
        let sources = run_corner_sources(&topology, &ring, true, &no_skip);
        // Boundary vertex at grid column i, row j (one of them on the border).
        let border = |i: usize, j: usize| -> usize {
            if j == 0 {
                i
            } else if i == a {
                a + j
            } else if j == b {
                2 * a + b - i
            } else {
                (n - j) % n
            }
        };
        let mut builder = MeshBuilder::from_source(self);
        let mut grid = vec![u32::MAX; (a + 1) * (b + 1)];
        let mut grid_sources: Vec<Vec<CornerSource>> = vec![Vec::new(); grid.len()];
        for j in 0..=b {
            for i in 0..=a {
                let slot = j * (a + 1) + i;
                if i == 0 || j == 0 || i == a || j == b {
                    let k = border(i, j);
                    grid[slot] = ring[k];
                    grid_sources[slot] = sources[k].clone();
                    continue;
                }
                let (u, v) = (i as f64 / a as f64, j as f64 / b as f64);
                let terms = [
                    (border(i, 0), 1.0 - v),
                    (border(i, b), v),
                    (border(0, j), 1.0 - u),
                    (border(a, j), u),
                    (border(0, 0), -(1.0 - u) * (1.0 - v)),
                    (border(a, 0), -u * (1.0 - v)),
                    (border(0, b), -(1.0 - u) * v),
                    (border(a, b), -u * v),
                ];
                let position: DVec3 = terms.iter().map(|&(k, w)| positions[k] * w).sum();
                let mix: Vec<(u32, f32)> =
                    terms.iter().map(|&(k, w)| (ring[k], w as f32)).collect();
                grid[slot] = builder.add_vertex(position.as_vec3(), &mix);
                grid_sources[slot] = terms
                    .iter()
                    .flat_map(|&(k, w)| {
                        sources[k]
                            .iter()
                            .map(move |&(face, corner, weight)| (face, corner, weight * w as f32))
                    })
                    .collect();
            }
        }
        let mut faces = BTreeSet::new();
        for j in 0..b {
            for i in 0..a {
                let slots = [
                    j * (a + 1) + i,
                    j * (a + 1) + i + 1,
                    (j + 1) * (a + 1) + i + 1,
                    (j + 1) * (a + 1) + i,
                ];
                let corners: Vec<Vec<CornerSource>> =
                    slots.iter().map(|&s| grid_sources[s].clone()).collect();
                faces.insert(builder.add_face_with_corners(
                    slots.iter().map(|&s| grid[s]).collect(),
                    None,
                    &corners,
                ));
            }
        }
        let edited = builder
            .finish()
            .context("Grid fill would create invalid faces; try another span or offset")?;
        *self = edited;
        Ok(MeshSelection::from_faces(faces).flush(self, SelectMode::Face))
    }

    /// Make one face from the selection (Blender's F, Make Edge/Face). The
    /// selected edges (or, with none, the edges joining selected vertices)
    /// plus any loose selected vertices must form: one closed chain (its
    /// face), one open chain of at least three vertices (closed by a new
    /// edge), two separate chains such as two edges sharing nothing (joined
    /// into one face, oriented to avoid crossing), or three or four loose
    /// vertices (ordered around their centre). The face is wound opposite
    /// to the faces it shares edges with; with no neighbours it faces away
    /// from the mesh centre. Fails if a face with the same vertices exists or
    /// the polygon would be invalid. Returns the new face, flushed.
    pub fn make_face(&mut self, selection: &MeshSelection) -> Result<MeshSelection> {
        self.validate()?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        let edges = if selection.edges.is_empty() {
            selection_edges(
                self,
                &MeshSelection::from_vertices(selection.vertices.clone()),
            )
        } else {
            selection.edges.clone()
        };
        let mut chains = edge_chains(&edges)?;
        let touched: BTreeSet<u32> = edges.iter().flatten().copied().collect();
        for &v in &selection.vertices {
            if !touched.contains(&v) {
                chains.push(Chain {
                    vertices: vec![v],
                    closed: false,
                });
            }
        }
        let invalid = "Select edges forming one loop or chain, two separate chains, or three or four vertices";
        let position = |v: u32| self.positions[v as usize].as_dvec3();
        let mut polygon: Vec<u32> = match chains.as_slice() {
            [] => bail!("Select vertices or edges to make a face"),
            [only] => only.vertices.clone(),
            [first, second] if !first.closed && !second.closed => {
                let (f0, f1) = (first.vertices[0], first.vertices[first.vertices.len() - 1]);
                let (s0, s1) = (
                    second.vertices[0],
                    second.vertices[second.vertices.len() - 1],
                );
                let straight =
                    position(f1).distance(position(s0)) + position(s1).distance(position(f0));
                let crossed =
                    position(f1).distance(position(s1)) + position(s0).distance(position(f0));
                let mut polygon = first.vertices.clone();
                if crossed < straight {
                    polygon.extend(second.vertices.iter().rev());
                } else {
                    polygon.extend(&second.vertices);
                }
                polygon
            }
            loose
                if (3..=4).contains(&loose.len())
                    && loose.iter().all(|c| c.vertices.len() == 1) =>
            {
                let mut vertices: Vec<u32> = loose.iter().map(|c| c.vertices[0]).collect();
                let centre =
                    vertices.iter().map(|&v| position(v)).sum::<DVec3>() / vertices.len() as f64;
                // Best-fit normal from the fan of cross products about the centre.
                let mut normal = DVec3::ZERO;
                for (k, &v) in vertices.iter().enumerate() {
                    for &u in &vertices[k + 1..] {
                        let candidate = (position(v) - centre).cross(position(u) - centre);
                        normal += if candidate.dot(normal) < 0.0 {
                            -candidate
                        } else {
                            candidate
                        };
                    }
                }
                let normal = normal.normalize_or_zero();
                ensure!(normal != DVec3::ZERO, "The selected vertices are in a line");
                let tangent = normal.any_orthonormal_vector();
                let bitangent = normal.cross(tangent);
                vertices.sort_by(|&p, &q| {
                    let angle = |v: u32| {
                        let d = position(v) - centre;
                        d.dot(bitangent).atan2(d.dot(tangent))
                    };
                    angle(p).total_cmp(&angle(q)).then(p.cmp(&q))
                });
                vertices
            }
            _ => bail!(invalid),
        };
        ensure!(polygon.len() >= 3, "{invalid}");
        ensure!(
            polygon.len() <= MAX_FACE_CORNERS,
            "A face can have at most {MAX_FACE_CORNERS} corners"
        );
        let key: BTreeSet<u32> = polygon.iter().copied().collect();
        ensure!(key.len() == polygon.len(), "{invalid}");
        ensure!(
            !topology
                .vertex_faces(polygon[0])
                .any(|f| self.faces[f].len() == key.len()
                    && self.faces[f].iter().all(|v| key.contains(v))),
            "A face with these vertices already exists"
        );
        let no_skip = |_: usize| false;
        let votes = winding_votes(&topology, &polygon, true, &no_skip);
        let reverse = if votes != 0 {
            votes > 0
        } else {
            let centre = self.positions.iter().map(|p| p.as_dvec3()).sum::<DVec3>()
                / self.positions.len() as f64;
            let face_centre =
                polygon.iter().map(|&v| position(v)).sum::<DVec3>() / polygon.len() as f64;
            run_normal(&self.positions, &polygon).dot(face_centre - centre) < 0.0
        };
        if reverse {
            polygon.reverse();
        }
        ensure!(
            self.faces.len() < GEOMETRY_LIMIT,
            "The mesh has reached the two million face limit"
        );
        let corners = run_corner_sources(&topology, &polygon, true, &no_skip);
        let mut builder = MeshBuilder::from_source(self);
        let face = builder.add_face_with_corners(polygon, None, &corners);
        let edited = builder
            .finish()
            .context("The selection does not form a valid polygon")?;
        *self = edited;
        Ok(MeshSelection::from_faces([face]).flush(self, SelectMode::Face))
    }

    /// Fill holes whose whole boundary is selected (Blender's Fill, Alt+F,
    /// and Clean Up > Fill Holes). Each closed loop of boundary edges becomes
    /// one polygon when that polygon is valid (simple when flattened), or
    /// else ear-clipped triangles on the loop's best-fit plane; with
    /// `triangulate` it always becomes triangles. Holes with more than
    /// `sides` edges are skipped when `sides` is not 0. New faces are wound
    /// opposite to the neighbouring faces, so filling every hole of an open
    /// shell makes it closed and consistently oriented. Returns the new
    /// faces, flushed. Holes of more than 10,000 edges are not triangulated.
    pub fn fill_holes(
        &mut self,
        selection: &MeshSelection,
        options: &FillHolesOptions,
    ) -> Result<MeshSelection> {
        self.validate()?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        let mut selected = selection.touched_edges(self);
        selected.extend(
            MeshSelection::from_vertices(selection.vertices.iter().copied())
                .flush(self, SelectMode::Vertex)
                .edges,
        );
        let loops = boundary_loops(&topology);
        let loops: Vec<Vec<u32>> = loops
            .into_iter()
            .filter(|l| {
                (options.sides == 0 || l.len() <= options.sides as usize)
                    && (0..l.len())
                        .all(|k| selected.contains(&edge_key(l[k], l[(k + 1) % l.len()])))
            })
            .collect();
        ensure!(
            !loops.is_empty(),
            "Select the whole boundary loop of a hole to fill it"
        );
        let work = loops.iter().try_fold(0usize, |total, l| {
            let total = total.saturating_add(l.len().saturating_mul(l.len().min(MAX_FACE_CORNERS)));
            ensure!(
                total <= FILL_WORK_LIMIT,
                "Too many large holes to fill at once; fill fewer holes"
            );
            Ok(total)
        });
        work?;
        let triangles: usize = loops.iter().map(|l| l.len() - 2).sum();
        ensure!(
            self.faces.len() + triangles <= GEOMETRY_LIMIT,
            "Filling would exceed the two million face limit"
        );
        let no_skip = |_: usize| false;
        let mut builder = MeshBuilder::from_source(self);
        let mut faces = BTreeSet::new();
        for hole in &loops {
            let corners = run_corner_sources(&topology, hole, true, &no_skip);
            let polygon_ok = !options.triangulate && hole.len() <= MAX_FACE_CORNERS && {
                let points = hole.iter().map(|&v| self.positions[v as usize]).collect();
                Mesh::new(points, vec![(0..hole.len() as u32).collect()])
                    .validate()
                    .is_ok()
            };
            if polygon_ok {
                faces.insert(builder.add_face_with_corners(hole.clone(), None, &corners));
                continue;
            }
            ensure!(
                hole.len() <= MAX_TRIANGULATED_HOLE,
                "A hole with {} edges is too large to triangulate",
                hole.len()
            );
            let normal = run_normal(&self.positions, hole).normalize_or_zero();
            ensure!(
                normal != DVec3::ZERO,
                "Cannot fill a hole whose outline encloses no area"
            );
            let tangent = normal.any_orthonormal_vector();
            let bitangent = normal.cross(tangent);
            let points: Vec<DVec2> = hole
                .iter()
                .map(|&v| {
                    let p = self.positions[v as usize].as_dvec3();
                    DVec2::new(p.dot(tangent), p.dot(bitangent))
                })
                .collect();
            let triangles = ear_clip(&points).ok_or_else(|| {
                anyhow::anyhow!(
                    "Cannot triangulate a hole; its outline overlaps itself or is too complex"
                )
            })?;
            for [a, b, c] in triangles {
                faces.insert(builder.add_face_with_corners(
                    vec![hole[a], hole[b], hole[c]],
                    None,
                    &[corners[a].clone(), corners[b].clone(), corners[c].clone()],
                ));
            }
        }
        let edited = builder
            .finish()
            .context("Filling would create invalid faces")?;
        *self = edited;
        Ok(MeshSelection::from_faces(faces).flush(self, SelectMode::Face))
    }
}

/// Closed loops of boundary edges, each ordered against the winding of its
/// faces (the order a filling face uses). A loop that passes through a
/// vertex twice is split there.
fn boundary_loops(topology: &MeshTopology) -> Vec<Vec<u32>> {
    // Outgoing half-edges in fill direction: a face using u -> v gives v -> u.
    let mut outgoing: BTreeMap<u32, Vec<(u32, usize)>> = BTreeMap::new();
    for edge in 0..topology.edge_count() {
        if !topology.is_boundary_edge(edge) {
            continue;
        }
        let corner = topology.edge_corners(edge)[0] as usize;
        let from = topology.corner_vertex(corner);
        let to = topology.corner_vertex(topology.next_corner(corner));
        outgoing.entry(to).or_default().push((from, edge));
    }
    let mut used = vec![false; topology.edge_count()];
    let mut loops = Vec::new();
    let starts: Vec<(u32, u32, usize)> = outgoing
        .iter()
        .flat_map(|(&v, list)| list.iter().map(move |&(to, e)| (v, to, e)))
        .collect();
    for (start, first, edge) in starts {
        if used[edge] {
            continue;
        }
        used[edge] = true;
        let mut vertices = vec![start];
        let mut current = first;
        let mut closed = false;
        for _ in 0..topology.edge_count() {
            if current == start {
                closed = true;
                break;
            }
            vertices.push(current);
            let next = outgoing
                .get(&current)
                .into_iter()
                .flatten()
                .find(|&&(_, e)| !used[e])
                .copied();
            let Some((to, e)) = next else { break };
            used[e] = true;
            current = to;
        }
        if closed {
            split_repeats(vertices, &mut loops);
        }
    }
    loops
}

/// Split a closed vertex loop wherever it revisits a vertex.
fn split_repeats(vertices: Vec<u32>, out: &mut Vec<Vec<u32>>) {
    let mut stack = vec![vertices];
    while let Some(vertices) = stack.pop() {
        let mut first_seen: BTreeMap<u32, usize> = BTreeMap::new();
        let mut repeat = None;
        for (k, &v) in vertices.iter().enumerate() {
            if let Some(&i) = first_seen.get(&v) {
                repeat = Some((i, k));
                break;
            }
            first_seen.insert(v, k);
        }
        match repeat {
            None => {
                if vertices.len() >= 3 {
                    out.push(vertices);
                }
            }
            Some((i, j)) => {
                let inner = vertices[i..j].to_vec();
                let outer: Vec<u32> = vertices[j..]
                    .iter()
                    .chain(&vertices[..i])
                    .copied()
                    .collect();
                stack.push(outer);
                stack.push(inner);
            }
        }
    }
}
