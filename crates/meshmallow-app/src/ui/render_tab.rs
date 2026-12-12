//! The Render page: scene-level settings saved with the project. Sampling,
//! world lighting, colour management, denoising and the output image apply
//! to Rendered and to image renders; the viewport rows at the end do not.
use super::assets::Icon;
use super::components::*;
use super::prop_section::{Disclosure, disclosure};
use super::tokens::*;
use crate::app::{Command, Field, Studio};
use crate::props::{Prop, PropCommand, parse_with_units, with_unit};
use crate::theme::Colors;
use crate::ui::commands::CommandInfo;
use gpui::{prelude::*, *};
use meshmallow_core::{RenderQuality, Scene, ViewTransform, WorldSource};
use meshmallow_render::{RenderEnvironment, RenderMode, RenderSettings, StudioLight};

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
        })
    }

    pub(crate) fn format(self, value: f32) -> String {
        match self {
            RenderProp::Samples | RenderProp::Bounces => with_unit(value.round(), 0, ""),
            RenderProp::NoiseThreshold | RenderProp::IndirectClamp if value <= 0. => "Off".into(),
            RenderProp::NoiseThreshold => with_unit(value, 3, ""),
            RenderProp::IndirectClamp => with_unit(value, 2, ""),
            RenderProp::Exposure => with_unit(value, 2, "EV"),
            RenderProp::WorldStrength => with_unit(value, 2, ""),
            RenderProp::WorldRotation => with_unit(value, 1, "°"),
            RenderProp::OutputWidth | RenderProp::OutputHeight => with_unit(value, 0, "px"),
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
        }
    }

    pub(crate) fn available(self, s: &Studio) -> bool {
        match self {
            RenderProp::WorldRotation => s.scene.world.source.is_environment(),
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
            RenderProp::OutputWidth | RenderProp::OutputHeight => OUTPUT,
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
            RenderProp::WorldRotation => "Angle · Degrees by default · Enter apply · Esc cancel",
            _ => "Arithmetic supported: (2+3)/4 · Enter apply · Esc cancel",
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
                    WorldSource::Color => "Light the scene with one constant colour",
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
        }
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        Some(match self {
            RenderCommand::SetQuality(_) => Icon::ShadingRendered,
            RenderCommand::SetViewTransform(_) => Icon::ShadingRendered,
            RenderCommand::SetWorldSource(_) | RenderCommand::LoadHdri => Icon::Lighting,
            RenderCommand::SetOutputSize(_) => Icon::ExportImage,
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
        }
    }

    pub(crate) fn run(self, s: &mut Studio, _window: &mut Window, cx: &mut Context<Studio>) {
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
        }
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
            .spawn(async move { meshmallow_render::validate_hdri(&source) })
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
}

#[derive(Clone, Copy)]
enum RenderSection {
    Sampling,
    World,
    Color,
    Denoise,
    Output,
    Viewport,
}

fn command(command: RenderCommand) -> Command {
    Command::Prop(PropCommand::Render(command))
}

fn section(
    t: Colors,
    s: &Studio,
    which: RenderSection,
    title: &'static str,
    detail: Option<SharedString>,
    contents: impl FnOnce(&mut Context<Studio>) -> Div,
    cx: &mut Context<Studio>,
) -> Div {
    let index = which as usize;
    disclosure(
        t,
        Disclosure {
            id: title,
            title,
            detail,
            open: !s.panels.props.render.closed[index],
            dimmed: false,
        },
        move |s| {
            let closed = &mut s.panels.props.render.closed[index];
            *closed = !*closed;
        },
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

/// The primary action: render the image at the output size.
fn render_button(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let render = &s.scene.render;
    let detail = format!(
        "{} × {} px · up to {} samples · PNG",
        render.output_width, render.output_height, render.max_samples
    );
    col()
        .px(px(SP_3))
        .py(px(SP_3))
        .gap(px(SP_1_5))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(on_command(
            button(
                t,
                "render-image",
                "Render image…",
                Some(Icon::ExportImage),
                Tone::Primary,
            )
            .h(px(H_MD))
            .w_full()
            .tooltip(tip_detail(t, "Render image…", detail.clone(), None)),
            Command::ExportImage,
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

fn sampling(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let render = &s.scene.render;
    let rendered = s.settings.mode == RenderMode::Rendered;
    let detail = super::render_progress::sampling_detail(s)
        .unwrap_or_else(|| format!("{} samples", render.max_samples));
    section(
        t,
        s,
        RenderSection::Sampling,
        "Sampling",
        Some(detail.into()),
        |cx| {
            let progress = (s.samples as f32 / render.max_samples.max(1) as f32).clamp(0., 1.);
            col()
                .when(rendered, |d| {
                    d.child(
                        div()
                            .mb(px(SP_1_5))
                            .h(px(3.))
                            .rounded_full()
                            .bg(rgb(t.control_active))
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .w(relative(progress))
                                    .bg(rgb(t.accent)),
                            ),
                    )
                })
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
                .child(row_of(
                    t,
                    "",
                    div()
                        .flex_1()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .child(transform.note()),
                ))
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
    section(
        t,
        s,
        RenderSection::Output,
        "Output",
        Some(format!("{} × {}", render.output_width, render.output_height).into()),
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
                .child(row_of(
                    t,
                    "Format",
                    caption(t, "PNG · 8-bit sRGB").text_color(rgb(t.text_muted)),
                ))
                .child(row_of(
                    t,
                    "Saves to",
                    caption(t, "Chosen when you render").text_color(rgb(t.text_muted)),
                ))
        },
        cx,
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

/// The Render page.
pub(crate) fn page(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    col()
        .child(render_button(t, s, cx))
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
    use super::{RenderProp, Scene, StudioLight, WorldSource, environment};

    #[test]
    fn render_values_read_with_units_and_off() {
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
