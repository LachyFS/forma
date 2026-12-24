//! The Material page: the selected object's OpenPBR material, in the order a
//! surface is built up. A live preview ball and the preset gallery lead,
//! then the essentials every surface has, then each optional lobe (coat,
//! fuzz, transmission, subsurface, thin film, emission) and geometry. A lobe
//! at weight 0 sits collapsed and dimmed; its switch turns it on without
//! opening it first, and it opens once its weight is above 0 unless it was
//! closed by hand.
use super::assets::{Icon, icon};
use super::color_picker::{ColorTarget, MaterialColor, color_row};
use super::components::*;
use super::material_preview::{MaterialPreviews, PreviewSize};
use super::material_slots::slot_material_mut;
use super::prop_section::{Disclosure, disclosure};
use super::tokens::*;
use crate::app::{Command, Field, Studio};
use crate::material_editor::{SurfaceDriver, surface_driver};
use crate::props::{Prop, PropCommand, parse_with_units, with_unit};
use crate::theme::Colors;
use crate::ui::commands::CommandInfo;
use gpui::{prelude::*, *};
use supersolid_core::{Material, MaterialPreset, ShaderKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaterialProp {
    Metalness,
    Roughness,
    Anisotropy,
    Ior,
    Specular,
    CoatWeight,
    CoatRoughness,
    CoatIor,
    CoatDarkening,
    FuzzWeight,
    FuzzRoughness,
    TransmissionWeight,
    TransmissionDepth,
    Dispersion,
    AbbeNumber,
    SubsurfaceWeight,
    SubsurfaceRadius,
    SubsurfaceAnisotropy,
    ThinFilmWeight,
    ThinFilmThickness,
    ThinFilmIor,
    EmissionLuminance,
    Opacity,
    TangentRotation,
}

/// How a property reads, types and drags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// 0..1 amounts: weights, roughness, metalness.
    Unit,
    /// -1..1 scattering anisotropy.
    Signed,
    /// Index of refraction.
    Ior,
    /// A length in metres, shown in mm below a metre.
    Distance,
    /// Film thickness, stored in µm and shown in nm.
    Nanometres,
    /// 0..1 shown as a percentage.
    Percent,
    /// Radians shown in degrees.
    Degrees,
    /// Unbounded positive values: emission, Abbe number.
    Amount,
}

const fn field(prop: MaterialProp) -> Field {
    Field::Prop(Prop::Material(prop))
}

use MaterialProp as P;

const ESSENTIALS: &[Field] = &[
    field(P::Metalness),
    field(P::Roughness),
    field(P::Anisotropy),
    field(P::Ior),
    field(P::Specular),
];
const COAT: &[Field] = &[
    field(P::CoatWeight),
    field(P::CoatRoughness),
    field(P::CoatIor),
    field(P::CoatDarkening),
];
const FUZZ: &[Field] = &[field(P::FuzzWeight), field(P::FuzzRoughness)];
const TRANSMISSION: &[Field] = &[
    field(P::TransmissionWeight),
    field(P::TransmissionDepth),
    field(P::Dispersion),
    field(P::AbbeNumber),
];
const SUBSURFACE: &[Field] = &[
    field(P::SubsurfaceWeight),
    field(P::SubsurfaceRadius),
    field(P::SubsurfaceAnisotropy),
];
const THIN_FILM: &[Field] = &[
    field(P::ThinFilmWeight),
    field(P::ThinFilmThickness),
    field(P::ThinFilmIor),
];
const EMISSION: &[Field] = &[field(P::EmissionLuminance)];
const GEOMETRY: &[Field] = &[field(P::Opacity), field(P::TangentRotation)];

fn material(s: &Studio) -> Option<&Material> {
    s.active_material()
}

impl MaterialProp {
    fn kind(self) -> Kind {
        match self {
            P::Ior | P::CoatIor | P::ThinFilmIor => Kind::Ior,
            P::SubsurfaceAnisotropy => Kind::Signed,
            P::TransmissionDepth | P::SubsurfaceRadius => Kind::Distance,
            P::ThinFilmThickness => Kind::Nanometres,
            P::Opacity => Kind::Percent,
            P::TangentRotation => Kind::Degrees,
            P::EmissionLuminance | P::AbbeNumber => Kind::Amount,
            _ => Kind::Unit,
        }
    }

