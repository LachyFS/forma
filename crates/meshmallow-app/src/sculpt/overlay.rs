//! The brush cursor: a ring lying on the surface under the pointer, a dashed
//! ring where the falloff halves the brush, and a short tick along the
//! normal. It is the theme accent while adding, the danger colour while
//! subtracting and neutral while smoothing. F and ⇧ F show a flat preview
//! with the value beside it.
use super::input::STRENGTH_SPAN;
use crate::app::Studio;
use crate::sketch::overlay::{Projector, ink, label, stroke_dashed, stroke_runs, to_point};
use crate::theme::Colors;
use glam::{Mat4, Vec2, Vec3};
use gpui::{App, Bounds, Pixels, Point, Window, point, px};
use meshmallow_core::sculpt::{Brush, BrushFalloff};

/// How the brush will act, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Add,
    Subtract,
    Smooth,
}

pub(crate) struct SculptOverlay {
    colors: Colors,
    tone: Tone,
    /// World-space ring on the surface: centre, normal, radius, falloff
    /// half radius (as a fraction).
    ring: Option<(Vec3, Vec3, f32, Option<f32>)>,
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

fn flat_circle(center: Vec2, radius: f32) -> Vec<Point<Pixels>> {
    (0..=72)
        .map(|i| {
            let a = i as f32 / 72.0 * std::f32::consts::TAU;
            to_point(center + Vec2::new(a.cos(), a.sin()) * radius)
        })
        .collect()
}

impl Studio {
    pub(crate) fn sculpt_overlay(&self) -> Option<SculptOverlay> {
        let session = self.sculpt.session.as_ref()?;
        let colors = self.theme_colors();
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
                tone: Tone::Add,
                ring: None,
                flat: None,
                adjust: Some((adjust.center, ring, inner, text)),
            });
        }
        let hover = session.hover?;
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
        Some(SculptOverlay {
            colors,
            tone,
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
        if let Some((center, normal, radius, half)) = overlay.ring {
            // Lift the ring off the surface a little so it never sinks in.
            let lifted = center + normal * radius * 0.02;
            let rim = projector.polyline(&circle(lifted, normal, radius, 72));
            stroke_runs(window, &rim, 3.5, halo);
            stroke_runs(window, &rim, 1.5, ink(color, 1.0));
            if let Some(half) = half {
                for run in projector.polyline(&circle(lifted, normal, radius * half, 56)) {
                    stroke_dashed(window, &run, 1.25, ink(color, 0.75), [4.0, 4.0]);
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
    use super::{circle, half_radius};
    use glam::Vec3;
    use meshmallow_core::sculpt::BrushFalloff;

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
    fn rings_lie_in_the_surface_plane() {
        let normal = Vec3::new(0.3, 0.8, -0.5).normalize();
        let center = Vec3::new(1.0, 2.0, 3.0);
        for p in circle(center, normal, 0.7, 32) {
            assert!((p - center).dot(normal).abs() < 1.0e-5);
            assert!(((p - center).length() - 0.7).abs() < 1.0e-5);
        }
    }
}
