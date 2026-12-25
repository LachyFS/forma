//! Keyframe animation: scene playback settings and per-object actions.
//!
//! An [`Action`] holds the F-curves of one object. Each [`FCurve`] animates
//! one number addressed by a dotted path in the same vocabulary as the
//! `set` op (`transform.translation.x`, `visible`, `material.base_color.r`,
//! `light.energy`, `camera.focal_length_mm`). Material, light and camera
//! paths are generic over serde, so fields added to those types animate
//! without changes here. Curves interpolate the way Blender's do: Bezier
//! keys with automatic handles, Blender's continuous-acceleration handle
//! smoothing, constant and linear keys, and the Penner easing presets
//! (see `animation/curve.rs`, checked against values sampled from Blender).
//!
//! Evaluation writes animated values into the scene itself, as Blender
//! writes them into properties: [`set_frame`] moves the playhead and
//! [`apply`] re-evaluates at it. A value edited without keying keeps its new
//! value until the frame changes. [`evaluate`] returns an evaluated copy.
mod curve;
#[cfg(test)]
mod tests;

pub use curve::FRAME_EPSILON;

use crate::{Material, ObjectData, Scene};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

/// Most curves one action may hold.
pub const MAX_CURVES_PER_ACTION: usize = 4096;
/// Most keys one curve may hold.
pub const MAX_KEYS_PER_CURVE: usize = 100_000;
/// Frames are limited to +/- this value.
pub const MAX_FRAME: f32 = 1.0e6;

/// Scene-level playback settings and every object's action. Saved with the
/// scene; a scene without animation serializes exactly as before.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Animation {
    /// Frames per second for playback and video output.
    pub fps: f32,
    pub frame_start: i32,
    pub frame_end: i32,
    /// The playhead. Animated values in the scene are evaluated here.
    pub frame: f32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
}

impl Default for Animation {
    fn default() -> Self {
        Self {
            fps: 24.0,
            frame_start: 1,
            frame_end: 120,
            frame: 1.0,
            actions: Vec::new(),
        }
    }
}

/// The animation of one object.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// The animated object's id.
    pub object: u64,
    #[serde(default)]
    pub curves: Vec<FCurve>,
}

/// One animated number over time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FCurve {
    /// Dotted path, as accepted by `set`, ending at one number:
    /// `transform.rotation.z`, `material.base_color.g`, `light.energy`.
    pub path: String,
    /// Keys sorted by frame.
    #[serde(default)]
    pub keys: Vec<Keyframe>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub extrapolation: Extrapolation,
    /// How automatic handles are smoothed (Blender's "Auto Handle Smoothing").
    #[serde(default, skip_serializing_if = "is_default")]
    pub smoothing: Smoothing,
    /// A muted curve is not evaluated.
    #[serde(default, skip_serializing_if = "is_default")]
    pub muted: bool,
}

/// A key: a value at a frame, the interpolation of the segment after it,
/// and its Bezier handles.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Keyframe {
    pub frame: f32,
    pub value: f32,
    /// Interpolation from this key to the next.
    #[serde(default)]
    pub interpolation: Interpolation,
    /// Which end of an easing preset eases; Bezier keys ignore it.
    #[serde(default, skip_serializing_if = "is_default")]
    pub easing: Easing,
    /// Left (incoming) Bezier handle, absolute frame and value.
    #[serde(default)]
    pub left: Handle,
    /// Right (outgoing) Bezier handle.
    #[serde(default)]
    pub right: Handle,
    /// Overshoot of `back` easing.
    #[serde(default = "default_back", skip_serializing_if = "is_default_back")]
    pub back: f32,
    /// Amplitude of `elastic` easing.
    #[serde(
        default = "default_amplitude",
        skip_serializing_if = "is_default_amplitude"
    )]
    pub amplitude: f32,
    /// Period of `elastic` easing.
    #[serde(default = "default_period", skip_serializing_if = "is_default_period")]
    pub period: f32,
}

/// A Bezier handle. Automatic and vector handles are recomputed from the
/// neighbouring keys whenever keys change, so their positions can be left
/// out of hand-written JSON.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Handle {
    #[serde(rename = "type", default)]
    pub kind: HandleType,
    #[serde(default)]
    pub frame: f32,
    #[serde(default)]
    pub value: f32,
}

/// Interpolation of the segment that starts at a key. The easing presets
/// (`sine` to `elastic`) use the key's [`Easing`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Interpolation {
    /// Hold the value until the next key.
    Constant,
    Linear,
    /// A smooth curve shaped by the key's handles (the default).
    #[default]
    Bezier,
    Sine,
    Quad,
    Cubic,
    Quart,
    Quint,
    Expo,
    Circ,
    Back,
    Bounce,
    Elastic,
}

impl Interpolation {
    pub const ALL: [Self; 13] = [
        Self::Constant,
        Self::Linear,
        Self::Bezier,
        Self::Sine,
        Self::Quad,
        Self::Cubic,
        Self::Quart,
        Self::Quint,
        Self::Expo,
        Self::Circ,
        Self::Back,
        Self::Bounce,
        Self::Elastic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Constant => "Constant",
            Self::Linear => "Linear",
            Self::Bezier => "Bezier",
            Self::Sine => "Sine",
            Self::Quad => "Quadratic",
            Self::Cubic => "Cubic",
            Self::Quart => "Quartic",
            Self::Quint => "Quintic",
            Self::Expo => "Exponential",
            Self::Circ => "Circular",
            Self::Back => "Back",
            Self::Bounce => "Bounce",
            Self::Elastic => "Elastic",
        }
    }

    /// Whether the key's [`Easing`] changes this interpolation.
    pub fn uses_easing(self) -> bool {
        !matches!(self, Self::Constant | Self::Linear | Self::Bezier)
    }
}

/// Which end of an easing preset eases. `auto` is Blender's per-preset
/// default: out for back, bounce and elastic, in for the others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    #[default]
    Auto,
    In,
    Out,
    #[serde(alias = "in-out")]
    InOut,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HandleType {
    /// Placed by hand; never recomputed.
    Free,
    /// Placed by hand, kept in line with the other handle.
    Aligned,
    /// Points a third of the way to the neighbouring key.
    Vector,
    /// Smooth, may overshoot between keys.
    Auto,
    /// Smooth without overshoot: flat at extremes (the default).
    #[default]
    #[serde(alias = "auto-clamped")]
    AutoClamped,
}

