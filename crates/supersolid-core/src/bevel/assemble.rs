//! Turn the per-vertex layouts into the beveled mesh with [`MeshBuilder`].
use super::fan::face_normal;
use super::layout::{self, BvKind, Fill, Layout, Segment};
use super::patch::Patch;
use super::profile::{Profile, Spacing};
use crate::{
    CornerSource, FxHashMap, Mesh, MeshBuilder, MeshSelection, MeshTopology, mean_value_weights,
};
use anyhow::{Result, anyhow, ensure};
use glam::{DVec3, Vec3};
use std::collections::BTreeSet;

type Mix = Vec<(u32, f32)>;

/// Weights below this are dropped from attribute mixes.
const WEIGHT_EPSILON: f64 = 1.0e-6;

/// The beveled mesh and the selection of the geometry the bevel made.
pub(super) struct Assembled {
    pub mesh: Mesh,
    pub selection: MeshSelection,
}

/// New vertices around one beveled vertex.
struct Corner {
    bv_ids: Vec<u32>,
    bv_pos: Vec<DVec3>,
    bv_mix: Vec<Mix>,
    /// Source face each boundary vertex interpolates attributes from.
    bv_home: Vec<usize>,
    /// Per loop segment: its vertex ids from start to end.
    seg_ids: Vec<Vec<u32>>,
    seg_pos: Vec<Vec<DVec3>>,
    seg_profile: Vec<Option<Profile>>,
}

pub(super) struct Context<'a> {
    pub mesh: &'a Mesh,
    pub topology: &'a MeshTopology,
    pub layouts: &'a [Layout],
    pub layout_of: &'a FxHashMap<u32, usize>,
    pub beveled_edges: &'a [usize],
    pub scale: f64,
    pub segments: usize,
    pub spacing: &'a Spacing,
}

/// Build the beveled mesh. The outer error reports a layout the builder
/// cannot use; the inner one reports a result that fails validation
/// (offsets folding over), which a smaller width may fix.
pub(super) fn assemble(context: &Context) -> Result<Result<Assembled>> {
    let mesh = context.mesh;
    let mut builder = MeshBuilder::from_source(mesh);
    let track = builder.tracking();
    let mut new_faces: Vec<usize> = Vec::new();
    let mut corners = Vec::with_capacity(context.layouts.len());
    for layout in context.layouts {
        corners.push(make_corner(&mut builder, context, layout, track));
    }
    for &edge in context.beveled_edges {
        add_strip(&mut builder, context, &corners, edge, track, &mut new_faces)?;
    }
    rebuild_faces(&mut builder, context, &corners)?;
    for (layout, corner) in context.layouts.iter().zip(&corners) {
        fill_hole(&mut builder, context, layout, corner, track, &mut new_faces);
    }
    let original_vertices = mesh.positions.len() as u32;
    let original_faces = mesh.faces.len();
    let mut output = builder.finish_unchecked();
    // Drop the beveled vertices the new geometry replaced, but keep loose
    // vertices the mesh already had.
    let mut keep = vec![false; output.positions.len()];
    for &v in output.faces.iter().flatten() {
        if let Some(slot) = keep.get_mut(v as usize) {
            *slot = true;
        }
    }
    for (v, slot) in keep.iter_mut().enumerate().take(original_vertices as usize) {
        *slot |= !context.layout_of.contains_key(&(v as u32));
    }
    let remap = output.compact_vertices(&keep);
    if let Err(error) = output.validate() {
        return Ok(Err(error));
    }
    // A face can fold over and still be a valid polygon.
    let turned = context
        .layouts
        .iter()
        .flat_map(|layout| layout.fan.faces.iter().zip(&layout.fan.normals))
        .find(|&(&face, normal)| face_normal(&output, face).dot(*normal) <= 0.0);
    if let Some((face, _)) = turned {
        return Ok(Err(anyhow!("face {face} turns over")));
    }
    debug_assert!(new_faces.iter().all(|&f| f >= original_faces));
    let new_vertices: BTreeSet<u32> = remap
        .iter()
        .skip(original_vertices as usize)
        .copied()
        .filter(|&v| v != u32::MAX)
        .collect();
    let mut selection = MeshSelection::from_faces(new_faces);
    selection.vertices = new_vertices;
    for [a, b] in output.edges() {
        if selection.vertices.contains(&a) && selection.vertices.contains(&b) {
            selection.edges.insert([a, b]);
        }
    }
    let selection = selection.flush_down(&output);
    Ok(Ok(Assembled {
        mesh: output,
        selection,
    }))
}

