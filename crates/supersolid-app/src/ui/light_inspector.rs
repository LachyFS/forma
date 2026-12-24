//! Lights: the Light section of the Object page, the Add menu's lights and
//! three-point rig, and the light summary in the outliner.
use super::components::*;
use super::prop_section::{Disclosure, disclosure};
use super::tokens::*;
use crate::app::{Command, Field, Studio};
use crate::props::{Prop, PropCommand, parse_with_units, with_unit};
use crate::theme::Colors;
use crate::ui::assets::Icon;
use crate::ui::commands::CommandInfo;
use glam::{Quat, Vec3};
use gpui::{prelude::*, *};
use supersolid_core::lighting::{
    MAX_KELVIN, MIN_KELVIN, aim_rotation, kelvin_to_rgb, light_kind_label, power_label,
    three_point_rig,
};
use supersolid_core::{AreaShape, Light, LightKind, Object, ObjectData, Scene, Transform};

/// Light at the subject from a new light: about 3 W/m², the startup key
/// light's level, so a new light reads at the default exposure.
const TARGET_IRRADIANCE: f32 = 3.0;

/// The selected object's light, if it is one.
pub(crate) fn selected_light(s: &Studio) -> Option<(u64, &Light)> {
    let id = s.selected?;
    object_light(s.scene.object(id)?).map(|light| (id, light))
}

pub(crate) fn object_light(object: &Object) -> Option<&Light> {
    match &object.data {
        ObjectData::Light { light } => Some(light),
        _ => None,
    }
}

pub(crate) fn light_mut(scene: &mut Scene, id: u64) -> Option<&mut Light> {
    match &mut scene.object_mut(id)?.data {
        ObjectData::Light { light } => Some(light),
        _ => None,
    }
}