impl HandleType {
    pub const ALL: [Self; 5] = [
        Self::AutoClamped,
        Self::Auto,
        Self::Vector,
        Self::Aligned,
        Self::Free,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Aligned => "Aligned",
            Self::Vector => "Vector",
            Self::Auto => "Auto",
            Self::AutoClamped => "Auto clamped",
        }
    }
}

/// Value before the first key and after the last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Extrapolation {
    /// Hold the end values.
    #[default]
    Constant,
    /// Continue along the end slopes.
    Linear,
}

/// Blender's automatic handle smoothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Smoothing {
    /// Each handle from its two neighbours only (Blender before 2.8).
    None,
    /// Handles chosen so acceleration is continuous through each key
    /// (Blender's default).
    #[default]
    ContinuousAcceleration,
}

/// The easing choices the timeline offers, as interpolation and easing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EasePreset {
    /// Bezier with automatic handles.
    Smooth,
    Linear,
    Constant,
    #[serde(alias = "ease-in")]
    EaseIn,
    #[serde(alias = "ease-out")]
    EaseOut,
    #[serde(alias = "ease-in-out")]
    EaseInOut,
    Back,
    Bounce,
    Elastic,
}

impl EasePreset {
    pub const ALL: [Self; 9] = [
        Self::Smooth,
        Self::Linear,
        Self::Constant,
        Self::EaseIn,
        Self::EaseOut,
        Self::EaseInOut,
        Self::Back,
        Self::Bounce,
        Self::Elastic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Smooth => "Smooth",
            Self::Linear => "Linear",
            Self::Constant => "Constant",
            Self::EaseIn => "Ease in",
            Self::EaseOut => "Ease out",
            Self::EaseInOut => "Ease in out",
            Self::Back => "Back",
            Self::Bounce => "Bounce",
            Self::Elastic => "Elastic",
        }
    }

    pub fn interpolation(self) -> (Interpolation, Easing) {
        match self {
            Self::Smooth => (Interpolation::Bezier, Easing::Auto),
            Self::Linear => (Interpolation::Linear, Easing::Auto),
            Self::Constant => (Interpolation::Constant, Easing::Auto),
            Self::EaseIn => (Interpolation::Cubic, Easing::In),
            Self::EaseOut => (Interpolation::Cubic, Easing::Out),
            Self::EaseInOut => (Interpolation::Cubic, Easing::InOut),
            Self::Back => (Interpolation::Back, Easing::Out),
            Self::Bounce => (Interpolation::Bounce, Easing::Out),
            Self::Elastic => (Interpolation::Elastic, Easing::Out),
        }
    }

    /// The preset a key's interpolation matches, if any.
    pub fn of(key: &Keyframe) -> Option<Self> {
        let easing = match (key.interpolation, key.easing) {
            (
                Interpolation::Back | Interpolation::Bounce | Interpolation::Elastic,
                Easing::Auto,
            ) => Easing::Out,
            (_, Easing::Auto) => Easing::In,
            (_, easing) => easing,
        };
        Self::ALL.into_iter().find(|preset| {
            let (interpolation, preset_easing) = preset.interpolation();
            interpolation == key.interpolation
                && (!interpolation.uses_easing() || preset_easing == easing)
        })
    }

    /// Sample the preset's shape over 0..1 (for menu thumbnails).
    pub fn sample(self, t: f32) -> f32 {
        let (interpolation, easing) = self.interpolation();
        let mut curve = FCurve {
            path: String::new(),
            keys: vec![
                Keyframe {
                    interpolation,
                    easing,
                    ..Keyframe::new(0.0, 0.0)
                },
                Keyframe::new(1.0, 1.0),
            ],
            ..FCurve::default()
        };
        curve.recalc_handles();
        curve.evaluate(t)
    }
}

fn default_back() -> f32 {
    1.70158
}
fn default_amplitude() -> f32 {
    0.8
}
fn default_period() -> f32 {
    4.1
}
fn is_default_back(value: &f32) -> bool {
    *value == default_back()
}
fn is_default_amplitude(value: &f32) -> bool {
    *value == default_amplitude()
}
fn is_default_period(value: &f32) -> bool {
    *value == default_period()
}
fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl Keyframe {
    /// A Bezier key with automatic clamped handles, Blender's default.
    pub fn new(frame: f32, value: f32) -> Self {
        Self {
            frame,
            value,
            interpolation: Interpolation::Bezier,
            easing: Easing::Auto,
            left: Handle {
                kind: HandleType::AutoClamped,
                frame: frame - 1.0,
                value,
            },
            right: Handle {
                kind: HandleType::AutoClamped,
                frame: frame + 1.0,
                value,
            },
            back: default_back(),
            amplitude: default_amplitude(),
            period: default_period(),
        }
    }

    /// The key moved to `frame` and `value`, with its handles travelling
    /// along.
    fn moved_to(mut self, frame: f32, value: f32) -> Self {
        let (frames, values) = (frame - self.frame, value - self.value);
        for handle in [&mut self.left, &mut self.right] {
            handle.frame += frames;
            handle.value += values;
        }
        self.frame = frame;
        self.value = value;
        self
    }

    /// Set both handle types.
    pub fn set_handles(&mut self, kind: HandleType) {
        self.left.kind = kind;
        self.right.kind = kind;
    }
}

