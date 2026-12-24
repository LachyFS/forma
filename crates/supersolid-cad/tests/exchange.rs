//! Parts written to STEP and read back.
mod common;
use common::*;
use glam::{DVec3, Mat4, Vec3};
use std::f32::consts::FRAC_PI_2;
use std::f64::consts::PI;
use std::time::Duration;
use supersolid_cad::import_step;
use supersolid_core::FeatureOperation::{Cut, Join};
use supersolid_core::{CombineFeature, Feature, FeatureKind, PartData, PrimitiveShape, ToolBody};

/// The part as read back must be closed and hold `expected` cubic millimetres.
#[track_caller]
fn reads_back(name: &str, part: &PartData, transform: Mat4, expected: f64) {
    let back = round_trip(part, transform).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_closed(name, &clean(&back), expected, 6.0e-3);
}

/// A plate with a bore beside its middle, and its volume.
fn drilled() -> (Vec<FeatureKind>, f64) {
    let features = vec![
        placed(block(60.0, 10.0, 40.0), Vec3::ZERO, Vec3::ZERO, Join),
        placed(
            cylinder(8.0, 30.0),
            Vec3::new(5.0, 0.0, 3.0),
            Vec3::ZERO,
            Cut,
        ),
    ];
    (features, 24_000.0 - PI * 640.0)
}

/// Transforms and what they multiply volumes by. Circles become ellipses in
/// the last three.
fn placements() -> [(&'static str, Mat4, f64); 6] {
    let turn = Mat4::from_rotation_translation(
        glam::Quat::from_euler(glam::EulerRot::XYZ, 0.7, -0.4, 2.1),
        Vec3::new(0.13, -0.045, 0.012),
    );
    let scale = |x, y, z| Mat4::from_scale(Vec3::new(x, y, z));
    let slant = Mat4::from_cols(
        glam::Vec4::X,
        glam::Vec4::new(0.3, 1.0, 0.0, 0.0),
        glam::Vec4::Z,
        glam::Vec4::W,
    );
    [
        ("mirrored", scale(-1.0, 1.0, 1.0), 1.0),
        ("mirrored and turned", turn * scale(1.0, 1.0, -1.0), 1.0),
        ("half as large", turn * scale(0.5, 0.5, 0.5), 0.125),
        ("stretched", scale(2.0, 1.0, 1.0), 2.0),
        ("squeezed and mirrored", turn * scale(2.0, -1.0, 0.5), 1.0),
        ("slanted", slant, 1.0),
    ]
}

#[test]
fn round_faces_survive_every_placement() {
    let cone = PrimitiveShape::Cone {
        bottom_radius: 10.0 * MM,
        top_radius: 5.0 * MM,
        height: 12.0 * MM,
    };
    let ground = plane(Vec3::ZERO, Vec3::ZERO, 0.0);
    let (plate, plate_volume) = drilled();
    let shapes = [
        (
            "rounded plate",
            vec![extrude(ground, rounded(60.0, 40.0, 10.0), 8.0, Join)],
            (2000.0 + PI * 100.0) * 8.0,
        ),
        (
            "cone",
            vec![placed(cone, Vec3::ZERO, Vec3::ZERO, Join)],
            PI * 4.0 * 175.0,
        ),
        ("drilled plate", plate, plate_volume),
    ];
    for (name, features, volume) in shapes {
        for (how, transform, factor) in placements() {
            let name = format!("{name}, {how}");
            reads_back(
                &name,
                &part(&name, features.clone()),
                transform,
                volume * factor,
            );
        }
    }
}

#[test]
fn combined_tools_export_however_they_are_scaled() {
    for (how, transform, factor) in placements() {
        let (features, volume) = drilled();
        let features = features
            .into_iter()
            .zip(90..)
            .map(|(kind, id)| Feature::new(id, "Tool", kind))
            .collect();
        let tool = ToolBody {
            name: "Tool".into(),
            transform,
            features,
        };
        let far = Vec3::new(500.0, 0.0, 0.0);
        let mut whole = part(
            how,
            vec![
                placed(block(10.0, 10.0, 10.0), far, Vec3::ZERO, Join),
                FeatureKind::Combine(CombineFeature {
                    operation: Join,
                    tools: vec![tool],
                }),
            ],
        );
        whole.next_feature_id = 200;
        let expected = volume * factor + 1000.0;
        assert_closed(how, &clean(&whole), expected, 6.0e-3);
        reads_back(how, &whole, Mat4::IDENTITY, expected);
    }
}

#[test]
fn crossed_bores_of_one_size_export_in_time() {
    // Dividing their edges could go on for ever, about once in twenty times.
    for (size, times) in [(0.02_f32, 40), (0.1, 15), (1.0, 15), (20.0, 15)] {
        let bore = |turn| placed(cylinder(10.0 * size, 80.0 * size), Vec3::ZERO, turn, Cut);
        let cube = block(60.0 * size, 60.0 * size, 60.0 * size);
        let crossed = part(
            "Crossed bores",
            vec![
                placed(cube, Vec3::ZERO, Vec3::ZERO, Join),
                bore(Vec3::ZERO),
                bore(Vec3::X * FRAC_PI_2),
            ],
        );
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..times {
                let written = round_trip(&crossed, Mat4::IDENTITY).map(|_| ());
                if done.send(written).is_err() {
                    return;
                }
            }
        });
        for _ in 0..times {
            finished
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| panic!("the export hangs at {size}"))
                .unwrap_or_else(|error| panic!("{size}: {error}"));
        }
    }
}

