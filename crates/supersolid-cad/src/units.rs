//! The boundary between Supersolid's metres and the kernel's millimetres.
//!
//! Documents store metres in single precision. truck compares lengths against
//! an absolute tolerance of 1e-6, so in metres a 2 mm hole sits close to that
//! limit and fails, while the same numbers in millimetres are far above it.
//! Everything inside the kernel is therefore in millimetres:
//!
//! * values in `supersolid_core` types (sketches, features, meshes,
//!   references) are metres and are converted with [`mm`], [`mm2`] and
//!   [`mm3`] where they are read;
//! * every `f64` and `DVec3` in this crate is millimetres;
//! * results leave through [`metres3`] and [`square_metres`].
//!
//! Parameters are converted before any geometry is built. Scaling a finished
//! solid instead would keep the tolerance problems of building it small.
use glam::{DMat3, DMat4, DVec2, DVec3, Mat4, Vec2, Vec3};
use supersolid_core::{Placement, SketchPlane};

/// Kernel units (millimetres) per metre.
pub(crate) const KERNEL_PER_METRE: f64 = 1000.0;

/// Relative rounding of a single precision value after a few operations.
const SINGLE: f64 = 2.0e-7;

/// A document length in millimetres.
///
/// 7.5 mm is stored as the nearest single precision fraction of a metre, so
/// converting it back exactly gives 7.500000356. Values within single
/// precision of a multiple of 0.1 micrometres are read as that multiple, so
/// that faces typed in by different features meet exactly.
pub(crate) fn mm(metres: f32) -> f64 {
    const GRID: f64 = 1.0e4;
    let exact = f64::from(metres) * KERNEL_PER_METRE;
    let round = (exact * GRID).round() / GRID;
    if (round - exact).abs() <= exact.abs() * SINGLE {
        round
    } else {
        exact
    }
}

pub(crate) fn mm2(metres: Vec2) -> DVec2 {
    DVec2::new(mm(metres.x), mm(metres.y))
}

pub(crate) fn mm3(metres: Vec3) -> DVec3 {
    DVec3::new(mm(metres.x), mm(metres.y), mm(metres.z))
}

/// A kernel point in document units.
pub(crate) fn metres3(p: DVec3) -> Vec3 {
    (p / KERNEL_PER_METRE).as_vec3()
}

/// A kernel area in document units.
pub(crate) fn square_metres(area: f64) -> f32 {
    (area / (KERNEL_PER_METRE * KERNEL_PER_METRE)) as f32
}

/// A sketch plane in kernel space, with exactly orthonormal axes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    pub origin: DVec3,
    pub x: DVec3,
    pub y: DVec3,
    pub normal: DVec3,
}

impl Frame {
    pub fn new(plane: &SketchPlane) -> Self {
        let (x, y) = (plane.x_axis.as_dvec3(), plane.y_axis.as_dvec3());
        let axes = orthonormal(DMat3::from_cols(x, y, x.cross(y)));
        Self {
            origin: mm3(plane.origin),
            x: axes.x_axis,
            y: axes.y_axis,
            normal: axes.z_axis,
        }
    }

    /// The kernel point at sketch coordinates `p`, in millimetres.
    pub fn at(&self, p: DVec2) -> DVec3 {
        self.origin + self.x * p.x + self.y * p.y
    }
}

/// The matrix of a feature placement.
pub(crate) fn placement(placement: &Placement) -> DMat4 {
    let turn = placement.rotation.as_dvec3();
    let rotation = DMat3::from_euler(glam::EulerRot::XYZ, turn.x, turn.y, turn.z);
    DMat4::from_mat3_translation(orthonormal(rotation), mm3(placement.origin))
}

/// A document transform (between part, tool or world space) for the kernel.
///
/// Single precision leaves a rotation matrix slightly skewed, which would turn
/// circles into ellipses that no longer read as cylinders. A transform that is
/// a rotation, optionally mirrored or scaled along its axes, to within that
/// precision is rebuilt as an exact one.
pub(crate) fn transform(matrix: Mat4) -> DMat4 {
    let translation = mm3(matrix.w_axis.truncate());
    let raw = DMat3::from_cols(
        matrix.x_axis.truncate().as_dvec3(),
        matrix.y_axis.truncate().as_dvec3(),
        matrix.z_axis.truncate().as_dvec3(),
    );
    let lengths = DVec3::new(
        raw.x_axis.length(),
        raw.y_axis.length(),
        raw.z_axis.length(),
    );
    let linear = if lengths.min_element() > 0.0 {
        // Mirroring stays in the axes: the third keeps its own direction.
        let axes = orthonormal(DMat3::from_cols(
            raw.x_axis / lengths.x,
            raw.y_axis / lengths.y,
            raw.z_axis / lengths.z,
        ));
        let near = |a: f64, b: f64| (a - b).abs() <= b * 1.0e-6;
        let mut scale = lengths;
        if near(scale.y, scale.x) && near(scale.z, scale.x) {
            scale = DVec3::splat(scale.x);
        }
        let scale = DVec3::from_array(scale.to_array().map(|s| if near(s, 1.0) { 1.0 } else { s }));
        let exact = DMat3::from_cols(
            axes.x_axis * scale.x,
            axes.y_axis * scale.y,
            axes.z_axis * scale.z,
        );
        let error = (exact.x_axis - raw.x_axis)
            .abs()
            .max((exact.y_axis - raw.y_axis).abs())
            .max((exact.z_axis - raw.z_axis).abs())
            .max_element();
        if error <= lengths.max_element() * 2.0e-6 {
            exact
        } else {
            raw
        }
    } else {
        raw
    };
    DMat4::from_mat3_translation(linear, translation)
}

