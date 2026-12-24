//! The Render page: scene-level settings saved with the project. Sampling,
//! world lighting, color management, denoising and the output image apply
//! to Rendered and to image renders; the viewport rows at the end do not.
//!
//! Render image sits pinned above the page, so the primary action never
//! scrolls away. Sections fold, and which ones are folded is remembered
//! between sessions beside the theme preference.
use super::assets::Icon;
use super::components::*;
use super::prop_section::{Disclosure, disclosure};
use super::tokens::*;
use crate::app::{Command, Field, Studio};
use crate::props::{Prop, PropCommand, parse_with_units, with_unit};
use crate::theme::Colors;
use crate::ui::commands::CommandInfo;
use gpui::{prelude::*, *};
use std::path::{Path, PathBuf};
use supersolid_core::{
    ImageFormat, RenderOutput, RenderQuality, Scene, ViewTransform, WorldSource,
};
use supersolid_render::{RenderEnvironment, RenderSettings, StudioLight};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderProp {
    Samples,
    NoiseThreshold,
    Bounces,
    IndirectClamp,
    Exposure,
    WorldStrength,
    /// Degrees about +Y.
    WorldRotation,
    OutputWidth,
    OutputHeight,
    /// The output folder, edited as text.
    OutputFolder,
    /// The output file name without extension, edited as text.
    OutputName,
    JpegQuality,
}

const fn field(prop: RenderProp) -> Field {
    Field::Prop(Prop::Render(prop))
}

const SAMPLING: &[Field] = &[
    field(RenderProp::Samples),
    field(RenderProp::NoiseThreshold),
    field(RenderProp::Bounces),
    field(RenderProp::IndirectClamp),
];
const WORLD: &[Field] = &[
    field(RenderProp::WorldStrength),
    field(RenderProp::WorldRotation),
];
const COLOR: &[Field] = &[field(RenderProp::Exposure)];
const OUTPUT: &[Field] = &[
    field(RenderProp::OutputWidth),
    field(RenderProp::OutputHeight),
    field(RenderProp::OutputFolder),
    field(RenderProp::OutputName),
    field(RenderProp::JpegQuality),
];

