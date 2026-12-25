//! Mesh::unwrap: split into seam charts, make each a disc, flatten it (ABF++
//! or LSCM, with a convex fallback that never folds), normalize texel
//! density, then pack.
use super::{
    ChartReport, ChartSolver, PackOptions, UnionFind, UnwrapMethod, UnwrapOptions, UnwrapReport,
    UvWork, abf,
    chart::{Chart, fill_hole, loop_length, triangle_angles},
    check_aspect, check_margin, collect_groups, edge_seams, glue_partners,
    lscm::{clamp_angles, convex_layout, farthest_pair, planar_guess, solve_from_angles},
    metrics::{Quality, count_flips, measure},
    pack::{align_islands, pack_islands},
    target_faces,
};
use crate::{Mesh, MeshTopology};
use anyhow::{Result, ensure};
use glam::{DVec2, DVec3};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

impl UnwrapOptions {
    fn check(&self) -> Result<()> {
        check_margin(self.margin)?;
        check_aspect(self.correct_aspect, self.aspect_ratio)?;
        ensure!(
            (1..=1000).contains(&self.iterations),
            "Unwrap iterations must be between 1 and 1000"
        );
        Ok(())
    }
}

/// A flattened chart: UVs per local vertex and how they were made.
struct Flattened {
    uv: Vec<DVec2>,
    solver: ChartSolver,
    iterations: usize,
    flipped: usize,
}

impl Mesh {
    /// Unwrap `faces` (empty means every face) into the active UV map
    /// (created as "UVMap" if missing), like Blender's UV > Unwrap.
    ///
    /// The faces are split into charts at seams, non-manifold edges,
    /// inconsistently wound edges and the border of the face set
    /// ([`Mesh::seam_charts`]). Each chart is flattened on its own:
    ///
    /// - Charts that are not discs are cut first. A closed chart without
    ///   seams (a sphere) is cut along the shortest path between its two
    ///   farthest vertices, and one with a single seam edge from there to the
    ///   vertex farthest from it; a chart with handles (a torus) along a tree-cotree
    ///   cut graph. The number of cut edges is reported.
    /// - N-gons are triangulated internally; the stored UVs stay per original
    ///   face corner, so every face keeps one UV per corner.
    /// - Holes can be filled virtually (`fill_holes`) so the solve keeps their
    ///   shape. The two pinned vertices are the farthest pair on the outer
    ///   boundary.
    /// - [`UnwrapMethod::AngleBased`] runs ABF++ (bounded Newton iteration)
    ///   then lays the triangles out from the solved angles;
    ///   [`UnwrapMethod::Conformal`] runs LSCM. Both lay out by sparse least
    ///   squares (conjugate gradients on the normal equations, Jacobi
    ///   preconditioned, f64, bounded and deterministic). If ABF does not
    ///   converge, LSCM is used; if the result has flipped triangles, LSCM
    ///   and then a convex (Tutte) embedding are tried, so a disc chart never
    ///   folds over itself.
    ///
    /// Each chart is scaled so its UV area equals its 3D area (uniform texel
    /// density), U is divided by the aspect ratio when `correct_aspect` is
    /// set, and the charts are packed into the unit square with `margin`
    /// (see [`Mesh::pack_uv_islands`]). Only the target faces' corners change.
    /// Fails without changing the mesh on an invalid mesh, face index or
    /// option.
    pub fn unwrap(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &UnwrapOptions,
    ) -> Result<UnwrapReport> {
        self.unwrap_cancellable(faces, options, &AtomicBool::new(false))
    }

