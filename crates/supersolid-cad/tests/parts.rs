//! Whole parts at the sizes and placements people use.
mod common;
use common::*;
use glam::Vec3;
use std::f64::consts::PI;
use supersolid_cad::{check_closed_manifold, part_to_mesh};
use supersolid_core::FeatureOperation::{Cut, Join};
use supersolid_core::{
    ChamferFeature, EdgeRef, FaceRef, FeatureKind, PartData, PushPullFeature, SketchEntity,
};

const TURNED: Vec3 = Vec3::new(0.4, 0.2, -0.7);

/// A box of `size` on a turned plane, and its corners in document space with
/// coordinates of -1 and 1 across and 0 and 1 up.
struct Plate {
    size: Vec3,
    turn: Vec3,
}

impl Plate {
    fn body(&self, holes: Vec<SketchEntity>) -> FeatureKind {
        let mut outline = rectangle(self.size.x, self.size.y);
        outline.extend(holes);
        extrude(
            plane(Vec3::ZERO, self.turn, 0.0),
            outline,
            self.size.z,
            Join,
        )
    }

    fn at(&self, corner: (f32, f32, f32)) -> Vec3 {
        let plane = plane(Vec3::ZERO, self.turn, 0.0);
        let up = plane.x_axis.cross(plane.y_axis);
        let p = Vec3::from(corner) * self.size * Vec3::new(0.5, 0.5, 1.0) * MM;
        plane.x_axis * p.x + plane.y_axis * p.y + up * p.z
    }

    fn edge(&self, from: (f32, f32, f32), to: (f32, f32, f32)) -> EdgeRef {
        EdgeRef::line(self.at(from), self.at(to))
    }

    /// The edges around the top, one after the other.
    fn top(&self) -> Vec<EdgeRef> {
        let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
        (0..4)
            .map(|k| {
                let ((a, b), (c, d)) = (corners[k], corners[(k + 1) % 4]);
                self.edge((a, b, 1.0), (c, d, 1.0))
            })
            .collect()
    }

    fn volume(&self) -> f64 {
        self.size.as_dvec3().element_product()
    }
}

fn chamfer(edges: Vec<EdgeRef>, distance: f32) -> FeatureKind {
    FeatureKind::Chamfer(ChamferFeature {
        edges,
        distance: distance * MM,
        second_distance: None,
        tangent_chain: false,
    })
}

#[test]
fn chamfers_meet_in_mitres_every_time() {
    for scale in [1.0_f32, 20.0] {
        for size in [(100.0, 60.0, 8.0), (40.0, 40.0, 40.0), (200.0, 30.0, 5.0)] {
            for turn in [Vec3::ZERO, TURNED] {
                let plate = Plate {
                    size: Vec3::from(size) * scale,
                    turn,
                };
                let distance = 1.5 * scale;
                let name = format!("{size:?} times {scale}, turned by {turn}");
                let together = part(
                    &name,
                    vec![plate.body(vec![]), chamfer(plate.top(), distance)],
                );
                let mut one_by_one = vec![plate.body(vec![])];
                one_by_one.extend(
                    plate
                        .top()
                        .into_iter()
                        .take(1)
                        .map(|e| chamfer(vec![e], distance)),
                );
                let c = f64::from(distance);
                let around = f64::from((size.0 + size.1) * scale);
                let expected = plate.volume() - c * c * around + 4.0 / 3.0 * c.powi(3);
                let first = clean(&together);
                assert_closed(&name, &first, expected, 1.0e-6);
                // Six sides and four chamfers of two triangles each, and
                // nothing small in between.
                assert_eq!(first.faces.len(), 20, "{name}");
                for [a, b] in first.edges() {
                    let long = first.positions[a as usize].distance(first.positions[b as usize]);
                    assert!(long > distance * MM * 0.5, "{name}: an edge of {long} m");
                }
                for _ in 0..20 {
                    assert_eq!(clean(&together), first, "{name}");
                }
                let single = plate.volume() - c * c * 0.5 * f64::from(size.0 * scale);
                assert_closed(&name, &clean(&part(&name, one_by_one)), single, 1.0e-6);
            }
        }
    }
}