/// The black-body temperature whose colour is closest to `color`, searched
/// evenly in mireds (perceptually even steps) across the supported range.
pub(crate) fn closest_kelvin(color: Vec3) -> f32 {
    let target = color / color.max_element().max(1e-6);
    let (low, high) = (1.0e6 / MAX_KELVIN, 1.0e6 / MIN_KELVIN);
    let kelvin = |step: usize| 1.0e6 / (low + (high - low) * step as f32 / 400.);
    let distance = |step: &usize| (kelvin_to_rgb(kelvin(*step)) - target).length_squared();
    let closest = |steps: &mut dyn Iterator<Item = usize>| {
        steps
            .map(|step| (step, distance(&step)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(0, |(step, _)| step)
    };
    // Coarse, then fine around the best: an animated color asks every frame,
    // and all 401 steps take milliseconds.
    let near = closest(&mut (0..=400).step_by(20));
    let step = closest(&mut (near.saturating_sub(19)..=(near + 19).min(400)));
    (kelvin(step) / 10.).round() * 10.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightProp {
    /// Watts, for point, spot and area lights.
    Power,
    /// W/m² of irradiance, for a sun.
    Strength,
    /// Kelvin, when the colour is a black-body temperature.
    Temperature,
    /// Metres, the size of a point or spot light's sphere.
    Radius,
    /// Degrees, the spot cone's full angle.
    SpotAngle,
    /// Percent of the cone over which the spot's edge fades.
    SpotBlend,
    /// Metres along the area light's local X.
    Width,
    /// Metres along the area light's local Z.
    Height,
    /// Degrees, the sun disk's angular diameter.
    SunAngle,
}

const fn field(prop: LightProp) -> Field {
    Field::Prop(Prop::Light(prop))
}

const GROUP: &[Field] = &[
    field(LightProp::Temperature),
    field(LightProp::Power),
    field(LightProp::Strength),
    field(LightProp::Radius),
    field(LightProp::SpotAngle),
    field(LightProp::SpotBlend),
    field(LightProp::Width),
    field(LightProp::Height),
    field(LightProp::SunAngle),
];

/// Angle text in degrees: "45", "45°", or an explicit `rad` expression.
fn parse_degrees(text: &str) -> Option<f32> {
    parse_with_units(text, &["°"])
        .or_else(|| crate::transform::angle_value(text).map(f32::to_degrees))
}

impl LightProp {
    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        let (_, light) = selected_light(s)?;
        Some(match self {
            LightProp::Power | LightProp::Strength => light.energy,
            LightProp::Temperature => {
                let kelvin = light.temperature?;
                let picked = kelvin_to_rgb(kelvin);
                // Keys move the color and leave the number it was picked by.
                if light.color.abs_diff_eq(picked, 1e-3) {
                    kelvin
                } else {
                    closest_kelvin(light.color)
                }
            }
            LightProp::Radius => light.radius,
            LightProp::SpotAngle => light.spot_angle.to_degrees(),
            LightProp::SpotBlend => light.spot_blend * 100.,
            LightProp::Width => light.width,
            LightProp::Height => light.height,
            LightProp::SunAngle => light.sun_angle.to_degrees(),
        })
    }

    /// The range the field's fill spans, for bounded values.
    pub(crate) fn fill_range(self) -> Option<(f32, f32)> {
        match self {
            LightProp::SpotAngle => Some((1., 180.)),
            LightProp::SpotBlend => Some((0., 100.)),
            _ => None,
        }
    }

    pub(crate) fn format(self, value: f32) -> String {
        match self {
            LightProp::Power => with_unit(value, 1, "W"),
            LightProp::Strength => with_unit(value, 2, "W/m²"),
            LightProp::Temperature => with_unit(value.round(), 0, "K"),
            LightProp::Radius | LightProp::Width | LightProp::Height => with_unit(value, 3, "m"),
            LightProp::SpotAngle => with_unit(value, 1, "°"),
            LightProp::SunAngle => with_unit(value, 2, "°"),
            LightProp::SpotBlend => with_unit(value.round(), 0, "%"),
        }
    }

    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        match self {
            LightProp::Power => parse_with_units(text, &["W"]),
            LightProp::Strength => parse_with_units(text, &["W/m²", "W/m2", "W"]),
            LightProp::Temperature => parse_with_units(text, &["K"]),
            LightProp::Radius | LightProp::Width | LightProp::Height => {
                crate::transform::distance_value(text)
            }
            LightProp::SpotAngle | LightProp::SunAngle => parse_degrees(text),
            LightProp::SpotBlend => parse_with_units(text, &["%"]),
        }
    }

    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        let id = s.selected.ok_or("Select a light first")?;
        let light = light_mut(&mut s.scene, id).ok_or("Select a light first")?;
        apply(light, self, value);
        Ok(())
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        match self {
            LightProp::Power => (2., 0),
            LightProp::Strength => (0.01, 2),
            LightProp::Temperature => (20., 0),
            LightProp::Radius => (0.005, 3),
            LightProp::Width | LightProp::Height => (0.01, 2),
            LightProp::SpotAngle => (0.5, 1),
            LightProp::SpotBlend => (0.5, 0),
            LightProp::SunAngle => (0.05, 2),
        }
    }

    pub(crate) fn available(self, s: &Studio) -> bool {
        selected_light(s).is_some_and(|(_, light)| shown(self, light))
    }

    pub(crate) fn group(self) -> &'static [Field] {
        GROUP
    }

    /// The animation channel. A temperature is a way to pick the colour,
    /// which is what renders and what its keys hold.
    pub(crate) fn channel(self) -> &'static str {
        match self {
            LightProp::Power | LightProp::Strength => "light.energy",
            LightProp::Temperature => "light.color",
            LightProp::Radius => "light.radius",
            LightProp::SpotAngle => "light.spot_angle",
            LightProp::SpotBlend => "light.spot_blend",
            LightProp::Width => "light.width",
            LightProp::Height => "light.height",
            LightProp::SunAngle => "light.sun_angle",
        }
    }

    pub(crate) fn example(self) -> &'static str {
        match self {
            LightProp::Power => "Enter a power in watts, e.g. 300 or 300 W",
            LightProp::Strength => "Enter sunlight in W/m², e.g. 3",
            LightProp::Temperature => "Enter a temperature in kelvin, e.g. 5600 or 5600 K",
            LightProp::Radius | LightProp::Width | LightProp::Height => {
                "Enter a size, e.g. 25cm or 0.5"
            }
            LightProp::SpotAngle | LightProp::SunAngle => "Enter an angle, e.g. 45 or 0.8rad",
            LightProp::SpotBlend => "Enter a percentage, e.g. 15 or 15%",
        }
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            LightProp::Power => "Power in watts · Enter apply · Esc cancel",
            LightProp::Strength => "Sunlight in W/m² · Enter apply · Esc cancel",
            LightProp::Temperature => {
                "Color temperature in kelvin: 2700 warm, 6500 daylight · Enter apply"
            }
            LightProp::Radius | LightProp::Width | LightProp::Height => {
                "Size · m / cm / mm / in / ft · Enter apply · Esc cancel"
            }
            LightProp::SpotAngle | LightProp::SunAngle => {
                "Angle · Degrees by default · Enter apply · Esc cancel"
            }
            LightProp::SpotBlend => "Soft edge as a percentage of the cone · Enter apply",
        }
    }
}

