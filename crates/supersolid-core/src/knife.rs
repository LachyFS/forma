//! Knife and Bisect: cut faces along a drawn path or along a plane.
//!
//! - [`Mesh::knife_cut`] projects a polyline along a view direction and
//!   splits every face the path crosses (Blender: the Knife tool, K). It
//!   returns the new edges.
//! - [`Mesh::bisect`] splits faces along a plane and can remove either side
//!   and cap the opening (Blender: Mesh > Bisect).
//!
//! Both build the result with [`MeshBuilder`], so UVs, weights, seams, sharp
//! edges and face groups carry over. New points on edges interpolate the
//! edge, and new points inside faces use mean value coordinates, so linear
//! UV layouts are reproduced exactly. Both are transactional: an error leaves
//! the mesh unchanged.
use crate::merge_ops::{
    COORDINATE_LIMIT, check_selection, compact_after_edit, ensure_budget, valid_polygon,
};
use crate::{
    FxHashMap, Mesh, MeshBuilder, MeshSelection, Vec2, Vec3, edge_key, mean_value_weights,
    mesh::polygon_normal,
};
use anyhow::{Context, Result, bail, ensure};
use glam::{DVec2, DVec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::collections::hash_map::Entry;

/// Most polyline points [`Mesh::knife_cut`] accepts.
const MAX_KNIFE_POINTS: usize = 10_000;
/// Most edge-segment intersection tests, or occlusion triangle tests, one
/// knife cut may run.
const MAX_KNIFE_WORK: usize = 200_000_000;
/// Crossings within this fraction of an edge from one of its ends snap to
/// that vertex.
const SNAP: f64 = 1.0e-5;
/// Crossings of one edge closer than this (as a fraction of the edge) share
/// one new vertex.
const MERGE: f64 = 1.0e-6;
/// Largest outline, holes bridged in, that a bisect cap is triangulated from.
const MAX_CAP_TRIANGULATION: usize = 4096;

/// A bisect cap face: its vertex loop, the source face it takes its group
/// from, and its corner UVs.
type Cap = (Vec<u32>, usize, Vec<Vec2>);

/// An outer cut outline with its source face, area and the holes inside it.
struct Outline {
    vertices: Vec<u32>,
    origin: usize,
    area: f64,
    holes: Vec<Vec<u32>>,
}

/// Options for [`Mesh::knife_cut`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KnifeOptions {
    /// Cut every face under the path, including back faces and faces hidden
    /// behind others (Blender: Cut Through). When `false`, only front faces
    /// whose cut is not hidden by other faces are cut. Default `false`.
    pub cut_through: bool,
    /// Cut only the selected faces (Blender: Only Selected). Default `false`.
    pub only_selected: bool,
    /// Where the viewer stands, in object space, when the path was drawn in a
    /// perspective view. `None` projects orthographically. Default `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eye: Option<Vec3>,
}

/// Options for [`Mesh::bisect`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BisectOptions {
    /// Remove the cut faces behind the plane, on the side opposite the plane
    /// normal (Blender: Clear Inner). Default `false`.
    pub clear_inner: bool,
    /// Remove the cut faces in front of the plane, on the side the plane
    /// normal points to (Blender: Clear Outer). Default `false`.
    pub clear_outer: bool,
    /// Cap each closed outline the clearing opens with a face that points
    /// away from the kept side (Blender: Fill). Needs exactly one of
    /// `clear_inner` and `clear_outer`. Default `false`.
    pub fill: bool,
    /// Vertices this close to the plane count as on it: they are not split
    /// off and become part of the cut (Blender: Axis Threshold). Default
    /// 0.0001.
    pub threshold: f32,
}

impl Default for BisectOptions {
    fn default() -> Self {
        Self {
            clear_inner: false,
            clear_outer: false,
            fill: false,
            threshold: 1.0e-4,
        }
    }
}