impl RenderProp {
    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        let render = &s.scene.render;
        let world = &s.scene.world;
        Some(match self {
            RenderProp::Samples => render.max_samples as f32,
            RenderProp::NoiseThreshold => render.noise_threshold,
            RenderProp::Bounces => render.max_bounces as f32,
            RenderProp::IndirectClamp => render.indirect_clamp,
            RenderProp::Exposure => render.exposure,
            RenderProp::WorldStrength => world.strength,
            RenderProp::WorldRotation => world.rotation.to_degrees(),
            RenderProp::OutputWidth => render.output_width as f32,
            RenderProp::OutputHeight => render.output_height as f32,
            RenderProp::JpegQuality => f32::from(render.output.jpeg_quality),
            RenderProp::OutputFolder | RenderProp::OutputName => return None,
        })
    }

    /// Edited as free text (folder and file name) rather than a number.
    pub(crate) fn is_text(self) -> bool {
        matches!(self, RenderProp::OutputFolder | RenderProp::OutputName)
    }

    /// The text a text property shows and edits.
    pub(crate) fn text(self, s: &Studio) -> Option<String> {
        let output = &s.scene.render.output;
        match self {
            RenderProp::OutputFolder => Some(output.folder.clone()),
            RenderProp::OutputName => Some(output.file_name.clone()),
            _ => None,
        }
    }

    /// Store typed text in the scene. Returns the status line.
    pub(crate) fn apply_text(self, s: &mut Studio, text: &str) -> Result<String, String> {
        let mut output = s.scene.render.output.clone();
        let text = text.trim();
        let status = match self {
            RenderProp::OutputFolder => {
                output.folder = text.to_owned();
                if text.is_empty() {
                    "Images save beside the scene file".to_owned()
                } else {
                    format!("Images save in {text}")
                }
            }
            RenderProp::OutputName => {
                // A typed extension picks nothing: the format adds its own.
                let name = Path::new(text);
                let name = match ImageFormat::from_path(name) {
                    Some(_) => name
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    None => text.to_owned(),
                };
                output.file_name = name;
                format!("Images save as {}", output.summary())
            }
            _ => return Err("Enter a number".into()),
        };
        output.validate().map_err(|error| error.to_string())?;
        s.scene.render.output = output;
        Ok(status)
    }

    pub(crate) fn format(self, value: f32) -> String {
        match self {
            RenderProp::Samples => crate::ui::format::count(value.round().max(0.) as usize),
            RenderProp::Bounces => with_unit(value.round(), 0, ""),
            RenderProp::NoiseThreshold | RenderProp::IndirectClamp if value <= 0. => "Off".into(),
            RenderProp::NoiseThreshold => with_unit(value, 3, ""),
            RenderProp::IndirectClamp => with_unit(value, 2, ""),
            RenderProp::Exposure => with_unit(value, 2, "EV"),
            RenderProp::WorldStrength => with_unit(value, 2, ""),
            RenderProp::WorldRotation => with_unit(value, 1, "°"),
            RenderProp::OutputWidth | RenderProp::OutputHeight => with_unit(value, 0, "px"),
            RenderProp::JpegQuality => with_unit(value.round(), 0, ""),
            RenderProp::OutputFolder | RenderProp::OutputName => String::new(),
        }
    }

    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        match self {
            RenderProp::NoiseThreshold | RenderProp::IndirectClamp
                if text.trim().eq_ignore_ascii_case("off") =>
            {
                Some(0.)
            }
            RenderProp::Exposure => parse_with_units(text, &["EV"]),
            RenderProp::WorldRotation => parse_with_units(text, &["°"])
                .or_else(|| crate::transform::angle_value(text).map(f32::to_degrees)),
            RenderProp::OutputWidth | RenderProp::OutputHeight => parse_with_units(text, &["px"]),
            RenderProp::OutputFolder | RenderProp::OutputName => None,
            _ => parse_with_units(text, &[]),
        }
    }

    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        let render = &mut s.scene.render;
        let world = &mut s.scene.world;
        match self {
            RenderProp::Samples => render.max_samples = (value.round() as u32).clamp(1, 4096),
            RenderProp::NoiseThreshold => render.noise_threshold = value.clamp(0., 1.),
            RenderProp::Bounces => render.max_bounces = (value.round() as u32).clamp(1, 32),
            RenderProp::IndirectClamp => render.indirect_clamp = value.clamp(0., 1.0e6),
            RenderProp::Exposure => render.exposure = value.clamp(-10., 10.),
            RenderProp::WorldStrength => world.strength = value.clamp(0., 1000.),
            RenderProp::WorldRotation => {
                // Kept within one turn either way, so scrubs wrap smoothly.
                let turn = 360.;
                let wrapped = (value + 180.).rem_euclid(turn) - 180.;
                world.rotation = wrapped.to_radians();
            }
            RenderProp::OutputWidth => render.output_width = (value.round() as u32).clamp(16, 8192),
            RenderProp::OutputHeight => {
                render.output_height = (value.round() as u32).clamp(16, 8192)
            }
            RenderProp::JpegQuality => {
                render.output.jpeg_quality = value.round().clamp(1., 100.) as u8
            }
            RenderProp::OutputFolder | RenderProp::OutputName => {
                return Err("Enter a name or a folder".into());
            }
        }
        Ok(())
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        match self {
            RenderProp::Samples => (4., 0),
            RenderProp::NoiseThreshold => (0.001, 3),
            RenderProp::Bounces => (0.1, 0),
            RenderProp::IndirectClamp => (0.1, 1),
            RenderProp::Exposure => (0.02, 2),
            RenderProp::WorldStrength => (0.01, 2),
            RenderProp::WorldRotation => (0.5, 1),
            RenderProp::OutputWidth | RenderProp::OutputHeight => (4., 0),
            RenderProp::JpegQuality => (0.25, 0),
            RenderProp::OutputFolder | RenderProp::OutputName => (0., 0),
        }
    }

    pub(crate) fn available(self, s: &Studio) -> bool {
        match self {
            RenderProp::WorldRotation => s.scene.world.source.is_environment(),
            RenderProp::JpegQuality => s.scene.render.output.format == ImageFormat::Jpeg,
            // The browser downloads images; there is no folder to choose.
            RenderProp::OutputFolder => cfg!(not(target_family = "wasm")),
            _ => true,
        }
    }

    pub(crate) fn group(self) -> &'static [Field] {
        match self {
            RenderProp::Samples
            | RenderProp::NoiseThreshold
            | RenderProp::Bounces
            | RenderProp::IndirectClamp => SAMPLING,
            RenderProp::WorldStrength | RenderProp::WorldRotation => WORLD,
            RenderProp::Exposure => COLOR,
            RenderProp::OutputWidth
            | RenderProp::OutputHeight
            | RenderProp::OutputFolder
            | RenderProp::OutputName
            | RenderProp::JpegQuality => OUTPUT,
        }
    }

    pub(crate) fn example(self) -> &'static str {
        match self {
            RenderProp::Samples => "Enter a number of samples, e.g. 256",
            RenderProp::Bounces => "Enter a number of bounces, e.g. 8",
            RenderProp::NoiseThreshold => "Enter a number from 0 to 1, e.g. 0.01, or Off",
            RenderProp::IndirectClamp => "Enter a number, e.g. 10, or Off",
            RenderProp::Exposure => "Enter an exposure, e.g. 1.5 or -0.5 EV",
            RenderProp::WorldStrength => "Enter a number, e.g. 1.5",
            RenderProp::WorldRotation => "Enter an angle, e.g. 45 or 0.8rad",
            RenderProp::OutputWidth | RenderProp::OutputHeight => {
                "Enter a size in pixels, e.g. 1920"
            }
            RenderProp::JpegQuality => "Enter a quality from 1 to 100, e.g. 90",
            RenderProp::OutputFolder | RenderProp::OutputName => "Enter a name or a folder",
        }
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            RenderProp::NoiseThreshold => {
                "Stop sampling once noise is below this · 0 or Off renders every sample"
            }
            RenderProp::IndirectClamp => {
                "Largest bounced-light value per sample · 0 or Off disables clamping"
            }
            RenderProp::WorldRotation => crate::apply_hint!("Angle · Degrees by default"),
            RenderProp::OutputFolder => {
                crate::apply_hint!(
                    "Folder for images · A relative folder sits beside the scene file · Empty saves beside it"
                )
            }
            RenderProp::OutputName => {
                crate::apply_hint!("File name without extension · The format adds .png or .jpg")
            }
            RenderProp::JpegQuality => {
                crate::apply_hint!("1 to 100 · Higher keeps more detail in a larger file")
            }
            _ => crate::apply_hint!("Arithmetic supported: (2+3)/4"),
        }
    }
}

