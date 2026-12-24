//! Brush kinds, falloff curves and the settings a stroke is made with.
use glam::{Mat3, Vec3};
use serde::{Deserialize, Serialize};

/// A sculpt brush.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Brush {
    /// Push the surface out (or in) along the average normal under the brush.
    #[default]
    Draw,
    /// Build up flat strips of clay, like a spatula laying material on.
    ClayStrips,
    /// Swell the surface along each vertex's own normal.
    Inflate,
    /// Relax bumps and noise; inverted, it sharpens detail.
    Smooth,
    /// Level the surface towards the average plane; inverted, it adds contrast.
    Flatten,
    /// Cut a sharp groove (or ridge) and pinch its sides together.
    Crease,
    /// Drag a region of the surface with the pointer.
    Grab,
    /// Pull the surface towards the brush centre; inverted, push it away.
    Pinch,
    /// Paint a mask that protects the surface from other brushes.
    Mask,
}

impl Brush {
    /// Every brush, in tool rail order.
    pub const ALL: [Brush; 9] = [
        Brush::Draw,
        Brush::ClayStrips,
        Brush::Inflate,
        Brush::Smooth,
        Brush::Flatten,
        Brush::Crease,
        Brush::Grab,
        Brush::Pinch,
        Brush::Mask,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Draw => "Draw",
            Self::ClayStrips => "Clay strips",
            Self::Inflate => "Inflate",
            Self::Smooth => "Smooth",
            Self::Flatten => "Flatten",
            Self::Crease => "Crease",
            Self::Grab => "Grab",
            Self::Pinch => "Pinch",
            Self::Mask => "Mask",
        }
    }

    /// One sentence for tooltips.
    pub fn description(self) -> &'static str {
        match self {
            Self::Draw => "Push the surface out. Hold Ctrl to push it in.",
            Self::ClayStrips => "Lay on flat strips of clay. Hold Ctrl to carve them away.",
            Self::Inflate => "Swell the surface. Hold Ctrl to deflate it.",
            Self::Smooth => "Relax bumps and noise. Hold Ctrl to sharpen detail.",
            Self::Flatten => "Level the surface. Hold Ctrl to add contrast.",
            Self::Crease => "Cut a sharp groove. Hold Ctrl for a ridge.",
            Self::Grab => "Drag part of the surface with the pointer.",
            Self::Pinch => "Pull the surface together. Hold Ctrl to push it apart.",
            Self::Mask => "Protect the surface from other brushes. Hold Ctrl to erase.",
        }
    }

    /// Names of the two directions, for the Add/Subtract switch. `None` for
    /// brushes without a direction.
    pub fn directions(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Draw | Self::ClayStrips => Some(("Add", "Subtract")),
            Self::Inflate => Some(("Inflate", "Deflate")),
            Self::Smooth => Some(("Smooth", "Sharpen")),
            Self::Flatten => Some(("Flatten", "Contrast")),
            Self::Crease => Some(("Ridge", "Groove")),
            Self::Pinch => Some(("Pinch", "Magnify")),
            Self::Mask => Some(("Paint", "Erase")),
            Self::Grab => None,
        }
    }

    pub fn default_strength(self) -> f32 {
        match self {
            Self::Grab | Self::Mask => 1.0,
            _ => 0.5,
        }
    }

    pub fn default_falloff(self) -> BrushFalloff {
        match self {
            Self::Crease | Self::Pinch => BrushFalloff::Sharp,
            _ => BrushFalloff::Smooth,
        }
    }

    /// Whether the brush works on the mask rather than the shape.
    pub fn is_mask(self) -> bool {
        self == Self::Mask
    }
}

/// How a brush's effect fades from its centre (t = 0) to its rim (t = 1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BrushFalloff {
    /// Smoothstep: soft at the centre and the rim.
    #[default]
    Smooth,
    /// A dome: full strength most of the way out.
    Sphere,
    /// Square root: broad with a quick fade at the rim.
    Root,
    /// Quadratic: strong at the centre, tapering fast.
    Sharp,
    /// A straight cone.
    Linear,
    /// Full strength everywhere under the brush.
    Constant,
}

