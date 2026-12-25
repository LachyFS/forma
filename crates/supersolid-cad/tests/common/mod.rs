//! Parts and measurements shared by the kernel's tests. Lengths are given in
//! millimetres and stored in metres, like in every document.
#![allow(dead_code)]
use glam::{EulerRot, Mat3, Mat4, Vec2, Vec3};
use std::collections::HashMap;
use supersolid_cad::{
    RegenCache, RegenRequest, RegenResult, StepPart, export_step, import_step, regenerate,
};
use supersolid_core::{
    ExtrudeExtent, ExtrudeFeature, FeatureKind, FeatureOperation, Mesh, PartData, Placement,
    PrimitiveFeature, PrimitiveShape, Sketch, SketchCurve, SketchEntity, SketchPlane,
};

pub const MM: f32 = 0.001;

pub fn part(name: &str, features: Vec<FeatureKind>) -> PartData {
    let mut part = PartData::new(1, name);
    for feature in features {
        part.push_feature("Step", feature);
    }
    part
}

pub fn block(x: f32, y: f32, z: f32) -> PrimitiveShape {
    PrimitiveShape::Box {
        size: Vec3::new(x, y, z) * MM,
    }
}

pub fn cylinder(radius: f32, height: f32) -> PrimitiveShape {
    PrimitiveShape::Cylinder {
        radius: radius * MM,
        height: height * MM,
    }
}

pub fn sphere(radius: f32) -> PrimitiveShape {
    PrimitiveShape::Sphere {
        radius: radius * MM,
    }
}

pub fn placed(
    shape: PrimitiveShape,
    origin: Vec3,
    rotation: Vec3,
    operation: FeatureOperation,
) -> FeatureKind {
    FeatureKind::Primitive(PrimitiveFeature {
        shape,
        placement: Placement {
            origin: origin * MM,
            rotation,
        },
        operation,
    })
}

/// A plane turned from the ground by Euler angles, `height` above it.
pub fn plane(origin: Vec3, rotation: Vec3, height: f32) -> SketchPlane {
    let turn = Mat3::from_euler(EulerRot::XYZ, rotation.x, rotation.y, rotation.z);
    let ground = SketchPlane::ground();
    let (x, y) = (turn * ground.x_axis, turn * ground.y_axis);
    SketchPlane {
        origin: (origin + x.cross(y) * height) * MM,
        x_axis: x,
        y_axis: y,
    }
}

pub fn line(a: (f32, f32), b: (f32, f32)) -> SketchEntity {
    SketchCurve::Line {
        start: Vec2::from(a) * MM,
        end: Vec2::from(b) * MM,
    }
    .into()
}

pub fn circle(center: (f32, f32), radius: f32) -> SketchEntity {
    SketchCurve::Circle {
        center: Vec2::from(center) * MM,
        radius: radius * MM,
    }
    .into()
}

pub fn arc(center: (f32, f32), radius: f32, start_angle: f32, sweep: f32) -> SketchEntity {
    SketchCurve::Arc {
        center: Vec2::from(center) * MM,
        radius: radius * MM,
        start_angle,
        sweep,
    }
    .into()
}

/// A closed outline of straight lines.
pub fn outline(corners: &[(f32, f32)]) -> Vec<SketchEntity> {
    (0..corners.len())
        .map(|k| line(corners[k], corners[(k + 1) % corners.len()]))
        .collect()
}

pub fn rectangle(width: f32, height: f32) -> Vec<SketchEntity> {
    let (x, y) = (width * 0.5, height * 0.5);
    outline(&[(-x, -y), (x, -y), (x, y), (-x, y)])
}