impl FCurve {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }

    /// The index of the key at `frame`, within [`FRAME_EPSILON`].
    pub fn key_at(&self, frame: f32) -> Option<usize> {
        self.keys
            .iter()
            .position(|key| (key.frame - frame).abs() < FRAME_EPSILON.max(0.01))
    }

    /// Insert a key, or replace the value of the key already at `frame`
    /// (keeping its interpolation and handle types). Handles are
    /// recomputed. Returns the key's index.
    pub fn insert(&mut self, frame: f32, value: f32, template: Option<Keyframe>) -> usize {
        if let Some(index) = self.key_at(frame) {
            let key = &mut self.keys[index];
            let shift = value - key.value;
            key.value = value;
            // Hand-placed handles travel with their key.
            key.left.value += shift;
            key.right.value += shift;
            if let Some(template) = template {
                key.interpolation = template.interpolation;
                key.easing = template.easing;
            }
        } else {
            let key = template.unwrap_or_else(|| Keyframe::new(frame, value));
            self.keys.push(key.moved_to(frame, value));
        }
        self.recalc_handles();
        self.key_at(frame).unwrap_or(0)
    }

    /// Put a copy of `key` at `frame`, as pasting does: its hand-placed
    /// handles keep their shape, and a key already there is replaced whole.
    /// Returns the key's index.
    pub fn paste(&mut self, frame: f32, key: Keyframe) -> usize {
        let key = key.moved_to(frame, key.value);
        match self.key_at(frame) {
            Some(index) => self.keys[index] = key,
            None => self.keys.push(key),
        }
        self.recalc_handles();
        self.key_at(frame).unwrap_or(0)
    }

    /// Delete the key at `frame`. Returns whether there was one.
    pub fn remove(&mut self, frame: f32) -> bool {
        let Some(index) = self.key_at(frame) else {
            return false;
        };
        self.keys.remove(index);
        self.recalc_handles();
        true
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.path.is_empty()
                && self.path.len() <= 256
                && !self.path.contains(char::is_control),
            "Invalid animation path `{}`",
            self.path
        );
        ensure!(
            self.keys.len() <= MAX_KEYS_PER_CURVE,
            "`{}` has more than {MAX_KEYS_PER_CURVE} keys",
            self.path
        );
        for key in &self.keys {
            ensure!(
                key.frame.is_finite()
                    && key.frame.abs() <= MAX_FRAME
                    && key.value.is_finite()
                    && key.left.frame.is_finite()
                    && key.left.value.is_finite()
                    && key.right.frame.is_finite()
                    && key.right.value.is_finite()
                    && key.back.is_finite()
                    && key.amplitude.is_finite()
                    && key.period.is_finite(),
                "`{}` has a key with a non-finite or out-of-range value",
                self.path
            );
        }
        ensure!(
            self.keys
                .windows(2)
                .all(|pair| pair[0].frame <= pair[1].frame),
            "Keys of `{}` are not sorted by frame",
            self.path
        );
        Ok(())
    }
}

impl Animation {
    /// No actions and default playback settings: nothing worth saving.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether any object has keys.
    pub fn has_keys(&self) -> bool {
        self.actions
            .iter()
            .any(|action| action.curves.iter().any(|curve| !curve.keys.is_empty()))
    }

    pub fn action(&self, object: u64) -> Option<&Action> {
        self.actions.iter().find(|action| action.object == object)
    }

    pub fn action_mut(&mut self, object: u64) -> Option<&mut Action> {
        self.actions
            .iter_mut()
            .find(|action| action.object == object)
    }

    /// The object's action, created empty when missing.
    pub fn action_entry(&mut self, object: u64) -> &mut Action {
        let index = match self.actions.iter().position(|a| a.object == object) {
            Some(index) => index,
            None => {
                self.actions.push(Action {
                    object,
                    curves: Vec::new(),
                });
                self.actions.len() - 1
            }
        };
        &mut self.actions[index]
    }

    pub fn curve(&self, object: u64, path: &str) -> Option<&FCurve> {
        self.action(object)?.curve(path)
    }

    /// Whether `path`, or a channel under it, is animated on `object`.
    pub fn is_animated(&self, object: u64, path: &str) -> bool {
        self.action(object).is_some_and(|action| {
            action
                .curves
                .iter()
                .any(|curve| !curve.keys.is_empty() && path_covers(path, &curve.path))
        })
    }

    /// Drop the action of a removed object.
    pub fn forget_object(&mut self, object: u64) {
        self.actions.retain(|action| action.object != object);
    }

    /// Give `to` a copy of `from`'s action (duplicating an object).
    pub fn copy_object(&mut self, from: u64, to: u64) {
        if let Some(action) = self.action(from).cloned() {
            self.forget_object(to);
            self.actions.push(Action {
                object: to,
                ..action
            });
        }
    }

    /// Remove empty curves and actions.
    pub fn prune(&mut self) {
        for action in &mut self.actions {
            action.curves.retain(|curve| !curve.keys.is_empty());
        }
        self.actions.retain(|action| !action.curves.is_empty());
    }

    /// Sort keys and recompute automatic handles everywhere, for example
    /// after loading hand-written JSON that leaves handles out.
    pub fn refresh(&mut self) {
        for action in &mut self.actions {
            for curve in &mut action.curves {
                curve.recalc_handles();
            }
        }
    }

    /// Every keyed frame of `object` (or of all objects), sorted and unique.
    pub fn key_frames(&self, object: Option<u64>) -> Vec<f32> {
        let mut frames: Vec<f32> = self
            .actions
            .iter()
            .filter(|action| object.is_none_or(|id| action.object == id))
            .flat_map(|action| action.curves.iter())
            .flat_map(|curve| curve.keys.iter().map(|key| key.frame))
            .collect();
        frames.sort_by(f32::total_cmp);
        frames.dedup_by(|a, b| (*a - *b).abs() < FRAME_EPSILON);
        frames
    }

    /// The first and last keyed frames, if any.
    pub fn key_range(&self) -> Option<(f32, f32)> {
        let frames = self.key_frames(None);
        Some((*frames.first()?, *frames.last()?))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.fps.is_finite() && (1.0..=1000.0).contains(&self.fps),
            "Frame rate must be 1 to 1000 fps"
        );
        ensure!(
            self.frame_start <= self.frame_end
                && (self.frame_start as f32).abs() <= MAX_FRAME
                && (self.frame_end as f32).abs() <= MAX_FRAME,
            "The frame range must run forwards within +/-{MAX_FRAME}"
        );
        ensure!(
            self.frame.is_finite() && self.frame.abs() <= MAX_FRAME,
            "The current frame is out of range"
        );
        ensure!(
            self.actions.len() <= 10_000,
            "Scene exceeds 10,000 animated objects"
        );
        let mut objects = std::collections::BTreeSet::new();
        for action in &self.actions {
            ensure!(
                objects.insert(action.object),
                "Object {} has two actions",
                action.object
            );
            ensure!(
                action.curves.len() <= MAX_CURVES_PER_ACTION,
                "Object {} has more than {MAX_CURVES_PER_ACTION} animated values",
                action.object
            );
            let mut paths = std::collections::BTreeSet::new();
            for curve in &action.curves {
                curve.validate()?;
                ensure!(
                    paths.insert(curve.path.as_str()),
                    "Object {} animates `{}` twice",
                    action.object,
                    curve.path
                );
            }
        }
        Ok(())
    }
}

impl Action {
    pub fn curve(&self, path: &str) -> Option<&FCurve> {
        self.curves.iter().find(|curve| curve.path == path)
    }

