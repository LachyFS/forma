//! Supersolid patch: how glyphs are rasterized and blended, for applications
//! that want text to match another platform's look.
//!
//! The defaults are upstream GPUI's: hinted outlines, no emboldening, and
//! the `GPUI_FONTS_*` environment variables (or their defaults) for gamma
//! and contrast. Supersolid's browser build turns hinting off and adds a
//! little weight so Inter reads as it does through Core Text on macOS.
//! Set the options before the first window opens: rasterized glyphs are
//! cached, and a renderer reads the blending options when it is created.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static HINTING: AtomicBool = AtomicBool::new(true);
static EMBOLDEN: AtomicU32 = AtomicU32::new(0);
static GAMMA: AtomicU32 = AtomicU32::new(f32::NAN.to_bits());
static CONTRAST: AtomicU32 = AtomicU32::new(f32::NAN.to_bits());

/// Glyph rasterization and blending options.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextTuning {
    /// Hint outlines to the pixel grid (upstream default: on).
    pub hinting: bool,
    /// Faux-bold outline offset in logical pixels, scaled by the window's
    /// scale factor (upstream default: 0).
    pub embolden: f32,
    /// Gamma of the alpha correction, 1.0 to 2.2 (`None`: upstream default).
    pub gamma: Option<f32>,
    /// Grayscale enhanced contrast, 0 or more (`None`: upstream default).
    pub grayscale_contrast: Option<f32>,
}

/// Apply `tuning` to glyphs rasterized and renderers created from now on.
pub fn set_text_tuning(tuning: TextTuning) {
    HINTING.store(tuning.hinting, Ordering::Relaxed);
    EMBOLDEN.store(tuning.embolden.max(0.).to_bits(), Ordering::Relaxed);
    GAMMA.store(
        tuning.gamma.unwrap_or(f32::NAN).to_bits(),
        Ordering::Relaxed,
    );
    CONTRAST.store(
        tuning.grayscale_contrast.unwrap_or(f32::NAN).to_bits(),
        Ordering::Relaxed,
    );
}

pub(crate) fn hinting() -> bool {
    HINTING.load(Ordering::Relaxed)
}

pub(crate) fn embolden() -> f32 {
    f32::from_bits(EMBOLDEN.load(Ordering::Relaxed))
}

pub(crate) fn gamma() -> Option<f32> {
    Some(f32::from_bits(GAMMA.load(Ordering::Relaxed))).filter(|gamma| gamma.is_finite())
}

pub(crate) fn grayscale_contrast() -> Option<f32> {
    Some(f32::from_bits(CONTRAST.load(Ordering::Relaxed))).filter(|value| value.is_finite())
}