    /// [`Mesh::unwrap`] for a background thread: large charts take seconds,
    /// and setting `cancel` makes it fail soon after, without changing the
    /// mesh.
    pub fn unwrap_cancellable(
        &mut self,
        faces: &BTreeSet<usize>,
        options: &UnwrapOptions,
        cancel: &AtomicBool,
    ) -> Result<UnwrapReport> {
        options.check()?;
        self.validate()?;
        let targets = target_faces(self, faces)?;
        let mut mask = vec![false; self.faces.len()];
        for &face in &targets {
            mask[face] = true;
        }
        let topology = MeshTopology::new(self);
        let seams = edge_seams(self, &topology);
        let partners = glue_partners(&topology, &mask, &seams);
        let mut sets = UnionFind::new(self.faces.len());
        for &[a, b] in &partners {
            if a != u32::MAX {
                sets.union(
                    topology.corner_face(a as usize),
                    topology.corner_face(b as usize),
                );
            }
        }
        let charts = collect_groups(&mut sets, &mask);
        let mut slot = vec![u32::MAX; self.faces.len()];
        for chart in &charts {
            for (index, &face) in chart.iter().enumerate() {
                slot[face] = index as u32;
            }
        }
        let mut cut = vec![false; topology.edge_count()];
        let mut work = UvWork::new(self);
        let mut report = UnwrapReport::default();
        for faces in &charts {
            let (chart, uv, chart_report) = unwrap_chart(
                self,
                &topology,
                faces.clone(),
                &slot,
                &partners,
                &mut cut,
                options,
                cancel,
            )?;
            for (index, &face) in chart.faces.iter().enumerate() {
                let start = chart.face_offsets[index];
                for (k, value) in work.uvs[face].iter_mut().enumerate() {
                    let point = uv[chart.corner_vertex[start + k] as usize];
                    *value = point.as_vec2();
                }
            }
            report.charts.push(chart_report);
        }
        // Charts keep their shape in texels; U is divided by the aspect.
        let aspect = if options.correct_aspect {
            f64::from(options.aspect_ratio)
        } else {
            1.0
        };
        if options.pack {
            pack_islands(
                &mut work.uvs,
                &charts,
                &PackOptions {
                    margin: options.margin,
                    rotate: true,
                    scale: true,
                },
                aspect,
            )?;
        } else {
            // Keep relative texel density; the largest chart fits the square.
            let extent = align_islands(&mut work.uvs, &charts);
            let side = (extent.x / aspect).max(extent.y);
            if side > 0.0 {
                let scale = DVec2::new(1.0 / (side * aspect), 1.0 / side).as_vec2();
                for &face in &targets {
                    for uv in &mut work.uvs[face] {
                        *uv *= scale;
                    }
                }
            }
        }
        work.commit(self)?;
        Ok(report)
    }
}

fn bounds(uv: &[DVec2]) -> (DVec2, DVec2) {
    uv.iter().fold(
        (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY)),
        |(low, high), &p| (low.min(p), high.max(p)),
    )
}

