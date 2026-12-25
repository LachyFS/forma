//! Light helpers shared by the editor, the CLI and tools: black-body color
//! temperature, readable power summaries, aiming, and the three-point rig.
//!
//! Lights use Blender's units (see [`crate::Light`]). A light that shines
//! along its local -Y axis is aimed by rotating -Y onto the direction it
//! should face.
use crate::{AreaShape, Light, LightKind, Transform};
use glam::{EulerRot, Mat3, Quat, Vec3};

/// Lowest and highest color temperatures the editor offers, in kelvin.
pub const MIN_KELVIN: f32 = 1000.0;
pub const MAX_KELVIN: f32 = 40000.0;

/// Linear Rec.709 color of a black body at `kelvin`, scaled so its largest
/// channel is 1. Integrates Planck's law against the CIE 1931 observer
/// (Wyman, Sloan and Shirley 2013 fit) from 380 to 780 nm.
pub fn kelvin_to_rgb(kelvin: f32) -> Vec3 {
    let t = f64::from(kelvin.clamp(MIN_KELVIN, MAX_KELVIN));
    let mut xyz = [0.0_f64; 3];
    let mut lambda = 380.0_f64;
    while lambda <= 780.0 {
        let nm = lambda;
        let m = nm * 1.0e-9;
        // Planck's law; constant factors cancel in the normalization below.
        let radiance = 1.0 / (m.powi(5) * ((1.438_776_9e-2 / (m * t)).exp() - 1.0));
        let g = |x: f64, mu: f64, s1: f64, s2: f64| {
            let s = if x < mu { s1 } else { s2 };
            (-0.5 * ((x - mu) / s).powi(2)).exp()
        };
        let x = 1.056 * g(nm, 599.8, 37.9, 31.0) + 0.362 * g(nm, 442.0, 16.0, 26.7)
            - 0.065 * g(nm, 501.1, 20.4, 26.2);
        let y = 0.821 * g(nm, 568.8, 46.9, 40.5) + 0.286 * g(nm, 530.9, 16.3, 31.1);
        let z = 1.217 * g(nm, 437.0, 11.8, 36.0) + 0.681 * g(nm, 459.0, 26.0, 13.8);
        xyz[0] += radiance * x;
        xyz[1] += radiance * y;
        xyz[2] += radiance * z;
        lambda += 5.0;
    }
    let [x, y, z] = xyz;
    let rgb = Vec3::new(
        (3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z) as f32,
        (-0.969_266 * x + 1.876_010_8 * y + 0.041_556 * z) as f32,
        (0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z) as f32,
    )
    .max(Vec3::ZERO);
    let peak = rgb.max_element();
    if peak > 0.0 && peak.is_finite() {
        rgb / peak
    } else {
        Vec3::ONE
    }
}

/// Short type name.
pub fn light_kind_label(kind: LightKind) -> &'static str {
    match kind {
        LightKind::Point => "Point",
        LightKind::Spot => "Spot",
        LightKind::Sun => "Sun",
        LightKind::Area => "Area",
    }
}

/// A light's strength as it reads in lists: "900 W", "1.5 kW", or for a sun
/// its irradiance, "3 W/m²".
pub fn power_label(light: &Light) -> String {
    let value = light.energy.max(0.0);
    let number = |v: f32| {
        if v >= 100.0 || v.fract().abs() < 0.05 {
            format!("{v:.0}")
        } else if v >= 10.0 {
            format!("{v:.1}")
        } else {
            let text = format!("{v:.2}");
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        }
    };
    if light.kind == LightKind::Sun {
        format!("{} W/m²", number(value))
    } else if value >= 10_000.0 {
        format!("{} kW", number(value / 1000.0))
    } else {
        format!("{} W", number(value))
    }
}

/// XYZ Euler angles (radians, Supersolid's order) that turn local -Y, the
/// direction lights shine, toward `direction`.
pub fn aim_rotation(direction: Vec3) -> Vec3 {
    let Some(forward) = direction.try_normalize() else {
        return Vec3::ZERO;
    };
    let y = -forward;
    let hint = if y.cross(Vec3::Z).length_squared() < 1.0e-8 {
        Vec3::X
    } else {
        Vec3::Z
    };
    let x = y.cross(hint).normalize();
    let z = x.cross(y);
    let (a, b, c) = Quat::from_mat3(&Mat3::from_cols(x, y, z))
        .normalize()
        .to_euler(EulerRot::XYZ);
    Vec3::new(a, b, c)
}

/// The direction a light at `transform` shines (its local -Y in world space,
/// ignoring parents).
pub fn shine_direction(transform: &Transform) -> Vec3 {
    transform
        .matrix()
        .transform_vector3(Vec3::NEG_Y)
        .try_normalize()
        .unwrap_or(Vec3::NEG_Y)
}

/// One light of a rig, ready to add to a scene.
#[derive(Clone, Debug, PartialEq)]
pub struct RigLight {
    pub name: &'static str,
    pub light: Light,
    pub transform: Transform,
}