/// Store a value given in display units, clamped to the valid range.
fn apply(light: &mut Light, prop: LightProp, value: f32) {
    match prop {
        LightProp::Power | LightProp::Strength => light.energy = value.clamp(0., 1.0e9),
        LightProp::Temperature => {
            let kelvin = value.clamp(MIN_KELVIN, MAX_KELVIN);
            light.temperature = Some(kelvin);
            light.color = kelvin_to_rgb(kelvin);
        }
        LightProp::Radius => light.radius = value.clamp(0., 1.0e6),
        LightProp::SpotAngle => light.spot_angle = value.clamp(1., 180.).to_radians(),
        LightProp::SpotBlend => light.spot_blend = (value / 100.).clamp(0., 1.),
        LightProp::Width => light.width = value.clamp(0.001, 1.0e6),
        LightProp::Height => light.height = value.clamp(0.001, 1.0e6),
        LightProp::SunAngle => light.sun_angle = value.clamp(0., 180.).to_radians(),
    }
}

/// Whether `prop` applies to this light's type and colour mode.
fn shown(prop: LightProp, light: &Light) -> bool {
    let kind = light.kind;
    match prop {
        LightProp::Power => kind != LightKind::Sun,
        LightProp::Strength | LightProp::SunAngle => kind == LightKind::Sun,
        LightProp::Temperature => light.temperature.is_some(),
        LightProp::Radius => matches!(kind, LightKind::Point | LightKind::Spot),
        LightProp::SpotAngle | LightProp::SpotBlend => kind == LightKind::Spot,
        LightProp::Width | LightProp::Height => kind == LightKind::Area,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LightCommand {
    /// Add a light of this type, aimed at the selection.
    Add(LightKind),
    /// Add key, fill and rim area lights around the selection.
    AddRig,
    SetKind(LightKind),
    SetShape(AreaShape),
    /// Pick the colour as a temperature (true) or as RGB (false).
    UseTemperature(bool),
}

/// Light types in menu and segmented-control order.
pub(crate) const KINDS: [LightKind; 4] = [
    LightKind::Point,
    LightKind::Spot,
    LightKind::Sun,
    LightKind::Area,
];

impl LightCommand {
    pub(crate) fn info(self) -> CommandInfo {
        let explained = crate::props::explained;
        match self {
            LightCommand::Add(LightKind::Point) => explained(
                "Point light",
                "Light in every direction from a small sphere",
            ),
            LightCommand::Add(LightKind::Spot) => {
                explained("Spot light", "A cone of light aimed at the selection")
            }
            LightCommand::Add(LightKind::Sun) => explained(
                "Sun light",
                "Parallel light from far away, set in W/m² of sunlight",
            ),
            LightCommand::Add(_) => {
                explained("Area light", "A soft panel of light aimed at the selection")
            }
            LightCommand::AddRig => explained(
                "Three-point rig",
                "Key, fill and rim area lights sized to the selection",
            ),
            LightCommand::SetKind(kind) => CommandInfo {
                label: light_kind_label(kind),
                shortcut: None,
                detail: Some(match kind {
                    LightKind::Point => "Light in every direction",
                    LightKind::Spot => "A cone of light along the light's -Y axis",
                    LightKind::Sun => "Parallel light; only its direction matters",
                    _ => "A soft panel emitting from one face",
                }),
            },
            LightCommand::SetShape(AreaShape::Rectangle) => {
                explained("Rectangle", "A rectangular panel, width by height")
            }
            LightCommand::SetShape(_) => {
                explained("Disk", "A round panel; unequal sides make an ellipse")
            }
            LightCommand::UseTemperature(true) => explained(
                "Temperature",
                "Set the color as a black-body temperature in kelvin",
            ),
            LightCommand::UseTemperature(false) => {
                explained("RGB", "Set the color by its red, green and blue values")
            }
        }
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        Some(match self {
            LightCommand::AddRig => Icon::Lighting,
            // The same glyph the outliner shows for the light it adds.
            LightCommand::Add(kind) | LightCommand::SetKind(kind) => {
                super::outliner::light_icon(kind)
            }
            _ => Icon::Light,
        })
    }

    pub(crate) fn group(self) -> &'static str {
        match self {
            LightCommand::Add(_) | LightCommand::AddRig => "Add",
            _ => "Light",
        }
    }

    pub(crate) fn keywords(self) -> &'static str {
        match self {
            LightCommand::Add(_) => "lamp light lighting illumination",
            LightCommand::AddRig => "three point key fill rim studio lighting lights",
            _ => "light lamp",
        }
    }

    pub(crate) fn run(self, s: &mut Studio, _window: &mut Window, cx: &mut Context<Studio>) {
        match self {
            LightCommand::Add(kind) => {
                let (name, light, transform) = new_light(kind, &subject(s));
                add_lights(s, &[(name, light, transform)], None, cx);
            }
            LightCommand::AddRig => {
                let subject = subject(s);
                let rig = three_point_rig(subject.center, subject.radius, subject.view)
                    .map(|light| (light.name, light.light, light.transform));
                add_lights(s, &rig, Some("Light rig"), cx);
            }
            LightCommand::SetKind(kind) => edit_light(s, cx, move |light| {
                light.kind = kind;
                format!("{} light", light_kind_label(kind))
            }),
            LightCommand::SetShape(shape) => edit_light(s, cx, move |light| {
                light.shape = shape;
                match shape {
                    AreaShape::Rectangle => "Rectangular area light".into(),
                    _ => "Round area light".into(),
                }
            }),
            LightCommand::UseTemperature(true) => edit_light(s, cx, |light| {
                let kelvin = light
                    .temperature
                    .unwrap_or_else(|| closest_kelvin(light.color));
                light.temperature = Some(kelvin);
                light.color = kelvin_to_rgb(kelvin);
                format!("Color temperature {}", with_unit(kelvin, 0, "K"))
            }),
            LightCommand::UseTemperature(false) => edit_light(s, cx, |light| {
                light.temperature = None;
                "Color set as RGB".into()
            }),
        }
    }
}

