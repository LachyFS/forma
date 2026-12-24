//! Material, light and render properties. The inspector's Material and Render
//! tabs and its Light section edit them through one `Field::Prop` and one
//! `Command::Prop`, so each domain module owns its values, units, ranges and
//! commands while the shared field machinery in `app.rs` (typing, scrubbing,
//! Tab order, one undo step per edit) stays as it is.
use crate::anim::RangeProp;
use crate::app::{Field, Studio};
use crate::ui::InspectorTab;
use crate::ui::assets::Icon;
use crate::ui::color_picker::{ColorPickerUi, ColorProp, ColorTarget};
use crate::ui::commands::CommandInfo;
use crate::ui::light_inspector::{LightCommand, LightProp, LightUi};
use crate::ui::material_slots::{SlotCommand, SlotUi};
use crate::ui::material_tab::{MaterialCommand, MaterialProp, MaterialUi};
use crate::ui::render_tab::{RenderCommand, RenderProp, RenderUi};
use gpui::{Context, Window};
use supersolid_core::Scene;

/// A numeric property of the selected material or light, or of the scene's
/// render settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prop {
    Material(MaterialProp),
    Light(LightProp),
    Render(RenderProp),
    /// The hex field of a colour picker.
    Color(ColorProp),
    /// The playback range in the timeline's header.
    Range(RangeProp),
}

macro_rules! each {
    ($value:expr, $p:ident => $body:expr) => {
        match $value {
            Prop::Material($p) => $body,
            Prop::Light($p) => $body,
            Prop::Render($p) => $body,
            Prop::Color($p) => $body,
            Prop::Range($p) => $body,
        }
    };
}

impl Prop {
    /// The value in the units the field shows.
    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        each!(self, p => p.value(s))
    }

    /// Resting text, with its unit inside the field.
    pub(crate) fn format(self, value: f32) -> String {
        each!(self, p => p.format(value))
    }

    /// Typed text to a value in display units; units may be typed or left off.
    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        each!(self, p => p.parse(text))
    }

    /// Store `value` (display units) in the scene, clamped to the valid range.
    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        each!(self, p => p.apply(s, value))
    }

    /// The animation channel this property is keyed on, if it can be.
    pub(crate) fn channel(self) -> Option<&'static str> {
        match self {
            Prop::Material(p) => Some(p.channel()),
            Prop::Light(p) => Some(p.channel()),
            Prop::Color(p) => p.channel(),
            Prop::Render(_) | Prop::Range(_) => None,
        }
    }

    /// Whether the value belongs to the selected object, not to the scene.
    pub(crate) fn of_object(self) -> bool {
        !matches!(
            self,
            Prop::Render(_) | Prop::Range(_) | Prop::Color(ColorProp::Hex(ColorTarget::World))
        )
    }

    /// Value change per pixel of horizontal drag, and decimals while dragging.
    pub(crate) fn scrub_step(self) -> (f32, usize) {
        each!(self, p => p.scrub_step())
    }

    /// Whether Tab may land on this field now.
    pub(crate) fn available(self, s: &Studio) -> bool {
        each!(self, p => p.available(s))
    }

    /// The fields Tab cycles through with this one.
    pub(crate) fn group(self) -> &'static [Field] {
        each!(self, p => p.group())
    }

    /// The inspector page that shows this field, if it is in the inspector.
    pub(crate) fn tab(self) -> Option<InspectorTab> {
        Some(match self {
            Prop::Material(_) => InspectorTab::Material,
            Prop::Light(_) => InspectorTab::Object,
            Prop::Render(_) => InspectorTab::Render,
            Prop::Color(p) => p.tab(),
            Prop::Range(_) => return None,
        })
    }

    /// Edited as free text (a hex color, an output folder or file name)
    /// rather than an expression.
    pub(crate) fn is_text(self) -> bool {
        match self {
            Prop::Color(p) => p.is_text(),
            Prop::Render(p) => p.is_text(),
            _ => false,
        }
    }

    /// Text shown and edited in place of the formatted number, if any.
    pub(crate) fn text(self, s: &Studio) -> Option<String> {
        match self {
            Prop::Color(p) => p.text(s),
            Prop::Render(p) => p.text(s),
            _ => None,
        }
    }

    /// Status bar hint while typing.
    pub(crate) fn hint(self) -> &'static str {
        each!(self, p => p.hint())
    }

    /// The range a bounded value fills its field across, in display units:
    /// weights, roughness and percentages show how far along they sit.
    /// Unbounded values (power, samples, distances) have none.
    pub(crate) fn fill_range(self) -> Option<(f32, f32)> {
        match self {
            Prop::Material(p) => p.fill_range(),
            Prop::Light(p) => p.fill_range(),
            Prop::Render(_) | Prop::Color(_) | Prop::Range(_) => None,
        }
    }
}

