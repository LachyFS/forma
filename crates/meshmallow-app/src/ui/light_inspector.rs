//! The Light section of the Object page: what a selected light object emits.
use super::components::*;
use super::prop_section::{Disclosure, disclosure};
use crate::app::{Field, Studio};
use crate::props::{Prop, parse_with_units, with_unit};
use crate::theme::Colors;
use crate::ui::assets::Icon;
use crate::ui::commands::CommandInfo;
use gpui::{prelude::*, *};
use meshmallow_core::{Light, ObjectData, Scene};

/// The selected object's light, if it is one.
pub(crate) fn selected_light(s: &Studio) -> Option<(u64, &Light)> {
    let id = s.selected?;
    match &s.scene.object(id)?.data {
        ObjectData::Light { light } => Some((id, light)),
        _ => None,
    }
}

pub(crate) fn light_mut(scene: &mut Scene, id: u64) -> Option<&mut Light> {
    match &mut scene.object_mut(id)?.data {
        ObjectData::Light { light } => Some(light),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightProp {
    /// Watts, or W/m² of irradiance for a sun.
    Power,
}

const GROUP: &[Field] = &[Field::Prop(Prop::Light(LightProp::Power))];

impl LightProp {
    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        let (_, light) = selected_light(s)?;
        Some(match self {
            LightProp::Power => light.energy,
        })
    }

    pub(crate) fn format(self, value: f32) -> String {
        match self {
            LightProp::Power => with_unit(value, 1, "W"),
        }
    }

    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        match self {
            LightProp::Power => parse_with_units(text, &["W/m²", "W/m2", "W"]),
        }
    }

    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        let id = s.selected.ok_or("Select a light first")?;
        let light = light_mut(&mut s.scene, id).ok_or("Select a light first")?;
        match self {
            LightProp::Power => light.energy = value.clamp(0., 1.0e6),
        }
        Ok(())
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        match self {
            LightProp::Power => (1., 0),
        }
    }

    pub(crate) fn available(self, s: &Studio) -> bool {
        selected_light(s).is_some()
    }

    pub(crate) fn group(self) -> &'static [Field] {
        GROUP
    }

    pub(crate) fn hint(self) -> &'static str {
        "Light power in watts · Enter apply · Esc cancel"
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LightCommand {
    ToggleSection,
}

impl LightCommand {
    pub(crate) fn info(self) -> CommandInfo {
        match self {
            LightCommand::ToggleSection => crate::props::explained("Light", "Show light settings"),
        }
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        Some(Icon::Light)
    }

    pub(crate) fn group(self) -> &'static str {
        "Light"
    }

    pub(crate) fn keywords(self) -> &'static str {
        "lamp lighting"
    }

    pub(crate) fn run(self, s: &mut Studio, _window: &mut Window, cx: &mut Context<Studio>) {
        match self {
            LightCommand::ToggleSection => {
                s.panels.props.light.collapsed = !s.panels.props.light.collapsed;
                cx.notify();
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct LightUi {
    pub collapsed: bool,
}

fn field(prop: LightProp) -> Field {
    Field::Prop(Prop::Light(prop))
}

/// The Light section, when the selection is a light.
pub(crate) fn section(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    let (_, light) = selected_light(s)?;
    let summary = meshmallow_core::lighting::power_label(light);
    Some(disclosure(
        t,
        Disclosure {
            id: "light",
            title: "Light",
            detail: Some(summary.into()),
            open: !s.panels.props.light.collapsed,
            dimmed: false,
        },
        |s| s.panels.props.light.collapsed = !s.panels.props.light.collapsed,
        |cx| {
            col().child(numeric_row(
                t,
                s,
                "light-power",
                "Power",
                "",
                field(LightProp::Power),
                cx,
            ))
        },
        cx,
    ))
}