/// Parts whose files need more than single flat and turned faces, with their
/// volumes.
fn difficult(scale: f32) -> Vec<(String, PartData, f64)> {
    let s = scale;
    let cube = f64::from(s).powi(3);
    let block_of =
        |x: f32, y: f32, z: f32| placed(block(x * s, y * s, z * s), Vec3::ZERO, Vec3::ZERO, Join);
    let ball = |r: f32, at: Vec3| placed(sphere(r * s), at * s, Vec3::ZERO, Cut);
    let rod =
        |r: f32, length: f32| placed(cylinder(r * s, length * s), Vec3::ZERO, Vec3::ZERO, Join);
    let ring = PrimitiveShape::Torus {
        major_radius: 50.0 * s * MM,
        minor_radius: 0.5 * s * MM,
    };
    let across = Vec3::Z * FRAC_PI_2;
    // What two rods of 10 and 8 mm that meet at a right angle share, half
    // way through.
    let steps = 20_000;
    let shared: f64 = (0..steps)
        .map(|k| {
            let x: f64 = 8.0 * ((f64::from(k) + 0.5) / f64::from(steps) * 2.0 - 1.0);
            2.0 * (64.0 - x * x).sqrt() * (100.0 - x * x).sqrt() * 16.0 / f64::from(steps)
        })
        .sum();
    let ball_volume = 4.0 / 3.0 * PI;
    let cases = [
        (
            "a void",
            vec![block_of(60.0, 60.0, 60.0), ball(20.0, Vec3::ZERO)],
            216_000.0 - ball_volume * 8000.0,
        ),
        (
            "a dimple",
            vec![
                block_of(60.0, 20.0, 60.0),
                ball(12.0, Vec3::new(3.0, 14.0, 5.0)),
            ],
            72_000.0 - PI * 64.0 * 28.0 / 3.0,
        ),
        (
            "a T of two rods",
            vec![
                rod(10.0, 80.0),
                placed(
                    cylinder(8.0 * s, 50.0 * s),
                    Vec3::X * 25.0 * s,
                    across,
                    Join,
                ),
            ],
            PI * 8000.0 + PI * 64.0 * 50.0 - shared,
        ),
        ("a thin rod", vec![rod(0.2, 100.0)], PI * 4.0),
        (
            "a thin ring",
            vec![placed(ring, Vec3::ZERO, Vec3::ZERO, Join)],
            2.0 * PI * PI * 50.0 * 0.25,
        ),
    ];
    cases
        .into_iter()
        .map(|(name, features, volume)| {
            let name = format!("{name} at {scale}");
            let part = part(&name, features);
            (name, part, volume * cube)
        })
        .collect()
}

#[test]
fn difficult_parts_read_back_closed() {
    for scale in [0.05, 1.0, 20.0] {
        for (name, part, volume) in difficult(scale) {
            reads_back(&name, &part, Mat4::IDENTITY, volume);
        }
    }
}