fn make_corner(
    builder: &mut MeshBuilder,
    context: &Context,
    layout: &Layout,
    track: bool,
) -> Corner {
    let mesh = context.mesh;
    let fan = &layout.fan;
    let vertex = fan.vertex;
    let mut bv_ids = Vec::with_capacity(layout.bvs.len());
    let mut bv_pos = Vec::with_capacity(layout.bvs.len());
    let mut bv_mix = Vec::with_capacity(layout.bvs.len());
    let mut bv_home = Vec::with_capacity(layout.bvs.len());
    for bv in &layout.bvs {
        let position = fan.position + bv.disp * context.scale;
        let home = fan.faces[bv.home];
        let mix: Mix = match bv.kind {
            BvKind::Anchor => vec![(vertex, 1.0)],
            BvKind::OnEdge(k) => {
                let t = ((position - fan.position).length() / fan.lengths[k]).clamp(0.0, 1.0);
                vec![(vertex, (1.0 - t) as f32), (fan.others[k], t as f32)]
            }
            BvKind::Free if track => face_mix(mesh, home, position),
            BvKind::Free => Vec::new(),
        };
        let id = if bv.kind == BvKind::Anchor {
            vertex
        } else {
            builder.add_vertex(position.as_vec3(), &mix)
        };
        bv_ids.push(id);
        bv_pos.push(position);
        bv_mix.push(mix);
        bv_home.push(home);
    }
    let count = layout.segments.len();
    let mut seg_profile = Vec::with_capacity(count);
    for (i, &(from, segment)) in layout.segments.iter().enumerate() {
        let to = layout.segment_end(i);
        let (start, end) = (bv_pos[from], bv_pos[to]);
        seg_profile.push(match segment {
            Segment::Profile(k) => {
                let middle = if layout.selcount == 1 {
                    fan.position
                } else {
                    layout::closest_on_line(fan.position, fan.dirs[k], start, end)
                };
                Some(Profile::new(start, end, middle))
            }
            Segment::FaceProfile(_) => Some(Profile::new(start, end, fan.position)),
            Segment::Straight(_) | Segment::Open => None,
        });
    }
    let s = context.segments;
    let mut seg_ids: Vec<Vec<u32>> = Vec::with_capacity(count);
    let mut seg_pos: Vec<Vec<DVec3>> = Vec::with_capacity(count);
    for i in 0..count {
        let from = layout.segments[i].0;
        let to = layout.segment_end(i);
        let Some(profile) = seg_profile[i] else {
            seg_ids.push(vec![bv_ids[from], bv_ids[to]]);
            seg_pos.push(vec![bv_pos[from], bv_pos[to]]);
            continue;
        };
        let shares = matches!(layout.fill, Fill::Weld | Fill::Shared) && i == 1;
        if shares {
            seg_ids.push(seg_ids[0].iter().rev().copied().collect());
            seg_pos.push(seg_pos[0].iter().rev().copied().collect());
            continue;
        }
        let mut ids = vec![bv_ids[from]];
        let mut positions = vec![bv_pos[from]];
        for j in 1..s {
            let tau = j as f64 / s as f64;
            let mut position = profile.eval(context.spacing, tau);
            if layout.fill == Fill::Weld
                && i == 0
                && let Some(other) = seg_profile[1]
            {
                position = 0.5 * (position + other.eval(context.spacing, 1.0 - tau));
            }
            let mix = if track {
                blend(&[(&bv_mix[from], 1.0 - tau), (&bv_mix[to], tau)])
            } else {
                Vec::new()
            };
            ids.push(builder.add_vertex(position.as_vec3(), &mix));
            positions.push(position);
        }
        ids.push(bv_ids[to]);
        positions.push(bv_pos[to]);
        seg_ids.push(ids);
        seg_pos.push(positions);
    }
    Corner {
        bv_ids,
        bv_pos,
        bv_mix,
        bv_home,
        seg_ids,
        seg_pos,
        seg_profile,
    }
}