    fn label(self) -> &'static str {
        match self {
            P::Metalness => "Metalness",
            P::Roughness | P::CoatRoughness | P::FuzzRoughness => "Roughness",
            P::Anisotropy => "Anisotropy",
            P::Ior | P::CoatIor | P::ThinFilmIor => "IOR",
            P::Specular => "Specular",
            P::CoatWeight
            | P::FuzzWeight
            | P::TransmissionWeight
            | P::SubsurfaceWeight
            | P::ThinFilmWeight => "Weight",
            P::CoatDarkening => "Darkening",
            P::TransmissionDepth => "Depth",
            P::Dispersion => "Dispersion",
            P::AbbeNumber => "Abbe number",
            P::SubsurfaceRadius => "Radius",
            P::SubsurfaceAnisotropy => "Anisotropy",
            P::ThinFilmThickness => "Thickness",
            P::EmissionLuminance => "Strength",
            P::Opacity => "Opacity",
            P::TangentRotation => "Tangent angle",
        }
    }

    fn id(self) -> &'static str {
        match self {
            P::Metalness => "material-metalness",
            P::Roughness => "material-roughness",
            P::Anisotropy => "material-anisotropy",
            P::Ior => "material-ior",
            P::Specular => "material-specular",
            P::CoatWeight => "material-coat-weight",
            P::CoatRoughness => "material-coat-roughness",
            P::CoatIor => "material-coat-ior",
            P::CoatDarkening => "material-coat-darkening",
            P::FuzzWeight => "material-fuzz-weight",
            P::FuzzRoughness => "material-fuzz-roughness",
            P::TransmissionWeight => "material-transmission-weight",
            P::TransmissionDepth => "material-transmission-depth",
            P::Dispersion => "material-dispersion",
            P::AbbeNumber => "material-abbe",
            P::SubsurfaceWeight => "material-subsurface-weight",
            P::SubsurfaceRadius => "material-subsurface-radius",
            P::SubsurfaceAnisotropy => "material-subsurface-anisotropy",
            P::ThinFilmWeight => "material-thin-film-weight",
            P::ThinFilmThickness => "material-thin-film-thickness",
            P::ThinFilmIor => "material-thin-film-ior",
            P::EmissionLuminance => "material-emission",
            P::Opacity => "material-opacity",
            P::TangentRotation => "material-tangent",
        }
    }

    /// The animation channel: the stored field, in its stored unit.
    pub(crate) fn channel(self) -> &'static str {
        match self {
            P::Metalness => "material.base_metalness",
            P::Roughness => "material.specular_roughness",
            P::Anisotropy => "material.specular_roughness_anisotropy",
            P::Ior => "material.specular_ior",
            P::Specular => "material.specular_weight",
            P::CoatWeight => "material.coat_weight",
            P::CoatRoughness => "material.coat_roughness",
            P::CoatIor => "material.coat_ior",
            P::CoatDarkening => "material.coat_darkening",
            P::FuzzWeight => "material.fuzz_weight",
            P::FuzzRoughness => "material.fuzz_roughness",
            P::TransmissionWeight => "material.transmission_weight",
            P::TransmissionDepth => "material.transmission_depth",
            P::Dispersion => "material.transmission_dispersion_scale",
            P::AbbeNumber => "material.transmission_dispersion_abbe_number",
            P::SubsurfaceWeight => "material.subsurface_weight",
            P::SubsurfaceRadius => "material.subsurface_radius",
            P::SubsurfaceAnisotropy => "material.subsurface_scatter_anisotropy",
            P::ThinFilmWeight => "material.thin_film_weight",
            P::ThinFilmThickness => "material.thin_film_thickness",
            P::ThinFilmIor => "material.thin_film_ior",
            P::EmissionLuminance => "material.emission_luminance",
            P::Opacity => "material.geometry_opacity",
            P::TangentRotation => "material.geometry_tangent_rotation",
        }
    }

    /// The lobe whose section holds this property, or `None` for essentials.
    fn lobe(self) -> Option<Lobe> {
        Some(match self {
            P::Metalness | P::Roughness | P::Anisotropy | P::Ior | P::Specular => return None,
            P::CoatWeight | P::CoatRoughness | P::CoatIor | P::CoatDarkening => Lobe::Coat,
            P::FuzzWeight | P::FuzzRoughness => Lobe::Fuzz,
            P::TransmissionWeight | P::TransmissionDepth | P::Dispersion | P::AbbeNumber => {
                Lobe::Transmission
            }
            P::SubsurfaceWeight | P::SubsurfaceRadius | P::SubsurfaceAnisotropy => Lobe::Subsurface,
            P::ThinFilmWeight | P::ThinFilmThickness | P::ThinFilmIor => Lobe::ThinFilm,
            P::EmissionLuminance => Lobe::Emission,
            P::Opacity | P::TangentRotation => Lobe::Geometry,
        })
    }

    /// The stored value, in display units.
    fn read(self, m: &Material) -> f32 {
        match self {
            P::Metalness => m.base_metalness,
            P::Roughness => m.specular_roughness,
            P::Anisotropy => m.specular_roughness_anisotropy,
            P::Ior => m.specular_ior,
            P::Specular => m.specular_weight,
            P::CoatWeight => m.coat_weight,
            P::CoatRoughness => m.coat_roughness,
            P::CoatIor => m.coat_ior,
            P::CoatDarkening => m.coat_darkening,
            P::FuzzWeight => m.fuzz_weight,
            P::FuzzRoughness => m.fuzz_roughness,
            P::TransmissionWeight => m.transmission_weight,
            P::TransmissionDepth => m.transmission_depth,
            P::Dispersion => m.transmission_dispersion_scale,
            P::AbbeNumber => m.transmission_dispersion_abbe_number,
            P::SubsurfaceWeight => m.subsurface_weight,
            P::SubsurfaceRadius => m.subsurface_radius,
            P::SubsurfaceAnisotropy => m.subsurface_scatter_anisotropy,
            P::ThinFilmWeight => m.thin_film_weight,
            P::ThinFilmThickness => m.thin_film_thickness * 1000.,
            P::ThinFilmIor => m.thin_film_ior,
            P::EmissionLuminance => m.emission_luminance,
            P::Opacity => m.geometry_opacity * 100.,
            P::TangentRotation => m.geometry_tangent_rotation.to_degrees(),
        }
    }

    /// Store a display-unit value, clamped to the range `Material::validate`
    /// accepts.
    fn write(self, m: &mut Material, value: f32) {
        let unit = value.clamp(0., 1.);
        let signed = value.clamp(-1., 1.);
        match self {
            P::Metalness => m.base_metalness = unit,
            P::Roughness => m.specular_roughness = unit,
            P::Anisotropy => m.specular_roughness_anisotropy = unit,
            P::Ior => m.specular_ior = value.clamp(1.01, 3.),
            P::Specular => m.specular_weight = unit,
            P::CoatWeight => m.coat_weight = unit,
            P::CoatRoughness => m.coat_roughness = unit,
            P::CoatIor => m.coat_ior = value.clamp(1.01, 3.),
            P::CoatDarkening => m.coat_darkening = unit,
            P::FuzzWeight => m.fuzz_weight = unit,
            P::FuzzRoughness => m.fuzz_roughness = unit,
            P::TransmissionWeight => m.transmission_weight = unit,
            P::TransmissionDepth => m.transmission_depth = value.clamp(0., 1.0e6),
            P::Dispersion => m.transmission_dispersion_scale = unit,
            P::AbbeNumber => m.transmission_dispersion_abbe_number = value.clamp(1., 1000.),
            P::SubsurfaceWeight => m.subsurface_weight = unit,
            P::SubsurfaceRadius => m.subsurface_radius = value.clamp(0., 1.0e6),
            P::SubsurfaceAnisotropy => m.subsurface_scatter_anisotropy = signed,
            P::ThinFilmWeight => m.thin_film_weight = unit,
            P::ThinFilmThickness => m.thin_film_thickness = (value / 1000.).clamp(0., 5.),
            P::ThinFilmIor => m.thin_film_ior = value.clamp(1., 3.),
            P::EmissionLuminance => {
                m.emission_luminance = value.clamp(0., supersolid_core::MAX_EMISSION_LUMINANCE)
            }
            P::Opacity => m.geometry_opacity = (value / 100.).clamp(0., 1.),
            P::TangentRotation => {
                m.geometry_tangent_rotation = value.clamp(-360., 360.).to_radians()
            }
        }
    }

    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        material(s).map(|m| self.read(m))
    }

    /// The range the field's fill spans, for bounded values.
    pub(crate) fn fill_range(self) -> Option<(f32, f32)> {
        match self.kind() {
            Kind::Unit => Some((0., 1.)),
            Kind::Signed => Some((-1., 1.)),
            Kind::Percent => Some((0., 100.)),
            Kind::Ior => Some((1., 3.)),
            _ => None,
        }
    }

    pub(crate) fn format(self, value: f32) -> String {
        match self.kind() {
            Kind::Unit | Kind::Signed | Kind::Ior => with_unit(value, 3, ""),
            Kind::Distance if value.abs() < 1. => with_unit(value * 1000., 2, "mm"),
            Kind::Distance => with_unit(value, 3, "m"),
            Kind::Nanometres => with_unit(value, 0, "nm"),
            Kind::Percent => with_unit(value, 1, "%"),
            Kind::Degrees => with_unit(value, 1, "°"),
            Kind::Amount => with_unit(value, 2, ""),
        }
    }

    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        match self.kind() {
            // Bare numbers are metres, as in every other distance field.
            Kind::Distance => crate::transform::distance_value(text),
            Kind::Nanometres => parse_with_units(text, &["nm"]).or_else(|| {
                parse_with_units(text, &["µm", "um"])
                    .filter(|_| {
                        let lower = text.trim().to_lowercase();
                        lower.ends_with("µm") || lower.ends_with("um")
                    })
                    .map(|micrometres| micrometres * 1000.)
            }),
            Kind::Percent => parse_with_units(text, &["%"]),
            Kind::Degrees => parse_with_units(text, &["°", "deg"])
                .or_else(|| crate::transform::angle_value(text).map(f32::to_degrees)),
            _ => parse_with_units(text, &[]),
        }
    }

    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        let id = s.selected.ok_or("Select an object first")?;
        let slot = s.active_slot();
        let m = slot_material_mut(&mut s.scene, id, slot).ok_or("The selection has no material")?;
        self.write(m, value);
        m.validate().map_err(|error| error.to_string())
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        match self.kind() {
            Kind::Unit | Kind::Signed | Kind::Ior => (0.005, 3),
            Kind::Distance => (0.0005, 4),
            Kind::Nanometres => (2., 0),
            Kind::Percent => (0.5, 1),
            Kind::Degrees => (0.5, 1),
            Kind::Amount => (0.05, 2),
        }
    }

    /// Whether the property's section, once open, has a row for it.
    fn shown(self, m: &Material) -> bool {
        self != P::AbbeNumber || m.transmission_dispersion_scale > 0.
    }

    /// Tab reaches a property only while its section is open.
    pub(crate) fn available(self, s: &Studio) -> bool {
        let Some(m) = material(s) else {
            return false;
        };
        match self.lobe() {
            None => !s.panels.props.material.essentials_collapsed,
            Some(lobe) => self.shown(m) && s.panels.props.material.lobe_open(s.selected, lobe, m),
        }
    }

    pub(crate) fn group(self) -> &'static [Field] {
        match self.lobe() {
            None => ESSENTIALS,
            Some(Lobe::Coat) => COAT,
            Some(Lobe::Fuzz) => FUZZ,
            Some(Lobe::Transmission) => TRANSMISSION,
            Some(Lobe::Subsurface) => SUBSURFACE,
            Some(Lobe::ThinFilm) => THIN_FILM,
            Some(Lobe::Emission) => EMISSION,
            Some(Lobe::Geometry) => GEOMETRY,
        }
    }

    pub(crate) fn hint(self) -> &'static str {
        match self.kind() {
            Kind::Distance => crate::apply_hint!("Distance · m / cm / mm / in"),
            Kind::Nanometres => crate::apply_hint!("Film thickness in nanometres, or µm"),
            Kind::Percent => crate::apply_hint!("Percent"),
            Kind::Degrees => crate::apply_hint!("Angle · Degrees by default"),
            Kind::Amount if self == P::EmissionLuminance => {
                crate::apply_hint!(
                    "Emission strength · 1 glows at the emission color's own brightness"
                )
            }
            _ => crate::apply_hint!("Arithmetic supported: (2+3)/4"),
        }
    }
}

