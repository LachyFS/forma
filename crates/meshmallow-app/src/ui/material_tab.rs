//! The Material page: the selected object's OpenPBR material.
use super::components::*;
use super::prop_section::{Disclosure, disclosure};
use crate::app::{Field, Studio};
use crate::props::{Prop, parse_with_units, with_unit};
use crate::theme::Colors;
use crate::ui::assets::Icon;
use crate::ui::commands::CommandInfo;
use gpui::{prelude::*, *};
use meshmallow_core::{Material, MaterialPreset};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaterialProp {
    Metalness,
    Roughness,
    Ior,
}

const fn field(prop: MaterialProp) -> Field {
    Field::Prop(Prop::Material(prop))
}

const ESSENTIALS: &[Field] = &[
    field(MaterialProp::Metalness),
    field(MaterialProp::Roughness),
    field(MaterialProp::Ior),
];

fn material(s: &Studio) -> Option<&Material> {
    s.selected.and_then(|id| s.scene.object_material(id))
}

impl MaterialProp {
    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        let m = material(s)?;
        Some(match self {
            MaterialProp::Metalness => m.base_metalness,
            MaterialProp::Roughness => m.specular_roughness,
            MaterialProp::Ior => m.specular_ior,
        })
    }

    pub(crate) fn format(self, value: f32) -> String {
        with_unit(value, 3, "")
    }

    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        parse_with_units(text, &[])
    }

    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        let id = s.selected.ok_or("Select an object first")?;
        let m = s
            .scene
            .object_material_mut(id)
            .ok_or("The selection has no material")?;
        match self {
            MaterialProp::Metalness => m.base_metalness = value.clamp(0., 1.),
            MaterialProp::Roughness => m.specular_roughness = value.clamp(0., 1.),
            MaterialProp::Ior => m.specular_ior = value.clamp(1.0, 3.0),
        }
        m.validate().map_err(|error| error.to_string())
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        (0.005, 3)
    }

    pub(crate) fn available(self, s: &Studio) -> bool {
        material(s).is_some()
    }

    pub(crate) fn group(self) -> &'static [Field] {
        ESSENTIALS
    }

    pub(crate) fn hint(self) -> &'static str {
        "Arithmetic supported: (2+3)/4 · Enter apply · Esc cancel"
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MaterialCommand {
    ApplyPreset(MaterialPreset),
}

impl MaterialCommand {
    pub(crate) fn info(self) -> CommandInfo {
        match self {
            MaterialCommand::ApplyPreset(preset) => CommandInfo {
                label: preset.label(),
                shortcut: None,
                detail: Some("Apply this material preset"),
            },
        }
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        Some(Icon::Material)
    }

    pub(crate) fn group(self) -> &'static str {
        "Material"
    }

    pub(crate) fn keywords(self) -> &'static str {
        "material preset shader surface"
    }

    pub(crate) fn run(self, s: &mut Studio, _window: &mut Window, cx: &mut Context<Studio>) {
        match self {
            MaterialCommand::ApplyPreset(preset) => {
                let Some(id) = s.selected else {
                    return;
                };
                s.edit_scene(
                    |scene| {
                        let material = scene
                            .object_material_mut(id)
                            .ok_or("The selection has no material")?;
                        material.apply_preset(preset);
                        Ok(format!("Applied {}", preset.label()))
                    },
                    cx,
                );
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct MaterialUi {
    pub essentials_collapsed: bool,
}

/// The Material page, when the selection has a material.
pub(crate) fn page(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    material(s)?;
    Some(col().child(disclosure(
        t,
        Disclosure {
            id: "essentials",
            title: "Essentials",
            detail: None,
            open: !s.panels.props.material.essentials_collapsed,
            dimmed: false,
        },
        |s| {
            let ui = &mut s.panels.props.material;
            ui.essentials_collapsed = !ui.essentials_collapsed;
        },
        |cx| {
            col()
                .child(numeric_row(
                    t,
                    s,
                    "material-metalness",
                    "Metalness",
                    "",
                    field(MaterialProp::Metalness),
                    cx,
                ))
                .child(numeric_row(
                    t,
                    s,
                    "material-roughness",
                    "Roughness",
                    "",
                    field(MaterialProp::Roughness),
                    cx,
                ))
                .child(numeric_row(
                    t,
                    s,
                    "material-ior",
                    "IOR",
                    "",
                    field(MaterialProp::Ior),
                    cx,
                ))
        },
        cx,
    )))
}
