//! Flip counts and angle/area distortion of a flattened chart.
use glam::{DVec2, DVec3};

/// Quality of a chart's UVs against its 3D triangles.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Quality {
    pub flipped: usize,
    pub angle_mean: f64,
    pub angle_max: f64,
    pub area_mean: f64,
    pub area_max: f64,
}

/// Largest relative area stretch reported (keeps reports finite).
const MAX_STRETCH: f64 = 1.0e6;

fn angles_2d(a: DVec2, b: DVec2, c: DVec2) -> [f64; 3] {
    let angle = |p: DVec2, q: DVec2, r: DVec2| {
        let (u, v) = (q - p, r - p);
        u.perp_dot(v).abs().atan2(u.dot(v))
    };
    [angle(a, b, c), angle(b, c, a), angle(c, a, b)]
}

/// Signed area of a UV triangle (positive when counter-clockwise).
pub(crate) fn signed_area(a: DVec2, b: DVec2, c: DVec2) -> f64 {
    0.5 * (b - a).perp_dot(c - a)
}

/// Measure triangles given as 3D corners and UV corners.
pub(crate) fn measure(triangles: &[([DVec3; 3], [DVec2; 3])]) -> Quality {
    let mut quality = Quality::default();
    if triangles.is_empty() {
        return quality;
    }
    let areas: Vec<(f64, f64)> = triangles
        .iter()
        .map(|([p, q, r], [a, b, c])| {
            (
                0.5 * (*q - *p).cross(*r - *p).length(),
                signed_area(*a, *b, *c),
            )
        })
        .collect();
    let total_3d: f64 = areas.iter().map(|a| a.0).sum();
    let total_uv: f64 = areas.iter().map(|a| a.1.abs()).sum();
    let epsilon = total_uv * 1.0e-12;
    let mut angle_sum = 0.0;
    let mut weighted_stretch = 0.0;
    for (([p, q, r], [a, b, c]), &(area_3d, area_uv)) in triangles.iter().zip(&areas) {
        if area_uv < -epsilon {
            quality.flipped += 1;
        }
        let target = super::chart::triangle_angles(*p, *q, *r);
        let actual = angles_2d(*a, *b, *c);
        for (x, y) in target.iter().zip(actual) {
            let error = (x - y).abs();
            angle_sum += error;
            quality.angle_max = quality.angle_max.max(error);
        }
        let stretch = if total_3d > 0.0 && total_uv > 0.0 && area_3d > 0.0 {
            let ratio = (area_uv.abs() / total_uv) / (area_3d / total_3d);
            if ratio > 0.0 {
                ratio.max(1.0 / ratio).min(MAX_STRETCH)
            } else {
                MAX_STRETCH
            }
        } else {
            1.0
        };
        quality.area_max = quality.area_max.max(stretch);
        weighted_stretch += stretch * area_3d;
    }
    quality.angle_mean = angle_sum / (3 * triangles.len()) as f64;
    quality.area_mean = if total_3d > 0.0 {
        weighted_stretch / total_3d
    } else {
        1.0
    };
    quality
}

/// Triangles of a local-vertex layout whose UV winding is reversed.
pub(crate) fn count_flips(triangles: &[[u32; 3]], uv: &[DVec2]) -> usize {
    let areas: Vec<f64> = triangles
        .iter()
        .map(|t| signed_area(uv[t[0] as usize], uv[t[1] as usize], uv[t[2] as usize]))
        .collect();
    let epsilon = areas.iter().map(|a| a.abs()).sum::<f64>() * 1.0e-12;
    areas
        .iter()
        .filter(|&&a| a < -epsilon || !a.is_finite())
        .count()
}
