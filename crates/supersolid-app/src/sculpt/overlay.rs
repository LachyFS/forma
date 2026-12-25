//! The brush cursor: a ring lying on the surface under the pointer, a dashed
//! ring where the falloff halves the brush, and a short tick along the
//! normal. It is the theme accent while adding, the danger colour while
//! subtracting and neutral while smoothing. F and ⇧ F show a flat preview
//! with the value beside it. While symmetry is on, each mirror plane shows
//! as a faint frame in its axis colour, with the line where it cuts the
//! surface facing you.
use super::input::STRENGTH_SPAN;
use crate::app::Studio;
use crate::sketch::overlay::{Projector, ink, label, stroke_dashed, stroke_runs, to_point};
use crate::theme::Colors;
use glam::{Mat4, Vec2, Vec3};
use gpui::{App, Bounds, Pixels, Point, Window, point, px};
use supersolid_core::sculpt::{Brush, BrushFalloff};

/// How the brush will act, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Add,
    Subtract,
    Smooth,
}

/// One mirror plane: its axis, a frame around the mesh in the plane, and
/// the visible line where it cuts the surface (world space).
pub(crate) struct Mirror {
    axis: usize,
    frame: Vec<Vec3>,
    slice: Vec<[Vec3; 2]>,
}

pub(crate) struct SculptOverlay {
    colors: Colors,
    mirrors: Vec<Mirror>,
    tone: Tone,
    /// World-space ring on the surface: centre, normal, radius, falloff
    /// half radius (as a fraction).
    ring: Option<(Vec3, Vec3, f32, Option<f32>)>,
    /// Where symmetry mirrors the ring: centre, normal (world space).
    echoes: Vec<(Vec3, Vec3)>,
    /// Screen-space ring when the pointer is off the mesh.
    flat: Option<(Vec2, f32)>,
    /// F / ⇧ F preview: centre, radius, inner ring fraction, text.
    adjust: Option<(Vec2, f32, Option<f32>, String)>,
}

/// Where `falloff` weighs one half, as a fraction of the radius. `None`
/// for curves without a fade.
pub(crate) fn half_radius(falloff: BrushFalloff) -> Option<f32> {
    if falloff == BrushFalloff::Constant {
        return None;
    }
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (low + high) * 0.5;
        if falloff.weight(mid) > 0.5 {
            low = mid;
        } else {
            high = mid;
        }
    }
    Some((low + high) * 0.5)
}

/// Points of a circle of `radius` around `center` in the plane facing
/// `normal`.
fn circle(center: Vec3, normal: Vec3, radius: f32, segments: usize) -> Vec<Vec3> {
    let normal = normal.normalize_or(Vec3::Y);
    let (u, v) = normal.any_orthonormal_pair();
    (0..=segments)
        .map(|i| {
            let a = i as f32 / segments as f32 * std::f32::consts::TAU;
            center + (u * a.cos() + v * a.sin()) * radius
        })
        .collect()
}

/// Where the plane through the origin with the normal `plane` cuts the mesh:
/// one segment per crossed triangle, with that triangle's (unnormalized)
/// normal, all in the space of `positions`.
pub(crate) fn mirror_slice(
    positions: &[Vec3],
    triangles: &[[u32; 3]],
    plane: Vec3,
) -> Vec<[Vec3; 3]> {
    let mut out = Vec::new();
    for triangle in triangles {
        let corner = |i: u32| positions.get(i as usize).copied();
        let (Some(a), Some(b), Some(c)) = (
            corner(triangle[0]),
            corner(triangle[1]),
            corner(triangle[2]),
        ) else {
            continue;
        };
        let p = [a, b, c];
        let d = p.map(|v| v.dot(plane));
        let mut hits = [Vec3::ZERO; 2];
        let mut count = 0;
        for (a, b) in [(0, 1), (1, 2), (2, 0)] {
            if (d[a] < 0.0) != (d[b] < 0.0) && count < 2 {
                let t = d[a] / (d[a] - d[b]);
                hits[count] = p[a].lerp(p[b], t);
                count += 1;
            }
        }
        if count == 2 {
            out.push([hits[0], hits[1], (p[1] - p[0]).cross(p[2] - p[0])]);
        }
    }
    out
}