#[test]
fn crossed_rods_read_back_closed() {
    let mut random = Random(0x5eed);
    for k in 0..80 {
        let scale = [0.05, 1.0, 20.0][k % 3];
        let radius = random.between(3.0, 20.0) * scale;
        let bore = radius * random.between(0.2, 0.95);
        let aside = (radius - bore) * random.between(-0.8, 0.8);
        let turn = random.between(-3.0, 3.0);
        let rod = part(
            &format!("rod {k}"),
            vec![
                placed(cylinder(radius, radius * 5.0), Vec3::ZERO, Vec3::ZERO, Join),
                placed(
                    cylinder(bore, radius * 4.0),
                    Vec3::new(turn.sin(), 0.0, turn.cos()) * aside,
                    Vec3::new(0.0, turn, FRAC_PI_2),
                    Cut,
                ),
            ],
        );
        let shown = clean(&rod);
        let (volume, open) = measure(&shown);
        assert_eq!(open, 0, "rod {k}");
        reads_back(&format!("rod {k}"), &rod, Mat4::IDENTITY, volume);
    }
}

#[test]
fn large_parts_read_back_closed() {
    let turned = Vec3::new(0.4, 0.2, -0.7);
    for s in [500.0_f32, 1000.0] {
        let mut sketch = rounded(100.0 * s, 60.0 * s, 10.0 * s);
        for (x, y) in [(-30.0, -15.0), (30.0, -15.0), (30.0, 15.0), (-30.0, 15.0)] {
            sketch.push(circle((x * s, y * s), 6.0 * s));
        }
        let plate = part(
            "A large plate",
            vec![extrude(
                plane(Vec3::ZERO, turned, 0.0),
                sketch,
                8.0 * s,
                Join,
            )],
        );
        let area = 6000.0 - 400.0 + PI * 100.0 - PI * 144.0;
        let volume = area * 8.0 * f64::from(s).powi(3);
        for (how, transform, factor) in placements() {
            let name = format!("a plate of {} m, {how}", s * 0.1);
            reads_back(&name, &plate, transform, volume * factor);
        }
        let rod = part(
            "A large rod",
            vec![
                placed(cylinder(10.0 * s, 100.0 * s), Vec3::ZERO, turned, Join),
                placed(
                    cylinder(4.0 * s, 60.0 * s),
                    Vec3::ZERO,
                    turned + Vec3::Z * 1.5,
                    Cut,
                ),
            ],
        );
        let (volume, _) = measure(&clean(&rod));
        reads_back("a large rod", &rod, Mat4::IDENTITY, volume);
    }
}

/// A STEP file written by hand, entity by entity.
struct File {
    entities: Vec<String>,
    corners: Vec<(usize, DVec3)>,
    faces: Vec<usize>,
}

/// An edge and whether a loop runs along it from its start to its end.
type Along = (usize, bool);

impl File {
    fn new() -> Self {
        Self {
            entities: vec!["( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) )".into()],
            corners: Vec::new(),
            faces: Vec::new(),
        }
    }

    fn add(&mut self, entity: String) -> usize {
        self.entities.push(entity);
        self.entities.len()
    }

    fn triple(&mut self, kind: &str, p: DVec3) -> usize {
        self.add(format!("{kind}('',({:?},{:?},{:?}))", p.x, p.y, p.z))
    }

    /// Axes at `o` with the third one along `z`.
    fn axes(&mut self, o: DVec3, z: DVec3, x: DVec3) -> usize {
        let o = self.triple("CARTESIAN_POINT", o);
        let z = self.triple("DIRECTION", z);
        let x = self.triple("DIRECTION", x);
        self.add(format!("AXIS2_PLACEMENT_3D('',#{o},#{z},#{x})"))
    }

    fn corner(&mut self, p: DVec3) -> usize {
        let at = self.triple("CARTESIAN_POINT", p);
        let id = self.add(format!("VERTEX_POINT('',#{at})"));
        self.corners.push((id, p));
        self.corners.len() - 1
    }

    fn edge(&mut self, a: usize, b: usize, curve: usize) -> usize {
        let (a, b) = (self.corners[a].0, self.corners[b].0);
        self.add(format!("EDGE_CURVE('',#{a},#{b},#{curve},.T.)"))
    }