/// An optional part of the OpenPBR stack, with its own section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lobe {
    Coat,
    Fuzz,
    Transmission,
    Subsurface,
    ThinFilm,
    Emission,
    Geometry,
}

const LOBES: [Lobe; 7] = [
    Lobe::Coat,
    Lobe::Fuzz,
    Lobe::Transmission,
    Lobe::Subsurface,
    Lobe::ThinFilm,
    Lobe::Emission,
    Lobe::Geometry,
];

impl Lobe {
    fn title(self) -> &'static str {
        match self {
            Lobe::Coat => "Coat",
            Lobe::Fuzz => "Fuzz",
            Lobe::Transmission => "Transmission",
            Lobe::Subsurface => "Subsurface",
            Lobe::ThinFilm => "Thin film",
            Lobe::Emission => "Emission",
            Lobe::Geometry => "Geometry",
        }
    }

    /// The property that turns the lobe on; geometry has none.
    fn weight(self) -> Option<MaterialProp> {
        Some(match self {
            Lobe::Coat => P::CoatWeight,
            Lobe::Fuzz => P::FuzzWeight,
            Lobe::Transmission => P::TransmissionWeight,
            Lobe::Subsurface => P::SubsurfaceWeight,
            Lobe::ThinFilm => P::ThinFilmWeight,
            Lobe::Emission => P::EmissionLuminance,
            Lobe::Geometry => return None,
        })
    }

    /// Whether the lobe changes the surface at all.
    fn active(self, m: &Material) -> bool {
        match self.weight() {
            Some(weight) => weight.read(m) > 0.,
            None => {
                m.geometry_opacity < 1.
                    || m.geometry_thin_walled
                    || m.geometry_tangent_rotation != 0.
            }
        }
    }

    /// The value a lobe takes when switched on from 0.
    fn on_value(self) -> f32 {
        1.
    }

    fn summary(self, m: &Material) -> String {
        match self {
            Lobe::Geometry => {
                let mut parts = Vec::new();
                if m.geometry_opacity < 1. {
                    parts.push(format!("{}% opaque", (m.geometry_opacity * 100.).round()));
                }
                if m.geometry_thin_walled {
                    parts.push("Thin walled".into());
                }
                if parts.is_empty() {
                    "Solid".into()
                } else {
                    parts.join(" · ")
                }
            }
            Lobe::ThinFilm if self.active(m) => {
                P::ThinFilmThickness.format(P::ThinFilmThickness.read(m))
            }
            _ => match self.weight() {
                Some(weight) if self.active(m) => weight.format(weight.read(m)),
                _ => "Off".into(),
            },
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Whether a lobe section shows its rows: the user's own choice when they
/// made one for this selection, otherwise open exactly while it is active.
pub(crate) fn lobe_open(active: bool, chosen: Option<bool>) -> bool {
    chosen.unwrap_or(active)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MaterialCommand {
    ApplyPreset(MaterialPreset),
    /// Switch a lobe between weight 0 and on.
    ToggleLobe(Lobe),
    ToggleThinWalled,
}

impl MaterialCommand {
    pub(crate) fn info(self) -> CommandInfo {
        match self {
            MaterialCommand::ApplyPreset(preset) => CommandInfo {
                label: preset.label(),
                shortcut: None,
                detail: Some("Apply this material preset; textures and shader code stay"),
            },
            MaterialCommand::ToggleLobe(_) => crate::props::explained(
                "Turn this layer on or off",
                "Sets its weight to 0, or back on",
            ),
            MaterialCommand::ToggleThinWalled => crate::props::explained(
                "Thin walled",
                "Treat the surface as a thin sheet, like a leaf or a soap film",
            ),
        }
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        Some(Icon::Material)
    }

    pub(crate) fn group(self) -> &'static str {
        "Material"
    }

    pub(crate) fn keywords(self) -> &'static str {
        match self {
            MaterialCommand::ApplyPreset(_) => "material preset surface openpbr",
            MaterialCommand::ToggleLobe(_) => {
                "coat fuzz sheen transmission subsurface film emission"
            }
            MaterialCommand::ToggleThinWalled => "thin walled sheet geometry",
        }
    }

    pub(crate) fn run(self, s: &mut Studio, _window: &mut Window, cx: &mut Context<Studio>) {
        let Some(id) = s.selected else {
            return;
        };
        let slot = s.active_slot();
        match self {
            MaterialCommand::ApplyPreset(preset) => s.edit_look(
                |scene| {
                    let material = slot_material_mut(scene, id, slot)
                        .ok_or("The selection has no material")?;
                    material.apply_preset(preset);
                    Ok(format!("Applied {}", preset.label()))
                },
                cx,
            ),
            MaterialCommand::ToggleLobe(lobe) => {
                let Some(weight) = lobe.weight() else {
                    return;
                };
                s.edit_look(
                    |scene| {
                        let material = slot_material_mut(scene, id, slot)
                            .ok_or("The selection has no material")?;
                        let on = !lobe.active(material);
                        weight.write(material, if on { lobe.on_value() } else { 0. });
                        Ok(format!(
                            "{} {}",
                            lobe.title(),
                            if on { "on" } else { "off" }
                        ))
                    },
                    cx,
                );
            }
            MaterialCommand::ToggleThinWalled => s.edit_look(
                |scene| {
                    let material = slot_material_mut(scene, id, slot)
                        .ok_or("The selection has no material")?;
                    material.geometry_thin_walled = !material.geometry_thin_walled;
                    Ok(if material.geometry_thin_walled {
                        "Thin walled".into()
                    } else {
                        "Solid".into()
                    })
                },
                cx,
            ),
        }
    }
}

/// Material page state that is not saved.
#[derive(Default)]
pub(crate) struct MaterialUi {
    pub essentials_collapsed: bool,
    pub shader_collapsed: bool,
    /// Lobes opened or closed by hand, and the object that choice was for.
    chosen: [Option<bool>; LOBES.len()],
    chosen_for: Option<u64>,
    pub(crate) previews: MaterialPreviews,
}

impl MaterialUi {
    fn chosen(&self, selected: Option<u64>, lobe: Lobe) -> Option<bool> {
        if self.chosen_for == selected {
            self.chosen[lobe.index()]
        } else {
            None
        }
    }

    fn lobe_open(&self, selected: Option<u64>, lobe: Lobe, m: &Material) -> bool {
        lobe_open(lobe.active(m), self.chosen(selected, lobe))
    }

    fn toggle_lobe(&mut self, selected: Option<u64>, lobe: Lobe, open: bool) {
        if self.chosen_for != selected {
            self.chosen = Default::default();
            self.chosen_for = selected;
        }
        self.chosen[lobe.index()] = Some(!open);
    }
}

fn command(command: MaterialCommand) -> Command {
    Command::Prop(PropCommand::Material(command))
}

fn prop_row(t: Colors, s: &Studio, prop: MaterialProp, cx: &mut Context<Studio>) -> Div {
    numeric_row(t, s, prop.id(), prop.label(), "", field(prop), cx)
}

/// The preview ball over the preset gallery.
fn preview(t: Colors, s: &Studio, m: &Material, cx: &mut Context<Studio>) -> Div {
    let previews = &s.panels.props.material.previews;
    let backend = s.renderer_backend;
    let ball = previews.get(m, PreviewSize::Ball, backend, cx);
    let base = super::color_picker::pack(super::color_picker::to_srgb(m.base_color));
    let stage = div()
        .relative()
        .w_full()
        .h(px(144.))
        .rounded(px(R_MD))
        .overflow_hidden()
        .bg(rgb(t.sunken))
        .border_1()
        .border_color(rgb(t.hairline))
        .child(match ball {
            Some(image) => img(image)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            // Before the first render: the base colour, quietly.
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(px(104.))
                        .rounded_full()
                        .bg(rgb(base))
                        .opacity(0.85),
                )
                .into_any_element(),
        });
    let applied = MaterialPreset::ALL.into_iter().find(|preset| {
        let mut candidate = m.clone();
        candidate.apply_preset(*preset);
        candidate == *m
    });
    let tile = |index: usize, preset: MaterialPreset, cx: &mut Context<Studio>| {
        let sample = preset.material();
        let image = previews.get(&sample, PreviewSize::Tile, backend, cx);
        let swatch = super::color_picker::pack(super::color_picker::to_srgb(sample.base_color));
        let chosen = applied == Some(preset);
        on_command(
            div()
                .id(SharedString::from(format!("material-preset-{index}")))
                .flex_1()
                .min_w(px(0.))
                .h(px(34.))
                .rounded(px(R_SM))
                .overflow_hidden()
                .cursor_pointer()
                .bg(rgb(t.sunken))
                .border_1()
                .border_color(rgb(t.hairline))
                .hover(|d| d.border_color(rgb(t.border_strong)))
                .when(chosen, |d| d.border_2().border_color(rgb(t.focus)))
                .child(match image {
                    Some(image) => img(image)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().size(px(18.)).rounded_full().bg(rgb(swatch)))
                        .into_any_element(),
                })
                .tooltip(command_tip(
                    t,
                    command(MaterialCommand::ApplyPreset(preset)),
                )),
            command(MaterialCommand::ApplyPreset(preset)),
            cx,
        )
    };
    let mut rows = Vec::new();
    for (row_index, presets) in MaterialPreset::ALL.chunks(7).enumerate() {
        let mut tiles = row().gap(px(SP_1));
        for (column, preset) in presets.iter().enumerate() {
            tiles = tiles.child(tile(row_index * 7 + column, *preset, cx));
        }
        rows.push(tiles);
    }
    // Presets set OpenPBR values, which do nothing while a graph or code
    // drives the surface; the driver card says how to get them back.
    let driven = surface_driver(m).is_some();
    col()
        .flex_shrink_0()
        .px(px(SP_3))
        .pt(px(SP_3))
        .pb(px(SP_3))
        .gap(px(SP_2))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(stage)
        .when(!driven, |d| {
            d.child(
                row().child(caption(t, "Presets")).child(spacer()).child(
                    caption(t, applied.map_or("Custom", MaterialPreset::label))
                        .text_color(rgb(t.text_faint)),
                ),
            )
            .child(col().gap(px(SP_1)).children(rows))
        })
}