impl Mesh {
    /// Blender's Knife tool: cut faces along `polyline` (object space),
    /// projected along `view_direction` as an orthographic view would see
    /// it, or from [`KnifeOptions::eye`] as a perspective view would (then
    /// `view_direction` is the normal of the image plane, pointing away from
    /// the viewer). Each face is split where the path crosses it from edge to edge;
    /// polyline points inside a face become new vertices on the face.
    /// Neighbouring faces get the new edge vertices too, so the mesh stays
    /// connected. A polyline whose last point equals its first is closed.
    ///
    /// Without [`KnifeOptions::cut_through`], faces seen edge-on or from
    /// behind are not cut, and neither is a part of the path hidden behind
    /// other faces (tested at the middle of each piece). With
    /// [`KnifeOptions::only_selected`], only `selection.faces` are cut;
    /// otherwise `selection` is ignored.
    ///
    /// Returns the new edges, flushed (faces enclosed by new edges are
    /// selected too). Ends of the path inside a face are dropped, as Blender
    /// does when the cut is confirmed. Fails without changing the mesh when
    /// the path cuts nothing, crosses itself inside a face, or the inputs are
    /// invalid or too large.
    pub fn knife_cut(
        &mut self,
        selection: &MeshSelection,
        polyline: &[Vec3],
        view_direction: Vec3,
        options: &KnifeOptions,
    ) -> Result<MeshSelection> {
        ensure!(
            (2..=MAX_KNIFE_POINTS).contains(&polyline.len()),
            "The knife path needs 2 to {MAX_KNIFE_POINTS} points"
        );
        ensure!(
            polyline
                .iter()
                .all(|p| p.is_finite() && p.abs().max_element() <= COORDINATE_LIMIT),
            "The knife path contains a non-finite or out-of-range point"
        );
        ensure!(
            view_direction.is_finite() && view_direction.length_squared() > 1.0e-20,
            "The knife view direction must be a non-zero vector"
        );
        self.validate()?;
        check_selection(self, selection)?;
        ensure!(
            !options.only_selected || !selection.faces.is_empty(),
            "Select faces to cut, or turn off Only Selected"
        );
        ensure!(
            options
                .eye
                .is_none_or(|eye| eye.is_finite() && eye.abs().max_element() <= COORDINATE_LIMIT),
            "The knife viewpoint must be finite and in range"
        );
        let view = View::new(view_direction, options.eye, polyline)?;
        let flat: Vec<DVec2> = self.positions.iter().map(|&p| view.project(p)).collect();
        let mut drawn: Vec<DVec2> = polyline.iter().map(|&p| view.project(p)).collect();
        snap_to_vertices(&mut drawn, &flat, &self.faces);
        let path = Path::new(drawn)?;
        let (path_low, path_high) = bounds(&path.points);

        let mut hits: FxHashMap<[u32; 2], EdgeHits> = FxHashMap::default();
        let mut work = 0usize;
        let mut occluders =
            (!options.cut_through).then(|| Occluders::new(self, &flat, &path, &view));
        let mut pieces: Vec<(usize, Vec<CutPoint>)> = Vec::new();
        for f in 0..self.faces.len() {
            if options.only_selected && !selection.faces.contains(&f) {
                continue;
            }
            let face = &self.faces[f];
            let plane = FacePlane::new(self, f);
            let facing = plane.normal.dot(view.toward(plane.centre));
            if plane.normal == DVec3::ZERO
                || facing.abs() < 1.0e-6
                || (!options.cut_through && facing > 0.0)
            {
                continue;
            }
            let polygon = view.outline(self, face, &flat);
            if polygon.len() < 3 {
                continue;
            }
            let (low, high) = bounds(&polygon);
            if high.cmplt(path_low).any() || low.cmpgt(path_high).any() {
                continue;
            }
            let margin = 1.0e-9 * (high - low).length();
            let mut events = Vec::new();
            for k in 0..face.len() {
                let key = edge_key(face[k], face[(k + 1) % face.len()]);
                let known = match hits.entry(key) {
                    Entry::Occupied(slot) => slot.into_mut(),
                    Entry::Vacant(slot) => {
                        work += path.segments();
                        ensure!(
                            work <= MAX_KNIFE_WORK,
                            "The knife path is too long for this mesh"
                        );
                        slot.insert(edge_hits(&path, key, view.edge(self, key, &flat)))
                    }
                };
                events.extend(known.events.iter().copied());
            }
            for j in path.bend_points() {
                if strictly_inside(&polygon, path.points[j], margin) {
                    events.push(Event {
                        sigma: j as f64,
                        point: CutPoint::Bend(j),
                    });
                }
            }
            if events.is_empty() {
                continue;
            }
            events.sort_by(|a, b| a.sigma.total_cmp(&b.sigma));
            events.dedup_by(|later, earlier| {
                later.point == earlier.point && (later.sigma - earlier.sigma).abs() < 1.0e-9
            });
            if path.closed {
                let Some(first) = events.iter().position(|e| e.point.on_boundary()) else {
                    continue;
                };
                let total = path.segments() as f64;
                let mut rotated = events[first..].to_vec();
                rotated.extend(events[..first].iter().map(|e| Event {
                    sigma: e.sigma + total,
                    ..*e
                }));
                rotated.push(Event {
                    sigma: events[first].sigma + total,
                    ..events[first]
                });
                events = rotated;
            }
            let inside = |a: &Event, b: &Event| {
                b.sigma - a.sigma > 1.0e-12
                    && strictly_inside(&polygon, path.at(0.5 * (a.sigma + b.sigma)), margin)
            };
            let mut chain: Option<Vec<Event>> = None;
            for i in 0..events.len() {
                let event = events[i];
                let gap = i > 0 && inside(&events[i - 1], &event);
                if !event.point.on_boundary() {
                    match chain.as_mut() {
                        Some(open) if gap => open.push(event),
                        _ => chain = None,
                    }
                    continue;
                }
                if let Some(mut open) = chain.take()
                    && gap
                    && open[0].point != event.point
                {
                    open.push(event);
                    let visible = match occluders.as_mut() {
                        Some(occluders) => {
                            let middle = path.at(0.5 * (open[0].sigma + open[1].sigma));
                            !occluders.hides(view.lift(middle, &plane), middle, f)?
                        }
                        None => true,
                    };
                    if visible {
                        pieces.push((f, open.iter().map(|e| e.point).collect()));
                    }
                }
                chain = Some(vec![event]);
            }
        }
        ensure!(
            !pieces.is_empty(),
            if options.cut_through {
                "The knife path does not cross any face from edge to edge"
            } else {
                "The knife path does not cross any visible face from edge to edge"
            }
        );

        let bends: usize = pieces.iter().map(|(_, points)| points.len() - 2).sum();
        let crossings: BTreeSet<([u32; 2], usize)> = pieces
            .iter()
            .flat_map(|(_, points)| points.iter())
            .filter_map(|point| match *point {
                CutPoint::Edge(key, index) => Some((key, index)),
                _ => None,
            })
            .collect();
        ensure_budget(
            self.positions.len() + crossings.len() + bends,
            self.faces.len() + pieces.len(),
        )?;
        let mut builder = MeshBuilder::from_source(self);
        let mut crossing_vertex: FxHashMap<([u32; 2], usize), u32> = FxHashMap::default();
        let mut inserted: FxHashMap<[u32; 2], Vec<(f64, u32)>> = FxHashMap::default();
        for &(key, index) in &crossings {
            let crossed = &hits[&key];
            let t = crossed.edge.parameter(crossed.ts[index]);
            let [a, b] = key;
            let position = self.positions[a as usize].lerp(self.positions[b as usize], t as f32);
            let vertex = builder.add_vertex(position, &[(a, (1.0 - t) as f32), (b, t as f32)]);
            crossing_vertex.insert((key, index), vertex);
            inserted.entry(key).or_default().push((t, vertex));
        }
        for list in inserted.values_mut() {
            list.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let mut chains: FxHashMap<usize, Vec<Vec<u32>>> = FxHashMap::default();
        let mut new_edges = BTreeSet::new();
        for (f, points) in &pieces {
            let plane = FacePlane::new(self, *f);
            let corners: Vec<Vec3> = self.faces[*f]
                .iter()
                .map(|&v| self.positions[v as usize])
                .collect();
            let mut chain = Vec::with_capacity(points.len());
            for point in points {
                let vertex = match *point {
                    CutPoint::Vertex(v) => v,
                    CutPoint::Edge(key, index) => crossing_vertex[&(key, index)],
                    CutPoint::Bend(j) => {
                        let position = view.lift(path.points[j], &plane).as_vec3();
                        ensure!(
                            position.is_finite()
                                && position.abs().max_element() <= COORDINATE_LIMIT,
                            "The knife path meets face {f} out of the coordinate range"
                        );
                        let mix: Vec<(u32, f32)> = self.faces[*f]
                            .iter()
                            .copied()
                            .zip(mean_value_weights(&corners, position))
                            .collect();
                        builder.add_vertex(position, &mix)
                    }
                };
                chain.push(vertex);
            }
            for pair in chain.windows(2) {
                new_edges.insert(edge_key(pair[0], pair[1]));
            }
            chains.entry(*f).or_default().push(chain);
        }
        for (f, face) in self.faces.iter().enumerate() {
            let ring = ring_with_insertions(face, &inserted);
            let Some(cuts) = chains.get(&f) else {
                if ring.len() != face.len() {
                    builder.set_face_interpolated(f, ring, f);
                }
                continue;
            };
            let mut parts = vec![ring];
            // A perspective image of a face that reaches behind the viewer is
            // no polygon, so split it in its own plane.
            let own = view
                .eye
                .map(|_| View::along(FacePlane::new(self, f).normal));
            let flatten = own.as_ref().unwrap_or(&view);
            for chain in cuts {
                let positions = builder.positions();
                let split = split_polygon(&mut parts, chain, positions, |v| {
                    flatten.project(positions[v as usize])
                });
                ensure!(
                    split,
                    "The knife path crosses itself or an earlier cut inside face {f}"
                );
            }
            let mut parts = parts.into_iter();
            if let Some(first) = parts.next() {
                builder.set_face_interpolated(f, first, f);
            }
            for part in parts {
                builder.add_face_interpolated(part, f);
            }
        }
        let output = builder.finish()?;
        *self = output;
        Ok(MeshSelection::from_edges(new_edges).flush_from_edges(self))
    }

    /// Blender's Bisect: split faces along the plane through `plane_point`
    /// with normal `plane_normal`, and optionally remove one or both sides
    /// and cap the opening. `selection.faces` limits the cut (an empty
    /// selection cuts the whole mesh). Edges of the selected faces that
    /// cross the plane get a new vertex, shared with every face on that
    /// edge; faces on both sides are split along the plane, concave ones
    /// into as many pieces as needed.
    ///
    /// [`BisectOptions::fill`] caps each closed outline the clearing opens.
    /// A cap is one n-gon when the outline is a simple polygon, and
    /// ear-clipped triangles when it has holes (a torus cut across its
    /// hole) or is not a valid n-gon. Caps face away from the kept side and
    /// get planar UVs scaled into the unit square. Open outlines are left
    /// open.
    ///
    /// Returns the cut edges (edges of the kept, selected faces that lie on
    /// the plane) and the caps, flushed down. Fails without changing the
    /// mesh for an invalid plane or threshold, a plane that misses the
    /// selected faces, a cut that would remove every face, `fill` without
    /// exactly one side cleared, or an outline that touches itself at a
    /// vertex when filling.
    pub fn bisect(
        &mut self,
        selection: &MeshSelection,
        plane_point: Vec3,
        plane_normal: Vec3,
        options: &BisectOptions,
    ) -> Result<MeshSelection> {
        ensure!(
            plane_point.is_finite() && plane_point.abs().max_element() <= COORDINATE_LIMIT,
            "The bisect plane point must be finite and in range"
        );
        ensure!(
            plane_normal.is_finite() && plane_normal.length_squared() > 1.0e-20,
            "The bisect plane normal must be a non-zero vector"
        );
        ensure!(
            options.threshold.is_finite()
                && options.threshold >= 0.0
                && options.threshold <= COORDINATE_LIMIT,
            "The bisect threshold must be finite and not negative"
        );
        ensure!(
            !options.fill || options.clear_inner != options.clear_outer,
            "Fill needs exactly one of Clear Inner and Clear Outer"
        );
        self.validate()?;
        check_selection(self, selection)?;
        let face_count = self.faces.len();
        let scope: Vec<bool> = if selection.is_empty() {
            vec![true; face_count]
        } else {
            ensure!(
                !selection.faces.is_empty(),
                "Select faces to bisect, or pass an empty selection to bisect the whole mesh"
            );
            let mut scope = vec![false; face_count];
            for &f in &selection.faces {
                scope[f] = true;
            }
            scope
        };
        let normal = plane_normal.as_dvec3().normalize();
        let origin = plane_point.as_dvec3();
        let threshold = f64::from(options.threshold);
        let distance: Vec<f64> = self
            .positions
            .iter()
            .map(|p| normal.dot(p.as_dvec3() - origin))
            .collect();
        let side: Vec<i8> = distance
            .iter()
            .map(|&d| {
                if d > threshold {
                    1
                } else if d < -threshold {
                    -1
                } else {
                    0
                }
            })
            .collect();
        let vertex_side = |v: u32| side.get(v as usize).copied().unwrap_or(0);

        let mut crossings = BTreeSet::new();
        let mut zeros = 0;
        for (f, face) in self.faces.iter().enumerate() {
            if !scope[f] {
                continue;
            }
            for (k, &a) in face.iter().enumerate() {
                let b = face[(k + 1) % face.len()];
                if vertex_side(a) * vertex_side(b) < 0 {
                    crossings.insert(edge_key(a, b));
                }
                zeros += usize::from(vertex_side(a) == 0);
            }
        }
        ensure_budget(
            self.positions.len() + crossings.len(),
            face_count + 2 * (crossings.len() + zeros),
        )?;
        let mut builder = MeshBuilder::from_source(self);
        let mut on_plane: Vec<bool> = side.iter().map(|&s| s == 0).collect();
        let mut inserted: FxHashMap<[u32; 2], Vec<(f64, u32)>> = FxHashMap::default();
        for &[a, b] in &crossings {
            let (da, db) = (distance[a as usize], distance[b as usize]);
            let t = (da / (da - db)).clamp(0.0, 1.0);
            let vertex = builder.lerp_vertex(a, b, t as f32);
            on_plane.push(true);
            inserted.insert([a, b], vec![(t, vertex)]);
        }

        let mut face_source: Vec<usize> = (0..face_count).collect();
        let mut face_side: Vec<i8> = vec![0; face_count];
        let mut face_scope = scope.clone();
        let mut splits = 0;
        for (f, face) in self.faces.iter().enumerate() {
            let ring = ring_with_insertions(face, &inserted);
            let positive = ring.iter().any(|&v| vertex_side(v) > 0);
            let negative = ring.iter().any(|&v| vertex_side(v) < 0);
            if !(scope[f] && positive && negative) {
                if ring.len() != face.len() {
                    builder.set_face_interpolated(f, ring, f);
                }
                face_side[f] = if positive {
                    1
                } else if negative {
                    -1
                } else {
                    0
                };
                continue;
            }
            let face_normal = polygon_normal(&self.positions, face).as_dvec3();
            let parts = split_by_plane(builder.positions(), &ring, &on_plane, face_normal, normal)
                .with_context(|| format!("Face {f} could not be split along the plane"))?;
            splits += 1;
            for (k, part) in parts.into_iter().enumerate() {
                let positive = part.iter().any(|&v| vertex_side(v) > 0);
                let negative = part.iter().any(|&v| vertex_side(v) < 0);
                ensure!(
                    !(positive && negative),
                    "Face {f} could not be split along the plane"
                );
                let part_side = i8::from(positive) - i8::from(negative);
                if k == 0 {
                    builder.set_face_interpolated(f, part, f);
                    face_side[f] = part_side;
                } else {
                    builder.add_face_interpolated(part, f);
                    face_source.push(f);
                    face_side.push(part_side);
                    face_scope.push(true);
                }
            }
        }

        let keep: Vec<bool> = (0..builder.face_count())
            .map(|i| {
                !(face_scope[i]
                    && ((face_side[i] < 0 && options.clear_inner)
                        || (face_side[i] > 0 && options.clear_outer)))
            })
            .collect();
        let removed = keep.iter().filter(|&&k| !k).count();
        ensure!(
            removed < keep.len(),
            "Bisecting would remove every face of the mesh"
        );
        let mut uses: FxHashMap<[u32; 2], [u32; 2]> = FxHashMap::default();
        let mut cut_edges = BTreeSet::new();
        for (i, face) in builder.faces().iter().enumerate() {
            for (k, &a) in face.iter().enumerate() {
                let b = face[(k + 1) % face.len()];
                let count = uses.entry(edge_key(a, b)).or_default();
                count[0] += 1;
                if keep[i] {
                    count[1] += 1;
                    if face_scope[i] && on_plane[a as usize] && on_plane[b as usize] {
                        cut_edges.insert(edge_key(a, b));
                    }
                }
            }
        }
        ensure!(
            splits > 0 || removed > 0 || !cut_edges.is_empty(),
            "The plane does not cut the selected faces"
        );

        let caps = if options.fill {
            let cap_normal = if options.clear_outer { normal } else { -normal };
            cap_outlines(&builder, &keep, &uses, &on_plane, &face_source, cap_normal)?
        } else {
            Vec::new()
        };
        builder.retain_faces(&keep);
        let mut cap_faces = Vec::with_capacity(caps.len());
        for (polygon, origin, uvs) in caps {
            let face = builder.add_face_with_corners(polygon, Some(origin), &[]);
            cap_faces.push((face, uvs));
        }
        let mut output = builder.finish_unchecked();
        for map in &mut output.attributes.uv_maps {
            for (face, uvs) in &cap_faces {
                map.uvs[*face].clone_from(uvs);
            }
        }
        let remap = compact_after_edit(&mut output, self, |_| false);
        output.validate()?;
        let edges = cut_edges
            .iter()
            .map(|&[a, b]| edge_key(remap[a as usize], remap[b as usize]));
        let mut result = MeshSelection::from_edges(edges);
        result.faces = cap_faces.iter().map(|&(face, _)| face).collect();
        *self = output;
        Ok(result.flush_down(self))
    }
}

/// The screen the path was drawn on: an orthographic projection along
/// `direction`, or a perspective one from `eye`.
struct View {
    direction: DVec3,
    u: DVec3,
    v: DVec3,
    eye: Option<DVec3>,
    /// Smallest depth in front of the eye that still has an image. Everything
    /// drawn on lies well beyond it.
    near: f64,
}

/// An edge as drawn: the part in front of the viewer.
struct ScreenEdge {
    a: DVec2,
    b: DVec2,
    /// Where `a` and `b` lie along the whole edge.
    span: [f64; 2],
    depths: [f64; 2],
}

impl ScreenEdge {
    /// The position along the whole edge that is drawn at `t` between `a` and
    /// `b`: perspective makes the nearer half look longer.
    fn parameter(&self, t: f64) -> f64 {
        let [da, db] = self.depths;
        if da == db && self.span == [0.0, 1.0] {
            return t;
        }
        let along = t * da / ((1.0 - t) * db + t * da);
        self.span[0] + (self.span[1] - self.span[0]) * along
    }
}

impl View {
    fn new(direction: Vec3, eye: Option<Vec3>, path: &[Vec3]) -> Result<Self> {
        let mut view = Self::along(direction.as_dvec3().normalize());
        view.eye = eye.map(|eye| eye.as_dvec3());
        if view.eye.is_some() {
            let nearest = path
                .iter()
                .map(|&p| view.depth(p.as_dvec3()))
                .fold(f64::INFINITY, f64::min);
            ensure!(
                nearest > 0.0,
                "The knife path passes behind the point of view"
            );
            view.near = nearest * 1.0e-3;
        }
        Ok(view)
    }

