//! Loop operators: loop cut (Blender's Loop Cut and Slide, Ctrl+R) and
//! bridge edge loops (Blender's Bridge Edge Loops).
//!
//! Both are transactional `&mut self` operators built with
//! [`crate::MeshBuilder`]: on error the mesh is unchanged. Loop cut splits
//! ring edges with interpolated vertices and splits each ring quad inside
//! its own origin, so UVs, weights, seams and sharp flags carry over
//! exactly. Bridge faces have no origin face; their corners copy the
//! corners of the faces next to each loop edge (blended along the bridge
//! for intermediate rows), so UVs stay finite and meet the neighbouring
//! faces without a jump.
use crate::{
    CornerSource, Mesh, MeshBuilder, MeshSelection, MeshTopology, SelectMode,
    fill_ops::{
        Chain, GEOMETRY_LIMIT, corner_on_edge, edge_chains, run_corner_sources, run_normal,
        winding_votes,
    },
    select_ops::{EdgeRing, check_selection, edge_ring, find_edge, vertex_normal},
    topology::FxHashMap,
};
use anyhow::{Context, Result, ensure};
use glam::{DVec3, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Most cuts or bridge segments one operation may make.
const MAX_CUTS: u32 = 64;
/// Above this many (loop vertex x rotation) evaluations, bridge alignment
/// only tries rotations near the closest vertex pair.
const ALIGNMENT_LIMIT: usize = 4_000_000;

/// Options for [`Mesh::loop_cut`] (Blender's Loop Cut and Slide).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopCutOptions {
    /// Number of new edge loops, 1 to 64 (Blender's Number of Cuts).
    pub cuts: u32,
    /// Edge slide of the new loops, strictly between -1 and 1. Positive
    /// values move them towards the side of the picked edge's second vertex;
    /// at 0 they are evenly spaced.
    pub slide: f32,
    /// Moves the new vertices off their edges to follow the surface's
    /// curvature (Blender's Smoothness); 0 keeps them on the edges. Between
    /// -4 and 4.
    pub smoothness: f32,
    /// Keep a single loop the same distance from one side of the ring all the
    /// way around, however long the ring edges are (Blender's Even). `slide`
    /// then moves it across the length of the shortest ring edge. Ignored
    /// for several cuts.
    pub even: bool,
    /// With `even`, measure from the side of the picked edge's first vertex
    /// instead of its second (Blender's Flipped).
    pub flipped: bool,
}

impl Default for LoopCutOptions {
    fn default() -> Self {
        Self {
            cuts: 1,
            slide: 0.0,
            smoothness: 0.0,
            even: false,
            flipped: false,
        }
    }
}

/// What [`Mesh::loop_cut`] would do, from [`Mesh::loop_cut_preview`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoopCutPreview {
    /// The edges of the new loops, object space.
    pub loops: Vec<[Vec3; 2]>,
    /// The ring edges the loops cross.
    pub ring: Vec<[u32; 2]>,
    /// Ring edges where a loop stops at a face that is not a quad, with that
    /// face's number of corners.
    pub stops: Vec<([u32; 2], usize)>,
}

/// The ring a loop cut follows and where it puts its vertices.
struct LoopPlan {
    ring: EdgeRing,
    /// Each ring edge, all pointing the same way across the ring.
    orient: Vec<[u32; 2]>,
    /// Whether the ring turns over between a face's two ring edges.
    flipped: Vec<bool>,
    /// The new vertices on each ring edge, in the direction of `orient`: the
    /// position and how far along the edge it is.
    rows: Vec<Vec<(DVec3, f64)>>,
}