    fn line(&mut self, a: usize, b: usize) -> usize {
        let (from, to) = (self.corners[a].1, self.corners[b].1);
        let start = self.triple("CARTESIAN_POINT", from);
        let way = self.triple("DIRECTION", (to - from).normalize());
        let vector = self.add(format!("VECTOR('',#{way},1.)"));
        let line = self.add(format!("LINE('',#{start},#{vector})"));
        self.edge(a, b, line)
    }

    /// Part of a circle around the vertical axis, counter clockwise from
    /// above.
    fn arc(&mut self, a: usize, b: usize, height: f64, radius: f64) -> usize {
        let axes = self.axes(DVec3::Z * height, DVec3::Z, DVec3::X);
        let circle = self.add(format!("CIRCLE('',#{axes},{radius:?})"));
        self.edge(a, b, circle)
    }

    fn bounds(&mut self, loops: &[&[Along]]) -> Vec<usize> {
        let mut bounds = Vec::new();
        for wire in loops {
            let sign = |yes: bool| if yes { ".T." } else { ".F." };
            let uses: Vec<String> = wire
                .iter()
                .map(|(edge, forward)| {
                    let forward = sign(*forward);
                    let id = self.add(format!("ORIENTED_EDGE('',*,*,#{edge},{forward})"));
                    format!("#{id}")
                })
                .collect();
            let wire = self.add(format!("EDGE_LOOP('',({}))", uses.join(",")));
            bounds.push(self.add(format!("FACE_BOUND('',#{wire},.T.)")));
        }
        bounds
    }

    /// A face with its loops counter clockwise from outside. `same` tells
    /// whether the surface faces that way too.
    fn face(&mut self, surface: usize, same: bool, loops: &[&[Along]]) {
        let bounds = self.bounds(loops);
        self.finish_face(surface, same, bounds);
    }

    /// A face that has a loop of a single point, as well as `loops`.
    fn whole(&mut self, surface: usize, loops: &[&[Along]], tip: DVec3) {
        let mut bounds = self.bounds(loops);
        let tip = self.corner(tip);
        let id = self.corners[tip].0;
        let tip = self.add(format!("VERTEX_LOOP('',#{id})"));
        bounds.push(self.add(format!("FACE_BOUND('',#{tip},.T.)")));
        self.finish_face(surface, true, bounds);
    }

    fn finish_face(&mut self, surface: usize, same: bool, bounds: Vec<usize>) {
        let bounds: Vec<String> = bounds.iter().map(|id| format!("#{id}")).collect();
        let same = if same { ".T." } else { ".F." };
        let bounds = bounds.join(",");
        let face = self.add(format!("ADVANCED_FACE('',({bounds}),#{surface},{same})"));
        self.faces.push(face);
    }

    /// Flat discs at both ends of a rod along the vertical axis.
    fn ends(&mut self, (bottom, low): (&[Along], f64), (top, high): (&[Along], f64)) {
        for (rim, height, up) in [(bottom, low, false), (top, high, true)] {
            let axes = self.axes(DVec3::Z * height, DVec3::Z, DVec3::X);
            let flat = self.add(format!("PLANE('',#{axes})"));
            self.face(flat, up, &[rim]);
        }
    }

    /// The part in the file, with all faces but the last `left_out`.
    fn read(mut self, name: &str, left_out: usize) -> PartData {
        self.faces.truncate(self.faces.len() - left_out);
        let faces: Vec<String> = self.faces.iter().map(|id| format!("#{id}")).collect();
        let shell = self.add(format!("CLOSED_SHELL('',({}))", faces.join(",")));
        self.add(format!("MANIFOLD_SOLID_BREP('',#{shell})"));
        let lines: String = self
            .entities
            .iter()
            .zip(1..)
            .map(|(entity, id)| format!("#{id} = {entity};\n"))
            .collect();
        let text = format!(
            "ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION((''),'2;1');\n\
             FILE_NAME('','2000-01-01T00:00:00',(''),(''),'','','');\n\
             FILE_SCHEMA(('AUTOMOTIVE_DESIGN'));\nENDSEC;\nDATA;\n{lines}ENDSEC;\n\
             END-ISO-10303-21;\n"
        );
        import_step(name, &text).unwrap_or_else(|error| panic!("{name}: {error}"))
    }
}