/// Common image sizes for the Output section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputSize {
    Hd,
    FullHd,
    Uhd,
    Square,
}

impl OutputSize {
    pub(crate) const ALL: [Self; 4] = [Self::Hd, Self::FullHd, Self::Uhd, Self::Square];

    pub(crate) fn size(self) -> (u32, u32) {
        match self {
            Self::Hd => (1280, 720),
            Self::FullHd => (1920, 1080),
            Self::Uhd => (3840, 2160),
            Self::Square => (2048, 2048),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Hd => "720p",
            Self::FullHd => "1080p",
            Self::Uhd => "4K",
            Self::Square => "Square",
        }
    }

    fn of(width: u32, height: u32) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|size| size.size() == (width, height))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RenderCommand {
    SetQuality(RenderQuality),
    SetViewTransform(ViewTransform),
    SetWorldSource(WorldSource),
    LoadHdri,
    SetOutputSize(OutputSize),
    SetImageFormat(ImageFormat),
    /// Pick the output folder in a folder dialog.
    ChooseOutputFolder,
    /// Render at the output size and save to the output path.
    RenderImage,
}

impl RenderCommand {
    pub(crate) fn info(self) -> CommandInfo {
        match self {
            RenderCommand::SetQuality(RenderQuality::Draft) => crate::props::explained(
                "Draft quality",
                "32 samples, 4 bounces: fast previews of light and layout",
            ),
            RenderCommand::SetQuality(RenderQuality::Preview) => crate::props::explained(
                "Preview quality",
                "128 samples with adaptive sampling, 8 bounces",
            ),
            RenderCommand::SetQuality(_) => crate::props::explained(
                "Final quality",
                "1024 samples with adaptive sampling, 12 bounces",
            ),
            RenderCommand::SetViewTransform(transform) => CommandInfo {
                label: transform.label(),
                shortcut: None,
                detail: Some(transform.note()),
            },
            RenderCommand::SetWorldSource(source) => CommandInfo {
                label: source.label(),
                shortcut: None,
                detail: Some(match source {
                    WorldSource::Color => "Light the scene with one constant color",
                    WorldSource::Hdri => "Light the scene with a Radiance HDR panorama",
                    _ => "Light the scene with a built-in studio environment",
                }),
            },
            RenderCommand::LoadHdri => crate::props::explained(
                "Load HDRI…",
                "Choose a Radiance .hdr panorama to light the scene",
            ),
            RenderCommand::SetOutputSize(size) => CommandInfo {
                label: size.label(),
                shortcut: None,
                detail: Some(match size {
                    OutputSize::Hd => "Render at 1280 × 720 px",
                    OutputSize::FullHd => "Render at 1920 × 1080 px",
                    OutputSize::Uhd => "Render at 3840 × 2160 px",
                    OutputSize::Square => "Render at 2048 × 2048 px",
                }),
            },
            RenderCommand::SetImageFormat(format) => CommandInfo {
                label: format.label(),
                shortcut: None,
                detail: Some(match format {
                    ImageFormat::Png8 => "Lossless, 8 bits per channel: the usual choice",
                    ImageFormat::Png16 => {
                        "Lossless, 16 bits per channel: smooth gradients for grading"
                    }
                    ImageFormat::Jpeg => "Small files at the quality you set, no transparency",
                }),
            },
            RenderCommand::ChooseOutputFolder => crate::props::explained(
                "Choose output folder…",
                "Pick where rendered images are saved",
            ),
            RenderCommand::RenderImage => crate::props::explained(
                "Render image",
                "Render at the output size and save it to the output file",
            ),
        }
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        Some(match self {
            RenderCommand::SetQuality(_) => Icon::ShadingRendered,
            RenderCommand::SetViewTransform(_) => Icon::ShadingRendered,
            RenderCommand::SetWorldSource(_) | RenderCommand::LoadHdri => Icon::Lighting,
            RenderCommand::SetOutputSize(_)
            | RenderCommand::SetImageFormat(_)
            | RenderCommand::RenderImage => Icon::ExportImage,
            RenderCommand::ChooseOutputFolder => Icon::Open,
        })
    }

    pub(crate) fn group(self) -> &'static str {
        "Render"
    }

    pub(crate) fn keywords(self) -> &'static str {
        match self {
            RenderCommand::SetQuality(_) => "samples quality render",
            RenderCommand::SetViewTransform(_) => "view transform tonemap color agx aces filmic",
            RenderCommand::SetWorldSource(_) | RenderCommand::LoadHdri => {
                "world environment hdri sky background"
            }
            RenderCommand::SetOutputSize(_) => "output resolution size image width height",
            RenderCommand::SetImageFormat(_) => "output format png jpeg jpg 16-bit image file",
            RenderCommand::ChooseOutputFolder => "output folder directory save location",
            RenderCommand::RenderImage => "render image save final output export",
        }
    }

    pub(crate) fn run(self, s: &mut Studio, window: &mut Window, cx: &mut Context<Studio>) {
        match self {
            RenderCommand::SetQuality(quality) => s.edit_scene(
                |scene| {
                    quality.apply(&mut scene.render);
                    Ok(format!("{} quality", quality.label()))
                },
                cx,
            ),
            RenderCommand::SetViewTransform(transform) => s.edit_scene(
                |scene| {
                    scene.render.view_transform = transform;
                    Ok(format!("View transform · {}", transform.label()))
                },
                cx,
            ),
            RenderCommand::SetWorldSource(WorldSource::Hdri) if s.scene.world.hdri.is_none() => {
                choose_hdri(s, cx)
            }
            RenderCommand::SetWorldSource(source) => s.edit_scene(
                |scene| {
                    scene.world.source = source;
                    Ok(format!("World · {}", source.label()))
                },
                cx,
            ),
            RenderCommand::LoadHdri => choose_hdri(s, cx),
            RenderCommand::SetOutputSize(size) => s.edit_scene(
                |scene| {
                    let (width, height) = size.size();
                    scene.render.output_width = width;
                    scene.render.output_height = height;
                    Ok(format!("Output {width} × {height} px"))
                },
                cx,
            ),
            RenderCommand::SetImageFormat(format) => s.edit_scene(
                |scene| {
                    scene.render.output.format = format;
                    Ok(format!("Images save as {}", scene.render.output.summary()))
                },
                cx,
            ),
            RenderCommand::ChooseOutputFolder => choose_output_folder(s, cx),
            RenderCommand::RenderImage => match output_path(s) {
                Some(path) => s.render_image_to(path, cx),
                // Unsaved with a relative folder, or in the browser: ask.
                None => s.execute(Command::ExportImage, window, cx),
            },
        }
    }
}