impl LoopPlan {
    fn new(
        mesh: &Mesh,
        topology: &MeshTopology,
        edge: [u32; 2],
        options: &LoopCutOptions,
    ) -> Result<Self> {
        ensure!(
            (1..=MAX_CUTS).contains(&options.cuts),
            "Number of cuts must be between 1 and {MAX_CUTS}"
        );
        ensure!(
            options.slide.is_finite() && options.slide.abs() < 1.0,
            "Slide must be between -1 and 1"
        );
        ensure!(
            options.smoothness.is_finite() && options.smoothness.abs() <= 4.0,
            "Smoothness must be between -4 and 4"
        );
        let start = find_edge(topology, edge)?;
        let ring = edge_ring(topology, start);
        ensure!(
            !ring.faces.is_empty(),
            "Loop cut needs a quad next to the picked edge"
        );
        let orient = ring_orientation(mesh, &ring, start, edge)?;
        let n = ring.edges.len();
        let flipped = (0..ring.faces.len())
            .map(|k| {
                let derived = propagate(&mesh.faces[ring.faces[k]], orient[k]);
                derived.is_some_and(|d| d != orient[(k + 1) % n])
            })
            .collect();
        let ends = |[a, b]: [u32; 2]| {
            (
                mesh.positions[a as usize].as_dvec3(),
                mesh.positions[b as usize].as_dvec3(),
            )
        };
        let cuts = options.cuts as usize;
        let slide = f64::from(options.slide);
        // How far an even loop stays from its side, of the shortest edge.
        let even = (options.even && cuts == 1).then(|| {
            let shortest = orient
                .iter()
                .map(|&edge| {
                    let (a, b) = ends(edge);
                    a.distance(b)
                })
                .fold(f64::INFINITY, f64::min);
            let towards = if options.flipped { 1.0 } else { -1.0 };
            shortest * (1.0 + towards * slide) * 0.5
        });
        let smooth = options.smoothness != 0.0;
        let mut normals: FxHashMap<u32, DVec3> = FxHashMap::default();
        if smooth {
            for &[a, b] in &orient {
                for v in [a, b] {
                    normals
                        .entry(v)
                        .or_insert_with(|| vertex_normal(mesh, topology, v));
                }
            }
        }
        let rows = orient
            .iter()
            .map(|&[a, b]| {
                let (pa, pb) = ends([a, b]);
                (1..=cuts)
                    .map(|j| {
                        let t = match even {
                            Some(distance) => {
                                let t = distance / pa.distance(pb);
                                if options.flipped { t } else { 1.0 - t }
                            }
                            None => (j as f64 + slide) / (cuts as f64 + 1.0),
                        };
                        let mut position = pa.lerp(pb, t);
                        if smooth {
                            let curve = hermite(pa, pb, normals[&a], normals[&b], t);
                            position += (curve - position) * f64::from(options.smoothness);
                        }
                        (position, t)
                    })
                    .collect()
            })
            .collect();
        Ok(Self {
            ring,
            orient,
            flipped,
            rows,
        })
    }
}

/// Which selected loops [`Mesh::bridge_edge_loops`] connects, after sorting
/// them along their spread (Blender's Connect Loops).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeConnect {
    /// Each loop to the next.
    #[default]
    Open,
    /// Each loop to the next, and the last back to the first.
    Closed,
    /// The first to the second, the third to the fourth, and so on.
    Pairs,
}

/// Options for [`Mesh::bridge_edge_loops`] (Blender's Bridge Edge Loops).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeOptions {
    /// Which loops to connect when more than two are selected.
    pub connect: BridgeConnect,
    /// Rows of faces between two loops, 1 to 64 (Blender's Number of Cuts
    /// plus one).
    pub segments: u32,
    /// Extra rotation of the second loop of each closed pair, in vertices,
    /// after automatic alignment (Blender's Twist).
    pub twist: i32,
    /// Run the second loop of each pair the other way.
    pub reverse: bool,
    /// Weld each loop's vertices onto the matching vertices of the next loop
    /// instead of making faces (Blender's Merge). Loops must have equal
    /// vertex counts.
    pub merge: bool,
    /// Where merged vertices end up: 0 at the first loop, 1 at the second
    /// (Blender's Merge Factor).
    pub merge_factor: f32,
}

impl Default for BridgeOptions {
    fn default() -> Self {
        Self {
            connect: BridgeConnect::Open,
            segments: 1,
            twist: 0,
            reverse: false,
            merge: false,
            merge_factor: 0.5,
        }
    }
}

/// One bridge face between two loops: the left and right side pairs
/// `(first-loop index, second-loop index)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Span {
    /// Both loops advance: a quad.
    Quad(usize, usize),
    /// Only the first loop advances: a triangle on the second's vertex.
    First(usize, usize),
    /// Only the second loop advances: a triangle on the first's vertex.
    Second(usize, usize),
}

