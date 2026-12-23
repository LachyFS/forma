//! Scene-level render choices that travel with a `.supersolid` file: the view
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
    /// The fitted ACES-style filmic curve Supersolid used before AgX.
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
            Self::Agx => "Soft highlights. Bright colors fade gently to white",
            Self::Aces => "Punchier contrast, the look of earlier Supersolid versions",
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

/// The file format of rendered images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    /// 8 bits per channel PNG, as the viewport shows it.
    #[default]
    Png8,
    /// 16 bits per channel PNG, transformed from the linear film so smooth
    /// gradients keep their steps for grading.
    Png16,
    /// Lossy JPEG at [`RenderOutput::jpeg_quality`].
    Jpeg,
}

impl ImageFormat {
    pub const ALL: [Self; 3] = [Self::Png8, Self::Png16, Self::Jpeg];

    pub fn label(self) -> &'static str {
        match self {
            Self::Png8 => "PNG 8-bit",
            Self::Png16 => "PNG 16-bit",
            Self::Jpeg => "JPEG",
        }
    }

    /// The file extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png8 | Self::Png16 => "png",
            Self::Jpeg => "jpg",
        }
    }

    /// The format a file name's extension asks for, if it names one.
    pub fn from_path(path: &std::path::Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "png" => Some(Self::Png8),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            _ => None,
        }
    }
}

/// Where rendered images go: Render image in the app, and `solid render`
/// when no `-o` is given.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderOutput {
    /// Folder for images. Empty means the folder of the scene file (the
    /// working folder for a scene not saved yet); a relative folder, such
    /// as `renders`, sits beside the scene file.
    pub folder: String,
    /// File name without extension. The format adds `.png` or `.jpg`.
    pub file_name: String,
    pub format: ImageFormat,
    /// JPEG quality from 1 to 100.
    pub jpeg_quality: u8,
}

impl Default for RenderOutput {
    fn default() -> Self {
        Self {
            folder: String::new(),
            file_name: "render".into(),
            format: ImageFormat::Png8,
            jpeg_quality: 90,
        }
    }
}

impl RenderOutput {
    /// Check the quality, file name and folder are usable.
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=100).contains(&self.jpeg_quality),
            "JPEG quality must be 1 to 100"
        );
        let name = self.file_name.trim();
        anyhow::ensure!(
            !name.is_empty()
                && !name.contains(['/', '\\'])
                && name != "."
                && name != ".."
                && name.len() <= 200,
            "The output file name must be a plain name such as render"
        );
        anyhow::ensure!(self.folder.len() <= 4096, "The output folder is too long");
        Ok(())
    }

    /// The image path for a scene saved at `scene_path` (None while
    /// unsaved): the folder, resolved against the scene's own folder when
    /// relative or empty, then the file name and the format's extension.
    pub fn path(&self, scene_path: Option<&std::path::Path>) -> std::path::PathBuf {
        let base = scene_path
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf)
            .unwrap_or_default();
        let folder = base.join(self.folder.trim());
        let name = self.file_name.trim();
        let name = if name.is_empty() { "render" } else { name };
        folder.join(format!("{name}.{}", self.format.extension()))
    }

    /// One line describing the output, such as `render.png · PNG 8-bit`.
    pub fn summary(&self) -> String {
        let name = self.file_name.trim();
        let mut text = format!(
            "{}.{} · {}",
            if name.is_empty() { "render" } else { name },
            self.format.extension(),
            self.format.label()
        );
        if self.format == ImageFormat::Jpeg {
            text.push_str(&format!(" {}", self.jpeg_quality));
        }
        text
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
    fn output_settings_round_trip_and_default_for_old_projects() {
        // Projects saved before output settings existed get the defaults.
        let render: RenderPreferences =
            serde_json::from_str(r#"{"exposure":0.0,"max_samples":64,"max_bounces":6}"#).unwrap();
        assert_eq!(render.output, RenderOutput::default());
        assert_eq!(render.output.format, ImageFormat::Png8);
        let mut scene = crate::Scene::empty();
        scene.render.output = RenderOutput {
            folder: "/tmp/renders".into(),
            file_name: "hero shot".into(),
            format: ImageFormat::Jpeg,
            jpeg_quality: 72,
        };
        let restored = crate::Scene::from_bytes(&scene.to_bytes().unwrap()).unwrap();
        assert_eq!(restored.render.output, scene.render.output);
        for format in ImageFormat::ALL {
            let name = serde_json::to_string(&format).unwrap();
            assert_eq!(serde_json::from_str::<ImageFormat>(&name).unwrap(), format);
        }
        assert_eq!(
            serde_json::to_string(&ImageFormat::Png16).unwrap(),
            "\"png16\""
        );
    }

    #[test]
    fn output_paths_follow_the_scene_file_and_the_format() {
        let mut output = RenderOutput::default();
        let scene = std::path::Path::new("/work/scenes/studio.supersolid");
        assert_eq!(
            output.path(Some(scene)),
            std::path::PathBuf::from("/work/scenes/render.png")
        );
        assert_eq!(output.path(None), std::path::PathBuf::from("render.png"));
        output.folder = "renders".into();
        assert_eq!(
            output.path(Some(scene)),
            std::path::PathBuf::from("/work/scenes/renders/render.png")
        );
        output.folder = "/out".into();
        output.file_name = "final".into();
        output.format = ImageFormat::Jpeg;
        assert_eq!(
            output.path(Some(scene)),
            std::path::PathBuf::from("/out/final.jpg")
        );
        assert_eq!(output.summary(), "final.jpg · JPEG 90");
        output.format = ImageFormat::Png16;
        assert_eq!(output.summary(), "final.png · PNG 16-bit");
        assert_eq!(
            ImageFormat::from_path(std::path::Path::new("a/b.JPEG")),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(
            ImageFormat::from_path(std::path::Path::new("a/b.exr")),
            None
        );
    }

    #[test]
    fn invalid_output_settings_are_rejected() {
        let scene = crate::Scene::empty();
        let edits: [fn(&mut crate::Scene); 4] = [
            |s| s.render.output.jpeg_quality = 0,
            |s| s.render.output.jpeg_quality = 101,
            |s| s.render.output.file_name = "a/b".into(),
            |s| s.render.output.file_name = "  ".into(),
        ];
        for edit in edits {
            let mut edited = scene.clone();
            edit(&mut edited);
            assert!(edited.validate().is_err());
        }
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