/// Where Render image saves, or `None` when it must ask: in the browser,
/// or while an unsaved scene's output folder is relative to it.
pub(crate) fn output_path(s: &Studio) -> Option<PathBuf> {
    if cfg!(target_family = "wasm") {
        return None;
    }
    let output = &s.scene.render.output;
    if s.path.is_none() && !Path::new(output.folder.trim()).is_absolute() {
        return None;
    }
    Some(output.path(s.path.as_deref()))
}

/// The format and JPEG quality an image saved at `path` uses: the extension
/// typed in a save dialog wins (`.jpg` saves JPEG), and a `.png` keeps the
/// output's bit depth. The browser saves 8-bit PNG.
pub(crate) fn image_encoding(output: &RenderOutput, path: &Path) -> (ImageFormat, u8) {
    if cfg!(target_family = "wasm") {
        return (ImageFormat::Png8, output.jpeg_quality);
    }
    let format = match ImageFormat::from_path(path) {
        Some(ImageFormat::Png8) if output.format == ImageFormat::Png16 => ImageFormat::Png16,
        Some(format) => format,
        None => output.format,
    };
    (format, output.jpeg_quality)
}

/// Ask for a folder and make it the output folder: relative when it sits
/// inside the scene's folder, so a project moves with its renders.
fn choose_output_folder(s: &mut Studio, cx: &mut Context<Studio>) {
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Choose the folder for rendered images".into()),
    });
    let epoch = s.project_epoch;
    cx.spawn(async move |this, cx| {
        let Ok(Ok(Some(paths))) = receiver.await else {
            return;
        };
        let Some(folder) = paths.into_iter().next() else {
            return;
        };
        let _ = this.update(cx, |s, cx| {
            if s.project_epoch != epoch {
                return;
            }
            let folder = relative_folder(&folder, s.path.as_deref());
            s.edit_scene(
                |scene| {
                    scene.render.output.folder = folder.clone();
                    Ok(if folder.is_empty() {
                        "Images save beside the scene file".into()
                    } else {
                        format!("Images save in {folder}")
                    })
                },
                cx,
            );
        });
    })
    .detach();
}

/// `folder` as the output folder setting: relative to the scene's folder
/// when inside it (empty when it is that folder), absolute otherwise.
fn relative_folder(folder: &Path, scene: Option<&Path>) -> String {
    let inside = scene
        .and_then(Path::parent)
        .and_then(|base| folder.strip_prefix(base).ok());
    match inside {
        Some(relative) => relative.to_string_lossy().into_owned(),
        None => folder.to_string_lossy().into_owned(),
    }
}

/// `path` for display: the home folder as `~`.
fn display_path(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home
        .as_deref()
        .and_then(|home| path.strip_prefix(home).ok())
    {
        Some(rest) => format!("~/{}", rest.display()),
        None => crate::platform::shown_path(path).to_string(),
    }
}

/// Ask for a `.hdr` file, check it decodes, then make it the world.
fn choose_hdri(s: &mut Studio, cx: &mut Context<Studio>) {
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Light the scene with a Radiance HDR panorama (.hdr)".into()),
    });
    let epoch = s.project_epoch;
    cx.spawn(async move |this, cx| {
        let Ok(Ok(Some(paths))) = receiver.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        let source = path.clone();
        let decoded = cx
            .background_executor()
            .spawn(async move { supersolid_render::validate_hdri(&source) })
            .await;
        let _ = this.update(cx, |s, cx| {
            if s.project_epoch != epoch {
                return;
            }
            match decoded {
                Ok(()) => s.edit_scene(
                    |scene| {
                        scene.world.hdri = Some(path.clone());
                        scene.world.source = WorldSource::Hdri;
                        let name = path
                            .file_stem()
                            .map(|stem| stem.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        Ok(format!("World · {name}"))
                    },
                    cx,
                ),
                Err(error) => {
                    s.status = format!("HDR environment: {error:#}");
                    cx.notify();
                }
            }
        });
    })
    .detach();
}

/// Copy the scene's saved render settings into the renderer's settings.
pub(crate) fn sync_settings(scene: &Scene, settings: &mut RenderSettings) {
    let render = &scene.render;
    settings.view_transform = render.view_transform;
    settings.path_tracing.indirect_clamp = render.indirect_clamp;
    settings.path_tracing.noise_threshold = render.noise_threshold;
    settings.path_tracing.environment = environment(scene);
}