#[test]
fn chamfers_reach_around_corners_and_through_thin_plates() {
    for turn in [Vec3::ZERO, TURNED] {
        let cube = Plate {
            size: Vec3::splat(40.0),
            turn,
        };
        let signs = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
        let mut all = cube.top();
        for (k, (x, y)) in signs.into_iter().enumerate() {
            let (u, v) = signs[(k + 1) % 4];
            all.push(cube.edge((x, y, 0.0), (u, v, 0.0)));
            all.push(cube.edge((x, y, 0.0), (x, y, 1.0)));
        }
        // Three slices share a quarter of the cube of their distance.
        for distance in [2.0_f32, 12.0, 19.0] {
            let c = f64::from(distance);
            let expected = 64_000.0 - 6.0 * c * c * 40.0 + 6.0 * c.powi(3);
            let every = part(
                "Every edge",
                vec![cube.body(vec![]), chamfer(all.clone(), distance)],
            );
            assert_closed("every edge", &clean(&every), expected, 1.0e-6);
        }
        let thin = Plate {
            size: Vec3::new(200.0, 30.0, 5.0),
            turn,
        };
        for (distance, area) in [(3.0, 4.5), (5.0, 12.5), (6.0, 17.5)] {
            let edge = thin.edge((-1.0, 1.0, 1.0), (1.0, 1.0, 1.0));
            let cut = part(
                "Thin",
                vec![thin.body(vec![]), chamfer(vec![edge], distance)],
            );
            let expected = thin.volume() - 200.0 * area;
            assert_closed("thin plate", &clean(&cut), expected, 1.0e-6);
        }
        // Chamfers wider than half of the plate leave a ridge.
        let ridge = part("Ridge", vec![thin.body(vec![]), chamfer(thin.top(), 16.0)]);
        let result = regen(&ridge);
        assert!(result.issues.is_empty(), "{:?}", result.issues);
        assert_eq!(measure(&result.mesh.unwrap()).1, 0);
    }
}

#[test]
fn chamfers_beside_a_hole_are_cut_or_refused() {
    let plate = Plate {
        size: Vec3::new(100.0, 60.0, 8.0),
        turn: TURNED,
    };
    // The hole comes to 1 mm from the edge the chamfer takes 3 mm off.
    let body = plate.body(vec![circle((10.0, 25.0), 4.0)]);
    let alone = part(
        "One",
        vec![body.clone(), chamfer(vec![plate.top().remove(2)], 3.0)],
    );
    let steps = 2000;
    let shared: f64 = (0..steps)
        .map(|k| {
            // Chords of the hole along the edge, at distance `s` from it.
            let s = 3.0 * (f64::from(k) + 0.5) / f64::from(steps);
            let half = (16.0 - (5.0 - s) * (5.0 - s)).max(0.0).sqrt();
            2.0 * half * (3.0 - s) * 3.0 / f64::from(steps)
        })
        .sum();
    let drilled = plate.volume() - PI * 16.0 * 8.0;
    let result = regen(&alone);
    assert!(
        result.issues.iter().all(|issue| issue.warning),
        "{:?}",
        result.issues
    );
    let expected = drilled - 4.5 * 100.0 + shared;
    assert_closed("one", &result.mesh.unwrap(), expected, 3.0e-4);
    // Around corners such a cut works only sometimes, so it is refused.
    let all = part("All", vec![body, chamfer(plate.top(), 3.0)]);
    for _ in 0..5 {
        let result = regen(&all);
        assert_eq!(result.issues.len(), 1);
        assert!(
            result.issues[0].message.contains("reaches into a corner"),
            "{:?}",
            result.issues
        );
        assert_closed("all", &result.mesh.unwrap(), drilled, 1.0e-3);
    }
}