fn essentials(t: Colors, s: &Studio, m: &Material, cx: &mut Context<Studio>) -> Div {
    let metal = m.base_metalness >= 0.5;
    disclosure(
        t,
        Disclosure {
            id: "essentials",
            title: "Essentials",
            detail: Some(if metal { "Metal" } else { "Dielectric" }.into()),
            open: !s.panels.props.material.essentials_collapsed,
            dimmed: false,
        },
        |s| {
            let ui = &mut s.panels.props.material;
            ui.essentials_collapsed = !ui.essentials_collapsed;
        },
        |cx| {
            col()
                .children(color_row(
                    t,
                    s,
                    "Color",
                    ColorTarget::Material(MaterialColor::Base),
                    cx,
                ))
                .child(prop_row(t, s, P::Metalness, cx))
                .child(prop_row(t, s, P::Roughness, cx))
                .child(prop_row(t, s, P::Anisotropy, cx))
                .child(prop_row(t, s, P::Ior, cx))
                .child(prop_row(t, s, P::Specular, cx))
        },
        cx,
    )
}

fn lobe_rows(t: Colors, s: &Studio, lobe: Lobe, m: &Material, cx: &mut Context<Studio>) -> Div {
    let color = |label, which, cx: &mut Context<Studio>| {
        color_row(t, s, label, ColorTarget::Material(which), cx)
    };
    match lobe {
        Lobe::Coat => col()
            .child(prop_row(t, s, P::CoatWeight, cx))
            .children(color("Color", MaterialColor::Coat, cx))
            .child(prop_row(t, s, P::CoatRoughness, cx))
            .child(prop_row(t, s, P::CoatIor, cx))
            .child(prop_row(t, s, P::CoatDarkening, cx)),
        Lobe::Fuzz => col()
            .child(prop_row(t, s, P::FuzzWeight, cx))
            .children(color("Color", MaterialColor::Fuzz, cx))
            .child(prop_row(t, s, P::FuzzRoughness, cx)),
        Lobe::Transmission => col()
            .child(prop_row(t, s, P::TransmissionWeight, cx))
            .children(color("Color", MaterialColor::Transmission, cx))
            .child(prop_row(t, s, P::TransmissionDepth, cx))
            .child(prop_row(t, s, P::Dispersion, cx))
            .when(P::AbbeNumber.shown(m), |d| {
                d.child(prop_row(t, s, P::AbbeNumber, cx))
            }),
        Lobe::Subsurface => col()
            .child(prop_row(t, s, P::SubsurfaceWeight, cx))
            .children(color("Color", MaterialColor::Subsurface, cx))
            .child(prop_row(t, s, P::SubsurfaceRadius, cx))
            .child(prop_row(t, s, P::SubsurfaceAnisotropy, cx)),
        Lobe::ThinFilm => col()
            .child(prop_row(t, s, P::ThinFilmWeight, cx))
            .child(prop_row(t, s, P::ThinFilmThickness, cx))
            .child(prop_row(t, s, P::ThinFilmIor, cx)),
        Lobe::Emission => col()
            .child(prop_row(t, s, P::EmissionLuminance, cx))
            .children(color("Color", MaterialColor::Emission, cx)),
        Lobe::Geometry => col()
            .child(prop_row(t, s, P::Opacity, cx))
            .child(switch_row(
                t,
                "material-thin-walled",
                "Thin walled",
                Some("A thin sheet, like a leaf or a bubble"),
                m.geometry_thin_walled,
                command(MaterialCommand::ToggleThinWalled),
                cx,
            ))
            .child(prop_row(t, s, P::TangentRotation, cx)),
    }
}