    pub fn curve_mut(&mut self, path: &str) -> Option<&mut FCurve> {
        self.curves.iter_mut().find(|curve| curve.path == path)
    }

    /// The curve for `path`, created empty when missing. New curves are
    /// kept in a stable channel order (transform first, then by path).
    pub fn curve_entry(&mut self, path: &str) -> &mut FCurve {
        let index = match self.curves.iter().position(|c| c.path == path) {
            Some(index) => index,
            None => {
                let at = self
                    .curves
                    .iter()
                    .position(|curve| channel_order(&curve.path) > channel_order(path))
                    .unwrap_or(self.curves.len());
                self.curves.insert(at, FCurve::new(path));
                at
            }
        };
        &mut self.curves[index]
    }
}

/// Sort key that lists transform channels in Blender's order
/// (location, rotation, scale; x, y, z), then the rest by path.
pub fn channel_order(path: &str) -> (u8, u8, String) {
    let group = match path.strip_prefix("transform.") {
        Some(rest) if rest.starts_with("translation.") => 0,
        Some(rest) if rest.starts_with("rotation.") => 1,
        Some(rest) if rest.starts_with("scale.") => 2,
        None if path == "visible" => 3,
        _ => 4,
    };
    let component = match path.rsplit('.').next() {
        Some("x" | "r") => 0,
        Some("y" | "g") => 1,
        Some("z" | "b") => 2,
        Some("w" | "a") => 3,
        _ => 0,
    };
    let stem = if group < 3 {
        String::new()
    } else {
        path.rsplit_once('.')
            .filter(|(_, last)| component_index(last).is_some())
            .map_or(path, |(stem, _)| stem)
            .to_owned()
    };
    (group, component, stem)
}

/// Whether the user path `query` names `channel` or a group containing it:
/// `transform.translation` covers `transform.translation.x`.
pub fn path_covers(query: &str, channel: &str) -> bool {
    channel == query
        || channel
            .strip_prefix(query)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// Whether the user key `key` (a path, a group, or a shorthand such as
/// `location`, `transform.rotation_deg` or `material.roughness`) names
/// `channel`. Unlike [`resolve_channels`] this needs no scene, so it also
/// matches curves whose object no longer has the field.
pub fn key_covers(key: &str, channel: &str) -> bool {
    let key = key.trim();
    if let Some((_, paths)) = SHORTHANDS.iter().find(|(name, _)| *name == key) {
        return paths.iter().any(|path| path_covers(path, channel));
    }
    if path_covers(key, channel) {
        return true;
    }
    let mut segments: Vec<&str> = key.split('.').collect();
    let replacement: Option<&str> = match segments.as_slice() {
        ["transform", "rotation_deg", ..] => Some("rotation"),
        ["material", field, ..] => MATERIAL_ALIASES.iter().find_map(|&(a, b)| {
            if *field == a {
                Some(b)
            } else if *field == b {
                Some(a)
            } else {
                None
            }
        }),
        _ => None,
    };
    let Some(replacement) = replacement else {
        return false;
    };
    segments[1] = replacement;
    path_covers(&segments.join("."), channel)
}

// ---------------------------------------------------------------- paths

/// The sections an animation path may start with.
pub const SECTIONS: [&str; 6] = [
    "transform",
    "visible",
    "material",
    "light",
    "camera",
    "empty",
];

/// Friendlier names accepted wherever paths are: `location`, `rotation`,
/// `scale` and `transform` (all nine transform channels).
const SHORTHANDS: [(&str, &[&str]); 6] = [
    ("location", &["transform.translation"]),
    ("translation", &["transform.translation"]),
    ("rotation", &["transform.rotation"]),
    ("scale", &["transform.scale"]),
    (
        "transform",
        &[
            "transform.translation",
            "transform.rotation",
            "transform.scale",
        ],
    ),
    ("visibility", &["visible"]),
];

/// OpenPBR names and the classic names for the same parameters (as `set`).
const MATERIAL_ALIASES: [(&str, &str); 4] = [
    ("metallic", "base_metalness"),
    ("roughness", "specular_roughness"),
    ("ior", "specular_ior"),
    ("emission", "emission_color"),
];

fn component_index(segment: &str) -> Option<usize> {
    match segment {
        "x" | "r" | "0" => Some(0),
        "y" | "g" | "1" => Some(1),
        "z" | "b" | "2" => Some(2),
        "w" | "a" | "3" => Some(3),
        _ => None,
    }
}

/// The canonical name of component `index` of the vector `field`.
fn component_name(field: &str, index: usize) -> &'static str {
    let color = field.contains("color");
    match (color, index) {
        (true, 0) => "r",
        (true, 1) => "g",
        (true, 2) => "b",
        (true, _) => "a",
        (false, 0) => "x",
        (false, 1) => "y",
        (false, 2) => "z",
        (false, _) => "w",
    }
}

/// The JSON of an object's section, for path resolution and keying.
fn section_json(scene: &Scene, object: u64, section: &str) -> Result<Value> {
    let item = scene.object(object).context("Object does not exist")?;
    let kind = item.kind().to_owned();
    let mismatch = || {
        anyhow!(
            "`{section}` does not apply to `{}` (a {kind})",
            item.name.as_str()
        )
    };
    Ok(match section {
        "transform" => serde_json::to_value(item.transform)?,
        "material" => {
            let mut material = scene.object_material(object).ok_or_else(mismatch)?.clone();
            material.textures = Default::default();
            serde_json::to_value(&material)?
        }
        "light" => match &item.data {
            ObjectData::Light { light } => serde_json::to_value(light)?,
            _ => return Err(mismatch()),
        },
        "camera" => match &item.data {
            ObjectData::Camera { camera } => serde_json::to_value(camera)?,
            _ => return Err(mismatch()),
        },
        "empty" => match &item.data {
            ObjectData::Empty { display_size } => {
                serde_json::json!({ "display_size": display_size })
            }
            _ => return Err(mismatch()),
        },
        _ => bail!("Unknown section `{section}`"),
    })
}

fn lookup<'a>(json: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = json;
    for segment in path {
        current = match current {
            Value::Object(map) => map.get(*segment)?,
            Value::Array(items) => items.get(component_index(segment)?)?,
            _ => return None,
        };
    }
    Some(current)
}