/// The importance-sampled environment Rendered lights the scene with, or
/// `None` for the world's constant colour.
pub(crate) fn environment(scene: &Scene) -> Option<RenderEnvironment> {
    let world = &scene.world;
    let studio = match world.source {
        WorldSource::Color => return None,
        WorldSource::Studio => StudioLight::Studio,
        WorldSource::Courtyard => StudioLight::Courtyard,
        WorldSource::Sunset => StudioLight::Sunset,
        WorldSource::Hdri => StudioLight::Studio,
    };
    let hdri_path = match world.source {
        WorldSource::Hdri => Some(world.hdri.clone()?),
        _ => None,
    };
    Some(RenderEnvironment {
        studio,
        hdri_path,
        rotation: world.rotation,
        strength: world.strength,
    })
}

#[derive(Default)]
pub(crate) struct RenderUi {
    /// Sections closed by hand, by `RenderSection` index.
    closed: [bool; 6],
    /// Where the closed sections are remembered between sessions, if
    /// anywhere: a file (a localStorage key in the browser) beside the
    /// theme preference.
    path: Option<PathBuf>,
}

impl RenderUi {
    /// The sections closed in an earlier session. Harnesses keep their
    /// theme preference in their output folder, so they start fresh too.
    pub(crate) fn remembered(theme_path: Option<&Path>) -> Self {
        let path = theme_path.map(|theme| theme.with_file_name("render-sections"));
        let mut ui = Self {
            closed: [false; 6],
            path,
        };
        if let Some(text) = ui.path.as_deref().and_then(load_text) {
            ui.closed = closed_from_text(&text);
        }
        ui
    }

    fn toggle(&mut self, section: RenderSection) {
        let closed = &mut self.closed[section as usize];
        *closed = !*closed;
        // Best effort: a read-only config folder only forgets the layout.
        if let Some(path) = &self.path {
            let _ = save_text(path, &closed_to_text(self.closed));
        }
    }
}

/// One section key per line for each closed section.
fn closed_to_text(closed: [bool; 6]) -> String {
    RenderSection::ALL
        .iter()
        .filter(|section| closed[**section as usize])
        .map(|section| format!("{}\n", section.key()))
        .collect()
}

fn closed_from_text(text: &str) -> [bool; 6] {
    let mut closed = [false; 6];
    for line in text.lines() {
        if let Some(section) = RenderSection::ALL
            .iter()
            .find(|section| section.key() == line.trim())
        {
            closed[*section as usize] = true;
        }
    }
    closed
}

#[cfg(not(target_family = "wasm"))]
fn load_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[cfg(target_family = "wasm")]
fn load_text(path: &Path) -> Option<String> {
    crate::platform::load_preference(path).ok().flatten()
}