/// A lobe section: the header names the lobe and its weight, dims while it
/// is off, and carries the switch that turns it on without opening it.
fn lobe_section(t: Colors, s: &Studio, lobe: Lobe, m: &Material, cx: &mut Context<Studio>) -> Div {
    let ui = &s.panels.props.material;
    let selected = s.selected;
    let active = lobe.active(m);
    let open = ui.lobe_open(selected, lobe, m);
    let dimmed = !active;
    let switch_control = lobe.weight().map(|_| {
        on_command(
            div()
                .id(SharedString::from(format!("lobe-switch-{}", lobe.index())))
                .flex()
                .items_center()
                .px(px(SP_1))
                .h(px(24.))
                .cursor_pointer()
                .child(switch(t, active))
                .tooltip(tip(
                    t,
                    if active {
                        format!("Turn {} off", lobe.title().to_lowercase())
                    } else {
                        format!("Turn {} on", lobe.title().to_lowercase())
                    },
                    None,
                )),
            command(MaterialCommand::ToggleLobe(lobe)),
            cx,
        )
    });
    let header = row()
        .id(SharedString::from(format!("lobe-{}", lobe.index())))
        .h(px(32.))
        .flex_shrink_0()
        .px(px(SP_3))
        .gap(px(SP_1_5))
        .cursor_pointer()
        .group("lobe-header")
        .child(
            svg()
                .path(if open {
                    Icon::ChevronDown.path()
                } else {
                    Icon::ChevronRight.path()
                })
                .size(px(ICON_SM))
                .text_color(rgb(t.text_faint))
                .group_hover("lobe-header", move |d| d.text_color(rgb(t.text))),
        )
        .child(
            div()
                .flex_1()
                .text_size(px(TEXT_MD))
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(if dimmed { t.text_faint } else { t.text }))
                .child(lobe.title()),
        )
        .child(
            caption(t, lobe.summary(m))
                .tabular()
                .when(dimmed, |d| d.text_color(rgb(t.text_faint))),
        )
        .children(switch_control)
        .tooltip(tip(t, if open { "Collapse" } else { "Expand" }, None))
        .on_click(cx.listener(move |s, _, _, cx| {
            cx.stop_propagation();
            s.panels.props.material.toggle_lobe(selected, lobe, open);
            cx.notify();
        }));
    col()
        .flex_shrink_0()
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(header)
        .when(open, |d| {
            d.child(
                col()
                    .px(px(SP_3))
                    .pb(px(SP_3))
                    .gap(px(SP_1))
                    .child(lobe_rows(t, s, lobe, m, cx)),
            )
        })
}