/// Key, fill and rim area lights around a subject at `center` whose bounds
/// have radius `radius`, seen from `view` (the direction from the subject
/// toward the camera). The key sits 45 degrees to the camera's left and
/// above, the fill lower on the right, the rim behind. Each light is sized
/// to the subject and its power set so it delivers a fixed irradiance at the
/// center: about 3, 1 and 2.5 W/m², the classic 3:1 key to fill ratio.
pub fn three_point_rig(center: Vec3, radius: f32, view: Vec3) -> [RigLight; 3] {
    let radius = radius.max(0.25);
    let mut front = Vec3::new(view.x, 0.0, view.z);
    if front.length_squared() < 1.0e-8 {
        front = Vec3::Z;
    }
    let front = front.normalize();
    let place = |name: &'static str,
                 azimuth_deg: f32,
                 elevation_deg: f32,
                 distance: f32,
                 size: f32,
                 irradiance: f32,
                 kelvin: f32| {
        let azimuth = Quat::from_rotation_y(azimuth_deg.to_radians());
        let horizontal = azimuth * front;
        let elevation = elevation_deg.to_radians();
        let direction = horizontal * elevation.cos() + Vec3::Y * elevation.sin();
        let position = center + direction * distance;
        // A small Lambertian emitter of power P facing the subject from
        // distance d delivers about P / (pi d^2).
        let energy = irradiance * std::f32::consts::PI * distance * distance;
        RigLight {
            name,
            light: Light {
                kind: LightKind::Area,
                color: kelvin_to_rgb(kelvin),
                temperature: Some(kelvin),
                energy: (energy * 10.0).round() / 10.0,
                shape: AreaShape::Rectangle,
                width: size,
                height: size,
                ..Light::default()
            },
            transform: Transform {
                translation: position,
                rotation: aim_rotation(center - position),
                scale: Vec3::ONE,
            },
        }
    };
    [
        place(
            "Key light",
            45.0,
            40.0,
            radius * 3.0,
            radius * 1.2,
            3.0,
            4800.0,
        ),
        place(
            "Fill light",
            -50.0,
            15.0,
            radius * 3.5,
            radius * 1.8,
            1.0,
            6500.0,
        ),
        place(
            "Rim light",
            160.0,
            45.0,
            radius * 3.0,
            radius * 0.8,
            2.5,
            5600.0,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_bodies_run_from_warm_to_cool() {
        let candle = kelvin_to_rgb(1900.0);
        let daylight = kelvin_to_rgb(6500.0);
        let sky = kelvin_to_rgb(12000.0);
        assert!(candle.x > candle.y && candle.y > candle.z);
        assert!(sky.z > sky.x);
        // D65 is the sRGB white point, so 6500 K is close to neutral.
        assert!(
            (daylight - Vec3::ONE).abs().max_element() < 0.08,
            "{daylight}"
        );
        for k in [MIN_KELVIN, 3200.0, 5600.0, MAX_KELVIN] {
            let c = kelvin_to_rgb(k);
            assert!((c.max_element() - 1.0).abs() < 1e-5 && c.min_element() >= 0.0);
        }
    }

    #[test]
    fn power_reads_in_watts_and_suns_in_irradiance() {
        let mut light = Light {
            kind: LightKind::Area,
            energy: 900.0,
            ..Light::default()
        };
        assert_eq!(power_label(&light), "900 W");
        light.energy = 2.5;
        assert_eq!(power_label(&light), "2.5 W");
        light.energy = 25_000.0;
        assert_eq!(power_label(&light), "25 kW");
        light.kind = LightKind::Sun;
        light.energy = 3.0;
        assert_eq!(power_label(&light), "3 W/m²");
    }

    #[test]
    fn aimed_lights_shine_at_their_target() {
        for direction in [
            Vec3::NEG_Y,
            Vec3::Y,
            Vec3::new(1.0, -1.0, 0.5),
            Vec3::new(-0.3, 0.2, -2.0),
        ] {
            let transform = Transform {
                rotation: aim_rotation(direction),
                ..Transform::default()
            };
            let shine = shine_direction(&transform);
            assert!(shine.dot(direction.normalize()) > 0.9999, "{direction}");
        }
    }

    #[test]
    fn the_rig_surrounds_and_faces_the_subject() {
        let center = Vec3::new(1.0, 0.5, -2.0);
        let rig = three_point_rig(center, 1.0, Vec3::Z);
        assert_eq!(
            rig.each_ref().map(|l| l.name),
            ["Key light", "Fill light", "Rim light"]
        );
        for light in &rig {
            let to_center = (center - light.transform.translation).normalize();
            assert!(shine_direction(&light.transform).dot(to_center) > 0.999);
            assert!(light.transform.translation.y > center.y);
            assert!(light.light.energy > 0.0);
        }
        // Key and fill sit in front of the subject, the rim behind it.
        assert!((rig[0].transform.translation - center).z > 0.0);
        assert!((rig[1].transform.translation - center).z > 0.0);
        assert!((rig[2].transform.translation - center).z < 0.0);
        // The key is brighter at the subject than the fill.
        let irradiance = |l: &RigLight| {
            l.light.energy
                / (std::f32::consts::PI * l.transform.translation.distance_squared(center))
        };
        assert!(irradiance(&rig[0]) > 2.5 * irradiance(&rig[1]));
    }
}