/// Expand a user key into the scalar channel paths it names, in canonical
/// form. `transform.translation` gives `.x`, `.y` and `.z`;
/// `material.roughness` gives `material.specular_roughness`;
/// `transform.rotation_deg.z` gives `transform.rotation.z`.
pub fn resolve_channels(scene: &Scene, object: u64, key: &str) -> Result<Vec<String>> {
    let key = key.trim();
    let expanded: Vec<String> = SHORTHANDS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, paths)| paths.iter().map(|path| (*path).to_owned()).collect())
        .unwrap_or_else(|| vec![key.to_owned()]);
    let mut channels = Vec::new();
    for key in expanded {
        let segments: Vec<&str> = key.split('.').collect();
        ensure!(
            segments.iter().all(|segment| !segment.is_empty()),
            "Invalid key `{key}`"
        );
        let head = segments[0];
        if head == "visible" {
            ensure!(segments.len() == 1, "`visible` has no fields");
            channels.push("visible".to_owned());
            continue;
        }
        ensure!(
            SECTIONS.contains(&head),
            "`{key}` cannot be animated · keys start with one of: {}, or use location, rotation, scale",
            SECTIONS.join(", ")
        );
        let json = section_json(scene, object, head)?;
        let mut rest: Vec<String> = segments[1..].iter().map(|s| (*s).to_owned()).collect();
        ensure!(
            !rest.is_empty(),
            "Name a field of `{head}`, e.g. {head}.{}",
            json.as_object()
                .and_then(|map| map.keys().next().cloned())
                .unwrap_or_default()
        );
        if head == "transform" && rest[0] == "rotation_deg" {
            rest[0] = "rotation".into();
        }
        if head == "material" && json.get(&rest[0]).is_none() {
            for (a, b) in MATERIAL_ALIASES {
                if rest[0] == a && json.get(b).is_some() {
                    rest[0] = b.into();
                } else if rest[0] == b && json.get(a).is_some() {
                    rest[0] = a.into();
                }
            }
        }
        let refs: Vec<&str> = rest.iter().map(String::as_str).collect();
        let leaf = lookup(&json, &refs).ok_or_else(|| {
            let known: Vec<String> = json
                .as_object()
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default();
            anyhow!(
                "`{key}` is not a field of {head} · known fields: {}",
                known.join(", ")
            )
        })?;
        // Canonical component names: `.0` and `.x` on a color become `.r`.
        if refs.len() >= 2
            && let Some(index) = component_index(refs[refs.len() - 1])
            && lookup(&json, &refs[..refs.len() - 1]).is_some_and(Value::is_array)
        {
            let field = rest[rest.len() - 2].clone();
            let last = rest.len() - 1;
            rest[last] = component_name(&field, index).into();
        }
        let stem = format!("{head}.{}", rest.join("."));
        match leaf {
            Value::Number(_) | Value::Bool(_) => channels.push(stem),
            Value::Array(items)
                if (2..=4).contains(&items.len()) && items.iter().all(Value::is_number) =>
            {
                let field = rest.last().cloned().unwrap_or_default();
                for index in 0..items.len() {
                    channels.push(format!("{stem}.{}", component_name(&field, index)));
                }
            }
            _ => bail!("`{key}` cannot be animated · key a number, a vector or a color"),
        }
    }
    let mut unique = Vec::with_capacity(channels.len());
    for channel in channels {
        if !unique.contains(&channel) {
            unique.push(channel);
        }
    }
    Ok(unique)
}

/// Every channel of a section of `object` with its current value, for telling
/// which ones an edit of many values changed. Empty for an object without
/// that section.
pub fn section_values(scene: &Scene, object: u64, section: &str) -> Vec<(String, f32)> {
    let scalar = |value: &Value| match value {
        Value::Bool(on) => Some(f32::from(u8::from(*on))),
        _ => value.as_f64().map(|number| number as f32),
    };
    let Ok(Value::Object(fields)) = section_json(scene, object, section) else {
        return Vec::new();
    };
    let mut values = Vec::new();
    for (field, value) in &fields {
        if let Some(value) = scalar(value) {
            values.push((format!("{section}.{field}"), value));
        } else if let Value::Array(items) = value
            && (2..=4).contains(&items.len())
        {
            values.extend(items.iter().enumerate().filter_map(|(index, item)| {
                let component = component_name(field, index);
                Some((format!("{section}.{field}.{component}"), scalar(item)?))
            }));
        }
    }
    values
}

/// The current value of one channel (`true` is 1).
pub fn channel_value(scene: &Scene, object: u64, path: &str) -> Result<f32> {
    let item = scene.object(object).context("Object does not exist")?;
    if let Some(slot) = fast_slot(path) {
        let t = &item.transform;
        return Ok(match slot {
            Fast::Translation(i) => t.translation[i],
            Fast::Rotation(i) => t.rotation[i],
            Fast::Scale(i) => t.scale[i],
            Fast::Visible => f32::from(u8::from(item.visible)),
        });
    }
    let (section, rest) = path
        .split_once('.')
        .with_context(|| format!("`{path}` is not an animatable value"))?;
    let json = section_json(scene, object, section)?;
    let segments: Vec<&str> = rest.split('.').collect();
    match lookup(&json, &segments) {
        Some(Value::Number(n)) => Ok(n.as_f64().unwrap_or(0.0) as f32),
        Some(Value::Bool(b)) => Ok(f32::from(u8::from(*b))),
        _ => bail!("`{path}` is not a number"),
    }
}

/// Whether `path` holds an on/off value, which keys as constant steps.
pub fn is_toggle(scene: &Scene, object: u64, path: &str) -> bool {
    if path == "visible" {
        return true;
    }
    let Some((section, rest)) = path.split_once('.') else {
        return false;
    };
    section_json(scene, object, section).is_ok_and(|json| {
        let segments: Vec<&str> = rest.split('.').collect();
        lookup(&json, &segments).is_some_and(Value::is_boolean)
    })
}

// ---------------------------------------------------------------- keying

/// How new keys are made.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeyOptions {
    pub interpolation: Option<Interpolation>,
    pub easing: Option<Easing>,
    pub handles: Option<HandleType>,
}