    /// Orthographic, along the unit vector `direction`.
    fn along(direction: DVec3) -> Self {
        let u = direction.any_orthonormal_vector();
        let v = direction.cross(u);
        Self {
            direction,
            u,
            v,
            eye: None,
            near: 0.0,
        }
    }

    /// Distance in front of the viewer, or 1 in an orthographic view, where it
    /// makes no difference.
    fn depth(&self, p: DVec3) -> f64 {
        self.eye.map_or(1.0, |eye| (p - eye).dot(self.direction))
    }

    /// Unit direction in which the viewer looks at `p`.
    fn toward(&self, p: DVec3) -> DVec3 {
        self.eye
            .map_or(self.direction, |eye| (p - eye).normalize_or_zero())
    }

    fn image(&self, p: DVec3) -> DVec2 {
        let p = match self.eye {
            Some(eye) => (p - eye) / self.depth(p),
            None => p,
        };
        DVec2::new(p.dot(self.u), p.dot(self.v))
    }

    /// Screen position of an object-space point; NaN behind the viewer.
    fn project(&self, p: Vec3) -> DVec2 {
        let p = p.as_dvec3();
        if self.depth(p) < self.near {
            return DVec2::NAN;
        }
        self.image(p)
    }

    /// The part of edge `key` in front of the viewer. An edge entirely behind
    /// has no image, and nothing crosses it.
    fn edge(&self, mesh: &Mesh, key: [u32; 2], flat: &[DVec2]) -> ScreenEdge {
        let ends = key.map(|v| mesh.positions[v as usize].as_dvec3());
        let mut edge = ScreenEdge {
            a: flat[key[0] as usize],
            b: flat[key[1] as usize],
            span: [0.0, 1.0],
            depths: ends.map(|p| self.depth(p)),
        };
        let [da, db] = edge.depths;
        if (da < self.near) != (db < self.near) {
            let t = (self.near - da) / (db - da);
            let image = self.image(ends[0].lerp(ends[1], t));
            let end = usize::from(db < self.near);
            edge.span[end] = t;
            edge.depths[end] = self.near;
            if end == 0 {
                edge.a = image;
            } else {
                edge.b = image;
            }
        }
        edge
    }