impl Mesh {
    /// Insert edge loops across the edge ring through `edge` (Blender's Loop
    /// Cut and Slide, Ctrl+R). The ring is walked through quads from `edge`
    /// in both directions; each ring edge is split into `cuts + 1` parts at
    /// interpolated vertices and each ring quad into `cuts + 1` quads.
    /// Where the ring ends at a triangle, an n-gon, a non-manifold edge or
    /// the boundary, the cut ends on that edge and the face beyond gains the
    /// new vertices (it stays one valid polygon). Closed rings (around a
    /// cylinder or torus) give closed loops; a ring that turns over (a
    /// Moebius strip) is joined up consistently. `slide` moves the loops
    /// along the ring edges with one orientation for the whole ring, and
    /// `smoothness` bulges them to follow curvature. UVs and weights
    /// interpolate along the split edges, and seams and sharp flags continue
    /// onto the split pieces. Returns the new edge loops, flushed for edge
    /// mode. Fails, leaving the mesh unchanged, when the edge has no quad
    /// neighbour or the ring passes through one quad twice.
    pub fn loop_cut(&mut self, edge: [u32; 2], options: &LoopCutOptions) -> Result<MeshSelection> {
        self.validate()?;
        let topology = MeshTopology::new(self);
        let LoopPlan {
            ring,
            orient,
            flipped,
            rows,
        } = LoopPlan::new(self, &topology, edge, options)?;
        let cuts = options.cuts as usize;
        let n = ring.edges.len();
        let ring_faces: BTreeSet<usize> = ring.faces.iter().copied().collect();
        ensure!(
            ring_faces.len() == ring.faces.len(),
            "The edge ring passes through a quad twice; loop cut does not support it"
        );
        let ring_index: FxHashMap<usize, usize> = ring
            .edges
            .iter()
            .enumerate()
            .map(|(i, &e)| (e, i))
            .collect();
        for &face in &ring.faces {
            let on_ring = topology
                .face_edges(face)
                .iter()
                .filter(|&&e| ring_index.contains_key(&(e as usize)))
                .count();
            ensure!(
                on_ring == 2,
                "The edge ring touches itself; loop cut does not support it"
            );
        }
        ensure!(
            self.positions.len() + cuts * n <= GEOMETRY_LIMIT
                && self.faces.len() + cuts * ring.faces.len() <= GEOMETRY_LIMIT,
            "Loop cut would exceed the two million vertex/face limit"
        );
        let mut builder = MeshBuilder::from_source(self);
        let cut_vertices: Vec<Vec<u32>> = orient
            .iter()
            .zip(&rows)
            .map(|(&[a, b], row)| {
                row.iter()
                    .map(|&(position, t)| {
                        builder
                            .add_vertex(position.as_vec3(), &[(a, (1.0 - t) as f32), (b, t as f32)])
                    })
                    .collect()
            })
            .collect();
        let point = |i: usize, m: usize| -> u32 {
            if m == 0 {
                orient[i][0]
            } else if m == cuts + 1 {
                orient[i][1]
            } else {
                cut_vertices[i][m - 1]
            }
        };
        let mut loops = BTreeSet::new();
        for (k, &face) in ring.faces.iter().enumerate() {
            let next = (k + 1) % n;
            let q = |m: usize| {
                if flipped[k] {
                    point(next, cuts + 1 - m)
                } else {
                    point(next, m)
                }
            };
            let vertices = &self.faces[face];
            let [a, b] = orient[k];
            let forward = vertices
                .iter()
                .position(|&v| v == a)
                .is_some_and(|ka| vertices[(ka + 1) % 4] == b);
            for m in 0..=cuts {
                let quad = if forward {
                    vec![point(k, m), point(k, m + 1), q(m + 1), q(m)]
                } else {
                    vec![point(k, m + 1), point(k, m), q(m), q(m + 1)]
                };
                if m == 0 {
                    builder.set_face(face, quad, Some(face));
                } else {
                    builder.add_face(quad, Some(face));
                }
            }
            for m in 1..=cuts {
                loops.insert(crate::attributes::edge_key(point(k, m), q(m)));
            }
        }
        // Faces beyond the ring's ends (and extra faces on non-manifold ring
        // edges) gain the new vertices along their ring edges.
        let mut ends = BTreeSet::new();
        for &e in &ring.edges {
            ends.extend(topology.edge_faces(e).filter(|f| !ring_faces.contains(f)));
        }
        for face in ends {
            let vertices = &self.faces[face];
            let mut out = Vec::with_capacity(vertices.len() + cuts);
            for (k, &u) in vertices.iter().enumerate() {
                let w = vertices[(k + 1) % vertices.len()];
                out.push(u);
                let Some(&i) = topology.find_edge(u, w).and_then(|e| ring_index.get(&e)) else {
                    continue;
                };
                if u == orient[i][0] {
                    out.extend(cut_vertices[i].iter().copied());
                } else {
                    out.extend(cut_vertices[i].iter().rev().copied());
                }
            }
            ensure!(
                out.len() <= 4096,
                "Loop cut would give a face more than 4096 corners"
            );
            builder.set_face(face, out, Some(face));
        }
        let edited = builder
            .finish()
            .context("Loop cut would create invalid faces; try a smaller slide or smoothness")?;
        *self = edited;
        Ok(MeshSelection::from_edges(loops).flush(self, SelectMode::Edge))
    }