impl KeyOptions {
    fn template(&self, toggle: bool) -> Option<Keyframe> {
        if self.interpolation.is_none()
            && self.easing.is_none()
            && self.handles.is_none()
            && !toggle
        {
            return None;
        }
        let mut key = Keyframe::new(0.0, 0.0);
        if toggle {
            key.interpolation = Interpolation::Constant;
        }
        if let Some(interpolation) = self.interpolation {
            key.interpolation = interpolation;
        }
        if let Some(easing) = self.easing {
            key.easing = easing;
        }
        if let Some(handles) = self.handles {
            key.set_handles(handles);
        }
        Some(key)
    }
}

/// Key one channel of `object` at `frame` with `value`.
pub fn insert_key(
    scene: &mut Scene,
    object: u64,
    path: &str,
    frame: f32,
    value: f32,
    options: KeyOptions,
) -> Result<()> {
    ensure!(
        frame.is_finite() && frame.abs() <= MAX_FRAME,
        "Frame {frame} is out of range"
    );
    ensure!(value.is_finite(), "Cannot key a non-finite value");
    let toggle = is_toggle(scene, object, path);
    let template = options.template(toggle);
    let action = scene.animation.action_entry(object);
    ensure!(
        action.curves.len() < MAX_CURVES_PER_ACTION || action.curve(path).is_some(),
        "The object already animates {MAX_CURVES_PER_ACTION} values"
    );
    let curve = action.curve_entry(path);
    ensure!(
        curve.keys.len() < MAX_KEYS_PER_CURVE || curve.key_at(frame).is_some(),
        "`{path}` already has {MAX_KEYS_PER_CURVE} keys"
    );
    let replacing = curve.key_at(frame).is_some();
    curve.insert(
        frame,
        value,
        if replacing && options == KeyOptions::default() {
            None
        } else {
            template
        },
    );
    Ok(())
}

/// Key the current values of `keys` (user keys, expanded with
/// [`resolve_channels`]) on `object` at `frame`. Returns the keyed channels.
pub fn key_values(
    scene: &mut Scene,
    object: u64,
    keys: &[String],
    frame: f32,
    options: KeyOptions,
) -> Result<Vec<String>> {
    let mut channels = Vec::new();
    for key in keys {
        for channel in resolve_channels(scene, object, key)? {
            if !channels.contains(&channel) {
                channels.push(channel);
            }
        }
    }
    ensure!(!channels.is_empty(), "Nothing to key");
    for channel in &channels {
        let value = channel_value(scene, object, channel)?;
        insert_key(scene, object, channel, frame, value, options)?;
    }
    Ok(channels)
}

/// Delete keys of `object` at `frame` on the channels `keys` name (every
/// channel when empty). With no frame, clears those channels entirely.
/// Returns how many keys were removed.
pub fn delete_keys(scene: &mut Scene, object: u64, keys: &[String], frame: Option<f32>) -> usize {
    let Some(action) = scene.animation.action_mut(object) else {
        return 0;
    };
    let mut removed = 0;
    for curve in &mut action.curves {
        if !keys.is_empty() && !keys.iter().any(|key| key_covers(key, &curve.path)) {
            continue;
        }
        match frame {
            Some(frame) => removed += usize::from(curve.remove(frame)),
            None => {
                removed += curve.keys.len();
                curve.keys.clear();
            }
        }
    }
    scene.animation.prune();
    removed
}

/// Change interpolation, easing and/or handle types of the keys of
/// `object` on the channels `keys` name (all when empty), at `frames` (all
/// keys when empty). Returns how many keys changed.
pub fn set_interpolation(
    scene: &mut Scene,
    object: u64,
    keys: &[String],
    frames: &[f32],
    options: KeyOptions,
) -> usize {
    let Some(action) = scene.animation.action_mut(object) else {
        return 0;
    };
    let mut changed = 0;
    for curve in &mut action.curves {
        if !keys.is_empty() && !keys.iter().any(|key| key_covers(key, &curve.path)) {
            continue;
        }
        for key in &mut curve.keys {
            if !frames.is_empty()
                && !frames
                    .iter()
                    .any(|frame| (frame - key.frame).abs() < FRAME_EPSILON.max(0.01))
            {
                continue;
            }
            if let Some(interpolation) = options.interpolation {
                key.interpolation = interpolation;
            }
            if let Some(easing) = options.easing {
                key.easing = easing;
            }
            if let Some(handles) = options.handles {
                key.set_handles(handles);
            }
            changed += 1;
        }
        curve.recalc_handles();
    }
    changed
}

// ---------------------------------------------------------------- evaluation

/// What one evaluation did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Evaluation {
    /// Curves evaluated.
    pub channels: usize,
    /// Channels that do not show what is keyed: a key outside what its field
    /// accepts, such as a light color above 1, shows the nearest valid value,
    /// and a value that cannot be written at all keeps the previous one.
    pub warnings: Vec<String>,
}

/// The values a `section` field accepts, where its validator limits them.
/// `tests.rs` holds this table to those validators. Easings such as back and
/// elastic overshoot their keys, so a channel can leave its range between two
/// valid keys.
fn field_range(section: &str, field: &str) -> Option<(f32, f32)> {
    use std::f32::consts::{PI, TAU};
    Some(match (section, field) {
        (
            "material",
            "base_weight"
            | "base_color"
            | "base_metalness"
            | "base_diffuse_roughness"
            | "specular_weight"
            | "specular_color"
            | "specular_roughness"
            | "specular_roughness_anisotropy"
            | "transmission_weight"
            | "transmission_color"
            | "transmission_scatter"
            | "transmission_dispersion_scale"
            | "subsurface_weight"
            | "subsurface_color"
            | "subsurface_radius_scale"
            | "coat_weight"
            | "coat_color"
            | "coat_roughness"
            | "coat_roughness_anisotropy"
            | "coat_darkening"
            | "fuzz_weight"
            | "fuzz_color"
            | "fuzz_roughness"
            | "thin_film_weight"
            | "emission_color"
            | "geometry_opacity",
        ) => (0.0, 1.0),
        ("material", "transmission_scatter_anisotropy" | "subsurface_scatter_anisotropy") => {
            (-1.0, 1.0)
        }
        ("material", "specular_ior" | "coat_ior") => (1.01, 3.0),
        ("material", "thin_film_ior") => (1.0, 3.0),
        ("material", "transmission_depth" | "subsurface_radius") => (0.0, 1.0e6),
        ("material", "transmission_dispersion_abbe_number") => (1.0, 1000.0),
        ("material", "thin_film_thickness") => (0.0, 5.0),
        ("material", "emission_luminance") => (0.0, crate::MAX_EMISSION_LUMINANCE),
        ("material", "geometry_tangent_rotation") => (-TAU, TAU),
        ("material", "normal_strength") => (0.0, 4.0),
        ("material", "texture_scale" | "texture_offset") => (-1000.0, 1000.0),
        ("light", "color" | "spot_blend") => (0.0, 1.0),
        ("light", "energy") => (0.0, 1.0e9),
        ("light", "radius" | "width" | "height") => (0.0, 1.0e6),
        ("light", "spot_angle") => (0.001, PI),
        ("light", "sun_angle") => (0.0, PI),
        ("light", "temperature") => (100.0, 1.0e5),
        ("camera", "focal_length_mm") => (1.0, 10_000.0),
        ("camera", "sensor_width_mm") => (1.0, 1_000.0),
        ("camera", "orthographic_scale") => (0.0001, 1.0e8),
        _ => return None,
    })
}