    /// The outline of a face as drawn, clipped to the part in front of the
    /// viewer.
    fn outline(&self, mesh: &Mesh, face: &[u32], flat: &[DVec2]) -> Vec<DVec2> {
        let behind = |v: u32| flat[v as usize].is_nan();
        if !face.iter().any(|&v| behind(v)) {
            return face.iter().map(|&v| flat[v as usize]).collect();
        }
        let mut outline = Vec::with_capacity(face.len() + 1);
        for (k, &a) in face.iter().enumerate() {
            let b = face[(k + 1) % face.len()];
            if !behind(a) {
                outline.push(flat[a as usize]);
            }
            if behind(a) != behind(b) {
                let edge = self.edge(mesh, [a, b], flat);
                outline.push(if behind(a) { edge.a } else { edge.b });
            }
        }
        outline
    }

    /// The point on `plane` that projects to `q`.
    fn lift(&self, q: DVec2, plane: &FacePlane) -> DVec3 {
        let across = self.u * q.x + self.v * q.y;
        let (base, direction) = match self.eye {
            Some(eye) => (eye, self.direction + across),
            None => (across, self.direction),
        };
        let along = plane.normal.dot(plane.centre - base) / plane.normal.dot(direction);
        base + direction * along
    }
}

/// Move path points that were drawn on a vertex exactly onto it. Points come
/// back from world space a rounding error away, and a path that ends or bends
/// a hair inside a face would miss both edges at that corner.
fn snap_to_vertices(points: &mut [DVec2], flat: &[DVec2], faces: &[Vec<u32>]) {
    let mut reach = vec![0.0f64; flat.len()];
    for face in faces {
        for (k, &a) in face.iter().enumerate() {
            let b = face[(k + 1) % face.len()];
            let length = SNAP * flat[a as usize].distance(flat[b as usize]);
            for v in [a, b] {
                reach[v as usize] = reach[v as usize].max(length);
            }
        }
    }
    let mut order: Vec<usize> = (0..points.len()).collect();
    order.sort_by(|&i, &j| points[i].x.total_cmp(&points[j].x));
    let mut nearest = vec![(f64::INFINITY, DVec2::ZERO); points.len()];
    for (&vertex, &reach) in flat.iter().zip(&reach) {
        let first = order.partition_point(|&i| points[i].x < vertex.x - reach);
        for &i in &order[first..] {
            if points[i].x > vertex.x + reach {
                break;
            }
            let distance = points[i].distance(vertex);
            if distance <= reach && distance < nearest[i].0 {
                nearest[i] = (distance, vertex);
            }
        }
    }
    for (point, (distance, vertex)) in points.iter_mut().zip(nearest) {
        if distance.is_finite() {
            *point = vertex;
        }
    }
}

/// A face's unit normal (zero for a degenerate face) and vertex centroid.
struct FacePlane {
    normal: DVec3,
    centre: DVec3,
}

impl FacePlane {
    fn new(mesh: &Mesh, face: usize) -> Self {
        let polygon = &mesh.faces[face];
        let normal = polygon_normal(&mesh.positions, polygon)
            .as_dvec3()
            .normalize_or_zero();
        let centre = polygon
            .iter()
            .map(|&v| mesh.positions[v as usize].as_dvec3())
            .sum::<DVec3>()
            / polygon.len() as f64;
        Self { normal, centre }
    }
}

/// The knife path in screen space, parameterised by `sigma`: segment `j`
/// runs from `sigma = j` to `j + 1`.
struct Path {
    points: Vec<DVec2>,
    closed: bool,
}

impl Path {
    fn new(mut points: Vec<DVec2>) -> Result<Self> {
        let (low, high) = bounds(&points);
        let extent = (high - low).length();
        ensure!(
            extent > 0.0 && extent.is_finite(),
            "The knife path has no length seen along the view direction"
        );
        let closed =
            points.len() >= 4 && points[0].distance(points[points.len() - 1]) <= 1.0e-9 * extent;
        if closed {
            points.pop();
        }
        Ok(Self { points, closed })
    }

