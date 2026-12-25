//! Light table for the wgpu path tracer (`light_data`, binding 3 in
//! pathtrace.wgsl): analytic lights, emissive triangles and the environment
//! share one selection distribution. Local lights are chosen in proportion
//! to power and distant lights (suns, environment) to irradiance, with the
//! split between the two groups set by their estimated irradiance at the
//! scene centre.
//!
//! Units follow Blender and Cycles. Point and spot lights of power P are
//! spheres of radiance P / (4 pi^2 r^2), or intensity P / (4 pi) when the
//! radius is zero. A sun of irradiance E spanning half angle h has radiance
//! E / (pi sin^2 h). An area light of power P and area A has radiance
//! P / (pi A) on its emitting face.
//!
//! Layout, in 32-bit words (floats stored as their bits):
//! 0 analytic light count, 1 selection entries, 2 environment entry or
//! `u32::MAX`, 3 flags (1 environment map, 2 materials shadow rays can
//! cross), 4 and 5 environment map size, 6 triangle power to probability scale,
//! 7 environment selection probability, 8 and 9 environment rotation cosine
//! and sine, 10 environment strength, 11 indirect clamp, 12 to 15 offsets of
//! the selection CDF, emissive triangle indices, environment row CDF and
//! environment per-row CDFs. Analytic lights start at word 32, 20 words each.
use std::f32::consts::PI;

use glam::Vec3;
use supersolid_core::{AreaShape, LightKind, ObjectData, Pass, Scene};

use crate::bvh::Triangle;

const HEADER: usize = 32;
const LIGHT_STRIDE: usize = 20;
const NONE: u32 = u32::MAX;
const FLAG_ENVIRONMENT_MAP: u32 = 1;
const FLAG_TRANSPARENT: u32 = 2;
const KIND_POINT: f32 = 0.0;
const KIND_SPOT: f32 = 1.0;
const KIND_SUN: f32 = 2.0;
const KIND_RECT: f32 = 3.0;
const KIND_DISK: f32 = 4.0;

fn luminance(v: Vec3) -> f32 {
    v.dot(Vec3::new(0.2126, 0.7152, 0.0722))
}

/// Importance sampling tables of an equirectangular environment: a CDF over
/// rows and one CDF per row, of luminance times sin(theta).
pub(crate) struct EnvironmentMap {
    pub width: u32,
    pub height: u32,
    marginal: Vec<f32>,
    conditional: Vec<f32>,
    /// Mean radiance luminance over the sphere of directions.
    pub average: f32,
}

impl EnvironmentMap {
    pub fn new(pixels: &[[f32; 4]], width: u32, height: u32) -> Self {
        let (w, h) = (width as usize, height as usize);
        let mut conditional = vec![0.0_f32; w * h];
        let mut rows = vec![0.0_f64; h];
        let mut running = vec![0.0_f64; w];
        let mut average = 0.0_f64;
        for row in 0..h {
            let sin = ((row as f64 + 0.5) / h as f64 * std::f64::consts::PI).sin();
            let mut sum = 0.0_f64;
            for col in 0..w {
                let p = pixels[row * w + col];
                sum += f64::from(luminance(Vec3::new(p[0], p[1], p[2])).max(0.0)) * sin;
                running[col] = sum;
            }
            rows[row] = sum;
            average += sum;
            for col in 0..w {
                conditional[row * w + col] = if sum > 0.0 {
                    (running[col] / sum) as f32
                } else {
                    (col + 1) as f32 / w as f32
                };
            }
            conditional[row * w + w - 1] = 1.0;
        }
        let total: f64 = rows.iter().sum();
        let mut marginal = Vec::with_capacity(h);
        let mut running = 0.0_f64;
        for (row, value) in rows.iter().enumerate() {
            running += value;
            marginal.push(if total > 0.0 {
                (running / total) as f32
            } else {
                (row + 1) as f32 / h as f32
            });
        }
        if let Some(last) = marginal.last_mut() {
            *last = 1.0;
        }
        // Riemann sum of L sin(theta) dtheta dphi over 4 pi.
        let cell = (std::f64::consts::PI / h as f64) * (2.0 * std::f64::consts::PI / w as f64);
        let average = (average * cell / (4.0 * std::f64::consts::PI)) as f32;
        Self {
            width,
            height,
            marginal,
            conditional,
            average,
        }
    }
}