/// A rod of 10 mm and 20 mm with rims in one piece. With a `seam` its wall
/// has an edge along itself, as many programs write it.
fn rod_of_another_program(seam: bool) -> File {
    let mut file = File::new();
    let (a, b) = (
        file.corner(DVec3::new(10.0, 0.0, 0.0)),
        file.corner(DVec3::new(10.0, 0.0, 20.0)),
    );
    let (low, high) = (file.arc(a, a, 0.0, 10.0), file.arc(b, b, 20.0, 10.0));
    let axes = file.axes(DVec3::ZERO, DVec3::Z, DVec3::X);
    let wall = file.add(format!("CYLINDRICAL_SURFACE('',#{axes},10.)"));
    if seam {
        let up = file.line(a, b);
        let around = [(low, true), (up, true), (high, false), (up, false)];
        file.face(wall, true, &[&around]);
    } else {
        file.face(wall, true, &[&[(low, true)], &[(high, false)]]);
    }
    file.ends((&[(low, false)], 0.0), (&[(high, true)], 20.0));
    file
}

#[test]
fn files_of_other_programs_read_closed() {
    let check = |name: &str, file: File, expected: f64| {
        assert_closed(name, &clean(&file.read(name, 0)), expected, 6.0e-3);
    };
    check("rod with a seam", rod_of_another_program(true), 2000.0 * PI);
    check(
        "rod with two rims",
        rod_of_another_program(false),
        2000.0 * PI,
    );

    // A cone whose tip is a loop of one point.
    let mut cone = File::new();
    let rim = cone.corner(DVec3::X * 10.0);
    let rim = cone.arc(rim, rim, 0.0, 10.0);
    let axes = cone.axes(DVec3::ZERO, -DVec3::Z, DVec3::X);
    let slope = (10.0_f64 / 24.0).atan();
    let wall = cone.add(format!("CONICAL_SURFACE('',#{axes},10.,{slope:?})"));
    cone.whole(wall, &[&[(rim, true)]], DVec3::Z * 24.0);
    let axes = cone.axes(DVec3::ZERO, DVec3::Z, DVec3::X);
    let flat = cone.add(format!("PLANE('',#{axes})"));
    cone.face(flat, false, &[&[(rim, false)]]);
    check("cone", cone, 800.0 * PI);

    // Balls and rings without any edge.
    let mut ball = File::new();
    let axes = ball.axes(DVec3::new(70.0, 5.0, -3.0), DVec3::Y, DVec3::X);
    let surface = ball.add(format!("SPHERICAL_SURFACE('',#{axes},10.)"));
    ball.whole(surface, &[], DVec3::new(70.0, 15.0, -3.0));
    check("ball", ball, 4000.0 / 3.0 * PI);
    let mut ring = File::new();
    let axes = ring.axes(DVec3::new(7.0, 5.0, -3.0), DVec3::Y, DVec3::X);
    let surface = ring.add(format!("TOROIDAL_SURFACE('',#{axes},20.,5.)"));
    ring.whole(surface, &[], DVec3::new(32.0, 5.0, -3.0));
    check("ring", ring, 1000.0 * PI * PI);

    // An oval rod, swept along a direction.
    let mut oval = File::new();
    let mut rims = Vec::new();
    let mut base = 0;
    for height in [0.0, 20.0] {
        let corner = oval.corner(DVec3::new(10.0, 0.0, height));
        let axes = oval.axes(DVec3::Z * height, DVec3::Z, DVec3::X);
        let curve = oval.add(format!("ELLIPSE('',#{axes},10.,5.)"));
        base = if rims.is_empty() { curve } else { base };
        rims.push(oval.edge(corner, corner, curve));
    }
    let up = oval.triple("DIRECTION", DVec3::Z);
    let up = oval.add(format!("VECTOR('',#{up},1.)"));
    let wall = oval.add(format!("SURFACE_OF_LINEAR_EXTRUSION('',#{base},#{up})"));
    oval.face(wall, true, &[&[(rims[0], true)], &[(rims[1], false)]]);
    oval.ends((&[(rims[0], false)], 0.0), (&[(rims[1], true)], 20.0));
    check("oval rod", oval, 1000.0 * PI);
}