    fn segments(&self) -> usize {
        if self.closed {
            self.points.len()
        } else {
            self.points.len() - 1
        }
    }

    fn segment(&self, j: usize) -> (DVec2, DVec2) {
        (self.points[j], self.points[(j + 1) % self.points.len()])
    }

    /// Polyline points that may bend a cut inside a face: every point of a
    /// closed path, the interior points of an open one.
    fn bend_points(&self) -> std::ops::Range<usize> {
        if self.closed {
            0..self.points.len()
        } else {
            1..self.points.len() - 1
        }
    }

    fn at(&self, sigma: f64) -> DVec2 {
        let total = self.segments() as f64;
        let sigma = if self.closed {
            sigma.rem_euclid(total)
        } else {
            sigma.clamp(0.0, total)
        };
        let j = (sigma.floor() as usize).min(self.segments() - 1);
        let (a, b) = self.segment(j);
        a + (b - a) * (sigma - j as f64)
    }
}

/// Where a cut meets a face.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CutPoint {
    /// An existing vertex.
    Vertex(u32),
    /// The `index`th distinct crossing of edge `key` (see [`EdgeHits::ts`]).
    Edge([u32; 2], usize),
    /// Polyline point `j`, strictly inside the face.
    Bend(usize),
}

impl CutPoint {
    fn on_boundary(self) -> bool {
        !matches!(self, Self::Bend(_))
    }
}

#[derive(Clone, Copy, Debug)]
struct Event {
    sigma: f64,
    point: CutPoint,
}

/// Every crossing of the path with one edge.
struct EdgeHits {
    /// Distinct crossing parameters along the drawn `edge`, ascending.
    ts: Vec<f64>,
    events: Vec<Event>,
    edge: ScreenEdge,
}

fn edge_hits(path: &Path, key: [u32; 2], edge: ScreenEdge) -> EdgeHits {
    let ScreenEdge { a, b, span, .. } = edge;
    let r = b - a;
    let margin = SNAP * r.length() + 1.0e-12;
    let (low, high) = (a.min(b) - margin, a.max(b) + margin);
    let mut raw = Vec::new();
    for j in 0..path.segments() {
        let (p, q) = path.segment(j);
        if p.max(q).cmplt(low).any() || p.min(q).cmpgt(high).any() {
            continue;
        }
        let s = q - p;
        let denominator = r.perp_dot(s);
        if denominator.abs() <= 1.0e-12 * r.length() * s.length() {
            continue;
        }
        let w = p - a;
        let t = w.perp_dot(s) / denominator;
        let u = w.perp_dot(r) / denominator;
        if (-SNAP..=1.0 + SNAP).contains(&t) && (-1.0e-9..=1.0 + 1.0e-9).contains(&u) {
            raw.push((t.clamp(0.0, 1.0), j as f64 + u.clamp(0.0, 1.0)));
        }
    }
    let mut ts: Vec<f64> = raw
        .iter()
        .map(|&(t, _)| t)
        .filter(|&t| t > SNAP && t < 1.0 - SNAP)
        .collect();
    ts.sort_by(f64::total_cmp);
    ts.dedup_by(|later, earlier| *later - *earlier < MERGE);
    let events = raw
        .into_iter()
        // An end cut off in front of the viewer is no vertex.
        .filter(|&(t, _)| (t > SNAP || span[0] == 0.0) && (t < 1.0 - SNAP || span[1] == 1.0))
        .map(|(t, sigma)| {
            let point = if t <= SNAP {
                CutPoint::Vertex(key[0])
            } else if t >= 1.0 - SNAP {
                CutPoint::Vertex(key[1])
            } else {
                let index = ts.partition_point(|&x| x < t - MERGE).min(ts.len() - 1);
                CutPoint::Edge(key, index)
            };
            Event { sigma, point }
        })
        .collect();
    EdgeHits { ts, events, edge }
}