fn command(command: LightCommand) -> Command {
    Command::Prop(PropCommand::Light(command))
}

/// The palette's command for adding a light of `kind`.
pub(crate) fn add_command(kind: LightKind) -> Command {
    command(LightCommand::Add(kind))
}

/// The palette's command for adding a three-point rig.
pub(crate) fn rig_command() -> Command {
    command(LightCommand::AddRig)
}

/// Change the selected light as one undo step.
fn edit_light(s: &mut Studio, cx: &mut Context<Studio>, edit: impl FnOnce(&mut Light) -> String) {
    let Some(id) = s.selected else {
        return;
    };
    s.edit_look(
        |scene| {
            let light = light_mut(scene, id).ok_or("Select a light first")?;
            Ok(edit(light))
        },
        cx,
    );
}

/// What new lights point at: the selected meshes, else everything visible,
/// else the view's target, and the direction from there to the camera.
pub(crate) struct Subject {
    pub center: Vec3,
    pub radius: f32,
    pub view: Vec3,
}

fn subject(s: &Studio) -> Subject {
    let camera = s.scene.camera;
    let visible = s
        .scene
        .objects
        .iter()
        .map(|object| object.id)
        .filter(|id| s.scene.is_effectively_visible(*id));
    let (center, radius) = mesh_frame(&s.scene, s.selected_ids().into_iter())
        .or_else(|| mesh_frame(&s.scene, visible))
        .unwrap_or((camera.target, 1.0));
    let view = (camera.position() - center)
        .try_normalize()
        .unwrap_or(Vec3::Z);
    Subject {
        center,
        radius: radius.max(0.25),
        view,
    }
}

/// Center and radius around the meshes among `ids`, or `None` if there are
/// none (lights and empties have no bounds of their own).
fn mesh_frame(scene: &Scene, ids: impl Iterator<Item = u64>) -> Option<(Vec3, f32)> {
    let bounds: Vec<_> = ids.filter_map(|id| scene.bounds(id)).collect();
    let low = bounds
        .iter()
        .map(|(center, radius)| *center - Vec3::splat(*radius))
        .reduce(Vec3::min)?;
    let high = bounds
        .iter()
        .map(|(center, radius)| *center + Vec3::splat(*radius))
        .reduce(Vec3::max)?;
    Some(((low + high) * 0.5, (high - low).length() * 0.5))
}