/// Attribute mix of a point inside source face `face` (mean value weights).
fn face_mix(mesh: &Mesh, face: usize, position: DVec3) -> Mix {
    let polygon: Vec<Vec3> = mesh.faces[face]
        .iter()
        .map(|&v| mesh.positions[v as usize])
        .collect();
    mean_value_weights(&polygon, position.as_vec3())
        .into_iter()
        .zip(&mesh.faces[face])
        .filter(|(w, _)| f64::from(w.abs()) > WEIGHT_EPSILON)
        .map(|(w, &v)| (v, w))
        .collect()
}

/// Corner sources interpolating source face `face` at `position`.
fn face_corner(mesh: &Mesh, face: usize, position: DVec3) -> Vec<CornerSource> {
    let polygon: Vec<Vec3> = mesh.faces[face]
        .iter()
        .map(|&v| mesh.positions[v as usize])
        .collect();
    mean_value_weights(&polygon, position.as_vec3())
        .into_iter()
        .enumerate()
        .filter(|(_, w)| f64::from(w.abs()) > WEIGHT_EPSILON)
        .map(|(k, w)| (face, k, w))
        .collect()
}

fn blend(parts: &[(&Mix, f64)]) -> Mix {
    let mut out: Mix = Vec::new();
    for &(mix, weight) in parts {
        if weight.abs() <= WEIGHT_EPSILON {
            continue;
        }
        for &(vertex, value) in mix {
            let value = value * weight as f32;
            match out.iter_mut().find(|entry| entry.0 == vertex) {
                Some(entry) => entry.1 += value,
                None => out.push((vertex, value)),
            }
        }
    }
    out
}

/// The strip of faces replacing beveled topology edge `edge`.
fn add_strip(
    builder: &mut MeshBuilder,
    context: &Context,
    corners: &[Corner],
    edge: usize,
    track: bool,
    new_faces: &mut Vec<usize>,
) -> Result<()> {
    let mesh = context.mesh;
    let [a, b] = context.topology.edge(edge);
    let ends = [a, b].map(|v| {
        let index = context.layout_of.get(&v).copied()?;
        let layout = &context.layouts[index];
        let k = layout.fan.edges.iter().position(|&e| e == edge)?;
        let segment = layout.profile_segment(k)?;
        Some((index, k, segment))
    });
    let [Some((la, ka, sa)), Some((lb, _, sb))] = ends else {
        return Err(anyhow!("Bevel lost track of a beveled edge"));
    };
    let fan = &context.layouts[la].fan;
    let left = fan.cw_face(ka).map(|f| fan.faces[f]);
    let right = fan.ccw_face(ka).map(|f| fan.faces[f]);
    let (Some(left), Some(right)) = (left.or(right), right.or(left)) else {
        return Err(anyhow!("Bevel lost track of a beveled edge's faces"));
    };
    let seam = mesh.is_seam(a, b);
    let (ids_a, pos_a) = (&corners[la].seg_ids[sa], &corners[la].seg_pos[sa]);
    let (ids_b, pos_b) = (&corners[lb].seg_ids[sb], &corners[lb].seg_pos[sb]);
    let s = context.segments;
    ensure!(
        ids_a.len() == s + 1 && ids_b.len() == s + 1,
        "Bevel built mismatched profiles"
    );
    for k in 0..s {
        let vertices = vec![ids_a[k + 1], ids_a[k], ids_b[s - k], ids_b[s - k - 1]];
        let positions = [pos_a[k + 1], pos_a[k], pos_b[s - k], pos_b[s - k - 1]];
        // Index of each corner across the strip, from the left face's side.
        let across = [k + 1, k, k, k + 1];
        let twice = 2 * k + 1;
        let origin = if twice > s { right } else { left };
        let corner_sources: Vec<Vec<CornerSource>> = if track {
            (0..4)
                .map(|c| {
                    let face = if twice < s {
                        left
                    } else if twice > s {
                        right
                    } else if seam || across[c] <= k {
                        left
                    } else {
                        right
                    };
                    face_corner(mesh, face, positions[c])
                })
                .collect()
        } else {
            Vec::new()
        };
        new_faces.push(builder.add_face_with_corners(vertices, Some(origin), &corner_sources));
    }
    Ok(())
}