    /// Where [`Mesh::loop_cut`] would cut, without cutting: cheap enough for
    /// every pointer move over a dense mesh. `topology` must be this mesh's.
    /// The cut itself can still fail where it would create invalid faces.
    pub fn loop_cut_preview(
        &self,
        topology: &MeshTopology,
        edge: [u32; 2],
        options: &LoopCutOptions,
    ) -> Result<LoopCutPreview> {
        let LoopPlan {
            ring,
            flipped,
            rows,
            ..
        } = LoopPlan::new(self, topology, edge, options)?;
        let n = ring.edges.len();
        let cuts = options.cuts as usize;
        let mut loops = Vec::with_capacity(ring.faces.len() * cuts);
        for (k, &flipped) in flipped.iter().enumerate() {
            let next = &rows[(k + 1) % n];
            for (m, (position, _)) in rows[k].iter().enumerate() {
                let (across, _) = next[if flipped { cuts - 1 - m } else { m }];
                loops.push([position.as_vec3(), across.as_vec3()]);
            }
        }
        let mut stops = Vec::new();
        for &e in &ring.edges {
            for face in topology.edge_faces(e) {
                let corners = self.faces[face].len();
                if corners != 4 {
                    stops.push((topology.edge(e), corners));
                }
            }
        }
        Ok(LoopCutPreview {
            loops,
            ring: ring.edges.iter().map(|&e| topology.edge(e)).collect(),
            stops,
        })
    }

    /// Connect selected edge loops with faces (Blender's Bridge Edge Loops).
    /// The loops are the connected runs of selected edges (closed loops or
    /// open chains), or with faces selected, the outlines of the selected
    /// face regions, whose faces are then removed as in Blender. With more
    /// than two loops they are sorted along their spread and connected as
    /// `connect` says. Each pair is oriented to agree with the winding of
    /// the faces next to it (or by geometry when there are none), closed
    /// pairs are rotated to minimise the total length of the connecting
    /// edges, then `twist` and `reverse` apply. Loops with different vertex
    /// counts are matched by arc length, adding triangles where one loop has
    /// extra vertices. `segments` adds rows of faces in between. With
    /// `merge`, matching vertices are welded instead of bridged. Bridging
    /// two holes of a closed mesh gives a closed, consistently wound mesh.
    /// Returns the new faces (or the merged vertices), flushed.
    pub fn bridge_edge_loops(
        &mut self,
        selection: &MeshSelection,
        options: &BridgeOptions,
    ) -> Result<MeshSelection> {
        ensure!(
            (1..=MAX_CUTS).contains(&options.segments),
            "Segments must be between 1 and {MAX_CUTS}"
        );
        ensure!(
            options.merge_factor.is_finite() && (0.0..=1.0).contains(&options.merge_factor),
            "Merge factor must be between 0 and 1"
        );
        self.validate()?;
        let topology = MeshTopology::new(self);
        check_selection(self, &topology, selection)?;
        let region = &selection.faces;
        let edges: BTreeSet<[u32; 2]> = if !region.is_empty() {
            let mut edges = BTreeSet::new();
            for &face in region {
                for &e in topology.face_edges(face) {
                    let e = e as usize;
                    let total = topology.edge_face_count(e);
                    let inside = topology
                        .edge_faces(e)
                        .filter(|f| region.contains(f))
                        .count();
                    if total == 1 || inside < total {
                        edges.insert(topology.edge(e));
                    }
                }
            }
            edges
        } else if !selection.edges.is_empty() {
            selection.edges.clone()
        } else {
            MeshSelection::from_vertices(selection.vertices.iter().copied())
                .flush(self, SelectMode::Vertex)
                .edges
        };
        let mut chains = edge_chains(&edges)?;
        ensure!(chains.len() >= 2, "Select two or more edge loops to bridge");
        sort_loops(self, &mut chains);
        let pairs: Vec<(usize, usize)> = match options.connect {
            BridgeConnect::Open => (1..chains.len()).map(|i| (i - 1, i)).collect(),
            BridgeConnect::Closed => {
                let mut pairs: Vec<_> = (1..chains.len()).map(|i| (i - 1, i)).collect();
                if chains.len() > 2 {
                    pairs.push((chains.len() - 1, 0));
                }
                pairs
            }
            BridgeConnect::Pairs => {
                ensure!(
                    chains.len() % 2 == 0,
                    "Bridging loop pairs needs an even number of loops"
                );
                (0..chains.len() / 2).map(|i| (2 * i, 2 * i + 1)).collect()
            }
        };
        let skip = |face: usize| region.contains(&face);
        let mut oriented = Vec::with_capacity(pairs.len());
        for &(i, j) in &pairs {
            let (first, second) = (&chains[i], &chains[j]);
            ensure!(
                first.closed == second.closed,
                "Cannot bridge a closed loop with an open chain"
            );
            ensure!(
                first.vertices.len() >= 2 && second.vertices.len() >= 2,
                "Each loop to bridge needs at least one edge"
            );
            let (a, mut b) = orient_pair(self, &topology, first, second, &skip);
            if options.reverse {
                b.reverse();
            }
            if first.closed {
                let shift = best_rotation(self, &a, &b) as i64 + i64::from(options.twist);
                let len = b.len() as i64;
                b.rotate_left(shift.rem_euclid(len) as usize);
            }
            oriented.push((a, b, first.closed));
        }
        if options.merge {
            return self.merge_loops(region, &oriented, options.merge_factor);
        }
        let segments = options.segments as usize;
        let mut new_vertices = 0usize;
        let mut new_faces = 0usize;
        for (a, b, closed) in &oriented {
            let spans = if *closed {
                a.len().max(b.len())
            } else {
                a.len().max(b.len()) - 1
            };
            new_faces = new_faces.saturating_add(spans.saturating_mul(segments));
            new_vertices =
                new_vertices.saturating_add((spans + 1).saturating_mul(segments - 1) * 2);
        }
        ensure!(
            self.positions.len().saturating_add(new_vertices) <= GEOMETRY_LIMIT
                && self.faces.len().saturating_add(new_faces) <= GEOMETRY_LIMIT,
            "Bridge would exceed the two million vertex/face limit"
        );
        let mut builder = MeshBuilder::from_source(self);
        let mut created = Vec::new();
        for (a, b, closed) in &oriented {
            bridge_pair(
                self,
                &topology,
                &mut builder,
                a,
                b,
                *closed,
                segments,
                &skip,
                &mut created,
            );
        }
        let removed = region.len();
        if removed > 0 {
            let keep: Vec<bool> = (0..builder.face_count())
                .map(|f| !region.contains(&f))
                .collect();
            builder.retain_faces(&keep);
        }
        let mut edited = builder.finish_unchecked();
        if removed > 0 {
            // Drop vertices that only the removed faces used.
            let mut used_before = vec![false; self.positions.len()];
            for face in &self.faces {
                for &v in face {
                    used_before[v as usize] = true;
                }
            }
            let mut keep = vec![false; edited.positions.len()];
            for (v, slot) in keep.iter_mut().enumerate() {
                *slot = used_before.get(v).is_none_or(|&used| !used);
            }
            for face in &edited.faces {
                for &v in face {
                    keep[v as usize] = true;
                }
            }
            edited.compact_vertices(&keep);
        }
        edited.validate().context(
            "Bridge would create invalid faces; the loops may overlap (try merge, twist or reverse)",
        )?;
        *self = edited;
        let faces = created.into_iter().map(|f| f - removed);
        Ok(MeshSelection::from_faces(faces).flush(self, SelectMode::Face))
    }