/// A new light of `kind`, placed up and to the camera's left of the subject
/// (where a key light goes) and aimed at it, sized and powered so it gives
/// the subject about `TARGET_IRRADIANCE`.
pub(crate) fn new_light(kind: LightKind, subject: &Subject) -> (&'static str, Light, Transform) {
    let mut front = Vec3::new(subject.view.x, 0., subject.view.z);
    if front.length_squared() < 1e-8 {
        front = Vec3::Z;
    }
    let front = front.normalize();
    let elevation = if kind == LightKind::Sun { 55f32 } else { 45f32 }.to_radians();
    let horizontal = Quat::from_rotation_y(35f32.to_radians()) * front;
    let direction = horizontal * elevation.cos() + Vec3::Y * elevation.sin();
    let distance = (subject.radius * 3.).max(2.);
    let position = subject.center + direction * distance;
    let transform = Transform {
        translation: position,
        rotation: aim_rotation(subject.center - position),
        scale: Vec3::ONE,
    };
    let round = |watts: f32| (watts / 10.).round().max(1.) * 10.;
    let d2 = distance * distance;
    let (name, light) = match kind {
        LightKind::Point => (
            "Point light",
            Light {
                kind,
                // A point light of power P lights a surface at distance d
                // with P / (4 pi d^2).
                energy: round(TARGET_IRRADIANCE * 4. * std::f32::consts::PI * d2),
                radius: (subject.radius * 0.1).clamp(0.05, 0.5),
                ..Light::default()
            },
        ),
        LightKind::Spot => {
            // A cone that just covers the subject, never narrower than 30°.
            let half = (subject.radius * 1.4 / distance).atan();
            (
                "Spot light",
                Light {
                    kind,
                    energy: round(TARGET_IRRADIANCE * 4. * std::f32::consts::PI * d2),
                    radius: (subject.radius * 0.05).clamp(0.02, 0.25),
                    spot_angle: (half * 2.).clamp(30f32.to_radians(), 120f32.to_radians()),
                    ..Light::default()
                },
            )
        }
        LightKind::Sun => (
            "Sun",
            Light {
                kind,
                energy: TARGET_IRRADIANCE,
                ..Light::default()
            },
        ),
        _ => {
            let size = (subject.radius * 1.2).max(0.5);
            (
                "Area light",
                Light {
                    kind: LightKind::Area,
                    // A small Lambertian panel gives about P / (pi d^2).
                    energy: round(TARGET_IRRADIANCE * std::f32::consts::PI * d2),
                    width: size,
                    height: size,
                    ..Light::default()
                },
            )
        }
    };
    (name, light, transform)
}