/// `value` limited to what the field at `path` accepts.
fn limit_channel(section: &str, path: &str, value: f32) -> f32 {
    let field = path.split('.').next().unwrap_or(path);
    let Some((low, high)) = field_range(section, field) else {
        return value;
    };
    let value = value.clamp(low, high);
    if (section, field) == ("material", "texture_scale") {
        // Either sign is valid, but the scale may not reach zero.
        return value.abs().max(0.001).copysign(value);
    }
    value
}

enum Fast {
    Translation(usize),
    Rotation(usize),
    Scale(usize),
    Visible,
}

fn fast_slot(path: &str) -> Option<Fast> {
    Some(match path {
        "transform.translation.x" => Fast::Translation(0),
        "transform.translation.y" => Fast::Translation(1),
        "transform.translation.z" => Fast::Translation(2),
        "transform.rotation.x" => Fast::Rotation(0),
        "transform.rotation.y" => Fast::Rotation(1),
        "transform.rotation.z" => Fast::Rotation(2),
        "transform.scale.x" => Fast::Scale(0),
        "transform.scale.y" => Fast::Scale(1),
        "transform.scale.z" => Fast::Scale(2),
        "visible" => Fast::Visible,
        _ => return None,
    })
}

fn object_index(objects: &[crate::Object], id: u64) -> Option<usize> {
    objects
        .binary_search_by_key(&id, |object| object.id)
        .ok()
        .or_else(|| objects.iter().position(|object| object.id == id))
}

/// Move the playhead to `frame` and write every animated value there.
pub fn set_frame(scene: &mut Scene, frame: f32) -> Evaluation {
    if frame.is_finite() {
        scene.animation.frame = frame.clamp(-MAX_FRAME, MAX_FRAME);
    }
    apply(scene)
}

/// A copy of `scene` evaluated at `frame`.
pub fn evaluate(scene: &Scene, frame: f32) -> Scene {
    let mut evaluated = scene.clone();
    set_frame(&mut evaluated, frame);
    evaluated
}

/// Write every animated value at the scene's current frame. Transform and
/// visibility channels are written directly; material, light, camera and
/// empty channels go through serde, one round trip per animated block.
pub fn apply(scene: &mut Scene) -> Evaluation {
    apply_where(scene, |_, _| true)
}

/// [`apply`] for the curves that differ from `before`, for use after keys
/// changed. An edit nobody keyed yet lives only in the scene, so evaluating
/// the other curves as well would throw it away.
pub fn apply_changed(scene: &mut Scene, before: &Animation) -> Evaluation {
    let before: std::collections::HashMap<u64, &Action> = before
        .actions
        .iter()
        .map(|action| (action.object, action))
        .collect();
    apply_where(scene, |object, curve| {
        before
            .get(&object)
            .and_then(|action| action.curve(&curve.path))
            != Some(curve)
    })
}

/// [`apply`] for the curves of the objects that `include` accepts.
pub(crate) fn apply_where(scene: &mut Scene, include: impl Fn(u64, &FCurve) -> bool) -> Evaluation {
    let mut report = Evaluation::default();
    if scene.animation.actions.is_empty() {
        return report;
    }
    let frame = scene.animation.frame;
    let Scene {
        animation,
        objects,
        materials,
        ..
    } = scene;
    // Generic writes, gathered per object and section.
    let mut pending: Vec<(usize, &str, &str, f32)> = Vec::new();
    for action in &animation.actions {
        let Some(index) = object_index(objects, action.object) else {
            continue;
        };
        let object = &mut objects[index];
        for curve in &action.curves {
            if curve.muted || curve.keys.is_empty() || !include(action.object, curve) {
                continue;
            }
            let value = curve.evaluate(frame);
            report.channels += 1;
            if !value.is_finite() {
                continue;
            }
            match fast_slot(&curve.path) {
                Some(Fast::Translation(i)) => {
                    object.transform.translation[i] = value.clamp(-1.0e8, 1.0e8);
                }
                Some(Fast::Rotation(i)) => object.transform.rotation[i] = value,
                Some(Fast::Scale(i)) => {
                    // Keep scale inside what the scene validator accepts.
                    let magnitude = value.abs().clamp(1.0e-5, 1.0e6);
                    object.transform.scale[i] = magnitude.copysign(value);
                }
                Some(Fast::Visible) => object.visible = value >= 0.5,
                None => {
                    if let Some((section, rest)) = curve.path.split_once('.') {
                        let limited = limit_channel(section, rest, value);
                        // Overshoot between valid keys is part of the easing.
                        // A key that can never show its value is worth telling.
                        if limited != value
                            && curve
                                .keys
                                .iter()
                                .any(|key| limit_channel(section, rest, key.value) != key.value)
                        {
                            report.warnings.push(format!(
                                "{}: {} is keyed outside its range and shows {limited} at frame {frame}",
                                object.name, curve.path
                            ));
                        }
                        pending.push((index, section, rest, limited));
                    }
                }
            }
        }
    }
    pending.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for group in pending.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
        let (index, section) = (group[0].0, group[0].1);
        let writes: Vec<(&str, f32)> = group.iter().map(|w| (w.2, w.3)).collect();
        let object = &mut objects[index];
        let name = object.name.clone();
        let result = match section {
            "material" => {
                let Some(material_id) = object.data.material_ids().first().copied() else {
                    continue;
                };
                let Some(data) = materials.iter_mut().find(|m| m.id == material_id) else {
                    continue;
                };
                write_material(&mut data.material, &writes)
            }
            "light" => match &mut object.data {
                ObjectData::Light { light } => patch(light, &writes, crate::scene::validate_light),
                _ => continue,
            },
            "camera" => match &mut object.data {
                ObjectData::Camera { camera } => {
                    patch(camera, &writes, crate::scene::validate_camera_data)
                }
                _ => continue,
            },
            "empty" => match &mut object.data {
                ObjectData::Empty { display_size } => {
                    for (field, value) in &writes {
                        if *field == "display_size" {
                            *display_size = value.clamp(0.0001, 1.0e6);
                        }
                    }
                    Ok(())
                }
                _ => continue,
            },
            _ => Err(anyhow!("`{section}` cannot be animated")),
        };
        if let Err(error) = result {
            report.warnings.push(format!(
                "{name}: {section} not fully updated at frame {frame}: {error:#}"
            ));
        }
    }
    scene.prune_modifier_caches();
    report
}