/// The Material page above image textures, when the selection has a
/// material: preview and presets, essentials, then each lobe.
pub(crate) fn page(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    let m = material(s)?;
    // Code or a node graph owns the surface: the OpenPBR values would be
    // stale, so say what drives it instead.
    if let Some(driver) = surface_driver(m) {
        return Some(
            col()
                .child(preview(t, s, m, cx))
                .child(driven(t, s, m, driver, cx)),
        );
    }
    Some(
        col()
            .child(preview(t, s, m, cx))
            .child(essentials(t, s, m, cx))
            .children(LOBES.map(|lobe| lobe_section(t, s, lobe, m, cx))),
    )
}

/// What drives a custom material, read-only: the node graph, or the shader
/// code with its `@ui` parameters and their current values.
fn driven(
    t: Colors,
    s: &Studio,
    m: &Material,
    driver: SurfaceDriver,
    cx: &mut Context<Studio>,
) -> Div {
    let graph = driver == SurfaceDriver::Graph;
    let (glyph, title, detail, editor, open_command) = if graph {
        (
            Icon::Material,
            "Driven by node graph",
            "The node graph sets this surface, so presets and the OpenPBR fields are off. Detach to use them again; the graph is kept.",
            "nodes",
            Command::Dock(super::dock::DockCommand::Show("nodes")),
        )
    } else {
        (
            Icon::Code,
            "Driven by shader code",
            "Shader code sets this surface, so presets and the OpenPBR fields are off. Detach to use them again; the code is kept. Its @ui parameters:",
            "code",
            Command::EditShader,
        )
    };
    let params = if graph {
        Vec::new()
    } else {
        supersolid_core::shader_code::parse_params(&m.custom_code).0
    };
    let value_text = |param: &supersolid_core::shader_code::UiParam| -> String {
        use supersolid_core::shader_code::ParamKind;
        let value = param.value(&m.custom_params);
        match param.kind {
            ParamKind::Bool => if value.first().copied().unwrap_or(0.) > 0.5 {
                "On"
            } else {
                "Off"
            }
            .into(),
            ParamKind::Int => format!("{:.0}", value.first().copied().unwrap_or(0.)),
            ParamKind::Float => compact_number(
                crate::transform::format_precision_value(value.first().copied().unwrap_or(0.)),
                5,
            ),
            ParamKind::Color => {
                let rgb = |i: usize| value.get(i).copied().unwrap_or(0.);
                format!(
                    "#{:06X}",
                    super::color_picker::pack(super::color_picker::to_srgb(glam::Vec3::new(
                        rgb(0),
                        rgb(1),
                        rgb(2)
                    )))
                )
            }
        }
    };
    let editing = s.panels.dock.shows(editor);
    col()
        .px(px(SP_3))
        .py(px(SP_3))
        .gap(px(SP_2))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(
            row()
                .gap(px(SP_2))
                .child(icon(glyph, ICON_MD, t.accent_text))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(TEXT_MD))
                        .font_weight(WEIGHT_SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .child("Read-only"),
                ),
        )
        .child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_muted))
                .child(detail),
        )
        .when(!params.is_empty(), |d| {
            d.child(col().children(params.iter().map(|param| {
                row()
                    .h(px(H_SM))
                    .gap(px(SP_2))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(TEXT_SM))
                            .text_color(rgb(t.text_muted))
                            .child(param.label()),
                    )
                    .child(
                        div()
                            .tabular()
                            .text_size(px(TEXT_SM))
                            .text_color(rgb(t.text))
                            .child(value_text(param)),
                    )
            })))
        })
        .child(
            row()
                .gap(px(SP_1_5))
                .when(!editing, |d| {
                    d.child(
                        command_button(
                            t,
                            "material-open-driver",
                            if graph {
                                "Open node editor"
                            } else {
                                "Open shader code"
                            },
                            Some(glyph),
                            open_command,
                            Tone::Secondary,
                            cx,
                        )
                        .flex_1(),
                    )
                })
                .child(on_command(
                    // Second to Open beside it; the card's one button alone.
                    button(
                        t,
                        "material-detach",
                        "Detach",
                        None,
                        if editing { Tone::Secondary } else { Tone::Ghost },
                    )
                    .when(editing, |d| d.flex_1())
                        .tooltip(tip_detail(
                            t,
                            "Detach",
                            if graph {
                                "Use this material's own OpenPBR values again. The graph stays; editing it drives the surface once more."
                            } else {
                                "Use this material's own OpenPBR values again. The code stays; Shader, Custom opens it to apply again."
                            },
                            None,
                        )),
                    Command::SetShader(ShaderKind::Pbr),
                    cx,
                )),
        )
}