#[cfg(not(target_family = "wasm"))]
fn save_text(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

#[cfg(target_family = "wasm")]
fn save_text(path: &Path, text: &str) -> std::io::Result<()> {
    crate::platform::save_preference(path, text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderSection {
    Sampling,
    World,
    Color,
    Denoise,
    Output,
    Viewport,
}

impl RenderSection {
    const ALL: [Self; 6] = [
        Self::Sampling,
        Self::World,
        Self::Color,
        Self::Denoise,
        Self::Output,
        Self::Viewport,
    ];

    /// The stable name saved for a closed section.
    fn key(self) -> &'static str {
        match self {
            Self::Sampling => "sampling",
            Self::World => "world",
            Self::Color => "color",
            Self::Denoise => "denoise",
            Self::Output => "output",
            Self::Viewport => "viewport",
        }
    }
}

fn command(command: RenderCommand) -> Command {
    Command::Prop(PropCommand::Render(command))
}

/// A folding section. `detail` sums the section up in its header only
/// while it is closed: open, the rows say it themselves.
fn section(
    t: Colors,
    s: &Studio,
    which: RenderSection,
    title: &'static str,
    detail: Option<SharedString>,
    contents: impl FnOnce(&mut Context<Studio>) -> Div,
    cx: &mut Context<Studio>,
) -> Div {
    let open = !s.panels.props.render.closed[which as usize];
    disclosure(
        t,
        Disclosure {
            id: title,
            title,
            detail: detail.filter(|_| !open),
            open,
            dimmed: false,
        },
        move |s| s.panels.props.render.toggle(which),
        contents,
        cx,
    )
}

fn row_of(t: Colors, label: &'static str, value: impl IntoElement) -> Div {
    property_row(t, label, value)
}

fn field_row(
    t: Colors,
    s: &Studio,
    id: &'static str,
    label: &'static str,
    prop: RenderProp,
    cx: &mut Context<Studio>,
) -> Div {
    numeric_row(t, s, id, label, "", field(prop), cx)
}

fn choices<T: Copy + PartialEq + 'static>(
    t: Colors,
    id: &'static str,
    options: &[T],
    current: Option<T>,
    label: impl Fn(T) -> &'static str,
    to_command: impl Fn(T) -> Command,
    cx: &mut Context<Studio>,
) -> Div {
    segmented(t)
        .flex_1()
        .children(options.iter().enumerate().map(|(index, option)| {
            let command = to_command(*option);
            on_command(
                segment(
                    t,
                    SharedString::from(format!("{id}-{index}")),
                    current == Some(*option),
                    22.,
                )
                .flex_1()
                .child(label(*option))
                .tooltip(command_tip(t, command)),
                command,
                cx,
            )
        }))
}

/// The primary action, pinned above the page: render at the output size
/// and save to the output file, or ask where when there is no file yet.
pub(crate) fn render_button(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let render = &s.scene.render;
    let path = output_path(s);
    let asks = path.is_none();
    let label = if asks {
        "Render image…"
    } else {
        "Render image"
    };
    let detail = format!(
        "{} × {} px · {}",
        render.output_width,
        render.output_height,
        render.output.summary()
    );
    let saves_to = match &path {
        Some(path) => format!("Saves to {}", display_path(path)),
        None if cfg!(target_family = "wasm") => "Downloads the image".into(),
        None => "Asks where to save: the scene is not saved yet".into(),
    };
    let command = command(RenderCommand::RenderImage);
    col()
        .flex_shrink_0()
        .px(px(SP_3))
        .py(px(SP_3))
        .gap(px(SP_1_5))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(on_command(
            button(
                t,
                "render-image",
                label,
                Some(Icon::ExportImage),
                Tone::Primary,
            )
            .h(px(H_MD))
            .w_full()
            .tooltip(tip_detail(t, label, saves_to, None)),
            command,
            cx,
        ))
        .child(caption(t, detail).text_color(rgb(t.text_faint)))
}

fn quality(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let current = RenderQuality::of(&s.scene.render);
    col()
        .px(px(SP_3))
        .py(px(SP_2))
        .gap(px(SP_1))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(row_of(
            t,
            "Quality",
            choices(
                t,
                "render-quality",
                &RenderQuality::PRESETS,
                Some(current),
                RenderQuality::label,
                |quality| command(RenderCommand::SetQuality(quality)),
                cx,
            ),
        ))
        .when(current == RenderQuality::Custom, |d| {
            d.child(row_of(
                t,
                "",
                caption(t, "Custom values below").text_color(rgb(t.text_faint)),
            ))
        })
}

/// Sampling settings. Live progress belongs to the viewport's render HUD
/// alone; this section holds only the targets.
fn sampling(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let render = &s.scene.render;
    let detail = format!(
        "Up to {}",
        super::format::plural(render.max_samples as usize, "sample", "samples")
    );
    section(
        t,
        s,
        RenderSection::Sampling,
        "Sampling",
        Some(detail.into()),
        |cx| {
            col()
                .child(field_row(
                    t,
                    s,
                    "render-samples",
                    "Max samples",
                    RenderProp::Samples,
                    cx,
                ))
                .child(field_row(
                    t,
                    s,
                    "render-noise",
                    "Noise threshold",
                    RenderProp::NoiseThreshold,
                    cx,
                ))
                .child(field_row(
                    t,
                    s,
                    "render-bounces",
                    "Bounces",
                    RenderProp::Bounces,
                    cx,
                ))
                .child(field_row(
                    t,
                    s,
                    "render-clamp",
                    "Clamp indirect",
                    RenderProp::IndirectClamp,
                    cx,
                ))
        },
        cx,
    )
}

/// The three ways the world lights the scene: the built-in studios count as one.
fn kind(source: WorldSource) -> WorldSource {
    match source {
        WorldSource::Courtyard | WorldSource::Sunset => WorldSource::Studio,
        other => other,
    }
}

fn world(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let world = &s.scene.world;
    let source = world.source;
    section(
        t,
        s,
        RenderSection::World,
        "World",
        Some(source.label().into()),
        |cx| {
            let swatch = super::color_picker::color_row(
                t,
                s,
                "Color",
                super::color_picker::ColorTarget::World,
                cx,
            );
            let hdri_name = world.hdri.as_ref().and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            });
            col()
                .child(row_of(
                    t,
                    "Light",
                    choices(
                        t,
                        "world-source",
                        &[WorldSource::Color, WorldSource::Studio, WorldSource::Hdri],
                        Some(kind(source)),
                        |source| match source {
                            WorldSource::Studio => "Environment",
                            other => other.label(),
                        },
                        |source| match source {
                            // Keeps the studio already chosen.
                            WorldSource::Studio if kind(world.source) == WorldSource::Studio => {
                                command(RenderCommand::SetWorldSource(world.source))
                            }
                            source => command(RenderCommand::SetWorldSource(source)),
                        },
                        cx,
                    ),
                ))
                .when(kind(source) == WorldSource::Studio, |d| {
                    d.child(row_of(
                        t,
                        "Studio",
                        choices(
                            t,
                            "world-studio",
                            &[
                                WorldSource::Studio,
                                WorldSource::Courtyard,
                                WorldSource::Sunset,
                            ],
                            Some(source),
                            WorldSource::label,
                            |source| command(RenderCommand::SetWorldSource(source)),
                            cx,
                        ),
                    ))
                })
                .when(source == WorldSource::Color, |d| d.children(swatch))
                .when(source == WorldSource::Hdri, |d| {
                    d.child(row_of(
                        t,
                        "File",
                        on_command(
                            button(
                                t,
                                "world-hdri",
                                hdri_name.unwrap_or_else(|| "Choose .hdr file…".into()),
                                Some(Icon::Open),
                                Tone::Secondary,
                            )
                            .flex_1()
                            .min_w(px(0.))
                            .tooltip(command_tip(t, command(RenderCommand::LoadHdri))),
                            command(RenderCommand::LoadHdri),
                            cx,
                        ),
                    ))
                })
                .child(field_row(
                    t,
                    s,
                    "world-strength",
                    "Strength",
                    RenderProp::WorldStrength,
                    cx,
                ))
                .when(source.is_environment(), |d| {
                    d.child(field_row(
                        t,
                        s,
                        "world-rotation",
                        "Rotation",
                        RenderProp::WorldRotation,
                        cx,
                    ))
                })
        },
        cx,
    )
}