/// A plate with a hole whose right side is drawn as two lines.
fn split(scale: f32, turn: Vec3) -> FeatureKind {
    let corners = [
        (-50.0, -30.0),
        (50.0, -30.0),
        (50.0, 0.0),
        (50.0, 30.0),
        (-50.0, 30.0),
    ];
    let mut sketch = outline(&corners.map(|(x, y)| (x * scale, y * scale)));
    sketch.push(circle((-10.0 * scale, 0.0), 10.0 * scale));
    extrude(plane(Vec3::ZERO, turn, 0.0), sketch, 8.0 * scale, Join)
}

/// Push the side at `x`, picked at height `y`.
fn push(turn: Vec3, (x, y): (f32, f32), scale: f32, distance: f32) -> FeatureKind {
    let plane = plane(Vec3::ZERO, turn, 0.0);
    let normal = plane.x_axis * x.signum();
    let up = plane.x_axis.cross(plane.y_axis);
    let point = (plane.x_axis * x + plane.y_axis * y + up * 4.0) * scale * MM;
    FeatureKind::PushPull(PushPullFeature {
        face: FaceRef { point, normal },
        distance: distance * scale * MM,
    })
}

#[test]
fn a_side_drawn_as_two_lines_stays_two_sides() {
    let flat = (6000.0 - PI * 100.0) * 8.0;
    for scale in [0.05_f32, 1.0, 20.0] {
        for turn in [Vec3::ZERO, TURNED] {
            let cube = f64::from(scale).powi(3);
            for distance in [6.0_f32, -6.0, 45.0] {
                let name = format!("half a side at {scale}, turned by {turn}, by {distance}");
                let half = part(
                    &name,
                    vec![
                        split(scale, turn),
                        push(turn, (50.0, 15.0), scale, distance),
                    ],
                );
                let expected = (flat + 240.0 * f64::from(distance)) * cube;
                assert_closed(&name, &clean(&half), expected, 4.0e-4);
            }
            // The far side is one line and moves as a whole.
            let name = format!("a whole side at {scale}, turned by {turn}");
            let whole = part(
                &name,
                vec![split(scale, turn), push(turn, (-50.0, 0.0), scale, 6.0)],
            );
            let expected = (flat + 480.0 * 6.0) * cube;
            assert_closed(&name, &clean(&whole), expected, 4.0e-4);
        }
    }
}

#[test]
fn pushes_that_meet_something_still_cut() {
    // The half side goes 20 mm past the hole's nearest point.
    let deep = part(
        "Deep",
        vec![split(1.0, TURNED), push(TURNED, (50.0, 15.0), 1.0, -55.0)],
    );
    let steps = 4000;
    // What is left of the hole's upper half beyond x = -5.
    let gone: f64 = (0..steps)
        .map(|k| {
            let x = 5.0 * (f64::from(k) + 0.5) / f64::from(steps) + 5.0;
            (100.0 - x * x).sqrt() * 5.0 / f64::from(steps)
        })
        .sum();
    let expected = (6000.0 - PI * 100.0 - 55.0 * 30.0 + gone) * 8.0;
    let result = regen(&deep);
    match result.issues.iter().find(|issue| !issue.warning) {
        None => assert_closed("deep", &result.mesh.unwrap(), expected, 1.0e-3),
        // Never a wrong shape without a word.
        Some(issue) => assert!(issue.message.contains("push/pull"), "{issue:?}"),
    }
}

/// A rod or tube with a bore across it that misses its axis.
struct CrossBored {
    radius: f32,
    inner: Option<f32>,
    length: f32,
    bore: f32,
    aside: f32,
}