    /// Weld each oriented pair's second loop onto its first.
    fn merge_loops(
        &mut self,
        region: &BTreeSet<usize>,
        oriented: &[(Vec<u32>, Vec<u32>, bool)],
        factor: f32,
    ) -> Result<MeshSelection> {
        let mut edited = self.clone();
        if !region.is_empty() {
            let keep: Vec<bool> = (0..edited.faces.len())
                .map(|f| !region.contains(&f))
                .collect();
            let mut index = 0;
            edited.faces.retain(|_| {
                index += 1;
                keep[index - 1]
            });
            if self.has_groups() {
                let mut index = 0;
                edited.groups.retain(|_| {
                    index += 1;
                    keep[index - 1]
                });
            } else {
                edited.groups.clear();
            }
            edited.retain_face_attributes(&keep);
            ensure!(!edited.faces.is_empty(), "Merging would remove every face");
        }
        let mut target: Vec<u32> = (0..edited.positions.len() as u32).collect();
        let mut merged = Vec::new();
        for (a, b, _) in oriented {
            ensure!(
                a.len() == b.len(),
                "Merging needs loops with the same number of vertices ({} and {})",
                a.len(),
                b.len()
            );
            for (&keep, &gone) in a.iter().zip(b) {
                let p = self.positions[keep as usize].lerp(self.positions[gone as usize], factor);
                edited.positions[keep as usize] = p;
                target[gone as usize] = keep;
                merged.push(keep);
            }
        }
        let map = edited.weld_vertices(&target)?;
        *self = edited;
        let vertices = merged.into_iter().filter_map(|v| map.vertex(v));
        Ok(MeshSelection::from_vertices(vertices.collect::<Vec<_>>())
            .flush(self, SelectMode::Vertex))
    }
}

/// For a quad `face` and its edge oriented `[a, b]`, the opposite edge
/// oriented so its first vertex is the one joined to `a`.
fn propagate(face: &[u32], [a, b]: [u32; 2]) -> Option<[u32; 2]> {
    if face.len() != 4 {
        return None;
    }
    let ka = face.iter().position(|&v| v == a)?;
    let kb = face.iter().position(|&v| v == b)?;
    let a_next = if face[(ka + 1) % 4] == b {
        face[(ka + 3) % 4]
    } else {
        face[(ka + 1) % 4]
    };
    let b_next = if face[(kb + 1) % 4] == a {
        face[(kb + 3) % 4]
    } else {
        face[(kb + 1) % 4]
    };
    Some([a_next, b_next])
}