/// `axes` made exactly orthonormal, keeping its handedness. Components that
/// are zero to within single precision become zero, so axis-aligned sketches
/// and quarter turns stay axis-aligned.
fn orthonormal(axes: DMat3) -> DMat3 {
    let clean = |v: DVec3| {
        DVec3::from_array(
            v.to_array()
                .map(|c| if c.abs() <= SINGLE { 0.0 } else { c }),
        )
        .normalize()
    };
    let x = clean(axes.x_axis);
    let y = clean(axes.y_axis);
    let y = (y - x * y.dot(x)).normalize();
    let z = x.cross(y);
    let z = if z.dot(axes.z_axis) < 0.0 { -z } else { z };
    DMat3::from_cols(x, y, z)
}

/// A kernel length inside a message, as the token `{len:<metres>}`.
///
/// Messages are cached and saved with the document, so a unit written into the
/// text would be wrong once the document's unit changes. The app replaces the
/// token when it shows the message.
pub(crate) fn length_token(mm: f64) -> String {
    // A nanometre is finer than any length worth reading in a message.
    let metres = (mm / KERNEL_PER_METRE * 1.0e9).round() / 1.0e9;
    format!("{{len:{}}}", metres + 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Quat;
    use std::f32::consts::FRAC_PI_2;

    #[test]
    fn typed_millimetres_convert_exactly() {
        for tenths in 1..20_000 {
            let typed = f64::from(tenths) * 0.05;
            assert_eq!(mm((typed / 1000.0) as f32), (typed * 1.0e4).round() / 1.0e4);
        }
        // 1/64 inch is not on the grid and keeps its value.
        let inch = 25.4 / 64.0;
        assert!((mm((inch / 1000.0) as f32) - inch).abs() < 1.0e-7);
        assert_eq!(
            metres3(mm3(Vec3::new(0.015, -0.0075, 2.0))),
            Vec3::new(0.015, -0.0075, 2.0)
        );
    }

    #[test]
    fn rigid_transforms_stay_exactly_rigid() {
        let turned = placement(&Placement {
            origin: Vec3::new(0.01, 0.0, -0.02),
            rotation: Vec3::new(FRAC_PI_2, 0.0, 0.0),
        });
        assert_eq!(turned.y_axis.truncate(), DVec3::Z);
        assert_eq!(turned.w_axis.truncate(), DVec3::new(10.0, 0.0, -20.0));
        let single = Mat4::from_rotation_translation(
            Quat::from_euler(glam::EulerRot::XYZ, 0.3, -1.1, 2.4),
            Vec3::new(0.01, 0.02, 0.03),
        );
        for (matrix, mirrored) in [
            (single, false),
            (single * Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)), true),
            (Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0)) * single, true),
        ] {
            let exact = DMat3::from_mat4(transform(matrix));
            let gram = exact.transpose() * exact;
            assert!(
                (gram - DMat3::IDENTITY)
                    .to_cols_array()
                    .iter()
                    .all(|v| v.abs() < 1.0e-14)
            );
            assert_eq!(exact.determinant() < 0.0, mirrored);
        }
        // Scale survives, uniform or not, and so does shear.
        let scaled = transform(single * Mat4::from_scale(Vec3::new(2.0, 1.0, 3.0)));
        assert!((scaled.x_axis.length() - 2.0).abs() < 1.0e-6);
        assert!((scaled.z_axis.length() - 3.0).abs() < 1.0e-6);
        let shear = Mat4::from_cols_array(&[
            1.0, 0.0, 0.0, 0.0, 0.5, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ]);
        assert_eq!(transform(shear), shear.as_dmat4());
    }

    #[test]
    fn lengths_in_messages_are_tokens_in_metres() {
        assert_eq!(length_token(12.3), "{len:0.0123}");
        assert_eq!(length_token(-0.25), "{len:-0.00025}");
        assert_eq!(length_token(1234.56), "{len:1.23456}");
        assert_eq!(length_token(0.000_004), "{len:0.000000004}");
        assert_eq!(length_token(-1.0e-9), "{len:0}");
    }
}