/// Environment lighting of a Rendered frame: an importance-sampled map, its
/// rotation about +Y in radians and its strength.
pub(crate) struct EnvironmentLight<'a> {
    pub map: &'a EnvironmentMap,
    pub rotation: f32,
    pub strength: f32,
}

/// Emissive triangles and scene extent from the uploaded geometry.
pub(crate) struct EmissiveGeometry {
    /// Triangle index, power (as triangle_light_pmf computes it) and centroid.
    pub triangles: Vec<(u32, f32, Vec3)>,
    pub center: Vec3,
    pub radius: f32,
}

/// The emissive triangles and extent of a run of triangles.
#[derive(Clone)]
pub(crate) struct EmissivePart {
    /// As [`EmissiveGeometry::triangles`], counted from the run's start.
    pub triangles: Vec<(u32, f32, Vec3)>,
    /// Triangles that emit, or may through custom code.
    pub candidates: u32,
    pub min: Vec3,
    pub max: Vec3,
}

impl Default for EmissivePart {
    fn default() -> Self {
        Self {
            triangles: Vec::new(),
            candidates: 0,
            min: Vec3::splat(f32::INFINITY),
            max: Vec3::splat(f32::NEG_INFINITY),
        }
    }
}

impl EmissivePart {
    pub fn new(triangles: &[Triangle]) -> Self {
        let mut part = Self::default();
        for (index, tri) in triangles.iter().enumerate() {
            let [a, b, c] = [tri.v0, tri.v1, tri.v2].map(|v| Vec3::from_slice(&v));
            part.min = part.min.min(a).min(b).min(c);
            part.max = part.max.max(a).max(b).max(c);
            if Vec3::from_slice(&tri.emission).max_element() <= 0.0 && tri.emission[3] <= 0.0 {
                continue;
            }
            part.candidates += 1;
            let power = triangle_power(tri);
            if power > 0.0 && power.is_finite() {
                part.triangles
                    .push((index as u32, power, (a + b + c) / 3.0));
            }
        }
        part
    }

    /// Adds `other`, whose run starts at triangle `first` of this one.
    pub fn append(&mut self, first: u32, other: &Self) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        self.candidates += other.candidates;
        self.triangles.extend(
            other
                .triangles
                .iter()
                .map(|&(index, power, centroid)| (first + index, power, centroid)),
        );
    }
}

impl EmissiveGeometry {
    pub fn new(triangles: &[Triangle]) -> Self {
        Self::join([(0, &EmissivePart::new(triangles))])
    }

    /// The scene made of `parts`, each with its first triangle.
    pub fn join<'a>(parts: impl IntoIterator<Item = (u32, &'a EmissivePart)>) -> Self {
        let mut whole = EmissivePart::default();
        for (first, part) in parts {
            whole.append(first, part);
        }
        let (min, max) = (whole.min, whole.max);
        // Nothing drawn leaves the bounds inside out.
        let (center, radius) = if min.x > max.x {
            (Vec3::ZERO, 1.0)
        } else {
            (0.5 * (min + max), (0.5 * (max - min).length()).max(1.0))
        };
        Self {
            triangles: whole.triangles,
            center,
            radius,
        }
    }
}

/// Must match triangle_light_pmf in pathtrace.wgsl: both faces emit.
fn triangle_power(tri: &Triangle) -> f32 {
    let (a, b, c) = (
        Vec3::from_slice(&tri.v0),
        Vec3::from_slice(&tri.v1),
        Vec3::from_slice(&tri.v2),
    );
    let area = 0.5 * (b - a).cross(c - a).length();
    let custom = if tri.emission[3] > 0.5 { 1.0 } else { 0.0 };
    let emission = Vec3::from_slice(&tri.emission).max(Vec3::ZERO);
    2.0 * PI * area * luminance(emission).max(custom)
}

struct AnalyticLight {
    words: [f32; LIGHT_STRIDE],
    position: Vec3,
    /// Power in watts, or irradiance for a distant (sun) light.
    power: f32,
    distant: bool,
}