/// Orient every ring edge consistently, starting from `edge` as given.
fn ring_orientation(
    mesh: &Mesh,
    ring: &EdgeRing,
    start: usize,
    edge: [u32; 2],
) -> Result<Vec<[u32; 2]>> {
    let n = ring.edges.len();
    let p = ring
        .edges
        .iter()
        .position(|&e| e == start)
        .context("The picked edge is not on its ring")?;
    let mut orient = vec![[u32::MAX; 2]; n];
    orient[p] = edge;
    let forward_steps = if ring.closed { n - 1 } else { n - 1 - p };
    for step in 0..forward_steps {
        let k = (p + step) % n;
        orient[(k + 1) % n] = propagate(&mesh.faces[ring.faces[k]], orient[k])
            .context("Edge ring walked through a face that is not a quad")?;
    }
    if !ring.closed {
        for k in (0..p).rev() {
            orient[k] = propagate(&mesh.faces[ring.faces[k]], orient[k + 1])
                .context("Edge ring walked through a face that is not a quad")?;
        }
    }
    Ok(orient)
}

/// Cubic Hermite curve from `a` to `b` whose end tangents lie in the
/// tangent planes of the vertex normals. Reduces to the straight edge on
/// flat surfaces.
fn hermite(a: DVec3, b: DVec3, na: DVec3, nb: DVec3, t: f64) -> DVec3 {
    let d = b - a;
    let length = d.length();
    let tangent = |n: DVec3| {
        let projected = d - n * d.dot(n);
        let scale = projected.length();
        if scale > length * 1.0e-9 {
            projected * (length / scale)
        } else {
            d
        }
    };
    let (ta, tb) = (tangent(na), tangent(nb));
    let (t2, t3) = (t * t, t * t * t);
    a * (2.0 * t3 - 3.0 * t2 + 1.0)
        + ta * (t3 - 2.0 * t2 + t)
        + b * (-2.0 * t3 + 3.0 * t2)
        + tb * (t3 - t2)
}

/// Order loops along their spread: by projection of their centres onto
/// the line through the two centres farthest apart.
fn sort_loops(mesh: &Mesh, chains: &mut [Chain]) {
    if chains.len() <= 2 {
        return;
    }
    let centre = |chain: &Chain| {
        chain
            .vertices
            .iter()
            .map(|&v| mesh.positions[v as usize].as_dvec3())
            .sum::<DVec3>()
            / chain.vertices.len().max(1) as f64
    };
    let centres: Vec<DVec3> = chains.iter().map(centre).collect();
    let (mut best, mut far) = ((0, 0), -1.0);
    for i in 0..centres.len() {
        for j in i + 1..centres.len() {
            let d = centres[i].distance_squared(centres[j]);
            if d > far {
                far = d;
                best = (i, j);
            }
        }
    }
    let axis = centres[best.1] - centres[best.0];
    let mut keyed: Vec<(f64, u32, Chain)> = chains
        .iter()
        .zip(&centres)
        .map(|(chain, c)| {
            (
                c.dot(axis),
                chain.vertices.iter().copied().min().unwrap_or(0),
                chain.clone(),
            )
        })
        .collect();
    keyed.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
    for (slot, (_, _, chain)) in chains.iter_mut().zip(keyed) {
        *slot = chain;
    }
}

/// Orient a pair of loops for bridging: the first runs the way its
/// neighbouring faces use its edges, the second the opposite way, so bridge
/// faces use every loop edge against its neighbour. Two outlines facing the
/// same way, one in front of the other, are the exception: no winding suits
/// both, so they pair up straight. Loops without neighbouring faces are oriented by geometry: closed loops so their
/// normals agree, open chains so their ends pair up shortest.
fn orient_pair(
    mesh: &Mesh,
    topology: &MeshTopology,
    first: &Chain,
    second: &Chain,
    skip: &dyn Fn(usize) -> bool,
) -> (Vec<u32>, Vec<u32>) {
    let closed = first.closed;
    let mut a = first.vertices.clone();
    let mut b = second.vertices.clone();
    let wa = winding_votes(topology, &a, closed, skip);
    let wb = winding_votes(topology, &b, closed, skip);
    if wa < 0 {
        a.reverse();
    }
    if wb > 0 {
        b.reverse();
    }
    if wa != 0 && wb != 0 {
        if closed && stacked_facing_the_same_way(mesh, &a, &b) {
            b.reverse();
        }
        return (a, b);
    }
    let position = |v: u32| mesh.positions[v as usize].as_dvec3();
    let agree = if closed {
        let (na, nb) = (
            run_normal(&mesh.positions, &a),
            run_normal(&mesh.positions, &b),
        );
        let dot = na.dot(nb);
        (dot.abs() > na.length() * nb.length() * 1.0e-3).then_some(dot > 0.0)
    } else {
        None
    };
    let agree = agree.unwrap_or_else(|| {
        let ends = |a: &[u32], b: &[u32]| {
            position(a[0]).distance(position(b[0]))
                + position(a[a.len() - 1]).distance(position(b[b.len() - 1]))
        };
        let reversed: Vec<u32> = b.iter().rev().copied().collect();
        if closed {
            rotation_cost(mesh, &a, &b, best_rotation(mesh, &a, &b))
                <= rotation_cost(mesh, &a, &reversed, best_rotation(mesh, &a, &reversed))
        } else {
            ends(&a, &b) <= ends(&a, &reversed)
        }
    });
    if !agree {
        if wb == 0 {
            b.reverse();
        } else {
            a.reverse();
        }
    }
    (a, b)
}