impl CrossBored {
    fn part(&self, angle: f32, scale: f32) -> PartData {
        let rod = |radius: f32, length: f32| cylinder(radius * scale, length * scale);
        let mut features = vec![placed(
            rod(self.radius, self.length),
            Vec3::ZERO,
            Vec3::ZERO,
            Join,
        )];
        if let Some(inner) = self.inner {
            let bore = rod(inner, self.length * 1.5);
            features.push(placed(bore, Vec3::ZERO, Vec3::ZERO, Cut));
        }
        features.push(placed(
            rod(self.bore, self.radius * 4.0),
            Vec3::new(angle.sin(), 0.0, angle.cos()) * self.aside * scale,
            Vec3::new(0.0, angle, std::f32::consts::FRAC_PI_2),
            Cut,
        ));
        let Self { inner, aside, .. } = self;
        part(
            &format!("bore at {angle}, {aside} aside, inner {inner:?}, scale {scale}"),
            features,
        )
    }
}

#[test]
fn rods_with_a_bore_beside_their_axis_are_closed() {
    // The edges of the two ends of the bore come close to each other and to
    // the seams of the rod, in another way at every angle. At the two angles
    // with many digits they pass over a seam by less than a micrometre.
    let mut parts = Vec::new();
    for aside in [1.2, -1.2] {
        for inner in [None, Some(11.0)] {
            let rod = CrossBored {
                radius: 14.6,
                inner,
                length: 80.0,
                bore: 10.85,
                aside,
            };
            for scale in [0.05, 1.0, 20.0] {
                let angles = (0..40).map(|k| -3.1 + 0.155 * k as f32);
                let angles = angles.chain([0.690_799_95, -2.386_400_2]);
                parts.extend(angles.map(|angle| rod.part(angle, scale)));
            }
        }
        let tube = CrossBored {
            radius: 5.1,
            inner: Some(1.6),
            length: 30.0,
            bore: 1.8,
            aside: aside / 0.75,
        };
        let angles = (0..30).map(|k| -2.01 + 0.001 * k as f32);
        parts.extend(angles.map(|angle| tube.part(angle, 1.0)));
    }
    let mut failed = Vec::new();
    for rod in &parts {
        let name = &rod.name;
        let result = regen(rod);
        let (volume, open) = measure(&result.mesh.unwrap());
        if volume <= 0.0 || open > 0 || result.issues.iter().any(|issue| !issue.warning) {
            failed.push(format!("{name}: {open} open edges, {:?}", result.issues));
        }
        // Tools for meshes only take one that is a solid.
        let mesh = part_to_mesh(rod).unwrap();
        if let Err(reason) = check_closed_manifold(&mesh) {
            failed.push(format!("{name}: {reason}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
fn large_turned_plates_take_their_holes() {
    // A corner that is solved for to a millionth of a millimetre leaves the
    // arc of a hole several metres wide too far off its wall for the next cut.
    let mut random = Random(3);
    for size in [1000.0_f32; 24].into_iter().chain([10.0; 6]) {
        let mut turn = |limit: f32| random.between(-limit, limit);
        let origin = Vec3::new(turn(10.0), turn(10.0), turn(10.0)) * size;
        let rotation = Vec3::new(turn(3.0), turn(1.5), turn(3.0));
        let holes = [(-4.0, -2.0), (4.0, -2.0), (4.0, 2.0), (-4.0, 2.0)]
            .map(|(x, y)| circle((x * size, y * size), 0.3 * size));
        let outline = rounded(10.0 * size, 6.0 * size, size);
        let depth = 0.8 * size;
        let name = format!("plate of {size} at {origin} turned {rotation}");
        let plate = part(
            &name,
            vec![
                extrude(plane(origin, rotation, 0.0), outline, depth, Join),
                extrude(plane(origin, rotation, depth), holes.to_vec(), depth, Cut),
            ],
        );
        let area = 60.0 - (4.0 - PI) - 4.0 * PI * 0.3 * 0.3;
        let volume = area * 0.8 * f64::from(size).powi(3);
        assert_closed(&name, &clean(&plate), volume, 2.0e-3);
    }
}