/// Triangles that can hide a knife cut: those whose screen bounds overlap
/// the path.
struct Occluders {
    triangles: Vec<([DVec3; 3], usize, DVec2, DVec2)>,
    direction: DVec3,
    eye: Option<DVec3>,
    epsilon: f64,
    work: usize,
}

impl Occluders {
    fn new(mesh: &Mesh, flat: &[DVec2], path: &Path, view: &View) -> Self {
        let (path_low, path_high) = bounds(&path.points);
        let (mesh_low, mesh_high) = mesh.positions.iter().fold(
            (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(low, high), p| (low.min(p.as_dvec3()), high.max(p.as_dvec3())),
        );
        let triangles = mesh
            .triangles_with_faces()
            .into_iter()
            .filter_map(|(triangle, face)| {
                let points = triangle.map(|v| flat[v as usize]);
                let (low, high) = if points.iter().any(|p| p.is_nan()) {
                    // It reaches behind the viewer: its image has no bounds.
                    (DVec2::splat(f64::NEG_INFINITY), DVec2::splat(f64::INFINITY))
                } else {
                    bounds(&points)
                };
                (!(high.cmplt(path_low).any() || low.cmpgt(path_high).any())).then(|| {
                    (
                        triangle.map(|v| mesh.positions[v as usize].as_dvec3()),
                        face,
                        low,
                        high,
                    )
                })
            })
            .collect();
        Self {
            triangles,
            direction: view.direction,
            eye: view.eye,
            epsilon: 1.0e-6 * (1.0 + (mesh_high - mesh_low).length()),
            work: 0,
        }
    }

    /// Whether a face other than `face` lies between `point` (screen
    /// position `screen`) and the viewer.
    fn hides(&mut self, point: DVec3, screen: DVec2, face: usize) -> Result<bool> {
        self.work += self.triangles.len();
        ensure!(
            self.work <= MAX_KNIFE_WORK,
            "Hidden-face testing is too expensive for this mesh; use Cut Through"
        );
        let (toward_viewer, reach) = match self.eye {
            Some(eye) => ((eye - point).normalize_or_zero(), eye.distance(point)),
            None => (-self.direction, f64::INFINITY),
        };
        Ok(self.triangles.iter().any(|(triangle, owner, low, high)| {
            *owner != face
                && screen.cmpge(*low).all()
                && screen.cmple(*high).all()
                && ray_triangle(point, toward_viewer, triangle)
                    .is_some_and(|t| t > self.epsilon && t < reach)
        }))
    }
}

/// Möller-Trumbore ray-triangle intersection: the ray parameter of the hit.
fn ray_triangle(origin: DVec3, direction: DVec3, [a, b, c]: &[DVec3; 3]) -> Option<f64> {
    let (e1, e2) = (*b - *a, *c - *a);
    let p = direction.cross(e2);
    let determinant = e1.dot(p);
    if determinant.abs() <= 1.0e-15 * e1.length() * e2.length() {
        return None;
    }
    let inverse = 1.0 / determinant;
    let s = origin - *a;
    let u = s.dot(p) * inverse;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = direction.dot(q) * inverse;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    Some(e2.dot(q) * inverse)
}

fn bounds(points: &[DVec2]) -> (DVec2, DVec2) {
    points.iter().fold(
        (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)),
        |(low, high), &p| (low.min(p), high.max(p)),
    )
}