/// Flatten one chart. Returns the chart, UVs per local vertex (scaled to the
/// chart's 3D area, lower left corner at the origin) and its report.
#[allow(clippy::too_many_arguments)]
fn unwrap_chart(
    mesh: &Mesh,
    topology: &MeshTopology,
    faces: Vec<usize>,
    slot: &[u32],
    partners: &[[u32; 2]],
    cut: &mut [bool],
    options: &UnwrapOptions,
    cancel: &AtomicBool,
) -> Result<(Chart, Vec<DVec2>, ChartReport)> {
    let mut chart = Chart::build(mesh, topology, faces.clone(), slot, partners, cut)?;
    let mut cut_edges = 0;
    // A closed chart needs a cut, and a cut of one edge needs to go on.
    for step in 0..2 {
        let edges = match step {
            0 if !chart.is_disc() => chart.cut_edges(),
            1 if chart.is_slit() => chart.slit_extension(),
            _ => continue,
        };
        cut_edges += edges.len();
        for &edge in &edges {
            cut[edge as usize] = true;
        }
        chart = Chart::build(mesh, topology, faces.clone(), slot, partners, cut)?;
        ensure!(
            chart.is_disc(),
            "Could not cut a closed UV chart into a disc; mark seams on it"
        );
    }
    let (triangles, _) = chart.triangulate(mesh);
    let real = triangles.len();
    let positions = &chart.positions;
    // The longest loop is the outer boundary; the others are holes, and so is
    // a single cut edge however long: it encloses nothing.
    let outer = (0..chart.loops.len())
        .max_by(|&a, &b| {
            let encloses = |index: usize| chart.loops[index].len() > 2;
            encloses(a)
                .cmp(&encloses(b))
                .then(
                    loop_length(&chart.loops[a], positions)
                        .total_cmp(&loop_length(&chart.loops[b], positions)),
                )
                .then(b.cmp(&a))
        })
        .unwrap_or(0);
    let mut filled = triangles.clone();
    let mut boundary = vec![false; positions.len()];
    let mut holes_filled = 0;
    let mut all_filled = triangles.clone();
    for (index, boundary_loop) in chart.loops.iter().enumerate() {
        let fill = if index == outer {
            Vec::new()
        } else {
            fill_hole(boundary_loop, positions)
        };
        if index != outer {
            all_filled.extend_from_slice(&fill);
        }
        if options.fill_holes && !fill.is_empty() {
            filled.extend_from_slice(&fill);
            holes_filled += 1;
        } else {
            for &vertex in boundary_loop {
                boundary[vertex as usize] = true;
            }
        }
    }
    let angles = |triangles: &[[u32; 3]]| -> Vec<[f64; 3]> {
        triangles
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|v| positions[v as usize]);
                clamp_angles(triangle_angles(a, b, c))
            })
            .collect()
    };
    let angles_3d = angles(&filled);
    let outer_loop = chart.loops.get(outer).cloned().unwrap_or_default();
    let pins = farthest_pair(&outer_loop, positions);
    ensure!(pins[0] != pins[1], "UV chart boundary is degenerate");
    let initial = planar_guess(positions, &filled, pins);
    let mut best: Option<Flattened> = None;
    let consider = |candidate: Flattened, best: &mut Option<Flattened>| -> bool {
        let done = candidate.flipped == 0;
        if best.as_ref().is_none_or(|b| candidate.flipped < b.flipped) {
            *best = Some(candidate);
        }
        done
    };
    let mut done = false;
    if options.method == UnwrapMethod::AngleBased {
        let interior: Vec<bool> = boundary.iter().map(|b| !b).collect();
        if let Some(solution) = abf::solve(
            &filled,
            &angles_3d,
            &interior,
            options.iterations as usize,
            cancel,
        ) {
            let (uv, _) = solve_from_angles(&filled, &solution.angles, pins, &initial, cancel);
            let flipped = count_flips(&triangles, &uv);
            done = consider(
                Flattened {
                    uv,
                    solver: ChartSolver::AngleBased,
                    iterations: solution.iterations,
                    flipped,
                },
                &mut best,
            );
        }
    }
    if !done {
        let (uv, stats) = solve_from_angles(&filled, &angles_3d, pins, &initial, cancel);
        let flipped = count_flips(&triangles, &uv);
        done = consider(
            Flattened {
                uv,
                solver: ChartSolver::Conformal,
                iterations: stats.iterations,
                flipped,
            },
            &mut best,
        );
    }
    if !done {
        let disc_angles = angles(&all_filled);
        if let Some((uv, stats)) =
            convex_layout(&all_filled, &disc_angles, positions, &outer_loop, cancel)
        {
            let flipped = count_flips(&triangles, &uv);
            consider(
                Flattened {
                    uv,
                    solver: ChartSolver::Convex,
                    iterations: stats.iterations,
                    flipped,
                },
                &mut best,
            );
        }
    }
    // The solvers stop where they are, so what they returned is not a result.
    ensure!(!cancel.load(Relaxed), "Unwrap cancelled");
    let flattened = best.ok_or_else(|| anyhow::anyhow!("UV chart could not be flattened"))?;
    let mut uv = flattened.uv;
    ensure!(
        uv.iter().all(|p| p.is_finite()),
        "UV unwrap produced a non-finite coordinate"
    );
    // Scale to the chart's 3D area and move to the origin.
    let mut samples: Vec<_> = triangles[..real]
        .iter()
        .map(|t| (t.map(|v| positions[v as usize]), t.map(|v| uv[v as usize])))
        .collect();
    let area_3d: f64 = samples
        .iter()
        .map(|([a, b, c], _)| 0.5 * (*b - *a).cross(*c - *a).length())
        .sum();
    let area_uv: f64 = samples
        .iter()
        .map(|(_, [a, b, c])| 0.5 * (*b - *a).perp_dot(*c - *a))
        .sum::<f64>()
        .abs();
    let (low, high) = bounds(&uv);
    // Folded onto a line, its scale would be meaningless and shrink every
    // other chart it is packed with to nothing.
    let spread = positions.iter().fold(
        (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
        |(low, high), &p| (low.min(p), high.max(p)),
    );
    ensure!(
        area_uv * (spread.1 - spread.0).length_squared()
            > 1.0e-9 * area_3d * (high - low).length_squared(),
        "Could not flatten a part of the mesh; mark more seams on it"
    );
    let scale = (area_3d / area_uv).sqrt();
    for p in &mut uv {
        *p = (*p - low) * scale;
    }
    for (sample, t) in samples.iter_mut().zip(&triangles) {
        sample.1 = t.map(|v| uv[v as usize]);
    }
    let quality: Quality = measure(&samples);
    let report = ChartReport {
        faces: chart.faces.clone(),
        solver: flattened.solver,
        triangles: real,
        flipped: quality.flipped,
        holes_filled,
        cut_edges,
        iterations: flattened.iterations,
        angle_distortion_mean: quality.angle_mean as f32,
        angle_distortion_max: quality.angle_max as f32,
        area_distortion_mean: quality.area_mean as f32,
        area_distortion_max: quality.area_max as f32,
    };
    Ok((chart, uv, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Primitive;

    /// Never called off.
    static RUN: AtomicBool = AtomicBool::new(false);

    /// The single chart of `mesh` (all faces), cut into a disc.
    fn disc_chart(mesh: &Mesh) -> (Chart, Vec<[u32; 3]>, Vec<[f64; 3]>) {
        let topology = MeshTopology::new(mesh);
        let mask = vec![true; mesh.faces.len()];
        let partners = glue_partners(&topology, &mask, &edge_seams(mesh, &topology));
        let slot: Vec<u32> = (0..mesh.faces.len() as u32).collect();
        let faces: Vec<usize> = (0..mesh.faces.len()).collect();
        let mut cut = vec![false; topology.edge_count()];
        let mut chart =
            Chart::build(mesh, &topology, faces.clone(), &slot, &partners, &cut).unwrap();
        if !chart.is_disc() {
            for edge in chart.cut_edges() {
                cut[edge as usize] = true;
            }
            chart = Chart::build(mesh, &topology, faces, &slot, &partners, &cut).unwrap();
        }
        assert!(chart.is_disc());
        let (triangles, _) = chart.triangulate(mesh);
        let angles = triangles
            .iter()
            .map(|t| {
                let [a, b, c] = t.map(|v| chart.positions[v as usize]);
                clamp_angles(triangle_angles(a, b, c))
            })
            .collect();
        (chart, triangles, angles)
    }

    #[test]
    fn convex_fallback_never_folds_a_curved_disc() {
        for primitive in [Primitive::Sphere, Primitive::Torus, Primitive::Cube] {
            let mesh = Mesh::primitive(primitive);
            let (chart, triangles, angles) = disc_chart(&mesh);
            assert_eq!(chart.loops.len(), 1);
            let (uv, stats) =
                convex_layout(&triangles, &angles, &chart.positions, &chart.loops[0], &RUN)
                    .unwrap();
            assert!(stats.converged, "{primitive:?}");
            assert_eq!(count_flips(&triangles, &uv), 0, "{primitive:?}");
            for t in &triangles {
                let [a, b, c] = t.map(|v| uv[v as usize]);
                assert!((b - a).perp_dot(c - a) > 0.0, "{primitive:?}: degenerate");
            }
        }
    }

    #[test]
    fn abf_satisfies_its_constraints() {
        for primitive in [Primitive::Sphere, Primitive::Torus] {
            let mesh = Mesh::primitive(primitive);
            let (chart, triangles, angles) = disc_chart(&mesh);
            let mut interior = vec![true; chart.positions.len()];
            for boundary in &chart.loops {
                for &v in boundary {
                    interior[v as usize] = false;
                }
            }
            let solution = abf::solve(&triangles, &angles, &interior, 20, &RUN).unwrap();
            assert!(solution.iterations > 0 && solution.iterations <= 20);
            let mut sums = vec![0.0; interior.len()];
            for (t, a) in triangles.iter().zip(&solution.angles) {
                assert!((a.iter().sum::<f64>() - std::f64::consts::PI).abs() < 1e-7);
                for k in 0..3 {
                    sums[t[k] as usize] += a[k];
                }
            }
            for (v, sum) in sums.iter().enumerate() {
                if interior[v] {
                    assert!((sum - std::f64::consts::TAU).abs() < 1e-7, "{primitive:?}");
                }
            }
        }
    }

    #[test]
    fn planar_charts_need_no_abf_iterations() {
        let mesh = Mesh::primitive(Primitive::Plane);
        let (chart, triangles, angles) = disc_chart(&mesh);
        let interior = vec![false; chart.positions.len()];
        let solution = abf::solve(&triangles, &angles, &interior, 20, &RUN).unwrap();
        assert_eq!(solution.iterations, 0);
    }
}