/// Add `lights` as one undo step, in a new collection when one is named,
/// and select them with the first active.
fn add_lights(
    s: &mut Studio,
    lights: &[(&'static str, Light, Transform)],
    collection: Option<&'static str>,
    cx: &mut Context<Studio>,
) {
    let mut added = Vec::new();
    s.edit_scene(
        |scene| {
            added = insert_lights(scene, lights, collection)?;
            Ok(match lights {
                [(name, ..)] => format!("Added {}", name.to_lowercase()),
                _ => format!("Added {} lights", lights.len()),
            })
        },
        cx,
    );
    if added.iter().all(|id| s.scene.object(*id).is_some()) && !added.is_empty() {
        let active = added.first().copied();
        s.select_objects(added.into_iter().collect(), active);
        s.invalidate(false, cx);
    }
}

/// Add lights to `scene`, returning their ids.
pub(crate) fn insert_lights(
    scene: &mut Scene,
    lights: &[(&'static str, Light, Transform)],
    collection: Option<&'static str>,
) -> Result<Vec<u64>, String> {
    let collection = collection
        .map(|name| scene.add_collection(name, None))
        .transpose()
        .map_err(|error| error.to_string())?;
    let mut ids = Vec::new();
    for (name, light, transform) in lights {
        let id = scene
            .add_light(*name, light.clone())
            .map_err(|error| error.to_string())?;
        let object = scene.object_mut(id).ok_or("The new light is missing")?;
        object.transform = *transform;
        if let Some(collection) = collection {
            object.collections = vec![collection];
        }
        ids.push(id);
    }
    Ok(ids)
}

#[derive(Default)]
pub(crate) struct LightUi {
    pub collapsed: bool,
}

/// Display colour of a light, as 0xRRGGBB.
pub(crate) fn display_rgb(light: &Light) -> u32 {
    super::color_picker::pack(super::color_picker::to_srgb(light.color))
}

/// The outliner glyph's colour for a light: its own colour when that reads
/// against the panel, else the theme's light ink.
pub(crate) fn glyph_ink(t: Colors, light: &Light) -> u32 {
    let rgb = display_rgb(light);
    let channel = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.;
    let (r, g, b) = (channel(16), channel(8), channel(0));
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let chroma = r.max(g).max(b) - r.min(g).min(b);
    let legible = if t.dark { luma > 0.35 } else { luma < 0.75 };
    if legible && chroma > 0.12 {
        rgb
    } else {
        t.warning
    }
}

/// Power summary shown after a light's name in the outliner.
pub(crate) fn outliner_summary(t: Colors, object: &Object, visible: bool) -> Option<Div> {
    let light = object_light(object)?;
    Some(
        div()
            .flex_shrink_0()
            .text_size(px(TEXT_SM))
            .text_color(rgb(t.text_faint))
            .when(!visible, |d| d.opacity(0.6))
            .tabular()
            .child(power_label(light)),
    )
}

fn color_row(t: Colors, s: &Studio, light: &Light, cx: &mut Context<Studio>) -> Div {
    let temperature = light.temperature.is_some();
    let swatch = div()
        .size(px(14.))
        .flex_shrink_0()
        .rounded(px(R_XS))
        .bg(rgb(display_rgb(light)))
        .border_1()
        .border_color(gpui::rgba(if t.dark { 0xffffff26 } else { 0x00000026 }));
    let label = row()
        .w(px(LABEL_W))
        .flex_shrink_0()
        .gap(px(SP_1_5))
        .text_color(rgb(t.text_muted))
        .child("Color")
        .child(swatch);
    let mode = segmented(t).flex_1().children([false, true].map(|kelvin| {
        let command = command(LightCommand::UseTemperature(kelvin));
        on_command(
            segment(
                t,
                SharedString::from(format!("light-color-mode-{kelvin}")),
                temperature == kelvin,
                20.,
            )
            .flex_1()
            .child(if kelvin { "Temperature" } else { "RGB" })
            .tooltip(command_tip(t, command)),
            command,
            cx,
        )
    }));
    // A black body is set by its temperature; any other colour by the
    // shared picker, which clears the temperature when it writes.
    let values = if temperature {
        numeric_row(
            t,
            s,
            "light-temperature",
            "Temperature",
            "",
            field(LightProp::Temperature),
            cx,
        )
    } else {
        super::color_picker::color_row(t, s, "", super::color_picker::ColorTarget::Light, cx)
            .unwrap_or_else(div)
    };
    col()
        .gap(px(SP_1))
        .child(
            row()
                .min_h(px(ROW_H))
                .gap(px(SP_2))
                .child(label)
                .child(mode),
        )
        .child(values)
}

fn choices<T: Copy + PartialEq + 'static>(
    t: Colors,
    id: &'static str,
    options: &[T],
    current: T,
    label: impl Fn(T) -> &'static str,
    to_command: impl Fn(T) -> LightCommand,
    cx: &mut Context<Studio>,
) -> Div {
    segmented(t)
        .flex_1()
        .children(options.iter().enumerate().map(|(index, option)| {
            let command = command(to_command(*option));
            on_command(
                segment(
                    t,
                    SharedString::from(format!("{id}-{index}")),
                    current == *option,
                    20.,
                )
                .flex_1()
                .child(label(*option))
                .tooltip(command_tip(t, command)),
                command,
                cx,
            )
        }))
}

fn prop_row(
    t: Colors,
    s: &Studio,
    id: &'static str,
    label: &'static str,
    prop: LightProp,
    cx: &mut Context<Studio>,
) -> Div {
    numeric_row(t, s, id, label, "", field(prop), cx)
}

/// The Light section, when the selection is a light.
pub(crate) fn section(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    let (_, light) = selected_light(s)?;
    let light = light.clone();
    let summary = format!("{} · {}", light_kind_label(light.kind), power_label(&light));
    Some(disclosure(
        t,
        Disclosure {
            id: "light",
            title: "Light",
            detail: Some(summary.into()),
            open: !s.panels.props.light.collapsed,
            dimmed: light.energy <= 0.,
        },
        |s| s.panels.props.light.collapsed = !s.panels.props.light.collapsed,
        |cx| {
            let kind = light.kind;
            col()
                .child(property_row(
                    t,
                    "Type",
                    choices(
                        t,
                        "light-kind",
                        &KINDS,
                        kind,
                        light_kind_label,
                        LightCommand::SetKind,
                        cx,
                    ),
                ))
                .child(color_row(t, s, &light, cx))
                .when(shown(LightProp::Power, &light), |d| {
                    d.child(prop_row(t, s, "light-power", "Power", LightProp::Power, cx))
                })
                .when(shown(LightProp::Strength, &light), |d| {
                    d.child(prop_row(
                        t,
                        s,
                        "light-strength",
                        "Strength",
                        LightProp::Strength,
                        cx,
                    ))
                })
                .when(shown(LightProp::Radius, &light), |d| {
                    d.child(prop_row(
                        t,
                        s,
                        "light-radius",
                        "Radius",
                        LightProp::Radius,
                        cx,
                    ))
                })
                .when(kind == LightKind::Spot, |d| {
                    d.child(prop_row(
                        t,
                        s,
                        "light-spot-angle",
                        "Spot size",
                        LightProp::SpotAngle,
                        cx,
                    ))
                    .child(prop_row(
                        t,
                        s,
                        "light-spot-blend",
                        "Blend",
                        LightProp::SpotBlend,
                        cx,
                    ))
                })
                .when(kind == LightKind::Area, |d| {
                    d.child(property_row(
                        t,
                        "Shape",
                        choices(
                            t,
                            "light-shape",
                            &[AreaShape::Rectangle, AreaShape::Disk],
                            light.shape,
                            |shape| match shape {
                                AreaShape::Rectangle => "Rectangle",
                                _ => "Disk",
                            },
                            LightCommand::SetShape,
                            cx,
                        ),
                    ))
                    .child(prop_row(t, s, "light-width", "Width", LightProp::Width, cx))
                    .child(prop_row(
                        t,
                        s,
                        "light-height",
                        "Height",
                        LightProp::Height,
                        cx,
                    ))
                })
                .when(kind == LightKind::Sun, |d| {
                    d.child(prop_row(
                        t,
                        s,
                        "light-sun-angle",
                        "Angle",
                        LightProp::SunAngle,
                        cx,
                    ))
                })
        },
        cx,
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        LightKind, LightProp, Scene, Subject, Vec3, apply, closest_kelvin, insert_lights,
        new_light, shown,
    };
    use supersolid_core::lighting::{kelvin_to_rgb, three_point_rig};
    use supersolid_core::{History, Light};

    #[test]
    fn light_values_read_and_parse_with_units() {
        assert_eq!(LightProp::Power.format(300.), "300 W");
        assert_eq!(LightProp::Strength.format(3.), "3 W/m²");
        assert_eq!(LightProp::Temperature.format(5600.4), "5600 K");
        assert_eq!(LightProp::SpotAngle.format(45.), "45°");
        assert_eq!(LightProp::SpotBlend.format(15.), "15%");
        assert_eq!(LightProp::Width.format(3.2), "3.2 m");
        assert_eq!(LightProp::Power.parse("300 W"), Some(300.));
        assert_eq!(LightProp::Power.parse("2*150"), Some(300.));
        assert_eq!(LightProp::Strength.parse("3 W/m²"), Some(3.));
        assert_eq!(LightProp::Temperature.parse("5600K"), Some(5600.));
        assert_eq!(LightProp::SpotAngle.parse("45°"), Some(45.));
        assert_eq!(LightProp::SpotBlend.parse("15 %"), Some(15.));
        let width = LightProp::Width.parse("320cm").unwrap();
        assert!((width - 3.2).abs() < 1e-5, "{width}");
        assert_eq!(LightProp::Height.parse("2.5"), Some(2.5));
    }

    #[test]
    fn temperature_writes_the_colour_and_rgb_edits_clear_it() {
        let mut light = Light::default();
        apply(&mut light, LightProp::Temperature, 3200.);
        assert_eq!(light.temperature, Some(3200.));
        assert_eq!(light.color, kelvin_to_rgb(3200.));
        assert!(light.color.x > light.color.z, "warm light is red-heavy");
        assert!(shown(LightProp::Temperature, &light));
        // Out of range temperatures clamp to the supported black bodies.
        apply(&mut light, LightProp::Temperature, 50.);
        assert_eq!(light.temperature, Some(1000.));
        // The closest black body round-trips a temperature's colour.
        let kelvin = closest_kelvin(kelvin_to_rgb(4800.));
        assert!((kelvin - 4800.).abs() < 120., "{kelvin}");
    }

    /// The search skips most temperatures, and must not settle for a dip
    /// beside the real minimum, also for colors no temperature has.
    #[test]
    fn the_closest_temperature_is_the_closest_of_all() {
        for color in [
            kelvin_to_rgb(1000.),
            kelvin_to_rgb(2700.),
            kelvin_to_rgb(39000.),
            Vec3::new(1., 0.5, 0.3),
            Vec3::new(0.4, 0.5, 1.),
            Vec3::new(0.2, 1., 0.2),
            Vec3::new(1., 0., 1.),
            Vec3::ONE,
        ] {
            let target = color / color.max_element();
            let distance = |kelvin: f32| (kelvin_to_rgb(kelvin) - target).length();
            let found = distance(closest_kelvin(color));
            let best = (25..=1000)
                .map(|mired| distance(1.0e6 / mired as f32))
                .fold(f32::MAX, f32::min);
            assert!(found < best + 0.01, "{color}: {found} against {best}");
        }
    }

    #[test]
    fn display_units_store_as_radians_and_fractions() {
        let mut light = Light::default();
        apply(&mut light, LightProp::SpotAngle, 60.);
        assert!((light.spot_angle - 60f32.to_radians()).abs() < 1e-6);
        apply(&mut light, LightProp::SpotBlend, 25.);
        assert!((light.spot_blend - 0.25).abs() < 1e-6);
        apply(&mut light, LightProp::SpotBlend, 250.);
        assert_eq!(light.spot_blend, 1.);
        apply(&mut light, LightProp::Power, -5.);
        assert_eq!(light.energy, 0.);
    }

    #[test]
    fn controls_follow_the_light_type() {
        let mut light = Light::default();
        for kind in super::KINDS {
            light.kind = kind;
            assert_eq!(shown(LightProp::Power, &light), kind != LightKind::Sun);
            assert_eq!(shown(LightProp::Strength, &light), kind == LightKind::Sun);
            assert_eq!(shown(LightProp::Width, &light), kind == LightKind::Area);
            assert_eq!(shown(LightProp::SpotBlend, &light), kind == LightKind::Spot);
        }
    }

    #[test]
    fn new_lights_aim_at_the_subject_and_light_it_evenly() {
        let subject = Subject {
            center: Vec3::new(0., 1., 0.),
            radius: 1.,
            view: Vec3::new(0., 0.3, 1.),
        };
        for kind in super::KINDS {
            let (_, light, transform) = new_light(kind, &subject);
            let mut scene = Scene::default();
            scene.add_light("Test", light.clone()).unwrap();
            let shine = supersolid_core::lighting::shine_direction(&transform);
            let to_subject = (subject.center - transform.translation).normalize();
            assert!(
                shine.dot(to_subject) > 0.999,
                "{kind:?} aims at the subject"
            );
            assert!(
                transform.translation.y > subject.center.y,
                "{kind:?} is above"
            );
            let distance = transform.translation.distance(subject.center);
            let irradiance = match kind {
                LightKind::Sun => light.energy,
                LightKind::Area => light.energy / (std::f32::consts::PI * distance * distance),
                _ => light.energy / (4. * std::f32::consts::PI * distance * distance),
            };
            assert!((irradiance - 3.).abs() < 0.2, "{kind:?}: {irradiance}");
        }
    }

    #[test]
    fn the_three_point_rig_is_one_undo_step_in_its_own_collection() {
        let mut scene = Scene::default();
        let mut history = History::default();
        let before = scene.clone();
        let rig = three_point_rig(Vec3::ZERO, 1., Vec3::Z)
            .map(|light| (light.name, light.light, light.transform));
        history.checkpoint(&scene);
        let ids = insert_lights(&mut scene, &rig, Some("Light rig")).unwrap();
        scene.validate().unwrap();
        assert_eq!(ids.len(), 3);
        let collection = scene.object(ids[0]).unwrap().collections[0];
        assert_eq!(scene.collection(collection).unwrap().name, "Light rig");
        for (id, (name, _, transform)) in ids.iter().zip(&rig) {
            let object = scene.object(*id).unwrap();
            assert_eq!(object.name, *name);
            assert_eq!(object.transform, *transform);
            assert_eq!(object.collections, vec![collection]);
        }
        assert!(history.undo(&mut scene));
        assert_eq!(scene, before);
    }

    #[test]
    fn every_light_value_can_be_keyed() {
        let mut scene = Scene::empty();
        let id = scene.add_light("Lamp", Light::default()).unwrap();
        for field in super::GROUP {
            let channel = crate::anim::field_group(*field).unwrap();
            let found = supersolid_core::animation::resolve_channels(&scene, id, channel);
            assert_eq!(found.unwrap(), crate::anim::field_channels(*field));
        }
    }
}