fn color(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let transform = s.scene.render.view_transform;
    section(
        t,
        s,
        RenderSection::Color,
        "Color",
        Some(transform.label().into()),
        |cx| {
            col()
                .child(row_of(
                    t,
                    "View",
                    choices(
                        t,
                        "view-transform",
                        &ViewTransform::ALL,
                        Some(transform),
                        ViewTransform::label,
                        |transform| command(RenderCommand::SetViewTransform(transform)),
                        cx,
                    ),
                ))
                // Under the choices, aligned with them, wrapping as needed.
                .child(
                    div()
                        .pl(px(LABEL_W + SP_2))
                        .pb(px(SP_1))
                        .w_full()
                        .min_w(px(0.))
                        .whitespace_normal()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .child(transform.note()),
                )
                .child(field_row(
                    t,
                    s,
                    "render-exposure",
                    "Exposure",
                    RenderProp::Exposure,
                    cx,
                ))
        },
        cx,
    )
}

fn denoise(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let settings = s.scene.render.denoise;
    let detail = match (settings.render, settings.viewport) {
        (true, true) => "Image and viewport",
        (true, false) => "Image",
        (false, true) => "Viewport",
        (false, false) => "Off",
    };
    section(
        t,
        s,
        RenderSection::Denoise,
        "Denoise",
        Some(detail.into()),
        |cx| super::inspector::denoise(t, s, cx),
        cx,
    )
}

fn output(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let render = &s.scene.render;
    let output = &render.output;
    section(
        t,
        s,
        RenderSection::Output,
        "Output",
        Some(
            format!(
                "{} × {} · {}",
                render.output_width,
                render.output_height,
                output.format.label()
            )
            .into(),
        ),
        |cx| {
            let current = OutputSize::of(render.output_width, render.output_height);
            col()
                .child(row_of(
                    t,
                    "Size",
                    choices(
                        t,
                        "output-size",
                        &OutputSize::ALL,
                        current,
                        OutputSize::label,
                        |size| command(RenderCommand::SetOutputSize(size)),
                        cx,
                    ),
                ))
                .child(field_row(
                    t,
                    s,
                    "output-width",
                    "Width",
                    RenderProp::OutputWidth,
                    cx,
                ))
                .child(field_row(
                    t,
                    s,
                    "output-height",
                    "Height",
                    RenderProp::OutputHeight,
                    cx,
                ))
                .children(folder_row(t, s, cx))
                .child(text_row(
                    t,
                    s,
                    "output-name",
                    "File name",
                    RenderProp::OutputName,
                    None,
                    cx,
                ))
                .child(format_row(t, s, cx))
                .when(output.format == ImageFormat::Jpeg, |d| {
                    d.child(field_row(
                        t,
                        s,
                        "output-jpeg-quality",
                        "Quality",
                        RenderProp::JpegQuality,
                        cx,
                    ))
                })
                .child(saves_to(t, s))
        },
        cx,
    )
}

/// A text field row, showing `display` at rest when given.
#[allow(clippy::too_many_arguments)]
fn text_row(
    t: Colors,
    s: &Studio,
    id: &'static str,
    label: &'static str,
    prop: RenderProp,
    display: Option<String>,
    cx: &mut Context<Studio>,
) -> Div {
    row_of(
        t,
        label,
        numeric_field_showing(t, s, id, field(prop), FieldMark::None, label, display, cx).flex_1(),
    )
}

/// The output folder: typed, or picked in a folder dialog. Empty reads as
/// the scene's folder. The browser downloads images, so it has no folder.
fn folder_row(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    if cfg!(target_family = "wasm") {
        return None;
    }
    let folder = s.scene.render.output.folder.trim();
    let display = folder.is_empty().then(|| "Scene folder".to_owned());
    let pick = command(RenderCommand::ChooseOutputFolder);
    Some(
        text_row(
            t,
            s,
            "output-folder",
            "Folder",
            RenderProp::OutputFolder,
            display,
            cx,
        )
        .child(on_command(
            icon_button(t, "output-folder-choose", Icon::Open, false, H_SM)
                .tooltip(command_tip(t, pick)),
            pick,
            cx,
        )),
    )
}

fn format_row(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let current = s.scene.render.output.format;
    if cfg!(target_family = "wasm") {
        return row_of(
            t,
            "Format",
            caption(t, "PNG 8-bit · The browser saves PNG").text_color(rgb(t.text_muted)),
        );
    }
    row_of(
        t,
        "Format",
        choices(
            t,
            "output-format",
            &ImageFormat::ALL,
            Some(current),
            ImageFormat::label,
            |format| command(RenderCommand::SetImageFormat(format)),
            cx,
        ),
    )
}

/// The resolved path, wrapped rather than cut.
fn saves_to(t: Colors, s: &Studio) -> Div {
    let text = match output_path(s) {
        Some(path) => display_path(&path),
        None if cfg!(target_family = "wasm") => {
            format!("Downloads as {}", s.scene.render.output.summary())
        }
        None => "Asked when you render, until the scene is saved".into(),
    };
    row()
        .items_start()
        .gap(px(SP_2))
        .py(px(SP_1))
        .child(
            div()
                .w(px(LABEL_W))
                .flex_shrink_0()
                .text_color(rgb(t.text_muted))
                .child("Saves to"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .whitespace_normal()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_muted))
                .child(text),
        )
}