#[test]
fn a_pocket_in_a_whole_wall_reads_closed() {
    // Wherever the pocket is around the rod, seen from the start of the rims.
    for turn in [0.3_f64, 1.6, 2.9, 4.2, 5.5] {
        let mut file = File::new();
        let rims: Vec<usize> = [0.0, 20.0]
            .map(|height| {
                let start = file.corner(DVec3::new(10.0, 0.0, height));
                file.arc(start, start, height, 10.0)
            })
            .to_vec();
        let at = |radius: f64, turn: f64, height: f64| {
            DVec3::new(radius * turn.cos(), radius * turn.sin(), height)
        };
        let ends = [turn, turn + 0.6];
        // Around the opening from outside: bottom left, bottom right, top
        // right, top left. First on the wall, then on the floor.
        let around = [(0, 5.0), (1, 5.0), (1, 14.0), (0, 14.0)];
        let corners: Vec<[usize; 2]> = around
            .iter()
            .map(|(end, height)| {
                [10.0, 7.0].map(|radius| file.corner(at(radius, ends[*end], *height)))
            })
            .collect();
        let mut sides = [[0; 4]; 2];
        for (deep, radius) in [10.0, 7.0].into_iter().enumerate() {
            let [a, b, c, d] = [0, 1, 2, 3].map(|k| corners[k][deep]);
            sides[deep] = [
                file.arc(a, b, 5.0, radius),
                file.line(b, c),
                file.arc(d, c, 14.0, radius),
                file.line(a, d),
            ];
        }
        let inward = [0, 1, 2, 3].map(|k| file.line(corners[k][0], corners[k][1]));
        let [[bottom, right, top, left], [low, far, high, near]] = sides;
        let axes = file.axes(DVec3::ZERO, DVec3::Z, DVec3::X);
        let wall = file.add(format!("CYLINDRICAL_SURFACE('',#{axes},10.)"));
        let opening = [(left, true), (top, true), (right, false), (bottom, false)];
        file.face(
            wall,
            true,
            &[&[(rims[0], true)], &opening, &[(rims[1], false)]],
        );
        let floor = file.add(format!("CYLINDRICAL_SURFACE('',#{axes},7.)"));
        let within = [(low, true), (far, true), (high, false), (near, false)];
        file.face(floor, true, &[&within]);
        let [a, b, c, d] = inward;
        let across = |turn: f64| at(1.0, turn + 0.5 * PI, 0.0);
        let flats: [(DVec3, DVec3, [Along; 4]); 4] = [
            (
                DVec3::Z * 5.0,
                DVec3::Z,
                [(a, false), (bottom, true), (b, true), (low, false)],
            ),
            (
                DVec3::Z * 14.0,
                -DVec3::Z,
                [(high, true), (c, false), (top, false), (d, true)],
            ),
            (
                DVec3::ZERO,
                across(ends[0]),
                [(near, true), (d, false), (left, false), (a, true)],
            ),
            (
                DVec3::ZERO,
                -across(ends[1]),
                [(b, false), (right, true), (c, true), (far, false)],
            ),
        ];
        for (origin, normal, wire) in flats {
            let axes = file.axes(origin, normal, normal.any_orthonormal_vector());
            let flat = file.add(format!("PLANE('',#{axes})"));
            file.face(flat, true, &[&wire]);
        }
        file.ends((&[(rims[0], false)], 0.0), (&[(rims[1], true)], 20.0));
        let expected = 2000.0 * PI - (100.0 - 49.0) * 0.5 * 0.6 * 9.0;
        let name = format!("pocket at {turn}");
        assert_closed(&name, &clean(&file.read(&name, 0)), expected, 6.0e-3);
    }
}

#[test]
fn a_file_with_a_hole_in_its_surface_says_so() {
    for seam in [true, false] {
        let result = regen(&rod_of_another_program(seam).read("Open", 1));
        let (_, open) = measure(&result.mesh.unwrap());
        assert!(open > 0);
        assert_eq!(result.issues.len(), 1, "{:?}", result.issues);
        let message = &result.issues[0].message;
        assert!(message.contains("has gaps"), "{message}");
    }
    // The same for a face on a surface nobody knows.
    let mut file = rod_of_another_program(true);
    let index = file
        .entities
        .iter()
        .position(|entity| entity.starts_with("PLANE"))
        .unwrap();
    file.entities[index] = "SPIRAL_SURFACE('',1.)".into();
    let result = regen(&file.read("Unknown", 0));
    assert_eq!(result.issues.len(), 1, "{:?}", result.issues);
    let message = &result.issues[0].message;
    assert!(message.contains("One face"), "{message}");
}