/// Write numbers into a material through serde. Image textures are moved
/// aside so they are not encoded and decoded every frame.
fn write_material(material: &mut Material, writes: &[(&str, f32)]) -> Result<()> {
    let textures = std::mem::take(&mut material.textures);
    let result = patch(material, writes, Material::validate);
    material.textures = textures;
    result
}

/// Write numbers at dotted paths into `value`. When they are not valid
/// together, each is tried alone, so one bad channel does not freeze the
/// others. The error names the channels left out.
fn patch<T: Serialize + DeserializeOwned>(
    value: &mut T,
    writes: &[(&str, f32)],
    check: impl Fn(&T) -> Result<()>,
) -> Result<()> {
    let Err(error) = patch_all(value, writes, &check) else {
        return Ok(());
    };
    if writes.len() < 2 {
        return Err(error);
    }
    let rejected: Vec<String> = writes
        .iter()
        .filter_map(|write| {
            let error = patch_all(value, std::slice::from_ref(write), &check).err()?;
            Some(format!("{}: {error:#}", write.0))
        })
        .collect();
    ensure!(rejected.is_empty(), "{}", rejected.join("; "));
    Ok(())
}

/// Write numbers at dotted paths into `value` through its JSON form, keeping
/// it unchanged if the result does not deserialize or `check` rejects it.
fn patch_all<T: Serialize + DeserializeOwned>(
    value: &mut T,
    writes: &[(&str, f32)],
    check: &impl Fn(&T) -> Result<()>,
) -> Result<()> {
    let mut json = serde_json::to_value(&*value)?;
    for (path, number) in writes {
        let mut current = &mut json;
        for segment in path.split('.') {
            current = match current {
                Value::Object(map) => map
                    .get_mut(segment)
                    .with_context(|| format!("`{path}` is not a field"))?,
                Value::Array(items) => component_index(segment)
                    .and_then(|index| items.get_mut(index))
                    .with_context(|| format!("`{path}` is not a field"))?,
                _ => bail!("`{path}` is not a field"),
            };
        }
        *current = match current {
            Value::Bool(_) => Value::Bool(*number >= 0.5),
            Value::Number(old) if old.is_u64() => Value::from(number.round().max(0.0) as u64),
            Value::Number(old) if old.is_i64() => Value::from(number.round() as i64),
            _ => serde_json::Number::from_f64(f64::from(*number))
                .map(Value::Number)
                .context("Not a finite number")?,
        };
    }
    let next: T = serde_json::from_value(json).map_err(|error| anyhow!("{error}"))?;
    check(&next)?;
    *value = next;
    Ok(())
}

// ---------------------------------------------------------------- summaries

/// A compact description of one object's animation, for `info` and tools.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ActionSummary {
    pub object: u64,
    pub name: String,
    pub channels: Vec<ChannelSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChannelSummary {
    pub path: String,
    pub keys: usize,
    pub first: f32,
    pub last: f32,
    /// The value at the current frame.
    pub value: f32,
}

/// Summaries of every action whose object exists, in scene order.
pub fn summaries(scene: &Scene) -> Vec<ActionSummary> {
    let frame = scene.animation.frame;
    scene
        .objects
        .iter()
        .filter_map(|object| {
            let action = scene.animation.action(object.id)?;
            let channels: Vec<ChannelSummary> = action
                .curves
                .iter()
                .filter(|curve| !curve.keys.is_empty())
                .map(|curve| ChannelSummary {
                    path: curve.path.clone(),
                    keys: curve.keys.len(),
                    first: curve.keys[0].frame,
                    last: curve.keys[curve.keys.len() - 1].frame,
                    value: curve.evaluate(frame),
                })
                .collect();
            (!channels.is_empty()).then(|| ActionSummary {
                object: object.id,
                name: object.name.clone(),
                channels,
            })
        })
        .collect()
}

/// A benchmark scene: `count` cubes, each with location, rotation and scale
/// keyed at frames 1, 24 and 48 (nine Bezier curves per cube).
#[doc(hidden)]
pub fn bench_scene(count: usize) -> Scene {
    bench_scene_with(count, false)
}

/// [`bench_scene`], optionally also animating each cube's own material
/// (base color red and green, coat weight).
#[doc(hidden)]
pub fn bench_scene_with(count: usize, materials: bool) -> Scene {
    let mut scene = Scene::empty();
    let options = KeyOptions::default();
    for i in 0..count {
        let id = scene.add(crate::Primitive::Cube);
        let phase = i as f32 * 0.37;
        for (k, frame) in [1.0_f32, 24.0, 48.0].into_iter().enumerate() {
            let s = (phase + k as f32).sin();
            let values = [
                ("transform.translation.x", i as f32 * 0.1 + s),
                ("transform.translation.y", s * 0.5),
                ("transform.translation.z", -s),
                ("transform.rotation.x", s * 0.3),
                ("transform.rotation.y", k as f32 * 1.5),
                ("transform.rotation.z", phase),
                ("transform.scale.x", 1.0 + s * 0.2),
                ("transform.scale.y", 1.0),
                ("transform.scale.z", 1.0 - s * 0.1),
            ];
            for (path, value) in values {
                insert_key(&mut scene, id, path, frame, value, options).unwrap();
            }
            if materials {
                let c = 0.5 + 0.4 * s;
                for (path, value) in [
                    ("material.base_color.r", c),
                    ("material.base_color.g", 1.0 - c),
                    ("material.coat_weight", k as f32 * 0.5),
                ] {
                    insert_key(&mut scene, id, path, frame, value, options).unwrap();
                }
            }
        }
    }
    scene
}