/// A frame in the mirror plane of `axis`, which has the normal `plane` and
/// goes through the origin, a little larger than the bounds `min`..`max` on
/// the other two axes.
fn mirror_frame(min: Vec3, max: Vec3, axis: usize, plane: Vec3) -> Vec<Vec3> {
    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
    let extent = max - min;
    let margin = extent.max_element() * 0.12;
    let corner = |a: f32, b: f32| {
        let mut p = Vec3::ZERO;
        p[u] = a;
        p[v] = b;
        // Shear tilts the plane away from the other two axes.
        p[axis] = -p.dot(plane) / plane[axis];
        p
    };
    let (u0, u1) = (min[u] - margin, max[u] + margin);
    let (v0, v1) = (min[v] - margin, max[v] + margin);
    vec![
        corner(u0, v0),
        corner(u1, v0),
        corner(u1, v1),
        corner(u0, v1),
        corner(u0, v0),
    ]
}

fn flat_circle(center: Vec2, radius: f32) -> Vec<Point<Pixels>> {
    (0..=72)
        .map(|i| {
            let a = i as f32 / 72.0 * std::f32::consts::TAU;
            to_point(center + Vec2::new(a.cos(), a.sin()) * radius)
        })
        .collect()
}

impl Studio {
    /// The symmetry planes that are on, with their visible slices. Slices
    /// are cached per mesh revision and hidden mid-stroke.
    fn sculpt_mirrors(&self) -> Vec<Mirror> {
        let Some(session) = self.sculpt.session.as_ref() else {
            return Vec::new();
        };
        let camera = &self.scene.camera;
        let eye = camera.position();
        let forward = (camera.target - eye).normalize_or(Vec3::NEG_Z);
        let normal_matrix = session.inverse.transpose();
        let (min, max) = session.mesh.bounds();
        let stroking = session.stroke.is_some();
        let mut mirrors = Vec::new();
        for axis in (0..3).filter(|axis| self.sculpt.symmetry[*axis]) {
            let frame = mirror_frame(min, max, axis, session.mesh.unstretch().row(axis))
                .into_iter()
                .map(|p| session.transform.transform_point3(p))
                .collect();
            let slice = if stroking {
                Vec::new()
            } else {
                session
                    .mirror_slice(axis)
                    .iter()
                    .filter_map(|[a, b, n]| {
                        let (a, b) = (
                            session.transform.transform_point3(*a),
                            session.transform.transform_point3(*b),
                        );
                        let toward = if camera.orthographic {
                            -forward
                        } else {
                            eye - (a + b) * 0.5
                        };
                        (normal_matrix.transform_vector3(*n).dot(toward) > 0.0).then_some([a, b])
                    })
                    .collect()
            };
            mirrors.push(Mirror { axis, frame, slice });
        }
        mirrors
    }