/// Whether closed loops `a` and `b`, oriented against each other's neighbours,
/// bound faces that look the same way along the line between the loops. Then
/// opposite directions would cross the walls between them. Loops side by side
/// in one surface look across that line instead, and are joined as holes.
fn stacked_facing_the_same_way(mesh: &Mesh, a: &[u32], b: &[u32]) -> bool {
    let centre = |run: &[u32]| {
        run.iter()
            .map(|&v| mesh.positions[v as usize].as_dvec3())
            .sum::<DVec3>()
            / run.len().max(1) as f64
    };
    let between = (centre(b) - centre(a)).normalize_or_zero();
    let along = |run: &[u32]| {
        run_normal(&mesh.positions, run)
            .normalize_or_zero()
            .dot(between)
    };
    // `b` runs against its own faces, so its normal is their opposite.
    let (first, second) = (along(a), -along(b));
    first * second > 0.0 && first.abs().min(second.abs()) > 0.5
}

/// Squared distance between the loops when `b` is rotated left by `shift`,
/// pairing vertices by index proportion.
fn rotation_cost(mesh: &Mesh, a: &[u32], b: &[u32], shift: usize) -> f64 {
    let (n, m) = (a.len(), b.len());
    (0..n)
        .map(|k| {
            let j = (shift + (k * m + n / 2) / n) % m;
            mesh.positions[a[k] as usize]
                .as_dvec3()
                .distance_squared(mesh.positions[b[j] as usize].as_dvec3())
        })
        .sum()
}

/// The rotation of closed loop `b` that best matches closed loop `a`
/// (lowest total squared distance; ties to the smaller rotation). Large
/// loops only try rotations near the vertex closest to `a[0]`.
fn best_rotation(mesh: &Mesh, a: &[u32], b: &[u32]) -> usize {
    let m = b.len();
    if m == 0 || a.is_empty() {
        return 0;
    }
    let candidates: Vec<usize> = if a.len().saturating_mul(m) <= ALIGNMENT_LIMIT {
        (0..m).collect()
    } else {
        let first = mesh.positions[a[0] as usize].as_dvec3();
        let nearest = (0..m)
            .min_by(|&x, &y| {
                let dx = first.distance_squared(mesh.positions[b[x] as usize].as_dvec3());
                let dy = first.distance_squared(mesh.positions[b[y] as usize].as_dvec3());
                dx.total_cmp(&dy).then(x.cmp(&y))
            })
            .unwrap_or(0);
        (0..=64).map(|d| (nearest + m * 64 + d - 32) % m).collect()
    };
    candidates
        .into_iter()
        .map(|s| (s, rotation_cost(mesh, a, b, s)))
        .min_by(|x, y| x.1.total_cmp(&y.1).then(x.0.cmp(&y.0)))
        .map_or(0, |(s, _)| s)
}

/// Normalised cumulative arc length at each vertex of a run (and, for a
/// closed run, at the return to its first vertex).
fn arc_parameters(mesh: &Mesh, vertices: &[u32], closed: bool) -> Vec<f64> {
    let n = vertices.len();
    let steps = if closed { n } else { n - 1 };
    let mut params = Vec::with_capacity(steps + 1);
    let mut total = 0.0;
    params.push(0.0);
    for k in 0..steps {
        total += mesh.positions[vertices[k] as usize]
            .as_dvec3()
            .distance(mesh.positions[vertices[(k + 1) % n] as usize].as_dvec3());
        params.push(total);
    }
    if total > 0.0 && total.is_finite() {
        params.iter_mut().for_each(|p| *p /= total);
    } else {
        let steps = steps.max(1) as f64;
        params
            .iter_mut()
            .enumerate()
            .for_each(|(k, p)| *p = k as f64 / steps);
    }
    params
}