/// Replace the corners of every face around a beveled vertex.
fn rebuild_faces(builder: &mut MeshBuilder, context: &Context, corners: &[Corner]) -> Result<()> {
    let mesh = context.mesh;
    let topology = context.topology;
    let mut chains: FxHashMap<usize, (usize, usize)> = FxHashMap::default();
    let mut faces = BTreeSet::new();
    for (index, layout) in context.layouts.iter().enumerate() {
        for (f, &corner) in layout.fan.corners.iter().enumerate() {
            chains.insert(corner, (index, f));
            faces.insert(layout.fan.faces[f]);
        }
    }
    for face in faces {
        let start = topology.corner_offset(face);
        let mut vertices = Vec::with_capacity(mesh.faces[face].len() + 4);
        for (local, &vertex) in mesh.faces[face].iter().enumerate() {
            match chains.get(&(start + local)) {
                Some(&(index, f)) => {
                    vertices.extend(face_chain(&context.layouts[index], &corners[index], f));
                }
                None => vertices.push(vertex),
            }
        }
        ensure!(
            vertices.len() >= 3,
            "Bevel would collapse face {face}; reduce the width"
        );
        builder.set_face_interpolated(face, vertices, face);
    }
    Ok(())
}

/// The vertices replacing the beveled vertex in fan face `f`, in the face's
/// winding order.
fn face_chain(layout: &Layout, corner: &Corner, f: usize) -> Vec<u32> {
    let fan = &layout.fan;
    let from = layout.edge_bv[f][1];
    let to = layout.edge_bv[fan.next_edge(f)][0];
    if from == to {
        return vec![corner.bv_ids[from]];
    }
    let Some(segment) = layout.face_segment(f) else {
        return vec![corner.bv_ids[to], corner.bv_ids[from]];
    };
    match layout.segments[segment].1 {
        Segment::FaceProfile(_) => corner.seg_ids[segment].iter().rev().copied().collect(),
        _ => match layout.fill {
            Fill::Absorb { profile, face } if face == segment => corner.seg_ids[profile].clone(),
            _ => vec![corner.bv_ids[to], corner.bv_ids[from]],
        },
    }
}

/// Close the hole around a beveled vertex (Blender's vertex mesh).
fn fill_hole(
    builder: &mut MeshBuilder,
    context: &Context,
    layout: &Layout,
    corner: &Corner,
    track: bool,
    new_faces: &mut Vec<usize>,
) {
    let mesh = context.mesh;
    let count = layout.segments.len();
    // Every loop point with the source face it interpolates.
    let rep = |segment: usize, index: usize| -> usize {
        let length = corner.seg_ids[segment].len() - 1;
        let from = layout.segments[segment].0;
        if 2 * index <= length {
            corner.bv_home[from]
        } else {
            corner.bv_home[layout.segment_end(segment)]
        }
    };
    let mut add = |builder: &mut MeshBuilder, points: Vec<(u32, DVec3, usize)>| {
        let corner_sources: Vec<Vec<CornerSource>> = if track {
            points
                .iter()
                .map(|&(_, position, face)| face_corner(mesh, face, position))
                .collect()
        } else {
            Vec::new()
        };
        let origin = points[0].2;
        let vertices = points.into_iter().map(|(v, _, _)| v).collect();
        new_faces.push(builder.add_face_with_corners(vertices, Some(origin), &corner_sources));
    };
    match layout.fill {
        Fill::Poly => {
            let mut points = Vec::new();
            for segment in 0..count {
                let ids = &corner.seg_ids[segment];
                for (j, &id) in ids.iter().enumerate().take(ids.len() - 1) {
                    points.push((id, corner.seg_pos[segment][j], rep(segment, j)));
                }
            }
            add(builder, points);
        }
        Fill::TriFan { profile } => {
            let apex = layout.segments[(profile + 2) % count].0;
            let apex_point = (
                corner.bv_ids[apex],
                corner.bv_pos[apex],
                corner.bv_home[apex],
            );
            let ids = &corner.seg_ids[profile];
            for j in 0..ids.len() - 1 {
                add(
                    builder,
                    vec![
                        apex_point,
                        (ids[j], corner.seg_pos[profile][j], rep(profile, j)),
                        (
                            ids[j + 1],
                            corner.seg_pos[profile][j + 1],
                            rep(profile, j + 1),
                        ),
                    ],
                );
            }
        }
        Fill::Patch => fill_patch(builder, context, layout, corner, track, &mut add),
        Fill::None | Fill::Weld | Fill::Shared | Fill::Absorb { .. } => {}
    }
}