/// A material, light or render action, run through `Studio::execute`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PropCommand {
    Material(MaterialCommand),
    Slot(SlotCommand),
    Light(LightCommand),
    Render(RenderCommand),
}

macro_rules! each_command {
    ($value:expr, $c:ident => $body:expr) => {
        match $value {
            PropCommand::Material($c) => $body,
            PropCommand::Slot($c) => $body,
            PropCommand::Light($c) => $body,
            PropCommand::Render($c) => $body,
        }
    };
}

impl PropCommand {
    pub(crate) fn info(self) -> CommandInfo {
        each_command!(self, c => c.info())
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        each_command!(self, c => c.icon())
    }

    /// Palette section.
    pub(crate) fn group(self) -> &'static str {
        each_command!(self, c => c.group())
    }

    /// Other words the palette matches.
    pub(crate) fn keywords(self) -> &'static str {
        each_command!(self, c => c.keywords())
    }
}

/// Inspector state of the material, light and render pages that is not saved
/// with the project: open sections, the colour picker, preview caches.
#[derive(Default)]
pub(crate) struct PropsUi {
    pub material: MaterialUi,
    pub slots: SlotUi,
    pub light: LightUi,
    pub render: RenderUi,
    pub color: ColorPickerUi,
}

/// A command label with an explanation, for `CommandInfo`.
pub(crate) const fn explained(label: &'static str, detail: &'static str) -> CommandInfo {
    CommandInfo {
        label,
        shortcut: None,
        detail: Some(detail),
    }
}

/// Parse a number typed with or without one of `units` after it (any case,
/// optional space). Arithmetic is accepted, as in every other field.
pub(crate) fn parse_with_units(text: &str, units: &[&str]) -> Option<f32> {
    let trimmed = text.trim();
    for unit in units {
        let Some(split) = trimmed.len().checked_sub(unit.len()) else {
            continue;
        };
        if !unit.is_empty()
            && trimmed.is_char_boundary(split)
            && trimmed[split..].eq_ignore_ascii_case(unit)
            && let Some(value) = crate::transform::numeric_value(trimmed[..split].trim_end())
        {
            return Some(value);
        }
    }
    crate::transform::numeric_value(trimmed)
}

/// Angle text in degrees: "45", "45°", or an explicit `rad` expression.
pub(crate) fn parse_degrees(text: &str) -> Option<f32> {
    parse_with_units(text, &["°", "deg"])
        .or_else(|| crate::transform::angle_value(text).map(f32::to_degrees))
}

/// `value` with at most `decimals` decimals and no trailing zeros, then
/// `unit` after a thin space when there is one.
pub(crate) fn with_unit(value: f32, decimals: usize, unit: &str) -> String {
    let mut text = format!("{value:.decimals$}");
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_owned();
    }
    if text == "-0" {
        text = "0".into();
    }
    if unit.is_empty() {
        text
    } else if unit == "%" || unit == "°" {
        format!("{text}{unit}")
    } else {
        format!("{text} {unit}")
    }
}

/// What to type after an entry that is not a number, from the field's
/// `current` text, which carries the field's own unit.
fn entry_help(current: Option<String>) -> String {
    match current {
        Some(text) if text.ends_with(|c: char| !c.is_ascii_digit()) => {
            if text.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
                format!("Enter a number, e.g. {text}. The unit is optional")
            } else {
                format!("Enter a number or {text}")
            }
        }
        _ => "Enter a number, e.g. 3 or (2+1)/4".into(),
    }
}