impl BrushFalloff {
    pub const ALL: [BrushFalloff; 6] = [
        BrushFalloff::Smooth,
        BrushFalloff::Sphere,
        BrushFalloff::Root,
        BrushFalloff::Sharp,
        BrushFalloff::Linear,
        BrushFalloff::Constant,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Smooth => "Smooth",
            Self::Sphere => "Sphere",
            Self::Root => "Root",
            Self::Sharp => "Sharp",
            Self::Linear => "Linear",
            Self::Constant => "Constant",
        }
    }

    /// Weight at normalized distance `t` from the centre: 1 at the centre,
    /// 0 beyond the rim.
    #[inline]
    pub fn weight(self, t: f32) -> f32 {
        if t.is_nan() || t > 1.0 {
            return 0.0;
        }
        let t = t.max(0.0);
        match self {
            Self::Smooth => 1.0 - t * t * (3.0 - 2.0 * t),
            Self::Sphere => (1.0 - t * t).sqrt(),
            Self::Root => (1.0 - t).sqrt(),
            Self::Sharp => (1.0 - t) * (1.0 - t),
            Self::Linear => 1.0 - t,
            Self::Constant => 1.0,
        }
    }

    /// The integral of [`BrushFalloff::weight`] over 0..1, used to make a
    /// stroke raise the same height whatever the curve.
    pub(crate) fn integral(self) -> f32 {
        match self {
            Self::Smooth | Self::Linear => 0.5,
            Self::Sphere => std::f32::consts::FRAC_PI_4,
            Self::Root => 2.0 / 3.0,
            Self::Sharp => 1.0 / 3.0,
            Self::Constant => 1.0,
        }
    }
}

/// Everything about a brush except where it is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrushSettings {
    pub brush: Brush,
    /// 0 to 1. A full-strength Draw stroke raises about half the radius.
    pub strength: f32,
    pub falloff: BrushFalloff,
    /// Work in the brush's second direction (Ctrl while stroking).
    pub subtract: bool,
    /// Leave surfaces facing away from the viewer alone. Grab ignores it.
    pub front_faces_only: bool,
    /// 0 to 1: smoothing applied after every dab of a shaping brush.
    pub auto_smooth: f32,
    /// Mirror strokes across the object's local X, Y and Z planes.
    pub symmetry: [bool; 3],
    /// Distance between dabs as a fraction of the radius. Strokes place
    /// dabs this far apart; strengths are scaled so a stroke has the same
    /// effect at any spacing.
    pub spacing: f32,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self {
            brush: Brush::Draw,
            strength: 0.5,
            falloff: BrushFalloff::Smooth,
            subtract: false,
            front_faces_only: true,
            auto_smooth: 0.0,
            symmetry: [true, false, false],
            spacing: 0.1,
        }
    }
}

impl BrushSettings {
    pub fn for_brush(brush: Brush) -> Self {
        Self {
            brush,
            strength: brush.default_strength(),
            falloff: brush.default_falloff(),
            subtract: brush == Brush::Crease,
            ..Self::default()
        }
    }
}

/// One stamp of a brush, in the space of the working copy it is applied to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dab {
    /// The point on the surface under the pointer.
    pub center: Vec3,
    pub radius: f32,
    /// Surface normal at the centre, used when the area under the brush has
    /// no usable average normal.
    pub normal: Vec3,
    /// Unit direction from the surface towards the viewer.
    pub view: Vec3,
    /// Unit direction of travel along the stroke, or zero.
    pub tangent: Vec3,
    /// Pen pressure, 0 to 1.
    pub pressure: f32,
}

impl Dab {
    pub fn new(center: Vec3, radius: f32, normal: Vec3, view: Vec3) -> Self {
        Self {
            center,
            radius,
            normal,
            view,
            tangent: Vec3::ZERO,
            pressure: 1.0,
        }
    }

    /// This dab on the other side of a mirror. `flip` is its own inverse, so
    /// its transpose takes normals across.
    pub(crate) fn mirrored(&self, flip: Mat3) -> Self {
        Self {
            center: flip * self.center,
            normal: flip.transpose() * self.normal,
            view: flip * self.view,
            tangent: flip * self.tangent,
            ..*self
        }
    }
}

/// The reflections a stroke is applied with: the identity first, then each
/// combination of the enabled mirror axes.
pub(crate) fn symmetry_signs(symmetry: [bool; 3]) -> impl Iterator<Item = Vec3> {
    let enabled = symmetry
        .iter()
        .enumerate()
        .fold(0u8, |bits, (axis, &on)| bits | (u8::from(on) << axis));
    (0u8..8)
        .filter(move |flip| flip & !enabled == 0)
        .map(|flip| {
            Vec3::new(
                if flip & 1 != 0 { -1.0 } else { 1.0 },
                if flip & 2 != 0 { -1.0 } else { 1.0 },
                if flip & 4 != 0 { -1.0 } else { 1.0 },
            )
        })
}