/// A key identifying one vertex of a corner patch.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum GridKey {
    /// Point `index` of side `side` (a loop segment).
    Boundary(usize, usize),
    /// Point `index` of the spoke from side `side`'s midpoint.
    Spoke(usize, usize),
    Center,
    Interior(usize, usize, usize),
}

fn grid_key(n: usize, s: usize, i: usize, a: usize, b: usize) -> GridKey {
    let m = s / 2;
    let previous = (i + n - 1) % n;
    if a == 0 {
        GridKey::Boundary(i, b)
    } else if b == 0 {
        GridKey::Boundary(previous, s - a)
    } else if s.is_multiple_of(2) && a == m && b == m {
        GridKey::Center
    } else if s.is_multiple_of(2) && b == m {
        GridKey::Spoke(i, a)
    } else if s.is_multiple_of(2) && a == m {
        GridKey::Spoke(previous, b)
    } else {
        GridKey::Interior(i, a, b)
    }
}

fn fill_patch(
    builder: &mut MeshBuilder,
    context: &Context,
    layout: &Layout,
    corner: &Corner,
    track: bool,
    add: &mut impl FnMut(&mut MeshBuilder, Vec<(u32, DVec3, usize)>),
) {
    let n = layout.segments.len();
    let s = context.segments;
    let m = s / 2;
    let odd = s % 2;
    let sides: Vec<Profile> = corner.seg_profile.iter().flatten().copied().collect();
    if sides.len() != n {
        return;
    }
    let patch = Patch::new(&sides, context.spacing, s, layout.fan.position);
    let corner_points: Vec<Vec3> = (0..n)
        .map(|i| corner.bv_pos[layout.segments[i].0].as_vec3())
        .collect();
    let mut ids: FxHashMap<GridKey, (u32, DVec3)> = FxHashMap::default();
    let mut vertex = |builder: &mut MeshBuilder, i: usize, j: usize, k: usize| -> (u32, DVec3) {
        // Blender's vertex mesh equivalence: k past the middle belongs to
        // the next quadrant.
        let (i, a, b) = if k > m {
            ((i + 1) % n, s - k, j)
        } else {
            (i, j, k)
        };
        let key = grid_key(n, s, i, a, b);
        if let GridKey::Boundary(side, index) = key {
            return (corner.seg_ids[side][index], corner.seg_pos[side][index]);
        }
        if let Some(&found) = ids.get(&key) {
            return found;
        }
        let position = match key {
            GridKey::Spoke(side, index) => patch.point(side, index, m),
            GridKey::Center => patch.point(0, m, m),
            GridKey::Interior(i, a, b) => patch.point(i, a, b),
            GridKey::Boundary(..) => DVec3::ZERO,
        };
        let mix = if track {
            let weights = mean_value_weights(&corner_points, position.as_vec3());
            let parts: Vec<(&Mix, f64)> = weights
                .iter()
                .enumerate()
                .map(|(c, &w)| (&corner.bv_mix[layout.segments[c].0], f64::from(w)))
                .collect();
            blend(&parts)
        } else {
            Vec::new()
        };
        let id = builder.add_vertex(position.as_vec3(), &mix);
        ids.insert(key, (id, position));
        (id, position)
    };
    let home = |i: usize| corner.bv_home[layout.segments[i % n].0];
    for i in 0..n {
        for j in 0..m {
            for k in 0..m + odd {
                let quad = [(j, k), (j, k + 1), (j + 1, k + 1), (j + 1, k)];
                let points = quad
                    .iter()
                    .map(|&(jj, kk)| {
                        let (id, position) = vertex(builder, i, jj, kk);
                        let face = if kk > m { home(i + 1) } else { home(i) };
                        (id, position, face)
                    })
                    .collect();
                add(builder, points);
            }
        }
    }
    if odd == 1 {
        let points = (0..n)
            .map(|i| {
                let (id, position) = vertex(builder, i, m, m);
                (id, position, home(i))
            })
            .collect();
        add(builder, points);
    }
}