fn segment_distance(q: DVec2, a: DVec2, b: DVec2) -> f64 {
    let ab = b - a;
    let length = ab.length_squared();
    let t = if length > 0.0 {
        ((q - a).dot(ab) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    q.distance(a + ab * t)
}

/// Whether `q` is inside `polygon` and more than `margin` from its edges.
fn strictly_inside(polygon: &[DVec2], q: DVec2, margin: f64) -> bool {
    let mut inside = false;
    for k in 0..polygon.len() {
        let (a, b) = (polygon[k], polygon[(k + 1) % polygon.len()]);
        if segment_distance(q, a, b) <= margin {
            return false;
        }
        if (a.y > q.y) != (b.y > q.y) && q.x < a.x + (q.y - a.y) * (b.x - a.x) / (b.y - a.y) {
            inside = !inside;
        }
    }
    inside
}

/// A face's vertex loop with the new vertices of its edges spliced in.
fn ring_with_insertions(face: &[u32], inserted: &FxHashMap<[u32; 2], Vec<(f64, u32)>>) -> Vec<u32> {
    let mut ring = Vec::with_capacity(face.len());
    for (k, &a) in face.iter().enumerate() {
        let b = face[(k + 1) % face.len()];
        ring.push(a);
        if let Some(list) = inserted.get(&edge_key(a, b)) {
            if a < b {
                ring.extend(list.iter().map(|&(_, v)| v));
            } else {
                ring.extend(list.iter().rev().map(|&(_, v)| v));
            }
        }
    }
    ring
}

/// Split the part of `parts` that `chain` (a path of vertex IDs whose ends
/// lie on that part's boundary) runs through. `flat` gives 2D coordinates in
/// which the parts are simple polygons. Returns false when no part takes
/// the cut as two valid polygons.
fn split_polygon(
    parts: &mut Vec<Vec<u32>>,
    chain: &[u32],
    positions: &[Vec3],
    flat: impl Fn(u32) -> DVec2,
) -> bool {
    let (start, end) = (chain[0], chain[chain.len() - 1]);
    let interior = &chain[1..chain.len() - 1];
    let probe = 0.5 * (flat(chain[0]) + flat(chain[1]));
    for index in 0..parts.len() {
        let part = &parts[index];
        let (Some(i), Some(j)) = (
            part.iter().position(|&v| v == start),
            part.iter().position(|&v| v == end),
        ) else {
            continue;
        };
        let polygon: Vec<DVec2> = part.iter().map(|&v| flat(v)).collect();
        let (low, high) = bounds(&polygon);
        if !strictly_inside(&polygon, probe, 1.0e-9 * (high - low).length()) {
            continue;
        }
        let n = part.len();
        let mut first: Vec<u32> = (0..=(j + n - i) % n).map(|k| part[(i + k) % n]).collect();
        first.extend(interior.iter().rev());
        let mut second: Vec<u32> = (0..=(i + n - j) % n).map(|k| part[(j + k) % n]).collect();
        second.extend(interior);
        if valid_polygon(positions, &first) && valid_polygon(positions, &second) {
            parts[index] = first;
            parts.push(second);
            return true;
        }
    }
    false
}

/// Split a face loop (`ring`, which holds every crossing vertex) along the
/// plane: chords join consecutive on-plane points, sorted along the cut
/// line, whose midpoint lies inside the face.
fn split_by_plane(
    positions: &[Vec3],
    ring: &[u32],
    on_plane: &[bool],
    face_normal: DVec3,
    plane_normal: DVec3,
) -> Result<Vec<Vec<u32>>> {
    let face_normal = face_normal.normalize_or_zero();
    let along = face_normal.cross(plane_normal);
    ensure!(
        along.length_squared() > 1.0e-18,
        "the face is warped across the plane"
    );
    let u = face_normal.any_orthonormal_vector();
    let v = face_normal.cross(u);
    let flat = |vertex: u32| {
        let p = positions[vertex as usize].as_dvec3();
        DVec2::new(p.dot(u), p.dot(v))
    };
    let polygon: Vec<DVec2> = ring.iter().map(|&vertex| flat(vertex)).collect();
    let (low, high) = bounds(&polygon);
    let margin = 1.0e-9 * (high - low).length();
    let direction = DVec2::new(along.dot(u), along.dot(v));
    let mut cuts: Vec<usize> = (0..ring.len())
        .filter(|&k| on_plane[ring[k] as usize])
        .collect();
    cuts.sort_by(|&a, &b| {
        polygon[a]
            .dot(direction)
            .total_cmp(&polygon[b].dot(direction))
    });
    let n = ring.len();
    let mut parts = vec![ring.to_vec()];
    let mut split = false;
    for pair in cuts.windows(2) {
        let (i, j) = (pair[0], pair[1]);
        if (i + 1) % n == j || (j + 1) % n == i {
            continue;
        }
        if !strictly_inside(&polygon, 0.5 * (polygon[i] + polygon[j]), margin) {
            continue;
        }
        ensure!(
            split_polygon(&mut parts, &[ring[i], ring[j]], positions, flat),
            "a piece would be degenerate"
        );
        split = true;
    }
    ensure!(split, "no chord crosses the face");
    Ok(parts)
}

/// Cap faces for the outlines that clearing opened: `(polygon, origin
/// face, corner UVs)`. Outlines are traced from kept boundary edges on the
/// plane that were interior before clearing, reversed so caps continue the
/// kept faces' winding.
fn cap_outlines(
    builder: &MeshBuilder<'_>,
    keep: &[bool],
    uses: &FxHashMap<[u32; 2], [u32; 2]>,
    on_plane: &[bool],
    face_source: &[usize],
    cap_normal: DVec3,
) -> Result<Vec<Cap>> {
    let mut next: FxHashMap<u32, (u32, usize)> = FxHashMap::default();
    for (i, face) in builder.faces().iter().enumerate() {
        if !keep[i] {
            continue;
        }
        for (k, &a) in face.iter().enumerate() {
            let b = face[(k + 1) % face.len()];
            let [before, after] = uses[&edge_key(a, b)];
            if on_plane[a as usize] && on_plane[b as usize] && before >= 2 && after == 1 {
                ensure!(
                    next.insert(b, (a, face_source[i])).is_none(),
                    "The cut outline touches itself at a vertex; Fill is not supported there"
                );
            }
        }
    }
    let mut starts: Vec<u32> = next.keys().copied().collect();
    starts.sort_unstable();
    let mut visited = BTreeSet::new();
    let mut loops = Vec::new();
    for start in starts {
        if visited.contains(&start) {
            continue;
        }
        let origin = next[&start].1;
        let mut outline = Vec::new();
        let mut current = start;
        let closed = loop {
            if !visited.insert(current) {
                break current == start;
            }
            outline.push(current);
            match next.get(&current) {
                Some(&(following, _)) => current = following,
                None => break false,
            }
        };
        if closed && outline.len() >= 3 {
            loops.push((outline, origin));
        }
    }

    let u = cap_normal.any_orthonormal_vector();
    let v = cap_normal.cross(u);
    let positions = builder.positions();
    let flat = |vertex: u32| {
        let p = positions[vertex as usize].as_dvec3();
        DVec2::new(p.dot(u), p.dot(v))
    };
    let area = |outline: &[u32]| {
        (0..outline.len())
            .map(|k| flat(outline[k]).perp_dot(flat(outline[(k + 1) % outline.len()])))
            .sum::<f64>()
            * 0.5
    };
    let mut outers: Vec<Outline> = Vec::new();
    let mut holes = Vec::new();
    for (outline, origin) in loops {
        let points: Vec<DVec2> = outline.iter().map(|&vertex| flat(vertex)).collect();
        let (low, high) = bounds(&points);
        let tiny = 1.0e-12 * (high - low).length_squared();
        let signed = area(&outline);
        if signed > tiny {
            outers.push(Outline {
                vertices: outline,
                origin,
                area: signed,
                holes: Vec::new(),
            });
        } else if signed < -tiny {
            holes.push(outline);
        }
    }
    for hole in holes {
        let probe = flat(hole[0]);
        let owner = outers
            .iter()
            .enumerate()
            .filter(|(_, outer)| {
                let polygon: Vec<DVec2> =
                    outer.vertices.iter().map(|&vertex| flat(vertex)).collect();
                strictly_inside(&polygon, probe, 0.0)
            })
            .min_by(|a, b| a.1.area.total_cmp(&b.1.area))
            .map(|(index, _)| index)
            .context("Cannot fill the cut: an inner outline lies outside every outer outline")?;
        outers[owner].holes.push(hole);
    }

    let mut caps = Vec::new();
    for Outline {
        vertices: outline,
        origin,
        holes,
        ..
    } in outers
    {
        let points: Vec<DVec2> = outline.iter().map(|&vertex| flat(vertex)).collect();
        let (low, high) = bounds(&points);
        let scale = (high - low).max_element().max(1.0e-30);
        let uv = |vertex: u32| ((flat(vertex) - low) / scale).as_vec2();
        if holes.is_empty() && outline.len() <= 4096 && valid_polygon(positions, &outline) {
            let uvs = outline.iter().map(|&vertex| uv(vertex)).collect();
            caps.push((outline, origin, uvs));
            continue;
        }
        for triangle in triangulate_region(&outline, &holes, &flat)? {
            let uvs = triangle.iter().map(|&vertex| uv(vertex)).collect();
            caps.push((triangle.to_vec(), origin, uvs));
        }
    }
    Ok(caps)
}

/// Ear-clip a counter-clockwise outline with clockwise holes (in `flat`
/// coordinates). Holes are joined to the outline by bridge edges first.
fn triangulate_region(
    outline: &[u32],
    holes: &[Vec<u32>],
    flat: &impl Fn(u32) -> DVec2,
) -> Result<Vec<[u32; 3]>> {
    let mut polygon = outline.to_vec();
    let rightmost = |hole: &[u32]| {
        (0..hole.len())
            .max_by(|&a, &b| flat(hole[a]).x.total_cmp(&flat(hole[b]).x))
            .unwrap_or(0)
    };
    let mut pending: Vec<&Vec<u32>> = holes.iter().collect();
    pending.sort_by(|a, b| flat(b[rightmost(b)]).x.total_cmp(&flat(a[rightmost(a)]).x));
    for index in 0..pending.len() {
        let hole = pending[index];
        ensure!(
            polygon.len() + hole.len() + 2 <= MAX_CAP_TRIANGULATION,
            "The cut outline has too many vertices to fill"
        );
        let h = rightmost(hole);
        let target = flat(hole[h]);
        let mut candidates: Vec<usize> = (0..polygon.len()).collect();
        candidates.sort_by(|&a, &b| {
            flat(polygon[a])
                .distance_squared(target)
                .total_cmp(&flat(polygon[b]).distance_squared(target))
        });
        let n = polygon.len();
        let edges_clear = |from: u32| {
            let (a, b) = (flat(from), target);
            let blocks = |p: u32, q: u32| {
                ![p, q].contains(&from)
                    && ![p, q].contains(&hole[h])
                    && segments_touch(a, b, flat(p), flat(q))
            };
            !(0..n).any(|k| blocks(polygon[k], polygon[(k + 1) % n]))
                && !pending[index..].iter().any(|other| {
                    (0..other.len()).any(|k| blocks(other[k], other[(k + 1) % other.len()]))
                })
        };
        let bridge = candidates
            .into_iter()
            .find(|&i| {
                let corner = flat(polygon[i]);
                let to_next = flat(polygon[(i + 1) % n]) - corner;
                let to_prev = flat(polygon[(i + n - 1) % n]) - corner;
                let direction = target - corner;
                let in_wedge = if to_next.perp_dot(to_prev) >= 0.0 {
                    to_next.perp_dot(direction) > 0.0 && direction.perp_dot(to_prev) > 0.0
                } else {
                    to_next.perp_dot(direction) > 0.0 || direction.perp_dot(to_prev) > 0.0
                };
                in_wedge && edges_clear(polygon[i])
            })
            .context("Could not connect an inner outline of the cut to the outer one")?;
        let mut spliced = polygon[..=bridge].to_vec();
        spliced.extend((0..=hole.len()).map(|k| hole[(h + k) % hole.len()]));
        spliced.extend_from_slice(&polygon[bridge..]);
        polygon = spliced;
    }
    ensure!(
        polygon.len() <= MAX_CAP_TRIANGULATION,
        "The cut outline has too many vertices to fill"
    );
    ear_clip(&polygon, flat)
}

/// Whether closed segments `a`-`b` and `c`-`d` share a point.
fn segments_touch(a: DVec2, b: DVec2, c: DVec2, d: DVec2) -> bool {
    let orient = |p: DVec2, q: DVec2, r: DVec2| (q - p).perp_dot(r - p);
    let within = |p: DVec2, q: DVec2, r: DVec2| {
        r.x >= p.x.min(q.x) && r.x <= p.x.max(q.x) && r.y >= p.y.min(q.y) && r.y <= p.y.max(q.y)
    };
    let (o1, o2) = (orient(a, b, c), orient(a, b, d));
    let (o3, o4) = (orient(c, d, a), orient(c, d, b));
    if o1 * o2 < 0.0 && o3 * o4 < 0.0 {
        return true;
    }
    (o1 == 0.0 && within(a, b, c))
        || (o2 == 0.0 && within(a, b, d))
        || (o3 == 0.0 && within(c, d, a))
        || (o4 == 0.0 && within(c, d, b))
}

/// Ear clipping of a counter-clockwise polygon that may visit a vertex
/// twice (along a hole bridge).
fn ear_clip(polygon: &[u32], flat: &impl Fn(u32) -> DVec2) -> Result<Vec<[u32; 3]>> {
    let points: Vec<DVec2> = polygon.iter().map(|&v| flat(v)).collect();
    let (low, high) = bounds(&points);
    let scale = (high - low).max_element();
    let epsilon = 1.0e-12 * scale * scale;
    let contains = |p: DVec2, a: DVec2, b: DVec2, c: DVec2| {
        (b - a).perp_dot(p - a) >= -epsilon
            && (c - b).perp_dot(p - b) >= -epsilon
            && (a - c).perp_dot(p - c) >= -epsilon
    };
    let mut remaining: Vec<usize> = (0..polygon.len()).collect();
    let mut triangles = Vec::with_capacity(polygon.len().saturating_sub(2));
    let mut cursor = 0;
    while remaining.len() > 3 {
        let m = remaining.len();
        let ear = (0..m).map(|step| (cursor + step) % m).find(|&k| {
            let (a, b, c) = (
                remaining[(k + m - 1) % m],
                remaining[k],
                remaining[(k + 1) % m],
            );
            let (pa, pb, pc) = (points[a], points[b], points[c]);
            (pb - pa).perp_dot(pc - pb) > epsilon
                && !remaining.iter().any(|&o| {
                    ![polygon[a], polygon[b], polygon[c]].contains(&polygon[o])
                        && contains(points[o], pa, pb, pc)
                })
        });
        let Some(k) = ear else {
            bail!("Could not triangulate the cut outline");
        };
        triangles.push([
            polygon[remaining[(k + m - 1) % m]],
            polygon[remaining[k]],
            polygon[remaining[(k + 1) % m]],
        ]);
        remaining.remove(k);
        cursor = k.saturating_sub(1) % remaining.len();
    }
    let (a, b, c) = (remaining[0], remaining[1], remaining[2]);
    ensure!(
        (points[b] - points[a]).perp_dot(points[c] - points[b]) > epsilon,
        "The cut outline is degenerate"
    );
    triangles.push([polygon[a], polygon[b], polygon[c]]);
    Ok(triangles)
}