/// A rounded rectangle, counter clockwise.
pub fn rounded(width: f32, height: f32, r: f32) -> Vec<SketchEntity> {
    let (x, y) = (width * 0.5, height * 0.5);
    let q = std::f32::consts::FRAC_PI_2;
    vec![
        line((r - x, -y), (x - r, -y)),
        arc((x - r, r - y), r, -q, q),
        line((x, r - y), (x, y - r)),
        arc((x - r, y - r), r, 0.0, q),
        line((x - r, y), (r - x, y)),
        arc((r - x, y - r), r, q, q),
        line((-x, y - r), (-x, r - y)),
        arc((r - x, r - y), r, 2.0 * q, q),
    ]
}

/// Cuts go against the plane's normal, everything else along it.
pub fn extrude(
    plane: SketchPlane,
    entities: Vec<SketchEntity>,
    distance: f32,
    operation: FeatureOperation,
) -> FeatureKind {
    let mut sketch = Sketch::new(plane);
    sketch.entities = entities;
    FeatureKind::Extrude(ExtrudeFeature {
        sketch,
        profiles: Vec::new(),
        distance: distance * MM,
        extent: ExtrudeExtent::OneSide,
        flip: operation == FeatureOperation::Cut,
        operation,
        on: None,
    })
}

/// Regenerate from scratch. Issues are left for the caller to judge.
pub fn regen(part: &PartData) -> RegenResult {
    let request = RegenRequest {
        part_id: 1,
        part: part.clone(),
        skip: Vec::new(),
    };
    regenerate(&request, &mut RegenCache::default(), &mut |_| {})
}

/// [`regen`] for parts that must build without any issue.
pub fn clean(part: &PartData) -> Mesh {
    let result = regen(part);
    let name = &part.name;
    assert!(result.issues.is_empty(), "{name}: {:?}", result.issues);
    result.mesh.expect("a display mesh")
}

/// Volume in cubic millimetres and the number of edges without a partner,
/// with vertices at the same position joined, as an exported STL is read.
pub fn measure(mesh: &Mesh) -> (f64, usize) {
    mesh.validate().unwrap();
    let mut index: HashMap<[u32; 3], usize> = HashMap::new();
    let mut open: HashMap<(usize, usize), i32> = HashMap::new();
    let mut volume = 0.0;
    let origin = mesh.positions[0].as_dvec3();
    for triangle in mesh.triangles() {
        let [a, b, c] = triangle.map(|i| (mesh.positions[i as usize].as_dvec3() - origin) * 1000.0);
        volume += a.dot(b.cross(c)) / 6.0;
        let corners = triangle.map(|i| {
            let key = mesh.positions[i as usize]
                .to_array()
                .map(|c| (c + 0.0).to_bits());
            let next = index.len();
            *index.entry(key).or_insert(next)
        });
        for k in 0..3 {
            let (a, b) = (corners[k], corners[(k + 1) % 3]);
            *open.entry((a.min(b), a.max(b))).or_default() += if a < b { 1 } else { -1 };
        }
    }
    let open = open.values().filter(|count| **count != 0).count();
    (volume, open)
}

#[track_caller]
pub fn assert_closed(name: &str, mesh: &Mesh, expected: f64, tolerance: f64) {
    let (volume, open) = measure(mesh);
    assert_eq!(open, 0, "{name}: open edges");
    let error = volume / expected - 1.0;
    assert!(
        error.abs() <= tolerance,
        "{name}: volume {volume} mm³, expected {expected} ({:+.3}%)",
        error * 100.0
    );
}

/// The part as it reads back from its own STEP file.
pub fn round_trip(part: &PartData, transform: Mat4) -> Result<PartData, String> {
    let text = export_step(&[StepPart {
        name: part.name.clone(),
        part: part.clone(),
        transform,
    }])
    .map_err(|error| error.to_string())?;
    import_step(&part.name, &text).map_err(|error| error.to_string())
}

/// Even numbers between 0 and 1 that are the same in every run.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 40) as f32 / (1_u64 << 24) as f32
    }

    pub fn between(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next()
    }

    pub fn turn(&mut self) -> Vec3 {
        Vec3::from_array(std::array::from_fn(|_| self.between(-3.0, 3.0)))
    }
}