impl Studio {
    /// Commit typed or scrubbed text for a property. While a scrub drags,
    /// each move applies live without history; `finish_panel_drag` records
    /// the whole drag as one undo step.
    pub(crate) fn commit_prop(&mut self, prop: Prop, text: &str, cx: &mut Context<Self>) {
        // A drag already holds the scene from before it, so its moves take no
        // copy of their own: copying the meshes can outlast a frame.
        let before = (!self.panels.is_scrubbing()).then(|| self.scene.clone());
        let previous = prop.value(self);
        let applied = match prop {
            // Folder and file name are stored as typed, not parsed.
            Prop::Render(render) if render.is_text() => render.apply_text(self, text),
            _ => {
                let Some(value) = prop.parse(text).filter(|value| value.is_finite()) else {
                    self.status = match prop {
                        Prop::Color(color) => color.example().into(),
                        _ => entry_help(prop.value(self).map(|value| prop.format(value))),
                    };
                    cx.notify();
                    return;
                };
                prop.apply(self, value).map(|()| "Value updated".to_owned())
            }
        };
        let status = match applied {
            Ok(status) => status,
            Err(error) => {
                match (before, previous) {
                    (Some(before), _) => self.scene = before,
                    (None, Some(previous)) => {
                        let _ = prop.apply(self, previous);
                    }
                    (None, None) => {}
                }
                self.status = error;
                cx.notify();
                return;
            }
        };
        self.active_field = None;
        let unchanged = match &before {
            Some(before) => self.scene == *before,
            None => prop.value(self) == previous,
        };
        if unchanged {
            self.status = "Value unchanged".into();
            cx.notify();
            return;
        }
        if let Some(before) = &before {
            self.history.checkpoint(before);
        }
        self.mark_edited();
        self.status = status;
        self.restore_render_preferences();
        self.after_field_commit(Field::Prop(prop));
        self.invalidate_look(cx);
    }

    /// Change the scene as one undo step, for commands (presets, toggles,
    /// adding lights). `edit` returns the status message, or an error that
    /// leaves the scene untouched.
    pub(crate) fn edit_scene(
        &mut self,
        edit: impl FnOnce(&mut Scene) -> Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.end_live_tool(cx);
        let before = self.scene.clone();
        match edit(&mut self.scene) {
            Ok(status) => {
                if let Err(error) = self.scene.validate() {
                    self.scene = before;
                    self.status = error.to_string();
                    cx.notify();
                    return;
                }
                self.status = status;
                if self.scene != before {
                    self.history.checkpoint(&before);
                    self.mark_edited();
                    self.restore_render_preferences();
                    self.invalidate(true, cx);
                    return;
                }
            }
            Err(error) => {
                self.scene = before;
                self.status = error;
            }
        }
        cx.notify();
    }

    pub(crate) fn execute_prop(
        &mut self,
        command: PropCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        each_command!(command, c => c.run(self, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_optional_and_shown_inside_the_field() {
        assert_eq!(parse_with_units("300 W", &["W"]), Some(300.));
        assert_eq!(parse_with_units("300w", &["W"]), Some(300.));
        assert_eq!(parse_with_units("5600K", &["K"]), Some(5600.));
        assert_eq!(parse_with_units("2*150", &["W"]), Some(300.));
        assert_eq!(parse_with_units("45°", &["°", "deg"]), Some(45.));
        assert_eq!(parse_with_units("watts", &["W"]), None);
        assert_eq!(with_unit(300., 1, "W"), "300 W");
        assert_eq!(with_unit(0.25, 3, ""), "0.25");
        assert_eq!(with_unit(45., 1, "°"), "45°");
        assert_eq!(with_unit(-0.0001, 2, "EV"), "0 EV");
    }

    #[test]
    fn entry_errors_name_the_fields_own_unit() {
        let help = |text: &str| entry_help(Some(text.into()));
        assert_eq!(
            help("5600 K"),
            "Enter a number, e.g. 5600 K. The unit is optional"
        );
        assert_eq!(help("Off"), "Enter a number or Off");
        assert_eq!(help("0.25"), "Enter a number, e.g. 3 or (2+1)/4");
        assert_eq!(entry_help(None), "Enter a number, e.g. 3 or (2+1)/4");
    }
}