/// The shader the material uses: OpenPBR, the legacy glass shortcut, or the
/// project's custom code, edited in the code view.
pub(crate) fn shader_section(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    let m = material(s)?;
    // The driver card above already says what sets the surface and offers
    // Detach; a second shader switch here would only repeat it.
    if surface_driver(m).is_some() {
        return None;
    }
    let kind = m.shader;
    Some(disclosure(
        t,
        Disclosure {
            id: "shader",
            title: "Shader",
            detail: Some(kind.label().into()),
            open: !s.panels.props.material.shader_collapsed,
            dimmed: false,
        },
        |s| {
            let ui = &mut s.panels.props.material;
            ui.shader_collapsed = !ui.shader_collapsed;
        },
        |cx| {
            let kinds = segmented(t).flex_1().children(
                [ShaderKind::Pbr, ShaderKind::Glass, ShaderKind::Custom]
                    .into_iter()
                    .map(|option| {
                        let command = if option == ShaderKind::Custom {
                            Command::EditShader
                        } else {
                            Command::SetShader(option)
                        };
                        on_command(
                            segment(
                                t,
                                SharedString::from(format!("shader-{option:?}")),
                                kind == option,
                                22.,
                            )
                            .flex_1()
                            .child(option.label())
                            .tooltip(command_tip(t, command)),
                            command,
                            cx,
                        )
                    }),
            );
            col().child(property_row(t, "Shader", kinds))
        },
        cx,
    ))
}

#[cfg(test)]
mod tests {
    use super::{Kind, LOBES, Lobe, MaterialProp, field, lobe_open};
    use crate::test_studio::Fixture;
    use supersolid_core::{Material, MaterialPreset};

