//! Scene-level render choices that travel with a `.mallow` file: the view
//! transform, quality presets and where the world's light comes from.
//!
//! The values themselves live on [`crate::RenderPreferences`] and
//! [`crate::World`]; this module holds their vocabularies and the rules that
//! relate them (which preset a set of values matches, for example).
use crate::RenderPreferences;
use serde::{Deserialize, Serialize};

/// How scene-linear radiance becomes display pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewTransform {
    /// The sRGB transfer function with a hard clip above 1, as Blender's
    /// "Standard".
    Standard,
    /// Blender's AgX "Base": a log encoding and sigmoid that desaturate
    /// highlights smoothly instead of clipping them to the primaries.
    #[default]
    Agx,
    /// The fitted ACES-style filmic curve Meshmallow used before AgX.
    Aces,
}

impl ViewTransform {
    pub const ALL: [Self; 3] = [Self::Agx, Self::Aces, Self::Standard];

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Agx => "AgX",
            Self::Aces => "ACES",
        }
    }

    /// One line for menus and tooltips.
    pub fn note(self) -> &'static str {
        match self {
            Self::Standard => "Plain sRGB. Bright light clips, for graphics and UI work",
            Self::Agx => "Blender's default. Bright colors fade softly to white",
            Self::Aces => "Punchy filmic contrast, as earlier Meshmallow versions",
        }
    }

    /// Projects written before view transforms existed keep the look they
    /// were made with.
    pub(crate) fn legacy() -> Self {
        Self::Aces
    }
}

/// Named sampling budgets for Rendered and image renders. A scene stores the
/// values, not the name: the preset shown is whichever one the values match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RenderQuality {
    Draft,
    Preview,
    Final,
    Custom,
}

impl RenderQuality {
    pub const PRESETS: [Self; 3] = [Self::Draft, Self::Preview, Self::Final];

    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "Draft",
            Self::Preview => "Preview",
            Self::Final => "Final",
            Self::Custom => "Custom",
        }
    }

    /// Samples, noise threshold (0 is off) and total bounces of a preset.
    pub fn values(self) -> Option<(u32, f32, u32)> {
        match self {
            Self::Draft => Some((32, 0.0, 4)),
            Self::Preview => Some((128, 0.03, 8)),
            Self::Final => Some((1024, 0.01, 12)),
            Self::Custom => None,
        }
    }

    /// Set `render` to this preset's values. Custom changes nothing.
    pub fn apply(self, render: &mut RenderPreferences) {
        if let Some((samples, threshold, bounces)) = self.values() {
            render.max_samples = samples;
            render.noise_threshold = threshold;
            render.max_bounces = bounces;
        }
    }

    /// The preset `render` matches, or Custom.
    pub fn of(render: &RenderPreferences) -> Self {
        Self::PRESETS
            .into_iter()
            .find(|preset| {
                preset
                    .values()
                    .is_some_and(|(samples, threshold, bounces)| {
                        render.max_samples == samples
                            && (render.noise_threshold - threshold).abs() < 1e-6
                            && render.max_bounces == bounces
                    })
            })
            .unwrap_or(Self::Custom)
    }
}

/// Where the world's light comes from in Rendered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldSource {
    /// The constant world color times its strength.
    #[default]
    Color,
    /// A built-in studio environment.
    Studio,
    Courtyard,
    Sunset,
    /// A Radiance `.hdr` panorama from `World::hdri`.
    Hdri,
}

impl WorldSource {
    pub const ALL: [Self; 5] = [
        Self::Color,
        Self::Studio,
        Self::Courtyard,
        Self::Sunset,
        Self::Hdri,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Color => "Color",
            Self::Studio => "Studio",
            Self::Courtyard => "Courtyard",
            Self::Sunset => "Sunset",
            Self::Hdri => "HDRI",
        }
    }

    /// Whether the world is an image rather than one color.
    pub fn is_environment(self) -> bool {
        self != Self::Color
    }
}