/// Match two runs span by span: quads where both advance, triangles where
/// the run with more edges advances alone, chosen by arc length.
fn zip_spans(first: &[f64], second: &[f64]) -> Vec<Span> {
    let (na, nb) = (first.len() - 1, second.len() - 1);
    let mut spans = Vec::with_capacity(na.max(nb));
    let (mut i, mut j) = (0, 0);
    while i < na || j < nb {
        let (left_a, left_b) = (na - i, nb - j);
        let span = if left_b == 0 {
            Span::First(i, j)
        } else if left_a == 0 {
            Span::Second(i, j)
        } else if left_a == left_b {
            Span::Quad(i, j)
        } else if left_a > left_b {
            if (first[i + 1] - second[j]).abs() < (first[i + 1] - second[j + 1]).abs() {
                Span::First(i, j)
            } else {
                Span::Quad(i, j)
            }
        } else if (second[j + 1] - first[i]).abs() < (second[j + 1] - first[i + 1]).abs() {
            Span::Second(i, j)
        } else {
            Span::Quad(i, j)
        };
        match span {
            Span::Quad(..) => {
                i += 1;
                j += 1;
            }
            Span::First(..) => i += 1,
            Span::Second(..) => j += 1,
        }
        spans.push(span);
    }
    spans
}

fn blend(a: &[CornerSource], b: &[CornerSource], t: f32) -> Vec<CornerSource> {
    a.iter()
        .map(|&(f, c, w)| (f, c, w * (1.0 - t)))
        .chain(b.iter().map(|&(f, c, w)| (f, c, w * t)))
        .filter(|&(_, _, w)| w != 0.0)
        .collect()
}

/// Add the faces bridging oriented runs `a` and `b` to `builder`.
#[allow(clippy::too_many_arguments)]
fn bridge_pair(
    mesh: &Mesh,
    topology: &MeshTopology,
    builder: &mut MeshBuilder,
    a: &[u32],
    b: &[u32],
    closed: bool,
    segments: usize,
    skip: &dyn Fn(usize) -> bool,
    created: &mut Vec<usize>,
) {
    let (n, m) = (a.len(), b.len());
    let spans = if n == m {
        let count = if closed { n } else { n - 1 };
        (0..count).map(|k| Span::Quad(k, k)).collect()
    } else {
        zip_spans(
            &arc_parameters(mesh, a, closed),
            &arc_parameters(mesh, b, closed),
        )
    };
    let run_a = run_corner_sources(topology, a, closed, skip);
    let run_b = run_corner_sources(topology, b, closed, skip);
    // Corner source at run vertex `k` for a face along run edge `k`-`other`.
    let source = |run: &[u32], fallback: &[Vec<CornerSource>], k: usize, other: Option<usize>| {
        other
            .and_then(|o| corner_on_edge(topology, run[k], run[o], skip))
            .map(|c| vec![c])
            .unwrap_or_else(|| fallback[k].clone())
    };
    let mut rails: FxHashMap<(usize, usize), Vec<u32>> = FxHashMap::default();
    let mut rail = |builder: &mut MeshBuilder, i: usize, j: usize| -> Vec<u32> {
        let (i, j) = (i % n, j % m);
        rails
            .entry((i, j))
            .or_insert_with(|| {
                let (va, vb) = (a[i], b[j]);
                let mut column = vec![va];
                for r in 1..segments {
                    let t = r as f32 / segments as f32;
                    let p = mesh.positions[va as usize].lerp(mesh.positions[vb as usize], t);
                    column.push(builder.add_vertex(p, &[(va, 1.0 - t), (vb, t)]));
                }
                column.push(vb);
                column
            })
            .clone()
    };
    for span in spans {
        let ((li, lj), (ri, rj)) = match span {
            Span::Quad(i, j) => ((i, j), (i + 1, j + 1)),
            Span::First(i, j) => ((i, j), (i + 1, j)),
            Span::Second(i, j) => ((i, j), (i, j + 1)),
        };
        let left = rail(builder, li, lj);
        let right = rail(builder, ri, rj);
        let a_moves = li != ri;
        let b_moves = lj != rj;
        let (lsa, rsa) = if a_moves {
            (
                source(a, &run_a, li % n, Some(ri % n)),
                source(a, &run_a, ri % n, Some(li % n)),
            )
        } else {
            let s = source(a, &run_a, li % n, None);
            (s.clone(), s)
        };
        let (lsb, rsb) = if b_moves {
            (
                source(b, &run_b, lj % m, Some(rj % m)),
                source(b, &run_b, rj % m, Some(lj % m)),
            )
        } else {
            let s = source(b, &run_b, lj % m, None);
            (s.clone(), s)
        };
        for r in 0..segments {
            let (t0, t1) = (r as f32 / segments as f32, (r + 1) as f32 / segments as f32);
            let mut vertices = vec![right[r], left[r], left[r + 1], right[r + 1]];
            let mut corners = vec![
                blend(&rsa, &rsb, t0),
                blend(&lsa, &lsb, t0),
                blend(&lsa, &lsb, t1),
                blend(&rsa, &rsb, t1),
            ];
            let mut k = 0;
            while k < vertices.len() && vertices.len() > 3 {
                if vertices[k] == vertices[(k + 1) % vertices.len()] {
                    vertices.remove(k);
                    corners.remove(k);
                } else {
                    k += 1;
                }
            }
            created.push(builder.add_face_with_corners(vertices, None, &corners));
        }
    }
}