    #[gpui::test]
    fn fields_take_their_units_and_tab_skips_rows_that_are_hidden(cx: &mut gpui::TestAppContext) {
        let mut f = Fixture::new(cx);
        let a = f.materials[0];
        f.update(|s, window, cx| {
            let material = &mut s.scene.material_mut(a).unwrap().material;
            material.transmission_weight = 1.;
            material.geometry_opacity = 0.5;
            s.begin_field(field(MaterialProp::Opacity), window, cx);
        });
        f.cx.simulate_keystrokes("4 0 % enter");
        assert_eq!(f.material(a).geometry_opacity, 0.4);
        // What the field cannot read stays, with the field's own unit named.
        f.update(|s, window, cx| s.begin_field(field(MaterialProp::Opacity), window, cx));
        f.cx.simulate_keystrokes("4 0 w enter");
        f.read(|s| {
            assert_eq!(s.active_field.as_ref().unwrap().1, "40w");
            assert_eq!(s.status, "Enter a number, e.g. 40%. The unit is optional");
        });
        f.cx.simulate_keystrokes("escape");

        // The Abbe number has a row only while there is dispersion.
        let dispersion = field(MaterialProp::Dispersion);
        let weight = field(MaterialProp::TransmissionWeight);
        f.update(|s, window, cx| s.begin_field(dispersion, window, cx));
        f.cx.simulate_keystrokes("tab");
        assert!(f.read(|s| s.field_is_active(weight)));
        f.cx.simulate_keystrokes("escape");
        f.update(|s, window, cx| s.begin_field(dispersion, window, cx));
        f.cx.simulate_keystrokes("1 tab");
        assert!(f.read(|s| s.field_is_active(field(MaterialProp::AbbeNumber))));
    }

    #[test]
    fn material_values_read_with_units_inside_the_field() {
        assert_eq!(MaterialProp::Roughness.format(0.25), "0.25");
        assert_eq!(MaterialProp::ThinFilmThickness.format(380.), "380 nm");
        assert_eq!(MaterialProp::SubsurfaceRadius.format(0.05), "50 mm");
        assert_eq!(MaterialProp::TransmissionDepth.format(2.), "2 m");
        assert_eq!(MaterialProp::Opacity.format(100.), "100%");
        assert_eq!(MaterialProp::TangentRotation.format(45.), "45°");
        assert_eq!(MaterialProp::ThinFilmThickness.parse("380 nm"), Some(380.));
        assert_eq!(MaterialProp::ThinFilmThickness.parse("0.38um"), Some(380.));
        assert_eq!(MaterialProp::SubsurfaceRadius.parse("50mm"), Some(0.05));
        assert_eq!(MaterialProp::Opacity.parse("40%"), Some(40.));
        assert_eq!(MaterialProp::Ior.parse("1.45"), Some(1.45));
    }

    #[test]
    fn edits_clamp_to_the_ranges_materials_validate() {
        let mut m = Material::default();
        MaterialProp::Ior.write(&mut m, 0.5);
        MaterialProp::CoatIor.write(&mut m, 9.);
        MaterialProp::Roughness.write(&mut m, -2.);
        MaterialProp::ThinFilmThickness.write(&mut m, 90_000.);
        MaterialProp::SubsurfaceAnisotropy.write(&mut m, -4.);
        MaterialProp::Opacity.write(&mut m, 250.);
        MaterialProp::AbbeNumber.write(&mut m, 0.);
        MaterialProp::TangentRotation.write(&mut m, 9000.);
        m.validate().unwrap();
        assert_eq!(m.specular_ior, 1.01);
        assert_eq!(m.thin_film_thickness, 5.);
        assert_eq!(m.geometry_opacity, 1.);
        // Every property reads back what it wrote, in display units.
        for prop in [
            MaterialProp::ThinFilmThickness,
            MaterialProp::Opacity,
            MaterialProp::TangentRotation,
            MaterialProp::SubsurfaceRadius,
        ] {
            let mut m = Material::default();
            prop.write(&mut m, 0.5);
            assert!((prop.read(&m) - 0.5).abs() < 1e-4, "{prop:?}");
        }
        assert_eq!(MaterialProp::Metalness.kind(), Kind::Unit);
    }

    #[test]
    fn lobes_open_while_active_unless_chosen_by_hand() {
        assert!(!lobe_open(false, None));
        assert!(lobe_open(true, None));
        assert!(!lobe_open(true, Some(false)));
        assert!(lobe_open(false, Some(true)));
        let plain = Material::default();
        let bubble = MaterialPreset::SoapBubble.material();
        assert!(
            LOBES
                .iter()
                .all(|lobe| !lobe.active(&plain) || *lobe == Lobe::Geometry)
        );
        assert!(Lobe::ThinFilm.active(&bubble));
        assert_eq!(Lobe::Coat.summary(&plain), "Off");
        let car = MaterialPreset::CarPaint.material();
        assert!(Lobe::Coat.active(&car));
        assert_ne!(Lobe::Coat.summary(&car), "Off");
    }

    #[test]
    fn every_material_value_has_a_channel_that_can_be_keyed() {
        use super::{COAT, EMISSION, ESSENTIALS, FUZZ, GEOMETRY};
        use super::{SUBSURFACE, THIN_FILM, TRANSMISSION};
        use crate::ui::color_picker::{ColorTarget, MaterialColor};
        use supersolid_core::animation::resolve_channels;
        let mut scene = supersolid_core::Scene::empty();
        let id = scene.add(supersolid_core::Primitive::Cube);
        for field in [
            ESSENTIALS,
            COAT,
            FUZZ,
            TRANSMISSION,
            SUBSURFACE,
            THIN_FILM,
            EMISSION,
            GEOMETRY,
        ]
        .concat()
        {
            let channel = crate::anim::field_group(field).unwrap();
            assert_eq!(resolve_channels(&scene, id, channel).unwrap(), [channel]);
        }
        for color in [
            MaterialColor::Base,
            MaterialColor::Coat,
            MaterialColor::Fuzz,
            MaterialColor::Transmission,
            MaterialColor::Subsurface,
            MaterialColor::Emission,
        ] {
            let field = ColorTarget::Material(color).field();
            assert_eq!(
                resolve_channels(&scene, id, crate::anim::field_group(field).unwrap()).unwrap(),
                crate::anim::field_channels(field)
            );
        }
    }
}