pub(crate) fn default_indirect_clamp() -> f32 {
    // Cycles' default Clamp Indirect.
    10.0
}

pub(crate) fn default_output_width() -> u32 {
    1920
}

pub(crate) fn default_output_height() -> u32 {
    1080
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_round_trip_through_their_values() {
        for preset in RenderQuality::PRESETS {
            let mut render = RenderPreferences::default();
            preset.apply(&mut render);
            assert_eq!(RenderQuality::of(&render), preset);
        }
        let mut render = RenderPreferences::default();
        RenderQuality::Final.apply(&mut render);
        render.max_samples = 1000;
        assert_eq!(RenderQuality::of(&render), RenderQuality::Custom);
        // A new scene starts on a named preset.
        assert_ne!(
            RenderQuality::of(&RenderPreferences::default()),
            RenderQuality::Custom
        );
    }

    #[test]
    fn view_transforms_use_stable_file_names() {
        for (view, name) in [
            (ViewTransform::Standard, "\"standard\""),
            (ViewTransform::Agx, "\"agx\""),
            (ViewTransform::Aces, "\"aces\""),
        ] {
            assert_eq!(serde_json::to_string(&view).unwrap(), name);
            assert_eq!(serde_json::from_str::<ViewTransform>(name).unwrap(), view);
        }
    }

    #[test]
    fn projects_without_the_new_settings_keep_their_old_look() {
        // A version-4 project written before view transforms, clamps,
        // adaptive sampling, output sizes and world sources existed.
        let render: RenderPreferences =
            serde_json::from_str(r#"{"exposure":0.5,"max_samples":64,"max_bounces":6}"#).unwrap();
        assert_eq!(render.view_transform, ViewTransform::Aces);
        assert_eq!(render.noise_threshold, 0.0);
        assert_eq!(render.indirect_clamp, 10.0);
        assert_eq!((render.output_width, render.output_height), (1920, 1080));
        let world: crate::World =
            serde_json::from_str(r#"{"color":[0.1,0.2,0.3],"strength":2.0}"#).unwrap();
        assert_eq!(world.source, WorldSource::Color);
        assert_eq!(world.hdri, None);
        assert_eq!(world.rotation, 0.0);
        // New scenes start on AgX.
        assert_eq!(
            RenderPreferences::default().view_transform,
            ViewTransform::Agx
        );
    }

    #[test]
    fn render_settings_round_trip_through_a_project() {
        let mut scene = crate::Scene::empty();
        scene.render.view_transform = ViewTransform::Standard;
        scene.render.indirect_clamp = 0.0;
        scene.render.output_width = 1080;
        scene.render.output_height = 1350;
        RenderQuality::Final.apply(&mut scene.render);
        scene.world.source = WorldSource::Hdri;
        scene.world.hdri = Some("/tmp/sky.hdr".into());
        scene.world.rotation = 1.25;
        scene.world.strength = 0.8;
        let restored = crate::Scene::from_bytes(&scene.to_bytes().unwrap()).unwrap();
        assert_eq!(restored.render, scene.render);
        assert_eq!(restored.world, scene.world);
        assert_eq!(RenderQuality::of(&restored.render), RenderQuality::Final);
    }

    #[test]
    fn out_of_range_render_settings_are_rejected() {
        let mut scene = crate::Scene::empty();
        scene.validate().unwrap();
        let edits: [fn(&mut crate::Scene); 6] = [
            |s| s.render.noise_threshold = -0.1,
            |s| s.render.noise_threshold = f32::NAN,
            |s| s.render.indirect_clamp = -1.0,
            |s| s.render.output_width = 8,
            |s| s.render.output_height = 10_000,
            |s| s.world.rotation = f32::INFINITY,
        ];
        for edit in edits {
            let mut edited = scene.clone();
            edit(&mut edited);
            assert!(edited.validate().is_err());
        }
        scene.render.output_width = 16;
        scene.validate().unwrap();
    }
}