    pub(crate) fn sculpt_overlay(&self) -> Option<SculptOverlay> {
        let session = self.sculpt.session.as_ref()?;
        let colors = self.theme_colors();
        let mirrors = if session.adjust.is_some() {
            Vec::new()
        } else {
            self.sculpt_mirrors()
        };
        if let Some(adjust) = session.adjust {
            let settings = self.sculpt.current();
            let radius = self.sculpt.radius_px;
            let (ring, inner, text) = if adjust.strength {
                let span = settings.strength * STRENGTH_SPAN;
                (
                    span.max(radius),
                    Some(settings.strength),
                    format!("Strength {:.2}", settings.strength),
                )
            } else {
                (
                    radius,
                    half_radius(settings.falloff),
                    format!("{} px", radius.round()),
                )
            };
            return Some(SculptOverlay {
                colors,
                mirrors,
                tone: Tone::Add,
                ring: None,
                echoes: Vec::new(),
                flat: None,
                adjust: adjust.center.map(|center| (center, ring, inner, text)),
            });
        }
        let Some(hover) = session.hover else {
            return (!mirrors.is_empty()).then_some(SculptOverlay {
                colors,
                mirrors,
                tone: Tone::Add,
                ring: None,
                echoes: Vec::new(),
                flat: None,
                adjust: None,
            });
        };
        let settings = session
            .stroke
            .as_ref()
            .map(|stroke| stroke.settings.clone())
            .unwrap_or_else(|| {
                let mut settings = if hover.smooth {
                    self.sculpt.settings(Brush::Smooth)
                } else {
                    self.sculpt.current()
                };
                if hover.invert {
                    settings.subtract = !settings.subtract;
                }
                settings
            });
        let subtracting = settings.subtract != (settings.brush == Brush::Crease);
        let tone = if settings.brush == Brush::Smooth {
            Tone::Smooth
        } else if subtracting {
            Tone::Subtract
        } else {
            Tone::Add
        };
        let ring = hover.hit.map(|hit| {
            (
                hit.center,
                hit.normal,
                hit.radius,
                half_radius(settings.falloff),
            )
        });
        // Every combination of the mirrored axes, as the stroke applies.
        let echoes = ring
            .map(|(center, normal, ..)| {
                // Symmetry mirrors the mesh in its own space.
                let world = session.transform * Mat4::from_mat3(session.mesh.stretch());
                let inverse = world.inverse();
                let local = inverse.transform_point3(center);
                let local_normal = world.transpose().transform_vector3(normal);
                let axes: Vec<usize> = (0..3).filter(|a| self.sculpt.symmetry[*a]).collect();
                (1..1usize << axes.len())
                    .map(|mask| {
                        let mut flip = Vec3::ONE;
                        for (bit, axis) in axes.iter().enumerate() {
                            if mask & (1 << bit) != 0 {
                                flip[*axis] = -1.0;
                            }
                        }
                        let normal = inverse
                            .transpose()
                            .transform_vector3(local_normal * flip)
                            .normalize_or(normal);
                        (world.transform_point3(local * flip), normal)
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(SculptOverlay {
            colors,
            mirrors,
            tone,
            echoes,
            flat: ring
                .is_none()
                .then_some((hover.screen, self.sculpt.radius_px)),
            ring,
            adjust: None,
        })
    }
}

pub(crate) fn paint(
    overlay: &SculptOverlay,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let t = overlay.colors;
    let color = match overlay.tone {
        Tone::Add => t.accent,
        Tone::Subtract => t.danger,
        Tone::Smooth => t.text,
    };
    let halo = ink(0x000000, if t.dark { 0.45 } else { 0.22 });
    let projector = Projector { matrix, bounds };
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        // Mirror planes first, quiet enough to sit under everything else.
        for mirror in &overlay.mirrors {
            let axis = t.axis[mirror.axis.min(2)];
            for run in projector.polyline(&mirror.frame) {
                stroke_dashed(window, &run, 1., ink(axis, 0.4), [6.0, 5.0]);
            }
            let slice: Vec<Vec<Point<Pixels>>> = mirror
                .slice
                .iter()
                .filter_map(|[a, b]| Some(vec![projector.point(*a)?, projector.point(*b)?]))
                .collect();
            stroke_runs(window, &slice, 1.25, ink(axis, 0.7));
        }
        if let Some((center, normal, radius, half)) = overlay.ring {
            // Where symmetry repeats the dab: a quiet ring, no halo.
            for (echo, echo_normal) in &overlay.echoes {
                let lifted = *echo + *echo_normal * radius * 0.02;
                let rim = projector.polyline(&circle(lifted, *echo_normal, radius, 56));
                for run in &rim {
                    stroke_dashed(window, run, 1.25, ink(color, 0.55), [5.0, 4.0]);
                }
            }
            // Lift the ring off the surface a little so it never sinks in.
            let lifted = center + normal * radius * 0.02;
            let rim = projector.polyline(&circle(lifted, normal, radius, 72));
            stroke_runs(window, &rim, 3.5, halo);
            stroke_runs(window, &rim, 1.5, ink(color, 1.0));
            if let Some(half) = half {
                for run in projector.polyline(&circle(lifted, normal, radius * half, 56)) {
                    stroke_dashed(window, &run, 3.0, halo, [4.0, 4.0]);
                    stroke_dashed(window, &run, 1.5, ink(color, 0.95), [4.0, 4.0]);
                }
            }
            let tick = projector.polyline(&[lifted, lifted + normal * radius * 0.3]);
            stroke_runs(window, &tick, 3.0, halo);
            stroke_runs(window, &tick, 1.5, ink(color, 0.9));
        }
        if let Some((center, radius)) = overlay.flat {
            let rim = flat_circle(center, radius);
            stroke_runs(window, std::slice::from_ref(&rim), 3.0, halo);
            stroke_runs(window, &[rim], 1.0, ink(t.text, 0.55));
        }
        if let Some((center, radius, inner, text)) = &overlay.adjust {
            let rim = flat_circle(*center, *radius);
            stroke_runs(window, std::slice::from_ref(&rim), 3.5, halo);
            stroke_runs(window, &[rim], 1.5, ink(t.accent, 1.0));
            if let Some(inner) = inner {
                let ring = flat_circle(*center, radius * inner);
                stroke_dashed(window, &ring, 1.25, ink(t.accent, 0.75), [4.0, 4.0]);
            }
            label(
                window,
                cx,
                text,
                point(px(center.x), px(center.y)),
                ink(t.text, 1.0),
                ink(t.surface, 0.92),
                Some(ink(t.border, 1.0)),
                12.0,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{circle, half_radius, mirror_frame, mirror_slice};
    use glam::Vec3;
    use supersolid_core::sculpt::BrushFalloff;

    #[test]
    fn half_radius_lands_where_the_curve_halves() {
        for falloff in BrushFalloff::ALL {
            match half_radius(falloff) {
                Some(t) => assert!((falloff.weight(t) - 0.5).abs() < 1.0e-3, "{falloff:?}"),
                None => assert_eq!(falloff, BrushFalloff::Constant),
            }
        }
        let smooth = half_radius(BrushFalloff::Smooth).unwrap();
        assert!((smooth - 0.5).abs() < 1.0e-4);
    }

    #[test]
    fn mirror_slices_lie_in_the_plane() {
        let mesh = supersolid_core::Mesh::primitive(supersolid_core::Primitive::Sphere);
        let triangles: Vec<[u32; 3]> = mesh.triangles();
        for axis in 0..3 {
            let slice = mirror_slice(&mesh.positions, &triangles, Vec3::AXES[axis]);
            assert!(slice.len() >= 8, "axis {axis}: {} segments", slice.len());
            for [a, b, n] in &slice {
                assert!(a[axis].abs() < 1.0e-5 && b[axis].abs() < 1.0e-5);
                assert!(n.length() > 0.0);
            }
        }
    }

    #[test]
    fn mirror_frames_surround_the_bounds() {
        for plane in [Vec3::X, Vec3::new(0.5, 0.3, -0.8)] {
            let frame = mirror_frame(Vec3::splat(-1.0), Vec3::splat(1.0), 0, plane);
            assert_eq!(frame.len(), 5);
            assert_eq!(frame[0], frame[4]);
            for p in &frame {
                assert!(p.dot(plane).abs() < 1.0e-6);
                assert!(p.y.abs() > 1.0 && p.z.abs() > 1.0);
            }
        }
    }

    #[test]
    fn rings_lie_in_the_surface_plane() {
        let normal = Vec3::new(0.3, 0.8, -0.5).normalize();
        let center = Vec3::new(1.0, 2.0, 3.0);
        for p in circle(center, normal, 0.7, 32) {
            assert!((p - center).dot(normal).abs() < 1.0e-5);
            assert!(((p - center).length() - 0.7).abs() < 1.0e-5);
        }
    }
}