fn analytic_lights(scene: &Scene, pass: Pass) -> Vec<AnalyticLight> {
    let mut lights = Vec::new();
    for object in &scene.objects {
        let ObjectData::Light { light } = &object.data else {
            continue;
        };
        if !scene.is_drawn(object.id, pass) {
            continue;
        }
        let Some(transform) = scene.world_transform(object.id) else {
            continue;
        };
        let color = light.color.max(Vec3::ZERO);
        let energy = light.energy.max(0.0);
        let flux = luminance(color) * energy;
        if flux <= 0.0 || !flux.is_finite() {
            continue;
        }
        let position = transform.transform_point3(Vec3::ZERO);
        let down = transform
            .transform_vector3(Vec3::NEG_Y)
            .try_normalize()
            .unwrap_or(Vec3::NEG_Y);
        let mut kind = KIND_POINT;
        let mut radiance = color * energy;
        let mut radius_word = 0.0;
        let mut direction = down;
        let mut cos_angle = 0.0;
        let mut axis_u = Vec3::ZERO;
        let mut axis_v = Vec3::ZERO;
        let mut spot_scale = 0.0;
        match light.kind {
            LightKind::Point | LightKind::Spot => {
                let r = light.radius.max(0.0);
                radius_word = r;
                radiance /= if r > 0.0 {
                    4.0 * PI * PI * r * r
                } else {
                    4.0 * PI
                };
                if light.kind == LightKind::Spot {
                    kind = KIND_SPOT;
                    let half = (0.5 * light.spot_angle).clamp(0.0, PI);
                    cos_angle = half.cos();
                    let smooth = (1.0 - cos_angle) * light.spot_blend.clamp(0.0, 1.0);
                    spot_scale = if smooth > 1e-6 { 1.0 / smooth } else { 1.0e6 };
                }
            }
            LightKind::Sun => {
                kind = KIND_SUN;
                let half = (0.5 * light.sun_angle).clamp(0.0, 0.5 * PI);
                cos_angle = half.cos();
                // 1 - cos(h) without cancellation.
                radius_word = 2.0 * (0.5 * half).sin().powi(2);
                if half > 1e-6 {
                    radiance /= PI * half.sin().powi(2);
                } else {
                    radius_word = 0.0;
                }
            }
            LightKind::Area => {
                kind = if light.shape == AreaShape::Disk {
                    KIND_DISK
                } else {
                    KIND_RECT
                };
                axis_u = transform.transform_vector3(Vec3::X) * (0.5 * light.width.max(0.0));
                axis_v = transform.transform_vector3(Vec3::Z) * (0.5 * light.height.max(0.0));
                let extent = axis_u.length() * axis_v.length();
                let area = if kind == KIND_DISK {
                    PI * extent
                } else {
                    4.0 * extent
                };
                if area.is_nan() || area <= 1e-12 {
                    continue;
                }
                direction = axis_u.cross(axis_v).try_normalize().unwrap_or(down);
                radiance /= PI * area;
            }
            _ => continue,
        }
        if !radiance.is_finite() {
            continue;
        }
        let mut words = [0.0; LIGHT_STRIDE];
        // Every kind is selected by its flux: a spot shines as brightly as a
        // point light of the same power inside its cone.
        let power = flux;
        words[0..3].copy_from_slice(&position.to_array());
        words[3] = kind;
        words[4..7].copy_from_slice(&radiance.to_array());
        words[7] = radius_word;
        words[8..11].copy_from_slice(&direction.to_array());
        words[11] = cos_angle;
        words[12..15].copy_from_slice(&axis_u.to_array());
        words[15] = spot_scale;
        words[16..19].copy_from_slice(&axis_v.to_array());
        lights.push(AnalyticLight {
            words,
            position,
            power,
            distant: kind == KIND_SUN,
        });
    }
    lights
}

