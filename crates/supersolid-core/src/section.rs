//! A cut through the view that shows the inside of parts.
use crate::Ray;
use anyhow::{Result, ensure};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Everything behind a plane is left out of the view. Nothing about the model
/// changes: exports, measurements and booleans ignore it.
///
/// It belongs to the view like the camera does, so it is saved with the
/// document and undo leaves it alone.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SectionView {
    /// Any point on the plane, in world space.
    pub origin: Vec3,
    /// Of length one, towards the side that stays.
    pub normal: Vec3,
    /// Off keeps the plane for when it is turned on again.
    pub enabled: bool,
    /// Draw hatching on the cut.
    pub hatch: bool,
}

impl SectionView {
    /// A cut that is on and hatched. `None` when `normal` has no direction.
    pub fn new(origin: Vec3, normal: Vec3) -> Option<Self> {
        let normal = normal.try_normalize()?;
        origin.is_finite().then_some(Self {
            origin,
            normal,
            enabled: true,
            hatch: true,
        })
    }

    /// How far `p` is in front of the plane. Zero or more is kept.
    pub fn side(&self, p: Vec3) -> f32 {
        self.normal.dot(p - self.origin)
    }

    /// The part of `ray` that is kept, as distances in units of its direction,
    /// or `None` when all of it is cut away. A section that is off keeps the
    /// whole ray, so picking can always go through here.
    pub fn clip(&self, ray: Ray) -> Option<(f32, f32)> {
        const WHOLE: (f32, f32) = (0.0, f32::INFINITY);
        if !self.enabled {
            return Some(WHOLE);
        }
        let side = self.side(ray.origin);
        let rate = self.normal.dot(ray.direction);
        if side >= 0.0 {
            return Some(if rate < 0.0 {
                (0.0, side / -rate)
            } else {
                WHOLE
            });
        }
        if rate <= 0.0 {
            return None;
        }
        let enter = -side / rate;
        enter.is_finite().then_some((enter, f32::INFINITY))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.origin.is_finite()
                && self.origin.abs().max_element() <= 1.0e8
                && self.normal.is_finite()
                && (self.normal.length() - 1.0).abs() < 1.0e-3,
            "Invalid section view"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::SectionView;
    use crate::Ray;
    use glam::Vec3;

    fn ray(origin: Vec3, direction: Vec3) -> Ray {
        Ray { origin, direction }
    }

    #[test]
    fn rays_keep_the_part_in_front_of_the_plane() {
        let up = SectionView::new(Vec3::new(5.0, 0.01, 0.0), Vec3::Y * 3.0).unwrap();
        assert_eq!(up.normal, Vec3::Y);
        assert!(up.side(Vec3::new(-4.0, 0.02, 9.0)) > 0.0);
        assert_eq!(up.side(up.origin), 0.0);

        let above = Vec3::new(0.0, 0.05, 0.0);
        let below = Vec3::new(0.0, -0.03, 0.0);
        let near = |found: Option<(f32, f32)>, start: f32, end: f32| {
            let (a, b) = found.unwrap();
            assert!((a - start).abs() < 1.0e-6, "{a} {start}");
            assert!(b == end || (b - end).abs() < 1.0e-6, "{b} {end}");
        };
        near(up.clip(ray(above, Vec3::Y)), 0.0, f32::INFINITY);
        near(up.clip(ray(above, Vec3::X)), 0.0, f32::INFINITY);
        near(up.clip(ray(above, -Vec3::Y)), 0.0, 0.04);
        // Distances count in the ray's own direction, whatever its length.
        near(up.clip(ray(above, Vec3::Y * -2.0)), 0.0, 0.02);
        near(up.clip(ray(below, Vec3::Y)), 0.04, f32::INFINITY);
        assert_eq!(up.clip(ray(below, Vec3::X)), None);
        assert_eq!(up.clip(ray(below, -Vec3::Y)), None);
        // So nearly parallel that it never arrives.
        assert_eq!(up.clip(ray(below, Vec3::new(1.0, 1.0e-45, 0.0))), None);

        let off = SectionView {
            enabled: false,
            ..up
        };
        near(off.clip(ray(below, -Vec3::Y)), 0.0, f32::INFINITY);
    }

    #[test]
    fn a_plane_needs_a_direction() {
        assert_eq!(SectionView::new(Vec3::ZERO, Vec3::ZERO), None);
        assert_eq!(SectionView::new(Vec3::NAN, Vec3::X), None);
        let good = SectionView::new(Vec3::ZERO, Vec3::X).unwrap();
        good.validate().unwrap();
        for bad in [
            SectionView {
                normal: Vec3::splat(1.0),
                ..good
            },
            SectionView {
                origin: Vec3::splat(f32::INFINITY),
                ..good
            },
        ] {
            assert!(bad.validate().is_err());
        }
    }
}