fn viewport(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    section(
        t,
        s,
        RenderSection::Viewport,
        "Viewport",
        Some("Not saved in renders".into()),
        |cx| {
            col()
                .child(switch_row(
                    t,
                    "viewport-grid",
                    "Ground grid",
                    Some("Not drawn in Rendered"),
                    s.settings.show_grid,
                    Command::ToggleGrid,
                    cx,
                ))
                .child(switch_row(
                    t,
                    "viewport-measurements",
                    "Measurements",
                    Some("World dimensions and selected edge lengths"),
                    s.show_measurements,
                    Command::ToggleMeasurements,
                    cx,
                ))
                .child(row_of(
                    t,
                    "Preview",
                    command_button(
                        t,
                        "preview-lighting",
                        "Material Preview lighting…",
                        Some(Icon::Lighting),
                        Command::TogglePreviewSettings,
                        Tone::Secondary,
                        cx,
                    )
                    .flex_1(),
                ))
        },
        cx,
    )
}

/// The Render page, under the pinned [`render_button`].
pub(crate) fn page(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    col()
        .child(quality(t, s, cx))
        .child(sampling(t, s, cx))
        .child(world(t, s, cx))
        .child(color(t, s, cx))
        .child(denoise(t, s, cx))
        .child(output(t, s, cx))
        .child(viewport(t, s, cx))
}

#[cfg(test)]
mod tests {
    use super::{
        ImageFormat, RenderOutput, RenderProp, RenderSection, Scene, StudioLight, WorldSource,
        closed_from_text, closed_to_text, environment, image_encoding, relative_folder,
    };
    use std::path::Path;

    #[test]
    fn closed_sections_are_remembered_by_name() {
        let mut closed = [false; 6];
        closed[RenderSection::World as usize] = true;
        closed[RenderSection::Viewport as usize] = true;
        let text = closed_to_text(closed);
        assert_eq!(text, "world\nviewport\n");
        assert_eq!(closed_from_text(&text), closed);
        // Unknown and stray lines are ignored.
        assert_eq!(closed_from_text("sampling\nnebula\n\n"), {
            let mut only = [false; 6];
            only[RenderSection::Sampling as usize] = true;
            only
        });
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn the_typed_extension_picks_the_format_and_png_keeps_its_depth() {
        let mut output = RenderOutput::default();
        assert_eq!(
            image_encoding(&output, Path::new("a/b.jpg")),
            (ImageFormat::Jpeg, 90)
        );
        assert_eq!(
            image_encoding(&output, Path::new("a/b.png")).0,
            ImageFormat::Png8
        );
        output.format = ImageFormat::Png16;
        assert_eq!(
            image_encoding(&output, Path::new("a/b.png")).0,
            ImageFormat::Png16
        );
        assert_eq!(
            image_encoding(&output, Path::new("a/b")).0,
            ImageFormat::Png16
        );
    }

    #[test]
    fn folders_inside_the_scene_folder_are_saved_relative() {
        let scene = Path::new("/work/scenes/studio.supersolid");
        assert_eq!(
            relative_folder(Path::new("/work/scenes/renders"), Some(scene)),
            "renders"
        );
        assert_eq!(relative_folder(Path::new("/work/scenes"), Some(scene)), "");
        assert_eq!(relative_folder(Path::new("/out"), Some(scene)), "/out");
        assert_eq!(relative_folder(Path::new("/out"), None), "/out");
    }

    #[test]
    fn render_values_read_with_units_and_off() {
        assert_eq!(RenderProp::Samples.format(1024.), "1,024");
        assert_eq!(RenderProp::NoiseThreshold.format(0.), "Off");
        assert_eq!(RenderProp::NoiseThreshold.format(0.03), "0.03");
        assert_eq!(RenderProp::Exposure.format(-1.5), "-1.5 EV");
        assert_eq!(RenderProp::WorldRotation.format(90.), "90°");
        assert_eq!(RenderProp::OutputWidth.format(1920.), "1920 px");
        assert_eq!(RenderProp::NoiseThreshold.parse("off"), Some(0.));
        assert_eq!(RenderProp::Exposure.parse("1.5 EV"), Some(1.5));
        assert_eq!(RenderProp::WorldRotation.parse("45°"), Some(45.));
        assert_eq!(RenderProp::OutputHeight.parse("1080px"), Some(1080.));
    }

    #[test]
    fn the_world_source_picks_the_render_environment() {
        let mut scene = Scene::default();
        assert_eq!(environment(&scene), None);
        scene.world.source = WorldSource::Sunset;
        scene.world.strength = 0.8;
        scene.world.rotation = 1.0;
        let sunset = environment(&scene).unwrap();
        assert_eq!(sunset.studio, StudioLight::Sunset);
        assert_eq!((sunset.strength, sunset.rotation), (0.8, 1.0));
        // An HDRI source without a file falls back to the constant colour.
        scene.world.source = WorldSource::Hdri;
        assert_eq!(environment(&scene), None);
        scene.world.hdri = Some("sky.hdr".into());
        assert_eq!(
            environment(&scene).unwrap().hdri_path,
            Some(std::path::PathBuf::from("sky.hdr"))
        );
    }
}