pub(crate) fn light_table(
    scene: &Scene,
    geometry: &EmissiveGeometry,
    environment: Option<EnvironmentLight<'_>>,
    indirect_clamp: f32,
    pass: Pass,
) -> Vec<u32> {
    let mut lights = analytic_lights(scene, pass);
    let environment_average = match &environment {
        Some(env) => env.map.average * env.strength.max(0.0),
        None => luminance(scene.world.color.max(Vec3::ZERO)) * scene.world.strength.max(0.0),
    };
    // Irradiance a uniform environment of this mean radiance delivers.
    let environment_irradiance = PI * environment_average;
    let has_environment = environment_irradiance > 0.0 && environment_irradiance.is_finite();

    // Two groups: distant lights (suns, environment) are weighted by their
    // irradiance, local lights (points, spots, areas, emissive triangles) by
    // their power. Each group's share follows the irradiance it is estimated
    // to deliver at the scene centre, clamped so neither group starves: a
    // single power scale for everything lets a large ground plane hand most
    // samples to the environment and starve a key light.
    let floor = (0.05 * geometry.radius).powi(2);
    let local_irradiance =
        |power: f32, at: Vec3| power / (4.0 * PI * at.distance_squared(geometry.center).max(floor));
    let (mut local_power, mut local_estimate) = (0.0_f64, 0.0_f64);
    let mut distant_estimate = if has_environment {
        f64::from(environment_irradiance)
    } else {
        0.0
    };
    for light in &lights {
        if light.distant {
            distant_estimate += f64::from(light.power);
        } else {
            local_power += f64::from(light.power);
            local_estimate += f64::from(local_irradiance(light.power, light.position));
        }
    }
    for &(_, power, centroid) in &geometry.triangles {
        local_power += f64::from(power);
        local_estimate += f64::from(local_irradiance(power, centroid));
    }
    let local_share = match (local_power > 0.0, distant_estimate > 0.0) {
        (true, true) => (local_estimate / (local_estimate + distant_estimate)).clamp(0.1, 0.9),
        (true, false) => 1.0,
        _ => 0.0,
    };
    let local_scale = if local_power > 0.0 {
        (local_share / local_power) as f32
    } else {
        0.0
    };
    let distant_scale = if distant_estimate > 0.0 {
        ((1.0 - local_share) / distant_estimate) as f32
    } else {
        0.0
    };
    let mut weights: Vec<f32> = lights
        .iter()
        .map(|light| {
            light.power
                * if light.distant {
                    distant_scale
                } else {
                    local_scale
                }
        })
        .collect();
    weights.extend(
        geometry
            .triangles
            .iter()
            .map(|&(_, power, _)| power * local_scale),
    );
    let environment_weight = environment_irradiance * distant_scale;
    let environment_entry = (has_environment && environment_weight > 0.0).then(|| {
        weights.push(environment_weight);
        weights.len() as u32 - 1
    });
    let total: f64 = weights.iter().map(|&p| f64::from(p)).sum();
    let entries = if total > 0.0 { weights.len() } else { 0 };
    for (light, weight) in lights.iter_mut().zip(&weights) {
        light.words[19] = *weight;
    }
    // Shadow rays look for surfaces they can cross: cut-out opacity, and
    // thin walls that transmit (shadow_pass in pathtrace.wgsl).
    let transparent = scene.materials.iter().any(|data| {
        let m = &data.material;
        m.geometry_opacity < 1.0 || (m.geometry_thin_walled && m.resolved_transmission().0 > 0.0)
    });

    let mut table = vec![0_u32; HEADER];
    let f = |v: f32| v.to_bits();
    table[0] = lights.len() as u32;
    table[1] = entries as u32;
    table[2] = environment_entry.filter(|_| entries > 0).unwrap_or(NONE);
    table[3] = u32::from(environment.is_some()) * FLAG_ENVIRONMENT_MAP
        + u32::from(transparent) * FLAG_TRANSPARENT;
    table[6] = f(local_scale);
    table[7] = f(environment_entry.map_or(0.0, |_| environment_weight));
    let rotation = environment.as_ref().map_or(0.0, |env| env.rotation);
    table[8] = f(rotation.cos());
    table[9] = f(rotation.sin());
    table[10] = f(environment
        .as_ref()
        .map_or(0.0, |env| env.strength.max(0.0)));
    table[11] = f(indirect_clamp.max(0.0));
    for light in &lights {
        table.extend(light.words.iter().map(|&v| f(v)));
    }
    table[12] = table.len() as u32;
    let mut running = 0.0_f64;
    for (index, weight) in weights.iter().enumerate().take(entries) {
        running += f64::from(*weight);
        table.push(f(if index + 1 == entries {
            1.0
        } else {
            (running / total) as f32
        }));
    }
    table[13] = table.len() as u32;
    table.extend(geometry.triangles.iter().map(|&(index, _, _)| index));
    if let Some(env) = &environment {
        table[4] = env.map.width;
        table[5] = env.map.height;
        table[14] = table.len() as u32;
        table.extend(env.map.marginal.iter().map(|&v| f(v)));
        table[15] = table.len() as u32;
        table.extend(env.map.conditional.iter().map(|&v| f(v)));
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::Light;

    #[test]
    fn selection_cdf_is_proportional_to_power_and_ends_at_one() {
        let mut scene = Scene::empty();
        scene.world.strength = 0.0;
        scene
            .add_light(
                "Key",
                Light {
                    kind: LightKind::Area,
                    energy: 300.0,
                    ..Default::default()
                },
            )
            .unwrap();
        scene
            .add_light(
                "Fill",
                Light {
                    kind: LightKind::Point,
                    energy: 100.0,
                    ..Default::default()
                },
            )
            .unwrap();
        let geometry = EmissiveGeometry {
            triangles: Vec::new(),
            center: Vec3::ZERO,
            radius: 1.0,
        };
        let table = light_table(&scene, &geometry, None, 0.0, Pass::Render);
        assert_eq!(table[0], 2);
        assert_eq!(table[1], 2);
        assert_eq!(table[2], NONE);
        let cdf = table[12] as usize;
        assert!((f32::from_bits(table[cdf]) - 0.75).abs() < 1e-6);
        assert_eq!(f32::from_bits(table[cdf + 1]), 1.0);
        // Area light radiance P / (pi A) for the default 1 x 1 square.
        let radiance = f32::from_bits(table[HEADER + 4]);
        assert!((radiance - 300.0 / PI).abs() < 1e-3, "{radiance}");
        let pmf = f32::from_bits(table[HEADER + 19]);
        assert!((pmf - 0.75).abs() < 1e-6);
    }

    #[test]
    fn render_hidden_lights_light_only_the_viewport() {
        let mut scene = Scene::empty();
        for name in ["Key", "Fill"] {
            scene
                .add_light(
                    name,
                    Light {
                        kind: LightKind::Point,
                        energy: 100.0,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let fill = scene.objects.last().unwrap().id;
        scene.object_mut(fill).unwrap().render_visible = false;
        let geometry = EmissiveGeometry {
            triangles: Vec::new(),
            center: Vec3::ZERO,
            radius: 1.0,
        };
        assert_eq!(
            light_table(&scene, &geometry, None, 0.0, Pass::Render)[0],
            1
        );
        assert_eq!(
            light_table(&scene, &geometry, None, 0.0, Pass::Viewport)[0],
            2
        );
    }

    #[test]
    fn distant_and_local_groups_split_by_irradiance() {
        let mut scene = Scene::empty();
        scene.world.strength = 1.0;
        scene.world.color = Vec3::ONE;
        scene
            .add_light(
                "Key",
                Light {
                    kind: LightKind::Point,
                    energy: 1000.0,
                    ..Default::default()
                },
            )
            .unwrap();
        // A huge scene: by power alone the environment would take nearly all
        // samples. The group split keeps the point light at least 10 percent.
        let geometry = EmissiveGeometry {
            triangles: Vec::new(),
            center: Vec3::new(0.0, 0.0, 200.0),
            radius: 400.0,
        };
        let table = light_table(&scene, &geometry, None, 0.0, Pass::Render);
        assert_eq!(table[1], 2);
        assert_eq!(table[2], 1);
        let light_pmf = f32::from_bits(table[HEADER + 19]);
        let environment_pmf = f32::from_bits(table[7]);
        assert!((light_pmf - 0.1).abs() < 1e-6, "{light_pmf}");
        assert!((light_pmf + environment_pmf - 1.0).abs() < 1e-6);
        let cdf = table[12] as usize;
        assert!((f32::from_bits(table[cdf]) - light_pmf).abs() < 1e-6);
    }

    #[test]
    fn environment_cdf_follows_luminance_and_solid_angle() {
        let (width, height) = (8, 4);
        let mut pixels = vec![[0.0, 0.0, 0.0, 1.0]; width * height];
        pixels[width + 3] = [1.0, 1.0, 1.0, 1.0];
        let map = EnvironmentMap::new(&pixels, width as u32, height as u32);
        assert_eq!(map.marginal, vec![0.0, 1.0, 1.0, 1.0]);
        assert_eq!(map.conditional[width + 2], 0.0);
        assert_eq!(map.conditional[width + 3], 1.0);
        let uniform = EnvironmentMap::new(&vec![[2.0, 2.0, 2.0, 1.0]; 64 * 32], 64, 32);
        assert!((uniform.average - 2.0).abs() < 0.01, "{}", uniform.average);
    }
}
